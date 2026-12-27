//! Antigravity 组合三色灯判态引擎（S05–S09）。
//!
//! 纯函数判定顺序：
//! **有效未决对象 → 活跃执行 → 已证实空闲 → 未知**
//!
//! 硬约束：
//! - 全程不依赖用量账本（关闭用量采集时仍正常判态）；
//! - 保留判定原因与证据时间戳；
//! - 同代实际阻断亮红。普通结束亮绿，未知只留给缺失或互相矛盾的证据；
//! - CLI `Stop` 后进入短过渡窗（覆盖实测 0.3–0.5s），过渡期内不立即报绿完成；
//! - 跨代际或旧回合迟到事件直接丢弃，不复活退出卡、不覆盖新回合。

use super::current::{self, State, Step};
use crate::monitor::antigravity::discovery::{
    summary_state_is_explicitly_idle_or_killed, summary_state_is_running, SummaryRecord,
};
use crate::monitor::antigravity::statusline::StatusLineFrame;
use crate::monitor::hooks::HookEvent;
use crate::session::{ProcessForm, SessionStatus};

/// 默认 CLI Stop 后待核对过渡窗（秒）。
///
/// P0-B 实证：CLI `Stop` 后约 0.3–0.5s 才转 `reviewing`。因事件时间戳与 `now_ts` 均为
/// **整秒精度**（unix seconds），`now_ts - stop_ts <= 1` 会在最坏跨秒边界覆盖 0.3–1.0s
/// 的延迟窗口，避免在过渡窗内过早报绿完成。
pub const DEFAULT_CLI_STOP_GRACE_SECS: i64 = 1;

/// 提取**当前宿主代际内**最大的 `execution_num`。
///
/// 必须先按 `ev.ts >= host_generation_ts` 过滤掉上一代宿主的旧事件，防止上一代
/// `execution_num = 99` 污染当前代际 `execution_num = 5` 导致新回合被误丢弃。
pub fn latest_execution_num_for_generation(
    hooks: &[HookEvent],
    host_generation_ts: i64,
) -> Option<u64> {
    hooks
        .iter()
        .filter(|ev| ev.ts >= host_generation_ts)
        .filter_map(|ev| ev.execution_num)
        .max()
}

/// 默认长静默复查阈值（秒）。超过该阈值只记录复查原因，不直接翻转红/绿灯。
pub const DEFAULT_SILENT_RECHECK_SECS: i64 = 8;

/// 组合判态输入（纯数据）。
#[derive(Debug, Clone)]
pub struct StatusEvalInput<'a> {
    pub form: ProcessForm,
    pub host_alive: bool,
    pub host_generation_ts: i64,
    pub current_execution_num: Option<u64>,
    pub hooks: &'a [HookEvent],
    pub statusline: Option<&'a StatusLineFrame>,
    pub summary: Option<&'a SummaryRecord>,
    pub active_subagent_count: usize,
    pub has_running_subagent: bool,
    pub now_ts: i64,
    pub stop_grace_secs: i64,
    pub silent_recheck_secs: i64,
}

/// 组合判态输出。
#[derive(Debug, Clone, PartialEq)]
pub struct EvaluatedStatus {
    pub status: SessionStatus,
    pub pending_object_id: Option<String>,
    pub status_uncertain: bool,
    pub status_reason: String,
    pub evidence_ts: Option<i64>,
}

pub(crate) fn abnormal_reason(reason: Option<&str>) -> Option<&'static str> {
    match reason {
        Some("ERROR" | "FAILED" | "error") => Some("stop_error"),
        Some(
            "USER_CANCELED" | "USER_CANCELLED" | "CANCELED" | "CANCELLED" | "canceled"
            | "cancelled",
        ) => Some("stop_cancelled"),
        Some("MAX_INVOCATIONS" | "MAX_FORCED_INVOCATIONS" | "MAX_TOKEN_BUDGET_EXCEEDED") => {
            Some("stop_limit")
        }
        Some("INTERRUPTED" | "ABORTED" | "TERMINAL_CUSTOM_HOOK") => Some("stop_interrupted"),
        _ => None,
    }
}

impl EvaluatedStatus {
    pub(crate) fn turn_termination(&self) -> crate::session::TurnTermination {
        use crate::session::TurnTermination;
        match self.status_reason.as_str() {
            "app_completed" | "cli_confirmed_idle" => TurnTermination::Completed,
            "stop_cancelled" | "stop_interrupted" => TurnTermination::Aborted,
            "stop_error" | "stop_limit" => TurnTermination::Failed,
            _ => TurnTermination::Unknown,
        }
    }
}

/// 纯函数：组合 Hook、CLI 状态行、摘要库与宿主活性判定三色灯状态。
pub fn evaluate_status(input: &StatusEvalInput<'_>) -> EvaluatedStatus {
    evaluate_with_step(input, None)
}

