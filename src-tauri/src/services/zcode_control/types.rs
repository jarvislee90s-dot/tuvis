//! ZCode 统一远控域的公共类型（生产计划 T1.1 起逐任务增补）。
//!
//! 合同来源：`docs/superpowers/plans/2026-10-25-zcode-official-bridge-implementation.md`
//! 「文件结构与公共合同」表。本文件是该域 Tuvis DTO／错误码的**唯一定义处**，后续
//! 任务（relay/projection/command/hub…）只在此追加，不另立重复类型。
//!
//! 纪律：对外错误码**冻结**（见 [`codes`]），错误体只含码、不含上游原文/链接/token；
//! 内部 cause 不得自动 Debug 到日志（[`ZcodeError`] 因此不携带 cause）。

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::Value;

use crate::services::zcode_control::capability::state::ZcodeInterfaceEvidence;

/// 官方协议的 Tuvis 客户端身份：clientHello 与**全部**写命令信封的 `clientId`
/// 唯一来源（外部评审三轮 A 裁决：协议身份单一来源）。手机 `device_id` 只用于
/// Tuvis 侧（配对授权/审计/动作归属/幂等身份），绝不进入协议信封——官方按握手
/// 身份校验命令（不一致回 `fault.command.clientMismatch`）。
pub(crate) const PROTOCOL_CLIENT_ID: &str = "tuvis-remote";

/// 对外错误码（冻结：不得改写或本地化；如任务文档明确要求新增，须同步 HTTP 映射、
/// 手机端错误码词表与中英文案；HTTP error 与 capability reasonCode 共用）。
pub mod codes {
    /// 未保存官方链接/配置不可用。
    pub const NEEDS_CONFIG: &str = "needs_config";
    /// 未取得或已失效的账号凭据，需要重新授权。
    pub const NEEDS_AUTH: &str = "needs_auth";
    /// 网络/relay 不可达。
    pub const OFFLINE: &str = "offline";
    /// 同 role 连接冲突（KICKED 等）。
    pub const CONFLICT: &str = "conflict";
    /// 其他未知失败（官方形态变更、无法归类）。
    pub const UNKNOWN: &str = "unknown";
    /// 协议身份不一致：命令 clientId ≠ clientHello 握手身份（官方
    /// `fault.command.clientMismatch` 的本地冻结分类；不透传上游原文）。
    pub const CLIENT_MISMATCH: &str = "client_mismatch";
    /// 投影/桥尚未就绪。
    pub const NOT_READY: &str = "not_ready";
    /// 官方协议版本不受支持。
    pub const UNSUPPORTED_PROTOCOL: &str = "unsupported_protocol";

    /// 能力被静态知识/账本明确判不可用（capability resolver 的 reasonCode；
    /// 执行闸挡动作时成为错误码，与 `needs_evidence` 同为冻结码）。
    pub const UNSUPPORTED: &str = "unsupported";
    /// 能力缺少实机证据（生产门保持关闭）。
    pub const NEEDS_EVIDENCE: &str = "needs_evidence";
    /// 目标会话不存在。
    pub const NO_SESSION: &str = "no_session";
    /// 目标命中多个候选，拒绝猜测。
    pub const TARGET_AMBIGUOUS: &str = "target_ambiguous";
    /// generation 已过期（旧连接/旧投影）。
    pub const STALE_GENERATION: &str = "stale_generation";
    /// pending 已过期（宿主已撤卡/前进）。
    pub const STALE_PENDING: &str = "stale_pending";
    /// 动作载荷无效。
    pub const INVALID_ACTION: &str = "invalid_action";
    /// 本地队列正在接管发送，客户端需要刷新。
    pub const QUEUE_REFRESH_REQUIRED: &str = "queue_refresh_required";
    /// 本地队列仍有未人工核对的投递结果（重启 `unconfirmed`、unknown 发送/停止、
    /// 优先级停止等）：先核对再继续/插队，绝不假成功。
    ///
    /// 2026-11-03 手机可用性修补（Task A）新增；核对动作（`recovery/ack`）只清屏障，
    /// 不自动补发旧消息，恢复派发仍需显式 `resume`。
    pub const QUEUE_REVIEW_REQUIRED: &str = "queue_review_required";
    /// 待发附件已不存在或不再属于原会话目录。
    pub const ATTACHMENT_MISSING: &str = "attachment_missing";
    /// 答案载荷无效。
    pub const INVALID_ANSWER: &str = "invalid_answer";
    /// 选项被策略拒绝（如 fullAccess/未知 kind）。
    pub const FORBIDDEN_OPTION: &str = "forbidden_option";
    /// 同 actionId 载荷冲突。
    pub const ACTION_PAYLOAD_CONFLICT: &str = "action_payload_conflict";
    /// 持久化写入失败。
    pub const STORAGE_FAILED: &str = "storage_failed";
    /// 载荷超出上限。
    pub const PAYLOAD_TOO_LARGE: &str = "payload_too_large";
    /// stop 目标在执行途中变化。
    pub const STOP_TARGET_CHANGED: &str = "stop_target_changed";
    /// C01：帧已确证写出，但没有收到可信 ACK（已写待确认；绝不自动重投）。
    pub const WRITTEN_UNCONFIRMED: &str = "written_unconfirmed";
    /// C01：已交给 writer 但无法确认是否写出（写出未知；绝不自动重投）。
    pub const WRITE_UNKNOWN: &str = "write_unknown";
}

/// 本域统一错误：`{code:String}`，只允许 [`codes`] 中的冻结码。
///
/// 不携带 cause／上游原文／URL／token：`reqwest` 等底层错误可能内含请求 URL 与
/// 认证头，构造时必须**丢弃**而不是包一层。`Debug` 只输出码，可安全入日志。
#[derive(Clone, PartialEq, Eq, serde::Serialize)]
pub struct ZcodeError {
    pub code: String,
}

impl ZcodeError {
    /// 按冻结码构造（`code` 必须是 [`codes`] 常量；本域内部使用）。
    pub(crate) fn of(code: &'static str) -> Self {
        Self {
            code: code.to_owned(),
        }
    }

    /// 需要（重新）授权。
    pub fn needs_auth() -> Self {
        Self::of(codes::NEEDS_AUTH)
    }

    /// 网络/relay 不可达。
    pub fn offline() -> Self {
        Self::of(codes::OFFLINE)
    }

    /// 无法归类的失败。
    pub fn unknown() -> Self {
        Self::of(codes::UNKNOWN)
    }

    /// 是否等于给定冻结码。
    pub fn is(&self, code: &str) -> bool {
        self.code == code
    }
}

impl fmt::Debug for ZcodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ZcodeError")
            .field("code", &self.code)
            .finish()
    }
}

impl fmt::Display for ZcodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.code)
    }
}

impl std::error::Error for ZcodeError {}

/// 本域统一结果类型。
pub type ZResult<T> = Result<T, ZcodeError>;

/// relay 连接状态（wire 为 snake_case；与合同 [`ConnectionState`] 一一对应）。
///
/// - `connecting`：已开始握手、`pair_status=waiting` 等配对前态（**不是**已配对）；
/// - `paired`：唯一「已配对」状态（官方 `pair_status=matched`）；
/// - `offline`：网络掉线／路由窗超时／心跳超时／显式断开（终态，不自动重连）；
/// - `conflict`：同 role 被踢（KICKED，终态，不自动重连）；
/// - `needs_auth`：凭据缺失/失效（401/AUTH_FAILED）；
/// - `unknown`：官方形态不符等无法归类的失败。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionState {
    /// 未保存官方链接（由上层 Hub 判定；relay 自身不读取配置）。
    NeedsConfig,
    /// 需要（重新）授权。
    NeedsAuth,
    /// 握手中/等待配对（`waiting` 是合法配对前态）。
    Connecting,
    /// 已配对（官方 `pair_status=matched`）。
    Paired,
    /// 离线终态。
    Offline,
    /// 同 role 冲突终态（KICKED）。
    Conflict,
    /// 无法归类的状态。
    Unknown,
}

/// 连接视图（wire camelCase）：`{state,generation,reasonCode,deviceLabel}`。
///
/// `deviceLabel` 仅供显示，**不能**用于绑定；`reasonCode` 只允许 [`codes`] 的冻结码。
/// `generation` 随显式连接/断开推进，消费方必须丢弃旧代际的迟到结果。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionView {
    pub state: ConnectionState,
    pub generation: u64,
    pub reason_code: Option<String>,
    pub device_label: Option<String>,
}

impl ConnectionView {
    /// 唯一「已配对」判定：`waiting`（connecting）不是人工批准，也不是 paired。
    pub fn is_paired(&self) -> bool {
        self.state == ConnectionState::Paired
    }
}

// ---------------------------------------------------------------------------
// 端口：relay 发送面（T2.2 裁决的最小抽象）
// ---------------------------------------------------------------------------

/// **C-2**：首次接纳的同步提交回调（writer 在「桥资格锁存活期间」调用）。
///
/// 只允许同步动作（取 relay 状态锁 + `start_send`），不得 `await`。
pub type AcceptWriteFn<'a> = dyn FnMut() -> Result<(), ZcodeError> + 'a;

/// **C-2**：桥级写资格提交结果。
#[derive(Debug)]
pub enum QualificationOutcome {
    /// 桥资格拒绝（确证零接纳）。
    Refused(&'static str),
    /// 已执行接纳提交：`Ok` = 帧已交给 transport sink；`Err` = 接纳前失败（零接纳）。
    Committed(Result<(), ZcodeError>),
}

/// **C-2**：桥级写资格。
///
/// 实现方必须在**自身资格锁存活期间**调用 `accept`，把「最后资格复核」与
/// 「底层首次接纳」做成一次不可分割的提交（既有锁序：桥状态锁 → relay 状态锁）。
pub trait WriteQualification: Send + Sync {
    fn qualify(&self, accept: &mut AcceptWriteFn<'_>) -> QualificationOutcome;
}

/// **C-2 / Major 4**：writer 写出回执：把「本帧是否已被 transport 接纳」与
/// 连接结果分开，禁止再按错误码猜是否写出。
///
/// - `accepted == true`：帧已交给 transport sink（`Ok` = 已 flush；`Err` = 未知，
///   只能按「可能已写」结算，绝不重投）；
/// - `accepted == false`：帧从未被接纳（拒绝/代际失效/就绪失败/start_send 失败），
///   可确证零写（`WriteFact::NotWritten`）。
#[derive(Debug)]
pub struct WriteReceipt {
    pub accepted: bool,
    pub result: ZResult<()>,
}

impl WriteReceipt {
    /// 确证零接纳。
    pub fn not_accepted(error: ZcodeError) -> Self {
        Self {
            accepted: false,
            result: Err(error),
        }
    }

    /// 已接纳；`result` 只表达 flush 结果（Err = 未知）。
    pub fn accepted(result: ZResult<()>) -> Self {
        Self {
            accepted: true,
            result,
        }
    }

    /// C01 三态写出事实：未接纳 = 确证零写；接纳后 Err = 未知。
    pub fn write_fact(&self) -> WriteFact {
        if !self.accepted {
            WriteFact::NotWritten
        } else if self.result.is_ok() {
            WriteFact::Written
        } else {
            WriteFact::Unknown
        }
    }
}

/// 桥接域唯一需要的 relay 能力：把一条 `data` 帧写到已配对的 socket。
///
/// 生产实现 = [`RelayClient`](super::relay::RelayClient)（见 `relay.rs` 的
/// `impl RelaySink`）：这里**只**暴露 `send_data`，桥接域因此拿到不了连接生命周期、
/// token 或配置入口。测试用 fake 实现记录出站帧并注入应答/事件。
pub trait RelaySink: Send + Sync {
    /// 发送一条 `data` 帧（未配对等失败以冻结码返回，不携带底层原因）。
    fn send_data(&self, payload: Value) -> BoxFuture<'_, ZResult<()>>;

    /// C01：普通 `data` 帧的物理连接代际约束（workspace-bridge-open 等建立
    /// 逻辑桥的帧）。默认忽略代际（假体无物理连接）；生产 relay 必须覆盖。
    fn send_data_with_expected_generation(
        &self,
        payload: Value,
        _expected_generation: u64,
    ) -> BoxFuture<'_, ZResult<()>> {
        self.send_data(payload)
    }

    fn connection_generation(&self) -> Option<u64> {
        None
    }

    /// 带序号的帧需要区分确证零写和可能已写。未知结果不能回收序号。
    ///
    /// **C-2**：bool 的语义收紧为「本帧是否已被 transport 接纳」（`accepted`）。
    /// 就绪失败/代际失效 = `false`（确证零写）；接纳后的 flush 失败 = `true`（未知）。
    fn send_sequenced_data(
        &self,
        payload: Value,
        _expected_generation: Option<u64>,
    ) -> BoxFuture<'_, (bool, ZResult<()>)> {
        Box::pin(async move { (true, self.send_data(payload).await) })
    }

