#![cfg_attr(
    not(any(test, feature = "native-queue-reader-tests")),
    allow(unused_variables)
)]

//! Windows Codex App 纯文本路由的**唯一生产编排入口**（M2 dev 原生优先）。
//!
//! 设计依据：
//! - `docs/engineering/decisions/2026-12-09-codex-native-task4-5-dev-routing-design.md`
//!   §2「共享判定与按需证据」、§3「GET、POST、持久动作和最终写入」；
//! - `docs/engineering/plans/2026-12-09-codex-windows-native-dev-a-to-a.md` §2
//!   路由契约矩阵。
//!
//! # 职责边界
//!
//! 本模块是**唯一**把 `select_windows_codex_app_text_route` 的
//! `Need(FactRequest)` 循环接到真实生产事实上的地方。GET `/session-send-info` 与
//! POST `/session-send` 共用 [`evaluate_windows_codex_text`]，绝不在 handler 里
//! 各写一套排序。
//!
//! - 纯策略（`codex_app_text_route`）不读 SQLite、不启动 reader、不找 PID；
//! - 本编排层只做「取证」：设置快照、设备批准、共享写门、宿主代际、R6 绑定/忙闲/
//!   水系、IPC 逐操作证据。**不签持久票、不派发、不写账本**；
//! - 被排除的通道可以通过调用计数断言「实际未被调用」（策略只在
//!   `Need(Ipc)` 时才请求 IPC 事实）。
//!
//! # 线程模型
//!
//! 本模块的函数全部是**同步**的：读者子进程（2.5s 级预算）、宿主/CLI 冷探测
//! （377MB SHA-256）都是阻塞调用。HTTP handler 必须把整个编排放进
//! `tokio::task::spawn_blocking`；本模块内部**不跨 `.await` 持任何 SQLite 锁**。
//!
//! # 票据取舍（GET 签出的 `IssuedTicket` 不落库）
//!
//! GET 侧对 `desktop_ipc` 签出的不透明 ticket **不写入任何票据表**，POST 侧也
//! **不校验**它。理由与总纲 D24(b) 一致：任何写进持久票据表的 offer 都会构成
//! 「已登记动作事实」，反而使「动作尚未登记」这一豁免前提失效；Legacy IPC 在设计
//! §3.3 也明确「不新增票」。`actionId` 由服务端签发只为满足客户端
//! 「actionId + actionTicket 成对透传」的既有契约，不是授权凭据。
//!
//! # 诚实申报的取证缺口
//!
//! 1. **设置 epoch**：本仓没有对外暴露「专用 dev 设置 epoch」的生产读取器
//!    （`WindowsCodexDevRuntime` 的 epoch 只被专用 Tauri 上下文持有）。GET offer
//!    与 POST 复核因此使用同一未取证哨兵 [`SETTINGS_EPOCH_UNPROVEN`]。
//! 2. **IPC 原票代际**：`codex_actions` 行不持久化签发时的宿主/连接代际，
//!    已登记 IPC 动作的原路核对只能用**当前**代际回填（等价于不比较代际）。
//!    原生队列原票的宿主/包/CLI 代际是真实持久化的，照常严格比较。

#[cfg(any(test, feature = "native-queue-reader-tests"))]
use std::sync::Mutex;

#[cfg(any(test, feature = "native-queue-reader-tests"))]
use crate::remote::codex_app_text_route::REASON_THREAD_BUSY;
use crate::remote::codex_app_text_route::{
    assembly_from_absent_evidence, select_windows_codex_app_text_route, AbsentProofEvidence,
    AssemblyState, AssemblyUnavailable, BarrierClear, CodexAppSession, CommonFacts, DeviceApproval,
    DispatchIntent, Fact, FactRequest, FormalBindingFacts, FormalHistoryProof, IdleProof, IpcFacts,
    IpcFreshIdle, IpcNoPending, IpcPeerFacts, IpcSendEvidence, NativeAssembly, NativeCliFacts,
    NativeFacts, NativePerOpEvidence, NativeTicketPin, NotPaused, OfficialHostFacts,
    OrdinaryWindowsDevRef, OriginalOffer, R6Facts, R6Stage, RuntimePolicyRef, ScopedDevRef,
    SessionForm, SettingsSnapshot, StoreScopeFacts, TextRoute, TextRouteDecision, ThreadApproval,
    ThreadKeyRef, VerifiedDevice, WindowsCodexTextInput, WriteGateOpen, REASON_ACTION_UNRESOLVED,
    REASON_CAPABILITY_UNAVAILABLE, REASON_CAPABILITY_UNVERIFIED, REASON_DATA_ROOT_NOT_ISOLATED,
    REASON_DEVICE_NOT_APPROVED, REASON_ENV_INACTIVE, REASON_FORMAL_HISTORY_UNAVAILABLE,
    REASON_NOT_APP_SESSION, REASON_OFFICIAL_HOST_MISSING, REASON_PACKAGE_CLI_UNVERIFIED,
    REASON_QUEUE_PAUSED, REASON_ROUTE_CHANGED, REASON_SETTINGS_UNAVAILABLE,
    REASON_THREAD_IDLE_UNPROVEN, REASON_THREAD_NOT_APPROVED, REASON_TICKET_STORE_UNAVAILABLE,
    REASON_WRITE_GATED,
};
use crate::remote::server::RemoteState;
use crate::session::Session;

/// 设置 epoch 的未取证哨兵（见模块文档缺口 1）。`0` 不冒充任何真实世代；
/// GET/POST 两侧一致使用，等价于 epoch 不参与判据。
pub(crate) const SETTINGS_EPOCH_UNPROVEN: u64 = 0;

/// `Need(FactRequest)` 循环的硬上限（Shared → Native/Ipc 至多 3 轮）。
const MAX_EVIDENCE_ROUNDS: usize = 3;

// ============================================================
// 对外结论
// ============================================================

/// GET 侧服务端签出的票据（`desktop_ipc` 兼容路由专用；**不落库**，见模块文档）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IssuedTicket {
    pub action_id: String,
    pub token: String,
    pub ttl_ms: i64,
}

/// 一次编排结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WindowsTextEvaluation {
    /// 可发：携带最终路由与（若适用）服务端签发的票据。
    Route {
        route: TextRoute,
        ticket: Option<IssuedTicket>,
    },
    /// 拒绝：精确 reasonCode（不签票、不给替代路线）。
    Refused { reason_code: &'static str },
}

impl WindowsTextEvaluation {
    fn refused(reason_code: &'static str) -> Self {
        Self::Refused { reason_code }
    }
}

/// 路由名（wire 值；与既有 `desktop_native_queue` / `desktop_ipc` 逐字一致）。
pub(crate) fn route_wire(route: TextRoute) -> &'static str {
    match route {
        TextRoute::NativeQueue => "desktop_native_queue",
        TextRoute::DesktopIpc => "desktop_ipc",
    }
}

/// 原生队列「路由已选、投递链未接通」的统一运行态码（HTTP 层投影 503）。
///
/// M2 dev 交付范围是**路由策略接线**：原生投递执行链（冻结事务/restriction/CLI/
/// 结案）仍由 M1 候选分支承载，专用 dev 监听未挂该分支。编排层因此不伪造
/// 原生投递回执，POST 明确返回本码（零投递、零写）。
#[allow(dead_code)]
pub(crate) const NATIVE_DELIVERY_PENDING: &str = "nq_delivery_unavailable";

// ============================================================
// 运行策略与环境投影
// ============================================================

#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)]
enum OwnedRuntime {
    ScopedDev {
        scope_id: String,
        approved_thread: String,
    },
    /// 普通 Windows dev 的可信运行态：scope 来自启动装配，目标来自本次动作绑定。
    ///
    /// 与 `ScopedDev` 的关键差别：**不**固定 A。`bound_thread` 是请求会话 ID ——
    /// 它在编排层是**候选**，真正的目标证明仍由策略的共享门（形态/设备批准/
    /// 正式绑定/读者）逐项核对；请求字段本身不构成授权。
    OrdinaryWindowsDev {
        scope_id: String,
        bound_thread: String,
    },
    DevEnvironmentOff,
    Legacy,
}

