//! Windows 官方 Codex App 原生队列 · T2「一次投递、持久回执与只读核对」。
//!
//! # 本文件职责（T2-2）
//!
//! * **线程单飞 + 幂等**：按 `thread_id` 持有进程内 [`tokio::sync::Mutex`]；
//!   锁外快速只读查重 + 锁内复查 `action_id`。全匹配（设备/线程/路由/票据摘要/
//!   载荷摘要）→ 只读核对后投影（0 CLI）；同 ID 异载荷 → `409
//!   action_payload_conflict`；错设备/线程/路由 → `404` 零写零墓碑。
//! * **写前实时探测与防漂移**：复用共享动态资格（[`evaluate_native_queue_admission`]）
//!   与完整 [`FormalWatermark`]；进入 T2-1 写前冻结事务前复核文件戳未漂移；
//!   暂停/撤权早于提交 → 0 CLI。
//! * **写前冻结**：调用 T2-1
//!   [`freeze_native_queue_action_conn`](crate::database::dao::codex_native_queue::freeze_native_queue_action_conn)
//!   单次 `IMMEDIATE` 事务（票据消费 + 跨通道屏障 + 写权占有 + 两行登记）。
//! * **生产 CLI executor**：[`RealNativeQueueCliExecutor`] 复用 T1
//!   `host_probe_kernel::run_cli_bounded_with_timeout` 的单截止有界子进程引擎
//!   （argv 数组、同包绝对路径、`CREATE_NO_WINDOW`、10s），**不复制**回收逻辑。
//! * **结案**：`take_fail_next_settle()` 或 [`settle_native_queue_conn`] 失败 →
//!   磁盘留 `about_to_spawn`，响应 `unknown (nq_ledger_commit_failed)`；后续
//!   入口投影恒 `unknown`。
//! * **只读正式历史升级**：[`reconcile_native_queue_history`] 对
//!   `queued_waiting` / `observed_in_thread` 做**单次**只读追加段归类，按契约
//!   §2.4 单调推进 `observed_in_thread` / `replied_completed`，任何歧义落
//!   `unknown`，尾部半行维持当前阶段。
//! * **三入口统一投影**：[`project_native_queue_action`] 是首次 POST、同 ID
//!   重放与授权 GET 的唯一 JSON 形状（契约 §3.3/§3.4）。
//! * **启动恢复**：[`recover_native_queue_actions`] 调用 T2-1
//!   `recover_interrupted_native_queue_conn`，把中断遗留的 `about_to_spawn`
//!   收敛为 `unknown`，**严禁重新 spawn**。
//!
//! # 明确不做
//!
//! 本文件不直接解析 HTTP：三入口接线（`session_send_native_queue`、`api.rs`
//! 既有动作重放、`codex_ipc.rs` 授权 GET）在 T2-3 调用本模块；本文件不实现
//! 附件/审批/模型/权限/忙时排队。正文、真实线程 ID、完整命令行与票据明文绝不
//! 写日志；`codex_actions.queued_text` 在本通道恒为 `NULL`。
//!
//! 契约：`docs/engineering/specs/2026-12-06-codex-windows-native-queue-contract.md`
//! §2.2–§2.4、§3.3–§3.4、§5；计划
//! `docs/engineering/plans/2026-12-06-codex-windows-native-queue-phase1.md` T2。

#![allow(dead_code)] // 保留非 Windows 构建/测试缝的未用投影形状；Windows 生产三入口已消费。

use rusqlite::Connection;

use crate::database::dao::codex_actions::ActionRow;
#[cfg(any(windows, target_os = "macos"))]
use crate::database::dao::codex_actions::{get_row, queue_pause_conn};
use crate::database::dao::codex_native_queue::recover_interrupted_native_queue_conn;
#[cfg(any(windows, target_os = "macos"))]
use crate::database::dao::codex_native_queue::WatermarkPrecheck;
#[cfg(any(windows, target_os = "macos"))]
use crate::database::dao::codex_native_queue::{
    advance_native_queue_phase_conn, freeze_claimed_local_native_queue_action_conn,
    freeze_native_queue_action_conn, read_native_queue_action_conn,
    read_native_queue_observed_prefix_digest_conn, settle_native_queue_conn,
    NativeQueueCompletionEvidence, NativeQueueExpectedAnchor, NativeQueueFreezeOutcome,
    NativeQueueFreezeRequest, NativeQueuePhaseEvidence, NativeQueueSettleFacts,
};
#[cfg(any(windows, target_os = "macos"))]
use crate::remote::codex_native_queue::{
    candidate_enabled, candidate_scope, dual_candidate_conflict, evaluate_native_queue_admission,
    ticket_digest, NativeQueueAdmission, NativeQueueCliExecutor, NativeQueueCliOutcome,
    NativeQueueHostFacts, NativeQueueRefusal, NQ_ACTION_UNRESOLVED, NQ_CANDIDATE_CONFLICT,
    NQ_CLI_TIMEOUT, NQ_FORMAL_HISTORY_UNAVAILABLE, NQ_HOST_GENERATION_CHANGED, NQ_IPC_PREEMPTED,
    NQ_PACKAGE_CLI_UNVERIFIED, NQ_SCOPE_INVALID, NQ_TICKET_EXPIRED,
};
use crate::services::codex_desktop_ipc::types::ControlRoute;
use crate::services::codex_formal_history::FormalWatermark;

// Task 2（设计 §1/§3）：父端与隔离读者的窄 DTO 转换与 typed 调用面。
// 父端**只**造 `ReaderCall`、核 `ReaderSuccess` 变体；不实现 SQL、不持有句柄。
#[cfg(any(windows, target_os = "macos"))]
use crate::remote::codex_native_queue_identity::{NativeQueueAppThreadLocator, NqReaderError};
#[cfg(any(windows, target_os = "macos"))]
use crate::remote::codex_native_queue_reader::protocol::{
    AppendEvidence, FileId, Nullable, Watermark,
};
#[cfg(any(windows, target_os = "macos"))]
use crate::remote::codex_native_queue_reader::reader_client::WatermarkGate;

#[cfg(any(all(test, windows), all(windows, feature = "native-queue-e2e")))]
use std::path::PathBuf;
#[cfg(any(windows, target_os = "macos"))]
use std::sync::Arc;
#[cfg(any(windows, target_os = "macos"))]
use std::time::Duration;

// ============================================================
// 常量（只新增本通道的投影/原因码；已定义的复用 T1 常量）
// ============================================================

/// 投影 `status`（契约 §3.3/§6.1）。
const STATUS_NOT_SENT: &str = "desktop_native_queue_not_sent";
const STATUS_QUEUED: &str = "desktop_native_queue_queued";
const STATUS_OBSERVED: &str = "desktop_native_queue_observed";
const STATUS_REPLIED: &str = "desktop_native_queue_replied";
const STATUS_UNKNOWN: &str = "desktop_native_queue_unknown";

/// 阶段原因码（投影 `reasonCode` / 结案 `reason_code`）。
const REASON_QUEUED: &str = "nq_queued_waiting";
const REASON_OBSERVED: &str = "nq_observed_in_thread";
const REASON_REPLIED: &str = "nq_replied_completed";
const REASON_CLI_NOT_STARTED: &str = "nq_cli_not_started";
const REASON_CLI_EXIT_NONZERO: &str = "nq_cli_exit_nonzero";
const REASON_CLI_QUEUE_ID_MISSING: &str = "nq_cli_queue_id_missing";
/// 结案事务失败（磁盘保留 `about_to_spawn`；后续投影恒 `unknown`）。
const REASON_LEDGER_COMMIT_FAILED: &str = "nq_ledger_commit_failed";
/// 原生队列行存在但持久事实不可读（保守投影 `unknown`）。
const REASON_LEDGER_UNAVAILABLE: &str = "nq_ledger_unavailable";
/// 写前冻结发现写权已被撤销（0 CLI）。
const REASON_WRITE_RIGHT_REVOKED: &str = "nq_write_right_revoked";
const REASON_TURN_ABORTED: &str = "nq_turn_aborted";
const REASON_ROLLOUT_MALFORMED: &str = "nq_rollout_malformed";
const REASON_ROLLOUT_GENERATION_CHANGED: &str = "nq_rollout_generation_changed";
const REASON_ROLLOUT_PREFIX_MISMATCH: &str = "nq_rollout_prefix_mismatch";
const REASON_AMBIGUOUS_USER_MESSAGES: &str = "nq_ambiguous_user_messages";
const REASON_TURN_RELATION_UNCLEAR: &str = "nq_turn_relation_unclear";
/// 当前宿主代际不可证（探测不到完整代际串）：不得认领匹配用户记录。
const REASON_HOST_GENERATION_UNPROVEN: &str = "nq_host_generation_unproven";
/// 首次观察锚（用户末尾 / 前缀摘要 / 回合锚）已失效或不可复核。
const REASON_OBSERVED_ANCHOR_CHANGED: &str = "nq_observed_anchor_changed";
/// 冻结已提交后门 2 拒绝或取消先于 CLI：结果未知（原动作/票据/屏障保留、
/// 0 CLI、`cli_queue_id=NULL`、无锚）。
const REASON_ROLLOUT_CHANGED_AFTER_FREEZE: &str = "nq_rollout_changed_after_freeze";
/// 普通：临发复核发现已批准 CLI 对象已漂移（冻结后、CLI 未启动）：结果未知
/// （原动作 / 票据 / 屏障保留、0 CLI）。
const REASON_CLI_OBJECT_CHANGED: &str = "nq_cli_object_changed";
/// 冻结阶段的阻塞任务异常且账本里已有冻结动作行：结果未知。
const REASON_FREEZE_TASK_FAILED: &str = "nq_freeze_task_failed";

/// 对账专用的 typed 忙闲边界（设计 §4）。
///
/// `NoEvidence` 与 `Unproven` 都**不是空闲**：前者只在同样本已正向给出完整
/// 回合证据时按原阶段规则处理，后者连追加证据都不得读取；`thread_idle`
/// 兼容投影不参与判定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeQueueReconcileBusy {
    Busy,
    Idle,
    NoEvidence,
    Unproven,
}

// ============================================================
// 动作阶段与合法转移（契约 §2.3）
// ============================================================

/// 原生队列动作细分阶段（`codex_native_queue_actions.phase`）。
///
/// `codex_actions.state` 保持既有 6 态不变，本枚举只描述原生队列自身的阶段；
/// `serde` 取值与 DDL `CHECK (phase IN (...))` 逐字一致。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NativeQueuePhase {
    /// 写前事务已冻结水位与写权，正在执行唯一一次 CLI。崩溃重启必收敛为
    /// [`Self::Unknown`]，严禁再次 spawn。
    AboutToSpawn,
    /// 终态：发前拒绝，或 OS 明确证明子进程从未启动（保留草稿）。
    NotSent,
    /// 非终态：CLI exit 0 且解析到有效队列 ID；**仅表示已入队等待**。
    QueuedWaiting,
    /// 非终态：原线程 A 同代际水位后恰新增 1 条精确匹配的用户消息。
    ObservedInThread,
    /// 终态：同回合正式助手回复与 `task_complete` 已证；自动释放跨通道屏障。
    RepliedCompleted,
    /// 保守终态：结果未知（超时/非零退出/缺队列 ID/落账失败/重启中断/换代/
    /// 多条用户消息/回合关系不清）。只看不写，禁止自动升级或重发。
    Unknown,
}

impl NativeQueuePhase {
    /// 落库/下发用的稳定字符串（与 serde 输出一致）。
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::AboutToSpawn => "about_to_spawn",
            Self::NotSent => "not_sent",
            Self::QueuedWaiting => "queued_waiting",
            Self::ObservedInThread => "observed_in_thread",
            Self::RepliedCompleted => "replied_completed",
            Self::Unknown => "unknown",
        }
    }

    /// 解析持久化的阶段串；未知取值返回 `None`（调用方必须保守处理，不猜）。
    pub(crate) fn parse_str(raw: &str) -> Option<Self> {
        match raw {
            "about_to_spawn" => Some(Self::AboutToSpawn),
            "not_sent" => Some(Self::NotSent),
            "queued_waiting" => Some(Self::QueuedWaiting),
            "observed_in_thread" => Some(Self::ObservedInThread),
            "replied_completed" => Some(Self::RepliedCompleted),
            "unknown" => Some(Self::Unknown),
            _ => None,
        }
    }

    /// 终态：写后不再接受任何阶段推进。
    pub(crate) fn is_terminal(self) -> bool {
        matches!(self, Self::NotSent | Self::RepliedCompleted | Self::Unknown)
    }

    /// 合法单调转移（契约 §2.3 状态图）。
    ///
    /// * `[写前拒绝/过期封印] → not_sent` 是**直接插入**一行 `not_sent`，不是
    ///   本函数的转移（无源阶段）；
    /// * `from == to` 不视为转移（返回 `false`），调用方按幂等 no-op 处理；
    /// * 终态不发出任何转移。
    pub(crate) fn can_transition_to(self, next: Self) -> bool {
        use NativeQueuePhase::*;
        matches!(
            (self, next),
            (AboutToSpawn, NotSent | QueuedWaiting | Unknown)
                | (QueuedWaiting, ObservedInThread | RepliedCompleted | Unknown)
                | (ObservedInThread, RepliedCompleted | Unknown)
        )
    }

    /// 对外投影的保守阶段：`about_to_spawn` 绝不暴露「正在执行」给手机端，
    /// 一律按 `unknown` 呈现（契约 §2.3 HTTP 列）。
    fn projected(self) -> Self {
        match self {
            Self::AboutToSpawn => Self::Unknown,
            other => other,
        }
    }
}

// ============================================================
// 持久事实与投递结论
// ============================================================

/// 一条原生队列动作的持久事实（`codex_native_queue_actions` 行 + 冻结水位）。
///
/// 由写前冻结事务写入；读回/投影/只读核对共用同一形状，避免三入口各自拼装。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NativeQueueActionFacts {
    pub action_id: String,
    /// 票据哈希 `SHA256("tuvis/native-queue-ticket/v1\0" || token)`。
    pub ticket_digest: String,
    /// 内部原始串 `"{package_full_name}:{pid}:{create_time_100ns}"`。
    pub host_generation: String,
    /// 包版本段（包全名第二段）。
    pub package_version: String,
    /// 同包 CLI 版本。
    pub cli_version: String,
    /// 同包 CLI 绝对路径的摘要（不落完整路径）。
    pub cli_path_digest: String,
    /// 批准线程 rollout 路径的摘要（不落完整路径）。
    pub rollout_path_digest: String,
    /// 写前冻结的完整正式历史水位。
    pub watermark: FormalWatermark,
    pub phase: NativeQueuePhase,
    /// 越过写前冻结线性化点后恒为 `true`；此后永不重试、只读核对。
    pub might_have_submitted: bool,
    /// CLI 回执中的队列 ID（仅 exit 0 且解析有效时非空）。
    pub cli_queue_id: Option<String>,
    pub cli_exit_code: Option<i32>,
    /// 追加段中精确匹配的用户记录结束位置（`observed_in_thread` 起非空）。
    pub observed_user_record_end: Option<u64>,
    /// 同回合 `task_started`/`task_complete` 的 turn id（可为空）。
    pub observed_turn_id: Option<String>,
    /// 已读到对应回复时，回合完成记录的结束位置。
    pub replied_record_end: Option<u64>,
    /// 最近一次拒绝/未知的原因码。
    pub reason_code: Option<String>,
}

/// 一次投递的结论（T2-3 按以下映射生成 HTTP 响应）。
///
/// | 变体 | HTTP | 响应体 |
/// | --- | --- | --- |
/// | [`Self::Projected`] | `200` | 统一投影（首 POST / 重放 / 结算失败 / 过期票） |
/// | [`Self::PayloadConflict`] | `409` | `{"error":"action_payload_conflict"}` |
/// | [`Self::Conflict`] | `409` | `{"error":<reason>,"reasonCode":<reason>}` |
/// | [`Self::TicketInvalid`] | `404` | `nq_ticket_invalid`（零写零墓碑） |
/// | [`Self::NotFound`] | `404` | `no_action`（错设备/线程/路由；零泄露） |
/// | [`Self::Forbidden`] | `403` | 撤权设备/非批准线程上下文 |
/// | [`Self::StoreUnavailable`] | `503` | `nq_ticket_store_unavailable` |
/// | [`Self::Unavailable`] | `503` | `nq_delivery_unavailable`（非 Windows/占位） |
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NativeQueueDeliveryOutcome {
    /// 已登记（首次投递后 / 同 ID 重放 / 结算失败兜底投影）：统一投影 JSON。
    Projected(serde_json::Value),
    /// 同 ID 异载荷（`409 action_payload_conflict`，0 CLI）。
    PayloadConflict,
    /// 动态资格/写前冻结拒绝：`409` + 精确原因码（0 CLI、0 写）。
    Conflict(&'static str),
    /// 票据无效/不存在/归属不符：`404 nq_ticket_invalid`（0 写）。
    TicketInvalid,
    /// 动作不属于本设备/线程/路由：`404 no_action`（0 写、不建墓碑）。
    NotFound,
    /// 设备撤权/本机批准撤除：`403`（0 写）。
    Forbidden,
    /// 账本/票据存储不可读或写前事务失败：`503`（0 CLI）。
    StoreUnavailable,
    /// 非 Windows 或候选关闭：`503 nq_delivery_unavailable`。
    Unavailable,
}

// ============================================================
// 投递结算所有权与取消仲裁（设计 §2「取消与阻塞所有权」）
// ============================================================

/// 一次投递的取消/结算仲裁状态。
#[cfg(any(windows, target_os = "macos"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeliveryControlState {
    /// 投递仍可结算，唯一 CLI 尚未开始。
    Open,
    /// 已越过唯一 CLI 边界：结果只能按实际返回或丢失（unknown）处理。
    Executing,
    /// 取消/future 丢弃先赢：不得再启动 CLI，也不得让新结算覆盖已产生事实。
    Cancelled,
}

/// 每次派发一份的显式取消与结算所有权令牌（`Arc` 共享给阻塞闭包）。
///
/// 契约（设计 §2）：
/// * request future 被丢弃时由 [`DeliverySettlementGuard`] 的 `Drop` 置
///   `Cancelled`，**不依赖** `JoinHandle::abort`；
/// * 「投递结算」与「取消/丢弃」由本状态机有序化，二者只有一方生效：
///   `Open → Executing` 是唯一 CLI 入口，`Open → Cancelled` 是唯一取消入口；
/// * 已 `Executing` 后取消**不撤销**已开始的 CLI，结果只能按实际结果或
///   unknown 收敛（绝不宣称可重试的失败）。
#[cfg(any(windows, target_os = "macos"))]
#[derive(Debug, Clone)]
pub(crate) struct DeliveryControl(Arc<std::sync::Mutex<DeliveryControlState>>);