    /// 同步入队，返回本次 writer 的独立写出回执。外层错误表示未入队。
    fn enqueue_guarded_data(
        &self,
        _expected_generation: Option<u64>,
        _payload: Value,
        _pre_write_recheck: std::sync::Arc<dyn Fn() -> Option<&'static str> + Send + Sync>,
    ) -> ZResult<tokio::sync::oneshot::Receiver<ZResult<()>>> {
        Err(ZcodeError::of(codes::NOT_READY))
    }

    /// **C-2**：原子资格提交入口。桥的最终复核与首次接纳在同一临界区完成
    /// （实现方在 `qualification.qualify(accept)` 内调用 `accept`）。
    ///
    /// 默认实现把旧式 `enqueue_guarded_data` 适配成「入队时评估一次」的接收面
    /// （仅测试假体；生产 `RelayClient` 必须覆盖，才能把 accept 纳入桥锁）。
    fn enqueue_qualified_data(
        &self,
        expected_generation: Option<u64>,
        payload: Value,
        qualification: std::sync::Arc<dyn WriteQualification>,
    ) -> ZResult<tokio::sync::oneshot::Receiver<WriteReceipt>> {
        use std::sync::atomic::{AtomicBool, Ordering};
        let accepted = Arc::new(AtomicBool::new(false));
        let accepted_in_check = accepted.clone();
        let qualification_in_check = qualification.clone();
        let check: Arc<dyn Fn() -> Option<&'static str> + Send + Sync> = Arc::new(move || {
            match qualification_in_check.qualify(&mut || {
                accepted_in_check.store(true, Ordering::SeqCst);
                Ok(())
            }) {
                QualificationOutcome::Refused(reason) => Some(reason),
                QualificationOutcome::Committed(Ok(())) => None,
                QualificationOutcome::Committed(Err(_)) => Some("qualification_failed"),
            }
        });
        let receiver = self.enqueue_guarded_data(expected_generation, payload, check)?;
        let (sender, out) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let receipt = match receiver.await {
                Ok(Ok(())) => WriteReceipt {
                    accepted: accepted.load(Ordering::SeqCst),
                    result: Ok(()),
                },
                Ok(Err(error)) => WriteReceipt::not_accepted(error),
                // writer 通道断开：未接纳无法证明，按未知保守结算。
                Err(_) => WriteReceipt {
                    accepted: true,
                    result: Err(ZcodeError::offline()),
                },
            };
            let _ = sender.send(receipt);
        });
        Ok(out)
    }

    /// **C01 / R04**：被写前复核拒绝、未真正写出的出站帧计数（序号欠账）。
    ///
    /// 默认 `None`（假体没有真实写窗口，不需要回退序号）。
    fn skipped_outbound(&self) -> Option<&std::sync::atomic::AtomicUsize> {
        None
    }

    /// **C01 / R04**：某信封是否在写出前被复核拒绝（= 确证零写）。
    ///
    /// 桥在 ACK 超时后查它：命中即按「确证未提交」结算。默认 `false`
    /// （假体没有真实写窗口，无需区分）。
    fn was_refused_before_write(&self, _envelope_id: &str) -> bool {
        false
    }

    /// **C01 / R04**：是否仍有「已交给事件泵、但 Hub 尚未应用」的入站帧。
    ///
    /// 写帧复核必须要求为 `false`：投影此时还不包含那些增量，读它得出的
    /// 「队列仍然完整」不可信。默认 `false`（假体没有入站泵）。
    fn has_unapplied_inbound(&self) -> bool {
        false
    }
}

// ---------------------------------------------------------------------------
// 目标绑定（T2.2）
// ---------------------------------------------------------------------------

/// 手机可提交的目标键：只有 Tuvis 原始 sessionId（= 官方 listing `address.taskId`）。
///
/// workspace 路径**不接受**客户端自报：它只在 bind 时由宿主 listing 的
/// `address.workspacePath` 解析出来，见 [`BoundTarget`]。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetKey {
    pub session_id: String,
}

/// 精确绑定产物：只由当前代际 listing 里**精确存在且唯一**的 taskId 解析。
///
/// `session_id` 两种形态（`sess_<uuid>` / `session_<32hex>`）原样保留，不做任何
/// 归一化；`workspace_path` 来自 listing 行 `address.workspacePath`；
/// `workspace_key` 口径 = `workspaceIdentity?.trim() || workspacePath`。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoundTarget {
    pub session_id: String,
    pub workspace_path: String,
    pub workspace_identity: Option<String>,
    pub workspace_key: String,
    /// 公开代际（对手机/桌面唯一的代际口径 = Hub 代际）。
    pub generation: u64,
    /// 桥投影代际（内部，永不下发）：`bind` 产物只带投影代际，Hub 在把目标交回
    /// 公开面时把原值收在这里；桥内 call/pending/stop/selection 一律按它核对。
    #[serde(skip)]
    pub bridge_generation: Option<u64>,
    /// 本次会话桥的不可复用内部身份；不向手机端暴露。
    #[serde(skip)]
    pub binding_lease: Option<String>,
}

impl BoundTarget {
    /// 桥内核对用的投影代际：Hub 覆写公开 `generation` 后回落到原值。
    pub fn bridge_generation(&self) -> u64 {
        self.bridge_generation.unwrap_or(self.generation)
    }

    /// 同一物理绑定（忽略公开/桥两套代际口径的差异）：会话、workspace 归属与
    /// 桥投影代际全等。桥内精确目标比较一律走它，绝不因公开代际覆写而失配。
    pub fn same_binding(&self, other: &Self) -> bool {
        self.session_id == other.session_id
            && self.workspace_path == other.workspace_path
            && self.workspace_identity == other.workspace_identity
            && self.workspace_key == other.workspace_key
            && self.bridge_generation() == other.bridge_generation()
            && self.binding_lease == other.binding_lease
    }
}

// ---------------------------------------------------------------------------
// 动作（T3：一次性发送、去重账本与审计）
// ---------------------------------------------------------------------------

/// 动作终态／中间态（wire snake_case，与合同表一致）。
///
/// - `accepted`：宿主 ACK 受理（**不是**「已生效」——生效另有证据，T4+ 才判）；
/// - `confirmed`：宿主撤卡/守卫消失等因果终态（本批不产生，预留变体）；
/// - `noop`：宿主明确回放「无需处理」（如已收口），语义上不是成功；
/// - `rejected`：宿主显式拒绝/命令失败；
/// - `send_failed`：**确证未写出**（零写的绑定/就绪闸失败），用户可换新 actionId 重试；
/// - `unknown`：写出与否/受理与否未知（含 ACK 超窗、写后断线、崩溃恢复）——绝不自动重发。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionState {
    /// 宿主 ACK accepted/duplicate：只表示已受理。
    Accepted,
    /// 因果终态（T4+ 由宿主撤卡/守卫消失证明；T3 不产生）。
    Confirmed,
    /// 宿主明确 noop（不是成功）。
    Noop,
    /// 宿主显式拒绝。
    Rejected,
    /// 确证未写出（可换 actionId 重试）。
    SendFailed,
    /// 保守未知（绝不自动重发）。
    Unknown,
}

impl ActionState {
    /// DB/审计用的稳定字面量（与 wire 同形）。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Confirmed => "confirmed",
            Self::Noop => "noop",
            Self::Rejected => "rejected",
            Self::SendFailed => "send_failed",
            Self::Unknown => "unknown",
        }
    }

    /// 从 DB 列还原（未知值返回 `None`，调用方按 `unknown` 保守处置）。
    pub fn from_db(value: &str) -> Option<Self> {
        match value {
            "accepted" => Some(Self::Accepted),
            "confirmed" => Some(Self::Confirmed),
            "noop" => Some(Self::Noop),
            "rejected" => Some(Self::Rejected),
            "send_failed" => Some(Self::SendFailed),
            "unknown" => Some(Self::Unknown),
            _ => None,
        }
    }
}

/// 动作回执（发给手机；**不携带**正文/答案/官方原值）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SendDelivery {
    StartNow,
    Queue,
    Guide,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SendAdmission {
    pub delivery: SendDelivery,
    pub input_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionReceipt {
    pub action_id: String,
    pub session_id: String,
    pub generation: u64,
    pub state: ActionState,
    pub reason_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send_admission: Option<SendAdmission>,
}

/// 动作调用方上下文：`device_id`/`device_name` 只能来自配对门／本机 DB，
/// 客户端仅提交 `actionId`（共享合同表）。
///
/// **只由服务端构造**：故意不实现 `Deserialize`——HTTP 面不得把请求体直接映射成
/// 本类型（T7.1 的 DTO 只接受 `actionId`，`device_id`/`device_name` 由配对门与本机
/// DB 填充；T8.1 接线时须复核这一点）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionContext {
    pub action_id: String,
    pub device_id: String,
    pub device_name: String,
}

/// 问答答案条目（T4 使用；T3 只参与 `ControlAction` 的载荷形状）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnswerEntry {
    pub question_text: String,
    pub selected_values: Vec<String>,
    pub free_text: Option<String>,
}

/// `inputRouting.mode="choice"` 时用户对**已排队内容**的处置选择。
///
/// 严格枚举（serde 只接受这两个官方语义；任意字符串在反序列化阶段即被拒绝）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HeldQueueDisposition {
    /// 保留官方队列里的内容，再发送本次正文。
    KeepQueueAndSend,
    /// 清空官方队列里的内容，再发送本次正文（破坏性，必须由用户明确选择）。
    ClearQueueAndSend,
}

impl HeldQueueDisposition {
    /// 官方信封字段值（展平 `heldQueueDisposition` 用）。
    pub fn as_wire(&self) -> &'static str {
        match self {
            Self::KeepQueueAndSend => "keepQueueAndSend",
            Self::ClearQueueAndSend => "clearQueueAndSend",
        }
    }
}

/// 发送时对旧队列的处置（仅 `inputRouting.mode="choice"` + 非空队列时必需）。
///
/// `expected_queue_item_ids` 是**官方当前队列的完整 ID 列表与顺序**，写前由后端对新
/// 鲜队列做 CAS；不匹配 → 拒绝并要求手机刷新后重选，绝不悄悄清空。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeldQueueChoice {
    pub disposition: HeldQueueDisposition,
    pub expected_queue_item_ids: Vec<String>,
}

/// 官方 `state.inputRouting` 的最小投影（至少 `mode`，可选 `reasonCode`）。
///
/// 只用于发送合同判定（`mode=="choice"`）；不把宿主原文/额外字段暴露给手机。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InputRoutingView {
    /// 官方模式原值（如 `choice`）；投影只接受非空字符串。
    pub mode: String,
    /// 官方原因码（原样透传，可缺省）。
    #[serde(default)]
    pub reason_code: Option<String>,
}

/// 计划批准的显式决定：批准，或提交修改意见（宿主会保持 plan mode 并把文本
/// 作为 `plan_approval_feedback` 送回 agent）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PlanApprovalDecision {
    Approve,
    Feedback,
}

impl PlanApprovalDecision {
    pub fn as_wire(self) -> &'static str {
        match self {
            Self::Approve => "approve",
            Self::Feedback => "feedback",
        }
    }
}

