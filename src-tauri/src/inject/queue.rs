//! 状态门控队列（W2，裁决 12 / 可输入态口径）：黄入队；会话回到可输入态
//! （红·等待 / 绿·完成空闲——agent 把光标交回输入框的任何时刻）逐条 flush；
//! 一次一条，等下一可输入态 = 单会话串行。红·中断（快照中会话消失）不 flush，挂起明示。
//!
//! ## D24 逐回合派发（T13-T，2026-11-26）
//! 「一次一条」只保证单次调用领一条，挡不住**多唤醒路径复用同一自然终态**
//! （重复跃迁事件 / 60s 扫表 / 启动对账 / 迟到回执）把后继也派出去。判定状态存在
//! DB 的 `inject_relay_barriers`（每会话至多一行，**唯一权威**）：派发一条后必须先
//! 观察到该条开启的回合**运行中**，再回到可输入态，才算下一个自然终态。要点：
//! - 自动接力入口是 [`flush_one_auto`]（事件臂 / 扫表 / 启动对账）；[`flush_one`]
//!   与 jump 是**显式动作**，不受闸门限制，但同样消费当前终态；
//! - **R03（2026-11-27）终态判据收紧**：`Waiting` **永不**是自然终态。只有
//!   `Idle`/`Finished` 且编号选项对话框（审批/问答/计划批准）不在场时，才算
//!   [`NaturalTerminal::NaturalComplete`]——同状态串无法区分「回合自然结束」与
//!   「停在等待态」，没有完成态证据就不猜；对话框在场 → `WaitingForUser`，
//!   其余 → `Undeterminable`，两者一律 `Deferred`（保留队首、零出站）。
//!   自动接力经 `RemoteState.dialog_probe` 复用控制类注入的同一屏读结论；
//! - 进入终端写入阶段后的失败/中止同样消费终态（一次终态只给一次自动派发尝试）；
//!   第二次自动专用复核在任意按键/正文之前失败则例外，允许同一前序恢复后重试；
//! - 未知状态串不触发任何接力；闸门是进程内状态，真进程重启后由启动对账按当时
//!   快照重新判定（通用终端无宿主级回合 id 的已知边界，报告如实申报）。
//!
//! **F01（2026-11-26）扫描纪元约束（review 修复轮次 4 控制者裁决）**：闸门除状态机
//! 外记录派发**提交**时的扫描启动纪元边界。只有 `TransitionEvent.scan_epoch` 严格大于
//! 该边界的运行事件才能把 `AwaitingTurnStart` 推进为 `AwaitingTerminal`；可输入事件
//! 同样要求纪元更大。`scan_epoch` 是产生该跃迁的 `scan_bus::Snapshot.epoch`（扫描
//! **启动**时递增），在 `diff_transitions` 时由 watcher 从 `snap.epoch` 传入——**不是
//! 广播时刻**，因此 watcher 持旧快照被挂起后再广播，旧事件仍是旧纪元，不能冒充新
//! 证据。边界本身在**正文注入写入成功返回后**立即读 `scan_bus::scan_epoch()` 落定：
//! 任何在注入完成前（含注入过程中）启动的扫描，其纪元 ≤ 边界，事件全被拒绝；只有
//! 注入完成后新启动的扫描看到 B 的 Processing/Waiting 才被接受。墙钟 `ts` 仅作 UI，
//! 不参与任何判定。快照/扫表**不推进**闸门：自动接力只由事件消费路径推进，
//! `sweep_if_pending` / `reconcile_once` 仅在 `AwaitingTerminal` 时补投丢失的可输入
//! 事件。liveness 残留：若派发条的运行事件因通道 Lagged 丢失，闸门停在
//! `AwaitingTurnStart`，等下一运行事件/用户显式动作/进程重启对账——「无证据不猜」
//! 的安全停滞，不是多派。
//!
//! ## A1 分层写入确认（M9R Task 5）
//! 注入成功 ≠ 已送达：[`try_flush`] 在注入 Ok 后按直发/插队分派确认
//! （实现全在 `super::confirm`，本模块只接线）——直发以会话文件戳命中定
//! 「已送达」（超时走屏读回查补按回车）；插队以占用排空确认。确认轮询/屏读
//! 全在 DB 锁外（`flush_one` 取件/落账两短临界区结构保证），调用经
//! `RemoteState.confirm_probe` / `injector` 缝——测试零接触真实文件。
//!
//! ## 锁纪律（M4 死锁教训的两侧镜像，勿退化）
//! - `DB.lock()` 临界区内**只做 SQL**（取队首 / 落账两个短临界区）；
//! - 快照复核与注入**零 DB 锁**：`(st.session_source)()` 的生产实现（scan_bus 共享快照）
//!   内部会锁同一把全局 DB（unread / agent_tool 等 DAO）——锁内调用即自锁死锁。
//!
//! ## 对话框在场守卫：自动接力已收口，显式路径仍是已知缺口（R03 更新）
//!
//! **已收口（D24 + R03）**：自动接力（[`flush_one_auto`]：跃迁事件臂 / 60s 扫表 /
//! 启动对账）在投递前经 [`natural_terminal_evidence`] 判终态种类：
//! - `Idle`/`Finished` + 对话框不在场 → `NaturalComplete`（唯一放行形态）；
//! - `Waiting` + 对话框在场（`dialog_probe` 返回 ≥2 项编号选项）→ `WaitingForUser`；
//! - `Waiting` + 对话框不在场 / 屏读不可用（`None`）→ `Undeterminable`；
//! - 运行中三态 → `Undeterminable`；
//!
//! 非 `NaturalComplete` 一律不投递且**不消费队首**（`Deferred`，等完成态证据）。
//! 屏读不可用（非 Windows / 读屏失败）时 `Waiting` **仍然**不放行——能力缺失
//! 只能让判据更保守，不能反过来把「无法证明结束」当成结束。
//!
//! **仍开放（不在 T13-T 范围，未扩大也不缩小既有行为）**：
//! - `remote::api::session_send` 的显式直发（用户点发送——前端 `handleSend` 已有
//!   `probeCardPresence` 前置闸，后端 flush 路径未加屏读门）；
//! - `remote::api::session_queue_jump`（用户点「立即发送」——插队语义，jump=true）；
//! - 前端 `MessageComposer.handleJump` 不经 `probeCardPresence`（只覆盖 `handleSend`）。
//!
//! **后果面**（窗口收窄但未消除）：排队中的普通消息仍可能在显式插队/直发时被打进
//! 待决对话框（多选 Enter = 切换高亮项；审批框可能被读成选项）。显式路径的收口
//! 需要独立的交互语义（二次确认/拒绝文案/回执），不夹带在逐回合派发里。
//!
//! 测试策略（零接触真实 ~/.tuvis）：`flush_one` 的 DB 依赖经 `RemoteState.store`
//! （生产 = `DeviceStore::Global` 即全局 DB 同锁同连接；测试 = 内存库，端点测试
//! 不触真实目录），单测另可拆分内核 [`try_flush`]（快照复核 + 注入 + A1 确认，
//! 零 DB）+ [`settle`]（落账 + 审计，conn 显式注入内存库）直接驱动；两者的组合即
//! `flush_one` 全部行为，组合本身仅 10 行取件/落账薄壳。

use crate::database::dao::inject_queue::{self, QueueRow};
use crate::inject::engine::{InjectAction, WriteEvidence};
use crate::remote::watcher::TransitionEvent;
use crate::session::SessionStatus;

/// 本轮 attempt 的持久认领句柄（Task 7a）：结算必须使用**认领时生成的同一
/// queue_id + token**，不得在结算时重读一个新 token。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DispatchClaim {
    /// 未取得任何持久认领（前置检查失败/无待发）。
    None,
    /// managed OpenCode：仲裁行 reserved → dispatching。
    Legacy,
    /// OpenCode 显式 no_id：inject_queue 行 compat CAS。
    Compat { token: String },
}

/// 投递内核的完整产出：结论 + 实际认领 + 整次 attempt 的结构化写入证据。
#[derive(Clone, Debug)]
pub(crate) struct FlushAttempt {
    pub outcome: FlushOutcome,
    pub claim: DispatchClaim,
    pub write_evidence: WriteEvidence,
}

impl FlushAttempt {
    fn deferred(claim: DispatchClaim) -> Self {
        Self {
            outcome: FlushOutcome::Deferred,
            claim,
            write_evidence: WriteEvidence::None,
        }
    }
}

/// 记录一次注入调用的结构化写入证据：Ok 视为已写入；Err 保留注入器给出的
/// `WriteEvidence`，并与整次 attempt 的既有证据合并（任一环节可能写入即 unknown）。
fn record_inject_result(
    evidence: &mut WriteEvidence,
    result: Result<(), crate::inject::engine::InjectError>,
) -> Result<(), String> {
    match result {
        Ok(()) => {
            *evidence = WriteEvidence::MayHaveWritten;
            Ok(())
        }
        Err(error) => {
            *evidence = (*evidence).merge(error.write_evidence);
            Err(error.message)
        }
    }
}

/// 运行中三态（黄灯）：flush 常规路径不投递（等 agent 交回输入框）
pub fn is_running(status: &SessionStatus) -> bool {
    matches!(
        status,
        SessionStatus::Processing | SessionStatus::Thinking | SessionStatus::Compacting
    )
}

/// 只覆盖通用终端发送。原生面板、无头执行和自动接力各自保留原准入。
pub(crate) fn manual_cli_target(session: &crate::session::Session) -> bool {
    session.pid != 0
        && session.form == crate::session::ProcessForm::Cli
        && matches!(session.agent_type.tool_id(), "claude" | "kimi" | "codex")
}

/// 当前台缓存仍显示忙碌时强制补扫一次。只采信同工具、同会话、同 PID 和目录的唯一目标。
fn refresh_busy_cli(
    st: &crate::remote::server::RemoteState,
    prior: &crate::session::Session,
) -> Option<crate::adapter::scan_bus::FreshSnapshot> {
    let fresh = st.forced_session_snapshot();
    let mut rows = fresh
        .data
        .sessions
        .iter()
        .filter(|s| s.id == prior.id && s.agent_type == prior.agent_type);
    let current = rows.next()?;
    if fresh.degraded
        || rows.next().is_some()
        || !manual_cli_target(current)
        || current.pid != prior.pid
        || current.project_path != prior.project_path
        || current.status == SessionStatus::Waiting
    {
        return None;
    }
    Some(fresh)
}

/// 可输入三态（红·等待 / 绿·完成空闲）：flush 逐条消费队首。
///
/// **R03 注意**：本函数只回答「状态是否允许接管输入行」（显式动作/端点回执用），
/// **不构成**自动接力的合规声明——自动接力要求更强的证据，判据见
/// [`natural_terminal_evidence`]：`Waiting` 在该判据下**永不**是自然终态。
pub fn is_input_ready(status: &SessionStatus) -> bool {
    matches!(
        status,
        SessionStatus::Waiting | SessionStatus::Idle | SessionStatus::Finished
    )
}

/// **R03：自动接力的终态证据种类**。
///
/// 为什么必须分类而不是只看「是否可输入」：`Waiting` 同时覆盖三种完全不同的
/// 现实——① 回合自然结束、agent 把光标交回输入框（可接力）；② 终端停在审批/
/// 问答/计划批准对话框（接力会打字进对话框）；③ 用户主动中断/工具失败/进程
/// 断线后的停摆（接力会打断用户的处置节奏）。三者从状态串上不可区分，唯一能
/// 区分②的是屏读；③根本没有任何证据。因此：
///
/// - [`NaturalTerminal::NaturalComplete`]：有明确完成态（`Idle`/`Finished`）且
///   对话框不在场——**唯一**允许自动接力的形态；
/// - [`NaturalTerminal::WaitingForUser`]：`Waiting` 且屏读确认编号选项对话框在
///   场（等用户裁决）；
/// - [`NaturalTerminal::Undeterminable`]：其余全部（`Waiting` 且无对话框证据 /
///   屏读不可用 / 运行中三态）。
///
/// 语义纪律：**观测较新只能排除旧事件，不能证明结束原因**。没有任何完成态证据
/// 时一律 `Undeterminable`——「不猜」优先于「尽量接力」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NaturalTerminal {
    /// 同一回合自然结束且可接普通消息（`Idle`/`Finished` + 无对话框）
    NaturalComplete,
    /// 屏读确认终端正等用户在编号选项里选一项（审批/问答/计划批准）
    WaitingForUser,
    /// 无法证明是自然结束（Waiting 无对话框证据 / 屏读不可用 / 运行中）
    Undeterminable,
}

impl NaturalTerminal {
    /// 自动接力是否可放行（只有 `NaturalComplete` 可以）
    pub fn allows_auto_relay(self) -> bool {
        matches!(self, NaturalTerminal::NaturalComplete)
    }

    /// 日志/回执用的稳定原因串（不得含 session 内容，只描述判据）
    pub fn reason(self) -> &'static str {
        match self {
            NaturalTerminal::NaturalComplete => "natural_complete",
            NaturalTerminal::WaitingForUser => "waiting_for_user",
            NaturalTerminal::Undeterminable => "undeterminable",
        }
    }
}

/// **R03 纯判据**：会话状态 + 对话框在场探测 + 回合结束证据 → 终态证据种类。
///
/// `dialog_present` 语义（与 [`dialog_presence`] 配套）：
/// - `Some(true)` = 屏读确认编号选项对话框在场（≥2 项）；
/// - `Some(false)` = 屏读成功且确认无编号选项簇；
/// - `None` = 无屏读能力 / 读屏失败 / 无法判定。
///
/// `termination` 语义（R03-2）：宿主视角的回合结束证据（[`crate::session::TurnTermination`]）。
/// `Idle`/`Finished` 只承载**监控颜色**，同一颜色下「自然完成 / 用户取消 / 回合失败 /
/// 会话终结 / 无证据」完全不可区分——只有 `Completed` 能证明「同一回合自然结束」。
///
/// 规则（逐条可测，与实现一一对应）：
/// - `Idle` | `Finished` → `NaturalComplete`，**仅当** `termination == Completed`
///   **且** `dialog_present == Some(false)`（屏读成功且确认无编号选项簇）；其余
///   termination（取消/失败/会话终结/无证据）与 `dialog_present == None`（无屏读
///   能力/读屏失败）一律 `Undeterminable`；
/// - `Waiting` → 不是自然终态：`Some(true)` → `WaitingForUser`；否则 `Undeterminable`
///   （无对话框证据 / 屏读不可用都不能证明是自然结束）；
/// - `Processing` / `Thinking` / `Compacting` → `Undeterminable`。
///
/// **`None` = 不可判定，不释放**：`None` 既不是「对话框在场」也不是「无对话框」，
/// 而是「没有屏读证据」。非 Windows / 无屏读能力 / 读屏失败时，即使完成态 + `Completed`
/// 也判 `Undeterminable`——证据不足不授予自动接力资格（只有屏读成功且 `Some(false)` +
/// `Completed` 才是 `NaturalComplete`）。这是刻意的保守语义，不是「永久停用」的缺陷
/// 修补点：授予写资格必须靠可核对的证据。
pub fn natural_terminal_evidence(
    status: &SessionStatus,
    dialog_present: Option<bool>,
    termination: crate::session::TurnTermination,
) -> NaturalTerminal {
    use crate::session::TurnTermination;
    match status {
        SessionStatus::Idle | SessionStatus::Finished => {
            if dialog_present == Some(true) {
                NaturalTerminal::WaitingForUser
            } else if termination == TurnTermination::Completed && dialog_present == Some(false) {
                NaturalTerminal::NaturalComplete
            } else {
                // 取消/失败/会话终结/无证据：颜色是绿，但证明不了「同一回合自然结束」
                NaturalTerminal::Undeterminable
            }
        }
        SessionStatus::Waiting => {
            if dialog_present == Some(true) {
                NaturalTerminal::WaitingForUser
            } else {
                NaturalTerminal::Undeterminable
            }
        }
        SessionStatus::Processing | SessionStatus::Thinking | SessionStatus::Compacting => {
            NaturalTerminal::Undeterminable
        }
    }
}

/// **R03-2：非 Completed 终态的稳定原因串**（日志区分 aborted/failed/session_ended/
/// unknown；`Completed` 返回 None——由 `NaturalTerminal::reason()` 覆盖正常面）。
pub fn non_completed_termination_reason(
    termination: crate::session::TurnTermination,
) -> Option<&'static str> {
    use crate::session::TurnTermination;
    match termination {
        TurnTermination::Completed => None,
        TurnTermination::Aborted => Some("turn_termination_aborted"),
        TurnTermination::Failed => Some("turn_termination_failed"),
        TurnTermination::SessionEnded => Some("turn_termination_session_ended"),
        TurnTermination::Unknown => Some("turn_termination_unknown"),
    }
}

/// wire 状态名 → SessionStatus（serde 单源反序列化，与 watcher::status_wire 互逆——
/// 不做「变体名小写 == wire 串」的隐式约定推导，先例警告见 session/model.rs tool_id 注释）
fn status_from_wire(s: &str) -> Option<SessionStatus> {
    serde_json::from_value(serde_json::Value::String(s.to_string())).ok()
}

/// 跃迁事件的 to（wire 字符串形态）是否可输入态；未知串保守判否（不触发 flush）
fn is_input_ready_str(wire: &str) -> bool {
    status_from_wire(wire).is_some_and(|s| is_input_ready(&s))
}

/// 跃迁事件的 to（wire 字符串形态）是否运行中三态（D24：观察到该条开启的回合）
fn is_running_str(wire: &str) -> bool {
    status_from_wire(wire).is_some_and(|s| is_running(&s))
}

// ===== D24（T13-T，2026-11-26）：通用终端逐回合派发 =====
//
// 通用终端没有宿主级回合 id，唯一可用的「自然终态」证据是会话状态边沿：一次派发
// 之后必须先观察到**运行中**（该条开启的回合确实起跑），再回到**可输入态**，才算
// 下一个自然终态。基线的队首逐项领取只保证「一次调用一条」，挡不住多唤醒路径
// （重复跃迁事件 / 60s 扫表 / 启动对账 / 迟到回执）把**同一个终态**复用成第二次
// 派发——A 的自然终态派 B 后，扫表看到状态仍是 Waiting（B 的回合还没被扫描到），
// 就会把 C 也派出去。
//
// ## 修复轮次 4：DB 单一权威（`inject_relay_barriers`）
//
// 判定状态**只**存在 DB 屏障表里，进程内**没有任何**闸门状态。历史上曾有一份内存
// `TerminalGate`（Ready/Dispatching/AwaitingTurnStart/AwaitingTerminal + epoch +
// hydrated + protected_item），它带来三个结构性缺陷，评审反复指出：
// 1. **提交窗口只推进 DB 不推进内存** → 同一会话在重启前后看到不同的证据门槛；
// 2. **投影跨临界区** → 内存 epoch 与 DB 边界可能不同，终态事件永远进不来（卡死）；
// 3. **abort 写失败不可恢复** → 内存收口成功、DB 停在 `committed=0`（永不可推进）。
//
// 现在：
// - 自动 claim **只读 DB**：无行（首条终态）→ 允许；`awaiting_turn_start`（含
//   `committed=0`）→ Deferred；`awaiting_terminal` 需 `committed==1` +
//   `agent_type` 匹配 + `snapshot_ready`；读错 → Deferred（不猜）。
// - 正文写入前写 `committed=0` 占位（`claim_barrier_placeholder_conn`），失败 →
//   Deferred（零出站）；正文写入成功后 upsert 成 `committed=1`（单次采样 epoch），
//   失败 → `HeldReserved`。
// - 可输入事件过滤**只读 DB**：无行 → true；有行 → `committed==1 && (异代 || epoch
//   严格更大)`；读错 → false。
// - 运行事件**只写 DB**（`mark_barrier_turn_started_conn`，条件推进）。
// - 未提交返回通常在 [`settle`] 里把**本次**的 `committed=0` 占位提升为已消费
//   （`committed=1` + 结算时刻 epoch）——abort 的写失败由这里兜底；唯一例外是
//   第二次自动专用复核的零出站 Deferred：撤销自己的占位，不虚构一个不可能完成的
//   committed turn 屏障，同一合法前序恢复后可重试。
//
// 显式动作（用户发送/插队）**不受屏障门限制**（用户意图 ≠ 自动接力），但同样写屏障
// 占位并提交，因此其后的自动接力仍要等这条开启的回合自然结束。
//
// 作用域说明：`GateScope` 现在只服务于**强制 held 集**（进程内兜底，见下）。

/// 闸门作用域：生产全局库（key 0）/ 测试内存库（以 Arc 地址为 key，`Weak` 判存活）
#[derive(Clone)]
enum GateScope {
    Global,
    Owned(std::sync::Weak<std::sync::Mutex<rusqlite::Connection>>),
}

impl GateScope {
    fn of(store: &crate::remote::pairing::DeviceStore) -> Self {
        match store {
            crate::remote::pairing::DeviceStore::Global => Self::Global,
            crate::remote::pairing::DeviceStore::Owned(arc) => {
                Self::Owned(std::sync::Arc::downgrade(arc))
            }
        }
    }

    fn key(&self) -> usize {
        match self {
            Self::Global => 0,
            Self::Owned(weak) => weak.as_ptr() as usize,
        }
    }

    /// 作用域仍存活（Global 恒活；内存库随 DeviceStore 的 Arc 存活）
    fn is_alive(&self) -> bool {
        match self {
            Self::Global => true,
            Self::Owned(weak) => weak.strong_count() > 0,
        }
    }
}

/// 强制 held 条目（作用域 + 稳定原因码）。
struct ForcedHeldEntry {
    scope: GateScope,
    reason: String,
}

/// **F03 repair round 3/4：进程内强制 held 集**（key = (队列库作用域, item_id)）。
///
/// 落库失败时 DB 行仍是 pending——自动路径会反复领取。此集合是最后一道进程内闸：
/// `flush_one_full`（自动接力 / 扫表 / 启动对账 / 事件臂 / session-send 直发）
/// 遇到它一律 Deferred（不跳过它派后继）；显式 retract/edit 可清除。
/// 原因码区分两种：
/// - `held_persist_failed`：held 与 failed 双写失败（正文**未写入**）；
/// - `sent_persist_failed`：正文已注入但 mark_sent 落账失败（**可能已发送**）——
///   普通显式 jump 重试必须被挡住，只允许编辑/撤回或人工核对后新建。
///
/// **进程重启后丢失**——存储写入失败意味着库本身不可写，重启后的 DB 状态需人工
/// 核对（已在报告/文案如实申报，不宣称已持久保留）。
static FORCED_HELD_ITEMS: once_cell::sync::Lazy<
    std::sync::Mutex<std::collections::HashMap<(usize, i64), ForcedHeldEntry>>,
> = once_cell::sync::Lazy::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

/// 把 item 加入强制 held 集（落库失败兜底；短临界区，无 IO/无 DB 锁）
fn force_hold_item(st: &crate::remote::server::RemoteState, item_id: i64, reason: &str) {
    let scope = GateScope::of(&st.store);
    let key = (scope.key(), item_id);
    let mut set = FORCED_HELD_ITEMS.lock().unwrap_or_else(|e| e.into_inner());
    set.retain(|_, entry| entry.scope.is_alive());
    set.insert(
        key,
        ForcedHeldEntry {
            scope,
            reason: reason.to_string(),
        },
    );
}

/// 清除 item 的强制 held 标记（显式 retract/edit，或 DB 已落成 held/failed/sent）
pub(crate) fn clear_forced_held_item(st: &crate::remote::server::RemoteState, item_id: i64) {
    let scope = GateScope::of(&st.store);
    let key = (scope.key(), item_id);
    let mut set = FORCED_HELD_ITEMS.lock().unwrap_or_else(|e| e.into_inner());
    set.retain(|_, entry| entry.scope.is_alive());
    set.remove(&key);
}

/// 该 item 是否在进程内强制 held 集（自动路径必须视为 held）
pub(crate) fn is_forced_held_item(st: &crate::remote::server::RemoteState, item_id: i64) -> bool {
    forced_held_reason(st, item_id).is_some()
}

/// **单测用：只清掉某个队列库作用域的进程内状态，模拟「进程重启」**。
///
/// 修复轮次 4 起进程内只剩**强制 held 集**（DB 屏障是唯一权威，无内存闸门需要清）。
/// 保留本函数签名是为了让既有测试（R01/R02）继续表达「新进程」语义：真进程重启后
/// 该 static 归零，只有 SQLite 存活。
///
/// **必须按作用域清（不能 `.clear()` 全表）**：这个 static 是进程级共享的，而
/// `cargo test` 默认多线程并行——整表清空会把别的测试（各自独立的内存库作用域）
/// 刚建立的强制 held 抹掉，造成随机假红。作用域 key 由 `GateScope` 给出。
#[cfg(test)]
pub(crate) fn reset_scope_state_for_test(store: &crate::remote::pairing::DeviceStore) {
    let scope = GateScope::of(store);
    let key = scope.key();
    FORCED_HELD_ITEMS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|(held_key, _), _| *held_key != key);
}

/// 强制 held 原因码（None = 不在集合；`sent_persist_failed` 需阻断普通 jump 重试）
pub(crate) fn forced_held_reason(
    st: &crate::remote::server::RemoteState,
    item_id: i64,
) -> Option<String> {
    let scope = GateScope::of(&st.store);
    let key = (scope.key(), item_id);
    let mut set = FORCED_HELD_ITEMS.lock().unwrap_or_else(|e| e.into_inner());
    set.retain(|_, entry| entry.scope.is_alive());
    set.get(&key).map(|entry| entry.reason.clone())
}

// ===== R02（修复轮次 1）：进程代际 =====
//
// 扫描纪元（`scan_bus::SCAN_EPOCH`）是**进程内**计数器，每次进程启动从 0 开始。
// 因此「事件纪元 > 屏障纪元」这个判据只在同一进程内成立；跨进程比较毫无意义
// （新进程的 epoch 1 可能小于旧进程的 epoch 500，而它其实启动得更晚）。
//
// `process_boot_id` 给每个进程一个不可比的新 id（启动墙钟 + pid + 8 位随机 hex），
// 写进屏障行；推进条件因此变成「异代 → 任意事件可推进；同代 → 严格比较 epoch」。

/// 本进程的代际标识（首次调用时生成，进程内恒定）。
static PROCESS_BOOT: once_cell::sync::Lazy<std::sync::Mutex<Option<String>>> =
    once_cell::sync::Lazy::new(|| std::sync::Mutex::new(None));

/// 当前进程代际 id（`"{start_ms}-{pid}-{8hex}"`）。首次取时生成并缓存。
pub(crate) fn process_boot_id() -> String {
    let mut slot = PROCESS_BOOT.lock().unwrap_or_else(|e| e.into_inner());
    slot.get_or_insert_with(|| {
        let start_ms = chrono::Utc::now().timestamp_millis();
        let pid = std::process::id();
        let rand: u32 = rand::random();
        format!("{start_ms}-{pid}-{rand:08x}")
    })
    .clone()
}

/// **单测用：把进程代际强制为给定值**（模拟「上一个进程」写入的屏障行）。
///
/// **仅测试**：`PROCESS_BOOT` 是进程级 static，`cargo test` 默认多线程并行——调用方
/// **必须持 [`crate::adapter::scan_bus::test_guard`]** 串行化（R02 用例已持该锁）。
/// 生产路径没有等价写入口（真进程重启由操作系统重新加载 static）。
#[cfg(test)]
pub(crate) fn set_process_boot_for_test(id: &str) {
    *PROCESS_BOOT.lock().unwrap_or_else(|e| e.into_inner()) = Some(id.to_string());
}

// ===== R02（2026-11-26 第二轮 review 修复）：接力屏障的 DB 接线 =====
//
// [设计] 屏障表 `inject_relay_barriers` 的 DAO 见
// [`crate::database::dao::inject_relay_barrier`]；本段只做**接线**（读恢复 / 两阶段
// 写 / 放行时原子替换），不重新设计持久化层。

/// 墙钟毫秒（屏障 `updated_at` 字段；只作运维观察，不参与任何判定）
fn barrier_now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// **R03-4（Major A）：运行事件推进屏障的 pid 来源 = 事件自带的 `source_pid`。**
///
/// 旧实现（轮 3）在**消费时**另取一份动作路径快照的 pid：事件产生与消费之间宿主
/// 改绑时，旧事件会借当前 pid 推进屏障。现在 pid 与 `scan_epoch` 一样在 diff 时从
/// **同一份快照**打进事件；`source_pid == 0`（手工构造 / 旧 wire）→ 不可核验 →
/// 不推进（停用面，见报告）。
///
/// 返回值语义（debug 日志用）：`Some(reason)` = 明确拒绝；`None` = 可推进。
fn running_event_reject_reason(source_pid: u32, barrier_target_pid: i64) -> Option<&'static str> {
    if source_pid == 0 {
        return Some("no_source_pid");
    }
    if barrier_target_pid <= 0 {
        return Some("barrier_pid_unverifiable");
    }
    if source_pid as i64 != barrier_target_pid {
        return Some("source_pid_mismatch");
    }
    None
}

/// 读 DB 屏障（None = 无在途接力；`Err` = 读失败，调用方必须按「状态未知」处置）。
///
/// 生产路径一律用 `try_get_barrier_conn`：把读失败压成 None 等价于「无屏障」，会在
/// 重启后放过后继。调用方一律按「读错 → 保守拒绝/Deferred」处置（无缓存、可在下个
/// 事件/claim 重试）。
fn read_barrier(
    st: &crate::remote::server::RemoteState,
    session_id: &str,
) -> Result<Option<crate::database::dao::inject_relay_barrier::RelayBarrier>, String> {
    st.store
        .with(|conn| {
            crate::database::dao::inject_relay_barrier::try_get_barrier_conn(conn, session_id)
        })
        .map_err(|e| e.to_string())
}

/// 屏障读取/写入失败的统一日志（`action` 用 ASCII 标签：便于 grep，且避免把裸中文
/// 错误串引入棘轮计数）。
///
/// 文案必须写明「本次仅进程内闸门生效（重启后该等待丢失）」——用户/后续排查据此
/// 知道重启后该等待会丢失，而不是以为已经落库。**例外**：claim 预写与提交
/// （`committed=1`）的失败**不是**「只进程内生效」，而是硬失败（Deferred /
/// `HeldReserved`），调用点另有日志。
fn log_barrier_error(action: &str, session_id: &str, e: impl std::fmt::Display) {
    log::error!(
        "R02 接力屏障{action}失败（会话 {session_id}）：{e}——本次仅进程内闸门生效（重启后该等待丢失）"
    );
}

/// **推进屏障到 `awaiting_terminal`**（运行事件路径，修复轮次 4：**只写 DB**）。
///
/// `event_scan_epoch == 0` = 无纪元证据（旧实现/无扫描归属），直接返回：0 不能当作
/// 「扫描晚于边界」。
///
/// **R03-4（Major A）**：`source_pid` 来自**事件本身**（diff 时从同一份快照填入），
/// 只接受 `source_pid != 0 && source_pid == barrier.target_pid`；任何不匹配 / 不可
/// 核验 → **不推进**（停用面，不猜）。绝不在此另取快照 pid 补齐——那正是旧实现的
/// 「旧事件借当前 pid 推进」缺陷。
#[cfg(test)]
#[allow(dead_code)]
fn note_turn_running_event(
    st: &crate::remote::server::RemoteState,
    session_id: &str,
    agent_type: &str,
    event_scan_epoch: u64,
    source_pid: u32,
) {
    if event_scan_epoch == 0 {
        log::debug!(
            "R02 自动接力：忽略无扫描纪元的运行事件（会话 {session_id} 工具 {agent_type}）"
        );
        return;
    }
    let barrier = match read_barrier(st, session_id) {
        Ok(Some(barrier)) => barrier,
        Ok(None) => return, // 无在途接力：没有可推进的屏障
        Err(e) => {
            log_barrier_error("read(advance)", session_id, e);
            return;
        }
    };

    if let Some(reason) = running_event_reject_reason(source_pid, barrier.target_pid) {
        log::debug!(
            "R02 自动接力：运行事件 pid 不可采信（会话 {session_id} 工具 {agent_type} 事件 pid={source_pid} 屏障 pid={} 原因 {reason}）——不推进屏障",
            barrier.target_pid
        );
        return;
    }
    let now = barrier_now_ms();
    let current_boot = process_boot_id();
    match st.store.with(|conn| {
        crate::database::dao::inject_relay_barrier::mark_barrier_turn_started_conn(conn, session_id, agent_type, event_scan_epoch as i64, &current_boot, source_pid as i64, now)
    }) {
        Ok(true) => log::debug!(
            "R02 接力屏障推进到 awaiting_terminal（会话 {session_id} 工具 {agent_type}，事件纪元 {event_scan_epoch}，pid {source_pid}）"
        ),
        Ok(false) => {}
        Err(e) => log_barrier_error("advance(turn-start)", session_id, e),
    }
}

/// 自动接力的**屏障门判定**（只读，不写任何东西；修复轮次 5 拆出）。
///
/// 判定顺序：
/// 1. 读屏障失败 → 不允许（不猜：把读错当「无屏障」会在重启后放过后继）；
/// 2. 无屏障行 → 允许（F01「首条终态」例外：没有在途接力，可派一条）；
/// 3. `awaiting_turn_start`（含 `committed=0`）→ 不允许（该条回合尚未被观察到
///    起跑；占位预写更不算）；
/// 4. `awaiting_terminal` → 需 `committed==1` + `agent_type` 与本次条目一致 +
///    `snapshot_ready`，三者缺一不允许。
///
/// **不写任何状态**：占位预写发生在 reservation 成功之后（见 `try_flush_with`），
/// 这样 CAS 输家与所有零写入早退都不会碰屏障行。
#[cfg(test)]
#[allow(dead_code)]
fn barrier_gate_allows_auto(
    st: &crate::remote::server::RemoteState,
    session_id: &str,
    item: &QueueRow,
    snapshot_ready: bool,
    current_pid: u32,
) -> bool {
    use crate::database::dao::inject_relay_barrier::{
        COMMITTED_CONFIRMED, PHASE_AWAITING_TURN_START,
    };
    let barrier = match read_barrier(st, session_id) {
        Ok(barrier) => barrier,
        Err(e) => {
            log_barrier_error("read(auto-gate)", session_id, e);
            return false;
        }
    };
    let Some(barrier) = barrier else {
        return true;
    };
    if barrier.phase == PHASE_AWAITING_TURN_START {
        log::debug!(
            "R02 自动接力：屏障等待该条回合起跑（会话 {session_id} item={} committed={}）——本轮不派后继",
            barrier.item_id,
            barrier.committed
        );
        return false;
    }
    if barrier.committed != COMMITTED_CONFIRMED {
        log::debug!(
            "R02 自动接力：屏障未标记为已提交（committed={}，会话 {session_id} item={}）——本轮不派后继",
            barrier.committed,
            barrier.item_id
        );
        return false;
    }
    if barrier.agent_type != item.agent_type {
        log::debug!(
            "R02 自动接力：屏障归属工具（{}）与本次条目（{}）不一致（会话 {session_id}）——本轮不派后继",
            barrier.agent_type,
            item.agent_type
        );
        return false;
    }
    if !snapshot_ready {
        log::debug!(
            "R02 自动接力：屏障等待自然终态，但当前快照不能证明可接普通消息（会话 {session_id} item={}）——本轮不派后继",
            barrier.item_id
        );
        return false;
    }
    // **R03-3（Major 1）：屏障必须绑定同一目标进程。** `target_pid <= 0`（老行 /
    // 不可核验）或与当前快照 pid 不符（宿主改绑/重连）→ 不放行，Deferred + warn。
    // 旧进程回合的终态不得为新进程的接力背书。
    if barrier.target_pid <= 0 || current_pid == 0 || barrier.target_pid != current_pid as i64 {
        log::warn!(
            "R03-3 自动接力：屏障目标 pid（{}）与当前快照 pid（{}）不可核验/不一致（会话 {session_id} item={}）——不放行后继",
            barrier.target_pid,
            current_pid,
            barrier.item_id
        );
        return false;
    }
    true
}

/// 显式派发（用户发送 / 插队）写占位预写（`committed = 0`，修复轮次 4：**只写 DB**）。
///
/// 显式路径不受屏障门限制，但同样要建立「本次派发的回合尚未被观察到起跑」的事实：
/// - 本次条目可能不是队首，重启后 `next_pending_conn` 会直接返回 C —— 会话级屏障
///   是唯一能挡住它的记录；
/// - 正文写入成功后由 [`note_dispatch_committed`] 把它提升为 `committed=1`。/// 显式派发（用户发送 / 插队）写占位预写（`committed = 0`，修复轮次 4：**只写 DB**）。
///
/// 显式路径不受屏障门限制，但同样要建立「本次派发的回合尚未被观察到起跑」的事实：
/// - 本次条目可能不是队首，重启后 `next_pending_conn` 会直接返回 C —— 会话级屏障
///   是唯一能挡住它的记录；
/// - 正文写入成功后由 [`note_dispatch_committed`] 把它提升为 `committed=1`。
///
/// 返回 false = 预写失败（调用方必须零出站）。
fn note_dispatch_started(
    st: &crate::remote::server::RemoteState,
    session_id: &str,
    item: &QueueRow,
    target_pid: u32,
    binding: &RelayDispatchBinding,
) -> bool {
    use crate::database::dao::inject_relay_barrier::claim_barrier_placeholder_with_relay_conn;
    let claim_epoch = crate::adapter::scan_bus::scan_epoch();
    let now = barrier_now_ms();
    let current_boot = process_boot_id();
    match st.store.with(|conn| {
        claim_barrier_placeholder_with_relay_conn(
            conn,
            session_id,
            item.id,
            &item.agent_type,
            claim_epoch as i64,
            &current_boot,
            target_pid as i64,
            now,
            binding.previous_turn_id.as_deref(),
            &binding.source_channel,
            &binding.dispatch_action_id,
        )
    }) {
        Ok(()) => true,
        Err(e) => {
            log::error!(
                "R02 显式派发屏障占位预写失败（会话 {session_id} item={}）：{e}——拒绝本次派发（零出站），行保留",
                item.id
            );
            false
        }
    }
}

/// **派发提交**（修复轮次 4：**只写 DB**）：正文注入写入成功返回后调用，把屏障置
/// `committed = 1` 并刷新 `epoch` / `boot_id`。返回 `Err`（DB 写失败）时调用方必须走
/// `HeldReserved`——正文已经进了宿主，没有屏障就等于「重启后没有任何记录挡住后继」。
///
/// 在**正文写入之前**已经由 [`note_dispatch_started`] / [`claim_terminal_for_auto`]
/// 写了 `committed=0` 的占位；本次只是提升它（行不存在时会 INSERT 重建）。
fn note_dispatch_committed(
    st: &crate::remote::server::RemoteState,
    session_id: &str,
    item: &QueueRow,
    target_pid: u32,
) -> Result<(), String> {
    use crate::database::dao::inject_relay_barrier::commit_barrier_conn;
    // 只采样一次 epoch（DB 与后续判定用同一个值）。
    let epoch = crate::adapter::scan_bus::scan_epoch();
    let now = barrier_now_ms();
    let current_boot = process_boot_id();
    // 测试缝：在写库**之前**执行一次（构造「采样 → 事件到达 → 提交」的交错）
    run_before_commit_barrier_hook();
    st.store
        .with(|conn| {
            commit_barrier_conn(conn, session_id, item.id, &item.agent_type, epoch as i64, &current_boot, target_pid as i64, now)
        })
        .map_err(|e| {
            log::error!(
                "R02 接力屏障提交失败（会话 {session_id} item={}）：{e}——正文已写入，本次结果按 HeldReserved 处置（保留占位、重启后队首仍阻塞）",
                item.id
            );
            e.to_string()
        })
}

/// **单测用确定性故障缝（修复轮次 5：按 session 绑定）**：让该会话的**下一次**
/// promote（占位提升）失败。
///
/// 为什么按会话绑定：`cargo test` 默认多线程并行，进程级 bool 会被别的测试串用
/// （评审 Important 3）。绑定 session_id 后，只有匹配的那一次调用消费并失败。
///
/// 只影响 `promote`（`abort` 与 `settle` 共用），不影响 `claim`/`commit`。
#[cfg(test)]
static FAIL_NEXT_PROMOTE_FOR: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// 单测用：让该会话的下一次 promote 失败（一次性，匹配即清除）。
#[cfg(test)]
pub(crate) fn fail_next_promote_for_test(session_id: &str) {
    *FAIL_NEXT_PROMOTE_FOR
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(session_id.to_string());
}

/// 消费一次故障缝（生产恒 false）。
fn promote_failure_armed(session_id: &str) -> bool {
    #[cfg(test)]
    {
        let mut slot = FAIL_NEXT_PROMOTE_FOR
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if slot.as_deref() == Some(session_id) {
            *slot = None;
            true
        } else {
            false
        }
    }
    #[cfg(not(test))]
    {
        let _ = session_id;
        false
    }
}

/// **单测用确定性故障缝（修复轮次 5）：在 `commit_barrier_conn` 被调用【之前】执行
/// 一次**（用于构造「采样 epoch → 投喂运行事件 → 再写提交」的交错）。
///
/// 为什么必须在 DB 写之前：要复现的时序是「正文已写入、提交边界已采样，但提交写库
/// 还没发生」——此时运行事件可能到达。若放在写之后，pending 证据已被提交消费掉，
/// 就复现不了。
#[cfg(test)]
static BEFORE_COMMIT_BARRIER_WRITE: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>> =
    std::sync::Mutex::new(None);

/// 单测用：设置一次性「提交写库前」钩子。
#[cfg(test)]
pub(crate) fn set_before_commit_barrier_hook_for_test(hook: Box<dyn FnOnce() + Send>) {
    *BEFORE_COMMIT_BARRIER_WRITE
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(hook);
}

/// 消费「提交写库前」钩子（生产无事可做）。
fn run_before_commit_barrier_hook() {
    #[cfg(test)]
    {
        let hook = BEFORE_COMMIT_BARRIER_WRITE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(hook) = hook {
            hook();
        }
    }
}

/// 把**本次** claim 的 `committed=0` 占位提升为已消费（abort 与 settle 共用）。
///
/// 返回 `false` 表示「没有匹配行」或「故障缝触发」——调用方按保守处理（不动行）。
fn promote_own_placeholder(
    conn: &rusqlite::Connection,
    session_id: &str,
    item_id: i64,
    epoch: u64,
) -> rusqlite::Result<bool> {
    if promote_failure_armed(session_id) {
        return Err(rusqlite::Error::InvalidQuery);
    }
    crate::database::dao::inject_relay_barrier::promote_own_placeholder_conn(
        conn,
        session_id,
        item_id,
        epoch as i64,
        &process_boot_id(),
        barrier_now_ms(),
    )
}

/// 撤销第二次自动复核失败留下的未提交占位。该分支尚未写任何按键/正文，
/// 不可能出现携带本次 dispatch_action_id 的 turn；提升为 committed 只会让同一
/// 前序恢复后仍被 `previous_turn_id == observation.turn_id` 永久挡住。
/// 仅删除同 item 的 committed=0 行，绝不触碰已提交或指向其它条目的屏障。
fn discard_own_uncommitted_placeholder(
    conn: &rusqlite::Connection,
    session_id: &str,
    item_id: i64,
) -> rusqlite::Result<bool> {
    let affected = conn.execute(
        "DELETE FROM inject_relay_barriers
          WHERE session_id = ?1 AND item_id = ?2 AND committed = ?3",
        rusqlite::params![
            session_id,
            item_id,
            crate::database::dao::inject_relay_barrier::COMMITTED_PLACEHOLDER
        ],
    )?;
    Ok(affected > 0)
}

/// **未提交派发的收口**（修复轮次 4：只把**自己的** `committed=0` 提升为已消费）。
///
/// 正文确定未写入（commit 失败走 `HeldReserved`，不在此路径）→ 把这次终态标记为已
/// 消费是安全的，并让后续真实起跑事件能推进它（可恢复，不永久停滞）。
/// `settle` 的对应分支会做同一件事（写失败时的兜底）；第二次复核的零出站
/// Deferred 不经过本函数，而是由 settle 撤销占位。
fn note_dispatch_aborted(st: &crate::remote::server::RemoteState, session_id: &str, item_id: i64) {
    let abort_epoch = crate::adapter::scan_bus::scan_epoch();
    match st
        .store
        .with(|conn| promote_own_placeholder(conn, session_id, item_id, abort_epoch))
    {
        Ok(true) => log::debug!(
            "R02 中止派发：已把本次占位提升为已消费（会话 {session_id} item={item_id} epoch={abort_epoch}）"
        ),
        Ok(false) => {}
        Err(e) => log::error!(
            "R02 中止派发：提升占位失败（会话 {session_id} item={item_id}）：{e}——settle 的对应分支会按结局补做收口"
        ),
    }
}

fn note_dispatch_aborted_owned(
    st: &crate::remote::server::RemoteState,
    session_id: &str,
    item_id: i64,
    dispatch_token: Option<&str>,
) {
    let Some(token) = dispatch_token else {
        return;
    };
    let owned = st.store.with(|conn| {
        inject_queue::get_conn(conn, item_id).is_some_and(|row| {
            row.dispatch_reserved_at.is_some() && row.dispatch_token.as_deref() == Some(token)
        })
    });
    if owned {
        note_dispatch_aborted(st, session_id, item_id);
    }
}

/// 派发提交收口 guard（RAII，review 修复轮次 5）：在 claim/显式占位成功后创建，
/// 覆盖 `try_flush_with` 从占位到返回的全部路径。
///
/// - 正文注入写入成功（含 codex Tab 成功后的 Esc 失败——消息已入宿主队列）→
///   [`Self::commit`]；
/// - 任何未提交返回（含 `?`/早退/失败/中止/panic）→ Drop 调
///   [`note_dispatch_aborted`]，保证闸门不会停在 `Dispatching`，也不会回落 Ready
///   让同一终态再派后继；仅 [`Self::retry_same_terminal_without_write`] 标记的
///   第二次复核零出站返回交由 settle 撤销占位，不消费前序终态。
///
/// **R02**：携带 `item_id`——屏障的 item 归属必须在提交/中止两侧都一致，否则
/// 屏障可能指向一条从未被尝试的行。
struct DispatchCommitGuard<'a> {
    st: &'a crate::remote::server::RemoteState,
    session_id: &'a str,
    item_id: i64,
    /// 本次派发目标的 pid（R03-3 / Major 1：屏障绑定目标，改绑即不推进）
    target_pid: u32,
    dispatch_token: Option<String>,
    committed: bool,
    /// 第二次自动复核在零出站时失败：由 settle 撤销占位，允许同一前序终态重试。
    retry_same_terminal: bool,
}

impl<'a> DispatchCommitGuard<'a> {
    fn new(
        st: &'a crate::remote::server::RemoteState,
        session_id: &'a str,
        item_id: i64,
        target_pid: u32,
    ) -> Self {
        Self {
            st,
            session_id,
            item_id,
            target_pid,
            dispatch_token: None,
            committed: false,
            retry_same_terminal: false,
        }
    }

    fn set_dispatch_token(&mut self, token: &str) {
        self.dispatch_token = Some(token.to_owned());
    }

    /// 只在第二次自动专用复核失败、尚未写任何按键/正文时调用。
    /// Drop 不得把占位提升为 committed；settle 会在 token 所有权复核后撤销它。
    fn retry_same_terminal_without_write(&mut self) {
        self.retry_same_terminal = true;
    }

    /// 正文写入成功返回后立即调用：把屏障提升为 `committed=1`。
    /// 返回 `Err` = 屏障提交落库失败——调用方必须按 `HeldReserved` 处置（正文已
    /// 写入，但没有跨重启屏障）。
    fn commit(&mut self, item: &QueueRow) -> Result<(), String> {
        if self.committed {
            return Ok(());
        }
        self.committed = true;
        note_dispatch_committed(self.st, self.session_id, item, self.target_pid)
    }
}

impl Drop for DispatchCommitGuard<'_> {
    fn drop(&mut self) {
        if !self.committed && !self.retry_same_terminal {
            note_dispatch_aborted_owned(
                self.st,
                self.session_id,
                self.item_id,
                self.dispatch_token.as_deref(),
            );
        }
    }
}

/// 扫描纪元为 `event_scan_epoch` 的跃迁事件能否作为「新的自然终态」候选进入自动
/// 接力批次（修复轮次 4：**只读 DB**）。
///
/// - 无屏障行 → true（F01「首条终态」例外：没有在途接力，无比较基准）；
/// - 有屏障行 → 仅当 `committed == 1` **且**（异代 **或** `epoch > boundary`）：
///   注入前/注入中启动的扫描派生的事件纪元 ≤ 边界，无论墙钟 `ts` 多新都不得入批；
/// - 读错 → false（不猜：读不到屏障时把事件当新终态 = 在未知状态下放行后继）。
fn event_is_after_dispatch(
    st: &crate::remote::server::RemoteState,
    session_id: &str,
    agent_type: &str,
    event_scan_epoch: u64,
) -> bool {
    let barrier = match read_barrier(st, session_id) {
        Ok(barrier) => barrier,
        Err(e) => {
            log_barrier_error("read(event-filter)", session_id, e);
            return false;
        }
    };
    let Some(barrier) = barrier else {
        return true;
    };
    if barrier.agent_type != agent_type {
        return false;
    }
    // **修复轮次 5（Minor）：有屏障（含异代）时 epoch 0 一律 false**——0 = 无纪元
    // 证据，不能当「晚于边界」。
    if event_scan_epoch == 0 {
        log::debug!(
            "R02 自动接力：屏障存在但事件无扫描纪元（会话 {session_id}）——可输入事件不入批"
        );
        return false;
    }
    if barrier.committed != crate::database::dao::inject_relay_barrier::COMMITTED_CONFIRMED {
        log::debug!(
            "R02 自动接力：屏障未提交（committed={}，会话 {session_id}）——可输入事件不入批",
            barrier.committed
        );
        return false;
    }
    if barrier.boot_id != process_boot_id() {
        return true;
    }
    event_scan_epoch > barrier.dispatch_scan_epoch.max(0) as u64
}

/// **R03：对话框在场探测 → 三态**（自动接力终态判据的屏读面）。
///
/// 返回语义（喂 [`natural_terminal_evidence`]）：
/// - `Some(true)` = 屏读确认编号选项对话框（审批/问答/计划批准）在场；
/// - `Some(false)` = 屏读成功但无编号选项簇（确实不在场）；
/// - `None` = 无屏读能力 / 读屏失败 / 无法判定。
///
/// 判据复用控制类注入的同一屏读结论（[`crate::inject::dialog::blocks_control_injection`]），
/// 不另立读屏规则。与 T13-T 的关键差别：`None` **不再**被当成「无对话框」而放行
/// ——`Waiting` + `None` 必须是 `Undeterminable`（见 [`natural_terminal_evidence`]）。
fn dialog_presence(
    st: &crate::remote::server::RemoteState,
    session: &crate::session::Session,
) -> Option<bool> {
    let probe = (st.dialog_probe)(session.id.as_str(), session.pid);
    probe
        .as_deref()
        .map(|opts| crate::inject::dialog::blocks_control_injection(Some(opts)))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RelayDispatchBinding {
    previous_turn_id: Option<String>,
    source_channel: String,
    dispatch_action_id: String,
}

fn matching_relay_observation(
    session: &crate::session::Session,
    observations: &[crate::adapter::scan_bus::RelayObservation],
) -> Option<crate::adapter::scan_bus::RelayObservation> {
    let mut matches = observations.iter().filter(|observation| {
        observation.session_id == session.id
            && observation.agent_type == session.agent_type.tool_id()
    });
    let observation = matches.next()?;
    if matches.next().is_some() {
        log::warn!(
            "R02 自动接力：同会话存在多份回合归属，按多义拒绝（会话 {}）",
            session.id
        );
        return None;
    }
    if observation.turn_id.is_empty()
        || observation.channel.is_empty()
        || observation.status != session.status
        || observation.termination != session.turn_termination
        || session.pid == 0
    {
        return None;
    }
    Some(observation.clone())
}

fn relay_terminal_allows(
    st: &crate::remote::server::RemoteState,
    session: &crate::session::Session,
    observation: &crate::adapter::scan_bus::RelayObservation,
) -> bool {
    if observation.input_writable != Some(true) {
        return false;
    }
    let dialog = dialog_presence(st, session);
    natural_terminal_evidence(&observation.status, dialog, observation.termination)
        .allows_auto_relay()
}

/// 事件、周期扫表和启动对账共用的 fresh 归属评估。观察只能来自调用方同一份
/// fresh snapshot；PID/扫描纪元不能替代 turn + dispatch 关联。
fn bind_fresh_relay_turn(
    st: &crate::remote::server::RemoteState,
    session_id: &str,
    agent_type: &str,
    session: &crate::session::Session,
    observation: &crate::adapter::scan_bus::RelayObservation,
) -> Result<Option<crate::database::dao::inject_relay_barrier::RelayBarrier>, ()> {
    let mut barrier = read_barrier(st, session_id).map_err(|error| {
        log_barrier_error("read(fresh-evaluate)", session_id, error);
    })?;
    if let Some(current) = barrier.as_ref() {
        if current.agent_type != agent_type
            || current.target_pid != session.pid as i64
            || current.source_channel.is_empty()
            || current.source_channel != observation.channel
        {
            return Err(());
        }
        if current.phase == crate::database::dao::inject_relay_barrier::PHASE_AWAITING_TURN_START {
            if current.committed != crate::database::dao::inject_relay_barrier::COMMITTED_CONFIRMED
                || current.previous_turn_id.as_deref() == Some(observation.turn_id.as_str())
                || observation.origin_action_id.as_deref()
                    != Some(current.dispatch_action_id.as_str())
                || current.dispatch_action_id.is_empty()
            {
                return Err(());
            }
            let bound = st.store.with(|conn| {
                crate::database::dao::inject_relay_barrier::bind_relay_turn_conn(
                    conn,
                    session_id,
                    agent_type,
                    &observation.turn_id,
                    &observation.channel,
                    observation.origin_action_id.as_deref().unwrap_or(""),
                    crate::adapter::scan_bus::scan_epoch() as i64,
                    &process_boot_id(),
                    session.pid as i64,
                    barrier_now_ms(),
                )
            });
            match bound {
                Ok(true) => {}
                Ok(false) => return Err(()),
                Err(error) => {
                    log_barrier_error("bind(fresh-evaluate)", session_id, error);
                    return Err(());
                }
            }
            barrier = read_barrier(st, session_id).map_err(|error| {
                log_barrier_error("reread(fresh-evaluate)", session_id, error);
            })?;
        }
        let current = barrier.as_ref().ok_or(())?;
        if current.phase != crate::database::dao::inject_relay_barrier::PHASE_AWAITING_TERMINAL
            || current.committed != crate::database::dao::inject_relay_barrier::COMMITTED_CONFIRMED
            || current.target_turn_id.as_deref() != Some(observation.turn_id.as_str())
        {
            return Err(());
        }
    }
    Ok(barrier)
}

fn evaluate_relay(
    st: &crate::remote::server::RemoteState,
    item: &QueueRow,
    session: &crate::session::Session,
    observations: &[crate::adapter::scan_bus::RelayObservation],
    degraded: bool,
) -> Option<RelayDispatchBinding> {
    if degraded {
        return None;
    }
    if matches!(session.status, crate::session::SessionStatus::Waiting) {
        // 审批/问答探针即使没有 turn 身份也要执行，保留负例与运维可观察性。
        let dialog = dialog_presence(st, session);
        let _ = natural_terminal_evidence(&session.status, dialog, session.turn_termination);
        return None;
    }
    let observation = matching_relay_observation(session, observations)?;
    bind_fresh_relay_turn(
        st,
        &item.session_id,
        &item.agent_type,
        session,
        &observation,
    )
    .ok()?;
    if !relay_terminal_allows(st, session, &observation) {
        return None;
    }
    Some(RelayDispatchBinding {
        previous_turn_id: Some(observation.turn_id),
        source_channel: observation.channel,
        dispatch_action_id: item.id.to_string(),
    })
}

/// Held/recovery 让 `next_pending_conn` 没有可领取项时，事件仍要按同一 fresh
/// 口径绑定既有 B 的回合；只更新屏障，绝不因此产生一次派发。
fn refresh_relay_barrier_only(
    st: &crate::remote::server::RemoteState,
    session_id: &str,
    agent_type: &str,
) {
    let snapshot = (st.fresh_session_snapshot)(crate::remote::server::FreshSessionMode::Cached);
    if snapshot.degraded {
        return;
    }
    let Some(session) = snapshot
        .data
        .sessions
        .iter()
        .find(|session| session.id == session_id && session.agent_type.tool_id() == agent_type)
    else {
        return;
    };
    let Some(observation) = matching_relay_observation(session, &snapshot.relay_observations)
    else {
        return;
    };
    let _ = bind_fresh_relay_turn(st, session_id, agent_type, session, &observation);
}

/// 认领后的第二次自动专用复核：重新取 fresh snapshot，并同时核对目标、前序
/// turn/terminal/writable/健康、reservation token 与自己的屏障占位。
fn second_auto_recheck(
    st: &crate::remote::server::RemoteState,
    item: &QueueRow,
    target_pid: u32,
    binding: &RelayDispatchBinding,
    dispatch_token: &str,
) -> bool {
    let snapshot = (st.fresh_session_snapshot)(crate::remote::server::FreshSessionMode::Cached);
    if snapshot.degraded {
        return false;
    }
    let Some(session) = snapshot.data.sessions.iter().find(|session| {
        session.id == item.session_id && session.agent_type.tool_id() == item.agent_type
    }) else {
        return false;
    };
    if session.pid != target_pid {
        return false;
    }
    let Some(observation) = matching_relay_observation(session, &snapshot.relay_observations)
    else {
        return false;
    };
    if binding.previous_turn_id.as_deref() != Some(observation.turn_id.as_str())
        || binding.source_channel != observation.channel
        || !relay_terminal_allows(st, session, &observation)
    {
        return false;
    }
    let owned = st.store.with(|conn| {
        inject_queue::get_conn(conn, item.id).is_some_and(|row| {
            row.dispatch_reserved_at.is_some()
                && row.dispatch_token.as_deref() == Some(dispatch_token)
        })
    });
    if !owned {
        return false;
    }
    match read_barrier(st, &item.session_id) {
        Ok(Some(barrier)) => {
            barrier.item_id == item.id
                && barrier.committed
                    == crate::database::dao::inject_relay_barrier::COMMITTED_PLACEHOLDER
                && barrier.previous_turn_id == binding.previous_turn_id
                && barrier.source_channel == binding.source_channel
                && barrier.dispatch_action_id == binding.dispatch_action_id
                && barrier.target_pid == target_pid as i64
        }
        _ => false,
    }
}

/// 显式发送也保留可得的同源通道/前序；没有身份时写空值，后续自动路径保持阻断。
fn explicit_dispatch_binding(
    item: &QueueRow,
    session: &crate::session::Session,
    observations: &[crate::adapter::scan_bus::RelayObservation],
) -> RelayDispatchBinding {
    let observation = matching_relay_observation(session, observations);
    RelayDispatchBinding {
        previous_turn_id: observation
            .as_ref()
            .map(|observation| observation.turn_id.clone()),
        source_channel: observation
            .map(|observation| observation.channel)
            .unwrap_or_default(),
        dispatch_action_id: item.id.to_string(),
    }
}

/// 把「复位故障」附加到已写入的 receipt 上（第八轮复审 Important 1）：写入事实、
/// 派发屏障与防重语义保持不变，复位故障作为**独立证据**并入失败文案（不把已
/// 投递的消息压成普通未发送失败）。
fn attach_release_fault(
    receipt: super::confirm::DirectReceipt,
    release: Option<u32>,
) -> super::confirm::DirectReceipt {
    match (receipt, release) {
        (receipt, None) => receipt,
        (super::confirm::DirectReceipt::DeliveryUncertain, Some(_)) => super::confirm::DirectReceipt::DeliveryUncertain,
        (super::confirm::DirectReceipt::Failed(e), Some(code)) => {
            super::confirm::DirectReceipt::Failed(format!(
                "INJECT_ATTACH_RELEASE_FAILED: 终端控制台复位失败（0x{code:08X}），消息可能已送达，请人工核对终端后再决定是否重发；原始结果：{e}"
            ))
        }
        // 中性 Submitted 已如实表达「已投递未确认」——复位故障只记日志，
        // 不改 wire 形状（前端已有「可能已送达」语义）。
        (
            submitted @ super::confirm::DirectReceipt::Submitted { .. },
            Some(code),
        ) => {
            log::error!(
                "队列投递已写入但控制台复位失败（0x{code:08X}）→ 保留 Submitted（已投递未确认）"
            );
            submitted
        }
        // **已确认送达**是权威终态：复位故障不得把它降级成 Failed（那会走
        // mark_failed + 失败审计 + 前端「可重试」，与已确认事实冲突）。保持
        // Confirmed，故障作为独立警告（release warning）由上层透出。
        (confirmed @ super::confirm::DirectReceipt::Confirmed, Some(code)) => {
            log::error!(
                "队列投递已确认但控制台复位失败（0x{code:08X}）→ 保留 Confirmed，故障单独警告"
            );
            confirmed
        }
    }
}

/// 单次投递结论（[`try_flush`] 的产出，[`settle`] 按此落账；P1-4 起同时是投递内核
/// 的对外回执——端点按态精确映射 delivered/submitted/queued/failed）。
/// 可见性说明：`pub fn flush_one` 的返回类型必须同级可见（private_interfaces 门禁），
/// 故自 Task 5 的 `pub(crate)` 收宽为 `pub`——裸枚举无泄露面（变体载荷只有 String）
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlushOutcome {
    /// 注入成功且 A1 确认通过（直发=会话文件戳命中；插队=占用排空/best-effort）：
    /// mark_sent + 审计（action=flush|jump, result=ok）
    Sent,
    /// 注入成功 + 戳未中 + 屏读**无滞留草稿**（D7/T3 确认判据收紧）：消息已被 TUI
    /// 收进内部队列 = **已投递未确认**（中性非失败）——mark_sent 消费（行退出
    /// pending：消息已在 TUI 手里，flush 循环重投即双发）+ 审计
    /// （action=flush, result=unconfirmed，与确认送达 ok / 确认失败 failed:e 三分，
    /// 不冒充成功也不冒充失败）。**不提供重试**（TUI 那份无法撤回，重试 = 双发）。
    /// `confirm_floor_ts`（B2.3 修复轮 3）：发送前基线的最大 user ts——随 HTTP
    /// `Submitted` 回执透出（`confirmFloorTs`），前端晚到对账以它为发送边界；
    /// `None` = 无边界（非直发路径或基线不可用），前端不得自动清稿。
    Submitted {
        confirm_floor_ts: Option<i64>,
        confirm_body: String,
        confirm_signature_enabled: bool,
    },
    /// 注入失败或 A1 确认失败（滞留 + 补回车失败 / 补回车后 3s 仍未见戳——真失败，
    /// D7/T3 后「非滞留」不再归本态）：mark_failed + 审计（action=fail,
    /// result=failed:e）——防重警示文案保留，重试由用户判断
    Failed(String),
    /// 快照中无此会话（红·中断挂起，W2）：不消费不落账
    Suspended,
    /// 仍在运行且非插队：不消费不落账（等下个可输入态事件）。[`flush_one`] 无
    /// pending 时亦归本态（编排裁决：无可投递亦非失败，与黄态同形——端点按 queued
    /// 回执，不谎报 delivered 也不误报失败）
    Deferred,
    /// **F03 硬门：未证实原回合已停止（或目标已变/未确认打断/无 steer）→ 保留队首、
    /// 不消费、不重试**。产出面：
    /// - 运行中 codex/kimi 且无已验证原生 steer → `steer_unverified`（任何写入前）；
    /// - opencode 无忙态判据 / 无屏读能力 → `stop_unverifiable`（**零按键**）；
    /// - 运行中 claude 未经前端确认打断 → `interrupt_not_confirmed`（**零按键**）；
    /// - Esc 写入失败 → `esc_write_failed`；
    /// - 等回合停 StillRunning/Unverifiable → `stop_unconfirmed`；
    /// - 停后快照早于 barrier / 降级 → `stop_unverifiable`；目标身份变化 →
    ///   `target_changed`；状态仍运行 → `stop_unconfirmed`。
    ///
    /// 只有 `Stopped` + barrier 后健康快照 + 目标未变才注入正文一次。载荷 = 稳定
    /// 原因码（见 [`HELD_REASON_ESC_WRITE_FAILED`] 等，前端按码出中英文文案）；
    /// **非失败**：[`settle`] 不 mark_sent / 不 mark_failed，只写 held_reason 与一条
    /// `deferred:<原因码>` 审计；行持久可见但不可自动领取，jump 端点映射 200
    /// `unavailable{reason}`。
    Held(String),
    /// **R02 修复轮次 1：正文已写入但接力屏障提交落库失败**（`barrier_persist_failed`）。
    ///
    /// 语义边界（与 [`Self::Held`] 的关键差别）：**正文已经进了宿主**，所以不能
    /// 释放 `dispatch_reserved_at`——保留占位才能让重启后的队首仍是 reserved 行
    /// （`next_pending_conn` 返回 None → 后继拿不到队首），从而不越过这条未知项去派 C。
    ///
    /// [`settle`] 对该变体：**完全不写该行**（不 mark_sent / 不 mark_failed / 不清
    /// 占位 / 不写 held_reason），只 `force_hold_item(barrier_persist_failed)` +
    /// 一条 `failed:barrier_persist_failed` 审计 + 返回 `Err`（端点按可地址化
    /// `unavailable` 回执）。
    HeldReserved(String),
}

fn text_inject_failure_outcome(failure: super::engine::InjectFailure) -> (FlushOutcome, bool) {
    if failure.fact == super::engine::InjectWriteFact::MayHaveWritten {
        (
            FlushOutcome::HeldReserved("delivery_uncertain".to_string()),
            true,
        )
    } else {
        (FlushOutcome::Failed(failure.message), false)
    }
}

/// **R02**：`Held` 原因码：接力屏障提交（`committed=1`）落库失败——正文已写入，
/// 行保留 `dispatch_reserved_at` 占位，重启后队首仍是 reserved 行（阻塞后继）。
pub const HELD_REASON_BARRIER_PERSIST_FAILED: &str = "barrier_persist_failed";
/// `Held` 原因码：Esc 写入失败（中断未发起，正文未注入）
pub const HELD_REASON_ESC_WRITE_FAILED: &str = "esc_write_failed";
/// `Held` 原因码：窗内未证实回合已停（持续忙态 / 停后健康快照缺失）
pub const HELD_REASON_STOP_UNCONFIRMED: &str = "stop_unconfirmed";
/// `Held` 原因码：无停止判据/无屏读能力（opencode 或非 Windows）——**零按键**
pub const HELD_REASON_STOP_UNVERIFIABLE: &str = "stop_unverifiable";
pub const HELD_REASON_SNAPSHOT_UNAVAILABLE: &str = "turn_snapshot_unavailable";
#[cfg(target_os = "macos")]
const HELD_REASON_INPUT_UNVERIFIED: &str = "terminal_input_unverified";
/// `Held` 原因码：等停期间目标身份变化（pid/工具/会话）
pub const HELD_REASON_TARGET_CHANGED: &str = "target_changed";
/// `Held` 原因码：运行中 claude 插队未经前端确认打断——**零按键**
pub const HELD_REASON_INTERRUPT_NOT_CONFIRMED: &str = "interrupt_not_confirmed";
/// `Held` 原因码：运行中 codex/kimi 无已验证原生 steer——**任何写入前**
pub const HELD_REASON_STEER_UNVERIFIED: &str = "steer_unverified";
/// `Held` 原因码：停后最终屏读发现输入行有残留（疑似被撤回消息）——**正文零注入**
pub const HELD_REASON_INPUT_LINE_RESIDUE: &str = "input_line_residue";
/// 强制 held 原因码：held/failed 双写失败（正文**未写入**）
pub const HELD_REASON_HELD_PERSIST_FAILED: &str = "held_persist_failed";
/// 强制 held 原因码：正文已注入但 mark_sent 落账失败（**可能已发送**）
pub const HELD_REASON_SENT_PERSIST_FAILED: &str = "sent_persist_failed";
/// **R01**：`Held` 原因码：派发占位（dispatch_reserved_at）持久化失败——**正文
/// 零注入**（reserve 必须先落库才能写正文；写不进去就不发）。
pub const HELD_REASON_RESERVE_PERSIST_FAILED: &str = "reserve_persist_failed";
/// **R01**：recovery_reason 取值：正文（或草稿+Tab）已写入但 mark_sent 落账失败
/// ——结果待人工核对，自动路径与普通 jump 一律不得重投。
pub const RECOVERY_REASON_SENT_PERSIST_FAILED: &str = "sent_persist_failed";
/// **R01**：`/session-queue` 投影用原因码：行处于派发占位中（`dispatch_reserved_at`
/// 非空）。DB 不存原因列（语义唯一，不猜），前端按码出中英文文案。
pub const RESERVED_REASON_DISPATCH_RESERVED: &str = "dispatch_reserved";

// ===== 错误文案的**共享前缀常量**（R01 修复轮 5/6，Minor）=====
//
// 端点需要用错误文案判断「这是哪一类失败」（例如 `QUEUE_HELD_PERSIST_FAIL` 要回
// 带 itemId 的 unavailable 而不是普通 failed）。原先各处写字符串字面量匹配，
// 一旦有人改文案就会**静默退化**成普通 failed（前端拿到无 itemId 的回执、不轮询，
// 行被藏起来）。这些都是 `errcode.rs` 体系里的稳定码，抽成常量让编译器参与守门。
//
// **生产端为什么用 `msg_*` 构造函数而不是 `format!("{}: …", ERR_…)`**：
// `scripts/check-error-codes.mjs` 以**字面量前缀**登记码（`CODE: 正文` 形态）并据
// 此校 locale 键。把码拆进 `{}` 会让该码从源码视图消失——`errors.queue*PersistFail`
// 立刻变孤儿键、中文正文也被计入未迁移棘轮。所以：码文本仍以字面量出现在**唯一**
// 构造点，构造函数与纯码常量的绑定由单测
// `persist_error_messages_stay_prefixed_with_shared_codes` 钉住（改一处不改另一处
// 立即红），端点侧继续只匹配纯码常量。

/// 保留（held）落库失败（含 reserve+held 双写失败）。行仍可见，由进程内 forced-held
/// 兜底阻止自动重领；重启后该兜底失效（受控残留，见报告）。
pub const ERR_QUEUE_HELD_PERSIST_FAIL: &str = "QUEUE_HELD_PERSIST_FAIL";
/// 失败状态（failed_reason）落库失败。行仍 reserved/pending，需人工核对。
pub const ERR_QUEUE_FAILED_PERSIST_FAIL: &str = "QUEUE_FAILED_PERSIST_FAIL";
/// 已 inject 但 sent_at 落账失败（可能已发送）。
pub const ERR_QUEUE_SENT_PERSIST_FAIL: &str = "QUEUE_SENT_PERSIST_FAIL";

/// 保留失败（held 写不进库 → 降级 mark_failed 的那条）。
fn msg_held_persist_fail(e1: &str) -> String {
    format!("QUEUE_HELD_PERSIST_FAIL: 保留失败：{e1}")
}

/// 保留写入失败但**保持可见**（不降级 failed）。
fn msg_held_persist_keep_visible(e1: &str, reason: &str) -> String {
    format!(
        "QUEUE_HELD_PERSIST_FAIL: 保留写入失败（{e1}，reason={reason}）——该条仍在队列且不会被自动发送，请人工核对后撤回或编辑"
    )
}

/// held 与 failed 双写失败。
fn msg_held_persist_double_write(e1: &str, e2: &str) -> String {
    format!("QUEUE_HELD_PERSIST_FAIL: held 与 failed 双写失败（held: {e1}; failed: {e2}）")
}

/// 失败状态落库失败。
fn msg_failed_persist_fail(pe: &str) -> String {
    format!("QUEUE_FAILED_PERSIST_FAIL: 失败状态写入失败：{pe}")
}

/// Sent 结算缺少本次认领 token。
fn msg_sent_persist_no_token(item_id: i64) -> String {
    format!(
        "QUEUE_SENT_PERSIST_FAIL: 本次未持有派发占位（item={item_id}），拒绝落 sent_at（请人工核对终端）"
    )
}

/// 正文已写出但 sent_at 落账失败。
fn msg_sent_persist_fail(e: &str) -> String {
    format!("QUEUE_SENT_PERSIST_FAIL: 已注入但状态落账失败（请人工核对终端）：{e}")
}

/// `/session-queue` 投影与 `/session-send` 回执共用的 reason 码：failed 落库失败。
/// 语义 = 「这次尝试失败了，但连失败状态都写不进库」→ 行状态未知，必须人工核对。
pub const REASON_FAILED_PERSIST_FAILED: &str = "failed_persist_failed";

/// **R01 派发占位（正文写入前持久化，不可被自动重领）**。
///
/// 语义：`inject_queue.dispatch_reserved_at` 非 NULL = 该行已被某次派发占位。
/// 调用时机固定在**全部 Held/停止证据门之后、第一次终端写入之前**（Esc 前置路径的
/// Esc 也算终端写入——占位必须早于它）；落库失败 → **不发送**，返回
/// `Held(reserve_persist_failed)`（行保留可人工处理），绝不「先发后补记」。
///
/// 为什么在 Esc 之前：Esc 会打断用户正在跑的回合。若占位写不进去还按了 Esc，
/// 进程崩溃后既没有「已打断」的账、也没有「已占位」的账，重启会重复这一整套动作。
///
/// 幂等：DAO 只在 NULL 时写（重复 reserve 保留首次时间戳）。
///
/// **held 行（用户显式重试）**：走 [`claim_dispatch_reserved_from_held_conn`] 的
/// 「核对原 held 值 → 原子转换」，避免先把行暴露成 pending 让自动路径插队领走。
/// 自动路径永远拿不到 held 行（完整 pending 谓词已排除），到这里必然是显式动作。
fn reserve_dispatch_item(
    st: &crate::remote::server::RemoteState,
    item: &QueueRow,
) -> Result<Option<String>, String> {
    let now = chrono::Utc::now().timestamp_millis();
    st.store
        .with(|conn| match item.held_reason.as_deref() {
            Some(expected) => {
                crate::database::dao::inject_queue::claim_dispatch_reserved_from_held_conn(
                    conn, item.id, expected, now,
                )
            }
            None => {
                crate::database::dao::inject_queue::claim_dispatch_reserved_conn(conn, item.id, now)
            }
        })
        .map_err(|e| format!("QUEUE_RESERVE_PERSIST_FAIL: 派发占位写入失败：{e}"))
}

/// 快照复核 + 注入 + A1 写入确认（flush 的判定与投递半边，**零 DB 接触**；落账
/// 交 [`settle`]）。调用方保证运行于 spawn_blocking（flush 循环与 Task 6 端点
/// handler 同先例），本体不自行 spawn_blocking——session_source 是同步阻塞调用，
/// 确认轮询（[`confirm::await_direct_receipt`] / [`confirm::await_jump_receipt`]）
/// 亦为阻塞语义且全在本函数内完成（DB 锁外——`flush_one` 的取件/落账两短临界区
/// 结构保证，勿破坏）。
/// - 会话查找直调注入源（数据同源铁律，与 files.rs 既有 `find` 形态一致）；
///   找不到 → [`FlushOutcome::Suspended`]（jump 也不发——红·中断无从定位 pid）；
/// - 找到但 is_running 且 !jump → [`FlushOutcome::Deferred`]；jump=true 跳过 is_running
///   复核（裁决 12 插队语义：运行中 TUI 把消息放进自身输入缓冲，用户显式要求即刻送达）；
/// - 注入按族规格走 `locate_and_inject_spec`（spec = `families::family_for`，无族
///   回退 [`families::FALLBACK_SPEC`]——Task 3 trait 扩展正是为这里）；
/// - **A1 分层写入确认（M9R Task 5，注入成功 ≠ 已送达）+ D7/T3 三态分诊**：注入 Ok
///   后按 jump 分派——直发以会话文件戳命中定「已送达」（超时走屏读回查：滞留判定
///   → 补按回车 → 复查，并按屏读结果分诊——非滞留 = Submitted 已投递未确认中性；
///   滞留补回车失败 / 复查未中 = Failed）；插队以占用排空确认（屏读 best-effort）。
///   真失败才 [`FlushOutcome::Failed`]；
/// - content 已在入队时 compose 完毕（Task 6），flush 直发
///
/// **消费面（R2 复评后收窄）**：生产路径统一经 [`flush_given_with`]（屏源模式参数化，
/// 见 [`TurnStopMode`]）——本壳只剩单测直调内核时用（`#[cfg(test)]`）。保留而非删除，
/// 是因为既有 4 条 `interrupt_jump_*` 测试的语义要靠它原样钉住（默认生产屏源）。
#[cfg(test)]
pub(crate) fn try_flush(
    st: &crate::remote::server::RemoteState,
    item: &QueueRow,
    jump: bool,
) -> FlushOutcome {
    try_flush_token(st, item, jump).0
}

/// 测试专用：同时返回本次认领到的占位 token（`settle` 需要它做所有权条件）。
/// 直驱 [`try_flush`] + [`settle`] 拆核的用例必须用它——只拿 outcome 会让 settle
/// 走「无主」分支，与生产路径（`flush_one_full` 内部串联两者）不一致。
#[cfg(test)]
pub(crate) fn try_flush_token(
    st: &crate::remote::server::RemoteState,
    item: &QueueRow,
    jump: bool,
) -> (FlushOutcome, Option<String>) {
    try_flush_with(st, item, jump, None, TurnStopMode::Production, false, false)
}

/// 变体：直发确认轮询窗可覆盖（质量评审 Important 1——测试小超时入口，保持套件
/// 无 5s 级慢测；`None` = 按族规格，生产路径）。仅影响直发确认的轮询窗，
/// 注入行为与插队路径不受影响。
///
/// `interrupt_confirmed`：前端「运行中打断确认」的显式回执。仅 `jump && is_running`
/// 的 claude Esc 前置路径要求 true；false → `Held(interrupt_not_confirmed)` 且
/// **零按键**（详情页状态漂移时后端不会偷偷打断）。
/// 返回值第 2 项（R01 修复轮 1）：认领成功时的占位 token——调用方必须把它原样
/// 交给 [`settle`]，让「清占位」只作用于本次认领（CAS 输家/未认领 = `None`，
/// 结算对它零副作用）。
/// 签名开关现值（仅回执附加信息；确认全等以 confirm_body 为准）。
fn confirm_signature_enabled(st: &crate::remote::server::RemoteState) -> bool {
    st.store
        .with(crate::inject::normalize::message_signature_enabled_conn)
}

#[cfg(test)]
pub(crate) fn try_flush_with(
    st: &crate::remote::server::RemoteState,
    item: &QueueRow,
    jump: bool,
    confirm_timeout_override: Option<u64>,
    turn_stop_mode: TurnStopMode,
    auto_relay: bool,
    interrupt_confirmed: bool,
) -> (FlushOutcome, Option<String>) {
    let (o, t, _, _) = try_flush_with_warning(
        st,
        item,
        jump,
        confirm_timeout_override,
        turn_stop_mode,
        auto_relay,
        interrupt_confirmed,
    );
    (o, t)
}

/// 同目录的 Claude CLI 可能仅由目录和文件顺序配对，不能据此确定按键目标。
#[cfg(target_os = "macos")]
pub(crate) fn claude_target_unambiguous(
    sessions: &[crate::session::Session],
    target: &crate::session::Session,
) -> bool {
    let cwd = crate::monitor::cwd::normalize_cwd_for_match(&target.project_path);
    !cwd.is_empty()
        && !sessions.iter().any(|s| {
            s.agent_type == crate::session::AgentType::Claude
                && s.pid != 0
                && (s.pid != target.pid || s.id != target.id)
                && s.form == crate::session::ProcessForm::Cli
                && (s.pid == target.pid
                    || s.id == target.id
                    || crate::monitor::cwd::normalize_cwd_for_match(&s.project_path) == cwd)
        })
}

/// 普通 Claude 正文和恢复路径同样需要绑定宿主，不能先编译任意终端脚本。
#[cfg(target_os = "macos")]
fn macos_ordinary_claude_needs_target(
    tool: &str,
    auto_relay: bool,
    status: &SessionStatus,
    requires_bound_target: bool,
) -> bool {
    tool == "claude"
        && (!auto_relay || matches!(status, SessionStatus::Idle | SessionStatus::Finished))
        && !is_running(status)
        && requires_bound_target
}

/// 显式插队在「已识别 `Aborted` 的非运行 Claude」上必须复用 Terminal.app 守卫
/// 写入口：非运行本就不会触发 Esc 前置，但普通文本通道没有屏读守卫，可能在残留
/// 对话框/非空输入区上打字。判据只收窄这一种组合——健康 Idle 的显式插队、自动
/// 路径与其它工具一律不受影响。
///
/// `status`/`termination` 必须取自 `jump` 入口的**新鲜快照**（见
/// [`read_entry_snapshot`]），不得用动作路径缓存补推。
#[cfg(target_os = "macos")]
fn guarded_aborted_claude_jump(
    jump: bool,
    auto_relay: bool,
    agent_type: &str,
    status: &SessionStatus,
    termination: crate::session::TurnTermination,
) -> bool {
    jump && !auto_relay
        && agent_type == "claude"
        && !is_running(status)
        && termination == crate::session::TurnTermination::Aborted
}

/// [`try_flush_with`] 的**带复位警告**形态（生产 `flush_one_full_scoped` 消费）：
/// 第三个返回值是写入成功但控制台复位失败的错误码，独立于 outcome。
#[allow(clippy::too_many_arguments)]
pub(crate) fn try_flush_with_warning(
    st: &crate::remote::server::RemoteState,
    item: &QueueRow,
    jump: bool,
    confirm_timeout_override: Option<u64>,
    turn_stop_mode: TurnStopMode,
    auto_relay: bool,
    interrupt_confirmed: bool,
) -> (
    FlushOutcome,
    Option<String>,
    Option<u32>,
    Option<WriteStage>,
) {
    // OpenCode 只能经旧队列专用入口，禁止直接占用接力屏障。
    if item.agent_type == "opencode" {
        return (FlushOutcome::Deferred, None, None, None);
    }
    // 会话 id 只在工具内唯一（watcher/dedup 同口径）：必须按 (tool, id) 复合匹配，
    // 跨工具撞 id 时裸 id 匹配会向错误会话的 pid 注入。
    //
    // F03 repair round 2：**显式 jump 的入口快照也必须严格新鲜**——首次判定
    // 运行/空闲前，先取 entry_barrier（扫描纪元）并等待一份启动于其后的健康扫描；
    // 缓存龄超限 / degraded / 旧快照一律不许当作「空闲可直发」，零写入 Held。
    let (sessions, relay_observations, relay_degraded) = if jump {
        let entry_barrier = crate::adapter::scan_bus::scan_epoch();
        let (fresh, epoch, degraded, observations) = read_entry_snapshot(st, entry_barrier);
        if degraded || epoch <= entry_barrier {
            log::warn!(
                "F03 插队硬门：入口快照不新鲜/降级（item={} session={} epoch={epoch} barrier={entry_barrier} degraded={degraded}）——零写入保留，行 held",
                item.id,
                item.session_id
            );
            return (
                FlushOutcome::Held(HELD_REASON_SNAPSHOT_UNAVAILABLE.to_string()),
                None,
                None,
                None,
            );
        }
        (fresh, observations, degraded)
    } else {
        // **R03 修复轮 3（Blocker 1）：自动路径必须在写任何东西之前判健康度，
        // 且必须与后面判定自然终态**用同一份**快照。** 显式 send/jump 是用户意图，
        // 不受降级门约束（此处仅取数据）。
        let mut snap = (st.fresh_session_snapshot)(crate::remote::server::FreshSessionMode::Cached);
        if !auto_relay {
            if let Some(prior) = snap.data.sessions.iter().find(|s| {
                s.id == item.session_id
                    && s.agent_type.tool_id() == item.agent_type
                    && manual_cli_target(s)
            }) {
                if snap.degraded || is_running(&prior.status) {
                    let Some(fresh) = refresh_busy_cli(st, prior) else {
                        return (
                            FlushOutcome::Held(HELD_REASON_SNAPSHOT_UNAVAILABLE.into()),
                            None,
                            None,
                            None,
                        );
                    };
                    snap = fresh;
                }
            }
        }
        if auto_relay && snap.degraded {
            // 任何认领/写入之前（零认领零写入）：降级产物不能证明「回合已结束」。
            log::warn!(
                "R03-3 自动接力：动作路径快照降级（会话 {}，epoch={}，龄 {:?}）——零认领零写入，等下次健康扫描",
                item.session_id,
                snap.epoch,
                snap.scanned_at.elapsed()
            );
            return (FlushOutcome::Deferred, None, None, None);
        }
        (snap.data, snap.relay_observations.clone(), snap.degraded)
    };
    let Some(session) = sessions
        .sessions
        .iter()
        .find(|s| s.id == item.session_id && s.agent_type.tool_id() == item.agent_type)
        .cloned()
    else {
        return (FlushOutcome::Suspended, None, None, None);
    };
    // **R03-3（Major 1）**：本次派发目标 pid（= 决策所用快照里的 pid）。屏障的
    // 占位/提交与后续「事件推进 / 放行」都以它为准；pid 变化即视为不可核验。
    let snapshot_pid = session.pid;
    // 显式发送和立即发送都可能遇到状态投影滞后。仅允许已结束的原回合
    // 在同一绑定下通过两次严格空输入框校验；不更改监控状态或自动派发资格。
    #[cfg(target_os = "macos")]
    let manual_claude =
        !auto_relay && item.agent_type == "claude" && st.injector.requires_bound_target();
    #[cfg(target_os = "macos")]
    let _manual_scope = manual_claude.then(crate::inject::macos_console::ScopedScreenTarget::begin);
    #[cfg(target_os = "macos")]
    let ended = || {
        (st.home_source)().is_some_and(|home| {
            crate::remote::content::claude_turn(std::path::Path::new(&home), &session.id)
                == Some(crate::remote::content::ClaudeTurn::Ended)
        })
    };
    #[cfg(target_os = "macos")]
    let idle_verified = manual_claude
        && is_running(&session.status)
        && !relay_degraded
        && session.form == crate::session::ProcessForm::Cli
        && claude_target_unambiguous(&sessions.sessions, &session)
        && ended()
        && (st.screen_probe)(&session.id, session.pid)
            .as_deref()
            .is_some_and(crate::remote::api::macos_claude_approval_dismissed)
        && crate::inject::macos_console::ScreenReadTarget::current(session.pid).is_some();
    #[cfg(not(target_os = "macos"))]
    let idle_verified = false;
    let running = is_running(&session.status) && !idle_verified;
    if running {
        // D24：运行中不是自然终态，常规路径不投递（等 agent 交回输入框）。
        // F01（修复轮次 2/3）：快照/扫表**不再推进闸门**——自动接力只由事件消费
        // 路径的运行事件（扫描快照版本）推进；此处只做投递态判定，不记证据。
        if !jump && !auto_relay {
            return (FlushOutcome::Deferred, None, None, None);
        }
    }
    // ===== 无头**投递侧重判**（缺口收口点）=====
    //
    // 入队**之后**才变成无头绑定的条目（例如 Codex APP 会话在入队后 Desktop 打开、
    // 会话形态变为 APP 托管）绝不能经终端注入器投递：无头回合由端点在兼容通道里
    // 每回合 spawn，本循环既没有无头执行器，照投即「把正文打进一个不是终端宿主的 pid」。
    //
    // 判据**只从路由结论派生**（`routing::headless_kind_of`——不另立工具/形态表），
    // 命中即 [`FlushOutcome::Deferred`]：**不投递、不消费队首**（行保持 pending，
    // 等总开关开启后端点真分派，或会话回归终端通道）。
    let headless_bound = crate::inject::routing::headless_kind_of(&crate::inject::routing::route(
        session.agent_type.tool_id(),
        session.form,
        session.pid,
        std::env::consts::OS,
    ))
    .is_some();
    if headless_bound {
        log::debug!(
            "投递侧重判：会话 {} 已归无头通道（工具 {}，pid {}）——本轮不投递不消费队首",
            item.session_id,
            item.agent_type,
            session.pid
        );
        return (FlushOutcome::Deferred, None, None, None);
    }
    // ===== F03 repair①：运行中 codex/kimi 无已验证原生 steer → 任何写入前 Held =====
    //
    // D24 的唯一例外是「宿主已验证的原生 steer」，不是「Esc 在后」或「宿主可排队」。
    // draft/tab/esc（codex）与直接投递（kimi 排队制）都不是原生 steer：运行中不得
    // 未证实原回合已停就写入宿主队列。此门放在 D24 闸门/占位/guard 之前——零写入、
    // 零闸门副作用；settle 只落 held_reason。
    let seq = crate::inject::mode::jump_sequence(&item.agent_type);
    if jump && is_running(&session.status) {
        match seq {
            crate::inject::mode::JumpSequence::DraftTabThenEsc
            | crate::inject::mode::JumpSequence::QueueOnly => {
                log::warn!(
                    "F03 插队硬门：运行中 {} 无已验证原生 steer（pid={}）——\
                     任何写入前保留，行保持 held",
                    item.agent_type,
                    session.pid
                );
                return (
                    FlushOutcome::Held(HELD_REASON_STEER_UNVERIFIED.to_string()),
                    None,
                    None,
                    None,
                );
            }
            _ => {}
        }
    }
    // ===== D24 逐回合派发闸门（T13-T）=====
    //
    // 自动接力（跃迁事件臂 / 60s 扫表 / 启动对账）只消费一次「自然终态」：
    // 1) **R03 终态种类判据**：只有 `NaturalComplete`（`Idle`/`Finished` + 对话框不
    //    在场）可放行；`Waiting` 一律不是自然终态（在场 → `WaitingForUser`；否则
    //    `Undeterminable`）。非 `NaturalComplete` → 不投递不消费队首（Deferred）；
    // 2) 同一终态已派发过一条（屏障 AwaitingTurnStart）→ 不投递不消费队首，等观察
    //    到该条开启的回合（运行中）后再等其自然终态。
    //
    // 显式动作（用户发送/插队）**不受闸门限制**（用户意图 ≠ 自动接力），但同样
    // 占位当前终态，防止其后的自动唤醒路径在同一终态上再派后继。
    // **R02 修复轮次 5（Important 2）：屏障门判定 / 预写全部移到 reservation 之后。**
    //
    // 为什么：预写屏障（committed=0）会覆盖该会话的屏障行。若放在 reservation 之前，
    // CAS 输家（未占到行）也会覆盖掉赢家刚写的屏障（把 phase 重置成
    // awaiting_turn_start），或者在没有 token 的早退路径上留下「本次从未派发」的屏障。
    // 移到 `reserve_dispatch_item` 成功之后 → CAS 输家零副作用。
    //
    // 此处只保留「不写任何东西」的只读判据：自动接力必须先通过终态判据与 DB 屏障门
    // （否则根本不该去认领），显式动作不受限制。
    let mut dispatch_binding = explicit_dispatch_binding(item, &session, &relay_observations);
    if auto_relay {
        let Some(binding) = evaluate_relay(st, item, &session, &relay_observations, relay_degraded)
        else {
            log::info!(
                "R02/R03 自动接力：fresh 归属、自然终态、屏读或可输入证据不足（会话 {}）——零认领零出站",
                item.session_id
            );
            return (FlushOutcome::Deferred, None, None, None);
        };
        dispatch_binding = binding;
    }
    // RAII 收口（review 修复轮次 5）：从 claim/占位成功起覆盖本函数全部返回路径。
    // 正文写入成功 → commit()；任何未提交返回（失败/中止/panic）→ Drop 调
    // note_dispatch_aborted，绝不把闸门留在 Dispatching，也绝不回落 Ready。
    let mut dispatch =
        DispatchCommitGuard::new(st, item.session_id.as_str(), item.id, snapshot_pid);
    let spec = crate::inject::families::family_for(&item.agent_type)
        .unwrap_or(crate::inject::families::FALLBACK_SPEC);
    let confirm_timeout = confirm_timeout_override.unwrap_or(spec.confirm_timeout_ms);
    // ===== 批次戊 E1：插队键序路由（四家各异；唯一事实源=键序大词典清淤版）=====
    //
    // 路由见 [`crate::inject::mode::jump_sequence`]：
    // - claude  [`JumpSequence::EscInterruptThenText`]：Esc×1 中断 → 屏读等回合停 →
    //   **撤回窗口防护**（输入行残留 → 中止+如实回执）→ 正文+回车；
    // - codex   [`JumpSequence::DraftTabThenEsc`]：打字（草稿，无提交回车）→ Tab 入队 →
    //   Esc×1 直插（用户终裁首选；探测回退=草稿+Esc+手动 Enter 戊探F ×2）；
    // - opencode [`JumpSequence::EscThenText`]：Esc×1 打断 → 正文+回车直插（无忙态串
    //   判据，不做等回合停轮询；草稿 Esc 后去向=未定面，实现不预填）；
    // - kimi/未知 [`JumpSequence::QueueOnly`]：不打断直接投递=排队制（回合结束 50–86ms
    //   自动开新回合）；回执落 Submitted（已投递未确认——消息尚未进入回合，不谎报
    //   delivered，裁16 排队回执锁）。Ctrl+S 立即插队=条件项，复验通过才上（未验，
    //   结论落台账）。
    //
    // ===== 批次丙 T9（历史，claude 分支沿用）：打断式插队 =====
    //
    // 问题 10：busy 时「立即发送」只是进入 TUI 内部队列（仍排队中），终端需按 Esc
    // 中断当前回合新消息才进。
    //
    // **实机依据（K2，探测档案 2026-09-21-claude-askuserquestion）**：Esc 落入模型
    // busy 回合 = 中断该回合**（"Interrupted · What should Claude do instead?"，
    // 已提交的答案保留）。这正是本任务**想要**的行为（K2 的「禁止数字后补 Esc」
    // 是问答作答场景的禁令，与本处语义相反）。
    //
    // ===== 2026-09-22 R2 复评：第二步从「等缓冲排空」改为「屏读等回合停」=====
    //
    // **旧实现错在哪（用户实机报告：手机点「立即发送」不生效）**：T9 的第一步是
    // 「Esc → `wait_input_drained(3000ms)` → 投递正文」，而 `wait_input_drained` 等的是
    // **我们自己的输入缓冲还剩多少事件**（`GetNumberOfConsoleInputEvents`）——Esc
    // 写完缓冲随即就空 → 立刻返回 `Ok(true)` → 正文几乎紧跟着 Esc 注入。但 claude
    // 处理 Esc 是**异步**的（停当前工具 + 收尾回合），正文因此落进**正在收尾的旧
    // 回合窗口** → 进 claude 内部队列（底栏 `Press up to edit queued messages`）
    // 而不是开新回合（用户看到的现象：消息没进队列也没开新回合）。
    //
    // **修法（用户裁定：走 D20 精神——屏读等判据本身）**：判据 = claude 底栏忙态串
    // `esc to interrupt` 消失（真机两态原文与四档空闲态取证见
    // [`crate::inject::confirm::turn_busy_marker`]），步长
    // [`crate::inject::timing::POLL_STEP_MS`]、总窗
    // [`crate::inject::timing::TURN_STOP_POLL_TOTAL_MS`]（原
    // `INTERRUPT_DRAIN_TIMEOUT_MS` 的值，语义变更同批改名）。
    //
    // **F03 硬门（2026-11-26 集中 review 修复）**：Esc 写入失败 / 等回合停超时 /
    // 无停止判据或无屏读能力 / 等停期间目标变化 / 停后快照不健康 —— **一律不注入
    // 正文**，返回非消费的 [`FlushOutcome::Held`]（行持久 held，用户可显式重试）。
    // 旧口径「中断没成功也照投 best-effort、只降级回执」正是本次要修的缺陷：消息
    // 会落进仍在收尾的旧回合内部队列，而回执无法证明送达。
    // Esc 前置门：仅「运行中 + jump + 工具需要 Esc 前置」的两家（claude/opencode）；
    // codex 的 Esc 在投递尾部（DraftTabThenEsc），kimi/未知无 Esc（QueueOnly）
    let esc_first = jump
        && running
        && crate::inject::mode::supports_interrupt(&item.agent_type)
        && matches!(
            seq,
            crate::inject::mode::JumpSequence::EscInterruptThenText
                | crate::inject::mode::JumpSequence::EscThenText
        );
    // 等回合停的结论（三态）；`NotApplicable` = 本路径不需要等（不发 Esc / 无判据）
    let mut turn_stop = crate::inject::confirm::TurnStopWait::NotApplicable;
    if esc_first {
        // ===== F03 repair②：无停止判据 / 无屏读能力 → **零按键** Held =====
        //
        // opencode 词典无忙态串判据 → 不能先按 Esc 再「尽力试试」；非 Windows 的
        // claude/opencode 无屏读（screen_probe 首读 None）同理。没有判据就没有
        // 「等停」的对象，按 Esc 只会中断用户回合却无法证明它停了。
        if matches!(seq, crate::inject::mode::JumpSequence::EscThenText) {
            log::warn!(
                "F03 插队硬门：opencode 无回合停判据（pid={}）——零按键保留，行 held",
                session.pid
            );
            return (
                FlushOutcome::Held(HELD_REASON_STOP_UNVERIFIABLE.to_string()),
                None,
                None,
                None,
            );
        }
        if !stop_criterion_available(st, &session, &turn_stop_mode) {
            log::warn!(
                "F03 插队硬门：{} 无屏读能力，无法验证回合停止（pid={}）——零按键保留，行 held",
                item.agent_type,
                session.pid
            );
            return (
                FlushOutcome::Held(HELD_REASON_STOP_UNVERIFIABLE.to_string()),
                None,
                None,
                None,
            );
        }
        // ===== F03 repair③：运行中 claude 必须先由前端确认打断 =====
        //
        // 详情页状态可能滞后（前端以为 idle、后端快照已 processing）：未确认时后端
        // **不得偷偷按 Esc**，只能保留并如实回执 interrupt_not_confirmed。
        if !interrupt_confirmed {
            log::warn!(
                "F03 插队硬门：运行中插队未经前端确认打断（pid={}）——零按键保留，行 held",
                session.pid
            );
            return (
                FlushOutcome::Held(HELD_REASON_INTERRUPT_NOT_CONFIRMED.to_string()),
                None,
                None,
                None,
            );
        }
    }
    // 只有显式发送可以从陈旧审批标记恢复，原绑定贯穿认领与真正写入。
    //
    // **Aborted 非运行 Claude 的显式插队**：非运行路径本就不发 Esc，但普通文本
    // 通道没有屏读守卫——插队落进残留对话框/半行 composer 会污染终端。该组合
    // 复用同一 Terminal.app 守卫写入口（空 composer + 无活动对话框 + 原目标），
    // 因此也纳入 `approval_recovery` 的**写路径选择**（语义不同，判据同源）。
    // 健康空闲时，显式插队与普通发送共用绑定宿主复核。
    #[cfg(target_os = "macos")]
    let guarded_aborted_jump = guarded_aborted_claude_jump(
        jump,
        auto_relay,
        &item.agent_type,
        &session.status,
        session.turn_termination,
    );
    #[cfg(target_os = "macos")]
    let bind_claude_text = macos_ordinary_claude_needs_target(
        &item.agent_type,
        auto_relay,
        &session.status,
        st.injector.requires_bound_target(),
    );
    #[cfg(target_os = "macos")]
    let approval_recovery = !auto_relay
        && item.agent_type == "claude"
        && (guarded_aborted_jump
            || ((!jump || bind_claude_text)
                && (session.status == crate::session::SessionStatus::Waiting
                    || st.store.with(|conn| {
                        crate::database::dao::approval_wait::has(conn, "claude", &session.id)
                    }))));
    #[cfg(target_os = "macos")]
    let bound_claude_send = approval_recovery || bind_claude_text || idle_verified;
    // 守卫写成功也只证明「在已核对的空 composer 上提交了正文」，没有送达确认链
    // （macOS `await_jump_receipt` 是无证据桩）。回执必须落中性 Submitted，
    // 不得冒充 Confirmed/Sent。
    #[cfg(target_os = "macos")]
    let guarded_jump_unconfirmed = jump && bound_claude_send;
    #[cfg(not(target_os = "macos"))]
    let guarded_jump_unconfirmed = false;
    #[cfg(target_os = "macos")]
    let _approval_scope = (bound_claude_send && !manual_claude)
        .then(crate::inject::macos_console::ScopedScreenTarget::begin);
    #[cfg(target_os = "macos")]
    let approval_target = if bound_claude_send {
        let ready = (st.screen_probe)(&session.id, session.pid)
            .as_deref()
            .is_some_and(crate::remote::api::macos_claude_approval_dismissed);
        let target = crate::inject::macos_console::ScreenReadTarget::current(session.pid);
        if !ready
            || (idle_verified && !ended())
            || target.is_none()
            || (approval_recovery
                && !matches!(
                    target.as_ref().map(|target| &target.host),
                    Some(crate::inject::macos_console::MacTerminalHost::TerminalApp { .. })
                ))
        {
            return (
                FlushOutcome::Held(HELD_REASON_INPUT_UNVERIFIED.to_string()),
                None,
                None,
                None,
            );
        }
        target
    } else {
        None
    };

    // ===== R01：正文写入前持久化派发占位（不可被自动重领）=====
    //
    // 位置纪律（R01 验收）：必须在**全部 Held/停止证据门之后**（上面所有零写入
    // 早退已经过完）、**第一次终端写入之前**（含 Esc 前置路径的 Esc——Esc 会打断
    // 用户回合，属于不可撤销的终端写入）。落库失败 → 零写入返回
    // [`HELD_REASON_RESERVE_PERSIST_FAILED`]：正文不发、行保留可人工处理。
    //
    // 为什么必须落库后才能写正文：进程若在「正文已写入、mark_sent 之前」被杀，
    // 无占位时重启会把该行当 pending 重投 = 重复发送（R01 要修的缺陷）。
    // 认领标识（R01 修复轮 1，Critical）：只有本次认领成功才允许后续结算动占位。
    // 返回的 token 一路带到 settle——那里所有「清占位」的写都是
    // `WHERE dispatch_token = <本次 token>`，CAS 输家永远清不掉赢家的占位。
    let dispatch_token = match reserve_dispatch_item(st, item) {
        Err(e) => {
            log::error!(
                "R01 派发占位写入失败（item={} session={}）：{e}——不发送正文，行保留可人工处理",
                item.id,
                item.session_id
            );
            return (
                FlushOutcome::Held(HELD_REASON_RESERVE_PERSIST_FAILED.to_string()),
                None,
                None,
                None,
            );
        }
        Ok(None) => {
            // 未占到：行已被另一次派发占位 / held / recovery / 已发送 / 已失败 /
            // 已被撤回。任何情形都不能继续写正文（那可能是同一条的第二次正文注入），
            // 也**绝不能结算**（结算会清掉赢家的占位 → 重启后重发）。
            // 回 Deferred + 无 token = 零副作用让位（settle 不做任何写、不写审计）。
            log::warn!(
                "R01 派发占位未占到（item={} session={}）——行已占位/已消费，零副作用让位",
                item.id,
                item.session_id
            );
            return (FlushOutcome::Deferred, None, None, None);
        }
        // 认领成功：token 交给调用方 → settle 用它做所有权条件
        Ok(Some(token)) => token,
    };
    dispatch.set_dispatch_token(&dispatch_token);
    // **R02 修复轮次 5：占位预写在 reservation 成功之后、第一次终端写入之前。**
    // 预写失败 → 释放本次占位（带 token 条件，不影响他人）并零出站。
    if !note_dispatch_started(st, &item.session_id, item, snapshot_pid, &dispatch_binding) {
        let _ = st.store.with(|conn| {
            inject_queue::release_dispatch_reserved_conn(conn, item.id, &dispatch_token)
        });
        return (
            FlushOutcome::Held(HELD_REASON_BARRIER_PERSIST_FAILED.to_string()),
            None,
            None,
            None,
        );
    }
    if auto_relay
        && !second_auto_recheck(st, item, snapshot_pid, &dispatch_binding, &dispatch_token)
    {
        log::warn!(
            "R03 第二次自动专用复核失败（会话 {} item={}）——正文/按键零出站，只释放本次 token 与未提交屏障",
            item.session_id,
            item.id
        );
        dispatch.retry_same_terminal_without_write();
        return (FlushOutcome::Deferred, Some(dispatch_token), None, None);
    }
    if esc_first {
        // ===== F03 repair round 2：barrier 在 **Stopped 之后**采样 =====
        //
        // 不能在 Esc 前采样：那样「Esc 前启动、Esc 后发布」的扫描 epoch 会越过
        // barrier，却被误当停后证据。等 `wait_turn_stopped` 返回 Stopped 后，再取
        // 当时的 scan_epoch 作 barrier，并强制等待启动于其后的健康扫描。
        // 派发前记录目标身份（pid + 工具 + 会话 id）——等停后必须复核同一目标
        let target = DispatchTarget::of(&session);
        match st
            .injector
            .locate_and_send_key_spec(session.pid, "esc", &spec)
        {
            Err(e) => {
                // 中断键都没写进去 → 不存在「回合已停」的证据，正文零注入
                log::warn!(
                    "F03 插队硬门：Esc 写入失败（pid={}）：{e}——不注入正文，行 held",
                    session.pid
                );
                // **占位已持有时必须交回 token（R01 修复轮 2，Critical）**：
                // settle 要靠它在同一条 UPDATE 里「写 held + 释放自己的占位」。
                // 回 None 会让 settle 走无主分支——而该行此刻是 reserved，
                // 无主分支会拒绝写（0 行）→ 行永久卡在 reserved，后继全被阻塞。
                return (
                    FlushOutcome::Held(HELD_REASON_ESC_WRITE_FAILED.to_string()),
                    Some(dispatch_token.clone()),
                    None,
                    None,
                );
            }
            Ok(()) => {
                // claude：中断异步生效——**屏读轮询等「回合已停」的判据本身**
                // （忙态串消失，D20(a) 命中即停 / (b) 有界且超时如实）。
                // 超时/屏读中途不可用 → **Held**（未证实停止，正文不得注入）
                let (stop, _frame) = wait_turn_stopped(st, &session, turn_stop_mode.clone());
                turn_stop = stop;
                match turn_stop {
                    crate::inject::confirm::TurnStopWait::Stopped => {
                        log::debug!("T9 插队：屏读到忙态串消失（回合已停，pid={}）", session.pid)
                    }
                    crate::inject::confirm::TurnStopWait::StillRunning => {
                        log::warn!(
                            "F03 插队硬门：窗内未证实「回合已停」（pid={}）——\
                             不注入正文，行 held",
                            session.pid
                        );
                        return (
                            FlushOutcome::Held(HELD_REASON_STOP_UNCONFIRMED.to_string()),
                            Some(dispatch_token.clone()),
                            None,
                            None,
                        );
                    }
                    crate::inject::confirm::TurnStopWait::Unverifiable => {
                        log::warn!(
                            "F03 插队硬门：屏读不可用，无法确认回合已停（pid={}）——\
                             不注入正文，行 held",
                            session.pid
                        );
                        return (
                            FlushOutcome::Held(HELD_REASON_STOP_UNCONFIRMED.to_string()),
                            Some(dispatch_token.clone()),
                            None,
                            None,
                        );
                    }
                    // wait_turn_stopped 只产出上面三态；防御按「未证实」收口
                    crate::inject::confirm::TurnStopWait::NotApplicable => {
                        return (
                            FlushOutcome::Held(HELD_REASON_STOP_UNCONFIRMED.to_string()),
                            Some(dispatch_token.clone()),
                            None,
                            None,
                        );
                    }
                }
                // 停后重读：barrier 在 Stopped 后采样（见 verify_target_stopped），
                // 要求启动于 barrier 之后的健康扫描 + 目标 pid/工具/会话不变 +
                // 状态非运行——否则正文零注入
                if let Err(reason) = verify_target_stopped(st, &target) {
                    log::warn!(
                        "F03 插队硬门：停后复核失败（pid={}，原因 {reason}）——\
                         不注入正文，行 held",
                        session.pid
                    );
                    return (
                        FlushOutcome::Held(reason.to_string()),
                        Some(dispatch_token.clone()),
                        None,
                        None,
                    );
                }
                // F03 repair round 3：补扫/目标复核完成后、正文注入前，最终再读
                // 同一目标一帧——读不到/忙碌态重现/输入行残留都不得写正文。
                if let Err(reason) = verify_final_input_line(st, &session, &turn_stop_mode) {
                    log::warn!(
                        "F03 插队硬门：最终输入行复核失败（pid={}，原因 {reason}）——\
                         不注入正文，行 held",
                        session.pid
                    );
                    return (
                        FlushOutcome::Held(reason.to_string()),
                        Some(dispatch_token.clone()),
                        None,
                        None,
                    );
                }
            }
        }
    }
    // ===== F03 repair round 4：最终输入行复核是**唯一权威** =====
    //
    // 旧实现把「等停窗口里的最后一帧」当撤回窗口防护判据。该帧可能早于停后强制补扫/最终重读——旧帧残留但用户已清理的新态
    // 会被误杀，反过来旧帧干净也不保证写入前干净。现统一以
    // `verify_final_input_line`（上面 Esc 分支内、补扫完成后）读到的**最终帧**
    // 为唯一判据；旧帧不再参与决定是否投递，也不再消费行。
    //
    // **R02 修复轮次 1**：`dispatch.commit()` 现在可能失败（屏障提交落库失败）。
    // 记录首个错误——正文已经写入，任何后续 receipt 都必须按 `HeldReserved` 收口
    // （保留占位、不释放、不标 sent/failed）。
    let mut barrier_commit_error: Option<String> = None;
    // 写入成功但控制台复位失败的独立警告（不改变 outcome 终态）。
    let mut release_warning: Option<u32> = None;
    let mut write_stage: Option<WriteStage> = None;
    macro_rules! commit_dispatch {
        () => {
            if let Err(e) = dispatch.commit(item) {
                barrier_commit_error.get_or_insert(e);
            }
        };
    }
    let receipt = if jump && matches!(seq, crate::inject::mode::JumpSequence::DraftTabThenEsc) {
        // ===== codex：打字（草稿）→ Tab 入队 → Esc×1 直插 =====
        // **每一步如实区分消息所在位置**（review 修复轮次 5）：
        // - 草稿写入失败：正文未写入 → 未提交（guard Drop 收口 aborted）；
        // - Tab 失败：正文只在 composer（未进宿主队列）→ 未提交（aborted）；
        // - **Tab 成功、Esc 失败**：消息已进入 codex 宿主队列，只是「直插」失败 →
        //   必须提交收口（当前 epoch + AwaitingTurnStart），保留诚实的失败回执。
        //   这样后续 B 回合（若 TUI 自己消化了队列消息）仍可被观察，而同一终态绝不
        //   会因为这次失败被再派后继 C。
        // 送达确认走占用排空 best-effort（Esc 直插后新回合即起，无 claude 式
        // 「等回合停」窗——直插本身就是新回合的起点）。
        // 第八轮复审 Important 1：写入事实与复位故障分离——草稿/Tab/Esc 任一
        // 「已写入」后再遇复位失败，仍必须走 commit_dispatch（提交屏障）并保留
        // 防重语义，复位故障只作为附带证据上报。
        let mut release_fault: Option<u32> = None;
        let drafted =
            st.injector
                .locate_and_inject_draft_spec_release(session.pid, &item.content, &spec);
        match drafted {
            Err(e) => super::confirm::DirectReceipt::Failed(e),
            Ok(release) => {
                release_fault = release_fault.or(release);
                write_stage = Some(WriteStage::Draft);
                match st
                    .injector
                    .locate_and_send_key_spec_release(session.pid, "tab", &spec)
                {
                    Err(e) => {
                        // 草稿已写入（可能还带复位故障），Tab 失败不得吞掉写入进度：
                        // 保留释放故障警告并把「草稿已入 composer」如实透出。
                        release_warning = release_fault;
                        attach_release_fault(
                            super::confirm::DirectReceipt::Failed(format!(
                                "QUEUE_ENQUEUE_FAIL: Tab 入队失败（草稿已入 composer，请人工检查终端）：{e}"
                            )),
                            release_fault,
                        )
                    }
                    Ok(release) => {
                        release_fault = release_fault.or(release);
                        write_stage = Some(WriteStage::Enqueued);
                        match st.injector.locate_and_send_key_spec_release(
                            session.pid,
                            "esc",
                            &spec,
                        ) {
                            Ok(release) => {
                                release_fault = release_fault.or(release);
                                write_stage = Some(WriteStage::FinalKey);
                                // 草稿 + Tab + Esc 全部成功：正文已提交
                                commit_dispatch!();
                                let receipt = match super::confirm::await_jump_receipt(
                                    st,
                                    &session,
                                    &item.content,
                                ) {
                                    Ok(()) => super::confirm::DirectReceipt::Confirmed,
                                    Err(e) => super::confirm::DirectReceipt::Failed(e),
                                };
                                release_warning = release_fault;
                                attach_release_fault(receipt, release_fault)
                            }
                            Err(e) => {
                                // Tab 成功 = 消息已入宿主队列：Esc 失败也只是「未直插」，
                                // 仍按已提交收口，不得把同一终态留给后继自动派发。
                                // 第九轮复审 Important 3：**阶段必须如实**——`Tab 已入队`
                                // 与「草稿在 composer」是两个不同事实，错误文案与
                                // writtenStage 都按此区分。
                                commit_dispatch!();
                                release_warning = release_fault;
                                attach_release_fault(
                                    super::confirm::DirectReceipt::Failed(format!(
                                        "QUEUE_ESC_FAIL: Esc 直插失败（消息已入 codex 队列，请人工检查终端）：{e}"
                                    )),
                                    release_fault,
                                )
                            }
                        }
                    }
                }
            }
        }
    } else {
        // B2.3：直发确认基线必须在**注入动作之前**捕获（消息 ts 位置快照）——
        // 注入后消息可能立即落盘，届时再取页会把本次命中算成「基线内旧消息」。
        // 严格源读失败 = available=false，确认链按中性 Submitted 收敛，绝不无基线报送达。
        // 仅直发路径需要（插队走占用排空，不查戳），避免给插队/排队路径加读。
        // 修复轮 4：确认周期从基线捕获开始（codex 在此钉住 rollout 文件身份）
        let _confirm_cycle = if jump {
            None
        } else {
            Some(crate::remote::content::begin_confirm_cycle(
                session.agent_type.tool_id(),
                session.id.as_str(),
            ))
        };
        let confirm_baseline = if jump {
            None
        } else {
            Some(super::confirm::capture_confirm_baseline(
                st,
                session.agent_type.tool_id(),
                session.id.as_str(),
            ))
        };
        // 直发和插队都要保留底层写入事实，不能经字符串错误推断正文未写。
        let ordinary = || {
            st.injector
                .locate_and_inject_spec_release_fact(session.pid, &item.content, &spec)
        };
        #[cfg(target_os = "macos")]
        let inject_result = if let Some(target) = approval_target.as_ref() {
            super::engine::send_plain_claude_to_bound_host(session.pid, &item.content, target)
                .map(|()| None)
        } else {
            ordinary()
        };
        #[cfg(not(target_os = "macos"))]
        let inject_result = ordinary();
        let inject_release = match inject_result {
            Err(failure) => {
                #[cfg(target_os = "macos")]
                if bound_claude_send && failure.fact == super::engine::InjectWriteFact::NotWritten {
                    // 此处已通过回合检查。焦点、权限等写前失败不应提示“回合未停”。
                    let reason = if failure
                        .message
                        .starts_with("INJECT_ACCESSIBILITY_REQUIRED:")
                    {
                        "terminal_accessibility_required"
                    } else {
                        "terminal_write_unavailable"
                    };
                    return (
                        FlushOutcome::Held(reason.to_string()),
                        Some(dispatch_token.clone()),
                        None,
                        None,
                    );
                }
                let (outcome, possibly_written) = text_inject_failure_outcome(failure);
                if possibly_written {
                    // 不执行零写中止路径，固定接力屏障并保留占位。
                    commit_dispatch!();
                }
                return (outcome, Some(dispatch_token.clone()), None, None);
            }
            Ok(release) => {
                // inject_text_spec 已内嵌提交回车 → 正文已提交 = FinalKey
                write_stage = Some(WriteStage::FinalKey);
                release
            }
        };
        let receipt = {
            {
                // F01 提交边界：正文注入写入成功返回后**立即**落定扫描纪元边界并切
                // AwaitingTurnStart（自动与显式同路径）；确认轮询/落账都在提交之后，
                // 不得用确认完成时刻
                commit_dispatch!();
                // kimi 排队制回执锁（E1⑤，裁16）：运行中直接投递 = 消息进 kimi 的
                // composer→排队态（回合结束 50–86ms 自动开新回合），**尚未进入任何
                // 回合**——占用排空（await_jump_receipt）证明不了送达模型，谎报
                // delivered 即假成功。回执恒落 Submitted（已投递未确认，中性）。
                // 空闲态 kimi 不走本臂（is_running=false → 直送语义不变）
                if jump
                    && is_running(&session.status)
                    && matches!(seq, crate::inject::mode::JumpSequence::QueueOnly)
                {
                    super::confirm::DirectReceipt::Submitted {
                        confirm_floor_ts: None,
                        confirm_body: item.content.clone(),
                        confirm_signature_enabled: confirm_signature_enabled(st),
                    }
                } else if guarded_jump_unconfirmed {
                    // 守卫插队：写入只发生在「屏读确认的空 composer + 无
                    // 活动对话框 + 原目标」上；macOS 没有送达确认链（
                    // `await_jump_receipt` 在非 Windows 是无证据桩），不得据此
                    // 冒充 Confirmed。落中性「已投递未确认」。
                    super::confirm::DirectReceipt::Submitted {
                        confirm_floor_ts: None,
                        confirm_body: item.content.clone(),
                        confirm_signature_enabled: confirm_signature_enabled(st),
                    }
                } else if jump {
                    match super::confirm::await_jump_receipt(st, &session, &item.content) {
                        Ok(()) => match turn_stop {
                            // 回合确认已停（或本路径无需等）→ 既有的插队确认通过 = Sent
                            crate::inject::confirm::TurnStopWait::Stopped
                            | crate::inject::confirm::TurnStopWait::NotApplicable => {
                                super::confirm::DirectReceipt::Confirmed
                            }
                            // **F03 硬门后不可达**：StillRunning / Unverifiable 已在投递前
                            // 返回 Held（正文零注入）。保留为穷尽性防御臂——万一未来新增
                            // 路径漏接硬门，也绝不冒充 Sent（如实落「已投递未确认」）
                            crate::inject::confirm::TurnStopWait::StillRunning
                            | crate::inject::confirm::TurnStopWait::Unverifiable => {
                                super::confirm::DirectReceipt::Submitted {
                                    confirm_floor_ts: None,
                                    confirm_body: item.content.clone(),
                                    confirm_signature_enabled: confirm_signature_enabled(st),
                                }
                            }
                        },
                        Err(e) => super::confirm::DirectReceipt::Failed(e),
                    }
                } else {
                    // timeout 同源下发（spec）；确认结论为 D7/T3 三态分诊（非滞留 =
                    // Submitted 中性；滞留补回车后命中 = Confirmed；其余 = Failed），
                    // 失败文案按「工具 × 平台」感知（F2：families::macos_enter_swallowed
                    // 投影表，mac-reverify §四-B）。B2.3：带**注入前**捕获的基线做
                    // 「基线之后新增 user 消息」判定（高产工具回合不挤出确认窗）；
                    // 基线不可用（取页失败）→ 中性 Submitted，绝不无基线报送达
                    super::confirm::await_direct_receipt_with_baseline(
                        st,
                        &session,
                        &item.content,
                        confirm_timeout,
                        confirm_baseline
                            .as_ref()
                            .expect("直发路径必然已在注入前捕获确认基线"),
                    )
                }
            }
        };
        release_warning = inject_release;
        attach_release_fault(receipt, inject_release)
    };
    // 走完投递：正文已写入（或确认结论已定）——ownership token 一并交回调用方，
    // 供 settle 判断「本次是否是该行的占位所有者」。
    //
    // **R02 修复轮次 1**：屏障提交失败优先于任何 receipt——正文已进宿主，但跨重启
    // 屏障没落，结果必须是 `HeldReserved`（保留占位，重启后队首仍是 reserved 行）。
    let outcome = if barrier_commit_error.is_some() {
        FlushOutcome::HeldReserved(HELD_REASON_BARRIER_PERSIST_FAILED.to_string())
    } else {
        match receipt {
            super::confirm::DirectReceipt::Confirmed => FlushOutcome::Sent,
            super::confirm::DirectReceipt::DeliveryUncertain => {
                FlushOutcome::HeldReserved("delivery_uncertain".into())
            }
            super::confirm::DirectReceipt::Submitted {
                confirm_floor_ts,
                confirm_body,
                confirm_signature_enabled,
            } => FlushOutcome::Submitted {
                confirm_floor_ts,
                confirm_body,
                confirm_signature_enabled,
            },
            super::confirm::DirectReceipt::Failed(e) => FlushOutcome::Failed(e),
        }
    };
    (outcome, Some(dispatch_token), release_warning, write_stage)
}

/// 脚本化屏序列的类型别名（clippy::type_complexity 收敛，对齐 `ViaHostsSource` 先例）：
/// 逐拍 `pop_front` 一帧（`Some` = 读到该屏、`None` = 该拍读不到屏）；`Arc<Mutex<..>>`
/// 使调用方在投递结束后仍能断言**剩余帧数**（「命中即停、只读 N 拍」的 D20(a) 判据）。
#[cfg(test)]
pub(crate) type ScriptedScreens =
    std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<Option<Vec<String>>>>>;

/// 「等回合停」的执行来源（**测试注入缝**，与 `confirm_timeout_override` 同目的：
/// 别让这段控制流只有实机能覆盖）。
///
/// - [`TurnStopMode::Production`]：真屏读（经 `RemoteState.screen_probe` 缝）+ 真实
///   拍间隔（[`crate::inject::timing::POLL_STEP_MS`] 睡眠），窗 =
///   [`crate::inject::timing::TURN_STOP_POLL_TOTAL_MS`]；
/// - [`TurnStopMode::Scripted`]：**脚本化屏序列**（测试用，类型见 [`ScriptedScreens`]）
///   ——逐拍 `pop_front` 取一屏，拍间隔为空操作（零睡眠：`settle` 在测试里不推进墙钟，
///   窗由**拍数**表达，见 `timing::poll_rounds`）。序列用尽 → 后续拍读不到屏。
///   **窗 = 提供时的帧数**（测试用「给了几帧」表达窗），且序列是 `Arc` 共享的——
///   调用后**剩余帧数可断言**，故「命中即停、只读 2 拍」这条 D20(a) 判据在
///   queue 层用例里同样可钉（不只是在 confirm 的纯核里）。
#[derive(Clone)]
pub(crate) enum TurnStopMode {
    /// 生产装配
    Production,
    /// 测试：脚本化屏序列（`Some(行集)` = 读到该屏；序列用尽 → 读不到屏）
    #[cfg(test)]
    Scripted(ScriptedScreens),
}

/// F03 派发目标身份（Esc 前置插队**派发前**记录）：pid + 工具 + 会话 id。
/// 等停窗口内终端可能换人/会话可能换工具——只凭屏读「像停了」不足以对当前目标
/// 下正文，必须复核仍是同一条派发目标。
#[derive(Debug, Clone, PartialEq, Eq)]
struct DispatchTarget {
    session_id: String,
    tool_id: String,
    pid: u32,
}

impl DispatchTarget {
    fn of(session: &crate::session::Session) -> Self {
        Self {
            session_id: session.id.clone(),
            tool_id: session.agent_type.tool_id().to_string(),
            pid: session.pid,
        }
    }
}

/// macOS 上「Claude 插队 Esc 写路径」的实机验证白名单（Task 9 B3 复审 round 2）。
///
/// **当前为空 = 一律不放行**：macOS 屏读底座（`inject::macos_console`）刚接入，
/// 尚无独立实机验证证明「Esc → 等回合停判据」在 macOS + Terminal/iTerm2 上成立。
/// 即使 `screen_probe` 已能返回 `Some`（屏读能力可用），也**不得**据此推断
/// Esc 写路径安全——能力存在 ≠ 写后判据成立。Task 10 真机验证通过后，再按工具
/// 逐项加白（而不是整体打开）。
#[cfg(target_os = "macos")]
const MACOS_ESC_INTERRUPT_VERIFIED_TOOLS: &[&str] = &[];

// 测试缝（Task 9 B3 复审 round 2）：模拟「Task 10 真机验证通过、该工具已加白」
// 后的放行行为，用于保留「Esc 已写入但写入失败后的 Held/结算」等既有用例覆盖。
// **生产代码不读本缝**；`None` = 不覆盖（按真实白名单判定）。
#[cfg(all(test, target_os = "macos"))]
thread_local! {
    static TEST_MACOS_ESC_VERIFIED: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(all(test, target_os = "macos"))]
fn set_macos_esc_verified_for_test(verified: Option<bool>) {
    TEST_MACOS_ESC_VERIFIED.with(|cell| cell.set(verified));
}

/// macOS Esc 写路径是否已列入实机验证白名单（当前恒 false，Task 10 后按工具加白）。
#[cfg(target_os = "macos")]
fn macos_esc_interrupt_verified(tool: &str) -> bool {
    #[cfg(test)]
    {
        if let Some(forced) = TEST_MACOS_ESC_VERIFIED.with(|cell| cell.get()) {
            return forced;
        }
    }
    MACOS_ESC_INTERRUPT_VERIFIED_TOOLS.contains(&tool)
}

/// F03 repair②：Esc 前置（claude）的回合停判据是否可用。
/// - 生产：现场读一次屏（`screen_probe` 缝）；`None` = 非 Windows/读屏失败 →
///   **不得先按 Esc**（按了也无法证明停）；
/// - **macOS 显式白名单（Task 9 B3 复审 round 2）**：白名单为空时直接 false——
///   macOS 屏读刚接线，Claude 插队 Esc 写路径留待 Task 10 真机验证，本轮不放开；
/// - 测试 `Scripted`：脚本化屏序列即「可读」，由帧内容驱动结论。
fn stop_criterion_available(
    st: &crate::remote::server::RemoteState,
    session: &crate::session::Session,
    mode: &TurnStopMode,
) -> bool {
    match mode {
        TurnStopMode::Production => {
            #[cfg(target_os = "macos")]
            {
                if !macos_esc_interrupt_verified(session.agent_type.tool_id()) {
                    log::debug!(
                        "F03 插队硬门：macOS Esc 写路径未列入实机验证白名单（tool={}）——保持保守",
                        session.agent_type.tool_id()
                    );
                    return false;
                }
            }
            (st.screen_probe)(session.agent_type.tool_id(), session.pid).is_some()
        }
        #[cfg(test)]
        TurnStopMode::Scripted(_) => true,
    }
}

// F03 repair round 2 测试缝：**入口快照**与**停后快照**的（扫描 epoch, degraded）
// 覆盖值——各自一次性（读取即清）。默认 `(barrier + 1, false)` = 健康的新扫描，
// 既有用例无需逐条设置；需要构造「旧快照 / 降级快照」的用例显式设置对应值。
#[cfg(test)]
thread_local! {
    static TEST_ENTRY_META: std::cell::Cell<Option<(u64, bool)>> =
        const { std::cell::Cell::new(None) };
    static TEST_POST_STOP_META: std::cell::Cell<Option<(u64, bool)>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(test)]
fn set_entry_snapshot_meta_for_test(meta: Option<(u64, bool)>) {
    TEST_ENTRY_META.with(|c| c.set(meta));
}

#[cfg(test)]
fn set_post_stop_meta_for_test(meta: Option<(u64, bool)>) {
    TEST_POST_STOP_META.with(|c| c.set(meta));
}

/// **入口快照**（显式 jump 的首次运行/空闲判定）：必须是 scanning 启动于
/// `entry_barrier` 之后、非 degraded 的健康快照。缓存龄超限或 degraded 不得当作
/// 空闲直发。
///
/// **测试**：走注入缝 `fresh_session_source` + 一次性 meta 覆盖（缺省健康
/// `(entry_barrier+1,false)`）；旧/降级入口快照用例可精确构造。
/// **生产**：`ensure_fresh_after(entry_barrier, 3s)` 强制新扫描（不复用 2s 新鲜度
/// 缓存）。
#[cfg(test)]
fn read_entry_snapshot(
    st: &crate::remote::server::RemoteState,
    entry_barrier: u64,
) -> (
    crate::session::SessionsResponse,
    u64,
    bool,
    Vec<crate::adapter::scan_bus::RelayObservation>,
) {
    let snapshot = (st.fresh_session_snapshot)(crate::remote::server::FreshSessionMode::Cached);
    let (epoch, degraded) = TEST_ENTRY_META
        .with(|c| c.take())
        .unwrap_or((entry_barrier.saturating_add(1), false));
    (snapshot.data, epoch, degraded, snapshot.relay_observations)
}

#[cfg(not(test))]
fn read_entry_snapshot(
    _st: &crate::remote::server::RemoteState,
    entry_barrier: u64,
) -> (
    crate::session::SessionsResponse,
    u64,
    bool,
    Vec<crate::adapter::scan_bus::RelayObservation>,
) {
    let snap = crate::adapter::scan_bus::ensure_fresh_after(
        entry_barrier,
        std::time::Duration::from_secs(3),
    );
    (
        snap.data.clone(),
        snap.epoch,
        snap.degraded,
        snap.relay_observations.clone(),
    )
}

/// 停后重读新鲜快照 + 其扫描元数据（epoch, degraded）。
///
/// **测试**：走注入缝 `fresh_session_source`（零真实扫描），元数据来自一次性测试
/// 覆盖（缺省健康 `(barrier+1,false)`）——旧/降级快照用例可精确构造。
/// **生产**：不能复用 `fresh_session_source` 的 2s 新鲜度（它可能直接返回 barrier
/// 之前的快照，epoch ≤ barrier，无法证明回合停了）→ 强制等待一次**启动晚于
/// barrier** 的健康扫描（`ensure_fresh_after`，3s 窗）。
#[cfg(test)]
fn read_post_stop_snapshot(
    st: &crate::remote::server::RemoteState,
    barrier_epoch: u64,
) -> (crate::session::SessionsResponse, u64, bool) {
    let sessions = st.fresh_session_source();
    let (epoch, degraded) = TEST_POST_STOP_META
        .with(|c| c.take())
        .unwrap_or((barrier_epoch.saturating_add(1), false));
    (sessions, epoch, degraded)
}

#[cfg(not(test))]
fn read_post_stop_snapshot(
    _st: &crate::remote::server::RemoteState,
    barrier_epoch: u64,
) -> (crate::session::SessionsResponse, u64, bool) {
    let snap = crate::adapter::scan_bus::ensure_fresh_after(
        barrier_epoch,
        std::time::Duration::from_secs(3),
    );
    (snap.data.clone(), snap.epoch, snap.degraded)
}

/// F03 repair round 2：等停后复核。**barrier 在 `Stopped` 之后采样**——任何
/// `epoch > barrier` 的扫描都启动于「已确认回合停止」之后；等待期间发布但启动于
/// barrier 之前的旧快照（epoch ≤ barrier）一律拒绝。
///
/// 要求同一 (工具, 会话 id) 仍在、pid 未变、且状态已离开运行中。返回 `Err(原因码)`：
/// - 快照旧于 barrier / degraded → [`HELD_REASON_STOP_UNVERIFIABLE`]；
/// - 找不到同 (工具, id) 的会话 / pid 变化 / 工具变化 → [`HELD_REASON_TARGET_CHANGED`]；
/// - 状态仍为运行中（与屏读结论矛盾） → [`HELD_REASON_STOP_UNCONFIRMED`]。
fn verify_target_stopped(
    st: &crate::remote::server::RemoteState,
    target: &DispatchTarget,
) -> Result<(), &'static str> {
    // repair round 2：barrier 必须在「已确认 Stopped」之后采样。
    let barrier_epoch = crate::adapter::scan_bus::scan_epoch();
    let (fresh, epoch, degraded) = read_post_stop_snapshot(st, barrier_epoch);
    if degraded || epoch <= barrier_epoch {
        return Err(HELD_REASON_STOP_UNVERIFIABLE);
    }
    let Some(session) = fresh
        .sessions
        .into_iter()
        .find(|s| s.id == target.session_id && s.agent_type.tool_id() == target.tool_id)
    else {
        return Err(HELD_REASON_TARGET_CHANGED);
    };
    if session.pid != target.pid || session.agent_type.tool_id() != target.tool_id {
        return Err(HELD_REASON_TARGET_CHANGED);
    }
    if is_running(&session.status) {
        return Err(HELD_REASON_STOP_UNCONFIRMED);
    }
    Ok(())
}

// F03 repair round 3 测试缝：**最终写入前**最后一帧（一次性，读取即清）。
// 缺省 `Some(vec![String::new()])` = 无忙态串、无输入行残留的干净帧。
#[cfg(test)]
thread_local! {
    static TEST_FINAL_FRAME: std::cell::RefCell<Option<Option<Vec<String>>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn set_final_frame_for_test(frame: Option<Vec<String>>) {
    TEST_FINAL_FRAME.with(|c| *c.borrow_mut() = Some(frame));
}

/// **停后最终写入前的输入行重读**（F03 repair round 3）：补扫/目标复核完成后、
/// 正文注入前，对同一目标再读**一帧**：
/// - 读不到 → [`HELD_REASON_STOP_UNVERIFIABLE`]；
/// - 忙碌态重现（`esc to interrupt` 又出现）→ [`HELD_REASON_STOP_UNVERIFIABLE`]；
/// - `claude_input_line_has_residue` 命中（疑似 Esc 撤回消息回填输入行）→
///   [`HELD_REASON_INPUT_LINE_RESIDUE`]。
///
/// 命中任一 → 正文零注入、行 held（用户可显式重试/撤回/编辑）。
fn verify_final_input_line(
    st: &crate::remote::server::RemoteState,
    session: &crate::session::Session,
    mode: &TurnStopMode,
) -> Result<(), &'static str> {
    let frame = match mode {
        TurnStopMode::Production => (st.screen_probe)(session.agent_type.tool_id(), session.pid),
        #[cfg(test)]
        TurnStopMode::Scripted(_) => TEST_FINAL_FRAME
            .with(|c| c.borrow_mut().take())
            .unwrap_or_else(|| Some(vec![String::new()])),
    };
    let Some(frame) = frame else {
        return Err(HELD_REASON_STOP_UNVERIFIABLE);
    };
    if !crate::inject::confirm::turn_stopped_in_lines(&frame) {
        return Err(HELD_REASON_STOP_UNVERIFIABLE);
    }
    if crate::inject::confirm::claude_input_line_has_residue(&frame) {
        return Err(HELD_REASON_INPUT_LINE_RESIDUE);
    }
    Ok(())
}

/// 等回合停（投递前门）：按 [`TurnStopMode`] 取屏源，调判据内核
/// [`crate::inject::confirm::await_turn_stopped`]。返回 (结论, 最后一帧屏)——
/// 最后一帧供 E1① 撤回窗口防护的输入行残留判定（仅 Stopped 态被消费；
/// 无屏读/未执行 → `None`）。
fn wait_turn_stopped(
    st: &crate::remote::server::RemoteState,
    session: &crate::session::Session,
    mode: TurnStopMode,
) -> (crate::inject::confirm::TurnStopWait, Option<Vec<String>>) {
    match mode {
        TurnStopMode::Production => {
            let pid = session.pid;
            let tool = session.agent_type.tool_id();
            // 捕获最后一帧（E1① 判据面）：每次成功屏读都记录，轮询结束后即
            // 「稳定判据达成那一拍」的屏（稳定闸 = 连续 N 拍一致，末帧即最新证据）
            let last_frame = std::cell::RefCell::new(None::<Vec<String>>);
            let result = crate::inject::confirm::await_turn_stopped(
                crate::inject::timing::poll_rounds(crate::inject::timing::TURN_STOP_POLL_TOTAL_MS),
                // 屏读经能力缝（生产 = read_screen_window；非 Windows / 读屏失败 →
                // None → 内核保守判「仍在跑」→ 回执降级为 Submitted，不冒充送达）
                || {
                    let frame = (st.screen_probe)(tool, pid);
                    if frame.is_some() {
                        *last_frame.borrow_mut() = frame.clone();
                    }
                    frame
                },
                || {
                    std::thread::sleep(std::time::Duration::from_millis(
                        crate::inject::timing::POLL_STEP_MS,
                    ))
                },
            );
            (result, last_frame.into_inner())
        }
        #[cfg(test)]
        TurnStopMode::Scripted(screens) => {
            // 窗 = 帧数（测试用「给了几帧」表达窗）；逐拍 pop_front，序列用尽 → None
            let rounds = screens
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .len()
                .max(1) as u32;
            let last_frame = std::cell::RefCell::new(None::<Vec<String>>);
            let result = crate::inject::confirm::await_turn_stopped(
                rounds,
                || {
                    let frame = screens
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .pop_front()
                        .flatten();
                    if frame.is_some() {
                        *last_frame.borrow_mut() = frame.clone();
                    }
                    frame
                },
                || {},
            );
            (result, last_frame.into_inner())
        }
    }
}

/// **R01 落账内核：mark_sent 失败 → 持久化 recovery（跨重启仍为 unknown）**。
///
/// 成功（`Sent` / `Submitted`）：`mark_sent_conn` 原子清 reserved / recovery / held，
/// 行以 sent_at 退出全部消费面。
///
/// 失败（`mark_sent_conn` 写不进去）：正文**已经写进终端**，行状态未知——必须
/// 让「未知」也持久化：
/// 1. 先写 `mark_recovery_conn(sent_persist_failed)`：成功后该行退出 pending、
///    `/session-queue` 投影 unknown + reason、普通 jump 被挡——**跨进程重启仍有效**
///    （这是 R01 的核心验收：重启后不得重发同一行）；
/// 2. recovery 也写不进去（库整体不可写）→ 保留旧口径的进程内 forced-held 兜底
///    （如实申报：仅本进程内有效，重启后需人工核对）。
///
/// 返回 `Err(错误文案)` 让调用方把回执降级为 `Failed`——落账失败绝不冒充送达。
fn persist_sent_state(
    conn: &rusqlite::Connection,
    st: &crate::remote::server::RemoteState,
    item: &QueueRow,
    reserved_token: Option<&str>,
) -> Result<(), String> {
    let now = chrono::Utc::now().timestamp_millis();
    // **R01 修复轮 3（Critical）**：生产 Sent/Submitted 必须先拿到本次认领 token。
    // 没有 token 就意味着「本次没有占到该行」——那它根本不该写 sent_at（可能是别人
    // 正在派发的行）。按丢失认领处理：不记成功、不清 forced-held，走与落账失败同一条
    // 保守收口（recovery / 如实失败）。
    let Some(token) = reserved_token else {
        let err_msg = msg_sent_persist_no_token(item.id);
        log::error!(
            "R01 Sent 结算缺少认领 token（item={} session={}）：{err_msg}",
            item.id,
            item.session_id
        );
        // 无 token 时不能声称 recovery 已持久化（它同样需要所有权）；进程内兜底
        force_hold_item(st, item.id, HELD_REASON_SENT_PERSIST_FAILED);
        return Err(err_msg);
    };
    match inject_queue::mark_sent_conn(conn, item.id, now, token) {
        Ok(()) => {
            clear_forced_held_item(st, item.id);
            Ok(())
        }
        Err(e) => {
            let err_msg = msg_sent_persist_fail(&e.to_string());
            log::error!(
                "R01 mark_sent 落账失败（item={} session={}）：{err_msg}——尝试持久化 recovery",
                item.id,
                item.session_id
            );
            // recovery 也带所有权条件：只有本次认领的行才可能走到这里（正文已写），
            // token 不匹配说明行已被他方接管/撤回——此时不能声称 recovery 已持久化。
            match inject_queue::mark_recovery_conn(
                conn,
                item.id,
                RECOVERY_REASON_SENT_PERSIST_FAILED,
                reserved_token,
            ) {
                Ok(true) => {
                    // recovery 已落库 = 「可能已发送/待核对」跨重启可见 → 进程内
                    // forced-held 不再需要（其语义已由 DB 承接），清掉避免同一事实
                    // 两处记账漂移。
                    clear_forced_held_item(st, item.id);
                }
                Ok(false) | Err(_) => {
                    // 库整体不可写 / 行已不归本次：进程内兜底（如实申报：重启后失效）
                    log::error!(
                        "R01 recovery 未能持久化（item={} session={}）：行不可写或已不归本次——仅进程内强制 held 兜底",
                        item.id,
                        item.session_id
                    );
                    force_hold_item(st, item.id, HELD_REASON_SENT_PERSIST_FAILED);
                }
            }
            Err(err_msg)
        }
    }
}

/// 落账（flush 的记账半边，conn 显式注入：生产 = `DB.lock()` 短临界区，测试 = 内存库；
/// 锁内只做 SQL）。返回投递结论（Task 6 演进：bool → Result——端点直发/插队需要
/// 失败原因作回执）：
/// - `Ok(())` = 已发出（Sent / D7/T3 Submitted 已投递未确认）；或挂起/等待/硬门保留
///   （行保持 pending/held 等下个跃迁或用户显式重试，**非失败**）；
/// - `Err(e)` = 注入失败原因（行已 mark_failed 退出 pending）；或 Held 持久化失败
///   （同样降级 mark_failed，调用方必须回 failed{error}，不得回「保留成功」）。
///
/// 挂起 / 等待 / Held 分支不写成功审计（Held 只留一条 `deferred:<原因码>`；held
/// 写入失败留 `failed:QUEUE_HELD_PERSIST_FAIL...`）。
pub(crate) fn settle(
    conn: &rusqlite::Connection,
    st: &crate::remote::server::RemoteState,
    item: &QueueRow,
    jump: bool,
    outcome: FlushOutcome,
    reserved_token: Option<&str>,
) -> Result<(), String> {
    settle_inner(conn, st, item, jump, outcome, reserved_token, None)
}

fn settle_inner(
    conn: &rusqlite::Connection,
    st: &crate::remote::server::RemoteState,
    item: &QueueRow,
    jump: bool,
    outcome: FlushOutcome,
    reserved_token: Option<&str>,
    legacy: Option<(&DispatchClaim, WriteEvidence)>,
) -> Result<(), String> {
    if item.agent_type == "opencode" {
        if matches!(outcome, FlushOutcome::Deferred | FlushOutcome::Suspended) {
            return Ok(());
        }
        let Some((claim, write_evidence)) = legacy else {
            return Err("QUEUE_SETTLEMENT_UNKNOWN: 缺少旧队列认领".into());
        };
        let outcome = &outcome;
        if item.identity_source == "managed" {
            if !matches!(claim, DispatchClaim::Legacy) {
                return Err(format!(
                    "QUEUE_SETTLEMENT_UNKNOWN: managed 队列项 {} 缺少仲裁认领，拒绝结算",
                    item.id
                ));
            }
            use crate::database::dao::opencode_action_arbitration::{
                settle_legacy_for_queue_with_audit, LegacySettle,
            };
            let (settlement, action, result, error) = match outcome {
                FlushOutcome::Sent => (
                    LegacySettle::Sent,
                    if jump { "jump" } else { "flush" },
                    "ok".to_string(),
                    None,
                ),
                FlushOutcome::Submitted { .. } => (
                    LegacySettle::Submitted,
                    if jump { "jump" } else { "flush" },
                    "unconfirmed".to_string(),
                    None,
                ),
                FlushOutcome::Failed(e) | FlushOutcome::Held(e) | FlushOutcome::HeldReserved(e) => {
                    (
                        LegacySettle::Unknown,
                        "fail",
                        "unconfirmed".to_string(),
                        Some(format!(
                            "QUEUE_DELIVERY_UNKNOWN: 无法确认队列项是否已投递：{e}"
                        )),
                    )
                }
                FlushOutcome::Suspended | FlushOutcome::Deferred => return Ok(()),
            };
            let summary = crate::inject::normalize::summarize(
                &item.content,
                crate::inject::normalize::AUDIT_SUMMARY_CHARS,
            );
            let channel = st.injector.name();
            let audit = inject_queue::SettlementAudit {
                ts: chrono::Utc::now().timestamp_millis(),
                device_id: &item.device_id,
                device_name: &item.device_name,
                agent_type: &item.agent_type,
                session_id: &item.session_id,
                channel,
                action,
                summary: &summary,
                result: &result,
            };
            settle_legacy_for_queue_with_audit(conn, item.id, settlement, &audit)
                .map_err(|e| format!("QUEUE_SETTLEMENT_UNKNOWN: 无法确认队列项是否已结算：{e}"))?;
            crate::remote::events::audit(
                action,
                &format!(
                    "sid={} channel={} result={}",
                    item.session_id, channel, result
                ),
            );
            return match error {
                Some(e) => Err(e),
                None => Ok(()),
            };
        }

        let DispatchClaim::Compat { token } = claim else {
            return Err("QUEUE_SETTLEMENT_UNKNOWN: 缺少兼容队列认领".into());
        };
        return settle_compat_claim(conn, st, item, jump, outcome, token, write_evidence);
    }
    // 四分支共用的审计出口（设备/会话/正文参数整组一致，只 action × result 不同）——
    // 收口为局部闭包防参数漂移：audit_write 的调用面只剩「何时记、记什么」两个决策
    let audit = |conn: &rusqlite::Connection, action: &str, result: &str| {
        super::audit_write(
            conn,
            st,
            &item.device_id,
            &item.device_name,
            &item.agent_type,
            &item.session_id,
            &item.content,
            action,
            result,
        );
    };
    // **接力屏障占位的单点收口（修复轮次 4）**：Held / Suspended / Failed 等
    // 「正文确定未写入」的结局，把**本次**的 `committed=0` 占位提升为已消费
    // （`committed=1` + 结算时刻 epoch + 当前 boot）。这样 abort 的写失败由这里兜底，
    // 不存在「永不可推进的 committed=0」导致会话永久停滞。第二次自动专用复核的
    // 零出站 Deferred 不同：它在正文前失败，本次 turn 不可能出现，必须撤销自己的
    // 占位而不是形成 committed 屏障，才能让同一合法前序恢复后重试。
    //
    // 未认领的 Held / Failed 可以落本行状态，但不得推进其他尝试的屏障占位。
    // **R03-2（2026-11-27）收紧 `Suspended|Deferred` 分支的所有权**：这两类是
    // 「未认领 / 认领后早退」，且**没有**「本次写了正文」的旁证。无 token = 本次
    // 从未认领，DB 里同 item 的 `committed=0` 占位必属另一次派发（CAS 输家 /
    // 他人抢占）——推进它 = 篡改他人状态（会把别人的「待观察起跑」判成已消费，
    // 后继被提前放行）。因此只有 `reserved_token.is_some()` 才推进或撤销占位。
    let finalize_own_placeholder = |conn: &rusqlite::Connection| {
        if reserved_token.is_none() {
            return;
        }
        let settle_epoch = crate::adapter::scan_bus::scan_epoch();
        match promote_own_placeholder(conn, &item.session_id, item.id, settle_epoch) {
            Ok(true) => log::debug!(
                "R02 结算：已把本次占位提升为已消费（会话 {} item={} epoch={settle_epoch}）",
                item.session_id,
                item.id
            ),
            Ok(false) => {}
            Err(e) => log::error!(
                "R02 结算：提升本次占位失败（会话 {} item={}）：{e}——该会话自动接力可能停滞，需人工核对",
                item.session_id,
                item.id
            ),
        }
    };
    let discard_retryable_placeholder = |conn: &rusqlite::Connection| {
        match discard_own_uncommitted_placeholder(conn, &item.session_id, item.id) {
            Ok(true) => log::debug!(
                "R03 第二次复核零出站：已撤销本次未提交屏障（会话 {} item={}），同一前序可重试",
                item.session_id,
                item.id
            ),
            Ok(false) => {}
            Err(e) => log::error!(
                "R03 第二次复核零出站：撤销未提交屏障失败（会话 {} item={}）：{e}——保留占位，fail-closed",
                item.session_id,
                item.id
            ),
        }
    };
    // **所有权总闸（R01 修复轮 1，Critical）**：`reserved_token = None` 表示本次
    // 没有认领到该行（CAS 输家 / 未走到认领）。此时**任何结算写都不得发生**：
    // 行可能属于另一次正在进行的派发（甚至已写入正文），写它 = 篡改他人状态。
    // 唯一的例外是「从未认领也不需要清理」的早退（Suspended/Deferred），它们本来
    // 就不写行状态。
    match outcome {
        // Suspended / Deferred：未投递。只有**本次**占位过才有东西要释放（reserve
        // 成功但后续门早退）——否则行会永久停在 reserved，用户连显式重试都点不到。
        // 用 token 条件释放：CAS 输家（token=None 或 token 不匹配）零副作用退出。
        //
        // **R03-2：无主（token=None）时也不推进屏障占位。** 本次从未认领，库里同
        // item 的 `committed=0` 必属另一次派发——推进它会把别人的「等起跑观察」
        // 判成已消费（后继被提前放行）。只有本次持有占位才有资格结算它。
        outcome @ (FlushOutcome::Suspended | FlushOutcome::Deferred) => {
            match reserved_token {
                Some(token) => {
                    // 先证明当前行仍属于本次；CAS 失配时连屏障也不能动。
                    let owned = inject_queue::get_conn(conn, item.id).is_some_and(|row| {
                        row.dispatch_reserved_at.is_some()
                            && row.dispatch_token.as_deref() == Some(token)
                    });
                    if owned {
                        let _ = inject_queue::release_dispatch_reserved_conn(conn, item.id, token);
                        if matches!(outcome, FlushOutcome::Deferred) {
                            // 当前持有 token 的 Deferred 只会来自第二次自动专用复核：
                            // 尚未写任何按键/正文，必须撤销而不是提交不可能完成的 turn 屏障。
                            discard_retryable_placeholder(conn);
                        } else {
                            finalize_own_placeholder(conn);
                        }
                    }
                }
                None => {
                    log::debug!(
                        "R03-2 结算：无主 Deferred/Suspended（会话 {} item={}）——不推进屏障占位（本次从未认领）",
                        item.session_id,
                        item.id
                    );
                }
            }
            Ok(())
        }
        FlushOutcome::Held(reason) => {
            // F03 硬门：未证实原回合已停止 → **held 持久化**（不写 sent/failed，
            // 行仍可见但不参与任何自动派发）。用户可显式重试（清 held 后再走原
            // 硬门）/撤回/编辑；自动路径绝不自动清 held。
            log::info!(
                "插队保留待处理（未证实回合已停/目标已变，行 held）：item={} session={} reason={reason}",
                item.id,
                item.session_id
            );
            // R01 修复轮 1/2（Critical）：Held 必须遵守所有权。带 token 时
            // `mark_held_conn` 是**原子转换**（`SET held_reason=?, dispatch_reserved_at=NULL,
            // dispatch_token=NULL WHERE id=? AND dispatch_token=?`）——写 held 与释放
            // 本次占位是同一条 UPDATE，且 token 不匹配时一行都不写（不会越权改别人的行）。
            //
            // `reserved_token=None` 只在「认领自身失败」时出现（那时行不是本次占的）；
            // 此时 mark_held 的无主版本要求行**未被任何占位**，否则 0 行 → 走下面的
            // 保守兜底（这条路径不会把仍未写入正文的行藏成 failed，见 Important 4）。
            if let Err(e1) = inject_queue::mark_held_conn(conn, item.id, &reason, reserved_token) {
                // F03 repair round 2/3：**held 写入失败不得回报保留成功**。先降级
                // mark_failed（退出 pending/visible）；若 failed 也写不进去，DB 行
                // 仍是 pending → 加入进程内强制 held 集，自动路径一律视为 held。
                let err_msg = msg_held_persist_fail(&e1.to_string());
                log::error!(
                    "插队保留失败（item={} session={}）：{err_msg}",
                    item.id,
                    item.session_id
                );
                // **R01 修复轮 2（Important 4）**：正文**未写入**的行不得被藏成
                // failed 终态——failed 行退出 visible（用户失去撤回/编辑入口），
                // 而这条消息其实从未发出，把它标成「失败终态」既误导也剥夺处置入口。
                //
                // 分两种形态：
                // - **有 token（本次占着该行）**：库写不进去是存储故障，行仍是
                //   reserved/可见。**不写 failed**，只进进程内 forced-held 让自动
                //   路径停手；如实回错误（端点回 failed{error}，前端保留草稿），
                //   行留在库里等人工撤回/编辑。
                // - **无 token（认领前失败，行是纯 pending）**：为了让自动路径不再
                //   反复领它，才允许无主 mark_failed 作为退出 pending 的兜底
                //   （该函数自带「未被占位」谓词，不会碰别人的行）。
                // **R01 修复轮 3（Important 2）**：`reserve_persist_failed` 是无主失败里
                // 唯一**不允许**隐藏的情形——那次失败本身就是「占位写不进库」，此时把行
                // 标成 failed 等于因存储故障而隐藏一条从未发送的消息，用户连撤回/编辑都
                // 点不到。保持 pending/可见 + 进程内 forced-held。
                let unowned_hide_allowed = reason != HELD_REASON_RESERVE_PERSIST_FAILED;
                if reserved_token.is_some() || !unowned_hide_allowed {
                    let combined = msg_held_persist_keep_visible(&e1.to_string(), &reason);
                    log::error!(
                        "插队保留失败（保持可见，item={} session={}）：{combined}——仅进程内强制 held，不改 DB",
                        item.id,
                        item.session_id
                    );
                    force_hold_item(st, item.id, HELD_REASON_HELD_PERSIST_FAILED);
                    audit(
                        conn,
                        if jump { "jump" } else { "flush" },
                        &format!("failed:{combined}"),
                    );
                    return Err(combined);
                }
                match inject_queue::mark_failed_unowned_conn(conn, item.id, &err_msg) {
                    Ok(()) => {
                        clear_forced_held_item(st, item.id);
                        audit(
                            conn,
                            if jump { "jump" } else { "flush" },
                            &format!("failed:{err_msg}"),
                        );
                        return Err(err_msg);
                    }
                    Err(e2) => {
                        let combined =
                            msg_held_persist_double_write(&e1.to_string(), &e2.to_string());
                        log::error!(
                            "插队保留双写失败（item={} session={}）：{combined}——加入进程内强制 held",
                            item.id,
                            item.session_id
                        );
                        force_hold_item(st, item.id, HELD_REASON_HELD_PERSIST_FAILED);
                        audit(
                            conn,
                            if jump { "jump" } else { "flush" },
                            &format!("failed:{combined}"),
                        );
                        return Err(combined);
                    }
                }
            }
            clear_forced_held_item(st, item.id);
            finalize_own_placeholder(conn);
            audit(
                conn,
                if jump { "jump" } else { "flush" },
                &format!("deferred:{reason}"),
            );
            Ok(())
        }
        FlushOutcome::Sent => match persist_sent_state(conn, st, item, reserved_token) {
            Ok(()) => {
                audit(conn, if jump { "jump" } else { "flush" }, "ok");
                Ok(())
            }
            Err(err_msg) => {
                audit(
                    conn,
                    if jump { "jump" } else { "flush" },
                    &format!("failed:{err_msg}"),
                );
                Err(err_msg)
            }
        },
        FlushOutcome::Submitted { .. } => {
            // D7/T3：注入 Ok + 戳未中 + 屏读无滞留草稿 = 消息已被 TUI 收进内部
            // 队列（已投递未确认）。行必须消费退出 pending——消息已在 TUI 手里，
            // flush 循环再投即双发（TUI 那份无法撤回），故 mark_sent；但不得冒充
            // 确认成功（Sent 的 ok）也不得误报失败（failed:e 会诱导重试 = 双发），
            // 审计 result=unconfirmed 单列，与「确认送达 ok」「确认失败 failed:e」
            // 三分。Submitted 仅直发分诊产出（jump 以占用排空定论），action 沿
            // 路径标注仅为防呆对称
            match persist_sent_state(conn, st, item, reserved_token) {
                Ok(()) => {
                    audit(conn, if jump { "jump" } else { "flush" }, "unconfirmed");
                    Ok(())
                }
                Err(err_msg) => {
                    audit(
                        conn,
                        if jump { "jump" } else { "flush" },
                        &format!("failed:{err_msg}"),
                    );
                    Err(err_msg)
                }
            }
        }
        FlushOutcome::Failed(e) => {
            // R01 修复轮 2（Critical）：带 token = 本次占着该行 → 原子清本次占位；
            // 无 token = 认领前失败（行仍是纯 pending）→ 无主版本（自带
            // `dispatch_reserved_at IS NULL` 谓词，不会碰别人的占位）。
            let failed_write = match reserved_token {
                Some(token) => inject_queue::mark_failed_conn(conn, item.id, &e, token),
                None => inject_queue::mark_failed_unowned_conn(conn, item.id, &e),
            };
            if let Err(pe) = failed_write {
                let err_msg = msg_failed_persist_fail(&pe.to_string());
                force_hold_item(st, item.id, HELD_REASON_HELD_PERSIST_FAILED);
                audit(conn, "fail", &format!("failed:{err_msg}"));
                return Err(err_msg);
            }
            clear_forced_held_item(st, item.id);
            // **接力屏障占位提升**（修复轮次 3/4）：正文确定未写入（commit 失败走
            // HeldReserved 不走本分支）→ 把这次终态标记为已消费是安全的，并让后续
            // 真实起跑事件能推进它（可恢复，不永久停滞）。带所有权条件
            // （见 `finalize_own_placeholder`）。
            finalize_own_placeholder(conn);
            audit(conn, "fail", &format!("failed:{e}"));
            Err(e)
        }
        // **R02 修复轮次 1：正文已写入、接力屏障提交失败**。
        //
        // 该行**完全不写**：不 mark_sent（送达未经屏障确认）、不 mark_failed（正文
        // 已在宿主里，标失败会诱导重发）、不清 `dispatch_reserved_at`/token（保留占位
        // 才能让重启后的 `next_pending_conn` 返回 None —— 后继拿不到队首，不会越过
        // 这条未知项去派 C）、不写 held_reason（held 语义是「正文确定未写入」）。
        // 只置进程内强制 held（本进程内自动路径同样停手）+ 一条审计 + 上抛 Err
        // （端点按可地址化 unavailable 回执）。
        FlushOutcome::HeldReserved(reason) => {
            if reason == "delivery_uncertain" {
                // 尽力持久化未知事实；失败时保留原占位与进程内阻断。
                if let Err(error) =
                    inject_queue::mark_recovery_conn(conn, item.id, &reason, reserved_token)
                {
                    log::error!("写入未知状态落库失败: {error}");
                }
            }
            log::error!(
                "R02 接力屏障提交失败，正文已写入但拦截状态未落库（item={} session={}）：保留占位，重启后队首仍阻塞",
                item.id,
                item.session_id
            );
            force_hold_item(st, item.id, &reason);
            audit(conn, "fail", &format!("failed:{reason}"));
            Err(reason)
        }
    }
}

/// 兼容行的 token CAS 结算。成功才写审计；DB 错/零行直接上抛
/// `QUEUE_SETTLEMENT_UNKNOWN`，不冒充成功、不诱导重投。
fn settle_compat_claim(
    conn: &rusqlite::Connection,
    st: &crate::remote::server::RemoteState,
    item: &QueueRow,
    jump: bool,
    outcome: &FlushOutcome,
    token: &str,
    write_evidence: WriteEvidence,
) -> Result<(), String> {
    use crate::database::dao::inject_queue::CompatSettle;
    let (settlement, action, result, error) = match outcome {
        FlushOutcome::Sent => (
            CompatSettle::Sent,
            if jump { "jump" } else { "flush" },
            "ok".to_string(),
            None,
        ),
        FlushOutcome::Submitted { .. } => (
            CompatSettle::Submitted,
            if jump { "jump" } else { "flush" },
            "unconfirmed".to_string(),
            None,
        ),
        // 只有整次 attempt 的结构化证据证明零写入，才允许 not_sent 终态；
        // 任何先前写入/可能写入（含 Esc 已发出后的确认失败）一律 unknown。
        FlushOutcome::Failed(e) if write_evidence == WriteEvidence::None => (
            CompatSettle::NotSent,
            "fail",
            format!("failed:{e}"),
            Some(e.clone()),
        ),
        FlushOutcome::Failed(e) => (
            CompatSettle::Unknown,
            "fail",
            "unconfirmed".to_string(),
            Some(format!(
                "QUEUE_DELIVERY_UNKNOWN: 无法确认队列项是否已投递：{e}"
            )),
        ),
        // 旧队列认领后若意外进入保留态，
        // 不能按 not_sent 放回可重试；一律 unknown 保留 token。
        FlushOutcome::Held(reason) | FlushOutcome::HeldReserved(reason) => (
            CompatSettle::Unknown,
            if jump { "jump" } else { "flush" },
            format!("aborted:{reason}"),
            Some(format!("QUEUE_NOT_DELIVERED: 未投递：{reason}，请人工确认")),
        ),
        // 认领发生在前置检查之后；挂起/等待不应持 token。若确实没有副作用，
        // 保持原样（不写审计、不动行），由下个跃迁重试。
        FlushOutcome::Suspended | FlushOutcome::Deferred => return Ok(()),
    };
    let reason = match outcome {
        FlushOutcome::Failed(e) if write_evidence == WriteEvidence::None => Some(e.as_str()),
        _ => None,
    };
    let summary = crate::inject::normalize::summarize(
        &item.content,
        crate::inject::normalize::AUDIT_SUMMARY_CHARS,
    );
    let channel = st.injector.name();
    let audit = inject_queue::SettlementAudit {
        ts: chrono::Utc::now().timestamp_millis(),
        device_id: &item.device_id,
        device_name: &item.device_name,
        agent_type: &item.agent_type,
        session_id: &item.session_id,
        channel,
        action,
        summary: &summary,
        result: &result,
    };
    // 结算 CAS 与审计同一事务：审计失败 → 整体回滚，行保留 token、不可派发。
    inject_queue::settle_compat_dispatch_with_audit_conn(
        conn, item, token, settlement, reason, &audit,
    )
    .map_err(|e| format!("QUEUE_SETTLEMENT_UNKNOWN: 无法确认队列项是否已结算：{e}"))?;
    crate::remote::events::audit(
        action,
        &format!(
            "sid={} channel={} result={}",
            item.session_id, channel, result
        ),
    );
    match error {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// Task 7a：managed OpenCode 旧行在**首个终端副作用之前**的原目标复核。
///
/// 判据（全部只读，任一失配即 false；读取/查询错误同样 false——fail-closed）：
/// 1. `opencode_legacy_targets` 里该实际队列行有且仅有一份原目标，且与该行的
///    device/session/action 三元组逐字一致（`legacy_target_for_queue` 已含此核对）；
/// 2. 该行唯一关联的 legacy 仲裁仍为 `reserved`（尚未被任何路径认领）；
/// 3. 原窗口进程仍在、创建代/boot 与登记原值一致（观察注册表当前打开窗口；
///    多窗口同 SID 只认原 pid，不按裸 SID 选新窗）；
/// 4. 原服务进程仍在且启动毫秒等于登记原值（服务换代 = 目标失效）；
/// 5. 原窗口的已核验目录 realpath 仍等于原目标目录；
/// 6. **实际要注入的会话 pid 就是冻结的原窗 pid**——同 SID 可能同时有多个窗口，
///    按 `(tool, SID)` 选出的候选若已换成新窗，探针/Esc/正文都会落到非原目标上，
///    必须在此一并拒绝（Deferred、零认领、零按键、零正文）。
///
/// 只对 `agent_type == "opencode"` 且 `identity_source == "managed"` 的行调用；
/// 同 SID 其它工具不会进来，OpenCode 旁表不可读也不触及其它 CLI。
#[cfg(windows)]
fn managed_legacy_target_current(
    st: &crate::remote::server::RemoteState,
    item: &QueueRow,
    inject_pid: u32,
) -> bool {
    use crate::database::dao::opencode_action_arbitration as arbitration;

    // ① 原目标（含队列行/仲裁行身份核对；缺表/读失败 → None）。
    let target = match st
        .store
        .with(|conn| arbitration::legacy_target_for_queue(conn, item.id))
    {
        Ok(Some(target)) => target,
        _ => return false,
    };
    // ② 仲裁仍 reserved 且唯一（claim 会自己做第二次 CAS；这里只是让预检结论与
    //    实际 claim 同口径，避免对已认领/未知行做任何终端动作）。
    if !matches!(
        st.store
            .with(|conn| arbitration::legacy_state_for_queue(conn, item.id)),
        Ok(Some(arbitration::LegacyState::Queued))
    ) {
        return false;
    }
    if target.window_pid <= 0
        || target.runtime_pid <= 0
        || u32::try_from(target.window_pid).is_err()
        || u32::try_from(target.runtime_pid).is_err()
    {
        return false;
    }
    let window_pid = u32::try_from(target.window_pid).unwrap_or(0);
    let runtime_pid = u32::try_from(target.runtime_pid).unwrap_or(0);
    // **原窗绑定**：实际注入目标必须是冻结原窗——同 SID 的同工具会话候选可能已切到
    // 另一个窗口，按 `(tool, SID)` 选出的 `session.pid` 一旦不是原窗 pid，探针/Esc/
    // 正文就会落到非原目标；这里在首个终端副作用之前直接拒绝（纯内存比较，零副作用）。
    if inject_pid != window_pid {
        return false;
    }
    // ③ 原窗创建代仍与实时值一致。
    if crate::services::opencode_native::process_creation(window_pid)
        != u64::try_from(target.window_creation).ok()
    {
        return false;
    }
    // ④ 原窗仍在打开同一会话、boot 未变；多窗口只认原 pid。
    let opened = st
        .opencode_native
        .windows_opened_sessions(Some(&item.session_id));
    let mut matches = opened.into_iter().filter(|window| window.pid == window_pid);
    let Some(window) = matches.next() else {
        return false;
    };
    if matches.next().is_some() {
        return false;
    }
    if window.process_creation != u64::try_from(target.window_creation).unwrap_or(0)
        || window.boot.as_deref() != target.window_boot.as_deref()
    {
        return false;
    }
    // ⑤ 原服务进程代际仍在（pid+启动毫秒全等）；服务 pid 实时创建时刻仅作附加
    //    fail-closed：登记时有值就必须仍相等。
    if crate::monitor::opencode_observation::production_process_fact(runtime_pid)
        != Some(target.runtime_started_at_ms)
    {
        return false;
    }
    if target.service_creation > 0
        && crate::services::opencode_native::process_creation(runtime_pid)
            != u64::try_from(target.service_creation).ok()
    {
        return false;
    }
    // ⑥ 原窗口的已核验目录（观察到的 route directory，若观察携带）仍需 realpath
    //    相等；观察不携带目录 = 该面未知，不影响已核验的 ③–⑥。
    if let Some(observed_directory) = window.directory.as_deref() {
        let Some(observed) = std::path::Path::new(observed_directory).canonicalize().ok() else {
            return false;
        };
        if observed.to_string_lossy().as_ref() != target.directory {
            return false;
        }
    }
    true
}

#[cfg(not(windows))]
fn managed_legacy_target_current(
    _st: &crate::remote::server::RemoteState,
    _item: &QueueRow,
    _inject_pid: u32,
) -> bool {
    false
}

/// 调用方持有旧写许可和路由读锁，直到持久结算完成。
fn try_opencode_attempt(
    st: &crate::remote::server::RemoteState,
    item: &QueueRow,
    jump: bool,
    confirm_timeout_override: Option<u64>,
) -> FlushAttempt {
    // 会话 id 只在工具内唯一（watcher/dedup 同口径）：必须按 (tool, id) 复合匹配，
    // 跨工具撞 id 时裸 id 匹配会向错误会话的 pid 注入
    // 动作路径：取新鲜快照（龄超窗补扫并等待），绝不按陈旧快照的会话定位去投递
    let Some(session) = st
        .fresh_session_source()
        .sessions
        .into_iter()
        .find(|s| s.id == item.session_id && s.agent_type.tool_id() == item.agent_type)
    else {
        return FlushAttempt {
            outcome: FlushOutcome::Suspended,
            claim: DispatchClaim::None,
            write_evidence: WriteEvidence::None,
        };
    };

    // OpenCode 无法验证回合停止，运行中绝不盲发 Esc 或正文。
    if is_running(&session.status) {
        return FlushAttempt::deferred(DispatchClaim::None);
    }
    let route = crate::inject::routing::route(
        session.agent_type.tool_id(),
        session.form,
        session.pid,
        std::env::consts::OS,
    );
    if !crate::inject::routing::has_terminal_candidate(&route)
        || (st.dialog_probe)(&session.id, session.pid).is_some()
    {
        return FlushAttempt::deferred(DispatchClaim::None);
    }
    if item.agent_type == "opencode" && crate::database::legacy_recovery_failed() {
        return FlushAttempt::deferred(DispatchClaim::None);
    }
    // ===== Task 7a：managed OpenCode 旧行的原目标复核 =====
    //
    // 登记时冻结的 `opencode_legacy_targets` 只证明「入队当时」的目标。首次终端
    // 副作用之前必须再证明这条实际队列行仍锚定**同一个原控制台/服务代际**：
    // 原窗进程创建代与 boot、原服务进程创建代与登记代际、已核验目录都得对得上，
    // 且该行恰好唯一关联一条 legacy 仲裁与一份目标证据。任一不符/读取失败 →
    // 保守 Deferred：零 claim、零键、零结算；不写失败、不冻结、不改身份。
    //
    // 隔离边界：本分支只看 `agent_type == "opencode"` 且 `identity_source ==
    // "managed"` 的行；同 SID 的 Claude/Codex/Kimi 行不进入，OpenCode 旁表不可读
    // 也只影响本行。no_id B2 行走既有 compat CAS，不在此列。
    if item.agent_type == "opencode" && item.identity_source == "managed" {
        // 复核必须绑定**实际要注入的会话 pid**（`session.pid`），不是裸 SID：原窗仍
        // 打开但同 SID 的候选已换成另一窗口时，这里必须拒绝（Deferred、零副作用）。
        if !managed_legacy_target_current(st, item, session.pid) {
            log::warn!(
                "managed OpenCode 旧队列项 {} 的原控制台/服务代际或注入 pid {} 无法核对，本轮不认领不投递",
                item.id,
                session.pid
            );
            return FlushAttempt::deferred(DispatchClaim::None);
        }
    }
    // ===== Task 7a：**仅 OpenCode** 在首个终端副作用之前的持久认领 =====
    // - managed OpenCode：按实际 queue_id 把仲裁 reserved → dispatching（原生账本
    //   的全局 actionId 不作为旧队列行的身份）；
    // - OpenCode 显式 no_id：按实际 queue_id 做 compat CAS
    //   `compat_delivery='ready'` → `frozen_reason='compat_dispatching:<token>'`，
    //   验证原 device/session/tool/content、合法无 ID 身份、未冻结未结算、仲裁表
    //   零引用；恰好一行且 commit 成功才继续。请求 B 触发队首 A 时，认领的是 A。
    let claim = if item.identity_source == "managed" {
        use crate::database::dao::opencode_action_arbitration::QueueClaim;
        match st.store.with(|conn| {
            crate::database::dao::opencode_action_arbitration::claim_legacy_for_queue(conn, item.id)
        }) {
            Ok(QueueClaim::Claimed) => DispatchClaim::Legacy,
            result => {
                log::warn!("旧队列项 {} 仲裁拒绝或读取失败: {result:?}", item.id);
                DispatchClaim::None
            }
        }
    } else {
        let token = inject_queue::new_compat_attempt_token();
        match st
            .store
            .with(|conn| inject_queue::claim_compat_dispatch_conn(conn, item, &token))
        {
            Ok(true) => DispatchClaim::Compat { token },
            Ok(false) => {
                log::warn!(
                    "兼容 OpenCode 队列项 {} 认领被拒绝（状态/身份/仲裁引用/CAS 不符），本轮不投递",
                    item.id
                );
                DispatchClaim::None
            }
            Err(e) => {
                log::warn!(
                    "兼容 OpenCode 队列项 {} 认领读取失败: {e}——本轮让位",
                    item.id
                );
                DispatchClaim::None
            }
        }
    };
    if claim == DispatchClaim::None {
        return FlushAttempt::deferred(claim);
    }
    // 整次 attempt 的结构化写入证据：初始零写入；任何注入调用 Ok 或返回
    // MayHaveWritten 后，后续失败一律不得再按 not_sent 结算。
    let mut write_evidence = WriteEvidence::None;
    let spec = crate::inject::families::family_for(&item.agent_type)
        .unwrap_or(crate::inject::families::FALLBACK_SPEC);
    let confirm_timeout = confirm_timeout_override.unwrap_or(spec.confirm_timeout_ms);

    let _cycle = crate::remote::content::begin_confirm_cycle(&item.agent_type, &item.session_id);
    let baseline = (!jump)
        .then(|| super::confirm::capture_confirm_baseline(st, &item.agent_type, &item.session_id));
    let receipt = match record_inject_result(
        &mut write_evidence,
        st.injector.inject_action_evidence(
            session.pid,
            InjectAction::Text {
                text: &item.content,
                spec: &spec,
            },
        ),
    ) {
        Err(e) => super::confirm::DirectReceipt::Failed(e),
        Ok(()) => match baseline {
            Some(base) => super::confirm::await_direct_receipt_with_baseline(
                st,
                &session,
                &item.content,
                confirm_timeout,
                &base,
            ),
            None => match super::confirm::await_jump_receipt(st, &session, &item.content) {
                Ok(()) => super::confirm::DirectReceipt::Confirmed,
                Err(e) => super::confirm::DirectReceipt::Failed(e),
            },
        },
    };
    let outcome = match receipt {
        super::confirm::DirectReceipt::Confirmed => FlushOutcome::Sent,
        super::confirm::DirectReceipt::Failed(e) => FlushOutcome::Failed(e),
        super::confirm::DirectReceipt::DeliveryUncertain => {
            FlushOutcome::Failed("delivery_uncertain".into())
        }
        super::confirm::DirectReceipt::Submitted {
            confirm_floor_ts,
            confirm_body,
            confirm_signature_enabled,
        } => FlushOutcome::Submitted {
            confirm_floor_ts,
            confirm_body,
            confirm_signature_enabled,
        },
    };
    FlushAttempt {
        claim,
        write_evidence,
        outcome,
    }
}

fn dispatch_opencode(
    st: &crate::remote::server::RemoteState,
    item: &QueueRow,
    jump: bool,
    timeout: Option<u64>,
) -> DispatchResult {
    let deferred = DispatchResult {
        outcome: FlushOutcome::Deferred,
        attempted_item_id: None,
        release_warning: None,
        written_stage: None,
    };
    let Some(_route) = st.opencode_native.try_legacy_permit_now(&item.session_id) else {
        return deferred;
    };
    let Ok(_policy) = crate::services::opencode_native::policy::acquire_legacy(
        &st.store,
        crate::session::AgentType::OpenCode,
    ) else {
        return deferred;
    };
    let eligible = st.store.with(|c| -> rusqlite::Result<bool> {
        Ok(
            !crate::database::dao::opencode_actions::owns_session_conn(c, &item.session_id)?
                && inject_queue::get_conn(c, item.id).as_ref() == Some(item)
                && inject_queue::is_dispatchable_conn(c, item.id)?,
        )
    });
    if !matches!(eligible, Ok(true)) {
        return deferred;
    }
    let attempt = try_opencode_attempt(st, item, jump, timeout);
    let settled = st.store.with(|c| {
        settle_inner(
            c,
            st,
            item,
            jump,
            attempt.outcome.clone(),
            None,
            Some((&attempt.claim, attempt.write_evidence)),
        )
    });
    DispatchResult {
        outcome: match settled {
            Ok(()) => attempt.outcome,
            Err(e) => FlushOutcome::Failed(e),
        },
        attempted_item_id: Some(item.id),
        ..deferred
    }
}
/// 一次派发尝试的完整结果（R01 修复轮 2，Important 2）。
///
/// **为什么需要 `attempted_item_id`**：`/session-send` 先把消息入队（拿到新 id C），
/// 再调 [`flush_one`] 尝试直发。但 `flush_one` 领的是**该会话的队首**——若队列里已有
/// 更早的 B，本次实际尝试的是 B，而不是刚入队的 C。端点若把结果无条件套在 C 上，
/// 就会出现「B 的占位失败被报成 C 不可用」，前端据此把 C 标成不可用（而 C 其实正常
/// 排队等待）。把「本次实际尝试的是哪一条」显式带出来，端点才能如实回执。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchResult {
    pub outcome: FlushOutcome,
    /// 本次实际领取并尝试派发的条目 id；`None` = 没有领取任何条目
    /// （队列空 / 强制 held 阻塞 / 会话不匹配到队首之前就早退）。
    pub attempted_item_id: Option<i64>,
    /// 写入已成功、但控制台复位失败的错误码（第八轮复审 Important 1）：
    /// **独立警告**，不改变 outcome 终态（Confirmed 仍 Sent、Submitted 仍中性）。
    pub release_warning: Option<u32>,
    /// **最后已写阶段**（第十轮复审 Important 3）：多步投递（codex 草稿→Tab→Esc）
    /// 的进度事实，独立于错误文案，避免被 i18n 整句替换压平。
    pub written_stage: Option<WriteStage>,
}

/// 多步投递的**实际写入进度**（只由真正写成功的步骤推进，不用推测）。
///
/// 顺序语义（codex 键序）：`Draft`（正文进 composer）→ `Enqueued`（Tab 已入宿主
/// 队列）→ `FinalKey`（Esc 直插已发出）。Claude 单段正文 = `Draft`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteStage {
    /// 正文已写入但**尚未提交**（codex 草稿；普通正文含提交回车 = FinalKey）
    Draft,
    /// 开菜单命令已提交（kimi 的 `/permissions` + 回车①）
    MenuOpen,
    /// Tab 已入宿主队列（消息已进 codex 队列，尚未直插）
    Enqueued,
    /// 档位已选中但**尚未最终提交/确认**（codex 初次数字选档、kimi 方向导航）
    Selected,
    /// **仅清理/关闭动作已写入，尚未选择或提交任何变更**（codex 残留 overlay
    /// 的 Esc 清场）。与 Draft/Selected 同属「未提交」，但语义更弱（连草稿都没写），
    /// 核对只需读到权威原档即可恢复。
    Cleanup,
    /// 最终键（Esc / 提交回车 / 确认框肯定项）已写入
    FinalKey,
    /// **最终确认键可能已写入但结果未知**（P1 复审）：底层写入口可能在输入事件
    /// 已写入后、随后查询输入缓冲失败时返回 `Err`。编排角色已知本次是最终确认，
    /// 因此不能沿用 `selected`（未提交）让旧档解锁；也不能断言 `final_key`
    /// （写入未确认）。前端按提交未知（unknown）核对：命中目标档或离开基线才解锁。
    FinalUncertain,
}

impl WriteStage {
    pub fn wire(self) -> &'static str {
        match self {
            WriteStage::Draft => "draft",
            WriteStage::MenuOpen => "menu_open",
            WriteStage::Enqueued => "enqueued",
            WriteStage::Selected => "selected",
            WriteStage::Cleanup => "cleanup",
            WriteStage::FinalKey => "final_key",
            WriteStage::FinalUncertain => "final_uncertain",
        }
    }
}

/// 单次投递内核（显式路径：端点直发 / 插队复用）：jump=true 越过「仍在运行」复核
/// （裁决 12 插队语义），但仍要求快照中会话存在（红·中断挂起，W2）。成功/失败都写
/// 审计（DB + events::audit 日志并行）。
///
/// **显式 vs 自动（D24）**：本入口是**用户显式发送**的语义——不受逐回合派发闸门
/// 限制（用户意图 ≠ 自动接力），但派出后会占位当前自然终态，防止其后的自动唤醒
/// 路径在同一终态上再派后继。自动接力（事件臂 / 扫表 / 启动对账）走
/// [`flush_one_auto`]。
///
/// 返回值（Task 6 P1-4 终态：Result → [`FlushOutcome`] 五态上抛，端点按态精确映射
/// delivered/submitted/queued/failed）：
/// - `Sent` = 已发出（行已 mark_sent）；
/// - `Submitted` = 已投递未确认（D7/T3：消息已被 TUI 收进内部队列，行已 mark_sent
///   消费退出 pending——防 flush 循环重投 = 双发；中性非失败，端点按 submitted 回执）；
/// - `Failed(e)` = 注入失败原因（行已 mark_failed 退出 pending——失败不留残留，重试安全，W1）；
/// - `Suspended` = 快照中无此会话（行保持 pending 等会话回来）；
/// - `Deferred` = 仍在运行非插队 / 无 pending / 自动闸门未放行（行保持 pending 等下个
///   跃迁，**非失败**——端点按 queued 回执，挂起项由 flush 循环/对账接力）。
///
/// DB 依赖经 `st.store`：生产 `DeviceStore::Global`（即全局 DB 同锁同连接），
/// 测试注入内存库（端点测试零接触真实 ~/.tuvis）。
pub fn flush_one(
    st: &crate::remote::server::RemoteState,
    session_id: &str,
    jump: bool,
) -> FlushOutcome {
    flush_one_with(st, session_id, jump, None)
}

/// 变体：直发确认轮询窗可覆盖（透传 [`try_flush_with`]，测试小超时入口）。
pub(crate) fn flush_one_with(
    st: &crate::remote::server::RemoteState,
    session_id: &str,
    jump: bool,
    confirm_timeout_override: Option<u64>,
) -> FlushOutcome {
    flush_one_full(
        st,
        session_id,
        jump,
        confirm_timeout_override,
        TurnStopMode::Production,
        false,
        false,
    )
    .outcome
}

/// **D24 自动接力入口**（跃迁事件臂 / 60s 扫表 / 启动对账共用）：与 [`flush_one`]
/// 的唯一差别 = 受 DB 接力屏障约束——同一自然终态派过一条后，直到观察到该条开启的
/// 回合运行过并再次回到可输入态之前，返回 `Deferred`（不投递不消费队首）。会话快照
/// 运行中时同样 `Deferred`。
///
/// **C04 / C-6（2026-12-02）**：生产自动路径全部改走工具范围的
/// [`flush_one_auto_scoped`]（裸 id 会领走同 id 另一个工具的队首）；本函数保留给
/// 既有单测的「无工具上下文」调用形态，因此仅测试构建可见。
#[cfg(test)]
pub(crate) fn flush_one_auto(
    st: &crate::remote::server::RemoteState,
    session_id: &str,
) -> FlushOutcome {
    flush_one_full(
        st,
        session_id,
        false,
        None,
        TurnStopMode::Production,
        true,
        false,
    )
    .outcome
}

/// **C04 / C-6**：工具范围自动接力（事件批 / 扫表 / 启动对账的落点）——
/// 队首只取该工具的队列行，其余闸门与 [`flush_one_auto`] 完全一致。
pub(crate) fn flush_one_auto_scoped(
    st: &crate::remote::server::RemoteState,
    session_id: &str,
    agent_type: &str,
) -> FlushOutcome {
    flush_one_full_scoped(
        st,
        session_id,
        false,
        None,
        TurnStopMode::Production,
        true,
        false,
        Some(agent_type),
    )
    .outcome
}

/// 变体（测试专属）：**等回合停的屏源可脚本化**。生产路径一律走
/// [`flush_one`] / [`flush_one_with`]（`TurnStopMode::Production`）——本入口只给
/// 单测驱动「忙屏 → 闲屏」序列用，避免那段控制流只有实机能覆盖（本批硬要求）。
///
/// 默认 `interrupt_confirmed = true`：既有 E1/等停用例都在验证「用户已确认打断」
/// 之后的控制流。未确认路径用 [`flush_one_scripted_with_confirmed`] 显式传 false。
#[cfg(test)]
pub(crate) fn flush_one_scripted(
    st: &crate::remote::server::RemoteState,
    session_id: &str,
    jump: bool,
    turn_stop_mode: TurnStopMode,
) -> FlushOutcome {
    flush_one_scripted_with_confirmed(st, session_id, jump, turn_stop_mode, true)
}

/// 变体（测试专属）：`interrupt_confirmed` 显式可调（F03 repair③ 的零按键用例）。
#[cfg(test)]
pub(crate) fn flush_one_scripted_with_confirmed(
    st: &crate::remote::server::RemoteState,
    session_id: &str,
    jump: bool,
    turn_stop_mode: TurnStopMode,
    interrupt_confirmed: bool,
) -> FlushOutcome {
    flush_one_full(
        st,
        session_id,
        jump,
        None,
        turn_stop_mode,
        false,
        interrupt_confirmed,
    )
    .outcome
}

/// [`flush_one`] 的完整形态（参数全开；上面各入口都是它的薄壳）。
///
/// `auto_relay`：true = 自动接力（受 D24 逐回合派发闸门约束）；false = 用户显式
/// 发送/插队（不受闸门限制，但占位当前终态）。
/// `interrupt_confirmed`：运行中 claude 插队的打断确认（仅显式 jump 路径消费）。
pub(crate) fn flush_one_full(
    st: &crate::remote::server::RemoteState,
    session_id: &str,
    jump: bool,
    confirm_timeout_override: Option<u64>,
    turn_stop_mode: TurnStopMode,
    auto_relay: bool,
    interrupt_confirmed: bool,
) -> DispatchResult {
    flush_one_full_scoped(
        st,
        session_id,
        jump,
        confirm_timeout_override,
        turn_stop_mode,
        auto_relay,
        interrupt_confirmed,
        None,
    )
}

/// [`flush_one_full`] 的**工具范围**形态（C04 / C-6）。
///
/// `agent_type = Some(tool)` 时，队首只在该工具的队列行里选（[`inject_queue::
/// next_pending_for_tool_conn`]）：同 id 不同工具并存时不得领走别人的队首，也不得
/// 把别人的 held 行当成本工具的队头阻塞。`None` = 旧语义（裸 session_id 取队首），
/// 供内部按 `(session_id, agent_type)` 已复核过目标的自动路径与既有测试使用。
#[allow(clippy::too_many_arguments)]
pub(crate) fn flush_one_full_scoped(
    st: &crate::remote::server::RemoteState,
    session_id: &str,
    jump: bool,
    confirm_timeout_override: Option<u64>,
    turn_stop_mode: TurnStopMode,
    auto_relay: bool,
    interrupt_confirmed: bool,
    agent_type: Option<&str>,
) -> DispatchResult {
    let _hold_read = crate::database::DISPATCH_HOLD_BARRIER
        .read()
        .unwrap_or_else(|e| e.into_inner());
    // 1) 取队首：短临界区，临界区内只做 SQL（M4 死锁教训；DeviceStore::with 即锁语义）
    let pending = st.store.with(|conn| match agent_type {
        Some(tool) => inject_queue::next_pending_for_tool_conn(conn, session_id, tool),
        None => inject_queue::next_non_opencode_pending_conn(conn, session_id).unwrap_or_default(),
    });
    // 2) 无待发：无可投递亦非失败（编排裁决：与黄态同形 Deferred，端点按 queued 回执）
    let Some(item) = pending else {
        if auto_relay && agent_type != Some("opencode") {
            if let Ok(Some(existing)) = read_barrier(st, session_id) {
                refresh_relay_barrier_only(st, session_id, &existing.agent_type);
            }
        }
        return DispatchResult {
            outcome: FlushOutcome::Deferred,
            attempted_item_id: None,
            release_warning: None,
            written_stage: None,
        };
    };
    if item.agent_type == "opencode" {
        return dispatch_opencode(st, &item, jump, confirm_timeout_override);
    }
    // F03 repair round 3：双写失败的强制 held 行——自动路径（事件臂/扫表/对账/
    // session-send 直发）一律 Deferred，且**不跳过它去找后继**。显式 jump 走
    // `flush_given_if_visible_confirmed` 不受此门限制；显式撤回/编辑会清标记。
    if is_forced_held_item(st, item.id) {
        log::warn!(
            "强制 held 阻塞自动领取（item={} session={}）——等待用户显式重试/撤回",
            item.id,
            item.session_id
        );
        return DispatchResult {
            outcome: FlushOutcome::Deferred,
            attempted_item_id: Some(item.id),
            release_warning: None,
            written_stage: None,
        };
    }
    // 3+4) 快照复核 + 注入 + 确认：零 DB 锁（session_source 生产实现内部会锁同一把
    //      全局 DB，锁内调用即自锁死锁——见模块头锁纪律）
    let (outcome, reserved_token, release_warning, written_stage) = try_flush_with_warning(
        st,
        &item,
        jump,
        confirm_timeout_override,
        turn_stop_mode,
        auto_relay,
        interrupt_confirmed,
    );
    // 5) 落账：再次短临界区（mark + 审计双通道，锁内只 SQL）。settle 的 Err 与
    //    Failed(e) 同源同因（只在 Failed 分支产生），随 outcome 原样上抛不丢。
    //    F03 repair round 2：Held 的 **持久化失败**必须改判 Failed（行已降级
    //    mark_failed），不得让调用方把「保留失败」当成 unavailable 回执。
    let settle_result = st.store.with(|conn| {
        settle(
            conn,
            st,
            &item,
            jump,
            outcome.clone(),
            reserved_token.as_deref(),
        )
    });
    let attempted_item_id = Some(item.id);
    if let Err(e) = settle_result {
        // **R02 修复轮次 1**：`HeldReserved` 的 settle 错误就是它自己的原因码——
        // 保持原变体（端点据此回 `unavailable{barrier_persist_failed}`），不得
        // 降级成通用 `Failed`（那会让前端提示「可重试」并停止轮询）。
        if matches!(outcome, FlushOutcome::HeldReserved(_)) {
            return DispatchResult {
                outcome,
                attempted_item_id,
                release_warning,
                written_stage,
            };
        }
        // **R01 修复轮 5（Important 4）**：`Failed` 分支的 settle 错误（`QUEUE_FAILED_
        // PERSIST_FAIL`：连失败状态都写不进库）**不能吞**——吞掉后调用方看到的仍是
        // 原来的 `Failed(注入失败原因)`，端点据此回无 itemId 的 `failed{error}`，
        // 前端既不轮询也不知道该拉哪一条，而该行实际仍是 reserved/pending。
        //
        // 统一上抛 settle 的错误：它对三种「写不进库」的形态（Held/Sent/Submitted）
        // 与 Failed 的落库失败是同一件事——行状态没能定案，必须让端点按可地址化的
        // unavailable 回执处置（reason 由错误码前缀区分）。
        return DispatchResult {
            outcome: FlushOutcome::Failed(e),
            attempted_item_id,
            release_warning,
            written_stage,
        };
    }
    DispatchResult {
        outcome,
        attempted_item_id,
        release_warning,
        written_stage,
    }
}

/// 直发尝试（端点用）：与 [`flush_one`] 同内核，额外带出「本次实际尝试的条目 id」。
pub fn flush_one_detailed(
    st: &crate::remote::server::RemoteState,
    session_id: &str,
    jump: bool,
) -> DispatchResult {
    flush_one_full(
        st,
        session_id,
        jump,
        None,
        TurnStopMode::Production,
        false,
        false,
    )
}

/// **C04 / C-6**：工具范围直发尝试（session-send 端点用）。
///
/// 队首只取该工具的行（见 [`flush_one_full_scoped`]）——同 id 不同工具并存时不得
/// 领走别人的队首。其余语义与 [`flush_one_detailed`] 完全一致。
pub fn flush_one_detailed_scoped(
    st: &crate::remote::server::RemoteState,
    session_id: &str,
    jump: bool,
    agent_type: &str,
) -> DispatchResult {
    flush_one_full_scoped(
        st,
        session_id,
        jump,
        None,
        TurnStopMode::Production,
        false,
        false,
        Some(agent_type),
    )
}

/// 指定条目投递内核（session-queue/jump 端点用）：插队语义允许点名队列中（含 held）
/// 的任意条目（裁决 12：用户显式要求即刻送达，不限于队首），故不走 flush_one 的
/// 「取队首」——调用方（端点）已按 (session_id, item_id) 前查归属，并在
/// [`flush_given_if_visible_confirmed`] 内于 in-flight 守卫下复查仍可见 + 清 held。
/// 快照复核 + 注入 + 落账与 [`flush_one`] 同一内核（审计 action=jump 由 [`settle`]
/// 写入），返回语义同 [`flush_one`]。
///
/// [`flush_given_if_visible_confirmed`]: fn@flush_given_if_visible_confirmed
#[cfg(test)]
pub(crate) fn flush_given_with(
    st: &crate::remote::server::RemoteState,
    item: &QueueRow,
    jump: bool,
    turn_stop_mode: TurnStopMode,
    interrupt_confirmed: bool,
) -> FlushOutcome {
    flush_given_detailed(st, item, jump, turn_stop_mode, interrupt_confirmed).outcome
}

/// [`flush_given_with`] 的**带复位警告**形态：jump 端点据此回 `delivered` +
/// 独立 `releaseWarning`（终态不变，不诱导重发）。
pub(crate) fn flush_given_detailed(
    st: &crate::remote::server::RemoteState,
    item: &QueueRow,
    jump: bool,
    turn_stop_mode: TurnStopMode,
    interrupt_confirmed: bool,
) -> DispatchResult {
    let _hold_read = crate::database::DISPATCH_HOLD_BARRIER
        .read()
        .unwrap_or_else(|e| e.into_inner());

    if item.agent_type == "opencode" {
        return dispatch_opencode(st, item, jump, None);
    }
    if !st.store.with(|conn| {
        inject_queue::non_opencode_visible_for_dispatch_conn(conn, item.id)
            .ok()
            .flatten()
            .is_some_and(|row| {
                row.session_id == item.session_id
                    && row.agent_type == item.agent_type
                    && row.device_id == item.device_id
                    && row.content == item.content
            })
    }) {
        return DispatchResult {
            outcome: FlushOutcome::Deferred,
            attempted_item_id: None,
            release_warning: None,
            written_stage: None,
        };
    }
    let (outcome, reserved_token, release_warning, written_stage) = try_flush_with_warning(
        st,
        item,
        jump,
        None,
        turn_stop_mode,
        false,
        interrupt_confirmed,
    );
    // settle 的 Err 与 Failed(e) 同源同因，随 outcome 上抛（见 flush_one_with 同注）；
    // **R02（任何 Err 都上抛，与 `flush_one_full` 同口径）**：settle 错误意味着行状态
    // 没能定案（失败状态都写不进库），端点必须按可地址化 unavailable 处置——旧实现
    // 只对 Held/Sent/Submitted 上抛、把 `Failed(e)` 分支的 settle 错误吞掉，jump
    // 路径因此回原始注入错误、无 itemId、前端不轮询，行永远不出现。
    let settle_result = st.store.with(|conn| {
        settle(
            conn,
            st,
            item,
            jump,
            outcome.clone(),
            reserved_token.as_deref(),
        )
    });
    if let Err(e) = settle_result {
        // R02 修复轮次 1：HeldReserved 的 settle 错误保持原变体（端点按
        // barrier_persist_failed 映射 unavailable）；其余一律 Failed(e)。
        if matches!(outcome, FlushOutcome::HeldReserved(_)) {
            return DispatchResult {
                outcome,
                attempted_item_id: Some(item.id),
                release_warning,
                written_stage,
            };
        }
        return DispatchResult {
            outcome: FlushOutcome::Failed(e),
            attempted_item_id: Some(item.id),
            release_warning,
            written_stage,
        };
    }
    DispatchResult {
        outcome,
        attempted_item_id: Some(item.id),
        release_warning,
        written_stage,
    }
}

/// jump 守卫下的**仍在队列**再校验 + 投递（收尾批 P2 抽函数：session-queue/jump
/// 端点 spawn_blocking 闭包内的「守卫下再校验归属」可测内核）。调用方（端点）
/// 必须**先取到该会话 in-flight 守卫再调本函数**——守卫是闭包第一条语句的义务留在
/// 端点，与 [`flush_one`]/flush 循环事件臂同形。行为：
/// - 复查条目仍在队列（visible：pending **或 held**；端点前查与守卫之间有间隙，
///   flush 循环可能已投递本条并释放守卫——不复查会对已 sent 条目再注入，双投）；
/// - **显式 jump 前先清 held**（用户显式重试语义：解除保留后重走原硬门；自动路径
///   永不调用本函数清 held）；
/// - 仍可见 → [`flush_given_with`]（注入与确认零 DB 锁，锁纪律不破坏）；
/// - 已被消费 → [`FlushOutcome::Deferred`]（端点按 queued/position=0 回执，语义
///   「已不在队列，由投递循环接力」，前端须容忍 0）。
///
/// 兼容测试入口（默认 `interrupt_confirmed=false`）：生产端点用
///   [`flush_given_if_visible_confirmed`] 透传请求体；本壳保留既有单测调用形态。
#[cfg(test)]
pub(crate) fn flush_given_if_pending(
    st: &crate::remote::server::RemoteState,
    item: &QueueRow,
    jump: bool,
) -> FlushOutcome {
    flush_given_if_visible_confirmed(st, item, jump, false)
}

/// [`flush_given_if_pending`] 的完整形态：`interrupt_confirmed` 透传（jump 端点从
/// 请求体取；旧入口保持 false 兼容直发/测试）。
#[cfg(test)]
pub(crate) fn flush_given_if_visible_confirmed(
    st: &crate::remote::server::RemoteState,
    item: &QueueRow,
    jump: bool,
    interrupt_confirmed: bool,
) -> FlushOutcome {
    flush_given_if_visible_confirmed_detailed(st, item, jump, interrupt_confirmed).outcome
}

/// [`flush_given_if_visible_confirmed`] 的**带复位警告**形态（jump 端点消费：
/// 已送达 + 复位失败时仍回 delivered，并附独立 `releaseWarning`）。
pub(crate) fn flush_given_if_visible_confirmed_detailed(
    st: &crate::remote::server::RemoteState,
    item: &QueueRow,
    jump: bool,
    interrupt_confirmed: bool,
) -> DispatchResult {
    // F03 repair round 2：显式 jump 入口**不清 held**——held 必须保持到真正认领/
    // 注入成功（`mark_sent_conn` 原子清 held）之前。这样 Suspended/Deferred/无头/
    // 未确认/进程退出等所有未发送早退都不会留下可被自动领取的 pending 行。
    let still_visible = st.store.with(|c| {
        inject_queue::visible_for_session_conn(c, &item.session_id)
            .iter()
            .any(|i| i.id == item.id)
    });
    if !still_visible {
        return DispatchResult {
            outcome: FlushOutcome::Deferred,
            attempted_item_id: Some(item.id),
            release_warning: None,
            written_stage: None,
        };
    }
    // F03 repair round 4/5：**可能已发送**（正文已注入但 mark_sent 落账失败）的行，
    // 普通显式 jump 重试必须被挡住（零正文）——只允许编辑/撤回或人工核对后新建。
    //
    // **R01：守卫以 DB 为权威（跨重启仍然生效）**。三条证据任一成立即挡：
    // 1. `recovery_reason == sent_persist_failed`（磁盘：重启后仍在）；
    // 2. `held_reason == sent_persist_failed`（旧版把原因写进 held 的历史行）；
    // 3. 进程内 forced-held == sent_persist_failed（recovery 写也失败时的兜底）。
    //
    // 调用方传入的 `item` 可能是入口前查的旧快照（本进程刚写完 recovery 时它还是
    // 旧值），因此还要按 id 现读一次 DB 行——只信内存会在重启前后出现两种行为，
    // 而 R01 的验收正是「重启后仍然挡」。
    if jump {
        let forced_reason = forced_held_reason(st, item.id);
        let fresh = st.store.with(|c| inject_queue::get_conn(c, item.id));
        let fresh_held = fresh.as_ref().and_then(|r| r.held_reason.clone());
        let fresh_recovery = fresh.as_ref().and_then(|r| r.recovery_reason.clone());
        let fresh_reserved = fresh.as_ref().and_then(|r| r.dispatch_reserved_at);
        let sent_persist_failed = forced_reason.as_deref() == Some(HELD_REASON_SENT_PERSIST_FAILED)
            || fresh_recovery.is_some()
            || fresh_held.as_deref() == Some(HELD_REASON_SENT_PERSIST_FAILED)
            || item.held_reason.as_deref() == Some(HELD_REASON_SENT_PERSIST_FAILED);
        if sent_persist_failed {
            log::warn!(
                "拒绝普通插队重试：item={} session={} 可能已发送但落账失败，需人工核对终端",
                item.id,
                item.session_id
            );
            return DispatchResult {
                outcome: FlushOutcome::Held(HELD_REASON_SENT_PERSIST_FAILED.to_string()),
                attempted_item_id: Some(item.id),
                release_warning: None,
                written_stage: None,
            };
        }
        // R01：reserved 行 = 另一次派发正在进行 / 上次派发在落账前崩溃。普通 jump
        // 让位（不占位、零正文）：再写一次就是重复注入；用户可撤回/编辑后新建。
        if fresh_reserved.is_some() {
            log::warn!(
                "普通插队遇到派发占位行：item={} session={} —— 让位（零正文），请等占位结算或撤回/编辑",
                item.id,
                item.session_id
            );
            return DispatchResult {
                outcome: FlushOutcome::Held(RESERVED_REASON_DISPATCH_RESERVED.to_string()),
                attempted_item_id: Some(item.id),
                release_warning: None,
                written_stage: None,
            };
        }
    }
    flush_given_detailed(
        st,
        item,
        jump,
        TurnStopMode::Production,
        interrupt_confirmed,
    )
}

/// 启动对账补投内核（P2-5，[`spawn_flush_loop`] 启动时与周期兜底共用）：取 distinct
/// pending 会话列表（短临界区只 SQL，口径同源 [`inject_queue::pending_session_targets_conn`]）
/// → 逐会话取 in-flight 守卫（与 flush 循环事件臂/端点直发/插队互斥，防双投）→
/// [`flush_one_auto`] 常规路径补投。调用方保证运行于 spawn_blocking（flush_one 内的
/// session_source 是同步阻塞调用）。结果处置与 flush 循环事件臂同口径：
/// Sent 静默 / Failed(e) log::warn / 其余（Submitted 已投递未确认已落账、
/// Deferred/Suspended 不消费不落账）静默。
///
/// **D24（T13-T）**：本内核同时是「启动对账」与「60s 扫表」的执行体，一律走自动
/// 接力闸门——同一自然终态已派发过一条时 Deferred，不会因重启对账/周期扫表把后继
/// 提前派出。
///
/// 三条互不替代的证据路径（R02 修复轮次 4：DB 单一权威，无内存闸门）：
/// 1. **DB 就是记忆**：屏障行跨进程存活，`boot_id` 区分进程代际。重启后第一次
///    claim / 事件过滤直接读它——不需要任何「启动恢复」步骤：只要屏障仍在
///    `awaiting_turn_start`，本轮就 Deferred。
/// 2. **证据缺失（安全停滞）**：屏障 `awaiting_turn_start` 且还没观测到该条回合起跑
///    （事件通道 Lagged / watcher 未发布）→ 一直不派后继。这是「无证据不猜」，不是
///    丢记忆；解除靠真实跃迁事件或用户显式动作（send/jump/retract）。
/// 3. **显式处置**：用户 send/jump 不受屏障门限制但会覆盖屏障指向新条目；retract 在
///    同一事务里删行 + 删屏障（屏障消失 → 下一次 claim 命中「无屏障行」分支）。
///
/// 守卫生命周期核对（Critical 1 同审）：守卫在本函数体内、与 [`flush_one`] 同栈同
/// 生命周期——本函数整体跑在调用方的 spawn_blocking 阻塞段里（abort 只取消调用方
/// future 不打阻塞段），不存在循环事件臂「future 先 drop 释放守卫、阻塞段仍在跑」
/// 的窗口，无需再入更内层闭包。
pub(crate) fn reconcile_once(state: &std::sync::Arc<crate::remote::server::RemoteState>) {
    // **C04 / C-6**：对账按 (工具, 会话) 目标补投——只取裸 id 会让同 id 另一工具
    // 的队首被当成待投对象，或让本工具的队首被别人的 held 行阻塞。
    let sessions = state
        .store
        .with(crate::database::dao::inject_queue::pending_session_targets_conn);
    for (sid, agent_type) in sessions {
        // 该会话已有投递进行中 → 跳过（进行中的那次已覆盖；残留由下轮兜底再收）
        let Some(_guard) = try_acquire_inflight(&sid) else {
            continue;
        };
        match flush_one_auto_scoped(state, &sid, &agent_type) {
            FlushOutcome::Sent => {}
            FlushOutcome::Failed(e) => log::warn!("对账补投失败（会话 {sid}）: {e}"),
            // Submitted（D7/T3）：已投递未确认，settle 已按 unconfirmed 落账——
            // 非失败静默；Deferred/Suspended：不消费不落账——静默；
            FlushOutcome::Submitted { .. } | FlushOutcome::Deferred | FlushOutcome::Suspended => {}
            // F03 Held 仅显式插队路径产出；自动对账穷尽性防御臂——不消费不重试
            FlushOutcome::Held(reason) => {
                log::debug!("对账保留待发（会话 {sid}，原因 {reason}）")
            }
            // R02 修复轮次 1：正文已写入但屏障提交失败（行保留占位）——对账侧
            // 已由 settle 置进程内强制 held，下一轮自然不会领取；只记 warn 便于排查
            FlushOutcome::HeldReserved(reason) => {
                log::warn!("对账：屏障提交失败，行保留占位（会话 {sid}，原因 {reason}）")
            }
        }
    }
}

/// 周期兜底门控（P2-5 + 灰2）：先 `store.with` 纯 SQL 计数（零文件零解析零注入），
/// 0 直接跳过——守宪法会话扫描预算契约（周期扫描不得无门控展开）；有 pending
/// 会话才进入 [`reconcile_once`] 逐会话补投（覆盖跃迁事件丢失/事件臂 Lagged 的残留）。
pub(crate) fn sweep_if_pending(state: &std::sync::Arc<crate::remote::server::RemoteState>) {
    let pending_sessions = state
        .store
        .with(crate::database::dao::inject_queue::count_pending_sessions_conn);
    if pending_sessions == 0 {
        return;
    }
    reconcile_once(state);
}

#[derive(Default)]
struct DispatchState {
    counts: std::collections::HashMap<u64, usize>,
    /// 已停止接纳的监听代水位：`generation <= closed_through` 的新派发必须在
    /// 提交给 spawn_blocking 之前拒绝，避免 stop 看到 0 后旧闭包又开始注入。
    closed_through: u64,
}

/// 旧队列真实阻塞派发的退出凭据：按监听 token 统计已登记、可能已进入
/// `spawn_blocking` 的投递。登记发生在提交之前；退出凭据由闭包 Drop 释放。
static DISPATCH_INFLIGHT: once_cell::sync::Lazy<std::sync::Mutex<DispatchState>> =
    once_cell::sync::Lazy::new(|| std::sync::Mutex::new(DispatchState::default()));
static DISPATCH_IDLE: tokio::sync::Notify = tokio::sync::Notify::const_new();

pub(crate) struct DispatchExitGuard(u64);

impl DispatchExitGuard {
    /// 提交前登记。返回 None = 该代已进入停服，不得开始新派发。
    pub(crate) fn enter(generation: u64) -> Option<Self> {
        let mut state = DISPATCH_INFLIGHT.lock().unwrap_or_else(|e| e.into_inner());
        if generation != 0 && generation <= state.closed_through {
            return None;
        }
        *state.counts.entry(generation).or_insert(0) += 1;
        Some(Self(generation))
    }
}

/// 停服标记（与 enter 同一临界区线性化）：此后该代不再接纳新派发。
/// 仅 Windows 停服排空路径调用（Linux 无监听代令牌，也不等真实阻塞派发）。
#[cfg(windows)]
pub(crate) fn close_dispatch_generation(generation: u64) {
    if generation == 0 {
        return;
    }
    let mut state = DISPATCH_INFLIGHT.lock().unwrap_or_else(|e| e.into_inner());
    state.closed_through = state.closed_through.max(generation);
}

impl Drop for DispatchExitGuard {
    fn drop(&mut self) {
        let mut state = DISPATCH_INFLIGHT.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = state.counts.get_mut(&self.0) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                state.counts.remove(&self.0);
                drop(state);
                DISPATCH_IDLE.notify_waiters();
                DISPATCH_IDLE.notify_one();
            }
        }
    }
}

/// 停服等待：指定监听代的真实阻塞派发退出。`generation == 0` 时等待全部。
/// 超时返回错误且**不取消**任何在途派发；调用方保留 DrainWork 并重试。
/// 仅 Windows DrainWork 调用；Linux 停服不持有监听代令牌。
#[cfg(windows)]
pub(crate) async fn wait_dispatches_idle(
    generation: u64,
    wait: std::time::Duration,
) -> Result<(), String> {
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        let pending = {
            let state = DISPATCH_INFLIGHT.lock().unwrap_or_else(|e| e.into_inner());
            if generation == 0 {
                state.counts.values().sum::<usize>()
            } else {
                state.counts.get(&generation).copied().unwrap_or(0)
            }
        };
        if pending == 0 {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err("INJECT_QUEUE_DISPATCH_DRAIN_TIMEOUT".into());
        }
        let notified = DISPATCH_IDLE.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        // enable 后重新检查，避免计数在检查与等待之间归零造成丢唤醒。
        let still = {
            let state = DISPATCH_INFLIGHT.lock().unwrap_or_else(|e| e.into_inner());
            if generation == 0 {
                state.counts.values().sum::<usize>()
            } else {
                state.counts.get(&generation).copied().unwrap_or(0)
            }
        };
        if still == 0 {
            return Ok(());
        }
        let _ = tokio::time::timeout_at(deadline, notified).await;
        if tokio::time::Instant::now() >= deadline {
            return Err("INJECT_QUEUE_DISPATCH_DRAIN_TIMEOUT".into());
        }
    }
}

/// 旧队列真实派发的退出凭据组（按监听 token 计）。flush 循环启动时由生产装配
/// 传入本代 token；测试/旧入口传 0。
static FLUSH_DISPATCH_GENERATION: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

pub(crate) fn dispatch_generation() -> u64 {
    FLUSH_DISPATCH_GENERATION.load(std::sync::atomic::Ordering::SeqCst)
}

/// 启动本代旧队列循环（生产入口）；保留 `spawn_flush_loop` 作为测试/旧入口包装。
pub fn spawn_flush_loop_for_listener(
    state: std::sync::Arc<crate::remote::server::RemoteState>,
    listener_token: u64,
) {
    FLUSH_DISPATCH_GENERATION.store(listener_token, std::sync::atomic::Ordering::SeqCst);
    spawn_flush_loop(state);
}

/// per-session in-flight 守卫（Task 6 评审追记 3）：同一会话并发 flush_one 会双投
/// （Task 5 评审 TOCTOU——快照复核与注入不持 DB 锁，两个并发调用可同时通过复核，
/// 对同一队列头各注入一次）。进程级单例，flush 循环与端点直发/插队共用；
/// 不引新依赖，用 `Mutex<HashSet>`。try 语义：已 in-flight → `None`（调用方跳过本次，
/// 进行中的那次投递已覆盖该会话）。守卫 Drop 自释放：flush_one 中途 panic 也不永久占位。
/// 锁自愈取锁（P3 统一）：临界区 panic 毒化不扩散，后续取锁者照常工作
static INFLIGHT: once_cell::sync::Lazy<std::sync::Mutex<std::collections::HashSet<String>>> =
    once_cell::sync::Lazy::new(|| std::sync::Mutex::new(std::collections::HashSet::new()));

/// in-flight 占位句柄（RAII）：Drop 时释放会话占位
pub(crate) struct InflightGuard(String);

impl Drop for InflightGuard {
    fn drop(&mut self) {
        INFLIGHT
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
    }
}

/// 尝试占用会话的 in-flight 名额：空闲 → `Some(守卫)`；已有投递进行中 → `None`
pub(crate) fn try_acquire_inflight(session_id: &str) -> Option<InflightGuard> {
    let mut set = INFLIGHT.lock().unwrap_or_else(|e| e.into_inner());
    let acquired = !set.contains(session_id);
    if acquired {
        set.insert(session_id.to_string());
    }
    #[cfg(test)]
    if let Some(callback) = INFLIGHT_OBSERVER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
    {
        callback(session_id.to_string(), acquired);
    }
    if acquired {
        Some(InflightGuard(session_id.to_string()))
    } else {
        None
    }
}

/// 测试专用：观察同一会话的 INFLIGHT 取锁尝试（acquired=false = busy 让位）。
/// 进程级 Mutex（端点跑在 tokio worker 线程，thread_local 观察不到）。
#[cfg(test)]
type InflightObserver = Box<dyn Fn(String, bool) + Send>;
#[cfg(test)]
static INFLIGHT_OBSERVER: std::sync::Mutex<Option<InflightObserver>> = std::sync::Mutex::new(None);

/// 安装/清除 INFLIGHT 观察器（测试串行执行，避免串台）。
#[cfg(test)]
pub(crate) fn observe_inflight_attempts<F: Fn(String, bool) + Send + 'static>(callback: Option<F>) {
    *INFLIGHT_OBSERVER.lock().unwrap_or_else(|e| e.into_inner()) =
        callback.map(|f| Box::new(f) as InflightObserver);
}

/// 幂等护栏（对齐 watcher::LOOP_HANDLE 模式）：serve() 可重入（开关切换/热重启），
/// 循环存活期间重复调用不重复 spawn（否则每次重启净增一个循环任务，且远程关闭后
/// 残留循环仍在投递）；旧句柄已结束（异常退出）取走重建，自愈。
static FLUSH_LOOP_HANDLE: once_cell::sync::Lazy<
    std::sync::Mutex<Option<tauri::async_runtime::JoinHandle<()>>>,
> = once_cell::sync::Lazy::new(|| std::sync::Mutex::new(None));

/// 循环句柄存活判定（纯函数，对齐 remote/watcher 同名先例）
fn flush_loop_handle_is_live(h: &Option<tauri::async_runtime::JoinHandle<()>>) -> bool {
    h.as_ref()
        .map(|jh| !jh.inner().is_finished())
        .unwrap_or(false)
}

/// 测试专用串行锁（仅 cfg(test)；评审 Important 4 裁决：独占资源方案，替代重试启发式）：
/// `stop_freezes_flush_loop` 与 remote::mod 两个真实调 [`abort_flush_loop`] 的
/// stop_server_core 内核测试**全程持锁**——FLUSH_LOOP_HANDLE 是进程级单例槽，三测并行
/// 时互相清槽/验槽会假红，持本锁强制串行（确定性）。锁序：TEST_LOCK 先取，锁内才可能
/// 触 FLUSH_LOOP_HANDLE（无反向获取者，无锁序环）。
#[cfg(test)]
pub(crate) static LOOP_HANDLE_TEST_LOCK: once_cell::sync::Lazy<std::sync::Mutex<()>> =
    once_cell::sync::Lazy::new(|| std::sync::Mutex::new(()));

/// 冻结队列（裁决 19：停止远程 = 投递循环随服务同停）：取 FLUSH_LOOP_HANDLE 锁 →
/// take → Some(h) 则 `h.abort()`。槽清空即幂等——重复调用 take 得 None，天然无害；
/// 自取自己的锁，与 SERVER_HANDLE 不嵌套（两把锁不嵌套纪律保持）。
///
/// 停服真实语义（评审 Important 2 归因纠正）：①abort 只取消循环 future，**不再发起新
/// 投递**（冻结）——在途投递是 spawn_blocking 阻塞段，不受 abort 影响，detached 跑完
/// 并正常 settle 落账（账面自洽，不存在停服硬停造成的「已注入未落账」）；②守卫在投递
/// 闭包内（Critical 1）随投递全程占位，停服→热重启后的新循环/对账经 INFLIGHT 互斥让位，
/// 无双投；③启动对账（[`reconcile_once`]，P2-5）真正兜底的窗口是「进程崩溃/强杀发生在
/// 注入成功后、落账前」（重启后 at-least-once 重投）与 stop→start 间隙丢失的跃迁事件。
pub(crate) fn abort_flush_loop() {
    let mut slot = FLUSH_LOOP_HANDLE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(h) = slot.take() {
        h.abort();
    }
}

/// flush 循环事件臂的批收集内核（**决策层**，生产循环与测试共用）：处理首条事件 +
/// 排空通道里已就绪的积压（`next`，生产 = `try_recv`），返回本拍应尝试自动接力的
/// 会话列表（按会话去重，保留首次出现序）。两条规则：
/// - **运行中事件** = 「派发条开启的回合已起跑」的**唯一**证据来源 → 仅当事件扫描
///   纪元晚于该会话最近一次派发提交边界才推进闸门（F01；注入完成前启动的扫描派生
///   的积压事件不推进）；
/// - **可输入事件** = 自然终态**候选** → 同样只接受派发提交之后启动的扫描产生的事件
///   （纪元更大；旧事件不得借已推进的闸门再派后继），按会话去重入批；同一会话若
///   随后出现更新的运行中事件则撤下候选（以最新观测为准）。
///
/// **R03：本函数只做候选收集，不做终态裁决**——`to=waiting` 也会入批（它可能伴随
/// 一次真实完成后的状态回落），但投递前必须过 [`natural_terminal_evidence`]：
/// 快照仍是 `Waiting` 就 `Deferred`，零出站。终态判据只留一个决策点，避免「事件
/// 里放行、快照里再拦」的双口径漂移。
fn collect_event_batch(
    st: &crate::remote::server::RemoteState,
    first: TransitionEvent,
    next: &mut impl FnMut() -> Option<TransitionEvent>,
) -> Vec<(String, String)> {
    // (session_id, agent_type, 最近一条可输入事件的扫描纪元)：
    // **C04 / C-6**：作用域键 = (工具, 会话)——同 id 不同工具的会话各自独立排队与
    // 派发，事件批不得按裸 id 去重（否则一个工具的事件会唤醒另一个工具的队首）。
    let mut batch: Vec<(String, String, u64)> = Vec::new();
    let mut consider = |ev: TransitionEvent| {
        if is_running_str(&ev.to) {
            let after = event_is_after_dispatch(st, &ev.session_id, &ev.agent_type, ev.scan_epoch);
            if ev.scan_epoch == 0 || !after {
                return;
            }
            // 事件只负责唤醒；真正的 turn 绑定与是否派发统一在 flush_one_auto
            // 重新读取 fresh snapshot 后评估，绝不在这里按 PID 推进屏障。
            let barrier_pid = read_barrier(st, &ev.session_id)
                .ok()
                .flatten()
                .map(|barrier| barrier.target_pid)
                .unwrap_or(0);
            if running_event_reject_reason(ev.source_pid, barrier_pid).is_some() {
                return;
            }
            match batch
                .iter_mut()
                .find(|(sid, agent, _)| sid == &ev.session_id && agent == &ev.agent_type)
            {
                Some(slot) => slot.2 = ev.scan_epoch,
                None => batch.push((ev.session_id.clone(), ev.agent_type.clone(), ev.scan_epoch)),
            }
            return;
        }
        if !is_input_ready_str(&ev.to) {
            return;
        }
        // F01：旧可输入事件（纪元 ≤ 派发提交边界）不是新回合的自然终态，不得入批
        if !event_is_after_dispatch(st, &ev.session_id, &ev.agent_type, ev.scan_epoch) {
            log::debug!(
                "D24 自动接力：忽略派发提交前启动的扫描产生的可输入事件（会话 {}，scan_epoch={}）",
                ev.session_id,
                ev.scan_epoch
            );
            return;
        }
        match batch
            .iter_mut()
            .find(|(sid, agent, _)| sid == &ev.session_id && agent == &ev.agent_type)
        {
            Some(slot) => slot.2 = ev.scan_epoch,
            None => batch.push((ev.session_id.clone(), ev.agent_type.clone(), ev.scan_epoch)),
        }
    };
    consider(first);
    while let Some(more) = next() {
        consider(more);
    }
    batch
        .into_iter()
        .map(|(sid, agent, _)| (sid, agent))
        .collect()
}

/// flush 循环事件臂的投递内核（**执行层**，生产循环与测试共用）：逐会话取 in-flight
/// 守卫 → [`flush_one_auto`]（自动接力闸门入口）。**守卫在阻塞闭包内、与投递同生命
/// 周期**（Critical 1 修订）：abort 循环只 drop future，detached 阻塞段仍全程占位，
/// 热重启后的新循环/对账取不到名额即让位（停服→热重启无双投）。结果按 P1-4 五态
/// 记日志（Sent 高频成功只 debug；Submitted 非失败 debug；Failed warn；其余静默）。
async fn consume_event_batch(
    generation: u64,
    state: std::sync::Arc<crate::remote::server::RemoteState>,
    first: TransitionEvent,
    mut next: impl FnMut() -> Option<TransitionEvent>,
) {
    let batch = collect_event_batch(&state, first, &mut next);
    for (sid, agent_type) in batch {
        let st = state.clone();
        let sid_blocking = sid.clone();
        // **C04 / C-6**：事件批按 (工具, 会话) 结算——自动接力也只领该工具的队首。
        let agent_blocking = agent_type.clone();
        let Some(exit) = DispatchExitGuard::enter(generation) else {
            continue;
        };
        match tokio::task::spawn_blocking(move || {
            let _exit = exit;
            let Some(_guard) = try_acquire_inflight(&sid_blocking) else {
                // 该会话已有投递进行中（含停服后 detached 的旧投递）→ 让位：进行中
                // 的那次已覆盖本会话，队首若仍有残留，下一跃迁/周期兜底自会再触发
                return FlushOutcome::Deferred;
            };
            // D24：自动接力闸门入口（同一自然终态只派一条；F01：旧事件不推进闸门）
            flush_one_auto_scoped(&st, &sid_blocking, &agent_blocking)
        })
        .await
        {
            Ok(FlushOutcome::Sent) => log::debug!("flush 已投递（会话 {sid}）"),
            Ok(FlushOutcome::Submitted { .. }) => log::debug!(
                "flush 已投递未确认（会话 {sid}，消息在 TUI 内部队列，agent 空闲后处理）"
            ),
            Ok(FlushOutcome::Failed(e)) => {
                log::warn!("flush 投递失败（会话 {sid}）: {e}")
            }
            Ok(FlushOutcome::Deferred | FlushOutcome::Suspended) => {}
            // F03 Held 只由显式插队产出；自动事件臂穷尽性防御臂（不消费不重试）
            Ok(FlushOutcome::Held(reason)) => {
                log::debug!("flush 保留待发（会话 {sid}，原因 {reason}）")
            }
            // R02 修复轮次 1：屏障提交失败（正文已写入、占位保留）
            Ok(FlushOutcome::HeldReserved(reason)) => {
                log::warn!("flush 屏障提交失败，行保留占位（会话 {sid}，原因 {reason}）")
            }
            // 追记 4：JoinError（任务 panic/取消）不再静默吞掉
            Err(e) => log::warn!("flush 任务异常（会话 {sid}）: {e}"),
        }
    }
}

/// flush 循环（`tokio::select!` 双臂，M9R Task 6 队列生命周期）：
/// - **事件臂**：订阅跃迁事件 → to 为可输入态的会话 → 单次投递内核（**D24 自动
///   接力入口** [`flush_one_auto`]，受逐回合派发闸门约束；to 为运行中三态时只记
///   「回合已起跑」证据，不投递）；
/// - **周期臂**（灰2）：60s 一跳 `sweep_if_pending`（纯 SQL 计数门控，0 直接跳过——
///   守宪法扫描预算），兜底跃迁事件丢失 / 事件臂 Lagged 丢最旧后的残留 pending
///   （同样走自动接力闸门：同一自然终态不会因扫表重复派发）；
/// - **启动对账**（P2-5）：订阅建立后、进入 loop 前立即 `reconcile_once` 一次——
///   主场景是进程重启后的遗留 pending 补投（兜底窗口 = 进程崩溃/强杀发生在「注入成功
///   后、落账前」→ 重启后 at-least-once 重投；裁决 19 停服冻结期堆积与 stop→start
///   间隙丢失的跃迁事件同由本扫 + 周期臂兜底）；subscribe 在 spawn 前已完成，期间
///   发布的跃迁事件由通道缓冲，无丢失。
///
/// spawn 用 tauri::async_runtime（与 watcher 同裁决：任意线程可用）；DB/注入走
/// spawn_blocking。错误只记日志不 panic（下一跃迁/下轮兜底自会重试队首）。
///
/// Task 6 评审追记落地（事件臂，全数保留）：
/// 1. **Lagged 自愈**：Lagged（消费落后超通道容量，丢最旧事件）只 warn 并继续，
///    Closed（无发布者，进程收尾）才退出；
/// 2. **burst 抑制**：recv 后 `try_recv` 排空积压，按 session_id 去重，每会话每批至多
///    一次 flush_one（避免逐事件排队放大投递；快照在 flush_one 内现取，去重后单次即最新态）；
/// 3. **并发双投防护**：投递前取 in-flight 守卫（守卫在阻塞闭包内、与投递同生命周期
///    ——Critical 1 修订，见闭包内注释），同会话并发触发只投一次；
/// 4. JoinError 至少 log::warn（原 `let _ =` 把任务 panic/取消吞得不可见）。
/// 5. **幂等**：FLUSH_LOOP_HANDLE 护栏（见上），serve() 重入不重复 spawn；停服经
///    [`abort_flush_loop`] 清槽（裁决 19 冻结队列，重开续跑）。
pub fn spawn_flush_loop(state: std::sync::Arc<crate::remote::server::RemoteState>) {
    use tokio::sync::broadcast::error::RecvError;
    let generation = dispatch_generation();
    let mut handle_slot = FLUSH_LOOP_HANDLE.lock().unwrap_or_else(|e| e.into_inner());
    if flush_loop_handle_is_live(&handle_slot) {
        return; // 存活期间幂等：不重复 spawn
    }
    let mut rx = state.watcher_tx.subscribe();
    let spawned = tauri::async_runtime::spawn(async move {
        // P2-5 启动对账：进 loop 前补投一次遗留 pending（此时通道已在缓冲订阅后事件，
        // 与事件臂共守 in-flight 守卫，互斥不双投）
        {
            let st = state.clone();
            let Some(exit) = DispatchExitGuard::enter(generation) else {
                return;
            };
            if let Err(e) = tokio::task::spawn_blocking(move || {
                let _exit = exit;
                reconcile_once(&st)
            })
            .await
            {
                log::warn!("flush 循环启动对账任务异常: {e}");
            }
        }
        // 灰2 周期兜底：interval 首跳即完成（tokio 语义）＝启动后即刻多一次与启动对账
        // 同口径的空转计数门（纯 SQL，零成本幂等）；此后每 60s 一跳
        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(60));
        loop {
            tokio::select! {
                ev = rx.recv() => {
                    match ev {
                        Err(RecvError::Closed) => break,
                        Err(RecvError::Lagged(n)) => {
                            // 追记 1：Lagged 只丢最旧事件（宁缺不堵生产端），warn 后继续消费
                            log::warn!("flush 循环落后，丢弃 {n} 条跃迁事件（继续消费）");
                            continue;
                        }
                        Ok(ev) => {
                            // 追记 2 + F01：批收集（运行事件推进闸门 / 可输入事件按
                            // 会话去重入批，均只认「派发之后」的证据）与逐会话投递
                            // 收敛在 consume_event_batch——生产循环与回归测试同一函数
                            consume_event_batch(generation, state.clone(), ev, || match rx.try_recv() {
                                Ok(more) => Some(more),
                                Err(tokio::sync::broadcast::error::TryRecvError::Lagged(n)) => {
                                    log::warn!(
                                        "flush 循环排空滞后，丢弃 {n} 条跃迁事件（继续消费）"
                                    );
                                    None
                                }
                                Err(_) => None,
                            })
                            .await;
                        }
                    }
                }
                // 灰2：周期兜底臂——计数门在 sweep_if_pending 内（纯 SQL，0 跳过）。
                // 披露（评审 Minor）：本串行结构自身是 Lag 生产源——长投递（含对账）期间
                // rx 不被轮询，通道容量 64 可溢出丢最旧，sweep 即为其兜底；interval 默认
                // Burst 行为，停机/阻塞期间的错失 tick 补拍亦经计数门，无害
                _ = ticker.tick() => {
                    let st = state.clone();
                    let Some(exit) = DispatchExitGuard::enter(generation) else {
                        continue;
                    };
                    if let Err(e) =
                        tokio::task::spawn_blocking(move || {
                            let _exit = exit;
                            sweep_if_pending(&st)
                        })
                        .await
                    {
                        log::warn!("flush 周期兜底任务异常: {e}");
                    }
                }
            }
        }
    });
    // 句柄落槽（存活期间后续调用幂等返回）
    *handle_slot = Some(spawned);
}

/// item_id 指实际尝试的条目，无待发/让位时为 None。端点回执必须据此区分「B 触发 A」与「B 自己投递」。
#[derive(Clone, Debug)]
pub(crate) struct FlushReport {
    pub outcome: FlushOutcome,
    pub item_id: Option<i64>,
}

impl From<DispatchResult> for FlushReport {
    fn from(result: DispatchResult) -> Self {
        Self {
            outcome: result.outcome,
            item_id: result.attempted_item_id,
        }
    }
}

#[cfg(test)]
pub(crate) fn flush_one_reporting_production_for_tool(
    st: &crate::remote::server::RemoteState,
    session_id: &str,
    agent_type: &str,
    jump: bool,
) -> FlushReport {
    flush_one_detailed_scoped(st, session_id, jump, agent_type).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::dao::inject_relay_barrier as barrier;
    use crate::database::dao::write_audit;
    use crate::inject::engine::Injector;
    use crate::session::{AgentType, ProcessForm, Session};

    // ==== 纯核：状态分类（Step 1 契约测试） ====

    /// **R01 修复轮 6（Minor 3）绑定守卫**：生产端错误消息必须以共享码常量开头。
    ///
    /// 为什么需要这条：`scripts/check-error-codes.mjs` 按**字面量前缀**登记错误码
    /// （`CODE: 正文`），所以生产串只能写成字面量（构造点在 `msg_*` 里）。若有人把
    /// 构造点的码文本改掉、或把端点匹配的常量改掉，两边就会**静默漂移**——端点
    /// 匹配不到，回执退化成无 itemId 的普通 failed（这正是 R01 要消灭的形态）。
    /// 本用例把「消息前缀 == 端点匹配常量 + 冒号空格」钉死。
    #[test]
    fn persist_error_messages_stay_prefixed_with_shared_codes() {
        assert_eq!(
            msg_held_persist_fail("x"),
            format!("{}: 保留失败：x", ERR_QUEUE_HELD_PERSIST_FAIL)
        );
        assert_eq!(
            msg_held_persist_keep_visible("x", "r"),
            format!(
                "{}: 保留写入失败（x，reason=r）——该条仍在队列且不会被自动发送，请人工核对后撤回或编辑",
                ERR_QUEUE_HELD_PERSIST_FAIL
            )
        );
        assert_eq!(
            msg_held_persist_double_write("a", "b"),
            format!(
                "{}: held 与 failed 双写失败（held: a; failed: b）",
                ERR_QUEUE_HELD_PERSIST_FAIL
            )
        );
        assert_eq!(
            msg_failed_persist_fail("x"),
            format!("{}: 失败状态写入失败：x", ERR_QUEUE_FAILED_PERSIST_FAIL)
        );
        assert_eq!(
            msg_sent_persist_no_token(7),
            format!(
                "{}: 本次未持有派发占位（item=7），拒绝落 sent_at（请人工核对终端）",
                ERR_QUEUE_SENT_PERSIST_FAIL
            )
        );
        assert_eq!(
            msg_sent_persist_fail("x"),
            format!(
                "{}: 已注入但状态落账失败（请人工核对终端）：x",
                ERR_QUEUE_SENT_PERSIST_FAIL
            )
        );
    }

    #[test]
    fn status_classes() {
        use crate::session::model::SessionStatus::*;
        for s in [Processing, Thinking, Compacting] {
            assert!(is_running(&s));
            assert!(!is_input_ready(&s));
        }
        for s in [Waiting, Idle, Finished] {
            assert!(!is_running(&s));
            assert!(is_input_ready(&s));
        }
    }

    /// wire 状态名解析（is_input_ready_str）：与快照 status 同一 serde 单源形态
    /// （watcher::status_wire 产出的就是这套小写串）；未知串保守判否
    #[test]
    fn wire_status_gates_input_ready() {
        for s in ["waiting", "idle", "finished"] {
            assert!(is_input_ready_str(s), "{s} 应判可输入");
        }
        for s in ["processing", "thinking", "compacting"] {
            assert!(!is_input_ready_str(s), "{s} 运行中不应触发 flush");
        }
        assert_eq!(status_from_wire("bogus"), None, "未知 wire 串解析为 None");
        assert!(!is_input_ready_str("bogus"), "未知串保守不触发 flush");
    }

    // ==== 拆分内核驱动（Fake session_source + FakeInjector + 内存 DB，零接触真实 ~/.tuvis） ====

    /// 按键成功后的回调（F03：Esc 生效后模拟会话状态/pid 变化；类型别名收敛
    /// clippy::type_complexity）
    type KeyHook = std::sync::Arc<dyn Fn(&str) + Send + Sync>;

    /// 注入器假体：记录 locate_and_inject 调用（pid, text）与**按键调用**（T9 序
    /// 判定用）；fail=Some 时注入恒 Err；key_fail=Some 时按键恒 Err；
    /// key_fail_on=Some(key) 时只有该键失败（codex Tab 成功 / Esc 失败的半步用例）；
    /// inject_hook 在正文写入返回前调用（模拟「注入过程中新扫描启动」的竞态）；
    /// key_hook 在按键写入成功后调用（F03：模拟 Esc 生效后会话状态/pid 变化）
    struct FakeInjector {
        calls: std::sync::Mutex<Vec<(u32, String)>>,
        /// 按键调用序（T9 断言「Esc 先于正文」——两者共用同一日志序）
        ops: std::sync::Mutex<Vec<String>>,
        fail: Option<&'static str>,
        key_fail: Option<&'static str>,
        key_fail_on: Option<&'static str>,
        /// F01 竞态缝：注入写入成功返回前执行（例如推进 scan_bus 纪元，模拟
        /// 「扫描在注入完成前启动、读到旧状态」）
        inject_hook: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
        /// F03 目标变化缝：按键**写入成功后**执行（Esc 生效 → 改会话状态/pid，
        /// 模拟真实终端在等停窗口内发生的目标变化）
        key_hook: Option<KeyHook>,
        /// 写入成功但控制台复位失败的注入缝（第八轮复审 Important 1）：模拟
        /// Windows「已写入 + 复位失败」，验证队列仍保留提交屏障与防重语义。
        release_fault: Option<u32>,
        /// 仅**正文/草稿**路径的复位故障（第十轮复审 Important 4：分步故障，
        /// 不让每步同一码而无法证明来源）。
        release_fault_text: Option<u32>,
        /// 仅**指定键**路径的复位故障（`None` = 所有键）。
        release_fault_key: Option<(&'static str, u32)>,
    }

    impl FakeInjector {
        fn ok() -> std::sync::Arc<Self> {
            std::sync::Arc::new(Self {
                calls: std::sync::Mutex::new(Vec::new()),
                ops: std::sync::Mutex::new(Vec::new()),
                fail: None,
                key_fail: None,
                key_fail_on: None,
                inject_hook: None,
                key_hook: None,
                release_fault: None,
                release_fault_text: None,
                release_fault_key: None,
            })
        }
        fn failing(reason: &'static str) -> std::sync::Arc<Self> {
            std::sync::Arc::new(Self {
                calls: std::sync::Mutex::new(Vec::new()),
                ops: std::sync::Mutex::new(Vec::new()),
                fail: Some(reason),
                key_fail: None,
                key_fail_on: None,
                inject_hook: None,
                key_hook: None,
                release_fault: None,
                release_fault_text: None,
                release_fault_key: None,
            })
        }
        /// 指定键失败的假体（codex「Tab 成功、Esc 失败」半步用例）
        fn failing_key(key: &'static str) -> std::sync::Arc<Self> {
            std::sync::Arc::new(Self {
                calls: std::sync::Mutex::new(Vec::new()),
                ops: std::sync::Mutex::new(Vec::new()),
                fail: None,
                key_fail: None,
                key_fail_on: Some(key),
                inject_hook: None,
                key_hook: None,
                release_fault: None,
                release_fault_text: None,
                release_fault_key: None,
            })
        }
        /// 注入时执行 hook 的假体（F01 提交边界竞态用例）
        fn ok_with_inject_hook(
            hook: std::sync::Arc<dyn Fn() + Send + Sync>,
        ) -> std::sync::Arc<Self> {
            std::sync::Arc::new(Self {
                calls: std::sync::Mutex::new(Vec::new()),
                ops: std::sync::Mutex::new(Vec::new()),
                fail: None,
                key_fail: None,
                key_fail_on: None,
                inject_hook: Some(hook),
                key_hook: None,
                release_fault: None,
                release_fault_text: None,
                release_fault_key: None,
            })
        }
        /// 按键成功后执行 hook 的假体（F03：Esc 生效后的状态/目标变化）
        fn ok_with_key_hook(hook: KeyHook) -> std::sync::Arc<Self> {
            std::sync::Arc::new(Self {
                calls: std::sync::Mutex::new(Vec::new()),
                ops: std::sync::Mutex::new(Vec::new()),
                fail: None,
                key_fail: None,
                key_fail_on: None,
                inject_hook: None,
                key_hook: Some(hook),
                release_fault: None,
                release_fault_text: None,
                release_fault_key: None,
            })
        }
        /// 指定键失败 + 写入成功但复位失败的假体（第九轮：Tab 成功 → Esc 失败）。
        fn failing_key_with_release_fault(key: &'static str, code: u32) -> std::sync::Arc<Self> {
            std::sync::Arc::new(Self {
                calls: std::sync::Mutex::new(Vec::new()),
                ops: std::sync::Mutex::new(Vec::new()),
                fail: None,
                key_fail: None,
                key_fail_on: Some(key),
                inject_hook: None,
                key_hook: None,
                release_fault: Some(code),
                release_fault_text: None,
                release_fault_key: None,
            })
        }
        /// 写入成功但复位失败的假体（模拟 Windows「已写入 + 复位失败」）。
        /// 仅正文/草稿注入复位故障（第十轮：证明警告来自正文写入）。
        fn text_release_fault(code: u32) -> std::sync::Arc<Self> {
            let mut inj = Self::ok();
            let inner = std::sync::Arc::get_mut(&mut inj).expect("新建 Arc 独占");
            inner.release_fault_text = Some(code);
            inj
        }
        /// 仅指定键注入复位故障（证明警告来自该终键）。
        fn key_release_fault(key: &'static str, code: u32) -> std::sync::Arc<Self> {
            let mut inj = Self::ok();
            let inner = std::sync::Arc::get_mut(&mut inj).expect("新建 Arc 独占");
            inner.release_fault_key = Some((key, code));
            inj
        }
        fn recorded(&self) -> Vec<(u32, String)> {
            self.calls.lock().unwrap().clone()
        }
        /// 操作序（"key:esc" / "text:<正文>"）——T9 断言 Esc 先于正文
        fn ops(&self) -> Vec<String> {
            self.ops.lock().unwrap().clone()
        }
        fn fire_inject_hook(&self) {
            if let Some(hook) = &self.inject_hook {
                hook();
            }
        }
        fn fire_key_hook(&self, key: &str) {
            if let Some(hook) = &self.key_hook {
                hook(key);
            }
        }
    }

    impl Injector for FakeInjector {
        fn name(&self) -> &'static str {
            "fake"
        }
        fn supports_draft_injection(&self) -> bool {
            true
        }
        /// B2.3 复审：把假体已写入的正文序暴露给测试 `message_source` 假体——
        /// 模拟「注入成功后会话文件出现该 user 消息」，驱动基线确认链。
        fn injected_bodies_for_test(&self, pid: u32) -> Vec<String> {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .filter(|(call_pid, _)| *call_pid == pid)
                .map(|(_, body)| body.clone())
                .collect()
        }
        fn locate_and_inject(&self, pid: u32, text: &str) -> Result<(), String> {
            self.calls.lock().unwrap().push((pid, text.to_string()));
            self.ops.lock().unwrap().push(format!("text:{text}"));
            self.fire_inject_hook();
            match self.fail {
                Some(e) => Err(e.to_string()),
                None => Ok(()),
            }
        }
        /// 草稿注入（E1② codex 键序第一步）：记录 op="draft:<正文>"——与 text 区分，
        /// 序断言「draft 无提交回车、tab/esc 在后」
        fn locate_and_inject_draft_spec(
            &self,
            pid: u32,
            text: &str,
            _spec: &crate::inject::families::FamilySpec,
        ) -> Result<(), String> {
            self.calls.lock().unwrap().push((pid, text.to_string()));
            self.ops.lock().unwrap().push(format!("draft:{text}"));
            self.fire_inject_hook();
            match self.fail {
                Some(e) => Err(e.to_string()),
                None => Ok(()),
            }
        }
        fn locate_and_inject_spec_release(
            &self,
            pid: u32,
            text: &str,
            spec: &crate::inject::families::FamilySpec,
        ) -> Result<Option<u32>, String> {
            self.locate_and_inject_spec(pid, text, spec)
                .map(|()| self.release_fault_text.or(self.release_fault))
        }
        // 既有失败夹具明确模拟写入前拒绝；生产 trait 的无证据错误仍保守按可能写入处理。
        fn locate_and_inject_spec_release_fact(
            &self,
            pid: u32,
            text: &str,
            spec: &crate::inject::families::FamilySpec,
        ) -> Result<Option<u32>, crate::inject::engine::InjectFailure> {
            self.locate_and_inject_spec_release(pid, text, spec)
                .map_err(|message| crate::inject::engine::InjectFailure {
                    message,
                    fact: crate::inject::engine::InjectWriteFact::NotWritten,
                })
        }
        fn locate_and_inject_draft_spec_release(
            &self,
            pid: u32,
            text: &str,
            spec: &crate::inject::families::FamilySpec,
        ) -> Result<Option<u32>, String> {
            self.locate_and_inject_draft_spec(pid, text, spec)
                .map(|()| self.release_fault_text.or(self.release_fault))
        }
        fn locate_and_send_key_spec_release(
            &self,
            pid: u32,
            key: &str,
            spec: &crate::inject::families::FamilySpec,
        ) -> Result<Option<u32>, String> {
            self.locate_and_send_key_spec(pid, key, spec).map(|()| {
                self.release_fault_key
                    .filter(|(k, _)| *k == key)
                    .map(|(_, code)| code)
                    .or(self.release_fault)
            })
        }
        fn locate_and_send_key_inner(&self, _pid: u32, key: &str) -> Result<(), String> {
            self.ops.lock().unwrap().push(format!("key:{key}"));
            if let Some(e) = self.key_fail {
                return Err(e.to_string());
            }
            if self.key_fail_on == Some(key) {
                return Err(format!("按键写入失败（假体：指定 {key} 失败）"));
            }
            self.fire_key_hook(key);
            Ok(())
        }
    }

    /// 会话夹具（字段形状对齐 server.rs 既有测试构造）。
    ///
    /// **回合结束证据恒为 `Unknown`**（R03 修复轮 3 / Blocker 2）：颜色是监控面的
    /// 结论，不构成「回合自然完成」的证据。需要自动接力放行的用例必须用
    /// [`set_termination`] / [`set_status_completed`] / [`sess_completed`]
    /// 显式声明完成证据，并在用例注释写明「完成证据由夹具显式声明」。
    fn sess(id: &str, status: SessionStatus, pid: u32) -> Session {
        crate::adapter::scan_bus::clear_relay_observation_for_test(id, "claude");
        Session {
            id: id.into(),
            agent_type: AgentType::Claude,
            project_name: "proj".into(),
            project_path: "/tmp/proj".into(),
            title: None,
            git_branch: None,
            github_url: None,
            status,
            turn_termination: crate::session::TurnTermination::Unknown,
            last_message: None,
            last_message_role: None,
            last_message_subagent_report: false,
            flap_from_subagent_activity: false,
            last_activity_at: "2026-09-18T00:00:00Z".into(),
            pid,
            cpu_usage: 0.0,
            active_subagent_count: 0,
            form: ProcessForm::Cli,
            jump_supported: false,
            unread: false,
            unread_turned_green_at_ms: None,
            dsh_instance_id: None,
            dsh_subagent: None,
        }
    }

    /// kimi 会话夹具（F2 工具感知测试用——kimi = macOS 回车吞没投影表成员）
    fn sess_kimi(id: &str, status: SessionStatus, pid: u32) -> Session {
        let mut s = sess(id, status, pid);
        s.agent_type = AgentType::Kimi;
        s
    }

    /// **显式声明「本回合自然完成」的会话夹具**（R03-3 / Blocker 2）。
    ///
    /// 仅用于验证「自然终态 → 自动接力」的正例：调用点必须写明「完成证据由夹具
    /// 显式声明」。任何依赖颜色推导完成的隐式假设都必须改成调用本辅助（或
    /// [`set_termination`]），不允许恢复颜色→证据的映射。
    fn sess_completed(id: &str, status: SessionStatus, pid: u32) -> Session {
        let mut s = sess(id, status, pid);
        s.turn_termination = crate::session::TurnTermination::Completed;
        crate::adapter::scan_bus::set_relay_observation_for_test(fixture_observation(
            &s,
            &format!("fixture-turn:{id}:A"),
            None,
        ));
        s
    }

    static FIXTURE_TURN_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

    /// 合成宿主明确给出的 turn / dispatch 关联；只用于状态机测试，不代表真实宿主验收。
    fn fixture_observation(
        session: &Session,
        turn_id: &str,
        origin_action_id: Option<String>,
    ) -> crate::adapter::scan_bus::RelayObservation {
        crate::adapter::scan_bus::RelayObservation {
            session_id: session.id.clone(),
            agent_type: session.agent_type.tool_id().to_owned(),
            channel: "fixture-cli".to_owned(),
            turn_id: turn_id.to_owned(),
            origin_action_id,
            status: session.status.clone(),
            termination: session.turn_termination,
            input_writable: (session.turn_termination
                == crate::session::TurnTermination::Completed)
                .then_some(true),
        }
    }

    fn next_fixture_turn(sid: &str) -> String {
        let seq = FIXTURE_TURN_SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        format!("fixture-turn:{sid}:{seq}")
    }

    /// 测试态：session_source 注入给定快照，injector 注入假体（其余缝全空载，
    /// 形状对齐 server.rs test_state 先例——零 DB 零真实目录）；confirm_probe
    /// 恒命中（首轮即中，零延迟零等待）
    fn state_with(
        sessions: Vec<Session>,
        injector: std::sync::Arc<dyn Injector>,
    ) -> crate::remote::server::RemoteState {
        state_with_probe(sessions, injector, std::sync::Arc::new(|_, _, _| true))
    }

    /// 变体：confirm_probe 可注入（A1 确认失败用例就地覆盖恒 false）
    fn state_with_probe(
        sessions: Vec<Session>,
        injector: std::sync::Arc<dyn Injector>,
        confirm_probe: std::sync::Arc<crate::remote::server::ConfirmProbeFn>,
    ) -> crate::remote::server::RemoteState {
        state_full(
            live_sessions(sessions),
            injector,
            confirm_probe,
            std::sync::Arc::new(|_, _| Some(Vec::new())),
        )
    }

    /// 活体会话表（D24 状态边沿向量：同一测试内改状态，验证自然终态/运行中的边沿）
    type LiveSessions = std::sync::Arc<std::sync::Mutex<Vec<Session>>>;

    fn live_sessions(sessions: Vec<Session>) -> LiveSessions {
        std::sync::Arc::new(std::sync::Mutex::new(sessions))
    }

    /// 取活体快照（锁内 clone；session_source / fresh_session_source 共用）
    fn snapshot_of(sessions: &LiveSessions) -> crate::session::SessionsResponse {
        let list = sessions.lock().unwrap_or_else(|e| e.into_inner()).clone();
        crate::session::SessionsResponse {
            total_count: list.len(),
            waiting_count: 0,
            sessions: list,
        }
    }

    /// 改某会话状态（D24 边沿向量驱动；找不到即测试夹具错误，直接 panic）。
    /// 快照状态**不再**参与闸门推进（review 修复轮次 2：闸门只信事件产生序），故本
    /// 辅助只改状态，不需要同步时间戳。
    ///
    /// **R03 修复轮 3（Blocker 2 夹具纪律）**：**只改颜色，不动 `turn_termination`**。
    /// 旧实现按 `Idle|Finished → Completed` 隐式晋升，等于把「颜色变绿」当成「回合
    /// 自然完成」的证据——复审认定这把颜色升级成了完成事实。现在任何需要完成证据
    /// 的用例必须用 [`set_status_completed`] / [`set_termination`] **显式**声明。
    fn set_status(sessions: &LiveSessions, id: &str, status: SessionStatus) {
        let (agent_type, was_running) = {
            let mut list = sessions.lock().unwrap_or_else(|e| e.into_inner());
            let Some(session) = list.iter_mut().find(|s| s.id == id) else {
                panic!("会话夹具不存在：{id}")
            };
            let agent_type = session.agent_type.tool_id();
            let was_running = is_running(&session.status);
            session.status = status.clone();
            (agent_type, was_running)
        };
        let Some(mut observation) =
            crate::adapter::scan_bus::relay_observation_for_test(id, agent_type)
        else {
            return;
        };
        if is_running(&status) && !was_running {
            observation.turn_id = next_fixture_turn(id);
            observation.origin_action_id = None;
        }
        observation.status = status;
        observation.termination = crate::session::TurnTermination::Unknown;
        observation.input_writable = None;
        crate::adapter::scan_bus::set_relay_observation_for_test(observation);
    }

    /// 改某会话状态并**显式**声明「本回合自然完成」（R03-3 / Blocker 2）。
    ///
    /// 只能在验证「自然终态 → 自动接力」正例时使用：调用点须写明「完成证据由夹具
    /// 显式声明」。**不得**把它折回 [`set_status`]——那是复审认定的
    /// 「颜色升级成完成事实」缺陷形态。
    fn set_status_completed(sessions: &LiveSessions, id: &str, status: SessionStatus) {
        set_status(sessions, id, status.clone());
        set_termination(sessions, id, crate::session::TurnTermination::Completed);
        let session = snapshot_of(sessions)
            .sessions
            .into_iter()
            .find(|session| session.id == id)
            .expect("completed fixture session");
        let agent_type = session.agent_type.tool_id();
        if crate::adapter::scan_bus::relay_observation_for_test(id, agent_type).is_none() {
            let turn_id = next_fixture_turn(id);
            crate::adapter::scan_bus::set_relay_observation_for_test(fixture_observation(
                &session, &turn_id, None,
            ));
        }
    }

    /// 用另一份 Session 整体替换活体快照里的同名会话（端到端夹具：真实解析产物
    /// 经 hook 变换后的结论进快照）。找不到即夹具错误。
    fn replace_session(sessions: &LiveSessions, id: &str, replacement: Session) {
        let mut list = sessions.lock().unwrap_or_else(|e| e.into_inner());
        let Some(slot) = list.iter_mut().find(|s| s.id == id) else {
            panic!("会话夹具不存在：{id}")
        };
        assert_eq!(slot.id, replacement.id, "替换必须同 id");
        *slot = replacement;
    }

    /// 改某会话 pid（F03 目标变化场景：等停期间终端目标换人）
    fn set_pid(sessions: &LiveSessions, id: &str, pid: u32) {
        let mut list = sessions.lock().unwrap_or_else(|e| e.into_inner());
        let Some(session) = list.iter_mut().find(|s| s.id == id) else {
            panic!("会话夹具不存在：{id}")
        };
        session.pid = pid;
    }

    /// 改某会话的回合结束证据（R03-2：显式声明取消/失败/会话终结/未知）
    fn set_termination(
        sessions: &LiveSessions,
        id: &str,
        termination: crate::session::TurnTermination,
    ) {
        let mut list = sessions.lock().unwrap_or_else(|e| e.into_inner());
        let Some(session) = list.iter_mut().find(|s| s.id == id) else {
            panic!("会话夹具不存在：{id}")
        };
        session.turn_termination = termination;
        let agent_type = session.agent_type.tool_id();
        if let Some(mut observation) =
            crate::adapter::scan_bus::relay_observation_for_test(id, agent_type)
        {
            observation.termination = termination;
            observation.input_writable =
                (termination == crate::session::TurnTermination::Completed).then_some(true);
            crate::adapter::scan_bus::set_relay_observation_for_test(observation);
        }
    }

    /// 直接写会话的 `last_activity_at`——用于证明快照活动时间**不参与**闸门判定
    fn set_last_activity(sessions: &LiveSessions, id: &str, activity: &str) {
        let mut list = sessions.lock().unwrap_or_else(|e| e.into_inner());
        let Some(session) = list.iter_mut().find(|s| s.id == id) else {
            panic!("会话夹具不存在：{id}")
        };
        session.last_activity_at = activity.to_string();
    }

    /// B2.3 复审夹具：消息页由假注入器的写入序派生——基线取页发生在注入前
    /// （此时为空/仅历史），注入后同一页出现该 user 正文（ts = 序 + 1），
    /// 确认链按 ts 判据可闭环。展示源与严格确认源共用本构造；
    /// 需要「读页失败 / 恒空页」语义的用例就地覆盖对应字段。
    fn fixture_page_source(
        sessions: LiveSessions,
        injector: std::sync::Arc<dyn Injector>,
    ) -> Box<crate::remote::content::MessageSourceFn> {
        Box::new(
            move |tool: &str,
                  sid: &str,
                  _limit: usize|
                  -> Result<crate::remote::content::MessagesPage, String> {
                let pid = sessions
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .iter()
                    .find(|session| session.id == sid && session.agent_type.tool_id() == tool)
                    .map(|session| session.pid);
                let messages = pid
                    .map(|pid| injector.injected_bodies_for_test(pid))
                    .unwrap_or_default()
                    .into_iter()
                    .enumerate()
                    .map(|(index, content)| crate::remote::content::SessionMessage {
                        seq: index as i64 + 1,
                        role: "user".into(),
                        kind: "user".into(),
                        content,
                        ts: Some(index as i64 + 1),
                        tool_name: None,
                        tool_args: None,
                        collapsed: false,
                        event_id: None,
                        media: Vec::new(),
                        blocks: Vec::new(),
                    })
                    .collect();
                Ok(crate::remote::content::MessagesPage {
                    messages,
                    truncated: false,
                    cwd: None,
                    older_before: None,
                    dsh_model_summary: None,
                    codex_saved_source: None,
                    pending_cards: Vec::new(),
                })
            },
        )
    }

    /// 完整测试态：会话快照**活体可变**（D24 状态边沿）且对话框探针可注入
    /// （D24「等待审批/问答不是自然终态」的屏读证据面）。其余字段与
    /// [`state_with_probe`] 同形。
    fn state_full(
        sessions: LiveSessions,
        injector: std::sync::Arc<dyn Injector>,
        confirm_probe: std::sync::Arc<crate::remote::server::ConfirmProbeFn>,
        dialog_probe: std::sync::Arc<crate::remote::server::DialogProbeFn>,
    ) -> crate::remote::server::RemoteState {
        let session_src = sessions.clone();
        let fresh_src = sessions.clone();
        let pages = fixture_page_source(sessions.clone(), injector.clone());
        let confirm_pages = fixture_page_source(sessions.clone(), injector.clone());
        // 任务 8：state.store 与原生 hub 共用同一内存库——旧路径屏障（归属判定）读
        // state.store，认领路由写 hub 的库，两者必须同库同锁才构成同一道屏障。
        let store = crate::remote::pairing::DeviceStore::memory();
        // 每个夹具独占工作区内的临时根；进程事实闭包持有它，直至 hub 被释放。
        let root = std::sync::Arc::new(
            tempfile::Builder::new()
                .prefix("queue-test-")
                .tempdir_in(env!("CARGO_MANIFEST_DIR"))
                .expect("创建队列测试隔离目录"),
        );
        let home = root.path().join("home");
        let input = crate::services::opencode_native::DiscoveryInput {
            state_file: root.path().join("state").join("opencode.json"),
            home: home.clone(),
        };
        let root_guard = root.clone();
        let mut hub = crate::services::opencode_native::NativeHub::with_sources(
            store.clone(),
            input,
            std::sync::Arc::new(move |_| {
                let _keep_root_alive = &root_guard;
                None
            }),
            Some(std::sync::Arc::new(|_| false)),
            Some(crate::services::opencode_native::ExplicitEvidenceSources {
                scan: std::sync::Arc::new(|_| Vec::new()),
                env: std::sync::Arc::new(|_, _| None),
                info: std::sync::Arc::new(|_, _| panic!("隔离夹具不得请求服务信息")),
            }),
        );
        hub.arm_binding_gate_for_tests(
            std::sync::Arc::new(|_| None),
            std::sync::Arc::new(|_| None),
            std::sync::Arc::new(|_| None),
            std::sync::Arc::new(|_| None),
            1,
            1,
            home,
        );
        let dsh_control = crate::services::dsh_control::disabled_arc();
        dsh_control.set_auto_adapt_source(std::sync::Arc::new(|| false));
        crate::remote::server::RemoteState {
            ui_config_source: Box::new(|| None),
            subagent_source: std::collections::HashMap::new(),
            subagent_message_source: std::collections::HashMap::new(),
            board_snapshot_source: None,
            session_source: Box::new(move || snapshot_of(&session_src)),
            // R03 修复轮 3（Blocker 1）：动作路径一次给出完整快照读（健康/非降级）。
            // 降级门用例就地覆盖本字段注入 `degraded = true` 的假读。
            fresh_session_snapshot: Box::new(move |_| {
                crate::adapter::scan_bus::FreshSnapshot::from(snapshot_of(&fresh_src))
            }),
            store: store.clone(),
            host_source: Box::new(|| serde_json::Value::Null),
            confirm_source: confirm_pages,
            message_source: pages,
            path_source: Box::new(|_, _, _| (Vec::new(), false)),
            watcher_tx: tokio::sync::broadcast::channel(64).0,
            board_hidden_ids: Box::new(Vec::new),
            board_hidden_hide: std::sync::Arc::new(|_| 0usize),
            board_hidden_unhide: std::sync::Arc::new(|_| 0usize),
            unread_mark_read: std::sync::Arc::new(|_, _, _| ()),
            session_close: std::sync::Arc::new(|_| Ok(())),
            sse_registry: std::sync::Arc::new(crate::remote::server::SseRegistry::default()),
            max_devices_source: Box::new(|| 3),
            pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::new()),
            global_pin_limiter: std::sync::Mutex::new(crate::remote::pin::PinRateLimiter::global()),
            pin_source: Box::new(|| None),
            now_source: std::sync::Arc::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            home_source: Box::new(|| None),
            // C7：配对计数缝缺省空表（flush 路径不消费配对打标）
            pairing_counter: Box::new(Vec::new),
            injector,
            confirm_probe,
            // 丁T3：对话框在场探针缝——缺省恒 None（= 无法判定/不在场，能力缺失不
            // 阻断）；D24 用例可注入确认在场（编号选项表）验证「等待审批不是自然
            // 终态」。语义见 remote::server::DialogProbeFn
            dialog_probe,
            screen_probe: std::sync::Arc::new(|_, _| None),
            capability_table: crate::inject::capability::new_table(),
            // R5 一键 resume spawn 缝（Task 11）：flush 路径不消费，注 no-op 桩（零真开窗）
            resume_spawner: std::sync::Arc::new(|_: &crate::inject::resume::SpawnSpec| Ok(())),
            // C6：create 缝束缺省 stub（flush 路径不消费）
            create_hub: std::sync::Arc::new(crate::remote::server::CreateTaskHub::stub()),
            archive_source: Box::new(Vec::new),
            archive_delete: std::sync::Arc::new(
                |_: Option<&crate::database::ArchiveDeleteTarget>| 0usize,
            ),
            // Codex Desktop IPC：fixture 显式 disabled hub（一切能力关闭）
            codex_control: crate::remote::codex_ipc::CodexControlHub::disabled_arc(),
            dsh_control,
            dsh_auto_adapt_source: std::sync::Arc::new(|| false),
            dsh_console_mount: None,
            dsh_console_upstream_source: Some(std::sync::Arc::new(|_| {
                Err(crate::services::dsh_control::error::DshError::new(
                    crate::services::dsh_control::error::codes::UNSUPPORTED,
                    "queue test console disabled",
                ))
            })),
            desktop_language: Default::default(),
            // 与 state.store 共用内存库；发现与绑定门的环境来源均由夹具注入。
            opencode_native: std::sync::Arc::new(hub),
        }
    }

    /// 带 `confirm` 恒命中、屏读成功且无编号选项的完整测试态。
    fn state_full_plain(
        sessions: LiveSessions,
        injector: std::sync::Arc<dyn Injector>,
    ) -> crate::remote::server::RemoteState {
        state_full_relay(sessions, injector)
    }

    /// 明确的读屏不可用夹具；`None` 永远不是“确认无对话框”。
    fn state_full_unavailable(
        sessions: LiveSessions,
        injector: std::sync::Arc<dyn Injector>,
    ) -> crate::remote::server::RemoteState {
        state_full(
            sessions,
            injector,
            std::sync::Arc::new(|_, _, _| true),
            std::sync::Arc::new(|_, _| None),
        )
    }

    /// 自动接力正例夹具：屏读成功且确认没有编号选项簇（不是 `None`）。
    fn state_full_relay(
        sessions: LiveSessions,
        injector: std::sync::Arc<dyn Injector>,
    ) -> crate::remote::server::RemoteState {
        state_full(
            sessions,
            injector,
            std::sync::Arc::new(|_, _, _| true),
            std::sync::Arc::new(|_, _| Some(Vec::new())),
        )
    }

    /// 跃迁事件夹具（F01 事件消费路径）：`scan_epoch` 显式给定——0 = 无纪元/
    /// 注入完成前启动的扫描派生；`ts` 只作 UI 时钟字段，不参与闸门判定（可任意填
    /// 「未来」值）。
    fn transition(sid: &str, from: &str, to: &str, ts: i64, scan_epoch: u64) -> TransitionEvent {
        transition_tool("claude", sid, from, to, ts, scan_epoch)
    }

    /// 指定工具的事件夹具（R02 修复轮次 1：屏障按 `agent_type` 校验归属，非 claude
    /// 的用例必须携带真实工具标识，否则事件会被正确拒收——这是夹具缺陷不是产品缺陷）
    ///
    /// **R03-4（Major A）**：`source_pid` 默认 `0`（= 无身份，不推进屏障）。需要推进
    /// 屏障运行事件的用例必须用 [`transition_pid`] 显式带上与屏障 `target_pid` 一致的
    /// pid——生产路径的 pid 由 watcher 在 diff 时从同一份快照填入。
    fn transition_tool(
        tool: &str,
        sid: &str,
        from: &str,
        to: &str,
        ts: i64,
        scan_epoch: u64,
    ) -> TransitionEvent {
        TransitionEvent {
            session_id: sid.into(),
            agent_type: tool.into(),
            from: from.into(),
            to: to.into(),
            project_name: "proj".into(),
            last_message: None,
            flap_from_subagent_activity: false,
            ts,
            scan_epoch,
            source_pid: 0,
            pid: None,
            window_creation: None,
            snapshot_version: None,
            dsh_instance_id: None,
        }
    }

    /// 让合成宿主的事件同时更新同源观察。生产实现只消费 fresh snapshot；
    /// 这里的事实变更在当前旧实现下不会被读取，因此可先用于复现误发放行。
    fn apply_fixture_event(st: &crate::remote::server::RemoteState, event: &TransitionEvent) {
        let Some(mut observation) = crate::adapter::scan_bus::relay_observation_for_test(
            &event.session_id,
            &event.agent_type,
        ) else {
            return;
        };
        if is_running_str(&event.to) {
            if !is_running(&observation.status) {
                observation.turn_id = next_fixture_turn(&event.session_id);
                observation.origin_action_id = None;
            }
            let belongs_to_current_dispatch =
                event_is_after_dispatch(st, &event.session_id, &event.agent_type, event.scan_epoch);
            let dispatch_origin = belongs_to_current_dispatch
                .then(|| {
                    read_barrier(st, &event.session_id)
                        .ok()
                        .flatten()
                        .map(|barrier| barrier.item_id.to_string())
                })
                .flatten();
            if belongs_to_current_dispatch && observation.origin_action_id.is_none() {
                observation.origin_action_id = dispatch_origin;
            } else if !belongs_to_current_dispatch {
                // 旧 A 事件不能借当前 B 的 dispatch 形成归属。
                observation.origin_action_id = None;
            }
            observation.status = status_from_wire(&event.to).expect("running status");
            observation.termination = crate::session::TurnTermination::Unknown;
            observation.input_writable = None;
        } else if is_input_ready_str(&event.to) {
            observation.status = status_from_wire(&event.to).expect("input-ready status");
        } else {
            return;
        }
        crate::adapter::scan_bus::set_relay_observation_for_test(observation);
    }

    /// 把一批事件经真实 broadcast 通道喂入生产事件消费函数
    /// （[`consume_event_batch`]——首条 + `try_recv` 排空路径与 flush 循环完全一致）。
    ///
    /// **R03-4（Major A）：本辅助扮演 watcher 的落 stamp 角色。** 生产路径的
    /// `source_pid` 由 `diff_transitions` 在**同一份快照**里填入；测试里事件是手工
    /// 构造的，故此处按当前活体快照的 (tool, id) 回填 pid——语义等价（「事件产生时
    /// 该会话的 pid」）。需要构造「事件无 pid / pid 与快照不同」的用例请用
    /// [`feed_events_verbatim`]（不做回填）。
    async fn feed_events(
        st: &std::sync::Arc<crate::remote::server::RemoteState>,
        events: Vec<TransitionEvent>,
    ) {
        let stamped: Vec<TransitionEvent> = events
            .into_iter()
            .map(|mut ev| {
                apply_fixture_event(st, &ev);
                if ev.source_pid == 0 {
                    ev.source_pid = snapshot_pid_for_test(st, &ev.session_id, &ev.agent_type);
                }
                ev
            })
            .collect();
        feed_events_verbatim(st, stamped).await;
    }

    /// 原样投喂（**不**回填 `source_pid`）：用于「事件无 pid / pid 不符」的负例。
    async fn feed_events_verbatim(
        st: &std::sync::Arc<crate::remote::server::RemoteState>,
        events: Vec<TransitionEvent>,
    ) {
        let (tx, mut rx) = tokio::sync::broadcast::channel(64);
        for ev in events {
            tx.send(ev).expect("测试通道容量足够");
        }
        let first = rx.try_recv().expect("至少投喂一条事件");
        consume_event_batch(0, st.clone(), first, || match rx.try_recv() {
            Ok(more) => Some(more),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty) => None,
            Err(other) => panic!("测试批次不应出现排空错误：{other:?}"),
        })
        .await;
    }

    /// 活体快照里该会话的 pid（0 = 会话不在快照）——`feed_events` 的 stamp 来源，
    /// 与生产 watcher 的 diff 时取值同源。
    fn snapshot_pid_for_test(
        st: &crate::remote::server::RemoteState,
        session_id: &str,
        agent_type: &str,
    ) -> u32 {
        st.fresh_session_source()
            .sessions
            .into_iter()
            .find(|s| s.id == session_id && s.agent_type.tool_id() == agent_type)
            .map(|s| s.pid)
            .unwrap_or(0)
    }

    /// 当前屏障行（修复轮次 4：内存闸门已删除，测试统一断言 DB 事实）
    fn gate_state(
        st: &crate::remote::server::RemoteState,
        sid: &str,
    ) -> Option<barrier::RelayBarrier> {
        st.store
            .with(|c| barrier::try_get_barrier_conn(c, sid).unwrap_or(None))
    }

    /// 当前屏障相位（None = 无屏障行）
    fn gate_phase(st: &crate::remote::server::RemoteState, sid: &str) -> Option<String> {
        gate_state(st, sid).map(|b| b.phase)
    }

    /// 当前屏障边界（None = 无屏障行）
    fn gate_boundary(st: &crate::remote::server::RemoteState, sid: &str) -> Option<i64> {
        gate_state(st, sid).map(|b| b.dispatch_scan_epoch)
    }

    /// 暂停式注入钩子：正文写入返回前 send started，然后**阻塞**直到测试发 release。
    /// 用来在 `Dispatching` 窗口内从事件臂投喂旧事件。
    fn pausing_inject_hook() -> (
        std::sync::Arc<dyn Fn() + Send + Sync>,
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let started_tx = std::sync::Arc::new(std::sync::Mutex::new(started_tx));
        let release_rx = std::sync::Arc::new(std::sync::Mutex::new(Some(release_rx)));
        let hook: std::sync::Arc<dyn Fn() + Send + Sync> = std::sync::Arc::new(move || {
            let _ = started_tx
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .send(());
            let rx = release_rx.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(rx) = rx {
                let _ = rx.recv();
            }
        });
        (hook, started_rx, release_tx)
    }

    /// 等注入进入暂停点（有界，避免用例挂死）
    fn await_inject_started(rx: &std::sync::mpsc::Receiver<()>) {
        rx.recv_timeout(std::time::Duration::from_secs(5))
            .expect("注入未在 5s 内到达暂停点");
    }
    /// 会话 pending 正文列表（F01 断言「C 仍在 pending」的内容面）
    fn pending_contents(st: &crate::remote::server::RemoteState, sid: &str) -> Vec<String> {
        st.store.with(|c| {
            inject_queue::pending_for_session_conn(c, sid)
                .into_iter()
                .map(|row| row.content)
                .collect()
        })
    }

    /// 会话可见行（pending + held，F03 repair⑤）
    fn visible_rows(
        st: &crate::remote::server::RemoteState,
        sid: &str,
    ) -> Vec<inject_queue::QueueRow> {
        st.store
            .with(|c| inject_queue::visible_for_session_conn(c, sid))
    }

    /// 按正文取 held 原因（None = 未 held / 不存在；Some(原因码) = 已保留）
    fn held_reason_of(
        st: &crate::remote::server::RemoteState,
        sid: &str,
        content: &str,
    ) -> Option<String> {
        visible_rows(st, sid)
            .into_iter()
            .find(|row| row.content == content)
            .and_then(|row| row.held_reason)
    }

    /// 队列可见正文（pending + held；F03 用例断言行仍可见）
    fn visible_contents(st: &crate::remote::server::RemoteState, sid: &str) -> Vec<String> {
        visible_rows(st, sid)
            .into_iter()
            .map(|row| row.content)
            .collect()
    }

    /// 审计条数（F01：出站次数与账本条数同步核对）
    fn audit_count(st: &crate::remote::server::RemoteState) -> usize {
        st.store.with(|c| write_audit::recent_conn(c, 20).len())
    }

    #[test]
    fn queue_fixture_keeps_discovery_in_workspace_and_disables_dsh_adaptation() {
        let st = state_with(Vec::new(), FakeInjector::ok());
        let state_file = st.opencode_native.registration_file();
        let root = state_file.parent().unwrap().parent().unwrap();
        assert_eq!(
            root.parent(),
            Some(std::path::Path::new(env!("CARGO_MANIFEST_DIR")))
        );
        assert!(root.is_dir(), "隔离目录须在夹具存活时保留");
        assert!(!state_file.exists(), "夹具不使用真实登记文件");
        assert!(!(st.dsh_auto_adapt_source)());
    }

    fn mem() -> rusqlite::Connection {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        conn
    }

    fn enq(conn: &rusqlite::Connection, sid: &str, content: &str) -> i64 {
        inject_queue::enqueue_conn(conn, sid, "claude", "dev-1", "测试设备", content, 1000)
    }

    #[test]
    fn native_only_queue_guard_uses_composite_target() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        for agent in [AgentType::Claude, AgentType::Codex, AgentType::Kimi] {
            for given in [false, true] {
                let sid = format!("same-id-{}-{given}", agent.tool_id());
                let mut oc = sess(&sid, SessionStatus::Idle, 901);
                oc.agent_type = AgentType::OpenCode;
                let mut target = sess(&sid, SessionStatus::Idle, 902);
                target.agent_type = agent.clone();
                let fake = FakeInjector::ok();
                let mut st = state_with(vec![oc, target], fake.clone());
                let screens = Arc::new(AtomicUsize::new(0));
                let probe = screens.clone();
                st.screen_probe = Arc::new(move |_, _| {
                    probe.fetch_add(1, Ordering::SeqCst);
                    None
                });
                st.store.with(|c| {
                    inject_queue::enqueue_conn(
                        c,
                        &sid,
                        agent.tool_id(),
                        "dev-1",
                        "test",
                        "other tool",
                        1000,
                    )
                });
                let item = st
                    .store
                    .with(|c| inject_queue::pending_for_session_conn(c, &sid).remove(0));
                let outcome = if given {
                    flush_given_with(&st, &item, false, TurnStopMode::Production, false)
                } else {
                    flush_one(&st, &sid, false)
                };
                assert_eq!(
                    outcome,
                    FlushOutcome::Sent,
                    "{} given={given}",
                    agent.tool_id()
                );
                assert_eq!(fake.recorded(), vec![(902, "other tool".to_string())]);
                let operations_before = fake.ops();
                let screens_before = screens.load(Ordering::SeqCst);
                st.store.with(|c| {
                    inject_queue::enqueue_conn(
                        c,
                        &sid,
                        "opencode",
                        "dev-1",
                        "test",
                        "must stay",
                        1001,
                    )
                });
                let item = st
                    .store
                    .with(|c| inject_queue::pending_for_session_conn(c, &sid).remove(0));
                let outcome = if given {
                    flush_given_with(&st, &item, false, TurnStopMode::Production, false)
                } else {
                    flush_one(&st, &sid, false)
                };
                assert_eq!(outcome, FlushOutcome::Deferred);
                assert_eq!(fake.ops(), operations_before, "OpenCode 不新增正文或键序");
                assert_eq!(
                    screens.load(Ordering::SeqCst),
                    screens_before,
                    "OpenCode 不读屏"
                );
            }
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn flush_one_delivers_other_cli_behind_frozen_opencode_with_same_id() {
        let sid = "shared-opencode-claude-id";
        let mut oc = sess(sid, SessionStatus::Idle, 901);
        oc.agent_type = AgentType::OpenCode;
        let mut claude = sess(sid, SessionStatus::Idle, 902);
        claude.agent_type = AgentType::Claude;
        let fake = FakeInjector::ok();
        let st = state_with(vec![oc, claude], fake.clone());
        let (frozen_id, claude_id) = st.store.with(|c| {
            let frozen_id = inject_queue::enqueue_conn(
                c,
                sid,
                "opencode",
                "dev-1",
                "测试设备",
                "冻结消息",
                999,
            );
            let claude_id = enq(c, sid, "Claude 消息");
            assert_eq!(
                inject_queue::pending_for_session_conn(c, sid).remove(0).id,
                frozen_id
            );
            (frozen_id, claude_id)
        });

        assert_eq!(flush_one(&st, sid, false), FlushOutcome::Sent);
        assert_eq!(fake.recorded(), vec![(902, "Claude 消息".to_string())]);
        assert_eq!(fake.ops(), vec!["text:Claude 消息".to_string()]);
        assert_eq!(flush_one(&st, sid, false), FlushOutcome::Deferred);
        assert_eq!(fake.ops(), vec!["text:Claude 消息".to_string()]);

        st.store.with(|c| {
            let frozen = inject_queue::pending_for_session_conn(c, sid).remove(0);
            assert_eq!(frozen.id, frozen_id);
            assert_eq!(frozen.content, "冻结消息");
            assert_eq!(frozen.sent_at, None);
            assert_eq!(frozen.failed_reason, None);
            let sent = inject_queue::get_conn(c, claude_id).unwrap();
            assert!(sent.sent_at.is_some());
            assert_eq!(sent.failed_reason, None);
            let audits = write_audit::recent_conn(c, 10);
            assert_eq!(audits.len(), 1, "冻结项不应产生额外审计");
            assert_eq!(audits[0].action, "flush");
            assert_eq!(audits[0].channel, "fake");
            assert_eq!(audits[0].result, "ok");
        });
    }

    /// 黄态（Processing）常规路径不消费：不投递、队首仍在、不写审计
    #[test]
    fn frozen_opencode_same_id_does_not_change_claude_or_codex_jump_sequence() {
        for (agent, expected) in [
            (AgentType::Claude, HELD_REASON_INTERRUPT_NOT_CONFIRMED),
            (AgentType::Codex, HELD_REASON_STEER_UNVERIFIED),
        ] {
            let sid = "shared-jump-id";
            let mut session = sess(sid, SessionStatus::Processing, 902);
            session.agent_type = agent.clone();
            let fake = FakeInjector::ok();
            let st = state_with(vec![session], fake.clone());
            let (frozen_id, item) = st.store.with(|c| {
                let frozen =
                    inject_queue::enqueue_conn(c, sid, "opencode", "dev-1", "test", "frozen", 1);
                c.execute(
                    "UPDATE inject_queue SET frozen_reason='legacy_unknown' WHERE id=?1",
                    [frozen],
                )
                .unwrap();
                let id =
                    inject_queue::enqueue_conn(c, sid, agent.tool_id(), "dev-1", "test", "jump", 2);
                (frozen, inject_queue::get_conn(c, id).unwrap())
            });
            // 显式提供忙态屏读能力，确保本例测到未确认打断门，且不会消费帧。
            let (mode, screens) = scripted(vec![frame(real_frames::BUSY)]);
            assert_eq!(
                flush_given_with(&st, &item, true, mode, false),
                FlushOutcome::Held(expected.into())
            );
            assert_eq!(screens.lock().unwrap().len(), 1);
            assert!(fake.ops().is_empty());
            st.store.with(|c| {
                let frozen = inject_queue::get_conn(c, frozen_id).unwrap();
                assert_eq!(frozen.frozen_reason.as_deref(), Some("legacy_unknown"));
                assert_eq!(frozen.sent_at, None);
                assert_eq!(frozen.failed_reason, None);
            });
        }
    }

    #[test]
    fn manual_cli_busy_refresh_preserves_target_and_rejects_uncertain_snapshots() {
        for tool in [AgentType::Claude, AgentType::Kimi, AgentType::Codex] {
            let mut prior = sess("busy-refresh", SessionStatus::Processing, 4211);
            prior.agent_type = tool;
            let mut st = state_with(vec![prior.clone()], FakeInjector::ok());
            for (status, drift, degraded, duplicate, accepted) in [
                (SessionStatus::Idle, false, false, false, true),
                (SessionStatus::Waiting, false, false, false, false),
                (SessionStatus::Idle, true, false, false, false),
                (SessionStatus::Idle, false, true, false, false),
                (SessionStatus::Idle, false, false, true, false),
            ] {
                let mut row = prior.clone();
                row.status = status;
                if drift {
                    row.pid += 1;
                }
                st.fresh_session_snapshot = Box::new(move |mode| {
                    assert!(matches!(
                        mode,
                        crate::remote::server::FreshSessionMode::Forced
                    ));
                    let mut rows = vec![row.clone()];
                    if duplicate {
                        rows.push(row.clone());
                    }
                    let mut snap = crate::adapter::scan_bus::FreshSnapshot::from(
                        crate::session::SessionsResponse {
                            total_count: rows.len(),
                            sessions: rows,
                            waiting_count: 0,
                        },
                    );
                    snap.degraded = degraded;
                    snap
                });
                assert_eq!(refresh_busy_cli(&st, &prior).is_some(), accepted);
            }
        }
    }

    #[test]
    fn running_session_regular_path_holds_queue_head() {
        let fake = FakeInjector::ok();
        let st = state_with(
            vec![sess("s-run", SessionStatus::Processing, 7)],
            fake.clone(),
        );
        let item = st.store.with(|c| {
            enq(c, "s-run", "hello");
            inject_queue::next_pending_conn(c, "s-run").unwrap()
        });

        assert_eq!(try_flush(&st, &item, false), FlushOutcome::Deferred);
        assert!(
            fake.recorded().is_empty(),
            "黄态常规路径不得投递（等 agent 交回输入框）"
        );
        assert!(
            st.store
                .with(|c| settle(c, &st, &item, false, FlushOutcome::Deferred, None))
                .is_ok(),
            "挂起不视为失败（行保持 pending 等下个跃迁）"
        );
        assert!(
            st.store
                .with(|c| inject_queue::next_pending_conn(c, "s-run"))
                .is_some(),
            "队首必须仍在（等下个事件）"
        );
        assert_eq!(
            st.store.with(|c| write_audit::recent_conn(c, 10)).len(),
            0,
            "未消费不写审计（审计只记成功/失败）"
        );
    }

    /// 插队直达回归锁（裁决 12 + F03 收窄）：**可输入态** jump=true 照发（无回合
    /// 可打断 → 不需确认停止），FakeInjector 收到 content，行被 mark_sent，
    /// 审计 action=jump channel=fake。
    ///
    /// F03 起「运行中 + claude/opencode」不再是本形态：Esc 前置路径必须证实原回合
    /// 已停才注入（见 `interrupt_jump_holds_*` 用例）；本测钉住非运行态插队的既有
    /// 直达语义不被硬门误伤。
    #[test]
    fn jump_delivers_when_input_ready() {
        let fake = FakeInjector::ok();
        let st = state_with(vec![sess("s-run", SessionStatus::Idle, 7)], fake.clone());
        let item = st.store.with(|c| {
            enq(c, "s-run", "插队消息");
            inject_queue::next_pending_conn(c, "s-run").unwrap()
        });

        let (outcome, token) = try_flush_token(&st, &item, true);
        assert_eq!(outcome, FlushOutcome::Sent);
        assert!(
            token.is_some(),
            "认领成功后必须带回 token（sent 落账需要它）"
        );
        assert_eq!(
            fake.recorded(),
            vec![(7, "插队消息".to_string())],
            "插队必须照发（可输入态无回合可打断，直达语义不变）"
        );
        assert!(st
            .store
            .with(|c| settle(c, &st, &item, true, FlushOutcome::Sent, token.as_deref()))
            .is_ok());
        let row = st
            .store
            .with(|c| inject_queue::get_conn(c, item.id))
            .unwrap();
        assert!(row.sent_at.is_some(), "mark_sent 落库");
        assert_eq!(row.failed_reason, None);
        let audits = st.store.with(|c| write_audit::recent_conn(c, 10));
        assert_eq!(audits.len(), 1, "成功恰一条审计");
        assert_eq!(audits[0].action, "jump", "插队审计 action=jump");
        assert_eq!(audits[0].channel, "fake", "channel 取注入器名");
        assert_eq!(audits[0].result, "ok");
        assert_eq!(audits[0].session_id, "s-run");
        assert!(st
            .store
            .with(|c| inject_queue::next_pending_conn(c, "s-run"))
            .is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn waiting_claude_without_bound_approval_target_is_held_before_write() {
        let fake = FakeInjector::ok();
        let st = state_with(
            vec![sess("waiting-approval", SessionStatus::Waiting, 8)],
            fake.clone(),
        );
        let item = st.store.with(|c| {
            let id = enq(c, "waiting-approval", "普通消息");
            inject_queue::get_conn(c, id).unwrap()
        });
        let (outcome, token) = try_flush_token(&st, &item, false);
        assert_eq!(
            outcome,
            FlushOutcome::Held(HELD_REASON_INPUT_UNVERIFIED.into())
        );
        assert!(token.is_none());
        assert!(fake.ops().is_empty());
    }

    /// Waiting（红·等待）会话常规路径消费队首：投递 + mark_sent + 审计 action=flush
    #[test]
    fn waiting_session_flushes_queue_head() {
        let fake = FakeInjector::ok();
        // 使用普通 CLI 验证 Waiting 派发，Claude 的审批恢复另测绑定与拒绝。
        let mut session = sess("s-wait", SessionStatus::Waiting, 8);
        session.agent_type = AgentType::Codex;
        let st = state_with(vec![session], fake.clone());
        let item = st.store.with(|c| {
            inject_queue::enqueue_conn(c, "s-wait", "codex", "dev-1", "测试设备", "常规消息", 1000);
            inject_queue::next_pending_conn(c, "s-wait").unwrap()
        });

        let (outcome, token) = try_flush_token(&st, &item, false);
        assert_eq!(outcome, FlushOutcome::Sent);
        assert!(token.is_some());
        assert_eq!(fake.recorded(), vec![(8, "常规消息".to_string())]);
        assert!(st
            .store
            .with(|c| settle(c, &st, &item, false, FlushOutcome::Sent, token.as_deref()))
            .is_ok());
        let row = st
            .store
            .with(|c| inject_queue::get_conn(c, item.id))
            .unwrap();
        assert!(row.sent_at.is_some());
        assert_eq!(row.dispatch_reserved_at, None, "mark_sent 清占位");
        let audits = st.store.with(|c| write_audit::recent_conn(c, 10));
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0].action, "flush", "常规路径审计 action=flush");
        assert_eq!(audits[0].result, "ok");
        assert!(st
            .store
            .with(|c| inject_queue::next_pending_conn(c, "s-wait"))
            .is_none());
    }

    #[test]
    fn winclose_task_7a_opencode_not_injectable_does_not_claim_or_write() {
        let fake = FakeInjector::ok();
        let mut session = sess("s-no-terminal", SessionStatus::Waiting, 0);
        session.agent_type = AgentType::OpenCode;
        let st = state_with(vec![session], fake.clone());
        let item = st.store.with(|c| {
            let id = crate::database::dao::opencode_action_arbitration::enqueue_without_id(
                c,
                "device",
                "s-no-terminal",
                "opencode",
                "device",
                "消息",
            )
            .unwrap();
            inject_queue::get_conn(c, id).unwrap()
        });
        assert_eq!(try_flush(&st, &item, false), FlushOutcome::Deferred);
        assert!(fake.ops().is_empty());
        assert!(st
            .store
            .with(|c| inject_queue::is_pending_conn(c, item.id).unwrap()));
    }

    #[test]
    fn winclose_task_7a_opencode_dialog_does_not_claim_or_write() {
        let fake = FakeInjector::ok();
        let mut session = sess("s-dialog", SessionStatus::Waiting, 21);
        session.agent_type = AgentType::OpenCode;
        let mut st = state_with(vec![session], fake.clone());
        let probe_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = probe_calls.clone();
        st.dialog_probe = std::sync::Arc::new(move |sid, pid| {
            assert_eq!((sid, pid), ("s-dialog", 21));
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Some(vec![crate::inject::dialog::DialogOption {
                number: 1,
                label: "确认".into(),
                highlighted: true,
            }])
        });
        let item = st.store.with(|c| {
            let id = crate::database::dao::opencode_action_arbitration::enqueue_without_id(
                c, "device", "s-dialog", "opencode", "device", "消息",
            )
            .unwrap();
            inject_queue::get_conn(c, id).unwrap()
        });
        assert_eq!(try_flush(&st, &item, true), FlushOutcome::Deferred);
        // NativeOnly 在探针和认领前拒绝旧路。
        assert_eq!(probe_calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert!(fake.ops().is_empty());
        assert!(st
            .store
            .with(|c| inject_queue::is_pending_conn(c, item.id).unwrap()));
    }

    #[test]
    fn winclose_task_7a_native_only_opencode_head_does_not_block_other_tool() {
        let fake = FakeInjector::ok();
        let mut oc = sess("s-shared-policy", SessionStatus::Waiting, 31);
        oc.agent_type = AgentType::OpenCode;
        // 空闲 Claude 使用普通非绑定通道，避免触发等待审批恢复门。
        let claude = sess("s-shared-policy", SessionStatus::Idle, 32);
        let st = state_with(vec![oc, claude], fake.clone());
        st.store.with(|c| {
            crate::database::dao::opencode_action_arbitration::enqueue_without_id(
                c,
                "device",
                "s-shared-policy",
                "opencode",
                "device",
                "OC 待发",
            )
            .unwrap();
            enq(c, "s-shared-policy", "Claude 待发");
        });
        assert_eq!(flush_one(&st, "s-shared-policy", false), FlushOutcome::Sent);
        assert_eq!(fake.recorded(), vec![(32, "Claude 待发".to_string())]);
        st.store.with(|c| {
            let pending = inject_queue::pending_for_session_conn(c, "s-shared-policy");
            assert_eq!(pending.len(), 1);
            assert_eq!(pending[0].agent_type, "opencode");
        });
    }

    // ==== 任务 8：旧路径写屏障（flush 侧）====

    /// 让事务（屏障第一半）：切路由进行中（同会话 write permit 在场）→ 本轮整轮让位
    /// （不投递、不消费队首、不落账）；释放后下一轮照常投递——让位是暂时的，不是
    /// 永久禁用，也不是失败。
    ///
    /// 跨工具隔离后 `flush_one`（无 agent_filter）只取非 OpenCode 队首，永远碰不到
    /// 本例的 OpenCode 行（Deferred 发生在 permit 检查之前，屏障根本没参与）。要真测
    /// 「write permit 让位 → 释放恢复」，须走按工具入口 `flush_one_reporting_production_for_tool`
    /// ——与生产 `reconcile_once` / session-send 的按 SID+工具分流同一内核。
    #[tokio::test]
    async fn flush_yields_while_route_switch_holds_write_permit() {
        let fake = FakeInjector::ok();
        let mut session = sess("s-race", SessionStatus::Waiting, 21);
        session.agent_type = AgentType::OpenCode;
        let st = state_with(vec![session], fake.clone());
        st.store.with(|c| {
            crate::database::dao::settings::set_setting_conn(
                c,
                crate::services::opencode_native::policy::POLICY_KEY,
                "legacy_compatible",
            );
            crate::database::dao::opencode_action_arbitration::enqueue_without_id(
                c,
                "device",
                "s-race",
                "opencode",
                "device",
                "屏障消息",
            )
            .unwrap();
        });
        // 生产侧 = `NativeHub::select_native_route` 持有同一把锁的 write permit
        let switching = st.opencode_native.legacy_lock("s-race").write_owned().await;

        let flush =
            || flush_one_reporting_production_for_tool(&st, "s-race", "opencode", false).outcome;
        assert_eq!(
            flush(),
            FlushOutcome::Deferred,
            "切路由进行中必须让位（Deferred，非失败）"
        );
        assert!(
            fake.recorded().is_empty(),
            "切路由进行中不得向终端投递任何正文"
        );
        let left = st
            .store
            .with(|c| inject_queue::pending_for_session_conn(c, "s-race").len());
        assert_eq!(left, 1, "让位轮不得消费队首");

        drop(switching);
        // 原生-only 策略（ffe4d9e0）下 OpenCode 旧终端写许可恒拒绝：释放屏障后
        // 本轮仍 Deferred（策略面），但队首不被消费、零投递——屏障让位本身可逆，
        // 不被误记为失败或已发送。Sent 弧线待策略面恢复旧路时再恢复断言。
        assert_eq!(
            flush(),
            FlushOutcome::Deferred,
            "原生-only 策略下旧路恒让位（非失败）"
        );
        assert!(fake.recorded().is_empty(), "策略拒绝亦零投递");
        let left = st
            .store
            .with(|c| inject_queue::pending_for_session_conn(c, "s-race").len());
        assert_eq!(left, 1, "策略让位轮亦不得消费队首");
    }

    /// 归属（屏障第二半）：已归 OpenCode Native 的会话，旧 FIFO 永不向终端投递——
    /// 零注入、不消费队首、不落账（行留给用户处理，绝不代迁或重发）。
    #[test]
    fn native_owned_session_never_flushes_to_terminal() {
        let fake = FakeInjector::ok();
        let mut session = sess("s-owned", SessionStatus::Waiting, 22);
        session.agent_type = AgentType::OpenCode;
        let st = state_with(vec![session], fake.clone());
        st.store.with(|c| {
            crate::database::dao::opencode_action_arbitration::enqueue_without_id(
                c,
                "device",
                "s-owned",
                "opencode",
                "device",
                "旧待发",
            )
            .unwrap();
            c.execute(
                "INSERT INTO opencode_native_routes (session_id, service_id, runtime_pid, \
                 runtime_started_at_ms, directory, route_state, claimed_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, 'active', ?6, ?6)",
                rusqlite::params![
                    "s-owned",
                    "svc-fixture",
                    4242_i64,
                    1_000_i64,
                    "/tmp/p",
                    2_000_i64
                ],
            )
            .expect("标记原生归属");
        });

        assert_eq!(flush_one(&st, "s-owned", false), FlushOutcome::Deferred);
        assert!(
            fake.recorded().is_empty(),
            "已归 Native 的会话绝不从旧 FIFO 出终端键"
        );
        let left = st
            .store
            .with(|c| inject_queue::pending_for_session_conn(c, "s-owned").len());
        assert_eq!(left, 1, "不消费队首（不 mark_sent / 不 mark_failed）");
        let audits = st.store.with(|c| write_audit::recent_conn(c, 10));
        assert!(audits.is_empty(), "让位轮零审计（未投递即无终态）");
    }

    /// 快照无该会话（红·中断）不消费：jump=true 也不发（pid 无从定位），行挂起
    #[test]
    fn missing_session_suspends_even_on_jump() {
        let fake = FakeInjector::ok();
        let st = state_with(vec![], fake.clone()); // 空快照 = 会话消失
        let item = st.store.with(|c| {
            enq(c, "s-gone", "hi");
            inject_queue::next_pending_conn(c, "s-gone").unwrap()
        });

        assert_eq!(
            try_flush(&st, &item, true),
            FlushOutcome::Suspended,
            "jump 也要求快照中会话存在（红·中断挂起，W2）"
        );
        assert!(fake.recorded().is_empty(), "挂起不得投递");
        assert!(
            st.store
                .with(|c| settle(c, &st, &item, true, FlushOutcome::Suspended, None))
                .is_ok(),
            "挂起不视为失败（行保持 pending）"
        );
        assert!(
            st.store
                .with(|c| inject_queue::next_pending_conn(c, "s-gone"))
                .is_some(),
            "挂起行保持 pending（不消费不失败）"
        );
        assert_eq!(st.store.with(|c| write_audit::recent_conn(c, 10)).len(), 0);
    }

    /// 注入失败：mark_failed 落 failed_reason + 审计 action=fail result=failed:e；
    /// 失败行退出 pending（行保留作审计痕迹，与 dao 既有语义一致）
    #[test]
    fn inject_failure_marks_failed_and_audits() {
        let fake = FakeInjector::failing("定位终端失败：pid 不存在");
        let st = state_with(vec![sess("s-wait", SessionStatus::Idle, 9)], fake.clone());
        let item = st.store.with(|c| {
            enq(c, "s-wait", "hi");
            inject_queue::next_pending_conn(c, "s-wait").unwrap()
        });

        let (outcome, token) = try_flush_token(&st, &item, false);
        assert_eq!(
            outcome,
            FlushOutcome::Failed("定位终端失败：pid 不存在".to_string())
        );
        assert!(token.is_some(), "注入失败发生在认领之后 → 必须带回 token");
        assert!(
            st.store
                .with(|c| settle(
                    c,
                    &st,
                    &item,
                    false,
                    FlushOutcome::Failed("定位终端失败：pid 不存在".to_string()),
                    token.as_deref(),
                ))
                .is_err(),
            "注入失败返回 Err(原因)（端点失败回执数据源）"
        );
        let row = st
            .store
            .with(|c| inject_queue::get_conn(c, item.id))
            .unwrap();
        assert_eq!(
            row.failed_reason.as_deref(),
            Some("定位终端失败：pid 不存在"),
            "mark_failed 落 failed_reason"
        );
        assert_eq!(row.sent_at, None, "失败行不得带 sent_at");
        assert_eq!(row.dispatch_reserved_at, None, "Failed 结算清占位");
        let audits = st.store.with(|c| write_audit::recent_conn(c, 10));
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0].action, "fail");
        assert_eq!(
            audits[0].result, "failed:定位终端失败：pid 不存在",
            "失败审计携带原因（failed:e）"
        );
        assert!(
            st.store
                .with(|c| inject_queue::next_pending_conn(c, "s-wait"))
                .is_none(),
            "失败行退出 pending（下一跃迁不再重试同一行）"
        );
    }

    /// 审计摘要走 W5 截断口径（只存摘要防审计库膨胀）
    #[test]
    fn audit_summary_is_truncated() {
        let long = "长".repeat(super::super::normalize::AUDIT_SUMMARY_CHARS + 10);
        let fake = FakeInjector::ok();
        let st = state_with(vec![sess("s-wait", SessionStatus::Waiting, 10)], fake);
        let item = st.store.with(|c| {
            enq(c, "s-wait", &long);
            inject_queue::next_pending_conn(c, "s-wait").unwrap()
        });
        let (outcome, token) = try_flush_token(&st, &item, false);
        assert!(st
            .store
            .with(|c| settle(c, &st, &item, false, outcome, token.as_deref()))
            .is_ok());
        let audits = st.store.with(|c| write_audit::recent_conn(c, 10));
        assert_eq!(audits.len(), 1);
        let want =
            super::super::normalize::summarize(&long, super::super::normalize::AUDIT_SUMMARY_CHARS);
        assert_eq!(audits[0].summary, want, "summary 必须经 summarize 截断");
        assert!(
            audits[0].summary.chars().count() <= super::super::normalize::AUDIT_SUMMARY_CHARS + 1
        );
    }

    // ==== A1 写入确认（M9R Task 5）：直呼确认函数 + 小超时（避免 5s 慢测） ====

    /// 直发确认分诊行为锁（D7/T3 + B2.3）：消息页无新增 user 正文 + 假 pid
    /// （屏读必败/无屏读）→ 小超时轮询未中 + 屏读回查——**跨平台**：Windows
    /// NotStuck / 非 Windows Unavailable 都归中性 `Submitted`「已投递未确认」。
    /// B2.3 复审明确：读不到证据不是失败证据，不得再落 Failed 诱导重试。
    #[test]
    fn direct_confirm_without_new_user_message_is_neutral_submitted() {
        let st = state_with_probe(
            vec![sess("s-cf", SessionStatus::Waiting, 21)],
            FakeInjector::ok(),
            std::sync::Arc::new(|_, _, _| false),
        );
        let s = sess("s-cf", SessionStatus::Waiting, 21);
        let outcome = super::super::confirm::await_direct_receipt(&st, &s, "直发确认消息", 60);
        assert!(
            matches!(
                outcome,
                super::super::confirm::DirectReceipt::Submitted { .. }
            ),
            "无新增 user 证据 → 中性 Submitted（跨平台）：{outcome:?}"
        );
    }

    /// kimi 直发同样按 B2.3 中性收敛（分诊态与工具无关）：假 pid 无滞留证据 /
    /// 无屏读 → Submitted；失败文案的工具 × 平台感知由 confirm.rs 纯核表驱动测试
    /// （`direct_confirm_fail_copy_is_tool_platform_aware` /
    /// `direct_triage_screen_recovery_table`）继续覆盖。
    #[test]
    fn direct_confirm_neutral_submitted_is_tool_agnostic() {
        let st = state_with_probe(
            vec![sess_kimi("s-cf2", SessionStatus::Waiting, 27)],
            FakeInjector::ok(),
            std::sync::Arc::new(|_, _, _| false),
        );
        let s = sess_kimi("s-cf2", SessionStatus::Waiting, 27);
        let outcome = super::super::confirm::await_direct_receipt(&st, &s, "工具感知确认消息", 60);
        assert!(
            matches!(
                outcome,
                super::super::confirm::DirectReceipt::Submitted { .. }
            ),
            "kimi 无新增 user 证据 → 中性 Submitted（跨平台）：{outcome:?}"
        );
    }

    /// 修复轮 4 Important 2：**Windows 真实复查臂**——滞留 + 补回车成功 + 复查
    /// 全程 Unknown（confirm_source Err）→ Unavailable（分诊后 Submitted），
    /// 不得因「没读到」判 RecheckMissed。
    #[cfg(windows)]
    #[test]
    fn windows_direct_recovery_unknown_window_is_unavailable() {
        use super::super::confirm::{
            direct_recovery, set_force_stuck_for_test, set_recheck_ms_for_test, ConfirmBaseline,
            ScreenRecovery,
        };
        let fake = FakeInjector::ok();
        let mut st = state_with(
            vec![sess_kimi("s-winrec", SessionStatus::Waiting, 255)],
            fake.clone(),
        );
        st.confirm_source = Box::new(|_, _, _| Err("CONTENT_READ_FAILED: 读失败".to_string()));
        let s = sess_kimi("s-winrec", SessionStatus::Waiting, 255);
        let baseline = ConfirmBaseline {
            available: true,
            last_user_ts: Some(0),
            user_contents: Vec::new(),
            captured_at_ms: 0,
        };
        set_force_stuck_for_test(Some(true));
        set_recheck_ms_for_test(Some(1));
        let recovery = direct_recovery(&st, &s, "body", &baseline);
        set_force_stuck_for_test(None);
        set_recheck_ms_for_test(None);
        assert_eq!(
            recovery,
            ScreenRecovery::Unavailable,
            "Unknown 复查不得升级成 RecheckMissed（最终 Submitted）"
        );
        assert_eq!(fake.ops(), vec!["key:enter".to_string()], "补回车确实发生");
    }

    /// 插队 best-effort：假 pid 下排空查询基础设施失败（wait_input_drained Err）→
    /// 以「写入成功」为准返回 Ok（诊断通道不可用不得误报投递超时）；macOS 无
    /// drain 可等 → 直接 Ok（同断言跨平台恒真）
    #[test]
    fn jump_receipt_best_effort_when_drain_unavailable() {
        let st = state_with(
            vec![sess("s-cj", SessionStatus::Processing, 22)],
            FakeInjector::ok(),
        );
        let s = sess("s-cj", SessionStatus::Processing, 22);
        assert_eq!(
            super::super::confirm::await_jump_receipt(&st, &s, "插队确认消息"),
            Ok(()),
            "排空查询基础设施失败走 best-effort（以写入成功为准）"
        );
    }

    /// 契约/测试面 API 回归（session_stamp_hit 唯一消费者=测试模块——生产确认经
    /// confirm_probe 缝直调 content::read_session_messages，不经本函数）：本测覆盖
    /// 其复用 message_source 读路径的失败语义；读失败 = 未命中（诚实口径——确认
    /// 不足不伪装成功）
    #[test]
    fn session_stamp_hit_misses_when_read_fails() {
        // B2.3 复审后 state_with 的 message_source 默认由假注入器派生（成功页）；
        // 本测要覆盖「读失败语义」，就地覆盖为恒 Err 桩。
        let mut st = state_with(
            vec![sess("s-sh", SessionStatus::Waiting, 23)],
            FakeInjector::ok(),
        );
        st.message_source = Box::new(|_, _, _| Err("测试桩：读失败".to_string()));
        assert!(
            !super::super::confirm::session_stamp_hit(&st, "claude", "s-sh", "任意戳"),
            "读失败必须判未命中"
        );
    }

    /// B2.3 复审 Minor 2：**基线取页必须发生在注入动作之前**。
    /// 记录每次确认源调用时的假注入器写入条数——首次读必须是 0（注入前），
    /// 随后轮询才出现 >0（注入后）；顺序反了本测即红。
    #[test]
    fn confirm_baseline_page_read_happens_before_injection() {
        let fake = FakeInjector::ok();
        let mut st = state_with(
            vec![sess("s-before", SessionStatus::Idle, 251)],
            fake.clone(),
        );
        let reads: std::sync::Arc<std::sync::Mutex<Vec<usize>>> =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let make_source = || {
            let fake_for_reads = fake.clone();
            let reads_for_source = reads.clone();
            Box::new(
                move |_: &str,
                      _: &str,
                      _: usize|
                      -> Result<crate::remote::content::MessagesPage, String> {
                    reads_for_source
                        .lock()
                        .unwrap()
                        .push(fake_for_reads.recorded().len());
                    Ok(crate::remote::content::MessagesPage {
                        messages: Vec::new(),
                        truncated: false,
                        cwd: None,
                        older_before: None,
                        dsh_model_summary: None,
                        codex_saved_source: None,
                        pending_cards: Vec::new(),
                    })
                },
            ) as Box<crate::remote::content::MessageSourceFn>
        };
        st.message_source = make_source();
        st.confirm_source = make_source();
        st.store.with(|c| enq(c, "s-before", "基线先于注入的消息"));

        assert_eq!(
            flush_one_with(&st, "s-before", false, Some(60)),
            FlushOutcome::Submitted {
                confirm_floor_ts: Some(0),
                confirm_body: "基线先于注入的消息".to_string(),
                confirm_signature_enabled: false,
            },
            "空基线边界为 0，恒空复查页保持中性 Submitted，不能冒充已确认"
        );
        let reads = reads.lock().unwrap();
        assert!(!reads.is_empty(), "确认链必须取页（基线 + 轮询）");
        assert_eq!(
            reads[0], 0,
            "**首次取页（基线捕获）必须早于注入**：此时假注入器零写入"
        );
        assert!(
            reads.iter().any(|&count| count > 0),
            "注入后的轮询取页应看到假注入器的写入记录：{reads:?}"
        );
    }

    /// Critical 1：严格确认源读失败（Err）≠ 空页——基线不可用 → 等待窗后
    /// 中性 Submitted，即使展示源里能看到历史同文也不得确认/判失败。
    #[test]
    fn confirm_source_error_is_neutral_submitted_not_confirmed() {
        let fake = FakeInjector::ok();
        let mut st = state_with(
            vec![sess("s-cferr", SessionStatus::Idle, 252)],
            fake.clone(),
        );
        st.message_source = Box::new(|_, _, _| {
            Ok(crate::remote::content::MessagesPage {
                messages: vec![crate::remote::content::SessionMessage {
                    seq: 0,
                    role: "user".into(),
                    kind: "user".into(),
                    content: "历史同文".into(),
                    ts: Some(100),
                    tool_name: None,
                    tool_args: None,
                    collapsed: false,
                    event_id: None,
                    media: Vec::new(),
                    blocks: Vec::new(),
                }],
                truncated: false,
                cwd: None,
                older_before: None,
                dsh_model_summary: None,
                codex_saved_source: None,
                pending_cards: Vec::new(),
            })
        });
        st.confirm_source = Box::new(|_, _, _| Err("CONTENT_READ_FAILED: 读失败".to_string()));
        st.store.with(|c| enq(c, "s-cferr", "历史同文"));

        assert_eq!(
            flush_one_with(&st, "s-cferr", false, Some(60)),
            FlushOutcome::Submitted {
                confirm_floor_ts: None,
                confirm_body: "历史同文".to_string(),
                confirm_signature_enabled: false,
            },
            "基线不可用 → 中性 Submitted（不得确认、不得 Failed）"
        );
    }

    /// 修复轮 3 Critical 2：Submitted 回执携带**基线最大 user ts**（发送边界）。
    /// 基线页含历史 user ts=150 → floor=150，前端据此拒绝 `ts <= 150` 的落盘消息。
    #[test]
    fn confirm_floor_ts_is_carried_with_submitted_receipt() {
        let fake = FakeInjector::ok();
        let mut st = state_with(
            vec![sess("s-floor", SessionStatus::Idle, 253)],
            fake.clone(),
        );
        let reads = std::sync::atomic::AtomicUsize::new(0);
        st.confirm_source = Box::new(move |_, _, _| {
            let after_baseline = reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst) > 0;
            Ok(crate::remote::content::MessagesPage {
                messages: vec![crate::remote::content::SessionMessage {
                    seq: 0,
                    role: "user".into(),
                    kind: "user".into(),
                    content: "terminal wrote before submit".into(),
                    ts: Some(if after_baseline { 200 } else { 150 }),
                    tool_name: None,
                    tool_args: None,
                    collapsed: false,
                    event_id: None,
                    media: Vec::new(),
                    blocks: Vec::new(),
                }],
                truncated: false,
                cwd: None,
                older_before: None,
                dsh_model_summary: None,
                codex_saved_source: None,
                pending_cards: Vec::new(),
            })
        });
        st.store.with(|c| enq(c, "s-floor", "new body"));
        assert_eq!(
            flush_one_with(&st, "s-floor", false, Some(60)),
            FlushOutcome::Submitted {
                confirm_floor_ts: Some(150),
                confirm_body: "new body".to_string(),
                confirm_signature_enabled: false,
            },
            "Submitted 必须携带基线最大 user ts（发送边界）"
        );
    }

    #[test]
    fn source_failure_after_baseline_clears_final_receipt_floor() {
        let mut st = state_with(
            vec![sess("s-invalid", SessionStatus::Idle, 257)],
            FakeInjector::ok(),
        );
        let reads = std::sync::atomic::AtomicUsize::new(0);
        st.confirm_source = Box::new(move |_, _, _| {
            if reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                Ok(crate::remote::content::MessagesPage {
                    messages: vec![crate::remote::content::SessionMessage {
                        seq: 0,
                        role: "user".into(),
                        kind: "user".into(),
                        content: "old".into(),
                        ts: Some(150),
                        tool_name: None,
                        tool_args: None,
                        collapsed: false,
                        event_id: None,
                        media: Vec::new(),
                        blocks: Vec::new(),
                    }],
                    truncated: false,
                    cwd: None,
                    older_before: None,
                    dsh_model_summary: None,
                    codex_saved_source: None,
                    pending_cards: Vec::new(),
                })
            } else {
                Err("CONTENT_CODEX_PIN_CHANGED".into())
            }
        });
        st.store.with(|c| enq(c, "s-invalid", "new body"));
        let result = flush_one_with(&st, "s-invalid", false, Some(1));
        assert!(
            matches!(
                result,
                FlushOutcome::Submitted {
                    confirm_floor_ts: None,
                    ..
                }
            ),
            "{result:?}"
        );
    }

    /// 第一次读为注入前基线，后续轮询由用例按序提供页面。
    fn flush_with_confirm_pages(
        sid: &str,
        page: impl Fn(usize) -> crate::remote::content::MessagesPage + Send + Sync + 'static,
    ) -> FlushOutcome {
        let fake = FakeInjector::ok();
        let mut st = state_with(vec![sess(sid, SessionStatus::Idle, 259)], fake.clone());
        let reads = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let source_reads = reads.clone();
        st.confirm_source = Box::new(move |_, _, _| {
            Ok(page(
                source_reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst),
            ))
        });
        st.store.with(|c| enq(c, sid, "new body"));
        let outcome = flush_one_with(&st, sid, false, Some(510));
        assert!(
            reads.load(std::sync::atomic::Ordering::SeqCst) >= 3,
            "必须读到基线和至少两拍复查页"
        );
        assert_eq!(fake.recorded(), vec![(259, "new body".to_string())]);
        outcome
    }

    fn confirm_user_page(
        rows: &[(&str, Option<i64>)],
        truncated: bool,
    ) -> crate::remote::content::MessagesPage {
        crate::remote::content::MessagesPage {
            messages: rows
                .iter()
                .enumerate()
                .map(
                    |(seq, &(body, ts))| crate::remote::content::SessionMessage {
                        seq: seq as i64,
                        role: "user".into(),
                        kind: "user".into(),
                        content: body.into(),
                        ts,
                        tool_name: None,
                        tool_args: None,
                        collapsed: false,
                        event_id: None,
                        media: Vec::new(),
                        blocks: Vec::new(),
                    },
                )
                .collect(),
            truncated,
            cwd: None,
            older_before: None,
            dsh_model_summary: None,
            codex_saved_source: None,
            pending_cards: Vec::new(),
        }
    }

    #[test]
    fn truncated_followup_revokes_final_floor() {
        let result = flush_with_confirm_pages("s-trunc", |read| match read {
            0 => confirm_user_page(&[("old", Some(150))], false),
            // 截断尾窗内只见同文、没有时间戳，位置无法与基线比较。
            1 => confirm_user_page(&[("new body", None)], true),
            _ => confirm_user_page(&[("new body", Some(200))], false),
        });
        assert!(
            matches!(
                result,
                FlushOutcome::Submitted {
                    confirm_floor_ts: None,
                    ..
                }
            ),
            "{result:?}"
        );
    }

    #[test]
    fn ambiguous_then_unique_never_restores_confirmation_or_floor() {
        let result = flush_with_confirm_pages("s-ambiguous-then-unique", |read| match read {
            0 => confirm_user_page(&[("old", Some(100))], false),
            // 两条记录共享同一源位置；后续仅剩一条也无法追溯是哪一条。
            1 => confirm_user_page(&[("new body", Some(300)), ("new body", Some(300))], false),
            _ => confirm_user_page(&[("new body", Some(300))], false),
        });
        assert!(
            matches!(
                result,
                FlushOutcome::Submitted {
                    confirm_floor_ts: None,
                    ..
                }
            ),
            "{result:?}"
        );
    }

    #[test]
    fn repeated_body_at_distinct_timestamps_stays_unconfirmed() {
        let result = flush_with_confirm_pages("s-ambiguous-bodies", |read| match read {
            0 => confirm_user_page(&[("old", Some(100))], false),
            _ => confirm_user_page(&[("new body", Some(200)), ("new body", Some(300))], false),
        });
        assert!(
            matches!(
                result,
                FlushOutcome::Submitted {
                    confirm_floor_ts: Some(100),
                    ..
                }
            ),
            "{result:?}"
        );
    }

    #[test]
    fn early_unknown_then_unique_user_confirms() {
        let result = flush_with_confirm_pages("s-early-unknown", |read| match read {
            0 | 1 => confirm_user_page(&[("old", Some(100))], false),
            _ => confirm_user_page(&[("old", Some(100)), ("new body", Some(200))], false),
        });
        assert_eq!(result, FlushOutcome::Sent);
    }

    #[test]
    fn truncated_long_history_with_visible_boundary_and_unique_new_user_confirms() {
        let result = flush_with_confirm_pages("s-long-history", |read| {
            let limit = super::super::confirm::PROBE_BASELINE_MESSAGE_LIMIT as i64;
            let mut rows: Vec<_> = (1..=limit).map(|ts| ("old", Some(ts))).collect();
            if read >= 2 {
                rows.remove(0);
                rows.push(("new body", Some(limit + 1)));
            }
            confirm_user_page(&rows, true)
        });
        assert_eq!(result, FlushOutcome::Sent);
    }

    #[test]
    fn baseline_keeps_older_than_fifty_user_bodies() {
        let mut st = state_with(
            vec![sess("s-51", SessionStatus::Idle, 258)],
            FakeInjector::ok(),
        );
        st.confirm_source = Box::new(|_, _, _| {
            Ok(crate::remote::content::MessagesPage {
                messages: (0..60)
                    .map(|i| crate::remote::content::SessionMessage {
                        seq: i,
                        role: "user".into(),
                        kind: "user".into(),
                        content: format!("body {i}"),
                        ts: Some(i + 1),
                        tool_name: None,
                        tool_args: None,
                        collapsed: false,
                        event_id: None,
                        media: Vec::new(),
                        blocks: Vec::new(),
                    })
                    .collect(),
                truncated: false,
                cwd: None,
                older_before: None,
                dsh_model_summary: None,
                codex_saved_source: None,
                pending_cards: Vec::new(),
            })
        });
        st.store.with(|c| enq(c, "s-51", "body 0"));
        let result = flush_one_with(&st, "s-51", false, Some(1));
        assert!(
            matches!(
                result,
                FlushOutcome::Submitted {
                    confirm_floor_ts: None,
                    ..
                }
            ),
            "{result:?}"
        );
    }

    /// 修复轮 5 Important 3：基线已存在同文 → 即使证据只到 Unknown，也不得下发
    /// 可用 floor（前端不认领）。
    #[test]
    fn confirm_floor_is_none_when_baseline_has_same_body() {
        let fake = FakeInjector::ok();
        let mut st = state_with(
            vec![sess("s-samefloor", SessionStatus::Idle, 256)],
            fake.clone(),
        );
        st.confirm_source = Box::new(|_, _, _| {
            Ok(crate::remote::content::MessagesPage {
                messages: vec![crate::remote::content::SessionMessage {
                    seq: 0,
                    role: "user".into(),
                    kind: "user".into(),
                    content: "same body".into(),
                    ts: Some(150),
                    tool_name: None,
                    tool_args: None,
                    collapsed: false,
                    event_id: None,
                    media: Vec::new(),
                    blocks: Vec::new(),
                }],
                truncated: false,
                cwd: None,
                older_before: None,
                dsh_model_summary: None,
                codex_saved_source: None,
                pending_cards: Vec::new(),
            })
        });
        st.store.with(|c| enq(c, "s-samefloor", "same body"));
        assert_eq!(
            flush_one_with(&st, "s-samefloor", false, Some(60)),
            FlushOutcome::Submitted {
                confirm_floor_ts: None,
                confirm_body: "same body".to_string(),
                confirm_signature_enabled: false,
            },
            "基线已有同文 → floor 必须 null（前端不自动清稿）"
        );
    }

    /// 没有可定位的 user 时不能给出边界。有工具消息却无 user，或截断后
    /// 只剩无时间戳的 user，均无法证明最新 user 的位置。
    #[test]
    fn confirm_floor_is_none_when_history_incomparable_or_truncated() {
        let cases = [
            // 有消息但无 user → 不可比
            (
                vec![crate::remote::content::SessionMessage {
                    seq: 0,
                    role: "assistant".into(),
                    kind: "assistant".into(),
                    content: "tool only".into(),
                    ts: Some(100),
                    tool_name: None,
                    tool_args: None,
                    collapsed: false,
                    event_id: None,
                    media: Vec::new(),
                    blocks: Vec::new(),
                }],
                false,
            ),
            // 截断后只剩无时间戳的 user，无法取得最新源位置。
            (
                vec![crate::remote::content::SessionMessage {
                    seq: 0,
                    role: "user".into(),
                    kind: "user".into(),
                    content: "visible user".into(),
                    ts: None,
                    tool_name: None,
                    tool_args: None,
                    collapsed: false,
                    event_id: None,
                    media: Vec::new(),
                    blocks: Vec::new(),
                }],
                true,
            ),
        ];
        for (messages, truncated) in cases {
            let fake = FakeInjector::ok();
            let mut st = state_with(
                vec![sess("s-floornone", SessionStatus::Idle, 254)],
                fake.clone(),
            );
            st.confirm_source = Box::new(move |_, _, _| {
                Ok(crate::remote::content::MessagesPage {
                    messages: messages.clone(),
                    truncated,
                    cwd: None,
                    older_before: None,
                    dsh_model_summary: None,
                    codex_saved_source: None,
                    pending_cards: Vec::new(),
                })
            });
            st.store.with(|c| enq(c, "s-floornone", "body"));
            assert_eq!(
                flush_one_with(&st, "s-floornone", false, Some(60)),
                FlushOutcome::Submitted {
                    confirm_floor_ts: None,
                    confirm_body: "body".to_string(),
                    confirm_signature_enabled: false,
                },
                "不可证明的 floor 必须为 None（truncated={truncated}）"
            );
        }
    }

    /// flush_one 端到端确认分诊（A1 主回执闭环 + D7/T3 判据收紧 + B2.3）：
    /// 注入 Ok + 消息页恒空（小超时覆盖，无 5s 慢测）——**跨平台**：页面无新增
    /// user 正文 → 屏读分诊（Windows 无滞留 / macOS 无屏读 = 读不到证据）→
    /// `Submitted` 中性：行 mark_sent 消费退出 pending（消息已在 TUI 手里，重投
    /// 即双发）、审计 action=flush result=unconfirmed 与确认送达/确认失败三分、
    /// 不落 failed_reason。注入确实发生的前提自证。入队/断言全走 st.store 同一内存库。
    /// **B2.3 复审后**：state_with 的两个读源默认会随注入增长（会确认），
    /// 本测就地覆盖展示源与严格确认源为恒空页，保持「未确认分诊」的测试意图。
    #[test]
    fn flush_one_end_to_end_unconfirmed_triage() {
        let fake = FakeInjector::ok();
        let mut st = state_with_probe(
            vec![sess("s-e2f", SessionStatus::Idle, 24)],
            fake.clone(),
            std::sync::Arc::new(|_, _, _| false),
        );
        let empty_source = || {
            Box::new(
                |_: &str,
                 _: &str,
                 _: usize|
                 -> Result<crate::remote::content::MessagesPage, String> {
                    Ok(crate::remote::content::MessagesPage {
                        messages: Vec::new(),
                        truncated: false,
                        cwd: None,
                        older_before: None,
                        dsh_model_summary: None,
                        codex_saved_source: None,
                        pending_cards: Vec::new(),
                    })
                },
            ) as Box<crate::remote::content::MessageSourceFn>
        };
        st.message_source = empty_source();
        st.confirm_source = empty_source();
        let item_id = st.store.with(|c| enq(c, "s-e2f", "端到端确认消息"));

        let outcome = flush_one_with(&st, "s-e2f", false, Some(60));
        assert_eq!(
            fake.recorded(),
            vec![(24, "端到端确认消息".to_string())],
            "前提自证：注入确实发生（分诊发生在注入成功之后）"
        );
        assert_eq!(
            outcome,
            FlushOutcome::Submitted {
                confirm_floor_ts: Some(0),
                confirm_body: "端到端确认消息".to_string(),
                confirm_signature_enabled: false,
            },
            "无新增 user 证据 → 已投递未确认（中性非失败，跨平台一致）"
        );
        let (failed_reason, sent_at) = st.store.with(|c| {
            let row = inject_queue::get_conn(c, item_id).unwrap();
            (row.failed_reason, row.sent_at)
        });
        assert_eq!(
            failed_reason, None,
            "Submitted 非失败：不落 failed_reason（不诱导重试）"
        );
        assert!(
            sent_at.is_some(),
            "Submitted 行 mark_sent 消费（退出 pending，防 flush 循环重投 = 双发）"
        );
        let audits = st.store.with(|c| write_audit::recent_conn(c, 10));
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0].action, "flush");
        assert_eq!(
            audits[0].result, "unconfirmed",
            "审计单列 unconfirmed：不冒充确认成功（ok）也不冒充失败（failed:e）"
        );
        assert!(
            st.store
                .with(|c| inject_queue::next_pending_conn(c, "s-e2f"))
                .is_none(),
            "行退出 pending（Submitted 防重投，不残留）"
        );
    }

    /// settle 的 Submitted 落账（D7/T3，跨平台纯核）：mark_sent 消费 + 审计
    /// action=flush result=unconfirmed——「确认送达 ok / 已投递未确认 unconfirmed /
    /// 确认失败 failed:e」三分，不冒充成功也不冒充失败；settle 返回 Ok（非失败）
    #[test]
    fn settle_submitted_marks_sent_and_audits_unconfirmed() {
        let c = mem();
        enq(&c, "s-sub", "已投递未确认消息");
        let fake = FakeInjector::ok();
        let st = state_with(vec![sess("s-sub", SessionStatus::Waiting, 35)], fake);
        let item = inject_queue::next_pending_conn(&c, "s-sub").unwrap();
        // R01 轮 3：sent 落账需要本次认领 token——夹具先在同一连接上占位
        let token = inject_queue::claim_dispatch_reserved_conn(&c, item.id, 1500)
            .unwrap()
            .expect("夹具占位");

        assert!(
            settle(
                &c,
                &st,
                &item,
                false,
                FlushOutcome::Submitted {
                    confirm_floor_ts: None,
                    confirm_body: String::new(),
                    confirm_signature_enabled: false,
                },
                Some(token.as_str()),
            )
            .is_ok(),
            "Submitted 非失败（settle Ok）"
        );
        let row = inject_queue::get_conn(&c, item.id).unwrap();
        assert!(
            row.sent_at.is_some(),
            "mark_sent 消费（行退出 pending，防重投 = 双发）"
        );
        assert_eq!(row.failed_reason, None, "非失败不落 failed_reason");
        let audits = write_audit::recent_conn(&c, 10);
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0].action, "flush");
        assert_eq!(audits[0].result, "unconfirmed");
        assert!(
            inject_queue::next_pending_conn(&c, "s-sub").is_none(),
            "Submitted 行退出 pending（flush 循环不重投）"
        );
    }

    /// 时序锁：注入 Err 短路确认——记录型 probe 在注入失败路径上零调用
    /// （确认只在注入成功后起跑，FakeInjector 调用记录自证注入确已尝试）
    #[test]
    fn inject_failure_short_circuits_confirm_probe() {
        let probe_calls: std::sync::Arc<std::sync::Mutex<Vec<(String, String, String)>>> =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let cap = probe_calls.clone();
        let st = state_with_probe(
            vec![sess("s-sc", SessionStatus::Idle, 25)],
            FakeInjector::failing("定位终端失败：pid 不存在"),
            std::sync::Arc::new(move |t: &str, s: &str, stamp: &str| {
                cap.lock()
                    .unwrap()
                    .push((t.to_string(), s.to_string(), stamp.to_string()));
                true
            }),
        );
        let item_id = st.store.with(|c| enq(c, "s-sc", "时序锁消息"));

        assert!(
            matches!(flush_one(&st, "s-sc", false), FlushOutcome::Failed(_)),
            "注入失败必须返回 Failed（P1-4 五态上抛）"
        );
        assert!(
            probe_calls.lock().unwrap().is_empty(),
            "注入失败必须短路确认（probe 零调用——时序锁）"
        );
        let sent_at = st
            .store
            .with(|c| inject_queue::get_conn(c, item_id).unwrap().sent_at);
        assert_eq!(sent_at, None, "注入失败不得落 sent_at");
        let audits = st.store.with(|c| write_audit::recent_conn(c, 10));
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0].action, "fail");
        assert_eq!(audits[0].result, "failed:定位终端失败：pid 不存在");
    }

    /// 插队端到端不消费 confirm_probe（best-effort 恒 Sent）：probe 恒 false 也不得
    /// 把插队投递打成失败。F03 后用**可输入态**（运行中的 Esc 前置路径已收窄为
    /// 「证实停止才注入」，不再以本测为语义载体）
    #[test]
    fn jump_delivery_ignores_confirm_probe() {
        let fake = FakeInjector::ok();
        let st = state_with_probe(
            vec![sess("s-jp", SessionStatus::Idle, 26)],
            fake.clone(),
            std::sync::Arc::new(|_, _, _| false),
        );
        let item_id = st.store.with(|c| enq(c, "s-jp", "插队端到端消息"));

        assert_eq!(
            flush_one(&st, "s-jp", true),
            FlushOutcome::Sent,
            "插队确认 best-effort：probe 恒 false 不得改写投递结论"
        );
        let sent_at = st
            .store
            .with(|c| inject_queue::get_conn(c, item_id).unwrap().sent_at);
        assert!(sent_at.is_some(), "插队照常 mark_sent");
        let audits = st.store.with(|c| write_audit::recent_conn(c, 10));
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0].action, "jump");
        assert_eq!(audits[0].result, "ok");
    }

    /// 收尾批 P2（jump 守卫内 still_pending 复查抽函数）：flush_given_if_pending
    /// 两分支——①条目仍 pending → Sent 且注入发生；②条目已被消费（先 mark_sent）
    /// → Deferred 且注入零发生（复查缺失即对已 sent 行再注入=双投，本测是防线钉）。
    /// 调用形态对齐端点闭包：先取 in-flight 守卫，再进复查+投递内核
    #[test]
    fn jump_deliver_under_guard() {
        // ① 条目仍 pending → Sent + 注入 + mark_sent
        let fake = FakeInjector::ok();
        let st = state_with(vec![sess("s-jg", SessionStatus::Idle, 40)], fake.clone());
        let item_id = st.store.with(|c| enq(c, "s-jg", "守卫下投递消息"));
        let item = st
            .store
            .with(|c| inject_queue::get_conn(c, item_id))
            .expect("入队行必须可取");
        let _guard = try_acquire_inflight("s-jg").expect("空闲会话必须取到守卫");
        assert_eq!(
            flush_given_if_pending(&st, &item, true),
            FlushOutcome::Sent,
            "仍 pending 必须照发（jump 插队语义）"
        );
        drop(_guard);
        assert_eq!(
            fake.recorded(),
            vec![(40u32, "守卫下投递消息".to_string())],
            "注入必须真实发生"
        );
        let sent_at = st
            .store
            .with(|c| inject_queue::get_conn(c, item_id).unwrap().sent_at);
        assert!(sent_at.is_some(), "Sent 落 mark_sent");

        // ② 条目已被消费（先 mark_sent，模拟间隙内 flush 循环已投递）→ Deferred
        // 且注入零发生
        let fake2 = FakeInjector::ok();
        let st2 = state_with(vec![sess("s-jg2", SessionStatus::Idle, 41)], fake2.clone());
        let item2_id = st2.store.with(|c| enq(c, "s-jg2", "已被消费消息"));
        st2.store.with(|c| {
            let token = inject_queue::claim_dispatch_reserved_conn(
                c,
                item2_id,
                chrono::Utc::now().timestamp_millis(),
            )
            .unwrap()
            .expect("夹具占位");
            inject_queue::mark_sent_conn(c, item2_id, chrono::Utc::now().timestamp_millis(), &token)
                .unwrap()
        });
        let item2 = st2
            .store
            .with(|c| inject_queue::get_conn(c, item2_id))
            .expect("已消费行仍可取（行保留作审计痕迹）");
        let _guard2 = try_acquire_inflight("s-jg2").expect("空闲会话必须取到守卫");
        assert_eq!(
            flush_given_if_pending(&st2, &item2, true),
            FlushOutcome::Deferred,
            "已被消费的条目必须让位（端点按 queued/position=0 回执）"
        );
        drop(_guard2);
        assert!(
            fake2.recorded().is_empty(),
            "已消费条目零注入（双投防线的存在意义）"
        );
    }

    // ==== 队列生命周期（裁决 19 停服冻结 + P2-5 对账/兜底 + P1-4 五态上抛） ====

    /// 裁决 19（停止远程 = 冻结队列）：spawn_flush_loop 后 FLUSH_LOOP_HANDLE 槽 live；
    /// abort_flush_loop 后槽空；重复 abort 幂等无害（槽空 take 得 None）。
    /// Important 4：全程持 LOOP_HANDLE_TEST_LOCK——remote::mod 两个真实调
    /// abort_flush_loop 的 stop_server_core 内核测试同锁串行化（同一全局槽，并行会
    /// 假红），删除重试启发式、确定性优先
    #[test]
    fn stop_freezes_flush_loop() {
        let _serial = LOOP_HANDLE_TEST_LOCK.lock().unwrap();
        let st = std::sync::Arc::new(state_with(
            vec![sess("s-frz", SessionStatus::Idle, 30)],
            FakeInjector::ok(),
        ));
        spawn_flush_loop(st.clone());
        assert!(
            flush_loop_handle_is_live(&FLUSH_LOOP_HANDLE.lock().unwrap()),
            "spawn 后句柄槽必须 live"
        );
        abort_flush_loop();
        assert!(
            FLUSH_LOOP_HANDLE.lock().unwrap().is_none(),
            "abort 后句柄槽必须清空（冻结队列：投递循环随服务同停）"
        );
        // 幂等：重复调用无害
        abort_flush_loop();
        assert!(FLUSH_LOOP_HANDLE.lock().unwrap().is_none());
    }

    /// P2-5 启动对账：重启前遗留 pending（会话现为完成态 Idle）→ reconcile_once
    /// 逐会话补投——行 mark_sent + 审计 action=flush（与常规跃迁投递同内核同落账口径，
    /// 数据同源经 flush_one → try_flush → session_source）
    #[test]
    fn reconcile_flushes_pending_on_restart_like_state() {
        let fake = FakeInjector::ok();
        let st = std::sync::Arc::new(state_with(
            vec![sess_completed("s-rec", SessionStatus::Idle, 31)],
            fake.clone(),
        ));
        let item_id = st.store.with(|c| enq(c, "s-rec", "重启遗留消息"));

        reconcile_once(&st);

        assert_eq!(
            fake.recorded(),
            vec![(31u32, "重启遗留消息".to_string())],
            "对账必须真实补投（不得绕过注入源自立投递）"
        );
        let row = st
            .store
            .with(|c| inject_queue::get_conn(c, item_id))
            .expect("对账后行应保留（审计痕迹）");
        assert!(row.sent_at.is_some(), "对账补投必须 mark_sent");
        let audits = st.store.with(|c| write_audit::recent_conn(c, 10));
        assert_eq!(audits.len(), 1, "对账补投恰一条审计");
        assert_eq!(
            audits[0].action, "flush",
            "对账审计与常规跃迁同口径（action=flush）"
        );
        assert_eq!(audits[0].result, "ok");
    }

    /// 灰2 周期兜底门控（P2-5 计数门守宪法扫描预算）：pending=0 → sweep_if_pending
    /// 在纯 SQL 计数门直接短路——零 flush 零解析（假 session_source 零消费）
    #[test]
    fn periodic_sweep_gated_by_pending_count() {
        let fake = FakeInjector::ok();
        let st = std::sync::Arc::new(state_with(
            vec![sess("s-swp", SessionStatus::Idle, 32)],
            fake.clone(),
        ));

        sweep_if_pending(&st);

        assert!(
            fake.recorded().is_empty(),
            "pending=0 计数门必须跳过（不得触发任何 flush）：{:?}",
            fake.recorded()
        );
    }

    /// 灰2/P2-5 周期兜底正向（评审 Minor 9）：pending>0 → 计数门放行 → reconcile
    /// 补投成功——注入器收到消息、行 mark_sent、审计 action=flush（与启动对账同内核）
    #[test]
    fn periodic_sweep_flushes_when_pending_present() {
        let fake = FakeInjector::ok();
        let st = std::sync::Arc::new(state_with(
            vec![sess_completed("s-swp2", SessionStatus::Idle, 34)],
            fake.clone(),
        ));
        st.store.with(|c| enq(c, "s-swp2", "兜底补投消息"));

        sweep_if_pending(&st);

        assert_eq!(
            fake.recorded(),
            vec![(34u32, "兜底补投消息".to_string())],
            "pending>0 计数门必须放行（补投经 flush_one 同源内核）"
        );
        let audits = st.store.with(|c| write_audit::recent_conn(c, 10));
        assert_eq!(audits.len(), 1, "兜底补投恰一条审计");
        assert_eq!(audits[0].action, "flush");
        assert_eq!(audits[0].result, "ok");
    }

    /// P1-4 五态上抛（flush_one 薄壳透传内核结论）：黄态 → Deferred；会话消失 →
    /// Suspended（两态行均保持 pending 不落账；delivered/submitted/queued/failed
    /// 的端点映射在 server.rs 端点测试覆盖）
    #[test]
    fn flush_outcome_passthrough() {
        // 黄态（Processing）常规路径 → Deferred
        let st = state_with(
            vec![sess("s-pd", SessionStatus::Processing, 33)],
            FakeInjector::ok(),
        );
        st.store.with(|c| enq(c, "s-pd", "黄态消息"));
        assert_eq!(flush_one(&st, "s-pd", false), FlushOutcome::Deferred);
        assert!(
            st.store
                .with(|c| inject_queue::next_pending_conn(c, "s-pd"))
                .is_some(),
            "Deferred 行保持 pending（等下个可输入态事件）"
        );
        assert!(
            st.store
                .with(|c| write_audit::recent_conn(c, 10))
                .is_empty(),
            "Deferred 不落账不写审计（评审 Minor 9：挂起/等待非终态）"
        );

        // 会话消失（空快照）→ Suspended
        let st2 = state_with(vec![], FakeInjector::ok());
        st2.store.with(|c| enq(c, "s-gone2", "消失消息"));
        assert_eq!(flush_one(&st2, "s-gone2", false), FlushOutcome::Suspended);
        assert!(
            st2.store
                .with(|c| inject_queue::next_pending_conn(c, "s-gone2"))
                .is_some(),
            "Suspended 行保持 pending（红·中断挂起，W2）"
        );
        assert!(
            st2.store
                .with(|c| write_audit::recent_conn(c, 10))
                .is_empty(),
            "Suspended 不落账不写审计（红·中断非终态）"
        );
    }

    // ==== 批次丙 T9：打断式插队（Esc 优先序 + 降级面） ====

    /// T9 主路径（F03 硬门收紧后）：**运行中** + jump + claude → Esc 先注入、等屏读
    /// 证实回合已停（会话状态转可输入）、目标未变 → 正文后注入（序断言 + 恰一次）。
    #[test]
    fn interrupt_jump_sends_esc_before_text_after_confirmed_stop() {
        let live = live_sessions(vec![sess("s-int", SessionStatus::Processing, 4242)]);
        let inj = FakeInjector::ok_with_key_hook({
            let live = live.clone();
            std::sync::Arc::new(move |key: &str| {
                if key == "esc" {
                    // 模拟真实终端：Esc 生效 → watcher 观察到会话回到可输入态
                    set_status(&live, "s-int", SessionStatus::Waiting);
                }
            })
        });
        let st = std::sync::Arc::new(state_full_plain(live.clone(), inj.clone()));
        st.store.with(|c| enq(c, "s-int", "插队消息"));
        let (mode, _queue) = scripted(vec![
            frame(real_frames::BUSY),
            frame(real_frames::IDLE),
            frame(real_frames::IDLE),
        ]);
        assert_eq!(
            flush_one_scripted(&st, "s-int", true, mode),
            FlushOutcome::Sent,
            "Stopped + 目标未变 → 照常投递并消费"
        );
        let ops = inj.ops();
        assert_eq!(ops.len(), 2, "应有两次操作：Esc 键 + 正文注入");
        assert_eq!(ops[0], "key:esc", "**Esc 必须先于正文**（先中断再投递）");
        assert!(ops[1].starts_with("text:"), "正文注入在后: {ops:?}");
        assert!(ops[1].contains("插队消息"));
    }

    /// T9 边界①：**空闲态** + jump → 不注入 Esc（无需打断，避免误中断空闲会话）
    #[test]
    fn interrupt_jump_skips_esc_when_idle() {
        let inj = FakeInjector::ok();
        let st = state_with(vec![sess("s-idle", SessionStatus::Idle, 4243)], inj.clone());
        st.store.with(|c| enq(c, "s-idle", "普通消息"));
        assert_eq!(flush_one(&st, "s-idle", true), FlushOutcome::Sent);
        let ops = inj.ops();
        assert_eq!(ops.len(), 1, "空闲态不应有 Esc: {ops:?}");
        assert!(ops[0].starts_with("text:"));
    }

    /// **可输入态**的三家键序路由锁（运行中路径另见下面的 steer/停止判据硬门用例）：
    /// - codex = `draft → tab → esc`（无提交回车）；
    /// - kimi = 仅 `text`（排队制，无任何控制键）；
    /// - opencode = **零按键**（运行中无停止判据 → `stop_unverifiable` Held；不再
    ///   「Esc 打断+直插」）。
    ///
    /// 还原动作（变异）：把 [`crate::inject::mode::jump_sequence`] 任一格改回旧值
    /// （如 codex 走 claude 的 esc-first / kimi 发 Esc）→ 本测试的 ops 序断言先红。
    #[test]
    fn jump_sequence_routes_per_tool() {
        // codex 可输入态：draft（无回车）→ tab → esc
        let inj = FakeInjector::ok();
        let mut s = sess("s-cx", SessionStatus::Idle, 4260);
        s.agent_type = AgentType::Codex;
        let st = state_with(vec![s], inj.clone());
        st.store.with(|c| {
            inject_queue::enqueue_conn(c, "s-cx", "codex", "dev-1", "测试设备", "codex 插队", 1000)
        });
        assert_eq!(flush_one(&st, "s-cx", true), FlushOutcome::Sent);
        assert_eq!(
            inj.ops(),
            vec![
                "draft:codex 插队".to_string(),
                "key:tab".to_string(),
                "key:esc".to_string(),
            ],
            "codex 键序必须是 打字(草稿)→Tab→Esc×1（无提交回车）"
        );

        // opencode 运行中：无停止判据 → **零按键** Held（repair②）
        let inj2 = FakeInjector::ok();
        let mut s2 = sess("s-oc", SessionStatus::Processing, 4261);
        s2.agent_type = AgentType::OpenCode;
        let st2 = state_with(vec![s2], inj2.clone());
        st2.store.with(|c| {
            crate::database::dao::opencode_action_arbitration::enqueue_without_id(
                c,
                "dev-1",
                "s-oc",
                "opencode",
                "测试设备",
                "opencode 插队",
            )
            .unwrap()
        });
        // 退役后兼容策略不可授权，队列必须保留且零注入。
        let error = crate::services::opencode_native::policy::write_policy(
            &st2.store,
            crate::services::opencode_native::policy::OpenCodeInteractionPolicy::LegacyCompatible,
        )
        .unwrap_err();
        assert_eq!(error.code, "OC_LEGACY_DISABLED");
        assert_eq!(flush_one(&st2, "s-oc", true), FlushOutcome::Deferred);
        assert!(inj2.ops().is_empty());
        st2.store.with(|c| {
            let pending = inject_queue::pending_for_session_conn(c, "s-oc");
            assert_eq!(pending.len(), 1);
            assert_eq!(pending[0].content, "opencode 插队");
        });

        // kimi 可输入态：仅正文（排队制，无 Esc/Tab）；无运行中回合 → Sent
        let inj3 = FakeInjector::ok();
        let mut s3 = sess("s-km", SessionStatus::Idle, 4262);
        s3.agent_type = AgentType::Kimi;
        let st3 = state_with(vec![s3], inj3.clone());
        st3.store.with(|c| {
            inject_queue::enqueue_conn(c, "s-km", "kimi", "dev-1", "测试设备", "kimi 插队", 1000)
        });
        assert_eq!(
            flush_one(&st3, "s-km", true),
            FlushOutcome::Sent,
            "kimi 可输入态直达语义不变"
        );
        assert_eq!(
            inj3.ops(),
            vec!["text:kimi 插队".to_string()],
            "kimi 不得注入任何控制键（排队制）"
        );
    }

    /// **F03 repair①：运行中 codex 无已验证原生 steer → 任何写入前 Held**
    /// （不写草稿、不按 Tab/Esc、不注入正文、行 held）。
    #[test]
    fn running_codex_jump_holds_without_any_write() {
        let inj = FakeInjector::ok();
        let mut s = sess("s-cxr", SessionStatus::Processing, 4263);
        s.agent_type = AgentType::Codex;
        let st = state_with(vec![s], inj.clone());
        st.store.with(|c| {
            inject_queue::enqueue_conn(
                c,
                "s-cxr",
                "codex",
                "dev-1",
                "测试设备",
                "codex 运行中插队",
                1000,
            )
        });
        assert_eq!(
            flush_one(&st, "s-cxr", true),
            FlushOutcome::Held(HELD_REASON_STEER_UNVERIFIED.to_string())
        );
        assert!(
            inj.ops().is_empty(),
            "任何写入前 Held（实际 {:?}）",
            inj.ops()
        );
        assert!(inj.recorded().is_empty(), "正文零注入");
        assert_eq!(
            held_reason_of(&st, "s-cxr", "codex 运行中插队").as_deref(),
            Some(HELD_REASON_STEER_UNVERIFIED)
        );
        assert!(
            pending_contents(&st, "s-cxr").is_empty(),
            "held 不属于 pending"
        );
    }

    /// **F03 repair①：运行中 kimi 排队制也不是已验证原生 steer → Held**
    #[test]
    fn running_kimi_jump_holds_without_any_write() {
        let inj = FakeInjector::ok();
        let mut s = sess("s-kmr", SessionStatus::Processing, 4264);
        s.agent_type = AgentType::Kimi;
        let st = state_with(vec![s], inj.clone());
        st.store.with(|c| {
            inject_queue::enqueue_conn(
                c,
                "s-kmr",
                "kimi",
                "dev-1",
                "测试设备",
                "kimi 运行中插队",
                1000,
            )
        });
        assert_eq!(
            flush_one(&st, "s-kmr", true),
            FlushOutcome::Held(HELD_REASON_STEER_UNVERIFIED.to_string())
        );
        assert!(
            inj.ops().is_empty(),
            "不得注入任何键/正文（实际 {:?}）",
            inj.ops()
        );
        assert_eq!(
            held_reason_of(&st, "s-kmr", "kimi 运行中插队").as_deref(),
            Some(HELD_REASON_STEER_UNVERIFIED)
        );
    }

    /// **F03 repair②：无屏读能力的 claude 不得先按 Esc**（零按键直接 Held）。
    /// 本测用 `screen_probe = None`（非 Windows 真实形态）——生产路径必须预判
    /// 「按了也无法证明停」，不能先中断用户回合再说无法验证。
    #[test]
    fn running_claude_without_screen_capability_holds_without_esc() {
        let inj = FakeInjector::ok();
        let st = state_with(
            vec![sess("s-noscreen", SessionStatus::Processing, 4265)],
            inj.clone(),
        );
        st.store.with(|c| enq(c, "s-noscreen", "无屏读不得按 Esc"));
        assert_eq!(
            flush_one(&st, "s-noscreen", true),
            FlushOutcome::Held(HELD_REASON_STOP_UNVERIFIABLE.to_string())
        );
        assert!(
            inj.ops().is_empty(),
            "无停止判据必须在 Esc 之前收口（实际 {:?}）",
            inj.ops()
        );
        assert_eq!(
            held_reason_of(&st, "s-noscreen", "无屏读不得按 Esc").as_deref(),
            Some(HELD_REASON_STOP_UNVERIFIABLE)
        );
    }

    /// **Task 9 B3 复审 round 2（Important 3）**：macOS 屏读底座接入后
    /// `screen_probe` 已能返回 `Some`，但 Claude 插队 Esc 写路径尚无独立实机
    /// 验证（Task 10）——生产模式必须保持保守：**屏读能力可用 ≠ 可以发 Esc**。
    /// 白名单为空时即使屏读成功也不得写任何键，行零按键 Held(stop_unverifiable)。
    #[test]
    #[cfg(target_os = "macos")]
    fn running_claude_on_macos_holds_without_esc_even_when_screen_probe_succeeds() {
        set_macos_esc_verified_for_test(None);
        let inj = FakeInjector::ok();
        let mut st = state_with(
            vec![sess("s-macos-screen", SessionStatus::Processing, 4266)],
            inj.clone(),
        );
        // 屏读能力可用（生产 macos_console 接入后的形态）——旧实现会据此放行 Esc。
        st.screen_probe = std::sync::Arc::new(|_, _| Some(vec!["  esc to interrupt".to_string()]));
        st.store
            .with(|c| enq(c, "s-macos-screen", "macOS 白名单未开不得按 Esc"));
        assert_eq!(
            flush_one(&st, "s-macos-screen", true),
            FlushOutcome::Held(HELD_REASON_STOP_UNVERIFIABLE.to_string()),
            "macOS 白名单为空时不得因屏读 Some 就发 Esc"
        );
        assert!(
            inj.ops().is_empty(),
            "白名单未开必须零按键（实际 {:?}）",
            inj.ops()
        );
        assert_eq!(
            held_reason_of(&st, "s-macos-screen", "macOS 白名单未开不得按 Esc").as_deref(),
            Some(HELD_REASON_STOP_UNVERIFIABLE)
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_ordinary_claude_text_requires_bound_target_without_stale_approval() {
        // 两个显式入口共用此判据，jump 不再绕开绑定复核。
        for status in [
            SessionStatus::Idle,
            SessionStatus::Finished,
            SessionStatus::Waiting,
        ] {
            assert!(macos_ordinary_claude_needs_target(
                "claude", false, &status, true
            ));
            assert_eq!(
                macos_ordinary_claude_needs_target("claude", true, &status, true),
                matches!(status, SessionStatus::Idle | SessionStatus::Finished)
            );
            assert!(!macos_ordinary_claude_needs_target(
                "claude", false, &status, false
            ));
            assert!(!macos_ordinary_claude_needs_target(
                "codex", false, &status, true
            ));
        }
        for status in [
            SessionStatus::Processing,
            SessionStatus::Thinking,
            SessionStatus::Compacting,
        ] {
            assert!(!macos_ordinary_claude_needs_target(
                "claude", false, &status, true
            ));
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn claude_stop_rejects_same_directory_ambiguous_process() {
        let a = sess_completed("cli-a", SessionStatus::Processing, 123);
        let mut b = a.clone();
        b.id = "cli-b".into();
        b.pid = 124;
        assert!(claude_target_unambiguous(std::slice::from_ref(&a), &a));
        assert!(!claude_target_unambiguous(&[a.clone(), b], &a));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_idle_claude_send_and_jump_hold_without_bound_target() {
        struct BoundOnly;
        impl Injector for BoundOnly {
            fn requires_bound_target(&self) -> bool {
                true
            }
            fn locate_and_inject(&self, _: u32, _: &str) -> Result<(), String> {
                panic!("空闲 Claude 不得绕过目标绑定")
            }
            fn locate_and_send_key_inner(&self, _: u32, _: &str) -> Result<(), String> {
                panic!("空闲 Claude 不得发送按键")
            }
        }
        // 扫描仍黄、日志已结束：必须进入原目标复核，第二拍失去证据即零写保留。
        for jump in [false, true] {
            use crate::inject::macos_console::{MacTerminalHost, ScreenReadTarget, TargetIdentity};
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path().join(".claude/projects/test");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("lagging.jsonl"),
                r#"{"sessionId":"lagging","type":"system","subtype":"turn_duration"}
"#,
            )
            .unwrap();
            let mut st = state_with(
                vec![sess("lagging", SessionStatus::Processing, 4268)],
                std::sync::Arc::new(BoundOnly),
            );
            let home = tmp.path().to_str().unwrap().to_owned();
            st.home_source = Box::new(move || Some(home.clone()));
            let reads = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let counter = reads.clone();
            st.screen_probe = std::sync::Arc::new(move |_, pid| {
                if counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst) > 0 {
                    return None;
                }
                let tty = "/dev/ttys099".to_string();
                assert!(ScreenReadTarget::record_synthetic(
                    pid,
                    ScreenReadTarget {
                        identity: TargetIdentity {
                            tty: tty.clone(),
                            start: "fixture".into(),
                            foreground: true
                        },
                        host: MacTerminalHost::TerminalApp { tty }
                    }
                ));
                Some(
                    include_str!("../../../tests/fixtures/claude-idle-macos-named.txt")
                        .lines()
                        .map(str::to_string)
                        .collect(),
                )
            });
            let id = st.store.with(|c| enq(c, "lagging", "不可投递"));
            let item = st.store.with(|c| inject_queue::get_conn(c, id)).unwrap();
            assert_eq!(
                try_flush(&st, &item, jump),
                FlushOutcome::Held(HELD_REASON_INPUT_UNVERIFIED.to_string())
            );
            assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 2);
        }
        for jump in [false, true] {
            let mut st = state_with(
                vec![sess_completed("idle-bound", SessionStatus::Idle, 4268)],
                std::sync::Arc::new(BoundOnly),
            );
            st.screen_probe = std::sync::Arc::new(|_, _| None);
            let id = st.store.with(|c| enq(c, "idle-bound", "未绑定不得发送"));
            let item = st.store.with(|c| inject_queue::get_conn(c, id)).unwrap();
            assert_eq!(
                try_flush(&st, &item, jump),
                FlushOutcome::Held(HELD_REASON_INPUT_UNVERIFIED.to_string()),
                "jump={jump}"
            );
        }
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn guarded_aborted_claude_jump_predicate_is_narrow() {
        use crate::session::TurnTermination;
        // 正例：显式插队 + 非自动 + claude + 非运行 + Aborted
        for status in [SessionStatus::Idle, SessionStatus::Waiting] {
            assert!(
                guarded_aborted_claude_jump(
                    true,
                    false,
                    "claude",
                    &status,
                    TurnTermination::Aborted
                ),
                "{status:?} + Aborted 必须进入守卫写路径"
            );
        }
        // 健康 Idle（无 Aborted 证据）无需限定为 Terminal.app 恢复路径
        for termination in [
            TurnTermination::Completed,
            TurnTermination::Unknown,
            TurnTermination::Failed,
            TurnTermination::SessionEnded,
        ] {
            assert!(
                !guarded_aborted_claude_jump(
                    true,
                    false,
                    "claude",
                    &SessionStatus::Idle,
                    termination
                ),
                "{termination:?} 不得进入守卫写路径（只收窄 Aborted）"
            );
        }
        // 自动路径/其它工具/运行中一律不走本分支
        assert!(!guarded_aborted_claude_jump(
            true,
            true,
            "claude",
            &SessionStatus::Idle,
            TurnTermination::Aborted
        ));
        assert!(!guarded_aborted_claude_jump(
            true,
            false,
            "opencode",
            &SessionStatus::Idle,
            TurnTermination::Aborted
        ));
        assert!(!guarded_aborted_claude_jump(
            true,
            false,
            "claude",
            &SessionStatus::Processing,
            TurnTermination::Aborted
        ));
        // 非显式（常规直发）不走插队守卫
        assert!(!guarded_aborted_claude_jump(
            false,
            false,
            "claude",
            &SessionStatus::Idle,
            TurnTermination::Aborted
        ));
    }

    /// **Task 9 B3 复审 round 2**：白名单在 Task 10 真机验证前必须保持为空；
    /// 测试缝只影响测试，不改变生产判定（本用例钉住两者边界）。
    #[test]
    #[cfg(target_os = "macos")]
    fn macos_esc_interrupt_whitelist_is_empty_until_task10() {
        assert!(
            MACOS_ESC_INTERRUPT_VERIFIED_TOOLS.is_empty(),
            "Task 10 真机验证前不得加白"
        );
        set_macos_esc_verified_for_test(None);
        assert!(!macos_esc_interrupt_verified("claude"));
        set_macos_esc_verified_for_test(Some(true));
        assert!(macos_esc_interrupt_verified("claude"));
        set_macos_esc_verified_for_test(None);
        assert!(!macos_esc_interrupt_verified("claude"));
    }

    /// **Task 9 B3 复审 round 3**：即使请求**显式** `interrupt_confirmed=true`，
    /// macOS 白名单为空时也不得按 Esc——白名单是独立于「前端已确认打断」的闸
    /// （不能拿旧的「未确认打断」分支冒充本用例）。
    #[test]
    #[cfg(target_os = "macos")]
    fn running_claude_on_macos_with_confirmed_interrupt_still_holds_without_esc() {
        set_macos_esc_verified_for_test(None);
        let inj = FakeInjector::ok();
        let mut st = state_with(
            vec![sess("s-macos-confirmed", SessionStatus::Processing, 4267)],
            inj.clone(),
        );
        st.screen_probe = std::sync::Arc::new(|_, _| Some(vec!["  esc to interrupt".to_string()]));
        let id = st
            .store
            .with(|c| enq(c, "s-macos-confirmed", "确认打断也不得按 Esc"));
        let item = st
            .store
            .with(|c| inject_queue::get_conn(c, id))
            .expect("行必须可取");
        assert_eq!(
            flush_given_if_visible_confirmed(&st, &item, true, true),
            FlushOutcome::Held(HELD_REASON_STOP_UNVERIFIABLE.to_string()),
            "显式确认打断也不得绕过 macOS Esc 白名单"
        );
        assert!(
            inj.ops().is_empty(),
            "白名单未开即使确认打断也必须零按键（实际 {:?}）",
            inj.ops()
        );
    }

    /// **F03 repair③：后端 running 但请求未确认打断 → 零按键 Held**
    /// （覆盖详情页状态漂移：前端以为 idle、后端已运行，不得偷偷打断）。
    #[test]
    fn running_claude_unconfirmed_interrupt_holds_without_key() {
        let inj = FakeInjector::ok();
        let st = state_with(
            vec![sess("s-unconf", SessionStatus::Processing, 4266)],
            inj.clone(),
        );
        st.store.with(|c| enq(c, "s-unconf", "未确认不得打断"));
        let (mode, queue) = scripted(vec![
            frame(real_frames::BUSY),
            frame(real_frames::IDLE),
            frame(real_frames::IDLE),
        ]);
        let outcome = flush_one_scripted_with_confirmed(&st, "s-unconf", true, mode, false);
        assert_eq!(
            outcome,
            FlushOutcome::Held(HELD_REASON_INTERRUPT_NOT_CONFIRMED.to_string())
        );
        assert!(
            inj.ops().is_empty(),
            "未确认打断时零按键（实际 {:?}）",
            inj.ops()
        );
        assert_eq!(
            queue.lock().unwrap().len(),
            3,
            "未确认不进入等停窗口（屏源零消费）"
        );
        assert_eq!(
            held_reason_of(&st, "s-unconf", "未确认不得打断").as_deref(),
            Some(HELD_REASON_INTERRUPT_NOT_CONFIRMED)
        );
    }

    /// **F03 repair round 2①：停后 barrier 之前启动、之后发布的快照 → 零正文 Held**。
    /// Esc 后（等待窗内）启动的扫描把 epoch 推到 11；`Stopped` 之后才采 barrier=11，
    /// 该快照即使「停后才发布」也不严格大于 barrier → 不得当停证据。
    #[test]
    fn post_stop_old_snapshot_holds_without_text() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        crate::adapter::scan_bus::set_scan_epoch_for_test(10);
        // Esc 后扫描启动 → epoch 11；停后 barrier = 11
        let (st, inj) =
            running_claude_state_with_stop_and_scan_bump("s-oldsnap", 4267, "旧快照不得投递", 11);
        // 该快照启动于 barrier 之前（epoch == barrier），之后才发布 → 拒绝
        set_post_stop_meta_for_test(Some((11, false)));
        let (mode, _queue) = scripted(vec![
            frame(real_frames::BUSY),
            frame(real_frames::IDLE),
            frame(real_frames::IDLE),
        ]);
        let outcome = flush_one_scripted(&st, "s-oldsnap", true, mode);
        assert_eq!(
            outcome,
            FlushOutcome::Held(HELD_REASON_STOP_UNVERIFIABLE.to_string())
        );
        assert!(inj.recorded().is_empty(), "旧快照不得注入正文");
        assert_eq!(
            held_reason_of(&st, "s-oldsnap", "旧快照不得投递").as_deref(),
            Some(HELD_REASON_STOP_UNVERIFIABLE)
        );
    }

    /// **F03 repair round 2①：停后快照 degraded → 零正文 Held**
    #[test]
    fn post_stop_degraded_snapshot_holds_without_text() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        crate::adapter::scan_bus::set_scan_epoch_for_test(20);
        let (st, inj) =
            running_claude_state_with_stop_and_scan_bump("s-degsnap", 4268, "降级快照不得投递", 21);
        // epoch 22 > barrier(21) 但 degraded → 拒绝
        set_post_stop_meta_for_test(Some((22, true)));
        let (mode, _queue) = scripted(vec![
            frame(real_frames::BUSY),
            frame(real_frames::IDLE),
            frame(real_frames::IDLE),
        ]);
        let outcome = flush_one_scripted(&st, "s-degsnap", true, mode);
        assert_eq!(
            outcome,
            FlushOutcome::Held(HELD_REASON_STOP_UNVERIFIABLE.to_string())
        );
        assert!(inj.recorded().is_empty(), "降级快照不得注入正文");
        assert_eq!(
            held_reason_of(&st, "s-degsnap", "降级快照不得投递").as_deref(),
            Some(HELD_REASON_STOP_UNVERIFIABLE)
        );
    }

    /// **F03 repair round 2① 正向锁**：barrier 之后启动的健康扫描 + 目标未变 +
    /// Stopped → 正文恰一次、行消费。
    #[test]
    fn post_stop_healthy_snapshot_after_barrier_injects_once() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        crate::adapter::scan_bus::set_scan_epoch_for_test(30);
        let (st, inj) =
            running_claude_state_with_stop_and_scan_bump("s-healthy", 4269, "健康快照正常投递", 31);
        // 停后 barrier=31；该快照启动于 32（严格晚于 barrier）
        set_post_stop_meta_for_test(Some((32, false)));
        let (mode, _queue) = scripted(vec![
            frame(real_frames::BUSY),
            frame(real_frames::IDLE),
            frame(real_frames::IDLE),
        ]);
        assert_eq!(
            flush_one_scripted(&st, "s-healthy", true, mode),
            FlushOutcome::Sent
        );
        assert_eq!(
            inj.recorded(),
            vec![(4269u32, "健康快照正常投递".to_string())]
        );
        assert!(visible_contents(&st, "s-healthy").is_empty(), "行已消费");
        assert_eq!(audit_count(&st), 1);
    }

    /// **F03 repair round 3：最终写入前重读一帧——旧帧干净、最终帧有残留 →
    /// Held(input_line_residue)，正文零注入**。
    #[test]
    fn final_frame_residue_holds_without_text() {
        let (st, inj) = running_claude_state_with_stop("s-finalres", 4273, "最终残留不得投递");
        set_final_frame_for_test(Some(vec!["❯ 被撤回的消息".to_string()]));
        let (mode, _queue) = scripted(vec![
            frame(real_frames::BUSY),
            frame(real_frames::IDLE),
            frame(real_frames::IDLE),
        ]);
        assert_eq!(
            flush_one_scripted(&st, "s-finalres", true, mode),
            FlushOutcome::Held(HELD_REASON_INPUT_LINE_RESIDUE.to_string())
        );
        assert!(
            inj.recorded().is_empty(),
            "最终帧残留必须正文零注入（实际 {:?}）",
            inj.recorded()
        );
        assert_eq!(
            held_reason_of(&st, "s-finalres", "最终残留不得投递").as_deref(),
            Some(HELD_REASON_INPUT_LINE_RESIDUE)
        );
    }

    /// **F03 repair round 3：最终帧干净 → 正文恰一次**
    #[test]
    fn final_frame_clean_delivers_once() {
        let (st, inj) = running_claude_state_with_stop("s-finalcln", 4274, "最终干净正常投递");
        set_final_frame_for_test(Some(vec![real_frames::IDLE.to_string()]));
        let (mode, _queue) = scripted(vec![
            frame(real_frames::BUSY),
            frame(real_frames::IDLE),
            frame(real_frames::IDLE),
        ]);
        assert_eq!(
            flush_one_scripted(&st, "s-finalcln", true, mode),
            FlushOutcome::Sent
        );
        assert_eq!(
            inj.recorded(),
            vec![(4274u32, "最终干净正常投递".to_string())],
            "最终帧干净 → 正文恰一次"
        );
    }

    /// **F03 repair round 3：最终帧忙碌态重现 → Held(stop_unverifiable)**。
    #[test]
    fn final_frame_busy_holds_without_text() {
        let (st, inj) = running_claude_state_with_stop("s-finalbusy", 4275, "最终忙碌不得投递");
        set_final_frame_for_test(Some(vec![real_frames::BUSY.to_string()]));
        let (mode, _queue) = scripted(vec![
            frame(real_frames::BUSY),
            frame(real_frames::IDLE),
            frame(real_frames::IDLE),
        ]);
        assert_eq!(
            flush_one_scripted(&st, "s-finalbusy", true, mode),
            FlushOutcome::Held(HELD_REASON_STOP_UNVERIFIABLE.to_string())
        );
        assert!(inj.recorded().is_empty(), "忙碌态重现不得投递正文");
    }

    /// **F03 repair round 3：最终帧读不到 → Held(stop_unverifiable)**。
    #[test]
    fn final_frame_unavailable_holds_without_text() {
        let (st, inj) = running_claude_state_with_stop("s-finalnone", 4276, "最终读不到不得投递");
        set_final_frame_for_test(None);
        let (mode, _queue) = scripted(vec![
            frame(real_frames::BUSY),
            frame(real_frames::IDLE),
            frame(real_frames::IDLE),
        ]);
        assert_eq!(
            flush_one_scripted(&st, "s-finalnone", true, mode),
            FlushOutcome::Held(HELD_REASON_STOP_UNVERIFIABLE.to_string())
        );
        assert!(inj.recorded().is_empty(), "最终屏读不可用不得投递正文");
    }

    /// **F03 repair round 3：DB 行仍是 pending 但已进强制 held 集 → 全部自动路径
    /// 必须 Deferred（不得因行“看起来 pending”而领取）**；显式 jump 可尝试并在
    /// 成功后清标记。
    #[test]
    fn forced_held_item_blocks_auto_paths_even_when_db_row_pending() {
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess("s-forced", SessionStatus::Idle, 92)]);
        let st = std::sync::Arc::new(state_full_plain(live, fake.clone()));
        let id = st.store.with(|c| enq(c, "s-forced", "强制保留行"));
        force_hold_item(&st, id, HELD_REASON_HELD_PERSIST_FAILED);
        assert_eq!(
            flush_one_auto(&st, "s-forced"),
            FlushOutcome::Deferred,
            "强制 held 行阻塞自动领取"
        );
        sweep_if_pending(&st);
        reconcile_once(&st);
        assert!(
            fake.recorded().is_empty(),
            "自动路径不得领取强制 held 行（实际 {:?}）",
            fake.recorded()
        );
        assert!(is_forced_held_item(&st, id));
        assert_eq!(
            pending_contents(&st, "s-forced"),
            vec!["强制保留行".to_string()],
            "DB 行仍 pending（写入失败），只能靠进程内集合阻塞"
        );

        // 显式 jump 允许尝试；成功后 mark_sent 清强制 held
        let item = visible_rows(&st, "s-forced")
            .into_iter()
            .find(|row| row.id == id)
            .expect("强制 held 行必须可见");
        assert_eq!(
            flush_given_if_visible_confirmed(st.as_ref(), &item, true, true),
            FlushOutcome::Sent
        );
        assert_eq!(fake.recorded(), vec![(92u32, "强制保留行".to_string())]);
        assert!(!is_forced_held_item(&st, id), "成功认领后清强制 held");
    }

    /// **F03 repair round 4：正文已注入但 mark_sent 落账失败 → 强制 held 原因必须是
    /// `sent_persist_failed`（可能已发送），普通 jump 重试零正文，只允许撤回/编辑。**
    #[test]
    fn sent_persist_failure_marks_sent_persist_failed_and_blocks_jump_retry() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        crate::database::migration::migrate(&conn).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER block_sent
             BEFORE UPDATE OF sent_at ON inject_queue
             BEGIN SELECT RAISE(ABORT, 'sent blocked'); END;",
        )
        .unwrap();
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess("s-sentfail", SessionStatus::Idle, 93)]);
        let mut st_plain = state_full_plain(live, fake.clone());
        st_plain.store = crate::remote::pairing::DeviceStore::Owned(std::sync::Arc::new(
            std::sync::Mutex::new(conn),
        ));
        let st = std::sync::Arc::new(st_plain);
        let id = st
            .store
            .with(|c| enq(c, "s-sentfail", "正文已注入但落账失败"));

        let outcome = flush_one(&st, "s-sentfail", true);
        let FlushOutcome::Failed(e) = outcome else {
            panic!("mark_sent 落账失败必须回 Failed，实际 {outcome:?}")
        };
        assert!(
            e.contains("QUEUE_SENT_PERSIST_FAIL"),
            "必须如实回 mark_sent 落账失败：{e}"
        );
        assert_eq!(
            fake.recorded(),
            vec![(93u32, "正文已注入但落账失败".to_string())],
            "正文确实注入过一次"
        );
        let row = st
            .store
            .with(|c| inject_queue::get_conn(c, id))
            .expect("行保留");
        assert_eq!(row.sent_at, None, "落账失败 → sent_at 未写");
        assert_eq!(
            row.held_reason, None,
            "未写 held（不是 held_persist_failed）"
        );
        // R01：recovery 持久化成功 → 不再依赖进程内 forced-held；DB 是权威
        assert!(
            !is_forced_held_item(&st, id),
            "recovery 落库成功后不得再靠进程内强制 held（DB 承接跨重启语义）"
        );
        assert_eq!(
            row.recovery_reason.as_deref(),
            Some(RECOVERY_REASON_SENT_PERSIST_FAILED),
            "必须区分「可能已发送」与「未写入」（recovery 列）"
        );

        // 自动路径不得再发（正文仍只有已注入的那一次）
        assert_eq!(flush_one_auto(&st, "s-sentfail"), FlushOutcome::Deferred);
        sweep_if_pending(&st);
        reconcile_once(&st);
        assert_eq!(fake.recorded().len(), 1, "自动路径不得重发可能已发送的行");
        // 普通显式 jump 也被 DB recovery 挡住（不靠内存）
        let item = visible_rows(&st, "s-sentfail")
            .into_iter()
            .find(|r| r.id == id)
            .expect("recovery 行必须可见");
        assert_eq!(
            flush_given_if_visible_confirmed(st.as_ref(), &item, true, true),
            FlushOutcome::Held(HELD_REASON_SENT_PERSIST_FAILED.to_string())
        );
        assert_eq!(fake.recorded().len(), 1, "普通 jump 重试必须零正文");

        // 显式 retract 可撤（编辑走 retract 同一路径）
        st.store
            .with(|c| inject_queue::retract_conn(c, "s-sentfail", id));
        clear_forced_held_item(&st, id);
        assert!(!is_forced_held_item(&st, id));
    }

    /// **F03 repair⑤：held 行阻塞全部自动路径，且不得跳过它派后继 C**；
    /// 用户显式 jump 重试才清 held 并只发一次。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn held_row_blocks_auto_paths_and_successor() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        crate::adapter::scan_bus::set_scan_epoch_for_test(1);
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess("s-heldblk", SessionStatus::Idle, 91)]);
        let st = std::sync::Arc::new(state_full_plain(live, fake.clone()));
        let (b_id, _c_id) = st.store.with(|c| {
            (
                enq(c, "s-heldblk", "B 已保留"),
                enq(c, "s-heldblk", "C 后继"),
            )
        });
        st.store
            .with(|c| inject_queue::mark_held_conn(c, b_id, HELD_REASON_STOP_UNCONFIRMED, None))
            .expect("测试夹具 mark_held 必须成功");

        // 直接自动入口 / 60s 扫表 / 启动对账 / 事件臂：全部不得领取 held，也不得派 C
        assert_eq!(flush_one_auto(&st, "s-heldblk"), FlushOutcome::Deferred);
        sweep_if_pending(&st);
        reconcile_once(&st);
        feed_events(
            &st,
            vec![transition(
                "s-heldblk",
                "waiting",
                "waiting",
                chrono::Utc::now().timestamp_millis(),
                2,
            )],
        )
        .await;
        assert!(
            fake.recorded().is_empty(),
            "自动路径不得领取 held 行，也不得跳过它派后继（实际 {:?}）",
            fake.recorded()
        );
        assert_eq!(
            held_reason_of(&st, "s-heldblk", "B 已保留").as_deref(),
            Some(HELD_REASON_STOP_UNCONFIRMED),
            "自动路径不得清 held"
        );
        assert_eq!(
            pending_contents(&st, "s-heldblk"),
            vec!["C 后继".to_string()],
            "C 仍在 pending（顺序等待 held 行被显式处理）"
        );

        // 用户显式重试 B：清 held → 可输入态直达 → 恰一次，C 仍排队
        let b_item = visible_rows(&st, "s-heldblk")
            .into_iter()
            .find(|row| row.id == b_id)
            .expect("held 行必须可见");
        assert_eq!(
            flush_given_if_visible_confirmed(&st, &b_item, true, true),
            FlushOutcome::Sent
        );
        assert_eq!(
            fake.recorded(),
            vec![(91u32, "B 已保留".to_string())],
            "显式重试只发一次"
        );
        assert_eq!(
            st.store
                .with(|c| inject_queue::get_conn(c, b_id))
                .and_then(|row| row.held_reason),
            None,
            "显式重试成功后 mark_sent 必须原子清 held"
        );
        assert_eq!(
            pending_contents(&st, "s-heldblk"),
            vec!["C 后继".to_string()],
            "C 未被串联派发"
        );
    }

    /// **F03 repair round 2④：入口快照旧于 entry_barrier → 零写入 Held**。
    /// 显式 jump 首次判定运行/空闲前必须用严格新鲜源；缓存旧快照不得当空闲直发。
    #[test]
    fn jump_entry_old_snapshot_holds_without_any_write() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        crate::adapter::scan_bus::set_scan_epoch_for_test(40);
        let inj = FakeInjector::ok();
        let st = state_with(
            vec![sess("s-entryold", SessionStatus::Idle, 4281)],
            inj.clone(),
        );
        st.store
            .with(|c| enq(c, "s-entryold", "旧入口快照不得直发"));
        set_entry_snapshot_meta_for_test(Some((40, false)));
        assert_eq!(
            flush_one(&st, "s-entryold", true),
            FlushOutcome::Held(HELD_REASON_SNAPSHOT_UNAVAILABLE.to_string())
        );
        assert!(inj.ops().is_empty(), "零按键（实际 {:?}）", inj.ops());
        assert!(inj.recorded().is_empty(), "零正文");
        assert_eq!(
            held_reason_of(&st, "s-entryold", "旧入口快照不得直发").as_deref(),
            Some(HELD_REASON_SNAPSHOT_UNAVAILABLE)
        );
    }

    /// **F03 repair round 2④：入口快照 degraded → 零写入 Held**
    #[test]
    fn jump_entry_degraded_snapshot_holds_without_any_write() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        crate::adapter::scan_bus::set_scan_epoch_for_test(50);
        let inj = FakeInjector::ok();
        let st = state_with(
            vec![sess("s-entrydeg", SessionStatus::Idle, 4282)],
            inj.clone(),
        );
        st.store
            .with(|c| enq(c, "s-entrydeg", "降级入口快照不得直发"));
        set_entry_snapshot_meta_for_test(Some((51, true)));
        assert_eq!(
            flush_one(&st, "s-entrydeg", true),
            FlushOutcome::Held(HELD_REASON_SNAPSHOT_UNAVAILABLE.to_string())
        );
        assert!(inj.ops().is_empty());
        assert!(inj.recorded().is_empty());
        assert_eq!(
            held_reason_of(&st, "s-entrydeg", "降级入口快照不得直发").as_deref(),
            Some(HELD_REASON_SNAPSHOT_UNAVAILABLE)
        );
    }

    /// **F03 repair round 2②：显式重试遇 Suspended → held 仍在，自动路径不得领取**。
    #[test]
    fn explicit_retry_suspended_keeps_held_and_auto_paths_do_not_claim() {
        let fake = FakeInjector::ok();
        let st = std::sync::Arc::new(state_full_plain(live_sessions(vec![]), fake.clone()));
        let id = st.store.with(|c| {
            let id = enq(c, "s-heldmiss", "缺席会话保留行");
            inject_queue::mark_held_conn(c, id, HELD_REASON_STOP_UNCONFIRMED, None)
                .expect("夹具 mark_held 必须成功");
            id
        });
        let item = visible_rows(&st, "s-heldmiss")
            .into_iter()
            .find(|row| row.id == id)
            .expect("held 行必须可见");
        assert_eq!(
            flush_given_if_visible_confirmed(st.as_ref(), &item, true, true),
            FlushOutcome::Suspended
        );
        assert_eq!(
            held_reason_of(&st, "s-heldmiss", "缺席会话保留行").as_deref(),
            Some(HELD_REASON_STOP_UNCONFIRMED),
            "Suspended 早退不得清 held"
        );
        sweep_if_pending(&st);
        reconcile_once(&st);
        assert!(fake.recorded().is_empty(), "自动路径不得领取 held");
        assert_eq!(
            held_reason_of(&st, "s-heldmiss", "缺席会话保留行").as_deref(),
            Some(HELD_REASON_STOP_UNCONFIRMED)
        );
    }

    /// **F03 repair round 2②：显式重试遇无头通道 Deferred → held 仍在**。
    #[test]
    fn explicit_retry_headless_deferred_keeps_held() {
        let fake = FakeInjector::ok();
        let mut s = sess("s-heldheadless", SessionStatus::Idle, 4283);
        s.agent_type = AgentType::Codex;
        s.form = ProcessForm::App; // codex APP → 无头路由
        let st = std::sync::Arc::new(state_full_plain(live_sessions(vec![s]), fake.clone()));
        let id = st.store.with(|c| {
            let id = inject_queue::enqueue_conn(
                c,
                "s-heldheadless",
                "codex",
                "dev-1",
                "测试设备",
                "无头保留行",
                1000,
            );
            inject_queue::mark_held_conn(c, id, HELD_REASON_STEER_UNVERIFIED, None)
                .expect("夹具 mark_held 必须成功");
            id
        });
        let item = visible_rows(&st, "s-heldheadless")
            .into_iter()
            .find(|row| row.id == id)
            .expect("held 行必须可见");
        assert_eq!(
            flush_given_if_visible_confirmed(st.as_ref(), &item, true, true),
            FlushOutcome::Deferred
        );
        assert_eq!(
            held_reason_of(&st, "s-heldheadless", "无头保留行").as_deref(),
            Some(HELD_REASON_STEER_UNVERIFIED),
            "无头早退不得清 held"
        );
        sweep_if_pending(&st);
        reconcile_once(&st);
        assert!(fake.recorded().is_empty());
        assert_eq!(
            held_reason_of(&st, "s-heldheadless", "无头保留行").as_deref(),
            Some(HELD_REASON_STEER_UNVERIFIED)
        );
    }

    /// **F03 repair round 2②：显式重试未确认打断 → held 仍在，自动路径不领取**。
    #[test]
    fn explicit_retry_unconfirmed_keeps_held() {
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess("s-heldunconf", SessionStatus::Processing, 4284)]);
        let st = std::sync::Arc::new(state_full_plain(live, fake.clone()));
        let id = st.store.with(|c| {
            let id = enq(c, "s-heldunconf", "未确认保留行");
            inject_queue::mark_held_conn(c, id, HELD_REASON_STOP_UNCONFIRMED, None)
                .expect("夹具 mark_held 必须成功");
            id
        });
        let item = visible_rows(&st, "s-heldunconf")
            .into_iter()
            .find(|row| row.id == id)
            .expect("held 行必须可见");
        let (mode, _frames) = scripted(vec![
            frame(real_frames::BUSY),
            frame(real_frames::IDLE),
            frame(real_frames::IDLE),
        ]);
        assert_eq!(
            flush_given_with(st.as_ref(), &item, true, mode, false),
            FlushOutcome::Held(HELD_REASON_INTERRUPT_NOT_CONFIRMED.to_string())
        );
        assert!(fake.recorded().is_empty());
        assert_eq!(
            held_reason_of(&st, "s-heldunconf", "未确认保留行").as_deref(),
            Some(HELD_REASON_INTERRUPT_NOT_CONFIRMED),
            "未确认早退必须保持 held"
        );
        sweep_if_pending(&st);
        reconcile_once(&st);
        assert!(fake.recorded().is_empty(), "自动路径不得领取 held");
        assert_eq!(
            held_reason_of(&st, "s-heldunconf", "未确认保留行").as_deref(),
            Some(HELD_REASON_INTERRUPT_NOT_CONFIRMED)
        );
    }

    // ===== R01（2026-11-26 第二轮 review 修复）：发送成功但落账失败，重启后不得重发 =====

    /// 模拟「进程重启」：丢弃旧 state，但复用同一份 store（同一 SQLite），并清空
    /// 进程内闸门/强制 held 集（真重启后 static 归零）。
    fn restart_like(
        store: crate::remote::pairing::DeviceStore,
        sessions: LiveSessions,
        injector: std::sync::Arc<dyn Injector>,
    ) -> crate::remote::server::RemoteState {
        // 只清这个队列库作用域的进程内记忆（真重启后 static 归零；但绝不整表清，
        // 否则会抹掉并行运行的其它测试的闸门）
        reset_scope_state_for_test(&store);
        let sessions_for_fresh = sessions.clone();
        let mut st = state_full_relay(sessions, injector);
        st.store = store;
        // 新进程的 fresh 快照也指向同一活体快照（状态不变；健康/非降级）
        st.fresh_session_snapshot = Box::new(move |_| {
            crate::adapter::scan_bus::FreshSnapshot::from(snapshot_of(&sessions_for_fresh))
        });
        st
    }

    /// **R01 主验收（本任务要修的缺陷）**：
    /// B 正文已写入（FakeInjector 记录 1 次）→ mark_sent 落账失败 →
    /// recovery_reason 持久化 → **丢弃旧 RemoteState、以同一 store 新建**（模拟进程
    /// 重启）→ reconcile_once / sweep / 重复事件：B 正文出站仍为 1 次，B 行
    /// recovery/unknown（不回到 pending），C 留队。
    ///
    /// 反向验证：若 R01 未修（无 reserve、mark_sent 失败只落进程内 forced-held），
    /// 重启后 static 归零 + DB 行仍是 pending → reconcile_once 会把 B 再投一次
    /// （正文 2 次），本用例即红。
    ///
    /// **R03-4（Major C）夹具迁移**：活体快照改用 [`sess_completed`]（`Idle` +
    /// `Completed`，pid=2601 与 B 的屏障 `target_pid` 一致）。旧夹具是
    /// `Idle + Unknown`——重启后 `reconcile_once`/`sweep_if_pending` 会在终态门
    /// 提前 `Deferred`，**根本到不了 recovery/队首门**，本用例对「重启自动唤醒」
    /// 这条链的验证就是空的。
    ///
    /// 变异自检：若移除 recovery 行阻塞（`next_pending_conn` 不再跳过 recovery 行），
    /// 本用例会在 `assert_eq!(fake.recorded(), vec![(2601, "B 正文已写入")], ...)`
    /// 处失败（重启后 B 会被再投一次）。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn restart_after_sent_persist_failure_does_not_resend() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        crate::adapter::scan_bus::set_scan_epoch_for_test(10);

        // 共享 store（同一 SQLite；模拟同一台机器同一个库）
        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        let b_id = store.with(|c| enq(c, "s-r01", "B 正文已写入"));
        let c_id = store.with(|c| enq(c, "s-r01", "C 后继必须留队"));
        // mark_sent 落账失败：只阻止 sent_at 写入，recovery_reason 仍可写
        store
            .with(|c| {
                c.execute_batch(
                    "CREATE TRIGGER block_sent
                     BEFORE UPDATE OF sent_at ON inject_queue
                     BEGIN SELECT RAISE(ABORT, 'sent blocked'); END;",
                )
            })
            .unwrap();

        let fake = FakeInjector::ok();
        // 完成证据由夹具显式声明（`sess_completed`）：重启后的自动唤醒路径必须
        // 能过自然终态门，才验证得到 recovery 行阻塞（Major C）。
        let live = live_sessions(vec![sess_completed("s-r01", SessionStatus::Idle, 2601)]);
        let mut st = state_full_plain(live.clone(), fake.clone());
        st.store = store.clone();

        // 第一次派发：正文写入 1 次，mark_sent 失败 → Failed 回执 + recovery 持久化
        let outcome = flush_one(&st, "s-r01", false);
        let FlushOutcome::Failed(e) = outcome else {
            panic!("mark_sent 落账失败必须回 Failed，实际 {outcome:?}")
        };
        assert!(e.contains("QUEUE_SENT_PERSIST_FAIL"), "{e}");
        assert_eq!(
            fake.recorded(),
            vec![(2601u32, "B 正文已写入".to_string())],
            "正文必须恰好写入 1 次"
        );
        // DB：recovery 已落库（跨重启证据），sent_at 未写
        let b_row = store
            .with(|c| inject_queue::get_conn(c, b_id))
            .expect("B 行保留");
        assert_eq!(b_row.sent_at, None, "落账失败 → sent_at 未写");
        assert_eq!(
            b_row.recovery_reason.as_deref(),
            Some(RECOVERY_REASON_SENT_PERSIST_FAILED),
            "recovery_reason 必须持久化（重启后唯一证据）"
        );
        assert!(
            b_row.dispatch_reserved_at.is_some(),
            "recovery 保留占位时间戳作「确已开始派发」的审计证据"
        );
        assert_eq!(b_row.held_reason, None, "recovery 与 held 分列");
        // recovery 落库成功 → 进程内 forced-held 必须清掉（不靠内存掩盖 DB）
        assert!(
            !is_forced_held_item(&st, b_id),
            "recovery 持久化成功后不得再靠进程内 forced-held（否则重启测试失真）"
        );
        // C 仍在 pending
        assert_eq!(
            pending_contents(&st, "s-r01"),
            vec!["C 后继必须留队".to_string()],
            "C 留队"
        );

        // ===== 模拟进程重启：丢弃旧 state，同一 store 新建，进程内记忆归零 =====
        drop(st);
        let st2 = std::sync::Arc::new(restart_like(store.clone(), live.clone(), fake.clone()));
        assert!(
            !is_forced_held_item(&st2, b_id),
            "重启后进程内强制 held 必须不存在（只有 DB 能救命）"
        );
        let b_row2 = store
            .with(|c| inject_queue::get_conn(c, b_id))
            .expect("重启后 B 行仍在");
        assert_eq!(
            b_row2.recovery_reason.as_deref(),
            Some(RECOVERY_REASON_SENT_PERSIST_FAILED),
            "重启后 recovery 仍从 DB 读得到"
        );
        assert!(
            store
                .with(|c| inject_queue::next_pending_conn(c, "s-r01"))
                .is_none(),
            "recovery 行阻塞队首（C 不得被越过派发）"
        );

        // 自动路径三连：不得重投 B，也不得越过它派 C
        reconcile_once(&st2);
        sweep_if_pending(&st2);
        feed_events(
            &st2,
            vec![
                transition(
                    "s-r01",
                    "processing",
                    "idle",
                    chrono::Utc::now().timestamp_millis(),
                    20,
                ),
                transition(
                    "s-r01",
                    "idle",
                    "idle",
                    chrono::Utc::now().timestamp_millis(),
                    21,
                ),
            ],
        )
        .await;
        assert_eq!(
            fake.recorded(),
            vec![(2601u32, "B 正文已写入".to_string())],
            "重启后自动路径不得重发 B（正文仍只 1 次，实际 {:?}）",
            fake.recorded()
        );
        // 审计不因重复唤醒增加：首次派发只有那一条 failed 痕迹，重启后的
        // reconcile/sweep/事件臂全部零新增（否则每次唤醒都会往审计表堆一行噪声，
        // 用户看到的「历史尝试」会与真实派发次数不符）
        let audits_after_restart = store.with(|c| write_audit::recent_conn(c, 50)).len();
        assert_eq!(
            audits_after_restart, 1,
            "重启后重复唤醒不得新增审计条（实际 {audits_after_restart} 条）"
        );

        // B 仍 unknown/recovery，C 仍 pending
        let b_row3 = store.with(|c| inject_queue::get_conn(c, b_id)).unwrap();
        assert_eq!(b_row3.sent_at, None, "B 仍未 sent");
        assert_eq!(
            b_row3.recovery_reason.as_deref(),
            Some(RECOVERY_REASON_SENT_PERSIST_FAILED)
        );
        assert_eq!(
            pending_contents(&st2, "s-r01"),
            vec!["C 后继必须留队".to_string()],
            "C 仍留队（不回到 pending 的 B 阻塞后继）"
        );
        assert_eq!(
            visible_contents(&st2, "s-r01"),
            vec!["B 正文已写入".to_string(), "C 后继必须留队".to_string()],
            "B（recovery）+ C 都必须可见"
        );

        // 普通 jump 对 sent_persist_failed 仍被挡（跨重启）——零新增正文
        let b_item = visible_rows(&st2, "s-r01")
            .into_iter()
            .find(|r| r.id == b_id)
            .expect("recovery 行必须可见");
        assert_eq!(
            flush_given_if_visible_confirmed(st2.as_ref(), &b_item, true, true),
            FlushOutcome::Held(HELD_REASON_SENT_PERSIST_FAILED.to_string()),
            "重启后普通 jump 仍必须被 DB recovery 挡住"
        );
        assert_eq!(fake.recorded().len(), 1, "普通 jump 零正文");
        assert_eq!(b_id, b_item.id);
        // C 未被误发
        assert!(pending_contents(&st2, "s-r01").contains(&"C 后继必须留队".to_string()));
        let _ = c_id;
    }

    /// **R01：reserve（占位）持久化失败 → FakeInjector 正文 0 次，行保留可人工处理**。
    ///
    /// 用 trigger 阻断 dispatch_reserved_at 的 UPDATE：reserve 必失败。此时正文绝不
    /// 得写入（R01 的硬要求「先落库再写正文」），回执 Held(reserve_persist_failed)，
    /// 行仍可见且可被显式撤回/编辑（held 可人工处理）。
    #[test]
    fn reserve_persist_failure_blocks_any_text_write() {
        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        let id = store.with(|c| enq(c, "s-r01res", "占位失败不得投递"));
        store
            .with(|c| {
                c.execute_batch(
                    // 只阻止「写入占位」，不阻止 Held/Failed 结算清占位（后者必须成功，
                    // 否则行会永久 reserved）
                    "CREATE TRIGGER block_reserve
                     BEFORE UPDATE OF dispatch_reserved_at ON inject_queue
                     WHEN NEW.dispatch_reserved_at IS NOT NULL
                     BEGIN SELECT RAISE(ABORT, 'reserve blocked'); END;",
                )
            })
            .unwrap();
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess("s-r01res", SessionStatus::Idle, 2602)]);
        let mut st = state_full_plain(live, fake.clone());
        st.store = store.clone();

        assert_eq!(
            flush_one(&st, "s-r01res", false),
            FlushOutcome::Held(HELD_REASON_RESERVE_PERSIST_FAILED.to_string()),
            "占位写入失败必须明确 Held(reserve_persist_failed)"
        );
        assert!(
            fake.recorded().is_empty(),
            "占位落库失败 → 正文必须 0 次（实际 {:?}）",
            fake.recorded()
        );
        assert!(fake.ops().is_empty(), "零按键（含 Esc）");

        // 行保留可人工处理：held_reason 落库、可见、不出现在 pending
        let row = store
            .with(|c| inject_queue::get_conn(c, id))
            .expect("行保留");
        assert_eq!(
            row.held_reason.as_deref(),
            Some(HELD_REASON_RESERVE_PERSIST_FAILED)
        );
        assert_eq!(row.sent_at, None);
        assert_eq!(row.failed_reason, None);
        assert_eq!(row.recovery_reason, None);
        assert_eq!(
            visible_contents(&st, "s-r01res"),
            vec!["占位失败不得投递".to_string()],
            "行必须仍可见（用户可撤回/编辑）"
        );
        assert!(
            pending_contents(&st, "s-r01res").is_empty(),
            "held 行不属于 pending"
        );
        // 审计：deferred 痕迹（非 failed，不诱导重试）
        let audits = store.with(|c| write_audit::recent_conn(c, 10));
        assert_eq!(audits.len(), 1);
        assert_eq!(
            audits[0].result,
            format!("deferred:{}", HELD_REASON_RESERVE_PERSIST_FAILED)
        );
        // 自动路径不领取
        let st = std::sync::Arc::new(st);
        sweep_if_pending(&st);
        reconcile_once(&st);
        assert!(fake.recorded().is_empty(), "自动路径不得领取");
    }

    /// **R01 修复轮 1（Minor）：运行中 claude + 已确认打断 + reserve 失败 →
    /// 零 Esc 零正文**。Esc 前置路径是「先按键再写正文」的形态，所以 reserve 必须
    /// 早于 Esc；否则占位写不进去却已经打断用户回合（不可撤销）。
    #[test]
    fn reserve_failure_blocks_esc_on_running_claude_jump() {
        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        let id = store.with(|c| enq(c, "s-r01esc", "运行中占位失败不得按键"));
        store
            .with(|c| {
                c.execute_batch(
                    "CREATE TRIGGER block_reserve
                     BEFORE UPDATE OF dispatch_reserved_at ON inject_queue
                     WHEN NEW.dispatch_reserved_at IS NOT NULL
                     BEGIN SELECT RAISE(ABORT, 'reserve blocked'); END;",
                )
            })
            .unwrap();
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess("s-r01esc", SessionStatus::Processing, 2611)]);
        let mut st = state_full_plain(live, fake.clone());
        st.store = store.clone();

        let (mode, queue) = scripted(vec![
            frame(real_frames::BUSY),
            frame(real_frames::IDLE),
            frame(real_frames::IDLE),
        ]);
        assert_eq!(
            flush_one_scripted_with_confirmed(&st, "s-r01esc", true, mode, true),
            FlushOutcome::Held(HELD_REASON_RESERVE_PERSIST_FAILED.to_string())
        );
        assert!(
            fake.ops().is_empty(),
            "占位落库失败必须在第一次终端写入（含 Esc）之前收口，实际 ops={:?}",
            fake.ops()
        );
        assert!(fake.recorded().is_empty(), "零正文");
        assert_eq!(
            queue.lock().unwrap().len(),
            3,
            "连屏读都不该发生（零消费帧）"
        );
        let row = store
            .with(|c| inject_queue::get_conn(c, id))
            .expect("行保留");
        assert_eq!(
            row.held_reason.as_deref(),
            Some(HELD_REASON_RESERVE_PERSIST_FAILED)
        );
        assert_eq!(row.dispatch_reserved_at, None);
    }

    /// **R01 修复轮 2（Critical）：占位后走到 Esc 硬门 → held 落库 + 本次占位与
    /// token 一并清空 + 后继不被永久卡住；他人 token 不动。**
    ///
    /// 这是「占位后所有结算必须带 token」的主验收：Esc 写失败发生在**认领之后**，
    /// 结算必须用本次 token 做原子转换（写 held + 释放自己的占位）。若早退回 None，
    /// 无主分支会因行仍 reserved 而 0 行 → 行永久卡在 reserved、C 永远派不出去。
    #[test]
    fn esc_hard_gate_after_reserve_clears_own_token_and_unblocks_successor() {
        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        let (b_id, c_id) = store.with(|c| {
            (
                enq(c, "s-r01escownership", "B 运行中插队"),
                enq(c, "s-r01escownership", "C 后继"),
            )
        });
        // Esc 恒失败（运行中 claude 的 Esc 前置路径）
        let fake = FakeInjector::failing_key("esc");
        let live = live_sessions(vec![sess(
            "s-r01escownership",
            SessionStatus::Processing,
            2621,
        )]);
        let mut st = state_full_plain(live.clone(), fake.clone());
        st.store = store.clone();
        let (mode, _frames) = scripted(vec![
            frame(real_frames::BUSY),
            frame(real_frames::IDLE),
            frame(real_frames::IDLE),
        ]);

        assert_eq!(
            flush_one_scripted_with_confirmed(&st, "s-r01escownership", true, mode, true),
            FlushOutcome::Held(HELD_REASON_ESC_WRITE_FAILED.to_string())
        );
        assert!(fake.recorded().is_empty(), "正文零注入");

        // B：held 落库、占位与 token 均被本次认领原子清空
        let b = store
            .with(|c| inject_queue::get_conn(c, b_id))
            .expect("B 行保留");
        assert_eq!(
            b.held_reason.as_deref(),
            Some(HELD_REASON_ESC_WRITE_FAILED),
            "Held 必须落库"
        );
        assert_eq!(b.dispatch_reserved_at, None, "本次占位必须被释放");
        assert_eq!(b.dispatch_token, None, "token 必须被清空");
        assert_eq!(b.failed_reason, None, "不得把未写正文的行标成 failed");

        // 后继不被永久卡住：held 行按 F03 顺序纪律阻塞队首，但**撤回后可立即领取**。
        // 若结算没清掉占位（行停在 reserved），下面的 next_pending 就永远是 None。
        assert!(
            store
                .with(|c| inject_queue::next_pending_conn(c, "s-r01escownership"))
                .is_none(),
            "B held 阻塞队首（不得跳过它派 C）"
        );
        assert!(store.with(|c| inject_queue::retract_conn(c, "s-r01escownership", b_id)));
        assert_eq!(
            store
                .with(|c| inject_queue::next_pending_conn(c, "s-r01escownership"))
                .map(|r| r.id),
            Some(c_id),
            "撤掉 B 后 C 必须可被领取（未被永久占位卡住）"
        );
    }

    /// **R01 修复轮 2（Important 4）：本次持有占位时 held 写失败，不得把未写正文的
    /// 行藏成 failed 终态**——行必须仍在库里、仍可见、仍可撤回/编辑。
    ///
    /// 形态：阻断 held_reason 的写入（trigger），让 `mark_held_conn` 的原子转换失败。
    /// 旧实现会降级 mark_failed → 行退出 visible（用户失去处置入口），但这条消息
    /// **一个字都没发出去**。
    #[test]
    fn held_write_failure_with_token_keeps_row_visible_not_failed() {
        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        let id = store.with(|c| enq(c, "s-r01keepvisible", "未发送但保留失败"));
        store
            .with(|c| {
                c.execute_batch(
                    "CREATE TRIGGER fail_held_write
                     BEFORE UPDATE OF held_reason ON inject_queue
                     WHEN NEW.held_reason IS NOT NULL
                     BEGIN SELECT RAISE(ABORT, 'held write blocked'); END;",
                )
            })
            .unwrap();
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess(
            "s-r01keepvisible",
            SessionStatus::Processing,
            2631,
        )]);
        let mut st = state_full_plain(live, fake.clone());
        st.store = store.clone();

        // 可输入态 + 无头通道 → Deferred 在认领前返回，不适用；
        // 这里用「可输入 + jump」路径：它会认领占位后才走到注入，注入失败再进 Failed
        // —— 但那不走 Held。要命中「持占位后写 held 失败」必须让 Injected 之后仍
        // 返回 Held：运行中 claude + 有屏读 + 已确认打断 → Esc 成功 → 等停失败 → Held。
        // 用脚本化屏源（忙态持续）构造「等停超时」，此时占位已持有。
        let (mode, _frames) = scripted(vec![frame(real_frames::BUSY), frame(real_frames::BUSY)]);
        let outcome = flush_one_scripted_with_confirmed(&st, "s-r01keepvisible", true, mode, true);
        let FlushOutcome::Failed(e) = outcome else {
            panic!("held 写失败必须如实回 Failed（不得谎报保留成功），实际 {outcome:?}")
        };
        assert!(e.contains("QUEUE_HELD_PERSIST_FAIL"), "{e}");
        assert!(fake.recorded().is_empty(), "正文零注入");

        // 行仍可见（held 未落库，但**不得**被改成 failed 终态）
        let row = store
            .with(|c| inject_queue::get_conn(c, id))
            .expect("行必须保留");
        assert_eq!(
            row.failed_reason, None,
            "未写正文的行不得被标成 failed 终态（那会隐藏行、剥夺撤回/编辑入口）"
        );
        assert_eq!(row.sent_at, None);
        let visible = store.with(|c| inject_queue::visible_for_session_conn(c, "s-r01keepvisible"));
        assert_eq!(visible.len(), 1, "行必须仍可见（用户可撤回/编辑）");
        assert!(
            is_forced_held_item(&st, id),
            "进程内 forced-held 必须兜底，阻塞自动路径"
        );
        // 自动路径不得领取
        let st = std::sync::Arc::new(st);
        sweep_if_pending(&st);
        reconcile_once(&st);
        assert!(fake.recorded().is_empty(), "自动路径不得领取");
        // 撤回入口仍在（可见 → 端点可撤）
        assert!(store.with(|c| inject_queue::retract_conn(c, "s-r01keepvisible", id)));
    }

    /// **R01 修复轮 3（Important 2）：reserve 与 held 同时写失败（且 failed 可写）时，
    /// 行不得被藏成 failed 终态——必须保持 pending/可见 + forced-held + 如实报错。**
    ///
    /// 这是最恶劣的组合：占位写不进（存储故障），连 held 也写不进。若此时降级
    /// mark_failed，一条**从未发送**的消息就消失在用户视野里（failed 行退出 visible）。
    #[test]
    fn reserve_and_held_both_fail_keeps_row_visible_not_failed() {
        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        let id = store.with(|c| enq(c, "s-r01bothfail", "从未发送的双写失败"));
        // 同时阻断「占位写入」与「held 写入」，但**放行** failed 写入
        store
            .with(|c| {
                c.execute_batch(
                    "CREATE TRIGGER block_reserve
                     BEFORE UPDATE OF dispatch_reserved_at ON inject_queue
                     WHEN NEW.dispatch_reserved_at IS NOT NULL
                     BEGIN SELECT RAISE(ABORT, 'reserve blocked'); END;
                     CREATE TRIGGER block_held
                     BEFORE UPDATE OF held_reason ON inject_queue
                     WHEN NEW.held_reason IS NOT NULL
                     BEGIN SELECT RAISE(ABORT, 'held blocked'); END;",
                )
            })
            .unwrap();
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess("s-r01bothfail", SessionStatus::Idle, 2641)]);
        let mut st = state_full_plain(live, fake.clone());
        st.store = store.clone();

        let outcome = flush_one(&st, "s-r01bothfail", false);
        let FlushOutcome::Failed(e) = outcome else {
            panic!("双写失败必须如实回 Failed，实际 {outcome:?}")
        };
        assert!(e.contains("QUEUE_HELD_PERSIST_FAIL"), "{e}");
        assert!(fake.recorded().is_empty(), "正文零注入");

        // 关键：行**不得**被标成 failed 终态（那会把它藏起来）
        let row = store
            .with(|c| inject_queue::get_conn(c, id))
            .expect("行必须保留");
        assert_eq!(
            row.failed_reason, None,
            "reserve_persist_failed 不得隐藏成 failed（用户将失去撤回/编辑入口）"
        );
        assert_eq!(row.sent_at, None);
        assert_eq!(row.dispatch_reserved_at, None, "占位本来就没写进去");
        // 仍可见、仍在 pending（自动路径由进程内 forced-held 挡）
        let visible = store.with(|c| inject_queue::visible_for_session_conn(c, "s-r01bothfail"));
        assert_eq!(visible.len(), 1, "行必须仍可见");
        assert!(
            is_forced_held_item(&st, id),
            "必须进进程内 forced-held 阻止自动重领"
        );
        let st = std::sync::Arc::new(st);
        sweep_if_pending(&st);
        reconcile_once(&st);
        assert!(fake.recorded().is_empty(), "自动路径不得领取");
        // 撤回入口仍在
        assert!(store.with(|c| inject_queue::retract_conn(c, "s-r01bothfail", id)));
    }

    /// **R01 修复轮 2（Critical）：他人 token 的占位不被无主 Held / Failed 触碰。**
    #[test]
    fn unowned_settlements_do_not_touch_foreign_reservation() {
        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        let id = store.with(|c| enq(c, "s-r01foreign", "他人占位"));
        let winner = store
            .with(|c| inject_queue::claim_dispatch_reserved_conn(c, id, 1_500))
            .unwrap()
            .expect("夹具占位");
        let before = store.with(|c| inject_queue::get_conn(c, id)).unwrap();

        let st = state_full_plain(
            live_sessions(vec![sess("s-r01foreign", SessionStatus::Idle, 2622)]),
            FakeInjector::ok(),
        );
        // 无主 Held：行被占着 → 0 行 → 报错，且行一字不改
        let unowned_held =
            store.with(|c| inject_queue::mark_held_conn(c, id, HELD_REASON_STOP_UNCONFIRMED, None));
        assert!(unowned_held.is_err(), "无主 Held 不得改写被占位的行");
        // 无主 Failed：同样拒绝
        let unowned_failed =
            store.with(|c| inject_queue::mark_failed_unowned_conn(c, id, "should not write"));
        assert!(unowned_failed.is_err(), "无主 Failed 不得改写被占位的行");
        assert_eq!(
            store.with(|c| inject_queue::get_conn(c, id)).unwrap(),
            before,
            "整行必须原样（占位/token/held/failed 全不变）"
        );
        assert_eq!(before.dispatch_token.as_deref(), Some(winner.as_str()));
        let _ = st;
    }

    /// **R01 修复轮 1（Critical/Minor）：已有他人占位时 CAS 输家 → 占位原样、
    /// 零正文、无本次失败审计、行状态一字不改。**
    ///
    /// 形态：行已被「另一次派发」占位（模拟上次崩溃遗留；赢家可能已经写入了正文）。
    /// 本次自动路径/显式路径尝试领取 → CAS 未占到 → 必须完全不碰这一行。
    #[test]
    fn cas_loser_leaves_foreign_reservation_untouched() {
        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        let id = store.with(|c| {
            let id = enq(c, "s-r01cas", "他人占位中的行");
            // 赢家（另一次派发）占位：token 明显不同于本次会生成的 token
            let winner = inject_queue::claim_dispatch_reserved_conn(c, id, 1_500)
                .unwrap()
                .expect("夹具占位必须成功");
            assert_eq!(
                inject_queue::get_conn(c, id)
                    .unwrap()
                    .dispatch_token
                    .as_deref(),
                Some(winner.as_str())
            );
            id
        });
        let before = store.with(|c| inject_queue::get_conn(c, id)).unwrap();

        let fake = FakeInjector::ok();
        // 会话可输入（若实现漏了 CAS，会一路走到注入）
        let live = live_sessions(vec![sess("s-r01cas", SessionStatus::Idle, 2612)]);
        let mut st = state_full_plain(live, fake.clone());
        st.store = store.clone();
        let item = store
            .with(|c| inject_queue::visible_for_session_conn(c, "s-r01cas"))
            .into_iter()
            .next()
            .expect("行可见");

        // 自动路径与显式路径都必须让位
        assert_eq!(
            flush_given_with(&st, &item, false, TurnStopMode::Production, false),
            FlushOutcome::Deferred,
            "CAS 输家必须回到无副作用的 Deferred"
        );
        assert!(fake.recorded().is_empty(), "零正文");
        assert!(fake.ops().is_empty(), "零按键");

        let after = store.with(|c| inject_queue::get_conn(c, id)).unwrap();
        assert_eq!(
            after, before,
            "CAS 输家不得改动行（含占位时间戳/token/held/failed/sent/recovery）"
        );
        assert_eq!(
            store.with(|c| write_audit::recent_conn(c, 10)).len(),
            0,
            "CAS 输家不得写本次失败/保留审计（它没有处置该行的资格）"
        );
        assert!(
            store
                .with(|c| inject_queue::next_pending_conn(c, "s-r01cas"))
                .is_none(),
            "他人占位仍阻塞队首"
        );
    }

    /// **R01 正常路径**：reserve 落库 → 注入 → mark_sent 成功 → 行 sent，且
    /// 正文写入时刻的 DB 里 `dispatch_reserved_at` 已非 NULL（先落库后写正文）。
    ///
    /// 用 inject_hook 在正文写入返回前读 DB：若实现把 reserve 放在注入之后
    /// （或干脆不 reserve），断言立刻红。
    #[test]
    fn normal_path_reserves_before_text_and_marks_sent_after() {
        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        let id = store.with(|c| enq(c, "s-r01ok", "正常路径正文"));
        let observed = std::sync::Arc::new(std::sync::Mutex::new(None::<Option<i64>>));
        let fake = FakeInjector::ok_with_inject_hook({
            let store = store.clone();
            let observed = observed.clone();
            std::sync::Arc::new(move || {
                // 正文写入返回前（注入器已记录 call）——此刻 DB 必须已有占位
                let row = store.with(|c| inject_queue::get_conn(c, id));
                *observed.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(row.and_then(|r| r.dispatch_reserved_at));
            })
        });
        let live = live_sessions(vec![sess("s-r01ok", SessionStatus::Idle, 2603)]);
        let mut st = state_full_plain(live, fake.clone());
        st.store = store.clone();

        assert_eq!(flush_one(&st, "s-r01ok", false), FlushOutcome::Sent);
        assert_eq!(fake.recorded(), vec![(2603u32, "正常路径正文".to_string())]);
        assert!(
            observed
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .expect("注入钩子必须执行")
                .is_some(),
            "正文写入前 dispatch_reserved_at 必须已落库（先落库后写正文）"
        );
        let row = store
            .with(|c| inject_queue::get_conn(c, id))
            .expect("行保留");
        assert!(row.sent_at.is_some(), "mark_sent 落库");
        assert_eq!(row.dispatch_reserved_at, None, "mark_sent 清占位");
        assert_eq!(row.recovery_reason, None);
        assert_eq!(row.held_reason, None);
        assert_eq!(row.failed_reason, None);
        // 后续不重投
        let st = std::sync::Arc::new(st);
        assert_eq!(flush_one_auto(&st, "s-r01ok"), FlushOutcome::Deferred);
        sweep_if_pending(&st);
        reconcile_once(&st);
        assert_eq!(fake.recorded().len(), 1, "sent 行绝不再投");
        let audits = store.with(|c| write_audit::recent_conn(c, 10));
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0].result, "ok");
    }

    /// **R01：占位在验证门早退时被释放**——held 结算原子清占位（否则行会永久停在
    /// reserved，用户无法显式重试）。
    #[test]
    fn held_settlement_releases_reservation() {
        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        let id = store.with(|c| enq(c, "s-r01held", "硬门保留行"));
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess("s-r01held", SessionStatus::Processing, 2604)]);
        let mut st = state_full_plain(live, fake.clone());
        st.store = store.clone();

        // 运行中 + jump + 无屏读 → Held(stop_unverifiable)，占位已写（在 Esc 前置门之前）
        assert_eq!(
            flush_one(&st, "s-r01held", true),
            FlushOutcome::Held(HELD_REASON_STOP_UNVERIFIABLE.to_string())
        );
        assert!(fake.recorded().is_empty());
        let row = store
            .with(|c| inject_queue::get_conn(c, id))
            .expect("行保留");
        assert_eq!(
            row.held_reason.as_deref(),
            Some(HELD_REASON_STOP_UNVERIFIABLE)
        );
        assert_eq!(
            row.dispatch_reserved_at, None,
            "Held 结算必须清占位（否则永久 reserved，无法显式重试）"
        );
    }

    /// **R01：Deferred 结算释放占位**——reserve 成功但随后判为 Deferred（例如注入
    /// 前发现无头通道）时，行必须恢复 pending 资格，不得永久 reserved。
    #[test]
    fn deferred_settlement_releases_reservation() {
        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        let id = store.with(|c| {
            inject_queue::enqueue_conn(
                c,
                "s-r01def",
                "codex",
                "dev-1",
                "测试设备",
                "无头延迟行",
                1000,
            )
        });
        let fake = FakeInjector::ok();
        // codex APP 形态 → 投递侧重判走无头通道 → Deferred（在 reserve 之前就返回，
        // 故这里显式验证「Deferred 收口不留下占位」这条不变量：手工占位后 settle）
        let mut s = sess("s-r01def", SessionStatus::Idle, 2605);
        s.agent_type = AgentType::Codex;
        s.form = ProcessForm::App;
        let live = live_sessions(vec![s]);
        let mut st = state_full_plain(live.clone(), fake.clone());
        st.store = store.clone();
        let item = store
            .with(|c| inject_queue::next_pending_conn(c, "s-r01def"))
            .expect("行在队");

        assert_eq!(
            flush_given_with(&st, &item, false, TurnStopMode::Production, false),
            FlushOutcome::Deferred
        );
        assert!(fake.recorded().is_empty(), "无头通道不写正文");
        let row = store
            .with(|c| inject_queue::get_conn(c, id))
            .expect("行保留");
        assert_eq!(row.dispatch_reserved_at, None, "Deferred 收口不留占位");
        assert_eq!(
            store
                .with(|c| inject_queue::next_pending_conn(c, "s-r01def"))
                .map(|r| r.id),
            Some(id),
            "行恢复 pending 资格"
        );
    }

    /// **F03 repair round 2②：held 写入失败 → 如实 Failed，且行降级 failed，
    /// 绝不留下可被自动领取的 pending/visible 行**。
    #[test]
    fn held_persist_failure_returns_failed_and_never_leaves_auto_claimable() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        // 模拟 held 写入故障（不动表结构，保证 pending/visible 读取仍正常）：
        // 任何写 held_reason 的 UPDATE 都 ABORT。mark_held 必失败；mark_failed 不受影响。
        conn.execute_batch(
            "CREATE TRIGGER fail_held_write
             BEFORE UPDATE OF held_reason ON inject_queue
             BEGIN
                 SELECT RAISE(ABORT, 'held write blocked');
             END;",
        )
        .unwrap();
        let mut st = state_full_plain(
            live_sessions(vec![sess("s-heldfail", SessionStatus::Processing, 4285)]),
            FakeInjector::ok(),
        );
        st.store = crate::remote::pairing::DeviceStore::Owned(std::sync::Arc::new(
            std::sync::Mutex::new(conn),
        ));
        let id = st.store.with(|c| enq(c, "s-heldfail", "held 写失败"));
        // 运行中 claude + 无屏读 → Held(stop_unverifiable)；settle 写 held 失败
        let outcome = flush_one(&st, "s-heldfail", true);
        let FlushOutcome::Failed(e) = outcome else {
            panic!("held 写入失败必须回 Failed，实际 {outcome:?}")
        };
        assert!(
            e.contains("QUEUE_HELD_PERSIST_FAIL"),
            "失败文案必须如实说明 held 持久化失败：{e}"
        );
        let row = st
            .store
            .with(|c| inject_queue::get_conn(c, id))
            .expect("失败行保留");
        assert!(
            row.failed_reason
                .as_deref()
                .unwrap_or("")
                .contains("QUEUE_HELD_PERSIST_FAIL"),
            "held 写失败必须降级 mark_failed：{:?}",
            row.failed_reason
        );
        assert!(row.sent_at.is_none());
        assert!(
            st.store
                .with(|c| inject_queue::visible_for_session_conn(c, "s-heldfail"))
                .is_empty(),
            "failed 行不得再可见/可自动领取"
        );
        assert!(st
            .store
            .with(|c| inject_queue::pending_for_session_conn(c, "s-heldfail"))
            .is_empty());
        let audits = st.store.with(|c| write_audit::recent_conn(c, 10));
        assert!(
            audits
                .iter()
                .any(|a| a.result.contains("QUEUE_HELD_PERSIST_FAIL")),
            "必须留 failed:QUEUE_HELD_PERSIST_FAIL 审计：{audits:?}"
        );
    }

    /// T9 边界③：**非 jump**（普通 flush）+ 运行中 → 不注入 Esc（既有语义：普通
    /// flush 遇运行中走 Deferred，本测用 jump=false 且运行中验证 Deferred 保持）
    #[test]
    fn plain_flush_never_interrupts() {
        let inj = FakeInjector::ok();
        let st = state_with(
            vec![sess("s-run", SessionStatus::Processing, 4245)],
            inj.clone(),
        );
        st.store.with(|c| enq(c, "s-run", "消息"));
        assert_eq!(flush_one(&st, "s-run", false), FlushOutcome::Deferred);
        assert!(inj.ops().is_empty(), "Deferred 不得有任何注入（含 Esc）");
    }

    /// **F03 场景①：Esc 写入失败 → 硬门 Held**（正文零注入、行持久 held、
    /// 不自动重试、不落失败/成功审计）。
    ///
    /// 旧实现的态度是「中断失败也照投正文（best-effort）」，会把消息打进仍在跑的
    /// 旧回合；F03 起必须先证实原回合已停——中断都没发出去，就不存在「已停」的证据。
    #[test]
    fn interrupt_jump_esc_write_failure_holds_without_text() {
        let inj = FakeInjector::failing_key("esc");
        let st = state_with(
            vec![sess("s-esc", SessionStatus::Processing, 4246)],
            inj.clone(),
        );
        st.store.with(|c| enq(c, "s-esc", "不得投递的消息"));
        // 屏幕可用（Scripted）+ 用户已确认打断 → 才会走到 Esc；Esc 失败即 Hard Held
        let (mode, queue) = scripted(vec![frame(real_frames::IDLE), frame(real_frames::IDLE)]);
        let outcome = flush_one_scripted_with_confirmed(&st, "s-esc", true, mode, true);
        assert_eq!(
            outcome,
            FlushOutcome::Held(HELD_REASON_ESC_WRITE_FAILED.to_string()),
            "Esc 写入失败 → Held（非消费、非失败）"
        );
        assert!(
            inj.recorded().is_empty(),
            "Esc 写入失败后正文必须零注入（实际 {:?}）",
            inj.recorded()
        );
        assert_eq!(
            inj.ops(),
            vec!["key:esc".to_string()],
            "只允许那一次失败的 Esc 尝试，不得再发正文/按键"
        );
        assert_eq!(
            queue.lock().unwrap().len(),
            2,
            "Esc 失败不进入等停窗口（屏源零消费）"
        );
        assert_eq!(
            held_reason_of(&st, "s-esc", "不得投递的消息").as_deref(),
            Some(HELD_REASON_ESC_WRITE_FAILED),
            "Held 行必须持久 held（不再可自动领取）"
        );
        assert!(
            pending_contents(&st, "s-esc").is_empty(),
            "held 行不属于 pending（自动路径不可见）"
        );
        assert!(
            visible_contents(&st, "s-esc").contains(&"不得投递的消息".to_string()),
            "held 行仍必须可见"
        );
        let audits = st.store.with(|c| write_audit::recent_conn(c, 10));
        assert_eq!(audits.len(), 1, "Held 只写一条 deferred 痕迹");
        assert_eq!(
            audits[0].result,
            format!("deferred:{HELD_REASON_ESC_WRITE_FAILED}"),
            "不得写 ok/failed（不冒充送达、不诱导重试）"
        );
    }

    // ==== 2026-09-22 R2 复评：插队「等回合停」屏读判据（实机 bug 的回归锁）====

    /// 真机屏原文夹具（**逐字**；与 `confirm::tests::real_screens` 同源，取
    /// `%TEMP%\mam-probe-c3-20260921-150000\evidence\` 的四份快照）。**夹具必须来自
    /// 真机实录**（本批纪律：状态/形态类夹具用「看起来也行」的相邻态曾在门链两端各
    /// 埋一个 Critical——T2 的 Processing vs 真机 Idle）。
    mod real_frames {
        /// 真机**忙态**底栏（claude 2.1.251，`screen-t9-after-enter-busy.txt` 末行逐字）
        pub const BUSY: &str =
            "  ⏵⏵ accept edits on (shift+tab to cycle) ·esc to interrupt ·←for agents";
        /// 真机**空闲态**底栏（`screen-t6-claude-before.txt` 末行逐字）
        pub const IDLE: &str = "  ⏵⏵ accept edits on (shift+tab to cycle) · ← for agents";
    }

    /// 脚本化屏源构造器（`TurnStopMode::Scripted` 的测试装配）：返回（模式, 共享队列）
    /// ——调用后共享队列的**剩余帧数**即「还没读的拍数」，据此可断言命中即停。
    fn scripted(frames: Vec<Option<Vec<String>>>) -> (TurnStopMode, ScriptedScreens) {
        let q: ScriptedScreens = std::sync::Arc::new(std::sync::Mutex::new(
            std::collections::VecDeque::from(frames),
        ));
        // 窗在 `wait_turn_stopped` 里按调用时的**剩余帧数**算（`len().max(1)`，见
        // Scripted 分支）——故构造器只回队列，不需要另算窗
        (TurnStopMode::Scripted(q.clone()), q)
    }

    fn frame(line: &str) -> Option<Vec<String>> {
        Some(vec![line.to_string()])
    }

    /// F03 repair round 2 夹具：运行中 claude + Esc 成功后会话转可输入，并把扫描纪元
    /// 推进到 `next_epoch`（模拟「等停窗口内已启动、停后才发布」的扫描）。
    fn running_claude_state_with_stop_and_scan_bump(
        sid: &str,
        pid: u32,
        content: &str,
        next_epoch: u64,
    ) -> (
        std::sync::Arc<crate::remote::server::RemoteState>,
        std::sync::Arc<FakeInjector>,
    ) {
        let live = live_sessions(vec![sess(sid, SessionStatus::Processing, pid)]);
        let inj = FakeInjector::ok_with_key_hook({
            let live = live.clone();
            let target = sid.to_string();
            std::sync::Arc::new(move |key: &str| {
                if key == "esc" {
                    set_status(&live, &target, SessionStatus::Waiting);
                    // barrier 在 Stopped 之后采样：此扫描启动于 barrier 之前
                    crate::adapter::scan_bus::set_scan_epoch_for_test(next_epoch);
                }
            })
        });
        let st = std::sync::Arc::new(state_full_plain(live, inj.clone()));
        st.store.with(|c| enq(c, sid, content));
        (st, inj)
    }
    /// F03 场景夹具：运行中 claude + Esc 成功后会话转可输入（不推进扫描纪元）。
    fn running_claude_state_with_stop(
        sid: &str,
        pid: u32,
        content: &str,
    ) -> (
        std::sync::Arc<crate::remote::server::RemoteState>,
        std::sync::Arc<FakeInjector>,
    ) {
        let live = live_sessions(vec![sess(sid, SessionStatus::Processing, pid)]);
        let inj = FakeInjector::ok_with_key_hook({
            let live = live.clone();
            let target = sid.to_string();
            std::sync::Arc::new(move |key: &str| {
                if key == "esc" {
                    set_status(&live, &target, SessionStatus::Waiting);
                }
            })
        });
        let st = std::sync::Arc::new(state_full_plain(live, inj.clone()));
        st.store.with(|c| enq(c, sid, content));
        (st, inj)
    }

    /// **主回归锁（本 bug 的形态）**：运行中 claude 插队——真机忙屏 → 真机空闲屏 ×2 →
    /// 断言 **① 等到了稳定判据才投递正文**（屏读确实发生在正文注入之前，且稳定成立即停）、
    /// **② 回执 = Sent**（回合确认已停）。
    ///
    /// 夹具三帧都是**真机原文**（忙态含 `·esc to interrupt ·`；空闲态是 `· ← for agents`）。
    /// 两帧空闲是**稳定闸**（`confirm::TURN_STOP_STABLE_FRAMES`）要的「连续一致」。
    ///
    /// 还原动作（变异A）：把 `wait_turn_stopped` 的调用删掉（等价旧实现：不等判据直接
    /// 投递）→ 本测试的「屏读帧数断言」先红（帧不被消费，`remaining == 3`）；
    /// 另一路（更贴近旧实现）把屏源改成恒 `None`（等价旧 `wait_input_drained` 恒立刻
    /// 返回）→ 回执仍会是 Sent 但帧数断言会红。
    #[test]
    fn interrupt_jump_waits_for_turn_stop_before_delivering() {
        let (st, inj) = running_claude_state_with_stop("s-turn1", 4250, "插队消息");
        let (mode, queue) = scripted(vec![
            frame(real_frames::BUSY),
            frame(real_frames::IDLE),
            frame(real_frames::IDLE),
        ]);
        let outcome = flush_one_scripted(&st, "s-turn1", true, mode);
        assert_eq!(
            outcome,
            FlushOutcome::Sent,
            "屏读到**稳定**的「回合已停」+ 目标未变 + 投递成功 → Sent（这是修好后的形态）"
        );
        // 命中即停：三帧用完（只读 3 拍，不是读满 30 拍）
        assert_eq!(
            queue.lock().unwrap().len(),
            0,
            "只读 3 拍即命中停止（D20(a)——剩余帧必须为 0，且不得多读）"
        );
        // Esc 先于正文（T9 序保持），正文恰一次
        let ops = inj.ops();
        assert_eq!(ops[0], "key:esc", "{ops:?}");
        assert!(ops[1].starts_with("text:"), "{ops:?}");
        assert!(ops[1].contains("插队消息"));
        assert_eq!(inj.recorded().len(), 1, "**正文恰一次**");
        assert!(pending_contents(&st, "s-turn1").is_empty(), "Sent 行已消费");
    }

    /// **★ 必修项 3 端到端锁：重绘瞬态（缺底栏一拍）不得让插队提前投递**。
    ///
    /// 序列 = [忙态, **缺底栏一拍**, 忙态, 空闲, 空闲]——第 2 拍是重绘瞬态（单帧判据
    /// 下恒判「已停」）。断言：**投递发生在稳定判据成立之后**（帧全被消费到第 5 拍）
    /// 且回执 = Sent。
    ///
    /// 判别力：**若没有稳定闸**，第 2 拍即返回 `Stopped` → 只消费 2 帧、正文在第 2 拍
    /// 之后就被投递（= 本必修项要杀的「窄化形态」）→ 本测试的帧数断言的剩余帧会是 3
    /// 而不是 0。
    ///
    /// 还原动作（变异E）：把稳定闸拆掉（单帧即判停）→ 本测试先红（`remaining == 3`，
    /// 且第 2 拍之后即投递 = 正文落进仍在跑的回合）。
    #[test]
    fn interrupt_jump_never_delivers_on_redraw_transient() {
        let (st, inj) =
            running_claude_state_with_stop("s-turn6", 4255, "重绘瞬态期间不该投递的消息");
        // 第 2 帧 = 重绘瞬态：底栏整行缺失（既无忙态串，也无正常底栏）
        let redraw_missing = Some(vec![
            String::new(),
            "  ⎿  Tip: Name your conversations with /rename".to_string(),
        ]);
        let (mode, queue) = scripted(vec![
            frame(real_frames::BUSY),
            redraw_missing,
            frame(real_frames::BUSY),
            frame(real_frames::IDLE),
            frame(real_frames::IDLE),
        ]);
        let outcome = flush_one_scripted(&st, "s-turn6", true, mode);
        assert_eq!(outcome, FlushOutcome::Sent, "稳定判据最终成立 → Sent");
        assert_eq!(
            queue.lock().unwrap().len(),
            0,
            "**关键断言**：帧读到第 5 拍才停——第 2 拍的瞬态不得让插队提前投递\
             （若无稳定闸，这里会剩 3 帧 = 第 2 拍就投递 = 窄化形态）"
        );
        // 投递确实发生（且只有正文一次 + Esc 一次）
        assert_eq!(inj.recorded().len(), 1, "正文照投（稳定判据成立后）");
        let ops = inj.ops();
        assert_eq!(ops[0], "key:esc", "Esc 仍先于正文：{ops:?}");
        assert!(ops[1].contains("重绘瞬态期间不该投递的消息"), "{ops:?}");
    }

    // ==== 批次戊 E1①：撤回窗口防护（A1 危害的端到端锁）====

    /// e-stage2 屏读夹具读取（confirm::tests 同款；跨测试模块不共享私有 helper，
    /// 就地 12 行复制——两处消费同一夹具目录，单一事实源是夹具文件本身）
    #[cfg(test)]
    fn e_stage2_screen(name: &str) -> Vec<String> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/e-stage2")
            .join(name);
        let raw =
            std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("读取夹具失败 {path:?}: {e}"));
        raw.trim_start_matches('\u{feff}')
            .lines()
            .filter(|l| !l.starts_with("# "))
            .map(|l| l.trim_end_matches('\r').to_string())
            .collect()
    }

    /// **F03 repair round 4：旧等待帧残留、最终重读帧干净 → 允许发送**。
    /// （最终帧是唯一权威；不再用补扫前 `last_frame` 消费行。）
    ///
    /// 夹具=戊探F s2a 真机整屏（撤回态）只用于等待窗；最终帧显式设为干净 idle。
    #[test]
    fn interrupt_jump_old_residue_final_clean_delivers() {
        let (st, inj) = running_claude_state_with_stop("s-res", 4270, "旧残留但最终干净");
        let recall = e_stage2_screen("claude-recall-state.txt");
        assert!(
            super::super::confirm::claude_input_line_has_residue(&recall),
            "前提自证：旧帧本身必须判残留（判据纯核在 confirm::tests）"
        );
        set_final_frame_for_test(Some(vec![real_frames::IDLE.to_string()]));
        // 等待窗：忙 → 撤回态 ×2（Stopped，旧帧有残留）；最终帧干净 → 允许发送
        let (mode, queue) = scripted(vec![
            frame(real_frames::BUSY),
            Some(recall.clone()),
            Some(recall),
        ]);
        let outcome = flush_one_scripted(&st, "s-res", true, mode);
        assert_eq!(
            outcome,
            FlushOutcome::Sent,
            "旧帧残留被最终干净帧覆盖 → 正常发送（不消费行）"
        );
        assert_eq!(queue.lock().unwrap().len(), 0, "3 拍读完");
        assert_eq!(
            inj.ops(),
            vec!["key:esc".to_string(), "text:旧残留但最终干净".to_string()],
            "最终帧干净 → Esc 后正文恰一次：{:?}",
            inj.ops()
        );
        assert_eq!(inj.recorded().len(), 1);
        assert!(visible_contents(&st, "s-res").is_empty(), "Sent 行已消费");
    }

    /// **E1 对照锁**：Esc 后屏读到**中断态**（`Interrupted` 标记 + composer 空，
    /// 夹具=戊探F s2b 真机整屏）→ 照常投递（无残留），回执 Sent——防护不得误伤
    /// 正常插队。
    #[test]
    fn interrupt_jump_delivers_when_input_clean_after_stop() {
        let (st, inj) = running_claude_state_with_stop("s-cln", 4271, "干净输入行的正常插队");
        let interrupted = e_stage2_screen("claude-interrupted-state.txt");
        let (mode, queue) = scripted(vec![
            frame(real_frames::BUSY),
            Some(interrupted.clone()),
            Some(interrupted),
        ]);
        let outcome = flush_one_scripted(&st, "s-cln", true, mode);
        assert_eq!(outcome, FlushOutcome::Sent, "无残留 → 照常投递");
        assert_eq!(queue.lock().unwrap().len(), 0);
        let ops = inj.ops();
        assert_eq!(ops[0], "key:esc", "{ops:?}");
        assert!(ops[1].contains("干净输入行的正常插队"), "{ops:?}");
    }

    /// **codex 半步失败如实回执**：草稿写入成功、Tab 失败（key_fail）→ Failed 且
    /// 文案带「Tab 入队失败（草稿已入 composer…）」——滞留面如实透出，不冒充成功
    /// （用户需人工检查终端，盲目重试会叠加正文）。
    #[test]
    fn codex_jump_tab_failure_reports_honest_failure() {
        let inj = std::sync::Arc::new(FakeInjector {
            calls: std::sync::Mutex::new(Vec::new()),
            ops: std::sync::Mutex::new(Vec::new()),
            fail: None,
            key_fail: Some("按键写入失败（假体）"),
            key_fail_on: None,
            inject_hook: None,
            key_hook: None,
            release_fault: None,
            release_fault_text: None,
            release_fault_key: None,
        });
        // 可输入态才允许 codex 键序写入（运行中由 steer_unverified 硬门前置拦截）
        let mut s = sess("s-cxf", SessionStatus::Idle, 4272);
        s.agent_type = AgentType::Codex;
        let st = state_with(vec![s], inj.clone());
        st.store.with(|c| {
            inject_queue::enqueue_conn(
                c,
                "s-cxf",
                "codex",
                "dev-1",
                "测试设备",
                "codex 半步失败",
                1000,
            )
        });
        let outcome = flush_one(&st, "s-cxf", true);
        let FlushOutcome::Failed(e) = outcome else {
            panic!("半步失败必须 Failed，实际 {outcome:?}")
        };
        assert!(
            e.contains("Tab 入队失败"),
            "失败文案必须指出滞留面（草稿已入 composer）：{e}"
        );
        assert_eq!(
            inj.ops(),
            vec!["draft:codex 半步失败".to_string(), "key:tab".to_string()],
            "Tab 失败后不得再发 Esc（消息滞留 composer，后续键会打到错误态；key 的 op 记录先于报错）"
        );
    }

    /// **第八轮复审 Important 1（队列臂）**：写入成功但控制台复位失败时，
    /// 队列必须按「已写入」收口——派发屏障（dispatch）已提交、行被消费、
    /// 绝不落成普通未发送失败（否则诱导重发 = 双发）。
    #[test]
    fn release_fault_after_write_keeps_dispatch_and_never_reports_plain_unsent() {
        // 故障只打在**正文**写入（Claude 单段）——精确证明来源。
        let inj = FakeInjector::text_release_fault(0x1234);
        let st = state_with(vec![sess("s-relf", SessionStatus::Idle, 4281)], inj.clone());
        st.store.with(|c| {
            inject_queue::enqueue_conn(c, "s-relf", "claude", "dev-1", "测试设备", "已写入", 1000)
        });
        let dispatch = flush_one_detailed(&st, "s-relf", false);
        // **已确认送达是权威终态**：复位故障不得把它降级成 Failed / 可重发。
        assert_eq!(
            dispatch.outcome,
            FlushOutcome::Sent,
            "Confirmed + 复位失败必须仍是 Sent（不得变 Failed）"
        );
        assert_eq!(
            dispatch.release_warning,
            Some(0x1234),
            "复位故障必须作为独立警告透出"
        );
        assert_eq!(
            inj.recorded(),
            vec![(4281, "已写入".to_string())],
            "正文只允许写入一次（复位故障不得触发重投）"
        );
        let (queued, sent_at) = st.store.with(|c| {
            let visible = inject_queue::visible_for_session_tool_conn(c, "s-relf", "claude").len();
            let row = c
                .query_row(
                    "SELECT sent_at FROM inject_queue WHERE session_id=?1",
                    ["s-relf"],
                    |r| r.get::<_, Option<i64>>(0),
                )
                .unwrap_or(None);
            (visible, row)
        });
        assert_eq!(
            queued, 0,
            "已写入的行必须被消费（不再 pending，重投即双发）"
        );
        assert!(sent_at.is_some(), "行必须落成已发送（sent_at 非空）");
        let audits = st
            .store
            .with(|c| crate::database::dao::write_audit::recent_conn(c, 10));
        assert_eq!(audits.len(), 1, "只应有一条投递审计：{audits:?}");
        assert_eq!(audits[0].action, "flush", "{audits:?}");
        assert_eq!(
            audits[0].result, "ok",
            "已确认送达 + 复位失败不得落 failed 审计：{audits:?}"
        );
    }

    /// **第九轮复审 Important 2（队列多阶段）**：草稿已在含复位故障的情况下写入、
    /// 随后 Tab 失败——必须保留「草稿已入 composer」进度与复位故障，不得误报零写。
    #[test]
    fn codex_jump_tab_failure_after_release_fault_keeps_progress() {
        let inj = std::sync::Arc::new(FakeInjector {
            calls: std::sync::Mutex::new(Vec::new()),
            ops: std::sync::Mutex::new(Vec::new()),
            fail: None,
            key_fail: Some("按键写入失败（假体）"),
            key_fail_on: None,
            inject_hook: None,
            key_hook: None,
            release_fault: Some(0x1234),
            release_fault_text: None,
            release_fault_key: None,
        });
        let mut s = sess("s-relf-tab", SessionStatus::Idle, 4282);
        s.agent_type = AgentType::Codex;
        let st = state_with(vec![s], inj.clone());
        st.store.with(|c| {
            inject_queue::enqueue_conn(
                c,
                "s-relf-tab",
                "codex",
                "dev-1",
                "测试设备",
                "草稿已写",
                1000,
            )
        });
        let dispatch = flush_one_detailed(&st, "s-relf-tab", true);
        let FlushOutcome::Failed(e) = &dispatch.outcome else {
            panic!("Tab 失败必须 Failed，实际 {:?}", dispatch.outcome)
        };
        assert!(
            e.contains("Tab 入队失败") && e.contains("草稿已入 composer"),
            "必须如实保留草稿已写进度：{e}"
        );
        assert!(
            e.contains("INJECT_ATTACH_RELEASE_FAILED"),
            "必须保留已收集的复位故障：{e}"
        );
        assert_eq!(
            dispatch.release_warning,
            Some(0x1234),
            "复位故障必须作为独立警告透出"
        );
        assert_eq!(
            inj.ops(),
            vec!["draft:草稿已写".to_string(), "key:tab".to_string()],
            "草稿写入后 Tab 失败即止（不得继续发后续键）"
        );
    }

    /// **第九轮复审 Important 2（队列最终一步）**：最终步写入成功但复位失败——
    /// 写入已发生，不得报零写；回执按已写事实收口并带独立警告。
    #[test]
    fn release_fault_on_final_write_never_reports_zero_write() {
        let inj = FakeInjector::text_release_fault(0x2345);
        let st = state_with(
            vec![sess("s-relf-fin", SessionStatus::Idle, 4283)],
            inj.clone(),
        );
        st.store.with(|c| {
            inject_queue::enqueue_conn(c, "s-relf-fin", "claude", "dev-1", "测试设备", "最终", 1000)
        });
        let dispatch = flush_one_detailed(&st, "s-relf-fin", false);
        assert_eq!(
            dispatch.release_warning,
            Some(0x2345),
            "最终步复位故障必须透出"
        );
        assert!(
            matches!(
                dispatch.outcome,
                FlushOutcome::Sent | FlushOutcome::Submitted { .. }
            ),
            "已写入不得落成 Failed/零写：{:?}",
            dispatch.outcome
        );
        assert_eq!(inj.recorded(), vec![(4283, "最终".to_string())], "只写一次");
    }

    /// **第九轮复审 Important 3（Tab 成功 → Esc 失败）**：消息已入宿主队列，阶段必须
    /// 如实标「Tab 已入队」而非「草稿在 composer」，并保留复位故障独立警告。
    #[test]
    fn codex_jump_esc_failure_after_tab_reports_enqueued_stage() {
        let inj = FakeInjector::failing_key_with_release_fault("esc", 0x3456);
        let mut s = sess("s-esc-stage", SessionStatus::Idle, 4284);
        s.agent_type = AgentType::Codex;
        let st = state_with(vec![s], inj.clone());
        st.store.with(|c| {
            inject_queue::enqueue_conn(
                c,
                "s-esc-stage",
                "codex",
                "dev-1",
                "测试设备",
                "已入队",
                1000,
            )
        });
        let dispatch = flush_one_detailed(&st, "s-esc-stage", true);
        let FlushOutcome::Failed(e) = &dispatch.outcome else {
            panic!("Esc 失败必须 Failed，实际 {:?}", dispatch.outcome);
        };
        assert!(
            e.contains("Esc 直插失败") && e.contains("消息已入 codex 队列"),
            "必须如实标「Tab 已入队」：{e}"
        );
        assert!(
            !e.contains("草稿已入 composer"),
            "Tab 成功后阶段不得退回草稿态：{e}"
        );
        assert!(
            e.contains("INJECT_ATTACH_RELEASE_FAILED"),
            "必须保留复位故障：{e}"
        );
        assert_eq!(dispatch.release_warning, Some(0x3456));
        assert_eq!(
            inj.ops(),
            vec![
                "draft:已入队".to_string(),
                "key:tab".to_string(),
                "key:esc".to_string()
            ],
            "顺序必须是 草稿→Tab→Esc"
        );
        // 屏障已提交：行被消费（Sent 之外的失败也不能留给后继重复派发）。
        let queued = st
            .store
            .with(|c| inject_queue::visible_for_session_tool_conn(c, "s-esc-stage", "codex").len());
        assert_eq!(queued, 0, "Tab 成功后失败也必须提交收口（不得重复派发）");
    }

    /// **第九轮复审 Important 3（多步最终键写入后复位失败）**：Codex 三键全成功但
    /// 末步（Esc）复位失败 → 写入事实保留（不报零写）、警告独立透出、只写一次。
    #[test]
    fn codex_jump_final_key_release_fault_keeps_written_fact() {
        // **只**在最终键 Esc 注入复位故障（草稿/Tab 正常）——证明警告来自终键。
        let inj = FakeInjector::key_release_fault("esc", 0x4567);
        let mut s = sess("s-final-key", SessionStatus::Idle, 4285);
        s.agent_type = AgentType::Codex;
        let st = state_with(vec![s], inj.clone());
        st.store.with(|c| {
            inject_queue::enqueue_conn(
                c,
                "s-final-key",
                "codex",
                "dev-1",
                "测试设备",
                "最终键",
                1000,
            )
        });
        let dispatch = flush_one_detailed(&st, "s-final-key", true);
        assert_eq!(
            dispatch.release_warning,
            Some(0x4567),
            "最终键（Esc）复位失败必须透出独立警告"
        );
        assert_eq!(
            dispatch.written_stage,
            Some(WriteStage::FinalKey),
            "阶段必须是最终键"
        );
        assert!(
            matches!(
                dispatch.outcome,
                FlushOutcome::Sent | FlushOutcome::Submitted { .. } | FlushOutcome::Failed(_)
            ),
            "不得出现零写形态：{:?}",
            dispatch.outcome
        );
        if let FlushOutcome::Failed(e) = &dispatch.outcome {
            assert!(
                !e.contains("INJECT_ATTACH_RELEASE_FAILED")
                    || e.contains("已写入")
                    || e.contains("Esc")
                    || e.contains("队列"),
                "失败文案不得暗示零写：{e}"
            );
        }
        assert_eq!(inj.recorded().len(), 1, "正文只写一次");
        assert_eq!(
            inj.ops(),
            vec![
                "draft:最终键".to_string(),
                "key:tab".to_string(),
                "key:esc".to_string()
            ]
        );
    }

    /// **F03 场景②：等回合停超时（StillRunning）→ Held**（正文零注入、行保持
    /// pending）。旧口径「超时仍照投 + 回执降级 Submitted」被本硬门取代——那正是
    /// 2026-09-22 实机 bug 的形态（消息落进旧回合内部队列）。
    #[test]
    fn interrupt_jump_still_busy_holds_without_text() {
        let inj = FakeInjector::ok();
        let st = state_with(
            vec![sess("s-turn2", SessionStatus::Processing, 4251)],
            inj.clone(),
        );
        st.store.with(|c| enq(c, "s-turn2", "不得落进旧回合的消息"));
        // 三帧全忙（窗尽仍未停）
        let (mode, queue) = scripted(vec![
            frame(real_frames::BUSY),
            frame(real_frames::BUSY),
            frame(real_frames::BUSY),
        ]);
        let outcome = flush_one_scripted(&st, "s-turn2", true, mode);
        assert_eq!(
            outcome,
            FlushOutcome::Held(HELD_REASON_STOP_UNCONFIRMED.to_string()),
            "窗尽仍未读到「回合已停」→ Held（不冒充 Sent/Submitted，也不落 failed）"
        );
        assert_eq!(queue.lock().unwrap().len(), 0, "窗内读满 3 拍（无提前停）");
        assert!(
            inj.recorded().is_empty(),
            "未证实停止 → 正文零注入（实际 {:?}）",
            inj.recorded()
        );
        assert_eq!(
            inj.ops(),
            vec!["key:esc".to_string()],
            "只允许 Esc 中断尝试，不得再发正文"
        );
        assert_eq!(
            held_reason_of(&st, "s-turn2", "不得落进旧回合的消息").as_deref(),
            Some(HELD_REASON_STOP_UNCONFIRMED),
            "Held 行必须持久 held（不可自动领取）"
        );
        assert!(
            pending_contents(&st, "s-turn2").is_empty(),
            "held 行不属于 pending"
        );
        let audits = st.store.with(|c| write_audit::recent_conn(c, 10));
        assert_eq!(audits.len(), 1);
        assert_eq!(
            audits[0].result,
            format!("deferred:{HELD_REASON_STOP_UNCONFIRMED}")
        );
    }

    /// **F03 场景③a：屏读不可用（Unverifiable）→ Held**——「没读到」既不是
    /// 「停了」也不是「没停」，不得继续注入正文。
    #[test]
    fn interrupt_jump_screen_unavailable_holds_without_text() {
        let inj = FakeInjector::ok();
        let st = state_with(
            vec![sess("s-turn3", SessionStatus::Processing, 4252)],
            inj.clone(),
        );
        st.store.with(|c| enq(c, "s-turn3", "无屏读时的插队消息"));
        let (mode, queue) = scripted(vec![None]);
        let outcome = flush_one_scripted(&st, "s-turn3", true, mode);
        assert_eq!(
            outcome,
            FlushOutcome::Held(HELD_REASON_STOP_UNCONFIRMED.to_string()),
            "屏读不可用 → 无法确认回合已停 → Held"
        );
        assert_eq!(
            queue.lock().unwrap().len(),
            0,
            "首拍 None 即返回（不空转满窗）"
        );
        assert!(
            inj.recorded().is_empty(),
            "正文必须零注入（实际 {:?}）",
            inj.recorded()
        );
        assert_eq!(inj.ops(), vec!["key:esc".to_string()]);
        assert_eq!(
            held_reason_of(&st, "s-turn3", "无屏读时的插队消息").as_deref(),
            Some(HELD_REASON_STOP_UNCONFIRMED),
            "Held 行必须持久 held"
        );
    }

    /// **F03 场景④：等停期间目标 pid 变化 → Held**（正文零注入、行持久 held）。
    /// 屏读已判停，但重读新鲜快照发现终端目标换人——不得把用户消息打进新目标。
    #[test]
    fn interrupt_jump_target_pid_change_holds_without_text() {
        let live = live_sessions(vec![sess("s-turn7", SessionStatus::Processing, 4256)]);
        let inj = FakeInjector::ok_with_key_hook({
            let live = live.clone();
            std::sync::Arc::new(move |key: &str| {
                if key == "esc" {
                    // 等停窗口内终端目标换人（同会话 id/工具，pid 变）
                    set_pid(&live, "s-turn7", 9999);
                }
            })
        });
        let st = std::sync::Arc::new(state_full_plain(live, inj.clone()));
        st.store
            .with(|c| enq(c, "s-turn7", "不得投递给新目标的正文"));
        let (mode, _queue) = scripted(vec![
            frame(real_frames::BUSY),
            frame(real_frames::IDLE),
            frame(real_frames::IDLE),
        ]);
        let outcome = flush_one_scripted(&st, "s-turn7", true, mode);
        assert_eq!(
            outcome,
            FlushOutcome::Held(HELD_REASON_TARGET_CHANGED.to_string()),
            "目标 pid 变化 → Held"
        );
        assert!(
            inj.recorded().is_empty(),
            "目标已变 → 正文零注入（实际 {:?}）",
            inj.recorded()
        );
        assert_eq!(inj.ops(), vec!["key:esc".to_string()]);
        assert_eq!(
            held_reason_of(&st, "s-turn7", "不得投递给新目标的正文").as_deref(),
            Some(HELD_REASON_TARGET_CHANGED),
            "Held 行必须持久 held"
        );
    }

    /// **F03 补充：屏读判停但状态仍为运行中（证据矛盾）→ Held**——状态复核是
    /// 目标身份硬门的一部分，不因屏读单源结论而放行。
    #[test]
    fn interrupt_jump_still_running_status_after_stop_holds() {
        let inj = FakeInjector::ok();
        let st = state_with(
            vec![sess("s-turn8", SessionStatus::Processing, 4257)],
            inj.clone(),
        );
        st.store.with(|c| enq(c, "s-turn8", "状态仍运行不得投递"));
        // 屏读帧全部「无忙态串」，但会话状态仍是 Processing（watcher 尚未收敛）
        let (mode, _queue) = scripted(vec![frame(real_frames::IDLE), frame(real_frames::IDLE)]);
        let outcome = flush_one_scripted(&st, "s-turn8", true, mode);
        assert_eq!(
            outcome,
            FlushOutcome::Held(HELD_REASON_STOP_UNCONFIRMED.to_string()),
            "状态仍运行 → 不得视为已停"
        );
        assert!(inj.recorded().is_empty(), "正文零注入");
        assert_eq!(
            held_reason_of(&st, "s-turn8", "状态仍运行不得投递").as_deref(),
            Some(HELD_REASON_STOP_UNCONFIRMED),
            "Held 行必须持久 held"
        );
    }

    /// **空闲态 claude 与运行中 kimi 的等停面分列**：空闲态 claude 无回合可停 →
    /// 不发 Esc、不读屏、Sent；运行中 kimi 无已验证原生 steer → **任何写入前 Held**
    /// （repair①），同样不进入等停窗口、屏源帧不得被消费。
    ///
    /// 还原动作（变异D）：去掉 `supports_interrupt`/steer 前置门 → 本测试的帧数
    /// 或 ops 断言先红。
    #[test]
    fn turn_stop_wait_only_applies_to_running_claude_jump() {
        // ① 空闲态 claude + jump：无回合可停 → 不读屏（帧原样剩余）+ Sent
        let inj = FakeInjector::ok();
        let st = state_with(
            vec![sess("s-turn4", SessionStatus::Idle, 4253)],
            inj.clone(),
        );
        st.store.with(|c| enq(c, "s-turn4", "空闲态消息"));
        let (mode, queue) = scripted(vec![frame(real_frames::BUSY), frame(real_frames::BUSY)]);
        assert_eq!(
            flush_one_scripted(&st, "s-turn4", true, mode),
            FlushOutcome::Sent
        );
        assert_eq!(
            queue.lock().unwrap().len(),
            2,
            "空闲态不发 Esc → 等回合停整段不执行（屏源零消费）"
        );
        assert_eq!(inj.ops().len(), 1, "只有正文一次注入（无 Esc）");

        // ② 非 claude（kimi）+ 运行中 + jump：F03 repair① 起运行中无已验证原生
        // steer → **任何写入前 Held**（不再直接投递排队）；屏源帧不得被消费。
        // 队列行的 agent_type 必须与快照会话同工具（快照复核按 (tool, id) 复合匹配，
        // 否则判 Suspended——见 `try_flush_with` 的匹配注）
        let inj2 = FakeInjector::ok();
        let mut s = sess("s-turn5", SessionStatus::Processing, 4254);
        s.agent_type = AgentType::Kimi;
        let st2 = state_with(vec![s], inj2.clone());
        st2.store.with(|c| {
            inject_queue::enqueue_conn(
                c,
                "s-turn5",
                "kimi",
                "dev-1",
                "测试设备",
                "kimi 插队消息",
                1000,
            )
        });
        let (mode2, queue2) = scripted(vec![frame(real_frames::BUSY), frame(real_frames::BUSY)]);
        assert_eq!(
            flush_one_scripted(&st2, "s-turn5", true, mode2),
            FlushOutcome::Held(HELD_REASON_STEER_UNVERIFIED.to_string()),
            "kimi 运行中无原生 steer → Held（任何写入前）"
        );
        assert_eq!(
            queue2.lock().unwrap().len(),
            2,
            "不进入等回合停（屏源零消费）"
        );
        assert!(
            inj2.ops().is_empty(),
            "运行中 kimi 不得先写正文/控制键：{:?}",
            inj2.ops()
        );
        assert_eq!(
            held_reason_of(&st2, "s-turn5", "kimi 插队消息").as_deref(),
            Some(HELD_REASON_STEER_UNVERIFIED)
        );
    }

    // ==== D24（T13-T，2026-11-26）：通用终端逐回合派发 ====
    //
    // 共同顺序向量：A 运行中入队 B、C → A 的单一自然终态只派 B → 重复跃迁事件 /
    // 60s 扫表 / 启动对账 / 迟到回执都不派 C → B 开启的回合自然终态才派 C。
    // 断言**实际出站调用与正文**（不是「队列行消失」）。

    /// 同一自然终态被多个唤醒路径（直接再触发 / 60s 扫表 / 启动对账）重复使用时，
    /// 通用队列不得把后继 C 也派出去。
    ///
    /// 基线缺陷：`flush_one` 每次只领一条（队首逐项领取已在基线），但**没有
    /// 「本终态已派发过」的记忆**——A 的自然终态先派 B；随后同一终态上的扫表/
    /// 对账会再次取队首 C 并注入，违反 D24「等其开启的回合结束再派下一条」。
    /// 本测是实现前先红的回归锁（红灯证据：C 被重复唤醒派出）。
    ///
    /// 首条派发走**显式**入口（`flush_one`，用户意图不需要自然终态证据）；后继
    /// 补投走自动路径，故屏障语义照常钉住。
    ///
    /// **R03-4（Major C）夹具迁移**：快照改用 [`sess_completed`] 显式声明完成证据
    /// （`Idle + Completed`，pid=82 与屏障 `target_pid` 一致）。旧夹具是
    /// `Idle + Unknown`——那样 sweep/reconcile 会在终态门外提前 `Deferred`，
    /// **根本走不到屏障门**，用例就不再验证「同一终态已派过」这条纪律了。
    ///
    /// 变异自检：若移除屏障（`barrier_gate_allows_auto` 恒 true），本用例会在
    /// 最后一次 `assert_eq!(fake.recorded(), vec![(82, "B 首条")], ...)` 处失败
    /// （C 会被 sweep/reconcile 派出，实际两条正文）。
    #[test]
    fn d23_same_terminal_repeated_wakes_do_not_relay_follower() {
        let fake = FakeInjector::ok();
        let st = std::sync::Arc::new(state_with(
            vec![sess_completed("s-d23red", SessionStatus::Idle, 82)],
            fake.clone(),
        ));
        st.store.with(|c| {
            enq(c, "s-d23red", "B 首条");
            enq(c, "s-d23red", "C 次条");
        });

        // 单一自然终态：队首 B 派出（恰一条）
        assert_eq!(flush_one(&st, "s-d23red", false), FlushOutcome::Sent);
        assert_eq!(
            fake.recorded(),
            vec![(82u32, "B 首条".to_string())],
            "自然终态第一拍只派队首一条"
        );

        // 重复唤醒：同一终态上的扫表 + 启动对账（均走 reconcile → flush_one）
        sweep_if_pending(&st);
        reconcile_once(&st);

        assert_eq!(
            fake.recorded(),
            vec![(82u32, "B 首条".to_string())],
            "同一自然终态的重复唤醒不得派发后继 C（D24 逐回合派发）"
        );
    }

    /// 完整 D24 顺序向量（状态边沿 + 多唤醒路径 + 迟到回执）：
    /// A 运行中入队 B/C → A 的单一自然终态只派 B → 重复触发 / 60s 扫表 / 启动对账 /
    /// 迟到回执都不派 C → B 开启的回合自然终态才派 C 一次。
    ///
    /// `Idle` 在本向量里充当「A 回合自然结束、agent 把光标交回输入框」的完成态
    /// （R03：`Waiting` 不再是自动接力的自然终态；对话框在场由 `dialog_probe` 拦下，
    /// 见专测）。
    /// review 修复轮次 2/4：运行中快照不推进闸门，B 的回合起跑改由**扫描纪元晚于
    /// 派发提交边界**的运行事件证明（生产唯一证据源）。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn d23_terminal_vector_relays_one_item_per_natural_turn() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        crate::adapter::scan_bus::set_scan_epoch_for_test(1);
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess("s-d23vec", SessionStatus::Processing, 90)]);
        let st = std::sync::Arc::new(state_full(
            live.clone(),
            fake.clone(),
            std::sync::Arc::new(|_, _, _| true),
            std::sync::Arc::new(|_, _| Some(Vec::new())),
        ));
        let (b_id, _c_id) = st
            .store
            .with(|c| (enq(c, "s-d23vec", "B 首条"), enq(c, "s-d23vec", "C 次条")));

        // A 仍在运行：自动接力不投递（运行中三态都不是自然终态）
        for status in [
            SessionStatus::Processing,
            SessionStatus::Thinking,
            SessionStatus::Compacting,
        ] {
            set_status(&live, "s-d23vec", status.clone());
            assert_eq!(
                flush_one_auto(&st, "s-d23vec"),
                FlushOutcome::Deferred,
                "{status:?} 是运行中，不是自然终态"
            );
        }
        assert!(fake.recorded().is_empty(), "运行中零出站");

        // A 的单一自然终态 → 只派队首 B（实际出站调用 + 正文）
        set_status_completed(&live, "s-d23vec", SessionStatus::Idle);
        assert_eq!(flush_one_auto(&st, "s-d23vec"), FlushOutcome::Sent);
        assert_eq!(
            fake.recorded(),
            vec![(90u32, "B 首条".to_string())],
            "单一自然终态只派队首一条"
        );

        // 重复跃迁事件（同状态再次触发）+ 60s 扫表 + 启动对账 + 迟到回执：
        // 都不得派 C
        assert_eq!(
            flush_one_auto(&st, "s-d23vec"),
            FlushOutcome::Deferred,
            "重复终态事件不得派后继"
        );
        sweep_if_pending(&st);
        reconcile_once(&st);
        let b_item = st
            .store
            .with(|c| inject_queue::get_conn(c, b_id))
            .expect("已派发行仍可取（审计痕迹）");
        assert_eq!(
            flush_given_if_pending(&st, &b_item, false),
            FlushOutcome::Deferred,
            "迟到回执/迟到唤醒对已派发行只作废，不得重投也不得派后继"
        );
        assert_eq!(
            fake.recorded(),
            vec![(90u32, "B 首条".to_string())],
            "C 不得被任何重复唤醒路径派出"
        );

        // B 开启的回合起跑：运行中快照**不**推进闸门（本轮裁决），必须由事件证明
        set_status(&live, "s-d23vec", SessionStatus::Processing);
        assert_eq!(
            flush_one_auto(&st, "s-d23vec"),
            FlushOutcome::Deferred,
            "B 回合运行中不派后继"
        );
        assert_eq!(fake.recorded().len(), 1, "运行中零出站");
        feed_events(
            &st,
            vec![transition(
                "s-d23vec",
                "idle",
                "processing",
                chrono::Utc::now().timestamp_millis(),
                2,
            )],
        )
        .await;

        // B 回合的自然终态 → 才派 C 一次
        set_status_completed(&live, "s-d23vec", SessionStatus::Idle);
        assert_eq!(flush_one_auto(&st, "s-d23vec"), FlushOutcome::Sent);
        assert_eq!(
            fake.recorded(),
            vec![(90u32, "B 首条".to_string()), (90u32, "C 次条".to_string()),],
            "B 的回合自然结束后才派 C（逐回合一条）"
        );

        // 收尾：队列空 + 同一终态再唤醒零出站
        assert_eq!(flush_one_auto(&st, "s-d23vec"), FlushOutcome::Deferred);
        sweep_if_pending(&st);
        assert_eq!(fake.recorded().len(), 2, "收尾不得多派");
        let audits = st.store.with(|c| write_audit::recent_conn(c, 10));
        assert_eq!(audits.len(), 2, "恰两条 flush 审计（B、C 各一）");
        assert!(audits
            .iter()
            .all(|a| a.action == "flush" && a.result == "ok"));
    }

    /// 状态边沿矩阵（R03 收紧口径）：派发后 **Idle / Finished** 仍被逐回合屏障挡在
    /// 同一终态预算内；**Waiting 根本不是自然终态**（`Undeterminable`），同样不派。
    /// 直到出现该条开启的回合的运行事件（扫描纪元晚于提交边界）后再回到
    /// `Idle`/`Finished` 才算新的自然终态。
    /// 同时钉住：运行中三态的任一**事件**都足以构成「回合已起跑」证据（快照不算）。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn d23_all_input_ready_states_share_one_terminal_budget() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        crate::adapter::scan_bus::set_scan_epoch_for_test(1);
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess_completed("s-d23edges", SessionStatus::Idle, 83)]);
        let st = std::sync::Arc::new(state_full(
            live.clone(),
            fake.clone(),
            std::sync::Arc::new(|_, _, _| true),
            std::sync::Arc::new(|_, _| Some(Vec::new())),
        ));
        st.store.with(|c| {
            enq(c, "s-d23edges", "B 首条");
            enq(c, "s-d23edges", "C 次条");
        });

        // 首个自然终态派 B
        assert_eq!(flush_one_auto(&st, "s-d23edges"), FlushOutcome::Sent);
        assert_eq!(fake.recorded().len(), 1);

        // 同一终态预算内：Waiting（R03：非终态）/ Idle / Finished 都不得再派
        for status in [
            SessionStatus::Waiting,
            SessionStatus::Idle,
            SessionStatus::Finished,
        ] {
            set_status(&live, "s-d23edges", status.clone());
            assert_eq!(
                flush_one_auto(&st, "s-d23edges"),
                FlushOutcome::Deferred,
                "{status:?} 不得在 B 回合未观察时派 C（Waiting 连终态都不是）"
            );
        }
        assert_eq!(fake.recorded().len(), 1, "零额外出站");

        // 任一运行中**事件**（扫描纪元晚于提交边界）= 回合已起跑 → 其后的可输入态
        // 才是新自然终态；运行中快照本身不推进（先钉住这一点）
        set_status(&live, "s-d23edges", SessionStatus::Thinking);
        assert_eq!(flush_one_auto(&st, "s-d23edges"), FlushOutcome::Deferred);
        assert_eq!(fake.recorded().len(), 1, "运行中快照不得推进闸门");
        feed_events(
            &st,
            vec![transition(
                "s-d23edges",
                "idle",
                "thinking",
                chrono::Utc::now().timestamp_millis(),
                2,
            )],
        )
        .await;
        set_status_completed(&live, "s-d23edges", SessionStatus::Finished);
        assert_eq!(flush_one_auto(&st, "s-d23edges"), FlushOutcome::Sent);
        assert_eq!(
            fake.recorded(),
            vec![(83u32, "B 首条".to_string()), (83u32, "C 次条".to_string()),]
        );
    }

    /// **等待审批/问答不是自然终态**（R03 更新口径）：`Waiting` + 屏读确认编号选项
    /// 对话框在场 → `WaitingForUser`，零出站；对话框被处理掉之后**同一 `Waiting`
    /// 仍不放行**（`Undeterminable`——没有完成态证据就不猜），只有终端给出
    /// `Idle`/`Finished` 且对话框不在场才算自然终态并派一条。
    /// 判据复用控制类注入的同一屏读结论（不重定义读屏规则）。
    #[test]
    fn d23_pending_dialog_is_not_natural_terminal() {
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess("s-d23dlg", SessionStatus::Waiting, 84)]);
        let present = std::sync::Arc::new(std::sync::Mutex::new(true));
        let probed: std::sync::Arc<std::sync::Mutex<Vec<(String, u32)>>> =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let dialog: std::sync::Arc<crate::remote::server::DialogProbeFn> = {
            let present = present.clone();
            let probed = probed.clone();
            std::sync::Arc::new(move |sid: &str, pid: u32| {
                probed
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push((sid.to_string(), pid));
                if *present.lock().unwrap_or_else(|e| e.into_inner()) {
                    Some(vec![
                        crate::inject::dialog::DialogOption {
                            number: 1,
                            label: "允许".into(),
                            highlighted: true,
                        },
                        crate::inject::dialog::DialogOption {
                            number: 2,
                            label: "拒绝".into(),
                            highlighted: false,
                        },
                    ])
                } else {
                    Some(Vec::new())
                }
            })
        };
        let st = std::sync::Arc::new(state_full(
            live.clone(),
            fake.clone(),
            std::sync::Arc::new(|_, _, _| true),
            dialog,
        ));
        st.store.with(|c| {
            enq(c, "s-d23dlg", "B 首条");
            enq(c, "s-d23dlg", "C 次条");
        });

        // 审批框在场：Waiting 不是自然终态（R03：WaitingForUser）
        assert_eq!(
            natural_terminal_evidence(
                &SessionStatus::Waiting,
                Some(true),
                crate::session::TurnTermination::Unknown,
            ),
            NaturalTerminal::WaitingForUser
        );
        assert_eq!(flush_one_auto(&st, "s-d23dlg"), FlushOutcome::Deferred);
        assert!(fake.recorded().is_empty(), "对话框在场零出站");
        assert_eq!(
            st.store
                .with(|c| inject_queue::pending_for_session_conn(c, "s-d23dlg").len()),
            2,
            "行保持 pending（不消费队首，等对话框处理后的可输入态）"
        );
        assert_eq!(
            *probed.lock().unwrap(),
            vec![("s-d23dlg".to_string(), 84)],
            "对话框探针必须按 (session_id, pid) 查询"
        );

        // 用户处理完对话框（屏上无编号选项簇）→ **同一 Waiting 仍不放行**：
        // 「无对话框」只能排除 WaitingForUser，证明不了回合自然结束（R03）
        *present.lock().unwrap() = false;
        assert_eq!(
            natural_terminal_evidence(
                &SessionStatus::Waiting,
                Some(false),
                crate::session::TurnTermination::Unknown,
            ),
            NaturalTerminal::Undeterminable
        );
        assert_eq!(flush_one_auto(&st, "s-d23dlg"), FlushOutcome::Deferred);
        assert!(
            fake.recorded().is_empty(),
            "对话框处理后 Waiting 仍不得出站（实际 {:?}）",
            fake.recorded()
        );
        assert_eq!(
            st.store
                .with(|c| inject_queue::pending_for_session_conn(c, "s-d23dlg").len()),
            2,
            "行仍保持 pending"
        );

        // 终端给出明确完成态（Idle）且对话框不在场 → 才是自然终态，派队首一条
        set_status_completed(&live, "s-d23dlg", SessionStatus::Idle);
        assert_eq!(flush_one_auto(&st, "s-d23dlg"), FlushOutcome::Sent);
        assert_eq!(fake.recorded(), vec![(84u32, "B 首条".to_string())]);

        // 后继仍被逐回合闸门挡住
        assert_eq!(flush_one_auto(&st, "s-d23dlg"), FlushOutcome::Deferred);
        assert_eq!(fake.recorded().len(), 1);
    }

    /// 显式插队（jump）也占位当前终态：插队条开启的回合自然结束前，自动接力不得
    /// 派队首；该回合起跑（运行事件）并结束后才按 FIFO 派下一条。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn d23_manual_jump_consumes_terminal_until_its_turn_ends() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        crate::adapter::scan_bus::set_scan_epoch_for_test(1);
        let fake = FakeInjector::ok();
        // F03 后运行中的 claude 插队需先证实回合已停；本测专注显式动作占位终态的
        // 闸门语义，故用可输入态起手（显式 jump 仍消费当前终态）
        let live = live_sessions(vec![sess_completed("s-d23jmp", SessionStatus::Idle, 85)]);
        let st = std::sync::Arc::new(state_full(
            live.clone(),
            fake.clone(),
            std::sync::Arc::new(|_, _, _| true),
            std::sync::Arc::new(|_, _| Some(Vec::new())),
        ));
        let (_b_id, c_id) = st
            .store
            .with(|c| (enq(c, "s-d23jmp", "B 首条"), enq(c, "s-d23jmp", "C 次条")));
        let c_item = st
            .store
            .with(|c| inject_queue::get_conn(c, c_id))
            .expect("插队目标行必须可取");

        // 用户显式点名插队 C（非队首）：照发
        assert_eq!(
            flush_given_if_pending(st.as_ref(), &c_item, true),
            FlushOutcome::Sent
        );
        assert_eq!(fake.recorded(), vec![(85u32, "C 次条".to_string())]);

        // 显式派发后的同一拍不得自动派 B（C 开启的新回合未被观察）
        set_status_completed(&live, "s-d23jmp", SessionStatus::Idle);
        assert_eq!(flush_one_auto(&st, "s-d23jmp"), FlushOutcome::Deferred);
        sweep_if_pending(&st);
        reconcile_once(&st);
        assert_eq!(fake.recorded().len(), 1, "同一终态零额外出站");

        // C 开启的回合起跑（运行事件；快照不推进闸门）并自然结束 → 自动派队首 B
        set_status(&live, "s-d23jmp", SessionStatus::Thinking);
        assert_eq!(flush_one_auto(&st, "s-d23jmp"), FlushOutcome::Deferred);
        assert_eq!(fake.recorded().len(), 1, "运行中快照不得推进闸门");
        feed_events(
            &st,
            vec![transition(
                "s-d23jmp",
                "idle",
                "thinking",
                chrono::Utc::now().timestamp_millis(),
                2,
            )],
        )
        .await;
        set_status_completed(&live, "s-d23jmp", SessionStatus::Idle);
        assert_eq!(flush_one_auto(&st, "s-d23jmp"), FlushOutcome::Sent);
        assert_eq!(
            fake.recorded(),
            vec![(85u32, "C 次条".to_string()), (85u32, "B 首条".to_string()),],
            "插队条回合结束后按 FIFO 接力队首"
        );
        // 审计：jump(C) + flush(B)
        let audits = st.store.with(|c| write_audit::recent_conn(c, 10));
        let actions: Vec<&str> = audits.iter().map(|a| a.action.as_str()).collect();
        assert!(
            actions.contains(&"jump") && actions.contains(&"flush"),
            "{actions:?}"
        );
    }

    /// 当前目标变化（队列行 tool 与快照会话 tool 不再匹配）→ 挂起，零出站、行保持
    /// pending——不得向撞 id 的其它工具会话注入。快照取 `Idle`（R03：完成态），确保
    /// 挡住本次派发的是**工具归属不匹配**，不是终态判据。
    #[test]
    fn d23_changed_target_identity_suspends_without_outbound() {
        let fake = FakeInjector::ok();
        let mut target = sess("s-d23tgt", SessionStatus::Idle, 86);
        target.agent_type = AgentType::Codex; // 队列行是 claude，快照会话已变 codex
        let st = std::sync::Arc::new(state_full(
            live_sessions(vec![target]),
            fake.clone(),
            std::sync::Arc::new(|_, _, _| true),
            std::sync::Arc::new(|_, _| Some(Vec::new())),
        ));
        st.store.with(|c| enq(c, "s-d23tgt", "B 首条"));

        assert_eq!(flush_one_auto(&st, "s-d23tgt"), FlushOutcome::Suspended);
        assert!(
            fake.recorded().is_empty(),
            "目标身份变化零出站（不投错会话）"
        );
        assert_eq!(
            st.store
                .with(|c| inject_queue::pending_for_session_conn(c, "s-d23tgt").len()),
            1,
            "挂起行保持 pending"
        );
    }

    /// 失败的一次自动派发也算消费终态：失败条目退出 pending（不自动重发），但后继
    /// 不得借同一终态的重复唤醒派出；下一次自然终态（运行事件 → 可输入）才尝试后继。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn d23_failed_attempt_consumes_terminal_without_relay() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        crate::adapter::scan_bus::set_scan_epoch_for_test(1);
        let fake = FakeInjector::failing("定位终端失败：pid 不存在");
        let live = live_sessions(vec![sess_completed("s-d23fail", SessionStatus::Idle, 87)]);
        let st = std::sync::Arc::new(state_full(
            live.clone(),
            fake.clone(),
            std::sync::Arc::new(|_, _, _| true),
            std::sync::Arc::new(|_, _| Some(Vec::new())),
        ));
        st.store.with(|c| {
            enq(c, "s-d23fail", "B 首条");
            enq(c, "s-d23fail", "C 次条");
        });

        assert!(matches!(
            flush_one_auto(&st, "s-d23fail"),
            FlushOutcome::Failed(_)
        ));
        assert_eq!(
            fake.recorded(),
            vec![(87u32, "B 首条".to_string())],
            "失败尝试确有出站调用（B）"
        );
        // 同一终态的重复唤醒：零额外出站
        assert_eq!(flush_one_auto(&st, "s-d23fail"), FlushOutcome::Deferred);
        sweep_if_pending(&st);
        reconcile_once(&st);
        assert_eq!(
            fake.recorded().len(),
            1,
            "失败尝试后同一终态不得派后继（不借轮询自动重试/接力）"
        );

        // 下一次自然终态：运行事件（快照不推进）→ 可输入 → 才尝试 C（仍失败，正文=C）
        set_status(&live, "s-d23fail", SessionStatus::Processing);
        assert_eq!(flush_one_auto(&st, "s-d23fail"), FlushOutcome::Deferred);
        assert_eq!(fake.recorded().len(), 1, "运行中快照不得推进闸门");
        feed_events(
            &st,
            vec![transition(
                "s-d23fail",
                "idle",
                "processing",
                chrono::Utc::now().timestamp_millis(),
                2,
            )],
        )
        .await;
        set_status_completed(&live, "s-d23fail", SessionStatus::Idle);
        assert!(matches!(
            flush_one_auto(&st, "s-d23fail"),
            FlushOutcome::Failed(_)
        ));
        assert_eq!(
            fake.recorded(),
            vec![(87u32, "B 首条".to_string()), (87u32, "C 次条".to_string()),],
            "后继只在下一次自然终态被尝试一次"
        );
    }

    /// 显式发送（session-send 入队后直发）不是自动接力：不受闸门限制（D24 非运行
    /// 主按钮 = 发送），但同样消费当前终态——其后的自动唤醒不得在同一终态派后继。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn d23_explicit_send_bypasses_gate_but_consumes_terminal() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        crate::adapter::scan_bus::set_scan_epoch_for_test(1);
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess_completed("s-d23exp", SessionStatus::Idle, 88)]);
        let st = std::sync::Arc::new(state_full(
            live.clone(),
            fake.clone(),
            std::sync::Arc::new(|_, _, _| true),
            std::sync::Arc::new(|_, _| Some(Vec::new())),
        ));
        st.store.with(|c| {
            enq(c, "s-d23exp", "B 首条");
            enq(c, "s-d23exp", "C 次条");
            enq(c, "s-d23exp", "D 三条");
        });

        // 首个自然终态自动派 B
        assert_eq!(flush_one_auto(&st, "s-d23exp"), FlushOutcome::Sent);
        // 用户显式发送 → 现有语义是「入队后直发队首」：派 C，不受自动闸门限制
        assert_eq!(flush_one(&st, "s-d23exp", false), FlushOutcome::Sent);
        assert_eq!(
            fake.recorded(),
            vec![(88u32, "B 首条".to_string()), (88u32, "C 次条".to_string()),]
        );
        // 但显式派发同样消费当前终态：自动唤醒不得在同拍派 D
        assert_eq!(flush_one_auto(&st, "s-d23exp"), FlushOutcome::Deferred);
        sweep_if_pending(&st);
        assert_eq!(fake.recorded().len(), 2, "同一终态零额外出站");
        // 下一回合自然结束后才自动派 D（起跑证据 = 运行事件；快照不推进）
        set_status(&live, "s-d23exp", SessionStatus::Processing);
        assert_eq!(flush_one_auto(&st, "s-d23exp"), FlushOutcome::Deferred);
        assert_eq!(fake.recorded().len(), 2, "运行中快照不得推进闸门");
        feed_events(
            &st,
            vec![transition(
                "s-d23exp",
                "idle",
                "processing",
                chrono::Utc::now().timestamp_millis(),
                2,
            )],
        )
        .await;
        set_status_completed(&live, "s-d23exp", SessionStatus::Idle);
        assert_eq!(flush_one_auto(&st, "s-d23exp"), FlushOutcome::Sent);
        assert_eq!(fake.recorded().len(), 3);
        assert_eq!(fake.recorded()[2].1, "D 三条");
    }

    /// 只有发送能力、打断未验证的来源（kimi = QueueOnly）：逐回合自动接力同样
    /// 生效，但**绝不新增终止/控制键**（出站只有正文）。不扩大发送/终止能力。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn d23_kimi_auto_relay_is_send_only() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        crate::adapter::scan_bus::set_scan_epoch_for_test(1);
        let inj = FakeInjector::ok();
        let live = live_sessions(vec![sess_kimi("s-d23km", SessionStatus::Processing, 89)]);
        let st = std::sync::Arc::new(state_full(
            live.clone(),
            inj.clone(),
            std::sync::Arc::new(|_, _, _| true),
            std::sync::Arc::new(|_, _| Some(Vec::new())),
        ));
        st.store.with(|c| {
            inject_queue::enqueue_conn(c, "s-d23km", "kimi", "dev-1", "测试设备", "B 首条", 1000);
            inject_queue::enqueue_conn(c, "s-d23km", "kimi", "dev-1", "测试设备", "C 次条", 1000);
        });

        // kimi 运行中不派（黄态）；自然终态 → 只正文投递 B
        assert_eq!(flush_one_auto(&st, "s-d23km"), FlushOutcome::Deferred);
        set_status_completed(&live, "s-d23km", SessionStatus::Idle);
        assert_eq!(flush_one_auto(&st, "s-d23km"), FlushOutcome::Sent);
        assert_eq!(
            inj.ops(),
            vec!["text:B 首条".to_string()],
            "kimi 自动接力不得注入 Esc/Tab 等控制键（打断未验证）"
        );
        // 同一终态零额外出站
        assert_eq!(flush_one_auto(&st, "s-d23km"), FlushOutcome::Deferred);
        // 下一回合自然终态（运行事件 → 可输入）→ 正文投递 C
        set_status(&live, "s-d23km", SessionStatus::Processing);
        assert_eq!(flush_one_auto(&st, "s-d23km"), FlushOutcome::Deferred);
        assert_eq!(inj.ops().len(), 1, "运行中快照不得推进闸门");
        feed_events(
            &st,
            vec![transition_tool(
                "kimi",
                "s-d23km",
                "idle",
                "processing",
                chrono::Utc::now().timestamp_millis(),
                2,
            )],
        )
        .await;
        set_status_completed(&live, "s-d23km", SessionStatus::Idle);
        assert_eq!(flush_one_auto(&st, "s-d23km"), FlushOutcome::Sent);
        assert_eq!(
            inj.ops(),
            vec!["text:B 首条".to_string(), "text:C 次条".to_string()],
            "全程零控制键（kimi 仅发送能力，不新增终止路径）"
        );
    }

    // ==== F01（2026-11-26 集中 review）：积压事件不得触发第二次自动派发 ====
    //
    // 缺陷：旧实现只按状态机计数，不区分事件新旧。启动对账先派 B 后，消费
    // 通道里 A 的旧「运行中」事件会把 `AwaitingTurnStart` 推进为 `AwaitingTerminal`，
    // 随后 A 的旧「可输入」事件就把 C 也派出去。本组用例一律走**生产事件消费函数**
    // [`consume_event_batch`]（真实 broadcast 通道 + try_recv 排空路径，不是只测
    // `flush_one_auto`）。review 修复轮次 4 控制者裁决：闸门**只接受事件归属的扫描
    // 启动纪元**（`TransitionEvent.scan_epoch`，diff 时由 watcher 从 `snap.epoch`
    // 传入），且派发边界 = **正文注入写入成功返回后**读到的 `scan_bus::scan_epoch()`。
    // 注入前/注入中启动的扫描（纪元 ≤ 边界）派生的事件全部拒绝；只有注入完成后新
    // 启动的扫描（纪元更大）看到 B 的运行/自然终态才放行 C。墙钟 `ts` 只作 UI；
    // 快照/扫表不推进闸门。

    /// F01 主场景（显式扫描纪元）：A 运行中入队 B/C → 启动对账在 A 的可输入终态上
    /// 派 B（决策/提交边界 = 10）。随后消费 A 的旧运行/旧可输入事件（纪元 9/10，
    /// ts 故意取未来）→ 只应有 B。重复旧事件、60s 扫表、再次启动对账仍只有 B；
    /// B 的新运行事件（纪元 11 > 边界）→ 旧 A 可输入事件（纪元 10）仍不得派 C →
    /// B 的新可输入事件（纪元 12 > 边界）→ C 恰派一次。
    /// 断言实际出站正文/次数、队列 pending 内容与审计条数。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn f01_backlog_events_do_not_relay_second_auto_dispatch() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        crate::adapter::scan_bus::set_scan_epoch_for_test(10);
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess("s-f01", SessionStatus::Processing, 91)]);
        let st = std::sync::Arc::new(state_full_plain(live.clone(), fake.clone()));
        st.store.with(|c| {
            enq(c, "s-f01", "B 首条");
            enq(c, "s-f01", "C 次条");
        });

        // A 的自然终态（快照可输入）→ 启动对账派 B；提交边界 = 当前纪元 10
        set_status_completed(&live, "s-f01", SessionStatus::Idle);
        reconcile_once(&st);
        assert_eq!(
            fake.recorded(),
            vec![(91u32, "B 首条".to_string())],
            "启动对账在 A 的可输入终态上恰派队首 B"
        );
        assert_eq!(
            pending_contents(&st, "s-f01"),
            vec!["C 次条".to_string()],
            "B 已消费退出 pending，C 仍在排队"
        );
        assert_eq!(audit_count(&st), 1, "B 恰一条审计");

        // 旧 A 事件：纪元 9（运行）/10（就绪），ts 取「未来 1 小时」——均 ≤ 边界 10，
        // 闸门只认扫描纪元，旧事件不得推进也不得入批（按 ts 的旧实现会派 C）
        let future_ts = chrono::Utc::now().timestamp_millis() + 3_600_000;
        feed_events(
            &st,
            vec![
                transition("s-f01", "idle", "processing", future_ts, 9),
                transition("s-f01", "processing", "idle", future_ts, 10),
            ],
        )
        .await;
        assert_eq!(
            fake.recorded(),
            vec![(91u32, "B 首条".to_string())],
            "积压旧事件（纪元 ≤ 边界）不得把 C 派出去（实际出站正文与次数）"
        );
        assert_eq!(
            pending_contents(&st, "s-f01"),
            vec!["C 次条".to_string()],
            "C 必须仍在 pending"
        );
        assert_eq!(audit_count(&st), 1, "旧事件零出站 = 零新审计");

        // 重复消费同一批旧事件 + 60s 扫表 + 再次启动对账：仍只有 B
        for _ in 0..3 {
            feed_events(
                &st,
                vec![
                    transition("s-f01", "idle", "processing", future_ts, 9),
                    transition("s-f01", "processing", "idle", future_ts, 10),
                ],
            )
            .await;
        }
        sweep_if_pending(&st);
        reconcile_once(&st);
        assert_eq!(
            fake.recorded(),
            vec![(91u32, "B 首条".to_string())],
            "重复旧事件 / 扫表 / 对账都不得派 C"
        );
        assert_eq!(pending_contents(&st, "s-f01"), vec!["C 次条".to_string()]);
        assert_eq!(audit_count(&st), 1);

        // B 真正起跑：纪元 11 的运行事件（> 边界 10）→ 闸门放行到 AwaitingTerminal
        // （运行事件本身不投递；ts 无关）
        crate::adapter::scan_bus::set_scan_epoch_for_test(11);
        feed_events(
            &st,
            vec![transition("s-f01", "idle", "processing", future_ts, 11)],
        )
        .await;
        assert_eq!(fake.recorded().len(), 1, "运行事件本身不投递");
        let running_barrier = barrier_of(&st, "s-f01").expect("B 的屏障");
        assert_eq!(
            running_barrier.phase,
            barrier::PHASE_AWAITING_TERMINAL,
            "新运行事件必须绑定真实 B：{running_barrier:?}"
        );

        // Important 2（review 轮次 1）：闸门此刻已**合法**推进到 AwaitingTerminal，
        // 且快照可输入——重放 A 的旧可输入事件（纪元 10 == 边界，不是提交后证据）。
        // 若可输入事件缺少纪元过滤，本事件会直接经「Waiting + AwaitingTerminal」派
        // C；断言它仍被拒、C 留队（独立验证该过滤）。
        set_status_completed(&live, "s-f01", SessionStatus::Idle);
        feed_events(
            &st,
            vec![transition("s-f01", "processing", "idle", future_ts, 10)],
        )
        .await;
        assert_eq!(
            fake.recorded(),
            vec![(91u32, "B 首条".to_string())],
            "闸门已合法推进时旧可输入事件仍不得派 C"
        );
        assert_eq!(pending_contents(&st, "s-f01"), vec!["C 次条".to_string()]);
        assert_eq!(audit_count(&st), 1);

        // B 的自然终态：纪元 12 的可输入事件（> 边界）→ C 恰派一次
        let terminal_observation =
            crate::adapter::scan_bus::relay_observation_for_test("s-f01", "claude")
                .expect("B 的终态观察");
        let terminal_barrier = barrier_of(&st, "s-f01").unwrap();
        assert_eq!(
            terminal_barrier.target_turn_id.as_deref(),
            Some(terminal_observation.turn_id.as_str())
        );
        assert_eq!(
            terminal_observation.termination,
            crate::session::TurnTermination::Completed
        );
        assert_eq!(terminal_observation.input_writable, Some(true));
        let terminal_session = st
            .fresh_session_source()
            .sessions
            .into_iter()
            .find(|session| session.id == "s-f01")
            .unwrap();
        assert!(relay_terminal_allows(
            &st,
            &terminal_session,
            &terminal_observation
        ));
        crate::adapter::scan_bus::set_scan_epoch_for_test(12);
        feed_events(
            &st,
            vec![transition("s-f01", "processing", "idle", future_ts, 12)],
        )
        .await;
        assert_eq!(
            fake.recorded(),
            vec![(91u32, "B 首条".to_string()), (91u32, "C 次条".to_string())],
            "B 回合自然结束后 C 恰派一次"
        );
        assert!(
            pending_contents(&st, "s-f01").is_empty(),
            "两级派发后队列清空"
        );
        let audits = st.store.with(|c| write_audit::recent_conn(c, 20));
        assert_eq!(audits.len(), 2, "B、C 各一条审计");
        assert!(
            audits
                .iter()
                .all(|a| a.action == "flush" && a.result == "ok"),
            "两条审计均为自动接力 flush/ok：{audits:?}"
        );

        // 收尾：重复旧事件 + 扫表不得多派
        feed_events(
            &st,
            vec![transition("s-f01", "processing", "idle", future_ts, 10)],
        )
        .await;
        sweep_if_pending(&st);
        assert_eq!(fake.recorded().len(), 2, "收尾不得多派");
    }

    /// Critical 1（review 修复轮次 2，轮次 3/4 保持）：**快照/扫表永不推进闸门**。
    /// 无论 live 状态是 Processing、`last_activity_at` 多新（这里故意设成 2099），
    /// sweep 都不得推进 `AwaitingTurnStart`；随后读到 Waiting 也不得派 C。只有事件
    /// 消费路径的运行事件（扫描纪元 > 派发提交边界）能推进；推进后
    /// `sweep_if_pending` 仍可在 `AwaitingTerminal` 补投丢失的可输入事件。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn f01_snapshot_never_advances_auto_relay_gate() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        crate::adapter::scan_bus::set_scan_epoch_for_test(2);
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess_completed("s-f01snap", SessionStatus::Idle, 93)]);
        // 活动时间故意取远期未来：证明它完全不参与闸门判定
        set_last_activity(&live, "s-f01snap", "2099-01-01T00:00:00Z");
        let st = std::sync::Arc::new(state_full_plain(live.clone(), fake.clone()));
        st.store.with(|c| {
            enq(c, "s-f01snap", "B 首条");
            enq(c, "s-f01snap", "C 次条");
        });

        // ① A 的 Waiting 快照 → 启动对账派 B（记录派发提交纪元边界 = 2）
        reconcile_once(&st);
        assert_eq!(
            fake.recorded(),
            vec![(93u32, "B 首条".to_string())],
            "对账在 A 的可输入终态上派 B"
        );
        assert_eq!(
            pending_contents(&st, "s-f01snap"),
            vec!["C 次条".to_string()]
        );
        assert_eq!(audit_count(&st), 1);

        // ② 快照读到 Processing（无论 last_activity_at 多新）：sweep 不得推进闸门
        set_status(&live, "s-f01snap", SessionStatus::Processing);
        sweep_if_pending(&st);
        assert_eq!(fake.recorded().len(), 1, "快照运行中不得投递");

        // ③ 后续扫表读到 Waiting：闸门仍 AwaitingTurnStart → C 不派（旧实现红灯点）
        set_status_completed(&live, "s-f01snap", SessionStatus::Idle);
        sweep_if_pending(&st);
        assert_eq!(
            fake.recorded(),
            vec![(93u32, "B 首条".to_string())],
            "快照证据不得开启下一次自动接力"
        );
        assert_eq!(
            pending_contents(&st, "s-f01snap"),
            vec!["C 次条".to_string()]
        );
        assert_eq!(audit_count(&st), 1, "快照零出站 = 零新审计");

        // ④ 只有事件能推进：纪元 3（提交后新启动的扫描）的运行事件 → 闸门
        // AwaitingTerminal；此时 sweep（Waiting）作为「丢失可输入事件」的补投路径
        // 派 C 恰一次
        crate::adapter::scan_bus::set_scan_epoch_for_test(3);
        feed_events(
            &st,
            vec![transition(
                "s-f01snap",
                "idle",
                "processing",
                chrono::Utc::now().timestamp_millis(),
                3,
            )],
        )
        .await;
        set_status_completed(&live, "s-f01snap", SessionStatus::Idle);
        sweep_if_pending(&st);
        assert_eq!(
            fake.recorded(),
            vec![(93u32, "B 首条".to_string()), (93u32, "C 次条".to_string())],
            "事件推进后 sweep 在 AwaitingTerminal 补投 C"
        );
        assert!(pending_contents(&st, "s-f01snap").is_empty());
        assert_eq!(audit_count(&st), 2, "B、C 各一条审计");

        // 收尾：再扫不多派
        sweep_if_pending(&st);
        assert_eq!(fake.recorded().len(), 2, "收尾不得多派");
    }

    /// **关键竞态 A（review 修复轮次 3/4）**：watcher 持旧快照纪元 2 被挂起，B 的
    /// 派发提交边界 = 纪元 3；恢复广播后 `diff_transitions(..., 2)` 产出 A 的旧运行/
    /// 就绪事件——纪元 2 ≤ 3 全部拒绝，C 留队。随后纪元 4 的 B 运行事件 → 纪元 5
    /// 的 B 就绪事件 → C 恰一次。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn f01_stale_scan_epoch_race_does_not_relay() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        crate::adapter::scan_bus::set_scan_epoch_for_test(3);
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess_completed("s-f01race", SessionStatus::Idle, 95)]);
        let st = std::sync::Arc::new(state_full_plain(live.clone(), fake.clone()));
        st.store.with(|c| {
            enq(c, "s-f01race", "B 首条");
            enq(c, "s-f01race", "C 次条");
        });

        // 派 B：派发提交边界 = 当前扫描纪元 3
        assert_eq!(flush_one_auto(&st, "s-f01race"), FlushOutcome::Sent);
        assert_eq!(fake.recorded(), vec![(95u32, "B 首条".to_string())]);
        assert_eq!(
            pending_contents(&st, "s-f01race"),
            vec!["C 次条".to_string()]
        );
        assert_eq!(audit_count(&st), 1);

        // watcher 挂起时持有的旧快照纪元 2：恢复后用该纪元 diff 出 A 的旧事件
        let old_running = crate::remote::watcher::diff_transitions(
            &[sess_completed("s-f01race", SessionStatus::Idle, 95)],
            &[sess("s-f01race", SessionStatus::Processing, 95)],
            1_000,
            &Default::default(),
            &Default::default(),
            2,
        );
        let old_ready = crate::remote::watcher::diff_transitions(
            &[sess("s-f01race", SessionStatus::Processing, 95)],
            &[sess_completed("s-f01race", SessionStatus::Idle, 95)],
            1_000,
            &Default::default(),
            &Default::default(),
            2,
        );
        assert_eq!(old_running.len(), 1, "旧快照 diff 必须产出运行事件");
        assert_eq!(old_ready.len(), 1, "旧快照 diff 必须产就绪事件");
        assert_eq!(old_running[0].scan_epoch, 2);
        assert_eq!(old_ready[0].scan_epoch, 2);
        feed_events(&st, vec![old_running[0].clone(), old_ready[0].clone()]).await;
        assert_eq!(
            fake.recorded(),
            vec![(95u32, "B 首条".to_string())],
            "旧快照纪元 2 派生的事件不得派 C（即使它们直到派 B 后才广播）"
        );
        assert_eq!(
            pending_contents(&st, "s-f01race"),
            vec!["C 次条".to_string()]
        );
        assert_eq!(audit_count(&st), 1);

        // B 真正起跑（纪元 4 > 3）→ 自然结束（纪元 5 > 3）→ C 恰一次
        crate::adapter::scan_bus::set_scan_epoch_for_test(4);
        feed_events(
            &st,
            vec![transition(
                "s-f01race",
                "idle",
                "processing",
                chrono::Utc::now().timestamp_millis(),
                4,
            )],
        )
        .await;
        set_status_completed(&live, "s-f01race", SessionStatus::Idle);
        crate::adapter::scan_bus::set_scan_epoch_for_test(5);
        feed_events(
            &st,
            vec![transition(
                "s-f01race",
                "processing",
                "idle",
                chrono::Utc::now().timestamp_millis(),
                5,
            )],
        )
        .await;
        assert_eq!(
            fake.recorded(),
            vec![(95u32, "B 首条".to_string()), (95u32, "C 次条".to_string())],
            "提交后新启动扫描的事件才放行 C"
        );
        assert!(pending_contents(&st, "s-f01race").is_empty());
        assert_eq!(audit_count(&st), 2);
    }

    /// **关键竞态 B（review 修复轮次 4 主裁决）**：派发边界必须晚于注入写入。
    ///
    /// 时序：决策/占位 epoch=3 → **注入过程中**新扫描启动（epoch=4，读到注入前旧
    /// 状态）→ 正文注入成功返回后才提交边界 → 提交读到 epoch=4。此后消费该旧扫描
    /// 派生的 epoch=4 运行/就绪事件：`4 > 4` 不成立 → 全部拒绝，C 留队、只有 B、
    /// 审计 1。随后 epoch=5 的扫描看到 B 运行 → epoch=6 的扫描看到 B 自然结束 →
    /// C 恰派一次、审计 2、pending 空。
    ///
    /// 若把边界取在 claim 时刻（3）而非注入提交后（4），epoch=4 的旧事件会通过闸门
    /// 提前派 C（本用例的 RED 形态）。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn f01_pre_injection_scan_epoch_does_not_open_relay() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        crate::adapter::scan_bus::set_scan_epoch_for_test(3);
        // 注入写入过程中的竞态：扫描在注入完成前启动（纪元 4），只推进一次
        let fired = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let fired_hook = fired.clone();
        let fake = FakeInjector::ok_with_inject_hook(std::sync::Arc::new(move || {
            if !fired_hook.swap(true, std::sync::atomic::Ordering::SeqCst) {
                crate::adapter::scan_bus::set_scan_epoch_for_test(4);
            }
        }));
        let live = live_sessions(vec![sess_completed("s-f01epoch", SessionStatus::Idle, 98)]);
        let st = std::sync::Arc::new(state_full_plain(live.clone(), fake.clone()));
        st.store.with(|c| {
            enq(c, "s-f01epoch", "B 首条");
            enq(c, "s-f01epoch", "C 次条");
        });

        // 启动对账派 B：claim 占位 epoch=3，注入中扫描启动到 4，成功后提交边界=4
        reconcile_once(&st);
        assert!(
            fired.load(std::sync::atomic::Ordering::SeqCst),
            "注入钩子必须已推进扫描纪元（模拟注入过程中启动的扫描）"
        );
        assert_eq!(
            fake.recorded(),
            vec![(98u32, "B 首条".to_string())],
            "启动对账恰派 B"
        );
        assert_eq!(
            pending_contents(&st, "s-f01epoch"),
            vec!["C 次条".to_string()]
        );
        assert_eq!(audit_count(&st), 1);

        // 注入完成前启动的扫描（epoch=4）派生的事件：即使「运行 → 就绪」齐全也
        // 不得推进闸门/触发后继（它们读到的可能是注入前的旧状态）
        let future_ts = chrono::Utc::now().timestamp_millis() + 3_600_000;
        feed_events(
            &st,
            vec![
                transition("s-f01epoch", "idle", "processing", future_ts, 4),
                transition("s-f01epoch", "processing", "idle", future_ts, 4),
            ],
        )
        .await;
        assert_eq!(
            fake.recorded(),
            vec![(98u32, "B 首条".to_string())],
            "epoch == 提交边界（注入中启动的扫描）不得派 C"
        );
        assert_eq!(
            pending_contents(&st, "s-f01epoch"),
            vec!["C 次条".to_string()],
            "C 必须仍在 pending"
        );
        assert_eq!(audit_count(&st), 1);

        // 重复旧事件 + 扫表 + 对账：仍只有 B
        for _ in 0..3 {
            feed_events(
                &st,
                vec![
                    transition("s-f01epoch", "idle", "processing", future_ts, 4),
                    transition("s-f01epoch", "processing", "idle", future_ts, 4),
                ],
            )
            .await;
        }
        sweep_if_pending(&st);
        reconcile_once(&st);
        assert_eq!(
            fake.recorded(),
            vec![(98u32, "B 首条".to_string())],
            "重复旧事件 / 扫表 / 对账都不得派 C"
        );
        assert_eq!(audit_count(&st), 1);

        // 注入完成之后新启动的扫描：epoch=5 看到 B 运行 → 闸门推进
        crate::adapter::scan_bus::set_scan_epoch_for_test(5);
        set_status(&live, "s-f01epoch", SessionStatus::Processing);
        feed_events(
            &st,
            vec![transition("s-f01epoch", "idle", "processing", future_ts, 5)],
        )
        .await;
        assert_eq!(fake.recorded().len(), 1, "运行事件本身不投递");

        // epoch=6 看到 B 自然结束 → C 恰一次
        crate::adapter::scan_bus::set_scan_epoch_for_test(6);
        set_status_completed(&live, "s-f01epoch", SessionStatus::Idle);
        feed_events(
            &st,
            vec![transition("s-f01epoch", "processing", "idle", future_ts, 6)],
        )
        .await;
        assert_eq!(
            fake.recorded(),
            vec![(98u32, "B 首条".to_string()), (98u32, "C 次条".to_string())],
            "B 真正起跑并自然结束后 C 恰派一次"
        );
        assert!(
            pending_contents(&st, "s-f01epoch").is_empty(),
            "两级派发后队列清空"
        );
        let audits = st.store.with(|c| write_audit::recent_conn(c, 20));
        assert_eq!(audits.len(), 2, "B、C 各一条审计");
        assert!(
            audits
                .iter()
                .all(|a| a.action == "flush" && a.result == "ok"),
            "两条审计均为自动接力 flush/ok：{audits:?}"
        );
    }

    /// **显式动作与 codex 键序路径同样在注入提交后落边界**（review 修复轮次 4）：
    /// 两条路径的 claim 占位都早于注入，注入中的扫描会推进 `scan_bus` 纪元；若漏调
    /// `note_dispatch_committed`，该纪元的事件会被误当「提交后证据」。
    ///
    /// - 显式 claude 直发：占位 3 → 注入中扫描到 4 → 提交边界=4；纪元 4 的旧
    ///   运行/就绪事件不得派后继。
    /// - codex `DraftTabThenEsc` 插队：占位 10 → 注入中扫描到 11 → 提交边界=11；
    ///   纪元 11 的旧事件不得派后继。两条路径随后都由更大的纪元事件正常接力。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn f01_explicit_and_codex_paths_commit_after_inject() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        let now = chrono::Utc::now().timestamp_millis();

        // ① 显式 claude 直发（jump=true；F03 后用可输入态——运行中的 Esc 前置
        // 路径必须证实停止才注入，本测只钉提交边界，不承载插队硬门语义）
        crate::adapter::scan_bus::set_scan_epoch_for_test(3);
        let fired = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let fired_hook = fired.clone();
        let fake = FakeInjector::ok_with_inject_hook(std::sync::Arc::new(move || {
            if !fired_hook.swap(true, std::sync::atomic::Ordering::SeqCst) {
                crate::adapter::scan_bus::set_scan_epoch_for_test(4);
            }
        }));
        let live = live_sessions(vec![sess_completed("s-f01expj", SessionStatus::Idle, 99)]);
        let st = std::sync::Arc::new(state_full_plain(live.clone(), fake.clone()));
        let b_id = st.store.with(|c| {
            let b = enq(c, "s-f01expj", "B 首条");
            enq(c, "s-f01expj", "C 次条");
            b
        });
        let b_item = st
            .store
            .with(|c| inject_queue::get_conn(c, b_id))
            .expect("显式派发目标行必须可取");
        assert_eq!(
            flush_given_if_pending(st.as_ref(), &b_item, true),
            FlushOutcome::Sent
        );
        assert!(
            fired.load(std::sync::atomic::Ordering::SeqCst),
            "显式路径的注入钩子必须已推进扫描纪元"
        );
        assert_eq!(fake.recorded(), vec![(99u32, "B 首条".to_string())]);
        // 显式派发后终端回到可输入态；注入完成前启动的扫描（epoch=4）若被当作
        // 证据，其运行+就绪事件会直接派 C——提交边界=4 时两条都应被拒
        set_status_completed(&live, "s-f01expj", SessionStatus::Idle);
        feed_events(
            &st,
            vec![
                transition("s-f01expj", "idle", "processing", now, 4),
                transition("s-f01expj", "processing", "idle", now, 4),
            ],
        )
        .await;
        assert_eq!(
            fake.recorded(),
            vec![(99u32, "B 首条".to_string())],
            "显式派发后：注入中启动的扫描（epoch == 提交边界）不得派后继"
        );
        assert_eq!(
            pending_contents(&st, "s-f01expj"),
            vec!["C 次条".to_string()]
        );
        assert_eq!(audit_count(&st), 1);
        // 提交后新启动扫描：epoch=5 运行 → epoch=6 自然终态 → C 恰一次
        crate::adapter::scan_bus::set_scan_epoch_for_test(5);
        set_status(&live, "s-f01expj", SessionStatus::Processing);
        feed_events(
            &st,
            vec![transition("s-f01expj", "idle", "processing", now, 5)],
        )
        .await;
        crate::adapter::scan_bus::set_scan_epoch_for_test(6);
        set_status_completed(&live, "s-f01expj", SessionStatus::Idle);
        feed_events(
            &st,
            vec![transition("s-f01expj", "processing", "idle", now, 6)],
        )
        .await;
        assert_eq!(
            fake.recorded(),
            vec![(99u32, "B 首条".to_string()), (99u32, "C 次条".to_string())],
            "显式派发条回合结束后自动接力后继"
        );
        assert_eq!(audit_count(&st), 2);

        // ② codex DraftTabThenEsc（jump=true）：Tab/Esc 成功返回后才提交边界
        crate::adapter::scan_bus::set_scan_epoch_for_test(10);
        let fired2 = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let fired2_hook = fired2.clone();
        let fake2 = FakeInjector::ok_with_inject_hook(std::sync::Arc::new(move || {
            if !fired2_hook.swap(true, std::sync::atomic::Ordering::SeqCst) {
                crate::adapter::scan_bus::set_scan_epoch_for_test(11);
            }
        }));
        // F03 repair①：运行中 codex 由 steer_unverified 前置门拦截；本测钉 F01
        // 提交边界，故用可输入态（codex 键序分支同样执行）
        let mut codex_session = sess_completed("s-f01cxj", SessionStatus::Idle, 100);
        crate::adapter::scan_bus::clear_relay_observation_for_test("s-f01cxj", "claude");
        codex_session.agent_type = AgentType::Codex;
        crate::adapter::scan_bus::set_relay_observation_for_test(fixture_observation(
            &codex_session,
            "fixture-turn:s-f01cxj:A",
            None,
        ));
        let live2 = live_sessions(vec![codex_session]);
        let st2 = std::sync::Arc::new(state_full_plain(live2.clone(), fake2.clone()));
        let b2_id = st2.store.with(|c| {
            let b = inject_queue::enqueue_conn(
                c,
                "s-f01cxj",
                "codex",
                "dev-1",
                "测试设备",
                "B 首条",
                1000,
            );
            inject_queue::enqueue_conn(c, "s-f01cxj", "codex", "dev-1", "测试设备", "C 次条", 1000);
            b
        });
        let b2_item = st2
            .store
            .with(|c| inject_queue::get_conn(c, b2_id))
            .expect("codex 插队目标行必须可取");
        assert_eq!(
            flush_given_if_pending(st2.as_ref(), &b2_item, true),
            FlushOutcome::Sent
        );
        assert!(
            fired2.load(std::sync::atomic::Ordering::SeqCst),
            "codex 路径的注入钩子必须已推进扫描纪元"
        );
        assert!(
            fake2
                .ops()
                .starts_with(&["draft:B 首条".to_string(), "key:tab".to_string()]),
            "codex 必须走 DraftTabThenEsc：{:?}",
            fake2.ops()
        );
        // 派发后终端回到可输入态；注入完成前启动的扫描（epoch=11）事件不得派 C
        set_status_completed(&live2, "s-f01cxj", SessionStatus::Idle);
        feed_events(
            &st2,
            vec![
                transition_tool("codex", "s-f01cxj", "idle", "processing", now, 11),
                transition_tool("codex", "s-f01cxj", "processing", "idle", now, 11),
            ],
        )
        .await;
        assert_eq!(
            fake2.recorded(),
            vec![(100u32, "B 首条".to_string())],
            "codex 派发后：注入中启动的扫描（epoch == 提交边界）不得派后继"
        );
        assert_eq!(
            pending_contents(&st2, "s-f01cxj"),
            vec!["C 次条".to_string()]
        );
        assert_eq!(audit_count(&st2), 1);
        // 提交后新启动扫描：epoch=12 运行 → epoch=13 自然终态 → C 恰一次
        crate::adapter::scan_bus::set_scan_epoch_for_test(12);
        set_status(&live2, "s-f01cxj", SessionStatus::Processing);
        feed_events(
            &st2,
            vec![transition_tool(
                "codex",
                "s-f01cxj",
                "idle",
                "processing",
                now,
                12,
            )],
        )
        .await;
        crate::adapter::scan_bus::set_scan_epoch_for_test(13);
        set_status_completed(&live2, "s-f01cxj", SessionStatus::Idle);
        feed_events(
            &st2,
            vec![transition_tool(
                "codex",
                "s-f01cxj",
                "processing",
                "idle",
                now,
                13,
            )],
        )
        .await;
        assert_eq!(
            fake2.recorded(),
            vec![
                (100u32, "B 首条".to_string()),
                (100u32, "C 次条".to_string())
            ],
            "codex 派发条回合结束后自动接力后继"
        );
        assert_eq!(audit_count(&st2), 2);
    }

    /// **review 轮次 5 核心并发窗口（显式路径）**：显式注入在正文写入返回前暂停，
    /// 期间事件臂送入旧 A 运行事件 epoch=4。`Dispatching` 必须冻结闸门：事件不得
    /// 推进、不得入批；释放注入后提交边界=5、状态 `AwaitingTurnStart`。sweep 读到
    /// A 的 Waiting 也不得派 C。随后 epoch=6 的 B 运行、epoch=7 的 B 就绪 → C 恰一次。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn f01_dispatching_window_blocks_event_gate_explicit() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        crate::adapter::scan_bus::set_scan_epoch_for_test(3);
        let (hook, started_rx, release_tx) = pausing_inject_hook();
        let fake = FakeInjector::ok_with_inject_hook(hook);
        let live = live_sessions(vec![sess_completed("s-f01winx", SessionStatus::Idle, 101)]);
        let st = std::sync::Arc::new(state_full_plain(live.clone(), fake.clone()));
        st.store.with(|c| {
            enq(c, "s-f01winx", "B 首条");
            enq(c, "s-f01winx", "C 次条");
        });

        // 显式派发线程：进入正文写入后暂停（guard 与端点同形，占住 in-flight）
        let st_dispatch = st.clone();
        let handle = std::thread::spawn(move || {
            let _inflight = try_acquire_inflight("s-f01winx");
            flush_one(st_dispatch.as_ref(), "s-f01winx", true)
        });
        await_inject_started(&started_rx);
        // 修复轮次 4：DB 是唯一权威——注入窗口内屏障是 committed=0 占位（正文尚未提交）
        let inflight_barrier = gate_state(&st, "s-f01winx").expect("claim 预写后必须有屏障行");
        assert_eq!(
            inflight_barrier.committed,
            barrier::COMMITTED_PLACEHOLDER,
            "正文写入前屏障必须是占位预写（committed=0）"
        );
        assert_eq!(inflight_barrier.phase, barrier::PHASE_AWAITING_TURN_START);

        // 注入窗口内：旧 A 运行事件 epoch=4 不得推进屏障（committed=0 不满足推进条件）
        crate::adapter::scan_bus::set_scan_epoch_for_test(4);
        let future_ts = chrono::Utc::now().timestamp_millis() + 3_600_000;
        feed_events(
            &st,
            vec![transition("s-f01winx", "idle", "processing", future_ts, 4)],
        )
        .await;
        let still_inflight = gate_state(&st, "s-f01winx").expect("屏障仍在");
        assert_eq!(
            still_inflight.phase,
            barrier::PHASE_AWAITING_TURN_START,
            "注入窗口内的旧运行事件不得推进屏障"
        );
        assert_eq!(
            still_inflight.committed,
            barrier::COMMITTED_PLACEHOLDER,
            "旧事件不得把占位提升为已提交"
        );
        assert_eq!(
            fake.recorded(),
            vec![(101u32, "B 首条".to_string())],
            "事件消费不得产生额外注入"
        );

        // 释放注入；提交时扫描纪元已是 5 → 边界=5、状态 AwaitingTurnStart
        crate::adapter::scan_bus::set_scan_epoch_for_test(5);
        release_tx.send(()).expect("释放注入");
        assert_eq!(
            handle.join().expect("注入线程不得 panic"),
            FlushOutcome::Sent
        );
        let committed_barrier = gate_state(&st, "s-f01winx").expect("提交后屏障仍在");
        assert_eq!(
            committed_barrier.phase,
            barrier::PHASE_AWAITING_TURN_START,
            "提交后相位仍是 awaiting_turn_start（等 B 起跑）"
        );
        assert_eq!(
            committed_barrier.committed,
            barrier::COMMITTED_CONFIRMED,
            "提交后屏障必须 committed=1"
        );
        assert_eq!(
            gate_boundary(&st, "s-f01winx"),
            Some(5),
            "边界 = 提交时刻的扫描纪元"
        );

        // sweep 读到 A 的 Waiting：同一终态已消费 → C 留队
        sweep_if_pending(&st);
        assert_eq!(
            fake.recorded(),
            vec![(101u32, "B 首条".to_string())],
            "注入窗口内的旧事件 + sweep 不得派 C"
        );
        assert_eq!(
            pending_contents(&st, "s-f01winx"),
            vec!["C 次条".to_string()]
        );
        assert_eq!(audit_count(&st), 1);

        // B 真正起跑（epoch=6）→ 自然结束（epoch=7）→ C 恰一次
        crate::adapter::scan_bus::set_scan_epoch_for_test(6);
        set_status(&live, "s-f01winx", SessionStatus::Processing);
        feed_events(
            &st,
            vec![transition("s-f01winx", "idle", "processing", future_ts, 6)],
        )
        .await;
        crate::adapter::scan_bus::set_scan_epoch_for_test(7);
        set_status_completed(&live, "s-f01winx", SessionStatus::Idle);
        feed_events(
            &st,
            vec![transition("s-f01winx", "processing", "idle", future_ts, 7)],
        )
        .await;
        assert_eq!(
            fake.recorded(),
            vec![
                (101u32, "B 首条".to_string()),
                (101u32, "C 次条".to_string())
            ],
            "B 回合自然结束后 C 恰一次"
        );
        assert!(pending_contents(&st, "s-f01winx").is_empty());
        assert_eq!(audit_count(&st), 2);
    }

    /// **review 轮次 5 核心并发窗口（自动路径）**：自动 claim 进入 `Dispatching`
    /// 后注入暂停，期间旧 A 运行事件 epoch=4 不得推进闸门；提交边界=5 后 sweep
    /// 仍不得派 C。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn f01_dispatching_window_blocks_event_gate_auto() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        crate::adapter::scan_bus::set_scan_epoch_for_test(3);
        let (hook, started_rx, release_tx) = pausing_inject_hook();
        let fake = FakeInjector::ok_with_inject_hook(hook);
        let live = live_sessions(vec![sess_completed("s-f01wina", SessionStatus::Idle, 102)]);
        let st = std::sync::Arc::new(state_full_plain(live.clone(), fake.clone()));
        st.store.with(|c| {
            enq(c, "s-f01wina", "B 首条");
            enq(c, "s-f01wina", "C 次条");
        });

        let st_dispatch = st.clone();
        let handle = std::thread::spawn(move || flush_one_auto(st_dispatch.as_ref(), "s-f01wina"));
        await_inject_started(&started_rx);
        let inflight_barrier = gate_state(&st, "s-f01wina").expect("claim 预写后必须有屏障行");
        assert_eq!(
            inflight_barrier.committed,
            barrier::COMMITTED_PLACEHOLDER,
            "自动 claim 后正文写入前必须是占位预写（committed=0）"
        );

        let future_ts = chrono::Utc::now().timestamp_millis() + 3_600_000;
        crate::adapter::scan_bus::set_scan_epoch_for_test(4);
        feed_events(
            &st,
            vec![transition("s-f01wina", "idle", "processing", future_ts, 4)],
        )
        .await;
        let still_inflight = gate_state(&st, "s-f01wina").expect("屏障仍在");
        assert_eq!(
            still_inflight.phase,
            barrier::PHASE_AWAITING_TURN_START,
            "注入窗口内旧运行事件不得推进屏障（committed=0 不满足推进条件）"
        );
        assert_eq!(still_inflight.committed, barrier::COMMITTED_PLACEHOLDER);

        crate::adapter::scan_bus::set_scan_epoch_for_test(5);
        release_tx.send(()).expect("释放注入");
        assert_eq!(
            handle.join().expect("注入线程不得 panic"),
            FlushOutcome::Sent
        );
        let committed_barrier = gate_state(&st, "s-f01wina").expect("提交后屏障仍在");
        assert_eq!(committed_barrier.phase, barrier::PHASE_AWAITING_TURN_START);
        assert_eq!(committed_barrier.committed, barrier::COMMITTED_CONFIRMED);
        assert_eq!(gate_boundary(&st, "s-f01wina"), Some(5));

        sweep_if_pending(&st);
        assert_eq!(
            fake.recorded(),
            vec![(102u32, "B 首条".to_string())],
            "自动路径注入窗口内的旧事件 + sweep 不得派 C"
        );
        assert_eq!(
            pending_contents(&st, "s-f01wina"),
            vec!["C 次条".to_string()]
        );
        assert_eq!(audit_count(&st), 1);

        crate::adapter::scan_bus::set_scan_epoch_for_test(6);
        set_status(&live, "s-f01wina", SessionStatus::Processing);
        feed_events(
            &st,
            vec![transition("s-f01wina", "idle", "processing", future_ts, 6)],
        )
        .await;
        crate::adapter::scan_bus::set_scan_epoch_for_test(7);
        set_status_completed(&live, "s-f01wina", SessionStatus::Idle);
        feed_events(
            &st,
            vec![transition("s-f01wina", "processing", "idle", future_ts, 7)],
        )
        .await;
        assert_eq!(
            fake.recorded(),
            vec![
                (102u32, "B 首条".to_string()),
                (102u32, "C 次条".to_string())
            ],
            "B 回合自然结束后 C 恰一次"
        );
        assert!(pending_contents(&st, "s-f01wina").is_empty());
        assert_eq!(audit_count(&st), 2);
    }

    /// **review 轮次 5：codex「Tab 成功、Esc 失败」= 消息已入宿主队列**。
    /// 保留诚实的失败回执，但必须提交收口（当前 epoch + AwaitingTurnStart）：同一
    /// 终态不得再派 C，同时后续 B 回合仍可被观察（运行事件 → 自然终态 → C）。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn f01_codex_tab_ok_esc_fail_commits_without_relay() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        crate::adapter::scan_bus::set_scan_epoch_for_test(3);
        let fake = FakeInjector::failing_key("esc");
        // F03 repair①：运行中 codex 由 steer_unverified 前置门拦截；本测钉 Tab 成功、
        // Esc 失败的提交收口，故用可输入态（键序分支照常执行）
        let mut codex_session = sess_completed("s-f01cxhalf", SessionStatus::Idle, 103);
        crate::adapter::scan_bus::clear_relay_observation_for_test("s-f01cxhalf", "claude");
        codex_session.agent_type = AgentType::Codex;
        crate::adapter::scan_bus::set_relay_observation_for_test(fixture_observation(
            &codex_session,
            "fixture-turn:s-f01cxhalf:A",
            None,
        ));
        let live = live_sessions(vec![codex_session]);
        let st = std::sync::Arc::new(state_full_plain(live.clone(), fake.clone()));
        let b_id = st.store.with(|c| {
            let b = inject_queue::enqueue_conn(
                c,
                "s-f01cxhalf",
                "codex",
                "dev-1",
                "测试设备",
                "B 首条",
                1000,
            );
            inject_queue::enqueue_conn(
                c,
                "s-f01cxhalf",
                "codex",
                "dev-1",
                "测试设备",
                "C 次条",
                1000,
            );
            b
        });
        let b_item = st
            .store
            .with(|c| inject_queue::get_conn(c, b_id))
            .expect("codex 目标行必须可取");

        let outcome = flush_given_if_pending(st.as_ref(), &b_item, true);
        let reason = match &outcome {
            FlushOutcome::Failed(e) => e.clone(),
            other => panic!("Tab 成功、Esc 失败必须回执 Failed，实际 {other:?}"),
        };
        assert!(
            reason.contains("已入 codex 队列"),
            "失败回执必须如实说明消息已入宿主队列：{reason}"
        );
        assert_eq!(
            fake.ops(),
            vec![
                "draft:B 首条".to_string(),
                "key:tab".to_string(),
                "key:esc".to_string()
            ],
            "codex 必须走 DraftTabThenEsc，且 Tab 先于 Esc"
        );
        // 已提交收口：不是 Dispatching（停滞），也不是 Ready（同终态可再派 C）
        let half_barrier = gate_state(&st, "s-f01cxhalf").expect("Tab 成功后屏障必须存在");
        assert_eq!(
            half_barrier.phase,
            barrier::PHASE_AWAITING_TURN_START,
            "Tab 成功后 Esc 失败必须 commit 收口到 awaiting_turn_start"
        );
        assert_eq!(
            half_barrier.committed,
            barrier::COMMITTED_CONFIRMED,
            "消息已入宿主队列 → 屏障必须 committed=1"
        );
        assert_eq!(gate_boundary(&st, "s-f01cxhalf"), Some(3));

        // 同一终态：sweep 不得派 C（活体快照置 Waiting，排除「运行中」保护）
        set_status_completed(&live, "s-f01cxhalf", SessionStatus::Idle);
        sweep_if_pending(&st);
        assert_eq!(
            fake.recorded(),
            vec![(103u32, "B 首条".to_string())],
            "Esc 半失败后同一终态不得自动派 C"
        );
        assert_eq!(
            pending_contents(&st, "s-f01cxhalf"),
            vec!["C 次条".to_string()]
        );
        let audits = st.store.with(|c| write_audit::recent_conn(c, 20));
        assert_eq!(audits.len(), 1, "失败尝试恰一条审计");
        assert_eq!(audits[0].action, "fail");
        assert!(audits[0].result.contains("failed:"), "{:?}", audits[0]);

        // 旧事件 epoch=3（提交边界）不得推进/入批
        let now = chrono::Utc::now().timestamp_millis();
        feed_events(
            &st,
            vec![
                transition_tool("codex", "s-f01cxhalf", "idle", "processing", now, 3),
                transition_tool("codex", "s-f01cxhalf", "processing", "idle", now, 3),
            ],
        )
        .await;
        assert_eq!(
            fake.recorded(),
            vec![(103u32, "B 首条".to_string())],
            "Esc 半失败后的旧事件不得派 C"
        );

        // 后续 B 回合仍可观察：epoch=4 运行 → epoch=5 自然终态 → C 恰一次
        crate::adapter::scan_bus::set_scan_epoch_for_test(4);
        set_status(&live, "s-f01cxhalf", SessionStatus::Processing);
        feed_events(
            &st,
            vec![transition_tool(
                "codex",
                "s-f01cxhalf",
                "idle",
                "processing",
                now,
                4,
            )],
        )
        .await;
        crate::adapter::scan_bus::set_scan_epoch_for_test(5);
        set_status_completed(&live, "s-f01cxhalf", SessionStatus::Idle);
        feed_events(
            &st,
            vec![transition_tool(
                "codex",
                "s-f01cxhalf",
                "processing",
                "idle",
                now,
                5,
            )],
        )
        .await;
        assert_eq!(
            fake.recorded(),
            vec![
                (103u32, "B 首条".to_string()),
                (103u32, "C 次条".to_string())
            ],
            "提交收口后 B 回合仍可被观察并接力 C"
        );
        assert!(pending_contents(&st, "s-f01cxhalf").is_empty());
        assert_eq!(audit_count(&st), 2);
    }

    /// `scan_epoch == dispatch_scan_epoch` 不得推进；`0` 兼容值不能推进已有
    /// 派发记忆的闸门；`ReadyForTerminal` 首条终态例外仍保留。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn f01_scan_epoch_zero_and_equality_do_not_advance() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        // ① 边界 0：纪元 0 的可输入事件可作为首条终态
        crate::adapter::scan_bus::set_scan_epoch_for_test(0);
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess_completed("s-f01zero", SessionStatus::Idle, 96)]);
        let st = std::sync::Arc::new(state_full_plain(live.clone(), fake.clone()));
        st.store.with(|c| {
            enq(c, "s-f01zero", "B 首条");
            enq(c, "s-f01zero", "C 次条");
        });
        let now = chrono::Utc::now().timestamp_millis();
        feed_events(
            &st,
            vec![transition("s-f01zero", "processing", "idle", now, 0)],
        )
        .await;
        assert_eq!(
            fake.recorded(),
            vec![(96u32, "B 首条".to_string())],
            "ReadyForTerminal 首条终态例外：纪元 0 也可派 B"
        );
        // 已派发（提交边界 0）：纪元 0 运行/就绪不得推进/入批（0 > 0 为假）
        feed_events(
            &st,
            vec![
                transition("s-f01zero", "idle", "processing", now, 0),
                transition("s-f01zero", "processing", "idle", now, 0),
            ],
        )
        .await;
        assert_eq!(
            fake.recorded(),
            vec![(96u32, "B 首条".to_string())],
            "纪元 0 不得推进已有派发记忆的闸门"
        );
        assert_eq!(
            pending_contents(&st, "s-f01zero"),
            vec!["C 次条".to_string()]
        );
        assert_eq!(audit_count(&st), 1);
        // 纪元 1（运行）→ 纪元 2（可输入）均 > 边界 0 → C 恰一次
        crate::adapter::scan_bus::set_scan_epoch_for_test(1);
        feed_events(
            &st,
            vec![transition("s-f01zero", "idle", "processing", now, 1)],
        )
        .await;
        set_status_completed(&live, "s-f01zero", SessionStatus::Idle);
        crate::adapter::scan_bus::set_scan_epoch_for_test(2);
        feed_events(
            &st,
            vec![transition("s-f01zero", "processing", "idle", now, 2)],
        )
        .await;
        assert_eq!(
            fake.recorded(),
            vec![(96u32, "B 首条".to_string()), (96u32, "C 次条".to_string())],
            "大于边界的新纪元事件正常放行"
        );

        // ② 等值边界：派发提交纪元 2 → 边界 2；纪元 2 的事件不得推进
        crate::adapter::scan_bus::set_scan_epoch_for_test(2);
        let fake2 = FakeInjector::ok();
        let live2 = live_sessions(vec![sess_completed("s-f01eq", SessionStatus::Idle, 97)]);
        let st2 = std::sync::Arc::new(state_full_plain(live2.clone(), fake2.clone()));
        st2.store.with(|c| {
            enq(c, "s-f01eq", "B 首条");
            enq(c, "s-f01eq", "C 次条");
        });
        reconcile_once(&st2);
        assert_eq!(fake2.recorded().len(), 1, "对账派 B");
        feed_events(
            &st2,
            vec![
                transition("s-f01eq", "idle", "processing", now, 2),
                transition("s-f01eq", "processing", "idle", now, 2),
            ],
        )
        .await;
        assert_eq!(
            fake2.recorded(),
            vec![(97u32, "B 首条".to_string())],
            "scan_epoch == dispatch_scan_epoch 不得推进/入批"
        );
        assert_eq!(
            pending_contents(&st2, "s-f01eq"),
            vec!["C 次条".to_string()]
        );
        assert_eq!(audit_count(&st2), 1);
        // 纪元 3 > 边界 2（运行）→ 纪元 4（可输入）→ C 恰一次
        crate::adapter::scan_bus::set_scan_epoch_for_test(3);
        feed_events(
            &st2,
            vec![transition("s-f01eq", "idle", "processing", now, 3)],
        )
        .await;
        set_status_completed(&live2, "s-f01eq", SessionStatus::Idle);
        crate::adapter::scan_bus::set_scan_epoch_for_test(4);
        feed_events(
            &st2,
            vec![transition("s-f01eq", "processing", "idle", now, 4)],
        )
        .await;
        assert_eq!(
            fake2.recorded(),
            vec![(97u32, "B 首条".to_string()), (97u32, "C 次条".to_string())]
        );
        assert_eq!(audit_count(&st2), 2);
    }

    // ===== R02（2026-11-26 第二轮 review 修复）：重启不得丢失接力屏障 =====
    //
    // 缺陷形态（D24 闸门的跨进程缺口）：B 已派发并落账，但进程还没观察到 B 的回合
    // 起跑就被杀掉。旧实现的内存闸门是进程内 static——重启归零后，启动对账拿**同一个
    // 可输入快照**把 C 也派出去（A 的自然终态被复用成第二次派发）。修法 = 屏障落库
    // （`inject_relay_barriers`）+ 启动恢复。下面每条用例都断言**实际出站正文/次数**
    // 与 **DB 屏障 phase**（不是只断言内存闸门）。

    /// 读某会话的屏障行（断言 DB 事实的测试缝）
    fn barrier_of(
        st: &crate::remote::server::RemoteState,
        sid: &str,
    ) -> Option<crate::database::dao::inject_relay_barrier::RelayBarrier> {
        st.store
            .with(|c| crate::database::dao::inject_relay_barrier::get_barrier_conn(c, sid))
    }

    fn attach_fixture_barrier_identity(
        store: &crate::remote::pairing::DeviceStore,
        sid: &str,
        item_id: i64,
        agent_type: &str,
        bind_current_turn: bool,
    ) {
        let Some(observation) =
            crate::adapter::scan_bus::relay_observation_for_test(sid, agent_type)
        else {
            return;
        };
        store
            .with(|conn| {
                conn.execute(
                    "UPDATE inject_relay_barriers
                    SET source_channel = ?3,
                        dispatch_action_id = ?4,
                        previous_turn_id = CASE WHEN ?5 THEN previous_turn_id ELSE ?6 END,
                        target_turn_id = CASE WHEN ?5 THEN ?6 ELSE target_turn_id END
                  WHERE session_id = ?1 AND item_id = ?2",
                    rusqlite::params![
                        sid,
                        item_id,
                        observation.channel,
                        item_id.to_string(),
                        bind_current_turn,
                        observation.turn_id,
                    ],
                )
            })
            .unwrap();
    }

    /// **R02 主验收（本任务要修的缺陷）**：真实冷启动——`boot-A` 派 B（屏障
    /// `awaiting_turn_start`）→ 丢弃 state、切到 `boot-B` 且扫描纪元重置为 1 →
    /// 重启恢复屏障 → 快照 Waiting 也不得派 C；只有新进程看到 B 起跑（epoch 1 运行）
    /// → B 自然终态（epoch 2 可输入）才派 C 一次；C 落账后屏障改指 C，再 sweep 不重复。
    ///
    /// **关键覆盖（Critical 3：进程代际）**：新进程的 epoch 从 1 重新计数，远小于
    /// 上一进程的边界 10。若不带 `boot_id`，`epoch(1) > 10` 永不成立 → B 的回合起跑
    /// 永远无法被确认 → 屏障永久停滞（C 永不派出）。异代规则使「新进程任意扫描」
    /// 都可推进，本用例直接钉住这一点。
    ///
    /// 反向验证：若 R02 未修（屏障只在内存），重启后 reconcile 会把 C 也派出去
    /// （注入器 2 条正文），本用例即红。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r02_restart_after_dispatch_without_turn_start_keeps_successor_blocked() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        set_process_boot_for_test("boot-A");
        crate::adapter::scan_bus::set_scan_epoch_for_test(10);

        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        let b_id = store.with(|c| enq(c, "s-r02", "B 已派未观测起跑"));
        let _c_id = store.with(|c| enq(c, "s-r02", "C 后继"));
        let d_id = store.with(|c| enq(c, "s-r02", "D 必须留队"));
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess_completed("s-r02", SessionStatus::Idle, 2701)]);
        let mut st_plain = state_full_plain(live.clone(), fake.clone());
        st_plain.store = store.clone();
        let st = std::sync::Arc::new(st_plain);

        // 派 B：提交边界 = 当前纪元 10
        let outcome = flush_one_auto(&st, "s-r02");
        assert_eq!(outcome, FlushOutcome::Sent, "首个可输入终态派 B");
        assert_eq!(
            fake.recorded(),
            vec![(2701u32, "B 已派未观测起跑".to_string())]
        );
        let b = barrier_of(&st, "s-r02").expect("B 落账后必须持久化屏障");
        assert_eq!(b.item_id, b_id);
        assert_eq!(
            b.phase,
            crate::database::dao::inject_relay_barrier::PHASE_AWAITING_TURN_START
        );
        assert_eq!(b.dispatch_scan_epoch, 10, "屏障记录派发提交边界");
        assert_eq!(b.agent_type, "claude", "屏障记录条目工具归属");
        assert_eq!(b.boot_id, "boot-A", "屏障记录写入时的进程代际");
        assert_eq!(
            b.committed,
            crate::database::dao::inject_relay_barrier::COMMITTED_CONFIRMED,
            "正文提交后 committed=1"
        );

        // 模拟真实冷启动：同一 store、进程内闸门归零、**新进程代际 + 纪元从 1 重计**
        drop(st);
        set_process_boot_for_test("boot-B");
        crate::adapter::scan_bus::set_scan_epoch_for_test(1);
        let st2 = std::sync::Arc::new(restart_like(store.clone(), live.clone(), fake.clone()));
        // 修复轮次 4：无启动恢复步骤——DB 屏障就是唯一权威，重启后第一次 claim /
        // 事件过滤直接读它。
        assert_eq!(
            gate_phase(&st2, "s-r02").as_deref(),
            Some(barrier::PHASE_AWAITING_TURN_START),
            "重启后屏障仍是 awaiting_turn_start"
        );
        // 快照可输入（Waiting）也不得派 C：屏障 awaiting_turn_start 必须挡住
        reconcile_once(&st2);
        sweep_if_pending(&st2);
        assert_eq!(
            fake.recorded(),
            vec![(2701u32, "B 已派未观测起跑".to_string())],
            "重启后 awaiting_turn_start 屏障必须挡住 C（实际 {:?}）",
            fake.recorded()
        );
        assert_eq!(
            pending_contents(&st2, "s-r02"),
            vec!["C 后继".to_string(), "D 必须留队".to_string()],
            "C 与 D 都仍留队"
        );

        // 新进程看到 B 起跑：epoch 1（远小于旧进程边界 10，异代必须可推进）
        feed_events(&st2, vec![transition("s-r02", "idle", "processing", 0, 1)]).await;
        assert_eq!(
            barrier_of(&st2, "s-r02").unwrap().phase,
            crate::database::dao::inject_relay_barrier::PHASE_AWAITING_TERMINAL,
            "异代进程的任意扫描事件都必须能推进屏障（否则 C 永久停滞）"
        );
        assert_eq!(fake.recorded().len(), 1, "运行事件本身不投递");

        // B 的自然终态：epoch 2 可输入事件 → C 恰一次，屏障改指 C
        set_status_completed(&live, "s-r02", SessionStatus::Idle);
        crate::adapter::scan_bus::set_scan_epoch_for_test(2);
        feed_events(&st2, vec![transition("s-r02", "processing", "idle", 0, 2)]).await;
        assert_eq!(
            fake.recorded(),
            vec![
                (2701u32, "B 已派未观测起跑".to_string()),
                (2701u32, "C 后继".to_string())
            ],
            "B 的自然终态放行 C 恰一次"
        );
        let c_barrier = barrier_of(&st2, "s-r02").expect("C 落账后屏障必须改指 C");
        assert_eq!(c_barrier.item_id, _c_id, "屏障改指 C");
        // C 走的是自动 claim（占位预写 committed=0）→ 提交后为 committed=1
        assert_eq!(
            c_barrier.phase,
            crate::database::dao::inject_relay_barrier::PHASE_AWAITING_TURN_START
        );
        assert_eq!(
            c_barrier.committed,
            crate::database::dao::inject_relay_barrier::COMMITTED_CONFIRMED
        );
        assert_eq!(c_barrier.boot_id, "boot-B", "C 的屏障属于新进程代际");
        assert_eq!(c_barrier.dispatch_scan_epoch, 2);

        // 审计：B/C 各 1 条 flush/ok；重复唤醒不增
        assert_eq!(audit_count(&st2), 2, "B、C 各一条审计");
        let audits = st2.store.with(|c| write_audit::recent_conn(c, 20));
        assert!(
            audits
                .iter()
                .all(|a| a.action == "flush" && a.result == "ok"),
            "两条审计均为自动接力 flush/ok：{audits:?}"
        );

        // **D 必须仍在队**（C 已派但它的回合未起跑，屏障 turn_start 挡住 D）
        assert_eq!(
            pending_contents(&st2, "s-r02"),
            vec!["D 必须留队".to_string()],
            "D 必须留队（等 C 的回合）"
        );
        assert_eq!(
            store
                .with(|c| inject_queue::next_pending_conn(c, "s-r02"))
                .map(|r| r.id),
            Some(d_id),
            "队首是 D（C 已派）"
        );

        // 收尾：重放终态事件 + sweep + reconcile → 只派过 C 一次、D 仍留队、审计不增
        feed_events(&st2, vec![transition("s-r02", "processing", "idle", 0, 2)]).await;
        sweep_if_pending(&st2);
        reconcile_once(&st2);
        assert_eq!(
            fake.recorded().len(),
            2,
            "收尾重放终态/扫表/对账不得多派（实际 {:?}）",
            fake.recorded()
        );
        assert_eq!(audit_count(&st2), 2, "收尾不得新增审计");
        assert_eq!(
            pending_contents(&st2, "s-r02"),
            vec!["D 必须留队".to_string()],
            "D 必须仍在队（重放终态不得越过 C 派 D）"
        );
        // 屏障仍指向 C（未被收尾事件误推进/误改指）
        let final_barrier = barrier_of(&st2, "s-r02").expect("屏障仍在");
        assert_eq!(final_barrier.item_id, _c_id);
        assert_eq!(
            final_barrier.phase,
            crate::database::dao::inject_relay_barrier::PHASE_AWAITING_TURN_START
        );
    }

    /// **R02：重启时屏障已是 awaiting_terminal → 新进程的可输入快照即可放行 C 一次**
    /// （B 的回合起跑与结束都发生在上一进程，事件证据已把 phase 推进到位）。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r02_restart_with_awaiting_terminal_dispatches_successor_once() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        set_process_boot_for_test("boot-A");
        crate::adapter::scan_bus::set_scan_epoch_for_test(10);

        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        let b_id = store.with(|c| enq(c, "s-r02term", "B 已起跑"));
        let c_id = store.with(|c| enq(c, "s-r02term", "C 等 B 终态"));
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess_completed("s-r02term", SessionStatus::Idle, 2702)]);
        let mut st_plain = state_full_plain(live.clone(), fake.clone());
        st_plain.store = store.clone();
        let st = std::sync::Arc::new(st_plain);

        // 派 B（不存在对话框）→ 屏障 awaiting_turn_start
        assert_eq!(flush_one_auto(&st, "s-r02term"), FlushOutcome::Sent);
        assert_eq!(barrier_of(&st, "s-r02term").unwrap().item_id, b_id);

        // 投喂 B 的运行事件（epoch 11 > 边界 10）→ 屏障 awaiting_terminal
        crate::adapter::scan_bus::set_scan_epoch_for_test(11);
        feed_events(
            &st,
            vec![transition("s-r02term", "idle", "processing", 0, 11)],
        )
        .await;
        assert_eq!(
            barrier_of(&st, "s-r02term").unwrap().phase,
            crate::database::dao::inject_relay_barrier::PHASE_AWAITING_TERMINAL
        );

        // 模拟进程重启（快照已是可输入态 = B 回合的自然终态）
        set_status_completed(&live, "s-r02term", SessionStatus::Idle);
        drop(st);
        set_process_boot_for_test("boot-B");
        crate::adapter::scan_bus::set_scan_epoch_for_test(1);
        let st2 = std::sync::Arc::new(restart_like(store.clone(), live.clone(), fake.clone()));
        reconcile_once(&st2);
        assert_eq!(
            fake.recorded(),
            vec![
                (2702u32, "B 已起跑".to_string()),
                (2702u32, "C 等 B 终态".to_string())
            ],
            "awaiting_terminal 屏障在重启后首个可输入快照上放行 C 一次"
        );
        let c_barrier = barrier_of(&st2, "s-r02term").expect("C 落账后屏障改指 C");
        assert_eq!(c_barrier.item_id, c_id);
        assert_eq!(
            c_barrier.phase,
            crate::database::dao::inject_relay_barrier::PHASE_AWAITING_TURN_START
        );
        // 再 sweep 不重复
        sweep_if_pending(&st2);
        reconcile_once(&st2);
        assert_eq!(fake.recorded().len(), 2, "C 只派一次");
    }

    /// **R02：屏障挡住自动路径且不得跳过队首**——B 已派（屏障 awaiting_turn_start）、
    /// C/D 在队，重启后 reconcile/sweep/flush_one_auto 全部零出站；`next_pending_conn`
    /// 仍是 C（不得越过 C 派 D）。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r02_barrier_blocks_auto_and_does_not_skip_head() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        set_process_boot_for_test("boot-A");
        crate::adapter::scan_bus::set_scan_epoch_for_test(10);

        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        let _b_id = store.with(|c| enq(c, "s-r02head", "B 已派"));
        let c_id = store.with(|c| enq(c, "s-r02head", "C 队首"));
        let _d_id = store.with(|c| enq(c, "s-r02head", "D 队尾"));
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess_completed("s-r02head", SessionStatus::Idle, 2703)]);
        let mut st_plain = state_full_plain(live.clone(), fake.clone());
        st_plain.store = store.clone();
        let st = std::sync::Arc::new(st_plain);
        assert_eq!(flush_one_auto(&st, "s-r02head"), FlushOutcome::Sent);

        drop(st);
        set_process_boot_for_test("boot-B");
        crate::adapter::scan_bus::set_scan_epoch_for_test(1);
        let st2 = std::sync::Arc::new(restart_like(store.clone(), live.clone(), fake.clone()));
        reconcile_once(&st2);
        sweep_if_pending(&st2);
        assert_eq!(
            flush_one_auto(&st2, "s-r02head"),
            FlushOutcome::Deferred,
            "屏障 awaiting_turn_start 必须让自动 entry 返回 Deferred"
        );
        assert_eq!(
            fake.recorded(),
            vec![(2703u32, "B 已派".to_string())],
            "重启后自动路径零出站（实际 {:?}）",
            fake.recorded()
        );
        // 队首仍是 C（屏障不改变 FIFO 顺序，也不允许跳过头）
        let head = store.with(|c| inject_queue::next_pending_conn(c, "s-r02head"));
        assert_eq!(head.map(|r| r.id), Some(c_id), "队首必须仍是 C（不得跳过）");
        assert_eq!(
            pending_contents(&st2, "s-r02head"),
            vec!["C 队首".to_string(), "D 队尾".to_string()]
        );
    }

    /// **R02：自动派发中止（注入失败）不删除/不降级屏障**——FakeInjector::failing
    /// 下派 B 失败，屏障仍 `awaiting_turn_start`（不得被删，也不得回落成允许 C 的
    /// 状态）；重启后自动路径零出站。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r02_aborted_dispatch_keeps_barrier_awaiting_turn_start() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        set_process_boot_for_test("boot-A");
        crate::adapter::scan_bus::set_scan_epoch_for_test(10);

        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        let b_id = store.with(|c| enq(c, "s-r02abort", "B 注入会失败"));
        let _c_id = store.with(|c| enq(c, "s-r02abort", "C 后继"));
        let fake = FakeInjector::failing("模拟注入失败");
        let live = live_sessions(vec![sess_completed(
            "s-r02abort",
            SessionStatus::Idle,
            2704,
        )]);
        let mut st_plain = state_full_plain(live.clone(), fake.clone());
        st_plain.store = store.clone();
        let st = std::sync::Arc::new(st_plain);

        let outcome = flush_one_auto(&st, "s-r02abort");
        let FlushOutcome::Failed(e) = outcome else {
            panic!("注入失败必须回 Failed，实际 {outcome:?}")
        };
        assert!(e.contains("模拟注入失败"), "{e}");
        // 屏障：仍指向 B、仍 awaiting_turn_start（中止不删除/不降级）
        let b = barrier_of(&st, "s-r02abort").expect("中止后屏障必须仍在（进程内闸门落盘）");
        assert_eq!(b.item_id, b_id);
        assert_eq!(
            b.phase,
            crate::database::dao::inject_relay_barrier::PHASE_AWAITING_TURN_START,
            "中止的派发不得把屏障降级/推进"
        );
        assert_eq!(
            fake.recorded(),
            vec![(2704u32, "B 注入会失败".to_string())],
            "正文尝试一次（注入器失败但调用发生）"
        );

        // 重启后：自动路径仍零出站（屏障挡住 C；B 已 failed 退出可见队列）
        drop(st);
        set_process_boot_for_test("boot-B");
        crate::adapter::scan_bus::set_scan_epoch_for_test(1);
        let st2 = std::sync::Arc::new(restart_like(store.clone(), live.clone(), fake.clone()));
        reconcile_once(&st2);
        sweep_if_pending(&st2);
        assert_eq!(
            fake.recorded().len(),
            1,
            "重启后自动路径不得因中止派发而放行 C（实际 {:?}）",
            fake.recorded()
        );
        assert_eq!(
            pending_contents(&st2, "s-r02abort"),
            vec!["C 后继".to_string()],
            "C 仍留队"
        );
    }

    /// **R02：settle 写失败不得被 jump 路径吞掉**——`failed_reason` 写入被 trigger
    /// 阻断 + 注入失败 → `flush_given_with(jump=true)` 必须返回
    /// `Failed(QUEUE_FAILED_PERSIST_FAIL…)`（而不是原始注入错误）：行状态没定案，
    /// 端点要按可地址化 unavailable 处置。
    #[test]
    fn r02_failed_settle_error_is_not_swallowed_by_jump_path() {
        let fake = FakeInjector::failing("模拟注入失败");
        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        // 阻断 failed_reason 写入（行既不能变 failed，也不会变 sent）
        store
            .with(|c| {
                c.execute_batch(
                    "CREATE TRIGGER block_failed
                     BEFORE UPDATE OF failed_reason ON inject_queue
                     WHEN NEW.failed_reason IS NOT NULL
                     BEGIN SELECT RAISE(ABORT, 'failed blocked'); END;",
                )
            })
            .unwrap();
        let live = live_sessions(vec![sess("s-r02seterr", SessionStatus::Waiting, 2705)]);
        let mut st_plain = state_full_plain(live.clone(), fake.clone());
        st_plain.store = store.clone();
        let st = std::sync::Arc::new(st_plain);
        let id = store.with(|c| enq(c, "s-r02seterr", "失败落库也失败"));
        let item = store
            .with(|c| inject_queue::get_conn(c, id))
            .expect("行必须可取");

        let outcome = flush_given_with(st.as_ref(), &item, true, TurnStopMode::Production, false);
        let FlushOutcome::Failed(e) = outcome else {
            panic!("settle 失败必须上抛 Failed，实际 {outcome:?}")
        };
        assert!(
            e.contains(ERR_QUEUE_FAILED_PERSIST_FAIL),
            "必须回 QUEUE_FAILED_PERSIST_FAIL（而不是原始注入错误）：{e}"
        );
        // 行未定案：既不 failed 也不 sent
        let row = store.with(|c| inject_queue::get_conn(c, id)).unwrap();
        assert_eq!(row.failed_reason, None);
        assert_eq!(row.sent_at, None);
    }

    // ===== R02 修复轮次 1（2026-11-27）：两阶段提交 / 进程代际 / 归属 / 撤回 =====

    /// **R02-13a：claim 占位预写失败 → Deferred、注入器 0 次**。
    ///
    /// 用 trigger 阻断屏障表的 INSERT：自动 claim 的预写必失败。此时**不得**退化成
    /// 「仅进程内闸门生效」出站——重启后 C 的屏障就没了，后继会被派出去。行也必须
    /// 保持 pending 不动（没有认领、没有结算写）。
    #[test]
    fn r02_claim_placeholder_failure_defers_without_any_inject() {
        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        store
            .with(|c| {
                c.execute_batch(
                    "CREATE TRIGGER block_barrier_insert
                     BEFORE INSERT ON inject_relay_barriers
                     BEGIN SELECT RAISE(ABORT, 'barrier insert blocked'); END;",
                )
            })
            .unwrap();
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess_completed(
            "s-r02claimfail",
            SessionStatus::Idle,
            2706,
        )]);
        let mut st_plain = state_full_plain(live.clone(), fake.clone());
        st_plain.store = store.clone();
        let st = std::sync::Arc::new(st_plain);
        let id = store.with(|c| enq(c, "s-r02claimfail", "占位预写会失败"));

        // 修复轮次 5：预写移到 reservation 之后 → 失败时回 `Held(barrier_persist_failed)`
        // 并释放本次占位（行回到 pending）。关键是**零出站**，并且不留下屏障行。
        assert_eq!(
            flush_one_auto(&st, "s-r02claimfail"),
            FlushOutcome::Held(HELD_REASON_BARRIER_PERSIST_FAILED.to_string()),
            "预写失败必须非消费回执（不得出站）"
        );
        assert!(
            fake.recorded().is_empty(),
            "注入器必须 0 次（实际 {:?}）",
            fake.recorded()
        );
        // 行未被动过：仍 pending、无占位、无 sent/failed
        let row = store.with(|c| inject_queue::get_conn(c, id)).unwrap();
        assert_eq!(row.sent_at, None);
        assert_eq!(row.failed_reason, None);
        assert_eq!(row.dispatch_reserved_at, None);
        // settle 把 Held 落成 held_reason → 行退出 pending 但**仍可见**（用户可重试/撤回）
        assert_eq!(
            visible_contents(&st, "s-r02claimfail"),
            vec!["占位预写会失败".to_string()],
            "行仍可见（held），可显式重试"
        );
        assert_eq!(
            held_reason_of(&st, "s-r02claimfail", "占位预写会失败").as_deref(),
            Some(HELD_REASON_BARRIER_PERSIST_FAILED),
            "held 原因必须是 barrier_persist_failed"
        );
        // 修复轮次 4：预写失败 → 无屏障行（DB 是唯一权威；不存在「只写了内存」）
        assert!(
            gate_state(&st, "s-r02claimfail").is_none(),
            "预写失败不得留下任何屏障行"
        );
    }

    /// **R02-13b：提交（committed=1）写失败 → HeldReserved；注入器 1 次、行保留占位、
    /// forced-held 置位；同 store 重启后 reconcile 不派 C（队首 reserved）。**
    ///
    /// trigger 只阻断屏障表的 **UPDATE**（预写走 INSERT 可通过）——精确模拟「正文已
    /// 写入、提交落库失败」。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r02_commit_failure_keeps_reservation_and_blocks_restart() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        set_process_boot_for_test("boot-A");
        crate::adapter::scan_bus::set_scan_epoch_for_test(10);

        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        let b_id = store.with(|c| enq(c, "s-r02commitfail", "B 正文已写入"));
        let _c_id = store.with(|c| enq(c, "s-r02commitfail", "C 后继"));
        store
            .with(|c| {
                c.execute_batch(
                    "CREATE TRIGGER block_barrier_update
                     BEFORE UPDATE ON inject_relay_barriers
                     BEGIN SELECT RAISE(ABORT, 'barrier update blocked'); END;",
                )
            })
            .unwrap();
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess_completed(
            "s-r02commitfail",
            SessionStatus::Idle,
            2707,
        )]);
        let mut st_plain = state_full_plain(live.clone(), fake.clone());
        st_plain.store = store.clone();
        let st = std::sync::Arc::new(st_plain);

        let outcome = flush_one_auto(&st, "s-r02commitfail");
        assert_eq!(
            outcome,
            FlushOutcome::HeldReserved(HELD_REASON_BARRIER_PERSIST_FAILED.to_string()),
            "屏障提交失败必须回 HeldReserved"
        );
        assert_eq!(
            fake.recorded(),
            vec![(2707u32, "B 正文已写入".to_string())],
            "正文注入恰 1 次"
        );
        // 行：sent_at 未写、占位保留（重启后队首仍 reserved）
        let row = store
            .with(|c| inject_queue::get_conn(c, b_id))
            .expect("行保留");
        assert_eq!(row.sent_at, None, "提交失败不得落 sent");
        assert!(row.dispatch_reserved_at.is_some(), "必须保留派发占位");
        assert_eq!(row.failed_reason, None, "不得伪装成 failed");
        assert_eq!(row.held_reason, None, "不得写 held_reason（正文已写入）");
        // 进程内强制 held 置位（本进程内自动路径停手）
        assert!(
            is_forced_held_item(&st, b_id),
            "必须置进程内强制 held（barrier_persist_failed）"
        );
        assert_eq!(
            forced_held_reason(&st, b_id).as_deref(),
            Some(HELD_REASON_BARRIER_PERSIST_FAILED)
        );

        // 同 store 重启（新 boot）→ 队首仍是 reserved 行 → reconcile 不派 C
        drop(st);
        set_process_boot_for_test("boot-B");
        crate::adapter::scan_bus::set_scan_epoch_for_test(1);
        let st2 = std::sync::Arc::new(restart_like(store.clone(), live.clone(), fake.clone()));
        assert!(
            store
                .with(|c| inject_queue::next_pending_conn(c, "s-r02commitfail"))
                .is_none(),
            "队首 reserved 行必须阻塞 next_pending_conn"
        );
        reconcile_once(&st2);
        sweep_if_pending(&st2);
        assert_eq!(
            fake.recorded(),
            vec![(2707u32, "B 正文已写入".to_string())],
            "重启后自动路径不得派 C（实际 {:?}）",
            fake.recorded()
        );
        assert_eq!(
            pending_contents(&st2, "s-r02commitfail"),
            vec!["C 后继".to_string()],
            "C 仍留队"
        );
    }

    /// **R02-14a：显式 send（jump=false）的屏障跨重启有效**：send 派 B（正常）→
    /// 以新 boot 重启 → 不派 C；B 起跑 + 终态后才派 C。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r02_explicit_send_barrier_survives_restart() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        set_process_boot_for_test("boot-A");
        crate::adapter::scan_bus::set_scan_epoch_for_test(10);

        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        let b_id = store.with(|c| enq(c, "s-r02send", "B 显式发送"));
        let c_id = store.with(|c| enq(c, "s-r02send", "C 后继"));
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess_completed("s-r02send", SessionStatus::Idle, 2708)]);
        let mut st_plain = state_full_plain(live.clone(), fake.clone());
        st_plain.store = store.clone();
        let st = std::sync::Arc::new(st_plain);

        // 显式直发（jump=false，auto_relay=false）→ note_dispatch_started + commit
        assert_eq!(
            flush_one(&st, "s-r02send", false),
            FlushOutcome::Sent,
            "显式直发必须成功"
        );
        let b = barrier_of(&st, "s-r02send").expect("显式派发同样必须写屏障");
        assert_eq!(b.item_id, b_id);
        assert_eq!(b.boot_id, "boot-A");
        assert_eq!(
            b.committed,
            crate::database::dao::inject_relay_barrier::COMMITTED_CONFIRMED
        );

        // 重启（新 boot、纪元重计）→ 快照虽然可输入，屏障 awaiting_turn_start 必须挡住
        drop(st);
        set_process_boot_for_test("boot-B");
        crate::adapter::scan_bus::set_scan_epoch_for_test(1);
        let st2 = std::sync::Arc::new(restart_like(store.clone(), live.clone(), fake.clone()));
        reconcile_once(&st2);
        sweep_if_pending(&st2);
        assert_eq!(
            fake.recorded(),
            vec![(2708u32, "B 显式发送".to_string())],
            "重启后不得派 C（实际 {:?}）",
            fake.recorded()
        );

        // B 起跑（异代 epoch 1）+ 终态（epoch 2）→ C 恰一次
        feed_events(
            &st2,
            vec![transition("s-r02send", "idle", "processing", 0, 1)],
        )
        .await;
        assert_eq!(
            barrier_of(&st2, "s-r02send").unwrap().phase,
            crate::database::dao::inject_relay_barrier::PHASE_AWAITING_TERMINAL
        );
        set_status_completed(&live, "s-r02send", SessionStatus::Idle);
        crate::adapter::scan_bus::set_scan_epoch_for_test(2);
        feed_events(
            &st2,
            vec![transition("s-r02send", "processing", "idle", 0, 2)],
        )
        .await;
        assert_eq!(
            fake.recorded(),
            vec![
                (2708u32, "B 显式发送".to_string()),
                (2708u32, "C 后继".to_string())
            ],
            "B 回合结束后 C 恰派一次"
        );
        assert_eq!(barrier_of(&st2, "s-r02send").unwrap().item_id, c_id);
    }

    /// **R02-14b：显式 jump（jump=true）的屏障跨重启有效**（同构，走
    /// `flush_given_if_visible_confirmed`）。**相邻条目**：`r02_explicit_jump_barrier_survives_restart`
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r02_explicit_jump_barrier_survives_restart() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        set_process_boot_for_test("boot-A");
        crate::adapter::scan_bus::set_scan_epoch_for_test(10);

        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        let b_id = store.with(|c| enq(c, "s-r02jump", "B 插队发送"));
        let c_id = store.with(|c| enq(c, "s-r02jump", "C 后继"));
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess_completed("s-r02jump", SessionStatus::Idle, 2709)]);
        let mut st_plain = state_full_plain(live.clone(), fake.clone());
        st_plain.store = store.clone();
        let st = std::sync::Arc::new(st_plain);

        let b_item = store
            .with(|c| inject_queue::get_conn(c, b_id))
            .expect("B 行必须可取");
        assert_eq!(
            flush_given_if_visible_confirmed(st.as_ref(), &b_item, true, false),
            FlushOutcome::Sent,
            "显式插队必须成功"
        );
        let b = barrier_of(&st, "s-r02jump").expect("插队同样必须写屏障");
        assert_eq!(b.item_id, b_id);
        assert_eq!(b.boot_id, "boot-A");

        drop(st);
        set_process_boot_for_test("boot-B");
        crate::adapter::scan_bus::set_scan_epoch_for_test(1);
        let st2 = std::sync::Arc::new(restart_like(store.clone(), live.clone(), fake.clone()));
        reconcile_once(&st2);
        sweep_if_pending(&st2);
        assert_eq!(
            fake.recorded(),
            vec![(2709u32, "B 插队发送".to_string())],
            "重启后不得派 C（实际 {:?}）",
            fake.recorded()
        );

        feed_events(
            &st2,
            vec![transition("s-r02jump", "idle", "processing", 0, 1)],
        )
        .await;
        set_status_completed(&live, "s-r02jump", SessionStatus::Idle);
        crate::adapter::scan_bus::set_scan_epoch_for_test(2);
        feed_events(
            &st2,
            vec![transition("s-r02jump", "processing", "idle", 0, 2)],
        )
        .await;
        assert_eq!(
            fake.recorded(),
            vec![
                (2709u32, "B 插队发送".to_string()),
                (2709u32, "C 后继".to_string())
            ],
            "B 回合结束后 C 恰派一次"
        );
        assert_eq!(barrier_of(&st2, "s-r02jump").unwrap().item_id, c_id);
    }

    /// **R02-15：归属——同 session_id 但不同 agent_type 的事件不得推进屏障**。
    /// 队列侧：屏障写 `claude`，投喂 `codex` 运行事件 → 屏障不推进、C 不派。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r02_event_from_other_tool_does_not_advance_barrier() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        set_process_boot_for_test("boot-A");
        crate::adapter::scan_bus::set_scan_epoch_for_test(10);

        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        let _b_id = store.with(|c| enq(c, "s-r02own", "B 已派"));
        let _c_id = store.with(|c| enq(c, "s-r02own", "C 后继"));
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess_completed("s-r02own", SessionStatus::Idle, 2710)]);
        let mut st_plain = state_full_plain(live.clone(), fake.clone());
        st_plain.store = store.clone();
        let st = std::sync::Arc::new(st_plain);
        assert_eq!(flush_one_auto(&st, "s-r02own"), FlushOutcome::Sent);

        // 同代（boot-A）但工具不同的运行事件 → 不得推进
        let mut ev = transition("s-r02own", "idle", "processing", 0, 11);
        ev.agent_type = "codex".into();
        feed_events(&st, vec![ev]).await;
        assert_eq!(
            barrier_of(&st, "s-r02own").unwrap().phase,
            crate::database::dao::inject_relay_barrier::PHASE_AWAITING_TURN_START,
            "不同工具的事件不得推进屏障"
        );
        assert_eq!(fake.recorded().len(), 1, "不得派 C");

        // 同工具事件才推进（对照）
        feed_events(
            &st,
            vec![transition("s-r02own", "idle", "processing", 0, 11)],
        )
        .await;
        assert_eq!(
            barrier_of(&st, "s-r02own").unwrap().phase,
            crate::database::dao::inject_relay_barrier::PHASE_AWAITING_TERMINAL,
            "同工具事件必须推进"
        );
    }

    /// **R02-16（修复轮次 4 更新）：撤回删除行+屏障 → 不重启即可派后继**
    /// （DB 屏障消失 = 下一次 claim 命中「无屏障行」分支）。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r02_retract_clears_gate_and_dispatches_successor_without_restart() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        set_process_boot_for_test("boot-A");
        crate::adapter::scan_bus::set_scan_epoch_for_test(10);

        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        let b_id = store.with(|c| enq(c, "s-r02retract", "B 被撤回"));
        let c_id = store.with(|c| enq(c, "s-r02retract", "C 后继"));
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess_completed(
            "s-r02retract",
            SessionStatus::Idle,
            2711,
        )]);
        let mut st_plain = state_full_plain(live.clone(), fake.clone());
        st_plain.store = store.clone();
        let st = std::sync::Arc::new(st_plain);
        assert_eq!(flush_one_auto(&st, "s-r02retract"), FlushOutcome::Sent);
        assert_eq!(barrier_of(&st, "s-r02retract").unwrap().item_id, b_id);
        assert_eq!(
            barrier_of(&st, "s-r02retract").unwrap().phase,
            barrier::PHASE_AWAITING_TURN_START
        );

        // 撤回 B：行 + 屏障同事务删除（DB 权威直接消失，无需任何进程内动作）
        assert!(store
            .with(
                |c| crate::database::dao::inject_relay_barrier::retract_with_barrier_conn(
                    c,
                    "s-r02retract",
                    b_id
                )
            )
            .unwrap());
        assert!(barrier_of(&st, "s-r02retract").is_none(), "屏障已删");

        // 不重启：下一次自动路径直接放行 C
        assert_eq!(
            flush_one_auto(&st, "s-r02retract"),
            FlushOutcome::Sent,
            "撤回后同进程即可派后继（无需重启）"
        );
        assert_eq!(
            fake.recorded(),
            vec![
                (2711u32, "B 被撤回".to_string()),
                (2711u32, "C 后继".to_string())
            ]
        );
        assert_eq!(barrier_of(&st, "s-r02retract").unwrap().item_id, c_id);
    }

    /// **R02-16b：撤回只删指向自己的屏障行**（其它条目的屏障不受影响）。
    #[test]
    fn r02_retract_only_clears_own_barrier_row() {
        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess("s-r02othergate", SessionStatus::Waiting, 2712)]);
        let mut st_plain = state_full_plain(live, fake);
        st_plain.store = store.clone();
        store.with(|c| {
            barrier::upsert_barrier_conn(
                c,
                "s-r02othergate",
                999,
                barrier::PHASE_AWAITING_TERMINAL,
                10,
                "claude",
                "boot-A",
                barrier::COMMITTED_CONFIRMED,
                4242,
                1000,
            )
            .unwrap()
        });
        // 屏障指向 999：撤回一条不存在的行 → 不动屏障
        assert!(!store
            .with(|c| barrier::retract_with_barrier_conn(c, "s-r02othergate", 1000))
            .unwrap());
        let still = store
            .with(|c| barrier::try_get_barrier_conn(c, "s-r02othergate").unwrap())
            .expect("屏障必须仍在");
        assert_eq!(still.item_id, 999);
        assert_eq!(still.phase, barrier::PHASE_AWAITING_TERMINAL);
    }

    /// **R02-17：保留 D 验证不越过 C**——屏障 awaiting_terminal 时 C 是队首，D 在队尾：
    /// 放行只派 C 一条，D 仍留在队里等 C 的回合。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r02_successor_dispatch_does_not_skip_to_tail() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        set_process_boot_for_test("boot-A");
        crate::adapter::scan_bus::set_scan_epoch_for_test(10);

        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        let b_id = store.with(|c| enq(c, "s-r02fifo", "B 已派"));
        let c_id = store.with(|c| enq(c, "s-r02fifo", "C 队首"));
        let d_id = store.with(|c| enq(c, "s-r02fifo", "D 队尾"));
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess_completed("s-r02fifo", SessionStatus::Idle, 2713)]);
        let mut st_plain = state_full_plain(live.clone(), fake.clone());
        st_plain.store = store.clone();
        let st = std::sync::Arc::new(st_plain);
        assert_eq!(flush_one_auto(&st, "s-r02fifo"), FlushOutcome::Sent);
        assert_eq!(barrier_of(&st, "s-r02fifo").unwrap().item_id, b_id);

        // B 起跑 → 屏障 awaiting_terminal
        feed_events(
            &st,
            vec![transition("s-r02fifo", "idle", "processing", 0, 11)],
        )
        .await;
        assert_eq!(
            barrier_of(&st, "s-r02fifo").unwrap().phase,
            crate::database::dao::inject_relay_barrier::PHASE_AWAITING_TERMINAL
        );

        // B 终态 → 只派 C（不跳到 D）
        set_status_completed(&live, "s-r02fifo", SessionStatus::Idle);
        crate::adapter::scan_bus::set_scan_epoch_for_test(12);
        feed_events(
            &st,
            vec![transition("s-r02fifo", "processing", "idle", 0, 12)],
        )
        .await;
        assert_eq!(
            fake.recorded(),
            vec![
                (2713u32, "B 已派".to_string()),
                (2713u32, "C 队首".to_string())
            ],
            "只派队首 C，不得跳到 D"
        );
        let barrier = barrier_of(&st, "s-r02fifo").unwrap();
        assert_eq!(barrier.item_id, c_id, "屏障改指 C");
        assert_eq!(
            pending_contents(&st, "s-r02fifo"),
            vec!["D 队尾".to_string()],
            "D 必须仍在队（等 C 的回合）"
        );
        assert_eq!(
            d_id,
            store
                .with(|c| inject_queue::next_pending_conn(c, "s-r02fifo"))
                .map(|r| r.id)
                .unwrap_or(0)
        );
    }

    // ===== R02 修复轮次 2（2026-11-27）：显式两阶段 / 中止 epoch / Failed 清理 / claim 校验 =====

    /// **R02-轮2-C1a：显式 jump 的占位预写失败 → 零出站、行保留。**
    ///
    /// 形态：先入队 C（队首），再入队 B 并显式 jump B（非队首）。屏障表 INSERT 被
    /// 阻断 → 预写失败 → 正文 0 次、`Held(barrier_persist_failed)`、B 行仍 pending、
    /// 内存闸门回滚。
    #[test]
    fn r02_round2_explicit_jump_placeholder_failure_sends_nothing() {
        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        store
            .with(|c| {
                c.execute_batch(
                    "CREATE TRIGGER block_barrier_insert
                     BEFORE INSERT ON inject_relay_barriers
                     BEGIN SELECT RAISE(ABORT, 'barrier insert blocked'); END;",
                )
            })
            .unwrap();
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess("s-r2jumpclaim", SessionStatus::Waiting, 2720)]);
        let mut st_plain = state_full_plain(live, fake.clone());
        st_plain.store = store.clone();
        let st = std::sync::Arc::new(st_plain);
        // 先 C（队首），再 B（本次点名派发对象）
        let _c_id = store.with(|c| enq(c, "s-r2jumpclaim", "C 队首"));
        let b_id = store.with(|c| enq(c, "s-r2jumpclaim", "B 点名插队"));
        let b_item = store
            .with(|c| inject_queue::get_conn(c, b_id))
            .expect("B 行必须可取");

        assert_eq!(
            flush_given_if_visible_confirmed(st.as_ref(), &b_item, true, false),
            FlushOutcome::Held(HELD_REASON_BARRIER_PERSIST_FAILED.to_string()),
            "显式 jump 预写失败必须回 Held(barrier_persist_failed)"
        );
        assert!(
            fake.recorded().is_empty(),
            "预写失败必须零出站（实际 {:?}）",
            fake.recorded()
        );
        let row = store.with(|c| inject_queue::get_conn(c, b_id)).unwrap();
        assert_eq!(row.sent_at, None);
        assert_eq!(row.dispatch_reserved_at, None, "未认领不得留占位");
        // 行保留语义：C 仍 pending；B 被 settle 落成 held（正文确定未写入，用户可
        // 显式重试/撤回）——两者都必须仍可见
        assert_eq!(
            pending_contents(&st, "s-r2jumpclaim"),
            vec!["C 队首".to_string()],
            "C 仍 pending"
        );
        assert_eq!(
            visible_contents(&st, "s-r2jumpclaim"),
            vec!["C 队首".to_string(), "B 点名插队".to_string()],
            "两条都必须仍可见（B 落 held，未隐藏）"
        );
        assert_eq!(
            held_reason_of(&st, "s-r2jumpclaim", "B 点名插队").as_deref(),
            Some(HELD_REASON_BARRIER_PERSIST_FAILED),
            "B 的 held 原因必须是 barrier_persist_failed"
        );
        // 修复轮次 4：预写失败 → 无屏障行
        assert!(
            gate_state(&st, "s-r2jumpclaim").is_none(),
            "预写失败不得留下任何屏障行"
        );
    }

    /// **R02-轮2-C1b：显式 jump 的提交失败 → 正文 1 次、committed=0 屏障在库（指向 B），
    /// 同 store 重启后 reconcile 零 C 出站。**
    ///
    /// 关键前提：**B 不是队首**（C 先入队）。若无会话级屏障，重启后
    /// `next_pending_conn` 直接返回 C 并派出去——这条用例钉住的正是「屏障不依赖
    /// 本次条目是否队首」。
    ///
    /// **R03-4（Major C）夹具迁移**：活体快照改用 [`sess_completed`]（`Idle` +
    /// `Completed`，pid=2721 与屏障 `target_pid` 一致）。旧夹具 `Idle + Unknown`
    /// 会让重启后的 `reconcile_once`/`sweep_if_pending` 在终态门提前返回，
    /// **被测的「非队首屏障」根本没被触及**。
    ///
    /// 变异自检：若屏障不落库（无会话级屏障行），本用例会在
    /// `assert_eq!(fake.recorded().len(), 1, "重启后 C 不得被派出")` 处失败。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r02_round2_explicit_jump_commit_failure_blocks_restart_even_when_not_head() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        set_process_boot_for_test("boot-A");
        crate::adapter::scan_bus::set_scan_epoch_for_test(10);

        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        let _c_id = store.with(|c| enq(c, "s-r2jumpcommit", "C 队首"));
        let b_id = store.with(|c| enq(c, "s-r2jumpcommit", "B 点名插队"));
        // 只阻断 UPDATE：占位预写（INSERT）通过，提交（upsert → UPDATE）失败
        store
            .with(|c| {
                c.execute_batch(
                    "CREATE TRIGGER block_barrier_update
                     BEFORE UPDATE ON inject_relay_barriers
                     BEGIN SELECT RAISE(ABORT, 'barrier update blocked'); END;",
                )
            })
            .unwrap();
        let fake = FakeInjector::ok();
        // 完成证据由夹具显式声明（`sess_completed`）：重启后的自动路径必须能过
        // 自然终态门，才验证得到「非队首屏障」（Major C）。
        let live = live_sessions(vec![sess_completed(
            "s-r2jumpcommit",
            SessionStatus::Idle,
            2721,
        )]);
        let mut st_plain = state_full_plain(live.clone(), fake.clone());
        st_plain.store = store.clone();
        let st = std::sync::Arc::new(st_plain);
        let b_item = store
            .with(|c| inject_queue::get_conn(c, b_id))
            .expect("B 行必须可取");

        let outcome = flush_given_if_visible_confirmed(st.as_ref(), &b_item, true, false);
        assert_eq!(
            outcome,
            FlushOutcome::HeldReserved(HELD_REASON_BARRIER_PERSIST_FAILED.to_string()),
            "提交失败必须回 HeldReserved"
        );
        assert_eq!(
            fake.recorded(),
            vec![(2721u32, "B 点名插队".to_string())],
            "正文恰 1 次（正文已写入）"
        );
        // DB：committed=0 屏障在库、指向 B（预写成功，提交失败）
        let b = barrier_of(&st, "s-r2jumpcommit").expect("预写的屏障必须仍在库");
        assert_eq!(b.item_id, b_id, "屏障指向本次显式派发的 B");
        assert_eq!(
            b.committed,
            crate::database::dao::inject_relay_barrier::COMMITTED_PLACEHOLDER,
            "提交失败 → committed 仍是 0（占位预写）"
        );
        // 行：占位保留、sent 未写
        let row = store.with(|c| inject_queue::get_conn(c, b_id)).unwrap();
        assert!(row.dispatch_reserved_at.is_some(), "占位必须保留");
        assert_eq!(row.sent_at, None);

        // 同 store 重启（新 boot）：即使队首是 C，屏障（committed=0）也必须挡住
        drop(st);
        set_process_boot_for_test("boot-B");
        crate::adapter::scan_bus::set_scan_epoch_for_test(1);
        let st2 = std::sync::Arc::new(restart_like(store.clone(), live.clone(), fake.clone()));

        // 队首确实是 C（B 不是队首——若无屏障，C 会被派出去）
        assert_eq!(
            store
                .with(|c| inject_queue::next_pending_conn(c, "s-r2jumpcommit"))
                .map(|r| r.id),
            Some(_c_id),
            "队首是 C（B 保留占位不可领取）"
        );
        reconcile_once(&st2);
        sweep_if_pending(&st2);
        assert_eq!(
            fake.recorded().len(),
            1,
            "重启后 C 不得被派出（实际 {:?}）",
            fake.recorded()
        );
    }

    /// **R02-轮2-I2：中止时必须把 epoch 写成中止时刻**——claim epoch 10 → 注入期间
    /// 扫描 11 → abort epoch 12 → 投喂 epoch 11 运行事件 → DB 仍 `awaiting_turn_start`。
    ///
    /// 缺陷形态（修复轮 1 残留）：中止补写沿用 claim 时的边界 10，于是 epoch 11 的
    /// 运行事件（注入期间启动的旧扫描）满足 `11 > 10` → 把「正文未写入」的占位置成
    /// `awaiting_terminal` → 后继被放出去。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r02_round2_abort_writes_abort_epoch_so_stale_scan_cannot_advance() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        set_process_boot_for_test("boot-A");
        crate::adapter::scan_bus::set_scan_epoch_for_test(10);
        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        let _b_id = store.with(|c| enq(c, "s-r2abortepoch", "B 注入会失败"));
        let _c_id = store.with(|c| enq(c, "s-r2abortepoch", "C 后继"));
        let fake = FakeInjector::failing("模拟注入失败");
        let live = live_sessions(vec![sess_completed(
            "s-r2abortepoch",
            SessionStatus::Idle,
            2722,
        )]);
        let mut st_plain = state_full_plain(live, fake.clone());
        st_plain.store = store.clone();
        let st = std::sync::Arc::new(st_plain);

        // 注入失败 → guard Drop 走 note_dispatch_aborted（此时 scan_epoch 仍是 10）→
        // 先把 abort 时刻调到 12 再 abort 不现实（Drop 自动触发），故用注入钩子模拟
        // 「注入期间启动了扫描 11」，再在 Drop 前把 epoch 推到 12。
        // 实现方式：hook 里推进到 11（注入中启动的扫描），随后测试主线把 epoch 设 12，
        // 但 Drop 在 try_flush 返回时就已执行。故改为直接驱动 note_dispatch_aborted。
        //
        // 先手工 claim（模拟 claim 时 epoch=10），再设 epoch=11/12，最后调 abort。
        let b_item = store
            .with(|c| inject_queue::get_conn(c, _b_id))
            .expect("B 行必须可取");
        // 屏障 target_pid 必须等于活体会话的 pid（Major 1：事件推进按当前快照 pid 核验）
        let session = st
            .fresh_session_source()
            .sessions
            .into_iter()
            .find(|session| session.id == "s-r2abortepoch")
            .unwrap();
        let binding = explicit_dispatch_binding(
            &b_item,
            &session,
            &(st.fresh_session_snapshot)(crate::remote::server::FreshSessionMode::Cached)
                .relay_observations,
        );
        assert!(note_dispatch_started(
            &st,
            "s-r2abortepoch",
            &b_item,
            2722,
            &binding
        ));
        let claimed = barrier_of(&st, "s-r2abortepoch").expect("claim 必须写占位");
        assert_eq!(claimed.dispatch_scan_epoch, 10);
        assert_eq!(
            claimed.committed,
            crate::database::dao::inject_relay_barrier::COMMITTED_PLACEHOLDER
        );
        // 注入期间启动了扫描（epoch 11），随后中止发生在 epoch 12
        crate::adapter::scan_bus::set_scan_epoch_for_test(11);
        crate::adapter::scan_bus::set_scan_epoch_for_test(12);
        note_dispatch_aborted(&st, "s-r2abortepoch", _b_id);
        let after_abort = barrier_of(&st, "s-r2abortepoch").expect("中止后屏障仍在");
        assert_eq!(
            after_abort.dispatch_scan_epoch, 12,
            "中止必须把边界写成中止时刻的 epoch（不是 claim 时的 10）"
        );
        assert_eq!(
            after_abort.committed,
            crate::database::dao::inject_relay_barrier::COMMITTED_CONFIRMED,
            "中止把占位标记为可推进"
        );

        // 投喂 epoch 11（注入期间启动的旧扫描）运行事件 → 不得推进
        feed_events(
            &st,
            vec![transition("s-r2abortepoch", "waiting", "processing", 0, 11)],
        )
        .await;
        assert_eq!(
            barrier_of(&st, "s-r2abortepoch").unwrap().phase,
            crate::database::dao::inject_relay_barrier::PHASE_AWAITING_TURN_START,
            "中止前的旧扫描（epoch 11 ≤ 12）不得推进屏障"
        );
        assert_eq!(fake.recorded().len(), 0, "零出站");

        // 对照：epoch 13（> 中止边界 12）的运行事件可以推进
        crate::adapter::scan_bus::set_scan_epoch_for_test(13);
        feed_events(
            &st,
            vec![transition("s-r2abortepoch", "waiting", "processing", 0, 13)],
        )
        .await;
        assert_eq!(
            barrier_of(&st, "s-r2abortepoch").unwrap().phase,
            crate::database::dao::inject_relay_barrier::PHASE_AWAITING_TERMINAL,
            "中止后的新扫描（epoch 13 > 12）可以推进"
        );
    }

    /// **R02-轮3-C1：settle 的 `Failed` 分支把本次占位「提升为已消费」**——不删除。
    ///
    /// 断言：屏障仍在且 `committed == 1`、`dispatch_scan_epoch == 结算时刻 epoch`、
    /// `boot_id == 当前进程代际`；指向其它条目的屏障完全不变。
    #[test]
    fn r02_round3_failed_settle_promotes_own_placeholder() {
        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess("s-r3promote", SessionStatus::Waiting, 2730)]);
        let mut st_plain = state_full_plain(live, fake.clone());
        st_plain.store = store.clone();
        let st = std::sync::Arc::new(st_plain);
        let id = store.with(|c| enq(c, "s-r3promote", "失败提升目标"));
        let item = store
            .with(|c| inject_queue::get_conn(c, id))
            .expect("行必须可取");
        // 本次 claim 的占位（committed=0，claim 边界 10）
        store
            .with(|c| {
                crate::database::dao::inject_relay_barrier::claim_barrier_placeholder_conn(
                    c,
                    "s-r3promote",
                    id,
                    "claude",
                    10,
                    "boot-A",
                    4242,
                    1000,
                )
            })
            .unwrap();
        // 另一个会话的屏障（指向别的 item，已提交）不得受影响
        store
            .with(|c| {
                crate::database::dao::inject_relay_barrier::upsert_barrier_conn(
                    c,
                    "s-r3other",
                    999,
                    crate::database::dao::inject_relay_barrier::PHASE_AWAITING_TURN_START,
                    10,
                    "claude",
                    "boot-A",
                    crate::database::dao::inject_relay_barrier::COMMITTED_CONFIRMED,
                    4242,
                    1000,
                )
            })
            .unwrap();

        // 本次必须**真正认领**该行（裁定第 6 条：只有本次拥有占位才 promote）
        let token = store
            .with(|c| inject_queue::claim_dispatch_reserved_conn(c, id, 2000))
            .unwrap()
            .expect("首次认领必须成功");

        // 结算时刻的扫描纪元 = 7（与 claim 边界 10 不同，便于断言「用结算时刻」）
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        set_process_boot_for_test("boot-B");
        crate::adapter::scan_bus::set_scan_epoch_for_test(7);
        let settle_result = store.with(|c| {
            settle(
                c,
                &st,
                &item,
                false,
                FlushOutcome::Failed("模拟确认失败".to_string()),
                Some(&token),
            )
        });
        assert!(settle_result.is_err(), "Failed 结算必须上抛原因");

        let promoted = barrier_of(&st, "s-r3promote").expect("屏障必须保留（不得删除）");
        assert_eq!(
            promoted.committed,
            crate::database::dao::inject_relay_barrier::COMMITTED_CONFIRMED,
            "本次占位必须被提升为已消费（committed=1）"
        );
        assert_eq!(
            promoted.dispatch_scan_epoch, 7,
            "边界必须是结算时刻的 epoch"
        );
        assert_eq!(promoted.boot_id, "boot-B", "boot 必须刷新为当前进程代际");
        assert_eq!(
            promoted.phase,
            crate::database::dao::inject_relay_barrier::PHASE_AWAITING_TURN_START,
            "phase 仍是 awaiting_turn_start（等下一次真实起跑）"
        );
        // 其它会话的屏障一字不改
        let other = barrier_of(&st, "s-r3other").unwrap();
        assert_eq!(other.item_id, 999);
        assert_eq!(
            other.committed,
            crate::database::dao::inject_relay_barrier::COMMITTED_CONFIRMED
        );
        assert_eq!(other.dispatch_scan_epoch, 10);
    }

    /// **R02-轮3-C1b（Critical 场景）：B 的屏障被 jump C 替换 → C 注入失败 → 仅阻断
    /// abort 的 UPDATE → 冷启动 reconcile 零 D 出站。**
    ///
    /// 链路：B 已提交（屏障指向 B）→ 显式 jump C 走两阶段（预写替换屏障指向 C，
    /// committed=0）→ 正文注入失败 → guard Drop 调 abort 的 promote **写失败**（trigger）
    /// → settle 的 `Failed` 分支补 promote（此路径是唯一兜底）。
    /// 冷启动后：屏障 committed=1 指向 C（挡住 D），D 不得被派出去。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r02_round3_abort_write_failure_recovers_via_settle_and_blocks_cold_start() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        set_process_boot_for_test("boot-A");
        crate::adapter::scan_bus::set_scan_epoch_for_test(10);

        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        let b_id = store.with(|c| enq(c, "s-r3abortfail", "B 已提交"));
        let c_id = store.with(|c| enq(c, "s-r3abortfail", "C 注入会失败"));
        let d_id = store.with(|c| enq(c, "s-r3abortfail", "D 必须留队"));
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess_completed(
            "s-r3abortfail",
            SessionStatus::Idle,
            2731,
        )]);
        let mut st_plain = state_full_plain(live.clone(), fake.clone());
        st_plain.store = store.clone();
        let st = std::sync::Arc::new(st_plain);

        // B 自动派发成功（屏障 committed=1 指向 B）
        assert_eq!(flush_one_auto(&st, "s-r3abortfail"), FlushOutcome::Sent);
        assert_eq!(barrier_of(&st, "s-r3abortfail").unwrap().item_id, b_id);

        // 现在让 C 的注入失败，并阻断**屏障表 UPDATE**（abort 的 promote 会失败；
        // 预写走 INSERT 仍可通过 —— 这正是「abort 写失败」的形态）
        let failing = FakeInjector::failing("模拟 C 注入失败");
        let mut st_plain2 = state_full_plain(live.clone(), failing.clone());
        st_plain2.store = store.clone();
        let st2 = std::sync::Arc::new(st_plain2);
        store
            .with(|c| {
                c.execute_batch(
                    "CREATE TRIGGER block_barrier_update
                     BEFORE UPDATE ON inject_relay_barriers
                     BEGIN SELECT RAISE(ABORT, 'barrier update blocked'); END;",
                )
            })
            .unwrap();

        // 显式 jump C → 预写替换屏障（指向 C，committed=0）→ 注入失败 → abort 失败
        let c_item = store
            .with(|c| inject_queue::get_conn(c, c_id))
            .expect("C 行必须可取");
        let outcome = flush_given_if_visible_confirmed(st2.as_ref(), &c_item, true, false);
        let FlushOutcome::Failed(e) = outcome else {
            panic!("C 注入失败必须回 Failed，实际 {outcome:?}");
        };
        assert!(e.contains("模拟 C 注入失败"), "{e}");
        // abort 的 promote 被阻断 → 仍是 committed=0；但 settle 的 Failed 分支也走
        // promote（同样的 UPDATE）→ 同样被阻断。故此处屏障仍是 committed=0。
        let after_jump = barrier_of(&st2, "s-r3abortfail").expect("屏障指向 C");
        assert_eq!(after_jump.item_id, c_id);
        assert_eq!(
            after_jump.committed,
            crate::database::dao::inject_relay_barrier::COMMITTED_PLACEHOLDER,
            "abort 与 settle 的 promote 都被阻断 → 仍 committed=0（该行任然挡住后继）"
        );

        // 解除阻断后，冷启动：committed=0 屏障仍必须挡住 D（不被派出去）
        store
            .with(|c| c.execute_batch("DROP TRIGGER block_barrier_update;"))
            .unwrap();
        drop(st2);
        set_process_boot_for_test("boot-B");
        crate::adapter::scan_bus::set_scan_epoch_for_test(1);
        let st3 = std::sync::Arc::new(restart_like(store.clone(), live.clone(), fake.clone()));

        // 队首是 D（B 已 sent、C 已 failed 退出可见队列）
        assert_eq!(
            store
                .with(|c| inject_queue::next_pending_conn(c, "s-r3abortfail"))
                .map(|r| r.id),
            Some(d_id),
            "队首是 D"
        );
        reconcile_once(&st3);
        sweep_if_pending(&st3);
        assert_eq!(
            fake.recorded().len(),
            1,
            "冷启动后 D 不得被派出（实际 {:?}）",
            fake.recorded()
        );
        assert_eq!(
            pending_contents(&st3, "s-r3abortfail"),
            vec!["D 必须留队".to_string()],
            "D 仍留队"
        );
    }

    /// **R02-轮4-I3（重写伪故障用例）：确定性故障缝——abort 的 promote 失败、settle 补做**。
    ///
    /// 上一轮用「一次性 SQLite trigger」模拟 abort 写失败，评审证伪（trigger 的 WHEN
    /// 子句在语句编译期求值，实际没有只挡一次）。本用例改用
    /// `fail_next_promote_for_test()`（只在 promote 调用点生效、读取即清除），并断言：
    /// 1. abort 的 promote 失败后 → 屏障仍 `committed=0`（未推进）；
    /// 2. settle 之后 → `committed=1`，epoch == settle 时刻，boot == 当前代际。
    #[test]
    fn r02_round4_abort_promote_failure_is_recovered_by_settle() {
        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        let live = live_sessions(vec![sess("s-r4abort", SessionStatus::Waiting, 2740)]);
        let fake = FakeInjector::ok();
        let mut st_plain = state_full_plain(live, fake);
        st_plain.store = store.clone();
        let st = std::sync::Arc::new(st_plain);
        let id = store.with(|c| enq(c, "s-r4abort", "abort 失败补位"));
        let item = store
            .with(|c| inject_queue::get_conn(c, id))
            .expect("行必须可取");
        // 本次 claim 的占位（committed=0，claim 边界 10）
        store
            .with(|c| {
                crate::database::dao::inject_relay_barrier::claim_barrier_placeholder_conn(
                    c,
                    "s-r4abort",
                    id,
                    "claude",
                    10,
                    "boot-A",
                    4242,
                    1000,
                )
            })
            .unwrap();
        // 本次真正认领该行（promote 的所有权前提）
        let token = store
            .with(|c| inject_queue::claim_dispatch_reserved_conn(c, id, 2000))
            .unwrap()
            .expect("首次认领必须成功");

        let _scan_guard = crate::adapter::scan_bus::test_guard();
        set_process_boot_for_test("boot-B");

        // ① abort 的 promote 被故障缝挡住 → 屏障仍 committed=0
        crate::adapter::scan_bus::set_scan_epoch_for_test(11);
        fail_next_promote_for_test("s-r4abort");
        note_dispatch_aborted(&st, "s-r4abort", id);
        let after_abort = barrier_of(&st, "s-r4abort").expect("屏障保留");
        assert_eq!(
            after_abort.committed,
            crate::database::dao::inject_relay_barrier::COMMITTED_PLACEHOLDER,
            "abort 的 promote 被故障缝挡住 → 屏障必须仍是 committed=0"
        );

        // ② settle 的 promote（同一次故障已消费 → 放行）→ committed=1
        crate::adapter::scan_bus::set_scan_epoch_for_test(12);
        let settle_result = store.with(|c| {
            settle(
                c,
                &st,
                &item,
                false,
                FlushOutcome::Held("模拟保留".to_string()),
                Some(&token),
            )
        });
        assert!(settle_result.is_ok(), "Held 结算必须成功");
        let after_settle = barrier_of(&st, "s-r4abort").expect("屏障保留");
        assert_eq!(
            after_settle.committed,
            crate::database::dao::inject_relay_barrier::COMMITTED_CONFIRMED,
            "settle 必须补提升（不得留下永不可推进的 committed=0）"
        );
        assert_eq!(
            after_settle.dispatch_scan_epoch, 12,
            "补提升必须写入 settle 时刻的 epoch"
        );
        assert_eq!(after_settle.boot_id, "boot-B");
    }

    /// **R02-轮3-I2（修复轮次 4 重写）：DB 是唯一权威**——屏障边界 10、投喂
    /// epoch=11 的运行事件推进 DB，随后终态 12 派 C 恰一次（无内存 epoch 可卡）。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r02_round3_db_projection_heals_commit_epoch_race() {
        use crate::database::dao::inject_relay_barrier::{
            claim_barrier_placeholder_conn, commit_barrier_conn, PHASE_AWAITING_TURN_START,
        };
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        set_process_boot_for_test("boot-A");
        crate::adapter::scan_bus::set_scan_epoch_for_test(12);

        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        let b_id = store.with(|c| enq(c, "s-r3race", "B 已派"));
        let _c_id = store.with(|c| enq(c, "s-r3race", "C 后继"));
        // B 已经派发过（本用例只手工造屏障，故直接把 B 标 sent，让 C 成为队首）
        store
            .with(|c| c.execute("UPDATE inject_queue SET sent_at = 1 WHERE id = ?1", [b_id]))
            .unwrap();
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess_completed("s-r3race", SessionStatus::Idle, 2733)]);
        let mut st_plain = state_full_plain(live.clone(), fake.clone());
        st_plain.store = store.clone();
        let st = std::sync::Arc::new(st_plain);

        // 屏障已提交、边界 10
        store
            .with(|c| {
                // target_pid 必须等于活体会话 pid（Major 1：推进按当前快照 pid 核验）
                claim_barrier_placeholder_conn(
                    c, "s-r3race", b_id, "claude", 10, "boot-A", 2733, 1000,
                )?;
                commit_barrier_conn(c, "s-r3race", b_id, "claude", 10, "boot-A", 2733, 1100)
            })
            .unwrap();
        attach_fixture_barrier_identity(&store, "s-r3race", b_id, "claude", false);

        // 投喂 epoch=11 的运行事件：DB 推进（11 > 10）
        feed_events(
            &st,
            vec![transition("s-r3race", "idle", "processing", 0, 11)],
        )
        .await;
        assert_eq!(
            gate_phase(&st, "s-r3race").as_deref(),
            Some(crate::database::dao::inject_relay_barrier::PHASE_AWAITING_TERMINAL),
            "DB 必须推进到 awaiting_terminal"
        );

        // 终态 epoch=12 → C 恰一次
        set_status_completed(&live, "s-r3race", SessionStatus::Idle);
        crate::adapter::scan_bus::set_scan_epoch_for_test(12);
        feed_events(
            &st,
            vec![transition("s-r3race", "processing", "idle", 0, 12)],
        )
        .await;
        assert_eq!(
            fake.recorded(),
            vec![(2733u32, "C 后继".to_string())],
            "终态事件必须放行 C 恰一次"
        );
        let c_barrier = barrier_of(&st, "s-r3race").unwrap();
        assert_eq!(c_barrier.item_id, _c_id);
        assert_eq!(c_barrier.phase, PHASE_AWAITING_TURN_START);
    }

    /// **R02-轮4-I8（原评审 Important 1）：提交窗口内的运行事件不得卡死后继**。
    ///
    /// 形态：显式派发 B，`commit_barrier_conn` 成功后（边界 = boundary）投喂
    /// **epoch = boundary+1** 的 B 运行事件 → 屏障推进到 `awaiting_terminal`；随后
    /// 终态事件（epoch = boundary+2）必须让 C 派一次。**没有第二次运行事件也不得卡死**。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r02_round4_commit_window_running_event_still_relays_successor() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        set_process_boot_for_test("boot-A");
        crate::adapter::scan_bus::set_scan_epoch_for_test(10);

        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        let b_id = store.with(|c| enq(c, "s-r4win", "B 显式派发"));
        let _c_id = store.with(|c| enq(c, "s-r4win", "C 后继"));
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess_completed("s-r4win", SessionStatus::Idle, 2741)]);
        let mut st_plain = state_full_plain(live.clone(), fake.clone());
        st_plain.store = store.clone();
        let st = std::sync::Arc::new(st_plain);

        // 显式直发 B：提交边界 = 10
        assert_eq!(flush_one(&st, "s-r4win", false), FlushOutcome::Sent);
        let committed = barrier_of(&st, "s-r4win").expect("屏障必须已提交");
        assert_eq!(committed.item_id, b_id);
        assert_eq!(committed.committed, barrier::COMMITTED_CONFIRMED);
        assert_eq!(committed.dispatch_scan_epoch, 10, "边界 = 提交时刻 epoch");

        // **提交窗口后立即投喂 epoch = boundary+1 的运行事件**（只投一次，不再投）
        crate::adapter::scan_bus::set_scan_epoch_for_test(11);
        feed_events(
            &st,
            vec![transition("s-r4win", "idle", "processing", 0, 11)],
        )
        .await;
        assert_eq!(
            gate_phase(&st, "s-r4win").as_deref(),
            Some(barrier::PHASE_AWAITING_TERMINAL),
            "单次 epoch=boundary+1 的运行事件必须足以推进屏障"
        );

        // 终态 epoch=12 → C 恰一次（无第二次运行事件也不得卡死）
        set_status_completed(&live, "s-r4win", SessionStatus::Idle);
        crate::adapter::scan_bus::set_scan_epoch_for_test(12);
        feed_events(
            &st,
            vec![transition("s-r4win", "processing", "idle", 0, 12)],
        )
        .await;
        assert_eq!(
            fake.recorded(),
            vec![
                (2741u32, "B 显式派发".to_string()),
                (2741u32, "C 后继".to_string())
            ],
            "提交窗口后的单次运行事件 + 终态事件必须让 C 派一次"
        );
    }

    /// **R02-轮4-I9：Held（零正文）且 abort promote 被阻断 → settle 后 committed=1，
    /// C 后续仍可派**（不永久停滞）。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r02_round4_held_zero_text_promotes_and_relays_after_abort_failure() {
        // Task 9 B3 复审 round 2：macOS Esc 写路径默认白名单为空。本用例覆盖
        // 「Esc 已写入后失败」的占位/结算逻辑，测试内显式模拟 Task 10 已验证通过
        // （生产默认仍为保守 Held(stop_unverifiable)）。
        #[cfg(target_os = "macos")]
        set_macos_esc_verified_for_test(Some(true));
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        set_process_boot_for_test("boot-A");
        crate::adapter::scan_bus::set_scan_epoch_for_test(10);

        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        let b_id = store.with(|c| enq(c, "s-r4held", "B 运行中未确认"));
        let _c_id = store.with(|c| enq(c, "s-r4held", "C 后继"));
        // 运行中 claude + 有屏读（停止判据可用）+ 已确认打断 + Esc 写入失败 →
        // Held(esc_write_failed)，零正文。关键：这条 Held 发生在 **reserve/claim 之后**
        // （F03 硬门②③ 在 reserve 之前，本用例要覆盖「已写占位后的 Held 收口」）。
        let fake = FakeInjector::failing_key("esc");
        let live = live_sessions(vec![sess("s-r4held", SessionStatus::Processing, 2742)]);
        let mut st_plain = state_full(
            live.clone(),
            fake.clone(),
            std::sync::Arc::new(|_, _, _| true),
            std::sync::Arc::new(|_, _| Some(Vec::new())),
        );
        // 屏读可用（让「有停止判据」通过），帧内容表示回合已停
        st_plain.screen_probe = std::sync::Arc::new(|_, _| Some(vec!["  idle".to_string()]));
        st_plain.store = store.clone();
        let st = std::sync::Arc::new(st_plain);
        let b_item = store
            .with(|c| inject_queue::get_conn(c, b_id))
            .expect("B 行必须可取");

        // abort 的 promote 被故障缝挡住（模拟「abort 写失败」）
        fail_next_promote_for_test("s-r4held");
        let outcome = flush_given_if_visible_confirmed(st.as_ref(), &b_item, true, true);
        assert_eq!(
            outcome,
            FlushOutcome::Held(HELD_REASON_ESC_WRITE_FAILED.to_string()),
            "Esc 写入失败必须零正文 Held(esc_write_failed)"
        );
        assert!(fake.recorded().is_empty(), "Held 必须零正文");

        // settle（由 flush_given_if_visible_confirmed 内部完成）已补 promote
        let promoted = barrier_of(&st, "s-r4held").expect("屏障必须保留");
        assert_eq!(
            promoted.committed,
            barrier::COMMITTED_CONFIRMED,
            "Held 结算必须把本次占位提升为已消费（不永久停滞）"
        );

        // **不永久停滞的证据 1**：屏障 committed=1 后可被真实起跑事件推进到
        // awaiting_terminal（committed=0 时永远推不动，那才是永久停滞）。
        let running = snapshot_of(&live).sessions.remove(0);
        let mut observation =
            fixture_observation(&running, "fixture-turn-r4held-B", Some(b_id.to_string()));
        observation.input_writable = None;
        crate::adapter::scan_bus::set_relay_observation_for_test(observation);
        attach_fixture_barrier_identity(&store, "s-r4held", b_id, "claude", false);
        store.with(|conn| {
            conn.execute(
                "UPDATE inject_relay_barriers SET previous_turn_id = NULL WHERE session_id = 's-r4held'",
                [],
            )
        })
        .unwrap();
        crate::adapter::scan_bus::set_scan_epoch_for_test(11);
        let before_event = barrier_of(&st, "s-r4held").unwrap();
        assert_eq!(before_event.source_channel, "fixture-cli");
        assert_eq!(before_event.dispatch_action_id, b_id.to_string());
        assert_eq!(before_event.previous_turn_id, None);
        assert_eq!(before_event.target_turn_id, None);
        assert_eq!(before_event.dispatch_scan_epoch, 10);
        assert!(!event_is_after_dispatch(&st, "s-r4held", "codex", 11));
        assert!(event_is_after_dispatch(&st, "s-r4held", "claude", 11));
        let observation =
            crate::adapter::scan_bus::relay_observation_for_test("s-r4held", "claude")
                .expect("B 的同源观察");
        assert_eq!(observation.origin_action_id, Some(b_id.to_string()));
        feed_events(
            &st,
            vec![transition("s-r4held", "idle", "processing", 0, 11)],
        )
        .await;
        assert_eq!(
            gate_phase(&st, "s-r4held").as_deref(),
            Some(barrier::PHASE_AWAITING_TERMINAL),
            "Held 后屏障仍可被真实起跑事件推进（不再永久停在 committed=0）"
        );

        // **证据 2**：B 行被 settle 落成 held（F03 纪律：held 行阻塞自动接力、不得跳过）
        // ——用户显式撤回 B 后，行与屏障同事务删除，C 才能被派出。
        assert!(store
            .with(|c| barrier::retract_with_barrier_conn(c, "s-r4held", b_id))
            .unwrap());
        clear_forced_held_item(&st, b_id);
        set_status_completed(&live, "s-r4held", SessionStatus::Idle);
        crate::adapter::scan_bus::set_scan_epoch_for_test(12);
        assert_eq!(
            flush_one_auto(&st, "s-r4held"),
            FlushOutcome::Sent,
            "撤回被 Held 的 B 后，C 必须能被派发（无永久停滞）"
        );
        assert_eq!(
            fake.recorded(),
            vec![(2742u32, "C 后继".to_string())],
            "Held 收口 + 显式撤回后 C 恰派一次"
        );
    }

    /// **R02-轮5-1（Important 1）：提交写库前到达的起跑证据必须保留**。
    ///
    /// 交错（用 `set_before_commit_barrier_hook_for_test`）：
    /// 1. 派发 B，提交边界采样到 epoch 10；
    /// 2. **写库之前**投喂 epoch 11 的运行事件（正文写入期间新扫描已看到起跑）→ 该证据
    ///    只能记进 `pending_turn_epoch`（此时 `committed=0`，不能推进 phase）；
    /// 3. 提交写库 → 因 `pending(11) > commit(10)` → 初始 phase 直接
    ///    `awaiting_terminal`；
    /// 4. epoch 12 终态 → C 派一次（不得卡死）。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r02_round5_pending_turn_evidence_survives_commit_window() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        set_process_boot_for_test("boot-A");
        crate::adapter::scan_bus::set_scan_epoch_for_test(10);

        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        let b_id = store.with(|c| enq(c, "s-r5pending", "B 正文写入中"));
        let _c_id = store.with(|c| enq(c, "s-r5pending", "C 后继"));
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess_completed(
            "s-r5pending",
            SessionStatus::Idle,
            2750,
        )]);
        let mut st_plain = state_full_plain(live.clone(), fake.clone());
        st_plain.store = store.clone();
        let st = std::sync::Arc::new(st_plain);

        // 提交写库**之前**：模拟「正文写入期间扫描看到该条回合起跑」——直接调事件
        // 消费路径的同一 DAO（hook 是同步闭包，不能 await 整个 batch）。
        let hook_st = st.clone();
        let hook_live = live.clone();
        set_before_commit_barrier_hook_for_test(Box::new(move || {
            crate::adapter::scan_bus::set_scan_epoch_for_test(11);
            set_status(&hook_live, "s-r5pending", SessionStatus::Processing);
            let running = snapshot_of(&hook_live).sessions.remove(0);
            let observation =
                fixture_observation(&running, "fixture-turn-r5pending-B", Some(b_id.to_string()));
            crate::adapter::scan_bus::set_relay_observation_for_test(observation.clone());
            let now = barrier_now_ms();
            let boot = process_boot_id();
            let advanced = hook_st.store.with(|c| {
                barrier::bind_relay_turn_conn(
                    c,
                    "s-r5pending",
                    "claude",
                    &observation.turn_id,
                    &observation.channel,
                    observation.origin_action_id.as_deref().unwrap_or(""),
                    11,
                    &boot,
                    2750,
                    now,
                )
            });
            assert!(
                matches!(advanced, Ok(true)),
                "提交前的起跑证据必须被记入 pending_turn_epoch（实际 {advanced:?}）"
            );
            // 该证据不得推进 phase（committed 仍是 0）
            let inflight = hook_st
                .store
                .with(|c| barrier::try_get_barrier_conn(c, "s-r5pending").unwrap())
                .expect("屏障仍在");
            assert_eq!(inflight.pending_turn_epoch, Some(11));
            assert_eq!(inflight.phase, barrier::PHASE_AWAITING_TURN_START);
            assert_eq!(inflight.committed, barrier::COMMITTED_PLACEHOLDER);
        }));

        // 显式派发 B：采样 epoch 10 → 钩子投喂 event 11 → 写提交
        assert_eq!(flush_one(&st, "s-r5pending", false), FlushOutcome::Sent);
        assert_eq!(fake.recorded(), vec![(2750u32, "B 正文写入中".to_string())]);
        let committed = barrier_of(&st, "s-r5pending").expect("屏障必须已提交");
        assert_eq!(committed.item_id, b_id);
        assert_eq!(committed.committed, barrier::COMMITTED_CONFIRMED);
        assert_eq!(committed.dispatch_scan_epoch, 10, "边界仍是提交采样值");
        assert_eq!(
            committed.phase,
            barrier::PHASE_AWAITING_TERMINAL,
            "提交前到达的起跑证据（11 > 10）必须让初始 phase 直接是 awaiting_terminal"
        );
        assert_eq!(
            committed.pending_turn_epoch, None,
            "提交消费证据后必须清空 pending_turn_epoch"
        );

        // epoch 12 终态 → C 派一次（不卡死）
        set_status_completed(&live, "s-r5pending", SessionStatus::Idle);
        crate::adapter::scan_bus::set_scan_epoch_for_test(12);
        feed_events(
            &st,
            vec![transition("s-r5pending", "processing", "idle", 0, 12)],
        )
        .await;
        assert_eq!(
            fake.recorded(),
            vec![
                (2750u32, "B 正文写入中".to_string()),
                (2750u32, "C 后继".to_string())
            ],
            "证据保留后终态事件必须让 C 派一次"
        );
    }

    /// **R02-轮5-2（Important 2）：CAS 输家前后屏障行完全不变**。
    ///
    /// 形态：会话已有提交过的屏障（指向 B）。C 行被另一写者占位（`dispatch_reserved_at`
    /// 非空）→ 本次 `reserve_dispatch_item` 返回 None（CAS 输家）→ 必须零出站、
    /// **不预写屏障**（屏障必须仍指向 B、仍是 committed=1、相位未变）。
    #[test]
    fn r02_round5_cas_loser_leaves_barrier_untouched() {
        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess("s-r5cas", SessionStatus::Waiting, 2751)]);
        let mut st_plain = state_full_plain(live, fake.clone());
        st_plain.store = store.clone();
        let st = std::sync::Arc::new(st_plain);
        let b_id = store.with(|c| enq(c, "s-r5cas", "B 已派"));
        let c_id = store.with(|c| enq(c, "s-r5cas", "C 已被他人占位"));
        // B 已 sent（退出 pending），C 被另一写者占位
        store
            .with(|c| c.execute("UPDATE inject_queue SET sent_at = 1 WHERE id = ?1", [b_id]))
            .unwrap();
        assert!(store
            .with(|c| inject_queue::claim_dispatch_reserved_conn(c, c_id, 2000))
            .unwrap()
            .is_some());
        // 已有提交过的屏障（指向 B，awaiting_terminal）
        store
            .with(|c| {
                barrier::claim_barrier_placeholder_conn(
                    c, "s-r5cas", b_id, "claude", 10, "boot-A", 4242, 1000,
                )?;
                barrier::commit_barrier_conn(c, "s-r5cas", b_id, "claude", 10, "boot-A", 4242, 1100)
            })
            .unwrap();
        store
            .with(|c| {
                c.execute(
                    "UPDATE inject_relay_barriers SET phase = ?1 WHERE session_id = 's-r5cas'",
                    [barrier::PHASE_AWAITING_TERMINAL],
                )
            })
            .unwrap();
        let before = barrier_of(&st, "s-r5cas").expect("屏障存在");

        // 自动路径：队首 C 已被占位 → next_pending_conn 直接 None（更早返回）；
        // 显式路径：jump C 会走 flush_given → reserve CAS 输家。
        let c_item = store
            .with(|c| inject_queue::get_conn(c, c_id))
            .expect("C 行可取");
        assert_eq!(
            flush_given_if_visible_confirmed(st.as_ref(), &c_item, true, false),
            FlushOutcome::Held(RESERVED_REASON_DISPATCH_RESERVED.to_string()),
            "CAS 输家必须让位（零正文）"
        );
        assert!(fake.recorded().is_empty(), "零出站");
        let after = barrier_of(&st, "s-r5cas").expect("屏障必须仍在");
        assert_eq!(after, before, "CAS 输家前后屏障行必须完全一致");
        assert_eq!(after.item_id, b_id, "屏障仍指向 B（未被 C 覆盖）");
        assert_eq!(after.phase, barrier::PHASE_AWAITING_TERMINAL);
        assert_eq!(after.committed, barrier::COMMITTED_CONFIRMED);
    }

    /// **R02-轮5-3（Important 2）：jump 非队首 + 未确认打断 Held；abort promote 被阻断
    /// → settle 后 committed=1（可推进），不永久停滞**。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r02_round5_held_non_head_promotes_even_when_abort_write_fails() {
        // Task 9 B3 复审 round 2：同 round4——测试内模拟 Task 10 白名单已验证，
        // 保留「Esc 写入失败后仍提交/结算」的既有覆盖；生产默认白名单为空。
        #[cfg(target_os = "macos")]
        set_macos_esc_verified_for_test(Some(true));
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        set_process_boot_for_test("boot-A");
        crate::adapter::scan_bus::set_scan_epoch_for_test(10);

        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        let b_id = store.with(|c| enq(c, "s-r5nonhead", "B 非队首被 jump"));
        let _c_id = store.with(|c| enq(c, "s-r5nonhead", "C 队首"));
        // 运行中 claude + 有屏读 + 已确认打断 + Esc 写入失败 → Held(esc_write_failed)，
        // 零正文。选这条而非 interrupt_not_confirmed：后者在 reservation **之前**早退，
        // 不会建立屏障（本用例要覆盖「已写占位后的 Held」）。
        let fake = FakeInjector::failing_key("esc");
        let live = live_sessions(vec![sess("s-r5nonhead", SessionStatus::Processing, 2752)]);
        let mut st_plain = state_full(
            live.clone(),
            fake.clone(),
            std::sync::Arc::new(|_, _, _| true),
            std::sync::Arc::new(|_, _| Some(Vec::new())),
        );
        st_plain.screen_probe = std::sync::Arc::new(|_, _| Some(vec!["  idle".to_string()]));
        st_plain.store = store.clone();
        let st = std::sync::Arc::new(st_plain);
        let b_item = store
            .with(|c| inject_queue::get_conn(c, b_id))
            .expect("B 行可取");

        // abort 的 promote 被（按会话绑定的）故障缝挡住
        fail_next_promote_for_test("s-r5nonhead");
        let outcome = flush_given_if_visible_confirmed(st.as_ref(), &b_item, true, true);
        assert_eq!(
            outcome,
            FlushOutcome::Held(HELD_REASON_ESC_WRITE_FAILED.to_string()),
            "Esc 写入失败必须零正文 Held"
        );
        assert!(fake.recorded().is_empty(), "零正文");

        // settle 的 Held 分支补 promote（不要求 token）→ committed=1，可被推进
        let promoted = barrier_of(&st, "s-r5nonhead").expect("屏障必须保留");
        assert_eq!(promoted.item_id, b_id, "屏障指向本次条目 B");
        assert_eq!(
            promoted.committed,
            barrier::COMMITTED_CONFIRMED,
            "settle 必须补提升（不永久停滞）"
        );
        // 真实起跑事件可推进
        let running = snapshot_of(&live).sessions.remove(0);
        let mut observation =
            fixture_observation(&running, "fixture-turn-r5nonhead-B", Some(b_id.to_string()));
        observation.input_writable = None;
        crate::adapter::scan_bus::set_relay_observation_for_test(observation);
        attach_fixture_barrier_identity(&store, "s-r5nonhead", b_id, "claude", false);
        store.with(|conn| {
            conn.execute(
                "UPDATE inject_relay_barriers SET previous_turn_id = NULL WHERE session_id = 's-r5nonhead'",
                [],
            )
        })
        .unwrap();
        crate::adapter::scan_bus::set_scan_epoch_for_test(11);
        feed_events(
            &st,
            vec![transition("s-r5nonhead", "waiting", "processing", 0, 11)],
        )
        .await;
        assert_eq!(
            gate_phase(&st, "s-r5nonhead").as_deref(),
            Some(barrier::PHASE_AWAITING_TERMINAL),
            "补提升后屏障可被真实起跑事件推进"
        );
    }

    /// **R02-轮5-4（Minor）：有屏障（含异代）时 `event_scan_epoch == 0` 一律 false**。
    #[test]
    fn r02_round5_zero_epoch_rejected_even_across_boot() {
        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess("s-r5zero", SessionStatus::Waiting, 2753)]);
        let mut st_plain = state_full_plain(live, fake);
        st_plain.store = store.clone();
        let st = std::sync::Arc::new(st_plain);
        // 异代屏障（boot-A），当前 boot 是别代
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        set_process_boot_for_test("boot-B");
        store
            .with(|c| {
                barrier::upsert_barrier_conn(
                    c,
                    "s-r5zero",
                    1,
                    barrier::PHASE_AWAITING_TERMINAL,
                    10,
                    "claude",
                    "boot-A",
                    barrier::COMMITTED_CONFIRMED,
                    4242,
                    1000,
                )
            })
            .unwrap();
        assert!(
            !event_is_after_dispatch(&st, "s-r5zero", "claude", 0),
            "异代屏障下 epoch 0 也必须拒绝（0 = 无纪元证据）"
        );
        assert!(
            event_is_after_dispatch(&st, "s-r5zero", "claude", 1),
            "异代下非零纪元仍可放行（任意扫描都晚于旧进程）"
        );
    }

    #[test]
    fn ordinary_text_and_jump_keep_uncertain_write_reserved() {
        // 只实现旧接口，验证 trait 缺少零写证据时的保守默认值也能穿透派发与结算。
        struct UncertainInjector(std::sync::atomic::AtomicUsize);
        impl Injector for UncertainInjector {
            fn locate_and_inject(&self, _pid: u32, _text: &str) -> Result<(), String> {
                self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Err("提交后失去响应".into())
            }
            fn locate_and_send_key_inner(&self, _pid: u32, _key: &str) -> Result<(), String> {
                panic!("不确定后禁止再发按键")
            }
        }
        for jump in [false, true] {
            let sid = if jump {
                "uncertain-jump"
            } else {
                "uncertain-ordinary"
            };
            let injector =
                std::sync::Arc::new(UncertainInjector(std::sync::atomic::AtomicUsize::new(0)));
            let st = state_with(
                vec![sess_kimi(sid, SessionStatus::Idle, 2724)],
                injector.clone(),
            );
            let id = st.store.with(|c| {
                let id = inject_queue::enqueue_conn(c, sid, "kimi", "dev", "test", "正文", 1);
                inject_queue::enqueue_conn(c, sid, "kimi", "dev", "test", "后继", 2);
                id
            });
            assert_eq!(
                flush_one(&st, sid, jump),
                FlushOutcome::HeldReserved("delivery_uncertain".into())
            );
            let row = st.store.with(|c| inject_queue::get_conn(c, id)).unwrap();
            assert_eq!(row.recovery_reason.as_deref(), Some("delivery_uncertain"));
            assert!(row.dispatch_reserved_at.is_some() && row.dispatch_token.is_some());
            assert!(row.failed_reason.is_none() && row.sent_at.is_none());
            assert_eq!(flush_one(&st, sid, false), FlushOutcome::Deferred);
            assert_eq!(injector.0.load(std::sync::atomic::Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn uncertain_delivery_keeps_recovery_record_and_blocks_resend() {
        let store = crate::remote::pairing::DeviceStore::memory();
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess("uncertain-send", SessionStatus::Waiting, 2724)]);
        let mut st_plain = state_full_plain(live, fake);
        st_plain.store = store.clone();
        let st = std::sync::Arc::new(st_plain);
        let id = store.with(|c| enq(c, "uncertain-send", "hello"));
        let item = store.with(|c| inject_queue::get_conn(c, id)).unwrap();
        let (outcome, uncertain) =
            text_inject_failure_outcome(super::super::engine::InjectFailure {
                message: "partial".into(),
                fact: super::super::engine::InjectWriteFact::MayHaveWritten,
            });
        assert!(uncertain);
        let (zero, uncertain) = text_inject_failure_outcome(super::super::engine::InjectFailure {
            message: "zero".into(),
            fact: super::super::engine::InjectWriteFact::NotWritten,
        });
        assert!(!uncertain);
        assert_eq!(zero, FlushOutcome::Failed("zero".into()));
        assert!(store
            .with(|c| settle(c, &st, &item, false, outcome, None))
            .is_err());
        let stored = store.with(|c| inject_queue::get_conn(c, id)).unwrap();
        assert_eq!(
            stored.recovery_reason.as_deref(),
            Some("delivery_uncertain")
        );
        assert!(is_forced_held_item(&st, id));
    }

    /// **R02-轮2-I3b：`HeldReserved` 的提交失败路径不得删除屏障**（保持挡后继语义）。
    #[test]
    fn r02_round2_held_reserved_keeps_placeholder_barrier() {
        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess("s-r2keepbar", SessionStatus::Waiting, 2724)]);
        let mut st_plain = state_full_plain(live, fake.clone());
        st_plain.store = store.clone();
        let st = std::sync::Arc::new(st_plain);
        let id = store.with(|c| enq(c, "s-r2keepbar", "提交失败保留"));
        let item = store
            .with(|c| inject_queue::get_conn(c, id))
            .expect("行必须可取");
        store
            .with(|c| {
                crate::database::dao::inject_relay_barrier::claim_barrier_placeholder_conn(
                    c,
                    "s-r2keepbar",
                    id,
                    "claude",
                    10,
                    "boot-A",
                    4242,
                    1000,
                )
            })
            .unwrap();

        let settle_result = store.with(|c| {
            settle(
                c,
                &st,
                &item,
                false,
                FlushOutcome::HeldReserved(HELD_REASON_BARRIER_PERSIST_FAILED.to_string()),
                None,
            )
        });
        assert!(settle_result.is_err());
        assert!(
            barrier_of(&st, "s-r2keepbar").is_some(),
            "HeldReserved 的屏障必须保留（重启后仍是它挡住后继）"
        );
    }

    /// **R02-轮2-I4a：`awaiting_terminal` 放行要求 committed==1**。
    #[test]
    fn r02_round2_claim_rejects_uncommitted_awaiting_terminal() {
        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess("s-r2uncommitted", SessionStatus::Idle, 2725)]);
        let mut st_plain = state_full_plain(live, fake.clone());
        st_plain.store = store.clone();
        let st = std::sync::Arc::new(st_plain);
        let _b = store.with(|c| enq(c, "s-r2uncommitted", "B 已派"));
        let _c = store.with(|c| enq(c, "s-r2uncommitted", "C 后继"));
        // 手工造「awaiting_terminal 但 committed=0」的屏障
        store
            .with(|c| {
                crate::database::dao::inject_relay_barrier::upsert_barrier_conn(
                    c,
                    "s-r2uncommitted",
                    1,
                    crate::database::dao::inject_relay_barrier::PHASE_AWAITING_TERMINAL,
                    10,
                    "claude",
                    "boot-A",
                    crate::database::dao::inject_relay_barrier::COMMITTED_PLACEHOLDER,
                    4242,
                    1000,
                )
            })
            .unwrap();

        assert_eq!(
            flush_one_auto(&st, "s-r2uncommitted"),
            FlushOutcome::Deferred,
            "committed=0 的 awaiting_terminal 不得放行后继"
        );
        assert!(fake.recorded().is_empty(), "零出站");
    }

    /// **R02-轮2-I4b：屏障归属工具的条目才可放行**——屏障写 `claude`，本次条目是
    /// `codex`（同会话不同工具）→ 拒绝。
    #[test]
    fn r02_round2_claim_rejects_other_tool_barrier() {
        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        let fake = FakeInjector::ok();
        let mut s = sess("s-r2toolmix", SessionStatus::Idle, 2726);
        s.agent_type = AgentType::Codex;
        let live = live_sessions(vec![s]);
        let mut st_plain = state_full_plain(live, fake.clone());
        st_plain.store = store.clone();
        let st = std::sync::Arc::new(st_plain);
        store.with(|c| {
            inject_queue::enqueue_conn(c, "s-r2toolmix", "claude", "d", "dev", "B 旧条", 1000)
        });
        store.with(|c| {
            inject_queue::enqueue_conn(c, "s-r2toolmix", "codex", "d", "dev", "C codex", 1000)
        });
        // 屏障属于 claude 的条目
        store
            .with(|c| {
                crate::database::dao::inject_relay_barrier::upsert_barrier_conn(
                    c,
                    "s-r2toolmix",
                    1,
                    crate::database::dao::inject_relay_barrier::PHASE_AWAITING_TERMINAL,
                    10,
                    "claude",
                    "boot-A",
                    crate::database::dao::inject_relay_barrier::COMMITTED_CONFIRMED,
                    4242,
                    1000,
                )
            })
            .unwrap();
        // 队首是 codex 条目（claude 那条被屏障尺寸影响不影响队首语义：这里手工入队的
        // 两条都是 pending，队首是 claude 的 B；flush_one_auto 会领 B，但 B 的
        // agent_type=claude 与屏障一致 → 会放行。故直接验证 claim 层：改用 codex 队首。
        // 为简洁改为断言「屏障 agent_type 与本次条目不一致时拒绝」——把 B 标 sent。
        store
            .with(|c| c.execute("UPDATE inject_queue SET sent_at = 1 WHERE id = 1", []))
            .unwrap();
        note_dispatch_started_barrier_for_test(&st, "s-r2toolmix", 2, "claude");
        assert_eq!(
            flush_one_auto(&st, "s-r2toolmix"),
            FlushOutcome::Deferred,
            "屏障（claude）与本次条目（codex）工具不一致时不得放行"
        );
        assert!(fake.recorded().is_empty(), "零出站");
    }

    /// 测试辅助：直接写一条「已提交 + awaiting_terminal」的屏障（绕过 FIFO 语义的
    /// 手工装配），用于归属校验用例。
    fn note_dispatch_started_barrier_for_test(
        st: &crate::remote::server::RemoteState,
        sid: &str,
        item_id: i64,
        tool: &str,
    ) {
        st.store.with(|c| {
            crate::database::dao::inject_relay_barrier::upsert_barrier_conn(
                c,
                sid,
                item_id,
                crate::database::dao::inject_relay_barrier::PHASE_AWAITING_TERMINAL,
                10,
                tool,
                "boot-A",
                crate::database::dao::inject_relay_barrier::COMMITTED_CONFIRMED,
                4242,
                1000,
            )
            .unwrap()
        });
    }

    /// **R02-轮2-I4c：`event_scan_epoch == 0` 不得推进屏障**（0 = 无纪元证据）。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r02_round2_zero_epoch_cannot_advance_barrier() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        set_process_boot_for_test("boot-A");
        crate::adapter::scan_bus::set_scan_epoch_for_test(10);
        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        store.with(|c| enq(c, "s-r2zero", "B 已派"));
        store.with(|c| enq(c, "s-r2zero", "C 后继"));
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess_completed("s-r2zero", SessionStatus::Idle, 2727)]);
        let mut st_plain = state_full_plain(live, fake.clone());
        st_plain.store = store.clone();
        let st = std::sync::Arc::new(st_plain);
        assert_eq!(flush_one_auto(&st, "s-r2zero"), FlushOutcome::Sent);
        // epoch 0 运行事件
        feed_events(
            &st,
            vec![transition("s-r2zero", "idle", "processing", 0, 0)],
        )
        .await;
        assert_eq!(
            barrier_of(&st, "s-r2zero").unwrap().phase,
            crate::database::dao::inject_relay_barrier::PHASE_AWAITING_TURN_START,
            "epoch 0 不得推进屏障"
        );
        assert_eq!(fake.recorded().len(), 1, "不得派 C");
    }

    // ==== R03-4（Major A）：运行事件 pid 必须来自事件自身 =====
    //
    // 缺陷形态（轮 3）：`note_turn_running_event` 在**消费时**另取一份动作路径快照的
    // pid。事件产生与消费之间宿主改绑（会话 id 不变、进程换了）时，旧事件会借当前
    // pid 推进屏障 → 旧进程的回合证据为新进程的接力背书。
    // 修法：`TransitionEvent.source_pid` 在 diff 时从**同一份快照**填入，消费只接受
    // `source_pid != 0 && == barrier.target_pid`；不满足一律不推进（停用面，不猜）。

    /// 构造「B 已派发 + 屏障 awaiting_turn_start」的夹具（Major A 三条用例共用）。
    ///
    /// 屏障绑定 `barrier_pid`，活体快照用 `snapshot_pid`（两者不同 = 宿主改绑场景）。
    fn seed_awaiting_turn_start(
        sid: &str,
        barrier_pid: u32,
        snapshot_pid: u32,
    ) -> (std::sync::Arc<crate::remote::server::RemoteState>, i64, i64) {
        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        let (b_id, c_id) = store.with(|c| (enq(c, sid, "B 已派"), enq(c, sid, "C 后继")));
        // B 已派发（本夹具只手工造屏障）：标 sent 让 C 成为队首
        store
            .with(|c| c.execute("UPDATE inject_queue SET sent_at = 1 WHERE id = ?1", [b_id]))
            .unwrap();
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess_completed(sid, SessionStatus::Idle, snapshot_pid)]);
        let mut st_plain = state_full_plain(live, fake);
        st_plain.store = store.clone();
        let st = std::sync::Arc::new(st_plain);
        // 屏障：B 已提交，等待其回合起跑（phase = awaiting_turn_start）
        store
            .with(|c| {
                barrier::claim_barrier_placeholder_conn(
                    c,
                    sid,
                    b_id,
                    "claude",
                    10,
                    "boot-A",
                    barrier_pid as i64,
                    1000,
                )?;
                barrier::commit_barrier_conn(
                    c,
                    sid,
                    b_id,
                    "claude",
                    10,
                    "boot-A",
                    barrier_pid as i64,
                    1100,
                )
            })
            .unwrap();
        attach_fixture_barrier_identity(&store, sid, b_id, "claude", false);
        (st, b_id, c_id)
    }

    /// **Major A ①**：事件 pid 与屏障 `target_pid` 不一致 → **不推进**。
    ///
    /// 夹具刻意让「当前快照 pid == 屏障 pid」（旧实现的 pid 来源会命中），而事件自身
    /// 声称来自另一个进程（8802）——这正是旧实现的缺陷窗口：它忽略事件 pid、只看
    /// 当前快照，于是**旧事件借当前 pid 推进屏障**。新实现拒绝。
    ///
    /// 断言 phase 与 `pending_turn_epoch` 都不变（不是只看 phase——占位记录也算推进）。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r03r4_running_event_pid_mismatch_does_not_advance_barrier() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        set_process_boot_for_test("boot-A");
        crate::adapter::scan_bus::set_scan_epoch_for_test(12);
        let sid = "s-r03r4-pidmismatch";
        let (st, _b_id, _c_id) = seed_awaiting_turn_start(sid, 8801, 8801);
        let before = barrier_of(&st, sid).expect("前置屏障必须存在");
        assert_eq!(
            before.phase,
            barrier::PHASE_AWAITING_TURN_START,
            "前置：等待 B 的回合起跑"
        );

        // 事件声称 pid=8802（另一个进程），屏障与当前快照都是 8801 → 不得推进
        let mut ev = transition(sid, "idle", "processing", 0, 12);
        ev.source_pid = 8802;
        feed_events_verbatim(&st, vec![ev]).await;

        let after = barrier_of(&st, sid).expect("屏障必须仍在");
        assert_eq!(
            after.phase, before.phase,
            "pid 不一致的事件不得推进 phase（仍是 awaiting_turn_start）"
        );
        assert_eq!(
            after.pending_turn_epoch, before.pending_turn_epoch,
            "pid 不一致的事件不得写 pending_turn_epoch"
        );
        assert_eq!(
            after.updated_at, before.updated_at,
            "pid 不一致的事件不得改写屏障行（updated_at 不变）"
        );
    }

    /// **Major A ②**：事件**不带 pid**（`source_pid == 0`）→ **不推进**。
    ///
    /// 这是停用面：手工构造 / 旧 wire 回放 / 会话当时无 pid 的事件没有身份，
    /// 不得用于推进屏障（宁可自动接力停用）。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r03r4_running_event_without_pid_does_not_advance() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        set_process_boot_for_test("boot-A");
        crate::adapter::scan_bus::set_scan_epoch_for_test(12);
        let sid = "s-r03r4-nopid";
        let (st, _b_id, _c_id) = seed_awaiting_turn_start(sid, 8811, 8811);
        let before = barrier_of(&st, sid).expect("前置屏障必须存在");

        // 刻意不回填：source_pid = 0
        let ev = transition(sid, "idle", "processing", 0, 12);
        assert_eq!(ev.source_pid, 0, "前置：夹具事件无 pid");
        feed_events_verbatim(&st, vec![ev]).await;

        let after = barrier_of(&st, sid).expect("屏障必须仍在");
        assert_eq!(
            after.phase, before.phase,
            "无 pid 的运行事件不得推进（不可核验 → 停用）"
        );
        assert_eq!(
            after.pending_turn_epoch, before.pending_turn_epoch,
            "无 pid 的运行事件不得写 pending_turn_epoch"
        );
        assert_eq!(after.updated_at, before.updated_at, "屏障行不得被改写");
    }

    /// **Major A ③（正例）**：事件 pid 与屏障 `target_pid` 一致 → **推进**。
    ///
    /// 防「整体停摆」的假绿：证明上面的拒绝不是把机制关死。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r03r4_running_event_matching_pid_advances() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        set_process_boot_for_test("boot-A");
        crate::adapter::scan_bus::set_scan_epoch_for_test(12);
        let sid = "s-r03r4-pidmatch";
        let (st, b_id, _c_id) = seed_awaiting_turn_start(sid, 8821, 8821);
        let mut running = st.fresh_session_source().sessions.remove(0);
        running.status = SessionStatus::Processing;
        running.turn_termination = crate::session::TurnTermination::Unknown;
        let mut observation =
            fixture_observation(&running, "fixture-turn-r03r4-B", Some(b_id.to_string()));
        observation.input_writable = None;
        crate::adapter::scan_bus::set_relay_observation_for_test(observation);

        let mut ev = transition(sid, "idle", "processing", 0, 12);
        ev.source_pid = 8821;
        feed_events_verbatim(&st, vec![ev]).await;

        let after = barrier_of(&st, sid).expect("屏障必须仍在");
        assert_eq!(
            after.phase,
            barrier::PHASE_AWAITING_TERMINAL,
            "pid 一致（同一份快照）的运行事件必须能推进屏障"
        );
    }

    // ==== R03（2026-11-27）：Waiting 不能充当自然终态 ====
    //
    // 语义变更：D24 之前把「可输入态」整体当作自然终态（`Waiting` 也在内），
    // 只在屏读**确认**对话框在场时才拦。R03 收紧为：自动接力只接受能证明
    // 「同一回合自然结束且可接普通消息」的证据——`Idle`/`Finished` 且对话框不在
    // 场。`Waiting` 一律不是自然终态：无完成态证据 = 不猜（`Undeterminable`）。
    //
    // 已知边界（如实申报，见 task-3 报告）：若某工具的解析器从不产出
    // `Idle`/`Finished`，其自动接力即停用（这是期望行为，不是缺陷）。

    /// **R03 纯判据矩阵**：状态 × 对话框在场三态 → 终态种类。
    #[test]
    fn waiting_is_not_natural_terminal() {
        use crate::session::model::SessionStatus::*;
        // ① Waiting 一律不是自然终态：有无对话框证据都不得 `NaturalComplete`
        assert_eq!(
            natural_terminal_evidence(&Waiting, None, crate::session::TurnTermination::Unknown),
            NaturalTerminal::Undeterminable,
            "Waiting + 屏读不可用 → 无法证明自然结束"
        );
        assert_eq!(
            natural_terminal_evidence(
                &Waiting,
                Some(false),
                crate::session::TurnTermination::Unknown
            ),
            NaturalTerminal::Undeterminable,
            "Waiting + 确认无对话框 → 仍无法证明是自然结束（可能是主动停止/失败/取消）"
        );
        assert_eq!(
            natural_terminal_evidence(
                &Waiting,
                Some(true),
                crate::session::TurnTermination::Unknown
            ),
            NaturalTerminal::WaitingForUser,
            "Waiting + 编号选项对话框在场 → 等用户裁决（审批/答题/计划批准）"
        );
        // ② 明确完成态也必须屏读成功；`None` 是未知，不是“无对话框”。
        for status in [Idle, Finished] {
            assert_eq!(
                natural_terminal_evidence(
                    &status,
                    None,
                    crate::session::TurnTermination::Completed
                ),
                NaturalTerminal::Undeterminable,
                "{status:?} + 读屏失败 → 不得放行"
            );
            assert_eq!(
                natural_terminal_evidence(
                    &status,
                    Some(false),
                    crate::session::TurnTermination::Completed
                ),
                NaturalTerminal::NaturalComplete
            );
            assert_eq!(
                natural_terminal_evidence(
                    &status,
                    Some(true),
                    crate::session::TurnTermination::Completed
                ),
                NaturalTerminal::WaitingForUser,
                "{status:?} 但对话框在场 → 仍不得自动接力"
            );
        }
        // ③ 运行中三态恒不可判定（对话框在场也不能解锁）
        for status in [Processing, Thinking, Compacting] {
            for dialog in [None, Some(false), Some(true)] {
                assert_eq!(
                    natural_terminal_evidence(
                        &status,
                        dialog,
                        crate::session::TurnTermination::Unknown
                    ),
                    NaturalTerminal::Undeterminable,
                    "{status:?}/{dialog:?}"
                );
            }
        }
        // ④ 放行面只有一个变体；原因串稳定（日志/回执消费）
        assert!(NaturalTerminal::NaturalComplete.allows_auto_relay());
        assert!(!NaturalTerminal::WaitingForUser.allows_auto_relay());
        assert!(!NaturalTerminal::Undeterminable.allows_auto_relay());
        assert_eq!(
            NaturalTerminal::NaturalComplete.reason(),
            "natural_complete"
        );
        assert_eq!(NaturalTerminal::WaitingForUser.reason(), "waiting_for_user");
        assert_eq!(NaturalTerminal::Undeterminable.reason(), "undeterminable");
    }

    /// **R03 主验收：A 的自然终态是 Waiting → 一切自动路径零出站、C 留队**。
    ///
    /// 覆盖四条唤醒路径（直接入口 / 60s 扫表 / 启动对账 / 重复跃迁事件）与
    /// 「屏读不可用」这一最常见平台形态（`dialog_probe` 缺省恒 `None`）。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r03_waiting_terminal_dispatches_nothing() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        crate::adapter::scan_bus::set_scan_epoch_for_test(3);
        let now = chrono::Utc::now().timestamp_millis();
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess("s-r03wait", SessionStatus::Waiting, 3101)]);
        let st = std::sync::Arc::new(state_full_unavailable(live.clone(), fake.clone()));
        st.store.with(|c| {
            enq(c, "s-r03wait", "B 首条");
            enq(c, "s-r03wait", "C 后继");
        });

        // 四条自动唤醒路径：全部零出站
        assert_eq!(
            flush_one_auto(&st, "s-r03wait"),
            FlushOutcome::Deferred,
            "Waiting 不是自然终态 → 不派"
        );
        sweep_if_pending(&st);
        reconcile_once(&st);
        feed_events(
            &st,
            vec![
                transition("s-r03wait", "waiting", "waiting", now, 4),
                transition("s-r03wait", "processing", "waiting", now, 5),
            ],
        )
        .await;
        assert!(
            fake.recorded().is_empty(),
            "Waiting 终态必须零正文（实际 {:?}）",
            fake.recorded()
        );
        assert_eq!(
            pending_contents(&st, "s-r03wait"),
            vec!["B 首条".to_string(), "C 后继".to_string()],
            "队首与后继都必须仍在 pending（不消费）"
        );
        assert_eq!(audit_count(&st), 0, "零出站 = 零审计");
        assert!(
            gate_state(&st, "s-r03wait").is_none(),
            "压根没派发 → 不得留下任何屏障行"
        );
    }

    /// **R03：Idle 自然终态派队首一条；重复 Idle 事件不得派后继（R02 屏障）**。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r03_idle_terminal_dispatches_head_once() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        crate::adapter::scan_bus::set_scan_epoch_for_test(3);
        let now = chrono::Utc::now().timestamp_millis();
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess_completed("s-r03idle", SessionStatus::Idle, 3102)]);
        let st = std::sync::Arc::new(state_full_plain(live.clone(), fake.clone()));
        let (b_id, _c_id) = st
            .store
            .with(|c| (enq(c, "s-r03idle", "B 首条"), enq(c, "s-r03idle", "C 后继")));

        assert_eq!(flush_one_auto(&st, "s-r03idle"), FlushOutcome::Sent);
        assert_eq!(
            fake.recorded(),
            vec![(3102u32, "B 首条".to_string())],
            "Idle + 无对话框 = 自然终态，只派队首一条"
        );
        assert_eq!(
            pending_contents(&st, "s-r03idle"),
            vec!["C 后继".to_string()],
            "C 留队等 B 的回合"
        );
        assert_eq!(audit_count(&st), 1, "B 恰一条审计");
        let b = barrier_of(&st, "s-r03idle").expect("派发后必须有屏障");
        assert_eq!(b.item_id, b_id);
        assert_eq!(b.phase, barrier::PHASE_AWAITING_TURN_START);

        // 再来一次 Idle 事件（无运行证据）：R02 屏障必须挡住 C
        feed_events(
            &st,
            vec![transition("s-r03idle", "processing", "idle", now, 4)],
        )
        .await;
        assert_eq!(
            fake.recorded().len(),
            1,
            "同一自然终态不得因重复 Idle 事件派后继（实际 {:?}）",
            fake.recorded()
        );
        assert_eq!(
            pending_contents(&st, "s-r03idle"),
            vec!["C 后继".to_string()]
        );
        assert_eq!(audit_count(&st), 1, "不得新增审计");
        sweep_if_pending(&st);
        reconcile_once(&st);
        assert_eq!(fake.recorded().len(), 1, "扫表/对账同样不得派后继");
        assert_eq!(
            barrier_of(&st, "s-r03idle").unwrap().phase,
            barrier::PHASE_AWAITING_TURN_START,
            "屏障仍等 B 的回合起跑"
        );
    }

    /// **R03：同会话 Waiting 不派、Idle 才派**（严格只在完成态放行）。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r03_waiting_then_idle_dispatches_only_on_idle() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        crate::adapter::scan_bus::set_scan_epoch_for_test(3);
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess("s-r03seq", SessionStatus::Waiting, 3103)]);
        let st = std::sync::Arc::new(state_full_plain(live.clone(), fake.clone()));
        st.store.with(|c| {
            enq(c, "s-r03seq", "B 首条");
            enq(c, "s-r03seq", "C 后继");
        });

        assert_eq!(
            flush_one_auto(&st, "s-r03seq"),
            FlushOutcome::Deferred,
            "Waiting 不派"
        );
        assert!(fake.recorded().is_empty(), "Waiting 零出站");

        set_status_completed(&live, "s-r03seq", SessionStatus::Idle);
        assert_eq!(
            flush_one_auto(&st, "s-r03seq"),
            FlushOutcome::Sent,
            "Idle 才是自然终态"
        );
        assert_eq!(fake.recorded(), vec![(3103u32, "B 首条".to_string())]);
        assert_eq!(
            pending_contents(&st, "s-r03seq"),
            vec!["C 后继".to_string()]
        );
        assert_eq!(audit_count(&st), 1);
    }

    /// **R03：主动停止（Processing→Waiting）与注入失败都不是自然终态**。
    ///
    /// ① 用户/工具把回合停到可输入态（`Waiting`）→ 零出站；
    /// ② 自动派发失败（正文真的写过一次）→ 后继不得借同一终态派出（R01/R02 行为
    ///    的显式断言）。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r03_active_stop_and_failure_are_not_terminal() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        crate::adapter::scan_bus::set_scan_epoch_for_test(3);
        let now = chrono::Utc::now().timestamp_millis();

        // ① 主动停止：Processing → Waiting（终端回到输入框，但没有完成态证据）
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess("s-r03stop", SessionStatus::Processing, 3104)]);
        let st = std::sync::Arc::new(state_full_plain(live.clone(), fake.clone()));
        st.store.with(|c| {
            enq(c, "s-r03stop", "B 首条");
            enq(c, "s-r03stop", "C 后继");
        });
        assert_eq!(
            flush_one_auto(&st, "s-r03stop"),
            FlushOutcome::Deferred,
            "运行中不派"
        );
        set_status(&live, "s-r03stop", SessionStatus::Waiting);
        assert_eq!(
            flush_one_auto(&st, "s-r03stop"),
            FlushOutcome::Deferred,
            "主动停止后的 Waiting 不是自然终态"
        );
        sweep_if_pending(&st);
        reconcile_once(&st);
        assert!(
            fake.recorded().is_empty(),
            "主动停止必须零正文（实际 {:?}）",
            fake.recorded()
        );
        assert_eq!(
            pending_contents(&st, "s-r03stop"),
            vec!["B 首条".to_string(), "C 后继".to_string()]
        );
        assert_eq!(audit_count(&st), 0);

        // ② 失败：Idle 上尝试派 B → 注入失败 → C 不得借同一终态被派出
        let failing = FakeInjector::failing("模拟注入失败");
        let live2 = live_sessions(vec![sess_completed("s-r03fail", SessionStatus::Idle, 3105)]);
        let st2 = std::sync::Arc::new(state_full_plain(live2.clone(), failing.clone()));
        st2.store.with(|c| {
            enq(c, "s-r03fail", "B 首条");
            enq(c, "s-r03fail", "C 后继");
        });
        let outcome = flush_one_auto(&st2, "s-r03fail");
        assert!(
            matches!(outcome, FlushOutcome::Failed(_)),
            "注入失败必须如实回 Failed，实际 {outcome:?}"
        );
        assert_eq!(
            failing.recorded(),
            vec![(3105u32, "B 首条".to_string())],
            "失败尝试确有出站调用（B 一次）"
        );
        assert_eq!(
            pending_contents(&st2, "s-r03fail"),
            vec!["C 后继".to_string()],
            "B 失败退出 pending，C 仍留队"
        );
        // 同一终态的重复唤醒：零额外出站
        assert_eq!(flush_one_auto(&st2, "s-r03fail"), FlushOutcome::Deferred);
        sweep_if_pending(&st2);
        reconcile_once(&st2);
        feed_events(
            &st2,
            vec![transition("s-r03fail", "processing", "idle", now, 4)],
        )
        .await;
        assert_eq!(
            failing.recorded().len(),
            1,
            "失败后同一终态不得派后继（实际 {:?}）",
            failing.recorded()
        );
        assert_eq!(
            pending_contents(&st2, "s-r03fail"),
            vec!["C 后继".to_string()]
        );
        assert_eq!(audit_count(&st2), 1, "只有失败那一条审计");
    }

    /// **R03：屏读不可用 + Waiting → 零出站，判据原因 `undeterminable`**。
    ///
    /// `dialog_probe` 缺省恒 `None`（非 Windows 无屏读 / 读屏失败）——能力缺失只能
    /// 让判据更保守，不能把「无法证明结束」当成结束。
    #[test]
    fn r03_dialog_unavailable_keeps_waiting_blocked() {
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess("s-r03nodlg", SessionStatus::Waiting, 3106)]);
        let st = std::sync::Arc::new(state_full_unavailable(live, fake.clone()));
        st.store.with(|c| enq(c, "s-r03nodlg", "B 首条"));

        // 判据原因（返回值面断言）：Waiting + 无屏读证据 = undeterminable
        assert_eq!(
            natural_terminal_evidence(
                &SessionStatus::Waiting,
                None,
                crate::session::TurnTermination::Unknown,
            )
            .reason(),
            "undeterminable"
        );
        assert_eq!(
            natural_terminal_evidence(
                &SessionStatus::Waiting,
                Some(false),
                crate::session::TurnTermination::Unknown,
            )
            .reason(),
            "undeterminable"
        );

        assert_eq!(flush_one_auto(&st, "s-r03nodlg"), FlushOutcome::Deferred);
        assert!(
            fake.recorded().is_empty(),
            "屏读不可用 + Waiting 必须零正文（实际 {:?}）",
            fake.recorded()
        );
        assert_eq!(
            pending_contents(&st, "s-r03nodlg"),
            vec!["B 首条".to_string()]
        );
        assert_eq!(audit_count(&st), 0);
        assert!(gate_state(&st, "s-r03nodlg").is_none(), "不得写屏障");
    }

    /// **R03：断线/会话消失（Suspended）→ 零出站、行保留**。
    #[test]
    fn r03_disconnect_or_missing_session() {
        let fake = FakeInjector::ok();
        let st = std::sync::Arc::new(state_full_plain(live_sessions(vec![]), fake.clone()));
        st.store.with(|c| enq(c, "s-r03gone", "断线保留"));

        assert_eq!(
            flush_one_auto(&st, "s-r03gone"),
            FlushOutcome::Suspended,
            "快照无该会话 → 挂起（不消费不落账）"
        );
        assert!(fake.recorded().is_empty(), "断线零出站");
        assert_eq!(
            visible_contents(&st, "s-r03gone"),
            vec!["断线保留".to_string()],
            "行必须保留（用户可显式重试/撤回）"
        );
        assert_eq!(audit_count(&st), 0, "挂起不写审计");
        sweep_if_pending(&st);
        reconcile_once(&st);
        assert!(fake.recorded().is_empty(), "扫表/对账同样零出站");
        assert_eq!(
            pending_contents(&st, "s-r03gone"),
            vec!["断线保留".to_string()],
            "行仍在 pending 等会话回来"
        );
    }

    // ===== R03-2（2026-11-27）：自动接力只认 Completed 终态证据 =====
    //
    // 判据：`Idle|Finished` + 对话框不在场 **且** `turn_termination == Completed`
    // 才是 `NaturalComplete`；其余 termination（aborted/failed/session_ended/
    // unknown）一律 `Undeterminable`（零自动出站）。`Waiting` 与运行中三态的规则
    // 不变——`Waiting` 永远不是自然终态。

    /// 纯判据矩阵：状态 × termination × 对话框三态。
    #[test]
    fn natural_terminal_evidence_requires_completed() {
        use crate::session::model::SessionStatus::*;
        use crate::session::TurnTermination;

        // ① Completed + 屏读成功无对话框才放行；读屏未知仍阻断。
        for status in [Idle, Finished] {
            assert_eq!(
                natural_terminal_evidence(&status, Some(false), TurnTermination::Completed),
                NaturalTerminal::NaturalComplete,
                "{status:?}/Some(false)/Completed 必须放行"
            );
            assert_eq!(
                natural_terminal_evidence(&status, None, TurnTermination::Completed),
                NaturalTerminal::Undeterminable,
                "{status:?}/None/Completed 读屏未知不得放行"
            );
            // 非 Completed → Undeterminable（即使状态是明确完成态、对话框不在场）
            for termination in [
                TurnTermination::Aborted,
                TurnTermination::Failed,
                TurnTermination::SessionEnded,
                TurnTermination::Unknown,
            ] {
                for dialog in [None, Some(false)] {
                    assert_eq!(
                        natural_terminal_evidence(&status, dialog, termination),
                        NaturalTerminal::Undeterminable,
                        "{status:?}/{dialog:?}/{termination:?} 无法证明自然结束"
                    );
                }
                // 对话框在场 → 仍是 WaitingForUser（优先于 termination 判据）
                assert_eq!(
                    natural_terminal_evidence(&status, Some(true), termination),
                    NaturalTerminal::WaitingForUser,
                    "{status:?}/Some(true)/{termination:?}"
                );
            }
        }

        // ② Waiting 规则不变：无论 termination 是什么都不放行
        for termination in [
            TurnTermination::Completed,
            TurnTermination::Aborted,
            TurnTermination::Failed,
            TurnTermination::SessionEnded,
            TurnTermination::Unknown,
        ] {
            assert_eq!(
                natural_terminal_evidence(&Waiting, None, termination),
                NaturalTerminal::Undeterminable,
                "Waiting/{termination:?} 无屏读"
            );
            assert_eq!(
                natural_terminal_evidence(&Waiting, Some(false), termination),
                NaturalTerminal::Undeterminable,
                "Waiting/{termination:?} 无对话框"
            );
            assert_eq!(
                natural_terminal_evidence(&Waiting, Some(true), termination),
                NaturalTerminal::WaitingForUser,
                "Waiting/{termination:?} 对话框在场"
            );
        }

        // ③ 运行中三态不变
        for status in [Processing, Thinking, Compacting] {
            for termination in [TurnTermination::Completed, TurnTermination::Unknown] {
                assert_eq!(
                    natural_terminal_evidence(&status, None, termination),
                    NaturalTerminal::Undeterminable,
                    "{status:?}/{termination:?}"
                );
            }
        }
    }

    // ===== R03-2 队列集成（自动路径）：证据不足 → 零出站 =====
    //
    // 反例口径（brief）：injector 正文 0 次、队首仍在、屏障/审计逐字段不变。
    // 正例口径：只派队首 1 条、后继未动。所有用例使用**独立 session id**，避免
    // INFLIGHT 进程级串扰。

    /// 反例公共装配：给定 termination，断言四条自动唤醒路径全部零出站。
    fn assert_no_auto_relay(
        tag: &str,
        status: SessionStatus,
        termination: crate::session::TurnTermination,
        pid: u32,
    ) {
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess(&format!("s-r03r2-{tag}"), status, pid)]);
        let sid = format!("s-r03r2-{tag}");
        set_termination(&live, &sid, termination);
        let st = std::sync::Arc::new(state_full_plain(live.clone(), fake.clone()));
        let sid = format!("s-r03r2-{tag}");
        st.store.with(|c| {
            enq(c, &sid, "B 首条");
            enq(c, &sid, "C 后继");
        });

        assert_eq!(
            flush_one_auto(&st, &sid),
            FlushOutcome::Deferred,
            "{tag}: 证据不足不得自动出站"
        );
        sweep_if_pending(&st);
        reconcile_once(&st);
        assert!(
            fake.recorded().is_empty(),
            "{tag}: 正文必须零次（实际 {:?}）",
            fake.recorded()
        );
        assert_eq!(
            pending_contents(&st, &sid),
            vec!["B 首条".to_string(), "C 后继".to_string()],
            "{tag}: 队首与后继都必须仍在 pending"
        );
        assert_eq!(audit_count(&st), 0, "{tag}: 零出站 = 零审计");
        assert!(
            gate_state(&st, &sid).is_none(),
            "{tag}: 未认领 → 不得写屏障行"
        );
    }

    /// kimi 取消（`turn.ended(reason=cancelled)`）：Idle 绿但证据是 Aborted → 零出站。
    #[test]
    fn r03r2_kimi_cancelled_idle_does_not_relay() {
        assert_no_auto_relay(
            "kimicancel",
            SessionStatus::Idle,
            crate::session::TurnTermination::Aborted,
            7301,
        );
    }

    /// opencode 中止（`aborted` 错误）：Idle 绿但证据是 Aborted → 零出站。
    #[test]
    fn r03r2_opencode_aborted_idle_does_not_relay() {
        assert_no_auto_relay(
            "ocabort",
            SessionStatus::Idle,
            crate::session::TurnTermination::Aborted,
            7302,
        );
    }

    /// claude `SessionEnd`：Finished 但那是**会话终结**，不是回合完成 → 零出站。
    #[test]
    fn r03r2_claude_session_end_finished_does_not_relay() {
        assert_no_auto_relay(
            "claudesend",
            SessionStatus::Finished,
            crate::session::TurnTermination::SessionEnded,
            7303,
        );
    }

    /// codex `<turn_aborted>` 墓碑：Idle 但证据是 Aborted → 零出站。
    #[test]
    fn r03r2_codex_turn_aborted_does_not_relay() {
        assert_no_auto_relay(
            "codextomb",
            SessionStatus::Idle,
            crate::session::TurnTermination::Aborted,
            7304,
        );
    }

    /// **正例**：`Idle` + `Completed` + 无对话框 → 只派队首一条，后继留队。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r03r2_completed_turn_relays_head_once() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        crate::adapter::scan_bus::set_scan_epoch_for_test(3);
        let now = chrono::Utc::now().timestamp_millis();
        let fake = FakeInjector::ok();
        let sid = "s-r03r2-completed";
        let live = live_sessions(vec![sess_completed(sid, SessionStatus::Idle, 7305)]);
        let st = std::sync::Arc::new(state_full_plain(live.clone(), fake.clone()));
        let (b_id, _c_id) = st
            .store
            .with(|c| (enq(c, sid, "B 首条"), enq(c, sid, "C 后继")));

        assert_eq!(flush_one_auto(&st, sid), FlushOutcome::Sent);
        assert_eq!(
            fake.recorded(),
            vec![(7305u32, "B 首条".to_string())],
            "Completed + 无对话框 → 只派队首一条"
        );
        assert_eq!(
            pending_contents(&st, sid),
            vec!["C 后继".to_string()],
            "后继未动（等 B 的回合）"
        );
        assert_eq!(audit_count(&st), 1, "恰一条审计");
        let b = barrier_of(&st, sid).expect("派发后必须有屏障");
        assert_eq!(b.item_id, b_id);
        assert_eq!(b.phase, barrier::PHASE_AWAITING_TURN_START);

        // 重复跃迁事件不得派后继（同一终态）
        feed_events(&st, vec![transition(sid, "processing", "idle", now, 4)]).await;
        assert_eq!(fake.recorded().len(), 1, "同一终态不得再派后继");
        assert_eq!(pending_contents(&st, sid), vec!["C 后继".to_string()]);
        assert_eq!(audit_count(&st), 1);
    }

    /// **降级快照（R03-3 / Blocker 1）**：`fresh_session_snapshot` 返回
    /// `degraded = true` 且携带一份「Idle + Completed」会话 → 自动路径必须零出站
    /// （证据在数据里，但快照是降级的，不得采信）。
    ///
    /// 同时断言 `scan_bus` 里**已发布**的快照是健康的：证明降级门读的是
    /// `fresh_session_snapshot` 这一次的产物，而不是全局 `snapshot()` 的第二份
    /// 快照（旧缺陷：超时降级后全局快照仍健康 → 门形同虚设）。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r03r3_degraded_fresh_snapshot_does_not_claim_or_inject() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        crate::adapter::scan_bus::set_scan_epoch_for_test(3);
        let fake = FakeInjector::ok();
        let sid = "s-r03r3-degraded-fresh";
        // 完成证据由夹具显式声明（`sess_completed`）：数据面本身可放行，
        // 只有快照健康度挡它。
        let live = live_sessions(vec![sess_completed(sid, SessionStatus::Idle, 7406)]);
        let mut st = state_full_plain(live.clone(), fake.clone());
        let degraded_live = live.clone();
        let degraded_flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let flag_for_src = degraded_flag.clone();
        st.fresh_session_snapshot = Box::new(move |_| {
            let mut snap =
                crate::adapter::scan_bus::FreshSnapshot::from(snapshot_of(&degraded_live));
            snap.degraded = flag_for_src.load(std::sync::atomic::Ordering::SeqCst);
            snap
        });
        let st = std::sync::Arc::new(st);
        let (b_id, _c_id) = st
            .store
            .with(|c| (enq(c, sid, "B 首条"), enq(c, sid, "C 后继")));

        // 前置：全局已发布快照是**健康**的（旧实现从这里读 → 门失效）
        let published =
            crate::adapter::scan_bus::publish_for_test(|| crate::session::SessionsResponse {
                sessions: Vec::new(),
                total_count: 0,
                waiting_count: 0,
            });
        assert!(!published.degraded, "前置：全局已发布快照必须是健康快照");

        // 降级门在**取快照处**（认领/写入之前）——零认领零写入
        assert_eq!(
            flush_one_auto(&st, sid),
            FlushOutcome::Deferred,
            "降级快照不得作为自然终态证据（即使数据里有 Idle + Completed）"
        );
        assert!(
            fake.recorded().is_empty(),
            "降级快照必须零正文（实际 {:?}）",
            fake.recorded()
        );
        assert_eq!(
            pending_contents(&st, sid),
            vec!["B 首条".to_string(), "C 后继".to_string()],
            "零认领：两行都仍在 pending"
        );
        assert_eq!(audit_count(&st), 0, "零出站 = 零审计");
        assert!(gate_state(&st, sid).is_none(), "零认领 → 不得写屏障行");
        // 未认领：队首行不得有派发占位（Zero-claim 的字段面证据）
        let row = st
            .store
            .with(|c| inject_queue::get_conn(c, b_id).expect("行仍在"));
        assert_eq!(row.dispatch_reserved_at, None, "零认领：不得写派发占位");
        assert_eq!(row.dispatch_token, None, "零认领：不得写占位 token");
        assert_eq!(row.sent_at, None, "零认领：不得 mark_sent");
        assert_eq!(row.failed_reason, None, "零认领：不得 mark_failed");
        assert_eq!(row.held_reason, None, "零认领：不得写 held");

        // 同一条会话、同一份数据，快照恢复健康 → 立即正常派发
        // （证明上一轮是被「降级」而非证据挡的）
        degraded_flag.store(false, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(flush_one_auto(&st, sid), FlushOutcome::Sent);
        assert_eq!(fake.recorded(), vec![(7406u32, "B 首条".to_string())]);
    }

    /// **无主结算零写入**：`settle(Deferred, reserved_token=None)` 不得推进屏障占位。
    ///
    /// 场景：另一次派发的 `committed=0` 占位在库里（CAS 输家 / 他人抢占），本次
    /// 从未认领（token=None）——推进它 = 篡改他人状态。逐字段比对屏障行完全不变。
    #[test]
    fn r03r2_unowned_deferred_leaves_placeholder_unchanged() {
        let fake = FakeInjector::ok();
        let sid = "s-r03r2-unowned";
        let st = std::sync::Arc::new(state_full_plain(
            live_sessions(vec![sess(sid, SessionStatus::Idle, 7307)]),
            fake,
        ));
        let item_id = st.store.with(|c| enq(c, sid, "他人占位的行"));

        // 铺一条「他人派发」的占位（committed=0 + 明确的旧纪元/boot/updated_at）
        st.store
            .with(|c| {
                crate::database::dao::inject_relay_barrier::claim_barrier_placeholder_conn(
                    c,
                    sid,
                    item_id,
                    "claude",
                    7,
                    "boot-other",
                    4242,
                    1111,
                )
            })
            .unwrap();
        let before = gate_state(&st, sid).expect("夹具屏障必须存在");

        // 本次从未认领：token = None 的 Deferred 结算
        let item = st
            .store
            .with(|c| inject_queue::get_conn(c, item_id).expect("行存在"));
        st.store
            .with(|c| settle(c, &st, &item, false, FlushOutcome::Deferred, None))
            .expect("无主 Deferred 结算必须 Ok（非失败）");

        let after = gate_state(&st, sid).expect("屏障行不得被删除");
        assert_eq!(after.item_id, before.item_id, "item_id 不得变");
        assert_eq!(after.phase, before.phase, "phase 不得变");
        assert_eq!(
            after.dispatch_scan_epoch, before.dispatch_scan_epoch,
            "dispatch_scan_epoch 不得变"
        );
        assert_eq!(after.boot_id, before.boot_id, "boot_id 不得变");
        assert_eq!(after.committed, before.committed, "committed 不得变");
        assert_eq!(
            after.pending_turn_epoch, before.pending_turn_epoch,
            "pending_turn_epoch 不得变"
        );
        assert_eq!(after.updated_at, before.updated_at, "updated_at 不得变");
        assert_eq!(
            after.committed,
            crate::database::dao::inject_relay_barrier::COMMITTED_PLACEHOLDER,
            "占位仍是占位（未被提升为已消费）"
        );
        assert_eq!(audit_count(&st), 0, "Deferred 不写审计");
    }

    #[test]
    fn unowned_held_and_failed_do_not_promote_relay_placeholder() {
        let st = state_with(vec![], FakeInjector::ok());
        for (sid, outcome) in [
            ("held", FlushOutcome::Held("input_line_residue".into())),
            ("failed", FlushOutcome::Failed("write_failed".into())),
        ] {
            let item = st.store.with(|c| {
                let id = enq(c, sid, "消息");
                barrier::claim_barrier_placeholder_conn(
                    c, sid, id, "claude", 7, "other", 4242, 1111,
                )
                .unwrap();
                inject_queue::get_conn(c, id).unwrap()
            });
            let before = gate_state(&st, sid).unwrap();
            let failed = matches!(outcome, FlushOutcome::Failed(_));
            let result = st
                .store
                .with(|c| settle(c, &st, &item, false, outcome, None));
            assert_eq!(result.is_err(), failed);
            assert_eq!(gate_state(&st, sid).unwrap(), before);
        }
    }

    // ===== R03-3（Major 1）：屏障绑定派发目标 pid =====

    /// **派发写入屏障时记录目标 pid**：自动派发 B 后，屏障行 `target_pid`
    /// 必须等于派发时快照里的会话 pid（不是 0，也不是别的进程）。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r03r3_barrier_records_dispatch_pid() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        crate::adapter::scan_bus::set_scan_epoch_for_test(3);
        let fake = FakeInjector::ok();
        let sid = "s-r03r3-dispatchpid";
        // 完成证据由夹具显式声明（`sess_completed`）：本用例验证屏障字段，
        // 需要能正常派出 B。
        let live = live_sessions(vec![sess_completed(sid, SessionStatus::Idle, 7501)]);
        let st = std::sync::Arc::new(state_full_plain(live.clone(), fake.clone()));
        st.store.with(|c| {
            enq(c, sid, "B 首条");
            enq(c, sid, "C 后继");
        });

        assert_eq!(flush_one_auto(&st, sid), FlushOutcome::Sent);
        assert_eq!(fake.recorded(), vec![(7501u32, "B 首条".to_string())]);

        let barrier = barrier_of(&st, sid).expect("派发后必须有屏障");
        assert_eq!(
            barrier.target_pid, 7501,
            "屏障必须记录派发时快照的 pid（Major 1：绑定目标进程）"
        );

        // 提交后（正文已写入）屏障仍绑同一 pid
        assert_eq!(
            barrier.committed,
            barrier::COMMITTED_CONFIRMED,
            "前提：正文已提交"
        );
    }

    /// **pid 变化阻断自动接力**：屏障绑 pid=A，当前快照 pid=B →
    /// ① 运行事件不推进屏障；② 屏障 `awaiting_terminal` 也不放行后继 C。
    ///
    /// 场景 = 宿主改绑/重连：会话 id 不变但进程换了。旧进程的回合证据不得为
    /// 新进程的接力背书。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r03r3_pid_change_blocks_auto_relay() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        set_process_boot_for_test("boot-A");
        crate::adapter::scan_bus::set_scan_epoch_for_test(10);
        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        let sid = "s-r03r3-pidchange";
        let (b_id, _c_id) = store.with(|c| (enq(c, sid, "B 已派"), enq(c, sid, "C 后继")));
        // B 已经派发（本用例只手工造屏障）：把 B 标 sent，让 C 成为队首
        store
            .with(|c| c.execute("UPDATE inject_queue SET sent_at = 1 WHERE id = ?1", [b_id]))
            .unwrap();
        let fake = FakeInjector::ok();
        // 当前快照的 pid = 7602（新进程）
        // 完成证据由夹具显式声明（`sess_completed`）：唯一挡路的是 pid 不一致
        let live = live_sessions(vec![sess_completed(sid, SessionStatus::Idle, 7602)]);
        let mut st_plain = state_full_plain(live.clone(), fake.clone());
        st_plain.store = store.clone();
        let st = std::sync::Arc::new(st_plain);

        // 屏障绑 A=7601（旧进程），已提交、已在 awaiting_terminal（旧回合已结束）
        store
            .with(|c| {
                barrier::claim_barrier_placeholder_conn(
                    c, sid, b_id, "claude", 10, "boot-A", 7601, 1000,
                )?;
                barrier::commit_barrier_conn(c, sid, b_id, "claude", 10, "boot-A", 7601, 1100)
            })
            .unwrap();
        store
            .with(|c| {
                barrier::mark_barrier_turn_started_conn(c, sid, "claude", 11, "boot-A", 7601, 1200)
            })
            .unwrap();
        attach_fixture_barrier_identity(&store, sid, b_id, "claude", true);
        let before = barrier_of(&st, sid).expect("夹具屏障必须存在");
        assert_eq!(
            before.phase,
            barrier::PHASE_AWAITING_TERMINAL,
            "前置：旧回合已结束"
        );
        assert_eq!(before.target_pid, 7601, "前置：屏障绑旧 pid");

        // ① 运行事件（新快照 pid=7602）不得推进/改写屏障
        crate::adapter::scan_bus::set_scan_epoch_for_test(12);
        feed_events(&st, vec![transition(sid, "idle", "processing", 0, 12)]).await;
        let after_event = barrier_of(&st, sid).expect("屏障必须仍在");
        assert_eq!(
            after_event.updated_at, before.updated_at,
            "pid 不一致的运行事件不得改写屏障（updated_at 不变）"
        );
        assert_eq!(
            after_event.pending_turn_epoch, before.pending_turn_epoch,
            "pid 不一致的运行事件不得记 pending 证据"
        );

        // ② 屏障放行门也必须拒绝：C 不得出站、留队、零审计
        assert_eq!(
            flush_one_auto(&st, sid),
            FlushOutcome::Deferred,
            "屏障 pid（7601）≠ 当前快照 pid（7602）→ 不放行后继"
        );
        sweep_if_pending(&st);
        reconcile_once(&st);
        assert!(
            fake.recorded().is_empty(),
            "pid 变化必须零出站（实际 {:?}）",
            fake.recorded()
        );
        assert_eq!(
            pending_contents(&st, sid),
            vec!["C 后继".to_string()],
            "C 必须留队"
        );
        assert_eq!(audit_count(&st), 0, "零出站 = 零审计");
        assert_eq!(
            barrier_of(&st, sid).unwrap(),
            after_event,
            "自动路径不得改写屏障（逐字段）"
        );

        // 正例对照：进程与同源 B 观察都回到屏障绑定身份才放行 C 一次。
        set_pid(&live, sid, 7601);
        let restored = snapshot_of(&live).sessions.remove(0);
        crate::adapter::scan_bus::set_relay_observation_for_test(fixture_observation(
            &restored,
            &format!("fixture-turn:{sid}:A"),
            None,
        ));
        assert_eq!(flush_one_auto(&st, sid), FlushOutcome::Sent);
        assert_eq!(fake.recorded(), vec![(7601u32, "C 后继".to_string())]);
    }

    // ===== R03-3（Major 2）：真实解析产物 → 队列的误发链回归 =====
    //
    // 三条用例都**不手填 Session**：先让各工具的**真实解析器**从夹具文件/DB 产出
    // Session（含它自己算出的 `turn_termination`），再把该 Session 放进队列场景，
    // 预置「B 已派发 + 屏障 awaiting_terminal」前置状态，驱动事件臂 / 扫表 / 对账
    // 三条自动路径（各一次），断言后继 C 正文 0 次（kimi/opencode）或恰 1 次
    // （claude 的 Stop 正例）。

    /// 预置「B 已派发 + 屏障 awaiting_terminal」的会话场景（Major 2 公共夹具）。
    ///
    /// 返回 (state, b_item_id)。语义：B 的回合已经起跑并被观察到（屏障
    /// `awaiting_terminal`），所以当前快照里的终态**就是 B 回合的终态**——
    /// 只有证据充分才允许派 C。
    fn seed_dispatched_b_awaiting_terminal(
        sid: &str,
        sessions: Vec<Session>,
        fake: std::sync::Arc<FakeInjector>,
    ) -> (
        std::sync::Arc<crate::remote::server::RemoteState>,
        i64,
        LiveSessions,
    ) {
        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        // 队列行的工具必须与会话的**真实** agent_type 一致（否则屏障归属校验会
        // 把用例挡在错误的原因上，掩盖真正的证据判据）
        let agent_tool = sessions
            .iter()
            .find(|s| s.id == sid)
            .map(|s| s.agent_type.tool_id().to_string())
            .expect("夹具会话必须存在");
        let (b_id, _c_id) = store.with(|c| {
            (
                inject_queue::enqueue_conn(
                    c,
                    sid,
                    &agent_tool,
                    "dev-1",
                    "测试设备",
                    "B 已派",
                    1000,
                ),
                inject_queue::enqueue_conn(
                    c,
                    sid,
                    &agent_tool,
                    "dev-1",
                    "测试设备",
                    "C 后继",
                    1000,
                ),
            )
        });
        // B 已派发（本夹具只手工造屏障）：标 sent 让它退出 pending，C 成为队首
        store
            .with(|c| c.execute("UPDATE inject_queue SET sent_at = 1 WHERE id = ?1", [b_id]))
            .unwrap();
        let pid = sessions
            .iter()
            .find(|s| s.id == sid)
            .map(|s| s.pid)
            .expect("夹具会话必须存在");
        let live = live_sessions(sessions);
        let mut st_plain = state_full_plain(live.clone(), fake);
        st_plain.store = store.clone();
        let st = std::sync::Arc::new(st_plain);
        // 屏障：B 已提交（正文进了宿主）+ 已观察到回合起跑 + 绑当前 pid
        store
            .with(|c| {
                let pid = pid as i64;
                barrier::claim_barrier_placeholder_conn(
                    c,
                    sid,
                    b_id,
                    &agent_tool,
                    10,
                    "boot-A",
                    pid,
                    1000,
                )?;
                barrier::commit_barrier_conn(c, sid, b_id, &agent_tool, 10, "boot-A", pid, 1100)?;
                barrier::mark_barrier_turn_started_conn(
                    c,
                    sid,
                    &agent_tool,
                    11,
                    "boot-A",
                    pid,
                    1200,
                )
            })
            .unwrap();
        attach_fixture_barrier_identity(&store, sid, b_id, &agent_tool, true);
        let b = store
            .with(|c| barrier::get_barrier_conn(c, sid))
            .expect("夹具屏障必须存在");
        assert_eq!(
            b.phase,
            barrier::PHASE_AWAITING_TERMINAL,
            "前置：B 的回合已起跑（屏障等其终态）"
        );
        (st, b_id, live)
    }

    /// 自动接力驱动（事件臂 + 扫表 + 对账各一次）。
    ///
    /// **R03-5（Major：元回归改为编译期约束）**：本辅助**必须**接收显式的
    /// `expected_termination`（非 `Option`、无默认值）——调用方无法「忘记」声明
    /// 自己认为夹具携带的回合结束证据。辅助在驱动前会从活体快照里读出该会话的
    /// `turn_termination` 并与声明比对，不一致立即 panic：
    ///
    /// - 想要「自然终态 → 派出 C」的正例必须声明 `Completed`；若夹具实际是
    ///   `Unknown`，本辅助当场失败（而不是在自然终态门提前 Deferred、让用例变成
    ///   空测试——这是复审两次抓获的缺陷形态）；
    /// - 负例声明 `Unknown` / `Aborted` / `Failed` 等，并在断言里钉住「injector 0 次」。
    ///
    /// 为什么用编译期强制替代 R03-4 的源码字符串扫描：源码扫描抓不到阶段级漏配
    /// （例如 `sweep_if_pending` 与 `reconcile_once` 用了不同夹具），且括号配平
    /// 启发式会把注释/字符串里的花括号计入。把「必须声明证据」变成函数签名的一部
    /// 分后，漏写是**编译错误**，错写是**运行期立即失败**，两者都不依赖文本匹配。
    ///
    /// `agent_type` 必须取自真实解析产物的 `agent_type.tool_id()`（R03-4 / Minor 1）：
    /// 屏障与队列按工具校验归属，事件写错工具会被正确拒收，用例就会在错误的原因上
    /// 变绿/变红。
    async fn drive_auto_relay(
        st: &std::sync::Arc<crate::remote::server::RemoteState>,
        sid: &str,
        expected_termination: crate::session::TurnTermination,
    ) -> String {
        // 声明与夹具必须一致：这就是「正例无法忘记声明完成证据」的强制点。
        let session = st
            .fresh_session_source()
            .sessions
            .into_iter()
            .find(|s| s.id == sid)
            .unwrap_or_else(|| panic!("夹具会话不存在：{sid}"));
        assert_eq!(
            session.turn_termination, expected_termination,
            "drive_auto_relay 的显式声明（{expected_termination:?}）与夹具证据（{:?}）不一致\
             ——正例必须真的携带完成证据，负例必须真的没有（R03-5 类型层强制）",
            session.turn_termination
        );
        // **事件归属工具取自会话自身的 `agent_type.tool_id()`**（R03-5 / 测试严谨性 ⑤）：
        // 不再接受调用方传字面量——kimi/opencode 互换这类夹具缺陷在结构上不可能发生。
        let agent_type = session.agent_type.tool_id().to_string();
        crate::adapter::scan_bus::set_scan_epoch_for_test(12);
        feed_events(
            st,
            vec![transition_tool(
                &agent_type,
                sid,
                "processing",
                "idle",
                0,
                12,
            )],
        )
        .await;
        sweep_if_pending(st);
        reconcile_once(st);
        agent_type
    }

    /// **Major 2 ①（R03-6 情形 B 更新）：kimi 真实 wire 夹具
    /// （`turn.cancel → turn.ended(cancelled)`）解析出 `Unknown` → 自动路径零出站、
    /// C 留队、屏障逐字段不变。**
    ///
    /// 停用前它解析成 `Aborted`；情形 B 下 Kimi 证据面整体停用，`turn.cancel` 不再
    /// 映射任何终态证据——**负例结论不变**（零出站），只是原因从「Aborted」变成
    /// 「无回合身份」。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r03r3_kimi_cancelled_end_to_end_stays_queued() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("kimi-home-cancel-e2e");
        let session_dir = home
            .join("sessions")
            .join("wd_demo_0123456789ab")
            .join("session_11111111-1111-1111-1111-111111111111");
        std::fs::create_dir_all(session_dir.join("agents").join("main")).unwrap();
        std::fs::write(
            session_dir.join("state.json"),
            r#"{"title":"E2E Cancel","createdAt":1754000000000,"updatedAt":1754000060000}"#,
        )
        .unwrap();
        // 真实 wire 形态：用户提交 → 取消 → 宿主报告 cancelled
        std::fs::write(
            session_dir.join("agents").join("main").join("wire.jsonl"),
            [
                r#"{"type":"turn.prompt","input":[{"type":"text","text":"hi"}],"time":1782300900000}"#,
                r#"{"type":"turn.cancel","time":1782300901000}"#,
                r#"{"type":"turn.ended","turnId":2,"reason":"cancelled","durationMs":100,"time":1782300901500}"#,
            ]
            .join("\n"),
        )
        .unwrap();
        std::fs::write(
            home.join("session_index.jsonl"),
            format!(
                "{}\n",
                serde_json::json!({
                    "sessionId": "11111111-1111-1111-1111-111111111111",
                    "sessionDir": session_dir.to_string_lossy(),
                    "workDir": "/work/demo",
                })
            ),
        )
        .unwrap();

        // 真实解析产物（KIMI_CODE_HOME 注入，持解析器自己的串行锁）
        let parsed = {
            let _guard = crate::monitor::kimi_parser::HOME_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            std::env::set_var("KIMI_CODE_HOME", &home);
            let out =
                crate::monitor::kimi_parser::get_kimi_sessions(&[crate::adapter::AgentProcess {
                    pid: 7701,
                    cpu_usage: 0.0,
                    cwd: Some(std::path::PathBuf::from("/work/demo")),
                    exe: None,
                    form: crate::session::ProcessForm::Cli,
                }]);
            std::env::remove_var("KIMI_CODE_HOME");
            out
        };
        assert_eq!(parsed.len(), 1, "真实 wire 夹具必须解析出一张卡");
        let sid = parsed[0].id.clone();
        assert_eq!(
            parsed[0].status,
            SessionStatus::Idle,
            "前提：kimi 取消后仍是 Idle（颜色语义不变）"
        );
        assert_eq!(
            parsed[0].turn_termination,
            crate::session::TurnTermination::Unknown,
            "情形 B：turn.ended(cancelled) 不再映射 Aborted（Kimi 证据面整体停用）"
        );

        let fake = FakeInjector::ok();
        let (st, _b_id, _live) = seed_dispatched_b_awaiting_terminal(&sid, parsed, fake.clone());
        let before = barrier_of(&st, &sid).expect("前置屏障必须存在");

        // 负例：真实解析产物是 `Unknown`（夹具显式声明，编译期强制）
        let tool_id = drive_auto_relay(&st, &sid, crate::session::TurnTermination::Unknown).await;
        assert_eq!(
            tool_id, "kimi",
            "事件归属必须取自解析产物（kimi），不得写死或互换"
        );

        assert!(
            fake.recorded().is_empty(),
            "kimi 取消（无回合身份 → Unknown）不得自动出站（实际 {:?}）",
            fake.recorded()
        );
        assert_eq!(
            pending_contents(&st, &sid),
            vec!["C 后继".to_string()],
            "C 必须留队"
        );
        assert_eq!(audit_count(&st), 0, "零出站 = 零审计");
        assert_eq!(
            barrier_of(&st, &sid).expect("屏障必须仍在"),
            before,
            "屏障逐字段不变（item/phase/epoch/boot/committed/pending/pid/updated_at）"
        );
    }

    /// **Major 2 ②：claude hook `Stop` 只给 `Completed`，没有真实 turnId 时零接力**。
    ///
    /// 真实链路：真实 JSONL 夹具 → hook `Stop` 写 `Completed`（grace 期内颜色仍是黄）
    /// → grace 过期转绿。终止证据与回合归属是两件事：该来源没有可回连的 turnId，
    /// 所以黄灯和绿灯两种形态都不得自动派 C。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r03r3_claude_stop_hook_without_turn_identity_stays_queued() {
        use crate::monitor::hooks::HookEvent;
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        let pid = 7702;
        let tmp = tempfile::tempdir().unwrap();
        let jsonl = tmp.path().join("session.jsonl");
        std::fs::write(
            &jsonl,
            concat!(
                r#"{"sessionId":"sess-e2e-stop","cwd":"/work/demo","timestamp":"2026-01-01T00:00:00Z","#,
                r#""type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"完成了"}]}}"#
            ),
        )
        .unwrap();
        let process = crate::adapter::AgentProcess {
            pid,
            cpu_usage: 0.0,
            cwd: Some(std::path::PathBuf::from("/work/demo")),
            exe: None,
            form: crate::session::ProcessForm::Cli,
        };
        let parsed = crate::monitor::claude_parser::parse_claude_jsonl_for_test(
            &jsonl,
            "/work/demo",
            &process,
        )
        .expect("真实 JSONL 夹具必须解析出会话");
        assert_eq!(
            parsed.status,
            SessionStatus::Idle,
            "前提：assistant 正文尾判 Idle"
        );
        assert_eq!(
            parsed.turn_termination,
            crate::session::TurnTermination::Unknown,
            "解析器层不再给完成证据（Blocker 2 收紧）"
        );

        // 真实 hook `Stop`（宿主宣告回合结束）→ Completed；grace 期内颜色仍是黄。
        // **R03-4（Major B）**：事件时间用 `now - 1`——生产读侧只放行 `now - ts < 30`
        // 的 Stop，1 秒前的事件确实读得到（旧用例直接应用 1 小时前的事件，生产
        // 路径根本不可达）。
        let now = chrono::Utc::now().timestamp();
        let stop = HookEvent {
            event: "Stop".into(),
            ts: now - 1,
            last_event_at: String::new(),
            session_id: String::new(),
            tool_name: String::new(),
            tool_input: None,
            message: None,
        };
        let mut session = parsed.clone();
        let mut grace = std::collections::HashMap::new();
        crate::adapter::apply_hook_event_for_test(&mut session, &stop, &mut grace, now);
        assert_eq!(
            session.turn_termination,
            crate::session::TurnTermination::Completed,
            "hook Stop 是唯一的 Claude 完成证据来源"
        );
        assert_eq!(
            session.status,
            SessionStatus::Processing,
            "前提：Stop grace 期内保持黄灯（监控颜色语义不变）"
        );
        let sid = session.id.clone();
        let fake = FakeInjector::ok();
        let (st, _b_id, live) =
            seed_dispatched_b_awaiting_terminal(&sid, vec![session], fake.clone());

        // ① 黄灯 + Completed：证据已到但颜色不是终态 → 零出站
        // 夹具显式声明完成证据（编译期强制；黄色不是终态由颜色门负责拒绝）
        drive_auto_relay(&st, &sid, crate::session::TurnTermination::Completed).await;
        assert!(
            fake.recorded().is_empty(),
            "黄灯（Processing）+ Completed 仍不是自然终态（实际 {:?}）",
            fake.recorded()
        );
        assert_eq!(
            pending_contents(&st, &sid),
            vec!["C 后继".to_string()],
            "C 留队"
        );

        // ② 同一条 Stop 老化到 `now - 10`：仍在 30s TTL 内（生产读得到），但已过
        //    CLI grace（默认 5s）→ `apply_hook_event` 的过期分支写 Idle（绿）+
        //    Completed → 只派 C 一次。两档都在生产可达窗口内。
        //
        // **R03-4（Major B）契约**：Claude 的自动接力窗口 = `Stop` hook 在 **30s TTL**
        // 内被**该次扫描**观察到（`hooks::read_hook_events` 只放行 `now - ts < 30`）。
        // 旧用例直接应用 1 小时前的 Stop——生产路径读不到这种事件，夹具在替产品
        // 证明一条不可达的链路。现在改成 TTL 内的事件：`apply_hook_event` 的过期分支
        // （`now - ts >= grace_secs`）把状态写 Idle（绿），证据 Completed。
        let aged = HookEvent {
            event: "Stop".into(),
            ts: now - 10,
            last_event_at: String::new(),
            session_id: String::new(),
            tool_name: String::new(),
            tool_input: None,
            message: None,
        };
        let mut session2 = parsed.clone();
        crate::adapter::apply_hook_event_for_test(&mut session2, &aged, &mut grace, now);
        assert_eq!(
            session2.status,
            SessionStatus::Idle,
            "TTL 内但已过 grace（`now - ts >= grace_secs`）→ Idle（绿）"
        );
        assert_eq!(
            session2.turn_termination,
            crate::session::TurnTermination::Completed,
            "TTL 内的 Stop 仍是完成证据"
        );
        // 把绿态放回活体快照（真实解析产物 + 应用 TTL 内 Stop 的结论）
        replace_session(&live, &sid, session2);
        let before = barrier_of(&st, &sid).expect("B 的屏障");

        let tool_id = drive_auto_relay(&st, &sid, crate::session::TurnTermination::Completed).await;
        assert_eq!(tool_id, "claude", "事件归属必须取自解析产物（claude）");

        assert!(
            fake.recorded().is_empty(),
            "没有真实 turnId 时，Stop + Completed + 绿仍不得自动派 C"
        );
        assert_eq!(pending_contents(&st, &sid), vec!["C 后继".to_owned()]);
        assert_eq!(audit_count(&st), 0, "零出站 = 零 flush 审计");
        assert_eq!(
            barrier_of(&st, &sid).unwrap(),
            before,
            "屏障不得借 Stop 颜色推进"
        );
        // 同一缺证据终态重复唤醒仍零出站。
        drive_auto_relay(&st, &sid, crate::session::TurnTermination::Completed).await;
        assert!(fake.recorded().is_empty());
    }

    /// **R03-4（Blocker A ④ / 加强版）（R03-6 情形 B 更新）：kimi interleaved 轮尾
    /// → 队列零出站。**
    ///
    /// 真实 wire → 真实解析器：`step.end(error)` + 系统提醒 + `turn.ended(completed)`。
    /// 停用前它解析成 `Failed`（可归因的矛盾形态）；情形 B 下证据面整体停用 →
    /// `Unknown`。**零出站的结论不变**，只是不再需要「Failed 不放行」这条判据来挡它。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r03r4_kimi_interleaved_completed_end_to_end_stays_queued() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("kimi-home-r03r4-interleaved-e2e");
        let session_dir = home
            .join("sessions")
            .join("wd_demo_0123456789ab")
            .join("session_33333333-3333-3333-3333-333333333333");
        std::fs::create_dir_all(session_dir.join("agents").join("main")).unwrap();
        std::fs::write(
            session_dir.join("state.json"),
            r#"{"title":"E2E Interleaved","createdAt":1754000000000,"updatedAt":1754000060000}"#,
        )
        .unwrap();
        std::fs::write(
            session_dir.join("agents").join("main").join("wire.jsonl"),
            [
                r#"{"type":"turn.prompt","input":[{"type":"text","text":"hi"}],"time":1782300900000}"#,
                r#"{"type":"context.append_loop_event","event":{"type":"step.end","finishReason":"error"},"time":1782300902000}"#,
                r#"{"type":"context.append_message","message":{"role":"user","content":[{"type":"text","text":"<system-reminder> prev turn interrupted </system-reminder>"}]},"time":1782300902500}"#,
                r#"{"type":"turn.ended","reason":"completed","time":1782300903000}"#,
            ]
            .join("\n"),
        )
        .unwrap();
        std::fs::write(
            home.join("session_index.jsonl"),
            format!(
                "{}\n",
                serde_json::json!({
                    "sessionId": "33333333-3333-3333-3333-333333333333",
                    "sessionDir": session_dir.to_string_lossy(),
                    "workDir": "/work/demo",
                })
            ),
        )
        .unwrap();

        let parsed = {
            let _guard = crate::monitor::kimi_parser::HOME_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            std::env::set_var("KIMI_CODE_HOME", &home);
            let out =
                crate::monitor::kimi_parser::get_kimi_sessions(&[crate::adapter::AgentProcess {
                    pid: 7711,
                    cpu_usage: 0.0,
                    cwd: Some(std::path::PathBuf::from("/work/demo")),
                    exe: None,
                    form: crate::session::ProcessForm::Cli,
                }]);
            std::env::remove_var("KIMI_CODE_HOME");
            out
        };
        assert_eq!(parsed.len(), 1, "真实 wire 夹具必须解析出一张卡");
        let sid = parsed[0].id.clone();
        assert_eq!(
            parsed[0].status,
            SessionStatus::Idle,
            "前提：颜色仍是 Idle（监控语义不变）"
        );
        assert_eq!(
            parsed[0].turn_termination,
            crate::session::TurnTermination::Unknown,
            "情形 B：段内 error 步 + completed 声明 → Unknown（不再判 Failed）"
        );

        let fake = FakeInjector::ok();
        let (st, _b_id, _live) = seed_dispatched_b_awaiting_terminal(&sid, parsed, fake.clone());
        let before = barrier_of(&st, &sid).expect("前置屏障必须存在");

        // R03-6：事件归属工具取自解析产物（kimi，不是 opencode）；证据是 `Unknown`
        // （Kimi 整体停用自动接力）
        let tool_id = drive_auto_relay(&st, &sid, crate::session::TurnTermination::Unknown).await;
        assert_eq!(
            tool_id, "kimi",
            "事件归属必须取自解析产物（kimi，不是 opencode）"
        );

        assert!(
            fake.recorded().is_empty(),
            "interleaved 轮尾（Unknown）不得自动出站（实际 {:?}）",
            fake.recorded()
        );
        assert_eq!(
            pending_contents(&st, &sid),
            vec!["C 后继".to_string()],
            "C 必须留队"
        );
        assert_eq!(audit_count(&st), 0, "零出站 = 零审计");
        assert_eq!(
            barrier_of(&st, &sid).expect("屏障必须仍在"),
            before,
            "屏障逐字段不变"
        );
    }

    /// **R03-4（Major B）：超出 30s TTL 的 Claude `Stop` 不产生完成证据 → C 留队。**
    ///
    /// 生产路径 `read_hook_events` 只放行 `now - ts < 30`，**没有**跨扫描保留旧 Stop
    /// 记忆的机制（本轮明确不做——那会引入新的过期语义）。因此：
    /// - 窗口内（`now - 10`，过 grace 但仍在 TTL）→ `Completed` + 绿 → 自动接力；
    /// - 窗口外（`now - 60`）→ 该事件在生产路径**根本读不到** → 解析器给的
    ///   `Unknown` 无法被提升 → C 留队、零出站。
    ///
    /// 同源缺身份负例见 `r03r3_claude_stop_hook_without_turn_identity_stays_queued`。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r03r4_claude_stop_outside_ttl_is_not_completed() {
        use crate::monitor::hooks::HookEvent;
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        let pid = 7712;
        let tmp = tempfile::tempdir().unwrap();
        let jsonl = tmp.path().join("session.jsonl");
        std::fs::write(
            &jsonl,
            concat!(
                r#"{"sessionId":"sess-e2e-stale-stop","cwd":"/work/demo","timestamp":"2026-01-01T00:00:00Z","#,
                r#""type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"完成了"}]}}"#
            ),
        )
        .unwrap();
        let process = crate::adapter::AgentProcess {
            pid,
            cpu_usage: 0.0,
            cwd: Some(std::path::PathBuf::from("/work/demo")),
            exe: None,
            form: crate::session::ProcessForm::Cli,
        };
        let parsed = crate::monitor::claude_parser::parse_claude_jsonl_for_test(
            &jsonl,
            "/work/demo",
            &process,
        )
        .expect("真实 JSONL 夹具必须解析出会话");
        assert_eq!(
            parsed.turn_termination,
            crate::session::TurnTermination::Unknown,
            "前置：解析器不给完成证据"
        );

        // 生产读侧会丢弃这样的旧事件（见 hooks::tests 的 30s TTL 契约锁），因此这里
        // 等价于「该次扫描没有观察到任何 Stop」：应用侧只做过期 grace 判定，不补证据。
        let stale = HookEvent {
            event: "Stop".into(),
            ts: chrono::Utc::now().timestamp() - 60,
            last_event_at: String::new(),
            session_id: String::new(),
            tool_name: String::new(),
            tool_input: None,
            message: None,
        };
        let now = chrono::Utc::now().timestamp();
        let mut session = parsed.clone();
        let mut grace = std::collections::HashMap::new();
        crate::adapter::apply_hook_event_for_test(&mut session, &stale, &mut grace, now);
        // Stop 分支本身仍会（在 TTL 外也）置 Completed —— 这是 `apply_hook_event` 的
        // 纯函数面；生产可达性由读侧 TTL 保证。为如实模拟「读不到该事件」，把证据
        // 复位成解析器产物（等价于这次扫描没有 Stop）。
        session.turn_termination = crate::session::TurnTermination::Unknown;
        session.status = parsed.status.clone();
        assert_eq!(
            session.turn_termination,
            crate::session::TurnTermination::Unknown,
            "前置：TTL 外的 Stop 无法提升证据（生产读侧丢弃该事件）"
        );
        let sid = session.id.clone();
        let fake = FakeInjector::ok();
        let (st, _b_id, _live) =
            seed_dispatched_b_awaiting_terminal(&sid, vec![session], fake.clone());

        // 负例：TTL 外 Stop 被生产读侧丢弃 → 证据保持解析器的 `Unknown`
        drive_auto_relay(&st, &sid, crate::session::TurnTermination::Unknown).await;

        assert!(
            fake.recorded().is_empty(),
            "TTL 外的 Stop 不产生完成证据 → 零出站（实际 {:?}）",
            fake.recorded()
        );
        assert_eq!(
            pending_contents(&st, &sid),
            vec!["C 后继".to_string()],
            "C 必须留队（自动接力停用，用户可显式 send/jump）"
        );
        assert_eq!(audit_count(&st), 0, "零出站 = 零审计");
    }

    /// **Major 2 ③：opencode 真实 SQLite 夹具（`aborted` 错误）解析出 `Aborted`**
    /// → 自动路径零出站、C 留队、屏障逐字段不变。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r03r3_opencode_abort_end_to_end_stays_queued() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("opencode.db");
        {
            // 2.x 夹具：session_v2 + session_message（末条 assistant 带 aborted 错误）
            let conn = rusqlite::Connection::open(&db).unwrap();
            conn.execute_batch(
                "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, project_id TEXT, directory TEXT, title TEXT,
                     time_updated INTEGER, version TEXT, time_idle INTEGER, idle_outcome TEXT);
                 CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER,
                     time_created INTEGER, time_updated INTEGER, data TEXT);
                 CREATE TABLE project (id TEXT PRIMARY KEY, worktree TEXT, name TEXT);",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO session_v2 (id, project_id, directory, title, time_updated, version)
                 VALUES ('ses-e2e-abort','p1','E:/proj/abort','E2E Abort',5000,'2.0.22')",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data)
                 VALUES ('m-e2e-a1','ses-e2e-abort','assistant',1,4100,4100,?1)",
                rusqlite::params![
                    r#"{"time":{"created":4100},"content":[],"error":{"type":"aborted","message":"Aborted"}}"#
                ],
            )
            .unwrap();
        }
        let process = crate::adapter::AgentProcess {
            pid: 7703,
            cpu_usage: 0.0,
            cwd: Some(std::path::PathBuf::from("E:/proj/abort")),
            exe: None,
            form: crate::session::ProcessForm::Cli,
        };
        let parsed = crate::monitor::opencode_parser::get_opencode_sessions_with_db_for_test(
            &db,
            &[process],
            "ses-e2e-abort",
        );
        assert_eq!(parsed.len(), 1, "真实 SQLite 夹具必须解析出一张卡");
        let sid = parsed[0].id.clone();
        assert_eq!(
            parsed[0].status,
            SessionStatus::Idle,
            "前提：aborted 仍判 Idle（颜色语义不变）"
        );
        assert_eq!(
            parsed[0].turn_termination,
            crate::session::TurnTermination::Aborted,
            "真实解析产物：aborted 错误 → Aborted"
        );

        let fake = FakeInjector::ok();
        let (st, _b_id, _live) = seed_dispatched_b_awaiting_terminal(&sid, parsed, fake.clone());
        let before = barrier_of(&st, &sid).expect("前置屏障必须存在");

        // 事件归属工具取自解析产物（opencode，不是 kimi）
        let tool_id = drive_auto_relay(&st, &sid, crate::session::TurnTermination::Aborted).await;
        assert_eq!(
            tool_id, "opencode",
            "事件归属必须取自解析产物（opencode，不是 kimi）"
        );

        assert!(
            fake.recorded().is_empty(),
            "opencode 中止（Aborted）不得自动出站（实际 {:?}）",
            fake.recorded()
        );
        assert_eq!(
            pending_contents(&st, &sid),
            vec!["C 后继".to_string()],
            "C 必须留队"
        );
        assert_eq!(audit_count(&st), 0, "零出站 = 零审计");
        assert_eq!(
            barrier_of(&st, &sid).expect("屏障必须仍在"),
            before,
            "屏障逐字段不变（item/phase/epoch/boot/committed/pending/pid/updated_at）"
        );
    }

    // ==== R03-5：自动接力夹具纪律 —— 编译期强制 + 负例锁 ====
    //
    // R03-4 用「源码字符串扫描」（`include_str!("queue.rs")` + 大括号配平切函数体）
    // 检查用例是否显式声明完成证据。复审指出两个硬伤：
    // 1. 抓不到**阶段级**漏配：同一用例里事件臂用完成夹具、扫表臂用 `Unknown` 夹具，
    //    文本扫描看到一次 `sess_completed(` 就通过；
    // 2. 括号配平把注释/字符串里的花括号计入，误判随时可能发生。
    //
    // R03-5 改为**类型层强制**：自动接力驱动 [`drive_auto_relay`] 的签名里
    // `expected_termination: TurnTermination` 是**必填参数**（非 `Option`、无默认值），
    // 且驱动前会比对夹具实际证据——正例忘记声明是编译错误，声明错了当场 panic。
    // 源码扫描与 `extract_test_fn` 已整体删除（不再有文本匹配面）。
    //
    // 下面只保留一条**负例锁**：`Unknown` 证据 + 期望零出站时，injector 必须 0 次
    // 被调用（防止有人把负例改成「反正不会出站」的空测试）。

    /// **R03-5（测试严谨性 ③）：Claude 的 TTL 负例必须走生产读侧 `read_hook_events`。**
    ///
    /// R03-4 的负例（`r03r4_claude_stop_outside_ttl_is_not_completed`）先应用了 TTL 外
    /// 的 Stop，再**手工把证据复位成 `Unknown`**——等于用测试代码模拟「生产读不到」，
    /// 读侧 TTL 一旦被放宽，用例仍然绿（空测试）。
    ///
    /// 本条改成完整生产链：
    /// 1. 把 `now - 60` 的 Stop 事件文件写进**生产事件目录**
    ///    （`hook_listener::default_events_dir()`，与 helper 写侧同源）；
    /// 2. 调用**生产入口** `hooks::read_hook_events()`（内部 30s TTL 过滤）；
    /// 3. 断言该会话的事件**被丢弃**（读不到 → 无 Stop 可应用）；
    /// 4. 于是解析器给的 `Unknown` 不会被提升 → C 留队、零出站。
    ///
    /// 同目录另写一条 `now - 1` 的事件（不同会话 id）作为**读侧活性对照**：证明
    /// 「读不到」是 TTL 判定，不是目录/路径失效（否则本用例会因夹具错误而假绿）。
    ///
    /// hermetic 纪律：`cfg(test)` 构建下 `app_data_home()` 恒为进程私有临时目录
    /// （`TUVIS_HOME` 未设置时）——本用例断言事件目录落在 `temp_dir()` 之下，
    /// 绝不写真实 `~/.tuvis`。若有人用 `TUVIS_HOME` 跑 lib 测试，本断言会明确失败
    /// （而不是静默写到真实目录）。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r03r5_claude_stop_outside_ttl_uses_production_read() {
        use crate::monitor::hooks::HookEvent;
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        set_process_boot_for_test("boot-A");
        let pid = 8904;
        let sid = "sess-r03r5-ttl-outside";

        let events_dir = crate::monitor::hook_listener::default_events_dir();
        assert!(
            events_dir.starts_with(std::env::temp_dir()),
            "hermetic 纪律：lib 测试的事件目录必须在临时目录下（实际 {}）——\
             请勿在 lib 测试上设置 TUVIS_HOME",
            events_dir.display()
        );
        std::fs::create_dir_all(&events_dir).unwrap();
        let now = chrono::Utc::now().timestamp();
        let write_event = |name: &str, age: i64| {
            let body = format!(
                r#"{{"event":"Stop","session_id":"{name}","cwd":"/work/demo","ts":{},"last_event_at":"2026-09-20T00:00:00Z"}}"#,
                now - age
            );
            let path = events_dir.join(format!("{name}.json"));
            std::fs::write(&path, body).unwrap();
            path
        };
        // TTL 外（now - 60）：生产读侧必须丢弃
        let stale_path = write_event(sid, 60);
        // 活性对照（now - 1，另一会话）：必须被读出
        let fresh_sid = "sess-r03r5-ttl-inside";
        let fresh_path = write_event(fresh_sid, 1);

        let events = crate::monitor::hooks::read_hook_events();
        let read_ok = !events.contains_key(sid) && events.contains_key(fresh_sid);
        // 先清理夹具（无论断言结果如何都不留残留文件）
        let _ = std::fs::remove_file(&stale_path);
        let _ = std::fs::remove_file(&fresh_path);
        assert!(
            events.contains_key(fresh_sid),
            "读侧活性对照失败：TTL 内事件没被读出——目录/路径失效（夹具错误，不是 TTL 判定）"
        );
        assert!(
            !events.contains_key(sid),
            "TTL 外（now - 60）的 Stop 必须被生产读侧丢弃（read_hook_events 的 30s 过滤）"
        );
        assert!(read_ok);

        // 真实 claude JSONL 夹具（assistant 正文尾 → 解析器只给 Unknown）
        let tmp = tempfile::tempdir().unwrap();
        let jsonl = tmp.path().join("session.jsonl");
        std::fs::write(
            &jsonl,
            format!(
                concat!(
                    r#"{{"sessionId":"{sid}","cwd":"/work/demo","timestamp":"2026-01-01T00:00:00Z","#,
                    r#""type":"assistant","message":{{"role":"assistant","content":[{{"type":"text","text":"完成了"}}]}}}}"#
                ),
                sid = sid
            ),
        )
        .unwrap();
        let process = crate::adapter::AgentProcess {
            pid,
            cpu_usage: 0.0,
            cwd: Some(std::path::PathBuf::from("/work/demo")),
            exe: None,
            form: crate::session::ProcessForm::Cli,
        };
        let parsed = crate::monitor::claude_parser::parse_claude_jsonl_for_test(
            &jsonl,
            "/work/demo",
            &process,
        )
        .expect("真实 JSONL 夹具必须解析出会话");
        assert_eq!(parsed.id, sid, "会话 id 必须与事件文件键一致");
        assert_eq!(
            parsed.turn_termination,
            crate::session::TurnTermination::Unknown,
            "前置：解析器不给完成证据"
        );

        // 生产读侧没有该会话的事件 → 没有 Stop 可应用 → 证据保持 Unknown。
        // （不手工复位：`events.get` 为 None 就是生产路径的真实结果。）
        let mut session = parsed.clone();
        let mut grace = std::collections::HashMap::new();
        if let Some(ev) = events.get(sid) {
            crate::adapter::apply_hook_event_for_test(&mut session, ev, &mut grace, now);
        }
        assert_eq!(
            session.turn_termination,
            crate::session::TurnTermination::Unknown,
            "TTL 外的 Stop 读不到 → 证据仍是解析器的 Unknown（无手工复位）"
        );

        let fake = FakeInjector::ok();
        let (st, _b_id, _live) =
            seed_dispatched_b_awaiting_terminal(sid, vec![session], fake.clone());
        let before = barrier_of(&st, sid).expect("前置屏障必须存在");

        // 事件归属工具取自解析产物（claude）
        drive_auto_relay(&st, sid, crate::session::TurnTermination::Unknown).await;

        assert!(
            fake.recorded().is_empty(),
            "TTL 外 Stop 不产生完成证据 → C 正文 0 次（实际 {:?}）",
            fake.recorded()
        );
        assert_eq!(
            pending_contents(&st, sid),
            vec!["C 后继".to_string()],
            "C 必须留队（自动接力停用，用户可显式 send/jump）"
        );
        assert_eq!(audit_count(&st), 0, "零出站 = 零审计");
        assert_eq!(
            barrier_of(&st, sid).expect("屏障必须仍在"),
            before,
            "屏障逐字段不变"
        );
        // 显式引用 HookEvent 类型，确保上面 events.get 的类型契约不被误改
        let _: Option<&HookEvent> = events.get(sid);
    }

    /// **R03-5（测试严谨性 ② / Major A 未提交占位）：从 `committed = 0` 的占位出发，
    /// pid 不符的运行事件到达 → `committed` 仍 0、`pending_turn_epoch` 不变、phase 不变。**
    ///
    /// 与 `r03r4_running_event_pid_mismatch_does_not_advance_barrier` 的差别：那条从
    /// **已提交**（`committed = 1`）的屏障出发，只验 phase；本条从**占位预写**
    /// （`committed = 0`，正文尚未写入宿主）出发——这是 `mark_barrier_turn_started_conn`
    /// 的**另一个写点**（`pending_turn_epoch` 的 placeholder UPDATE）。若把 pid 校验
    /// 只加在「推进 phase」那段而漏掉 placeholder 那段，旧事件会借当前 pid 写下
    /// `pending_turn_epoch`，提交时（`commit_barrier_conn` 读它决定初始 phase）就会
    /// 把屏障直接推到 `awaiting_terminal` → 后继被提前派出。本用例钉住这个漏点。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r03r5_running_event_pid_mismatch_keeps_uncommitted_placeholder() {
        use crate::database::dao::inject_relay_barrier::{
            COMMITTED_PLACEHOLDER, PHASE_AWAITING_TURN_START,
        };
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        set_process_boot_for_test("boot-A");
        crate::adapter::scan_bus::set_scan_epoch_for_test(12);
        let sid = "s-r03r5-placeholder-pidmismatch";
        let store = crate::remote::pairing::DeviceStore::memory();
        reset_scope_state_for_test(&store);
        let (b_id, _c_id) = store.with(|c| (enq(c, sid, "B 已派"), enq(c, sid, "C 后继")));
        store
            .with(|c| c.execute("UPDATE inject_queue SET sent_at = 1 WHERE id = ?1", [b_id]))
            .unwrap();
        // 屏障只到「占位预写」：committed = 0、phase = awaiting_turn_start
        store
            .with(|c| {
                barrier::claim_barrier_placeholder_conn(
                    c, sid, b_id, "claude", 10, "boot-A", 8911, 1000,
                )
            })
            .unwrap();
        let before = store
            .with(|c| barrier::get_barrier_conn(c, sid))
            .expect("占位屏障必须存在");
        assert_eq!(
            before.committed, COMMITTED_PLACEHOLDER,
            "前置：占位预写（正文尚未提交）"
        );
        assert_eq!(
            before.phase, PHASE_AWAITING_TURN_START,
            "前置：等待回合起跑"
        );
        assert_eq!(before.pending_turn_epoch, None, "前置：尚无起跑证据");

        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess_completed(sid, SessionStatus::Idle, 8912)]);
        let mut st_plain = state_full_plain(live, fake.clone());
        st_plain.store = store.clone();
        let st = std::sync::Arc::new(st_plain);

        // 事件声称来自 pid 8912（屏障 target_pid 是 8911）→ 两个写点都必须拒绝
        let mut ev = transition(sid, "idle", "processing", 0, 12);
        ev.source_pid = 8912;
        feed_events_verbatim(&st, vec![ev]).await;

        let after = store
            .with(|c| barrier::get_barrier_conn(c, sid))
            .expect("占位屏障必须仍在");
        assert_eq!(
            after.committed, COMMITTED_PLACEHOLDER,
            "pid 不符的事件不得把占位提升为已提交"
        );
        assert_eq!(
            after.pending_turn_epoch, before.pending_turn_epoch,
            "pid 不符的事件不得写 pending_turn_epoch（否则提交时会把 phase 直接推到 awaiting_terminal）"
        );
        assert_eq!(
            after.phase, before.phase,
            "phase 必须不变（仍是 awaiting_turn_start）"
        );
        assert_eq!(after.updated_at, before.updated_at, "屏障行不得被改写");
        assert!(fake.recorded().is_empty(), "占位 + pid 不符 → 零出站");
    }

    /// **R03-5（测试严谨性 ①）：Codex 组合端到端 —— rollout 判 `Aborted` → 应用 `Stop`
    /// hook → 队列场景（B 已派发 + `awaiting_terminal`）→ C 正文 0、C 留队、屏障逐字段不变。**
    ///
    /// 这是「共享 Stop 不得覆盖 Codex 原生中止」（R03-4 Blocker B）的**完整生产链**：
    /// 真实 rollout 夹具（原生 `turn_aborted` 收尾）→ 真实解析器 → 真实
    /// `apply_hook_event_to_session`（codex 也注册 Stop）→ 三条自动路径。
    /// R03-4 只在 adapter 单元层验过 Stop 分支，没验过「解析→hook→队列」组合；
    /// 若有人把 Stop 的 `agent_type == Claude` 判据删掉，本用例当场红（C 被派出）。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r03r5_codex_rollout_aborted_with_stop_end_to_end_stays_queued() {
        use crate::monitor::hooks::HookEvent;
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        set_process_boot_for_test("boot-A");
        let pid = 8903;
        let tmp = tempfile::tempdir().unwrap();
        let rollout = tmp
            .path()
            .join("rollout-2026-09-06T13-40-16-01a0753b-4fa9-7ab1-a245-7972b9ef2e41.jsonl");
        // 真实 rollout 形态：session_meta → task_started → user → … → 原生 turn_aborted
        let lines = [
            r#"{"timestamp":"2026-09-06T05:40:24.228Z","ordinal":0,"type":"session_meta","payload":{"id":"codex-e2e-abort","cwd":"/work/demo"}}"#.to_string(),
            r#"{"timestamp":"2026-09-06T05:40:30.320Z","ordinal":1,"type":"event_msg","payload":{"type":"task_started","turn_id":"t1"}}"#.to_string(),
            r#"{"timestamp":"2026-09-06T05:40:31.000Z","ordinal":2,"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"同步到本地"}]}}"#.to_string(),
            r#"{"timestamp":"2026-09-06T05:40:32.000Z","ordinal":3,"type":"response_item","payload":{"type":"function_call","name":"shell","arguments":"{}","call_id":"c1"}}"#.to_string(),
            r#"{"timestamp":"2026-09-06T05:40:33.000Z","ordinal":4,"type":"event_msg","payload":{"type":"turn_aborted","turn_id":"t1","reason":"interrupted"}}"#.to_string(),
        ];
        std::fs::write(&rollout, lines.join("\n")).unwrap();

        let parsed = crate::monitor::codex_parser::parse_codex_jsonl_for_test(
            &rollout,
            crate::session::ProcessForm::Cli,
        )
        .expect("真实 rollout 夹具必须解析出会话");
        assert_eq!(
            parsed.turn_termination,
            crate::session::TurnTermination::Aborted,
            "前置：原生 turn_aborted 收尾 → Aborted（解析器事实）"
        );

        // 应用 codex 自己的 `Stop` hook（宿主宣告回合结束）——不得覆盖 Aborted
        let now = chrono::Utc::now().timestamp();
        let stop = HookEvent {
            event: "Stop".into(),
            ts: now - 1,
            last_event_at: String::new(),
            session_id: String::new(),
            tool_name: String::new(),
            tool_input: None,
            message: None,
        };
        let mut session = parsed.clone();
        session.pid = pid;
        let mut grace = std::collections::HashMap::new();
        crate::adapter::apply_hook_event_for_test(&mut session, &stop, &mut grace, now);
        assert_eq!(
            session.turn_termination,
            crate::session::TurnTermination::Aborted,
            "组合链：codex 的 Stop 不得把解析器的 Aborted 覆盖成 Completed"
        );

        let sid = session.id.clone();
        let fake = FakeInjector::ok();
        let (st, _b_id, _live) =
            seed_dispatched_b_awaiting_terminal(&sid, vec![session], fake.clone());
        let before = barrier_of(&st, &sid).expect("前置屏障必须存在");

        // 事件归属工具由 drive_auto_relay 从会话自身的 agent_type 派生（codex）
        let tool_id = drive_auto_relay(&st, &sid, crate::session::TurnTermination::Aborted).await;
        assert_eq!(tool_id, "codex", "事件归属必须取自解析产物");

        assert!(
            fake.recorded().is_empty(),
            "codex Aborted（Stop 不得覆盖）→ C 正文 0 次，实际 {:?}",
            fake.recorded()
        );
        assert_eq!(
            pending_contents(&st, &sid),
            vec!["C 后继".to_string()],
            "C 必须留队"
        );
        assert_eq!(audit_count(&st), 0, "零出站 = 零审计");
        assert_eq!(
            barrier_of(&st, &sid).expect("屏障必须仍在"),
            before,
            "屏障逐字段不变（item/phase/epoch/boot/committed/pending/pid/updated_at）"
        );
    }

    /// **R03-5 负例锁：`Unknown` 证据 → 自动路径零出站（injector 正文 0 次）。**
    ///
    /// 夹具显式声明 `Unknown`（`sess(...)` 的默认证据），驱动后断言：
    /// - injector 记录为空（`recorded()` 0 条 = 正文 0 次）；
    /// - C 留队、零审计。
    ///
    /// 若有人给 `Unknown` 加「颜色即完成」的隐式晋升，本用例当场红。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r03r5_unknown_termination_never_dispatches_successor() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        set_process_boot_for_test("boot-A");
        let sid = "s-r03r5-unknown-negative";
        let fake = FakeInjector::ok();
        let (st, _b_id, _live) = seed_dispatched_b_awaiting_terminal(
            sid,
            vec![sess(sid, SessionStatus::Idle, 8901)],
            fake.clone(),
        );
        assert_eq!(
            st.fresh_session_source()
                .sessions
                .into_iter()
                .find(|s| s.id == sid)
                .unwrap()
                .turn_termination,
            crate::session::TurnTermination::Unknown,
            "前置：夹具刻意不带完成证据（负例）"
        );

        drive_auto_relay(&st, sid, crate::session::TurnTermination::Unknown).await;

        assert!(
            fake.recorded().is_empty(),
            "Unknown 证据必须零出站（injector 正文 0 次），实际 {:?}",
            fake.recorded()
        );
        assert_eq!(
            pending_contents(&st, sid),
            vec!["C 后继".to_string()],
            "C 必须留队"
        );
        assert_eq!(audit_count(&st), 0, "零出站 = 零审计");
    }

    // ==== R03-6（情形 B）：Kimi 自动接力整体停用 ====
    //
    // 决定依据 = 真实 wire 只读普查（详见 task-3-report-r6.md 第一节）：四类回合
    // 边界条目的 `turnId` 可用性不满足情形 A 前提（turn.prompt 194/207 缺失、
    // turn.steer 15/15 缺失、turn.cancel 14/14 缺失）。没有回合身份 → 行序归属
    // 不可证 → Kimi `turn_termination` 恒 `Unknown` → 自动接力永不启动。
    // 显式 send/jump 不走本判据，不受影响。

    /// **R03-6 必做测试 ②：真实 wire 夹具 → Kimi 自动接力永不启动。**
    ///
    /// 夹具用**真实轮尾形态**（`step.end(end_turn) → agent.message.appended →
    /// agent.turn.ended → turn.ended(completed)`，逐字取本机 wire 的字段集合），
    /// 即 R03-5 曾判 `Completed` 的那一组。情形 B 下它必须解析成 `Unknown`：
    ///
    /// - 解析层：`turn_termination == Unknown`（无回合身份 → 无终态证据）；
    /// - 队列层：三条自动路径（事件臂 / 扫表 / 启动对账）全部不派 C；
    /// - 副作用面：injector 正文 0 次、C 留队、零审计、屏障逐字段不变。
    ///
    /// 这是「停用面」的端到端证据：不是「颜色 → 证据」的隐式晋升被堵，而是
    /// **Kimi 这整条自动接力都不再有可放行的证据形态**。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r03r6_kimi_auto_relay_never_fires_without_turn_identity() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        set_process_boot_for_test("boot-A");
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("kimi-home-r03r6-no-identity-e2e");
        let session_dir = home
            .join("sessions")
            .join("wd_demo_0123456789ab")
            .join("session_55555555-5555-5555-5555-555555555555");
        std::fs::create_dir_all(session_dir.join("agents").join("main")).unwrap();
        std::fs::write(
            session_dir.join("state.json"),
            r#"{"title":"E2E No Turn Identity","createdAt":1754000000000,"updatedAt":1754000060000}"#,
        )
        .unwrap();
        // 真实 v0.39.x 轮尾（R03-5 曾据此恢复 11/14）；turn.prompt 刻意不带 turnId
        // ——这正是普查里 194/207 的多数形态。
        std::fs::write(
            session_dir.join("agents").join("main").join("wire.jsonl"),
            [
                r#"{"type":"turn.prompt","input":[{"type":"text","text":"hi"}],"time":1782300900000}"#,
                r#"{"type":"context.append_loop_event","event":{"type":"step.begin"},"time":1782300901000}"#,
                r#"{"type":"context.append_loop_event","event":{"type":"content.part","part":{"type":"text","text":"done"}},"time":1782300901300}"#,
                r#"{"type":"context.append_loop_event","event":{"type":"step.end","finishReason":"end_turn"},"time":1782300901400}"#,
                r#"{"type":"agent.message.appended","message":{"message":{"role":"assistant","content":[{"type":"text","text":"done"}],"toolCalls":[]}},"time":1782300901500}"#,
                r#"{"type":"agent.turn.ended","turnId":1,"outcome":"done","time":1782300901600}"#,
                r#"{"type":"turn.ended","agentId":"main","turnId":1,"reason":"completed","durationMs":1600,"time":1782300901700}"#,
                r#"{"type":"token_counting.turn_recorded","time":1782300901800}"#,
            ]
            .join("\n"),
        )
        .unwrap();
        std::fs::write(
            home.join("session_index.jsonl"),
            format!(
                "{}\n",
                serde_json::json!({
                    "sessionId": "55555555-5555-5555-5555-555555555555",
                    "sessionDir": session_dir.to_string_lossy(),
                    "workDir": "/work/demo",
                })
            ),
        )
        .unwrap();

        let parsed = {
            let _guard = crate::monitor::kimi_parser::HOME_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            std::env::set_var("KIMI_CODE_HOME", &home);
            let out =
                crate::monitor::kimi_parser::get_kimi_sessions(&[crate::adapter::AgentProcess {
                    pid: 8908,
                    cpu_usage: 0.0,
                    cwd: Some(std::path::PathBuf::from("/work/demo")),
                    exe: None,
                    form: crate::session::ProcessForm::Cli,
                }]);
            std::env::remove_var("KIMI_CODE_HOME");
            out
        };
        assert_eq!(parsed.len(), 1, "真实 wire 夹具必须解析出一张卡");
        let sid = parsed[0].id.clone();
        assert_eq!(
            parsed[0].status,
            SessionStatus::Idle,
            "前提：颜色仍是 Idle（监控语义不变）"
        );
        assert_eq!(
            parsed[0].turn_termination,
            crate::session::TurnTermination::Unknown,
            "情形 B：Kimi 无可靠回合身份 → 解析产物证据恒 Unknown（真实轮尾也不例外）"
        );

        let fake = FakeInjector::ok();
        let (st, _b_id, _live) = seed_dispatched_b_awaiting_terminal(&sid, parsed, fake.clone());
        let before = barrier_of(&st, &sid).expect("前置屏障必须存在");

        // 三条自动路径各驱动一次；显式声明 Unknown（编译期强制，与解析产物一致）
        let tool_id = drive_auto_relay(&st, &sid, crate::session::TurnTermination::Unknown).await;
        assert_eq!(tool_id, "kimi", "事件归属必须取自解析产物（kimi）");

        assert!(
            fake.recorded().is_empty(),
            "情形 B：Kimi 无回合身份 → 自动接力永不启动（正文 0 次），实际 {:?}",
            fake.recorded()
        );
        assert_eq!(
            pending_contents(&st, &sid),
            vec!["C 后继".to_string()],
            "C 必须留队"
        );
        assert_eq!(audit_count(&st), 0, "零出站 = 零审计");
        assert_eq!(
            barrier_of(&st, &sid).expect("屏障必须仍在"),
            before,
            "屏障逐字段不变（item/phase/epoch/boot/committed/pending/pid/updated_at）"
        );
    }

    fn seed_followup_dispatched_b(
        sid: &str,
        pid: u32,
    ) -> (
        std::sync::Arc<crate::remote::server::RemoteState>,
        std::sync::Arc<FakeInjector>,
        LiveSessions,
        i64,
        i64,
    ) {
        let live = live_sessions(vec![sess_completed(sid, SessionStatus::Idle, pid)]);
        let fake = FakeInjector::ok();
        let st = std::sync::Arc::new(state_full_relay(live.clone(), fake.clone()));
        let (b_id, c_id) = st.store.with(|c| (enq(c, sid, "B"), enq(c, sid, "C")));
        assert_eq!(flush_one_auto(&st, sid), FlushOutcome::Sent);
        assert_eq!(fake.recorded(), vec![(pid, "B".to_owned())]);
        let barrier = barrier_of(&st, sid).expect("B 的持久屏障");
        assert_eq!(barrier.item_id, b_id);
        (st, fake, live, b_id, c_id)
    }

    /// B 已起跑但取消；随后同 PID 的人工 X 正常完成。X 不是 B，绝不能放 C。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r02_cancelled_b_then_manual_x_same_pid_never_relays_c() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        set_process_boot_for_test("boot-followup-a");
        crate::adapter::scan_bus::set_scan_epoch_for_test(10);
        let sid = "s-followup-cancel-x";
        let pid = 9101;
        let (st, fake, live, b_id, _c_id) = seed_followup_dispatched_b(sid, pid);

        set_status(&live, sid, SessionStatus::Processing);
        let running = snapshot_of(&live).sessions.remove(0);
        let mut observation =
            fixture_observation(&running, "fixture-turn-B", Some(b_id.to_string()));
        observation.input_writable = None;
        crate::adapter::scan_bus::set_relay_observation_for_test(observation);
        feed_events(&st, vec![transition(sid, "idle", "processing", 0, 11)]).await;
        assert_eq!(
            barrier_of(&st, sid).unwrap().phase,
            barrier::PHASE_AWAITING_TERMINAL
        );

        set_status(&live, sid, SessionStatus::Idle);
        set_termination(&live, sid, crate::session::TurnTermination::Aborted);
        assert_eq!(flush_one_auto(&st, sid), FlushOutcome::Deferred);
        assert_eq!(fake.recorded(), vec![(pid, "B".to_owned())]);

        // 同 PID、同会话的人工 X 有自己的 turn，且没有 B 的 dispatch 关联。
        set_status_completed(&live, sid, SessionStatus::Idle);
        let manual = snapshot_of(&live).sessions.remove(0);
        crate::adapter::scan_bus::set_relay_observation_for_test(fixture_observation(
            &manual,
            "fixture-turn-manual-X",
            None,
        ));
        assert_eq!(flush_one_auto(&st, sid), FlushOutcome::Deferred);
        sweep_if_pending(&st);
        reconcile_once(&st);
        assert_eq!(
            fake.recorded(),
            vec![(pid, "B".to_owned())],
            "人工 X 的 Completed 不得替取消的 B 放 C"
        );
        assert_eq!(pending_contents(&st, sid), vec!["C".to_owned()]);
    }

    /// 同库重启后的第一张 B 终帧可直接核对并放 C，不需要合成运行边沿。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r02_restart_first_frame_b_terminal_with_origin_relays_once() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        set_process_boot_for_test("boot-followup-a");
        crate::adapter::scan_bus::set_scan_epoch_for_test(10);
        let sid = "s-followup-first-b";
        let pid = 9102;
        let (st, fake, live, b_id, c_id) = seed_followup_dispatched_b(sid, pid);
        let store = st.store.clone();
        drop(st);

        set_process_boot_for_test("boot-followup-b");
        crate::adapter::scan_bus::set_scan_epoch_for_test(1);
        let terminal = snapshot_of(&live).sessions.remove(0);
        crate::adapter::scan_bus::set_relay_observation_for_test(fixture_observation(
            &terminal,
            "fixture-turn-B-first-frame",
            Some(b_id.to_string()),
        ));
        let restarted = std::sync::Arc::new(restart_like(store, live, fake.clone()));
        reconcile_once(&restarted);
        assert_eq!(
            fake.recorded(),
            vec![(pid, "B".to_owned()), (pid, "C".to_owned())],
            "首帧具备 B 的 turn + dispatch 关联即可推进并只放 C 一次"
        );
        assert_eq!(barrier_of(&restarted, sid).unwrap().item_id, c_id);
        sweep_if_pending(&restarted);
        reconcile_once(&restarted);
        assert_eq!(fake.recorded().len(), 2, "重复对账不得合发或重发");
    }

    /// 首帧只有同 PID 的 X，没有 B 的 dispatch 关联；即使 Completed 也不得推进。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r02_restart_first_frame_same_pid_without_b_origin_stays_blocked() {
        let _scan_guard = crate::adapter::scan_bus::test_guard();
        set_process_boot_for_test("boot-followup-a");
        crate::adapter::scan_bus::set_scan_epoch_for_test(10);
        let sid = "s-followup-first-x";
        let pid = 9103;
        let (st, fake, live, _b_id, _c_id) = seed_followup_dispatched_b(sid, pid);
        let store = st.store.clone();
        drop(st);

        set_process_boot_for_test("boot-followup-b");
        crate::adapter::scan_bus::set_scan_epoch_for_test(1);
        set_status(&live, sid, SessionStatus::Processing);
        let running = snapshot_of(&live).sessions.remove(0);
        let mut observation = fixture_observation(&running, "fixture-turn-X", None);
        observation.input_writable = None;
        crate::adapter::scan_bus::set_relay_observation_for_test(observation);
        let restarted = std::sync::Arc::new(restart_like(store, live.clone(), fake.clone()));
        let mut event = transition(sid, "idle", "processing", 0, 1);
        event.source_pid = pid;
        feed_events_verbatim(&restarted, vec![event]).await;
        set_status_completed(&live, sid, SessionStatus::Idle);
        reconcile_once(&restarted);
        sweep_if_pending(&restarted);
        assert_eq!(
            fake.recorded(),
            vec![(pid, "B".to_owned())],
            "PID 相同不能代替 B 的 dispatch 关联"
        );
        assert_eq!(pending_contents(&restarted, sid), vec!["C".to_owned()]);
        assert_eq!(
            barrier_of(&restarted, sid).unwrap().phase,
            barrier::PHASE_AWAITING_TURN_START
        );
    }

    #[test]
    fn r03_read_screen_none_is_not_input_ready() {
        assert_eq!(
            natural_terminal_evidence(
                &SessionStatus::Idle,
                None,
                crate::session::TurnTermination::Completed,
            ),
            NaturalTerminal::Undeterminable,
            "读屏失败不是确认可输入"
        );
        let sid = "s-followup-screen-none";
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess_completed(sid, SessionStatus::Idle, 9201)]);
        let st = std::sync::Arc::new(state_full_unavailable(live, fake.clone()));
        st.store.with(|c| {
            enq(c, sid, "B");
            enq(c, sid, "C");
        });
        assert_eq!(flush_one_auto(&st, sid), FlushOutcome::Deferred);
        assert!(fake.recorded().is_empty());
        assert_eq!(
            pending_contents(&st, sid),
            vec!["B".to_owned(), "C".to_owned()]
        );
    }

    #[test]
    fn r03_writable_must_be_explicitly_true() {
        let sid = "s-followup-writable-none";
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess_completed(sid, SessionStatus::Idle, 9202)]);
        let session = snapshot_of(&live).sessions.remove(0);
        let mut observation = fixture_observation(&session, "fixture-turn-A", None);
        observation.input_writable = None;
        crate::adapter::scan_bus::set_relay_observation_for_test(observation);
        let st = std::sync::Arc::new(state_full_relay(live, fake.clone()));
        st.store.with(|c| {
            enq(c, sid, "B");
            enq(c, sid, "C");
        });
        assert_eq!(flush_one_auto(&st, sid), FlushOutcome::Deferred);
        assert!(fake.recorded().is_empty());
        assert_eq!(
            pending_contents(&st, sid),
            vec!["B".to_owned(), "C".to_owned()]
        );
    }

    /// 第一次复核通过后、正文写入前的第二次自动专用复核发现失败终态：零出站。
    #[test]
    fn r03_second_auto_recheck_after_claim_blocks_drifted_terminal() {
        let sid = "s-followup-second-check";
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess_completed(sid, SessionStatus::Idle, 9203)]);
        let mut st = state_full_relay(live.clone(), fake.clone());
        let fresh_live = live.clone();
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let fresh_calls = calls.clone();
        st.fresh_session_snapshot = Box::new(move |_| {
            let call = fresh_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if call > 0 {
                set_termination(&fresh_live, sid, crate::session::TurnTermination::Failed);
            }
            crate::adapter::scan_bus::FreshSnapshot::from(snapshot_of(&fresh_live))
        });
        let st = std::sync::Arc::new(st);
        st.store.with(|c| {
            enq(c, sid, "B");
            enq(c, sid, "C");
        });
        assert_eq!(flush_one_auto(&st, sid), FlushOutcome::Deferred);
        assert!(fake.recorded().is_empty(), "漂移后正文必须零出站");
        assert!(calls.load(std::sync::atomic::Ordering::SeqCst) >= 2);
        assert_eq!(
            pending_contents(&st, sid),
            vec!["B".to_owned(), "C".to_owned()]
        );
    }

    /// 第二次复核的瞬时屏读失败发生在任何正文/按键之前，不能消费同一前序终态。
    /// 屏读恢复后，同一前序自然完成仍应只派队首 B，C 继续等待 B 的真实回合。
    #[test]
    fn r03_second_auto_recheck_transient_screen_failure_recovers_same_turn_fifo() {
        let sid = "s-followup-second-transient-screen";
        let pid = 9205;
        let fake = FakeInjector::ok();
        // 完成证据由夹具显式声明；整段测试保持同一个前序 turn A。
        let live = live_sessions(vec![sess_completed(sid, SessionStatus::Idle, pid)]);
        let mut st = state_full_relay(live, fake.clone());
        let b_id = st.store.with(|c| {
            let b = enq(c, sid, "B");
            enq(c, sid, "C");
            b
        });
        let store = st.store.clone();
        let probes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let probe_calls = probes.clone();
        st.dialog_probe = std::sync::Arc::new(move |_, _| {
            match probe_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                0 => Some(Vec::new()), // 第一次复核：同一前序 A 自然完成，允许认领。
                1 => {
                    // 第二次复核时本次 reservation 仍归自己；只有屏读瞬时失败。
                    let row =
                        store.with(|conn| inject_queue::get_conn(conn, b_id).expect("B 行仍在"));
                    assert!(row.dispatch_reserved_at.is_some());
                    assert!(row
                        .dispatch_token
                        .as_deref()
                        .is_some_and(|token| !token.is_empty()));
                    None
                }
                _ => Some(Vec::new()), // 后续屏读恢复；turn/channel/origin 均未改变。
            }
        });
        let st = std::sync::Arc::new(st);
        let previous = crate::adapter::scan_bus::relay_observation_for_test(sid, "claude")
            .expect("前序 A 的宿主观察");
        assert_eq!(previous.origin_action_id, None);

        assert_eq!(flush_one_auto(&st, sid), FlushOutcome::Deferred);
        assert_eq!(probes.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert!(fake.recorded().is_empty(), "第二次复核失败必须零出站");
        assert_eq!(
            pending_contents(&st, sid),
            vec!["B".to_owned(), "C".to_owned()]
        );
        let released = st
            .store
            .with(|conn| inject_queue::get_conn(conn, b_id).expect("B 行仍在"));
        assert_eq!(released.dispatch_reserved_at, None);
        assert_eq!(released.dispatch_token, None);
        assert!(
            barrier_of(&st, sid).is_none(),
            "零写入的瞬时 Deferred 不得留下不可能出现 B turn 的屏障"
        );

        // 不合成新 turn，也不伪造 B 的 dispatch 关联：同一 A 恢复后重新评估并派 B。
        let recovered = crate::adapter::scan_bus::relay_observation_for_test(sid, "claude")
            .expect("恢复后的宿主观察");
        assert_eq!(recovered.turn_id, previous.turn_id);
        assert_eq!(recovered.channel, previous.channel);
        assert_eq!(recovered.origin_action_id, previous.origin_action_id);
        assert_eq!(flush_one_auto(&st, sid), FlushOutcome::Sent);
        assert_eq!(fake.recorded(), vec![(pid, "B".to_owned())]);
        assert_eq!(pending_contents(&st, sid), vec!["C".to_owned()]);

        // 仍未出现携带 B dispatch_action_id 的 turn，重复唤醒不能越过 B 派 C。
        assert_eq!(flush_one_auto(&st, sid), FlushOutcome::Deferred);
        sweep_if_pending(&st);
        assert_eq!(fake.recorded(), vec![(pid, "B".to_owned())]);
        assert_eq!(pending_contents(&st, sid), vec!["C".to_owned()]);
    }

    #[test]
    fn r03_second_recheck_cas_loss_does_not_clear_other_reservation() {
        let sid = "s-followup-second-cas";
        let fake = FakeInjector::ok();
        let live = live_sessions(vec![sess_completed(sid, SessionStatus::Idle, 9204)]);
        let mut st = state_full_relay(live.clone(), fake.clone());
        let store = st.store.clone();
        let fresh_live = live.clone();
        st.fresh_session_snapshot = Box::new(move |_| {
            store.with(|conn| {
                // 第一次 fresh 在 reserve 之前；第二次 fresh 模拟他人已接管同一行。
                static CALLS: std::sync::atomic::AtomicUsize =
                    std::sync::atomic::AtomicUsize::new(0);
                if CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst) > 0 {
                    conn.execute(
                        "UPDATE inject_queue SET dispatch_reserved_at = 222, dispatch_token = 'other-owner' WHERE session_id = 's-followup-second-cas'",
                        [],
                    )
                    .unwrap();
                }
            });
            crate::adapter::scan_bus::FreshSnapshot::from(snapshot_of(&fresh_live))
        });
        let st = std::sync::Arc::new(st);
        let b_id = st.store.with(|c| {
            let b = enq(c, sid, "B");
            enq(c, sid, "C");
            b
        });
        assert_eq!(flush_one_auto(&st, sid), FlushOutcome::Deferred);
        assert!(fake.recorded().is_empty());
        let row = st
            .store
            .with(|conn| inject_queue::get_conn(conn, b_id).expect("B 行"));
        assert_eq!(row.dispatch_reserved_at, Some(222));
        assert_eq!(row.dispatch_token.as_deref(), Some("other-owner"));
        let barrier = barrier_of(&st, sid).expect("他人屏障占位");
        assert_eq!(barrier.item_id, b_id);
        assert_eq!(
            barrier.committed,
            barrier::COMMITTED_PLACEHOLDER,
            "CAS 输家不得把他人占位提升为已消费"
        );
    }
}