#[cfg(any(windows, target_os = "macos"))]
impl DeliveryControl {
    pub(crate) fn new() -> Self {
        Self(Arc::new(std::sync::Mutex::new(DeliveryControlState::Open)))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, DeliveryControlState> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 取消先赢：仅 `Open` 可被取消（返回 `true`）。
    ///
    /// 已 `Executing`（CLI 可能已提交）时返回 `false`：取消不得回撤已开始的
    /// 唯一 CLI，也不得把结果洗成可重试的失败。
    pub(crate) fn cancel(&self) -> bool {
        let mut state = self.lock();
        match *state {
            DeliveryControlState::Open => {
                *state = DeliveryControlState::Cancelled;
                true
            }
            _ => false,
        }
    }

    /// 本次派发是否已被取消（门 1/门 2 之前、CLI 之前的检查点）。
    pub(crate) fn is_cancelled(&self) -> bool {
        matches!(*self.lock(), DeliveryControlState::Cancelled)
    }

    /// 唯一 CLI 边界仲裁：只有 `Open → Executing` 允许启动 CLI。
    pub(crate) fn begin_cli(&self) -> bool {
        let mut state = self.lock();
        if matches!(*state, DeliveryControlState::Open) {
            *state = DeliveryControlState::Executing;
            true
        } else {
            false
        }
    }
}

/// 测试缝：最近一次派发的取消/结算令牌（仅测试/e2e 构建存在）。
///
/// 用途：① 在停点 hook 里模拟「客户端断流」从外部置取消；② 断言已结算后
/// 不再有残留在飞控制；③ 验证已 `Executing` 后取消不回撤 CLI 实际结果。
#[cfg(any(all(test, windows), all(windows, feature = "native-queue-e2e")))]
static PENDING_DELIVERY_CONTROL: std::sync::Mutex<Option<DeliveryControl>> =
    std::sync::Mutex::new(None);

#[cfg(any(all(test, windows), all(windows, feature = "native-queue-e2e")))]
fn install_pending_delivery_control_for_test(control: Option<DeliveryControl>) {
    *PENDING_DELIVERY_CONTROL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = control;
}

/// 读取最近一次派发的取消/结算令牌（复制；无在飞派发 = `None`）。
#[cfg(any(all(test, windows), all(windows, feature = "native-queue-e2e")))]
pub(crate) fn pending_delivery_control_for_test() -> Option<DeliveryControl> {
    PENDING_DELIVERY_CONTROL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// 从测试线程模拟「客户端断流/超时」：对最近一次派发置取消。
#[cfg(any(all(test, windows), all(windows, feature = "native-queue-e2e")))]
pub(crate) fn cancel_pending_delivery_for_test() -> bool {
    pending_delivery_control_for_test()
        .map(|control| control.cancel())
        .unwrap_or(false)
}

/// 门 1 / 门 2 的总预算（测试只读访问器：断言有界性用）。
#[cfg(all(test, windows))]
pub(crate) fn gate_total_budget_for_test(gate: WatermarkGate) -> Duration {
    gate_total_budget(gate)
}

/// 有界水位复核（测试直达：不启动 CLI，只证明等待有上界）。
#[cfg(all(test, windows))]
pub(crate) fn verify_watermark_bounded_for_test(
    thread_id: &str,
    watermark: &FormalWatermark,
    gate: WatermarkGate,
    control: &DeliveryControl,
) -> bool {
    // 既有 M1 测试入口：定位器仍从 `established()` 取（M1 包装同源）。
    let Some(locator) = established_locator(thread_id) else {
        return false;
    };
    verify_watermark_bounded(
        &locator, None, None, thread_id, watermark, gate, control, None,
    )
}

/// 冻结提交后的结算所有权。
///
/// * 正常路径必须调用 [`Self::disarm`] 后再写正式结案，`Drop` 不再兜底；
/// * request future 在 `run_queue_once(...).await` 处被丢弃（客户端断流/超时）
///   时由 `Drop` 接管：先 `cancel()`（让未开始的 CLI 被门 2 前的检查拦下），
///   再按 `unknown` 收敛。CAS 只命中 `about_to_spawn`，**绝不覆盖**已产生的
///   持久事实；已可能提交的动作恒落 `unknown`，绝不落 `not_sent`/失败。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) struct DeliverySettlementGuard {
    control: DeliveryControl,
    store: crate::remote::pairing::DeviceStore,
    action_id: String,
    now: i64,
    completed: bool,
    /// 是否已进入「冻结已提交」阶段。
    ///
    /// 默认 `true`：`new` 的既有语义就是「冻结已提交、Drop 按 unknown 收敛」。
    /// 只有普通形态在**冻结事务之前**预建守卫时显式 `mark_unfrozen()`：那时事务
    /// 尚未提交，丢弃只作废本次许可（取消让事务回滚），不写结案——否则会造出
    /// 无源动作行。
    frozen: bool,
}

#[cfg(any(windows, target_os = "macos"))]
impl DeliverySettlementGuard {
    pub(crate) fn new(
        control: DeliveryControl,
        store: crate::remote::pairing::DeviceStore,
        action_id: &str,
        now: i64,
    ) -> Self {
        Self {
            control,
            store,
            action_id: action_id.to_string(),
            now,
            completed: false,
            // 既有语义：`new` 出来的守卫代表「冻结已提交」。
            frozen: true,
        }
    }

    /// 普通形态在冻结事务**之前**预建守卫：标记为尚未冻结。
    fn mark_unfrozen(&mut self) {
        self.frozen = false;
    }

    /// 冻结事务已提交：从此丢弃按 `unknown` 收敛（保留原动作 / 票据 / 屏障）。
    fn mark_frozen(&mut self) {
        self.frozen = true;
    }

    pub(crate) fn disarm(&mut self) {
        self.completed = true;
    }
}

#[cfg(any(windows, target_os = "macos"))]
impl Drop for DeliverySettlementGuard {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        // 取消/丢弃先赢：未开始的 CLI 必须在门 2 前看到本状态。
        self.control.cancel();
        // 冻结尚未提交：本次许可作废（取消已让事务内的 `cancelled` 闭包回滚），
        // 不写结案——此时没有任何持久事实可收敛。
        if !self.frozen {
            return;
        }
        // 冻结之后的结果一律未知：保留原动作/票据/屏障，只写保守 unknown。
        let settle = NativeQueueSettleFacts {
            phase: NativeQueuePhase::Unknown,
            cli_exit_code: None,
            cli_queue_id: None,
            reason_code: Some(REASON_ROLLOUT_CHANGED_AFTER_FREEZE),
        };
        // 结算必须可靠（持久事实不能因一次锁竞争而丢失），因此用阻塞式
        // `with`（与本函数其余结算路径一致）。`Drop` 点位于 async fn 的
        // await 之间，本线程此时不持有 Store 锁，不会自死锁；仅当 `Drop`
        // 恰好发生在 unwind 中（`std::thread::panicking()`）才降级为非阻塞
        // `try_with`，避免等锁/中毒引发二次 panic 直接中止进程。
        if std::thread::panicking() {
            let action_id = self.action_id.clone();
            let now = self.now;
            let _ = self
                .store
                .try_with(|conn| settle_native_queue_conn(conn, &action_id, &settle, now));
        } else {
            let _ = self
                .store
                .with(|conn| settle_native_queue_conn(conn, &self.action_id, &settle, self.now));
        }
    }
}

// ============================================================
// 门 1 / 门 2 的总预算（调用方对本模块内等待的有界保证）
// ============================================================

/// 门 1 总预算：内部读取 1500 ms + 清退观察最多 250 ms。
#[cfg(any(windows, target_os = "macos"))]
const GATE1_TOTAL_BUDGET_MS: u64 = 1750;
/// 门 2 总预算：内部读取 2000 ms + 清退观察最多 250 ms。
#[cfg(any(windows, target_os = "macos"))]
const GATE2_TOTAL_BUDGET_MS: u64 = 2250;

#[cfg(any(windows, target_os = "macos"))]
fn gate_total_budget(gate: WatermarkGate) -> Duration {
    Duration::from_millis(match gate {
        WatermarkGate::FreezeGate1 => GATE1_TOTAL_BUDGET_MS,
        WatermarkGate::CliGate2 => GATE2_TOTAL_BUDGET_MS,
    })
}

/// 有界水位复核：本模块对 reader 的等待必须有**硬上界**（设计 §1/§2）。
///
/// `reader_client` 的内部固定预算只覆盖「已进入监督循环」的阶段；映像 pin /
/// `CreateProcess` / 传输卡死仍可能越过调用方等待上限（reader 模块的受控监督
/// 由 Task 1 负责收敛子进程）。这里把一次读取放到专用线程，父端按
/// 「内部预算 + 清退观察窗口」的总预算有界等待；超时、线程异常或取消一律
/// `false`（不可证 ⇒ 拒绝），**绝不**当作通过、绝不进入 CLI。迟到的结果被
/// 丢弃，其自身预算仍会收敛 reader 子进程。
#[cfg(any(windows, target_os = "macos"))]
#[allow(clippy::too_many_arguments)]
fn verify_watermark_bounded(
    locator: &NativeQueueAppThreadLocator,
    expected: Option<&crate::remote::codex_native_queue_reader::protocol::Expected>,
    startup: Option<crate::remote::codex_native_queue_reader::process::StartupScope>,
    thread_id: &str,
    watermark: &FormalWatermark,
    gate: WatermarkGate,
    control: &DeliveryControl,
    carried: Option<
        std::sync::Arc<dyn crate::remote::codex_native_queue_reader::reader_client::ReaderClient>,
    >,
) -> bool {
    if control.is_cancelled() {
        return false;
    }
    let thread = thread_id.to_string();
    let watermark = watermark.clone();
    let control_worker = control.clone();
    let control_parent = control.clone();
    // 按动作定位器（M1 包装从 `established()` 取，普通 dev 从 offer 取）：
    // 必须与本次线程逐字一致，否则本次许可作废（不换目标重证）。
    if locator.thread_id != thread_id {
        return false;
    }
    let locator = locator.clone();
    let expected = expected.cloned();
    let startup = startup.clone();
    // `cfg(test)`：读者端口注入缝是**线程局部**的，必须先在本线程捕获再装到
    // 工作线程（生产端口是进程级单例，无需搬运）。
    // 调用方线程已捕获的端口优先（阻塞池线程上读不到线程局部注入缝）。
    #[cfg(all(test, windows))]
    let injected = match carried.as_ref() {
        Some(client) => Some(client.clone()),
        None => crate::remote::codex_native_queue_reader::reader_client::capture_reader_client(),
    };
    let (sender, receiver) = std::sync::mpsc::channel::<bool>();
    let handle = std::thread::Builder::new()
        .name("nq-watermark-gate".to_string())
        .spawn(move || {
            #[cfg(all(test, windows))]
            if let Some(client) = injected {
                crate::remote::codex_native_queue_reader::reader_client::install_test_reader_client(
                    Some(client),
                );
            }
            let result = if control_worker.is_cancelled() {
                false
            } else {
                verify_watermark_via_reader(
                    &locator,
                    expected.as_ref(),
                    startup.clone(),
                    &thread,
                    &watermark,
                    gate,
                    carried.as_ref(),
                )
            };
            let _ = sender.send(result);
        });
    let Ok(handle) = handle else {
        return false;
    };
    match receiver.recv_timeout(gate_total_budget(gate)) {
        Ok(result) => {
            // 结果返回前已取消：本次许可作废（取消先赢，不当作通过）。
            let result = result && !control_parent.is_cancelled();
            let _ = handle.join();
            result
        }
        // 超预算 ⇒ 不可证 ⇒ 拒绝。工作线程自行收敛，句柄丢弃即分离。
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => false,
        // 工作线程 panic：一律保守拒绝。测试构建把 panic 继续抛给测试线程
        // （脚本替身的断言不得被 `recv_timeout` 吞成一次普通拒绝）；生产构建
        // 不向请求路径传播 panic（只按「不可证」拒绝）。
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            if let Err(payload) = handle.join() {
                #[cfg(all(test, windows))]
                std::panic::resume_unwind(payload);
                #[cfg(not(all(test, windows)))]
                let _ = payload;
            }
            false
        }
    }
}

// ============================================================
// 一次投递（契约 §5.2 线性化时序）
// ============================================================

/// 进程内按 `thread_id` 的单飞写锁（跨请求串行化同一原线程 A 的投递）。
#[cfg(any(windows, target_os = "macos"))]
fn delivery_thread_lock(thread_id: &str) -> std::sync::Arc<tokio::sync::Mutex<()>> {
    use std::sync::{Arc, Mutex, OnceLock};
    type ThreadLocks = Mutex<std::collections::HashMap<String, Arc<tokio::sync::Mutex<()>>>>;
    static LOCKS: OnceLock<ThreadLocks> = OnceLock::new();
    let mut guard = LOCKS
        .get_or_init(|| Mutex::new(std::collections::HashMap::new()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard
        .entry(thread_id.to_string())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

/// 一次原生队列投递（T2 的线性化编排入口）。
///
/// 契约 §5.2：既有动作只读查重 → 线程单飞写锁 → 写前实时探测 → 写前冻结事务
/// → 唯一一次 CLI → 结案 CAS。由 `session_send_native_queue` 在入口/票据/资格
/// 前置检查之后调用（T2-3）。
#[cfg(any(windows, target_os = "macos"))]
#[allow(clippy::too_many_arguments)]
pub(crate) async fn deliver_native_queue(
    st: &crate::remote::server::RemoteState,
    device_id: &str,
    thread_id: &str,
    session: &crate::session::Session,
    action_id: &str,
    action_ticket: Option<&str>,
    raw_text: &str,
    now: i64,
) -> NativeQueueDeliveryOutcome {
    deliver_native_queue_with(
        st,
        device_id,
        thread_id,
        session,
        action_id,
        action_ticket,
        raw_text,
        now,
        DeliveryEntry::Candidate,
        // 与请求时钟同源：以 `now` 为基点、叠加单调流逝。这样注入时钟的测试
        // 语义（票据到期等）不会被 `Utc::now()` 绕过，生产下与 UTC 实际一致。
        //
        // 注：Candidate 分支当前直接用 `st.now_source` 执行冻结，**不消费**本参数
        // （M1 语义逐字不变）；它只服务 Ordinary 分支的冻结事务实时时钟。
        advancing_clock(now),
    )
    .await
}

/// 由「请求时刻 + 单调流逝」构造可跨线程共享的业务时钟。
///
/// 用途：冻结事务必须与请求同一时间基准（测试会注入时钟），但事务内又要能读到
/// 「现在」而不是请求早期的固定值。以 `base` 为原点叠加单调毫秒即可同时满足。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn advancing_clock(base: i64) -> std::sync::Arc<dyn Fn() -> i64 + Send + Sync> {
    // 起点必须在**构造闭包时**取一次（`Instant::now()`），不能在闭包里再取另一个
    // 静态原点——那样两次 `get_or_init` 拿到同一个 `Instant`，差值恒为 0，
    // 时钟就永远停在 `base`（到期判定永不推进）。
    let start = std::time::Instant::now();
    std::sync::Arc::new(move || {
        let elapsed = start.elapsed().as_millis().min(i64::MAX as u128) as i64;
        base.saturating_add(elapsed).max(base)
    })
}

#[cfg(all(
    any(windows, target_os = "macos"),
    any(feature = "codex-native-queue-core", all(debug_assertions, test))
))]
type OrdinaryHeldCli = crate::remote::ordinary_dev_native_send::probe::HeldCli;
#[cfg(not(all(
    any(windows, target_os = "macos"),
    any(feature = "codex-native-queue-core", all(debug_assertions, test))
)))]
type OrdinaryHeldCli = ();

#[cfg(any(windows, target_os = "macos"))]
async fn delivery_blocking<T, F>(work: F) -> Result<T, ()>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(work).await.map_err(|_| ())
}

/// 投递入口形态：决定**入口许可**来源，共用内核逐字不变。
///
/// * `Candidate`：M1 候选（既有包装）。入口许可 = `candidate_enabled()` 单例、
///   双开互斥、候选 scope、隔离根批准设备——与 M1 历史行为逐字一致。
/// * `Ordinary`：普通 Windows dev（计划 Task 4）。入口许可已由调用方按动作证明
///   （真票 + 内存 offer + 设备/目标/代际/到期逐项核对）；这里**不**读 M1 单例、
///   不查候选 scope、不读隔离根批准文件，只保留设备吊销复核与共用写链。
#[cfg(any(windows, target_os = "macos"))]
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub(crate) enum DeliveryEntry {
    Candidate,
    /// 普通 Windows dev：入口已按动作证明（真票 + offer + 认可根），并把该动作的
    /// 定位器与 `Expected` 显式交给内核——内核**不再**回查内存簿（offer 在入口
    /// 已消费），也不读 M1 单例或全局 `Expected` 槽。
    #[cfg(all(
        any(windows, target_os = "macos"),
        any(feature = "codex-native-queue-core", all(debug_assertions, test))
    ))]
    Ordinary {
        locator: NativeQueueAppThreadLocator,
        expected: crate::remote::codex_native_queue_reader::protocol::Expected,
        /// P0-1：本次动作的私有启动范围（逐次下传，不写全局槽）。
        startup: crate::remote::codex_native_queue_reader::process::StartupScope,
        /// Task 3 B1：签票时冻结的**真实观测**能力快照（单飞锁内复核用）。
        capability: crate::remote::ordinary_dev_native_send::OrdinaryCapabilitySnapshot,
    },
}

/// 共用执行内核（未决屏障、两道水位、唯一写入边界、结案 CAS）。
///
/// 2026-12-10（计划 Task 4 Step 3）：把入口许可从执行内核中抽离，避免普通 dev
/// 「翻 `candidate_enabled()` 混进 M1 分支」或抄第二套执行器。`M1` 包装
/// [`deliver_native_queue`] 保持原路径与回执。
#[cfg(any(windows, target_os = "macos"))]
#[allow(clippy::too_many_arguments)]
pub(crate) async fn deliver_native_queue_with(
    st: &crate::remote::server::RemoteState,
    device_id: &str,
    thread_id: &str,
    session: &crate::session::Session,
    action_id: &str,
    action_ticket: Option<&str>,
    raw_text: &str,
    now: i64,
    entry: DeliveryEntry,
    // 冻结事务内要**实时**读取的业务时钟（与请求同一来源；测试可注入推进时钟）。
    // 不直接读 `st.now_source`：它是 `Box<dyn Fn>`，无法移入 `'static` 阻塞闭包，
    // 由调用方包装成可跨线程共享的形式。
    clock: std::sync::Arc<dyn Fn() -> i64 + Send + Sync>,
) -> NativeQueueDeliveryOutcome {
    deliver_native_queue_action_inner(
        st,
        device_id,
        thread_id,
        session,
        action_id,
        action_ticket,
        raw_text,
        now,
        entry,
        clock,
        false,
    )
    .await
}

#[cfg(all(
    any(windows, target_os = "macos"),
    any(feature = "codex-native-queue-core", all(debug_assertions, test))
))]
#[allow(clippy::too_many_arguments)]
pub(crate) async fn deliver_ordinary_local_queued_action(
    st: &crate::remote::server::RemoteState,
    device_id: &str,
    thread_id: &str,
    session: &crate::session::Session,
    action_id: &str,
    raw_text: &str,
    now: i64,
    entry: DeliveryEntry,
    clock: std::sync::Arc<dyn Fn() -> i64 + Send + Sync>,
) -> NativeQueueDeliveryOutcome {
    deliver_native_queue_action_inner(
        st, device_id, thread_id, session, action_id, None, raw_text, now, entry, clock, true,
    )
    .await
}