/// 统一控制动作（tagged `kind`；**全部**携 `sessionId,generation`）。
/// 统一控制动作（tagged `kind`；**全部**携 `sessionId,generation`）。
///
/// 已接入 `Send`/`Answer`/`Snooze`/`Stop`/`Permission`/`Selection`。
/// `Permission` 与 `Selection` 各受能力闸（默认关闭 → `needs_evidence`）与端口装配
/// 约束（未装配 → `not_ready`）。两者都**先**做只读幂等预检：已存储的同 actionId
/// 同载荷动作直接回既有回执，先于能力闸/端口/目录读取（闸收回或目录暂不可读不会
/// 把「做过」误报成「没做过」）；只有新动作才受上述闸约束。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ControlAction {
    /// 普通文本发送（`sendText`）。
    ///
    /// `held_queue` 只在官方 `inputRouting.mode="choice"` 且队列非空时由手机显式
    /// 提交（保留/清空旧队列）；其余情况缺省为 `None`，旧客户端载荷保持兼容。
    #[serde(rename_all = "camelCase")]
    Send {
        session_id: String,
        generation: u64,
        text: String,
        #[serde(default)]
        held_queue: Option<HeldQueueChoice>,
    },
    /// 暂停问答卡自动结束计时（T4）。
    ///
    /// **不是**免闸辅助操作：与 [`Self::Answer`] 一样按宿主 pending 卡题型逐项过
    /// 能力闸（`single_select`/`multi_select`/`free_text`/`approval_reply` 中至少
    /// 一项开闸或存在匹配许可）。生产政策全关时服务端拒绝、零 bind、零执行；
    /// 手机端按钮由同一能力矩阵禁用，不发送请求。
    #[serde(rename_all = "camelCase")]
    Snooze {
        session_id: String,
        generation: u64,
        interaction_id: String,
    },
    /// 问答应答（T4）。
    #[serde(rename_all = "camelCase")]
    Answer {
        session_id: String,
        generation: u64,
        interaction_id: String,
        answers: Vec<AnswerEntry>,
    },
    /// 权限审批应答（T5）。
    #[serde(rename_all = "camelCase")]
    Permission {
        session_id: String,
        generation: u64,
        interaction_id: String,
        option_id: String,
    },
    /// 计划批准/反馈（C2 P0）：对既有 `ExitPlanMode/plan_approval` pending 做一次
    /// resolve；批准与“继续修改”共用同一 interaction，绝不并发发两帧。
    #[serde(rename_all = "camelCase")]
    PlanApproval {
        session_id: String,
        generation: u64,
        interaction_id: String,
        decision: PlanApprovalDecision,
        /// 仅在 `decision=feedback` 时必填；是用户要继续修改计划的意见正文。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        feedback: Option<String>,
    },
    /// 打断（T4）。
    #[serde(rename_all = "camelCase")]
    Stop {
        session_id: String,
        generation: u64,
        expected_foreground_execution_id: String,
    },
    /// 模型/思考档位切换（T6）。
    #[serde(rename_all = "camelCase")]
    Selection {
        session_id: String,
        generation: u64,
        /// 目标供应商；None = 旧客户端/旧动作，只允许当前会话 provider。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider: Option<String>,
        model: String,
        thought: String,
        /// 兼容旧客户端字段；当前选择动作不再因 `available` / `availabilityKnown`
        /// 做发送前拦截，供应商可用性由宿主运行时判定。保留字段只为线上兼容。
        #[serde(default)]
        confirm_unknown_provider: bool,
    },
    /// 协作模式切换（R10）：payload 只含 `{mode}`，必须带 baseRevision。
    #[serde(rename_all = "camelCase")]
    Mode {
        session_id: String,
        generation: u64,
        mode: CollaborationMode,
        #[serde(default)]
        confirm_full_access: bool,
    },
    /// 撤回一条**官方队列项**（`deleteQueueItem{queueItemId}`）。
    ///
    /// 只认宿主原值 `queueItemId`；不重算 `queue_<commandId>`，也不接受数组下标。
    /// 「修改」= 撤回 + 手机端业务回填（**绝不**把正文带进本动作）。
    #[serde(rename_all = "camelCase")]
    QueueDelete {
        session_id: String,
        generation: u64,
        queue_item_id: String,
    },
    /// 重排一条官方队列项（`reorderQueueItem{queueItemId,beforeQueueItemId}`）。
    ///
    /// `before_queue_item_id` 必须是新鲜队列里**已存在**的另一项；`null`（官方语义为
    /// 「移到末尾」，未实机确认）在本批**不接受**，一律 `invalid_action`。
    #[serde(rename_all = "camelCase")]
    QueueReorder {
        session_id: String,
        generation: u64,
        queue_item_id: String,
        before_queue_item_id: Option<String>,
    },
    /// 让一条官方队列项**立即执行**（`sendQueuedNow{queueItemId}`）。
    ///
    /// 语义严格是「立即执行」，**不是**「引导当前回合」：未取得两者等价的实机证据前，
    /// 代码/注释/日志都不得把它称作 guide，UI 也不得绑定到「引导」按钮。
    #[serde(rename_all = "camelCase")]
    QueueNow {
        session_id: String,
        generation: u64,
        queue_item_id: String,
    },
    /// 恢复队列自动处理（`setAutoDrain{autoDrain:true}`）。
    ///
    /// 只解除暂停，**不**重启被打断的回合、**不**重发队列项；`items` 为空也允许
    /// （官方暂停是容器级状态）。
    #[serde(rename_all = "camelCase")]
    QueueResume { session_id: String, generation: u64 },
}

impl ControlAction {
    /// 动作类别字面量（账本 `kind` 列与审计 `action` 词干）。
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Send { .. } => "send",
            Self::Snooze { .. } => "snooze",
            Self::Answer { .. } => "answer",
            Self::Permission { .. } => "permission",
            Self::PlanApproval { .. } => "plan_approval",
            Self::Stop { .. } => "stop",
            Self::Selection { .. } => "selection",
            Self::QueueDelete { .. } => "queue_delete",
            Self::QueueReorder { .. } => "queue_reorder",
            Self::QueueNow { .. } => "queue_now",
            Self::QueueResume { .. } => "queue_resume",
            Self::Mode { .. } => "mode",
        }
    }

    /// 动作携带的目标会话 id。
    pub fn session_id(&self) -> &str {
        match self {
            Self::Send { session_id, .. }
            | Self::Snooze { session_id, .. }
            | Self::Answer { session_id, .. }
            | Self::Permission { session_id, .. }
            | Self::PlanApproval { session_id, .. }
            | Self::Stop { session_id, .. }
            | Self::Selection { session_id, .. }
            | Self::QueueDelete { session_id, .. }
            | Self::QueueReorder { session_id, .. }
            | Self::QueueNow { session_id, .. }
            | Self::QueueResume { session_id, .. }
            | Self::Mode { session_id, .. } => session_id,
        }
    }

    /// 动作携带的连接代际。
    pub fn generation(&self) -> u64 {
        match self {
            Self::Send { generation, .. }
            | Self::Snooze { generation, .. }
            | Self::Answer { generation, .. }
            | Self::Permission { generation, .. }
            | Self::PlanApproval { generation, .. }
            | Self::Stop { generation, .. }
            | Self::Selection { generation, .. }
            | Self::QueueDelete { generation, .. }
            | Self::QueueReorder { generation, .. }
            | Self::QueueNow { generation, .. }
            | Self::QueueResume { generation, .. }
            | Self::Mode { generation, .. } => *generation,
        }
    }
}

// ---------------------------------------------------------------------------
// 端口：写命令发送面（T3 裁决的最小抽象）
// ---------------------------------------------------------------------------

/// **C01**：最终写帧前必须复核的**操作资格**（纯数据，随 guarded 调用一路送到 writer）。
///
/// 队列身份只证明「官方队列没有漂移」；stop/send 还各自依赖宿主回合与输入面事实：
/// - `stop`：本次要打断的前台回合必须仍是投影里的同一 `primaryTurn`；
/// - `send`：必须已确认空闲（`ready`、无未决交互、control 已宣告且无活动工作）。
///
/// 命令层在 reserve 前已核过一次，但那是「检查通过、写帧之前」的窗口：入站增量
/// 可在这段时间改变回合/交互而不改队列。因此同一判据必须由 actor 与 relay writer
/// 在真正写 socket 前再核一次。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WriteEligibility {
    /// stop：目标前台 execution id（必须仍是同一 primaryTurn）。
    pub expected_foreground_execution_id: Option<String>,
    /// send：要求已确认空闲（无 pending、control 已宣告且无 activeWork）。
    pub requires_idle_input: bool,
    /// 插队事务的绝对截止时间；手动及自动排水不设预算。
    pub deadline: Option<tokio::time::Instant>,
}

/// 写命令发送面的最小能力：在已绑定的会话桥上发一次 RPC 并等待应答。
///
/// 生产实现 = [`BridgeManager`](super::bridge::BridgeManager)（`command.rs` 的
/// `impl CommandPort`）：`CommandSender` 因此**拿不到** relay 生命周期、JWT 或配置入口，
/// HTTP 层也无法传入任意 wire（信封只在模块内生成）。测试 fake 记录出站调用并注入
/// 应答/超窗/断线。
///
/// `timeout` 是**本次调用的应答窗**，由调用方（写命令 = 20s ACK 窗）给出，生产实现
/// 必须把它作为该 RPC pending 条目的期限，并在超窗时自行清理 waiter（迟到应答丢弃）。
/// 调用方**不得**再对返回的 future 外套超时：取消会绕过实现侧的 pending 清理，
/// 留下永不回收的条目。
///
/// 错误码语义（生产实现保证）：
/// - `stale_generation` / `no_session`：**确证零写**（绑定代际/会话在写前被拒）；
/// - `not_ready`：就绪闸拒绝（零写）**或**已写出但等应答超窗——调用方按保守
///   `unknown` 处置；
/// - `offline`：relay/桥不可达（可能发生在写完前后）——同样按保守 `unknown`；
/// - `unknown`：官方 PromiseError 等（帧已写出，宿主失败）。
pub trait CommandPort: Send + Sync {
    /// 发一次命令调用（未写/超窗/上游失败均以冻结码返回，不携带原文）。
    fn call<'a>(
        &'a self,
        target: &'a BoundTarget,
        channel: &'a str,
        method: &'a str,
        args: Vec<Value>,
        timeout: Duration,
    ) -> BoxFuture<'a, ZResult<Value>>;

    /// **C01 / R04**：插队写帧专用入口——把官方队列身份一路带到真正写帧前，
    /// 并**明确区分**「确证未提交」与「已提交但结果不明」。
    ///
    /// 为什么必须用类型而不是错误码区分：`rpc_call` 在等应答超时后也返回
    /// `not_ready`，而此时帧早已写出、宿主可能已执行。若按错误码推断「没写过」，
    /// 停机会被记成零写、发送项会被放回队列**导致重复投递**。
    ///
    /// 参数用**纯数据**（有序 `inputId` 列表 + 是否要求处置），不暴露内部类型：
    /// 该 trait 是生产注入面，不能让 `pub(crate)` 结构泄漏到公开签名。
    ///
    /// **默认实现直接拒绝**（`not_ready`）：假体必须显式选择「支持队列闸」还是
    /// 「不支持」，不允许编译通过却静默丢掉期待值。
    #[allow(clippy::too_many_arguments)]
    fn call_with_queue_expectation<'a>(
        &'a self,
        target: &'a BoundTarget,
        channel: &'a str,
        method: &'a str,
        args: Vec<Value>,
        timeout: Duration,
        _queue_item_ids: &'a [String],
        _requires_choice: bool,
        _eligibility: WriteEligibility,
    ) -> BoxFuture<'a, QueueGuardedCall> {
        let _ = (target, channel, method, args, timeout);
        Box::pin(async { QueueGuardedCall::NotSubmitted(ZcodeError::of(codes::NOT_READY)) })
    }

    /// **C-2**：手动 Stop 的写入口——只携带**回合资格**（目标前台执行 id），
    /// 不要求队列身份。执行 id 一路带到 writer 的首次接纳前复核：命令层复核
    /// 之后、真正写帧之前回合已结束/已换 → 零 stop 帧。
    ///
    /// **默认实现直接拒绝**（fail-closed）：假体必须显式选择支持与否。
    fn call_with_turn_eligibility<'a>(
        &'a self,
        target: &'a BoundTarget,
        channel: &'a str,
        method: &'a str,
        args: Vec<Value>,
        timeout: Duration,
        _eligibility: WriteEligibility,
    ) -> BoxFuture<'a, QueueGuardedCall> {
        let _ = (target, channel, method, args, timeout, _eligibility);
        Box::pin(async { QueueGuardedCall::NotSubmitted(ZcodeError::of(codes::NOT_READY)) })
    }

    /// **C-2 / Major 4**：普通写入口的「接纳事实」回执——不能按错误码猜是否写出。
    ///
    /// 默认保守：`Ok` = 已写；`Err` = 未知（假体不区分零写）。生产 `BridgeManager`
    /// 覆盖为 writer 的真实回执（就绪失败/代际失效 → `NotWritten`）。
    fn call_with_write_fact<'a>(
        &'a self,
        target: &'a BoundTarget,
        channel: &'a str,
        method: &'a str,
        args: Vec<Value>,
        timeout: Duration,
    ) -> BoxFuture<'a, (WriteFact, ZResult<Value>)> {
        Box::pin(async move {
            match self.call(target, channel, method, args, timeout).await {
                Ok(value) => (WriteFact::Written, Ok(value)),
                Err(error) => (WriteFact::Unknown, Err(error)),
            }
        })
    }
}

/// **C01**：一次写尝试的写出事实。必须区分三类，不能用错误码猜：
/// - `NotWritten`：确证未进入 socket（未入队 / 写前复核拒绝 / 未配对）；
/// - `Written`：socket 写已完成（其后 ACK 可能成功、超时或被上游拒绝）；
/// - `Unknown`：已交给 writer 但无法确认是否写出（写超时/半开连接）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteFact {
    NotWritten,
    Written,
    Unknown,
}

