#![cfg(all(target_os = "windows", feature = "opencode-coordinator-tests"))]
//! Windows OpenCode 已开窗口的原生操作回归。须在 Windows debug 带
//! `--features opencode-coordinator-tests --test opencode_native_windows_first_send`
//! 执行。其它平台会筛空，Windows GNU 交叉检查只验证编译。
//!
//! * `production_case` 清空测试准入证据。普通 A（managed + registered）按逐操作
//!   契约和实时条件准入，见 `per_op_managed_send_is_delivered_once`。手动
//!   `--server` 的 B1 无论指向登记服务还是独立服务，核验后可读，首条业务发送
//!   均须拒绝，见 `per_op_explicit_topologies_stay_read_only`。
//! * `start_case` 经 `AdmissionFixture::Injected` 为指定窗口和服务注入逐操作
//!   证据。含 `windows_first_send_*` 在内的这类正例检验认领、写入、旁观服务
//!   隔离和正式消息回读，不代表生产 B1 获准。B2 固定 CLI 起窗的终端首句
//!   另属创建生命周期，不能给已开窗口授权。
//!
//! 夹具边界：产品请求使用进程内 Router，HTTP listener 用于桥与 worker 的代际，
//! 不启动 Tuvis 对外服务。隔离 SQLite、候选进程白名单、显式 argv 与环境凭据
//! 由测试提供。合成窗口子进程和回环 TCP 连接、内核反向元组核对、Windows 私有
//! 命名管道与桥协议均参与测试。插件由测试应答，SendService 模拟上游并按
//! `msg_<actionId>` 提供写后回读。
//!
//! 禁止事项：不启动 Tuvis 应用、不读取日常 OpenCode 登记/凭据/数据库、不启动
//! 交互式 TUI、不启动真实模型、不写真实数据目录。
//!
//! Windows 首条发送认领 `opencode_windows_window_routes` 的完整窗键，
//! 不写旧 SID 路由或 `opencode_native_pinned_windows`；只读 view 不认领路由。
//!
//! 本文件另含以下产品路由回归：
//! * `windows_outbox_worker_*`：测试夹具按既有 outbox target 表契约暂停/恢复
//!   （只改 `opencode_outbox_targets`，不碰动作行），真实 Router Send 入原始行，
//!   只调用生产装配入口 `remote::server::start_opencode_outbox` 启动真实 worker
//!   （测试从不调用 `flush_outbox`），验证 worker 单次派发与 confirmed；
//! * `windows_lost_prompt_reply_*`：prompt 已入正式消息页但回执不可读时只记
//!   Unknown；重复同 actionId 不得二次 POST /prompt，只读 verify 收敛 confirmed；
//! * `windows_restart_verify_*`：同一内存账本与隔离 discovery 下，首轮丢回执后
//!   丢弃并重建 NativeHub/Router（真实窗口/服务与磁盘登记保留）；重启后的
//!   verify 不预载 view，只按动作行保存的原目标重读原窗口/服务，同一
//!   `msg_<actionId>` 收敛 confirmed，线上仍只有首轮那一次 POST。
//! * `windows_same_port_listener_process_*`：手动首条丢回执后停掉产品可见 listener，
//!   由真实子进程在同一端口/同一口令接管（自报新 PID，只暴露 `/api/info` 并记录
//!   任何 HTTP 请求）；窗口重连后旧 token/旧动作必须受控 generation 拒绝，新
//!   listener 只允许只读 `/api/info`、零业务请求零 POST，旧 verify 保持 unknown。
//!   它补齐真实 listener 进程替换；同端口「仅登记代际变化」用例仍单列。
//! * 负例：同 PID plugin boot 变化、同端口登记 service_id 换代、认领前断线
//!   （借生产仅测试 `DispatchPreclaimHold` 确定性命中），均断言旧绑定零非 GET。

use std::io::{BufRead as _, BufReader as StdBufReader};
use std::path::{Path as StdPath, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{header, Request, StatusCode};
use axum::response::{IntoResponse as _, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine as _;
use futures::StreamExt as _;
use http_body_util::BodyExt as _;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::windows::named_pipe::ClientOptions;
use tokio::sync::Notify;
use tower::ServiceExt as _;

use multi_agents_manager_lib::monitor::opencode_observation::{
    production_process_fact, reset_observation_state_for_tests,
};
use multi_agents_manager_lib::remote::pairing::{
    persist_device, revoke_device, DeviceStore, NewDevice,
};
use multi_agents_manager_lib::remote::server::{
    router, start_opencode_outbox, CreateTaskHub, RemoteState, SseRegistry,
};
use multi_agents_manager_lib::services::opencode_native::projection::DispatchPreclaimHold;
use multi_agents_manager_lib::services::opencode_native::{
    BridgePaths, BridgeStartHold, DiscoveryInput, ExplicitEvidenceSources, NativeActionStore,
    NativeCommand, NativeHub, NativeOperation, NativeTarget, OutboxPausePayload, ReserveOutcome,
    RuntimeKey,
};
use multi_agents_manager_lib::session::{
    AgentType, ProcessForm, Session, SessionStatus, SessionsResponse,
};

#[path = "support/opencode_http.rs"]
mod opencode_http;
#[path = "support/opencode_windows_live.rs"]
mod opencode_windows_live;

use opencode_windows_live::{
    compile_fixture, fixture_executable, ServiceTarget, WindowProcess, FAKE_EXPLICIT_PASSWORD,
    FAKE_REGISTERED_PASSWORD, SERVICE_VERSION,
};

const DEVICE_ID: &str = "dev-opencode-windows-first-send";
const COOKIE: &str = "mam_device=dev-opencode-windows-first-send";
const OPENAPI_CONTRACT: &str = include_str!("fixtures/opencode-native/openapi.contract.json");
const BRIDGE_INCARNATION: &str = "inc-first-send";
const BRIDGE_INCARNATION_RESTART: &str = "inc-first-send-restart";
const HOLD_BACKSTOP: Duration = Duration::from_secs(120);
const SERVICE_A_ID: &str = "svc-first-send-a";
const SERVICE_A_ID_GEN2: &str = "svc-first-send-a-gen2";
const SERVICE_A_SESSION: &str = "ses-first-send-a";
const SERVICE_B_SESSION: &str = "ses-first-send-b1";
const BOOT_A: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
const BOOT_A_RELOADED: &str = "aaaaaaaa-aaaa-4aaa-8aaa-bbbbbbbbbbbb";
const BOOT_B1: &str = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";

type LiveProcessFact = Arc<dyn Fn(u32) -> Option<i64> + Send + Sync>;

#[derive(Clone)]
struct WindowEvidence {
    explicit: Option<(String, String, Vec<String>)>,
}

#[derive(Default)]
struct FixtureSources {
    windows: StdMutex<std::collections::HashMap<u32, WindowEvidence>>,
    services: StdMutex<std::collections::HashSet<u32>>,
    dead_generations: StdMutex<std::collections::HashSet<u32>>,
}

impl FixtureSources {
    fn new() -> Arc<Self> {
        let sources = Arc::new(Self::default());
        sources.services.lock().unwrap().insert(std::process::id());
        sources
    }

    fn add_window(&self, pid: u32, explicit: Option<(String, String, Vec<String>)>) {
        assert!(self
            .windows
            .lock()
            .unwrap()
            .insert(pid, WindowEvidence { explicit })
            .is_none());
    }

    fn remove_window(&self, pid: u32) {
        self.windows.lock().unwrap().remove(&pid);
    }

    fn process_fact(self: &Arc<Self>) -> LiveProcessFact {
        let sources = Arc::clone(self);
        Arc::new(move |pid| {
            let allowed = sources.windows.lock().unwrap().contains_key(&pid)
                || sources.services.lock().unwrap().contains(&pid);
            allowed.then(|| production_process_fact(pid)).flatten()
        })
    }

    fn explicit_sources(self: &Arc<Self>) -> ExplicitEvidenceSources {
        use multi_agents_manager_lib::services::opencode_native::types::{codes, NativeError};
        let scan_sources = Arc::clone(self);
        let env_sources = Arc::clone(self);
        let info_sources = Arc::clone(self);
        ExplicitEvidenceSources {
            scan: Arc::new(move |session| {
                scan_sources
                    .windows
                    .lock()
                    .unwrap()
                    .iter()
                    .filter_map(|(&pid, evidence)| {
                        let (sid, _, argv) = evidence.explicit.as_ref()?;
                        (sid == session).then(|| (pid, argv.clone()))
                    })
                    .collect()
            }),
            env: Arc::new(move |pid, key| {
                let windows = env_sources.windows.lock().unwrap();
                let evidence = windows.get(&pid)?;
                (evidence.explicit.is_some() && key == "OPENCODE_PASSWORD")
                    .then(|| FAKE_EXPLICIT_PASSWORD.to_string())
            }),
            info: Arc::new(move |endpoint, password| {
                let error = NativeError::fixture_info_unavailable;
                let allowed = info_sources
                    .windows
                    .lock()
                    .unwrap()
                    .values()
                    .any(|evidence| {
                        evidence.explicit.as_ref().is_some_and(|(_, expected, _)| {
                            reqwest::Url::parse(expected).ok().as_ref() == Some(&endpoint)
                        })
                    });
                if !allowed {
                    return Err(error(codes::OC_RUNTIME_UNVERIFIED));
                }
                let client = reqwest::blocking::Client::builder()
                    .no_proxy()
                    .redirect(reqwest::redirect::Policy::none())
                    .timeout(Duration::from_secs(5))
                    .build()
                    .map_err(|_| error(codes::OC_TRANSPORT_FAILED))?;
                let response = client
                    .get(
                        endpoint
                            .join("/api/info")
                            .map_err(|_| error(codes::OC_RUNTIME_UNVERIFIED))?,
                    )
                    .basic_auth("opencode", Some(password))
                    .send()
                    .map_err(|_| error(codes::OC_TRANSPORT_FAILED))?;
                if !response.status().is_success() {
                    let code = if response.status() == reqwest::StatusCode::UNAUTHORIZED {
                        codes::OC_UNAUTHORIZED
                    } else {
                        codes::OC_HTTP_STATUS
                    };
                    return Err(error(code));
                }
                response
                    .json()
                    .map_err(|_| error(codes::OC_RESPONSE_INVALID))
            }),
        }
    }

    async fn collect(&self, home: &StdPath) {
        multi_agents_manager_lib::monitor::opencode_observation::collect_once_in_for_tests(home)
            .await;
    }
}

struct FixtureServicePermit {
    sources: Arc<FixtureSources>,
    pid: u32,
}

impl FixtureServicePermit {
    fn new(sources: &Arc<FixtureSources>, pid: u32) -> Self {
        assert!(sources.services.lock().unwrap().insert(pid));
        Self {
            sources: Arc::clone(sources),
            pid,
        }
    }
}

impl Drop for FixtureServicePermit {
    fn drop(&mut self) {
        self.sources.services.lock().unwrap().remove(&self.pid);
    }
}

fn register_fixture_window(
    window: &mut WindowProcess,
    sources: &Arc<FixtureSources>,
    explicit: Option<(String, String, Vec<String>)>,
) {
    let pid = window.pid();
    sources.add_window(pid, explicit);
    let sources = Arc::clone(sources);
    window.on_exit(move || sources.remove_window(pid));
}

/// 本文件所有真实窗口用例共享**进程内**观察注册表与固定 session/boot 常量；
/// 并行执行会让一扇窗口的登记覆盖另一扇，制造 `wait_view` 假超时。这里只用
/// 测试侧 Tokio 互斥把同一测试二进制的用例串行化，不改变任何生产语义。
static FIXTURE_SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn fixture_serial_guard() -> tokio::sync::MutexGuard<'static, ()> {
    FIXTURE_SERIAL.lock().await
}

#[derive(Debug, Clone, Copy)]
enum Case {
    /// A：普通 `opencode`，服务来自隔离 temp home 的登记文件。
    RegisteredA,
    /// B1：用户手动本机 `--server`，服务来自 argv + 进程环境凭据。
    ExplicitB1,
    /// B1：显式连接隔离 home 中已登记的服务。
    ExplicitRegisteredB1,
}

impl Case {
    fn tag(self) -> &'static str {
        match self {
            Self::RegisteredA | Self::ExplicitRegisteredB1 => "a",
            Self::ExplicitB1 => "b",
        }
    }

    fn session_id(self) -> &'static str {
        match self {
            Self::RegisteredA | Self::ExplicitRegisteredB1 => SERVICE_A_SESSION,
            Self::ExplicitB1 => SERVICE_B_SESSION,
        }
    }

    fn boot(self) -> &'static str {
        match self {
            Self::RegisteredA | Self::ExplicitRegisteredB1 => BOOT_A,
            Self::ExplicitB1 => BOOT_B1,
        }
    }
}

// ============================================================
// 合成 OpenCode 服务：TCP + 正式 HTTP/JSON，补 prompt 写入
// ============================================================

struct SendServiceState {
    endpoint: String,
    pid: u32,
    auth: String,
    /// 凭据轮换夹具：服务端同时接受的新口令（同 PID/端口，仅凭据代际变化）。
    extra_auth: StdMutex<Option<String>>,
    directory: String,
    contract: StdMutex<Value>,
    /// 正式消息页：prompt 写入后追加一条 `user` 记录，供产品动作路径做
    /// `msg_<actionId>` 权威回读（Confirmed 的唯一依据）。
    messages: StdMutex<Vec<Value>>,
    inbox: StdMutex<Vec<Value>>,
    inbox_patch_bodies: StdMutex<Vec<Value>>,
    inbox_delete_refused: AtomicBool,
    inbox_consume_on_delete: AtomicBool,
    requests: AtomicUsize,
    writes: AtomicUsize,
    prompt_posts: AtomicUsize,
    paths: StdMutex<Vec<String>>,
    /// pending 请求的原始 URI（含查询作用域），用于核对最终重读目标。
    pending_uris: StdMutex<Vec<String>>,
    pending_fault_responses: AtomicUsize,
    prompt_bodies: StdMutex<Vec<Value>>,
    prompt_file_bytes: StdMutex<Vec<Vec<u8>>>,
    /// 下一次 prompt 覆盖应答状态码与 JSON 正文；只影响一次请求。
    prompt_reply_override: StdMutex<Option<(StatusCode, Value)>>,
    /// 下一次 prompt 已写入正式消息页，但只回 2xx 头 + 不可解析正文：
    /// 等价于「回执丢失/不可读」，客户端只能记 Unknown，绝不能自动重发。
    lose_next_prompt_reply: AtomicBool,
    /// 下一次 prompt 只回 2xx 头、**不写入正式消息页**：用于构造「已派发但原生页
    /// 里没有该消息」的良性无证据场景（verify 必须原样返回，不得落账）。
    drop_next_prompt_record: AtomicBool,
    /// 全局 pending 回退读的故障注入（Task 1 分级降级用）。
    ///
    /// - `MissingEcho`：回执**缺** `location.directory` 回显 ⇒ 阶段 (b)；
    /// - `WrongEcho`：回显一个**别的目录** ⇒ 阶段 (c)；
    /// - `OtherSession`：回执行属于另一个会话 ⇒ 阶段 (c)。
    pending_fault: StdMutex<Option<PendingFault>>,
    /// 表单/审批列表的**独立**故障注入：两个列表分别持有自己的故障态，用来证明
    /// `formsUnavailable` / `permissionsUnavailable` 各报各的，不互相覆盖。
    forms_fault: StdMutex<Option<PendingFault>>,
    permissions_fault: StdMutex<Option<PendingFault>>,
    /// `/api/session/{id}/form/{form_id}` 的 detail 应答注入：
    /// `WrongSession` = 回一个**别的会话**的 sessionID；`Missing` = 完全没有 sessionID。
    /// 严格 Windows 归属核验必须让两种形态都读不到答案。
    form_detail_fault: StdMutex<Option<FormDetailFault>>,
    pending_owner: StdMutex<Option<String>>,
    form_mode: AtomicBool,
    form_status: StdMutex<String>,
    form_replies: StdMutex<Vec<Value>>,
    lose_next_form_reply: AtomicBool,
    /// 审批回复记录（Task 4）：原请求 id、决定词与请求体。
    permission_replies: StdMutex<Vec<Value>>,
    saved_permissions: StdMutex<Vec<Value>>,
    /// 已写入审批结果后中断响应体，模拟真正的回执丢失。
    lose_next_permission_reply: AtomicBool,
    permission_history_enabled: AtomicBool,
    /// `/api/session/{id}` 的 `location.directory` 覆盖（阶段 (a) 负例用）。
    session_directory_override: StdMutex<Option<String>>,
    session_activity: StdMutex<Option<Value>>,
    writable_agents: bool,
    selected_agent: StdMutex<String>,
    interrupted_turns: StdMutex<Vec<i64>>,
    fail_interrupt: AtomicBool,
    interrupt_readback_override: StdMutex<Option<Value>>,
    fail_agent_write: AtomicBool,
    emit_agent_switch_record: AtomicBool,
    agent_read_hold: StdMutex<Option<(String, Arc<BridgeStartHold>)>>,
    messages_fault: StdMutex<Option<ReadFault>>,
    messages_cursor: StdMutex<Option<String>>,
    agents_fault: StdMutex<Option<ReadFault>>,
    inbox_fault: StdMutex<Option<ReadFault>>,
    forms_http_fault: StdMutex<Option<ReadFault>>,
    permissions_http_fault: StdMutex<Option<ReadFault>>,
}

/// 单读源 HTTP 故障形态（Task T3 部分读失败隔离用）。
#[derive(Clone, Copy, PartialEq, Eq)]
enum ReadFault {
    Http500,
    MalformedJson,
}

/// 表单 detail 的归属破坏形态（只影响 `/api/session/{id}/form/{form_id}`）。
#[derive(Clone, Copy, PartialEq, Eq)]
enum FormDetailFault {
    WrongSession,
    Missing,
}

/// 全局 pending 回退读的故障形态（只影响 `/api/form`、`/api/permission/request`）。
#[derive(Clone, Copy, PartialEq, Eq)]
enum PendingFault {
    MissingEcho,
    WrongEcho,
    OtherSession,
}

/// 合成 OpenCode TCP 服务。
///
/// 当前在测试进程内监听 `127.0.0.1:0`。扩展为独立服务进程时只需把
/// [`Self::start`] 的 `tokio::spawn(axum::serve(...))` 换成子进程启动，并保留
/// 相同 endpoint/HTTP 契约；计数与 `prompt_bodies` 可通过测试控制面回传。
struct SendService {
    port: u16,
    endpoint: String,
    state: Arc<SendServiceState>,
    /// `Option` 只服务显式停 listener：同端口换代用例必须先确定性地释放端口。
    task: Option<tokio::task::JoinHandle<()>>,
}

impl SendService {
    async fn start(tag: &str, session_id: &str, directory: &str) -> Self {
        Self::start_with_agents(tag, session_id, directory, false).await
    }

    async fn start_with_agents(tag: &str, session_id: &str, directory: &str, agents: bool) -> Self {
        Self::start_with_agent_write(tag, session_id, directory, agents, false).await
    }

    async fn start_with_agent_write(
        tag: &str,
        _session_id: &str,
        directory: &str,
        agents: bool,
        writable_agents: bool,
    ) -> Self {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind 合成 OpenCode 服务 listener");
        let port = listener.local_addr().expect("合成服务地址").port();
        let endpoint = format!("http://127.0.0.1:{port}");
        let password = if tag == "a" {
            FAKE_REGISTERED_PASSWORD
        } else {
            FAKE_EXPLICIT_PASSWORD
        };
        let auth = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("opencode:{password}"))
        );
        let mut contract: Value =
            serde_json::from_str(OPENAPI_CONTRACT).expect("OpenAPI 契约夹具必须是合法 JSON");
        contract["paths"]["/api/session/{sessionID}/inbox/{inboxID}"]
            .as_object_mut()
            .expect("inbox 项路径必须存在")
            .entry("patch")
            .or_insert_with(|| {
                json!({
                    "responses": { "200": { "description": "Inbox item updated" } }
                })
            });
        if agents {
            let product: Value = serde_json::from_str(include_str!(
                "fixtures/opencode-native/product-openapi-2.2.5.json"
            ))
            .unwrap();
            contract["paths"]["/api/session/{sessionID}"]["get"] =
                product["paths"]["/api/session/{sessionID}"]["get"].clone();
            contract["paths"]["/api/agent"] = product["paths"]["/api/agent"].clone();
            for name in [
                "Session.Info",
                "Session.ID",
                "Location.PublicRef",
                "AbsolutePath",
                "Agent.Info",
                "Agent.ID",
            ] {
                contract["components"]["schemas"][name] =
                    product["components"]["schemas"][name].clone();
            }
            if writable_agents {
                contract["paths"]["/api/session/{sessionID}/agent"] =
                    product["paths"]["/api/session/{sessionID}/agent"].clone();
            } else if let Some(path) =
                contract["paths"]["/api/session/{sessionID}/agent"].as_object_mut()
            {
                path.remove("post");
            }
        }
        let state = Arc::new(SendServiceState {
            endpoint: endpoint.clone(),
            pid: std::process::id(),
            auth,
            extra_auth: StdMutex::new(None),
            directory: directory.to_string(),
            contract: StdMutex::new(contract),
            messages: StdMutex::new(vec![json!({
                "type": "user",
                "id": format!("msg-{tag}-existing"),
                "text": "夹具既有用户正文",
                "time": { "created": 1 },
            })]),
            inbox: StdMutex::new(Vec::new()),
            inbox_patch_bodies: StdMutex::new(Vec::new()),
            inbox_delete_refused: AtomicBool::new(false),
            inbox_consume_on_delete: AtomicBool::new(false),
            requests: AtomicUsize::new(0),
            writes: AtomicUsize::new(0),
            prompt_posts: AtomicUsize::new(0),
            paths: StdMutex::new(Vec::new()),
            pending_uris: StdMutex::new(Vec::new()),
            pending_fault_responses: AtomicUsize::new(0),
            prompt_bodies: StdMutex::new(Vec::new()),
            prompt_file_bytes: StdMutex::new(Vec::new()),
            prompt_reply_override: StdMutex::new(None),
            lose_next_prompt_reply: AtomicBool::new(false),
            drop_next_prompt_record: AtomicBool::new(false),
            pending_fault: StdMutex::new(None),
            forms_fault: StdMutex::new(None),
            permissions_fault: StdMutex::new(None),
            form_detail_fault: StdMutex::new(None),
            pending_owner: StdMutex::new(None),
            form_mode: AtomicBool::new(false),
            form_status: StdMutex::new("answered".to_string()),
            form_replies: StdMutex::new(Vec::new()),
            lose_next_form_reply: AtomicBool::new(false),
            permission_replies: StdMutex::new(Vec::new()),
            saved_permissions: StdMutex::new(Vec::new()),
            lose_next_permission_reply: AtomicBool::new(false),
            permission_history_enabled: AtomicBool::new(false),
            session_directory_override: StdMutex::new(None),
            session_activity: StdMutex::new(Some(json!({"busy": 1, "idle": 2}))),
            writable_agents,
            selected_agent: StdMutex::new("agent-a".to_string()),
            interrupted_turns: StdMutex::new(Vec::new()),
            fail_interrupt: AtomicBool::new(false),
            interrupt_readback_override: StdMutex::new(None),
            fail_agent_write: AtomicBool::new(false),
            emit_agent_switch_record: AtomicBool::new(false),
            agent_read_hold: StdMutex::new(None),
            messages_fault: StdMutex::new(None),
            messages_cursor: StdMutex::new(None),
            agents_fault: StdMutex::new(None),
            inbox_fault: StdMutex::new(None),
            forms_http_fault: StdMutex::new(None),
            permissions_http_fault: StdMutex::new(None),
        });
        let app = send_service_router(Arc::clone(&state));
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            port,
            endpoint,
            state,
            task: Some(task),
        }
    }

    /// 显式停掉 listener 并等待运行时真正 drop 监听 socket；用于同端口换代。
    async fn shutdown(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
            let _ = task.await;
        }
    }

    fn endpoint(&self) -> &str {
        &self.endpoint
    }

    fn port(&self) -> u16 {
        self.port
    }

    fn requests(&self) -> usize {
        self.state.requests.load(Ordering::SeqCst)
    }

    /// 非 GET 请求数：Windows 首条发送只允许一次 `POST /prompt`。
    fn writes(&self) -> usize {
        self.state.writes.load(Ordering::SeqCst)
    }

    fn prompt_posts(&self) -> usize {
        self.state.prompt_posts.load(Ordering::SeqCst)
    }

    fn prompt_bodies(&self) -> Vec<Value> {
        self.state.prompt_bodies.lock().unwrap().clone()
    }

    fn paths(&self) -> Vec<String> {
        self.state.paths.lock().unwrap().clone()
    }

    fn contract(&self) -> Value {
        self.state.contract.lock().unwrap().clone()
    }

    fn set_contract(&self, contract: Value) {
        *self.state.contract.lock().unwrap() = contract;
    }

    fn prompt_file_bytes(&self) -> Vec<Vec<u8>> {
        self.state.prompt_file_bytes.lock().unwrap().clone()
    }

    fn auth_header(&self) -> &str {
        &self.state.auth
    }

    fn accept_additional_password(&self, password: &str) {
        *self.state.extra_auth.lock().unwrap() = Some(format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("opencode:{password}"))
        ));
    }

    /// 只给测试夹具注入一条正式消息（旁观 decoy / 误读陷阱用）。
    /// 追加一条**模型回复**记录（含一次工具调用与结果），用于验证正文/工具结果
    /// 在待处理列表失败时仍然可见。
    fn seed_assistant_message(&self, id: &str, text: &str) {
        let mut messages = self.state.messages.lock().unwrap();
        let created = messages.len() as i64 + 1;
        messages.push(json!({
            "type": "assistant",
            "id": id,
            "time": { "created": created },
            "content": [{ "type": "text", "text": text }],
        }));
        messages.push(json!({
            "type": "assistant",
            "id": format!("{id}-tool"),
            "time": { "created": created },
            "content": [{
                "type": "tool",
                "tool": "bash",
                "state": { "status": "completed", "output": "tool-output-visible" },
            }],
        }));
    }

    fn seed_user_message(&self, id: &str, text: &str) {
        let mut messages = self.state.messages.lock().unwrap();
        let created = messages.len() as i64 + 1;
        messages.push(json!({
            "type": "user",
            "id": id,
            "text": text,
            "time": { "created": created },
        }));
    }

    /// 覆盖下一次 prompt 的应答状态码与 JSON 正文；只影响一次请求。
    fn override_next_prompt_reply(&self, status: StatusCode, body: Value) {
        *self.state.prompt_reply_override.lock().unwrap() = Some((status, body));
    }

    /// 让下一次 prompt 在正式入库后丢失可读回执；只影响一次请求。
    fn lose_next_prompt_reply(&self) {
        self.state
            .lose_next_prompt_reply
            .store(true, Ordering::SeqCst);
    }

    /// 让下一次 prompt **不写入正式消息页**（仍回成功回执）：构造「已派发、
    /// 但原生页里没有这条消息」的良性无证据状态；只影响一次请求。
    fn drop_next_prompt_record(&self) {
        self.state
            .drop_next_prompt_record
            .store(true, Ordering::SeqCst);
    }

    /// 只让表单列表的回退读带故障（审批列表不受影响）。
    fn fault_forms(&self, fault: PendingFault) {
        *self.state.forms_fault.lock().unwrap() = Some(fault);
    }

    /// 只让审批列表的回退读带故障（表单列表不受影响）。
    fn fault_permissions(&self, fault: PendingFault) {
        *self.state.permissions_fault.lock().unwrap() = Some(fault);
    }

    /// 注入 detail 应答的 sessionID 破坏形态（错误会话 / 完全缺失）。
    fn fault_form_detail(&self, fault: FormDetailFault) {
        *self.state.form_detail_fault.lock().unwrap() = Some(fault);
    }

    /// 种子一条待答审批（全局回退读的 `permission-lane`）。
    fn seed_permission(&self, session_id: &str) {
        *self.state.pending_owner.lock().unwrap() = Some(session_id.to_string());
    }

    /// 已收到的审批回复（原请求 id、决定词与请求体）。
    fn permission_replies(&self) -> Vec<Value> {
        self.state.permission_replies.lock().unwrap().clone()
    }

    /// 当前正式消息页（含审批工具效果）。
    fn messages(&self) -> Vec<Value> {
        self.state.messages.lock().unwrap().clone()
    }
}

impl Drop for SendService {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

/// 一次全局 pending 回退读作用于哪张列表（各自持有独立故障态）。
#[derive(Clone, Copy)]
enum PendingKind {
    Forms,
    Permissions,
}

fn send_service_router(state: Arc<SendServiceState>) -> Router {
    let openapi_state = Arc::clone(&state);
    let info_state = Arc::clone(&state);
    let session_state = Arc::clone(&state);
    let messages_state = Arc::clone(&state);
    let prompt_state = Arc::clone(&state);
    let pending_forms_state = Arc::clone(&state);
    let pending_permissions_state = Arc::clone(&state);
    let form_detail_state = Arc::clone(&state);
    let meter = Arc::clone(&state);
    Router::new()
        .route(
            "/openapi.json",
            get(move || {
                let state = Arc::clone(&openapi_state);
                async move { Json(state.contract.lock().unwrap().clone()) }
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
                    let directory = state
                        .session_directory_override
                        .lock()
                        .unwrap()
                        .clone()
                        .unwrap_or_else(|| state.directory.clone());
                    let mut data = json!({
                        "id": session_id,
                        "projectID": "project-a",
                        "agent": state.selected_agent.lock().unwrap().clone(),
                        "location": { "directory": directory },
                    });
                    if let Some(activity) = state.session_activity.lock().unwrap().clone() {
                        data["time"] = activity;
                    }
                    Json(json!({ "data": data }))
                }
            }),
        )
        .route(
            "/api/session/{session_id}/message",
            get(move || {
                let state = Arc::clone(&messages_state);
                async move {
                    match *state.messages_fault.lock().unwrap() {
                        Some(ReadFault::Http500) => {
                            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                        }
                        Some(ReadFault::MalformedJson) => {
                            return (
                                StatusCode::OK,
                                [("content-type", "application/json")],
                                "{not-json",
                            )
                                .into_response();
                        }
                        None => {}
                    }
                    let cursor = state.messages_cursor.lock().unwrap().clone();
                    Json(json!({
                        "data": state.messages.lock().unwrap().clone(),
                        // 文档尾页：`cursor: null` = 无下一页（投影 complete=true）。
                        // 缺页负例可通过 `messages_cursor` 注入非空游标。
                        "cursor": cursor,
                    }))
                    .into_response()
                }
            }),
        )
        .route(
            "/api/agent",
            get({
                let state = Arc::clone(&state);
                move |axum::extract::Query(query): axum::extract::Query<
                    std::collections::HashMap<String, String>,
                >| {
                    let state = Arc::clone(&state);
                    async move {
                        match *state.agents_fault.lock().unwrap() {
                            Some(ReadFault::Http500) => {
                                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                            }
                            Some(ReadFault::MalformedJson) => {
                                return (
                                    StatusCode::OK,
                                    [("content-type", "application/json")],
                                    "{not-json",
                                )
                                    .into_response();
                            }
                            None => {}
                        }
                        if query.get("location[directory]") != Some(&state.directory) {
                            return StatusCode::BAD_REQUEST.into_response();
                        }
                        let mut agents = vec![
                            json!({"id":"agent-a", "name":"Agent A", "mode":"primary", "hidden":false}),
                            json!({"id":"agent-sub", "name":"Sub", "mode":"subagent", "hidden":false}),
                            json!({"id":"agent-hidden", "name":"Hidden", "mode":"primary", "hidden":true}),
                        ];
                        if state.writable_agents {
                            agents.push(json!({"id":"agent-b", "name":"Agent B", "mode":"primary", "hidden":false}));
                        }
                        Json(json!({"location": {"directory": state.directory.clone()}, "data": agents})).into_response()
                    }
                }
            }),
        )
        .route(
            "/api/session/{session_id}/agent",
            post({
                let state = Arc::clone(&state);
                move |Json(body): Json<Value>| {
                    let state = Arc::clone(&state);
                    async move {
                        if !state.writable_agents { return StatusCode::NOT_FOUND; }
                        if state.fail_agent_write.load(Ordering::SeqCst) { return StatusCode::INTERNAL_SERVER_ERROR; }
                        let agent = body["agent"].as_str().unwrap().to_string();
                        *state.selected_agent.lock().unwrap() = agent.clone();
                        if state.emit_agent_switch_record.load(Ordering::SeqCst) {
                            let mut messages = state.messages.lock().unwrap();
                            let created = messages.iter().filter_map(|v| v["time"]["created"].as_i64()).max().unwrap_or(0) + 1;
                            messages.push(json!({"type": "agent-switched", "id": "agent-switch-p2", "agent": agent, "time": {"created": created}}));
                        }
                        StatusCode::NO_CONTENT
                    }
                }
            }),
        )
        .route(
            "/api/session/{session_id}/interrupt",
            post({
                let state = Arc::clone(&state);
                move || {
                    let state = Arc::clone(&state);
                    async move {
                        if state.fail_interrupt.load(Ordering::SeqCst) {
                            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"interrupted": true}))).into_response();
                        }
                        let mut activity = state.session_activity.lock().unwrap();
                        let busy = activity.as_ref().and_then(|v| v["busy"].as_i64());
                        if let Some(busy) = busy {
                            state.interrupted_turns.lock().unwrap().push(busy);
                            *activity = Some(state.interrupt_readback_override.lock().unwrap().clone()
                                .unwrap_or_else(|| json!({"busy": busy, "idle": busy + 1})));
                        }
                        Json(json!({"interrupted": busy.is_some()})).into_response()
                    }
                }
            }),
        )
        .route("/api/permission/saved", get({
            let state = Arc::clone(&state);
            move |axum::extract::Query(query): axum::extract::Query<std::collections::HashMap<String, String>>| {
                let state = Arc::clone(&state);
                async move {
                    if query.get("projectID").map(String::as_str) != Some("project-a")
                        || query.get("location[directory]") != Some(&state.directory) {
                        return StatusCode::BAD_REQUEST.into_response();
                    }
                    Json(json!({"data": state.saved_permissions.lock().unwrap().clone()})).into_response()
                }
            }
        }))
        // 会话级 pending 端点：夹具固定返回 404，让产品走**全局回退**读
        // （Task 1 的 (b)/(c) 两阶段只在回退路径上可达）。
        .route("/api/session/{session_id}/form", get(not_found))
        .route("/api/session/{session_id}/permission", get({
            let state = Arc::clone(&state);
            move |Path(session_id): Path<String>| {
                let state = Arc::clone(&state);
                async move {
                    if !state.permission_history_enabled.load(Ordering::SeqCst) {
                        return not_found().await.into_response();
                    }
                    let history: Vec<Value> = state.permission_replies.lock().unwrap().iter()
                        .filter(|reply| reply["session_id"] == session_id)
                        .map(|reply| json!({"sessionID": session_id, "id": reply["request_id"],
                            "action": "read", "decision": reply["body"]["decision"]})).collect();
                    Json(json!({"data": history})).into_response()
                }
            }
        }))
        .route(
            "/api/session/{session_id}/permission/{request_id}/reply",
            post(permission_reply),
        )
        .route(
            "/api/session/{session_id}/form/{form_id}",
            get(move |Path((session_id, form_id)): Path<(String, String)>| {
                let state = Arc::clone(&form_detail_state);
                async move { form_detail_reply(state, session_id, form_id) }
            }),
        )
        .route(
            "/api/session/{session_id}/form/{form_id}/reply",
            post({
                let state = Arc::clone(&state);
                move |Path((session_id, form_id)): Path<(String, String)>, Json(body): Json<Value>| {
                    let state = Arc::clone(&state);
                    async move {
                        let mut status = state.form_status.lock().unwrap();
                        if *status != "pending" { return StatusCode::CONFLICT.into_response(); }
                        *status = "answered".to_string();
                        state.form_replies.lock().unwrap().push(json!({
                            "session_id": session_id, "form_id": form_id, "body": body
                        }));
                        if state.lose_next_form_reply.swap(false, Ordering::SeqCst) {
                            let stream = futures::stream::once(async {
                                Err::<axum::body::Bytes, _>(std::io::Error::other("模拟答题回执中断"))
                            });
                            return Response::builder().status(StatusCode::OK)
                                .body(Body::from_stream(stream)).unwrap();
                        }
                        StatusCode::NO_CONTENT.into_response()
                    }
                }
            }),
        )
        .route(
            "/api/session/{session_id}/inbox",
            get({
                let state = Arc::clone(&state);
                move || {
                    let state = Arc::clone(&state);
                    async move {
                        match *state.inbox_fault.lock().unwrap() {
                            Some(ReadFault::Http500) => {
                                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                            }
                            Some(ReadFault::MalformedJson) => {
                                return (
                                    StatusCode::OK,
                                    [("content-type", "application/json")],
                                    "{not-json",
                                )
                                    .into_response();
                            }
                            None => {}
                        }
                        Json(json!({ "data": state.inbox.lock().unwrap().clone() })).into_response()
                    }
                }
            }),
        )
        .route(
            "/api/session/{session_id}/inbox/{item_id}",
            axum::routing::patch({
                let state = Arc::clone(&state);
                move |Path((_session_id, item_id)): Path<(String, String)>,
                      Json(body): Json<Value>| {
                    let state = Arc::clone(&state);
                    async move {
                        state.inbox_patch_bodies.lock().unwrap().push(body.clone());
                        let mut inbox = state.inbox.lock().unwrap();
                        if let Some(item) = inbox.iter_mut().find(|item| {
                            item.get("id").and_then(Value::as_str) == Some(item_id.as_str())
                        }) {
                            if let Some(delivery) = body.get("delivery") {
                                item["delivery"] = delivery.clone();
                            }
                        }
                        StatusCode::OK
                    }
                }
            }).delete({
                let state = Arc::clone(&state);
                move |Path((_session_id, item_id)): Path<(String, String)>| {
                    let state = Arc::clone(&state);
                    async move {
                        if state.inbox_delete_refused.load(Ordering::SeqCst) {
                            return StatusCode::INTERNAL_SERVER_ERROR;
                        }
                        if state.inbox_consume_on_delete.load(Ordering::SeqCst) {
                            let text=state.inbox.lock().unwrap().iter().find(|row| row["id"]==item_id).unwrap()["text"].clone();
                            state.messages.lock().unwrap().push(json!({"type":"user","id":item_id,"text":text,"time":{"created":2}}));
                        }
                        state.inbox.lock().unwrap().retain(|item| item["id"] != item_id);
                        StatusCode::NO_CONTENT
                    }
                }
            }),
        )
        // 事件流：建连后保持打开（不发送业务事件）。Windows 已核验连接会在建连成功时
        // 自行发一次补读信号；这里只让订阅不被立刻断流，帧内容不参与任何断言。
        .route(
            "/api/event",
            get(|| async {
                let stream = futures::stream::pending::<
                    Result<axum::response::sse::Event, std::convert::Infallible>,
                >();
                axum::response::sse::Sse::new(stream).into_response()
            }),
        )
        .route(
            "/api/form",
            get({
                let state = Arc::clone(&pending_forms_state);
                move || {
                    let state = Arc::clone(&state);
                    async move { pending_reply(state, PendingKind::Forms) }
                }
            }),
        )
        .route(
            "/api/permission/request",
            get({
                let state = Arc::clone(&pending_permissions_state);
                move || {
                    let state = Arc::clone(&state);
                    async move { pending_reply(state, PendingKind::Permissions) }
                }
            }),
        )
        // 正式发送：写入消息页并回显 body.id。生产动作路径随后用同一消息页
        // 回读 `msg_<actionId>`，因此这里的追加就是「正式记录恰一次」的夹具面。
        .route(
            "/api/session/{session_id}/prompt",
            post(
                move |Path(session_id): Path<String>, Json(body): Json<Value>| {
                    let state = Arc::clone(&prompt_state);
                    async move { ingest_prompt(state, session_id, body) }
                },
            ),
        )
        .fallback(not_found)
        // 计数层先于路由执行：错误方法/未知路径也记入非 GET 计数。
        .layer(axum::middleware::from_fn(
            move |request: axum::extract::Request, next: axum::middleware::Next| {
                let meter = Arc::clone(&meter);
                async move {
                    meter.requests.fetch_add(1, Ordering::SeqCst);
                    let method = request.method().clone();
                    let path = request.uri().path().to_string();
                    if method == axum::http::Method::GET
                        && (path == "/api/form"
                            || path == "/api/permission/request"
                            || path.ends_with("/form")
                            || path.ends_with("/permission"))
                    {
                        meter
                            .pending_uris
                            .lock()
                            .unwrap()
                            .push(request.uri().to_string());
                    }
                    meter.paths.lock().unwrap().push(format!("{method} {path}"));
                    if method != &axum::http::Method::GET {
                        meter.writes.fetch_add(1, Ordering::SeqCst);
                    }
                    if request
                        .headers()
                        .get(header::AUTHORIZATION)
                        .and_then(|value| value.to_str().ok())
                        .filter(|value| {
                            *value == meter.auth.as_str()
                                || meter.extra_auth.lock().unwrap().as_deref() == Some(*value)
                        })
                        .is_none()
                    {
                        return StatusCode::UNAUTHORIZED.into_response();
                    }
                    let response = next.run(request).await;
                    let hold = {
                        let mut armed = meter.agent_read_hold.lock().unwrap();
                        if armed.as_ref().is_some_and(|(target, _)| target == &path) {
                            armed.take().map(|(_, hold)| hold)
                        } else {
                            None
                        }
                    };
                    if let Some(hold) = hold {
                        hold.started.notify_one();
                        hold.release.notified().await;
                    }
                    response
                }
            },
        ))
        .with_state(state)
}

/// 构造带（或故意破坏）作用域回显的空 pending 回执。
///
/// 生产要求：回执必须带 `location.directory` 且与本次请求作用域一致，否则这张
/// 列表不能当作「没有待处理」的证据。这里把三种破坏形态做成可注入的负例。
/// `kind` 决定读哪张列表的独立故障态——表单/审批互不影响。
fn pending_reply(state: Arc<SendServiceState>, kind: PendingKind) -> Response {
    let http_fault = match kind {
        PendingKind::Forms => *state.forms_http_fault.lock().unwrap(),
        PendingKind::Permissions => *state.permissions_http_fault.lock().unwrap(),
    };
    match http_fault {
        Some(ReadFault::Http500) => {
            state.pending_fault_responses.fetch_add(1, Ordering::SeqCst);
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        Some(ReadFault::MalformedJson) => {
            state.pending_fault_responses.fetch_add(1, Ordering::SeqCst);
            return (
                StatusCode::OK,
                [("content-type", "application/json")],
                "{not-json",
            )
                .into_response();
        }
        None => {}
    }
    // 先各自取值，避免把锁 guard 的借用带出语句；独立故障优先，缺省回落到
    // 兼容旧用例的共享 pending_fault。
    let specific = match kind {
        PendingKind::Forms => *state.forms_fault.lock().unwrap(),
        PendingKind::Permissions => *state.permissions_fault.lock().unwrap(),
    };
    let shared = *state.pending_fault.lock().unwrap();
    let fault = specific.or(shared);
    if fault.is_some() {
        state.pending_fault_responses.fetch_add(1, Ordering::SeqCst);
    }
    let directory = match fault {
        None => Some(state.directory.clone()),
        // (b)：完全缺回显。
        Some(PendingFault::MissingEcho) => None,
        // (c)：回显了一个别的目录。
        Some(PendingFault::WrongEcho) => Some(format!("{}\\other", state.directory)),
        // (c)：回显属于另一个会话目录。
        Some(PendingFault::OtherSession) => Some(format!("{}-other-session", state.directory)),
    };
    let items = if state.form_mode.load(Ordering::SeqCst) && fault.is_none() {
        let pending = *state.form_status.lock().unwrap() == "pending";
        match kind {
            PendingKind::Forms if pending => json!([{
                "sessionID": state.pending_owner.lock().unwrap().clone().unwrap(),
                "id": "frm-lane", "title": "Questions", "fields": [{
                    "key": "q0", "title": "Color", "type": "string", "required": true,
                    "options": [{"value": "blue", "label": "blue"}], "custom": true
                }]
            }]),
            _ => json!([]),
        }
    } else if fault.is_none() {
        state.pending_owner.lock().unwrap().as_ref().map_or_else(
            || json!([]),
            |sid| match kind {
                PendingKind::Forms => json!([{
                    "sessionID": sid, "id": "frm-lane", "title": "Color question", "fields": [{
                        "key": "q0", "title": "Color", "type": "string"
                    }]
                }]),
                PendingKind::Permissions => json!([{
                    // `resources` 是本次请求的资源；`save` 是「永久允许」真正落盘的
                    // 模式（两者刻意不同，用于覆盖 always 冻结 save 的修复）。
                    "sessionID": sid, "id": "permission-lane", "action": "read",
                    "resources": [".env"], "save": ["*.env"]
                }]),
            },
        )
    } else {
        json!([])
    };
    let mut body = json!({ "data": items });
    if let Some(directory) = directory {
        body["location"] = json!({ "directory": directory });
    }
    Json(body).into_response()
}

/// detail 应答：缺省回一个**正确归属**的已答表单；注入时分别回「别的会话」或
/// 「完全缺 sessionID」。两种形态都让严格 Windows 归属核验读不到答案（受控 404），
/// 且绝不产生任何业务写。字段形状与 `parse_form` 契约一致。
fn form_detail_reply(
    state: Arc<SendServiceState>,
    session_id: String,
    form_id: String,
) -> Response {
    let reported = match *state.form_detail_fault.lock().unwrap() {
        None => session_id.clone(),
        Some(FormDetailFault::WrongSession) => format!("{session_id}-other"),
        Some(FormDetailFault::Missing) => String::new(),
    };
    let mut detail = json!({
        "id": form_id,
        "title": "Questions",
        "fields": [{
            "key": "q0",
            "title": "Color",
            "type": "string",
            "required": true,
            "options": [{ "value": "blue", "label": "blue" }],
            "custom": true,
        }],
        "state": {
            "status": state.form_status.lock().unwrap().clone(),
            "answer": { "q0": "blue" },
        },
    });
    if !reported.is_empty() {
        detail["sessionID"] = json!(reported);
    }
    Json(json!({ "data": detail })).into_response()
}

/// 合成 prompt 写入：追加正式 `user` 记录后回显 body.id。
///
/// 真实 OpenCode 的 prompt 成功响应把 id 放在 `data` 内；契约夹具据此判定
/// Send 能力可用（`contract.rs` 的 `prompt_response_id_inside_data_envelope_counts`）。
fn ingest_prompt(state: Arc<SendServiceState>, session_id: String, body: Value) -> Response {
    let id = body
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("msg_unknown")
        .to_string();
    let text = body
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if !state.drop_next_prompt_record.swap(false, Ordering::SeqCst) {
        let mut messages = state.messages.lock().unwrap();
        let created = messages.len() as i64 + 1;
        let mut record = json!({
            "type": "user", "id": id, "text": text, "time": { "created": created },
        });
        if state.writable_agents {
            record["agent"] = json!(state.selected_agent.lock().unwrap().clone());
        }
        messages.push(record);
    }
    if let Some(files) = body.get("files").and_then(Value::as_array) {
        for file in files {
            let uri = file["uri"].as_str().expect("原服务附件必须带 URI");
            let path = url::Url::parse(uri)
                .unwrap()
                .to_file_path()
                .expect("附件 URI 必须是文件");
            let bytes = std::fs::read(path).expect("原服务必须能读取附件字节");
            state.prompt_file_bytes.lock().unwrap().push(bytes);
        }
    }
    state.prompt_posts.fetch_add(1, Ordering::SeqCst);
    state.prompt_bodies.lock().unwrap().push(body);
    if let Some((status, body)) = state.prompt_reply_override.lock().unwrap().take() {
        return (status, Json(body)).into_response();
    }
    if state.lose_next_prompt_reply.swap(false, Ordering::SeqCst) {
        // 正式消息页已经写入（上面的 messages.push），但从客户端视角回执不可读：
        // 2xx 头后跟被截断的 JSON。生产客户端必须把结果记 Unknown，且重复同一
        // actionId 时不得再次 POST /prompt。
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from("{\"data\":"))
            .expect("构造不可读 prompt 回执");
    }
    Json(json!({
        "data": {
            "id": id,
            "sessionID": session_id,
            "type": "user",
            "payload": { "text": text },
            "delivery": "queue",
        }
    }))
    .into_response()
}

async fn not_found() -> (StatusCode, Json<Value>) {
    (
        StatusCode::NOT_FOUND,
        Json(json!({ "error": "fixture route not found" })),
    )
}

/// 审批回复：记录原请求与决定，清空待处理列表，并在正式消息页追加工具效果。
async fn permission_reply(
    State(state): State<Arc<SendServiceState>>,
    Path((session_id, request_id)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> Response {
    // 原服务对同一审批请求只允许一个竞争者定案。
    {
        let mut owner = state.pending_owner.lock().unwrap();
        if owner.as_deref() != Some(session_id.as_str()) || request_id != "permission-lane" {
            return StatusCode::CONFLICT.into_response();
        }
        *owner = None;
    }
    state.permission_replies.lock().unwrap().push(json!({
        "session_id": session_id,
        "request_id": request_id,
        "body": body,
    }));
    let decision = body.get("decision").and_then(Value::as_str).unwrap_or("");
    let approved = matches!(decision, "once" | "always");
    if decision == "always" {
        state.saved_permissions.lock().unwrap().push(json!({
            "action": "read",
            "resource": "*.env",
            "projectID": "project-a",
        }));
    }
    state.messages.lock().unwrap().push(json!({
        "type": "tool",
        "id": format!("tool_{request_id}"),
        "state": if approved { "completed" } else { "rejected" },
        "text": if approved { "permission approved" } else { "permission rejected" },
        "time": { "created": 2 },
    }));
    if state
        .lose_next_permission_reply
        .swap(false, Ordering::SeqCst)
    {
        let stream = futures::stream::once(async {
            Err::<axum::body::Bytes, _>(std::io::Error::other("模拟审批回执中断"))
        });
        return Response::builder()
            .status(StatusCode::OK)
            .body(Body::from_stream(stream))
            .unwrap();
    }
    StatusCode::NO_CONTENT.into_response()
}

// ============================================================
// 同端口替换 listener：真实子进程、同一口令、只暴露 /api/info
// ============================================================

/// 最小 std-only 替换 listener：绑定旧端口、自报真实子进程 PID，只实现认证后的
/// `/api/info`；任何其它 HTTP 请求都记入 stdout（父测试断言必须为零）。
const REPLACEMENT_LISTENER_SOURCE: &str = r#"
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::{Duration, Instant};

fn arg(args: &[String], name: &str) -> Option<String> {
    let mut index = 1;
    while index < args.len() {
        if args[index] == name {
            return args.get(index + 1).cloned();
        }
        if let Some(rest) = args[index].strip_prefix(name).and_then(|rest| rest.strip_prefix('=')) {
            return Some(rest.to_string());
        }
        index += 1;
    }
    None
}

fn bind(port: u16) -> TcpListener {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match TcpListener::bind(("127.0.0.1", port)) {
            Ok(listener) => return listener,
            Err(_) if Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(20));
            }
            Err(error) => {
                println!("BIND_ERR {error}");
                let _ = std::io::stdout().flush();
                std::process::exit(1);
            }
        }
    }
}

fn authorized(head: &str, expected: &str) -> bool {
    head.lines().any(|line| {
        let Some((name, value)) = line.split_once(':') else {
            return false;
        };
        name.eq_ignore_ascii_case("authorization") && value.trim() == expected
    })
}

fn respond(mut stream: TcpStream, status: &str, body: &str) {
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.as_bytes().len()
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

fn handle(mut stream: TcpStream, auth: String, version: String, port: u16) {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(read) => buffer.extend_from_slice(&chunk[..read]),
        }
        if buffer.windows(4).any(|window| window == b"\r\n\r\n") || buffer.len() >= 64 * 1024 {
            break;
        }
    }
    let head = String::from_utf8_lossy(&buffer);
    let request_line = head.lines().next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default();
    let path = parts.next().unwrap_or_default();
    println!("REQUEST {method} {path}");
    let _ = std::io::stdout().flush();
    if !authorized(&head, &auth) {
        respond(stream, "401 Unauthorized", "{\"error\":\"unauthorized\"}");
        return;
    }
    if method == "GET" && path == "/api/info" {
        let body = format!(
            "{{\"version\":\"{version}\",\"pid\":{},\"urls\":[\"http://127.0.0.1:{port}\"]}}",
            std::process::id()
        );
        respond(stream, "200 OK", &body);
    } else {
        // 替换 listener 不实现业务端点：旧绑定若被错误触达，请求记录会让测试失败。
        respond(
            stream,
            "404 Not Found",
            "{\"error\":\"replacement fixture has no business endpoints\"}",
        );
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let port: u16 = arg(&args, "--port")
        .expect("--port")
        .parse()
        .expect("port");
    let auth = arg(&args, "--auth").expect("--auth");
    let version = arg(&args, "--version").expect("--version");
    let listener = bind(port);
    let actual = listener.local_addr().expect("listener addr").port();
    println!("READY {} {}", std::process::id(), actual);
    let _ = std::io::stdout().flush();
    for incoming in listener.incoming() {
        match incoming {
            Ok(stream) => {
                println!("ACCEPTED");
                let _ = std::io::stdout().flush();
                let auth = auth.clone();
                let version = version.clone();
                thread::spawn(move || handle(stream, auth, version, actual));
            }
            Err(_) => break,
        }
    }
}
"#;

fn replacement_listener_executable() -> &'static StdPath {
    static EXE: OnceLock<PathBuf> = OnceLock::new();
    EXE.get_or_init(|| {
        compile_fixture(REPLACEMENT_LISTENER_SOURCE, "opencode-replacement-listener")
    })
    .as_path()
}

/// 真实子进程 listener 句柄：记录任何 HTTP 请求与接受的 TCP 连接。
struct ReplacementListener {
    child: Child,
    pid: u32,
    port: u16,
    requests: Arc<AtomicUsize>,
    paths: Arc<StdMutex<Vec<String>>>,
    accepted: Arc<AtomicUsize>,
}

impl ReplacementListener {
    fn start(port: u16, auth: &str, version: &str) -> Self {
        let mut child = Command::new(replacement_listener_executable())
            .arg("--port")
            .arg(port.to_string())
            .arg("--auth")
            .arg(auth)
            .arg("--version")
            .arg(version)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("启动同端口替换 listener fixture");
        let stdout = child.stdout.take().expect("替换 listener stdout");
        let mut reader = StdBufReader::new(stdout);
        let mut ready = String::new();
        reader
            .read_line(&mut ready)
            .expect("读取替换 listener READY");
        let ready = ready.trim();
        let mut parts = ready.split_whitespace();
        assert_eq!(
            parts.next(),
            Some("READY"),
            "替换 listener 必须先报告就绪，实际：{ready}"
        );
        let pid: u32 = parts
            .next()
            .expect("替换 listener pid")
            .parse()
            .expect("替换 listener pid 形态");
        let actual: u16 = parts
            .next()
            .expect("替换 listener port")
            .parse()
            .expect("替换 listener port 形态");
        assert_eq!(actual, port, "替换 listener 必须接管原端口");

        let requests = Arc::new(AtomicUsize::new(0));
        let paths = Arc::new(StdMutex::new(Vec::new()));
        let accepted = Arc::new(AtomicUsize::new(0));
        let requests_reader = Arc::clone(&requests);
        let paths_reader = Arc::clone(&paths);
        let accepted_reader = Arc::clone(&accepted);
        std::thread::spawn(move || {
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap_or(0) > 0 {
                let record = line.trim();
                if record == "ACCEPTED" {
                    accepted_reader.fetch_add(1, Ordering::SeqCst);
                } else if let Some(rest) = record.strip_prefix("REQUEST ") {
                    requests_reader.fetch_add(1, Ordering::SeqCst);
                    paths_reader.lock().unwrap().push(rest.to_string());
                }
                line.clear();
            }
        });

        Self {
            child,
            pid,
            port: actual,
            requests,
            paths,
            accepted,
        }
    }

    fn pid(&self) -> u32 {
        self.pid
    }

    fn port(&self) -> u16 {
        self.port
    }

    fn requests(&self) -> usize {
        self.requests.load(Ordering::SeqCst)
    }

    /// 除只读 `/api/info` 之外的任何请求；旧绑定核对/写不得触达新 listener 的业务面。
    fn business_requests(&self) -> usize {
        self.paths
            .lock()
            .unwrap()
            .iter()
            .filter(|path| path.as_str() != "GET /api/info")
            .count()
    }

    fn paths(&self) -> Vec<String> {
        self.paths.lock().unwrap().clone()
    }

    /// 等到合成窗口重新连上本 listener（TCP accept；不要求任何 HTTP 请求）。
    async fn wait_accepted(&self, expected: usize) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.accepted.load(Ordering::SeqCst) < expected {
            if Instant::now() >= deadline {
                panic!(
                    "替换 listener 未在 10s 内接受窗口重连（accepted={}）",
                    self.accepted.load(Ordering::SeqCst)
                );
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

impl Drop for ReplacementListener {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// ============================================================
// 真实 Windows 命名管道插件替身（生产 bridge_windows 协议）
// ============================================================

struct PluginTask {
    task: tokio::task::JoinHandle<()>,
    confirmations: Arc<AtomicUsize>,
}

impl PluginTask {
    /// 生产 bridge 实际发出的 `confirm_session` 次数。
    ///
    /// 这是「首条发送没有绕过 bridge」的可核对事实：若动作只走裸 HTTP 共用路径、
    /// 未使用 Windows 已验证连接，则不会有任何确认帧到达本插件。
    fn confirmations(&self) -> usize {
        self.confirmations.load(Ordering::SeqCst)
    }
}

impl Drop for PluginTask {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// 连接生产桥的私有命名管道，按 NDJSON 发 hello，并持续应答
/// `confirm_session`。
///
/// 插件与合成服务 listener 同属测试进程：桥的 `peer_os().pid`、服务 listener
/// 属主 PID 与 `windows_target` 的 ESTABLISHED 反向元组在同一真实进程上对齐。
/// 扩展为独立服务进程时，插件可随服务一起搬入子进程，协议不变。
async fn start_plugin(paths: &BridgePaths, directory: &str, incarnation: &str) -> PluginTask {
    let config: Value =
        serde_json::from_slice(&std::fs::read(&paths.config).expect("生产桥必须写出私有配置"))
            .expect("桥配置必须是 JSON");
    let endpoint = config
        .get("socket")
        .and_then(Value::as_str)
        .expect("桥配置必须带 socket")
        .to_string();
    let token = config
        .get("token")
        .and_then(Value::as_str)
        .expect("桥配置必须带 token")
        .to_string();
    // 生产桥刚完成 bind 时 worker 可能尚未进入 accept；`open` 在监听实例未就绪时
    // 返回 ERROR_PIPE_BUSY（Tokio 文档同款重试形态），异步退避给 worker 推进机会，
    // 避免把夹具启动竞争伪装成产品红灯。
    let client = {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match ClientOptions::new().open(&endpoint) {
                Ok(client) => break client,
                Err(error) => {
                    if Instant::now() >= deadline {
                        panic!("测试插件连接私有命名管道失败：{error}");
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            }
        }
    };
    let mut reader = BufReader::new(client);
    let confirmations = Arc::new(AtomicUsize::new(0));
    let hello = json!({
        "type": "hello",
        "protocol": 2,
        "token": token,
        "pid": std::process::id(),
        "incarnation": incarnation,
        "location": directory,
    });
    let mut frame = serde_json::to_vec(&hello).expect("编码插件 hello");
    frame.push(b'\n');
    reader
        .get_mut()
        .write_all(&frame)
        .await
        .expect("写入插件 hello");
    reader.get_mut().flush().await.expect("刷新插件 hello");

    // 完整 v2 nonce 握手：prepare -> ready(nonce) -> registered(nonce)。
    let mut handshake_line = String::new();
    let read_bytes = reader
        .read_line(&mut handshake_line)
        .await
        .expect("读取桥 prepare 帧");
    assert!(read_bytes > 0, "桥在发送 prepare 前关闭连接");
    let prepare: Value =
        serde_json::from_str(handshake_line.trim_end()).expect("prepare 帧必须是 JSON");
    assert_eq!(
        prepare.get("type").and_then(Value::as_str),
        Some("prepare"),
        "期待 prepare 帧，实得：{prepare}"
    );
    let nonce = prepare
        .get("nonce")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .expect("prepare 帧必须带非空 nonce");
    let ready = json!({
        "type": "ready",
        "nonce": nonce,
    });
    let mut ready_frame = serde_json::to_vec(&ready).expect("编码插件 ready");
    ready_frame.push(b'\n');
    reader
        .get_mut()
        .write_all(&ready_frame)
        .await
        .expect("写入插件 ready");
    reader.get_mut().flush().await.expect("刷新插件 ready");

    handshake_line.clear();
    let read_bytes = reader
        .read_line(&mut handshake_line)
        .await
        .expect("读取桥 registered 帧");
    assert!(read_bytes > 0, "桥在发送 registered 前关闭连接");
    let registered: Value =
        serde_json::from_str(handshake_line.trim_end()).expect("registered 帧必须是 JSON");
    assert_eq!(
        registered.get("type").and_then(Value::as_str),
        Some("registered"),
        "期待 registered 帧，实得：{registered}"
    );
    assert_ne!(
        registered.get("readOnly").and_then(Value::as_bool),
        Some(true),
        "v2 插件不得收到 v1 只读降级回执：{registered}"
    );
    assert_eq!(
        registered.get("nonce").and_then(Value::as_str),
        Some(nonce),
        "registered 帧 nonce 必须与 prepare 一致：{registered}"
    );

    let plugin_confirmations = Arc::clone(&confirmations);
    let task = tokio::spawn(async move {
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let Ok(request) = serde_json::from_str::<Value>(line.trim_end()) else {
                        continue;
                    };
                    if request.get("type").and_then(Value::as_str) != Some("confirm_session") {
                        continue;
                    }
                    plugin_confirmations.fetch_add(1, Ordering::SeqCst);
                    let request_id = request
                        .get("requestId")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let session_id = request
                        .get("sessionID")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let session_directory = request
                        .get("directory")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let reply = json!({
                        "type": "confirm_session_result",
                        "requestId": request_id,
                        "ok": true,
                        "session": {
                            "id": session_id,
                            "directory": session_directory,
                        },
                    });
                    let mut bytes = serde_json::to_vec(&reply).expect("编码桥确认回执");
                    bytes.push(b'\n');
                    if reader.get_mut().write_all(&bytes).await.is_err() {
                        break;
                    }
                    let _ = reader.get_mut().flush().await;
                }
            }
        }
    });
    PluginTask {
        task,
        confirmations,
    }
}

async fn wait_bridge_attached(state: &Arc<RemoteState>, incarnation: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let status = state.opencode_native.bridge_status().await;
        if status
            .as_ref()
            .and_then(|status| status.incarnation.as_deref())
            == Some(incarnation)
        {
            return;
        }
        if Instant::now() >= deadline {
            panic!("生产 Windows 桥未接受真实命名管道插件 hello：{status:?}");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

// ============================================================
// 产品路由夹具：真实窗口 + 真实 TCP 归属 + 内存配对/账本
// ============================================================

struct FirstSendFixture {
    // 字段按声明顺序析构：先停窗口/服务/插件，最后移除 temp home。
    window: WindowProcess,
    service: SendService,
    plugin: PluginTask,
    state: Arc<RemoteState>,
    app: Router,
    /// 本夹具当前 Hub 实际绑定并发布的监听所有者。
    listener_token: u64,
    home: PathBuf,
    session_id: String,
    directory: String,
    binding_token: String,
    /// 同一份内存库的 clone：重启夹具必须复用，不得新建第二个库。
    store: DeviceStore,
    /// 同一份隔离发现输入：重启后仍只指向本用例 temp home。
    discovery: DiscoveryInput,
    /// 两次 Hub 共用同一白名单；允许的 PID 仍读取真实进程启动时间。
    process_fact: LiveProcessFact,
    sources: Arc<FixtureSources>,
    /// 同一组会话卡；重启只换 Hub/Router，不重新发现会话。
    sessions: Arc<StdMutex<Vec<Session>>>,
    /// 同一隔离桥路径；重启复用持久 token 与确定性管道端点。
    bridge_paths: BridgePaths,
    /// 仅测试：冻结核验后、来源槽选择后、HTTP 读取前的同步点。
    #[cfg(feature = "opencode-coordinator-tests")]
    frozen_slot_selected_hold: Option<Arc<BridgeStartHold>>,
    /// 读完本帧、提交前的一次同步点（并发占槽改标负例用）。
    #[cfg(feature = "opencode-coordinator-tests")]
    frozen_post_read_hold: Option<Arc<BridgeStartHold>>,
    /// 首轮发送形态；重启后重装同一份逐操作夹具证据。
    case: Case,
    /// 重建后的 Hub 仍可由测试臂住冻结核验后的锁外同步点；生产恒 None。
    #[cfg(feature = "opencode-coordinator-tests")]
    frozen_verify_hold: Option<Arc<BridgeStartHold>>,
    _temp: tempfile::TempDir,
}

impl FirstSendFixture {
    /// 显式「进程重启」夹具：保留同一内存 DeviceStore、同一隔离 discovery、
    /// 仍在运行的真实窗口/服务进程与磁盘登记，先停掉旧桥并丢弃旧 Router/
    /// NativeHub，再按同一生产装配入口建立新 Hub/Router。
    ///
    /// 调用方在返回后必须**先做只读 verify**（不得先拉 view）：本夹具专门覆盖
    /// 「动作已保存、重启后由账本原目标重新发现原窗口/服务」的回读路径。
    /// 重启并重装写证据，**不装冻结核验闸**（冷缓存正例需要 worker 自然跑完）。
    async fn restart_router(self) -> Self {
        self.restart_router_inner(true, false, false).await
    }

    /// 重启并在冻结核验后装同步闸（凭据轮换负例用；调用方负责 release）。
    async fn restart_router_with_frozen_hold(self) -> Self {
        self.restart_router_inner(true, true, false).await
    }

    /// 额外臂住「来源槽选择后、HTTP 读取前」同步点；worker 的冻结核验闸仍需显式放行。
    async fn restart_router_with_slot_selected_hold(self) -> Self {
        let mut restarted = self.restart_router_with_frozen_hold().await;
        let hold = Arc::new(BridgeStartHold::new());
        restarted
            .state
            .opencode_native
            .arm_windows_frozen_slot_selected_hold_for_tests(&hold);
        restarted.frozen_slot_selected_hold = Some(hold);
        restarted
    }

    /// 额外臂住「读完本帧、提交前」同步点：让另一会话在 worker 读完之后才占槽。
    #[cfg(feature = "opencode-coordinator-tests")]
    async fn restart_router_with_post_read_hold(self) -> Self {
        let mut restarted = self.restart_router_with_frozen_hold().await;
        let post_read = Arc::new(BridgeStartHold::new());
        restarted
            .state
            .opencode_native
            .arm_windows_frozen_post_read_hold_for_tests(&post_read);
        restarted.frozen_post_read_hold = Some(post_read);
        restarted
    }

    async fn restart_router_with_write_evidence(self, write_evidence: bool) -> Self {
        self.restart_router_inner(write_evidence, false, false)
            .await
    }

    async fn restart_router_disk(self) -> Self {
        self.restart_router_inner(true, false, true).await
    }

    async fn restart_router_inner(
        self,
        write_evidence: bool,
        arm_frozen_hold: bool,
        reopen_disk: bool,
    ) -> Self {
        let Self {
            window,
            service,
            plugin,
            state,
            app,
            listener_token: _old_listener_token,
            home,
            session_id,
            directory,
            binding_token,
            store,
            discovery,
            process_fact,
            sources,
            sessions,
            bridge_paths,
            case,
            frozen_verify_hold: _old_frozen_verify_hold,
            frozen_slot_selected_hold: _old_frozen_slot_selected_hold,
            frozen_post_read_hold: _old_frozen_post_read_hold,
            _temp,
        } = self;

        // 显式拆旧运行面：先断测试插件，再走生产 shutdown 停桥（等待 worker
        // 退出并释放管道名），最后丢掉 Router/State，确保旧 NativeHub 不再被
        // 本夹具持有；不是让新旧 Hub 并存。
        drop(plugin);
        state.opencode_native.stop_bridge().await;
        assert!(
            state.opencode_native.bridge_status().await.is_none(),
            "重启前旧生产桥必须已停止"
        );
        drop(app);
        drop(state);
        let store = if reopen_disk {
            drop(store);
            let path = _temp.path().join("isolated-queue.db");
            assert!(path.is_file(), "磁盘重开只允许已有的隔离账本");
            let conn = rusqlite::Connection::open(&path).expect("重新打开隔离磁盘账本");
            DeviceStore::Owned(Arc::new(StdMutex::new(conn)))
        } else {
            store
        };

        let hub = NativeHub::with_explicit_sources_and_production_observation_for_tests(
            store.clone(),
            discovery.clone(),
            process_fact.clone(),
            Some(sources.explicit_sources()),
        );
        let frozen_verify_hold = Arc::new(BridgeStartHold::new());
        if arm_frozen_hold {
            hub.arm_windows_frozen_verify_hold_for_tests(&frozen_verify_hold);
        }
        // 与首轮同一份逐操作夹具证据：只让 Windows 动作读/核对入口可达。
        // 它不是发送放行；worker 命中冻结核验后的同步点后，本用例仍靠线上零写锁定结果。
        if write_evidence {
            hub.set_windows_send_evidence_for_tests(
                window.pid(),
                std::process::id(),
                matches!(case, Case::ExplicitB1),
            );
        }
        let listener_token = bind_isolated_http_listener(&hub).await;
        start_bridge_with_retry(&hub, &bridge_paths, &discovery, &process_fact).await;
        let sessions_for_state = sessions.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let (state, app) = assemble_remote_state(hub, store.clone(), sessions_for_state);

        let plugin = start_plugin(&bridge_paths, &directory, BRIDGE_INCARNATION_RESTART).await;
        wait_bridge_attached(&state, BRIDGE_INCARNATION_RESTART).await;

        Self {
            window,
            service,
            plugin,
            state,
            app,
            listener_token,
            home,
            session_id,
            directory,
            binding_token,
            store,
            discovery,
            process_fact,
            sources,
            sessions,
            bridge_paths,
            case,
            frozen_verify_hold: arm_frozen_hold.then_some(frozen_verify_hold),
            frozen_slot_selected_hold: None,
            frozen_post_read_hold: None,
            _temp,
        }
    }
}

/// 隔离夹具的 HTTP 监听：在测试 Hub 上经生产入口取得本任务令牌并完成真实回环
/// bind + 激活。listener 由 Hub 测试槽持有，不启动 axum serve，也不接触日常端口。
async fn bind_isolated_http_listener(hub: &NativeHub) -> u64 {
    let token = hub.reserve_listener_token_for_tests();
    assert!(token != 0, "测试 Hub 必须能从生产入口取得监听令牌");
    hub.bind_http_listener_for_tests("127.0.0.1", 0, token)
        .await
        .expect("隔离回环 listener 必须绑定成功");
    assert_eq!(
        hub.listener_token_for_tests(),
        token,
        "绑定成功后该令牌必须已发布为当前在线监听"
    );
    token
}

/// 同一路径重启生产桥：旧 runtime `shutdown` 后 Windows 管道名释放有一个
/// 短暂窗口；只对「bind a private pipe」做有界重试，其他错误立即失败，避免把
/// 真实接线问题伪装成清理时序。
async fn start_bridge_with_retry(
    hub: &NativeHub,
    paths: &BridgePaths,
    discovery: &DiscoveryInput,
    process_fact: &LiveProcessFact,
) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match hub
            .start_bridge_with(paths.clone(), discovery.clone(), Arc::clone(process_fact))
            .await
        {
            Ok(()) => return,
            Err(error) if error.contains("bind a private pipe") && Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Err(error) => panic!("重启后在同一隔离根启动生产 Windows 桥失败：{error}"),
        }
    }
}

// 取证测试独立装配 Hub，绝不调用首发夹具的测试写准入接口。
async fn winclose_task_1_readonly_evidence(case: Case, registered_explicit: bool) {
    let _serial = fixture_serial_guard().await;
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let project = temp.path().join("project");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    let project = project.canonicalize().unwrap();
    let directory = project.to_string_lossy().into_owned();
    let service_tag = if registered_explicit { "a" } else { case.tag() };
    let service = SendService::start(service_tag, case.session_id(), &directory).await;
    if matches!(case, Case::RegisteredA | Case::ExplicitRegisteredB1) || registered_explicit {
        register_registered_service(&home, &service);
    }
    if registered_explicit {
        service.accept_additional_password(FAKE_EXPLICIT_PASSWORD);
    }
    let target = match case {
        Case::RegisteredA => ServiceTarget::Ordinary {
            endpoint: service.endpoint().to_string(),
        },
        Case::ExplicitB1 | Case::ExplicitRegisteredB1 => ServiceTarget::Explicit {
            endpoint: service.endpoint().to_string(),
            session_id: case.session_id().to_string(),
        },
    };
    let sources = FixtureSources::new();
    let mut window = WindowProcess::spawn(
        fixture_executable(),
        &home,
        case.boot(),
        case.session_id(),
        &directory,
        target,
    )
    .await;
    window.wait_registration(&home).await;
    let explicit = matches!(case, Case::ExplicitB1 | Case::ExplicitRegisteredB1).then(|| {
        (
            case.session_id().to_string(),
            service.endpoint().to_string(),
            window.argv().to_vec(),
        )
    });
    register_fixture_window(&mut window, &sources, explicit);
    let store = fixture_store();
    let discovery = DiscoveryInput {
        state_file: home.join(".local/state/opencode/service.json"),
        home: home.clone(),
    };
    let (state, app) = build_remote_state_with_store(
        store.clone(),
        discovery.clone(),
        sources.process_fact(),
        &sources,
        vec![session_with_pid(
            case.session_id(),
            AgentType::OpenCode,
            &project,
            window.pid(),
        )],
    );
    assert!(
        state
            .opencode_native
            .windows_native_entry_available_for_tests(),
        "已有登记时入口应可用；夹具构建仍须逐项准入"
    );
    let view = wait_view(&app, &home, &sources, case.session_id()).await;
    let evidence = view
        .get("windowsAdmissionEvidence")
        .and_then(Value::as_object)
        .expect("已认证的逐窗只读视图必须包含取证信息");
    let allowed = [
        "version",
        "launchForm",
        "serviceTopology",
        "tuiSha256",
        "serviceSha256",
        "contractSha256",
        "operations",
        "bridge",
        "bridgeReason",
        "ownership",
        "generationReady",
    ];
    for key in evidence.keys() {
        assert!(allowed.contains(&key.as_str()), "取证字段不在白名单: {key}");
    }
    for key in allowed {
        if key != "bridgeReason" {
            assert!(evidence.contains_key(key), "缺少取证字段: {key}");
        }
    }
    assert_eq!(evidence["version"].as_u64(), Some(1));
    assert_eq!(
        evidence["launchForm"].as_str(),
        Some(match case {
            Case::RegisteredA => "managed",
            Case::ExplicitB1 | Case::ExplicitRegisteredB1 => "explicit",
        })
    );
    assert_eq!(
        evidence["serviceTopology"].as_str(),
        Some(
            if matches!(case, Case::RegisteredA | Case::ExplicitRegisteredB1) || registered_explicit
            {
                "registered"
            } else {
                "independent"
            }
        )
    );
    assert!(["confirmed", "absent", "failed"].contains(&evidence["bridge"].as_str().unwrap()));
    if let Some(reason) = evidence.get("bridgeReason") {
        let reason = reason.as_str().expect("桥失败原因必须是字符串");
        assert!(
            [
                "bridge_peer_absent",
                "directory_check_timeout",
                "session_directory_invalid",
                "peer_changed",
                "send_failed",
                "reply_unavailable",
                "reply_invalid",
                "reply_mismatch",
                "session_not_confirmed",
                "confirmation_timeout",
            ]
            .contains(&reason),
            "桥失败原因必须是稳定 code: {reason}"
        );
        assert!(
            !reason.contains([':', '/', '\\']) && !reason.bytes().any(|byte| byte.is_ascii_digit())
        );
    }
    // 本夹具没有启动桥 runtime，因此没有失败原因。
    assert_eq!(evidence["bridge"].as_str(), Some("absent"));
    assert!(!evidence.contains_key("bridgeReason"));

    // 已启动桥但没有插件时，取证应暴露稳定的 peer 缺席原因。
    let bridge_paths = BridgePaths::in_dir(temp.path().join("evidence-bridge"));
    // 生产桥只能发布给已绑定监听的任务：本取证夹具没有 serve，但发布终验仍要求
    // 进程级监听令牌在线；先绑定隔离回环 listener，桥才能启动。
    bind_isolated_http_listener(&state.opencode_native).await;
    start_bridge_with_retry(
        &state.opencode_native,
        &bridge_paths,
        &discovery,
        &sources.process_fact(),
    )
    .await;
    let failed_view = wait_view(&app, &home, &sources, case.session_id()).await;
    let failed_evidence = failed_view
        .get("windowsAdmissionEvidence")
        .and_then(Value::as_object)
        .expect("桥确认失败时仍应返回取证信息");
    assert_eq!(failed_evidence["bridge"].as_str(), Some("failed"));
    assert_eq!(
        failed_evidence["bridgeReason"].as_str(),
        Some("bridge_peer_absent")
    );
    assert!(["verified", "unverified"].contains(&evidence["ownership"].as_str().unwrap()));
    assert!(evidence["generationReady"].is_boolean());
    for key in ["tuiSha256", "serviceSha256", "contractSha256"] {
        let value = &evidence[key];
        if key != "contractSha256" && value.is_null() {
            continue;
        }
        let sha = value.as_str().expect("摘要必须是字符串或允许的 null");
        assert!(
            sha.len() == 64
                && sha
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "摘要必须是小写 SHA-256"
        );
    }
    let operations = evidence["operations"]
        .as_array()
        .expect("逐操作证据必须是数组");
    let read_operations = ["read_messages", "read_agents", "read_inbox", "read_pending"];
    // 附件随 send 发送，steer 对应 promote_inbox，批准对应 permission_once/always。
    let write_operations = [
        "send",
        "retract",
        "promote_inbox",
        "permission_once",
        "permission_reject",
        "answer_group",
        "stop_session",
        "set_agent",
        "permission_always",
    ];
    assert_eq!(
        operations.len(),
        read_operations.len() + write_operations.len()
    );
    for name in read_operations.iter().chain(write_operations.iter()) {
        let matches: Vec<_> = operations
            .iter()
            .filter(|item| item["operation"].as_str() == Some(*name))
            .collect();
        assert_eq!(matches.len(), 1, "操作必须恰出现一次: {name}");
        let item = matches[0].as_object().expect("操作证据必须是对象");
        let fields = [
            "operation",
            "contractSupported",
            "admissionRecorded",
            "allowed",
        ];
        assert_eq!(item.len(), fields.len());
        for field in fields {
            assert!(item.contains_key(field), "操作证据缺少字段: {field}");
        }
        let supported = item["contractSupported"]
            .as_bool()
            .expect("契约支持必须是布尔值");
        assert_eq!(
            item["admissionRecorded"].as_bool(),
            Some(false),
            "空登记表不得记录准入: {name}"
        );
        assert_eq!(
            item["allowed"].as_bool(),
            Some(read_operations.contains(name) && supported),
            "空登记表下操作放行错误: {name}"
        );
    }
    let (status, _) = call(
        &app,
        view_with_expected_binding(case.session_id(), "wrong-window-binding"),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "失配绑定不得返回取证视图");
    let serialized = serde_json::to_string(evidence).unwrap();
    let lower = serialized.to_ascii_lowercase();
    for forbidden in [
        "http://",
        "https://",
        "127.0.0.1",
        "password",
        "token",
        "secret",
        "credential",
        "authorization",
        "pid",
    ] {
        assert!(
            !lower.contains(forbidden),
            "取证信息包含禁用地址或敏感字段: {forbidden}"
        );
    }
    let escaped_directory = serde_json::to_string(&directory).unwrap();
    let escaped_home = serde_json::to_string(&home.to_string_lossy()).unwrap();
    for secret in [
        service.endpoint(),
        directory.as_str(),
        case.session_id(),
        case.boot(),
        FAKE_REGISTERED_PASSWORD,
        FAKE_EXPLICIT_PASSWORD,
        COOKIE,
        escaped_directory.trim_matches('"'),
        escaped_home.trim_matches('"'),
    ] {
        assert!(
            !serialized.contains(secret),
            "取证信息泄露隔离夹具中的敏感值"
        );
    }
    let port = service
        .endpoint()
        .rsplit(':')
        .next()
        .unwrap()
        .parse::<u64>()
        .unwrap();
    assert!(
        !serialized.contains(&format!(":{port}")),
        "取证信息泄露监听端口"
    );
    fn assert_no_numeric_identity(value: &Value, identities: &[u64]) {
        match value {
            Value::Number(number) => assert!(
                !number.as_u64().is_some_and(|n| identities.contains(&n)),
                "取证信息泄露 PID 或端口数字"
            ),
            Value::String(text) => assert!(
                !text
                    .parse::<u64>()
                    .ok()
                    .is_some_and(|n| identities.contains(&n)),
                "取证信息泄露 PID 或端口字符串"
            ),
            Value::Array(values) => {
                for value in values {
                    assert_no_numeric_identity(value, identities);
                }
            }
            Value::Object(values) => {
                for value in values.values() {
                    assert_no_numeric_identity(value, identities);
                }
            }
            _ => {}
        }
    }
    assert_no_numeric_identity(
        &Value::Object(evidence.clone()),
        &[u64::from(window.pid()), u64::from(std::process::id()), port],
    );
    for table in ["opencode_native_routes", "opencode_native_pinned_windows"] {
        assert_eq!(
            legacy_window_table_count(&store, table, None),
            0,
            "只读取证不得写入 {table}"
        );
    }
    store.with(|conn| {
        for table in [
            "opencode_windows_window_routes",
            "opencode_native_claims",
            "opencode_native_actions",
            "opencode_action_arbitration",
            "inject_queue",
            "write_audit",
        ] {
            let count: i64 = conn
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(count, 0, "只读取证不得写入 {table}");
        }
    });
    assert!(service.requests() > 0, "必须实际读取隔离服务");
    assert_eq!(service.writes(), 0, "只读取证不得发业务写");
}

#[tokio::test]
async fn winclose_task_1_managed_a_publishes_readonly_evidence_without_claim() {
    winclose_task_1_readonly_evidence(Case::RegisteredA, false).await;
}

#[tokio::test]
async fn winclose_task_1_registered_b1_publishes_readonly_evidence_without_claim() {
    winclose_task_1_readonly_evidence(Case::ExplicitB1, true).await;
}

#[tokio::test]
async fn winclose_task_1_independent_b1_publishes_readonly_evidence_without_claim() {
    winclose_task_1_readonly_evidence(Case::ExplicitB1, false).await;
}

async fn start_case(case: Case) -> FirstSendFixture {
    start_case_with_reconnect(case, false).await
}

/// `reconnect=true` 时窗口在服务连接被关闭后按同一端点重连；只用于同端口
/// listener 换代用例，其他用例保持原有单连接行为。
async fn start_case_with_reconnect(case: Case, reconnect: bool) -> FirstSendFixture {
    start_case_with_agent_contract(case, reconnect, false).await
}

async fn start_case_with_agent_contract(
    case: Case,
    reconnect: bool,
    agents: bool,
) -> FirstSendFixture {
    start_case_with_storage(case, reconnect, agents, false).await
}

async fn start_case_with_storage(
    case: Case,
    reconnect: bool,
    agents: bool,
    disk: bool,
) -> FirstSendFixture {
    start_case_with_agent_write(case, reconnect, agents, disk, false).await
}

async fn start_case_with_agent_write(
    case: Case,
    reconnect: bool,
    agents: bool,
    disk: bool,
    writable_agents: bool,
) -> FirstSendFixture {
    start_case_inner(case, reconnect, agents, disk, writable_agents, false)
        .await
        .0
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AdmissionFixture {
    Injected,
    Production,
}

async fn production_case(case: Case) -> FirstSendFixture {
    start_case_with_policy(
        case,
        false,
        true,
        false,
        true,
        false,
        AdmissionFixture::Production,
    )
    .await
    .0
}

#[tokio::test]
async fn per_op_view_is_read_only() {
    let _serial = fixture_serial_guard().await;
    let f = production_case(Case::RegisteredA).await;
    assert!(!f.binding_token.is_empty());
    assert_eq!(f.service.writes(), 0);
    assert_eq!(f.service.prompt_posts(), 0);
}

#[tokio::test]
async fn per_op_unregistered_managed_view_allows_queue() {
    let _serial = fixture_serial_guard().await;
    let f = production_case(Case::RegisteredA).await;
    let view = wait_view(&f.app, &f.home, &f.sources, &f.session_id).await;
    let evidence = &view["windowsAdmissionEvidence"];
    assert_eq!(evidence["bridge"], "confirmed");
    assert_eq!(evidence["ownership"], "verified");
    let send = evidence["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|op| op["operation"] == "send")
        .unwrap();
    assert_eq!(send["admissionRecorded"], false);
    assert_eq!(send["allowed"], true);
    assert_eq!(f.service.writes(), 0);
}

#[tokio::test]
async fn per_op_explicit_topologies_stay_read_only() {
    let _serial = fixture_serial_guard().await;
    for (case, topology) in [
        (Case::ExplicitB1, "independent"),
        (Case::ExplicitRegisteredB1, "registered"),
    ] {
        let f = production_case(case).await;
        let view = wait_view(&f.app, &f.home, &f.sources, &f.session_id).await;
        let evidence = &view["windowsAdmissionEvidence"];
        let ops = evidence["operations"].as_array().unwrap();
        assert_eq!(evidence["launchForm"], "explicit", "{case:?}");
        assert_eq!(evidence["serviceTopology"], topology, "{case:?}");
        assert_eq!(evidence["generationReady"], true, "{case:?}");
        assert_eq!(evidence["bridge"], "confirmed", "{case:?}");
        assert_eq!(evidence["ownership"], "verified", "{case:?}");
        let send = ops.iter().find(|op| op["operation"] == "send").unwrap();
        assert_eq!(send["contractSupported"], true, "{case:?}");
        let read = ops
            .iter()
            .find(|op| op["operation"] == "read_messages")
            .unwrap();
        assert_eq!(read["allowed"], true, "{case:?}");
        for op in ops {
            let name = op["operation"].as_str().unwrap();
            let read_only = matches!(
                name,
                "read_messages" | "read_agents" | "read_inbox" | "read_pending"
            );
            if !read_only {
                assert_eq!(op["allowed"], false, "{case:?} {name}");
                assert_eq!(op["admissionRecorded"], false, "{case:?} {name}");
            }
        }

        // 使用当前视图的有效绑定与修订，防止误把旧点击、断桥或缺契约当成准入拒绝。
        let id = "act_b1_production_denied";
        let token = view["bindingToken"].as_str().unwrap();
        let body = send_body(&f.session_id, token, id, "no production B1 write");
        let (status, text) = post_at_view(&f, &view, body).await;
        assert_eq!(status, StatusCode::CONFLICT, "{case:?}");
        let error = json(&text);
        assert_eq!(error["error"], "OC_GATE_SEMANTICS_UNPROVEN", "{case:?}");
        assert_eq!(
            error["reasonCode"], "OC_GATE_SEMANTICS_UNPROVEN",
            "{case:?}"
        );
        let stages = error["connectivityStages"].as_array().unwrap();
        assert_eq!(stages.len(), 8);
        assert_eq!(stages[7]["id"], "S8");
        assert_eq!(stages[7]["status"], "fail");
        assert_eq!(stages[7]["reasonCode"], "preflight_blocked");
        // 与只读取证用例相同，视图已初始化逐窗表。拒绝不能留下认领或待派发项。
        for table in [
            "opencode_windows_window_routes",
            "opencode_native_actions",
            "opencode_outbox",
            "inject_queue",
        ] {
            let count: i64 = f
                .store
                .with(|conn| {
                    conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                        row.get(0)
                    })
                })
                .unwrap();
            assert_eq!(count, 0, "{case:?} {table}");
        }
        assert_no_legacy_window_writes(&f);
        assert_eq!(f.service.prompt_posts(), 0, "{case:?}");
        assert_eq!(f.service.writes(), 0, "{case:?}");
    }
}

#[tokio::test]
async fn per_op_absent_bridge_keeps_every_remote_write_false() {
    let _serial = fixture_serial_guard().await;
    let f = production_case(Case::RegisteredA).await;
    let FirstSendFixture {
        plugin,
        app,
        home,
        sources,
        session_id,
        service,
        ..
    } = f;
    drop(plugin);
    tokio::time::sleep(Duration::from_millis(150)).await;
    let view = wait_view(&app, &home, &sources, &session_id).await;
    let evidence = &view["windowsAdmissionEvidence"];
    assert_ne!(evidence["bridge"], "confirmed");
    for op in evidence["operations"].as_array().unwrap() {
        let name = op["operation"].as_str().unwrap();
        let read_only = matches!(
            name,
            "read_messages" | "read_agents" | "read_inbox" | "read_pending"
        );
        if !read_only {
            assert_eq!(
                op["allowed"], false,
                "{name} when bridge={}",
                evidence["bridge"]
            );
        }
    }
    assert_eq!(service.writes(), 0);
}

fn check_pending_projection(view: &serde_json::Value, expected: bool) {
    assert_eq!(view["capabilities"]["send"]["allowed"], expected);
    assert_eq!(view["capabilities"]["answer_group"]["allowed"], false);
    assert_eq!(view["capabilities"]["permission_once"]["allowed"], true);
    assert_eq!(view["bindingRequired"], false);
}

#[tokio::test]
async fn per_op_partial_read_source_failure_isolates_unrelated_sections() {
    let _serial = fixture_serial_guard().await;
    let f = production_case(Case::RegisteredA).await;
    let sid = f.session_id.clone();
    f.service.seed_assistant_message("msg-t3-ok", "正文仍可读");
    *f.service.state.inbox.lock().unwrap() = vec![json!({
        "type": "user",
        "id": "inb-t3-1",
        "delivery": "queue",
        "text": "排队项仍可读",
    })];

    // 1. messages 500：视图仍 200，不能伪装成 idle，也不能把整份视图丢掉
    *f.service.state.messages_fault.lock().unwrap() = Some(ReadFault::Http500);
    let view = wait_view(&f.app, &f.home, &f.sources, &sid).await;
    assert_eq!(view["sessionId"].as_str(), Some(sid.as_str()));
    assert_eq!(
        view["complete"], false,
        "messages 500 不得标记 complete=true: {view}"
    );
    assert_ne!(
        view["runtimeState"].as_str(),
        Some("idle"),
        "messages 500 不得伪装成 idle: {view}"
    );
    assert_eq!(
        view["inbox"].as_array().map(|items| items.len()),
        Some(1),
        "messages 500 不得影响 inbox 读取: {view}"
    );
    *f.service.state.messages_fault.lock().unwrap() = None;

    // 2. inbox 500：视图仍 200，正文仍可读，不能伪装成已撤回/空队列
    *f.service.state.inbox_fault.lock().unwrap() = Some(ReadFault::Http500);
    let view = wait_view(&f.app, &f.home, &f.sources, &sid).await;
    let body = serde_json::to_string(&view).unwrap();
    assert!(
        body.contains("正文仍可读"),
        "inbox 500 不得丢弃正文: {view}"
    );
    assert!(
        view.get("inboxUnavailable")
            .and_then(Value::as_str)
            .is_some(),
        "inbox 500 必须显式标出 inboxUnavailable: {view}"
    );
    *f.service.state.inbox_fault.lock().unwrap() = None;

    // 3. forms 500：权限仍可读，formsUnavailable 标出，send 被阻断
    *f.service.state.forms_http_fault.lock().unwrap() = Some(ReadFault::Http500);
    let view = wait_view(&f.app, &f.home, &f.sources, &sid).await;
    let body = serde_json::to_string(&view).unwrap();
    assert!(
        body.contains("正文仍可读"),
        "forms 500 不得丢弃正文: {view}"
    );
    assert!(
        view.get("formsUnavailable")
            .and_then(Value::as_str)
            .is_some(),
        "forms 500 必须标出 formsUnavailable: {view}"
    );
    assert!(
        view.get("permissionsUnavailable").is_none() || view["permissionsUnavailable"].is_null(),
        "forms 500 不得污染 permissionsUnavailable: {view}"
    );
    check_pending_projection(&view, false);
    *f.service.state.forms_http_fault.lock().unwrap() = None;

    // 4. permissions 500：表单仍可读，permissionsUnavailable 标出
    *f.service.state.permissions_http_fault.lock().unwrap() = Some(ReadFault::Http500);
    let view = wait_view(&f.app, &f.home, &f.sources, &sid).await;
    let body = serde_json::to_string(&view).unwrap();
    assert!(
        body.contains("正文仍可读"),
        "permissions 500 不得丢弃正文: {view}"
    );
    assert!(
        view.get("permissionsUnavailable")
            .and_then(Value::as_str)
            .is_some(),
        "permissions 500 必须标出 permissionsUnavailable: {view}"
    );
    assert!(
        view.get("formsUnavailable").is_none() || view["formsUnavailable"].is_null(),
        "permissions 500 不得污染 formsUnavailable: {view}"
    );
    *f.service.state.permissions_http_fault.lock().unwrap() = None;

    // 5. agents 500：视图仍 200，正文仍可读
    *f.service.state.agents_fault.lock().unwrap() = Some(ReadFault::Http500);
    let view = wait_view(&f.app, &f.home, &f.sources, &sid).await;
    let body = serde_json::to_string(&view).unwrap();
    assert!(
        body.contains("正文仍可读"),
        "agents 500 不得丢弃正文: {view}"
    );
    assert_eq!(f.service.writes(), 0);
}

#[tokio::test]
async fn per_op_missing_form_submit_contract_keeps_send_and_permission_allowed() {
    let _serial = fixture_serial_guard().await;
    let f = production_case(Case::RegisteredA).await;
    let sid = f.session_id.clone();

    // 仅移除表单提交契约（/api/session/{sessionID}/form/{formID}/reply），保留其它契约。
    let mut contract = f.service.contract();
    if let Some(paths) = contract.get_mut("paths").and_then(Value::as_object_mut) {
        paths.remove("/api/session/{sessionID}/form/{formID}/reply");
    }
    f.service.set_contract(contract);

    let view = wait_view(&f.app, &f.home, &f.sources, &sid).await;
    check_pending_projection(&view, true);
    assert_eq!(
        view["capabilities"]["answer_group"]["reasonCode"].as_str(),
        Some("OC_CONTRACT_MISSING")
    );
    assert_eq!(
        view["operationDecisions"]["answer_group"]["compatibility"].as_str(),
        Some("unsupported")
    );
    assert_eq!(f.service.writes(), 0);
}

async fn start_case_inner(
    case: Case,
    reconnect: bool,
    agents: bool,
    disk: bool,
    writable_agents: bool,
    arm_stop: bool,
) -> (
    FirstSendFixture,
    Option<
        Arc<multi_agents_manager_lib::services::opencode_native::projection::ClaimPostCommitHold>,
    >,
) {
    start_case_with_policy(
        case,
        reconnect,
        agents,
        disk,
        writable_agents,
        arm_stop,
        AdmissionFixture::Injected,
    )
    .await
}

async fn start_case_with_policy(
    case: Case,
    reconnect: bool,
    agents: bool,
    disk: bool,
    writable_agents: bool,
    arm_stop: bool,
    policy: AdmissionFixture,
) -> (
    FirstSendFixture,
    Option<
        Arc<multi_agents_manager_lib::services::opencode_native::projection::ClaimPostCommitHold>,
    >,
) {
    // 调用方必须已持有 `fixture_serial_guard`：这里清空的是整个测试进程共用的
    // 生产观察状态，只能在串行区内重置，避免踩到同二进制其它用例的窗口观察。
    reset_observation_state_for_tests();
    let temp = tempfile::tempdir().expect("创建首条发送 tempdir");
    let home = temp.path().join("home");
    std::fs::create_dir_all(&home).expect("创建隔离 home");
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).expect("创建夹具项目目录");
    let project = project.canonicalize().expect("夹具项目目录 realpath");
    let directory = project.to_string_lossy().into_owned();

    let service = SendService::start_with_agent_write(
        case.tag(),
        case.session_id(),
        &directory,
        agents,
        writable_agents,
    )
    .await;
    let state_file = home.join(".local/state/opencode/service.json");
    if matches!(case, Case::ExplicitRegisteredB1) {
        register_registered_service(&home, &service);
    }
    let target = match case {
        Case::RegisteredA => {
            register_registered_service(&home, &service);
            ServiceTarget::Ordinary {
                endpoint: service.endpoint().to_string(),
            }
        }
        Case::ExplicitB1 | Case::ExplicitRegisteredB1 => ServiceTarget::Explicit {
            endpoint: service.endpoint().to_string(),
            session_id: case.session_id().to_string(),
        },
    };
    let sources = FixtureSources::new();
    let mut window = if reconnect {
        WindowProcess::spawn_reconnecting(
            fixture_executable(),
            &home,
            case.boot(),
            case.session_id(),
            &directory,
            target,
        )
        .await
    } else {
        WindowProcess::spawn(
            fixture_executable(),
            &home,
            case.boot(),
            case.session_id(),
            &directory,
            target,
        )
        .await
    };
    window.wait_registration(&home).await;
    let explicit = matches!(case, Case::ExplicitB1 | Case::ExplicitRegisteredB1).then(|| {
        (
            case.session_id().to_string(),
            service.endpoint().to_string(),
            window.argv().to_vec(),
        )
    });
    register_fixture_window(&mut window, &sources, explicit);
    let pid = window.pid();

    let discovery = DiscoveryInput {
        state_file,
        home: home.clone(),
    };
    let process_fact = sources.process_fact();
    let session = session_with_pid(case.session_id(), AgentType::OpenCode, &project, pid);
    let store = if disk {
        let conn = rusqlite::Connection::open(temp.path().join("isolated-queue.db"))
            .expect("打开隔离磁盘账本");
        multi_agents_manager_lib::database::schema::init(&conn).expect("初始化隔离 schema");
        multi_agents_manager_lib::database::migration::migrate(&conn).expect("迁移隔离 schema");
        let store = DeviceStore::Owned(Arc::new(StdMutex::new(conn)));
        seed_fixture_store(&store);
        store
    } else {
        fixture_store()
    };
    let (state, app, stop_hold) = if arm_stop {
        let mut hub = NativeHub::with_explicit_sources_and_production_observation_for_tests(
            store.clone(),
            discovery.clone(),
            process_fact.clone(),
            Some(sources.explicit_sources()),
        );
        let hold = hub.arm_claim_post_commit_hold_for_tests();
        let (state, app) = assemble_remote_state(hub, store.clone(), vec![session.clone()]);
        (state, app, Some(hold))
    } else {
        let (state, app) = build_remote_state_with_store(
            store.clone(),
            discovery.clone(),
            process_fact.clone(),
            &sources,
            vec![session.clone()],
        );
        (state, app, None)
    };

    // 仅夹具的逐操作证据：三元组必须与生产绑定逐字一致。
    // `window_pid` 是真实 TUI 子进程；`peer.pid` 来自 `windows_target` 对窗口
    // ESTABLISHED 连接的反向元组核对，而合成服务 listener 就在本测试进程内，
    // 所以接受方 PID 就是 `std::process::id()`。`explicit` 与生产 source parser
    // 同源：登记服务为 false，独立 B1 走 argv + 进程环境凭据为 true。
    // Production 策略下清空隔离 Hub 与进程共享的测试证据槽，绝不注入。
    if policy == AdmissionFixture::Injected {
        use multi_agents_manager_lib::services::opencode_native::types::NativeOperationId;
        state
            .opencode_native
            .set_windows_operation_evidence_for_tests(
                pid,
                std::process::id(),
                matches!(case, Case::ExplicitB1),
                &[
                    NativeOperationId::Send,
                    NativeOperationId::PermissionOnce,
                    NativeOperationId::PermissionReject,
                    NativeOperationId::AnswerGroup,
                    NativeOperationId::StopSession,
                    NativeOperationId::SetAgent,
                ],
            );
    } else {
        state
            .opencode_native
            .clear_windows_test_evidence_for_tests();
    }

    // 先证明产品只读入口可用，再启动真实桥/插件；这样视图失败与桥失败可区分，
    // 也不会让夹具基础设施先于产品入口掩盖红灯位置。
    let view = wait_view(&app, &home, &sources, case.session_id()).await;
    view.get("bindingToken")
        .and_then(Value::as_str)
        .expect("Windows view 必须发布 bindingToken");

    // 真实 Windows 私有桥：生产桥梁代码 + 生产 NDJSON 协议，测试侧只做插件替身。
    // 桥的最终发布要求本任务持有已激活的 HTTP 监听令牌；先在同一隔离 Hub 上
    // 建立真实回环 listener（不启动 serve/GUI），再起桥。
    let listener_token = bind_isolated_http_listener(&state.opencode_native).await;
    let bridge_paths = BridgePaths::in_dir(temp.path().join("bridge"));
    state
        .opencode_native
        .start_bridge_with(
            bridge_paths.clone(),
            discovery.clone(),
            process_fact.clone(),
        )
        .await
        .expect("在隔离 temp 根启动生产 Windows 桥");
    let plugin = start_plugin(&bridge_paths, &directory, BRIDGE_INCARNATION).await;
    wait_bridge_attached(&state, BRIDGE_INCARNATION).await;
    start_opencode_outbox(&state, listener_token);
    if state.opencode_native.windows_text_send_supported() {
        tokio::time::timeout(Duration::from_secs(5), async {
            while !state.opencode_native.windows_bound_ready_for_tests() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("Windows outbox worker 在 5 秒内未就绪");
    }
    if policy == AdmissionFixture::Production {
        state
            .opencode_native
            .assert_windows_test_evidence_empty_for_tests();
    }
    // 桥与 worker 就绪后重新发布视图，登记完整窗口身份的本地队列凭据。
    let view = wait_view(&app, &home, &sources, case.session_id()).await;
    let binding_token = view
        .get("bindingToken")
        .and_then(Value::as_str)
        .expect("Windows view 必须发布 bindingToken")
        .to_string();

    (
        FirstSendFixture {
            window,
            service,
            plugin,
            state,
            app,
            listener_token,
            home,
            session_id: case.session_id().to_string(),
            directory,
            binding_token,
            store,
            discovery,
            process_fact,
            sources,
            sessions: Arc::new(StdMutex::new(vec![session])),
            bridge_paths,
            case,
            frozen_verify_hold: None,
            frozen_slot_selected_hold: None,
            frozen_post_read_hold: None,
            _temp: temp,
        },
        stop_hold,
    )
}

// ============================================================
// 同 PID plugin boot 可变的窗口夹具 + 带认领前闸的 BootSwitchFixture
// ============================================================

struct BootObserverState {
    pid: AtomicU32,
    boot: StdMutex<String>,
    session_id: String,
    directory: String,
}

struct BootObserver {
    port: u16,
    state: Arc<BootObserverState>,
    task: tokio::task::JoinHandle<()>,
}

impl BootObserver {
    async fn start(boot: &str, session_id: &str, directory: &str) -> Self {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind boot observer");
        let port = listener.local_addr().expect("boot observer 地址").port();
        let state = Arc::new(BootObserverState {
            pid: AtomicU32::new(0),
            boot: StdMutex::new(boot.to_string()),
            session_id: session_id.to_string(),
            directory: directory.to_string(),
        });
        let app = Router::new()
            .route("/health", get(boot_health))
            .route("/current", get(boot_current))
            .with_state(Arc::clone(&state));
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self { port, state, task }
    }

    fn set_pid(&self, pid: u32) {
        self.state.pid.store(pid, Ordering::SeqCst);
    }

    fn set_boot(&self, boot: &str) {
        *self.state.boot.lock().unwrap() = boot.to_string();
    }

    fn port(&self) -> u16 {
        self.port
    }
}

impl Drop for BootObserver {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn boot_health(State(state): State<Arc<BootObserverState>>) -> Json<Value> {
    let boot = state.boot.lock().unwrap().clone();
    Json(json!({
        "pid": state.pid.load(Ordering::SeqCst),
        "boot": boot,
        "ok": true,
    }))
}

async fn boot_current(State(state): State<Arc<BootObserverState>>) -> Json<Value> {
    let boot = state.boot.lock().unwrap().clone();
    Json(json!({
        "pid": state.pid.load(Ordering::SeqCst),
        "boot": boot,
        "route": {
            "type": "session",
            "sessionID": state.session_id.clone(),
            "directory": state.directory.clone(),
        },
    }))
}

/// 真实 `opencode.exe` 子进程 + 可变 boot 的 observer/registration；PID 不变，
/// 只切换 plugin boot（同 PID reload 形态）。
struct BootSwitchWindow {
    child: Child,
    pid: u32,
    boot: StdMutex<String>,
    observer: BootObserver,
    registration: PathBuf,
    sources: Arc<FixtureSources>,
}

impl BootSwitchWindow {
    async fn spawn(
        exe: &StdPath,
        home: &StdPath,
        boot: &str,
        session_id: &str,
        directory: &str,
        endpoint: &str,
        sources: Arc<FixtureSources>,
    ) -> Self {
        let observer = BootObserver::start(boot, session_id, directory).await;
        let mut command = Command::new(exe);
        command
            .arg("--tuvis-observer-port")
            .arg(observer.port().to_string())
            .arg("--tuvis-boot")
            .arg(boot)
            .arg("--tuvis-home")
            .arg(home)
            .arg("--tuvis-connect")
            .arg(endpoint)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            command.creation_flags(0x0800_0000);
        }
        let child = command
            .spawn()
            .expect("启动 boot-switch opencode.exe fixture");
        let pid = child.id();
        observer.set_pid(pid);
        sources.add_window(pid, None);
        let registration = home
            .join(".tuvis")
            .join("opencode-tui")
            .join(format!("{pid}.json"));
        Self {
            child,
            pid,
            boot: StdMutex::new(boot.to_string()),
            observer,
            registration,
            sources,
        }
    }

    fn pid(&self) -> u32 {
        self.pid
    }

    fn boot(&self) -> String {
        self.boot.lock().unwrap().clone()
    }

    fn observer_port(&self) -> u16 {
        self.observer.port()
    }

    async fn wait_registration(&self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Ok(bytes) = std::fs::read(&self.registration) {
                if let Ok(value) = serde_json::from_slice::<Value>(&bytes) {
                    let boot = self.boot();
                    let matches = value.get("pid").and_then(Value::as_u64)
                        == Some(u64::from(self.pid))
                        && value.get("boot").and_then(Value::as_str) == Some(boot.as_str())
                        && value.get("port").and_then(Value::as_u64)
                            == Some(u64::from(self.observer_port()));
                    if matches {
                        return;
                    }
                }
            }
            if Instant::now() >= deadline {
                panic!(
                    "boot-switch 窗口 {} 未在 10s 内发布 registration：{}",
                    self.pid,
                    self.registration.display()
                );
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// 同 PID 插件 reload：observer `/health`+`/current` 与 registration 同步换 boot。
    fn set_boot(&self, boot: &str) {
        *self.boot.lock().unwrap() = boot.to_string();
        self.observer.set_boot(boot);
        let at = chrono::Utc::now().timestamp_millis();
        let body = json!({
            "pid": self.pid,
            "boot": boot,
            "port": self.observer.port(),
            "at": at,
        })
        .to_string();
        // 测试夹具独占该临时 registration；直接覆盖避免 Windows rename-over-existing
        // 的平台差异。采集在写完后串行执行。
        std::fs::write(&self.registration, body).expect("发布 boot 变化 registration");
    }

    fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.sources.remove_window(self.pid);
    }
}

impl Drop for BootSwitchWindow {
    fn drop(&mut self) {
        self.kill();
    }
}

struct BootSwitchFixture {
    window: BootSwitchWindow,
    service: SendService,
    plugin: PluginTask,
    _state: Arc<RemoteState>,
    app: Router,
    home: PathBuf,
    session_id: String,
    _directory: String,
    binding_token: String,
    sources: Arc<FixtureSources>,
    _temp: tempfile::TempDir,
}

async fn start_boot_switch_case(
    arm_preclaim: bool,
) -> (BootSwitchFixture, Option<Arc<DispatchPreclaimHold>>) {
    let temp = tempfile::tempdir().expect("创建 boot-switch tempdir");
    let home = temp.path().join("home");
    std::fs::create_dir_all(&home).expect("创建 boot-switch home");
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).expect("创建 boot-switch 项目目录");
    let project = project
        .canonicalize()
        .expect("boot-switch 项目目录 realpath");
    let directory = project.to_string_lossy().into_owned();

    let service = SendService::start("a", SERVICE_A_SESSION, &directory).await;
    register_registered_service(&home, &service);
    let sources = FixtureSources::new();
    let window = BootSwitchWindow::spawn(
        fixture_executable(),
        &home,
        BOOT_A,
        SERVICE_A_SESSION,
        &directory,
        service.endpoint(),
        Arc::clone(&sources),
    )
    .await;
    window.wait_registration().await;
    let pid = window.pid();

    let discovery = DiscoveryInput {
        state_file: home.join(".local/state/opencode/service.json"),
        home: home.clone(),
    };
    let process_fact = sources.process_fact();
    let session = session_with_pid(SERVICE_A_SESSION, AgentType::OpenCode, &project, pid);
    let (state, app, hold) = if arm_preclaim {
        let (state, app, hold) =
            build_remote_state_armed(discovery.clone(), process_fact.clone(), &sources, session);
        (state, app, Some(hold))
    } else {
        let (state, app) =
            build_remote_state(discovery.clone(), process_fact.clone(), &sources, session);
        (state, app, None)
    };

    // 仅夹具的 Send 逐操作证据：boot-switch 窗口走隔离 home 的登记文件，
    // 生产 source parser 必然发布 explicit=false；服务 listener 与测试同进程，
    // 故接受方 PID（`windows_target` 的 ESTABLISHED 反向元组）为 `std::process::id()`。
    state
        .opencode_native
        .set_windows_send_evidence_for_tests(pid, std::process::id(), false);

    let bridge_paths = BridgePaths::in_dir(temp.path().join("bridge"));
    let listener_token = bind_isolated_http_listener(&state.opencode_native).await;
    state
        .opencode_native
        .start_bridge_with(bridge_paths.clone(), discovery, process_fact)
        .await
        .expect("boot-switch 生产 Windows 桥启动");
    let plugin = start_plugin(&bridge_paths, &directory, BRIDGE_INCARNATION).await;
    wait_bridge_attached(&state, BRIDGE_INCARNATION).await;
    // 夹具必须让本代 worker 就绪，动作才能到达绑定和认领闸，而不是停在 readiness 门。
    start_opencode_outbox(&state, listener_token);
    let view = wait_view(&app, &home, &sources, SERVICE_A_SESSION).await;
    let binding_token = view
        .get("bindingToken")
        .and_then(Value::as_str)
        .expect("boot-switch view 必须发布 bindingToken")
        .to_string();

    (
        BootSwitchFixture {
            window,
            service,
            plugin,
            _state: state,
            app,
            home,
            session_id: SERVICE_A_SESSION.to_string(),
            _directory: directory,
            binding_token,
            sources,
            _temp: temp,
        },
        hold,
    )
}

fn write_registered_service(home: &StdPath, id: &str, service: &SendService) {
    let state_file = home.join(".local/state/opencode/service.json");
    std::fs::create_dir_all(state_file.parent().expect("登记文件父目录")).expect("创建登记目录");
    std::fs::write(
        &state_file,
        json!({
            "id": id,
            "version": SERVICE_VERSION,
            "url": service.endpoint(),
            "pid": std::process::id(),
            "password": FAKE_REGISTERED_PASSWORD,
        })
        .to_string(),
    )
    .expect("写服务登记文件");
}

fn register_registered_service(home: &StdPath, service: &SendService) {
    write_registered_service(home, SERVICE_A_ID, service);
}

fn fixture_store() -> DeviceStore {
    let store = DeviceStore::memory();
    seed_fixture_store(&store);
    store
}

fn seed_fixture_store(store: &DeviceStore) {
    store.with(|conn| {
        persist_device(
            conn,
            &NewDevice {
                id: DEVICE_ID.to_string(),
                name: "首条发送夹具手机".to_string(),
                ua: "ua-opencode-windows-first-send".to_string(),
                origin_ip: "127.0.0.1#opencode-first-send".to_string(),
                via: "lan".to_string(),
                paired_at: chrono::Utc::now().timestamp_millis(),
            },
        )
        .expect("写入配对设备");
    });
    // 签名是产品缺省 off；测试显式钉住，避免设置读源变化让正文断言变成夹具噪声。
    store.with(|conn| {
        conn.execute(
            "INSERT OR REPLACE INTO settings(key,value) VALUES('remote_message_signature','off')",
            [],
        )
        .expect("关闭消息签名夹具设置");
    });
}

fn build_remote_state(
    discovery: DiscoveryInput,
    process_fact: LiveProcessFact,
    sources: &Arc<FixtureSources>,
    session: Session,
) -> (Arc<RemoteState>, Router) {
    let store = fixture_store();
    build_remote_state_with_store(store, discovery, process_fact, sources, vec![session])
}

/// 指定 store 的装配：重启夹具两次 Hub/Router 必须共用同一个内存库。
fn build_remote_state_with_store(
    store: DeviceStore,
    discovery: DiscoveryInput,
    process_fact: LiveProcessFact,
    sources: &Arc<FixtureSources>,
    sessions: Vec<Session>,
) -> (Arc<RemoteState>, Router) {
    let mut hub = NativeHub::with_explicit_sources_and_production_observation_for_tests(
        store.clone(),
        discovery,
        process_fact.clone(),
        Some(sources.explicit_sources()),
    );
    let sources = Arc::clone(sources);
    hub.set_generation_fact_for_tests(Arc::new(move |pid| {
        use multi_agents_manager_lib::services::opencode_native::actions::ProcessFactProbe;
        if sources.dead_generations.lock().unwrap().contains(&pid) {
            ProcessFactProbe::NoSuchProcess
        } else {
            process_fact(pid).map_or(ProcessFactProbe::ReadFailure, ProcessFactProbe::Alive)
        }
    }));
    assemble_remote_state(hub, store, sessions)
}

/// 带「写权链通过后、最终 claim 前」确定性闸的构造：用于认领前断线负例。
/// 在装配路由前安装单次闸，确保首个认领能观察到。
fn build_remote_state_armed(
    discovery: DiscoveryInput,
    process_fact: LiveProcessFact,
    sources: &Arc<FixtureSources>,
    session: Session,
) -> (Arc<RemoteState>, Router, Arc<DispatchPreclaimHold>) {
    let store = fixture_store();
    let hub = NativeHub::with_explicit_sources_and_production_observation_for_tests(
        store.clone(),
        discovery,
        process_fact,
        Some(sources.explicit_sources()),
    );
    let hold = hub.arm_dispatch_preclaim_hold_for_tests();
    let (state, app) = assemble_remote_state(hub, store, vec![session]);
    (state, app, hold)
}

fn assemble_remote_state(
    hub: NativeHub,
    store: DeviceStore,
    sessions: Vec<Session>,
) -> (Arc<RemoteState>, Router) {
    assemble_remote_state_with_injector(
        hub,
        store,
        sessions,
        Arc::new(LegacyTask7aInjector::default()),
    )
}

fn assemble_remote_state_with_injector(
    hub: NativeHub,
    store: DeviceStore,
    sessions: Vec<Session>,
    injector: Arc<dyn multi_agents_manager_lib::inject::engine::Injector>,
) -> (Arc<RemoteState>, Router) {
    let total_count = sessions.len();
    let response = SessionsResponse {
        sessions,
        total_count,
        waiting_count: 0,
    };
    let sessions = Arc::new(StdMutex::new(response.sessions));
    let make_response = move || SessionsResponse {
        sessions: sessions.lock().unwrap_or_else(|e| e.into_inner()).clone(),
        total_count,
        waiting_count: 0,
    };
    let ordinary_response = make_response.clone();
    let fresh_response = make_response;
    let hub = Arc::new(hub);
    let board_hub = hub.clone();
    let version = std::sync::atomic::AtomicU64::new(1);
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
        session_source: Box::new(move || ordinary_response()),
        // 从夹具的隔离观察源冻结实际逐窗行，禁止回落宿主扫描总线。
        board_snapshot_source: Some(Box::new(move || {
            board_hub.board_snapshot_for_tests(
                version.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            )
        })),
        fresh_session_snapshot: {
            let source = move || fresh_response();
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
        host_source: Box::new(
            || serde_json::json!({ "host": { "name": "windows-first-send-fixture", "hostId":"fixture-host" } }),
        ),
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
        injector,
        resume_spawner: Arc::new(|_: &multi_agents_manager_lib::inject::resume::SpawnSpec| Ok(())),
        create_hub: Arc::new(CreateTaskHub::stub()),
        archive_source: Box::new(Vec::new),
        archive_delete: Arc::new(|_| 0usize),
        confirm_probe: Arc::new(|_, _, _| true),
        dialog_probe: Arc::new(|_, _| None),
        screen_probe: Arc::new(|_, _| None),
        codex_control: multi_agents_manager_lib::remote::codex_ipc::CodexControlHub::disabled_arc(),
        desktop_language: Default::default(),
        opencode_native: hub,
    });
    let app = router(state.clone());
    (state, app)
}

fn session_with_pid(id: &str, agent_type: AgentType, dir: &StdPath, pid: u32) -> Session {
    Session {
        turn_termination: multi_agents_manager_lib::session::TurnTermination::Unknown,

        dsh_instance_id: None,
        dsh_subagent: None,
        id: id.to_string(),
        agent_type,
        project_name: "windows-first-send-project".to_string(),
        // Windows 原生读要求 `/api/session/{id}` 的 location.directory 与本字段
        // 逐字一致；夹具两侧共用同一 canonical 字符串。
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

/// 只读视图就绪轮询：每拍先跑真实采集器再打生产路由。
///
/// 只等待「子进程连接 + Win32 TCP 表 + 观察新鲜度」这类外部事实；任何逻辑失败
/// 都在 20s 后带着最后一次受控响应体失败，不静默跳过。
async fn wait_view(
    app: &Router,
    home: &StdPath,
    sources: &FixtureSources,
    session_id: &str,
) -> Value {
    let uri = format!("/m/api/v1/opencode/view?session_id={session_id}");
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        sources.collect(home).await;
        let (status, text) = call(app, opencode_http::req("GET", &uri, Some(COOKIE), None)).await;
        if status == StatusCode::OK {
            let view = json(&text);
            assert_eq!(
                view.get("route").and_then(Value::as_str),
                Some("opencode_native"),
                "Windows view 必须走原生只读投影：{view}"
            );
            return view;
        }
        if Instant::now() >= deadline {
            panic!("Windows 原生 view 未在 20s 内就绪；最后响应：{status}: {text}");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn call(app: &Router, request: Request<Body>) -> (StatusCode, String) {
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

fn json(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|error| panic!("响应不是 JSON: {error}: {text}"))
}

fn send_body(session_id: &str, binding: &str, action_id: &str, text: &str) -> String {
    json!({
        "actionId": action_id,
        "sessionId": session_id,
        "bindingToken": binding,
        "operation": {
            "kind": "send",
            "text": text,
            "attachmentPaths": [],
            "delivery": "queue",
            "clientMessageId": format!("msg_{action_id}"),
        }
    })
    .to_string()
}

async fn post_action(f: &FirstSendFixture, body: String) -> (StatusCode, String) {
    let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    let sid = parsed["sessionId"].as_str().unwrap_or(&f.session_id);
    let kind = parsed["operation"]["kind"].as_str().unwrap_or_default();
    let (v_status, view) = fetch_view_json(&f.app, COOKIE, sid).await;
    let cap = (v_status == StatusCode::OK)
        .then(|| view["capabilityRevision"].as_str())
        .flatten();
    let obj = (v_status == StatusCode::OK)
        .then(|| match kind {
            "stop_session" => view["objectRevision"].as_str(),
            "retract" | "promote_inbox" => {
                let item_id = parsed["operation"]["itemId"].as_str();
                view["inbox"].as_array().and_then(|items| {
                    items
                        .iter()
                        .find(|item| item["id"].as_str() == item_id)
                        .and_then(|item| item["objectRevision"].as_str())
                })
            }
            _ => None,
        })
        .flatten();
    call(&f.app, req_with_revisions(COOKIE, body, cap, obj, None)).await
}

async fn post_action_app(app: &Router, body: String) -> (StatusCode, String) {
    call(
        app,
        opencode_http::req(
            "POST",
            "/m/api/v1/opencode/actions",
            Some(COOKIE),
            Some(body),
        ),
    )
    .await
}

async fn get_action(app: &Router, action_id: &str) -> (StatusCode, Value) {
    let uri = format!("/m/api/v1/opencode/actions/{action_id}");
    let (status, text) = call(app, opencode_http::req("GET", &uri, Some(COOKIE), None)).await;
    let view = if text.is_empty() {
        Value::Null
    } else {
        json(&text)
    };
    (status, view)
}

fn view_with_expected_binding(session_id: &str, token: &str) -> Request<Body> {
    let uri = format!("/m/api/v1/opencode/view?session_id={session_id}");
    let mut request = opencode_http::req("GET", &uri, Some(COOKIE), None);
    request.headers_mut().insert(
        axum::http::header::HeaderName::from_static("x-opencode-expected-binding"),
        axum::http::HeaderValue::from_bytes(token.as_bytes()).expect("binding token header"),
    );
    request
}

fn agents_request(session_id: &str, token: &str) -> Request<Body> {
    let uri = format!("/m/api/v1/opencode/agents?session_id={session_id}");
    let mut request = opencode_http::req("GET", &uri, Some(COOKIE), None);
    request.headers_mut().insert(
        axum::http::header::HeaderName::from_static("x-opencode-expected-binding"),
        axum::http::HeaderValue::from_str(token).unwrap(),
    );
    request
}

#[tokio::test]
async fn windows_agents_reads_bound_primary_options_without_set_agent_contract() {
    let _serial = fixture_serial_guard().await;
    let f = start_case_with_agent_contract(Case::RegisteredA, false, true).await;
    let decoy = SendService::start("b", "ses-decoy", &f.directory).await;
    let (status, text) = call(&f.app, agents_request(&f.session_id, &f.binding_token)).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let body = json(&text);
    assert_eq!(body["current"], "agent-a");
    let options = body["options"].as_array().expect("primary 列表");
    assert_eq!(options.len(), 1, "{body}");
    assert_eq!(options[0]["id"], "agent-a");
    assert!(
        f.service
            .paths()
            .iter()
            .any(|entry| entry == "GET /api/agent"),
        "必须实际读取 agent 列表: {:?}",
        f.service.paths()
    );
    assert_eq!(f.service.writes(), 0);
    assert_eq!(decoy.writes(), 0);
    assert_eq!(decoy.requests(), 0);
}

async fn assert_agents_revocation_stops_next_get(stage: &str, forbidden_path: &str) {
    let _serial = fixture_serial_guard().await;
    let f = start_case_with_agent_contract(Case::RegisteredA, false, true).await;
    let hold = Arc::new(BridgeStartHold::new());
    let path = if stage == "session" {
        format!("/api/session/{}", f.session_id)
    } else {
        "/openapi.json".to_string()
    };
    *f.service.state.agent_read_hold.lock().unwrap() = Some((path, Arc::clone(&hold)));
    let before = f.service.paths().len();
    let app = f.app.clone();
    let request = agents_request(&f.session_id, &f.binding_token);
    let task = tokio::spawn(async move { call(&app, request).await });
    tokio::time::timeout(Duration::from_secs(5), hold.started.notified())
        .await
        .expect("必须到达指定的上游读取阶段");
    f.store
        .with(|conn| multi_agents_manager_lib::remote::pairing::revoke_device(conn, DEVICE_ID))
        .expect("撤销夹具设备");
    hold.release.notify_one();
    let (status, text) = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("撤权后请求必须结束")
        .expect("路由任务");
    assert_eq!(status, StatusCode::FORBIDDEN, "{text}");
    let paths = f.service.paths();
    assert!(
        paths[before..]
            .iter()
            .all(|path| !path.ends_with(forbidden_path)),
        "撤权后不得继续请求 {forbidden_path}: {:?}",
        &paths[before..]
    );
    assert_eq!(f.service.writes(), 0);
}

#[tokio::test]
async fn windows_agents_revoked_during_openapi_does_not_read_session() {
    assert_agents_revocation_stops_next_get(
        "openapi",
        &format!("/api/session/{SERVICE_A_SESSION}"),
    )
    .await;
}

#[tokio::test]
async fn windows_agents_revoked_during_session_does_not_read_agent_list() {
    assert_agents_revocation_stops_next_get("session", "/api/agent").await;
}

#[tokio::test]
async fn windows_agents_rejects_different_spelling_of_same_session_directory() {
    let _serial = fixture_serial_guard().await;
    let f = start_case_with_agent_contract(Case::RegisteredA, false, true).await;
    // 扩展长度路径不解析 `.`；先转成普通 DOS / UNC 拼写，再添加等价分量。
    let ordinary = if let Some(unc) = f.directory.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else {
        f.directory
            .strip_prefix(r"\\?\")
            .unwrap_or(&f.directory)
            .to_string()
    };
    let alternate = format!(r"{ordinary}\.");
    assert_eq!(
        std::fs::canonicalize(&alternate).unwrap(),
        std::fs::canonicalize(&f.directory).unwrap()
    );
    *f.service.state.session_directory_override.lock().unwrap() = Some(alternate);
    let before = f.service.paths().len();
    let (status, text) = call(&f.app, agents_request(&f.session_id, &f.binding_token)).await;
    assert!(!status.is_success(), "不同拼写的 scope 必须拒绝: {text}");
    assert!(f.service.paths()[before..]
        .iter()
        .all(|path| !path.ends_with("/api/agent")));
}

#[tokio::test]
async fn windows_agents_device_store_busy_at_delivery_returns_503() {
    let _serial = fixture_serial_guard().await;
    let f = start_case_with_agent_contract(Case::RegisteredA, false, true).await;
    let hold = Arc::new(BridgeStartHold::new());
    *f.service.state.agent_read_hold.lock().unwrap() =
        Some(("/api/agent".to_string(), Arc::clone(&hold)));
    let app = f.app.clone();
    let request = agents_request(&f.session_id, &f.binding_token);
    let task = tokio::spawn(async move { call(&app, request).await });
    tokio::time::timeout(Duration::from_secs(5), hold.started.notified())
        .await
        .expect("必须到达 agent 列表读取阶段");
    let store = f.store.clone();
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let locker = std::thread::spawn(move || {
        store.with(|_| {
            locked_tx.send(()).unwrap();
            let _ = release_rx.recv_timeout(Duration::from_secs(10));
        })
    });
    locked_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("设备库锁必须被占用");
    hold.release.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(5), task).await;
    release_tx.send(()).ok();
    locker.join().unwrap();
    let (status, text) = result.expect("Busy 不得等待设备库锁").expect("路由任务");
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{text}");
    assert!(text.contains("OC_READ_BUSY"), "{text}");
}

#[tokio::test]
async fn windows_agents_without_read_contract_never_requests_agent_list() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let before = f.service.paths().len();
    let (status, text) = call(&f.app, agents_request(&f.session_id, &f.binding_token)).await;
    assert!(!status.is_success(), "缺少 ReadAgents 契约必须拒绝: {text}");
    assert!(
        f.service.paths()[before..].iter().all(|entry| entry
            .split_once(' ')
            .is_some_and(|(_, path)| path != "/api/agent")),
        "缺少契约时不得访问 agent 列表: {:?}",
        f.service.paths()
    );
    assert_eq!(f.service.writes(), 0);
}

#[tokio::test]
async fn windows_agents_rejects_wrong_target_and_replaced_generation() {
    let _serial = fixture_serial_guard().await;
    let f = start_case_with_agent_contract(Case::RegisteredA, false, true).await;
    let decoy = SendService::start("b", "ses-decoy", &f.directory).await;
    let (status, text) = call(&f.app, agents_request("ses-decoy", &f.binding_token)).await;
    assert!(!status.is_success(), "错误目标必须拒绝: {text}");
    let uri = format!(
        "/m/api/v1/opencode/agents?session_id={}&windowIdentity=wrong-window",
        f.session_id
    );
    let mut wrong_window = opencode_http::req("GET", &uri, Some(COOKIE), None);
    wrong_window.headers_mut().insert(
        axum::http::header::HeaderName::from_static("x-opencode-expected-binding"),
        axum::http::HeaderValue::from_str(&f.binding_token).unwrap(),
    );
    let (status, text) = call(&f.app, wrong_window).await;
    assert!(!status.is_success(), "错误窗口必须拒绝: {text}");
    write_registered_service(&f.home, SERVICE_A_ID_GEN2, &f.service);
    let (status, text) = call(&f.app, agents_request(&f.session_id, &f.binding_token)).await;
    assert_stale_rejection(status, &text, "agent 读取的旧代际");
    assert_eq!(f.service.writes(), 0);
    assert_eq!(decoy.writes(), 0);
    assert_eq!(decoy.requests(), 0);
}

/// 表单结果请求：与生产 `/m/api/v1/opencode/forms/{form_id}` 同形，带固定绑定头。
fn form_result_request(session_id: &str, form_id: &str, token: &str) -> Request<Body> {
    let uri = format!("/m/api/v1/opencode/forms/{form_id}?session_id={session_id}");
    let mut request = opencode_http::req("GET", &uri, Some(COOKIE), None);
    request.headers_mut().insert(
        axum::http::header::HeaderName::from_static("x-opencode-expected-binding"),
        axum::http::HeaderValue::from_bytes(token.as_bytes()).expect("binding token header"),
    );
    request
}

/// 原生修订 SSE 订阅：只保留 `event: revision` 帧，供「仅心跳/建连事件也推进
/// 共享修订」这类断言消费。协议与 `native_events` 的真实输出一致。
struct RevisionStream {
    stream: axum::body::BodyDataStream,
    buffer: String,
}

impl RevisionStream {
    async fn open(app: &Router, session_id: &str, token: &str) -> Self {
        let uri = format!(
            "/m/api/v1/opencode/events?session_id={session_id}&expected_binding_token={token}"
        );
        let response = app
            .clone()
            .oneshot(opencode_http::req("GET", &uri, Some(COOKIE), None))
            .await
            .expect("调用 Windows 原生 events 路由");
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "Windows 原生 events 必须返回 200：{session_id}"
        );
        let content_type = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert!(
            content_type.starts_with("text/event-stream"),
            "Windows 原生 events 必须返回 SSE：{content_type}"
        );
        Self {
            stream: response.into_body().into_data_stream(),
            buffer: String::new(),
        }
    }

    /// 在 `timeout` 内等一条严格大于 `baseline` 的修订帧；返回读到的修订值。
    async fn next_revision_above(&mut self, baseline: u64, timeout: Duration, label: &str) -> u64 {
        let deadline = Instant::now() + timeout;
        loop {
            while let Some(frame) = self.take_frame() {
                if let Some(revision) = revision_event(&frame) {
                    if revision > baseline {
                        return revision;
                    }
                }
            }
            if Instant::now() >= deadline {
                panic!(
                    "{label}：{timeout:?} 内未收到大于 {baseline} 的修订帧；buffer={:?}",
                    self.buffer
                );
            }
            let chunk = tokio::time::timeout(
                deadline.saturating_duration_since(Instant::now()),
                self.stream.next(),
            )
            .await
            .expect("等待修订帧超时")
            .expect("SSE 数据帧读取失败")
            .expect("SSE 流在收到修订前结束");
            let text = String::from_utf8_lossy(chunk.as_ref()).replace('\r', "");
            self.buffer.push_str(&text);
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
    let mut data = None;
    for line in frame.lines() {
        if let Some(value) = line.strip_prefix("event:") {
            event = Some(value.trim());
        } else if let Some(value) = line.strip_prefix("data:") {
            data = value.trim().parse::<u64>().ok();
        }
    }
    if event == Some("revision") {
        data
    } else {
        None
    }
}

/// 轮询产品动作读，直到目标状态；只读，不触发任何派发。
async fn wait_action_state(
    app: &Router,
    action_id: &str,
    expected: &str,
    timeout: Duration,
) -> Value {
    let deadline = Instant::now() + timeout;
    let mut last = String::new();
    loop {
        let (status, view) = get_action(app, action_id).await;
        if status == StatusCode::OK && view.get("state").and_then(Value::as_str) == Some(expected) {
            return view;
        }
        last = format!("{status}: {view}");
        if Instant::now() >= deadline {
            panic!("动作 {action_id} 未在 {timeout:?} 内变为 {expected}；最后响应：{last}");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// 等待一个**已经位于** queued 的动作为本次拒绝写下受控理由码。
/// `queued` 是初始状态，不能拿它证明 worker 处理过；必须等理由码本身出现。
async fn wait_queued_reason(app: &Router, action_id: &str, timeout: Duration) -> String {
    let deadline = Instant::now() + timeout;
    let mut last = String::new();
    loop {
        let (status, view) = get_action(app, action_id).await;
        if status == StatusCode::OK {
            if let Some(code) = view.get("reasonCode").and_then(Value::as_str) {
                if view.get("state").and_then(Value::as_str) == Some("queued") {
                    return code.to_owned();
                }
            }
        }
        last = format!("{status}: {view}");
        if Instant::now() >= deadline {
            panic!("动作 {action_id} 未在 {timeout:?} 内写下本次拒绝的理由码；最后响应：{last}");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// 同步结算边界：钩子本身是同步的，测试侧用 Notify 等它到达后再暂停 verify 任务。
/// 不放行也能让请求继续；超时/panic 只会打标，避免测试失败后遗留阻塞任务。
struct ActionSettleHold {
    armed: AtomicBool,
    entered: AtomicBool,
    released: AtomicBool,
    timed_out: AtomicBool,
    entered_notify: Notify,
    release: Arc<Notify>,
}

impl ActionSettleHold {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            armed: AtomicBool::new(true),
            entered: AtomicBool::new(false),
            released: AtomicBool::new(false),
            timed_out: AtomicBool::new(false),
            entered_notify: Notify::new(),
            release: Arc::new(Notify::new()),
        })
    }

    fn enter(&self) {
        if !self.armed.swap(false, Ordering::SeqCst) {
            return;
        }
        self.entered.store(true, Ordering::SeqCst);
        self.entered_notify.notify_one();
    }

    /// **真正挂住落账路径**：钩子是同步 `Fn`，所以这里同步阻塞调用线程直到
    /// `release()`（或 backstop）。用 detached `spawn_blocking` 只会立刻返回，
    /// 同步点等于不存在——「落账前暂停」必须先做到真的暂停。
    ///
    /// 因此两个使用它的 Task 3 用例跑在双 worker 运行时上：被挂住的是一个 worker
    /// 线程，测试体仍能在另一个 worker 上观察并放行。
    fn pass(self: &Arc<Self>) {
        self.enter();
        if !self.entered.load(Ordering::SeqCst) {
            return;
        }
        let deadline = std::time::Instant::now() + HOLD_BACKSTOP;
        while !self.released.load(Ordering::SeqCst) {
            if std::time::Instant::now() >= deadline {
                self.timed_out.store(true, Ordering::SeqCst);
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    async fn wait_entered(&self, label: &str) {
        let notified = self.entered_notify.notified();
        if !self.entered.load(Ordering::SeqCst) {
            if tokio::time::timeout(Duration::from_secs(20), notified)
                .await
                .is_err()
            {
                panic!("{label}：verify 未在 20s 内到达落账前同步点");
            }
        }
        assert!(
            self.entered.load(Ordering::SeqCst),
            "{label}：落账前同步点未被命中"
        );
    }

    fn release(&self) {
        self.released.store(true, Ordering::SeqCst);
        self.release.notify_one();
    }

    fn assert_not_timed_out(&self, label: &str) {
        assert!(
            !self.timed_out.load(Ordering::SeqCst),
            "{label}：结算同步点 backstop 先到期并提前放行，测试无效"
        );
    }
}

/// 同步钩子暂停 verify 任务期间也必须释放，避免失败用例拖住运行时。
struct ActionSettleRelease(Arc<ActionSettleHold>);

impl Drop for ActionSettleRelease {
    fn drop(&mut self) {
        self.0.release();
    }
}

type ActionLedgerRow = (
    String,
    String,
    i64,
    i64,
    String,
    String,
    String,
    Option<String>,
);

fn action_ledger_row(f: &FirstSendFixture, action_id: &str) -> ActionLedgerRow {
    f.state.store.with(|conn| {
        conn.query_row(
            "SELECT session_id, service_id, runtime_pid, runtime_started_at_ms, \
                    directory, operation, state, native_id \
             FROM opencode_native_actions WHERE action_id = ?1",
            rusqlite::params![action_id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                ))
            },
        )
        .expect("动作账本必须存在该 actionId")
    })
}

fn legacy_window_table_count(store: &DeviceStore, table: &str, session_id: Option<&str>) -> i64 {
    assert!(matches!(
        table,
        "opencode_native_routes" | "opencode_native_pinned_windows"
    ));
    store.with(|conn| {
        let exists: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
                [table],
                |row| row.get(0),
            )
            .expect("检查旧表是否存在");
        if !exists {
            return 0;
        }
        match session_id {
            Some(session_id) => conn
                .query_row(
                    &format!("SELECT COUNT(*) FROM {table} WHERE session_id=?1"),
                    [session_id],
                    |row| row.get(0),
                )
                .expect("统计旧表会话行数"),
            None => conn
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .expect("统计旧表全部行数"),
        }
    })
}

/// 动作路由表的逐行快照（按 session 排序，供「整表不变」断言用）。
fn route_rows_for(
    f: &FirstSendFixture,
    sessions: &[&str],
) -> Vec<(String, String, i64, i64, String, String)> {
    let sessions_with_rows: Vec<_> = sessions
        .iter()
        .copied()
        .filter(|session| {
            legacy_window_table_count(&f.state.store, "opencode_native_routes", Some(session)) > 0
        })
        .collect();
    f.state.store.with(|conn| {
        let mut rows = Vec::new();
        for session in sessions_with_rows {
            let mut statement = conn
                .prepare(
                    "SELECT session_id,service_id,runtime_pid,runtime_started_at_ms,directory,route_state                      FROM opencode_native_routes WHERE session_id=?1",
                )
                .expect("准备路由快照查询");
            let found = statement
                .query_map(rusqlite::params![session], |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                    ))
                })
                .expect("查询路由快照")
                .collect::<Result<Vec<_>, _>>()
                .expect("读取路由快照");
            rows.extend(found);
        }
        rows.sort();
        rows
    })
}

/// 按完整窗键排序的逐窗路由快照。
fn window_route_rows_for(
    f: &FirstSendFixture,
    sessions: &[&str],
) -> Vec<(
    (String, String, i64, i64, String, i64, i64, String, i64),
    (i64, i64, String, String, String, String, String, i64),
)> {
    f.state.store.with(|conn| {
        let mut rows = Vec::new();
        for session in sessions {
            let mut stmt = conn.prepare("SELECT session_id,window_identity,window_pid,window_creation,window_boot,window_started_at_ms,anchor_route_version,service_id,runtime_pid,runtime_started_at_ms,service_creation,directory,normalized_address,location,project_id,route_state,route_version FROM opencode_windows_window_routes WHERE session_id=?1 ORDER BY window_identity,window_pid,window_creation,window_boot").unwrap();
            rows.extend(stmt.query_map([session], |r| Ok(((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?,r.get(8)?),(r.get(9)?,r.get(10)?,r.get(11)?,r.get(12)?,r.get(13)?,r.get(14)?,r.get(15)?,r.get(16)?)))).unwrap().collect::<Result<Vec<_>, _>>().unwrap());
        }
        rows
    })
}

fn assert_stale_rejection(status: StatusCode, text: &str, context: &str) {
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "{context}: 必须 409 受控拒绝，不能成功或落到其它状态: {status}: {text}"
    );
    let body = json(text);
    let code = body
        .get("reasonCode")
        .and_then(Value::as_str)
        .unwrap_or_default();
    assert_ne!(
        code, "OC_PLATFORM_UNVERIFIED",
        "{context}: 平台门不能冒充旧绑定/断线拒绝: {status}: {text}"
    );
    assert!(
        matches!(
            code,
            "OC_BINDING_STALE"
                | "OC_GENERATION_MISMATCH"
                | "OC_GATE_PID_UNVERIFIED"
                | "OC_INSTANCE_OWNERSHIP_UNVERIFIED"
        ),
        "{context}: 必须是 stale/generation/pid 受控拒绝: {status}: {text}"
    );
}

fn action_row_count_for(f: &FirstSendFixture, action_id: &str) -> i64 {
    f.state.store.with(|conn| {
        conn.query_row(
            "SELECT COUNT(*) FROM opencode_native_actions WHERE action_id = ?1",
            rusqlite::params![action_id],
            |row| row.get(0),
        )
        .expect("读取动作账本行数")
    })
}

/// 动作行冻结的 Windows 发送绑定（base64 表单稳定身份）；重启/verify 都不得改写。
fn frozen_binding(f: &FirstSendFixture, action_id: &str) -> Option<String> {
    f.state.store.with(|conn| {
        conn.query_row(
            "SELECT windows_send_binding FROM opencode_native_actions WHERE action_id = ?1",
            rusqlite::params![action_id],
            |row| row.get::<_, Option<String>>(0),
        )
        .expect("动作账本必须存在该 actionId")
    })
}

/// 有效配对设备行数：重启必须复用同一内存库，不能把设备门丢进新库。
fn active_device_count(f: &FirstSendFixture) -> i64 {
    f.state.store.with(|conn| {
        conn.query_row(
            "SELECT COUNT(*) FROM remote_devices WHERE id = ?1 AND revoked = 0",
            rusqlite::params![DEVICE_ID],
            |row| row.get(0),
        )
        .expect("读取配对设备行数")
    })
}

/// 集成测试 crate 不能调用 `pub(crate)` 的 `opencode_outbox::set_paused_target_in_transaction`；
/// 这里按 outbox target 与逐窗 scope 的表契约在内存库上暂停/恢复，
/// **绝不触碰 `opencode_native_actions` 状态**。
fn fixture_set_outbox_target_paused(f: &FirstSendFixture, paused: bool) {
    let paused = if paused { 1i64 } else { 0i64 };
    f.state.store.with(|conn| {
        let changed = conn
            .execute(
                "INSERT INTO opencode_outbox_targets(session_id,directory,revision,paused) \
                 VALUES (?1,?2,1,?3) \
                 ON CONFLICT(session_id,directory) DO UPDATE SET \
                    paused=excluded.paused, revision=revision+1",
                rusqlite::params![f.session_id, f.directory, paused],
            )
            .expect("测试夹具暂停/恢复 outbox target 失败");
        assert_eq!(changed, 1, "outbox target 必须存在或新增一行");
        // view 签发的凭据指向完整窗口及服务代际；首次发送前尚无 action，
        // 因此通过本设备的绑定令牌定位 scope，而不是按裸 session/目录猜测。
        use sha2::{Digest as _, Sha256};
        let token_digest: String = Sha256::digest(f.binding_token.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let changed = conn
            .execute(
                "UPDATE opencode_windows_queue_scopes SET paused=?4, revision=revision+1 \
             WHERE scope IN (SELECT c.scope FROM opencode_windows_queue_credentials c \
               WHERE c.device_id=?1 AND c.session_id=?2 AND c.token_digest=?3) \
             AND json_extract(identity_json, '$.window_pid')=?5 AND paused<>?4",
                rusqlite::params![
                    DEVICE_ID,
                    f.session_id,
                    token_digest,
                    paused,
                    f.window.pid()
                ],
            )
            .expect("测试夹具同步逐窗队列暂停态失败");
        if paused != 0 {
            assert_eq!(changed, 1, "绑定令牌必须定位当前窗口的完整逐窗 scope");
        }
    });
}

fn fixture_outbox_target_paused(f: &FirstSendFixture) -> bool {
    f.state.store.with(|conn| {
        conn.query_row(
            "SELECT paused FROM opencode_outbox_targets \
             WHERE session_id = ?1 AND directory = ?2",
            rusqlite::params![f.session_id, f.directory],
            |row| row.get::<_, i64>(0),
        )
        .expect("读取 outbox target 暂停态")
            != 0
    })
}

// ============================================================
// 红灯断言：TDD 目标行为，不是当前平台门行为
// ============================================================

#[tokio::test]
async fn windows_promote_inbox_patches_existing_item_as_steer_once() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    f.state.opencode_native.set_windows_operation_evidence_for_tests(
        f.window.pid(),
        std::process::id(),
        false,
        &[multi_agents_manager_lib::services::opencode_native::types::NativeOperationId::PromoteInbox],
    );
    // read_inbox 只接受 type=user，并要求 id、text 和 delivery。
    f.service.state.inbox.lock().unwrap().push(json!({
        "type": "user",
        "id": "itm_promote",
        "text": "已经排队的正文",
        "delivery": "queue",
    }));
    f.sources.collect(&f.home).await;
    let action_id = format!(
        "act_promote_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let body = json!({
        "actionId": action_id,
        "sessionId": f.session_id,
        "bindingToken": f.binding_token,
        "operation": { "kind": "promote_inbox", "itemId": "itm_promote" },
    })
    .to_string();

    let (status, response) = post_action(&f, body.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{response}");
    assert_eq!(
        json(&response)["reasonCode"],
        "OC_GATE_SEMANTICS_UNPROVEN",
        "{response}"
    );
    assert!(f
        .service
        .state
        .inbox_patch_bodies
        .lock()
        .unwrap()
        .is_empty());
    assert_eq!(f.service.writes(), 0);
    assert_eq!(f.service.prompt_posts(), 0);
    assert!(f.service.prompt_bodies().is_empty());
    assert_eq!(
        f.service
            .state
            .inbox
            .lock()
            .unwrap()
            .iter()
            .find(|item| item["id"] == "itm_promote")
            .and_then(|item| item["delivery"].as_str()),
        Some("queue"),
        "原 inbox 项不得被 PATCH 修改"
    );

    let (status, response) = post_action(&f, body).await;
    assert_eq!(status, StatusCode::CONFLICT, "{response}");
    assert_eq!(
        json(&response)["reasonCode"],
        "OC_GATE_SEMANTICS_UNPROVEN",
        "{response}"
    );
    assert!(f
        .service
        .state
        .inbox_patch_bodies
        .lock()
        .unwrap()
        .is_empty());
    assert_eq!(f.service.writes(), 0);
    assert_eq!(f.service.prompt_posts(), 0);
    assert!(f.service.prompt_bodies().is_empty());
}

/// 旧页尚未刷新，原项已被消费。即使原 ID 的收件箱行暂未消失，也不能再 DELETE。
#[tokio::test]
async fn windows_retract_consumed_before_dispatch_writes_nothing() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    use multi_agents_manager_lib::services::opencode_native::types::NativeOperationId;
    f.state
        .opencode_native
        .set_windows_operation_evidence_for_tests(
            f.window.pid(),
            std::process::id(),
            false,
            &[NativeOperationId::Retract],
        );
    let item_id = "item_consumed_before_retract";
    f.service.state.inbox.lock().unwrap().push(json!({
        "id":item_id,"type":"user","payload":{"text":"已投递的消息"},"delivery":"queue"
    }));
    let (status, view) = fetch_view_json(&f.app, COOKIE, &f.session_id).await;
    assert_eq!(status, StatusCode::OK);
    let revision = view["inbox"][0]["objectRevision"].as_str().unwrap();
    let cap = view["capabilityRevision"].as_str().unwrap();
    f.service.seed_user_message(item_id, "已投递的消息");
    let body = retract_inbox_body(
        &f.session_id,
        &f.binding_token,
        "act_before_retract",
        item_id,
    );
    let (status, text) = call(
        &f.app,
        req_with_revisions(COOKIE, body, Some(cap), Some(revision), None),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{text}");
    assert_eq!(json(&text)["reasonCode"], "OC_BINDING_STALE");
    assert_eq!(f.service.writes(), 0);
}

/// 已投递的原生队列项不能被描述为成功撤回。
#[tokio::test]
async fn windows_retract_delivered_item_reports_settled_without_cancel_claim() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    use multi_agents_manager_lib::services::opencode_native::types::NativeOperationId;
    f.state
        .opencode_native
        .set_windows_operation_evidence_for_tests(
            f.window.pid(),
            std::process::id(),
            false,
            &[NativeOperationId::Retract],
        );
    let item_id = "item_delivered_retract";
    // 预检仍待发。DELETE 发出后才被消费，保留写后已投递的真实竞态。
    f.service.state.inbox.lock().unwrap().push(json!({
        "id":item_id,"type":"user","text":"已投递的消息","delivery":"queue"
    }));
    f.service
        .state
        .inbox_consume_on_delete
        .store(true, Ordering::SeqCst);
    let body = json!({
        "actionId": "act_retract_delivered_windows", "sessionId": f.session_id,
        "bindingToken": f.binding_token,
        "operation": {"kind": "retract", "itemId": item_id}
    });
    let (status, text) = post_action(&f, body.to_string()).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let result = json(&text);
    assert_eq!(result["state"], "settled", "{text}");
    assert_eq!(result["reasonCode"], "delivered_before_retract", "{text}");
    assert_eq!(
        f.service
            .paths()
            .iter()
            .filter(|path| path.as_str()
                == format!("DELETE /api/session/{}/inbox/{item_id}", f.session_id))
            .count(),
        1
    );
    assert_eq!(f.service.prompt_posts(), 0);
    assert_eq!(f.service.writes(), 1);
}

/// 原生拒绝撤回且队列项仍在时只报告未生效，不重试。
#[tokio::test]
async fn windows_refused_retract_keeps_original_item_queued() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    use multi_agents_manager_lib::services::opencode_native::types::NativeOperationId;
    f.state
        .opencode_native
        .set_windows_operation_evidence_for_tests(
            f.window.pid(),
            std::process::id(),
            false,
            &[NativeOperationId::Retract],
        );
    let item_id = "item_refused_retract";
    f.service.state.inbox.lock().unwrap().push(json!({
        "type": "user", "id": item_id, "text": "排队中", "delivery": "queue"
    }));
    f.service
        .state
        .inbox_delete_refused
        .store(true, Ordering::SeqCst);
    let body = json!({
        "actionId": "act_retract_refused_windows", "sessionId": f.session_id,
        "bindingToken": f.binding_token,
        "operation": {"kind": "retract", "itemId": item_id}
    });
    let (status, text) = post_action(&f, body.to_string()).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let result = json(&text);
    // DELETE 500 不再是「可证明未生效」：撤回定性只看回读，双缺席一律 Unconfirmed。
    assert_eq!(result["state"], "unconfirmed", "{text}");
    assert!(
        matches!(
            result["reasonCode"].as_str(),
            Some("native_id_absent" | "readback_failed")
        ),
        "撤回未生效只能报未知原因: {text}"
    );
    assert!(f
        .service
        .state
        .inbox
        .lock()
        .unwrap()
        .iter()
        .any(|item| item["id"] == item_id));
    assert_eq!(
        f.service
            .paths()
            .iter()
            .filter(|path| path.as_str()
                == format!("DELETE /api/session/{}/inbox/{item_id}", f.session_id))
            .count(),
        1
    );
    assert_eq!(f.service.prompt_posts(), 0);
    assert_eq!(f.service.writes(), 1);
}

async fn assert_first_send(case: Case) {
    let f = start_case(case).await;
    let (action_id, text, expected_registered_service) = match case {
        Case::RegisteredA => ("act_first_send_a", "A 首条发送红灯探针", Some(SERVICE_A_ID)),
        Case::ExplicitB1 => ("act_first_send_b1", "B1 首条发送红灯探针", None),
        Case::ExplicitRegisteredB1 => (
            "act_first_send_b1_registered",
            "B1 已登记服务首条发送探针",
            Some(SERVICE_A_ID),
        ),
    };
    let expected_native_id = format!("msg_{action_id}");

    // T6 断言范围：两个手动首条发送用例都必须只命中已绑定的真实来源。
    // 旁观 listener 与主来源使用不同端口/口令形态；B1 额外落一个真实的 A 登记
    // decoy（端点与 B1 实际 peer 不同，显式来源仍以窗口 argv 为准，不伪造归属）。
    let bystander = SendService::start(
        if matches!(case, Case::RegisteredA) {
            "b"
        } else {
            "a"
        },
        &f.session_id,
        &f.directory,
    )
    .await;
    bystander.seed_user_message("msg_bystander_existing", "旁观服务既有正文");
    if matches!(case, Case::ExplicitB1) {
        write_registered_service(&f.home, SERVICE_A_ID_GEN2, &bystander);
    }
    assert_eq!(
        bystander.requests(),
        0,
        "首条发送前旁观服务不得被读取；paths={:?}",
        bystander.paths()
    );
    assert_eq!(
        bystander.writes(),
        0,
        "首条发送前旁观服务不得有非 GET；paths={:?}",
        bystander.paths()
    );
    assert_eq!(bystander.prompt_posts(), 0);

    // 读视图与启动真实桥都不得产生业务写（GET / 管道帧不算）。
    assert_eq!(
        f.service.prompt_posts(),
        0,
        "首条发送前不得已有 prompt 业务写；paths={:?}",
        f.service.paths()
    );
    assert_eq!(
        f.service.writes(),
        0,
        "视图/桥准备阶段不得出现非 GET 业务写；paths={:?}",
        f.service.paths()
    );
    // 动作前基线：只有动作派发期间新增的 bridge 确认才算「没有绕过 bridge」。
    let confirmations_before_action = f.plugin.confirmations();

    let body = json!({
        "actionId": action_id,
        "sessionId": f.session_id,
        "bindingToken": f.binding_token,
        "operation": {
            "kind": "send",
            "text": text,
            "attachmentPaths": [],
            "delivery": "queue",
            "clientMessageId": expected_native_id.clone(),
        }
    })
    .to_string();
    let (status, response) = post_action(&f, body).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "Windows 首条发送必须通过真实产品入口完成并返回权威回执；实际 {status}: {response}"
    );

    let result = json(&response);
    assert_eq!(
        result.get("actionId").and_then(Value::as_str),
        Some(action_id),
        "回执必须对应当前 actionId：{result}"
    );
    assert_eq!(
        result.get("state").and_then(Value::as_str),
        Some("confirmed"),
        "正式消息页出现 msg_<actionId> 后必须落 confirmed，而不是受理/未确认：{result}"
    );
    assert_eq!(
        result.get("nativeId").and_then(Value::as_str),
        Some(expected_native_id.as_str()),
        "回执 nativeId 必须是本次动作的正式消息 id：{result}"
    );

    // 动作期间必须新增 Windows bridge 会话确认：裸共用 HTTP 路径不会产生确认帧，
    // 这条断言防止生产只把平台门翻开、绕过已核验连接就宣称首条发送可用。
    assert!(
        f.plugin.confirmations() > confirmations_before_action,
        "Windows 首条发送必须经过生产 bridge 的 confirm_session（动作前 {confirmations_before_action} 次，动作后 {} 次），不得绕过 bridge 走裸 HTTP 写",
        f.plugin.confirmations()
    );

    // 唯一一次业务写 + 原服务正式记录恰一条。
    assert_eq!(
        f.service.prompt_posts(),
        1,
        "首条发送只允许一次 POST /prompt；paths={:?}",
        f.service.paths()
    );
    assert_eq!(
        f.service.writes(),
        1,
        "首条发送只允许一次非 GET 业务写；paths={:?}",
        f.service.paths()
    );
    let expected_prompt_path = format!("POST /api/session/{}/prompt", f.session_id);
    assert!(
        f.service.paths().contains(&expected_prompt_path),
        "prompt 必须打到目标会话 {expected_prompt_path}；paths={:?}",
        f.service.paths()
    );
    let bodies = f.service.prompt_bodies();
    assert_eq!(bodies.len(), 1, "必须留下唯一一次 prompt 请求体");
    assert_eq!(
        bodies[0].get("id").and_then(Value::as_str),
        Some(expected_native_id.as_str()),
        "prompt 正文关联 id 必须由 actionId 派生：{}",
        bodies[0]
    );
    assert_eq!(
        bodies[0].get("text").and_then(Value::as_str),
        Some(text),
        "prompt 正文必须原样交付（签名缺省关闭）：{}",
        bodies[0]
    );
    assert_eq!(
        bodies[0].get("delivery").and_then(Value::as_str),
        Some("queue"),
        "首条发送必须按请求的 delivery 派发：{}",
        bodies[0]
    );

    // 动作账本与目标：一行 confirmed、精确 msg id、真实服务进程代际 + 目录。
    let store = &f.state.store;
    let action_row: (
        String,
        String,
        i64,
        i64,
        String,
        String,
        String,
        Option<String>,
    ) = store.with(|conn| {
        conn.query_row(
            "SELECT session_id, service_id, runtime_pid, runtime_started_at_ms, \
                        directory, operation, state, native_id \
                 FROM opencode_native_actions WHERE action_id = ?1",
            rusqlite::params![action_id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                ))
            },
        )
        .expect("首条发送必须留下动作账本行")
    });
    assert_eq!(action_row.0, f.session_id, "动作账本会话不得漂移");
    assert_eq!(
        action_row.2,
        i64::from(std::process::id()),
        "runtime_pid 必须是真实合成服务 listener 属主 PID"
    );
    assert_eq!(
        action_row.3,
        production_process_fact(std::process::id()).expect("测试进程启动时间"),
        "runtime_started_at_ms 必须是真实服务进程代际"
    );
    assert_eq!(action_row.4, f.directory, "动作账本目录必须是原会话目录");
    assert_eq!(action_row.5, "send", "动作账本操作必须是 send");
    assert_eq!(action_row.6, "confirmed", "动作账本必须落 confirmed");
    assert_eq!(
        action_row.7.as_deref(),
        Some(expected_native_id.as_str()),
        "动作账本 native_id 必须是正式消息 id"
    );
    match expected_registered_service {
        Some(service_id) => assert_eq!(action_row.1, service_id, "A 必须绑定登记文件的真实服务 id"),
        None => {
            assert!(
                action_row.1.starts_with("explicit:"),
                "B1 必须绑定显式形态服务代际：{}",
                action_row.1
            );
            let port = f.service.port().to_string();
            assert!(
                action_row.1.contains(port.as_str()),
                "B1 服务 id 必须指向真实回环端口：{}",
                action_row.1
            );
        }
    }

    let action_count: i64 = store.with(|conn| {
        conn.query_row("SELECT COUNT(*) FROM opencode_native_actions", [], |row| {
            row.get(0)
        })
        .expect("读取动作账本行数")
    });
    assert_eq!(action_count, 1, "一次首条发送只允许一行动作账本");
    let foreign_device_rows: i64 = store.with(|conn| {
        conn.query_row(
            "SELECT COUNT(*) FROM opencode_native_actions WHERE device_id <> ?1",
            rusqlite::params![DEVICE_ID],
            |row| row.get(0),
        )
        .expect("读取跨设备动作账本行数")
    });
    assert_eq!(
        foreign_device_rows, 0,
        "内存配对隔离下动作账本不得混入其他设备"
    );

    let routes = window_route_rows_for(&f, &[&f.session_id]);
    assert_eq!(routes.len(), 1, "首条发送必须恰好认领一条逐窗路由");
    let route = &routes[0];
    assert_eq!(route.0 .2, i64::from(f.window.pid()));
    assert!(route.0 .3 > 0, "窗口创建代际必须有效");
    assert!(!route.0 .1.is_empty(), "窗口身份不得为空");
    assert!(!route.0 .4.is_empty(), "窗口 boot 不得为空");
    assert_eq!(route.0 .6, 1);
    assert_eq!(route.0 .7, action_row.1);
    assert_eq!(route.0 .8, action_row.2);
    assert_eq!(route.1 .0, action_row.3);
    assert_eq!(route.1 .2, action_row.4);
    assert_eq!(route.1 .3, format!("127.0.0.1:{}", f.service.port()));
    assert_eq!(
        std::fs::canonicalize(&route.1 .4).expect("location 必须指向可访问的项目目录"),
        std::fs::canonicalize(&route.1 .2).expect("directory 必须指向可访问的项目目录"),
        "location 与路由目录必须指向同一目录"
    );
    assert!(!route.1 .5.is_empty());
    assert_eq!(route.1 .6, "active");
    assert_eq!(route.1 .7, 1);
    for table in ["opencode_native_routes", "opencode_native_pinned_windows"] {
        let count = legacy_window_table_count(&store, table, Some(&f.session_id));
        assert_eq!(count, 0, "Windows 发送不得双写旧表 {table}");
    }

    let rejections: i64 = store.with(|conn| {
        conn.query_row(
            "SELECT COUNT(*) FROM opencode_native_rejections",
            [],
            |row| row.get(0),
        )
        .expect("读取拒绝账本行数")
    });
    assert_eq!(rejections, 0, "成功首条发送不得留下拒绝墓碑");

    let claims: i64 = store.with(|conn| {
        conn.query_row("SELECT COUNT(*) FROM opencode_native_claims", [], |row| {
            row.get(0)
        })
        .expect("读取占用表行数")
    });
    assert_eq!(claims, 0, "send 没有待答占用键，不得写 claims");

    // 防止测试本身把「读了另一套服务」当成功：这里只允许本服务被命中。
    assert!(
        f.service.requests() > 0,
        "合成服务必须真实被产品路径读取/写入"
    );
    assert!(
        f.window.pid() > 0,
        "首条发送必须绑定真实窗口进程（当前 {}）",
        f.window.pid()
    );
    // T6：整次手动首条发送期间旁观服务必须零请求、零业务写。
    assert_eq!(
        bystander.requests(),
        0,
        "首条发送不得读取旁观服务；paths={:?}",
        bystander.paths()
    );
    assert_eq!(
        bystander.writes(),
        0,
        "首条发送不得写旁观服务；paths={:?}",
        bystander.paths()
    );
    assert_eq!(
        bystander.prompt_posts(),
        0,
        "首条发送不得在旁观服务产生 prompt"
    );
}

#[tokio::test]
async fn windows_explicit_view_rejects_same_endpoint_registration_with_unverified_pid() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::ExplicitB1).await;
    write_registered_service(&f.home, SERVICE_A_ID, &f.service);
    let path = f.home.join(".local/state/opencode/service.json");
    let mut registration: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let unknown_pid = u32::MAX;
    registration["pid"] = json!(unknown_pid);
    std::fs::write(&path, registration.to_string()).unwrap();

    let fixture_fact = Arc::clone(&f.process_fact);
    let process_fact: LiveProcessFact = Arc::new(move |pid| {
        if pid == unknown_pid {
            None
        } else {
            fixture_fact(pid)
        }
    });
    let session = f.sessions.lock().unwrap()[0].clone();
    let (_state, app) = build_remote_state(f.discovery.clone(), process_fact, &f.sources, session);
    f.sources.collect(&f.home).await;
    let before_writes = f.service.writes();
    let uri = format!("/m/api/v1/opencode/view?session_id={}", f.session_id);
    let (status, text) = call(&app, opencode_http::req("GET", &uri, Some(COOKIE), None)).await;
    assert_ne!(
        status,
        StatusCode::OK,
        "同端点登记代际不可核实时不得降级 B1: {text}"
    );
    assert_eq!(f.service.writes(), before_writes, "发现失败必须零写");
}

#[tokio::test]
async fn windows_frozen_binding_v2_evidence_is_stable_and_versioned() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let id = "act_frozen_v2_stable";
    let (status, text) = post_action(
        &f,
        send_body(&f.session_id, &f.binding_token, id, "冻结身份探针"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "发送失败：{status}: {text}");
    assert_eq!(json(&text)["state"].as_str(), Some("confirmed"), "{text}");
    assert_eq!(f.service.writes(), 1);

    let frozen = frozen_binding(&f, id).expect("发送必须冻结绑定");
    let binding = json(&frozen);
    assert_eq!(binding["version"].as_u64(), Some(2));
    let credential = binding["credential"].as_str().expect("必须保存凭据指纹");
    let digest = credential.strip_prefix("v2:").expect("必须使用 v2 指纹");
    assert_eq!(digest.len(), 64);
    assert!(digest.bytes().all(|byte| byte.is_ascii_hexdigit()));

    let f = f.restart_router().await;
    let after = frozen_binding(&f, id).expect("重启后必须保留冻结绑定");
    assert_eq!(after, frozen, "重启不得改写冻结身份");
    assert_eq!(json(&after)["version"].as_u64(), Some(2));
}

/// 真实逐窗入口已经冻结 v2 绑定；只改入队后的凭据指纹，原窗、服务和契约均不变。
#[tokio::test]
async fn r3_windows_dispatch_changed_frozen_credential_is_zero_write() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let id = "act_changed_frozen_credential";
    f.state.store.with(|conn| {
        conn.execute_batch(
            "CREATE TRIGGER alter_frozen_credential AFTER UPDATE OF state ON opencode_native_actions
             WHEN NEW.action_id='act_changed_frozen_credential' AND NEW.state='queued'
              AND OLD.state!='queued' AND NEW.windows_send_binding IS NOT NULL
             BEGIN
                 UPDATE opencode_native_actions SET windows_send_binding=
                   json_set(NEW.windows_send_binding, '$.credential', 'v2:' || lower(hex(zeroblob(32))))
                 WHERE action_id=NEW.action_id;
             END;",
        )
        .unwrap();
    });
    let (status, text) = post_action(
        &f,
        send_body(&f.session_id, &f.binding_token, id, "冻结凭据变化"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let changed = json(&frozen_binding(&f, id).expect("入队必须保存绑定"));
    assert_eq!(changed["version"], 2);
    assert_eq!(changed["credential"], format!("v2:{}", "0".repeat(64)));
    assert_eq!(json(&text)["state"], "queued", "{text}");
    assert_eq!(json(&text)["reasonCode"], "OC_BINDING_STALE", "{text}");
    assert_eq!(f.service.writes(), 0, "认领前绑定变化不得产生业务写");
}

#[tokio::test]
async fn windows_v1_frozen_row_cannot_be_consumed_as_resume_evidence() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let id = "act_frozen_v1_resume";
    let binding = json!({
        "version": 1,
        "target": {
            "runtime": {"serviceId": "legacy-service", "pid": 42, "startedAtMs": 100},
            "sessionId": f.session_id,
            "directory": f.directory,
        },
        "window": {"pid": 43, "startedAtMs": 101, "boot": null},
        "window_creation": 102,
        "service_creation": 103,
        "service_address": "127.0.0.1:1234",
        "explicit": true,
        "location": f.directory,
        "route_version": 1,
        "credential": "0123456789abcdef0123456789abcdef",
    })
    .to_string();
    let command = send_body(&f.session_id, &f.binding_token, id, "旧版冻结消息");
    f.store.with(|conn| {
        conn.execute(
            "INSERT INTO opencode_native_actions (action_id, device_id, session_id, service_id, runtime_pid, runtime_started_at_ms, directory, operation, payload_sha256, state, windows_send_binding, created_at, updated_at) VALUES (?1, 'legacy-device', ?2, 'legacy-service', 42, 100, ?3, 'send', 'legacy-hash', 'not_sent', ?4, 0, 0)",
            rusqlite::params![id, f.session_id, f.directory, binding],
        ).unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO opencode_outbox_targets (session_id, directory, revision, paused) VALUES (?1, ?2, 0, 0)",
            rusqlite::params![f.session_id, f.directory],
        ).unwrap();
        conn.execute(
            "INSERT INTO opencode_outbox (action_id, session_id, command_json, text_summary, attachment_count) VALUES (?1, ?2, ?3, '旧版冻结消息', 0)",
            rusqlite::params![id, f.session_id, command],
        ).unwrap();
    });
    let before = action_ledger_row(&f, id);
    start_opencode_outbox(&f.state, f.listener_token);
    // 负例没有完成事件，覆盖现有 worker 的多个轮询周期。
    tokio::time::sleep(Duration::from_secs(4)).await;
    let after = action_ledger_row(&f, id);
    assert_eq!(after.6, "not_sent");
    assert_ne!(after.6, "confirmed");
    assert_eq!(after, before);
    assert_eq!(frozen_binding(&f, id).as_deref(), Some(binding.as_str()));
    assert_eq!(f.service.writes(), 0);
}

#[tokio::test]
async fn windows_opencode_master_switch_blocks_new_actions_preserves_verify() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let old_id = "act_switch_old";
    let new_id = "act_switch_new";

    f.service.lose_next_prompt_reply();
    let (status, text) = post_action(
        &f,
        send_body(&f.session_id, &f.binding_token, old_id, "开关关闭前的消息"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "旧动作发送失败：{text}");
    assert_eq!(json(&text)["state"], "unconfirmed", "{text}");
    assert_eq!(action_row_count_for(&f, old_id), 1);
    assert_eq!(f.service.writes(), 1);

    f.store.with(|conn| {
        conn.execute(
            "INSERT OR REPLACE INTO settings (key, value) VALUES ('remote.opencode_enabled', 'false')",
            [],
        )
        .unwrap();
    });

    let writes_before = f.service.writes();
    let (status, text) = post_action(
        &f,
        send_body(&f.session_id, &f.binding_token, new_id, "关闭后拒绝的消息"),
    )
    .await;
    assert!(!status.is_success(), "关闭后必须拒绝新动作：{text}");
    assert!(text.contains("OC_REMOTE_DISABLED"), "错误码不符：{text}");
    assert_eq!(action_row_count_for(&f, new_id), 0, "不得预留新动作");
    assert_eq!(
        f.service.writes(),
        writes_before,
        "新动作不得产生上游业务写"
    );

    let (status, text) = call(
        &f.app,
        opencode_http::req(
            "GET",
            &format!("/m/api/v1/opencode/actions/{old_id}"),
            Some(COOKIE),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "关闭后属主仍可读取：{text}");
    assert_eq!(json(&text)["actionId"], old_id);
    assert_eq!(json(&text)["state"], "unconfirmed");

    let (status, text) = call(
        &f.app,
        opencode_http::req(
            "POST",
            &format!("/m/api/v1/opencode/actions/{old_id}/verify"),
            Some(COOKIE),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "关闭后仍可核对：{text}");
    let verified = json(&text);
    assert_eq!(verified["actionId"], old_id);
    assert_eq!(verified["state"], "confirmed", "{text}");
    assert_eq!(verified["nativeId"], "msg_act_switch_old");
    assert_eq!(action_ledger_row(&f, old_id).6, "confirmed");
    assert_eq!(
        f.service.writes(),
        writes_before,
        "读取和核对不得产生业务写"
    );
}

#[tokio::test]
async fn windows_first_send_registered_a_is_confirmed_through_product_route_once() {
    let _serial = fixture_serial_guard().await;
    assert_first_send(Case::RegisteredA).await;
}

#[tokio::test]
async fn windows_first_send_explicit_b1_is_confirmed_through_product_route_once() {
    let _serial = fixture_serial_guard().await;
    assert_first_send(Case::ExplicitB1).await;
}

#[tokio::test]
async fn windows_first_send_explicit_registered_b1_is_confirmed_through_product_route_once() {
    let _serial = fixture_serial_guard().await;
    assert_first_send(Case::ExplicitRegisteredB1).await;
}

/// 生产装配入口 `remote::server::start_opencode_outbox` 启用的真实 worker
/// （不是直接 `flush_outbox`）证明：
/// 暂停 → 入队 → 恢复 target → 已就绪的 worker 单次派发并落 confirmed。
/// 测试从不调用 `flush_outbox`，业务写只来自生产 worker。
#[tokio::test]
async fn windows_outbox_worker_dispatches_paused_queue_once_through_product_route() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let token = f.binding_token.clone();
    let sid = f.session_id.clone();

    // 另一套同目录、无窗口/无登记的合成服务：只作为「不得误写另一服务」的对照。
    let bystander = SendService::start("b", &sid, &f.directory).await;

    // 本轮不推进 G3 的 set_outbox_paused 逐操作开放：测试夹具按 outbox target
    // 表契约暂停队列（只改 opencode_outbox_targets，不碰动作行状态）。
    fixture_set_outbox_target_paused(&f, true);
    assert!(
        fixture_outbox_target_paused(&f),
        "夹具必须先暂停 outbox target"
    );

    // 真实 Router Send：只允许进入原始动作行并排队，不得直发。
    let (status, text) = post_action(
        &f,
        send_body(&sid, &token, "act_outbox_send", "worker 队列消息"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "入队必须成功：{status}: {text}");
    let queued = json(&text);
    assert_eq!(
        queued.get("state").and_then(Value::as_str),
        Some("queued"),
        "暂停时发送只能排队：{queued}"
    );
    assert_eq!(
        f.service.prompt_posts(),
        0,
        "暂停时必须零 prompt；paths={:?}",
        f.service.paths()
    );
    assert_eq!(
        f.service.writes(),
        0,
        "暂停时必须零业务写；paths={:?}",
        f.service.paths()
    );
    assert_eq!(bystander.requests(), 0, "Router Send 不得触碰另一合成服务");
    assert_eq!(bystander.writes(), 0, "另一合成服务必须零业务写");
    assert_eq!(
        action_row_count_for(&f, "act_outbox_send"),
        1,
        "真实 Router Send 必须只落一行原始动作"
    );

    // worker 已就绪；恢复 target 后由生产 worker 异步派发。
    let confirmations_before_worker = f.plugin.confirmations();
    fixture_set_outbox_target_paused(&f, false);

    let confirmed = wait_action_state(
        &f.app,
        "act_outbox_send",
        "confirmed",
        Duration::from_secs(15),
    )
    .await;
    assert_eq!(
        confirmed["nativeId"].as_str(),
        Some("msg_act_outbox_send"),
        "worker 派发必须确认精确正式消息：{confirmed}"
    );
    assert!(
        f.plugin.confirmations() > confirmations_before_worker,
        "worker 派发必须经过 Windows bridge confirm_session（动作前 {} 次，动作后 {} 次）",
        confirmations_before_worker,
        f.plugin.confirmations()
    );
    assert_eq!(
        f.service.prompt_posts(),
        1,
        "worker 只允许一次 prompt；paths={:?}",
        f.service.paths()
    );
    assert_eq!(
        f.service.writes(),
        1,
        "worker 只允许一次业务写；paths={:?}",
        f.service.paths()
    );
    let bodies = f.service.prompt_bodies();
    assert_eq!(bodies.len(), 1, "worker 必须留下唯一一次 prompt 请求体");
    assert_eq!(
        bodies[0].get("id").and_then(Value::as_str),
        Some("msg_act_outbox_send")
    );
    assert_eq!(
        bodies[0].get("text").and_then(Value::as_str),
        Some("worker 队列消息")
    );
    assert_eq!(bystander.requests(), 0, "worker 派发不得触碰另一合成服务");
    assert_eq!(bystander.writes(), 0, "另一合成服务应始终保持零业务写");

    let row = action_ledger_row(&f, "act_outbox_send");
    assert_eq!(row.0, f.session_id, "worker 动作账本会话不得漂移");
    assert_eq!(row.2, i64::from(std::process::id()));
    assert_eq!(row.4, f.directory, "worker 动作账本目录不得漂移");
    assert_eq!(row.6, "confirmed", "worker 动作账本必须 confirmed");
    assert_eq!(row.7.as_deref(), Some("msg_act_outbox_send"));
    assert_eq!(
        action_row_count_for(&f, "act_outbox_send"),
        1,
        "worker 的同一 actionId 只允许一行账本"
    );
}

/// 丢回执/不可读回执：正式消息已写入、客户端只看到未知；重复同 actionId 不得重发，
/// 只读 verify 才能收敛为 confirmed。
#[tokio::test]
async fn windows_lost_prompt_reply_repeat_action_does_not_duplicate_b1() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::ExplicitB1).await;
    let token = f.binding_token.clone();
    let sid = f.session_id.clone();
    let confirmations_before_action = f.plugin.confirmations();
    let body = send_body(&sid, &token, "act_lost_send_b1", "B1 丢回执探针");
    f.service.lose_next_prompt_reply();

    let (status, text) = post_action(&f, body.clone()).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "丢回执不是请求失败，必须 200 + Unknown：{status}: {text}"
    );
    let first = json(&text);
    assert_eq!(
        first.get("state").and_then(Value::as_str),
        Some("unconfirmed"),
        "不可读回执只能记 unknown：{first}"
    );
    assert!(
        first.get("reasonCode").and_then(Value::as_str).is_some(),
        "unknown 必须携带受控理由码：{first}"
    );
    assert_eq!(
        f.service.prompt_posts(),
        1,
        "首次派发只允许一次 prompt；paths={:?}",
        f.service.paths()
    );
    assert_eq!(f.service.writes(), 1, "首次派发只允许一次业务写");
    assert!(
        f.plugin.confirmations() > confirmations_before_action,
        "首次派发必须经过 Windows bridge confirm_session（动作前 {} 次，动作后 {} 次）",
        confirmations_before_action,
        f.plugin.confirmations()
    );

    // 重复同 actionId 同载荷：返回既有 unknown，绝不第二次 POST /prompt。
    let (status, text) = post_action(&f, body.clone()).await;
    assert_eq!(status, StatusCode::OK, "重复动作必须返回既有视图：{text}");
    let repeated = json(&text);
    assert_eq!(
        repeated.get("state").and_then(Value::as_str),
        Some("unconfirmed"),
        "verify 前重复动作必须保持 unknown：{repeated}"
    );
    assert_eq!(
        f.service.prompt_posts(),
        1,
        "重复动作不得二次 prompt；paths={:?}",
        f.service.paths()
    );
    assert_eq!(f.service.writes(), 1, "重复动作不得二次业务写");
    assert_eq!(
        action_row_count_for(&f, "act_lost_send_b1"),
        1,
        "同一 actionId 只允许一行账本"
    );

    // 只读核对才能收敛：读正式消息页并确认精确 id，不重发。
    let (status, text) = call(
        &f.app,
        opencode_http::req(
            "POST",
            "/m/api/v1/opencode/actions/act_lost_send_b1/verify",
            Some(COOKIE),
            None,
        ),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "只读 verify 必须成功：{status}: {text}"
    );
    let verified = json(&text);
    assert_eq!(
        verified.get("state").and_then(Value::as_str),
        Some("confirmed"),
        "正式消息页已含 msg_act_lost_send_b1，verify 必须 confirmed：{verified}"
    );
    assert_eq!(
        verified.get("nativeId").and_then(Value::as_str),
        Some("msg_act_lost_send_b1")
    );
    assert_eq!(f.service.prompt_posts(), 1, "verify 不得重发");
    assert_eq!(f.service.writes(), 1, "verify 只读，不得业务写");

    // 确认后再次重复同动作：返回 confirmed，仍不得重发。
    let (status, text) = post_action(&f, body).await;
    assert_eq!(status, StatusCode::OK, "确认后重复动作必须 200：{text}");
    let after = json(&text);
    assert_eq!(
        after.get("state").and_then(Value::as_str),
        Some("confirmed"),
        "确认后重复动作必须返回 confirmed：{after}"
    );
    assert_eq!(f.service.prompt_posts(), 1, "确认后重复动作不得重发");
    assert_eq!(f.service.writes(), 1, "确认后重复动作不得业务写");
    let row = action_ledger_row(&f, "act_lost_send_b1");
    assert_eq!(row.0, f.session_id);
    assert_eq!(row.4, f.directory);
    assert_eq!(row.6, "confirmed");
    assert_eq!(row.7.as_deref(), Some("msg_act_lost_send_b1"));
    assert_eq!(action_row_count_for(&f, "act_lost_send_b1"), 1);
}

/// 丢回执 → 重启 → 只读 verify 的共用断言（A / B1 两条产品入口各一）。
///
/// 重启只换 Router/NativeHub：同一内存 DeviceStore、同一隔离 discovery、同一个
/// 真实窗口/服务进程与磁盘登记全部保留。重启后的 Router 在任何 view 之前直接
/// verify，证明回读只依赖动作行保存的原目标，而不是新预载的视图状态。
async fn assert_restart_verify_after_lost_reply(case: Case) {
    let f = start_case(case).await;
    let token = f.binding_token.clone();
    let sid = f.session_id.clone();
    let action_id = format!("act_restart_lost_{}", case.tag());
    let native_id = format!("msg_{action_id}");
    let prompt_path = format!("POST /api/session/{sid}/prompt");

    // 首轮：正式写入已发生但回执不可读 → Unknown；仍只允许一次 POST。
    let confirmations_before_first = f.plugin.confirmations();
    f.service.lose_next_prompt_reply();
    let (status, text) = post_action(&f, send_body(&sid, &token, &action_id, "重启核对探针")).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "丢回执不是请求失败：{status}: {text}"
    );
    let first = json(&text);
    assert_eq!(
        first.get("state").and_then(Value::as_str),
        Some("unconfirmed"),
        "不可读回执只能记 unknown：{first}"
    );
    assert!(
        f.plugin.confirmations() > confirmations_before_first,
        "首轮写入必须经过生产 bridge confirm_session，不得裸 HTTP 发送"
    );
    assert_eq!(
        f.service.prompt_posts(),
        1,
        "首轮只允许一次 prompt；paths={:?}",
        f.service.paths()
    );
    assert_eq!(f.service.writes(), 1, "首轮只允许一次业务写");

    let before = action_ledger_row(&f, &action_id);
    assert_eq!(
        before.6, "unconfirmed",
        "重启前账本必须保持 unknown：{before:?}"
    );
    assert_eq!(before.7, None, "unknown 行不得已有 native id：{before:?}");
    let frozen = frozen_binding(&f, &action_id).expect("首轮必须冻结 Windows 发送绑定");
    assert!(!frozen.is_empty(), "冻结绑定不得为空");
    let devices_before = active_device_count(&f);

    // 磁盘登记快照：重启只能换内存 Hub，不得重写服务/窗口登记。
    let service_registration =
        std::fs::read(f.home.join(".local/state/opencode/service.json")).ok();
    let window_registration_path = f
        .home
        .join(".tuvis")
        .join("opencode-tui")
        .join(format!("{}.json", f.window.pid()));
    let window_registration =
        std::fs::read(&window_registration_path).expect("真实窗口必须保留自登记文件");

    let f = f.restart_router().await;

    // 重启后的证据：同一库/登记仍在，冻结目标未丢，且没有预载任何 view。
    assert_eq!(
        active_device_count(&f),
        devices_before,
        "重启必须复用同一配对内存库"
    );
    assert_eq!(
        std::fs::read(f.home.join(".local/state/opencode/service.json")).ok(),
        service_registration,
        "重启不得重写服务登记文件"
    );
    assert_eq!(
        std::fs::read(&window_registration_path).expect("窗口自登记必须仍可读"),
        window_registration,
        "重启不得重写窗口自登记文件"
    );
    assert_eq!(
        frozen_binding(&f, &action_id).as_deref(),
        Some(frozen.as_str()),
        "动作行的冻结发送绑定必须跨重启保留"
    );
    let restarted_row = action_ledger_row(&f, &action_id);
    assert_eq!(
        restarted_row.6, "unconfirmed",
        "重启本身不得把未知结果改成定案：{restarted_row:?}"
    );
    assert_eq!(restarted_row.7, None);
    assert!(
        f.state
            .opencode_native
            .windows_read_revision_for_tests(&sid, &token)
            .is_none(),
        "重启后的 Router 在 verify 前不得预载任何 view 修订"
    );

    // 生产后台采集（每 3s 轮询的同源入口）只刷新观察新鲜度，不是 view。
    f.sources.collect(&f.home).await;
    let confirmations_before_verify = f.plugin.confirmations();
    assert_eq!(
        confirmations_before_verify, 0,
        "重启后的新桥在 verify 前不得有确认帧"
    );

    // 不拉 view，直接只读核对：必须从动作行原目标重发现原窗口/服务。
    let (status, text) = call(
        &f.app,
        opencode_http::req(
            "POST",
            &format!("/m/api/v1/opencode/actions/{action_id}/verify"),
            Some(COOKIE),
            None,
        ),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "重启后只读 verify 必须成功：{status}: {text}"
    );
    let verified = json(&text);
    assert_eq!(
        verified.get("state").and_then(Value::as_str),
        Some("confirmed"),
        "原服务正式消息页已含 {native_id}，重启后 verify 必须 confirmed：{verified}"
    );
    assert_eq!(
        verified.get("nativeId").and_then(Value::as_str),
        Some(native_id.as_str()),
        "重启后 verify 必须返回同一正式消息 id：{verified}"
    );

    // 只读核对：不重发、不新增任何业务写、不重新经过 bridge 确认。
    assert_eq!(
        f.service.prompt_posts(),
        1,
        "重启后 verify 不得二次 POST /prompt；paths={:?}",
        f.service.paths()
    );
    assert_eq!(
        f.service.writes(),
        1,
        "重启后 verify 不得产生非 GET；paths={:?}",
        f.service.paths()
    );
    assert_eq!(
        f.service
            .paths()
            .iter()
            .filter(|path| *path == &prompt_path)
            .count(),
        1,
        "整次重启前后只允许一次 POST /prompt；paths={:?}",
        f.service.paths()
    );
    assert_eq!(
        f.plugin.confirmations(),
        confirmations_before_verify,
        "只读 verify 不得触发 bridge confirm_session"
    );
    assert!(
        f.state
            .opencode_native
            .windows_read_revision_for_tests(&sid, &token)
            .is_none(),
        "只读 verify 不得为重启后的 Router 安装 view 修订"
    );

    let row = action_ledger_row(&f, &action_id);
    assert_eq!(row.0, sid, "动作账本会话不得漂移");
    assert_eq!(row.4, f.directory, "动作账本目录不得漂移");
    assert_eq!(row.6, "confirmed", "重启后 verify 必须落 confirmed");
    assert_eq!(
        row.7.as_deref(),
        Some(native_id.as_str()),
        "动作账本 native_id 必须是同一正式消息 id"
    );
    assert_eq!(
        action_row_count_for(&f, &action_id),
        1,
        "重启前后同一 actionId 只允许一行账本"
    );
    assert_eq!(
        frozen_binding(&f, &action_id).as_deref(),
        Some(frozen.as_str()),
        "verify 不得改写或补写冻结绑定"
    );
    let bodies = f.service.prompt_bodies();
    assert_eq!(bodies.len(), 1, "整次重启前后只允许一次 prompt 请求体");
    assert_eq!(
        bodies[0].get("id").and_then(Value::as_str),
        Some(native_id.as_str()),
        "首轮 POST 的业务 id 必须与 verify 收敛的 native id 一致"
    );
}

#[tokio::test]
async fn windows_restart_verify_after_lost_reply_registered_a_confirms_saved_action_once() {
    let _serial = fixture_serial_guard().await;
    assert_restart_verify_after_lost_reply(Case::RegisteredA).await;
}

#[tokio::test]
async fn windows_restart_verify_after_lost_reply_explicit_b1_confirms_saved_action_once() {
    let _serial = fixture_serial_guard().await;
    assert_restart_verify_after_lost_reply(Case::ExplicitB1).await;
}

/// 真实同端口 listener 换代：手动首条丢回执后停掉产品可见 listener，由真实子进程在
/// 原进程仍存活时，确认未知不得归档动作或再次发包。
#[tokio::test]
async fn windows_live_generation_rejects_confirm_unknown_without_redispatch() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::ExplicitB1).await;
    let action_id = "act_live_confirm_unknown";
    f.service.drop_next_prompt_record();
    f.service.lose_next_prompt_reply();
    let (status, text) = post_action(
        &f,
        send_body(&f.session_id, &f.binding_token, action_id, "活代际未知动作"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert_eq!(json(&text)["state"], "unconfirmed", "{text}");
    assert_eq!(f.service.prompt_posts(), 1);
    assert_eq!(f.service.writes(), 1);
    let before = action_ledger_row(&f, action_id);
    let (status, text) = call(
        &f.app,
        opencode_http::req(
            "POST",
            &format!("/m/api/v1/opencode/actions/{action_id}/confirm-unknown"),
            Some(COOKIE),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{text}");
    assert_eq!(json(&text)["reasonCode"], "OC_ACTION_STATE", "{text}");
    assert_eq!(action_ledger_row(&f, action_id), before, "拒绝不得改写账本");
    assert_eq!(f.service.prompt_posts(), 1, "确认不得重发 prompt");
    assert_eq!(f.service.writes(), 1, "确认不得产生业务写");
}

/// 用真实已退出的进程身份构造历史已受理账本；无消息证据时核对不改状态。
#[tokio::test]
async fn windows_dead_generation_verify_without_message_keeps_acknowledged() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::ExplicitB1).await;
    let action_id = "act_dead_no_evidence_seeded";
    let native_id = format!("msg_{action_id}");
    f.service.drop_next_prompt_record();
    f.service.lose_next_prompt_reply();
    let (status, text) = post_action(
        &f,
        send_body(&f.session_id, &f.binding_token, action_id, "无正式消息证据"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert_eq!(json(&text)["state"], "unconfirmed", "{text}");
    assert_eq!(f.service.prompt_posts(), 1);
    assert_eq!(f.service.writes(), 1);

    // 已受理行是测试种状态，不声称此测试验证了原代际的受理过程。
    let mut old_process = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Start-Sleep -Seconds 60",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("启动隔离的旧代际进程");
    let old_pid = old_process.id();
    let old_started = production_process_fact(old_pid).expect("读取旧进程真实启动时间");
    old_process.kill().expect("结束旧代际进程");
    old_process.wait().expect("等待旧代际退出");
    f.sources.dead_generations.lock().unwrap().insert(old_pid);
    f.store.with(|conn| {
        assert_eq!(
            conn.execute(
                "UPDATE opencode_native_actions SET service_id=?1, runtime_pid=?2, \
             runtime_started_at_ms=?3, state='acknowledged', native_id=?4 WHERE action_id=?5",
                rusqlite::params![
                    "ended-fixture-service",
                    old_pid,
                    old_started,
                    native_id,
                    action_id
                ],
            )
            .unwrap(),
            1
        );
    });
    let before = action_ledger_row(&f, action_id);
    let (status, text) = call(
        &f.app,
        opencode_http::req(
            "POST",
            &format!("/m/api/v1/opencode/actions/{action_id}/verify"),
            Some(COOKIE),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let verified = json(&text);
    assert_eq!(verified["state"], "acknowledged", "{text}");
    assert_eq!(verified["nativeId"], native_id, "{text}");
    assert_eq!(
        action_ledger_row(&f, action_id),
        before,
        "无证据不得改写账本"
    );
    assert_eq!(f.service.prompt_posts(), 1, "核对不得重发");
    assert_eq!(f.service.writes(), 1, "核对不得产生业务写");
}

/// 死代际已受理账本遇到当前服务的精确消息证据时：Windows 逐窗路径下 verify **不跨代
/// 自动确认**——保持 acknowledged、宣告 runtimeDead、nativeId 保留、零跨代业务读/写；
/// 定案由用户走 confirm-unknown 出口（有精确消息证据 ⇒ confirmed），全程零重投。
#[tokio::test]
async fn windows_dead_generation_verify_keeps_state_and_exposes_archive_exit() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::ExplicitB1).await;
    let action_id = "act_dead_with_evidence_seeded";
    let native_id = format!("msg_{action_id}");
    f.service.drop_next_prompt_record();
    f.service.lose_next_prompt_reply();
    let (status, text) = post_action(
        &f,
        send_body(&f.session_id, &f.binding_token, action_id, "正式消息证据"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert_eq!(json(&text)["state"], "unconfirmed", "{text}");
    assert_eq!(f.service.prompt_posts(), 1);
    assert_eq!(f.service.writes(), 1);
    let mut old_process = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Start-Sleep -Seconds 60",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("启动隔离的旧代际进程");
    let old_pid = old_process.id();
    let old_started = production_process_fact(old_pid).expect("读取旧进程真实启动时间");
    old_process.kill().expect("结束旧代际进程");
    old_process.wait().expect("等待旧代际退出");
    f.sources.dead_generations.lock().unwrap().insert(old_pid);
    f.store.with(|conn| {
        assert_eq!(
            conn.execute(
                "UPDATE opencode_native_actions SET service_id=?1, runtime_pid=?2, \
             runtime_started_at_ms=?3, state='acknowledged', native_id=?4 WHERE action_id=?5",
                rusqlite::params![
                    "ended-fixture-service",
                    old_pid,
                    old_started,
                    native_id,
                    action_id
                ],
            )
            .unwrap(),
            1
        );
    });
    f.service.seed_user_message(&native_id, "正式消息证据");
    let before = action_ledger_row(&f, action_id);
    let requests_before = f.service.requests();
    let writes_before = f.service.writes();
    let (status, text) = call(
        &f.app,
        opencode_http::req(
            "POST",
            &format!("/m/api/v1/opencode/actions/{action_id}/verify"),
            Some(COOKIE),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let verified = json(&text);
    assert_eq!(
        verified["state"], "acknowledged",
        "逐窗核对不跨代自动确认: {text}"
    );
    assert_eq!(
        verified["runtimeDead"], true,
        "死代际必须宣告出口在场: {text}"
    );
    assert_eq!(verified["nativeId"], native_id, "{text}");
    assert_eq!(action_ledger_row(&f, action_id), before, "核对零改写账本");
    assert_eq!(f.service.requests(), requests_before, "核对零跨代业务读");
    assert_eq!(f.service.writes(), writes_before, "核对零跨代业务写");
    assert_eq!(f.service.prompt_posts(), 1, "核对不得重发");
    // 用户出口：confirm-unknown 按精确消息证据分流（有 ⇒ confirmed，无 ⇒ unknown_confirmed）。
    let uri = format!("/m/api/v1/opencode/actions/{action_id}/confirm-unknown");
    let (status, text) = call(&f.app, opencode_http::req("POST", &uri, Some(COOKIE), None)).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let archived = json(&text);
    assert_eq!(
        archived["state"], "confirmed",
        "精确消息证据 ⇒ confirmed: {text}"
    );
    assert_eq!(archived["nativeId"], native_id, "{text}");
    assert_eq!(action_ledger_row(&f, action_id).6, "confirmed");
    assert_eq!(f.service.prompt_posts(), 1, "归档不得重发");
    assert_eq!(f.service.writes(), 1, "归档不得产生业务写");
}

/// 已死代际且没有正式消息时，显式确认只归档原行并保持幂等。
#[tokio::test]
async fn windows_dead_generation_confirm_unknown_archives_without_redispatch() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::ExplicitB1).await;
    let action_id = "act_dead_archive_seeded";
    let native_id = format!("msg_{action_id}");
    f.service.drop_next_prompt_record();
    f.service.lose_next_prompt_reply();
    let (status, text) = post_action(
        &f,
        send_body(&f.session_id, &f.binding_token, action_id, "确认未知"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert_eq!(json(&text)["state"], "unconfirmed", "{text}");
    assert_eq!(f.service.prompt_posts(), 1);
    let mut old_process = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Start-Sleep -Seconds 60",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("启动隔离的旧代际进程");
    let old_pid = old_process.id();
    let old_started = production_process_fact(old_pid).expect("读取旧进程真实启动时间");
    old_process.kill().expect("结束旧代际进程");
    old_process.wait().expect("等待旧代际退出");
    f.sources.dead_generations.lock().unwrap().insert(old_pid);
    f.store.with(|conn| {
        assert_eq!(
            conn.execute(
                "UPDATE opencode_native_actions SET service_id=?1, runtime_pid=?2, \
             runtime_started_at_ms=?3, state='acknowledged', native_id=?4 WHERE action_id=?5",
                rusqlite::params![
                    "ended-fixture-service",
                    old_pid,
                    old_started,
                    native_id,
                    action_id
                ],
            )
            .unwrap(),
            1
        );
    });
    let uri = format!("/m/api/v1/opencode/actions/{action_id}/confirm-unknown");
    for attempt in 0..2 {
        let (status, text) =
            call(&f.app, opencode_http::req("POST", &uri, Some(COOKIE), None)).await;
        assert_eq!(status, StatusCode::OK, "attempt {attempt}: {text}");
        let archived = json(&text);
        assert_eq!(
            archived["state"], "unknown_confirmed",
            "attempt {attempt}: {text}"
        );
        assert_eq!(archived["reasonCode"], "user_confirmed_unknown", "{text}");
        assert_eq!(archived["nativeId"], native_id, "{text}");
        assert_eq!(f.service.prompt_posts(), 1, "归档不得重发");
        assert_eq!(f.service.writes(), 1, "归档不得产生业务写");
    }
    assert_eq!(action_ledger_row(&f, action_id).6, "unknown_confirmed");
}

/// 归档核对找到原生正式消息时必须保留确认结果。
#[tokio::test]
async fn windows_dead_generation_confirm_unknown_with_message_confirms() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::ExplicitB1).await;
    let action_id = "act_dead_archive_evidence_seeded";
    let native_id = format!("msg_{action_id}");
    f.service.drop_next_prompt_record();
    f.service.lose_next_prompt_reply();
    let (status, text) = post_action(
        &f,
        send_body(
            &f.session_id,
            &f.binding_token,
            action_id,
            "归档时的正式证据",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert_eq!(json(&text)["state"], "unconfirmed", "{text}");
    assert_eq!(f.service.prompt_posts(), 1);
    let mut old_process = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Start-Sleep -Seconds 60",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("启动隔离的旧代际进程");
    let old_pid = old_process.id();
    let old_started = production_process_fact(old_pid).expect("读取旧进程真实启动时间");
    old_process.kill().expect("结束旧代际进程");
    old_process.wait().expect("等待旧代际退出");
    f.sources.dead_generations.lock().unwrap().insert(old_pid);
    f.store.with(|conn| {
        assert_eq!(
            conn.execute(
                "UPDATE opencode_native_actions SET service_id=?1, runtime_pid=?2, \
             runtime_started_at_ms=?3, state='acknowledged', native_id=?4 WHERE action_id=?5",
                rusqlite::params![
                    "ended-fixture-service",
                    old_pid,
                    old_started,
                    native_id,
                    action_id
                ],
            )
            .unwrap(),
            1
        );
    });
    f.service.seed_user_message(&native_id, "归档时的正式证据");
    let (status, text) = call(
        &f.app,
        opencode_http::req(
            "POST",
            &format!("/m/api/v1/opencode/actions/{action_id}/confirm-unknown"),
            Some(COOKIE),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let archived = json(&text);
    assert_eq!(archived["state"], "confirmed", "{text}");
    assert_eq!(archived["nativeId"], native_id, "{text}");
    assert_eq!(action_ledger_row(&f, action_id).6, "confirmed");
    assert_eq!(f.service.prompt_posts(), 1, "归档不得重发");
    assert_eq!(f.service.writes(), 1, "归档不得产生业务写");
}

/// 同一端口/同一口令接管（自报新 PID，只暴露 /api/info，记录任何 HTTP 请求）；窗口
/// 重连后旧 token view/action 必须 generation/pid 受控拒绝，新 listener 只允许只读
/// `/api/info`、零业务请求；旧动作只读 verify 保持 unknown，绝不 POST。
#[tokio::test]
async fn windows_same_port_listener_process_replacement_keeps_old_action_unknown_without_native_write(
) {
    let _serial = fixture_serial_guard().await;
    let mut f = start_case_with_reconnect(Case::ExplicitB1, true).await;
    let token = f.binding_token.clone();
    let sid = f.session_id.clone();
    let action_id = "act_same_port_listener_replace";
    let old_port = f.service.port();
    let gen1_pid = i64::from(std::process::id());

    // 首轮：正式写入发生但回执不可读 -> unknown；仍只允许一次 POST。
    let confirmations_before_first = f.plugin.confirmations();
    f.service.lose_next_prompt_reply();
    let (status, text) =
        post_action(&f, send_body(&sid, &token, action_id, "同端口换代探针")).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "丢回执不是请求失败：{status}: {text}"
    );
    let first = json(&text);
    assert_eq!(
        first.get("state").and_then(Value::as_str),
        Some("unconfirmed"),
        "不可读回执只能记 unknown：{first}"
    );
    assert!(
        f.plugin.confirmations() > confirmations_before_first,
        "首轮写入必须经过生产 bridge confirm_session，不得裸 HTTP 发送"
    );
    assert_eq!(
        f.service.prompt_posts(),
        1,
        "首轮只允许一次 prompt；paths={:?}",
        f.service.paths()
    );
    assert_eq!(f.service.writes(), 1, "首轮只允许一次业务写");
    let gen1_prompt_posts = f.service.prompt_posts();
    let gen1_writes = f.service.writes();
    let before = action_ledger_row(&f, action_id);
    assert_eq!(
        before.6, "unconfirmed",
        "换代前账本必须保持 unknown：{before:?}"
    );
    assert_eq!(before.7, None, "unknown 行不得已有 native id：{before:?}");
    let frozen = frozen_binding(&f, action_id).expect("首轮必须冻结 Windows 发送绑定");

    // 真实换代：先确定性地停掉旧 listener（等待 socket drop），再由独立子进程在
    // 同一端口/同一口令接管；子进程 PID 与旧服务进程不同。
    f.service.shutdown().await;
    let replacement =
        ReplacementListener::start(old_port, f.service.auth_header(), SERVICE_VERSION);
    let _replacement_permit = FixtureServicePermit::new(&f.sources, replacement.pid());
    assert_eq!(replacement.port(), old_port, "替换 listener 必须同端口");
    assert_ne!(
        i64::from(replacement.pid()),
        gen1_pid,
        "替换 listener 必须是不同进程（旧 PID {gen1_pid}）"
    );
    // 合成窗口按同一 argv 端点重连；accept 证明内核连接已指向新进程。
    // 旧 listener 的 accept 任务可能仍持有旧连接，写 trigger 让窗口显式关闭旧连接后重连。
    let reconnect_trigger = f.home.join(".tuvis").join("reconnect-now");
    std::fs::write(&reconnect_trigger, b"1").expect("触发窗口重连");
    replacement.wait_accepted(1).await;
    let _ = std::fs::remove_file(&reconnect_trigger);
    // 旧连接 shutdown 与新 accept 之间让内核 TCP 表收敛（仅夹具稳定期，不参与断言）。
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        replacement.business_requests(),
        0,
        "窗口重连只允许 TCP accept（最多只读 /api/info），不得产生业务 HTTP 请求；requests={} paths={:?}",
        replacement.requests(),
        replacement.paths()
    );

    f.sources.collect(&f.home).await;

    // 旧绑定只读 view 必须受控拒绝，且不得触达新 listener（含临时 /api/info 探测）。
    let replacement_requests_before_view = replacement.requests();
    let (status, text) = call(&f.app, view_with_expected_binding(&sid, &token)).await;
    assert_stale_rejection(status, &text, "同端口 listener 换代后的旧 view 绑定");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        replacement.requests(),
        replacement_requests_before_view,
        "旧绑定 GET 前后新 listener 的 HTTP 请求总数必须不变（不得临时探测 /api/info）；paths={:?}",
        replacement.paths()
    );
    assert_eq!(
        replacement.business_requests(),
        0,
        "旧绑定 view 不得触达新 listener 的业务面（最多只读 /api/info）；paths={:?}",
        replacement.paths()
    );

    // 旧 token 的新写动作：零 POST、零业务写、零 bridge 确认。
    let confirmations_before_action = f.plugin.confirmations();
    let (status, text) = post_action_app(
        &f.app,
        send_body(
            &sid,
            &token,
            "act_same_port_stale_write",
            "换代 listener 不应写出",
        ),
    )
    .await;
    assert_stale_rejection(status, &text, "同端口 listener 换代后的旧动作绑定");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        replacement.business_requests(),
        0,
        "旧动作不得触达新 listener 的业务面；paths={:?}",
        replacement.paths()
    );
    assert_eq!(
        f.plugin.confirmations(),
        confirmations_before_action,
        "旧动作不得触发 bridge 确认"
    );

    // 旧动作 verify 保持 unknown：新 listener 无业务证据，且只允许只读 /api/info。
    let confirmations_before_verify = f.plugin.confirmations();
    let (status, text) = call(
        &f.app,
        opencode_http::req(
            "POST",
            &format!("/m/api/v1/opencode/actions/{action_id}/verify"),
            Some(COOKIE),
            None,
        ),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "换代后只读 verify 必须成功：{status}: {text}"
    );
    let verified = json(&text);
    assert_eq!(
        verified.get("state").and_then(Value::as_str),
        Some("unconfirmed"),
        "新 listener 无业务证据，verify 必须保持 unknown：{verified}"
    );
    assert!(
        verified.get("nativeId").and_then(Value::as_str).is_none(),
        "unknown 不得伪造 nativeId：{verified}"
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        replacement.business_requests(),
        0,
        "verify 不得读取新 listener 的业务面；paths={:?}",
        replacement.paths()
    );
    assert_eq!(
        f.plugin.confirmations(),
        confirmations_before_verify,
        "只读 verify 不得触发 bridge 确认"
    );

    let after = action_ledger_row(&f, action_id);
    assert_eq!(after.6, "unconfirmed", "verify 不得把未知改成定案");
    assert_eq!(after.7, None, "verify 不得补写 native id");
    assert_eq!(
        frozen_binding(&f, action_id).as_deref(),
        Some(frozen.as_str()),
        "verify 不得改写冻结发送绑定"
    );
    assert_eq!(
        action_row_count_for(&f, action_id),
        1,
        "同一 actionId 只允许一行账本"
    );
    assert_eq!(gen1_prompt_posts, 1, "旧服务只允许一次 prompt");
    assert_eq!(gen1_writes, 1, "旧服务只允许一次业务写");
    assert_eq!(
        f.service.prompt_posts(),
        gen1_prompt_posts,
        "换代后旧服务不得再收到 prompt"
    );
    assert_eq!(
        f.service.writes(),
        gen1_writes,
        "换代后旧服务不得再收到业务写"
    );
    let prompt_path = format!("POST /api/session/{sid}/prompt");
    assert_eq!(
        f.service
            .paths()
            .iter()
            .filter(|path| *path == &prompt_path)
            .count(),
        1,
        "整场只允许一次 POST /prompt；paths={:?}",
        f.service.paths()
    );
    assert_eq!(
        replacement.business_requests(),
        0,
        "替换 listener 必须始终零业务请求；paths={:?}",
        replacement.paths()
    );
    assert!(
        replacement
            .paths()
            .iter()
            .all(|path| path == "GET /api/info"),
        "替换 listener 只允许只读 /api/info；paths={:?}",
        replacement.paths()
    );
}

/// 同 PID 插件 reload（boot 变化）后旧绑定零写：旧 token 的只读 view 与写动作
/// 都必须受控 stale/generation 拒绝，服务零非 GET，且不得触发 bridge 确认。
#[tokio::test]
async fn windows_same_pid_plugin_boot_change_rejects_old_binding_without_native_write() {
    let _serial = fixture_serial_guard().await;
    let (f, _) = start_boot_switch_case(false).await;
    let old_token = f.binding_token.clone();

    // 变化前旧绑定必须被产品读接受，证明后续拒绝不是「一开始就无效」。
    let (status, text) = call(
        &f.app,
        view_with_expected_binding(&f.session_id, &old_token),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "boot 变化前旧绑定必须有效：{status}: {text}"
    );
    // 同 PID 只换 plugin boot；observer 与 registration 同步切换后重新采集。
    f.window.set_boot(BOOT_A_RELOADED);
    f.sources.collect(&f.home).await;

    // 新观察应发布新 bindingToken；同 PID 不同 boot 不能被当成同一个绑定。
    let fresh = wait_view(&f.app, &f.home, &f.sources, &f.session_id).await;
    let new_token = fresh
        .get("bindingToken")
        .and_then(Value::as_str)
        .expect("boot 变化后的 view 必须发布 bindingToken");
    assert_ne!(
        new_token, old_token,
        "同 PID 新 boot 必须产生不同 bindingToken：{fresh}"
    );
    // 基线取在换 boot 后的新绑定状态探测之后：只统计旧 token 导致的桥确认。
    let confirmations_before = f.plugin.confirmations();

    // 旧 token 的只读 view 必须 stale。
    let (status, text) = call(
        &f.app,
        view_with_expected_binding(&f.session_id, &old_token),
    )
    .await;
    assert_stale_rejection(status, &text, "boot 变化后的旧 view 绑定");

    // 旧 token 的写动作必须零写拒绝。
    let (status, text) = post_action_app(
        &f.app,
        send_body(
            &f.session_id,
            &old_token,
            "act_boot_stale",
            "旧 boot 不应写出",
        ),
    )
    .await;
    assert_stale_rejection(status, &text, "boot 变化后的旧动作绑定");
    assert_eq!(
        f.service.prompt_posts(),
        0,
        "旧 boot 绑定不得产生 prompt；paths={:?}",
        f.service.paths()
    );
    assert_eq!(
        f.service.writes(),
        0,
        "旧 boot 绑定不得产生非 GET；paths={:?}",
        f.service.paths()
    );
    assert_eq!(
        f.plugin.confirmations(),
        confirmations_before,
        "旧 boot 绑定不得进入 bridge 确认"
    );
}

/// 同端口登记代际变化：同一 listener/端口上 registration 的 service_id 换代后，
/// 旧 binding 的只读 view 与写动作都必须 stale/generation 拒绝，服务零非 GET。
///
/// 注意：本夹具能确定性覆盖「同端口登记代际变化」；真实 listener/进程替换
/// （旧服务仍活、新服务接管同端口）仍需独立服务进程夹具，当前未覆盖。
#[tokio::test]
async fn windows_same_port_registration_generation_change_rejects_old_binding_without_native_write()
{
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let old_token = f.binding_token.clone();

    let (status, text) = call(
        &f.app,
        view_with_expected_binding(&f.session_id, &old_token),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "换代前旧绑定必须有效：{status}: {text}"
    );
    // 基线取在状态探测之后，只统计旧绑定导致的确认。
    let confirmations_before = f.plugin.confirmations();

    // 同一个 endpoint/端口、同一个监听方，只把登记身份切到新一代 service_id。
    write_registered_service(&f.home, SERVICE_A_ID_GEN2, &f.service);

    let (status, text) = call(
        &f.app,
        view_with_expected_binding(&f.session_id, &old_token),
    )
    .await;
    assert_stale_rejection(status, &text, "同端口登记换代后的旧 view 绑定");

    let (status, text) = post_action_app(
        &f.app,
        send_body(
            &f.session_id,
            &old_token,
            "act_same_port_stale",
            "同端口换代不应写出",
        ),
    )
    .await;
    assert_stale_rejection(status, &text, "同端口登记换代后的旧动作绑定");
    assert_eq!(
        f.service.prompt_posts(),
        0,
        "同端口换代旧绑定不得产生 prompt；paths={:?}",
        f.service.paths()
    );
    assert_eq!(
        f.service.writes(),
        0,
        "同端口换代旧绑定不得产生非 GET；paths={:?}",
        f.service.paths()
    );
    assert_eq!(
        f.plugin.confirmations(),
        confirmations_before,
        "同端口换代旧绑定不得进入 bridge 确认"
    );
}

/// 认领前断线：借生产仅测试闸确定性命中「写权链通过后、最终 claim 前」，
/// 杀掉真实窗口进程（服务 listener 仍活）后放行，断言旧动作零写拒绝。
///
/// 若入口门/写门尚未放开，动作在到达闸前就被拒绝，本用例以早退响应失败并
/// 明确报告；不使用 sleep 猜测时序，也不直接调用 flush。
#[tokio::test]
async fn windows_preclaim_disconnect_rejects_without_native_write() {
    let _serial = fixture_serial_guard().await;
    let (mut f, hold) = start_boot_switch_case(true).await;
    let hold = hold.expect("armed boot-switch fixture 必须返回认领前闸");
    let old_token = f.binding_token.clone();

    let (status, text) = call(
        &f.app,
        view_with_expected_binding(&f.session_id, &old_token),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "断线前旧绑定必须有效：{status}: {text}"
    );

    let body = send_body(
        &f.session_id,
        &old_token,
        "act_preclaim_disconnect",
        "认领前断线不应写出",
    );
    let app = f.app.clone();
    let mut post = tokio::spawn(async move { post_action_app(&app, body).await });

    let reached = tokio::select! {
        _ = hold.started.notified() => true,
        joined = &mut post => {
            let (status, text) = joined.expect("动作请求任务不得 panic");
            panic!("动作未到达认领前闸，当前更早门已拒绝：{status}: {text}");
        }
        _ = tokio::time::sleep(Duration::from_secs(10)) => false,
    };
    if !reached {
        post.abort();
        panic!("动作 10s 内未到达认领前闸；缺口=写门/绑定/入队前门无可确定性放行");
    }

    // 闸内（claim 之前）关闭真实窗口与服务连接；服务 listener 仍活，任何
    // 误写都会被 prompt_posts / writes 计数抓到。
    f.window.kill();
    hold.release.notify_one();

    let (status, text) = post.await.expect("动作请求任务不得 panic");
    assert_stale_rejection(status, &text, "认领前断线");
    assert_eq!(
        f.service.prompt_posts(),
        0,
        "认领前断线不得产生 prompt；paths={:?}",
        f.service.paths()
    );
    assert_eq!(
        f.service.writes(),
        0,
        "认领前断线不得产生非 GET；paths={:?}",
        f.service.paths()
    );
}

/// 凭据代际：PID、窗口、端口都不变，仅登记口令轮换。新详情可建立新来源，
/// 但冻结在旧凭据代际的排队动作不得派发，两个来源的业务写次数都为零。
#[tokio::test]
async fn windows_queued_action_is_not_dispatched_after_credential_rotation_only() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let token = f.binding_token.clone();
    let sid = f.session_id.clone();

    fixture_set_outbox_target_paused(&f, true);
    let (status, text) = post_action(
        &f,
        send_body(&sid, &token, "act_cred_rotate", "凭据轮换前入队"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "入队必须成功：{status}: {text}");
    assert_eq!(json(&text)["state"].as_str(), Some("queued"));
    let frozen = frozen_binding(&f, "act_cred_rotate").expect("入队行必须冻结绑定");
    assert!(
        frozen.contains("\"credential\""),
        "冻结绑定必须含非秘密凭据代际：{frozen}"
    );
    assert!(
        !frozen.contains(FAKE_REGISTERED_PASSWORD),
        "冻结绑定不得保存明文口令"
    );

    // 同 PID、同窗口、同端口：只轮换登记口令，服务端同时接受新口令。
    const ROTATED: &str = "service-a-password-rotated-after-queue";
    f.service.accept_additional_password(ROTATED);
    let state_file = f.home.join(".local/state/opencode/service.json");
    let mut reg: Value =
        serde_json::from_str(&std::fs::read_to_string(&state_file).expect("读登记")).unwrap();
    reg["password"] = json!(ROTATED);
    std::fs::write(&state_file, reg.to_string()).expect("写轮换后登记");

    // 新详情建立新来源（无令牌，走发现）：必须成功且 binding 不同。
    let view = wait_view(&f.app, &f.home, &f.sources, &sid).await;
    assert_ne!(
        view["binding"].as_str().or(view["bindingToken"].as_str()),
        Some(token.as_str()),
        "轮换后新来源必须是新绑定：{view}"
    );
    let writes_before = f.service.writes();

    fixture_set_outbox_target_paused(&f, false);
    start_opencode_outbox(&f.state, f.listener_token);
    // 负例没有可等待的完成事件：给 worker 数个轮询周期后断言仍未派发。
    tokio::time::sleep(Duration::from_secs(4)).await;
    let after =
        wait_action_state(&f.app, "act_cred_rotate", "queued", Duration::from_secs(2)).await;
    assert_eq!(after["state"].as_str(), Some("queued"), "{after}");
    assert_eq!(f.service.prompt_posts(), 0, "paths={:?}", f.service.paths());
    assert_eq!(f.service.writes(), writes_before, "凭据代际变化后零业务写");
    assert_eq!(
        action_ledger_row(&f, "act_cred_rotate").6,
        "queued",
        "账本必须保持 queued"
    );
}

/// 关写后（重建的 Hub 无任何新写证据）：原属主仍能 GET / verify 原动作；
/// 非属主与已撤权设备拿不到结果；全程零新业务写，新 Send 仍被拒。
#[tokio::test]
async fn windows_existing_action_stays_verifiable_after_write_admission_closed() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let token = f.binding_token.clone();
    let sid = f.session_id.clone();
    let action_id = "act_closed_gate_lost";
    let native_id = format!("msg_{action_id}");

    f.service.lose_next_prompt_reply();
    let (status, text) = post_action(&f, send_body(&sid, &token, action_id, "关写后核对")).await;
    assert_eq!(status, StatusCode::OK, "{status}: {text}");
    assert_eq!(json(&text)["state"].as_str(), Some("unconfirmed"));
    assert_eq!(f.service.prompt_posts(), 1);

    // 非属主设备：先配对，同库。
    const OTHER: &str = "dev-first-send-other";
    f.store.with(|conn| {
        persist_device(
            conn,
            &NewDevice {
                id: OTHER.to_string(),
                name: "非属主手机".to_string(),
                ua: "ua-other".to_string(),
                origin_ip: "127.0.0.1#other".to_string(),
                via: "lan".to_string(),
                paired_at: chrono::Utc::now().timestamp_millis(),
            },
        )
        .expect("写入第二台设备");
    });
    let other_cookie = format!("mam_device={OTHER}");

    let f = f.restart_router_with_write_evidence(false).await;
    f.sources.collect(&f.home).await;

    // 新 Send 在关写时仍被拒，且零业务写。
    let (status, text) = post_action(
        &f,
        send_body(&sid, &token, "act_closed_gate_new", "关写后的新发送"),
    )
    .await;
    assert_ne!(status, StatusCode::OK, "关写后新 Send 必须被拒：{text}");
    assert_eq!(f.service.prompt_posts(), 1, "关写后不得新增 prompt");

    // 非属主：不可枚举，也不得推进账本。
    let verify_uri = format!("/m/api/v1/opencode/actions/{action_id}/verify");
    let get_uri = format!("/m/api/v1/opencode/actions/{action_id}");
    for (method, uri) in [("GET", &get_uri), ("POST", &verify_uri)] {
        let (status, text) = call(
            &f.app,
            opencode_http::req(method, uri, Some(&other_cookie), None),
        )
        .await;
        assert_ne!(
            status,
            StatusCode::OK,
            "非属主 {method} 不得拿到结果：{text}"
        );
        assert!(
            !text.contains(&native_id),
            "非属主响应不得泄露原动作：{text}"
        );
    }
    assert_eq!(
        action_ledger_row(&f, action_id).6,
        "unconfirmed",
        "非属主不得推进账本"
    );

    // 属主：只读 GET 与 verify 均可用，且 verify 用原目标收敛为 confirmed。
    let (status, text) = call(
        &f.app,
        opencode_http::req("GET", &get_uri, Some(COOKIE), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "属主关写后 GET：{status}: {text}");
    assert_eq!(json(&text)["state"].as_str(), Some("unconfirmed"));
    let (status, text) = call(
        &f.app,
        opencode_http::req("POST", &verify_uri, Some(COOKIE), None),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "属主关写后 verify：{status}: {text}"
    );
    let verified = json(&text);
    assert_eq!(verified["state"].as_str(), Some("confirmed"), "{verified}");
    assert_eq!(verified["nativeId"].as_str(), Some(native_id.as_str()));

    // 撤权后同样拿不到结果。
    f.store
        .with(|conn| multi_agents_manager_lib::remote::pairing::revoke_device(conn, DEVICE_ID))
        .expect("撤销属主设备");
    let (status, text) = call(
        &f.app,
        opencode_http::req("GET", &get_uri, Some(COOKIE), None),
    )
    .await;
    assert_ne!(status, StatusCode::OK, "已撤权设备不得读取：{text}");
    assert!(!text.contains(&native_id));

    assert_eq!(f.service.prompt_posts(), 1, "全程只允许原来的一次 prompt");
    assert_eq!(f.service.writes(), 1, "全程零新业务写");
}

/// 写准入关闭后，重交已有意图只能读取属主的原动作，不能创建认领或重发。
#[tokio::test]
async fn windows_existing_action_replay_survives_closed_admission_without_new_claim() {
    let _serial = fixture_serial_guard().await;
    for expected in ["queued", "unconfirmed", "confirmed"] {
        let f = start_case(Case::RegisteredA).await;
        let action_id = format!("act_closed_replay_{expected}");
        let body = send_body(&f.session_id, &f.binding_token, &action_id, "原始意图");
        if expected == "queued" {
            fixture_set_outbox_target_paused(&f, true);
        } else if expected == "unconfirmed" {
            f.service.lose_next_prompt_reply();
        }
        let (status, text) = post_action(&f, body.clone()).await;
        assert_eq!(status, StatusCode::OK, "首个动作：{text}");
        assert_eq!(json(&text)["state"].as_str(), Some(expected), "{text}");

        const OTHER: &str = "dev-closed-replay-other";
        f.store.with(|conn| {
            persist_device(
                conn,
                &NewDevice {
                    id: OTHER.to_string(),
                    name: "另一设备".to_string(),
                    ua: "ua".to_string(),
                    origin_ip: "127.0.0.1#replay".to_string(),
                    via: "lan".to_string(),
                    paired_at: chrono::Utc::now().timestamp_millis(),
                },
            )
            .expect("写入隔离设备");
        });
        let f = f.restart_router_with_write_evidence(false).await;
        let before_row = action_ledger_row(&f, &action_id);
        let before_posts = f.service.prompt_posts();
        let before_writes = f.service.writes();
        let claims_before: i64 = f.store.with(|conn| {
            conn.query_row("SELECT COUNT(*) FROM opencode_native_claims", [], |row| {
                row.get(0)
            })
            .unwrap()
        });

        let (status, text) = post_action(&f, body.clone()).await;
        assert_eq!(status, StatusCode::OK, "关写后属主重交 {expected}：{text}");
        assert_eq!(json(&text)["state"].as_str(), Some(expected), "{text}");
        let other_cookie = format!("mam_device={OTHER}");
        let (status, text) = call(
            &f.app,
            opencode_http::req(
                "POST",
                "/m/api/v1/opencode/actions",
                Some(&other_cookie),
                Some(body.clone()),
            ),
        )
        .await;
        assert_ne!(status, StatusCode::OK, "非属主不得重交：{text}");
        // 只替换 actionId，确保不存在 ID 与他人 ID 的请求其余内容完全一致。
        let missing_id = format!("{action_id}_missing");
        let mut missing_body: Value = serde_json::from_str(&body).unwrap();
        missing_body["actionId"] = json!(missing_id);
        let (missing_status, missing_text) = call(
            &f.app,
            opencode_http::req(
                "POST",
                "/m/api/v1/opencode/actions",
                Some(&other_cookie),
                Some(missing_body.to_string()),
            ),
        )
        .await;
        assert_eq!(status, missing_status, "非属主不得通过状态码探知动作存在");
        assert_eq!(text, missing_text, "非属主不得通过响应体探知动作存在");
        assert_eq!(
            action_row_count_for(&f, &missing_id),
            0,
            "不存在的动作不得被认领"
        );
        let changed = send_body(&f.session_id, &f.binding_token, &action_id, "变更意图");
        let (status, text) = post_action(&f, changed).await;
        assert_ne!(status, StatusCode::OK, "变更意图不得重交：{text}");
        let mut unsupported: Value = serde_json::from_str(&body).unwrap();
        unsupported["operation"]["attachmentPaths"] = json!(["fixture-only.txt"]);
        let (status, text) = post_action(&f, unsupported.to_string()).await;
        assert_ne!(
            status,
            StatusCode::OK,
            "禁用的新形态不得借原 ID 新认领：{text}"
        );
        assert_eq!(action_ledger_row(&f, &action_id), before_row);
        assert_eq!(action_row_count_for(&f, &action_id), 1);
        let claims_after: i64 = f.store.with(|conn| {
            conn.query_row("SELECT COUNT(*) FROM opencode_native_claims", [], |row| {
                row.get(0)
            })
            .unwrap()
        });
        assert_eq!(claims_after, claims_before, "重交不得新增认领");
        assert_eq!(f.service.prompt_posts(), before_posts, "重交不得重发");
        assert_eq!(f.service.writes(), before_writes, "重交不得业务写");

        let verify_uri = format!("/m/api/v1/opencode/actions/{action_id}/verify");
        let (status, text) = call(
            &f.app,
            opencode_http::req("POST", &verify_uri, Some(COOKIE), None),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "原 ID verify 保留：{text}");
        assert_eq!(f.service.prompt_posts(), before_posts, "verify 不得重发");
        assert_eq!(f.service.writes(), before_writes, "verify 不得业务写");
    }
}

/// Task 3：verify **读取证据期间**设备被撤权（不是请求前就撤权——那样只会被外层
/// 设备门挡下，根本到不了受保护出口）。同步点插在「结论已定、尚未落账」处：
/// 受保护出口必须在同一账本锁内再复核设备，任何早退/结算路径都不得交出内容、
/// 不得推进账本、不得产生业务写。
#[tokio::test]
async fn windows_verify_revoked_while_reading_evidence_returns_no_content() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let token = f.binding_token.clone();
    let sid = f.session_id.clone();
    let action_id = "act_revoke_mid_verify";
    let native_id = format!("msg_{action_id}");

    // 先造一条 unconfirmed 行（已正式写入、回执丢失）——verify 有真实证据可读。
    f.service.lose_next_prompt_reply();
    let (status, text) = post_action(&f, send_body(&sid, &token, action_id, "在途撤权")).await;
    assert_eq!(status, StatusCode::OK, "{status}: {text}");
    assert_eq!(json(&text)["state"].as_str(), Some("unconfirmed"));
    assert_eq!(f.service.prompt_posts(), 1);
    // 前提：请求开始前设备仍然有效，撤权只能发生在读取证据的过程中。
    assert!(
        f.state.store.with(
            |conn| multi_agents_manager_lib::remote::pairing::device_valid(
                conn,
                DEVICE_ID,
                chrono::Utc::now().timestamp_millis()
            )
        ),
        "前置：请求开始时设备必须有效，否则测不到在途撤权"
    );

    let frozen_before = frozen_binding(&f, action_id).expect("必须已有冻结绑定");
    assert_eq!(action_ledger_row(&f, action_id).6, "unconfirmed");

    // 同步点：结论已定、落账前一刻撤权。
    let revoked = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let revoked_for_hook = Arc::clone(&revoked);
    let store_for_hook = f.store.clone();
    f.state
        .opencode_native
        .set_windows_action_before_settle_hook(Arc::new(move || {
            if revoked_for_hook.swap(true, std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            store_for_hook
                .with(|conn| {
                    multi_agents_manager_lib::remote::pairing::revoke_device(conn, DEVICE_ID)
                })
                .expect("同步点内撤权");
        }));

    let verify_uri = format!("/m/api/v1/opencode/actions/{action_id}/verify");
    let get_uri = format!("/m/api/v1/opencode/actions/{action_id}");
    let (status, text) = call(
        &f.app,
        opencode_http::req("POST", &verify_uri, Some(COOKIE), None),
    )
    .await;
    assert!(
        revoked.load(std::sync::atomic::Ordering::SeqCst),
        "同步点必须被命中，否则本用例没有覆盖在途撤权"
    );
    assert_ne!(
        status,
        StatusCode::OK,
        "在途撤权后 verify 不得返回动作内容：{text}"
    );
    assert!(
        !text.contains(&native_id),
        "在途撤权后响应不得泄露 native id：{text}"
    );

    // 撤权后 GET 同样拿不到内容。
    let (status, text) = call(
        &f.app,
        opencode_http::req("GET", &get_uri, Some(COOKIE), None),
    )
    .await;
    assert_ne!(
        status,
        StatusCode::OK,
        "撤权后 GET 不得返回动作内容：{text}"
    );
    assert!(
        !text.contains(&native_id),
        "撤权后 GET 不得泄露 native id：{text}"
    );

    // 账本零推进、冻结绑定不变、无新业务写。
    let row_after = action_ledger_row(&f, action_id);
    assert_eq!(
        row_after.6, "unconfirmed",
        "撤权后不得推进账本：{row_after:?}"
    );
    assert_eq!(row_after.7, None, "撤权后不得落 native id：{row_after:?}");
    assert_eq!(
        frozen_binding(&f, action_id).as_deref(),
        Some(frozen_before.as_str()),
        "撤权后不得改写冻结绑定"
    );
    assert_eq!(f.service.prompt_posts(), 1, "核对不得重发 prompt");
    assert_eq!(f.service.writes(), 1, "核对不得产生业务写");
}

/// Task 3：来源在**结算前**失效。verify 读到证据后、落账前来源连接已作废 ⇒
/// 不得用过期证据改账本，也不得交出动作内容。
#[tokio::test]
async fn windows_verify_source_invalidated_before_settlement_keeps_ledger_unknown() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let token = f.binding_token.clone();
    let sid = f.session_id.clone();
    let action_id = "act_source_invalid_before_settle";
    let native_id = format!("msg_{action_id}");

    f.service.lose_next_prompt_reply();
    let (status, text) = post_action(&f, send_body(&sid, &token, action_id, "结算前失效")).await;
    assert_eq!(status, StatusCode::OK, "{status}: {text}");
    assert_eq!(json(&text)["state"].as_str(), Some("unconfirmed"));
    assert_eq!(f.service.prompt_posts(), 1);

    let frozen_before = frozen_binding(&f, action_id).expect("必须已有冻结绑定");
    assert_eq!(action_ledger_row(&f, action_id).6, "unconfirmed");

    // 同步点：动作 GET/verify 读完证据后，把该动作的共享来源标记为失效，再放行结算。
    // 这与「客户端本地 invalidated 位」不同——失效来自服务端来源连接本身。
    let hub = Arc::clone(&f.state.opencode_native);
    let marked = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let marked_for_hook = Arc::clone(&marked);
    let hub_for_hook = Arc::clone(&hub);
    hub.set_windows_action_before_settle_hook(Arc::new(move || {
        if marked_for_hook.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        for client in hub_for_hook.windows_source_clients_for_tests() {
            client.invalidate();
        }
    }));

    let verify_uri = format!("/m/api/v1/opencode/actions/{action_id}/verify");
    let get_uri = format!("/m/api/v1/opencode/actions/{action_id}");
    for (method, uri) in [("POST", &verify_uri), ("GET", &get_uri)] {
        let (status, text) =
            call(&f.app, opencode_http::req(method, uri, Some(COOKIE), None)).await;
        if status == StatusCode::OK {
            assert!(
                !text.contains(&native_id),
                "来源失效后 {method} 不得交出动作内容：{text}"
            );
        }
    }
    assert!(
        marked.load(std::sync::atomic::Ordering::SeqCst),
        "同步点必须被命中，否则本用例没有覆盖结算前失效"
    );

    let row_after = action_ledger_row(&f, action_id);
    assert_eq!(
        row_after.6, "unconfirmed",
        "来源失效后不得推进账本：{row_after:?}"
    );
    assert_eq!(
        row_after.7, None,
        "来源失效后不得落 native id：{row_after:?}"
    );
    assert_eq!(
        frozen_binding(&f, action_id).as_deref(),
        Some(frozen_before.as_str()),
        "来源失效后不得改写冻结绑定"
    );
    assert_eq!(f.service.prompt_posts(), 1, "核对不得重发 prompt");
    assert_eq!(f.service.writes(), 1, "核对不得产生业务写");
}

/// 冷缓存：入队后重建 Hub/Router（丢失全部内存来源/投影），不打开详情、不预热，
/// 只由生产入口启动的 worker 从冻结绑定重新核验原目标并单次派发。
#[tokio::test]
async fn windows_outbox_worker_cold_cache_dispatches_frozen_target_once() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let token = f.binding_token.clone();
    let sid = f.session_id.clone();
    let bystander = SendService::start("b", &sid, &f.directory).await;

    fixture_set_outbox_target_paused(&f, true);
    let (status, text) = post_action(
        &f,
        send_body(&sid, &token, "act_cold_worker", "冷缓存队列消息"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{status}: {text}");
    assert_eq!(json(&text)["state"].as_str(), Some("queued"));
    assert_eq!(f.service.writes(), 0);

    let f = f.restart_router().await;
    f.sources.collect(&f.home).await;
    fixture_set_outbox_target_paused(&f, false);
    // 重建后只读账本：不得经 /opencode/view 预热。
    assert_eq!(f.service.writes(), 0, "重建本身零写");

    assert!(
        f.state
            .opencode_native
            .windows_native_entry_available_for_tests(),
        "前置：重建后的 Hub 必须仍持有测试写证据，否则 worker 不会启动"
    );
    let join_ok: bool = f.state.store.with(|conn| {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM opencode_outbox o JOIN opencode_native_actions a ON a.action_id=o.action_id AND a.session_id=o.session_id JOIN opencode_outbox_targets t ON t.session_id=a.session_id AND t.directory=a.directory WHERE a.action_id='act_cold_worker' AND t.paused=0 AND a.state='queued' AND o.command_json IS NOT NULL)",
            [],
            |r| r.get(0),
        )
        .expect("read worker join")
    });
    assert!(join_ok, "PREMISE: worker target JOIN must hold");
    start_opencode_outbox(&f.state, f.listener_token);
    let confirmed = wait_action_state(
        &f.app,
        "act_cold_worker",
        "confirmed",
        Duration::from_secs(20),
    )
    .await;
    assert_eq!(
        confirmed["nativeId"].as_str(),
        Some("msg_act_cold_worker"),
        "{confirmed}"
    );
    assert_eq!(f.service.prompt_posts(), 1, "paths={:?}", f.service.paths());
    assert_eq!(f.service.writes(), 1);
    assert_eq!(bystander.requests(), 0);
    assert_eq!(bystander.writes(), 0);
    let row = action_ledger_row(&f, "act_cold_worker");
    assert_eq!(row.6, "confirmed");
    assert_eq!(action_row_count_for(&f, "act_cold_worker"), 1);
}

/// 冷缓存负例：入队后重建 Hub，再轮换凭据代际；worker 不得派发，也不重投。
#[tokio::test]
async fn windows_cold_worker_rejects_rotated_credential_without_native_write() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let token = f.binding_token.clone();
    let sid = f.session_id.clone();
    fixture_set_outbox_target_paused(&f, true);
    let (status, text) =
        post_action(&f, send_body(&sid, &token, "act_cold_rot", "冷缓存轮换")).await;
    assert_eq!(status, StatusCode::OK, "{status}: {text}");

    let f = f.restart_router().await;
    f.sources.collect(&f.home).await;
    const ROTATED: &str = "service-a-password-rotated-cold";
    f.service.accept_additional_password(ROTATED);
    let state_file = f.home.join(".local/state/opencode/service.json");
    let mut reg: Value =
        serde_json::from_str(&std::fs::read_to_string(&state_file).expect("读登记")).unwrap();
    reg["password"] = json!(ROTATED);
    std::fs::write(&state_file, reg.to_string()).expect("写轮换登记");

    fixture_set_outbox_target_paused(&f, false);
    start_opencode_outbox(&f.state, f.listener_token);
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(f.service.prompt_posts(), 0, "paths={:?}", f.service.paths());
    assert_eq!(f.service.writes(), 0);
    assert_eq!(action_ledger_row(&f, "act_cold_rot").6, "queued");
}

/// 冷缓存交错负例：冻结核验已通过后，在锁外同步点轮换登记口令；放行后旧任务
/// 不得继续读取、发布新来源、认领或派发。共享槽必须为空，旁观来源零请求，账本留 queued。
#[tokio::test]
async fn windows_cold_worker_rejects_credential_rotation_after_frozen_verification() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let token = f.binding_token.clone();
    let sid = f.session_id.clone();
    let action_id = "act_cold_rotate_after_verify";
    // 替换来源使用不同端口/口令；旧任务误发现/误发布会被请求计数抓住。
    let replacement = SendService::start("b", &sid, &f.directory).await;
    let bystander = SendService::start("a", &sid, &f.directory).await;
    assert_eq!(replacement.requests(), 0);
    assert_eq!(bystander.requests(), 0);

    fixture_set_outbox_target_paused(&f, true);
    let (status, text) =
        post_action(&f, send_body(&sid, &token, action_id, "核验后轮换不应写出")).await;
    assert_eq!(status, StatusCode::OK, "{status}: {text}");
    assert_eq!(json(&text)["state"].as_str(), Some("queued"));
    let frozen = frozen_binding(&f, action_id).expect("冷缓存任务必须有冻结绑定");
    assert!(frozen.contains("\"credential\""), "冻结绑定必须含凭据指纹");
    assert!(
        !frozen.contains(FAKE_REGISTERED_PASSWORD),
        "冻结绑定不得保存明文口令"
    );
    assert_eq!(f.service.prompt_posts(), 0, "入队不得派发");
    assert_eq!(f.service.writes(), 0, "入队不得业务写");

    let f = f.restart_router_with_frozen_hold().await;
    f.sources.collect(&f.home).await;
    let hold = Arc::clone(
        f.frozen_verify_hold
            .as_ref()
            .expect("重建后的 Hub 必须装配冻结核验同步点"),
    );
    let hub = Arc::clone(&f.state.opencode_native);
    assert_eq!(
        hub.windows_binding_count_for_tests(&sid),
        0,
        "冷 worker 开始前不得预载任何 view 绑定"
    );
    let requests_before = f.service.requests();
    let writes_before = f.service.writes();
    let confirmations_before = f.plugin.confirmations();

    fixture_set_outbox_target_paused(&f, false);
    start_opencode_outbox(&f.state, f.listener_token);
    tokio::time::timeout(Duration::from_secs(5), hold.started.notified())
        .await
        .expect("冷 worker 必须到达冻结核验后的锁外同步点");
    assert_eq!(
        hub.windows_binding_count_for_tests(&sid),
        0,
        "核验通过但尚未放行时不得发布共享绑定"
    );
    assert_eq!(f.service.prompt_posts(), 0);
    assert_eq!(f.service.writes(), writes_before);

    // 同 PID、同窗口、同端口，仅登记口令变化。服务端同时接受新旧口令，确保拒绝来自
    // 发布前的来源终验，而不是 HTTP 401；固定口令值不能证明独立签发代际。
    const ROTATED: &str = "service-a-password-rotated-after-frozen-verification";
    f.service.accept_additional_password(ROTATED);
    let state_file = f.home.join(".local/state/opencode/service.json");
    let mut registration: Value =
        serde_json::from_str(&std::fs::read_to_string(&state_file).expect("读登记")).unwrap();
    registration["password"] = json!(ROTATED);
    std::fs::write(&state_file, registration.to_string()).expect("写轮换后登记");

    hold.release.notify_one();
    // queued 是初始状态，用它等不到任何东西。必须等本次拒绝写下的受控理由码。
    let reason = wait_queued_reason(&f.app, action_id, Duration::from_secs(10)).await;
    assert!(
        matches!(
            reason.as_str(),
            "OC_GENERATION_MISMATCH" | "OC_BINDING_STALE" | "OC_RUNTIME_UNVERIFIED"
        ),
        "轮换后必须以受控 stale/generation 理由拒绝，而不是平台门或泛化错误：{reason}"
    );
    assert!(
        hub.windows_read_revision_for_tests(&sid, &token).is_none(),
        "旧任务不得把原绑定发布进共享槽"
    );
    assert_eq!(
        hub.windows_binding_count_for_tests(&sid),
        0,
        "旧任务不得把替换来源发布进共享槽"
    );
    // 分阶段断言而非固定总数：核验放行后只允许「建来源 + 一次快照刷新」这段只读读取，
    // 且只在被拒绝前发生。用请求路径的形态与次数证明没有无锚重发现、也没有第二轮。
    let paths = f.service.paths();
    let staged = &paths[requests_before..];
    let openapi_hits = staged
        .iter()
        .filter(|path| path.ends_with("/openapi.json"))
        .count();
    assert_eq!(
        openapi_hits, 1,
        "放行后只允许一次契约读取（建立已核验来源），不得重复发现窗口/服务：{staged:?}"
    );
    assert!(
        staged.iter().all(|path| path.starts_with("GET ")),
        "失效后旧任务不得产生任何非 GET；paths={staged:?}"
    );
    assert_eq!(f.service.prompt_posts(), 0, "旧任务不得派发 prompt");
    assert_eq!(f.service.writes(), writes_before, "旧任务不得产生业务写");
    assert_eq!(bystander.requests(), 0, "旁观来源不得被读取");
    assert_eq!(bystander.writes(), 0, "旁观来源不得被写入");
    assert_eq!(replacement.requests(), 0, "替换来源不得被旧任务请求");
    assert_eq!(replacement.writes(), 0, "替换来源不得被旧任务写入");
    assert_eq!(replacement.prompt_posts(), 0, "替换来源不得收到 prompt");
    assert_eq!(
        f.plugin.confirmations(),
        confirmations_before,
        "来源失效后不得进入 bridge 确认或认领"
    );
    let row = action_ledger_row(&f, action_id);
    assert_eq!(row.6, "queued", "账本必须保持 queued：{row:?}");
    assert_eq!(row.7, None, "受阻项不得伪造 confirmed/native id");
    assert_ne!(row.6, "confirmed");
    assert_eq!(action_row_count_for(&f, action_id), 1, "不得重复入账");
    assert_eq!(
        frozen_binding(&f, action_id).as_deref(),
        Some(frozen.as_str()),
        "受阻不得改写冻结绑定"
    );
}

/// Task 3：有效冻结动作的 verify 若**没有新增证据**（原生消息页里查不到
/// `msg_<actionId>`、inbox 也没有），必须原样返回当前账本视图且零落账。
///
/// 这不是「动作不存在」：把良性 None 映射成 NOT_FOUND / 平台未验证 409 会让前端
/// 误判为动作消失。这里是派发成功但原生页未留记录的情形（真实存在：上游受理后
/// 立即清理、或消息页分页尚未覆盖）。
/// Task 3 负例：冷 verify 已读完正式证据，但落账前生产 `pause()` 切换监听代际。
/// 旧结果不得推进原账本/落 native id，也不得改冻结绑定或从新代际旁观服务补证。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn windows_cold_verify_pause_before_settlement_rejects_stale_evidence_without_write() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let token = f.binding_token.clone();
    let sid = f.session_id.clone();
    let action_id = "act_cold_verify_pause_before_settle";
    let native_id = format!("msg_{action_id}");

    f.service.lose_next_prompt_reply();
    let (status, text) =
        post_action(&f, send_body(&sid, &token, action_id, "换代际后禁止结算")).await;
    assert_eq!(status, StatusCode::OK, "前置发送必须成功：{status}: {text}");
    assert_eq!(
        json(&text)["state"].as_str(),
        Some("unconfirmed"),
        "前置发送必须 unconfirmed：{text}"
    );
    assert_eq!(f.service.prompt_posts(), 1);
    let frozen_before = frozen_binding(&f, action_id).expect("前置动作必须冻结绑定");
    assert_eq!(action_ledger_row(&f, action_id).6, "unconfirmed");
    assert_eq!(action_ledger_row(&f, action_id).7, None);

    // 旁观服务带同名正式记录；pause 后若旧 verify 错用它补证，下面的请求/写计数会抓住。
    let bystander = SendService::start("b", &sid, &f.directory).await;
    bystander.seed_user_message(&native_id, "旁观服务不得为旧代际补证");
    let f = f.restart_router().await;
    f.sources.collect(&f.home).await;
    assert_eq!(
        f.state
            .opencode_native
            .windows_binding_count_for_tests(&sid),
        0,
        "冷 verify 前不得有任何 view 预热"
    );
    let writes_before = f.service.writes();
    let requests_before = f.service.requests();
    // 观察原服务在本轮读取前仍只有既有 prompt；pause 后新增请求仍只能全是 GET。
    assert_eq!(f.service.prompt_posts(), 1, "冷 verify 前原 prompt 恰一次");

    // 冷 verify 与原动作共用 action permit；发送响应已返回但 timing 收尾可能仍持锁。
    // 先同步取得同一把锁，确保 verify 在测试装钩前不会偷偷抢先结算。
    let action_permit = f.state.opencode_native.action_permit_for_tests(action_id);
    let _action_permit = Arc::clone(&action_permit).lock_owned().await;
    assert_eq!(
        action_ledger_row(&f, action_id).6,
        "unconfirmed",
        "取得动作锁时账本必须仍未定案"
    );
    let hold = ActionSettleHold::new();
    let hold_for_hook = Arc::clone(&hold);
    let hub_for_hook = Arc::clone(&f.state.opencode_native);
    f.state
        .opencode_native
        .set_windows_action_before_settle_hook(Arc::new(move || {
            hold_for_hook.enter();
            // pause 是生产入口：推进 observation epoch、撤销桥并清理本代来源。
            hub_for_hook.pause();
            hold_for_hook.pass();
        }));

    let verify_uri = format!("/m/api/v1/opencode/actions/{action_id}/verify");
    let app = f.app.clone();
    let uri_for_task = verify_uri.clone();
    let verify_task = tokio::spawn(async move {
        call(
            &app,
            opencode_http::req("POST", &uri_for_task, Some(COOKIE), None),
        )
        .await
    });
    hold.wait_entered("冷 verify 换代").await;
    let _release_on_drop = ActionSettleRelease(Arc::clone(&hold));
    assert!(
        hold.entered.load(Ordering::SeqCst),
        "同步点必须真实暂停，而不是已提前跑完"
    );
    assert!(
        action_permit.try_lock_owned().is_err(),
        "verify 必须在动作锁内到达同步点"
    );
    assert_eq!(
        action_ledger_row(&f, action_id).6,
        "unconfirmed",
        "暂停期间账本不得提前推进"
    );
    assert_eq!(
        action_ledger_row(&f, action_id).7,
        None,
        "暂停期间不得落 native id"
    );
    assert_eq!(f.service.prompt_posts(), 1, "核对不得重发 prompt");
    assert_eq!(f.service.writes(), writes_before, "核对不得产生新业务写");
    assert_eq!(bystander.requests(), 0, "暂停期间旁观服务零请求");
    assert_eq!(bystander.writes(), 0, "暂停期间旁观服务零写");

    hold.release();
    let (status, text) = tokio::time::timeout(Duration::from_secs(20), verify_task)
        .await
        .expect("换代后的 verify 必须收尾")
        .expect("verify 任务不得 panic");
    hold.assert_not_timed_out("冷 verify 换代");
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "pause 后旧读取结果必须受控 stale 拒绝，不能返回 confirmed：{status}: {text}"
    );
    let body = json(&text);
    assert_eq!(
        body.get("reasonCode").and_then(Value::as_str),
        Some("OC_BINDING_STALE"),
        "必须是读取证据所属代际失效的受控拒绝：{body}"
    );
    assert!(
        !text.contains(&native_id),
        "失败回执不得泄露旧 native id：{text}"
    );

    let row_after = action_ledger_row(&f, action_id);
    assert_eq!(
        row_after.6, "unconfirmed",
        "旧结果不得推进原账本：{row_after:?}"
    );
    assert_eq!(row_after.7, None, "旧结果不得落 native id：{row_after:?}");
    assert_eq!(
        frozen_binding(&f, action_id).as_deref(),
        Some(frozen_before.as_str()),
        "pause 不得改写冻结绑定"
    );
    assert_eq!(action_row_count_for(&f, action_id), 1, "旧结果不得重复入账");
    assert_eq!(f.service.prompt_posts(), 1, "全程只允许首轮一次 prompt");
    assert_eq!(f.service.writes(), writes_before, "全程零新业务写");
    let prompt_path = format!("POST /api/session/{sid}/prompt");
    assert_eq!(
        f.service
            .paths()
            .iter()
            .filter(|path| *path == &prompt_path)
            .count(),
        1,
        "pause 前后原 prompt 仍须恰有一次，不得追加任何新 POST；paths={:?}",
        f.service.paths()
    );
    assert!(
        f.service.requests() > requests_before,
        "冷 verify 必须先真实读取原服务证据"
    );
    assert_eq!(bystander.requests(), 0, "旧结果不得从旁观服务补证");
    assert_eq!(bystander.writes(), 0, "旁观服务全程零写");
    assert_eq!(bystander.prompt_posts(), 0, "旁观服务不得收到 prompt");
}

/// 冷核验已经读完原消息并通过来源终验，但返回证据前监听代际变化。
#[cfg(feature = "opencode-coordinator-tests")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn winclose_task_3_cold_verify_generation_switch_before_evidence_rejects_without_write() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let action_id = "act_3_cold_pre_return_epoch";
    let sid = f.session_id.clone();
    f.service.lose_next_prompt_reply();
    let (status, text) = post_action(
        &f,
        send_body(&sid, &f.binding_token, action_id, "原消息只能核验一次"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert_eq!(json(&text)["state"], "unconfirmed");
    let frozen = frozen_binding(&f, action_id).expect("必须保存原冻结绑定");
    let bystander = SendService::start("b", &sid, &f.directory).await;
    bystander.seed_user_message(&format!("msg_{action_id}"), "旁观来源");

    let f = f.restart_router().await;
    f.sources.collect(&f.home).await;
    assert_eq!(
        f.state
            .opencode_native
            .windows_binding_count_for_tests(&sid),
        0
    );
    let counts = f.state.store.with(|conn| {
        conn.query_row(
            "SELECT (SELECT COUNT(*) FROM opencode_native_actions), \
             (SELECT COUNT(*) FROM opencode_action_arbitration), \
             (SELECT COUNT(*) FROM inject_queue), (SELECT COUNT(*) FROM write_audit)",
            [],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            },
        )
        .unwrap()
    });
    let writes = f.service.writes();
    let requests = f.service.requests();
    let hold = Arc::new(BridgeStartHold::new());
    f.state
        .opencode_native
        .arm_windows_frozen_pre_return_hold_for_tests(&hold);
    let app = f.app.clone();
    let uri = format!("/m/api/v1/opencode/actions/{action_id}/verify");
    let task = tokio::spawn(async move {
        call(&app, opencode_http::req("POST", &uri, Some(COOKIE), None)).await
    });
    tokio::time::timeout(Duration::from_secs(20), hold.started.notified())
        .await
        .expect("冷核验必须抵达返回证据前同步点");
    assert!(f.service.requests() > requests, "必须已读取原服务证据");
    assert_eq!(action_ledger_row(&f, action_id).6, "unconfirmed");
    assert_eq!(action_ledger_row(&f, action_id).7, None);
    f.state.opencode_native.pause();
    hold.release.notify_one();
    let (status, text) = tokio::time::timeout(Duration::from_secs(20), task)
        .await
        .expect("核验必须结束")
        .expect("核验任务不得 panic");
    assert_eq!(status, StatusCode::CONFLICT, "{text}");
    assert_eq!(json(&text)["reasonCode"], "OC_BINDING_STALE");
    assert_eq!(action_ledger_row(&f, action_id).6, "unconfirmed");
    assert_eq!(action_ledger_row(&f, action_id).7, None);
    assert_eq!(
        frozen_binding(&f, action_id).as_deref(),
        Some(frozen.as_str())
    );
    assert_eq!(action_row_count_for(&f, action_id), 1);
    let after = f.state.store.with(|conn| {
        conn.query_row(
            "SELECT (SELECT COUNT(*) FROM opencode_native_actions), \
             (SELECT COUNT(*) FROM opencode_action_arbitration), \
             (SELECT COUNT(*) FROM inject_queue), (SELECT COUNT(*) FROM write_audit)",
            [],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            },
        )
        .unwrap()
    });
    assert_eq!(after, counts, "核验不得新增动作、仲裁、队列或审计行");
    assert_eq!(f.service.prompt_posts(), 1);
    assert_eq!(f.service.writes(), writes);
    assert_eq!(bystander.requests(), 0);
    assert_eq!(bystander.writes(), 0);
}

/// **Task 3 终验边界**：证明「终验 + 落账」处在同一个提交边界里，换代不能夹在中间。
///
/// 做法：在**终验通过、账本尚未写入**的那一刻尝试从另一条线程推进监听代际
/// （`pause()`）。因为终验与写入共享同一把投影锁，换代只能：
/// - 在终验之前完成 → 本次证据不落账；或
/// - 在落账提交之后才生效 → 账本已按原代际定案。
/// 绝不允许「终验用旧代际通过、写账时已成新代际」。用例断言后桩成立（账本要么
/// 未推进、要么已按原代际定案），且全程零新业务写。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn windows_settlement_boundary_blocks_generation_switch_between_verify_and_write() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let token = f.binding_token.clone();
    let sid = f.session_id.clone();
    let action_id = "act_settle_boundary_switch";
    let native_id = format!("msg_{action_id}");

    f.service.lose_next_prompt_reply();
    let (status, text) = post_action(&f, send_body(&sid, &token, action_id, "终验落账边界")).await;
    assert_eq!(status, StatusCode::OK, "前置发送必须成功：{status}: {text}");
    assert_eq!(
        json(&text)["state"].as_str(),
        Some("unconfirmed"),
        "前置发送必须 unconfirmed：{text}"
    );
    let frozen_before = frozen_binding(&f, action_id).expect("前置动作必须冻结绑定");
    // 等待原 Hub 的发送收尾释放动作许可，再重建 Hub 进行冷核验。
    let action_permit = f.state.opencode_native.action_permit_for_tests(action_id);
    let action_permit_guard = action_permit.lock_owned().await;
    assert_eq!(action_ledger_row(&f, action_id).6, "unconfirmed");
    drop(action_permit_guard);
    let f = f.restart_router().await;
    f.sources.collect(&f.home).await;
    assert_eq!(action_ledger_row(&f, action_id).6, "unconfirmed");
    assert_eq!(
        f.state
            .opencode_native
            .windows_binding_count_for_tests(&sid),
        0
    );

    // 钩子跑在「结论已定、落账未写」处：这里同步推进代际，验证它无法插入提交。
    let switched = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let switched_for_hook = Arc::clone(&switched);
    let hub_for_hook = Arc::clone(&f.state.opencode_native);
    f.state
        .opencode_native
        .set_windows_action_before_settle_hook(Arc::new(move || {
            switched_for_hook.store(true, Ordering::SeqCst);
            // 生产入口：推进 observation epoch 并清理本代来源。
            hub_for_hook.pause();
        }));

    let verify_uri = format!("/m/api/v1/opencode/actions/{action_id}/verify");
    let (status, text) = call(
        &f.app,
        opencode_http::req("POST", &verify_uri, Some(COOKIE), None),
    )
    .await;
    assert!(
        switched.load(Ordering::SeqCst),
        "同步点必须真实命中（否则本用例没有证明边界）：{status}: {text}"
    );

    let row = action_ledger_row(&f, action_id);
    // 换代发生在终验之后、写入之前：提交边界必须让本次证据整体失败（不落账），
    // 而不是「终验通过 + 换个新代际写进去」。
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "换代夹在终验与写入之间时，本次核对必须受控拒绝：{status}: {text}"
    );
    let body = json(&text);
    assert_eq!(
        body.get("reasonCode").and_then(Value::as_str),
        Some("OC_BINDING_STALE"),
        "必须是读取证据代际失效的受控拒绝：{body}"
    );
    assert!(
        !text.contains(&native_id),
        "失败回执不得泄露旧 native id：{text}"
    );
    assert_eq!(row.6, "unconfirmed", "旧代际证据不得推进账本：{row:?}");
    assert_eq!(row.7, None, "旧代际证据不得落 native id：{row:?}");
    assert_eq!(
        frozen_binding(&f, action_id).as_deref(),
        Some(frozen_before.as_str()),
        "换代不得改写冻结绑定"
    );
    assert_eq!(action_row_count_for(&f, action_id), 1, "不得重复入账");
    assert_eq!(f.service.prompt_posts(), 1, "核对不得重发 prompt");
    assert_eq!(f.service.writes(), 1, "全程零新业务写");

    // 代际已推进后再核对：允许受控 409（本代来源已清）或 200 当前视图，
    // 但**绝不允许**借新代际把旧证据补成 confirmed，也绝不允许新增业务写。
    let (status, text) = call(
        &f.app,
        opencode_http::req("POST", &verify_uri, Some(COOKIE), None),
    )
    .await;
    assert!(
        status == StatusCode::OK || status == StatusCode::CONFLICT,
        "换代后核对只能受控返回，不能是意外状态：{status}: {text}"
    );
    let view = json(&text);
    assert_ne!(
        view["state"].as_str(),
        Some("confirmed"),
        "不得借新代际把旧证据补成定案：{view}"
    );
    assert_eq!(
        action_ledger_row(&f, action_id).6,
        "unconfirmed",
        "后续核对同样不得改写账本"
    );
    assert_eq!(f.service.writes(), 1, "后续核对仍须零新业务写");
}

/// Task 3 同代对照：同样冷重启、无 view 预热，并在落账前同步点命中但**不 pause**。
/// 这条正例锁住正常冷 verify 能 confirmed，防止负例通过“所有冷 verify 都拒绝”过关。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn windows_cold_verify_same_epoch_before_settlement_confirms_original_prompt_once() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let token = f.binding_token.clone();
    let sid = f.session_id.clone();
    let action_id = "act_cold_verify_same_epoch";
    let native_id = format!("msg_{action_id}");

    f.service.lose_next_prompt_reply();
    let (status, text) = post_action(&f, send_body(&sid, &token, action_id, "同代正常结算")).await;
    assert_eq!(status, StatusCode::OK, "前置发送必须成功：{status}: {text}");
    assert_eq!(json(&text)["state"].as_str(), Some("unconfirmed"));
    let frozen_before = frozen_binding(&f, action_id).expect("前置动作必须冻结绑定");
    assert_eq!(
        action_ledger_row(&f, action_id).6,
        "unconfirmed",
        "首轮发送完成后账本必须仍未定案"
    );
    let f = f.restart_router().await;
    f.sources.collect(&f.home).await;
    assert_eq!(
        f.state
            .opencode_native
            .windows_binding_count_for_tests(&sid),
        0,
        "同代对照同样不得预热 view"
    );

    // 发送响应后主动等待动作锁释放，确保首轮 timing 收尾已结束，再重建进入冷缓存。
    // 这把许可属于**旧** Hub：重建会换掉整张许可表，所以只能在重建前用它做同步。
    let action_permit = f.state.opencode_native.action_permit_for_tests(action_id);
    let action_permit_guard = action_permit.lock_owned().await;
    assert_eq!(
        action_ledger_row(&f, action_id).6,
        "unconfirmed",
        "取得动作锁时账本必须仍未定案"
    );
    drop(action_permit_guard);
    let f = f.restart_router().await;
    f.sources.collect(&f.home).await;
    assert_eq!(
        f.state
            .opencode_native
            .windows_binding_count_for_tests(&sid),
        0,
        "重建后的同代对照同样不得预热 view"
    );
    // 同步钩必须装在**最终** Router 实际使用的 Hub 上：重建之后才装，否则钩子随旧 Hub
    // 一起被丢弃，verify 会自然跑完、同步点永不命中。
    let hold = ActionSettleHold::new();
    let hold_for_hook = Arc::clone(&hold);
    f.state
        .opencode_native
        .set_windows_action_before_settle_hook(Arc::new(move || {
            hold_for_hook.pass();
        }));
    let verify_uri = format!("/m/api/v1/opencode/actions/{action_id}/verify");
    let app = f.app.clone();
    let uri_for_task = verify_uri.clone();
    let verify_task = tokio::spawn(async move {
        call(
            &app,
            opencode_http::req("POST", &uri_for_task, Some(COOKIE), None),
        )
        .await
    });
    hold.wait_entered("冷 verify 同代").await;
    let _release_on_drop = ActionSettleRelease(Arc::clone(&hold));
    assert_eq!(
        action_ledger_row(&f, action_id).6,
        "unconfirmed",
        "同步点必须在落账前暂停"
    );
    hold.release();

    let (status, text) = tokio::time::timeout(Duration::from_secs(20), verify_task)
        .await
        .expect("同代 verify 必须收尾")
        .expect("verify 任务不得 panic");
    hold.assert_not_timed_out("冷 verify 同代");
    assert_eq!(
        status,
        StatusCode::OK,
        "同代正常核对必须成功：{status}: {text}"
    );
    let verified = json(&text);
    assert_eq!(verified["state"].as_str(), Some("confirmed"), "{verified}");
    assert_eq!(
        verified["nativeId"].as_str(),
        Some(native_id.as_str()),
        "{verified}"
    );
    assert_eq!(f.service.prompt_posts(), 1, "同代核对不得重发 prompt");
    assert_eq!(f.service.writes(), 1, "同代核对零新业务写");
    assert_eq!(
        f.service
            .paths()
            .iter()
            .filter(|path| *path == &format!("POST /api/session/{sid}/prompt"))
            .count(),
        1,
        "整次冷重启前后原 prompt 必须恰有一次：paths={:?}",
        f.service.paths()
    );
    let row = action_ledger_row(&f, action_id);
    assert_eq!(row.6, "confirmed", "同代证据必须正常落账：{row:?}");
    assert_eq!(
        row.7.as_deref(),
        Some(native_id.as_str()),
        "同代证据必须落正式 native id"
    );
    assert_eq!(action_row_count_for(&f, action_id), 1);
    assert_eq!(
        frozen_binding(&f, action_id).as_deref(),
        Some(frozen_before.as_str()),
        "正常结算也不得改写冻结绑定"
    );
}

#[tokio::test]
async fn windows_verify_without_new_evidence_returns_current_view_without_settling() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let token = f.binding_token.clone();
    let sid = f.session_id.clone();
    let action_id = "act_no_new_evidence";
    let native_id = format!("msg_{action_id}");

    // 派发成功，但原生页不写入这条消息 ⇒ prompt 回 2xx，账本落 unconfirmed。
    f.service.drop_next_prompt_record();
    let (status, text) = post_action(&f, send_body(&sid, &token, action_id, "无新增证据")).await;
    assert_eq!(status, StatusCode::OK, "{status}: {text}");
    assert_eq!(
        json(&text)["state"].as_str(),
        Some("unconfirmed"),
        "无回执内容时必须落 unconfirmed：{text}"
    );
    assert_eq!(f.service.prompt_posts(), 1, "前置：恰一次派发");
    assert_eq!(f.service.writes(), 1, "前置：恰一次业务写");

    let frozen_before = frozen_binding(&f, action_id).expect("必须已有冻结绑定");
    let row_before = action_ledger_row(&f, action_id);
    assert_eq!(row_before.6, "unconfirmed", "前置：账本行为 unconfirmed");
    assert_eq!(row_before.7, None, "前置：不得已有 native id");

    // 核对：原生页仍查不到 msg_<id> ⇒ 良性无证据。
    let verify_uri = format!("/m/api/v1/opencode/actions/{action_id}/verify");
    let (status, text) = call(
        &f.app,
        opencode_http::req("POST", &verify_uri, Some(COOKIE), None),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "无新增证据必须 200 返回当前视图，不能 404 或 409：{status}: {text}"
    );
    let view = json(&text);
    assert_eq!(
        view["actionId"].as_str(),
        Some(action_id),
        "必须返回原动作视图：{view}"
    );
    assert_eq!(
        view["state"].as_str(),
        Some("unconfirmed"),
        "无证据不得改写状态：{view}"
    );
    assert!(
        view["nativeId"].is_null(),
        "无证据不得伪造 native id：{view}"
    );
    assert_ne!(
        view.get("reasonCode").and_then(Value::as_str),
        Some("OC_ACTION_NOT_FOUND"),
        "不得把良性 None 伪装成动作不存在：{view}"
    );
    assert_ne!(
        view.get("reasonCode").and_then(Value::as_str),
        Some("OC_PLATFORM_UNVERIFIED"),
        "不得把良性 None 伪装成平台未验证：{view}"
    );

    // 零落账：账本行、冻结绑定、业务写全部不变。
    let row_after = action_ledger_row(&f, action_id);
    assert_eq!(
        row_after.6, "unconfirmed",
        "无证据不得改写账本：{row_after:?}"
    );
    assert_eq!(row_after.7, None, "无证据不得落 native id：{row_after:?}");
    assert_eq!(
        frozen_binding(&f, action_id).as_deref(),
        Some(frozen_before.as_str()),
        "无证据不得改写冻结绑定"
    );
    assert_eq!(f.service.prompt_posts(), 1, "核对不得重发 prompt");
    assert_eq!(f.service.writes(), 1, "核对不得产生新业务写");
    assert!(
        !f.service.paths().iter().any(|p| p.contains(&native_id)),
        "核对不得把 native id 写进任何请求"
    );
}

/// 同服务的另一扇真实窗口：PID/boot/session 均不同，但共享同一个 listener 与目录。
/// 不新增编辑权限；借用夹具既有 home 创建独立 self-registration 与真实 TCP 连接。
async fn start_additional_window(
    f: &FirstSendFixture,
    session_id: &str,
    boot: &str,
) -> WindowProcess {
    let mut window = WindowProcess::spawn(
        fixture_executable(),
        &f.home,
        boot,
        session_id,
        &f.directory,
        ServiceTarget::Ordinary {
            endpoint: f.service.endpoint().to_string(),
        },
    )
    .await;
    window.wait_registration(&f.home).await;
    register_fixture_window(&mut window, &f.sources, None);
    window
}

/// 按服务 runtime 找到真实共享来源槽；多槽/零槽都让前置断言明确失败。
fn only_source_slot(
    f: &FirstSendFixture,
    runtime: &multi_agents_manager_lib::services::opencode_native::types::RuntimeKey,
) -> (
    u64,
    usize,
    usize,
    usize,
    Arc<multi_agents_manager_lib::services::opencode_native::NativeClient>,
) {
    let slots = f.state.opencode_native.windows_source_slots_for_tests();
    let mut matching = slots
        .into_iter()
        .filter(|(candidate, _, _, _, _, _)| candidate == runtime);
    let (_, revision, entries, windows, strong_count, client) = matching
        .next()
        .expect("前置：view 后目标服务必须已建立真实共享来源槽");
    assert!(matching.next().is_none(), "同一 runtime 不得出现多个来源槽");
    (revision, entries, windows, strong_count, client)
}

/// Task 2/4：**同服务已有来源槽，但当前队列目标尚未发布**时，冷 worker 必须复用
/// 槽内实际采用的 source/client（而不是拿本次新建的 Arc 去发布）。
///
/// 构造不使用清 entries：重建后由同服务的另一会话/窗口正常 view 建立来源槽；
/// 目标动作所在会话从未 view，worker 走冷路径。只读探针对比真实 client Arc 与槽 revision。
#[tokio::test]
async fn windows_cold_worker_reuses_existing_source_slot_for_unpublished_target() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let token = f.binding_token.clone();
    let sid = f.session_id.clone();
    let action_id = "act_slot_reuse";
    let occupant_sid = "ses-slot-reuse-occupant";
    const OCCUPANT_BOOT: &str = "dddddddd-dddd-4ddd-8ddd-dddddddddddd";
    let bystander = SendService::start("b", &sid, &f.directory).await;

    // 1) **先在旧 Hub 入队**：此时目标还有首轮 view 的绑定条目，冻结目标按生产路径落库。
    fixture_set_outbox_target_paused(&f, true);
    let (status, text) = post_action(&f, send_body(&sid, &token, action_id, "真实槽复用")).await;
    assert_eq!(status, StatusCode::OK, "目标入队必须成功：{status}: {text}");
    assert_eq!(json(&text)["state"].as_str(), Some("queued"));
    assert_eq!(f.service.prompt_posts(), 0, "入队不得派发");
    assert_eq!(f.service.writes(), 0, "入队不得业务写");
    let frozen_before = frozen_binding(&f, action_id).expect("入队必须冻结目标");

    // 2) 重建 Hub：旧投影/来源槽全部丢弃，只剩账本、窗口与服务。
    let occupant = start_additional_window(&f, occupant_sid, OCCUPANT_BOOT).await;
    let occupant_session = session_with_pid(
        occupant_sid,
        AgentType::OpenCode,
        StdPath::new(&f.directory),
        occupant.pid(),
    );
    f.sessions
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(occupant_session);
    let f = f.restart_router().await;
    f.sources.collect(&f.home).await;
    assert_eq!(
        f.state
            .opencode_native
            .windows_binding_count_for_tests(&sid),
        0,
        "重建后目标必须没有任何自己的已发布条目"
    );

    // 3) 只让**同一服务的另一会话**走完整生产 view 建立来源槽；目标始终不预热。
    let occupant_view = wait_view(&f.app, &f.home, &f.sources, occupant_sid).await;
    assert_eq!(
        occupant_view["sessionId"].as_str(),
        Some(occupant_sid),
        "{occupant_view}"
    );
    assert_ne!(
        occupant_view["bindingToken"].as_str(),
        Some(token.as_str()),
        "占槽视图必须属于另一会话，不能伪装成目标已发布"
    );
    assert_eq!(
        f.state
            .opencode_native
            .windows_binding_count_for_tests(&sid),
        0,
        "占槽后目标仍必须没有任何自己的已发布条目"
    );
    assert_eq!(
        frozen_binding(&f, action_id).as_deref(),
        Some(frozen_before.as_str()),
        "重建不得改写入队时冻结的目标"
    );

    let row = action_ledger_row(&f, action_id);
    assert_eq!(row.6, "queued", "重建后目标动作必须仍是 queued：{row:?}");
    let runtime = multi_agents_manager_lib::services::opencode_native::types::RuntimeKey {
        service_id: row.1.clone(),
        pid: u32::try_from(row.2).expect("runtime pid"),
        started_at_ms: row.3,
    };
    let (revision_before, entries_before, windows_before, _, client_before) =
        only_source_slot(&f, &runtime);
    assert!(
        entries_before >= 1 && windows_before >= 1,
        "另一会话必须真实发布并占槽"
    );
    let strong_count_before = std::sync::Arc::strong_count(&client_before);

    fixture_set_outbox_target_paused(&f, false);
    assert!(
        f.state
            .opencode_native
            .windows_native_entry_available_for_tests(),
        "前置：Hub 必须仍持有测试写证据"
    );
    start_opencode_outbox(&f.state, f.listener_token);
    let confirmed =
        wait_action_state(&f.app, action_id, "confirmed", Duration::from_secs(20)).await;
    assert_eq!(
        confirmed["nativeId"].as_str(),
        Some(format!("msg_{action_id}").as_str()),
        "真实槽复用失败会导致永不落账：{confirmed}"
    );

    let (revision_after, entries_after, windows_after, _, client_after) =
        only_source_slot(&f, &runtime);
    assert_eq!(
        revision_after, revision_before,
        "复用同源不得产生第二次来源发布"
    );
    assert!(
        Arc::ptr_eq(&client_before, &client_after),
        "worker 必须保留占槽 view 实际采用的 client/source"
    );
    assert!(
        std::sync::Arc::strong_count(&client_after) > strong_count_before,
        "worker 必须真正复用该 client"
    );
    assert_eq!(
        entries_after,
        entries_before + 1,
        "只允许新增目标自己的首个条目"
    );
    assert_eq!(
        windows_after,
        windows_before + 1,
        "只允许新增目标自己的首个来源证据"
    );
    assert_eq!(
        f.state
            .opencode_native
            .windows_binding_count_for_tests(&sid),
        1,
        "worker 后目标必须恰有一个自己的发布条目"
    );
    assert_eq!(
        f.service.prompt_posts(),
        1,
        "原目标恰收一次：paths={:?}",
        f.service.paths()
    );
    assert_eq!(f.service.writes(), 1, "原服务只允许目标的一次业务写");
    assert_eq!(
        bystander.requests(),
        0,
        "旁观服务不得被读取：{:?}",
        bystander.paths()
    );
    assert_eq!(bystander.writes(), 0, "旁观服务零写");
    assert_eq!(bystander.prompt_posts(), 0, "旁观服务零 prompt");
}

// ============================================================
// Task 1：OC_DIRECTORY_MISMATCH 三阶段与降级读正文
// ============================================================

/// R1 场景 A（普通启动）：**待处理列表回退读缺回显**时，正文与工具结果仍必须更新。
///
/// 这是截图一的核心失败形态：旧实现用 `?` 把一次 pending 读失败升级成整包 409
/// `OC_DIRECTORY_MISMATCH`，用户只看到用户消息、模型回复与工具结果全部消失。
/// 现在要求：视图 200、正文含模型回复、`pendingUnavailable` 带具体原因。
#[tokio::test]
async fn windows_pending_scope_missing_echo_still_publishes_verified_body() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let sid = f.session_id.clone();

    // 正文侧准备：一条模型回复（带工具调用与结果），确保投影有可核验内容。
    f.service
        .seed_assistant_message("msg-r1-assistant", "模型回复：已按你的要求处理");
    *f.service.state.pending_fault.lock().unwrap() = Some(PendingFault::MissingEcho);

    let view = wait_view(&f.app, &f.home, &f.sources, &sid).await;
    assert_eq!(
        view["sessionId"].as_str(),
        Some(sid.as_str()),
        "视图必须属于原会话：{view}"
    );
    assert_eq!(
        view["route"].as_str().or(Some("")),
        view["route"].as_str(),
        "route 字段形状必须稳定"
    );
    let serialized = serde_json::to_string(&view).expect("序列化视图");
    assert!(
        serialized.contains("模型回复：已按你的要求处理"),
        "待处理列表失败时正文仍必须更新（R1 核心）：{view}"
    );
    assert_eq!(
        view["pendingUnavailable"].as_str(),
        Some("OC_DIRECTORY_MISMATCH"),
        "待处理区域必须以具体原因标记不可用：{view}"
    );
    assert_eq!(
        view["pending"]
            .as_array()
            .map(|items| items.len())
            .unwrap_or(0),
        0,
        "缺回显的列表不得伪造任何待处理项：{view}"
    );
    // 待处理不可用 ≠ 已处理/已取消：前端拿到的只有「不可用」这一个新事实。
    assert!(
        !serialized.contains("已处理") && !serialized.contains("cancelled"),
        "不得把列表失败写成已处理或已取消：{view}"
    );
    assert_eq!(f.service.writes(), 0, "只读视图不得产生业务写");
}

/// 阶段 (c)：回执行**属于另一个会话目录**时，同样只降级待处理区域，不整包拒绝。
#[tokio::test]
async fn windows_pending_scope_foreign_row_degrades_without_rejecting_body() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let sid = f.session_id.clone();
    f.service
        .seed_assistant_message("msg-r1-foreign", "异会话行下的正文");
    *f.service.state.pending_fault.lock().unwrap() = Some(PendingFault::OtherSession);

    let view = wait_view(&f.app, &f.home, &f.sources, &sid).await;
    let serialized = serde_json::to_string(&view).expect("序列化视图");
    assert!(
        serialized.contains("异会话行下的正文"),
        "异会话 pending 行不得拖垮正文：{view}"
    );
    assert_eq!(
        view["pendingUnavailable"].as_str(),
        Some("OC_DIRECTORY_MISMATCH"),
        "异会话行必须如实标记待处理不可用：{view}"
    );
    assert_eq!(
        view["pending"].as_array().map(|i| i.len()).unwrap_or(0),
        0,
        "异会话行不得归入本卡：{view}"
    );
    assert_eq!(f.service.writes(), 0, "只读视图不得产生业务写");
}

/// 阶段 (a)：**会话绑定目录不匹配**必须整包拒绝，不给任何正文。
///
/// 这是与 (b)/(c) 的关键分界：绑定不可信时没有任何可发布的基础。
#[tokio::test]
async fn windows_session_binding_directory_mismatch_rejects_whole_view() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let sid = f.session_id.clone();
    f.service
        .seed_assistant_message("msg-r1-binding", "不应出现的正文");
    *f.service.state.session_directory_override.lock().unwrap() =
        Some(format!("{}\\wrong-binding", f.directory));

    let uri = format!("/m/api/v1/opencode/view?session_id={sid}");
    let (status, text) = call(&f.app, opencode_http::req("GET", &uri, Some(COOKIE), None)).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "会话绑定目录不符必须整包拒绝：{status}: {text}"
    );
    let body = json(&text);
    // 绑定目录被换成不存在/不匹配的值时，拒绝会发生在**目录解析**这一层（比
    // 阶段 (a) 更早）：两个码都属于「绑定不可信 ⇒ 整包拒绝」，这里锁的是后者，
    // 不把具体码钉死成某一层，避免把「拒绝得太早」误判成失败。
    let reason = body.get("reasonCode").and_then(Value::as_str);
    assert!(
        matches!(
            reason,
            Some("OC_DIRECTORY_MISMATCH") | Some("OC_DIRECTORY_UNRESOLVED")
        ),
        "必须是目录不可信的受控拒绝：{body}"
    );
    assert!(
        !text.contains("不应出现的正文"),
        "绑定失败不得泄露任何正文：{text}"
    );
    // 也不能降级成「正文 + 待处理不可用」——那是 (b)/(c) 的语义，不是绑定失败。
    assert!(
        body.get("pendingUnavailable").is_none(),
        "绑定失败不得降级为部分可读：{body}"
    );
    assert_eq!(f.service.writes(), 0, "拒绝路径不得产生业务写");
}

/// R1 场景 B1（手动 `--server`）：同一降级语义必须同样成立。
#[tokio::test]
async fn windows_pending_scope_failure_degrades_for_explicit_server_too() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::ExplicitB1).await;
    let sid = f.session_id.clone();
    f.service
        .seed_assistant_message("msg-r1-explicit", "显式 --server 下的模型回复");
    *f.service.state.pending_fault.lock().unwrap() = Some(PendingFault::WrongEcho);

    let view = wait_view(&f.app, &f.home, &f.sources, &sid).await;
    let serialized = serde_json::to_string(&view).expect("序列化视图");
    assert!(
        serialized.contains("显式 --server 下的模型回复"),
        "B1 手动形态同样必须在 pending 失败时更新正文：{view}"
    );
    assert_eq!(
        view["pendingUnavailable"].as_str(),
        Some("OC_DIRECTORY_MISMATCH"),
        "B1 也必须如实标记待处理不可用：{view}"
    );
    assert_eq!(f.service.writes(), 0, "只读视图不得产生业务写");
}

/// Task 2/4 并发占槽（读完之后才被抢）：冷 worker 已用**自己选中的来源**读完一整帧，
/// 在提交前暂停；此刻同服务的另一会话走完整生产 view 占下同一个来源槽。
///
/// 生产要求：读到的是 A、最终采用的确是 B 时，**禁止**改写读取产物的来源身份去凑
/// `Arc::ptr_eq`；必须用 B 重新读取后再提交，或丢弃旧结果。本用例断言：
/// 1. 旧读取（A）的结果没有被发布；
/// 2. 最终发布走的是胜出者 B（用 B 的请求计数与槽内 revision 证明，而不只是比指针）；
/// 3. 原目标恰收一次 prompt，旁观服务零写。
#[tokio::test]
async fn windows_cold_worker_read_then_lost_slot_re_reads_with_winner_without_retagging() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let token = f.binding_token.clone();
    let sid = f.session_id.clone();
    let action_id = "act_slot_lost_after_read";
    let occupant_sid = "ses-slot-lost-after-read-occupant";
    const OCCUPANT_BOOT: &str = "ffffffff-ffff-4fff-8fff-ffffffffffff";
    let bystander = SendService::start("b", &sid, &f.directory).await;

    // 目标先入队（冻结目标落库），再重建 Hub 丢弃旧来源槽。
    fixture_set_outbox_target_paused(&f, true);
    let (status, text) =
        post_action(&f, send_body(&sid, &token, action_id, "读到之后被抢槽")).await;
    assert_eq!(status, StatusCode::OK, "目标入队必须成功：{status}: {text}");
    assert_eq!(json(&text)["state"].as_str(), Some("queued"));
    assert_eq!(f.service.writes(), 0, "入队不得业务写");

    let occupant = start_additional_window(&f, occupant_sid, OCCUPANT_BOOT).await;
    f.sessions
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(session_with_pid(
            occupant_sid,
            AgentType::OpenCode,
            StdPath::new(&f.directory),
            occupant.pid(),
        ));
    let f = f.restart_router_with_post_read_hold().await;
    f.sources.collect(&f.home).await;

    let frozen_hold = Arc::clone(
        f.frozen_verify_hold
            .as_ref()
            .expect("冷 worker 必须带冻结核验同步点"),
    );
    let post_read_hold = Arc::clone(
        f.frozen_post_read_hold
            .as_ref()
            .expect("冷 worker 必须带读完后同步点"),
    );
    let row = action_ledger_row(&f, action_id);
    let runtime = multi_agents_manager_lib::services::opencode_native::types::RuntimeKey {
        service_id: row.1.clone(),
        pid: u32::try_from(row.2).expect("runtime pid"),
        started_at_ms: row.3,
    };
    assert_eq!(
        f.state
            .opencode_native
            .windows_binding_count_for_tests(&sid),
        0,
        "worker 开始前目标不得已发布"
    );
    let reads_before = f.service.requests();
    let writes_before = f.service.writes();
    let prompt_posts_before = f.service.prompt_posts();

    fixture_set_outbox_target_paused(&f, false);
    start_opencode_outbox(&f.state, f.listener_token);

    // 阶段 1：冻结核验后的同步点（选槽之前）。
    let mut entered = std::pin::pin!(frozen_hold.started.notified());
    entered.as_mut().enable();
    tokio::time::timeout(Duration::from_secs(10), entered)
        .await
        .expect("冷 worker 必须到达冻结核验后的同步点");
    // 冻结核验本身就包含对原窗口/服务的只读核对，因此这里不断言「零请求」，
    // 只锁「零业务写、零 prompt、目标仍未发布」。
    assert_eq!(
        f.service.writes(),
        writes_before,
        "冻结核验同步点期间不得派发"
    );
    assert_eq!(
        f.service.prompt_posts(),
        prompt_posts_before,
        "冻结核验同步点期间不得发 prompt"
    );
    assert_eq!(
        f.state
            .opencode_native
            .windows_binding_count_for_tests(&sid),
        0,
        "冻结核验同步点期间目标不得被发布"
    );
    frozen_hold.release.notify_one();

    // 阶段 2：worker 已用自己选中的来源读完一整帧，尚未提交。
    let mut after_read = std::pin::pin!(post_read_hold.started.notified());
    after_read.as_mut().enable();
    tokio::time::timeout(Duration::from_secs(10), after_read)
        .await
        .expect("冷 worker 必须在读完之后、提交之前暂停");
    let reads_at_pause = f.service.requests();
    assert!(
        reads_at_pause > reads_before,
        "同步点必须在真实读取之后：{reads_before} -> {reads_at_pause}"
    );
    assert_eq!(
        f.service.prompt_posts(),
        prompt_posts_before,
        "读完阶段仍不得发 prompt"
    );
    assert_eq!(f.service.writes(), writes_before, "读完阶段仍不得派发");
    assert_eq!(
        f.state
            .opencode_native
            .windows_binding_count_for_tests(&sid),
        0,
        "读完阶段目标仍不得被发布"
    );

    // **判别器**：worker 已用旧来源读完这一帧之后，原服务新增一条消息。
    //   - 若实现把旧帧的来源身份改写后直接发布（错误路径），落账内容里不会有它；
    //   - 只有用胜出 client **重新读取**，最终视图才会包含它。
    // 这比只比指针更强：它证明发布的内容确实来自胜出连接。
    const AFTER_READ_MESSAGE: &str = "msg-after-worker-read-occupant-wins";
    f.service
        .seed_user_message(AFTER_READ_MESSAGE, "读完之后新增的正文");

    // 同服务的另一会话走完整生产 view，抢下这个来源槽。
    let occupant_view = wait_view(&f.app, &f.home, &f.sources, occupant_sid).await;
    assert_eq!(
        occupant_view["sessionId"].as_str(),
        Some(occupant_sid),
        "占槽视图必须属于另一会话：{occupant_view}"
    );
    let (revision_occupied, entries_occupied, windows_occupied, _, client_winner) =
        only_source_slot(&f, &runtime);
    assert!(
        entries_occupied >= 1 && windows_occupied >= 1,
        "另一会话必须真实发布并占槽"
    );

    // 阶段 3：放行。旧读取结果不得发布；worker 必须用胜出 client 重读。
    post_read_hold.release.notify_one();
    let confirmed =
        wait_action_state(&f.app, action_id, "confirmed", Duration::from_secs(25)).await;
    assert_eq!(
        confirmed["nativeId"].as_str(),
        Some(format!("msg_{action_id}").as_str()),
        "丢掉胜出者身份会导致永不落账：{confirmed}"
    );

    let (revision_after, entries_after, windows_after, _, client_after) =
        only_source_slot(&f, &runtime);
    assert_eq!(
        revision_after, revision_occupied,
        "读到之后再被占槽也不得产生第二次来源发布"
    );
    assert!(
        Arc::ptr_eq(&client_winner, &client_after),
        "最终来源必须是胜出者（不是本次新建的旧 client）"
    );
    // 「用胜出者重读」的证据：放行后原服务确实被再读了一次（而不是把旧帧改个标签）。
    let reads_after = f.service.requests();
    assert!(
        reads_after > reads_at_pause,
        "必须用胜出 client 重新读取：{reads_at_pause} -> {reads_after}"
    );
    assert_eq!(entries_after, entries_occupied + 1, "只允许新增目标条目");
    assert_eq!(
        windows_after,
        windows_occupied + 1,
        "只允许新增目标来源证据"
    );
    assert_eq!(
        f.state
            .opencode_native
            .windows_binding_count_for_tests(&sid),
        1,
        "worker 后目标必须恰有一个自己的发布条目"
    );
    // 最终目标视图必须包含「读完之后新增」的那条消息：证明发布内容来自胜出连接的
    // 重读，而不是把读完的旧帧改写来源身份后直接提交。
    let target_view = wait_view(&f.app, &f.home, &f.sources, &sid).await;
    let target_messages = serde_json::to_string(&target_view).expect("序列化目标视图");
    assert!(
        target_messages.contains(AFTER_READ_MESSAGE),
        "目标视图必须来自胜出 client 的重读（含读完之后新增的消息）：{target_view}"
    );
    assert_eq!(
        f.service.prompt_posts(),
        1,
        "原目标恰收一次：paths={:?}",
        f.service.paths()
    );
    assert_eq!(f.service.writes(), 1, "原服务只允许目标的一次业务写");
    assert_eq!(
        bystander.requests(),
        0,
        "旁观服务不得被读取：{:?}",
        bystander.paths()
    );
    assert_eq!(bystander.writes(), 0, "旁观服务零写");
    assert_eq!(bystander.prompt_posts(), 0, "旁观服务零 prompt");
}

/// Task 2/4 并发占槽：冷 worker 在冻结核验后的现有同步点暂停，让另一会话先 view
/// 占槽，再放行。worker 必须改用槽内实际 client/source，旧读取结果不得替换来源或二次发布。
#[tokio::test]
async fn windows_cold_worker_concurrent_view_occupies_slot_before_dispatch_reuses_it() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let token = f.binding_token.clone();
    let sid = f.session_id.clone();
    let action_id = "act_slot_reuse_concurrent";
    let occupant_sid = "ses-slot-reuse-concurrent-occupant";
    const OCCUPANT_BOOT: &str = "eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee";
    let bystander = SendService::start("b", &sid, &f.directory).await;

    let occupant = start_additional_window(&f, occupant_sid, OCCUPANT_BOOT).await;
    f.sessions
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(session_with_pid(
            occupant_sid,
            AgentType::OpenCode,
            StdPath::new(&f.directory),
            occupant.pid(),
        ));
    fixture_set_outbox_target_paused(&f, true);
    let (status, text) = post_action(&f, send_body(&sid, &token, action_id, "并发占槽")).await;
    assert_eq!(status, StatusCode::OK, "目标入队必须成功：{status}: {text}");
    assert_eq!(json(&text)["state"].as_str(), Some("queued"));
    assert_eq!(f.service.writes(), 0, "入队不得业务写");

    // 重建只换 Hub；同一账本/窗口/服务/登记保持不变，目标仍是 queued 且无自己的条目。
    let f = f.restart_router_with_slot_selected_hold().await;
    f.sources.collect(&f.home).await;
    let frozen_hold = Arc::clone(
        f.frozen_verify_hold
            .as_ref()
            .expect("冷 worker 必须带冻结核验同步点"),
    );
    let slot_hold = Arc::clone(
        f.frozen_slot_selected_hold
            .as_ref()
            .expect("冷 worker 必须带来源槽选择后同步点"),
    );
    let row = action_ledger_row(&f, action_id);
    let runtime = multi_agents_manager_lib::services::opencode_native::types::RuntimeKey {
        service_id: row.1.clone(),
        pid: u32::try_from(row.2).expect("runtime pid"),
        started_at_ms: row.3,
    };
    assert_eq!(
        f.state
            .opencode_native
            .windows_binding_count_for_tests(&sid),
        0,
        "worker 开始前目标不得已发布"
    );
    let writes_before = f.service.writes();

    fixture_set_outbox_target_paused(&f, false);
    start_opencode_outbox(&f.state, f.listener_token);
    let mut entered = std::pin::pin!(frozen_hold.started.notified());
    entered.as_mut().enable();
    tokio::time::timeout(Duration::from_secs(10), entered)
        .await
        .expect("冷 worker 必须到达冻结核验后的同步点");
    assert_eq!(
        f.service.writes(),
        writes_before,
        "冻结核验同步点期间不得派发"
    );
    frozen_hold.release.notify_one();
    let mut selected = std::pin::pin!(slot_hold.started.notified());
    selected.as_mut().enable();
    tokio::time::timeout(Duration::from_secs(10), selected)
        .await
        .expect("冷 worker 必须在来源槽选择后、HTTP 读取前暂停");
    assert_eq!(
        f.state
            .opencode_native
            .windows_binding_count_for_tests(&sid),
        0,
        "同步点期间目标不得提前发布"
    );

    // 冻结核验已返回、worker 仍暂停时，让另一会话走完整生产 view 建立来源槽。
    let occupant_view = wait_view(&f.app, &f.home, &f.sources, occupant_sid).await;
    assert_eq!(
        occupant_view["sessionId"].as_str(),
        Some(occupant_sid),
        "{occupant_view}"
    );
    let (revision_before, entries_before, windows_before, strong_count_before, client_before) =
        only_source_slot(&f, &runtime);
    assert!(
        entries_before >= 1 && windows_before >= 1,
        "另一会话必须真实占槽"
    );
    assert_eq!(
        f.state
            .opencode_native
            .windows_binding_count_for_tests(&sid),
        0,
        "并发占槽只能发布另一会话，不能替目标发布"
    );

    slot_hold.release.notify_one();
    let confirmed =
        wait_action_state(&f.app, action_id, "confirmed", Duration::from_secs(20)).await;
    assert_eq!(
        confirmed["nativeId"].as_str(),
        Some(format!("msg_{action_id}").as_str()),
        "{confirmed}"
    );
    let (revision_after, entries_after, windows_after, _, client_after) =
        only_source_slot(&f, &runtime);
    assert_eq!(
        revision_after, revision_before,
        "旧读取结果不得替换来源或产生第二次发布"
    );
    assert!(
        Arc::ptr_eq(&client_before, &client_after),
        "worker 必须复用并发占槽的实际 client"
    );
    assert!(
        std::sync::Arc::strong_count(&client_after) > strong_count_before,
        "worker 必须实际持用槽内 client"
    );
    assert_eq!(entries_after, entries_before + 1, "只允许追加目标条目");
    assert_eq!(windows_after, windows_before + 1, "只允许追加目标来源证据");
    assert_eq!(
        f.service.prompt_posts(),
        1,
        "并发放行后原目标仍只收一次 prompt"
    );
    assert_eq!(f.service.writes(), 1, "原服务只允许目标一次业务写");
    assert_eq!(bystander.requests(), 0, "旁观服务不得被读取");
    assert_eq!(bystander.writes(), 0, "旁观服务零写");
    assert_eq!(bystander.prompt_posts(), 0, "旁观服务零 prompt");
}

/// Task 1 负例：目标窗口**从未登记过**（全新会话 + 全新窗口，零预热），请求已过
/// 设备门、来源与 descriptor 检查，在 `commit_windows_for_device` 的内层发布点确定性
/// 失败。回执必须带注入失败证据，不能伪装成入口 409、未取锁 Busy 或发布成功。
///
/// 断言面刻意不依赖「只读 view 会建 active 路由」——Windows 只读投影不改写动作账本
/// 路由，这里改为**整表不变**：seen 无新键、目标零发布条目、来源槽零占位、路由表逐行
/// 相同。随后同目标再成功一次，证明一次性失败没有毒化分流，正常发布仍会登记。
#[tokio::test]
async fn windows_view_inner_publish_failure_returns_injection_evidence_without_shared_changes() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let baseline_sid = f.session_id.clone();
    let action_id = "act_view_publish_failure_guard";
    let target_sid = "ses-view-publish-failure-target";
    const TARGET_BOOT: &str = "99999999-9999-4999-8999-999999999999";

    assert_eq!(active_device_count(&f), 1, "设备门必须有效");

    // 全新的目标窗口与目标会话：加进去后**重建一次** Hub（会话源来自状态装配期快照），
    // 重建只换投影/来源槽，不预热任何目标 view。
    let target_window = start_additional_window(&f, target_sid, TARGET_BOOT).await;
    f.sessions
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(session_with_pid(
            target_sid,
            AgentType::OpenCode,
            StdPath::new(&f.directory),
            target_window.pid(),
        ));
    let f = f.restart_router().await;
    f.sources.collect(&f.home).await;

    // 入口前置证据：设备有效，基线目标仍持有自己的修订与来源槽；目标仍全空。
    let baseline_view = wait_view(&f.app, &f.home, &f.sources, &baseline_sid).await;
    let baseline_token = baseline_view
        .get("bindingToken")
        .and_then(Value::as_str)
        .expect("基线 view 必须发布 bindingToken")
        .to_owned();
    assert_eq!(
        baseline_view["sessionId"].as_str(),
        Some(baseline_sid.as_str()),
        "基线视图必须属于原会话：{baseline_view}"
    );
    let baseline_revision = f
        .state
        .opencode_native
        .windows_read_revision_for_tests(&baseline_sid, &baseline_token)
        .expect("基线 view 必须已发布共享修订");
    let slots_before = f.state.opencode_native.windows_source_slots_for_tests();
    assert_eq!(slots_before.len(), 1, "基线必须恰有一个真实来源槽");
    let (_, source_revision_before, entries_before, windows_before, _, client_before) =
        &slots_before[0];
    let routes_before = window_route_rows_for(&f, &[&baseline_sid, target_sid]);
    assert!(
        route_rows_for(&f, &[&baseline_sid, target_sid]).is_empty(),
        "旧 SID 路由必须为空"
    );
    let target_key = (target_sid.to_string(), target_window.pid());
    let seen_before = f.state.opencode_native.windows_seen_windows_for_tests();
    assert!(
        !seen_before.contains_key(&target_key),
        "前置：目标窗口必须从未登记过 seen：{:?}",
        seen_before.get(&target_key)
    );
    assert_eq!(
        f.state
            .opencode_native
            .windows_binding_count_for_tests(target_sid),
        0,
        "前置：目标会话不得已发布条目"
    );
    assert_eq!(
        window_route_rows_for(&f, &[target_sid]),
        Vec::new(),
        "前置：目标会话不得已存在动作路由行"
    );
    assert_eq!(f.service.writes(), 0, "只读准备阶段不得有业务写");
    assert_eq!(
        action_row_count_for(&f, action_id),
        0,
        "view 失败不得新增动作账本行"
    );

    // 内容确实变化：发布若成功，revision 必然前进；不能把「内容未变」当负例通过。
    f.service.seed_user_message(
        "msg-view-publish-failure-evidence",
        "内层发布失败窗口内新增正文",
    );
    f.state.opencode_native.fail_next_publish_for_tests();
    let uri = format!("/m/api/v1/opencode/view?session_id={target_sid}");
    let (status, text) = call(&f.app, opencode_http::req("GET", &uri, Some(COOKIE), None)).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "内层发布失败必须经产品入口返回受控冲突：{status}: {text}"
    );
    let body = json(&text);
    assert_eq!(
        body.get("reasonCode").and_then(Value::as_str),
        Some("OC_BINDING_STALE"),
        "内层发布失败必须保留生产 stale 错误码：{body}"
    );
    assert_eq!(
        body.get("error").and_then(Value::as_str),
        Some("OC_BINDING_STALE"),
        "错误壳必须来自实际内层 publish：{body}"
    );
    assert_eq!(
        body.get("reason").and_then(Value::as_str),
        Some("injected publish failure for tests"),
        "响应必须携带精确内层注入失败证据，而不是入口拒绝/ Busy：{body}"
    );
    assert!(
        !text.contains("OC_READ_BUSY"),
        "内层发布失败不能误报未取得投影/设备锁 Busy：{body}"
    );
    assert!(
        !text.contains("OC_PLATFORM_UNVERIFIED"),
        "请求已进入 Windows 发布路径，不能被平台门冒充：{body}"
    );

    // 失败不登记：目标窗口仍未登记，零发布条目，来源槽无占位，路由表逐行不变。
    let seen_after = f.state.opencode_native.windows_seen_windows_for_tests();
    assert!(
        !seen_after.contains_key(&target_key),
        "内层发布失败不得登记目标 seen：{:?}",
        seen_after.get(&target_key)
    );
    assert_eq!(
        seen_after.get(&(baseline_sid.clone(), f.window.pid())),
        seen_before.get(&(baseline_sid.clone(), f.window.pid())),
        "内层发布失败不得改动已有窗口的 seen 代际"
    );
    assert_eq!(
        f.state
            .opencode_native
            .windows_binding_count_for_tests(target_sid),
        0,
        "内层发布失败不得留下目标发布条目"
    );
    assert_eq!(
        window_route_rows_for(&f, &[&baseline_sid, target_sid]),
        routes_before,
        "内层发布失败不得改变任何看板路由归属"
    );
    assert!(
        route_rows_for(&f, &[&baseline_sid, target_sid]).is_empty(),
        "失败后旧 SID 路由仍为空"
    );
    assert_eq!(
        f.state
            .opencode_native
            .windows_read_revision_for_tests(&baseline_sid, &baseline_token),
        Some(baseline_revision),
        "内层发布失败不得推进原目标的共享修订"
    );
    let slots_after = f.state.opencode_native.windows_source_slots_for_tests();
    assert_eq!(slots_after.len(), 1, "失败不得新增来源槽");
    let (_, source_revision_after, entries_after, windows_after, _, client_after) = &slots_after[0];
    assert_eq!(
        source_revision_after, source_revision_before,
        "失败不得产生第二次来源发布"
    );
    assert_eq!(
        entries_after, entries_before,
        "失败不得留下目标 entries 占位"
    );
    assert_eq!(windows_after, windows_before, "失败不得留下来源证据占位");
    assert!(
        Arc::ptr_eq(client_after, client_before),
        "失败不得替换槽内实际 client"
    );
    assert_eq!(
        action_row_count_for(&f, action_id),
        0,
        "view 发布失败不得污染动作账本"
    );
    assert_eq!(f.service.prompt_posts(), 0, "view 失败不得触发 prompt");
    assert_eq!(f.service.writes(), 0, "view 失败零业务写");

    // 一次性注入不得毒化分流：同一目标再走一次正常 view 必须成功并登记 seen。
    let (status, text) = call(&f.app, opencode_http::req("GET", &uri, Some(COOKIE), None)).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "一次性发布失败之后同一目标必须能正常发布：{status}: {text}"
    );
    let recovered = json(&text);
    assert_eq!(
        recovered["sessionId"].as_str(),
        Some(target_sid),
        "恢复后的视图必须属于同一目标：{recovered}"
    );
    let recovered_token = recovered
        .get("bindingToken")
        .and_then(Value::as_str)
        .expect("成功 view 必须发布 bindingToken");
    assert_eq!(
        f.state
            .opencode_native
            .windows_binding_count_for_tests(target_sid),
        1,
        "恢复后目标必须恰有一个自己的发布条目"
    );
    let seen_recovered = f.state.opencode_native.windows_seen_windows_for_tests();
    let generations = seen_recovered
        .get(&target_key)
        .expect("正常发布必须登记目标窗口代际");
    assert!(
        !generations.is_empty() && generations[0] != 0,
        "正常发布登记的目标代际必须非零：{generations:?}"
    );
    assert!(
        f.state
            .opencode_native
            .windows_read_revision_for_tests(target_sid, recovered_token)
            .is_some(),
        "恢复后必须能读到该目标的共享修订"
    );
    assert_eq!(f.service.writes(), 0, "整轮只读路径仍须零业务写");
}

/// Task 1 成功对照：同一产品入口不注入发布失败时，view 正常推进共享 revision，
/// 保留原绑定与 seen，证明负例不是“所有 view 都失败”的假绿。
#[tokio::test]
async fn windows_view_success_after_publish_probe_advances_revision_and_preserves_seen() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let sid = f.session_id.clone();
    let baseline_revision = f
        .state
        .opencode_native
        .windows_read_revision_for_tests(&sid, &f.binding_token)
        .expect("初始 view 必须已发布");
    let seen_before = f.state.opencode_native.windows_seen_windows_for_tests();
    let key = (sid.clone(), f.window.pid());
    let creation_before = seen_before[&key][0];
    let slots_before = f.state.opencode_native.windows_source_slots_for_tests();
    assert_eq!(slots_before.len(), 1);

    f.service
        .seed_user_message("msg-view-success-control", "成功对照新增正文");
    let uri = format!("/m/api/v1/opencode/view?session_id={sid}");
    let (status, text) = call(&f.app, opencode_http::req("GET", &uri, Some(COOKIE), None)).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "未注入失败时正常 view 必须成功：{status}: {text}"
    );
    let view = json(&text);
    assert_eq!(
        view["bindingToken"].as_str(),
        Some(f.binding_token.as_str()),
        "成功不得换绑定：{view}"
    );
    let revision_after = f
        .state
        .opencode_native
        .windows_read_revision_for_tests(&sid, &f.binding_token)
        .expect("成功 view 必须留下共享修订");
    assert!(
        revision_after > baseline_revision,
        "内容变化后成功发布必须推进 revision：{baseline_revision} -> {revision_after}"
    );
    assert_eq!(
        view["revision"].as_u64(),
        Some(revision_after),
        "响应与共享修订必须一致：{view}"
    );
    let seen_after = f.state.opencode_native.windows_seen_windows_for_tests();
    assert_eq!(
        seen_after[&key][0], creation_before,
        "成功仍须保留原窗口 seen 代际"
    );
    let slots_after = f.state.opencode_native.windows_source_slots_for_tests();
    assert_eq!(slots_after.len(), 1, "成功不得产生第二个来源槽");
    assert_eq!(
        slots_after[0].1, slots_before[0].1,
        "同源成功不得产生第二次来源发布"
    );
    assert!(
        Arc::ptr_eq(&slots_after[0].5, &slots_before[0].5),
        "成功必须保留原来源 client"
    );
    assert_eq!(f.service.writes(), 0, "成功 view 仍是零业务写");
}

// ============================================================
// 分级降级 / 双字段修订 / 严格 detail 归属（Task3 测试补强）
// ============================================================

/// A 的**独立**隔离夹具：表单列表故障只写 `formsUnavailable`，审批列表不受牵连。
/// B1 另起一套**独立**隔离夹具：审批列表故障只写 `permissionsUnavailable`。
/// 两个方向各用一套 A / B1 真实窗口 + 真实服务，互不共享 home/库/桥。
#[tokio::test]
async fn windows_availability_codes_a_forms_and_independent_b1_permissions_each_direction() {
    let _serial = fixture_serial_guard().await;

    // ---- 方向一：A（登记服务），只让表单列表回退读缺作用域回显 ----
    let a = start_case(Case::RegisteredA).await;
    let a_sid = a.session_id.clone();
    *a.service.state.pending_owner.lock().unwrap() = Some(a_sid.clone());
    a.service.fault_forms(PendingFault::MissingEcho);
    let a_view = wait_view(&a.app, &a.home, &a.sources, &a_sid).await;

    assert_eq!(
        a_view["formsUnavailable"].as_str(),
        Some("OC_DIRECTORY_MISMATCH"),
        "A 的表单列表故障必须写进 camelCase formsUnavailable：{a_view}"
    );
    assert!(
        a_view.get("permissionsUnavailable").is_none(),
        "A 的审批列表无故障，不得连带标记不可用：{a_view}"
    );
    assert_eq!(
        a_view["pendingUnavailable"].as_str(),
        Some("OC_DIRECTORY_MISMATCH"),
        "合并字段仍须由表单故障驱动：{a_view}"
    );
    assert_eq!(a_view["pending"].as_array().unwrap().len(), 1);
    assert_eq!(a_view["pending"][0]["id"], "permission-lane");
    assert_eq!(a.service.writes(), 0, "A 只读视图不得产生业务写");

    // ---- 方向二：B1（手动 --server 的独立服务），只让审批列表回退读回显别目录 ----
    let b = start_case(Case::ExplicitB1).await;
    let b_sid = b.session_id.clone();
    *b.service.state.pending_owner.lock().unwrap() = Some(b_sid.clone());
    b.service.fault_permissions(PendingFault::WrongEcho);
    let b_view = wait_view(&b.app, &b.home, &b.sources, &b_sid).await;

    assert_eq!(
        b_view["permissionsUnavailable"].as_str(),
        Some("OC_DIRECTORY_MISMATCH"),
        "B1 的审批列表故障必须写进 camelCase permissionsUnavailable：{b_view}"
    );
    assert!(
        b_view.get("formsUnavailable").is_none(),
        "B1 的表单列表无故障，不得连带标记不可用：{b_view}"
    );
    assert_eq!(
        b_view["pendingUnavailable"].as_str(),
        Some("OC_DIRECTORY_MISMATCH"),
        "合并字段同样须由审批故障驱动：{b_view}"
    );
    assert_eq!(b_view["pending"].as_array().unwrap().len(), 1);
    assert_eq!(b_view["pending"][0]["id"], "frm-lane");
    assert_eq!(b.service.writes(), 0, "B1 只读视图不得产生业务写");

    // 两套夹具的服务互不串读：各自只看到本会话路径，零业务写、零 prompt。
    assert!(
        a.service.paths().iter().all(|p| !p.contains(&b_sid)),
        "A 服务不得读到 B1 会话：{:?}",
        a.service.paths()
    );
    assert!(
        b.service.paths().iter().all(|p| !p.contains(&a_sid)),
        "B1 服务不得读到 A 会话：{:?}",
        b.service.paths()
    );
    assert_eq!(a.service.prompt_posts(), 0, "A 服务不得收到 prompt");
    assert_eq!(b.service.prompt_posts(), 0, "B1 服务不得收到 prompt");
}

/// 健康-only 变更（正文一字未动，只换待处理可用性）必须推进共享 revision，
/// 并且**同一条** SSE 修订流要跟得上；两字段互换时合并字段 `pendingUnavailable`
/// 保持不变，因此只有逐字段比较（formsUnavailable + permissionsUnavailable）才能
/// 发现变化。顺序：健康空 → 仅表单不可用 → 两字段互换 → 恢复健康。
#[tokio::test]
async fn windows_health_only_availability_swap_advances_revision_and_sse_both_ways() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let sid = f.session_id.clone();
    let token = f.binding_token.clone();
    let uri = format!("/m/api/v1/opencode/view?session_id={sid}");

    let baseline = f
        .state
        .opencode_native
        .windows_read_revision_for_tests(&sid, &token)
        .expect("初始 view 必须已发布共享修订");

    // 先建 SSE 订阅：此刻两列表都健康（无故障注入），随后每一次健康-only 变化都
    // 必须在**这条已建立的流**上交付修订，而不是靠重新订阅拿新快照蒙混。
    let mut sse = RevisionStream::open(&f.app, &sid, &token).await;

    let (status, text) = call(&f.app, opencode_http::req("GET", &uri, Some(COOKIE), None)).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "健康空状态 view 必须成功：{status}: {text}"
    );
    let v0 = json(&text);
    assert!(
        v0.get("formsUnavailable").is_none(),
        "健康态不应有表单不可用标记：{v0}"
    );
    assert!(
        v0.get("permissionsUnavailable").is_none(),
        "健康态不应有审批不可用标记：{v0}"
    );
    assert!(
        v0.get("pendingUnavailable").is_none(),
        "健康态不应有合并不可用标记：{v0}"
    );

    // ① 仅表单故障：forms=Some(CODE)、permissions=None、合并=Some(CODE)。
    f.service.fault_forms(PendingFault::MissingEcho);
    let (status, text) = call(&f.app, opencode_http::req("GET", &uri, Some(COOKIE), None)).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "健康-only view 必须成功：{status}: {text}"
    );
    let v1 = json(&text);
    assert_eq!(
        v1["formsUnavailable"].as_str(),
        Some("OC_DIRECTORY_MISMATCH")
    );
    assert!(v1.get("permissionsUnavailable").is_none());
    assert_eq!(
        v1["pendingUnavailable"].as_str(),
        Some("OC_DIRECTORY_MISMATCH")
    );
    let r1 = f
        .state
        .opencode_native
        .windows_read_revision_for_tests(&sid, &token)
        .expect("① 后必须仍有共享修订");
    assert!(
        r1 > baseline,
        "① 健康空 → 不可用必须推进 revision：{baseline} -> {r1}"
    );
    let sse_first = sse
        .next_revision_above(baseline, Duration::from_secs(10), "健康空 → 不可用")
        .await;
    assert!(
        sse_first >= r1,
        "同一条 SSE 必须交付首次不可用修订：{sse_first} < {r1}"
    );

    // ② 两字段互换：forms=None、permissions=Some(CODE)，合并字段仍是 Some(CODE)。
    // 若只比合并字段，这里会被误判为「内容未变」而不推进 revision。
    *f.service.state.forms_fault.lock().unwrap() = None;
    f.service.fault_permissions(PendingFault::WrongEcho);
    let (status, text) = call(&f.app, opencode_http::req("GET", &uri, Some(COOKIE), None)).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "互换后的 view 必须成功：{status}: {text}"
    );
    let v2 = json(&text);
    assert!(v2.get("formsUnavailable").is_none(), "② 表单须恢复：{v2}");
    assert_eq!(
        v2["permissionsUnavailable"].as_str(),
        Some("OC_DIRECTORY_MISMATCH")
    );
    assert_eq!(
        v2["pendingUnavailable"].as_str(),
        Some("OC_DIRECTORY_MISMATCH")
    );
    let r2 = f
        .state
        .opencode_native
        .windows_read_revision_for_tests(&sid, &token)
        .expect("② 后必须仍有共享修订");
    assert!(
        r2 > r1,
        "合并字段不变但两个独立字段互换也必须推进 revision：{r1} -> {r2}"
    );
    let sse_swap = sse
        .next_revision_above(r1, Duration::from_secs(10), "可用性互换")
        .await;
    assert!(
        sse_swap >= r2,
        "同一条 SSE 必须交付互换后的修订：{sse_swap} < {r2}"
    );

    // ③ 恢复健康：两字段都回 None，合并字段也消失，revision 再次前进（反向）。
    *f.service.state.permissions_fault.lock().unwrap() = None;
    let (status, text) = call(&f.app, opencode_http::req("GET", &uri, Some(COOKIE), None)).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "恢复后的 view 必须成功：{status}: {text}"
    );
    let v3 = json(&text);
    assert!(
        v3.get("formsUnavailable").is_none(),
        "③ 表单标记须消失：{v3}"
    );
    assert!(
        v3.get("permissionsUnavailable").is_none(),
        "③ 审批标记须消失：{v3}"
    );
    assert!(
        v3.get("pendingUnavailable").is_none(),
        "③ 合并标记须消失：{v3}"
    );
    let r3 = f
        .state
        .opencode_native
        .windows_read_revision_for_tests(&sid, &token)
        .expect("③ 后必须仍有共享修订");
    assert!(r3 > r2, "恢复健康也必须推进 revision：{r2} -> {r3}");
    let sse_recovered = sse
        .next_revision_above(r2, Duration::from_secs(10), "恢复健康")
        .await;
    assert!(
        sse_recovered >= r3,
        "同一条 SSE 必须交付恢复后的修订：{sse_recovered} < {r3}"
    );

    // 全程正文一字未动，且没有任何业务写：这是纯健康-only 变更。
    assert_eq!(v1["messages"], v2["messages"], "① 与 ② 正文必须逐字一致");
    assert_eq!(v2["messages"], v3["messages"], "② 与 ③ 正文必须逐字一致");
    assert_eq!(
        v0["messages"], v1["messages"],
        "健康空与不可用正文必须逐字一致"
    );
    assert_eq!(f.service.writes(), 0, "健康-only 路径不得产生业务写");
    assert_eq!(f.service.prompt_posts(), 0, "健康-only 路径不得收到 prompt");
}

/// 严格 Windows detail 归属：detail 回**别的会话**的 sessionID 时，表单结果必须
/// 读不到（统一 404，不泄露答案），且零业务写。
#[tokio::test]
async fn windows_form_result_wrong_detail_session_is_not_readable_without_write() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let sid = f.session_id.clone();
    f.service.fault_form_detail(FormDetailFault::WrongSession);

    let (status, text) = call(
        &f.app,
        form_result_request(&sid, "frm-test", &f.binding_token),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "detail 属于别的会话必须读不到：{status}: {text}"
    );
    let body = json(&text);
    assert_eq!(
        body.get("error").and_then(Value::as_str),
        Some("form_not_found"),
        "必须是统一 404 受控码：{body}"
    );
    assert!(!text.contains("blue"), "不得泄露错误归属表单的答案：{text}");
    assert_eq!(f.service.writes(), 0, "表单结果读取不得产生业务写");
}

/// 严格 Windows detail 归属：detail **完全缺 sessionID** 同样归属不可证，必须 404；
/// 换 B1（手动 --server 的独立服务）验证同一判据不因启动形态放宽。
#[tokio::test]
async fn windows_form_result_missing_detail_session_degrades_for_independent_b1_without_write() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::ExplicitB1).await;
    let sid = f.session_id.clone();
    f.service.fault_form_detail(FormDetailFault::Missing);

    let (status, text) = call(
        &f.app,
        form_result_request(&sid, "frm-test", &f.binding_token),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "缺 sessionID 的 detail 归属不可证，必须 404：{status}: {text}"
    );
    let body = json(&text);
    assert_eq!(
        body.get("error").and_then(Value::as_str),
        Some("form_not_found")
    );
    assert!(
        !text.contains("blue"),
        "不得泄露归属不可证表单的答案：{text}"
    );
    assert_eq!(f.service.writes(), 0, "表单结果读取不得产生业务写");
}

/// 正例对照：同一 detail 端点在 sessionID 正确时必须读到官方答案，证明上面的
/// 404 不是「所有详情都读不到」的假绿；仍保持零业务写。
#[tokio::test]
async fn windows_form_result_with_matching_detail_session_reads_answer_without_write() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let sid = f.session_id.clone();

    let (status, text) = call(
        &f.app,
        form_result_request(&sid, "frm-test", &f.binding_token),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "正确归属的 detail 必须可读：{status}: {text}"
    );
    let body = json(&text);
    assert_eq!(body["formId"].as_str(), Some("frm-test"), "{body}");
    assert_eq!(body["sessionId"].as_str(), Some(sid.as_str()), "{body}");
    assert_eq!(body["status"].as_str(), Some("answered"), "{body}");
    assert_eq!(f.service.writes(), 0, "成功读取仍是零业务写");
}

async fn isolation_pause(f: &FirstSendFixture) {
    let body = json!({
        "actionId": "pause_control", "sessionId": f.session_id,
        "bindingToken": f.binding_token,
        "operation": {"kind": "set_outbox_paused", "paused": true, "expectedRevision": 0}
    });
    let (status, text) = post_action(f, body.to_string()).await;
    assert_eq!(status, StatusCode::OK, "产品暂停必须成功：{status}: {text}");
    assert_eq!(product_outbox(f).await["paused"].as_bool(), Some(true));
}

fn isolation_payload(f: &FirstSendFixture, action_id: &str) -> Option<String> {
    f.store.with(|conn| {
        conn.query_row(
            "SELECT command_json FROM opencode_outbox WHERE action_id=?1",
            [action_id],
            |row| row.get(0),
        )
        .expect("旧队列行必须存在")
    })
}

async fn isolation_legacy_queued(f: &FirstSendFixture) {
    isolation_pause(f).await;
    let (status, text) = post_action(
        f,
        send_body(
            &f.session_id,
            &f.binding_token,
            "act_isolation_old",
            "旧队列正文",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "产品入队必须成功：{status}: {text}");
    assert_eq!(action_ledger_row(f, "act_isolation_old").6, "queued");
    assert!(frozen_binding(f, "act_isolation_old").is_some());
    assert!(isolation_payload(f, "act_isolation_old").is_some());
    // 仅在内存库模拟旧版本未保存 Windows 冻结依据；暂停仍走产品路由。
    f.store.with(|conn| {
        assert_eq!(
            conn.execute(
                "UPDATE opencode_native_actions SET windows_send_binding=NULL WHERE action_id=?1",
                ["act_isolation_old"]
            )
            .unwrap(),
            1
        );
    });
}

/// 在隔离内存账本中构造旧 v1 无凭据字段、无理由的 NotSent 动作。
async fn isolation_old_v1_not_sent(f: &FirstSendFixture, id: &str) -> String {
    isolation_pause(f).await;
    let body = send_body(&f.session_id, &f.binding_token, id, "旧版冻结消息");
    let (status, text) = post_action(f, body.clone()).await;
    assert_eq!(status, StatusCode::OK, "产品入队失败：{status}: {text}");
    assert_eq!(json(&text)["state"].as_str(), Some("queued"));
    let mut binding: Value = serde_json::from_str(&frozen_binding(f, id).unwrap()).unwrap();
    assert_eq!(binding["version"].as_u64(), Some(2));
    binding["version"] = 1.into();
    assert!(binding
        .as_object_mut()
        .unwrap()
        .remove("credential")
        .is_some());
    f.store.with(|conn| {
        assert_eq!(conn.execute(
            "UPDATE opencode_native_actions SET state='not_sent', reason_code=NULL, windows_send_binding=?2 WHERE action_id=?1",
            rusqlite::params![id, binding.to_string()],
        ).unwrap(), 1);
    });
    body
}

#[tokio::test]
async fn windows_isolation_old_v1_not_sent_retry_cannot_claim_and_owner_can_read() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let id = "act_isolation_v1_retry";
    let body = isolation_old_v1_not_sent(&f, id).await;
    let before = action_ledger_row(&f, id);
    let binding = frozen_binding(&f, id);
    let payload = isolation_payload(&f, id);
    let claims: i64 = f.store.with(|conn| {
        conn.query_row("SELECT COUNT(*) FROM opencode_native_claims", [], |row| {
            row.get(0)
        })
        .unwrap()
    });

    let (status, text) = post_action(&f, body).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "旧绑定重试必须回显原动作：{status}: {text}; 账本变化={}, 冻结绑定变化={}, payload 变化={}, 动作行数={}, claim 数之前/之后={}/{}",
        action_ledger_row(&f, id) != before,
        frozen_binding(&f, id) != binding,
        isolation_payload(&f, id) != payload,
        action_row_count_for(&f, id),
        claims,
        f.store.with(|conn| conn.query_row("SELECT COUNT(*) FROM opencode_native_claims", [], |row| row.get::<_, i64>(0)).unwrap())
    );
    let receipt = json(&text);
    assert_eq!(receipt["state"].as_str(), Some("not_sent"), "{receipt}");
    assert!(
        receipt["reasonCode"].is_null(),
        "原动作没有理由码：{receipt}"
    );
    assert_eq!(action_ledger_row(&f, id), before);
    assert_eq!(frozen_binding(&f, id), binding);
    assert_eq!(isolation_payload(&f, id), payload);
    assert_eq!(action_row_count_for(&f, id), 1);
    assert_eq!(
        f.store.with(|conn| conn
            .query_row("SELECT COUNT(*) FROM opencode_native_claims", [], |row| row
                .get::<_, i64>(0),)
            .unwrap()),
        claims,
        "不得新增认领"
    );

    let get_uri = format!("/m/api/v1/opencode/actions/{id}");
    let verify_uri = format!("/m/api/v1/opencode/actions/{id}/verify");
    for (method, uri) in [("GET", &get_uri), ("POST", &verify_uri)] {
        let (status, text) =
            call(&f.app, opencode_http::req(method, uri, Some(COOKIE), None)).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "原属主 {method} 必须可用：{status}: {text}"
        );
        assert_eq!(json(&text)["state"].as_str(), Some("not_sent"));
    }
    assert_eq!(action_ledger_row(&f, id), before);
    assert_eq!(frozen_binding(&f, id), binding);
    assert_eq!(isolation_payload(&f, id), payload);
    assert_eq!(f.service.prompt_posts(), 0);
    assert_eq!(f.service.writes(), 0);
}

#[tokio::test]
async fn windows_isolation_worker_does_not_redispatch_old_v1_not_sent() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let id = "act_isolation_v1_worker";
    isolation_old_v1_not_sent(&f, id).await;
    let before = action_ledger_row(&f, id);
    let binding = frozen_binding(&f, id);
    let payload = isolation_payload(&f, id);
    fixture_set_outbox_target_paused(&f, false);
    start_opencode_outbox(&f.state, f.listener_token);
    // 负例没有完成事件；覆盖多个现有 worker 轮询周期。
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(action_ledger_row(&f, id), before);
    assert_eq!(frozen_binding(&f, id), binding);
    assert_eq!(isolation_payload(&f, id), payload);
    assert_eq!(f.service.prompt_posts(), 0);
    assert_eq!(f.service.writes(), 0);
}

#[tokio::test]
async fn windows_isolation_worker_started_after_product_resume_consumes_frozen_send_once() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let bystander = SendService::start("b", &f.session_id, &f.directory).await;
    isolation_pause(&f).await;
    let id = "act_isolation_worker_start";
    let (status, text) = post_action(
        &f,
        send_body(&f.session_id, &f.binding_token, id, "冻结目标消息"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "产品入队失败：{status}: {text}");
    assert_eq!(json(&text)["state"].as_str(), Some("queued"));
    assert!(
        frozen_binding(&f, id).is_some(),
        "排队必须保存可恢复的 Windows 目标"
    );
    assert!(
        isolation_payload(&f, id).is_some(),
        "排队必须保存可恢复载荷"
    );
    let revision = product_outbox(&f).await["revision"]
        .as_u64()
        .expect("产品读回 revision");
    let resume = json!({
        "actionId": "act_isolation_resume", "sessionId": f.session_id,
        "bindingToken": f.binding_token,
        "operation": {"kind": "set_outbox_paused", "paused": false, "expectedRevision": revision}
    });
    let (status, text) = post_action(&f, resume.to_string()).await;
    assert_eq!(status, StatusCode::OK, "产品恢复失败：{status}: {text}");
    assert_eq!(
        json(&text)["state"].as_str(),
        Some("settled"),
        "恢复必须按产品读回的实际修订生效：{text}"
    );
    let confirmed = wait_action_state(&f.app, id, "confirmed", Duration::from_secs(15)).await;
    assert_eq!(
        confirmed["nativeId"].as_str(),
        Some("msg_act_isolation_worker_start")
    );
    assert_eq!(f.service.prompt_posts(), 1);
    assert_eq!(f.service.writes(), 1);
    assert_eq!(bystander.requests(), 0, "不能触达另一服务");
}

async fn isolation_reject_legacy_operation(kind: &str, control: &str) {
    let f = start_case(Case::RegisteredA).await;
    isolation_legacy_queued(&f).await;
    let before = action_ledger_row(&f, "act_isolation_old");
    let payload = isolation_payload(&f, "act_isolation_old");
    let body = json!({
        "actionId": control, "sessionId": f.session_id, "bindingToken": f.binding_token,
        "operation": {"kind": kind, "targetActionId": "act_isolation_old"}
    });
    let (status, text) = post_action(&f, body.to_string()).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "旧行缺冻结依据必须认领前拒绝：{status}: {text}"
    );
    assert_ne!(
        json(&text)["reasonCode"].as_str(),
        Some("OC_PLATFORM_UNVERIFIED")
    );
    assert_eq!(
        f.store.with(|conn| conn
            .query_row(
                "SELECT COUNT(*) FROM opencode_outbox WHERE action_id=?1",
                [control],
                |row| row.get::<_, i64>(0)
            )
            .unwrap()),
        0
    );
    assert_eq!(action_ledger_row(&f, "act_isolation_old"), before);
    assert_eq!(isolation_payload(&f, "act_isolation_old"), payload);
    assert_eq!(frozen_binding(&f, "act_isolation_old"), None);
    assert_eq!(f.service.writes(), 0);
}

fn assert_no_legacy_window_writes(f: &FirstSendFixture) {
    for table in ["opencode_native_routes", "opencode_native_pinned_windows"] {
        let count = legacy_window_table_count(&f.store, table, None);
        assert_eq!(count, 0, "不得双写旧表 {table}");
    }
}

#[tokio::test]
async fn windows_attachment_queue_is_rejected_without_side_effects() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let id = "act_attachment_frozen";
    let dir = StdPath::new(&f.directory)
        .join(".tuvis-attachments")
        .join(&f.session_id);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("frozen.txt");
    std::fs::write(&path, b"isolated attachment").unwrap();
    let mut body = json(&send_body(&f.session_id, &f.binding_token, id, "附件"));
    body["operation"]["attachmentPaths"] = json!([path.to_string_lossy()]);
    let (status, text) = post_action(&f, body.to_string()).await;
    assert!(!status.is_success(), "附件必须拒绝：{status}: {text}");
    assert_ne!(json(&text)["reasonCode"].as_str(), Some("OK"));
    assert_eq!(action_row_count_for(&f, id), 0);
    let count: i64 = f.store.with(|conn| {
        conn.query_row("SELECT COUNT(*) FROM opencode_outbox", [], |row| row.get(0))
            .unwrap()
    });
    assert_eq!(count, 0);
    assert_eq!(f.service.prompt_posts(), 0);
    assert_eq!(f.service.writes(), 0);
    assert_no_legacy_window_writes(&f);
}

async fn assert_frozen_queue_operation_rejected(kind: &str, id: &str, control: &str) {
    let f = start_case(Case::RegisteredA).await;
    let setup_id = format!("{id}_setup");
    let (status, text) = post_action(
        &f,
        send_body(&f.session_id, &f.binding_token, &setup_id, "建立 scope"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "建立 scope 失败：{status}: {text}");
    assert_eq!(json(&text)["state"].as_str(), Some("confirmed"), "{text}");
    let (scope, route_version): (String, Option<i64>) = f.store.with(|conn| {
        conn.query_row(
            "SELECT scope,route_version FROM opencode_windows_queue_actions WHERE action_id=?1",
            [&setup_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("setup action 必须具有 scope 和 route_version 行")
    });
    f.store.with(|conn| {
        assert_eq!(
            conn.execute(
                "UPDATE opencode_windows_queue_scopes SET paused=1,revision=revision+1 WHERE scope=?1",
                [&scope],
            )
            .unwrap(),
            1,
            "setup scope 必须存在，route_version={route_version:?}"
        );
        let paused: i64 = conn.query_row(
            "SELECT paused FROM opencode_windows_queue_scopes WHERE scope=?1",
            [&scope],
            |row| row.get(0),
        ).unwrap();
        assert_eq!(paused, 1);
    });
    let baseline_prompts = f.service.prompt_posts();
    let baseline_writes = f.service.writes();
    assert_eq!(baseline_prompts, 1);
    assert_eq!(baseline_writes, 1);
    let (status, text) = post_action(
        &f,
        send_body(&f.session_id, &f.binding_token, id, "冻结消息"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "入队失败：{status}: {text}");
    assert_eq!(json(&text)["state"].as_str(), Some("queued"));
    let before = action_ledger_row(&f, id);
    let binding = frozen_binding(&f, id);
    let payload = isolation_payload(&f, id);
    assert!(binding.is_some());
    assert!(payload.is_some());
    let body = json!({
        "actionId": control, "sessionId": f.session_id, "bindingToken": f.binding_token,
        "operation": {"kind": kind, "targetActionId": id}
    });
    let (status, text) = post_action(&f, body.to_string()).await;
    assert!(!status.is_success(), "{kind} 必须拒绝：{status}: {text}");
    assert_eq!(action_ledger_row(&f, id), before);
    assert_eq!(action_ledger_row(&f, id).6, "queued");
    assert_eq!(frozen_binding(&f, id), binding);
    assert_eq!(isolation_payload(&f, id), payload);
    assert_eq!(action_row_count_for(&f, control), 0);
    assert_eq!(f.service.prompt_posts(), baseline_prompts);
    assert_eq!(f.service.writes(), baseline_writes);
    assert_no_legacy_window_writes(&f);
}

#[tokio::test]
async fn windows_prioritize_frozen_queue_row_is_rejected_and_preserved() {
    let _serial = fixture_serial_guard().await;
    assert_frozen_queue_operation_rejected(
        "prioritize_outbox",
        "act_prioritize_frozen",
        "act_prioritize_control",
    )
    .await;
}

#[tokio::test]
async fn windows_rebind_frozen_queue_row_is_rejected_and_preserved() {
    let _serial = fixture_serial_guard().await;
    assert_frozen_queue_operation_rejected(
        "rebind_outbox",
        "act_rebind_original",
        "act_rebind_frozen",
    )
    .await;
}

#[tokio::test]
async fn windows_isolation_rebind_without_frozen_binding_preserves_old_queue_row() {
    let _serial = fixture_serial_guard().await;
    isolation_reject_legacy_operation("rebind_outbox", "act_isolation_rebind").await;
}

#[tokio::test]
async fn windows_isolation_prioritize_without_frozen_binding_preserves_old_queue_row() {
    let _serial = fixture_serial_guard().await;
    isolation_reject_legacy_operation("prioritize_outbox", "act_isolation_prioritize").await;
}

// ============================================================
// Task 5a：本地暂停/恢复/撤回的产品入口与 pending 写保护
// ============================================================

/// 产品 outbox 快照：暂停态与修订号以产品读回为准（不是夹具 SQL）。
async fn product_outbox(f: &FirstSendFixture) -> Value {
    let uri = format!("/m/api/v1/opencode/outbox?session_id={}", f.session_id);
    let mut request = opencode_http::req("GET", &uri, Some(COOKIE), None);
    request.headers_mut().insert(
        header::HeaderName::from_static("x-opencode-expected-binding"),
        header::HeaderValue::from_str(&f.binding_token).expect("binding token header"),
    );
    let (status, text) = call(&f.app, request).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "产品 outbox 必须可读：{status}: {text}"
    );
    json(&text)
}

/// 暂停 → 入队 → 撤回 → 再入队 → 按产品读回修订恢复：控制动作零业务写，
/// 撤回项永不出网，恢复本身不派发；启动生产 worker 后只发恢复的那一条。
#[tokio::test]
async fn winclose_task_5a_local_pause_retract_resume_stays_zero_write_until_worker() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let sid = f.session_id.clone();
    let token = f.binding_token.clone();

    let outbox = product_outbox(&f).await;
    assert_eq!(
        outbox.get("paused").and_then(Value::as_bool),
        Some(false),
        "初始必须未暂停：{outbox}"
    );
    let revision = outbox["revision"].as_u64().expect("outbox revision");
    let pause = json!({
        "actionId": "act_5a_pause", "sessionId": sid, "bindingToken": token,
        "operation": {"kind": "set_outbox_paused", "paused": true, "expectedRevision": revision}
    });
    let (status, text) = post_action(&f, pause.to_string()).await;
    assert_eq!(status, StatusCode::OK, "暂停必须受理：{status}: {text}");
    assert_eq!(
        json(&text).get("state").and_then(Value::as_str),
        Some("settled")
    );
    assert_eq!(f.service.writes(), 0, "暂停不得产生业务写");
    assert_eq!(
        product_outbox(&f)
            .await
            .get("paused")
            .and_then(Value::as_bool),
        Some(true)
    );

    let (status, text) =
        post_action(&f, send_body(&sid, &token, "act_5a_queued", "本地排队 A")).await;
    assert_eq!(status, StatusCode::OK, "暂停时入队必须受理：{text}");
    assert_eq!(
        json(&text).get("state").and_then(Value::as_str),
        Some("queued")
    );
    assert_eq!(f.service.prompt_posts(), 0, "暂停时零 prompt");

    let retract = json!({
        "actionId": "act_5a_retract", "sessionId": sid, "bindingToken": token,
        "operation": {"kind": "retract_outbox", "targetActionId": "act_5a_queued"}
    });
    let (status, text) = post_action(&f, retract.to_string()).await;
    assert_eq!(status, StatusCode::OK, "撤回必须受理：{status}: {text}");
    assert_eq!(
        json(&text).get("state").and_then(Value::as_str),
        Some("settled")
    );
    let (_, queued_view) = get_action(&f.app, "act_5a_queued").await;
    assert_eq!(
        queued_view.get("state").and_then(Value::as_str),
        Some("not_sent")
    );
    assert_eq!(
        queued_view.get("reasonCode").and_then(Value::as_str),
        Some("outbox_retracted")
    );
    assert_eq!(f.service.writes(), 0, "撤回不得产生业务写");

    let (status, text) = post_action(
        &f,
        send_body(&sid, &token, "act_5a_resume_send", "恢复后派发 B"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "再次入队必须受理：{text}");
    assert_eq!(
        json(&text).get("state").and_then(Value::as_str),
        Some("queued")
    );
    let revision = product_outbox(&f).await["revision"]
        .as_u64()
        .expect("产品读回 revision");
    let resume = json!({
        "actionId": "act_5a_resume", "sessionId": sid, "bindingToken": token,
        "operation": {"kind": "set_outbox_paused", "paused": false, "expectedRevision": revision}
    });
    let (status, text) = post_action(&f, resume.to_string()).await;
    assert_eq!(status, StatusCode::OK, "恢复必须受理：{status}: {text}");
    assert_eq!(
        json(&text).get("state").and_then(Value::as_str),
        Some("settled")
    );
    assert_eq!(
        product_outbox(&f)
            .await
            .get("paused")
            .and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(
        f.service.writes(),
        0,
        "恢复本身不得派发或写原生服务；paths={:?}",
        f.service.paths()
    );

    start_opencode_outbox(&f.state, f.listener_token);
    let confirmed = wait_action_state(
        &f.app,
        "act_5a_resume_send",
        "confirmed",
        Duration::from_secs(15),
    )
    .await;
    assert_eq!(
        confirmed.get("nativeId").and_then(Value::as_str),
        Some("msg_act_5a_resume_send")
    );
    assert_eq!(f.service.prompt_posts(), 1, "恢复后只允许一次 prompt");
    let bodies = f.service.prompt_bodies();
    assert_eq!(bodies.len(), 1);
    assert_eq!(
        bodies[0].get("id").and_then(Value::as_str),
        Some("msg_act_5a_resume_send")
    );
    assert_eq!(
        bodies[0].get("text").and_then(Value::as_str),
        Some("恢复后派发 B")
    );
    assert!(
        !bodies
            .iter()
            .any(|body| body.get("text").and_then(Value::as_str) == Some("本地排队 A")),
        "已撤回项绝不出网"
    );
    assert_eq!(f.service.writes(), 1);
}

/// 过期修订恢复：CAS 未命中不得无条件解除暂停（旧实现的两处兜底回归）。
#[tokio::test]
async fn winclose_task_5a_stale_resume_revision_keeps_outbox_paused_without_write() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let sid = f.session_id.clone();
    let token = f.binding_token.clone();

    let revision = product_outbox(&f).await["revision"]
        .as_u64()
        .expect("初始 revision");
    let pause = json!({
        "actionId": "act_5a_stale_pause", "sessionId": sid, "bindingToken": token,
        "operation": {"kind": "set_outbox_paused", "paused": true, "expectedRevision": revision}
    });
    let (status, text) = post_action(&f, pause.to_string()).await;
    assert_eq!(status, StatusCode::OK, "暂停必须受理：{status}: {text}");

    let (status, text) = post_action(
        &f,
        send_body(&sid, &token, "act_5a_stale_queued", "暂停中的新消息"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "暂停时入队必须受理：{text}");

    let actual = product_outbox(&f).await["revision"]
        .as_u64()
        .expect("产品读回 revision");
    let stale = actual.saturating_sub(1);
    let resume = json!({
        "actionId": "act_5a_stale_resume", "sessionId": sid, "bindingToken": token,
        "operation": {"kind": "set_outbox_paused", "paused": false, "expectedRevision": stale}
    });
    let (status, text) = post_action(&f, resume.to_string()).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "CAS 未命中仍须返回受控动作视图：{text}"
    );
    assert_ne!(
        json(&text).get("state").and_then(Value::as_str),
        Some("settled"),
        "过期修订不得宣称恢复生效：{text}"
    );
    assert_eq!(
        product_outbox(&f)
            .await
            .get("paused")
            .and_then(Value::as_bool),
        Some(true),
        "CAS 未命中不得解除暂停"
    );
    assert_eq!(f.service.writes(), 0, "恢复失败不得产生任何业务写");

    let retry = json!({
        "actionId": "act_5a_stale_retry", "sessionId": sid, "bindingToken": token,
        "operation": {"kind": "set_outbox_paused", "paused": false, "expectedRevision": actual}
    });
    let (status, text) = post_action(&f, retry.to_string()).await;
    assert_eq!(status, StatusCode::OK, "按产品读回修订重试必须受理：{text}");
    assert_eq!(
        json(&text).get("state").and_then(Value::as_str),
        Some("settled")
    );
    assert_eq!(
        product_outbox(&f)
            .await
            .get("paused")
            .and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(f.service.writes(), 0, "恢复本身仍不得派发");
}

// ============================================================
// 2026-12-03 冷启动认证/恢复（recover_once / 事务内恢复）
//
// 生产语义：`NativeActionStore::new` 不再在构造时隐式写库；真正拥有写权的
// 两个入口（生产 worker 的 Start 分支、已认证本地新写）才做一次恢复。恢复
// 必须（a）在认证之后、（b）与业务事务同提交/同回滚、（c）同 epoch 只生效
// 一次；既有同 ID 只读回执不得顺带恢复，也不得落 timing。
// ============================================================

/// 通过真实产品入口建立一条 queued Send：同时登记 Windows 凭据/scope 与动作行。
/// 队列 target 在夹具内暂停 ⇒ 零业务写，只留下可被恢复的持久态。
async fn cold_start_seed_queued_send(f: &FirstSendFixture, action_id: &str) {
    fixture_set_outbox_target_paused(f, true);
    let (status, text) = post_action(
        f,
        send_body(&f.session_id, &f.binding_token, action_id, "冷启动恢复夹具"),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "冷启动夹具入队失败：{status}: {text}"
    );
    assert_eq!(
        json(&text).get("state").and_then(Value::as_str),
        Some("queued"),
        "夹具必须先得到 queued 行：{text}"
    );
    assert_eq!(f.service.prompt_posts(), 0, "夹具入队不得派发");
    assert_eq!(f.service.writes(), 0, "夹具入队不得业务写");
}

/// 把一条已 queued 的真实 Send 改成「上一次进程留下的在飞行动」。
fn cold_start_mark_dispatching(f: &FirstSendFixture, action_id: &str, epoch: &str) {
    f.state.store.with(|conn| {
        let changed = conn
            .execute(
                "UPDATE opencode_native_actions SET state='dispatching', \
                 dispatch_epoch=?2, reason_code=NULL \
                 WHERE action_id=?1 AND state='queued'",
                rusqlite::params![action_id, epoch],
            )
            .expect("写入冷启动在飞行失败");
        assert_eq!(changed, 1, "夹具必须恰好改写一条 queued 行为 dispatching");
    });
}

/// 动作行身份快照：state / dispatch_epoch / reason_code / updated_at。
fn cold_start_action_snapshot(
    f: &FirstSendFixture,
    action_id: &str,
) -> (String, Option<String>, Option<String>, i64) {
    f.state.store.with(|conn| {
        conn.query_row(
            "SELECT state,dispatch_epoch,reason_code,updated_at \
             FROM opencode_native_actions WHERE action_id=?1",
            [action_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .expect("读取动作行快照失败")
    })
}

/// 动作所属 Windows scope 的 (revision, paused)。
fn cold_start_scope_snapshot(f: &FirstSendFixture, action_id: &str) -> (i64, bool) {
    f.state.store.with(|conn| {
        conn.query_row(
            "SELECT s.revision,s.paused FROM opencode_windows_queue_scopes s \
             JOIN opencode_windows_queue_actions x ON x.scope=s.scope \
             WHERE x.action_id=?1",
            [action_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("读取动作 scope 快照失败")
    })
}

fn cold_start_timing_count(f: &FirstSendFixture, action_id: &str) -> i64 {
    f.state.store.with(|conn| {
        conn.query_row(
            "SELECT COUNT(*) FROM opencode_native_action_timings WHERE action_id=?1",
            [action_id],
            |row| row.get(0),
        )
        .expect("读取 timing 行数失败")
    })
}

/// 本地暂停控制命令的 JSON（与 NativeCommand 的 serde 形状一致）。
fn cold_start_pause_body(f: &FirstSendFixture, action_id: &str, revision: i64) -> String {
    json!({
        "actionId": action_id,
        "sessionId": f.session_id,
        "bindingToken": f.binding_token,
        "operation": {
            "kind": "set_outbox_paused",
            "paused": true,
            "expectedRevision": revision,
        }
    })
    .to_string()
}

/// 读取某动作的原目标，供 NativeActionStore::reserve 播种只读回执行。
fn cold_start_target_of(f: &FirstSendFixture, action_id: &str) -> NativeTarget {
    let (service_id, runtime_pid, started_at_ms, directory, session_id) =
        f.state.store.with(|conn| {
            conn.query_row(
                "SELECT service_id,runtime_pid,runtime_started_at_ms,directory,session_id \
                 FROM opencode_native_actions WHERE action_id=?1",
                [action_id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                    ))
                },
            )
            .expect("读取原动作目标失败")
        });
    NativeTarget {
        runtime: RuntimeKey {
            service_id,
            pid: u32::try_from(runtime_pid).expect("夹具 runtime pid 必须为正"),
            started_at_ms,
        },
        session_id,
        directory: PathBuf::from(directory),
    }
}

/// 未授权/撤权：认证在恢复之前；设备不可见时不得恢复上次进程的在飞行，
/// 也不得改变 scope 或登记新动作。
#[tokio::test]
async fn winclose_cold_start_revoked_device_cannot_trigger_recovery() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let seed = "act_cold_revoked_seed";
    cold_start_seed_queued_send(&f, seed).await;
    cold_start_mark_dispatching(&f, seed, "epoch-cold-revoked");
    let action_before = cold_start_action_snapshot(&f, seed);
    let scope_before = cold_start_scope_snapshot(&f, seed);
    f.state.store.with(|conn| {
        assert_eq!(revoke_device(conn, DEVICE_ID).expect("撤权夹具失败"), 1);
    });

    let control = "act_cold_revoked_control";
    let (status, text) = post_action(&f, cold_start_pause_body(&f, control, scope_before.0)).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "撤权设备必须在 gate 前被拒绝：{status}: {text}"
    );
    assert_eq!(
        cold_start_action_snapshot(&f, seed),
        action_before,
        "撤权请求不得恢复上次进程留下的在飞行"
    );
    assert_eq!(
        cold_start_scope_snapshot(&f, seed),
        scope_before,
        "撤权请求不得改变原地 scope"
    );
    assert_eq!(
        action_row_count_for(&f, control),
        0,
        "撤权请求不得登记新动作"
    );
    assert_eq!(
        cold_start_timing_count(&f, control),
        0,
        "认证不可见不是动作链尝试，不得落 timing"
    );
    assert_eq!(f.service.writes(), 0, "撤权请求不得产生业务写");
}

/// 撤权发生在认证之后、恢复之前：本地事务内复核必须看见撤权并整体回滚，
/// 恢复与业务效果都不得提交。通过真实 `opencode_native_actions` INSERT 触发器
/// 在同一事务内撤权，不引入测试专用放行或写门旁路。
#[tokio::test]
async fn winclose_cold_start_revocation_during_recovery_tx_rolls_back() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let seed = "act_cold_tx_revoke_seed";
    cold_start_seed_queued_send(&f, seed).await;
    cold_start_mark_dispatching(&f, seed, "epoch-cold-tx-revoke");
    let action_before = cold_start_action_snapshot(&f, seed);
    let scope_before = cold_start_scope_snapshot(&f, seed);
    f.state.store.with(|conn| {
        conn.execute_batch(&format!(
            "CREATE TEMP TRIGGER cold_start_revoke_on_reserve \
             AFTER INSERT ON main.opencode_native_actions \
             BEGIN UPDATE remote_devices SET revoked=1 WHERE id='{DEVICE_ID}'; END;"
        ))
        .expect("注入事务内撤权");
    });

    let control = "act_cold_tx_revoke_control";
    let (status, text) = post_action(&f, cold_start_pause_body(&f, control, scope_before.0)).await;
    assert!(
        !status.is_success(),
        "事务内撤权必须受控拒绝：{status}: {text}"
    );
    assert!(
        text.contains("OC_BINDING_STALE"),
        "必须返回绑定/授权失效而不是成功：{text}"
    );
    assert_eq!(
        cold_start_action_snapshot(&f, seed),
        action_before,
        "撤权后恢复不得提交"
    );
    assert_eq!(
        cold_start_scope_snapshot(&f, seed),
        scope_before,
        "撤权后业务效果不得提交"
    );
    assert_eq!(
        action_row_count_for(&f, control),
        0,
        "撤权后不得留下新动作行"
    );
    assert_eq!(f.service.writes(), 0, "事务内撤权不得产生业务写");

    f.state.store.with(|conn| {
        conn.execute_batch("DROP TRIGGER temp.cold_start_revoke_on_reserve;")
            .expect("移除事务内撤权注入");
    });
}

/// 数据库读失败：本地认证/恢复事务拿不到凭据时必须整体回滚，不得把
/// 「读失败」当成「无凭据」而跳过认证，也不得顺手恢复旧在飞行。
#[tokio::test]
async fn winclose_cold_start_db_read_failure_does_not_recover_or_write() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let seed = "act_cold_db_failure_seed";
    cold_start_seed_queued_send(&f, seed).await;
    cold_start_mark_dispatching(&f, seed, "epoch-cold-db-failure");
    let action_before = cold_start_action_snapshot(&f, seed);
    let scope_before = cold_start_scope_snapshot(&f, seed);
    f.state.store.with(|conn| {
        conn.execute_batch("DROP TABLE opencode_windows_queue_credentials;")
            .expect("注入凭据表读取失败");
    });

    let control = "act_cold_db_failure_control";
    let (status, text) = post_action(&f, cold_start_pause_body(&f, control, scope_before.0)).await;
    assert!(
        !status.is_success(),
        "数据库读失败必须受控拒绝：{status}: {text}"
    );
    assert!(
        text.contains("OC_STORE_FAILED"),
        "必须显式报告存储失败：{text}"
    );
    assert_eq!(
        cold_start_action_snapshot(&f, seed),
        action_before,
        "读失败不得恢复上次进程留下的在飞行"
    );
    assert_eq!(
        cold_start_scope_snapshot(&f, seed),
        scope_before,
        "读失败不得改变原地 scope"
    );
    assert_eq!(action_row_count_for(&f, control), 0, "读失败不得登记新动作");
    assert_eq!(f.service.writes(), 0, "读失败不得产生业务写");
}

/// 同 ID 只读回执：既有终态行在任何计时器/恢复之前原样回显；不得顺带
/// 恢复别的在飞行，也不得落 timing。
#[tokio::test]
async fn winclose_cold_start_same_id_readonly_receipt_skips_recovery_and_timing() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let seed = "act_cold_readonly_seed";
    cold_start_seed_queued_send(&f, seed).await;
    cold_start_mark_dispatching(&f, seed, "epoch-cold-readonly");
    let scope_before = cold_start_scope_snapshot(&f, seed);
    let revision = scope_before.0;
    let receipt = "act_cold_readonly_receipt";
    let command = NativeCommand {
        action_id: receipt.to_string(),
        session_id: f.session_id.clone(),
        binding_token: f.binding_token.clone(),
        operation: NativeOperation::SetOutboxPaused(OutboxPausePayload {
            paused: true,
            expected_revision: u64::try_from(revision).expect("scope revision 必须非负"),
        }),
    };
    let target = cold_start_target_of(&f, seed);
    let seeder =
        NativeActionStore::open_without_recovery(f.store.clone(), "epoch-readonly-fixture");
    assert!(
        matches!(
            seeder
                .reserve(DEVICE_ID, &target, &command)
                .expect("播种只读回执行失败"),
            ReserveOutcome::New
        ),
        "只读回执夹具必须登记一条新动作行"
    );
    f.state.store.with(|conn| {
        assert_eq!(
            conn.execute(
                "UPDATE opencode_native_actions SET state='settled', \
                 reason_code='fixture_readonly_receipt' WHERE action_id=?1",
                [receipt],
            )
            .expect("把回执行改成终态失败"),
            1
        );
    });
    let receipt_before = cold_start_action_snapshot(&f, receipt);
    let seed_before = cold_start_action_snapshot(&f, seed);

    let (status, text) = post_action(&f, cold_start_pause_body(&f, receipt, revision)).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "同 ID 只读回执必须原样返回：{status}: {text}"
    );
    let view = json(&text);
    assert_eq!(view.get("state").and_then(Value::as_str), Some("settled"));
    assert_eq!(
        view.get("reasonCode").and_then(Value::as_str),
        Some("fixture_readonly_receipt")
    );
    assert_eq!(
        cold_start_action_snapshot(&f, receipt),
        receipt_before,
        "只读回执不得改写既有行"
    );
    assert_eq!(
        cold_start_action_snapshot(&f, seed),
        seed_before,
        "只读回执不得顺带恢复旧在飞行"
    );
    assert_eq!(
        cold_start_scope_snapshot(&f, seed),
        scope_before,
        "只读回执不得改变 scope"
    );
    assert_eq!(
        cold_start_timing_count(&f, receipt),
        0,
        "同 ID 只读回执不得落 timing"
    );
    assert_eq!(f.service.writes(), 0, "同 ID 只读回执不得产生业务写");
}

/// 认证新动作的恢复与业务事务同提交/回滚：业务结算失败时恢复必须一并
/// 回滚；移除故障后同 ID 重试，恢复与暂停业务一起提交且只推进一次修订。
#[tokio::test]
async fn winclose_cold_start_recovery_rolls_back_with_business_tx_then_commits_on_retry() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let seed = "act_cold_tx_seed";
    cold_start_seed_queued_send(&f, seed).await;
    cold_start_mark_dispatching(&f, seed, "epoch-cold-tx");
    let action_before = cold_start_action_snapshot(&f, seed);
    let scope_before = cold_start_scope_snapshot(&f, seed);
    let control = "act_cold_tx_control";
    f.state.store.with(|conn| {
        conn.execute_batch(
            "CREATE TEMP TRIGGER cold_start_fail_settle \
             BEFORE UPDATE ON main.opencode_native_actions \
             WHEN NEW.state='settled' \
             BEGIN SELECT RAISE(ABORT, 'injected cold-start settle failure'); END;",
        )
        .expect("注入结算失败");
    });

    let (status, text) = post_action(&f, cold_start_pause_body(&f, control, scope_before.0)).await;
    assert!(
        !status.is_success(),
        "结算失败必须受控拒绝：{status}: {text}"
    );
    assert!(text.contains("OC_STORE_FAILED"), "必须报告存储失败：{text}");
    assert_eq!(
        cold_start_action_snapshot(&f, seed),
        action_before,
        "恢复必须随业务事务回滚"
    );
    assert_eq!(
        cold_start_scope_snapshot(&f, seed),
        scope_before,
        "业务效果必须回滚"
    );
    assert_eq!(
        action_row_count_for(&f, control),
        0,
        "失败事务不得留下新动作行"
    );
    assert_eq!(f.service.writes(), 0, "失败事务不得产生业务写");

    f.state.store.with(|conn| {
        conn.execute_batch("DROP TRIGGER temp.cold_start_fail_settle;")
            .expect("移除结算失败注入");
    });
    let (status, text) = post_action(&f, cold_start_pause_body(&f, control, scope_before.0)).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "同一事务重试必须成功：{status}: {text}"
    );
    assert_eq!(
        json(&text).get("state").and_then(Value::as_str),
        Some("settled")
    );
    let after = cold_start_action_snapshot(&f, seed);
    assert_eq!(
        after, action_before,
        "没有旧进程死亡证据时必须保留在飞行，等待人工核对"
    );
    let scope_after = cold_start_scope_snapshot(&f, seed);
    assert_eq!(scope_after.0, scope_before.0 + 1, "暂停业务恰推进一次修订");
    assert!(scope_after.1, "暂停必须生效");
    assert_eq!(f.service.writes(), 0, "恢复提交不得产生业务写");
}

/// 并发 worker/local：缺少旧进程死亡证据时保留在飞行动作，本地控制照常结算，
/// 重复启动 worker 不得改写或重投原动作。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn winclose_cold_start_worker_and_local_same_epoch_recover_once() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let seed = "act_cold_concurrent_seed";
    cold_start_seed_queued_send(&f, seed).await;
    cold_start_mark_dispatching(&f, seed, "epoch-cold-concurrent");
    let action_before = cold_start_action_snapshot(&f, seed);
    let scope_before = cold_start_scope_snapshot(&f, seed);
    let control = "act_cold_concurrent_control";
    let body = cold_start_pause_body(&f, control, scope_before.0);

    let app = f.app.clone();
    let local = tokio::spawn(async move { post_action_app(&app, body).await });
    let state = Arc::clone(&f.state);
    let listener_token = f.listener_token;
    let worker = tokio::spawn(async move {
        start_opencode_outbox(&state, listener_token);
    });
    let (local_result, worker_result) = tokio::join!(local, worker);
    worker_result.expect("worker 启动任务不得 panic");
    let (status, text) = local_result.expect("本地控制任务不得 panic");
    assert_eq!(status, StatusCode::OK, "本地控制必须成功：{status}: {text}");
    assert_eq!(
        json(&text).get("state").and_then(Value::as_str),
        Some("settled")
    );

    let after = cold_start_action_snapshot(&f, seed);
    assert_eq!(
        after, action_before,
        "缺少死亡证据时并发启动必须保留原在飞行"
    );
    let scope_after = cold_start_scope_snapshot(&f, seed);
    assert_eq!(scope_after.0, scope_before.0 + 1, "本地业务恰推进一次修订");
    assert!(scope_after.1, "暂停必须生效");
    assert_eq!(f.service.prompt_posts(), 0, "恢复不得重放旧 Send");
    assert_eq!(f.service.writes(), 0, "恢复不得产生业务写");

    start_opencode_outbox(&f.state, f.listener_token);
    assert_eq!(
        cold_start_action_snapshot(&f, seed),
        after,
        "同 epoch 再启动不得重复恢复或重写已收敛行"
    );
}

/// 生产 worker 先于本地写启动时，缺少死亡证据的旧在飞行必须保留且不得重投；
/// 随后本地暂停只推进一次 scope 修订。
#[tokio::test]
async fn winclose_cold_start_worker_recovers_before_local_write() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let seed = "act_cold_worker_seed";
    cold_start_seed_queued_send(&f, seed).await;
    cold_start_mark_dispatching(&f, seed, "epoch-cold-worker");
    let scope_before = cold_start_scope_snapshot(&f, seed);

    start_opencode_outbox(&f.state, f.listener_token);
    let recovered = cold_start_action_snapshot(&f, seed);
    assert_eq!(recovered.0, "dispatching", "没有死亡证据时不得改写旧在飞行");
    assert_eq!(recovered.1.as_deref(), Some("epoch-cold-worker"));
    assert_eq!(recovered.2, None);
    assert_eq!(
        cold_start_scope_snapshot(&f, seed),
        scope_before,
        "worker 恢复不得改变本地业务 scope"
    );
    assert_eq!(f.service.prompt_posts(), 0, "worker 恢复不得重放旧 Send");
    assert_eq!(f.service.writes(), 0, "worker 恢复不得产生业务写");
    let recovered_snapshot = cold_start_action_snapshot(&f, seed);

    let control = "act_cold_worker_control";
    let (status, text) = post_action(&f, cold_start_pause_body(&f, control, scope_before.0)).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "worker 恢复后的本地写必须成功：{status}: {text}"
    );
    assert_eq!(
        json(&text).get("state").and_then(Value::as_str),
        Some("settled")
    );
    assert_eq!(
        cold_start_action_snapshot(&f, seed),
        recovered_snapshot,
        "本地写不得再次改写 worker 已收敛的行"
    );
    let scope_after = cold_start_scope_snapshot(&f, seed);
    assert_eq!(scope_after.0, scope_before.0 + 1, "本地业务只推进一次修订");
    assert!(scope_after.1, "暂停必须生效");
    assert_eq!(
        f.service.writes(),
        0,
        "worker 恢复后的本地业务不得产生原生写"
    );
}

/// 表单列表读失败：视图可降级保留正文，但 Send 必须在预留前拒绝——零动作行、
/// 零业务写（旧实现整包失败，本批改为分级降级后必须显式补回写入门）。
#[tokio::test]
async fn winclose_task_5a_forms_read_failure_blocks_send_before_any_row_or_write() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    f.service.fault_forms(PendingFault::MissingEcho);

    let (status, text) = post_action(
        &f,
        send_body(
            &f.session_id,
            &f.binding_token,
            "act_5a_forms_fault",
            "不该发出",
        ),
    )
    .await;
    assert!(
        !status.is_success(),
        "待处理列表未知不得放行 Send：{status}: {text}"
    );
    assert!(
        text.contains("OC_DIRECTORY_MISMATCH"),
        "必须返回表单不可用的受控原因：{text}"
    );
    assert_eq!(f.service.prompt_posts(), 0);
    assert_eq!(
        f.service.writes(),
        0,
        "拒绝必须发生在任何业务写之前；paths={:?}",
        f.service.paths()
    );
    assert_eq!(
        action_row_count_for(&f, "act_5a_forms_fault"),
        0,
        "预留前拒绝：零动作行"
    );
}

/// 审批列表读失败同样不得被 Send 当成空表放行。
#[tokio::test]
async fn winclose_task_5a_permissions_read_failure_blocks_send_before_any_row_or_write() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    f.service.fault_permissions(PendingFault::MissingEcho);

    let (status, text) = post_action(
        &f,
        send_body(
            &f.session_id,
            &f.binding_token,
            "act_5a_perm_fault",
            "不该发出",
        ),
    )
    .await;
    assert!(
        !status.is_success(),
        "审批列表未知不得放行 Send：{status}: {text}"
    );
    assert!(
        text.contains("OC_DIRECTORY_MISMATCH"),
        "必须返回审批不可用的受控原因：{text}"
    );
    assert_eq!(f.service.prompt_posts(), 0);
    assert_eq!(f.service.writes(), 0);
    assert_eq!(
        action_row_count_for(&f, "act_5a_perm_fault"),
        0,
        "预留前拒绝：零动作行"
    );
}

// ============================================================
// Task 5a：离线换窗与 reserve 后最终 pending 复核
// ============================================================

/// 未知凭据不能借离线控制建立动作或修改队列；不依赖任何 Send 建行。
async fn winclose_task_5a_unknown_offline_credential(operation: Value, control_id: &str) {
    let _serial = fixture_serial_guard().await;
    let mut f = start_case_with_storage(Case::RegisteredA, false, false, true).await;
    f.window.kill();
    f.service.shutdown().await;
    let f = f.restart_router_disk().await;
    let snapshot = || {
        f.store.with(|conn| {
            conn.query_row(
                "SELECT (SELECT COUNT(*) FROM opencode_native_actions), \
                    (SELECT COUNT(*) FROM opencode_outbox), \
                    (SELECT COUNT(*) FROM opencode_windows_queue_actions), \
                    (SELECT COUNT(*) FROM opencode_windows_queue_credentials), \
                    (SELECT COUNT(*) FROM opencode_windows_queue_scopes), \
                    (SELECT COALESCE(SUM(revision),0) FROM opencode_windows_queue_scopes), \
                    (SELECT COALESCE(SUM(paused),0) FROM opencode_windows_queue_scopes)",
                [],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, i64>(4)?,
                        r.get::<_, i64>(5)?,
                        r.get::<_, i64>(6)?,
                    ))
                },
            )
            .unwrap()
        })
    };
    let before = snapshot();
    let requests = f.service.requests();
    let writes = f.service.writes();
    let body = json!({"actionId": control_id, "sessionId": f.session_id,
        "bindingToken": "unknown-binding-for-isolated-test", "operation": operation});
    let (status, text) = post_action(&f, body.to_string()).await;
    assert!(!status.is_success(), "未知凭据必须被拒绝：{status}: {text}");
    assert_eq!(snapshot(), before, "拒绝不得改变持久队列和凭据");
    assert_eq!(action_row_count_for(&f, control_id), 0);
    assert_eq!(f.service.requests(), requests, "离线控制不得读取原生服务");
    assert_eq!(f.service.writes(), writes, "离线控制不得发业务包");
}

#[tokio::test]
async fn winclose_task_5a_offline_unknown_credential_cannot_pause() {
    winclose_task_5a_unknown_offline_credential(
        json!({"kind": "set_outbox_paused", "paused": true, "expectedRevision": 0}),
        "act_5a_unknown_pause",
    )
    .await;
}

#[tokio::test]
async fn winclose_task_5a_offline_unknown_credential_cannot_retract() {
    winclose_task_5a_unknown_offline_credential(
        json!({"kind": "retract_outbox", "targetActionId": "act_5a_missing_original"}),
        "act_5a_unknown_retract",
    )
    .await;
}

/// 通过产品路由建立待发项；仅用隔离内存账本模拟已提交的同 SID 窗口切换。
/// 换窗之后关掉合成服务，旧令牌不得控制旧项或新路由。
async fn winclose_task_5a_offline_switched_window_case(retract: bool) {
    let _serial = fixture_serial_guard().await;
    let (mut f, _) = start_boot_switch_case(false).await;
    let old_token = f.binding_token.clone();
    let pause = json!({
        "actionId": "act_5a_switch_setup_pause", "sessionId": f.session_id,
        "bindingToken": old_token,
        "operation": {"kind": "set_outbox_paused", "paused": true, "expectedRevision": 0}
    });
    let (status, text) = post_action_app(&f.app, pause.to_string()).await;
    assert_eq!(status, StatusCode::OK, "原窗口暂停必须成功：{text}");
    assert_eq!(json(&text)["state"].as_str(), Some("settled"));
    let original = "act_5a_switch_original";
    let (status, text) = post_action_app(
        &f.app,
        send_body(&f.session_id, &old_token, original, "换窗前冻结正文"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "原窗口入队必须成功：{text}");
    assert_eq!(json(&text)["state"].as_str(), Some("queued"));
    f.window.set_boot(BOOT_A_RELOADED);
    f.sources.collect(&f.home).await;
    let view = wait_view(&f.app, &f.home, &f.sources, &f.session_id).await;
    let new_token = view["bindingToken"].as_str().expect("新窗口必须发布令牌");
    assert_ne!(new_token, old_token);
    // 按完整旧窗键模拟换窗和路由版本变化。
    f._state.store.with(|conn| {
        let key: (String, i64, i64, String) = conn.query_row(
            "SELECT window_identity,window_pid,window_creation,window_boot FROM opencode_windows_window_routes WHERE session_id=?1",
            [&f.session_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        ).unwrap();
        assert_eq!(conn.execute(
            "UPDATE opencode_windows_window_routes SET window_boot=?6,route_version=route_version+1 WHERE session_id=?1 AND window_identity=?2 AND window_pid=?3 AND window_creation=?4 AND window_boot=?5",
            rusqlite::params![f.session_id, key.0, key.1, key.2, key.3, BOOT_A_RELOADED],
        ).unwrap(), 1);
    });
    let snapshot = || {
        f._state.store.with(|conn| {
        let row: (String, Option<String>, Option<String>, Option<String>, Option<String>) = conn.query_row(
            "SELECT a.state,a.reason_code,a.dispatch_epoch,a.windows_send_binding,o.command_json FROM opencode_native_actions a JOIN opencode_outbox o ON o.action_id=a.action_id WHERE a.action_id=?1",
            [original], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        ).unwrap();
        let target: (String, Option<i64>, String, i64, i64) = conn.query_row(
            "SELECT a.scope,a.route_version,s.identity_json,s.revision,s.paused FROM opencode_windows_queue_actions a JOIN opencode_windows_queue_scopes s ON s.scope=a.scope WHERE a.action_id=?1",
            [original], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        ).unwrap();
        let route: (i64, Option<String>) = conn.query_row(
            "SELECT route_version,window_boot FROM opencode_windows_window_routes WHERE session_id=?1",
            [&f.session_id], |r| Ok((r.get(0)?, r.get(1)?)),
        ).unwrap();
        (row, target, route)
    })
    };
    let before = snapshot();
    assert_eq!(before.0 .0, "queued");
    assert!(before.0 .3.is_some() && before.0 .4.is_some());
    assert_eq!(before.2 .1.as_deref(), Some(BOOT_A_RELOADED));
    let revision = before.1 .3;
    // 先完成不可变快照，再关闭真实合成窗口与服务，避免任何在线补读。
    drop(snapshot);
    f.window.kill();
    f.service.shutdown().await;
    let writes_before = f.service.writes();
    let requests_before = f.service.requests();
    let operation = if retract {
        json!({"kind": "retract_outbox", "targetActionId": original})
    } else {
        json!({"kind": "set_outbox_paused", "paused": true, "expectedRevision": revision})
    };
    let control_id = if retract {
        "act_5a_switch_retract"
    } else {
        "act_5a_switch_pause"
    };
    let body = json!({"actionId": control_id, "sessionId": f.session_id,
        "bindingToken": old_token, "operation": operation});
    let (status, text) = post_action_app(&f.app, body.to_string()).await;
    assert!(
        !status.is_success() || json(&text)["state"].as_str() != Some("settled"),
        "旧窗口离线控制不得成功：{status}: {text}"
    );
    let after = f._state.store.with(|conn| {
        let row: (String, Option<String>, Option<String>, Option<String>, Option<String>) = conn.query_row(
            "SELECT a.state,a.reason_code,a.dispatch_epoch,a.windows_send_binding,o.command_json FROM opencode_native_actions a JOIN opencode_outbox o ON o.action_id=a.action_id WHERE a.action_id=?1",
            [original], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        ).unwrap();
        let target: (String, Option<i64>, String, i64, i64) = conn.query_row(
            "SELECT a.scope,a.route_version,s.identity_json,s.revision,s.paused FROM opencode_windows_queue_actions a JOIN opencode_windows_queue_scopes s ON s.scope=a.scope WHERE a.action_id=?1",
            [original], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        ).unwrap();
        let route: (i64, Option<String>) = conn.query_row(
            "SELECT route_version,window_boot FROM opencode_windows_window_routes WHERE session_id=?1",
            [&f.session_id], |r| Ok((r.get(0)?, r.get(1)?)),
        ).unwrap();
        let claims: i64 = conn.query_row(
            "SELECT COUNT(*) FROM opencode_native_actions WHERE action_id=?1 AND dispatch_epoch IS NOT NULL",
            [control_id], |r| r.get(0),
        ).unwrap();
        ((row, target, route), claims)
    });
    assert_eq!(after.0, before, "旧项、冻结载荷、暂停修订与新路由必须不变");
    assert_eq!(after.1, 0, "旧控制不得 claim");
    assert_eq!(
        f.service.requests(),
        requests_before,
        "离线控制不得读取原生服务"
    );
    assert_eq!(f.service.writes(), writes_before, "离线控制不得发业务包");
}

#[tokio::test]
async fn winclose_task_5a_offline_old_window_cannot_retract_after_same_sid_switch() {
    winclose_task_5a_offline_switched_window_case(true).await;
}

#[tokio::test]
async fn winclose_task_5a_offline_old_window_cannot_pause_after_same_sid_switch() {
    winclose_task_5a_offline_switched_window_case(false).await;
}

/// 从动作关联的 Windows 作用域读取身份与暂停修订，不从 SID/目录猜测范围。
fn winclose_task_5a_scope_snapshot(
    store: &DeviceStore,
    action_id: &str,
) -> (String, Option<i64>, String, i64, i64) {
    store.with(|conn| conn.query_row(
        "SELECT a.scope,a.route_version,s.identity_json,s.revision,s.paused FROM opencode_windows_queue_actions a JOIN opencode_windows_queue_scopes s ON s.scope=a.scope WHERE a.action_id=?1",
        [action_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
    ).expect("原动作必须关联持久 Windows scope"))
}

#[tokio::test]
async fn winclose_task_5a_offline_owner_with_cached_binding_retracts_without_service_io() {
    let _serial = fixture_serial_guard().await;
    let mut f = start_case(Case::RegisteredA).await;
    isolation_pause(&f).await;
    let id = "act_5a_offline_valid_original";
    let (status, text) = post_action(
        &f,
        send_body(&f.session_id, &f.binding_token, id, "离线撤回"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "入队失败：{text}");
    assert_eq!(json(&text)["state"].as_str(), Some("queued"));
    f.window.kill();
    f.service.shutdown().await;
    let requests = f.service.requests();
    let writes = f.service.writes();
    let body = json!({"actionId": "act_5a_offline_valid_retract", "sessionId": f.session_id,
        "bindingToken": f.binding_token, "operation": {"kind": "retract_outbox", "targetActionId": id}});
    let (status, text) = post_action(&f, body.to_string()).await;
    assert_eq!(status, StatusCode::OK, "原窗口离线撤回必须成功：{text}");
    assert_eq!(json(&text)["state"].as_str(), Some("settled"));
    assert_eq!(action_ledger_row(&f, id).6, "not_sent");
    assert_eq!(isolation_payload(&f, id), None);
    assert_eq!(f.service.requests(), requests);
    assert_eq!(f.service.writes(), writes);
}

#[tokio::test]
async fn winclose_task_5a_offline_original_token_retracts_after_disk_reopen() {
    use sha2::{Digest as _, Sha256};
    let _serial = fixture_serial_guard().await;
    let mut f = start_case_with_storage(Case::RegisteredA, false, false, true).await;
    isolation_pause(&f).await;
    let id = "act_5a_disk_original";
    let token = f.binding_token.clone();
    let (status, text) = post_action(
        &f,
        send_body(&f.session_id, &token, id, "磁盘恢复的待发正文"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "入队失败：{text}");
    assert_eq!(json(&text)["state"].as_str(), Some("queued"));
    let before = action_ledger_row(&f, id);
    let binding = frozen_binding(&f, id);
    let payload = isolation_payload(&f, id);
    assert!(binding.is_some() && payload.is_some());
    let scope = winclose_task_5a_scope_snapshot(&f.store, id);
    let digest: String = Sha256::digest(token.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let credential: (String, Option<i64>) = f.store.with(|conn| conn.query_row(
        "SELECT scope,route_version FROM opencode_windows_queue_credentials WHERE device_id=?1 AND session_id=?2 AND token_digest=?3",
        rusqlite::params![DEVICE_ID, f.session_id, digest], |r| Ok((r.get(0)?, r.get(1)?)),
    ).expect("原 token 必须具有设备与 SID 作用域的持久凭据"));
    assert_eq!((&credential.0, credential.1), (&scope.0, scope.1));
    f.window.kill();
    f.service.shutdown().await;
    // 新连接从隔离磁盘打开，且不先拉 view，不能靠内存来源槽恢复。
    let f = f.restart_router_disk().await;
    assert_eq!(action_ledger_row(&f, id), before);
    assert_eq!(frozen_binding(&f, id), binding);
    assert_eq!(isolation_payload(&f, id), payload);
    assert_eq!(winclose_task_5a_scope_snapshot(&f.store, id), scope);
    let requests = f.service.requests();
    let writes = f.service.writes();
    let body = json!({"actionId": "act_5a_disk_retract", "sessionId": f.session_id,
        "bindingToken": token, "operation": {"kind": "retract_outbox", "targetActionId": id}});
    let (status, text) = post_action(&f, body.to_string()).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "原 token 离线冷恢复撤回应成功：{text}"
    );
    assert_eq!(json(&text)["state"].as_str(), Some("settled"));
    assert_eq!(action_ledger_row(&f, id).6, "not_sent");
    assert_eq!(isolation_payload(&f, id), None);
    let after = winclose_task_5a_scope_snapshot(&f.store, id);
    assert_eq!(
        (&after.0, after.1, &after.2, after.4),
        (&scope.0, scope.1, &scope.2, scope.4)
    );
    assert!(after.3 > scope.3, "撤回必须推进原 scope 修订");
    assert_eq!(f.service.requests(), requests, "冷恢复不得读原生服务");
    assert_eq!(f.service.writes(), writes, "冷恢复不得发业务包");
}

#[tokio::test]
async fn winclose_task_5a_offline_cold_cache_unknown_binding_cannot_retract() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    isolation_pause(&f).await;
    let id = "act_5a_cold_original";
    let (status, text) = post_action(
        &f,
        send_body(&f.session_id, &f.binding_token, id, "缓存缺失原文"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "入队失败：{text}");
    assert_eq!(json(&text)["state"].as_str(), Some("queued"));
    let before = action_ledger_row(&f, id);
    let payload = isolation_payload(&f, id);
    let binding = frozen_binding(&f, id);
    let target_before: (i64, i64) = f.store.with(|conn| conn.query_row(
        "SELECT s.revision,s.paused FROM opencode_windows_queue_actions a JOIN opencode_windows_queue_scopes s ON s.scope=a.scope WHERE a.action_id=?1",
        [id], |r| Ok((r.get(0)?, r.get(1)?)),
    ).unwrap());
    let mut f = f.restart_router().await;
    f.window.kill();
    f.service.shutdown().await;
    let requests = f.service.requests();
    let writes = f.service.writes();
    let body = json!({"actionId": "act_5a_cold_retract", "sessionId": f.session_id,
        "bindingToken": "unknown-binding-for-isolated-test", "operation": {"kind": "retract_outbox", "targetActionId": id}});
    let (status, text) = post_action(&f, body.to_string()).await;
    assert!(
        !status.is_success() || json(&text)["state"].as_str() != Some("settled"),
        "未知令牌不得按账本原行兜底撤回：{status}: {text}"
    );
    assert_eq!(action_ledger_row(&f, id), before);
    assert_eq!(isolation_payload(&f, id), payload);
    assert_eq!(frozen_binding(&f, id), binding);
    let target_after: (i64, i64) = f.store.with(|conn| conn.query_row(
        "SELECT s.revision,s.paused FROM opencode_windows_queue_actions a JOIN opencode_windows_queue_scopes s ON s.scope=a.scope WHERE a.action_id=?1",
        [id], |r| Ok((r.get(0)?, r.get(1)?)),
    ).unwrap());
    assert_eq!(target_after, target_before);
    let claimed: i64 = f.store.with(|conn| conn.query_row(
        "SELECT COUNT(*) FROM opencode_native_actions WHERE action_id=?1 AND dispatch_epoch IS NOT NULL",
        ["act_5a_cold_retract"], |r| r.get(0),
    ).unwrap());
    assert_eq!(claimed, 0);
    assert_eq!(f.service.requests(), requests);
    assert_eq!(f.service.writes(), writes);
}

#[tokio::test]
async fn winclose_task_5a_rebind_pending_failure_after_reserve_preserves_original() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    f.state
        .opencode_native
        .set_windows_local_queue_evidence_for_tests_forms(
            f.window.pid(),
            std::process::id(),
            false,
            &["rebind"],
        );
    isolation_pause(&f).await;
    let original = "act_5a_rebind_source";
    let replacement = "act_5a_rebind_replacement";
    let (status, text) = post_action(
        &f,
        send_body(
            &f.session_id,
            &f.binding_token,
            original,
            "重绑定前冻结正文",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "原项入队失败：{text}");
    assert_eq!(json(&text)["state"].as_str(), Some("queued"));
    let token = f.binding_token.as_str();
    let before = action_ledger_row(&f, original);
    let binding = frozen_binding(&f, original);
    let payload = isolation_payload(&f, original);
    let scope = winclose_task_5a_scope_snapshot(&f.store, original);
    let original_details: (Option<String>, Option<String>, i64) = f.store.with(|conn| conn.query_row(
        "SELECT reason_code,dispatch_epoch,updated_at FROM opencode_native_actions WHERE action_id=?1",
        [original], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    ).unwrap());
    assert!(binding.is_some() && payload.is_some());
    let hold = f
        .state
        .opencode_native
        .arm_dispatch_final_pending_hold_for_tests();
    let body = json!({"actionId": replacement, "sessionId": f.session_id,
        "bindingToken": token, "operation": {"kind": "rebind_outbox", "targetActionId": original}});
    let app = f.app.clone();
    let mut post = tokio::spawn(async move { post_action_app(&app, body.to_string()).await });
    tokio::select! {
        _ = hold.started.notified() => {},
        result = &mut post => {
            let (status, text) = result.expect("重绑 Router 请求不得 panic");
            panic!("重绑未到达 reserve 后同步闸：{status}: {text}");
        },
        _ = tokio::time::sleep(Duration::from_secs(10)) => {
            post.abort();
            panic!("重绑未到达 reserve 后同步闸");
        }
    }
    let reserved: (String, Option<String>) = f.store.with(|conn| {
        conn.query_row(
            "SELECT state,dispatch_epoch FROM opencode_native_actions WHERE action_id=?1",
            [replacement],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .expect("重绑到闸前必须先 reserve")
    });
    assert_eq!(reserved, ("not_sent".to_string(), None));
    let replacement_reason_before: Option<String> = f.store.with(|conn| {
        conn.query_row(
            "SELECT reason_code FROM opencode_native_actions WHERE action_id=?1",
            [replacement],
            |r| r.get(0),
        )
        .unwrap()
    });
    let uris_before = f.service.state.pending_uris.lock().unwrap().clone();
    let scoped = uris_before
        .iter()
        .rev()
        .find(|uri| uri.split('?').next() == Some("/api/form"))
        .expect("重绑 reserve 前必须读取原服务表单")
        .clone();
    let query = scoped.split_once('?').expect("表单读取必须有目录范围").1;
    assert!(url::form_urlencoded::parse(query.as_bytes())
        .any(|(key, value)| key == "location[directory]" && value == f.directory.as_str()));
    f.service.fault_forms(PendingFault::MissingEcho);
    let faults = f
        .service
        .state
        .pending_fault_responses
        .load(Ordering::SeqCst);
    let writes = f.service.writes();
    hold.release.notify_one();
    let (status, text) = post.await.expect("重绑 Router 请求不得 panic");
    let uris_after = f.service.state.pending_uris.lock().unwrap().clone();
    assert!(
        uris_after[uris_before.len()..]
            .iter()
            .any(|uri| uri == &scoped),
        "重绑最终阶段必须重读原服务的同目录表单"
    );
    assert!(
        f.service
            .state
            .pending_fault_responses
            .load(Ordering::SeqCst)
            > faults
    );
    assert!(
        !status.is_success() || json(&text)["state"].as_str() == Some("not_sent"),
        "未知 pending 不得完成重绑：{status}: {text}"
    );
    assert_eq!(action_ledger_row(&f, original), before);
    assert_eq!(frozen_binding(&f, original), binding);
    assert_eq!(isolation_payload(&f, original), payload);
    let scope_after = winclose_task_5a_scope_snapshot(&f.store, original);
    assert_eq!(
        (
            &scope_after.0,
            &scope_after.1,
            &scope_after.2,
            &scope_after.4
        ),
        (&scope.0, &scope.1, &scope.2, &scope.4),
        "原项作用域锚点及暂停状态不得改变"
    );
    assert_eq!(
        scope_after.3,
        scope.3 + 1,
        "新重绑动作的结果变化恰推进一次共享作用域修订"
    );
    assert_eq!(
        winclose_task_5a_scope_snapshot(&f.store, replacement),
        scope_after,
        "新动作必须属于同一作用域及修订"
    );
    let after_details: (Option<String>, Option<String>, i64) = f.store.with(|conn| conn.query_row(
        "SELECT reason_code,dispatch_epoch,updated_at FROM opencode_native_actions WHERE action_id=?1",
        [original], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    ).unwrap());
    assert_eq!(
        after_details, original_details,
        "原项状态和时间戳均不得变化"
    );
    let (state, epoch, queued): (String, Option<String>, i64) = f.store.with(|conn| {
        let (state, epoch) = conn
            .query_row(
                "SELECT state,dispatch_epoch FROM opencode_native_actions WHERE action_id=?1",
                [replacement],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        let queued = conn
            .query_row(
                "SELECT COUNT(*) FROM opencode_outbox WHERE action_id=?1",
                [replacement],
                |r| r.get(0),
            )
            .unwrap();
        (state, epoch, queued)
    });
    assert_eq!(state, "not_sent");
    assert_eq!(epoch, None);
    assert_eq!(queued, 0);
    let replacement_reason_after: Option<String> = f.store.with(|conn| {
        conn.query_row(
            "SELECT reason_code FROM opencode_native_actions WHERE action_id=?1",
            [replacement],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_ne!(
        replacement_reason_after, replacement_reason_before,
        "新动作结果原因变化触发作用域修订"
    );
    assert_eq!(f.service.writes(), writes, "失败重绑不得发业务包");
}

async fn winclose_task_5a_post_reserve_pending_case(fault: Option<PendingKind>) {
    let _serial = fixture_serial_guard().await;
    let (f, _) = start_boot_switch_case(false).await;
    let hold = f
        ._state
        .opencode_native
        .arm_dispatch_final_pending_hold_for_tests();
    let id = match fault {
        Some(PendingKind::Forms) => "act_5a_post_reserve_forms",
        Some(PendingKind::Permissions) => "act_5a_post_reserve_permissions",
        None => "act_5a_post_reserve_healthy",
    };
    let body = send_body(&f.session_id, &f.binding_token, id, "最终复核消息");
    let app = f.app.clone();
    let mut post = tokio::spawn(async move { post_action_app(&app, body).await });
    tokio::select! {
        _ = hold.started.notified() => {},
        result = &mut post => {
            let (status, text) = result.expect("Router 请求任务不得 panic");
            panic!("未到达 reserve 后同步闸：{status}: {text}");
        },
        _ = tokio::time::sleep(Duration::from_secs(10)) => {
            post.abort();
            panic!("未到达 reserve 后同步闸");
        }
    }
    let before = f._state.store.with(|conn| {
        conn.query_row(
            "SELECT state,dispatch_epoch FROM opencode_native_actions WHERE action_id=?1",
            [id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
        )
        .expect("到闸时必须已经 reserve 动作")
    });
    assert_eq!(
        before,
        ("queued".to_string(), None),
        "最终读取前发送应已入队但未 claim"
    );
    let frozen_before: String = f._state.store.with(|conn| {
        conn.query_row(
            "SELECT command_json FROM opencode_outbox WHERE action_id=?1",
            [id],
            |r| r.get(0),
        )
        .expect("最终读取前必须保留冻结载荷")
    });
    let initial_uris = f.service.state.pending_uris.lock().unwrap().clone();
    let endpoint = match fault {
        Some(PendingKind::Permissions) => "/api/permission/request",
        _ => "/api/form",
    };
    let scoped_uri = initial_uris
        .iter()
        .rev()
        .find(|uri| uri.split('?').next() == Some(endpoint))
        .expect("reserve 前必须实际读取对应 pending 列表")
        .clone();
    let query = scoped_uri
        .split_once('?')
        .expect("全局 pending 必须携带目录范围")
        .1;
    assert!(
        url::form_urlencoded::parse(query.as_bytes())
            .any(|(key, value)| { key == "location[directory]" && value == f._directory.as_str() }),
        "pending 目录必须与原窗口相同：{scoped_uri}"
    );
    let session_path = match fault {
        Some(PendingKind::Permissions) => format!("/api/session/{}/permission", f.session_id),
        _ => format!("/api/session/{}/form", f.session_id),
    };
    assert!(
        initial_uris
            .iter()
            .any(|uri| uri.split('?').next() == Some(session_path.as_str())),
        "预留前必须先读取同一 SID 的会话级 pending"
    );
    match fault {
        Some(PendingKind::Forms) => f.service.fault_forms(PendingFault::MissingEcho),
        Some(PendingKind::Permissions) => f.service.fault_permissions(PendingFault::MissingEcho),
        None => {}
    }
    let writes_before = f.service.writes();
    let prompts_before = f.service.prompt_posts();
    let faults_before = f
        .service
        .state
        .pending_fault_responses
        .load(Ordering::SeqCst);
    hold.release.notify_one();
    let (status, text) = post.await.expect("Router 请求任务不得 panic");
    let uris = f.service.state.pending_uris.lock().unwrap().clone();
    assert!(
        uris[initial_uris.len()..]
            .iter()
            .any(|uri| uri == &scoped_uri),
        "最终阶段必须向同一服务重读同目录的 pending：之前={initial_uris:?} 之后={uris:?}"
    );
    if fault.is_some() {
        assert!(
            f.service
                .state
                .pending_fault_responses
                .load(Ordering::SeqCst)
                > faults_before,
            "必须实际读取注入故障后的回执"
        );
        let (state, epoch, outbox, claims) =
            f._state.store.with(|conn| {
                let (state, epoch): (String, Option<String>) = conn.query_row(
                "SELECT state,dispatch_epoch FROM opencode_native_actions WHERE action_id=?1",
                [id], |row| Ok((row.get(0)?, row.get(1)?)),
            ).unwrap();
                let outbox: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM opencode_outbox WHERE action_id=?1",
                        [id],
                        |row| row.get(0),
                    )
                    .unwrap();
                let claims: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM opencode_native_claims WHERE action_id=?1",
                        [id],
                        |row| row.get(0),
                    )
                    .unwrap();
                (state, epoch, outbox, claims)
            });
        assert!(
            !status.is_success() || state == "queued",
            "未知 pending 不能被受理派发：{status}: {text}"
        );
        assert_eq!(state, "queued");
        assert_eq!(epoch, None, "不得取得派发 claim");
        assert_eq!(outbox, 1, "预先入队的意图必须保留");
        let frozen_after: Option<String> = f._state.store.with(|conn| {
            conn.query_row(
                "SELECT command_json FROM opencode_outbox WHERE action_id=?1",
                [id],
                |r| r.get(0),
            )
            .unwrap()
        });
        assert_eq!(frozen_after.as_deref(), Some(frozen_before.as_str()));
        assert_eq!(claims, 0);
        assert_eq!(f.service.writes(), writes_before, "不得发送业务包");
        assert_eq!(f.service.prompt_posts(), prompts_before);
    } else {
        assert_eq!(status, StatusCode::OK, "健康重读应允许发送：{text}");
        assert_eq!(f.service.prompt_posts() - prompts_before, 1);
        assert_eq!(f.service.writes() - writes_before, 1);
    }
}

#[tokio::test]
async fn winclose_task_5a_post_reserve_forms_failure_blocks_claim() {
    winclose_task_5a_post_reserve_pending_case(Some(PendingKind::Forms)).await;
}

#[tokio::test]
async fn winclose_task_5a_post_reserve_permissions_failure_blocks_claim() {
    winclose_task_5a_post_reserve_pending_case(Some(PendingKind::Permissions)).await;
}

#[tokio::test]
async fn winclose_task_5a_post_reserve_healthy_pending_allows_one_send() {
    winclose_task_5a_post_reserve_pending_case(None).await;
}

// ============================================================
// Task 4：允许一次 / 拒绝（A 形态，经产品 Router 与真实 bridge）
// ============================================================

/// 允许一次与拒绝分别只提交一次原决定。缺正式审批事件时保持 acknowledged，
/// 工具效果写入正式消息页；重复同一 actionId 不二次提交。
#[tokio::test]
async fn winclose_task_4_permission_once_and_reject_through_product_route() {
    let _serial = fixture_serial_guard().await;
    for case in [Case::RegisteredA, Case::ExplicitB1] {
        for (decision, expected_state, expected_text) in [
            ("once", "completed", "permission approved"),
            ("reject", "rejected", "permission rejected"),
        ] {
            let f = start_case(case).await;
            f.service.seed_permission(&f.session_id);
            let view = wait_view(&f.app, &f.home, &f.sources, &f.session_id).await;
            let pending = view["pending"].as_array().expect("pending 必须是数组");
            let item = pending
                .iter()
                .find(|item| item["kind"] == json!("permission"))
                .expect("视图必须发布待答审批");
            assert_eq!(item["id"], json!("permission-lane"));
            let context_token = item["context_token"]
                .as_str()
                .expect("审批必须携带上下文令牌")
                .to_string();

            let action_id = format!("act_4_{}_{decision}", case.tag());
            let body = json!({
                "actionId": action_id, "sessionId": f.session_id,
                "bindingToken": f.binding_token,
                "operation": {
                    "kind": "decide",
                    "requestId": "permission-lane",
                    "decision": decision,
                    "contextToken": context_token,
                }
            });
            let (status, text) = post_action(&f, body.to_string()).await;
            assert_eq!(
                status,
                StatusCode::OK,
                "审批必须经产品入口受理：{status}: {text}"
            );
            let result = json(&text);
            assert_eq!(
                result.get("state").and_then(Value::as_str),
                Some("acknowledged"),
                "替身只给工具文字和受理，未提供正式审批事件：{result}"
            );
            assert_eq!(result.get("nativeId").and_then(Value::as_str), None);
            let replies = f.service.permission_replies();
            assert_eq!(replies.len(), 1, "只允许一次审批提交");
            assert_eq!(replies[0]["request_id"], json!("permission-lane"));
            assert_eq!(replies[0]["body"]["decision"], json!(decision));
            assert_eq!(f.service.writes(), 1, "只允许一次业务写");
            let messages = f.service.messages();
            assert!(
                messages.iter().any(|message| {
                    message["type"] == json!("tool")
                        && message["state"] == json!(expected_state)
                        && message["text"] == json!(expected_text)
                }),
                "工具效果必须落正式记录：{messages:?}"
            );

            // 成功回执后的重复点击：只回读原动作，不得二次提交。真正丢回执另有用例。
            let (status, text) = post_action(&f, body.to_string()).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(
                json(&text).get("state").and_then(Value::as_str),
                Some("acknowledged")
            );
            assert_eq!(
                f.service.permission_replies().len(),
                1,
                "重复同一 actionId 不得二次提交"
            );
            assert_eq!(f.service.writes(), 1);
        }
    }
}

async fn p2_attachment_window(f: &FirstSendFixture) -> String {
    let body = send_body(
        &f.session_id,
        &f.binding_token,
        "act_p2_attachment_bind",
        "建立窗口路由",
    );
    let (status, text) = post_action(f, body).await;
    assert_eq!(status, StatusCode::OK, "先建立逐窗路由：{text}");
    f.store.with(|conn| {
        conn.query_row(
            "SELECT window_identity FROM opencode_windows_window_routes WHERE session_id=?1",
            [&f.session_id],
            |row| row.get::<_, String>(0),
        )
        .expect("已发送窗口必须有逐窗路由")
    })
}

async fn p2_upload(
    f: &FirstSendFixture,
    window: &str,
    name: &str,
    bytes: Vec<u8>,
) -> (StatusCode, String) {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("session_id", &f.session_id)
        .append_pair("name", name)
        .append_pair("interaction_route", "opencode_native")
        .append_pair("windowIdentity", window)
        .finish();
    let (v_status, view) = fetch_view_json(&f.app, COOKIE, &f.session_id).await;
    let cap = (v_status == StatusCode::OK)
        .then(|| view["capabilityRevision"].as_str())
        .flatten();
    let mut builder = Request::builder()
        .method("POST")
        .uri(format!("/m/api/v1/session-attachment?expected_host_id=fixture-host&agent_type=opencode&{query}"))
        .header(header::COOKIE, COOKIE)
        .header("x-opencode-expected-binding", &f.binding_token);
    if let Some(cap) = cap {
        builder = builder.header("x-opencode-capability-revision", cap);
    }
    let request = builder.body(Body::from(bytes)).unwrap();
    call(&f.app, request).await
}

/// 单文件超过 5 MiB 必须在上传入口拒绝，上传本身零会话写。
#[tokio::test]
async fn p2_attachment_upload_over_five_mib_is_rejected_without_session_write() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::ExplicitB1).await;
    let window = p2_attachment_window(&f).await;
    let writes = f.service.writes();
    let (status, text) = p2_upload(&f, &window, "large.bin", vec![7; 5 * 1024 * 1024 + 1]).await;
    assert_eq!(
        status,
        StatusCode::PAYLOAD_TOO_LARGE,
        "超限上传必须拒绝：{text}"
    );
    assert_eq!(json(&text)["error"], "too_large");
    assert_eq!(f.service.writes(), writes, "上传不得写会话");
}

/// 逐窗观察仍可见时，即使裸 SID 扫描没有会话也能上传。
#[tokio::test]
async fn p2_upload_window_observation_without_bare_session_scan_succeeds() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::ExplicitB1).await;
    let (status, text) = call(
        &f.app,
        opencode_http::req("GET", "/m/api/v1/sessions", Some(COOKIE), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let cards = json(&text);
    let window = cards["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|card| {
            card["id"] == f.session_id && card["pid"].as_u64() == Some(u64::from(f.window.pid()))
        })
        .and_then(|card| card["windowIdentity"].as_str())
        .unwrap()
        .to_string();
    f.sessions.lock().unwrap().clear();
    let bytes = b"window-only upload".to_vec();
    let (status, text) = p2_upload(&f, &window, "window-only.bin", bytes.clone()).await;
    assert_eq!(status, StatusCode::OK, "逐窗观察可见时必须上传成功：{text}");
    let object_id = json(&text)["objectId"].as_str().unwrap().to_string();
    let path: String = f.store.with(|conn| {
        conn.query_row(
            "SELECT copy_path FROM opencode_upload_objects WHERE object_id=?1",
            [&object_id],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(std::fs::read(path).unwrap(), bytes);
    assert_eq!(f.service.prompt_posts(), 0);
    let mut body = json(&send_body(
        &f.session_id,
        &f.binding_token,
        "act_p2_window_only_upload",
        "",
    ));
    body["operation"]["attachmentPaths"] = json!([object_id]);
    let (status, text) = post_action(&f, body.to_string()).await;
    assert_eq!(status, StatusCode::OK, "逐窗来源必须支持发送：{text}");
    assert_eq!(f.service.prompt_posts(), 1);
    assert_eq!(
        f.service.state.prompt_file_bytes.lock().unwrap().as_slice(),
        &[bytes]
    );
    let consumed = f.store.with(|conn| {
        conn.query_row(
            "SELECT consumed_by_action_id FROM opencode_upload_objects WHERE object_id=?1",
            [&object_id],
            |r| r.get::<_, Option<String>>(0),
        )
        .unwrap()
    });
    assert_eq!(consumed.as_deref(), Some("act_p2_window_only_upload"));
}

/// 新窗口没有路由时，纯附件首发同时认领路由并消费对象。
#[tokio::test]
async fn p2_attachment_first_send_claims_window_route_and_consumes_object() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::ExplicitB1).await;
    let (status, text) = call(
        &f.app,
        opencode_http::req("GET", "/m/api/v1/sessions", Some(COOKIE), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "看板必须可读：{text}");
    let cards = json(&text);
    let window = cards["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|card| {
            card["id"] == f.session_id && card["pid"].as_u64() == Some(u64::from(f.window.pid()))
        })
        .and_then(|card| card["windowIdentity"].as_str())
        .expect("窗口身份")
        .to_string();
    let route_count = || {
        f.store.with(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM opencode_windows_window_routes WHERE session_id=?1",
                [&f.session_id],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
        })
    };
    assert_eq!(route_count(), 0, "首发前不得已有逐窗路由");
    let bytes = b"first attachment only\0".to_vec();
    let (status, text) = p2_upload(&f, &window, "first.bin", bytes.clone()).await;
    assert_eq!(status, StatusCode::OK, "无路由窗口应能上传：{text}");
    let object_id = json(&text)["objectId"].as_str().unwrap().to_string();
    assert_eq!(route_count(), 0, "上传不得提前认领路由");
    let mut body = json(&send_body(
        &f.session_id,
        &f.binding_token,
        "act_p2_first_attachment",
        "",
    ));
    body["operation"]["attachmentPaths"] = json!([object_id]);
    let (status, text) = post_action(&f, body.to_string()).await;
    assert_eq!(status, StatusCode::OK, "首发应成功：{text}");
    assert_eq!(route_count(), 1);
    assert_eq!(f.service.prompt_posts(), 1);
    assert_eq!(
        f.service.state.prompt_file_bytes.lock().unwrap().as_slice(),
        &[bytes]
    );
    let consumed = f.store.with(|conn| {
        conn.query_row(
            "SELECT consumed_by_action_id FROM opencode_upload_objects WHERE object_id=?1",
            [&object_id],
            |row| row.get::<_, Option<String>>(0),
        )
        .unwrap()
    });
    assert_eq!(consumed.as_deref(), Some("act_p2_first_attachment"));
}

/// 附件根目录为 junction 时拒绝上传且不留下对象或目标文件。
#[tokio::test]
async fn p2_attachment_junction_root_is_rejected_without_object_or_copy() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::ExplicitB1).await;
    let window = p2_attachment_window(&f).await;
    let root = std::path::Path::new(&f.directory).join(".tuvis-attachments");
    let external = tempfile::tempdir().unwrap();
    let output = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&root)
        .arg(external.path())
        .output()
        .expect("创建 junction");
    assert!(
        output.status.success(),
        "创建 junction 失败：{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let before = f.store.with(|conn| {
        multi_agents_manager_lib::database::dao::opencode_upload_objects::get_object(
            conn,
            "missing-fixture-object",
        )
        .unwrap();
        conn.query_row("SELECT COUNT(*) FROM opencode_upload_objects", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap()
    });
    let (status, text) = p2_upload(&f, &window, "junction.txt", b"blocked".to_vec()).await;
    assert!(
        !status.is_success(),
        "junction 上传必须拒绝：{status}: {text}"
    );
    let after = f.store.with(|conn| {
        conn.query_row("SELECT COUNT(*) FROM opencode_upload_objects", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap()
    });
    assert_eq!(after, before, "拒绝不得签发对象");
    assert_eq!(
        std::fs::read_dir(external.path()).unwrap().count(),
        0,
        "不得写入 junction 目标"
    );
    std::fs::remove_dir(&root).expect("清理 junction");
}

/// 发布前设备校验拒绝时，不得留下正式附件或暂存文件。
#[test]
fn p2_attachment_revoked_before_publish_leaves_no_copy() {
    use multi_agents_manager_lib::remote::attachments::{
        write_native_window_attachment, NativePublishRefusal, NativeWriteError,
    };
    let temp = tempfile::tempdir().unwrap();
    let project = std::fs::canonicalize(temp.path()).unwrap();
    let result =
        write_native_window_attachment(&project, "session", "revoked.txt", b"payload", &|| {
            Err(NativePublishRefusal::DeviceRevoked)
        });
    assert!(matches!(
        result,
        Err(NativeWriteError::Refused(
            NativePublishRefusal::DeviceRevoked
        ))
    ));
    let session = project.join(".tuvis-attachments").join("session");
    assert!(!session.join("revoked.txt").exists(), "不得发布正式副本");
    let staging = project.join(".tuvis-attachments").join(".staging");
    if staging.exists() {
        assert_eq!(
            std::fs::read_dir(staging).unwrap().count(),
            0,
            "不得留下暂存副本"
        );
    }
}

async fn p2_preflight_rejects_before_object_read(case: &str) {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::ExplicitB1).await;
    let (status, text) = call(
        &f.app,
        opencode_http::req("GET", "/m/api/v1/sessions", Some(COOKIE), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let cards = json(&text);
    let window = cards["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|card| {
            card["id"] == f.session_id && card["pid"].as_u64() == Some(u64::from(f.window.pid()))
        })
        .and_then(|card| card["windowIdentity"].as_str())
        .unwrap()
        .to_string();
    let count = if case == "total" { 5 } else { 1 };
    let mut ids = Vec::new();
    for index in 0..count {
        let (status, text) = p2_upload(
            &f,
            &window,
            &format!("preflight-{index}.bin"),
            b"original".to_vec(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        ids.push(json(&text)["objectId"].as_str().unwrap().to_string());
    }
    f.store.with(|conn| {
        let path: String = conn.query_row("SELECT copy_path FROM opencode_upload_objects WHERE object_id=?1", [&ids[0]], |r| r.get(0)).unwrap();
        std::fs::write(path, b"tampered").unwrap();
        match case {
            "total" => for id in &ids { conn.execute("UPDATE opencode_upload_objects SET size_bytes=?2 WHERE object_id=?1", rusqlite::params![id, 5 * 1024 * 1024]).unwrap(); },
            "window" => { conn.execute("UPDATE opencode_upload_objects SET window_identity='other-window' WHERE object_id=?1", [&ids[0]]).unwrap(); },
            "generation" => { conn.execute("UPDATE opencode_upload_objects SET service_id='old-service' WHERE object_id=?1", [&ids[0]]).unwrap(); },
            "count" => {},
            _ => unreachable!(),
        }
    });
    if case == "count" {
        ids = vec![ids[0].clone(); 11];
    }
    let action = format!("act_p2_preflight_{case}");
    let mut body = json(&send_body(&f.session_id, &f.binding_token, &action, ""));
    body["operation"]["attachmentPaths"] = json!(ids);
    let (status, text) = post_action(&f, body.to_string()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{case}: {text}");
    assert_eq!(json(&text)["reasonCode"], "OC_ATTACHMENT_REFUSED");
    assert_eq!(
        action_row_count_for(&f, &action),
        0,
        "内容被篡改但未产生证据不符墓碑，必须在读盘前拒绝"
    );
    assert_eq!(f.service.prompt_posts(), 0);
}

#[tokio::test]
async fn p2_preflight_eleven_objects_refused_before_read() {
    p2_preflight_rejects_before_object_read("count").await;
}
#[tokio::test]
async fn p2_preflight_aggregate_budget_refused_before_read() {
    p2_preflight_rejects_before_object_read("total").await;
}
#[tokio::test]
async fn p2_preflight_other_window_first_send_refused_before_read() {
    p2_preflight_rejects_before_object_read("window").await;
}
#[tokio::test]
async fn p2_preflight_old_service_first_send_refused_before_read() {
    p2_preflight_rejects_before_object_read("generation").await;
}

/// 对象签发后，纯附件发送必须把原始字节送到原服务。
#[tokio::test]
async fn p2_attachment_only_send_delivers_uploaded_bytes() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::ExplicitB1).await;
    let window = p2_attachment_window(&f).await;
    let bytes = b"attachment bytes \0 p2".to_vec();
    let writes = f.service.writes();
    let (status, text) = p2_upload(&f, &window, "sample.bin", bytes.clone()).await;
    assert_eq!(status, StatusCode::OK, "逐窗上传必须签发对象：{text}");
    let object_id = json(&text)["objectId"]
        .as_str()
        .expect("必须签发 objectId")
        .to_string();
    assert_eq!(f.service.writes(), writes, "上传不得写会话");
    let mut body = json(&send_body(
        &f.session_id,
        &f.binding_token,
        "act_p2_attachment_only",
        "",
    ));
    body["operation"]["attachmentPaths"] = json!([object_id]);
    let (status, text) = post_action(&f, body.to_string()).await;
    assert_eq!(status, StatusCode::OK, "纯附件发送必须受理：{text}");
    assert_eq!(
        json(&text)["state"],
        "confirmed",
        "R9/G1/D24：前序无未决积压且空闲时纯附件直发应立即 confirmed：{text}"
    );
    assert_eq!(f.service.writes(), writes + 1);
    assert_eq!(
        f.service.state.prompt_file_bytes.lock().unwrap().as_slice(),
        &[bytes]
    );
    let consumed = f.store.with(|conn| {
        conn.query_row(
            "SELECT consumed_by_action_id FROM opencode_upload_objects WHERE object_id=?1",
            [&object_id],
            |row| row.get::<_, Option<String>>(0),
        )
        .unwrap()
    });
    assert_eq!(
        consumed.as_deref(),
        Some("act_p2_attachment_only"),
        "对象必须在发送事务中消费"
    );
}

async fn p2_attachment_count_limit_case(count: usize, size: usize, action: &str) {
    let f = start_case(Case::ExplicitB1).await;
    let window = p2_attachment_window(&f).await;
    let writes = f.service.writes();
    let mut ids = Vec::new();
    for index in 0..count {
        let (status, text) = p2_upload(
            &f,
            &window,
            &format!("item-{index}.bin"),
            vec![index as u8; size],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "上传必须签发对象：{text}");
        ids.push(json(&text)["objectId"].as_str().unwrap().to_string());
    }
    assert_eq!(f.service.writes(), writes, "上传不得写会话");
    let mut body = json(&send_body(
        &f.session_id,
        &f.binding_token,
        action,
        "超限附件",
    ));
    body["operation"]["attachmentPaths"] = json!(ids);
    let (status, text) = post_action(&f, body.to_string()).await;
    assert!(!status.is_success(), "超限发送必须拒绝：{status}: {text}");
    let rejection = json(&text);
    let reason = rejection["reasonCode"]
        .as_str()
        .or_else(|| rejection["error"].as_str());
    assert_eq!(
        reason,
        Some("OC_ATTACHMENT_REFUSED"),
        "超限发送必须命中 OC_ATTACHMENT_REFUSED，不得被其它错误码冒充：{status}: {text}"
    );
    assert_eq!(f.service.writes(), writes, "超限发送不得产生业务写");
}

#[tokio::test]
async fn p2_attachment_eleven_files_are_rejected_without_session_write() {
    let _serial = fixture_serial_guard().await;
    p2_attachment_count_limit_case(11, 1, "act_p2_attachment_count").await;
}

#[tokio::test]
async fn p2_attachment_total_over_twenty_mib_is_rejected_without_session_write() {
    let _serial = fixture_serial_guard().await;
    p2_attachment_count_limit_case(5, 4 * 1024 * 1024 + 1, "act_p2_attachment_total").await;
}

/// 同 SID 两扇真实窗口不得跨窗消费附件，原窗消费后不能重复发送。
#[tokio::test]
async fn p2_attachment_same_session_other_window_cannot_consume_object() {
    use multi_agents_manager_lib::services::opencode_native::types::NativeOperationId;
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let identity_a = p2_attachment_window(&f).await;
    let bytes = b"cross window object".to_vec();
    let (status, text) = p2_upload(&f, &identity_a, "cross.txt", bytes.clone()).await;
    assert_eq!(status, StatusCode::OK, "A 窗必须签发对象：{text}");
    let object_id = json(&text)["objectId"].as_str().unwrap().to_string();
    let mut window_b = WindowProcess::spawn(
        fixture_executable(),
        &f.home,
        "p2-attachment-window-b",
        &f.session_id,
        &f.directory,
        ServiceTarget::Ordinary {
            endpoint: f.service.endpoint().to_string(),
        },
    )
    .await;
    window_b.wait_registration(&f.home).await;
    register_fixture_window(&mut window_b, &f.sources, None);
    let deadline = Instant::now() + Duration::from_secs(20);
    let identity_b = loop {
        f.sources.collect(&f.home).await;
        let (status, text) = call(
            &f.app,
            opencode_http::req("GET", "/m/api/v1/sessions", Some(COOKIE), None),
        )
        .await;
        if status == StatusCode::SERVICE_UNAVAILABLE
            && json(&text)["error"].as_str() == Some("board_snapshot_unavailable")
            && json(&text)["retryable"].as_bool() == Some(true)
        {
            assert!(Instant::now() < deadline, "双窗看板持续不可用：{text}");
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        }
        assert_eq!(status, StatusCode::OK, "双窗看板必须可读：{text}");
        let cards = json(&text);
        if let Some(identity) = cards["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|card| {
                card["id"] == f.session_id
                    && card["pid"].as_u64() == Some(u64::from(window_b.pid()))
            })
            .and_then(|card| card["windowIdentity"].as_str())
        {
            break identity.to_string();
        }
        assert!(Instant::now() < deadline, "窗口 B 未投影到看板：{text}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_ne!(identity_a, identity_b, "两扇真实窗口必须各有身份");
    f.state
        .opencode_native
        .set_windows_operation_evidence_for_tests(
            window_b.pid(),
            std::process::id(),
            false,
            &[NativeOperationId::Send],
        );
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("session_id", &f.session_id)
        .append_pair("windowIdentity", &identity_b)
        .finish();
    let (status, text) = call(
        &f.app,
        opencode_http::req(
            "GET",
            &format!("/m/api/v1/opencode/view?{query}"),
            Some(COOKIE),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "B 窗 view 必须可读：{text}");
    assert_eq!(json(&text)["routeReasonCode"], "OC_WINDOW_SCOPE_SHARED");
    assert_eq!(json(&text)["operationDecisions"]["send"]["allowed"], false);
    let token_b = json(&text)["bindingToken"].as_str().unwrap().to_string();
    assert_ne!(f.binding_token, token_b, "不同窗口不得共用绑定令牌");
    let writes = f.service.writes();
    let mut body = json(&send_body(
        &f.session_id,
        &token_b,
        "act_p2_cross_window_b",
        "跨窗",
    ));
    body["operation"]["attachmentPaths"] = json!([object_id]);
    let (status, text) = post_action(&f, body.to_string()).await;
    let rejection = json(&text);
    let controlled_code = ["error", "reasonCode"].iter().any(|field| {
        matches!(
            rejection[*field].as_str(),
            Some("OC_ATTACHMENT_REFUSED" | "OC_BINDING_STALE")
        )
    });
    assert!(
        status == StatusCode::CONFLICT || (status == StatusCode::BAD_REQUEST && controlled_code),
        "B 窗必须受控拒绝消费 A 窗对象：{status}: {text}"
    );
    assert_eq!(f.service.writes(), writes, "跨窗拒绝不得产生业务写");
    let consumed = || {
        f.store.with(|conn| {
            conn.query_row(
                "SELECT consumed_by_action_id FROM opencode_upload_objects WHERE object_id=?1",
                [&object_id],
                |row| row.get::<_, Option<String>>(0),
            )
            .unwrap()
        })
    };
    assert_eq!(consumed(), None, "跨窗拒绝不得消费对象");
    f.state
        .opencode_native
        .set_windows_operation_evidence_for_tests(
            f.window.pid(),
            std::process::id(),
            false,
            &[NativeOperationId::Send],
        );
    let query_a = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("session_id", &f.session_id)
        .append_pair("windowIdentity", &identity_a)
        .finish();
    let (status, text) = call(
        &f.app,
        opencode_http::req(
            "GET",
            &format!("/m/api/v1/opencode/view?{query_a}"),
            Some(COOKIE),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "A 窗 view 必须可读：{text}");
    let shared_a = json(&text);
    assert_eq!(shared_a["routeReasonCode"], "OC_WINDOW_SCOPE_SHARED");
    let mut blocked = json(&send_body(
        &f.session_id,
        &f.binding_token,
        "act_p2_shared_a",
        "原窗冲突",
    ));
    blocked["operation"]["attachmentPaths"] = json!([object_id]);
    let (status, text) = post_at_view(&f, &shared_a, blocked.to_string()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{text}");
    assert_eq!(json(&text)["reasonCode"], "OC_WINDOW_SCOPE_SHARED");
    assert_eq!(consumed(), None);
    assert_eq!(f.service.writes(), writes);
    window_b.kill();
    let view_a = queue_r2_wait_window_view(&f, &f.session_id, &identity_a).await;
    assert_eq!(f.service.writes(), writes, "退窗不补投");
    let token_a = view_a["bindingToken"].as_str().unwrap().to_string();
    let mut body = json(&send_body(
        &f.session_id,
        &token_a,
        "act_p2_cross_window_a",
        "原窗",
    ));
    body["operation"]["attachmentPaths"] = json!([object_id]);
    let (status, text) = post_at_view(&f, &view_a, body.to_string()).await;
    assert_eq!(status, StatusCode::OK, "A 窗必须能消费自己对象：{text}");
    if json(&text)["state"] == "queued" {
        assert_eq!(f.service.writes(), writes, "前序未结束前不得提前写出");
        *f.service.state.session_activity.lock().unwrap() = Some(json!({"busy": 100, "idle": 101}));
        seed_f5_assistant_reply(
            &f.service,
            "reply_p2_cross_window_bind",
            "msg_act_p2_attachment_bind",
            "stop",
            Some(110),
            false,
        );
        wait_action_state(
            &f.app,
            "act_p2_cross_window_a",
            "confirmed",
            Duration::from_secs(15),
        )
        .await;
    }
    assert_eq!(f.service.writes(), writes + 1);
    assert_eq!(
        f.service.state.prompt_file_bytes.lock().unwrap().as_slice(),
        &[bytes]
    );
    assert_eq!(consumed().as_deref(), Some("act_p2_cross_window_a"));
    let mut replay = json(&send_body(
        &f.session_id,
        &f.binding_token,
        "act_p2_cross_window_replay",
        "重用",
    ));
    replay["operation"]["attachmentPaths"] = json!([object_id]);
    let (status, text) = post_action(&f, replay.to_string()).await;
    assert!(!status.is_success(), "已消费对象不能重用：{status}: {text}");
    assert_eq!(f.service.writes(), writes + 1, "重用不得再次写出");
}

/// 上传后服务登记换代，旧对象不能被新代际发送。
#[tokio::test]
async fn p2_attachment_service_generation_change_rejects_old_object() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let window = p2_attachment_window(&f).await;
    let (status, text) = p2_upload(&f, &window, "epoch.txt", b"old epoch".to_vec()).await;
    assert_eq!(status, StatusCode::OK, "上传必须签发对象：{text}");
    let object_id = json(&text)["objectId"].as_str().unwrap().to_string();
    let writes = f.service.writes();
    write_registered_service(&f.home, "service-p2-next-generation", &f.service);
    let mut body = json(&send_body(
        &f.session_id,
        &f.binding_token,
        "act_p2_attachment_old_epoch",
        "旧对象",
    ));
    body["operation"]["attachmentPaths"] = json!([object_id]);
    let (status, text) = post_action(&f, body.to_string()).await;
    assert!(
        !status.is_success(),
        "服务换代后旧对象必须拒绝：{status}: {text}"
    );
    assert_eq!(f.service.writes(), writes, "换代后不得写旧服务");
}

/// 篡改已签发对象的字节后不得入队或重投。
#[tokio::test]
async fn p2_attachment_digest_tampering_never_enqueues_or_retries() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::ExplicitB1).await;
    let (status, text) = call(
        &f.app,
        opencode_http::req("GET", "/m/api/v1/sessions", Some(COOKIE), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "看板必须可读：{text}");
    let cards = json(&text);
    let window = cards["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|card| {
            card["id"] == f.session_id && card["pid"].as_u64() == Some(u64::from(f.window.pid()))
        })
        .and_then(|card| card["windowIdentity"].as_str())
        .expect("窗口身份")
        .to_string();
    let (status, text) = p2_upload(&f, &window, "digest.txt", b"original".to_vec()).await;
    assert_eq!(status, StatusCode::OK, "上传必须成功：{text}");
    let object_id = json(&text)["objectId"].as_str().unwrap().to_string();
    let path = f.store.with(|conn| {
        conn.query_row(
            "SELECT copy_path FROM opencode_upload_objects WHERE object_id=?1",
            [&object_id],
            |row| row.get::<_, String>(0),
        )
        .unwrap()
    });
    std::fs::write(path, b"tampered").unwrap();
    let prompts = f.service.prompt_posts();
    assert_eq!(prompts, 0, "篡改前不得有 prompt");
    let mut body = json(&send_body(
        &f.session_id,
        &f.binding_token,
        "act_p2_digest_tampered",
        "",
    ));
    body["operation"]["attachmentPaths"] = json!([object_id]);
    let mut results = Vec::new();
    for _ in 0..2 {
        let (status, text) = post_action(&f, body.to_string()).await;
        let result = json(&text);
        assert_eq!(status, StatusCode::BAD_REQUEST, "篡改附件必须拒绝：{text}");
        assert_eq!(result["error"], "OC_ATTACHMENT_REFUSED", "{text}");
        assert_eq!(result["reasonCode"], "OC_ATTACHMENT_REFUSED", "{text}");
        assert_eq!(result["actionId"], "act_p2_digest_tampered", "{text}");
        results.push(result);
        let count = f.store.with(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM opencode_outbox WHERE action_id=?1",
                ["act_p2_digest_tampered"],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
        });
        assert_eq!(count, 0, "拒绝不得入队");
        let dangerous = f.store.with(|conn| conn.query_row(
            "SELECT COUNT(*) FROM opencode_native_actions WHERE action_id=?1 AND state IN ('queued','dispatching')", ["act_p2_digest_tampered"], |row| row.get::<_, i64>(0),
        ).unwrap());
        assert_eq!(dangerous, 0, "拒绝不得保留可派发动作");
        assert_eq!(f.service.prompt_posts(), prompts, "拒绝不得派发");
        start_opencode_outbox(&f.state, f.listener_token);
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    assert_eq!(f.service.prompt_posts(), prompts, "后台 worker 不得重投");
    for result in results {
        assert_eq!(
            result["state"], "not_sent",
            "须返回未发送动作状态：{result}"
        );
    }
    let ledger = f.store.with(|conn| {
        conn.query_row(
            "SELECT state,reason_code FROM opencode_native_actions WHERE action_id=?1",
            ["act_p2_digest_tampered"],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
        )
        .unwrap()
    });
    assert_eq!(
        (ledger.0.as_str(), ledger.1.as_deref()),
        ("not_sent", Some("attachment_refused"))
    );
}

/// 上传文件被替换后，原 objectId 不能授权替换后的字节。
#[tokio::test]
async fn p2_attachment_replaced_object_is_rejected_without_session_write() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::ExplicitB1).await;
    let window = p2_attachment_window(&f).await;
    let (status, text) = p2_upload(&f, &window, "replace.txt", b"before".to_vec()).await;
    assert_eq!(status, StatusCode::OK, "上传必须签发对象：{text}");
    let uploaded = json(&text);
    let object_id = uploaded["objectId"].as_str().unwrap();
    let path = uploaded["path"].as_str().unwrap();
    std::fs::remove_file(path).expect("夹具移除原上传对象");
    std::fs::write(path, b"after!").expect("夹具在原路径放入替换对象");
    let writes = f.service.writes();
    let mut body = json(&send_body(
        &f.session_id,
        &f.binding_token,
        "act_p2_replaced_object",
        "测试",
    ));
    body["operation"]["attachmentPaths"] = json!([object_id]);
    let (status, text) = post_action(&f, body.to_string()).await;
    assert!(!status.is_success(), "替换对象必须拒绝：{status}: {text}");
    assert_eq!(f.service.writes(), writes, "拒绝不得产生会话写");
}

/// 同名不同内容各有独立对象；正文和两份附件只发送一次。
#[tokio::test]
async fn p2_attachment_same_name_distinct_bytes_and_text_are_delivered_once() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::ExplicitB1).await;
    let window = p2_attachment_window(&f).await;
    let contents = [b"first object".to_vec(), b"second object".to_vec()];
    let writes = f.service.writes();
    let mut ids = Vec::new();
    for bytes in &contents {
        let (status, text) = p2_upload(&f, &window, "same.txt", bytes.clone()).await;
        assert_eq!(status, StatusCode::OK, "上传必须签发对象：{text}");
        ids.push(json(&text)["objectId"].as_str().unwrap().to_string());
    }
    assert_ne!(ids[0], ids[1], "同名对象不得共用身份");
    let paths: Vec<String> = ids
        .iter()
        .map(|id| {
            f.store.with(|conn| {
                conn.query_row(
                    "SELECT copy_path FROM opencode_upload_objects WHERE object_id=?1",
                    [id],
                    |row| row.get(0),
                )
                .unwrap()
            })
        })
        .collect();
    assert_ne!(paths[0], paths[1], "同名上传必须有独立副本");
    assert_eq!(std::fs::read(&paths[0]).unwrap(), contents[0]);
    assert_eq!(std::fs::read(&paths[1]).unwrap(), contents[1]);
    assert_eq!(f.service.writes(), writes, "上传不得写会话");
    let mut body = json(&send_body(
        &f.session_id,
        &f.binding_token,
        "act_p2_attachment_mixed",
        "正文只出现一次",
    ));
    body["operation"]["attachmentPaths"] = json!(ids);
    let (status, text) = post_action(&f, body.to_string()).await;
    assert_eq!(status, StatusCode::OK, "混合发送必须受理：{text}");
    assert_eq!(
        json(&text)["state"],
        "confirmed",
        "R9/G1/D24：前序无未决积压且空闲时混合发送应立即 confirmed：{text}"
    );
    assert_eq!(f.service.writes(), writes + 1);
    assert_eq!(
        f.service.state.prompt_file_bytes.lock().unwrap().as_slice(),
        &contents
    );
    let prompts = f.service.prompt_bodies();
    assert_eq!(prompts.last().unwrap()["text"], "正文只出现一次");
    assert_eq!(
        prompts.last().unwrap()["files"].as_array().unwrap().len(),
        2
    );
}

/// 一组答案只提交一次，并从原表单 detail 回读正式状态。
#[tokio::test]
async fn p2_answer_group_submits_one_original_form_once() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::ExplicitB1).await;
    f.service.seed_permission(&f.session_id);
    f.service.state.form_mode.store(true, Ordering::SeqCst);
    *f.service.state.form_status.lock().unwrap() = "pending".to_string();
    let view = wait_view(&f.app, &f.home, &f.sources, &f.session_id).await;
    let item = view["pending"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["kind"] == "form")
        .expect("必须发布待答表单");
    let body = json!({
        "actionId": "act_p2_answer_group", "sessionId": f.session_id,
        "bindingToken": f.binding_token,
        "operation": {"kind": "answer", "formId": "frm-lane",
            "contextToken": item["context_token"],
            "answers": {"q0": {"kind": "text", "value": "blue"}}}
    });
    let (status, text) = post_action(&f, body.to_string()).await;
    assert_eq!(status, StatusCode::OK, "整组答案必须受理：{text}");
    assert_eq!(
        json(&text)["state"],
        "confirmed",
        "正式表单必须确认：{text}"
    );
    let replies = f.service.state.form_replies.lock().unwrap().clone();
    assert_eq!(replies.len(), 1, "整组只能提交一次");
    assert_eq!(replies[0]["form_id"], "frm-lane");
    assert_eq!(replies[0]["body"]["answer"]["q0"], "blue");
    assert_eq!(*f.service.state.form_status.lock().unwrap(), "answered");
    assert_eq!(f.service.writes(), 1);
}

/// 答题已写入但回执中断时，按原 form_id 只读核对，不重复提交。
#[tokio::test]
async fn p2_answer_lost_reply_verifies_original_form_without_resubmission() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::ExplicitB1).await;
    f.service.seed_permission(&f.session_id);
    f.service.state.form_mode.store(true, Ordering::SeqCst);
    *f.service.state.form_status.lock().unwrap() = "pending".to_string();
    let view = wait_view(&f.app, &f.home, &f.sources, &f.session_id).await;
    let item = view["pending"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["kind"] == "form")
        .unwrap();
    let body = json!({"actionId": "act_p2_answer_lost", "sessionId": f.session_id,
        "bindingToken": f.binding_token, "operation": {"kind": "answer", "formId": "frm-lane",
        "contextToken": item["context_token"], "answers": {"q0": {"kind": "text", "value": "blue"}}}});
    f.service
        .state
        .lose_next_form_reply
        .store(true, Ordering::SeqCst);
    let (status, text) = post_action(&f, body.to_string()).await;
    assert_eq!(status, StatusCode::OK, "回执中断应返回动作状态：{text}");
    assert_eq!(
        json(&text)["state"],
        "unconfirmed",
        "回执中断不得冒充成功：{text}"
    );
    assert!(!f.service.state.lose_next_form_reply.load(Ordering::SeqCst));
    assert_eq!(f.service.state.form_replies.lock().unwrap().len(), 1);
    assert_eq!(
        *f.service.state.form_status.lock().unwrap(),
        "answered",
        "原表单必须已正式定案"
    );
    let paths_before_verify = f.service.paths().len();
    let (status, text) = call(
        &f.app,
        opencode_http::req(
            "POST",
            "/m/api/v1/opencode/actions/act_p2_answer_lost/verify",
            Some(COOKIE),
            None,
        ),
    )
    .await;
    assert_eq!(
        f.service.state.form_replies.lock().unwrap().len(),
        1,
        "核对不得重复提交"
    );
    assert_eq!(f.service.writes(), 1, "核对不得产生业务写");
    assert!(
        f.service.paths()[paths_before_verify..]
            .iter()
            .any(|path| path.ends_with("/form/frm-lane")),
        "核对必须读取原 form_id 的正式 detail；新增请求：{:?}",
        &f.service.paths()[paths_before_verify..]
    );
    assert_eq!(status, StatusCode::OK, "只读核对必须成功：{text}");
    assert_eq!(
        json(&text)["state"],
        "settled",
        "正式表单已答应收敛为已定案：{text}"
    );
    let replies = f.service.state.form_replies.lock().unwrap();
    assert_eq!(replies.len(), 1, "核对不得重复提交");
    assert_eq!(replies[0]["form_id"], "frm-lane");
    assert_eq!(f.service.writes(), 1);
}

/// 桌面取消后手机只读回显正式结果，不提交原表单。
#[tokio::test]
async fn p2_answer_desktop_cancel_returns_settlement_without_submission() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::ExplicitB1).await;
    f.service.seed_permission(&f.session_id);
    f.service.state.form_mode.store(true, Ordering::SeqCst);
    *f.service.state.form_status.lock().unwrap() = "pending".to_string();
    let view = wait_view(&f.app, &f.home, &f.sources, &f.session_id).await;
    let item = view["pending"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["kind"] == "form")
        .expect("必须发布待答表单");
    let body = json!({
        "actionId": "act_p2_answer_cancelled", "sessionId": f.session_id,
        "bindingToken": f.binding_token,
        "operation": {"kind": "answer", "formId": "frm-lane",
            "contextToken": item["context_token"],
            "answers": {"q0": {"kind": "text", "value": "blue"}}}
    });
    *f.service.state.form_status.lock().unwrap() = "cancelled".to_string();
    let (status, text) = post_action(&f, body.to_string()).await;
    assert!(f.service.state.form_replies.lock().unwrap().is_empty());
    assert_eq!(f.service.writes(), 0, "桌面取消后不得提交表单");
    assert_eq!(status, StatusCode::OK, "桌面取消应回显正式状态：{text}");
    assert_eq!(json(&text)["state"], "settled", "取消应回显已定案：{text}");
}

/// 切换后由原服务创建下一回合，核对实际消息的 agent。
#[tokio::test]
async fn p2_set_agent_next_round_uses_selected_agent() {
    let _serial = fixture_serial_guard().await;
    let f = start_case_with_agent_write(Case::ExplicitB1, false, true, false, true).await;
    *f.service.state.session_activity.lock().unwrap() = Some(json!({"busy": 1, "idle": 2}));
    f.service
        .state
        .emit_agent_switch_record
        .store(true, Ordering::SeqCst);
    let body = json!({"actionId": "act_p2_set_agent", "sessionId": f.session_id,
        "bindingToken": f.binding_token, "operation": {"kind": "set_agent", "agent": "agent-b"}});
    let (status, text) = post_action(&f, body.to_string()).await;
    assert_eq!(status, StatusCode::OK, "切换请求必须受理：{text}");
    let result = json(&text);
    assert_eq!(result["state"], "settled", "切换必须有正式结算：{result}");
    assert_eq!(
        result["reasonCode"], "agent_configured",
        "新回合前仅确认模式设置已保存：{result}"
    );
    assert_eq!(f.service.writes(), 1, "仅一次 agent 切换");
    let response = reqwest::Client::new()
        .post(format!(
            "{}/api/session/{}/prompt",
            f.service.endpoint(),
            f.session_id
        ))
        .header(header::AUTHORIZATION, f.service.auth_header())
        .json(&json!({"id": "msg_p2_next_round", "text": "下一回合", "delivery": "queue"}))
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success());
    let messages = f.service.messages();
    let next = messages
        .iter()
        .find(|message| message["id"] == "msg_p2_next_round")
        .expect("原服务必须记录下一回合");
    assert_eq!(next["agent"], "agent-b", "下一回合必须实际使用目标 agent");
}

/// 上游 agent 切换返回非 2xx 时保持未知且不重发。
#[tokio::test]
async fn p2_set_agent_non_2xx_is_unconfirmed_without_retry() {
    let _serial = fixture_serial_guard().await;
    let f = start_case_with_agent_write(Case::ExplicitB1, false, true, false, true).await;
    *f.service.state.session_activity.lock().unwrap() = Some(json!({"busy": 1, "idle": 2}));
    f.service
        .state
        .fail_agent_write
        .store(true, Ordering::SeqCst);
    let body = json!({"actionId": "act_p2_agent_500", "sessionId": f.session_id,
        "bindingToken": f.binding_token, "operation": {"kind": "set_agent", "agent": "agent-b"}})
    .to_string();
    for _ in 0..2 {
        let (status, text) = post_action(&f, body.clone()).await;
        assert_eq!(status, StatusCode::OK, "返回动作状态：{text}");
        let result = json(&text);
        assert_eq!(result["state"], "unconfirmed", "{result}");
        assert_eq!(result["reasonCode"], "readback_failed", "{result}");
        assert_eq!(f.service.writes(), 1, "非 2xx 与重复请求都不得重发");
    }
}

/// 上游中断返回非 2xx 时，即使正文看似成功也不得确认或重发。
#[tokio::test]
async fn p2_stop_non_2xx_is_unconfirmed_without_retry() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::ExplicitB1).await;
    *f.service.state.session_activity.lock().unwrap() = Some(json!({"busy": 42, "idle": 41}));
    f.service.state.fail_interrupt.store(true, Ordering::SeqCst);
    let body = json!({"actionId": "act_p2_stop_500", "sessionId": f.session_id,
        "bindingToken": f.binding_token, "operation": {"kind": "stop_session"}})
    .to_string();
    for _ in 0..2 {
        let (status, text) = post_action(&f, body.clone()).await;
        assert_eq!(status, StatusCode::OK, "返回动作状态：{text}");
        let result = json(&text);
        assert_eq!(result["state"], "unconfirmed", "{result}");
        assert_eq!(result["reasonCode"], "readback_failed", "{result}");
        assert_eq!(f.service.writes(), 1, "非 2xx 与重复请求都不得重发");
    }
}

/// 已知空闲时停止在本地收敛，不向原服务发送 interrupt。
#[tokio::test]
async fn p2_stop_known_idle_settles_locally_without_interrupt() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::ExplicitB1).await;
    *f.service.state.session_activity.lock().unwrap() = Some(json!({"busy": 1, "idle": 2}));
    let body = json!({
        "actionId": "act_p2_stop_idle", "sessionId": f.session_id,
        "bindingToken": f.binding_token, "operation": {"kind": "stop_session"}
    });
    let (status, text) = post_action(&f, body.to_string()).await;
    assert_eq!(status, StatusCode::OK, "空闲停止应在本地收敛：{text}");
    let result = json(&text);
    assert_eq!(result["state"], "settled", "空闲停止必须定案：{result}");
    assert_eq!(result["reasonCode"], "already_idle");
    assert_eq!(f.service.writes(), 0, "空闲停止不得产生外部写");
    assert!(!f
        .service
        .paths()
        .iter()
        .any(|path| path.contains("/interrupt")));
}

/// 忙态停止仅中断预检到的原回合，恰好提交一次。
#[tokio::test]
async fn p2_stop_busy_interrupts_original_turn_once() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::ExplicitB1).await;
    *f.service.state.session_activity.lock().unwrap() = Some(json!({"busy": 42, "idle": 41}));
    let body = json!({
        "actionId": "act_p2_stop_busy", "sessionId": f.session_id,
        "bindingToken": f.binding_token, "operation": {"kind": "stop_session"}
    });
    let (status, text) = post_action(&f, body.to_string()).await;
    assert_eq!(status, StatusCode::OK, "忙态停止必须受理：{text}");
    let result = json(&text);
    assert_eq!(result["state"], "settled");
    assert_eq!(result["reasonCode"], "interrupted");
    assert_eq!(*f.service.state.interrupted_turns.lock().unwrap(), vec![42]);
    assert_eq!(f.service.writes(), 1, "必须恰好一次 interrupt");
}

async fn p2_stop_readback_case(label: &str, activity: Value, reason: &str) {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::ExplicitB1).await;
    *f.service.state.session_activity.lock().unwrap() = Some(json!({"busy": 42, "idle": 41}));
    *f.service.state.interrupt_readback_override.lock().unwrap() = Some(activity);
    let body = json!({"actionId": format!("act_p2_stop_{label}"), "sessionId": f.session_id,
        "bindingToken": f.binding_token, "operation": {"kind": "stop_session"}});
    let (status, text) = post_action(&f, body.to_string()).await;
    assert_eq!(status, StatusCode::OK, "{label}: {text}");
    let result = json(&text);
    assert_eq!(result["state"], "unconfirmed", "{label}: {result}");
    assert_eq!(result["reasonCode"], reason, "{label}: {result}");
    assert_eq!(f.service.writes(), 1, "{label} 不得重发");
}

#[tokio::test]
async fn p2_stop_readback_new_idle_round_is_round_changed() {
    p2_stop_readback_case(
        "replaced_idle",
        json!({"busy": 100, "idle": 101}),
        "round_changed",
    )
    .await;
}

#[tokio::test]
async fn p2_stop_readback_original_round_running_is_unconfirmed() {
    p2_stop_readback_case(
        "still_running",
        json!({"busy": 42, "idle": 41}),
        "readback_failed",
    )
    .await;
}

#[tokio::test]
async fn p2_stop_readback_unreadable_is_unconfirmed() {
    p2_stop_readback_case(
        "unreadable",
        json!({"busy": "invalid", "idle": 43}),
        "readback_failed",
    )
    .await;
}

/// 原回合预检完成后新回合开始，停止不得误中断新回合。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn p2_stop_new_turn_after_preflight_does_not_interrupt_it() {
    let _serial = fixture_serial_guard().await;
    let (f, hold) = start_case_inner(Case::ExplicitB1, false, false, false, false, true).await;
    let hold = hold.unwrap();
    struct ReleaseOnDrop(
        Arc<multi_agents_manager_lib::services::opencode_native::projection::ClaimPostCommitHold>,
    );
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            self.0.release.store(true, Ordering::SeqCst);
        }
    }
    let _release = ReleaseOnDrop(hold.clone());
    *f.service.state.session_activity.lock().unwrap() = Some(json!({"busy": 42, "idle": 41}));
    let body = json!({"actionId": "act_p2_stop_new_turn", "sessionId": f.session_id,
        "bindingToken": f.binding_token, "operation": {"kind": "stop_session"}})
    .to_string();
    let (v_status, view) = fetch_view_json(&f.app, COOKIE, &f.session_id).await;
    assert_eq!(v_status, StatusCode::OK, "{view}");
    let cap = view["capabilityRevision"]
        .as_str()
        .expect("capabilityRevision")
        .to_owned();
    let obj = view["objectRevision"]
        .as_str()
        .expect("objectRevision")
        .to_owned();
    let app = f.app.clone();
    let mut task = tokio::spawn(async move {
        call(
            &app,
            req_with_revisions(COOKIE, body, Some(&cap), Some(&obj), None),
        )
        .await
    });
    tokio::select! {
        _ = hold.started.notified() => {},
        result = &mut task => panic!("停止未到发包前同步点：{:?}", result),
        _ = tokio::time::sleep(Duration::from_secs(10)) => panic!("停止未到发包前同步点"),
    }
    *f.service.state.session_activity.lock().unwrap() = Some(json!({"busy": 100, "idle": 99}));
    hold.release.store(true, Ordering::SeqCst);
    let (status, text) = tokio::time::timeout(Duration::from_secs(20), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(status, StatusCode::OK, "回合变化必须受控返回：{text}");
    assert_eq!(
        json(&text)["state"],
        "unconfirmed",
        "旧停止不可声称成功：{text}"
    );
    assert!(
        f.service.state.interrupted_turns.lock().unwrap().is_empty(),
        "新回合不得被中断"
    );
    assert_eq!(f.service.writes(), 0, "回合已变化时不得发 interrupt");
}

/// 桌面抢先完成后，手机不得再次提交同一审批。
#[tokio::test]
async fn p2_permission_desktop_first_returns_original_settlement_without_resubmission() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::ExplicitB1).await;
    f.service.seed_permission(&f.session_id);
    let view = wait_view(&f.app, &f.home, &f.sources, &f.session_id).await;
    let item = view["pending"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["kind"] == "permission")
        .unwrap();
    let body = json!({
        "actionId": "act_p2_permission_desktop_first", "sessionId": f.session_id,
        "bindingToken": f.binding_token,
        "operation": { "kind": "decide", "requestId": "permission-lane",
            "decision": "once", "contextToken": item["context_token"] }
    });
    let desktop = reqwest::Client::new()
        .post(format!(
            "{}/api/session/{}/permission/permission-lane/reply",
            f.service.endpoint(),
            f.session_id
        ))
        .header(header::AUTHORIZATION, f.service.auth_header())
        .json(&json!({"decision": "reject"}))
        .send()
        .await
        .unwrap();
    assert_eq!(desktop.status(), StatusCode::NO_CONTENT);
    let (status, text) = post_action(&f, body.to_string()).await;
    assert_eq!(f.service.permission_replies().len(), 1, "手机不得再次定案");
    assert_eq!(
        f.service.permission_replies()[0]["body"]["decision"],
        "reject"
    );
    assert_eq!(f.service.writes(), 1, "只允许桌面提交一次");
    assert_eq!(status, StatusCode::OK, "桌面已定案应回显结果：{text}");
    assert_eq!(json(&text)["state"], "settled", "必须回显已定案：{text}");
}

/// 桌面与手机同时竞争时，原请求只能产生一份正式决定。
#[tokio::test]
async fn p2_permission_desktop_mobile_race_settles_original_request_once() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::ExplicitB1).await;
    f.service.seed_permission(&f.session_id);
    let view = wait_view(&f.app, &f.home, &f.sources, &f.session_id).await;
    let item = view["pending"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["kind"] == "permission")
        .unwrap();
    let body = json!({
        "actionId": "act_p2_permission_race", "sessionId": f.session_id,
        "bindingToken": f.binding_token,
        "operation": { "kind": "decide", "requestId": "permission-lane",
            "decision": "once", "contextToken": item["context_token"] }
    })
    .to_string();
    let client = reqwest::Client::new();
    let desktop = client
        .post(format!(
            "{}/api/session/{}/permission/permission-lane/reply",
            f.service.endpoint(),
            f.session_id
        ))
        .header(header::AUTHORIZATION, f.service.auth_header())
        .json(&json!({"decision": "reject"}));
    let ((status, text), desktop) = tokio::join!(post_action(&f, body), desktop.send());
    let desktop = desktop.unwrap();
    assert!(
        status == StatusCode::OK || status == StatusCode::CONFLICT,
        "手机竞争结果必须受控：{status}: {text}"
    );
    assert!(desktop.status() == StatusCode::NO_CONTENT || desktop.status() == StatusCode::CONFLICT);
    let replies = f.service.permission_replies();
    assert_eq!(replies.len(), 1, "两个竞争者只能定案一次：{replies:?}");
    assert_eq!(replies[0]["request_id"], "permission-lane");
    assert_eq!(
        f.service
            .messages()
            .iter()
            .filter(|item| item["id"] == "tool_permission-lane")
            .count(),
        1
    );
}

/// 审批已定案但响应体中断，verify 必须只读核对原请求，不能重投。
#[tokio::test]
async fn p2_permission_lost_reply_verifies_original_request_without_resubmission() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::ExplicitB1).await;
    f.service.seed_permission(&f.session_id);
    let view = wait_view(&f.app, &f.home, &f.sources, &f.session_id).await;
    let item = view["pending"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["kind"] == "permission")
        .unwrap();
    let body = json!({
        "actionId": "act_p2_permission_lost", "sessionId": f.session_id,
        "bindingToken": f.binding_token,
        "operation": { "kind": "decide", "requestId": "permission-lane",
            "decision": "once", "contextToken": item["context_token"] }
    });
    f.service
        .state
        .lose_next_permission_reply
        .store(true, Ordering::SeqCst);
    let (status, text) = post_action(&f, body.to_string()).await;
    assert_eq!(status, StatusCode::OK, "回执中断应返回动作状态：{text}");
    assert_eq!(
        json(&text)["state"],
        "unconfirmed",
        "损坏回执不得冒充成功：{text}"
    );
    assert!(
        !f.service
            .state
            .lose_next_permission_reply
            .load(Ordering::SeqCst),
        "故障必须实际触发"
    );
    assert_eq!(f.service.permission_replies().len(), 1);
    assert_eq!(
        f.service.permission_replies()[0]["request_id"],
        "permission-lane"
    );
    assert_eq!(
        f.service.permission_replies()[0]["body"]["decision"],
        "once"
    );
    assert_eq!(f.service.writes(), 1);
    f.service
        .state
        .permission_history_enabled
        .store(true, Ordering::SeqCst);
    let paths_before_verify = f.service.paths().len();
    let (status, text) = call(
        &f.app,
        opencode_http::req(
            "POST",
            "/m/api/v1/opencode/actions/act_p2_permission_lost/verify",
            Some(COOKIE),
            None,
        ),
    )
    .await;
    assert_eq!(f.service.permission_replies().len(), 1, "核对不得重投审批");
    assert_eq!(f.service.writes(), 1, "核对不得产生业务写");
    assert!(
        f.service.paths()[paths_before_verify..]
            .iter()
            .any(|path| path.ends_with("/permission")),
        "核对必须读取原会话审批正式记录；新增请求：{:?}",
        &f.service.paths()[paths_before_verify..]
    );
    assert_eq!(f.service.permission_replies().len(), 1, "核对不得重投审批");
    assert_eq!(f.service.writes(), 1, "核对不得产生业务写");
    assert_eq!(status, StatusCode::OK, "只读核对必须成功：{text}");
    assert_eq!(
        json(&text)["state"],
        "unconfirmed",
        "合成 pending.decision 不能代替正式决定事件：{text}"
    );
}

/// 历史未确认 always 账本通过真实 Windows 只读接口核对项目和完整资源。
#[tokio::test]
async fn windows_always_verify_requires_matching_project_and_all_resources() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::ExplicitB1).await;
    f.service.seed_permission(&f.session_id);
    let view = wait_view(&f.app, &f.home, &f.sources, &f.session_id).await;
    let item = view["pending"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["kind"] == "permission")
        .unwrap();
    let body = json!({
        "actionId": "act_a3_saved", "sessionId": f.session_id,
        "bindingToken": f.binding_token,
        "operation": { "kind": "decide", "requestId": "permission-lane",
            "decision": "once", "contextToken": item["context_token"] }
    });
    f.service
        .state
        .lose_next_permission_reply
        .store(true, Ordering::SeqCst);
    let (status, text) = post_action(&f, body.to_string()).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert_eq!(json(&text)["state"], "unconfirmed", "{text}");
    assert_eq!(f.service.writes(), 1);
    // 模拟一次已经派发的 always 历史账本：只改测试数据，不触发新的写入。
    f.state.store.with(|conn| conn.execute(
        "UPDATE opencode_native_actions SET request_key=?1, permission_rule_json=?2 WHERE action_id=?3",
        ["permission-lane|always", r#"{"action":"read","save":["*.env","*.secret"],"projectID":"project-a"}"#, "act_a3_saved"],
    )).unwrap();
    f.service.state.permission_replies.lock().unwrap()[0]["body"]["decision"] = json!("always");
    f.service
        .state
        .permission_history_enabled
        .store(true, Ordering::SeqCst);
    for (label, entries, expected) in [
        (
            "wrong project",
            json!([{ "projectID": "other", "action": "read", "resource": "*.env" }, { "projectID": "other", "action": "read", "resource": "*.secret" }]),
            "unconfirmed",
        ),
        (
            "partial patterns",
            json!([{ "projectID": "project-a", "action": "read", "resource": "*.env" }]),
            "unconfirmed",
        ),
        (
            "missing project",
            json!([{ "action": "read", "resource": "*.env" }, { "action": "read", "resource": "*.secret" }]),
            "unconfirmed",
        ),
        (
            "missing frozen project",
            json!([{ "projectID": "project-a", "action": "read", "resource": "*.env" }, { "projectID": "project-a", "action": "read", "resource": "*.secret" }]),
            "unconfirmed",
        ),
        (
            "complete patterns",
            json!([{ "projectID": "project-a", "action": "read", "resource": "*.env" }, { "projectID": "project-a", "action": "read", "resource": "*.secret" }]),
            // saved 与合成历史不能证明原请求的正式决定。
            "unconfirmed",
        ),
    ] {
        let rule = if label == "missing frozen project" {
            r#"{"action":"read","save":["*.env","*.secret"]}"#
        } else {
            r#"{"action":"read","save":["*.env","*.secret"],"projectID":"project-a"}"#
        };
        f.state
            .store
            .with(|conn| {
                conn.execute(
                    "UPDATE opencode_native_actions SET permission_rule_json=?1 WHERE action_id=?2",
                    [rule, "act_a3_saved"],
                )
            })
            .unwrap();
        *f.service.state.saved_permissions.lock().unwrap() = entries.as_array().unwrap().clone();
        let (status, text) = call(
            &f.app,
            opencode_http::req(
                "POST",
                "/m/api/v1/opencode/actions/act_a3_saved/verify",
                Some(COOKIE),
                None,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{label}: {text}");
        let result = json(&text);
        assert_eq!(result["state"], expected, "{label}: {text}");
        if expected == "unconfirmed" {
            assert_eq!(result["reasonCode"], "readback_failed", "{label}: {text}");
        }
        assert_eq!(f.service.writes(), 1, "{label}: verify must not write");
    }
}

/// 夹具未登记永久授权且缺少 saved 回读契约，必须拒绝且不产生业务写。
#[tokio::test]
async fn permission_always_without_admission_and_saved_contract_is_rejected_without_business_write()
{
    let _serial = fixture_serial_guard().await;
    for case in [Case::RegisteredA, Case::ExplicitB1] {
        let f = start_case(case).await;
        f.service.seed_permission(&f.session_id);
        let view = wait_view(&f.app, &f.home, &f.sources, &f.session_id).await;
        let counts_before = f.state.store.with(|conn| {
            conn.query_row(
                "SELECT (SELECT COUNT(*) FROM opencode_native_actions), \
             (SELECT COUNT(*) FROM opencode_action_arbitration), \
             (SELECT COUNT(*) FROM inject_queue), (SELECT COUNT(*) FROM write_audit)",
                [],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, i64>(3)?,
                    ))
                },
            )
            .unwrap()
        });
        let item = view["pending"]
            .as_array()
            .and_then(|pending| {
                pending
                    .iter()
                    .find(|item| item["kind"] == json!("permission"))
            })
            .expect("视图必须发布待答审批");
        let context_token = item["context_token"].as_str().unwrap().to_string();
        let body = json!({
            "actionId": "act_4_always", "sessionId": f.session_id,
            "bindingToken": f.binding_token,
            "operation": {
                "kind": "decide",
                "requestId": "permission-lane",
                "decision": "always",
                "contextToken": context_token,
            }
        });
        let (status, text) = post_action(&f, body.to_string()).await;
        assert!(
            !status.is_success(),
            "未登记且缺少 saved 回读契约时必须拒绝永久授权：{status}: {text}"
        );
        assert_eq!(f.service.permission_replies().len(), 0);
        assert_eq!(f.service.writes(), 0, "拒绝必须零业务写");
        assert_eq!(action_row_count_for(&f, "act_4_always"), 0);
        let counts_after = f.state.store.with(|conn| {
            conn.query_row(
                "SELECT (SELECT COUNT(*) FROM opencode_native_actions), \
             (SELECT COUNT(*) FROM opencode_action_arbitration), \
             (SELECT COUNT(*) FROM inject_queue), (SELECT COUNT(*) FROM write_audit)",
                [],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, i64>(3)?,
                    ))
                },
            )
            .unwrap()
        });
        assert_eq!(
            counts_after, counts_before,
            "拒绝不得新增动作、仲裁、队列或审计行"
        );
        assert_eq!(f.service.prompt_posts(), 0);
    }
}

// ============================================================
// Task 7a：旧通道 B 触发队首 A（独立旧通道替身，不启 A/B1 专测）
// ============================================================

/// 旧通道注入桩：只记录调用，不触真实终端。
#[derive(Default)]
struct LegacyTask7aInjector {
    calls: StdMutex<Vec<(u32, String)>>,
    keys: StdMutex<Vec<(u32, String)>>,
}

impl multi_agents_manager_lib::inject::engine::Injector for LegacyTask7aInjector {
    fn name(&self) -> &'static str {
        "legacy-task-7a"
    }

    fn locate_and_inject(&self, pid: u32, text: &str) -> Result<(), String> {
        self.calls.lock().unwrap().push((pid, text.to_string()));
        Ok(())
    }

    fn locate_and_send_key_inner(&self, pid: u32, key: &str) -> Result<(), String> {
        self.keys.lock().unwrap().push((pid, key.to_string()));
        Ok(())
    }
}

/// 产品路由缺证拒绝；DAO 层验证 B 到来时按实际队首 A 认领结算，B 保持排队。
/// 虚构窗口不能验证真实终端派发。
#[tokio::test]
async fn winclose_task_7a_b_triggers_head_a_without_claiming_b_through_product_route() {
    let _serial = fixture_serial_guard().await;
    let temp = tempfile::tempdir().expect("Task 7a tempdir");
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).expect("Task 7a 项目目录");
    let project = project.canonicalize().expect("Task 7a 项目 realpath");
    let mut session = session_with_pid("ses-7a", AgentType::OpenCode, &project, 27);
    session.status = SessionStatus::Waiting;

    let store = fixture_store();
    store.with(|conn| {
        conn.execute(
            "INSERT OR REPLACE INTO settings(key,value) VALUES(?1,?2)",
            rusqlite::params![
                multi_agents_manager_lib::services::opencode_native::policy::POLICY_KEY,
                "legacy_compatible"
            ],
        )
        .expect("设置 OpenCode 旧通道策略");
    });
    let home = temp.path().join("home");
    std::fs::create_dir_all(&home).expect("Task 7a home");
    let discovery = DiscoveryInput {
        state_file: home.join(".local/state/opencode/service.json"),
        home,
    };
    let process_fact: LiveProcessFact = Arc::new(|_pid: u32| None);
    let hub = NativeHub::with_isolated_sources_for_tests(
        store.clone(),
        discovery,
        process_fact,
        None,
        None,
    );
    let injector = Arc::new(LegacyTask7aInjector::default());
    let (_state, app) =
        assemble_remote_state_with_injector(hub, store.clone(), vec![session], injector.clone());

    // A 是带完整原目标的历史队列行；路由只回读该行。
    let seeded_a = task_7a_seed(&store, "ses-7a", "A 先排队", "act_7a_a");
    let a_body = json!({
        "sessionId": "ses-7a", "expectedHostId":"fixture-host", "agentType":"opencode",
        "text": "A 先排队",
        "queueOnly": true,
        "actionId": "act_7a_a",
    })
    .to_string();
    let (status, a_text) = call(
        &app,
        opencode_http::req("POST", "/m/api/v1/session-send", Some(COOKIE), Some(a_body)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "A 入队必须成功：{status}: {a_text}");
    let a_json = json(&a_text);
    assert_eq!(a_json["status"], json!("queued"), "{a_text}");
    let a_item = a_json["itemId"].as_i64().expect("A 队列 id");
    assert_eq!(a_item, seeded_a);
    assert!(
        injector.calls.lock().unwrap().is_empty(),
        "queueOnly 不得直发"
    );

    // 产品路由缺少真实目标时必须在任何写入前拒绝。
    let before = store.with(|conn| {
        (multi_agents_manager_lib::database::dao::inject_queue::get_conn(conn, a_item).unwrap(),
         multi_agents_manager_lib::database::dao::opencode_action_arbitration::legacy_target_for_queue(conn, a_item).unwrap(),
         conn.query_row("SELECT COUNT(*) FROM write_audit", [], |r| r.get::<_, i64>(0)).unwrap())
    });
    let b_body = json!({
        "sessionId": "ses-7a", "expectedHostId":"fixture-host", "agentType":"opencode",
        "text": "B 后到",
        "actionId": "act_7a_b",
    })
    .to_string();
    let (status, b_text) = call(
        &app,
        opencode_http::req("POST", "/m/api/v1/session-send", Some(COOKIE), Some(b_body)),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{b_text}");
    assert_eq!(json(&b_text)["reasonCode"], "OC_LEGACY_DISABLED");
    assert!(injector.calls.lock().unwrap().is_empty());
    assert!(injector.keys.lock().unwrap().is_empty());
    store.with(|conn| {
        for table in ["inject_queue", "opencode_action_arbitration", "opencode_legacy_targets"] {
            let count: i64 = conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0)).unwrap();
            assert_eq!(count, 1, "缺证请求不得写入 {table}");
        }
        assert_eq!(multi_agents_manager_lib::database::dao::inject_queue::get_conn(conn, a_item).unwrap(), before.0);
        assert_eq!(multi_agents_manager_lib::database::dao::opencode_action_arbitration::legacy_target_for_queue(conn, a_item).unwrap(), before.1);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM write_audit", [], |r| r.get::<_, i64>(0)).unwrap(), before.2);
    });

    // 产品路由不能以虚构 PID 覆盖实际投递；以下 DAO 覆盖队首选择、认领和结算，
    // 不声称真实窗口投递已经验证。
    let b_item = task_7a_seed(&store, "ses-7a", "B 后到", "act_7a_b");
    store.with(|conn| {
        use multi_agents_manager_lib::database::dao::{
            inject_queue, opencode_action_arbitration as arbitration,
        };
        let a_target = arbitration::legacy_target_for_queue(conn, a_item)
            .unwrap()
            .unwrap();
        let b_target = arbitration::legacy_target_for_queue(conn, b_item)
            .unwrap()
            .unwrap();
        let head =
            inject_queue::next_dispatchable_pending_for_tool_conn(conn, "ses-7a", "opencode")
                .unwrap()
                .unwrap();
        assert_eq!(head.id, a_item);
        assert_eq!(head.content, "A 先排队");
        assert_eq!(
            arbitration::claim_legacy_for_queue(conn, head.id).unwrap(),
            arbitration::QueueClaim::Claimed
        );
        assert_eq!(
            arbitration::legacy_state(conn, DEVICE_ID, "ses-7a", "act_7a_b").unwrap(),
            Some(arbitration::LegacyState::Queued)
        );
        arbitration::settle_legacy_for_queue(conn, head.id, arbitration::LegacySettle::Sent)
            .unwrap();
        assert!(!inject_queue::is_pending_conn(conn, a_item).unwrap());
        assert!(inject_queue::is_pending_conn(conn, b_item).unwrap());
        assert_eq!(
            arbitration::legacy_target_for_queue(conn, a_item).unwrap(),
            Some(a_target)
        );
        assert_eq!(
            arbitration::legacy_target_for_queue(conn, b_item).unwrap(),
            Some(b_target)
        );
        assert_eq!(
            inject_queue::next_dispatchable_pending_for_tool_conn(conn, "ses-7a", "opencode")
                .unwrap()
                .unwrap()
                .id,
            b_item
        );
    });
}

// 构造已持久化的旧动作；虚构进程不满足生产端的新动作目标预检。
fn task_7a_seed(store: &DeviceStore, session: &str, text: &str, action: &str) -> i64 {
    use multi_agents_manager_lib::database::dao::opencode_action_arbitration as arbitration;
    let target = arbitration::LegacyTarget {
        service_id: "fixture-service".into(),
        runtime_pid: 27,
        runtime_started_at_ms: 1,
        service_creation: 1,
        window_pid: 27,
        window_started_at_ms: 1,
        window_creation: 1,
        window_boot: Some("fixture-boot".into()),
        launch_form: "managed".into(),
        topology: "registered".into(),
        directory: "fixture-directory".into(),
        project_id: None,
        route_state: None,
        route_version: None,
    };
    store.with(|conn| {
        let enqueue = arbitration::LegacyEnqueue {
            agent_type: "opencode",
            device_name: "fixture",
            content: text,
            enqueued_at: 1,
        };
        assert!(matches!(
            arbitration::reserve_legacy_with_target(
                conn, DEVICE_ID, session, action, &enqueue, &target,
            )
            .unwrap(),
            arbitration::Outcome::Won
        ));
        let id = arbitration::legacy_queue_id(conn, DEVICE_ID, session, action)
            .unwrap()
            .unwrap();
        assert_eq!(
            arbitration::legacy_target_for_queue(conn, id).unwrap(),
            Some(target)
        );
        id
    })
}

struct Task7aFixture {
    tool: &'static str,
    _temp: tempfile::TempDir,
    store: DeviceStore,
    app: Router,
    injector: Arc<LegacyTask7aInjector>,
}

impl Task7aFixture {
    fn new(agent: AgentType) -> Self {
        Self::with_agents(vec![agent])
    }

    fn with_agents(agents: Vec<AgentType>) -> Self {
        let tool = agents[0].tool_id();
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let project = project.canonicalize().unwrap();
        let sessions = agents
            .into_iter()
            .enumerate()
            .map(|(index, agent)| {
                let mut session =
                    session_with_pid("ses-task7a-extra", agent, &project, 27 + index as u32);
                session.status = SessionStatus::Waiting;
                session
            })
            .collect();
        let store = fixture_store();
        store.with(|conn| {
            conn.execute(
                "INSERT OR REPLACE INTO settings(key,value) VALUES(?1,?2)",
                rusqlite::params![
                    multi_agents_manager_lib::services::opencode_native::policy::POLICY_KEY,
                    "legacy_compatible"
                ],
            )
            .unwrap();
        });
        let home = temp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let discovery = DiscoveryInput {
            state_file: home.join(".local/state/opencode/service.json"),
            home,
        };
        let hub = NativeHub::with_isolated_sources_for_tests(
            store.clone(),
            discovery,
            Arc::new(|_| None),
            None,
            None,
        );
        let injector = Arc::new(LegacyTask7aInjector::default());
        let (_, app) =
            assemble_remote_state_with_injector(hub, store.clone(), sessions, injector.clone());
        Self {
            tool,
            _temp: temp,
            store,
            app,
            injector,
        }
    }

    async fn send(
        &self,
        text: &str,
        action: Option<&str>,
        queue_only: bool,
    ) -> (StatusCode, Value) {
        let mut body = json!({"expectedHostId":"fixture-host","sessionId":"ses-task7a-extra", "text":text, "queueOnly":queue_only});
        body["agentType"] = json!(self.tool);
        if let Some(action) = action {
            body["actionId"] = json!(action);
        }
        let (status, text) = call(
            &self.app,
            opencode_http::req(
                "POST",
                "/m/api/v1/session-send",
                Some(COOKIE),
                Some(body.to_string()),
            ),
        )
        .await;
        (status, json(&text))
    }

    async fn retract(&self, item: i64) -> (StatusCode, Value) {
        let body = json!({"expectedHostId":"fixture-host", "agentType":self.tool, "sessionId":"ses-task7a-extra", "itemId":item}).to_string();
        let (status, text) = call(
            &self.app,
            opencode_http::req(
                "POST",
                "/m/api/v1/session-queue/retract",
                Some(COOKIE),
                Some(body),
            ),
        )
        .await;
        (status, json(&text))
    }

    async fn enqueue(&self, text: &str, action: &str) -> Value {
        let item = task_7a_seed(&self.store, "ses-task7a-extra", text, action);
        let (status, body) = self.send(text, Some(action), true).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["status"], "queued");
        assert_eq!(body["itemId"], item);
        body
    }

    fn claim(&self, action: &str) {
        self.store.with(|conn| {
            assert!(
                multi_agents_manager_lib::database::dao::opencode_action_arbitration::claim_legacy(
                    conn,
                    DEVICE_ID,
                    "ses-task7a-extra",
                    action
                )
                .unwrap()
            );
        });
    }
}

impl Task7aFixture {
    async fn typed_send(
        &self,
        agent: Option<&str>,
        text: &str,
        queue_only: bool,
    ) -> (StatusCode, Value) {
        let mut body = json!({"expectedHostId":"fixture-host","sessionId":"ses-task7a-extra", "text":text, "queueOnly":queue_only});
        if let Some(agent) = agent {
            body["agentType"] = json!(agent);
        }
        let (status, response) = call(
            &self.app,
            opencode_http::req(
                "POST",
                "/m/api/v1/session-send",
                Some(COOKIE),
                Some(body.to_string()),
            ),
        )
        .await;
        (status, json(&response))
    }

    async fn jump(&self, item: i64, tool: &str) -> (StatusCode, Value) {
        let body = json!({"expectedHostId":"fixture-host", "agentType":tool, "sessionId":"ses-task7a-extra", "itemId":item}).to_string();
        let (status, response) = call(
            &self.app,
            opencode_http::req(
                "POST",
                "/m/api/v1/session-queue/jump",
                Some(COOKIE),
                Some(body),
            ),
        )
        .await;
        (status, json(&response))
    }

    fn set_opencode_policy(&self, policy: &str) {
        self.store.with(|conn| {
            conn.execute(
                "INSERT OR REPLACE INTO settings(key,value) VALUES(?1,?2)",
                rusqlite::params![
                    multi_agents_manager_lib::services::opencode_native::policy::POLICY_KEY,
                    policy
                ],
            )
            .unwrap();
        });
    }

    fn assert_no_effects(&self) {
        assert!(self.injector.calls.lock().unwrap().is_empty());
        assert!(self.injector.keys.lock().unwrap().is_empty());
        self.store.with(|conn| {
            let rows: i64 = conn
                .query_row("SELECT COUNT(*) FROM inject_queue", [], |r| r.get(0))
                .unwrap();
            assert_eq!(rows, 0, "拒绝时不得入队");
        });
    }
}

#[tokio::test]
async fn winclose_task_7a_missing_original_target_rejects_without_writes() {
    let _serial = fixture_serial_guard().await;
    let f = Task7aFixture::new(AgentType::OpenCode);
    let (status, body) = f
        .send("no original target", Some("act_7a_no_target"), false)
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["reasonCode"], "OC_LEGACY_DISABLED");
    f.assert_no_effects();
    f.store.with(|conn| {
        for table in [
            "opencode_action_arbitration",
            "opencode_legacy_targets",
            "write_audit",
        ] {
            let count: i64 = conn
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                .unwrap();
            assert_eq!(count, 0, "缺少原目标不得写入 {table}");
        }
    });
}

#[tokio::test]
async fn winclose_task_7a_same_sid_requires_tool_when_ambiguous() {
    let _serial = fixture_serial_guard().await;
    let f = Task7aFixture::with_agents(vec![AgentType::OpenCode, AgentType::Claude]);
    let (status, body) = f.typed_send(None, "ambiguous", false).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "同 SID 多工具必须明确拒绝：{body}"
    );
    f.assert_no_effects();
}

#[tokio::test]
async fn winclose_task_7a_named_tool_must_match_an_actual_session() {
    let _serial = fixture_serial_guard().await;
    let f = Task7aFixture::with_agents(vec![AgentType::OpenCode, AgentType::Claude]);
    let (status, body) = f.typed_send(Some("codex"), "wrong tool", false).await;
    assert!(
        !status.is_success(),
        "不存在的工具不得借同 SID 会话发送：{body}"
    );
    f.assert_no_effects();
}

#[tokio::test]
async fn winclose_task_7a_named_tool_cannot_override_instance_identity() {
    let _serial = fixture_serial_guard().await;
    let f = Task7aFixture::with_agents(vec![AgentType::OpenCode, AgentType::Claude]);
    let body = json!({"expectedHostId":"fixture-host","sessionId":"ses-task7a-extra", "instanceId":"not-the-target", "agentType":"claude", "text":"wrong instance"}).to_string();
    let (status, response) = call(
        &f.app,
        opencode_http::req("POST", "/m/api/v1/session-send", Some(COOKIE), Some(body)),
    )
    .await;
    assert!(
        !status.is_success(),
        "工具参数不得覆盖已验证目标实例：{response}"
    );
    f.assert_no_effects();
}

#[tokio::test]
async fn winclose_task_7a_named_same_sid_routes_to_the_selected_tool() {
    let _serial = fixture_serial_guard().await;
    for (agent, pid) in [("claude", 28), ("opencode", 27)] {
        let f = Task7aFixture::with_agents(vec![AgentType::OpenCode, AgentType::Claude]);
        let (status, body) = f.typed_send(Some(agent), "selected", false).await;
        if agent == "opencode" {
            // D23 NativeOnly：OpenCode 旧通道停用且零写；Claude 仍按所选工具路由。
            assert_eq!(status, StatusCode::CONFLICT, "{agent}: {body}");
            assert_eq!(body["reasonCode"], "OC_LEGACY_DISABLED");
            f.assert_no_effects();
            continue;
        }
        assert_eq!(status, StatusCode::OK, "{agent}: {body}");
        assert!(
            matches!(body["status"].as_str(), Some("delivered" | "submitted")),
            "{body}"
        );
        assert_eq!(
            *f.injector.calls.lock().unwrap(),
            vec![(pid, "selected".to_string())]
        );
        f.store.with(|conn| {
            let stored: String = conn
                .query_row("SELECT agent_type FROM inject_queue", [], |r| r.get(0))
                .unwrap();
            assert_eq!(stored, agent);
        });
    }
}

#[tokio::test]
async fn winclose_task_7a_omitted_tool_rejects_even_unique_session() {
    let _serial = fixture_serial_guard().await;
    let f = Task7aFixture::new(AgentType::Claude);
    let (status, body) = f.typed_send(None, "old client", false).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["reasonCode"], "tool_required");
    f.assert_no_effects();
}

#[tokio::test]
async fn winclose_task_7a_opencode_hold_does_not_block_named_other_tools() {
    let _serial = fixture_serial_guard().await;
    for (agent, kind) in [("claude", AgentType::Claude), ("codex", AgentType::Codex)] {
        let f = Task7aFixture::with_agents(vec![AgentType::OpenCode, kind]);
        f.set_opencode_policy("native_only");
        let (status, body) = f.typed_send(Some(agent), "other tool", false).await;
        assert_eq!(status, StatusCode::OK, "{agent}: {body}");
        assert!(
            matches!(body["status"].as_str(), Some("delivered" | "submitted")),
            "{body}"
        );
        assert_eq!(
            *f.injector.calls.lock().unwrap(),
            vec![(28, "other tool".to_string())]
        );
    }
}

#[tokio::test]
async fn winclose_task_7a_jump_uses_target_queue_row_tool_policy() {
    let _serial = fixture_serial_guard().await;
    let f = Task7aFixture::with_agents(vec![AgentType::OpenCode, AgentType::Claude]);
    let (status, oc) = f.typed_send(Some("opencode"), "oc held", true).await;
    assert_eq!(status, StatusCode::OK, "{oc}");
    let oc_id = oc["itemId"].as_i64().unwrap();
    let (status, claude) = f.typed_send(Some("claude"), "claude jump", true).await;
    assert_eq!(status, StatusCode::OK, "{claude}");
    let claude_id = claude["itemId"].as_i64().unwrap();
    f.set_opencode_policy("native_only");
    let (status, body) = f.jump(claude_id, "claude").await;
    assert_eq!(
        status,
        StatusCode::OK,
        "Claude 插队不受 OpenCode hold 影响：{body}"
    );
    assert!(
        matches!(body["status"].as_str(), Some("delivered" | "submitted")),
        "{body}"
    );
    assert_eq!(
        *f.injector.calls.lock().unwrap(),
        vec![(28, "claude jump".to_string())]
    );
    let before_calls = f.injector.calls.lock().unwrap().clone();
    let before_keys = f.injector.keys.lock().unwrap().clone();
    let (_status, body) = f.jump(oc_id, "opencode").await;
    assert!(
        !matches!(body["status"].as_str(), Some("delivered" | "submitted")),
        "OpenCode hold 不得放行：{body}"
    );
    assert_eq!(*f.injector.calls.lock().unwrap(), before_calls);
    assert_eq!(*f.injector.keys.lock().unwrap(), before_keys);
    f.store.with(|conn| {
        use multi_agents_manager_lib::database::dao::inject_queue;
        assert!(inject_queue::is_pending_conn(conn, oc_id).unwrap());
        assert!(!inject_queue::is_pending_conn(conn, claude_id).unwrap());
    });
}

#[tokio::test]
async fn winclose_task_7a_same_tool_fifo_settles_actual_head_not_trigger() {
    let _serial = fixture_serial_guard().await;
    let f = Task7aFixture::with_agents(vec![AgentType::OpenCode, AgentType::Claude]);
    let (status, a) = f.typed_send(Some("claude"), "head A", true).await;
    assert_eq!(status, StatusCode::OK, "{a}");
    let a_id = a["itemId"].as_i64().unwrap();
    let (status, b) = f.typed_send(Some("claude"), "trigger B", false).await;
    assert_eq!(status, StatusCode::OK, "{b}");
    assert_eq!(b["status"], "queued", "B 未投递不得冒充已送达：{b}");
    let b_id = b["itemId"].as_i64().unwrap();
    assert_ne!(a_id, b_id);
    assert_eq!(
        *f.injector.calls.lock().unwrap(),
        vec![(28, "head A".to_string())]
    );
    f.store.with(|conn| {
        use multi_agents_manager_lib::database::dao::inject_queue;
        assert!(!inject_queue::is_pending_conn(conn, a_id).unwrap());
        assert!(inject_queue::is_pending_conn(conn, b_id).unwrap());
        let (agent, content): (String, String) = conn
            .query_row(
                "SELECT agent_type, content FROM inject_queue WHERE id=?1",
                [a_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((agent.as_str(), content.as_str()), ("claude", "head A"));
    });
}

#[tokio::test]
async fn winclose_task_7a_claude_send_bypasses_opencode_arbitration() {
    let _serial = fixture_serial_guard().await;
    let f = Task7aFixture::new(AgentType::Claude);
    let (status, body) = f.send("claude message", None, false).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "delivered");
    assert_eq!(
        *f.injector.calls.lock().unwrap(),
        vec![(27, "claude message".to_string())]
    );
    f.store.with(|conn| {
        assert!(
            multi_agents_manager_lib::database::dao::inject_queue::pending_for_session_conn(
                conn,
                "ses-task7a-extra"
            )
            .is_empty()
        )
    });
}

#[tokio::test]
async fn winclose_task_7a_opencode_without_id_dispatches_without_arbitration() {
    let _serial = fixture_serial_guard().await;
    let f = Task7aFixture::new(AgentType::OpenCode);
    let (status, body) = f.send("no id message", None, false).await;
    // D23 NativeOnly：OpenCode 旧终端注入通道已停用，必须 409 OC_LEGACY_DISABLED 且零写。
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["reasonCode"], "OC_LEGACY_DISABLED");
    f.assert_no_effects();
}

#[tokio::test]
async fn winclose_task_7a_sent_action_replay_does_not_dispatch_or_enqueue_again() {
    let _serial = fixture_serial_guard().await;
    let f = Task7aFixture::new(AgentType::OpenCode);
    let item = task_7a_seed(&f.store, "ses-task7a-extra", "sent message", "act_7a_sent");
    f.claim("act_7a_sent");
    f.store.with(|conn| {
        use multi_agents_manager_lib::database::dao::opencode_action_arbitration::{
            settle_legacy_for_queue, LegacySettle,
        };
        settle_legacy_for_queue(conn, item, LegacySettle::Sent).unwrap();
    });
    let (status, first) = f.send("sent message", Some("act_7a_sent"), false).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert!(
        matches!(first["status"].as_str(), Some("delivered" | "submitted")),
        "{first}"
    );
    let (status, replay) = f.send("sent message", Some("act_7a_sent"), false).await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["status"], first["status"]);
    assert!(
        f.injector.calls.lock().unwrap().is_empty(),
        "已发送动作回放不得再次派发"
    );
    f.store.with(|conn| {
        let queues: i64 = conn
            .query_row("SELECT COUNT(*) FROM inject_queue", [], |r| r.get(0))
            .unwrap();
        let actions: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM opencode_action_arbitration",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!((queues, actions), (1, 1));
    });
}

#[tokio::test]
async fn winclose_task_7a_reserved_action_replay_preserves_item_and_position() {
    let _serial = fixture_serial_guard().await;
    let f = Task7aFixture::new(AgentType::OpenCode);
    let first = f.enqueue("queued message", "act_7a_queued").await;
    let (status, replay) = f.send("queued message", Some("act_7a_queued"), false).await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["status"], "queued");
    assert_eq!(replay["itemId"], first["itemId"]);
    assert_eq!(replay["position"], first["position"]);
    assert!(f.injector.calls.lock().unwrap().is_empty());
    f.store.with(|conn| {
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM inject_queue", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 1);
    });
}

#[tokio::test]
async fn winclose_task_7a_retract_reserved_cancels_and_replay_is_unknown() {
    let _serial = fixture_serial_guard().await;
    let f = Task7aFixture::new(AgentType::OpenCode);
    let first = f.enqueue("cancel message", "act_7a_cancel").await;
    let item = first["itemId"].as_i64().unwrap();
    let (status, body) = f.retract(item).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true);
    f.store.with(|conn| {
        use multi_agents_manager_lib::database::dao::{
            inject_queue, opencode_action_arbitration as arbitration,
        };
        assert_eq!(
            arbitration::legacy_state(conn, DEVICE_ID, "ses-task7a-extra", "act_7a_cancel")
                .unwrap(),
            Some(arbitration::LegacyState::Cancelled)
        );
        assert!(!inject_queue::is_pending_conn(conn, item).unwrap());
        assert_eq!(inject_queue::get_conn(conn, item).unwrap().content, "");
    });
    let (status, replay) = f.send("cancel message", Some("act_7a_cancel"), false).await;
    assert_eq!(status, StatusCode::CONFLICT, "{replay}");
    assert_eq!(replay["reasonCode"], "OC_ACTION_UNKNOWN");
    assert!(f.injector.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn winclose_task_7a_retract_dispatching_action_preserves_pending_row() {
    let _serial = fixture_serial_guard().await;
    let f = Task7aFixture::new(AgentType::OpenCode);
    let first = f.enqueue("dispatching message", "act_7a_dispatching").await;
    let item = first["itemId"].as_i64().unwrap();
    f.claim("act_7a_dispatching");
    let (status, body) = f.retract(item).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["reasonCode"], "OC_ACTION_UNKNOWN");
    f.store.with(|conn| {
        use multi_agents_manager_lib::database::dao::inject_queue;
        assert!(inject_queue::is_pending_conn(conn, item).unwrap());
        assert_eq!(
            inject_queue::get_conn(conn, item).unwrap().content,
            "dispatching message"
        );
    });
    assert!(f.injector.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn winclose_task_7a_restart_frozen_head_never_replays_or_blocks_later_action() {
    let _serial = fixture_serial_guard().await;
    let f = Task7aFixture::new(AgentType::OpenCode);
    let first = f.enqueue("frozen A", "act_7a_frozen").await;
    let item = first["itemId"].as_i64().unwrap();
    f.claim("act_7a_frozen");
    f.store.with(|conn| assert_eq!(multi_agents_manager_lib::database::dao::opencode_action_arbitration::freeze_legacy_after_restart(conn).unwrap(), 1));
    let (status, replay) = f.send("frozen A", Some("act_7a_frozen"), false).await;
    assert_eq!(status, StatusCode::CONFLICT, "{replay}");
    assert_eq!(replay["reasonCode"], "OC_ACTION_UNKNOWN");
    let second = f.enqueue("legal B", "act_7a_legal").await;
    let second_item = second["itemId"].as_i64().unwrap();
    let before = f.store.with(|conn| {
        use multi_agents_manager_lib::database::dao::{
            inject_queue, opencode_action_arbitration as arbitration,
        };
        (
            inject_queue::get_conn(conn, item).unwrap(),
            inject_queue::get_conn(conn, second_item).unwrap(),
            arbitration::legacy_target_for_queue(conn, item).unwrap(),
            arbitration::legacy_target_for_queue(conn, second_item).unwrap(),
            conn.query_row("SELECT COUNT(*) FROM write_audit", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap(),
        )
    });
    let (status, trigger) = f.send("trigger C", Some("act_7a_trigger"), false).await;
    assert_eq!(status, StatusCode::CONFLICT, "{trigger}");
    assert_eq!(trigger["reasonCode"], "OC_LEGACY_DISABLED");
    assert!(f.injector.calls.lock().unwrap().is_empty());
    assert!(f.injector.keys.lock().unwrap().is_empty());
    f.store.with(|conn| {
        use multi_agents_manager_lib::database::dao::{
            inject_queue, opencode_action_arbitration as arbitration,
        };
        for table in [
            "inject_queue",
            "opencode_action_arbitration",
            "opencode_legacy_targets",
        ] {
            let count: i64 = conn
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                .unwrap();
            assert_eq!(count, 2, "缺证请求不得写入 {table}");
        }
        assert_eq!(inject_queue::get_conn(conn, item).unwrap(), before.0);
        assert_eq!(inject_queue::get_conn(conn, second_item).unwrap(), before.1);
        assert_eq!(
            arbitration::legacy_target_for_queue(conn, item).unwrap(),
            before.2
        );
        assert_eq!(
            arbitration::legacy_target_for_queue(conn, second_item).unwrap(),
            before.3
        );
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM write_audit", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            before.4
        );
        // 产品路由的真实窗口派发尚无覆盖；DAO 核验冻结行让位于原 B 行。
        let frozen_target = arbitration::legacy_target_for_queue(conn, item)
            .unwrap()
            .unwrap();
        let b_target = arbitration::legacy_target_for_queue(conn, second_item)
            .unwrap()
            .unwrap();
        let head = inject_queue::next_dispatchable_pending_for_tool_conn(
            conn,
            "ses-task7a-extra",
            "opencode",
        )
        .unwrap()
        .unwrap();
        assert_eq!(head.id, second_item);
        assert_eq!(head.content, "legal B");
        assert_eq!(
            arbitration::claim_legacy_for_queue(conn, item).unwrap(),
            arbitration::QueueClaim::Refused
        );
        assert_eq!(
            arbitration::claim_legacy_for_queue(conn, head.id).unwrap(),
            arbitration::QueueClaim::Claimed
        );
        arbitration::settle_legacy_for_queue(conn, head.id, arbitration::LegacySettle::Sent)
            .unwrap();
        assert!(!inject_queue::is_pending_conn(conn, second_item).unwrap());
        assert_eq!(
            arbitration::legacy_target_for_queue(conn, item).unwrap(),
            Some(frozen_target)
        );
        assert_eq!(
            arbitration::legacy_target_for_queue(conn, second_item).unwrap(),
            Some(b_target)
        );
        assert!(inject_queue::next_dispatchable_pending_for_tool_conn(
            conn,
            "ses-task7a-extra",
            "opencode"
        )
        .unwrap()
        .is_none());
    });
    f.store.with(|conn| {
        use multi_agents_manager_lib::database::dao::{
            inject_queue, opencode_action_arbitration as arbitration,
        };
        assert!(inject_queue::is_pending_conn(conn, item).unwrap());
        assert_eq!(
            inject_queue::get_conn(conn, item)
                .unwrap()
                .frozen_reason
                .as_deref(),
            Some("legacy_unknown")
        );
        assert_eq!(
            arbitration::legacy_state(conn, DEVICE_ID, "ses-task7a-extra", "act_7a_frozen")
                .unwrap(),
            Some(arbitration::LegacyState::Unconfirmed)
        );
    });
    let (status, body) = f.retract(item).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["reasonCode"], "OC_ACTION_UNKNOWN");
    f.store.with(|conn| {
        assert!(
            multi_agents_manager_lib::database::dao::inject_queue::get_conn(conn, item).is_some()
        )
    });
}

// 触发器只故障注入结算写入；队列入队和派发均走产品路径。
async fn task_7a_settle_failure_reopen_does_not_resend(agent: AgentType) {
    let _serial = fixture_serial_guard().await;
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let project = project.canonicalize().unwrap();
    let home = temp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let db_path = temp.path().join("queue.db");
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute_batch("PRAGMA foreign_keys=ON; PRAGMA recursive_triggers=ON;")
        .unwrap();
    multi_agents_manager_lib::database::schema::init(&conn).unwrap();
    multi_agents_manager_lib::database::migration::migrate(&conn).unwrap();
    let store = DeviceStore::Owned(Arc::new(StdMutex::new(conn)));
    seed_fixture_store(&store);
    store.with(|conn| {
        conn.execute(
            "INSERT OR REPLACE INTO settings(key,value) VALUES(?1,'legacy_compatible')",
            [multi_agents_manager_lib::services::opencode_native::policy::POLICY_KEY],
        )
        .unwrap();
    });
    let build = |store: DeviceStore, injector: Arc<LegacyTask7aInjector>| {
        let mut session = session_with_pid("ses-task7a-disk", agent.clone(), &project, 27);
        session.status = SessionStatus::Waiting;
        let hub = NativeHub::with_isolated_sources_for_tests(
            store.clone(),
            DiscoveryInput {
                state_file: home.join(".local/state/opencode/service.json"),
                home: home.clone(),
            },
            Arc::new(|_| None),
            None,
            None,
        );
        assemble_remote_state_with_injector(hub, store, vec![session], injector)
    };
    let injector = Arc::new(LegacyTask7aInjector::default());
    let (state, app) = build(store.clone(), injector.clone());
    let body = json!({"expectedHostId":"fixture-host", "agentType":agent.tool_id(), "sessionId":"ses-task7a-disk", "text":"first", "queueOnly":true}).to_string();
    let (status, response) = call(
        &app,
        opencode_http::req("POST", "/m/api/v1/session-send", Some(COOKIE), Some(body)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let item = json(&response)["itemId"].as_i64().unwrap();
    store.with(|conn| conn.execute_batch(&format!(
        "CREATE TRIGGER task_7a_fail_settle BEFORE UPDATE OF sent_at ON inject_queue WHEN OLD.id = {item} AND NEW.sent_at IS NOT NULL BEGIN SELECT RAISE(ABORT, 'task 7a settle failure'); END;"
    )).unwrap());
    let body = json!({"expectedHostId":"fixture-host", "agentType":agent.tool_id(), "sessionId":"ses-task7a-disk", "text":"trigger"}).to_string();
    let _ = call(
        &app,
        opencode_http::req("POST", "/m/api/v1/session-send", Some(COOKIE), Some(body)),
    )
    .await;
    assert_eq!(
        *injector.calls.lock().unwrap(),
        vec![(27, "first".to_string())]
    );
    store.with(|conn| {
        let sent: Option<i64> = conn
            .query_row(
                "SELECT sent_at FROM inject_queue WHERE id=?1",
                [item],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(sent, None, "故障必须命中结算写入");
        conn.execute_batch("DROP TRIGGER task_7a_fail_settle")
            .unwrap();
    });
    drop(app);
    drop(state);
    drop(store);
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute_batch("PRAGMA foreign_keys=ON; PRAGMA recursive_triggers=ON;")
        .unwrap();
    let reopened = DeviceStore::Owned(Arc::new(StdMutex::new(conn)));
    let (state, _app) = build(reopened, injector.clone());
    // flush_one 是周期 sweep 使用的生产投递入口，不伪造出手或结算。
    let state_for_flush = state.clone();
    tokio::task::spawn_blocking(move || {
        multi_agents_manager_lib::inject::queue::flush_one(
            &state_for_flush,
            "ses-task7a-disk",
            false,
        )
    })
    .await
    .unwrap();
    let calls = injector.calls.lock().unwrap();
    assert_eq!(
        calls
            .iter()
            .filter(|(pid, text)| *pid == 27 && text == "first")
            .count(),
        1,
        "结算失败后重开不得重投首项"
    );
    assert_eq!(
        calls
            .iter()
            .filter(|(pid, text)| *pid == 27 && text == "trigger")
            .count(),
        1,
        "冻结首项不得阻塞合法后继项"
    );
    assert_eq!(calls.len(), 2, "不得产生其他注入");
}

#[tokio::test]
async fn winclose_task_7a_no_id_settle_failure_reopen_never_resends() {
    task_7a_settle_failure_reopen_does_not_resend(AgentType::OpenCode).await;
}

#[tokio::test]
async fn winclose_task_7a_claude_settle_failure_reopen_never_resends() {
    task_7a_settle_failure_reopen_does_not_resend(AgentType::Claude).await;
}

// =========================================================================
// T4（A04）逐操作修订号锁（capabilityRevision / objectRevision / rowRevision）
// =========================================================================

async fn fetch_view_json(app: &Router, cookie: &str, session_id: &str) -> (StatusCode, Value) {
    let uri = format!("/m/api/v1/opencode/view?session_id={session_id}");
    let (status, text) = call(app, opencode_http::req("GET", &uri, Some(cookie), None)).await;
    let body = if text.is_empty() {
        Value::Null
    } else {
        json(&text)
    };
    (status, body)
}

fn req_with_revisions(
    cookie: &str,
    body: String,
    capability_revision: Option<&str>,
    object_revision: Option<&str>,
    row_revision: Option<&str>,
) -> Request<Body> {
    let mut request = opencode_http::req(
        "POST",
        "/m/api/v1/opencode/actions",
        Some(cookie),
        Some(body),
    );
    let headers = request.headers_mut();
    if let Some(cap) = capability_revision {
        headers.insert(
            axum::http::header::HeaderName::from_static("x-opencode-capability-revision"),
            axum::http::HeaderValue::from_str(cap).expect("capability header"),
        );
    }
    if let Some(obj) = object_revision {
        headers.insert(
            axum::http::header::HeaderName::from_static("x-opencode-object-revision"),
            axum::http::HeaderValue::from_str(obj).expect("object header"),
        );
    }
    if let Some(row) = row_revision {
        headers.insert(
            axum::http::header::HeaderName::from_static("x-opencode-outbox-row-revision"),
            axum::http::HeaderValue::from_str(row).expect("row header"),
        );
    }
    request
}

async fn post_at_view(f: &FirstSendFixture, view: &Value, body: String) -> (StatusCode, String) {
    let cap = view["capabilityRevision"]
        .as_str()
        .expect("view must emit capabilityRevision");
    call(
        &f.app,
        req_with_revisions(COOKIE, body, Some(cap), None, None),
    )
    .await
}

fn stop_body(session_id: &str, binding: &str, action_id: &str) -> String {
    json!({
        "actionId": action_id,
        "sessionId": session_id,
        "bindingToken": binding,
        "operation": { "kind": "stop_session" }
    })
    .to_string()
}

fn retract_inbox_body(session_id: &str, binding: &str, action_id: &str, item_id: &str) -> String {
    json!({
        "actionId": action_id,
        "sessionId": session_id,
        "bindingToken": binding,
        "operation": { "kind": "retract", "itemId": item_id }
    })
    .to_string()
}

fn promote_inbox_body(session_id: &str, binding: &str, action_id: &str, item_id: &str) -> String {
    json!({
        "actionId": action_id,
        "sessionId": session_id,
        "bindingToken": binding,
        "operation": { "kind": "promote_inbox", "itemId": item_id }
    })
    .to_string()
}

fn prioritize_outbox_body(
    session_id: &str,
    binding: &str,
    action_id: &str,
    target_action_id: &str,
) -> String {
    json!({
        "actionId": action_id,
        "sessionId": session_id,
        "bindingToken": binding,
        "operation": { "kind": "prioritize_outbox", "targetActionId": target_action_id }
    })
    .to_string()
}

#[tokio::test]
async fn per_op_object_revision_plain_text_send_with_observed_view_succeeds() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let (v1_status, view1) = fetch_view_json(&f.app, COOKIE, &f.session_id).await;
    assert_eq!(v1_status, StatusCode::OK, "{view1}");
    let cap1 = view1["capabilityRevision"]
        .as_str()
        .expect("capabilityRevision must be emitted")
        .to_owned();
    assert!(!cap1.is_empty());

    // 同一事实重复读取必须得到完全一致的 capabilityRevision。
    let (v2_status, view2) = fetch_view_json(&f.app, COOKIE, &f.session_id).await;
    assert_eq!(v2_status, StatusCode::OK, "{view2}");
    assert_eq!(view2["capabilityRevision"].as_str(), Some(cap1.as_str()));

    let action_id = "act_per_op_rev_ok";
    let (status, text) = post_at_view(
        &f,
        &view1,
        send_body(&f.session_id, &f.binding_token, action_id, "hello rev"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let body = json(&text);
    assert_eq!(body["state"], "confirmed", "{body}");
    assert_eq!(f.service.prompt_posts(), 1);
}

#[tokio::test]
async fn per_op_object_revision_rejects_missing_duplicate_stale_wrong_device_and_cross_window() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let (v_status, view) = fetch_view_json(&f.app, COOKIE, &f.session_id).await;
    assert_eq!(v_status, StatusCode::OK, "{view}");
    let cap = view["capabilityRevision"]
        .as_str()
        .expect("capabilityRevision")
        .to_owned();

    // 1) 缺失头
    let (s_missing, t_missing) = call(
        &f.app,
        req_with_revisions(
            COOKIE,
            send_body(&f.session_id, &f.binding_token, "act_rev_missing", "m"),
            None,
            None,
            None,
        ),
    )
    .await;
    assert_eq!(s_missing, StatusCode::CONFLICT, "{t_missing}");

    // 2) 重复头（multi-header）
    let mut dup_req = req_with_revisions(
        COOKIE,
        send_body(&f.session_id, &f.binding_token, "act_rev_dup", "d"),
        Some(&cap),
        None,
        None,
    );
    dup_req.headers_mut().append(
        axum::http::header::HeaderName::from_static("x-opencode-capability-revision"),
        axum::http::HeaderValue::from_str(&cap).unwrap(),
    );
    let (s_dup, t_dup) = call(&f.app, dup_req).await;
    assert_eq!(s_dup, StatusCode::BAD_REQUEST, "{t_dup}");

    // 3) 陈旧头
    let (s_stale, t_stale) = call(
        &f.app,
        req_with_revisions(
            COOKIE,
            send_body(&f.session_id, &f.binding_token, "act_rev_stale", "s"),
            Some("cap-v1-stale"),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(s_stale, StatusCode::CONFLICT, "{t_stale}");

    // 4) 错设备
    let other_device = "dev-per-op-other";
    f.store
        .with(|conn| {
            persist_device(
                conn,
                &NewDevice {
                    id: other_device.to_owned(),
                    name: "other".to_owned(),
                    ua: "ua-per-op-other".to_owned(),
                    origin_ip: "127.0.0.1#per-op-other".to_owned(),
                    via: "lan".to_owned(),
                    paired_at: chrono::Utc::now().timestamp_millis(),
                },
            )
        })
        .unwrap();
    let other_cookie = format!("mam_device={other_device}");
    let (s_dev, t_dev) = call(
        &f.app,
        req_with_revisions(
            &other_cookie,
            send_body(&f.session_id, &f.binding_token, "act_rev_wrong_dev", "w"),
            Some(&cap),
            None,
            None,
        ),
    )
    .await;
    assert!(
        matches!(s_dev, StatusCode::CONFLICT | StatusCode::FORBIDDEN),
        "wrong device must fail: {s_dev} {t_dev}"
    );

    // 5) 跨窗口 token
    let (s_win, t_win) = call(
        &f.app,
        req_with_revisions(
            COOKIE,
            send_body(&f.session_id, "tok_other_window", "act_rev_cross_win", "x"),
            Some(&cap),
            None,
            None,
        ),
    )
    .await;
    assert_eq!(s_win, StatusCode::CONFLICT, "{t_win}");

    assert_eq!(f.service.prompt_posts(), 0, "所有拒绝均不得写出上游");
}

#[tokio::test]
async fn per_op_object_revision_rejects_stop_retract_promote_when_object_revision_stale() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let (v_status, view) = fetch_view_json(&f.app, COOKIE, &f.session_id).await;
    assert_eq!(v_status, StatusCode::OK, "{view}");
    let cap = view["capabilityRevision"]
        .as_str()
        .expect("capabilityRevision")
        .to_owned();

    // Stop with stale turn revision -> 409, zero upstream writes
    let (s_stop, t_stop) = call(
        &f.app,
        req_with_revisions(
            COOKIE,
            stop_body(&f.session_id, &f.binding_token, "act_rev_stop_stale"),
            Some(&cap),
            Some("turn-v1-stale"),
            None,
        ),
    )
    .await;
    assert_eq!(s_stop, StatusCode::CONFLICT, "{t_stop}");

    // Native retract with stale inbox revision -> 409
    let (s_retract, t_retract) = call(
        &f.app,
        req_with_revisions(
            COOKIE,
            retract_inbox_body(
                &f.session_id,
                &f.binding_token,
                "act_rev_retract_stale",
                "inb_1",
            ),
            Some(&cap),
            Some("inbox-v1-stale"),
            None,
        ),
    )
    .await;
    assert_eq!(s_retract, StatusCode::CONFLICT, "{t_retract}");

    // Native promote with stale inbox revision -> 409
    let (s_promote, t_promote) = call(
        &f.app,
        req_with_revisions(
            COOKIE,
            promote_inbox_body(
                &f.session_id,
                &f.binding_token,
                "act_rev_promote_stale",
                "inb_1",
            ),
            Some(&cap),
            Some("inbox-v1-stale"),
            None,
        ),
    )
    .await;
    assert_eq!(s_promote, StatusCode::CONFLICT, "{t_promote}");

    assert_eq!(f.service.prompt_posts(), 0);
}

fn prioritize_outbox_body_with_state(
    session_id: &str,
    binding: &str,
    action_id: &str,
    target_action_id: &str,
    expected_state: &str,
) -> String {
    json!({
        "actionId": action_id,
        "sessionId": session_id,
        "bindingToken": binding,
        "operation": {
            "kind": "prioritize_outbox",
            "targetActionId": target_action_id,
            "expectedState": expected_state,
        }
    })
    .to_string()
}

async fn wait_view_runtime_state(f: &FirstSendFixture, sid: &str, expected_prefix: &str) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let view = wait_view(&f.app, &f.home, &f.sources, sid).await;
        if view["runtimeState"]
            .as_str()
            .is_some_and(|s| s == expected_prefix || s.starts_with(&format!("{expected_prefix}:")))
        {
            return view;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for runtimeState={expected_prefix}, last={view}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn wait_outbox_row_revision(f: &FirstSendFixture, target_action_id: &str) -> String {
    let snapshot = product_outbox(f).await;
    snapshot["items"]
        .as_array()
        .and_then(|items| {
            items
                .iter()
                .find(|item| item["actionId"] == target_action_id)
                .and_then(|item| item["rowRevision"].as_str())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| panic!("missing rowRevision for {target_action_id}: {snapshot}"))
}

#[tokio::test]
async fn per_op_object_revision_rejects_local_prioritize_when_row_or_turn_changes() {
    let _serial = fixture_serial_guard().await;
    // Part 1: 保留原“不存在的行”反例（row stale / turn stale 均 409 且零写）。
    {
        let f = start_case(Case::RegisteredA).await;
        let (v_status, view) = fetch_view_json(&f.app, COOKIE, &f.session_id).await;
        assert_eq!(v_status, StatusCode::OK, "{view}");
        let cap = view["capabilityRevision"]
            .as_str()
            .expect("capabilityRevision")
            .to_owned();

        // (a) changed row revision
        let (s_row, t_row) = call(
            &f.app,
            req_with_revisions(
                COOKIE,
                prioritize_outbox_body(
                    &f.session_id,
                    &f.binding_token,
                    "act_rev_prio_row_stale",
                    "act_missing_row",
                ),
                Some(&cap),
                view["objectRevision"].as_str(),
                Some("row-v1-stale"),
            ),
        )
        .await;
        assert_eq!(s_row, StatusCode::CONFLICT, "{t_row}");

        // (b) changed turn revision (same row header, wrong turn header)
        let (s_turn, t_turn) = call(
            &f.app,
            req_with_revisions(
                COOKIE,
                prioritize_outbox_body(
                    &f.session_id,
                    &f.binding_token,
                    "act_rev_prio_turn_stale",
                    "act_missing_row",
                ),
                Some(&cap),
                Some("turn-v1-changed"),
                Some("row-v1-stale"),
            ),
        )
        .await;
        assert_eq!(s_turn, StatusCode::CONFLICT, "{t_turn}");

        assert_eq!(f.service.prompt_posts(), 0);
    }

    // Part 2: 经正常路径生成真实可操作待发项（先建立 route_version=1），验证空闲“立即发送”正例 + 仅行变化反例 + 空闲变忙拒绝。
    {
        let f = production_case(Case::RegisteredA).await;
        let sid = f.session_id.clone();
        let token = f.binding_token.clone();
        let view_init = wait_view(&f.app, &f.home, &f.sources, &sid).await;
        let (init_st, init_tx) = post_at_view(
            &f,
            &view_init,
            send_body(&sid, &token, "act_g3_idle_seed", "建立路由的首条消息"),
        )
        .await;
        assert_eq!(init_st, StatusCode::OK, "g3 idle seed: {init_tx}");
        // 先暂停入队（产生真实 queued 行，且入队时为 busy 回合）。
        *f.service.state.session_activity.lock().unwrap() = Some(json!({"busy": 100, "idle": 99}));
        let rev = product_outbox(&f).await["revision"]
            .as_u64()
            .expect("outbox revision");
        let (p_st, p_tx) = post_action(
            &f,
            json!({
                "actionId": "act_g3_idle_pause",
                "sessionId": sid,
                "bindingToken": token,
                "operation": {"kind": "set_outbox_paused", "paused": true, "expectedRevision": rev}
            })
            .to_string(),
        )
        .await;
        assert_eq!(p_st, StatusCode::OK, "g3 idle pause: {p_tx}");
        let view_q = wait_view(&f.app, &f.home, &f.sources, &sid).await;
        let (q_st, q_tx) = post_at_view(
            &f,
            &view_q,
            send_body(&sid, &token, "act_g3_idle_target", "G3空闲立即发送"),
        )
        .await;
        assert_eq!(q_st, StatusCode::OK, "g3 idle enqueue: {q_tx}");
        assert_eq!(json(&q_tx)["state"], "queued", "{q_tx}");
        let rev = product_outbox(&f).await["revision"]
            .as_u64()
            .expect("outbox revision");
        let (r_st, r_tx) = post_action(
            &f,
            json!({
                "actionId": "act_g3_idle_resume",
                "sessionId": sid,
                "bindingToken": token,
                "operation": {"kind": "set_outbox_paused", "paused": false, "expectedRevision": rev}
            })
            .to_string(),
        )
        .await;
        assert_eq!(r_st, StatusCode::OK, "g3 idle resume: {r_tx}");
        let row_rev = wait_outbox_row_revision(&f, "act_g3_idle_target").await;

        // 空闲变忙反例：expectedState="idle" 但当前服务仍 busy -> 拒绝且零写出。
        let view_busy = wait_view_runtime_state(&f, &sid, "running").await;
        let cap_busy = view_busy["capabilityRevision"]
            .as_str()
            .expect("cap busy")
            .to_owned();
        let posts_before_idle = f.service.prompt_posts();
        assert_eq!(
            posts_before_idle, 1,
            "only seed message should be sent so far"
        );
        let (b_st, b_tx) = call(
            &f.app,
            req_with_revisions(
                COOKIE,
                prioritize_outbox_body_with_state(
                    &sid,
                    &token,
                    "act_g3_idle_when_busy",
                    "act_g3_idle_target",
                    "idle",
                ),
                Some(&cap_busy),
                None,
                Some(&row_rev),
            ),
        )
        .await;
        assert_eq!(
            b_st,
            StatusCode::CONFLICT,
            "expected idle when busy: {b_tx}"
        );
        assert_eq!(json(&b_tx)["reasonCode"], "OC_ACTION_CONFLICT", "{b_tx}");
        assert_eq!(
            f.service.prompt_posts(),
            posts_before_idle,
            "busy rejection must be zero write"
        );

        // 切到空闲：追加 idle 终态记录并更新 session_activity，等待权威视图观测到 idle。
        *f.service.state.session_activity.lock().unwrap() = Some(json!({"busy": 100, "idle": 120}));
        f.service.state.messages.lock().unwrap().push(json!({
            "id": "msg_g3_idle_end",
            "type": "idle",
            "time": { "created": 120 },
            "outcome": "succeeded"
        }));
        let view_idle = wait_view_runtime_state(&f, &sid, "idle").await;
        assert!(
            view_idle["objectRevision"].is_null(),
            "idle view must not emit busy objectRevision: {view_idle}"
        );
        let cap_idle = view_idle["capabilityRevision"]
            .as_str()
            .expect("cap idle")
            .to_owned();
        let (sr_st, sr_tx) = call(
            &f.app,
            req_with_revisions(
                COOKIE,
                prioritize_outbox_body_with_state(
                    &sid,
                    &token,
                    "act_g3_idle_row_stale",
                    "act_g3_idle_target",
                    "idle",
                ),
                Some(&cap_idle),
                None,
                Some("row-v1-stale"),
            ),
        )
        .await;
        assert_eq!(sr_st, StatusCode::CONFLICT, "row stale: {sr_tx}");
        assert_eq!(f.service.prompt_posts(), posts_before_idle);

        // 空闲立即发送正例：无 objectRevision，仅传 capabilityRevision + outboxRowRevision -> 交付 1 次，delivery=queue，无打断！
        let (ok_st, ok_tx) = call(
            &f.app,
            req_with_revisions(
                COOKIE,
                prioritize_outbox_body_with_state(
                    &sid,
                    &token,
                    "act_g3_idle_ok",
                    "act_g3_idle_target",
                    "idle",
                ),
                Some(&cap_idle),
                None,
                Some(&row_rev),
            ),
        )
        .await;
        assert_eq!(ok_st, StatusCode::OK, "idle send ok: {ok_tx}");
        assert_eq!(json(&ok_tx)["state"], "settled", "{ok_tx}");
        assert!(
            json(&ok_tx)["reasonCode"].is_null(),
            "idle send must not stamp steered_interrupt: {ok_tx}"
        );
        assert_eq!(
            f.service.prompt_posts(),
            posts_before_idle + 1,
            "idle send must deliver once"
        );
        let last_body = f
            .service
            .prompt_bodies()
            .into_iter()
            .last()
            .expect("prompt body");
        assert_eq!(last_body["delivery"], json!("queue"), "{last_body}");
        assert_eq!(
            last_body["id"],
            json!("msg_act_g3_idle_target"),
            "{last_body}"
        );
    }

    // Part 3: 经正常路径生成真实可操作待发项（先建立 route_version=1），验证运行中“插队”三修订独立校验正例 + 仅行/仅回合变化反例。
    {
        let f = production_case(Case::RegisteredA).await;
        let sid = f.session_id.clone();
        let token = f.binding_token.clone();
        let view_init = wait_view(&f.app, &f.home, &f.sources, &sid).await;
        let (init_st, init_tx) = post_at_view(
            &f,
            &view_init,
            send_body(&sid, &token, "act_g3_busy_seed", "建立路由的首条消息"),
        )
        .await;
        assert_eq!(init_st, StatusCode::OK, "g3 busy seed: {init_tx}");
        *f.service.state.session_activity.lock().unwrap() = Some(json!({"busy": 200, "idle": 199}));
        let rev = product_outbox(&f).await["revision"]
            .as_u64()
            .expect("outbox revision");
        let (p_st, p_tx) = post_action(
            &f,
            json!({
                "actionId": "act_g3_busy_pause",
                "sessionId": sid,
                "bindingToken": token,
                "operation": {"kind": "set_outbox_paused", "paused": true, "expectedRevision": rev}
            })
            .to_string(),
        )
        .await;
        assert_eq!(p_st, StatusCode::OK, "g3 busy pause: {p_tx}");
        let view_q = wait_view(&f.app, &f.home, &f.sources, &sid).await;
        let (q_st, q_tx) = post_at_view(
            &f,
            &view_q,
            send_body(&sid, &token, "act_g3_busy_target", "G3忙时插队"),
        )
        .await;
        assert_eq!(q_st, StatusCode::OK, "g3 busy enqueue: {q_tx}");
        let rev = product_outbox(&f).await["revision"]
            .as_u64()
            .expect("outbox revision");
        let (r_st, r_tx) = post_action(
            &f,
            json!({
                "actionId": "act_g3_busy_resume",
                "sessionId": sid,
                "bindingToken": token,
                "operation": {"kind": "set_outbox_paused", "paused": false, "expectedRevision": rev}
            })
            .to_string(),
        )
        .await;
        assert_eq!(r_st, StatusCode::OK, "g3 busy resume: {r_tx}");
        let row_rev = wait_outbox_row_revision(&f, "act_g3_busy_target").await;
        let view_busy = wait_view_runtime_state(&f, &sid, "running").await;
        let cap_busy = view_busy["capabilityRevision"]
            .as_str()
            .expect("cap busy")
            .to_owned();
        let turn_obj = view_busy["objectRevision"]
            .as_str()
            .expect("busy objectRevision")
            .to_owned();

        // 仅行变化反例（回合正确，行修订错）-> 409
        let (r_bad, r_tx) = call(
            &f.app,
            req_with_revisions(
                COOKIE,
                prioritize_outbox_body_with_state(
                    &sid,
                    &token,
                    "act_g3_busy_row_stale",
                    "act_g3_busy_target",
                    "busy",
                ),
                Some(&cap_busy),
                Some(&turn_obj),
                Some("row-v1-stale"),
            ),
        )
        .await;
        let posts_before_busy = f.service.prompt_posts();
        assert_eq!(
            posts_before_busy, 1,
            "only seed message should be sent so far"
        );
        assert_eq!(r_bad, StatusCode::CONFLICT, "row stale: {r_tx}");

        // 仅回合变化反例（行正确，回合修订错）-> 409
        let (t_bad, t_tx) = call(
            &f.app,
            req_with_revisions(
                COOKIE,
                prioritize_outbox_body_with_state(
                    &sid,
                    &token,
                    "act_g3_busy_turn_stale",
                    "act_g3_busy_target",
                    "busy",
                ),
                Some(&cap_busy),
                Some("turn-v1-changed"),
                Some(&row_rev),
            ),
        )
        .await;
        assert_eq!(t_bad, StatusCode::CONFLICT, "turn stale: {t_tx}");
        assert_eq!(f.service.prompt_posts(), posts_before_busy);

        // D24（2026-12-25 用户裁决）：忙时插队（三修订均正确）仍须以
        // OC_GATE_SEMANTICS_UNPROVEN 受控拒绝，零新增 prompt 写，原队列行保留为 queued。
        let (ok_st, ok_tx) = call(
            &f.app,
            req_with_revisions(
                COOKIE,
                prioritize_outbox_body_with_state(
                    &sid,
                    &token,
                    "act_g3_busy_ok",
                    "act_g3_busy_target",
                    "busy",
                ),
                Some(&cap_busy),
                Some(&turn_obj),
                Some(&row_rev),
            ),
        )
        .await;
        assert_eq!(
            ok_st,
            StatusCode::CONFLICT,
            "busy prioritize D24 rejected: {ok_tx}"
        );
        assert_eq!(
            json(&ok_tx)["reasonCode"],
            "OC_GATE_SEMANTICS_UNPROVEN",
            "busy prioritize must return OC_GATE_SEMANTICS_UNPROVEN: {ok_tx}"
        );
        assert_eq!(
            f.service.prompt_posts(),
            posts_before_busy,
            "busy steer must emit 0 new prompt writes"
        );
        let outbox_after = product_outbox(&f).await;
        assert!(
            outbox_after["items"]
                .as_array()
                .is_some_and(|items| items.iter().any(|item| {
                    item["actionId"] == "act_g3_busy_target" && item["state"] == "queued"
                })),
            "original queued row must remain intact: {outbox_after}"
        );
    }
}

#[tokio::test]
async fn per_op_managed_send_is_delivered_once() {
    let _serial = fixture_serial_guard().await;
    let f = production_case(Case::RegisteredA).await;
    let view = wait_view(&f.app, &f.home, &f.sources, &f.session_id).await;
    let confirmations_before = f.plugin.confirmations();
    let action_id = "act_per_op_send";
    let body = send_body(&f.session_id, &f.binding_token, action_id, "hello per op");

    let (s1, t1) = post_at_view(&f, &view, body.clone()).await;
    assert_eq!(s1, StatusCode::OK, "first send failed: {t1}");
    let j1 = json(&t1);
    assert_eq!(j1["state"], "confirmed", "{j1}");
    assert_eq!(j1["nativeId"], "msg_act_per_op_send", "{j1}");
    assert!(
        f.plugin.confirmations() > confirmations_before,
        "plugin confirmations must increase"
    );

    // 同一 actionId 重放：只读返回既有确认，零第二次写出。
    let (s2, t2) = post_at_view(&f, &view, body).await;
    assert_eq!(s2, StatusCode::OK, "replay send failed: {t2}");
    let j2 = json(&t2);
    assert_eq!(j2["state"], "confirmed", "{j2}");
    assert_eq!(j2["nativeId"], "msg_act_per_op_send", "{j2}");
    assert_eq!(f.service.prompt_posts(), 1, "must post prompt exactly once");
    assert_eq!(
        f.service.writes(),
        1,
        "must perform exactly one upstream write"
    );
}

#[tokio::test]
async fn per_op_managed_without_steer_sends_once() {
    let _serial = fixture_serial_guard().await;
    let f = production_case(Case::RegisteredA).await;

    // 从锁定契约中移除 promote_inbox 与 steer 投递词，保留 queue。
    let mut contract = f.service.contract();
    if let Some(paths) = contract.get_mut("paths").and_then(Value::as_object_mut) {
        if let Some(item) = paths.get_mut("/api/session/{sessionID}/inbox/{inboxID}") {
            if let Some(obj) = item.as_object_mut() {
                obj.remove("patch");
            }
        }
    }
    if let Ok(raw) = serde_json::to_string(&contract) {
        let stripped = raw.replace("\"steer\"", "\"queue\"");
        if let Ok(parsed) = serde_json::from_str::<Value>(&stripped) {
            contract = parsed;
        }
    }
    f.service.set_contract(contract);

    let view = wait_view(&f.app, &f.home, &f.sources, &f.session_id).await;
    let (status, text) = post_at_view(
        &f,
        &view,
        send_body(
            &f.session_id,
            &f.binding_token,
            "act_per_op_no_steer",
            "hello queue only",
        ),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "queue-only send must succeed: {text}"
    );
    let body = json(&text);
    assert_eq!(body["state"], "confirmed", "{body}");
    assert_eq!(f.service.prompt_posts(), 1);
    assert_eq!(f.service.writes(), 1);
    assert!(
        f.service
            .paths()
            .iter()
            .all(|p| !p.starts_with("PATCH ") && !p.contains("/promote")),
        "no promote/steer calls allowed: {:?}",
        f.service.paths()
    );

    // 破坏 prompt 关联 ID 回显：必须零写出拒绝。
    let mut broken = f.service.contract();
    if let Some(prompt_op) = broken
        .pointer_mut("/paths/~1api~1session~1{sessionID}~1prompt/post")
        .and_then(Value::as_object_mut)
    {
        prompt_op.remove("responses");
    }
    f.service.set_contract(broken);
    let broken_view = wait_view(&f.app, &f.home, &f.sources, &f.session_id).await;
    let (s_broken, t_broken) = post_at_view(
        &f,
        &broken_view,
        send_body(
            &f.session_id,
            &f.binding_token,
            "act_per_op_broken_id",
            "must reject",
        ),
    )
    .await;
    assert_eq!(s_broken, StatusCode::CONFLICT, "{t_broken}");
    assert_eq!(
        f.service.prompt_posts(),
        1,
        "broken correlation id echo must not issue prompt write"
    );
}

#[tokio::test]
async fn per_op_pending_write_guard_blocks_at_start_for_form_and_permission() {
    let _serial = fixture_serial_guard().await;
    for is_form in [true, false] {
        let f = production_case(Case::RegisteredA).await;
        f.service.seed_permission(&f.session_id);
        if is_form {
            f.service.state.form_mode.store(true, Ordering::SeqCst);
            *f.service.state.form_status.lock().unwrap() = "pending".to_string();
        }
        let view = wait_view(&f.app, &f.home, &f.sources, &f.session_id).await;
        let writes_before = f.service.writes();

        // 1. 普通发送必须被阻塞（零写出、零入队）
        let (s_send, t_send) = post_at_view(
            &f,
            &view,
            send_body(
                &f.session_id,
                &f.binding_token,
                if is_form {
                    "act_pwg_start_form_send"
                } else {
                    "act_pwg_start_perm_send"
                },
                "blocked while pending",
            ),
        )
        .await;
        assert_eq!(
            s_send,
            StatusCode::CONFLICT,
            "send must be blocked when pending (is_form={is_form}): {t_send}"
        );
        assert_eq!(
            f.service.writes(),
            writes_before,
            "blocked send must produce 0 upstream writes (is_form={is_form})"
        );

        // 2. 原待答表单或原审批仍可直接提交
        let pending_item = view["pending"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["kind"] == if is_form { "form" } else { "permission" })
            .expect("pending item must be visible");
        let resolve_body = if is_form {
            json!({
                "actionId": "act_pwg_start_resolve_form",
                "sessionId": f.session_id,
                "bindingToken": f.binding_token,
                "operation": {
                    "kind": "answer",
                    "formId": "frm-lane",
                    "contextToken": pending_item["context_token"],
                    "answers": { "q0": { "kind": "text", "value": "ok" } }
                }
            })
        } else {
            json!({
                "actionId": "act_pwg_start_resolve_perm",
                "sessionId": f.session_id,
                "bindingToken": f.binding_token,
                "operation": {
                    "kind": "decide",
                    "requestId": "permission-lane",
                    "decision": "once",
                    "contextToken": pending_item["context_token"]
                }
            })
        };
        let (s_res, t_res) = post_at_view(&f, &view, resolve_body.to_string()).await;
        assert_eq!(
            s_res,
            StatusCode::OK,
            "original pending item must remain submittable (is_form={is_form}): {t_res}"
        );

        // 3. 解除阻塞后不得自动重放被拒动作；显式新点击恰一次写出
        let writes_after_resolve = f.service.writes();
        let clear_view = wait_view(&f.app, &f.home, &f.sources, &f.session_id).await;
        assert_eq!(
            f.service.writes(),
            writes_after_resolve,
            "clearing block must not replay rejected clicks (is_form={is_form})"
        );
        let (s_new, t_new) = post_at_view(
            &f,
            &clear_view,
            send_body(
                &f.session_id,
                &f.binding_token,
                if is_form {
                    "act_pwg_after_form_send"
                } else {
                    "act_pwg_after_perm_send"
                },
                "explicit new click",
            ),
        )
        .await;
        assert_eq!(
            s_new,
            StatusCode::OK,
            "new click after clearing block must succeed (is_form={is_form}): {t_new}"
        );
        assert_eq!(f.service.prompt_posts(), 1, "exactly one new prompt write");
    }
}

#[tokio::test]
async fn per_op_persisted_revocation_enforced_in_view_and_runtime() {
    let _serial = fixture_serial_guard().await;
    let f = production_case(Case::RegisteredA).await;
    let view0 = wait_view(&f.app, &f.home, &f.sources, &f.session_id).await;
    let ev0 = &view0["windowsAdmissionEvidence"];
    let launch_form = ev0["launchForm"].as_str().expect("launchForm").to_owned();
    let tui_sha = ev0["tuiSha256"].as_str().expect("tuiSha256").to_owned();
    let service_sha = ev0["serviceSha256"]
        .as_str()
        .expect("serviceSha256")
        .to_owned();
    let contract_sha = ev0["contractSha256"]
        .as_str()
        .expect("contractSha256")
        .to_owned();

    // 先完成一次正常发送，用于验证后续身份撤销下既有动作仍只读可读。
    let (s_ok, t_ok) = post_at_view(
        &f,
        &view0,
        send_body(
            &f.session_id,
            &f.binding_token,
            "act_rev_existing_ok",
            "before revocation",
        ),
    )
    .await;
    assert_eq!(s_ok, StatusCode::OK, "initial send must succeed: {t_ok}");
    assert_eq!(f.service.prompt_posts(), 1);

    // 1. 写入操作级反例撤销（仅 send）
    f.store
        .with(|conn| {
            conn.execute(
                "INSERT INTO opencode_native_revocations \
                 (scope_kind, platform, launch_form, tui_sha256, service_sha256, contract_sha256, operation, reason_code, created_at_ms) \
                 VALUES ('operation', 'windows', ?1, ?2, ?3, ?4, 'send', 'OC_CONTRACT_ID_UNSUPPORTED', 1000)",
                rusqlite::params![launch_form, tui_sha, service_sha, contract_sha],
            )
            .expect("insert op revocation");
            Ok::<(), String>(())
        })
        .expect("store op revocation");

    let view_op = wait_view(&f.app, &f.home, &f.sources, &f.session_id).await;
    let ops_op = view_op["windowsAdmissionEvidence"]["operations"]
        .as_array()
        .unwrap();
    let send_op = ops_op.iter().find(|o| o["operation"] == "send").unwrap();
    let stop_op = ops_op
        .iter()
        .find(|o| o["operation"] == "stop_session")
        .unwrap();
    assert_eq!(
        send_op["allowed"], false,
        "revoked send must be disallowed in view"
    );
    assert_eq!(
        stop_op["allowed"], true,
        "other operation must stay allowed"
    );

    let (s_blk, t_blk) = post_at_view(
        &f,
        &view_op,
        send_body(
            &f.session_id,
            &f.binding_token,
            "act_rev_op_blocked",
            "must be blocked",
        ),
    )
    .await;
    assert_eq!(
        s_blk,
        StatusCode::CONFLICT,
        "revoked send must fail closed: {t_blk}"
    );
    assert_eq!(
        f.service.prompt_posts(),
        1,
        "revoked send must emit 0 new prompt writes"
    );

    // 2. 写入更高优先级的身份级反例撤销（覆盖所有操作）
    f.store
        .with(|conn| {
            conn.execute(
                "INSERT INTO opencode_native_revocations \
                 (scope_kind, platform, launch_form, tui_sha256, service_sha256, contract_sha256, operation, reason_code, created_at_ms) \
                 VALUES ('identity', 'windows', ?1, ?2, ?3, '', '', 'OC_GATE_SEMANTICS_UNPROVEN', 2000)",
                rusqlite::params![launch_form, tui_sha, service_sha],
            )
            .expect("insert identity revocation");
            Ok::<(), String>(())
        })
        .expect("store identity revocation");

    let view_id = wait_view(&f.app, &f.home, &f.sources, &f.session_id).await;
    for op in view_id["windowsAdmissionEvidence"]["operations"]
        .as_array()
        .unwrap()
    {
        let name = op["operation"].as_str().unwrap();
        let read_only = matches!(
            name,
            "read_messages" | "read_agents" | "read_inbox" | "read_pending"
        );
        if !read_only {
            assert_eq!(
                op["allowed"], false,
                "identity revocation must block {name} in view"
            );
        }
    }

    let (s_stop, t_stop) = post_at_view(
        &f,
        &view_id,
        stop_body(&f.session_id, &f.binding_token, "act_rev_id_stop_blocked"),
    )
    .await;
    assert_eq!(
        s_stop,
        StatusCode::CONFLICT,
        "identity revocation must block stop at runtime: {t_stop}"
    );
    assert_eq!(f.service.prompt_posts(), 1);

    // 既有已确认动作仍可只读回显（零重放）。
    let (s_ro, t_ro) = post_at_view(
        &f,
        &view_id,
        send_body(
            &f.session_id,
            &f.binding_token,
            "act_rev_existing_ok",
            "before revocation",
        ),
    )
    .await;
    assert_eq!(
        s_ro,
        StatusCode::OK,
        "existing action readback must remain intact: {t_ro}"
    );
    assert_eq!(json(&t_ro)["state"], "confirmed");
    assert_eq!(f.service.prompt_posts(), 1);
}

#[tokio::test]
async fn per_op_queue_legacy_missing_evidence_blocks_auto_dispatch() {
    let _serial = fixture_serial_guard().await;
    let f = production_case(Case::RegisteredA).await;
    let view = wait_view(&f.app, &f.home, &f.sources, &f.session_id).await;
    // 正常首条纯文本发送先确认成功，拿到已登记的本地队列作用域与动作账本形态。
    let (s1, t1) = post_at_view(
        &f,
        &view,
        send_body(&f.session_id, &f.binding_token, "act_q_legacy_seed", "seed"),
    )
    .await;
    assert_eq!(s1, StatusCode::OK, "{t1}");
    assert_eq!(f.service.prompt_posts(), 1);

    // 模拟迁移前遗留的排队行：三列回合证据均为 NULL；worker 与 flush 都绝不自动派发。
    f.store.with(|conn| {
        conn.execute(
            "INSERT INTO opencode_native_actions(action_id,device_id,session_id,service_id,runtime_pid,runtime_started_at_ms,directory,operation,payload_sha256,state,reason_code,created_at,updated_at) \
             SELECT 'act_q_legacy_null',device_id,session_id,service_id,runtime_pid,runtime_started_at_ms,directory,'send','sha-legacy','queued',NULL,created_at+1,updated_at+1 \
             FROM opencode_native_actions WHERE action_id='act_q_legacy_seed'",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO opencode_outbox(action_id,session_id,command_json,text_summary,attachment_count,previous_turn_id,started_turn_id,turn_terminal_evidence) \
             VALUES ('act_q_legacy_null',?1,'{}','legacy null evidence',0,NULL,NULL,NULL)",
            [&f.session_id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO opencode_windows_queue_actions(action_id,scope,route_version) \
             SELECT 'act_q_legacy_null',scope,route_version FROM opencode_windows_queue_actions WHERE action_id='act_q_legacy_seed'",
            [],
        )
        .unwrap();
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    let state: String = f.store.with(|conn| {
        conn.query_row(
            "SELECT state FROM opencode_native_actions WHERE action_id='act_q_legacy_null'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(
        state, "queued",
        "legacy row missing turn evidence must stay queued"
    );
    assert_eq!(
        f.service.prompt_posts(),
        1,
        "must not auto-dispatch legacy row"
    );
}

#[tokio::test]
async fn per_op_queue_direct_steer_without_outbox_row_is_rejected() {
    let _serial = fixture_serial_guard().await;
    let f = start_case(Case::RegisteredA).await;
    let (v_status, view) = fetch_view_json(&f.app, COOKIE, &f.session_id).await;
    assert_eq!(v_status, StatusCode::OK, "{view}");
    let cap = view["capabilityRevision"]
        .as_str()
        .expect("capabilityRevision")
        .to_owned();
    let obj = view["objectRevision"]
        .as_str()
        .expect("objectRevision")
        .to_owned();
    let steer_body = serde_json::json!({
        "actionId": "act_direct_steer_rejected",
        "sessionId": f.session_id,
        "bindingToken": f.binding_token,
        "operation": {
            "kind": "send",
            "text": "direct steer without outbox row",
            "clientMessageId": "msg_act_direct_steer_rejected",
            "delivery": "steer",
            "attachmentPaths": []
        }
    })
    .to_string();
    let (status, reply) = call(
        &f.app,
        req_with_revisions(COOKIE, steer_body, Some(&cap), Some(&obj), None),
    )
    .await;
    assert!(
        matches!(
            status,
            StatusCode::CONFLICT | StatusCode::FORBIDDEN | StatusCode::BAD_REQUEST
        ),
        "direct steer without outbox row must be rejected: {status} {reply}"
    );
    assert_eq!(
        f.service.prompt_posts(),
        0,
        "must produce zero upstream writes"
    );
}

#[tokio::test]
async fn rework_nullable_delivery_registered_a_sends_once() {
    let _serial = fixture_serial_guard().await;
    let f = production_case(Case::RegisteredA).await;
    // 用真实的 nullable `$ref` union 替换 prompt.delivery（其它字段沿用合成服务当前契约）。
    let mut contract = f.service.contract();
    contract["paths"]["/api/session/{sessionID}/prompt"]["post"]["requestBody"]["content"]
        ["application/json"]["schema"]["properties"]["delivery"] = json!({
        "anyOf": [
            { "$ref": "#/components/schemas/Session.Inbox.Delivery" },
            { "type": "null" }
        ]
    });
    f.service.set_contract(contract);

    let view = wait_view(&f.app, &f.home, &f.sources, &f.session_id).await;
    let send = view["windowsAdmissionEvidence"]["operations"]
        .as_array()
        .expect("operations array")
        .iter()
        .find(|op| op["operation"] == "send")
        .expect("send entry");
    assert_eq!(send["admissionRecorded"], false, "{send}");
    assert_eq!(send["contractSupported"], true, "{send}");
    assert_eq!(send["allowed"], true, "{send}");
    assert_eq!(
        view["operationDecisions"]["send"]["allowed"], true,
        "{view}"
    );

    let before_messages = f.service.state.messages.lock().unwrap().len();
    let action_id = "act_rework_nullable_delivery_ok";
    let (status, text) = post_at_view(
        &f,
        &view,
        send_body(&f.session_id, &f.binding_token, action_id, "hello nullable"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let body = json(&text);
    assert_eq!(body["state"], "confirmed", "{body}");
    assert_eq!(f.service.prompt_posts(), 1);
    assert_eq!(f.service.writes(), 1);
    let after_messages = f.service.state.messages.lock().unwrap();
    assert_eq!(after_messages.len(), before_messages + 1);
    assert!(
        after_messages
            .iter()
            .any(|msg| msg["id"].as_str() == Some("msg_act_rework_nullable_delivery_ok")),
        "formal message page must contain msg_<actionId>: {:?}",
        *after_messages
    );
}

#[tokio::test]
async fn rework_steer_only_nullable_delivery_rejects_send() {
    let _serial = fixture_serial_guard().await;
    let f = production_case(Case::RegisteredA).await;
    let mut contract = f.service.contract();
    contract["components"]["schemas"]["Session.Inbox.Delivery"]["enum"] = json!(["steer"]);
    contract["paths"]["/api/session/{sessionID}/prompt"]["post"]["requestBody"]["content"]
        ["application/json"]["schema"]["properties"]["delivery"] = json!({
        "anyOf": [
            { "$ref": "#/components/schemas/Session.Inbox.Delivery" },
            { "type": "null" }
        ]
    });
    f.service.set_contract(contract);

    let view = wait_view(&f.app, &f.home, &f.sources, &f.session_id).await;
    let send = view["windowsAdmissionEvidence"]["operations"]
        .as_array()
        .expect("operations array")
        .iter()
        .find(|op| op["operation"] == "send")
        .expect("send entry");
    assert_eq!(send["contractSupported"], false, "{send}");
    assert_eq!(send["allowed"], false, "{send}");
    assert_eq!(
        view["operationDecisions"]["send"]["allowed"], false,
        "{view}"
    );

    let (status, text) = post_at_view(
        &f,
        &view,
        send_body(
            &f.session_id,
            &f.binding_token,
            "act_rework_steer_only",
            "should reject",
        ),
    )
    .await;
    assert_ne!(status, StatusCode::OK, "{text}");
    assert_eq!(f.service.prompt_posts(), 0);
    assert_eq!(f.service.writes(), 0);
}

#[tokio::test]
async fn rework_missing_correlation_id_rejects_send() {
    let _serial = fixture_serial_guard().await;
    let f = production_case(Case::RegisteredA).await;
    let mut contract = f.service.contract();
    contract["paths"]["/api/session/{sessionID}/prompt"]["post"]["requestBody"]["content"]
        ["application/json"]["schema"]["properties"]["delivery"] = json!({
        "anyOf": [
            { "$ref": "#/components/schemas/Session.Inbox.Delivery" },
            { "type": "null" }
        ]
    });
    contract["paths"]["/api/session/{sessionID}/prompt"]["post"]["responses"]["200"]["content"]
        ["application/json"]["schema"] = json!({
        "type": "object",
        "properties": { "sessionID": { "type": "string" } }
    });
    f.service.set_contract(contract);

    let view = wait_view(&f.app, &f.home, &f.sources, &f.session_id).await;
    let send = view["windowsAdmissionEvidence"]["operations"]
        .as_array()
        .expect("operations array")
        .iter()
        .find(|op| op["operation"] == "send")
        .expect("send entry");
    assert_eq!(send["contractSupported"], false, "{send}");
    assert_eq!(send["allowed"], false, "{send}");
    assert_eq!(
        view["operationDecisions"]["send"]["allowed"], false,
        "{view}"
    );

    let (status, text) = post_at_view(
        &f,
        &view,
        send_body(
            &f.session_id,
            &f.binding_token,
            "act_rework_missing_id",
            "should reject",
        ),
    )
    .await;
    assert_ne!(status, StatusCode::OK, "{text}");
    assert_eq!(f.service.prompt_posts(), 0);
    assert_eq!(f.service.writes(), 0);
}

#[tokio::test]
async fn rework_recursive_ref_delivery_rejects_send() {
    let _serial = fixture_serial_guard().await;
    let f = production_case(Case::RegisteredA).await;
    let mut contract = f.service.contract();
    contract["components"]["schemas"]["DeliveryCycleA"] = json!({
        "anyOf": [
            { "$ref": "#/components/schemas/DeliveryCycleB" },
            { "type": "null" }
        ]
    });
    contract["components"]["schemas"]["DeliveryCycleB"] = json!({
        "$ref": "#/components/schemas/DeliveryCycleA"
    });
    contract["paths"]["/api/session/{sessionID}/prompt"]["post"]["requestBody"]["content"]
        ["application/json"]["schema"]["properties"]["delivery"] = json!({
        "$ref": "#/components/schemas/DeliveryCycleA"
    });
    f.service.set_contract(contract);

    let view = wait_view(&f.app, &f.home, &f.sources, &f.session_id).await;
    let send = view["windowsAdmissionEvidence"]["operations"]
        .as_array()
        .expect("operations array")
        .iter()
        .find(|op| op["operation"] == "send")
        .expect("send entry");
    assert_eq!(send["contractSupported"], false, "{send}");
    assert_eq!(send["allowed"], false, "{send}");
    assert_eq!(
        view["operationDecisions"]["send"]["allowed"], false,
        "{view}"
    );

    let (status, text) = post_at_view(
        &f,
        &view,
        send_body(
            &f.session_id,
            &f.binding_token,
            "act_rework_cycle_ref",
            "should reject",
        ),
    )
    .await;
    assert_ne!(status, StatusCode::OK, "{text}");
    assert_eq!(f.service.prompt_posts(), 0);
    assert_eq!(f.service.writes(), 0);
}

#[tokio::test]
async fn rework_f4_reserve_persists_revisions_atomically_on_valid_first_send() {
    let _serial = fixture_serial_guard().await;
    let f = production_case(Case::RegisteredA).await;
    let view = wait_view(&f.app, &f.home, &f.sources, &f.session_id).await;
    let expected_cap = view["capabilityRevision"]
        .as_str()
        .expect("capabilityRevision in view")
        .to_owned();
    assert!(!expected_cap.is_empty());

    // 稳定视图重复刷新后，合法首发仍恰好 1 次。
    let view2 = wait_view(&f.app, &f.home, &f.sources, &f.session_id).await;
    assert_eq!(
        view2["capabilityRevision"].as_str(),
        Some(expected_cap.as_str()),
        "stable refresh must keep capabilityRevision unchanged"
    );

    let action_id = "act_rework_f4_atomic_rev";
    let (status, text) = post_at_view(
        &f,
        &view2,
        send_body(&f.session_id, &f.binding_token, action_id, "hello f4"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let body = json(&text);
    assert_eq!(body["state"], "confirmed", "{body}");
    assert_eq!(f.service.prompt_posts(), 1);
    assert_eq!(f.service.writes(), 1);

    let stored_cap: Option<String> = f.store.with(|conn| {
        conn.query_row(
            "SELECT capability_revision FROM opencode_native_actions WHERE action_id = ?1",
            [action_id],
            |r| r.get(0),
        )
        .unwrap()
    });
    // G4：首发前 view2 尚无持久化路由（route_version=None）；认领 route_version=1 后，
    // 账本持久化的 capability_revision 必须与落定路由后的视图同口径，且与首发前不同。
    let view_after = wait_view(&f.app, &f.home, &f.sources, &f.session_id).await;
    let post_route_cap = view_after["capabilityRevision"]
        .as_str()
        .expect("post-route capabilityRevision in view");
    assert_eq!(
        stored_cap.as_deref(),
        Some(post_route_cap),
        "capability_revision must match post-route view revision (pre={expected_cap} post={post_route_cap})"
    );
    assert_ne!(
        post_route_cap, expected_cap,
        "route_version=None -> Some(1) should produce distinct capabilityRevision"
    );
}

#[tokio::test]
async fn rework_f4_rejects_stale_capability_revision_with_zero_writes() {
    let _serial = fixture_serial_guard().await;
    let f = production_case(Case::RegisteredA).await;
    let stale_view = wait_view(&f.app, &f.home, &f.sources, &f.session_id).await;

    // 契约变更后刷新，产生新的 capabilityRevision。
    let mut contract = f.service.contract();
    contract["paths"]["/api/session/{sessionID}/prompt"]["post"]["description"] =
        json!("contract-drift-f4");
    f.service.set_contract(contract);
    let fresh_view = wait_view(&f.app, &f.home, &f.sources, &f.session_id).await;
    assert_ne!(
        stale_view["capabilityRevision"], fresh_view["capabilityRevision"],
        "contract-only drift must rotate capabilityRevision"
    );

    let (status, text) = post_at_view(
        &f,
        &stale_view,
        send_body(
            &f.session_id,
            &f.binding_token,
            "act_rework_f4_stale_cap",
            "must not write",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{text}");
    assert!(
        text.contains("OC_BINDING_STALE"),
        "expected OC_BINDING_STALE, got {text}"
    );
    assert_eq!(f.service.prompt_posts(), 0);
    assert_eq!(f.service.writes(), 0);
}

fn seed_f5_assistant_reply(
    service: &SendService,
    reply_id: &str,
    parent_user_id: &str,
    finish: &str,
    completed: Option<i64>,
    interrupted: bool,
) {
    let mut messages = service.state.messages.lock().unwrap();
    let created = messages.len() as i64 + 1;
    let mut time = json!({ "created": created });
    if let Some(done) = completed {
        time["completed"] = json!(done);
    }
    let mut record = json!({
        "type": "assistant",
        "id": reply_id,
        "parentID": parent_user_id,
        "finish": finish,
        "time": time,
        "text": "ok",
    });
    if interrupted {
        record["interrupted"] = json!(true);
    }
    messages.push(record);
}

#[tokio::test]
async fn rework_f5_sequential_relay_waits_for_busy_confirmed_and_natural_end() {
    let _serial = fixture_serial_guard().await;
    // 子场景 A：原回合仍忙时入队；仅将 time.idle >= time.busy 而不给助手完成证据时，
    // 绝不得推导 natural_end 或自动派发首项。
    {
        let f = production_case(Case::RegisteredA).await;
        let sid = f.session_id.clone();
        let token = f.binding_token.clone();
        *f.service.state.session_activity.lock().unwrap() = Some(json!({"busy": 100, "idle": 99}));

        let rev = product_outbox(&f).await["revision"]
            .as_u64()
            .expect("outbox revision");
        let (status, text) = post_action(
            &f,
            json!({
                "actionId": "act_rework_f5_busy_pause",
                "sessionId": sid,
                "bindingToken": token,
                "operation": {"kind": "set_outbox_paused", "paused": true, "expectedRevision": rev}
            })
            .to_string(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "pause failed: {text}");
        let view = wait_view(&f.app, &f.home, &f.sources, &sid).await;
        let (status, text) = post_at_view(
            &f,
            &view,
            send_body(&sid, &token, "act_rework_f5_busy_a", "忙时入队"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "enqueue busy_a: {text}");
        assert_eq!(json(&text)["state"], "queued", "{text}");
        assert_eq!(f.service.prompt_posts(), 0, "暂停期间零派发");

        let rev = product_outbox(&f).await["revision"]
            .as_u64()
            .expect("outbox revision");
        let (status, text) = post_action(
            &f,
            json!({
                "actionId": "act_rework_f5_busy_resume",
                "sessionId": sid,
                "bindingToken": token,
                "operation": {"kind": "set_outbox_paused", "paused": false, "expectedRevision": rev}
            })
            .to_string(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "resume failed: {text}");
        tokio::time::sleep(Duration::from_millis(1600)).await;
        assert_eq!(f.service.prompt_posts(), 0, "原回合仍忙时恢复不得派发");

        // 仅翻转 time.idle >= time.busy（无助手完成证据）：保持 Unknown/Active，不得派发。
        *f.service.state.session_activity.lock().unwrap() = Some(json!({"busy": 100, "idle": 101}));
        tokio::time::sleep(Duration::from_millis(2400)).await;
        assert_eq!(
            f.service.prompt_posts(),
            0,
            "缺少正向助手终态证据时不得仅凭 time.idle >= time.busy 放行"
        );
    }

    // 子场景 B：无在途原回合（no_previous_proven）时暂停入队甲、乙、丙；
    // 恢复后严格按 甲 confirmed -> 甲自然结束 -> 乙 confirmed -> 乙自然结束 -> 丙 confirmed 接力。
    let f = production_case(Case::RegisteredA).await;
    let sid = f.session_id.clone();
    let token = f.binding_token.clone();
    *f.service.state.session_activity.lock().unwrap() = Some(json!({"busy": 100, "idle": 101}));

    let rev = product_outbox(&f).await["revision"]
        .as_u64()
        .expect("outbox revision");
    let (status, text) = post_action(
        &f,
        json!({
            "actionId": "act_rework_f5_pause",
            "sessionId": sid,
            "bindingToken": token,
            "operation": {"kind": "set_outbox_paused", "paused": true, "expectedRevision": rev}
        })
        .to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "pause failed: {text}");
    assert_eq!(f.service.prompt_posts(), 0);

    let view = wait_view(&f.app, &f.home, &f.sources, &sid).await;
    for (id, msg) in [
        ("act_rework_f5_a", "甲"),
        ("act_rework_f5_b", "乙"),
        ("act_rework_f5_c", "丙"),
    ] {
        let (status, text) = post_at_view(&f, &view, send_body(&sid, &token, id, msg)).await;
        assert_eq!(status, StatusCode::OK, "enqueue {id}: {text}");
        assert_eq!(json(&text)["state"], "queued", "{id}: {text}");
    }
    assert_eq!(f.service.prompt_posts(), 0, "暂停期间零派发");

    let rev = product_outbox(&f).await["revision"]
        .as_u64()
        .expect("outbox revision");
    let (status, text) = post_action(
        &f,
        json!({
            "actionId": "act_rework_f5_resume",
            "sessionId": sid,
            "bindingToken": token,
            "operation": {"kind": "set_outbox_paused", "paused": false, "expectedRevision": rev}
        })
        .to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "resume failed: {text}");

    // 模拟生产环境 lib.rs 每 COLLECT_CADENCE_MS = 2s 的后台观察采集节拍，
    // 防止三轮顺序接力总耗时超过 OBSERVATION_FRESH_MS (15s) 触发合法的新鲜度拒绝。
    f.sources.collect(&f.home).await;
    let a = wait_action_state(
        &f.app,
        "act_rework_f5_a",
        "confirmed",
        Duration::from_secs(15),
    )
    .await;
    assert_eq!(a["nativeId"], "msg_act_rework_f5_a");
    assert_eq!(f.service.prompt_posts(), 1, "只应派发甲");

    // 甲已 confirmed（但无回合自然结束证据）：乙不得被放行。
    f.sources.collect(&f.home).await;
    tokio::time::sleep(Duration::from_millis(1600)).await;
    assert_eq!(
        f.service.prompt_posts(),
        1,
        "confirmed 仅证明送达，不得释放乙"
    );

    // 甲回合自然结束（关联 msg_act_rework_f5_a）：放行乙。
    f.sources.collect(&f.home).await;
    seed_f5_assistant_reply(
        &f.service,
        "reply_rework_f5_a",
        "msg_act_rework_f5_a",
        "stop",
        Some(110),
        false,
    );
    let b = wait_action_state(
        &f.app,
        "act_rework_f5_b",
        "confirmed",
        Duration::from_secs(15),
    )
    .await;
    assert_eq!(b["nativeId"], "msg_act_rework_f5_b");
    assert_eq!(f.service.prompt_posts(), 2, "甲自然结束后应只放行乙");

    // 重复事件/继续等待：无乙终态时丙不得被放行。
    f.sources.collect(&f.home).await;
    tokio::time::sleep(Duration::from_millis(1600)).await;
    assert_eq!(f.service.prompt_posts(), 2, "乙未自然结束不得释放丙");

    // 乙回合自然结束：放行丙。
    f.sources.collect(&f.home).await;
    seed_f5_assistant_reply(
        &f.service,
        "reply_rework_f5_b",
        "msg_act_rework_f5_b",
        "stop",
        Some(120),
        false,
    );
    let c = wait_action_state(
        &f.app,
        "act_rework_f5_c",
        "confirmed",
        Duration::from_secs(15),
    )
    .await;
    assert_eq!(c["nativeId"], "msg_act_rework_f5_c");
    assert_eq!(f.service.prompt_posts(), 3, "乙自然结束后应放行丙");

    // 重复轮询零额外派发，顺序严格为甲 -> 乙 -> 丙。
    f.sources.collect(&f.home).await;
    tokio::time::sleep(Duration::from_millis(1600)).await;
    assert_eq!(f.service.prompt_posts(), 3, "完成后零额外派发");
    let bodies = f.service.prompt_bodies();
    let ids: Vec<&str> = bodies
        .iter()
        .filter_map(|b| b.get("id").and_then(Value::as_str))
        .collect();
    assert_eq!(
        ids,
        vec![
            "msg_act_rework_f5_a",
            "msg_act_rework_f5_b",
            "msg_act_rework_f5_c"
        ]
    );
}

#[tokio::test]
async fn rework_f5_busy_unpaused_native_queue_accepts_once() {
    let _serial = fixture_serial_guard().await;
    let f = production_case(Case::RegisteredA).await;
    let sid = f.session_id.clone();
    let token = f.binding_token.clone();

    // 忙时未暂停：原生 queue 受理 1 次，本地重复派发 0。
    *f.service.state.session_activity.lock().unwrap() = Some(json!({"busy": 200, "idle": 199}));
    let view = wait_view(&f.app, &f.home, &f.sources, &sid).await;
    let (status, text) = post_at_view(
        &f,
        &view,
        send_body(&sid, &token, "act_rework_f5_busy_native", "忙时原生入队"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "busy unpaused send: {text}");
    assert_eq!(json(&text)["state"], "confirmed", "{text}");
    assert_eq!(f.service.prompt_posts(), 1, "忙时未暂停应只受理 1 次");
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(f.service.prompt_posts(), 1, "本地队列不得重复派发");
}

#[tokio::test]
async fn rework_f5_interrupted_turn_blocks_successor() {
    let _serial = fixture_serial_guard().await;
    let f = production_case(Case::RegisteredA).await;
    let sid = f.session_id.clone();
    let token = f.binding_token.clone();

    // 无在途原回合时暂停排入甲、乙，恢复后只发甲；甲中断后乙永久不得续派。
    *f.service.state.session_activity.lock().unwrap() = Some(json!({"busy": 200, "idle": 201}));
    let rev = product_outbox(&f).await["revision"]
        .as_u64()
        .expect("outbox revision");
    let (status, text) = post_action(
        &f,
        json!({
            "actionId": "act_rework_f5_int_pause",
            "sessionId": sid,
            "bindingToken": token,
            "operation": {"kind": "set_outbox_paused", "paused": true, "expectedRevision": rev}
        })
        .to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "pause failed: {text}");

    let view = wait_view(&f.app, &f.home, &f.sources, &sid).await;
    for (id, msg) in [
        ("act_rework_f5_int_a", "甲-中断"),
        ("act_rework_f5_int_b", "乙-禁发"),
    ] {
        let (status, text) = post_at_view(&f, &view, send_body(&sid, &token, id, msg)).await;
        assert_eq!(status, StatusCode::OK, "enqueue {id}: {text}");
        assert_eq!(json(&text)["state"], "queued", "{id}: {text}");
    }

    let rev = product_outbox(&f).await["revision"]
        .as_u64()
        .expect("outbox revision");
    let (status, text) = post_action(
        &f,
        json!({
            "actionId": "act_rework_f5_int_resume",
            "sessionId": sid,
            "bindingToken": token,
            "operation": {"kind": "set_outbox_paused", "paused": false, "expectedRevision": rev}
        })
        .to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "resume failed: {text}");

    // 只发甲。
    let a = wait_action_state(
        &f.app,
        "act_rework_f5_int_a",
        "confirmed",
        Duration::from_secs(15),
    )
    .await;
    assert_eq!(a["nativeId"], "msg_act_rework_f5_int_a");
    assert_eq!(f.service.prompt_posts(), 1);

    // 甲被中断：乙绝对不得自动续派。
    seed_f5_assistant_reply(
        &f.service,
        "reply_rework_f5_int_a",
        "msg_act_rework_f5_int_a",
        "abort",
        None,
        true,
    );
    tokio::time::sleep(Duration::from_millis(2200)).await;
    assert_eq!(f.service.prompt_posts(), 1, "甲中断后乙绝不得自动续派");
}

#[tokio::test]
async fn rework_f6_end_to_end_settle_persists_revocation_and_rejects_after_restart() {
    let _serial = fixture_serial_guard().await;
    let f = production_case(Case::RegisteredA).await;
    let sid = f.session_id.clone();
    let token = f.binding_token.clone();

    let count_revocations =
        |store: &multi_agents_manager_lib::remote::pairing::DeviceStore| -> i64 {
            store.with(|conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM opencode_native_revocations",
                    [],
                    |r| r.get(0),
                )
                .expect("count revocations")
            })
        };

    // 1. 2xx 显式回显矛盾 messageID：经真实 settle -> record_verified_windows_revocation -> SQLite 落库。
    f.service.override_next_prompt_reply(
        StatusCode::OK,
        json!({
            "data": {
                "messageID": "msg_contradiction_999",
                "sessionID": sid,
            }
        }),
    );
    let view = wait_view(&f.app, &f.home, &f.sources, &sid).await;
    let (status, text) = post_at_view(
        &f,
        &view,
        send_body(&sid, &token, "act_rework_f6_revoke", "触发反例撤销"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "contradicting send action: {text}");
    let posts_after_contradiction = f.service.prompt_posts();
    assert_eq!(
        posts_after_contradiction, 1,
        "contradicting send text={text}"
    );

    // 核对 SQLite 撤销行字段与派发契约摘要完全一致（只读查询，无直接 SQL INSERT）。
    let rows: Vec<(String, String, String, String, String, String, String, String)> =
        f.state.store.with(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT scope_kind, platform, launch_form, tui_sha256, service_sha256, contract_sha256, operation, reason_code
                     FROM opencode_native_revocations",
                )
                .expect("prepare revocation query");
            stmt.query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                ))
            })
            .expect("query revocations")
            .collect::<Result<Vec<_>, _>>()
            .expect("collect revocations")
        });
    assert_eq!(rows.len(), 1, "应恰好写入 1 条持久撤销行: {rows:?}");
    let (scope, platform, launch_form, tui_sha, service_sha, contract_sha, operation, reason_code) =
        &rows[0];
    assert_eq!(scope, "operation");
    assert_eq!(platform, "windows");
    assert!(!launch_form.is_empty());
    assert!(!tui_sha.is_empty());
    assert!(!service_sha.is_empty());
    let expected_contract_sha: String = {
        use sha2::{Digest, Sha256};
        let mut canonical = f.service.state.contract.lock().unwrap().clone();
        canonical.sort_all_objects();
        let mut hasher = Sha256::new();
        hasher.update(serde_json::to_vec(&canonical).unwrap_or_default());
        hasher
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    };
    assert_eq!(
        contract_sha, &expected_contract_sha,
        "撤销行 contract_sha256 必须精确等于派发时核验的契约摘要"
    );
    assert_eq!(operation, "send");
    assert_eq!(reason_code, "OC_CONTRACT_ID_UNSUPPORTED");

    // 另一操作/其它组合不受影响：只读核对撤销表未命中，且视图中其它操作仍不被该原因码禁用。
    let other_count: i64 = f.state.store.with(|conn| {
        conn.query_row(
            "SELECT COUNT(*) FROM opencode_native_revocations
             WHERE (scope_kind = 'identity' AND platform = ?1 AND launch_form = ?2 AND tui_sha256 = ?3 AND service_sha256 = ?4)
                OR (platform = ?1 AND launch_form = ?2 AND tui_sha256 = ?3 AND service_sha256 = ?4 AND contract_sha256 = ?5 AND operation = 'stop_session')
                OR (platform = ?1 AND launch_form = ?2 AND tui_sha256 = 'other-tui-sha' AND service_sha256 = ?4 AND contract_sha256 = ?5 AND operation = 'send')",
            rusqlite::params![platform, launch_form, tui_sha, service_sha, contract_sha],
            |r| r.get(0),
        )
        .expect("count unrelated revocations")
    });
    assert_eq!(other_count, 0, "同组合其它操作或其它摘要组合不得被误撤销");

    // 3. 同一组合后续 send 必须被拒绝且零新增上游 POST。
    let (status, text) = post_at_view(
        &f,
        &view,
        send_body(&sid, &token, "act_rework_f6_after_revoke", "撤销后禁止发送"),
    )
    .await;
    assert_eq!(
        f.service.prompt_posts(),
        posts_after_contradiction,
        "撤销后不得继续向上游派发 send: status={status} text={text}"
    );
    assert!(
        status != StatusCode::OK || text.contains("OC_CONTRACT_ID_UNSUPPORTED"),
        "撤销后必须明确拒绝: status={status} text={text}"
    );

    // 4. 重启后同一组合仍被拒绝且零新增上游 POST。
    let f = f.restart_router().await;
    let sid = f.session_id.clone();
    let token = f.binding_token.clone();
    let view_after_restart = wait_view(&f.app, &f.home, &f.sources, &sid).await;
    assert_eq!(
        view_after_restart["capabilities"]["send"]["allowed"],
        json!(false),
        "重启后视图中 send 能力必须仍被撤销: {view_after_restart}"
    );
    let (status, text) = post_at_view(
        &f,
        &view_after_restart,
        send_body(
            &sid,
            &token,
            "act_rework_f6_after_restart",
            "重启后仍禁止发送",
        ),
    )
    .await;
    assert_eq!(
        f.service.prompt_posts(),
        posts_after_contradiction,
        "重启后撤销仍必须生效且零新增上游 POST: status={status} text={text}"
    );
    assert!(
        status != StatusCode::OK || text.contains("OC_CONTRACT_ID_UNSUPPORTED"),
        "重启后必须明确拒绝: status={status} text={text}"
    );
    drop(f);

    // 5. 独立夹具：非 2xx 拒绝（即使携带矛盾 messageID）不得写入任何撤销行。
    let f_refused = production_case(Case::RegisteredA).await;
    let sid = f_refused.session_id.clone();
    let token = f_refused.binding_token.clone();
    f_refused.service.override_next_prompt_reply(
        StatusCode::CONFLICT,
        json!({ "messageID": "msg_conflict_ignored" }),
    );
    let view = wait_view(&f_refused.app, &f_refused.home, &f_refused.sources, &sid).await;
    let (status, text) = post_at_view(
        &f_refused,
        &view,
        send_body(&sid, &token, "act_rework_f6_refused", "非2xx拒绝"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "refused send action: {text}");
    assert_eq!(f_refused.service.prompt_posts(), 1);
    assert_eq!(
        count_revocations(&f_refused.state.store),
        0,
        "非 2xx 拒绝绝不得写入持久撤销"
    );
}

// ============================================================
// G0 第二轮返工复现：queue_r2_（S1–S4 先红复现）
// 合成结构不含 parentID / parent_id / replyTo / turnID / turn_id
// ============================================================

fn queue_r2_terminal_records(
    assistant_id: &str,
    idle_id: &str,
    created: i64,
    outcome: &str,
) -> Vec<Value> {
    let mut assistant = json!({
        "id": assistant_id,
        "type": "assistant",
        "time": { "created": created, "completed": created + 10 },
        "content": [{ "type": "text", "text": "ok" }],
        "finish": if outcome == "interrupted" { "abort" } else { "stop" }
    });
    if outcome == "interrupted" {
        assistant["interrupted"] = json!(true);
    }
    vec![
        assistant,
        json!({
            "id": idle_id,
            "type": "idle",
            "time": { "created": created + 11 },
            "outcome": outcome
        }),
    ]
}

fn queue_r2_append_terminal(
    service: &SendService,
    assistant_id: &str,
    idle_id: &str,
    created: i64,
    outcome: &str,
) {
    let records = queue_r2_terminal_records(assistant_id, idle_id, created, outcome);
    for rec in &records {
        for forbidden in ["parentID", "parent_id", "replyTo", "turnID", "turn_id"] {
            assert!(
                rec.get(forbidden).is_none(),
                "queue_r2 synthetic terminal fixture must omit {forbidden}"
            );
        }
    }
    service.state.messages.lock().unwrap().extend(records);
}

fn queue_r2_action_diag(f: &FirstSendFixture, action_id: &str) -> String {
    f.store.with(|conn| {
        let act = conn
            .query_row(
                "SELECT state, COALESCE(reason_code,''), COALESCE(native_id,'')
                 FROM opencode_native_actions
                 WHERE action_id = ?1",
                [action_id],
                |r| {
                    Ok(format!(
                        "action={action_id} state={} reason={} native_id={}",
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .unwrap_or_else(|e| format!("action={action_id} <missing: {e}>"));
        let ob = conn
            .query_row(
                "SELECT COALESCE(started_turn_id,''),
                        COALESCE(previous_turn_id,''),
                        COALESCE(turn_terminal_evidence,'')
                 FROM opencode_outbox
                 WHERE action_id = ?1",
                [action_id],
                |r| {
                    Ok(format!(
                        "started_turn={} prev_turn={} turn_term={}",
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .unwrap_or_else(|_| "outbox=<none>".to_string());
        format!("{act} {ob}")
    })
}

async fn queue_r2_wait_window_view(
    f: &FirstSendFixture,
    sid: &str,
    window_identity: &str,
) -> Value {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("session_id", sid)
        .append_pair("windowIdentity", window_identity)
        .finish();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        f.sources.collect(&f.home).await;
        let (status, text) = call(
            &f.app,
            opencode_http::req(
                "GET",
                &format!("/m/api/v1/opencode/view?{query}"),
                Some(COOKIE),
                None,
            ),
        )
        .await;
        if status == StatusCode::OK {
            return json(&text);
        }
        assert!(
            Instant::now() < deadline,
            "window {window_identity} view not ready: {status} {text}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn queue_r2_s1_consecutive_sends_after_natural_end_no_parent_id() {
    let _serial = fixture_serial_guard().await;
    let f = production_case(Case::RegisteredA).await;
    let sid = f.session_id.clone();
    let token = f.binding_token.clone();
    *f.service.state.session_activity.lock().unwrap() = Some(json!({"busy": 100, "idle": 101}));

    // 1. 首条发送：必须成功 confirmed。
    let view = wait_view(&f.app, &f.home, &f.sources, &sid).await;
    let (status, text) = post_at_view(
        &f,
        &view,
        send_body(&sid, &token, "act_queue_r2_s1_1", "第一条消息"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "s1 first send failed: {text}");
    let first = json(&text);
    assert_eq!(
        first["state"], "confirmed",
        "s1 first send must confirm: {text}"
    );
    assert_eq!(f.service.prompt_posts(), 1);

    // 模拟真实回合结束：无 parentID/parent_id/replyTo/turnID/turn_id 的 assistant + idle(succeeded)。
    queue_r2_append_terminal(
        &f.service,
        "msg_r2_s1_assistant_1",
        "msg_r2_s1_idle_1",
        105,
        "succeeded",
    );
    *f.service.state.session_activity.lock().unwrap() = Some(json!({"busy": 102, "idle": 116}));
    f.sources.collect(&f.home).await;
    let view_after_1 = wait_view(&f.app, &f.home, &f.sources, &sid).await;

    // 1b. 插入一次切 Plan 预检失败（模拟 S1：非法智能体在预检阶段被拒并落 not_sent，不留 unconfirmed），再重试成功（不创建发送队列项）。
    let (agent_fail_status, agent_fail_text) = post_at_view(
        &f,
        &view_after_1,
        json!({
            "actionId": "act_queue_r2_s1_agent_fail",
            "sessionId": sid,
            "bindingToken": token,
            "operation": {"kind": "set_agent", "agent": "nonexistent-agent"}
        })
        .to_string(),
    )
    .await;
    eprintln!(
        "[queue_r2_s1] agent_fail status={agent_fail_status} body={agent_fail_text} diag={}",
        queue_r2_action_diag(&f, "act_queue_r2_s1_agent_fail")
    );
    f.service
        .state
        .emit_agent_switch_record
        .store(true, Ordering::SeqCst);
    let view_retry_agent = wait_view(&f.app, &f.home, &f.sources, &sid).await;
    let (agent_ok_status, agent_ok_text) = post_at_view(
        &f,
        &view_retry_agent,
        json!({
            "actionId": "act_queue_r2_s1_agent_ok",
            "sessionId": sid,
            "bindingToken": token,
            "operation": {"kind": "set_agent", "agent": "agent-b"}
        })
        .to_string(),
    )
    .await;
    eprintln!(
        "[queue_r2_s1] agent_ok status={agent_ok_status} body={agent_ok_text} diag={}",
        queue_r2_action_diag(&f, "act_queue_r2_s1_agent_ok")
    );

    // 2. 第二条发送：同会话在无 parentID 终态后再次主动发送，必须直发成功而非滞留 queued。
    let view_2 = wait_view(&f.app, &f.home, &f.sources, &sid).await;
    let (status2, text2) = post_at_view(
        &f,
        &view_2,
        send_body(&sid, &token, "act_queue_r2_s1_2", "第二条消息"),
    )
    .await;
    eprintln!(
        "[queue_r2_s1] send_1={} send_2_status={status2} send_2_body={text2} send_2={} prompt_posts={} writes={}",
        queue_r2_action_diag(&f, "act_queue_r2_s1_1"),
        queue_r2_action_diag(&f, "act_queue_r2_s1_2"),
        f.service.prompt_posts(),
        f.service.writes(),
    );
    assert_eq!(status2, StatusCode::OK, "s1 second send HTTP: {text2}");
    let second = json(&text2);
    assert_eq!(
        second["state"], "confirmed",
        "s1 second send after natural end (no parentID) must confirm, not stall: {text2}; diag1={}; diag2={}",
        queue_r2_action_diag(&f, "act_queue_r2_s1_1"),
        queue_r2_action_diag(&f, "act_queue_r2_s1_2"),
    );

    // 3. 第三条发送：再补无 parentID 终态后继续发送。
    queue_r2_append_terminal(
        &f.service,
        "msg_r2_s1_assistant_2",
        "msg_r2_s1_idle_2",
        130,
        "succeeded",
    );
    *f.service.state.session_activity.lock().unwrap() = Some(json!({"busy": 120, "idle": 141}));
    f.sources.collect(&f.home).await;
    let view_3 = wait_view(&f.app, &f.home, &f.sources, &sid).await;
    let (status3, text3) = post_at_view(
        &f,
        &view_3,
        send_body(&sid, &token, "act_queue_r2_s1_3", "第三条消息"),
    )
    .await;
    eprintln!(
        "[queue_r2_s1] send_3_status={status3} send_3_body={text3} send_3={} prompt_posts={}",
        queue_r2_action_diag(&f, "act_queue_r2_s1_3"),
        f.service.prompt_posts(),
    );
    assert_eq!(status3, StatusCode::OK, "s1 third send HTTP: {text3}");
    assert_eq!(
        json(&text3)["state"],
        "confirmed",
        "s1 third send must confirm: {text3}; diag3={}",
        queue_r2_action_diag(&f, "act_queue_r2_s1_3"),
    );
    assert_eq!(f.service.prompt_posts(), 3);
}

#[tokio::test]
async fn queue_r2_s2_stop_continue_answer_then_send() {
    let _serial = fixture_serial_guard().await;
    let f = production_case(Case::RegisteredA).await;
    let sid = f.session_id.clone();
    let token = f.binding_token.clone();

    // 原回合忙碌 -> 停止回合（必须带 view["objectRevision"]）。
    *f.service.state.session_activity.lock().unwrap() = Some(json!({"busy": 200, "idle": 199}));
    let view_busy = wait_view(&f.app, &f.home, &f.sources, &sid).await;
    let cap_busy = view_busy["capabilityRevision"]
        .as_str()
        .expect("busy capabilityRevision");
    let obj_busy = view_busy["objectRevision"].as_str();
    let (stop_status, stop_text) = call(
        &f.app,
        req_with_revisions(
            COOKIE,
            json!({
                "actionId": "act_queue_r2_s2_stop",
                "sessionId": sid,
                "bindingToken": token,
                "operation": {"kind": "stop_session"}
            })
            .to_string(),
            Some(cap_busy),
            obj_busy,
            None,
        ),
    )
    .await;
    eprintln!(
        "[queue_r2_s2] stop status={stop_status} body={stop_text} diag={}",
        queue_r2_action_diag(&f, "act_queue_r2_s2_stop")
    );
    assert_eq!(stop_status, StatusCode::OK, "s2 stop HTTP: {stop_text}");

    // 停止后明确变为已结束/空闲，再发新消息 1。
    queue_r2_append_terminal(
        &f.service,
        "msg_r2_s2_assistant_0",
        "msg_r2_s2_idle_0",
        201,
        "interrupted",
    );
    *f.service.state.session_activity.lock().unwrap() = Some(json!({"busy": 200, "idle": 212}));
    f.sources.collect(&f.home).await;
    let view_1 = wait_view(&f.app, &f.home, &f.sources, &sid).await;
    let (s1_status, s1_text) = post_at_view(
        &f,
        &view_1,
        send_body(&sid, &token, "act_queue_r2_s2_new_1", "停止后新消息"),
    )
    .await;
    eprintln!(
        "[queue_r2_s2] new_1 status={s1_status} body={s1_text} diag={}",
        queue_r2_action_diag(&f, "act_queue_r2_s2_new_1")
    );
    assert_eq!(s1_status, StatusCode::OK, "s2 new_1 HTTP: {s1_text}");
    assert_eq!(
        json(&s1_text)["state"],
        "confirmed",
        "s2 new_1 must confirm: {s1_text}"
    );
    assert_eq!(f.service.prompt_posts(), 1);

    // 新回合发起 Questions 表单并回答成功。
    f.service.seed_permission(&sid);
    f.service.state.form_mode.store(true, Ordering::SeqCst);
    *f.service.state.form_status.lock().unwrap() = "pending".to_string();
    f.sources.collect(&f.home).await;
    let view_form = wait_view(&f.app, &f.home, &f.sources, &sid).await;
    let form_item = view_form["pending"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["kind"] == "form")
        .expect("s2 form pending item must exist");
    let (ans_status, ans_text) = post_at_view(
        &f,
        &view_form,
        json!({
            "actionId": "act_queue_r2_s2_answer",
            "sessionId": sid,
            "bindingToken": token,
            "operation": {
                "kind": "answer",
                "formId": "frm-lane",
                "contextToken": form_item["context_token"],
                "answers": {"q0": {"kind": "text", "value": "blue"}}
            }
        })
        .to_string(),
    )
    .await;
    eprintln!(
        "[queue_r2_s2] answer status={ans_status} body={ans_text} diag={}",
        queue_r2_action_diag(&f, "act_queue_r2_s2_answer")
    );
    assert_eq!(ans_status, StatusCode::OK, "s2 answer HTTP: {ans_text}");
    assert_eq!(
        json(&ans_text)["state"],
        "confirmed",
        "s2 answer must confirm: {ans_text}"
    );
    f.service.state.form_mode.store(false, Ordering::SeqCst);
    *f.service.state.pending_owner.lock().unwrap() = None;

    // 回答后无 parentID 自然结束，再发新消息 2。
    queue_r2_append_terminal(
        &f.service,
        "msg_r2_s2_assistant_1",
        "msg_r2_s2_idle_1",
        220,
        "succeeded",
    );
    *f.service.state.session_activity.lock().unwrap() = Some(json!({"busy": 215, "idle": 231}));
    f.sources.collect(&f.home).await;
    let view_2 = wait_view(&f.app, &f.home, &f.sources, &sid).await;
    let (s2_status, s2_text) = post_at_view(
        &f,
        &view_2,
        send_body(&sid, &token, "act_queue_r2_s2_new_2", "回答后继续发送"),
    )
    .await;
    eprintln!(
        "[queue_r2_s2] new_2 status={s2_status} body={s2_text} diag1={} diag2={} prompt_posts={} writes={}",
        queue_r2_action_diag(&f, "act_queue_r2_s2_new_1"),
        queue_r2_action_diag(&f, "act_queue_r2_s2_new_2"),
        f.service.prompt_posts(),
        f.service.writes(),
    );
    assert_eq!(s2_status, StatusCode::OK, "s2 new_2 HTTP: {s2_text}");
    assert_eq!(
        json(&s2_text)["state"], "confirmed",
        "s2 new_2 after answer + natural end (no parentID) must confirm: {s2_text}; diag1={}; diag2={}",
        queue_r2_action_diag(&f, "act_queue_r2_s2_new_1"),
        queue_r2_action_diag(&f, "act_queue_r2_s2_new_2"),
    );
    assert_eq!(f.service.prompt_posts(), 2);
}

#[tokio::test]
async fn queue_r2_s3_idle_immediate_send_and_busy_relay_no_parent_id() {
    let _serial = fixture_serial_guard().await;
    let f = production_case(Case::RegisteredA).await;
    let sid = f.session_id.clone();
    let token = f.binding_token.clone();

    // 同一忙碌原回合下暂停，排入甲、乙、丙。
    f.service
        .seed_user_message("msg_r2_s3_origin", "原忙碌回合");
    *f.service.state.session_activity.lock().unwrap() = Some(json!({"busy": 300, "idle": 299}));
    let rev = product_outbox(&f).await["revision"]
        .as_u64()
        .expect("outbox revision");
    let (p_status, p_text) = post_action(
        &f,
        json!({
            "actionId": "act_queue_r2_s3_pause",
            "sessionId": sid,
            "bindingToken": token,
            "operation": {"kind": "set_outbox_paused", "paused": true, "expectedRevision": rev}
        })
        .to_string(),
    )
    .await;
    assert_eq!(p_status, StatusCode::OK, "s3 pause: {p_text}");
    let view = wait_view(&f.app, &f.home, &f.sources, &sid).await;
    for (id, msg) in [
        ("act_queue_r2_s3_a", "甲"),
        ("act_queue_r2_s3_b", "乙"),
        ("act_queue_r2_s3_c", "丙"),
    ] {
        let (st, tx) = post_at_view(&f, &view, send_body(&sid, &token, id, msg)).await;
        assert_eq!(st, StatusCode::OK, "s3 enqueue {id}: {tx}");
        assert_eq!(json(&tx)["state"], "queued", "s3 enqueue {id}: {tx}");
    }
    assert_eq!(f.service.prompt_posts(), 0);

    // 恢复本地派发：原回合仍忙 -> 0。
    let rev = product_outbox(&f).await["revision"]
        .as_u64()
        .expect("outbox revision");
    let (r_status, r_text) = post_action(
        &f,
        json!({
            "actionId": "act_queue_r2_s3_resume",
            "sessionId": sid,
            "bindingToken": token,
            "operation": {"kind": "set_outbox_paused", "paused": false, "expectedRevision": rev}
        })
        .to_string(),
    )
    .await;
    assert_eq!(r_status, StatusCode::OK, "s3 resume: {r_text}");
    f.sources.collect(&f.home).await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(f.service.prompt_posts(), 0, "仍忙时恢复不得派发");

    // 仅变空闲（无终态记录）-> 仍 0。
    *f.service.state.session_activity.lock().unwrap() = Some(json!({"busy": 300, "idle": 301}));
    f.sources.collect(&f.home).await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(
        f.service.prompt_posts(),
        0,
        "仅 time.idle >= time.busy 不得派发"
    );

    // 缺页（非空 cursor）即使有终态也不得自动接力。
    *f.service.state.messages_cursor.lock().unwrap() = Some("cursor-page-gap".to_string());
    queue_r2_append_terminal(
        &f.service,
        "msg_r2_s3_assistant_0",
        "msg_r2_s3_idle_0",
        305,
        "succeeded",
    );
    f.sources.collect(&f.home).await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    eprintln!(
        "[queue_r2_s3] after_gap prompt_posts={} a={}",
        f.service.prompt_posts(),
        queue_r2_action_diag(&f, "act_queue_r2_s3_a")
    );
    assert_eq!(f.service.prompt_posts(), 0, "缺页时不得触发自动接力");

    // 清除缺页游标，此时原回合已有无 parentID 的 assistant + idle(succeeded) 完整自然结束证据。
    *f.service.state.messages_cursor.lock().unwrap() = None;
    f.sources.collect(&f.home).await;
    let deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline && f.service.prompt_posts() == 0 {
        f.sources.collect(&f.home).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    eprintln!(
        "[queue_r2_s3] after_origin_end prompt_posts={} a={} b={} c={} outbox={}",
        f.service.prompt_posts(),
        queue_r2_action_diag(&f, "act_queue_r2_s3_a"),
        queue_r2_action_diag(&f, "act_queue_r2_s3_b"),
        queue_r2_action_diag(&f, "act_queue_r2_s3_c"),
        product_outbox(&f).await,
    );
    assert_eq!(
        f.service.prompt_posts(),
        1,
        "原回合无 parentID 自然结束后应只放行甲 1 次; a={}",
        queue_r2_action_diag(&f, "act_queue_r2_s3_a"),
    );

    // 乙必须等待甲自然结束；甲中断/失败时不得释放乙。
    let _a = wait_action_state(
        &f.app,
        "act_queue_r2_s3_a",
        "confirmed",
        Duration::from_secs(10),
    )
    .await;
    f.sources.collect(&f.home).await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(f.service.prompt_posts(), 1, "甲 confirmed 未结束不得放行乙");

    // 甲无 parentID 自然结束 -> 期望放行乙。
    queue_r2_append_terminal(
        &f.service,
        "msg_r2_s3_assistant_a",
        "msg_r2_s3_idle_a",
        320,
        "succeeded",
    );
    f.sources.collect(&f.home).await;
    let deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline && f.service.prompt_posts() < 2 {
        f.sources.collect(&f.home).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    eprintln!(
        "[queue_r2_s3] after_a_end prompt_posts={} a={} b={} c={}",
        f.service.prompt_posts(),
        queue_r2_action_diag(&f, "act_queue_r2_s3_a"),
        queue_r2_action_diag(&f, "act_queue_r2_s3_b"),
        queue_r2_action_diag(&f, "act_queue_r2_s3_c"),
    );
    assert_eq!(f.service.prompt_posts(), 2, "甲自然结束后应放行乙");

    // 乙无 parentID 自然结束 -> 期望放行丙。
    let _b = wait_action_state(
        &f.app,
        "act_queue_r2_s3_b",
        "confirmed",
        Duration::from_secs(10),
    )
    .await;
    queue_r2_append_terminal(
        &f.service,
        "msg_r2_s3_assistant_b",
        "msg_r2_s3_idle_b",
        340,
        "succeeded",
    );
    f.sources.collect(&f.home).await;
    let deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline && f.service.prompt_posts() < 3 {
        f.sources.collect(&f.home).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert_eq!(f.service.prompt_posts(), 3, "乙自然结束后应放行丙");
}

#[tokio::test]
async fn queue_r2_s3_negative_interrupt_and_failed_no_relay() {
    let _serial = fixture_serial_guard().await;
    for outcome in ["interrupted", "failed"] {
        let f = production_case(Case::RegisteredA).await;
        let sid = f.session_id.clone();
        let token = f.binding_token.clone();
        let orig_id = format!("msg_r2_s3_neg_origin_{outcome}");
        let a_id = format!("act_queue_r2_s3_neg_{outcome}_a");
        f.service.seed_user_message(&orig_id, "原回合");
        *f.service.state.session_activity.lock().unwrap() = Some(json!({"busy": 400, "idle": 399}));
        let rev = product_outbox(&f).await["revision"]
            .as_u64()
            .expect("outbox revision");
        let (p_status, p_text) = post_action(
            &f,
            json!({
                "actionId": format!("act_queue_r2_s3_neg_pause_{outcome}"),
                "sessionId": sid,
                "bindingToken": token,
                "operation": {"kind": "set_outbox_paused", "paused": true, "expectedRevision": rev}
            })
            .to_string(),
        )
        .await;
        assert_eq!(p_status, StatusCode::OK, "{outcome} pause: {p_text}");
        let view = wait_view(&f.app, &f.home, &f.sources, &sid).await;
        let (enq_st, enq_tx) =
            post_at_view(&f, &view, send_body(&sid, &token, &a_id, "禁发项")).await;
        assert_eq!(enq_st, StatusCode::OK, "{outcome} enqueue: {enq_tx}");
        assert_eq!(json(&enq_tx)["state"], "queued");

        let rev = product_outbox(&f).await["revision"]
            .as_u64()
            .expect("outbox revision");
        let (r_status, r_text) = post_action(
            &f,
            json!({
                "actionId": format!("act_queue_r2_s3_neg_resume_{outcome}"),
                "sessionId": sid,
                "bindingToken": token,
                "operation": {"kind": "set_outbox_paused", "paused": false, "expectedRevision": rev}
            })
            .to_string(),
        )
        .await;
        assert_eq!(r_status, StatusCode::OK, "{outcome} resume: {r_text}");

        queue_r2_append_terminal(
            &f.service,
            &format!("msg_r2_s3_neg_ast_{outcome}"),
            &format!("msg_r2_s3_neg_idle_{outcome}"),
            405,
            outcome,
        );
        *f.service.state.session_activity.lock().unwrap() = Some(json!({"busy": 400, "idle": 416}));
        f.sources.collect(&f.home).await;
        tokio::time::sleep(Duration::from_millis(1200)).await;
        assert_eq!(
            f.service.prompt_posts(),
            0,
            "{outcome} 终态绝不得触发自动接力; diag={}",
            queue_r2_action_diag(&f, &a_id)
        );
    }
}

#[tokio::test]
async fn queue_r2_s4_switch_session_and_rebind_not_sent() {
    use multi_agents_manager_lib::services::opencode_native::types::NativeOperationId;
    let _serial = fixture_serial_guard().await;
    let f = production_case(Case::RegisteredA).await;
    let sid = f.session_id.clone();
    let token_a = f.binding_token.clone();
    *f.service.state.session_activity.lock().unwrap() = Some(json!({"busy": 500, "idle": 501}));

    // 同一套服务、账本与 Router 下增加第二个真实隔离窗口 B。
    let mut window_b = WindowProcess::spawn(
        fixture_executable(),
        &f.home,
        "queue-r2-s4-window-b",
        &sid,
        &f.directory,
        ServiceTarget::Ordinary {
            endpoint: f.service.endpoint().to_string(),
        },
    )
    .await;
    window_b.wait_registration(&f.home).await;
    register_fixture_window(&mut window_b, &f.sources, None);
    let deadline = Instant::now() + Duration::from_secs(20);
    let (identity_a, identity_b) = loop {
        f.sources.collect(&f.home).await;
        let (status, text) = call(
            &f.app,
            opencode_http::req("GET", "/m/api/v1/sessions", Some(COOKIE), None),
        )
        .await;
        if status == StatusCode::SERVICE_UNAVAILABLE
            && json(&text)["error"].as_str() == Some("board_snapshot_unavailable")
            && json(&text)["retryable"].as_bool() == Some(true)
        {
            assert!(Instant::now() < deadline, "双窗看板持续不可用：{text}");
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        }
        assert_eq!(status, StatusCode::OK, "双窗看板必须可读：{text}");
        let cards = json(&text);
        let arr = cards["sessions"].as_array().unwrap();
        let a = arr
            .iter()
            .find(|card| {
                card["id"] == sid && card["pid"].as_u64() == Some(u64::from(f.window.pid()))
            })
            .and_then(|card| card["windowIdentity"].as_str());
        let b = arr
            .iter()
            .find(|card| {
                card["id"] == sid && card["pid"].as_u64() == Some(u64::from(window_b.pid()))
            })
            .and_then(|card| card["windowIdentity"].as_str());
        if let (Some(ia), Some(ib)) = (a, b) {
            break (ia.to_string(), ib.to_string());
        }
        assert!(Instant::now() < deadline, "双窗 A/B 未投影到看板：{text}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_ne!(identity_a, identity_b, "双窗必须各有独立 identity");
    f.state
        .opencode_native
        .set_windows_operation_evidence_for_tests(
            window_b.pid(),
            std::process::id(),
            false,
            &[NativeOperationId::Send],
        );

    // 双窗期间分别读 A/B，任一明确选择都不能把发送效果限制到单窗。
    for (identity, action) in [
        (&identity_a, "act_s4_shared_a"),
        (&identity_b, "act_s4_shared_b"),
    ] {
        let shared = queue_r2_wait_window_view(&f, &sid, identity).await;
        assert_eq!(shared["routeReasonCode"], "OC_WINDOW_SCOPE_SHARED");
        assert_eq!(shared["capabilities"]["read_messages"]["allowed"], true);
        assert_eq!(shared["operationDecisions"]["send"]["allowed"], false);
        let (status, text) = post_at_view(
            &f,
            &shared,
            send_body(
                &sid,
                shared["bindingToken"].as_str().unwrap(),
                action,
                "拒绝",
            ),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{text}");
        assert_eq!(json(&text)["reasonCode"], "OC_WINDOW_SCOPE_SHARED");
        assert_eq!(f.service.prompt_posts(), 0);
    }
    window_b.kill();
    // B 退出后 A 的新意图正常发送，旧意图不能自动补投。
    let view_a1 = queue_r2_wait_window_view(&f, &sid, &identity_a).await;
    let (s1_st, s1_tx) = post_at_view(
        &f,
        &view_a1,
        send_body(&sid, &token_a, "act_queue_r2_s4_a1", "A窗第一条"),
    )
    .await;
    assert_eq!(s1_st, StatusCode::OK, "s4 a1 HTTP: {s1_tx}");
    assert_eq!(json(&s1_tx)["state"], "confirmed", "s4 a1: {s1_tx}");
    queue_r2_append_terminal(
        &f.service,
        "msg_r2_s4_assistant_a1",
        "msg_r2_s4_idle_a1",
        505,
        "succeeded",
    );
    *f.service.state.session_activity.lock().unwrap() = Some(json!({"busy": 502, "idle": 516}));

    assert_eq!(f.service.prompt_posts(), 1, "退窗不得补投旧动作");

    // 3. 切回窗口 A 发新消息。
    let view_a2 = queue_r2_wait_window_view(&f, &sid, &identity_a).await;
    let (s2_st, s2_tx) = post_at_view(
        &f,
        &view_a2,
        send_body(&sid, &token_a, "act_queue_r2_s4_a2", "切回A窗新消息"),
    )
    .await;
    eprintln!(
        "[queue_r2_s4] back_to_a status={s2_st} body={s2_tx} a1={} a2={} prompt_posts={}",
        queue_r2_action_diag(&f, "act_queue_r2_s4_a1"),
        queue_r2_action_diag(&f, "act_queue_r2_s4_a2"),
        f.service.prompt_posts(),
    );

    // 4. 在同一会话核对 rebind_outbox 预检失败（not_sent / precheck_failed）后不留下幽灵控制锁或阻塞队列。
    let rev = product_outbox(&f).await["revision"]
        .as_u64()
        .expect("outbox revision");
    let (p_st, p_tx) = post_action(
        &f,
        json!({
            "actionId": "act_queue_r2_s4_pause",
            "sessionId": sid,
            "bindingToken": token_a,
            "operation": {"kind": "set_outbox_paused", "paused": true, "expectedRevision": rev}
        })
        .to_string(),
    )
    .await;
    assert_eq!(p_st, StatusCode::OK, "s4 pause: {p_tx}");
    let view_p = queue_r2_wait_window_view(&f, &sid, &identity_a).await;
    let (q_st, q_tx) = post_at_view(
        &f,
        &view_p,
        send_body(&sid, &token_a, "act_queue_r2_s4_queued", "待重绑项"),
    )
    .await;
    assert_eq!(q_st, StatusCode::OK, "s4 enqueue: {q_tx}");
    let outbox_before_rb = product_outbox(&f).await;
    let queued_row_rev = outbox_before_rb["items"]
        .as_array()
        .and_then(|items| {
            items
                .iter()
                .find(|item| item["actionId"] == "act_queue_r2_s4_queued")
                .and_then(|item| item["rowRevision"].as_str())
        })
        .expect("s4 queued rowRevision");
    let cap_p = view_p["capabilityRevision"]
        .as_str()
        .expect("s4 pause capabilityRevision");
    let (rb_st, rb_tx) = call(
        &f.app,
        req_with_revisions(
            COOKIE,
            json!({
                "actionId": "act_queue_r2_s4_rebind",
                "sessionId": sid,
                "bindingToken": "stale-wrong-binding-token",
                "operation": {"kind": "rebind_outbox", "targetActionId": "act_queue_r2_s4_queued"}
            })
            .to_string(),
            Some(cap_p),
            None,
            Some(queued_row_rev),
        ),
    )
    .await;
    let outbox_after_rb = product_outbox(&f).await;
    let rb_body = json(&rb_tx);
    let rb_items = outbox_after_rb["items"]
        .as_array()
        .expect("s4 outbox items");
    eprintln!(
        "[queue_r2_s4] rebind status={rb_st} body={rb_tx} diag={} outbox={outbox_after_rb}",
        queue_r2_action_diag(&f, "act_queue_r2_s4_rebind"),
    );
    // R6 补强断言：
    // 1. 重绑操作进入预期拒绝/未发状态，不产生幽灵队列项；
    assert!(
        rb_st != StatusCode::OK || rb_body["state"] == "not_sent",
        "s4 rebind must be rejected or not_sent: status={rb_st} body={rb_tx}"
    );
    assert!(
        rb_items
            .iter()
            .all(|item| item["actionId"] != "act_queue_r2_s4_rebind"),
        "s4 failed rebind must not create a new sendable queue item: {outbox_after_rb}"
    );
    // 2. 原始待发项仍存在且内容未变；
    let orig_queued = rb_items
        .iter()
        .find(|item| item["actionId"] == "act_queue_r2_s4_queued")
        .expect("s4 original queued item must remain after failed rebind");
    assert_eq!(
        orig_queued["state"], "queued",
        "original item stays queued: {orig_queued}"
    );
    // 3. 确定未发出的控制动作不得锁住队列；
    assert!(
        rb_items
            .iter()
            .all(|item| item["state"] != "unconfirmed" && item["state"] != "dispatching"),
        "s4 rejected rebind must not leave queue locked: {outbox_after_rb}"
    );

    // 断言切回 A 的新消息必须 confirmed（不得卡在 queued 或 OC_ACTION_CONFLICT）。
    assert_eq!(s2_st, StatusCode::OK, "s4 back_to_a HTTP: {s2_tx}");
    assert_eq!(
        json(&s2_tx)["state"],
        "confirmed",
        "s4 back_to_a must confirm, not stall: {s2_tx}; a1={}; a2={}",
        queue_r2_action_diag(&f, "act_queue_r2_s4_a1"),
        queue_r2_action_diag(&f, "act_queue_r2_s4_a2"),
    );
}

#[tokio::test]
async fn queue_r2_g4_first_unrouted_window_enqueue_then_idle_send() {
    let _serial = fixture_serial_guard().await;
    let f = production_case(Case::RegisteredA).await;
    let sid = f.session_id.clone();
    let token = f.binding_token.clone();
    // 明确空闲，且当前窗口尚未建立任何持久化路由（route_version = None）。
    *f.service.state.session_activity.lock().unwrap() = Some(json!({"busy": 100, "idle": 101}));

    // 先暂停本地派发，让全新未建路由窗口的首条消息直接进入 queued。
    let rev0 = product_outbox(&f).await["revision"]
        .as_u64()
        .expect("outbox revision");
    let (p_st, p_tx) = post_action(
        &f,
        json!({
            "actionId": "act_g4_first_pause",
            "sessionId": sid,
            "bindingToken": token,
            "operation": {"kind": "set_outbox_paused", "paused": true, "expectedRevision": rev0}
        })
        .to_string(),
    )
    .await;
    assert_eq!(p_st, StatusCode::OK, "g4 pause: {p_tx}");

    let view_pre_route = wait_view(&f.app, &f.home, &f.sources, &sid).await;
    let cap_pre_route = view_pre_route["capabilityRevision"]
        .as_str()
        .expect("pre-route capabilityRevision")
        .to_string();
    let (q_st, q_tx) = post_at_view(
        &f,
        &view_pre_route,
        send_body(&sid, &token, "act_g4_first_queued", "首条即排队"),
    )
    .await;
    assert_eq!(q_st, StatusCode::OK, "g4 first enqueue HTTP: {q_tx}");
    assert_eq!(json(&q_tx)["state"], "queued", "g4 first enqueue: {q_tx}");
    assert_eq!(f.service.prompt_posts(), 0, "暂停入队不得写出");

    // 路由落定后重新读取视图，验证冻结能力修订与视图同口径。
    let view_post_route = wait_view(&f.app, &f.home, &f.sources, &sid).await;
    let cap_post_route = view_post_route["capabilityRevision"]
        .as_str()
        .expect("post-route capabilityRevision")
        .to_string();
    let frozen_cap: Option<String> = f.state.store.with(|conn| {
        conn.query_row(
            "SELECT frozen_capability_revision FROM opencode_outbox WHERE action_id='act_g4_first_queued'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(
        frozen_cap.as_deref(),
        Some(cap_post_route.as_str()),
        "首条未建路由窗口入队后，frozen_capability_revision 必须与落定 route_version=1 后的视图一致（pre={cap_pre_route} post={cap_post_route}）"
    );
    assert_ne!(
        cap_post_route, cap_pre_route,
        "route_version=None -> Some(1) 必须产出不同的 capabilityRevision"
    );

    // 恢复派发后，首条行必须能立即正常派发并 confirmed（仅投递 1 次，无 F4 修订漂移拒绝）。
    let rev1 = product_outbox(&f).await["revision"]
        .as_u64()
        .expect("outbox revision after enqueue");
    let (r_st, r_tx) = post_action(
        &f,
        json!({
            "actionId": "act_g4_first_resume",
            "sessionId": sid,
            "bindingToken": token,
            "operation": {"kind": "set_outbox_paused", "paused": false, "expectedRevision": rev1}
        })
        .to_string(),
    )
    .await;
    assert_eq!(r_st, StatusCode::OK, "g4 resume: {r_tx}");
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline && f.service.prompt_posts() == 0 {
        f.sources.collect(&f.home).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(
        f.service.prompt_posts(),
        1,
        "g4 first queued row must deliver exactly once after resume"
    );
    let diag = queue_r2_action_diag(&f, "act_g4_first_queued");
    assert!(
        diag.contains("state=confirmed"),
        "g4 first queued row must confirm after resume: {diag}"
    );
}

#[tokio::test]
async fn queue_r2_g5_set_agent_precheck_matrix_no_queue_no_lock() {
    let _serial = fixture_serial_guard().await;
    let f = production_case(Case::RegisteredA).await;
    let sid = f.session_id.clone();
    let token = f.binding_token.clone();

    // 1. 忙态切换模式：precheck 拒绝为 409 OC_ACTION_CONFLICT（账本落 not_sent / precheck_failed），不产生队列项。
    *f.service.state.session_activity.lock().unwrap() = Some(json!({"busy": 200, "idle": 199}));
    let view_busy = wait_view(&f.app, &f.home, &f.sources, &sid).await;
    let (busy_st, busy_tx) = post_at_view(
        &f,
        &view_busy,
        json!({
            "actionId": "act_g5_agent_busy",
            "sessionId": sid,
            "bindingToken": token,
            "operation": {"kind": "set_agent", "agent": "agent-b"}
        })
        .to_string(),
    )
    .await;
    assert_eq!(busy_st, StatusCode::CONFLICT, "g5 busy HTTP: {busy_tx}");
    assert_eq!(
        json(&busy_tx)["reasonCode"],
        "OC_ACTION_CONFLICT",
        "g5 busy reason: {busy_tx}"
    );
    assert!(
        queue_r2_action_diag(&f, "act_g5_agent_busy")
            .contains("state=not_sent reason=precheck_failed"),
        "g5 busy ledger state: {}",
        queue_r2_action_diag(&f, "act_g5_agent_busy")
    );
    assert_eq!(
        product_outbox(&f).await["items"].as_array().unwrap().len(),
        0,
        "模式失败不得产生队列项"
    );

    // 2. 持续空闲但选择不存在/非 primary 的智能体：precheck 拒绝，零队列项。
    *f.service.state.session_activity.lock().unwrap() = Some(json!({"busy": 200, "idle": 205}));
    let view_idle = wait_view(&f.app, &f.home, &f.sources, &sid).await;
    let (bad_st, bad_tx) = post_at_view(
        &f,
        &view_idle,
        json!({
            "actionId": "act_g5_agent_unknown",
            "sessionId": sid,
            "bindingToken": token,
            "operation": {"kind": "set_agent", "agent": "agent-missing"}
        })
        .to_string(),
    )
    .await;
    assert!(
        bad_st == StatusCode::CONFLICT || bad_st == StatusCode::BAD_REQUEST,
        "g5 unknown agent HTTP: {bad_st} {bad_tx}"
    );
    assert!(
        queue_r2_action_diag(&f, "act_g5_agent_unknown")
            .contains("state=not_sent reason=precheck_failed"),
        "g5 unknown ledger state: {}",
        queue_r2_action_diag(&f, "act_g5_agent_unknown")
    );
    assert_eq!(
        product_outbox(&f).await["items"].as_array().unwrap().len(),
        0,
        "非法智能体不得产生队列项"
    );

    // 3. 持续空闲且选择合法 primary 智能体：切换成功，且不锁住后续普通发送。
    f.service
        .state
        .emit_agent_switch_record
        .store(true, Ordering::SeqCst);
    let view_ok = wait_view(&f.app, &f.home, &f.sources, &sid).await;
    let (ok_st, ok_tx) = post_at_view(
        &f,
        &view_ok,
        json!({
            "actionId": "act_g5_agent_ok",
            "sessionId": sid,
            "bindingToken": token,
            "operation": {"kind": "set_agent", "agent": "agent-b"}
        })
        .to_string(),
    )
    .await;
    assert_eq!(ok_st, StatusCode::OK, "g5 ok HTTP: {ok_tx}");
    let ok_state = json(&ok_tx)["state"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert!(
        matches!(ok_state.as_str(), "confirmed" | "settled"),
        "g5 ok must settle or confirm (not just != not_sent): {ok_tx}"
    );
    assert_eq!(
        product_outbox(&f).await["items"].as_array().unwrap().len(),
        0,
        "模式切换不得产生队列项"
    );

    let view_send = wait_view(&f.app, &f.home, &f.sources, &sid).await;
    let (agents_st, agents_tx) = call(&f.app, agents_request(&sid, &token)).await;
    assert_eq!(agents_st, StatusCode::OK, "g5 agents HTTP: {agents_tx}");
    assert_eq!(
        json(&agents_tx)["current"].as_str(),
        Some("agent-b"),
        "g5 agents endpoint must reflect switched agent-b: {agents_tx}"
    );
    let (send_st, send_tx) = post_at_view(
        &f,
        &view_send,
        send_body(&sid, &token, "act_g5_after_agent_send", "切模式后正常发送"),
    )
    .await;
    assert_eq!(send_st, StatusCode::OK, "g5 send HTTP: {send_tx}");
    assert_eq!(json(&send_tx)["state"], "confirmed", "g5 send: {send_tx}");
    assert_eq!(
        f.service.prompt_posts(),
        1,
        "g5 send must post exactly once"
    );
}

#[tokio::test]
async fn opencode_266_auto_dispatch_and_idle_prioritize_e2e() {
    let _serial = fixture_serial_guard().await;

    // 场景 A：OpenCode 2.6.6 真实 assistant（无 time.completed / finish）+ 独立 idle:succeeded
    // 忙时入队 → 零上游 POST → 真实自然结束 → 后台 flush_outbox_scoped 自动派发到 confirmed。
    {
        let f = production_case(Case::RegisteredA).await;
        let sid = f.session_id.clone();
        let token = f.binding_token.clone();

        *f.service.state.session_activity.lock().unwrap() = Some(json!({"busy": 300, "idle": 299}));
        f.service.state.messages.lock().unwrap().push(json!({
            "type": "user",
            "id": "u_266_1",
            "time": { "created": 300 },
            "text": "第一轮"
        }));

        let rev = product_outbox(&f).await["revision"]
            .as_u64()
            .expect("outbox revision");
        let (st, tx) = post_action(
            &f,
            json!({
                "actionId": "act_266_a_pause",
                "sessionId": sid,
                "bindingToken": token,
                "operation": {"kind": "set_outbox_paused", "paused": true, "expectedRevision": rev}
            })
            .to_string(),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "pause failed: {tx}");

        let view = wait_view(&f.app, &f.home, &f.sources, &sid).await;
        let (st, tx) = post_at_view(
            &f,
            &view,
            send_body(&sid, &token, "act_266_a_msg", "2.6.6 自动续派"),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "enqueue failed: {tx}");
        assert_eq!(json(&tx)["state"], "queued", "{tx}");
        assert_eq!(f.service.prompt_posts(), 0, "忙时暂停期间零 POST");

        let rev = product_outbox(&f).await["revision"]
            .as_u64()
            .expect("outbox revision");
        let (st, tx) = post_action(
            &f,
            json!({
                "actionId": "act_266_a_resume",
                "sessionId": sid,
                "bindingToken": token,
                "operation": {"kind": "set_outbox_paused", "paused": false, "expectedRevision": rev}
            })
            .to_string(),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "resume failed: {tx}");
        tokio::time::sleep(Duration::from_millis(800)).await;
        assert_eq!(f.service.prompt_posts(), 0, "仍忙时不得派发");

        // 模拟 OpenCode 2.6.6 真实自然结束：assistant 无 time.completed/finish + idle:succeeded
        {
            let mut msgs = f.service.state.messages.lock().unwrap();
            msgs.push(json!({
                "type": "assistant",
                "id": "a_266_1",
                "time": { "created": 305 },
                "text": "完成回复"
            }));
            msgs.push(json!({
                "type": "idle",
                "id": "i_266_1",
                "time": { "created": 315 },
                "outcome": "succeeded"
            }));
        }
        *f.service.state.session_activity.lock().unwrap() = Some(json!({"busy": 300, "idle": 320}));
        f.sources.collect(&f.home).await;

        let settled = wait_action_state(
            &f.app,
            "act_266_a_msg",
            "confirmed",
            Duration::from_secs(15),
        )
        .await;
        assert_eq!(settled["nativeId"], "msg_act_266_a_msg");
        assert_eq!(
            f.service.prompt_posts(),
            1,
            "2.6.6 natural_end 后必须自动派发且仅 POST 1 次"
        );
    }

    // 场景 B：前序同设备已放弃的 unconfirmed 行 + 回合中断后新回合完成：
    // 排队消息保持 queued 并更新等待原因（覆盖 OC_ACTION_CONFLICT），
    // 用户在空闲态点击「立即发送」（PrioritizeOutbox(Idle)）后应干净送达 confirmed。
    {
        let f = production_case(Case::RegisteredA).await;
        let sid = f.session_id.clone();
        let token = f.binding_token.clone();

        *f.service.state.session_activity.lock().unwrap() = Some(json!({"busy": 400, "idle": 420}));
        {
            let mut msgs = f.service.state.messages.lock().unwrap();
            msgs.push(json!({
                "type": "user",
                "id": "u_266_b1",
                "time": { "created": 400 },
                "text": "中断回合"
            }));
            msgs.push(json!({
                "type": "assistant",
                "id": "a_266_b1",
                "time": { "created": 405 },
                "interrupted": true
            }));
            msgs.push(json!({
                "type": "user",
                "id": "u_266_b2",
                "time": { "created": 410 },
                "text": "恢复回合"
            }));
            msgs.push(json!({
                "type": "assistant",
                "id": "a_266_b2",
                "time": { "created": 415 },
                "text": "已回复"
            }));
            msgs.push(json!({
                "type": "idle",
                "id": "i_266_b2",
                "time": { "created": 418 },
                "outcome": "succeeded"
            }));
        }
        let rev = product_outbox(&f).await["revision"]
            .as_u64()
            .expect("outbox revision");
        let (st, tx) = post_action(
            &f,
            json!({
                "actionId": "act_266_b_pause",
                "sessionId": sid,
                "bindingToken": token,
                "operation": {"kind": "set_outbox_paused", "paused": true, "expectedRevision": rev}
            })
            .to_string(),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "pause failed: {tx}");

        let view = wait_view(&f.app, &f.home, &f.sources, &sid).await;
        let (st, tx) = post_at_view(
            &f,
            &view,
            send_body(&sid, &token, "act_266_b_target", "立即发送目标"),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "enqueue failed: {tx}");
        assert_eq!(json(&tx)["state"], "queued", "{tx}");

        // 模拟瞬态 OC_ACTION_CONFLICT 原因码写入，并固定一个不匹配的 previous_turn_id
        // 以确保后台 flush 保持 queued（尊重 P0-1，不自动派发）并将 OC_ACTION_CONFLICT 覆盖为 turn_end_unconfirmed；
        // 同时写入同设备同 scope 的前序 user_abandoned unconfirmed 行，验证其不阻断立即发送。
        f.state.store.with(|conn| {
            let now = chrono::Utc::now().timestamp_millis();
            let (dev_id, svc_id, rt_pid, rt_started, dir): (String, String, i64, i64, String) = conn
                .query_row(
                    "SELECT device_id, service_id, runtime_pid, runtime_started_at_ms, directory \
                     FROM opencode_native_actions WHERE action_id='act_266_b_target'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .expect("read target metadata");
            let (target_seq, target_scope, target_route_ver): (i64, String, Option<i64>) = conn
                .query_row(
                    "SELECT o.seq, x.scope, x.route_version \
                     FROM opencode_outbox o \
                     JOIN opencode_windows_queue_actions x ON x.action_id=o.action_id \
                     WHERE o.action_id='act_266_b_target'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .expect("read target outbox/scope");
            conn.execute(
                "INSERT INTO opencode_native_actions(action_id,device_id,session_id,service_id,runtime_pid,runtime_started_at_ms,directory,operation,payload_sha256,state,reason_code,created_at,updated_at) \
                 VALUES ('act_266_b_prev',?1,?2,?3,?4,?5,?6,'send','hash-prev','unconfirmed','user_abandoned',?7,?7)",
                rusqlite::params![dev_id, sid, svc_id, rt_pid, rt_started, dir, now - 1000],
            )
            .expect("insert abandoned prev");
            conn.execute(
                "INSERT INTO opencode_outbox(seq,action_id,session_id,command_json,text_summary,attachment_count) \
                 VALUES (?1,'act_266_b_prev',?2,NULL,'prev',0)",
                rusqlite::params![target_seq - 1, sid],
            )
            .expect("insert abandoned prev outbox");
            conn.execute(
                "INSERT INTO opencode_windows_queue_actions(action_id,scope,route_version) VALUES ('act_266_b_prev',?1,?2)",
                rusqlite::params![target_scope, target_route_ver],
            )
            .expect("insert abandoned prev scope");
            conn.execute(
                "UPDATE opencode_outbox SET previous_turn_id='busy:399', turn_terminal_evidence=NULL WHERE action_id='act_266_b_target'",
                [],
            )
            .expect("set unmatched previous_turn_id");
            conn.execute(
                "UPDATE opencode_native_actions SET reason_code='OC_ACTION_CONFLICT' WHERE action_id='act_266_b_target'",
                [],
            )
            .expect("set transient OC_ACTION_CONFLICT");
        });
        // 等待后台 flush 刷新等待原因（OC_ACTION_CONFLICT 应被真实原因覆盖）
        let rev = product_outbox(&f).await["revision"]
            .as_u64()
            .expect("outbox revision");
        let (st, tx) = post_action(
            &f,
            json!({
                "actionId": "act_266_b_resume",
                "sessionId": sid,
                "bindingToken": token,
                "operation": {"kind": "set_outbox_paused", "paused": false, "expectedRevision": rev}
            })
            .to_string(),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "resume failed: {tx}");
        let mut reason_after_flush: Option<String>;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            f.sources.collect(&f.home).await;
            reason_after_flush = f.state.store.with(|conn| {
                conn.query_row(
                    "SELECT reason_code FROM opencode_native_actions WHERE action_id='act_266_b_target'",
                    [],
                    |r| r.get(0),
                )
                .expect("query reason_code")
            });
            if reason_after_flush.as_deref() != Some("OC_ACTION_CONFLICT")
                || tokio::time::Instant::now() >= deadline
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        let diag: (String, Option<String>, Option<String>, Option<String>) =
            f.state.store.with(|conn| {
                conn.query_row(
                    "SELECT a.state, a.reason_code, o.previous_turn_id, o.turn_terminal_evidence \
                     FROM opencode_native_actions a JOIN opencode_outbox o ON o.action_id=a.action_id \
                     WHERE a.action_id='act_266_b_target'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .expect("query diag")
            });
        assert_ne!(
            reason_after_flush.as_deref(),
            Some("OC_ACTION_CONFLICT"),
            "flush_outbox_scoped must overwrite transient OC_ACTION_CONFLICT; diag={diag:?}"
        );

        let view_idle = wait_view_runtime_state(&f, &sid, "idle").await;
        let cap_rev = view_idle["capabilityRevision"]
            .as_str()
            .expect("capabilityRevision")
            .to_owned();
        let row_rev = wait_outbox_row_revision(&f, "act_266_b_target").await;
        let (p_st, p_tx) = call(
            &f.app,
            req_with_revisions(
                COOKIE,
                prioritize_outbox_body_with_state(
                    &sid,
                    &token,
                    "act_266_b_prioritize",
                    "act_266_b_target",
                    "idle",
                ),
                Some(&cap_rev),
                None,
                Some(&row_rev),
            ),
        )
        .await;
        assert_eq!(p_st, StatusCode::OK, "idle prioritize HTTP failed: {p_tx}");
        assert_eq!(
            json(&p_tx)["state"],
            "settled",
            "idle prioritize control action must settle cleanly: {p_tx}"
        );
        let dispatched = wait_action_state(
            &f.app,
            "act_266_b_target",
            "confirmed",
            Duration::from_secs(15),
        )
        .await;
        assert_eq!(dispatched["nativeId"], "msg_act_266_b_target");
        assert_eq!(
            f.service.prompt_posts(),
            1,
            "idle prioritize must POST exactly once"
        );
    }
}