#[cfg(any(windows, target_os = "macos"))]
#[allow(clippy::too_many_arguments)]
async fn deliver_native_queue_action_inner(
    st: &crate::remote::server::RemoteState,
    device_id: &str,
    thread_id: &str,
    session: &crate::session::Session,
    action_id: &str,
    action_ticket: Option<&str>,
    raw_text: &str,
    now: i64,
    entry: DeliveryEntry,
    clock: std::sync::Arc<dyn Fn() -> i64 + Send + Sync>,
    claimed_local: bool,
) -> NativeQueueDeliveryOutcome {
    // [1] 入口静态校验的另一半（文本/线程/路由已由 HTTP 层完成）：
    //     票据缺失无法证明与既有动作同一原票 → 后续按 404 处理。
    let digest = if claimed_local {
        sha256_hex(action_id.as_bytes())
    } else {
        let Some(token) = action_ticket.filter(|value| !value.is_empty()) else {
            return NativeQueueDeliveryOutcome::TicketInvalid;
        };
        ticket_digest(token)
    };
    let payload_hash = sha256_hex(raw_text.as_bytes());

    // [1.5] 每次派发的显式取消/结算仲裁状态（设计 §2「取消与阻塞所有权」）。
    // request future 被丢弃时置 `Cancelled`，与结算只有一方生效；不用
    // `JoinHandle::abort` 冒充停止证据。
    let control = DeliveryControl::new();
    #[cfg(any(all(test, windows), all(windows, feature = "native-queue-e2e")))]
    install_pending_delivery_control_for_test(Some(control.clone()));

    // [2] 锁外快速只读查重（0 CLI）。`Pending`（about_to_spawn）必须进锁等待
    //     在飞投递结案后再复查，不能直接拿中间态投影。
    if !claimed_local {
        match fast_check_existing(
            st,
            device_id,
            thread_id,
            action_id,
            &digest,
            &payload_hash,
            now,
        ) {
            FastCheck::Absent | FastCheck::Pending(_) => {}
            other => return other.into_outcome(),
        }
    }

    // [3] 线程 A 单飞写锁：并发双 POST 的后到者在锁内复查时命中既有行。
    let lock = delivery_thread_lock(thread_id);
    let _guard = lock.lock().await;
    if !claimed_local {
        match fast_check_existing(
            st,
            device_id,
            thread_id,
            action_id,
            &digest,
            &payload_hash,
            now,
        ) {
            FastCheck::Absent => {}
            // 锁内仍 about_to_spawn：没有在飞投递（重启中断/结案失败），按持久事实
            // 诚实投影 unknown；绝不重跑 CLI。
            other => return other.into_outcome(),
        }
    }

    // 入口许可：M1 候选形态保留原三段检查；普通形态的入口许可已由调用方按动作
    // 证明（真票 + offer），这里只保留**设备吊销复核**（共用写链的安全底线）。
    let candidate_entry = matches!(entry, DeliveryEntry::Candidate);
    // P0-2：IPC 抢占**只属于 M1 候选**。普通实例没有候选线程环境，向 M1 要键
    // 必然失败（`resolve_native_queue_ipc_key` 在冻结事务之前就拒），因此普通
    // 形态**不得**走这一步；它已由自己的绑定证明目标。
    if candidate_entry {
        match crate::remote::codex_ipc::resolve_native_queue_ipc_key(st, session) {
            Ok(key) => {
                let ipc = crate::remote::codex_native_queue::nq_ipc_send_admission(st, &key).await;
                if ipc.verified || ipc.stale || !ipc.pending_empty || ipc.runtime_status == "active"
                {
                    return NativeQueueDeliveryOutcome::Conflict(NQ_IPC_PREEMPTED);
                }
            }
            Err(code) if code == crate::remote::codex_ipc::CANDIDATE_SEND_ROUTE_CHANGED => {}
            Err(_) => return NativeQueueDeliveryOutcome::Forbidden,
        }
    }
    if candidate_entry {
        if !candidate_enabled() {
            return NativeQueueDeliveryOutcome::Unavailable;
        }
        if dual_candidate_conflict() {
            return NativeQueueDeliveryOutcome::Conflict(NQ_CANDIDATE_CONFLICT);
        }
        // 线程白名单：静态入口已拒绝越界线程；此处纵深防御零写。
        match candidate_scope() {
            Ok(scope) if scope.allows(thread_id) => {}
            Ok(_) => return NativeQueueDeliveryOutcome::NotFound,
            Err(_) => return NativeQueueDeliveryOutcome::Conflict(NQ_SCOPE_INVALID),
        }
        // 本机批准（撤权早于提交 → 0 CLI、0 写）。
        if crate::remote::codex_native_queue::approved_device_for_store(&st.store).as_deref()
            != Some(device_id)
        {
            return NativeQueueDeliveryOutcome::Forbidden;
        }
    } else {
        // 普通形态：设备仍须有效且未吊销（冻结事务内还会再核一次）。
        //
        // 时间必须与请求同一来源（`now` 来自调用方业务时钟；测试会注入推进它）。
        // 这里若改写 `Utc::now()`，注入时钟的测试就会出现「前置用系统时间、
        // 事务用注入时间」的三重时钟不一致。
        let valid = st
            .store
            .with(|conn| crate::remote::pairing::device_valid(conn, device_id, now));
        if !valid {
            return NativeQueueDeliveryOutcome::Forbidden;
        }
    }
    // 按动作定位器：入口许可的唯一"已证明目标"来源。
    // * `Candidate`：既有 M1 单例（行为逐字不变）；
    // * `Ordinary`：调用方已按动作证明（真票 + offer + 认可根），这里从内存簿
    //   取同一动作的 `Expected` 重建定位器——**不**读 M1 单例。
    let locator = match &entry {
        DeliveryEntry::Candidate => match established_locator(thread_id) {
            Some(locator) => locator,
            None => return NativeQueueDeliveryOutcome::Unavailable,
        },
        #[cfg(all(
            any(windows, target_os = "macos"),
            any(feature = "codex-native-queue-core", all(debug_assertions, test))
        ))]
        DeliveryEntry::Ordinary { locator, .. } => {
            // 入口交来的定位器必须与本次线程逐字一致（不换目标）。
            if locator.thread_id != thread_id {
                return NativeQueueDeliveryOutcome::Unavailable;
            }
            locator.clone()
        }
    };
    // 普通形态的 `Expected` / `StartupScope`（按动作持有；`Candidate` 为 `None`
    // = 走全局槽，M1 行为逐字不变）。
    let ordinary_expected: Option<crate::remote::codex_native_queue_reader::protocol::Expected> =
        match &entry {
            DeliveryEntry::Candidate => None,
            #[cfg(all(
                any(windows, target_os = "macos"),
                any(feature = "codex-native-queue-core", all(debug_assertions, test))
            ))]
            DeliveryEntry::Ordinary { expected, .. } => Some(expected.clone()),
        };
    let ordinary_startup: Option<crate::remote::codex_native_queue_reader::process::StartupScope> =
        match &entry {
            DeliveryEntry::Candidate => None,
            #[cfg(all(
                any(windows, target_os = "macos"),
                any(feature = "codex-native-queue-core", all(debug_assertions, test))
            ))]
            DeliveryEntry::Ordinary { startup, .. } => Some(startup.clone()),
        };
    // 普通：单飞锁内核对（同一能力门单趟重观测 + typed Idle）。
    //
    // 进程 / reader 的同步调用全部在有界阻塞边界内完成，绝不占住 async worker。
    // 核对由**单趟采集**给出：宿主代际、两个实测版本与已批准 CLI 对象同源，
    // 且都与签票时冻结的快照一致；任一漂移 ⇒ 拒绝原票、零写、零 CLI。
    #[cfg(all(
        any(windows, target_os = "macos"),
        any(feature = "codex-native-queue-core", all(debug_assertions, test))
    ))]
    let ordinary_fresh =
        if let (DeliveryEntry::Ordinary { capability, .. }, Some(expected), Some(startup)) = (
            &entry,
            ordinary_expected.as_ref(),
            ordinary_startup.as_ref(),
        ) {
            let capability = capability.clone();
            let expected = expected.clone();
            let startup = startup.clone();
            let lock_thread = thread_id.to_string();
            // 读者端口是线程局部注入缝：必须在移入阻塞边界**之前**捕获。
            let lock_client = crate::remote::codex_native_queue_identity::capture_reader_port();
            let checked = delivery_blocking(move || {
                ordinary_lock_check(&capability, &expected, &startup, &lock_thread, lock_client)
            })
            .await;
            match checked {
                Ok(Ok(fresh)) => Some(fresh),
                Ok(Err(outcome)) => return outcome,
                Err(()) => return NativeQueueDeliveryOutcome::Conflict(NQ_PACKAGE_CLI_UNVERIFIED),
            }
        } else {
            None
        };
    // 暂停早于冻结：暂停行在场 → 0 写、0 CLI（保留草稿）。
    match st.store.with(|conn| queue_pause_conn(conn, thread_id)) {
        Ok(None) => {}
        Ok(Some(_)) => return NativeQueueDeliveryOutcome::Conflict("queue_paused"),
        Err(_) => return NativeQueueDeliveryOutcome::StoreUnavailable,
    }

    // [4] 写前准入事实（不持 SQLite 事务）。
    //
    // * `Candidate`：完整 M1 准入（忙闲/历史/IPC 全用既有事实，逐字不变）；
    // * `Ordinary`：准入事实与 CLI 对象取自锁内核对的**同一趟**重观测快照，
    //   不再重复采集，也不接收任何未经能力门批准的路径。忙闲与完整水位已由
    //   按动作绑定现场取证，且冻结事务内的门 1 / 门 2 会再证一次。
    let (admission, cli_path, ordinary_cli) = if candidate_entry {
        let facts = probe_host_facts(thread_id).await;
        let admission = match evaluate_native_queue_admission(thread_id, &facts) {
            Ok(admission) => admission,
            Err(NativeQueueRefusal::IpcPreempted) => {
                return NativeQueueDeliveryOutcome::Conflict(NQ_IPC_PREEMPTED)
            }
            Err(refusal) => return NativeQueueDeliveryOutcome::Conflict(refusal.code()),
        };
        let Some(cli_path) = facts.cli_path.clone() else {
            return NativeQueueDeliveryOutcome::Conflict(
                NativeQueueRefusal::CliNotInPackage.code(),
            );
        };
        (admission, cli_path, None)
    } else {
        #[cfg(all(
            any(windows, target_os = "macos"),
            any(feature = "codex-native-queue-core", all(debug_assertions, test))
        ))]
        {
            let Some(fresh) = ordinary_fresh.as_ref() else {
                return NativeQueueDeliveryOutcome::Conflict(NQ_PACKAGE_CLI_UNVERIFIED);
            };
            let approved = fresh.approved_cli.clone();
            (
                NativeQueueAdmission {
                    host_generation: fresh.host_generation.clone(),
                    package_version: fresh.package_version.clone(),
                    cli_version: fresh.cli_version.clone(),
                },
                approved.path.clone(),
                Some(approved),
            )
        }
        #[cfg(not(all(
            any(windows, target_os = "macos"),
            any(feature = "codex-native-queue-core", all(debug_assertions, test))
        )))]
        {
            return NativeQueueDeliveryOutcome::Conflict(NQ_PACKAGE_CLI_UNVERIFIED);
        }
    };
    // 完整水位捕获（独立 `CaptureWatermarkA`，父端不自己开 rollout）。
    // 捕获之后**不再做事务外第三次快核**（设计 §1）：基线只能由门 1 / 门 2
    // 在各自位置重证，漂移后绝不「更新基线再投」。
    // 普通：reader 子进程的同步等待在有界阻塞边界内完成。
    let captured = match ordinary_expected.as_ref() {
        Some(expected) => {
            let expected = expected.clone();
            let startup = ordinary_startup.clone();
            let locator = locator.clone();
            let client = crate::remote::codex_native_queue_identity::capture_reader_port();
            delivery_blocking(move || match client {
                Some(client) => locator
                    .capture_watermark_with_expected(&client, &expected, startup)
                    .ok()
                    .and_then(|watermark| formal_watermark_from_protocol(&watermark)),
                None => None,
            })
            .await
            .ok()
            .flatten()
        }
        None => capture_formal_watermark(&locator, thread_id),
    };
    let Some(watermark) = captured else {
        return NativeQueueDeliveryOutcome::Conflict(NQ_FORMAL_HISTORY_UNAVAILABLE);
    };
    let cli_path_digest = sha256_hex(cli_path.to_string_lossy().as_bytes());
    let rollout_path_digest = rollout_identity_digest(&watermark);
    let device_name = st
        .store
        .with(|conn| crate::remote::pairing::device_name(conn, device_id));

    // 测试可在动态准入完成后暂停，构造冻结前的并发时序。
    #[cfg(any(test, feature = "native-queue-e2e"))]
    run_test_before_freeze_hook();

    // 冻结前建立**取消令牌**：请求 future 在冻结期间被丢弃时必须有人通知事务回滚
    //（否则事务里的 `cancelled` 检查看不到取消）。它只负责取消——未冻结时 Drop
    // 不写结案。
    let mut cancel_token =
        DeliverySettlementGuard::new(control.clone(), st.store.clone(), action_id, now);
    cancel_token.mark_unfrozen();
    // [5] 写前冻结单次 IMMEDIATE 事务（线性化点；任一失败整事务回滚）。
    //
    // * M1 候选：原地执行，时序逐字不变；
    // * 普通：事务整段放进有界阻塞边界（绝不占住 async worker），且**不**在事务内
    //   等 reader（门 1 已前置到事务外）。阻塞线程自持结算责任：提交成 `Frozen`
    //   就立即转「已冻结」并随结果交还，接收方消失时随返回值析构按 unknown 收敛，
    //   因此「提交后、外层收到前」这段窗口也不会留下无人结算的动作行。
    //   阻塞任务异常时无法分辨事务已整体提交还是整体回滚：只读核对账本后保守
    //   收敛（见 `settle_unknown_or_store_unavailable`）。
    // 普通形态：**事务外**先跑门 1（真 reader 水位复核）。
    //
    // 为什么必须在事务外：SQLite 的 `IMMEDIATE` 写事务会持数据库写锁与全局 Store
    // 锁，而 `VerifyWatermarkA` 要起 reader 子进程并同步等待（最长
    // `GATE1_TOTAL_BUDGET_MS`）。把子进程留在事务内，等于持库锁等进程，会放大所有
    // 并发请求的延迟。因此普通形态改成「事务外门 1 + 事务内受限校验」：事务内只
    // 校验该结论的绑定身份与时效（见 `WatermarkPrecheck`），执行前另有门 2。
    //
    // M1 / 专用 dev 不走这一步（`watermark_current` 仍在事务内，逐字不变）。
    let freeze_precheck = if candidate_entry {
        None
    } else {
        let gate_locator = locator.clone();
        let gate_expected = ordinary_expected.clone();
        let gate_startup = ordinary_startup.clone();
        let gate_thread = thread_id.to_string();
        let gate_watermark = watermark.clone();
        let gate_control = control.clone();
        let gate_client = crate::remote::codex_native_queue_identity::capture_reader_port();
        let gate_host_generation = admission.host_generation.clone();
        // 预检完成时刻必须在**阻塞闭包内**、`verify_watermark_bounded` 返回后
        // 立即采样：若放到外层 `.await` 之后，阻塞任务返回与外层恢复调度之间的
        // 延迟会被漏计，陈旧窗口就不再兑现。
        let gate = delivery_blocking(move || {
            if gate_control.is_cancelled() {
                return (false, 0u64);
            }
            let passed = verify_watermark_bounded(
                &gate_locator,
                gate_expected.as_ref(),
                gate_startup,
                &gate_thread,
                &gate_watermark,
                WatermarkGate::FreezeGate1,
                &gate_control,
                gate_client,
            );
            (
                passed,
                crate::database::dao::codex_native_queue::monotonic_ms(),
            )
        })
        .await
        .unwrap_or((false, 0));
        let (passed, checked_at_mono_ms) = gate;
        // 取消先赢或复核失败：不进入冻结事务（零写、零票据登记、零 CLI）。
        if !passed {
            return NativeQueueDeliveryOutcome::Conflict(NQ_FORMAL_HISTORY_UNAVAILABLE);
        }
        Some(FreezePrecheck {
            passed: true,
            host_generation: gate_host_generation,
            thread_id: thread_id.to_string(),
            checked_at_mono_ms,
            max_age_ms: GATE1_TOTAL_BUDGET_MS + GATE2_TOTAL_BUDGET_MS,
        })
    };
    let owned = OwnedFreezeArgs {
        action_id: action_id.to_string(),
        device_id: device_id.to_string(),
        device_name: device_name.clone(),
        thread_id: thread_id.to_string(),
        digest: digest.clone(),
        payload_hash: payload_hash.clone(),
        admission: NativeQueueAdmission {
            host_generation: admission.host_generation.clone(),
            package_version: admission.package_version.clone(),
            cli_version: admission.cli_version.clone(),
        },
        cli_path_digest: cli_path_digest.clone(),
        rollout_path_digest: rollout_path_digest.clone(),
        watermark: watermark.clone(),
        now,
        locator: locator.clone(),
        expected: ordinary_expected.clone(),
        startup: ordinary_startup.clone(),
        control: control.clone(),
        precheck: freeze_precheck,
        claimed_local,
    };
    let (freeze, mut settlement) = if candidate_entry {
        // M1：同一 async 线程内同步执行，冻结与结算之间没有 await，交接窗口不存在。
        //
        // 结算责任**只**在结果确实是 `Ok(Frozen(_))` 时取得（见下方 `match`）：
        // 非冻结结果（Existing / Cancelled / DeviceRefused / TicketInvalid /
        // WatermarkChanged 等）不得写任何结案 CAS，否则可能干扰真正持有该动作
        // 的结算方。
        let result = owned.run(&st.store, &*st.now_source);
        let mut guard =
            DeliverySettlementGuard::new(control.clone(), st.store.clone(), action_id, now);
        guard.mark_unfrozen();
        if matches!(result, Ok(NativeQueueFreezeOutcome::Frozen(_))) {
            guard.mark_frozen();
        }
        (result, guard)
    } else {
        // 普通：外层取消令牌**保持有效到阻塞结果交接完成之后**（见下方
        // `cancel_token.disarm()`）。它负责「冻结期间请求被丢弃 ⇒ 通知事务回滚」；
        // 阻塞任务内部的守卫负责「提交后无人接收 ⇒ 按 unknown 收敛」。两者共享
        // 同一个 `DeliveryControl`，职责不同，都不能提前解除。
        // `st` 是借用：闭包移入 Store 克隆与**同一业务时钟**（冻结事务内必须
        // 实时读取：票据到期、设备时效都要按事务内现采时间判定，不能用请求早期
        // 的固定快照）。生产 `now_source` 是 `Utc::now()`；测试可注入推进时钟。
        let freeze_store = st.store.clone();
        let freeze_clock = clock.clone();

        let settle_store = st.store.clone();
        let settle_control = control.clone();
        let settle_action = action_id.to_string();
        let handoff = delivery_blocking(move || {
            // 结算责任归阻塞线程：提交成 `Frozen` 立即转「已冻结」，随结果交还。
            let mut guard =
                DeliverySettlementGuard::new(settle_control, settle_store, &settle_action, now);
            guard.mark_unfrozen();
            let result = owned.run(&freeze_store, &*freeze_clock);
            if matches!(result, Ok(NativeQueueFreezeOutcome::Frozen(_))) {
                guard.mark_frozen();
            }
            (result, guard)
        })
        .await;
        // 结果已交接：外层取消令牌的职责到此为止（后续取消由结算守卫 Drop 负责）。
        // 若请求在 `.await` 期间被丢弃，本行不会执行，`cancel_token` 的 Drop 仍会
        // `cancel()`，从而让事务内的取消检查看到事实并回滚。
        cancel_token.disarm();
        match handoff {
            Ok(pair) => pair,
            // 阻塞任务异常：按账本事实保守收敛后直接对外返回。
            Err(()) => return settle_unknown_or_store_unavailable(st, action_id),
        }
    };
    let frozen = match freeze {
        Err(_) => return NativeQueueDeliveryOutcome::StoreUnavailable,
        Ok(NativeQueueFreezeOutcome::Frozen(frozen)) => frozen,
        // 冻结事务的取消仲裁：事务内首次观察取消 ⇒ 整事务回滚（无票据登记、
        // 无动作行、无屏障，0 CLI）。区分「取消」与「真水位失败」给脱敏诊断；
        // 对外仍是同一保守拒绝（无持久事实可重放）。
        Ok(NativeQueueFreezeOutcome::Cancelled) => {
            return NativeQueueDeliveryOutcome::Conflict(NQ_FORMAL_HISTORY_UNAVAILABLE)
        }
        Ok(NativeQueueFreezeOutcome::Existing(_)) => {
            // 并发后到者：重新按同一幂等判据投影。
            return match fast_check_existing(
                st,
                device_id,
                thread_id,
                action_id,
                &digest,
                &payload_hash,
                now,
            ) {
                FastCheck::Absent => NativeQueueDeliveryOutcome::NotFound,
                other => other.into_outcome(),
            };
        }
        Ok(NativeQueueFreezeOutcome::DeviceRefused) => {
            return NativeQueueDeliveryOutcome::Forbidden
        }
        Ok(NativeQueueFreezeOutcome::TicketInvalid) => {
            return NativeQueueDeliveryOutcome::TicketInvalid
        }
        Ok(NativeQueueFreezeOutcome::TicketExpired) => {
            return NativeQueueDeliveryOutcome::Projected(project_not_sent(
                action_id,
                NQ_TICKET_EXPIRED,
            ));
        }
        Ok(NativeQueueFreezeOutcome::HostGenerationChanged) => {
            return NativeQueueDeliveryOutcome::Conflict(NQ_HOST_GENERATION_CHANGED)
        }
        Ok(NativeQueueFreezeOutcome::PackageCliUnverified) => {
            return NativeQueueDeliveryOutcome::Conflict(NQ_PACKAGE_CLI_UNVERIFIED)
        }
        Ok(NativeQueueFreezeOutcome::BarrierPresent) => {
            return NativeQueueDeliveryOutcome::Conflict(NQ_ACTION_UNRESOLVED)
        }
        Ok(NativeQueueFreezeOutcome::ClaimRefused) => {
            return NativeQueueDeliveryOutcome::Conflict(REASON_WRITE_RIGHT_REVOKED)
        }
        Ok(NativeQueueFreezeOutcome::QueuePaused) => {
            return NativeQueueDeliveryOutcome::Conflict("queue_paused")
        }
        Ok(NativeQueueFreezeOutcome::WatermarkChanged) => {
            return NativeQueueDeliveryOutcome::Conflict(NQ_FORMAL_HISTORY_UNAVAILABLE)
        }
    };

    // rollout 文件与 SQLite 事务无法原子提交。T5 以前提「A 已加载、空闲且
    // 无并行本机发稿」控制剩余窗口；冻结后发现任何水位变化均收敛为 unknown，
    // 不执行 CLI，也不把新增记录归属于本动作。
    #[cfg(any(all(test, windows), all(windows, feature = "native-queue-e2e")))]
    run_test_after_freeze_hook();
    // 冻结已提交：结算所有权已在阻塞线程内转入「已知冻结」并随结果交还（普通），
    // 或本来就是已冻结语义（M1）。request future 若在 `run_queue_once(...).await`
    // 处被丢弃（客户端断流/超时），guard 的 `Drop` 先 `cancel()`（让尚未开始的 CLI
    // 在门 2 前被拦下），再按 unknown 收敛；CAS 只命中 `about_to_spawn`，
    // 绝不覆盖已产生的事实。
    // 门 2 之前的取消检查：取消先赢 ⇒ 不启动 CLI，原动作/票据/屏障保留，
    // 按「结果未知」收敛（绝不落 not_sent/可重试失败）。冻结后必落 `unknown`
    // 且 0 CLI 的唯一冷却分支。
    if control.is_cancelled() {
        let reason = REASON_ROLLOUT_CHANGED_AFTER_FREEZE;
        let settle = NativeQueueSettleFacts {
            phase: NativeQueuePhase::Unknown,
            cli_exit_code: None,
            cli_queue_id: None,
            reason_code: Some(reason),
        };
        let settled = st
            .store
            .with(|conn| settle_native_queue_conn(conn, action_id, &settle, (st.now_source)()));
        settlement.disarm();
        return match settled {
            Ok(_) => reload_projection(st, action_id).unwrap_or_else(|| {
                NativeQueueDeliveryOutcome::Projected(project_frozen_failure(&frozen.facts, reason))
            }),
            Err(_) => NativeQueueDeliveryOutcome::Projected(project_frozen_failure(
                &frozen.facts,
                REASON_LEDGER_COMMIT_FAILED,
            )),
        };
    }
    // 普通：冻结后**受控持有**已批准的 CLI 对象，直到进程创建完成。
    //
    // 持有句柄只共享读：持有期间他人不得改写 / 删除该对象，门 2（最长数秒）与
    // 进程创建之间的替换窗口由此闭合。取得位置在冻结之后、门 2 之前；受控打开
    // 失败或身份漂移 ⇒ 冻结后 unknown + `nq_cli_object_changed`：零 CLI、原动作 /
    // 票据 / 屏障保留。
    #[cfg(all(
        any(windows, target_os = "macos"),
        any(feature = "codex-native-queue-core", all(debug_assertions, test))
    ))]
    let held_cli: Option<OrdinaryHeldCli> = match ordinary_cli.as_ref() {
        Some(approved) => {
            let wanted = approved.clone();
            let held = delivery_blocking(move || {
                crate::remote::ordinary_dev_native_send::probe::hold_approved_cli(&wanted)
            })
            .await
            .ok()
            .flatten();
            match held {
                Some(held) => Some(held),
                None => {
                    let reason = REASON_CLI_OBJECT_CHANGED;
                    let settle = NativeQueueSettleFacts {
                        phase: NativeQueuePhase::Unknown,
                        cli_exit_code: None,
                        cli_queue_id: None,
                        reason_code: Some(reason),
                    };
                    let settled = st.store.with(|conn| {
                        settle_native_queue_conn(conn, action_id, &settle, (st.now_source)())
                    });
                    settlement.disarm();
                    return match settled {
                        Ok(_) => reload_projection(st, action_id).unwrap_or_else(|| {
                            NativeQueueDeliveryOutcome::Projected(project_frozen_failure(
                                &frozen.facts,
                                reason,
                            ))
                        }),
                        Err(_) => NativeQueueDeliveryOutcome::Projected(project_frozen_failure(
                            &frozen.facts,
                            REASON_LEDGER_COMMIT_FAILED,
                        )),
                    };
                }
            }
        }
        None => None,
    };
    #[cfg(not(all(
        any(windows, target_os = "macos"),
        any(feature = "codex-native-queue-core", all(debug_assertions, test))
    )))]
    let held_cli: Option<OrdinaryHeldCli> = {
        let _: Option<()> = ordinary_cli;
        None
    };
    // 受控持有的所有权交给执行闭包：门 2 与唯一 CLI 在**同一个**阻塞任务里，
    // 句柄由真正创建进程的线程持有到 `exec_queue` 返回。request future 在等待
    // 期间被丢弃时，外层不再持有句柄，阻塞任务仍持有它直到进程创建完成。
    let outcome = run_queue_once(
        locator.clone(),
        ordinary_expected.clone(),
        ordinary_startup.clone(),
        cli_path,
        thread_id,
        raw_text,
        watermark,
        control.clone(),
        held_cli,
    )
    .await;
    let Some(outcome) = outcome else {
        let reason = REASON_ROLLOUT_CHANGED_AFTER_FREEZE;
        let settle = NativeQueueSettleFacts {
            phase: NativeQueuePhase::Unknown,
            cli_exit_code: None,
            cli_queue_id: None,
            reason_code: Some(reason),
        };
        let settled = st
            .store
            .with(|conn| settle_native_queue_conn(conn, action_id, &settle, (st.now_source)()));
        settlement.disarm();
        return match settled {
            Ok(_) => reload_projection(st, action_id).unwrap_or_else(|| {
                NativeQueueDeliveryOutcome::Projected(project_frozen_failure(&frozen.facts, reason))
            }),
            Err(_) => NativeQueueDeliveryOutcome::Projected(project_frozen_failure(
                &frozen.facts,
                REASON_LEDGER_COMMIT_FAILED,
            )),
        };
    };

    // [6] 唯一一次 CLI 已在阻塞闭包内紧随水位复核执行。
    let settle = settle_facts_for(&outcome);
    if take_fail_next_settle_for_test() {
        // 故障注入：磁盘保留 about_to_spawn，响应 unknown（后续投影恒 unknown）。
        settlement.disarm();
        return NativeQueueDeliveryOutcome::Projected(project_frozen_failure(
            &frozen.facts,
            REASON_LEDGER_COMMIT_FAILED,
        ));
    }

    // [7] 结案 CAS（WHERE phase='about_to_spawn'）。
    let settled = st
        .store
        .with(|conn| settle_native_queue_conn(conn, action_id, &settle, now));
    settlement.disarm();
    match settled {
        Ok(_) => reload_projection(st, action_id).unwrap_or_else(|| {
            NativeQueueDeliveryOutcome::Projected(project_frozen_failure(
                &frozen.facts,
                REASON_LEDGER_COMMIT_FAILED,
            ))
        }),
        Err(_) => NativeQueueDeliveryOutcome::Projected(project_frozen_failure(
            &frozen.facts,
            REASON_LEDGER_COMMIT_FAILED,
        )),
    }
}

