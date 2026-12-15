//! Windows Codex App 纯文本新动作的**纯策略**路由判定（M2 dev 原生优先）。
//!
//! 设计依据：
//! - `docs/engineering/decisions/2026-12-09-codex-native-task4-5-dev-routing-design.md`
//!   §2「共享判定与按需证据」、§3「GET、POST、持久动作和最终写入」、§6；
//! - 计划 `docs/engineering/plans/2026-12-09-codex-windows-native-dev-a-to-a.md` §2
//!   路由契约矩阵。
//!
//! # 硬边界
//!
//! - 本模块**不读 SQLite、不启动 reader、不查找 PID、不发 IPC/CLI**。全部事实由
//!   调用方以 typed facts 传入；缺失的事实用 [`Fact::NotChecked`] 表达，策略返回
//!   [`TextRouteDecision::Need`]，编排层只拉取被请求的那一组证据。因此被排除的
//!   通道可以通过调用计数断言「实际未被调用」。
//! - [`select_windows_codex_app_text_route`] 只处理**从未冻结的新动作**
//!   （[`DispatchIntent::Offer`]）或对原票给定路由的验证
//!   （[`DispatchIntent::VerifyOriginalRoute`]）。已登记/已发/结果未知的动作由
//!   [`project_registered_action`] 按持久事实投影，绝无通向新策略的边（原生受理、
//!   结果未知、超时或丢回执都不回落）。
//! - 原生「未装配」只能由 [`prove_native_absent`] 在全部正向证据齐备时生成
//!   [`AssemblyState::ProvenAbsent`]；reader 失败、candidate 关闭、CLI 探测失败、
//!   资料不可证等一律不能冒充。带原生 dev 声明却缺 feature/reader/permit 的启动
//!   是真失败，不会产生可信 scope。
//!
//! # reason code
//!
//! 常量逐字对齐 `remote/codex_native_queue.rs`、`remote/codex_native_queue_identity.rs`
//! 与 `remote/codex_ipc.rs` 的既有契约。本文件刻意不依赖 crate 其它模块，以便作为
//! 纯策略单元在任何平台独立编译与测试；生产接线时应改为引用生产常量，保持逐字一致。
//!
//! # 明确的范围边界
//!
//! 正文形态门（纯文本、无附件引用、无 `queueOnly`/`bypass`）由 HTTP handler 在进入
//! 本策略**之前**完成——纯策略不接收正文，也不解析附件标记。本模块只判定「设备/A/
//! 宿主/偏好/证据」这一层。`instanceId` 作为形态事实保留在 [`CodexAppSession`] 上，
//! 因为它同时影响 A 对位。

/// 原生队列路由名。
pub const ROUTE_NATIVE_QUEUE: &str = "desktop_native_queue";
/// Desktop IPC 兼容路由名。
pub const ROUTE_DESKTOP_IPC: &str = "desktop_ipc";

// ---- 环境 / 装配 / 设置拒绝码 ----
/// 普通 Windows dev：偏好可见，但无可信 A 范围，新写路径关闭。
pub const REASON_ENV_INACTIVE: &str = "codex_windows_native_env_inactive";
/// 专用 scope 内两个偏好都关。
pub const REASON_ROUTES_DISABLED: &str = "codex_windows_text_routes_disabled";
/// 可信地缺原生装配（`ProvenAbsent`），且兼容未显式开启。
pub const REASON_NOT_ASSEMBLED: &str = "codex_windows_native_not_assembled";
/// 设置快照不可读（SQL/连接失败，不得洗成缺省值）。
pub const REASON_SETTINGS_UNAVAILABLE: &str = "codex_windows_text_settings_unavailable";
/// 共享写门关闭。
pub const REASON_WRITE_GATED: &str = "codex_windows_text_write_gated";

// ---- 路由 / 作用域拒绝码 ----
/// 原票路由、作用域或设置 epoch 已变化。
pub const REASON_ROUTE_CHANGED: &str = "codex_send_route_changed";
/// 隔离运行态作用域非法。
pub const REASON_SCOPE_INVALID: &str = "nq_scope_invalid";
/// 隔离数据根未与日用根分离。
pub const REASON_DATA_ROOT_NOT_ISOLATED: &str = "nq_data_root_not_isolated";
pub const REASON_DEVICE_NOT_APPROVED: &str = "nq_device_not_approved";
pub const REASON_THREAD_NOT_APPROVED: &str = "nq_thread_not_approved";
pub const REASON_NOT_APP_SESSION: &str = "nq_not_app_session";
pub const REASON_THREAD_MISSING: &str = "nq_thread_missing";
pub const REASON_REPARSE_OR_CROSS_ROOT: &str = "nq_reparse_or_cross_root";

// ---- 宿主 / CLI / 线程 / 账本拒绝码 ----
pub const REASON_OFFICIAL_HOST_MISSING: &str = "nq_official_host_missing";
pub const REASON_OFFICIAL_HOST_AMBIGUOUS: &str = "nq_official_host_ambiguous";
pub const REASON_HOST_GENERATION_CHANGED: &str = "nq_host_generation_changed";
pub const REASON_PACKAGE_CLI_UNVERIFIED: &str = "nq_package_cli_unverified";
pub const REASON_CLI_NOT_IN_PACKAGE: &str = "nq_cli_not_in_package";
pub const REASON_CLI_DIGEST_MISMATCH: &str = "nq_cli_digest_mismatch";
pub const REASON_CLI_QUEUE_UNSUPPORTED: &str = "nq_cli_queue_unsupported";
pub const REASON_THREAD_BUSY: &str = "nq_thread_busy";
pub const REASON_THREAD_IDLE_UNPROVEN: &str = "nq_thread_idle_unproven";
pub const REASON_ACTION_UNRESOLVED: &str = "nq_action_unresolved";
pub const REASON_FORMAL_HISTORY_UNAVAILABLE: &str = "nq_formal_history_unavailable";
pub const REASON_QUEUE_PAUSED: &str = "queue_paused";
pub const REASON_TICKET_STORE_UNAVAILABLE: &str = "nq_ticket_store_unavailable";

// ---- IPC 兼容拒绝码 ----
/// 当前实例的 IPC 文本发送能力未验证（键字符串相同/协议词表出现 Send 都不算证据）。
pub const REASON_CAPABILITY_UNVERIFIED: &str = "capability_unverified";
/// 已验证的 IPC 连接暂不可用（连接代际漂移、瞬断）。
pub const REASON_CAPABILITY_UNAVAILABLE: &str = "capability_unavailable";

// ============================================================
// 三态事实标记与装配状态
// ============================================================

/// 每组按需事实的显式三态。`NotChecked` 与 `Refused` 都不能互相代值，也不能被
/// 当作「缺省通过」。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fact<T> {
    /// 尚未取证：编排层必须按 [`TextRouteDecision::Need`] 拉取后再判定。
    NotChecked,
    /// 已取证且通过，携带该组结论。
    Proven(T),
    /// 已取证且失败，携带**精确 reason code**。
    Refused(&'static str),
}

impl<T> Fact<T> {
    pub fn proven(value: T) -> Self {
        Self::Proven(value)
    }

    pub fn refused(code: &'static str) -> Self {
        Self::Refused(code)
    }

    pub fn is_not_checked(&self) -> bool {
        matches!(self, Self::NotChecked)
    }
}

/// 原生发送执行器的装配状态。
///
/// `ProvenAbsent` 只能由 [`prove_native_absent`] 构造（凭证字段私有），普通构建
/// 未编 feature、candidate 关闭、reader 失败等**不能**生成。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssemblyState {
    /// 原生发送执行器已编译并完成专用守卫，可按资格使用。
    ///
    /// 注意：设计 §2 明确「带原生 dev 声明却缺 feature/reader/permit 时启动失败，
    /// 不会产生可信 scope」。因此本变体只可能在发送入口已就绪时被构造；不存在
    /// 「Present 但未就绪」的合法状态，策略也不为该状态提供回落。
    Present(NativeAssembly),
    /// 正向确定的「本构建没有原生发送器」。
    ProvenAbsent(AbsentProof),
    /// 装配失败或不可证：既非 Present 也非可信缺席，**任何情况都不得回落**。
    Unavailable(AssemblyUnavailable),
}

/// `Present` 携带的最小装配证据。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeAssembly {
    /// 当时编译进本构建的原生发送入口标识（诊断用，不参与资格判定）。
    pub sender_entry: &'static str,
}

/// 装配不可用的正向原因分类（用于精确拒绝，不用于冒充缺席）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssemblyUnavailable {
    /// 普通构建未编入 dev-scope/native-dev feature。
    NotCompiledIn,
    /// 候选守卫未启用。
    CandidateDisabled,
    /// 正式 reader 找不到/超时/崩溃。
    ReaderUnavailable,
    /// 正式资料不可证（索引/rollout/身份）。
    FactsUnprovable,
    /// 同包 CLI 探测失败。
    CliProbeFailed,
    /// 专用守卫未完成。
    GuardNotCompleted,
    /// 启动目标不是核准的无原生发送器构建。
    BuildNotApproved,
    /// 构建声明了 native-dev，但发送器入口缺失（矛盾配置，按启动失败处理）。
    DeclaredNativeSenderMissing,
}

/// 「正向未装配」证据。**全部字段必须为真**才生成 `ProvenAbsent`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AbsentProofEvidence {
    /// 专用启动守卫已完成（不是启动计划/预检）。
    pub dedicated_guard_completed: bool,
    /// 正式 reader/A 已建立。
    pub formal_reader_established: bool,
    /// 编译时 `windows-codex-dev-scope` 为真。
    pub build_dev_scope: bool,
    /// 编译时 `windows-codex-native-dev` 为假。
    pub build_native_dev: bool,
    /// 启动目标明确是核准的无原生发送器构建。
    pub launch_target_approved_native_sender_free: bool,
    /// 运行态候选开关已启用（可信 scope 成立）。
    pub candidate_enabled: bool,
    /// 正式 reader 健康（`None` = 健康；`Some` = 具体阻塞）。
    pub reader_obstruction: Option<ReaderObstruction>,
    /// 正式资料可证（索引、rollout、同回合身份）。
    pub facts_provable: bool,
    /// 同包 CLI 探测成功。
    pub cli_probe_ok: bool,
}

impl AbsentProofEvidence {
    /// 正向缺席所需的全部证据齐备。
    pub fn all_satisfied() -> Self {
        Self {
            dedicated_guard_completed: true,
            formal_reader_established: true,
            build_dev_scope: true,
            build_native_dev: false,
            launch_target_approved_native_sender_free: true,
            candidate_enabled: true,
            reader_obstruction: None,
            facts_provable: true,
            cli_probe_ok: true,
        }
    }
}

/// reader 的失败形态：都是「不可证」，都不是「未装配」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReaderObstruction {
    NotFound,
    Timeout,
    Crash,
}

/// [`prove_native_absent`] 的结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AbsentProofOutcome {
    Proven(AbsentProof),
    Rejected(AssemblyUnavailable),
}

/// 正向缺席凭证。字段私有：模块外无法伪造。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AbsentProof {
    _seal: (),
}

/// 只有「已完成专用守卫 + 已建立正式 reader/A + 编译时 dev-scope 真而 native-dev
/// 假 + 启动目标明确是核准的无原生发送器构建」才产生 `ProvenAbsent`。
pub fn prove_native_absent(evidence: &AbsentProofEvidence) -> AbsentProofOutcome {
    if !evidence.dedicated_guard_completed {
        return AbsentProofOutcome::Rejected(AssemblyUnavailable::GuardNotCompleted);
    }
    if !evidence.formal_reader_established {
        return AbsentProofOutcome::Rejected(AssemblyUnavailable::ReaderUnavailable);
    }
    if !evidence.build_dev_scope {
        return AbsentProofOutcome::Rejected(AssemblyUnavailable::NotCompiledIn);
    }
    if evidence.build_native_dev {
        return AbsentProofOutcome::Rejected(AssemblyUnavailable::DeclaredNativeSenderMissing);
    }
    if !evidence.launch_target_approved_native_sender_free {
        return AbsentProofOutcome::Rejected(AssemblyUnavailable::BuildNotApproved);
    }
    if !evidence.candidate_enabled {
        return AbsentProofOutcome::Rejected(AssemblyUnavailable::CandidateDisabled);
    }
    if evidence.reader_obstruction.is_some() {
        return AbsentProofOutcome::Rejected(AssemblyUnavailable::ReaderUnavailable);
    }
    if !evidence.facts_provable {
        return AbsentProofOutcome::Rejected(AssemblyUnavailable::FactsUnprovable);
    }
    if !evidence.cli_probe_ok {
        return AbsentProofOutcome::Rejected(AssemblyUnavailable::CliProbeFailed);
    }
    AbsentProofOutcome::Proven(AbsentProof { _seal: () })
}

/// 把正向缺席证据直接映射为装配状态（拒绝分支保持精确原因）。
pub fn assembly_from_absent_evidence(evidence: &AbsentProofEvidence) -> AssemblyState {
    match prove_native_absent(evidence) {
        AbsentProofOutcome::Proven(proof) => AssemblyState::ProvenAbsent(proof),
        AbsentProofOutcome::Rejected(reason) => AssemblyState::Unavailable(reason),
    }
}

// ============================================================
// 设置快照
// ============================================================

/// 一个设置项的生效值与是否显式写过。`explicit = None` 表示缺键/乱串。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Preference {
    pub effective: bool,
    pub explicit: Option<bool>,
}