/// **C01 / R04**：插队写帧的结果——必须能区分「确证未写」「已写待确认」
/// 「写出未知」，不能靠错误码猜。
#[derive(Debug)]
pub enum QueueGuardedCall {
    /// 确证零写（队列身份/回合/输入面复核失败 / relay 队列满 / 未配对）。
    /// 调用方可安全保留待发、按零写出结算。
    NotSubmitted(ZcodeError),
    /// 帧已确证写进 socket。`Ok(body)` = 收到官方应答；`Err(error)` = 已写但
    /// 没有可信应答（ACK 超时/上游失败）。必须保留「已写待确认」，绝不重发。
    Written(ZResult<Value>),
    /// 已进入 writer 但无法确认是否写出。保守按「可能已写」结算，绝不重发。
    Unknown(ZcodeError),
}

impl QueueGuardedCall {
    /// 归一成 `(是否可能已写, 结果)`，供只需要二分类的兼容调用方使用。
    /// 新代码应直接 match 三个变体，保留「已写待确认」与「写出未知」的差别。
    pub fn into_parts(self) -> (bool, ZResult<Value>) {
        match self {
            Self::NotSubmitted(error) => (false, Err(error)),
            Self::Written(result) => (true, result),
            Self::Unknown(error) => (true, Err(error)),
        }
    }

    /// 本次调用的写出事实（调用方用于账本/反馈分流）。
    pub fn write_fact(&self) -> WriteFact {
        match self {
            Self::NotSubmitted(_) => WriteFact::NotWritten,
            Self::Written(_) => WriteFact::Written,
            Self::Unknown(_) => WriteFact::Unknown,
        }
    }
}

// ---------------------------------------------------------------------------
// 端口：pending 授权与自动结束计时（T4.1 Slice B1 裁决的最小抽象）
// ---------------------------------------------------------------------------

/// pending 卡授权与 snooze 的最小能力（答案映射仍是纯函数，见 `pending::build_user_answer`）。
///
/// 生产实现 = [`BridgeManager`](super::bridge::BridgeManager)：授权在状态锁内对**精确
/// 目标**的 pending 册做（同会话 + 同代际 + 卡仍在册 + 未本地消费/在途），并原子置本地
/// in-flight；`snooze` 只发**恰一帧**官方 `snoozeInteractionAutoResolution`
/// `{interactionId}`，ACK 窗由调用方给出。命令层因此拿不到 relay/配置入口。
///
/// # 语义（生产实现保证）
///
/// - `authorize_pending`：只证明「本进程尚未提交这张卡」，**不**代表宿主已收口；
///   错会话/错代际/卡已撤/重复提交 → `stale_pending`（零副作用）；投影不新鲜 →
///   `not_ready`（零副作用）。
/// - `snooze`：ACK `accepted`/`duplicate` → `Ok`；`noop` → `Ok`（官方语义是
///   「首次有效操作已永久暂停，重复/迟到幂等 noop」——卡若因先前操作已 snoozed，
///   前置条件已满足，调用方仍须自行确认卡仍在宿主集合再 resolve）；
///   `rejected` → `Err(invalid_action)`（硬失败，零 resolve）；应答窗超窗
///   （`not_ready`，与就绪闸不可区分）→ `Err(unknown)`；绝不重发。
///   `client_id` 必须来自可信调用方上下文（配对门/本机 DB），与 resolve 用同一身份。
/// - `host_pending_revision` / `host_has_pending`：**精确目标**（会话 + 代际 +
///   workspace 绑定）的宿主观察代数与宿主集合（**与本地消费/在途无关**；本地消费
///   不等于宿主撤卡）。同一绑定生命周期内每次宿主整体替换 +1 且不减；兄弟会话的
///   帧绝不影响本目标的判定。目标已换代/未绑定 → 代数 `0`、集合 `false`。
/// - `wait_host_cleared`：有界轮询，**只有**该目标代数前进**且**该 id 不在其宿主
///   集合时才 `true`；超时 `false`；等待期间目标换代/绑定消失 → `false`（绝不拿
///   别的会话证据确认）。绝不持锁 await，绝不忙等（≤ [`PENDING_CLEARED_POLL`]）。
pub trait PendingPort: Send + Sync {
    /// 精确目标上的应答授权（返回卡的原值克隆；不触碰宿主集合）。
    fn authorize_pending<'a>(
        &'a self,
        target: &'a BoundTarget,
        interaction_id: &'a str,
    ) -> BoxFuture<'a, ZResult<PendingView>>;

    /// **精确目标**上该 pending 卡按宿主题型要求的全部能力名（只读，稳定顺序）。
    ///
    /// 生产实现（[`BridgeManager`](super::bridge::BridgeManager)）只读投影里的宿主卡：
    /// 同会话 + 同代际 + 同 workspace 绑定 + 投影新鲜 + 卡仍在册；**不**置本地
    /// in-flight、**不**消费许可。缺卡/错代际/未绑定/不新鲜 → 与 `authorize_pending`
    /// 同语义的冻结码（`stale_pending`/`stale_generation`/`no_session`/`not_ready`）。
    /// 默认实现（无宿主证据的端口）一律 `not_ready`，绝不按客户端自报推断能力。
    fn required_capabilities<'a>(
        &'a self,
        target: &'a BoundTarget,
        interaction_id: &'a str,
    ) -> BoxFuture<'a, ZResult<Vec<&'static str>>> {
        let _ = (target, interaction_id);
        Box::pin(async { Err(ZcodeError::of(codes::NOT_READY)) })
    }

    /// 暂停问答卡自动结束计时（恰一帧；`timeout` 是本次 ACK 窗）。
    fn snooze<'a>(
        &'a self,
        target: &'a BoundTarget,
        interaction_id: &'a str,
        client_id: &'a str,
        timeout: Duration,
    ) -> BoxFuture<'a, ZResult<()>>;

    /// **精确目标**的宿主 pending 观察代数（每次整体替换 +1；同一绑定生命周期内不减）。
    fn host_pending_revision(&self, target: &BoundTarget) -> u64;

    /// **精确目标**宿主最近一帧里是否仍有这张卡（与本地消费/在途无关）。
    fn host_has_pending(&self, target: &BoundTarget, interaction_id: &str) -> bool;

    /// 等**精确目标**的宿主撤卡终态：该目标代数前进**且**该 id 不在其宿主集合 →
    /// `true`；超时或等待期间目标换代/绑定消失 → `false`。
    fn wait_host_cleared<'a>(
        &'a self,
        target: &'a BoundTarget,
        interaction_id: &'a str,
        baseline_revision: u64,
        timeout: Duration,
    ) -> BoxFuture<'a, bool>;

    /// 本地消费（resolve 已被宿主 ACK 受理）：移出展示与本地在途，**不**代表宿主
    /// 撤卡（宿主集合由下一帧整体替换独立推进）。错会话/错代际/卡不存在 → 零副作用。
    fn mark_resolved_local(&self, target: &BoundTarget, interaction_id: &str);

    /// 确证零写（绑定/编码拒绝、答案校验失败）或宿主帧已撤卡后释放本地在途：
    /// 用户可以同一张卡重试。写后结果未知且宿主仍列该卡时**不得**调用（那会放开
    /// 重复提交闸）；该闸只由宿主后续撤卡帧（册整体替换时缺席）或换代自然释放。
    fn clear_local_inflight(&self, target: &BoundTarget, interaction_id: &str);
}

/// `wait_host_cleared` 的轮询上限（50ms；有界、不忙等）。
pub const PENDING_CLEARED_POLL: Duration = Duration::from_millis(50);

// ---------------------------------------------------------------------------
// 端口：stop 授权与宿主停止终态（T4.2 Slice A 裁决的最小抽象）
// ---------------------------------------------------------------------------

/// stop 授权与宿主停止终态的最小能力（打断只停**用户点击时新鲜 control** 指定的
/// 既有前台执行；发送分支由 Slice B 接入）。
///
/// 生产实现 = [`BridgeManager`](super::bridge::BridgeManager)：只读**精确目标**
/// （会话 + 代际 + workspace 绑定）的投影/control，**绝不**跨会话求和或取并集；
/// 命令层因此拿不到 relay 生命周期、JWT 或配置入口。
///
/// # 语义（生产实现保证）
///
/// - `session`：返回该**精确目标**的投影视图（必要时先按只读方式重取快照）；
///   目标未绑定 → `no_session`，代际前进/workspace 绑定不符 → `stale_generation`，
///   缺口/重订阅窗口内可返回 `not_ready`/`offline`（**瞬时**：调用方应继续轮询）。
///   绝不返回兄弟会话的视图，也绝不把多个会话的 control 合并。`timeout` 是一次读
///   的**硬预算**（生产实现把它分给内部重订阅 RPC，到期 → `not_ready`，绝不超窗）；
///   有界等待因此是端到端的，调用方无需再外套取消式超时（那会绕过桥的 pending
///   清理并可能让重订阅停在未激活态）。
/// - `wait_stop_cleared`：有界轮询（每次判定在状态锁内完成、锁外 sleep，
///   ≤ [`STOP_CLEARED_POLL`]，绝不持锁 await）。**只有**该目标宿主 `revision`
///   前进**且**该 execution id 已不在其 control 观测里才 `true`；其余情形
///   （control 仍未知 `None`、投影不新鲜、目标换代/绑定消失）一律轮询到期限后
///   `false`——第一个「无证据」不是结论，但也绝不用兄弟会话/旧代际的证据确认。
pub trait StopPort: Send + Sync {
    /// **精确目标**的会话投影（只读；不触发任何写命令）。
    ///
    /// `timeout` 是本次读的硬上界：实现必须在预算内返回（含内部只读重订阅），
    /// 到期以 `not_ready` 收口；不得把调用方拖过预算。
    fn session<'a>(
        &'a self,
        target: &'a BoundTarget,
        timeout: Duration,
    ) -> BoxFuture<'a, ZResult<SessionView>>;

    /// 等**精确目标**的宿主停止终态：`revision` 前进**且**目标 execution 缺席 →
    /// `true`；超时（含 control 未知/换代/绑定消失，轮询到期限）→ `false`。
    fn wait_stop_cleared<'a>(
        &'a self,
        target: &'a BoundTarget,
        execution_id: &'a str,
        baseline_revision: u64,
        timeout: Duration,
    ) -> BoxFuture<'a, bool>;
}

/// `wait_stop_cleared` 的轮询上限（50ms；有界、不忙等）。
pub const STOP_CLEARED_POLL: Duration = Duration::from_millis(50);

// ---------------------------------------------------------------------------
// 端口：模型/思考档位的目录读取与生效观察（T6 Slice B 裁决的最小抽象）
// ---------------------------------------------------------------------------

/// 模型目录读取与切换生效观察的最小能力（切换命令本身仍走 [`CommandPort`]）。
///
/// 生产实现 = [`BridgeManager`](super::bridge::BridgeManager)：`load` 先读**精确目标**
/// 的只读投影，再按官方 `model-selection.getView()`（无参）取目录，并用
/// [`parse_selection_view`](super::selection::parse_selection_view) 只保留**当前会话
/// provider** 的目录；`wait_selection` 有界轮询「revision 前进 + 目标三项精确相等」。
/// 命令层因此拿不到 relay 生命周期、JWT 或配置入口，手机也无法指定目录来源。
///
/// # 语义（生产实现保证）
///
/// - `load`：目标未绑定 → `no_session`；代际前进/workspace 绑定不符 →
///   `stale_generation`；投影不新鲜或选择视图缺失 → `not_ready`；目录 RPC 失败按其
///   冻结码返回。**绝不**返回其他账号的 provider 目录，也绝不触发任何写命令。
/// - `wait_selection`：只有该目标投影 `ready`（新鲜证据）、`revision` **前进**
///   （> `baseline_revision`）且 `provider`/`model`/`thought` 三者与目标精确相等才
///   `true`；超时、目标换代/绑定不符、投影缺口（not ready）或读错误 → `false`——
///   not ready 期间即便旧值恰等于目标也不得假确认。每次判定后锁外 sleep
///   （≤ [`SELECTION_POLL`]），绝不持锁 await、绝不忙等。
pub trait SelectionPort: Send + Sync {
    /// 读取精确目标的会话视图与**当前 provider** 的模型目录（只读，零写命令）。
    fn load<'a>(
        &'a self,
        target: &'a BoundTarget,
    ) -> BoxFuture<'a, ZResult<(SessionView, SelectionView)>>;

    /// 等**新鲜**选择（revision 前进且三项精确相等）→ `true`；超时/换代 → `false`。
    fn wait_selection<'a>(
        &'a self,
        target: &'a BoundTarget,
        provider: &'a str,
        model: &'a str,
        thought: &'a str,
        baseline_revision: u64,
        timeout: Duration,
    ) -> BoxFuture<'a, bool>;
}

/// `wait_selection` 的轮询上限（50ms；有界、不忙等）。
pub const SELECTION_POLL: Duration = Duration::from_millis(50);