/// 冻结事务的全部入参（自有数据；普通形态整体移入阻塞池后借用装配请求）。
#[cfg(any(windows, target_os = "macos"))]
struct OwnedFreezeArgs {
    action_id: String,
    device_id: String,
    device_name: String,
    thread_id: String,
    digest: String,
    payload_hash: String,
    admission: crate::remote::codex_native_queue::NativeQueueAdmission,
    cli_path_digest: String,
    rollout_path_digest: String,
    watermark: FormalWatermark,
    now: i64,
    locator: NativeQueueAppThreadLocator,
    expected: Option<crate::remote::codex_native_queue_reader::protocol::Expected>,
    startup: Option<crate::remote::codex_native_queue_reader::process::StartupScope>,
    control: DeliveryControl,
    /// 事务外水位预检结论（普通形态）；`None` = 事务内跑 reader（M1 原语义）。
    precheck: Option<FreezePrecheck>,
    claimed_local: bool,
}

/// 事务外水位预检的自有价值（移入冻结闭包的只有这些）。
#[cfg(any(windows, target_os = "macos"))]
#[derive(Clone)]
struct FreezePrecheck {
    passed: bool,
    host_generation: String,
    thread_id: String,
    checked_at_mono_ms: u64,
    max_age_ms: u64,
}

/// 冻结事务的借用视图（只在一次调用内存在）。
#[cfg(any(windows, target_os = "macos"))]
struct FreezeInput<'a> {
    store: &'a crate::remote::pairing::DeviceStore,
    action_id: &'a str,
    device_id: &'a str,
    device_name: &'a str,
    thread_id: &'a str,
    digest: &'a str,
    payload_hash: &'a str,
    admission: &'a crate::remote::codex_native_queue::NativeQueueAdmission,
    cli_path_digest: &'a str,
    rollout_path_digest: &'a str,
    watermark: &'a FormalWatermark,
    now: i64,
    now_source: &'a dyn Fn() -> i64,
    locator: &'a NativeQueueAppThreadLocator,
    expected: Option<&'a crate::remote::codex_native_queue_reader::protocol::Expected>,
    startup: Option<crate::remote::codex_native_queue_reader::process::StartupScope>,
    control: &'a DeliveryControl,
    precheck: Option<&'a FreezePrecheck>,
    claimed_local: bool,
}

#[cfg(any(windows, target_os = "macos"))]
impl OwnedFreezeArgs {
    /// 以本参数为底装配并执行冻结事务（M1 与普通共用同一份请求装配）。
    fn run(
        &self,
        store: &crate::remote::pairing::DeviceStore,
        now_source: &dyn Fn() -> i64,
    ) -> rusqlite::Result<NativeQueueFreezeOutcome> {
        run_freeze_transaction(&FreezeInput {
            store,
            action_id: &self.action_id,
            device_id: &self.device_id,
            device_name: &self.device_name,
            thread_id: &self.thread_id,
            digest: &self.digest,
            payload_hash: &self.payload_hash,
            admission: &self.admission,
            cli_path_digest: &self.cli_path_digest,
            rollout_path_digest: &self.rollout_path_digest,
            watermark: &self.watermark,
            now: self.now,
            now_source,
            locator: &self.locator,
            expected: self.expected.as_ref(),
            startup: self.startup.clone(),
            control: &self.control,
            precheck: self.precheck.as_ref(),
            claimed_local: self.claimed_local,
        })
    }
}

/// [5] 写前冻结单次 IMMEDIATE 事务（线性化点；任一失败整事务回滚）。
#[cfg(any(windows, target_os = "macos"))]
fn run_freeze_transaction(input: &FreezeInput<'_>) -> rusqlite::Result<NativeQueueFreezeOutcome> {
    // 批准判据按入口形态：M1 用隔离根批准文件（逐字不变）；普通 dev 用
    // **设备表有效且未吊销**（与普通配对认证同一口径），在冻结事务内再核一次
    // 以防撤权竞态。
    let ordinary_device = input.expected.is_some();
    let request = NativeQueueFreezeRequest {
        action_id: input.action_id,
        device_id: input.device_id,
        device_name: input.device_name,
        thread_id: input.thread_id,
        ticket_digest: input.digest,
        host_id: crate::remote::codex_native_queue::HOST_ID,
        payload_hash: input.payload_hash,
        signature_applied: Some(false),
        host_generation: &input.admission.host_generation,
        package_version: &input.admission.package_version,
        cli_version: &input.admission.cli_version,
        cli_path_digest: input.cli_path_digest,
        rollout_path_digest: input.rollout_path_digest,
        watermark: input.watermark,
        now_source: input.now_source,
        approved: &|conn| {
            if !ordinary_device {
                return crate::remote::codex_native_queue::is_device_approved_conn(
                    conn,
                    input.device_id,
                );
            }
            conn.query_row(
                "SELECT revoked, last_seen_at FROM remote_devices WHERE id = ?1",
                [input.device_id],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
            )
            .map(|(revoked, seen)| {
                // 用事务内实时业务时钟（与 DAO 的 device_valid 复核同源）。
                revoked == 0 && (input.now_source)() - seen <= crate::remote::pairing::DEVICE_TTL_MS
            })
            .unwrap_or(false)
        },
        // 冻结事务的取消仲裁：首次写之前、claim 之后、最终提交之前各看一次。
        // 取消先赢 ⇒ 整事务回滚（无票据/无动作行/无屏障/0 CLI）。
        cancelled: &|| input.control.is_cancelled(),
        // 门 1 的两条路径（M1 / 专用 dev 逐字不变；普通形态见 `precheck`）：
        //
        // * M1：冻结事务内**本次**同步复核（`VerifyWatermarkA{FreezeGate1}`）。
        //   闭包不在父端重验路径、不使用预取成功值、不在锁内重新拿 Tuvis Store；
        //   纯水位失败/超预算/无槽/关库失败/协议失败 ⇒ `false` ⇒ DAO 的
        //   `WatermarkChanged` ⇒ 409 `nq_formal_history_unavailable`，
        //   未触达 claim / 票据登记 / 动作行 / 业务审计（整事务回滚）。
        //   每次求值先看取消：取消先赢时本次许可立即作废（同样整事务回滚）。
        //
        // * 普通：真 reader 复核已在**事务外**完成（见 `freeze_precheck`），这里
        //   不传闭包——事务内不得启动任何子进程（不持 SQLite 锁跑 reader）。
        watermark_current: match input.precheck {
            None => Some(&|| {
                if input.control.is_cancelled() {
                    return false;
                }
                verify_watermark_bounded(
                    input.locator,
                    input.expected,
                    input.startup.clone(),
                    input.thread_id,
                    input.watermark,
                    WatermarkGate::FreezeGate1,
                    input.control,
                    None,
                )
            }),
            Some(_) => None,
        },
        watermark_precheck: input.precheck.map(|precheck| WatermarkPrecheck {
            passed: precheck.passed,
            host_generation: &precheck.host_generation,
            thread_id: &precheck.thread_id,
            checked_at_mono_ms: precheck.checked_at_mono_ms,
            max_age_ms: precheck.max_age_ms,
        }),
    };
    if input.claimed_local {
        input
            .store
            .with(|conn| freeze_claimed_local_native_queue_action_conn(conn, &request))
    } else {
        input
            .store
            .with(|conn| freeze_native_queue_action_conn(conn, &request))
    }
}

/// 冻结阶段的阻塞任务异常：冻结事务要么已整体提交、要么整体回滚，这里无法分辨。
///
/// CAS 只能命中 `about_to_spawn`，但**零行不等于回滚**：动作可能不存在（事务确实
/// 回滚了），也可能已不在该阶段（提交后被别处推进/结案）。因此不能把零行当成
/// 「可安全重投」——那样会在真实已提交时误导客户端重试。这里按四类事实分别处置：
///
/// 1. CAS 命中 ⇒ 已提交且停在 `about_to_spawn`，已按 unknown 收敛，返回真实投影；
/// 2. CAS 零行但动作**存在** ⇒ 已有持久事实，返回其真实投影（不伪报可用/可重投）；
/// 3. CAS 零行且动作**不存在** ⇒ 事务确实整体回滚，返回存储不可用（原票仍在账本，
///    但内存 offer 已被消费，故响应如实为「未证」，不承诺可重试）；
/// 4. 账本不可读 ⇒ 结果未知，返回存储不可用（绝不宣告可重投）。
#[cfg(any(windows, target_os = "macos"))]
fn settle_unknown_or_store_unavailable(
    st: &crate::remote::server::RemoteState,
    action_id: &str,
) -> NativeQueueDeliveryOutcome {
    let settle = NativeQueueSettleFacts {
        phase: NativeQueuePhase::Unknown,
        cli_exit_code: None,
        cli_queue_id: None,
        reason_code: Some(REASON_FREEZE_TASK_FAILED),
    };
    let settled = st
        .store
        .with(|conn| settle_native_queue_conn(conn, action_id, &settle, (st.now_source)()));
    match settled {
        // 1. CAS 命中：已按 unknown 收敛，取真实投影。
        Ok(1) => {
            reload_projection(st, action_id).unwrap_or(NativeQueueDeliveryOutcome::StoreUnavailable)
        }
        // 4. 账本不可读：结果未知。
        Err(_) => NativeQueueDeliveryOutcome::StoreUnavailable,
        // 2/3. CAS 零行：动作可能存在（已有事实）也可能不存在（已回滚）。
        Ok(_) => match reload_projection(st, action_id) {
            // 2. 存在：返回真实投影，绝不宣告可重投。
            Some(projected) => projected,
            // 3. 不存在：事务整体回滚。offer 已消费，如实报未证。
            None => NativeQueueDeliveryOutcome::StoreUnavailable,
        },
    }
}

/// 非 Windows：本候选只在 Windows debug 构建启用。
#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) async fn deliver_native_queue(
    _st: &crate::remote::server::RemoteState,
    _device_id: &str,
    _thread_id: &str,
    _action_id: &str,
    _action_ticket: Option<&str>,
    _raw_text: &str,
    _now: i64,
) -> NativeQueueDeliveryOutcome {
    NativeQueueDeliveryOutcome::Unavailable
}

/// 锁外/锁内共用的快速只读查重结论。
#[cfg(any(windows, target_os = "macos"))]
enum FastCheck {
    /// 没有同 ID 动作：可以继续写前冻结。
    Absent,
    /// 既有动作全匹配：已完成单次只读核对，返回统一投影（0 CLI）。
    Projected(serde_json::Value),
    /// 既有动作仍是 `about_to_spawn`：投递可能正在本进程内进行。
    ///
    /// 锁外命中不得直接投影（并发重放会与首发的结案结果不一致）：必须等线程
    /// 单飞锁释放后复查；锁内仍见到 `about_to_spawn` = 没有在飞投递（重启中断
    /// 或结案失败），此时才按持久事实诚实投影 `unknown`。
    Pending(serde_json::Value),
    /// 同 ID 异载荷：409（0 CLI）。
    PayloadConflict,
    /// 错设备/线程/路由或票据摘要不符：404（零写、零墓碑）。
    NotFound,
    /// 账本不可读：503（不猜）。
    StoreUnavailable,
}

#[cfg(any(windows, target_os = "macos"))]
impl FastCheck {
    fn into_outcome(self) -> NativeQueueDeliveryOutcome {
        match self {
            Self::Absent => NativeQueueDeliveryOutcome::NotFound,
            Self::Projected(value) | Self::Pending(value) => {
                NativeQueueDeliveryOutcome::Projected(value)
            }
            Self::PayloadConflict => NativeQueueDeliveryOutcome::PayloadConflict,
            Self::NotFound => NativeQueueDeliveryOutcome::TicketInvalid,
            Self::StoreUnavailable => NativeQueueDeliveryOutcome::StoreUnavailable,
        }
    }
}

/// 快速只读查重：设备/线程/路由/票据摘要/载荷摘要全匹配才投影（0 CLI）。
///
/// 查重本身绝不写库：不存在 → `Absent`；行存在但归属/路由/票据不符 →
/// `NotFound`（同形 404，不泄露存在性）；载荷不同 → `PayloadConflict`。
#[cfg(any(windows, target_os = "macos"))]
fn fast_check_existing(
    st: &crate::remote::server::RemoteState,
    device_id: &str,
    thread_id: &str,
    action_id: &str,
    digest: &str,
    payload_hash: &str,
    now: i64,
) -> FastCheck {
    st.store.with(|conn| {
        let row = match get_row(conn, action_id) {
            Ok(Some(row)) => row,
            Ok(None) => return FastCheck::Absent,
            Err(_) => return FastCheck::StoreUnavailable,
        };
        if row.route != ControlRoute::DesktopNativeQueue
            || row.kind != "send"
            || row.device_id != device_id
            || row.thread_id != thread_id
        {
            return FastCheck::NotFound;
        }
        let facts = match read_native_queue_action_conn(conn, action_id) {
            Ok(facts) => facts,
            Err(_) => return FastCheck::StoreUnavailable,
        };
        let Some(facts) = facts else {
            // 行存在但持久事实不可读：只投影保守 unknown，不冒充 not_sent。
            return match project_native_queue_action(conn, &row, None) {
                Some(value) => FastCheck::Projected(value),
                None => FastCheck::NotFound,
            };
        };
        if facts.ticket_digest != digest {
            return FastCheck::NotFound;
        }
        if row.payload_hash != payload_hash {
            return FastCheck::PayloadConflict;
        }
        // 先验可推进阶段：终态与 `about_to_spawn` 只投影，绝不启动对账 reader。
        // `about_to_spawn` 仍须保留 Pending 语义，交给调用方等单飞锁后复查。
        if !matches!(
            facts.phase,
            NativeQueuePhase::QueuedWaiting | NativeQueuePhase::ObservedInThread
        ) {
            let pending = facts.phase == NativeQueuePhase::AboutToSpawn;
            return match project_native_queue_action(conn, &row, Some(&facts)) {
                Some(value) if pending => FastCheck::Pending(value),
                Some(value) => FastCheck::Projected(value),
                None => FastCheck::NotFound,
            };
        }
        // 身份与阶段都合格后才只读宿主代际和忙闲（同一 typed 只读对账核）。
        let host = crate::remote::codex_native_queue::reconciliation_host_facts(thread_id);
        let facts = match reconcile_with_facts(
            conn,
            &facts,
            host.host_generation.as_deref(),
            reconcile_busy_from_host(&host),
            now,
            None,
        ) {
            Ok(Some(facts)) => facts,
            Ok(None) => facts,
            Err(_) => return FastCheck::StoreUnavailable,
        };
        // `about_to_spawn` 可能在同进程内仍有一次投递在飞：锁外命中不直接投影，
        // 交给调用方等待线程单飞锁后复查（锁内复查即 `Pending` → 诚实 unknown）。
        let pending = facts.phase == NativeQueuePhase::AboutToSpawn;
        let row = get_row(conn, action_id).ok().flatten().unwrap_or(row);
        match project_native_queue_action(conn, &row, Some(&facts)) {
            Some(value) if pending => FastCheck::Pending(value),
            Some(value) => FastCheck::Projected(value),
            None => FastCheck::NotFound,
        }
    })
}