/// 带 epoch 的设置快照。
///
/// 两个新键：`remote.codex_windows_native_thread`（缺省 `true`）与
/// `remote.codex_windows_ipc_text_compat`（缺省 `false`）。**不复用**
/// `remote.codex_auto_adapt`，也不把旧自动适配值迁移成兼容开。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettingsSnapshot {
    pub epoch: u64,
    pub native_thread: Preference,
    pub ipc_text_compat: Preference,
}

/// 三态布尔解析（纯函数）：先 `trim`，仅小写 `"true"` / `"false"` 为显式值；
/// 缺键、空串、`TRUE`、其它乱串均为 `None`（视同未写）。
pub fn parse_explicit_bool(raw: Option<&str>) -> Option<bool> {
    match raw.map(str::trim) {
        Some("true") => Some(true),
        Some("false") => Some(false),
        _ => None,
    }
}

impl SettingsSnapshot {
    pub fn from_raw(epoch: u64, native_raw: Option<&str>, compat_raw: Option<&str>) -> Self {
        Self::from_explicit(
            epoch,
            parse_explicit_bool(native_raw),
            parse_explicit_bool(compat_raw),
        )
    }

    pub fn from_explicit(epoch: u64, native: Option<bool>, compat: Option<bool>) -> Self {
        Self {
            epoch,
            native_thread: Preference {
                effective: native.unwrap_or(true),
                explicit: native,
            },
            ipc_text_compat: Preference {
                effective: compat.unwrap_or(false),
                explicit: compat,
            },
        }
    }

    /// 专用 scope 中是否请求原生优先。
    ///
    /// 设计 §1：**只有 `explicit=Some(false)` 允许跳过已装配的原生发送资格**；
    /// 缺键或显式 `true` 都请求原生优先。此判据刻意读 `explicit` 而不是
    /// `effective`，让「缺省值将来若变化不回退此语义」在类型层面显式可见。
    pub fn requests_native_priority(&self) -> bool {
        self.native_thread.explicit != Some(false)
    }

    /// 兼容 IPC 文本是否被**显式**开启。只有显式 `true` 才可能触发兼容查询；
    /// 缺键（生效值仍是 false）与显式 `false` 都不触发。
    pub fn compat_explicitly_on(&self) -> bool {
        self.ipc_text_compat.explicit == Some(true)
    }
}

// ============================================================
// 输入：运行策略、设备、会话、派发意图与事实组
// ============================================================

/// 运行策略边界。
///
/// * `Legacy`：旧候选 / 普通发行 / Mac AX / Codex CLI / 其它工具，不进入本策略；
/// * `DevEnvironmentOff`：编入 policy 但**无**可信运行态，偏好可见、新写关闭；
/// * `OrdinaryWindowsDev`：普通 Windows debug `pnpm tauri:dev` 的可信运行态。
///   它**不**固定 A、不读专用 profile；目标由每次动作从已认证卡面 + 认可根证明
///   （见 `remote::ordinary_dev_native_send`）。与 `ScopedDev` 的差别只在来源：
///   两者都只承认自己已证明的那一张卡；
/// * `ScopedDev`：专用 dev scope（独立监听持有）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuntimePolicyRef<'a> {
    /// 旧候选 / 普通发行 / Mac AX / Codex CLI / 其它工具：不进入本策略。
    Legacy,
    /// 普通 Windows dev（编入 policy 但无可信 A）：偏好可见，新写关闭。
    DevEnvironmentOff,
    /// 普通 Windows dev 的可信运行态（按动作绑定目标，无固定 A）。
    OrdinaryWindowsDev(OrdinaryWindowsDevRef<'a>),
    /// 专用 dev scope（独立监听持有）：唯一可选择的运行态。
    ScopedDev(ScopedDevRef<'a>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScopedDevRef<'a> {
    pub scope_id: &'a str,
    pub approved_thread: &'a str,
}

/// 普通 Windows dev 的可信运行态引用（无固定 A；目标由动作绑定给出）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OrdinaryWindowsDevRef<'a> {
    /// 启动期一次性构造的 scope 标识（含启动代际与 Store 根标识摘要）。
    pub scope_id: &'a str,
    /// 本次动作绑定证明的目标线程（来自当前卡 + 认可根，不是请求字段）。
    pub bound_thread: &'a str,
}

/// 已验设备（认证已通过；批准是另一条事实）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifiedDevice<'a> {
    pub device_id: &'a str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionForm {
    App,
    Cli,
}

/// 已解析的 Codex App 会话/线程 A。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CodexAppSession<'a> {
    pub thread_id: &'a str,
    pub form: SessionForm,
    /// Codex App 专用路径不接受 `instanceId`。
    pub instance_id: Option<&'a str>,
}

/// 派发意图：只表示**从未冻结**的动作。
///
/// 已登记、已发原票且可能出网、原生已受理、结果未知或超时的动作**没有**任何
/// 变体可表达——它们只能走 [`project_registered_action`] 的只读投影。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DispatchIntent<'a> {
    /// 新动作：按当前设置与事实选路。
    Offer,
    /// 验证原票给出的路由：只核对这一条路，绝不询问另一条路找替代。
    VerifyOriginalRoute(OriginalOffer<'a>),
}

/// 原票（GET 签发的 offer）中与路由绑定的事实。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OriginalOffer<'a> {
    pub route: TextRoute,
    pub scope_id: &'a str,
    pub settings_epoch: u64,
    /// 签发时的官方宿主代际。
    pub host_generation: &'a str,
    /// 仅 IPC 票：签发时的连接代际。
    pub connection_generation: Option<&'a str>,
    /// 仅 IPC 票：签发时的精确键 `(local, A)`。
    pub ipc_thread_key: Option<ThreadKeyRef<'a>>,
    /// 仅原生票：签发时的包/CLI 版本。
    pub native_pin: Option<NativeTicketPin<'a>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeTicketPin<'a> {
    pub package_version: &'a str,
    pub cli_version: &'a str,
}

/// 两条路由的稳定标识。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextRoute {
    NativeQueue,
    DesktopIpc,
}

/// 本机 Thread 复合键。生产只构造 `host_id = "local"`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThreadKeyRef<'a> {
    pub host_id: &'a str,
    pub thread_id: &'a str,
}

// ---- 共享事实（CommonFacts）----

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommonFacts<'a> {
    /// 可信 scope 与隔离库绑定。
    pub store_scope: Fact<StoreScopeFacts<'a>>,
    /// 设备已批准，且**批准的就是本次已验设备**（`Proven` 携带绑定证据）。
    pub device_approved: Fact<DeviceApproval<'a>>,
    /// 线程 A 已批准。
    pub thread_approved: Fact<ThreadApproval>,
    /// 官方宿主身份与**当前**代际。
    pub official_host: Fact<OfficialHostFacts<'a>>,
    /// 正式绑定（A 的索引/rollout/来源）。
    pub formal_binding: Fact<FormalBindingFacts<'a>>,
    /// 可证空闲（`Proven` = 正向证明空闲）。
    pub idle: Fact<IdleProof>,
    /// 完整正式历史。
    pub formal_history: Fact<FormalHistoryProof>,
    /// 跨通道未决屏障已清。
    pub barrier: Fact<BarrierClear>,
    pub paused: Fact<NotPaused>,
    /// 共享写门开。
    pub write_gate: Fact<WriteGateOpen>,
}

impl<'a> CommonFacts<'a> {
    pub fn not_checked() -> Self {
        Self {
            store_scope: Fact::NotChecked,
            device_approved: Fact::NotChecked,
            thread_approved: Fact::NotChecked,
            official_host: Fact::NotChecked,
            formal_binding: Fact::NotChecked,
            idle: Fact::NotChecked,
            formal_history: Fact::NotChecked,
            barrier: Fact::NotChecked,
            paused: Fact::NotChecked,
            write_gate: Fact::NotChecked,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoreScopeFacts<'a> {
    pub scope_id: &'a str,
    /// 隔离库确实绑定到该 scope 的根（未跨根、未重解析）。
    pub store_isolated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OfficialHostFacts<'a> {
    pub generation: &'a str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FormalBindingFacts<'a> {
    pub thread_id: &'a str,
}

/// 正向后备标记：这些 unit struct 表示「该门已通过」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceApproval<'a> {
    /// 已批准设备的 ID；必须与 [`VerifiedDevice::device_id`] 逐字相同。
    pub approved_device_id: &'a str,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThreadApproval;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdleProof;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FormalHistoryProof;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BarrierClear;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotPaused;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WriteGateOpen;

// ---- 原生事实（NativeFacts）----

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeFacts<'a> {
    pub assembly: AssemblyState,
    /// R6 结果（绑定 A / 当前宿主代际）。
    pub r6: Fact<R6Facts<'a>>,
    /// 同包 CLI 与包身份。
    pub cli: Fact<NativeCliFacts<'a>>,
    /// 逐操作 Send 语义证据。
    pub evidence: Fact<NativePerOpEvidence>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct R6Facts<'a> {
    pub bound_thread: &'a str,
    pub host_generation: &'a str,
    /// 证据来源操作（内部保留，公开 reason 不直接使用类型名）。
    pub stage: R6Stage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum R6Stage {
    VerifyBoundA,
    ReadBusyA,
    CaptureWatermarkA,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeCliFacts<'a> {
    pub package_version: &'a str,
    pub cli_version: &'a str,
    /// 包/CLI/摘要/版本组合命中已确证白名单。
    pub pin_matches: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativePerOpEvidence {
    /// 逐操作 Send 契约与语义证据在当前代际仍适用。
    pub send_semantics_current: bool,
}

// ---- IPC 事实（IpcFacts）----

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IpcFacts<'a> {
    /// 同一官方宿主与 A 的精确键、宿主代际、当前连接代际。
    pub peer: Fact<IpcPeerFacts<'a>>,
    /// 实际 Send 语义证据（键字符串相同/协议词表出现 Send 都不算）。
    pub send_evidence: Fact<IpcSendEvidence<'a>>,
    /// 新鲜空闲。
    pub fresh_idle: Fact<IpcFreshIdle>,
    /// 无未决意图。
    pub pending: Fact<IpcNoPending>,
}

impl<'a> IpcFacts<'a> {
    pub fn not_checked() -> Self {
        Self {
            peer: Fact::NotChecked,
            send_evidence: Fact::NotChecked,
            fresh_idle: Fact::NotChecked,
            pending: Fact::NotChecked,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IpcPeerFacts<'a> {
    pub thread_key: ThreadKeyRef<'a>,
    pub host_generation: &'a str,
    pub connection_generation: &'a str,
}

/// IPC 发送证据。**只有** [`Self::ActualSendSemantics`] 可以作为资格；
/// 键字符串相同、协议词表出现 `Send`、方法名/schema 存在都只是诊断。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpcSendEvidence<'a> {
    ActualSendSemantics {
        host_generation: &'a str,
        connection_generation: &'a str,
    },
    KeyStringOnly,
    ProtocolVocabularyOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IpcFreshIdle;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IpcNoPending;

// ============================================================
// 输入总成与决策
// ============================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsCodexTextInput<'a> {
    pub runtime: RuntimePolicyRef<'a>,
    pub device: VerifiedDevice<'a>,
    pub session: CodexAppSession<'a>,
    /// 设置快照带 epoch；不可读时用 `Refused(codex_windows_text_settings_unavailable)`。
    pub settings: Fact<SettingsSnapshot>,
    pub intent: DispatchIntent<'a>,
    pub common: CommonFacts<'a>,
    pub native: NativeFacts<'a>,
    pub ipc: IpcFacts<'a>,
}

/// 按需证据请求：编排层只拉取被请求的那一组。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FactRequest {
    Shared,
    Native,
    Ipc,
}

/// 通过资格的原生队列准入（绑定 A、宿主代际、包/CLI 版本与设置 epoch）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeQueueAdmission {
    pub thread_id: String,
    pub host_generation: String,
    pub package_version: String,
    pub cli_version: String,
    pub settings_epoch: u64,
}

/// 已验证的 Desktop IPC 发送许可：至少绑定精确 `ThreadKey(local, A)`、已证官方
/// 宿主代际与当前 IPC 连接代际。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedIpcSend {
    pub thread_key: ThreadKeyRefOwned,
    pub host_generation: String,
    pub connection_generation: String,
    pub settings_epoch: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadKeyRefOwned {
    pub host_id: String,
    pub thread_id: String,
}

/// 拒绝的失败类别（视图投影用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureClass {
    EnvironmentInactive,
    RoutesDisabled,
    NotAssembled,
    SettingsUnavailable,
    ScopeUnverified,
    ThreadBusy,
    IdleUnproven,
    FormalHistoryUnavailable,
    HostUnverified,
    LedgerUnavailable,
    Paused,
    WriteGated,
    RouteChanged,
    IpcSendUnverified,
    IpcSendUnavailable,
    Other,
}

/// 刷新提示：用户可以做什么，而不是前端自行改路。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshHint {
    /// 无需刷新（环境/装配/偏好问题）。
    None,
    /// 重新拉取资格（refresh `send-info`）后手动再发。
    RefreshEligibility,
    /// 只能在电脑端处理（设置/兼容探测）。
    DesktopOnly,
}

/// 精确拒绝：reason code + 失败类别 + 刷新提示。没有任何字段能携带可继续提交的
/// 替代路由或票据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextRouteRefusal {
    pub reason_code: &'static str,
    pub failure_class: FailureClass,
    pub refresh_hint: RefreshHint,
}