/// 当前进程的运行策略（纯编译/运行态判据，不读请求）。
///
/// 专用 listener 已在服务 = `ScopedDev`。scope id 与
/// `assemble_scoped_dev_services` 同源（`codex-native-dev:<A>`）。
///
/// **A 的来源**：专用 dev 的会话源只返回批准的 A（`a_session_source`），
/// 请求里的 `session_id` 必须命中该源才可能走到本编排层，因此
/// `session.id == 批准 A` 是**由数据源结构保证**的，不是请求自报。
///
/// 即便如此，这里仍优先取**显式登记的批准事实**
/// （`server::windows_codex_native_dev_approved_account`）：
/// * 它来自 `ScopedDevPolicy`，而 policy 的 `approved_thread_id` 已由
///   `ScopedDevStartupPermit` 复核；把结构性保证写成显式事实，避免将来
///   有人改动会话源时这条校验静默失效（纵深防御，不依赖单一不变量）；
/// * `scope_id` 也就用启动时登记的**真实值**，而不是在此重新拼一个格式串
///   （票据/代际绑定要的是同一个值，拼串会漂移）。
fn detect_runtime(session: &Session) -> OwnedRuntime {
    #[cfg(all(windows, any(test, feature = "native-queue-reader-tests")))]
    if let Some(test) = test_facts() {
        return match test.runtime {
            TestRuntime::ScopedDev {
                scope_id,
                approved_thread,
            } => OwnedRuntime::ScopedDev {
                scope_id,
                approved_thread,
            },
            TestRuntime::DevEnvironmentOff => OwnedRuntime::DevEnvironmentOff,
            TestRuntime::Legacy => OwnedRuntime::Legacy,
        };
    }
    #[cfg(all(windows, feature = "windows-codex-dev-scope"))]
    {
        if let Some((approved_thread, scope_id)) =
            crate::remote::server::windows_codex_native_dev_approved_account()
        {
            return OwnedRuntime::ScopedDev {
                scope_id,
                approved_thread,
            };
        }
        // 监听已就绪但批准事实缺失：这是启动装配的**异常中间态**（serve_listener
        // 在发布 ready 之前就写入批准事实）。此时不得用 `session.id` 顶替批准 A，
        // 如实落到下方「非专用」分支，由策略按环境未启用拒绝。
    }
    // 普通 Windows dev 的可信运行态：只由启动装配登记（`install_runtime`），
    // 不从 Cookie/请求/端口/feature 名构造。未装配 ⇒ 落回下方 legacy/policy 判定。
    #[cfg(all(
        windows,
        any(feature = "codex-native-queue-core", all(debug_assertions, test))
    ))]
    if let Some(runtime) = crate::remote::ordinary_dev_native_send::runtime() {
        let _ = runtime;
        return OwnedRuntime::OrdinaryWindowsDev {
            scope_id: crate::remote::ordinary_dev_native_send::scope_id_for(
                runtime.start_generation,
                &runtime.store_root_id,
            ),
            bound_thread: session.id.clone(),
        };
    }
    let _ = session;
    if cfg!(feature = "windows-codex-dev-policy") {
        OwnedRuntime::DevEnvironmentOff
    } else {
        OwnedRuntime::Legacy
    }
}

/// `send-info` 的环境投影（只描述运行装配，不描述本次资格）。
#[allow(dead_code)]
pub(crate) fn environment_projection(session: &Session) -> &'static str {
    match detect_runtime(session) {
        OwnedRuntime::ScopedDev { .. } => {
            if cfg!(feature = "windows-codex-native-dev") {
                "scoped_native"
            } else {
                "scoped_without_native"
            }
        }
        OwnedRuntime::OrdinaryWindowsDev { .. } => "ordinary_native",
        OwnedRuntime::DevEnvironmentOff | OwnedRuntime::Legacy => "inactive",
    }
}

/// 专用 dev 作用域是否成立（供 POST 决定「已登记动作是否走原路核对」）。
#[allow(dead_code)]
pub(crate) fn windows_text_scope_active(session: &Session) -> bool {
    matches!(
        detect_runtime(session),
        OwnedRuntime::ScopedDev { .. } | OwnedRuntime::OrdinaryWindowsDev { .. }
    )
}

/// 把 owned 运行策略转成策略层借用引用（引用存活于调用方的局部作用域）。
fn runtime_ref<'a>(owned: &'a OwnedRuntime) -> RuntimePolicyRef<'a> {
    match owned {
        OwnedRuntime::ScopedDev {
            scope_id,
            approved_thread,
        } => RuntimePolicyRef::ScopedDev(ScopedDevRef {
            scope_id: scope_id.as_str(),
            approved_thread: approved_thread.as_str(),
        }),
        OwnedRuntime::OrdinaryWindowsDev {
            scope_id,
            bound_thread,
        } => RuntimePolicyRef::OrdinaryWindowsDev(OrdinaryWindowsDevRef {
            scope_id: scope_id.as_str(),
            bound_thread: bound_thread.as_str(),
        }),
        OwnedRuntime::DevEnvironmentOff => RuntimePolicyRef::DevEnvironmentOff,
        OwnedRuntime::Legacy => RuntimePolicyRef::Legacy,
    }
}

// ============================================================
// 测试事实注入口（仅 reader-tests / lib 单测；生产构建不存在）
// ============================================================

/// 测试运行策略。
#[cfg(all(windows, any(test, feature = "native-queue-reader-tests")))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TestRuntime {
    ScopedDev {
        scope_id: String,
        approved_thread: String,
    },
    DevEnvironmentOff,
    Legacy,
}

/// 编排层测试事实（整体覆盖生产取证；未安装 = 走真实判据）。
#[cfg(all(windows, any(test, feature = "native-queue-reader-tests")))]
#[derive(Debug, Clone)]
pub struct WindowsTextTestFacts {
    pub runtime: TestRuntime,
    /// 原生偏好 / IPC 兼容偏好（`None` = 缺键，按缺省语义）。
    pub native_pref: Option<bool>,
    pub compat_pref: Option<bool>,
    /// 设置读取失败（不可证）。
    pub settings_unavailable: bool,
    /// 原生发送器已装配（Present）；否则看 `assembly_proven_absent`。
    pub assembly_present: bool,
    pub assembly_proven_absent: bool,
    /// 已批准设备（`None` = 不批准）。
    pub approved_device: Option<String>,
    /// Store 根绑定（`Some(scope)` = 已隔离）。
    pub store_scope: Option<String>,
    /// 官方宿主代际（`None` = 不可证）。
    pub host_generation: Option<String>,
    /// 线程空闲：`None` = 不可证，`Some(true)` = 忙，`Some(false)` = 空闲。
    pub thread_busy: Option<bool>,
    pub formal_complete: bool,
    pub barrier_present: bool,
    pub queue_paused: bool,
    pub write_gate_open: bool,
    pub ipc_peer_ok: bool,
    pub ipc_send_proven: bool,
    pub ipc_fresh_idle: bool,
    pub ipc_no_pending: bool,
}

#[cfg(all(windows, any(test, feature = "native-queue-reader-tests")))]
impl Default for WindowsTextTestFacts {
    fn default() -> Self {
        Self {
            runtime: TestRuntime::ScopedDev {
                scope_id: "codex-native-dev:test".into(),
                approved_thread: String::new(),
            },
            native_pref: None,
            compat_pref: None,
            settings_unavailable: false,
            assembly_present: false,
            assembly_proven_absent: false,
            approved_device: None,
            store_scope: None,
            host_generation: None,
            thread_busy: None,
            formal_complete: false,
            barrier_present: false,
            queue_paused: false,
            write_gate_open: true,
            ipc_peer_ok: false,
            ipc_send_proven: false,
            ipc_fresh_idle: false,
            ipc_no_pending: false,
        }
    }
}

#[cfg(all(windows, any(test, feature = "native-queue-reader-tests")))]
static TEST_FACTS: Mutex<Option<WindowsTextTestFacts>> = Mutex::new(None);

/// 最近一次编排结论的可读投影（`route=...` / `refused=...`），供「零 IPC 调用」
/// 与「GET 与 POST 同源」类断言取证。
#[cfg(all(windows, any(test, feature = "native-queue-reader-tests")))]
static LAST_EVALUATION: Mutex<Option<String>> = Mutex::new(None);

/// 安装/清除编排层测试事实（`None` = 恢复真实取证）。
#[cfg(all(windows, any(test, feature = "native-queue-reader-tests")))]
pub fn install_windows_text_test_facts(facts: Option<WindowsTextTestFacts>) {
    *TEST_FACTS.lock().unwrap_or_else(|e| e.into_inner()) = facts;
}