/// 同 ID 既有动作的**只读重放**（供 T2-3 在 `api.rs::session_send` 的会话扫描/
/// 写锁**之前**调用，契约 §3.3 步骤 [2]）。
///
/// * `None` = 没有同 ID 动作：继续正常发送链（无需加锁，正常链会在写前冻结时
///   再次按 `actionId` 幂等复查）；
/// * `Some(outcome)` = 已有动作的统一投影 / `409` / `404`，调用方直接映射响应
///   （0 CLI、0 写、重启或撤权后仍可只读核对原动作）。
///
/// 本函数只读、不加线程锁；并发双 POST 都得到 `None` 时，由
/// [`deliver_native_queue`] 的线程单飞锁 + 锁内复查收敛为一次 CLI。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) async fn replay_existing_native_queue_action(
    st: &crate::remote::server::RemoteState,
    device_id: &str,
    thread_id: &str,
    action_id: &str,
    action_ticket: Option<&str>,
    raw_text: &str,
    now: i64,
) -> Option<NativeQueueDeliveryOutcome> {
    let token = action_ticket.filter(|value| !value.is_empty())?;
    let digest = ticket_digest(token);
    let payload_hash = sha256_hex(raw_text.as_bytes());
    match fast_check_existing(
        st,
        device_id,
        thread_id,
        action_id,
        &digest,
        &payload_hash,
        now,
    ) {
        FastCheck::Absent => None,
        FastCheck::Pending(_) => {
            let lock = delivery_thread_lock(thread_id);
            let _guard = lock.lock().await;
            Some(
                fast_check_existing(
                    st,
                    device_id,
                    thread_id,
                    action_id,
                    &digest,
                    &payload_hash,
                    now,
                )
                .into_outcome(),
            )
        }
        other => Some(other.into_outcome()),
    }
}

/// 非 Windows：没有可重放的原生队列动作。
#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) fn replay_existing_native_queue_action(
    _st: &crate::remote::server::RemoteState,
    _device_id: &str,
    _thread_id: &str,
    _action_id: &str,
    _action_ticket: Option<&str>,
    _raw_text: &str,
    _now: i64,
) -> Option<NativeQueueDeliveryOutcome> {
    None
}

// ============================================================
// 生产 CLI executor（复用 T1 有界子进程引擎）
// ============================================================

/// 生产 CLI executor：同包绝对路径 + argv 数组 + `CREATE_NO_WINDOW` + 10s。
///
/// 直接调用 T1 `host_probe_kernel::run_cli_bounded_with_timeout`（单 `deadline`
/// 覆盖 spawn、双管道收流与退出），**不复制**任何超时/超限/读错回收逻辑。
/// 队列回执解析复用 `inject::headless::codex::queued_message_id`（stdout/stderr
/// 两路都找 `Queued message <id>`）。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) struct RealNativeQueueCliExecutor;

#[cfg(any(windows, target_os = "macos"))]
impl NativeQueueCliExecutor for RealNativeQueueCliExecutor {
    fn exec_queue(
        &self,
        cli_path: &std::path::Path,
        thread_id: &str,
        raw_text: &str,
        timeout_ms: u64,
    ) -> NativeQueueCliOutcome {
        // 唯一 CLI 调用计数：复用 T1 的同一计数边界（不新增第二套计数器）。
        crate::remote::codex_native_queue::cli_exec_boundary();
        use crate::remote::codex_native_queue::host_probe_kernel::{
            run_cli_classified, CliRunOutcome,
        };
        match run_cli_classified(
            cli_path,
            &["queue", "--thread", thread_id, "--message", raw_text],
            timeout_ms,
        ) {
            CliRunOutcome::Ran(Some(output)) => {
                let stdout_lines: Vec<String> = output.stdout.lines().map(str::to_string).collect();
                let queue_id = crate::inject::headless::codex::queued_message_id(
                    &stdout_lines,
                    &output.stderr,
                );
                NativeQueueCliOutcome::Exited {
                    code: output.exit_code,
                    queue_id,
                }
            }
            CliRunOutcome::SpawnFailed => NativeQueueCliOutcome::SpawnNotStarted { code: 0 },
            CliRunOutcome::Ran(None) => NativeQueueCliOutcome::Timeout,
        }
    }
}

/// 选择 executor：测试/e2e 优先脚本化替身，生产使用真实同包 CLI。
#[cfg(any(all(test, windows), all(windows, feature = "native-queue-e2e")))]
fn selected_cli_executor() -> Arc<dyn NativeQueueCliExecutor + Send + Sync> {
    test_cli_executor().unwrap_or_else(|| Arc::new(RealNativeQueueCliExecutor))
}

#[cfg(all(
    any(windows, target_os = "macos"),
    not(any(all(test, windows), all(windows, feature = "native-queue-e2e")))
))]
fn selected_cli_executor() -> Arc<dyn NativeQueueCliExecutor + Send + Sync> {
    Arc::new(RealNativeQueueCliExecutor)
}

/// 门 2 + 唯一 CLI 的**共用同步核心**（设计 §2）。
///
/// 顺序固定：
/// 1. 取消检查：取消先赢 ⇒ 返回 `None`（不进入门 2、不启动 CLI）；
/// 2. 同步运行 `VerifyWatermarkA{CliGate2}`，重证**门 1 的同一个原基线**
///    （不可沿用门 1 的 OK，也不可用更新基线）；等待有硬上界；
/// 3. 门 2 明确拒绝/超预算/取消 ⇒ 返回 `None`（沿 `delivery.rs:492–511` 写
///    `Unknown + nq_rollout_changed_after_freeze`，CLI 计数 0）；
/// 4. 门 2 通过 ⇒ 再取一次 `Open → Executing` 的唯一 CLI 边界仲裁，成功才
///    **紧邻**调用唯一 `executor.exec_queue`：中间无 `.await`、无排队、无读资料、
///    无日志 I/O、无缓存、无重试。仲裁失败（取消先赢）同样返回 `None`。
///
/// `cfg(test)` 同线程直接跑本函数（脚本断言 panic 直达测试线程，不能被
/// `JoinError` 吞成 unknown）；生产在 `spawn_blocking` 闭包内跑同一函数。
#[cfg(any(windows, target_os = "macos"))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_queue_once_sync(
    executor: Arc<dyn NativeQueueCliExecutor + Send + Sync>,
    locator: &NativeQueueAppThreadLocator,
    expected: Option<&crate::remote::codex_native_queue_reader::protocol::Expected>,
    startup: Option<crate::remote::codex_native_queue_reader::process::StartupScope>,
    cli_path: &std::path::Path,
    thread_id: &str,
    raw_text: &str,
    watermark: &FormalWatermark,
    control: &DeliveryControl,
) -> Option<NativeQueueCliOutcome> {
    if control.is_cancelled() {
        return None;
    }
    // 门 2：预算 2000 ms + 清退 250 ms（调用方有界等待），超预算由本模块
    // 有界包装撤销资格，迟到结果不得晋升（父端只看本次结果）。
    if !verify_watermark_bounded(
        locator,
        expected,
        startup.clone(),
        thread_id,
        watermark,
        WatermarkGate::CliGate2,
        control,
        None,
    ) {
        return None;
    }
    // 门 2 完成后至进入 executor 只允许短的内存状态决策：取消先赢则不执行
    // CLI（原动作与屏障保留，按 unknown 收敛）；已越此边界不因取消杀/撤销 CLI。
    if !control.begin_cli() {
        return None;
    }
    let timeout = crate::remote::codex_native_queue::NQ_CLI_TIMEOUT_MS;
    Some(executor.exec_queue(cli_path, thread_id, raw_text, timeout))
}

/// 在阻塞线程池执行唯一一次 CLI（不阻塞 tokio async worker）。
///
/// `cfg(test)` 直接调用：脚本化 executor 的断言 panic 必须沿测试线程抛出，
/// 不能被 `spawn_blocking` 的 `JoinError` 吞成 unknown。生产/e2e 回环宿主用
/// 阻塞池隔离真实 10s 子进程。
#[cfg(all(test, any(windows, target_os = "macos")))]
#[allow(clippy::too_many_arguments)]
async fn run_queue_once(
    locator: NativeQueueAppThreadLocator,
    expected: Option<crate::remote::codex_native_queue_reader::protocol::Expected>,
    startup: Option<crate::remote::codex_native_queue_reader::process::StartupScope>,
    cli_path: std::path::PathBuf,
    thread_id: &str,
    raw_text: &str,
    watermark: FormalWatermark,
    control: DeliveryControl,
    held_cli: Option<OrdinaryHeldCli>,
) -> Option<NativeQueueCliOutcome> {
    // 测试内联执行：持有句柄在本调用期间保持，返回时释放（与生产闭包口径一致）。
    let _held = held_cli;
    let executor = selected_cli_executor();
    run_queue_once_sync(
        executor,
        &locator,
        expected.as_ref(),
        startup,
        &cli_path,
        thread_id,
        raw_text,
        &watermark,
        &control,
    )
}

#[cfg(all(any(windows, target_os = "macos"), not(test)))]
#[allow(clippy::too_many_arguments)]
async fn run_queue_once(
    locator: NativeQueueAppThreadLocator,
    expected: Option<crate::remote::codex_native_queue_reader::protocol::Expected>,
    startup: Option<crate::remote::codex_native_queue_reader::process::StartupScope>,
    cli_path: std::path::PathBuf,
    thread_id: &str,
    raw_text: &str,
    watermark: FormalWatermark,
    control: DeliveryControl,
    held_cli: Option<OrdinaryHeldCli>,
) -> Option<NativeQueueCliOutcome> {
    let executor = selected_cli_executor();
    let thread = thread_id.to_string();
    let text = raw_text.to_string();
    // 门 2 与唯一 CLI 都在**同一个** `spawn_blocking` 闭包内：门 2 通过后
    // 只做必要的同步交接，立即进入唯一 `executor.exec_queue`。
    //
    // `held_cli` 一并移入本闭包：受控持有由**真正执行门 2 与创建进程的线程**
    // 持有到执行返回；外层 future 中途被丢弃也不会提前释放（`_held` 在闭包
    // 结束时才 drop）。
    match tokio::task::spawn_blocking(move || {
        let _held = held_cli;
        run_queue_once_sync(
            executor,
            &locator,
            expected.as_ref(),
            startup,
            &cli_path,
            &thread,
            &text,
            &watermark,
            &control,
        )
    })
    .await
    {
        Ok(outcome) => outcome,
        // 阻塞任务异常：无法证明子进程未启动 → 保守 unknown。
        Err(_) => Some(NativeQueueCliOutcome::Timeout),
    }
}

/// CLI 结果 → 结案事实（契约 §5.2 步骤 [7]）。
///
/// 只有「exit 0 + 有效队列 ID」允许 `queued_waiting`；OS 明确未启动才允许
/// `not_sent`；超时/非零/缺 ID 一律 `unknown`（绝不 retry）。
#[cfg(any(windows, target_os = "macos"))]
fn settle_facts_for(outcome: &NativeQueueCliOutcome) -> NativeQueueSettleFacts<'_> {
    match outcome {
        NativeQueueCliOutcome::SpawnNotStarted { code } => NativeQueueSettleFacts {
            phase: NativeQueuePhase::NotSent,
            cli_exit_code: Some(*code),
            cli_queue_id: None,
            reason_code: Some(REASON_CLI_NOT_STARTED),
        },
        NativeQueueCliOutcome::Exited { code, queue_id } => {
            if *code == 0 {
                if let Some(queue_id) = queue_id
                    .as_deref()
                    .filter(|value| !value.is_empty() && value.len() <= 128 && value.is_ascii())
                {
                    return NativeQueueSettleFacts {
                        phase: NativeQueuePhase::QueuedWaiting,
                        cli_exit_code: Some(0),
                        cli_queue_id: Some(queue_id),
                        reason_code: Some(REASON_QUEUED),
                    };
                }
            }
            NativeQueueSettleFacts {
                phase: NativeQueuePhase::Unknown,
                cli_exit_code: Some(*code),
                cli_queue_id: None,
                reason_code: Some(if *code == 0 {
                    REASON_CLI_QUEUE_ID_MISSING
                } else {
                    REASON_CLI_EXIT_NONZERO
                }),
            }
        }
        NativeQueueCliOutcome::Timeout => NativeQueueSettleFacts {
            phase: NativeQueuePhase::Unknown,
            cli_exit_code: None,
            cli_queue_id: None,
            reason_code: Some(NQ_CLI_TIMEOUT),
        },
    }
}

/// 故障注入开关（测试/e2e 才存在；生产恒 false）。
#[cfg(any(all(test, windows), all(windows, feature = "native-queue-e2e")))]
fn take_fail_next_settle_for_test() -> bool {
    take_fail_next_settle()
}

#[cfg(not(any(all(test, windows), all(windows, feature = "native-queue-e2e"))))]
fn take_fail_next_settle_for_test() -> bool {
    false
}

// ============================================================
// 写前水位捕获与防漂移
// ============================================================

/// 父端 `FormalWatermark` ↔ 协议 `Watermark` 的**显式双向转换**（设计 §1）。
///
/// * `file_identity = (volume: u32, index: u64)` → `FileId { volume, index }`：
///   **不交换顺序、不转浮点**；反向时第一项用 `u32` 严校（越界即拒），
///   第二项保留完整 64 位。
/// * `prefix_sha256: [u8; 32]` → 64 位小写 hex（每字节两位，**保留前导零**）；
///   反向严校 64 位小写 hex 后解成 32 字节，绝不「哈希 hex」。
#[cfg(any(windows, target_os = "macos"))]
fn protocol_watermark_from_formal(watermark: &FormalWatermark) -> Option<Watermark> {
    if watermark.file_identity.0 == 0 || watermark.file_identity.1 == 0 {
        return None;
    }
    Some(Watermark {
        file_id: FileId {
            volume: watermark.file_identity.0,
            index: watermark.file_identity.1,
        },
        file_created: watermark.file_created,
        session_meta_id: watermark.session_meta_id.clone(),
        file_len: watermark.file_len,
        record_count: watermark.record_count,
        prefix_sha256: hex_of_digest(&watermark.prefix_sha256),
    })
}

/// 协议 `Watermark` → 父端 `FormalWatermark`（反向严校）。
#[cfg(any(windows, target_os = "macos"))]
fn formal_watermark_from_protocol(watermark: &Watermark) -> Option<FormalWatermark> {
    if !watermark.file_id.is_nonzero() {
        return None;
    }
    let prefix_sha256 = decode_hex32(&watermark.prefix_sha256)?;
    Some(FormalWatermark {
        file_identity: (watermark.file_id.volume, watermark.file_id.index),
        file_created: watermark.file_created,
        session_meta_id: watermark.session_meta_id.clone(),
        file_len: watermark.file_len,
        record_count: watermark.record_count,
        prefix_sha256,
    })
}

/// 64 位小写 hex → 32 字节（严校长度与字符集；绝不对 hex 文本再哈希）。
#[cfg(any(windows, target_os = "macos"))]
fn decode_hex32(value: &str) -> Option<[u8; 32]> {
    use crate::remote::codex_native_queue_reader::protocol::{is_lower_hex, SHA256_HEX_LEN};
    if !is_lower_hex(value, SHA256_HEX_LEN) {
        return None;
    }
    let mut out = [0u8; 32];
    for (index, pair) in value.as_bytes().as_chunks::<2>().0.iter().enumerate() {
        let text = std::str::from_utf8(pair).ok()?;
        out[index] = u8::from_str_radix(text, 16).ok()?;
    }
    Some(out)
}

/// 门 1 / 门 2 的水位复核（`VerifyWatermarkA`）。
///
/// * 只接受**本次**匹配的 `VerifyWatermarkA` 成功；
/// * 缺定位 / 不属 A / 水位与 `Expected` 的 rollout 身份或 session_meta 不同
///   ⇒ 立即拒绝（绝不按名重扫、绝不重建默认字段）；
/// * 纯水位失败 / 超预算 / 无槽 / 关库失败 / 协议失败 / 来源失败 **一律**
///   `false`（外层保留 typed 失败类别供脱敏诊断，DAO 准入位只投影 `false`）。
#[cfg(any(windows, target_os = "macos"))]
fn verify_watermark_via_reader(
    locator: &NativeQueueAppThreadLocator,
    expected: Option<&crate::remote::codex_native_queue_reader::protocol::Expected>,
    startup: Option<crate::remote::codex_native_queue_reader::process::StartupScope>,
    thread_id: &str,
    watermark: &FormalWatermark,
    gate: WatermarkGate,
    carried: Option<
        &std::sync::Arc<dyn crate::remote::codex_native_queue_reader::reader_client::ReaderClient>,
    >,
) -> bool {
    if locator.thread_id != thread_id {
        return false;
    }
    let Some(protocol_watermark) = protocol_watermark_from_formal(watermark) else {
        return false;
    };
    // M1 形态走全局槽（逐字不变）；普通形态走按动作 `Expected`。普通形态在阻塞池
    // 线程上调用时，端口由调用方线程捕获后显式下传（`carried`），不读线程局部注入缝。
    let result = match (expected, carried) {
        (Some(expected), Some(client)) => locator.verify_watermark_with_expected_scope_and_client(
            expected,
            &protocol_watermark,
            gate,
            startup,
            client,
        ),
        (Some(expected), None) => locator.verify_watermark_with_expected_and_scope(
            expected,
            &protocol_watermark,
            gate,
            startup,
        ),
        (None, _) => locator.verify_watermark_via_reader(&protocol_watermark, gate),
    };
    result.is_ok()
}

/// 已建立定位器（线程必须逐字相等）。
#[cfg(any(windows, target_os = "macos"))]
fn established_locator(thread_id: &str) -> Option<NativeQueueAppThreadLocator> {
    let runtime = crate::remote::codex_native_queue_identity::established()?;
    if runtime.locator.thread_id != thread_id {
        return None;
    }
    Some(runtime.locator)
}

/// 捕获批准线程 A 的完整正式水位（独立 `CaptureWatermarkA`）。
///
/// 父端**不**再自己打开 rollout、也不自己算前缀摘要：捕获由隔离读者在
/// 本次已验同一 rollout 句柄上完成，父端只把协议水位转回既有
/// [`FormalWatermark`]（落库 JSON 与 schema 不变）。
#[cfg(any(windows, target_os = "macos"))]
fn capture_formal_watermark(
    locator: &NativeQueueAppThreadLocator,
    thread_id: &str,
) -> Option<FormalWatermark> {
    if locator.thread_id != thread_id {
        return None;
    }
    let captured = locator.capture_watermark_via_reader().ok()?;
    formal_watermark_from_protocol(&captured)
}

/// 追加证据读取（`ReadAppendEvidenceA`）：只消费读者产出的**同样本**证据。
///
/// 父端**不**重开 rollout、**不**自己算前缀摘要。`stored_user_end` 取账本
/// 原值（明确 `None` 或原位置）；**不传**持久摘要给 reader 代决。
#[cfg(any(windows, target_os = "macos"))]
fn read_append_for(
    locator: &NativeQueueAppThreadLocator,
    expected: Option<&crate::remote::codex_native_queue_reader::protocol::Expected>,
    startup: Option<crate::remote::codex_native_queue_reader::process::StartupScope>,
    thread_id: &str,
    watermark: &FormalWatermark,
    stored_user_end: Option<u64>,
) -> Result<AppendEvidence, NqReaderError> {
    if locator.thread_id != thread_id {
        return Err(NqReaderError::NotEstablished);
    }
    let expected = expected.cloned();
    let protocol_watermark =
        protocol_watermark_from_formal(watermark).ok_or(NqReaderError::NotEstablished)?;
    match expected {
        Some(expected) => {
            if expected.session_meta.id == thread_id
                && protocol_watermark.session_meta_id == thread_id
                && protocol_watermark.file_id != expected.rollout.file_id
            {
                return Err(NqReaderError::Rejected(
                    crate::remote::codex_native_queue_reader::protocol::ReaderError::new(
                        crate::remote::codex_native_queue_reader::protocol::ReaderErrorCode::WatermarkGenerationChanged,
                        crate::remote::codex_native_queue_reader::protocol::ReaderStage::Rollout,
                    ),
                ));
            }
            locator.read_append_evidence_with_expected_and_scope(
                &expected,
                &protocol_watermark,
                stored_user_end,
                startup,
            )
        }
        None => locator.read_append_evidence_via_reader(&protocol_watermark, stored_user_end),
    }
}

#[cfg(all(test, any(windows, target_os = "macos")))]
mod read_append_generation_tests {
    use super::{read_append_for, reader_append_reason, REASON_ROLLOUT_GENERATION_CHANGED};
    use crate::remote::codex_native_queue_identity::{NativeQueueAppThreadLocator, NqReaderError};
    use crate::remote::codex_native_queue_reader::protocol::{
        Expected, FileId, LocatedObject, MaybeAbsentObject, Nullable, ReaderError, ReaderErrorCode,
        ReaderStage, Roots, SessionMetaExpectation, ORIGINATOR_CODEX_DESKTOP,
    };
    use crate::services::codex_formal_history::FormalWatermark;
    use std::path::PathBuf;