/// pending 卡种类（官方 `PendingInteraction.kind` 三元）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PendingKind {
    /// 权限审批（工具调用前的 allow/deny）。
    Permission,
    /// 问答（AskUserQuestion 等）。
    UserInput,
    /// workspace hook 复核。
    WorkspaceHookReview,
}

/// 问答选项（宿主原值：`value` 是应答要回传的值，`label` 是展示文本）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuestionOption {
    pub value: String,
    pub label: String,
    pub description: Option<String>,
    pub preview: Option<String>,
}

/// 单个问题（多选题 `multi_select=true`；`free_text_allowed` 来自 payload.freeText）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuestionView {
    pub header: String,
    pub question_text: String,
    pub options: Vec<QuestionOption>,
    pub multi_select: bool,
    pub free_text_allowed: bool,
}

/// 权限选项（`kind` 是准入白名单依据，`option_id` 是宿主原值必须回传）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionOptionView {
    pub option_id: String,
    pub label: String,
    pub kind: String,
}

/// pending 卡视图（四元组锚：session + 真实行/toolCall 锚 + interaction + generation）。
///
/// `schema_interaction` 是 `payload.schema.interaction` 的原值（`plan_approval`、
/// MCP elicitation 等子类对 Tuvis 是**只读**的）：只有 AskUserQuestion 形态可答，
/// 计划审批即便带着 `Approve` 选项也绝不是问答。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingView {
    pub interaction_id: String,
    pub kind: PendingKind,
    pub anchor_row_id: Option<u64>,
    pub tool_call_id: Option<String>,
    pub created_at: Option<u64>,
    pub summary: Option<String>,
    pub tool_name: Option<String>,
    pub schema_interaction: Option<String>,
    pub sensitive: bool,
    pub auto_resolution: bool,
    pub auto_resolution_state: Option<String>,
    pub questions: Vec<QuestionView>,
    pub options: Vec<PermissionOptionView>,
    /// 官方 `payload.detail` 的**只读**投影（审批卡正文；Bash 即命令正文）。
    ///
    /// 只用于手机端展示：字符串原样，对象/数组取紧凑 JSON，缺失/空 → `None`；
    /// 超长按 [`MAX_PENDING_DETAIL_CHARS`] 截断并加省略标记。绝不写日志/证据账本，
    /// 也绝不回传进任何应答载荷。
    #[serde(default)]
    pub detail: Option<String>,
    /// 本卡是否属于**已建模、可远程作答**的 `AskUserQuestion` 子型。
    ///
    /// 与 `pending::build_user_answer` 的冻结闸共用**同一个纯判定**
    /// （`kind=userInput` ∧ `toolName=AskUserQuestion` ∧ 合法 `schema.interaction`）：
    /// 前端只消费本字段，绝不另建一套「差不多」的规则，用户也就不必选完才吃到
    /// `needs_evidence`。`kind=permission` 等其它卡恒为 `false`——审批的可答性由
    /// `approvalReply` 能力与选项白名单决定，不看本字段。
    #[serde(default)]
    pub answerable: bool,
    /// 服务端投影：本卡是**计划批准**（`kind=userInput` ∧ `toolName=ExitPlanMode`
    /// ∧ `schema.interaction=plan_approval`）。
    ///
    /// C1 的专用标识 + C2 的原生批准判据：手机端据此使用「计划批准」标题与专用卡，
    /// 并只允许对精确 `approve` 选项发起一次 `planApproval` 动作。
    /// `plan_approval=true` 与 `answerable=false` 同时成立——计划批准不走普通问答
    /// `Answer` 路径；原生批准由 `pending::build_plan_approval_answer` 单独守卫。
    ///
    /// 只在**确认形状**置位：相似但缺字段的 `userInput`（如 ExitPlanMode 无
    /// `schema.interaction`、MCP elicitation）保持 `false`，走现有通用只读文案。
    #[serde(default)]
    pub plan_approval: bool,
    /// [`PendingView::detail`] 是否按 [`MAX_PENDING_DETAIL_CHARS`] **截断**过。
    ///
    /// 与 `detail` 在同一次投影里算出（不靠前端按长度猜）：截断意味着手机上看到
    /// 的正文不是全貌，卡片必须说明并在审批面撤掉「允许一次」。
    #[serde(default)]
    pub detail_truncated: bool,
}

/// `payload.detail` 投影的长度上限（**字符**数，不是字节；截断按字符边界切，中文
/// 不会切出半个 UTF-8 序列）。Bash 命令正文通常远小于此；超长输入只看开头足够
/// 判断「允许/拒绝」，同时避免把巨型工具输入灌进手机视图。
pub const MAX_PENDING_DETAIL_CHARS: usize = 2000;

/// 把官方 `payload.detail` 投影成手机可读的只读正文（见 [`PendingView::detail`]）。
///
/// 纯函数、无副作用：不写日志、不落盘、不改输入。`null`/缺失/空串 → `None`
/// （卡上不出现空的「查看详情」入口）；字符串原样；对象/数组等取紧凑 JSON。
///
/// # 安全裁决（R3 修复轮 M4）：**不脱敏**
///
/// 产品裁决：审批前必须让用户看到**将被执行的命令原文**。对 `token`/`secret` 一类
/// 关键字做掩码会造成「看着安全、实际照跑」的假象——用户以为只是占位符，宿主却按
/// 原样执行。约束改为四条，且都已在本函数/链路上成立：
/// 1. 只读（只进 `PendingView.detail`，不参与任何应答载荷）；
/// 2. 2000 字符有界截断（[`MAX_PENDING_DETAIL_CHARS`]）；
/// 3. 不落盘（无 DB/账本写入）；
/// 4. 不写日志（本函数不做任何日志/错误回显，`ZcodeError` 不携带 cause）。
///    若后续要加掩码，需产品重新裁决，并同步桌面端展示口径。
pub fn project_pending_detail(detail: Option<&Value>) -> Option<String> {
    project_pending_detail_bounded(detail).text
}

/// `detail` 投影的完整结果：手机可见文本 + **是否被截断**。
///
/// 截断真值只在这里算一次（与 [`project_pending_detail`] 同一上限），随
/// [`PendingView::detail_truncated`] 上线；前端不得按字符串长度自行推断。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingDetailProjection {
    /// 与 [`project_pending_detail`] 完全一致的可见文本。
    pub text: Option<String>,
    /// true = 原文超过上限、`text` 只是前缀（末尾带 `…`）。
    pub truncated: bool,
}

/// 与 [`project_pending_detail`] 同源的有界投影，额外给出截断真值。
pub fn project_pending_detail_bounded(detail: Option<&Value>) -> PendingDetailProjection {
    let Some(value) = detail else {
        return PendingDetailProjection {
            text: None,
            truncated: false,
        };
    };
    let text = match value {
        Value::Null => {
            return PendingDetailProjection {
                text: None,
                truncated: false,
            }
        }
        Value::String(text) => text.clone(),
        other => match serde_json::to_string(other) {
            Ok(text) => text,
            Err(_) => {
                return PendingDetailProjection {
                    text: None,
                    truncated: false,
                }
            }
        },
    };
    if text.is_empty() {
        return PendingDetailProjection {
            text: None,
            truncated: false,
        };
    }
    if text.chars().count() <= MAX_PENDING_DETAIL_CHARS {
        return PendingDetailProjection {
            text: Some(text),
            truncated: false,
        };
    }
    let mut truncated: String = text.chars().take(MAX_PENDING_DETAIL_CHARS).collect();
    truncated.push('…');
    PendingDetailProjection {
        text: Some(truncated),
        truncated: true,
    }
}

/// control 里的一条活动（`foregroundExecutionId` = stop 守卫 id 的来源）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveWork {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_command_id: Option<String>,
    pub kind: String,
    pub foreground_execution_id: Option<String>,
}

/// 宿主明确宣告的 control（`activeWorks` 是数组才算「已确认」，含显式空数组）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ControlView {
    pub active_works: Vec<ActiveWork>,
}

/// stop 请求载荷（T4.2）：`{expectedForegroundExecutionId}`。
///
/// 字段是 `Option` 是为了把「客户端未带守卫 id」如实建模成**可拒绝**的输入：
/// 绝不归一为空串，也绝不自动挑 control 里的第一项（歧义即拒绝）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StopRequest {
    pub expected_foreground_execution_id: Option<String>,
}

/// 模型目录项（只含当前 provider）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelChoice {
    pub model_id: String,
    pub thought_levels: Vec<String>,
}

/// 官方目录里的一个 provider 分组（只含 id/显示名/该 provider 的模型；不含凭据）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderChoice {
    pub provider_id: String,
    pub label: String,
    pub models: Vec<ModelChoice>,
    /// 官方显式宣告的可用性；缺字段时为 false（见 `availability_known`）。
    pub available: bool,
    /// 可用性是否**由宿主显式声明**：
    /// - 显式 `available: true/false` → true；
    /// - 缺字段 → false（可用性未知；当前 provider 单独放成 available=true，
    ///   但仍不得宣称已知）；
    /// - 旧载荷反序列化缺本字段 → 默认 true，保持既有 `available` 语义。
    #[serde(default = "default_availability_known")]
    pub availability_known: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<String>,
}

/// 旧 `ProviderChoice` 载荷没有 `availabilityKnown`：按「已知」兼容。
fn default_availability_known() -> bool {
    true
}

/// 协作模式（官方 `switchCollaborationMode` 值域；`edit` 只读兼容）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CollaborationMode {
    Build,
    Edit,
    Plan,
    Yolo,
    Guarded,
}

impl CollaborationMode {
    /// 首版允许写入的四项；`edit` 只读兼容。
    pub fn writable(self) -> bool {
        !matches!(self, Self::Edit)
    }

    /// 官方标签（与当前 build UI 映射一致；前端仍按 i18n 显示）。
    pub fn ui_label(self) -> &'static str {
        match self {
            Self::Plan => "计划模式",
            Self::Build => "变更前确认",
            Self::Guarded => "自主模式",
            Self::Yolo => "完全访问",
            Self::Edit => "自动编辑",
        }
    }
}

/// 模式投影：原始值 + planEnabled + 规范化后的生效模式。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModeView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_mode: Option<CollaborationMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_mode: Option<CollaborationMode>,
}

/// 当前模型/思考档位（snapshot.config 的只读投影）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectionView {
    pub provider: String,
    pub model: String,
    pub thought: Option<String>,
    pub models: Vec<ModelChoice>,
    /// 官方目录里的全部 provider 分组；空 = 旧载荷/目录未提供（仅当前 provider 可用）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub providers: Vec<ProviderChoice>,
    /// 本会话协作模式投影（R10）；None = 旧载荷/宿主未宣告。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<ModeView>,
}

/// 单个能力开关（默认关闭并带原因码；不复制 contract 的宽泛 true）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapabilityFlag {
    pub enabled: bool,
    pub reason_code: Option<String>,
}

/// 本会话能力矩阵（十二项固定字段；默认全部关闭 = 未取得实机证据）。
///
/// 三项 `queue_*` 是**队列专属**槽位：它们绝不借 `send`/`approval_reply` 放行。
/// 官方 `state.availability` 出现 `queueEdit`/`sendQueuedNow` 只说明宿主**宣告**了
/// 资格，不构成 Tuvis 开闸证据——两者必须**同时**成立（build 证据表命中 + 运行时
/// allowed）才可能写队列，且每帧仍以新鲜官方队列二次校验。
///
/// # 三档（UI 消费契约；W4 按此渲染，服务端不再二次解释）
///
/// - **closed**：`enabled=false` + `reasonCode ∈ {needs_evidence, unsupported,
///   <degraded 原因码>}`。按钮禁用并展示原因（例如「引导」按钮在 `queue_now`
///   closed 时禁用，原因是 `needs_evidence`）。
/// - **candidate**：`enabled=true` + `reasonCode="interface_matched"`。只有静态证据
///   匹配（build 命令条目 / 接口形状），**可点击**，但不是实机验证；派发前服务端
///   仍要求新鲜 `queue.availability`（恢复则要求 `paused==Some(true)`），不满足即
///   零帧拒绝。目前只有队列写会落在这档。
/// - **confirmed**：`enabled=true` + `reasonCode=null`。已有本 key 的实机确认
///   （shipped 出厂知识或账本 confirmed），可点击且不再需要额外确认。
///
/// 非队列能力沿用「可用/不可用」两档（可用恒无原因码），候选/确认的分档只为
/// 队列写向手机表达「先小范围开、被宿主拒绝就收」。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapabilityView {
    pub send: CapabilityFlag,
    pub single_select: CapabilityFlag,
    pub multi_select: CapabilityFlag,
    pub free_text: CapabilityFlag,
    pub interrupt: CapabilityFlag,
    pub approval_reply: CapabilityFlag,
    pub model: CapabilityFlag,
    pub thought_level: CapabilityFlag,
    /// 队列撤回/重排（`deleteQueueItem` / `reorderQueueItem`）。
    ///
    /// candidate = 撤回/修改（撤回+回填）可点；运行时仍要新鲜
    /// `availability.queueEdit.allowed`，否则 `invalid_action` 零帧。
    pub queue_edit: CapabilityFlag,
    /// 队列「立即执行」（`sendQueuedNow`；**不是**「引导」语义）。
    ///
    /// 恒为 closed（`needs_evidence`）：「立即执行 vs 引导」未实机证实，UI 的
    /// 「引导」按钮据此禁用并展示原因。
    pub queue_now: CapabilityFlag,
    /// 恢复队列自动处理（`setAutoDrain(true)`）。
    ///
    /// candidate = 「恢复运行」可点；运行时仍要 `queue.known && paused==Some(true)`。
    pub queue_resume: CapabilityFlag,
    /// 协作模式切换（R10；独立槽位，绝不借 send/approval/queue）。
    pub mode: CapabilityFlag,
}