/// 最近一次编排结论（测试断言用）。
#[cfg(all(windows, any(test, feature = "native-queue-reader-tests")))]
pub fn windows_text_last_evaluation() -> Option<String> {
    LAST_EVALUATION
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// 读取测试注入的事实（未编入测试缝时恒 `None`）。
///
/// 注意返回类型：`WindowsTextTestFacts` 只在测试缝编入时存在，所以未编入时用
/// 一个**永不构造**的占位类型，保证本函数在任何构建下都有同一个签名形状，
/// 调用点无需逐个 cfg 门控（它们本来就在 `if let Some(..)` 里，占位类型
/// 永远返回 `None` 即天然短路）。
#[cfg(not(all(windows, any(test, feature = "native-queue-reader-tests"))))]
#[derive(Debug, Clone)]
pub(crate) struct WindowsTextTestFacts;

#[cfg(all(windows, any(test, feature = "native-queue-reader-tests")))]
fn test_facts() -> Option<WindowsTextTestFacts> {
    TEST_FACTS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

#[cfg(not(all(windows, any(test, feature = "native-queue-reader-tests"))))]
fn test_facts() -> Option<WindowsTextTestFacts> {
    None
}

fn record_evaluation(evaluation: &WindowsTextEvaluation) {
    #[cfg(all(windows, any(test, feature = "native-queue-reader-tests")))]
    {
        let line = match evaluation {
            WindowsTextEvaluation::Route { route, .. } => format!("route={}", route_wire(*route)),
            WindowsTextEvaluation::Refused { reason_code } => format!("refused={reason_code}"),
        };
        *LAST_EVALUATION.lock().unwrap_or_else(|e| e.into_inner()) = Some(line);
    }
    let _ = evaluation;
}

// ============================================================
// owned 事实
// ============================================================

#[derive(Debug, Clone)]
struct R6FactsOwned {
    bound_thread: String,
    host_generation: String,
}

#[derive(Debug, Clone)]
struct NativeCliOwned {
    package_version: String,
    cli_version: String,
    pin_matches: bool,
}

#[derive(Debug, Clone)]
struct IpcPeerOwned {
    host_generation: String,
    connection_generation: String,
}

#[derive(Default)]
struct OwnedFacts {
    settings: Option<Result<SettingsSnapshot, &'static str>>,
    thread_ok: Option<Result<(), &'static str>>,
    device_ok: Option<Result<(), &'static str>>,
    store: Option<Result<(String, bool), &'static str>>,
    host_generation: Option<Result<String, &'static str>>,
    idle: Option<Result<(), &'static str>>,
    formal: Option<Result<(), &'static str>>,
    barrier: Option<Result<(), &'static str>>,
    paused: Option<Result<(), &'static str>>,
    write_gate: Option<Result<(), &'static str>>,
    native_assembly: Option<AssemblyState>,
    r6: Option<Result<R6FactsOwned, &'static str>>,
    cli: Option<Result<NativeCliOwned, &'static str>>,
    evidence: Option<Result<(), &'static str>>,
    ipc_peer: Option<Result<IpcPeerOwned, &'static str>>,
    ipc_send: Option<Result<(), &'static str>>,
    ipc_idle: Option<Result<(), &'static str>>,
    ipc_pending: Option<Result<(), &'static str>>,
}

/// 一次共享门取证（含原生通道需要的 R6/CLI 事实；一次探测复用到底）。
#[derive(Debug)]
struct SharedProbe {
    r6: Result<R6FactsOwned, &'static str>,
    cli: Result<NativeCliOwned, &'static str>,
    idle: Result<(), &'static str>,
    formal: Result<(), &'static str>,
}

impl SharedProbe {
    fn refused(code: &'static str) -> Self {
        Self {
            r6: Err(code),
            cli: Err(code),
            idle: Err(code),
            formal: Err(code),
        }
    }
}

// ============================================================
// 取证：共享门
// ============================================================

fn fill_shared(
    st: &RemoteState,
    device: &str,
    session: &Session,
    runtime: &RuntimePolicyRef<'_>,
    facts: &mut OwnedFacts,
) -> Result<(), &'static str> {
    if facts.settings.is_none() {
        facts.settings = Some(read_settings(st));
    }
    if let Some(Err(code)) = &facts.settings {
        return Err(*code);
    }
    if facts.thread_ok.is_none() {
        facts.thread_ok = Some(match runtime {
            RuntimePolicyRef::ScopedDev(scoped) if scoped.approved_thread == session.id => Ok(()),
            _ => Err(REASON_THREAD_NOT_APPROVED),
        });
    }
    if let Some(Err(code)) = &facts.thread_ok {
        return Err(*code);
    }
    if facts.device_ok.is_none() {
        facts.device_ok = Some(probe_device_approval(st, device));
    }
    if let Some(Err(code)) = &facts.device_ok {
        return Err(*code);
    }
    if facts.store.is_none() {
        facts.store = Some(probe_store_scope(st, runtime));
    }
    if let Some(Err(code)) = &facts.store {
        return Err(*code);
    }
    if facts.barrier.is_none() {
        facts.barrier = Some(probe_barrier(st, session));
    }
    if let Some(Err(code)) = &facts.barrier {
        return Err(*code);
    }
    if facts.paused.is_none() {
        facts.paused = Some(probe_paused(st, session));
    }
    if let Some(Err(code)) = &facts.paused {
        return Err(*code);
    }
    if facts.write_gate.is_none() {
        facts.write_gate = Some(probe_write_gate());
    }
    if let Some(Err(code)) = &facts.write_gate {
        return Err(*code);
    }
    // 原生装配事实必须在 Shared 轮一并填充：纯策略在检查共享门**之后**才
    // 按装配态分支（assembly 未填时策略看到的只是 `build_input` 的默认
    // `Unavailable`，会把可用的 Present/ProvenAbsent 误判为不可证）。
    // `native_sender_assembly()` 只读编译事实与候选运行态，便宜且无 IO。
    if facts.native_assembly.is_none() {
        facts.native_assembly = Some(native_assembly_state());
    }
    if facts.host_generation.is_none()
        || facts.idle.is_none()
        || facts.formal.is_none()
        || facts.r6.is_none()
        || facts.cli.is_none()
    {
        let probe = probe_shared_reader(session);
        facts.host_generation = Some(probe.0);
        facts.idle = Some(probe.1.idle);
        facts.formal = Some(probe.1.formal);
        facts.r6 = Some(probe.1.r6);
        facts.cli = Some(probe.1.cli);
    }
    if let Some(Err(code)) = &facts.host_generation {
        return Err(*code);
    }
    if let Some(Err(code)) = &facts.idle {
        return Err(*code);
    }
    if let Some(Err(code)) = &facts.formal {
        return Err(*code);
    }
    Ok(())
}

fn read_settings(st: &RemoteState) -> Result<SettingsSnapshot, &'static str> {
    if let Some(test) = test_facts() {
        #[cfg(all(windows, any(test, feature = "native-queue-reader-tests")))]
        {
            if test.settings_unavailable {
                return Err(REASON_SETTINGS_UNAVAILABLE);
            }
            return Ok(SettingsSnapshot::from_explicit(
                SETTINGS_EPOCH_UNPROVEN,
                test.native_pref,
                test.compat_pref,
            ));
        }
    }
    st.store
        .with(crate::remote::read_windows_codex_text_settings_conn)
        .map(|prefs| {
            SettingsSnapshot::from_explicit(
                SETTINGS_EPOCH_UNPROVEN,
                prefs.native_thread.explicit,
                prefs.ipc_text_compat.explicit,
            )
        })
        .map_err(|_| REASON_SETTINGS_UNAVAILABLE)
}

fn probe_device_approval(st: &RemoteState, device: &str) -> Result<(), &'static str> {
    if let Some(test) = test_facts() {
        #[cfg(all(windows, any(test, feature = "native-queue-reader-tests")))]
        {
            return match test.approved_device.as_deref() {
                Some(approved) if approved == device => Ok(()),
                _ => Err(REASON_DEVICE_NOT_APPROVED),
            };
        }
    }
    #[cfg(all(windows, feature = "windows-codex-dev-scope"))]
    {
        if crate::remote::server::windows_codex_native_dev_listening_port().is_none() {
            return Err(REASON_DEVICE_NOT_APPROVED);
        }
        match crate::remote::codex_native_queue::approved_device_for_store(&st.store) {
            Some(approved) if approved == device => Ok(()),
            _ => Err(REASON_DEVICE_NOT_APPROVED),
        }
    }
    #[cfg(not(all(windows, feature = "windows-codex-dev-scope")))]
    {
        let _ = (st, device);
        Err(REASON_DEVICE_NOT_APPROVED)
    }
}

fn probe_store_scope(
    st: &RemoteState,
    runtime: &RuntimePolicyRef<'_>,
) -> Result<(String, bool), &'static str> {
    if let Some(test) = test_facts() {
        #[cfg(all(windows, any(test, feature = "native-queue-reader-tests")))]
        {
            return match (&test.store_scope, runtime) {
                (Some(scope), RuntimePolicyRef::ScopedDev(scoped)) if scope == scoped.scope_id => {
                    Ok((scope.clone(), true))
                }
                (Some(_), RuntimePolicyRef::ScopedDev(_)) => Err(REASON_ROUTE_CHANGED),
                _ => Err(REASON_DATA_ROOT_NOT_ISOLATED),
            };
        }
    }
    #[cfg(all(windows, feature = "windows-codex-dev-scope"))]
    {
        let RuntimePolicyRef::ScopedDev(scoped) = runtime else {
            return Err(REASON_ENV_INACTIVE);
        };
        let Ok(root) = crate::remote::codex_native_queue::candidate_data_root_isolated() else {
            return Err(REASON_DATA_ROOT_NOT_ISOLATED);
        };
        let bound = st
            .store
            .with(|conn| crate::remote::codex_native_queue::conn_store_bound_to_root(conn, &root));
        if !bound {
            return Err(REASON_DATA_ROOT_NOT_ISOLATED);
        }
        Ok((scoped.scope_id.to_string(), true))
    }
    #[cfg(not(all(windows, feature = "windows-codex-dev-scope")))]
    {
        let _ = st;
        Err(REASON_DATA_ROOT_NOT_ISOLATED)
    }
}

fn probe_barrier(st: &RemoteState, session: &Session) -> Result<(), &'static str> {
    if let Some(test) = test_facts() {
        #[cfg(all(windows, any(test, feature = "native-queue-reader-tests")))]
        {
            return if test.barrier_present {
                Err(REASON_ACTION_UNRESOLVED)
            } else {
                Ok(())
            };
        }
    }
    // 屏障是持久账本事实；读失败按「存在屏障」保守拒绝。
    match st.store.with(|conn| {
        crate::database::dao::codex_actions::native_queue_thread_barrier_conn(conn, &session.id)
    }) {
        Ok(false) => Ok(()),
        Ok(true) => Err(REASON_ACTION_UNRESOLVED),
        Err(_) => Err(REASON_TICKET_STORE_UNAVAILABLE),
    }
}

fn probe_paused(st: &RemoteState, session: &Session) -> Result<(), &'static str> {
    if let Some(test) = test_facts() {
        #[cfg(all(windows, any(test, feature = "native-queue-reader-tests")))]
        {
            return if test.queue_paused {
                Err(REASON_QUEUE_PAUSED)
            } else {
                Ok(())
            };
        }
    }
    match st
        .store
        .with(|conn| crate::database::dao::codex_actions::queue_pause_conn(conn, &session.id))
    {
        Ok(None) => Ok(()),
        Ok(Some(_)) => Err(REASON_QUEUE_PAUSED),
        Err(_) => Err(REASON_TICKET_STORE_UNAVAILABLE),
    }
}