pub(crate) fn evaluate_with_step(
    input: &StatusEvalInput<'_>,
    step: Option<&Step>,
) -> EvaluatedStatus {
    // 0) 宿主已退出：迟到 Stop / 残留摘要绝不得产生确定性完成态
    if !input.host_alive {
        return EvaluatedStatus {
            status: SessionStatus::Idle,
            pending_object_id: None,
            status_uncertain: true,
            status_reason: "host_exited".into(),
            evidence_ts: None,
        };
    }

    // 过滤跨代际与旧回合迟到事件
    let mut valid_hooks: Vec<(usize, &HookEvent)> = input
        .hooks
        .iter()
        .enumerate()
        .filter(|(_, ev)| {
            if ev.ts < input.host_generation_ts || ev.ts > input.now_ts {
                return false;
            }
            if let (Some(cur_exec), Some(ev_exec)) = (input.current_execution_num, ev.execution_num)
            {
                if ev_exec < cur_exec {
                    return false;
                }
            }
            true
        })
        .collect();
    valid_hooks.sort_by_key(|(idx, ev)| (ev.ts, *idx));

    let last_hook = valid_hooks.last().map(|(_, ev)| *ev);
    let valid_sl = input.statusline.filter(|sl| {
        input.form == ProcessForm::Cli
            && sl
                .generation_ts
                .is_none_or(|start| start == input.host_generation_ts)
            && (input.host_generation_ts..=input.now_ts).contains(&sl.ts)
            && last_hook.is_none_or(|ev| sl.ts >= ev.ts)
    });
    let summary = input.summary.filter(|row| {
        row.form == input.form
            && row
                .updated_at
                .is_some_and(|ts| (input.host_generation_ts..=input.now_ts).contains(&ts))
    });
    let summary_ts = summary.and_then(|row| row.updated_at);
    // 优先保留仍有依据的待办。摘要 IDLE 可能同时对应计划待审，但明确终止或
    // 已更新的 IDLE 与旧 working 互相矛盾，不能靠无新帧持续宣称运行。
    let valid_sl = valid_sl.filter(|sl| {
        !summary.is_some_and(|rec| {
            // 晚到的同回合 IDLE 可印证已有空闲帧。新输入和终止优先于旧帧，
            // 仅摘要本身不能把未知变为空闲，也不擦掉工具待确认和子任务。
            let later = rec.updated_at.is_some_and(|ts| ts > sl.ts);
            let compatible = rec.conversation_id == sl.conversation_id
                && rec.last_user_input_ts.is_none_or(|ts| ts <= sl.ts)
                && sl.generation_ts == Some(input.host_generation_ts);
            rec.last_user_input_ts.is_some_and(|ts| ts > sl.ts)
                || (later
                    && (rec.killed == Some(true)
                        || (summary_state_is_explicitly_idle_or_killed(rec)
                            && sl.status.as_deref() != Some("reviewing")
                            && !matches!(sl.status.as_deref(),Some("idle") if compatible)
                            && sl.tool_confirmation_pending != Some(true)
                            && sl.has_running_subagent != Some(true)
                            && !sl.task_count.is_some_and(|n| n > 0))))
        })
    });
    let sl_state = valid_sl
        .and_then(|s| s.status.as_deref())
        .unwrap_or_default();
    let blocked = |reason: &str, ts: i64, pending_object_id: Option<String>| EvaluatedStatus {
        status: SessionStatus::Waiting,
        pending_object_id,
        status_uncertain: false,
        status_reason: reason.to_owned(),
        evidence_ts: Some(ts),
    };
    // 已完成的工具回执和后续回合优先于旧步骤。待办只使用原工具真实对象标识。
    let step = step.filter(|step| {
        (input.host_generation_ts..=input.now_ts).contains(&step.ts)
            // 原生库步骤已在按根定向查询时限定预算。重复过滤会遗漏长静默活窗上的待办。
            && (step.native || super::discovery::in_board_window(step.ts, input.now_ts))
            && last_hook.is_none_or(|ev| {
                if ev.event == "PostToolUse"
                    && (ev.step_idx == Some(step.idx)
                        || (step.call_id.is_some() && ev.tool_call_id == step.call_id))
                {
                    return false;
                }
                if step.native && step.state.pending() {
                    return !((ev.event == "SessionStart"
                        || (ev.event == "Stop"
                            && abnormal_reason(ev.termination_reason.as_deref()).is_some()))
                        && ev.ts > step.ts);
                }
                if ev.step_idx.is_some_and(|idx| idx > step.idx) {
                    return false;
                }
                ev.ts <= step.ts
                    || ev.step_idx.is_some_and(|idx| idx < step.idx)
                    || (ev.event == "Stop"
                        && step.state.pending()
                        && ev.fully_idle == Some(true)
                        && matches!(
                            ev.termination_reason.as_deref(),
                            None | Some("NO_TOOL_CALL" | "completed")
                        ))
            })
            && valid_sl.is_none_or(|sl| {
                (step.native && step.state.pending())
                    || sl.ts <= step.ts
                    || !matches!(sl_state, "idle" | "working" | "running")
            })
    });
    // 1) 有效未决对象。状态行的布尔标志不是对象 ID，不从会话 ID 合成。
    if let Some(sl) = valid_sl {
        let plan =
            sl_state.eq_ignore_ascii_case("reviewing") && sl.cycle_mode.as_deref() == Some("plan");
        let confirm = sl.tool_confirmation_pending == Some(true);
        if plan || confirm {
            let pending_object_id = step
                .filter(|s| s.state.pending())
                .and_then(|s| s.call_id.clone())
                .or_else(|| {
                    last_hook
                        .filter(|ev| {
                            confirm && matches!(ev.event.as_str(), "PreToolUse" | "PreInvocation")
                        })
                        .and_then(|ev| ev.tool_call_id.clone())
                        .filter(|id| !id.is_empty())
                });
            return EvaluatedStatus {
                status: SessionStatus::Waiting,
                pending_object_id,
                status_uncertain: false,
                status_reason: if plan {
                    "plan_reviewing"
                } else {
                    "tool_confirmation_pending"
                }
                .into(),
                evidence_ts: Some(sl.ts),
            };
        }
    }

    if let Some(sl) = valid_sl.filter(|_| sl_state.eq_ignore_ascii_case("error")) {
        return blocked("stop_error", sl.ts, None);
    }
    if let Some(row) = summary {
        let ts = row.updated_at.unwrap_or_default();
        if last_hook.is_none_or(|ev| ev.ts <= ts)
            && valid_sl.is_none_or(|sl| sl.ts <= ts)
            && step.is_none_or(|s| s.ts <= ts)
        {
            let state = if row.killed == Some(true) {
                State::Interrupted
            } else {
                current::classify(row.run_state.as_deref().unwrap_or_default(), "", None)
            };
            if let Some(reason) = state.reason() {
                return blocked(
                    reason,
                    ts,
                    step.filter(|s| s.state.pending())
                        .and_then(|s| s.call_id.clone()),
                );
            }
        }
    }
    if let Some(step) = step.filter(|s| s.state.pending()) {
        return blocked(
            step.state.reason().unwrap_or("waiting_for_user"),
            step.ts,
            step.call_id.clone(),
        );
    }
    // 正式失败、人工取消或预算中断都需要用户处理。不能被同拍 RUNNING 或
    // continuationActive 掩盖。后者只表示本轮是已发生的续跑。
    if let Some(ev) = last_hook.filter(|ev| ev.event == "Stop") {
        let reason = abnormal_reason(ev.termination_reason.as_deref());
        if let Some(why) = reason {
            let restarted = step
                .is_some_and(|s| s.ts > ev.ts && matches!(s.state, State::Running | State::Done))
                || valid_sl.is_some_and(|s| {
                    s.ts > ev.ts && matches!(sl_state, "working" | "running" | "tool_use")
                });
            if !restarted {
                return blocked(why, ev.ts, None);
            }
        }
    }
    if let Some(step) = step {
        if let Some(why) = step.state.reason() {
            return blocked(why, step.ts, None);
        }
    }
    // 2) 活跃执行（黄灯 Processing）
    let sl_subagent_running = valid_sl.and_then(|s| s.has_running_subagent) == Some(true);
    if input.has_running_subagent
        || input.active_subagent_count > 0
        || sl_subagent_running
        || valid_sl
            .and_then(|s| s.task_count)
            .is_some_and(|count| count > 0)
    {
        return EvaluatedStatus {
            status: SessionStatus::Processing,
            pending_object_id: None,
            status_uncertain: false,
            status_reason: "subagent_running".into(),
            evidence_ts: last_hook.map(|ev| ev.ts).or_else(|| valid_sl.map(|s| s.ts)),
        };
    }

    let processing = |reason: &str, ts: i64| EvaluatedStatus {
        status: SessionStatus::Processing,
        pending_object_id: None,
        status_uncertain: false,
        status_reason: reason.into(),
        evidence_ts: Some(ts),
    };
    let active_reason = |ts, normal| {
        if input.now_ts.saturating_sub(ts) >= input.silent_recheck_secs {
            "silent_tool_recheck_needed"
        } else {
            normal
        }
    };
    if step.is_some_and(|s| {
        s.state == State::Running
            && !last_hook.is_some_and(|ev| ev.event == "Stop" && ev.ts >= s.ts)
            && !summary.is_some_and(|r| {
                summary_state_is_explicitly_idle_or_killed(r)
                    && r.updated_at.is_some_and(|ts| ts >= s.ts)
            })
    }) {
        return processing("native_step_running", step.unwrap().ts);
    }
    if let Some(sl) = valid_sl {
        if sl_state.eq_ignore_ascii_case("tool_use") {
            return processing("tool_use_without_confirmation_flag", sl.ts);
        }
        if sl_state.eq_ignore_ascii_case("working") || sl_state.eq_ignore_ascii_case("running") {
            return processing(active_reason(sl.ts, "statusline_working"), sl.ts);
        }
    }
    // 两端摘要都可能先于 Hook 到达。只消费本代新证据，同秒 Stop 优先。
    // RUNNING/1 兼容等待和执行，仅表示仍忙，不能推断待办或完成。
    if let Some(ts) = summary_ts {
        if summary.is_some_and(summary_state_is_running)
            && last_hook.is_none_or(|ev| ev.ts < ts)
            && valid_sl.is_none_or(|sl| sl.ts <= ts)
        {
            return processing("summary_running", ts);
        }
    }
    if let Some(ev) = last_hook {
        match ev.event.as_str() {
            "Stop" if ev.fully_idle == Some(false) => {
                return processing("stop_not_fully_idle", ev.ts);
            }
            "SessionStart" | "PreInvocation" | "PostInvocation" | "PreToolUse" | "PostToolUse" => {
                let newer_idle = (summary_ts.is_some_and(|ts| ts > ev.ts)
                    && summary.is_some_and(summary_state_is_explicitly_idle_or_killed))
                    || (valid_sl.is_some_and(|sl| sl.ts > ev.ts)
                        && sl_state.eq_ignore_ascii_case("idle"));
                if !newer_idle {
                    let reason = if ev.event == "PostInvocation" {
                        "post_invocation_turn_active"
                    } else {
                        "active_hook_event"
                    };
                    return processing(active_reason(ev.ts, reason), ev.ts);
                }
            }
            _ => {}
        }
    }

    // 3) 正常 Stop 或活卡上的明确空闲。没有未决对象时 App 按三色约定亮绿。
    let idle = |reason: &str, ts: i64| EvaluatedStatus {
        status: SessionStatus::Idle,
        pending_object_id: None,
        status_uncertain: false,
        status_reason: reason.into(),
        evidence_ts: Some(ts),
    };
    if let Some(ev) = last_hook.filter(|ev| ev.event == "Stop") {
        if ev.termination_reason.as_deref().is_some_and(|s| {
            !matches!(
                s,
                "NO_TOOL_CALL" | "completed" | "COMPLETED" | "TERMINAL_STEP_TYPE"
            )
        }) {
            return EvaluatedStatus {
                status: SessionStatus::Idle,
                pending_object_id: None,
                status_uncertain: true,
                status_reason: "stop_unrecognized".into(),
                evidence_ts: Some(ev.ts),
            };
        }
        if ev.fully_idle == Some(true) {
            if input.form == ProcessForm::App {
                return idle("app_completed", ev.ts);
            }
            if input.now_ts.saturating_sub(ev.ts) > input.stop_grace_secs
                && (sl_state.eq_ignore_ascii_case("idle")
                    || summary.is_some_and(|s| {
                        s.updated_at >= Some(ev.ts) && summary_state_is_explicitly_idle_or_killed(s)
                    }))
            {
                return idle("cli_confirmed_idle", ev.ts);
            }
            return EvaluatedStatus {
                status: SessionStatus::Processing,
                pending_object_id: None,
                status_uncertain: true,
                status_reason: "cli_stop_pending_recheck".into(),
                evidence_ts: Some(ev.ts),
            };
        }
    }
    if let Some(row) =
        summary.filter(|s| s.killed != Some(true) && summary_state_is_explicitly_idle_or_killed(s))
    {
        let ts = row.updated_at.unwrap_or_default();
        if input.form == ProcessForm::App && last_hook.is_none_or(|e| e.ts <= ts) {
            return idle("app_confirmed_idle", ts);
        }
    }
    if let Some(sl) = valid_sl.filter(|_| sl_state.eq_ignore_ascii_case("idle")) {
        if input.now_ts.saturating_sub(sl.ts) > input.stop_grace_secs
            && last_hook.is_none_or(|e| e.ts <= sl.ts)
        {
            return idle("cli_idle_frame", sl.ts);
        }
    }

    // 4) 未知（保守标记 status_uncertain=true）
    let evidence_ts = last_hook
        .map(|ev| ev.ts)
        .max(valid_sl.map(|s| s.ts))
        .max(summary_ts);
    EvaluatedStatus {
        status: SessionStatus::Idle,
        pending_object_id: None,
        status_uncertain: true,
        status_reason: "unknown_insufficient_signals".into(),
        evidence_ts,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(
        event: &str,
        ts: i64,
        fully_idle: Option<bool>,
        continuation_active: Option<bool>,
        execution_num: Option<u64>,
        tool_call_id: Option<&str>,
    ) -> HookEvent {
        HookEvent {
            event: event.into(),
            ts,
            last_event_at: format!("{ts}"),
            session_id: "conv-1".into(),
            conversation_id: Some("conv-1".into()),
            root_conversation_id: Some("conv-1".into()),
            fully_idle,
            continuation_active,
            execution_num,
            tool_call_id: tool_call_id.map(ToOwned::to_owned),
            ..Default::default()
        }
    }

    fn sl(
        status: &str,
        cycle_mode: Option<&str>,
        artifact_count: Option<u64>,
        tool_confirmation_pending: Option<bool>,
        ts: i64,
        gen_ts: Option<i64>,
    ) -> StatusLineFrame {
        StatusLineFrame {
            conversation_id: "conv-1".into(),
            status: Some(status.into()),
            cycle_mode: cycle_mode.map(ToOwned::to_owned),
            artifact_count,
            tool_confirmation_pending,
            task_count: None,
            has_running_subagent: None,
            ts,
            generation_ts: gen_ts,
        }
    }

    fn summary(run_state: &str, not_fully_idle: bool, updated_at: i64) -> SummaryRecord {
        SummaryRecord {
            form: ProcessForm::App,
            conversation_id: "conv-1".into(),
            root_conversation_id: Some("conv-1".into()),
            title: None,
            project_path: None,
            run_state: Some(run_state.into()),
            not_fully_idle: Some(not_fully_idle),
            killed: Some(false),
            app_data_dir: None,
            artifact_count: None,
            last_user_input_ts: None,
            updated_at: Some(updated_at),
        }
    }

    #[test]
    fn agy_p2_status_replay() {
        let gen = 1_700_000_000;

        // 场景 1：SessionStart -> PreInvocation -> PostInvocation（仅结束一次模型调用，保持黄灯不转绿）
        let s1 = evaluate_status(&StatusEvalInput {
            form: ProcessForm::Cli,
            host_alive: true,
            host_generation_ts: gen,
            current_execution_num: Some(1),
            hooks: &[
                ev("SessionStart", gen + 1, None, None, Some(1), None),
                ev("PreInvocation", gen + 2, None, None, Some(1), None),
                ev("PostInvocation", gen + 3, None, None, Some(1), None),
            ],
            statusline: None,
            summary: None,
            active_subagent_count: 0,
            has_running_subagent: false,
            now_ts: gen + 4,
            stop_grace_secs: DEFAULT_CLI_STOP_GRACE_SECS,
            silent_recheck_secs: DEFAULT_SILENT_RECHECK_SECS,
        });
        assert_eq!(
            s1.status,
            SessionStatus::Processing,
            "PostInvocation 不得转绿"
        );
        assert!(!s1.status_uncertain);

        // 场景 2：长静默工具（8–12s 无新事件、无未决对象）保持黄灯，静默超时只触发复查不直接判红/绿
        let s2 = evaluate_status(&StatusEvalInput {
            form: ProcessForm::Cli,
            host_alive: true,
            host_generation_ts: gen,
            current_execution_num: Some(1),
            hooks: &[ev("PreInvocation", gen + 1, None, None, Some(1), None)],
            statusline: Some(&sl("working", Some("auto"), None, None, gen + 1, Some(gen))),
            summary: None,
            active_subagent_count: 0,
            has_running_subagent: false,
            now_ts: gen + 13,
            stop_grace_secs: DEFAULT_CLI_STOP_GRACE_SECS,
            silent_recheck_secs: DEFAULT_SILENT_RECHECK_SECS,
        });
        assert_eq!(
            s2.status,
            SessionStatus::Processing,
            "长静默工具必须保持黄灯"
        );
        assert!(
            s2.status_reason.contains("recheck"),
            "静默超时应标记触发复查而非直接判红/绿"
        );

        // 场景 3：Windows TUI 自然确认 tool_use + tool_confirmation_pending=true -> 红灯，解除后恢复
        let s3_red = evaluate_status(&StatusEvalInput {
            form: ProcessForm::Cli,
            host_alive: true,
            host_generation_ts: gen,
            current_execution_num: Some(1),
            hooks: &[ev(
                "PreInvocation",
                gen + 1,
                None,
                None,
                Some(1),
                Some("call-confirm-1"),
            )],
            statusline: Some(&sl(
                "tool_use",
                Some("auto"),
                None,
                Some(true),
                gen + 2,
                Some(gen),
            )),
            summary: None,
            active_subagent_count: 0,
            has_running_subagent: false,
            now_ts: gen + 5,
            stop_grace_secs: DEFAULT_CLI_STOP_GRACE_SECS,
            silent_recheck_secs: DEFAULT_SILENT_RECHECK_SECS,
        });
        assert_eq!(s3_red.status, SessionStatus::Waiting);
        assert!(s3_red.pending_object_id.is_some());

        let s3_clear = evaluate_status(&StatusEvalInput {
            form: ProcessForm::Cli,
            host_alive: true,
            host_generation_ts: gen,
            current_execution_num: Some(1),
            hooks: &[
                ev(
                    "PreInvocation",
                    gen + 1,
                    None,
                    None,
                    Some(1),
                    Some("call-confirm-1"),
                ),
                ev("Stop", gen + 6, Some(true), Some(false), Some(1), None),
            ],
            statusline: Some(&sl(
                "idle",
                Some("auto"),
                None,
                Some(false),
                gen + 7,
                Some(gen),
            )),
            summary: None,
            active_subagent_count: 0,
            has_running_subagent: false,
            now_ts: gen + 10,
            stop_grace_secs: DEFAULT_CLI_STOP_GRACE_SECS,
            silent_recheck_secs: DEFAULT_SILENT_RECHECK_SECS,
        });
        assert_eq!(s3_clear.status, SessionStatus::Idle);
        assert!(s3_clear.pending_object_id.is_none());

        // 场景 4：Mac/Win TUI tool_use 但无确认标志（含提问 266s）不凭单一 tool_use 猜问答类型
        let s4 = evaluate_status(&StatusEvalInput {
            form: ProcessForm::Cli,
            host_alive: true,
            host_generation_ts: gen,
            current_execution_num: Some(1),
            hooks: &[ev("PreInvocation", gen + 1, None, None, Some(1), None)],
            statusline: Some(&sl(
                "tool_use",
                Some("auto"),
                None,
                None,
                gen + 2,
                Some(gen),
            )),
            summary: None,
            active_subagent_count: 0,
            has_running_subagent: false,
            now_ts: gen + 266,
            stop_grace_secs: DEFAULT_CLI_STOP_GRACE_SECS,
            silent_recheck_secs: DEFAULT_SILENT_RECHECK_SECS,
        });
        assert_eq!(
            s4.status,
            SessionStatus::Processing,
            "无确认标志的 tool_use 不得误猜红灯"
        );
        assert!(s4.pending_object_id.is_none());

        // 场景 5：两端 TUI 计划审核：Stop 后短过渡窗不立即报绿；命中 reviewing 判红；旧产物普通完成判绿
        let s5_grace = evaluate_status(&StatusEvalInput {
            form: ProcessForm::Cli,
            host_alive: true,
            host_generation_ts: gen,
            current_execution_num: Some(1),
            hooks: &[ev("Stop", gen + 10, Some(true), Some(false), Some(1), None)],
            statusline: Some(&sl(
                "idle",
                Some("plan"),
                Some(1),
                None,
                gen + 10,
                Some(gen),
            )),
            summary: None,
            active_subagent_count: 0,
            has_running_subagent: false,
            now_ts: gen + 10, // 刚 Stop，0.3–0.5s 过渡窗内
            stop_grace_secs: DEFAULT_CLI_STOP_GRACE_SECS,
            silent_recheck_secs: DEFAULT_SILENT_RECHECK_SECS,
        });
        assert_ne!(
            s5_grace.status,
            SessionStatus::Idle,
            "CLI Stop 过渡窗内不得立即报绿完成"
        );
        assert!(s5_grace.status_uncertain);

        let s5_review = evaluate_status(&StatusEvalInput {
            form: ProcessForm::Cli,
            host_alive: true,
            host_generation_ts: gen,
            current_execution_num: Some(1),
            hooks: &[ev("Stop", gen + 10, Some(true), Some(false), Some(1), None)],
            statusline: Some(&sl(
                "reviewing",
                Some("plan"),
                Some(1),
                None,
                gen + 11,
                Some(gen),
            )),
            summary: None,
            active_subagent_count: 0,
            has_running_subagent: false,
            now_ts: gen + 11,
            stop_grace_secs: DEFAULT_CLI_STOP_GRACE_SECS,
            silent_recheck_secs: DEFAULT_SILENT_RECHECK_SECS,
        });
        assert_eq!(
            s5_review.status,
            SessionStatus::Waiting,
            "命中 reviewing + plan 必须判红"
        );
        assert!(
            s5_review.pending_object_id.is_none(),
            "仅有状态帧不能合成计划 ID"
        );

        let s5_done_with_artifacts = evaluate_status(&StatusEvalInput {
            form: ProcessForm::Cli,
            host_alive: true,
            host_generation_ts: gen,
            current_execution_num: Some(1),
            hooks: &[ev("Stop", gen + 10, Some(true), Some(false), Some(1), None)],
            statusline: Some(&sl(
                "idle",
                Some("auto"),
                Some(2),
                None,
                gen + 12,
                Some(gen),
            )),
            summary: None,
            active_subagent_count: 0,
            has_running_subagent: false,
            now_ts: gen + 15,
            stop_grace_secs: DEFAULT_CLI_STOP_GRACE_SECS,
            silent_recheck_secs: DEFAULT_SILENT_RECHECK_SECS,
        });
        assert_eq!(
            s5_done_with_artifacts.status,
            SessionStatus::Idle,
            "旧产物在场但普通完成应判绿"
        );
        assert!(!s5_done_with_artifacts.status_uncertain);

        // 场景 6：Windows TUI 主 idle + 子 running（Stop(false) -> 子 Stop(true) -> 主 Stop(true)）
        let s6_busy = evaluate_status(&StatusEvalInput {
            form: ProcessForm::Cli,
            host_alive: true,
            host_generation_ts: gen,
            current_execution_num: Some(2),
            hooks: &[ev("Stop", gen + 20, Some(false), Some(true), Some(2), None)],
            statusline: Some(&sl("idle", Some("auto"), None, None, gen + 20, Some(gen))),
            summary: None,
            active_subagent_count: 1,
            has_running_subagent: true,
            now_ts: gen + 25,
            stop_grace_secs: DEFAULT_CLI_STOP_GRACE_SECS,
            silent_recheck_secs: DEFAULT_SILENT_RECHECK_SECS,
        });
        assert_eq!(
            s6_busy.status,
            SessionStatus::Processing,
            "子忙期间主卡必须保持黄灯"
        );

        let s6_done = evaluate_status(&StatusEvalInput {
            form: ProcessForm::Cli,
            host_alive: true,
            host_generation_ts: gen,
            current_execution_num: Some(2),
            hooks: &[
                ev("Stop", gen + 20, Some(false), Some(true), Some(2), None),
                ev("Stop", gen + 39, Some(true), Some(false), Some(2), None),
            ],
            statusline: Some(&sl("idle", Some("auto"), None, None, gen + 39, Some(gen))),
            summary: None,
            active_subagent_count: 0,
            has_running_subagent: false,
            now_ts: gen + 42,
            stop_grace_secs: DEFAULT_CLI_STOP_GRACE_SECS,
            silent_recheck_secs: DEFAULT_SILENT_RECHECK_SECS,
        });
        assert_eq!(s6_done.status, SessionStatus::Idle, "子主均停才转绿");

        // 场景 7：没有实际待办证据时，App 正常结束转绿。
        let s7_app = evaluate_status(&StatusEvalInput {
            form: ProcessForm::App,
            host_alive: true,
            host_generation_ts: gen,
            current_execution_num: Some(1),
            hooks: &[ev("Stop", gen + 50, Some(true), Some(false), Some(1), None)],
            statusline: None,
            summary: Some(&summary("IDLE", false, gen + 50)),
            active_subagent_count: 0,
            has_running_subagent: false,
            now_ts: gen + 60,
            stop_grace_secs: DEFAULT_CLI_STOP_GRACE_SECS,
            silent_recheck_secs: DEFAULT_SILENT_RECHECK_SECS,
        });
        assert_eq!(s7_app.status, SessionStatus::Idle);
        assert!(!s7_app.status_uncertain, "普通完成应按三色约定转绿");

        // 场景 8：强退后迟到旧 Stop / 跨代旧 Hook 重放 -> 按实例代际与回合丢弃
        let s8_dead = evaluate_status(&StatusEvalInput {
            form: ProcessForm::App,
            host_alive: false,
            host_generation_ts: gen,
            current_execution_num: Some(1),
            hooks: &[ev(
                "Stop",
                gen + 100,
                Some(true),
                Some(false),
                Some(1),
                None,
            )],
            statusline: None,
            summary: Some(&summary("IDLE", false, gen + 99)),
            active_subagent_count: 0,
            has_running_subagent: false,
            now_ts: gen + 101,
            stop_grace_secs: DEFAULT_CLI_STOP_GRACE_SECS,
            silent_recheck_secs: DEFAULT_SILENT_RECHECK_SECS,
        });
        assert!(
            s8_dead.status_uncertain,
            "宿主已退出后迟到 Stop 不得产生确定完成态"
        );
        assert_eq!(s8_dead.status_reason, "host_exited");

        let s8_stale_gen_and_turn = evaluate_status(&StatusEvalInput {
            form: ProcessForm::Cli,
            host_alive: true,
            host_generation_ts: gen + 200,
            current_execution_num: Some(5),
            hooks: &[
                // 上一代宿主迟到的 Stop
                ev("Stop", gen + 150, Some(true), Some(false), Some(99), None),
                // 同代但旧回合迟到的 Stop
                ev("Stop", gen + 210, Some(true), Some(false), Some(4), None),
                // 当前新回合的活跃事件
                ev("PreInvocation", gen + 215, None, None, Some(5), None),
            ],
            statusline: None,
            summary: None,
            active_subagent_count: 0,
            has_running_subagent: false,
            now_ts: gen + 216,
            stop_grace_secs: DEFAULT_CLI_STOP_GRACE_SECS,
            silent_recheck_secs: DEFAULT_SILENT_RECHECK_SECS,
        });
        assert_eq!(
            s8_stale_gen_and_turn.status,
            SessionStatus::Processing,
            "跨代或旧回合迟到 Stop 必须丢弃，不得覆盖新回合黄灯"
        );
    }

    #[test]
    fn agy_p2_abnormal_stop_preserves_a_safe_reason_even_with_idle_evidence() {
        for form in [ProcessForm::App, ProcessForm::Cli] {
            for (termination, category) in [
                ("ERROR", "stop_error"),
                ("USER_CANCELLED", "stop_cancelled"),
                ("USER_CANCELED", "stop_cancelled"),
                ("MAX_TOKEN_BUDGET_EXCEEDED", "stop_limit"),
                ("unrecognized PRIVATE", "stop_unrecognized"),
            ] {
                let mut stop = ev("Stop", 101, Some(true), Some(false), None, None);
                stop.termination_reason = Some(termination.into());
                let evaluated = evaluate_status(&StatusEvalInput {
                    form,
                    host_alive: true,
                    host_generation_ts: 100,
                    current_execution_num: None,
                    hooks: &[stop],
                    statusline: Some(&sl("idle", None, None, None, 102, Some(100))),
                    summary: None,
                    active_subagent_count: 0,
                    has_running_subagent: false,
                    now_ts: 120,
                    stop_grace_secs: DEFAULT_CLI_STOP_GRACE_SECS,
                    silent_recheck_secs: DEFAULT_SILENT_RECHECK_SECS,
                });
                assert_eq!(evaluated.status_uncertain, category == "stop_unrecognized");
                if !evaluated.status_uncertain {
                    assert_eq!(evaluated.status, SessionStatus::Waiting);
                }
                assert_eq!(evaluated.status_reason, category);
                assert_eq!(evaluated.evidence_ts, Some(101));
            }
        }
    }

    /// M2 回归：上一代宿主（ts < host_gen）携带 execution_num=99 时，
    /// 不得污染当前代际（ts >= host_gen）execution_num=5 的计算，导致新回合被误丢弃。
    #[test]
    fn agy_p2_cross_gen_exec_num_no_pollution() {
        let host_gen = 1_700_000_200;
        let hooks = [
            ev(
                "Stop",
                host_gen - 50,
                Some(true),
                Some(false),
                Some(99),
                None,
            ),
            ev("PreInvocation", host_gen + 10, None, None, Some(5), None),
        ];
        let exec_num = latest_execution_num_for_generation(&hooks, host_gen);
        assert_eq!(
            exec_num,
            Some(5),
            "计算 current_execution_num 前必须先过滤跨代际旧事件"
        );
        let evaluated = evaluate_status(&StatusEvalInput {
            form: ProcessForm::Cli,
            host_alive: true,
            host_generation_ts: host_gen,
            current_execution_num: exec_num,
            hooks: &hooks,
            statusline: None,
            summary: None,
            active_subagent_count: 0,
            has_running_subagent: false,
            now_ts: host_gen + 11,
            stop_grace_secs: DEFAULT_CLI_STOP_GRACE_SECS,
            silent_recheck_secs: DEFAULT_SILENT_RECHECK_SECS,
        });
        assert_eq!(evaluated.status, SessionStatus::Processing);
        assert!(!evaluated.status_uncertain);
    }

    /// C3 回归：statusLine subagents 携带 running 子任务时主卡保持黄灯 Processing。
    #[test]
    fn agy_p2_statusline_subagent_running_keeps_processing() {
        let gen = 1_700_000_000;
        let mut frame = sl("idle", Some("auto"), None, None, gen + 5, Some(gen));
        frame.has_running_subagent = Some(true);
        let evaluated = evaluate_status(&StatusEvalInput {
            form: ProcessForm::Cli,
            host_alive: true,
            host_generation_ts: gen,
            current_execution_num: None,
            hooks: &[],
            statusline: Some(&frame),
            summary: None,
            active_subagent_count: 0,
            has_running_subagent: false,
            now_ts: gen + 6,
            stop_grace_secs: DEFAULT_CLI_STOP_GRACE_SECS,
            silent_recheck_secs: DEFAULT_SILENT_RECHECK_SECS,
        });
        assert_eq!(evaluated.status, SessionStatus::Processing);
        assert_eq!(evaluated.status_reason, "subagent_running");
    }

    #[test]
    fn agy_p2_summary_running_without_hook_and_stop_precedence() {
        let gen = 1_700_000_000;
        let check = |record: &SummaryRecord, hooks: &[HookEvent]| {
            evaluate_status(&StatusEvalInput {
                form: ProcessForm::App,
                host_alive: true,
                host_generation_ts: gen,
                current_execution_num: None,
                hooks,
                statusline: None,
                summary: Some(record),
                active_subagent_count: 0,
                has_running_subagent: false,
                now_ts: gen + 100,
                stop_grace_secs: DEFAULT_CLI_STOP_GRACE_SECS,
                silent_recheck_secs: DEFAULT_SILENT_RECHECK_SECS,
            })
        };
        for record in [
            summary("CASCADE_RUN_STATUS_RUNNING", false, gen + 10),
            summary("IDLE", true, gen + 10),
        ] {
            let running = check(&record, &[]);
            assert_eq!(running.status, SessionStatus::Processing);
            assert!(!running.status_uncertain);
            assert_eq!(running.evidence_ts, Some(gen + 10));
            let stop = ev("Stop", gen + 10, Some(true), None, None, None);
            let stopped = check(&record, &[stop]);
            assert!(
                !stopped.status_uncertain,
                "同秒正常 Stop 优先于滞后的运行摘要"
            );
            assert_eq!(stopped.status, SessionStatus::Idle);
            let mut killed = record.clone();
            killed.killed = Some(true);
            assert_eq!(check(&killed, &[]).status, SessionStatus::Waiting);
        }
        assert!(check(&summary("RUNNING", true, gen - 1), &[]).status_uncertain);
        assert!(!check(&summary("IDLE", false, gen + 15), &[]).status_uncertain);
        let stale = ev("PreInvocation", gen + 10, None, None, None, None);
        assert!(!check(&summary("IDLE", false, gen + 15), &[stale]).status_uncertain);
        let stop = ev("Stop", gen + 10, Some(true), None, None, None);
        assert_eq!(
            check(&summary("RUNNING", false, gen + 15), &[stop]).status,
            SessionStatus::Processing
        );
    }

    #[test]
    fn agy_p2_live_waiting_survives_idle_and_unrelated_events_until_resolved() {
        let native = Step {
            native: true,
            user_input: false,
            idx: 9,
            ts: 100,
            state: State::Approval,
            call_id: Some("A".into()),
        };
        let check = |hook: HookEvent, state: &str, step: &Step| {
            evaluate_with_step(
                &StatusEvalInput {
                    form: ProcessForm::Cli,
                    host_alive: true,
                    host_generation_ts: 90,
                    current_execution_num: None,
                    hooks: &[hook],
                    statusline: Some(&sl(state, None, None, None, 102, Some(90))),
                    summary: None,
                    active_subagent_count: 0,
                    has_running_subagent: false,
                    now_ts: 105,
                    stop_grace_secs: DEFAULT_CLI_STOP_GRACE_SECS,
                    silent_recheck_secs: DEFAULT_SILENT_RECHECK_SECS,
                },
                Some(step),
            )
        };
        for label in ["idle", "working"] {
            for hook in [
                ev("Stop", 101, Some(true), None, None, None),
                ev("PostInvocation", 101, None, None, None, None),
            ] {
                let current = check(hook, label, &native);
                assert_eq!(current.status, SessionStatus::Waiting);
                assert_eq!(current.pending_object_id.as_deref(), Some("A"));
            }
        }
        let done = check(
            ev("PostToolUse", 101, None, None, None, Some("A")),
            "working",
            &native,
        );
        assert_eq!(done.status, SessionStatus::Processing);
        let done = check(
            ev("Stop", 101, Some(true), None, None, None),
            "idle",
            &Step {
                state: State::Done,
                ..native
            },
        );
        assert_eq!(done.status, SessionStatus::Idle);
        assert!(!done.status_uncertain);
    }

    #[test]
    fn agy_p2_new_idle_summary_supersedes_old_working_frame() {
        let mut record = summary("IDLE", false, 120);
        record.form = ProcessForm::Cli;
        let result = evaluate_status(&StatusEvalInput {
            form: ProcessForm::Cli,
            host_alive: true,
            host_generation_ts: 100,
            current_execution_num: None,
            hooks: &[],
            statusline: Some(&sl("working", None, None, None, 110, Some(100))),
            summary: Some(&record),
            active_subagent_count: 0,
            has_running_subagent: false,
            now_ts: 130,
            stop_grace_secs: DEFAULT_CLI_STOP_GRACE_SECS,
            silent_recheck_secs: DEFAULT_SILENT_RECHECK_SECS,
        });
        assert!(result.status_uncertain);
        assert_eq!(result.evidence_ts, Some(120));
    }
}