impl CapabilityView {
    /// 审批应答闸（默认关闭）：`CommandSender` 对 `Permission` 动作的写前唯一读取点。
    ///
    /// 只有 T8.2 取得「Tuvis 发送 → 弹卡 → 应答」的实机证据后才会由证据层置
    /// `enabled=true`；本任务只交付受测实现，不据此宣称 guarded 保护。
    pub fn approval_reply_enabled(&self) -> bool {
        self.approval_reply.enabled
    }

    /// 队列撤回/重排闸：候选或确认档都返回 true（可点）；运行时另由新鲜
    /// `availability.queueEdit.allowed` 判定，二者缺一即拒。
    pub fn queue_edit_enabled(&self) -> bool {
        self.queue_edit.enabled
    }

    /// 队列「立即执行」闸（恒关闭：无实机证据 → `needs_evidence`）。
    pub fn queue_now_enabled(&self) -> bool {
        self.queue_now.enabled
    }

    /// 队列恢复闸：候选或确认档都返回 true（可点）；运行时另要求
    /// `queue.known && paused==Some(true)`。
    pub fn queue_resume_enabled(&self) -> bool {
        self.queue_resume.enabled
    }
}

impl Default for CapabilityView {
    /// 默认矩阵：全部关闭且 `reasonCode=needs_evidence`（不把宽泛 true 下发手机）。
    fn default() -> Self {
        let flag = || CapabilityFlag {
            enabled: false,
            reason_code: Some(codes::NEEDS_EVIDENCE.to_owned()),
        };
        Self {
            send: flag(),
            single_select: flag(),
            multi_select: flag(),
            free_text: flag(),
            interrupt: flag(),
            approval_reply: flag(),
            model: flag(),
            thought_level: flag(),
            queue_edit: flag(),
            queue_now: flag(),
            queue_resume: flag(),
            mode: flag(),
        }
    }
}

/// 控制事件类别（Hub 订阅面；SSE 首帧与后续更新共用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ControlEventKind {
    /// 连接状态变化（`data` = `ConnectionView`）。
    Connection,
    /// 会话投影变化（`data` = `SessionView`）。
    Session,
    /// 动作回执（`data` = `ActionReceipt`）。
    Action,
    /// 本地队列已变化；各设备的内容由 SSE 层分别读取。
    LocalQueue,
}

/// Hub 对外广播的一条控制事件（`{seq,generation,sessionId,kind,data}`）。
///
/// `data` 承载对应 Tuvis DTO（[`ConnectionView`]／[`SessionView`]／
/// [`ActionReceipt`]）；本地队列事件仅为 null 标记，由 SSE 按设备读取视图。
/// **绝无** JWT/token/官方原文；`seq` 在单个 Hub 生命周期内
/// 单调递增，消费方据它发现缺口（缺口后重 GET，不重放动作）。
///
/// `device_id` 是**进程内**字段：SSE 据此只转发本设备动作，绝不序列化给手机
/// （`#[serde(skip)]`）；连接/会话事件与生产侧无关，恒为 `None`。
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ControlEvent {
    pub seq: u64,
    pub generation: u64,
    pub session_id: Option<String>,
    pub kind: ControlEventKind,
    pub data: Value,
    /// 动作发起设备（仅 SSE 同会话过滤；永不序列化）。
    #[serde(skip)]
    pub device_id: Option<String>,
}

/// 官方输入队列里的一项（`state.queue.items[]` 的只读投影）。
///
/// 身份只认宿主原值：`input_id` = 官方 `queueItemId`（`queue_<commandId>` 派生，
/// 但 Tuvis **不重算**，直接透传），`position` = `order.queuePosition`（0 基，
/// 缺席 = `None`，绝不按数组下标猜位置）。`text` 是官方队列项正文原文。
///
/// 新增字段全部 `#[serde(default)]`：旧载荷/旧手机不认识这些键时按「白名单缺省」
/// 反序列化（`kind`/`dispatch_state` = `None`、`has_attachments` = `false`），
/// 绝不因此丢掉既有 `input_id`/`text`/`position` 的解析结果。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueItemView {
    /// 官方 `queueItemId`（永不重算；写命令的唯一目标身份）。
    pub input_id: String,
    /// 完整正文原文（供手机展示/安全回填；**审计/日志绝不写入**）。
    pub text: String,
    #[serde(default)]
    pub position: Option<u32>,
    /// 官方 `kind`（证据白名单 `sendText|sendGoalCommand|compact`；其它值 = `None`）。
    ///
    /// 只有 `sendText` 才是「一条用户消息」：W4 的「修改」语义只对这种项开放。
    #[serde(default)]
    pub kind: Option<String>,
    /// 官方 `dispatch.state`（证据白名单 `admitted|queued|reserved|promoting|drained`）。
    ///
    /// 只有 [`WRITABLE_DISPATCH_STATES`] 里的状态才允许撤回/重排/立即执行；
    /// `None`（宿主未宣告/未知值）同样不可写。
    #[serde(default)]
    pub dispatch_state: Option<String>,
    /// 该项是否带附件（**只告知有无**，绝不下发附件对象/路径）。
    #[serde(default)]
    pub has_attachments: bool,
}

/// 官方 `dispatch.state` 中目前允许写队列的状态（撤回/重排/立即执行）。
///
/// 目前只开放 `queued` 与 `admitted`。`reserved` 的撤回/重排语义未完成 W0 实机验证，
/// 因而保守关闭；`promoting`、`drained`、未知值和缺字段也一律不可写。
///
/// **前端必须使用同一个集合**：手机端 `src/mobile/ZcodeQueuePanel.tsx` 的
/// `WRITABLE_DISPATCH_STATES` 与本常量逐值一致（见该文件的同名注释）。两端一旦漂移，
/// 就会出现「手机端按钮可点、服务端拒收」的静默不一致。
pub const WRITABLE_DISPATCH_STATES: [&str; 2] = ["queued", "admitted"];

/// 官方 `state.availability` 里与队列写操作有关的**只读资格**。
///
/// 证据（R0 §3）：`state.availability.{queueEdit,sendQueuedNow,…} = {allowed:true} |
/// {allowed:false,reasonCode}`。这里只投影两个**已取证**的布尔位；官方没有
/// `setAutoDrain` 的 availability 字段，因此**不虚构**「恢复」资格（恢复只看
/// `queue.known && paused==Some(true)` + 能力闸）。
///
/// 全部 `false` = 未知/未宣告（`known=false`），调用方必须按「不可写」处理。
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueActionAvailability {
    /// 宿主是否宣告了 `availability` 对象（读不到 = `false`，绝不猜）。
    pub known: bool,
    /// `availability.queueEdit.allowed == true`（撤回/重排）。
    pub queue_edit_allowed: bool,
    /// `availability.sendQueuedNow.allowed == true`（「立即执行」）。
    pub send_queued_now_allowed: bool,
}

/// 官方输入队列视图（`state.queue`）。
///
/// 三态必须可区分（计划 R2）：
/// - `known=false`：宿主**未宣告**队列（旧载荷/快照缺 `queue` 键）→ 前端视为未知，
///   绝不渲染「队列为空」；
/// - `known=true` + `items=[]`：宿主明确宣告空队列；
/// - `paused=Some(false)`：`autoDrain=true`（未暂停）；`paused=Some(true)`：暂停
///   （`autoDrain=false`，可能带 `pauseReason`）；`paused=None`：宿主未给 `autoDrain`
///   → **不得**当成未暂停。
///
/// `pause_reason` 是官方 `pauseReason` 的**原样**透传，只可能是枚举
/// `stopped|manual|error`（非枚举/缺席 = `None`，绝不猜原因）。官方暂停是**容器级**
/// 状态：队列被清空后仍可能保持 `autoDrain=false`，因此「暂停且空」必须可下发。
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueView {
    pub known: bool,
    pub paused: Option<bool>,
    /// 官方暂停原因（枚举 `stopped|manual|error`）；缺席/非枚举 = `None`。
    #[serde(default)]
    pub pause_reason: Option<String>,
    pub items: Vec<QueueItemView>,
    /// **R04：投影完整性** —— 官方 `items` 里有多少条**没能解析**（缺 `queueItemId` /
    /// 缺 `text` / 条目不是对象）。
    ///
    /// 展示面可以照常只渲染已解析条目；但**写入决策**必须先看这个数：
    /// 只要 `> 0`，本份队列的 `inputId` 序列就不是官方完整有序队列，
    /// 任何 stop/send 的 CAS 期望值都不可信（`PriorityQueueExpectation::capture`
    /// 会把残缺列表当身份）→ 写前一律拒绝。
    ///
    /// `#[serde(default)]`：旧载荷 / 旧快照没有该字段 = 0（视为完整），
    /// 保持既有反序列化兼容；生产投影（`parse_queue`）总会在有丢条时置正值。
    #[serde(default)]
    pub unparsed_items: usize,
    /// 队列写操作的运行时资格（官方 `state.availability` 的白名单投影）。
    ///
    /// 默认 `known=false`（全关）：旧载荷/坏形状/投影降级都落到这里，调用方必须
    /// 当作「不可写」。它只是**必要条件之一**——写操作还要过能力闸与新鲜队列复核。
    #[serde(default)]
    pub availability: QueueActionAvailability,
}

impl QueueView {
    /// **R04：本份队列能否作为写入决策依据**。
    ///
    /// 三个条件缺一不可：
    /// - `known`：宿主宣告过队列（未知 ≠ 空队列）；
    /// - `unparsed_items == 0`：没有丢条（丢条的列表不是完整有序队列）；
    /// - 已解析条目的 `input_id` 唯一且非空（同一 ID 不能唯一标定两项）。
    ///
    /// 注意：**不含** `paused` —— 暂停状态不参与身份比较（既有口径），
    /// 它另有自己的闸。展示面不需要调用本函数。
    pub fn decision_grade(&self) -> bool {
        if !self.known || self.unparsed_items != 0 {
            return false;
        }
        self.has_unique_item_ids()
    }

    /// **R04（C01）：投影是否自相矛盾到不可作任何写入依据**。
    ///
    /// 与 [`Self::decision_grade`] 的区别只在一处：**`known=false` 本身不算矛盾**。
    /// 旧宿主/旧载荷从不宣告 `queue`，此时「队列里有什么」不可知，但也没有
    /// 任何残损的 `inputId` 序列会被当成身份——这类宿主既有的空闲直发语义
    /// 必须保留（`command::tests::*` 里大量 `input_routing: None` 的正例）。
    ///
    /// 真正必须拒绝的是：**宿主宣告了队列，却给出了不可用的条目序列**。
    /// 两种情况都会让 `unparsed_items > 0`：
    /// - 数组内丢条（缺 `queueItemId` / 缺 `text` / 非对象元素）；
    /// - 容器形状坏（`queue` 不是对象 / 缺 `items` / 缺 `autoDrain`）。
    pub fn projection_consistent(&self) -> bool {
        self.unparsed_items == 0 && self.has_unique_item_ids()
    }

    /// 已解析条目是否具备唯一非空 `input_id`（同一 ID 不能唯一标定两项）。
    fn has_unique_item_ids(&self) -> bool {
        let mut ids = std::collections::HashSet::with_capacity(self.items.len());
        self.items
            .iter()
            .all(|item| !item.input_id.is_empty() && ids.insert(item.input_id.as_str()))
    }
}

/// 同一订阅中经关联标识确认的最小回合终态。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionTerminal {
    pub input_id: String,
    pub result_type: String,
    pub revision: u64,
}

