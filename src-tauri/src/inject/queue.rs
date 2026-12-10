//! 状态门控队列（W2，裁决 12 / 可输入态口径）：黄入队；会话回到可输入态
//! （红·等待 / 绿·完成空闲——agent 把光标交回输入框的任何时刻）逐条 flush；
//! 一次一条，等下一可输入态 = 单会话串行。红·中断（快照中会话消失）不 flush，挂起明示。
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
//! ## 已知缺口：队列放行路径**无对话框在场守卫**（丁T3 F4-3 登记，本批不做）
//!
//! **缺口内容**：丁T3 §2.7 的「对话框在场 = 控制类注入红线」只落在
//! `remote::api::session_mode_switch`（模式切换的两路）——**本模块的 flush 路径
//! 与 `remote::api::session_queue_jump`（立即发送）都没有屏读守卫**。两条路径都在
//! 会话回到可输入态时投递（[`is_input_ready`] 含 `Waiting`），而**对话框在场时状态
//! 同样可能是 Waiting** → 排队中的普通消息会被打进对话框：
//!
//! - `flush_one` / [`try_flush`]（跳转变闲事件臂放行、60s 周期兜底放行、端点直发）；
//! - `session_queue_jump`（用户点「立即发送」——插队语义，jump=true）；
//! - 前端 `MessageComposer.handleJump` 也不经 `probeCardPresence`（只覆盖了
//!   `handleSend` 的直发路径）。
//!
//! **后果面**：与问题 6 同源（自由文本被 TUI 读成选项）——多选对话框下 Enter =
//! 切换高亮项；审批对话框下可能被读成选项（kimi 误批准）。区别是这条路径的触发
//! 条件是「先入队，等终端恰好进入对话框态」——比 T3 修掉的「当场直发」概率低，
//! 但同样可达（实机 17:36-38 的审计表里就有排队项落进待决对话框的痕迹形态）。
//!
//! **为什么本批不做（不越任务书）**：T3 任务书把守卫圈在「控制类注入（模式切换 /
//! 斜杠命令）」——队列放行是**用户消息**路径，把它一并加守卫会改动 flush 主链路的
//! 行为（投递前多一次阻塞屏读、失败/降级语义要重新定义、`queueOnly` 与「修改重发」
//! 的排期语义都会受影响），属独立一条安全线，应单独立项而不是夹带。
//!
//! **下批收口点（三处，按依赖序）**：
//! 1. `try_flush` / `flush_one`：注入前经 `RemoteState.dialog_probe` 判在场，在场 →
//!    不投递且**不消费队首**（行保持 pending，等对话框被处理后的下一个可输入态
//!    ——复用既有 `Deferred` 语义即可，不需新 FlushOutcome 变体）；需先定义「连续
//!    N 次被守卫拦住」的可见性（否则队列静默卡住）；
//! 2. `session_queue_jump`：同门（jump 是插队，绕过 is_running 但不该绕过对话框）；
//! 3. 前端 `handleJump`：与 `handleSend` 共用 `probeCardPresence`（提示条 + 拦截回执）。
//!
//! 测试策略（零接触真实 ~/.tuvis）：`flush_one` 的 DB 依赖经 `RemoteState.store`
//! （生产 = `DeviceStore::Global` 即全局 DB 同锁同连接；测试 = 内存库，端点测试
//! 不触真实目录），单测另可拆分内核 [`try_flush`]（快照复核 + 注入 + A1 确认，
//! 零 DB）+ `settle`（落账 + 审计，conn 显式注入内存库）直接驱动；两者的组合即
//! `flush_one` 全部行为，组合本身仅 10 行取件/落账薄壳。

use crate::database::dao::inject_queue::{self, QueueRow};
use crate::inject::engine::{InjectAction, WriteEvidence};
use crate::session::SessionStatus;

/// 本轮 attempt 的持久认领句柄（Task 7a）：结算必须使用**认领时生成的同一
/// queue_id + token**，不得在结算时重读一个新 token。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DispatchClaim {
    /// 未取得任何持久认领（前置检查失败/无待发）。
    None,
    /// managed OpenCode：仲裁行 reserved → dispatching。
    Legacy,
    /// OpenCode 显式 no_id / 其他 CLI：inject_queue 行 compat CAS。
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