fn probe_write_gate() -> Result<(), &'static str> {
    if let Some(test) = test_facts() {
        #[cfg(all(windows, any(test, feature = "native-queue-reader-tests")))]
        {
            return if test.write_gate_open {
                Ok(())
            } else {
                Err(REASON_WRITE_GATED)
            };
        }
    }
    // 专用 dev 的 HTTP 面没有独立于「运行态成立」的全局关闭位：设备批准、暂停、
    // 屏障、账本已逐项取证；这里只要求专用运行态仍在服务（listener ready 未被
    // 恢复失败清空）。
    #[cfg(all(windows, feature = "windows-codex-dev-scope"))]
    {
        if crate::remote::server::windows_codex_native_dev_listening_port().is_some() {
            return Ok(());
        }
        Err(REASON_WRITE_GATED)
    }
    #[cfg(not(all(windows, feature = "windows-codex-dev-scope")))]
    {
        Err(REASON_WRITE_GATED)
    }
}

// ============================================================
// 取证：R6 / 宿主 / CLI（一次读者复核 + 一次宿主探测）
// ============================================================

type SharedReaderProbe = (Result<String, &'static str>, SharedProbe);

fn probe_shared_reader(session: &Session) -> SharedReaderProbe {
    if let Some(test) = test_facts() {
        #[cfg(all(windows, any(test, feature = "native-queue-reader-tests")))]
        {
            let idle = match test.thread_busy {
                Some(false) => Ok(()),
                Some(true) => Err(REASON_THREAD_BUSY),
                None => Err(REASON_THREAD_IDLE_UNPROVEN),
            };
            let formal = if test.formal_complete {
                Ok(())
            } else {
                Err(REASON_FORMAL_HISTORY_UNAVAILABLE)
            };
            let host = test.host_generation.clone();
            let r6 = match (&host, &idle, &formal) {
                (Some(host), Ok(()), Ok(())) => Ok(R6FactsOwned {
                    bound_thread: session.id.clone(),
                    host_generation: host.clone(),
                }),
                _ => Err(REASON_FORMAL_HISTORY_UNAVAILABLE),
            };
            let cli = Ok(NativeCliOwned {
                package_version: crate::remote::codex_native_queue::PINNED_PACKAGE_VERSION.into(),
                cli_version: crate::remote::codex_native_queue::PINNED_CLI_VERSION.into(),
                pin_matches: true,
            });
            return (
                host.ok_or(REASON_OFFICIAL_HOST_MISSING),
                SharedProbe {
                    r6,
                    cli,
                    idle,
                    formal,
                },
            );
        }
    }
    probe_shared_reader_production(session)
}

#[cfg(any(
    test,
    feature = "native-queue-reader-tests",
    feature = "native-queue-e2e",
    feature = "native-queue-phase1-candidate",
    feature = "windows-codex-dev-scope"
))]
fn probe_shared_reader_production(session: &Session) -> SharedReaderProbe {
    use crate::remote::codex_native_queue_identity::{
        capture_reader_port, NativeQueueAppThreadLocator, NqBusy,
    };
    let unavailable = |code: &'static str| (Err(code), SharedProbe::refused(code));

    // 读者端口先在本线程捕获（`cfg(test)` 注入缝是线程局部的，跨 blocking 不可见）。
    let Some(client) = capture_reader_port() else {
        return unavailable(REASON_FORMAL_HISTORY_UNAVAILABLE);
    };
    // 资料根与原始 `.codex` 根：专用 dev 运行态已把它们登记为本次启动的认可范围
    // （`set_startup_scope`）；这里重解析只复用它，不引入请求来源。
    let Ok(data_root) = crate::remote::codex_native_queue::candidate_data_root_isolated() else {
        return unavailable(REASON_DATA_ROOT_NOT_ISOLATED);
    };
    let Some(home) = dirs::home_dir() else {
        return unavailable(
            crate::remote::codex_native_queue_identity::NqLocatorError::CodexHomeInvalid
                .reason_code(),
        );
    };
    let codex_home = home.join(".codex");
    let locator =
        match NativeQueueAppThreadLocator::resolve_via_reader(&data_root, &codex_home, &session.id)
        {
            Ok(locator) => locator,
            Err(error) => return unavailable(error.reason_code()),
        };
    // 一次 R6 绑定复核（VerifyBoundA）。
    if let Err(error) = locator.verify_via_reader_with(&client) {
        return unavailable(error.locator_error().reason_code());
    }
    let idle = match locator.read_busy_via_reader_with(&client) {
        Ok(NqBusy::Idle) => Ok(()),
        Ok(NqBusy::Busy) => Err(REASON_THREAD_BUSY),
        Ok(NqBusy::NoEvidence) | Err(_) => Err(REASON_THREAD_IDLE_UNPROVEN),
    };
    let formal = match locator.capture_watermark_via_reader_with(&client) {
        Ok(watermark) if watermark.session_meta_id == session.id => Ok(()),
        _ => Err(REASON_FORMAL_HISTORY_UNAVAILABLE),
    };
    // 官方宿主 + 同包 CLI（只读探测；已在 blocking 上下文中，由 handler 保证）。
    let host_facts =
        crate::remote::codex_native_queue::live_host_facts_with_client(&session.id, Some(client));
    let host = crate::remote::codex_native_queue::host_generation_of(&host_facts)
        .ok_or(REASON_OFFICIAL_HOST_MISSING);
    let pin_matches = host_facts
        .package_full_name
        .as_deref()
        .is_some_and(|v| v == crate::remote::codex_native_queue::PINNED_PACKAGE_FULL_NAME)
        && host_facts.package_family_name.as_deref()
            == Some(crate::remote::codex_native_queue::PINNED_PACKAGE_FAMILY_NAME)
        && host_facts.cli_version.as_deref()
            == Some(crate::remote::codex_native_queue::PINNED_CLI_VERSION)
        && host_facts.queue_help_ok
        && host_facts.cli_sha256.as_deref().is_some_and(|value| {
            value.eq_ignore_ascii_case(
                crate::remote::codex_native_queue::PINNED_NATIVE_QUEUE_CLI_SHA256,
            )
        });
    let cli = if pin_matches {
        Ok(NativeCliOwned {
            package_version: crate::remote::codex_native_queue::PINNED_PACKAGE_VERSION.into(),
            cli_version: crate::remote::codex_native_queue::PINNED_CLI_VERSION.into(),
            pin_matches: true,
        })
    } else {
        Err(REASON_PACKAGE_CLI_UNVERIFIED)
    };
    let r6 = match (&host, &idle, &formal) {
        (Ok(host), Ok(()), Ok(())) => Ok(R6FactsOwned {
            bound_thread: session.id.clone(),
            host_generation: host.clone(),
        }),
        _ => Err(REASON_FORMAL_HISTORY_UNAVAILABLE),
    };
    (
        host,
        SharedProbe {
            r6,
            cli,
            idle,
            formal,
        },
    )
}

#[cfg(not(any(
    test,
    feature = "native-queue-reader-tests",
    feature = "native-queue-e2e",
    feature = "native-queue-phase1-candidate",
    feature = "windows-codex-dev-scope"
)))]
fn probe_shared_reader_production(_session: &Session) -> SharedReaderProbe {
    (
        Err(REASON_OFFICIAL_HOST_MISSING),
        SharedProbe::refused(REASON_FORMAL_HISTORY_UNAVAILABLE),
    )
}

// ============================================================
// 取证：Native 装配 / IPC
// ============================================================

fn native_assembly_state() -> AssemblyState {
    if let Some(test) = test_facts() {
        #[cfg(all(windows, any(test, feature = "native-queue-reader-tests")))]
        {
            if test.assembly_present {
                return AssemblyState::Present(NativeAssembly {
                    sender_entry: "codex-native-dev-sender",
                });
            }
            if test.assembly_proven_absent {
                // 测试缝直接产出 `ProvenAbsent`，**不经** `absent_evidence()` 的
                // 生产证据推导。
                //
                // 原因：`prove_native_absent` 要求 `build_dev_scope == true`，那是
                // **编译 feature**（`windows-codex-dev-scope`）的运行时投影；而单元
                // 测试通常只带 `native-queue-reader-tests`，不带 dev-scope，于是这条
                // 断言永远无法在测试里成立 —— 测试会退化成「验证编译参数」而不是验证
                // 编排逻辑。生产路径仍严格要求完整证据（见下方分支）。
                return assembly_from_absent_evidence(
                    &crate::remote::codex_app_text_route::AbsentProofEvidence::all_satisfied(),
                );
            }
            return AssemblyState::Unavailable(AssemblyUnavailable::FactsUnprovable);
        }
    }
    match crate::remote::api::native_sender_assembly() {
        crate::remote::api::NativeSenderAssembly::Available => {
            AssemblyState::Present(NativeAssembly {
                sender_entry: "codex-native-dev-sender",
            })
        }
        crate::remote::api::NativeSenderAssembly::ProvenAbsent => {
            assembly_from_absent_evidence(&absent_evidence())
        }
        crate::remote::api::NativeSenderAssembly::Unavailable => {
            AssemblyState::Unavailable(AssemblyUnavailable::FactsUnprovable)
        }
    }
}

/// 由 `native_sender_assembly() == ProvenAbsent` 反推的正向缺席证据。
///
/// **依据**：`api::native_sender_assembly()` 的 `ProvenAbsent` 分支本身已要求
/// 「编译期 dev-scope 为真、native-dev 为假、专用 listener 已在服务（= 专用守卫
/// 完成 + 正式 reader/A 已建立 + 恢复成功）」。因此这里的
/// `dedicated_guard_completed` / `formal_reader_established` 不是新断言，而是同一
/// 判据的组成部分。
///
/// **诚实申报的已知偏差**：`AbsentProofEvidence` 的 `candidate_enabled` /
/// `facts_provable` / `cli_probe_ok` 是 M1 候选专属字段；M2 专用 dev 不设置全局
/// candidate，其等价运行态是「专用 listener 已发布 ready」。策略层在
/// `ProvenAbsent` 分支不再消费这些字段，故按「专用运行态已成立」置真。若与 M1
/// 语义冲突，以用户裁决为准（本模块不改策略）。
fn absent_evidence() -> AbsentProofEvidence {
    let evidence = AbsentProofEvidence {
        dedicated_guard_completed: true,
        formal_reader_established: true,
        build_dev_scope: cfg!(feature = "windows-codex-dev-scope"),
        build_native_dev: cfg!(feature = "windows-codex-native-dev"),
        launch_target_approved_native_sender_free: true,
        candidate_enabled: true,
        reader_obstruction: None,
        facts_provable: true,
        cli_probe_ok: true,
    };
    // 类型闭环：全部字段为真时 `prove_native_absent` 必为 `Proven`。
    debug_assert!(matches!(
        crate::remote::codex_app_text_route::prove_native_absent(&evidence),
        crate::remote::codex_app_text_route::AbsentProofOutcome::Proven(_)
    ));
    evidence
}

