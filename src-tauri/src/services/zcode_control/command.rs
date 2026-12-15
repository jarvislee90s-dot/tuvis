//! ZCode 官方桥的写命令派发（生产计划 T3 · Slice B）。
//!
//! 本文件是官方协议**唯一**的会话写出口：HTTP/前端只能提交 [`ControlAction`]，
//! 信封、clientId、commandId、正文签名都在这里生成，手机无法传入任意 wire。
//!
//! # 单次语义（E3 证据：`SendOnceLoop` @ 固定 SHA）
//!
//! - 一个动作在派发前先经 [`ActionStore::reserve`] 落 `reserved` 行（Slice A；
//!   回执一律映射为保守 `unknown`）：同 actionId 同载荷 → 直接返回既有回执，
//!   **零帧**；载荷不同 → `action_payload_conflict`；
//! - 只有 `New` 才构造**恰一个** `sendConversationCommandV4` 帧；无重发计时器、
//!   无第二次 sendText、无 CLI 降级路径；
//! - ACK 窗 20s（[`ACK_TIMEOUT`]）：该窗口**原样交给端口**，由桥的 RPC 待答条目
//!   按同一期限收口并清账（`not_ready`）；本层**不**再外套超时（外层取消会绕过
//!   桥的 pending 清理）。窗内无应答 → `unknown`（写没写出未知），绝不自动重发；
//!   只有桥**确证零写**的绑定/编码拒绝（`stale_generation` / `no_session` /
//!   `payload_too_large`）才给 `send_failed`（`not_ready` 同时覆盖「就绪闸拒写」
//!   与「写后等应答超窗」，不可区分 → 保守 `unknown`）；
//! - 已 `accepted` 不被无关活动/迟到的失败证据降级（`ActionStore::record_result`
//!   的恰好一次 CAS）。
//!
//! # 运行中发送的投递意向（R2 fix round 1）
//!
//! `sendText` 的投递意向在 `payload.requestedDelivery`（官方值域
//! `auto|startNow|queue|guide`）；省略时官方跟随宿主 `state.inputRouting.mode`
//! （R0 §4 `CLI@14762292`）。本层只在**本次动作**的新鲜官方 control 判定「会话在跑」
//! （`primaryTurn` + 非空 `foregroundExecutionId`，见 [`running_primary_turn`]）时
//! 显式携带 `requestedDelivery="queue"`；判据不成立一律不带（交回宿主默认 startNow）。
//! 排队与否仍由宿主 admission 决定：ACK 的 `result.delivery` 是唯一结论，本端
//! 不改全局 followupMode、不发 stop、不建自建队列、绝不把「当前忙」当「已入队」。
//!
//! # 正文纪律
//!
//! [`compose_official_text`] 是本路线**唯一**正文出口：保留真实换行/中文/emoji
//! （绝不走终端注入的 `normalize_newlines`，那会把换行变字面 `\n` 两个字符）；
//! 签名开关单点复用 [`message_signature_enabled_conn`]（设置缺省 off），`/` 开头
//! 不加后缀。审计/日志/错误只含类别与计数，不摘正文。
//!
//! # 问答与 snooze（T4.1 Slice B2 + Fix round 1）
//!
//! `Answer` 走「只读幂等预检 → 宿主授权 → 原值映射 → **写前才预留** →（必要时
//! snooze）→ 恰一帧 `resolveInteraction`」：授权/映射失败零帧、零账本行、零审计。
//! `autoResolution` 在场的卡必须先收到 snooze 的 accepted/duplicate/**noop**
//! ACK（noop = 已暂停的幂等回放）**且**卡仍在宿主集合，否则零 resolve。
//! ACK accepted/duplicate 只算 `accepted`（本地消费，**不等于**宿主撤卡），只有
//! ACK 后 10s 内观察到**精确目标**的 pending 代数前进且该 id 消失才升级
//! `confirmed`。`Snooze` 独立动作只暂停计时，不消费卡（结果无论如何都释放本地
//! 在途）。在途闸只在确证零写（send_failed / snooze 失败）、resolve
//! rejected/noop、或宿主撤卡帧（`PendingBook` 整体替换时缺席）时释放；写后
//! unknown 保留闸（绝不自动重发）。答案正文只穿过 wire 与内存，账本只存指纹。
//!
//! # 打断（T4.2 Slice B + Fix round 2）
//!
//! `Stop` 只停「用户点击时新鲜 control 已观察到的既有前台 turn」：`StopPort::session`
//! 取精确目标视图（**拿不到已确认 control 时最多等 [`INITIAL_CONTROL_TIMEOUT`]
//! 10s**——单一 deadline 从首次轮询起算、每次读只拿剩余期限作硬预算；`not_ready`/
//! `offline` 等瞬时错误与 `ready=false` 的旧投影继续轮询；显式 `[]` 立即按空闲
//! 拒绝；窗尽零 stop `not_ready`）→ [`authorize_stop`]（只认 `primaryTurn`，
//! 子 agent/compact 等即使 id 相等也拒绝）→ **写前重取**并复核 session/generation/id →
//! 写前才预留 → 恰一帧 `type=stop`、`payload={expectedForegroundExecutionId}`
//! （[`AGENT_SEND_COMMAND_METHOD`] + 20s ACK 窗）。**永不**为打断合成 `sendText`，
//! 无第二帧、无重试、无 CLI 降级。ACK accepted/duplicate 只算 `accepted`；noop
//! （`guard.stopTargetChanged`）如实显示未停止；没有 accepted ACK 时即使宿主已清空
//! 目标也停在 `unknown`。只有 ACK 后 [`CONFIRM_TIMEOUT`] 内观察到 control revision
//! 前进**且**目标 id 缺席才升级 `confirmed`（新执行单独出现不算；写前视图没有
//! revision 时不做确认，停在 `accepted`）。已受理后宿主终态观察**轮询到期限**
//! （首个「无证据」不是结论），绝不拿兄弟会话/旧代际确认。同 execution 换
//! actionId 的重复点击不做跨 id 去重：第二帧照发，由宿主守卫幂等回 noop 并如实
//! 显示（已知边界，见 `double_tap_new_action_id_defers_to_host_noop`）。
//!
//! # 审批既有卡（T5 + Fix round 1）
//!
//! `Permission` 走「只读幂等预检 → 能力闸 → 宿主授权 → 原值白名单 → 写前预留 →
//! （autoResolution 在场时 snooze）→ 恰一帧 `resolveInteraction`」：已存储的
//! 同 actionId 动作按重放处理，即使闸后来收回也回既有回执；只有**新**动作在
//! `capabilities.approval_reply` **默认关闭**（[`CapabilityView::default`]）时
//! `needs_evidence` 且零帧零行——一次成功的 `sendText` 绝不推断审批可用。只答
//! `kind=permission` 且 option kind ∈ {`allowOnce`,`deny`} 的卡，optionId 原样回传
//! 本卡原值；`fullAccess` 无论 kind、`allowAlways`/常驻/未知 kind 一律
//! `forbidden_option`。autoResolution 卡与问答同款先 snooze（Ok 且卡仍在宿主集合）
//! 再 resolve。ACK accepted/duplicate 只算 `accepted`，10s 内宿主 pending 代数前进
//! 且 id 消失才 `confirmed`；宿主 ACK 前撤卡 → `unknown`。终态收口与 `Answer`
//! 共用 `finish_resolve`（一套回归用例护两侧）。绝不改会话权限模式、绝不用
//! fullAccess、绝无 sendText 合成或重发。
//!
//! # 模型/思考档位（T6 Slice B + Fix round 1）
//!
//! `Selection` 走「只读幂等预检（同 actionId 同载荷 → 既有回执，先于能力闸/
//! 端口/目录读取，重放不受闸/新鲜度/revision 影响）→ 能力闸（`model`/
//! `thought_level` 默认关闭 → `needs_evidence`，零帧且不读目录）→ **新鲜**只读视图 +
//! 官方 `model-selection.getView()` 目录 → [`build_selection_command`]（CAS 必带
//! `baseRevision`、禁 `baseLogEpoch`）→ **写前才预留**（指纹 = kind + 会话 + 代际 +
//! model/thought；`baseRevision` 是执行态、provider 是服务端派生的会话属性，均不入
//! 身份）→ 恰一帧 `type=switchModelConfig`（20s ACK 窗）」。陈旧 CAS（`status=stale` /
//! `reasonCode=*staleRevision*`）→ `not_ready` 刷新提示，**绝不**自动换新 revision
//! 重发；宿主显式拒绝 → `rejected`。ACK accepted/duplicate 只算 `accepted`，
//! [`SELECTION_CONFIRM_TIMEOUT`] 内观察到 revision 前进**且** provider/model/thought
//! 精确等于目标才 `confirmed`。产品保留用户选择，**绝不**回带恢复原值/原模型的写帧，
//! 也绝无 sendText 或第二帧。
//!
//! # 队列写（W3）
//!
//! 四个官方命令（`deleteQueueItem`/`reorderQueueItem`/`sendQueuedNow`/`setAutoDrain`）
//! 走「只读幂等预检 → **队列专属**能力闸（`queue_edit`/`queue_now`/`queue_resume`，
//! 默认关闭 → `needs_evidence`，**不借 send/approval_reply、不接受验收许可放宽**）→
//! 写前新鲜官方队列（`StopPort::session` 一次只读）→ 按 `queueItemId` 复核
//! （代际/就绪/项存在/`dispatch.state` ∈ `WRITABLE_DISPATCH_STATES`（`queued`/`admitted`；
//! `reserved` 未实机确认，不可写）/
//! `state.availability` 放行）→
//! 写前预留 → 恰一帧」。`QueueResume` 只要求 `queue.known && paused==Some(true)`
//! （items 为空也允许）且只发 `{autoDrain:true}`；`QueueReorder` 只接受显式目标 ID
//! （`null`=移末尾未实机确认）。ACK accepted/duplicate 只算受理，**不宣布删除/重排/恢复
//! 完成**；rejected/failed 如实反馈，stale/无法解释/超窗 → unknown 且不重放。
//! 因缺实机写证据，生产三个槽位恒关闭（见 `capability::key::shipped_state`）。

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::{Map, Value};

use crate::inject::normalize::message_signature_enabled_conn;
use crate::remote::pairing::DeviceStore;
use crate::services::codex_desktop_ipc::types::new_uuid;

use super::action::{action_params, audit_summary, payload_hash, ActionStore, Reservation};
use super::bridge::{BridgeManager, AGENT_CHANNEL};
use super::mode::build_mode_command;
use super::pending::{build_permission_answer, build_plan_approval_answer, build_user_answer};
use super::selection::build_selection_command_for_provider;
use super::types::{
    codes, ActionContext, ActionReceipt, ActionState, ActiveWork, BoundTarget, CapabilitySource,
    CapabilityView, CollaborationMode, CommandPort, ControlAction, HeldQueueChoice, PendingPort,
    PlanApprovalDecision, QueueGuardedCall, SelectionPort, SendAdmission, SendDelivery,
    SessionView, StopPort, StopRequest, WriteEligibility, WriteFact, ZResult, ZcodeError,
    PROTOCOL_CLIENT_ID, WRITABLE_DISPATCH_STATES,
};

/// 官方发送方法名（`zcodeAgent.ts:937`、探针 `SendOnceLoop`）。
pub const AGENT_SEND_COMMAND_METHOD: &str = "sendConversationCommandV4";

/// 信封 `type`（普通文本；`command.ts:95-135` 的 `sendText` 只必带 `text`）。
pub const SEND_TEXT_TYPE: &str = "sendText";

/// sendText 的投递请求值（官方 `delivery.requested` 值域 `auto|startNow|queue|guide`
/// 中的 `queue`；R0 §3 `AO`、§4 `CLI@14762292`）。
///
/// 只在**本次动作**的新鲜视图判定「会话在跑」时随 payload 携带：省略该字段时官方
/// 跟随宿主 `state.inputRouting.mode`，本端不改全局 followupMode，也不自建队列。
pub const REQUESTED_DELIVERY_QUEUE: &str = "queue";

/// 信封 `type`（问答应答；探针 `INTERACTION_COMMAND_TYPES.resolve`，
/// `command.ts:221-234`：payload `{interactionId, answer}`）。
pub const RESOLVE_INTERACTION_TYPE: &str = "resolveInteraction";

/// 信封 `type`（打断；探针 `INTERACTION_COMMAND_TYPES.stop`，
/// `command.ts:161-164`：payload `{expectedForegroundExecutionId}`，守卫 id 必带）。
pub const STOP_TYPE: &str = "stop";

/// 信封 `type`（撤回队列项；R0 §3 命令表 `deleteQueueItem{queueItemId}`）。
pub const DELETE_QUEUE_ITEM_TYPE: &str = "deleteQueueItem";

/// 信封 `type`（重排队列项；R0 §3 命令表
/// `reorderQueueItem{queueItemId,beforeQueueItemId}`，`before` 可为 `null`=末尾）。
pub const REORDER_QUEUE_ITEM_TYPE: &str = "reorderQueueItem";

/// 信封 `type`（让队列项**立即执行**；R0 §3 `sendQueuedNow{queueItemId,…}`）。
///
/// 语义是「立即执行」，**不是**「引导当前回合」（两者是否等价尚无实机证据）。
pub const SEND_QUEUED_NOW_TYPE: &str = "sendQueuedNow";

/// 信封 `type`（暂停/恢复队列自动处理；R0 §3 `setAutoDrain{autoDrain}`）。
pub const SET_AUTO_DRAIN_TYPE: &str = "setAutoDrain";

/// ACK 等待窗（20s，与生产计划一致）：原样交给端口（桥的 RPC 待答条目按它收口
/// 并清账），窗内无应答按保守 `unknown`，绝不重发。
pub const ACK_TIMEOUT: Duration = Duration::from_secs(20);

/// 应答 ACK 后等待宿主撤卡的观察窗（10s，探针 `INTERACTION_TERMINAL_WAIT_MS`）：
/// 只有宿主 pending 代数前进且该 id 消失才升级 `confirmed`，否则停在 `accepted`。
pub const CONFIRM_TIMEOUT: Duration = Duration::from_secs(10);

/// 计划批准后等待计划模式退出的短窗（仅作正向确认；超时/未知不升级 confirmed）。
pub const PLAN_APPROVAL_CONFIRM_TIMEOUT: Duration = Duration::from_secs(3);

/// 模型/档位切换 ACK 后等待**新鲜**选择的观察窗（10s，生产计划 T6）：ACK
/// accepted/duplicate 只算受理，只有 revision 前进且 provider/model/thought 精确
/// 等于目标才升级 `confirmed`，否则停在 `accepted`。
pub const SELECTION_CONFIRM_TIMEOUT: Duration = Duration::from_secs(10);

/// 打断时等待**已确认 control**（`activeWorks` 是数组）到达的有界窗（10s，生产计划
/// T4.2 Step 3）：宿主 control 帧迟到/重订阅窗口内，用户点击最多等到窗前；
/// 超时零 stop、`not_ready`（写没写出不可证 → 上游按保守 `unknown` 收口）。
///
/// 这是**端到端**上界：单一 deadline 从首次轮询起算，单次 `StopPort::session`
/// 读只拿剩余期限作硬预算（生产实现把它分给内部重订阅 RPC，到期 `not_ready`）。
pub const INITIAL_CONTROL_TIMEOUT: Duration = Duration::from_secs(10);

/// 等待已确认 control 的轮询间隔（50ms；有界、不忙等）。
pub const INITIAL_CONTROL_POLL: Duration = Duration::from_millis(50);

/// 单条正文的 UTF-8 字节预算。
///
/// 推导（最坏物理路径）：正文进入消息 JSON 后最坏按 `\u00XX` 转义膨胀 6×
/// （控制字符密集），整条消息随后被 [`super::codec::encode_frame`] Base64 进
/// `dataBase64` 再按 1 MiB 物理信封计量，Base64 再膨胀 4/3 → 合计最坏 8×。
/// 因此预算 = (`MAX_PHYSICAL_FRAME_BYTES` − 8 KiB 固定开销) / 8：**通过本预算的
/// 正文必然能通过编码**（不会出现「预检放行、编码期 `payload_too_large`」）。
/// 超预算在**写帧之前**以 `payload_too_large` 拒绝（零帧零行）。
pub const MAX_TEXT_BYTES: usize =
    (super::codec::MAX_PHYSICAL_FRAME_BYTES.saturating_sub(8_192)) / 8;

/// 生成一次命令 id：rand 128-bit UUIDv4（复用既有 `new_uuid`，不新增依赖）。
pub fn new_command_id() -> String {
    new_uuid()
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn invalid_action() -> ZcodeError {
    ZcodeError::of(codes::INVALID_ACTION)
}

/// 组装官方发送正文（本路线**唯一**正文出口）。
///
/// - 纯空白（含只有换行/制表符）→ `invalid_action`（零帧零行）；
/// - 正文原样保留真实换行/中文/emoji，**不做**终端 `normalize_newlines`；
/// - `signature_on` 且正文不以 `/` 开头 → 追加 ` [mobile <设备花名>]`（花名内的
///   换行折叠为空格，避免伪造消息行；花名为空则不追加）；
/// - 组装后超 [`MAX_TEXT_BYTES`] → `payload_too_large`。
pub fn compose_official_text(device_name: &str, text: &str, signature_on: bool) -> ZResult<String> {
    if text.trim().is_empty() {
        return Err(invalid_action());
    }
    let mut composed = String::with_capacity(text.len() + device_name.len() + 12);
    composed.push_str(text);
    if signature_on && !text.starts_with('/') {
        let folded: String = device_name
            .chars()
            .map(|c| if c == '\r' || c == '\n' { ' ' } else { c })
            .collect();
        let name = folded.trim();
        if !name.is_empty() {
            composed.push_str(" [mobile ");
            composed.push_str(name);
            composed.push(']');
        }
    }
    if composed.len() > MAX_TEXT_BYTES {
        return Err(ZcodeError::of(codes::PAYLOAD_TOO_LARGE));
    }
    Ok(composed)
}

/// 已组装发送的错误阶段：只有明确写前失败才可安全保留待发。
#[derive(Debug, Clone)]
pub(crate) enum PreparedDispatchError {
    BeforeWrite(ZcodeError),
    MayHaveWritten(ZcodeError),
}
impl From<ZcodeError> for PreparedDispatchError {
    fn from(error: ZcodeError) -> Self {
        Self::BeforeWrite(error)
    }
}
pub(crate) type PreparedResult<T> = Result<T, PreparedDispatchError>;

#[derive(Debug, Clone)]
pub(crate) struct PreparedSend(String);
impl PreparedSend {
    pub(crate) fn from_stored(wire_text: String) -> ZResult<Self> {
        if wire_text.trim().is_empty() {
            return Err(invalid_action());
        }
        if wire_text.len() > MAX_TEXT_BYTES {
            return Err(ZcodeError::of(codes::PAYLOAD_TOO_LARGE));
        }
        Ok(Self(wire_text))
    }
    pub(crate) fn wire_text(&self) -> &str {
        &self.0
    }
}
pub(crate) fn freeze_send_text(
    device_name: &str,
    body: &str,
    signature_on: bool,
) -> ZResult<PreparedSend> {
    PreparedSend::from_stored(compose_official_text(device_name, body, signature_on)?)
}

/// stop 唯一可接受的 `ActiveWork.kind`（探针 `interactionBridge.ts` 的
/// `observeStopTarget`：只把 `primaryTurn` 条目当作本轮 turn 的守卫点；前台子
/// agent / compact 等**不是**可停目标，「宁不 stop 不误杀」）。
pub const STOP_TARGET_KIND: &str = "primaryTurn";

/// 该 work 是否是合法的 stop 目标：kind 必须是 [`STOP_TARGET_KIND`] 且带非空
/// `foregroundExecutionId`（探针同款 fail-closed 过滤）。
fn stop_target_id(work: &ActiveWork) -> Option<&str> {
    if work.kind != STOP_TARGET_KIND {
        return None;
    }
    work.foreground_execution_id
        .as_deref()
        .filter(|id| !id.is_empty())
}

/// stop 授权（T4.2 Slice A；**纯函数**，零帧、绝不触发 `sendText`）。
///
/// 打断只允许停止「用户点击时新鲜 control 里**已观察到的既有前台 turn**」：
///
/// - `control = None`（宿主未宣告 `activeWorks` 数组）→ `not_ready`（unknown
///   control；「没看到」绝不等于空闲）；
/// - 显式 `[]` → `stale_pending`（已确认空闲：按钮已过时，零 stop）；
/// - 目标域 = [`STOP_TARGET_KIND`]（`primaryTurn`）且带非空
///   `foregroundExecutionId` 的条目；子 agent / compact / 未知 kind **即使 id
///   精确相等**也拒绝（`stop_target_changed`）——探针 `observeStopTarget` 的
///   fail-closed 规则；
/// - `expected_foreground_execution_id` 必填。缺席（`None`/空串）且可执行目标
///   多于一条 → `target_ambiguous`（绝不随取第一个）；缺席且至多一条 →
///   `invalid_action`（缺少必需的守卫 id）；
/// - 请求 id 必须与某个**可执行目标**的 `foregroundExecutionId` 精确相等，否则
///   `stop_target_changed`（旧按钮/执行已换/非主 turn；宿主守卫会把它当 noop，
///   不能当成功）；
/// - 成功时返回**宿主观察到的原值**，调用方据此填 `expectedForegroundExecutionId`。
pub fn authorize_stop(view: &SessionView, request: &StopRequest) -> ZResult<String> {
    // 未知 control（未宣告 `activeWorks` 数组）：「没看到」不等于空闲，零 stop。
    let Some(control) = view.control.as_ref() else {
        return Err(ZcodeError::of(codes::NOT_READY));
    };
    // 显式 `[]` = 宿主已确认空闲：按钮已过时，零 stop。
    if control.active_works.is_empty() {
        return Err(ZcodeError::of(codes::STALE_PENDING));
    }
    // 目标域：只认 primaryTurn；歧义计数也只数可执行条目（subAgent(None) 等
    // 不能把「唯一主 turn」误判成多目标）。
    let eligible: Vec<&str> = control
        .active_works
        .iter()
        .filter_map(stop_target_id)
        .collect();
    let Some(expected) = request
        .expected_foreground_execution_id
        .as_deref()
        .filter(|id| !id.is_empty())
    else {
        // 守卫 id 必填：多目标缺 id 是歧义（绝不随取第一个）；单目标缺 id 是
        // 缺少必需字段（同样零 stop）。
        return Err(if eligible.len() > 1 {
            ZcodeError::of(codes::TARGET_AMBIGUOUS)
        } else {
            invalid_action()
        });
    };
    // 只接受与某个**可执行目标**精确相等的请求（旧按钮/执行已换/非主 turn →
    // stop_target_changed；宿主守卫会 noop，不能当成功）。
    if !eligible.contains(&expected) {
        return Err(ZcodeError::of(codes::STOP_TARGET_CHANGED));
    }
    Ok(expected.to_owned())
}

/// 命令层 stop 授权：先复核端口返回的视图确属**精确目标**，再走 [`authorize_stop`]。
///
/// 视图不是目标会话/已换代/投影不新鲜（`ready=false`）一律零 stop——「读到的
/// control 不新鲜」绝不等于「control 里没有目标」，也绝不拿兄弟会话视图授权。
fn authorize_stop_on(
    view: &SessionView,
    target: &BoundTarget,
    request: &StopRequest,
) -> ZResult<String> {
    if view.session_id != target.session_id {
        return Err(ZcodeError::of(codes::NO_SESSION));
    }
    if view.generation != target.bridge_generation() {
        return Err(ZcodeError::of(codes::STALE_GENERATION));
    }
    if !view.ready {
        return Err(ZcodeError::of(codes::NOT_READY));
    }
    authorize_stop(view, request)
}

/// 「会话在跑」的**官方判据**（send 的投递语义；纯函数，零帧）。
///
/// 判据只取官方 `control` 的字段（R0 §3/§4）：
/// - 视图必须是**精确目标**（`sessionId` + 本代际绑定）且 `ready=true`——缺口/
///   未就绪的旧投影不作数；
/// - `control` 必须是宿主已宣告的（`activeWorks` 是数组），且其中存在
///   `primaryTurn` + 非空 `foregroundExecutionId`（与 stop 守卫同一 fail-closed
///   判据 [`stop_target_id`]）；显式空数组、子 agent、compact、缺 id 都不算在跑。
///
/// 这条判据**只看**宿主已下发的状态，绝不用本地忙态/上一条 send 的推测。
fn running_primary_turn(view: &SessionView, target: &BoundTarget) -> bool {
    if view.session_id != target.session_id
        || view.generation != target.bridge_generation()
        || !view.ready
    {
        return false;
    }
    view.control.as_ref().is_some_and(|control| {
        control
            .active_works
            .iter()
            .any(|work| stop_target_id(work).is_some())
    })
}

/// 发送前对 `inputRouting.mode="choice"` 的旧队列处置做**新鲜状态**校验（F3）。
///
/// 规则（只认精确目标 + 本代 + `ready=true` 的现读视图）：
/// - `choice` 且 `queue.items` 非空 → 必须携带 `held_queue`，否则拒绝（`invalid_action`，
///   手机应刷新后重新选择）；
/// - 携带了 `held_queue` → `expectedQueueItemIds` 必须与新鲜官方队列的**完整 ID 列表
///   与顺序**逐项相等（CAS）；不等即拒绝，**绝不**悄悄清空或重试。冻结码里没有单独的
///   `stale`，这里复用 `invalid_action`（文案「该操作在当前状态下无效，请刷新后重试」），
///   不新造错误码；
/// - 缺失新鲜视图（未装配/读失败/未就绪）时：没带 `held_queue` → 交回宿主默认（保持
///   旧行为）；带了 → 无法验 CAS，按 `not_ready` 拒绝（绝不盲发）。
fn resolve_held_queue(
    choice: Option<&HeldQueueChoice>,
    fresh: Option<&SessionView>,
    target: &BoundTarget,
) -> ZResult<Option<HeldQueueChoice>> {
    let fresh = fresh.filter(|view| {
        view.session_id == target.session_id
            && view.generation == target.bridge_generation()
            && view.ready
    });
    // R04（C01-A2）：普通发送要求新鲜视图的队列投影**自相矛盾时**拒绝。
    //
    // 旧实现只看 `input_routing.mode == "choice" && !items.is_empty()`，于是：
    // - `queue.known == false`（投影未解析/宿主未宣告）被当成「没有要处置的项」；
    // - 丢条投影被当成完整队列。
    // 但「宿主从不宣告 queue」的旧语义必须保留（空闲直发），故判据用
    // `projection_consistent()`：它只在 `known` 且条目序列残损时拒绝，
    // 不会把 `known=false` 的旧宿主一并打死。
    //
    // 需要「处置决定」的场景（choice + 非空）另由下面的 `requires_choice` 承接，
    // 那里对 `known=false` 仍按既有语义（`None` 路由 → invalid_action）。
    if let Some(view) = fresh {
        if !view.queue.projection_consistent() {
            return Err(ZcodeError::of(codes::NOT_READY));
        }
    }
    let requires_choice = fresh.is_some_and(|view| {
        view.input_routing
            .as_ref()
            .is_some_and(|routing| routing.mode == "choice")
            && !view.queue.items.is_empty()
    });
    let Some(choice) = choice else {
        return if requires_choice {
            Err(invalid_action())
        } else {
            Ok(None)
        };
    };
    // 已显式选择处置：必须有可验证的新鲜官方状态，且当前确实处于 choice + 非空队列。
    let Some(view) = fresh else {
        return Err(ZcodeError::of(codes::NOT_READY));
    };
    // R04（C01-A2）：处置比对的**依据**必须是自洽投影。
    // 旧实现直接拿 `view.queue.items` 比 ID——丢条/重复 ID 的残缺投影会被当成
    // 完整队列，与「同一份残缺投影自证一致」的插队路径同根。
    // 这里放在 `fresh` 已确认之后（保留「无新鲜视图 = not_ready」的既有契约），
    // 命中残损投影时同样按 not_ready 拒绝：这是「无法核对」而非「请求不合法」。
    if !view.queue.projection_consistent() {
        return Err(ZcodeError::of(codes::NOT_READY));
    }
    if !requires_choice {
        return Err(invalid_action());
    }
    let official: Vec<&str> = view
        .queue
        .items
        .iter()
        .map(|item| item.input_id.as_str())
        .collect();
    let matches = choice.expected_queue_item_ids.len() == official.len()
        && choice
            .expected_queue_item_ids
            .iter()
            .map(String::as_str)
            .eq(official);
    if !matches {
        return Err(invalid_action());
    }
    Ok(Some(choice.clone()))
}

/// ACK 分类（官方 `CommandAck`：`status` ∈ accepted/duplicate/rejected/noop）。
///
/// 只认显式状态：无法解释的应答既不当受理也不谎称拒绝，按保守 `unknown`。
fn classify_ack(ack: &Value) -> (ActionState, Option<String>) {
    match ack.get("status").and_then(Value::as_str) {
        Some("accepted") | Some("duplicate") => (ActionState::Accepted, None),
        Some("noop") => (ActionState::Noop, None),
        Some("rejected") => (ActionState::Rejected, None),
        _ => (ActionState::Unknown, Some(codes::UNKNOWN.to_owned())),
    }
}

impl SendDelivery {
    /// 官方枚举原值（白名单；未知值不映射）。
    fn from_wire(value: &str) -> Option<Self> {
        match value {
            "startNow" => Some(Self::StartNow),
            "queue" => Some(Self::Queue),
            "guide" => Some(Self::Guide),
            _ => None,
        }
    }
}

/// 发送专用 ACK 分类（F2）：只有**完整四元组**才算受理。
///
/// `status ∈ accepted|duplicate` 且同时满足：
/// - `result.type == "inputAccepted"`；
/// - `result.inputId == sent_command_id`（对应本次出站 `commandId`）；
/// - `result.delivery ∈ startNow|queue|guide`。
///
/// 任一缺失/不符 → `unknown`（冻结码 [`codes::UNKNOWN`]）：`status=accepted` 但没有
/// 受理对象/投递结论的 ACK **绝不能**让手机清草稿。非 accepted/duplicate 状态回退
/// 通用 [`classify_ack`]（rejected/noop/其它），绝不误认成功。
fn classify_send_ack(
    ack: &Value,
    sent_command_id: &str,
) -> (ActionState, Option<String>, Option<SendDelivery>) {
    let status = ack.get("status").and_then(Value::as_str);
    if matches!(status, Some("accepted") | Some("duplicate")) {
        let result = ack.get("result");
        let same_id = result
            .and_then(|value| value.get("inputId"))
            .and_then(Value::as_str)
            == Some(sent_command_id);
        let correct_type = result
            .and_then(|value| value.get("type"))
            .and_then(Value::as_str)
            == Some("inputAccepted");
        let delivery = result
            .and_then(|value| value.get("delivery"))
            .and_then(Value::as_str)
            .and_then(SendDelivery::from_wire);
        if correct_type && same_id && delivery.is_some() {
            return (ActionState::Accepted, None, delivery);
        }
        return (ActionState::Unknown, Some(codes::UNKNOWN.to_owned()), None);
    }
    let (state, reason) = classify_ack(ack);
    (state, reason, None)
}

/// 队列写命令的 ACK 分类（**复用** [`classify_ack`]，只补一个官方状态语义）。
///
/// 官方 `CommandAck.status` 全值域是 `accepted|rejected|stale|duplicate|noop|failed`
/// （R0 §4）。通用 `classify_ack` 把 `failed` 归 `unknown`（对 send 是保守正确的）；
/// 队列写需要区分「宿主确证失败」与「结果未知」：`failed` 是命令失败的确证，按
/// `rejected` 收口（手机可刷新后由用户重新发起），`stale`/其它仍按 `unknown`。
///
/// `accepted`/`duplicate` 只表示**已受理/确认中**：本函数不据此宣布删除/重排/恢复
/// 已完成（因果终态只能由后续新鲜队列帧佐证，本批不做乐观更新）。
fn classify_queue_ack(ack: &Value) -> (ActionState, Option<String>) {
    if ack.get("status").and_then(Value::as_str) == Some("failed") {
        return (ActionState::Rejected, None);
    }
    classify_ack(ack)
}

/// 队列写动作对应的**队列专属**能力槽位（绝不借 `send`/`approval_reply`）。
///
/// 只回答「能力矩阵是否放行」；候选档（`reason_code="interface_matched"`）同样
/// 返回 true——它是**必要而非充分**条件，运行时资格见 [`queue_write_payload`]。
fn queue_capability_open(capabilities: &CapabilityView, action: &ControlAction) -> bool {
    match action {
        ControlAction::QueueDelete { .. } | ControlAction::QueueReorder { .. } => {
            capabilities.queue_edit_enabled()
        }
        ControlAction::QueueNow { .. } => capabilities.queue_now_enabled(),
        ControlAction::QueueResume { .. } => capabilities.queue_resume_enabled(),
        _ => false,
    }
}

/// 队列写动作对应的官方信封 `type`（命令表键名）。
fn queue_command_type(action: &ControlAction) -> Option<&'static str> {
    match action {
        ControlAction::QueueDelete { .. } => Some(DELETE_QUEUE_ITEM_TYPE),
        ControlAction::QueueReorder { .. } => Some(REORDER_QUEUE_ITEM_TYPE),
        ControlAction::QueueNow { .. } => Some(SEND_QUEUED_NOW_TYPE),
        ControlAction::QueueResume { .. } => Some(SET_AUTO_DRAIN_TYPE),
        _ => None,
    }
}

/// 统一队列命令信封（`commandId/clientId/sessionId/type/payload/issuedAt`）。
///
/// 与 send/stop/resolve 同一条管线：走 [`CommandPort::call`]（生产 =
/// `BridgeManager` 的 `sendConversationCommandV4`），**不新开通道**、不自行外套超时。
fn make_queue_envelope(target: &BoundTarget, command_type: &str, payload: Value) -> Value {
    serde_json::json!({
        "commandId": new_command_id(),
        // 协议身份与握手同源；device_id 不进协议信封（官方校验握手身份）。
        "clientId": PROTOCOL_CLIENT_ID,
        "sessionId": target.session_id,
        "type": command_type,
        "payload": payload,
        "issuedAt": now_ms(),
    })
}

/// 官方 `state.availability.queueEdit.allowed == true`（未知/收回一律拒绝）。
fn require_queue_edit_allowed(view: &SessionView) -> ZResult<()> {
    if view.queue.availability.known && view.queue.availability.queue_edit_allowed {
        return Ok(());
    }
    // 冻结码：当前状态下该操作无效（宿主没放行），手机刷新后由用户重新决定。
    Err(invalid_action())
}

/// 官方 `state.availability.sendQueuedNow.allowed == true`（未知/收回一律拒绝）。
fn require_queue_now_allowed(view: &SessionView) -> ZResult<()> {
    if view.queue.availability.known && view.queue.availability.send_queued_now_allowed {
        return Ok(());
    }
    Err(invalid_action())
}

/// 在**新鲜**队列里按官方 `queueItemId` 定位可写项。
///
/// - 队列未宣告（`known=false`）→ `not_ready`（不可判定，刷新后重试）；
/// - 项不存在 → `invalid_action`（已消费/已变化，绝不按位置猜目标）；
/// - `dispatch.state` 不在 [`WRITABLE_DISPATCH_STATES`]（当前为 `queued`/`admitted`；
///   `reserved` 尚未通过 W0 实机门）里（`reserved`/`promoting`/`drained`/未知/缺字段）
///   → `invalid_action`，不冒险与宿主派发竞态。
///
/// 白名单与前端 `src/mobile/ZcodeQueuePanel.tsx` 的 `WRITABLE_DISPATCH_STATES` 是
/// **同一个集合**（见 [`WRITABLE_DISPATCH_STATES`] 的注释）：两端漂移就会出现
/// 「手机端按钮可点、服务端拒收」。
fn require_writable_queue_item(view: &SessionView, queue_item_id: &str) -> ZResult<()> {
    if !view.queue.known {
        return Err(ZcodeError::of(codes::NOT_READY));
    }
    let Some(item) = view
        .queue
        .items
        .iter()
        .find(|item| item.input_id == queue_item_id)
    else {
        return Err(invalid_action());
    };
    let writable = item
        .dispatch_state
        .as_deref()
        .is_some_and(|state| WRITABLE_DISPATCH_STATES.contains(&state));
    if !writable {
        return Err(invalid_action());
    }
    Ok(())
}

/// 队列写动作的写前校验 + 官方 payload 构造（**纯函数**：零帧、零 I/O、零日志）。
///
/// 校验顺序（任一不过即 fail closed，返回既有冻结码，不新造码）：
/// 1. 视图必须是精确目标（会话 id + 本代际）且 `ready=true`；
/// 2. 撤回/重排/立即执行：队列已宣告 + 目标项存在 + `dispatch.state` ∈
///    [`WRITABLE_DISPATCH_STATES`]（当前为 `queued`/`admitted`；`reserved` 未实机确认）
///    + 官方 availability 明确放行；
/// 3. 重排：`beforeQueueItemId` 必须是新鲜队列里**另一个**已存在项——`null`
///    （官方语义「移到末尾」）未经实机确认，本批一律拒绝；
/// 4. 恢复：只要求 `queue.known && paused==Some(true)`，**items 为空也允许**
///    （官方暂停是容器级状态），且只发 `autoDrain:true`。
fn queue_write_payload(
    view: &SessionView,
    target: &BoundTarget,
    action: &ControlAction,
) -> ZResult<Value> {
    if view.session_id != target.session_id {
        return Err(ZcodeError::of(codes::NO_SESSION));
    }
    if view.generation != target.bridge_generation() {
        return Err(ZcodeError::of(codes::STALE_GENERATION));
    }
    if !view.ready {
        return Err(ZcodeError::of(codes::NOT_READY));
    }
    // **C01 / R04-A2**：队列项的撤回/重排/立即执行与恢复都按 `queue.items` 定位目标。
    // 投影有未解析条目时，手机看到的队列比宿主少几条——此时的「目标项存在」
    // 与「项序号」都不能作为写依据（同一条目可能已被丢弃或位置已变）。
    // 统一在任何队列写帧之前按 not_ready 拒绝：这是「无法核对」，不是「请求不合法」。
    if !view.queue.projection_consistent() {
        return Err(ZcodeError::of(codes::NOT_READY));
    }
    match action {
        ControlAction::QueueDelete { queue_item_id, .. } => {
            require_writable_queue_item(view, queue_item_id)?;
            require_queue_edit_allowed(view)?;
            Ok(serde_json::json!({ "queueItemId": queue_item_id }))
        }
        ControlAction::QueueReorder {
            queue_item_id,
            before_queue_item_id,
            ..
        } => {
            require_writable_queue_item(view, queue_item_id)?;
            require_queue_edit_allowed(view)?;
            // `null` = 「移到末尾」：官方字段允许 null，但本环境没有实机证据证明
            // 该语义，绝不猜——只接受显式目标 ID（W4 菜单因此只做上移/下移/最前）。
            let Some(before) = before_queue_item_id.as_deref() else {
                return Err(invalid_action());
            };
            if before == queue_item_id {
                return Err(invalid_action());
            }
            if !view.queue.items.iter().any(|item| item.input_id == before) {
                return Err(invalid_action());
            }
            Ok(serde_json::json!({
                "queueItemId": queue_item_id,
                "beforeQueueItemId": before,
            }))
        }
        ControlAction::QueueNow { queue_item_id, .. } => {
            require_writable_queue_item(view, queue_item_id)?;
            require_queue_now_allowed(view)?;
            Ok(serde_json::json!({ "queueItemId": queue_item_id }))
        }
        ControlAction::QueueResume { .. } => {
            if !view.queue.known {
                return Err(ZcodeError::of(codes::NOT_READY));
            }
            if view.queue.paused != Some(true) {
                return Err(invalid_action());
            }
            // 只解除暂停：不重启被打断的回合、不重发任何队列项。
            Ok(serde_json::json!({ "autoDrain": true }))
        }
        _ => Err(invalid_action()),
    }
}

/// `switchModelConfig` 的 ACK 分类（官方 `CommandAck.status`；B4 源码口径）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SelectionAck {
    /// accepted/duplicate：只表示已受理（不等于已生效）。
    Accepted,
    /// CAS 陈旧（`status=stale` 或 `reasonCode` 含 `staleRevision`）：刷新后由用户重试。
    Stale,
    /// 宿主显式拒绝/失败（`rejected`/`failed`）。
    Rejected,
    /// 宿主 noop（如守卫不匹配；不是成功）。
    Noop,
    /// 无法解释的应答：保守未知。
    Unknown,
}

/// `switchModelConfig` ACK 分类：陈旧 CAS 必须先于通用 rejected 识别（B4：CAS
/// `stale` + `proto.staleRevision` 应带 `revisionAtDecision` 由调用方刷新重试）。
fn classify_selection_ack(ack: &Value) -> SelectionAck {
    let status = ack.get("status").and_then(Value::as_str).unwrap_or("");
    let stale_reason = ack
        .get("reasonCode")
        .and_then(Value::as_str)
        .is_some_and(|reason| reason.to_ascii_lowercase().contains("stalerevision"));
    if status == "stale" || stale_reason {
        return SelectionAck::Stale;
    }
    match status {
        "accepted" | "duplicate" => SelectionAck::Accepted,
        "rejected" | "failed" => SelectionAck::Rejected,
        "noop" => SelectionAck::Noop,
        _ => SelectionAck::Unknown,
    }
}

/// 端口错误分类。
///
/// 只有桥**保证零写**的失败（写前绑定/编码拒绝）才是 `send_failed`；
/// `offline`/`not_ready`/`unknown` 可能发生在写帧之后（断网、ACK 超窗、宿主
/// PromiseError），一律按保守 `unknown`——绝不让手机误以为「确定没发出」而重发。
fn classify_port_error(error: &ZcodeError) -> (ActionState, Option<String>) {
    let state = match error.code.as_str() {
        codes::STALE_GENERATION | codes::NO_SESSION | codes::PAYLOAD_TOO_LARGE => {
            ActionState::SendFailed
        }
        _ => ActionState::Unknown,
    };
    (state, Some(error.code.clone()))
}

/// 等待已确认 control 时**可继续轮询**的瞬时读错误。
///
/// 桥在缺口/重订阅窗口内会先 `resync`，而 `resync` 在「订阅成功但快照尚未到」
/// 时返回 `not_ready`，桥暂断时返回 `offline`——两者都不是「没有目标」的结论，
/// 只有窗尽才是。其余错误（`no_session`/`stale_generation`/协议不符等）立即
/// 中止：目标本身已不可信，绝不空转到窗尽。
fn is_transient_stop_read_error(error: &ZcodeError) -> bool {
    matches!(error.code.as_str(), codes::NOT_READY | codes::OFFLINE)
}

/// 一次写动作的派发器（生产：`BridgeManager` + 全局库；测试：fake 端口 + 内存库）。
pub struct CommandSender {
    bridge: Arc<dyn CommandPort>,
    actions: ActionStore,
    store: DeviceStore,
    ack_timeout: Duration,
    /// pending 授权 / snooze / 宿主终态端口：`Answer`/`Snooze`/`Permission` 必需，
    /// 生产接线在 T7.1。
    pending: Option<Arc<dyn PendingPort>>,
    /// stop 授权 / 宿主停止终态端口：`Stop` 必需，生产接线在 T7.1
    /// （`Arc<BridgeManager>`）；未装配时 Stop 一律 `not_ready`（零帧零行）。
    stop: Option<Arc<dyn StopPort>>,
    /// 模型目录 / 选择生效端口：`Selection` 必需，生产接线在 T7.1
    /// （`Arc<BridgeManager>`）；未装配时 Selection 一律 `not_ready`（零帧零行）。
    selection: Option<Arc<dyn SelectionPort>>,
    /// 宿主撤卡观察窗（测试注入短窗；生产 [`CONFIRM_TIMEOUT`]）。
    confirm_timeout: Duration,
    /// 选择生效观察窗（测试注入短窗；生产 [`SELECTION_CONFIRM_TIMEOUT`]）。
    selection_confirm_timeout: Duration,
    /// 未知 control 的有界等待窗（测试注入短窗；生产 [`INITIAL_CONTROL_TIMEOUT`]）。
    initial_control_timeout: Duration,
    /// 未知 control 的轮询间隔（生产 [`INITIAL_CONTROL_POLL`]）。
    initial_control_poll: Duration,
    /// 能力矩阵的**现算源**（T11：会话矩阵与执行闸共用同一个来源）。
    ///
    /// 生产由 Hub 注入 capability resolver 现算源（宿主证据 + DB 能力账本，与会话
    /// 矩阵同一实例）；每次闸门判定现取，不做写时快照——宿主证据/验收许可翻转后，
    /// 下一次动作立即按新矩阵执行。默认 = [`CapabilityView::default`]（审批应答
    /// 关闭，零帧）。
    ///
    /// **粒度注意**：这是 **sender 级**装配，会话级 DTO 在 `SessionView.capabilities`；
    /// 生产必须传同一个 source，避免「手机显示可点、后端 needs_evidence」。
    capability_source: CapabilitySource,
}

impl CommandSender {
    /// 生产构造：ACK 窗取 [`ACK_TIMEOUT`]；尚未接 pending 端口（T7.1 用
    /// [`Self::with_pending`] 装配，未装配时 Answer/Snooze 一律 `not_ready`）。
    pub fn new(bridge: Arc<dyn CommandPort>, store: DeviceStore) -> Self {
        Self::with_timeout(bridge, store, ACK_TIMEOUT)
    }

    /// 注入 ACK 窗（测试专用：20s 用例不真等 20s）。
    pub(crate) fn with_timeout(
        bridge: Arc<dyn CommandPort>,
        store: DeviceStore,
        ack_timeout: Duration,
    ) -> Self {
        Self {
            bridge,
            actions: ActionStore::new(store.clone()),
            store,
            ack_timeout,
            pending: None,
            stop: None,
            selection: None,
            confirm_timeout: CONFIRM_TIMEOUT,
            selection_confirm_timeout: SELECTION_CONFIRM_TIMEOUT,
            initial_control_timeout: INITIAL_CONTROL_TIMEOUT,
            initial_control_poll: INITIAL_CONTROL_POLL,
            capability_source: Arc::new(CapabilityView::default),
        }
    }

    /// 装配**静态**能力矩阵（测试/固定夹具用；生产走 [`Self::with_capability_source`]）。
    ///
    /// 默认矩阵 = [`CapabilityView::default`]（审批应答关闭），调用方**不得**因
    /// 某次发送成功就推断审批可用——证据面由 T8.2 单独发放。
    pub fn with_capabilities(mut self, capabilities: CapabilityView) -> Self {
        self.capability_source = Arc::new(move || capabilities.clone());
        self
    }

    /// 装配能力矩阵的**现算源**（生产：与会话能力矩阵同一个 source）。
    pub fn with_capability_source(mut self, capability_source: CapabilitySource) -> Self {
        self.capability_source = capability_source;
        self
    }

    /// 现算当前能力矩阵（每次闸门判定调用；不做缓存）。
    fn current_capabilities(&self) -> CapabilityView {
        (self.capability_source)()
    }

    /// 装配 pending 授权 / snooze / 宿主终态端口（生产 = `BridgeManager`，T7.1 接线）。
    pub fn with_pending(mut self, pending: Arc<dyn PendingPort>) -> Self {
        self.pending = Some(pending);
        self
    }

    /// 装配 stop 授权 / 宿主停止终态端口（生产 = `BridgeManager`，T7.1 接线）。
    pub fn with_stop(mut self, stop: Arc<dyn StopPort>) -> Self {
        self.stop = Some(stop);
        self
    }

    /// 装配模型目录 / 选择生效端口（生产 = `BridgeManager`，T7.1 接线）。
    pub fn with_selection(mut self, selection: Arc<dyn SelectionPort>) -> Self {
        self.selection = Some(selection);
        self
    }

    /// 注入选择生效观察窗（测试专用：10s 用例不真等 10s）。
    #[cfg(test)]
    pub(crate) fn with_selection_confirm_timeout(mut self, timeout: Duration) -> Self {
        self.selection_confirm_timeout = timeout;
        self
    }

    /// 注入宿主撤卡观察窗（测试专用：10s 用例不真等 10s）。
    #[cfg(test)]
    pub(crate) fn with_confirm_timeout(mut self, confirm_timeout: Duration) -> Self {
        self.confirm_timeout = confirm_timeout;
        self
    }

    /// 注入未知 control 的等待窗与轮询间隔（**仅库内单元测试**）。
    ///
    /// 不进入 release 公开面：集成测试用 tokio 虚拟时钟跑**生产**窗
    /// （`start_paused`），无需跨 crate 的测试注入入口。
    #[cfg(test)]
    pub(crate) fn with_initial_control_wait(mut self, timeout: Duration, poll: Duration) -> Self {
        self.initial_control_timeout = timeout;
        self.initial_control_poll = poll;
        self
    }

    /// 执行一次控制动作。
    ///
    /// 已接入 `Send`/`Answer`/`Snooze`/`Stop`/`Permission`/`Selection` 与四个
    /// `Queue*` 动作；其余变体一律 `invalid_action` 且零帧零行。
    /// Answer/Snooze/Stop/Permission/Selection/Queue* 在未装配对应端口时一律
    /// `not_ready`（零帧零行，生产接线在 T7.1）；`Permission`/`Selection` 与三个
    /// 队列槽位各受能力闸（默认关闭 → `needs_evidence`）。
    pub async fn execute(
        &self,
        ctx: &ActionContext,
        target: &BoundTarget,
        action: &ControlAction,
    ) -> ZResult<ActionReceipt> {
        self.execute_with_permits(ctx, target, action, &[]).await
    }

    /// 带**验收许可**的执行入口（T8.2 仅 debug 证据构建调用）。
    ///
    /// `permits` 只含 Hub 已按会话/代际/能力原子消费过的能力名（普通构建恒为空）。
    /// 它只放宽本派发器的**能力闸**一项（`approval_reply` / `model` / `thought_level`）；
    /// 目标、pending 授权、`fullAccess`/常驻 option、stop kind 等守卫全部原样执行。
    pub(crate) async fn execute_with_permits(
        &self,
        ctx: &ActionContext,
        target: &BoundTarget,
        action: &ControlAction,
        permits: &[&str],
    ) -> ZResult<ActionReceipt> {
        self.check_action(ctx, target, action)?;
        match action {
            ControlAction::Send { .. } => self.execute_send(ctx, target, action).await,
            ControlAction::Answer { .. } => self.execute_answer(ctx, target, action).await,
            ControlAction::Snooze { .. } => self.execute_snooze(ctx, target, action).await,
            ControlAction::Stop { .. } => self.execute_stop(ctx, target, action).await,
            ControlAction::Permission { .. } => {
                self.execute_permission(ctx, target, action, permits).await
            }
            ControlAction::PlanApproval { .. } => {
                self.execute_plan_approval(ctx, target, action, permits)
                    .await
            }
            ControlAction::Selection { .. } => {
                self.execute_selection(ctx, target, action, permits).await
            }
            ControlAction::Mode { .. } => self.execute_mode(ctx, target, action, permits).await,
            // 队列写：能力闸在 `execute_queue_write` 内按**队列专属槽位**判定，
            // T8.2 验收许可不放宽它们（`permits` 与队列写无关）。
            ControlAction::QueueDelete { .. } => {
                self.execute_queue_delete(ctx, target, action).await
            }
            ControlAction::QueueReorder { .. } => {
                self.execute_queue_reorder(ctx, target, action).await
            }
            ControlAction::QueueNow { .. } => self.execute_queue_now(ctx, target, action).await,
            ControlAction::QueueResume { .. } => {
                self.execute_queue_resume(ctx, target, action).await
            }
        }
    }

    /// 本动作在**宿主卡语义**下需要的全部能力名（只读，不消费许可、不改状态）。
    ///
    /// 静态动作直接给出固定集合；`Answer`/`Snooze` 必须经 [`PendingPort`] 读取精确
    /// 目标上的宿主 pending 卡题型（未装配端口 / 卡不可读 → `not_ready`）。Hub 用它
    /// 在执行前逐项过能力闸；客户端 `selectedValues` 的数量**不**参与判定。
    pub(crate) async fn required_capabilities(
        &self,
        target: &BoundTarget,
        action: &ControlAction,
    ) -> ZResult<Vec<&'static str>> {
        match action {
            ControlAction::Send { .. } => Ok(vec!["send"]),
            ControlAction::Stop { .. } => Ok(vec!["interrupt"]),
            ControlAction::Permission { .. } => Ok(vec!["approval_reply"]),
            ControlAction::PlanApproval { decision, .. } => match decision {
                PlanApprovalDecision::Approve => Ok(vec!["single_select"]),
                PlanApprovalDecision::Feedback => Ok(vec!["single_select", "free_text"]),
            },
            ControlAction::Selection { .. } => Ok(vec!["model", "thought_level"]),
            ControlAction::Mode { .. } => Ok(vec!["mode"]),
            // 队列写：每次只要求**一个**队列专属槽位（`queue_edit` 同时覆盖撤回与
            // 重排）。它绝不复用 `send`/`approval_reply` 的授权。
            ControlAction::QueueDelete { .. } | ControlAction::QueueReorder { .. } => {
                Ok(vec!["queue_edit"])
            }
            ControlAction::QueueNow { .. } => Ok(vec!["queue_now"]),
            ControlAction::QueueResume { .. } => Ok(vec!["queue_resume"]),
            ControlAction::Answer { interaction_id, .. }
            | ControlAction::Snooze { interaction_id, .. } => {
                let Some(pending) = self.pending.as_ref() else {
                    return Err(ZcodeError::of(codes::NOT_READY));
                };
                pending.required_capabilities(target, interaction_id).await
            }
        }
    }

    /// 动作身份校验（所有变体共用）：空 actionId 会成为全局幂等键，必须拒绝。
    fn check_action(
        &self,
        ctx: &ActionContext,
        target: &BoundTarget,
        action: &ControlAction,
    ) -> ZResult<()> {
        if ctx.action_id.trim().is_empty() {
            // 空 actionId 会成为全局幂等键（第一个空 id 动作占位，后续一律冲突）。
            return Err(invalid_action());
        }
        if action.session_id() != target.session_id {
            return Err(invalid_action());
        }
        if action.generation() != target.generation {
            return Err(ZcodeError::of(codes::STALE_GENERATION));
        }
        Ok(())
    }

    /// 普通文本发送。
    async fn execute_send(
        &self,
        ctx: &ActionContext,
        target: &BoundTarget,
        action: &ControlAction,
    ) -> ZResult<ActionReceipt> {
        let ControlAction::Send {
            text, held_queue, ..
        } = action
        else {
            return Err(invalid_action());
        };
        // 正文出口（含空白/预算校验）：校验失败零帧零行，不去碰账本。
        let signature_on = self.store.with(message_signature_enabled_conn);
        let composed = compose_official_text(&ctx.device_name, text, signature_on)?;

        // 幂等指纹只取原始动作参数（不含签名产物）：签名开关变化不改变同一
        // actionId 的语义身份，也绝不因此产生第二次写出。
        let params = action_params(action);
        let hash = payload_hash(
            action.kind(),
            &target.session_id,
            target.generation,
            &params,
        )?;
        // 只读幂等预检（零帧零写）：重放直接回既有回执，**不**重读宿主视图，也不因
        // 当前队列/路由变化把「做过」误报成「没做过」。
        if let Some(existing) = self
            .actions
            .existing_receipt(ctx, target, action.kind(), &hash)?
        {
            return Ok(existing);
        }

        // 官方写前现读**一次**新鲜视图：同时服务「运行中投递意向」与「choice 队列
        // 处置」。读失败/未就绪一律不猜（见 [`resolve_held_queue`]）。
        let fresh = self.fresh_session_view(target).await;
        let held_queue = resolve_held_queue(held_queue.as_ref(), fresh.as_ref(), target)?;
        let queue_delivery = fresh
            .as_ref()
            .is_some_and(|view| running_primary_turn(view, target));

        // 审计摘要只含类别 + 字数（answer/permission 为答案/选项数），不含正文。
        let summary = audit_summary(action.kind(), &params);
        match self
            .actions
            .reserve_with_kind(ctx, target, action.kind(), &hash, &summary)?
        {
            Reservation::Existing(receipt) => return Ok(receipt),
            Reservation::New => {}
        }

        let receipt = self
            .dispatch_send(
                ctx,
                target,
                composed,
                queue_delivery,
                false,
                held_queue.as_ref(),
                None,
                false,
                None,
            )
            .await
            .inspect_err(|error| {
                // 直发同样已在 reserve_with_kind 建立原动作行。确证零帧必须按原 ID
                // 持久收口；可能已写则继续保留 reserved/unknown，绝不释放重投。
                if let PreparedDispatchError::BeforeWrite(cause) = &error {
                    let receipt = ActionReceipt {
                        action_id: ctx.action_id.clone(),
                        session_id: target.session_id.clone(),
                        generation: target.generation,
                        state: ActionState::SendFailed,
                        reason_code: Some(cause.code.clone()),
                        send_admission: None,
                    };
                    if let Err(record_error) = self.actions.record_result(&receipt) {
                        log::error!("zcode_actions: 直发写前拒绝的结算落账失败: {record_error:?}");
                    }
                }
            })
            .map_err(|error| match error {
                // 普通发送不区分写前/写后阶段：沿用既有「端口错误」归类。
                PreparedDispatchError::BeforeWrite(error)
                | PreparedDispatchError::MayHaveWritten(error) => error,
            })?;
        self.record(&receipt);
        Ok(receipt)
    }

    /// `stop_already_confirmed`：本插队事务的**停止已经写出并确认**。
    ///
    /// 它改变「确证零 send」的结算语义（C01 / R04，review 第 5 轮 Blocker 2）：
    /// - `false`（空闲直发）：零 send = 动作失败，本地项回排队即可；
    /// - `true`（停止已确认）：零 send 不得落 `Failed` 并清掉人工复核屏障——
    ///   前序回合已经被打断，用户需要知道「停都停了、消息没发」，按 `Unknown`
    ///   留队。因此这里返回 `BeforeWrite(INVALID_ACTION)`，由服务层既有的
    ///   「确认停止后写前拒发」分支收口（operation Unknown + item Queued）。
    #[cfg(test)]
    pub(crate) async fn execute_prepared_send(
        &self,
        ctx: &ActionContext,
        target: &BoundTarget,
        prepared: &PreparedSend,
        held_queue: Option<&HeldQueueChoice>,
        expected_queue: Option<&super::local_queue::types::PriorityQueueExpectation>,
        stop_already_confirmed: bool,
    ) -> PreparedResult<ActionReceipt> {
        self.execute_prepared_send_with_deadline(
            ctx,
            target,
            prepared,
            held_queue,
            expected_queue,
            (stop_already_confirmed, None),
        )
        .await
    }

    pub(crate) async fn execute_prepared_send_with_deadline(
        &self,
        ctx: &ActionContext,
        target: &BoundTarget,
        prepared: &PreparedSend,
        held_queue: Option<&HeldQueueChoice>,
        expected_queue: Option<&super::local_queue::types::PriorityQueueExpectation>,
        send_state: (bool, Option<tokio::time::Instant>),
    ) -> PreparedResult<ActionReceipt> {
        let (stop_already_confirmed, deadline) = send_state;
        let action = ControlAction::Send {
            session_id: target.session_id.clone(),
            generation: target.generation,
            text: prepared.wire_text().to_owned(),
            held_queue: held_queue.cloned(),
        };
        self.check_action(ctx, target, &action)?;
        let params = action_params(&action);
        let hash = payload_hash(
            action.kind(),
            &target.session_id,
            target.generation,
            &params,
        )?;
        if let Some(existing) = self
            .actions
            .existing_receipt(ctx, target, action.kind(), &hash)?
        {
            return Ok(existing);
        }
        if !self.current_capabilities().send.enabled {
            return Err(ZcodeError::of(codes::NEEDS_EVIDENCE).into());
        }
        let fresh = self
            .fresh_session_view(target)
            .await
            .ok_or_else(|| ZcodeError::of(codes::NOT_READY))?;
        if fresh.session_id != target.session_id
            || fresh.generation != target.bridge_generation()
            || !fresh.ready
            || !fresh.pending.is_empty()
            || fresh
                .control
                .as_ref()
                .is_none_or(|c| !c.active_works.is_empty())
        {
            return Err(ZcodeError::of(codes::NOT_READY).into());
        }
        // F06 轮 2 / C01（review Major 2）：插队发送在 reserve/发送信封前用
        // **命令层新鲜视图**再核一次官方队列身份与处置资格。期待值来自服务层同一份
        // 动作前视图；失配按既有 BeforeWrite 收口（零 send 帧、零预留）。
        //
        // 复核顺序**先于** `resolve_held_queue`：那条公共校验在残损/未知队列时返回
        // `NOT_READY`，而服务层只把「停止已确认后、插队 BeforeWrite(INVALID_ACTION)」
        // 收口为需要人工核对的 `Unknown`。若让公共校验抢先退出，同样的
        // 「停止已完成、最终写前发现漂移」会被结算成 `Failed`，掩盖了「停止已经发生」
        // 这个不可回退的事实。手动/自动排水发送不携带期待值，契约不变。
        if let Some(expected) = expected_queue {
            if !expected.matches(&fresh) {
                return Err(ZcodeError::of(codes::INVALID_ACTION).into());
            }
        }
        let held = resolve_held_queue(held_queue, Some(&fresh), target)?;
        let summary = audit_summary(action.kind(), &params);
        match self
            .actions
            .reserve_with_kind(ctx, target, action.kind(), &hash, &summary)?
        {
            Reservation::Existing(r) => return Ok(r),
            Reservation::New => {}
        }
        let receipt = self
            .dispatch_send(
                ctx,
                target,
                prepared.wire_text().to_owned(),
                false,
                true,
                held.as_ref(),
                expected_queue,
                stop_already_confirmed,
                deadline,
            )
            .await
            .inspect_err(|error| {
                // **第 7 轮复审 Major ③**：动作行已在上面 `reserve_with_kind` 建立。
                // 若直接 `?` 退出，这行会停在 `reserved` → 同 actionId 重放会读到
                // Unknown，而我们其实**确知 0 帧**。这里先把「确证未写」记进去。
                if let PreparedDispatchError::BeforeWrite(cause) = &error {
                    let receipt = ActionReceipt {
                        action_id: ctx.action_id.clone(),
                        session_id: target.session_id.clone(),
                        generation: target.generation,
                        state: ActionState::SendFailed,
                        reason_code: Some(cause.code.clone()),
                        send_admission: None,
                    };
                    if let Err(record_error) = self.actions.record_result(&receipt) {
                        log::error!(
                            "zcode_actions: 写前拒绝的结算落账失败（action 行可能停在 reserved）: {record_error:?}"
                        );
                    }
                }
            })?;
        self.actions
            .record_result(&receipt)
            .map_err(PreparedDispatchError::MayHaveWritten)?;
        Ok(receipt)
    }

    /// 本次动作的**新鲜官方视图**（零预算；未装配读面/读失败 → `None`）。
    ///
    /// 与 [`running_primary_turn`] 同一来源（[`StopPort::session`]）：零预算下端口只
    /// 回当前已就绪的投影，需要重同步时立即 `not_ready` → 本次按「不可判定」处理，
    /// 绝不拿旧投影猜 `inputRouting`/运行态。
    async fn fresh_session_view(&self, target: &BoundTarget) -> Option<SessionView> {
        let port = self.stop.as_ref()?;
        port.session(target, Duration::ZERO).await.ok()
    }

    /// 预留动作（幂等指纹 = kind + 会话 + 代际 + 全部参数，只落指纹不落正文）。
    ///
    /// 同 actionId 同载荷 → 既有回执（调用方直接返回，零帧）；不同载荷/跨设备 → 冲突。
    fn reserve_action(
        &self,
        ctx: &ActionContext,
        target: &BoundTarget,
        action: &ControlAction,
    ) -> ZResult<Option<ActionReceipt>> {
        let params = action_params(action);
        let hash = payload_hash(
            action.kind(),
            &target.session_id,
            target.generation,
            &params,
        )?;
        let summary = audit_summary(action.kind(), &params);
        match self
            .actions
            .reserve_with_kind(ctx, target, action.kind(), &hash, &summary)?
        {
            Reservation::Existing(receipt) => Ok(Some(receipt)),
            Reservation::New => Ok(None),
        }
    }

    /// 只读查询既有回执（不写行/审计）：本地校验与授权之前先判幂等重放。
    fn lookup_action(
        &self,
        ctx: &ActionContext,
        target: &BoundTarget,
        action: &ControlAction,
    ) -> ZResult<Option<ActionReceipt>> {
        self.lookup_by_action(ctx, &target.session_id, target.generation, action)
    }

    /// 只读查询既有回执（**不需要已绑定目标**）：Hub 在连接/能力闸与 bind 之前调用，
    /// 断开/未配对/能力关闭后重试同一 actionId 仍能取回既有 accepted/confirmed/
    /// unknown 回执；冲突错误同样在此直接返回。
    ///
    /// 身份与 [`Self::lookup_action`] **同源**（kind/params/hash 同一派生），会话/代际
    /// 取自动作自身；纯读：零出站帧、零新行、零审计。
    pub(crate) async fn existing_receipt(
        &self,
        ctx: &ActionContext,
        action: &ControlAction,
    ) -> ZResult<Option<ActionReceipt>> {
        self.lookup_by_action(ctx, action.session_id(), action.generation(), action)
    }

    /// 幂等查询的唯一实现：身份 = actionId + device + session + generation + kind +
    /// payload_hash（由动作参数现算，不读正文）。绑定前后的两个查询入口都走这里，
    /// 避免两套判定口径漂移。
    fn lookup_by_action(
        &self,
        ctx: &ActionContext,
        session_id: &str,
        generation: u64,
        action: &ControlAction,
    ) -> ZResult<Option<ActionReceipt>> {
        let params = action_params(action);
        let hash = payload_hash(action.kind(), session_id, generation, &params)?;
        self.actions
            .existing_receipt_for(ctx, session_id, generation, action.kind(), &hash)
    }

    /// 问答应答：只读幂等预检 → 宿主授权 → 原值映射 → **写前才预留** →
    /// （必要时 snooze）→ 恰一帧 resolve。
    ///
    /// 授权/映射失败发生在预留之前：零帧、零账本行、零审计，actionId 不被占死。
    async fn execute_answer(
        &self,
        ctx: &ActionContext,
        target: &BoundTarget,
        action: &ControlAction,
    ) -> ZResult<ActionReceipt> {
        let ControlAction::Answer {
            interaction_id,
            answers,
            ..
        } = action
        else {
            return Err(invalid_action());
        };
        let Some(pending) = self.pending.as_ref() else {
            // 未装配 pending 端口：不能证明卡在宿主在场，零帧零行。
            return Err(ZcodeError::of(codes::NOT_READY));
        };
        // 幂等重放（同 actionId 同载荷）：只回既有回执，零新行、零帧。
        if let Some(existing) = self.lookup_action(ctx, target, action)? {
            return Ok(existing);
        }
        // 宿主观察基线（精确目标）：终态要求「该目标代数前进且该 id 不在其集合」。
        let baseline = pending.host_pending_revision(target);
        let card = pending.authorize_pending(target, interaction_id).await?;
        // 原值映射（含 schema 冻结闸/选项集合/重名题干）：失败零帧零行、释放本地在途。
        let answer = match build_user_answer(&card, answers) {
            Ok(answer) => answer,
            Err(error) => {
                pending.clear_local_inflight(target, interaction_id);
                return Err(error);
            }
        };
        // 写即将发生：此时才预留（审计的 started 只属于真正会离机的动作）。
        match self.reserve_action(ctx, target, action) {
            Ok(None) => {}
            Ok(Some(existing)) => {
                pending.clear_local_inflight(target, interaction_id);
                return Ok(existing);
            }
            Err(error) => {
                pending.clear_local_inflight(target, interaction_id);
                return Err(error);
            }
        }
        // autoResolution 在场：先 snooze（恰一帧）且必须 Ok（accepted/duplicate/
        // noop=已暂停）且卡仍在宿主集合，否则零 resolve。
        if let Some(receipt) = self
            .snooze_before_resolve(
                ctx,
                target,
                pending.as_ref(),
                interaction_id,
                card.auto_resolution,
            )
            .await
        {
            return Ok(receipt);
        }
        let receipt = self
            .dispatch_resolve(ctx, target, interaction_id, answer)
            .await;
        Ok(self
            .finish_resolve(target, pending.as_ref(), interaction_id, baseline, receipt)
            .await)
    }

    /// 暂停问答卡自动结束计时（独立动作）：只读幂等预检 → 授权 → 写前预留 →
    /// 恰一帧 snooze。不消费卡，结果无论如何都释放本地在途。
    async fn execute_snooze(
        &self,
        ctx: &ActionContext,
        target: &BoundTarget,
        action: &ControlAction,
    ) -> ZResult<ActionReceipt> {
        let ControlAction::Snooze { interaction_id, .. } = action else {
            return Err(invalid_action());
        };
        let Some(pending) = self.pending.as_ref() else {
            return Err(ZcodeError::of(codes::NOT_READY));
        };
        if let Some(existing) = self.lookup_action(ctx, target, action)? {
            return Ok(existing);
        }
        pending.authorize_pending(target, interaction_id).await?;
        match self.reserve_action(ctx, target, action) {
            Ok(None) => {}
            Ok(Some(existing)) => {
                pending.clear_local_inflight(target, interaction_id);
                return Ok(existing);
            }
            Err(error) => {
                pending.clear_local_inflight(target, interaction_id);
                return Err(error);
            }
        }
        let result = pending
            .snooze(target, interaction_id, PROTOCOL_CLIENT_ID, self.ack_timeout)
            .await;
        // snooze 不消费卡：用户之后仍要作答，必须放开本地在途闸。
        pending.clear_local_inflight(target, interaction_id);
        match result {
            Ok(()) => {
                let receipt = self.make_receipt(ctx, target, ActionState::Accepted, None);
                self.record(&receipt);
                Ok(receipt)
            }
            Err(error) => {
                // 冻结映射：rejected → invalid_action、超窗 → unknown（noop 已是
                // 幂等成功）；两类都按错误上抛（不是成功回执），账本按可证明性
                // 保守收口。
                let (state, reason_code) = classify_port_error(&error);
                let receipt = self.make_receipt(ctx, target, state, reason_code);
                self.record(&receipt);
                Err(error)
            }
        }
    }

    /// 打断：只停「用户点击时新鲜 control 已观察到的既有前台执行」。
    ///
    /// 顺序：只读幂等预检 → 精确目标 fresh view → [`authorize_stop`] → **写前重取**
    /// 同一目标并复核 session/generation/id → 预留 → 恰一帧 `type=stop`。
    /// 授权失败一律冻结码上抛（零帧零行）；**永不**先合成 `sendText`，无第二帧、
    /// 无重试、无 CLI 降级。
    #[cfg(test)]
    pub(crate) async fn execute_stop_staged(
        &self,
        ctx: &ActionContext,
        target: &BoundTarget,
        action: &ControlAction,
        expected_queue: Option<&super::local_queue::types::PriorityQueueExpectation>,
    ) -> PreparedResult<ActionReceipt> {
        self.execute_stop_staged_with_deadline(ctx, target, action, expected_queue, None)
            .await
    }

    pub(crate) async fn execute_stop_staged_with_deadline(
        &self,
        ctx: &ActionContext,
        target: &BoundTarget,
        action: &ControlAction,
        expected_queue: Option<&super::local_queue::types::PriorityQueueExpectation>,
        deadline: Option<tokio::time::Instant>,
    ) -> PreparedResult<ActionReceipt> {
        if deadline.is_some_and(|end| tokio::time::Instant::now() >= end) {
            return Err(ZcodeError::of(codes::NOT_READY).into());
        }
        self.check_action(ctx, target, action)?;
        let ControlAction::Stop {
            expected_foreground_execution_id,
            ..
        } = action
        else {
            return Err(invalid_action().into());
        };
        let Some(stop) = self.stop.as_ref() else {
            // 未装配 stop 端口：不能证明既有执行在场，零帧零行。
            return Err(ZcodeError::of(codes::NOT_READY).into());
        };
        // 幂等重放（同 actionId 同载荷）：只回既有回执，零新行、零帧、零重取 control。
        if let Some(existing) = self.lookup_action(ctx, target, action)? {
            return Ok(existing);
        }
        let request = StopRequest {
            expected_foreground_execution_id: Some(expected_foreground_execution_id.clone()),
        };
        // 新鲜 control（精确目标，必要时由端口只读重同步）：拿不到**已确认**
        // control（`activeWorks` 是数组）时最多等 [`INITIAL_CONTROL_TIMEOUT`]；
        // 超时零帧零行。授权失败同样零帧零行。
        let view = self.wait_for_stop_control(stop.as_ref(), target).await?;
        authorize_stop_on(&view, target, &request)?;
        // 写前立即复核同一目标的 control：按钮已过时（执行换了/空闲/换代）→ 零 stop。
        // 复核读同样有界（端口自持预算，不做取消式超时）。
        let confirm_view = stop.session(target, self.initial_control_timeout).await?;
        let execution_id = authorize_stop_on(&confirm_view, target, &request)?;
        // 确认基线只取写前复核视图的**已知** revision：没有水位就没有因果证据，
        // 绝不把 0 当基线（否则后续任一 revision 都会被误当成「前进」）。
        let baseline_revision = confirm_view.revision;
        // F06：插队停止在最终写 stop 帧前再核一次官方队列身份/处置。期待值来自
        // 插队服务在同一份新鲜视图上的 CAS；失配按既有 BeforeWrite 收口（零 stop
        // 帧、零预留）。手动停止不携带期待值，契约不变。
        if let Some(expected) = expected_queue {
            if !expected.matches(&confirm_view) {
                return Err(ZcodeError::of(codes::INVALID_ACTION).into());
            }
        }
        // 写即将发生：此时才预留（审计只记类别与计数，守卫 id 不进审计）。
        match self.reserve_action(ctx, target, action)? {
            None => {}
            Some(existing) => return Ok(existing),
        }
        let envelope = serde_json::json!({
            "commandId": new_command_id(), "clientId": PROTOCOL_CLIENT_ID,
            "sessionId": target.session_id, "type": STOP_TYPE,
            "payload": { "expectedForegroundExecutionId": execution_id }, "issuedAt": now_ms(),
        });
        // C01（review Blocker 1）：插队停止把队列身份一路带到真正写帧前。
        // `confirm_view` 复核与 actor 写帧之间仍有窗口；带期待值时 actor 在
        // 同一临界区内完成「复核 + 编码 + relay 入队」。
        //
        // 结果按**类型**分流（不按错误码猜）：`NotSubmitted` = 确证零写 → `BeforeWrite`；
        // `Submitted` = 已入写队列，其后任何失败（含 ACK 超时）一律 `MayHaveWritten`。
        let ack = match expected_queue {
            Some(expected) => {
                let call = self
                    .bridge
                    .call_with_queue_expectation(
                        target,
                        AGENT_CHANNEL,
                        AGENT_SEND_COMMAND_METHOD,
                        vec![envelope],
                        self.ack_timeout,
                        &expected.item_ids,
                        expected.required_choice(),
                        // C01：停止的目标回合一路带到 writer 前复核；回合已换/已停 → 零停。
                        super::types::WriteEligibility {
                            expected_foreground_execution_id: Some(execution_id.clone()),
                            requires_idle_input: false,
                            deadline,
                        },
                    )
                    .await;
                match call {
                    super::types::QueueGuardedCall::NotSubmitted(error) => {
                        // C01：动作行已在上面预留；确证零写必须落成确定失败回执，
                        // 否则同 actionId 重放会读到 `reserved` → Unknown，冒充「可能已写」。
                        let receipt = self.make_receipt(
                            ctx,
                            target,
                            ActionState::SendFailed,
                            Some(error.code.clone()),
                        );
                        self.record(&receipt);
                        return Err(PreparedDispatchError::BeforeWrite(error));
                    }
                    super::types::QueueGuardedCall::Written(result) => match result {
                        Ok(value) => value,
                        // 已写但无可信 ACK：保留「已写待确认」事实（client_mismatch
                        // 是确定性身份缺陷，保留原码以便提示升级/反馈）。
                        Err(error) if error.is(codes::CLIENT_MISMATCH) => {
                            return Err(PreparedDispatchError::MayHaveWritten(error))
                        }
                        Err(_) => {
                            return Err(PreparedDispatchError::MayHaveWritten(ZcodeError::of(
                                codes::WRITTEN_UNCONFIRMED,
                            )))
                        }
                    },
                    // 写出未知：与「已写但 ACK 丢失」分开建模，但都必须按可能已写结算。
                    super::types::QueueGuardedCall::Unknown(_error) => {
                        return Err(PreparedDispatchError::MayHaveWritten(ZcodeError::of(
                            codes::WRITE_UNKNOWN,
                        )))
                    }
                }
            }
            None => {
                // **C-2（Blocker 2）**：手动 Stop 同样把目标回合带到最终写闸；
                // 只带回合资格，不按队列身份拒绝。回合在确认读之后结束/换掉 →
                // 确证零写（动作行已预留，必须落成确定失败回执）。
                let call = self
                    .bridge
                    .call_with_turn_eligibility(
                        target,
                        AGENT_CHANNEL,
                        AGENT_SEND_COMMAND_METHOD,
                        vec![envelope],
                        self.ack_timeout,
                        super::types::WriteEligibility {
                            expected_foreground_execution_id: Some(execution_id.clone()),
                            requires_idle_input: false,
                            deadline,
                        },
                    )
                    .await;
                match call {
                    super::types::QueueGuardedCall::NotSubmitted(error) => {
                        let receipt = self.make_receipt(
                            ctx,
                            target,
                            ActionState::SendFailed,
                            Some(error.code.clone()),
                        );
                        self.record(&receipt);
                        return Err(PreparedDispatchError::BeforeWrite(error));
                    }
                    super::types::QueueGuardedCall::Written(result) => match result {
                        Ok(value) => value,
                        Err(error) if error.is(codes::CLIENT_MISMATCH) => {
                            return Err(PreparedDispatchError::MayHaveWritten(error))
                        }
                        Err(_) => {
                            return Err(PreparedDispatchError::MayHaveWritten(ZcodeError::of(
                                codes::WRITTEN_UNCONFIRMED,
                            )))
                        }
                    },
                    super::types::QueueGuardedCall::Unknown(_error) => {
                        return Err(PreparedDispatchError::MayHaveWritten(ZcodeError::of(
                            codes::WRITE_UNKNOWN,
                        )))
                    }
                }
            }
        };
        let (state, reason_code) = classify_ack(&ack);
        let mut receipt = self.make_receipt(ctx, target, state, reason_code);
        if receipt.state == ActionState::Accepted {
            // 已受理 ≠ 已停止：先落 accepted，再等宿主自己的停止终态（有界 10s）。
            // 基线未知时**不做**确认观察，如实停在 accepted。
            self.actions
                .record_result(&receipt)
                .map_err(PreparedDispatchError::MayHaveWritten)?;
            if let Some(baseline_revision) = baseline_revision {
                if stop
                    .wait_stop_cleared(
                        target,
                        &execution_id,
                        baseline_revision,
                        self.confirm_timeout,
                    )
                    .await
                {
                    // 只有「control revision 前进 + 目标缺席」才是停止终态；新执行单独出现
                    // 不算（端口保证），超时停在 accepted。
                    receipt.state = ActionState::Confirmed;
                    receipt.reason_code = None;
                }
            }
        }
        self.actions
            .record_result(&receipt)
            .map_err(PreparedDispatchError::MayHaveWritten)?;
        Ok(receipt)
    }

    async fn execute_stop(
        &self,
        ctx: &ActionContext,
        target: &BoundTarget,
        action: &ControlAction,
    ) -> ZResult<ActionReceipt> {
        let ControlAction::Stop {
            expected_foreground_execution_id,
            ..
        } = action
        else {
            return Err(invalid_action());
        };
        let Some(stop) = self.stop.as_ref() else {
            // 未装配 stop 端口：不能证明既有执行在场，零帧零行。
            return Err(ZcodeError::of(codes::NOT_READY));
        };
        // 幂等重放（同 actionId 同载荷）：只回既有回执，零新行、零帧、零重取 control。
        if let Some(existing) = self.lookup_action(ctx, target, action)? {
            return Ok(existing);
        }
        let request = StopRequest {
            expected_foreground_execution_id: Some(expected_foreground_execution_id.clone()),
        };
        // 新鲜 control（精确目标，必要时由端口只读重同步）：拿不到**已确认**
        // control（`activeWorks` 是数组）时最多等 [`INITIAL_CONTROL_TIMEOUT`]；
        // 超时零帧零行。授权失败同样零帧零行。
        let view = self.wait_for_stop_control(stop.as_ref(), target).await?;
        authorize_stop_on(&view, target, &request)?;
        // 写前立即复核同一目标的 control：按钮已过时（执行换了/空闲/换代）→ 零 stop。
        // 复核读同样有界（端口自持预算，不做取消式超时）。
        let confirm_view = stop.session(target, self.initial_control_timeout).await?;
        let execution_id = authorize_stop_on(&confirm_view, target, &request)?;
        // 确认基线只取写前复核视图的**已知** revision：没有水位就没有因果证据，
        // 绝不把 0 当基线（否则后续任一 revision 都会被误当成「前进」）。
        let baseline_revision = confirm_view.revision;
        // 写即将发生：此时才预留（审计只记类别与计数，守卫 id 不进审计）。
        match self.reserve_action(ctx, target, action)? {
            None => {}
            Some(existing) => return Ok(existing),
        }
        let mut receipt = self.dispatch_stop(ctx, target, &execution_id).await;
        if receipt.state == ActionState::Accepted {
            // 已受理 ≠ 已停止：先落 accepted，再等宿主自己的停止终态（有界 10s）。
            // 基线未知时**不做**确认观察，如实停在 accepted。
            self.record(&receipt);
            if let Some(baseline_revision) = baseline_revision {
                if stop
                    .wait_stop_cleared(
                        target,
                        &execution_id,
                        baseline_revision,
                        self.confirm_timeout,
                    )
                    .await
                {
                    // 只有「control revision 前进 + 目标缺席」才是停止终态；新执行单独出现
                    // 不算（端口保证），超时停在 accepted。
                    receipt.state = ActionState::Confirmed;
                    receipt.reason_code = None;
                }
            }
        }
        self.record(&receipt);
        Ok(receipt)
    }

    /// 计划批准（C2 P0）：只读幂等预检 → 单选项能力闸 → 宿主授权 →
    /// 精确 approve 映射 → **写前才预留** →（必要时 snooze）→ 恰一帧 resolve。
    ///
    /// 计划批准不是普通问答应答：不调用 `build_user_answer`，不读自由文本，
    /// 不接受多题/多选项；answer 只含宿主唯一 option 的 `optionId`。
    async fn execute_plan_approval(
        &self,
        ctx: &ActionContext,
        target: &BoundTarget,
        action: &ControlAction,
        permits: &[&str],
    ) -> ZResult<ActionReceipt> {
        let ControlAction::PlanApproval {
            interaction_id,
            decision,
            feedback,
            ..
        } = action
        else {
            return Err(invalid_action());
        };
        if let Some(existing) = self.lookup_action(ctx, target, action)? {
            return Ok(existing);
        }
        let capabilities = self.current_capabilities();
        if !capabilities.single_select.enabled && !permits.contains(&"single_select") {
            return Err(ZcodeError::of(codes::NEEDS_EVIDENCE));
        }
        if *decision == PlanApprovalDecision::Feedback
            && !capabilities.free_text.enabled
            && !permits.contains(&"free_text")
        {
            return Err(ZcodeError::of(codes::NEEDS_EVIDENCE));
        }
        let Some(pending) = self.pending.as_ref() else {
            return Err(ZcodeError::of(codes::NOT_READY));
        };
        let baseline = pending.host_pending_revision(target);
        let card = pending.authorize_pending(target, interaction_id).await?;
        let answer = match build_plan_approval_answer(&card, *decision, feedback.as_deref()) {
            Ok(answer) => answer,
            Err(error) => {
                pending.clear_local_inflight(target, interaction_id);
                return Err(error);
            }
        };
        match self.reserve_action(ctx, target, action) {
            Ok(None) => {}
            Ok(Some(existing)) => {
                pending.clear_local_inflight(target, interaction_id);
                return Ok(existing);
            }
            Err(error) => {
                pending.clear_local_inflight(target, interaction_id);
                return Err(error);
            }
        }
        if let Some(receipt) = self
            .snooze_before_resolve(
                ctx,
                target,
                pending.as_ref(),
                interaction_id,
                card.auto_resolution,
            )
            .await
        {
            return Ok(receipt);
        }
        let receipt = self
            .dispatch_resolve(ctx, target, interaction_id, answer)
            .await;
        Ok(match decision {
            PlanApprovalDecision::Approve => {
                self.finish_plan_resolve(
                    target,
                    pending.as_ref(),
                    interaction_id,
                    baseline,
                    receipt,
                )
                .await
            }
            PlanApprovalDecision::Feedback => {
                self.finish_plan_feedback(
                    target,
                    pending.as_ref(),
                    interaction_id,
                    baseline,
                    receipt,
                )
                .await
            }
        })
    }

    /// 审批既有卡的安全应答（T5）：只读幂等预检 → 能力闸 → 宿主授权 →
    /// 审批既有卡的安全应答（T5）：只读幂等预检 → 能力闸 → 宿主授权 →
    /// 原值白名单 → **写前才预留** →（必要时 snooze）→ 恰一帧 `resolveInteraction`。
    ///
    /// 顺序纪律：
    /// - **幂等重放优先于能力闸**：同 actionId 同载荷的已存储动作即使闸已收回也回
    ///   既有回执（零帧零行）；只有**新**动作在 `capabilities.approval_reply`
    ///   （默认关闭）关闭时才 `needs_evidence`、零帧零行零审计（不因一次成功
    ///   sendText 推断审批可用）；
    /// - 卡授权/选项校验失败发生在预留之前：零帧零行，actionId 不被占死；
    /// - 只答 `kind=permission` 且 option kind ∈ {allowOnce, deny} 的卡；
    ///   fullAccess/常驻授权一律 `forbidden_option`（[`build_permission_answer`]）；
    /// - `autoResolution` 在场时与问答同款前置 snooze（决策 §8.2：每个交互 run
    ///   至多一帧 snooze）：必须 Ok（含 noop=已暂停）且卡仍在宿主集合，否则零 resolve；
    /// - ACK accepted/duplicate 只算 `accepted`；ACK 后 [`CONFIRM_TIMEOUT`] 内观察到
    ///   精确目标的宿主 pending 代数前进**且**该 id 消失才升级 `confirmed`；
    ///   宿主在 ACK 前撤卡 → `unknown`；无第二帧、无重发、绝不改会话权限模式。
    async fn execute_permission(
        &self,
        ctx: &ActionContext,
        target: &BoundTarget,
        action: &ControlAction,
        permits: &[&str],
    ) -> ZResult<ActionReceipt> {
        let ControlAction::Permission {
            interaction_id,
            option_id,
            ..
        } = action
        else {
            return Err(invalid_action());
        };
        // 幂等重放（同 actionId 同载荷）：只回既有回执，零新行、零帧。先于能力闸，
        // 避免闸收回后把「做过」误报成「没做过」。
        if let Some(existing) = self.lookup_action(ctx, target, action)? {
            return Ok(existing);
        }
        // 证据闸：审批应答默认关闭，关闭时连 pending 端口都不触碰（零帧）。
        // T8.2 debug 证据构建：Hub 已按会话/代际/能力消费的许可只放宽本闸，
        // 后面的卡授权与 option 白名单（含 fullAccess 拒绝）照常执行。
        // T11：矩阵每次现算（同一 source 喂会话 DTO 与本闸），策略翻转立即生效。
        if !self.current_capabilities().approval_reply_enabled()
            && !permits.contains(&"approval_reply")
        {
            return Err(ZcodeError::of(codes::NEEDS_EVIDENCE));
        }
        let Some(pending) = self.pending.as_ref() else {
            // 未装配 pending 端口：不能证明卡在宿主在场，零帧零行。
            return Err(ZcodeError::of(codes::NOT_READY));
        };
        // 宿主观察基线（精确目标）：终态要求「该目标代数前进且该 id 不在其集合」。
        let baseline = pending.host_pending_revision(target);
        let card = pending.authorize_pending(target, interaction_id).await?;
        // 原值白名单（kind=permission、optionId 属于本卡、非 fullAccess/常驻）：
        // 失败零帧零行、释放本地在途。
        let answer = match build_permission_answer(&card, option_id) {
            Ok(answer) => answer,
            Err(error) => {
                pending.clear_local_inflight(target, interaction_id);
                return Err(error);
            }
        };
        // 写即将发生：此时才预留（指纹含 interactionId + optionId，不含标签/正文）。
        match self.reserve_action(ctx, target, action) {
            Ok(None) => {}
            Ok(Some(existing)) => {
                pending.clear_local_inflight(target, interaction_id);
                return Ok(existing);
            }
            Err(error) => {
                pending.clear_local_inflight(target, interaction_id);
                return Err(error);
            }
        }
        // autoResolution 在权限卡上同样生效：先暂停计时，未证实零 resolve。
        if let Some(receipt) = self
            .snooze_before_resolve(
                ctx,
                target,
                pending.as_ref(),
                interaction_id,
                card.auto_resolution,
            )
            .await
        {
            return Ok(receipt);
        }

        let receipt = self
            .dispatch_resolve(ctx, target, interaction_id, answer)
            .await;
        Ok(self
            .finish_resolve(target, pending.as_ref(), interaction_id, baseline, receipt)
            .await)
    }

    /// 模型/思考档位切换（T6）：只读幂等预检 → 能力闸 → 新鲜选择视图 → 纯构造器 →
    /// 写前预留 → 恰一帧 `switchModelConfig`（CAS 只带 baseRevision）→ ACK 受理后等新鲜
    /// 选择确认。
    ///
    /// 纪律：
    /// - **幂等重放优先于能力闸/端口/目录读取**：同 actionId 同载荷（kind + 会话 +
    ///   代际 + model/thought）的已存储动作直接回既有回执（零帧零行），即使闸已收回、
    ///   端口未装配、目录暂不可读或宿主 revision 已前进也如此——绝不把「做过」误报成
    ///   「没做过」；
    /// - `model`/`thought_level` 闸默认关闭（`needs_evidence`，零帧零行、不读目录）；
    ///   provider 只取会话视图，绝不接受客户端指定；
    /// - 幂等指纹**不含** `baseRevision`（CAS 水位是执行态，不是用户载荷；切换生效后
    ///   revision 前进，含它会把同 actionId 重试误判成载荷冲突），也不含服务端派生的
    ///   provider（会话归属即 provider，重放时无从在读取目录前取得）；
    /// - 陈旧 CAS（宿主 `status=stale` / `reasonCode=*staleRevision*`）→ `not_ready`
    ///   （刷新后由用户重试），**绝不**自动换新 revision 重发；宿主显式拒绝 →
    ///   `rejected`；两者都不进入确认观察；
    /// - ACK accepted/duplicate 只算 `accepted`；[`SELECTION_CONFIRM_TIMEOUT`] 内观察到
    ///   revision 前进**且** provider/model/thought 精确等于目标才 `confirmed`；
    /// - 产品保留用户选择：绝不回带「恢复原 thought/原模型」的第二帧。
    async fn execute_selection(
        &self,
        ctx: &ActionContext,
        target: &BoundTarget,
        action: &ControlAction,
        permits: &[&str],
    ) -> ZResult<ActionReceipt> {
        let ControlAction::Selection {
            provider,
            model,
            thought,
            confirm_unknown_provider,
            ..
        } = action
        else {
            return Err(invalid_action());
        };
        // 幂等重放（同 actionId 同载荷）：只回既有回执，零新行、零帧、零目录读取。
        // 先于能力闸/端口/load：闸收回、断网重启、revision 前进都不得吞掉既有回执。
        if let Some(existing) = self.lookup_action(ctx, target, action)? {
            return Ok(existing);
        }
        // 证据闸：切换能力默认关闭，关闭时连目录都不读（零帧零行零审计）。
        // T8.2 debug 证据构建：Hub 已消费的许可只放宽本闸（每个关闭项各需一条许可）。
        // T11：矩阵每次现算（同一 source 喂会话 DTO 与本闸）。
        let capabilities = self.current_capabilities();
        let model_open = capabilities.model.enabled || permits.contains(&"model");
        let thought_open = capabilities.thought_level.enabled || permits.contains(&"thought_level");
        if !model_open || !thought_open {
            return Err(ZcodeError::of(codes::NEEDS_EVIDENCE));
        }
        let Some(port) = self.selection.as_ref() else {
            // 未装配选择端口：不能证明目录/新鲜视图在场，零帧零行。
            return Err(ZcodeError::of(codes::NOT_READY));
        };
        // 写前新鲜视图 + 当前 provider 目录（端口只读；绝不接受客户端 provider）。
        let (mut view, selection) = port.load(target).await?;
        if view.session_id != target.session_id {
            return Err(ZcodeError::of(codes::NO_SESSION));
        }
        if view.generation != target.bridge_generation() {
            return Err(ZcodeError::of(codes::STALE_GENERATION));
        }
        if !view.ready || !view.pending.is_empty() {
            return Err(ZcodeError::of(codes::NOT_READY));
        }
        // 运行态必须**已确认空闲**：control 缺席 = 未知，不当作空闲；有前台回合
        // 也不写配置（同一会话写锁之外再按新鲜投影守一次）。
        if view
            .control
            .as_ref()
            .is_none_or(|control| !control.active_works.is_empty())
        {
            return Err(ZcodeError::of(codes::NOT_READY));
        }
        // 目标 provider：旧动作缺省 = 当前会话 provider；新动作必须落在一个官方目录
        // 分组里，模型/档位只取该组自己的列表（构造器复核）。
        let target_provider = provider
            .clone()
            .unwrap_or_else(|| selection.provider.clone());
        // 选择视图随新鲜视图一起交给构造器：CAS revision 必填、模型/档位必须属于
        // **目标 provider 目录**（空档位/他模型档位/未知值 → invalid_action）。
        view.selection = Some(selection);
        // 可用性未知的 provider 只有用户显式确认后才允许一次完整三元组尝试；
        // 显式不可用/未确认的未知都在构造器内 zero-frame 拒绝。
        let command = build_selection_command_for_provider(
            &view,
            &target_provider,
            model,
            thought,
            *confirm_unknown_provider,
        )?;
        let base_revision = view
            .revision
            .ok_or_else(|| ZcodeError::of(codes::NOT_READY))?;
        // 写即将发生：此时才预留。指纹只覆盖稳定意图（kind + 会话 + 代际 +
        // provider/model/thought，以及仅为 true 的 confirmUnknownProvider），与
        // `lookup_action`/`action_params` 同一口径：`baseRevision` 是 CAS 执行态
        //（成功后必变），不参与身份，否则同 actionId 重试会落成
        // `action_payload_conflict`。审计摘要只记类别。
        let params = action_params(action);
        let hash = payload_hash(
            action.kind(),
            &target.session_id,
            target.generation,
            &params,
        )?;
        let summary = audit_summary(action.kind(), &params);
        match self
            .actions
            .reserve_with_kind(ctx, target, action.kind(), &hash, &summary)?
        {
            Reservation::Existing(receipt) => return Ok(receipt),
            Reservation::New => {}
        }
        // 恰一帧：信封 = 纯构造器产物（type/payload/baseRevision，无 baseLogEpoch）
        // + 可信上下文的 commandId/clientId/sessionId/issuedAt。
        let mut envelope = command;
        let Some(object) = envelope.as_object_mut() else {
            return Err(invalid_action());
        };
        object.insert("commandId".to_owned(), Value::from(new_command_id()));
        // 协议身份与握手同源（types::PROTOCOL_CLIENT_ID）；device_id 只用于
        // Tuvis 侧归属（幂等身份/审计），官方按握手身份校验命令。
        object.insert("clientId".to_owned(), Value::from(PROTOCOL_CLIENT_ID));
        object.insert(
            "sessionId".to_owned(),
            Value::from(target.session_id.clone()),
        );
        object.insert("issuedAt".to_owned(), Value::from(now_ms()));

        let mut receipt = match self
            .bridge
            .call(
                target,
                AGENT_CHANNEL,
                AGENT_SEND_COMMAND_METHOD,
                vec![envelope],
                self.ack_timeout,
            )
            .await
        {
            Err(error) => {
                let (state, reason_code) = classify_port_error(&error);
                self.make_receipt(ctx, target, state, reason_code)
            }
            Ok(ack) => match classify_selection_ack(&ack) {
                SelectionAck::Accepted => {
                    self.make_receipt(ctx, target, ActionState::Accepted, None)
                }
                SelectionAck::Noop => self.make_receipt(ctx, target, ActionState::Noop, None),
                SelectionAck::Rejected => {
                    self.make_receipt(ctx, target, ActionState::Rejected, None)
                }
                SelectionAck::Unknown => self.make_receipt(
                    ctx,
                    target,
                    ActionState::Unknown,
                    Some(codes::UNKNOWN.to_owned()),
                ),
                SelectionAck::Stale => {
                    // 陈旧 CAS：命令已写出但被宿主拒绝（零生效）。如实落账、向手机
                    // 返回刷新提示；**绝不**换新 revision 自动重发。
                    let receipt = self.make_receipt(
                        ctx,
                        target,
                        ActionState::Rejected,
                        Some(codes::NOT_READY.to_owned()),
                    );
                    self.record(&receipt);
                    return Err(ZcodeError::of(codes::NOT_READY));
                }
            },
        };
        if receipt.state == ActionState::Accepted {
            // 已受理 ≠ 已生效：先落 accepted，再等新鲜选择（revision 前进 + 三项精确）。
            self.record(&receipt);
            if port
                .wait_selection(
                    target,
                    &target_provider,
                    model,
                    thought,
                    base_revision,
                    self.selection_confirm_timeout,
                )
                .await
            {
                receipt.state = ActionState::Confirmed;
                receipt.reason_code = None;
            }
        }
        self.record(&receipt);
        Ok(receipt)
    }

    /// 协作模式切换（R10）：fresh ready/idle/no pending → 恰一帧
    /// `switchCollaborationMode{mode}` → 配置规范化后生效才 confirmed。
    async fn execute_mode(
        &self,
        ctx: &ActionContext,
        target: &BoundTarget,
        action: &ControlAction,
        permits: &[&str],
    ) -> ZResult<ActionReceipt> {
        let ControlAction::Mode {
            mode,
            confirm_full_access,
            ..
        } = action
        else {
            return Err(invalid_action());
        };
        if let Some(existing) = self.lookup_action(ctx, target, action)? {
            return Ok(existing);
        }
        let capabilities = self.current_capabilities();
        if !capabilities.mode.enabled && !permits.contains(&"mode") {
            return Err(ZcodeError::of(codes::NEEDS_EVIDENCE));
        }
        if !mode.writable() {
            return Err(ZcodeError::of(codes::INVALID_ACTION));
        }
        if *mode == CollaborationMode::Yolo && !confirm_full_access {
            return Err(ZcodeError::of(codes::INVALID_ACTION));
        }
        let Some(port) = self.stop.as_ref() else {
            return Err(ZcodeError::of(codes::NOT_READY));
        };
        let view = port.session(target, self.initial_control_timeout).await?;
        if view.session_id != target.session_id {
            return Err(ZcodeError::of(codes::NO_SESSION));
        }
        if view.generation != target.bridge_generation() {
            return Err(ZcodeError::of(codes::STALE_GENERATION));
        }
        if !view.ready || !view.pending.is_empty() {
            return Err(ZcodeError::of(codes::NOT_READY));
        }
        let Some(control) = view.control.as_ref() else {
            return Err(ZcodeError::of(codes::NOT_READY));
        };
        if !control.active_works.is_empty() {
            return Err(ZcodeError::of(codes::NOT_READY));
        }
        let base_revision = view
            .revision
            .ok_or_else(|| ZcodeError::of(codes::NOT_READY))?;
        let command = build_mode_command(&view, *mode, *confirm_full_access)?;
        let params = serde_json::json!({
            "mode": mode,
            "confirmFullAccess": confirm_full_access,
        });
        let hash = payload_hash(
            action.kind(),
            &target.session_id,
            target.generation,
            &params,
        )?;
        let summary = audit_summary(action.kind(), &params);
        match self
            .actions
            .reserve_with_kind(ctx, target, action.kind(), &hash, &summary)?
        {
            Reservation::Existing(receipt) => return Ok(receipt),
            Reservation::New => {}
        }
        let mut envelope = command;
        if let Some(object) = envelope.as_object_mut() {
            object.insert("commandId".to_owned(), Value::from(new_uuid()));
            object.insert("clientId".to_owned(), Value::from(PROTOCOL_CLIENT_ID));
            object.insert(
                "sessionId".to_owned(),
                Value::from(target.session_id.clone()),
            );
            object.insert(
                "issuedAt".to_owned(),
                Value::from(chrono::Utc::now().timestamp_millis()),
            );
        }
        let mut receipt = match self
            .bridge
            .call(
                target,
                AGENT_CHANNEL,
                AGENT_SEND_COMMAND_METHOD,
                vec![envelope],
                self.ack_timeout,
            )
            .await
        {
            Err(error) => {
                let (state, reason) = classify_port_error(&error);
                let receipt = self.make_receipt(ctx, target, state, reason);
                self.record(&receipt);
                return Ok(receipt);
            }
            Ok(ack) => match classify_ack(&ack) {
                (ActionState::Accepted, _) => {
                    self.make_receipt(ctx, target, ActionState::Accepted, None)
                }
                (ActionState::Rejected, reason) => {
                    let receipt = self.make_receipt(
                        ctx,
                        target,
                        ActionState::Rejected,
                        reason.or_else(|| Some(codes::INVALID_ACTION.to_owned())),
                    );
                    self.record(&receipt);
                    return Ok(receipt);
                }
                (state, reason) => self.make_receipt(ctx, target, state, reason),
            },
        };
        if receipt.state == ActionState::Accepted {
            self.record(&receipt);
            if self
                .wait_mode_cleared(port.as_ref(), target, *mode, base_revision)
                .await
            {
                receipt.state = ActionState::Confirmed;
                receipt.reason_code = None;
            }
        }
        self.record(&receipt);
        Ok(receipt)
    }

    async fn wait_mode_cleared(
        &self,
        port: &dyn StopPort,
        target: &BoundTarget,
        mode: CollaborationMode,
        baseline_revision: u64,
    ) -> bool {
        let deadline = tokio::time::Instant::now()
            .checked_add(self.selection_confirm_timeout)
            .unwrap_or_else(tokio::time::Instant::now);
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return false;
            }
            if let Ok(view) = port.session(target, remaining).await {
                if view.ready
                    && view.session_id == target.session_id
                    && view.generation == target.bridge_generation()
                    && view
                        .revision
                        .is_some_and(|revision| revision > baseline_revision)
                    && view
                        .selection
                        .as_ref()
                        .and_then(|selection| selection.mode.as_ref())
                        .and_then(|mode_view| mode_view.effective_mode)
                        == Some(mode)
                {
                    return true;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// 撤回一条官方队列项（`deleteQueueItem`）。
    async fn execute_queue_delete(
        &self,
        ctx: &ActionContext,
        target: &BoundTarget,
        action: &ControlAction,
    ) -> ZResult<ActionReceipt> {
        self.execute_queue_write(ctx, target, action).await
    }

    /// 重排一条官方队列项（`reorderQueueItem`；目标按 ID，不按位置）。
    async fn execute_queue_reorder(
        &self,
        ctx: &ActionContext,
        target: &BoundTarget,
        action: &ControlAction,
    ) -> ZResult<ActionReceipt> {
        self.execute_queue_write(ctx, target, action).await
    }

    /// 让一条官方队列项**立即执行**（`sendQueuedNow`；不是「引导」）。
    async fn execute_queue_now(
        &self,
        ctx: &ActionContext,
        target: &BoundTarget,
        action: &ControlAction,
    ) -> ZResult<ActionReceipt> {
        self.execute_queue_write(ctx, target, action).await
    }

    /// 恢复队列自动处理（`setAutoDrain{autoDrain:true}`；不重发任何队列项）。
    async fn execute_queue_resume(
        &self,
        ctx: &ActionContext,
        target: &BoundTarget,
        action: &ControlAction,
    ) -> ZResult<ActionReceipt> {
        self.execute_queue_write(ctx, target, action).await
    }

    /// 队列写的统一派发：幂等预检 → 能力闸 → 新鲜队列校验 → 预留 → **恰一帧**。
    ///
    /// 纪律（与 send/stop/resolve 同款）：
    /// - 同 actionId 同参数 → 既有回执，**零帧**（先于能力闸，闸收回也不吞回执）；
    /// - 能力闸 closed → `needs_evidence`，零帧零行零队列读取；候选档放行后仍要
    ///   过写前新鲜资格（`availability`/`paused`），不满足 → `invalid_action`
    ///   （队列未宣告 → `not_ready`），同样零帧；
    /// - 写前只读一次新鲜官方投影（[`Self::fresh_queue_view`]），目标必须来自本帧；
    /// - ACK `accepted|duplicate` 只算受理；`rejected|failed` 如实回拒绝；`stale`/
    ///   无法解释/超窗 → `unknown`，**绝不重放**、不做乐观更新；
    /// - 不新开通道、不外包超时：一律 `CommandPort::call` + [`ACK_TIMEOUT`]。
    async fn execute_queue_write(
        &self,
        ctx: &ActionContext,
        target: &BoundTarget,
        action: &ControlAction,
    ) -> ZResult<ActionReceipt> {
        let Some(command_type) = queue_command_type(action) else {
            return Err(invalid_action());
        };
        // 只读幂等预检（零帧零写）。
        if let Some(existing) = self.lookup_action(ctx, target, action)? {
            return Ok(existing);
        }
        // 队列专属能力闸（closed → needs_evidence；候选档放行到运行时资格校验，
        // 不接受 T8.2 许可放宽）。
        let capabilities = self.current_capabilities();
        if !queue_capability_open(&capabilities, action) {
            return Err(ZcodeError::of(codes::NEEDS_EVIDENCE));
        }
        // 写前新鲜官方队列（端口未装配/不新鲜 → not_ready，零帧零行）。
        let view = self.fresh_queue_view(target).await?;
        let payload = queue_write_payload(&view, target, action)?;
        // 写即将发生：此时才预留（指纹只含类别 + 会话 + 代际 + 项 ID，无正文）。
        if let Some(existing) = self.reserve_action(ctx, target, action)? {
            return Ok(existing);
        }
        let envelope = make_queue_envelope(target, command_type, payload);
        let (state, reason_code) = match self
            .bridge
            .call(
                target,
                AGENT_CHANNEL,
                AGENT_SEND_COMMAND_METHOD,
                vec![envelope],
                self.ack_timeout,
            )
            .await
        {
            Err(error) => classify_port_error(&error),
            Ok(ack) => classify_queue_ack(&ack),
        };
        // `accepted` 只表示宿主受理/确认中：删除是否真的生效、重排后的顺序、恢复后的
        // `paused` 都要由后续新鲜队列帧佐证，本层不升级 confirmed、不重试。
        let receipt = self.make_receipt(ctx, target, state, reason_code);
        self.record(&receipt);
        Ok(receipt)
    }

    /// 队列写前的**新鲜**官方视图（只读，零写命令）。
    ///
    /// 复用 [`StopPort::session`]（同一精确目标读面，不再开第二条连接）；预算用
    /// [`Self::initial_control_timeout`]，端口必须在预算内返回（内部只读重同步），
    /// 到期 `not_ready`。本层只读**一次**、不轮询：队列项存在性必须来自本帧，
    /// 拿不到就不写（绝不拿旧投影猜目标）。
    async fn fresh_queue_view(&self, target: &BoundTarget) -> ZResult<SessionView> {
        let Some(port) = self.stop.as_ref() else {
            return Err(ZcodeError::of(codes::NOT_READY));
        };
        let view = port.session(target, self.initial_control_timeout).await?;
        if view.session_id != target.session_id {
            return Err(ZcodeError::of(codes::NO_SESSION));
        }
        if view.generation != target.bridge_generation() {
            return Err(ZcodeError::of(codes::STALE_GENERATION));
        }
        if !view.ready {
            return Err(ZcodeError::of(codes::NOT_READY));
        }
        Ok(view)
    }

    /// autoResolution 前置（答案与权限共用）：恰一帧 snooze，必须 Ok
    /// （accepted/duplicate/**noop** = 已暂停）**且**卡仍在宿主集合，否则零 resolve。
    ///
    /// 返回 `Some(receipt)` = 已落账的保守回执（调用方直接返回）；`None` = 计时已
    /// 暂停且卡仍在，可以 resolve。
    async fn snooze_before_resolve(
        &self,
        ctx: &ActionContext,
        target: &BoundTarget,
        pending: &dyn PendingPort,
        interaction_id: &str,
        auto_resolution: bool,
    ) -> Option<ActionReceipt> {
        if !auto_resolution {
            return None;
        }
        if let Err(error) = pending
            .snooze(target, interaction_id, PROTOCOL_CLIENT_ID, self.ack_timeout)
            .await
        {
            // resolve 从未写出（可证明零写）：释放在途允许重试；snooze 本身幂等
            // （重复/迟到 noop 属已暂停），不会造成双暂停副作用。
            pending.clear_local_inflight(target, interaction_id);
            let (state, reason_code) = classify_port_error(&error);
            let receipt = self.make_receipt(ctx, target, state, reason_code);
            self.record(&receipt);
            return Some(receipt);
        }
        if !pending.host_has_pending(target, interaction_id) {
            // snooze 已写出但宿主集合已无此卡：不猜是否受理，零 resolve。
            pending.clear_local_inflight(target, interaction_id);
            let receipt = self.make_receipt(
                ctx,
                target,
                ActionState::Unknown,
                Some(codes::STALE_PENDING.to_owned()),
            );
            self.record(&receipt);
            return Some(receipt);
        }
        None
    }

    /// resolve 之后的共享收口（答案与权限同一状态机：回归共用一套用例）。
    ///
    /// - 写后非 `accepted` 且宿主已撤卡 → `unknown/stale_pending`（绝不谎称受理）；
    /// - `accepted` → 本地消费并落账，[`CONFIRM_TIMEOUT`] 内观察到宿主撤卡才
    ///   `confirmed`，超时停在 `accepted`；
    /// - `send_failed`（桥保证零写）与 `rejected`/`noop`（可证明未生效）释放在途；
    ///   写后 `unknown`（含 ACK 超窗）保持在途闸，防重复审批。
    ///
    /// 计划反馈的收口：反馈被宿主受理即 `accepted`；它**不是批准**，不升级
    /// `confirmed`。宿主撤卡/仍保留 pending 都不改变「意见已发送」的事实。
    async fn finish_plan_feedback(
        &self,
        target: &BoundTarget,
        pending: &dyn PendingPort,
        interaction_id: &str,
        baseline: u64,
        mut receipt: ActionReceipt,
    ) -> ActionReceipt {
        if receipt.state != ActionState::Accepted
            && !pending.host_has_pending(target, interaction_id)
        {
            receipt.state = ActionState::Unknown;
            receipt.reason_code = Some(codes::STALE_PENDING.to_owned());
        }
        if receipt.state == ActionState::Accepted {
            pending.mark_resolved_local(target, interaction_id);
            self.record(&receipt);
            // 只观察宿主是否撤卡，不把撤卡当成批准；超时仍保持 accepted。
            let _ = pending
                .wait_host_cleared(target, interaction_id, baseline, self.confirm_timeout)
                .await;
        } else if matches!(
            receipt.state,
            ActionState::SendFailed | ActionState::Rejected | ActionState::Noop
        ) {
            pending.clear_local_inflight(target, interaction_id);
        }
        self.record(&receipt);
        receipt
    }

    /// 计划批准的终态收口：撤卡**不等于**获批（deny 也会撤卡）。
    ///
    /// 只有观察到计划模式退出（`planEnabled=false` 或 effective mode 非 plan）
    /// 才升级 `confirmed`；撤卡但模式仍为 plan/不可读时停在 `unknown`，绝不把
    /// “turn 终止”误报成批准。无 stop 端口 / 无模式证据时停在 `accepted`。
    async fn finish_plan_resolve(
        &self,
        target: &BoundTarget,
        pending: &dyn PendingPort,
        interaction_id: &str,
        baseline: u64,
        mut receipt: ActionReceipt,
    ) -> ActionReceipt {
        if receipt.state != ActionState::Accepted
            && !pending.host_has_pending(target, interaction_id)
        {
            receipt.state = ActionState::Unknown;
            receipt.reason_code = Some(codes::STALE_PENDING.to_owned());
        }
        if receipt.state == ActionState::Accepted {
            pending.mark_resolved_local(target, interaction_id);
            self.record(&receipt);
            if pending
                .wait_host_cleared(target, interaction_id, baseline, self.confirm_timeout)
                .await
            {
                match self.plan_mode_after(target).await {
                    Some(true) => {
                        receipt.state = ActionState::Confirmed;
                        receipt.reason_code = None;
                    }
                    Some(false) => {
                        // 撤卡但仍在 plan mode：deny/ended turn 等，不能假确认。
                        receipt.state = ActionState::Unknown;
                        receipt.reason_code = None;
                    }
                    None => {
                        // 没有模式证据：只承认已受理，不升级 confirmed。
                    }
                }
            }
        } else if matches!(
            receipt.state,
            ActionState::SendFailed | ActionState::Rejected | ActionState::Noop
        ) {
            pending.clear_local_inflight(target, interaction_id);
        }
        self.record(&receipt);
        receipt
    }

    /// 是否有证据表明计划模式已经退出；`None` = 无法读取/未宣告。
    async fn plan_mode_after(&self, target: &BoundTarget) -> Option<bool> {
        let stop = self.stop.as_ref()?;
        let deadline = tokio::time::Instant::now() + PLAN_APPROVAL_CONFIRM_TIMEOUT;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return None;
            }
            if let Ok(view) = stop
                .session(target, remaining.min(Duration::from_millis(200)))
                .await
            {
                let Some(mode) = view
                    .selection
                    .as_ref()
                    .and_then(|selection| selection.mode.as_ref())
                else {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                };
                if mode.plan_enabled == Some(false) {
                    return Some(true);
                }
                if mode.plan_enabled == Some(true)
                    || mode.effective_mode == Some(CollaborationMode::Plan)
                {
                    return Some(false);
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn finish_resolve(
        &self,
        target: &BoundTarget,
        pending: &dyn PendingPort,
        interaction_id: &str,
        baseline: u64,
        mut receipt: ActionReceipt,
    ) -> ActionReceipt {
        if receipt.state != ActionState::Accepted
            && !pending.host_has_pending(target, interaction_id)
        {
            // 宿主在 ACK 前已撤卡且没有 accepted ACK：不猜受理，保守 unknown。
            receipt.state = ActionState::Unknown;
            receipt.reason_code = Some(codes::STALE_PENDING.to_owned());
        }
        if receipt.state == ActionState::Accepted {
            // 本地消费 ≠ 宿主撤卡：先收口在途，再等宿主自己的整体替换。
            pending.mark_resolved_local(target, interaction_id);
            self.record(&receipt);
            if pending
                .wait_host_cleared(target, interaction_id, baseline, self.confirm_timeout)
                .await
            {
                // 只有「代数前进 + 卡消失」才是因果终态；超时停在 accepted。
                receipt.state = ActionState::Confirmed;
                receipt.reason_code = None;
            }
        } else if receipt.state == ActionState::SendFailed {
            // 确证零写：释放本地在途，用户可重试同一张卡。
            pending.clear_local_inflight(target, interaction_id);
        } else if matches!(receipt.state, ActionState::Rejected | ActionState::Noop) {
            // 宿主显式拒绝/无需处理且卡仍在：本次应答可证明未生效，放开重试；
            // 写后 unknown（含 ACK 超窗）保持闸（防双目重复作答），只由宿主
            // 后续撤卡帧或换代释放。
            pending.clear_local_inflight(target, interaction_id);
        }
        self.record(&receipt);
        receipt
    }

    /// 等**已确认**的 control（`activeWorks` 是数组）到达：宿主 control 帧迟到/
    /// 重订阅窗口内最多等 `initial_control_timeout`（生产 [`INITIAL_CONTROL_TIMEOUT`]）。
    ///
    /// 这是**端到端**上界：单一 deadline 从首次轮询起算，每次 `StopPort::session`
    /// 读都只拿到**剩余期限**作为硬预算（生产实现把预算分给内部重订阅 RPC；不取消
    /// future、不留下未激活订阅），因此 10s 窗不会被单次读拖成 ~30s。
    ///
    /// - 已确认且**新鲜**（`ready=true` 且 `activeWorks` 是数组，含显式 `[]`）→
    ///   立即返回视图（`[]` 由授权层给 `stale_pending`；`ready=false` 的旧投影
    ///   不算「已确认」）；
    /// - 瞬时不可读（`not_ready`/`offline`）不是结论：继续轮询到期限；
    /// - 目标域失配（视图不再是精确目标：兄弟会话/旧代际）→ 立即
    ///   `no_session` / `stale_generation`，绝不空转到窗尽、也绝不拿它授权；
    /// - 窗尽 → `not_ready`（零 stop；上游按保守 `unknown` 收口）。
    ///
    /// 轮询间隔 ≤ `initial_control_poll`（有界、不忙等）。
    async fn wait_for_stop_control(
        &self,
        stop: &dyn StopPort,
        target: &BoundTarget,
    ) -> ZResult<SessionView> {
        let deadline = tokio::time::Instant::now()
            .checked_add(self.initial_control_timeout)
            .unwrap_or_else(tokio::time::Instant::now);
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err(ZcodeError::of(codes::NOT_READY));
            }
            // 单次读只拿剩余预算（端口契约：到期以 not_ready 收口）；读挂住也不得
            // 越过总窗，且不靠取消 future 收口（那会绕过桥的重订阅清理）。
            match stop.session(target, remaining).await {
                Err(error) if is_transient_stop_read_error(&error) => {
                    // 重订阅窗口/桥暂离线不是结论：继续轮询到期限。
                }
                Err(error) => return Err(error),
                Ok(view) => {
                    // 端口契约保证视图属于精确目标；仍在此复核，绝不拿兄弟/旧代际视图
                    // 等待或授权。
                    if view.session_id != target.session_id {
                        return Err(ZcodeError::of(codes::NO_SESSION));
                    }
                    if view.generation != target.bridge_generation() {
                        return Err(ZcodeError::of(codes::STALE_GENERATION));
                    }
                    // `ready=false` 但 control 仍留在投影里的旧视图不算已确认：
                    // 授权层会按 not_ready 拒绝，等待窗不能被它提前花掉。
                    if view.ready && view.control.is_some() {
                        return Ok(view);
                    }
                }
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return Err(ZcodeError::of(codes::NOT_READY));
            }
            let remaining = deadline.saturating_duration_since(now);
            tokio::time::sleep(self.initial_control_poll.min(remaining)).await;
        }
    }

    /// 构造并**恰一次**调用 resolveInteraction 端口（channel/method/信封与探针一致）。
    async fn dispatch_resolve(
        &self,
        ctx: &ActionContext,
        target: &BoundTarget,
        interaction_id: &str,
        answer: Value,
    ) -> ActionReceipt {
        let envelope = serde_json::json!({
            "commandId": new_command_id(),
            // 协议身份与握手同源；device_id 不进协议信封（官方校验握手身份）。
            "clientId": PROTOCOL_CLIENT_ID,
            "sessionId": target.session_id,
            "type": RESOLVE_INTERACTION_TYPE,
            "payload": { "interactionId": interaction_id, "answer": answer },
            "issuedAt": now_ms(),
        });
        let (state, reason_code) = match self
            .bridge
            .call(
                target,
                AGENT_CHANNEL,
                AGENT_SEND_COMMAND_METHOD,
                vec![envelope],
                self.ack_timeout,
            )
            .await
        {
            Err(error) => classify_port_error(&error),
            Ok(ack) => classify_ack(&ack),
        };
        self.make_receipt(ctx, target, state, reason_code)
    }

    /// 构造并**恰一次**调用 stop 端口（channel/method/信封与探针 `InteractionCommandLoop`
    /// 同形）：`type=stop`、`payload={expectedForegroundExecutionId}`，无重发、无
    /// `sendText` 合成、无 CLI 降级。
    async fn dispatch_stop(
        &self,
        ctx: &ActionContext,
        target: &BoundTarget,
        execution_id: &str,
    ) -> ActionReceipt {
        let envelope = serde_json::json!({
            "commandId": new_command_id(),
            // 协议身份与握手同源；device_id 不进协议信封（官方校验握手身份）。
            "clientId": PROTOCOL_CLIENT_ID,
            "sessionId": target.session_id,
            "type": STOP_TYPE,
            "payload": { "expectedForegroundExecutionId": execution_id },
            "issuedAt": now_ms(),
        });
        // **C-2（Blocker 2）**：手动 Stop 也把目标回合一路带到 writer 的首次接纳
        // 前复核（只带回合资格，不要求队列身份）。命令层 fresh control 复核之后、
        // 真正写帧之前回合已结束/已换 → `NotSubmitted`（确证零写），不得再写 stop。
        let call = self
            .bridge
            .call_with_turn_eligibility(
                target,
                AGENT_CHANNEL,
                AGENT_SEND_COMMAND_METHOD,
                vec![envelope],
                self.ack_timeout,
                WriteEligibility {
                    expected_foreground_execution_id: Some(execution_id.to_owned()),
                    requires_idle_input: false,
                    deadline: None,
                },
            )
            .await;
        let (state, reason_code) = match call {
            // 确证零写：明确的发送失败，不得冒充「可能已写」。
            QueueGuardedCall::NotSubmitted(error) => (ActionState::SendFailed, Some(error.code)),
            QueueGuardedCall::Written(Ok(ack)) => classify_ack(&ack),
            QueueGuardedCall::Written(Err(error)) => classify_port_error(&error),
            QueueGuardedCall::Unknown(_) => {
                (ActionState::Unknown, Some(codes::WRITE_UNKNOWN.to_owned()))
            }
        };
        self.make_receipt(ctx, target, state, reason_code)
    }

    /// 组装回执（actionId/session/generation 只来自可信上下文）。
    fn make_receipt(
        &self,
        ctx: &ActionContext,
        target: &BoundTarget,
        state: ActionState,
        reason_code: Option<String>,
    ) -> ActionReceipt {
        ActionReceipt {
            action_id: ctx.action_id.clone(),
            session_id: target.session_id.clone(),
            generation: target.generation,
            state,
            reason_code,
            send_admission: None,
        }
    }

    /// 落账回执；失败时只记错误码（不得对手机谎报失败）。
    fn record(&self, receipt: &ActionReceipt) {
        if let Err(error) = self.actions.record_result(receipt) {
            log::error!("zcode_actions: receipt not persisted: {error:?}");
        }
    }

    /// 构造信封并**恰一次**调用发送端口（无重发、无第二次 sendText、无 CLI 降级）。
    ///
    /// `queue_delivery` 为 `true` 时在 `payload` 里显式携带官方
    /// `requestedDelivery="queue"`：这只是**本次动作**的投递意向，排队与否仍由宿主
    /// admission 决定（ACK 的 `result.delivery` 才是结论）；本端不改全局
    /// followupMode、不发 stop、不建本地队列。
    ///
    /// 超时由端口拥有：`ack_timeout` 原样传入，桥按它给 RPC 待答条目设期限并在超窗时
    /// 自行清账；这里**不**外套 `tokio::time::timeout`（取消 future 会绕过桥的
    /// `unregister_rpc`，留下永不回收的 pending waiter）。
    #[allow(clippy::too_many_arguments)]
    async fn dispatch_send(
        &self,
        ctx: &ActionContext,
        target: &BoundTarget,
        text: String,
        queue_delivery: bool,
        start_now: bool,
        held_queue: Option<&HeldQueueChoice>,
        expected_queue: Option<&super::local_queue::types::PriorityQueueExpectation>,
        stop_already_confirmed: bool,
        deadline: Option<tokio::time::Instant>,
    ) -> PreparedResult<ActionReceipt> {
        let mut payload = serde_json::json!({ "text": text });
        if queue_delivery {
            payload["requestedDelivery"] = Value::from(REQUESTED_DELIVERY_QUEUE);
        } else if start_now {
            payload["requestedDelivery"] = Value::from("startNow");
        }
        // 手机自定义的 `heldQueue` 形状必须展平为官方两个字段；未选择时一个都不带。
        if let Some(choice) = held_queue {
            payload["heldQueueDisposition"] = Value::from(choice.disposition.as_wire());
            payload["expectedHeldQueueItemIds"] = serde_json::json!(choice.expected_queue_item_ids);
        }
        let command_id = new_command_id();
        let envelope = serde_json::json!({
            "commandId": command_id,
            // 协议身份与握手同源；device_id 不进协议信封（官方校验握手身份）。
            "clientId": PROTOCOL_CLIENT_ID,
            "sessionId": target.session_id,
            "type": SEND_TEXT_TYPE,
            "payload": payload,
            "issuedAt": now_ms(),
        });
        // 完整 ACK 校验通过后才持久化宿主的实际投递结论。
        // C01（review Blocker 1）：插队发送同样把队列身份带到 actor 写帧前。
        // C01：带期待值时用类型化结果区分「确证未提交」与「已提交但结果不明」。
        let ack_result = match expected_queue {
            Some(expected) => {
                let call = self
                    .bridge
                    .call_with_queue_expectation(
                        target,
                        AGENT_CHANNEL,
                        AGENT_SEND_COMMAND_METHOD,
                        vec![envelope],
                        self.ack_timeout,
                        &expected.item_ids,
                        expected.required_choice(),
                        // C01：插队发送必须已确认空闲（无未决交互、无活动回合）；
                        // 命令层检查之后到真正写帧之间的漂移由 writer 再核。
                        super::types::WriteEligibility {
                            expected_foreground_execution_id: None,
                            requires_idle_input: true,
                            deadline,
                        },
                    )
                    .await;
                // **C01（review 第 3 轮 Blocker 2）**：确证零写必须以**确定失败状态**
                // 到达服务层，否则会被与 ACK 超时混为一谈。这里把 `NotSubmitted`
                // 直接映射成 `SendFailed`（服务层按既有写前失败路径把本地项放回
                // queued），`Submitted(Err)` 才归 Unknown（可能已写出）。
                match call {
                    super::types::QueueGuardedCall::NotSubmitted(error) => {
                        // **第 6 轮复审 Blocker 2**：确证零写必须以 `Err(BeforeWrite)`
                        // 到达服务层 —— 它按「阶段」而不是按收据状态分流。
                        //
                        // 停止已确认时用 `INVALID_ACTION` 作为码，服务层据此走
                        // 「确认停止后写前拒发」分支（operation Unknown、本地项
                        // Queued、保留复核屏障）。空闲直发沿用原码（`SendFailed`）。
                        let code = if stop_already_confirmed {
                            ZcodeError::of(codes::INVALID_ACTION)
                        } else {
                            error
                        };
                        return Err(PreparedDispatchError::BeforeWrite(code));
                    }
                    super::types::QueueGuardedCall::Written(result) => match result {
                        Ok(value) => Ok(value),
                        // 已写但无可信 ACK：独立事实码（client_mismatch 保留原码）。
                        Err(error) if error.is(codes::CLIENT_MISMATCH) => Err(error),
                        Err(_) => Err(ZcodeError::of(codes::WRITTEN_UNCONFIRMED)),
                    },
                    // 写出未知：独立事实码，绝不冒充零写。
                    super::types::QueueGuardedCall::Unknown(_error) => {
                        Err(ZcodeError::of(codes::WRITE_UNKNOWN))
                    }
                }
            }
            None => {
                // **C-2 / Major 4**：普通写入口也拿 writer 的「接纳事实」。
                // 就绪失败/代际失效 = 确证零写 → BeforeWrite（不得按 offline 猜成
                // 可能已写）；已接纳后的失败仍按可能已写结算。
                let (fact, result) = self
                    .bridge
                    .call_with_write_fact(
                        target,
                        AGENT_CHANNEL,
                        AGENT_SEND_COMMAND_METHOD,
                        vec![envelope],
                        self.ack_timeout,
                    )
                    .await;
                match (fact, result) {
                    (WriteFact::NotWritten, Err(error)) => {
                        return Err(PreparedDispatchError::BeforeWrite(error))
                    }
                    (_, Ok(ack)) => Ok(ack),
                    (_, Err(error)) => Err(error),
                }
            }
        };
        let (state, reason_code, delivery) = match ack_result {
            Err(error) => {
                let (state, reason_code) = classify_port_error(&error);
                (state, reason_code, None)
            }
            // 发送成功只认完整 `inputAccepted` 四元组（F2）：仅 `status=accepted`
            // 但没有受理对象的 ACK 一律 unknown，草稿/附件保留。
            Ok(ack) => classify_send_ack(&ack, &command_id),
        };
        Ok(ActionReceipt {
            action_id: ctx.action_id.clone(),
            session_id: target.session_id.clone(),
            generation: target.generation,
            state,
            reason_code,
            send_admission: delivery.map(|delivery| SendAdmission {
                delivery,
                input_id: command_id,
            }),
        })
    }
}

// ============================================================
// 生产端口：BridgeManager
// ============================================================

impl CommandPort for BridgeManager {
    /// 在绑定会话的桥上发一次 RPC。
    ///
    /// 调用方传入 `args = [envelope]`；本适配层按 E3 合同把它包成官方 params
    /// `{workspacePath, workspaceIdentity?, envelope}`（探针 `SendOnceLoop` 同形），
    /// workspace 归属只来自 [`BoundTarget`]（精确 listing 产物），不接受手机自报。
    fn call<'a>(
        &'a self,
        target: &'a BoundTarget,
        channel: &'a str,
        method: &'a str,
        args: Vec<Value>,
        timeout: Duration,
    ) -> BoxFuture<'a, ZResult<Value>> {
        Box::pin(async move {
            let mut args = args.into_iter();
            let envelope = args
                .next()
                .ok_or_else(|| ZcodeError::of(codes::INVALID_ACTION))?;
            if args.next().is_some() {
                // 信封之外的多余参数一律拒绝（HTTP 不得注入任意 wire 字段）。
                return Err(ZcodeError::of(codes::INVALID_ACTION));
            }
            let mut params = Map::new();
            params.insert(
                "workspacePath".to_owned(),
                Value::from(target.workspace_path.clone()),
            );
            if let Some(identity) = &target.workspace_identity {
                params.insert(
                    "workspaceIdentity".to_owned(),
                    Value::from(identity.clone()),
                );
            }
            params.insert("envelope".to_owned(), envelope);
            // ACK 窗原样交给桥的 RPC 待答条目：生产 20s 由桥自己的期限收口并清账。
            BridgeManager::call_with_timeout(
                self,
                target,
                channel,
                method,
                vec![Value::Object(params)],
                timeout,
            )
            .await
        })
    }

    /// **C01 / R04**：插队写帧把官方队列身份带进桥的 actor 就绪闸。
    /// 参数封装与 [`Self::call`] 逐字一致，唯一差别是随行队列身份。
    #[allow(clippy::too_many_arguments)]
    fn call_with_queue_expectation<'a>(
        &'a self,
        target: &'a BoundTarget,
        channel: &'a str,
        method: &'a str,
        args: Vec<Value>,
        timeout: Duration,
        queue_item_ids: &'a [String],
        requires_choice: bool,
        eligibility: super::types::WriteEligibility,
    ) -> BoxFuture<'a, super::types::QueueGuardedCall> {
        Box::pin(async move {
            // 与普通 `call` 同一校验：恰好一个信封，多余参数一律拒绝（零帧）。
            let mut args = args.into_iter();
            let Some(envelope) = args.next() else {
                return super::types::QueueGuardedCall::NotSubmitted(ZcodeError::of(
                    codes::INVALID_ACTION,
                ));
            };
            if args.next().is_some() {
                return super::types::QueueGuardedCall::NotSubmitted(ZcodeError::of(
                    codes::INVALID_ACTION,
                ));
            }
            let mut params = Map::new();
            params.insert(
                "workspacePath".to_owned(),
                Value::from(target.workspace_path.clone()),
            );
            if let Some(identity) = &target.workspace_identity {
                params.insert(
                    "workspaceIdentity".to_owned(),
                    Value::from(identity.clone()),
                );
            }
            params.insert("envelope".to_owned(), envelope);
            BridgeManager::call_with_timeout_and_queue_expectation(
                self,
                target,
                channel,
                method,
                vec![Value::Object(params)],
                timeout,
                queue_item_ids.to_vec(),
                requires_choice,
                eligibility,
            )
            .await
        })
    }

    /// **C-2**：手动 Stop 的写入口——只携带回合资格（目标前台执行 id），
    /// 不按队列身份拒绝；执行 id 一路带到 writer 的首次接纳前复核。
    fn call_with_turn_eligibility<'a>(
        &'a self,
        target: &'a BoundTarget,
        channel: &'a str,
        method: &'a str,
        args: Vec<Value>,
        timeout: Duration,
        eligibility: WriteEligibility,
    ) -> BoxFuture<'a, QueueGuardedCall> {
        Box::pin(async move {
            let mut args = args.into_iter();
            let Some(envelope) = args.next() else {
                return QueueGuardedCall::NotSubmitted(ZcodeError::of(codes::INVALID_ACTION));
            };
            if args.next().is_some() {
                return QueueGuardedCall::NotSubmitted(ZcodeError::of(codes::INVALID_ACTION));
            }
            let mut params = Map::new();
            params.insert(
                "workspacePath".to_owned(),
                Value::from(target.workspace_path.clone()),
            );
            if let Some(identity) = &target.workspace_identity {
                params.insert(
                    "workspaceIdentity".to_owned(),
                    Value::from(identity.clone()),
                );
            }
            params.insert("envelope".to_owned(), envelope);
            BridgeManager::call_with_timeout_and_turn_eligibility(
                self,
                target,
                channel,
                method,
                vec![Value::Object(params)],
                timeout,
                eligibility,
            )
            .await
        })
    }

    /// **C-2 / Major 4**：普通写入口的接纳事实回执。
    fn call_with_write_fact<'a>(
        &'a self,
        target: &'a BoundTarget,
        channel: &'a str,
        method: &'a str,
        args: Vec<Value>,
        timeout: Duration,
    ) -> BoxFuture<'a, (WriteFact, ZResult<Value>)> {
        Box::pin(async move {
            let mut args = args.into_iter();
            let Some(envelope) = args.next() else {
                return (
                    WriteFact::NotWritten,
                    Err(ZcodeError::of(codes::INVALID_ACTION)),
                );
            };
            if args.next().is_some() {
                return (
                    WriteFact::NotWritten,
                    Err(ZcodeError::of(codes::INVALID_ACTION)),
                );
            }
            let mut params = Map::new();
            params.insert(
                "workspacePath".to_owned(),
                Value::from(target.workspace_path.clone()),
            );
            if let Some(identity) = &target.workspace_identity {
                params.insert(
                    "workspaceIdentity".to_owned(),
                    Value::from(identity.clone()),
                );
            }
            params.insert("envelope".to_owned(), envelope);
            BridgeManager::call_with_timeout_tracked(
                self,
                target,
                channel,
                method,
                vec![Value::Object(params)],
                timeout,
            )
            .await
        })
    }
}

// ============================================================
// 测试
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Mutex;
    use tokio::sync::Semaphore;

    use crate::database::dao::settings;
    use crate::services::zcode_control::types::AnswerEntry;

    const SESSION: &str = "sess_0123456789abcdef0123456789abcdef";
    const GEN: u64 = 7;
    const DEVICE: &str = "phone-1";

    fn target() -> BoundTarget {
        BoundTarget {
            session_id: SESSION.to_string(),
            workspace_path: "/tmp/ws".to_string(),
            workspace_identity: Some("ws-identity".to_string()),
            workspace_key: "ws-identity".to_string(),
            generation: GEN,
            bridge_generation: None,
            binding_lease: None,
        }
    }

    fn ctx(action_id: &str) -> ActionContext {
        ActionContext {
            action_id: action_id.to_string(),
            device_id: DEVICE.to_string(),
            device_name: "iPhone".to_string(),
        }
    }

    fn send_action(text: &str) -> ControlAction {
        send_action_at(GEN, text)
    }

    fn send_action_at(generation: u64, text: &str) -> ControlAction {
        ControlAction::Send {
            session_id: SESSION.to_string(),
            generation,
            text: text.to_string(),
            held_queue: None,
        }
    }

    /// 合成 send ACK 里的 commandId 占位：真实值只有出站时才生成，由 FakeBridge
    /// 在应答前替换为信封里的 `commandId`（F2 要求 `result.inputId` 与之相等）。
    const ACK_COMMAND_ID_PLACEHOLDER: &str = "$COMMAND_ID";

    fn accepted_body() -> Value {
        serde_json::json!({
            "status": "accepted",
            "result": {
                "type": "inputAccepted",
                "inputId": ACK_COMMAND_ID_PLACEHOLDER,
                "delivery": "startNow",
            },
        })
    }

    /// 把测试应答里的占位受理对象绑定到本次出站 `commandId`（仅测试替身）。
    fn bind_ack_command_id(body: &mut Value, command_id: Option<&str>) {
        let (Some(command_id), Some(result)) = (
            command_id,
            body.get_mut("result").and_then(Value::as_object_mut),
        ) else {
            return;
        };
        if result.get("inputId").and_then(Value::as_str) == Some(ACK_COMMAND_ID_PLACEHOLDER) {
            result.insert("inputId".to_owned(), Value::from(command_id));
        }
    }

    /// 一次出站帧记录（测试观测：channel/method/args 原样）。
    #[derive(Debug, Clone)]
    struct Frame {
        target: BoundTarget,
        channel: String,
        method: String,
        args: Vec<Value>,
    }

    /// 脚本化应答。
    #[derive(Debug, Clone)]
    enum Reply {
        Body(Value),
        Error(&'static str),
        /// 桥自己的 RPC 待答窗到期（写后无应答/ACK 丢失）：按真实桥口径在窗到期时
        /// 返回 `not_ready`（并自行清账），调用方只能靠这个期限收口。
        AckLost,
        /// 在应答窗的 `num/den` 比例后返回成功（模拟 15s/20s 的宿主 accepted）。
        BodyAfter {
            body: Value,
            num: u32,
            den: u32,
        },
        /// 在应答窗的 `num/den` 比例后返回端口错误（模拟桥内期限先到的竞态）。
        ErrorAfter {
            code: &'static str,
            num: u32,
            den: u32,
        },
    }

    /// 在途 future 的取消探针：只有 future 被 **drop**（而非正常返回）才会置位。
    struct CancelProbe<'a> {
        flag: &'a AtomicBool,
        armed: bool,
    }

    impl<'a> CancelProbe<'a> {
        fn new(flag: &'a AtomicBool) -> Self {
            Self { flag, armed: true }
        }

        fn disarm(mut self) {
            self.armed = false;
        }
    }

    impl Drop for CancelProbe<'_> {
        fn drop(&mut self) {
            if self.armed {
                self.flag.store(true, Ordering::SeqCst);
            }
        }
    }

    struct FakeBridge {
        frames: Mutex<Vec<Frame>>,
        reply: Mutex<Reply>,
        /// 按次应答队列（双击等并发场景：先到者取队首，空了回落到 `reply`）。
        queued_replies: Mutex<VecDeque<Reply>>,
        wire: AtomicUsize,
        /// 每记录一帧放行一个 permit（测试等待「帧已写出」）。
        recorded: Semaphore,
        /// 门控模式：记录后等 release permit 才应答。
        release: Semaphore,
        gated: bool,
        /// 每次调用收到的应答窗（断言「窗口原样交给端口」）。
        observed_timeouts: Mutex<Vec<Duration>>,
        /// 在途 future 被调用方取消过（生产上等价于桥 pending 泄漏）。
        cancelled: AtomicBool,
        /// **C01**：guarded 调用是否返回「确证未提交」（零帧）。
        /// 用于验证服务层把「停止已确认 + 零 send」结算为 Unknown + 留队。
        guarded_not_submitted: AtomicBool,
        /// **C01**：guarded 调用是否返回「写出未知」（已交给 writer，零帧可观测）。
        /// 用于锁住命令层把 `Unknown` 映射成独立事实码 `write_unknown`。
        guarded_unknown: AtomicBool,
    }

    impl FakeBridge {
        fn new(reply: Reply) -> Arc<Self> {
            Arc::new(Self {
                frames: Mutex::new(Vec::new()),
                reply: Mutex::new(reply),
                queued_replies: Mutex::new(VecDeque::new()),
                wire: AtomicUsize::new(0),
                recorded: Semaphore::new(0),
                release: Semaphore::new(0),
                gated: false,
                observed_timeouts: Mutex::new(Vec::new()),
                cancelled: AtomicBool::new(false),
                guarded_not_submitted: AtomicBool::new(false),
                guarded_unknown: AtomicBool::new(false),
            })
        }

        fn gated() -> Arc<Self> {
            Arc::new(Self {
                frames: Mutex::new(Vec::new()),
                reply: Mutex::new(Reply::Body(accepted_body())),
                queued_replies: Mutex::new(VecDeque::new()),
                wire: AtomicUsize::new(0),
                recorded: Semaphore::new(0),
                release: Semaphore::new(0),
                gated: true,
                observed_timeouts: Mutex::new(Vec::new()),
                cancelled: AtomicBool::new(false),
                guarded_not_submitted: AtomicBool::new(false),
                guarded_unknown: AtomicBool::new(false),
            })
        }

        fn set_reply(&self, reply: Reply) {
            *self.reply.lock().unwrap() = reply;
        }

        /// 排一次应答（先到先得；队列空时回落到 [`Self::reply`]）。
        fn queue_reply(&self, reply: Reply) {
            self.queued_replies.lock().unwrap().push_back(reply);
        }

        fn wire(&self) -> usize {
            self.wire.load(Ordering::SeqCst)
        }

        fn frames(&self) -> Vec<Frame> {
            self.frames.lock().unwrap().clone()
        }

        fn envelope(&self, index: usize) -> Value {
            self.frames()[index].args[0].clone()
        }

        fn observed_timeouts(&self) -> Vec<Duration> {
            self.observed_timeouts.lock().unwrap().clone()
        }

        fn cancelled(&self) -> bool {
            self.cancelled.load(Ordering::SeqCst)
        }
    }

    impl CommandPort for FakeBridge {
        /// C01：假体显式选择支持队列闸——它没有真实出站窗口，直接转发即可
        /// （默认实现是 fail-closed 的「未提交」，会让既有正例凭空失败）。
        fn call_with_queue_expectation<'a>(
            &'a self,
            target: &'a BoundTarget,
            channel: &'a str,
            method: &'a str,
            args: Vec<Value>,
            timeout: Duration,
            _queue_item_ids: &'a [String],
            _requires_choice: bool,
            _eligibility: crate::services::zcode_control::types::WriteEligibility,
        ) -> BoxFuture<'a, crate::services::zcode_control::types::QueueGuardedCall> {
            Box::pin(async move {
                if self.guarded_not_submitted.load(Ordering::SeqCst) {
                    // 确证零写路径：不记录帧、不递增 wire。
                    return crate::services::zcode_control::types::QueueGuardedCall::NotSubmitted(
                        ZcodeError::of(codes::NOT_READY),
                    );
                }
                if self.guarded_unknown.load(Ordering::SeqCst) {
                    // 写出未知路径：已交给 writer 但无法确认是否写出（这里可观测为空，
                    // 命令层不得据此当零写）。
                    return crate::services::zcode_control::types::QueueGuardedCall::Unknown(
                        ZcodeError::offline(),
                    );
                }
                let result = CommandPort::call(self, target, channel, method, args, timeout).await;
                // 假体没有「入队后又超时」的分离：一律按已写语义返回。
                crate::services::zcode_control::types::QueueGuardedCall::Written(result)
            })
        }

        /// **C-2**：假体显式支持「只带回合资格」的手动 Stop 写入口（无真实出站
        /// 窗口，直接转发；默认实现 fail-closed 会让既有 Stop 正例凭空失败）。
        fn call_with_turn_eligibility<'a>(
            &'a self,
            target: &'a BoundTarget,
            channel: &'a str,
            method: &'a str,
            args: Vec<Value>,
            timeout: Duration,
            _eligibility: WriteEligibility,
        ) -> BoxFuture<'a, QueueGuardedCall> {
            Box::pin(async move {
                if self.guarded_not_submitted.load(Ordering::SeqCst) {
                    return QueueGuardedCall::NotSubmitted(ZcodeError::of(codes::NOT_READY));
                }
                if self.guarded_unknown.load(Ordering::SeqCst) {
                    return QueueGuardedCall::Unknown(ZcodeError::offline());
                }
                let result = CommandPort::call(self, target, channel, method, args, timeout).await;
                QueueGuardedCall::Written(result)
            })
        }

        fn call_with_write_fact<'a>(
            &'a self,
            target: &'a BoundTarget,
            channel: &'a str,
            method: &'a str,
            args: Vec<Value>,
            timeout: Duration,
        ) -> BoxFuture<'a, (WriteFact, ZResult<Value>)> {
            Box::pin(async move {
                if self.guarded_not_submitted.load(Ordering::SeqCst) {
                    return (WriteFact::NotWritten, Err(ZcodeError::of(codes::NOT_READY)));
                }
                match self.call(target, channel, method, args, timeout).await {
                    Ok(value) => (WriteFact::Written, Ok(value)),
                    Err(error) => (WriteFact::Unknown, Err(error)),
                }
            })
        }

        fn call<'a>(
            &'a self,
            target: &'a BoundTarget,
            channel: &'a str,
            method: &'a str,
            args: Vec<Value>,
            timeout: Duration,
        ) -> BoxFuture<'a, ZResult<Value>> {
            Box::pin(async move {
                self.observed_timeouts.lock().unwrap().push(timeout);
                // 出站信封的 commandId：合成 send ACK 的 `result.inputId` 必须与它一致。
                let command_id = args
                    .first()
                    .and_then(|envelope| envelope.get("commandId"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                {
                    self.frames.lock().unwrap().push(Frame {
                        target: target.clone(),
                        channel: channel.to_owned(),
                        method: method.to_owned(),
                        args,
                    });
                    self.wire.fetch_add(1, Ordering::SeqCst);
                    self.recorded.add_permits(1);
                }
                if self.gated {
                    let _ = self.release.acquire().await;
                }
                let probe = CancelProbe::new(&self.cancelled);
                let reply = self
                    .queued_replies
                    .lock()
                    .unwrap()
                    .pop_front()
                    .unwrap_or_else(|| self.reply.lock().unwrap().clone());
                let scale = |num: u32, den: u32| timeout.mul_f64(f64::from(num) / f64::from(den));
                let outcome = match reply {
                    Reply::Body(mut body) => {
                        bind_ack_command_id(&mut body, command_id.as_deref());
                        Ok(body)
                    }
                    Reply::Error(code) => Err(ZcodeError::of(code)),
                    Reply::AckLost => {
                        tokio::time::sleep(timeout).await;
                        Err(ZcodeError::of(codes::NOT_READY))
                    }
                    Reply::BodyAfter { mut body, num, den } => {
                        bind_ack_command_id(&mut body, command_id.as_deref());
                        tokio::time::sleep(scale(num, den)).await;
                        Ok(body)
                    }
                    Reply::ErrorAfter { code, num, den } => {
                        tokio::time::sleep(scale(num, den)).await;
                        Err(ZcodeError::of(code))
                    }
                };
                probe.disarm();
                outcome
            })
        }
    }

    fn sender(fake: &Arc<FakeBridge>, store: &DeviceStore) -> CommandSender {
        CommandSender::with_timeout(fake.clone(), store.clone(), Duration::from_millis(20))
    }

    fn row_count(store: &DeviceStore) -> i64 {
        store.with(|c| {
            c.query_row("SELECT COUNT(*) FROM zcode_actions", [], |r| r.get(0))
                .unwrap()
        })
    }

    fn audits(store: &DeviceStore) -> Vec<crate::database::dao::write_audit::AuditRow> {
        store.with(|c| crate::database::dao::write_audit::recent_conn(c, 100))
    }

    /// 同 actionId 同载荷：第二次只返回既有回执，线上恰一帧。
    #[tokio::test]
    async fn same_action_id_same_payload_returns_receipt_without_resend() {
        let store = DeviceStore::memory();
        let fake = FakeBridge::new(Reply::Body(accepted_body()));
        let sender = sender(&fake, &store);
        let (ctx, action) = (ctx("a-1"), send_action("你好\n第二行"));

        let first = sender.execute(&ctx, &target(), &action).await.unwrap();
        let second = sender.execute(&ctx, &target(), &action).await.unwrap();

        let wire_send_text_count = fake.wire();
        assert_eq!(wire_send_text_count, 1);
        assert_eq!(second.action_id, first.action_id);
        assert_eq!(first.state, ActionState::Accepted);
        assert_eq!(second.state, ActionState::Accepted);
        assert_eq!(second.session_id, SESSION);
        assert_eq!(second.generation, GEN);
        assert_eq!(row_count(&store), 1);
    }

    /// 生产只读查询路径（Hub 在连接/许可闸之前依赖的真实实现，不是 Hub fake）：
    /// 账本已有 accepted/unknown 时 `CommandSender::existing_receipt` 原样取回；
    /// 全程零出站帧、零新行、零新审计；跨设备/换载荷/换代际一律冲突。
    #[tokio::test]
    async fn existing_receipt_reads_ledger_without_frames_or_writes() {
        let store = DeviceStore::memory();
        let fake = FakeBridge::new(Reply::Body(accepted_body()));
        let sender = sender(&fake, &store);

        // 无行 → None，零帧零行（查询绝不写入）。
        assert!(sender
            .existing_receipt(&ctx("a-none"), &send_action("从未提交"))
            .await
            .unwrap()
            .is_none());
        assert_eq!(fake.wire(), 0);
        assert_eq!(row_count(&store), 0);

        // accepted：真实派发路径（reserve + record_result）落库，恰一帧。
        let accepted_action = send_action("已经被接下");
        let accepted = sender
            .execute(&ctx("a-accepted"), &target(), &accepted_action)
            .await
            .unwrap();
        assert_eq!(accepted.state, ActionState::Accepted);
        assert_eq!(fake.wire(), 1);

        // unknown：以真实账本 API 预留并落未知终态（ACK 窗尽/断网的生产收口）。
        let unknown_action = send_action("结果未知");
        let params = action_params(&unknown_action);
        let hash = payload_hash(unknown_action.kind(), SESSION, GEN, &params).unwrap();
        let summary = audit_summary(unknown_action.kind(), &params);
        assert_eq!(
            sender
                .actions
                .reserve_with_kind(
                    &ctx("a-unknown"),
                    &target(),
                    unknown_action.kind(),
                    &hash,
                    &summary,
                )
                .unwrap(),
            Reservation::New
        );
        let unknown = ActionReceipt {
            action_id: "a-unknown".into(),
            session_id: SESSION.into(),
            generation: GEN,
            state: ActionState::Unknown,
            reason_code: Some(codes::OFFLINE.into()),
            send_admission: None,
        };
        sender.actions.record_result(&unknown).unwrap();

        let rows_before = row_count(&store);
        let audits_before = audits(&store).len();
        let wire_before = fake.wire();

        // 两种终态都能取回；查询本身零帧、零新行、零新审计。
        for (action_id, action, expected) in [
            ("a-accepted", &accepted_action, &accepted),
            ("a-unknown", &unknown_action, &unknown),
        ] {
            let got = sender
                .existing_receipt(&ctx(action_id), action)
                .await
                .unwrap()
                .expect("账本已有行必须命中");
            assert_eq!(&got, expected, "{action_id} 必须原样取回");
        }
        assert_eq!(fake.wire(), wire_before, "只读查询绝不产生出站帧");
        assert_eq!(row_count(&store), rows_before, "查询绝不新增行");
        assert_eq!(audits(&store).len(), audits_before, "查询绝不新增审计");

        // 同 id 换载荷 → 冲突（绝不返回旧回执）。
        let err = sender
            .existing_receipt(&ctx("a-accepted"), &send_action("换了正文"))
            .await
            .unwrap_err();
        assert_eq!(err.code, codes::ACTION_PAYLOAD_CONFLICT);
        // 跨设备同 id → 冲突（不泄漏别的设备的回执）。
        let other_device = ActionContext {
            action_id: "a-accepted".into(),
            device_id: "phone-2".into(),
            device_name: "iPad".into(),
        };
        let err = sender
            .existing_receipt(&other_device, &accepted_action)
            .await
            .unwrap_err();
        assert_eq!(err.code, codes::ACTION_PAYLOAD_CONFLICT);
        // 换代际同 id → 冲突（绝不返回旧代际回执）。
        let err = sender
            .existing_receipt(&ctx("a-accepted"), &send_action_at(GEN + 1, "已经被接下"))
            .await
            .unwrap_err();
        assert_eq!(err.code, codes::ACTION_PAYLOAD_CONFLICT);
        assert_eq!(fake.wire(), wire_before, "冲突判定同样零帧");
        assert_eq!(row_count(&store), rows_before);
        assert_eq!(audits(&store).len(), audits_before);
    }

    /// Hub 盖好的精确目标：公开代际（Hub）用于校验/落账，桥投影代际只给桥内部。
    /// 真实 ActionStore/CommandSender + fake CommandPort：若 sender 仍用桥代际对拍，本用例必红。
    #[tokio::test]
    async fn real_sender_accepts_hub_stamped_target() {
        let store = DeviceStore::memory();
        let fake = FakeBridge::new(Reply::Body(accepted_body()));
        let sender = sender(&fake, &store);
        let hub_generation = GEN + 100;
        let mut target = target();
        target.bridge_generation = Some(GEN);
        target.generation = hub_generation;

        let receipt = sender
            .execute(
                &ctx("a-hub-stamped"),
                &target,
                &send_action_at(hub_generation, "合成正文"),
            )
            .await
            .expect("公开代际必须通过 sender 校验");
        assert_eq!(receipt.state, ActionState::Accepted);
        assert_eq!(receipt.generation, hub_generation, "回执盖公开代际");
        assert_eq!(fake.wire(), 1);

        let stored_generation: i64 = store.with(|c| {
            c.query_row("SELECT generation FROM zcode_actions", [], |r| r.get(0))
                .unwrap()
        });
        assert_eq!(stored_generation, hub_generation as i64, "账本存公开代际");

        // 反证：动作按桥代际盖章 → 旧代际拒绝，零第二帧。
        let err = sender
            .execute(
                &ctx("a-bridge-stamped"),
                &target,
                &send_action_at(GEN, "合成正文"),
            )
            .await
            .unwrap_err();
        assert!(err.is(codes::STALE_GENERATION));
        assert_eq!(fake.wire(), 1, "旧代际不得产生第二帧");
    }

    /// 同 actionId 换正文：action_payload_conflict，零第二帧、零新行。
    #[tokio::test]
    async fn action_id_reused_with_different_body_is_conflict() {
        let store = DeviceStore::memory();
        let fake = FakeBridge::new(Reply::Body(accepted_body()));
        let sender = sender(&fake, &store);
        let ctx = ctx("a-1");
        sender
            .execute(&ctx, &target(), &send_action("第一段"))
            .await
            .unwrap();

        let reused_id_error = sender
            .execute(&ctx, &target(), &send_action("第二段"))
            .await
            .unwrap_err();

        assert_eq!(reused_id_error.code, "action_payload_conflict");
        assert_eq!(fake.wire(), 1, "冲突不得产生第二帧");
        assert_eq!(row_count(&store), 1);
    }

    /// 写后 ACK 丢失：保守 unknown，重放同 id 零帧。
    #[tokio::test]
    async fn dropped_ack_after_write_is_unknown_and_never_resent() {
        let store = DeviceStore::memory();
        let fake = FakeBridge::new(Reply::AckLost);
        let sender = sender(&fake, &store);
        let (ctx, action) = (ctx("a-1"), send_action("写后断网"));

        let lost_ack = sender.execute(&ctx, &target(), &action).await.unwrap();
        let before_retry = fake.wire();
        let retry = sender.execute(&ctx, &target(), &action).await.unwrap();

        assert_eq!(lost_ack.state, ActionState::Unknown);
        assert_eq!(retry.state, ActionState::Unknown);
        let retry_wire_count = fake.wire() - before_retry;
        assert_eq!(retry_wire_count, 0);
        assert_eq!(fake.wire(), 1, "全生命周期只允许一帧");
    }

    /// 审计表不可写：预留整体回滚，零命令帧。
    #[tokio::test]
    async fn audit_storage_failure_is_zero_write() {
        let store = DeviceStore::memory();
        store.with(|c| c.execute_batch("DROP TABLE write_audit;").unwrap());
        let fake = FakeBridge::new(Reply::Body(accepted_body()));
        let sender = sender(&fake, &store);

        let err = sender
            .execute(&ctx("a-1"), &target(), &send_action("审计失败"))
            .await
            .unwrap_err();

        assert_eq!(err.code, "storage_failed");
        let commands_after_db_failure = fake.wire();
        assert_eq!(commands_after_db_failure, 0);
        assert_eq!(row_count(&store), 0, "审计失败不得留下账本行");
    }

    /// 正文出口：真实换行/中文/emoji 原样保留；签名只在开关打开时追加；`/` 开头不加。
    #[test]
    fn official_text_preserves_newlines_and_optional_device_signature() {
        assert_eq!(
            compose_official_text("phone", "第一行\n第二行", false).unwrap(),
            "第一行\n第二行"
        );
        assert_eq!(
            compose_official_text("phone", "第一行\n第二行", true).unwrap(),
            "第一行\n第二行 [mobile phone]"
        );
        assert_eq!(
            compose_official_text("手机📱", "表情🌏\n中文", true).unwrap(),
            "表情🌏\n中文 [mobile 手机📱]"
        );
        // CRLF 也不归一（终端 normalize 会把换行变字面 \n 两个字符，这里绝不走那条路）
        assert_eq!(
            compose_official_text("phone", "a\r\nb", false).unwrap(),
            "a\r\nb"
        );
        // 行首斜杠：不加签名（斜杠命令的任何附加文本都会使其失效）
        assert_eq!(
            compose_official_text("phone", "/compact", true).unwrap(),
            "/compact"
        );
        // 纯空白：invalid_action（零帧零行）
        assert_eq!(
            compose_official_text("phone", " \n\t ", true)
                .unwrap_err()
                .code,
            "invalid_action"
        );
        // 超预算：payload_too_large（写帧之前拒绝）
        let huge = "a".repeat(MAX_TEXT_BYTES + 1);
        assert_eq!(
            compose_official_text("phone", &huge, false)
                .unwrap_err()
                .code,
            "payload_too_large"
        );
        // 签名花名内换行折叠为空格（不得凭空多出一行）
        assert_eq!(
            compose_official_text("i\nPhone", "hi", true).unwrap(),
            "hi [mobile i Phone]"
        );
    }

    /// 已受理不因无关活动/多余 ACK 字段被升级为 confirmed。
    #[tokio::test]
    async fn accepted_is_not_confirmed_by_unrelated_activity() {
        let store = DeviceStore::memory();
        let mut ack = accepted_body();
        ack["activeWorks"] =
            serde_json::json!([{ "kind": "chat", "foregroundExecutionId": "exec-9" }]);
        ack["sessionActivity"] = serde_json::json!(3);
        let fake = FakeBridge::new(Reply::Body(ack));
        let sender = sender(&fake, &store);
        let (ctx, action) = (ctx("a-1"), send_action("正常一条"));

        let first = sender.execute(&ctx, &target(), &action).await.unwrap();
        let unrelated_activity_receipt = sender.execute(&ctx, &target(), &action).await.unwrap();

        assert_eq!(first.state, ActionState::Accepted);
        assert_eq!(unrelated_activity_receipt.state, ActionState::Accepted);
        assert_ne!(first.state, ActionState::Confirmed);
        assert_eq!(fake.wire(), 1);
    }

    /// 并发同 id：只派发一次，后到者拿既有保守回执。
    #[tokio::test]
    async fn concurrent_same_id_calls_dispatch_once() {
        let store = DeviceStore::memory();
        let fake = FakeBridge::gated();
        let sender = Arc::new(CommandSender::with_timeout(
            fake.clone(),
            store.clone(),
            Duration::from_secs(5),
        ));
        let (ctx, action) = (ctx("a-1"), send_action("并发"));
        let first = tokio::spawn({
            let sender = sender.clone();
            let (ctx, action, target) = (ctx.clone(), action.clone(), target());
            async move { sender.execute(&ctx, &target, &action).await }
        });
        // 等第一帧真正写出（账本行已插入，派发在途）
        let _written = tokio::time::timeout(Duration::from_secs(2), fake.recorded.acquire())
            .await
            .expect("第一帧未写出")
            .expect("semaphore");
        let second = tokio::spawn({
            let sender = sender.clone();
            let (ctx, action, target) = (ctx.clone(), action.clone(), target());
            async move { sender.execute(&ctx, &target, &action).await }
        });
        let second = tokio::time::timeout(Duration::from_secs(2), second)
            .await
            .expect("并发第二次调用不得阻塞")
            .unwrap()
            .unwrap();
        assert_eq!(second.state, ActionState::Unknown, "后到者只得保守回执");
        assert_eq!(fake.wire(), 1, "并发同 id 只允许一次派发");

        fake.release.add_permits(1);
        let first = tokio::time::timeout(Duration::from_secs(2), first)
            .await
            .expect("首次派发超时")
            .unwrap()
            .unwrap();
        assert_eq!(first.state, ActionState::Accepted);
        assert_eq!(fake.wire(), 1);
    }

    /// 重启恢复：新进程实例重放同 id 只返回 unknown，零帧。
    #[tokio::test]
    async fn restart_recovery_returns_unknown_without_send() {
        let store = DeviceStore::memory();
        let before = FakeBridge::new(Reply::AckLost);
        let before_sender = sender(&before, &store);
        let (ctx, action) = (ctx("a-1"), send_action("重启前"));
        let crashed = before_sender
            .execute(&ctx, &target(), &action)
            .await
            .unwrap();
        assert_eq!(crashed.state, ActionState::Unknown);
        assert_eq!(before.wire(), 1);

        // 重启后的进程视图：同一持久库 + 新桥
        let after = FakeBridge::new(Reply::Body(accepted_body()));
        let after_sender = sender(&after, &store);
        let recovered = after_sender
            .execute(&ctx, &target(), &action)
            .await
            .unwrap();

        assert_eq!(recovered.state, ActionState::Unknown);
        assert_eq!(after.wire(), 0, "重启后绝不重发");
        assert_eq!(row_count(&store), 1);
    }

    /// 跨设备同 id：冲突且零帧，不泄漏旧回执。
    #[tokio::test]
    async fn cross_device_same_id_is_conflict_without_wire() {
        let store = DeviceStore::memory();
        let owner = FakeBridge::new(Reply::Body(accepted_body()));
        sender(&owner, &store)
            .execute(&ctx("a-1"), &target(), &send_action("主人的消息"))
            .await
            .unwrap();
        assert_eq!(owner.wire(), 1);

        let intruder = FakeBridge::new(Reply::Body(accepted_body()));
        let intruder_ctx = ActionContext {
            action_id: "a-1".to_string(),
            device_id: "phone-2".to_string(),
            device_name: "Pixel".to_string(),
        };
        let err = sender(&intruder, &store)
            .execute(&intruder_ctx, &target(), &send_action("主人的消息"))
            .await
            .unwrap_err();
        assert_eq!(err.code, "action_payload_conflict");
        assert_eq!(intruder.wire(), 0, "跨设备同 id 不得写出");
    }

    /// 纯空白/超预算：写帧之前拒绝，零帧零行。
    #[tokio::test]
    async fn whitespace_only_and_over_budget_send_zero_wire() {
        let store = DeviceStore::memory();
        let fake = FakeBridge::new(Reply::Body(accepted_body()));
        let sender = sender(&fake, &store);

        let blank = sender
            .execute(&ctx("a-1"), &target(), &send_action("   \n\t  "))
            .await
            .unwrap_err();
        assert_eq!(blank.code, "invalid_action");
        let huge = "a".repeat(MAX_TEXT_BYTES + 1);
        let too_large = sender
            .execute(&ctx("a-2"), &target(), &send_action(&huge))
            .await
            .unwrap_err();
        assert_eq!(too_large.code, "payload_too_large");
        assert_eq!(fake.wire(), 0);
        assert_eq!(row_count(&store), 0);
    }

    /// 签名开关读取单点：设置 on 才追加 ` [mobile <花名>]`，off 裸发；`/` 开头不加。
    #[tokio::test]
    async fn signature_setting_controls_official_suffix() {
        let store = DeviceStore::memory();
        store.with(|c| settings::set_setting_conn(c, "remote_message_signature", "on"));
        let fake = FakeBridge::new(Reply::Body(accepted_body()));
        let sender = sender(&fake, &store);

        sender
            .execute(&ctx("a-1"), &target(), &send_action("带签名"))
            .await
            .unwrap();
        sender
            .execute(&ctx("a-2"), &target(), &send_action("/compact"))
            .await
            .unwrap();
        assert_eq!(
            fake.envelope(0)["payload"]["text"],
            serde_json::json!("带签名 [mobile iPhone]")
        );
        assert_eq!(
            fake.envelope(1)["payload"]["text"],
            serde_json::json!("/compact")
        );

        // 关闭后裸发（缺省 off 语义由 message_signature_enabled_conn 保证）
        store.with(|c| settings::set_setting_conn(c, "remote_message_signature", "off"));
        sender
            .execute(&ctx("a-3"), &target(), &send_action("裸发"))
            .await
            .unwrap();
        assert_eq!(
            fake.envelope(2)["payload"]["text"],
            serde_json::json!("裸发")
        );
    }

    /// 行首斜杠保持原样且内容逐字不变（不在本批承诺新增 slash 能力）。
    #[tokio::test]
    async fn leading_slash_message_keeps_no_signature() {
        let store = DeviceStore::memory();
        store.with(|c| settings::set_setting_conn(c, "remote_message_signature", "on"));
        let fake = FakeBridge::new(Reply::Body(accepted_body()));
        sender(&fake, &store)
            .execute(&ctx("a-1"), &target(), &send_action("/permissions\nnext"))
            .await
            .unwrap();
        assert_eq!(
            fake.envelope(0)["payload"]["text"],
            serde_json::json!("/permissions\nnext")
        );
    }

    /// ACK 显式拒绝/noop 如实分类，且不回传宿主原因原文。
    #[tokio::test]
    async fn ack_rejected_and_noop_are_distinct_states() {
        let store = DeviceStore::memory();
        let fake = FakeBridge::new(Reply::Body(serde_json::json!({
            "status": "rejected",
            "reasonCode": "host-secret-reason",
        })));
        let sender = sender(&fake, &store);

        let rejected = sender
            .execute(&ctx("a-1"), &target(), &send_action("被拒"))
            .await
            .unwrap();
        assert_eq!(rejected.state, ActionState::Rejected);
        assert!(rejected.reason_code.is_none(), "宿主原因原文不得下发/落账");

        fake.set_reply(Reply::Body(serde_json::json!({ "status": "noop" })));
        let noop = sender
            .execute(&ctx("a-2"), &target(), &send_action("无需处理"))
            .await
            .unwrap();
        assert_eq!(noop.state, ActionState::Noop);
        assert_ne!(noop.state, ActionState::Accepted, "noop 不是成功");
        assert_eq!(fake.wire(), 2);
    }

    /// 写后失败/断网按 unknown（绝不 send_failed）；写前绑定失败才是 send_failed。
    #[tokio::test]
    async fn write_error_maps_to_unknown_but_bind_error_is_send_failed() {
        let store = DeviceStore::memory();
        let fake = FakeBridge::new(Reply::Error(codes::UNKNOWN));
        let sender = sender(&fake, &store);

        for (index, code) in [codes::UNKNOWN, codes::OFFLINE, codes::NOT_READY]
            .into_iter()
            .enumerate()
        {
            fake.set_reply(Reply::Error(code));
            let receipt = sender
                .execute(
                    &ctx(&format!("a-{index}")),
                    &target(),
                    &send_action("可能已写出"),
                )
                .await
                .unwrap();
            assert_eq!(
                receipt.state,
                ActionState::Unknown,
                "{code} 不得判成确证未写出"
            );
            assert_eq!(receipt.reason_code.as_deref(), Some(code));
        }

        // 桥保证零写的绑定代际/会话失败 → send_failed（用户可换 actionId 重试）
        fake.set_reply(Reply::Error(codes::STALE_GENERATION));
        let failed = sender
            .execute(&ctx("a-stale"), &target(), &send_action("零写"))
            .await
            .unwrap();
        assert_eq!(failed.state, ActionState::SendFailed);
        assert_eq!(failed.reason_code.as_deref(), Some(codes::STALE_GENERATION));
    }

    /// 全部变体已接入命令层：未装配端口时一律 not_ready；Permission/Selection
    /// 默认能力矩阵关闭对应闸（needs_evidence，零帧零行；开闸证据由 T8.2 单独发放）。
    #[tokio::test]
    async fn non_send_actions_are_invalid_and_zero_wire() {
        let store = DeviceStore::memory();
        let fake = FakeBridge::new(Reply::Body(accepted_body()));
        let sender = sender(&fake, &store);
        // Permission/Selection 默认关闭：即使未装配端口也必须先被能力闸拦下。
        let closed = [
            ControlAction::Permission {
                session_id: SESSION.to_string(),
                generation: GEN,
                interaction_id: "ix-1".to_string(),
                option_id: "allowOnce".to_string(),
            },
            ControlAction::Selection {
                session_id: SESSION.to_string(),
                generation: GEN,
                provider: None,
                model: "model-a".to_string(),
                thought: "high".to_string(),
                confirm_unknown_provider: false,
            },
        ];
        for action in &closed {
            let err = sender
                .execute(&ctx("a-closed"), &target(), action)
                .await
                .unwrap_err();
            assert_eq!(
                err.code,
                "needs_evidence",
                "{} 默认关闭必须拒绝",
                action.kind()
            );
        }
        let needs_port = [
            ControlAction::Snooze {
                session_id: SESSION.to_string(),
                generation: GEN,
                interaction_id: "ix-1".to_string(),
            },
            ControlAction::Answer {
                session_id: SESSION.to_string(),
                generation: GEN,
                interaction_id: "ix-1".to_string(),
                answers: vec![AnswerEntry {
                    question_text: "题".to_string(),
                    selected_values: vec!["A".to_string()],
                    free_text: None,
                }],
            },
            ControlAction::Stop {
                session_id: SESSION.to_string(),
                generation: GEN,
                expected_foreground_execution_id: "exec-1".to_string(),
            },
        ];
        for (index, action) in needs_port.iter().enumerate() {
            let err = sender
                .execute(&ctx(&format!("a-p{index}")), &target(), action)
                .await
                .unwrap_err();
            assert_eq!(
                err.code,
                "not_ready",
                "{} 未装配对应端口必须拒绝",
                action.kind()
            );
        }
        assert_eq!(fake.wire(), 0);
        assert_eq!(row_count(&store), 0);
    }

    /// 动作自报的会话/代际与绑定目标不一致：零帧零行。
    #[tokio::test]
    async fn mismatched_target_or_generation_is_zero_wire() {
        let store = DeviceStore::memory();
        let fake = FakeBridge::new(Reply::Body(accepted_body()));
        let sender = sender(&fake, &store);

        let stale = ControlAction::Send {
            session_id: SESSION.to_string(),
            generation: GEN + 1,
            text: "旧代际".to_string(),
            held_queue: None,
        };
        assert_eq!(
            sender
                .execute(&ctx("a-1"), &target(), &stale)
                .await
                .unwrap_err()
                .code,
            "stale_generation"
        );

        let other_session = ControlAction::Send {
            session_id: "sess_other".to_string(),
            generation: GEN,
            text: "别的会话".to_string(),
            held_queue: None,
        };
        assert_eq!(
            sender
                .execute(&ctx("a-2"), &target(), &other_session)
                .await
                .unwrap_err()
                .code,
            "invalid_action"
        );
        assert_eq!(fake.wire(), 0);
        assert_eq!(row_count(&store), 0);
    }

    /// 信封逐字段对齐 E3 证据：channel/method/字段面/可信 clientId/epoch ms。
    #[tokio::test]
    async fn envelope_matches_probe_wire_shape() {
        let store = DeviceStore::memory();
        let fake = FakeBridge::new(Reply::Body(accepted_body()));
        sender(&fake, &store)
            .execute(&ctx("a-1"), &target(), &send_action("信封检查"))
            .await
            .unwrap();

        let frames = fake.frames();
        assert_eq!(frames.len(), 1);
        let frame = &frames[0];
        assert_eq!(frame.channel, "zcode-agent");
        assert_eq!(frame.method, "sendConversationCommandV4");
        assert_eq!(frame.target.session_id, SESSION);
        assert_eq!(frame.args.len(), 1, "args 恰一个 envelope");

        let envelope = frame.args[0].as_object().expect("envelope 必须是对象");
        let mut keys: Vec<&str> = envelope.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            vec![
                "clientId",
                "commandId",
                "issuedAt",
                "payload",
                "sessionId",
                "type"
            ]
        );
        assert_eq!(envelope["clientId"], serde_json::json!(PROTOCOL_CLIENT_ID));
        assert_eq!(envelope["sessionId"], serde_json::json!(SESSION));
        assert_eq!(envelope["type"], serde_json::json!("sendText"));
        let payload = envelope["payload"].as_object().expect("payload");
        assert_eq!(payload.len(), 1, "sendText 只带 text（无 mode/model/CAS）");
        assert_eq!(payload["text"], serde_json::json!("信封检查"));
        let issued_at = envelope["issuedAt"]
            .as_i64()
            .expect("issuedAt 必须是整数 epoch ms");
        assert!(issued_at >= 1_700_000_000_000, "issuedAt 必须是毫秒");

        let command_id = envelope["commandId"].as_str().expect("commandId");
        assert_eq!(command_id.len(), 36, "commandId 必须是 UUID");
        assert_eq!(command_id.as_bytes()[14], b'4', "UUIDv4 版本位");
        assert!(
            matches!(command_id.as_bytes()[19], b'8' | b'9' | b'a' | b'b'),
            "UUIDv4 变体位"
        );
        assert_ne!(new_command_id(), new_command_id(), "commandId 必须随机");
    }

    /// ACK 窗必须是 20s，而且必须**原样交给端口**（桥的 RPC 待答条目按它收口）：
    /// 15s 的宿主 accepted 仍在窗内 → Accepted；21s 才到的应答已超窗 → Unknown。
    #[tokio::test]
    async fn send_ack_window_is_twenty_seconds() {
        // 生产窗：20s（brief 写死；桥内 rpc 窗不再是有效上限）。
        assert_eq!(ACK_TIMEOUT, Duration::from_secs(20));

        let store = DeviceStore::memory();
        let production = FakeBridge::new(Reply::AckLost);
        let sender = CommandSender::new(production.clone(), store.clone());
        assert_eq!(sender.ack_timeout, ACK_TIMEOUT, "生产构造必须用 20s ACK 窗");

        // 用注入窗把 20s 时序压到毫秒：fake 按「自身窗的 15/20、21/20」应答，
        // 比例语义与真实的 15s/21s 完全一致。
        let fast = FakeBridge::new(Reply::BodyAfter {
            body: accepted_body(),
            num: 15,
            den: 20,
        });
        let sender =
            CommandSender::with_timeout(fast.clone(), store.clone(), Duration::from_millis(40));
        let within = sender
            .execute(&ctx("a-15"), &target(), &send_action("十五秒的 ACK"))
            .await
            .unwrap();
        assert_eq!(
            within.state,
            ActionState::Accepted,
            "窗内（15/20）的宿主 accepted 必须判已受理"
        );
        assert_eq!(
            fast.observed_timeouts(),
            vec![Duration::from_millis(40)],
            "ACK 窗必须原样交给端口（不得被桥内 rpc 窗抢先收口）"
        );

        let late = FakeBridge::new(Reply::ErrorAfter {
            code: codes::NOT_READY,
            num: 21,
            den: 20,
        });
        let sender = CommandSender::with_timeout(late.clone(), store, Duration::from_millis(40));
        let beyond = sender
            .execute(&ctx("a-21"), &target(), &send_action("二十一秒的 ACK"))
            .await
            .unwrap();
        assert_eq!(
            beyond.state,
            ActionState::Unknown,
            "超出 ACK 窗的应答（桥先收口）只能是保守 unknown"
        );
        assert_eq!(late.wire(), 1, "超窗也不得重发");
    }

    /// 超窗收口由**端口自己的期限**完成：调用方绝不取消在途 future。
    ///
    /// 取消（外层 `tokio::time::timeout` 早于端口期限触发）会绕过桥的
    /// `unregister_rpc` 清理，在 pending 里留下永不回收的 waiter；本用例用
    /// drop 探针锁死「future 正常返回而非被 drop」。
    #[tokio::test]
    async fn timeout_cleans_bridge_pending() {
        let store = DeviceStore::memory();
        // 端口在自身窗的 2 倍处才收口：若调用方还外套 20ms 超时，future 会在
        // 半途被 drop（cancelled 置位），正好复现 pending 泄漏形态。
        let fake = FakeBridge::new(Reply::ErrorAfter {
            code: codes::NOT_READY,
            num: 2,
            den: 1,
        });
        let sender = CommandSender::with_timeout(fake.clone(), store, Duration::from_millis(20));

        let receipt = sender
            .execute(&ctx("a-1"), &target(), &send_action("等端口收口"))
            .await
            .unwrap();

        assert_eq!(receipt.state, ActionState::Unknown);
        assert!(
            !fake.cancelled(),
            "调用方不得取消端口 future：桥必须自行 unregister pending 条目"
        );
        assert_eq!(fake.wire(), 1);
    }

    /// 起始审计与终态审计都带「类别 + 字数」，但绝不摘正文。
    #[tokio::test]
    async fn audit_start_and_terminal_include_count_without_body() {
        let store = DeviceStore::memory();
        let fake = FakeBridge::new(Reply::Body(accepted_body()));
        let sender = sender(&fake, &store);
        sender
            .execute(&ctx("a-1"), &target(), &send_action("你好世界"))
            .await
            .unwrap();

        let rows = audits(&store);
        assert_eq!(rows.len(), 2, "起始 + 终态各一条审计");
        // recent_conn 最新在前：终态 accepted，随后是 started。
        assert_eq!(rows[0].result, "accepted");
        assert_eq!(rows[1].result, "started");
        for row in &rows {
            assert_eq!(row.channel, "zcode_official");
            assert_eq!(row.agent_type, "zcode");
            assert_eq!(row.action, "zcode_send");
            assert_eq!(row.summary, "send chars=4", "摘要只记类别与字数");
            assert!(!row.summary.contains("你好"), "摘要绝不摘正文");
        }
    }

    /// 预算按物理帧最坏膨胀推导（JSON `\u00XX` 6× × Base64 4/3）：
    /// 预算内的控制字符密集正文必须真的能通过编码，否则预检形同虚设。
    #[test]
    fn byte_budget_survives_worst_case_base64_encoding() {
        let boundary = "\u{1}".repeat(MAX_TEXT_BYTES);
        let composed =
            compose_official_text("phone", &boundary, false).expect("预算内必须可以组合");
        let message = serde_json::to_vec(&serde_json::json!({
            "type": SEND_TEXT_TYPE,
            "payload": { "text": composed },
        }))
        .expect("message json");
        super::super::codec::encode_frame(
            &super::super::codec::RpcIdentity::new("bridge-1"),
            1,
            1,
            &message,
        )
        .expect("预算内的最坏转义正文必须可以通过物理帧编码（1 MiB 含 Base64）");
    }

    // ============================================================
    // T4.1 Slice B2：问答应答 / snooze / 宿主终态（tests::answer）
    // ============================================================

    mod answer {
        use super::*;
        use std::collections::BTreeSet;
        use std::time::Instant;

        use serde_json::json;

        use crate::services::zcode_control::types::{
            CapabilityFlag, CollaborationMode, ModeView, PendingKind, PendingView, QuestionOption,
            QuestionView, QueueView, SelectionView, SessionView, StopPort,
        };

        /// 宿主 pending 侧的测试替身（与出站 `FakeBridge` 分开：授权/snooze/终态
        /// 是独立端口；生产两者都是 `BridgeManager`）。
        pub(super) struct FakePending {
            inner: Mutex<PendingState>,
        }

        struct PendingState {
            target: BoundTarget,
            card: PendingView,
            /// 本地仍在册（authorize 可过）：与宿主集合独立。
            local_present: bool,
            /// 宿主最近一帧的卡集合。
            host_ids: BTreeSet<String>,
            host_revision: u64,
            inflight: BTreeSet<String>,
            consumed: BTreeSet<String>,
            snooze_result: Result<(), &'static str>,
            snooze_calls: usize,
            /// 每次 snooze 收到的 clientId（断言与 resolve/send 同源）。
            snooze_clients: Vec<String>,
            /// `wait_host_cleared` 首次轮询时模拟宿主撤卡（推进代数 + 移出集合）。
            clear_on_wait: bool,
        }

        impl FakePending {
            pub(super) fn new(target: BoundTarget, card: PendingView) -> Arc<Self> {
                let interaction_id = card.interaction_id.clone();
                Arc::new(Self {
                    inner: Mutex::new(PendingState {
                        target,
                        card,
                        local_present: true,
                        host_ids: [interaction_id].into_iter().collect(),
                        host_revision: 1,
                        inflight: BTreeSet::new(),
                        consumed: BTreeSet::new(),
                        snooze_result: Ok(()),
                        snooze_calls: 0,
                        snooze_clients: Vec::new(),
                        clear_on_wait: false,
                    }),
                })
            }

            pub(super) fn set_snooze_error(&self, code: &'static str) {
                self.inner.lock().unwrap().snooze_result = Err(code);
            }

            pub(super) fn set_snooze_ok(&self) {
                self.inner.lock().unwrap().snooze_result = Ok(());
            }

            pub(super) fn clear_host_card(&self) {
                let mut state = self.inner.lock().unwrap();
                let interaction_id = state.card.interaction_id.clone();
                state.host_ids.remove(&interaction_id);
                state.host_revision += 1;
            }

            /// 宿主帧整体替换为「不含该卡」（镜像 `PendingBook::replace_pendings`：
            /// 撤卡帧同时释放写后未知的在途闸，本地展示同步撤卡）。
            pub(super) fn host_frame_without_card(&self) {
                let mut state = self.inner.lock().unwrap();
                let interaction_id = state.card.interaction_id.clone();
                state.host_ids.remove(&interaction_id);
                state.host_revision += 1;
                state.inflight.remove(&interaction_id);
                state.local_present = false;
            }

            /// 宿主后续帧重新列出该 id（同一卡回到展示面）。
            fn host_frame_relists_card(&self) {
                let mut state = self.inner.lock().unwrap();
                let interaction_id = state.card.interaction_id.clone();
                state.host_ids.insert(interaction_id);
                state.host_revision += 1;
                state.local_present = true;
            }

            pub(super) fn clear_on_wait(&self) {
                self.inner.lock().unwrap().clear_on_wait = true;
            }

            pub(super) fn snooze_calls(&self) -> usize {
                self.inner.lock().unwrap().snooze_calls
            }

            fn snooze_clients(&self) -> Vec<String> {
                self.inner.lock().unwrap().snooze_clients.clone()
            }

            pub(super) fn inflight(&self, interaction_id: &str) -> bool {
                self.inner.lock().unwrap().inflight.contains(interaction_id)
            }

            pub(super) fn consumed(&self, interaction_id: &str) -> bool {
                self.inner.lock().unwrap().consumed.contains(interaction_id)
            }
        }

        impl PendingPort for FakePending {
            fn authorize_pending<'a>(
                &'a self,
                target: &'a BoundTarget,
                interaction_id: &'a str,
            ) -> BoxFuture<'a, ZResult<PendingView>> {
                Box::pin(async move {
                    let mut state = self.inner.lock().unwrap();
                    if *target != state.target {
                        return Err(ZcodeError::of(codes::STALE_PENDING));
                    }
                    if state.consumed.contains(interaction_id)
                        || state.inflight.contains(interaction_id)
                    {
                        return Err(ZcodeError::of(codes::STALE_PENDING));
                    }
                    if !state.local_present || state.card.interaction_id != interaction_id {
                        return Err(ZcodeError::of(codes::STALE_PENDING));
                    }
                    state.inflight.insert(interaction_id.to_owned());
                    Ok(state.card.clone())
                })
            }

            fn required_capabilities<'a>(
                &'a self,
                target: &'a BoundTarget,
                interaction_id: &'a str,
            ) -> BoxFuture<'a, ZResult<Vec<&'static str>>> {
                Box::pin(async move {
                    let state = self.inner.lock().unwrap();
                    if *target != state.target || state.card.interaction_id != interaction_id {
                        return Err(ZcodeError::of(codes::STALE_PENDING));
                    }
                    // 本替身只建模单选问答卡；多选/自由文本由 bridge 真卡用例覆盖。
                    Ok(vec!["single_select"])
                })
            }

            fn snooze<'a>(
                &'a self,
                target: &'a BoundTarget,
                _interaction_id: &'a str,
                client_id: &'a str,
                _timeout: Duration,
            ) -> BoxFuture<'a, ZResult<()>> {
                Box::pin(async move {
                    let mut state = self.inner.lock().unwrap();
                    if *target != state.target {
                        return Err(ZcodeError::of(codes::STALE_PENDING));
                    }
                    state.snooze_calls += 1;
                    state.snooze_clients.push(client_id.to_owned());
                    state.snooze_result.map_err(ZcodeError::of)
                })
            }

            fn host_pending_revision(&self, target: &BoundTarget) -> u64 {
                let state = self.inner.lock().unwrap();
                if *target != state.target {
                    return 0;
                }
                state.host_revision
            }

            fn host_has_pending(&self, target: &BoundTarget, interaction_id: &str) -> bool {
                let state = self.inner.lock().unwrap();
                *target == state.target && state.host_ids.contains(interaction_id)
            }

            fn wait_host_cleared<'a>(
                &'a self,
                target: &'a BoundTarget,
                interaction_id: &'a str,
                baseline_revision: u64,
                timeout: Duration,
            ) -> BoxFuture<'a, bool> {
                Box::pin(async move {
                    let deadline = Instant::now()
                        .checked_add(timeout)
                        .unwrap_or_else(Instant::now);
                    loop {
                        {
                            let mut state = self.inner.lock().unwrap();
                            if *target != state.target {
                                return false;
                            }
                            if state.clear_on_wait && state.host_revision == baseline_revision {
                                state.clear_on_wait = false;
                                state.host_ids.remove(interaction_id);
                                state.host_revision += 1;
                            }
                            if state.host_revision > baseline_revision
                                && !state.host_ids.contains(interaction_id)
                            {
                                return true;
                            }
                        }
                        let now = Instant::now();
                        if now >= deadline {
                            return false;
                        }
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                })
            }

            fn mark_resolved_local(&self, target: &BoundTarget, interaction_id: &str) {
                let mut state = self.inner.lock().unwrap();
                if *target != state.target {
                    return;
                }
                state.inflight.remove(interaction_id);
                state.consumed.insert(interaction_id.to_owned());
                state.local_present = false;
            }

            fn clear_local_inflight(&self, target: &BoundTarget, interaction_id: &str) {
                let mut state = self.inner.lock().unwrap();
                if *target != state.target {
                    return;
                }
                state.inflight.remove(interaction_id);
            }
        }

        fn question(
            question_text: &str,
            values: &[&str],
            multi_select: bool,
            free_text_allowed: bool,
        ) -> QuestionView {
            QuestionView {
                header: "H".to_owned(),
                question_text: question_text.to_owned(),
                options: values
                    .iter()
                    .map(|value| QuestionOption {
                        value: (*value).to_owned(),
                        label: (*value).to_owned(),
                        description: None,
                        preview: None,
                    })
                    .collect(),
                multi_select,
                free_text_allowed,
            }
        }

        fn card(
            interaction_id: &str,
            auto_resolution: bool,
            questions: Vec<QuestionView>,
        ) -> PendingView {
            PendingView {
                interaction_id: interaction_id.to_owned(),
                kind: PendingKind::UserInput,
                anchor_row_id: Some(7),
                tool_call_id: Some("call_synthetic_0002".to_owned()),
                created_at: Some(1_700_000_000_000),
                summary: Some("synthetic: pick answers".to_owned()),
                tool_name: Some("AskUserQuestion".to_owned()),
                schema_interaction: None,
                sensitive: false,
                auto_resolution,
                auto_resolution_state: auto_resolution.then(|| "visibleCountdown".to_owned()),
                questions,
                options: Vec::new(),
                detail: None,
                answerable: true,
                plan_approval: false,
                detail_truncated: false,
            }
        }

        fn single_card(interaction_id: &str) -> PendingView {
            card(
                interaction_id,
                false,
                vec![question("原题？", &["A", "B"], false, false)],
            )
        }

        fn fake_pending(card: PendingView) -> Arc<FakePending> {
            FakePending::new(target(), card)
        }

        fn answer_entry(question_text: &str, values: &[&str]) -> AnswerEntry {
            AnswerEntry {
                question_text: question_text.to_owned(),
                selected_values: values.iter().map(|value| (*value).to_owned()).collect(),
                free_text: None,
            }
        }

        fn free_text_entry(question_text: &str, text: &str) -> AnswerEntry {
            AnswerEntry {
                question_text: question_text.to_owned(),
                selected_values: Vec::new(),
                free_text: Some(text.to_owned()),
            }
        }

        fn answer_action(interaction_id: &str, answers: Vec<AnswerEntry>) -> ControlAction {
            answer_action_for(SESSION, GEN, interaction_id, answers)
        }

        fn answer_action_for(
            session_id: &str,
            generation: u64,
            interaction_id: &str,
            answers: Vec<AnswerEntry>,
        ) -> ControlAction {
            ControlAction::Answer {
                session_id: session_id.to_owned(),
                generation,
                interaction_id: interaction_id.to_owned(),
                answers,
            }
        }

        fn answer_sender(
            fake: &Arc<FakeBridge>,
            pending: &Arc<FakePending>,
            store: &DeviceStore,
        ) -> CommandSender {
            CommandSender::with_timeout(fake.clone(), store.clone(), Duration::from_millis(20))
                .with_pending(pending.clone())
                .with_confirm_timeout(Duration::from_millis(40))
        }

        fn resolve_frames(fake: &FakeBridge) -> Vec<Frame> {
            fake.frames()
                .into_iter()
                .filter(|frame| {
                    frame
                        .args
                        .first()
                        .map(|envelope| envelope["type"] == json!("resolveInteraction"))
                        .unwrap_or(false)
                })
                .collect()
        }

        pub(super) fn stored_state(store: &DeviceStore, action_id: &str) -> Option<String> {
            store.with(|conn| {
                conn.query_row(
                    "SELECT state FROM zcode_actions WHERE action_id = ?1",
                    [action_id],
                    |row| row.get(0),
                )
                .ok()
            })
        }

        /// 账本 + 审计的全列 dump（断言敏感正文从不落库）。
        pub(super) fn db_dump(store: &DeviceStore) -> String {
            store.with(|conn| {
                let mut dump = String::new();
                for table in ["zcode_actions", "write_audit"] {
                    let mut statement = conn.prepare(&format!("SELECT * FROM {table}")).unwrap();
                    let columns = statement.column_count();
                    let mut rows = statement.query([]).unwrap();
                    while let Some(row) = rows.next().unwrap() {
                        for index in 0..columns {
                            let value: rusqlite::types::Value = row.get(index).unwrap();
                            dump.push_str(&format!("{value:?}|"));
                        }
                    }
                }
                dump
            })
        }

        /// `required_capabilities`：静态动作固定集合；Answer/Snooze 只经 pending 端口
        /// 读宿主卡题型（未装配端口 → not_ready，绝不按客户端值数量推断）。
        #[tokio::test]
        async fn required_capabilities_delegates_answer_to_pending() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let answer = answer_action("ix-1", vec![answer_entry("原题？", &["A"])]);
            let snooze = ControlAction::Snooze {
                session_id: SESSION.to_owned(),
                generation: GEN,
                interaction_id: "ix-1".to_owned(),
            };

            // 未装配 pending：不能证明宿主卡在场 → not_ready（零推断）。
            let no_pending =
                CommandSender::with_timeout(fake.clone(), store.clone(), Duration::from_millis(20));
            assert!(no_pending
                .required_capabilities(&target(), &answer)
                .await
                .expect_err("no pending port")
                .is(codes::NOT_READY));
            assert!(no_pending
                .required_capabilities(&target(), &snooze)
                .await
                .expect_err("no pending port")
                .is(codes::NOT_READY));

            // 装配后：Answer/Snooze 都委托 pending 的宿主卡推导。
            let pending = fake_pending(single_card("ix-1"));
            let sender = answer_sender(&fake, &pending, &store);
            assert_eq!(
                sender
                    .required_capabilities(&target(), &answer)
                    .await
                    .unwrap(),
                vec!["single_select"]
            );
            assert_eq!(
                sender
                    .required_capabilities(&target(), &snooze)
                    .await
                    .unwrap(),
                vec!["single_select"]
            );
            let unknown = answer_action("ix-2", vec![answer_entry("原题？", &["A"])]);
            assert!(sender
                .required_capabilities(&target(), &unknown)
                .await
                .expect_err("unknown host card")
                .is(codes::STALE_PENDING));

            // 静态动作不读宿主卡，固定集合原样返回。
            let static_cases = [
                (
                    ControlAction::Send {
                        session_id: SESSION.to_owned(),
                        generation: GEN,
                        text: "synthetic".to_owned(),
                        held_queue: None,
                    },
                    vec!["send"],
                ),
                (
                    ControlAction::Stop {
                        session_id: SESSION.to_owned(),
                        generation: GEN,
                        expected_foreground_execution_id: "fx-1".to_owned(),
                    },
                    vec!["interrupt"],
                ),
                (
                    ControlAction::Permission {
                        session_id: SESSION.to_owned(),
                        generation: GEN,
                        interaction_id: "ix-1".to_owned(),
                        option_id: "allowOnce".to_owned(),
                    },
                    vec!["approval_reply"],
                ),
                (
                    ControlAction::Selection {
                        session_id: SESSION.to_owned(),
                        generation: GEN,
                        provider: None,
                        model: "synthetic-model".to_owned(),
                        thought: "high".to_owned(),
                        confirm_unknown_provider: false,
                    },
                    vec!["model", "thought_level"],
                ),
            ];
            for (action, expected) in static_cases {
                assert_eq!(
                    sender
                        .required_capabilities(&target(), &action)
                        .await
                        .unwrap(),
                    expected
                );
            }
        }

        /// 已消费/不在册的卡：零帧，绝不复用另一张卡。
        #[tokio::test]
        async fn stale_or_consumed_pending_never_sends() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let pending = fake_pending(single_card("ix-1"));
            let sender = answer_sender(&fake, &pending, &store);
            let action = answer_action("ix-1", vec![answer_entry("原题？", &["A"])]);

            let first = sender
                .execute(&ctx("a-1"), &target(), &action)
                .await
                .unwrap();
            assert_eq!(first.state, ActionState::Accepted);
            assert_eq!(resolve_frames(&fake).len(), 1);

            // 同一张卡第二次提交（新 actionId）：本地已消费 → stale_pending，零新帧。
            let err = sender
                .execute(&ctx("a-2"), &target(), &action)
                .await
                .unwrap_err();
            assert_eq!(err.code, "stale_pending");
            assert_eq!(resolve_frames(&fake).len(), 1, "已消费卡不得再次 resolve");

            // 不存在的卡：同样零帧（不得顺手消费别的卡）。
            let missing = answer_action("ix-missing", vec![answer_entry("原题？", &["A"])]);
            let err = sender
                .execute(&ctx("a-3"), &target(), &missing)
                .await
                .unwrap_err();
            assert_eq!(err.code, "stale_pending");
            assert_eq!(resolve_frames(&fake).len(), 1);
        }

        /// 本地消费 ≠ 宿主撤卡：ACK-only 时宿主集合仍列着卡。
        #[tokio::test]
        async fn local_consume_is_not_host_cleared() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let pending = fake_pending(single_card("ix-1"));
            let sender = answer_sender(&fake, &pending, &store);
            let receipt = sender
                .execute(
                    &ctx("a-1"),
                    &target(),
                    &answer_action("ix-1", vec![answer_entry("原题？", &["A"])]),
                )
                .await
                .unwrap();

            assert_eq!(receipt.state, ActionState::Accepted);
            assert!(pending.consumed("ix-1"), "ACK 受理后本地必须消费");
            assert!(
                pending.host_has_pending(&target(), "ix-1"),
                "本地消费不得改动宿主集合"
            );
            // 线上恰一帧 resolve（不依赖测试替身自己的轮询循环）。
            assert_eq!(resolve_frames(&fake).len(), 1);
            assert_eq!(stored_state(&store, "a-1").as_deref(), Some("accepted"));
        }

        /// 敏感卡：答案只上 wire，账本只有指纹，审计只有计数。
        #[tokio::test]
        async fn sensitive_question_never_persists_draft() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let mut sensitive = card(
                "ix-secret",
                false,
                vec![question("口令？", &[], false, true)],
            );
            sensitive.sensitive = true;
            let pending = fake_pending(sensitive);
            let sender = answer_sender(&fake, &pending, &store);
            let receipt = sender
                .execute(
                    &ctx("a-1"),
                    &target(),
                    &answer_action(
                        "ix-secret",
                        vec![free_text_entry("口令？", "机密-草稿-ABC")],
                    ),
                )
                .await
                .unwrap();
            assert_eq!(receipt.state, ActionState::Accepted);

            // wire 上必须有答案（送达宿主），本地库不得有任何正文/题干痕迹。
            let envelope = fake.envelope(0);
            assert_eq!(
                envelope["payload"]["answer"]["content"]["answers"]["口令？"],
                json!("机密-草稿-ABC")
            );
            let dump = db_dump(&store);
            for forbidden in ["机密", "草稿", "ABC", "口令？"] {
                assert!(
                    !dump.contains(forbidden),
                    "敏感正文/题干不得落库: {forbidden} in {dump}"
                );
            }
            let hash: String = store.with(|conn| {
                conn.query_row(
                    "SELECT payload_hash FROM zcode_actions WHERE action_id = 'a-1'",
                    [],
                    |row| row.get(0),
                )
                .unwrap()
            });
            assert_eq!(hash.len(), 64, "账本只存指纹");
            assert!(hash.chars().all(|c| c.is_ascii_hexdigit()));
            let summary: String = store.with(|conn| {
                conn.query_row(
                    "SELECT summary FROM zcode_actions WHERE action_id = 'a-1'",
                    [],
                    |row| row.get(0),
                )
                .unwrap()
            });
            assert_eq!(summary, "answer answers=1 selected=0");
            assert!(
                audits(&store)
                    .iter()
                    .all(|row| row.summary == "answer answers=1 selected=0"),
                "审计摘要只含类别与计数"
            );
        }

        /// 计划审批（plan_approval）不是问答：看见 Approve 选项也不得代批。
        #[tokio::test]
        async fn plan_approval_is_not_a_question_auto_approval() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let mut plan = card(
                "ix-plan",
                true,
                vec![question(
                    "Approve plan?",
                    &["Approve", "Reject"],
                    false,
                    false,
                )],
            );
            plan.schema_interaction = Some("plan_approval".to_owned());
            let pending = fake_pending(plan);
            let sender = answer_sender(&fake, &pending, &store);

            let err = sender
                .execute(
                    &ctx("a-1"),
                    &target(),
                    &answer_action("ix-plan", vec![answer_entry("Approve plan?", &["Approve"])]),
                )
                .await
                .unwrap_err();
            assert_eq!(err.code, "needs_evidence", "计划审批绝不能按问答代批");
            assert_eq!(fake.wire(), 0, "未支持 schema 必须零 resolve 帧");
            assert_eq!(pending.snooze_calls(), 0, "未支持 schema 也不得先 snooze");
            assert!(!pending.consumed("ix-plan"), "零 value 不得消费卡");
            assert_eq!(stored_state(&store, "a-1"), None, "本地拒绝不得留下账本行");
            assert!(audits(&store).is_empty(), "本地拒绝不得写 started 审计");
        }

        /// C2：计划批准必须走独立动作，且只对精确 plan_approval 卡发一帧
        /// `resolveInteraction`；普通问答仍不得代批。
        #[tokio::test]
        async fn plan_approval_action_resolves_exact_approve_once() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let mut plan = card(
                "ix-plan",
                false,
                vec![question(
                    "Review this implementation plan.",
                    &["approve"],
                    false,
                    false,
                )],
            );
            plan.tool_name = Some("ExitPlanMode".to_owned());
            plan.schema_interaction = Some("plan_approval".to_owned());
            plan.plan_approval = true;
            plan.answerable = false;
            let pending = fake_pending(plan);
            let sender = answer_sender(&fake, &pending, &store).with_capabilities(CapabilityView {
                single_select: CapabilityFlag {
                    enabled: true,
                    reason_code: None,
                },
                ..CapabilityView::default()
            });

            let action = ControlAction::PlanApproval {
                session_id: SESSION.to_owned(),
                generation: GEN,
                interaction_id: "ix-plan".to_owned(),
                decision: PlanApprovalDecision::Approve,
                feedback: None,
            };
            let receipt = sender
                .execute(&ctx("a-plan"), &target(), &action)
                .await
                .unwrap();
            assert_eq!(receipt.state, ActionState::Accepted);
            assert_eq!(resolve_frames(&fake).len(), 1, "恰一帧 resolve");
            assert_eq!(
                fake.envelope(0)["payload"]["answer"],
                json!({
                    "action": "accept",
                    "content": {
                        "answers": {"Review this implementation plan.": "approve"},
                        "answer_0": "approve",
                        "answer": "approve"
                    }
                }),
                "计划批准必须走官方 action=accept，不得当权限 optionId"
            );

            // 同 actionId/同载荷重放零新帧、零新账本行。
            let before = stored_state(&store, "a-plan");
            let replay = sender
                .execute(&ctx("a-plan"), &target(), &action)
                .await
                .unwrap();
            assert_eq!(replay.state, ActionState::Accepted);
            assert_eq!(resolve_frames(&fake).len(), 1, "重放不得再发帧");
            assert_eq!(stored_state(&store, "a-plan"), before);
        }

        #[tokio::test]
        async fn plan_feedback_sends_text_content_once_and_stays_unapproved() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let mut plan = card(
                "ix-plan-feedback",
                false,
                vec![question(
                    "Review this implementation plan.",
                    &["approve"],
                    false,
                    true,
                )],
            );
            plan.tool_name = Some("ExitPlanMode".to_owned());
            plan.schema_interaction = Some("plan_approval".to_owned());
            plan.plan_approval = true;
            plan.answerable = false;
            let pending = fake_pending(plan);
            let sender = answer_sender(&fake, &pending, &store).with_capabilities(CapabilityView {
                single_select: CapabilityFlag {
                    enabled: true,
                    reason_code: None,
                },
                free_text: CapabilityFlag {
                    enabled: true,
                    reason_code: None,
                },
                ..CapabilityView::default()
            });

            let action = ControlAction::PlanApproval {
                session_id: SESSION.to_owned(),
                generation: GEN,
                interaction_id: "ix-plan-feedback".to_owned(),
                decision: PlanApprovalDecision::Feedback,
                feedback: Some("把 hello.py 放到 scripts/".to_owned()),
            };
            let receipt = sender
                .execute(&ctx("a-plan-feedback"), &target(), &action)
                .await
                .unwrap();
            assert_eq!(receipt.state, ActionState::Accepted, "反馈不是批准");
            assert_eq!(resolve_frames(&fake).len(), 1);
            assert_eq!(
                fake.envelope(0)["payload"]["answer"],
                json!({
                    "action": "accept",
                    "content": {
                        "answers": {"Review this implementation plan.": "把 hello.py 放到 scripts/"},
                        "answer_0": "把 hello.py 放到 scripts/",
                        "answer": "把 hello.py 放到 scripts/"
                    }
                })
            );
            assert_eq!(
                stored_state(&store, "a-plan-feedback").as_deref(),
                Some("accepted")
            );
        }

        /// 计划批准不能把“撤卡 + turn 结束”误报成成功：模式仍在 plan 时收口 unknown。
        struct PlanModeStop {
            plan_enabled: Option<bool>,
        }

        impl StopPort for PlanModeStop {
            fn session<'a>(
                &'a self,
                target: &'a BoundTarget,
                _timeout: Duration,
            ) -> BoxFuture<'a, ZResult<SessionView>> {
                Box::pin(async move {
                    Ok(SessionView {
                        execution_terminal: None,
                        session_id: target.session_id.clone(),
                        generation: target.generation,
                        revision: Some(1),
                        ready: true,
                        pending: Vec::new(),
                        control: None,
                        selection: Some(SelectionView {
                            provider: "p".to_owned(),
                            model: "m".to_owned(),
                            thought: None,
                            models: Vec::new(),
                            providers: Vec::new(),
                            mode: Some(ModeView {
                                raw_mode: Some(CollaborationMode::Plan),
                                plan_enabled: self.plan_enabled,
                                effective_mode: Some(CollaborationMode::Plan),
                            }),
                        }),
                        capabilities: CapabilityView::default(),
                        queue: QueueView::default(),
                        input_routing: None,
                    })
                })
            }

            fn wait_stop_cleared<'a>(
                &'a self,
                _target: &'a BoundTarget,
                _execution_id: &'a str,
                _baseline_revision: u64,
                _timeout: Duration,
            ) -> BoxFuture<'a, bool> {
                Box::pin(async { false })
            }
        }

        #[tokio::test]
        async fn plan_approval_staying_in_plan_mode_is_unknown_not_confirmed() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let mut plan = card(
                "ix-plan-mode",
                false,
                vec![question(
                    "Review this implementation plan.",
                    &["approve"],
                    false,
                    false,
                )],
            );
            plan.tool_name = Some("ExitPlanMode".to_owned());
            plan.schema_interaction = Some("plan_approval".to_owned());
            plan.plan_approval = true;
            plan.answerable = false;
            let pending = fake_pending(plan);
            pending.clear_on_wait();
            let sender = answer_sender(&fake, &pending, &store)
                .with_capabilities(CapabilityView {
                    single_select: CapabilityFlag {
                        enabled: true,
                        reason_code: None,
                    },
                    ..CapabilityView::default()
                })
                .with_stop(Arc::new(PlanModeStop {
                    plan_enabled: Some(true),
                }));
            let action = ControlAction::PlanApproval {
                session_id: SESSION.to_owned(),
                generation: GEN,
                interaction_id: "ix-plan-mode".to_owned(),
                decision: PlanApprovalDecision::Approve,
                feedback: None,
            };

            let receipt = sender
                .execute(&ctx("a-plan-mode"), &target(), &action)
                .await
                .unwrap();
            assert_eq!(receipt.state, ActionState::Unknown, "撤卡≠获批");
            assert_eq!(resolve_frames(&fake).len(), 1);
        }

        /// snooze 未证实（失败或卡已不在宿主集合）：零 resolve。
        /// snooze 未证实（失败或卡已不在宿主集合）：零 resolve。
        /// snooze 未证实（失败或卡已不在宿主集合）：零 resolve。
        #[tokio::test]
        async fn snooze_unconfirmed_zero_resolve() {
            let store = DeviceStore::memory();

            // ① snooze 失败（超窗/unknown）：零 resolve，回执保守 unknown。
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let pending = fake_pending(card(
                "ix-1",
                true,
                vec![question("原题？", &["A"], false, false)],
            ));
            pending.set_snooze_error(codes::UNKNOWN);
            let sender = answer_sender(&fake, &pending, &store);
            let receipt = sender
                .execute(
                    &ctx("a-1"),
                    &target(),
                    &answer_action("ix-1", vec![answer_entry("原题？", &["A"])]),
                )
                .await
                .unwrap();
            assert_eq!(receipt.state, ActionState::Unknown);
            assert_eq!(pending.snooze_calls(), 1, "snooze 恰一帧");
            assert_eq!(resolve_frames(&fake).len(), 0, "snooze 未证实不得 resolve");

            // ② snooze 受理但卡不在宿主集合：仍零 resolve。
            let fake2 = FakeBridge::new(Reply::Body(accepted_body()));
            let pending2 = fake_pending(card(
                "ix-2",
                true,
                vec![question("原题？", &["A"], false, false)],
            ));
            pending2.clear_host_card();
            let sender2 = answer_sender(&fake2, &pending2, &store);
            let receipt2 = sender2
                .execute(
                    &ctx("a-2"),
                    &target(),
                    &answer_action("ix-2", vec![answer_entry("原题？", &["A"])]),
                )
                .await
                .unwrap();
            assert_eq!(receipt2.state, ActionState::Unknown);
            assert_eq!(pending2.snooze_calls(), 1);
            assert_eq!(resolve_frames(&fake2).len(), 0);
        }

        /// snooze 受理且卡仍在本帧宿主集合：恰一帧 resolve，形状对齐探针。
        #[tokio::test]
        async fn snooze_accepted_then_resolve_single_frame() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let pending = fake_pending(card(
                "ix-1",
                true,
                vec![question("原题？", &["A", "B"], false, false)],
            ));
            let sender = answer_sender(&fake, &pending, &store);
            let receipt = sender
                .execute(
                    &ctx("a-1"),
                    &target(),
                    &answer_action("ix-1", vec![answer_entry("原题？", &["A"])]),
                )
                .await
                .unwrap();

            assert_eq!(receipt.state, ActionState::Accepted);
            assert_eq!(
                pending.snooze_calls(),
                1,
                "autoResolution 在场恰一次 snooze"
            );
            let frames = resolve_frames(&fake);
            assert_eq!(frames.len(), 1, "恰一帧 resolveInteraction");
            let frame = &frames[0];
            assert_eq!(frame.channel, "zcode-agent");
            assert_eq!(frame.method, "sendConversationCommandV4");
            let envelope = &frame.args[0];
            assert_eq!(envelope["type"], json!("resolveInteraction"));
            assert_eq!(envelope["payload"]["interactionId"], json!("ix-1"));
            assert_eq!(
                envelope["payload"]["answer"],
                json!({
                    "action": "accept",
                    "content": {
                        "answers": { "原题？": "A" },
                        "answer_0": "A",
                        "answer": "A"
                    }
                }),
                "resolve 载荷必须是宿主原值形状"
            );
            assert_eq!(envelope["clientId"], json!(PROTOCOL_CLIENT_ID));
            assert_eq!(envelope["sessionId"], json!(SESSION));
            assert!(envelope["issuedAt"].as_i64().unwrap() >= 1_700_000_000_000);
            assert_eq!(
                fake.observed_timeouts(),
                vec![Duration::from_millis(20)],
                "ACK 窗原样交给端口"
            );
        }

        /// ACK 只算 accepted；宿主撤卡（代数前进 + id 消失）才升级 confirmed。
        #[tokio::test]
        async fn ack_only_is_accepted_host_clear_is_confirmed() {
            let store = DeviceStore::memory();

            // ① ACK 受理但宿主没撤卡：只报 accepted（绝不伪造 confirmed）。
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let pending = fake_pending(single_card("ix-1"));
            let sender = answer_sender(&fake, &pending, &store);
            let ack_only = sender
                .execute(
                    &ctx("a-1"),
                    &target(),
                    &answer_action("ix-1", vec![answer_entry("原题？", &["A"])]),
                )
                .await
                .unwrap();
            assert_eq!(ack_only.state, ActionState::Accepted);
            assert!(pending.host_has_pending(&target(), "ix-1"));
            assert_eq!(stored_state(&store, "a-1").as_deref(), Some("accepted"));

            // ② ACK 后宿主撤卡（代数前进 + id 消失）才是 confirmed。
            let fake2 = FakeBridge::new(Reply::Body(accepted_body()));
            let pending2 = fake_pending(single_card("ix-1"));
            pending2.clear_on_wait();
            let sender2 = answer_sender(&fake2, &pending2, &store);
            let confirmed = sender2
                .execute(
                    &ctx("a-2"),
                    &target(),
                    &answer_action("ix-1", vec![answer_entry("原题？", &["A"])]),
                )
                .await
                .unwrap();
            assert_eq!(confirmed.state, ActionState::Confirmed);
            assert!(!pending2.host_has_pending(&target(), "ix-1"));
            assert_eq!(stored_state(&store, "a-2").as_deref(), Some("confirmed"));
        }

        /// 宿主卡在 ACK 前已消失且没有 accepted ACK：只能 unknown，不得消费。
        #[tokio::test]
        async fn host_clear_before_ack_is_unknown() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(json!({ "status": "noop" })));
            let pending = fake_pending(single_card("ix-1"));
            // 宿主已撤卡（本地投影尚未跟上）。
            pending.clear_host_card();
            let sender = answer_sender(&fake, &pending, &store);

            let receipt = sender
                .execute(
                    &ctx("a-1"),
                    &target(),
                    &answer_action("ix-1", vec![answer_entry("原题？", &["A"])]),
                )
                .await
                .unwrap();
            assert_eq!(
                receipt.state,
                ActionState::Unknown,
                "无 accepted ACK 且宿主已撤卡只能 unknown"
            );
            assert_eq!(receipt.reason_code.as_deref(), Some("stale_pending"));
            assert_eq!(resolve_frames(&fake).len(), 1, "帧已写出，只收口为 unknown");
            assert!(!pending.consumed("ix-1"), "未受理不得本地消费");
        }

        /// 错会话/错代际：零帧且不消费这张卡（正确目标随后仍可作答）。
        #[tokio::test]
        async fn wrong_session_or_anchor_does_not_consume_other_card() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let pending = fake_pending(single_card("ix-1"));
            let sender = answer_sender(&fake, &pending, &store);
            let answers = vec![answer_entry("原题？", &["A"])];

            let other = BoundTarget {
                session_id: "sess_ffffffffffffffffffffffffffffffff".to_owned(),
                ..target()
            };
            let err = sender
                .execute(
                    &ctx("a-1"),
                    &other,
                    &answer_action_for(&other.session_id, GEN, "ix-1", answers.clone()),
                )
                .await
                .unwrap_err();
            assert_eq!(err.code, "stale_pending");
            assert_eq!(fake.wire(), 0);

            let newer = BoundTarget {
                generation: GEN + 1,
                ..target()
            };
            let err = sender
                .execute(
                    &ctx("a-2"),
                    &newer,
                    &answer_action_for(SESSION, GEN + 1, "ix-1", answers.clone()),
                )
                .await
                .unwrap_err();
            assert_eq!(err.code, "stale_pending");
            assert_eq!(fake.wire(), 0);

            // 正确目标仍可作答：错目标尝试没有消费/在途锁死这张卡。
            let receipt = sender
                .execute(&ctx("a-3"), &target(), &answer_action("ix-1", answers))
                .await
                .unwrap();
            assert_eq!(receipt.state, ActionState::Accepted);
            assert_eq!(resolve_frames(&fake).len(), 1);
        }

        /// 多题答案合并成**一次** resolve；多选回传宿主 value 数组。
        #[tokio::test]
        async fn multi_question_resolves_once() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let questions = vec![
                question("颜色？", &["Red", "Blue"], false, false),
                question("尺寸？", &["S", "M"], true, false),
            ];
            let pending = fake_pending(card("ix-1", false, questions));
            let sender = answer_sender(&fake, &pending, &store);
            let answers = vec![
                answer_entry("颜色？", &["Red"]),
                answer_entry("尺寸？", &["S", "M"]),
            ];
            let receipt = sender
                .execute(&ctx("a-1"), &target(), &answer_action("ix-1", answers))
                .await
                .unwrap();
            assert_eq!(receipt.state, ActionState::Accepted);
            let frames = resolve_frames(&fake);
            assert_eq!(frames.len(), 1, "多题合并为恰一次 resolve");
            let content = &frames[0].args[0]["payload"]["answer"]["content"];
            assert_eq!(content["answers"]["颜色？"], json!("Red"));
            assert_eq!(content["answers"]["尺寸？"], json!("S, M"));
            assert_eq!(content["answer_0"], json!("Red"));
            assert_eq!(content["answer_1"], json!(["S", "M"]));
            assert!(content.get("answer").is_none(), "多题不带单题兼容字段");
        }

        /// 同 actionId 同载荷重放：零第二帧，只回既有回执。
        #[tokio::test]
        async fn answer_reuses_action_id_idempotently() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let pending = fake_pending(single_card("ix-1"));
            let sender = answer_sender(&fake, &pending, &store);
            let action = answer_action("ix-1", vec![answer_entry("原题？", &["A"])]);

            let first = sender
                .execute(&ctx("a-1"), &target(), &action)
                .await
                .unwrap();
            let second = sender
                .execute(&ctx("a-1"), &target(), &action)
                .await
                .unwrap();

            assert_eq!(first.state, ActionState::Accepted);
            assert_eq!(second, first, "同 actionId 同载荷必须返回既有回执");
            assert_eq!(resolve_frames(&fake).len(), 1, "重放零第二帧");
            assert_eq!(row_count(&store), 1);
        }

        // ============================================================
        // Fix round 1：snooze 幂等 noop / 在途闸释放 / 预留顺序 / 失败面
        // ============================================================

        /// snooze 的 `noop`（宿主「已暂停」）是幂等成功：卡仍在宿主集合 → 照常
        /// 恰一帧 resolve（重复 snooze 不得把卡锁死）。
        #[tokio::test]
        async fn snooze_noop_is_already_snoozed_then_resolves() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            // FakePending 的 `Ok` 即端口语义「accepted/duplicate/noop 均已暂停」。
            let pending = fake_pending(card(
                "ix-1",
                true,
                vec![question("原题？", &["A"], false, false)],
            ));
            let sender = answer_sender(&fake, &pending, &store);

            let receipt = sender
                .execute(
                    &ctx("a-1"),
                    &target(),
                    &answer_action("ix-1", vec![answer_entry("原题？", &["A"])]),
                )
                .await
                .unwrap();

            assert_eq!(receipt.state, ActionState::Accepted);
            assert_eq!(pending.snooze_calls(), 1, "snooze 恰一帧");
            assert_eq!(
                pending.snooze_clients(),
                vec![PROTOCOL_CLIENT_ID.to_owned()],
                "snooze 的 clientId 必须与 resolve/握手同源（协议身份，非设备 id）"
            );
            assert_eq!(resolve_frames(&fake).len(), 1, "noop 后仍必须 resolve");
            assert_eq!(fake.envelope(0)["clientId"], json!(PROTOCOL_CLIENT_ID));
        }

        /// snooze 被宿主显式拒绝：硬失败，零 resolve，释放在途（可重试）。
        #[tokio::test]
        async fn snooze_rejected_zero_resolve() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let pending = fake_pending(card(
                "ix-1",
                true,
                vec![question("原题？", &["A"], false, false)],
            ));
            pending.set_snooze_error(codes::INVALID_ACTION);
            let sender = answer_sender(&fake, &pending, &store);

            let receipt = sender
                .execute(
                    &ctx("a-1"),
                    &target(),
                    &answer_action("ix-1", vec![answer_entry("原题？", &["A"])]),
                )
                .await
                .unwrap();
            assert_eq!(receipt.state, ActionState::Unknown);
            assert_eq!(receipt.reason_code.as_deref(), Some(codes::INVALID_ACTION));
            assert_eq!(pending.snooze_calls(), 1, "snooze 恰一帧");
            assert_eq!(resolve_frames(&fake).len(), 0, "rejected 必须零 resolve");
            assert!(
                !pending.inflight("ix-1"),
                "resolve 未写出（可证明零写）必须释放在途"
            );

            // 释放后可重试：宿主下次接受 snooze → 恰一帧 resolve。
            pending.set_snooze_ok();
            let retry = sender
                .execute(
                    &ctx("a-2"),
                    &target(),
                    &answer_action("ix-1", vec![answer_entry("原题？", &["A"])]),
                )
                .await
                .unwrap();
            assert_eq!(retry.state, ActionState::Accepted);
            assert_eq!(resolve_frames(&fake).len(), 1);
        }

        /// resolve ACK `rejected` 且卡仍在宿主集合：释放本地在途，用户可换新
        /// actionId 重试（宿主 alreadyResolved 幂等是最后防线）。
        #[tokio::test]
        async fn rejected_resolve_releases_inflight() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(json!({"status": "rejected"})));
            let pending = fake_pending(single_card("ix-1"));
            let sender = answer_sender(&fake, &pending, &store);

            let rejected = sender
                .execute(
                    &ctx("a-1"),
                    &target(),
                    &answer_action("ix-1", vec![answer_entry("原题？", &["A"])]),
                )
                .await
                .unwrap();
            assert_eq!(rejected.state, ActionState::Rejected);
            assert!(!pending.inflight("ix-1"), "rejected 必须释放在途闸");
            assert_eq!(resolve_frames(&fake).len(), 1);

            fake.set_reply(Reply::Body(accepted_body()));
            let retry = sender
                .execute(
                    &ctx("a-2"),
                    &target(),
                    &answer_action("ix-1", vec![answer_entry("原题？", &["A"])]),
                )
                .await
                .unwrap();
            assert_eq!(retry.state, ActionState::Accepted, "新 actionId 可重试");
            assert_eq!(resolve_frames(&fake).len(), 2, "恰一帧/次，无自动重发");
            assert_eq!(row_count(&store), 2);
        }

        /// 写后 unknown 保留在途闸（不自动重试）；只有宿主撤卡帧才释放。
        #[tokio::test]
        async fn unknown_keeps_gate_until_host_frame() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Error(codes::NOT_READY));
            let pending = fake_pending(single_card("ix-1"));
            let sender = answer_sender(&fake, &pending, &store);
            let answers = vec![answer_entry("原题？", &["A"])];

            let unknown = sender
                .execute(
                    &ctx("a-1"),
                    &target(),
                    &answer_action("ix-1", answers.clone()),
                )
                .await
                .unwrap();
            assert_eq!(unknown.state, ActionState::Unknown);
            assert!(pending.inflight("ix-1"), "写后未知不得自动放开在途闸");
            assert_eq!(resolve_frames(&fake).len(), 1);

            // 宿主帧仍列该卡：闸保持，重试 stale 且零新帧。
            let blocked = sender
                .execute(
                    &ctx("a-2"),
                    &target(),
                    &answer_action("ix-1", answers.clone()),
                )
                .await
                .unwrap_err();
            assert_eq!(blocked.code, "stale_pending");
            assert_eq!(resolve_frames(&fake).len(), 1, "未知结果绝不自动重发");

            // 宿主帧撤卡（册整体替换缺席）→ 闸释放、展示同步撤下。
            pending.host_frame_without_card();
            assert!(!pending.inflight("ix-1"));
            let hidden = sender
                .execute(
                    &ctx("a-3"),
                    &target(),
                    &answer_action("ix-1", answers.clone()),
                )
                .await
                .unwrap_err();
            assert_eq!(hidden.code, "stale_pending", "撤卡后本地展示不得复活");

            // 宿主后续帧重新列出该 id：无需人工清闸即可重新作答。
            pending.host_frame_relists_card();
            fake.set_reply(Reply::Body(accepted_body()));
            let retried = sender
                .execute(&ctx("a-4"), &target(), &answer_action("ix-1", answers))
                .await
                .unwrap();
            assert_eq!(retried.state, ActionState::Accepted);
            assert_eq!(resolve_frames(&fake).len(), 2);
        }

        /// 本地答案校验失败：零 resolve、零账本行、零审计（预留晚于校验）。
        #[tokio::test]
        async fn invalid_answer_leaves_no_reservation() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let pending = fake_pending(single_card("ix-1"));
            let sender = answer_sender(&fake, &pending, &store);

            let error = sender
                .execute(
                    &ctx("a-1"),
                    &target(),
                    &answer_action("ix-1", vec![answer_entry("原题？", &["Z"])]),
                )
                .await
                .unwrap_err();
            assert_eq!(error.code, "invalid_answer");
            assert_eq!(resolve_frames(&fake).len(), 0);
            assert_eq!(row_count(&store), 0, "本地拒绝不得留下 reserved 行");
            assert!(audits(&store).is_empty(), "本地拒绝不得写 started 审计");
            assert!(!pending.inflight("ix-1"), "校验失败必须释放在途");
        }

        /// 授权失败（卡已撤/锚过期）：零 resolve、零账本行、零审计。
        #[tokio::test]
        async fn stale_pending_leaves_no_reservation() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let pending = fake_pending(single_card("ix-1"));
            let sender = answer_sender(&fake, &pending, &store);

            let error = sender
                .execute(
                    &ctx("a-1"),
                    &target(),
                    &answer_action("ix-missing", vec![answer_entry("原题？", &["A"])]),
                )
                .await
                .unwrap_err();
            assert_eq!(error.code, "stale_pending");
            assert_eq!(resolve_frames(&fake).len(), 0);
            assert_eq!(row_count(&store), 0, "授权失败不得留下 reserved 行");
            assert!(audits(&store).is_empty(), "授权失败不得写 started 审计");
        }

        /// resolve 确证零写（桥绑定拒绝）：send_failed 释放在途并允许新 actionId 重试。
        #[tokio::test]
        async fn resolve_zero_write_releases_inflight() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Error(codes::STALE_GENERATION));
            let pending = fake_pending(single_card("ix-1"));
            let sender = answer_sender(&fake, &pending, &store);
            let answers = vec![answer_entry("原题？", &["A"])];

            let failed = sender
                .execute(
                    &ctx("a-1"),
                    &target(),
                    &answer_action("ix-1", answers.clone()),
                )
                .await
                .unwrap();
            assert_eq!(failed.state, ActionState::SendFailed);
            assert!(!pending.inflight("ix-1"), "确证零写必须释放在途闸");

            fake.set_reply(Reply::Body(accepted_body()));
            let retry = sender
                .execute(&ctx("a-2"), &target(), &answer_action("ix-1", answers))
                .await
                .unwrap();
            assert_eq!(retry.state, ActionState::Accepted);
            assert_eq!(resolve_frames(&fake).len(), 2, "两次各恰一帧");
        }

        /// 独立 Snooze 动作：accepted / rejected / timeout 的收口与零 resolve。
        #[tokio::test]
        async fn standalone_snooze_execute_outcomes() {
            let snooze = ControlAction::Snooze {
                session_id: SESSION.to_string(),
                generation: GEN,
                interaction_id: "ix-1".to_string(),
            };

            // accepted：受理回执，账本 accepted，不消费卡且在途已释放。
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let pending = fake_pending(single_card("ix-1"));
            let sender = answer_sender(&fake, &pending, &store);
            let receipt = sender
                .execute(&ctx("a-1"), &target(), &snooze)
                .await
                .unwrap();
            assert_eq!(receipt.state, ActionState::Accepted);
            assert_eq!(pending.snooze_calls(), 1);
            // snooze 的协议身份同样与握手同源（三轮 A）。
            assert_eq!(
                pending.snooze_clients(),
                vec![PROTOCOL_CLIENT_ID.to_owned()]
            );
            assert!(!pending.inflight("ix-1"), "snooze 不消费卡，必须释放在途");
            assert!(pending.host_has_pending(&target(), "ix-1"));
            assert_eq!(resolve_frames(&fake).len(), 0);
            assert_eq!(stored_state(&store, "a-1").as_deref(), Some("accepted"));

            // rejected：错误原样上抛，账本保守 unknown，零 resolve。
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let pending = fake_pending(single_card("ix-1"));
            pending.set_snooze_error(codes::INVALID_ACTION);
            let sender = answer_sender(&fake, &pending, &store);
            let error = sender
                .execute(&ctx("a-1"), &target(), &snooze)
                .await
                .unwrap_err();
            assert_eq!(error.code, "invalid_action");
            assert_eq!(stored_state(&store, "a-1").as_deref(), Some("unknown"));
            assert!(!pending.inflight("ix-1"));

            // 超窗 unknown：错误上抛，账本 unknown，绝不重发。
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let pending = fake_pending(single_card("ix-1"));
            pending.set_snooze_error(codes::UNKNOWN);
            let sender = answer_sender(&fake, &pending, &store);
            let error = sender
                .execute(&ctx("a-1"), &target(), &snooze)
                .await
                .unwrap_err();
            assert_eq!(error.code, "unknown");
            assert_eq!(pending.snooze_calls(), 1);
            assert_eq!(stored_state(&store, "a-1").as_deref(), Some("unknown"));
        }
    }

    // ============================================================
    // T4.2 Slice A：stop 授权（tests::stop）
    // ============================================================

    mod stop {
        use super::*;

        use crate::services::zcode_control::local_queue::types::PriorityQueueExpectation;
        use crate::services::zcode_control::types::{
            ActiveWork, CapabilityView, CollaborationMode, ControlView, ModeView, QueueItemView,
            QueueView, SelectionView, SessionView, StopRequest,
        };

        fn work(kind: &str, execution_id: Option<&str>) -> ActiveWork {
            ActiveWork {
                source_command_id: None,
                kind: kind.to_owned(),
                foreground_execution_id: execution_id.map(str::to_owned),
            }
        }

        fn control(works: Vec<ActiveWork>) -> ControlView {
            ControlView {
                active_works: works,
            }
        }

        fn observed(execution_ids: &[&str]) -> ControlView {
            control(
                execution_ids
                    .iter()
                    .map(|id| work("primaryTurn", Some(id)))
                    .collect(),
            )
        }

        fn view(control: Option<ControlView>) -> SessionView {
            SessionView {
                session_id: SESSION.to_owned(),
                generation: GEN,
                revision: Some(4),
                ready: true,
                pending: Vec::new(),
                control,
                selection: None,
                capabilities: CapabilityView::default(),
                queue: QueueView::default(),
                execution_terminal: None,
                input_routing: None,
            }
        }

        /// F06 轮 1：带官方队列条目的新鲜视图（非 choice 形态）。
        fn queue_view(ids: &[&str]) -> QueueView {
            QueueView {
                unparsed_items: 0,
                known: true,
                paused: Some(false),
                items: ids
                    .iter()
                    .enumerate()
                    .map(|(index, id)| QueueItemView {
                        input_id: (*id).to_owned(),
                        text: format!("queued {id}"),
                        position: Some(index as u32),
                        kind: Some("sendText".into()),
                        dispatch_state: Some("queued".into()),
                        has_attachments: false,
                    })
                    .collect(),
                ..Default::default()
            }
        }

        fn request(execution_id: Option<&str>) -> StopRequest {
            StopRequest {
                expected_foreground_execution_id: execution_id.map(str::to_owned),
            }
        }

        fn stop_action(expected: &str) -> ControlAction {
            ControlAction::Stop {
                session_id: SESSION.to_owned(),
                generation: GEN,
                expected_foreground_execution_id: expected.to_owned(),
            }
        }

        /// stop 端口的一次脚本化读：可选延迟 + 视图或瞬时错误。
        #[derive(Clone)]
        struct StopRead {
            delay: Duration,
            result: Result<SessionView, &'static str>,
        }

        impl StopRead {
            fn view(view: SessionView) -> Self {
                Self {
                    delay: Duration::ZERO,
                    result: Ok(view),
                }
            }

            fn error(code: &'static str) -> Self {
                Self {
                    delay: Duration::ZERO,
                    result: Err(code),
                }
            }

            /// 单次读挂住的模拟（生产可因重订阅 RPC 各占一个 10s 窗）。
            fn delayed(mut self, delay: Duration) -> Self {
                self.delay = delay;
                self
            }
        }

        /// stop 端口 fake：按次脚本化 `session` 读（延迟/错误/快照）+ 脚本化宿主终态。
        ///
        /// `reads` 的最后一项在后续调用中重复（首读 = 新鲜 control，第二次 =
        /// 写前复核）。`wait_stop_cleared` 返回脚本布尔（至多睡 `wait_delay`）并记录
        /// `(executionId, baselineRevision, timeout)`——命令层只信端口证据。
        struct FakeStop {
            reads: Mutex<Vec<StopRead>>,
            session_calls: AtomicUsize,
            session_budgets: Mutex<Vec<Duration>>,
            wait_result: AtomicBool,
            wait_delay: Mutex<Duration>,
            wait_calls: Mutex<Vec<(String, u64, Duration)>>,
        }

        impl FakeStop {
            fn new(views: Vec<SessionView>) -> Arc<Self> {
                Self::script(views.into_iter().map(StopRead::view).collect())
            }

            fn script(reads: Vec<StopRead>) -> Arc<Self> {
                assert!(!reads.is_empty(), "fake 至少需要一次读");
                Arc::new(Self {
                    reads: Mutex::new(reads),
                    session_calls: AtomicUsize::new(0),
                    session_budgets: Mutex::new(Vec::new()),
                    wait_result: AtomicBool::new(false),
                    wait_delay: Mutex::new(Duration::ZERO),
                    wait_calls: Mutex::new(Vec::new()),
                })
            }

            fn observed(execution_ids: &[&str]) -> Arc<Self> {
                Self::new(vec![view(Some(observed(execution_ids)))])
            }

            fn idle() -> Arc<Self> {
                Self::new(vec![view(Some(control(Vec::new())))])
            }

            fn unknown() -> Arc<Self> {
                Self::new(vec![view(None)])
            }

            fn generation(generation: u64) -> Arc<Self> {
                let mut stale = view(Some(observed(&["E-existing"])));
                stale.generation = generation;
                Self::new(vec![stale])
            }

            fn sequence(views: Vec<SessionView>) -> Arc<Self> {
                Self::new(views)
            }

            fn set_wait_result(&self, result: bool) {
                self.wait_result.store(result, Ordering::SeqCst);
            }

            fn set_wait_delay(&self, delay: Duration) {
                *self.wait_delay.lock().unwrap() = delay;
            }

            fn session_calls(&self) -> usize {
                self.session_calls.load(Ordering::SeqCst)
            }

            fn session_budgets(&self) -> Vec<Duration> {
                self.session_budgets.lock().unwrap().clone()
            }

            fn wait_calls(&self) -> Vec<(String, u64, Duration)> {
                self.wait_calls.lock().unwrap().clone()
            }
        }

        impl StopPort for FakeStop {
            fn session<'a>(
                &'a self,
                _target: &'a BoundTarget,
                timeout: Duration,
            ) -> BoxFuture<'a, ZResult<SessionView>> {
                Box::pin(async move {
                    let calls = self.session_calls.fetch_add(1, Ordering::SeqCst);
                    self.session_budgets.lock().unwrap().push(timeout);
                    let read = {
                        let reads = self.reads.lock().unwrap();
                        reads[calls.min(reads.len() - 1)].clone()
                    };
                    if !read.delay.is_zero() {
                        // 端口契约：预算内必须返回；读挂住到期 → not_ready（不超窗）。
                        if tokio::time::timeout(timeout, tokio::time::sleep(read.delay))
                            .await
                            .is_err()
                        {
                            return Err(ZcodeError::of(codes::NOT_READY));
                        }
                    }
                    match read.result {
                        Ok(view) => Ok(view),
                        Err(code) => Err(ZcodeError::of(code)),
                    }
                })
            }

            fn wait_stop_cleared<'a>(
                &'a self,
                _target: &'a BoundTarget,
                execution_id: &'a str,
                baseline_revision: u64,
                timeout: Duration,
            ) -> BoxFuture<'a, bool> {
                Box::pin(async move {
                    self.wait_calls.lock().unwrap().push((
                        execution_id.to_owned(),
                        baseline_revision,
                        timeout,
                    ));
                    let delay = (*self.wait_delay.lock().unwrap()).min(timeout);
                    if !delay.is_zero() {
                        tokio::time::sleep(delay).await;
                    }
                    self.wait_result.load(Ordering::SeqCst)
                })
            }
        }

        fn mode_view(mode: CollaborationMode, revision: u64) -> SessionView {
            let mut view = view(Some(control(Vec::new())));
            view.revision = Some(revision);
            view.selection = Some(SelectionView {
                provider: "p".into(),
                model: "m".into(),
                thought: None,
                models: vec![],
                providers: vec![],
                mode: Some(ModeView {
                    raw_mode: Some(mode),
                    plan_enabled: Some(mode == CollaborationMode::Plan),
                    effective_mode: Some(mode),
                }),
            });
            view
        }

        #[tokio::test]
        async fn mode_requires_confirmed_idle_control() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let mut no_control = mode_view(CollaborationMode::Build, 4);
            no_control.control = None;
            let stop = FakeStop::sequence(vec![no_control]);
            let mut caps = CapabilityView::default();
            caps.mode.enabled = true;
            caps.mode.reason_code = None;
            let sender = stop_sender(&fake, &stop, &store).with_capabilities(caps);
            let action = ControlAction::Mode {
                session_id: SESSION.to_owned(),
                generation: GEN,
                mode: CollaborationMode::Plan,
                confirm_full_access: false,
            };
            let err = sender
                .execute(&ctx("m-unknown"), &target(), &action)
                .await
                .unwrap_err();
            assert_eq!(err.code, codes::NOT_READY);
            assert!(envelopes_of_type(&fake, "switchCollaborationMode").is_empty());
        }

        #[tokio::test]
        async fn mode_switch_sends_one_frame_and_confirms_only_fresh_config() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let stop = FakeStop::sequence(vec![
                mode_view(CollaborationMode::Build, 4),
                mode_view(CollaborationMode::Plan, 5),
            ]);
            let mut caps = CapabilityView::default();
            caps.mode.enabled = true;
            caps.mode.reason_code = None;
            let sender = stop_sender(&fake, &stop, &store)
                .with_capabilities(caps)
                .with_selection_confirm_timeout(Duration::from_millis(200));
            let action = ControlAction::Mode {
                session_id: SESSION.to_owned(),
                generation: GEN,
                mode: CollaborationMode::Plan,
                confirm_full_access: false,
            };
            let receipt = sender
                .execute(&ctx("m-1"), &target(), &action)
                .await
                .unwrap();
            assert_eq!(receipt.state, ActionState::Confirmed);
            let frames = envelopes_of_type(&fake, "switchCollaborationMode");
            assert_eq!(frames.len(), 1, "恰一帧模式命令");
            assert_eq!(frames[0]["payload"], serde_json::json!({"mode": "plan"}));
            assert_eq!(frames[0]["baseRevision"], 4);

            let denied = ControlAction::Mode {
                session_id: SESSION.to_owned(),
                generation: GEN,
                mode: CollaborationMode::Yolo,
                confirm_full_access: false,
            };
            assert!(sender
                .execute(&ctx("m-2"), &target(), &denied)
                .await
                .is_err());
            assert_eq!(envelopes_of_type(&fake, "switchCollaborationMode").len(), 1);
        }

        fn stop_sender(
            fake: &Arc<FakeBridge>,
            stop: &Arc<FakeStop>,
            store: &DeviceStore,
        ) -> CommandSender {
            sender(fake, store)
                .with_stop(stop.clone())
                .with_confirm_timeout(Duration::from_millis(50))
                // 未知 control 的等待窗压到毫秒级（生产 10s）。
                .with_initial_control_wait(Duration::from_millis(60), Duration::from_millis(5))
        }

        /// 出站帧按信封 `type` 过滤（只读观测）。
        fn envelopes_of_type(fake: &FakeBridge, envelope_type: &str) -> Vec<Value> {
            fake.frames()
                .into_iter()
                .filter_map(|frame| {
                    let envelope = frame.args.first()?.clone();
                    (envelope.get("type").and_then(Value::as_str) == Some(envelope_type))
                        .then_some(envelope)
                })
                .collect()
        }

        fn stored_state(store: &DeviceStore, action_id: &str) -> Option<String> {
            store.with(|conn| {
                conn.query_row(
                    "SELECT state FROM zcode_actions WHERE action_id = ?1",
                    [action_id],
                    |row| row.get(0),
                )
                .ok()
            })
        }

        /// 动作行的失败原因码（只读观测；`None` = 无行或无原因）。
        fn stored_reason(store: &DeviceStore, action_id: &str) -> Option<String> {
            store.with(|conn| {
                conn.query_row(
                    "SELECT reason_code FROM zcode_actions WHERE action_id = ?1",
                    [action_id],
                    |row| row.get(0),
                )
                .ok()
                .flatten()
            })
        }

        /// **C01**：stop-staged 在 reserve 之后被 writer 写前复核拒绝（确证零写）时，
        /// 动作行必须落 `send_failed` + 原冻结码——绝不能停在 `reserved`/`unknown`。
        ///
        /// 旧实现该分支只返回 `BeforeWrite`、不写回执：预留行保持 `reserved`（读作
        /// Unknown），同 actionId 重放会取回「可能已写」的假回执。这里同时锁住
        /// 「同 actionId 重放零新增帧、零新增行」。
        #[tokio::test]
        async fn c01_stop_staged_not_submitted_records_send_failed_and_replay_zero_frames() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            fake.guarded_not_submitted.store(true, Ordering::SeqCst);
            let mut seen = view(Some(observed(&["E-existing"])));
            seen.queue = queue_view(&["q1", "q2"]);
            seen.input_routing = Some(crate::services::zcode_control::types::InputRoutingView {
                mode: "startNow".into(),
                reason_code: None,
            });
            let stop = FakeStop::new(vec![seen]);
            let expected = PriorityQueueExpectation {
                known: true,
                item_ids: vec!["q1".to_owned(), "q2".to_owned()],
                held: None,
            };
            let action_id = "stop-c01-zero-write";
            let result = stop_sender(&fake, &stop, &store)
                .execute_stop_staged(
                    &ctx(action_id),
                    &target(),
                    &stop_action("E-existing"),
                    Some(&expected),
                )
                .await;
            let error = match result {
                Err(PreparedDispatchError::BeforeWrite(error)) => error,
                other => panic!("确证零写必须归 BeforeWrite，got {other:?}"),
            };
            assert_eq!(
                error.code,
                codes::NOT_READY,
                "writer 写前复核以冻结码 not_ready 收口"
            );
            assert_eq!(fake.wire(), 0, "确证零写：零帧");
            assert_eq!(row_count(&store), 1, "只允许预留动画那一行");
            let state = stored_state(&store, action_id);
            assert_eq!(
                state.as_deref(),
                Some("send_failed"),
                "确证零写必须落确定失败（不得是 reserved/unknown），got {state:?}"
            );
            assert_ne!(state.as_deref(), Some("unknown"));
            assert_eq!(
                stored_reason(&store, action_id).as_deref(),
                Some(codes::NOT_READY),
                "失败原因必须保留 writer 给的原始冻结码"
            );

            // 同 actionId 同载荷重放：只回既有 send_failed 回执，零新增帧、零新增行。
            let replay = stop_sender(&fake, &stop, &store)
                .execute_stop_staged(
                    &ctx(action_id),
                    &target(),
                    &stop_action("E-existing"),
                    Some(&expected),
                )
                .await
                .expect("send_failed 是可重放的确定回执");
            assert_eq!(replay.state, ActionState::SendFailed);
            assert_eq!(replay.reason_code.as_deref(), Some(codes::NOT_READY));
            assert_eq!(fake.wire(), 0, "重放不得新增任何帧");
            assert_eq!(row_count(&store), 1, "重放不得新增动作行");
        }

        /// **C01**：写出事实码必须按类型映射，不能沿用底层错误码：
        /// - `Written(Err(not_ready))`（已写出但无可信 ACK）→ `written_unconfirmed`；
        /// - `Unknown(offline)`（writer 是否写出不可确认）→ `write_unknown`。
        #[tokio::test]
        async fn c01_written_error_maps_to_written_unconfirmed_and_unknown_maps_write_unknown() {
            let queue = || {
                let mut seen = view(Some(observed(&["E-existing"])));
                seen.queue = queue_view(&["q1"]);
                seen.input_routing =
                    Some(crate::services::zcode_control::types::InputRoutingView {
                        mode: "startNow".into(),
                        reason_code: None,
                    });
                seen
            };
            let expected = PriorityQueueExpectation {
                known: true,
                item_ids: vec!["q1".to_owned()],
                held: None,
            };

            // ① 帧已写出、ACK 不可信：FakeBridge 记录一帧后返回 not_ready，
            //    guarded 结果按「已写」语义包裹（Written(Err(not_ready))）。
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Error(codes::NOT_READY));
            let stop = FakeStop::new(vec![queue()]);
            let result = stop_sender(&fake, &stop, &store)
                .execute_stop_staged(
                    &ctx("c01-written-unconfirmed"),
                    &target(),
                    &stop_action("E-existing"),
                    Some(&expected),
                )
                .await;
            match result {
                Err(PreparedDispatchError::MayHaveWritten(error)) => assert_eq!(
                    error.code,
                    codes::WRITTEN_UNCONFIRMED,
                    "已写出但 ACK 不可信必须映射成独立事实码，got {error:?}"
                ),
                other => panic!("已写出的失败必须按可能已写结算，got {other:?}"),
            }
            assert_eq!(
                envelopes_of_type(&fake, "stop").len(),
                1,
                "帧确已写出（只是 ACK 不可信）"
            );

            // ② 写出未知：底层 offline 不得冒充「确证零写」，命令层统一映射
            //    write_unknown（保留「可能已写」的保守结算）。
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            fake.guarded_unknown.store(true, Ordering::SeqCst);
            let stop = FakeStop::new(vec![queue()]);
            let result = stop_sender(&fake, &stop, &store)
                .execute_stop_staged(
                    &ctx("c01-write-unknown"),
                    &target(),
                    &stop_action("E-existing"),
                    Some(&expected),
                )
                .await;
            match result {
                Err(PreparedDispatchError::MayHaveWritten(error)) => {
                    assert_eq!(
                        error.code,
                        codes::WRITE_UNKNOWN,
                        "写出未知必须映射成 write_unknown，got {error:?}"
                    );
                    assert_ne!(
                        error.code,
                        codes::OFFLINE,
                        "不得把底层 offline 原样上抛（那会被误读成确定零写）"
                    );
                }
                other => panic!("写出未知必须按可能已写结算，got {other:?}"),
            }
            assert_eq!(fake.wire(), 0, "Unknown 分支不产生可观测帧");
        }

        #[tokio::test]
        async fn stop_stage_transport_error_after_frame_is_uncertain() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Error(codes::NO_SESSION));
            let stop = FakeStop::observed(&["E-existing"]);
            let result = stop_sender(&fake, &stop, &store)
                .execute_stop_staged(
                    &ctx("stop-transport"),
                    &target(),
                    &stop_action("E-existing"),
                    None,
                )
                .await;
            assert!(matches!(
                result,
                Err(PreparedDispatchError::MayHaveWritten(_))
            ));
            assert_eq!(envelopes_of_type(&fake, "stop").len(), 1);
            assert!(stored_state(&store, "stop-transport").is_some());
        }

        #[tokio::test]
        async fn stop_stage_reports_postwrite_record_failure() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let stop = FakeStop::observed(&["E-existing"]);
            store.with(|c| c.execute_batch("CREATE TRIGGER synthetic_stop_fail BEFORE UPDATE ON zcode_actions BEGIN SELECT RAISE(ABORT,'synthetic'); END;").unwrap());
            let result = stop_sender(&fake, &stop, &store)
                .execute_stop_staged(
                    &ctx("stop-stage"),
                    &target(),
                    &stop_action("E-existing"),
                    None,
                )
                .await;
            assert!(
                matches!(result, Err(PreparedDispatchError::MayHaveWritten(error)) if error.is(codes::STORAGE_FAILED))
            );
            assert_eq!(envelopes_of_type(&fake, "stop").len(), 1);
        }

        #[tokio::test]
        async fn stop_stage_queue_identity_match_keeps_one_stop_frame() {
            // 同一官方队列身份 → 写前复核通过，正常写出一帧 stop。
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let mut first = view(Some(observed(&["E-existing"])));
            first.queue = queue_view(&["q1", "q2"]);
            first.input_routing = Some(crate::services::zcode_control::types::InputRoutingView {
                mode: "startNow".into(),
                reason_code: None,
            });
            let mut second = view(Some(observed(&["E-existing"])));
            second.queue = queue_view(&["q1", "q2"]);
            second.input_routing = Some(crate::services::zcode_control::types::InputRoutingView {
                mode: "startNow".into(),
                reason_code: None,
            });
            let stop = FakeStop::sequence(vec![first, second]);
            let expected = PriorityQueueExpectation {
                known: true,
                item_ids: vec!["q1".to_owned(), "q2".to_owned()],
                held: None,
            };
            let receipt = stop_sender(&fake, &stop, &store)
                .execute_stop_staged(
                    &ctx("stop-queue-match"),
                    &target(),
                    &stop_action("E-existing"),
                    Some(&expected),
                )
                .await
                .unwrap();
            assert_eq!(receipt.state, ActionState::Accepted);
            assert_eq!(envelopes_of_type(&fake, "stop").len(), 1);
        }

        #[tokio::test]
        async fn stop_stage_queue_identity_mismatch_writes_zero_frames() {
            // review 轮 1 Major 2：同一回合仍在，但最终写前确认视图的官方队列
            // q1→q2；插队停止携带动作前队列身份 → 写前失配按既有 BeforeWrite
            // 收口：零 stop 帧、零 send 帧、零预留（不冒充停止）。
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let mut first = view(Some(observed(&["E-existing"])));
            first.queue = queue_view(&["q1"]);
            first.input_routing = Some(crate::services::zcode_control::types::InputRoutingView {
                mode: "startNow".into(),
                reason_code: None,
            });
            let mut second = view(Some(observed(&["E-existing"])));
            second.queue = queue_view(&["q2"]);
            second.input_routing = Some(crate::services::zcode_control::types::InputRoutingView {
                mode: "startNow".into(),
                reason_code: None,
            });
            let stop = FakeStop::sequence(vec![first, second]);
            let expected = PriorityQueueExpectation {
                known: true,
                item_ids: vec!["q1".to_owned()],
                held: None,
            };
            let result = stop_sender(&fake, &stop, &store)
                .execute_stop_staged(
                    &ctx("stop-queue-drift"),
                    &target(),
                    &stop_action("E-existing"),
                    Some(&expected),
                )
                .await;
            assert!(
                matches!(result, Err(PreparedDispatchError::BeforeWrite(error)) if error.is(codes::INVALID_ACTION)),
                "队列身份在最终写帧前失配必须 BeforeWrite 收口"
            );
            assert!(
                envelopes_of_type(&fake, "stop").is_empty(),
                "失配必须零 stop 帧"
            );
            assert!(
                envelopes_of_type(&fake, "sendText").is_empty(),
                "失配必须零 send 帧"
            );
            assert!(
                stored_state(&store, "stop-queue-drift").is_none(),
                "写前拒绝不得留下预留行"
            );
        }

        /// 精确命中的请求返回**宿主观察到的原值**（不挑第一个、不改写）。
        #[test]
        fn authorize_stop_returns_exact_observed_execution() {
            let control = control(vec![
                work("subAgent", None),
                work("primaryTurn", Some("E-existing")),
                work("primaryTurn", Some("E-sibling")),
            ]);
            let id = authorize_stop(&view(Some(control)), &request(Some("E-existing")))
                .expect("an observed foreground execution authorizes stop");
            assert_eq!(id, "E-existing");
            assert_ne!(id, "E-sibling", "must never pick another observed work");
        }

        /// control 未知（宿主未宣告 `activeWorks` 数组）：零 stop，`not_ready`。
        #[tokio::test]
        async fn unknown_control_is_zero_stop() {
            for request in [request(Some("E-existing")), request(None)] {
                let error = authorize_stop(&view(None), &request)
                    .expect_err("unknown control must never authorize a stop");
                assert!(
                    error.is(codes::NOT_READY),
                    "unknown control is not_ready, got {error:?}"
                );
            }

            // 命令层：未知 control → not_ready，零帧零行、零审计；未装配端口同样拒绝。
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let stop = FakeStop::unknown();
            let error = stop_sender(&fake, &stop, &store)
                .execute(&ctx("a-1"), &target(), &stop_action("E-existing"))
                .await
                .unwrap_err();
            assert!(error.is(codes::NOT_READY));
            let unwired = sender(&fake, &store)
                .execute(&ctx("a-2"), &target(), &stop_action("E-existing"))
                .await
                .unwrap_err();
            assert!(unwired.is(codes::NOT_READY), "未装配 stop 端口必须拒绝");
            assert_eq!(envelopes_of_type(&fake, "stop").len(), 0);
            assert_eq!(row_count(&store), 0);
            assert!(audits(&store).is_empty());
        }

        /// 显式空 `activeWorks` = 已确认空闲：零 stop（按钮已过时）。
        #[tokio::test]
        async fn idle_control_is_zero_stop() {
            for request in [request(Some("E-existing")), request(None)] {
                let error = authorize_stop(&view(Some(control(Vec::new()))), &request)
                    .expect_err("idle control must never authorize a stop");
                assert!(
                    error.is(codes::STALE_PENDING),
                    "idle control is stale_pending, got {error:?}"
                );
            }

            // 命令层：空闲 → stale_pending（如实回执按钮过时），零帧零行。
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let stop = FakeStop::idle();
            let error = stop_sender(&fake, &stop, &store)
                .execute(&ctx("a-1"), &target(), &stop_action("E-existing"))
                .await
                .unwrap_err();
            assert!(error.is(codes::STALE_PENDING));
            assert_eq!(envelopes_of_type(&fake, "stop").len(), 0);
            assert_eq!(row_count(&store), 0);

            // 显式 `[]` 是**已确认空闲**：一次读即拒绝，绝不空等满 10s 窗。
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let stop = FakeStop::idle();
            let sender = sender(&fake, &store)
                .with_stop(stop.clone())
                .with_initial_control_wait(Duration::from_secs(1), Duration::from_millis(25));
            let started = std::time::Instant::now();
            let error = sender
                .execute(&ctx("a-1"), &target(), &stop_action("E-existing"))
                .await
                .unwrap_err();
            assert!(error.is(codes::STALE_PENDING));
            assert!(
                started.elapsed() < Duration::from_millis(400),
                "显式 [] 必须立即按空闲拒绝，不消耗等待窗，got {:?}",
                started.elapsed()
            );
            assert_eq!(stop.session_calls(), 1, "显式 [] 一次读即可确认空闲");
            assert_eq!(envelopes_of_type(&fake, "stop").len(), 0);
            assert_eq!(row_count(&store), 0);
        }

        /// 缺守卫 id 且有多个活动：歧义拒绝，绝不随取第一个。
        #[test]
        fn missing_requested_id_with_multiple_works_is_ambiguous() {
            let control = observed(&["E-a", "E-b"]);
            for absent in [None, Some("")] {
                let error = authorize_stop(&view(Some(control.clone())), &request(absent))
                    .expect_err("missing guard id with multiple works is ambiguous");
                assert!(
                    error.is(codes::TARGET_AMBIGUOUS),
                    "multi-work missing id is target_ambiguous, got {error:?}"
                );
            }

            // 只有一条活动时缺 id 仍是缺必需字段（不是「就停它」）。
            let error = authorize_stop(&view(Some(observed(&["E-a"]))), &request(None))
                .expect_err("the guard id is required");
            assert!(error.is(codes::INVALID_ACTION));
        }

        /// 旧按钮（执行已换）：精确不匹配 → `stop_target_changed`，零 stop。
        #[tokio::test]
        async fn changed_execution_rejects_old_button() {
            let error = authorize_stop(&view(Some(observed(&["E-new"]))), &request(Some("E-old")))
                .expect_err("a stale stop button must be rejected");
            assert!(error.is(codes::STOP_TARGET_CHANGED));

            // 只认精确相等：大小写/前缀都不算命中。
            let error = authorize_stop(&view(Some(observed(&["E-New"]))), &request(Some("E-new")))
                .expect_err("exact match only");
            assert!(error.is(codes::STOP_TARGET_CHANGED));

            // 命令层：点击后被晚到的旧快照确认，写前复核发现执行已换 → 零帧零行。
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let stop = FakeStop::sequence(vec![
                view(Some(observed(&["E-old"]))),
                view(Some(observed(&["E-new"]))),
            ]);
            let error = stop_sender(&fake, &stop, &store)
                .execute(&ctx("a-1"), &target(), &stop_action("E-old"))
                .await
                .unwrap_err();
            assert!(error.is(codes::STOP_TARGET_CHANGED));
            assert_eq!(stop.session_calls(), 2, "写前必须重取同一目标的 control");
            assert_eq!(envelopes_of_type(&fake, "stop").len(), 0);
            assert_eq!(row_count(&store), 0);
            assert!(audits(&store).is_empty());
        }

        /// 键路径：只停新鲜 control 已观察到的既有执行——**不**先触发新执行。
        #[tokio::test]
        async fn production_stops_observed_existing_execution_without_trigger() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let stop = FakeStop::observed(&["E-existing"]);
            stop.set_wait_result(true);
            let receipt = stop_sender(&fake, &stop, &store)
                .execute(&ctx("a-1"), &target(), &stop_action("E-existing"))
                .await
                .unwrap();

            let send_text_frames = envelopes_of_type(&fake, "sendText");
            let stop_frames = envelopes_of_type(&fake, "stop");
            assert_eq!(send_text_frames.len(), 0, "打断绝不为先触发而合成 sendText");
            assert_eq!(stop_frames.len(), 1, "全生命周期恰一帧");
            assert_eq!(
                stop_frames[0]["payload"]["expectedForegroundExecutionId"],
                serde_json::json!("E-existing")
            );
            assert_eq!(
                stop_frames[0]["payload"]
                    .as_object()
                    .map(serde_json::Map::len),
                Some(1),
                "stop payload 只带 expectedForegroundExecutionId"
            );
            assert_eq!(stop_frames[0]["type"], serde_json::json!(STOP_TYPE));
            assert_eq!(stop_frames[0]["sessionId"], serde_json::json!(SESSION));
            assert_eq!(
                stop_frames[0]["clientId"],
                serde_json::json!(PROTOCOL_CLIENT_ID)
            );
            assert!(stop_frames[0].get("baseRevision").is_none(), "stop 免 CAS");

            let frames = fake.frames();
            assert_eq!(frames.len(), 1);
            assert_eq!(frames[0].channel, "zcode-agent");
            assert_eq!(frames[0].method, AGENT_SEND_COMMAND_METHOD);
            assert_eq!(frames[0].target, target());
            assert_eq!(receipt.state, ActionState::Confirmed);
            assert_eq!(receipt.session_id, SESSION);
            assert_eq!(receipt.generation, GEN);
            assert_eq!(fake.wire(), 1);
            assert_eq!(row_count(&store), 1);
            assert_eq!(stop.session_calls(), 2, "新鲜读取 + 写前复核各一次");

            let waits = stop.wait_calls();
            assert_eq!(waits.len(), 1, "ACK 后必须观察一次宿主终态");
            assert_eq!(waits[0].0, "E-existing");
            assert_eq!(waits[0].1, 4, "确认基线 = 写前复核视图的 control revision");
            assert_eq!(waits[0].2, Duration::from_millis(50));
            assert_eq!(stored_state(&store, "a-1").as_deref(), Some("confirmed"));
        }

        /// accepted ACK 只表示受理：宿主仍报目标在场时停在 accepted。
        #[tokio::test]
        async fn ack_does_not_prove_stopped() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let stop = FakeStop::observed(&["E-existing"]);
            let receipt = stop_sender(&fake, &stop, &store)
                .execute(&ctx("a-1"), &target(), &stop_action("E-existing"))
                .await
                .unwrap();

            assert_eq!(receipt.state, ActionState::Accepted);
            assert_ne!(receipt.state, ActionState::Confirmed);
            assert_eq!(stop.wait_calls().len(), 1);
            assert_eq!(envelopes_of_type(&fake, "stop").len(), 1);
            assert_eq!(stored_state(&store, "a-1").as_deref(), Some("accepted"));
        }

        /// 宿主守卫 noop（stopTargetChanged）如实显示未停止，绝不升级 confirmed。
        #[tokio::test]
        async fn noop_stop_target_changed_is_noop() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(serde_json::json!({
                "status": "noop",
                "reasonCode": "guard.stopTargetChanged",
            })));
            let stop = FakeStop::observed(&["E-existing"]);
            stop.set_wait_result(true);
            let receipt = stop_sender(&fake, &stop, &store)
                .execute(&ctx("a-1"), &target(), &stop_action("E-existing"))
                .await
                .unwrap();

            assert_eq!(receipt.state, ActionState::Noop);
            assert_ne!(receipt.state, ActionState::Accepted, "noop 不是成功");
            assert_ne!(receipt.state, ActionState::Confirmed);
            assert!(receipt.reason_code.is_none(), "宿主原因原文不得下发");
            assert!(stop.wait_calls().is_empty(), "noop 不得观察 confirmed");
            assert_eq!(stored_state(&store, "a-1").as_deref(), Some("noop"));
        }

        /// 宿主撤掉原目标 → confirmed；仅出现新执行（原目标仍在）→ 停在 accepted。
        #[tokio::test]
        async fn host_clear_confirms_and_new_execution_alone_does_not() {
            // 原目标缺席且 revision 前进（端口证据）→ confirmed。
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let stop = FakeStop::observed(&["E-existing"]);
            stop.set_wait_result(true);
            let confirmed = stop_sender(&fake, &stop, &store)
                .execute(&ctx("a-1"), &target(), &stop_action("E-existing"))
                .await
                .unwrap();
            assert_eq!(confirmed.state, ActionState::Confirmed);

            // 场上只有新执行、原目标仍被报告在场：新执行不是目标停止的证明。
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let mut host = view(Some(observed(&["E-existing", "E-new"])));
            host.revision = Some(5);
            let stop = FakeStop::new(vec![view(Some(observed(&["E-existing"]))), host]);
            let accepted = stop_sender(&fake, &stop, &store)
                .execute(&ctx("a-1"), &target(), &stop_action("E-existing"))
                .await
                .unwrap();
            assert_eq!(accepted.state, ActionState::Accepted);
            assert_ne!(accepted.state, ActionState::Confirmed);
            assert_eq!(stop.wait_calls()[0].0, "E-existing");
        }

        /// stop 端口视图/动作代际过期：零 stop（不猜、不降级到旧按钮）。
        #[tokio::test]
        async fn stale_generation_is_zero_stop() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let stop = FakeStop::generation(GEN + 1);
            let error = stop_sender(&fake, &stop, &store)
                .execute(&ctx("a-1"), &target(), &stop_action("E-existing"))
                .await
                .unwrap_err();
            assert!(error.is(codes::STALE_GENERATION));
            assert_eq!(stop.session_calls(), 1);
            assert_eq!(envelopes_of_type(&fake, "stop").len(), 0);
            assert_eq!(row_count(&store), 0);
            assert!(audits(&store).is_empty());

            // 动作自报的旧代际同样零帧。
            let stale_action = ControlAction::Stop {
                session_id: SESSION.to_owned(),
                generation: GEN + 1,
                expected_foreground_execution_id: "E-existing".to_owned(),
            };
            let error = stop_sender(&fake, &stop, &store)
                .execute(&ctx("a-2"), &target(), &stale_action)
                .await
                .unwrap_err();
            assert!(error.is(codes::STALE_GENERATION));
            assert_eq!(envelopes_of_type(&fake, "stop").len(), 0);
            assert_eq!(row_count(&store), 0);
        }

        /// 打断路径**永不**合成/发送 sendText：成功与无效打断都只允许 stop 帧。
        #[tokio::test]
        async fn stop_never_sends_send_text() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let stop = FakeStop::observed(&["E-existing"]);
            stop.set_wait_result(true);
            let sender = stop_sender(&fake, &stop, &store);

            sender
                .execute(&ctx("a-1"), &target(), &stop_action("E-existing"))
                .await
                .unwrap();
            sender
                .execute(&ctx("a-2"), &target(), &stop_action("E-missing"))
                .await
                .unwrap_err();

            assert_eq!(envelopes_of_type(&fake, "sendText").len(), 0);
            assert_eq!(envelopes_of_type(&fake, "stop").len(), 1);
            for frame in fake.frames() {
                assert_eq!(
                    frame.args[0]["type"],
                    serde_json::json!(STOP_TYPE),
                    "stop 路径唯一允许的信封类型"
                );
            }
        }

        /// 宿主在 ACK 前已清掉目标、但没有 accepted ACK → 保守 unknown（不确认）。
        #[tokio::test]
        async fn host_clear_before_ack_is_unknown() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::AckLost);
            let stop = FakeStop::observed(&["E-existing"]);
            stop.set_wait_result(true);
            let receipt = stop_sender(&fake, &stop, &store)
                .execute(&ctx("a-1"), &target(), &stop_action("E-existing"))
                .await
                .unwrap();

            assert_eq!(receipt.state, ActionState::Unknown);
            assert_ne!(receipt.state, ActionState::Accepted);
            assert_ne!(receipt.state, ActionState::Confirmed);
            assert!(
                stop.wait_calls().is_empty(),
                "没有 accepted ACK 就不得拿宿主现状升级 confirmed"
            );
            assert_eq!(envelopes_of_type(&fake, "stop").len(), 1, "超窗绝不重发");
        }

        /// 同 actionId 同载荷重放：只回既有回执，零第二帧、零新行、零重取 control。
        #[tokio::test]
        async fn stop_reuses_action_id_idempotently() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let stop = FakeStop::observed(&["E-existing"]);
            stop.set_wait_result(true);
            let sender = stop_sender(&fake, &stop, &store);

            let first = sender
                .execute(&ctx("a-1"), &target(), &stop_action("E-existing"))
                .await
                .unwrap();
            let second = sender
                .execute(&ctx("a-1"), &target(), &stop_action("E-existing"))
                .await
                .unwrap();

            assert_eq!(first.state, ActionState::Confirmed);
            assert_eq!(second.state, ActionState::Confirmed);
            assert_eq!(
                envelopes_of_type(&fake, "stop").len(),
                1,
                "同 id 重放零第二帧"
            );
            assert_eq!(stop.session_calls(), 2, "重放不得重新读取 control");
            assert_eq!(row_count(&store), 1);
        }

        /// 未知 control：最多等到有界窗（生产 10s），超时零 stop、`not_ready`
        /// （上游按 `unknown` 收口——没有可证明零写的 stop），绝不立刻拒绝。
        #[tokio::test]
        async fn unknown_control_waits_then_zero_stop() {
            assert_eq!(
                INITIAL_CONTROL_TIMEOUT,
                Duration::from_secs(10),
                "生产等待窗必须 ≤10s"
            );
            let probe = CommandSender::new(
                FakeBridge::new(Reply::Body(accepted_body())),
                DeviceStore::memory(),
            );
            assert_eq!(
                probe.initial_control_timeout, INITIAL_CONTROL_TIMEOUT,
                "生产构造必须用 10s 等待窗"
            );
            assert_eq!(probe.initial_control_poll, INITIAL_CONTROL_POLL);

            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let stop = FakeStop::unknown();
            let started = std::time::Instant::now();
            let error = stop_sender(&fake, &stop, &store)
                .execute(&ctx("a-1"), &target(), &stop_action("E-existing"))
                .await
                .unwrap_err();

            assert!(
                error.is(codes::NOT_READY),
                "等待窗耗尽如实回 not_ready，got {error:?}"
            );
            assert_eq!(
                classify_port_error(&error).0,
                ActionState::Unknown,
                "未知 control 的等待超时是保守 unknown（没有任何写出的证据）"
            );
            assert!(
                started.elapsed() >= Duration::from_millis(40),
                "必须在窗前轮询，而不是首个未知视图就拒绝"
            );
            assert!(
                stop.session_calls() >= 2,
                "窗内必须反复读同一目标的 control，got {}",
                stop.session_calls()
            );
            assert_eq!(envelopes_of_type(&fake, "stop").len(), 0);
            assert_eq!(row_count(&store), 0);
            assert!(audits(&store).is_empty());
        }

        /// 未知 control 在窗外前变为已确认：照常授权并恰一帧 stop（仍零 sendText）。
        #[tokio::test]
        async fn unknown_control_becomes_confirmed_then_stops() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let stop = FakeStop::sequence(vec![
                view(None),
                view(None),
                view(Some(observed(&["E-existing"]))),
            ]);
            stop.set_wait_result(true);
            let receipt = stop_sender(&fake, &stop, &store)
                .execute(&ctx("a-1"), &target(), &stop_action("E-existing"))
                .await
                .unwrap();

            assert_eq!(receipt.state, ActionState::Confirmed);
            let stop_frames = envelopes_of_type(&fake, "stop");
            assert_eq!(stop_frames.len(), 1, "全生命周期恰一帧");
            assert_eq!(
                stop_frames[0]["payload"]["expectedForegroundExecutionId"],
                serde_json::json!("E-existing")
            );
            assert_eq!(
                stop.session_calls(),
                4,
                "窗前两次未知 + 一次已确认 + 写前复核一次"
            );
            assert_eq!(envelopes_of_type(&fake, "sendText").len(), 0);
            assert_eq!(row_count(&store), 1);
            assert_eq!(stored_state(&store, "a-1").as_deref(), Some("confirmed"));
        }

        /// stop 的 rejected ACK：如实 `Rejected`，不观察宿主终态、不重发。
        #[tokio::test]
        async fn rejected_ack_stays_rejected_without_host_observation() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(serde_json::json!({
                "status": "rejected",
            })));
            let stop = FakeStop::observed(&["E-existing"]);
            stop.set_wait_result(true);
            let receipt = stop_sender(&fake, &stop, &store)
                .execute(&ctx("a-1"), &target(), &stop_action("E-existing"))
                .await
                .unwrap();

            assert_eq!(receipt.state, ActionState::Rejected);
            assert_ne!(receipt.state, ActionState::Accepted);
            assert_ne!(receipt.state, ActionState::Confirmed);
            assert!(stop.wait_calls().is_empty(), "rejected 不是停止证明");
            assert_eq!(envelopes_of_type(&fake, "stop").len(), 1, "拒绝后绝不重发");
            assert_eq!(stored_state(&store, "a-1").as_deref(), Some("rejected"));
        }

        /// 等待已确认 control 期间目标换代：立即零 stop（绝不拿旧代际视图授权，
        /// 也不空转到窗尽）；端口在写前拒绝 = 可证零写（`send_failed`）。
        #[tokio::test]
        async fn mid_wait_generation_change_is_zero_stop() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let mut moved = view(None);
            moved.generation = GEN + 1;
            let stop = FakeStop::sequence(vec![view(None), moved]);
            let error = stop_sender(&fake, &stop, &store)
                .execute(&ctx("a-1"), &target(), &stop_action("E-existing"))
                .await
                .unwrap_err();

            assert!(
                error.is(codes::STALE_GENERATION),
                "换代必须如实拒绝，got {error:?}"
            );
            assert_eq!(
                classify_port_error(&error).0,
                ActionState::SendFailed,
                "写前拒绝是可证零写（不是写后 unknown）"
            );
            assert_eq!(stop.session_calls(), 2, "第二次轮询即终止，不空转");
            assert_eq!(envelopes_of_type(&fake, "stop").len(), 0);
            assert_eq!(row_count(&store), 0);
            assert!(audits(&store).is_empty());
        }

        /// 瞬时不可读（重订阅窗口的 not_ready/offline、ready=false 的旧投影）不是
        /// 结论：等待层必须继续轮询到**同一个**总期限，窗前恢复即照常停止。
        #[tokio::test]
        async fn transient_session_error_does_not_abort_wait() {
            // ① 端口先报两次瞬时错误，再给已确认 control → 恰一帧 stop。
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let stop = FakeStop::script(vec![
                StopRead::error(codes::NOT_READY),
                StopRead::error(codes::OFFLINE),
                StopRead::view(view(Some(observed(&["E-existing"])))),
                StopRead::view(view(Some(observed(&["E-existing"])))),
            ]);
            stop.set_wait_result(true);
            let receipt = stop_sender(&fake, &stop, &store)
                .execute(&ctx("a-1"), &target(), &stop_action("E-existing"))
                .await
                .unwrap();
            assert_eq!(receipt.state, ActionState::Confirmed);
            assert_eq!(
                stop.session_calls(),
                4,
                "两次瞬时错误 + 一次已确认 + 写前复核"
            );
            assert_eq!(envelopes_of_type(&fake, "stop").len(), 1);
            assert_eq!(envelopes_of_type(&fake, "sendText").len(), 0);
            assert_eq!(row_count(&store), 1);

            // ② `ready=false` 但 control 仍在的旧投影不算已确认（不短路等待窗）。
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let mut stale = view(Some(observed(&["E-existing"])));
            stale.ready = false;
            let stop = FakeStop::sequence(vec![
                stale,
                view(Some(observed(&["E-existing"]))),
                view(Some(observed(&["E-existing"]))),
            ]);
            stop.set_wait_result(true);
            let receipt = stop_sender(&fake, &stop, &store)
                .execute(&ctx("a-2"), &target(), &stop_action("E-existing"))
                .await
                .unwrap();
            assert_eq!(receipt.state, ActionState::Confirmed);
            assert_eq!(stop.session_calls(), 3, "不新鲜视图后的一次轮询 + 写前复核");
            assert_eq!(envelopes_of_type(&fake, "stop").len(), 1);

            // ③ 全程瞬时错误：用满窗后 not_ready，零帧零行零审计。
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let stop = FakeStop::script(vec![StopRead::error(codes::NOT_READY)]);
            let started = std::time::Instant::now();
            let error = stop_sender(&fake, &stop, &store)
                .execute(&ctx("a-3"), &target(), &stop_action("E-existing"))
                .await
                .unwrap_err();
            assert!(
                error.is(codes::NOT_READY),
                "窗尽如实 not_ready, got {error:?}"
            );
            assert!(
                started.elapsed() >= Duration::from_millis(40),
                "必须持续轮询到窗尽（首个错误不是结论），got {:?}",
                started.elapsed()
            );
            assert!(stop.session_calls() >= 2, "窗内必须反复读");
            assert_eq!(envelopes_of_type(&fake, "stop").len(), 0);
            assert_eq!(row_count(&store), 0);
            assert!(audits(&store).is_empty());
        }

        /// 「最多等 10s」是**端到端**界：单次端口读（生产重订阅 RPC）只拿**剩余
        /// 期限**作硬预算，读挂住也必须按期收口，绝不让一个窗口被单读拖成 ~30s。
        #[tokio::test]
        async fn control_wait_respects_total_deadline() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let stop = FakeStop::script(vec![
                StopRead::view(view(None)).delayed(Duration::from_millis(200))
            ]);
            let started = std::time::Instant::now();
            let error = stop_sender(&fake, &stop, &store)
                .execute(&ctx("a-1"), &target(), &stop_action("E-existing"))
                .await
                .unwrap_err();
            let elapsed = started.elapsed();
            assert!(error.is(codes::NOT_READY), "期限收口, got {error:?}");
            assert!(
                elapsed >= Duration::from_millis(40),
                "至少等到窗前，got {elapsed:?}"
            );
            assert!(
                elapsed < Duration::from_millis(150),
                "单次读必须被剩余期限截断（60ms 窗），got {elapsed:?}"
            );
            assert_eq!(stop.session_calls(), 1, "一次挂住的读即耗尽整个窗");
            let budgets = stop.session_budgets();
            assert_eq!(budgets.len(), 1);
            assert!(
                budgets[0] <= Duration::from_millis(60) && budgets[0] >= Duration::from_millis(50),
                "读预算必须是剩余期限（≤60ms 窗），got {:?}",
                budgets[0]
            );
            assert_eq!(envelopes_of_type(&fake, "stop").len(), 0);
            assert_eq!(row_count(&store), 0);
            assert!(audits(&store).is_empty());
        }

        /// 探针 `observeStopTarget` 的 fail-closed 规则：只有 `primaryTurn` 条目
        /// 可作为目标；子 agent/compact/未知 kind 即使 id 精确相等也拒绝。
        #[tokio::test]
        async fn non_primary_work_kind_is_rejected() {
            for kind in ["subAgent", "compact", "workflow", "unknown"] {
                let control = control(vec![work(kind, Some("E-sub"))]);
                let error = authorize_stop(&view(Some(control)), &request(Some("E-sub")))
                    .expect_err("non-primary work kind must never authorize a stop");
                assert!(
                    error.is(codes::STOP_TARGET_CHANGED),
                    "{kind} 条目不得成为 stop 目标，got {error:?}"
                );
            }

            // 同一 id 出现在非 primary 条目里、primary 条目另有真实 id：只认后者。
            let mixed = control(vec![
                work("subAgent", Some("E-sub")),
                work("primaryTurn", Some("E-main")),
            ]);
            assert!(
                authorize_stop(&view(Some(mixed.clone())), &request(Some("E-sub")))
                    .expect_err("subagent id must not be smuggled through")
                    .is(codes::STOP_TARGET_CHANGED)
            );
            assert_eq!(
                authorize_stop(&view(Some(mixed)), &request(Some("E-main")))
                    .expect("the primary turn remains a valid target"),
                "E-main"
            );

            // 缺 id 的歧义只数**可执行**条目：subAgent 不制造「多目标」。
            let one_primary = control(vec![
                work("subAgent", None),
                work("primaryTurn", Some("E-main")),
            ]);
            assert!(authorize_stop(&view(Some(one_primary)), &request(None))
                .expect_err("guard id is required")
                .is(codes::INVALID_ACTION));

            // 命令层：非 primary 的 id 即使精确相等也零帧零行零审计。
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let stop = FakeStop::new(vec![view(Some(control(vec![work(
                "subAgent",
                Some("E-sub"),
            )])))]);
            let error = stop_sender(&fake, &stop, &store)
                .execute(&ctx("a-1"), &target(), &stop_action("E-sub"))
                .await
                .unwrap_err();
            assert!(error.is(codes::STOP_TARGET_CHANGED));
            assert_eq!(envelopes_of_type(&fake, "stop").len(), 0);
            assert_eq!(row_count(&store), 0);
            assert!(audits(&store).is_empty());
        }

        /// 基线 revision 未知时**永不**确认：写前视图没有水位 → 照常发 stop，
        /// 但停在 accepted（绝不拿 0 当基线把后续任一 revision 当「前进」）。
        #[tokio::test]
        async fn unknown_baseline_revision_never_confirms() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let mut no_revision = view(Some(observed(&["E-existing"])));
            no_revision.revision = None;
            let stop = FakeStop::sequence(vec![view(Some(observed(&["E-existing"]))), no_revision]);
            stop.set_wait_result(true);
            let receipt = stop_sender(&fake, &stop, &store)
                .execute(&ctx("a-1"), &target(), &stop_action("E-existing"))
                .await
                .unwrap();

            assert_eq!(
                receipt.state,
                ActionState::Accepted,
                "没有水位就没有因果证据，绝不升级 confirmed"
            );
            assert!(
                stop.wait_calls().is_empty(),
                "基线未知时不得开始确认观察（更不得拿 0 当基线）"
            );
            assert_eq!(envelopes_of_type(&fake, "stop").len(), 1, "写仍然发生");
            assert_eq!(stored_state(&store, "a-1").as_deref(), Some("accepted"));
        }

        /// 双击打断（同一 execution、新 actionId）且首帧仍在途：命令层无跨 actionId
        /// 去重，第二帧照发；宿主守卫把它当 `stopTargetChanged` → `noop`，回执如实
        /// 显示未停止（**不**伪造 accepted/confirmed）。这是已文档化的已知边界：
        /// 在命令层对从未离机的动作落预留/审计会破坏账本纪律，去重交给手机端防连点
        /// 与宿主幂等。
        #[tokio::test]
        async fn double_tap_new_action_id_defers_to_host_noop() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            fake.queue_reply(Reply::Body(accepted_body()));
            fake.queue_reply(Reply::Body(serde_json::json!({
                "status": "noop",
                "reasonCode": "guard.stopTargetChanged",
            })));
            let stop = FakeStop::observed(&["E-existing"]);
            // 首击 ACK 后停在确认窗内（fake 等待 1s，确认窗 2s）。
            stop.set_wait_delay(Duration::from_secs(1));
            let sender = Arc::new(
                sender(&fake, &store)
                    .with_stop(stop.clone())
                    .with_confirm_timeout(Duration::from_secs(2))
                    .with_initial_control_wait(Duration::from_millis(60), Duration::from_millis(5)),
            );
            let first = tokio::spawn({
                let sender = sender.clone();
                let (ctx, target, action) = (ctx("a-1"), target(), stop_action("E-existing"));
                async move { sender.execute(&ctx, &target, &action).await }
            });
            // 首帧已写出且首击处于确认观察中：此时第二击（新 actionId）不得阻塞。
            let _written = tokio::time::timeout(Duration::from_secs(2), fake.recorded.acquire())
                .await
                .expect("首帧未写出")
                .expect("semaphore");
            let second = tokio::time::timeout(
                Duration::from_secs(2),
                sender.execute(&ctx("a-2"), &target(), &stop_action("E-existing")),
            )
            .await
            .expect("第二击不得阻塞")
            .unwrap();

            assert_eq!(second.state, ActionState::Noop, "宿主守卫 noop 如实显示");
            assert_ne!(second.state, ActionState::Confirmed);
            assert!(second.reason_code.is_none(), "宿主原因原文不得下发");
            assert_eq!(
                envelopes_of_type(&fake, "stop").len(),
                2,
                "已知边界：换 actionId 的重复点击照发（由宿主幂等收口）"
            );
            let first = tokio::time::timeout(Duration::from_secs(3), first)
                .await
                .expect("首击超时")
                .unwrap()
                .unwrap();
            assert_eq!(first.state, ActionState::Accepted);
            assert_eq!(envelopes_of_type(&fake, "sendText").len(), 0);
        }
    }

    // ============================================================
    // R2 fix round 1（I-2）：运行中 send 的官方投递请求
    // ============================================================

    /// 本次 send 是否携带 `requestedDelivery="queue"` 的行为锁。
    ///
    /// 依据（`docs/superpowers/reviews/2026-10-29-zcode-r0-wire-evidence.md` §3/§4，
    /// `CLI@14762292`）：`sendText` 的投递意向在 `payload.requestedDelivery`，省略时
    /// **跟随宿主** `state.inputRouting.mode`。本端只在「本次动作的新鲜视图确认会话
    /// 在跑」时显式请求入队；判据不成立一律不带（交回宿主默认 startNow）。
    mod send_delivery {
        use super::*;
        use crate::services::zcode_control::local_queue::types::PriorityQueueExpectation;
        use crate::services::zcode_control::types::CapabilityPolicy;

        use crate::services::zcode_control::types::{
            ActiveWork, CapabilityView, ControlView, QueueItemView, QueueView, SessionView,
        };

        /// 只实现 `session` 读的端口 fake：本组用例只关心「运行中判据」的来源。
        /// `wait_stop_cleared`（停止终态）不在 send 路径上，恒 `false`。
        struct FakeSessions {
            read: Mutex<Result<SessionView, &'static str>>,
            calls: AtomicUsize,
        }

        impl FakeSessions {
            fn running() -> Arc<Self> {
                Self::new(Ok(view(
                    Some(control(vec![work("primaryTurn", Some("E-run"))])),
                    true,
                )))
            }

            fn new(read: Result<SessionView, &'static str>) -> Arc<Self> {
                Arc::new(Self {
                    read: Mutex::new(read),
                    calls: AtomicUsize::new(0),
                })
            }

            fn calls(&self) -> usize {
                self.calls.load(Ordering::SeqCst)
            }
        }

        impl StopPort for FakeSessions {
            fn session<'a>(
                &'a self,
                _target: &'a BoundTarget,
                _timeout: Duration,
            ) -> BoxFuture<'a, ZResult<SessionView>> {
                Box::pin(async move {
                    self.calls.fetch_add(1, Ordering::SeqCst);
                    self.read.lock().unwrap().clone().map_err(ZcodeError::of)
                })
            }

            fn wait_stop_cleared<'a>(
                &'a self,
                _target: &'a BoundTarget,
                _execution_id: &'a str,
                _baseline_revision: u64,
                _timeout: Duration,
            ) -> BoxFuture<'a, bool> {
                Box::pin(async { false })
            }
        }

        fn work(kind: &str, execution_id: Option<&str>) -> ActiveWork {
            ActiveWork {
                source_command_id: None,
                kind: kind.to_owned(),
                foreground_execution_id: execution_id.map(str::to_owned),
            }
        }

        fn control(works: Vec<ActiveWork>) -> ControlView {
            ControlView {
                active_works: works,
            }
        }

        fn view(control: Option<ControlView>, ready: bool) -> SessionView {
            SessionView {
                session_id: SESSION.to_owned(),
                generation: GEN,
                revision: Some(4),
                ready,
                pending: Vec::new(),
                control,
                selection: None,
                capabilities: CapabilityView::default(),
                queue: QueueView::default(),
                execution_terminal: None,
                input_routing: None,
            }
        }

        /// F06 轮 2：带官方队列条目的空闲视图（非 choice 形态）。
        fn idle_with_queue(ids: &[&str]) -> SessionView {
            let mut view = view(Some(control(vec![])), true);
            view.queue = QueueView {
                unparsed_items: 0,
                known: true,
                paused: Some(false),
                items: ids
                    .iter()
                    .enumerate()
                    .map(|(index, id)| QueueItemView {
                        input_id: (*id).to_owned(),
                        text: format!("queued {id}"),
                        position: Some(index as u32),
                        kind: Some("sendText".into()),
                        dispatch_state: Some("queued".into()),
                        has_attachments: false,
                    })
                    .collect(),
                ..Default::default()
            };
            view.input_routing = Some(crate::services::zcode_control::types::InputRoutingView {
                mode: "startNow".into(),
                reason_code: None,
            });
            view
        }

        #[tokio::test]
        async fn prepared_dispatch_replays_and_rejects_changed_frozen_text() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let sessions = FakeSessions::new(Ok(view(Some(control(vec![])), true)));
            let sender = sender(&fake, &store)
                .with_stop(sessions)
                .with_capabilities(CapabilityPolicy::verified_fixture());
            let first = freeze_send_text("Phone", "hello", true).unwrap();
            let receipt = sender
                .execute_prepared_send(&ctx("frozen"), &target(), &first, None, None, false)
                .await
                .unwrap();
            assert_eq!(
                receipt.send_admission.as_ref().unwrap().delivery,
                SendDelivery::StartNow
            );
            assert_eq!(fake.envelope(0)["payload"]["text"], first.wire_text());
            assert_eq!(fake.envelope(0)["payload"]["requestedDelivery"], "startNow");
            assert_eq!(
                sender
                    .execute_prepared_send(&ctx("frozen"), &target(), &first, None, None, false)
                    .await
                    .unwrap(),
                receipt
            );
            let changed = freeze_send_text("Phone", "other", true).unwrap();
            assert!(sender
                .execute_prepared_send(&ctx("frozen"), &target(), &changed, None, None, false)
                .await
                .is_err());
            assert_eq!(fake.wire(), 1);
        }

        #[tokio::test]
        async fn prepared_send_requires_fresh_idle_and_enabled_capability() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let prepared = freeze_send_text("Phone", "hello", true).unwrap();
            let busy = FakeSessions::running();
            let busy_sender = sender(&fake, &store)
                .with_stop(busy)
                .with_capabilities(CapabilityPolicy::verified_fixture());
            assert!(busy_sender
                .execute_prepared_send(&ctx("busy"), &target(), &prepared, None, None, false)
                .await
                .is_err());
            let unavailable =
                sender(&fake, &store).with_capabilities(CapabilityPolicy::verified_fixture());
            assert!(unavailable
                .execute_prepared_send(&ctx("unavailable"), &target(), &prepared, None, None, false)
                .await
                .is_err());
            let idle = FakeSessions::new(Ok(view(Some(control(vec![])), true)));
            let disabled = sender(&fake, &store).with_stop(idle);
            assert!(disabled
                .execute_prepared_send(&ctx("disabled"), &target(), &prepared, None, None, false)
                .await
                .is_err());
            assert_eq!(fake.wire(), 0);
            assert_eq!(row_count(&store), 0);
        }

        #[tokio::test]
        async fn prepared_send_queue_identity_mismatch_writes_zero_frames() {
            // 服务层复核看到 q1，命令层最终写前的新鲜视图已是 q2：按既有
            // BeforeWrite(invalid_action) 收口，零 send 帧、零预留行。
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let sessions = FakeSessions::new(Ok(idle_with_queue(&["q2"])));
            let sender = sender(&fake, &store)
                .with_stop(sessions)
                .with_capabilities(CapabilityPolicy::verified_fixture());
            let prepared = freeze_send_text("Phone", "hello", true).unwrap();
            let expected = PriorityQueueExpectation {
                known: true,
                item_ids: vec!["q1".to_owned()],
                held: None,
            };
            let result = sender
                .execute_prepared_send(
                    &ctx("queue-drift"),
                    &target(),
                    &prepared,
                    None,
                    Some(&expected),
                    false,
                )
                .await;
            assert!(
                matches!(result, Err(PreparedDispatchError::BeforeWrite(error)) if error.is(codes::INVALID_ACTION))
            );
            assert_eq!(fake.wire(), 0, "写前失配必须零 send 帧");
            assert_eq!(row_count(&store), 0, "写前拒绝不得留下预留行");
        }

        #[tokio::test]
        async fn prepared_send_queue_identity_match_writes_one_frame() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let sessions = FakeSessions::new(Ok(idle_with_queue(&["q1"])));
            let sender = sender(&fake, &store)
                .with_stop(sessions)
                .with_capabilities(CapabilityPolicy::verified_fixture());
            let prepared = freeze_send_text("Phone", "hello", true).unwrap();
            let expected = PriorityQueueExpectation {
                known: true,
                item_ids: vec!["q1".to_owned()],
                held: None,
            };
            let receipt = sender
                .execute_prepared_send(
                    &ctx("queue-match"),
                    &target(),
                    &prepared,
                    None,
                    Some(&expected),
                    false,
                )
                .await
                .unwrap();
            assert_eq!(receipt.state, ActionState::Accepted);
            assert_eq!(fake.wire(), 1);
        }

        #[tokio::test]
        async fn prepared_dispatch_exposes_prewrite_and_postwrite_failure_stages() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let prepared = freeze_send_text("Phone", "hello", true).unwrap();
            let idle = FakeSessions::new(Ok(view(Some(control(vec![])), true)));
            let disabled = sender(&fake, &store).with_stop(idle);
            assert!(
                matches!(disabled.execute_prepared_send(&ctx("before"),&target(),&prepared,None,None,false).await, Err(PreparedDispatchError::BeforeWrite(error)) if error.is(codes::NEEDS_EVIDENCE))
            );
            assert_eq!(fake.wire(), 0);
            store.with(|c|c.execute_batch("CREATE TRIGGER synthetic_fail_result BEFORE UPDATE ON zcode_actions BEGIN SELECT RAISE(ABORT,'synthetic'); END;").unwrap());
            let idle = FakeSessions::new(Ok(view(Some(control(vec![])), true)));
            let enabled = sender(&fake, &store)
                .with_stop(idle)
                .with_capabilities(CapabilityPolicy::verified_fixture());
            assert!(
                matches!(enabled.execute_prepared_send(&ctx("after"),&target(),&prepared,None,None,false).await, Err(PreparedDispatchError::MayHaveWritten(error)) if error.is(codes::STORAGE_FAILED))
            );
            assert_eq!(fake.wire(), 1);
        }
        #[tokio::test]
        async fn prepared_storage_failure_never_dispatches() {
            let store = DeviceStore::memory();
            store.with(|c| c.execute_batch("DROP TABLE write_audit").unwrap());
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let sessions = FakeSessions::new(Ok(view(Some(control(vec![])), true)));
            let sender = sender(&fake, &store)
                .with_stop(sessions)
                .with_capabilities(CapabilityPolicy::verified_fixture());
            let first = freeze_send_text("Phone", "hello", true).unwrap();
            assert!(sender
                .execute_prepared_send(&ctx("failed"), &target(), &first, None, None, false)
                .await
                .is_err());
            assert_eq!(fake.wire(), 0);
        }

        /// 出站信封里的 `payload.requestedDelivery`（缺席 = `None`）。
        fn requested_delivery(fake: &FakeBridge) -> Option<Value> {
            fake.envelope(0)
                .get("payload")
                .and_then(|payload| payload.get("requestedDelivery"))
                .cloned()
        }

        /// 运行中（官方 control：`primaryTurn` + 非空执行 id）→ 本次 send 显式请求入队。
        #[tokio::test]
        async fn running_send_requests_queue_delivery() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let sessions = FakeSessions::running();
            let sender = sender(&fake, &store).with_stop(sessions.clone());

            let receipt = sender
                .execute(&ctx("a-run"), &target(), &send_action("排队这条"))
                .await
                .unwrap();

            assert_eq!(receipt.state, ActionState::Accepted);
            assert_eq!(sessions.calls(), 1, "每次新派发读一次新鲜视图");
            assert_eq!(fake.frames().len(), 1, "恰一帧");
            let envelope = fake.envelope(0);
            assert_eq!(envelope["type"], SEND_TEXT_TYPE);
            assert_eq!(envelope["payload"]["text"], "排队这条", "正文原样");
            assert_eq!(
                requested_delivery(&fake),
                Some(Value::from("queue")),
                "运行中必须显式请求官方入队语义：{envelope}"
            );
            // 只带投递意向：不改全局 followupMode、不发 stop、不构造队列编辑命令。
            assert_eq!(
                fake.frames()
                    .iter()
                    .filter(|frame| frame.method != AGENT_SEND_COMMAND_METHOD)
                    .count(),
                0,
                "send 之外不得有任何出站帧"
            );

            // 幂等重放：同 actionId 同载荷只回既有回执，零新帧、零新读。
            sender
                .execute(&ctx("a-run"), &target(), &send_action("排队这条"))
                .await
                .unwrap();
            assert_eq!(fake.frames().len(), 1);
            assert_eq!(sessions.calls(), 1, "重放不得重读宿主视图");
        }

        /// C3：普通 execute_send 的确证零写也必须按原 ID 落 send_failed，
        /// 不得把 reserved 留成 unknown；重放零新增帧。
        #[tokio::test]
        async fn direct_send_not_submitted_settles_original_id_before_returning_error() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            fake.guarded_not_submitted.store(true, Ordering::SeqCst);
            let sessions = FakeSessions::running();
            let sender = sender(&fake, &store).with_stop(sessions);
            let action_id = "direct-c3-zero-write";

            let error = sender
                .execute(&ctx(action_id), &target(), &send_action("确证未写"))
                .await
                .expect_err("writer 明确 NotSubmitted 应返回原错误");
            assert_eq!(error.code, codes::NOT_READY);
            let state = store.with(|conn| {
                conn.query_row(
                    "SELECT state, reason_code FROM zcode_actions WHERE action_id = ?1",
                    [action_id],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
                )
                .unwrap()
            });
            assert_eq!(state.0, "send_failed");
            assert_eq!(state.1.as_deref(), Some(codes::NOT_READY));

            let replay = sender
                .execute(&ctx(action_id), &target(), &send_action("确证未写"))
                .await
                .expect("已持久化的确定零写回执可重放读取");
            assert_eq!(replay.state, ActionState::SendFailed);
            assert_eq!(replay.reason_code.as_deref(), Some(codes::NOT_READY));
            assert_eq!(fake.frames().len(), 0, "原请求与重放都不得写出 send 帧");
        }

        /// 空闲（宿主已确认 `activeWorks=[]`）→ 不带投递意向，跟随宿主默认。
        #[tokio::test]
        async fn idle_send_keeps_host_default_delivery() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let sessions = FakeSessions::new(Ok(view(Some(control(Vec::new())), true)));
            let sender = sender(&fake, &store).with_stop(sessions.clone());

            sender
                .execute(&ctx("a-idle"), &target(), &send_action("空闲发"))
                .await
                .unwrap();
            assert_eq!(sessions.calls(), 1);
            assert_eq!(fake.frames().len(), 1);
            assert_eq!(requested_delivery(&fake), None, "空闲不得请求入队");
        }

        /// control 未知（宿主未宣告 `activeWorks`）→ 不猜「在跑」，不带投递意向。
        #[tokio::test]
        async fn unknown_control_send_keeps_host_default_delivery() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let sessions = FakeSessions::new(Ok(view(None, true)));
            let sender = sender(&fake, &store).with_stop(sessions.clone());

            sender
                .execute(&ctx("a-unknown"), &target(), &send_action("未知 control"))
                .await
                .unwrap();
            assert_eq!(requested_delivery(&fake), None);
        }

        /// 投影不新鲜（`ready=false`）→ 旧视图不作数，不带投递意向。
        #[tokio::test]
        async fn stale_view_send_keeps_host_default_delivery() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let sessions = FakeSessions::new(Ok(view(
                Some(control(vec![work("primaryTurn", Some("E-stale"))])),
                false,
            )));
            let sender = sender(&fake, &store).with_stop(sessions.clone());

            sender
                .execute(&ctx("a-stale"), &target(), &send_action("旧视图"))
                .await
                .unwrap();
            assert_eq!(requested_delivery(&fake), None, "不新鲜视图不得当作在跑");
        }

        /// 只有子 agent / 无执行 id 的活动 → 不是「会话在跑」，不带投递意向。
        #[tokio::test]
        async fn non_primary_work_send_keeps_host_default_delivery() {
            for works in [
                vec![work("subAgent", Some("E-sub"))],
                vec![work("compact", None)],
                vec![work("primaryTurn", None)],
            ] {
                let store = DeviceStore::memory();
                let fake = FakeBridge::new(Reply::Body(accepted_body()));
                let sessions = FakeSessions::new(Ok(view(Some(control(works.clone())), true)));
                let sender = sender(&fake, &store).with_stop(sessions.clone());

                sender
                    .execute(&ctx("a-non-primary"), &target(), &send_action("非主回合"))
                    .await
                    .unwrap();
                assert_eq!(
                    requested_delivery(&fake),
                    None,
                    "非主回合不得请求入队：{works:?}"
                );
            }
        }

        /// 读失败只降级为「不带投递意向」：发送本身照发（零影响于既有语义）。
        #[tokio::test]
        async fn unreadable_view_send_still_delivers_once() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let sessions = FakeSessions::new(Err(codes::NOT_READY));
            let sender = sender(&fake, &store).with_stop(sessions.clone());

            let receipt = sender
                .execute(&ctx("a-unreadable"), &target(), &send_action("读不到"))
                .await
                .unwrap();
            assert_eq!(receipt.state, ActionState::Accepted, "读失败不得阻断发送");
            assert_eq!(fake.frames().len(), 1, "仍恰一帧");
            assert_eq!(requested_delivery(&fake), None);
        }

        /// 未装配视图读面 → 拿不到官方 control，不带投递意向（宁可不带，也不猜）。
        #[tokio::test]
        async fn unwired_view_port_send_keeps_host_default_delivery() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let sender = sender(&fake, &store);

            sender
                .execute(&ctx("a-unwired"), &target(), &send_action("未装配"))
                .await
                .unwrap();
            assert_eq!(fake.frames().len(), 1);
            assert_eq!(requested_delivery(&fake), None);
        }
    }

    // ============================================================
    // F3：inputRouting.mode="choice" 的旧队列处置（held queue CAS）
    // ============================================================

    mod held_queue {
        use super::*;

        use crate::services::zcode_control::types::{
            CapabilityView, HeldQueueChoice, HeldQueueDisposition, InputRoutingView,
            QueueActionAvailability, QueueItemView, QueueView, SessionView,
        };

        struct FakeSessions {
            read: SessionView,
            calls: AtomicUsize,
        }

        impl FakeSessions {
            fn new(read: SessionView) -> Arc<Self> {
                Arc::new(Self {
                    read,
                    calls: AtomicUsize::new(0),
                })
            }

            fn calls(&self) -> usize {
                self.calls.load(Ordering::SeqCst)
            }
        }

        impl StopPort for FakeSessions {
            fn session<'a>(
                &'a self,
                _target: &'a BoundTarget,
                _timeout: Duration,
            ) -> BoxFuture<'a, ZResult<SessionView>> {
                Box::pin(async move {
                    self.calls.fetch_add(1, Ordering::SeqCst);
                    Ok(self.read.clone())
                })
            }

            fn wait_stop_cleared<'a>(
                &'a self,
                _target: &'a BoundTarget,
                _execution_id: &'a str,
                _baseline_revision: u64,
                _timeout: Duration,
            ) -> BoxFuture<'a, bool> {
                Box::pin(async { false })
            }
        }

        fn view(mode: Option<&str>, ids: &[&str]) -> SessionView {
            SessionView {
                session_id: SESSION.to_owned(),
                generation: GEN,
                revision: Some(9),
                ready: true,
                pending: Vec::new(),
                control: None,
                selection: None,
                capabilities: CapabilityView::default(),
                queue: QueueView {
                    unparsed_items: 0,
                    known: true,
                    paused: Some(false),
                    pause_reason: None,
                    items: ids
                        .iter()
                        .enumerate()
                        .map(|(index, id)| QueueItemView {
                            input_id: (*id).to_owned(),
                            text: format!("queued {index}"),
                            position: Some(index as u32),
                            kind: Some("sendText".to_owned()),
                            dispatch_state: Some("queued".to_owned()),
                            has_attachments: false,
                        })
                        .collect(),
                    availability: QueueActionAvailability::default(),
                },
                execution_terminal: None,
                input_routing: mode.map(|mode| InputRoutingView {
                    mode: mode.to_owned(),
                    reason_code: None,
                }),
            }
        }

        fn choice(disposition: HeldQueueDisposition, ids: &[&str]) -> HeldQueueChoice {
            HeldQueueChoice {
                disposition,
                expected_queue_item_ids: ids.iter().map(|id| (*id).to_owned()).collect(),
            }
        }

        fn send_with(text: &str, held: Option<HeldQueueChoice>) -> ControlAction {
            ControlAction::Send {
                session_id: SESSION.to_owned(),
                generation: GEN,
                text: text.to_owned(),
                held_queue: held,
            }
        }

        fn payload(fake: &FakeBridge) -> Value {
            fake.envelope(0)["payload"].clone()
        }

        /// choice + 非空队列：保留旧队列并发送；官方两字段展平、CAS 原样。
        #[tokio::test]
        async fn choice_send_includes_expected_held_queue_ids() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let sessions = FakeSessions::new(view(Some("choice"), &["queue_a", "queue_b"]));
            let sender = sender(&fake, &store).with_stop(sessions.clone());

            let receipt = sender
                .execute(
                    &ctx("a-choice-keep"),
                    &target(),
                    &send_with(
                        "新的正文",
                        Some(choice(
                            HeldQueueDisposition::KeepQueueAndSend,
                            &["queue_a", "queue_b"],
                        )),
                    ),
                )
                .await
                .unwrap();

            assert_eq!(receipt.state, ActionState::Accepted);
            assert_eq!(sessions.calls(), 1, "写前只现读一次新鲜视图");
            assert_eq!(fake.frames().len(), 1, "恰一帧 sendText");
            let payload = payload(&fake);
            assert_eq!(payload["text"], "新的正文");
            assert_eq!(payload["heldQueueDisposition"], "keepQueueAndSend");
            assert_eq!(
                payload["expectedHeldQueueItemIds"],
                serde_json::json!(["queue_a", "queue_b"]),
                "完整 ID 列表与顺序原样：{payload}"
            );
            assert!(
                payload.get("requestedDelivery").is_none(),
                "空闲会话不得凭空加投递意向：{payload}"
            );
            assert!(
                fake.frames()
                    .iter()
                    .all(|frame| frame.method == AGENT_SEND_COMMAND_METHOD),
                "不得附带任何队列写命令"
            );
        }

        /// CAS 失配：拒绝（现有冻结码 invalid_action）、零帧、不重试、不写队列。
        #[tokio::test]
        async fn choice_send_cas_mismatch_is_stale_and_not_retried() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            // 官方队列已经变化（第二项被消费/重排）。
            let sessions = FakeSessions::new(view(Some("choice"), &["queue_b"]));
            let sender = sender(&fake, &store).with_stop(sessions.clone());

            let error = sender
                .execute(
                    &ctx("a-choice-stale"),
                    &target(),
                    &send_with(
                        "新的正文",
                        Some(choice(
                            HeldQueueDisposition::ClearQueueAndSend,
                            &["queue_a", "queue_b"],
                        )),
                    ),
                )
                .await
                .expect_err("过期 CAS 必须拒绝");

            assert!(error.is(codes::INVALID_ACTION), "{error:?}");
            assert_eq!(fake.frames().len(), 0, "失配必须零帧（不试错、不清队列）");
            assert_eq!(row_count(&store), 0, "拒绝不得占用 actionId");
            assert_eq!(sessions.calls(), 1);
            // 不自动重试：再次显式提交才会重读（这里只验证本端没有后台重放）。
            assert_eq!(fake.frames().len(), 0);
        }

        /// 顺序也是 CAS 的一部分（同一批 ID 换序同样拒绝）。
        #[tokio::test]
        async fn choice_send_order_mismatch_is_rejected() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let sessions = FakeSessions::new(view(Some("choice"), &["queue_a", "queue_b"]));
            let sender = sender(&fake, &store).with_stop(sessions);

            let error = sender
                .execute(
                    &ctx("a-choice-order"),
                    &target(),
                    &send_with(
                        "新的正文",
                        Some(choice(
                            HeldQueueDisposition::KeepQueueAndSend,
                            &["queue_b", "queue_a"],
                        )),
                    ),
                )
                .await
                .expect_err("顺序不符必须拒绝");
            assert!(error.is(codes::INVALID_ACTION));
            assert_eq!(fake.frames().len(), 0);
        }

        /// choice 但队列为空：不需要处置参数，正常发送且 payload 不带两字段。
        #[tokio::test]
        async fn choice_with_empty_queue_sends_normally() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let sessions = FakeSessions::new(view(Some("choice"), &[]));
            let sender = sender(&fake, &store).with_stop(sessions);

            let receipt = sender
                .execute(
                    &ctx("a-choice-empty"),
                    &target(),
                    &send_action("空队列发送"),
                )
                .await
                .unwrap();

            assert_eq!(receipt.state, ActionState::Accepted);
            let payload = payload(&fake);
            assert!(
                payload.get("heldQueueDisposition").is_none(),
                "空队列不得携带处置字段：{payload}"
            );
            assert!(payload.get("expectedHeldQueueItemIds").is_none());
        }

        /// choice + 非空队列但没带处置：拒绝（零帧），绝不默认清空/默认保留。
        #[tokio::test]
        async fn choice_requires_explicit_disposition() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let sessions = FakeSessions::new(view(Some("choice"), &["queue_a"]));
            let sender = sender(&fake, &store).with_stop(sessions);

            let error = sender
                .execute(&ctx("a-choice-missing"), &target(), &send_action("没选"))
                .await
                .expect_err("choice + 非空队列必须显式选择");
            assert!(error.is(codes::INVALID_ACTION));
            assert_eq!(fake.frames().len(), 0);
        }

        /// 带了处置但读不到新鲜状态：无法验 CAS → not_ready，零帧。
        #[tokio::test]
        async fn held_queue_without_fresh_view_is_not_ready() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let sender = sender(&fake, &store);

            let error = sender
                .execute(
                    &ctx("a-choice-unwired"),
                    &target(),
                    &send_with(
                        "新的正文",
                        Some(choice(HeldQueueDisposition::KeepQueueAndSend, &["queue_a"])),
                    ),
                )
                .await
                .expect_err("无法验 CAS 时不得盲发");
            assert!(error.is(codes::NOT_READY), "{error:?}");
            assert_eq!(fake.frames().len(), 0);
        }
    }

    // ============================================================
    // F2：发送 ACK 四元组（result.type/inputId/delivery）
    // ============================================================

    mod send_ack {
        use super::*;

        fn full(status: &str, input_id: &str, delivery: &str) -> Value {
            serde_json::json!({
                "status": status,
                "result": {
                    "type": "inputAccepted",
                    "inputId": input_id,
                    "delivery": delivery,
                },
            })
        }

        #[test]
        fn send_ack_requires_full_input_accepted() {
            for status in ["accepted", "duplicate"] {
                for (delivery, expected) in [
                    ("startNow", SendDelivery::StartNow),
                    ("queue", SendDelivery::Queue),
                    ("guide", SendDelivery::Guide),
                ] {
                    assert_eq!(
                        classify_send_ack(&full(status, "cmd-1", delivery), "cmd-1"),
                        (ActionState::Accepted, None, Some(expected)),
                        "{status}/{delivery} 完整四元组必须受理"
                    );
                }
            }

            // 缺 result / 错 type / 错 inputId / 错 delivery → unknown。
            let cases = [
                serde_json::json!({ "status": "accepted" }),
                serde_json::json!({
                    "status": "accepted",
                    "result": {"type": "queued", "inputId": "cmd-1", "delivery": "queue"},
                }),
                serde_json::json!({
                    "status": "accepted",
                    "result": {"type": "inputAccepted", "inputId": "cmd-other", "delivery": "queue"},
                }),
                serde_json::json!({
                    "status": "accepted",
                    "result": {"type": "inputAccepted", "inputId": "cmd-1", "delivery": "later"},
                }),
                serde_json::json!({
                    "status": "accepted",
                    "result": {"type": "inputAccepted", "inputId": "cmd-1"},
                }),
            ];
            for ack in cases {
                assert_eq!(
                    classify_send_ack(&ack, "cmd-1"),
                    (ActionState::Unknown, Some(codes::UNKNOWN.to_owned()), None),
                    "不完整 ACK 绝不当受理：{ack}"
                );
            }
        }

        #[test]
        fn send_ack_never_promotes_failure_states() {
            for status in ["rejected", "failed", "stale", "noop"] {
                let (state, _, delivery) =
                    classify_send_ack(&full(status, "cmd-1", "queue"), "cmd-1");
                assert_ne!(state, ActionState::Accepted, "{status} 不得认作受理");
                assert!(delivery.is_none());
            }
        }

        /// 集成：`dispatch_send` 必须走专用分类——status=accepted 但缺受理对象 → unknown。
        #[tokio::test]
        async fn bare_accepted_stays_unknown() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(serde_json::json!({ "status": "accepted" })));
            let sender = sender(&fake, &store);

            let receipt = sender
                .execute(&ctx("a-f2-unknown"), &target(), &send_action("草稿保留"))
                .await
                .unwrap();

            assert_eq!(receipt.state, ActionState::Unknown);
            assert_eq!(receipt.reason_code.as_deref(), Some(codes::UNKNOWN));
            assert_eq!(fake.frames().len(), 1, "仍恰一帧（写已发出，不重试）");
        }
    }

    #[test]
    fn prepared_send_freezes_signature_once() {
        let prepared = freeze_send_text("Phone", "hello", true).unwrap();
        assert_eq!(prepared.wire_text().matches("[mobile ").count(), 1);
        let restored = PreparedSend::from_stored(prepared.wire_text().to_owned()).unwrap();
        assert_eq!(restored.wire_text(), prepared.wire_text());
    }

    // ============================================================
    // T5：审批既有卡的安全应答（tests::permission）
    // ============================================================

    mod permission {
        use super::*;

        use serde_json::json;

        use crate::services::zcode_control::types::{
            CapabilityFlag, CapabilityView, PendingKind, PendingView, PermissionOptionView,
        };

        use super::answer::{db_dump, stored_state, FakePending};

        fn option(option_id: &str, label: &str, kind: &str) -> PermissionOptionView {
            PermissionOptionView {
                option_id: option_id.to_owned(),
                label: label.to_owned(),
                kind: kind.to_owned(),
            }
        }

        fn card(interaction_id: &str, options: Vec<PermissionOptionView>) -> PendingView {
            PendingView {
                interaction_id: interaction_id.to_owned(),
                kind: PendingKind::Permission,
                anchor_row_id: Some(41),
                tool_call_id: Some("call_synthetic_4101".to_owned()),
                created_at: Some(1_700_000_000_200),
                summary: Some("synthetic: write a scratch file".to_owned()),
                tool_name: Some("Write".to_owned()),
                schema_interaction: None,
                sensitive: false,
                auto_resolution: false,
                auto_resolution_state: None,
                questions: Vec::new(),
                options,
                detail: None,
                answerable: false,
                plan_approval: false,
                detail_truncated: false,
            }
        }

        fn once_card(interaction_id: &str) -> PendingView {
            card(
                interaction_id,
                vec![option("once-id-9", "Allow once", "allowOnce")],
            )
        }

        /// 带倒计时的权限卡（投影层对所有 kind 都会读 `autoResolution`）。
        fn auto_resolution_card(interaction_id: &str) -> PendingView {
            let mut auto = once_card(interaction_id);
            auto.auto_resolution = true;
            auto.auto_resolution_state = Some("visibleCountdown".to_owned());
            auto
        }

        fn permission_action(interaction_id: &str, option_id: &str) -> ControlAction {
            ControlAction::Permission {
                session_id: SESSION.to_owned(),
                generation: GEN,
                interaction_id: interaction_id.to_owned(),
                option_id: option_id.to_owned(),
            }
        }

        fn pending_with(card: PendingView) -> Arc<FakePending> {
            FakePending::new(target(), card)
        }

        /// 测试用开闸矩阵：只开 `approval_reply`（其余保持默认关闭）。
        fn enabled_approval() -> CapabilityView {
            CapabilityView {
                approval_reply: CapabilityFlag {
                    enabled: true,
                    reason_code: None,
                },
                ..CapabilityView::default()
            }
        }

        fn permission_sender(
            fake: &Arc<FakeBridge>,
            pending: &Arc<FakePending>,
            store: &DeviceStore,
        ) -> CommandSender {
            CommandSender::with_timeout(fake.clone(), store.clone(), Duration::from_millis(20))
                .with_pending(pending.clone())
                .with_capabilities(enabled_approval())
                .with_confirm_timeout(Duration::from_millis(40))
        }

        fn envelopes(fake: &FakeBridge) -> Vec<Value> {
            fake.frames()
                .into_iter()
                .map(|frame| frame.args[0].clone())
                .collect()
        }

        fn resolve_envelopes(fake: &FakeBridge) -> Vec<Value> {
            envelopes(fake)
                .into_iter()
                .filter(|envelope| envelope["type"] == json!("resolveInteraction"))
                .collect()
        }

        /// 宿主 optionId 是权威：kind 只做白名单，绝不把字面 kind 当 optionId。
        #[test]
        fn kind_is_authority_option_id_is_preserved() {
            let card_with_once_id_custom = card(
                "ix-1",
                vec![
                    option("once-id-9", "Allow once", "allowOnce"),
                    option("deny-id-7", "Deny", "deny"),
                ],
            );

            let allow = build_permission_answer(&card_with_once_id_custom, "once-id-9")
                .expect("allowOnce option is answerable");
            assert_eq!(allow["optionId"], json!("once-id-9"));
            assert_eq!(allow, json!({ "optionId": "once-id-9" }));

            let deny = build_permission_answer(&card_with_once_id_custom, "deny-id-7")
                .expect("deny option is answerable");
            assert_eq!(deny["optionId"], json!("deny-id-7"));

            // 字面 kind 不是本卡的 optionId：绝不硬编码/伪造。
            let fabricated = build_permission_answer(&card_with_once_id_custom, "allowOnce")
                .expect_err("kind literal must never be used as the wire optionId");
            assert!(fabricated.is(codes::FORBIDDEN_OPTION));
        }

        /// 常驻授权与 fullAccess 无论 kind 如何都绝不发出：零帧、零账本、零审计。
        #[tokio::test]
        async fn standing_or_full_access_never_sent() {
            for (option_id, kind) in [
                // fullAccess 特权项即使被标成 allowOnce 也必须拒绝。
                ("fullAccess", "allowOnce"),
                ("always-id", "allowAlways"),
                ("session-id", "allow_session"),
                ("project-id", "allow_project"),
                ("custom-id", "custom"),
                ("mystery-id", "whatever"),
            ] {
                let store = DeviceStore::memory();
                let fake = FakeBridge::new(Reply::Body(accepted_body()));
                let pending = pending_with(card(
                    "ix-1",
                    vec![option(option_id, "Standing grant", kind)],
                ));
                let sender = permission_sender(&fake, &pending, &store);

                let error = sender
                    .execute(
                        &ctx("a-1"),
                        &target(),
                        &permission_action("ix-1", option_id),
                    )
                    .await
                    .expect_err("standing/fullAccess grants are never sent");

                assert_eq!(
                    error.code, "forbidden_option",
                    "kind {kind} must be forbidden"
                );
                assert_eq!(fake.wire(), 0, "被策略拒绝不得写出任何帧");
                assert_eq!(row_count(&store), 0, "本地拒绝不得留下账本行");
                assert!(audits(&store).is_empty(), "本地拒绝不得写审计");
                assert!(!pending.consumed("ix-1"), "零 value 不得消费卡");
                assert!(!pending.inflight("ix-1"), "本地拒绝必须释放在途");
            }
        }

        /// 卡不存在/已撤：零审批帧，绝不复用另一张卡。
        #[tokio::test]
        async fn no_card_means_no_approval() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let pending = pending_with(once_card("ix-other"));
            let sender = permission_sender(&fake, &pending, &store);

            let error = sender
                .execute(
                    &ctx("a-1"),
                    &target(),
                    &permission_action("ix-missing", "once-id-9"),
                )
                .await
                .expect_err("missing card cannot be approved");

            assert_eq!(error.code, "stale_pending");
            assert_eq!(fake.wire(), 0);
            assert_eq!(row_count(&store), 0);
            assert!(audits(&store).is_empty());
        }

        /// 审批闸不因一次成功发送而被推断：默认矩阵关闭，关闭时零帧。
        #[tokio::test]
        async fn approval_gate_is_not_inferred_from_send() {
            let default_capabilities = CapabilityView::default();
            assert!(!default_capabilities.approval_reply.enabled);
            assert!(!default_capabilities.approval_reply_enabled());

            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let pending = pending_with(once_card("ix-1"));
            // 不调用 `with_capabilities`：默认矩阵 = 审批关闭。
            let sender =
                CommandSender::with_timeout(fake.clone(), store.clone(), Duration::from_millis(20))
                    .with_pending(pending.clone())
                    .with_confirm_timeout(Duration::from_millis(40));

            let sent = sender
                .execute(&ctx("a-send"), &target(), &send_action("hello"))
                .await
                .expect("普通发送不受审批闸影响");
            assert_eq!(sent.state, ActionState::Accepted);
            let frames_after_send = fake.wire();

            let error = sender
                .execute(
                    &ctx("a-perm"),
                    &target(),
                    &permission_action("ix-1", "once-id-9"),
                )
                .await
                .expect_err("approval_reply is closed by default");
            assert_eq!(error.code, "needs_evidence");
            assert_eq!(fake.wire(), frames_after_send, "关闭的审批闸必须零帧");
            assert_eq!(resolve_envelopes(&fake).len(), 0);
            assert!(!pending.inflight("ix-1"));
            assert_eq!(stored_state(&store, "a-perm"), None, "关闭路径零账本行");
        }

        /// 动态能力源：审批闸每次现算——打开放行、收回拒绝，不是装配时快照。
        #[tokio::test]
        async fn capability_source_flips_approval_gate_live() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let pending = pending_with(once_card("ix-1"));
            let open = Arc::new(AtomicBool::new(false));
            let flag = open.clone();
            let source: CapabilitySource = Arc::new(move || {
                if flag.load(Ordering::SeqCst) {
                    enabled_approval()
                } else {
                    CapabilityView::default()
                }
            });
            let sender =
                CommandSender::with_timeout(fake.clone(), store.clone(), Duration::from_millis(20))
                    .with_pending(pending.clone())
                    .with_capability_source(source)
                    .with_confirm_timeout(Duration::from_millis(40));

            // ① 全关：needs_evidence，零帧零行。
            let refused = sender
                .execute(
                    &ctx("dyn-closed-1"),
                    &target(),
                    &permission_action("ix-1", "once-id-9"),
                )
                .await
                .unwrap_err();
            assert!(refused.is(codes::NEEDS_EVIDENCE));
            assert_eq!(resolve_envelopes(&fake).len(), 0);
            assert_eq!(row_count(&store), 0);
            assert!(!pending.inflight("ix-1"));

            // ② 翻转打开：同一派发器立即放行，恰一帧 resolve。
            open.store(true, Ordering::SeqCst);
            let accepted = sender
                .execute(
                    &ctx("dyn-open"),
                    &target(),
                    &permission_action("ix-1", "once-id-9"),
                )
                .await
                .expect("动态 source 打开后审批闸必须放行");
            assert_eq!(accepted.state, ActionState::Accepted);
            assert_eq!(resolve_envelopes(&fake).len(), 1);

            // ③ 翻转回全关：新动作重新被拒，绝不因上次成功而保持开闸。
            open.store(false, Ordering::SeqCst);
            let refused = sender
                .execute(
                    &ctx("dyn-closed-2"),
                    &target(),
                    &permission_action("ix-1", "once-id-9"),
                )
                .await
                .unwrap_err();
            assert!(refused.is(codes::NEEDS_EVIDENCE));
            assert_eq!(resolve_envelopes(&fake).len(), 1, "收回后零新帧");
        }

        /// T8.2 证据许可只放宽能力闸：`fullAccess`/常驻选项与目标/代际守卫全部原样拒绝。
        #[cfg(all(feature = "zcode-bridge-evidence", debug_assertions))]
        #[tokio::test]
        async fn evidence_permit_does_not_bypass_full_access_or_target_guards() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let pending = pending_with(card(
                "ix-1",
                vec![option("fullAccess", "Full access", "fullAccess")],
            ));
            // 默认矩阵 = 审批关闭；许可由 Hub 消费后以 `permits` 传入本派发器。
            let sender =
                CommandSender::with_timeout(fake.clone(), store.clone(), Duration::from_millis(20))
                    .with_pending(pending.clone())
                    .with_confirm_timeout(Duration::from_millis(40));
            let permits = ["approval_reply"];

            // fullAccess 特权项：许可在场也必须 forbidden_option，零帧零行零审计。
            let error = sender
                .execute_with_permits(
                    &ctx("evidence-full"),
                    &target(),
                    &permission_action("ix-1", "fullAccess"),
                    &permits,
                )
                .await
                .expect_err("fullAccess 不因许可而放宽");
            assert!(error.is(codes::FORBIDDEN_OPTION), "{:?}", error.code);
            assert_eq!(resolve_envelopes(&fake).len(), 0);
            assert_eq!(row_count(&store), 0);
            assert!(audits(&store).is_empty());
            assert!(!pending.inflight("ix-1"), "本地拒绝必须释放在途");

            // 目标/代际守卫先于能力闸：旧代际动作即便带许可也 stale_generation。
            let stale = ControlAction::Permission {
                session_id: SESSION.to_owned(),
                generation: GEN + 1,
                interaction_id: "ix-1".to_owned(),
                option_id: "fullAccess".to_owned(),
            };
            let error = sender
                .execute_with_permits(&ctx("evidence-stale"), &target(), &stale, &permits)
                .await
                .unwrap_err();
            assert!(error.is(codes::STALE_GENERATION));

            // 他会话动作同样先被目标校验拒绝（invalid_action），许可不参与。
            let wrong_session = ControlAction::Permission {
                session_id: "sess_other".to_owned(),
                generation: GEN,
                interaction_id: "ix-1".to_owned(),
                option_id: "fullAccess".to_owned(),
            };
            let error = sender
                .execute_with_permits(&ctx("evidence-other"), &target(), &wrong_session, &permits)
                .await
                .unwrap_err();
            assert!(error.is(codes::INVALID_ACTION));

            // 许可只属于它自己的能力：别的能力名不得开审批闸。
            let error = sender
                .execute_with_permits(
                    &ctx("evidence-wrong-cap"),
                    &target(),
                    &permission_action("ix-1", "fullAccess"),
                    &["single_select"],
                )
                .await
                .unwrap_err();
            assert!(error.is(codes::NEEDS_EVIDENCE));
            assert_eq!(fake.wire(), 0, "所有拒绝路径零帧");
        }

        /// 开闸后：恰一帧 resolve；ACK 只算 accepted，宿主撤卡才升级 confirmed。
        #[tokio::test]
        async fn enabled_permission_reply_sends_one_resolve() {
            // ① ACK accepted 但宿主仍列卡：只报 accepted。
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let pending = pending_with(once_card("ix-1"));
            let sender = permission_sender(&fake, &pending, &store);
            let accepted = sender
                .execute(
                    &ctx("a-1"),
                    &target(),
                    &permission_action("ix-1", "once-id-9"),
                )
                .await
                .expect("enabled approval sends one resolve");
            assert_eq!(accepted.state, ActionState::Accepted);
            assert!(pending.consumed("ix-1"), "ACK 受理后本地必须消费");
            assert!(
                pending.host_has_pending(&target(), "ix-1"),
                "本地消费不得改动宿主集合"
            );
            assert_eq!(stored_state(&store, "a-1").as_deref(), Some("accepted"));

            let frames = resolve_envelopes(&fake);
            assert_eq!(frames.len(), 1, "恰一帧 resolveInteraction");
            let envelope = &frames[0];
            assert_eq!(envelope["type"], json!("resolveInteraction"));
            assert_eq!(envelope["payload"]["interactionId"], json!("ix-1"));
            assert_eq!(
                envelope["payload"]["answer"],
                json!({ "optionId": "once-id-9" }),
                "应答必须是宿主原值 optionId"
            );
            assert_eq!(envelope["clientId"], json!(PROTOCOL_CLIENT_ID));
            assert_eq!(envelope["sessionId"], json!(SESSION));
            assert_eq!(
                fake.observed_timeouts(),
                vec![Duration::from_millis(20)],
                "ACK 窗原样交给端口"
            );

            // ② ACK 后宿主撤卡（代数前进 + id 消失）才升级 confirmed。
            let store2 = DeviceStore::memory();
            let fake2 = FakeBridge::new(Reply::Body(accepted_body()));
            let pending2 = pending_with(once_card("ix-1"));
            pending2.clear_on_wait();
            let sender2 = permission_sender(&fake2, &pending2, &store2);
            let confirmed = sender2
                .execute(
                    &ctx("a-2"),
                    &target(),
                    &permission_action("ix-1", "once-id-9"),
                )
                .await
                .expect("enabled approval sends one resolve");
            assert_eq!(confirmed.state, ActionState::Confirmed);
            assert!(!pending2.host_has_pending(&target(), "ix-1"));
            assert_eq!(stored_state(&store2, "a-2").as_deref(), Some("confirmed"));
        }

        /// optionId 不在本卡：零帧（绝不按相似度猜或回退到别的选项）。
        #[tokio::test]
        async fn option_not_in_card_is_rejected() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let pending = pending_with(card(
                "ix-1",
                vec![option("custom-once", "Allow once", "allowOnce")],
            ));
            let sender = permission_sender(&fake, &pending, &store);

            let error = sender
                .execute(
                    &ctx("a-1"),
                    &target(),
                    &permission_action("ix-1", "once-id-9"),
                )
                .await
                .expect_err("option outside the card is never answerable");

            assert_eq!(error.code, "forbidden_option");
            assert_eq!(fake.wire(), 0);
            assert_eq!(row_count(&store), 0);
            assert!(audits(&store).is_empty());
            assert!(!pending.consumed("ix-1"));
            assert!(!pending.inflight("ix-1"));
        }

        /// autoResolution 卡（决策 §8.2：每个交互 run 先暂停计时）：必须先 snooze
        /// 恰一次，且已暂停（accepted/duplicate/noop 均由端口折叠为 Ok）后才 resolve。
        #[tokio::test]
        async fn auto_resolution_permission_snoozes_once_then_resolves() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let pending = pending_with(auto_resolution_card("ix-1"));
            let sender = permission_sender(&fake, &pending, &store);

            let receipt = sender
                .execute(
                    &ctx("a-1"),
                    &target(),
                    &permission_action("ix-1", "once-id-9"),
                )
                .await
                .expect("autoResolution permission replies must snooze first");

            assert_eq!(receipt.state, ActionState::Accepted);
            assert_eq!(
                pending.snooze_calls(),
                1,
                "autoResolution 在场恰一次 snooze"
            );
            assert_eq!(
                resolve_envelopes(&fake).len(),
                1,
                "snooze 证实后恰一帧 resolve"
            );
        }

        /// snooze 未证实（失败/宿主已撤卡）：零 resolve，绝不与倒计时竞速。
        #[tokio::test]
        async fn permission_snooze_unconfirmed_zero_resolve() {
            // ① snooze 失败（超窗/unknown）：回执保守 unknown，零 resolve、释放在途。
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let pending = pending_with(auto_resolution_card("ix-1"));
            pending.set_snooze_error(codes::UNKNOWN);
            let sender = permission_sender(&fake, &pending, &store);

            let receipt = sender
                .execute(
                    &ctx("a-1"),
                    &target(),
                    &permission_action("ix-1", "once-id-9"),
                )
                .await
                .unwrap();
            assert_eq!(receipt.state, ActionState::Unknown);
            assert_eq!(receipt.reason_code.as_deref(), Some(codes::UNKNOWN));
            assert_eq!(pending.snooze_calls(), 1, "snooze 恰一帧");
            assert_eq!(resolve_envelopes(&fake).len(), 0, "snooze 失败不得 resolve");
            assert!(!pending.inflight("ix-1"), "resolve 零写必须释放在途");

            // ② snooze 受理但宿主集合已无该卡：仍零 resolve。
            let store2 = DeviceStore::memory();
            let fake2 = FakeBridge::new(Reply::Body(accepted_body()));
            let pending2 = pending_with(auto_resolution_card("ix-1"));
            pending2.clear_host_card();
            let sender2 = permission_sender(&fake2, &pending2, &store2);
            let receipt2 = sender2
                .execute(
                    &ctx("a-2"),
                    &target(),
                    &permission_action("ix-1", "once-id-9"),
                )
                .await
                .unwrap();
            assert_eq!(receipt2.state, ActionState::Unknown);
            assert_eq!(receipt2.reason_code.as_deref(), Some(codes::STALE_PENDING));
            assert_eq!(pending2.snooze_calls(), 1);
            assert_eq!(resolve_envelopes(&fake2).len(), 0);
        }

        /// 宿主在 ACK 前撤卡且无 accepted：只能 unknown/stale，不消费。
        #[tokio::test]
        async fn host_withdraw_before_ack_is_unknown() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(json!({ "status": "noop" })));
            let pending = pending_with(once_card("ix-1"));
            // 宿主已撤卡（本地投影尚未跟上）。
            pending.clear_host_card();
            let sender = permission_sender(&fake, &pending, &store);

            let receipt = sender
                .execute(
                    &ctx("a-1"),
                    &target(),
                    &permission_action("ix-1", "once-id-9"),
                )
                .await
                .unwrap();
            assert_eq!(receipt.state, ActionState::Unknown);
            assert_eq!(receipt.reason_code.as_deref(), Some(codes::STALE_PENDING));
            assert_eq!(
                resolve_envelopes(&fake).len(),
                1,
                "帧已写出，只收口为 unknown"
            );
            assert!(!pending.consumed("ix-1"), "未受理不得本地消费");
        }

        /// resolve ACK rejected/noop 且卡仍在宿主集合：释放在途，换新 actionId 可重试。
        #[tokio::test]
        async fn rejected_or_noop_resolve_releases_inflight() {
            for (index, status) in ["rejected", "noop"].into_iter().enumerate() {
                let store = DeviceStore::memory();
                let fake = FakeBridge::new(Reply::Body(json!({ "status": status })));
                let pending = pending_with(once_card("ix-1"));
                let sender = permission_sender(&fake, &pending, &store);
                let first = sender
                    .execute(
                        &ctx(&format!("a-{index}-1")),
                        &target(),
                        &permission_action("ix-1", "once-id-9"),
                    )
                    .await
                    .unwrap();
                let expected = if status == "rejected" {
                    ActionState::Rejected
                } else {
                    ActionState::Noop
                };
                assert_eq!(first.state, expected, "{status} 如实分类");
                assert!(
                    !pending.inflight("ix-1"),
                    "{status} 可证明未生效必须释放在途"
                );
                assert_eq!(resolve_envelopes(&fake).len(), 1);

                // 宿主仍列卡：新 actionId 可重试，绝不自动重发。
                fake.set_reply(Reply::Body(accepted_body()));
                let retry = sender
                    .execute(
                        &ctx(&format!("a-{index}-2")),
                        &target(),
                        &permission_action("ix-1", "once-id-9"),
                    )
                    .await
                    .unwrap();
                assert_eq!(retry.state, ActionState::Accepted, "{status} 后可重试");
                assert_eq!(resolve_envelopes(&fake).len(), 2);
            }
        }

        /// 桥确证零写（绑定/编码拒绝）→ `send_failed` 且释放在途，用户可重试。
        #[tokio::test]
        async fn send_failed_resolve_releases_inflight() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Error(codes::STALE_GENERATION));
            let pending = pending_with(once_card("ix-1"));
            let sender = permission_sender(&fake, &pending, &store);

            let failed = sender
                .execute(
                    &ctx("a-1"),
                    &target(),
                    &permission_action("ix-1", "once-id-9"),
                )
                .await
                .unwrap();
            assert_eq!(failed.state, ActionState::SendFailed);
            assert_eq!(failed.reason_code.as_deref(), Some(codes::STALE_GENERATION));
            assert!(!pending.inflight("ix-1"), "确证零写必须释放在途");

            fake.set_reply(Reply::Body(accepted_body()));
            let retry = sender
                .execute(
                    &ctx("a-2"),
                    &target(),
                    &permission_action("ix-1", "once-id-9"),
                )
                .await
                .unwrap();
            assert_eq!(retry.state, ActionState::Accepted);
            assert_eq!(resolve_envelopes(&fake).len(), 2, "恰一帧/次，无自动重发");
        }

        /// 闸开启但未装配 pending 端口：`not_ready` 且零帧零行零审计。
        #[tokio::test]
        async fn gate_open_without_pending_port_is_not_ready_zero_frames() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let sender =
                CommandSender::with_timeout(fake.clone(), store.clone(), Duration::from_millis(20))
                    .with_capabilities(enabled_approval());

            let error = sender
                .execute(
                    &ctx("a-1"),
                    &target(),
                    &permission_action("ix-1", "once-id-9"),
                )
                .await
                .expect_err("no pending port can prove the card exists");
            assert_eq!(error.code, "not_ready");
            assert_eq!(fake.wire(), 0);
            assert_eq!(row_count(&store), 0);
            assert!(audits(&store).is_empty());
        }

        /// 闸收回后重放已存储的动作：仍回既有回执（同 actionId 幂等优先于闸的
        /// 开启状态）；只有**新**动作在闸关闭时才 `needs_evidence`。
        #[tokio::test]
        async fn gate_closed_replay_returns_stored_receipt() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let pending = pending_with(once_card("ix-1"));
            let action = permission_action("ix-1", "once-id-9");
            let open = permission_sender(&fake, &pending, &store);
            let first = open
                .execute(&ctx("a-1"), &target(), &action)
                .await
                .expect("enabled approval");
            assert_eq!(first.state, ActionState::Accepted);

            let frames_after_first = fake.wire();
            let rows_after_first = row_count(&store);
            // 闸收回后的派发器：同一持久库、同一 pending 端口，不调用 with_capabilities。
            let closed =
                CommandSender::with_timeout(fake.clone(), store.clone(), Duration::from_millis(20))
                    .with_pending(pending.clone());
            let replay = closed
                .execute(&ctx("a-1"), &target(), &action)
                .await
                .expect("stored receipt must be replayed even with the gate closed");
            assert_eq!(replay, first, "同 actionId 同载荷必须回既有回执");
            assert_eq!(fake.wire(), frames_after_first, "重放零新帧");
            assert_eq!(row_count(&store), rows_after_first, "重放零新行");

            // 新 actionId 仍被闸拦下：零帧零行。
            let blocked = closed
                .execute(
                    &ctx("a-2"),
                    &target(),
                    &permission_action("ix-1", "once-id-9"),
                )
                .await
                .expect_err("new actions stay closed");
            assert_eq!(blocked.code, "needs_evidence");
            assert_eq!(fake.wire(), frames_after_first, "关闭闸零新帧");
            assert_eq!(row_count(&store), rows_after_first, "关闭闸零新行");
        }

        /// 已消费/已撤的旧卡：零新帧，绝不复用另一个 actionId 重发。
        #[tokio::test]
        async fn stale_permission_card_is_zero_frames() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let pending = pending_with(once_card("ix-1"));
            let sender = permission_sender(&fake, &pending, &store);

            let first = sender
                .execute(
                    &ctx("a-1"),
                    &target(),
                    &permission_action("ix-1", "once-id-9"),
                )
                .await
                .expect("first approval");
            assert_eq!(first.state, ActionState::Accepted);
            assert_eq!(resolve_envelopes(&fake).len(), 1);

            // 同一张卡第二次提交（新 actionId）：本地已消费 → stale，零新帧。
            let reused = sender
                .execute(
                    &ctx("a-2"),
                    &target(),
                    &permission_action("ix-1", "once-id-9"),
                )
                .await
                .expect_err("consumed card cannot be answered twice");
            assert_eq!(reused.code, "stale_pending");
            assert_eq!(resolve_envelopes(&fake).len(), 1);

            // 宿主帧撤卡后同样零帧、不复活。
            pending.host_frame_without_card();
            let removed = sender
                .execute(
                    &ctx("a-3"),
                    &target(),
                    &permission_action("ix-1", "once-id-9"),
                )
                .await
                .expect_err("host-removed card is not resurrected");
            assert_eq!(removed.code, "stale_pending");
            assert_eq!(resolve_envelopes(&fake).len(), 1);
        }

        /// 同 actionId 同载荷重放：只回既有回执，零第二帧；换选项即冲突。
        #[tokio::test]
        async fn duplicate_permission_reply_idempotent() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let pending = pending_with(once_card("ix-1"));
            let sender = permission_sender(&fake, &pending, &store);
            let action = permission_action("ix-1", "once-id-9");

            let first = sender
                .execute(&ctx("a-1"), &target(), &action)
                .await
                .expect("first approval");
            let second = sender
                .execute(&ctx("a-1"), &target(), &action)
                .await
                .expect("duplicate actionId replays the receipt");
            assert_eq!(second, first, "同 actionId 同载荷返回既有回执");
            assert_eq!(resolve_envelopes(&fake).len(), 1, "重放零第二帧");
            assert_eq!(row_count(&store), 1);

            // 同 actionId 换 optionId：载荷冲突，零第二帧。
            let conflict = sender
                .execute(
                    &ctx("a-1"),
                    &target(),
                    &permission_action("ix-1", "deny-id-7"),
                )
                .await
                .expect_err("same actionId with a different option is a conflict");
            assert_eq!(conflict.code, "action_payload_conflict");
            assert_eq!(resolve_envelopes(&fake).len(), 1);
        }

        /// 审批永不合成 sendText / 改会话权限模式；账本只留指纹与计数。
        #[tokio::test]
        async fn permission_never_sends_send_text_or_changes_mode() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let pending = pending_with(once_card("ix-1"));
            let sender = permission_sender(&fake, &pending, &store);

            let receipt = sender
                .execute(
                    &ctx("a-1"),
                    &target(),
                    &permission_action("ix-1", "once-id-9"),
                )
                .await
                .expect("one approval resolve");
            assert_eq!(receipt.state, ActionState::Accepted);

            let frames = envelopes(&fake);
            assert_eq!(frames.len(), 1, "一次审批只允许一帧");
            assert_eq!(frames[0]["type"], json!("resolveInteraction"));
            let payload = frames[0]["payload"].as_object().expect("payload object");
            let mut payload_keys: Vec<&str> = payload.keys().map(String::as_str).collect();
            payload_keys.sort_unstable();
            assert_eq!(payload_keys, vec!["answer", "interactionId"]);
            let answer = payload["answer"].as_object().expect("answer object");
            let mut answer_keys: Vec<&str> = answer.keys().map(String::as_str).collect();
            answer_keys.sort_unstable();
            assert_eq!(answer_keys, vec!["optionId"], "绝不附 freeText/模式字段");

            let wire = serde_json::to_string(&frames).expect("serialize frames");
            for forbidden in ["sendText", "\"mode\"", "permissionMode", "fullAccess"] {
                assert!(
                    !wire.contains(forbidden),
                    "审批帧不得携带 {forbidden}: {wire}"
                );
            }
            assert!(frames[0].get("mode").is_none());

            // 审计/账本只记 kind+计数，不摘选项原值/标签。
            assert_eq!(stored_state(&store, "a-1").as_deref(), Some("accepted"));
            let summary: String = store.with(|conn| {
                conn.query_row(
                    "SELECT summary FROM zcode_actions WHERE action_id = 'a-1'",
                    [],
                    |row| row.get(0),
                )
                .unwrap()
            });
            assert_eq!(summary, "permission options=1");
            let audit_rows = audits(&store);
            assert!(
                !audit_rows.is_empty(),
                "审批必须真的写过审计（空表上的 all() 是空洞的真）"
            );
            assert!(
                audit_rows
                    .iter()
                    .all(|row| row.summary == "permission options=1"),
                "审计摘要只含类别与选项数"
            );
            let dump = db_dump(&store);
            for forbidden in ["once-id-9", "Allow once"] {
                assert!(
                    !dump.contains(forbidden),
                    "选项原值/标签不得落库: {forbidden}"
                );
            }
        }
    }

    // ============================================================
    // T6 Slice B：同账号模型/思考档位切换（tests::selection）
    // ============================================================

    mod selection {
        use super::*;

        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        use serde_json::json;

        use crate::services::zcode_control::selection::SWITCH_MODEL_CONFIG_TYPE;
        use crate::services::zcode_control::types::{
            ActiveWork, CapabilityFlag, CapabilityView, ControlView, ModelChoice, ProviderChoice,
            QueueView, SelectionView, SessionView,
        };

        use super::answer::stored_state;

        const PROVIDER: &str = "acct-current";
        const REVISION: u64 = 7;
        const WAIT_WINDOW: Duration = Duration::from_millis(20);

        /// 一次 `wait_selection` 观测（provider, model, thought, baseline, timeout）。
        type WaitCall = (String, String, String, u64, Duration);

        fn choice(model_id: &str, levels: &[&str]) -> ModelChoice {
            ModelChoice {
                model_id: model_id.to_owned(),
                thought_levels: levels.iter().map(|level| (*level).to_owned()).collect(),
            }
        }

        fn selection(
            model: &str,
            thought: Option<&str>,
            models: Vec<ModelChoice>,
        ) -> SelectionView {
            SelectionView {
                provider: PROVIDER.to_owned(),
                model: model.to_owned(),
                thought: thought.map(str::to_owned),
                models,
                providers: Vec::new(),
                mode: None,
            }
        }

        /// 当前 provider 目录：model-a 支持 low/high，model-b 支持 low。
        fn catalog() -> SelectionView {
            selection(
                "model-a",
                Some("low"),
                vec![
                    choice("model-a", &["low", "high"]),
                    choice("model-b", &["low"]),
                ],
            )
        }

        fn view(revision: Option<u64>, selection: SelectionView) -> SessionView {
            SessionView {
                session_id: SESSION.to_owned(),
                generation: GEN,
                revision,
                ready: true,
                pending: Vec::new(),
                control: Some(ControlView {
                    active_works: Vec::new(),
                }),
                selection: Some(selection),
                capabilities: CapabilityView::default(),
                queue: QueueView::default(),
                execution_terminal: None,
                input_routing: None,
            }
        }

        fn selection_action(model: &str, thought: &str) -> ControlAction {
            ControlAction::Selection {
                session_id: SESSION.to_owned(),
                generation: GEN,
                provider: None,
                model: model.to_owned(),
                thought: thought.to_owned(),
                confirm_unknown_provider: false,
            }
        }

        fn provider_catalog() -> SelectionView {
            SelectionView {
                provider: PROVIDER.to_owned(),
                model: "model-a".to_owned(),
                thought: Some("low".to_owned()),
                models: vec![choice("model-a", &["low", "high"])],
                mode: None,
                providers: vec![
                    ProviderChoice {
                        provider_id: PROVIDER.to_owned(),
                        label: "A".to_owned(),
                        models: vec![choice("model-a", &["low", "high"])],
                        available: true,
                        availability_known: true,
                        reason_code: None,
                    },
                    ProviderChoice {
                        provider_id: "provider-b".to_owned(),
                        label: "B".to_owned(),
                        models: vec![choice("model-b", &["low"])],
                        available: true,
                        availability_known: true,
                        reason_code: None,
                    },
                ],
            }
        }

        /// provider-b 缺 available 字段：目录可见但可用性未知（需显式确认）。
        fn unknown_provider_catalog() -> SelectionView {
            let mut catalog = provider_catalog();
            let provider_b = catalog
                .providers
                .iter_mut()
                .find(|provider| provider.provider_id == "provider-b")
                .expect("provider-b");
            provider_b.available = false;
            provider_b.availability_known = false;
            catalog
        }

        /// 选择端口 fake：脚本化的（视图, 目录）+ 脚本化的新鲜确认结果。
        struct FakeSelection {
            view: Mutex<SessionView>,
            selection: Mutex<SelectionView>,
            load_calls: AtomicUsize,
            wait_result: AtomicBool,
            wait_calls: Mutex<Vec<WaitCall>>,
        }

        impl FakeSelection {
            fn new(view: SessionView, selection: SelectionView) -> Arc<Self> {
                Arc::new(Self {
                    view: Mutex::new(view),
                    selection: Mutex::new(selection),
                    load_calls: AtomicUsize::new(0),
                    wait_result: AtomicBool::new(false),
                    wait_calls: Mutex::new(Vec::new()),
                })
            }

            fn set_wait_result(&self, result: bool) {
                self.wait_result.store(result, Ordering::SeqCst);
            }

            /// 模拟宿主已生效：revision 前进、当前 provider/model/thought 变为目标值。
            fn set_state(&self, view: SessionView, selection: SelectionView) {
                *self.view.lock().unwrap() = view;
                *self.selection.lock().unwrap() = selection;
            }

            fn load_calls(&self) -> usize {
                self.load_calls.load(Ordering::SeqCst)
            }

            fn wait_calls(&self) -> Vec<WaitCall> {
                self.wait_calls.lock().unwrap().clone()
            }
        }

        impl SelectionPort for FakeSelection {
            fn load<'a>(
                &'a self,
                _target: &'a BoundTarget,
            ) -> BoxFuture<'a, ZResult<(SessionView, SelectionView)>> {
                Box::pin(async move {
                    self.load_calls.fetch_add(1, Ordering::SeqCst);
                    Ok((
                        self.view.lock().unwrap().clone(),
                        self.selection.lock().unwrap().clone(),
                    ))
                })
            }

            fn wait_selection<'a>(
                &'a self,
                _target: &'a BoundTarget,
                provider: &'a str,
                model: &'a str,
                thought: &'a str,
                baseline_revision: u64,
                timeout: Duration,
            ) -> BoxFuture<'a, bool> {
                Box::pin(async move {
                    self.wait_calls.lock().unwrap().push((
                        provider.to_owned(),
                        model.to_owned(),
                        thought.to_owned(),
                        baseline_revision,
                        timeout,
                    ));
                    self.wait_result.load(Ordering::SeqCst)
                })
            }
        }

        fn open_capabilities() -> CapabilityView {
            CapabilityView {
                model: CapabilityFlag {
                    enabled: true,
                    reason_code: None,
                },
                thought_level: CapabilityFlag {
                    enabled: true,
                    reason_code: None,
                },
                ..CapabilityView::default()
            }
        }

        fn selection_sender(
            fake: &Arc<FakeBridge>,
            port: &Arc<FakeSelection>,
            store: &DeviceStore,
        ) -> CommandSender {
            sender(fake, store)
                .with_capabilities(open_capabilities())
                .with_selection(port.clone())
                .with_selection_confirm_timeout(WAIT_WINDOW)
        }

        fn switch_frames(fake: &FakeBridge) -> Vec<Value> {
            fake.frames()
                .into_iter()
                .filter_map(|frame| {
                    let envelope = frame.args.first()?.clone();
                    (envelope.get("type").and_then(Value::as_str) == Some(SWITCH_MODEL_CONFIG_TYPE))
                        .then_some(envelope)
                })
                .collect()
        }

        fn stored_reason(store: &DeviceStore, action_id: &str) -> Option<String> {
            store.with(|conn| {
                conn.query_row(
                    "SELECT reason_code FROM zcode_actions WHERE action_id = ?1",
                    [action_id],
                    |row| row.get(0),
                )
                .ok()
            })
        }

        /// CAS 只带 baseRevision、provider 只取自视图、绝不恢复原 thought。
        #[tokio::test]
        async fn selection_uses_cas_and_never_restores() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let port = FakeSelection::new(view(Some(REVISION), catalog()), catalog());
            port.set_wait_result(true);
            let sender = selection_sender(&fake, &port, &store);

            let receipt = sender
                .execute(&ctx("a-1"), &target(), &selection_action("model-a", "high"))
                .await
                .unwrap();

            assert_eq!(receipt.state, ActionState::Confirmed);
            let frames = switch_frames(&fake);
            assert_eq!(frames.len(), 1, "恰一帧：绝不回带恢复原值的写帧");
            let envelope = &frames[0];
            assert_eq!(envelope.get("baseRevision"), Some(&Value::from(REVISION)));
            assert!(envelope.get("baseLogEpoch").is_none());
            assert_eq!(envelope["payload"]["provider"], Value::from(PROVIDER));
            assert_eq!(envelope["payload"]["model"], Value::from("model-a"));
            assert_eq!(envelope["payload"]["thought"], Value::from("high"));
            assert!(
                frames
                    .iter()
                    .all(|frame| frame["payload"]["thought"].as_str() != Some("low")),
                "产品保留用户选择：任何帧都不得把原 thought 写回"
            );
            // 确认基线 = 写前视图 revision，等待目标 = 精确三项。
            assert_eq!(
                port.wait_calls(),
                vec![(
                    PROVIDER.to_owned(),
                    "model-a".to_owned(),
                    "high".to_owned(),
                    REVISION,
                    WAIT_WINDOW
                )]
            );
        }

        /// 陈旧 CAS：not_ready（刷新提示），零重发、零确认观察，同 id 重放也只回既有回执。
        #[tokio::test]
        async fn stale_cas_is_not_retried() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(json!({
                "status": "stale",
                "reasonCode": "proto.staleRevision",
            })));
            let port = FakeSelection::new(view(Some(REVISION), catalog()), catalog());
            let sender = selection_sender(&fake, &port, &store);
            let action = selection_action("model-a", "high");

            let error = sender
                .execute(&ctx("a-1"), &target(), &action)
                .await
                .unwrap_err();
            assert!(error.is(codes::NOT_READY), "陈旧 CAS 只提示刷新");
            assert_eq!(switch_frames(&fake).len(), 1, "绝不自动换新 revision 重发");
            assert!(port.wait_calls().is_empty(), "陈旧 CAS 不得进入确认观察");
            assert_eq!(stored_state(&store, "a-1").as_deref(), Some("rejected"));
            // 账本原因与返回码同源：rejected 终态的解释是「刷新后重试」。
            assert_eq!(
                stored_reason(&store, "a-1").as_deref(),
                Some(codes::NOT_READY),
                "落账原因必须与返回的 not_ready 一致"
            );

            // 同 actionId 重放：只回既有回执（state/reason 与落账一致），零新帧、零等待。
            let replay = sender
                .execute(&ctx("a-1"), &target(), &action)
                .await
                .unwrap();
            assert_eq!(replay.state, ActionState::Rejected);
            assert_eq!(replay.reason_code.as_deref(), Some(codes::NOT_READY));
            assert_eq!(switch_frames(&fake).len(), 1);
            assert!(port.wait_calls().is_empty());
        }

        /// ACK 只算 accepted；只有新鲜且精确相等才 confirmed。
        #[tokio::test]
        async fn ack_only_is_accepted_fresh_selection_is_confirmed() {
            // 窗内没有新鲜目标 → accepted。
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let port = FakeSelection::new(view(Some(REVISION), catalog()), catalog());
            let sender = selection_sender(&fake, &port, &store);
            let receipt = sender
                .execute(&ctx("a-1"), &target(), &selection_action("model-a", "high"))
                .await
                .unwrap();
            assert_eq!(receipt.state, ActionState::Accepted);
            assert_eq!(stored_state(&store, "a-1").as_deref(), Some("accepted"));
            assert_eq!(port.wait_calls().len(), 1);

            // 新鲜 revision + 三项精确相等 → confirmed。
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let port = FakeSelection::new(view(Some(REVISION), catalog()), catalog());
            port.set_wait_result(true);
            let sender = selection_sender(&fake, &port, &store);
            let receipt = sender
                .execute(&ctx("a-1"), &target(), &selection_action("model-a", "high"))
                .await
                .unwrap();
            assert_eq!(receipt.state, ActionState::Confirmed);
            assert!(receipt.reason_code.is_none());
            assert_eq!(stored_state(&store, "a-1").as_deref(), Some("confirmed"));
        }

        /// 默认能力矩阵关闭：needs_evidence、零帧零行、连目录都不读。
        #[tokio::test]
        async fn selection_gate_default_closed_zero_frames() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let port = FakeSelection::new(view(Some(REVISION), catalog()), catalog());
            let closed = sender(&fake, &store).with_selection(port.clone());

            let error = closed
                .execute(&ctx("a-1"), &target(), &selection_action("model-a", "high"))
                .await
                .unwrap_err();

            assert!(error.is(codes::NEEDS_EVIDENCE));
            assert_eq!(fake.wire(), 0);
            assert_eq!(port.load_calls(), 0);
            assert_eq!(row_count(&store), 0);
            assert!(audits(&store).is_empty());

            // 只开 model、thought_level 仍关：同样拒绝（两闸同时开启才放行）。
            let half = CapabilityView {
                model: CapabilityFlag {
                    enabled: true,
                    reason_code: None,
                },
                ..CapabilityView::default()
            };
            let sender = sender(&fake, &store)
                .with_capabilities(half)
                .with_selection(port.clone());
            let error = sender
                .execute(&ctx("a-2"), &target(), &selection_action("model-a", "high"))
                .await
                .unwrap_err();
            assert!(error.is(codes::NEEDS_EVIDENCE));
            assert_eq!(fake.wire(), 0);
            assert_eq!(row_count(&store), 0);
        }

        /// 跨 provider 模型与空档位列表：构造器拒绝，零帧零行（预留之前）。
        #[tokio::test]
        async fn selection_rejects_cross_provider_or_empty_levels() {
            // 视图只含当前 provider 目录：另一 provider 的模型名不可见。
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let port = FakeSelection::new(view(Some(REVISION), catalog()), catalog());
            let sender = selection_sender(&fake, &port, &store);
            let error = sender
                .execute(
                    &ctx("a-1"),
                    &target(),
                    &selection_action("model-other-account", "low"),
                )
                .await
                .unwrap_err();
            assert!(error.is(codes::INVALID_ACTION));
            assert_eq!(fake.wire(), 0);
            assert_eq!(row_count(&store), 0);
            assert!(audits(&store).is_empty());

            // 空档位列表 = 宿主未宣告：任何 thought 都拒绝。
            let empty = selection("model-a", None, vec![choice("model-a", &[])]);
            let port = FakeSelection::new(view(Some(REVISION), empty.clone()), empty);
            let sender = selection_sender(&fake, &port, &store);
            let error = sender
                .execute(&ctx("a-2"), &target(), &selection_action("model-a", "low"))
                .await
                .unwrap_err();
            assert!(error.is(codes::INVALID_ACTION));
            assert_eq!(fake.wire(), 0);
            assert_eq!(row_count(&store), 0);

            // 正对照：同一目录里的合法目标仍可构造并写出（拒绝不是因为整体失效）。
            let port = FakeSelection::new(view(Some(REVISION), catalog()), catalog());
            let sender = selection_sender(&fake, &port, &store);
            let accepted = sender
                .execute(&ctx("a-3"), &target(), &selection_action("model-a", "low"))
                .await
                .unwrap();
            assert_eq!(accepted.state, ActionState::Accepted);
            assert_eq!(fake.wire(), 1);
        }

        /// 恰一帧官方 switchModelConfig：channel/method/信封/窗口都与探针一致。
        #[tokio::test]
        async fn selection_sends_one_switch_command() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let port = FakeSelection::new(view(Some(REVISION), catalog()), catalog());
            let sender = selection_sender(&fake, &port, &store);

            sender
                .execute(&ctx("a-1"), &target(), &selection_action("model-a", "high"))
                .await
                .unwrap();

            let frames = fake.frames();
            assert_eq!(frames.len(), 1, "全生命周期只允许一个命令信封");
            assert_eq!(frames[0].channel, AGENT_CHANNEL);
            assert_eq!(frames[0].method, AGENT_SEND_COMMAND_METHOD);
            assert_eq!(frames[0].args.len(), 1);
            let envelope = &frames[0].args[0];
            assert_eq!(
                envelope.get("type").and_then(Value::as_str),
                Some(SWITCH_MODEL_CONFIG_TYPE)
            );
            assert_eq!(
                envelope["payload"],
                json!({ "provider": PROVIDER, "model": "model-a", "thought": "high" })
            );
            assert_eq!(envelope.get("baseRevision"), Some(&Value::from(REVISION)));
            assert!(envelope.get("baseLogEpoch").is_none());
            assert_eq!(envelope["clientId"], Value::from(PROTOCOL_CLIENT_ID));
            assert_eq!(envelope["sessionId"], Value::from(SESSION));
            assert!(envelope["commandId"]
                .as_str()
                .is_some_and(|id| !id.is_empty()));
            assert!(envelope["issuedAt"].as_u64().is_some());
            // 20s ACK 窗原样交给端口。
            assert_eq!(fake.observed_timeouts(), vec![Duration::from_millis(20)]);
            assert_eq!(fake.wire(), 1, "绝无 sendText/恢复帧");
        }

        /// 同 actionId 同载荷：只回既有回执，零第二帧；换载荷 → 载荷冲突。
        #[tokio::test]
        async fn selection_reuses_action_id_idempotently() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let port = FakeSelection::new(view(Some(REVISION), catalog()), catalog());
            port.set_wait_result(true);
            let sender = selection_sender(&fake, &port, &store);
            let action = selection_action("model-a", "high");

            let first = sender
                .execute(&ctx("a-1"), &target(), &action)
                .await
                .unwrap();
            let second = sender
                .execute(&ctx("a-1"), &target(), &action)
                .await
                .unwrap();

            assert_eq!(first.state, ActionState::Confirmed);
            assert_eq!(second.state, ActionState::Confirmed);
            assert_eq!(switch_frames(&fake).len(), 1, "重放不得产生第二帧");
            assert_eq!(port.wait_calls().len(), 1, "重放不得再次等待确认");
            assert_eq!(row_count(&store), 1);

            // 同 id 换 thought：载荷冲突（身份 = 会话 + 代际 + model/thought）。
            let conflict = sender
                .execute(&ctx("a-1"), &target(), &selection_action("model-a", "low"))
                .await
                .unwrap_err();
            assert_eq!(conflict.code, codes::ACTION_PAYLOAD_CONFLICT);
            assert_eq!(switch_frames(&fake).len(), 1);
            assert_eq!(row_count(&store), 1);
        }

        /// C08：同文案的两次成功各有且只有一次有效回读。不能以「两个不同 actionId」
        /// 代替回读次数验证：每次动作恰好一次 `wait_selection`，且都带写前 baseline
        /// revision；同 actionId 重放走账本，不新增第三次回读。
        #[tokio::test]
        async fn c08_two_success_actions_each_read_back_once() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let port = FakeSelection::new(view(Some(REVISION), catalog()), catalog());
            port.set_wait_result(true);
            let sender = selection_sender(&fake, &port, &store);
            let action = selection_action("model-a", "high");

            let first = sender
                .execute(&ctx("c08-1"), &target(), &action)
                .await
                .unwrap();
            assert_eq!(first.state, ActionState::Confirmed);
            assert_eq!(port.wait_calls().len(), 1, "第一次成功恰好一次回读");
            assert_eq!(switch_frames(&fake).len(), 1);

            let second = sender
                .execute(&ctx("c08-2"), &target(), &action)
                .await
                .unwrap();
            assert_eq!(second.state, ActionState::Confirmed);
            assert_eq!(switch_frames(&fake).len(), 2, "两个动作各恰一帧");
            let waits = port.wait_calls();
            assert_eq!(
                waits.len(),
                2,
                "同文案两次成功必须各有且只有一次有效回读，不得出现第三次"
            );
            for wait in &waits {
                assert_eq!(wait.0, PROVIDER, "回读必须带目标 provider");
                assert_eq!(wait.1, "model-a", "回读必须带目标 model");
                assert_eq!(wait.2, "high", "回读必须带目标 thought");
                assert_eq!(wait.3, REVISION, "回读必须带动作写前的 baseline revision");
                assert_eq!(wait.4, WAIT_WINDOW, "确认窗口必须原样交给端口");
            }

            // 同 actionId 同载荷重放：命中账本，零新帧、零新回读（不出现第三次）。
            let replay = sender
                .execute(&ctx("c08-1"), &target(), &action)
                .await
                .unwrap();
            assert_eq!(replay, first, "重放必须回既有 confirmed 回执");
            assert_eq!(switch_frames(&fake).len(), 2, "重放不得产生新帧");
            assert_eq!(port.wait_calls().len(), 2, "重放不得新增第三次有效回读");
        }

        /// 切换已生效（revision 前进）后，同 actionId 同载荷重试必须回既有回执：
        /// 零新帧、零新目录读取、零第二次等待；当前闸/端口新鲜度不再参与。
        #[tokio::test]
        async fn same_action_id_retry_after_revision_advance_returns_receipt() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let port = FakeSelection::new(view(Some(REVISION), catalog()), catalog());
            port.set_wait_result(true);
            let open = selection_sender(&fake, &port, &store);
            let action = selection_action("model-a", "high");

            let first = open.execute(&ctx("a-1"), &target(), &action).await.unwrap();
            assert_eq!(first.state, ActionState::Confirmed);
            assert_eq!(switch_frames(&fake).len(), 1);
            assert_eq!(port.load_calls(), 1);

            // 宿主已生效：revision 前进，当前值已是目标。
            let applied = selection(
                "model-a",
                Some("high"),
                vec![
                    choice("model-a", &["low", "high"]),
                    choice("model-b", &["low"]),
                ],
            );
            port.set_state(view(Some(REVISION + 1), applied.clone()), applied.clone());

            // 同 actionId 同载荷重放：命中账本，不得重新构造（baseRevision 已变）。
            let replay = open.execute(&ctx("a-1"), &target(), &action).await.unwrap();
            assert_eq!(replay, first, "重放必须回既有回执（confirmed）");
            assert_eq!(switch_frames(&fake).len(), 1, "重放不得产生第二帧");
            assert_eq!(port.load_calls(), 1, "重放不得再次读取目录");
            assert_eq!(port.wait_calls().len(), 1, "重放不得再次等待确认");
            assert_eq!(row_count(&store), 1);

            // 端口视图暂不可用（not ready）：重放仍须回既有回执，不得报 not_ready。
            let mut not_ready = view(Some(REVISION + 2), applied.clone());
            not_ready.ready = false;
            port.set_state(not_ready, applied.clone());
            let replay = open.execute(&ctx("a-1"), &target(), &action).await.unwrap();
            assert_eq!(replay, first, "视图 not_ready 不得吞掉既有回执");
            assert_eq!(switch_frames(&fake).len(), 1);
            assert_eq!(port.load_calls(), 1);

            // 能力闸收回且端口未装配：只读查询先行，仍回既有回执。
            let closed = sender(&fake, &store);
            let replay = closed
                .execute(&ctx("a-1"), &target(), &action)
                .await
                .unwrap();
            assert_eq!(replay, first, "闸收回不得把「做过」误报成「没做过」");
            assert_eq!(switch_frames(&fake).len(), 1);
            assert_eq!(row_count(&store), 1);
        }

        /// 运行态未知（control=None）或有前台回合：Selection 零帧拒绝。
        #[tokio::test]
        async fn selection_requires_confirmed_idle_control() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let mut no_control = view(Some(REVISION), catalog());
            no_control.control = None;
            let port = FakeSelection::new(no_control, catalog());
            let sender = selection_sender(&fake, &port, &store);
            let err = sender
                .execute(
                    &ctx("s-unknown"),
                    &target(),
                    &selection_action("model-a", "high"),
                )
                .await
                .unwrap_err();
            assert_eq!(err.code, codes::NOT_READY);
            assert!(switch_frames(&fake).is_empty(), "运行态未知必须零帧");

            let mut running = view(Some(REVISION), catalog());
            running.control = Some(ControlView {
                active_works: vec![ActiveWork {
                    source_command_id: None,
                    kind: "primaryTurn".to_owned(),
                    foreground_execution_id: Some("E1".to_owned()),
                }],
            });
            let port = FakeSelection::new(running, catalog());
            let sender = selection_sender(&fake, &port, &store);
            let err = sender
                .execute(
                    &ctx("s-running"),
                    &target(),
                    &selection_action("model-a", "high"),
                )
                .await
                .unwrap_err();
            assert_eq!(err.code, codes::NOT_READY);
            assert!(switch_frames(&fake).is_empty(), "运行中必须零帧");
        }

        /// 目标 provider B：命令 payload 与 wait_selection 都用 B，不拿 A 的目录冒充。
        #[tokio::test]
        async fn selection_uses_target_provider_and_waits_for_it() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let port =
                FakeSelection::new(view(Some(REVISION), provider_catalog()), provider_catalog());
            port.set_wait_result(true);
            let sender = selection_sender(&fake, &port, &store);
            let action = ControlAction::Selection {
                session_id: SESSION.to_owned(),
                generation: GEN,
                provider: Some("provider-b".to_owned()),
                model: "model-b".to_owned(),
                thought: "low".to_owned(),
                confirm_unknown_provider: false,
            };
            let receipt = sender
                .execute(&ctx("a-provider"), &target(), &action)
                .await
                .unwrap();
            assert_eq!(receipt.state, ActionState::Confirmed);
            let frames = switch_frames(&fake);
            assert_eq!(frames.len(), 1);
            assert_eq!(frames[0]["payload"]["provider"], "provider-b");
            assert_eq!(frames[0]["payload"]["model"], "model-b");
            assert_eq!(
                port.wait_calls()[0].0,
                "provider-b",
                "确认观察必须盯目标 provider"
            );
        }

        /// 未知可用性 provider：不带确认 → 零帧零行；显式确认 → 恰一次完整三元组。
        #[tokio::test]
        async fn unknown_provider_selection_is_sent_without_confirmation_flag() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(accepted_body()));
            let port = FakeSelection::new(
                view(Some(REVISION), unknown_provider_catalog()),
                unknown_provider_catalog(),
            );
            port.set_wait_result(true);
            let sender = selection_sender(&fake, &port, &store);
            let action = ControlAction::Selection {
                session_id: SESSION.to_owned(),
                generation: GEN,
                provider: Some("provider-b".to_owned()),
                model: "model-b".to_owned(),
                thought: "low".to_owned(),
                confirm_unknown_provider: false,
            };
            let receipt = sender
                .execute(&ctx("a-unknown"), &target(), &action)
                .await
                .unwrap();
            assert_eq!(receipt.state, ActionState::Confirmed);
            let frames = switch_frames(&fake);
            assert_eq!(frames.len(), 1, "unknown provider must be sent directly");
            assert_eq!(
                frames[0]["payload"],
                json!({"provider": "provider-b", "model": "model-b", "thought": "low"}),
                "命令载荷仍是一次完整三元组"
            );
            assert_eq!(row_count(&store), 1);
        }
    }

    // -----------------------------------------------------------------------
    // W3：四个官方队列写动作
    // -----------------------------------------------------------------------

    /// 队列写用例组：fake `CommandPort`（记录出站帧）+ fake `StopPort`（只读队列投影）。
    ///
    /// 能力矩阵用 `CapabilityPolicy::verified_fixture()`（`#[cfg(test)]`，生产不存在）
    /// 只是为了把「闸已开」这一前提摆到台面上；每个用例都另有一条**默认全关**的对照，
    /// 证明队列写不会因为一次成功就被推断为可用。
    mod queue_write {
        use super::*;

        use crate::services::zcode_control::local_queue::types::PriorityQueueExpectation;
        use crate::services::zcode_control::types::{
            CapabilityPolicy, ControlView, InputRoutingView, QueueActionAvailability,
            QueueItemView, QueueView, SessionView,
        };

        /// 只读队列投影的 fake 端口（记录读次数，验证「闸关闭时零读取」）。
        struct FakeQueuePort {
            view: SessionView,
            calls: AtomicUsize,
        }

        impl FakeQueuePort {
            fn new(view: SessionView) -> Arc<Self> {
                Arc::new(Self {
                    view,
                    calls: AtomicUsize::new(0),
                })
            }

            fn calls(&self) -> usize {
                self.calls.load(Ordering::SeqCst)
            }
        }

        /// 固定视图的读端口（无计数器）：本组用例只关心写前复核的判据。
        struct StaticQueuePort {
            view: SessionView,
        }

        impl StaticQueuePort {
            fn new(view: SessionView) -> Arc<Self> {
                Arc::new(Self { view })
            }
        }

        impl StopPort for StaticQueuePort {
            fn session<'a>(
                &'a self,
                _target: &'a BoundTarget,
                _timeout: Duration,
            ) -> BoxFuture<'a, ZResult<SessionView>> {
                Box::pin(async move { Ok(self.view.clone()) })
            }

            fn wait_stop_cleared<'a>(
                &'a self,
                _target: &'a BoundTarget,
                _execution_id: &'a str,
                _baseline_revision: u64,
                _timeout: Duration,
            ) -> BoxFuture<'a, bool> {
                Box::pin(async { false })
            }
        }

        impl StopPort for FakeQueuePort {
            fn session<'a>(
                &'a self,
                _target: &'a BoundTarget,
                _timeout: Duration,
            ) -> BoxFuture<'a, ZResult<SessionView>> {
                Box::pin(async move {
                    self.calls.fetch_add(1, Ordering::SeqCst);
                    Ok(self.view.clone())
                })
            }

            fn wait_stop_cleared<'a>(
                &'a self,
                _target: &'a BoundTarget,
                _execution_id: &'a str,
                _baseline_revision: u64,
                _timeout: Duration,
            ) -> BoxFuture<'a, bool> {
                Box::pin(async { false })
            }
        }

        /// 官方队列项（`kind=sendText` + `dispatch.state` 白名单值）。
        fn item(id: &str, position: u32, dispatch: &str) -> QueueItemView {
            QueueItemView {
                input_id: id.to_owned(),
                text: format!("queued {id}"),
                position: Some(position),
                kind: Some("sendText".to_owned()),
                dispatch_state: Some(dispatch.to_owned()),
                has_attachments: false,
            }
        }

        /// 官方 `state.availability` 的两种投影（放行 / 未知）。
        fn availability(edit: bool, now: bool) -> QueueActionAvailability {
            QueueActionAvailability {
                known: true,
                queue_edit_allowed: edit,
                send_queued_now_allowed: now,
            }
        }

        /// 会话视图（`paused=true` 表示 `autoDrain=false`）。
        fn view(
            items: Vec<QueueItemView>,
            paused: bool,
            availability: QueueActionAvailability,
        ) -> SessionView {
            SessionView {
                session_id: SESSION.to_owned(),
                generation: GEN,
                revision: Some(11),
                ready: true,
                pending: Vec::new(),
                control: None,
                selection: None,
                capabilities: CapabilityView::default(),
                queue: QueueView {
                    unparsed_items: 0,
                    known: true,
                    paused: Some(paused),
                    pause_reason: paused.then(|| "stopped".to_owned()),
                    items,
                    availability,
                },
                execution_terminal: None,
                input_routing: None,
            }
        }

        /// C01：可控 `unparsed_items` 与路由的视图构造（复现「丢条投影」与「未知队列」）。
        fn view_with(
            items: Vec<QueueItemView>,
            unparsed_items: usize,
            known: bool,
            routing: Option<&str>,
        ) -> SessionView {
            let mut view = view(items, false, availability(true, true));
            view.queue.unparsed_items = unparsed_items;
            view.queue.known = known;
            view.input_routing = routing.map(|mode| InputRoutingView {
                mode: mode.to_owned(),
                reason_code: None,
            });
            view
        }

        /// 闸已开（测试夹具）+ 队列读面已装配的 sender。
        fn open_sender(
            fake: &Arc<FakeBridge>,
            store: &DeviceStore,
            port: &Arc<FakeQueuePort>,
        ) -> CommandSender {
            sender(fake, store)
                .with_capabilities(CapabilityPolicy::verified_fixture())
                .with_stop(port.clone())
        }

        fn delete_action(item_id: &str) -> ControlAction {
            ControlAction::QueueDelete {
                session_id: SESSION.to_owned(),
                generation: GEN,
                queue_item_id: item_id.to_owned(),
            }
        }

        fn reorder_action(item_id: &str, before: Option<&str>) -> ControlAction {
            ControlAction::QueueReorder {
                session_id: SESSION.to_owned(),
                generation: GEN,
                queue_item_id: item_id.to_owned(),
                before_queue_item_id: before.map(str::to_owned),
            }
        }

        fn now_action(item_id: &str) -> ControlAction {
            ControlAction::QueueNow {
                session_id: SESSION.to_owned(),
                generation: GEN,
                queue_item_id: item_id.to_owned(),
            }
        }

        fn resume_action() -> ControlAction {
            ControlAction::QueueResume {
                session_id: SESSION.to_owned(),
                generation: GEN,
            }
        }

        fn payload(fake: &FakeBridge, index: usize) -> Value {
            fake.envelope(index)["payload"].clone()
        }

        /// 施工单 §10.2：同 actionId 同参数 → 零重派发；同 id 换参数 → 冲突。
        #[tokio::test]
        async fn queue_delete_replay_emits_one_official_command() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(serde_json::json!({"status": "accepted"})));
            let port = FakeQueuePort::new(view(
                vec![item("queue_a", 0, "queued"), item("queue_b", 1, "queued")],
                false,
                availability(true, true),
            ));
            let sender = open_sender(&fake, &store, &port);
            let action = delete_action("queue_a");

            let first = sender
                .execute(&ctx("q-del-1"), &target(), &action)
                .await
                .unwrap();
            let replay = sender
                .execute(&ctx("q-del-1"), &target(), &action)
                .await
                .unwrap();

            assert_eq!(first.state, ActionState::Accepted);
            assert_eq!(replay, first, "重放必须原样回既有回执");
            assert_eq!(fake.wire(), 1, "同 actionId 同参数只允许一帧");
            assert_eq!(port.calls(), 1, "重放不得重读宿主队列");
            assert_eq!(row_count(&store), 1);

            let frame = &fake.frames()[0];
            assert_eq!(frame.channel, AGENT_CHANNEL);
            assert_eq!(frame.method, AGENT_SEND_COMMAND_METHOD, "复用既有命令管线");
            let envelope = fake.envelope(0);
            assert_eq!(envelope["type"], DELETE_QUEUE_ITEM_TYPE);
            assert_eq!(envelope["sessionId"], SESSION);
            assert_eq!(envelope["clientId"], PROTOCOL_CLIENT_ID);
            assert!(envelope["commandId"]
                .as_str()
                .is_some_and(|id| !id.is_empty()));
            assert!(envelope["issuedAt"].is_number());
            assert_eq!(
                payload(&fake, 0),
                serde_json::json!({"queueItemId": "queue_a"}),
                "撤回只发项 ID，不带正文/位置"
            );

            // 同 actionId 换目标项 = 换了动作 → 冲突，且仍然零新帧。
            let conflict = sender
                .execute(&ctx("q-del-1"), &target(), &delete_action("queue_b"))
                .await
                .unwrap_err();
            assert_eq!(conflict.code, codes::ACTION_PAYLOAD_CONFLICT);
            assert_eq!(fake.wire(), 1);
            assert_eq!(row_count(&store), 1);
        }

        /// `admitted` 仍允许撤回；`reserved` 的真实语义未过 W0 证据门，必须零帧拒绝：
        /// 服务端写前复核必须与手机端按钮门用**同一个集合**
        /// （[`WRITABLE_DISPATCH_STATES`]），否则会出现「手机端按钮可点、服务端拒收」。
        ///
        /// `promoting`/`drained` 和证据未确认的 `reserved` 均必须拒。
        #[tokio::test]
        async fn queue_delete_accepts_admitted_state() {
            for state in ["admitted"] {
                let store = DeviceStore::memory();
                let fake = FakeBridge::new(Reply::Body(serde_json::json!({"status": "accepted"})));
                let port = FakeQueuePort::new(view(
                    vec![item("queue_a", 0, state)],
                    false,
                    availability(true, true),
                ));
                let sender = open_sender(&fake, &store, &port);

                let receipt = sender
                    .execute(&ctx("q-del-state"), &target(), &delete_action("queue_a"))
                    .await
                    .unwrap();
                assert_eq!(
                    receipt.state,
                    ActionState::Accepted,
                    "{state} 在已验证写集合内，必须允许撤回"
                );
                assert_eq!(fake.wire(), 1, "{state} 撤回恰好一帧");
                assert_eq!(
                    payload(&fake, 0),
                    serde_json::json!({"queueItemId": "queue_a"}),
                    "{state} 撤回只发项 ID"
                );
            }

            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(serde_json::json!({"status": "accepted"})));
            let port = FakeQueuePort::new(view(
                vec![item("queue_a", 0, "reserved")],
                false,
                availability(true, true),
            ));
            let sender = open_sender(&fake, &store, &port);
            let error = sender
                .execute(&ctx("q-del-reserved"), &target(), &delete_action("queue_a"))
                .await
                .unwrap_err();
            assert_eq!(error.code, codes::INVALID_ACTION);
            assert_eq!(fake.wire(), 0, "reserved 无实机证据，不得派发");
            assert_eq!(row_count(&store), 0, "拒绝 reserved 不得预留 actionId");

            // 反向：已在飞行中/已消费的态仍然拒（零帧）。
            for state in ["promoting", "drained"] {
                let store = DeviceStore::memory();
                let fake = FakeBridge::new(Reply::Body(serde_json::json!({"status": "accepted"})));
                let port = FakeQueuePort::new(view(
                    vec![item("queue_a", 0, state)],
                    false,
                    availability(true, true),
                ));
                let sender = open_sender(&fake, &store, &port);

                let error = sender
                    .execute(&ctx("q-del-state"), &target(), &delete_action("queue_a"))
                    .await
                    .unwrap_err();
                assert_eq!(
                    error.code,
                    codes::INVALID_ACTION,
                    "{state} 已在飞行中/已消费，必须拒"
                );
                assert_eq!(fake.wire(), 0, "{state} 拒绝不得产生任何出站帧");
            }
        }

        /// ACK 闭环：`accepted/duplicate` 只算受理；`rejected/failed` 如实拒绝；
        /// `stale`/无法解释 → unknown（绝不乐观宣布删除完成）。
        #[tokio::test]
        async fn queue_ack_distinguishes_accepted_rejected_and_unknown() {
            let cases = [
                (
                    serde_json::json!({"status": "accepted"}),
                    ActionState::Accepted,
                ),
                (
                    serde_json::json!({"status": "duplicate"}),
                    ActionState::Accepted,
                ),
                (
                    serde_json::json!({"status": "rejected"}),
                    ActionState::Rejected,
                ),
                (
                    serde_json::json!({"status": "failed"}),
                    ActionState::Rejected,
                ),
                (serde_json::json!({"status": "stale"}), ActionState::Unknown),
                (serde_json::json!({"status": "noop"}), ActionState::Noop),
                (serde_json::json!({"weird": true}), ActionState::Unknown),
            ];
            for (ack, expected) in cases {
                let store = DeviceStore::memory();
                let fake = FakeBridge::new(Reply::Body(ack.clone()));
                let port = FakeQueuePort::new(view(
                    vec![item("queue_a", 0, "queued")],
                    false,
                    availability(true, true),
                ));
                let sender = open_sender(&fake, &store, &port);
                let receipt = sender
                    .execute(&ctx("q-ack"), &target(), &delete_action("queue_a"))
                    .await
                    .unwrap();
                assert_eq!(receipt.state, expected, "ACK {ack} 的收口语义");
                assert_eq!(fake.wire(), 1, "任何 ACK 都只发一帧，绝不重试");
            }
        }

        /// ACK 超窗（端口 `not_ready`）：按保守 `unknown` 收口，不重放。
        #[tokio::test]
        async fn queue_ack_timeout_stays_unknown_without_replay() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Error(codes::NOT_READY));
            let port = FakeQueuePort::new(view(
                vec![item("queue_a", 0, "queued")],
                false,
                availability(true, true),
            ));
            let sender = open_sender(&fake, &store, &port);
            let receipt = sender
                .execute(&ctx("q-timeout"), &target(), &delete_action("queue_a"))
                .await
                .unwrap();
            assert_eq!(receipt.state, ActionState::Unknown);
            assert_eq!(receipt.reason_code.as_deref(), Some(codes::NOT_READY));
            assert_eq!(fake.wire(), 1, "写后未知绝不自动重发");

            // 同 actionId 重放：回既有 unknown 回执，仍零新帧。
            let replay = sender
                .execute(&ctx("q-timeout"), &target(), &delete_action("queue_a"))
                .await
                .unwrap();
            assert_eq!(replay.state, ActionState::Unknown);
            assert_eq!(fake.wire(), 1);
        }

        /// 施工单 §10.2：重排按 `queueItemId` & `beforeQueueItemId`（不是位置）；
        /// 宿主队列变化后必须重新核验（旧目标 → 拒绝且零帧）。
        #[tokio::test]
        async fn queue_reorder_targets_ids_not_positions() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(serde_json::json!({"status": "accepted"})));
            let queue = vec![
                item("queue_a", 0, "queued"),
                item("queue_b", 1, "queued"),
                item("queue_c", 2, "queued"),
            ];
            let port = FakeQueuePort::new(view(queue.clone(), false, availability(true, true)));
            let sender = open_sender(&fake, &store, &port);

            // 把 #2 移到 #1 之前：目标全部是宿主 ID，载荷不含位置/下标。
            let receipt = sender
                .execute(
                    &ctx("q-reorder-1"),
                    &target(),
                    &reorder_action("queue_b", Some("queue_a")),
                )
                .await
                .unwrap();
            assert_eq!(receipt.state, ActionState::Accepted);
            assert_eq!(fake.wire(), 1);
            let envelope = fake.envelope(0);
            assert_eq!(envelope["type"], REORDER_QUEUE_ITEM_TYPE);
            assert_eq!(
                payload(&fake, 0),
                serde_json::json!({"queueItemId": "queue_b", "beforeQueueItemId": "queue_a"})
            );

            // 宿主队列已变化（queue_b 已被消费）：用旧 ID 重排 → 拒绝且零帧。
            let store2 = DeviceStore::memory();
            let fake2 = FakeBridge::new(Reply::Body(serde_json::json!({"status": "accepted"})));
            let changed = FakeQueuePort::new(view(
                vec![item("queue_a", 0, "queued"), item("queue_c", 1, "queued")],
                false,
                availability(true, true),
            ));
            let sender2 = open_sender(&fake2, &store2, &changed);
            let stale = sender2
                .execute(
                    &ctx("q-reorder-2"),
                    &target(),
                    &reorder_action("queue_b", Some("queue_a")),
                )
                .await
                .unwrap_err();
            assert_eq!(stale.code, codes::INVALID_ACTION, "目标已不在新鲜队列");
            assert_eq!(fake2.wire(), 0);

            // beforeQueueItemId = null（官方「移末尾」语义未经实机确认）：拒绝。
            let null_before = sender
                .execute(
                    &ctx("q-reorder-3"),
                    &target(),
                    &reorder_action("queue_c", None),
                )
                .await
                .unwrap_err();
            assert_eq!(null_before.code, codes::INVALID_ACTION);
            assert_eq!(fake.wire(), 1, "null 目标不得产生任何出站帧");

            // before == 自身 / before 不在队列：同样拒绝。
            let self_before = sender
                .execute(
                    &ctx("q-reorder-4"),
                    &target(),
                    &reorder_action("queue_a", Some("queue_a")),
                )
                .await
                .unwrap_err();
            assert_eq!(self_before.code, codes::INVALID_ACTION);
            let missing_before = sender
                .execute(
                    &ctx("q-reorder-5"),
                    &target(),
                    &reorder_action("queue_a", Some("queue_missing")),
                )
                .await
                .unwrap_err();
            assert_eq!(missing_before.code, codes::INVALID_ACTION);
            assert_eq!(fake.wire(), 1);
        }

        /// 施工单 §10.2：恢复只改 `autoDrain`（恰一帧），绝不顺带发送 B/C。
        #[tokio::test]
        async fn queue_resume_only_changes_auto_drain() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(serde_json::json!({"status": "accepted"})));
            let port = FakeQueuePort::new(view(
                vec![item("queue_b", 0, "queued"), item("queue_c", 1, "queued")],
                true,
                availability(false, false),
            ));
            let sender = open_sender(&fake, &store, &port);

            let receipt = sender
                .execute(&ctx("q-resume-1"), &target(), &resume_action())
                .await
                .unwrap();
            assert_eq!(receipt.state, ActionState::Accepted);
            assert_eq!(fake.wire(), 1, "恢复恰好一帧");
            let frame = &fake.frames()[0];
            assert_eq!(frame.method, AGENT_SEND_COMMAND_METHOD);
            assert_eq!(fake.envelope(0)["type"], SET_AUTO_DRAIN_TYPE);
            assert_eq!(
                payload(&fake, 0),
                serde_json::json!({"autoDrain": true}),
                "只解除暂停：不带项 ID/正文/投递意向"
            );
            assert!(
                fake.frames()
                    .iter()
                    .all(|frame| frame.args[0]["type"] != SEND_TEXT_TYPE),
                "恢复绝不隐式重发队列项"
            );
            assert_eq!(row_count(&store), 1);

            // 未暂停（paused=false）时恢复是无效动作：零帧。
            let store2 = DeviceStore::memory();
            let fake2 = FakeBridge::new(Reply::Body(serde_json::json!({"status": "accepted"})));
            let running = FakeQueuePort::new(view(
                vec![item("queue_b", 0, "queued")],
                false,
                availability(false, false),
            ));
            let sender2 = open_sender(&fake2, &store2, &running);
            let err = sender2
                .execute(&ctx("q-resume-2"), &target(), &resume_action())
                .await
                .unwrap_err();
            assert_eq!(err.code, codes::INVALID_ACTION);
            assert_eq!(fake2.wire(), 0);
        }

        /// 官方暂停是容器级状态：`paused=true` + **空队列**仍允许恢复。
        #[tokio::test]
        async fn queue_resume_allowed_with_empty_items() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(serde_json::json!({"status": "accepted"})));
            let port = FakeQueuePort::new(view(Vec::new(), true, availability(false, false)));
            let sender = open_sender(&fake, &store, &port);

            let receipt = sender
                .execute(&ctx("q-resume-empty"), &target(), &resume_action())
                .await
                .unwrap();
            assert_eq!(receipt.state, ActionState::Accepted);
            assert_eq!(fake.wire(), 1);
            assert_eq!(payload(&fake, 0), serde_json::json!({"autoDrain": true}));
        }

        /// 施工单 §10.2：能力缺省全关、代际错误、无项、reserved/promoting、资格未放行
        /// 一律零帧；**`send` 开闸不等于队列可写**。
        #[tokio::test]
        async fn queue_actions_refuse_unknown_or_unready_state() {
            // 1) 能力默认全关：needs_evidence，零帧、零行、零队列读取。
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(serde_json::json!({"status": "accepted"})));
            let port = FakeQueuePort::new(view(
                vec![item("queue_a", 0, "queued")],
                true,
                availability(true, true),
            ));
            let closed = sender(&fake, &store).with_stop(port.clone());
            let err = closed
                .execute(&ctx("q-closed"), &target(), &delete_action("queue_a"))
                .await
                .unwrap_err();
            assert_eq!(err.code, codes::NEEDS_EVIDENCE);
            assert_eq!(fake.wire(), 0);
            assert_eq!(row_count(&store), 0);
            assert_eq!(port.calls(), 0, "闸关闭时连队列都不读");

            // 2) 只有 `send` 开闸：队列写仍然不可用（不借 send 的授权）。
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(serde_json::json!({"status": "accepted"})));
            let port = FakeQueuePort::new(view(
                vec![item("queue_a", 0, "queued")],
                true,
                availability(true, true),
            ));
            let send_only = CapabilityView {
                send: crate::services::zcode_control::types::CapabilityFlag {
                    enabled: true,
                    reason_code: None,
                },
                ..CapabilityView::default()
            };
            let send_sender = sender(&fake, &store)
                .with_capabilities(send_only)
                .with_stop(port.clone());
            for action in [
                delete_action("queue_a"),
                reorder_action("queue_a", Some("queue_b")),
                now_action("queue_a"),
                resume_action(),
            ] {
                let err = send_sender
                    .execute(&ctx("q-send-only"), &target(), &action)
                    .await
                    .unwrap_err();
                assert_eq!(
                    err.code,
                    codes::NEEDS_EVIDENCE,
                    "{} 不得借 send 放行",
                    action.kind()
                );
            }
            assert_eq!(fake.wire(), 0);
            assert_eq!(row_count(&store), 0);
            assert_eq!(port.calls(), 0);

            // 3) 投影不新鲜 / 换代 / 队列未宣告 / 目标项不存在 / 状态不可写 / 资格未放行。
            let cases: Vec<(&'static str, SessionView, &'static str)> = vec![
                (
                    "unready",
                    {
                        let mut v = view(
                            vec![item("queue_a", 0, "queued")],
                            false,
                            availability(true, true),
                        );
                        v.ready = false;
                        v
                    },
                    codes::NOT_READY,
                ),
                (
                    "stale generation",
                    {
                        let mut v = view(
                            vec![item("queue_a", 0, "queued")],
                            false,
                            availability(true, true),
                        );
                        v.generation = GEN + 1;
                        v
                    },
                    codes::STALE_GENERATION,
                ),
                (
                    "queue unknown",
                    {
                        let mut v = view(Vec::new(), false, availability(true, true));
                        v.queue.known = false;
                        v
                    },
                    codes::NOT_READY,
                ),
                (
                    "item missing",
                    view(Vec::new(), false, availability(true, true)),
                    codes::INVALID_ACTION,
                ),
                (
                    "reserved unverified",
                    view(
                        vec![item("queue_a", 0, "reserved")],
                        false,
                        availability(true, true),
                    ),
                    codes::INVALID_ACTION,
                ),
                (
                    "item promoting",
                    view(
                        vec![item("queue_a", 0, "promoting")],
                        false,
                        availability(true, true),
                    ),
                    codes::INVALID_ACTION,
                ),
                (
                    "item drained",
                    view(
                        vec![item("queue_a", 0, "drained")],
                        false,
                        availability(true, true),
                    ),
                    codes::INVALID_ACTION,
                ),
                (
                    "dispatch unknown",
                    view(
                        vec![QueueItemView {
                            input_id: "queue_a".to_owned(),
                            text: "queued".to_owned(),
                            position: Some(0),
                            kind: Some("sendText".to_owned()),
                            dispatch_state: None,
                            has_attachments: false,
                        }],
                        false,
                        availability(true, true),
                    ),
                    codes::INVALID_ACTION,
                ),
                (
                    "availability revoked",
                    view(
                        vec![item("queue_a", 0, "queued")],
                        false,
                        availability(false, false),
                    ),
                    codes::INVALID_ACTION,
                ),
                (
                    "availability unknown",
                    view(
                        vec![item("queue_a", 0, "queued")],
                        false,
                        QueueActionAvailability::default(),
                    ),
                    codes::INVALID_ACTION,
                ),
            ];
            for (label, session, expected) in cases {
                let store = DeviceStore::memory();
                let fake = FakeBridge::new(Reply::Body(serde_json::json!({"status": "accepted"})));
                let port = FakeQueuePort::new(session);
                let sender = open_sender(&fake, &store, &port);
                let err = sender
                    .execute(&ctx("q-refuse"), &target(), &delete_action("queue_a"))
                    .await
                    .unwrap_err();
                assert_eq!(err.code, expected, "{label} 必须零帧拒绝");
                assert_eq!(fake.wire(), 0, "{label} 不得产生出站帧");
                assert_eq!(row_count(&store), 0, "{label} 不得占用 actionId");
            }
        }

        /// 候选档（`enabled=true` + `reasonCode="interface_matched"`）能力矩阵：
        /// 与 resolver 对已知 build 的产出同形。`queue_now` 保持关闭（无候选）。
        fn candidate_capabilities() -> CapabilityView {
            let candidate = || crate::services::zcode_control::types::CapabilityFlag {
                enabled: true,
                reason_code: Some("interface_matched".to_owned()),
            };
            CapabilityView {
                queue_edit: candidate(),
                queue_resume: candidate(),
                ..CapabilityView::default()
            }
        }

        /// 候选层**不是**运行时放行：能力闸开了，但新鲜 `availability` / `paused`
        /// 不满足时仍必须零帧拒绝，且只用既有冻结码。
        #[tokio::test]
        async fn queue_action_rejected_when_availability_disallows() {
            // 1) 撤回/重排：宿主 `availability.queueEdit.allowed=false` → invalid_action。
            for (label, action) in [
                ("delete", delete_action("queue_a")),
                ("reorder", reorder_action("queue_a", Some("queue_b"))),
            ] {
                let store = DeviceStore::memory();
                let fake = FakeBridge::new(Reply::Body(serde_json::json!({"status": "accepted"})));
                let port = FakeQueuePort::new(view(
                    vec![item("queue_a", 0, "queued"), item("queue_b", 1, "queued")],
                    false,
                    availability(false, true),
                ));
                let queue_sender = sender(&fake, &store)
                    .with_capabilities(candidate_capabilities())
                    .with_stop(port.clone());
                let err = queue_sender
                    .execute(&ctx("q-cand-edit"), &target(), &action)
                    .await
                    .unwrap_err();
                assert_eq!(
                    err.code,
                    codes::INVALID_ACTION,
                    "{label}: 候选档必须被运行时资格拦下"
                );
                assert_eq!(fake.wire(), 0, "{label}: 不得产生出站帧");
                assert_eq!(row_count(&store), 0, "{label}: 不得占用 actionId");
                assert_eq!(port.calls(), 1, "{label}: 只能只读一次新鲜队列");
            }

            // 2) 恢复：`paused != Some(true)` → invalid_action（未暂停无需恢复）。
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(serde_json::json!({"status": "accepted"})));
            let port = FakeQueuePort::new(view(
                vec![item("queue_a", 0, "queued")],
                false,
                availability(true, true),
            ));
            let queue_sender = sender(&fake, &store)
                .with_capabilities(candidate_capabilities())
                .with_stop(port.clone());
            let err = queue_sender
                .execute(&ctx("q-cand-resume"), &target(), &resume_action())
                .await
                .unwrap_err();
            assert_eq!(err.code, codes::INVALID_ACTION);
            assert_eq!(fake.wire(), 0);
            assert_eq!(row_count(&store), 0);

            // 3) 恢复：队列未宣告（`known=false`）→ not_ready（无法判定是否暂停）。
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(serde_json::json!({"status": "accepted"})));
            let mut session = view(Vec::new(), true, availability(true, true));
            session.queue.known = false;
            let port = FakeQueuePort::new(session);
            let queue_sender = sender(&fake, &store)
                .with_capabilities(candidate_capabilities())
                .with_stop(port.clone());
            let err = queue_sender
                .execute(&ctx("q-cand-unknown"), &target(), &resume_action())
                .await
                .unwrap_err();
            assert_eq!(err.code, codes::NOT_READY);
            assert_eq!(fake.wire(), 0);
            assert_eq!(row_count(&store), 0);
        }

        /// 候选档 + 运行时资格齐备：撤回恰一帧、恢复恰一帧（证明候选层确实打通
        /// 了此前恒 `needs_evidence` 的链路）。
        #[tokio::test]
        async fn queue_candidate_passes_when_availability_allows() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(serde_json::json!({"status": "accepted"})));
            let port = FakeQueuePort::new(view(
                vec![item("queue_a", 0, "queued")],
                true,
                availability(true, true),
            ));
            let queue_sender = sender(&fake, &store)
                .with_capabilities(candidate_capabilities())
                .with_stop(port.clone());
            let receipt = queue_sender
                .execute(
                    &ctx("q-cand-ok-delete"),
                    &target(),
                    &delete_action("queue_a"),
                )
                .await
                .unwrap();
            assert_eq!(receipt.state, ActionState::Accepted);
            assert_eq!(fake.envelope(0)["type"], DELETE_QUEUE_ITEM_TYPE);

            let receipt = queue_sender
                .execute(&ctx("q-cand-ok-resume"), &target(), &resume_action())
                .await
                .unwrap();
            assert_eq!(receipt.state, ActionState::Accepted);
            assert_eq!(fake.envelope(1)["type"], SET_AUTO_DRAIN_TYPE);
            assert_eq!(payload(&fake, 1), serde_json::json!({"autoDrain": true}));
        }

        /// `QueueNow` 是「立即执行」（`sendQueuedNow`），载荷只有项 ID；它必须要求
        /// `sendQueuedNow.allowed`（不是 `queueEdit.allowed`）。
        #[tokio::test]
        async fn queue_now_uses_send_queued_now_capability_slot() {
            // 只开 queueEdit、未开 sendQueuedNow → 拒绝（两个资格互不代替）。
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(serde_json::json!({"status": "accepted"})));
            let port = FakeQueuePort::new(view(
                vec![item("queue_a", 0, "queued")],
                false,
                availability(true, false),
            ));
            let sender = open_sender(&fake, &store, &port);
            let err = sender
                .execute(&ctx("q-now-1"), &target(), &now_action("queue_a"))
                .await
                .unwrap_err();
            assert_eq!(err.code, codes::INVALID_ACTION);
            assert_eq!(fake.wire(), 0);

            // 放行后：恰一帧 sendQueuedNow，载荷只含项 ID（不叫 guide，不带投递意向）。
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(serde_json::json!({"status": "accepted"})));
            let port = FakeQueuePort::new(view(
                vec![item("queue_a", 0, "queued")],
                false,
                availability(true, true),
            ));
            let sender = open_sender(&fake, &store, &port);
            let receipt = sender
                .execute(&ctx("q-now-2"), &target(), &now_action("queue_a"))
                .await
                .unwrap();
            assert_eq!(receipt.state, ActionState::Accepted);
            assert_eq!(fake.envelope(0)["type"], SEND_QUEUED_NOW_TYPE);
            assert_eq!(
                payload(&fake, 0),
                serde_json::json!({"queueItemId": "queue_a"})
            );
        }

        /// 未装配队列读面（端口缺失）：`not_ready`，零帧零行（绝不盲写）。
        #[tokio::test]
        async fn queue_write_without_read_port_is_not_ready() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(serde_json::json!({"status": "accepted"})));
            let sender =
                sender(&fake, &store).with_capabilities(CapabilityPolicy::verified_fixture());
            let err = sender
                .execute(&ctx("q-no-port"), &target(), &delete_action("queue_a"))
                .await
                .unwrap_err();
            assert_eq!(err.code, codes::NOT_READY);
            assert_eq!(fake.wire(), 0);
            assert_eq!(row_count(&store), 0);
        }

        /// **C01 / R04-A2**：投影有未解析条目时，队列写动作必须零帧拒绝。
        ///
        /// 修复前的路径本来就有「聚合 ID 唯一」检查，但那只覆盖**已解析**条目：
        /// 丢掉一条后剩下的 `queue_a` 依然唯一，于是撤回/即时发送会照样发出
        /// ——而手机看到的队列其实比宿主少一条。
        #[tokio::test]
        async fn c01_incomplete_queue_projection_blocks_queue_writes() {
            for unparsed in [1usize, 2] {
                let store = DeviceStore::memory();
                let fake = FakeBridge::new(Reply::Body(serde_json::json!({"status": "accepted"})));
                let port = FakeQueuePort::new(view_with(
                    vec![item("queue_a", 0, "queued")],
                    unparsed,
                    true,
                    Some("startNow"),
                ));
                let sender = open_sender(&fake, &store, &port);

                let err = sender
                    .execute(&ctx("q-incomplete"), &target(), &delete_action("queue_a"))
                    .await
                    .unwrap_err();
                assert_eq!(
                    err.code,
                    codes::NOT_READY,
                    "丢条投影（{unparsed} 条未解析）必须按无法核对拒绝，而不是照常写"
                );
                assert_eq!(fake.wire(), 0, "丢条投影下不得产生任何帧");
                assert_eq!(row_count(&store), 0, "丢条投影下不得预留任何动作行");
            }
        }

        /// **C01 / R04-A2 正例**：投影完整时队列写照常只发一帧（防过度收紧）。
        #[tokio::test]
        async fn c01_complete_queue_projection_still_writes_once() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(serde_json::json!({"status": "accepted"})));
            let port = FakeQueuePort::new(view_with(
                vec![item("queue_a", 0, "queued")],
                0,
                true,
                Some("startNow"),
            ));
            let sender = open_sender(&fake, &store, &port);

            let receipt = sender
                .execute(&ctx("q-complete"), &target(), &delete_action("queue_a"))
                .await
                .unwrap();
            assert_eq!(receipt.state, ActionState::Accepted);
            assert_eq!(fake.wire(), 1, "完整投影下恰好一帧");
            assert_eq!(row_count(&store), 1);
        }

        /// **C01 / R04-A3**：写帧前的复核视图若变残损 → `matches` 必须为 false。
        ///
        /// 这条只测判据本身：条目数**相同**、ID **相同**、处置资格**相同**，
        /// 唯一差别是 `unparsed_items`。若只看 ID 序列（旧实现），这里会通过。
        #[tokio::test]
        async fn c01_expected_ids_match_still_fails_on_unparsed_items() {
            // 完整：ID 序列与期望一致 → 匹配。
            let complete = view_with(
                vec![item("queue_a", 0, "queued")],
                0,
                true,
                Some("startNow"),
            );
            let expectation = PriorityQueueExpectation {
                known: true,
                item_ids: vec!["queue_a".to_owned()],
                held: None,
            };
            assert!(
                expectation.matches(&complete),
                "完整投影 + 相同 ID + 相同处置必须通过"
            );

            // 同一份 ID 序列，但官方还有一条没解析出来 → 不得通过。
            let incomplete = view_with(
                vec![item("queue_a", 0, "queued")],
                1,
                true,
                Some("startNow"),
            );
            assert!(
                !expectation.matches(&incomplete),
                "同样的 ID 序列但存在未解析条目时不得通过复核"
            );

            // ID 重复（条数没丢）同样不得通过。
            let duplicated = view_with(
                vec![item("queue_a", 0, "queued"), item("queue_a", 1, "queued")],
                0,
                true,
                Some("startNow"),
            );
            let two = PriorityQueueExpectation {
                known: true,
                item_ids: vec!["queue_a".to_owned(), "queue_a".to_owned()],
                held: None,
            };
            assert!(
                !two.matches(&duplicated),
                "重复 ID 无法唯一标定两项，不得通过复核"
            );
        }

        /// **C01（第 3 轮 review）**：ACK 超时不得被当成「确证未提交」。
        ///
        /// `rpc_call` 在等应答超时后返回 `not_ready`，但那时帧**已经写出**。
        /// 若按错误码推断「没写过」，插队发送会把本地项放回队列 → 重复投递。
        /// 这里锁住类型化区分：`Submitted(Err(..))` 必须被当成「可能已写出」。
        #[test]
        fn c01_submitted_ack_timeout_is_not_zero_write() {
            use crate::services::zcode_control::types::QueueGuardedCall;

            // 未进队列：确证零写。
            let not_submitted = QueueGuardedCall::NotSubmitted(ZcodeError::of(codes::NOT_READY));
            let (submitted, result) = not_submitted.into_parts();
            assert!(!submitted, "NotSubmitted 必须报告「未提交」");
            assert!(result.is_err());

            // 已写出但 ACK 超时：必须报告「已写」，否则会被当成零写并重发。
            let timed_out = QueueGuardedCall::Written(Err(ZcodeError::of(codes::NOT_READY)));
            let (submitted, result) = timed_out.into_parts();
            assert!(
                submitted,
                "已写出的帧即便 ACK 超时也必须报告「已写」，否则会被当成零写并重发"
            );
            assert!(result.is_err());
            assert_eq!(
                QueueGuardedCall::Unknown(ZcodeError::offline()).write_fact(),
                crate::services::zcode_control::types::WriteFact::Unknown,
                "写出未知必须与「已写待确认」分开记账"
            );
        }

        /// **C01（第 7 轮复审 ④）**：`stop_already_confirmed=false`（空闲直发）时，
        /// 零写的原因必须保持 `NotSubmitted` 给的原始码，不得被替换成
        /// `INVALID_ACTION`（那是停止已确认分支的口径）。
        #[tokio::test]
        async fn c01_idle_direct_zero_write_keeps_original_reason() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(serde_json::json!({"status": "accepted"})));
            fake.guarded_not_submitted.store(true, Ordering::SeqCst);
            let sender = sender(&fake, &store)
                .with_capabilities(CapabilityPolicy::verified_fixture())
                .with_stop(StaticQueuePort::new({
                    let mut view = view_with(Vec::new(), 0, true, Some("startNow"));
                    view.control = Some(ControlView {
                        active_works: Vec::new(),
                    });
                    view
                }));
            let result = sender
                .execute_prepared_send(
                    &ctx("c01-idle-reason"),
                    &target(),
                    &crate::services::zcode_control::command::PreparedSend::from_stored(
                        "payload".to_owned(),
                    )
                    .unwrap(),
                    None,
                    // 带期望值以进入 guarded 路径；`stop_already_confirmed=false`
                    // 表达「空闲直发」这个事实（第 7 轮复审 ④ 的核心）。
                    Some(&PriorityQueueExpectation {
                        known: true,
                        item_ids: Vec::new(),
                        held: None,
                    }),
                    false,
                )
                .await;
            match result {
                Ok(receipt) => assert_eq!(
                    receipt.reason_code.as_deref(),
                    Some(codes::NOT_READY),
                    "空闲直发必须保留原始原因 not_ready，不得改成 invalid_action"
                ),
                Err(
                    crate::services::zcode_control::command::PreparedDispatchError::BeforeWrite(
                        error,
                    ),
                ) => assert_eq!(
                    error.code,
                    codes::NOT_READY,
                    "空闲直发必须保留原始原因，不得改成 invalid_action"
                ),
                Err(_) => panic!("确证零写不得报「可能已写出」"),
            }
            assert_eq!(fake.wire(), 0, "零帧");
        }

        /// **C01（第 6 轮复审 Blocker 2）**：`NotSubmitted` 必须以
        /// `BeforeWrite(INVALID_ACTION)` 的形式到达服务层。
        ///
        /// 上一轮我把码塞进 `reason_code` 却仍返回 `Ok(SendFailed)` 收据——
        /// 服务层按「阶段」分流，根本不看那个字段，于是插队操作会落 `Failed`
        /// 并清掉复核屏障。这条直接断言阶段。
        #[tokio::test]
        async fn c01_not_submitted_becomes_before_write_when_stop_confirmed() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(serde_json::json!({"status": "accepted"})));
            fake.guarded_not_submitted.store(true, Ordering::SeqCst);
            let sender = sender(&fake, &store)
                .with_capabilities(CapabilityPolicy::verified_fixture())
                .with_stop(StaticQueuePort::new({
                    let mut view = view_with(
                        vec![item("queue_a", 0, "queued")],
                        0,
                        true,
                        Some("startNow"),
                    );
                    view.control = Some(ControlView {
                        active_works: Vec::new(),
                    });
                    view
                }));
            let expectation = PriorityQueueExpectation {
                known: true,
                item_ids: vec!["queue_a".to_owned()],
                held: None,
            };

            let error = sender
                .execute_prepared_send(
                    &ctx("c01-not-submitted"),
                    &target(),
                    &crate::services::zcode_control::command::PreparedSend::from_stored(
                        "payload".to_owned(),
                    )
                    .unwrap(),
                    None,
                    Some(&expectation),
                    true, // 停止已确认
                )
                .await
                .expect_err("确证零写不得返回 Ok(receipt)");

            let crate::services::zcode_control::command::PreparedDispatchError::BeforeWrite(e) =
                error
            else {
                panic!("停止已确认的零写必须归 BeforeWrite（服务层据此落 Unknown + 留队）");
            };
            assert_eq!(
                e.code,
                codes::INVALID_ACTION,
                "该分支依赖既有 INVALID_ACTION 口径"
            );
            assert_eq!(fake.wire(), 0, "确证零写：零帧");
            // 预留行可能已建（本路径在 reserve 之后才拒发），这里只锁
            // 「阶段正确 + 零帧」，行数由服务层的收口负责。
        }

        /// 空闲直发（未确认 stop）的零写仍落 `SendFailed`，不得被改成 Unknown。
        #[tokio::test]
        async fn c01_not_submitted_stays_send_failed_for_idle_direct_send() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(serde_json::json!({"status": "accepted"})));
            fake.guarded_not_submitted.store(true, Ordering::SeqCst);
            let sender = sender(&fake, &store)
                .with_capabilities(CapabilityPolicy::verified_fixture())
                .with_stop(StaticQueuePort::new({
                    let mut view = view_with(
                        vec![item("queue_a", 0, "queued")],
                        0,
                        true,
                        Some("startNow"),
                    );
                    view.control = Some(ControlView {
                        active_works: Vec::new(),
                    });
                    view
                }));
            let expectation = PriorityQueueExpectation {
                known: true,
                item_ids: vec!["queue_a".to_owned()],
                held: None,
            };

            let result = sender
                .execute_prepared_send(
                    &ctx("c01-not-submitted-idle"),
                    &target(),
                    &crate::services::zcode_control::command::PreparedSend::from_stored(
                        "payload".to_owned(),
                    )
                    .unwrap(),
                    None,
                    Some(&expectation),
                    false, // 空闲直发
                )
                .await;
            // 关键不变量：确证零写**绝不**产出 accepted 类收据。
            match result {
                Ok(receipt) => assert_eq!(
                    receipt.state,
                    ActionState::SendFailed,
                    "空闲直发零写只能是 SendFailed（本地项回排队），不得变成 Unknown/Accepted"
                ),
                Err(
                    crate::services::zcode_control::command::PreparedDispatchError::BeforeWrite(
                        error,
                    ),
                ) => assert_ne!(
                    error.code,
                    codes::INVALID_ACTION,
                    "空闲直发不得复用「停止已确认」的 INVALID_ACTION 口径"
                ),
                Err(
                    crate::services::zcode_control::command::PreparedDispatchError::MayHaveWritten(
                        _,
                    ),
                ) => panic!("确证零写不得报「可能已写出」"),
            }
            assert_eq!(fake.wire(), 0);
        }

        /// **C01（review 第 2 轮 Major 4）**：直接锁住 `projection_consistent()` 的
        /// 完整性条件本身。
        ///
        /// 上一轮的 `matches` 用例在移除「完整性条件」后仍会绿——因为
        /// `matches` 还会经 `requires_choice()` → `decision_grade()` 再拒一次。
        /// 那等于用另一道门替这道门背书。这里对判据本身断言，变异才会被抓到。
        #[test]
        fn c01_projection_consistent_tracks_unparsed_and_duplicate_ids() {
            let complete = view_with(
                vec![item("queue_a", 0, "queued")],
                0,
                true,
                Some("startNow"),
            );
            assert!(
                complete.queue.projection_consistent(),
                "完整投影必须一致（否则本用例是空断言）"
            );
            assert!(complete.queue.decision_grade());

            // 唯一变量 = 丢条数。
            let incomplete = view_with(
                vec![item("queue_a", 0, "queued")],
                1,
                true,
                Some("startNow"),
            );
            assert!(
                !incomplete.queue.projection_consistent(),
                "存在未解析条目时判据必须为 false（移除完整性条件即失败）"
            );
            assert!(!incomplete.queue.decision_grade());

            // 唯一变量 = 重复 ID（条数未丢）。
            let duplicated = view_with(
                vec![item("queue_a", 0, "queued"), item("queue_a", 1, "queued")],
                0,
                true,
                Some("startNow"),
            );
            assert!(
                !duplicated.queue.projection_consistent(),
                "重复 ID 时判据必须为 false"
            );

            // 未宣告队列：旧宿主语义（`known=false` 本身不算矛盾）。
            let absent = view_with(Vec::new(), 0, false, None);
            assert!(
                absent.queue.projection_consistent(),
                "未宣告队列不得被当成矛盾（否则 37 个既有空闲直发正例会破）"
            );
            assert!(!absent.queue.decision_grade(), "但不足作写入决策");
        }

        /// **C01 / R04-A2**：普通发送在队列投影残损时零帧（且先于公共校验）。
        ///
        /// 这条覆盖两个回归：
        /// 1. 修复前普通发送根本不看投影完整性；
        /// 2. 修复初版把期望复核放在 `resolve_held_queue` 之后，导致
        ///    「停止已完成、最终写前发现漂移」被结算成 `Failed` 而非 `Unknown`。
        ///    这里直接断言错误是 `INVALID_ACTION`（能被服务层收口为 Unknown），
        ///    不是 `NOT_READY`。
        #[tokio::test]
        async fn c01_incomplete_projection_blocks_prepared_send_before_public_validation() {
            let store = DeviceStore::memory();
            let fake = FakeBridge::new(Reply::Body(serde_json::json!({"status": "accepted"})));
            let sender =
                sender(&fake, &store).with_capabilities(CapabilityPolicy::verified_fixture());

            let expectation = PriorityQueueExpectation {
                known: true,
                item_ids: vec!["queue_a".to_owned()],
                held: None,
            };
            // 新鲜视图残损：`fresh_session_view` 由 `with_stop` 端口提供，
            // 这里沿用 `FakeSessions` 的既有注入面（`view_with` 同形）。
            // `execute_prepared_send` 要求 control 在场且 active_works 为空
            // （「可输入」前置）；把控制面显式置为空数组，确保唯一失败原因是
            // 队列投影残损（而不是更早的 not_ready 前置）。
            let mut residual_view = view_with(
                vec![item("queue_a", 0, "queued")],
                1,
                true,
                Some("startNow"),
            );
            residual_view.control = Some(ControlView {
                active_works: Vec::new(),
            });
            let sender = sender.with_stop(StaticQueuePort::new(residual_view));

            let err = sender
                .execute_prepared_send(
                    &ctx("q-prepared-incomplete"),
                    &target(),
                    &crate::services::zcode_control::command::PreparedSend::from_stored(
                        "payload".to_owned(),
                    )
                    .unwrap(),
                    None,
                    Some(&expectation),
                    false,
                )
                .await
                .expect_err("残损投影不得进入发送写帧");
            let crate::services::zcode_control::command::PreparedDispatchError::BeforeWrite(error) =
                err
            else {
                panic!("必须收口为可区分的零写阶段（BeforeWrite）");
            };
            assert_eq!(
                error.code,
                codes::INVALID_ACTION,
                "插队期望失配必须先于公共校验，才不会被服务层结算成 Failed"
            );
            assert_eq!(fake.wire(), 0, "零发送帧");
            assert_eq!(row_count(&store), 0, "零预留行");
        }
    }
}