/// 可输入三态（红·等待 / 绿·完成空闲）：flush 逐条消费队首
pub fn is_input_ready(status: &SessionStatus) -> bool {
    matches!(
        status,
        SessionStatus::Waiting | SessionStatus::Idle | SessionStatus::Finished
    )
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

/// 单次投递结论（[`try_flush`] 的产出，`settle` 按此落账；P1-4 起同时是投递内核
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
    /// 不冒充成功也不冒充失败）。**不提供重试**（TUI 那份无法撤回，重试 = 双发）
    Submitted,
    /// 注入失败或 A1 确认失败（滞留 + 补回车失败 / 补回车后 3s 仍未见戳——真失败，
    /// D7/T3 后「非滞留」不再归本态）：mark_failed + 审计（action=fail,
    /// result=failed:e）——防重警示文案保留，重试由用户判断
    Failed(String),
    /// **投递中止**（批次戊 E1① 撤回窗口防护）：插队屏读等回合停后，composer 输入行
    /// 留有疑似被撤回的消息（判据 [`crate::inject::confirm::claude_input_line_has_residue`]）
    /// → **不注入正文**（注入会与残留拼接——A1 危害：两条消息并作一条发出），
    /// 行 mark_failed 退出 pending（防 flush 循环对同一残留态重投）、审计
    /// （action=jump/flush, result=aborted:<原因>）。载荷=中止原因短语（不含
    /// 「未投递」前缀，回执文案由端点统一拼接——单一措辞出口）。
    /// **不自动清空输入行**（claude 清空键未实测，spec §5 保守中止），请用户人工确认。
    NotDelivered(String),
    /// 快照中无此会话（红·中断挂起，W2）：不消费不落账
    Suspended,
    /// 仍在运行且非插队：不消费不落账（等下个可输入态事件）。[`flush_one`] 无
    /// pending 时亦归本态（编排裁决：无可投递亦非失败，与黄态同形——端点按 queued
    /// 回执，不谎报 delivered 也不误报失败）
    Deferred,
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
/// **消费面（R2 复评后收窄）**：生产路径统一经 `try_flush_attempt`（`flush_one_reporting_inner`
/// / `flush_given_reporting_locked` 持有完整 attempt 句柄做结算；屏源模式参数化见
/// [`TurnStopMode`]）——本壳只剩单测直调内核时用（`#[cfg(test)]`）。保留而非删除，
/// 是因为既有 4 条 `interrupt_jump_*` 测试的语义要靠它原样钉住（默认生产屏源）。
#[cfg(test)]
pub(crate) fn try_flush(
    st: &crate::remote::server::RemoteState,
    item: &QueueRow,
    jump: bool,
) -> FlushOutcome {
    try_flush_with(st, item, jump, None, TurnStopMode::Production)
}

/// 变体：直发确认轮询窗可覆盖（质量评审 Important 1——测试小超时入口，保持套件
/// 无 5s 级慢测；`None` = 按族规格）。仅影响直发确认的轮询窗，注入行为与插队路径
/// 不受影响。**仅单测使用**（生产结算必须持有 `try_flush_attempt` 的 claim/证据）。
#[cfg(test)]
pub(crate) fn try_flush_with(
    st: &crate::remote::server::RemoteState,
    item: &QueueRow,
    jump: bool,
    confirm_timeout_override: Option<u64>,
    turn_stop_mode: TurnStopMode,
) -> FlushOutcome {
    try_flush_attempt(st, item, jump, confirm_timeout_override, turn_stop_mode).outcome
}

/// 完整 attempt 内核：返回值同时携带持久认领与整次写入证据，生产结算必须消费
/// 同一份 claim/token（不得在结算时重读）。
pub(crate) fn try_flush_attempt(
    st: &crate::remote::server::RemoteState,
    item: &QueueRow,
    jump: bool,
    confirm_timeout_override: Option<u64>,
    turn_stop_mode: TurnStopMode,
) -> FlushAttempt {
    if item.agent_type == "opencode" {
        return FlushAttempt::deferred(DispatchClaim::None);
    }
    // 会话 id 只在工具内唯一（watcher/dedup 同口径）：必须按 (tool, id) 复合匹配，
    // 跨工具撞 id 时裸 id 匹配会向错误会话的 pid 注入
    // 动作路径：取新鲜快照（龄超窗补扫并等待），绝不按陈旧快照的会话定位去投递
    let Some(session) = (st.fresh_session_source)()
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
    if is_running(&session.status) && !jump {
        return FlushAttempt::deferred(DispatchClaim::None);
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
        return FlushAttempt::deferred(DispatchClaim::None);
    }
    // Task 7a：认领前确认仍有终端候选，并避开正在显示的对话框。
    // 探针不可用时保持既有降级语义；命中对话框时不写正文或按键。
    if item.agent_type == "opencode" {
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
    }
    // Task 7a：OpenCode 旧路恢复失败时，OpenCode 行不得认领/派发；其他 CLI 仍按
    // 自身 compat CAS 处理，同 SID 不被 OpenCode 冻结项误挡。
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
    // - 其它 CLI：不进入本认领协议（HEAD 无 claim），直接按原路径投递/结算；
    //   OpenCode 仲裁表缺失/损坏不得阻断它们。
    let claim = if item.agent_type == "opencode" {
        if item.identity_source == "managed" {
            use crate::database::dao::opencode_action_arbitration::QueueClaim;
            match st.store.with(|conn| {
                crate::database::dao::opencode_action_arbitration::claim_legacy_for_queue(
                    conn, item.id,
                )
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
        }
    } else {
        DispatchClaim::None
    };
    if item.agent_type == "opencode" && claim == DispatchClaim::None {
        return FlushAttempt::deferred(DispatchClaim::None);
    }
    // 整次 attempt 的结构化写入证据：初始零写入；任何注入调用 Ok 或返回
    // MayHaveWritten 后，后续失败一律不得再按 not_sent 结算。
    let mut write_evidence = WriteEvidence::None;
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
    // **降级（best-effort，语义未变）**：Esc 注入失败 / 等回合停超时**仍继续投递
    // 正文**——不因为中断不成功就丢弃用户消息（正文注入另有 backpressure 与确认
    // 层兜底）。**但回执不再冒充成功**：超时未停 → `Submitted`（已投递未确认，
    // 中性）而不是 `Sent`——那正是本 bug 的形态（消息可能落在旧回合队列里）。
    let seq = crate::inject::mode::jump_sequence(&item.agent_type);
    // Esc 前置门：仅「运行中 + jump + 工具需要 Esc 前置」的两家（claude/opencode）；
    // codex 的 Esc 在投递尾部（DraftTabThenEsc），kimi/未知无 Esc（QueueOnly）
    let esc_first = jump
        && is_running(&session.status)
        && crate::inject::mode::supports_interrupt(&item.agent_type)
        && matches!(
            seq,
            crate::inject::mode::JumpSequence::EscInterruptThenText
                | crate::inject::mode::JumpSequence::EscThenText
        );
    // 等回合停的结论（三态）；`NotApplicable` = 本路径不需要等（不发 Esc / 无判据）
    let mut turn_stop = crate::inject::confirm::TurnStopWait::NotApplicable;
    // 等回合停期间读到的**最后一帧屏**（撤回窗口防护的判据面；仅 Stopped 态消费）
    let mut last_frame: Option<Vec<String>> = None;
    if esc_first {
        if item.agent_type == "opencode" {
            // OpenCode 旧终端路径：用结构化写入证据守住 D20 冲突面。
            match record_inject_result(
                &mut write_evidence,
                st.injector.inject_action_evidence(
                    session.pid,
                    InjectAction::Key {
                        key: "esc",
                        spec: &spec,
                    },
                ),
            ) {
                Ok(()) => {
                    // opencode：词典 §4 无忙态串判据 → 无判据可轮询（D20 轮询的对象
                    // 是「判据本身」，没有判据就没有轮询，也不得以固定睡眠替代）。
                    // Esc→投递的时序竞态属未测面（#[ignore] 实机首测面），如实落台账
                }
                Err(e) => {
                    // 架构裁决（2026-12-03）：OpenCode 旧终端「Esc 未确认仍写正文」
                    // 与总纲 D20 冲突。该操作不得由本任务改变或放行——Esc 一旦
                    // 可能已写入，立即独立阻断整次 attempt（不再发正文/后续键），
                    // 保留同一 token 交 unknown 结算；不修改总纲。
                    if write_evidence == WriteEvidence::MayHaveWritten {
                        log::warn!(
                            "插队 Esc 可能已写入但结果失败（pid={}: {e}）——D20 冲突面独立阻断，不再注入正文",
                            session.pid
                        );
                        return FlushAttempt {
                            outcome: FlushOutcome::Failed(e),
                            claim,
                            write_evidence,
                        };
                    }
                    log::warn!(
                        "插队 Esc 明确零写入失败（pid={}: {e}）——按既有降级继续投递正文",
                        session.pid
                    );
                }
            }
        } else {
            // 非 OpenCode：恢复 HEAD 原键序与失败语义（Esc 失败仅告警后继续）；
            // 不把 OpenCode 的 token/证据协议套到其它 CLI。
            match st
                .injector
                .locate_and_send_key_spec(session.pid, "esc", &spec)
            {
                Ok(()) => {
                    if matches!(seq, crate::inject::mode::JumpSequence::EscInterruptThenText) {
                        // claude：中断异步生效——**屏读轮询等「回合已停」的判据本身**
                        // （忙态串消失，D20(a) 命中即停 / (b) 有界且超时如实）。
                        // 超时/屏读不可用都继续投递（best-effort，不阻塞用户消息），
                        // 但结论传下去——回执据此降级为 Submitted（不冒充 Sent）
                        let (stop, frame) = wait_turn_stopped(st, &session, turn_stop_mode);
                        turn_stop = stop;
                        last_frame = frame;
                        match turn_stop {
                            crate::inject::confirm::TurnStopWait::Stopped => log::debug!(
                                "T9 插队：屏读到忙态串消失（回合已停，pid={}）",
                                session.pid
                            ),
                            crate::inject::confirm::TurnStopWait::StillRunning => log::warn!(
                                "T9 插队：窗内未读到「回合已停」（pid={}），仍投递正文但回执降级为已投递未确认",
                                session.pid
                            ),
                            crate::inject::confirm::TurnStopWait::Unverifiable => log::debug!(
                                "T9 插队：屏读不可用（pid={}），无法判定回合停否——保持既有 best-effort 口径",
                                session.pid
                            ),
                            crate::inject::confirm::TurnStopWait::NotApplicable => {}
                        }
                    }
                }
                Err(e) => log::warn!(
                    "插队 Esc 注入失败（pid={}: {e}），继续投递正文",
                    session.pid
                ),
            }
        }
    }
    // ===== E1① 撤回窗口防护（仅 claude，Stopped 且有屏读路径）=====
    //
    // 用户终裁（戊探F 后验）：已发出消息 Esc=**撤回回编辑态**（功能非异常）——
    // 撤回后消息全文回到 composer 输入行。此刻若照常投递插队正文，正文会与残留
    // **拼接**（两条消息并作一条发出）= A1 危害（矩阵 §6.6 唯一现行代码级危害）。
    // 判据 = [`crate::inject::confirm::claude_input_line_has_residue`]（四份真机
    // 整屏夹具锁定）。命中 → **中止投递**+如实回执（不自动清空——清空键未实测）。
    //
    // **StillRunning / Unverifiable 维持现状（不检查残留）的分派理由**：防护判据
    // 只在「屏读稳定判停」的帧上可信——那是「Esc 已生效」后的稳定形态；回合仍在跑
    // （StillRunning）时 composer 里的内容是 mid-turn 草稿（语义未定，claude 会把
    // 后续 Enter 提交为排队），屏读不到（Unverifiable）时更无判据面。两条路径照旧
    // best-effort 投递 + 回执降级 Submitted，不因防护缺失而中止（用户消息不丢优先，
    // 与 R2 降级裁决同一取向）。
    if matches!(seq, crate::inject::mode::JumpSequence::EscInterruptThenText)
        && matches!(turn_stop, crate::inject::confirm::TurnStopWait::Stopped)
    {
        if let Some(frame) = &last_frame {
            if crate::inject::confirm::claude_input_line_has_residue(frame) {
                log::warn!(
                    "E1 撤回窗口防护：输入行有残留（疑似被撤回消息，pid={}），中止投递——请人工确认",
                    session.pid
                );
                return FlushAttempt {
                    outcome: FlushOutcome::NotDelivered(
                        crate::inject::confirm::INPUT_LINE_RESIDUE_REASON.to_string(),
                    ),
                    claim,
                    write_evidence,
                };
            }
        }
    }
    let receipt = if jump && matches!(seq, crate::inject::mode::JumpSequence::DraftTabThenEsc) {
        // ===== codex：打字（草稿）→ Tab 入队 → Esc×1 直插 =====
        // 每步如实：草稿写入后 Tab 失败 = 消息滞留 composer（TUI 可见，勿盲目重试
        // ——重试叠加正文）；Tab 后 Esc 失败 = 消息在 codex 队列未直插（回合仍在跑）。
        // 送达确认走占用排空 best-effort（Esc 直插后新回合即起，无 claude 式
        // 「等回合停」窗——直插本身就是新回合的起点）
        // 非 OpenCode：恢复 HEAD 的原注入入口与错误语义，不套 OpenCode token 协议。
        let drafted = st
            .injector
            .locate_and_inject_draft_spec(session.pid, &item.content, &spec)
            .and_then(|()| {
                st.injector
                    .locate_and_send_key_spec(session.pid, "tab", &spec)
                    .map_err(|e| format!("QUEUE_ENQUEUE_FAIL: Tab 入队失败（草稿已入 composer，请人工检查终端）：{e}"))
            })
            .and_then(|()| {
                st.injector
                    .locate_and_send_key_spec(session.pid, "esc", &spec)
                    .map_err(|e| {
                        format!("Esc 直插失败（消息已入 codex 队列，请人工检查终端）：{e}")
                    })
            });
        match drafted {
            Err(e) => super::confirm::DirectReceipt::Failed(e),
            Ok(()) => match super::confirm::await_jump_receipt(st, &session, &item.content) {
                Ok(()) => super::confirm::DirectReceipt::Confirmed,
                Err(e) => super::confirm::DirectReceipt::Failed(e),
            },
        }
    } else {
        // OpenCode 需要结构化写入证据交 token 结算；其它 CLI 走 HEAD 原入口。
        let injected = if item.agent_type == "opencode" {
            record_inject_result(
                &mut write_evidence,
                st.injector.inject_action_evidence(
                    session.pid,
                    InjectAction::Text {
                        text: &item.content,
                        spec: &spec,
                    },
                ),
            )
        } else {
            st.injector
                .locate_and_inject_spec(session.pid, &item.content, &spec)
        };
        match injected {
            // 注入失败短路确认（时序锁语义）：确认只在注入成功后起跑
            Err(e) => super::confirm::DirectReceipt::Failed(e),
            Ok(()) => {
                // kimi 排队制回执锁（E1⑤，裁16）：运行中直接投递 = 消息进 kimi 的
                // composer→排队态（回合结束 50–86ms 自动开新回合），**尚未进入任何
                // 回合**——占用排空（await_jump_receipt）证明不了送达模型，谎报
                // delivered 即假成功。回执恒落 Submitted（已投递未确认，中性）。
                // 空闲态 kimi 不走本臂（is_running=false → 直送语义不变）
                if jump
                    && is_running(&session.status)
                    && matches!(seq, crate::inject::mode::JumpSequence::QueueOnly)
                {
                    super::confirm::DirectReceipt::Submitted
                } else if jump {
                    match super::confirm::await_jump_receipt(st, &session, &item.content) {
                        Ok(()) => match turn_stop {
                            // 回合确认已停（或本路径无需等）→ 既有的插队确认通过 = Sent
                            crate::inject::confirm::TurnStopWait::Stopped
                            | crate::inject::confirm::TurnStopWait::NotApplicable => {
                                super::confirm::DirectReceipt::Confirmed
                            }
                            // **等回合停超时**（可能只是慢）：消息已投递但可能落在旧回合
                            // 的内部队列里 —— 如实落「已投递未确认」（中性，不冒充
                            // delivered、不冒充 failed——后者会诱导重试=双发）
                            crate::inject::confirm::TurnStopWait::StillRunning => {
                                super::confirm::DirectReceipt::Submitted
                            }
                            // **判据不可用**（屏读读不到）：既不能说停了也不能说没停 →
                            // 保持既有 best-effort 口径（投递成功 = Sent）。理由见
                            // `TurnStopWait::Unverifiable` 与 `poll_turn_stopped` 文档
                            // （macOS 无屏读，若一律降级会把它的插队回执永久打成「已投递
                            // 未确认」——那是编造）。
                            crate::inject::confirm::TurnStopWait::Unverifiable => {
                                super::confirm::DirectReceipt::Confirmed
                            }
                        },
                        Err(e) => super::confirm::DirectReceipt::Failed(e),
                    }
                } else {
                    // timeout 同源下发（spec）；确认结论为 D7/T3 三态分诊（非滞留 =
                    // Submitted 中性；滞留补回车后命中 = Confirmed；其余 = Failed），
                    // 失败文案按「工具 × 平台」感知（F2：families::macos_enter_swallowed
                    // 投影表，mac-reverify §四-B）
                    super::confirm::await_direct_receipt(
                        st,
                        &session,
                        &item.content,
                        confirm_timeout,
                    )
                }
            }
        }
    };
    let outcome = match receipt {
        super::confirm::DirectReceipt::Confirmed => FlushOutcome::Sent,
        super::confirm::DirectReceipt::Submitted => FlushOutcome::Submitted,
        super::confirm::DirectReceipt::Failed(e) => FlushOutcome::Failed(e),
    };
    FlushAttempt {
        outcome,
        claim,
        write_evidence,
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

/// 落账（flush 的记账半边，conn 显式注入：生产 = `DB.lock()` 短临界区，测试 = 内存库；
/// 锁内只做 SQL）。返回投递结论（Task 6 演进：bool → Result——端点直发/插队需要
/// 失败原因作回执）：
/// - `Ok(())` = 已发出（Sent / D7/T3 Submitted 已投递未确认）；或挂起/等待（行保持
///   pending 等下个跃迁，**非失败**）；
/// - `Err(e)` = 注入失败原因（行已 mark_failed 退出 pending）。
///
/// 挂起 / 等待分支不消费队首、不写审计（行保持 pending，等下一跃迁）。
///
/// **仅单测使用**：生产路径一律经 [`settle_inner`] 传入认领时的同一 attempt 句柄
/// （结论 + claim + 写入证据），不得绕过认领句柄结算。
#[cfg(test)]
pub(crate) fn settle(
    conn: &rusqlite::Connection,
    st: &crate::remote::server::RemoteState,
    item: &QueueRow,
    jump: bool,
    outcome: FlushOutcome,
) -> Result<(), String> {
    // 测试/直调兼容口：没有 attempt 句柄，只能按保守证据（可能已写入）结算；
    // 生产路径一律经 [`settle_inner`] 传入认领时的同一 token 与结构化证据。
    settle_inner(
        conn,
        st,
        item,
        jump,
        &FlushAttempt {
            outcome,
            claim: DispatchClaim::None,
            write_evidence: WriteEvidence::MayHaveWritten,
        },
        false,
    )
}

/// [`settle`] 的实现体。`require_compat_claim=true` 为生产路径：兼容行必须携带
/// 本 attempt 认领时生成的同一 token；缺失/不匹配一律
/// `QUEUE_SETTLEMENT_UNKNOWN`，不写成功审计。
///
/// `attempt` 是投递内核（[`try_flush_attempt`]）的**同一份**产出句柄（结论 +
/// claim + 整次写入证据）：结算不重读、不重组，参数收口同时把签名压回 Clippy
/// 默认阈值内（生产路径以 `-D warnings` 跑 Clippy，不吃 `too_many_arguments`）。
fn settle_inner(
    conn: &rusqlite::Connection,
    st: &crate::remote::server::RemoteState,
    item: &QueueRow,
    jump: bool,
    attempt: &FlushAttempt,
    require_compat_claim: bool,
) -> Result<(), String> {
    let outcome = &attempt.outcome;
    let claim = &attempt.claim;
    let write_evidence = attempt.write_evidence;
    // **挂起/等待先判，且必须在任何 claim/权限检查之前**（复审 Major 2）：
    // `Suspended` / `Deferred` 表示「本轮没有投递」，不是失败，也不动持久行。
    // managed 让位（原窗 pid 不符、仲裁非 queued、认领被拒）会以
    // `Deferred + claim None` 返回；若先走下方 claim 检查，会被误报为
    // `QUEUE_SETTLEMENT_UNKNOWN`（端点映射成 Failed，诱导用户重发可能已送达的
    // B）。不变量：回执只按持久行/本轮真实副作用决定，挂起与让位不得冒充未知
    // 失败。
    if matches!(outcome, FlushOutcome::Suspended | FlushOutcome::Deferred) {
        return Ok(());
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
    if item.agent_type == "opencode" && item.identity_source == "managed" {
        if require_compat_claim && !matches!(claim, DispatchClaim::Legacy) {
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
            FlushOutcome::Submitted => (
                LegacySettle::Submitted,
                if jump { "jump" } else { "flush" },
                "unconfirmed".to_string(),
                None,
            ),
            FlushOutcome::Failed(e) | FlushOutcome::NotDelivered(e) => (
                LegacySettle::Unknown,
                "fail",
                "unconfirmed".to_string(),
                Some(format!(
                    "QUEUE_DELIVERY_UNKNOWN: 无法确认队列项是否已投递：{e}"
                )),
            ),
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
    // Task 7a：**仅 OpenCode** 兼容行使用 token 结算；其它 CLI 恢复 HEAD 的
    // mark_sent/mark_failed 直接结算，不因 OpenCode 仲裁行缺失/损坏被阻断。
    // 生产路径禁止在结算时重读一个新 token；仅测试直调兼容口（require=false 且
    // 无 claim）允许从原行读回 token，保持既有单测可观察。
    if item.agent_type == "opencode" {
        let token: Option<String> = match claim {
            DispatchClaim::Compat { token } => Some(token.clone()),
            DispatchClaim::None if !require_compat_claim => {
                inject_queue::compat_attempt_token_conn(conn, item.id).map_err(|e| {
                    format!("QUEUE_SETTLEMENT_UNKNOWN: 无法确认队列项是否已结算：{e}")
                })?
            }
            _ => None,
        };
        if let Some(token) = token {
            return settle_compat_claim(conn, st, item, jump, outcome, &token, write_evidence);
        }
        if require_compat_claim
            && matches!(
                outcome,
                FlushOutcome::Sent
                    | FlushOutcome::Submitted
                    | FlushOutcome::Failed(_)
                    | FlushOutcome::NotDelivered(_)
            )
        {
            return Err(format!(
                "QUEUE_SETTLEMENT_UNKNOWN: 兼容 OpenCode 队列项 {} 缺少持久认领 token，拒绝结算",
                item.id
            ));
        }
    }
    // 2026-12-03：独立 hold 行拒绝普通结算（只读本行，无旁表依赖）。若在投递后
    // 才被升级期 hold 命中，保留行与 hold，不写成功审计、不冒充终态。
    if item.agent_type != "opencode"
        && matches!(
            outcome,
            FlushOutcome::Sent
                | FlushOutcome::Submitted
                | FlushOutcome::Failed(_)
                | FlushOutcome::NotDelivered(_)
        )
    {
        match inject_queue::dispatch_hold_conn(conn, item.id) {
            Ok(Some(_)) => {
                return Err(format!(
                    "QUEUE_SETTLEMENT_UNKNOWN: 队列项 {} 已被独立 hold，拒绝普通结算",
                    item.id
                ))
            }
            Ok(None) => {}
            Err(e) => return Err(format!("QUEUE_SETTLEMENT_UNKNOWN: 读取 hold 失败：{e}")),
        }
    }
    match outcome {
        FlushOutcome::Suspended | FlushOutcome::Deferred => Ok(()),
        FlushOutcome::Sent => {
            inject_queue::mark_sent_conn(conn, item.id, chrono::Utc::now().timestamp_millis());
            audit(conn, if jump { "jump" } else { "flush" }, "ok");
            Ok(())
        }
        FlushOutcome::Submitted => {
            // D7/T3：注入 Ok + 戳未中 + 屏读无滞留草稿 = 消息已被 TUI 收进内部
            // 队列（已投递未确认）。行必须消费退出 pending——消息已在 TUI 手里，
            // flush 循环再投即双发（TUI 那份无法撤回），故 mark_sent；但不得冒充
            // 确认成功（Sent 的 ok）也不得误报失败（failed:e 会诱导重试 = 双发），
            // 审计 result=unconfirmed 单列，与「确认送达 ok」「确认失败 failed:e」
            // 三分。Submitted 仅直发分诊产出（jump 以占用排空定论），action 沿
            // 路径标注仅为防呆对称
            inject_queue::mark_sent_conn(conn, item.id, chrono::Utc::now().timestamp_millis());
            audit(conn, if jump { "jump" } else { "flush" }, "unconfirmed");
            Ok(())
        }
        FlushOutcome::Failed(e) => {
            inject_queue::mark_failed_conn(conn, item.id, e);
            audit(conn, "fail", &format!("failed:{e}"));
            Err(e.clone())
        }
        FlushOutcome::NotDelivered(reason) => {
            // E1① 撤回窗口防护落账：正文**未注入**（中止），行 mark_failed 退出
            // pending——防 flush 循环对同一残留态重投（重投=与残留拼接，A1 危害原样）。
            // 审计 action 沿路径（jump/flush），result=aborted:<原因>——与注入失败
            // （action=fail, failed:e）分列：中止是防护动作，不是通道故障
            inject_queue::mark_failed_conn(conn, item.id, reason);
            audit(
                conn,
                if jump { "jump" } else { "flush" },
                &format!("aborted:{reason}"),
            );
            Err(format!("QUEUE_NOT_DELIVERED: 未投递：{reason}，请人工确认"))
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
        FlushOutcome::Submitted => (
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
        // Claude 插队已发 Esc 后才触发的残留中止：Esc 本身就是终端副作用，
        // 不能按 not_sent 放回可重试；一律 unknown 保留 token。
        FlushOutcome::NotDelivered(reason) => (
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

fn queue_policy_permit(
    st: &crate::remote::server::RemoteState,
    item: &QueueRow,
) -> Result<crate::services::opencode_native::policy::Permit, ()> {
    // 派发内核只按持久行的 (agent_type, session_id) 复合键选目标。
    // 策略沿用同一工具归属；其它工具的同名会话不能冻结本行，也无需额外扫描。
    if item.agent_type == "opencode" {
        crate::services::opencode_native::policy::acquire_legacy(
            &st.store,
            crate::session::AgentType::OpenCode,
        )
        .map_err(|_| ())
    } else {
        Ok(None)
    }
}

/// 单次投递内核（循环与端点共用）：jump=true 越过「仍在运行」复核（裁决 12 插队语义），
/// 但仍要求快照中会话存在（红·中断挂起，W2）。成功/失败都写审计（DB + events::audit
/// 日志并行）。
/// 返回值（Task 6 P1-4 终态：Result → [`FlushOutcome`] 五态上抛，端点按态精确映射
/// delivered/submitted/queued/failed）：
/// - `Sent` = 已发出（行已 mark_sent）；
/// - `Submitted` = 已投递未确认（D7/T3：消息已被 TUI 收进内部队列，行已 mark_sent
///   消费退出 pending——防 flush 循环重投 = 双发；中性非失败，端点按 submitted 回执）；
/// - `Failed(e)` = 注入失败原因（行已 mark_failed 退出 pending——失败不留残留，重试安全，W1）；
/// - `Suspended` = 快照中无此会话（行保持 pending 等会话回来）；
/// - `Deferred` = 仍在运行非插队 / 无 pending（行保持 pending 等下个跃迁，**非失败**——
///   端点按 queued 回执，挂起项由 flush 循环/对账接力）；**任务 8 起**还包括
///   「切路由进行中」（取不到旧写许可）与「该会话已归 OpenCode Native」（旧 FIFO 永不
///   向终端投递）两种让位情形——两者都不投递、不消费队首、不落终端键。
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

/// 变体：直发确认轮询窗可覆盖（透传 [`flush_one_full`]，测试小超时入口）。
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
    )
}

/// 变体（测试专属）：**等回合停的屏源可脚本化**。生产路径一律走
/// [`flush_one`] / [`flush_one_with`]（`TurnStopMode::Production`）——本入口只给
/// 单测驱动「忙屏 → 闲屏」序列用，避免那段控制流只有实机能覆盖（本批硬要求）。
#[cfg(test)]
pub(crate) fn flush_one_scripted(
    st: &crate::remote::server::RemoteState,
    session_id: &str,
    jump: bool,
    turn_stop_mode: TurnStopMode,
) -> FlushOutcome {
    flush_one_full(st, session_id, jump, None, turn_stop_mode)
}

/// 单次 flush 的实际结果：`item_id` 是本轮真正取到/尝试投递的持久队列行
/// （无待发/让位时为 None）。端点回执必须据此区分「B 触发 A」与「B 自己投递」。
#[derive(Clone, Debug)]
pub(crate) struct FlushReport {
    pub outcome: FlushOutcome,
    pub item_id: Option<i64>,
}

impl FlushReport {
    fn none(outcome: FlushOutcome) -> Self {
        Self {
            outcome,
            item_id: None,
        }
    }
}

/// [`flush_one`] 的完整形态（三参数全开；上面三个入口都是它的薄壳）。
pub(crate) fn flush_one_full(
    st: &crate::remote::server::RemoteState,
    session_id: &str,
    jump: bool,
    confirm_timeout_override: Option<u64>,
    turn_stop_mode: TurnStopMode,
) -> FlushOutcome {
    flush_one_reporting(
        st,
        session_id,
        jump,
        confirm_timeout_override,
        turn_stop_mode,
    )
    .outcome
}

/// 生产报告版：附带实际选中的 queue_id，供 session-send 端点按 B 的持久状态回执。
pub(crate) fn flush_one_reporting(
    st: &crate::remote::server::RemoteState,
    session_id: &str,
    jump: bool,
    confirm_timeout_override: Option<u64>,
    turn_stop_mode: TurnStopMode,
) -> FlushReport {
    flush_one_reporting_inner(
        st,
        session_id,
        None,
        jump,
        confirm_timeout_override,
        turn_stop_mode,
    )
}

/// 生产端点按**实际工具 + SID**分流：同 SID 不同工具各自 FIFO，互不占队首。
pub(crate) fn flush_one_reporting_production_for_tool(
    st: &crate::remote::server::RemoteState,
    session_id: &str,
    agent_type: &str,
    jump: bool,
) -> FlushReport {
    flush_one_reporting_inner(
        st,
        session_id,
        Some(agent_type),
        jump,
        None,
        TurnStopMode::Production,
    )
}

fn flush_one_reporting_inner(
    st: &crate::remote::server::RemoteState,
    session_id: &str,
    agent_filter: Option<&str>,
    jump: bool,
    confirm_timeout_override: Option<u64>,
    turn_stop_mode: TurnStopMode,
) -> FlushReport {
    // 2026-12-03：hold 物化（升级期）与普通派发共用进程内 RwLock 屏障；读锁覆盖
    // 选择到首副作用及其结算，避免“选中后 hold 并发写入”的窗口。跨进程并发仍
    // 未证明，作为独立审查/测试需求上报。
    let _hold_read = crate::database::DISPATCH_HOLD_BARRIER
        .read()
        .unwrap_or_else(|e| e.into_inner());
    // 1) 任务 8 旧路径写屏障（flush 侧）：本内核跑在 spawn_blocking（无 async 上下文），
    //    故取**同步**许可（`try_legacy_permit_now`）；许可**持到本轮写入与结果记录
    //    全部结束**（函数尾部才释放）。切路由（write permit）在场时本轮整轮让位——
    //    不投递、不消费队首、不落终端键，下个跃迁/兜底 tick 重试（队列行原样保留）。
    //    未登记路由的会话永远能取到（读者共享），故其他工具行为零变化。
    // 2) 取队首 + 原生归属复查：**同一 DB 临界区**（不得拆成两次 with——两次之间路由
    //    可能刚被认领）。已归 Native 的会话，旧 FIFO 永不向终端投递（不消费、不落账，
    //    行留待用户处理；归属判定与旧写入口/认领事务同源 DAO）。
    //    M-2：归属读取失败**不得**当成「未归原生」——fail-closed 让位本轮（不投递、
    //    不消费队首），由下个 tick 重试并留下告警。
    //    跨工具隔离：OpenCode 旧终端策略不允许（macOS 退役或 Windows 默认 native_only）
    //    时，OpenCode 行不占其它 CLI 的队首；同 SID 的其它工具照常按原 FIFO 派发。
    let pending = match st.store.with(|conn| -> rusqlite::Result<Option<_>> {
        if let Some(tool) = agent_filter {
            return inject_queue::next_dispatchable_pending_for_tool_conn(conn, session_id, tool);
        }
        inject_queue::next_non_opencode_pending_conn(conn, session_id)
    }) {
        Ok(pending) => pending,
        Err(e) => {
            log::warn!("旧队列 flush 归属读取失败（会话 {session_id}）: {e}——本轮让位");
            return FlushReport::none(FlushOutcome::Deferred);
        }
    };
    // 3) 无待发（或已归 Native）：无可投递亦非失败（与黄态同形 Deferred，端点按 queued
    //    回执；许可在本臂随函数返回释放）
    let Some(item) = pending else {
        return FlushReport::none(FlushOutcome::Deferred);
    };
    let _native_permit = if item.agent_type == "opencode" {
        let Some(permit) = st.opencode_native.try_legacy_permit_now(session_id) else {
            return FlushReport::none(FlushOutcome::Deferred);
        };
        match st.store.with(|conn| {
            crate::database::dao::opencode_actions::owns_session_conn(conn, session_id)
        }) {
            Ok(false) => Some(permit),
            _ => return FlushReport::none(FlushOutcome::Deferred),
        }
    } else {
        None
    };
    // 4+5) 快照复核 + 注入 + 确认：零 DB 锁（session_source 生产实现内部会锁同一把
    //      全局 DB，锁内调用即自锁死锁——见模块头锁纪律）
    // 按旧行的复合目标检查工具策略，旧 pending 不迁移、不消费。
    let _policy_permit = match queue_policy_permit(st, &item) {
        Ok(permit) => permit,
        Err(_) => return FlushReport::none(FlushOutcome::Deferred),
    };
    let attempt = try_flush_attempt(st, &item, jump, confirm_timeout_override, turn_stop_mode);
    let outcome = attempt.outcome.clone();
    // 6) 落账：再次短临界区（mark + 审计双通道，锁内只 SQL）。结算必须消费同一
    //    attempt 的 claim/token 与结构化写入证据（整份句柄传入，不重读不重组）；
    //    settle 的 Err 若为未知结果，随 outcome 上抛为 Failed，不写成功审计。
    let settled = match st
        .store
        .with(|conn| settle_inner(conn, st, &item, jump, &attempt, true))
    {
        Err(error)
            if error.starts_with("QUEUE_SETTLEMENT_UNKNOWN:")
                || error.starts_with("QUEUE_DELIVERY_UNKNOWN:") =>
        {
            FlushOutcome::Failed(error)
        }
        _ => outcome,
    };
    FlushReport {
        outcome: settled,
        item_id: Some(item.id),
    }
}

/// 指定条目投递的**测试入口**（屏源模式参数化；见 [`TurnStopMode`]）：生产端点
/// （session-queue/jump）走 `flush_given_if_pending_reporting`，其已持锁内核为
/// `flush_given_reporting_locked`。插队语义允许点名 pending 中的任意条目（裁决 12：
/// 用户显式要求即刻送达，不限于队首），故不走 flush_one 的「取队首」——调用方负责
/// 取 in-flight 守卫并复查该行仍 pending。快照复核 + 注入 + 落账与 [`flush_one`]
/// 同一内核（审计 action=jump 由 `settle_inner` 写入），返回语义同 [`flush_one`]。
#[cfg(test)]
pub(crate) fn flush_given_with(
    st: &crate::remote::server::RemoteState,
    item: &QueueRow,
    jump: bool,
    turn_stop_mode: TurnStopMode,
) -> FlushOutcome {
    flush_given_reporting(st, item, jump, turn_stop_mode).outcome
}

/// [`flush_given_with`] 的报告版（仅单测直调；生产端点经
/// `flush_given_if_pending_reporting` 走同一已持锁内核）。
#[cfg(test)]
pub(crate) fn flush_given_reporting(
    st: &crate::remote::server::RemoteState,
    item: &QueueRow,
    jump: bool,
    turn_stop_mode: TurnStopMode,
) -> FlushReport {
    // 与 hold 物化共用进程内屏障，覆盖首副作用与结算（跨进程仍待独立验证）。
    let _hold_read = crate::database::DISPATCH_HOLD_BARRIER
        .read()
        .unwrap_or_else(|e| e.into_inner());
    flush_given_reporting_locked(st, item, jump, turn_stop_mode)
}

/// 已持 hold 读锁的投递内核（不得再次取锁，避免 std RwLock 重入死锁）。
fn flush_given_reporting_locked(
    st: &crate::remote::server::RemoteState,
    item: &QueueRow,
    jump: bool,
    turn_stop_mode: TurnStopMode,
) -> FlushReport {
    // 按旧行的复合目标检查工具策略，旧 pending 不迁移、不消费。
    let _policy_permit = match queue_policy_permit(st, item) {
        Ok(permit) => permit,
        Err(_) => return FlushReport::none(FlushOutcome::Deferred),
    };
    let attempt = try_flush_attempt(st, item, jump, None, turn_stop_mode);
    let outcome = attempt.outcome.clone();
    // settle 的 Err 与 Failed(e) 同源同因；未知结算不写成功审计。整份 attempt
    // 句柄传入结算（结论 + claim + 写入证据同源）。
    let settled = match st
        .store
        .with(|conn| settle_inner(conn, st, item, jump, &attempt, true))
    {
        Err(error)
            if error.starts_with("QUEUE_SETTLEMENT_UNKNOWN:")
                || error.starts_with("QUEUE_DELIVERY_UNKNOWN:") =>
        {
            FlushOutcome::Failed(error)
        }
        _ => outcome,
    };
    FlushReport {
        outcome: settled,
        item_id: Some(item.id),
    }
}

/// jump 守卫下的 pending 再校验 + 投递（收尾批 P2 抽函数：session-queue/jump 端点
/// spawn_blocking 闭包内的「守卫下再校验 pending 归属」可测内核）。调用方（端点）
/// 必须**先取到该会话 in-flight 守卫再调本函数**——守卫是闭包第一条语句的义务留在
/// 端点，与 [`flush_one`]/flush 循环事件臂同形。行为：
/// - 复查条目仍 pending（端点前查与守卫之间有间隙，flush 循环可能已投递本条并释放
///   守卫——不复查会对已 sent 条目再注入，双投）：`store.with` 短临界区，锁内只 SQL；
/// - 仍 pending → `flush_given_reporting_locked`（注入与确认零 DB 锁，锁纪律不破坏）；
/// - 已被消费 → [`FlushOutcome::Deferred`]（端点按 queued/position=0 回执，语义
///   「已不在队列，由投递循环接力」，前端须容忍 0）；
/// - 该会话已归 OpenCode Native → 同样 [`FlushOutcome::Deferred`]（任务 8 屏障：
///   旧 FIFO 行不投递、不消费、不落账——行留给用户按旧项处理，绝不代迁或重发）。
///
/// **仅单测使用**：生产端点直接用 [`flush_given_if_pending_reporting`]（同一内核）。
#[cfg(test)]
pub(crate) fn flush_given_if_pending(
    st: &crate::remote::server::RemoteState,
    item: &QueueRow,
    jump: bool,
) -> FlushOutcome {
    flush_given_if_pending_reporting(st, item, jump).outcome
}

/// 报告版：端点据此确认被点名投递的确实是 `item.id`（而不是别的队首）。
pub(crate) fn flush_given_if_pending_reporting(
    st: &crate::remote::server::RemoteState,
    item: &QueueRow,
    jump: bool,
) -> FlushReport {
    // hold 读锁覆盖「重新读取实际行 → 资格复查 → 首副作用 → 结算」；与
    // `flush_given_reporting_locked` 的其它调用入口共用同一把进程内屏障，但不嵌套取锁。
    let _hold_read = crate::database::DISPATCH_HOLD_BARRIER
        .read()
        .unwrap_or_else(|e| e.into_inner());
    let still_pending = match st.store.with(|c| -> rusqlite::Result<bool> {
        // 锁内重新读取真实实际行：id 可能已被并发换掉/身份漂移，不能只信前查快照。
        let Some(current) = inject_queue::get_conn(c, item.id) else {
            return Ok(false);
        };
        if current.session_id != item.session_id
            || current.agent_type != item.agent_type
            || current.device_id != item.device_id
            || current.content != item.content
        {
            return Ok(false);
        }
        // 任务 8：同临界区复查原生归属——已归 Native 的会话，点名投递（jump）同样
        // 不得把旧 FIFO 行送上终端。端点已持 read permit（屏障第一半），这里是与
        // 「读 pending + 归属」同一把锁的第二道（纵深防御，口径同 `flush_one_full`）。
        // M-2：归属读失败 fail-closed（当作「不可投递」→ 本轮 Deferred），不冒充
        // 「未归原生」把行送出去。
        if item.agent_type == "opencode"
            && crate::database::dao::opencode_actions::owns_session_conn(c, &item.session_id)?
        {
            return Ok(false);
        }
        inject_queue::is_dispatchable_conn(c, item.id)
    }) {
        Ok(v) => v,
        Err(e) => {
            log::warn!(
                "旧队列点名投递归属读取失败（会话 {}）: {e}——本轮让位",
                item.session_id
            );
            return FlushReport::none(FlushOutcome::Deferred);
        }
    };
    if !still_pending {
        return FlushReport::none(FlushOutcome::Deferred);
    }
    flush_given_reporting_locked(st, item, jump, TurnStopMode::Production)
}

/// 启动对账补投内核（P2-5，[`spawn_flush_loop`] 启动时与周期兜底共用）：取
/// distinct `(session_id, agent_type)` pending 对（短临界区只 SQL）→ 按 SID 取
/// in-flight 守卫（与事件臂/端点直发/插队互斥，防双投）→ 每个 pair 只驱动该工具
/// 一次。调用方保证运行于 spawn_blocking。不同工具各自 FIFO/进度；单工具失败不
/// 阻断同 SID 其它工具。
pub(crate) fn reconcile_once(state: &std::sync::Arc<crate::remote::server::RemoteState>) {
    let pairs = state
        .store
        .with(crate::database::dao::inject_queue::pending_session_tool_pairs_conn);
    let mut current_session: Option<String> = None;
    let mut guard: Option<InflightGuard> = None;
    for (sid, tool) in pairs {
        if current_session.as_deref() != Some(sid.as_str()) {
            current_session = Some(sid.clone());
            guard = try_acquire_inflight(&sid);
        }
        // 该会话已有投递进行中 → 跳过（进行中的那次已覆盖；残留由下轮兜底再收）
        if guard.is_none() {
            continue;
        }
        // 每个 (SID, tool) pair 只驱动该工具一次；不同工具各自独立进度，
        // 一个工具失败不阻断同 SID 其它工具。
        let outcome = flush_one_reporting_production_for_tool(state, &sid, &tool, false).outcome;
        match outcome {
            FlushOutcome::Sent => {}
            FlushOutcome::Failed(e) => {
                log::warn!("对账补投失败（会话 {sid}，工具 {tool}）: {e}")
            }
            // Submitted（D7/T3）：已投递未确认，settle 已按 unconfirmed 落账——
            // 非失败静默；Deferred/Suspended：不消费不落账——静默；
            // NotDelivered（E1① 撤回防护中止）：settle 已按 aborted 落账——静默
            FlushOutcome::Submitted | FlushOutcome::Deferred | FlushOutcome::Suspended => {}
            FlushOutcome::NotDelivered(_) => {}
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
    if set.contains(session_id) {
        return None;
    }
    set.insert(session_id.to_string());
    Some(InflightGuard(session_id.to_string()))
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

/// flush 循环（`tokio::select!` 双臂，M9R Task 6 队列生命周期）：
/// - **事件臂**：订阅跃迁事件 → to 为可输入态的会话 → 单次投递内核（常规路径，jump=false）；
/// - **周期臂**（灰2）：60s 一跳 `sweep_if_pending`（纯 SQL 计数门控，0 直接跳过——
///   守宪法扫描预算），兜底跃迁事件丢失 / 事件臂 Lagged 丢最旧后的残留 pending；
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
                            if !is_input_ready_str(&ev.to) {
                                continue;
                            }
                            // 追记 2：把通道里已就绪的积压一次排空；按
                            // (session_id, agent_type) 去重，每个工具每批只投一次。
                            let mut batch = vec![(ev.session_id, ev.agent_type)];
                            while let Ok(more) = rx.try_recv() {
                                if is_input_ready_str(&more.to) {
                                    let pair = (more.session_id, more.agent_type);
                                    if !batch.contains(&pair) {
                                        batch.push(pair);
                                    }
                                }
                            }
                            for (sid, tool) in batch {
                                let st = state.clone();
                                let sid_blocking = sid.clone();
                                let tool_blocking = tool.clone();
                                // 提交前登记退出凭据；该代已停服则不再发起新派发。
                                let Some(exit) = DispatchExitGuard::enter(generation) else {
                                    continue;
                                };
                                match tokio::task::spawn_blocking(move || {
                                    let _exit = exit;
                                    // 追记 3（Critical 1 修订：守卫移入阻塞闭包）——守卫必须与
                                    // 投递同生命周期：abort 循环只 drop future（在 .await 点），
                                    // 守卫若持在 future 里会先于 detached 阻塞段释放，热重启后的
                                    // 新循环/对账即可取到名额，对同一仍 pending 的队首再注入 = 双投。
                                    // 守卫在闭包内时，detached 旧投递全程占位，新循环取不到名额
                                    // 即让位（Deferred 静默）——停服→热重启无双投
                                    let Some(_guard) = try_acquire_inflight(&sid_blocking) else {
                                        // 该会话已有投递进行中（含停服后 detached 的旧投递）→
                                        // 让位：进行中的那次已覆盖本会话，队首若仍有残留，下一
                                        // 跃迁事件/周期兜底自会再触发
                                        return FlushOutcome::Deferred;
                                    };
                                    flush_one_reporting_production_for_tool(
                                        &st,
                                        &sid_blocking,
                                        &tool_blocking,
                                        false,
                                    )
                                    .outcome
                                })
                                .await
                                {
                                    // P1-4 五态上抛：Sent 高频成功路径只记 debug；
                                    // Submitted（D7/T3 已投递未确认）非失败，debug 留痕；
                                    // Failed 保留既有 warn；Deferred/Suspended 静默（行保持
                                    // pending 等下个跃迁/兜底，非失败——既有 Ok(()) 静默语义保持）
                                    Ok(FlushOutcome::Sent) => {
                                        log::debug!("flush 已投递（会话 {sid}，工具 {tool}）")
                                    }
                                    Ok(FlushOutcome::Submitted) => {
                                        log::debug!(
                                            "flush 已投递未确认（会话 {sid}，工具 {tool}，消息在 TUI 内部队列，\
                                             agent 空闲后处理）"
                                        )
                                    }
                                    Ok(FlushOutcome::Failed(e)) => {
                                        log::warn!("flush 投递失败（会话 {sid}，工具 {tool}）: {e}")
                                    }
                                    Ok(FlushOutcome::Deferred | FlushOutcome::Suspended) => {}
                                    // E1① 撤回防护中止：settle 已按 aborted 落账——常规
                                    // 路径（jump=false）本不产出本态，穷尽性防御臂（warn
                                    // 留痕，出现即说明路由被误改）
                                    Ok(FlushOutcome::NotDelivered(reason)) => {
                                        log::warn!(
                                            "flush 出现撤回防护中止（不应发生，会话 {sid}）：{reason}"
                                        )
                                    }
                                    // 追记 4：JoinError（任务 panic/取消）不再静默吞掉
                                    Err(e) => log::warn!("flush 任务异常（会话 {sid}）: {e}"),
                                }
                            }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::dao::write_audit;
    use crate::inject::engine::Injector;
    use crate::session::{AgentType, ProcessForm, Session};

    // ==== 纯核：状态分类（Step 1 契约测试） ====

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

    /// 注入器假体：记录 locate_and_inject 调用（pid, text）与**按键调用**（T9 序
    /// 判定用）；fail=Some 时注入恒 Err；key_fail=Some 时按键恒 Err
    struct FakeInjector {
        calls: std::sync::Mutex<Vec<(u32, String)>>,
        /// 按键调用序（T9 断言「Esc 先于正文」——两者共用同一日志序）
        ops: std::sync::Mutex<Vec<String>>,
        fail: Option<&'static str>,
        key_fail: Option<&'static str>,
    }

    impl FakeInjector {
        fn ok() -> std::sync::Arc<Self> {
            std::sync::Arc::new(Self {
                calls: std::sync::Mutex::new(Vec::new()),
                ops: std::sync::Mutex::new(Vec::new()),
                fail: None,
                key_fail: None,
            })
        }
        fn failing(reason: &'static str) -> std::sync::Arc<Self> {
            std::sync::Arc::new(Self {
                calls: std::sync::Mutex::new(Vec::new()),
                ops: std::sync::Mutex::new(Vec::new()),
                fail: Some(reason),
                key_fail: None,
            })
        }
        fn recorded(&self) -> Vec<(u32, String)> {
            self.calls.lock().unwrap().clone()
        }
        /// 操作序（"key:esc" / "text:<正文>"）——T9 断言 Esc 先于正文
        fn ops(&self) -> Vec<String> {
            self.ops.lock().unwrap().clone()
        }
    }

    impl Injector for FakeInjector {
        fn name(&self) -> &'static str {
            "fake"
        }
        fn locate_and_inject(&self, pid: u32, text: &str) -> Result<(), String> {
            self.calls.lock().unwrap().push((pid, text.to_string()));
            self.ops.lock().unwrap().push(format!("text:{text}"));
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
            match self.fail {
                Some(e) => Err(e.to_string()),
                None => Ok(()),
            }
        }
        fn locate_and_send_key_inner(&self, _pid: u32, key: &str) -> Result<(), String> {
            self.ops.lock().unwrap().push(format!("key:{key}"));
            match self.key_fail {
                Some(e) => Err(e.to_string()),
                None => Ok(()),
            }
        }
    }

    /// 会话夹具（字段形状对齐 server.rs 既有测试构造）
    fn sess(id: &str, status: SessionStatus, pid: u32) -> Session {
        Session {
            id: id.into(),
            agent_type: AgentType::Claude,
            project_name: "proj".into(),
            project_path: "/tmp/proj".into(),
            title: None,
            git_branch: None,
            github_url: None,
            status,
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
            session_source: Box::new({
                let sessions = sessions.clone();
                move || crate::session::SessionsResponse {
                    sessions: sessions.clone(),
                    total_count: sessions.len(),
                    waiting_count: 0,
                }
            }),
            board_snapshot_source: None,
            fresh_session_source: Box::new(move || crate::session::SessionsResponse {
                sessions: sessions.clone(),
                total_count: sessions.len(),
                waiting_count: 0,
            }),
            store: store.clone(),
            host_source: Box::new(|| serde_json::Value::Null),
            message_source: Box::new(|_, _, _| Err("测试桩：未注入内容源".to_string())),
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
            now_source: Box::new(|| chrono::Utc::now().timestamp_millis()),
            via_hosts_source: Box::new(|| None),
            rate_bucket_channels_source: Box::new(Vec::new),
            home_source: Box::new(|| None),
            // C7：配对计数缝缺省空表（flush 路径不消费配对打标）
            pairing_counter: Box::new(Vec::new),
            injector,
            confirm_probe,
            // 丁T3：对话框在场探针缝——本模块测试不触控制类注入守卫（恒 None =
            // 无法判定；语义见 remote::server::DialogProbeFn）
            dialog_probe: std::sync::Arc::new(|_, _| None),
            screen_probe: std::sync::Arc::new(|_, _| None),
            capability_table: crate::inject::capability::new_table(),
            // R5 一键 resume spawn 缝（Task 11）：flush 路径不消费，注 no-op 桩（零真开窗）
            resume_spawner: std::sync::Arc::new(|_: &crate::inject::resume::SpawnSpec| Ok(())),
            // C6：create 缝束缺省 stub（flush 路径不消费）
            create_hub: std::sync::Arc::new(crate::remote::server::CreateTaskHub::stub()),
            archive_source: Box::new(Vec::new),
            archive_delete: std::sync::Arc::new(|_: Option<&str>| 0usize),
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
                    .with(|c| inject_queue::next_pending_conn(c, &sid).unwrap());
                let outcome = if given {
                    flush_given_with(&st, &item, false, TurnStopMode::Production)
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
                    .with(|c| inject_queue::next_pending_conn(c, &sid).unwrap());
                let outcome = if given {
                    flush_given_with(&st, &item, false, TurnStopMode::Production)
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
                inject_queue::next_pending_conn(c, sid).unwrap().id,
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
            let frozen = inject_queue::next_pending_conn(c, sid).unwrap();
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
            (AgentType::Claude, vec!["key:esc", "text:jump"]),
            (AgentType::Codex, vec!["draft:jump", "key:tab", "key:esc"]),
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
            assert_eq!(
                flush_given_with(&st, &item, true, TurnStopMode::Production),
                FlushOutcome::Sent
            );
            assert_eq!(
                fake.ops(),
                expected.into_iter().map(String::from).collect::<Vec<_>>()
            );
            st.store.with(|c| {
                let frozen = inject_queue::get_conn(c, frozen_id).unwrap();
                assert_eq!(frozen.frozen_reason.as_deref(), Some("legacy_unknown"));
                assert_eq!(frozen.sent_at, None);
                assert_eq!(frozen.failed_reason, None);
            });
        }
    }

    #[test]
    fn running_session_regular_path_holds_queue_head() {
        let c = mem();
        enq(&c, "s-run", "hello");
        let fake = FakeInjector::ok();
        let st = state_with(
            vec![sess("s-run", SessionStatus::Processing, 7)],
            fake.clone(),
        );
        let item = inject_queue::next_pending_conn(&c, "s-run").unwrap();

        assert_eq!(try_flush(&st, &item, false), FlushOutcome::Deferred);
        assert!(
            fake.recorded().is_empty(),
            "黄态常规路径不得投递（等 agent 交回输入框）"
        );
        assert!(
            settle(&c, &st, &item, false, FlushOutcome::Deferred).is_ok(),
            "挂起不视为失败（行保持 pending 等下个跃迁）"
        );
        assert!(
            inject_queue::next_pending_conn(&c, "s-run").is_some(),
            "队首必须仍在（等下个事件）"
        );
        assert!(
            write_audit::recent_conn(&c, 10).is_empty(),
            "未消费不写审计（审计只记成功/失败）"
        );
    }

    /// 插队语义回归锁（裁决 12）：jump=true 越过 is_running 复核照发，
    /// FakeInjector 收到 content，行被 mark_sent，审计 action=jump channel=fake
    #[test]
    fn jump_delivers_even_when_running() {
        let c = mem();
        enq(&c, "s-run", "插队消息");
        let fake = FakeInjector::ok();
        let st = state_with(
            vec![sess("s-run", SessionStatus::Processing, 7)],
            fake.clone(),
        );
        let item = inject_queue::next_pending_conn(&c, "s-run").unwrap();

        assert_eq!(try_flush(&st, &item, true), FlushOutcome::Sent);
        assert_eq!(
            fake.recorded(),
            vec![(7, "插队消息".to_string())],
            "插队必须照发（运行中 TUI 把消息放进自身输入缓冲）"
        );
        assert!(settle(&c, &st, &item, true, FlushOutcome::Sent).is_ok());
        let row = inject_queue::get_conn(&c, item.id).unwrap();
        assert!(row.sent_at.is_some(), "mark_sent 落库");
        assert_eq!(row.failed_reason, None);
        let audits = write_audit::recent_conn(&c, 10);
        assert_eq!(audits.len(), 1, "成功恰一条审计");
        assert_eq!(audits[0].action, "jump", "插队审计 action=jump");
        assert_eq!(audits[0].channel, "fake", "channel 取注入器名");
        assert_eq!(audits[0].result, "ok");
        assert_eq!(audits[0].session_id, "s-run");
        assert!(inject_queue::next_pending_conn(&c, "s-run").is_none());
    }

    /// Waiting（红·等待）会话常规路径消费队首：投递 + mark_sent + 审计 action=flush
    #[test]
    fn waiting_session_flushes_queue_head() {
        let c = mem();
        enq(&c, "s-wait", "常规消息");
        let fake = FakeInjector::ok();
        let st = state_with(
            vec![sess("s-wait", SessionStatus::Waiting, 8)],
            fake.clone(),
        );
        let item = inject_queue::next_pending_conn(&c, "s-wait").unwrap();

        assert_eq!(try_flush(&st, &item, false), FlushOutcome::Sent);
        assert_eq!(fake.recorded(), vec![(8, "常规消息".to_string())]);
        assert!(settle(&c, &st, &item, false, FlushOutcome::Sent).is_ok());
        let row = inject_queue::get_conn(&c, item.id).unwrap();
        assert!(row.sent_at.is_some());
        let audits = write_audit::recent_conn(&c, 10);
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0].action, "flush", "常规路径审计 action=flush");
        assert_eq!(audits[0].result, "ok");
        assert!(inject_queue::next_pending_conn(&c, "s-wait").is_none());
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
        // macOS 先命中旧路径退役门，其他非 Windows 平台没有终端候选。
        #[cfg(windows)]
        assert_eq!(probe_calls.load(std::sync::atomic::Ordering::SeqCst), 1);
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
        let claude = sess("s-shared-policy", SessionStatus::Waiting, 32);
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
        let c = mem();
        enq(&c, "s-gone", "hi");
        let fake = FakeInjector::ok();
        let st = state_with(vec![], fake.clone()); // 空快照 = 会话消失
        let item = inject_queue::next_pending_conn(&c, "s-gone").unwrap();

        assert_eq!(
            try_flush(&st, &item, true),
            FlushOutcome::Suspended,
            "jump 也要求快照中会话存在（红·中断挂起，W2）"
        );
        assert!(fake.recorded().is_empty(), "挂起不得投递");
        assert!(
            settle(&c, &st, &item, true, FlushOutcome::Suspended).is_ok(),
            "挂起不视为失败（行保持 pending）"
        );
        assert!(
            inject_queue::next_pending_conn(&c, "s-gone").is_some(),
            "挂起行保持 pending（不消费不失败）"
        );
        assert!(write_audit::recent_conn(&c, 10).is_empty());
    }

    /// 注入失败：mark_failed 落 failed_reason + 审计 action=fail result=failed:e；
    /// 失败行退出 pending（行保留作审计痕迹，与 dao 既有语义一致）
    #[test]
    fn inject_failure_marks_failed_and_audits() {
        let c = mem();
        enq(&c, "s-wait", "hi");
        let fake = FakeInjector::failing("定位终端失败：pid 不存在");
        let st = state_with(
            vec![sess("s-wait", SessionStatus::Waiting, 9)],
            fake.clone(),
        );
        let item = inject_queue::next_pending_conn(&c, "s-wait").unwrap();

        assert_eq!(
            try_flush(&st, &item, false),
            FlushOutcome::Failed("定位终端失败：pid 不存在".to_string())
        );
        assert!(
            settle(
                &c,
                &st,
                &item,
                false,
                FlushOutcome::Failed("定位终端失败：pid 不存在".to_string())
            )
            .is_err(),
            "注入失败返回 Err(原因)（端点失败回执数据源）"
        );
        let row = inject_queue::get_conn(&c, item.id).unwrap();
        assert_eq!(
            row.failed_reason.as_deref(),
            Some("定位终端失败：pid 不存在"),
            "mark_failed 落 failed_reason"
        );
        assert_eq!(row.sent_at, None, "失败行不得带 sent_at");
        let audits = write_audit::recent_conn(&c, 10);
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0].action, "fail");
        assert_eq!(
            audits[0].result, "failed:定位终端失败：pid 不存在",
            "失败审计携带原因（failed:e）"
        );
        assert!(
            inject_queue::next_pending_conn(&c, "s-wait").is_none(),
            "失败行退出 pending（下一跃迁不再重试同一行）"
        );
    }

    /// 审计摘要走 W5 截断口径（只存摘要防审计库膨胀）
    #[test]
    fn audit_summary_is_truncated() {
        let c = mem();
        let long = "长".repeat(super::super::normalize::AUDIT_SUMMARY_CHARS + 10);
        enq(&c, "s-wait", &long);
        let fake = FakeInjector::ok();
        let st = state_with(vec![sess("s-wait", SessionStatus::Waiting, 10)], fake);
        let item = inject_queue::next_pending_conn(&c, "s-wait").unwrap();
        let outcome = try_flush(&st, &item, false);
        assert!(settle(&c, &st, &item, false, outcome).is_ok());
        let audits = write_audit::recent_conn(&c, 10);
        assert_eq!(audits.len(), 1);
        let want =
            super::super::normalize::summarize(&long, super::super::normalize::AUDIT_SUMMARY_CHARS);
        assert_eq!(audits[0].summary, want, "summary 必须经 summarize 截断");
        assert!(
            audits[0].summary.chars().count() <= super::super::normalize::AUDIT_SUMMARY_CHARS + 1
        );
    }

    // ==== A1 写入确认（M9R Task 5）：直呼确认函数 + 小超时（避免 5s 慢测） ====

    /// 直发确认分诊行为锁（D7/T3，原 `direct_confirm_failure_returns_err` 按新
    /// 语义更新）：confirm_probe 恒 false + 假 pid（屏读必败 → 无滞留草稿证据）→
    /// 小超时轮询未中 + 屏读回查——**Windows**：分诊走 NotStuck → Submitted 中性
    /// 「已投递未确认」（旧断言「恒 Err」正是验收问题 #5 假失败的根因：屏读无
    /// 滞留 = 字已被 TUI 收进内部队列，非滞留≠失败）；**非 Windows**：分诊不可达
    /// → Failed 原文案路径保持（macOS 行为不变的任务书约束）
    #[test]
    fn direct_confirm_without_stamp_triages_by_screen_read() {
        let st = state_with_probe(
            vec![sess("s-cf", SessionStatus::Waiting, 21)],
            FakeInjector::ok(),
            std::sync::Arc::new(|_, _, _| false),
        );
        let s = sess("s-cf", SessionStatus::Waiting, 21);
        let outcome = super::super::confirm::await_direct_receipt(&st, &s, "直发确认消息", 60);
        #[cfg(windows)]
        assert!(
            matches!(outcome, super::super::confirm::DirectReceipt::Submitted),
            "Windows 假 pid 屏读必败 → 无滞留草稿 → 中性 Submitted：{outcome:?}"
        );
        #[cfg(not(windows))]
        match outcome {
            super::super::confirm::DirectReceipt::Failed(e) => assert!(
                e.contains("已注入未确认"),
                "非 Windows 分诊不可达，保持失败回执原文案：{e}"
            ),
            other => panic!("非 Windows 应保持 Failed，实际 {other:?}"),
        }
    }

    /// 工具感知行为断言（M3B 接线锁 + F2 更正，mac-reverify §四-B；T3 按 D7 分诊
    /// 语义更新）：kimi 会话直发确认（probe 恒 false）——**macOS** 上分诊不可达 →
    /// Failed，回执与纯函数选择器在本机 OS 下的产出逐字一致（证明 tool 参数真实
    /// 参与选文案）；**Windows** 上假 pid 无滞留证据 → Submitted 中性（分诊态与
    /// 工具无关；kimi 文案只在 Failed 态显现，工具 × 平台感知由 confirm.rs
    /// 表驱动测试 `direct_confirm_fail_copy_is_tool_platform_aware` 与分诊纯核
    /// `direct_triage_screen_recovery_table` 的 kimi × macos 格覆盖）
    #[test]
    fn direct_confirm_failure_receipt_is_tool_consistent() {
        let st = state_with_probe(
            vec![sess_kimi("s-cf2", SessionStatus::Waiting, 27)],
            FakeInjector::ok(),
            std::sync::Arc::new(|_, _, _| false),
        );
        let s = sess_kimi("s-cf2", SessionStatus::Waiting, 27);
        let outcome = super::super::confirm::await_direct_receipt(&st, &s, "工具感知确认消息", 60);
        #[cfg(windows)]
        assert!(
            matches!(outcome, super::super::confirm::DirectReceipt::Submitted),
            "Windows 假 pid 无滞留证据 → 中性 Submitted：{outcome:?}"
        );
        #[cfg(not(windows))]
        match outcome {
            super::super::confirm::DirectReceipt::Failed(err) => assert_eq!(
                err,
                super::super::confirm::direct_confirm_fail_copy("kimi", std::env::consts::OS,),
                "回执必须与纯函数选文案一致（工具 × 本机 OS）：{err}"
            ),
            other => panic!("macOS 分诊不可达应保持 Failed，实际 {other:?}"),
        }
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
        // state_with 的 message_source 为恒 Err 桩：read_session_messages_core
        // 经缝读失败 → false
        let st = state_with(
            vec![sess("s-sh", SessionStatus::Waiting, 23)],
            FakeInjector::ok(),
        );
        assert!(
            !super::super::confirm::session_stamp_hit(&st, "claude", "s-sh", "任意戳"),
            "读失败必须判未命中"
        );
    }

    /// flush_one 端到端确认分诊（A1 主回执闭环 + D7/T3 判据收紧，原
    /// `flush_one_end_to_end_confirm_failure` 按新语义更新）：注入 Ok + probe 恒
    /// false（小超时覆盖，无 5s 慢测）——**Windows**：屏读（假 pid）无滞留草稿 →
    /// `Submitted` 中性：行 mark_sent 消费退出 pending（消息已在 TUI 手里，重投
    /// 即双发）、审计 action=flush result=unconfirmed 与确认送达/确认失败三分、
    /// 不落 failed_reason；**非 Windows**：分诊不可达 → `Failed` 既有口径不变
    /// （mark_failed + failed:{e} + 防重警示文案全句）。注入确实发生的前提自证
    /// 两臂共守（确认分诊而非注入失败）。入队/断言全走 st.store 同一内存库
    #[test]
    fn flush_one_end_to_end_unconfirmed_triage() {
        let fake = FakeInjector::ok();
        let st = state_with_probe(
            vec![sess("s-e2f", SessionStatus::Waiting, 24)],
            fake.clone(),
            std::sync::Arc::new(|_, _, _| false),
        );
        let item_id = st.store.with(|c| enq(c, "s-e2f", "端到端确认消息"));

        let outcome = flush_one_with(&st, "s-e2f", false, Some(60));
        assert_eq!(
            fake.recorded(),
            vec![(24, "端到端确认消息".to_string())],
            "前提自证：注入确实发生（分诊发生在注入成功之后）"
        );
        #[cfg(windows)]
        {
            assert_eq!(
                outcome,
                FlushOutcome::Submitted,
                "Windows 无滞留草稿证据 → 已投递未确认（中性非失败）"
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
        }
        #[cfg(not(windows))]
        {
            let FlushOutcome::Failed(e) = outcome else {
                panic!("非 Windows 分诊不可达应保持 Failed，实际 {outcome:?}")
            };
            assert!(
                e.contains("已注入未确认（未见会话记录），请检查终端后重试"),
                "非 Windows 保持失败回执文案全句：{e}"
            );
            let (failed_reason, sent_at) = st.store.with(|c| {
                let row = inject_queue::get_conn(c, item_id).unwrap();
                (row.failed_reason, row.sent_at)
            });
            assert_eq!(
                failed_reason.as_deref(),
                Some(e.as_str()),
                "mark_failed 落 failed_reason 且与回执同源"
            );
            assert_eq!(sent_at, None, "确认失败不得落 sent_at");
            let audits = st.store.with(|c| write_audit::recent_conn(c, 10));
            assert_eq!(audits.len(), 1);
            assert_eq!(audits[0].action, "fail");
            assert_eq!(audits[0].result, format!("failed:{e}"));
        }
        assert!(
            st.store
                .with(|c| inject_queue::next_pending_conn(c, "s-e2f"))
                .is_none(),
            "行退出 pending（Submitted 防重投 / Failed 不自动重发，均不残留）"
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

        assert!(
            settle(&c, &st, &item, false, FlushOutcome::Submitted).is_ok(),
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
            vec![sess("s-sc", SessionStatus::Waiting, 25)],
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
    /// 把插队投递打成失败（busy 态无文件戳可查——裁决 A1 插队语义，flush_one 全链路）
    #[test]
    fn jump_delivery_ignores_confirm_probe() {
        let fake = FakeInjector::ok();
        let st = state_with_probe(
            vec![sess("s-jp", SessionStatus::Processing, 26)],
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
        let st = state_with(
            vec![sess("s-jg", SessionStatus::Processing, 40)],
            fake.clone(),
        );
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
        let st2 = state_with(
            vec![sess("s-jg2", SessionStatus::Processing, 41)],
            fake2.clone(),
        );
        let item2_id = st2.store.with(|c| enq(c, "s-jg2", "已被消费消息"));
        st2.store.with(|c| {
            inject_queue::mark_sent_conn(c, item2_id, chrono::Utc::now().timestamp_millis())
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
            vec![sess("s-frz", SessionStatus::Waiting, 30)],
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

    /// P2-5 启动对账：重启前遗留 pending（会话现为可输入态 Waiting）→ reconcile_once
    /// 逐会话补投——行 mark_sent + 审计 action=flush（与常规跃迁投递同内核同落账口径，
    /// 数据同源经 flush_one → try_flush → session_source）
    #[test]
    fn reconcile_flushes_pending_on_restart_like_state() {
        let fake = FakeInjector::ok();
        let st = std::sync::Arc::new(state_with(
            vec![sess("s-rec", SessionStatus::Waiting, 31)],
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
            vec![sess("s-swp", SessionStatus::Waiting, 32)],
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
            vec![sess("s-swp2", SessionStatus::Waiting, 34)],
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

    /// T9 主路径：**运行中** + jump + claude → Esc 先注入、正文后注入（序断言）
    #[test]
    fn interrupt_jump_sends_esc_before_text_when_running() {
        let inj = FakeInjector::ok();
        let st = state_with(
            vec![sess("s-int", SessionStatus::Processing, 4242)],
            inj.clone(),
        );
        st.store.with(|c| enq(c, "s-int", "插队消息"));
        // jump=true 越过 is_running 复核（既有语义）
        assert_eq!(flush_one(&st, "s-int", true), FlushOutcome::Sent);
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

    /// **E1 三家插队键序路由锁**（取代 T9 边界②「仅 claude」——codex/opencode 的
    /// Esc 语义已经两轮用户实测 + 探测定案，不再「未验不出手」）：
    /// - codex = `draft → tab → esc`（无提交回车；用户终裁「打字→Tab 入队→Esc 直插」）；
    /// - opencode = `esc → text`（Esc 打断+直插）；
    /// - kimi = 仅 `text`（排队制，无任何控制键）。
    ///
    /// 还原动作（变异）：把 [`crate::inject::mode::jump_sequence`] 任一格改回旧值
    /// （如 codex 走 claude 的 esc-first / kimi 发 Esc）→ 本测试的 ops 序断言先红。
    #[test]
    fn jump_sequence_routes_per_tool() {
        // codex：draft（无回车）→ tab → esc
        let inj = FakeInjector::ok();
        let mut s = sess("s-cx", SessionStatus::Processing, 4260);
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

        // opencode：esc → text（打断+直插）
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

        // kimi：仅正文（排队制，无 Esc/Tab）；回执 = Submitted（已投递未确认——
        // 消息进 kimi 排队态、尚未进入回合，不谎报 delivered，裁16 排队回执锁）
        let inj3 = FakeInjector::ok();
        let mut s3 = sess("s-km", SessionStatus::Processing, 4262);
        s3.agent_type = AgentType::Kimi;
        let st3 = state_with(vec![s3], inj3.clone());
        st3.store.with(|c| {
            inject_queue::enqueue_conn(c, "s-km", "kimi", "dev-1", "测试设备", "kimi 插队", 1000)
        });
        assert_eq!(
            flush_one(&st3, "s-km", true),
            FlushOutcome::Submitted,
            "kimi 排队制：运行中插队回执必须落 Submitted（不谎报 delivered）"
        );
        assert_eq!(
            inj3.ops(),
            vec!["text:kimi 插队".to_string()],
            "kimi 不得注入任何控制键（busy 直接投递=排队制）"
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

    /// T9 降级：**Esc 注入失败**仍继续投递正文（best-effort——不因中断失败丢弃消息）
    #[test]
    fn interrupt_jump_continues_when_esc_fails() {
        let inj = std::sync::Arc::new(FakeInjector {
            calls: std::sync::Mutex::new(Vec::new()),
            ops: std::sync::Mutex::new(Vec::new()),
            fail: None,
            key_fail: Some("Esc 注入失败（假体）"),
        });
        let st = state_with(
            vec![sess("s-esc", SessionStatus::Processing, 4246)],
            inj.clone(),
        );
        st.store.with(|c| enq(c, "s-esc", "仍要投递的消息"));
        let outcome = flush_one(&st, "s-esc", true);
        assert_eq!(outcome, FlushOutcome::Sent, "Esc 失败不阻断正文投递");
        let ops = inj.ops();
        assert_eq!(ops.len(), 2, "{ops:?}");
        assert_eq!(ops[0], "key:esc", "Esc 尝试在前（失败）");
        assert!(ops[1].contains("仍要投递的消息"), "正文照常投递");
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
        let inj = FakeInjector::ok();
        let st = state_with(
            vec![sess("s-turn1", SessionStatus::Processing, 4250)],
            inj.clone(),
        );
        st.store.with(|c| enq(c, "s-turn1", "插队消息"));
        let (mode, queue) = scripted(vec![
            frame(real_frames::BUSY),
            frame(real_frames::IDLE),
            frame(real_frames::IDLE),
        ]);
        let outcome = flush_one_scripted(&st, "s-turn1", true, mode);
        assert_eq!(
            outcome,
            FlushOutcome::Sent,
            "屏读到**稳定**的「回合已停」+ 投递成功 → Sent（这是修好后的形态）"
        );
        // 命中即停：三帧用完（只读 3 拍，不是读满 30 拍）
        assert_eq!(
            queue.lock().unwrap().len(),
            0,
            "只读 3 拍即命中停止（D20(a)——剩余帧必须为 0，且不得多读）"
        );
        // Esc 先于正文（T9 序保持）
        let ops = inj.ops();
        assert_eq!(ops[0], "key:esc", "{ops:?}");
        assert!(ops[1].starts_with("text:"), "{ops:?}");
        assert!(ops[1].contains("插队消息"));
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
        let inj = FakeInjector::ok();
        let st = state_with(
            vec![sess("s-turn6", SessionStatus::Processing, 4255)],
            inj.clone(),
        );
        st.store
            .with(|c| enq(c, "s-turn6", "重绘瞬态期间不该投递的消息"));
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

    /// **★ E1 主回归锁（A1 危害形态）**：运行中 claude 插队 → Esc 后屏读到
    /// **撤回态**（消息全文回输入行，夹具=戊探F s2a 真机整屏）→ **中止投递**：
    /// 零注入（正文不与残留拼接）、回执 = `NotDelivered`、行 mark_failed 退出
    /// pending、审计 result=aborted:输入行残留（spec §6 reason 口径）。
    ///
    /// 还原动作（变异）：把 `claude_input_line_has_residue` 改恒 false（无防护）
    /// → 本测试先红（注入发生 + 回执 Sent）；把防护分支删掉同理。
    #[test]
    fn interrupt_jump_aborts_on_recalled_input_residue() {
        let inj = FakeInjector::ok();
        let st = state_with(
            vec![sess("s-res", SessionStatus::Processing, 4270)],
            inj.clone(),
        );
        st.store.with(|c| enq(c, "s-res", "不得与残留拼接的消息"));
        let recall = e_stage2_screen("claude-recall-state.txt");
        assert!(
            super::super::confirm::claude_input_line_has_residue(&recall),
            "前提自证：夹具本身必须判残留（判据纯核在 confirm::tests）"
        );
        // 稳定闸需要连续 2 拍无忙帧：撤回屏 ×2 → Stopped，末帧=撤回态
        let (mode, queue) = scripted(vec![
            frame(real_frames::BUSY),
            Some(recall.clone()),
            Some(recall),
        ]);
        let outcome = flush_one_scripted(&st, "s-res", true, mode);
        assert_eq!(
            outcome,
            FlushOutcome::NotDelivered(
                super::super::confirm::INPUT_LINE_RESIDUE_REASON.to_string()
            ),
            "输入行有残留 → 中止投递（不自动清空，请人工确认）"
        );
        assert_eq!(
            queue.lock().unwrap().len(),
            0,
            "3 拍读完（稳定判停后检查残留）"
        );
        assert_eq!(
            inj.ops(),
            vec!["key:esc".to_string()],
            "中止=只发了 Esc（中断步），正文/草稿/后续按键都不得再发（正文与残留拼接=A1 危害）：{:?}",
            inj.ops()
        );
        // 落账：行 mark_failed 退出 pending（防对同一残留态重投=拼接危害）+
        // 审计 action=jump result=aborted:<原因>（spec §6 reason 口径）
        st.store.with(|c| {
            assert!(
                inject_queue::next_pending_conn(c, "s-res").is_none(),
                "中止行必须退出 pending（防 flush 循环重投）"
            );
            let audits = crate::database::dao::write_audit::recent_conn(c, 10);
            assert_eq!(audits.len(), 1, "中止恰一条审计");
            assert_eq!(audits[0].action, "jump");
            assert_eq!(
                audits[0].result,
                format!(
                    "aborted:{}",
                    super::super::confirm::INPUT_LINE_RESIDUE_REASON
                ),
                "审计 result=aborted:<原因>（与注入失败 failed:e 分列——防护动作非通道故障）"
            );
        });
    }

    /// **E1 对照锁**：Esc 后屏读到**中断态**（`Interrupted` 标记 + composer 空，
    /// 夹具=戊探F s2b 真机整屏）→ 照常投递（无残留），回执 Sent——防护不得误伤
    /// 正常插队。
    #[test]
    fn interrupt_jump_delivers_when_input_clean_after_stop() {
        let inj = FakeInjector::ok();
        let st = state_with(
            vec![sess("s-cln", SessionStatus::Processing, 4271)],
            inj.clone(),
        );
        st.store.with(|c| enq(c, "s-cln", "干净输入行的正常插队"));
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
        });
        let mut s = sess("s-cxf", SessionStatus::Processing, 4272);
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

    /// **本 bug 的如实回执锁**：运行中 claude 插队 + **全程忙屏**（等回合停窗尽）→
    /// 断言 **① 正文仍投递**（best-effort——用户消息不因中断没等到而丢）、
    /// **② 回执是 `Submitted` 而非 `Sent`**（不冒充送达：消息可能落在旧回合的内部队列
    /// 里——这正是 2026-09-22 实机 bug 的形态）。
    ///
    /// 还原动作（变异B）：把 `StillRunning => Confirmed`（等价「超时也报成功」）→
    /// 本测试的 `Submitted` 断言**先红**（那正是用户报告里的「回执 ok 但消息没落地」）；
    /// 反向变异：把 `StillRunning => Failed(_)`（超时当失败）也会先红——失败态会诱导
    /// 重试 = 对 TUI 已收下的那份双发。
    #[test]
    fn interrupt_jump_still_busy_delivers_but_reports_submitted() {
        let inj = FakeInjector::ok();
        let st = state_with(
            vec![sess("s-turn2", SessionStatus::Processing, 4251)],
            inj.clone(),
        );
        st.store.with(|c| enq(c, "s-turn2", "可能落进旧回合的消息"));
        // 三帧全忙（窗尽仍未停）
        let (mode, queue) = scripted(vec![
            frame(real_frames::BUSY),
            frame(real_frames::BUSY),
            frame(real_frames::BUSY),
        ]);
        let outcome = flush_one_scripted(&st, "s-turn2", true, mode);
        assert_eq!(
            outcome,
            FlushOutcome::Submitted,
            "**窗尽仍未读到「回合已停」→ 已投递未确认**（不冒充 Sent——这正是本 bug 的形态）"
        );
        assert_eq!(queue.lock().unwrap().len(), 0, "窗内读满 3 拍（无提前停）");
        assert_eq!(
            inj.recorded(),
            vec![(4251u32, "可能落进旧回合的消息".to_string())],
            "**best-effort：正文仍投递**（用户消息不能因中断没等到就丢）"
        );
    }

    /// **判据不可用（屏读恒 None）→ 保持既有 best-effort 口径（Sent）**：与
    /// `StillRunning` 分列的理由见 `TurnStopWait::Unverifiable`（macOS 无屏读，若因此
    /// 降级会把它的插队回执永久打成「已投递未确认」——那是编造）。
    ///
    /// 还原动作（变异C）：把 `Unverifiable => Confirmed` 改成 `=> Submitted` →
    /// 本测试先红；改成 `=> Failed(_)` 同样先红（能力缺失不得误报失败——与
    /// `jump_receipt_best_effort_when_drain_unavailable` 的既有裁决同源）。
    #[test]
    fn interrupt_jump_keeps_best_effort_when_screen_unavailable() {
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
            FlushOutcome::Sent,
            "屏读不可用 ≠ 回合没停：保持既有 best-effort 口径（投递成功 = Sent）"
        );
        assert_eq!(
            queue.lock().unwrap().len(),
            0,
            "首拍 None 即返回（不空转满窗）"
        );
        assert_eq!(inj.recorded().len(), 1, "正文照投");
    }

    /// **既有 4 条 `interrupt_jump_*` 的语义不被削弱**：空闲态 + jump（无回合可停）与
    /// 非 claude + 运行中（Esc 未实测）两条路径**都不进等回合停**（`NotApplicable`），
    /// 回执仍按投递结果定 Sent——即便屏源给了「全程忙」的帧也**不得**被消费
    /// （那两路根本不发 Esc，等回合停无从谈起）。
    ///
    /// 还原动作（变异D）：把 `interrupt_first` 的 `supports_interrupt` 条件去掉（非
    /// claude 也走等回合停）→ 本测试的**帧数断言**先红（非 claude 那格会消费 2 帧）。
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

        // ② 非 claude（kimi）+ 运行中 + jump：Esc 语义未实测 → 不发 Esc、不等回合停。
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
        // E1 裁16 排队回执锁：kimi 运行中插队回执 = Submitted（排队制不谎报 delivered），
        // 且屏源帧不得被消费（QueueOnly 无等回合停段）
        assert_eq!(
            flush_one_scripted(&st2, "s-turn5", true, mode2),
            FlushOutcome::Submitted,
            "kimi 排队制回执 = Submitted（不冒充 Sent）"
        );
        assert_eq!(
            queue2.lock().unwrap().len(),
            2,
            "非 claude 不走等回合停（屏源零消费）"
        );
        let ops2 = inj2.ops();
        assert_eq!(ops2.len(), 1, "非 claude 不得注入 Esc：{ops2:?}");
        assert!(ops2[0].starts_with("text:"));
    }
}