    #[test]
    fn read_append_for_rejects_mismatched_file_id_as_watermark_generation_changed() {
        let thread_id = "01a176ea-0000-0000-0000-000000000001";
        let old_file_id = FileId {
            volume: 16_777_242,
            index: 1_002_726_592,
        };
        let new_file_id = FileId {
            volume: 16_777_241,
            index: 1_002_726_592,
        };
        let locator = NativeQueueAppThreadLocator {
            data_root: PathBuf::from("/tmp/data"),
            codex_home: PathBuf::from("/tmp/codex"),
            thread_id: thread_id.to_string(),
            state_db: PathBuf::from("/tmp/codex/state.sqlite"),
            history_db: PathBuf::from("/tmp/codex/history.sqlite"),
            rollout: Some(PathBuf::from("/tmp/codex/rollout.jsonl")),
            state_id: (new_file_id.volume as u64, 1),
            history_id: None,
            rollout_id: Some((new_file_id.volume as u64, new_file_id.index)),
            source: "vscode".to_string(),
            originator: Some(ORIGINATOR_CODEX_DESKTOP.to_string()),
            session_meta_id: thread_id.to_string(),
            session_meta_source: Some("vscode".to_string()),
        };
        let expected = Expected {
            roots: Roots {
                data_root: "/tmp/data".to_string(),
                codex_home: "/tmp/codex".to_string(),
            },
            root_id: FileId {
                volume: new_file_id.volume,
                index: 2,
            },
            state: LocatedObject {
                path: "/tmp/codex/state.sqlite".to_string(),
                file_id: FileId {
                    volume: new_file_id.volume,
                    index: 1,
                },
            },
            history: MaybeAbsentObject {
                path: "/tmp/codex/history.sqlite".to_string(),
                file_id: Nullable(None),
            },
            rollout: LocatedObject {
                path: "/tmp/codex/rollout.jsonl".to_string(),
                file_id: new_file_id,
            },
            source: "vscode".to_string(),
            originator: ORIGINATOR_CODEX_DESKTOP.to_string(),
            session_meta: SessionMetaExpectation {
                id: thread_id.to_string(),
                source: Nullable(Some("vscode".to_string())),
            },
        };
        let watermark = FormalWatermark {
            file_identity: (old_file_id.volume, old_file_id.index),
            file_created: 1_700_000_000,
            session_meta_id: thread_id.to_string(),
            file_len: 128,
            record_count: 3,
            prefix_sha256: [0xAB; 32],
        };

        let err = read_append_for(&locator, Some(&expected), None, thread_id, &watermark, None)
            .unwrap_err();
        assert_eq!(
            err,
            NqReaderError::Rejected(ReaderError::new(
                ReaderErrorCode::WatermarkGenerationChanged,
                ReaderStage::Rollout,
            ))
        );
        assert_eq!(
            reader_append_reason(&err),
            Some(REASON_ROLLOUT_GENERATION_CHANGED)
        );
    }

    #[test]
    fn read_append_for_does_not_misclassify_other_thread_expected_as_generation_changed() {
        let thread_id = "01a176ea-0000-0000-0000-000000000001";
        let other_thread_id = "01a176ea-0000-0000-0000-000000000002";
        let old_file_id = FileId {
            volume: 16_777_242,
            index: 1_002_726_592,
        };
        let new_file_id = FileId {
            volume: 16_777_241,
            index: 1_002_726_592,
        };
        let locator = NativeQueueAppThreadLocator {
            data_root: PathBuf::from("/tmp/data"),
            codex_home: PathBuf::from("/tmp/codex"),
            thread_id: thread_id.to_string(),
            state_db: PathBuf::from("/tmp/codex/state.sqlite"),
            history_db: PathBuf::from("/tmp/codex/history.sqlite"),
            rollout: Some(PathBuf::from("/tmp/codex/rollout.jsonl")),
            state_id: (new_file_id.volume as u64, 1),
            history_id: None,
            rollout_id: Some((new_file_id.volume as u64, new_file_id.index)),
            source: "vscode".to_string(),
            originator: Some(ORIGINATOR_CODEX_DESKTOP.to_string()),
            session_meta_id: thread_id.to_string(),
            session_meta_source: Some("vscode".to_string()),
        };
        let expected = Expected {
            roots: Roots {
                data_root: "/tmp/data".to_string(),
                codex_home: "/tmp/codex".to_string(),
            },
            root_id: FileId {
                volume: new_file_id.volume,
                index: 2,
            },
            state: LocatedObject {
                path: "/tmp/codex/state.sqlite".to_string(),
                file_id: FileId {
                    volume: new_file_id.volume,
                    index: 1,
                },
            },
            history: MaybeAbsentObject {
                path: "/tmp/codex/history.sqlite".to_string(),
                file_id: Nullable(None),
            },
            rollout: LocatedObject {
                path: "/tmp/codex/rollout.jsonl".to_string(),
                file_id: new_file_id,
            },
            source: "vscode".to_string(),
            originator: ORIGINATOR_CODEX_DESKTOP.to_string(),
            session_meta: SessionMetaExpectation {
                id: other_thread_id.to_string(),
                source: Nullable(Some("vscode".to_string())),
            },
        };
        let watermark = FormalWatermark {
            file_identity: (old_file_id.volume, old_file_id.index),
            file_created: 1_700_000_000,
            session_meta_id: thread_id.to_string(),
            file_len: 128,
            record_count: 3,
            prefix_sha256: [0xAB; 32],
        };

        let err = read_append_for(&locator, Some(&expected), None, thread_id, &watermark, None)
            .unwrap_err();
        assert_eq!(err, NqReaderError::NotEstablished);
    }
}

/// 把对账宿主的 typed 忙闲结果投影到对账专用边界（设计 §4）。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn reconcile_busy_from_host(
    host: &crate::remote::codex_native_queue::ReconciliationFacts,
) -> NativeQueueReconcileBusy {
    use crate::remote::codex_native_queue_identity::NqBusy;
    match &host.busy {
        Ok(NqBusy::Busy) => NativeQueueReconcileBusy::Busy,
        Ok(NqBusy::Idle) => NativeQueueReconcileBusy::Idle,
        Ok(NqBusy::NoEvidence) => NativeQueueReconcileBusy::NoEvidence,
        Err(_) => NativeQueueReconcileBusy::Unproven,
    }
}

/// rollout 身份摘要（不落路径/正文；只覆盖冻结水位与文件身份）。
fn rollout_identity_digest(watermark: &FormalWatermark) -> String {
    sha256_hex(
        format!(
            "tuvis/native-queue-rollout-identity/v1\0{}:{}:{}:{}",
            watermark.session_meta_id,
            watermark.file_identity.0,
            watermark.file_identity.1,
            watermark.file_created
        )
        .as_bytes(),
    )
}

/// 普通：单飞锁内的核对（同步；供有界阻塞边界内调用）。
///
/// 1. 同一能力门**单趟**重观测：宿主代际、两个实测版本与已批准 CLI 对象同源；
/// 2. 重观测快照与签票时冻结的快照逐项一致（含已批准 CLI 对象的身份戳）；
/// 3. 用原票持有的 `Expected + StartupScope` 现场再证 typed Idle。
///
/// 返回通过核对的重观测快照：其后的准入事实与执行对象都只能取自它。
/// 任一不成立 ⇒ 返回对外拒绝结果（零冻结、零 CLI）。
#[cfg(all(
    any(windows, target_os = "macos"),
    any(feature = "codex-native-queue-core", all(debug_assertions, test))
))]
fn ordinary_lock_check(
    capability: &crate::remote::ordinary_dev_native_send::OrdinaryCapabilitySnapshot,
    expected: &crate::remote::codex_native_queue_reader::protocol::Expected,
    startup: &crate::remote::codex_native_queue_reader::process::StartupScope,
    thread_id: &str,
    client: Option<
        std::sync::Arc<dyn crate::remote::codex_native_queue_reader::reader_client::ReaderClient>,
    >,
) -> Result<
    crate::remote::ordinary_dev_native_send::OrdinaryCapabilitySnapshot,
    NativeQueueDeliveryOutcome,
> {
    use crate::remote::codex_native_queue::{NQ_THREAD_BUSY, NQ_THREAD_IDLE_UNPROVEN};

    let fresh = crate::remote::ordinary_dev_native_send::ordinary_write_capability_gate(
        &capability.host_generation,
        expected,
        startup,
        client.clone(),
    )
    .map_err(|_| NativeQueueDeliveryOutcome::Conflict(NQ_PACKAGE_CLI_UNVERIFIED))?;
    if !fresh.same_facts_as(capability) {
        return Err(NativeQueueDeliveryOutcome::Conflict(
            NQ_PACKAGE_CLI_UNVERIFIED,
        ));
    }
    // 冻结前再按路径核一次已批准对象（廉价；冻结后另有受控持有）。
    if !crate::remote::ordinary_dev_native_send::probe::recheck_approved_cli(&fresh.approved_cli) {
        return Err(NativeQueueDeliveryOutcome::Conflict(
            NQ_PACKAGE_CLI_UNVERIFIED,
        ));
    }
    let busy_client =
        client.ok_or_else(|| NativeQueueDeliveryOutcome::Conflict(NQ_THREAD_IDLE_UNPROVEN))?;
    let busy_locator = NativeQueueAppThreadLocator::from_expected_for_ordinary(expected, thread_id);
    match busy_locator.read_busy_with_expected_and_scope(
        &busy_client,
        expected,
        Some(startup.clone()),
    ) {
        Ok(crate::remote::codex_native_queue_identity::NqBusy::Idle) => Ok(fresh),
        Ok(crate::remote::codex_native_queue_identity::NqBusy::Busy) => {
            Err(NativeQueueDeliveryOutcome::Conflict(NQ_THREAD_BUSY))
        }
        _ => Err(NativeQueueDeliveryOutcome::Conflict(
            NQ_THREAD_IDLE_UNPROVEN,
        )),
    }
}

/// 宿主探测（M1 候选入口）：测试注入优先（绝不读真实 `~/.codex`）；
/// `native-queue-e2e` 回环宿主同样优先消费注入事实（T4-1），生产在 `spawn_blocking`。
///
/// 普通入口**不再**经此采集：它的准入事实与 CLI 对象来自锁内已复核的宿主授予
/// （单趟采集产物），避免第二趟未核包族的采集把未批准路径带进执行边界。
#[cfg(any(windows, target_os = "macos"))]
async fn probe_host_facts(thread_id: &str) -> NativeQueueHostFacts {
    #[cfg(test)]
    {
        let _ = thread_id;
        crate::remote::codex_native_queue::test_host_facts().unwrap_or_else(conservative_host_facts)
    }
    #[cfg(all(not(test), feature = "native-queue-e2e"))]
    {
        if let Some(facts) = crate::remote::codex_native_queue::test_host_facts() {
            return facts;
        }
        let thread = thread_id.to_string();
        match tokio::task::spawn_blocking(move || {
            crate::remote::codex_native_queue::live_host_facts(&thread)
        })
        .await
        {
            Ok(facts) => facts,
            Err(_) => conservative_host_facts(),
        }
    }
    #[cfg(all(not(test), not(feature = "native-queue-e2e")))]
    {
        // 候选形态：保持既有 `live_host_facts`（钉值门逐字不变）。
        let thread = thread_id.to_string();
        match tokio::task::spawn_blocking(move || {
            crate::remote::codex_native_queue::live_host_facts(&thread)
        })
        .await
        {
            Ok(facts) => facts,
            Err(_) => conservative_host_facts(),
        }
    }
}

/// 探测失败/任务异常时的保守事实：全部未知 → 评估必拒。
#[cfg(any(windows, target_os = "macos"))]
fn conservative_host_facts() -> NativeQueueHostFacts {
    NativeQueueHostFacts {
        host_unique: false,
        package_full_name: None,
        package_family_name: None,
        install_root: None,
        host_exe: None,
        host_pid: None,
        host_create_time: None,
        cli_path: None,
        cli_sha256: None,
        cli_version: None,
        queue_help_ok: false,
        thread_idle: None,
        formal_snapshot_complete: false,
        ipc_verified: false,
    }
}

// ============================================================
// 只读正式历史升级（契约 §2.4）
// ============================================================

/// 只读核对一条原生队列动作的正式历史追加段，并按契约 §2.4 单调推进阶段。
///
/// 仅对 `queued_waiting` / `observed_in_thread` 执行**单次**追加段读取：
///
/// * 水位未增 / 仅旧同文 / 他线程同文 / 仅助手同文 → 保持当前阶段；
/// * 恰新增 1 条精确匹配用户消息 → `observed_in_thread`（记录用户位置）；
/// * 同 `turn_id` 正式助手回复与 `task_complete` 齐备 → `replied_completed`
///   并清 `compat_outstanding=0`；
/// * 尾部半行 → 保持（正在写入）；
/// * 换代/截短/前缀改写/重复 meta/损坏记录/中止/失败/中断/多条或非匹配用户/
///   回合关系不清 → `unknown`（保持屏障、不重发）。
///
/// `current_host_generation`：调用方若已探测到当前宿主代际可传入（契约 §2.4
/// 规则 1 的 `nq_host_generation_changed`）；`None` = 本次不做宿主代际比较。
/// `busy`：typed 三态加不可证边界。已证忙时允许首次观察但不结案；不可证时
/// 连追加证据都不读；`NoEvidence` 只在同样本已给出完整回合证据时按原规则
/// 处理。兼容字段 `thread_idle` 不参与判定。
///
/// 对账所需的 reader 预取输入（**锁内**从账本读，供锁外跑 reader 用）。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) struct ReconcileReaderInputs {
    locator: NativeQueueAppThreadLocator,
    expected: Option<crate::remote::codex_native_queue_reader::protocol::Expected>,
    startup: Option<crate::remote::codex_native_queue_reader::process::StartupScope>,
    thread_id: String,
    watermark: FormalWatermark,
    stored_user_end: Option<u64>,
}

#[cfg(any(windows, target_os = "macos"))]
impl ReconcileReaderInputs {
    /// 在**锁外**执行一次 `ReadAppendEvidenceA`（会起 reader 子进程并同步等待）。
    pub(crate) fn read_append(self) -> Result<AppendEvidence, NqReaderError> {
        read_append_for(
            &self.locator,
            self.expected.as_ref(),
            self.startup,
            &self.thread_id,
            &self.watermark,
            self.stored_user_end,
        )
    }
}

/// 第一段（锁内，只读）：判定是否需要 reader，并把 reader 所需参数取出。
///
/// 返回 `None` = 无需对账（阶段已终态 / 忙闲非 Idle / 缺定格器等）。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn prepare_reconcile_reader(
    conn: &Connection,
    action_id: &str,
    current_host_generation: Option<&str>,
    busy: NativeQueueReconcileBusy,
) -> rusqlite::Result<Option<ReconcileReaderInputs>> {
    let Some(facts) = read_native_queue_action_conn(conn, action_id)? else {
        return Ok(None);
    };
    // 只在「阶段已终态」时不准备：`busy == Idle` 的判定留给内核
    // （`NoEvidence`/`Busy` 必须**保持原阶段与屏障**，但这不是 404 的理由）。
    if !matches!(
        facts.phase,
        NativeQueuePhase::QueuedWaiting | NativeQueuePhase::ObservedInThread
    ) {
        return Ok(None);
    }
    // 只在「阶段已终态」时不准备：`busy` 判定（含 `Unproven`/`NoEvidence`/`Busy`）
    // 留给 `reconcile_with_facts` 内核；这里返回 `Ok(None)` 会被上层投影成 404。
    let _ = busy;
    // 宿主代际由 `reconcile_events` 在结案判定时使用；这里不预判。
    let _ = current_host_generation;
    let Some(row) = get_row(conn, &facts.action_id)? else {
        return Ok(None);
    };
    if row.route != ControlRoute::DesktopNativeQueue {
        return Ok(None);
    }
    // 定位器（普通形态按动作恢复绑定；M1 用既有单例）。
    let (locator, expected, startup) = {
        #[cfg(all(
            any(windows, target_os = "macos"),
            any(feature = "codex-native-queue-core", all(debug_assertions, test))
        ))]
        {
            if crate::remote::ordinary_dev_native_send::assembled() {
                match crate::remote::ordinary_dev_native_send::recover_binding_from_persistent_action(
                    conn,
                    &facts.action_id,
                    &facts.watermark.session_meta_id,
                ) {
                    Some((locator, expected, startup)) => {
                        (locator, Some(expected), Some(startup))
                    }
                    None => return Ok(None),
                }
            } else {
                match established_locator(&facts.watermark.session_meta_id) {
                    Some(locator) => (locator, None, None),
                    None => return Ok(None),
                }
            }
        }
        #[cfg(not(all(
            any(windows, target_os = "macos"),
            any(feature = "codex-native-queue-core", all(debug_assertions, test))
        )))]
        {
            match established_locator(&facts.watermark.session_meta_id) {
                Some(locator) => (locator, None, None),
                None => return Ok(None),
            }
        }
    };
    Ok(Some(ReconcileReaderInputs {
        locator,
        expected,
        startup,
        thread_id: facts.watermark.session_meta_id.clone(),
        watermark: facts.watermark.clone(),
        stored_user_end: facts.observed_user_record_end,
    }))
}

/// 返回推进后的持久事实（行不可读时 `Ok(None)`）；不执行 CLI、不写票据。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn reconcile_native_queue_history(
    conn: &Connection,
    action_id: &str,
    current_host_generation: Option<&str>,
    busy: NativeQueueReconcileBusy,
    now: i64,
) -> rusqlite::Result<Option<NativeQueueActionFacts>> {
    reconcile_native_queue_history_prepared(
        conn,
        action_id,
        current_host_generation,
        busy,
        now,
        None,
    )
}

/// 带**预取追加证据**的对账入口：reader 已在**锁外**跑完（`prepare` →
/// `ReconcileReaderInputs::read_append`），这里只做锁内判定与 CAS 写。
///
/// `prepared_append` 为 `Err` 表示锁外 reader 失败：按原规则映射（换代/前缀
/// 不符 → 既有 reason；其余不可证 ⇒ 保持原阶段与屏障，零认领/结案）。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn reconcile_native_queue_history_prepared(
    conn: &Connection,
    action_id: &str,
    current_host_generation: Option<&str>,
    busy: NativeQueueReconcileBusy,
    now: i64,
    prepared_append: Option<Result<AppendEvidence, NqReaderError>>,
) -> rusqlite::Result<Option<NativeQueueActionFacts>> {
    let Some(facts) = read_native_queue_action_conn(conn, action_id)? else {
        return Ok(None);
    };
    reconcile_with_facts(
        conn,
        &facts,
        current_host_generation,
        busy,
        now,
        prepared_append,
    )
}

/// 非 Windows：本候选不启用，保持只读无操作。
#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) fn reconcile_native_queue_history(
    _conn: &Connection,
    _action_id: &str,
    _current_host_generation: Option<&str>,
    _busy: NativeQueueReconcileBusy,
    _now: i64,
) -> rusqlite::Result<Option<NativeQueueActionFacts>> {
    Ok(None)
}