fn probe_ipc_peer(
    st: &RemoteState,
    session: &Session,
    host: Option<&Result<String, &'static str>>,
) -> Result<IpcPeerOwned, &'static str> {
    if let Some(test) = test_facts() {
        #[cfg(all(windows, any(test, feature = "native-queue-reader-tests")))]
        {
            if !test.ipc_peer_ok {
                return Err(REASON_CAPABILITY_UNAVAILABLE);
            }
            return Ok(IpcPeerOwned {
                host_generation: host.and_then(|h| h.clone().ok()).unwrap_or_default(),
                connection_generation: st.codex_control.adapter.remote_generation().to_string(),
            });
        }
    }
    let host_generation = host
        .and_then(|h| h.clone().ok())
        .ok_or(REASON_CAPABILITY_UNAVAILABLE)?;
    // 同实例键 `(local, A)`：A 由专用数据源结构保证（见 `detect_runtime` 注释）。
    let connection_generation = st.codex_control.adapter.remote_generation().to_string();
    if connection_generation.is_empty() {
        return Err(REASON_CAPABILITY_UNAVAILABLE);
    }
    let _ = session;
    Ok(IpcPeerOwned {
        host_generation,
        connection_generation,
    })
}

fn probe_ipc_send(st: &RemoteState) -> Result<(), &'static str> {
    if let Some(test) = test_facts() {
        #[cfg(all(windows, any(test, feature = "native-queue-reader-tests")))]
        {
            return if test.ipc_send_proven {
                Ok(())
            } else {
                Err(REASON_CAPABILITY_UNVERIFIED)
            };
        }
    }
    // 严格判据：Shipped 档且 send=true。**绝不用** `send_gate_static()` 充当已证
    // （未知 build + 自动适配开启时它返回 Ok，那是兼容尝试而非逐操作证据）。
    if st.codex_control.send_capability_proven() {
        Ok(())
    } else {
        Err(REASON_CAPABILITY_UNVERIFIED)
    }
}

fn probe_ipc_idle(st: &RemoteState, session: &Session) -> Result<(), &'static str> {
    if let Some(test) = test_facts() {
        #[cfg(all(windows, any(test, feature = "native-queue-reader-tests")))]
        {
            return if test.ipc_fresh_idle {
                Ok(())
            } else {
                Err(REASON_THREAD_IDLE_UNPROVEN)
            };
        }
    }
    let Some(key) = crate::remote::codex_ipc::resolve_session_thread(st, session) else {
        return Err(REASON_THREAD_IDLE_UNPROVEN);
    };
    let (determinable, busy, _) = st.codex_control.adapter.send_gate_snapshot(&key);
    if determinable && !busy {
        Ok(())
    } else {
        Err(REASON_THREAD_IDLE_UNPROVEN)
    }
}

fn probe_ipc_pending(st: &RemoteState, session: &Session) -> Result<(), &'static str> {
    if let Some(test) = test_facts() {
        #[cfg(all(windows, any(test, feature = "native-queue-reader-tests")))]
        {
            return if test.ipc_no_pending {
                Ok(())
            } else {
                Err(REASON_ACTION_UNRESOLVED)
            };
        }
    }
    let Some(key) = crate::remote::codex_ipc::resolve_session_thread(st, session) else {
        // 状态不可确认 ≠ 没有未决：按无法证明拒绝，绝不冒充空闲。
        return Err(REASON_CAPABILITY_UNAVAILABLE);
    };
    let (determinable, _, pending) = st.codex_control.adapter.send_gate_snapshot(&key);
    if !determinable {
        return Err(REASON_CAPABILITY_UNAVAILABLE);
    }
    if pending {
        Err(REASON_ACTION_UNRESOLVED)
    } else {
        Ok(())
    }
}

// ============================================================
// input 构建
// ============================================================

struct InputContext<'a> {
    runtime: RuntimePolicyRef<'a>,
    device: &'a str,
    session: &'a Session,
    intent: DispatchIntent<'a>,
}

fn build_input<'a>(facts: &'a OwnedFacts, ctx: &InputContext<'a>) -> WindowsCodexTextInput<'a> {
    let settings = match facts.settings.as_ref() {
        Some(Ok(snapshot)) => Fact::proven(*snapshot),
        Some(Err(code)) => Fact::refused(code),
        None => Fact::NotChecked,
    };
    let common = CommonFacts {
        store_scope: match facts.store.as_ref() {
            Some(Ok((scope, isolated))) => Fact::proven(StoreScopeFacts {
                scope_id: scope.as_str(),
                store_isolated: *isolated,
            }),
            Some(Err(code)) => Fact::refused(code),
            None => Fact::NotChecked,
        },
        device_approved: match facts.device_ok.as_ref() {
            Some(Ok(())) => Fact::proven(DeviceApproval {
                approved_device_id: ctx.device,
            }),
            Some(Err(code)) => Fact::refused(code),
            None => Fact::NotChecked,
        },
        thread_approved: match facts.thread_ok.as_ref() {
            Some(Ok(())) => Fact::proven(ThreadApproval),
            Some(Err(code)) => Fact::refused(code),
            None => Fact::NotChecked,
        },
        official_host: match facts.host_generation.as_ref() {
            Some(Ok(generation)) => Fact::proven(OfficialHostFacts {
                generation: generation.as_str(),
            }),
            Some(Err(code)) => Fact::refused(code),
            None => Fact::NotChecked,
        },
        formal_binding: match facts.r6.as_ref() {
            Some(Ok(r6)) => Fact::proven(FormalBindingFacts {
                thread_id: r6.bound_thread.as_str(),
            }),
            Some(Err(code)) => Fact::refused(code),
            None => Fact::NotChecked,
        },
        idle: match facts.idle.as_ref() {
            Some(Ok(())) => Fact::proven(IdleProof),
            Some(Err(code)) => Fact::refused(code),
            None => Fact::NotChecked,
        },
        formal_history: match facts.formal.as_ref() {
            Some(Ok(())) => Fact::proven(FormalHistoryProof),
            Some(Err(code)) => Fact::refused(code),
            None => Fact::NotChecked,
        },
        barrier: match facts.barrier.as_ref() {
            Some(Ok(())) => Fact::proven(BarrierClear),
            Some(Err(code)) => Fact::refused(code),
            None => Fact::NotChecked,
        },
        paused: match facts.paused.as_ref() {
            Some(Ok(())) => Fact::proven(NotPaused),
            Some(Err(code)) => Fact::refused(code),
            None => Fact::NotChecked,
        },
        write_gate: match facts.write_gate.as_ref() {
            Some(Ok(())) => Fact::proven(WriteGateOpen),
            Some(Err(code)) => Fact::refused(code),
            None => Fact::NotChecked,
        },
    };
    let native = NativeFacts {
        assembly: facts
            .native_assembly
            .clone()
            .unwrap_or(AssemblyState::Unavailable(
                AssemblyUnavailable::FactsUnprovable,
            )),
        r6: match facts.r6.as_ref() {
            Some(Ok(r6)) => Fact::proven(R6Facts {
                bound_thread: r6.bound_thread.as_str(),
                host_generation: r6.host_generation.as_str(),
                stage: R6Stage::VerifyBoundA,
            }),
            Some(Err(code)) => Fact::refused(code),
            None => Fact::NotChecked,
        },
        cli: match facts.cli.as_ref() {
            Some(Ok(cli)) => Fact::proven(NativeCliFacts {
                package_version: cli.package_version.as_str(),
                cli_version: cli.cli_version.as_str(),
                pin_matches: cli.pin_matches,
            }),
            Some(Err(code)) => Fact::refused(code),
            None => Fact::NotChecked,
        },
        evidence: match facts.evidence.as_ref() {
            Some(Ok(())) => Fact::proven(NativePerOpEvidence {
                send_semantics_current: true,
            }),
            Some(Err(code)) => Fact::refused(code),
            None => Fact::NotChecked,
        },
    };
    let ipc = IpcFacts {
        peer: match facts.ipc_peer.as_ref() {
            Some(Ok(peer)) => Fact::proven(IpcPeerFacts {
                thread_key: ThreadKeyRef {
                    host_id: "local",
                    thread_id: ctx.session.id.as_str(),
                },
                host_generation: peer.host_generation.as_str(),
                connection_generation: peer.connection_generation.as_str(),
            }),
            Some(Err(code)) => Fact::refused(code),
            None => Fact::NotChecked,
        },
        send_evidence: match (facts.ipc_peer.as_ref(), facts.ipc_send.as_ref()) {
            (Some(Ok(peer)), Some(Ok(()))) => Fact::proven(IpcSendEvidence::ActualSendSemantics {
                host_generation: peer.host_generation.as_str(),
                connection_generation: peer.connection_generation.as_str(),
            }),
            (Some(Err(code)), _) => Fact::refused(code),
            (_, Some(Err(code))) => Fact::refused(code),
            _ => Fact::NotChecked,
        },
        fresh_idle: match facts.ipc_idle.as_ref() {
            Some(Ok(())) => Fact::proven(IpcFreshIdle),
            Some(Err(code)) => Fact::refused(code),
            None => Fact::NotChecked,
        },
        pending: match facts.ipc_pending.as_ref() {
            Some(Ok(())) => Fact::proven(IpcNoPending),
            Some(Err(code)) => Fact::refused(code),
            None => Fact::NotChecked,
        },
    };
    WindowsCodexTextInput {
        runtime: ctx.runtime.clone(),
        device: VerifiedDevice {
            device_id: ctx.device,
        },
        session: CodexAppSession {
            thread_id: ctx.session.id.as_str(),
            form: match ctx.session.form {
                crate::session::ProcessForm::App => SessionForm::App,
                crate::session::ProcessForm::Cli => SessionForm::Cli,
            },
            // HTTP 层在进入编排前已拒绝 `instanceId`（POST 围栏与 D24 兜底同源）。
            instance_id: None,
        },
        settings,
        intent: clone_intent(&ctx.intent),
        common,
        native,
        ipc,
    }
}