impl TextRouteRefusal {
    pub fn new(reason_code: &'static str) -> Self {
        Self {
            reason_code,
            failure_class: failure_class_of(reason_code),
            refresh_hint: refresh_hint_of(reason_code),
        }
    }
}

fn failure_class_of(code: &'static str) -> FailureClass {
    match code {
        REASON_ENV_INACTIVE => FailureClass::EnvironmentInactive,
        REASON_ROUTES_DISABLED => FailureClass::RoutesDisabled,
        REASON_NOT_ASSEMBLED => FailureClass::NotAssembled,
        REASON_SETTINGS_UNAVAILABLE => FailureClass::SettingsUnavailable,
        REASON_THREAD_BUSY => FailureClass::ThreadBusy,
        REASON_THREAD_IDLE_UNPROVEN => FailureClass::IdleUnproven,
        REASON_FORMAL_HISTORY_UNAVAILABLE => FailureClass::FormalHistoryUnavailable,
        REASON_OFFICIAL_HOST_MISSING
        | REASON_OFFICIAL_HOST_AMBIGUOUS
        | REASON_PACKAGE_CLI_UNVERIFIED
        | REASON_CLI_NOT_IN_PACKAGE
        | REASON_CLI_DIGEST_MISMATCH
        | REASON_CLI_QUEUE_UNSUPPORTED
        | REASON_HOST_GENERATION_CHANGED => FailureClass::HostUnverified,
        REASON_QUEUE_PAUSED => FailureClass::Paused,
        REASON_WRITE_GATED => FailureClass::WriteGated,
        REASON_ROUTE_CHANGED => FailureClass::RouteChanged,
        REASON_TICKET_STORE_UNAVAILABLE => FailureClass::LedgerUnavailable,
        REASON_CAPABILITY_UNVERIFIED => FailureClass::IpcSendUnverified,
        REASON_CAPABILITY_UNAVAILABLE => FailureClass::IpcSendUnavailable,
        REASON_DEVICE_NOT_APPROVED
        | REASON_THREAD_NOT_APPROVED
        | REASON_NOT_APP_SESSION
        | REASON_THREAD_MISSING
        | REASON_REPARSE_OR_CROSS_ROOT
        | REASON_SCOPE_INVALID
        | REASON_DATA_ROOT_NOT_ISOLATED => FailureClass::ScopeUnverified,
        _ => FailureClass::Other,
    }
}

fn refresh_hint_of(code: &'static str) -> RefreshHint {
    match code {
        REASON_SETTINGS_UNAVAILABLE | REASON_CAPABILITY_UNVERIFIED => RefreshHint::DesktopOnly,
        REASON_ROUTE_CHANGED
        | REASON_DEVICE_NOT_APPROVED
        | REASON_THREAD_NOT_APPROVED
        | REASON_NOT_APP_SESSION
        | REASON_THREAD_MISSING
        | REASON_REPARSE_OR_CROSS_ROOT
        | REASON_SCOPE_INVALID
        | REASON_DATA_ROOT_NOT_ISOLATED
        | REASON_OFFICIAL_HOST_MISSING
        | REASON_OFFICIAL_HOST_AMBIGUOUS
        | REASON_HOST_GENERATION_CHANGED
        | REASON_PACKAGE_CLI_UNVERIFIED
        | REASON_CLI_NOT_IN_PACKAGE
        | REASON_CLI_DIGEST_MISMATCH
        | REASON_CLI_QUEUE_UNSUPPORTED
        | REASON_THREAD_BUSY
        | REASON_THREAD_IDLE_UNPROVEN
        | REASON_ACTION_UNRESOLVED
        | REASON_FORMAL_HISTORY_UNAVAILABLE
        | REASON_QUEUE_PAUSED
        | REASON_TICKET_STORE_UNAVAILABLE
        | REASON_WRITE_GATED
        | REASON_CAPABILITY_UNAVAILABLE => RefreshHint::RefreshEligibility,
        _ => RefreshHint::None,
    }
}

/// 路由判定结果。`Need` 不是一条可发送路由；`Refused` 不携带任何票据或替代路由。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextRouteDecision {
    Need(FactRequest),
    NativeQueue(NativeQueueAdmission),
    DesktopIpc(VerifiedIpcSend),
    Refused(TextRouteRefusal),
}

impl TextRouteDecision {
    /// 当前结论对应的实际路由；`Need`/`Refused` 没有可发送路由。
    pub fn route(&self) -> Option<TextRoute> {
        match self {
            Self::NativeQueue(_) => Some(TextRoute::NativeQueue),
            Self::DesktopIpc(_) => Some(TextRoute::DesktopIpc),
            Self::Need(_) | Self::Refused(_) => None,
        }
    }

    /// 是否可作为一个**新动作**继续提交。`Need`/`Refused` 恒 false。
    pub fn injectable(&self) -> bool {
        matches!(self, Self::NativeQueue(_) | Self::DesktopIpc(_))
    }

    pub fn refusal(&self) -> Option<&TextRouteRefusal> {
        match self {
            Self::Refused(refusal) => Some(refusal),
            _ => None,
        }
    }

    pub fn fact_request(&self) -> Option<FactRequest> {
        match self {
            Self::Need(request) => Some(*request),
            _ => None,
        }
    }
}

fn refuse(code: &'static str) -> TextRouteDecision {
    TextRouteDecision::Refused(TextRouteRefusal::new(code))
}

// ============================================================
// 纯策略入口
// ============================================================

/// 选择 Windows Codex App 纯文本新动作的路由。
///
/// 输入只含事实，不含 IO；缺失事实返回 `Need`，不猜测、不默认通过。
pub fn select_windows_codex_app_text_route(input: WindowsCodexTextInput<'_>) -> TextRouteDecision {
    match &input.intent {
        DispatchIntent::Offer => select_new_action(&input),
        DispatchIntent::VerifyOriginalRoute(offer) => verify_original_route(&input, offer),
    }
}

/// 共同门已经通过的视图。
struct ScopedView<'a> {
    host_generation: &'a str,
}

fn select_new_action(input: &WindowsCodexTextInput<'_>) -> TextRouteDecision {
    let snapshot = match &input.settings {
        Fact::NotChecked => return TextRouteDecision::Need(FactRequest::Shared),
        Fact::Refused(code) => return refuse(*code),
        Fact::Proven(snapshot) => *snapshot,
    };
    let scoped = match &input.runtime {
        RuntimePolicyRef::Legacy | RuntimePolicyRef::DevEnvironmentOff => {
            // 普通 Windows dev 未装配可信运行态：只有偏好，没有可信 A 范围。
            return refuse(REASON_ENV_INACTIVE);
        }
        // 普通 dev 可信运行态：scope 来自启动装配，目标来自本次动作绑定。
        RuntimePolicyRef::OrdinaryWindowsDev(ordinary) => ScopedDevRef {
            scope_id: ordinary.scope_id,
            approved_thread: ordinary.bound_thread,
        },
        RuntimePolicyRef::ScopedDev(scoped) => *scoped,
    };

    // 偏好门只作用于**新动作**，且是纯设置判定：两路关闭时无需取证即可拒绝。
    // 原票验证不重跑它：设计 §3.6 规定设置变化只影响冻结前的动作，已发原票仍按
    // 原路核对（epoch 已在前置比较中锁定）。
    if !snapshot.requests_native_priority() && !snapshot.compat_explicitly_on() {
        return refuse(REASON_ROUTES_DISABLED);
    }

    let view = match require_shared_gates(input, &scoped) {
        Ok(view) => view,
        Err(decision) => return decision,
    };

    if snapshot.requests_native_priority() {
        match &input.native.assembly {
            AssemblyState::Present(_) => native_qualified(input, &view, snapshot),
            AssemblyState::ProvenAbsent(_) => {
                if snapshot.compat_explicitly_on() {
                    ipc_qualified(input, &view, snapshot, None)
                } else {
                    refuse(REASON_NOT_ASSEMBLED)
                }
            }
            AssemblyState::Unavailable(reason) => {
                // 未证缺席：即使兼容显式开启也不得回落（不能把初始化故障当缺席）。
                refuse(assembly_unavailable_reason(*reason))
            }
        }
    } else {
        // 只有显式 false 会走到这里（缺省 true 由 `requests_native_priority` 覆盖）。
        if snapshot.compat_explicitly_on() {
            ipc_qualified(input, &view, snapshot, None)
        } else {
            refuse(REASON_ROUTES_DISABLED)
        }
    }
}

fn verify_original_route(
    input: &WindowsCodexTextInput<'_>,
    offer: &OriginalOffer<'_>,
) -> TextRouteDecision {
    let snapshot = match &input.settings {
        Fact::NotChecked => return TextRouteDecision::Need(FactRequest::Shared),
        Fact::Refused(code) => return refuse(*code),
        Fact::Proven(snapshot) => *snapshot,
    };
    let scoped = match &input.runtime {
        RuntimePolicyRef::Legacy | RuntimePolicyRef::DevEnvironmentOff => {
            return refuse(REASON_ENV_INACTIVE);
        }
        // 已登记动作的原路核对：普通 dev 同样只承认本次动作绑定的目标。
        RuntimePolicyRef::OrdinaryWindowsDev(ordinary) => ScopedDevRef {
            scope_id: ordinary.scope_id,
            approved_thread: ordinary.bound_thread,
        },
        RuntimePolicyRef::ScopedDev(scoped) => *scoped,
    };

    // 路由/作用域/设置 epoch 任一变化 → 原票失效。以上均在共同门之前判定，
    // 保证精确归因。
    if offer.scope_id != scoped.scope_id
        || offer.settings_epoch != snapshot.epoch
        || offer.host_generation.is_empty()
    {
        return refuse(REASON_ROUTE_CHANGED);
    }

    let view = match require_shared_gates(input, &scoped) {
        Ok(view) => view,
        Err(decision) => return decision,
    };

    match offer.route {
        TextRoute::NativeQueue => verify_native_offer(input, &view, snapshot, offer),
        TextRoute::DesktopIpc => verify_ipc_offer(input, &view, snapshot, offer),
    }
}

fn require_shared_gates<'a>(
    input: &WindowsCodexTextInput<'a>,
    scoped: &ScopedDevRef<'a>,
) -> Result<ScopedView<'a>, TextRouteDecision> {
    // 形态、实例与 A：错 A / 非 App / 带 instanceId 都在昂贵事实之前拒绝。
    if input.session.form != SessionForm::App || input.session.instance_id.is_some() {
        return Err(refuse(REASON_NOT_APP_SESSION));
    }
    if input.session.thread_id != scoped.approved_thread {
        return Err(refuse(REASON_THREAD_NOT_APPROVED));
    }

    // 批准 / Store / 宿主 / 正式绑定 / 空闲 / 历史 / 屏障 / 暂停 / 写门。
    // 顺序固定：先低成本认证与作用域，再昂贵正式读者事实。
    match &input.common.device_approved {
        Fact::NotChecked => return Err(TextRouteDecision::Need(FactRequest::Shared)),
        Fact::Refused(code) => return Err(refuse(*code)),
        // 批准的必须就是本次已验设备：不能拿甲设备的批准去放乙设备的动作。
        Fact::Proven(approval) if approval.approved_device_id != input.device.device_id => {
            return Err(refuse(REASON_DEVICE_NOT_APPROVED));
        }
        Fact::Proven(_) => {}
    }
    match &input.common.thread_approved {
        Fact::NotChecked => return Err(TextRouteDecision::Need(FactRequest::Shared)),
        Fact::Refused(code) => return Err(refuse(*code)),
        Fact::Proven(_) => {}
    }

    let store_scope = match &input.common.store_scope {
        Fact::NotChecked => return Err(TextRouteDecision::Need(FactRequest::Shared)),
        Fact::Refused(code) => return Err(refuse(*code)),
        Fact::Proven(facts) => facts,
    };
    if store_scope.scope_id != scoped.scope_id {
        return Err(refuse(REASON_SCOPE_INVALID));
    }
    if !store_scope.store_isolated {
        return Err(refuse(REASON_DATA_ROOT_NOT_ISOLATED));
    }

    let host = match &input.common.official_host {
        Fact::NotChecked => return Err(TextRouteDecision::Need(FactRequest::Shared)),
        Fact::Refused(code) => return Err(refuse(*code)),
        Fact::Proven(facts) => facts,
    };
    if host.generation.is_empty() {
        return Err(refuse(REASON_OFFICIAL_HOST_MISSING));
    }

    let binding = match &input.common.formal_binding {
        Fact::NotChecked => return Err(TextRouteDecision::Need(FactRequest::Shared)),
        Fact::Refused(code) => return Err(refuse(*code)),
        Fact::Proven(facts) => facts,
    };
    if binding.thread_id != input.session.thread_id {
        return Err(refuse(REASON_ROUTE_CHANGED));
    }

    match &input.common.idle {
        Fact::NotChecked => return Err(TextRouteDecision::Need(FactRequest::Shared)),
        Fact::Refused(code) => return Err(refuse(*code)),
        Fact::Proven(_) => {}
    }
    match &input.common.formal_history {
        Fact::NotChecked => return Err(TextRouteDecision::Need(FactRequest::Shared)),
        Fact::Refused(code) => return Err(refuse(*code)),
        Fact::Proven(_) => {}
    }
    match &input.common.barrier {
        Fact::NotChecked => return Err(TextRouteDecision::Need(FactRequest::Shared)),
        Fact::Refused(code) => return Err(refuse(*code)),
        Fact::Proven(_) => {}
    }
    match &input.common.paused {
        Fact::NotChecked => return Err(TextRouteDecision::Need(FactRequest::Shared)),
        Fact::Refused(code) => return Err(refuse(*code)),
        Fact::Proven(_) => {}
    }
    match &input.common.write_gate {
        Fact::NotChecked => return Err(TextRouteDecision::Need(FactRequest::Shared)),
        Fact::Refused(code) => return Err(refuse(*code)),
        Fact::Proven(_) => {}
    }

    Ok(ScopedView {
        host_generation: host.generation,
    })
}

