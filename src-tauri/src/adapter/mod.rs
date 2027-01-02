// AgentAdapter trait + 枚举 + 会话发现调度器
// 移植自 agent-sessions agent/mod.rs，扩展支持 Codex CLI/APP 和 OpenCode

// 仅隔离实机单测限定枚举范围。空集合禁止扫描，未登记时保留全机扫描。
#[cfg(all(test, target_os = "macos"))]
pub(crate) static R3_SCAN_PIDS: Mutex<Option<Vec<sysinfo::Pid>>> = Mutex::new(None);

// 新建/恢复实机组把服务与所有本轮 TUI 都交给生产进程分类器。
#[cfg(all(test, target_os = "macos"))]
pub(crate) static R3_LAUNCH_PIDS: Mutex<Option<Vec<(sysinfo::Pid, u64)>>> = Mutex::new(None);

#[cfg(all(test, target_os = "macos"))]
pub(crate) fn r3_launch_scope() -> Option<Vec<sysinfo::Pid>> {
    let owners = R3_LAUNCH_PIDS.lock().unwrap().clone()?;
    Some(
        owners
            .into_iter()
            .map(|(pid, created)| {
                assert!(
                    crate::services::opencode_native::process_creation(pid.as_u32())
                        == Some(created),
                    "isolated launch participant changed"
                );
                pid
            })
            .collect(),
    )
}

// 独占实机进程只输出固定阶段名和相对时间，不记录 PID、目录、SID 或响应。
#[cfg(all(test, target_os = "macos"))]
pub(crate) static R3_LAUNCH_CLOCK: std::sync::OnceLock<std::time::Instant> =
    std::sync::OnceLock::new();

#[cfg(all(test, target_os = "macos"))]
pub(crate) fn r3_launch_stage(label: &'static str) {
    if let Some(start) = R3_LAUNCH_CLOCK.get() {
        eprintln!("delivery +{}ms {label}", start.elapsed().as_millis());
    }
}

pub mod cadence;
pub mod claude;
pub mod codex;
pub mod dsh;
pub mod kimi;
pub mod openclaw;
pub mod opencode;
pub mod scan_bus;
pub mod wakeup;
pub(crate) mod wakeup_coverage;
pub mod workbuddy;
pub mod zcode;

use crate::session::{
    jump_supported_for, status_sort_priority, AgentType, ProcessForm, Session, SessionStatus,
    SessionsResponse,
};
use once_cell::sync::Lazy;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};

/// 读取 CLI grace period（秒），默认 5
fn get_cli_grace_secs() -> i64 {
    crate::database::get_setting("cli_grace_secs")
        .and_then(|s| s.parse().ok())
        .unwrap_or(5)
}

/// 读取 APP grace period（秒），默认 30
fn get_app_grace_secs() -> i64 {
    crate::database::get_setting("app_grace_secs")
        .and_then(|s| s.parse().ok())
        .unwrap_or(30)
}

/// 审批等待标记的消失清理容忍窗：标记对应会话缺席快照超过该时长才删
/// （审批进入事件只发一次，扫描瞬时缺席误清会丢 Waiting 态）。
/// **单位=毫秒**——与 `now_ms`（`timestamp_millis`）同单位；标记写入侧用
/// `timestamp()` 秒，比较前必须 `ts * 1000` 归一到毫秒（F2 修复：原版直接
/// `now_ms - ts` 拿毫秒减秒，差值虚高 1000 倍，容忍窗形同虚设、标记常在
/// 一次瞬时缺席后即被误清）
const APPROVAL_MARK_ABSENCE_CLEAR_MS: i64 = 60_000;

/// 消失清理判定（F2 抽为纯函数，行为等价可测）：标记对应会话不在本轮快照、
/// 且标记年龄超过容忍窗才清。`ts_secs` 是标记写入侧单位（秒）。
fn approval_mark_should_clear(absent_from_snapshot: bool, now_ms: i64, ts_secs: i64) -> bool {
    absent_from_snapshot && now_ms - ts_secs * 1000 > APPROVAL_MARK_ABSENCE_CLEAR_MS
}

/// 陈旧等待标记的**屏读真值过期**阈值（秒）：标记的清除依赖回合推进事件
///（PostToolUse 系/Stop），但**被拒绝/中断的工具调用不产生任何清除事件**——
/// claude 拒答后 idle，approval_wait 停留 26 分钟（活体实证），卡片永挂
/// 「等待批准」、composer 直发全被拦截 = 整会话不可用。90s > 任何重绘间隙
///（carry-forward 窗 30s 的 3 倍），真实等待期屏上恒有可行动形态不受影响。
#[cfg(windows)]
pub(crate) const WAIT_MARK_STALE_SECS: i64 = 90;

/// 陈旧等待标记的**屏读真值过期**（2026-10-03 卡死事故修复，仅 Windows——
/// 屏读是 Windows 能力，非 Windows 无真值可依、维持不过期保守语义）。
///
/// 对每个「标记已超 [`WAIT_MARK_STALE_SECS`]」的会话做一次屏读复核：
/// - 终端上**仍有可行动形态**（可解析题屏：页签栏/选项块/Review——`advance_stage_
///   screen_ready`；**或**审批对话框在场——`probe_screen_dialog`）→ 真实等待，
///   保留标记；
/// - 两者皆无（claude 已 idle）→ 等待已终结（拒绝/中断的清除事件缺失）→
///   **清除审批与问题两类标记**（与会话扫描的清除族同口径）。
///
/// 屏读失败（attach 不上/进程退出）→ 不清（保守：宁可红卡残留也不误清真实等待）。
/// `probe_screen` 缝注入（测试传夹具屏，生产传 `read_screen_window`）。
#[cfg(windows)]
fn expire_stale_wait_marks_by_screen_truth(
    all_sessions: &[Session],
    wait_marks: &mut std::collections::HashMap<(String, String), i64>,
    q_marks: &mut std::collections::HashMap<(String, String), i64>,
    now_ts: i64,
    probe_screen: impl Fn(u32) -> Option<Vec<String>>,
) {
    for s in all_sessions {
        let tool = s.agent_type.tool_id().to_string();
        // 原窗的等待事实只来自原生投影，旧 SID 标记不能触发终端屏读。
        if s.agent_type == AgentType::OpenCode {
            continue;
        }
        let stale_wait = wait_marks
            .get(&(tool.clone(), s.id.clone()))
            .is_some_and(|ts| now_ts - ts > WAIT_MARK_STALE_SECS);
        let stale_q = q_marks
            .get(&(tool.clone(), s.id.clone()))
            .is_some_and(|ts| now_ts - ts > WAIT_MARK_STALE_SECS);
        if !stale_wait && !stale_q {
            continue;
        }
        let Some(lines) = probe_screen(s.pid) else {
            continue; // 屏读不可用：保守保留（不误清真实等待）
        };
        let dialog_present = crate::inject::question::advance_stage_screen_ready(&lines)
            || crate::inject::dialog::parse_dialog_options(&lines).is_some();
        if dialog_present {
            continue; // 真实等待（题屏/Review/审批对话框仍在屏上）
        }
        crate::database::dao::approval_wait::clear_wait(&tool, &s.id);
        crate::database::dao::question_wait::clear_wait(&tool, &s.id);
        wait_marks.remove(&(tool.clone(), s.id.clone()));
        q_marks.remove(&(tool.clone(), s.id.clone()));
    }
}

/// 审批等待叠加层（T3 抽出为独立函数，F3② 可测缝）：有等待标记 → 强制 Waiting。
/// 红=等待审批，**覆盖文件推导**——含污染层② codex 停更 300s 的 Waiting→Idle 强转；
/// 标记清除后自然回落文件推导（无标记不假红）
fn apply_wait_mark_overlay(session: &mut Session, marked: bool) {
    if marked {
        session.status = SessionStatus::Waiting;
    }
}

/// 问答进入判据（批次丙 T1，幽灵审批标记修复的核心裁决；纯函数可测）。
///
/// **判据锚点 = 事件的 `tool_name`**（实机取证，见 research/refs/phase2-消息注入/
/// 2026-09-21-claude-notification-message-取证.md）。claude 对 AskUserQuestion
/// 待答投递的事件序为：
/// `PreToolUse(AUQ)` → `PermissionRequest(AUQ)` → `Notification(permission_prompt)`，
/// 后两者同属审批族事件（批次甲把 `PermissionRequest|Notification` 注册为审批信号
/// → 误写 approval_wait_marks「等待审批」→ 审批红卡顶出、问答卡被 T8 隔离约束压死
/// = 图2/图3 根因）。
///
/// **为何不用 `Notification.message` 判别**（任务书原假设，实机已证伪）：
/// 真实审批与 AUQ 待答的 permission_prompt 通知 message **逐字相同**，均为
/// `Claude needs your permission`（两种场景各实测一次，原文见取证档案）——该文本
/// 不具判别力，用它会把真实审批误吞成问答、红卡永久不现。故 message 只作诊断
/// 留痕（helper 透传 + 测试可断言），不参与裁决。
///
/// **PermissionRequest 携带判别字段**：与 PreToolUse 同形的
/// `tool_name:"AskUserQuestion"` + 完整 `tool_input.questions`（实机取证）——
/// 它才是本修复可依赖的工具级判据（helper 侧对两事件都采 tool_input，
/// 见 `hook_listener::parse_hook_stdin`）。
fn is_question_entry_event(event: &crate::monitor::hooks::HookEvent) -> bool {
    event.tool_name == crate::monitor::hook_listener::ASK_USER_QUESTION_TOOL
        && matches!(
            event.event.as_str(),
            "PreToolUse" | "preToolUse" | "PermissionRequest" | "Notification"
        )
}

/// PostToolUse 族判定（F2b 打标谓词子项，决策 4）。事件名集合与
/// [`apply_hook_event_to_session`] 清除族的 PostToolUse 三形态同口径；
/// kimi 的 PermissionResult 等价物不纳入——teammate 子 agent 活动是 claude 场景，
/// 谓词从严（漏打标的代价只是一次照常提醒，误打标会吞掉真实提醒）
fn is_post_tool_use_family(event: &str) -> bool {
    matches!(event, "PostToolUse" | "postToolUse" | "PostToolUseFailure")
}

/// 子 agent 活动打标的 hook 事件新鲜度 TTL（秒）：与
/// `monitor::hooks::read_hook_events` 的读取 TTL（`now - event.ts < 30`）同口径——
/// 生产路径进来的事件天然新鲜，此闸为纵深防御（超龄事件不作为活动证据）
const SUBAGENT_FLAP_TAG_TTL_SECS: i64 = 30;

/// 单会话 hook 事件应用（T3 抽取自主循环，行为等价可测）：返回审批等待标记动作
/// ——Entry=进入（写标记）/Clear=清除（删标记）/None。
/// 红灯语义退役（计划 T3，用户裁定的「不落红」收窄再修订）：Stop 过期 → **Idle**
/// （Stop=回合结束≠等审批；等待红由审批等待持久标记承担，无标记不假红）
///
/// **问答进入分支**（函数最前，先于通用审批映射）：事件的 tool_name 为
/// AskUserQuestion（PreToolUse / PermissionRequest / 承接了工具名的 Notification，
/// 见 [`is_question_entry_event`]）→ 返回 [`HookMarkAction::QuestionEntry`] 并强制
/// Waiting。实机取证（探测档案 research/refs/phase2-消息注入/
/// 2026-09-21-claude-askuserquestion-按键语义探测.md）：问题 UI 弹出期间会话 JSONL
/// 停在 user 消息（pending tool_use 不落盘），文件推导判不出等待态——hook 事件是
/// 唯一实时识别通道（通道 A）。问答等待**不走审批 Entry**（两类标记严格隔离，硬
/// 约束①：问题标记不得触发审批红卡）
fn apply_hook_event_to_session(
    session: &mut Session,
    event: &crate::monitor::hooks::HookEvent,
    grace: &mut HashMap<u32, (i64, i64)>,
    now_ts: i64,
) -> HookMarkAction {
    // T4 F2b 打标（终审发现 C / 决策 4）：「子 agent 活动引发的跃迁」谓词 =
    // Session.active_subagent_count > 0（claude_parser 既有产出）∧ 该会话最新 hook
    // 事件 ∈ PostToolUse 族 ∧ 事件年龄 < 30s TTL。与完成识别（JSONL 文本判据）不同源
    // 不同信号，共同点是「后端判定、前端只消费布尔、永不匹配文案」。事件是当前
    // read_hook_events 放行的该会话最新事件（<30s TTL），TTL 闸在此为纵深防御；
    // 无 hook 事件的会话由调用侧归 false（无活动证据不猜）。红/等待边不受此打标
    // 影响（审批/问答族均非 PostToolUse 族，天然不打标）
    session.flap_from_subagent_activity = session.active_subagent_count > 0
        && is_post_tool_use_family(&event.event)
        && now_ts - event.ts < SUBAGENT_FLAP_TAG_TTL_SECS;
    if session.agent_type == AgentType::Claude
        && session.turn_termination == crate::session::TurnTermination::Aborted
    {
        grace.remove(&session.pid);
        if matches!(event.event.as_str(), "Stop" | "stop") {
            // 已有原生用户中断，Stop 不得把空输入区重新挂入黄灯 grace。
            return HookMarkAction::Clear;
        }
        if !matches!(event.event.as_str(), "SessionEnd" | "sessionEnd")
            && chrono::DateTime::parse_from_rfc3339(&session.last_activity_at)
                .is_ok_and(|ended| event.ts < ended.timestamp())
        {
            // 只排除可确认早于中断的事件；同秒证据没有足够精度推翻新的等待提示。
            return HookMarkAction::None;
        }
    }
    // T8+T1：AskUserQuestion 专属分支（先于 match——通用 PreToolUse 映射产
    // Processing 会覆盖问题等待态；清除族（PostToolUse/Stop/UserPromptSubmit/…）
    // 对该会话照常返回 Clear，状态链据此同时清两类标记）。
    // 注意 PostToolUse(AUQ)（答完信号）**不在** is_question_entry_event 的事件集里
    // ——它必须穿透到清除族，否则答完的标记永不清除
    if is_question_entry_event(event) {
        session.status = SessionStatus::Waiting;
        return HookMarkAction::QuestionEntry;
    }
    match event.event.as_str() {
        // 审批进入（claude Notification 已由注册侧 matcher=permission_prompt 收窄，
        // 且问答语义的事件已被上方分支截走）
        "PermissionRequest" | "Notification" => {
            session.status = SessionStatus::Waiting;
            HookMarkAction::Entry
        }
        "Stop" | "stop" => {
            // 按形态计算 grace 时长：APP 形态更长（subagent 调度场景，单步间隔长），CLI 较短
            let grace_secs = if matches!(session.form, ProcessForm::App) {
                get_app_grace_secs()
            } else {
                get_cli_grace_secs()
            };
            // 记录 grace 时间戳和时长，不直接改 status — 由 grace 判定综合决定
            grace.insert(session.pid, (event.ts, grace_secs));
            // **R03-4（Blocker B）：`Stop` 的完成证据只对 Claude 生效。**
            //
            // 为什么要按工具分：codex 自己也注册 `Stop` hook，而 codex 的 rollout/
            // thread 已给出权威的 `Aborted`/`Failed`。无条件把 Stop 当完成会把这些
            // 原生结论覆盖成 `Completed` → grace 后给出 `Idle + Completed` → 队列
            // 看到「可放行的自然终态」并误派后继。
            //
            // 两层防御：
            // 1) 只有 Claude 的 `Stop` 才是「唯一的 Claude 完成来源」（其余工具保持
            //    解析器已给的证据，`Unknown` 也不动）；
            // 2) 任何工具上已判定 `Aborted`/`Failed`/`SessionEnded` 的证据一律不得被
            //    提升为 `Completed`（先读旧值再决定，防御性断言式实现）。
            // 颜色语义（grace 黄 → 过期绿）对所有工具保持原样，本改动只碰证据字段。
            {
                use crate::session::TurnTermination;
                let prior = session.turn_termination;
                let protected = matches!(
                    prior,
                    TurnTermination::Aborted
                        | TurnTermination::Failed
                        | TurnTermination::SessionEnded
                );
                if session.agent_type == AgentType::Claude
                    && !protected
                    && prior != TurnTermination::Completed
                {
                    session.turn_termination = TurnTermination::Completed;
                }
            }
            if now_ts - event.ts < grace_secs {
                // grace 期内：保持黄灯（覆盖 JSONL 推导的 Waiting/Idle）
                if !matches!(
                    session.status,
                    SessionStatus::Processing | SessionStatus::Thinking | SessionStatus::Compacting
                ) {
                    log::debug!(
                        "Stop grace 期内（{}s）保持黄灯: pid={}, form={:?}",
                        grace_secs,
                        session.pid,
                        session.form
                    );
                    session.status = SessionStatus::Processing;
                }
            } else {
                // 过期：回合已结束 → Idle（原版此处产 Waiting=污染层①，T3 退役——
                // 「任务完成后不再假红 25 秒」回归锁见 tests::stop_expired_maps_idle_not_waiting）
                session.status = SessionStatus::Idle;
            }
            // Stop=回合结束：属计划清除清单（审批等待随回合终止解除）
            HookMarkAction::Clear
        }
        // 清除族：工具调用后/用户中断/审批完成 → 删标记（grace 清除维持原语义；
        // 状态映射 None）。kimi 的清除事件名是 PermissionResult（`[[hooks]]` 只有
        // 进入+完成两事件，F1：漏接会让审批后红灯永久不落）
        "PostToolUse" | "postToolUse" | "PostToolUseFailure" | "Interrupt" | "PermissionResult" => {
            grace.remove(&session.pid);
            // **R03-3（Blocker 2）：旧回合的完成证据不得跨回合沿用。**
            // `Interrupt` = 回合被用户中断（不是完成）；`PostToolUse*` / `PermissionResult`
            // 是回合**内**事件——两者都必须把证据清回 `Unknown`，否则上一轮 `Stop`
            // 留下的 `Completed` 会为这一轮的自动接力背书。
            if session.agent_type != AgentType::Claude
                || session.turn_termination != crate::session::TurnTermination::Aborted
            {
                session.turn_termination = crate::session::TurnTermination::Unknown;
            }
            HookMarkAction::Clear
        }
        // SessionEnd：会话终结=等待终结 → 清标记（F5②）；状态映射维持 Finished。
        // **R03-2**：会话终结**不是回合完成**——证据必须是 `SessionEnded`（自动接力
        // 不得把它当自然终态）；监控颜色不变。
        "SessionEnd" | "sessionEnd" => {
            grace.remove(&session.pid);
            session.status = SessionStatus::Finished;
            session.turn_termination = crate::session::TurnTermination::SessionEnded;
            HookMarkAction::Clear
        }
        _ => {
            // 其他事件：清 grace，正常映射
            grace.remove(&session.pid);
            let new_status = match event.event.as_str() {
                "PreToolUse" | "preToolUse" => Some(SessionStatus::Processing),
                "UserPromptSubmit" | "userPromptSubmit" => Some(SessionStatus::Thinking),
                "SessionStart" | "sessionStart" => Some(SessionStatus::Idle),
                "SessionEnd" | "sessionEnd" => Some(SessionStatus::Finished),
                _ => None,
            };
            // **R03-3（Blocker 2）：`PreToolUse` / `UserPromptSubmit` / `SessionStart`
            // 都是回合**内**或回合**前**事件 → 上一轮留下的 `Completed` 必须清回
            // `Unknown`（旧证据不得跨回合沿用）。`SessionEnd` 的 `SessionEnded` 由上面
            // 专属分支写；其余未知事件不动证据（保持既有语义）。
            if matches!(
                event.event.as_str(),
                "PreToolUse"
                    | "preToolUse"
                    | "UserPromptSubmit"
                    | "userPromptSubmit"
                    | "SessionStart"
                    | "sessionStart"
            ) {
                session.turn_termination = crate::session::TurnTermination::Unknown;
            }
            if let Some(status) = new_status {
                log::debug!(
                    "Hook event {} → {:?} for pid={}",
                    event.event,
                    status,
                    session.pid
                );
                session.status = status;
            }
            // UserPromptSubmit 属计划清除清单（用户新输入=审批等待结束）
            if matches!(
                event.event.as_str(),
                "UserPromptSubmit" | "userPromptSubmit"
            ) {
                HookMarkAction::Clear
            } else {
                HookMarkAction::None
            }
        }
    }
}

/// **测试可见性缝（R03-3 / Major 2）**：把真实 hook 应用逻辑
/// （[`apply_hook_event_to_session`]）暴露给跨模块端到端用例。生产路径不受影响。
#[cfg(test)]
pub(crate) fn apply_hook_event_for_test(
    session: &mut Session,
    event: &crate::monitor::hooks::HookEvent,
    grace: &mut HashMap<u32, (i64, i64)>,
    now_ts: i64,
) -> HmActionForTest {
    match apply_hook_event_to_session(session, event, grace, now_ts) {
        HookMarkAction::Entry => HmActionForTest::Entry,
        HookMarkAction::Clear => HmActionForTest::Clear,
        HookMarkAction::None => HmActionForTest::None,
        HookMarkAction::QuestionEntry => HmActionForTest::QuestionEntry,
    }
}

/// [`apply_hook_event_for_test`] 的动作镜像（私有枚举不出模块）。
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HmActionForTest {
    Entry,
    Clear,
    None,
    QuestionEntry,
}

/// 审批等待标记动作（hook 事件 → 标记持久化的桥）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HookMarkAction {
    /// 审批进入：写等待标记
    Entry,
    /// 清除信号：删等待标记
    Clear,
    /// 与标记无关
    None,
    /// T8 问题进入（PreToolUse ∧ AskUserQuestion）：写**问题**等待标记
    ///（与审批 Entry 分离——两类标记分表隔离，硬约束①）
    QuestionEntry,
}

/// 「无判别力 Notification」判定（T1 I1 守卫的谓词，纯函数可测）：事件是
/// Notification 且 **tool_name 为空**——即既非问答（AUQ 进入信号自带工具名、
/// 承接窗也会带）、也无任何工具级线索的「最弱形态」通知。
///
/// **实机依据（为何必须守）**：claude 的 permission_prompt 通知由**定时器**发出
/// （实测：审批请求出现后 ≈6–7s 才落一条，见取证档案 §1 三组原始时刻），且与
/// 真实审批/AUQ 待答**共用同一 message 与 notification_type**。问答标记在场时若
/// 再来一条这种裸通知，`Entry` 会写审批标记 → 端点的隔离早退把问答卡压死且**不
/// 自愈**（T1 要修的病原样回归）。
///
/// **安全边界**：问答在飞 = claude 阻塞在该问题上，不可能同时产生真实审批，故
/// 忽略该形态不会丢真审批；用户改主意走 Esc 时，清除族（PostToolUse/Stop）先清
/// 问答标记，其后的真实审批（必带 PermissionRequest 工具名）照常 Entry。
/// 带工具名的非 AUQ 事件（真实审批）**不受本守卫影响**（收窄到 tool_name 为空）。
fn is_plain_notification(event: &crate::monitor::hooks::HookEvent) -> bool {
    event.event == "Notification" && event.tool_name.is_empty()
}

/// 问答标记写入 + 审批标记清除（T1 双保险；生产主循环与测试共用同一函数——
/// 测试不得复刻本序列，否则删掉生产调用点测试仍绿）。
///
/// `q_marks` / `wait_marks` 是状态链本轮的内存镜像（叠加层与端点隔离判据读它们），
/// 与 DB 双写保持同步：DB 是跨轮持久层，内存是本轮快照。
///
/// 本内核取显式连接（可测缝：测试传内存库，零接触真实 `~/.tuvis`）；生产入口
/// [`apply_question_entry_mark`] 自取全局锁后调本函数——两处写只锁一次。
#[cfg(test)] // T9：生产扫描已改走 apply_question_event_batch 单事务路径
#[allow(clippy::too_many_arguments)] // 测试缝：显式传连接与两个内存镜像
fn apply_question_entry_mark_with(
    conn: &rusqlite::Connection,
    tool: &str,
    session_id: &str,
    event_ts: i64,
    payload: Option<&str>,
    pending_clear: bool,
    wait_marks: &mut HashMap<(String, String), i64>,
    q_marks: &mut HashMap<(String, String), i64>,
) {
    // T8：questions 载荷随标记落库（问答端点 GET 据此出卡）；载荷上限 64KB 已在
    // helper 写侧截断丢弃，此处透传。无载荷（None）→ 端点回落通道 B（会话消息
    // 扫描），见 remote/api.rs
    //
    // B4 Clear/Mark 竞态：同一次扫描里先消费 Clear、再处理 Mark，但 Clear 删库可能
    // 失败并把 spool 留待重试。此时同内容 Mark 若只刷新 ts，会续用旧 instance_id；
    // 重试 Clear 时因 ts 已新于 Clear 而跳过删除 → 旧 anchor 仍可通过。故有未消费
    // Clear 时强制换新实例：旧实例即刻失效，新 Mark 也不被旧 Clear 误删。
    if pending_clear {
        crate::database::dao::question_wait::mark_new_instance(
            conn,
            tool,
            session_id,
            event_ts,
            "等待回答",
            payload,
        );
    } else {
        crate::database::dao::question_wait::mark(
            conn,
            tool,
            session_id,
            event_ts,
            "等待回答",
            payload,
        );
    }
    q_marks.insert((tool.to_string(), session_id.to_string()), event_ts);
    // 问题等待**不得**写审批标记（硬约束①的写侧隔离）
    // T1 双保险（互斥裁决）：问答标记写入时同步清除本会话审批标记——防其他未知
    // 误标路径（先审批后问答的时序、注册面 matcher 漂移等）让两类标记并存互斥。
    // 清除族已同时清两表（Clear 分支），此处的清反面**无需**对称补偿：审批 Entry
    // 若真到来（用户改主意点了审批而不是作答），端点侧的隔离判据会让问答卡自隐，
    // 语义自洽。**无判别力 Notification 的残余面**（问答在飞时的裸通知）由主循环
    // 的 [`is_plain_notification`] 守卫拦（见该函数注释）。
    crate::database::dao::approval_wait::clear(conn, tool, session_id);
    wait_marks.remove(&(tool.to_string(), session_id.to_string()));
}

/// 记录每个 PID 最近一次 Stop 事件的 (时间戳, grace_duration_secs)，用于 grace period 判定
/// grace_duration 按进程形态区分：App 形态更长（30s），CLI 形态更短（5s）
static STOP_GRACE: Lazy<Mutex<HashMap<u32, (i64, i64)>>> = Lazy::new(|| Mutex::new(HashMap::new()));

/// 首次转绿/补插入池失败、等待下一轮重试的 (tool, session) 集合。
/// 只用于数据驱动绿卡的预过滤：**池无行不等于用户已读**，可能是 INSERT 失败；
/// 不能用“池无行”一概补插（会复活已读/过期卡）。
static PENDING_UNREAD_RETRIES: Lazy<Mutex<PendingRetries>> =
    Lazy::new(|| Mutex::new(HashMap::new()));
const PENDING_TTL_MS: i64 = 24 * 3600 * 1000;
static PENDING_LOADED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// 持久化失败（含旧快照暂不可读）后置位；待加载恢复后自动补写一次。
static PENDING_DIRTY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 待重试标记：键 = (tool, instance, sid)——R05 实例段隔离 A/B 同 ID。
type PendingRetries = HashMap<(String, String, String), i64>;

/// R05：三段键（tool、instance、sid）——instance 空串 = 非 DSH。
fn pending_key3(tool: &str, instance: &str, sid: &str) -> String {
    format!("{tool}\u{1f}{instance}\u{1f}{sid}")
}

/// 独立于 SQLite 的小文件：SQLite 写失败时仍尽量保留跨重启恢复标记。
/// 写入采用临时文件 + rename；失败只 warn（降级），内存标记仍保留供同进程重试。
fn pending_store_path() -> std::path::PathBuf {
    crate::database::connection::app_data_home()
        .join(".tuvis")
        .join("unread_pending_retries.json")
}

fn persist_pending_unread_retries_into(
    path: &std::path::Path,
    loaded: &std::sync::atomic::AtomicBool,
    dirty: &std::sync::atomic::AtomicBool,
    retries: &Mutex<PendingRetries>,
) -> bool {
    use std::sync::atomic::Ordering;
    // 启动恢复未完成时内存集合可能不含磁盘旧项：禁止覆盖，等加载成功合并后补写。
    if !loaded.load(Ordering::Acquire) {
        dirty.store(true, Ordering::Release);
        log::debug!("unread: 待重试标记尚未完成加载，暂缓落盘");
        return false;
    }
    let map: HashMap<String, i64> = retries
        .lock()
        .unwrap()
        .iter()
        .map(|((tool, instance, sid), since)| (pending_key3(tool, instance, sid), *since))
        .collect();
    let ok = persist_pending_map(path, &map);
    dirty.store(!ok, Ordering::Release);
    ok
}

fn persist_pending_unread_retries() -> bool {
    persist_pending_unread_retries_into(
        &pending_store_path(),
        &PENDING_LOADED,
        &PENDING_DIRTY,
        &PENDING_UNREAD_RETRIES,
    )
}

fn pending_backup_path(path: &std::path::Path) -> std::path::PathBuf {
    path.with_extension("json.bak")
}

/// 平台原子替换：Unix `rename` 直接覆盖；Windows 用 `ReplaceFileW`（目标不存在时
/// `MoveFileExW`）。返回 false 时调用方走“保留旧文件”的安全回退。
#[cfg(windows)]
fn replace_pending_file_atomic(tmp: &std::path::Path, path: &std::path::Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{
        MoveFileExW, ReplaceFileW, MOVEFILE_WRITE_THROUGH, REPLACEFILE_IGNORE_MERGE_ERRORS,
    };
    let wide = |p: &std::path::Path| -> Vec<u16> {
        p.as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    };
    let dst = wide(path);
    let src = wide(tmp);
    unsafe {
        let result = if path.exists() {
            ReplaceFileW(
                PCWSTR(dst.as_ptr()),
                PCWSTR(src.as_ptr()),
                PCWSTR::null(),
                REPLACEFILE_IGNORE_MERGE_ERRORS,
                None,
                None,
            )
        } else {
            MoveFileExW(
                PCWSTR(src.as_ptr()),
                PCWSTR(dst.as_ptr()),
                MOVEFILE_WRITE_THROUGH,
            )
        };
        result.is_ok()
    }
}

#[cfg(not(windows))]
fn replace_pending_file_atomic(tmp: &std::path::Path, path: &std::path::Path) -> bool {
    std::fs::rename(tmp, path).is_ok()
}

#[derive(Debug)]
enum PendingSnapshot {
    Valid(HashMap<String, i64>),
    Missing,
    Invalid,
    IoError,
}

#[derive(Debug)]
enum PendingLoad {
    Loaded(HashMap<String, i64>),
    Absent,
    Failed,
}

fn read_pending_snapshot(path: &std::path::Path) -> PendingSnapshot {
    match std::fs::read_to_string(path) {
        Ok(raw) => match serde_json::from_str::<HashMap<String, i64>>(&raw) {
            Ok(map) => PendingSnapshot::Valid(map),
            Err(_) => PendingSnapshot::Invalid,
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => PendingSnapshot::Missing,
        Err(_) => PendingSnapshot::IoError,
    }
}

/// 读取待重试快照：主文件缺失/损坏时回退 `.bak`（兼容替换过程中的崩溃窗口）。
/// `Failed` 表示读取/解析暂时失败，调用方应保留“未加载”状态并在下一轮重试。
fn load_pending_map(path: &std::path::Path) -> PendingLoad {
    let backup = pending_backup_path(path);
    match read_pending_snapshot(path) {
        PendingSnapshot::Valid(map) => PendingLoad::Loaded(map),
        PendingSnapshot::IoError => PendingLoad::Failed,
        PendingSnapshot::Missing => match read_pending_snapshot(&backup) {
            PendingSnapshot::Valid(map) => PendingLoad::Loaded(map),
            PendingSnapshot::Missing => PendingLoad::Absent,
            PendingSnapshot::Invalid | PendingSnapshot::IoError => PendingLoad::Failed,
        },
        PendingSnapshot::Invalid => match read_pending_snapshot(&backup) {
            PendingSnapshot::Valid(map) => PendingLoad::Loaded(map),
            PendingSnapshot::Missing | PendingSnapshot::Invalid | PendingSnapshot::IoError => {
                PendingLoad::Failed
            }
        },
    }
}

/// 写盘前确认权威快照可读：主文件 `IoError` 直接拒绝；主文件缺失/损坏时，
/// 只有备份 `IoError` 才拒绝。Unix 的 rename 可覆盖不可读文件，因此这个检查
/// 必须发生在**任何替换/写 tmp 之前**，不能只放在备用分支。
fn pending_snapshots_readable(path: &std::path::Path) -> bool {
    match read_pending_snapshot(path) {
        PendingSnapshot::IoError => false,
        // 主文件可读即为权威快照；损坏/缺失时备份才可能是唯一有效副本。
        PendingSnapshot::Valid(_) => true,
        PendingSnapshot::Missing | PendingSnapshot::Invalid => !matches!(
            read_pending_snapshot(&pending_backup_path(path)),
            PendingSnapshot::IoError
        ),
    }
}

/// 原子性优先的写盘：先写 tmp；直接 rename 成功（Unix）即完成。失败时**保留旧文件**
/// 为 `.bak` 再换名；换名失败则恢复旧文件，绝不先删唯一有效快照。
fn persist_pending_map(path: &std::path::Path, map: &HashMap<String, i64>) -> bool {
    if !pending_snapshots_readable(path) {
        log::warn!(
            "unread: 待重试标记旧快照暂时不可读 {}（保留旧文件，跳过落盘）",
            path.display()
        );
        return false;
    }
    let Ok(json) = serde_json::to_string(map) else {
        return false;
    };
    let tmp = path.with_extension("json.tmp");
    if let Err(e) = std::fs::write(&tmp, &json) {
        log::warn!(
            "unread: 待重试标记写入 {} 失败（降级为内存重试）: {e}",
            tmp.display()
        );
        return false;
    }
    // 写完 tmp 后、换入前再确认一次，缩小“检查后被占用/权限变化”的竞态窗口。
    if !pending_snapshots_readable(path) {
        log::warn!(
            "unread: 待重试标记换入前旧快照变为不可读 {}（保留旧文件，跳过落盘）",
            path.display()
        );
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    if replace_pending_file_atomic(&tmp, path) {
        let _ = std::fs::remove_file(pending_backup_path(path));
        return true;
    }
    replace_pending_file_with_backup(&tmp, path)
}

/// 直接 rename 失败（Windows 目标已存在）时的安全替换：先把旧文件挪为 `.bak`，
/// 再换入 tmp；任一步失败都恢复/保留旧文件。崩溃窗口由 `load_pending_map` 的
/// `.bak` 回退兜底。
fn replace_pending_file_with_backup(tmp: &std::path::Path, path: &std::path::Path) -> bool {
    let backup = pending_backup_path(path);
    let primary_snapshot = read_pending_snapshot(path);
    let backup_snapshot = read_pending_snapshot(&backup);
    if matches!(&primary_snapshot, PendingSnapshot::IoError) {
        // 主文件暂时不可读：可能只是占用/权限抖动；保留主文件与 .bak，下一轮再试。
        log::warn!(
            "unread: 待重试标记主文件暂时不可读 {}（保留现有文件，降级）",
            path.display()
        );
        let _ = std::fs::remove_file(tmp);
        return false;
    }
    let primary_valid = matches!(&primary_snapshot, PendingSnapshot::Valid(_));
    let backup_valid = matches!(&backup_snapshot, PendingSnapshot::Valid(_));
    let primary_exists = match path.try_exists() {
        Ok(exists) => exists,
        Err(e) => {
            log::warn!(
                "unread: 无法确认待重试标记主文件状态 {}（保留现有文件，降级）: {e}",
                path.display()
            );
            let _ = std::fs::remove_file(tmp);
            return false;
        }
    };

    // 主文件已损坏/不可用，而 .bak 是唯一有效快照：只移除损坏主文件，绝不覆盖 .bak。
    // 若 tmp 换入失败，.bak 仍可供下次启动恢复。
    if !primary_valid && backup_valid {
        if primary_exists {
            if let Err(e) = std::fs::remove_file(path) {
                log::warn!(
                    "unread: 待重试标记损坏主文件无法移除 {}（保留 .bak，降级）: {e}",
                    path.display()
                );
                let _ = std::fs::remove_file(tmp);
                return false;
            }
        }
        if let Err(e) = std::fs::rename(tmp, path) {
            log::warn!("unread: 待重试标记换入失败（保留唯一有效 .bak 供恢复）: {e}");
            let _ = std::fs::remove_file(tmp);
            return false;
        }
        let _ = std::fs::remove_file(&backup);
        return true;
    }

    // 无主文件且无有效备份：无旧快照可保；直接换入，失败则保持原状。
    if !primary_exists {
        if std::fs::rename(tmp, path).is_ok() {
            let _ = std::fs::remove_file(&backup);
            return true;
        }
        log::warn!(
            "unread: 待重试标记无主文件时换入失败 {}（降级）",
            path.display()
        );
        let _ = std::fs::remove_file(tmp);
        return false;
    }

    // 主文件存在（有效，或双方都无效）：保留主文件为 .bak 后再换入。
    let _ = std::fs::remove_file(&backup);
    if let Err(e) = std::fs::rename(path, &backup) {
        log::warn!(
            "unread: 待重试标记替换前无法保留旧文件 {}（保留原文件，降级）: {e}",
            path.display()
        );
        let _ = std::fs::remove_file(tmp);
        return false;
    }
    if let Err(e) = std::fs::rename(tmp, path) {
        if let Err(e2) = std::fs::rename(&backup, path) {
            log::warn!(
                "unread: 待重试标记替换失败且旧文件恢复失败（load 将回退 .bak）: {e} / {e2}"
            );
        }
        let _ = std::fs::remove_file(tmp);
        return false;
    }
    let _ = std::fs::remove_file(&backup);
    true
}

/// 恢复持久化的待重试标记，并清理 24h 过期项。
/// 只有成功读取或确认文件不存在才置位 `loaded`；临时 I/O/解析失败留给下一轮重试。
fn load_pending_unread_retries_into(
    path: &std::path::Path,
    loaded: &std::sync::atomic::AtomicBool,
    retries: &Mutex<PendingRetries>,
) {
    use std::sync::atomic::Ordering;
    if loaded.load(Ordering::Acquire) {
        return;
    }
    match load_pending_map(path) {
        PendingLoad::Loaded(map) => {
            let now = chrono::Utc::now().timestamp_millis();
            let mut guard = retries.lock().unwrap();
            for (key, since) in map {
                if now.saturating_sub(since) > PENDING_TTL_MS {
                    continue;
                }
                // R05：键为三段（tool\u{1f}instance\u{1f}sid）；两段 = legacy 旧条目
                //（instance 空串），逐字保留语义。
                let parts: Vec<&str> = key.split('\u{1f}').collect();
                if let [tool, instance, sid] = parts[..] {
                    guard
                        .entry((tool.to_string(), instance.to_string(), sid.to_string()))
                        .or_insert(since);
                } else if let [tool, sid] = parts[..] {
                    guard
                        .entry((tool.to_string(), String::new(), sid.to_string()))
                        .or_insert(since);
                }
            }
            loaded.store(true, Ordering::Release);
        }
        PendingLoad::Absent => loaded.store(true, Ordering::Release),
        PendingLoad::Failed => {
            log::debug!("unread: 待重试标记暂时不可读，下一轮扫描重试");
        }
    }
}

fn load_pending_unread_retries() {
    load_pending_unread_retries_into(
        &pending_store_path(),
        &PENDING_LOADED,
        &PENDING_UNREAD_RETRIES,
    );
    // 之前落盘被旧快照不可读拦下：恢复后把内存新增项与磁盘旧项合并，再补写一次。
    if PENDING_LOADED.load(std::sync::atomic::Ordering::Acquire)
        && PENDING_DIRTY.load(std::sync::atomic::Ordering::Acquire)
    {
        persist_pending_unread_retries();
    }
}

/// 每轮清理内存中超过 24h 的待重试标记；有变化才落盘（避免每 3s 写放大）。
fn prune_pending_unread_retries(now_ms: i64) {
    let changed = {
        let mut guard = PENDING_UNREAD_RETRIES.lock().unwrap();
        let before = guard.len();
        guard.retain(|_, since| now_ms.saturating_sub(*since) <= PENDING_TTL_MS);
        guard.len() != before
    };
    if changed {
        let _ = persist_pending_unread_retries();
    }
}

struct PendingRetryStore<'a> {
    path: std::path::PathBuf,
    loaded: &'a std::sync::atomic::AtomicBool,
    dirty: &'a std::sync::atomic::AtomicBool,
    retries: &'a Mutex<PendingRetries>,
}

impl<'a> PendingRetryStore<'a> {
    #[cfg(test)]
    fn new(
        path: std::path::PathBuf,
        loaded: &'a std::sync::atomic::AtomicBool,
        dirty: &'a std::sync::atomic::AtomicBool,
        retries: &'a Mutex<PendingRetries>,
    ) -> Self {
        Self {
            path,
            loaded,
            dirty,
            retries,
        }
    }

    fn global() -> PendingRetryStore<'static> {
        PendingRetryStore {
            path: pending_store_path(),
            loaded: &PENDING_LOADED,
            dirty: &PENDING_DIRTY,
            retries: &PENDING_UNREAD_RETRIES,
        }
    }

    /// R05（复审 P2）：键含实例段——A/B 同 ID 的重试互不借用。
    fn mark_with_instance(
        &self,
        tool: &str,
        sid: &str,
        instance: Option<&str>,
        since_ms: i64,
        persist: bool,
    ) -> bool {
        let changed = {
            let mut guard = self.retries.lock().unwrap();
            match guard.entry((
                tool.to_string(),
                instance.unwrap_or("").to_string(),
                sid.to_string(),
            )) {
                std::collections::hash_map::Entry::Occupied(_) => false,
                std::collections::hash_map::Entry::Vacant(e) => {
                    e.insert(since_ms);
                    true
                }
            }
        };
        if persist && changed {
            let _ = persist_pending_unread_retries_into(
                &self.path,
                self.loaded,
                self.dirty,
                self.retries,
            );
        }
        changed
    }

    /// R05：键含实例段的清除。
    fn clear_with_instance(
        &self,
        tool: &str,
        sid: &str,
        instance: Option<&str>,
        persist: bool,
    ) -> bool {
        let changed = self
            .retries
            .lock()
            .unwrap()
            .remove(&(
                tool.to_string(),
                instance.unwrap_or("").to_string(),
                sid.to_string(),
            ))
            .is_some();
        if persist && changed {
            let _ = persist_pending_unread_retries_into(
                &self.path,
                self.loaded,
                self.dirty,
                self.retries,
            );
        }
        changed
    }

    /// R05：键含实例段的读取。
    fn since_with_instance(&self, tool: &str, sid: &str, instance: Option<&str>) -> Option<i64> {
        self.retries
            .lock()
            .unwrap()
            .get(&(
                tool.to_string(),
                instance.unwrap_or("").to_string(),
                sid.to_string(),
            ))
            .copied()
    }
}

#[cfg(test)]
fn mark_unread_retry(tool: &str, sid: &str, since_ms: i64, persist: bool) -> bool {
    PendingRetryStore::global().mark_with_instance(tool, sid, None, since_ms, persist)
}

/// R05（复审残留）：键含实例段的清除——A/B 同 ID 的旧 pending 互不影响。
fn clear_unread_retry_with_instance(
    tool: &str,
    sid: &str,
    instance: Option<&str>,
    persist: bool,
) -> bool {
    // R05：与单卡路径同源——global store 的 clear_with_instance（含持久化）。
    PendingRetryStore::global().clear_with_instance(tool, sid, instance, persist)
}

/// 首次转绿入池（生产同步入口的可注入核心）：
/// 允许插入 → 成功清 pending；失败登记 pending（自动落盘）；不允许插入 → 清 pending。
#[allow(clippy::too_many_arguments)]
fn insert_first_green_unread(
    pending: &PendingRetryStore<'_>,
    tool: &str,
    sid: &str,
    record: &crate::database::dao::unread::UnreadSessionRecord,
    prev_status: Option<&str>,
    read_at: Option<i64>,
    activity: Option<i64>,
    pending_since: Option<i64>,
    now_ms: i64,
    upsert: &dyn Fn(&crate::database::dao::unread::UnreadSessionRecord) -> bool,
) -> bool {
    let instance = record.dsh_instance_id.as_deref();
    if !unread_insert_allowed(prev_status, read_at, activity, pending_since) {
        pending.clear_with_instance(tool, sid, instance, true);
        return false;
    }
    if upsert(record) {
        pending.clear_with_instance(tool, sid, instance, true);
        true
    } else {
        pending.mark_with_instance(tool, sid, instance, now_ms, true);
        false
    }
}

/// 转绿补插（生产同步入口的可注入核心）：有 pending 才补插；本次已读或池行已存在
/// → 清 pending；无 pending 且池行存在 → 仅刷新展示字段。
#[allow(clippy::too_many_arguments)]
fn retry_pending_unread(
    pending: &PendingRetryStore<'_>,
    tool: &str,
    sid: &str,
    record: &crate::database::dao::unread::UnreadSessionRecord,
    read_at_of: &dyn Fn(&str) -> Option<i64>,
    upsert: &dyn Fn(&crate::database::dao::unread::UnreadSessionRecord) -> bool,
    refresh: &dyn Fn(&crate::database::dao::unread::UnreadSessionRecord) -> bool,
) -> bool {
    // 无 pending 时只做一次 UPDATE；有 pending 才读墓碑，避免常态绿卡多一次 DB 查询。
    // R05：store 键含实例段（record 携带）。
    let instance = record.dsh_instance_id.as_deref();
    if pending.since_with_instance(tool, sid, instance).is_none() {
        refresh(record);
        return false;
    }
    let since = pending
        .since_with_instance(tool, sid, instance)
        .expect("pending existence checked above");
    if !retry_insert_allowed(since, read_at_of(sid)) {
        pending.clear_with_instance(tool, sid, instance, true);
        return false;
    }
    // UPDATE 命中 = 池行已在；展示字段照常刷新，但不得重复插入。
    if refresh(record) {
        pending.clear_with_instance(tool, sid, instance, true);
        return false;
    }
    if upsert(record) {
        pending.clear_with_instance(tool, sid, instance, true);
        true
    } else {
        pending.mark_with_instance(tool, sid, instance, since, true);
        false
    }
}

/// R05：含实例段的待重试查询（A/B 同 ID 互不借用）。
fn unread_retry_pending_with_instance(tool: &str, instance: &str, sid: &str) -> bool {
    PENDING_UNREAD_RETRIES.lock().unwrap().contains_key(&(
        tool.to_string(),
        instance.to_string(),
        sid.to_string(),
    ))
}

/// R05：含实例段的待重试 since 查询。
fn unread_retry_pending_since_with_instance(
    tool: &str,
    sid: &str,
    instance: Option<&str>,
) -> Option<i64> {
    PENDING_UNREAD_RETRIES
        .lock()
        .unwrap()
        .get(&(
            tool.to_string(),
            instance.unwrap_or("").to_string(),
            sid.to_string(),
        ))
        .copied()
}

/// 补插时，只有**本次转绿之后**发生的已读才取消重试；旧回合的墓碑不能阻止新回合。
fn retry_insert_allowed(pending_since_ms: i64, read_at: Option<i64>) -> bool {
    read_at.is_none_or(|t| t < pending_since_ms)
}

fn session_activity_ms(s: &Session) -> Option<i64> {
    crate::monitor::subagents::iso_to_ms(&s.last_activity_at)
}

/// 活动时间是否“可能是当前回合”（用于无待重试标记时的兜底）。
/// Codex APP 的 `threads.updated_at` 是**秒级**：同一秒内的新回合不能因为
/// 墓碑毫秒值更大就被判成已读；对秒级活动留 999ms 不确定性，宁可允许通知。
fn activity_may_be_after(activity_ms: i64, read_at_ms: i64) -> bool {
    if activity_ms % 1000 == 0 {
        activity_ms.saturating_add(999) >= read_at_ms
    } else {
        activity_ms > read_at_ms
    }
}

/// 墓碑是否覆盖了当前活动（本回合已读）：
/// * 毫秒级活动：`read_at >= activity`；
/// * 秒级活动：必须严格晚于该秒（`read_at > activity + 999`）才算已读。
fn read_covers_activity(read_at_ms: i64, activity_ms: i64) -> bool {
    !activity_may_be_after(activity_ms, read_at_ms)
}

/// 首次转绿 INSERT 是否应因“本回合已读”而跳过：
/// * 有待重试标记：墓碑 >= since（本次转绿后）→ 跳过；
/// * 无标记（含重启后标记丢失）：墓碑 >= 卡片最后活动 → 视为本回合已读，跳过；
///   旧回合墓碑 < 当前回合活动 → 允许插入。
fn insert_should_skip_for_read(
    pending_since_ms: Option<i64>,
    read_at: Option<i64>,
    activity_ms: Option<i64>,
) -> bool {
    match pending_since_ms {
        Some(since) => !retry_insert_allowed(since, read_at),
        None => match (read_at, activity_ms) {
            (Some(read), Some(activity)) => read_covers_activity(read, activity),
            _ => false,
        },
    }
}

/// 首次入池的统一判据：本回合已读 → 不插；prev=None + 墓碑 → 只有活动可能属于
/// 当前回合才允许（旧卡不得复活）；其余沿用迁移触发规则。
fn unread_insert_allowed(
    prev: Option<&str>,
    read_at: Option<i64>,
    activity_ms: Option<i64>,
    pending_since_ms: Option<i64>,
) -> bool {
    if insert_should_skip_for_read(pending_since_ms, read_at, activity_ms) {
        return false;
    }
    if prev.is_none() {
        if let Some(read) = read_at {
            return activity_ms.is_some_and(|a| activity_may_be_after(a, read));
        }
    }
    insert_allowed(prev, read_at.is_some())
}

/// 数据驱动绿卡预过滤的保留判据：待重试优先，否则沿用“上一轮绿 + 池无行 ⇒ 剔除”。
fn keep_green_card(was_green_prev: bool, pool_has_row: bool, retry_pending: bool) -> bool {
    retry_pending || !codex_green_card_should_drop(was_green_prev, pool_has_row)
}

/// 通用进程信息
#[derive(Debug, Clone)]
pub struct AgentProcess {
    pub pid: u32,
    pub cpu_usage: f32,
    pub cwd: Option<std::path::PathBuf>,
    /// 可执行路径（宿主判定 / classify_form 的关键输入；review F2 起 App 宿主判定依赖）
    pub exe: Option<std::path::PathBuf>,
    pub form: ProcessForm,
}

/// Hook 事件名大小写格式
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookEventCase {
    PascalCase,
    CamelCase,
    None,
}

/// MCP 配置格式
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpFormat {
    Json,
    Toml,
    Jsonc,
}

/// Agent 适配器 trait — 每个工具实现此接口
pub trait AgentAdapter: Send + Sync {
    fn name(&self) -> &'static str;
    fn agent_type(&self) -> AgentType;
    fn process_names(&self) -> &'static [&'static str];
    fn find_processes(&self, system: &System) -> Vec<AgentProcess>;
    fn base_dir(&self) -> std::path::PathBuf;

    /// 解析该工具的会话。**会话扫描预算契约**（详见 `monitor::session_scan` 模块文档
    /// 与 AGENTS.md「Agent Adapter 模式」）：
    /// - L1 零进程零解析：编排层（`scan_bus` 的每轮扫描）保证本工具进程为空时**不会调用**
    ///   本方法，且有遍历全部注册 adapter 的防回归测试；实现侧仍应自带空判早退作
    ///   纵深防御；
    /// - L2/L3 文件类解析必须走 `monitor::session_scan::SessionFileScan`
    ///   （(mtime,size) 摘要缓存 + 「纯内容产物 / 时间叠加」拆分；无界历史扫描
    ///   限 24h 新鲜窗口），禁止裸 `read_recent_lines` 每轮全量重扫历史；
    /// - SQLite 类工具（查询即过滤，如 opencode/zcode）豁免 L2/L3，仅受 L1 约束。
    fn find_sessions(&self, processes: &[AgentProcess]) -> Vec<Session> {
        let _ = processes;
        Vec::new()
    }

    /// 取走本实例暂存的心跳观测（pid → sessionId）。NEEDS_FIX Important-B 终验：
    /// WorkBuddy 解析期只暂存到 **per-call 实例槽**（adapter 实例随
    /// `enabled_adapters()` 每轮新建，归属边界 = 本次扫描调用），遍历段在解析后
    /// 统一取走并入 WalkedScan，提交段（有效扫描）落 LAST_SEEN 表。默认空——
    /// 无观测机制的 adapter 不实现。
    fn take_heartbeat_observations(&self) -> Vec<(u32, String)> {
        Vec::new()
    }

    /// 候选 `/file` 冲突证据：随同一次扫描返回展示层抑制前同 ID 冲突列表（无共享槽）。
    fn find_sessions_with_conflicts(
        &self,
        processes: &[AgentProcess],
    ) -> (Vec<Session>, Vec<String>) {
        (self.find_sessions(processes), Vec::new())
    }

    fn hook_supported(&self) -> bool {
        false
    }
    fn hook_event_case(&self) -> HookEventCase {
        HookEventCase::None
    }
    fn hook_events(&self) -> Vec<&'static str> {
        Vec::new()
    }
    /// 指定事件的注册 matcher（T2，issue #74）：claude 的 Notification 按
    /// notification_type 过滤，官方注册形态
    /// `{"Notification":[{"matcher":"permission_prompt","hooks":[...]}]}`——
    /// 审批等待通知即 `permission_prompt` 类型（比弹窗晚约 6 秒，先被应答则不触发，
    /// 调研 §2.1）。其余事件/工具返回 None → 注册器落空 matcher（现行形态不变）
    fn hook_event_matcher(&self, _event: &str) -> Option<&'static str> {
        None
    }
    fn hook_config_path(&self) -> Option<std::path::PathBuf> {
        None
    }

    fn mcp_format(&self) -> McpFormat {
        McpFormat::Json
    }
    fn mcp_config_path(&self) -> Option<std::path::PathBuf> {
        None
    }
    /// JSON 类配置中 MCP 服务器段的键路径（读-改-写只动该子树，未知键与原键序
    /// 保留）。默认顶层 `mcpServers`（Claude/WorkBuddy/Kimi 同构）；OpenCode 为
    /// 顶层 `mcp`；ZCode 为嵌套 `mcp.servers`。仅 McpFormat::Json/Jsonc 消费
    fn mcp_json_section(&self) -> &'static [&'static str] {
        &["mcpServers"]
    }

    fn skill_dirs(&self) -> Vec<std::path::PathBuf> {
        Vec::new()
    }

    fn subagent_dir(&self) -> Option<std::path::PathBuf> {
        None
    }

    fn plugin_dirs(&self) -> Vec<std::path::PathBuf> {
        Vec::new()
    }
    fn plugin_config_paths(&self) -> Vec<std::path::PathBuf> {
        Vec::new()
    }
}

/// 已注册工具 id 列表（登记顺序即扫描/展示顺序）
pub const TOOL_IDS: &[&str] = &[
    "claude",
    "codex",
    "opencode",
    "openclaw",
    "kimi",
    "workbuddy",
    "zcode",
    "dsh",
];

/// 工具 id → adapter 的唯一登记处。新增工具只需在此加一行（+ 其 adapter 文件），
/// 服务层（mcp/skill/plugin/preset/resource/detector）统一经此分发，无需各自加 arm
pub fn adapter_by_id(tool_id: &str) -> Option<Box<dyn AgentAdapter>> {
    match tool_id {
        "claude" => Some(Box::new(claude::ClaudeAdapter)),
        "codex" => Some(Box::new(codex::CodexAdapter)),
        "opencode" => Some(Box::new(opencode::OpenCodeAdapter)),
        "openclaw" => Some(Box::new(openclaw::OpenClawAdapter)),
        "kimi" => Some(Box::new(kimi::KimiAdapter)),
        "workbuddy" => Some(Box::new(workbuddy::WorkBuddyAdapter::new())),
        "zcode" => Some(Box::new(zcode::ZCodeAdapter)),
        "dsh" => Some(Box::new(dsh::DshAdapter)),
        _ => None,
    }
}

/// 全部已注册 adapter（会话扫描、工具检测的调度入口）
pub fn all_adapters() -> Vec<Box<dyn AgentAdapter>> {
    TOOL_IDS
        .iter()
        .filter_map(|&id| adapter_by_id(id))
        .collect()
}

/// 仅已启用（设置-工具管理中勾选）工具的 adapter。
/// W5：会话扫描等用户可见入口使用；管理类入口（工具设置/资源扫描）仍走
/// all_adapters()/all_adapters_with_ids()，保证未勾选工具可重新开启。
/// 行缺失视为启用（get_tool_enabled 的防御语义），老用户升级零感知
pub fn enabled_adapters() -> Vec<Box<dyn AgentAdapter>> {
    TOOL_IDS
        .iter()
        .filter(|id| crate::database::dao::agent_tool::get_tool_enabled(id))
        .filter_map(|id| adapter_by_id(id))
        .collect()
}

/// 全部已注册 (工具 id, adapter)（资源扫描等需要 id 的场景）
pub fn all_adapters_with_ids() -> Vec<(&'static str, Box<dyn AgentAdapter>)> {
    TOOL_IDS
        .iter()
        .filter_map(|&id| adapter_by_id(id).map(|a| (id, a)))
        .collect()
}

/// 共享 System 实例 — 每轮询周期刷新一次，所有 adapter 共用
static SHARED_SYSTEM: Mutex<Option<System>> = Mutex::new(None);

/// 获取共享进程快照锁。锁内 panic 后旧 System 可能已不一致，丢弃并清除 poison，
/// 让下一轮通过 `get_or_insert_with(System::new)` 重建，而不是每轮持续 panic。
fn lock_shared_system(lock: &Mutex<Option<System>>) -> MutexGuard<'_, Option<System>> {
    match lock.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            let mut guard = poisoned.into_inner();
            *guard = None;
            lock.clear_poison();
            log::error!("adapter: 共享 System 锁已污染，丢弃旧状态并重建");
            guard
        }
    }
}

/// 最近一轮「进程刷新段」耗时（毫秒）：扫描总线把它写入 scan_bus_stats.json，
/// 作为 F8（≤25ms）验收的数据源（R4）
static LAST_PROCESS_REFRESH_MS: AtomicU64 = AtomicU64::new(0);

/// 卡面 CPU 是展示值，低频采样；OpenClaw 的状态判定另走逐扫描刷新。
const DISPLAY_CPU_SAMPLE_INTERVAL: Duration = Duration::from_secs(30);

/// 最近一轮扫描中「有进程在跑」的工具 id（升序去重）。
/// **唯一写入点**是 `get_all_sessions_commit`：记录 `find_processes` 结果，并
/// 对 WorkBuddy 合并同一轮共享 `System` 快照中的宿主判定。只复用本轮已刷新的进程事实；
/// 禁止为「未覆盖工具是否在跑」另起第二套进程刷新器（2026-10-31 用户裁决）。
static RUNNING_TOOL_IDS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// 单测哨兵（Important-2）：历史会话登记（状态提交）的调用计数——提交段专属。
/// `walk_phase_alone_performs_no_state_commits` 据此断言遍历段零登记。
#[cfg(test)]
static COMMIT_REGISTER_CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 最近一轮在跑工具 id（升序去重；未扫描时为空）
pub(crate) fn running_tool_ids() -> Vec<String> {
    RUNNING_TOOL_IDS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// 记录在跑工具（调用方只传工具 id；排序去重在此统一完成）
fn record_running_tools<'a>(ids: impl Iterator<Item = &'a str>) {
    let mut v: Vec<String> = ids.map(str::to_string).collect();
    v.sort();
    v.dedup();
    *RUNNING_TOOL_IDS.lock().unwrap_or_else(|e| e.into_inner()) = v;
}

/// WorkBuddy 的 adapter 进程集合由新鲜会话心跳驱动；额外并入同轮 System 快照中的
/// WorkBuddy 宿主事实，避免「应用空闲、无心跳」时把无事件工具误判为未运行。
fn record_running_tools_with_workbuddy_host<'a>(
    ids: impl Iterator<Item = &'a str>,
    workbuddy_host_alive: bool,
) {
    let host_id = workbuddy_host_alive.then_some("workbuddy");
    record_running_tools(ids.chain(host_id));
}

/// 最近一轮进程刷新耗时（毫秒）
pub(crate) fn last_process_refresh_ms() -> u64 {
    LAST_PROCESS_REFRESH_MS.load(Ordering::Relaxed)
}
/// 只提取可用于测速的会话身份，不复制消息正文或项目路径。
#[doc(hidden)]
pub fn select_codex_app_ids(sessions: &[crate::session::Session]) -> Vec<String> {
    use crate::session::{AgentType, ProcessForm, SessionStatus};
    sessions
        .iter()
        .filter(|session| {
            session.agent_type == AgentType::Codex
                && session.form == ProcessForm::App
                && session.status != SessionStatus::Finished
        })
        .map(|session| session.id.clone())
        .collect()
}

/// 仅读取现有扫描总线快照的身份列，不复制消息正文或项目路径。
pub fn cached_codex_app_ids() -> Option<Vec<String>> {
    crate::adapter::scan_bus::snapshot()
        .as_ref()
        .map(|snapshot| select_codex_app_ids(&snapshot.data.sessions))
}

/// 未核验行维持原来的工具、DSH 实例和 SID 口径。只有同批已核验窗可另立身份。
pub fn dedup_sessions(sessions: &mut Vec<Session>, windows: &opencode::OpenCodeWindows) {
    let mut seen = HashSet::new();
    sessions.retain(|s| {
        let window = windows.for_session(s).map(|w| w.identity.as_str());
        seen.insert((
            s.agent_type.tool_id(),
            s.dsh_instance_id.clone().unwrap_or_default(),
            s.id.clone(),
            window,
        ))
    });
}

fn status_cache_key(s: &Session, windows: &opencode::OpenCodeWindows) -> String {
    if let Some(w) = windows.for_session(s) {
        return opencode::window_session_key(&w.identity, &s.id);
    }
    match &s.dsh_instance_id {
        Some(inst) => format!("{inst}\u{1f}{}", s.id),
        None => s.id.clone(),
    }
}

/// 原窗 Idle 占位不代表已核实的空闲。缓存与暂离必须使用同一状态。
fn effective_status(s: &Session, windows: &opencode::OpenCodeWindows) -> String {
    if windows
        .for_session(s)
        .is_some_and(|w| !w.runtime_state_known)
    {
        "Unknown".to_owned()
    } else {
        format!("{:?}", s.status)
    }
}

fn retain_visible_sessions(
    sessions: &mut Vec<Session>,
    windows: &opencode::OpenCodeWindows,
    dismissals: &HashSet<(String, String, String)>,
) {
    sessions.retain(|s| {
        let scope = windows
            .for_session(s)
            .map(|w| opencode::window_session_key(&w.identity, &s.id))
            .unwrap_or_else(|| s.id.clone());
        !dismissals.contains(&(
            s.agent_type.tool_id().to_owned(),
            scope,
            effective_status(s, windows).to_lowercase(),
        ))
    });
}

/// 兼容入口：委托扫描总线读共享快照（冷启动无快照时同步首扫）。
/// 生产路径已统一走 `scan_bus`（单飞/版本/看门狗都在那里）；保留本函数给
/// 集成测试与外部调用方，**不得**在此另起第二套单飞或快照。
pub fn get_all_sessions() -> SessionsResponse {
    crate::adapter::scan_bus::current_or_scan()
}

/// T8：问题事件的 tool_input 载荷提取（QuestionEntry 写标记时随行落库——questions
/// 原文 JSON 透传，上限 64KB 已在 helper 写侧约束）
fn event_payload(event: Option<&crate::monitor::hooks::HookEvent>) -> Option<&str> {
    event.and_then(|e| e.tool_input.as_deref())
}

/// 进程名归一：取 basename（兼容 `/`、`\` 两种分隔符）→ 小写 → 去 `.exe`。
/// sysinfo 各平台 name 形态不一（Windows 实测带 `.exe`，macOS 多为裸名），
/// 候选匹配与白名单构建统一走此口径，避免大小写/扩展名差异导致漏配
pub(crate) fn bare_name(name: &str) -> String {
    let base = name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(name)
        .to_lowercase();
    base.strip_suffix(".exe").unwrap_or(&base).to_string()
}

/// npm-shim 宿主解释器：工具实际进程名常是解释器（node/bun 等），
/// 两段式第二段必须读其 cmd 才能判定，宿主判定也须放行这些名字
pub(crate) const INTERPRETER_PROCESS_NAMES: &[&str] = &["node", "bun", "python", "python3", "deno"];

/// 工具 id → 宿主进程名（小写裸名）。**单一事实源**：两段式候选白名单与
/// `monitor::host::tool_host_alive_in` 的预滤共用本表——表里漏一个名字，
/// 第二段就不读该进程的 exe/cmd，宿主判不出、该工具整批卡片被过滤。
/// 条目来源以 `monitor/host.rs::is_host_process` 的现有判据为准：
/// - workbuddy：Windows 安装形态 WorkBuddy.exe；macOS 主可执行体是 Electron；
/// - codex：Windows MSIX 桌面端 ChatGPT.exe / macOS chatgpt.app 主进程 / codex.app 主进程；
/// - zcode：Electron APP 主进程可执行名恰为 ZCode（macOS）/ ZCode.exe（Windows）；
/// - dsh：桌面宿主 DeepSeek Harness(.exe)；web 宿主是 node（解释器表覆盖，靠 cmdline 判定）。
pub(crate) const HOST_PROCESS_NAMES: &[(&str, &[&str])] = &[
    ("workbuddy", &["workbuddy", "electron"]),
    ("codex", &["chatgpt", "codex"]),
    ("zcode", &["zcode"]),
    ("dsh", &["deepseek harness"]),
];

/// 该工具的宿主进程名表（未登记工具返回空表）
pub(crate) fn host_process_names(tool_id: &str) -> &'static [&'static str] {
    HOST_PROCESS_NAMES
        .iter()
        .find(|(id, _)| *id == tool_id)
        .map(|(_, names)| *names)
        .unwrap_or(&[])
}

/// 该进程名是否可能承载该工具的宿主：命中宿主名表，或（npm-shim 场景）是解释器
pub(crate) fn name_may_host_tool(name: &str, tool_id: &str) -> bool {
    INTERPRETER_PROCESS_NAMES.contains(&name) || host_process_names(tool_id).contains(&name)
}

/// 扫描候选进程名白名单（全部小写归一、升序去重）。
///
/// 两段式进程刷新的第一段只读名字层，第二段仅对候选 PID 读 cmd/cwd/exe/cpu。
/// 白名单 = 解释器表（npm-shim 宿主）+ **宿主名表**（单一事实源，见
/// [`HOST_PROCESS_NAMES`]）+ 全部 adapter 声明的 `process_names()`（经 [`bare_name`] 归一）。
/// 宿主名表与 `monitor::host::tool_host_alive_in` 的预滤同源：这张表漏一个名字，
/// 第二段就不读该进程的 exe/cmd，宿主判不出、该工具整批卡片被过滤。
/// 取舍：macOS 上全部 Electron 应用都会进候选集（多读若干进程的 cmd/cwd/exe），
/// 仍是全部进程的极小子集（约数十个），换取 WorkBuddy 桌面端不被误杀。
pub(crate) fn candidate_process_names(adapter_names: &[&[&str]]) -> Vec<String> {
    let mut v: Vec<String> = INTERPRETER_PROCESS_NAMES
        .iter()
        .map(|s| s.to_string())
        .collect();
    for (_, host_names) in HOST_PROCESS_NAMES {
        for n in *host_names {
            v.push(bare_name(n));
        }
    }
    for names in adapter_names {
        for n in *names {
            v.push(bare_name(n));
        }
    }
    v.sort();
    v.dedup();
    v
}

/// Phase 1 两段式刷新的候选白名单（生产入口）。
///
/// 刻意取自 **全部已注册 adapter**（`all_adapters()`），而非 `enabled_adapters()`：
/// 宿主存活判定（`filter_host_dead_cards` / `dead_tools_from_pool` →
/// `tool_host_alive_in`）复用同一 SHARED_SYSTEM 快照并按 exe/cmd 判宿主——若白名单
/// 只含已勾选工具，「已禁用但仍在运行」的工具进程在第二段不读 exe/cmd，其宿主会被
/// 误判死亡，未读池行被清空且重新启用后无法恢复。会话解析（Phase 2）仍只走
/// `enabled_adapters()`，停用工具的卡/通知保持静默。
fn refresh_candidate_process_names() -> Vec<String> {
    let lists: Vec<&[&str]> = all_adapters().iter().map(|a| a.process_names()).collect();
    candidate_process_names(&lists)
}

struct CpuRefreshPlan {
    candidates: Vec<CpuProcessKey>,
    targets: Vec<CpuProcessKey>,
    display_due: bool,
}

#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
struct CpuProcessKey {
    pid: sysinfo::Pid,
    start_time: u64,
}

#[derive(Debug, Clone, Copy)]
struct CpuSampleState {
    last_cpu_time_ms: Option<u64>,
    last_cpu_sample_at: Option<Instant>,
    /// Per-process CPU percent computed from that PID's own cumulative-time delta and wall window.
    cpu_usage: Option<f32>,
    /// Last validated CPU value published to session cards.
    display_cpu_usage: Option<f32>,
}

#[derive(Clone, Default)]
struct CpuSamplingState {
    last_display_sample_at: Option<Instant>,
    processes: HashMap<CpuProcessKey, CpuSampleState>,
}

static CPU_SAMPLING_STATE: Lazy<Mutex<CpuSamplingState>> =
    Lazy::new(|| Mutex::new(CpuSamplingState::default()));

fn reset_cpu_sampling_state_if_system_rebuilt(
    state: &mut CpuSamplingState,
    system_was_initialized: bool,
) {
    if !system_was_initialized {
        *state = CpuSamplingState::default();
    }
}

/// 累计 CPU 毫秒的差值与同一 PID 两次读取间的墙钟时间配对，避免依赖 sysinfo
/// 首次刷新时尚未建立的差分基线，也避免 macOS 共享 System 刷新时钟导致分母错窗。
fn cpu_usage_from_delta(
    previous_cpu_time_ms: u64,
    previous_at: Instant,
    current_cpu_time_ms: u64,
    current_at: Instant,
) -> Option<f32> {
    let elapsed_ms = current_at
        .saturating_duration_since(previous_at)
        .as_secs_f64()
        * 1000.0;
    if elapsed_ms <= 0.0 {
        return None;
    }
    let cpu_delta_ms = current_cpu_time_ms.checked_sub(previous_cpu_time_ms)? as f64;
    let usage = (cpu_delta_ms / elapsed_ms * 100.0) as f32;
    usage.is_finite().then_some(usage)
}

/// OpenClaw 状态采样按 sysinfo 最小间隔检查；卡面 CPU 使用各 PID 自己的累计时间窗口，
/// 并只在展示截止发布。
fn cpu_refresh_plan(
    candidates: &[CpuProcessKey],
    openclaw: &[CpuProcessKey],
    state: &mut CpuSamplingState,
    now: Instant,
) -> CpuRefreshPlan {
    let candidate_set: HashSet<_> = candidates.iter().copied().collect();
    state.processes.retain(|key, _| candidate_set.contains(key));
    let display_due = match state.last_display_sample_at {
        None => true,
        Some(last) => now.saturating_duration_since(last) >= DISPLAY_CPU_SAMPLE_INTERVAL,
    };
    let openclaw_set: HashSet<_> = openclaw.iter().copied().collect();
    let targets: Vec<_> = candidates
        .iter()
        .copied()
        .filter(|key| {
            let sample = state.processes.get(key);
            let sample_due = match sample {
                None => true,
                Some(s) if s.last_cpu_sample_at.is_none() => true,
                Some(s) => {
                    now.saturating_duration_since(s.last_cpu_sample_at.unwrap())
                        >= sysinfo::MINIMUM_CPU_UPDATE_INTERVAL
                }
            };
            let needs_baseline = match sample {
                None => true,
                Some(s) => s.cpu_usage.is_none(),
            };
            sample_due && (needs_baseline || openclaw_set.contains(key) || display_due)
        })
        .collect();
    CpuRefreshPlan {
        candidates: candidates.to_vec(),
        targets,
        display_due,
    }
}

fn record_cpu_refresh_with_cpu_times(
    state: &mut CpuSamplingState,
    plan: &CpuRefreshPlan,
    updated_count: usize,
    cpu_times_ms: &HashMap<CpuProcessKey, u64>,
    now: Instant,
) -> Option<Instant> {
    let complete_refresh = !plan.targets.is_empty()
        && updated_count == plan.targets.len()
        && plan
            .targets
            .iter()
            .all(|key| cpu_times_ms.contains_key(key));
    let previously_ready: HashSet<_> = plan
        .targets
        .iter()
        .filter(|key| {
            cpu_times_ms.contains_key(key)
                && state
                    .processes
                    .get(key)
                    .is_some_and(|sample| sample.cpu_usage.is_some())
        })
        .copied()
        .collect();
    for key in &plan.targets {
        let Some(cpu_time_ms) = cpu_times_ms.get(key).copied() else {
            continue;
        };
        let sample = state.processes.entry(*key).or_insert(CpuSampleState {
            last_cpu_time_ms: None,
            last_cpu_sample_at: None,
            cpu_usage: None,
            display_cpu_usage: None,
        });
        if let (Some(previous_cpu_time_ms), Some(previous_at)) =
            (sample.last_cpu_time_ms, sample.last_cpu_sample_at)
        {
            sample.cpu_usage =
                cpu_usage_from_delta(previous_cpu_time_ms, previous_at, cpu_time_ms, now);
        }
        sample.last_cpu_time_ms = Some(cpu_time_ms);
        sample.last_cpu_sample_at = Some(now);
    }

    let display_sample_is_complete = plan.display_due
        && !plan.candidates.is_empty()
        && plan.targets.len() == plan.candidates.len()
        && complete_refresh
        && plan.candidates.iter().all(|key| {
            state
                .processes
                .get(key)
                .is_some_and(|sample| sample.cpu_usage.is_some())
        });
    if display_sample_is_complete {
        for key in &plan.candidates {
            if let Some(sample) = state.processes.get_mut(key) {
                sample.display_cpu_usage = sample.cpu_usage;
            }
        }
        state.last_display_sample_at = Some(now);
        Some(now)
    } else {
        // A new PID can become displayable between global display ticks; publish only that PID's
        // first validated sample while keeping already displayed values on the agreed cadence.
        for key in &plan.targets {
            if !cpu_times_ms.contains_key(key) || previously_ready.contains(key) {
                continue;
            }
            if let Some(sample) = state.processes.get_mut(key) {
                if sample.cpu_usage.is_some() {
                    sample.display_cpu_usage = sample.cpu_usage;
                }
            }
        }
        None
    }
}

fn cpu_usage_by_pid(state: &CpuSamplingState) -> HashMap<u32, f32> {
    state
        .processes
        .iter()
        .map(|(key, sample)| (key.pid.as_u32(), sample.cpu_usage.unwrap_or(0.0)))
        .collect()
}

fn cpu_display_by_pid(state: &CpuSamplingState) -> HashMap<u32, f32> {
    state
        .processes
        .iter()
        .map(|(key, sample)| (key.pid.as_u32(), sample.display_cpu_usage.unwrap_or(0.0)))
        .collect()
}

#[cfg(test)]
#[derive(Debug, PartialEq)]
struct ProcessIdentity {
    pid: u32,
    cwd: Option<std::path::PathBuf>,
    exe: Option<std::path::PathBuf>,
    form: ProcessForm,
}

#[cfg(test)]
fn process_identity(process: &AgentProcess) -> ProcessIdentity {
    ProcessIdentity {
        pid: process.pid,
        cwd: process.cwd.clone(),
        exe: process.exe.clone(),
        form: process.form,
    }
}

/// 两段式进程刷新（Phase 1 内核；抽为函数供活体回归测试直调，行为与内联版一致）：
/// 第一段全量刷名字层，第二段候选 PID 读 cmd/cwd/exe；OpenClaw CPU 状态读取累计差分，
/// 卡面 CPU 降频发布。
/// 返回候选进程数与可写回的卡面 CPU 样本时刻。
fn refresh_processes_two_stage(
    system: &mut System,
    wanted_names: &[String],
    cpu_sampling_state: &mut CpuSamplingState,
    now: Instant,
) -> (usize, Option<Instant>) {
    // 第一段：全量刷新名字层（进程枚举本身即带名字，无需额外系统调用）
    let scope = ProcessesToUpdate::All;
    #[cfg(all(test, target_os = "macos"))]
    let owned = R3_SCAN_PIDS.lock().unwrap().clone();
    #[cfg(all(test, target_os = "macos"))]
    let scope = owned
        .as_deref()
        .map(ProcessesToUpdate::Some)
        .unwrap_or(scope);
    system.refresh_processes_specifics(scope, true, ProcessRefreshKind::nothing());

    // 候选集 = 名字命中「解释器 + adapter 声明名 + 特殊宿主名」白名单。
    // 非候选进程的 cmd/cwd/exe 保持为空：所有 adapter 的发现入口要么按名字命中
    // （白名单已全覆盖），要么按 exe/cmd 判定（特殊宿主名已补白，见
    // candidate_process_names 文档）
    let candidates: Vec<CpuProcessKey> = system
        .processes()
        .iter()
        .filter(|(_, process)| {
            wanted_names
                .binary_search(&bare_name(&process.name().to_string_lossy()))
                .is_ok()
        })
        .map(|(pid, process)| CpuProcessKey {
            pid: *pid,
            start_time: process.start_time(),
        })
        .collect();
    let candidate_pids: Vec<sysinfo::Pid> = candidates.iter().map(|key| key.pid).collect();

    let openclaw_names = openclaw::OpenClawAdapter.process_names();
    let openclaw_pids: Vec<CpuProcessKey> = system
        .processes()
        .iter()
        .filter(|(_, process)| {
            let name = bare_name(&process.name().to_string_lossy());
            openclaw_names.iter().any(|expected| name == *expected)
        })
        .map(|(pid, process)| CpuProcessKey {
            pid: *pid,
            start_time: process.start_time(),
        })
        .collect();

    // 第二段：只对候选 PID（约 20–40 个）读昂贵字段。cmd/cwd/exe 一律 Always：
    // Windows 上 sysinfo 不保证 PID 复用时清空缓存字段，OnlyIfNotSet 会让复用后的
    // 新进程沿用旧进程的 cmd/cwd/exe（旧的全量 Always 策略靠每轮重读自愈）；候选集
    // 很小，每轮重读代价可忽略。CPU 在下方独立按「OpenClaw 状态 / 卡面展示」分频刷新
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&candidate_pids),
        false,
        ProcessRefreshKind::nothing()
            .with_cmd(sysinfo::UpdateKind::Always)
            .with_cwd(sysinfo::UpdateKind::Always)
            // exe 路径是 Windows MSIX 形态判定（classify_form）的关键输入：
            // 缺失时 ChatGPT 内嵌 codex.exe 会被误判为 CLI（提权进程 cmd 也读不到）
            .with_exe(sysinfo::UpdateKind::Always),
    );

    let cpu_plan = cpu_refresh_plan(&candidates, &openclaw_pids, cpu_sampling_state, now);
    let cpu_pids: Vec<sysinfo::Pid> = cpu_plan.targets.iter().map(|key| key.pid).collect();
    let cpu_updated_count = if !cpu_pids.is_empty() {
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&cpu_pids),
            false,
            ProcessRefreshKind::nothing().with_cpu(),
        )
    } else {
        0
    };

    let cpu_times_ms: HashMap<_, _> = cpu_plan
        .targets
        .iter()
        .filter_map(|key| {
            let process = system.process(key.pid)?;
            if !process.exists() || process.start_time() != key.start_time {
                return None;
            }
            Some((*key, process.accumulated_cpu_time()))
        })
        .collect();
    let sampled_at = Instant::now();
    (
        candidates.len(),
        record_cpu_refresh_with_cpu_times(
            cpu_sampling_state,
            &cpu_plan,
            cpu_updated_count,
            &cpu_times_ms,
            sampled_at,
        ),
    )
}

#[cfg(test)]
mod candidate_whitelist_tests {
    use super::*;

    #[test]
    fn candidate_names_include_interpreters_for_shim_hosts() {
        let names = candidate_process_names(&[&["kimi"][..]]);
        assert!(names.contains(&"node".to_string()));
        assert!(names.contains(&"bun".to_string()));
        assert!(names.contains(&"kimi".to_string()));
    }

    #[test]
    fn cpu_refresh_plan_keeps_openclaw_fresh_and_throttles_display() {
        let all = [cpu_key(11, 1), cpu_key(22, 2), cpu_key(33, 3)];
        let openclaw = [all[1]];
        let t0 = Instant::now();
        let mut state = CpuSamplingState::default();
        let times = |samples: [u64; 3]| {
            HashMap::from([
                (all[0], samples[0]),
                (all[1], samples[1]),
                (all[2], samples[2]),
            ])
        };

        let first = cpu_refresh_plan(&all, &openclaw, &mut state, t0);
        assert!(first.display_due);
        assert_eq!(first.targets, all);
        assert_eq!(
            record_cpu_refresh_with_cpu_times(
                &mut state,
                &first,
                all.len(),
                &times([1_000, 2_000, 3_000]),
                t0
            ),
            None,
            "first cumulative CPU-time read establishes per-PID baselines only"
        );

        let baseline_at = t0 + sysinfo::MINIMUM_CPU_UPDATE_INTERVAL;
        let baseline = cpu_refresh_plan(&all, &openclaw, &mut state, baseline_at);
        assert_eq!(
            record_cpu_refresh_with_cpu_times(
                &mut state,
                &baseline,
                all.len(),
                &times([1_020, 2_040, 3_060]),
                baseline_at
            ),
            Some(baseline_at),
            "a real per-process cumulative delta paired with elapsed wall time is ready"
        );
        assert_eq!(
            [11, 22, 33].map(|pid| cpu_display_by_pid(&state).get(&pid).copied().unwrap()),
            [10.0, 20.0, 30.0]
        );

        let status_refresh_at = baseline_at + DISPLAY_CPU_SAMPLE_INTERVAL / 2;
        let status_refresh = cpu_refresh_plan(&all, &openclaw, &mut state, status_refresh_at);
        assert!(!status_refresh.display_due);
        assert_eq!(status_refresh.targets, openclaw);
        let status_times = HashMap::from([(all[1], 3_540)]);
        assert_eq!(
            record_cpu_refresh_with_cpu_times(
                &mut state,
                &status_refresh,
                status_refresh.targets.len(),
                &status_times,
                status_refresh_at,
            ),
            None
        );
        assert_eq!(
            [11, 22, 33].map(|pid| cpu_display_by_pid(&state).get(&pid).copied().unwrap()),
            [10.0, 20.0, 30.0],
            "fresh OpenClaw status samples must not update card CPU between display ticks"
        );

        let display_due_at = baseline_at + DISPLAY_CPU_SAMPLE_INTERVAL;
        let display_refresh = cpu_refresh_plan(&all, &openclaw, &mut state, display_due_at);
        assert!(display_refresh.display_due);
        assert_eq!(display_refresh.targets, all);
        assert_eq!(
            record_cpu_refresh_with_cpu_times(
                &mut state,
                &display_refresh,
                all.len(),
                // PID 22 was sampled halfway through the display window; each PID uses its own
                // accumulated-time and wall-clock delta instead of a shared System denominator.
                &times([4_020, 4_140, 4_560]),
                display_due_at,
            ),
            Some(display_due_at)
        );
        assert_eq!(
            [11, 22, 33].map(|pid| cpu_display_by_pid(&state).get(&pid).copied().unwrap()),
            [10.0, 4.0, 5.0]
        );
    }

    #[test]
    fn partial_cpu_refresh_updates_live_openclaw_but_keeps_display_deadline() {
        let openclaw = cpu_key(11, 1);
        let other = cpu_key(22, 2);
        let candidates = [openclaw, other];
        let t0 = Instant::now();
        let mut state = CpuSamplingState::default();

        let initial = cpu_refresh_plan(&candidates, &[openclaw], &mut state, t0);
        assert_eq!(
            record_cpu_refresh_with_cpu_times(
                &mut state,
                &initial,
                2,
                &HashMap::from([(openclaw, 1_000), (other, 2_000)]),
                t0
            ),
            None
        );

        let busy_at = t0 + Duration::from_secs(10);
        let busy = cpu_refresh_plan(&candidates, &[openclaw], &mut state, busy_at);
        assert_eq!(
            record_cpu_refresh_with_cpu_times(
                &mut state,
                &busy,
                2,
                &HashMap::from([(openclaw, 10_541), (other, 3_000)]),
                busy_at
            ),
            Some(busy_at)
        );
        assert!((cpu_usage_by_pid(&state)[&11] - 95.41).abs() < 0.001);

        let idle_at = busy_at + DISPLAY_CPU_SAMPLE_INTERVAL;
        let partial = cpu_refresh_plan(&candidates, &[openclaw], &mut state, idle_at);
        assert_eq!(partial.targets, candidates);
        assert_eq!(
            record_cpu_refresh_with_cpu_times(
                &mut state,
                &partial,
                1,
                &HashMap::from([(openclaw, 11_015)]),
                idle_at
            ),
            None,
            "one exited candidate must not advance the complete display deadline"
        );
        assert!(
            (cpu_usage_by_pid(&state)[&11] - 1.58).abs() < 0.001,
            "the live OpenClaw PID must update from busy to idle despite a partial batch"
        );
        assert_eq!(cpu_usage_by_pid(&state)[&22], 10.0);
        assert_eq!(state.last_display_sample_at, Some(busy_at));
        assert!((cpu_display_by_pid(&state)[&11] - 95.41).abs() < 0.001);
    }

    #[test]
    fn new_pid_and_rebuilt_system_wait_for_real_cumulative_cpu_delta() {
        let first = cpu_key(11, 1);
        let second = cpu_key(22, 2);
        let candidates = [first, second];
        let mut state = CpuSamplingState::default();
        let t0 = Instant::now();
        let min_sample_interval = sysinfo::MINIMUM_CPU_UPDATE_INTERVAL;

        let first_sample = cpu_refresh_plan(&candidates, &[], &mut state, t0);
        assert_eq!(first_sample.targets, candidates);
        assert_eq!(
            record_cpu_refresh_with_cpu_times(
                &mut state,
                &first_sample,
                2,
                &HashMap::from([(first, 1_000), (second, 2_000)]),
                t0
            ),
            None
        );
        assert_eq!(state.last_display_sample_at, None);

        let too_soon = cpu_refresh_plan(&candidates, &[], &mut state, t0 + min_sample_interval / 2);
        assert!(
            too_soon.targets.is_empty(),
            "per-PID CPU counters must not be sampled more frequently than their minimum window"
        );

        let valid_sample = cpu_refresh_plan(&candidates, &[], &mut state, t0 + min_sample_interval);
        assert_eq!(valid_sample.targets, candidates);
        let second_sample_at = t0 + min_sample_interval;
        assert_eq!(
            record_cpu_refresh_with_cpu_times(
                &mut state,
                &valid_sample,
                2,
                &HashMap::from([(first, 1_020), (second, 2_050)]),
                second_sample_at
            ),
            Some(second_sample_at),
            "a real accumulated CPU-time delta forms the sample; no refresh-count guess"
        );
        assert_eq!(
            [11, 22].map(|pid| cpu_display_by_pid(&state).get(&pid).copied().unwrap()),
            [10.0, 25.0]
        );

        let mut rebuilt_state = state.clone();
        reset_cpu_sampling_state_if_system_rebuilt(&mut rebuilt_state, false);
        assert!(rebuilt_state.processes.is_empty());
        let rebuilt_t0 = second_sample_at + min_sample_interval;
        let rebuilt_baseline = cpu_refresh_plan(&candidates, &[], &mut rebuilt_state, rebuilt_t0);
        assert_eq!(rebuilt_baseline.targets, candidates);
        assert_eq!(
            record_cpu_refresh_with_cpu_times(
                &mut rebuilt_state,
                &rebuilt_baseline,
                2,
                &HashMap::from([(first, 5_000), (second, 8_000)]),
                rebuilt_t0
            ),
            None,
            "rebuilding System requires new per-PID cumulative CPU baselines"
        );
        let rebuilt_sample_at = rebuilt_t0 + min_sample_interval;
        let rebuilt_sample =
            cpu_refresh_plan(&candidates, &[], &mut rebuilt_state, rebuilt_sample_at);
        assert_eq!(
            record_cpu_refresh_with_cpu_times(
                &mut rebuilt_state,
                &rebuilt_sample,
                2,
                &HashMap::from([(first, 5_020), (second, 8_050)]),
                rebuilt_sample_at
            ),
            Some(rebuilt_sample_at)
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_sysinfo_cumulative_cpu_time_establishes_new_and_rebuilt_baselines() {
        fn burn_cpu_for(duration: Duration) {
            let until = Instant::now() + duration;
            let mut value = 1_u64;
            while Instant::now() < until {
                value = value.wrapping_mul(16_777_619).wrapping_add(1);
                std::hint::black_box(value);
            }
        }

        fn refresh_current_process(
            system: &mut System,
            state: &mut CpuSamplingState,
            key: CpuProcessKey,
        ) -> Option<Instant> {
            let now = Instant::now();
            let plan = cpu_refresh_plan(&[key], &[], state, now);
            assert_eq!(plan.targets, vec![key]);
            let updated = system.refresh_processes_specifics(
                ProcessesToUpdate::Some(&[key.pid]),
                false,
                ProcessRefreshKind::nothing().with_cpu(),
            );
            assert_eq!(updated, 1, "sysinfo 必须实际读取当前进程 CPU");
            let cpu_time_ms = system
                .process(key.pid)
                .expect("当前测试 PID 必须存在于 sysinfo")
                .accumulated_cpu_time();
            record_cpu_refresh_with_cpu_times(
                state,
                &plan,
                updated,
                &HashMap::from([(key, cpu_time_ms)]),
                now,
            )
        }

        let pid = sysinfo::get_current_pid().expect("当前测试进程 PID");
        let mut system = System::new();
        system.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing(),
        );
        let key = CpuProcessKey {
            pid,
            start_time: system.process(pid).expect("进程列表已刷新").start_time(),
        };
        let mut state = CpuSamplingState::default();

        assert_eq!(refresh_current_process(&mut system, &mut state, key), None);
        assert!(state.processes.get(&key).unwrap().cpu_usage.is_none());
        std::thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL + Duration::from_millis(25));
        burn_cpu_for(Duration::from_millis(100));
        assert!(refresh_current_process(&mut system, &mut state, key).is_some());
        assert!(state.processes.get(&key).unwrap().cpu_usage.unwrap() > 0.0);
        assert!(cpu_display_by_pid(&state)[&pid.as_u32()] > 0.0);

        // SHARED_SYSTEM 重建后，同一 PID 也必须从新的真实累计时间读数建立基线。
        let mut rebuilt_state = state.clone();
        let mut rebuilt_system = System::new();
        rebuilt_system.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing(),
        );
        let rebuilt_key = CpuProcessKey {
            pid,
            start_time: rebuilt_system
                .process(pid)
                .expect("重建后的 System 重新枚举当前进程")
                .start_time(),
        };
        reset_cpu_sampling_state_if_system_rebuilt(&mut rebuilt_state, false);
        assert_eq!(rebuilt_key, key, "测试期间同一 PID 的创建身份不应改变");
        assert!(rebuilt_state.processes.is_empty());
        assert_eq!(
            refresh_current_process(&mut rebuilt_system, &mut rebuilt_state, rebuilt_key),
            None
        );
        assert!(rebuilt_state
            .processes
            .get(&rebuilt_key)
            .unwrap()
            .cpu_usage
            .is_none());
        std::thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL + Duration::from_millis(25));
        burn_cpu_for(Duration::from_millis(100));
        assert!(
            refresh_current_process(&mut rebuilt_system, &mut rebuilt_state, rebuilt_key).is_some(),
            "新 System 的真实累计 CPU 增量必须形成新样本"
        );
        assert!(
            rebuilt_state
                .processes
                .get(&rebuilt_key)
                .unwrap()
                .cpu_usage
                .unwrap()
                > 0.0
        );
    }

    #[test]
    fn cpu_percent_uses_each_pids_matching_accumulated_and_wall_window() {
        let t0 = Instant::now();
        let one_second = cpu_usage_from_delta(1_000, t0, 1_010, t0 + Duration::from_secs(1));
        let two_hundred_ms =
            cpu_usage_from_delta(1_000, t0, 1_050, t0 + Duration::from_millis(200));
        assert_eq!(one_second, Some(1.0));
        assert_eq!(two_hundred_ms, Some(25.0));
        assert_eq!(
            cpu_usage_from_delta(100, t0, 90, t0 + Duration::from_secs(1)),
            None,
            "counter reset must re-establish a baseline instead of publishing a false zero"
        );
        assert_eq!(
            cpu_usage_from_delta(100, t0, 110, t0),
            None,
            "zero elapsed time cannot form a valid sample"
        );
    }

    #[test]
    fn empty_or_partial_cpu_refresh_does_not_advance_display_deadline() {
        let t0 = std::time::Instant::now();
        let mut state = CpuSamplingState::default();
        let empty = cpu_refresh_plan(&[], &[], &mut state, t0);
        assert_eq!(
            record_cpu_refresh_with_cpu_times(&mut state, &empty, 0, &HashMap::new(), t0),
            None
        );
        assert_eq!(state.last_display_sample_at, None);

        let candidates = [cpu_key(11, 1), cpu_key(22, 2)];
        let first = cpu_refresh_plan(&candidates, &[], &mut state, t0);
        assert_eq!(
            record_cpu_refresh_with_cpu_times(&mut state, &first, 0, &HashMap::new(), t0),
            None
        );
        let next = t0 + sysinfo::MINIMUM_CPU_UPDATE_INTERVAL;
        let partial = cpu_refresh_plan(&candidates, &[], &mut state, next);
        assert_eq!(
            record_cpu_refresh_with_cpu_times(
                &mut state,
                &partial,
                1,
                &HashMap::from([(candidates[0], 1_000)]),
                next,
            ),
            None,
            "CPU 更新返回部分候选时不得推进展示 deadline"
        );
        assert_eq!(state.last_display_sample_at, None);
    }

    #[test]
    fn pid_reuse_starts_a_new_cpu_time_baseline() {
        let old = cpu_key(11, 1);
        let new = cpu_key(11, 2);
        let t0 = Instant::now();
        let mut state = CpuSamplingState::default();
        let old_plan = cpu_refresh_plan(&[old], &[], &mut state, t0);
        record_cpu_refresh_with_cpu_times(
            &mut state,
            &old_plan,
            1,
            &HashMap::from([(old, 100)]),
            t0,
        );
        let old_second_at = t0 + sysinfo::MINIMUM_CPU_UPDATE_INTERVAL;
        let old_second = cpu_refresh_plan(&[old], &[], &mut state, old_second_at);
        record_cpu_refresh_with_cpu_times(
            &mut state,
            &old_second,
            1,
            &HashMap::from([(old, 110)]),
            old_second_at,
        );
        let new_plan = cpu_refresh_plan(
            &[new],
            &[],
            &mut state,
            old_second_at + std::time::Duration::from_secs(1),
        );

        assert_eq!(
            new_plan.targets,
            vec![new],
            "同 PID 新创建时刻必须重新建样本"
        );
        let new_sample_at = old_second_at + std::time::Duration::from_secs(1);
        assert_eq!(
            record_cpu_refresh_with_cpu_times(
                &mut state,
                &new_plan,
                1,
                &HashMap::from([(new, 500)]),
                new_sample_at,
            ),
            None
        );
        assert_eq!(state.processes.len(), 1);
        assert_eq!(
            state.processes.get(&new).unwrap().last_cpu_time_ms,
            Some(500)
        );
        assert_eq!(state.processes.get(&new).unwrap().cpu_usage, None);
    }

    fn cpu_key(pid: u32, start_time: u64) -> CpuProcessKey {
        CpuProcessKey {
            pid: sysinfo::Pid::from_u32(pid),
            start_time,
        }
    }

    #[test]
    fn process_identity_includes_pid_cwd_exe_and_form() {
        let base = AgentProcess {
            pid: 7,
            cpu_usage: 0.0,
            cwd: Some(std::path::PathBuf::from("C:/project")),
            exe: Some(std::path::PathBuf::from("C:/tools/agent.exe")),
            form: ProcessForm::App,
        };
        let expected = process_identity(&base);

        let mut changed = base.clone();
        changed.pid += 1;
        assert_ne!(process_identity(&changed), expected);
        changed = base.clone();
        changed.cwd = Some(std::path::PathBuf::from("C:/other"));
        assert_ne!(process_identity(&changed), expected);
        changed = base.clone();
        changed.exe = Some(std::path::PathBuf::from("C:/other/agent.exe"));
        assert_ne!(process_identity(&changed), expected);
        changed = base;
        changed.form = ProcessForm::Cli;
        assert_ne!(process_identity(&changed), expected);
    }

    #[test]
    fn candidate_names_cover_all_adapters_and_special_hosts() {
        // 生产白名单入口（get_all_sessions_inner Phase 1 实际调用）必须覆盖全部
        // 已注册 adapter 的 process_names（大小写归一后）。
        // 禁用状态存 DB、纯测试不触库：这里锁定可静态验证的超集性质——enabled 集
        // 是 all 集的子集，全部 adapter 名字都在白名单 ⇒ 任意「已禁用但仍在运行」
        // 的工具也必在白名单内，其 exe/cmd 照常刷新（宿主存活判定不误杀未读池）。
        let names = refresh_candidate_process_names();
        for (id, adapter) in all_adapters_with_ids() {
            for n in adapter.process_names() {
                assert!(
                    names.contains(&bare_name(n)),
                    "工具 {id} 的进程名 {n} 未进生产候选白名单"
                );
            }
        }
        // 审计补白：名字不在 process_names、但按 exe/cmd 发现的特殊宿主
        for special in [
            "zcode",
            "workbuddy",
            "chatgpt",
            "deepseek harness",
            "electron",
        ] {
            assert!(
                names.contains(&special.to_string()),
                "特殊宿主名 {special} 未进候选白名单"
            );
        }
        // 确定性：升序且无重复（二分查找与稳定输出依赖此不变量）
        assert!(
            names.windows(2).all(|w| w[0] < w[1]),
            "候选白名单须有序去重"
        );
    }

    /// Fix 5：宿主名表是**单一事实源**——两段式候选白名单与宿主存活判定共用它。
    /// 表驱动、零进程依赖：白名单漏一个宿主名 → 第二段不读其 exe/cmd → 该工具
    /// 整批卡片被过滤（历史事故），本用例在无任何工具运行的机器上也必须通过。
    #[test]
    fn host_process_names_are_all_in_candidate_whitelist() {
        let names = candidate_process_names(&[]);
        for (tool, hosts) in HOST_PROCESS_NAMES {
            assert!(!hosts.is_empty(), "{tool} 的宿主名表不得为空");
            for host in *hosts {
                let bare = bare_name(host);
                assert_eq!(
                    bare, *host,
                    "宿主名表条目必须是已归一的小写裸名（{tool}/{host}）"
                );
                assert!(
                    names.contains(&bare),
                    "{tool} 的宿主名 {host} 未进候选白名单（两段式不会读其 exe/cmd，宿主判不出）"
                );
                assert!(
                    name_may_host_tool(&bare, tool),
                    "{tool} 的宿主名 {host} 必须通过宿主判定预滤"
                );
                assert!(
                    host_process_names(tool).contains(host),
                    "{tool} 的宿主判定必须取自同一张表"
                );
            }
        }
        // npm-shim 宿主：工具实际进程名是解释器，候选白名单与宿主判定都要放行
        for interp in INTERPRETER_PROCESS_NAMES {
            assert!(
                names.contains(&interp.to_string()),
                "解释器 {interp} 未进候选白名单"
            );
            assert!(
                name_may_host_tool(interp, "dsh"),
                "dsh web 宿主可能是解释器进程（{interp}）"
            );
            assert!(
                name_may_host_tool(interp, "workbuddy"),
                "npm-shim 工具的宿主可能是解释器进程（{interp}）"
            );
        }
        // 负例：不相干的进程名不得被宿主预滤放行
        assert!(!name_may_host_tool("codex", "workbuddy"));
        assert!(!name_may_host_tool("explorer", "zcode"));
        assert!(
            host_process_names("unknown-tool").is_empty(),
            "未登记工具不得凭空获得宿主名"
        );
    }

    #[test]
    fn candidate_names_are_normalized_to_bare_lowercase() {
        let names = candidate_process_names(&[&["Codex", "Kimi.exe"][..]]);
        assert!(names.contains(&"codex".to_string()));
        assert!(names.contains(&"kimi".to_string()));
        assert!(!names.contains(&"Codex".to_string()));
        assert_eq!(bare_name("C:\\Program Files\\OpenAI\\Codex.EXE"), "codex");
        assert_eq!(bare_name("/usr/local/bin/python3"), "python3");
        // 特殊宿主名的生产形态必须归一成白名单口径（空格 + .exe / 包路径）
        assert_eq!(
            bare_name("D:\\Program Files\\Deepseek-Harness\\DeepSeek Harness.exe"),
            "deepseek harness"
        );
        assert_eq!(
            bare_name("/Applications/WorkBuddy.app/Contents/MacOS/Electron"),
            "electron"
        );
    }

    /// 活体回归（Task 11 核心验收）：全量刷新（旧路径）与两段式（新路径）
    /// 在两个独立 System 上各跑一次，两段式的发现结果不得丢掉全量刷新已发现、
    /// 且在两段式快照中仍然存活的进程——白名单漏名（如特殊宿主）会在此暴露。
    ///
    /// 机器相关：只对「全量发现 ∧ 两段式快照仍存活、且进程创建时刻未变化」的 pid
    /// 逐项比较 PID/cwd/exe/form，规避两次扫描间隙进程启停或 PID 复用的抖动。若没有活体
    /// 工具进程，明确记录「未覆盖」；空集合不作为兼容通过证据。
    #[test]
    fn two_stage_refresh_preserves_all_adapter_discovery() {
        use crate::monitor::dsh::cmdline_is_dsh_host;

        let adapters = all_adapters();
        // 直调生产白名单入口（全部注册 adapter），与 get_all_sessions_inner 同源
        let wanted_names = refresh_candidate_process_names();

        // 旧路径：一次全量刷新（cmd/cwd/exe/cpu 全读）
        let mut full = System::new();
        let full_started = std::time::Instant::now();
        full.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing()
                .with_cmd(sysinfo::UpdateKind::Always)
                .with_cwd(sysinfo::UpdateKind::Always)
                .with_exe(sysinfo::UpdateKind::Always)
                .with_cpu(),
        );
        let full_elapsed = full_started.elapsed();

        // 新路径：两段式刷新（生产函数直调）
        let mut two_stage = System::new();
        let two_stage_started = std::time::Instant::now();
        let mut cpu_sampling_state = CpuSamplingState::default();
        let (candidate_count, _) = refresh_processes_two_stage(
            &mut two_stage,
            &wanted_names,
            &mut cpu_sampling_state,
            Instant::now(),
        );
        let two_stage_elapsed = two_stage_started.elapsed();

        eprintln!(
            "two-stage: {} processes, {} candidates, full refresh {:?} vs two-stage {:?}",
            two_stage.processes().len(),
            candidate_count,
            full_elapsed,
            two_stage_elapsed
        );

        let mut identity_comparisons = 0usize;
        for adapter in &adapters {
            let expected = adapter.find_processes(&full);
            let actual = adapter.find_processes(&two_stage);
            eprintln!(
                "{}: two-stage={} full={}",
                adapter.name(),
                actual.len(),
                expected.len()
            );

            // 发现的每个进程都必须仍在快照中且名字非空（发现链路未读到野 pid）
            for p in &actual {
                let proc = two_stage
                    .process(sysinfo::Pid::from_u32(p.pid))
                    .unwrap_or_else(|| panic!("{} 发现 pid {} 不在快照中", adapter.name(), p.pid));
                assert!(
                    !proc.name().is_empty(),
                    "{} 发现 pid {} 名字为空",
                    adapter.name(),
                    p.pid
                );
            }

            // 旧路径发现、且新快照仍存活的进程必须在新路径同样被覆盖；
            // 同时其名字必须在白名单内（否则即白名单漏名——第二段不会读它的 exe/cmd）。
            // 对稳定存活的同一个进程逐字段比较身份，不只比较 PID。
            for p in &expected {
                let pid = sysinfo::Pid::from_u32(p.pid);
                let Some(proc) = two_stage.process(pid) else {
                    continue; // 两次扫描间隙退出：不判定
                };
                let Some(old_proc) = full.process(pid) else {
                    continue;
                };
                if old_proc.start_time() != proc.start_time() {
                    continue; // 同 PID 已复用：全量快照与新快照不是同一进程
                }
                let new_process = actual.iter().find(|candidate| candidate.pid == p.pid);
                if new_process.is_none() {
                    // 两段式明细刷新保留第一段的表项，缺失时用独立快照确认进程代际。
                    let mut current = System::new();
                    current.refresh_processes_specifics(
                        ProcessesToUpdate::Some(&[pid]),
                        true,
                        ProcessRefreshKind::nothing(),
                    );
                    if !current.process(pid).is_some_and(|live| {
                        live.exists() && live.start_time() == old_proc.start_time()
                    }) {
                        continue; // 已退出或 PID 已复用
                    }
                }
                let name = bare_name(&proc.name().to_string_lossy());
                assert!(
                    wanted_names.binary_search(&name).is_ok(),
                    "{} 发现进程 {}（pid={}）不在候选白名单",
                    adapter.name(),
                    name,
                    p.pid
                );
                let new_identity = if let Some(new_process) = new_process {
                    process_identity(new_process)
                } else {
                    // dsh 从无序进程表取首个宿主。两个快照都识别到这两个宿主时，
                    // 用两段式快照中同一 PID 的字段比较身份。
                    assert!(
                        adapter.agent_type() == AgentType::Dsh
                            && cmdline_is_dsh_host(proc.cmd())
                            && actual.iter().any(|selected| {
                                let selected_pid = sysinfo::Pid::from_u32(selected.pid);
                                full.process(selected_pid)
                                    .zip(two_stage.process(selected_pid))
                                    .is_some_and(|(old, new)| {
                                        old.start_time() == new.start_time()
                                            && cmdline_is_dsh_host(old.cmd())
                                    })
                            }),
                        "{} 两段式丢失存活进程 pid={}",
                        adapter.name(),
                        p.pid
                    );
                    eprintln!("dsh: 两个快照选中不同宿主，核对同一 pid={}", p.pid);
                    ProcessIdentity {
                        pid: proc.pid().as_u32(),
                        cwd: proc.cwd().map(std::path::Path::to_path_buf),
                        exe: proc.exe().map(std::path::Path::to_path_buf),
                        form: actual[0].form,
                    }
                };
                assert_eq!(
                    process_identity(p),
                    new_identity,
                    "{} 两段式进程身份字段不匹配 pid={}",
                    adapter.name(),
                    p.pid
                );
                identity_comparisons += 1;
            }
        }
        if identity_comparisons == 0 {
            eprintln!("process identity comparison: NOT EXERCISED (no stable adapter process)");
        } else {
            eprintln!("process identity comparison: {identity_comparisons} stable process(es)");
        }
    }
}

/// 遍历段产物（纯数据）。预算超时的 detached 线程只持有它——没有任何状态提交
/// 能力，恢复完成后产物随通道一起丢弃（Important-2 结构保证）。原
/// `get_all_sessions_inner` 组合入口已拆为 walk/commit 两段（Important-2）。
pub(crate) struct WalkedScan {
    #[cfg(target_os = "macos")]
    pub(crate) archive_scan: crate::services::opencode_native::projection::ArchiveScan,
    pub(crate) persisted_clears: Option<ClearKeys>,
    pub(crate) spool_groups: Vec<crate::monitor::hooks::ClearSpoolGroup>,
    pub(crate) pending_clears: std::collections::HashSet<String>,
    /// 已去重、宿主存活过滤后的会话集（遍历段终态，交提交段定型）
    pub(crate) sessions: Vec<Session>,
    /// 去重与候选白名单过滤前的原始会话身份集（供候选 `/file` 冲突证据核验）
    pub(crate) raw_sessions: Vec<Session>,
    /// 被展示层抑制（如 CLI `cli_claimed_ids` 压掉 Desktop 同 ID）的冲突会话 ID
    pub(crate) suppressed_conflict_ids: std::collections::HashSet<String>,
    /// 本轮有进程的工具 id（提交段记录 RUNNING_TOOLS 节奏信号用）
    pub(crate) running_tools: Vec<&'static str>,
    /// WorkBuddy 宿主哨兵判定（提交段并入在跑工具记录用）
    pub(crate) workbuddy_host_alive: bool,
    /// 本轮心跳观测（pid → sessionId；解析期只投递、提交段落 LAST_SEEN 表——
    /// Important-2：业务观测落表是提交段专属）
    pub(crate) observations: Vec<(u32, String)>,
    /// Hook 事件快照（预算内的目录枚举 + 文件读取产物；提交段只做标记写删与
    /// 状态叠加——Important-2b：预算外不留目录遍历）
    pub(crate) hook_events: HashMap<String, crate::monitor::hooks::HookEvent>,
    /// WorkBuddy 心跳消失补偿计划（预算内的读取/计算产物；提交段只做落库与
    /// 观测消费——Important-2b）
    pub(crate) workbuddy_compensation: crate::monitor::workbuddy_parser::WorkbuddyCompensationPlan,
    /// 扫描时冻结的窗口归属与旧端兼容用的创建代际。不得在提交或消费时重查。
    pub(crate) opencode_windows: opencode::OpenCodeWindows,
    pub(crate) window_creations: HashMap<(String, u32), u64>,
}

/// 候选进程为空时仍可能有存续未知的前帧原窗。只核对其失联或退役事实，不产活动卡。
#[cfg(any(windows, target_os = "macos"))]
fn collect_window_rows(
    processes: &[AgentProcess],
    captured: &HashMap<u32, (i64, u64)>,
    read_view: impl FnOnce() -> crate::monitor::opencode_observation::ObservationView,
    previous: Option<&scan_bus::Snapshot>,
) -> (Vec<Session>, opencode::OpenCodeWindows) {
    if processes.is_empty() {
        let mut windows = opencode::OpenCodeWindows::default();
        if let Some(previous) = previous.filter(|snap| {
            !snap.opencode_windows.active.is_empty()
                || !snap.opencode_windows.disconnected.is_empty()
        }) {
            crate::monitor::opencode_parser::retain_disconnected(
                &mut windows,
                captured,
                &read_view(),
                chrono::Utc::now().timestamp_millis(),
                previous,
            );
        }
        return (Vec::new(), windows);
    }
    crate::monitor::opencode_parser::scan_windows(
        processes,
        captured,
        &read_view(),
        chrono::Utc::now().timestamp_millis(),
        previous,
    )
}

/// 遍历段（可 detached 的纯遍历）：进程刷新 + 会话解析 + 去重/宿主存活过滤 +
/// hook 事件快照 + 补偿计划计算（全部只读）。只允许写「活体事实缓存」——
/// SHARED_SYSTEM / CPU 采样 / 解析 memo 缓存（内容自当下事实派生，旧轮回写
/// 无害）；**状态提交一律不得进本函数**（Important-2 哨兵测试
/// `walk_phase_alone_performs_no_state_commits` 钉住）。
pub(crate) fn get_all_sessions_walk() -> WalkedScan {
    #[cfg(target_os = "macos")]
    let archive_epoch = crate::database::dao::archive::archive_epoch();
    // W5：未勾选工具不参与会话扫描（看板卡/通知随之静默）
    let adapters: Vec<Box<dyn AgentAdapter>> = enabled_adapters();

    // Phase 1: 两段式刷新共享 System 快照，发现所有进程。
    // 全量进程（约 400+）只刷新名字层；候选 PID 每轮读 cmd/cwd/exe，CPU 状态/展示
    // 按 OpenClaw 与卡面两档采样（F8）。adapter 的发现入口只关心名字命中白名单的少量进程。
    let (all_processes, workbuddy_host_alive, display_cpu_by_pid, captured_process_creations) = {
        let mut guard = lock_shared_system(&SHARED_SYSTEM);
        let system_was_initialized = guard.is_some();
        // 首次初始化只建空 System（廉价）；字段由下面两段刷新填充
        let system = guard.get_or_insert_with(System::new);
        let refresh_started = std::time::Instant::now();

        // 候选白名单取自**全部注册 adapter**（非 enabled_adapters）：停用但仍在运行
        // 的工具也须刷新 exe/cmd，否则宿主存活判定误杀其未读池行
        // （详见 refresh_candidate_process_names 文档）
        let candidate_names = refresh_candidate_process_names();
        let mut cpu_sampling_state = CPU_SAMPLING_STATE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        reset_cpu_sampling_state_if_system_rebuilt(&mut cpu_sampling_state, system_was_initialized);
        let now = Instant::now();
        let (candidate_count, _display_sample_at) =
            refresh_processes_two_stage(system, &candidate_names, &mut cpu_sampling_state, now);
        let current_cpu_by_pid = cpu_usage_by_pid(&cpu_sampling_state);
        let display_cpu_by_pid = cpu_display_by_pid(&cpu_sampling_state);
        *CPU_SAMPLING_STATE.lock().unwrap_or_else(|e| e.into_inner()) = cpu_sampling_state;

        // Task 12 验收测量入口（≤25ms）：保持 DEBUG，不得升 INFO 逐轮刷屏。
        // R4：同时写入 stats 原子量（scan_bus_stats.json 的 last_process_refresh_ms）
        let refresh_elapsed = refresh_started.elapsed();
        LAST_PROCESS_REFRESH_MS.store(refresh_elapsed.as_millis() as u64, Ordering::Relaxed);
        log::debug!(
            "scan: process refresh（两段式）耗时 {:?}，进程 {}，候选 {}",
            refresh_elapsed,
            system.processes().len(),
            candidate_count
        );

        // WorkBuddy 的会话进程列表只包含新鲜心跳，空闲宿主不会出现在其中。复用本轮
        // 刚刷新的共享 System 判宿主一次，后续节奏仍使用同一批进程事实，不起第二个刷新器。
        let workbuddy_enabled = adapters
            .iter()
            .any(|adapter| adapter.agent_type().tool_id() == "workbuddy");
        let workbuddy_host_alive =
            workbuddy_enabled && crate::monitor::host::tool_host_alive_in(system, "workbuddy");
        let mut all_processes: Vec<Vec<AgentProcess>> =
            adapters.iter().map(|a| a.find_processes(system)).collect();
        for process in all_processes.iter_mut().flatten() {
            if let Some(cpu) = current_cpu_by_pid.get(&process.pid) {
                process.cpu_usage = *cpu;
            }
        }
        // sysinfo 启动秒与原生无损代际同时冻结，后面不再按 PID 重取身份。
        let captured = capture_process_creations(system, &adapters, &all_processes);
        (
            all_processes,
            workbuddy_host_alive,
            display_cpu_by_pid,
            captured,
        )
    }; // 释放 System 锁 — 下方文件 I/O 无需持锁

    // 记录「本轮在跑的工具」：覆盖表中的无事件工具据本信号把节奏下限锁在 Idle 10s
    //（不进 Away 30s 盲区）。直接复用 Phase 1 的 adapter 进程结果与 WorkBuddy 宿主
    // 判定，不额外刷新进程快照（用户裁决 2026-10-31）。
    // Important-2：本函数是遍历段——记录动作本身（RUNNING_TOOLS 写）属状态提交，
    // 留给提交段执行；这里只把工具 id 与宿主哨兵随产物带走。
    let running_tools: Vec<&'static str> = adapters
        .iter()
        .zip(all_processes.iter())
        .filter(|(_, processes)| !processes.is_empty())
        .map(|(adapter, _)| adapter.agent_type().tool_id())
        .collect();
    // 已知取舍（2026-10-30 评审 Minor）：上面这一行在 **SHARED_SYSTEM 锁内**执行
    // `find_processes`，而 WorkBuddy 的发现逻辑在「没有可用心跳、要发宿主哨兵」时会做一次
    // `workbuddy.db` 只读查询（`recent_db_sessions`，17 行的库、实测 0.03ms；打开有
    // 1000ms busy_timeout 上限）。有心跳进程时该查询根本不发生（惰性闭包）。
    // 未把 DB I/O 移出锁：`AgentAdapter::find_processes(&System)` 的签名不接受外部连接，
    // 搬家要动 trait 与全部适配器；收益（微秒级）与风险不匹配。若将来该库变大或出现
    // 写锁长持有，再按「发现阶段只做纯 os 查询」重构。

    // Phase 2: 解析会话（文件 I/O）
    let mut all_sessions: Vec<Session> = Vec::new();
    #[allow(unused_mut)]
    let mut opencode_windows = opencode::OpenCodeWindows::default();
    let mut suppressed_conflict_ids = std::collections::HashSet::new();
    for (adapter, processes) in adapters.iter().zip(all_processes.iter()) {
        // L1 零进程零解析（会话扫描预算契约，见 AgentAdapter::find_sessions 文档与
        // monitor::session_scan）：无进程时不解析会话。原窗存续核对与会话解析分开。
        // 中心化守卫——新工具注册进 get_all_adapters() 即自动受保护
        let ordinary_rows = || {
            if processes.is_empty() {
                (Vec::new(), Vec::new())
            } else {
                adapter.find_sessions_with_conflicts(processes)
            }
        };
        #[cfg(any(windows, target_os = "macos"))]
        let (sessions, conflicts) = if adapter.agent_type() == AgentType::OpenCode {
            let (rows, windows) = collect_window_rows(
                processes,
                &captured_process_creations,
                crate::monitor::opencode_observation::consistent_view,
                scan_bus::snapshot().as_deref(),
            );
            opencode_windows = windows;
            (rows, Vec::new())
        } else {
            ordinary_rows()
        };
        #[cfg(not(any(windows, target_os = "macos")))]
        let (sessions, conflicts) = ordinary_rows();
        // 每个 adapter 每轮一行，INFO 会按轮次无限刷屏（挂机档 30s/轮也照涨），降为 DEBUG；
        // 人工排障所需的跃迁信息仍由 scan_bus 的 `mode →` INFO 承担
        log::debug!(
            "{}: {} processes, {} sessions",
            adapter.name(),
            processes.len(),
            sessions.len()
        );
        all_sessions.extend(sessions);
        suppressed_conflict_ids.extend(conflicts);
    }

    // 候选 `/file` 冲突证据：保留去重前的全量会话身份，避免同工具重复来源或跨工具同 ID 被提前折叠。
    let raw_sessions = all_sessions.clone();

    // 会话级去重（见 dedup_sessions 注释）
    dedup_sessions(&mut all_sessions, &opencode_windows);
    // 在有预算的遍历线程中合并，仅限正式逐窗行。原始文件身份已冻结，
    // 暂离、状态缓存和桌面发布尚未判定，不改写文件或动作目标。
    #[cfg(target_os = "macos")]
    let archive_scan = if opencode_windows.active.is_empty() {
        Default::default()
    } else {
        crate::remote::native_state()
            .opencode_native
            .merge_board_for_archive(&mut all_sessions, &mut opencode_windows, archive_epoch)
    };
    #[cfg(windows)]
    if !opencode_windows.active.is_empty() {
        crate::remote::native_state()
            .opencode_native
            .merge_board_display(&mut all_sessions, &mut opencode_windows);
    }

    // F8：状态判定在 adapter 解析时使用每 PID 的累计 CPU 差分；卡面字段则读取独立的
    // 30 秒展示缓存，避免状态判定与展示发布互相降频。
    for session in &mut all_sessions {
        if let Some(cpu) = display_cpu_by_pid.get(&session.pid) {
            session.cpu_usage = *cpu;
        }
    }

    // review F2：宿主 APP 已死的孤儿会话进程不得产出活跃卡。
    // 复用 SHARED_SYSTEM 快照（Phase 1 已带 exe 刷新），不另起全量扫描
    {
        let guard = lock_shared_system(&SHARED_SYSTEM);
        filter_host_dead_cards(&mut all_sessions, &|tool_id| {
            if tool_id == "workbuddy" {
                workbuddy_host_alive
            } else {
                guard
                    .as_ref()
                    .map(|system| crate::monitor::host::tool_host_alive_in(system, tool_id))
                    .unwrap_or(true) // 快照不可用时防御性放行（与旧行为一致）
            }
        });
    }

    // 心跳观测收集（Important-B 终验）：各 adapter 实例槽 per-call 暂存，
    // 遍历段统一取走并入产物（落表在提交段）。
    let mut observations = Vec::new();
    for adapter in &adapters {
        observations.extend(adapter.take_heartbeat_observations());
    }
    // 遍历段终点：产物打包（Important-2——超时 detached 后只持有这些纯数据）。
    // hook 事件快照与补偿计划是**只读**的预算内准备（Important-2b：目录枚举/
    // 文件读取不留预算外）。
    let hook_events = crate::monitor::hooks::read_hook_events();
    // 所有目录枚举都在有预算的遍历阶段完成；提交阶段只使用本次观察。
    let events_dir = crate::monitor::hook_listener::default_events_dir();
    let spool_groups = crate::monitor::hooks::read_clear_spool_groups(&events_dir);
    let pending_clears = hook_events
        .iter()
        .filter(|(sid, event)| {
            is_question_entry_event(event)
                && crate::monitor::hooks::has_pending_clear_for(&events_dir, sid)
        })
        .map(|(sid, _)| sid.clone())
        .collect();
    let workbuddy_compensation =
        crate::monitor::workbuddy_parser::compensate_vanished_heartbeats_prepare();
    // 行身份来自**上面已捕获的进程事实**：这里只做 (pid → creation) 的关联，
    // 绝不再访问进程表。没有对应捕获的行走「未知」，不用新身份补旧记录。
    let window_creations = freeze_row_creations(&all_sessions, &captured_process_creations);
    WalkedScan {
        #[cfg(target_os = "macos")]
        archive_scan,
        sessions: all_sessions,
        raw_sessions,
        suppressed_conflict_ids,
        running_tools,
        workbuddy_host_alive,
        observations,
        hook_events,
        spool_groups,
        persisted_clears: persisted_clear_keys(&events_dir),
        pending_clears,
        workbuddy_compensation,
        opencode_windows,
        window_creations,
    }
}

/// 与候选进程同批采样。原生创建值用于精确匹配，整秒启动值沿用观察器的口径。
fn capture_process_creations(
    _system: &System,
    _adapters: &[Box<dyn AgentAdapter>],
    _all_processes: &[Vec<AgentProcess>],
) -> HashMap<u32, (i64, u64)> {
    #[cfg(any(windows, target_os = "macos"))]
    {
        _adapters
            .iter()
            .zip(_all_processes)
            .filter(|(adapter, _)| adapter.agent_type() == AgentType::OpenCode)
            .flat_map(|(_, processes)| processes)
            .filter_map(|p| {
                let process = _system.process(sysinfo::Pid::from_u32(p.pid))?;
                let started = i64::try_from(process.start_time())
                    .ok()?
                    .checked_mul(1000)?;
                let creation = crate::services::opencode_native::process_creation(p.pid)?;
                (started > 0 && creation > 0).then_some((p.pid, (started, creation)))
            })
            .collect()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    HashMap::new()
}

/// 把**已捕获的进程事实**关联到扫描行（键 = (session_id, pid)）。
///
/// 这里只查哈希表，不访问进程表：没有捕获的行走「未知」。
fn freeze_row_creations(
    sessions: &[crate::session::Session],
    captured: &HashMap<u32, (i64, u64)>,
) -> std::collections::HashMap<(String, u32), u64> {
    sessions
        .iter()
        .filter(|session| session.agent_type == AgentType::OpenCode)
        .filter_map(|session| {
            captured
                .get(&session.pid)
                .map(|(_, creation)| ((session.id.clone(), session.pid), *creation))
        })
        .collect()
}

/// 提交段（状态写入：未读池/审批·问题等待标记/状态缓存/历史登记/在跑工具节奏
/// 信号）。**必须在等待线程执行**（scan_bus 单飞内天然串行）；预算超时轮整段
/// 跳过（Important-2：detached 旧线程绝不进入本函数）。SQLite 读写是本段的
/// 固有阻塞边界（明示保留）；普通目录遍历已在预算内的遍历段完成（Important-2b）。
pub(crate) fn get_all_sessions_commit(walked: WalkedScan) -> SessionsResponse {
    let WalkedScan {
        #[cfg(target_os = "macos")]
        archive_scan,
        sessions: mut all_sessions,
        raw_sessions: _,
        suppressed_conflict_ids: _,
        running_tools,
        workbuddy_host_alive,
        observations,
        hook_events,
        spool_groups,
        persisted_clears,
        pending_clears,
        workbuddy_compensation,
        // 身份由 scan_bus 从遍历产物直接取用并随快照发布；提交段不参与、不改写。
        opencode_windows,
        window_creations: _,
    } = walked;
    load_pending_unread_retries();
    prune_pending_unread_retries(chrono::Utc::now().timestamp_millis());
    // 记录「本轮在跑的工具」（节奏信号写 = 状态提交，提交段专属；遍历段只采集）
    record_running_tools_with_workbuddy_host(running_tools.into_iter(), workbuddy_host_alive);
    // 心跳观测落表（Important-2）：解析期只投递交接缓冲，提交段统一写入
    // LAST_SEEN（pid 复用时本轮观测胜出，语义与原解析期直写一致）。
    if !observations.is_empty() {
        let mut last_seen = crate::monitor::workbuddy_parser::LAST_SEEN_SESSIONS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for (pid, sid) in observations {
            last_seen.insert(pid, ("workbuddy".to_string(), sid));
        }
    }
    // W4：WorkBuddy 心跳消失补偿应用（转绿未被观测的会话补插未读，随本轮合并
    // 为绿卡）——计划在遍历段预算内计算（Important-2b：目录枚举/JSONL 尾读不
    // 留预算外），落库/观测消费/影子表同步在此执行。
    crate::monitor::workbuddy_parser::apply_workbuddy_compensation(workbuddy_compensation);

    // P1-3（review）：Codex APP 聚合卡由 rollout mtime 驱动、完成态持续存在（最长 24h），
    // 已读信号（未读池删行）无法清除它——违反 spec §5「被已读信号清除」与 §8 手动验证项
    // 「点击跳转后消失」；且池行 24h 边界比聚合窗晚，会闪现迟到的真未读卡。
    // 处置：上一轮状态缓存已绿 且 本轮未读池无行 ⇒ 用户已读（或池行已过期）→ 剔除聚合卡；
    // 首次转绿（上一轮非绿/无缓存）→ 保留，由下方 sync_unread 正常插行。
    // 注：作用于「数据驱动持久绿卡」工具（Codex APP 文件驱动 / ZCode 数据库驱动，
    // 见 green_card_is_data_driven）；WorkBuddy 活跃卡由进程存活驱动、
    // 进程退出后未读卡接管，语义本就自洽，不动
    {
        let now_ms = chrono::Utc::now().timestamp_millis();
        // R05（复审 P2）：池集合含实例段——A/B 同 ID 的首绿/已读互不影响
        let pool: HashSet<(String, String, String)> = crate::database::dao::unread::list(now_ms)
            .into_iter()
            .map(|r| {
                (
                    r.tool_id,
                    r.dsh_instance_id.clone().unwrap_or_default(),
                    r.session_id,
                )
            })
            .collect();
        all_sessions.retain(|s| {
            let is_data_driven_green = green_card_is_data_driven(&s.agent_type)
                && matches!(s.form, ProcessForm::App)
                && matches!(s.status, SessionStatus::Idle | SessionStatus::Finished);
            if !is_data_driven_green {
                return true;
            }
            let was_green_prev = matches!(
                crate::database::find_status(&status_cache_key(s, &opencode_windows)).as_deref(),
                Some("Idle") | Some("Finished")
            );
            let tool = s.agent_type.tool_id().to_string();
            let instance = s.dsh_instance_id.clone().unwrap_or_default();
            keep_green_card(
                was_green_prev,
                pool.contains(&(tool.clone(), instance.clone(), s.id.clone())),
                // 上一轮状态缓存同样按实例段隔离（A/B 同 ID 互不借用上一轮状态）
                unread_retry_pending_with_instance(&tool, &instance, &s.id),
            )
        });
    }

    // W4：APP 类未读卡合并 + 未读池维护（宿主存活检查 / 变黄删除 / 过期清理）
    // 删除状态必须贯穿未读池：先解析“池里 WorkBuddy 行对应 DB 明确删除”的 id，
    // DB 打不开时为空集（不误清）。合并阶段同时过滤/删除这些行。
    let deleted_workbuddy = deleted_workbuddy_unread_ids();
    sync_unread_sessions(&mut all_sessions, &deleted_workbuddy);
    // 已读生命周期：DB-only completed 卡在用户已读（墓碑）且没有新工作后，不应继续
    // 以普通 Idle 卡出现——否则“已读”只是去掉未读标记，卡仍在。
    drop_read_completed_workbuddy_cards(&mut all_sessions);

    // Hook 事件集成：用新鲜事件（<30s）更新会话状态；T3 起审批等待持久化（DB
    // approval_wait_marks）——进入事件（PermissionRequest/Notification[注册侧已
    // matcher=permission_prompt 收窄]）写标记，清除事件（PostToolUse 系/Stop/
    // UserPromptSubmit/PermissionResult/Interrupt）删标记，叠加层据标记强制
    // Waiting（issue #74 根因①：审批等待期文件推导判 processing 而非 Waiting）。
    // T8 起问题等待同样持久化（question_wait_marks，与审批标记分表隔离）：进入=
    // PreToolUse∧AskUserQuestion（探测档案定案——问题 UI 期间 pending tool_use 不
    // 落盘，文件推导实时不可达）；清除族**同时清两类标记**（回合推进=问题已答/已取消）
    // NEEDS_FIX Important-2b：事件目录枚举与文件读取在预算内的遍历段完成，这里
    // 只消费快照（hook_events）做标记写删与状态叠加（预算外不留目录遍历）。
    // T9：**问答 Clear（含 spool 与 hook 事件）+ Mark 在同一 SQLite 事务内按事件序
    // 落库**；spool 只在事务提交成功后删。写库失败 → spool 留存 + 卡面按 clear_pending
    // 停住（发键前复查见 inject/question.rs），绝不半应用或续期旧实例。
    let now_ts = chrono::Utc::now().timestamp();
    let mut grace = STOP_GRACE.lock().unwrap();
    // 先跑事件判定（会更新会话状态与 grace），收集本批问答事件；再一次性落库。
    let mut actions: Vec<HookMarkAction> = Vec::with_capacity(all_sessions.len());
    for session in &mut all_sessions {
        // 原生逐窗行不能借用按 SID 保存的其它工具 Hook 或 PID 复用前的宽限期。
        if opencode_windows.for_session(session).is_some() {
            actions.push(HookMarkAction::None);
            continue;
        }
        actions.push(match hook_events.get(&session.id) {
            Some(event) => apply_hook_event_to_session(session, event, &mut grace, now_ts),
            None => {
                if let Some(&(stop_ts, grace_secs)) = grace.get(&session.pid) {
                    if now_ts - stop_ts >= grace_secs {
                        session.status = SessionStatus::Idle;
                        grace.remove(&session.pid);
                    }
                }
                session.flap_from_subagent_activity = false;
                HookMarkAction::None
            }
        });
    }
    let events_dir = crate::monitor::hook_listener::default_events_dir();
    let mut mark_inputs: Vec<QuestionMarkInput<'_>> = Vec::new();
    let mut native_clear_inputs: Vec<QuestionClearInput> = Vec::new();
    for (session, action) in all_sessions.iter().zip(actions.iter()) {
        let Some(event) = hook_events.get(&session.id) else {
            continue;
        };
        if matches!(action, HookMarkAction::QuestionEntry) {
            mark_inputs.push(QuestionMarkInput {
                tool: session.agent_type.tool_id(),
                sid: &session.id,
                // 事件自身时间（绝不用扫描 now 续期旧实例；缺 ts 的兜底见 DAO 注释）
                ts: event.ts,
                payload: event_payload(Some(event)),
                pending_clear: pending_clears.contains(&session.id),
            });
        }
    }
    // 复审 fix round 2：原生 Clear **与活跃卡列表解耦**——会话已离场（SessionEnd）
    // 或本轮未出现在 all_sessions 时仍需清库，否则旧卡复活。直接遍历 hook 事件表，
    // 用事件族谓词判定（问答进入族优先，避免 AUQ 事件被误判为 Clear）。
    for input in question_clear_inputs_from_hook_events(&hook_events) {
        native_clear_inputs.push(input);
    }
    // 生产扫描的问答事件编排（观察→阻写→事务→收敛→证明）抽为可测缝：
    // 测试可对同一 conn/events_dir 连续跑两轮，验证 spool 目录清空且下一轮不阻写。
    let batch = commit_scan_question_events(
        &events_dir,
        &mark_inputs,
        &native_clear_inputs,
        None,
        persisted_clears,
        spool_groups,
    );
    // block_on_release / 证明写入都已在 orchestration 内部于 DB 守卫之外完成。
    // 内存镜像：在 DB 落库**之后**取快照，天然不含已删的旧实例。
    let mut wait_marks: HashMap<(String, String), i64> =
        crate::database::dao::approval_wait::list_all_wait()
            .into_iter()
            .map(|(tool, sid, ts)| ((tool, sid), ts))
            .collect();
    let mut q_marks: HashMap<(String, String), i64> =
        crate::database::dao::question_wait::list_all_wait()
            .into_iter()
            .map(|(tool, sid, ts)| ((tool, sid), ts))
            .collect();
    // 陈旧标记的屏读真值过期（2026-10-03 卡死事故：拒绝/中断的工具调用无清除
    // 事件，标记永挂 → 卡片死锁 + composer 全拦截；仅 Windows，见函数文档）
    #[cfg(windows)]
    expire_stale_wait_marks_by_screen_truth(
        &all_sessions,
        &mut wait_marks,
        &mut q_marks,
        now_ts,
        |pid| crate::inject::windows_console::read_screen_window(pid).ok(),
    );
    for (session, action) in all_sessions.iter_mut().zip(actions.iter()) {
        let tool = session.agent_type.tool_id().to_string();
        match action {
            HookMarkAction::Entry => {
                // T1 I1 守卫：问答标记在飞 + 本次是无判别力的裸 Notification（无
                // tool_name）→ 不写审批标记。理由与安全边界见 is_plain_notification
                let plain_notif_while_question = q_marks
                    .contains_key(&(tool.clone(), session.id.clone()))
                    && hook_events
                        .get(&session.id)
                        .is_some_and(is_plain_notification);
                if !plain_notif_while_question {
                    crate::database::dao::approval_wait::mark_wait(
                        &tool,
                        &session.id,
                        now_ts,
                        "等待审批",
                    );
                    wait_marks.insert((tool.clone(), session.id.clone()), now_ts);
                } else {
                    log::debug!(
                        "问答在飞：忽略无工具名的 Notification（T1 I1 守卫）pid={}",
                        session.pid
                    );
                }
            }
            HookMarkAction::QuestionEntry => {
                // 问答 Mark 已随本批事务按事件 ts 落库（早于 Clear 的缓存 Mark 已被
                // 事件序抑制）；只有真正落库者才进内存镜像，避免“乐观显示”假红。
                if batch
                    .applied_marks
                    .contains(&(tool.clone(), session.id.clone()))
                {
                    q_marks.insert((tool.clone(), session.id.clone()), now_ts);
                }
                // QuestionEntry 同时承担互斥清审批标记（T1 双保险，见 apply_question_entry_mark_with）
                crate::database::dao::approval_wait::clear(
                    &crate::database::connection::DB
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()),
                    &tool,
                    &session.id,
                );
                wait_marks.remove(&(tool.clone(), session.id.clone()));
            }
            HookMarkAction::Clear => {
                // 清除族对两类标记都生效（硬约束①的清除面：审批/问题等待都随回合
                // 推进解除——问题被回答或取消后 PostToolUse/Stop 必然到达）。
                // 问题表已由本批事务中的**原生 Clear 事件**按 ts 有界删除 + 水位推进
                // （spool 缺席/延迟也生效）；失败时 spool 留存 + clear_pending 停住，
                // 这里**不做无事务补删**，避免未定序误删较新 Mark。
                // 审批表无实例竞态，维持既有语义。
                crate::database::dao::approval_wait::clear_wait(&tool, &session.id);
                wait_marks.remove(&(tool.clone(), session.id.clone()));
                // 复审 fix round 2：**不在这里清 q_marks**。有界 Clear 可能保留了
                // 更晚的 Mark（同内容新卷），DB 快照已反映真值；无条件移除会把
                // 仍有效的问卷卡压掉。事务失败时旧行仍在 → 维持 DB 真值，同时
                // has_pending_clear_for（spool 证据）阻止发键。
            }
            HookMarkAction::None => {}
        }
        // 叠加层：任一等待标记在场 → 强制 Waiting（抽为 apply_wait_mark_overlay，
        // F3② 可测缝；T8：问题标记与审批标记同享强制语义——问答卡以 waiting 态为
        // 挂载门，且会话在看板保持红色可见）
        if opencode_windows.for_session(session).is_some() {
            continue;
        }
        apply_wait_mark_overlay(
            session,
            wait_marks.contains_key(&(tool.clone(), session.id.clone()))
                || q_marks.contains_key(&(tool.clone(), session.id.clone())),
        );
    }
    // 会话消失清标记：标记对应会话不在本轮快照且标记足够旧才清（60s 容忍扫描抖动，
    // 防瞬时缺席误清——审批进入事件只发一次，误清会丢 Waiting 直到用户重试）。
    // T8：问题标记同窗同语义（问题同样只在进入事件出现一次）
    {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let active: HashSet<(String, String)> = all_sessions
            .iter()
            .map(|s| (s.agent_type.tool_id().to_string(), s.id.clone()))
            .collect();
        for ((tool, sid), ts) in &wait_marks {
            if approval_mark_should_clear(
                !active.contains(&(tool.clone(), sid.clone())),
                now_ms,
                *ts,
            ) {
                crate::database::dao::approval_wait::clear_wait(tool, sid);
            }
        }
        for ((tool, sid), ts) in &q_marks {
            if approval_mark_should_clear(
                !active.contains(&(tool.clone(), sid.clone())),
                now_ms,
                *ts,
            ) {
                crate::database::dao::question_wait::clear_wait(tool, sid);
            }
        }
    }
    // T2：用户 X 掉的 App 形态卡按 (tool, session, status) 过滤——放在 Hook 状态更新
    // 之后（status 已是最终值），排序之前。状态变化后 key 不匹配自然重现
    {
        let dismissals = crate::monitor::SESSION_DISMISALS.lock().unwrap();
        retain_visible_sessions(&mut all_sessions, &opencode_windows, &dismissals);
    }

    // 按状态优先级排序（比较器见 session_sort_cmp）
    all_sessions.sort_by(session_sort_cmp);

    let waiting_count = all_sessions
        .iter()
        .filter(|s| matches!(s.status, SessionStatus::Waiting))
        .count();

    // 更新会话状态缓存（通知去重用）。
    // **写库失败待重试的会话不得提前写成 Idle**：否则重启后标记丢失，
    // 预过滤会把“池无行 + 上一轮绿”当已读，重试永久失效。
    for session in &all_sessions {
        let tool = session.agent_type.tool_id();
        if unread_retry_pending_with_instance(
            tool,
            &session.dsh_instance_id.clone().unwrap_or_default(),
            &session.id,
        ) {
            continue;
        }
        let _ = crate::database::update_session_status(
            &status_cache_key(session, &opencode_windows),
            &format!("{:?}", session.agent_type),
            &effective_status(session, &opencode_windows),
        );
    }
    // 历史会话登记（spec 2026-09-20-mobile-archive-history §5）：扫描的旁路消费者，
    // 挂在产物定序/过滤/排序全部完成之后——all_sessions 已定型，本调用纯读消费，
    // 扫描产物（SessionsResponse）在登记前后逐字节一致（预算契约零触碰）。
    // 无 cwd 会话与写放大守卫在 DAO 内处理
    #[cfg(test)]
    COMMIT_REGISTER_CALLS.fetch_add(1, Ordering::SeqCst);
    #[cfg(target_os = "macos")]
    if opencode_windows.active.is_empty() {
        crate::database::register_sessions(&all_sessions);
    } else {
        archive_scan.register(&all_sessions, &opencode_windows);
    }
    #[cfg(not(target_os = "macos"))]
    crate::database::register_sessions(&all_sessions);
    // 清理不再活跃的会话缓存
    let active_ids: HashSet<String> = all_sessions
        .iter()
        .map(|row| status_cache_key(row, &opencode_windows))
        .collect();
    crate::database::cleanup_stale_sessions(&active_ids);

    SessionsResponse {
        total_count: all_sessions.len(),
        waiting_count,
        sessions: all_sessions,
    }
}

/// Clear 事件要对所有已适配工具的同名会话生效（会话 id 跨工具可能相同）。
const CLEAR_EVENT_TOOLS: &[&str] = &[
    "claude",
    "codex",
    "opencode",
    "openclaw",
    "kimi",
    "workbuddy",
    "zcode",
    "dsh",
];

/// 单批问答事件输入（生产扫描从 hook 事件快照构造；测试直调本缝）。
#[derive(Debug, Clone, Copy)]
struct QuestionMarkInput<'a> {
    tool: &'a str,
    sid: &'a str,
    /// 事件自身时间（不是扫描 now）——来自 hook 事件 ts。
    ts: i64,
    payload: Option<&'a str>,
    /// 该会话当前存在未消费 Clear 证据：Mark 必须换新实例。
    pending_clear: bool,
}

/// 原生 hook Clear（无 spool / spool 延迟读取时的证据），同样进本批事务。
///
/// round 3：**持有本批次捕获的不可变事件本身**，而不是 sid/ts 后再回读主事件
/// （可覆盖 / 30s TTL 过期）。事务失败时用它写重试 spool，证据不依赖重读。
#[derive(Debug, Clone)]
struct QuestionClearInput {
    event: crate::monitor::hooks::HookEvent,
}

impl QuestionClearInput {
    fn sid(&self) -> &str {
        &self.event.session_id
    }
    fn ts(&self) -> i64 {
        self.event.ts
    }
}

/// 一批事件的应用结果（供扫描同步内存镜像 / 测试断言）。
#[derive(Debug, Default)]
struct QuestionEventBatchOutcome {
    /// 实际写入 DB 的 Mark（未落库的不得进 q_marks 内存镜像）。
    applied_marks: std::collections::HashSet<(String, String)>,
    /// **同一事务提交成功后的** Clear 水位（sid → 已提交水位）。发键闸的解除
    /// 必须读这份产物，而不是另开连接重读全局 DB——后者会跨事务/跨进程漂移。
    #[cfg(test)]
    committed_watermarks: HashMap<String, i64>,
    /// **真正建立/轮换的新代际**（tool, sid, instance_id）。幂等重放不在此列——
    /// 它不能给旧 instance 换发可写资格（round 5 Critical 1）。
    new_generation_marks: Vec<(String, String, String)>,
    /// 本事务**实际提交**的 Clear 事件 ts（按 sid）。与 Blocked 解除分离：
    /// 只有不在 unorderable/unknown/block 集合里的会话才可用于解除 Clear 阻写。
    committed_clears: Vec<(String, i64)>,
    /// 本事务内被抑制/未知/待阻断的会话（不得被 Clear 水位误解除）。
    conflicted_sids: Vec<String>,
    /// 事务内发现必须在 DB 守卫外登记阻断的会话。
    block_on_release: Vec<String>,
    /// false = 事务失败/无法定序；spool 必须保留，卡面按 clear_pending 停住。
    ok: bool,
}

/// T9 核心：**同一 SQLite 事务**内按事件序应用本批 Clear（含无行 Clear 水位）
/// 与 Mark；**提交成功后**才删除 spool 文件。事务失败/读失败 → 保守降级：
/// 不删 spool、不落任何 Mark、不清水位（下轮带新证据重试）。
/// 复审 fix round 2：从 hook 事件表采集原生 Clear（**不依赖活跃会话列表**）。
/// 问答进入族优先，避免 PostToolUse(AUQ) 等被误判为 Clear；返回顺序按 sid 稳定
/// 便于测试与诊断。
fn question_clear_inputs_from_hook_events(
    hook_events: &HashMap<String, crate::monitor::hooks::HookEvent>,
) -> Vec<QuestionClearInput> {
    let mut out: Vec<QuestionClearInput> = hook_events
        .values()
        .filter(|event| {
            crate::monitor::hook_listener::is_clear_family(&event.event)
                && !is_question_entry_event(event)
        })
        .map(|event| QuestionClearInput {
            event: event.clone(),
        })
        .collect();
    out.sort_by_key(|input| (input.sid().to_string(), input.ts()));
    out
}

/// **观察即阻写**（round 5 Critical 2）：原生与 spool Clear 共用本入口，在事务与
/// DB 锁之外登记。发键路径的会话读锁因此一定看到 Blocked，消除竞态窗口。
fn observe_clears(
    clears: &[QuestionClearInput],
    groups: &[crate::monitor::hooks::ClearSpoolGroup],
) {
    // **T9 P1-2 修复（两阶段）**：
    // 阶段 1：遍历**同一份不可变快照**，只做无 DB、无会话锁的只读注册——
    // 把原生 Clear 与 spool Clear 的待确认事实**全部**发布到进程内注册表。
    // 发键方持会话读锁时末端 pre_write 只读该注册表，因此任何已观察到的
    // Clear（含同快照中位于 A 之后、尚未轮到取写锁的 B）都立即可见。
    for clear in clears {
        crate::monitor::hooks::register_pending_clear_event(&clear.event);
    }
    for group in groups {
        for event in &group.events {
            crate::monitor::hooks::register_pending_clear_event(event);
        }
        // 超龄 spool 的 `events` 为空但 `latest` 仍是失效证据，同样登记。
        if group.events.is_empty() {
            crate::monitor::hooks::register_pending_clear_event(&group.latest);
        }
    }
    // 阶段 2：全部事实已发布后才取会话写锁置阻断（锁序同前：会话锁不等待
    // DB 锁；DB 锁不在此阶段内等待会话锁）。
    for clear in clears {
        crate::monitor::hooks::mark_pending_clear_block(clear.sid());
    }
    for group in groups {
        crate::monitor::hooks::mark_pending_clear_block(&group.session_id);
    }
}

/// 兼容旧调用的原生-only 观察入口（测试缝）。
#[cfg(test)]
fn observe_native_clears(clears: &[QuestionClearInput]) {
    observe_clears(clears, &[]);
}

/// 事务失败后为原生 Clear 落可重试 spool；不可变事件已由观察入口登记，写盘失败
/// 仍可从注册表重建证据。
#[cfg(test)]
fn persist_native_clear_retry(
    events_dir: &std::path::Path,
    clears: &[QuestionClearInput],
) -> Result<(), String> {
    persist_native_clear_retry_with(
        events_dir,
        clears,
        persisted_clear_keys(events_dir).as_ref(),
    )
}

type ClearKeys = std::collections::HashSet<(String, String, i64)>;

fn persist_native_clear_retry_with(
    events_dir: &std::path::Path,
    clears: &[QuestionClearInput],
    persisted: Option<&ClearKeys>,
) -> Result<(), String> {
    // 事务失败分支同样不得复制已持久事件；索引未知时保守不写。
    let Some(persisted) = persisted else {
        // 索引未知：只登记内存证据与阻写，不写盘（避免复制/半写）。
        for clear in clears {
            crate::monitor::hooks::mark_pending_clear_block(clear.sid());
            crate::monitor::hooks::register_pending_clear_event(&clear.event);
        }
        return Err("spool evidence index unknown".to_string());
    };
    let mut errors = Vec::new();
    for clear in clears {
        crate::monitor::hooks::mark_pending_clear_block(clear.sid());
        crate::monitor::hooks::register_pending_clear_event(&clear.event);
        let key = (
            clear.event.session_id.clone(),
            clear.event.event.clone(),
            clear.event.ts,
        );
        if persisted.contains(&key) {
            continue; // 已有持久副本 → 不重复写
        }
        if let Err(error) =
            crate::monitor::hooks::write_clear_spool_from_event(events_dir, &clear.event)
        {
            log::warn!("原生 Clear 重试证据落盘失败: {}: {error}", clear.sid());
            errors.push(error);
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "native clear retry evidence failed: {}",
            errors.join("; ")
        ))
    }
}

/// 用注册表重建 spool（主事件可能已被覆盖/过期）。
/// **所有重试入口共用的持久证据索引**：`(sid, event族, ts)` 全量展开，
/// 覆盖快照里的**每个** spool 事件（不是只 group.latest）——C10+C20 同会话时
/// 少认一条就会把已落盘事件再写一份副本。
/// **完整持久证据索引**（round 9）：与 TTL/数量受限的消费视图分离，枚举目录中
/// 全部 spool 文件。读取/解析失败 = 未知（返回 None）——调用方此时不得复制写盘，
/// 保持保守即可（文件仍在磁盘，天然是证据）。
fn persisted_clear_keys(
    events_dir: &std::path::Path,
) -> Option<std::collections::HashSet<(String, String, i64)>> {
    crate::monitor::hooks::full_spool_evidence_index(events_dir).ok()
}

#[cfg(test)]
fn retry_pending_spool_writes(events_dir: &std::path::Path) {
    retry_pending_spool_writes_with(events_dir, persisted_clear_keys(events_dir).as_mut());
}

fn retry_pending_spool_writes_with(
    events_dir: &std::path::Path,
    persisted: Option<&mut ClearKeys>,
) {
    // round 9：用**完整持久证据索引**去重（含超龄/超预算文件）；索引未知时
    // 一律不写（文件仍在磁盘即证据，宁可少写不复制）。
    let Some(persisted) = persisted else {
        return;
    };
    let events = crate::monitor::hooks::all_pending_clear_events();
    for pending in events {
        let key = (
            pending.event.session_id.clone(),
            pending.event.event.clone(),
            pending.event.ts,
        );
        if persisted.contains(&key) {
            continue;
        }
        if let Err(error) =
            crate::monitor::hooks::write_clear_spool_from_event(events_dir, &pending.event)
        {
            log::warn!(
                "待确认 Clear 重建 spool 失败（会话 {}）: {error}",
                pending.event.session_id
            );
        } else {
            persisted.insert(key);
        }
    }
}

/// 按**本事务真实提交水位**收敛单一会话闸门（原生与 spool-only 共用）。
///
/// 必须先释放 DB 守卫再调用。`water_ts` 来自 `committed_watermarks`，不是跨连接重读。
/// 只有该会话**全部**待确认事件都被水位覆盖时才解除 Blocked；仍有更晚 Clear 未入账
/// 则保持阻写（round 5 Important 1）。
fn converge_committed_clears(sid: &str, water_ts: i64) {
    let remaining = crate::monitor::hooks::pending_clear_events(sid);
    let all_covered = remaining.iter().all(|p| p.event.ts <= water_ts);
    crate::monitor::hooks::release_pending_clear_events_committed(sid, water_ts);
    if all_covered {
        crate::monitor::hooks::clear_pending_clear_block(sid);
    } else {
        crate::monitor::hooks::mark_pending_clear_block(sid);
    }
}

/// **生产扫描问答事件编排**（round 7 抽为可测缝）：
/// `观察（同快照）→ 只补写缺失的 spool → 事务 → DB 外登记阻断/收敛 → 写绑定证明`。
/// 调用方必须**已释放 DB 守卫**才能进入本函数（内部自己取锁并在事务后释放）。
#[cfg(test)]
fn apply_scan_question_events(
    events_dir: &std::path::Path,
    marks: &[QuestionMarkInput<'_>],
    native_clear_inputs: &[QuestionClearInput],
) -> QuestionEventBatchOutcome {
    apply_scan_question_events_with(events_dir, marks, native_clear_inputs, None)
}

/// 测试缝：注入独立连接（不取全局 DB 锁）——完整生产编排的同一逻辑。
#[cfg(test)]
fn apply_scan_question_events_with_conn(
    conn: &rusqlite::Connection,
    events_dir: &std::path::Path,
    marks: &[QuestionMarkInput<'_>],
    native_clear_inputs: &[QuestionClearInput],
) -> QuestionEventBatchOutcome {
    apply_scan_question_events_with(events_dir, marks, native_clear_inputs, Some(conn))
}

#[cfg(test)]
fn apply_scan_question_events_with(
    events_dir: &std::path::Path,
    marks: &[QuestionMarkInput<'_>],
    native_clear_inputs: &[QuestionClearInput],
    injected_conn: Option<&rusqlite::Connection>,
) -> QuestionEventBatchOutcome {
    let spool_groups = crate::monitor::hooks::read_clear_spool_groups(events_dir);
    commit_scan_question_events(
        events_dir,
        marks,
        native_clear_inputs,
        injected_conn,
        persisted_clear_keys(events_dir),
        spool_groups,
    )
}

fn commit_scan_question_events(
    events_dir: &std::path::Path,
    marks: &[QuestionMarkInput<'_>],
    native_clear_inputs: &[QuestionClearInput],
    injected_conn: Option<&rusqlite::Connection>,
    mut persisted: Option<ClearKeys>,
    spool_groups: Vec<crate::monitor::hooks::ClearSpoolGroup>,
) -> QuestionEventBatchOutcome {
    observe_clears(native_clear_inputs, &spool_groups);
    retry_pending_spool_writes_with(events_dir, persisted.as_mut());
    // 事务使用同一份快照；DB 守卫仅覆盖批处理调用（注入连接时不取全局锁）。
    let batch = match injected_conn {
        Some(conn) => apply_question_event_batch(
            conn,
            events_dir,
            marks,
            native_clear_inputs,
            Some(&spool_groups),
        ),
        None => {
            let conn = crate::database::connection::DB
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            apply_question_event_batch(
                &conn,
                events_dir,
                marks,
                native_clear_inputs,
                Some(&spool_groups),
            )
        }
    };
    // —— 以下全部在 DB 守卫之外（唯一锁序：会话锁从不等待 DB 锁）——
    for sid in &batch.block_on_release {
        crate::monitor::hooks::mark_pending_clear_block(sid);
    }
    if !batch.ok {
        if let Err(error) =
            persist_native_clear_retry_with(events_dir, native_clear_inputs, persisted.as_ref())
        {
            log::warn!("原生 Clear 证据写入失败，保持零发键: {error}");
        }
        for group in &spool_groups {
            crate::monitor::hooks::mark_pending_clear_block(&group.session_id);
        }
    } else {
        // round 7 Important 2：**Clear 提交确认与冲突解除分离**——只有不在
        // 冲突/未知集合里的会话才按 Clear 水位解除；冲突会话保持阻断。
        for (sid, watermark) in &batch.committed_clears {
            converge_committed_clears(sid, *watermark);
        }
        for sid in &batch.conflicted_sids {
            crate::monitor::hooks::mark_pending_clear_block(sid);
        }
    }
    for (tool, sid, instance) in &batch.new_generation_marks {
        crate::monitor::hooks::record_generation_proof_bound(
            crate::monitor::hooks::GenerationProof {
                tool: tool.clone(),
                session_id: sid.clone(),
                source: "mark".to_string(),
                instance_id: instance.clone(),
            },
        );
    }
    batch
}

fn apply_question_event_batch(
    conn: &rusqlite::Connection,
    events_dir: &std::path::Path,
    marks: &[QuestionMarkInput<'_>],
    native_clears: &[QuestionClearInput],
    spool_snapshot: Option<&[crate::monitor::hooks::ClearSpoolGroup]>,
) -> QuestionEventBatchOutcome {
    use crate::database::dao::question_wait;

    // round 6：观察、阻写与事务使用**同一份 spool 快照**，杜绝两次读取之间
    // 新 Clear 未登记阻写却被事务消费的窗口。
    let owned_groups;
    let groups: &[crate::monitor::hooks::ClearSpoolGroup] = match spool_snapshot {
        Some(s) => s,
        None => {
            owned_groups = crate::monitor::hooks::read_clear_spool_groups(events_dir);
            &owned_groups
        }
    };
    let tx = match conn.unchecked_transaction() {
        Ok(tx) => tx,
        Err(error) => {
            log::warn!("问答事件批事务开启失败，保留 Clear spool: {error}");
            return QuestionEventBatchOutcome::default();
        }
    };
    let mut cleared: HashMap<String, i64> = HashMap::new();
    let mut applied_marks = std::collections::HashSet::new();
    // round 3：同秒不可定序状态**跨轮持久**。只有出现明确更晚的可定序事件才能解除；
    // 「本轮没有 Mark」不构成解除证据。冲突未解除期间 spool 一律留存、Mark 抑制。
    let mut unorderable_sids: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut conflict_ts_by_sid: HashMap<String, i64> = HashMap::new();
    // 仅在更晚证据**成功提交**后才删除的冲突标记候选（禁止提前删）。
    let mut conflict_release_candidates: Vec<(String, i64)> = Vec::new();
    // round 4 Important 2：冲突标记「没读到」与「读失败」必须分开。读失败 → 未知 →
    // 保持阻写与证据留存，不能当没有冲突。
    let mut unknown_gate_sids: std::collections::HashSet<String> = std::collections::HashSet::new();
    // 需要在事务外登记阻断的会话（冲突标记写失败等）。
    let mut block_on_release: std::collections::HashSet<String> = std::collections::HashSet::new();
    // 本轮**新写**的冲突（与历史冲突区分）：只有它们否决本轮解除候选。
    let mut new_conflict_sids: std::collections::HashSet<String> = std::collections::HashSet::new();
    let sids_with_events: std::collections::HashSet<String> = marks
        .iter()
        .map(|m| m.sid.to_string())
        .chain(native_clears.iter().map(|c| c.sid().to_string()))
        .chain(groups.iter().map(|g| g.session_id.clone()))
        .collect();
    for sid in &sids_with_events {
        match crate::monitor::hooks::unorderable_ts_result(events_dir, sid) {
            Ok(Some(conflict_ts)) => {
                let newer_evidence = marks.iter().any(|m| m.sid == sid && m.ts > conflict_ts)
                    || native_clears
                        .iter()
                        .any(|c| c.sid() == sid && c.ts() > conflict_ts)
                    || groups
                        .iter()
                        .any(|g| g.session_id == *sid && g.latest.ts > conflict_ts);
                if newer_evidence {
                    // round 6：只看到更晚输入**不**足以解除。候选必须来自实际落库且
                    // 可定序的事件（下方 Mark 成功应用时登记）；这里仅标记待观察。
                    conflict_ts_by_sid.insert(sid.clone(), conflict_ts);
                    unorderable_sids.insert(sid.clone());
                } else {
                    conflict_ts_by_sid.insert(sid.clone(), conflict_ts);
                    unorderable_sids.insert(sid.clone());
                }
            }
            Ok(None) => {}
            Err(_) => {
                // 标记状态未知：保守维持阻写，不得删除/消费该会话证据。
                unknown_gate_sids.insert(sid.clone());
                unorderable_sids.insert(sid.clone());
                // 状态未知即无法证明安全：DB 守卫外必须登记阻断（不在事务内取会话锁）。
                block_on_release.insert(sid.clone());
            }
        }
    }
    let mut result: rusqlite::Result<()> = Ok(());

    // ① 同批 Clear（spool + 原生 hook），按事件 ts 升序；同 ts 的 Clear 幂等（水位 max）。
    //    原生 Clear 是「spool 未写/延迟读取」时的兜底证据，必须与 Mark 同事务，
    //    否则本轮读到的 Mark 会在 Clear 缺席时复活旧卡。
    let mut clears: Vec<(i64, &str)> = Vec::new();
    for group in groups {
        clears.push((group.latest.ts, group.session_id.as_str()));
    }
    for clear in native_clears {
        clears.push((clear.ts(), clear.sid()));
    }
    clears.sort_by_key(|(ts, sid)| (*ts, *sid));
    for (ts, sid) in clears {
        for tool in CLEAR_EVENT_TOOLS {
            if let Err(error) = question_wait::apply_events_in_transaction(
                &tx,
                tool,
                sid,
                &[question_wait::QuestionEvent::Clear { ts }],
            ) {
                result = Err(error);
                break;
            }
        }
        if result.is_err() {
            break;
        }
        cleared
            .entry(sid.to_string())
            .and_modify(|old: &mut i64| *old = (*old).max(ts))
            .or_insert(ts);
    }
    // round 7 Important 2：**明确更晚的 Clear 独立提交**也能解除旧冲突（按版本）。
    // 只对「本事务实际写入水位且 ts > 冲突版本」的会话生成解除候选。
    if result.is_ok() {
        let sids_with_marks: std::collections::HashSet<&str> =
            marks.iter().map(|m| m.sid).collect();
        for (sid, clear_ts) in &cleared {
            // 同批有 Mark 的会话由 Mark 路径决定解除；避免 Clear 提前解冲突。
            if sids_with_marks.contains(sid.as_str()) {
                continue;
            }
            if let Some(&conflict_ts) = conflict_ts_by_sid.get(sid) {
                if *clear_ts > conflict_ts && !unknown_gate_sids.contains(sid) {
                    conflict_release_candidates.push((sid.clone(), conflict_ts));
                }
            }
        }
    }
    // ② Mark 按事件 ts 升序；用 `ts <= clear.ts` 的有界 DELETE 保护已落库的较新行。
    //    同一会话的 Clear/Mark 同秒 = 无法证明先后 → **保守抑制 Mark**（不写库、
    //    不进内存镜像、spool 保留），等下一轮更晚事件再入账。
    let mut new_generations: Vec<(String, String, String)> = Vec::new();
    if result.is_ok() {
        let mut mark_order: Vec<usize> = (0..marks.len()).collect();
        mark_order.sort_by_key(|&i| marks[i].ts);
        let mut applied_flags = vec![false; marks.len()];
        for i in mark_order {
            let mark = &marks[i];
            // 未知闸门 = 有冲突，Mark 一律抑制；未定序冲突持续阻写。
            // 更晚可定序事件可以解除旧冲突：ts > conflict_ts 时不算「持久冲突抑制」。
            let orderable_newer = conflict_ts_by_sid
                .get(mark.sid)
                .is_some_and(|&ts| mark.ts > ts);
            let persistent_conflict = (conflict_ts_by_sid.contains_key(mark.sid)
                && !orderable_newer)
                || unknown_gate_sids.contains(mark.sid);
            let same_ts_clear = cleared
                .get(mark.sid)
                .is_some_and(|&clear_ts| clear_ts >= mark.ts);
            if persistent_conflict || same_ts_clear {
                // 同 ts 无法定序：保守降级——Mark 抑制 + **该会话 spool 留存重试**。
                unorderable_sids.insert(mark.sid.to_string());
                if same_ts_clear && !persistent_conflict {
                    // 新发现的冲突：写持久标记，下一轮没有新证据也继续阻写。
                    if crate::monitor::hooks::mark_unorderable(events_dir, mark.sid, mark.ts) {
                        new_conflict_sids.insert(mark.sid.to_string());
                    } else {
                        // round 6：事务/DB 守卫内绝不取会话锁 —— 只记录待办，
                        // 由调用方在 DB 守卫释放后统一登记阻断。
                        block_on_release.insert(mark.sid.to_string());
                        new_conflict_sids.insert(mark.sid.to_string());
                    }
                }
                log::debug!(
                    "Clear/Mark 同秒无法定序，抑制 Mark（sid={}, ts={}）",
                    mark.sid,
                    mark.ts
                );
                continue;
            }
            let force_new_instance = mark.pending_clear && !cleared.contains_key(mark.sid);
            match question_wait::apply_mark_in_transaction(
                &tx,
                mark.tool,
                mark.sid,
                mark.ts,
                "等待回答",
                mark.payload,
                force_new_instance,
            ) {
                Ok(marked) => {
                    applied_flags[i] = marked.applied;
                    let _ = &cleared;
                    if marked.applied {
                        if let Some(&conflict_ts) = conflict_ts_by_sid.get(mark.sid) {
                            if mark.ts > conflict_ts {
                                conflict_release_candidates
                                    .push((mark.sid.to_string(), conflict_ts));
                            }
                        }
                        // 可定序的新事件落库：该会话不再不可定序，spool 可在提交后删。
                        if !same_ts_clear && !unknown_gate_sids.contains(mark.sid) {
                            unorderable_sids.remove(mark.sid);
                        }
                    }
                    // 幂等重放（fresh_instance=None）不得产生代际证明。
                    if let Some(instance) = marked.fresh_instance {
                        new_generations.push((
                            mark.tool.to_string(),
                            mark.sid.to_string(),
                            instance,
                        ));
                    }
                }
                Err(error) => {
                    result = Err(error);
                    break;
                }
            }
        }
        for (i, applied) in applied_flags.into_iter().enumerate() {
            if applied {
                applied_marks.insert((marks[i].tool.to_string(), marks[i].sid.to_string()));
            }
        }
    }

    let outcome = if result.is_ok() {
        match tx.commit() {
            Ok(()) => QuestionEventBatchOutcome {
                applied_marks,
                #[cfg(test)]
                committed_watermarks: cleared.clone(),
                new_generation_marks: new_generations.clone(),
                block_on_release: block_on_release.iter().cloned().collect(),
                committed_clears: cleared
                    .iter()
                    .filter(|(sid, _)| !unorderable_sids.contains(*sid))
                    .map(|(sid, ts)| (sid.clone(), *ts))
                    .collect(),
                conflicted_sids: unorderable_sids.iter().cloned().collect(),
                ok: true,
            },
            Err(error) => {
                log::warn!("问答事件批事务提交失败，保留 Clear spool: {error}");
                QuestionEventBatchOutcome {
                    block_on_release: block_on_release.iter().cloned().collect(),
                    ..Default::default()
                }
            }
        }
    } else {
        drop(tx); // 显式回滚（Result 已带走错误）；spool 文件保留待下轮重试
        if let Err(error) = result {
            log::warn!("问答事件批写库失败，保留 Clear spool: {error}");
        }
        QuestionEventBatchOutcome {
            block_on_release: block_on_release.iter().cloned().collect(),
            ..Default::default()
        }
    };
    // round 8 Important 2：**先按版本完成文件清理，再生成最终闸门结果**。返回
    // outcome 不得早于删除定稿，否则闸门看到的 committed_clears/conflicted_sids
    // 与磁盘真值不一致。
    let mut final_outcome = outcome;
    if final_outcome.ok {
        // 只有**本轮新写**的冲突否决解除；历史冲突（更晚 Clear/Mark 已提交）允许解除。
        let veto_release: std::collections::HashSet<String> = new_conflict_sids.clone();
        for (sid, version_ts) in &conflict_release_candidates {
            if veto_release.contains(sid) {
                unorderable_sids.insert(sid.clone());
                continue;
            }
            if crate::monitor::hooks::clear_unorderable_if_version(events_dir, sid, *version_ts) {
                unorderable_sids.remove(sid);
            } else {
                // 版本已变（新冲突）或删除失败 → 保持阻写与 spool 留存。
                unorderable_sids.insert(sid.clone());
            }
        }
        // 事务已提交——此刻才删证据文件；不可定序/冲突会话的 spool 必须留存。
        let deletable: Vec<std::path::PathBuf> = groups
            .iter()
            .filter(|g| !unorderable_sids.contains(&g.session_id))
            .flat_map(|g| g.files.iter().cloned())
            .collect();
        // round 9：逐文件删除结果 + 三态复查定稿。
        let delete_results = crate::monitor::hooks::delete_clear_spool_files_checked(&deletable);
        let mut unknown_sids: std::collections::HashSet<String> = std::collections::HashSet::new();
        for (path, result) in &delete_results {
            if result.is_err() {
                if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                    if let Some(sid) = crate::monitor::hooks::parse_spool_sid_for_adapter(name) {
                        unknown_sids.insert(sid);
                    }
                }
            }
        }
        // 三态复查：只有明确「已清空」的会话才允许解闸；未知 / 仍存在一律不放行。
        // 清理之后才能核验是否有新证据。单独的有界只读任务只读文件名，一次覆盖所有会话；
        // 超时、忙或枚举失败时不能解闸。任何迟到的读取结果都没有提交能力。
        let not_cleared: std::collections::HashSet<String> = if cleared.is_empty() {
            Default::default()
        } else {
            let dir = events_dir.to_owned();
            let remaining = crate::monitor::walk_budget::run_bounded(
                "question-spool-recheck",
                crate::monitor::walk_budget::READONLY_ROOT_BUDGET,
                move || crate::monitor::hooks::remaining_spool_sessions(&dir),
            )
            .ok()
            .and_then(Result::ok);
            cleared
                .keys()
                .filter(|sid| remaining.as_ref().is_none_or(|set| set.contains(*sid)))
                .cloned()
                .collect()
        };
        // round 10 Critical：**禁止在 DB 守卫内取会话写锁**。清理失败 / 复查未知
        // 的会话只登记到 block_on_release，由调用方在 DB 守卫释放后统一阻写。
        for sid in unknown_sids.iter().chain(not_cleared.iter()) {
            unorderable_sids.insert(sid.clone());
            final_outcome.block_on_release.push(sid.clone());
        }
        final_outcome.committed_clears = cleared
            .iter()
            .filter(|(sid, _)| !unorderable_sids.contains(*sid) && !not_cleared.contains(*sid))
            .map(|(sid, ts)| (sid.clone(), *ts))
            .collect();
        final_outcome.conflicted_sids = unorderable_sids.iter().cloned().collect();
        // round 4 Important 1：已提交的水位同时确认进程内待确认事件。
        for (sid, water_ts) in &cleared {
            crate::monitor::hooks::release_pending_clear_events_committed(sid, *water_ts);
        }
    }
    final_outcome
}

/// 老兼容口（仅既有测试使用；生产扫描走 [`apply_question_event_batch`] 单事务路径）。
#[cfg(test)]
fn consume_question_clear_spools(
    conn: &rusqlite::Connection,
    events_dir: &std::path::Path,
) -> std::collections::HashMap<String, i64> {
    use crate::database::dao::question_wait;
    const TOOLS: &[&str] = &[
        "claude",
        "codex",
        "opencode",
        "openclaw",
        "kimi",
        "workbuddy",
        "zcode",
        "dsh",
    ];
    let mut cleared = std::collections::HashMap::new();
    for group in crate::monitor::hooks::read_clear_spool_groups(events_dir) {
        let mut safe = true;
        for tool in TOOLS {
            match question_wait::mark_ts_of(conn, tool, &group.session_id) {
                Ok(Some(ts)) if ts <= group.latest.ts => {
                    if !question_wait::clear_checked(conn, tool, &group.session_id) {
                        log::warn!("Clear spool 数据库清除失败，将重试: {}", group.session_id);
                        safe = false;
                        break;
                    }
                    cleared
                        .entry(group.session_id.clone())
                        .and_modify(|ts: &mut i64| *ts = (*ts).max(group.latest.ts))
                        .or_insert(group.latest.ts);
                }
                Ok(None) => {
                    // 无行可删也是**已消费的 Clear**：随后同轮缓存 Mark 若早于
                    // 该 Clear，仍须抑制（否则旧问卷会复活）。
                    cleared
                        .entry(group.session_id.clone())
                        .and_modify(|ts: &mut i64| *ts = (*ts).max(group.latest.ts))
                        .or_insert(group.latest.ts);
                }
                Ok(Some(_)) => {}
                Err(error) => {
                    log::warn!(
                        "Clear spool 数据库读取失败，将重试: {}: {error}",
                        group.session_id
                    );
                    safe = false;
                    break;
                }
            }
        }
        if safe {
            crate::monitor::hooks::delete_clear_spool_files(&group.files);
        }
    }
    cleared
}

// T9 round 4：复审四项的真实生产路径回归（独立文件，避免主测试文件膨胀）。
#[cfg(test)]
#[path = "t9_gate_tests.rs"]
mod t9_gate;

/// 测试缝：只带 spool 的生产编排（无 Mark / 无原生 Clear 输入）。
#[cfg(test)]
pub(crate) fn apply_scan_question_events_spool_only_for_test(events_dir: &std::path::Path) -> bool {
    apply_scan_question_events(events_dir, &[], &[]).ok
}

#[cfg(test)]
mod tests {
    use super::*;

    /// **T9 P1-2 回归**：观察到原生 Clear 后，扫描线程必须在取会话写锁**之前**
    /// 已发布不可变待确认事件——发键方持会话读锁时末端 pre_write 只读注册表
    /// 也必须看到证据（否则 spool 写失败 + 主事件成功会放行旧问卷按键）。
    /// 同步点用 `set_block_lock_hook`（mark_pending_clear_block 取写锁前触发）。
    #[test]
    fn pending_clear_registered_before_gate_write_lock() {
        let temp = tempfile::tempdir().unwrap();
        let sid = "t9-p1-2-observe-order";
        let clear = crate::monitor::hooks::HookEvent {
            event: "Stop".into(),
            ts: chrono::Utc::now().timestamp(),
            last_event_at: String::new(),
            session_id: sid.to_string(),
            tool_name: String::new(),
            tool_input: None,
            message: None,
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let (tx_seen, rx_seen) = std::sync::mpsc::channel::<bool>();
        crate::monitor::hooks::set_block_lock_hook(std::thread::current().id(), sid, Some(tx));
        // 观察端：钩子触发时（尚未取写锁）读取注册表并回报。
        let seen = std::thread::spawn(move || {
            if rx.recv_timeout(std::time::Duration::from_secs(5)).is_ok() {
                let visible = crate::monitor::hooks::has_pending_clear_events(sid);
                let _ = tx_seen.send(visible);
            }
        });
        super::apply_scan_question_events(temp.path(), &[], &[QuestionClearInput { event: clear }]);
        let visible = rx_seen
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("必须到达会话阻写锁点");
        assert!(
            visible,
            "取会话写锁前必须先发布不可变待确认 Clear（否则 pre_write 读不到证据）"
        );
        crate::monitor::hooks::set_block_lock_hook(std::thread::current().id(), sid, None);
        seen.join().unwrap();
        // **不调用全局 reset**：那会并行清掉其它用例正在使用的注册表（t9_gate
        // 用例因此间歇失败）。本用例使用全局唯一的 sid，残留闸门/事件不影响
        // 其它会话；专项清理由该 sid 自身语义承担。
    }

    /// **T9 P1-2b 回归**：同快照含 A、B 两条原生 Clear，A 的会话读锁被发键方
    /// 持有（扫描线程取得 A 的写锁会阻塞）时，B 的待确认事实必须在**任何**写锁
    /// 等待之前就以只读方式发布——否则 B 的 spool 写失败 + 主事件已落时，B 的
    /// 末端 pre_write 可能放行旧按键。
    #[test]
    fn later_session_clear_is_published_before_any_gate_write_lock() {
        let temp = tempfile::tempdir().unwrap();
        let sid_a = "t9-p1-2b-lock-a";
        let sid_b = "t9-p1-2b-lock-b";
        let mk = |sid: &str| crate::monitor::hooks::HookEvent {
            event: "Stop".into(),
            ts: chrono::Utc::now().timestamp(),
            last_event_at: String::new(),
            session_id: sid.to_string(),
            tool_name: String::new(),
            tool_input: None,
            message: None,
        };
        // 发键方：持有 A 的会话读锁（扫描线程取 A 写锁会被阻塞）。
        let lock_a = crate::monitor::hooks::gate_lock_for_test(sid_a);
        let read_guard = lock_a.read().unwrap_or_else(|e| e.into_inner());
        let (tx, rx) = std::sync::mpsc::channel::<bool>();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let dir = temp.path().to_path_buf();
        let scan = std::thread::spawn(move || {
            super::apply_scan_question_events(
                &dir,
                &[],
                &[
                    QuestionClearInput { event: mk(sid_a) },
                    QuestionClearInput { event: mk(sid_b) },
                ],
            );
            let _ = done_tx.send(());
        });
        // 等扫描线程开始等待：轮询 B 的发布是否已可见（B 的发布必须发生在
        // 试图取 A 写锁之前）。
        let mut visible_before_a_released = false;
        for _ in 0..500 {
            if crate::monitor::hooks::has_pending_clear_events(sid_b) {
                visible_before_a_released = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
            if done_rx.try_recv().is_ok() {
                break;
            }
        }
        let _ = tx.send(visible_before_a_released);
        drop(read_guard);
        scan.join().unwrap();
        assert!(
            rx.recv_timeout(std::time::Duration::from_secs(2))
                .unwrap_or(false),
            "A 写锁被持期间，B 的不可变待确认 Clear 必须已发布（否则末端 pre_write 看不到证据）"
        );
    }

    /// 本轮消费 Clear 必须报告会话 id：扫描循环据此丢弃**同轮缓存**的旧 Mark。
    /// （缓存快照里的 Mark 可能早于 Clear；重写会生成新实例，让旧锚点复活。）
    #[test]
    fn clear_consumption_reports_session_for_cached_mark_suppression() {
        let temp = tempfile::tempdir().unwrap();
        let sid = "b4-clear-reported";
        let now = chrono::Utc::now().timestamp();
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        crate::database::dao::question_wait::mark(
            &conn,
            "claude",
            sid,
            now - 1,
            "等待回答",
            Some(r#"{"questions":[{"question":"same"}]}"#),
        );
        let clear = crate::monitor::hook_listener::parse_hook_stdin(&format!(
            r#"{{"session_id":"{sid}","hook_event_name":"Stop"}}"#
        ))
        .unwrap();
        crate::monitor::hook_listener::write_event_file(temp.path(), &clear, now).unwrap();
        let cleared = consume_question_clear_spools(&conn, temp.path());
        assert!(cleared.contains_key(sid), "已消费的 Clear 必须上报会话 id");
        assert!(!crate::database::dao::question_wait::has(
            &conn, "claude", sid
        ));
    }

    /// T9 RED：Clear spool 延迟一轮（期间有普通扫描）+ 同内容新卷 → Clear 不得
    /// 被当过期删除，旧 anchor 必须彻底失效。
    #[test]
    fn delayed_clear_spool_with_same_content_new_volume_invalidates_old_anchor() {
        use crate::database::dao::question_wait;
        let temp = tempfile::tempdir().unwrap();
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        let now = chrono::Utc::now().timestamp();
        let payload = Some(r#"{"questions":[{"question":"same"}]}"#);
        question_wait::mark_with_ts(
            &conn,
            "claude",
            "t9-delayed",
            now - 100,
            "等待回答",
            payload,
            false,
        );
        let old = question_wait::instance_payload_of(&conn, "claude", "t9-delayed")
            .unwrap()
            .0;

        // Clear 事件落 spool 但本轮扫描尚未消费：同轮**缓存** Mark（其事件时间早于
        // Clear）必须被事件序挡住，不得把旧实例续成“新实例”。
        let clear = crate::monitor::hook_listener::parse_hook_stdin(
            r#"{"session_id":"t9-delayed","hook_event_name":"Stop"}"#,
        )
        .unwrap();
        crate::monitor::hook_listener::write_event_file(temp.path(), &clear, now - 50).unwrap();
        let first = apply_question_event_batch(
            &conn,
            temp.path(),
            &[QuestionMarkInput {
                tool: "claude",
                sid: "t9-delayed",
                ts: now - 60,
                payload,
                pending_clear: true,
            }],
            &[],
            None,
        );
        assert!(first.ok);
        assert!(!first
            .applied_marks
            .contains(&("claude".into(), "t9-delayed".into())));
        assert!(
            question_wait::instance_payload_of(&conn, "claude", "t9-delayed").is_none(),
            "旧实例必须已被 Clear 删除，且缓存的旧 Mark 不得复活它"
        );

        // 下一轮（中间扫描已过）：同内容新卷 Mark（事件晚于 Clear）才落库
        let second = apply_question_event_batch(
            &conn,
            temp.path(),
            &[QuestionMarkInput {
                tool: "claude",
                sid: "t9-delayed",
                ts: now - 40,
                payload,
                pending_clear: false,
            }],
            &[],
            None,
        );
        assert!(second.ok);
        assert_eq!(
            question_wait::clear_watermark_ts_of(&conn, "t9-delayed").unwrap(),
            Some(now - 50)
        );
        assert!(!crate::monitor::hooks::has_pending_clear_for(
            temp.path(),
            "t9-delayed"
        ));
        let new = question_wait::instance_payload_of(&conn, "claude", "t9-delayed")
            .unwrap()
            .0;
        assert_ne!(new, old, "同内容新卷必须换新实例，旧 anchor 彻底失效");
    }

    /// T9 RED：无行 Clear 持久化水位跨多轮扫描；下一轮 Mark 不得复活旧 anchor。
    #[test]
    fn no_row_clear_watermark_survives_multiple_scans() {
        use crate::database::dao::question_wait;
        let temp = tempfile::tempdir().unwrap();
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        let now = chrono::Utc::now().timestamp();
        let clear = crate::monitor::hook_listener::parse_hook_stdin(
            r#"{"session_id":"t9-no-row","hook_event_name":"Stop"}"#,
        )
        .unwrap();
        crate::monitor::hook_listener::write_event_file(temp.path(), &clear, now).unwrap();

        // 第一轮：无行可删，但 Clear 必须写入持久水位
        let first = apply_question_event_batch(&conn, temp.path(), &[], &[], None);
        assert!(first.ok);
        assert_eq!(
            question_wait::clear_watermark_ts_of(&conn, "t9-no-row").unwrap(),
            Some(now)
        );

        // 第二轮：普通扫描（无 spool），旧/同秒 Mark 不得复活
        let second = apply_question_event_batch(
            &conn,
            temp.path(),
            &[QuestionMarkInput {
                tool: "claude",
                sid: "t9-no-row",
                ts: now,
                payload: None,
                pending_clear: false,
            }],
            &[],
            None,
        );
        assert!(second.ok);
        assert!(!second
            .applied_marks
            .contains(&("claude".into(), "t9-no-row".into())));
        assert!(!question_wait::has(&conn, "claude", "t9-no-row"));
    }

    /// T9 RED：事务失败注入 → spool 不删、Mark 不落库（保守降级）。
    #[test]
    fn batch_transaction_failure_keeps_spool_and_state_conservative() {
        use crate::database::dao::question_wait;
        let temp = tempfile::tempdir().unwrap();
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        let now = chrono::Utc::now().timestamp();
        question_wait::mark_with_ts(&conn, "claude", "t9-fail", now - 10, "old", None, false);
        let clear = crate::monitor::hook_listener::parse_hook_stdin(
            r#"{"session_id":"t9-fail","hook_event_name":"Stop"}"#,
        )
        .unwrap();
        crate::monitor::hook_listener::write_event_file(temp.path(), &clear, now).unwrap();
        conn.execute_batch("CREATE TRIGGER reject_clear BEFORE DELETE ON question_wait_marks BEGIN SELECT RAISE(FAIL, 'blocked'); END;").unwrap();

        let outcome = apply_question_event_batch(
            &conn,
            temp.path(),
            &[QuestionMarkInput {
                tool: "claude",
                sid: "t9-fail",
                ts: now + 1,
                payload: None,
                pending_clear: true,
            }],
            &[],
            None,
        );
        assert!(!outcome.ok, "写库失败必须报降级");
        assert!(crate::monitor::hooks::has_pending_clear_for(
            temp.path(),
            "t9-fail"
        ));
        assert_eq!(
            question_wait::mark_ts_of(&conn, "claude", "t9-fail").unwrap(),
            Some(now - 10)
        );
        assert_eq!(
            question_wait::clear_watermark_ts_of(&conn, "t9-fail").unwrap(),
            None
        );
    }

    /// 复审 Important：hook Clear 无 spool（helper 写失败/延迟读取）时，原生 Clear
    /// 必须进同一事务删库+推进水位，旧卡不得复活；同批 Mark 按事件序判定。
    #[test]
    fn native_hook_clear_without_spool_is_applied_in_transaction() {
        use crate::database::dao::question_wait;
        let temp = tempfile::tempdir().unwrap();
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        let now = chrono::Utc::now().timestamp();
        let payload = Some(r#"{"questions":[{"question":"same"}]}"#);
        question_wait::mark_with_ts(&conn, "claude", "t9-native", now - 10, "", payload, false);
        let old = question_wait::instance_payload_of(&conn, "claude", "t9-native")
            .unwrap()
            .0;
        assert!(!crate::monitor::hooks::has_pending_clear_for(
            temp.path(),
            "t9-native"
        ));

        // 无 spool：原生 Clear 事件（ts=now）随本批事务落库
        let outcome = apply_question_event_batch(
            &conn,
            temp.path(),
            &[],
            &[QuestionClearInput {
                event: hook_event_with_sid("Stop", "t9-native", now),
            }],
            None,
        );
        assert!(outcome.ok);
        assert!(!question_wait::has(&conn, "claude", "t9-native"));
        assert_eq!(
            question_wait::clear_watermark_ts_of(&conn, "t9-native").unwrap(),
            Some(now)
        );

        // 旧/同秒 Mark 不得复活；更晚的新卷 Mark 才落库且换实例
        let stale = apply_question_event_batch(
            &conn,
            temp.path(),
            &[QuestionMarkInput {
                tool: "claude",
                sid: "t9-native",
                ts: now,
                payload,
                pending_clear: false,
            }],
            &[],
            None,
        );
        assert!(stale.ok);
        assert!(!stale
            .applied_marks
            .contains(&("claude".into(), "t9-native".into())));
        let fresh = apply_question_event_batch(
            &conn,
            temp.path(),
            &[QuestionMarkInput {
                tool: "claude",
                sid: "t9-native",
                ts: now + 1,
                payload,
                pending_clear: false,
            }],
            &[],
            None,
        );
        assert!(fresh
            .applied_marks
            .contains(&("claude".into(), "t9-native".into())));
        let new = question_wait::instance_payload_of(&conn, "claude", "t9-native")
            .unwrap()
            .0;
        assert_ne!(new, old, "原生 Clear 后新卷必须换实例，旧锚失效");
    }

    /// 复审 Important：同秒 Clear/Mark 无法定序 → 保守抑制 Mark（不写库、不进
    /// 内存镜像），宁可漏一张卡也不让旧锚复活。
    #[test]
    fn same_timestamp_clear_and_mark_is_unorderable_and_suppresses_mark() {
        use crate::database::dao::question_wait;
        let temp = tempfile::tempdir().unwrap();
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        let now = chrono::Utc::now().timestamp();
        let outcome = apply_question_event_batch(
            &conn,
            temp.path(),
            &[QuestionMarkInput {
                tool: "claude",
                sid: "t9-same-ts",
                ts: now,
                payload: Some("{}"),
                pending_clear: false,
            }],
            &[QuestionClearInput {
                event: hook_event_with_sid("Stop", "t9-same-ts", now),
            }],
            None,
        );
        assert!(outcome.ok);
        assert!(!outcome
            .applied_marks
            .contains(&("claude".into(), "t9-same-ts".into())));
        assert!(!question_wait::has(&conn, "claude", "t9-same-ts"));
        assert_eq!(
            question_wait::clear_watermark_ts_of(&conn, "t9-same-ts").unwrap(),
            Some(now)
        );
    }

    /// 复审 Critical 真实两轮：第一轮**看不到 Clear**，新 Mark 落库沿用旧 instance；
    /// 第二轮迟到 Clear 跨过代际边界 → 同事务轮换 instance（旧锚失效），
    /// 但较新 Mark 的载荷随行存续。
    #[test]
    fn late_clear_rotates_instance_of_surviving_mark_across_two_rounds() {
        use crate::database::dao::question_wait;
        let temp = tempfile::tempdir().unwrap();
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        let now = chrono::Utc::now().timestamp();
        let sid = "t9-generation";
        let payload = Some(r#"{"questions":[{"question":"same"}]}"#);
        question_wait::mark_with_ts(&conn, "claude", sid, now - 100, "", payload, false);
        let old = question_wait::instance_payload_of(&conn, "claude", sid)
            .unwrap()
            .0;

        // 第一轮：Clear 尚不可见（无 spool、无原生事件）→ 新 Mark 落库，
        // pending_clear=false，沿用旧 instance（这正是原缺陷的成因）。
        let round1 = apply_question_event_batch(
            &conn,
            temp.path(),
            &[QuestionMarkInput {
                tool: "claude",
                sid,
                ts: now + 10,
                payload,
                pending_clear: false,
            }],
            &[],
            None,
        );
        assert!(round1.ok);
        let after_first = question_wait::instance_payload_of(&conn, "claude", sid).unwrap();
        assert_eq!(after_first.0, old, "第一轮没有 Clear 证据，实例尚未轮换");
        assert_eq!(
            question_wait::mark_ts_of(&conn, "claude", sid).unwrap(),
            Some(now + 10)
        );

        // 第二轮：迟到的旧 Clear（ts=now）才进入 spool。
        let clear = crate::monitor::hook_listener::parse_hook_stdin(&format!(
            r#"{{"session_id":"{sid}","hook_event_name":"Stop"}}"#
        ))
        .unwrap();
        crate::monitor::hook_listener::write_event_file(temp.path(), &clear, now).unwrap();
        let round2 = apply_question_event_batch(&conn, temp.path(), &[], &[], None);
        assert!(round2.ok);
        let after_second =
            question_wait::instance_payload_of(&conn, "claude", sid).expect("较新 Mark 必须存续");
        assert_ne!(after_second.0, old, "旧锚必须失效（instance 已轮换）");
        assert_eq!(
            after_second.1, r#"{"questions":[{"question":"same"}]}"#,
            "新卷载荷必须保留"
        );
        assert_eq!(
            question_wait::clear_watermark_ts_of(&conn, sid).unwrap(),
            Some(now)
        );
        assert!(!crate::monitor::hooks::has_pending_clear_for(
            temp.path(),
            sid
        ));
    }

    /// 复审 Important：原生 Clear 采集必须脱离活跃会话列表——已离场会话的
    /// SessionEnd 事件仍要进批次。
    #[test]
    fn native_clear_is_collected_even_when_session_is_absent_from_snapshot() {
        let mut events = HashMap::new();
        events.insert(
            "departed-session".to_string(),
            hook_event_with_sid("SessionEnd", "departed-session", 1_234),
        );
        events.insert(
            "active-question".to_string(),
            hook_ev_tool("PreToolUse", "AskUserQuestion", Some("{}"), 1_235),
        );
        let inputs = question_clear_inputs_from_hook_events(&events);
        assert_eq!(inputs.len(), 1, "只有离场会话的 Clear 被采集");
        assert_eq!(inputs[0].sid(), "departed-session");
        assert_eq!(inputs[0].ts(), 1_234);
    }

    /// 复审 Important：同秒 spool 不可定序时必须**留存真实文件**，不能随提交删除。
    #[test]
    fn same_timestamp_spool_file_is_retained_after_batch() {
        use crate::database::dao::question_wait;
        let temp = tempfile::tempdir().unwrap();
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        let now = chrono::Utc::now().timestamp();
        let sid = "t9-same-ts-spool";
        let clear = crate::monitor::hook_listener::parse_hook_stdin(&format!(
            r#"{{"session_id":"{sid}","hook_event_name":"Stop"}}"#
        ))
        .unwrap();
        crate::monitor::hook_listener::write_event_file(temp.path(), &clear, now).unwrap();
        assert!(crate::monitor::hooks::has_pending_clear_for(
            temp.path(),
            sid
        ));

        let outcome = apply_question_event_batch(
            &conn,
            temp.path(),
            &[QuestionMarkInput {
                tool: "claude",
                sid,
                ts: now,
                payload: Some("{}"),
                pending_clear: true,
            }],
            &[],
            None,
        );
        assert!(outcome.ok);
        assert!(!outcome
            .applied_marks
            .contains(&("claude".into(), sid.to_string())));
        assert!(!question_wait::has(&conn, "claude", sid));
        assert!(
            crate::monitor::hooks::has_pending_clear_for(temp.path(), sid),
            "同秒不可定序的 spool 必须留存，供下一轮重试"
        );
    }

    /// 复审 Important：事务失败后原生 Clear 必须落可重试 spool，阻止未落库时写操作。
    #[test]
    fn native_clear_retry_spool_blocks_writes_after_failure() {
        let temp = tempfile::tempdir().unwrap();
        let sid = "t9-native-retry";
        let now = chrono::Utc::now().timestamp();
        let event = hook_ev("Stop", now);
        let mut event = event;
        event.session_id = sid.to_string();
        // 生产 hook 主事件文件（原生 Clear 的证据源）
        crate::monitor::hook_listener::write_event_file(
            temp.path(),
            &crate::monitor::hook_listener::parse_hook_stdin(&format!(
                r#"{{"session_id":"{sid}","hook_event_name":"Stop"}}"#
            ))
            .unwrap(),
            now,
        )
        .unwrap();
        // 模拟 helper 未写成 spool（只剩主事件文件）：清掉 write_event_file 自动落的 spool。
        for group in crate::monitor::hooks::read_clear_spool_groups(temp.path()) {
            crate::monitor::hooks::delete_clear_spool_files(&group.files);
        }
        assert!(!crate::monitor::hooks::has_pending_clear_for(
            temp.path(),
            sid
        ));

        let _ = persist_native_clear_retry(
            temp.path(),
            &[QuestionClearInput {
                event: hook_event_with_sid("Stop", sid, now),
            }],
        );
        assert!(
            crate::monitor::hooks::has_pending_clear_for(temp.path(), sid),
            "失败后必须有可重试证据，发键前据此 stop"
        );
    }

    /// round 3 Critical：批次失败后用**已捕获事件**写重试证据；随后主事件被覆盖、
    /// 超过 30s TTL，仍不得丢失阻写依据。重试写盘失败必须返回 Err 且闸保持 true。
    #[test]
    fn retry_uses_captured_event_survives_overwrite_and_propagates_write_failure() {
        use crate::monitor::hooks::{clear_pending_clear_block, has_pending_clear_for};
        let temp = tempfile::tempdir().unwrap();
        let sid = "t9-captured-retry";
        // **按 SID 清理**（P1）：全表清空会破坏并行用例正在使用的闸门。
        crate::monitor::hooks::reset_session_gate_for_test(sid);
        let now = chrono::Utc::now().timestamp();
        // 写主事件文件，再清掉自动 spool（模拟 helper spool 失败）
        let parsed = crate::monitor::hook_listener::parse_hook_stdin(&format!(
            r#"{{"session_id":"{sid}","hook_event_name":"Stop"}}"#
        ))
        .unwrap();
        crate::monitor::hook_listener::write_event_file(temp.path(), &parsed, now).unwrap();
        for group in crate::monitor::hooks::read_clear_spool_groups(temp.path()) {
            crate::monitor::hooks::delete_clear_spool_files(&group.files);
        }

        // 主事件被**更晚事件覆盖**（sid 同名主文件被改写成另一个事件）
        let overwrite = crate::monitor::hook_listener::parse_hook_stdin(&format!(
            r#"{{"session_id":"{sid}","hook_event_name":"UserPromptSubmit"}}"#
        ))
        .unwrap();
        crate::monitor::hook_listener::write_event_file(temp.path(), &overwrite, now + 1).unwrap();
        // 且捕获事件时间已超 30s TTL（重读主事件将为空）
        let stale_captured = hook_event_with_sid("Stop", sid, now - 60);

        // 用捕获事件（而非重读）落重试证据：仍成功，闸门 true
        let ok = persist_native_clear_retry(
            temp.path(),
            &[QuestionClearInput {
                event: stale_captured.clone(),
            }],
        );
        assert!(ok.is_ok(), "捕获事件本身可序列化，不依赖主事件 TTL");
        assert!(has_pending_clear_for(temp.path(), sid));

        // 清掉 spool + block 后注入写盘失败：必须 Err，且闸门仍 true
        for group in crate::monitor::hooks::read_clear_spool_groups(temp.path()) {
            crate::monitor::hooks::delete_clear_spool_files(&group.files);
        }
        clear_pending_clear_block(sid);
        let blocked_dir = temp.path().join("nonexistent-write-target");
        assert!(std::fs::create_dir(&blocked_dir).is_ok());
        // 让 rename 目标目录不可写（目录只读在部分平台无效，改用存在同名目录占名）
        let occupied = blocked_dir.join(format!(
            "{sid}.clear.{}.{}.0.json",
            stale_captured.ts,
            std::process::id()
        ));
        let _ = occupied;
        // 用不存在目录直接触发写失败
        let missing = temp.path().join("does-not-exist");
        let failed = persist_native_clear_retry(
            &missing,
            &[QuestionClearInput {
                event: stale_captured,
            }],
        );
        assert!(failed.is_err(), "重试写盘失败必须传播");
        assert!(
            has_pending_clear_for(temp.path(), sid),
            "写失败后仍须零发键（进程内 block）"
        );
    }

    /// round 3 Important 三阶段真实文件：冲突当轮 → 下一轮无 Mark → 更晚可定序事件。
    #[test]
    fn same_second_conflict_persists_across_rounds_until_newer_evidence() {
        use crate::database::dao::question_wait;
        use crate::monitor::hooks::has_pending_clear_for;
        let temp = tempfile::tempdir().unwrap();
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        let now = chrono::Utc::now().timestamp();
        let sid = "t9-three-phase";
        // **按 SID 清理**（P1）：不全表清空。
        crate::monitor::hooks::reset_session_gate_for_test(sid);

        // 阶段 1：真实 spool + 同秒 Mark → Mark 抑制、spool 留存、冲突持久标记
        let clear = crate::monitor::hook_listener::parse_hook_stdin(&format!(
            r#"{{"session_id":"{sid}","hook_event_name":"Stop"}}"#
        ))
        .unwrap();
        crate::monitor::hook_listener::write_event_file(temp.path(), &clear, now).unwrap();
        let phase1 = apply_question_event_batch(
            &conn,
            temp.path(),
            &[QuestionMarkInput {
                tool: "claude",
                sid,
                ts: now,
                payload: Some("{}"),
                pending_clear: true,
            }],
            &[],
            None,
        );
        assert!(phase1.ok);
        assert!(!phase1
            .applied_marks
            .contains(&("claude".into(), sid.to_string())));
        assert!(has_pending_clear_for(temp.path(), sid));
        assert!(crate::monitor::hooks::unorderable_ts_of(temp.path(), sid).is_some());

        // 阶段 2：下一轮**没有任何 Mark**（会话离场/TTL 过期）→ spool 与冲突标记仍在
        let phase2 = apply_question_event_batch(&conn, temp.path(), &[], &[], None);
        assert!(phase2.ok);
        assert!(has_pending_clear_for(temp.path(), sid));
        assert!(crate::monitor::hooks::unorderable_ts_of(temp.path(), sid).is_some());
        assert!(question_wait::clear_watermark_ts_of(&conn, sid)
            .unwrap()
            .is_some());

        // 阶段 3：明确更晚的可定序 Mark（ts > 冲突 ts）→ 解除冲突，Mark 落库，spool 可删
        let phase3 = apply_question_event_batch(
            &conn,
            temp.path(),
            &[QuestionMarkInput {
                tool: "claude",
                sid,
                ts: now + 10,
                payload: Some("{}"),
                pending_clear: true,
            }],
            &[],
            None,
        );
        assert!(phase3.ok);
        assert!(phase3
            .applied_marks
            .contains(&("claude".into(), sid.to_string())));
        assert!(question_wait::has(&conn, "claude", sid));
        assert!(!has_pending_clear_for(temp.path(), sid));
        assert!(crate::monitor::hooks::unorderable_ts_of(temp.path(), sid).is_none());
    }

    /// 复审 Important：水位表读取失败（表被 rename）→ 不得吞成「从未 Clear」
    /// 放行 Mark；整批必须保守降级、spool 保留。
    #[test]
    fn watermark_read_failure_conservatively_rejects_mark_and_keeps_spool() {
        use crate::database::dao::question_wait;
        let temp = tempfile::tempdir().unwrap();
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        let now = chrono::Utc::now().timestamp();
        let clear = crate::monitor::hook_listener::parse_hook_stdin(
            r#"{"session_id":"t9-bad-read","hook_event_name":"Stop"}"#,
        )
        .unwrap();
        crate::monitor::hook_listener::write_event_file(temp.path(), &clear, now).unwrap();
        // 直接破坏水位表：读失败必须 Err，而不是 None
        conn.execute_batch(
            "ALTER TABLE question_wait_clear_watermarks RENAME TO watermark_hidden;",
        )
        .unwrap();
        assert!(question_wait::clear_watermark_ts_of(&conn, "t9-bad-read").is_err());

        let outcome = apply_question_event_batch(
            &conn,
            temp.path(),
            &[QuestionMarkInput {
                tool: "claude",
                sid: "t9-bad-read",
                ts: now + 1,
                payload: Some("{}"),
                pending_clear: true,
            }],
            &[],
            None,
        );
        assert!(!outcome.ok, "水位不可读 ⇒ 事件序不可证 ⇒ 保守降级");
        assert!(crate::monitor::hooks::has_pending_clear_for(
            temp.path(),
            "t9-bad-read"
        ));
        assert!(!question_wait::has(&conn, "claude", "t9-bad-read"));
    }

    #[test]
    fn clear_spool_survives_database_read_and_write_errors() {
        let temp = tempfile::tempdir().unwrap();
        let event = crate::monitor::hook_listener::parse_hook_stdin(
            r#"{"session_id":"clear-failure","hook_event_name":"Stop"}"#,
        )
        .unwrap();
        let now = chrono::Utc::now().timestamp();
        crate::monitor::hook_listener::write_event_file(temp.path(), &event, now).unwrap();
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        crate::database::dao::question_wait::mark(&conn, "claude", "clear-failure", now, "", None);
        conn.execute_batch("CREATE TRIGGER reject_clear BEFORE DELETE ON question_wait_marks BEGIN SELECT RAISE(FAIL, 'blocked'); END;").unwrap();
        let _ = consume_question_clear_spools(&conn, temp.path());
        assert!(crate::monitor::hooks::has_pending_clear_for(
            temp.path(),
            "clear-failure"
        ));
        conn.execute_batch("DROP TRIGGER reject_clear; ALTER TABLE question_wait_marks RENAME TO question_wait_hidden;").unwrap();
        let _ = consume_question_clear_spools(&conn, temp.path());
        assert!(crate::monitor::hooks::has_pending_clear_for(
            temp.path(),
            "clear-failure"
        ));
        conn.execute_batch("ALTER TABLE question_wait_hidden RENAME TO question_wait_marks;")
            .unwrap();
        let _ = consume_question_clear_spools(&conn, temp.path());
        assert!(!crate::monitor::hooks::has_pending_clear_for(
            temp.path(),
            "clear-failure"
        ));
        assert!(!crate::database::dao::question_wait::has(
            &conn,
            "claude",
            "clear-failure"
        ));
    }

    /// B4 竞态回归（T9 复审改造）：**调用真实 `apply_question_event_batch`**，
    /// 覆盖「先落较新 Mark → 再到旧 Clear」+ 同内容换卷：旧锚失效、新卷存续。
    #[test]
    fn clear_delete_failure_followed_by_mark_must_not_discard_clear_on_retry() {
        use crate::database::dao::question_wait;
        let temp = tempfile::tempdir().unwrap();
        let sid = "b4-clear-failed-before-mark";
        let now = chrono::Utc::now().timestamp();
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        let payload = Some(r#"{"questions":[{"question":"same"}]}"#);

        // ① 旧卷先落库（旧 anchor = old_instance）
        question_wait::mark_with_ts(&conn, "claude", sid, now - 100, "", payload, false);
        let old_instance = question_wait::instance_payload_of(&conn, "claude", sid)
            .unwrap()
            .0;

        // ② 较新 Mark（同内容换卷）先落库，绑定新实例；Clear spool 尚未被消费
        let newer = apply_question_event_batch(
            &conn,
            temp.path(),
            &[QuestionMarkInput {
                tool: "claude",
                sid,
                ts: now + 10,
                payload,
                pending_clear: true,
            }],
            &[],
            None,
        );
        assert!(newer.ok, "新卷 Mark 必须成功落库");
        let new_instance = question_wait::instance_payload_of(&conn, "claude", sid)
            .unwrap()
            .0;
        assert_ne!(new_instance, old_instance, "换卷必须生成新实例");
        // 旧卷 Clear 现在才落入 spool（事件时间早于新卷 Mark）
        let clear = crate::monitor::hook_listener::parse_hook_stdin(&format!(
            r#"{{"session_id":"{sid}","hook_event_name":"Stop"}}"#
        ))
        .unwrap();
        crate::monitor::hook_listener::write_event_file(temp.path(), &clear, now - 50).unwrap();

        // ③ 消费迟到的旧 Clear：有界 DELETE (ts <= clear.ts) 不得删掉较新 Mark
        let consumed = apply_question_event_batch(&conn, temp.path(), &[], &[], None);
        assert!(consumed.ok, "旧 Clear 必须成功消费并推进水位");
        assert_eq!(
            question_wait::clear_watermark_ts_of(&conn, sid).unwrap(),
            Some(now - 50)
        );
        let current = question_wait::instance_payload_of(&conn, "claude", sid)
            .expect("较新 Mark 必须存续，不得被迟到的旧 Clear 删掉");
        assert_eq!(current.0, new_instance, "新卷实例必须保持不变");
        assert_ne!(current.0, old_instance, "旧锚必须彻底失效");
        assert!(!crate::monitor::hooks::has_pending_clear_for(
            temp.path(),
            sid
        ));

        // ④ 写库失败注入：spool 留存 + 旧行不被半应用改写
        let fail_sid = "b4-clear-failure-retry";
        let fail_payload = Some(r#"{"questions":[{"question":"fail"}]}"#);
        question_wait::mark_with_ts(&conn, "claude", fail_sid, now - 5, "", fail_payload, false);
        let fail_clear = crate::monitor::hook_listener::parse_hook_stdin(&format!(
            r#"{{"session_id":"{fail_sid}","hook_event_name":"Stop"}}"#
        ))
        .unwrap();
        crate::monitor::hook_listener::write_event_file(temp.path(), &fail_clear, now).unwrap();
        conn.execute_batch("CREATE TRIGGER reject_clear BEFORE DELETE ON question_wait_marks BEGIN SELECT RAISE(FAIL, 'blocked'); END;").unwrap();
        let failed = apply_question_event_batch(
            &conn,
            temp.path(),
            &[QuestionMarkInput {
                tool: "claude",
                sid: fail_sid,
                ts: now + 1,
                payload: fail_payload,
                pending_clear: true,
            }],
            &[],
            None,
        );
        assert!(!failed.ok, "写库失败必须降级");
        assert!(crate::monitor::hooks::has_pending_clear_for(
            temp.path(),
            fail_sid
        ));
        assert_eq!(
            question_wait::mark_ts_of(&conn, "claude", fail_sid).unwrap(),
            Some(now - 5),
            "失败不得改写旧实例时间戳"
        );
    }

    /// NEEDS_FIX Important-2 结构回归：遍历段（可 detached 段）不得执行任何状态
    /// 提交。提交全部收敛在 `get_all_sessions_commit`（等待线程、单飞内串行）——
    /// 超时的 detached 旧线程只持有 `WalkedScan` 纯数据，自愈恢复后**无处提交**，
    /// 不会把旧轮的会话状态回写（未读池/等待标记/状态缓存/历史登记零副作用）。
    /// 哨兵：历史登记调用计数（提交段专属）+ 在跑工具记录（提交段专属）。
    #[test]
    fn walk_phase_alone_performs_no_state_commits() {
        let _bus_guard = crate::adapter::scan_bus::test_guard();
        // 种子在跑工具记录：遍历段若执行 record_running_tools（提交段专属）会覆盖它
        record_running_tools(std::iter::once("codex"));
        // NEEDS_FIX 终验（Important-B 哨兵扩展）：LAST_SEEN **内容快照**对比
        //（不只长度——同 PID 值覆盖也必须检出）
        let last_seen_before: std::collections::BTreeMap<u32, (String, String)> =
            crate::monitor::workbuddy_parser::LAST_SEEN_SESSIONS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .map(|(pid, v)| (*pid, v.clone()))
                .collect();
        let register_calls_before = COMMIT_REGISTER_CALLS.load(Ordering::SeqCst);
        let walked = get_all_sessions_walk();
        // 观测随产物携带（WalkedScan.observations）：机器无 WorkBuddy 会话时为空，
        // 断言不依赖真机数据——丢弃产物即零落表
        let _ = &walked.observations;
        assert_eq!(
            COMMIT_REGISTER_CALLS.load(Ordering::SeqCst),
            register_calls_before,
            "遍历段不得登记历史会话（register_sessions 是提交段专属）"
        );
        assert!(
            running_tool_ids().contains(&"codex".to_string()),
            "遍历段不得改写在跑工具记录（提交段专属）"
        );
        let last_seen_after_walk: std::collections::BTreeMap<u32, (String, String)> =
            crate::monitor::workbuddy_parser::LAST_SEEN_SESSIONS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .map(|(pid, v)| (*pid, v.clone()))
                .collect();
        assert_eq!(
            last_seen_after_walk, last_seen_before,
            "遍历段不得写心跳观测表（LAST_SEEN 落表是提交段专属；同 PID 值覆盖也算）"
        );
        // 模拟超时：产物直接丢弃（detached 线程恢复后只持有这些数据，无处提交）
        drop(walked);
        assert_eq!(
            COMMIT_REGISTER_CALLS.load(Ordering::SeqCst),
            register_calls_before,
            "超时丢弃产物后历史登记零变化"
        );
        assert!(
            running_tool_ids().contains(&"codex".to_string()),
            "超时丢弃产物后在跑工具记录零变化"
        );
        let last_seen_after_drop: std::collections::BTreeMap<u32, (String, String)> =
            crate::monitor::workbuddy_parser::LAST_SEEN_SESSIONS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .map(|(pid, v)| (*pid, v.clone()))
                .collect();
        assert_eq!(
            last_seen_after_drop, last_seen_before,
            "超时丢弃产物后心跳观测表**逐键逐值**零变化（同 PID 值覆盖也算泄漏）"
        );
    }

    #[test]
    fn poisoned_shared_system_lock_discards_state_and_is_reusable() {
        let _bus_guard = crate::adapter::scan_bus::test_guard();
        crate::adapter::scan_bus::reset_for_test();
        let join = std::thread::spawn(move || {
            let mut guard = SHARED_SYSTEM.lock().unwrap();
            *guard = Some(System::new());
            panic!("force SHARED_SYSTEM poison for regression test");
        });

        assert!(join.join().is_err(), "the injected panic must be captured");
        assert!(
            SHARED_SYSTEM.is_poisoned(),
            "the panic must poison SHARED_SYSTEM"
        );

        let guard = lock_shared_system(&SHARED_SYSTEM);
        assert!(guard.is_none(), "recovery must discard the old System");
        drop(guard);
        assert!(
            !SHARED_SYSTEM.is_poisoned(),
            "recovery must allow the next scan to acquire this lock"
        );

        let first = crate::adapter::scan_bus::publish_for_test(|| SessionsResponse {
            sessions: Vec::new(),
            total_count: 0,
            waiting_count: 0,
        });
        let next = crate::adapter::scan_bus::publish_for_test(|| SessionsResponse {
            sessions: Vec::new(),
            total_count: 0,
            waiting_count: 0,
        });
        assert_eq!(next.version, first.version + 1);
    }

    /// Fix 7 回归锁：旧入口 `adapter::get_all_sessions` 只允许**委托扫描总线**
    /// （单飞/快照/panic 自愈由 scan_bus 统一负责），不得保留第二套单飞护栏。
    /// 字面量用 concat! 拆分：include_str! 会把本测试自身纳入扫描面。
    #[test]
    fn get_all_sessions_is_a_thin_scan_bus_delegate() {
        let src = include_str!("mod.rs");
        let start = src
            .find(concat!("pub fn get_all_", "sessions()"))
            .expect("兼容入口缺失");
        let body = &src[start..(start + 500).min(src.len())];
        assert!(
            body.contains(concat!("scan_bus::", "current_or_scan")),
            "旧入口必须委托 scan_bus::current_or_scan，实际: {body}"
        );
        assert!(
            !src.contains(concat!("SCAN_", "FLIGHT")),
            "不得保留第二套单飞护栏（scan_bus 已是唯一扫描者）"
        );
    }

    #[test]
    fn test_get_all_sessions() {
        // 委托入口会写 scan_bus 进程级快照：与 scan_bus 测试共用全局锁，
        // 避免并行起跑时插进对方「种子 → 精确版本断言」窗口
        let _g = crate::adapter::scan_bus::test_guard();
        let response = get_all_sessions();
        eprintln!("=== SESSION SCAN ===");
        eprintln!(
            "Total: {}, Waiting: {}",
            response.total_count, response.waiting_count
        );
        for session in &response.sessions {
            eprintln!(
                "  [{:?}] {} {:?} pid={} form={:?} jump={} status={:?} msg={}",
                session.agent_type,
                session.project_name,
                session.status,
                session.pid,
                session.form,
                session.jump_supported,
                session.status,
                session.last_message.as_deref().unwrap_or("(none)")
            );
        }
        eprintln!("=== END ===");
    }

    // ==== T3 状态链：hook 事件→标记动作抽取函数单测 ====

    fn hook_sess(status: SessionStatus) -> Session {
        Session {
            id: "s-hook".into(),
            agent_type: crate::session::AgentType::Claude,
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
            last_activity_at: "2026-09-20T00:00:00Z".into(),
            pid: 77,
            cpu_usage: 0.0,
            active_subagent_count: 0,
            form: crate::session::ProcessForm::Cli,
            jump_supported: false,
            unread: false,
            turn_termination: crate::session::TurnTermination::Unknown,
            unread_turned_green_at_ms: None,
            dsh_instance_id: None,
            dsh_subagent: None,
        }
    }

    fn hook_event_with_sid(name: &str, sid: &str, ts: i64) -> crate::monitor::hooks::HookEvent {
        let mut event = hook_ev(name, ts);
        event.session_id = sid.to_string();
        event
    }

    fn hook_ev(name: &str, ts: i64) -> crate::monitor::hooks::HookEvent {
        crate::monitor::hooks::HookEvent {
            event: name.into(),
            ts,
            last_event_at: String::new(),
            session_id: String::new(),
            tool_name: String::new(),
            tool_input: None,
            message: None,
        }
    }

    /// T8：带 tool_name / tool_input 的事件构造（问答分支用例）
    fn hook_ev_tool(
        name: &str,
        tool_name: &str,
        tool_input: Option<&str>,
        ts: i64,
    ) -> crate::monitor::hooks::HookEvent {
        crate::monitor::hooks::HookEvent {
            event: name.into(),
            ts,
            last_event_at: String::new(),
            session_id: String::new(),
            tool_name: tool_name.into(),
            tool_input: tool_input.map(str::to_string),
            message: None,
        }
    }

    /// 批次丙 T1：带 Notification message 的事件构造（误标不写 / 正常审批用例）
    fn hook_ev_msg(
        event: &str,
        message: Option<&str>,
        ts: i64,
    ) -> crate::monitor::hooks::HookEvent {
        crate::monitor::hooks::HookEvent {
            event: event.into(),
            ts,
            last_event_at: String::new(),
            session_id: String::new(),
            tool_name: String::new(),
            tool_input: None,
            message: message.map(str::to_string),
        }
    }

    #[test]
    fn stop_expired_maps_idle_not_waiting() {
        // 污染层①退役回归锁：Stop 过期 → Idle（原版产 Waiting=「不落红」假红，
        // 计划 T3 裁决退役——「任务完成后不再假红 25 秒」）。
        //
        // **R03-5（测试严谨性 ④）**：事件时间改为 `now - 10`——仍在生产读侧 30s TTL
        // 内（`hooks::read_hook_events` 只放行 `now - ts < 30`），但已过 CLI grace
        // 默认 5s → 走「过期」分支。旧的 `now - 3600` 是**生产路径读不到**的样本：
        // 它替产品证明了一条不可达的链路（复审点名）。历史 1 小时样本保留在
        // `stop_expired_maps_idle_not_waiting_legacy_hour_old_sample`，明确标注
        // 「历史样本，不参与 TTL 契约」。
        let mut s = hook_sess(SessionStatus::Processing);
        let mut grace = HashMap::new();
        let now = 10_000;
        let action =
            apply_hook_event_to_session(&mut s, &hook_ev("Stop", now - 10), &mut grace, now);
        assert_eq!(action, HookMarkAction::Clear, "Stop 属清除清单");
        assert!(
            matches!(s.status, SessionStatus::Idle),
            "Stop 过期必须 Idle（退役后不假红），实际 {:?}",
            s.status
        );
    }

    /// **历史样本，不参与 TTL 契约**：`now - 3600` 的 Stop 在纯函数面上仍走「过期」
    /// 分支（`now - ts >= grace_secs`），但它**在生产路径读不到**（30s TTL）——保留
    /// 本用例只为锁住「过期分支不依赖具体差值」这一纯函数语义，**不得**据此宣称
    /// Claude 自动接力在 1 小时前的事件上可用。
    #[test]
    fn stop_expired_maps_idle_not_waiting_legacy_hour_old_sample() {
        let mut s = hook_sess(SessionStatus::Processing);
        let mut grace = HashMap::new();
        let now = 10_000;
        let action =
            apply_hook_event_to_session(&mut s, &hook_ev("Stop", now - 3_600), &mut grace, now);
        assert_eq!(action, HookMarkAction::Clear, "Stop 属清除清单");
        assert!(
            matches!(s.status, SessionStatus::Idle),
            "历史样本：过期分支与差值无关（生产可达性由读侧 TTL 保证）"
        );
    }

    #[test]
    fn stop_within_grace_holds_processing() {
        let mut s = hook_sess(SessionStatus::Idle);
        let mut grace = HashMap::new();
        let now = 10_000;
        let action =
            apply_hook_event_to_session(&mut s, &hook_ev("Stop", now - 1), &mut grace, now);
        assert_eq!(action, HookMarkAction::Clear);
        assert!(matches!(s.status, SessionStatus::Processing));
    }

    // ==== T4 F2b：子 agent 活动打标（终审发现 C / 决策 4）====

    /// 打标正例：活跃子 agent 在场 + 最新 hook 事件 ∈ PostToolUse 族 + 新鲜（< 30s TTL）
    #[test]
    fn flap_tagged_when_active_subagent_and_fresh_post_tool_use() {
        let mut grace = HashMap::new();
        let now = 10_000;
        // 事件略旧（5s）但在 TTL 内——生产路径 read_hook_events 只放行 <30s 的新鲜事件
        let mut s = hook_sess(SessionStatus::Processing);
        s.active_subagent_count = 2;
        apply_hook_event_to_session(&mut s, &hook_ev("PostToolUse", now - 5), &mut grace, now);
        assert!(
            s.flap_from_subagent_activity,
            "活跃子 agent + 新鲜 PostToolUse 必须打标（决策 4 谓词）"
        );
        // 小写 wire 形态（kimi 等工具的事件名）同族同判
        let mut s2 = hook_sess(SessionStatus::Processing);
        s2.active_subagent_count = 1;
        apply_hook_event_to_session(&mut s2, &hook_ev("postToolUse", now), &mut grace, now);
        assert!(s2.flap_from_subagent_activity);
        // PostToolUseFailure 属 PostToolUse 族
        let mut s3 = hook_sess(SessionStatus::Processing);
        s3.active_subagent_count = 1;
        apply_hook_event_to_session(
            &mut s3,
            &hook_ev("PostToolUseFailure", now),
            &mut grace,
            now,
        );
        assert!(s3.flap_from_subagent_activity);
    }

    /// 无活跃子 agent：即使 PostToolUse 新鲜也不打标（谓词第一项不满足）
    #[test]
    fn flap_not_tagged_without_active_subagent() {
        let mut s = hook_sess(SessionStatus::Processing);
        s.active_subagent_count = 0;
        let mut grace = HashMap::new();
        apply_hook_event_to_session(&mut s, &hook_ev("PostToolUse", 10_000), &mut grace, 10_000);
        assert!(
            !s.flap_from_subagent_activity,
            "无活跃子 agent 不得打标（纯主会话活动的提醒不受静默门影响）"
        );
    }

    /// 事件超 TTL（>30s）或非 PostToolUse 族：不打标（谓词后两项任一不满足）
    #[test]
    fn flap_not_tagged_on_stale_or_non_post_tool_use_event() {
        let mut grace = HashMap::new();
        let now = 10_000;
        // 超 TTL：即使子 agent 在场也不打标（活动证据已过期，不猜）
        let mut s = hook_sess(SessionStatus::Processing);
        s.active_subagent_count = 3;
        apply_hook_event_to_session(&mut s, &hook_ev("PostToolUse", now - 31), &mut grace, now);
        assert!(
            !s.flap_from_subagent_activity,
            "超 30s TTL 的 hook 事件不得打标"
        );
        // 非 PostToolUse 族（Stop / UserPromptSubmit / 审批族）：不打标——
        // 审批/等待提醒永不静默是 F2a 的红/waiting 豁免在打标侧的对偶
        for name in ["Stop", "UserPromptSubmit", "PermissionRequest"] {
            let mut s2 = hook_sess(SessionStatus::Processing);
            s2.active_subagent_count = 3;
            apply_hook_event_to_session(&mut s2, &hook_ev(name, now), &mut grace, now);
            assert!(
                !s2.flap_from_subagent_activity,
                "{name} 非 PostToolUse 族，不得打标"
            );
        }
    }

    #[test]
    fn approval_entry_events_mark_and_wait() {
        for name in ["PermissionRequest", "Notification"] {
            let mut s = hook_sess(SessionStatus::Processing);
            let mut grace = HashMap::new();
            let action =
                apply_hook_event_to_session(&mut s, &hook_ev(name, 10_000), &mut grace, 10_000);
            assert_eq!(action, HookMarkAction::Entry, "{name}");
            assert!(
                matches!(s.status, SessionStatus::Waiting),
                "{name} 应强制 Waiting，实际 {:?}",
                s.status
            );
        }
    }

    #[test]
    fn clear_family_actions_and_status_semantics() {
        let now = 10_000;
        // PostToolUse 系/Interrupt：Clear 动作，状态映射维持 None（Processing 保持）
        for name in ["PostToolUse", "PostToolUseFailure", "Interrupt"] {
            let mut s = hook_sess(SessionStatus::Processing);
            let mut grace = HashMap::new();
            let action = apply_hook_event_to_session(&mut s, &hook_ev(name, now), &mut grace, now);
            assert_eq!(action, HookMarkAction::Clear, "{name}");
            assert!(matches!(s.status, SessionStatus::Processing), "{name}");
        }
        // UserPromptSubmit：Clear 动作 + Thinking（既有映射保留）
        let mut s = hook_sess(SessionStatus::Idle);
        let mut grace = HashMap::new();
        let action =
            apply_hook_event_to_session(&mut s, &hook_ev("UserPromptSubmit", now), &mut grace, now);
        assert_eq!(action, HookMarkAction::Clear);
        assert!(matches!(s.status, SessionStatus::Thinking));
    }

    /// F3① 三家 adapter 全事件 → 动作映射完备性（表驱动，逐事件断言）。
    /// 事件名集合**从三家 adapter 的 `hook_events()` 直取**——新增事件未在本表
    /// 登记即测试失败，杜绝「注册了但状态链不认」的漏网（F1 类：kimi
    /// PermissionResult 曾漏接，审批后红灯永不落）。
    #[test]
    fn hook_event_action_matrix_covers_all_adapter_events() {
        use crate::adapter::AgentAdapter;
        let now = 10_000;
        // 期望动作 × 期望状态映射（None=不改状态）。Entry=写等待标记、Clear=删标记
        let table: &[(&str, HookMarkAction, Option<SessionStatus>)] = &[
            // claude 九事件
            ("Stop", HookMarkAction::Clear, None), // 状态随 grace 分岔，另测
            (
                "UserPromptSubmit",
                HookMarkAction::Clear,
                Some(SessionStatus::Thinking),
            ),
            (
                "SessionStart",
                HookMarkAction::None,
                Some(SessionStatus::Idle),
            ),
            (
                "SessionEnd",
                HookMarkAction::Clear,
                Some(SessionStatus::Finished),
            ),
            (
                "PreToolUse",
                HookMarkAction::None,
                Some(SessionStatus::Processing),
            ),
            ("PostToolUse", HookMarkAction::Clear, None),
            ("PostToolUseFailure", HookMarkAction::Clear, None),
            (
                "PermissionRequest",
                HookMarkAction::Entry,
                Some(SessionStatus::Waiting),
            ),
            (
                "Notification",
                HookMarkAction::Entry,
                Some(SessionStatus::Waiting),
            ),
            // codex 追加：PermissionRequest（同 claude）+ Interrupt（清除族）
            ("Interrupt", HookMarkAction::Clear, None),
            // kimi 二事件：PermissionResult=清除（F1 修复点——审批后回落绿灯）
            ("PermissionResult", HookMarkAction::Clear, None),
        ];
        // 注册面覆盖检查：三家声明的事件必须全部在上表登记（防新增事件漏表）
        for adapter in [
            &crate::adapter::claude::ClaudeAdapter as &dyn AgentAdapter,
            &crate::adapter::codex::CodexAdapter,
            &crate::adapter::kimi::KimiAdapter,
        ] {
            let tool = adapter.agent_type().tool_id().to_string();
            for ev in adapter.hook_events() {
                assert!(
                    table.iter().any(|(name, _, _)| *name == ev),
                    "adapter={tool} 的事件 {ev} 未在动作映射表登记——新增事件必须同步本表"
                );
            }
        }
        // 逐行断言：从 Processing 起（Waiting 进入事件另起 Idle 更易识别覆盖方向）
        for (name, want_action, want_status) in table {
            let mut s = hook_sess(SessionStatus::Processing);
            let mut grace = HashMap::new();
            let action = apply_hook_event_to_session(&mut s, &hook_ev(name, now), &mut grace, now);
            assert_eq!(action, *want_action, "{name} 动作");
            if let Some(status) = want_status {
                assert_eq!(s.status, *status, "{name} 状态映射");
            } else if *name != "Stop" {
                assert_eq!(
                    s.status,
                    SessionStatus::Processing,
                    "{name} 应维持状态（None 映射）"
                );
            }
        }
    }

    /// F3① 反向锁：清除族成员必须真清（不是「表里写了但分支漏接」）——
    /// 逐事件跑真流程：写 grace → 该事件 → 断言 Clear 动作。
    /// **Stop 例外**：其分支「记录 grace 并保留」（供下轮过期判定用），
    /// 故 grace 移除断言只覆盖其余清除族成员。
    #[test]
    fn every_clear_event_actually_clears_and_drops_grace() {
        let now = 10_000;
        for name in [
            "Stop",
            "UserPromptSubmit",
            "PostToolUse",
            "PostToolUseFailure",
            "Interrupt",
            "PermissionResult",
            "SessionEnd",
        ] {
            let mut s = hook_sess(SessionStatus::Processing);
            let mut grace = HashMap::new();
            grace.insert(s.pid, (now, 30));
            let action = apply_hook_event_to_session(&mut s, &hook_ev(name, now), &mut grace, now);
            assert_eq!(action, HookMarkAction::Clear, "{name} 必须产 Clear 动作");
            if name != "Stop" {
                assert!(
                    !grace.contains_key(&s.pid),
                    "{name} 必须移除 grace 记录（清理链完整）"
                );
            }
        }
    }

    // ===== R03-2（2026-11-27）：回合结束证据 =====

    /// Claude `SessionEnd` → `SessionEnded`（**会话终结，不是回合完成**）。
    /// 其余 hook 分支不动该字段（`Stop` 不改写证据——其 grace/Idle 映射只服务颜色）。
    #[test]
    fn turn_termination_claude_session_end_is_session_ended() {
        use crate::session::TurnTermination;
        let now = 10_000;

        // SessionEnd：状态维持 Finished（颜色语义不变），证据 = SessionEnded
        let mut s = hook_sess(SessionStatus::Processing);
        let mut grace = HashMap::new();
        let action =
            apply_hook_event_to_session(&mut s, &hook_ev("SessionEnd", now), &mut grace, now);
        assert_eq!(action, HookMarkAction::Clear);
        assert_eq!(
            s.status,
            SessionStatus::Finished,
            "前提：SessionEnd 仍映射 Finished（颜色语义不改）"
        );
        assert_eq!(
            s.turn_termination,
            TurnTermination::SessionEnded,
            "会话终结不等于回合完成 → SessionEnded（自动接力不得采信）"
        );

        // **R03-3（Blocker 2）**：`Stop` 是唯一的 Claude `Completed` 来源；
        // `PostToolUse` 属回合内事件 → 必须把证据清回 `Unknown`（旧证据不得跨回合沿用）
        for (name, expected) in [
            ("Stop", TurnTermination::Completed),
            ("PostToolUse", TurnTermination::Unknown),
        ] {
            let mut s = hook_sess(SessionStatus::Processing);
            let mut grace = HashMap::new();
            apply_hook_event_to_session(&mut s, &hook_ev(name, now), &mut grace, now);
            assert_eq!(
                s.turn_termination, expected,
                "{name}: Stop 宣告回合结束 → Completed；回合内事件 → Unknown"
            );
        }
    }

    /// **R03-3（Blocker 2）：Claude 完成证据只来自 hook `Stop`，且不得跨回合沿用。**
    ///
    /// 逐事件锁：`Stop`（grace 内/过期两态）→ `Completed`；`Interrupt` /
    /// `UserPromptSubmit` / `PreToolUse` / `SessionStart` → 一律清回 `Unknown`
    /// （旧回合证据不得为新一轮自动接力背书）；`SessionEnd` → `SessionEnded`。
    #[test]
    fn turn_termination_claude_stop_is_only_completed_source() {
        use crate::session::TurnTermination;
        let now = 10_000;

        // ① Stop：grace 期内（黄）与过期（绿）都是「回合确已结束」→ Completed。
        // **R03-5（测试严谨性 ④）**：两档都必须在生产读侧 30s TTL 内
        // （`now` 与 `now - 10`）——旧样本用 `now - 3_600`，生产路径读不到该事件。
        for stop_ts in [now, now - 10] {
            let mut s = hook_sess(SessionStatus::Processing);
            let mut grace = HashMap::new();
            apply_hook_event_to_session(&mut s, &hook_ev("Stop", stop_ts), &mut grace, now);
            assert_eq!(
                s.turn_termination,
                TurnTermination::Completed,
                "Stop(ts={stop_ts}) 是宿主宣告回合结束 → Completed"
            );
        }

        // ② 回合内/前事件：从「上一轮已完成」状态出发 → 必须清回 Unknown
        for name in [
            "Interrupt",
            "UserPromptSubmit",
            "PreToolUse",
            "SessionStart",
            "PostToolUse",
        ] {
            let mut s = hook_sess(SessionStatus::Processing);
            s.turn_termination = TurnTermination::Completed; // 上一轮 Stop 留下的证据
            let mut grace = HashMap::new();
            apply_hook_event_to_session(&mut s, &hook_ev(name, now), &mut grace, now);
            assert_eq!(
                s.turn_termination,
                TurnTermination::Unknown,
                "{name} 不得让上一轮的 Completed 跨回合沿用"
            );
        }
    }

    /// **R03-4（Blocker B）①：codex 的 `Stop` hook 不得覆盖解析器已判定的 `Aborted`。**
    ///
    /// codex 自己也注册 `Stop` hook（rollout 尾有 `turn_aborted` → `Aborted`）。旧实现
    /// 对所有工具无条件置 `Completed` → grace 后 `Idle + Completed` → 队列误派后继。
    #[test]
    fn r03r4_codex_stop_hook_does_not_override_aborted() {
        use crate::session::TurnTermination;
        let now = 10_000;
        for prior in [
            TurnTermination::Aborted,
            TurnTermination::Failed,
            TurnTermination::SessionEnded,
        ] {
            let mut s = hook_sess(SessionStatus::Processing);
            s.agent_type = AgentType::Codex;
            s.turn_termination = prior;
            let mut grace = HashMap::new();
            apply_hook_event_to_session(&mut s, &hook_ev("Stop", now), &mut grace, now);
            assert_eq!(
                s.turn_termination, prior,
                "codex 上 Stop 不得覆盖解析器证据（{prior:?} 必须原样保留）"
            );
        }
        // 防御层②：即使是 Claude（Stop 是它的完成来源），已判定的中止/失败也不得被
        // 提升成完成（任何工具同一纪律）。
        let mut s = hook_sess(SessionStatus::Processing);
        s.turn_termination = TurnTermination::Aborted;
        let mut grace = HashMap::new();
        apply_hook_event_to_session(&mut s, &hook_ev("Stop", now), &mut grace, now);
        assert_eq!(
            s.turn_termination,
            TurnTermination::Aborted,
            "任何工具上 Aborted 都不得被 Stop 覆盖为 Completed"
        );
    }

    /// **R03-4（Blocker B）②：Claude 的 `Stop` 仍是 `Completed` 的正例（防过度收紧）。**
    #[test]
    fn r03r4_claude_stop_hook_yields_completed() {
        use crate::session::TurnTermination;
        let now = 10_000;
        // 前置证据为 Unknown（解析器不给完成证据）→ Stop 提升为 Completed。
        // **R03-5（测试严谨性 ④）**：两档都必须在生产读侧 30s TTL 内（`now` /
        // `now - 10`，后者已过 CLI grace 默认 5s → 绿）——旧样本 `now - 3_600`
        // 在生产路径读不到。
        for (stop_ts, expect_status) in [
            (now, SessionStatus::Processing),
            (now - 10, SessionStatus::Idle),
        ] {
            let mut s = hook_sess(SessionStatus::Processing);
            assert_eq!(s.agent_type, AgentType::Claude, "hook_sess 默认 Claude");
            assert_eq!(s.turn_termination, TurnTermination::Unknown);
            let mut grace = HashMap::new();
            apply_hook_event_to_session(&mut s, &hook_ev("Stop", stop_ts), &mut grace, now);
            assert_eq!(
                s.turn_termination,
                TurnTermination::Completed,
                "Claude 的 Stop(ts={stop_ts}) 是唯一完成来源 → Completed"
            );
            assert_eq!(s.status, expect_status, "颜色语义不变：grace 内黄 / 过期绿");
        }
        // 其它工具的 Unknown 也**不**被 Stop 提升（只有 Claude 的 Stop 是完成声明）
        for tool in [
            AgentType::Codex,
            AgentType::Kimi,
            AgentType::OpenCode,
            AgentType::Dsh,
        ] {
            let mut s = hook_sess(SessionStatus::Processing);
            s.agent_type = tool.clone();
            s.turn_termination = TurnTermination::Unknown;
            let mut grace = HashMap::new();
            apply_hook_event_to_session(&mut s, &hook_ev("Stop", now), &mut grace, now);
            assert_eq!(
                s.turn_termination,
                TurnTermination::Unknown,
                "{tool:?} 的 Stop 不产生完成证据（保持 Unknown）"
            );
        }
    }

    /// 2026-12-09 跨层回归：解析器对「工具调用被用户中断」序列给出的 `Aborted`
    /// 必须穿过 adapter 的 hook 合并（Claude `Stop` 紧随其后）仍保持 Aborted——
    /// Stop 是回合边界的完成来源，但已判定的中止证据不得被洗白成 Completed。
    #[test]
    fn parsed_interrupted_tool_use_tail_survives_claude_stop_hook() {
        use crate::session::TurnTermination;

        let tmp = tempfile::tempdir().unwrap();
        let jsonl = tmp.path().join("session.jsonl");
        std::fs::write(
            &jsonl,
            concat!(
                r#"{"sessionId":"sess-int-tooluse-adapter","cwd":"/work/demo","timestamp":"2026-12-09T06:00:00Z","#,
                r#""type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_a","name":"Bash","input":{"command":"true"}}]}}"#,
                "\n",
                r#"{"sessionId":"sess-int-tooluse-adapter","cwd":"/work/demo","timestamp":"2026-12-09T06:00:01Z","#,
                r#""type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_a","is_error":true,"content":"The user doesn't want to proceed with this tool use."}]}}"#,
                "\n",
                r#"{"sessionId":"sess-int-tooluse-adapter","cwd":"/work/demo","timestamp":"2026-12-09T06:00:01Z","#,
                r#""type":"user","message":{"role":"user","content":"[Request interrupted by user for tool use]"}}"#,
                "\n",
                r#"{"sessionId":"sess-int-tooluse-adapter","cwd":"/work/demo","timestamp":"2026-12-09T06:00:02Z","#,
                r#""type":"system","subtype":"stop_hook_summary","hookCount":0,"hookInfos":[],"preventedContinuation":false}"#,
                "\n"
            ),
        )
        .unwrap();
        let proc = AgentProcess {
            pid: 4242,
            cpu_usage: 0.0,
            cwd: Some(std::path::PathBuf::from("/work/demo")),
            exe: None,
            form: ProcessForm::Cli,
        };
        let mut session =
            crate::monitor::claude_parser::parse_claude_jsonl_for_test(&jsonl, "/work/demo", &proc)
                .expect("应解析出会话");
        assert_eq!(
            session.turn_termination,
            TurnTermination::Aborted,
            "前置：解析器把工具中断序列判为 Aborted（本用例锁跨层保持）"
        );

        let now = 10_000;
        let mut grace = HashMap::new();
        apply_hook_event_to_session(&mut session, &hook_ev("Stop", now), &mut grace, now);
        assert_eq!(
            session.turn_termination,
            TurnTermination::Aborted,
            "Claude Stop 不得把已判定的工具中断洗成 Completed（后续会自动接力误派）"
        );
        let trailing = chrono::DateTime::parse_from_rfc3339(&session.last_activity_at)
            .unwrap()
            .timestamp()
            + 1;
        apply_hook_event_to_session(
            &mut session,
            &hook_ev("PostToolUseFailure", trailing),
            &mut grace,
            trailing,
        );
        assert_eq!(session.turn_termination, TurnTermination::Aborted);
        assert_eq!(session.status, SessionStatus::Idle);
    }

    /// F3① 反向锁补：Stop 的 grace 语义单独锁（保留记录=供过期判定，非清理缺陷）
    #[test]
    fn stop_keeps_grace_record_for_expiry_judgement() {
        let now = 10_000;
        let mut s = hook_sess(SessionStatus::Processing);
        let mut grace = HashMap::new();
        let action = apply_hook_event_to_session(&mut s, &hook_ev("Stop", now), &mut grace, now);
        assert_eq!(action, HookMarkAction::Clear);
        assert!(
            grace.contains_key(&s.pid),
            "Stop 必须保留 grace（下轮按 (stop_ts, grace_secs) 判过期 → Idle）"
        );
    }

    /// F2 回归锁：消失清理窗口单位（秒 vs 毫秒）——修复前 `now_ms - ts_secs`
    /// 让 60s 窗变 0.06s。
    #[test]
    fn absence_clear_window_is_sixty_seconds_in_ms() {
        let ts_secs: i64 = 1_000_000; // 标记写入时刻（秒）
        let now_ms = ts_secs * 1000;
        // 会话在场（不论多老）→ 不清
        assert!(!approval_mark_should_clear(
            false,
            now_ms + 10_000_000,
            ts_secs
        ));
        // 缺席但未超窗（59.9s）→ 不清
        assert!(!approval_mark_should_clear(true, now_ms + 59_900, ts_secs));
        // 缺席且刚超窗（60.1s）→ 清
        assert!(approval_mark_should_clear(true, now_ms + 60_100, ts_secs));
        // 单位错配哨兵：若把 ts 当毫秒直接减（旧实现），1 秒龄标记会被判超窗
        assert!(
            !approval_mark_should_clear(true, now_ms + 1_000, ts_secs),
            "1 秒龄标记绝不能被清——旧实现（now_ms - ts 混单位）在此必红"
        );
    }

    /// F3② 叠加层集成链（DAO 内存库 → 动作 → 叠加层，零接触真实 ~/.tuvis）：
    /// 审批进入事件写标记后强制 Waiting（覆盖文件推导的 Processing）；
    /// 清除事件（kimi PermissionResult，F1 修复点）删标记后回落文件推导状态。
    #[test]
    fn wait_mark_overlay_forces_waiting_then_falls_back_on_clear_event() {
        use crate::database::dao::approval_wait;
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        let now = 20_000;
        let mut grace = HashMap::new();
        // 文件推导态：审批等待期 CLI 会话文件判 Processing（issue #74 根因①）
        let mut s = hook_sess(SessionStatus::Processing);
        let tool = s.agent_type.tool_id().to_string();

        // ① 进入事件 → Entry → 写标记
        let action = apply_hook_event_to_session(
            &mut s,
            &hook_ev("PermissionRequest", now),
            &mut grace,
            now,
        );
        assert_eq!(action, HookMarkAction::Entry);
        if action == HookMarkAction::Entry {
            approval_wait::mark(&conn, &tool, &s.id, now, "等待审批");
        }
        let marks: HashMap<(String, String), i64> = approval_wait::list_all(&conn)
            .into_iter()
            .map(|(t, sid, ts)| ((t, sid), ts))
            .collect();
        let sid = s.id.clone();
        apply_wait_mark_overlay(&mut s, marks.contains_key(&(tool.clone(), sid.clone())));
        assert_eq!(s.status, SessionStatus::Waiting, "有标记必须强制 Waiting");

        // ② 清除事件（kimi PermissionResult）→ Clear → 删标记 → 叠加层不介入
        let action = apply_hook_event_to_session(
            &mut s,
            &hook_ev("PermissionResult", now + 1),
            &mut grace,
            now + 1,
        );
        assert_eq!(action, HookMarkAction::Clear, "kimi 审批完成必须产 Clear");
        approval_wait::clear(&conn, &tool, &s.id);
        // 回落：叠加层不再强制；重新按文件推导装配（模拟下一轮扫描判 Processing）
        let mut next = hook_sess(SessionStatus::Processing);
        next.id = s.id.clone();
        let marks: HashMap<(String, String), i64> = approval_wait::list_all(&conn)
            .into_iter()
            .map(|(t, sid, ts)| ((t, sid), ts))
            .collect();
        let next_sid = next.id.clone();
        apply_wait_mark_overlay(&mut next, marks.contains_key(&(tool.clone(), next_sid)));
        assert_eq!(
            next.status,
            SessionStatus::Processing,
            "清除后必须回落文件推导（不再假红）"
        );
        assert!(approval_wait::list_all(&conn).is_empty(), "标记已删");
    }

    #[test]
    fn unrelated_event_no_mark_action() {
        let mut s = hook_sess(SessionStatus::Idle);
        let mut grace = HashMap::new();
        let action =
            apply_hook_event_to_session(&mut s, &hook_ev("PreToolUse", 10_000), &mut grace, 10_000);
        assert_eq!(action, HookMarkAction::None);
        assert!(matches!(s.status, SessionStatus::Processing));
    }

    // ==== T8 问答分支：PreToolUse ∧ AskUserQuestion ====

    /// T8② 问题进入事件：PreToolUse+AskUserQuestion → QuestionEntry（**不是**审批
    /// Entry——两类标记严格隔离）+ 强制 Waiting（覆盖文件推导的 Processing——探测
    /// 档案定案：问题 UI 期间 pending tool_use 不落盘，文件推导判不出等待）
    #[test]
    fn askuserquestion_pretooluse_is_question_entry_and_waiting() {
        let mut s = hook_sess(SessionStatus::Processing);
        let mut grace = HashMap::new();
        let payload = r#"{"questions":[{"header":"Next step","multiSelect":false,"options":[{"label":"Tool demo","description":"d"}],"question":"q"}]}"#;
        let action = apply_hook_event_to_session(
            &mut s,
            &hook_ev_tool("PreToolUse", "AskUserQuestion", Some(payload), 10_000),
            &mut grace,
            10_000,
        );
        assert_eq!(action, HookMarkAction::QuestionEntry, "问题事件≠审批 Entry");
        assert_eq!(s.status, SessionStatus::Waiting, "问题等待强制 Waiting");
        // 载荷提取随行（写标记时落库）
        assert_eq!(
            event_payload(Some(&hook_ev_tool(
                "PreToolUse",
                "AskUserQuestion",
                Some(payload),
                1
            ))),
            Some(payload)
        );
    }

    /// T8② 回归：同为 PreToolUse 但 tool_name 非 AskUserQuestion（普通 Bash 调用）
    /// → 走通用映射（None 动作 + Processing），问答分支不误捕
    #[test]
    fn pretooluse_other_tool_stays_generic_processing() {
        let mut s = hook_sess(SessionStatus::Idle);
        let mut grace = HashMap::new();
        let action = apply_hook_event_to_session(
            &mut s,
            &hook_ev_tool("PreToolUse", "Bash", Some(r#"{"command":"ls"}"#), 10_000),
            &mut grace,
            10_000,
        );
        assert_eq!(action, HookMarkAction::None);
        assert_eq!(s.status, SessionStatus::Processing);
    }

    // ==== 批次丙 T1 幽灵审批标记修复：问答进入判据（tool_name 锚点） ====

    /// 判据纯函数：AskUserQuestion 的**三个进入事件**（PreToolUse / PermissionRequest
    /// / 承接了工具名的 Notification）判问答；答完信号 PostToolUse(AUQ) **不在此列**
    /// ——它必须穿透到清除族（否则答完标记永不清除）
    #[test]
    fn question_entry_event_predicate_covers_all_three_entry_events() {
        for ev in ["PreToolUse", "preToolUse", "PermissionRequest"] {
            assert!(
                is_question_entry_event(&hook_ev_tool(
                    ev,
                    "AskUserQuestion",
                    Some(r#"{"questions":[]}"#),
                    1
                )),
                "{ev} ∧ AUQ 必须判问答"
            );
        }
        // Notification 承接了 tool_name=AUQ（helper 承接窗的产物）→ 同样判问答
        assert!(is_question_entry_event(&hook_ev_tool(
            "Notification",
            "AskUserQuestion",
            None,
            1
        )));
        // 答完信号：PostToolUse(AUQ) 不在进入事件集（必须走清除族）
        assert!(
            !is_question_entry_event(&hook_ev_tool("PostToolUse", "AskUserQuestion", None, 1)),
            "PostToolUse(AUQ) 是答完信号，必须穿透到 Clear 族"
        );
        // 其他工具恒不判问答
        for tool in ["Bash", "Write", "shell", ""] {
            assert!(!is_question_entry_event(&hook_ev_tool(
                "PreToolUse",
                tool,
                None,
                1
            )));
            assert!(!is_question_entry_event(&hook_ev("Notification", 1)));
        }
    }

    /// T1 (a) 误标不写：**PermissionRequest(AUQ)** → QuestionEntry（**不是**审批
    /// Entry）+ 强制 Waiting。这是图2/图3 根因的直接回归锁——实机取证显示 AUQ 待答
    /// 会同时投递 PermissionRequest(AUQ)（带工具名载荷）与
    /// Notification(permission_prompt)（不带工具名、message 与真实审批逐字相同）；
    /// 修复前 PermissionRequest 走 `"PermissionRequest" | "Notification"` → Entry →
    /// 误写审批标记
    #[test]
    fn permission_request_askuserquestion_is_question_entry_not_approval() {
        let payload = r#"{"questions":[{"question":"Which fruit do you prefer?","header":"Fruit","options":[{"label":"Apple","description":"d"}],"multiSelect":false}]}"#;
        let mut s = hook_sess(SessionStatus::Processing);
        let mut grace = HashMap::new();
        let ev = hook_ev_tool(
            "PermissionRequest",
            "AskUserQuestion",
            Some(payload),
            10_000,
        );
        let action = apply_hook_event_to_session(&mut s, &ev, &mut grace, 10_000);
        assert_eq!(
            action,
            HookMarkAction::QuestionEntry,
            "AUQ 的 PermissionRequest 必须按问答处理（误标不写的判据面）"
        );
        assert_eq!(s.status, SessionStatus::Waiting, "问答等待强制 Waiting");
        // 载荷随行：实机取证确认 PermissionRequest 携带完整 tool_input.questions
        // → 问答卡走通道 A（标记载荷），不必等通道 B
        assert_eq!(event_payload(Some(&ev)), Some(payload));
    }

    /// T1：承接产物（Notification 带 tool_name=AUQ，helper 承接窗的形态）→
    /// QuestionEntry。这是「Notification 那一跳」的回归锁：claude 对 AUQ 待答发
    /// 的 Notification 本身不带 tool_name，helper 承接窗把未决的 AUQ 进入信号带过来
    /// （见 hook_listener::with_carried_question_fields）
    #[test]
    fn carried_notification_with_question_tool_name_is_question_entry() {
        let mut s = hook_sess(SessionStatus::Processing);
        let mut grace = HashMap::new();
        let action = apply_hook_event_to_session(
            &mut s,
            &hook_ev_tool("Notification", "AskUserQuestion", None, 10_000),
            &mut grace,
            10_000,
        );
        assert_eq!(action, HookMarkAction::QuestionEntry);
        assert_eq!(s.status, SessionStatus::Waiting);
    }

    /// T1 (c) 正常审批不受影响（不误伤三分）：真实审批的
    /// PermissionRequest(Bash) / Notification(permission_prompt，message 与 AUQ
    /// 待答**逐字相同**的实测原文) / 无 tool_name 的 Notification → 照常审批 Entry
    #[test]
    fn generic_approval_events_stay_approval_entry() {
        let mut grace = HashMap::new();
        // ① 真实审批 PermissionRequest（Write，实机取证原文形态）
        let mut s = hook_sess(SessionStatus::Processing);
        let action = apply_hook_event_to_session(
            &mut s,
            &hook_ev_tool(
                "PermissionRequest",
                "Write",
                Some(r#"{"file_path":"C:\\x.txt","content":"hello"}"#),
                10_000,
            ),
            &mut grace,
            10_000,
        );
        assert_eq!(action, HookMarkAction::Entry, "真实审批照常写审批标记");
        assert_eq!(s.status, SessionStatus::Waiting);

        // ② 真实审批的 Notification——message 与 AUQ 待答实测**逐字相同**
        // （`Claude needs your permission`），且不带 tool_name → 必须仍是审批
        let mut s2 = hook_sess(SessionStatus::Processing);
        let action = apply_hook_event_to_session(
            &mut s2,
            &hook_ev_msg("Notification", Some("Claude needs your permission"), 10_000),
            &mut grace,
            10_000,
        );
        assert_eq!(
            action,
            HookMarkAction::Entry,
            "message 不具判别力（实测逐字相同）——不带 tool_name 的通知必须走审批"
        );

        // ③ 无 message / 无 tool_name（旧 helper / bash 兜底 / 其他工具形态）→ 审批
        let mut s3 = hook_sess(SessionStatus::Processing);
        let action = apply_hook_event_to_session(
            &mut s3,
            &hook_ev_msg("Notification", None, 10_000),
            &mut grace,
            10_000,
        );
        assert_eq!(action, HookMarkAction::Entry);

        // ④ codex PermissionRequest（tool_name="shell"）→ 照常审批
        let mut s4 = hook_sess(SessionStatus::Processing);
        let action = apply_hook_event_to_session(
            &mut s4,
            &hook_ev_tool("PermissionRequest", "shell", None, 10_000),
            &mut grace,
            10_000,
        );
        assert_eq!(action, HookMarkAction::Entry);
    }

    /// T1 (b) 双保险：审批标记已播种（先误标）→ 问答事件生效时审批标记被清、
    /// 问答标记在场（互斥裁决）。DAO 内存库直测，零接触真实 ~/.tuvis
    #[test]
    fn question_entry_clears_preexisting_approval_mark() {
        use crate::database::dao::{approval_wait, question_wait};
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        let now = 20_000;
        let mut grace = HashMap::new();

        // ① 先误标（幽灵审批标记的历史形态）：审批标记 + 内存镜像同时在座
        let mut s = hook_sess(SessionStatus::Processing);
        let tool = s.agent_type.tool_id().to_string();
        approval_wait::mark(&conn, &tool, &s.id, now, "等待审批");
        assert!(approval_wait::has(&conn, &tool, &s.id));
        let mut wait_marks: HashMap<(String, String), i64> =
            HashMap::from([((tool.clone(), s.id.clone()), now)]);
        let mut q_marks: HashMap<(String, String), i64> = HashMap::new();

        // ② 问答事件到达（PreToolUse∧AUQ、PermissionRequest∧AUQ、承接了工具名的
        // Notification 三路径各验一次）
        for ev in [
            hook_ev_tool(
                "PreToolUse",
                "AskUserQuestion",
                Some(r#"{"questions":[]}"#),
                now,
            ),
            hook_ev_tool(
                "PermissionRequest",
                "AskUserQuestion",
                Some(r#"{"questions":[]}"#),
                now,
            ),
            hook_ev_tool("Notification", "AskUserQuestion", None, now),
        ] {
            let action = apply_hook_event_to_session(&mut s, &ev, &mut grace, now);
            assert_eq!(action, HookMarkAction::QuestionEntry, "两路径都判问答");
            // 状态链主循环的 QuestionEntry 分支——**调用生产函数本体**（T1 复评
            // M2：不得复刻序列，否则删掉生产调用点测试仍绿）
            apply_question_entry_mark_with(
                &conn,
                &tool,
                &s.id,
                now,
                event_payload(Some(&ev)),
                false,
                &mut wait_marks,
                &mut q_marks,
            );

            // ③ 双保险断言：审批标记被清、问答标记在场、审批内存镜像同步移除
            assert!(
                !approval_wait::has(&conn, &tool, &s.id),
                "问答写入必须同步清除该会话审批标记（双保险互斥裁决）"
            );
            assert!(question_wait::has(&conn, &tool, &s.id), "问答标记在场");
            assert!(
                !wait_marks.contains_key(&(tool.clone(), s.id.clone())),
                "审批标记内存镜像同步移除（叠加层不假红）"
            );
            assert!(
                q_marks.contains_key(&(tool.clone(), s.id.clone())),
                "问答标记内存镜像在场（主循环守卫读它）"
            );
            // 叠加层只由问答标记驱动 → 仍强制 Waiting（问答卡挂载门）
            let mut probe = hook_sess(SessionStatus::Idle);
            probe.id = s.id.clone();
            let marked = question_wait::has(&conn, &tool, &s.id)
                || wait_marks.contains_key(&(tool.clone(), s.id.clone()));
            apply_wait_mark_overlay(&mut probe, marked);
            assert_eq!(probe.status, SessionStatus::Waiting);
        }
    }

    /// T1 (d) 隔离测试面回归：两类标记互斥后，端点侧的双向隔离判据仍成立——
    /// 问答在场 → 审批端点不可用；审批在场 → 问答端点不可用。判据与
    /// `remote/api.rs`（question_scan_sync 的 approval_marked 早退）及
    /// `remote/server.rs` 的审批端点（question 标记早退）同一谓词，此处以 DAO
    /// 点查复刻（零接触真实 ~/.tuvis）
    #[test]
    fn approval_and_question_marks_guard_isolation_both_ways() {
        use crate::database::dao::{approval_wait, question_wait};
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        let (tool, sid) = ("claude".to_string(), "s-iso".to_string());
        // 问答在场：审批端点判据 = approval 表命中 → false
        question_wait::mark(&conn, &tool, &sid, 1000, "等待回答", None);
        assert!(question_wait::has(&conn, &tool, &sid));
        assert!(
            !approval_wait::has(&conn, &tool, &sid),
            "问答在场 → 审批端点不可用（T8 隔离面）"
        );
        // 审批在场（问答已随双保险清掉）：问答端点判据 = approval 命中 → 早退
        question_wait::clear(&conn, &tool, &sid);
        approval_wait::mark(&conn, &tool, &sid, 2000, "等待审批");
        assert!(approval_wait::has(&conn, &tool, &sid));
        assert!(
            !question_wait::has(&conn, &tool, &sid),
            "审批在场 → 问答端点不可用（T8 隔离面）"
        );
    }

    /// T1 I1 守卫 (i)：问答标记在飞 + **无工具名** Notification → 不写审批标记
    ///（问答卡不被端点隔离压死，且不自愈依赖消除）。谓词 `is_plain_notification`
    /// 与主循环门控条件同源复刻（该门控在 get_all_sessions_inner 内、依赖全局状态，
    /// 无法直调——故此处锁谓词与门控表达式本身）
    #[test]
    fn plain_notification_while_question_inflight_is_ignored() {
        use crate::database::dao::{approval_wait, question_wait};
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        let now = 30_000;
        let mut s = hook_sess(SessionStatus::Processing);
        let tool = s.agent_type.tool_id().to_string();
        let mut wait_marks: HashMap<(String, String), i64> = HashMap::new();
        let mut q_marks: HashMap<(String, String), i64> = HashMap::new();

        // ① 问答进入（写问答标记 + 清审批标记）
        let qev = hook_ev_tool("PreToolUse", "AskUserQuestion", Some("{}"), now);
        assert_eq!(
            apply_hook_event_to_session(&mut s, &qev, &mut HashMap::new(), now),
            HookMarkAction::QuestionEntry
        );
        apply_question_entry_mark_with(
            &conn,
            &tool,
            &s.id,
            now,
            event_payload(Some(&qev)),
            false,
            &mut wait_marks,
            &mut q_marks,
        );
        assert!(q_marks.contains_key(&(tool.clone(), s.id.clone())));

        // ② 裸 Notification（无 tool_name）→ 谓词真；门控表达式 → 不写审批标记
        let notif = hook_ev("Notification", now + 7);
        assert!(
            is_plain_notification(&notif),
            "无工具名 Notification 必须被谓词识别（这是必须守的形态）"
        );
        let plain_notif_while_question =
            q_marks.contains_key(&(tool.clone(), s.id.clone())) && is_plain_notification(&notif);
        assert!(plain_notif_while_question, "门控命中：不得写审批标记");
        if !plain_notif_while_question {
            approval_wait::mark(&conn, &tool, &s.id, now + 7, "等待审批");
        }

        // ③ 断言：审批标记（DB + 内存）都不在场 → 问答端点隔离判据不早退
        assert!(
            !approval_wait::has(&conn, &tool, &s.id),
            "问答在飞时的裸 Notification 不得写审批标记（I1 守卫）"
        );
        assert!(!wait_marks.contains_key(&(tool.clone(), s.id.clone())));
        assert!(
            question_wait::has(&conn, &tool, &s.id),
            "问答标记仍在场 → 问答卡可用"
        );
    }

    /// T1 I1 守卫 (ii)：**无问答标记**时的无工具名 Notification → 照常写审批标记
    /// （回归锁：真实审批不被守卫误吞）
    #[test]
    fn plain_notification_without_question_still_marks_approval() {
        use crate::database::dao::approval_wait;
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        let now = 40_000;
        let mut s = hook_sess(SessionStatus::Processing);
        let tool = s.agent_type.tool_id().to_string();
        let mut wait_marks: HashMap<(String, String), i64> = HashMap::new();
        let q_marks: HashMap<(String, String), i64> = HashMap::new(); // 无问答在飞

        let notif = hook_ev("Notification", now);
        assert!(is_plain_notification(&notif));
        let action = apply_hook_event_to_session(&mut s, &notif, &mut HashMap::new(), now);
        assert_eq!(
            action,
            HookMarkAction::Entry,
            "裸 Notification 仍是审批进入"
        );
        let plain_notif_while_question =
            q_marks.contains_key(&(tool.clone(), s.id.clone())) && is_plain_notification(&notif);
        assert!(!plain_notif_while_question, "无问答在飞 → 门控不触发");
        approval_wait::mark(&conn, &tool, &s.id, now, "等待审批");
        wait_marks.insert((tool.clone(), s.id.clone()), now);
        assert!(
            approval_wait::has(&conn, &tool, &s.id),
            "真实审批照常写标记（守卫不误吞）"
        );
    }

    /// T1 I1 守卫 (iii)：守卫**收窄到无工具名形态**——问答在飞时，带工具名的真实
    /// 审批事件（PermissionRequest/Notification ∧ tool_name != AUQ）不受守卫影响，
    /// 照常 Entry（若被守卫吞掉，用户改主意点审批就会丢红卡）
    #[test]
    fn tool_bearing_approval_events_bypass_the_guard() {
        let now = 50_000;
        let mut s = hook_sess(SessionStatus::Processing);
        let tool = s.agent_type.tool_id().to_string();
        let q_marks: HashMap<(String, String), i64> =
            HashMap::from([((tool.clone(), s.id.clone()), now)]); // 问答在飞

        for ev in [
            hook_ev_tool("PermissionRequest", "Write", None, now),
            hook_ev_tool("Notification", "Bash", None, now),
        ] {
            let action = apply_hook_event_to_session(&mut s, &ev, &mut HashMap::new(), now);
            assert_eq!(action, HookMarkAction::Entry, "带工具名的审批仍判 Entry");
            assert!(
                !is_plain_notification(&ev),
                "带工具名 → 谓词假 → 守卫不介入（收窄正确）"
            );
            let plain_notif_while_question =
                q_marks.contains_key(&(tool.clone(), s.id.clone())) && is_plain_notification(&ev);
            assert!(
                !plain_notif_while_question,
                "带工具名的审批事件必须绕过守卫（否则红卡丢失）"
            );
        }
    }

    /// T8② 硬约束①集成链（DAO 内存库 → 动作 → 叠加层 → 清除族，零接触真实
    /// ~/.tuvis）：问题事件写**问题标记**（审批标记表必须保持为空）→ 两表叠加层都
    /// 强制 Waiting → 清除事件（PostToolUse）**同时清两类标记** → 回落文件推导。
    fn overlay_marks(
        approval: &[(String, String, i64)],
        question: &[(String, String, i64)],
    ) -> HashMap<(String, String), i64> {
        let mut m: HashMap<(String, String), i64> = approval
            .iter()
            .map(|(t, s, ts)| ((t.clone(), s.clone()), *ts))
            .collect();
        for (t, s, ts) in question {
            m.insert((t.clone(), s.clone()), *ts);
        }
        m
    }

    #[test]
    fn question_mark_waits_overlay_then_clear_family_clears_both() {
        use crate::database::dao::{approval_wait, question_wait};
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::database::schema::init(&conn).unwrap();
        let now = 20_000;
        let mut grace = HashMap::new();
        let mut s = hook_sess(SessionStatus::Processing);
        let tool = s.agent_type.tool_id().to_string();
        let payload = r#"{"questions":[]}"#;

        // ① 问题事件 → QuestionEntry → 写问题标记（payload 随行）；审批表为空
        let action = apply_hook_event_to_session(
            &mut s,
            &hook_ev_tool("PreToolUse", "AskUserQuestion", Some(payload), now),
            &mut grace,
            now,
        );
        assert_eq!(action, HookMarkAction::QuestionEntry);
        question_wait::mark(&conn, &tool, &s.id, now, "等待回答", Some(payload));
        assert!(
            approval_wait::list_all(&conn).is_empty(),
            "问题事件绝不得写审批标记（硬约束①写侧隔离）"
        );
        let mut s2 = hook_sess(SessionStatus::Processing);
        s2.id = s.id.clone();
        let marked = !question_wait::list_all(&conn).is_empty();
        apply_wait_mark_overlay(&mut s2, marked);
        assert_eq!(s2.status, SessionStatus::Waiting, "问题标记强制 Waiting");

        // ② 审批标记在场时叠加层同样强制（两类标记同享叠加语义）——单独验证：
        approval_wait::mark(&conn, &tool, "other-sess", now, "等待审批");
        assert_eq!(
            approval_wait::list_all(&conn).len(),
            1,
            "审批标记独立在场（分表）"
        );
        let both = overlay_marks(
            &approval_wait::list_all(&conn),
            &question_wait::list_all(&conn),
        );
        let mut s3 = hook_sess(SessionStatus::Idle);
        s3.id = "other-sess".into();
        apply_wait_mark_overlay(
            &mut s3,
            both.contains_key(&(tool.clone(), "other-sess".into())),
        );
        assert_eq!(s3.status, SessionStatus::Waiting, "审批标记叠加照旧");

        // ③ 清除事件（PostToolUse）→ Clear → **两类标记都清** → 回落文件推导。
        // 夹具保真（复评 Minor 2）：真实「答完」事件是 PostToolUse **且 tool_name=
        // AskUserQuestion**（claude 对被调工具照投 tool_name）——锁问答分支只拦
        // PreToolUse，带 tool_name 的 PostToolUse 必须穿透到 Clear 族
        let action = apply_hook_event_to_session(
            &mut s,
            &hook_ev_tool("PostToolUse", "AskUserQuestion", None, now + 1),
            &mut grace,
            now + 1,
        );
        assert_eq!(
            action,
            HookMarkAction::Clear,
            "带 tool_name 的 PostToolUse 照常走清除族"
        );
        approval_wait::clear(&conn, &tool, &s.id);
        question_wait::clear(&conn, &tool, &s.id);
        assert!(question_wait::list_all(&conn).is_empty(), "问题标记已清");
        let mut next = hook_sess(SessionStatus::Processing);
        next.id = s.id.clone();
        let both = overlay_marks(
            &approval_wait::list_all(&conn),
            &question_wait::list_all(&conn),
        );
        let next_id = next.id.clone();
        apply_wait_mark_overlay(&mut next, both.contains_key(&(tool.clone(), next_id)));
        assert_eq!(
            next.status,
            SessionStatus::Processing,
            "清除后回落文件推导（不再假红）"
        );
    }
}
/// 看板排序比较器：状态优先级 → 同状态组内未读卡排后（spec §5 前端「未读卡排后」）
/// → 最近活动倒序。Rust sort_by 稳定，键全等时保持原相对次序
fn session_sort_cmp(a: &Session, b: &Session) -> std::cmp::Ordering {
    let pa = status_sort_priority(&a.status);
    let pb = status_sort_priority(&b.status);
    pa.cmp(&pb)
        .then_with(|| a.unread.cmp(&b.unread)) // false(活跃) 在前、true(未读) 排后
        .then_with(|| b.last_activity_at.cmp(&a.last_activity_at))
}

/// P1-3 判定核心（可测）：Codex APP 绿态聚合卡是否应剔除。
/// was_green_prev=上一轮状态缓存已绿；pool_has_row=本轮未读池仍有该会话行。
/// 已绿 且 池无行 ⇒ 用户已读删行或池行过期 → 剔除（补齐「被已读信号清除」）；
/// 上一轮非绿/无缓存 → 首次转绿，保留（sync_unread 正常插行）
fn codex_green_card_should_drop(was_green_prev: bool, pool_has_row: bool) -> bool {
    was_green_prev && !pool_has_row
}

/// 「数据驱动持久绿卡」工具判定（P1-3 剔除与未读态标记的共同门）：
/// 绿卡由工具侧数据（Codex=rollout 文件 mtime / ZCode=数据库 time_updated）驱动、
/// 完成后仍在扫描窗口内持续出卡 → 需要「池行存在 ⇒ 未读态在板呈现、已读 ⇒ 剔除」
/// 的聚合卡语义。WorkBuddy 活跃卡由进程/心跳存活驱动（进程退出后由未读池接管渲染），
/// 不在此列——既有工具行为零变化
fn green_card_is_data_driven(agent_type: &AgentType) -> bool {
    // Dsh：出卡同样由扫描窗口驱动（24h 活动窗 + LIMIT，monitor::dsh），完成后
    // 窗口内持续出卡——与 Codex/ZCode 同一套「池行在⇒未读、已读⇒剔除」聚合卡
    // 语义（用户 2026-09-14 验收裁决：绿灯点击后消失，变黄/红才重新进入周期）
    matches!(
        agent_type,
        AgentType::Codex | AgentType::ZCode | AgentType::Dsh
    )
}

/// review F2：宿主 APP 已死 → App 形态活跃卡全部清除（孤儿 codebuddy 心跳未过期
/// 也不得出卡）；CLI 卡不依赖宿主；未读卡（unread=true）归池/宿主退出清池管线治理，
/// 本过滤器不碰。host_alive 经参数注入，复用 SHARED_SYSTEM 快照避免重复全量扫描
fn filter_host_dead_cards(sessions: &mut Vec<Session>, host_alive: &dyn Fn(&str) -> bool) {
    sessions.retain(|s| {
        !matches!(s.form, ProcessForm::App) || s.unread || host_alive(s.agent_type.tool_id())
    });
}

/// 未读池中「宿主确认死亡」的工具名单（issue #35-3）：
/// 快照不可用（None）或空进程表 = 状态未知 → 返回空名单，本轮不清池。
/// 进程枚举瞬态失败与宿主真死在空结果上不可区分，而 clear_tool 物理删除
/// 不可恢复；误清由下一轮重扫自然纠正，误清未读无法找回
fn dead_tools_from_pool(pool_tools: &[String], snapshot: Option<&sysinfo::System>) -> Vec<String> {
    let Some(system) = snapshot.filter(|s| !s.processes().is_empty()) else {
        return Vec::new();
    };
    pool_tools
        .iter()
        .filter(|t| !crate::monitor::host::tool_host_alive_in(system, t))
        .cloned()
        .collect()
}

/// 未读池动作（review F1：迁移触发语义，替代电平 upsert——
/// 电平 upsert 会让「跳转已读」删掉的行在下一轮复活，已读永远不生效）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UnreadPoolAction {
    /// 上一轮非绿 → 本轮绿（状态迁移）：插入/覆盖池行
    Insert,
    /// 持续绿色：仅刷新在场行展示字段（不重插已删行，转绿时间不滑动）
    RefreshDisplay,
    /// 非绿：池无动作（行删除由调用方无条件执行）
    None,
}

/// 判定未读池动作。prev_status 为状态缓存中的上一轮状态
/// （Debug 格式，与扫描末尾的统一更新一致）
fn unread_pool_action(prev_status: Option<&str>, idle: bool) -> UnreadPoolAction {
    if !idle {
        return UnreadPoolAction::None;
    }
    let was_idle = matches!(prev_status, Some("Idle") | Some("Finished"));
    if was_idle {
        UnreadPoolAction::RefreshDisplay
    } else {
        UnreadPoolAction::Insert
    }
}

/// issue #35-1 主修复路径（纯判定，可测）：Insert 边沿是否允许插行。
/// prev=None（缓存失忆：长间隙跨过缓存 TTL / 兔维斯 重启）且近期已读墓碑在场 =
/// 已读会话失忆后回板，不得复插已删未读行（复活主洞）；
/// prev 有值（非绿 → 绿）是真实的新回合状态迁移，墓碑不参与判定——
/// 已读后会话转黄再转绿的新回合通知不受污染
fn insert_allowed(prev_status: Option<&str>, was_read_recently: bool) -> bool {
    !(prev_status.is_none() && was_read_recently)
}

/// WorkBuddy 未读池行中，DB 已明确删除（`deleted_at > 0`）的 sessionId。
/// DB 打不开/查询失败 → 空集（宁可保留一行，也不把临时不可读误判为删除）。
fn deleted_workbuddy_unread_ids() -> HashSet<String> {
    let now_ms = chrono::Utc::now().timestamp_millis();
    let ids: Vec<String> = crate::database::dao::unread::list(now_ms)
        .into_iter()
        .filter(|r| r.tool_id == "workbuddy")
        .map(|r| r.session_id)
        .collect();
    if ids.is_empty() {
        return HashSet::new();
    }
    let Some(home) = dirs::home_dir() else {
        return HashSet::new();
    };
    crate::monitor::workbuddy_parser::deleted_workbuddy_session_ids(&home, &ids).unwrap_or_default()
}

/// DB-only completed WorkBuddy 卡的“已读后消失”判据：
/// 必须同时满足 pid=0（没有真实心跳/进程）、Idle/Finished、存在已读墓碑，
/// 且最后活动时间不晚于墓碑时间（没有新工作回合）。有新活动则保留。
fn is_db_only_completed_workbuddy(s: &Session) -> bool {
    s.agent_type == AgentType::WorkBuddy
        && s.pid == 0
        && matches!(s.status, SessionStatus::Idle | SessionStatus::Finished)
}

fn read_completed_card_should_drop(s: &Session, read_at: Option<i64>) -> bool {
    if !is_db_only_completed_workbuddy(s) {
        return false;
    }
    let Some(read_at) = read_at else {
        return false;
    };
    session_activity_ms(s).is_none_or(|activity| activity <= read_at)
}

/// 纯核：按注入的墓碑查询剔除“已读且无新工作”的 DB-only completed 卡（可测）。
fn retain_read_completed_cards(
    active: &mut Vec<Session>,
    read_at_of: &dyn Fn(&str) -> Option<i64>,
) {
    active.retain(|s| !read_completed_card_should_drop(s, read_at_of(&s.id)));
}

/// 生产入口：墓碑来自 unread DAO。
fn drop_read_completed_workbuddy_cards(active: &mut Vec<Session>) {
    retain_read_completed_cards(active, &|sid| {
        crate::database::dao::unread::read_tombstone_at("workbuddy", sid, None)
    });
}

/// 未读池合并前的删除过滤（纯函数，可测）：
/// 只丢弃 `deleted` 集合中命中的 WorkBuddy 行；其他工具同 id 不受影响。
fn filter_deleted_unread(
    pool: Vec<crate::database::dao::unread::UnreadSessionRecord>,
    deleted: &HashSet<String>,
) -> Vec<crate::database::dao::unread::UnreadSessionRecord> {
    pool.into_iter()
        .filter(|r| !(r.tool_id == "workbuddy" && deleted.contains(&r.session_id)))
        .collect()
}

/// W4 未读机制核心：把 DB 中的未读会话合并为 Session 卡，并维护未读池
/// - 会话当前非空闲（黄/红）→ 删未读行（活跃卡可见，防同会话双卡）
/// - 转绿（Idle/Finished）→ upsert 未读行（未在池中时）
/// - 宿主 APP 进程全部退出 → 清空该工具未读行与在板未读卡
/// - 过期（24h）→ 清理
/// - 数据驱动持久绿卡工具（Codex APP / ZCode，P1-3 通用化）：聚合卡即该会话的
///   「未读卡」形态——池有行时标记 unread=true（徽标/「未读卡排后」生效），
///   已读删行后由 每轮扫描 的前置过滤剔除，闭环「被已读信号清除」
fn sync_unread_sessions(active: &mut Vec<Session>, deleted_workbuddy: &HashSet<String>) {
    let now_ms = chrono::Utc::now().timestamp_millis();
    let pending = PendingRetryStore::global();

    // 0) 删除状态贯穿未读池：先物理删除已删会话的池行，再做本轮合并。
    //    deleted_workbuddy 为空（DB 不可读/无删除）时不动任何行。
    for sid in deleted_workbuddy {
        crate::database::dao::unread::delete("workbuddy", sid, None);
    }

    // 1) 活跃会话驱动未读池变更
    for s in active.iter_mut() {
        if !matches!(s.form, ProcessForm::App) {
            continue; // 仅 APP 类参与（spec W4 范围）
        }
        let tool = s.agent_type.tool_id().to_string();
        let idle = matches!(s.status, SessionStatus::Idle | SessionStatus::Finished);
        if idle {
            // review F1：迁移触发——状态缓存此刻存的是上一轮状态（回合末尾才统一更新），
            // 仅「上一轮非绿 → 本轮绿」才插入；持续绿色只刷新在场行展示字段，
            // 「跳转已读」删掉的行不再被电平 upsert 复活
            let prev = crate::database::find_status(&status_cache_key(s, &Default::default()));
            let record = crate::database::dao::unread::UnreadSessionRecord {
                tool_id: tool.clone(),
                session_id: s.id.clone(),
                dsh_instance_id: s.dsh_instance_id.clone(),
                project_name: s.project_name.clone(),
                title: s.title.clone(),
                last_message: s.last_message.clone(),
                turned_green_at_ms: now_ms,
                expires_at_ms: now_ms + 24 * 3600 * 1000,
            };
            match unread_pool_action(prev.as_deref(), true) {
                UnreadPoolAction::Insert => {
                    let read_at = crate::database::dao::unread::read_tombstone_at(
                        &tool,
                        &s.id,
                        s.dsh_instance_id.as_deref(),
                    );
                    let pending_since = unread_retry_pending_since_with_instance(
                        &tool,
                        &s.id,
                        s.dsh_instance_id.as_deref(),
                    );
                    let inserted = insert_first_green_unread(
                        &pending,
                        &tool,
                        &s.id,
                        &record,
                        prev.as_deref(),
                        read_at,
                        session_activity_ms(s),
                        pending_since,
                        now_ms,
                        &|r| crate::database::dao::unread::try_upsert(r),
                    );
                    if !inserted
                        && pending
                            .since_with_instance(&tool, &s.id, s.dsh_instance_id.as_deref())
                            .is_some()
                    {
                        log::warn!("unread: 首次转绿入池失败（{} {}），下轮重试", tool, s.id);
                    }
                }
                UnreadPoolAction::RefreshDisplay => {
                    // 只有显式“待重试”才读墓碑/补插；池无行但没有标记 = 已读/过期，不得复活。
                    let retried = retry_pending_unread(
                        &pending,
                        &tool,
                        &s.id,
                        &record,
                        &|sid| {
                            crate::database::dao::unread::read_tombstone_at(
                                &tool,
                                sid,
                                s.dsh_instance_id.as_deref(),
                            )
                        },
                        &|r| crate::database::dao::unread::try_upsert(r),
                        &|r| crate::database::dao::unread::refresh_display(r),
                    );
                    if !retried
                        && pending
                            .since_with_instance(&tool, &s.id, s.dsh_instance_id.as_deref())
                            .is_some()
                    {
                        log::warn!("unread: 转绿补插失败（{} {}），下轮重试", tool, s.id);
                    }
                }
                UnreadPoolAction::None => {}
            }
            // P1-3：数据驱动持久绿卡（Codex APP 聚合卡 / ZCode 数据库聚合卡）在场时，
            // 池行存在 ⇒ 未读态在板呈现。WorkBuddy 活跃卡不标（进程退出后由池接管
            // 渲染未读卡，spec §5 双形态语义）
            if green_card_is_data_driven(&s.agent_type) {
                s.unread = true;
            }
        } else {
            // 变黄/红：删未读（状态迁移，非重置机制）；新工作开始，清待重试标记
            clear_unread_retry_with_instance(&tool, &s.id, s.dsh_instance_id.as_deref(), true);
            crate::database::dao::unread::delete(&tool, &s.id, s.dsh_instance_id.as_deref());
        }
    }

    // 2) 宿主进程退出 → 清该工具全部未读（运行中被关 + 重启残留检查统一规则）
    //    issue #35-3/4：复用 Phase 1 的 SHARED_SYSTEM 快照（每轮已带 exe/cmd 全量刷新），
    //    不再对池中每个工具各起一次全量进程扫描；快照不可用/空 = 状态未知 → 本轮
    //    不清池（与活跃卡过滤的防御放行对称：进程枚举瞬态失败与宿主真死不可区分，
    //    物理清空不可恢复，宁可等下一轮确认）
    let unread_now = crate::database::dao::unread::list(now_ms);
    let pool_tools: Vec<String> = {
        let mut seen = HashSet::new();
        unread_now
            .iter()
            .filter(|r| seen.insert(r.tool_id.clone()))
            .map(|r| r.tool_id.clone())
            .collect()
    };
    let dead_tools = {
        let guard = lock_shared_system(&SHARED_SYSTEM);
        dead_tools_from_pool(&pool_tools, guard.as_ref())
    };
    for t in &dead_tools {
        crate::database::dao::unread::clear_tool(t);
    }

    // 3) 过期清理
    {
        let conn = crate::database::connection::DB.lock().unwrap();
        crate::database::dao::unread::cleanup_expired_unread(&conn, now_ms);
        // issue #35-1：已读墓碑超龄行随轮物理清理
        crate::database::dao::unread::cleanup_expired_read_tombstones_conn(&conn, now_ms);
    }

    // 4) 未读池合并为卡（纯映射见 build_unread_cards；追加在末尾，最终顺序由 session_sort_cmp 决定）
    //    已删会话的池行即使因清理失败残留，也不得合并成卡（P1：删除状态贯穿最终渲染）。
    let final_unread = filter_deleted_unread(
        crate::database::dao::unread::list(now_ms),
        deleted_workbuddy,
    );
    // P1：WorkBuddy 的 DB-only completed 卡（pid=0）若池里已有未读行，不能继续以
    // unread=false 的普通卡呈现（build_unread_cards 会因“已在 active”跳过池卡）。
    // 在合并前把它标成 unread，保证“未读记录存在 ⇒ 卡面呈现未读”。
    mark_active_unread_cards(active, &final_unread);
    let cards = build_unread_cards(&final_unread, active, &|id| {
        crate::database::dao::agent_tool::get_tool_enabled(id)
    });
    active.extend(cards);
}

/// P1：把「池里已有未读行」的 WorkBuddy DB-only completed 活跃卡标成 unread。
///
/// 只处理 `pid == 0`（无真实心跳、由 DB 兜底渲染的卡）且尾部为 Idle/Finished 的
/// WorkBuddy 卡；有心跳 pid 的卡仍由进程/状态路径决定，不能被未读池提前染色。
fn mark_active_unread_cards(
    active: &mut [Session],
    pool: &[crate::database::dao::unread::UnreadSessionRecord],
) {
    // 与 build_unread_cards 同一实例边界，避免同 SID 互相覆盖通知时间。
    let turned_green: HashMap<_, _> = pool
        .iter()
        .map(|r| {
            (
                (
                    r.tool_id.as_str(),
                    r.session_id.as_str(),
                    r.dsh_instance_id.as_deref().unwrap_or_default(),
                ),
                r.turned_green_at_ms,
            )
        })
        .collect();
    for s in active.iter_mut() {
        let Some(green_at) = turned_green.get(&(
            s.agent_type.tool_id(),
            s.id.as_str(),
            s.dsh_instance_id.as_deref().unwrap_or_default(),
        )) else {
            continue;
        };
        if is_db_only_completed_workbuddy(s) {
            s.unread = true;
        }
        if s.unread {
            // 业务活动时间保留给已读判断；通知新鲜度用独立转绿时间。
            // 覆盖 WorkBuddy DB-only 卡与 Codex/ZCode 数据驱动绿卡。
            s.unread_turned_green_at_ms = Some(*green_at);
        }
    }
}

/// 未读池 → 未读卡（纯函数，spec §8 可测试；启用判定经参数注入，测试不触库）：
/// - 跳过当前已在板的活跃会话（活跃卡由进程监控渲染，防同会话双卡）
/// - 未注册工具 id 的行丢弃（防御）
/// - 已停用工具的行丢弃（W5 纵深防御：即使其他路径让行残留池中，也不得复活为卡/通知）
/// - 卡字段：status=Idle / unread=true / pid=0（pid 失效，跳转走按工具兜底）/ form=App
fn build_unread_cards(
    pool: &[crate::database::dao::unread::UnreadSessionRecord],
    active: &[Session],
    tool_enabled: &dyn Fn(&str) -> bool,
) -> Vec<Session> {
    // I5 终审：合并键含实例段——A 活跃不得遮掉 B 的同 ID 未读卡
    let active_keys: HashSet<(String, String, String)> = active
        .iter()
        .map(|s| {
            (
                s.agent_type.tool_id().to_string(),
                s.id.clone(),
                s.dsh_instance_id.clone().unwrap_or_default(),
            )
        })
        .collect();
    let mut cards = Vec::new();
    for r in pool {
        if active_keys.contains(&(
            r.tool_id.clone(),
            r.session_id.clone(),
            r.dsh_instance_id.clone().unwrap_or_default(),
        )) {
            continue;
        }
        // W5 门禁：停用工具（彻底隐藏/通知静音）的池行不得合并为未读卡
        if !tool_enabled(&r.tool_id) {
            continue;
        }
        let Ok(agent_type) = serde_json::from_value::<AgentType>(serde_json::json!(r.tool_id))
        else {
            continue;
        };
        cards.push(Session {
            id: r.session_id.clone(),
            agent_type,
            project_name: r.project_name.clone(),
            project_path: String::new(),
            title: r.title.clone(),
            git_branch: None,
            github_url: None,
            status: SessionStatus::Idle,
            last_message: r.last_message.clone(),
            last_message_role: None,
            last_message_subagent_report: false,
            flap_from_subagent_activity: false,
            last_activity_at: chrono::DateTime::from_timestamp_millis(r.turned_green_at_ms)
                .map(|dt| dt.to_rfc3339())
                .unwrap_or_default(),
            pid: 0, // pid 失效场景：跳转走 activate_agent_app 的按工具兜底
            cpu_usage: 0.0,
            active_subagent_count: 0,
            form: ProcessForm::App,
            jump_supported: jump_supported_for(ProcessForm::App),
            unread: true,
            turn_termination: crate::session::TurnTermination::Unknown,
            unread_turned_green_at_ms: Some(r.turned_green_at_ms),
            dsh_instance_id: r.dsh_instance_id.clone(),
            dsh_subagent: None,
        });
    }
    cards
}

#[cfg(test)]
mod unread_pool_action_tests {
    use super::*;

    /// review F1：未读池动作必须是「迁移触发」而非「电平触发」——
    /// 仅上一轮非绿 → 本轮绿才插入；持续绿色只刷新展示字段（不重插已读删掉的行）
    #[test]
    fn unread_pool_action_is_edge_triggered() {
        use UnreadPoolAction::{Insert, RefreshDisplay};
        // 首次观测（无缓存）：转绿 → 插入
        assert_eq!(unread_pool_action(None, true), Insert);
        // 上一轮非绿（黄/红/未知）→ 本轮绿：状态迁移，插入
        assert_eq!(unread_pool_action(Some("Thinking"), true), Insert);
        assert_eq!(unread_pool_action(Some("Processing"), true), Insert);
        assert_eq!(unread_pool_action(Some("Waiting"), true), Insert);
        // 上一轮已绿 → 本轮仍绿：仅刷新展示字段
        assert_eq!(unread_pool_action(Some("Idle"), true), RefreshDisplay);
        assert_eq!(unread_pool_action(Some("Finished"), true), RefreshDisplay);
        // 非绿：池无动作（行删除由调用方无条件执行）
        assert_eq!(
            unread_pool_action(Some("Idle"), false),
            UnreadPoolAction::None
        );
        assert_eq!(unread_pool_action(None, false), UnreadPoolAction::None);
    }
}

#[cfg(test)]
mod dead_tools_from_pool_tests {
    use super::*;

    /// issue #35-3 回归锁：快照不可用/空进程表 = 状态未知 → 不产出死工具名单，
    /// 本轮不清池（进程枚举瞬态失败不得物理删除全部未读行）
    #[test]
    fn unknown_snapshot_clears_nothing() {
        assert!(dead_tools_from_pool(&["workbuddy".into()], None).is_empty());
        // System::new() = 空进程表：枚举失败/空结果与「宿主真死」不可区分
        let empty = sysinfo::System::new();
        assert!(
            dead_tools_from_pool(&["workbuddy".into(), "codex".into()], Some(&empty)).is_empty()
        );
    }
}

#[cfg(test)]
mod session_scan_contract_tests {
    use super::*;

    /// L1 零进程零解析契约的防回归测试：遍历**全部注册** adapter（与设置勾选无关），
    /// 断言空进程列表 → 空会话列表。未来新增工具若在零进程时仍做文件/DB 扫描，
    /// 此测试直接红（编排层守卫之外的第二道环；第三道环见 AGENTS.md 契约清单）
    #[test]
    fn all_adapters_yield_no_sessions_without_processes() {
        for (id, adapter) in all_adapters_with_ids() {
            assert!(
                adapter.find_sessions(&[]).is_empty(),
                "{} 违反 L1 零进程零解析契约：空进程列表必须返回空会话列表",
                id
            );
        }
    }
}

#[cfg(test)]
mod host_liveness_filter_tests {
    use super::*;

    fn fake(id: &str, form: ProcessForm, unread: bool) -> Session {
        fake_for(AgentType::WorkBuddy, id, form, unread)
    }

    fn fake_for(agent: AgentType, id: &str, form: ProcessForm, unread: bool) -> Session {
        Session {
            id: id.into(),
            agent_type: agent,
            project_name: "P".into(),
            project_path: String::new(),
            title: None,
            git_branch: None,
            github_url: None,
            status: SessionStatus::Idle,
            last_message: None,
            last_message_role: None,
            last_message_subagent_report: false,
            flap_from_subagent_activity: false,
            last_activity_at: String::new(),
            pid: 7,
            cpu_usage: 0.0,
            active_subagent_count: 0,
            form,
            jump_supported: true,
            unread,
            turn_termination: crate::session::TurnTermination::Unknown,
            unread_turned_green_at_ms: None,
            dsh_instance_id: None,
            dsh_subagent: None,
        }
    }

    /// review F2：宿主 APP 已死（孤儿 codebuddy 心跳仍新鲜）时，App 形态活跃卡
    /// 必须消失；CLI 卡不依赖宿主；未读卡由池管线（宿主退出清池）单独治理
    #[test]
    fn host_dead_removes_active_app_cards_only() {
        let mut sessions = vec![
            fake("wb-active", ProcessForm::App, false),
            fake("cli", ProcessForm::Cli, false),
            fake("unread-card", ProcessForm::App, true),
        ];
        filter_host_dead_cards(&mut sessions, &|_| false);
        assert!(
            !sessions.iter().any(|s| s.id == "wb-active"),
            "宿主死的活跃卡必须清掉"
        );
        assert!(
            sessions.iter().any(|s| s.id == "cli"),
            "CLI 卡不依赖宿主存活"
        );
        assert!(
            sessions.iter().any(|s| s.id == "unread-card"),
            "未读卡归池管线治理，此过滤器不碰"
        );
    }

    #[test]
    fn host_alive_keeps_everything() {
        let mut sessions = vec![
            fake("wb-active", ProcessForm::App, false),
            fake("cli", ProcessForm::Cli, false),
        ];
        filter_host_dead_cards(&mut sessions, &|_| true);
        assert_eq!(sessions.len(), 2);
    }

    /// C1 终审回归锁（管线级）：dsh 卡恒为 App 形态，宿主存活判定若未登记该工具
    /// （tool_host_alive_in 恒 false——dsh 曾因 host.rs 缺 dsh arm 整批丢卡），
    /// unread=false 的活跃卡每轮都被本过滤器丢弃、dead_tools_from_pool 亦误清池。
    /// 锁定：App 形态 dsh 活跃卡的存留必须由 host_alive("dsh") 驱动——
    /// 未来新工具若再犯同类「注册 adapter 却漏登记存活判定」，此处即红
    #[test]
    fn dsh_app_card_survives_iff_host_alive_reports_alive() {
        // host_alive("dsh")=true（宿主在位口径）→ 未读活跃卡保留
        let mut alive = vec![fake_for(
            AgentType::Dsh,
            "dsh-live",
            ProcessForm::App,
            false,
        )];
        filter_host_dead_cards(&mut alive, &|tool| tool == "dsh");
        assert_eq!(
            alive.len(),
            1,
            "宿主存活口径登记正确时 dsh 活跃卡不得被过滤"
        );

        // host_alive("dsh")=false（登记漏项时的错误口径）→ App 活跃卡必须丢弃
        //（本断言同时证明过滤器对该工具生效、测试具备区分度）
        let mut dead = vec![fake_for(
            AgentType::Dsh,
            "dsh-live",
            ProcessForm::App,
            false,
        )];
        filter_host_dead_cards(&mut dead, &|tool| tool != "dsh");
        assert!(dead.is_empty(), "宿主判死时 App 形态活跃卡必须被过滤");
    }
}

/// 统一维护每个工具的原生 skill 根目录，避免扫描、清理和启用各自硬编码路径
pub fn skill_dir_for_tool(tool_id: &str, home_dir: &std::path::Path) -> Option<std::path::PathBuf> {
    match tool_id {
        "claude" => Some(home_dir.join(".claude").join("skills")),
        // Codex CLI 有双路径：官方用户级 ~/.agents/skills（Agent Skills 开放标准，
        // 跨工具共享）+ 私有 ~/.codex/skills（spec F1/F2）。兔维斯 选私有路径作为激活
        // 目标，使 codex 的启停不影响共享目录的其他消费者（与 zcode「双读目录不作
        // 为激活目标」决策同源对齐，spec 2026-09-09 §4.1）
        "codex" => Some(home_dir.join(".codex").join("skills")),
        "opencode" => Some(home_dir.join(".config").join("opencode").join("skills")),
        "openclaw" => Some(home_dir.join(".openclaw").join("skills")),
        // Kimi Code 读取 $KIMI_CODE_HOME/skills（默认 <home_dir>/.kimi-code/skills），
        // 经 kimi_home_with 保持 KIMI_CODE_HOME 重定向与 adapter 同源，同时尊重注入的 home_dir
        "kimi" => Some(crate::monitor::kimi_parser::kimi_home_with(home_dir).join("skills")),
        // WorkBuddy 读取 ~/.workbuddy/skills（数据根目录 ~/.workbuddy）
        "workbuddy" => Some(home_dir.join(".workbuddy").join("skills")),
        // ZCode：官方文档声明的用户级 skill 目录 ~/.zcode/skills（Plan A，
        // 目录真实性不确定与备选方案见 IMPLEMENTATION_NOTES）
        "zcode" => Some(crate::monitor::zcode_parser::zcode_home_with(home_dir).join("skills")),
        // Dsh：真机实测 ~/.dsh/skills 存在且为 dsh 的 skill 目录（用户 2026-09-14
        // 裁决：资源页只读打开/跳转接入，管理写通道仍不在范围）
        "dsh" => Some(crate::monitor::dsh::dsh_home_with(home_dir).join("skills")),
        _ => None,
    }
}

/// 获取当前用户环境下工具的主 skill 目录
pub fn primary_skill_dir(tool_id: &str) -> Option<std::path::PathBuf> {
    skill_dir_for_tool(tool_id, &dirs::home_dir().unwrap_or_default())
}

/// 工具内建原生技能静态清单（per-tool 内建目录名表，用户裁决 2026-09-16）：
/// codex 的 `.system`（系统技能）与 `_shared`（共享资源）由 CLI 自管，
/// 兔维斯 不接管；其余工具暂无实证内建目录，先空表（发现后在此登记）
pub const BUILTIN_NATIVE_DIRS: &[(&str, &[&str])] = &[("codex", &[".system", "_shared"])];

/// 工具内建原生技能的自管重建标记文件名（codex 实证：内建目录带此标记，
/// 删除后 CLI 会自行重建）。任意工具的目录内命中该标记即判内建
pub const BUILTIN_NATIVE_MARKER: &str = ".codex-system-skills.marker";

/// 工具内建原生技能判定（三层识别的前两层，adapter 层数据驱动；登记线兜底
/// 在扫描层调用点做——需查 DB，见 `services::preset::snapshot`）：
/// a) 静态清单：目录名命中该工具的内建目录名表；
/// b) 标记文件：目录内存在 `.codex-system-skills.marker`（不限工具，命中即内建）。
/// 命中 = **定义上即常驻**（与「原生 MCP 段/自装插件不碰」同类）：识别即保护，
/// 无需用户标记——不进快照、不被暂存、不可启停、不可卸载
pub fn is_builtin_native_skill(tool_id: &str, dir_name: &str, dir_path: &std::path::Path) -> bool {
    BUILTIN_NATIVE_DIRS
        .iter()
        .any(|(tool, names)| *tool == tool_id && names.contains(&dir_name))
        || dir_path.join(BUILTIN_NATIVE_MARKER).exists()
}

#[cfg(test)]
mod builtin_native_tests {
    use super::*;

    /// 静态清单命中：codex 的 .system / _shared 判内建（marker 缺席也命中）
    #[test]
    fn codex_builtin_dirs_hit_static_table() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(is_builtin_native_skill("codex", ".system", tmp.path()));
        assert!(is_builtin_native_skill("codex", "_shared", tmp.path()));
    }

    /// 其余工具空表不误伤：同名目录在无表工具下不因名字判内建
    #[test]
    fn tools_without_table_do_not_match_by_name() {
        let tmp = tempfile::tempdir().unwrap();
        for tool in [
            "claude",
            "zcode",
            "dsh",
            "kimi",
            "openclaw",
            "workbuddy",
            "opencode",
        ] {
            assert!(
                !is_builtin_native_skill(tool, ".system", tmp.path()),
                "{} 空表不得误判 .system",
                tool
            );
        }
    }

    /// 标记文件命中：任意工具的目录内存在 `.codex-system-skills.marker` 即内建
    #[test]
    fn marker_file_hits_for_any_tool() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join(BUILTIN_NATIVE_MARKER), "").unwrap();
        assert!(is_builtin_native_skill("claude", "v2m2-marked", tmp.path()));
        assert!(is_builtin_native_skill("codex", "v2m2-marked", tmp.path()));
    }

    /// 无表名 + 无标记 → 非内建（普通用户技能照常参与暂存/启停）
    #[test]
    fn plain_dir_without_table_name_or_marker_is_not_builtin() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(!is_builtin_native_skill("codex", "v2m2-plain", tmp.path()));
        assert!(!is_builtin_native_skill("claude", "v2m2-plain", tmp.path()));
    }
}

#[cfg(test)]
mod skill_dir_tests {
    use super::*;

    /// dsh 的 skill 目录必须挂在 **dsh 数据根**下（`skill_dir_for_tool` 注册表与
    /// adapter 走同一路径单源）。
    ///
    /// **不把 `<注入 home>/.dsh/skills` 写死**（存量基线红的根因）：
    /// `monitor::dsh::dsh_home_with` 按 M0 F14 口径**优先消费 `$DSH_HOME`**，而 DSH
    /// harness 本体就会设该变量——写死断言会随宿主环境变红（本机实测
    /// `$DSH_HOME=/Users/jarvis/.dsh` ⇒ 实得 `/Users/jarvis/.dsh/skills`，
    /// 期望 `/home/test/.dsh/skills`）。
    ///
    /// 这里改断**单源契约**：注册表结果 == `dsh_home_with(注入 home)/skills`——
    /// 两种宿主环境下都成立，且不比原断言弱（原断言只是「`$DSH_HOME` 缺席」这一分支
    /// 的特例，该分支在下方显式钉住）。刻意**不改成「跳过」**：契约本身在本平台
    /// 完全可断言，跳过会丢掉真实的回归覆盖。
    #[test]
    fn dsh_skill_dir_follows_dsh_data_root() {
        let home = std::path::Path::new("/home/test");
        let dir = skill_dir_for_tool("dsh", home).expect("dsh 应有 skill 目录");
        assert_eq!(dir, crate::monitor::dsh::dsh_home_with(home).join("skills"));
        // 无环境覆盖 → 回落注入 home（显式钉住回落分支，不靠宿主环境碰运气）
        if std::env::var("DSH_HOME")
            .map(|v| v.trim().is_empty())
            .unwrap_or(true)
        {
            assert_eq!(dir, home.join(".dsh").join("skills"));
        }
    }

    #[test]
    fn codex_skill_dir_uses_real_cli_directory() {
        let dir = skill_dir_for_tool("codex", std::path::Path::new("/home/test"))
            .expect("codex skill dir must be registered");
        assert_eq!(dir, std::path::Path::new("/home/test/.codex/skills"));
    }

    #[test]
    fn zcode_skill_dir_uses_official_user_level_directory() {
        // Plan A：官方文档声明的 ~/.zcode/skills（是否被真实读取未经实测，
        // 不确定性与备选方案见 IMPLEMENTATION_NOTES）；不采用跨工具共享目录
        // ~/.agents/skills（其他工具同读，与每工具独立激活模型冲突）
        let dir = skill_dir_for_tool("zcode", std::path::Path::new("/home/test"))
            .expect("zcode skill dir must be registered");
        assert_eq!(dir, std::path::Path::new("/home/test/.zcode/skills"));
    }

    #[test]
    fn unknown_tool_has_no_skill_dir() {
        assert_eq!(
            skill_dir_for_tool("unknown", std::path::Path::new("/home/test")),
            None
        );
    }
}

#[cfg(test)]
mod green_card_gate_tests {
    use super::green_card_is_data_driven;
    use crate::session::model::AgentType;

    /// P1-3 门的通用化（ZCode 接入轮）：数据驱动持久绿卡工具 = Codex（rollout 文件
    /// mtime 驱动）+ ZCode（数据库 time_updated 驱动）——绿卡完成后仍在扫描窗口内
    /// 持续出卡，需要「池行存在 ⇒ 未读态在板、已读删行 ⇒ 剔除」的聚合卡语义。
    /// WorkBuddy（进程/心跳驱动，进程退出后由池接管渲染）与 CLI 工具行为零变化
    #[test]
    fn data_driven_persistent_green_card_tools() {
        assert!(green_card_is_data_driven(&AgentType::Codex));
        assert!(green_card_is_data_driven(&AgentType::ZCode));
        assert!(green_card_is_data_driven(&AgentType::Dsh));
        // 既有工具零回归：WorkBuddy 与全部 CLI 工具不在门内
        assert!(!green_card_is_data_driven(&AgentType::WorkBuddy));
        assert!(!green_card_is_data_driven(&AgentType::Claude));
        assert!(!green_card_is_data_driven(&AgentType::OpenCode));
        assert!(!green_card_is_data_driven(&AgentType::OpenClaw));
        assert!(!green_card_is_data_driven(&AgentType::Kimi));
    }

    /// 未读池 tool_id ↔ AgentType 往返（build_unread_cards 的 serde 反解依赖
    /// rename_all=lowercase：Debug 形态转小写必须能被 serde 反解回同一变体）
    #[test]
    fn zcode_tool_id_serde_roundtrip() {
        let tool = format!("{:?}", AgentType::ZCode).to_lowercase();
        assert_eq!(tool, "zcode");
        let back: AgentType = serde_json::from_value(serde_json::json!(tool)).unwrap();
        assert_eq!(back, AgentType::ZCode);
    }
}

#[cfg(test)]
mod dedup_tests {
    use super::dedup_sessions;
    use crate::session::model::{AgentType, ProcessForm, Session, SessionStatus};

    fn fake(id: &str, pid: u32) -> Session {
        Session {
            id: id.to_string(),
            agent_type: AgentType::OpenCode,
            project_name: "p".into(),
            project_path: "p".into(),
            title: None,
            git_branch: None,
            github_url: None,
            status: SessionStatus::Idle,
            last_message: None,
            last_message_role: None,
            last_message_subagent_report: false,
            flap_from_subagent_activity: false,
            last_activity_at: String::new(),
            pid,
            cpu_usage: 0.0,
            active_subagent_count: 0,
            form: ProcessForm::Cli,
            jump_supported: true,
            unread: false,
            turn_termination: crate::session::TurnTermination::Unknown,
            unread_turned_green_at_ms: None,
            dsh_instance_id: None,
            dsh_subagent: None,
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn r3_scan_window_identity_f1_last_candidate_lost() {
        use super::{collect_window_rows, scan_bus, AgentProcess};
        use crate::monitor::opencode_observation::{
            ObservationView, ResolvedObservation, WindowObservation,
        };
        let _lock = scan_bus::test_guard();
        scan_bus::reset_for_test();
        let previous = scan_bus::publish_window_fixture(&[(11, "a", "ses_X")]);
        let retained = || {
            let mut view = ObservationView::default();
            view.disconnected.insert(
                11,
                WindowObservation {
                    pid: 11,
                    boot_id: "a".into(),
                    started_at_ms: 1000,
                    observed_at_ms: 2000,
                    process_creation: Some(previous.window_creations[&11]),
                    route: ResolvedObservation::Retained {
                        session_id: "ses_X".into(),
                        directory: None,
                    },
                },
            );
            view
        };
        let other = AgentProcess {
            pid: 22,
            cpu_usage: 0.,
            cwd: None,
            exe: None,
            form: ProcessForm::Cli,
        };
        let (_, multi) =
            collect_window_rows(&[other], &Default::default(), retained, Some(&previous));
        assert_eq!(multi.disconnected.len(), 1);
        let (rows, single) =
            collect_window_rows(&[], &Default::default(), retained, Some(&previous));
        assert!(rows.is_empty() && single.active.is_empty());
        assert_eq!(single.disconnected.len(), 1);
        assert_eq!(
            single.disconnected[0].0.identity,
            multi.disconnected[0].0.identity
        );
        let mut prior = (*previous).clone();
        prior.opencode_windows = single;
        prior.data.sessions.clear();
        let (_, again) = collect_window_rows(&[], &Default::default(), retained, Some(&prior));
        assert_eq!(again.disconnected.len(), 1);
        let (_, retired) = collect_window_rows(
            &[],
            &Default::default(),
            ObservationView::default,
            Some(&prior),
        );
        assert!(retired.active.is_empty() && retired.disconnected.is_empty());
        let (_, empty) = collect_window_rows(
            &[],
            &Default::default(),
            || panic!("无候选且无原窗，不采集"),
            None,
        );
        assert!(empty.disconnected.is_empty());
        scan_bus::reset_for_test();
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn r3_scan_window_identity_f1_unknown_dismiss_reappears_on_confirmed_idle() {
        use super::{retain_visible_sessions, scan_bus};
        let _lock = scan_bus::test_guard();
        scan_bus::reset_for_test();
        let frame = scan_bus::publish_window_fixture(&[(11, "a", "ses_X")]);
        let mut windows = frame.opencode_windows.clone();
        let target = &windows.active[0].identity;
        let hide = |status| {
            super::opencode::dismissal_scope(
                "ses_X",
                Some(target),
                status,
                &windows,
                &frame.data.sessions,
            )
        };
        assert_eq!(hide("idle"), None, "陈旧空闲状态不能写入未知态的暂离键");
        let scope = hide("unknown").unwrap();
        let dismissals = std::collections::HashSet::from([(
            "opencode".to_string(),
            scope,
            "unknown".to_string(),
        )]);
        let mut rows = frame.data.sessions.clone();
        retain_visible_sessions(&mut rows, &windows, &dismissals);
        assert!(rows.is_empty(), "未知态必须按 unknown 暂离");
        windows.active[0].runtime_state_known = true;
        let mut confirmed = frame.data.sessions.clone();
        retain_visible_sessions(&mut confirmed, &windows, &dismissals);
        assert_eq!(confirmed.len(), 1);
        assert_eq!(confirmed[0].status, SessionStatus::Idle);
        scan_bus::reset_for_test();
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn r3_board_snapshot_mobile_snapshot_dismissal_then_cold_prefetch() {
        use super::{retain_visible_sessions, scan_bus};
        let _serial = crate::services::opencode_native::windows_projection_test_serial_for_tests();
        let _guard = scan_bus::test_guard();
        scan_bus::reset_for_test();
        let input = [(41, "a", "ses_X"), (42, "b", "ses_X")];
        let frame = scan_bus::publish_window_fixture(&input);
        let mut dismissals = std::collections::HashSet::new();
        let hub = crate::services::opencode_native::NativeHub::with_sources(
            crate::remote::pairing::DeviceStore::memory(),
            crate::services::opencode_native::types::DiscoveryInput {
                state_file: "unused-state".into(),
                home: "unused-home".into(),
            },
            std::sync::Arc::new(|_| None),
            None,
            None,
        );
        for (index, w) in frame.opencode_windows.active.iter().enumerate() {
            dismissals.insert((
                "opencode".to_owned(),
                super::opencode::window_session_key(&w.identity, "ses_X"),
                "unknown".to_owned(),
            ));
            let hidden = scan_bus::publish_window_fixture_with(&input, |rows, windows| {
                retain_visible_sessions(rows, windows, &dismissals);
            });
            assert_eq!(hidden.opencode_windows.active.len(), 1 - index);
            assert!(!hidden.data.sessions.iter().any(|s| s.pid == w.pid));
            assert_eq!(
                scan_bus::current_board_snapshot().data.sessions.len(),
                1 - index
            );
        }
        hub.set_windows_display_prefetch_test_response_for_tests(
            std::time::Duration::ZERO,
            Some("同窗原生标题".into()),
            "idle",
        );
        let restored = scan_bus::publish_window_fixture_with(&input, |rows, windows| {
            hub.merge_board_display(rows, windows);
            retain_visible_sessions(rows, windows, &dismissals);
        });
        assert_eq!(restored.opencode_windows.active.len(), 2);
        assert!(restored
            .opencode_windows
            .active
            .iter()
            .all(|w| w.runtime_state_known));
        assert!(restored
            .data
            .sessions
            .iter()
            .all(|s| s.title.as_deref() == Some("同窗原生标题")));
        assert_eq!(hub.windows_display_prefetch_test_hits_for_tests(), 2);
        hub.clear_windows_display_prefetch_test_response_for_tests();
        scan_bus::reset_for_test();
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn r3_scan_window_identity_dedup_sessions() {
        use super::{scan_bus, status_cache_key};
        let _lock = scan_bus::test_guard();
        scan_bus::reset_for_test();
        let frames = [
            vec![(111, "a", "ses_X")],
            vec![(111, "a", "ses_X"), (222, "b", "ses_Y")],
            vec![(111, "a", "ses_Y"), (222, "b", "ses_Y")],
            vec![(222, "b", "ses_Y")],
            vec![],
        ]
        .map(|rows| scan_bus::publish_window_fixture(&rows));
        let counts = frames.each_ref().map(|frame| frame.data.sessions.len());
        assert_eq!(counts, [1, 2, 2, 1, 0]);
        let w3 = &frames[2];
        let keys = |frame: &scan_bus::Snapshot| {
            frame
                .data
                .sessions
                .iter()
                .map(|s| status_cache_key(s, &frame.opencode_windows))
                .collect::<Vec<_>>()
        };
        assert_ne!(keys(w3)[0], keys(w3)[1]);
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE session_status_cache(session_id TEXT PRIMARY KEY,
            agent_type TEXT, status TEXT, last_seen TEXT, previous_status TEXT)",
        )
        .unwrap();
        let store = |index: usize, status| {
            crate::database::session::update_session_status_conn(
                &db,
                &keys(w3)[index],
                "opencode",
                status,
            )
        };
        assert_eq!(store(0, "Processing"), None);
        assert_eq!(store(1, "Waiting"), None);
        assert_eq!(store(0, "Idle").as_deref(), Some("Processing"));
        assert_eq!(store(1, "Idle").as_deref(), Some("Waiting"));
        assert_eq!(keys(w3)[1], keys(&frames[3])[0]);
        assert_ne!(keys(&frames[1])[0], keys(w3)[0]);
        assert_eq!(
            frames[1].opencode_windows.active[0].identity,
            w3.opencode_windows.active[0].identity
        );
        let reboot = scan_bus::publish_window_fixture(&[(111, "new", "ses_Y")]);
        assert_ne!(keys(&reboot)[0], keys(w3)[0]);
        assert_eq!(w3.opencode_windows.active[0].boot, "a");
        assert_eq!(w3.window_creations.len(), 2);
        let mut known = w3.opencode_windows.clone();
        for window in &mut known.active {
            window.runtime_state_known = true;
        }
        let windows = &known;
        let hide = |identity| {
            super::opencode::dismissal_scope("ses_Y", identity, "idle", windows, &w3.data.sessions)
        };
        assert_eq!(hide(None), None);
        assert_eq!(hide(Some("stale-boot")), None);
        let scope = hide(Some(&windows.active[0].identity)).unwrap();
        let mut visible = w3.data.sessions.clone();
        super::retain_visible_sessions(
            &mut visible,
            windows,
            &std::collections::HashSet::from([("opencode".to_string(), scope, "idle".to_string())]),
        );
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].pid, 222);
        assert_eq!(windows.active[1].session_id, visible[0].id);
        let mut mixed = w3.data.sessions.clone();
        mixed.push(mixed[0].clone());
        mixed.push(fake("ses_Y", 333)); // 尚无原生身份的原 B2 行
        let mut other = fake("ses_Y", 111);
        other.agent_type = AgentType::Claude;
        mixed.push(other.clone());
        mixed.push(other);
        dedup_sessions(&mut mixed, &w3.opencode_windows);
        assert_eq!(mixed.len(), 4);
        assert_eq!(mixed[2].pid, 333);
        let scope =
            super::opencode::dismissal_scope("ses_Y", None, "idle", windows, &mixed).unwrap();
        let mut legacy_visible = mixed.clone();
        super::retain_visible_sessions(
            &mut legacy_visible,
            windows,
            &std::collections::HashSet::from([("opencode".to_string(), scope, "idle".to_string())]),
        );
        assert_eq!(legacy_visible.len(), 3);
        assert!(legacy_visible.iter().all(|s| s.pid != 333));
        assert_eq!(mixed[3].agent_type, AgentType::Claude);
        scan_bus::reset_for_test();
    }

    #[test]
    fn dedup_sessions_without_verified_windows_keeps_first_per_agent_and_session_id() {
        // 同 (工具, session id) 双 pid（opencode 多进程同会话实测形态）+ 一条不同 id
        let mut sessions = vec![fake("ses_A", 111), fake("ses_A", 222), fake("ses_B", 333)];
        dedup_sessions(&mut sessions, &Default::default());
        assert_eq!(sessions.len(), 2);
        assert_eq!(sessions[0].pid, 111); // 保留首张
        assert_eq!(sessions[1].id, "ses_B");
    }
}

#[cfg(test)]
mod running_tools_tests {
    use super::*;

    /// 在跑工具记录：排序去重、整体覆盖写（本轮无进程的工具必须消失，
    /// 否则 dsh 退出后节奏仍被锁在 Idle）。持 scan_bus 全局锁，避免与
    /// reset_for_test 的清理并发。
    #[test]
    fn running_tools_are_sorted_deduped_and_replaced() {
        let _guard = crate::adapter::scan_bus::test_guard();
        record_running_tools(["dsh", "claude", "dsh"].into_iter());
        assert_eq!(
            running_tool_ids(),
            vec!["claude".to_string(), "dsh".to_string()]
        );
        record_running_tools(["openclaw"].into_iter());
        assert_eq!(
            running_tool_ids(),
            vec!["openclaw".to_string()],
            "每轮必须整体覆盖：上一轮在跑、本轮退出的工具不得残留"
        );
        record_running_tools(std::iter::empty());
        assert!(running_tool_ids().is_empty());
    }

    #[test]
    fn workbuddy_host_without_fresh_heartbeat_is_still_running() {
        let _guard = crate::adapter::scan_bus::test_guard();
        record_running_tools_with_workbuddy_host(std::iter::empty::<&'static str>(), true);
        assert_eq!(
            running_tool_ids(),
            vec!["workbuddy".to_string()],
            "空闲 WorkBuddy 宿主没有新鲜会话心跳时仍须保持 Idle 兜底"
        );
        record_running_tools(std::iter::empty());
    }
}

#[cfg(test)]
mod sort_tests {
    use super::session_sort_cmp;
    use crate::session::model::{AgentType, ProcessForm, Session, SessionStatus};

    fn card(id: &str, unread: bool, activity: &str) -> Session {
        Session {
            id: id.into(),
            agent_type: AgentType::WorkBuddy,
            project_name: "p".into(),
            project_path: "p".into(),
            title: None,
            git_branch: None,
            github_url: None,
            status: SessionStatus::Idle,
            last_message: None,
            last_message_role: None,
            last_message_subagent_report: false,
            flap_from_subagent_activity: false,
            last_activity_at: activity.into(),
            pid: 0,
            cpu_usage: 0.0,
            active_subagent_count: 0,
            form: ProcessForm::App,
            jump_supported: true,
            unread,
            turn_termination: crate::session::TurnTermination::Unknown,
            unread_turned_green_at_ms: None,
            dsh_instance_id: None,
            dsh_subagent: None,
        }
    }

    #[test]
    fn unread_cards_sort_after_active_within_same_status() {
        // spec §5 前端「未读卡排后」：同状态组内活跃卡（unread=false）在前，
        // 未读卡排后（组内未读之间仍按最近活动倒序）
        let mut sessions = [
            card("old-active", false, "2026-09-04T09:00:00Z"),
            card("unread-new", true, "2026-09-04T10:00:00Z"),
            card("unread-old", true, "2026-09-04T08:00:00Z"),
        ];
        sessions.sort_by(session_sort_cmp);
        let ids: Vec<&str> = sessions.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["old-active", "unread-new", "unread-old"]);
    }

    #[test]
    fn status_priority_still_dominates_unread_flag() {
        // 未读标记只在同状态组内生效，不得跨状态提前（黄/红仍在绿前）
        let mut sessions = [
            card("unread-idle", true, "2026-09-04T10:00:00Z"),
            card("active-thinking", false, "2026-09-04T09:00:00Z"),
        ];
        sessions[1].status = SessionStatus::Thinking;
        sessions.sort_by(session_sort_cmp);
        assert_eq!(sessions[0].id, "active-thinking");
    }
}

#[cfg(test)]
mod unread_card_tests {
    use super::{
        build_unread_cards, clear_unread_retry_with_instance, filter_deleted_unread,
        insert_first_green_unread, insert_should_skip_for_read, keep_green_card, load_pending_map,
        load_pending_unread_retries_into, mark_active_unread_cards, mark_unread_retry,
        pending_backup_path, pending_key3, persist_pending_map,
        persist_pending_unread_retries_into, replace_pending_file_with_backup,
        retain_read_completed_cards, retry_insert_allowed, retry_pending_unread,
        unread_insert_allowed, unread_retry_pending_since_with_instance,
        unread_retry_pending_with_instance, PendingLoad, PendingRetryStore,
    };
    use crate::database::dao::unread::UnreadSessionRecord;
    use crate::session::model::{AgentType, ProcessForm, Session, SessionStatus};
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;

    fn loaded_map(path: &std::path::Path) -> Option<HashMap<String, i64>> {
        match load_pending_map(path) {
            PendingLoad::Loaded(map) => Some(map),
            PendingLoad::Absent | PendingLoad::Failed => None,
        }
    }

    fn record(tool: &str, sid: &str) -> UnreadSessionRecord {
        UnreadSessionRecord {
            dsh_instance_id: None,
            tool_id: tool.into(),
            session_id: sid.into(),
            project_name: "proj".into(),
            title: Some("标题".into()),
            last_message: Some("消息".into()),
            turned_green_at_ms: 1000,
            expires_at_ms: 1000 + 24 * 3600 * 1000,
        }
    }

    fn active_card(agent: AgentType, sid: &str) -> Session {
        Session {
            id: sid.into(),
            agent_type: agent,
            project_name: "proj".into(),
            project_path: "p".into(),
            title: None,
            git_branch: None,
            github_url: None,
            status: SessionStatus::Thinking,
            last_message: None,
            last_message_role: None,
            last_message_subagent_report: false,
            flap_from_subagent_activity: false,
            last_activity_at: String::new(),
            pid: 42,
            cpu_usage: 0.0,
            active_subagent_count: 0,
            form: ProcessForm::App,
            jump_supported: true,
            unread: false,
            turn_termination: crate::session::TurnTermination::Unknown,
            unread_turned_green_at_ms: None,
            dsh_instance_id: None,
            dsh_subagent: None,
        }
    }

    /// P2：数据驱动绿卡的预过滤必须让“待重试”卡通过；不能把池无行一概当已读。
    #[test]
    fn pending_unread_retry_keeps_green_card_through_prefilter() {
        assert!(
            keep_green_card(true, false, true),
            "上一轮绿 + 池无行 + 待重试 → 保留卡进入 sync 重试"
        );
        assert!(
            !keep_green_card(true, false, false),
            "上一轮绿 + 池无行 + 无待重试 → 按已读/过期剔除"
        );
        assert!(keep_green_card(false, false, false), "首次转绿保留");
        assert!(keep_green_card(true, true, false), "池有行保留");

        assert!(mark_unread_retry("codex", "retry-test", 2_000, false));
        assert!(
            !mark_unread_retry("codex", "retry-test", 2_000, false),
            "重复失败且 since 未变不得再次写入"
        );
        assert!(unread_retry_pending_with_instance(
            "codex",
            "",
            "retry-test"
        ));
        assert_eq!(
            unread_retry_pending_since_with_instance("codex", "retry-test", None),
            Some(2_000)
        );
        // 旧回合墓碑（< since）不得取消新回合补插；本次转绿后的已读才取消
        assert!(retry_insert_allowed(2_000, Some(1_000)));
        assert!(!retry_insert_allowed(2_000, Some(2_000)));
        assert!(retry_insert_allowed(2_000, None));
        // Insert 分支：待重试带 since；重启无标记时用卡片活动时间兜底
        assert!(!insert_should_skip_for_read(
            Some(2_000),
            Some(1_000),
            Some(1_500)
        ));
        assert!(insert_should_skip_for_read(
            Some(2_000),
            Some(2_000),
            Some(1_500)
        ));
        assert!(!insert_should_skip_for_read(None, Some(1_000), Some(1_500)));
        assert!(insert_should_skip_for_read(None, Some(2_000), Some(1_500)));
        assert!(!insert_should_skip_for_read(None, None, Some(1_500)));

        // P2-1：缓存失忆 + 旧墓碑 + 新活动 → 允许；墓碑覆盖活动/无活动 → 不插
        assert!(unread_insert_allowed(None, Some(1_000), Some(1_500), None));
        assert!(!unread_insert_allowed(None, Some(2_000), Some(1_500), None));
        assert!(!unread_insert_allowed(None, Some(1_000), None, None));
        assert!(unread_insert_allowed(
            Some("Processing"),
            Some(1_000),
            Some(1_500),
            None
        ));
        // P2-2：秒级活动与毫秒墓碑同秒 → 不判已读；毫秒级照常
        assert!(!insert_should_skip_for_read(
            None,
            Some(10_000_300),
            Some(10_000_000)
        ));
        assert!(insert_should_skip_for_read(
            None,
            Some(11_000_100),
            Some(10_000_000)
        ));
        assert!(insert_should_skip_for_read(
            None,
            Some(10_000_900),
            Some(10_000_800)
        ));
        assert!(unread_insert_allowed(
            None,
            Some(10_000_300),
            Some(10_000_000),
            None
        ));
        // 持久化 pending since 后，重启同秒已读也必须按精确 since 拦截
        assert!(insert_should_skip_for_read(
            Some(10_000_100),
            Some(10_000_300),
            Some(10_000_000)
        ));
        assert!(clear_unread_retry_with_instance(
            "codex",
            "retry-test",
            None,
            false
        ));
        assert!(!clear_unread_retry_with_instance(
            "codex",
            "retry-test",
            None,
            false
        ));
        assert!(!unread_retry_pending_with_instance(
            "codex",
            "",
            "retry-test"
        ));
    }

    /// 文件持久化：正常替换 + 主文件缺失时回退 .bak，保证替换崩溃窗口可恢复。
    #[test]
    fn pending_retry_file_roundtrip_and_backup_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("unread_pending_retries.json");
        let mut first = HashMap::new();
        first.insert("workbuddy\u{1f}s1".to_string(), 1_000);
        assert!(persist_pending_map(&path, &first));
        assert_eq!(loaded_map(&path), Some(first.clone()));

        let mut second = HashMap::new();
        second.insert("codex\u{1f}s2".to_string(), 2_000);
        assert!(persist_pending_map(&path, &second));
        assert_eq!(loaded_map(&path), Some(second));

        // 模拟“旧文件已备份、新文件尚未换入”的崩溃窗口
        std::fs::remove_file(&path).unwrap();
        let backup = pending_backup_path(&path);
        std::fs::write(&backup, serde_json::to_string(&first).unwrap()).unwrap();
        assert_eq!(loaded_map(&path), Some(first));
    }

    /// 替换链路失败时必须保留旧快照，不得出现“旧文件已删、新文件未入”的空窗。
    #[test]
    fn pending_retry_persist_failure_preserves_primary_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("unread_pending_retries.json");
        let mut old = HashMap::new();
        old.insert("workbuddy\u{1f}s1".to_string(), 1_000);
        assert!(persist_pending_map(&path, &old));

        // 备份目标被目录占位 → 无法保留旧文件；函数应放弃替换并保留主文件。
        let backup = pending_backup_path(&path);
        std::fs::create_dir(&backup).unwrap();
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, "{}").unwrap();
        assert!(!replace_pending_file_with_backup(&tmp, &path));
        assert_eq!(loaded_map(&path), Some(old));
        assert!(!tmp.exists());
    }

    /// 主文件损坏 + .bak 有效 + 第二次换名失败：不得覆盖唯一有效 .bak。
    #[test]
    fn pending_retry_corrupt_primary_keeps_valid_backup_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("unread_pending_retries.json");
        let backup = pending_backup_path(&path);
        let mut old = HashMap::new();
        old.insert("workbuddy\u{1f}s1".to_string(), 1_000);
        std::fs::write(&path, "{corrupt").unwrap();
        std::fs::write(&backup, serde_json::to_string(&old).unwrap()).unwrap();

        // tmp 不存在 → 第二次 rename 必然失败
        let tmp = path.with_extension("json.tmp");
        assert!(!replace_pending_file_with_backup(&tmp, &path));
        assert!(backup.exists());
        assert_eq!(loaded_map(&path), Some(old));
    }

    /// 主文件损坏 + .bak 有效：换入成功后清理备份，主文件恢复为有效快照。
    #[test]
    fn pending_retry_corrupt_primary_replaced_from_valid_tmp() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("unread_pending_retries.json");
        let backup = pending_backup_path(&path);
        let mut old = HashMap::new();
        old.insert("workbuddy\u{1f}s1".to_string(), 1_000);
        let mut new = HashMap::new();
        new.insert("codex\u{1f}s2".to_string(), 2_000);
        std::fs::write(&path, "{corrupt").unwrap();
        std::fs::write(&backup, serde_json::to_string(&old).unwrap()).unwrap();
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string(&new).unwrap()).unwrap();

        assert!(replace_pending_file_with_backup(&tmp, &path));
        assert_eq!(loaded_map(&path), Some(new));
        assert!(!backup.exists());
        assert!(!tmp.exists());
    }

    /// 主文件有效 + 第二次换名失败：恢复主文件，不留空窗。
    #[test]
    fn pending_retry_second_rename_failure_restores_primary() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("unread_pending_retries.json");
        let mut old = HashMap::new();
        old.insert("workbuddy\u{1f}s1".to_string(), 1_000);
        assert!(persist_pending_map(&path, &old));

        let tmp = path.with_extension("json.tmp");
        assert!(!replace_pending_file_with_backup(&tmp, &path));
        assert!(path.exists());
        assert_eq!(loaded_map(&path), Some(old));
    }

    /// P3：临时读取/解析失败不消耗加载机会；下一轮成功读取后正常置位。
    #[test]
    fn pending_retry_load_retries_after_transient_failure() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("unread_pending_retries.json");
        std::fs::write(&path, "{corrupt").unwrap();
        let loaded = AtomicBool::new(false);
        let retries = Mutex::new(HashMap::new());
        load_pending_unread_retries_into(&path, &loaded, &retries);
        assert!(!loaded.load(Ordering::Acquire));
        assert!(retries.lock().unwrap().is_empty());

        let now = chrono::Utc::now().timestamp_millis();
        let mut map = HashMap::new();
        map.insert("codex\u{1f}s2".to_string(), now);
        std::fs::write(&path, serde_json::to_string(&map).unwrap()).unwrap();
        load_pending_unread_retries_into(&path, &loaded, &retries);
        assert!(loaded.load(Ordering::Acquire));
        assert_eq!(
            retries
                .lock()
                .unwrap()
                .get(&("codex".to_string(), String::new(), "s2".to_string())),
            Some(&now)
        );
    }

    /// P3：文件确实不存在视为加载完成，不反复重试。
    #[test]
    fn pending_retry_load_absent_marks_loaded() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("unread_pending_retries.json");
        let loaded = AtomicBool::new(false);
        let retries = Mutex::new(HashMap::new());
        load_pending_unread_retries_into(&path, &loaded, &retries);
        assert!(loaded.load(Ordering::Acquire));
    }

    /// 入口级保护：加载未完成时即使文件可读也不得覆盖；加载合并后再补写。
    #[test]
    fn pending_retry_persist_gate_waits_for_load_and_merges() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("unread_pending_retries.json");
        let now = chrono::Utc::now().timestamp_millis();
        let mut a = HashMap::new();
        a.insert("workbuddy\u{1f}s1".to_string(), now);
        std::fs::write(&path, serde_json::to_string(&a).unwrap()).unwrap();

        let loaded = AtomicBool::new(false);
        let dirty = AtomicBool::new(false);
        let retries = Mutex::new(HashMap::from([(
            ("codex".to_string(), String::new(), "s2".to_string()),
            now,
        )]));
        assert!(!persist_pending_unread_retries_into(
            &path, &loaded, &dirty, &retries
        ));
        assert!(dirty.load(Ordering::Acquire));
        assert_eq!(loaded_map(&path), Some(a)); // 磁盘旧项未被覆盖

        load_pending_unread_retries_into(&path, &loaded, &retries);
        assert!(loaded.load(Ordering::Acquire));
        assert!(persist_pending_unread_retries_into(
            &path, &loaded, &dirty, &retries
        ));
        assert!(!dirty.load(Ordering::Acquire));
        let stored = loaded_map(&path).unwrap();
        assert!(stored.contains_key("workbuddy\u{1f}\u{1f}s1"));
        assert!(stored.contains_key("codex\u{1f}\u{1f}s2"));
    }

    /// 入口级保护：主文件暂时不可读（用目录模拟 I/O 错误）时，
    /// `persist_pending_map` 必须拒绝覆盖；恢复可读后合并磁盘旧项与内存新增项再落盘。
    #[test]
    fn pending_retry_persist_blocks_when_primary_unreadable_and_merges_after_restore() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("unread_pending_retries.json");
        std::fs::create_dir(&path).unwrap();
        let now = chrono::Utc::now().timestamp_millis();
        let mut new_mark = HashMap::new();
        new_mark.insert("codex\u{1f}s2".to_string(), now);

        assert!(!persist_pending_map(&path, &new_mark));
        assert!(path.is_dir());
        assert!(!path.with_extension("json.tmp").exists());

        // 恢复旧快照（A），内存里已有新标记（B）；加载后应合并再写回。
        std::fs::remove_dir(&path).unwrap();
        let mut old_mark = HashMap::new();
        old_mark.insert("workbuddy\u{1f}s1".to_string(), now);
        std::fs::write(&path, serde_json::to_string(&old_mark).unwrap()).unwrap();
        let loaded = AtomicBool::new(false);
        let retries = Mutex::new(HashMap::from([(
            ("codex".to_string(), String::new(), "s2".to_string()),
            now,
        )]));
        load_pending_unread_retries_into(&path, &loaded, &retries);
        assert!(loaded.load(Ordering::Acquire));
        let merged: HashMap<String, i64> = retries
            .lock()
            .unwrap()
            .iter()
            .map(|((tool, instance, sid), since)| (pending_key3(tool, instance, sid), *since))
            .collect();
        assert_eq!(merged.len(), 2);
        assert!(persist_pending_map(&path, &merged));
        let stored = loaded_map(&path).unwrap();
        assert!(stored.contains_key("workbuddy\u{1f}\u{1f}s1"));
        assert!(stored.contains_key("codex\u{1f}\u{1f}s2"));
    }

    /// 入口级保护（真实权限故障）：主文件不可读时，B 的持久化不得覆盖含 A 的旧文件；
    /// 权限恢复后 A 与内存 B 合并写回。
    #[cfg(unix)]
    #[test]
    fn pending_retry_persist_does_not_overwrite_unreadable_primary() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("unread_pending_retries.json");
        let now = chrono::Utc::now().timestamp_millis();
        let mut a = HashMap::new();
        a.insert("workbuddy\u{1f}s1".to_string(), now);
        std::fs::write(&path, serde_json::to_string(&a).unwrap()).unwrap();

        let original = std::fs::metadata(&path).unwrap().permissions();
        let mut locked = original.clone();
        locked.set_mode(0o000);
        std::fs::set_permissions(&path, locked).unwrap();
        if std::fs::read_to_string(&path).is_ok() {
            // root/ACL 环境无法用权限模拟读取失败，跳过本用例。
            std::fs::set_permissions(&path, original).unwrap();
            return;
        }

        let mut b = HashMap::new();
        b.insert("codex\u{1f}s2".to_string(), now);
        assert!(!persist_pending_map(&path, &b));
        assert!(!path.with_extension("json.tmp").exists());

        std::fs::set_permissions(&path, original).unwrap();
        assert_eq!(loaded_map(&path), Some(a));

        let loaded = AtomicBool::new(false);
        let retries = Mutex::new(HashMap::from([(
            ("codex".to_string(), String::new(), "s2".to_string()),
            now,
        )]));
        load_pending_unread_retries_into(&path, &loaded, &retries);
        let merged: HashMap<String, i64> = retries
            .lock()
            .unwrap()
            .iter()
            .map(|((tool, instance, sid), since)| (pending_key3(tool, instance, sid), *since))
            .collect();
        assert_eq!(merged.len(), 2);
        assert!(persist_pending_map(&path, &merged));
        let stored = loaded_map(&path).unwrap();
        assert!(stored.contains_key("workbuddy\u{1f}\u{1f}s1"));
        assert!(stored.contains_key("codex\u{1f}\u{1f}s2"));
    }

    /// 跨重启模拟（真实 SQLite 文件）：首次 INSERT 失败 → pending 落盘 → 重开连接/建表
    /// → 恢复标记并补插成功；另测失败后已读墓碑导致重启后不复活。
    /// 注：单测在同一进程内以“丢弃连接 + 重新加载内存状态”模拟重启，不依赖真实应用进程。
    #[test]
    fn pending_retry_restart_after_real_insert_failure() {
        use crate::database::dao::unread;
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("tuvis.db");
        let path = dir.path().join("unread_pending_retries.json");
        let now = chrono::Utc::now().timestamp_millis();
        let record = UnreadSessionRecord {
            dsh_instance_id: None,
            tool_id: "workbuddy".into(),
            session_id: "s-restart".into(),
            project_name: "p".into(),
            title: None,
            last_message: None,
            turned_green_at_ms: now,
            expires_at_ms: now + 24 * 3600 * 1000,
        };

        // 首次转绿：真实 SQLite 缺表 → upsert 失败 → 生产 helper 自动登记 pending 并落盘
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        let loaded = AtomicBool::new(true); // 启动恢复已完成（文件不存在）
        let dirty = AtomicBool::new(false);
        let retries = Mutex::new(HashMap::new());
        let store = PendingRetryStore::new(path.clone(), &loaded, &dirty, &retries);
        let inserted = insert_first_green_unread(
            &store,
            "workbuddy",
            "s-restart",
            &record,
            None,
            None,
            Some(now),
            None,
            now,
            &|r| unread::upsert_unread(&conn, r),
        );
        assert!(!inserted, "缺表时必须真实插入失败");
        assert_eq!(
            store.since_with_instance("workbuddy", "s-restart", None),
            Some(now)
        );
        assert_eq!(
            loaded_map(&path).and_then(|m| m.get("workbuddy\u{1f}\u{1f}s-restart").copied()),
            Some(now),
            "pending 必须由生产 helper 自动落盘（三段键：instance 段为空串）"
        );
        drop(conn);

        // 模拟重启：新连接 + 建表 + 新内存状态从 pending 文件恢复
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        crate::database::schema::init(&conn).unwrap();
        let loaded2 = AtomicBool::new(false);
        let dirty2 = AtomicBool::new(false);
        let retries2 = Mutex::new(HashMap::new());
        load_pending_unread_retries_into(&path, &loaded2, &retries2);
        assert!(loaded2.load(Ordering::Acquire));
        let store2 = PendingRetryStore::new(path.clone(), &loaded2, &dirty2, &retries2);
        let retried = retry_pending_unread(
            &store2,
            "workbuddy",
            "s-restart",
            &record,
            &|_| None,
            &|r| unread::upsert_unread(&conn, r),
            &|r| unread::refresh_display_unread(&conn, r),
        );
        assert!(retried, "恢复后补插应成功");
        assert_eq!(
            store2.since_with_instance("workbuddy", "s-restart", None),
            None
        );
        assert!(unread::exists_unread_conn(
            &conn,
            "workbuddy",
            "s-restart",
            None
        ));
        assert_eq!(loaded_map(&path), Some(HashMap::new()));

        // 失败后用户已读再重启：墓碑覆盖本回合 → 生产 helper 清 pending 且不建行
        let read_since = now + 1;
        let record_read = UnreadSessionRecord {
            session_id: "s-read".into(),
            turned_green_at_ms: read_since,
            expires_at_ms: read_since + 24 * 3600 * 1000,
            ..record.clone()
        };
        assert!(store2.mark_with_instance("workbuddy", "s-read", None, read_since, true));
        unread::mark_read_tombstone_conn(&conn, "workbuddy", "s-read", None, read_since + 1);
        drop(conn);

        let conn = rusqlite::Connection::open(&db_path).unwrap();
        crate::database::schema::init(&conn).unwrap();
        let loaded3 = AtomicBool::new(false);
        let dirty3 = AtomicBool::new(false);
        let retries3 = Mutex::new(HashMap::new());
        load_pending_unread_retries_into(&path, &loaded3, &retries3);
        let store3 = PendingRetryStore::new(path.clone(), &loaded3, &dirty3, &retries3);
        let retried_read = retry_pending_unread(
            &store3,
            "workbuddy",
            "s-read",
            &record_read,
            &|_| Some(read_since + 1),
            &|r| unread::upsert_unread(&conn, r),
            &|r| unread::refresh_display_unread(&conn, r),
        );
        assert!(!retried_read, "已读覆盖 since 时不得补插");
        assert_eq!(
            store3.since_with_instance("workbuddy", "s-read", None),
            None
        );
        assert!(!unread::exists_unread_conn(
            &conn,
            "workbuddy",
            "s-read",
            None
        ));
        assert_eq!(loaded_map(&path), Some(HashMap::new()));
    }

    /// P1：已删会话的未读池行不得合并为卡；其他工具同 id 不受影响。
    #[test]
    fn deleted_workbuddy_pool_rows_are_not_merged_to_cards() {
        let pool = vec![record("workbuddy", "s1"), record("codex", "s1")];
        let deleted: std::collections::HashSet<String> = ["s1".to_string()].into_iter().collect();
        let filtered = filter_deleted_unread(pool, &deleted);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].tool_id, "codex");
    }

    /// 第三轮 P1：DB-only completed → 已读墓碑 → 下一轮扫描不得再出普通卡；
    /// 有新活动（last_activity 晚于墓碑）时必须保留。
    #[test]
    fn read_completed_db_only_card_is_dropped_until_new_activity() {
        let read_at = 1_793_000_000_000i64;
        let mut card = active_card(AgentType::WorkBuddy, "s1");
        card.pid = 0;
        card.status = SessionStatus::Idle;
        card.last_activity_at = chrono::DateTime::from_timestamp_millis(read_at - 1_000)
            .unwrap()
            .to_rfc3339();

        let mut active = vec![card.clone()];
        retain_read_completed_cards(&mut active, &|_| Some(read_at));
        assert!(active.is_empty(), "已读且无新工作 → 完成卡应消失");

        card.last_activity_at = chrono::DateTime::from_timestamp_millis(read_at + 1)
            .unwrap()
            .to_rfc3339();
        let mut active = vec![card.clone()];
        retain_read_completed_cards(&mut active, &|_| Some(read_at));
        assert_eq!(active.len(), 1, "墓碑之后有新工作 → 保留卡片");

        card.pid = 42;
        let mut active = vec![card];
        retain_read_completed_cards(&mut active, &|_| Some(read_at));
        assert_eq!(active.len(), 1, "有真实心跳 pid 的卡不按 DB-only 规则剔除");
    }

    #[test]
    fn unread_timestamp_is_scoped_to_dsh_instance() {
        let mut card = active_card(AgentType::Dsh, "shared");
        card.unread = true;
        card.dsh_instance_id = Some("A".into());
        let mut a = record("dsh", "shared");
        a.dsh_instance_id = Some("A".into());
        let mut b = record("dsh", "shared");
        b.dsh_instance_id = Some("B".into());
        b.turned_green_at_ms = 2000;
        mark_active_unread_cards(std::slice::from_mut(&mut card), &[a, b]);
        assert_eq!(card.unread_turned_green_at_ms, Some(1000));
    }

    /// P1：WorkBuddy DB-only completed 卡（pid=0）池里有未读行时，必须标 unread；
    /// 有心跳 pid 的卡不能被池行提前染色。
    #[test]
    fn workbuddy_db_only_idle_card_with_pool_is_marked_unread() {
        let mut active = vec![active_card(AgentType::WorkBuddy, "s1")];
        active[0].pid = 0;
        active[0].status = SessionStatus::Idle;
        let pool = vec![record("workbuddy", "s1")];
        mark_active_unread_cards(&mut active, &pool);
        assert!(active[0].unread, "DB-only completed 卡必须呈现未读");
        assert_eq!(
            active[0].unread_turned_green_at_ms,
            Some(1000),
            "未读卡必须复制池里的转绿时间，通知不能用旧业务活动时间"
        );
        assert!(
            build_unread_cards(&pool, &active, &|_| true).is_empty(),
            "active 已标 unread 时不得再追加同会话池卡"
        );

        let mut heartbeat_card = vec![active_card(AgentType::WorkBuddy, "s1")];
        heartbeat_card[0].pid = 42;
        heartbeat_card[0].status = SessionStatus::Idle;
        mark_active_unread_cards(&mut heartbeat_card, &pool);
        assert!(!heartbeat_card[0].unread, "有心跳 pid 的卡不因池行提前染色");
        assert_eq!(heartbeat_card[0].unread_turned_green_at_ms, None);

        // 数据驱动绿卡（Codex/ZCode）已在 sync 标 unread；合并时同样复制转绿时间。
        let mut codex_card = vec![active_card(AgentType::Codex, "c1")];
        codex_card[0].unread = true;
        mark_active_unread_cards(&mut codex_card, &[record("codex", "c1")]);
        assert_eq!(codex_card[0].unread_turned_green_at_ms, Some(1000));
    }

    #[test]
    fn merges_pool_skipping_active_and_mapping_fields() {
        // 在板活跃会话（WorkBuddy/live）跳过（活跃卡已由进程监控渲染，防双卡）；
        // 其余映射为未读卡：tool_id → AgentType、unread=true、pid=0（跳转走按工具兜底）、
        // form=App、status=Idle
        let active = vec![active_card(AgentType::WorkBuddy, "live")];
        let pool = vec![record("workbuddy", "live"), record("codex", "done")];
        let cards = build_unread_cards(&pool, &active, &|_| true);
        assert_eq!(cards.len(), 1);
        let c = &cards[0];
        assert_eq!(c.id, "done");
        assert_eq!(c.agent_type, AgentType::Codex);
        assert!(c.unread);
        assert_eq!(c.pid, 0);
        assert_eq!(c.form, ProcessForm::App);
        assert_eq!(c.status, SessionStatus::Idle);
        assert_eq!(c.unread_turned_green_at_ms, Some(1000));
    }

    #[test]
    fn unknown_tool_row_is_dropped() {
        // 未注册工具 id（防御）→ 丢弃该行，不产出卡
        let cards = build_unread_cards(&[record("ghost", "s1")], &[], &|_| true);
        assert!(cards.is_empty());
    }

    #[test]
    fn disabled_tool_row_is_dropped() {
        // W5 纵深防御：已停用工具的池行不得合并为未读卡（停用 = 彻底隐藏/通知静音，
        // 防止补偿等残留路径把未读卡「复活」并触发完成通知）
        let pool = [record("workbuddy", "s1"), record("codex", "s2")];
        let cards = build_unread_cards(&pool, &[], &|id| id != "workbuddy");
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].id, "s2");
        assert_eq!(cards[0].agent_type, AgentType::Codex);
        assert!(cards[0].unread);
    }
}

#[cfg(test)]
mod codex_green_read_tests {
    use super::codex_green_card_should_drop;

    /// P1-3 回归锁：已读（上一轮已绿 + 池无行）→ 聚合卡剔除；
    /// 首次转绿（上一轮非绿）保留；池有行（未读在场）保留
    #[test]
    fn green_card_drops_only_after_read_or_expiry() {
        // 已读删行：上一轮已绿、池无行 → 剔除（此前聚合卡会滞留最长 24h）
        assert!(codex_green_card_should_drop(true, false));
        // 首次转绿：上一轮非绿（黄/红/无缓存）→ 保留（sync_unread 本轮插行）
        assert!(!codex_green_card_should_drop(false, false));
        // 未读在场：池有行 → 保留
        assert!(!codex_green_card_should_drop(true, true));
        assert!(!codex_green_card_should_drop(false, true));
    }
}

#[cfg(test)]
mod insert_allowed_tests {
    use super::insert_allowed;

    /// issue #35-1 回归锁（复活主洞）：缓存失忆（prev=None）的已读会话
    /// 不得复插未读行；真实新回合（prev 有值 / 无墓碑）不受墓碑污染
    #[test]
    fn blocks_resurrection_but_not_new_rounds() {
        // prev=None + 墓碑在场（长间隙/重启后已读会话回板）→ 阻断
        assert!(!insert_allowed(None, true));
        // prev=None + 无墓碑 → 真实新回合（重启后首个回合完成）→ 放行
        assert!(insert_allowed(None, false));
        // prev 有值 → 真实状态迁移，已读后会话转黄再转绿的通知不丢
        assert!(insert_allowed(Some("Processing"), true));
    }
}

#[cfg(test)]
mod dsh_registration_tests {
    use super::*;

    #[test]
    fn dsh_adapter_registered() {
        assert!(adapter_by_id("dsh").is_some());
        assert_eq!(adapter_by_id("dsh").unwrap().name(), "dsh");
        // 注册表完整：8 个工具
        assert_eq!(all_adapters().len(), 8);
        assert!(TOOL_IDS.contains(&"dsh"));
    }
}

#[cfg(all(test, windows))]
mod stale_mark_expiry_tests {
    use super::*;

    fn sess(id: &str, pid: u32) -> Session {
        Session {
            id: id.into(),
            agent_type: crate::session::AgentType::Claude,
            project_name: "proj".into(),
            project_path: "/tmp/proj".into(),
            title: None,
            git_branch: None,
            github_url: None,
            status: SessionStatus::Waiting,
            last_message: None,
            last_message_role: None,
            last_message_subagent_report: false,
            flap_from_subagent_activity: false,
            last_activity_at: "2026-10-03T00:00:00Z".into(),
            pid,
            cpu_usage: 0.0,
            active_subagent_count: 0,
            form: crate::session::ProcessForm::Cli,
            jump_supported: false,
            unread: false,
            turn_termination: crate::session::TurnTermination::Unknown,
            unread_turned_green_at_ms: None,
            dsh_instance_id: None,
            dsh_subagent: None,
        }
    }

    /// **陈旧标记 + 终端 idle（无任何可行动形态）**→ 清除两类标记（活体事故形态：
    /// 拒答后 idle，审批标记挂 26 分钟，卡片死锁 + composer 全拦截）。
    /// 还原动作（变异）：删掉过期清除 → maps 不变、本用例先红。
    #[test]
    fn stale_marks_cleared_when_screen_has_no_dialog() {
        let s = sess("s-stale", 101);
        let now = 1_000_000i64;
        let mut wait_marks = HashMap::from([(("claude".into(), "s-stale".into()), now - 300)]);
        let mut q_marks = HashMap::new();
        // 终端 idle 屏（无题屏/无对话框）
        let probe = |_pid: u32| Some(vec!["(terminal idle)".to_string()]);
        expire_stale_wait_marks_by_screen_truth(&[s], &mut wait_marks, &mut q_marks, now, probe);
        assert!(wait_marks.is_empty(), "陈旧审批标记必须清除");
        assert!(q_marks.is_empty());
    }

    /// **陈旧标记 + 屏上仍有可行动形态**（真实等待）→ 保留。
    #[test]
    fn fresh_waiting_keeps_marks_when_question_form_on_screen() {
        let s = sess("s-wait", 102);
        let now = 1_000_000i64;
        let mut wait_marks = HashMap::from([(("claude".into(), "s-wait".into()), now - 300)]);
        let mut q_marks = HashMap::from([(("claude".into(), "s-wait".into()), now - 300)]);
        // 活体 AUQ 题屏（页签栏锚可解析）= 真实等待
        let screen = crate::inject::question::live_fixtures::q2_single();
        let probe = move |_pid: u32| Some(screen.clone());
        expire_stale_wait_marks_by_screen_truth(&[s], &mut wait_marks, &mut q_marks, now, probe);
        assert_eq!(wait_marks.len(), 1, "题屏在场 = 真实等待，保留审批标记");
        assert_eq!(q_marks.len(), 1);
    }

    /// **未超窗**（新鲜标记）→ 不做屏读、保留（重绘间隙不误清）。
    #[test]
    fn fresh_marks_not_expired() {
        let s = sess("s-fresh", 103);
        let now = 1_000_000i64;
        let mut wait_marks = HashMap::from([(("claude".into(), "s-fresh".into()), now - 10)]);
        let mut q_marks = HashMap::new();
        let probed = std::cell::Cell::new(false);
        let probe = |_pid: u32| {
            probed.set(true);
            None
        };
        expire_stale_wait_marks_by_screen_truth(&[s], &mut wait_marks, &mut q_marks, now, probe);
        assert!(!probed.get(), "未超窗不做屏读");
        assert_eq!(wait_marks.len(), 1);
    }

    /// **屏读失败**（进程退出/attach 不上）→ 保守保留。
    #[test]
    fn screen_read_failure_keeps_marks() {
        let s = sess("s-dead", 104);
        let now = 1_000_000i64;
        let mut wait_marks = HashMap::from([(("claude".into(), "s-dead".into()), now - 300)]);
        let mut q_marks = HashMap::new();
        let probe = |_pid: u32| None;
        expire_stale_wait_marks_by_screen_truth(&[s], &mut wait_marks, &mut q_marks, now, probe);
        assert_eq!(wait_marks.len(), 1, "屏读失败保守保留");
    }
}