fn clone_intent<'a>(intent: &DispatchIntent<'a>) -> DispatchIntent<'a> {
    match intent {
        DispatchIntent::Offer => DispatchIntent::Offer,
        DispatchIntent::VerifyOriginalRoute(offer) => {
            DispatchIntent::VerifyOriginalRoute(OriginalOffer {
                route: offer.route,
                scope_id: offer.scope_id,
                settings_epoch: offer.settings_epoch,
                host_generation: offer.host_generation,
                connection_generation: offer.connection_generation,
                ipc_thread_key: offer.ipc_thread_key,
                native_pin: offer.native_pin,
            })
        }
    }
}

// ============================================================
// Need 循环
// ============================================================

fn fill_native(
    st: &RemoteState,
    device: &str,
    session: &Session,
    runtime: &RuntimePolicyRef<'_>,
    facts: &mut OwnedFacts,
) -> Result<(), &'static str> {
    fill_shared(st, device, session, runtime, facts)?;
    if facts.native_assembly.is_none() {
        facts.native_assembly = Some(native_assembly_state());
    }
    if facts.evidence.is_none() {
        facts.evidence = Some(match &facts.cli {
            Some(Ok(_)) => Ok(()),
            Some(Err(code)) => Err(*code),
            None => Err(REASON_PACKAGE_CLI_UNVERIFIED),
        });
    }
    Ok(())
}

fn fill_ipc(
    st: &RemoteState,
    device: &str,
    session: &Session,
    runtime: &RuntimePolicyRef<'_>,
    facts: &mut OwnedFacts,
) -> Result<(), &'static str> {
    fill_shared(st, device, session, runtime, facts)?;
    if facts.ipc_peer.is_none() {
        facts.ipc_peer = Some(probe_ipc_peer(st, session, facts.host_generation.as_ref()));
    }
    if let Some(Err(code)) = &facts.ipc_peer {
        return Err(*code);
    }
    if facts.ipc_send.is_none() {
        facts.ipc_send = Some(probe_ipc_send(st));
    }
    if let Some(Err(code)) = &facts.ipc_send {
        return Err(*code);
    }
    if facts.ipc_idle.is_none() {
        facts.ipc_idle = Some(probe_ipc_idle(st, session));
    }
    if let Some(Err(code)) = &facts.ipc_idle {
        return Err(*code);
    }
    if facts.ipc_pending.is_none() {
        facts.ipc_pending = Some(probe_ipc_pending(st, session));
    }
    if let Some(Err(code)) = &facts.ipc_pending {
        return Err(*code);
    }
    Ok(())
}

fn run_evidence_loop(
    st: &RemoteState,
    ctx: &InputContext<'_>,
) -> Result<TextRouteDecision, &'static str> {
    let mut facts = OwnedFacts::default();
    let (mut shared_done, mut native_done, mut ipc_done) = (false, false, false);
    for _ in 0..MAX_EVIDENCE_ROUNDS {
        let decision = {
            let input = build_input(&facts, ctx);
            select_windows_codex_app_text_route(input)
        };
        match decision {
            TextRouteDecision::Need(FactRequest::Shared) => {
                if shared_done {
                    return Err(REASON_ROUTE_CHANGED);
                }
                shared_done = true;
                fill_shared(st, ctx.device, ctx.session, &ctx.runtime, &mut facts)?;
            }
            TextRouteDecision::Need(FactRequest::Native) => {
                if native_done {
                    return Err(REASON_ROUTE_CHANGED);
                }
                native_done = true;
                fill_native(st, ctx.device, ctx.session, &ctx.runtime, &mut facts)?;
            }
            TextRouteDecision::Need(FactRequest::Ipc) => {
                if ipc_done {
                    return Err(REASON_ROUTE_CHANGED);
                }
                ipc_done = true;
                fill_ipc(st, ctx.device, ctx.session, &ctx.runtime, &mut facts)?;
            }
            other => return Ok(other),
        }
    }
    // 3 轮仍无终局：按「无法取证」保守拒绝（不伪造可发路由）。
    Err(REASON_FORMAL_HISTORY_UNAVAILABLE)
}

// ============================================================
// 对外入口
// ============================================================

/// 唯一编排入口（GET/POST 共用）。
///
/// `intent = DispatchIntent::Offer` 只用于**从未冻结的新动作**；已登记动作必须走
/// [`verify_windows_codex_text_original`]（只核对原路，绝不重新选路）。
///
/// 同步阻塞（读者子进程 / 宿主探测）；调用方必须在 `spawn_blocking` 内执行。
pub(crate) fn evaluate_windows_codex_text(
    st: &RemoteState,
    device: &str,
    session: &Session,
    agent: &str,
    intent: DispatchIntent<'_>,
) -> WindowsTextEvaluation {
    let evaluation = evaluate_core(st, device, session, agent, intent);
    record_evaluation(&evaluation);
    evaluation
}

fn evaluate_core(
    st: &RemoteState,
    device: &str,
    session: &Session,
    agent: &str,
    intent: DispatchIntent<'_>,
) -> WindowsTextEvaluation {
    if agent != "codex" {
        return WindowsTextEvaluation::refused(REASON_NOT_APP_SESSION);
    }
    let owned_runtime = detect_runtime(session);
    // 普通 dev（无专用 listener）口径与纯策略一致：偏好可见、环境未启用。
    // 在此提前返回，避免 `fill_shared` 的线程批准短路先行给出误导性的
    // `nq_thread_not_approved`（策略的运行态检查本在共享门之前）。
    if !matches!(owned_runtime, OwnedRuntime::ScopedDev { .. }) {
        return WindowsTextEvaluation::refused(REASON_ENV_INACTIVE);
    }
    let runtime = runtime_ref(&owned_runtime);
    let ctx = InputContext {
        runtime,
        device,
        session,
        intent,
    };
    match run_evidence_loop(st, &ctx) {
        Ok(TextRouteDecision::NativeQueue(_)) => WindowsTextEvaluation::Route {
            route: TextRoute::NativeQueue,
            // 与 IPC 臂同形的不透明票（不落库）：GET 侧原生资格也需要
            // `actionId`+`actionTicket` 成对透传（前端按票 POST），真伪
            // 权威仍是 POST 时的 Offer 重评 + 票据账本（候选路径），不靠它。
            ticket: Some(IssuedTicket {
                action_id: crate::services::codex_desktop_ipc::types::new_uuid(),
                token: format!(
                    "{}{}",
                    crate::remote::random_hex_16(),
                    crate::remote::random_hex_16()
                ),
                ttl_ms: crate::remote::NATIVE_QUEUE_TICKET_TTL_MS,
            }),
        },
        Ok(TextRouteDecision::DesktopIpc(_)) => WindowsTextEvaluation::Route {
            route: TextRoute::DesktopIpc,
            // GET 签出的不透明票（不落库；POST 不消费该字段）。
            ticket: Some(IssuedTicket {
                action_id: crate::services::codex_desktop_ipc::types::new_uuid(),
                token: format!(
                    "{}{}",
                    crate::remote::random_hex_16(),
                    crate::remote::random_hex_16()
                ),
                ttl_ms: crate::remote::NATIVE_QUEUE_TICKET_TTL_MS,
            }),
        },
        Ok(TextRouteDecision::Refused(refusal)) => {
            WindowsTextEvaluation::refused(refusal.reason_code)
        }
        Ok(TextRouteDecision::Need(_)) => WindowsTextEvaluation::refused(REASON_ROUTE_CHANGED),
        Err(code) => WindowsTextEvaluation::refused(code),
    }
}

/// 已登记动作的**只读原路核对**（`DispatchIntent::VerifyOriginalRoute`）。
///
/// 只核对 `route` 指定的那一条路；任何路由/宿主/代际/票据不符都返回
/// `codex_send_route_changed`，**绝不**重新选路、绝不询问另一条通道找替代。
#[allow(dead_code)]
pub(crate) fn verify_windows_codex_text_original(
    st: &RemoteState,
    device: &str,
    session: &Session,
    agent: &str,
    route: TextRoute,
    action_id: &str,
) -> WindowsTextEvaluation {
    let evaluation = verify_core(st, device, session, agent, route, action_id);
    record_evaluation(&evaluation);
    evaluation
}