fn assembly_unavailable_reason(reason: AssemblyUnavailable) -> &'static str {
    match reason {
        AssemblyUnavailable::NotCompiledIn
        | AssemblyUnavailable::CandidateDisabled
        | AssemblyUnavailable::GuardNotCompleted
        | AssemblyUnavailable::BuildNotApproved
        | AssemblyUnavailable::DeclaredNativeSenderMissing => REASON_NOT_ASSEMBLED,
        AssemblyUnavailable::ReaderUnavailable | AssemblyUnavailable::FactsUnprovable => {
            REASON_FORMAL_HISTORY_UNAVAILABLE
        }
        AssemblyUnavailable::CliProbeFailed => REASON_PACKAGE_CLI_UNVERIFIED,
    }
}

fn native_qualified(
    input: &WindowsCodexTextInput<'_>,
    view: &ScopedView<'_>,
    snapshot: SettingsSnapshot,
) -> TextRouteDecision {
    let r6 = match &input.native.r6 {
        Fact::NotChecked => return TextRouteDecision::Need(FactRequest::Native),
        Fact::Refused(code) => return refuse(*code),
        Fact::Proven(facts) => facts,
    };
    if r6.bound_thread != input.session.thread_id {
        return refuse(REASON_ROUTE_CHANGED);
    }
    if r6.host_generation != view.host_generation {
        return refuse(REASON_HOST_GENERATION_CHANGED);
    }

    let cli = match &input.native.cli {
        Fact::NotChecked => return TextRouteDecision::Need(FactRequest::Native),
        Fact::Refused(code) => return refuse(*code),
        Fact::Proven(facts) => facts,
    };
    if !cli.pin_matches {
        return refuse(REASON_PACKAGE_CLI_UNVERIFIED);
    }

    let evidence = match &input.native.evidence {
        Fact::NotChecked => return TextRouteDecision::Need(FactRequest::Native),
        Fact::Refused(code) => return refuse(*code),
        Fact::Proven(facts) => facts,
    };
    if !evidence.send_semantics_current {
        return refuse(REASON_PACKAGE_CLI_UNVERIFIED);
    }

    TextRouteDecision::NativeQueue(NativeQueueAdmission {
        thread_id: input.session.thread_id.to_string(),
        host_generation: view.host_generation.to_string(),
        package_version: cli.package_version.to_string(),
        cli_version: cli.cli_version.to_string(),
        settings_epoch: snapshot.epoch,
    })
}

fn ipc_qualified(
    input: &WindowsCodexTextInput<'_>,
    view: &ScopedView<'_>,
    snapshot: SettingsSnapshot,
    offer: Option<&OriginalOffer<'_>>,
) -> TextRouteDecision {
    let peer = match &input.ipc.peer {
        Fact::NotChecked => return TextRouteDecision::Need(FactRequest::Ipc),
        Fact::Refused(code) => return refuse(*code),
        Fact::Proven(facts) => facts,
    };
    if peer.thread_key.host_id != "local" || peer.thread_key.thread_id != input.session.thread_id {
        return refuse(REASON_ROUTE_CHANGED);
    }
    if peer.host_generation != view.host_generation {
        return refuse(REASON_HOST_GENERATION_CHANGED);
    }
    if peer.connection_generation.is_empty() {
        return refuse(REASON_CAPABILITY_UNAVAILABLE);
    }
    if let Some(offer) = offer {
        if offer.connection_generation != Some(peer.connection_generation) {
            return refuse(REASON_CAPABILITY_UNAVAILABLE);
        }
        if offer.ipc_thread_key != Some(peer.thread_key) {
            return refuse(REASON_ROUTE_CHANGED);
        }
    }

    let evidence = match &input.ipc.send_evidence {
        Fact::NotChecked => return TextRouteDecision::Need(FactRequest::Ipc),
        Fact::Refused(code) => return refuse(*code),
        Fact::Proven(facts) => facts,
    };
    match evidence {
        IpcSendEvidence::ActualSendSemantics {
            host_generation,
            connection_generation,
        } => {
            if *host_generation != peer.host_generation
                || *connection_generation != peer.connection_generation
            {
                return refuse(REASON_CAPABILITY_UNAVAILABLE);
            }
        }
        // 键字符串相同、协议词表出现 Send 一律不算发送证据。
        IpcSendEvidence::KeyStringOnly | IpcSendEvidence::ProtocolVocabularyOnly => {
            return refuse(REASON_CAPABILITY_UNVERIFIED);
        }
    }

    match &input.ipc.fresh_idle {
        Fact::NotChecked => return TextRouteDecision::Need(FactRequest::Ipc),
        Fact::Refused(code) => return refuse(*code),
        Fact::Proven(_) => {}
    }
    match &input.ipc.pending {
        Fact::NotChecked => return TextRouteDecision::Need(FactRequest::Ipc),
        Fact::Refused(code) => return refuse(*code),
        Fact::Proven(_) => {}
    }

    TextRouteDecision::DesktopIpc(VerifiedIpcSend {
        thread_key: ThreadKeyRefOwned {
            host_id: peer.thread_key.host_id.to_string(),
            thread_id: peer.thread_key.thread_id.to_string(),
        },
        host_generation: peer.host_generation.to_string(),
        connection_generation: peer.connection_generation.to_string(),
        settings_epoch: snapshot.epoch,
    })
}

fn verify_native_offer(
    input: &WindowsCodexTextInput<'_>,
    view: &ScopedView<'_>,
    snapshot: SettingsSnapshot,
    offer: &OriginalOffer<'_>,
) -> TextRouteDecision {
    if offer.host_generation != view.host_generation {
        return refuse(REASON_HOST_GENERATION_CHANGED);
    }
    let Some(pin) = offer.native_pin else {
        return refuse(REASON_ROUTE_CHANGED);
    };
    match &input.native.assembly {
        AssemblyState::Present(_) => {}
        AssemblyState::ProvenAbsent(_) => return refuse(REASON_NOT_ASSEMBLED),
        AssemblyState::Unavailable(reason) => {
            return refuse(assembly_unavailable_reason(*reason));
        }
    }

    // 原生票验证只消费原生自有事实；绝不询问 IPC。
    let r6 = match &input.native.r6 {
        Fact::NotChecked => return TextRouteDecision::Need(FactRequest::Native),
        Fact::Refused(code) => return refuse(*code),
        Fact::Proven(facts) => facts,
    };
    if r6.bound_thread != input.session.thread_id {
        return refuse(REASON_ROUTE_CHANGED);
    }
    if r6.host_generation != view.host_generation {
        return refuse(REASON_HOST_GENERATION_CHANGED);
    }

    let cli = match &input.native.cli {
        Fact::NotChecked => return TextRouteDecision::Need(FactRequest::Native),
        Fact::Refused(code) => return refuse(*code),
        Fact::Proven(facts) => facts,
    };
    if !cli.pin_matches
        || cli.package_version != pin.package_version
        || cli.cli_version != pin.cli_version
    {
        return refuse(REASON_PACKAGE_CLI_UNVERIFIED);
    }

    let evidence = match &input.native.evidence {
        Fact::NotChecked => return TextRouteDecision::Need(FactRequest::Native),
        Fact::Refused(code) => return refuse(*code),
        Fact::Proven(facts) => facts,
    };
    if !evidence.send_semantics_current {
        return refuse(REASON_PACKAGE_CLI_UNVERIFIED);
    }

    TextRouteDecision::NativeQueue(NativeQueueAdmission {
        thread_id: input.session.thread_id.to_string(),
        host_generation: view.host_generation.to_string(),
        package_version: cli.package_version.to_string(),
        cli_version: cli.cli_version.to_string(),
        settings_epoch: snapshot.epoch,
    })
}

fn verify_ipc_offer(
    input: &WindowsCodexTextInput<'_>,
    view: &ScopedView<'_>,
    snapshot: SettingsSnapshot,
    offer: &OriginalOffer<'_>,
) -> TextRouteDecision {
    if offer.host_generation != view.host_generation {
        return refuse(REASON_HOST_GENERATION_CHANGED);
    }
    if offer.connection_generation.is_none() || offer.ipc_thread_key.is_none() {
        return refuse(REASON_ROUTE_CHANGED);
    }

    // IPC 票验证只消费 IPC 自有事实；绝不询问原生。
    ipc_qualified(input, view, snapshot, Some(offer))
}

// ============================================================
// 已登记动作的只读投影（视图投影出口）
// ============================================================

/// 已登记动作的持久事实。已登记动作按原路核对，**不**重新选择路由。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredActionFacts<'a> {
    pub action_id: &'a str,
    pub route: TextRoute,
    pub settings_epoch: u64,
    pub host_generation: &'a str,
    pub connection_generation: Option<&'a str>,
    pub state: RegisteredActionState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegisteredActionState {
    /// 已登记、尚未发送。
    Registered,
    /// 已发出。
    Sent,
    /// 结果未知（丢回执/超时）：保留屏障，不跨路重投。
    UnknownDelivery,
    /// 确认未发送。
    NotSent,
}

/// 已登记动作的投影结果。永远不能产生新票。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredActionProjection {
    pub action_id: String,
    pub route: TextRoute,
    pub settings_epoch: u64,
    pub host_generation: String,
    pub connection_generation: Option<String>,
    pub state: RegisteredActionState,
    /// 恒 false：已登记动作只能原路核对，不能领新票。
    pub can_issue_new_ticket: bool,
    /// 恒 false：投影不是新动作的可发送许可。
    pub injectable_for_new_send: bool,
}

impl RegisteredActionProjection {
    /// 是否需要在原路做只读核对。
    pub fn requires_original_route_check(&self) -> bool {
        matches!(
            self.state,
            RegisteredActionState::Registered
                | RegisteredActionState::Sent
                | RegisteredActionState::UnknownDelivery
        )
    }
}

/// 按持久事实投影已登记动作；不读取任何通道能力，也不改道。
pub fn project_registered_action(facts: &RegisteredActionFacts<'_>) -> RegisteredActionProjection {
    RegisteredActionProjection {
        action_id: facts.action_id.to_string(),
        route: facts.route,
        settings_epoch: facts.settings_epoch,
        host_generation: facts.host_generation.to_string(),
        connection_generation: facts.connection_generation.map(str::to_string),
        state: facts.state,
        can_issue_new_ticket: false,
        injectable_for_new_send: false,
    }
}

/// 客户端显式提交旧路由时：必须先按持久行核对，显式路由与持久路由不一致就拒绝，
/// 不重放另一条路、不创建新行。
pub fn project_registered_action_for_request(
    facts: &RegisteredActionFacts<'_>,
    requested_route: TextRoute,
) -> Result<RegisteredActionProjection, TextRouteRefusal> {
    if requested_route != facts.route {
        return Err(TextRouteRefusal::new(REASON_ROUTE_CHANGED));
    }
    Ok(project_registered_action(facts))
}