/// 会话投影视图（手机唯一可见的会话状态面）。
///
/// 只包含**已按本会话 topic + 当前 subscriptionId + 当前代际**过滤后的数据；
/// `ready=false` 表示投影不新鲜（未收到快照/缺序/协议不符），此时控制面必须零写。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_terminal: Option<ExecutionTerminal>,
    pub session_id: String,
    pub generation: u64,
    pub revision: Option<u64>,
    pub ready: bool,
    pub pending: Vec<PendingView>,
    pub control: Option<ControlView>,
    pub selection: Option<SelectionView>,
    pub capabilities: CapabilityView,
    /// 官方输入队列的只读投影（[`QueueView`]）。
    ///
    /// `#[serde(default)]`：旧载荷/旧版本手机不认识该键时按 [`QueueView::default`]
    /// 反序列化——那是 `known=false`（未知），**不是**「空队列」。手机端同理把缺字段
    /// 视为未知，绝不据此断言「没有排队」。
    #[serde(default)]
    pub queue: QueueView,
    /// 官方 `state.inputRouting` 的最小投影（`None` = 宿主未宣告/未知）。
    ///
    /// 增量 patch 缺该键保持旧值；快照缺该键置 `None`（绝不沿用上一份快照）。
    /// 发送前只认**新鲜且 ready** 的视图，绝不用手机屏幕上的旧值猜 `choice`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_routing: Option<InputRoutingView>,
}

// ---------------------------------------------------------------------------
// 能力策略（T8.2 宿主证据门）：T4 起生产现算改走 `capability/resolver.rs`
// （shipped 表 + DB 账本 + 接口形状证据），`for_host` 及其证据载体保留为
// 历史证据闸（fake/证据路径与既有测试不动）。
// ---------------------------------------------------------------------------

/// 唯一已取证宿主 APP build（合同 `identity.appBuild`，macOS 3.16.2.8769）。
pub const EVIDENCED_APP_BUILD: &str = "3.16.2.8769";

/// 已取证 v4 wire 协议版本（合同 operations；与 `bridge::V4_WIRE_PROTOCOL_VERSION` 同值）。
pub const EVIDENCED_PROTOCOL_VERSION: u32 = 3;

/// 生产能力策略：**所有**控制能力默认关闭，只有实机证据层可以逐项开闸。
///
/// 合同 `capabilities` 里的宽泛 `true`（send/userInput/interrupt/model/thoughtLevel…）
/// 只代表探针在某个 run 里观察到过，不是「本宿主 + 本动作 + 本应用构建」的生产开闸
/// 证据，因此本策略**绝不**复制它们。
///
/// 当前没有以「宿主 + 动作」为粒度的实机证据记录：即使宿主构建/协议/schema/hello
/// 全部匹配，[`for_host`](Self::for_host) 仍返回
/// [`production_unverified`](Self::production_unverified)（八项全关，原因码冻结为
/// `needs_evidence`）。任何未知组合（APP 升级、协议变更、schema/hello 未识别）也只
/// 得到同一全关矩阵——未知绝不放宽。
///
/// `for_host` 自身仍**永不**放行；T4 起「置 true」的唯一生产路径是 capability
/// resolver（shipped 表 + DB 账本 + 接口形状证据，见 `capability/resolver.rs`），
/// 本策略及其证据载体保留给 fake/证据路径与既有测试。
pub struct CapabilityPolicy;

impl CapabilityPolicy {
    /// 按宿主证据构造能力矩阵。
    ///
    /// - `app_version`：宿主 APP build（逐字比较，升级即失效）；
    /// - `protocol_version`：v4 wire 协议版本；
    /// - `schema_known`：宿主交互 schema 已识别；
    /// - `hello_known`：宿主 hello/clientHello 握手能力已识别。
    ///
    /// 任一项不匹配都返回全关矩阵并附 `needs_evidence`；全部匹配也只证明协议面
    /// 可读，逐能力实机证据仍缺，同样全关。
    pub fn for_host(
        app_version: &str,
        protocol_version: u32,
        schema_known: bool,
        hello_known: bool,
    ) -> CapabilityView {
        let host_evidenced = app_version == EVIDENCED_APP_BUILD
            && protocol_version == EVIDENCED_PROTOCOL_VERSION
            && schema_known
            && hello_known;
        if !host_evidenced {
            // 未知构建/协议/schema/hello：明确按缺证据关闭，绝不猜测兼容。
            return Self::closed(codes::NEEDS_EVIDENCE);
        }
        // 已取证宿主：只证明协议面可读，没有任何动作取得实机证据 → 仍全关。
        Self::production_unverified()
    }

    /// 生产默认（未取证）策略：八项控制能力全部关闭，原因码冻结为 `needs_evidence`。
    pub fn production_unverified() -> CapabilityView {
        Self::closed(codes::NEEDS_EVIDENCE)
    }

    /// 全关矩阵（原因码必须是 [`codes`] 的冻结码）。
    fn closed(reason: &'static str) -> CapabilityView {
        let flag = || CapabilityFlag {
            enabled: false,
            reason_code: Some(reason.to_owned()),
        };
        CapabilityView {
            send: flag(),
            single_select: flag(),
            multi_select: flag(),
            free_text: flag(),
            interrupt: flag(),
            approval_reply: flag(),
            model: flag(),
            thought_level: flag(),
            queue_edit: flag(),
            queue_now: flag(),
            queue_resume: flag(),
            mode: flag(),
        }
    }

    /// **仅测试**：构造全部开闸的矩阵（`reasonCode=None`）。
    ///
    /// `#[cfg(test)]` 保证本函数不编入发布构建；它只供闸门/命令用例使用，
    /// 生产中不存在任何返回开闸矩阵的路径。
    #[cfg(test)]
    pub fn verified_fixture() -> CapabilityView {
        let flag = || CapabilityFlag {
            enabled: true,
            reason_code: None,
        };
        CapabilityView {
            send: flag(),
            single_select: flag(),
            multi_select: flag(),
            free_text: flag(),
            interrupt: flag(),
            approval_reply: flag(),
            model: flag(),
            thought_level: flag(),
            queue_edit: flag(),
            queue_now: flag(),
            queue_resume: flag(),
            mode: flag(),
        }
    }
}

/// 宿主运行时证据：APP build 探针 + 本轮运行真实观测到的握手/协议/schema 事实。
///
/// 这是**唯一**把运行时事实喂给 [`CapabilityPolicy::for_host`] 的载体：桥在
/// hello 校验通过、有效 conversation 快照/增量应用成功后才置位对应标志；
/// 未知（未 bind / 已 `invalidate`）= `None`/`false`，绝不猜测兼容。
///
/// 证据只证明协议面可读：即使四项全部匹配，[`Self::policy`] 也只返回
/// [`CapabilityPolicy::production_unverified`]（八项全关）。T4 起生产现算源改走
/// capability resolver（消费 [`Self::app_build`] / [`Self::protocol_version`] 与
/// [`Self::interface_evidence`]），本方法保留为历史证据闸。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostEvidence {
    /// 宿主 APP build（macOS `Info.plist`；非 macOS 或读不到 = `None`）。
    pub app_build: Option<String>,
    /// 已校验的 v4 wire 协议版本（hello 前 = `None`）。
    pub protocol_version: Option<u32>,
    /// 已成功应用过有效 conversation schema 帧。
    pub schema_known: bool,
    /// 已通过 `helloConversationV4` 的 kind/协议/connectionId 校验。
    pub hello_known: bool,
    /// 本代际真实观测到的接口形状证据（T3 桥采集；只含方法/形状布尔，
    /// 绝不承载正文——字段面见 [`ZcodeInterfaceEvidence`]；`pub(crate)` 因该
    /// 类型是 crate 内类型，读取口统一走 [`Self::interface_evidence`]）。
    pub(crate) interface: ZcodeInterfaceEvidence,
    /// 本代际 schema 形状指纹（外部评审 P1-3；spec R2 key 分量）：hello 与首个
    /// 有效 snapshot 的**键名骨架**哈希（定长 16 位十六进制 id 形状，值不可见；
    /// 未观测完整 = `None`）。同 build 同协议下帧形状变化即换 key。
    pub schema_fingerprint: Option<String>,
}

impl HostEvidence {
    /// 按本证据调用 [`CapabilityPolicy::for_host`]（缺失项按未知/未识别处理）。
    pub fn policy(&self) -> CapabilityView {
        CapabilityPolicy::for_host(
            self.app_build.as_deref().unwrap_or(""),
            self.protocol_version.unwrap_or(0),
            self.schema_known,
            self.hello_known,
        )
    }

    /// 接口形状证据的克隆读取口（T3 契约；`ZcodeInterfaceEvidence` 是 `Copy`）。
    ///
    /// T4 起 resolver 消费本读取口（`PartsBackend` 的能力现算源）。
    pub(crate) fn interface_evidence(&self) -> ZcodeInterfaceEvidence {
        self.interface
    }
}

/// 宿主 APP build 探针（生产 = `host::installed_zcode_build`；测试注入固定值）。
///
/// 每次调用现读（不缓存）：APP 升级/卸载立即反映为 `None` 或新 build，
/// 绝不让启动时的旧值长期冒充当前宿主。
pub type HostBuildProbe = Arc<dyn Fn() -> Option<String> + Send + Sync>;

/// 能力策略的**唯一**现算源（会话能力矩阵与执行闸共用同一实例）。
///
/// 生产由 `PartsBackend` 装配：宿主证据（build/协议 → 能力 key）+ DB 能力账本 +
/// 接口形状证据 → capability resolver（异常回退 `production_unverified`）；
/// 测试注入动态开关，验证「矩阵翻转」与「执行闸翻转」来自同一来源。
pub type CapabilitySource = Arc<dyn Fn() -> CapabilityView + Send + Sync>;

#[cfg(test)]
mod tests {
    use super::*;

    mod session_view {
        use super::*;

        /// 旧载荷（R2 之前没有 `queue` 字段）必须仍可反序列化，且读出来是**未知**。
        #[test]
        fn legacy_payload_without_queue_deserializes_as_unknown() {
            let legacy = serde_json::json!({
                "sessionId": "sess_legacy",
                "generation": 1,
                "revision": 3,
                "ready": true,
                "pending": [],
                "control": null,
                "selection": null,
                "capabilities": serde_json::to_value(CapabilityView::default()).unwrap(),
            });
            let view: SessionView = serde_json::from_value(legacy).expect("旧载荷必须仍可反序列化");
            assert!(!view.queue.known, "缺 queue 字段 = 未知，不是空队列");
            assert_eq!(view.queue.paused, None, "缺字段不得猜成未暂停");
            assert!(view.queue.items.is_empty());
        }

        /// 队列的 wire 形状（camelCase）与手机 DTO 逐字段一致；身份原样透传。
        #[test]
        fn queue_serializes_camel_case_and_keeps_host_identity() {
            let view = SessionView {
                execution_terminal: None,
                session_id: "sess_queue".to_owned(),
                generation: 2,
                revision: Some(5),
                ready: true,
                pending: Vec::new(),
                control: None,
                selection: None,
                capabilities: CapabilityView::default(),
                queue: QueueView {
                    unparsed_items: 0,
                    known: true,
                    paused: Some(true),
                    pause_reason: Some("stopped".to_owned()),
                    items: vec![QueueItemView {
                        input_id: "queue_cmd-1".to_owned(),
                        text: "queued text".to_owned(),
                        position: Some(0),
                        kind: Some("sendText".to_owned()),
                        dispatch_state: Some("queued".to_owned()),
                        has_attachments: true,
                    }],
                    availability: QueueActionAvailability {
                        known: true,
                        queue_edit_allowed: true,
                        send_queued_now_allowed: false,
                    },
                },
                input_routing: None,
            };
            let value = serde_json::to_value(&view).expect("会话视图应可序列化");
            assert_eq!(value["queue"]["known"], true);
            assert_eq!(value["queue"]["paused"], true);
            assert_eq!(
                value["queue"]["pauseReason"], "stopped",
                "官方暂停原因按 camelCase 原样下发"
            );
            assert_eq!(value["queue"]["items"][0]["inputId"], "queue_cmd-1");
            assert_eq!(value["queue"]["items"][0]["text"], "queued text");
            assert_eq!(value["queue"]["items"][0]["position"], 0);
            assert_eq!(value["queue"]["items"][0]["kind"], "sendText");
            assert_eq!(value["queue"]["items"][0]["dispatchState"], "queued");
            assert_eq!(value["queue"]["items"][0]["hasAttachments"], true);
            assert_eq!(value["queue"]["availability"]["known"], true);
            assert_eq!(value["queue"]["availability"]["queueEditAllowed"], true);
            assert_eq!(
                value["queue"]["availability"]["sendQueuedNowAllowed"],
                false
            );
            // 位置缺席必须是 null（不是 0）：0 是合法位置，不能与「未知」混淆。
            let without_position = serde_json::to_value(QueueItemView {
                input_id: "queue_cmd-2".to_owned(),
                text: "no position".to_owned(),
                position: None,
                kind: None,
                dispatch_state: None,
                has_attachments: false,
            })
            .expect("队列项应可序列化");
            assert!(without_position["position"].is_null());
            assert!(without_position["kind"].is_null());
            assert!(without_position["dispatchState"].is_null());
            assert_eq!(without_position["hasAttachments"], false);
        }