#[allow(dead_code)]
fn verify_core(
    st: &RemoteState,
    device: &str,
    session: &Session,
    agent: &str,
    route: TextRoute,
    action_id: &str,
) -> WindowsTextEvaluation {
    if agent != "codex" {
        return WindowsTextEvaluation::refused(REASON_NOT_APP_SESSION);
    }
    if action_id.trim().is_empty() {
        return WindowsTextEvaluation::refused(REASON_ROUTE_CHANGED);
    }
    let Some(original) = persisted_original(st, session, route, action_id, device) else {
        return WindowsTextEvaluation::refused(REASON_ROUTE_CHANGED);
    };
    let offer = original.as_offer(route);
    let owned_runtime = detect_runtime(session);
    // 与新动作同口径：无专用运行态时环境未启用（策略的运行态检查优先于
    // 作用域/epoch 比较），绝不拿别处的原票在普通 dev 里核出可发结论。
    if !matches!(owned_runtime, OwnedRuntime::ScopedDev { .. }) {
        return WindowsTextEvaluation::refused(REASON_ENV_INACTIVE);
    }
    let runtime = runtime_ref(&owned_runtime);
    let ctx = InputContext {
        runtime,
        device,
        session,
        intent: DispatchIntent::VerifyOriginalRoute(offer),
    };
    match run_evidence_loop(st, &ctx) {
        Ok(TextRouteDecision::NativeQueue(_)) => WindowsTextEvaluation::Route {
            route: TextRoute::NativeQueue,
            ticket: None,
        },
        Ok(TextRouteDecision::DesktopIpc(_)) => WindowsTextEvaluation::Route {
            route: TextRoute::DesktopIpc,
            ticket: None,
        },
        Ok(TextRouteDecision::Refused(refusal)) => {
            WindowsTextEvaluation::refused(refusal.reason_code)
        }
        Ok(TextRouteDecision::Need(_)) => WindowsTextEvaluation::refused(REASON_ROUTE_CHANGED),
        Err(code) => WindowsTextEvaluation::refused(code),
    }
}

/// 已登记动作的原路事实（owned；借用只在 `as_offer()` 期间）。
#[allow(dead_code)]
struct PersistedOriginal {
    scope_id: String,
    settings_epoch: u64,
    host_generation: String,
    connection_generation: Option<String>,
    thread_id: String,
    package_version: String,
    cli_version: String,
}

#[allow(dead_code)]
impl PersistedOriginal {
    fn as_offer(&self, route: TextRoute) -> OriginalOffer<'_> {
        OriginalOffer {
            route,
            scope_id: self.scope_id.as_str(),
            settings_epoch: self.settings_epoch,
            host_generation: self.host_generation.as_str(),
            connection_generation: self.connection_generation.as_deref(),
            ipc_thread_key: Some(ThreadKeyRef {
                host_id: "local",
                thread_id: self.thread_id.as_str(),
            }),
            native_pin: Some(NativeTicketPin {
                package_version: self.package_version.as_str(),
                cli_version: self.cli_version.as_str(),
            }),
        }
    }
}

/// 回读已登记动作的原票事实（只读；任何缺失/不符返回 `None`）。
///
/// * 原生队列：`codex_native_queue_ticket` 持久化宿主/包/CLI 代际，严格比较；
/// * Desktop IPC：`codex_actions` 行不持久化代际（见模块文档缺口 2），
///   只能用当前代际回填——路由/设备/线程与票据存在性仍是硬判据。
#[allow(dead_code)]
fn persisted_original(
    st: &RemoteState,
    session: &Session,
    route: TextRoute,
    action_id: &str,
    device: &str,
) -> Option<PersistedOriginal> {
    // 缺口 2 的同类回填（宿主代际）：`codex_actions` 行不持久化签发时代际，
    // IPC 原票的 `host_generation` 只能用**当前**正式读者复核结果回填——
    // 否则纯策略的空宿主门会让所有已登记 IPC 动作恒判 `codex_send_route_changed`。
    // 读者不可证时为空串，策略据此拒绝（fail-closed，不冒充同一代际）。
    let ipc_current_host = if route == TextRoute::DesktopIpc {
        probe_shared_reader(session).0.unwrap_or_default()
    } else {
        String::new()
    };
    match route {
        TextRoute::NativeQueue => st.store.with(|conn| {
            conn.query_row(
                "SELECT host_generation, package_version, cli_version FROM codex_native_queue_ticket \
                 WHERE action_id=?1 AND device_id=?2 AND thread_id=?3 AND host_id='local' \
                 AND route='desktop_native_queue'",
                rusqlite::params![action_id, device, session.id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                },
            )
            .ok()
            .map(|(host_generation, package_version, cli_version)| PersistedOriginal {
                scope_id: format!("codex-native-dev:{}", session.id),
                settings_epoch: SETTINGS_EPOCH_UNPROVEN,
                host_generation,
                connection_generation: None,
                thread_id: session.id.clone(),
                package_version,
                cli_version,
            })
        }),
        TextRoute::DesktopIpc => st.store.with(|conn| {
            conn.query_row(
                "SELECT route FROM codex_actions WHERE action_id=?1 AND device_id=?2 AND thread_id=?3",
                rusqlite::params![action_id, device, session.id],
                |row| row.get::<_, String>(0),
            )
            .ok()
            .filter(|stored| stored == "desktop_ipc")
            .map(|_| PersistedOriginal {
                scope_id: format!("codex-native-dev:{}", session.id),
                settings_epoch: SETTINGS_EPOCH_UNPROVEN,
                host_generation: ipc_current_host,
                connection_generation: Some(
                    st.codex_control.adapter.remote_generation().to_string(),
                ),
                thread_id: session.id.clone(),
                // IPC 原动作核对不消费包/CLI 版本（那是原生票的字段）。这里留空，
                // 避免引用只在原生队列家族编入时存在的 PINNED_* 常量——那会让
                // 普通 Windows 构建因模块缺席而无法编译（2026-12-10 实测）。
                package_version: String::new(),
                cli_version: String::new(),
            })
        }),
    }
}

/// **POST `/session-send` 的编排层门**（Task 4 主路径）。
///
/// 返回 `Some(response)` = 本次请求必须按该响应结束（拒绝，或改判为 IPC 路由由
/// 调用方继续既有派发链）；返回 `None` = 编排层不适用或结论为「保持原生队列
/// 路由」，交回调用方的既有分支。
///
/// 语义要点：
/// * 已登记动作（`VerifyOriginalRoute`）**只核原路**，绝不重新选路；
/// * `Refused` → 409 `codex_send_route_changed` + `draftMayBeKept:true`；
/// * `DesktopIpc` → 这里**不改写** `req`（调用方持有可变请求），只返回一个
///   "允许继续" 的信号由调用方处理；为避免与既有 D24 门重复改道，本函数在
///   `DesktopIpc` 时返回 `None`，让调用方的 D24 门完成实际改道。
pub(crate) fn session_send_gate(
    st: &RemoteState,
    device: &str,
    session: &Session,
    intent: DispatchIntent<'_>,
) -> Option<axum::response::Response> {
    let runtime = detect_runtime(session);
    if matches!(runtime, OwnedRuntime::Legacy) {
        return None;
    }
    let evaluation = evaluate_windows_codex_text(st, device, session, "codex", intent);
    match evaluation {
        // 原生路由：交既有 NQ 分支；IPC 路由：交既有 D24 门改道。
        WindowsTextEvaluation::Route { .. } => None,
        WindowsTextEvaluation::Refused { reason_code } => Some(
            axum::response::IntoResponse::into_response(super::api::json_no_store(
                axum::http::StatusCode::CONFLICT,
                serde_json::json!({
                    "error": reason_code,
                    "reasonCode": reason_code,
                    "route": "desktop_native_queue",
                    "draftMayBeKept": true,
                }),
            )),
        ),
    }
}

/// **GET `/session-send-info` 的编排层投影**（Task 4 主路径）。
///
/// 只在调用方已确认「显式请求 `codexRoute=desktop_native_queue`」时调用；
/// 返回 `Some(view)` = 本次申报由此函数给出，调用方直接返回该视图；
/// 返回 `None` = 编排层不适用（非 Codex App / 非 Windows 策略作用域），
/// 交回既有 D24 兜底路径。
///
/// 投影形状与既有申报体逐字兼容：`injectable` / `route` / `channels` /
/// `visibility` / `textOnly` / `actionId` / `actionTicket` / `ticketExpiresInMs` /
/// `codexWindowsText{presentation,reasonCode,preferences|settingsUnavailable,environment}`。
pub(crate) fn send_info_projection(
    st: &RemoteState,
    device: &str,
    session: &Session,
    agent: &str,
) -> Option<serde_json::Value> {
    let evaluation = evaluate_windows_codex_text(st, device, session, agent, DispatchIntent::Offer);
    let runtime = detect_runtime(session);
    // 非 Codex App 会话、或运行策略不在 M2 作用域（`Legacy`）时不由本层申报：
    // 那属于普通发行/Mac AX/其它工具的既有路径，必须逐字不变。
    if agent != "codex" || matches!(runtime, OwnedRuntime::Legacy) {
        return None;
    }
    let mut text = serde_json::json!({});
    // 偏好投影：与 D24 申报体同源（一次读取，判据与投影不分叉）。
    match st
        .store
        .with(crate::remote::read_windows_codex_text_settings_conn)
    {
        Ok(prefs) => {
            text["preferences"] = serde_json::json!({
                "nativeThread": {
                    "effective": prefs.native_thread.effective,
                    "explicit": prefs.native_thread.explicit,
                },
                "ipcTextCompat": {
                    "effective": prefs.ipc_text_compat.effective,
                    "explicit": prefs.ipc_text_compat.explicit,
                },
            });
        }
        Err(_) => text["settingsUnavailable"] = serde_json::json!(true),
    }
    text["environment"] = serde_json::json!(match runtime {
        OwnedRuntime::ScopedDev { .. } => "scoped_native",
        // 普通 Windows dev 的可信运行态：独立环境名（不是专用 scoped_native，
        // 也不沿用 inactive——前端据此区分「未启用」与「普通实例可发送」）。
        OwnedRuntime::OrdinaryWindowsDev { .. } => "ordinary_native",
        OwnedRuntime::DevEnvironmentOff => "inactive",
        OwnedRuntime::Legacy => "inactive",
    });
    match evaluation {
        WindowsTextEvaluation::Route { route, ticket } => {
            text["presentation"] =
                serde_json::json!(presentation_of(&WindowsTextEvaluation::Route {
                    route,
                    ticket: None,
                }));
            text["reasonCode"] = serde_json::Value::Null;
            let route_wire = route_wire(route);
            let mut view = serde_json::json!({
                "injectable": true,
                "route": route_wire,
                "channels": [route_wire],
                "visibility": "realtime",
                "textOnly": true,
                "codexWindowsText": text,
            });
            if let Some(ticket) = ticket {
                view["actionId"] = serde_json::json!(ticket.action_id);
                view["actionTicket"] = serde_json::json!(ticket.token);
                view["ticketExpiresInMs"] = serde_json::json!(ticket.ttl_ms);
            }
            Some(view)
        }
        WindowsTextEvaluation::Refused { reason_code } => {
            text["presentation"] = serde_json::json!("thread_ineligible");
            text["reasonCode"] = serde_json::json!(reason_code);
            Some(serde_json::json!({
                "injectable": false,
                "route": route_wire(TextRoute::NativeQueue),
                "reasonCode": reason_code,
                "textOnly": true,
                "codexWindowsText": text,
            }))
        }
    }
}