// ============================================================
// 单元测试（纯矩阵 RED/GREEN；不触碰 SQLite/reader/PID/网络）
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;

    const SCOPE_ID: &str = "scope-dev-1";
    const DEVICE_ID: &str = "device-1";
    const THREAD_A: &str = "01a17628-1111-7def-8123-000000000001";
    const THREAD_B: &str = "01a17628-1111-7def-8123-000000000002";
    const HOST_GEN: &str = "OpenAI.Codex_26.1201.5006.0_x64__2p2nqsd0c76g0:123:42";
    const HOST_GEN_OLD: &str = "OpenAI.Codex_26.1201.5006.0_x64__2p2nqsd0c76g0:123:41";
    const CONN_GEN: &str = "ipc-connection-7";
    const CONN_GEN_OLD: &str = "ipc-connection-6";
    const EPOCH: u64 = 11;
    const PACKAGE_VERSION: &str = "26.1201.5006.0";
    const CLI_VERSION: &str = "0.174.0-alpha.17";

    fn scoped() -> RuntimePolicyRef<'static> {
        RuntimePolicyRef::ScopedDev(ScopedDevRef {
            scope_id: SCOPE_ID,
            approved_thread: THREAD_A,
        })
    }

    fn ready_common() -> CommonFacts<'static> {
        CommonFacts {
            store_scope: Fact::proven(StoreScopeFacts {
                scope_id: SCOPE_ID,
                store_isolated: true,
            }),
            device_approved: Fact::proven(DeviceApproval {
                approved_device_id: DEVICE_ID,
            }),
            thread_approved: Fact::proven(ThreadApproval),
            official_host: Fact::proven(OfficialHostFacts {
                generation: HOST_GEN,
            }),
            formal_binding: Fact::proven(FormalBindingFacts {
                thread_id: THREAD_A,
            }),
            idle: Fact::proven(IdleProof),
            formal_history: Fact::proven(FormalHistoryProof),
            barrier: Fact::proven(BarrierClear),
            paused: Fact::proven(NotPaused),
            write_gate: Fact::proven(WriteGateOpen),
        }
    }

    fn ready_native() -> NativeFacts<'static> {
        NativeFacts {
            assembly: AssemblyState::Present(NativeAssembly {
                sender_entry: "tuvis-nq-send-v1",
            }),
            r6: Fact::proven(R6Facts {
                bound_thread: THREAD_A,
                host_generation: HOST_GEN,
                stage: R6Stage::CaptureWatermarkA,
            }),
            cli: Fact::proven(NativeCliFacts {
                package_version: PACKAGE_VERSION,
                cli_version: CLI_VERSION,
                pin_matches: true,
            }),
            evidence: Fact::proven(NativePerOpEvidence {
                send_semantics_current: true,
            }),
        }
    }

    fn pending_native() -> NativeFacts<'static> {
        NativeFacts {
            r6: Fact::NotChecked,
            cli: Fact::NotChecked,
            evidence: Fact::NotChecked,
            ..ready_native()
        }
    }

    fn ready_ipc() -> IpcFacts<'static> {
        IpcFacts {
            peer: Fact::proven(IpcPeerFacts {
                thread_key: ThreadKeyRef {
                    host_id: "local",
                    thread_id: THREAD_A,
                },
                host_generation: HOST_GEN,
                connection_generation: CONN_GEN,
            }),
            send_evidence: Fact::proven(IpcSendEvidence::ActualSendSemantics {
                host_generation: HOST_GEN,
                connection_generation: CONN_GEN,
            }),
            fresh_idle: Fact::proven(IpcFreshIdle),
            pending: Fact::proven(IpcNoPending),
        }
    }

    fn absent_assembly() -> AssemblyState {
        assembly_from_absent_evidence(&AbsentProofEvidence::all_satisfied())
    }

    fn input(
        native_raw: Option<&'static str>,
        compat_raw: Option<&'static str>,
    ) -> WindowsCodexTextInput<'static> {
        WindowsCodexTextInput {
            runtime: scoped(),
            device: VerifiedDevice {
                device_id: DEVICE_ID,
            },
            session: CodexAppSession {
                thread_id: THREAD_A,
                form: SessionForm::App,
                instance_id: None,
            },
            settings: Fact::proven(SettingsSnapshot::from_raw(EPOCH, native_raw, compat_raw)),
            intent: DispatchIntent::Offer,
            common: ready_common(),
            native: pending_native(),
            ipc: IpcFacts::not_checked(),
        }
    }

    fn input_with_pending_shared() -> WindowsCodexTextInput<'static> {
        let mut value = input(None, None);
        value.common = CommonFacts::not_checked();
        value
    }

    #[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
    struct ProbeCounts {
        shared: usize,
        native: usize,
        ipc: usize,
    }

    impl ProbeCounts {
        fn total(&self) -> usize {
            self.shared + self.native + self.ipc
        }
    }

    fn fill_shared(input: &mut WindowsCodexTextInput<'static>) {
        if input.settings.is_not_checked() {
            input.settings = Fact::proven(SettingsSnapshot::from_raw(EPOCH, None, None));
        }
        let ready = ready_common();
        if input.common.store_scope.is_not_checked() {
            input.common.store_scope = ready.store_scope;
        }
        if input.common.device_approved.is_not_checked() {
            input.common.device_approved = ready.device_approved;
        }
        if input.common.thread_approved.is_not_checked() {
            input.common.thread_approved = ready.thread_approved;
        }
        if input.common.official_host.is_not_checked() {
            input.common.official_host = ready.official_host;
        }
        if input.common.formal_binding.is_not_checked() {
            input.common.formal_binding = ready.formal_binding;
        }
        if input.common.idle.is_not_checked() {
            input.common.idle = ready.idle;
        }
        if input.common.formal_history.is_not_checked() {
            input.common.formal_history = ready.formal_history;
        }
        if input.common.barrier.is_not_checked() {
            input.common.barrier = ready.barrier;
        }
        if input.common.paused.is_not_checked() {
            input.common.paused = ready.paused;
        }
        if input.common.write_gate.is_not_checked() {
            input.common.write_gate = ready.write_gate;
        }
    }

    /// 模拟设计 §2 的「`Need(Shared|Native|Ipc)` 按需拉取」编排：只有策略请求的
    /// 那一组证据才会被填充，计数即「被排除通道实际未被调用」的证据。
    fn drive(mut input: WindowsCodexTextInput<'static>) -> (TextRouteDecision, ProbeCounts) {
        let mut counts = ProbeCounts::default();
        for _ in 0..8 {
            match select_windows_codex_app_text_route(input.clone()) {
                TextRouteDecision::Need(FactRequest::Shared) => {
                    counts.shared += 1;
                    fill_shared(&mut input);
                }
                TextRouteDecision::Need(FactRequest::Native) => {
                    counts.native += 1;
                    input.native = ready_native();
                }
                TextRouteDecision::Need(FactRequest::Ipc) => {
                    counts.ipc += 1;
                    input.ipc = ready_ipc();
                }
                decision => return (decision, counts),
            }
        }
        panic!("路由判定未收敛：循环 Need 超过 8 次");
    }

    fn assert_native(decision: &TextRouteDecision) -> &NativeQueueAdmission {
        match decision {
            TextRouteDecision::NativeQueue(admission) => admission,
            other => panic!("期望 NativeQueue，实际 {other:?}"),
        }
    }

    fn assert_ipc(decision: &TextRouteDecision) -> &VerifiedIpcSend {
        match decision {
            TextRouteDecision::DesktopIpc(permit) => permit,
            other => panic!("期望 DesktopIpc，实际 {other:?}"),
        }
    }

    fn assert_refused<'a>(decision: &'a TextRouteDecision, code: &str) -> &'a TextRouteRefusal {
        match decision {
            TextRouteDecision::Refused(refusal) => {
                assert_eq!(refusal.reason_code, code, "reason code 不符: {refusal:?}");
                assert!(
                    decision.route().is_none(),
                    "拒绝不得携带可继续提交的替代路由"
                );
                assert!(!decision.injectable(), "拒绝不得标记 injectable");
                refusal
            }
            other => panic!("期望 Refused({code})，实际 {other:?}"),
        }
    }

    fn assert_need(decision: &TextRouteDecision, expected: FactRequest) {
        match decision {
            TextRouteDecision::Need(request) => assert_eq!(*request, expected),
            other => panic!("期望 Need({expected:?})，实际 {other:?}"),
        }
    }

    // ---------- reason code 词表锁定 ----------

    /// 逐字锁定对外 reason code：常量若被改拼写，本用例立刻红。测试内部比对常量
    /// 只能证明「自洽」，本用例才证明「与生产契约逐字一致」。
    #[test]
    fn reason_code_vocabulary_matches_production_contract() {
        let expected: &[(&str, &str)] = &[
            (REASON_ENV_INACTIVE, "codex_windows_native_env_inactive"),
            (REASON_ROUTES_DISABLED, "codex_windows_text_routes_disabled"),
            (REASON_NOT_ASSEMBLED, "codex_windows_native_not_assembled"),
            (
                REASON_SETTINGS_UNAVAILABLE,
                "codex_windows_text_settings_unavailable",
            ),
            (REASON_WRITE_GATED, "codex_windows_text_write_gated"),
            (REASON_ROUTE_CHANGED, "codex_send_route_changed"),
            (REASON_SCOPE_INVALID, "nq_scope_invalid"),
            (REASON_DATA_ROOT_NOT_ISOLATED, "nq_data_root_not_isolated"),
            (REASON_DEVICE_NOT_APPROVED, "nq_device_not_approved"),
            (REASON_THREAD_NOT_APPROVED, "nq_thread_not_approved"),
            (REASON_NOT_APP_SESSION, "nq_not_app_session"),
            (REASON_THREAD_MISSING, "nq_thread_missing"),
            (REASON_REPARSE_OR_CROSS_ROOT, "nq_reparse_or_cross_root"),
            (REASON_OFFICIAL_HOST_MISSING, "nq_official_host_missing"),
            (REASON_OFFICIAL_HOST_AMBIGUOUS, "nq_official_host_ambiguous"),
            (REASON_HOST_GENERATION_CHANGED, "nq_host_generation_changed"),
            (REASON_PACKAGE_CLI_UNVERIFIED, "nq_package_cli_unverified"),
            (REASON_CLI_NOT_IN_PACKAGE, "nq_cli_not_in_package"),
            (REASON_CLI_DIGEST_MISMATCH, "nq_cli_digest_mismatch"),
            (REASON_CLI_QUEUE_UNSUPPORTED, "nq_cli_queue_unsupported"),
            (REASON_THREAD_BUSY, "nq_thread_busy"),
            (REASON_THREAD_IDLE_UNPROVEN, "nq_thread_idle_unproven"),
            (REASON_ACTION_UNRESOLVED, "nq_action_unresolved"),
            (
                REASON_FORMAL_HISTORY_UNAVAILABLE,
                "nq_formal_history_unavailable",
            ),
            (REASON_QUEUE_PAUSED, "queue_paused"),
            (
                REASON_TICKET_STORE_UNAVAILABLE,
                "nq_ticket_store_unavailable",
            ),
            (REASON_CAPABILITY_UNVERIFIED, "capability_unverified"),
            (REASON_CAPABILITY_UNAVAILABLE, "capability_unavailable"),
            (ROUTE_NATIVE_QUEUE, "desktop_native_queue"),
            (ROUTE_DESKTOP_IPC, "desktop_ipc"),
        ];
        for (actual, expected) in expected {
            assert_eq!(actual, expected);
        }
    }

    // ---------- 设置快照契约 ----------

    #[test]
    fn settings_missing_new_keys_default_native_on_and_compat_off() {
        let snapshot = SettingsSnapshot::from_raw(EPOCH, None, None);
        assert_eq!(
            snapshot.native_thread,
            Preference {
                effective: true,
                explicit: None
            }
        );
        assert_eq!(
            snapshot.ipc_text_compat,
            Preference {
                effective: false,
                explicit: None
            }
        );
        assert_eq!(snapshot.epoch, EPOCH);
    }

    #[test]
    fn settings_explicit_values_are_respected() {
        let snapshot = SettingsSnapshot::from_raw(EPOCH, Some("false"), Some("true"));
        assert!(!snapshot.native_thread.effective);
        assert_eq!(snapshot.native_thread.explicit, Some(false));
        assert!(snapshot.ipc_text_compat.effective);
        assert_eq!(snapshot.ipc_text_compat.explicit, Some(true));
    }

    #[test]
    fn settings_native_priority_requires_explicit_false_to_skip_native() {
        // 缺键 → 请求原生；显式 true → 请求原生；只有显式 false 跳过原生。
        assert!(SettingsSnapshot::from_raw(EPOCH, None, None).requests_native_priority());
        assert!(SettingsSnapshot::from_raw(EPOCH, Some("true"), None).requests_native_priority());
        assert!(!SettingsSnapshot::from_raw(EPOCH, Some("false"), None).requests_native_priority());
        // 乱串视同未写 → 仍请求原生。
        assert!(SettingsSnapshot::from_raw(EPOCH, Some("yes"), None).requests_native_priority());
    }

    #[test]
    fn settings_compat_requires_explicit_true() {
        assert!(!SettingsSnapshot::from_raw(EPOCH, None, None).compat_explicitly_on());
        assert!(!SettingsSnapshot::from_raw(EPOCH, None, Some("false")).compat_explicitly_on());
        assert!(!SettingsSnapshot::from_raw(EPOCH, None, Some("1")).compat_explicitly_on());
        assert!(SettingsSnapshot::from_raw(EPOCH, None, Some("true")).compat_explicitly_on());
    }

    #[test]
    fn settings_garbage_native_value_still_requests_native_priority() {
        // 乱串 = 视同未写 = 缺省 true，不得被当作显式关闭而偷偷走兼容 IPC。
        let mut value = input(Some("garbage"), Some("true"));
        value.native = ready_native();
        let (decision, counts) = drive(value);
        assert_native(&decision);
        assert_eq!(counts.ipc, 0);
    }

    #[test]
    fn settings_parse_trims_and_accepts_only_lowercase_bool() {
        assert_eq!(parse_explicit_bool(Some(" true ")), Some(true));
        assert_eq!(parse_explicit_bool(Some("false")), Some(false));
    }

    #[test]
    fn settings_parse_treats_missing_uppercase_and_garbage_as_unwritten() {
        for raw in [
            None,
            Some(""),
            Some("TRUE"),
            Some("False"),
            Some("1"),
            Some("0"),
        ] {
            assert_eq!(parse_explicit_bool(raw), None, "raw={raw:?}");
        }
    }

    #[test]
    fn settings_refused_surfaces_settings_unavailable_without_probing() {
        let mut value = input(None, None);
        value.settings = Fact::refused(REASON_SETTINGS_UNAVAILABLE);
        let (decision, counts) = drive(value);
        assert_refused(&decision, REASON_SETTINGS_UNAVAILABLE);
        assert_eq!(counts.total(), 0);
    }

    #[test]
    fn settings_not_checked_requests_shared_facts_first() {
        let mut value = input(None, None);
        value.settings = Fact::NotChecked;
        assert_need(
            &select_windows_codex_app_text_route(value),
            FactRequest::Shared,
        );
    }

    // ---------- 环境与两路关闭 ----------

    #[test]
    fn ordinary_windows_dev_refuses_env_inactive() {
        let mut value = input(None, Some("true"));
        value.runtime = RuntimePolicyRef::DevEnvironmentOff;
        let (decision, counts) = drive(value);
        assert_refused(&decision, REASON_ENV_INACTIVE);
        assert_eq!(counts.total(), 0);
    }

    #[test]
    fn legacy_policy_is_outside_this_strategy_and_refuses_env_inactive() {
        let mut value = input(None, None);
        value.runtime = RuntimePolicyRef::Legacy;
        let decision = select_windows_codex_app_text_route(value);
        assert_refused(&decision, REASON_ENV_INACTIVE);
    }

    #[test]
    fn scoped_dev_both_preferences_off_refuses_routes_disabled() {
        let value = input(Some("false"), None);
        let (decision, counts) = drive(value);
        assert_refused(&decision, REASON_ROUTES_DISABLED);
        assert_eq!(counts.total(), 0);
    }

    #[test]
    fn native_explicit_false_without_compat_refuses_routes_disabled() {
        let value = input(Some("false"), Some("false"));
        assert_refused(
            &select_windows_codex_app_text_route(value),
            REASON_ROUTES_DISABLED,
        );
    }

    // ---------- 共同门拒绝（精确 reason，且不继续评通道）----------

    fn common_refusal(change: impl FnOnce(&mut WindowsCodexTextInput<'static>), expected: &str) {
        let mut value = input(None, Some("true"));
        change(&mut value);
        let (decision, counts) = drive(value);
        assert_refused(&decision, expected);
        assert_eq!(counts.total(), 0, "共同门拒绝后仍探测了通道");
    }

    macro_rules! common_refusal_test {
        ($name:ident, $change:expr, $code:expr) => {
            #[test]
            fn $name() {
                common_refusal($change, $code);
            }
        };
    }

    common_refusal_test!(
        refusal_device_not_approved,
        |i: &mut WindowsCodexTextInput<'static>| {
            i.common.device_approved = Fact::refused(REASON_DEVICE_NOT_APPROVED);
        },
        REASON_DEVICE_NOT_APPROVED
    );
    common_refusal_test!(
        refusal_thread_not_approved,
        |i: &mut WindowsCodexTextInput<'static>| {
            i.common.thread_approved = Fact::refused(REASON_THREAD_NOT_APPROVED);
        },
        REASON_THREAD_NOT_APPROVED
    );
    common_refusal_test!(
        refusal_thread_missing,
        |i: &mut WindowsCodexTextInput<'static>| {
            i.common.formal_binding = Fact::refused(REASON_THREAD_MISSING);
        },
        REASON_THREAD_MISSING
    );
    common_refusal_test!(
        refusal_reparse_or_cross_root,
        |i: &mut WindowsCodexTextInput<'static>| {
            i.common.formal_binding = Fact::refused(REASON_REPARSE_OR_CROSS_ROOT);
        },
        REASON_REPARSE_OR_CROSS_ROOT
    );
    common_refusal_test!(
        refusal_host_generation_changed,
        |i: &mut WindowsCodexTextInput<'static>| {
            i.common.formal_binding = Fact::refused(REASON_HOST_GENERATION_CHANGED);
        },
        REASON_HOST_GENERATION_CHANGED
    );
    common_refusal_test!(
        refusal_official_host_missing,
        |i: &mut WindowsCodexTextInput<'static>| {
            i.common.official_host = Fact::refused(REASON_OFFICIAL_HOST_MISSING);
        },
        REASON_OFFICIAL_HOST_MISSING
    );
    common_refusal_test!(
        refusal_official_host_ambiguous,
        |i: &mut WindowsCodexTextInput<'static>| {
            i.common.official_host = Fact::refused(REASON_OFFICIAL_HOST_AMBIGUOUS);
        },
        REASON_OFFICIAL_HOST_AMBIGUOUS
    );
    common_refusal_test!(
        refusal_thread_busy,
        |i: &mut WindowsCodexTextInput<'static>| {
            i.common.idle = Fact::refused(REASON_THREAD_BUSY);
        },
        REASON_THREAD_BUSY
    );
    common_refusal_test!(
        refusal_thread_idle_unproven,
        |i: &mut WindowsCodexTextInput<'static>| {
            i.common.idle = Fact::refused(REASON_THREAD_IDLE_UNPROVEN);
        },
        REASON_THREAD_IDLE_UNPROVEN
    );
    common_refusal_test!(
        refusal_action_unresolved,
        |i: &mut WindowsCodexTextInput<'static>| {
            i.common.barrier = Fact::refused(REASON_ACTION_UNRESOLVED);
        },
        REASON_ACTION_UNRESOLVED
    );
    common_refusal_test!(
        refusal_formal_history_unavailable,
        |i: &mut WindowsCodexTextInput<'static>| {
            i.common.formal_history = Fact::refused(REASON_FORMAL_HISTORY_UNAVAILABLE);
        },
        REASON_FORMAL_HISTORY_UNAVAILABLE
    );
    common_refusal_test!(
        refusal_queue_paused,
        |i: &mut WindowsCodexTextInput<'static>| {
            i.common.paused = Fact::refused(REASON_QUEUE_PAUSED);
        },
        REASON_QUEUE_PAUSED
    );
    common_refusal_test!(
        refusal_ticket_store_unavailable,
        |i: &mut WindowsCodexTextInput<'static>| {
            i.common.barrier = Fact::refused(REASON_TICKET_STORE_UNAVAILABLE);
        },
        REASON_TICKET_STORE_UNAVAILABLE
    );
    common_refusal_test!(
        refusal_write_gated,
        |i: &mut WindowsCodexTextInput<'static>| {
            i.common.write_gate = Fact::refused(REASON_WRITE_GATED);
        },
        REASON_WRITE_GATED
    );

    #[test]
    fn refusal_not_app_session_cli_form() {
        common_refusal(
            |i| i.session.form = SessionForm::Cli,
            REASON_NOT_APP_SESSION,
        );
    }

    #[test]
    fn refusal_not_app_session_with_instance_id() {
        let mut value = input(None, Some("true"));
        value.session.instance_id = Some("other-instance");
        let (decision, counts) = drive(value);
        assert_refused(&decision, REASON_NOT_APP_SESSION);
        assert_eq!(counts.total(), 0);
    }

    #[test]
    fn refusal_scope_store_not_isolated() {
        let mut value = input(None, Some("true"));
        value.common.store_scope = Fact::proven(StoreScopeFacts {
            scope_id: SCOPE_ID,
            store_isolated: false,
        });
        let (decision, counts) = drive(value);
        assert_refused(&decision, REASON_DATA_ROOT_NOT_ISOLATED);
        assert_eq!(counts.total(), 0);
    }

    #[test]
    fn refusal_scope_id_mismatch() {
        let mut value = input(None, Some("true"));
        value.common.store_scope = Fact::proven(StoreScopeFacts {
            scope_id: "other-scope",
            store_isolated: true,
        });
        let (decision, counts) = drive(value);
        assert_refused(&decision, REASON_SCOPE_INVALID);
        assert_eq!(counts.total(), 0);
    }

    #[test]
    fn refusal_device_approval_for_a_different_device_is_rejected() {
        // 「已批准」必须绑定到本次已验设备；别的设备的批准不能放行。
        let mut value = input(None, Some("true"));
        value.common.device_approved = Fact::proven(DeviceApproval {
            approved_device_id: "another-device",
        });
        let (decision, counts) = drive(value);
        assert_refused(&decision, REASON_DEVICE_NOT_APPROVED);
        assert_eq!(counts.total(), 0);
    }

    #[test]
    fn refusal_device_approval_precedes_later_unknowns() {
        let mut value = input(None, Some("true"));
        value.common = CommonFacts::not_checked();
        value.common.device_approved = Fact::refused(REASON_DEVICE_NOT_APPROVED);
        let (decision, counts) = drive(value);
        assert_refused(&decision, REASON_DEVICE_NOT_APPROVED);
        assert_eq!(counts.total(), 0, "已拒绝的前置门之后不得再拉取任何证据");
    }

    #[test]
    fn refusal_write_gated_is_a_write_policy_refusal_not_missing_capability() {
        let mut value = input(None, Some("true"));
        value.common.write_gate = Fact::refused(REASON_WRITE_GATED);
        let decision = select_windows_codex_app_text_route(value);
        let refusal = assert_refused(&decision, REASON_WRITE_GATED);
        assert_eq!(refusal.failure_class, FailureClass::WriteGated);
    }

    // ---------- 原生优先与调用计数 ----------

    #[test]
    fn native_effective_with_full_facts_selects_native_queue() {
        // 触发 shared + native 两次按需拉取，但永不请求 IPC。
        let (decision, counts) = drive(input_with_pending_shared());
        let admission = assert_native(&decision);
        assert_eq!(admission.thread_id, THREAD_A);
        assert_eq!(admission.host_generation, HOST_GEN);
        assert_eq!(admission.package_version, PACKAGE_VERSION);
        assert_eq!(admission.cli_version, CLI_VERSION);
        assert_eq!(admission.settings_epoch, EPOCH);
        assert_eq!(counts.shared, 1);
        assert_eq!(counts.native, 1);
        assert_eq!(counts.ipc, 0, "原生已判定时不得探测 IPC");
    }

    #[test]
    fn native_queue_wins_even_when_compat_on_and_ipc_available() {
        // IPC 事实故意保持 NotChecked：如果策略请求了它，driver 就会填成完整可用
        // 并给 counts.ipc 加一。原生胜出时计数必须为 0。
        let (decision, counts) = drive(input(None, Some("true")));
        assert_native(&decision);
        assert_eq!(counts.shared, 0);
        assert_eq!(counts.native, 1);
        assert_eq!(
            counts.ipc, 0,
            "兼容显式开启且 IPC 可用也必须只选原生，不得探测 IPC 发送资格"
        );
    }

    #[test]
    fn native_queue_never_requests_ipc_when_ipc_facts_are_not_checked() {
        let mut value = input(None, Some("true"));
        value.native = ready_native();
        let decision = select_windows_codex_app_text_route(value);
        assert_native(&decision);
        assert_eq!(decision.fact_request(), None);
    }

    #[test]
    fn native_path_requests_native_facts_after_shared() {
        let mut value = input_with_pending_shared();
        value.native = pending_native();
        // 第一次：共享事实未查。
        assert_need(
            &select_windows_codex_app_text_route(value.clone()),
            FactRequest::Shared,
        );
        fill_shared(&mut value);
        // 第二次：共享已证，原生事实未查。
        assert_need(
            &select_windows_codex_app_text_route(value),
            FactRequest::Native,
        );
    }

    #[test]
    fn evidence_request_sequence_never_mixes_channels() {
        // 逐次记录 Need 序列：原生优先时只允许 Shared → Native，绝不出现 Ipc；
        // 兼容路径只允许 Shared → Ipc，绝不出现 Native。序列本身就是「被排除
        // 通道实际未被调用」的调用计数证据。
        fn sequence(mut value: WindowsCodexTextInput<'static>) -> Vec<FactRequest> {
            let mut log = Vec::new();
            for _ in 0..8 {
                match select_windows_codex_app_text_route(value.clone()) {
                    TextRouteDecision::Need(FactRequest::Shared) => {
                        log.push(FactRequest::Shared);
                        fill_shared(&mut value);
                    }
                    TextRouteDecision::Need(FactRequest::Native) => {
                        log.push(FactRequest::Native);
                        value.native = ready_native();
                    }
                    TextRouteDecision::Need(FactRequest::Ipc) => {
                        log.push(FactRequest::Ipc);
                        value.ipc = ready_ipc();
                    }
                    _ => return log,
                }
            }
            panic!("未收敛");
        }

        assert_eq!(
            sequence(input_with_pending_shared()),
            vec![FactRequest::Shared, FactRequest::Native]
        );
        assert_eq!(
            sequence(input(Some("false"), Some("true"))),
            vec![FactRequest::Ipc]
        );
    }

    #[test]
    fn compat_path_checks_shared_gates_before_requesting_ipc() {
        // 兼容路径同样先过共同门：暂停时即便 IPC 事实未查也必须直接拒绝，
        // 不得先花代价去请求 Need(Ipc)。
        let mut value = input(Some("false"), Some("true"));
        value.common.paused = Fact::refused(REASON_QUEUE_PAUSED);
        let decision = select_windows_codex_app_text_route(value);
        assert_refused(&decision, REASON_QUEUE_PAUSED);
    }

    #[test]
    fn native_path_checks_shared_gates_before_requesting_native_facts() {
        let mut value = input(None, None);
        value.common.idle = Fact::refused(REASON_THREAD_BUSY);
        let decision = select_windows_codex_app_text_route(value);
        assert_refused(&decision, REASON_THREAD_BUSY);
    }

    #[test]
    fn proven_absent_still_requires_common_reader_gates() {
        // 两种兼容触发条件只排除原生发送器的专属门，不排除共同正式读者。
        let mut value = input(None, Some("true"));
        value.native.assembly = absent_assembly();
        value.common.formal_history = Fact::refused(REASON_FORMAL_HISTORY_UNAVAILABLE);
        let (decision, counts) = drive(value);
        assert_refused(&decision, REASON_FORMAL_HISTORY_UNAVAILABLE);
        assert_eq!(counts.ipc, 0, "共同门失败时不得先去探测 IPC");
    }

    #[test]
    fn native_explicit_off_still_requires_common_reader_gates() {
        let mut value = input(Some("false"), Some("true"));
        value.common.idle = Fact::refused(REASON_THREAD_IDLE_UNPROVEN);
        let (decision, counts) = drive(value);
        assert_refused(&decision, REASON_THREAD_IDLE_UNPROVEN);
        assert_eq!(counts.ipc, 0);
    }

    #[test]
    fn native_qualification_failure_with_compat_on_never_falls_back_to_ipc() {
        let mut value = input(None, Some("true"));
        value.native = ready_native();
        value.native.r6 = Fact::refused(REASON_THREAD_BUSY);
        let (decision, counts) = drive(value);
        assert_refused(&decision, REASON_THREAD_BUSY);
        assert_eq!(counts.ipc, 0, "原生已有明确拒绝时不得回落到 IPC");
    }

    #[test]
    fn native_r6_refusal_keeps_public_reason_not_stage_name() {
        let mut value = input(None, None);
        value.native = ready_native();
        // R6 内部保留证据类型（stage），公开 reason 仍是忙闲/历史的静态定位。
        value.native.r6 = Fact::refused(REASON_THREAD_IDLE_UNPROVEN);
        let decision = select_windows_codex_app_text_route(value);
        let refusal = assert_refused(&decision, REASON_THREAD_IDLE_UNPROVEN);
        assert_eq!(refusal.failure_class, FailureClass::IdleUnproven);
    }

    #[test]
    fn native_per_op_evidence_stale_refuses_without_fallback() {
        let mut value = input(None, Some("true"));
        value.native = ready_native();
        value.native.evidence = Fact::proven(NativePerOpEvidence {
            send_semantics_current: false,
        });
        let (decision, counts) = drive(value);
        assert_refused(&decision, REASON_PACKAGE_CLI_UNVERIFIED);
        assert_eq!(counts.ipc, 0);
    }

    #[test]
    fn native_cli_pin_mismatch_refuses_package_cli_unverified() {
        let mut value = input(None, Some("true"));
        value.native = ready_native();
        value.native.cli = Fact::proven(NativeCliFacts {
            package_version: PACKAGE_VERSION,
            cli_version: CLI_VERSION,
            pin_matches: false,
        });
        let decision = select_windows_codex_app_text_route(value);
        assert_refused(&decision, REASON_PACKAGE_CLI_UNVERIFIED);
    }

    #[test]
    fn native_sender_entry_label_is_diagnostic_only() {
        // Present 携带的入口标识只是诊断字段；它不参与资格判定，也不因为换名字
        // 就放宽/收紧某一门。
        let mut value = input(None, None);
        value.native = ready_native();
        value.native.assembly = AssemblyState::Present(NativeAssembly {
            sender_entry: "any-other-label",
        });
        let (decision, _) = drive(value);
        assert_native(&decision);
    }

    #[test]
    fn native_r6_host_generation_drift_refuses_host_generation_changed() {
        let mut value = input(None, Some("true"));
        value.native = ready_native();
        value.native.r6 = Fact::proven(R6Facts {
            bound_thread: THREAD_A,
            host_generation: HOST_GEN_OLD,
            stage: R6Stage::CaptureWatermarkA,
        });
        let (decision, counts) = drive(value);
        assert_refused(&decision, REASON_HOST_GENERATION_CHANGED);
        assert_eq!(counts.ipc, 0);
    }

    #[test]
    fn native_r6_bound_thread_drift_refuses_route_changed() {
        let mut value = input(None, Some("true"));
        value.native = ready_native();
        value.native.r6 = Fact::proven(R6Facts {
            bound_thread: THREAD_B,
            host_generation: HOST_GEN,
            stage: R6Stage::CaptureWatermarkA,
        });
        let (decision, counts) = drive(value);
        assert_refused(&decision, REASON_ROUTE_CHANGED);
        assert_eq!(counts.ipc, 0);
    }

    // ---------- 反例 1：「未装配」只能是正向确定的否定事实 ----------

    #[test]
    fn proven_absent_requires_all_forward_evidence() {
        match prove_native_absent(&AbsentProofEvidence::all_satisfied()) {
            AbsentProofOutcome::Proven(_) => {}
            AbsentProofOutcome::Rejected(reason) => {
                panic!("全部证据齐备应产生 ProvenAbsent，实际 Rejected({reason:?})")
            }
        }
    }

    fn assert_not_proven_absent(change: impl FnOnce(&mut AbsentProofEvidence)) {
        let mut evidence = AbsentProofEvidence::all_satisfied();
        change(&mut evidence);
        match prove_native_absent(&evidence) {
            AbsentProofOutcome::Proven(_) => panic!("该证据不足以生成 ProvenAbsent"),
            AbsentProofOutcome::Rejected(_) => {}
        }
    }

    #[test]
    fn absent_falsified_without_dedicated_guard() {
        assert_not_proven_absent(|e| e.dedicated_guard_completed = false);
    }

    #[test]
    fn absent_falsified_without_formal_reader() {
        assert_not_proven_absent(|e| e.formal_reader_established = false);
    }

    #[test]
    fn absent_falsified_when_dev_scope_feature_missing() {
        assert_not_proven_absent(|e| e.build_dev_scope = false);
    }

    #[test]
    fn absent_falsified_when_native_dev_feature_compiled() {
        assert_not_proven_absent(|e| e.build_native_dev = true);
    }

    #[test]
    fn absent_falsified_when_launch_target_not_approved() {
        assert_not_proven_absent(|e| e.launch_target_approved_native_sender_free = false);
    }

    #[test]
    fn absent_falsified_when_candidate_disabled() {
        assert_not_proven_absent(|e| e.candidate_enabled = false);
    }

    #[test]
    fn absent_falsified_when_reader_not_found() {
        assert_not_proven_absent(|e| e.reader_obstruction = Some(ReaderObstruction::NotFound));
    }

    #[test]
    fn absent_falsified_when_reader_times_out() {
        assert_not_proven_absent(|e| e.reader_obstruction = Some(ReaderObstruction::Timeout));
    }

    #[test]
    fn absent_falsified_when_reader_crashes() {
        assert_not_proven_absent(|e| e.reader_obstruction = Some(ReaderObstruction::Crash));
    }

    #[test]
    fn absent_falsified_when_facts_unprovable() {
        assert_not_proven_absent(|e| e.facts_provable = false);
    }

    #[test]
    fn absent_falsified_when_cli_probe_fails() {
        assert_not_proven_absent(|e| e.cli_probe_ok = false);
    }

    #[test]
    fn proven_absent_with_compat_on_selects_desktop_ipc() {
        let mut value = input(None, Some("true"));
        value.native.assembly = absent_assembly();
        let (decision, counts) = drive(value);
        let permit = assert_ipc(&decision);
        assert_eq!(permit.thread_key.thread_id, THREAD_A);
        assert_eq!(counts.native, 0, "可信缺席时不得探测原生发送器");
    }

    #[test]
    fn proven_absent_without_compat_refuses_not_assembled() {
        let mut value = input(None, None);
        value.native.assembly = absent_assembly();
        let (decision, counts) = drive(value);
        assert_refused(&decision, REASON_NOT_ASSEMBLED);
        assert_eq!(counts.total(), 0);
    }

    #[test]
    fn unavailable_assembly_never_falls_back_even_with_compat_on() {
        let mut value = input(None, Some("true"));
        value.native.assembly = AssemblyState::Unavailable(AssemblyUnavailable::ReaderUnavailable);
        let (decision, counts) = drive(value);
        assert_refused(&decision, REASON_FORMAL_HISTORY_UNAVAILABLE);
        assert_eq!(counts.ipc, 0, "未证缺席不得询问 IPC 找替代路线");
        assert_eq!(counts.native, 0);
    }

    #[test]
    fn unavailable_assembly_with_cli_probe_failure_keeps_existing_reason() {
        let mut value = input(None, Some("true"));
        value.native.assembly = AssemblyState::Unavailable(AssemblyUnavailable::CliProbeFailed);
        let decision = select_windows_codex_app_text_route(value);
        assert_refused(&decision, REASON_PACKAGE_CLI_UNVERIFIED);
    }

    #[test]
    fn unavailable_assembly_without_compat_refuses_not_assembled() {
        let mut value = input(None, None);
        value.native.assembly = AssemblyState::Unavailable(AssemblyUnavailable::CandidateDisabled);
        let decision = select_windows_codex_app_text_route(value);
        assert_refused(&decision, REASON_NOT_ASSEMBLED);
    }

    // ---------- 兼容 IPC 触发条件与发送证据 ----------

    #[test]
    fn native_explicit_off_with_compat_on_selects_desktop_ipc() {
        let (decision, counts) = drive(input(Some("false"), Some("true")));
        let permit = assert_ipc(&decision);
        assert_eq!(permit.thread_key.host_id, "local");
        assert_eq!(permit.thread_key.thread_id, THREAD_A);
        assert_eq!(permit.host_generation, HOST_GEN);
        assert_eq!(permit.connection_generation, CONN_GEN);
        assert_eq!(permit.settings_epoch, EPOCH);
        assert_eq!(counts.native, 0, "原生明确关闭时不得探测原生发送资格");
        assert_eq!(counts.ipc, 1);
    }

    #[test]
    fn native_explicit_off_with_compat_on_requests_ipc_facts() {
        let value = input(Some("false"), Some("true"));
        assert_need(
            &select_windows_codex_app_text_route(value),
            FactRequest::Ipc,
        );
    }

    #[test]
    fn native_explicit_off_ignores_unavailable_assembly() {
        let mut value = input(Some("false"), Some("true"));
        value.native.assembly = AssemblyState::Unavailable(AssemblyUnavailable::ReaderUnavailable);
        let (decision, counts) = drive(value);
        assert_ipc(&decision);
        assert_eq!(counts.native, 0);
    }

    macro_rules! ipc_evidence_refusal_test {
        ($name:ident, $evidence:expr, $code:expr) => {
            #[test]
            fn $name() {
                let mut value = input(Some("false"), Some("true"));
                value.ipc = ready_ipc();
                value.ipc.send_evidence = Fact::proven($evidence);
                let (decision, counts) = drive(value);
                assert_refused(&decision, $code);
                assert_eq!(counts.native, 0, "IPC 资格判定不得询问原生通道");
            }
        };
    }

    ipc_evidence_refusal_test!(
        ipc_key_string_equality_alone_is_not_send_evidence,
        IpcSendEvidence::KeyStringOnly,
        REASON_CAPABILITY_UNVERIFIED
    );
    ipc_evidence_refusal_test!(
        ipc_protocol_vocabulary_alone_is_not_send_evidence,
        IpcSendEvidence::ProtocolVocabularyOnly,
        REASON_CAPABILITY_UNVERIFIED
    );
    ipc_evidence_refusal_test!(
        ipc_send_evidence_must_match_current_connection_generation,
        IpcSendEvidence::ActualSendSemantics {
            host_generation: HOST_GEN,
            connection_generation: CONN_GEN_OLD,
        },
        REASON_CAPABILITY_UNAVAILABLE
    );
    ipc_evidence_refusal_test!(
        ipc_send_evidence_must_match_current_host_generation,
        IpcSendEvidence::ActualSendSemantics {
            host_generation: HOST_GEN_OLD,
            connection_generation: CONN_GEN,
        },
        REASON_CAPABILITY_UNAVAILABLE
    );

    #[test]
    fn ipc_requires_exact_thread_key_local_and_a() {
        let mut value = input(Some("false"), Some("true"));
        value.ipc = ready_ipc();
        value.ipc.peer = Fact::proven(IpcPeerFacts {
            thread_key: ThreadKeyRef {
                host_id: "local",
                thread_id: THREAD_B,
            },
            host_generation: HOST_GEN,
            connection_generation: CONN_GEN,
        });
        let (decision, counts) = drive(value);
        assert_refused(&decision, REASON_ROUTE_CHANGED);
        assert_eq!(counts.native, 0);
    }

    #[test]
    fn ipc_requires_local_host_id() {
        let mut value = input(Some("false"), Some("true"));
        value.ipc = ready_ipc();
        value.ipc.peer = Fact::proven(IpcPeerFacts {
            thread_key: ThreadKeyRef {
                host_id: "remote-host",
                thread_id: THREAD_A,
            },
            host_generation: HOST_GEN,
            connection_generation: CONN_GEN,
        });
        let decision = select_windows_codex_app_text_route(value);
        assert_refused(&decision, REASON_ROUTE_CHANGED);
    }

    #[test]
    fn ipc_host_generation_drift_refuses_host_generation_changed() {
        let mut value = input(Some("false"), Some("true"));
        value.ipc = ready_ipc();
        value.ipc.peer = Fact::proven(IpcPeerFacts {
            thread_key: ThreadKeyRef {
                host_id: "local",
                thread_id: THREAD_A,
            },
            host_generation: HOST_GEN_OLD,
            connection_generation: CONN_GEN,
        });
        let decision = select_windows_codex_app_text_route(value);
        assert_refused(&decision, REASON_HOST_GENERATION_CHANGED);
    }

    #[test]
    fn ipc_requires_fresh_idle() {
        let mut value = input(Some("false"), Some("true"));
        value.ipc = ready_ipc();
        value.ipc.fresh_idle = Fact::refused(REASON_THREAD_BUSY);
        let decision = select_windows_codex_app_text_route(value);
        assert_refused(&decision, REASON_THREAD_BUSY);
    }

    #[test]
    fn ipc_requires_no_pending_intent() {
        let mut value = input(Some("false"), Some("true"));
        value.ipc = ready_ipc();
        value.ipc.pending = Fact::refused(REASON_ACTION_UNRESOLVED);
        let decision = select_windows_codex_app_text_route(value);
        assert_refused(&decision, REASON_ACTION_UNRESOLVED);
    }

    #[test]
    fn ipc_peer_refusal_surfaces_exact_unverified_code() {
        let mut value = input(Some("false"), Some("true"));
        value.ipc = ready_ipc();
        value.ipc.peer = Fact::refused(REASON_CAPABILITY_UNVERIFIED);
        let decision = select_windows_codex_app_text_route(value);
        assert_refused(&decision, REASON_CAPABILITY_UNVERIFIED);
    }

    #[test]
    fn desktop_ipc_permit_binds_key_host_and_connection_generation() {
        let (decision, _) = drive(input(Some("false"), Some("true")));
        let permit = assert_ipc(&decision);
        assert_eq!(
            permit.thread_key,
            ThreadKeyRefOwned {
                host_id: "local".into(),
                thread_id: THREAD_A.into()
            }
        );
        assert_eq!(permit.host_generation, HOST_GEN);
        assert_eq!(permit.connection_generation, CONN_GEN);
    }

    // ---------- 原票验证：只核原路，不找替代 ----------

    fn native_offer() -> OriginalOffer<'static> {
        OriginalOffer {
            route: TextRoute::NativeQueue,
            scope_id: SCOPE_ID,
            settings_epoch: EPOCH,
            host_generation: HOST_GEN,
            connection_generation: None,
            ipc_thread_key: None,
            native_pin: Some(NativeTicketPin {
                package_version: PACKAGE_VERSION,
                cli_version: CLI_VERSION,
            }),
        }
    }

    fn ipc_offer() -> OriginalOffer<'static> {
        OriginalOffer {
            route: TextRoute::DesktopIpc,
            scope_id: SCOPE_ID,
            settings_epoch: EPOCH,
            host_generation: HOST_GEN,
            connection_generation: Some(CONN_GEN),
            ipc_thread_key: Some(ThreadKeyRef {
                host_id: "local",
                thread_id: THREAD_A,
            }),
            native_pin: None,
        }
    }

    fn verify_input(offer: OriginalOffer<'static>) -> WindowsCodexTextInput<'static> {
        let mut value = input(None, Some("true"));
        value.intent = DispatchIntent::VerifyOriginalRoute(offer);
        value.native = ready_native();
        value.ipc = ready_ipc();
        value
    }

    #[test]
    fn verify_native_offer_valid_selects_native_queue_without_ipc() {
        let value = verify_input(native_offer());
        let (decision, counts) = drive(value);
        assert_native(&decision);
        assert_eq!(counts.ipc, 0, "验证原生票不得询问 IPC");
    }

    #[test]
    fn verify_native_offer_epoch_changed_refuses_route_changed() {
        let mut offer = native_offer();
        offer.settings_epoch = EPOCH + 1;
        let decision = select_windows_codex_app_text_route(verify_input(offer));
        assert_refused(&decision, REASON_ROUTE_CHANGED);
    }

    #[test]
    fn verify_native_offer_scope_changed_refuses_route_changed() {
        let mut offer = native_offer();
        offer.scope_id = "other-scope";
        let decision = select_windows_codex_app_text_route(verify_input(offer));
        assert_refused(&decision, REASON_ROUTE_CHANGED);
    }

    #[test]
    fn verify_native_offer_host_generation_changed_refuses_precise_reason() {
        let mut offer = native_offer();
        offer.host_generation = HOST_GEN_OLD;
        let decision = select_windows_codex_app_text_route(verify_input(offer));
        assert_refused(&decision, REASON_HOST_GENERATION_CHANGED);
    }

    #[test]
    fn verify_native_offer_package_cli_pin_drift_refuses_unverified() {
        let mut offer = native_offer();
        offer.native_pin = Some(NativeTicketPin {
            package_version: PACKAGE_VERSION,
            cli_version: "0.174.0-alpha.16",
        });
        let decision = select_windows_codex_app_text_route(verify_input(offer));
        assert_refused(&decision, REASON_PACKAGE_CLI_UNVERIFIED);
    }

    #[test]
    fn verify_native_offer_gate_failure_never_reroutes_to_ipc() {
        let mut value = verify_input(native_offer());
        value.native.r6 = Fact::refused(REASON_THREAD_BUSY);
        value.ipc = ready_ipc();
        let (decision, counts) = drive(value);
        assert_refused(&decision, REASON_THREAD_BUSY);
        assert_eq!(counts.ipc, 0, "验证原生票失败时不得拿 IPC 找替代路线");
    }

    #[test]
    fn verify_native_offer_requires_shared_facts() {
        let mut value = input(None, None);
        value.intent = DispatchIntent::VerifyOriginalRoute(native_offer());
        value.settings = Fact::NotChecked;
        assert_need(
            &select_windows_codex_app_text_route(value),
            FactRequest::Shared,
        );
    }

    #[test]
    fn verify_native_offer_ignores_preference_turned_off_after_ticket() {
        // 设置变更只影响下一次手动提交；已发原票仍按原路核对。偏好翻成
        // 「原生关、兼容开」后，原生票验证仍必须走原生，不得改道 IPC。
        let mut value = verify_input(native_offer());
        value.settings = Fact::proven(SettingsSnapshot::from_raw(
            EPOCH,
            Some("false"),
            Some("true"),
        ));
        value.ipc = ready_ipc();
        let (decision, counts) = drive(value);
        assert_native(&decision);
        assert_eq!(counts.ipc, 0);
    }

    #[test]
    fn verify_ipc_offer_ignores_compat_turned_off_after_ticket() {
        // 反向同理：已发 IPC 票在兼容关掉后仍按原路核对，不得改道原生。
        let mut value = verify_input(ipc_offer());
        value.settings = Fact::proven(SettingsSnapshot::from_raw(EPOCH, None, Some("false")));
        value.native = ready_native();
        let (decision, counts) = drive(value);
        assert_ipc(&decision);
        assert_eq!(counts.native, 0);
    }

    #[test]
    fn verify_native_offer_ignores_both_preferences_turned_off_after_ticket() {
        // 原票验证不重跑偏好门：两偏好都被关掉后，已发原生票仍按原路核对。
        let mut value = verify_input(native_offer());
        value.settings = Fact::proven(SettingsSnapshot::from_raw(
            EPOCH,
            Some("false"),
            Some("false"),
        ));
        let (decision, counts) = drive(value);
        assert_native(&decision);
        assert_eq!(counts.ipc, 0);
    }

    #[test]
    fn verify_ipc_offer_ignores_both_preferences_turned_off_after_ticket() {
        let mut value = verify_input(ipc_offer());
        value.settings = Fact::proven(SettingsSnapshot::from_raw(
            EPOCH,
            Some("false"),
            Some("false"),
        ));
        let (decision, counts) = drive(value);
        assert_ipc(&decision);
        assert_eq!(counts.native, 0);
    }

    #[test]
    fn verify_ipc_offer_valid_selects_desktop_ipc_without_native() {
        let mut value = verify_input(ipc_offer());
        value.native = pending_native();
        let (decision, counts) = drive(value);
        let permit = assert_ipc(&decision);
        assert_eq!(permit.connection_generation, CONN_GEN);
        assert_eq!(counts.native, 0, "验证 IPC 票不得询问原生通道");
    }

    #[test]
    fn verify_ipc_offer_connection_generation_changed_refuses_unavailable() {
        let mut offer = ipc_offer();
        offer.connection_generation = Some(CONN_GEN_OLD);
        let decision = select_windows_codex_app_text_route(verify_input(offer));
        assert_refused(&decision, REASON_CAPABILITY_UNAVAILABLE);
    }

    #[test]
    fn verify_ipc_offer_key_changed_refuses_route_changed() {
        let mut offer = ipc_offer();
        offer.ipc_thread_key = Some(ThreadKeyRef {
            host_id: "local",
            thread_id: THREAD_B,
        });
        let decision = select_windows_codex_app_text_route(verify_input(offer));
        assert_refused(&decision, REASON_ROUTE_CHANGED);
    }

    #[test]
    fn verify_ipc_offer_epoch_changed_refuses_route_changed() {
        let mut offer = ipc_offer();
        offer.settings_epoch = EPOCH + 1;
        let decision = select_windows_codex_app_text_route(verify_input(offer));
        assert_refused(&decision, REASON_ROUTE_CHANGED);
    }

    #[test]
    fn verify_ipc_offer_gate_failure_never_reroutes_to_native() {
        let mut value = verify_input(ipc_offer());
        value.ipc.send_evidence = Fact::proven(IpcSendEvidence::ProtocolVocabularyOnly);
        value.native = ready_native();
        let (decision, counts) = drive(value);
        assert_refused(&decision, REASON_CAPABILITY_UNVERIFIED);
        assert_eq!(counts.native, 0, "验证 IPC 票失败时不得拿原生找替代路线");
    }

    #[test]
    fn dispatch_intent_cannot_represent_frozen_or_accepted_actions() {
        // 编译期穷尽匹配即证据：`DispatchIntent` 只有“新动作”和“验证原票”两种
        // 形态，没有任何变体可表达已登记/已受理/结果未知。
        fn kind(intent: DispatchIntent<'static>) -> &'static str {
            match intent {
                DispatchIntent::Offer => "offer",
                DispatchIntent::VerifyOriginalRoute(_) => "verify_original_route",
            }
        }
        assert_eq!(kind(DispatchIntent::Offer), "offer");
        assert_eq!(
            kind(DispatchIntent::VerifyOriginalRoute(native_offer())),
            "verify_original_route"
        );
    }

    // ---------- 已登记动作投影 ----------

    fn registered(
        route: TextRoute,
        state: RegisteredActionState,
    ) -> RegisteredActionFacts<'static> {
        RegisteredActionFacts {
            action_id: "action-1",
            route,
            settings_epoch: 3,
            host_generation: HOST_GEN_OLD,
            connection_generation: Some(CONN_GEN_OLD),
            state,
        }
    }

    #[test]
    fn registered_action_projects_persisted_route_without_new_ticket() {
        let facts = registered(TextRoute::DesktopIpc, RegisteredActionState::Sent);
        let projection = project_registered_action(&facts);
        assert_eq!(projection.route, TextRoute::DesktopIpc);
        assert_eq!(projection.state, RegisteredActionState::Sent);
        assert_eq!(projection.settings_epoch, 3);
        assert!(!projection.can_issue_new_ticket);
        assert!(!projection.injectable_for_new_send);
        assert!(projection.requires_original_route_check());
    }

    #[test]
    fn registered_action_projection_never_issues_new_ticket_for_any_state() {
        for state in [
            RegisteredActionState::Registered,
            RegisteredActionState::Sent,
            RegisteredActionState::UnknownDelivery,
            RegisteredActionState::NotSent,
        ] {
            let facts = registered(TextRoute::NativeQueue, state);
            let projection = project_registered_action(&facts);
            assert_eq!(projection.route, TextRoute::NativeQueue);
            assert!(!projection.can_issue_new_ticket, "state={state:?}");
            assert!(!projection.injectable_for_new_send, "state={state:?}");
        }
    }

    #[test]
    fn registered_action_unknown_delivery_projects_unknown_not_reroute() {
        let facts = registered(
            TextRoute::NativeQueue,
            RegisteredActionState::UnknownDelivery,
        );
        let projection = project_registered_action(&facts);
        assert_eq!(projection.state, RegisteredActionState::UnknownDelivery);
        assert_eq!(projection.route, TextRoute::NativeQueue);
        assert!(projection.requires_original_route_check());
    }

    #[test]
    fn registered_action_explicit_route_mismatch_refuses_route_changed() {
        let facts = registered(TextRoute::DesktopIpc, RegisteredActionState::Registered);
        let refusal = project_registered_action_for_request(&facts, TextRoute::NativeQueue)
            .expect_err("显式提交另一条路必须拒绝");
        assert_eq!(refusal.reason_code, REASON_ROUTE_CHANGED);
        let accepted = project_registered_action_for_request(&facts, TextRoute::DesktopIpc)
            .expect("显式路由与持久路由一致时应只读投影");
        assert_eq!(accepted.route, TextRoute::DesktopIpc);
        assert!(!accepted.can_issue_new_ticket);
    }

    #[test]
    fn native_queue_admission_binds_current_settings_epoch() {
        // 设置变更后，待发新动作重新领资格：准入绑定的是本次快照 epoch，而不是
        // 任何进程内缓存值。
        let (decision, _) = drive(input(None, None));
        assert_eq!(assert_native(&decision).settings_epoch, EPOCH);

        let mut value = input(None, None);
        value.settings = Fact::proven(SettingsSnapshot::from_raw(EPOCH + 7, None, None));
        let (decision, _) = drive(value);
        assert_eq!(assert_native(&decision).settings_epoch, EPOCH + 7);
    }

    #[test]
    fn registered_action_stays_on_persisted_route_after_preferences_change() {
        // 已登记原生动作用持久事实投影；即使当前偏好已翻成“兼容开、原生关”，
        // 投影仍必须是原生，且不能领新票。投影函数签名不含设置快照，结构性排除
        // 设置改动影响已登记动作。
        let facts = registered(TextRoute::NativeQueue, RegisteredActionState::Registered);
        let projection = project_registered_action(&facts);
        assert_eq!(projection.route, TextRoute::NativeQueue);
        assert!(!projection.injectable_for_new_send);
        assert!(!projection.can_issue_new_ticket);

        let new_offer = input(Some("false"), Some("true"));
        let (new_decision, _) = drive(new_offer);
        assert_ipc(&new_decision);
        // 同一次测试里对照：新动作走兼容 IPC，已登记动作仍投影原生。
        assert_eq!(projection.route, TextRoute::NativeQueue);
    }

    #[test]
    fn refusal_decision_carries_no_route_or_permit() {
        let value = input(Some("false"), None);
        let decision = select_windows_codex_app_text_route(value);
        assert!(decision.route().is_none());
        assert!(!decision.injectable());
        assert!(decision.refusal().is_some());
        assert!(decision.fact_request().is_none());
    }
}