/// 按已读取的持久事实执行一次只读核对（返回最新事实）。
#[cfg(any(windows, target_os = "macos"))]
fn reconcile_with_facts(
    conn: &Connection,
    facts: &NativeQueueActionFacts,
    current_host_generation: Option<&str>,
    busy: NativeQueueReconcileBusy,
    now: i64,
    prepared_append: Option<Result<AppendEvidence, NqReaderError>>,
) -> rusqlite::Result<Option<NativeQueueActionFacts>> {
    use NativeQueuePhase::*;
    if !matches!(facts.phase, QueuedWaiting | ObservedInThread) {
        return Ok(Some(facts.clone()));
    }
    // 忙闲不可证（`Unproven`）时连追加证据都不读，保持原阶段/屏障；
    // `Busy` 允许从 `QueuedWaiting` 推进到 `ObservedInThread`（契约 §2.4），
    // 结案门（`ObservedInThread → RepliedCompleted`）在 `reconcile_events` 拦截所有非 `Idle`。
    if busy == NativeQueueReconcileBusy::Unproven {
        return Ok(Some(facts.clone()));
    }
    // 载荷摘要只从账本取（正文不落库、不重算）。
    let payload_hash = match get_row(conn, &facts.action_id)? {
        Some(row) if row.route == ControlRoute::DesktopNativeQueue => row.payload_hash,
        _ => return Ok(Some(facts.clone())),
    };
    // 追加证据只来自 reader 的**同样本**响应（`ReadAppendEvidenceA`）。
    // 父端不重开 rollout、不自己算前缀摘要。
    // P0-5：定位器来源按运行态分两路——
    // * M1 候选：既有 `established()` 单例（行为逐字不变）；
    // * 普通 Windows dev：由**持久动作事实**（设备 + 目标 + 原票）在该实例的
    //   绑定上重建，不依赖内存 offer（重启后仍可原路核对）。
    // 两路都拿不到时保持原阶段/屏障（未知不洗成未发送、不重派）。
    // 普通形态的 scope 与 Expected 必须随本动作下传（不落全局槽）；
    // M1 候选路径两者保持 `None`（行为逐字不变）。
    let mut ordinary_binding: Option<(
        NativeQueueAppThreadLocator,
        crate::remote::codex_native_queue_reader::protocol::Expected,
        crate::remote::codex_native_queue_reader::process::StartupScope,
    )> = None;
    let locator = match established_locator(&facts.watermark.session_meta_id) {
        Some(locator) => locator,
        None => {
            #[cfg(all(
                any(windows, target_os = "macos"),
                any(feature = "codex-native-queue-core", all(debug_assertions, test))
            ))]
            {
                match crate::remote::ordinary_dev_native_send::recover_binding_from_persistent_action(
                    conn,
                    &facts.action_id,
                    &facts.watermark.session_meta_id,
                ) {
                    Some((locator, expected, startup)) => {
                        ordinary_binding = Some((locator.clone(), expected, startup));
                        locator
                    }
                    None => return Ok(Some(facts.clone())),
                }
            }
            #[cfg(not(all(
                any(windows, target_os = "macos"),
                any(feature = "codex-native-queue-core", all(debug_assertions, test))
            )))]
            {
                return Ok(Some(facts.clone()));
            }
        }
    };
    // 普通形态把本动作的 Expected + scope 一并下传（不落全局槽）；
    // M1 候选保持两个 `None`（既有行为逐字不变）。
    let (append_expected, append_startup) = match ordinary_binding.as_ref() {
        Some((_, expected, startup)) => (Some(expected), Some(startup.clone())),
        None => (None, None),
    };
    // **优先消费锁外预取结果**：普通 HTTP 对账已把 reader 移到 DB 锁外
    // （`prepare_reconcile_reader` → `read_append`），这里不得再跑一遍。
    // `None` = 旧路径（M1 / 投递侧），仍在锁内跑 `ReadAppendEvidenceA`（逐字不变）。
    let _ = (&append_expected, &append_startup);
    let append_result = match prepared_append {
        Some(prepared) => prepared,
        None => read_append_for(
            &locator,
            append_expected,
            append_startup,
            &facts.watermark.session_meta_id,
            &facts.watermark,
            facts.observed_user_record_end,
        ),
    };
    let append = match append_result {
        Ok(append) => append,
        Err(error) => {
            // 换代/前缀不符 → 既有 reason；其余不可证（临时 I/O、限额、超时、
            // 协议、来源）**不产生任何认领/结案**，保持原阶段与屏障。
            return match reader_append_reason(&error) {
                Some(reason) => advance_to_unknown(conn, facts, reason, now),
                None => Ok(Some(facts.clone())),
            };
        }
    };
    reconcile_events(
        conn,
        facts,
        &append,
        &payload_hash,
        current_host_generation,
        busy,
        now,
    )
}

/// reader 追加证据失败的 reason 映射（设计 §3）。
///
/// * 换代 / 前缀不符 → 既有 reason（`nq_rollout_generation_changed` /
///   `nq_rollout_prefix_mismatch`），保持屏障；
/// * 其余（临时 I/O、限额、超时、关闭、协议、来源不可证）→ `None`：
///   **不产生任何认领/结案**，保持原阶段与屏障，也不伪造 Tuvis Store 503。
#[cfg(any(windows, target_os = "macos"))]
fn reader_append_reason(error: &NqReaderError) -> Option<&'static str> {
    use crate::remote::codex_native_queue_reader::protocol::ReaderErrorCode;
    match error {
        NqReaderError::Rejected(reader_error) => match reader_error.code {
            ReaderErrorCode::WatermarkGenerationChanged => Some(REASON_ROLLOUT_GENERATION_CHANGED),
            ReaderErrorCode::WatermarkPrefixMismatch | ReaderErrorCode::AppendPrefixMismatch => {
                Some(REASON_ROLLOUT_PREFIX_MISMATCH)
            }
            _ => None,
        },
        _ => None,
    }
}

/// 追加证据事件 → 四向升级判定（保持 / observed / replied / unknown）。
///
/// 所有证据（事件、记录末尾、原字节摘要、可证回合 ID）都来自 `append` 这一次
/// **同样本** reader 响应；**不做文件 I/O**、不重开 rollout、不重算摘要。
///
/// 判定顺序（设计 §3/§6，前置优先级不变）：
/// 1. 损坏记录 → `nq_rollout_malformed`；
/// 2. 中止标记 → `nq_turn_aborted`；
/// 3. 宿主代际未证/已换代 → `nq_host_generation_unproven` /
///    `nq_host_generation_changed`；
/// 4. 原用户字节锚（`stored_user_anchor`）复核 ⇒ 锚丢失/无效/改变走
///    `nq_observed_anchor_changed`（**先于半行**）；
/// 5. 半行（正在写入）→ 维持当前阶段；
/// 6. 用户唯一性 → 0 条维持；多条 ⇒ `nq_ambiguous_user_messages`；
/// 7. **已绑回合 T 的身份核对**（P10）：缺 Started / Started 的 ID 缺失、空或与 T
///    不同 ⇒ `nq_observed_anchor_changed`；候选 Complete 缺 ID 或不等于 T 同样
///    不可用旧 T 替代；多 Started / Complete 先落关系不清；
/// 8. 回合关系与位置白名单 → `nq_turn_relation_unclear`；
/// 9. 结案 / 首次认领。
#[cfg(any(windows, target_os = "macos"))]
fn reconcile_events(
    conn: &Connection,
    facts: &NativeQueueActionFacts,
    append: &AppendEvidence,
    payload_hash: &str,
    current_host_generation: Option<&str>,
    busy: NativeQueueReconcileBusy,
    now: i64,
) -> rusqlite::Result<Option<NativeQueueActionFacts>> {
    use crate::remote::codex_native_queue_reader::protocol::AppendEvent::*;

    let events = &append.events;
    // DAO CAS 的预期原锚快照：位置/ID 来自调用者已读事实，摘要来自附属锚表。
    // 后续所有阶段写入都以这份预期对位，绝不由事务内现查行自证。
    let stored_prefix_digest =
        read_native_queue_observed_prefix_digest_conn(conn, &facts.action_id)?;
    let expected_anchor = NativeQueueExpectedAnchor {
        observed_user_record_end: facts.observed_user_record_end,
        observed_turn_id: facts.observed_turn_id.as_deref(),
        observed_prefix_digest: stored_prefix_digest.as_deref(),
    };
    // `stored_user_anchor` 必须与请求是否有原用户位置精确对应；首认领阶段
    // 收到非空锚属于上下文错配，不进入认领/结案分支。
    if facts.phase == NativeQueuePhase::QueuedWaiting && append.stored_user_anchor.0.is_some() {
        return Ok(Some(facts.clone()));
    }

    // 样本边界校验（设计 §3）：水位长度 ≤ 最后完整边界 ≤ 样本长度；事件末尾
    // 严格递增且落在完整边界内。DTO 异常一律按「证据不可信」处理（不推进）。
    if facts.watermark.file_len > append.last_complete_end
        || append.last_complete_end > append.sample_len
    {
        return Ok(Some(facts.clone()));
    }
    let mut last_end = facts.watermark.file_len;
    for event in events {
        let end = event.record_end();
        if end <= last_end || end > append.last_complete_end {
            return Ok(Some(facts.clone()));
        }
        last_end = end;
    }

    // 先处理任何不可归类的证据：损坏记录与中止标记一律保守 unknown。
    if events
        .iter()
        .any(|event| matches!(event, MalformedRecord { .. }))
    {
        return advance_to_unknown(conn, facts, REASON_ROLLOUT_MALFORMED, now);
    }
    if events
        .iter()
        .any(|event| matches!(event, AbortedMarker { .. }))
    {
        return advance_to_unknown(conn, facts, REASON_TURN_ABORTED, now);
    }

    // Task 3 规则 1：首次认领任何匹配用户记录之前，正向证明「当前宿主 == 原动作宿主」。
    // 换代或代际不可证（探测不全）时即便同批出现完整回合也不认领、不结案：
    // 保守落 unknown，保持屏障，绝不凭同文归因给新宿主。
    let generation_proven = current_host_generation
        .filter(|current| *current == facts.host_generation)
        .is_some();
    if !generation_proven {
        let reason = if current_host_generation.is_some() {
            NQ_HOST_GENERATION_CHANGED
        } else {
            REASON_HOST_GENERATION_UNPROVEN
        };
        return advance_to_unknown(conn, facts, reason, now);
    }

    // ------------------------------------------------------------------
    // P10（设计 §6）：**已绑回合 T 的身份核对**移到通用双端 ID 不等与结案
    // 路径之前，但保留坏记录/中止/宿主/用户唯一性的既有前置顺序。
    //
    // 对 `ObservedInThread(Some(T))`：缺 Started、Started 的 ID 缺失/空或与 T
    // 不同 ⇒ `nq_observed_anchor_changed`；候选 Complete 缺 ID 或不等于 T 同样
    // 不可用旧 T 替代。尚无 Complete 可继续等（不把正在开始的合法 T 判成失败）。
    // ------------------------------------------------------------------
    let anchor_turn = facts
        .observed_turn_id
        .as_deref()
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let started_turn_id = single_turn_id(events, |event| match event {
        TurnStarted { turn_id, .. } => Some(turn_id),
        _ => None,
    });
    let completed_turn_id = single_turn_id(events, |event| match event {
        TurnComplete { turn_id, .. } => Some(turn_id),
        _ => None,
    });
    let started_end = single_record_end(events, |event| match event {
        TurnStarted { record_end, .. } => Some(*record_end),
        _ => None,
    });
    let completed_end = single_record_end(events, |event| match event {
        TurnComplete { record_end, .. } => Some(*record_end),
        _ => None,
    });

    // ------------------------------------------------------------------
    // 原用户字节锚复核（设计 §3）：`stored_user_anchor` 须与原请求有/无及位置
    // 精确对应；`digest:null` 是该位置**失去证据**（不是续读成功锚）。
    // 锚丢失/无效/改变 ⇒ `nq_observed_anchor_changed`，**先于半行**。
    // ------------------------------------------------------------------
    if facts.phase == NativeQueuePhase::ObservedInThread {
        let anchor_intact = match (
            expected_anchor.observed_user_record_end,
            &stored_prefix_digest,
        ) {
            (Some(end), Some(stored_digest)) => {
                match append.stored_user_anchor.0.as_ref() {
                    Some(anchor) if anchor.record_end == end => {
                        // 非空摘要才要求在完整追加边界内；`digest:null` = 该位置
                        // 失去证据 ⇒ 锚失效。
                        match anchor.digest.0.as_deref() {
                            Some(digest) => digest == stored_digest,
                            None => false,
                        }
                    }
                    _ => false,
                }
            }
            _ => false,
        };
        if !anchor_intact {
            return advance_to_unknown(conn, facts, REASON_OBSERVED_ANCHOR_CHANGED, now);
        }
    }

    // 锚已复核通过后才处理半行 = 正在写入：维持当前阶段，下次再读。
    if append.tail_incomplete {
        return Ok(Some(facts.clone()));
    }

    let users: Vec<(u64, Option<String>)> = events
        .iter()
        .filter_map(|event| match event {
            UserMessage { record_end, digest } => Some((*record_end, digest.0.clone())),
            _ => None,
        })
        .collect();
    // 无新增用户消息：任何阶段都维持现状（宿主同代已在上方正向证明）。
    if users.is_empty() {
        return Ok(Some(facts.clone()));
    }
    if users.len() > 1 {
        return advance_to_unknown(conn, facts, REASON_AMBIGUOUS_USER_MESSAGES, now);
    }
    let (user_end, user_digest) = users[0].clone();
    if user_digest.as_deref() != Some(payload_hash) {
        // 恰一条用户消息但与载荷不符（额外/非匹配用户消息）。
        return advance_to_unknown(conn, facts, REASON_AMBIGUOUS_USER_MESSAGES, now);
    }

    // 已观察动作的字节级锚已在上方复核；此处再确认匹配用户记录仍是首认领
    // 那条（末尾未挪动）。任何不符一律保守 unknown，绝不覆盖原锚。
    if facts.phase == NativeQueuePhase::ObservedInThread
        && facts.observed_user_record_end != Some(user_end)
    {
        return advance_to_unknown(conn, facts, REASON_OBSERVED_ANCHOR_CHANGED, now);
    }

    // 唯一候选：整段恰有一条 `UserMessage` 时才存在，位置必须与匹配用户事件
    // 相同，且携带合法的**原字节前缀摘要**（不是正文摘要，绝不拿 payload_hash
    // 比对）。父端只消费 reader 给出的摘要作首次认领载荷；两锚处于同一位置时
    // 才要求两者摘要逐字相符。
    let candidate = append
        .unique_user_candidate
        .0
        .as_ref()
        .filter(|candidate| candidate.record_end == user_end);
    let candidate_digest = candidate.and_then(|candidate| candidate.digest.0.clone());
    if candidate.is_none() || candidate_digest.is_none() {
        return advance_to_unknown(conn, facts, REASON_OBSERVED_ANCHOR_CHANGED, now);
    }
    if let Some(stored) = append.stored_user_anchor.0.as_ref() {
        if stored.record_end == user_end
            && stored.digest.0.as_deref() != candidate_digest.as_deref()
        {
            return advance_to_unknown(conn, facts, REASON_OBSERVED_ANCHOR_CHANGED, now);
        }
    }

    // 多个 Started / Complete 是样本歧义，不从中挑一个；按既有 reason 保守落
    // unknown。必须在已绑 T 的身份判断之前，避免误报成锚丢失。
    let started_count = events
        .iter()
        .filter(|event| matches!(event, TurnStarted { .. }))
        .count();
    let completed_count = events
        .iter()
        .filter(|event| matches!(event, TurnComplete { .. }))
        .count();
    if started_count > 1 || completed_count > 1 {
        return advance_to_unknown(conn, facts, REASON_TURN_RELATION_UNCLEAR, now);
    }

    // 已绑 T 的身份核对（设计 §6）：在原用户锚、半行、用户唯一性都已通过
    // 之后、通用双端 ID 不等与结案之前执行。缺 Started、ID 空/变化，或候选
    // Complete 的 ID 与 T 不同，均不能再拿旧 T 补证。
    if let Some(anchor) = anchor_turn.as_deref() {
        match started_turn_id.as_deref() {
            None => return advance_to_unknown(conn, facts, REASON_OBSERVED_ANCHOR_CHANGED, now),
            Some(started) if started.is_empty() || started != anchor => {
                return advance_to_unknown(conn, facts, REASON_OBSERVED_ANCHOR_CHANGED, now);
            }
            Some(_) => {}
        }
        if completed_end.is_some() {
            match completed_turn_id.as_deref() {
                Some(completed) if !completed.is_empty() && completed == anchor => {}
                _ => {
                    return advance_to_unknown(conn, facts, REASON_OBSERVED_ANCHOR_CHANGED, now);
                }
            }
        }
    }

    // P1-3：按单调字节结束偏移提取回合内事件位置与身份。
    // 任一违例（界外回复、开始/完成位置倒置、双端 ID 冲突、完成但零回复）
    // 一律保守 unknown：不结案、不放闸。
    let replies: Vec<u64> = events
        .iter()
        .filter_map(|event| match event {
            FormalAssistantReply { record_end } => Some(*record_end),
            _ => None,
        })
        .collect();

    // 全称位置约束（任一违例 → `unknown`，不结案、不放闸）：
    // * 回复早于/等于匹配用户记录末尾（用户在场前/同一记录内的回复）；
    // * 存在 TurnStarted 时回复早于/等于其末尾（回合开始前的迟到回复）；
    // * 存在 TurnComplete 时回复不早于其末尾（完成之后的回复，无法归因）；
    // * 开始/完成位置倒置，或完成记录早于匹配用户记录；
    // * 开始与完成的双端非空 ID 不等；
    // * 回合已结束但 0 条合法回复。
    if replies.iter().any(|reply_end| *reply_end <= user_end) {
        return advance_to_unknown(conn, facts, REASON_TURN_RELATION_UNCLEAR, now);
    }
    if let Some(started_end) = started_end {
        if replies.iter().any(|reply_end| *reply_end <= started_end) {
            return advance_to_unknown(conn, facts, REASON_TURN_RELATION_UNCLEAR, now);
        }
    }
    if let Some(completed_end) = completed_end {
        if replies.iter().any(|reply_end| *reply_end >= completed_end) {
            return advance_to_unknown(conn, facts, REASON_TURN_RELATION_UNCLEAR, now);
        }
    }
    if let (Some(started_end), Some(completed_end)) = (started_end, completed_end) {
        if started_end >= completed_end {
            return advance_to_unknown(conn, facts, REASON_TURN_RELATION_UNCLEAR, now);
        }
    }
    if completed_end.is_some_and(|completed_end| completed_end <= user_end) {
        return advance_to_unknown(conn, facts, REASON_TURN_RELATION_UNCLEAR, now);
    }
    let started_id = started_turn_id
        .as_deref()
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let completed_id = completed_turn_id
        .as_deref()
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    if let (Some(started_id), Some(completed_id)) = (&started_id, &completed_id) {
        if started_id != completed_id {
            return advance_to_unknown(conn, facts, REASON_TURN_RELATION_UNCLEAR, now);
        }
    }
    if completed_end.is_some() && replies.is_empty() {
        return advance_to_unknown(conn, facts, REASON_TURN_RELATION_UNCLEAR, now);
    }
    // `NoEvidence` 不是空闲也不是完整回合证明：只有同样本已经给出成对 Started/
    // Complete、合法回复与上述全部锚/位置证明时才按原阶段规则处理；残缺样本
    // 不认领、不结案。
    if busy == NativeQueueReconcileBusy::NoEvidence && completed_end.is_none() {
        return Ok(Some(facts.clone()));
    }
    // 有 Complete 而无唯一 Started / 双端非空 ID，一律保守 unknown；绝不用
    // `expect` 在异常样本上 panic，也不拿旧 T 补缺。
    if completed_end.is_some()
        && (started_end.is_none() || started_id.is_none() || completed_id.is_none())
    {
        return advance_to_unknown(conn, facts, REASON_TURN_RELATION_UNCLEAR, now);
    }

    #[allow(clippy::unnecessary_unwrap)]
    if completed_end.is_some() && !replies.is_empty() {
        // 合法结案的全序白名单（上面的位置约束已保证所有回复严格落在
        // `(max(user_end, started_end), completed_end)` 内）：
        // * 标准回合：`s_end < user_end < r_end < c_end`；
        // * 晚起回合：`user_end < s_end < r_end < c_end`。
        let completed_end = completed_end.expect("completed_end 已判定在场");
        let started_end = started_end.expect("started_end 已在前置守卫中证明在场");
        // 首次观察（QueuedWaiting）只许先落 ObservedInThread，不得一步跳终态。
        // 用户记录末尾、截至该处的前缀摘要（同一次读取产物）、回合锚在同一
        // 事务一次性持久化。
        if facts.phase == NativeQueuePhase::QueuedWaiting || busy == NativeQueueReconcileBusy::Busy
        {
            // 首见即含完成的批次必须自带同一非空 ID 的 TurnStarted(T)；
            // 否则严禁先落 `ObservedInThread(Some(T))` 污染后续轮次。
            let paired = match (&started_id, &completed_id) {
                (Some(started_id), Some(completed_id)) => started_id == completed_id,
                _ => false,
            };
            if !paired {
                return advance_to_unknown(conn, facts, REASON_TURN_RELATION_UNCLEAR, now);
            }
            let Some(prefix_digest) = candidate_digest else {
                return advance_to_unknown(conn, facts, REASON_OBSERVED_ANCHOR_CHANGED, now);
            };
            return advance_to_phase(
                conn,
                facts,
                NativeQueuePhase::ObservedInThread,
                NativeQueuePhaseEvidence {
                    observed_user_record_end: Some(user_end),
                    observed_turn_id: started_id.as_deref().or(completed_id.as_deref()),
                    replied_record_end: None,
                    reason_code: None,
                    observed_prefix_digest: Some(&prefix_digest),
                    completion: None,
                    expected_anchor,
                },
                now,
            );
        }
        // **只有 typed `Idle` 才允许推进到结案**：`Busy` 与 `NoEvidence` 均不得结案、不得清屏障。
        if busy != NativeQueueReconcileBusy::Idle {
            return Ok(Some(facts.clone()));
        }
        // 后续核对（ObservedInThread，字节锚已在上方复核通过）：
        // * 已有回合锚：只有完成事件携带同一 turn_id 才结案；ID 消失/变化一律
        //   保守 unknown（锚不覆盖、绝不替换成新 ID）；
        // * 原回合锚为空（首认领时没有可靠 turn_id）：晚绑定必须同时见到同一
        //   非空 ID `T` 的 `TurnStarted(T)` 与 `TurnComplete(T)`，且回复已由位置
        //   约束证明全落在 `(max(user_end, started_end), complete_end)` 内；
        //   缺失任一端一律 unknown，不绑 `T`、不放闸。
        let bound_turn = match anchor_turn.as_deref() {
            Some(anchor) => {
                if completed_id.as_deref() != Some(anchor) {
                    return advance_to_unknown(conn, facts, REASON_OBSERVED_ANCHOR_CHANGED, now);
                }
                None
            }
            None => {
                let (Some(started_id), Some(completed_id)) = (&started_id, &completed_id) else {
                    // 缺 TurnStarted(T) 或完成记录缺 turn_id：回合关系不可证，不得猜。
                    return advance_to_unknown(conn, facts, REASON_TURN_RELATION_UNCLEAR, now);
                };
                if started_id != completed_id {
                    return advance_to_unknown(conn, facts, REASON_TURN_RELATION_UNCLEAR, now);
                }
                Some(completed_id.as_str())
            }
        };
        // 结案位置直接用 `complete_end`（取消 `unwrap_or(user_end)` 类回填）。
        return advance_to_phase(
            conn,
            facts,
            NativeQueuePhase::RepliedCompleted,
            NativeQueuePhaseEvidence {
                // 与 DAO 的 CAS 守卫一致；值与原锚相同，绝不改写。
                observed_user_record_end: Some(user_end),
                // 已有 ID → None（不覆盖首次观察落下的回合锚）；空 ID → 仅在
                // 本事务里原子绑定一次。
                observed_turn_id: bound_turn,
                replied_record_end: Some(completed_end),
                reason_code: None,
                observed_prefix_digest: None,
                completion: Some(NativeQueueCompletionEvidence {
                    started_record_end: started_end,
                    complete_record_end: completed_end,
                    turn_id: completed_id.as_deref(),
                    started_count: u32::try_from(started_count).unwrap_or(u32::MAX),
                    complete_count: u32::try_from(completed_count).unwrap_or(u32::MAX),
                    formal_reply_count: u32::try_from(replies.len()).unwrap_or(u32::MAX),
                }),
                expected_anchor,
            },
            now,
        );
    }

    // 恰一条精确用户消息，但回复/回合完成尚未齐备 → observed（首次观察落锚）。
    if facts.phase == NativeQueuePhase::QueuedWaiting && candidate_digest.is_none() {
        return advance_to_unknown(conn, facts, REASON_OBSERVED_ANCHOR_CHANGED, now);
    }
    advance_to_phase(
        conn,
        facts,
        NativeQueuePhase::ObservedInThread,
        NativeQueuePhaseEvidence {
            observed_user_record_end: Some(user_end),
            observed_turn_id: started_id.as_deref(),
            replied_record_end: None,
            reason_code: None,
            observed_prefix_digest: candidate_digest.as_deref(),
            completion: None,
            expected_anchor,
        },
        now,
    )
}