        /// 旧服务端载荷（没有 kind/dispatchState/hasAttachments/availability）必须仍可
        /// 反序列化，且新增字段按「白名单缺省」：不可写、无附件结论。
        #[test]
        fn legacy_queue_item_fields_default_to_not_writable() {
            let legacy = serde_json::json!({
                "known": true,
                "items": [{"inputId": "queue_old", "text": "old text", "position": 0}],
                "paused": true,
            });
            let queue: QueueView =
                serde_json::from_value(legacy).expect("旧队列载荷必须仍可反序列化");
            assert!(queue.known);
            assert_eq!(queue.items.len(), 1);
            assert_eq!(queue.items[0].input_id, "queue_old");
            assert_eq!(queue.items[0].kind, None);
            assert_eq!(queue.items[0].dispatch_state, None);
            assert!(!queue.items[0].has_attachments);
            assert!(
                !queue.availability.known,
                "缺 availability = 未知，不是放行"
            );
            assert!(!queue.availability.queue_edit_allowed);
            assert!(!queue.availability.send_queued_now_allowed);
        }
    }

    /// R3 / R0 复审 I4：审批卡正文（`payload.detail`）的只读投影边界。
    mod pending_detail {
        use super::*;

        /// 字符串原样透传（Bash 的 `{command}` 正文最终就是这个字符串）。
        #[test]
        fn string_detail_passes_through_verbatim() {
            let value = Value::from("rm -rf /tmp/tuvis-scratch && echo done");
            assert_eq!(
                project_pending_detail(Some(&value)),
                Some("rm -rf /tmp/tuvis-scratch && echo done".to_owned())
            );
        }

        /// 对象/数组取紧凑 JSON（官方 `detail` 是 unknown，Bash 实际是 `{command,...}`）。
        #[test]
        fn object_and_array_details_become_compact_json() {
            let object = serde_json::json!({"command": "ls -la", "description": "列目录"});
            let projected = project_pending_detail(Some(&object)).expect("对象应可投影");
            assert_eq!(projected, r#"{"command":"ls -la","description":"列目录"}"#);
            assert!(!projected.contains('\n'), "紧凑 JSON 不带缩进换行");

            let array = serde_json::json!(["a", "b"]);
            assert_eq!(
                project_pending_detail(Some(&array)),
                Some(r#"["a","b"]"#.to_owned())
            );
        }

        /// 超长截断：恰好保留上限字符 + 省略标记，且按字符边界切（中文不切半）。
        #[test]
        fn overlong_detail_is_truncated_with_ellipsis() {
            let long = "命".repeat(MAX_PENDING_DETAIL_CHARS + 500);
            let projected = project_pending_detail(Some(&Value::from(long))).expect("应可投影");
            assert_eq!(projected.chars().count(), MAX_PENDING_DETAIL_CHARS + 1);
            assert!(projected.ends_with('…'), "截断必须有显式省略标记");
            assert!(projected
                .chars()
                .take(MAX_PENDING_DETAIL_CHARS)
                .all(|c| c == '命'));

            // 恰好等于上限：不截断、不加标记
            let exact = "x".repeat(MAX_PENDING_DETAIL_CHARS);
            let projected = project_pending_detail(Some(&Value::from(exact))).expect("应可投影");
            assert_eq!(projected.chars().count(), MAX_PENDING_DETAIL_CHARS);
            assert!(!projected.ends_with('…'));
        }

        /// 缺失/`null`/空串一律 `None`：卡上不出现空的「查看详情」入口。
        #[test]
        fn missing_null_and_empty_details_are_none() {
            assert_eq!(project_pending_detail(None), None);
            assert_eq!(project_pending_detail(Some(&Value::Null)), None);
            assert_eq!(project_pending_detail(Some(&Value::from(""))), None);
        }

        /// wire 形状：`detail` 是 camelCase 且与 `planApproval` 一样始终出现在线上。
        #[test]
        fn detail_serializes_on_pending_view() {
            let view = PendingView {
                interaction_id: "pi-detail".to_owned(),
                kind: PendingKind::Permission,
                anchor_row_id: None,
                tool_call_id: None,
                created_at: None,
                summary: None,
                tool_name: Some("Bash".to_owned()),
                schema_interaction: None,
                sensitive: false,
                auto_resolution: false,
                auto_resolution_state: None,
                questions: Vec::new(),
                options: Vec::new(),
                detail: Some("npm test".to_owned()),
                answerable: false,
                plan_approval: false,
                detail_truncated: false,
            };
            let value = serde_json::to_value(&view).expect("pending 视图应可序列化");
            assert_eq!(value["detail"], "npm test");
            // 三个安全/只读字段必须在 wire 上始终出现（缺省只在**反序列化**旧载荷时生效）。
            assert_eq!(value["answerable"], false);
            assert_eq!(value["planApproval"], false);
            assert_eq!(value["detailTruncated"], false);
        }

        /// 截断真值由同一次投影给出：越界 true、恰好等于上限 false、缺失 false。
        #[test]
        fn bounded_projection_reports_truncation_truth() {
            let long = "命".repeat(MAX_PENDING_DETAIL_CHARS + 1);
            let projected = project_pending_detail_bounded(Some(&Value::from(long.clone())));
            assert!(projected.truncated, "超过上限必须标记截断");
            assert_eq!(
                projected.text.as_deref(),
                project_pending_detail(Some(&Value::from(long))).as_deref(),
                "可见文本仍与既有投影完全一致"
            );

            let exact = "x".repeat(MAX_PENDING_DETAIL_CHARS);
            assert!(!project_pending_detail_bounded(Some(&Value::from(exact))).truncated);

            for absent in [None, Some(&Value::Null), Some(&Value::from(""))] {
                let projected = project_pending_detail_bounded(absent);
                assert_eq!(projected.text, None);
                assert!(!projected.truncated, "无正文绝不标记截断");
            }
        }
    }

    mod policy {
        use super::*;

        /// 合同 `identity.appBuild`（唯一已取证宿主构建）。
        const KNOWN_BUILD: &str = "3.16.2.8769";
        /// 已取证 v4 wire 协议版本。
        const KNOWN_PROTOCOL: u32 = 3;

        fn flags(view: &CapabilityView) -> [(&'static str, &CapabilityFlag); 11] {
            [
                ("send", &view.send),
                ("single_select", &view.single_select),
                ("multi_select", &view.multi_select),
                ("free_text", &view.free_text),
                ("interrupt", &view.interrupt),
                ("approval_reply", &view.approval_reply),
                ("model", &view.model),
                ("thought_level", &view.thought_level),
                ("queue_edit", &view.queue_edit),
                ("queue_now", &view.queue_now),
                ("queue_resume", &view.queue_resume),
            ]
        }

        fn assert_all_closed(view: &CapabilityView) {
            for (name, flag) in flags(view) {
                assert!(!flag.enabled, "{name} 在没有实机证据时不得开闸");
                assert_eq!(
                    flag.reason_code.as_deref(),
                    Some(codes::NEEDS_EVIDENCE),
                    "{name} 必须带冻结原因码"
                );
            }
        }

        #[test]
        fn policy_never_uses_broad_probe_true_as_production_enable() {
            // 已知构建 + 已知协议 + schema/hello 全部识别，仍不得把探针的宽泛 true
            //（contract capabilities.send/userInput/interrupt/model/thoughtLevel）当作开闸。
            let policy = CapabilityPolicy::for_host(KNOWN_BUILD, KNOWN_PROTOCOL, true, true);
            assert_all_closed(&policy);
            assert_eq!(policy, CapabilityPolicy::production_unverified());
            assert_eq!(policy, CapabilityView::default());
            assert!(!policy.single_select.enabled);
            assert!(!policy.interrupt.enabled);
            assert!(!policy.multi_select.enabled);
            assert!(!policy.approval_reply.enabled);
        }

        #[test]
        fn unsupported_protocol_stays_readable_but_control_disabled() {
            // 未知协议：阅读链（SessionView.ready/正文）不受能力矩阵影响，控制面全关。
            let policy = CapabilityPolicy::for_host(KNOWN_BUILD, KNOWN_PROTOCOL + 1, true, true);
            assert_all_closed(&policy);
            assert_eq!(policy, CapabilityView::default());
        }

        #[test]
        fn unknown_schema_or_hello_is_needs_evidence() {
            for (schema_known, hello_known) in [(false, true), (true, false), (false, false)] {
                let policy = CapabilityPolicy::for_host(
                    KNOWN_BUILD,
                    KNOWN_PROTOCOL,
                    schema_known,
                    hello_known,
                );
                assert_all_closed(&policy);
                assert_eq!(policy, CapabilityPolicy::production_unverified());
            }
            // 未知 APP 构建同样只是「缺证据」，不是兼容放行。
            let unknown_build =
                CapabilityPolicy::for_host("9.9.9.9999", KNOWN_PROTOCOL, true, true);
            assert_all_closed(&unknown_build);
        }

        #[test]
        fn verified_fixture_is_test_only_and_not_default() {
            // `verified_fixture` 只在 `#[cfg(test)]` 下存在，生产策略永远不等于它。
            let fixture = CapabilityPolicy::verified_fixture();
            for (name, flag) in flags(&fixture) {
                assert!(flag.enabled, "{name} 在测试夹具里应为开闸");
                assert!(flag.reason_code.is_none(), "{name} 开闸时无原因码");
            }
            assert_ne!(fixture, CapabilityView::default());
            assert_ne!(fixture, CapabilityPolicy::production_unverified());
            assert_ne!(
                fixture,
                CapabilityPolicy::for_host(KNOWN_BUILD, KNOWN_PROTOCOL, true, true)
            );
        }
    }

    mod host_evidence {
        use super::*;

        fn assert_all_closed(view: &CapabilityView) {
            for flag in [
                &view.send,
                &view.single_select,
                &view.multi_select,
                &view.free_text,
                &view.interrupt,
                &view.approval_reply,
                &view.model,
                &view.thought_level,
                &view.queue_edit,
                &view.queue_now,
                &view.queue_resume,
            ] {
                assert!(!flag.enabled, "宿主证据不得开启任何生产能力");
                assert_eq!(flag.reason_code.as_deref(), Some(codes::NEEDS_EVIDENCE));
            }
        }

        #[test]
        fn default_evidence_is_unknown_and_closed() {
            let evidence = HostEvidence::default();
            assert_eq!(evidence.app_build, None);
            assert_eq!(evidence.protocol_version, None);
            assert!(!evidence.schema_known);
            assert!(!evidence.hello_known);
            assert_eq!(evidence.policy(), CapabilityView::default());
            assert_all_closed(&evidence.policy());
        }

        #[test]
        fn policy_delegates_to_for_host_contract() {
            // 已知宿主四要素齐全：仍全关（for_host 语义不变，没有生产能力放行）。
            let evidence = HostEvidence {
                app_build: Some(EVIDENCED_APP_BUILD.to_owned()),
                protocol_version: Some(EVIDENCED_PROTOCOL_VERSION),
                schema_known: true,
                hello_known: true,
                ..Default::default()
            };
            assert_eq!(
                evidence.policy(),
                CapabilityPolicy::for_host(
                    EVIDENCED_APP_BUILD,
                    EVIDENCED_PROTOCOL_VERSION,
                    true,
                    true
                )
            );
            assert_eq!(evidence.policy(), CapabilityPolicy::production_unverified());
            assert_all_closed(&evidence.policy());
        }

        #[test]
        fn missing_runtime_flags_stay_closed() {
            for (schema_known, hello_known, protocol_version) in [
                (true, true, None),
                (true, false, Some(EVIDENCED_PROTOCOL_VERSION)),
                (false, true, Some(EVIDENCED_PROTOCOL_VERSION)),
            ] {
                let evidence = HostEvidence {
                    app_build: Some(EVIDENCED_APP_BUILD.to_owned()),
                    protocol_version,
                    schema_known,
                    hello_known,
                    ..Default::default()
                };
                assert_all_closed(&evidence.policy());
            }
            // 未知 build（读取成功但非取证构建）同样只缺证据，不是兼容放行。
            let unknown_build = HostEvidence {
                app_build: Some("9.9.9.9999".to_owned()),
                protocol_version: Some(EVIDENCED_PROTOCOL_VERSION),
                schema_known: true,
                hello_known: true,
                ..Default::default()
            };
            assert_all_closed(&unknown_build.policy());
        }
    }
}