/// 供 handler 的单测/集成测试复用：把编排结论投影成 wire 值。
pub(crate) fn presentation_of(evaluation: &WindowsTextEvaluation) -> &'static str {
    match evaluation {
        WindowsTextEvaluation::Route {
            route: TextRoute::NativeQueue,
            ..
        } => "native_ready",
        WindowsTextEvaluation::Route {
            route: TextRoute::DesktopIpc,
            ..
        } => "ipc_compat",
        WindowsTextEvaluation::Refused { .. } => "thread_ineligible",
    }
}

// ============================================================
// 测试：编排层的路由结论与 D24 边界
// ============================================================
//
// 这些用例只经 `install_windows_text_test_facts` 注入事实，不碰真实 Store /
// reader / IPC 连接；判定完全由 `select_windows_codex_app_text_route` 与
// 编排层的取证循环完成，因此这里断言的就是生产路径的同一套判据。
#[cfg(all(windows, test))]
mod tests {
    use super::*;

    fn session() -> Session {
        Session {
            id: "01a17628-1111-7def-8123-000000000001".into(),
            agent_type: crate::session::AgentType::Codex,
            project_name: String::new(),
            project_path: String::new(),
            title: None,
            git_branch: None,
            github_url: None,
            status: crate::session::SessionStatus::Idle,
            last_message: None,
            last_message_role: None,
            last_message_subagent_report: false,
            flap_from_subagent_activity: false,
            last_activity_at: String::new(),
            pid: 4242,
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

    /// 一个「共享门全过 + 原生合格」的基线事实。
    fn baseline() -> WindowsTextTestFacts {
        let s = session();
        WindowsTextTestFacts {
            runtime: TestRuntime::ScopedDev {
                scope_id: "codex-native-dev:test".into(),
                approved_thread: s.id.clone(),
            },
            native_pref: Some(true),
            compat_pref: Some(true),
            settings_unavailable: false,
            assembly_present: true,
            assembly_proven_absent: false,
            approved_device: Some("dev-1".into()),
            store_scope: Some("codex-native-dev:test".into()),
            host_generation: Some("host-1".into()),
            thread_busy: Some(false),
            formal_complete: true,
            barrier_present: false,
            queue_paused: false,
            write_gate_open: true,
            ipc_peer_ok: true,
            ipc_send_proven: true,
            ipc_fresh_idle: true,
            ipc_no_pending: true,
        }
    }

    fn evaluate(facts: WindowsTextTestFacts) -> WindowsTextEvaluation {
        install_windows_text_test_facts(Some(facts));
        let s = session();
        let st = dummy_state();
        let result = evaluate_windows_codex_text(&st, "dev-1", &s, "codex", DispatchIntent::Offer);
        install_windows_text_test_facts(None);
        result
    }

    /// 测试用 `RemoteState`：复用 `server::test_state()`（完整字段、内存设备库、
    /// 零接触真实 `~/.tuvis`）。编排层的事实全部经 `install_windows_text_test_facts`
    /// 注入，因此这里的 store/session 源不参与判定。
    fn dummy_state() -> std::sync::Arc<crate::remote::server::RemoteState> {
        crate::remote::server::tests::test_state()
    }

    #[test]
    fn native_ready_when_scoped_dev_and_native_qualified() {
        let e = evaluate(baseline());
        assert_eq!(presentation_of(&e), "native_ready", "{e:?}");
        assert!(matches!(
            e,
            WindowsTextEvaluation::Route {
                route: TextRoute::NativeQueue,
                ..
            }
        ));
    }

    #[test]
    fn ipc_compat_when_native_proven_absent_and_channel_qualified() {
        let mut f = baseline();
        f.assembly_present = false;
        f.assembly_proven_absent = true;
        let e = evaluate(f);
        assert_eq!(presentation_of(&e), "ipc_compat", "{e:?}");
        assert!(matches!(
            e,
            WindowsTextEvaluation::Route {
                route: TextRoute::DesktopIpc,
                ..
            }
        ));
    }

    /// D24 的核心边界：**任何未知/故障理由都不得产生 DesktopIpc**。
    ///
    /// 每条用例都同时把 `assembly_proven_absent = true`（人为让 (a) 成立），
    /// 以证明拒绝来自后续条件，而不是「装配态不是 ProvenAbsent」这一条。
    #[test]
    fn fault_reasons_never_produce_desktop_ipc() {
        #[allow(clippy::type_complexity)]
        let cases: Vec<(&str, fn(&mut WindowsTextTestFacts))> = vec![
            ("线程忙", |f: &mut WindowsTextTestFacts| {
                f.thread_busy = Some(true)
            }),
            ("空闲不可证", |f: &mut WindowsTextTestFacts| {
                f.thread_busy = None
            }),
            ("正式历史不完整", |f: &mut WindowsTextTestFacts| {
                f.formal_complete = false
            }),
            ("宿主代际不可证", |f: &mut WindowsTextTestFacts| {
                f.host_generation = None
            }),
            ("存在未决屏障", |f: &mut WindowsTextTestFacts| {
                f.barrier_present = true
            }),
            ("队列暂停", |f: &mut WindowsTextTestFacts| {
                f.queue_paused = true
            }),
            ("共享写门关闭", |f: &mut WindowsTextTestFacts| {
                f.write_gate_open = false
            }),
            ("IPC 发送能力未证", |f: &mut WindowsTextTestFacts| {
                f.ipc_send_proven = false
            }),
            ("IPC peer 不合格", |f: &mut WindowsTextTestFacts| {
                f.ipc_peer_ok = false
            }),
            ("设备未批准", |f: &mut WindowsTextTestFacts| {
                f.approved_device = None
            }),
            ("设置不可读", |f: &mut WindowsTextTestFacts| {
                f.settings_unavailable = true
            }),
        ];
        for (label, mutate) in cases {
            let mut f = baseline();
            f.assembly_present = false;
            f.assembly_proven_absent = true;
            mutate(&mut f);
            let e = evaluate(f);
            assert!(
                matches!(e, WindowsTextEvaluation::Refused { .. }),
                "{label} 必须被拒绝，实际 {e:?}"
            );
            assert_ne!(
                presentation_of(&e),
                "ipc_compat",
                "{label} 绝不能产出 ipc_compat"
            );
        }
    }

    #[test]
    fn both_preferences_off_refuses_with_routes_disabled() {
        let mut f = baseline();
        f.native_pref = Some(false);
        f.compat_pref = Some(false);
        let e = evaluate(f);
        assert_eq!(presentation_of(&e), "thread_ineligible");
        assert!(
            matches!(
                e,
                WindowsTextEvaluation::Refused {
                    reason_code: crate::remote::codex_app_text_route::REASON_ROUTES_DISABLED
                }
            ),
            "{e:?}"
        );
    }

    #[test]
    fn ordinary_dev_environment_inactive() {
        let mut f = baseline();
        f.runtime = TestRuntime::DevEnvironmentOff;
        let e = evaluate(f);
        assert_eq!(presentation_of(&e), "thread_ineligible");
        assert!(
            matches!(
                e,
                WindowsTextEvaluation::Refused {
                    reason_code: crate::remote::codex_app_text_route::REASON_ENV_INACTIVE
                }
            ),
            "{e:?}"
        );
    }

    /// 错 A：专用作用域批准的线程与请求线程不同 → 必须在昂贵事实之前拒绝。
    #[test]
    fn wrong_thread_is_refused_before_expensive_facts() {
        let mut f = baseline();
        f.runtime = TestRuntime::ScopedDev {
            scope_id: "codex-native-dev:test".into(),
            approved_thread: "01a17628-2222-7def-8123-000000000002".into(),
        };
        let e = evaluate(f);
        assert_eq!(presentation_of(&e), "thread_ineligible");
        assert!(
            matches!(
                e,
                WindowsTextEvaluation::Refused {
                    reason_code: crate::remote::codex_app_text_route::REASON_THREAD_NOT_APPROVED
                }
            ),
            "{e:?}"
        );
    }
}