/// 事件集合里恰一条匹配 `kind` 的回合 ID（多于一条 ⇒ 样本歧义 ⇒ `None`）。
///
/// wire 空 ID 按**无可证 ID**处理（`Nullable(None)`），绝不发空字符串。
#[cfg(any(windows, target_os = "macos"))]
fn single_turn_id(
    events: &[crate::remote::codex_native_queue_reader::protocol::AppendEvent],
    pick: impl Fn(
        &crate::remote::codex_native_queue_reader::protocol::AppendEvent,
    ) -> Option<&Nullable<String>>,
) -> Option<String> {
    let mut found: Option<Option<String>> = None;
    for event in events {
        if let Some(turn_id) = pick(event) {
            if found.is_some() {
                // 多条同 kind ⇒ 样本歧义：保守视为「无唯一 ID」。
                return None;
            }
            found = Some(turn_id.0.clone());
        }
    }
    // `Nullable(None)` = 无可证 ID；空串按无可证 ID 处理。
    found.flatten().filter(|value| !value.is_empty())
}

/// 事件集合里恰一条匹配 `kind` 的记录末尾（多于一条 ⇒ 样本歧义 ⇒ `None`）。
#[cfg(any(windows, target_os = "macos"))]
fn single_record_end(
    events: &[crate::remote::codex_native_queue_reader::protocol::AppendEvent],
    pick: impl Fn(&crate::remote::codex_native_queue_reader::protocol::AppendEvent) -> Option<u64>,
) -> Option<u64> {
    let mut found: Option<u64> = None;
    for event in events {
        if let Some(record_end) = pick(event) {
            if found.is_some() {
                return None;
            }
            found = Some(record_end);
        }
    }
    found
}

/// CAS 推进到目标阶段并回读（CAS 未命中/同阶段 no-op 都返回当前事实）。
#[cfg(any(windows, target_os = "macos"))]
fn advance_to_phase(
    conn: &Connection,
    facts: &NativeQueueActionFacts,
    target: NativeQueuePhase,
    evidence: NativeQueuePhaseEvidence<'_>,
    now: i64,
) -> rusqlite::Result<Option<NativeQueueActionFacts>> {
    if facts.phase != target {
        // 0 行 = 阶段已被并发入口推进：按持久事实重新读，不覆盖。
        advance_native_queue_phase_conn(
            conn,
            &facts.action_id,
            facts.phase,
            target,
            &evidence,
            now,
        )?;
    }
    read_native_queue_action_conn(conn, &facts.action_id)
}

/// 保守落 `unknown`（保持屏障、不重发）。
#[cfg(any(windows, target_os = "macos"))]
fn advance_to_unknown(
    conn: &Connection,
    facts: &NativeQueueActionFacts,
    reason: &'static str,
    now: i64,
) -> rusqlite::Result<Option<NativeQueueActionFacts>> {
    // `ObservedInThread` 来源的 unknown 也以原行锚/阶段作 CAS 预期；原用户
    // 位置、原 T、原摘要都不覆盖，有效手工放闸记录同样不被回置。
    let stored_prefix_digest =
        read_native_queue_observed_prefix_digest_conn(conn, &facts.action_id)?;
    advance_to_phase(
        conn,
        facts,
        NativeQueuePhase::Unknown,
        NativeQueuePhaseEvidence {
            observed_user_record_end: None,
            observed_turn_id: None,
            replied_record_end: None,
            reason_code: Some(reason),
            observed_prefix_digest: None,
            completion: None,
            expected_anchor: NativeQueueExpectedAnchor {
                observed_user_record_end: facts.observed_user_record_end,
                observed_turn_id: facts.observed_turn_id.as_deref(),
                observed_prefix_digest: stored_prefix_digest.as_deref(),
            },
        },
        now,
    )
}

// ============================================================
// 三入口统一投影与启动恢复
// ============================================================

/// 把一条原生队列动作投影为手机端 JSON（三入口共用，契约 §2.4.5 / §3.3）。
///
/// 首次 POST、同 ID 重放 POST、授权 GET `/codex/action` 必须逐字段一致。
/// 阶段 → `status`/`state`/`draftMayBeKept`/`needsDesktopConfirmation` 的映射
/// 只在本函数一处；`about_to_spawn` 一律按 `unknown` 对外（诚实投影）。
pub(crate) fn project_native_queue_action(
    _conn: &Connection,
    row: &ActionRow,
    nq_row: Option<&NativeQueueActionFacts>,
) -> Option<serde_json::Value> {
    if row.route != ControlRoute::DesktopNativeQueue || row.kind != "send" {
        return None;
    }
    let mut value = match nq_row {
        None => build_projection(
            &row.action_id,
            NativeQueuePhase::Unknown,
            true,
            None,
            None,
            Some(REASON_LEDGER_UNAVAILABLE),
        ),
        Some(facts) => {
            let (phase, reason) = effective_phase_reason(facts);
            let queue_id = match phase {
                NativeQueuePhase::QueuedWaiting
                | NativeQueuePhase::ObservedInThread
                | NativeQueuePhase::RepliedCompleted => facts.cli_queue_id.as_deref(),
                NativeQueuePhase::AboutToSpawn
                | NativeQueuePhase::NotSent
                | NativeQueuePhase::Unknown => None,
            };
            let turn_id = if phase == NativeQueuePhase::RepliedCompleted {
                facts.observed_turn_id.as_deref()
            } else {
                None
            };
            build_projection(
                &row.action_id,
                phase,
                phase != NativeQueuePhase::NotSent && facts.might_have_submitted,
                queue_id,
                turn_id,
                reason,
            )
        }
    };
    if row.barrier_force_released_at.is_some() {
        value["barrierReleased"] = serde_json::json!(true);
    }
    Some(value)
}

/// 持久阶段 → 对外投影阶段与原因码（`about_to_spawn` 按 `unknown` 诚实投影）。
fn effective_phase_reason(facts: &NativeQueueActionFacts) -> (NativeQueuePhase, Option<&str>) {
    match facts.phase {
        NativeQueuePhase::AboutToSpawn => {
            (NativeQueuePhase::Unknown, Some(REASON_LEDGER_COMMIT_FAILED))
        }
        NativeQueuePhase::NotSent => (NativeQueuePhase::NotSent, facts.reason_code.as_deref()),
        NativeQueuePhase::QueuedWaiting => (NativeQueuePhase::QueuedWaiting, Some(REASON_QUEUED)),
        NativeQueuePhase::ObservedInThread => {
            (NativeQueuePhase::ObservedInThread, Some(REASON_OBSERVED))
        }
        NativeQueuePhase::RepliedCompleted => {
            (NativeQueuePhase::RepliedCompleted, Some(REASON_REPLIED))
        }
        NativeQueuePhase::Unknown => (NativeQueuePhase::Unknown, facts.reason_code.as_deref()),
    }
}

/// 统一投影构造（唯一 JSON 形状；字段语义见契约 §3.3/§3.4）。
fn build_projection(
    action_id: &str,
    phase: NativeQueuePhase,
    might_have_submitted: bool,
    cli_queue_id: Option<&str>,
    turn_id: Option<&str>,
    reason_code: Option<&str>,
) -> serde_json::Value {
    use NativeQueuePhase::*;
    let (status, state) = match phase {
        NotSent => (STATUS_NOT_SENT, "rejected"),
        QueuedWaiting => (STATUS_QUEUED, "accepted"),
        ObservedInThread => (STATUS_OBSERVED, "accepted"),
        RepliedCompleted => (STATUS_REPLIED, "accepted"),
        Unknown | AboutToSpawn => (STATUS_UNKNOWN, "unknown"),
    };
    let delivery = match phase {
        NotSent => "not_sent",
        QueuedWaiting | ObservedInThread | RepliedCompleted => "accepted",
        Unknown | AboutToSpawn => "unknown_delivery",
    };
    let draft_may_be_kept = matches!(phase, NotSent | QueuedWaiting | Unknown | AboutToSpawn);
    let needs_desktop_confirmation = matches!(phase, Unknown | AboutToSpawn);
    let receipt_turn_id = if phase == RepliedCompleted {
        turn_id
    } else {
        None
    };
    serde_json::json!({
        "status": status,
        "route": crate::remote::codex_native_queue::ROUTE,
        "actionId": action_id,
        "phase": phase.projected().as_str(),
        "state": state,
        "reasonCode": reason_code,
        "cliQueueId": cli_queue_id,
        "mightHaveSubmitted": might_have_submitted,
        "draftMayBeKept": draft_may_be_kept,
        "needsDesktopConfirmation": needs_desktop_confirmation,
        "position": null,
        "receipt": {
            "actionId": action_id,
            "delivery": delivery,
            "route": crate::remote::codex_native_queue::ROUTE,
            "turnId": receipt_turn_id,
            "envelopeId": cli_queue_id,
            "reasonCode": reason_code,
        },
    })
}

/// 无动作行的 `200 not_sent` 投影（过期原票封印等受控拒绝；0 动作行）。
fn project_not_sent(action_id: &str, reason: &str) -> serde_json::Value {
    build_projection(
        action_id,
        NativeQueuePhase::NotSent,
        false,
        None,
        None,
        Some(reason),
    )
}

/// 过期原票的 `200 not_sent (nq_ticket_expired)` 投影。
///
/// 授权 GET（`GET /codex/action?nq_thread_id=`）在「动作行不存在但携带本设备/
/// 线程的有效已过期原票」时复用同一形状，保证与 POST 过期分支逐字段一致。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn project_native_queue_expired_not_sent(action_id: &str) -> serde_json::Value {
    project_not_sent(action_id, NQ_TICKET_EXPIRED)
}

/// 结案失败兜底投影：磁盘仍是 `about_to_spawn`（对外 `unknown`）。
fn project_frozen_failure(
    facts: &NativeQueueActionFacts,
    reason: &'static str,
) -> serde_json::Value {
    build_projection(
        &facts.action_id,
        NativeQueuePhase::Unknown,
        true,
        None,
        None,
        Some(reason),
    )
}

/// 结案后按持久事实回读并投影。
#[cfg(any(windows, target_os = "macos"))]
fn reload_projection(
    st: &crate::remote::server::RemoteState,
    action_id: &str,
) -> Option<NativeQueueDeliveryOutcome> {
    st.store.with(|conn| {
        let row = get_row(conn, action_id).ok().flatten()?;
        let facts = read_native_queue_action_conn(conn, action_id)
            .ok()
            .flatten();
        project_native_queue_action(conn, &row, facts.as_ref())
            .map(NativeQueueDeliveryOutcome::Projected)
    })
}

/// 启动恢复：把中断遗留的 `about_to_spawn` 收敛为 `unknown`
/// （`nq_interrupted_in_flight`），**严禁重新 spawn**（契约 §5.3）。
pub(crate) fn recover_native_queue_actions(conn: &Connection, now: i64) -> rusqlite::Result<usize> {
    recover_interrupted_native_queue_conn(conn, now)
}

// ============================================================
// 纯工具
// ============================================================

/// SHA-256 hex（小写 64 字符；用于路径/身份摘要）。
fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// 32 字节摘要 → 小写 hex（与 `payload_hash` 同口径比较）。
#[cfg(any(windows, target_os = "macos"))]
fn hex_of_digest(digest: &[u8; 32]) -> String {
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

// ============================================================
// 测试缝（Windows 测试构建或 `native-queue-e2e` 回环宿主；生产默认构建不依赖）
// ============================================================

#[cfg(any(
    all(test, any(windows, target_os = "macos")),
    all(any(windows, target_os = "macos"), feature = "native-queue-e2e")
))]
static TEST_BEFORE_FREEZE_HOOK: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>> =
    std::sync::Mutex::new(None);

#[cfg(any(
    all(test, any(windows, target_os = "macos")),
    all(any(windows, target_os = "macos"), feature = "native-queue-e2e")
))]
pub(crate) fn install_test_before_freeze_hook(hook: Option<Box<dyn FnOnce() + Send>>) {
    *TEST_BEFORE_FREEZE_HOOK
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = hook;
}

#[cfg(any(
    all(test, any(windows, target_os = "macos")),
    all(any(windows, target_os = "macos"), feature = "native-queue-e2e")
))]
fn run_test_before_freeze_hook() {
    let hook = TEST_BEFORE_FREEZE_HOOK
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    if let Some(hook) = hook {
        hook();
    }
}

#[cfg(any(all(test, windows), all(windows, feature = "native-queue-e2e")))]
static TEST_AFTER_FREEZE_HOOK: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>> =
    std::sync::Mutex::new(None);

#[cfg(any(all(test, windows), all(windows, feature = "native-queue-e2e")))]
pub(crate) fn install_test_after_freeze_hook(hook: Option<Box<dyn FnOnce() + Send>>) {
    *TEST_AFTER_FREEZE_HOOK
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = hook;
}

#[cfg(any(all(test, windows), all(windows, feature = "native-queue-e2e")))]
fn run_test_after_freeze_hook() {
    let hook = TEST_AFTER_FREEZE_HOOK
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    if let Some(hook) = hook {
        hook();
    }
}

/// 测试槽位里的 CLI executor 类型。
///
/// T1 的 `NativeQueueCliExecutor` 没有 `Send + Sync` 超 trait，而 `static
/// Mutex` 要求载荷 `Send`，因此槽位显式带上自动 trait。T2 的脚本化 executor
/// 都只有原子/不可变状态，天然满足。
#[cfg(any(all(test, windows), all(windows, feature = "native-queue-e2e")))]
type TestCliExecutor = Arc<dyn NativeQueueCliExecutor + Send + Sync>;

/// 测试注入的 CLI executor（`None` = 未注入；生产路径永不读取）。
#[cfg(any(all(test, windows), all(windows, feature = "native-queue-e2e")))]
static TEST_CLI_EXECUTOR: std::sync::Mutex<Option<TestCliExecutor>> = std::sync::Mutex::new(None);

/// 测试注入的正式 rollout 夹具路径（`None` = 未注入；生产路径永不读取）。
#[cfg(any(all(test, windows), all(windows, feature = "native-queue-e2e")))]
static TEST_FORMAL_ROLLOUT: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

/// 「下一次结案失败」故障开关（只由测试读取并消费一次）。
#[cfg(any(all(test, windows), all(windows, feature = "native-queue-e2e")))]
static FAIL_NEXT_SETTLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 安装/清除测试 CLI executor（全局互斥；建议每用例先 `reset_delivery_test_state`）。
#[cfg(any(all(test, windows), all(windows, feature = "native-queue-e2e")))]
pub(crate) fn install_test_cli_executor(executor: Option<TestCliExecutor>) {
    *TEST_CLI_EXECUTOR
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = executor;
}

/// 读取测试 CLI executor（复制；未注入 = `None`）。
#[cfg(any(all(test, windows), all(windows, feature = "native-queue-e2e")))]
pub(crate) fn test_cli_executor() -> Option<TestCliExecutor> {
    TEST_CLI_EXECUTOR
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// 安装/清除测试正式 rollout 夹具路径。
#[cfg(any(all(test, windows), all(windows, feature = "native-queue-e2e")))]
pub(crate) fn install_test_formal_rollout(path: Option<PathBuf>) {
    *TEST_FORMAL_ROLLOUT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = path;
}

/// 读取测试正式 rollout 夹具路径（复制；未注入 = `None`）。
#[cfg(any(all(test, windows), all(windows, feature = "native-queue-e2e")))]
pub(crate) fn test_formal_rollout() -> Option<PathBuf> {
    TEST_FORMAL_ROLLOUT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// 标记「下一次结案事务必须失败」（T2 覆盖 `nq_ledger_commit_failed`）。
#[cfg(any(all(test, windows), all(windows, feature = "native-queue-e2e")))]
pub(crate) fn fail_next_settle() {
    FAIL_NEXT_SETTLE.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// 消费「下一次结案失败」开关：命中返回 `true` 并复位（一次性）。
#[cfg(any(all(test, windows), all(windows, feature = "native-queue-e2e")))]
pub(crate) fn take_fail_next_settle() -> bool {
    FAIL_NEXT_SETTLE.swap(false, std::sync::atomic::Ordering::SeqCst)
}

/// 清空本模块全部测试缝，并**明确联动**清 T1 的 CLI 计数/宿主/IPC 注入
/// （`codex_native_queue::reset_test_state`），保证 T2 用例从零开始。
///
/// e2e 宿主（非 `cfg(test)`）没有 T1 的计数/注入状态，故只有真实测试构建才
/// 联动复位 T1。
#[cfg(any(all(test, windows), all(windows, feature = "native-queue-e2e")))]
pub(crate) fn reset_delivery_test_state() {
    install_test_cli_executor(None);
    install_test_formal_rollout(None);
    install_test_before_freeze_hook(None);
    install_test_after_freeze_hook(None);
    install_pending_delivery_control_for_test(None);
    crate::database::dao::codex_native_queue::install_test_slow_rollout_hook(None);
    FAIL_NEXT_SETTLE.store(false, std::sync::atomic::Ordering::SeqCst);
    #[cfg(all(test, windows))]
    crate::database::dao::codex_actions::install_test_write_revoke_override(false);
    #[cfg(all(test, windows))]
    crate::remote::codex_native_queue::reset_test_state();
}

/// `native-queue-e2e` 回环宿主的**公开** CLI executor 注入缝（T4-1）。
///
/// 仅 `native-queue-e2e` 特性构建包含本函数；生产候选 exe 与 release 构建
/// 不编译该特性，故测试替身不可达。
#[cfg(all(windows, feature = "native-queue-e2e", not(test)))]
pub fn install_native_queue_e2e_cli_executor(
    executor: Option<Arc<dyn NativeQueueCliExecutor + Send + Sync>>,
) {
    install_test_cli_executor(executor);
}

/// `native-queue-e2e` 回环宿主的**公开**正式 rollout 夹具注入缝（T4-1）。
///
/// 仅 `native-queue-e2e` 特性构建包含本函数；生产构建不编译该特性。
#[cfg(all(windows, feature = "native-queue-e2e", not(test)))]
pub fn install_native_queue_e2e_formal_rollout(path: Option<std::path::PathBuf>) {
    install_test_formal_rollout(path);
}
