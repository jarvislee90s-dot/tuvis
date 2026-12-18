//! 任务 11-C：极窄 Stop 终止回合 + 自然语言逃生闭环编排。
//!
//! - 统一路由优先级：`desktop_ipc`（IPC interrupt 有效）→ `narrow_ui_stop`
//!   （`desktop_native_queue` 且目标线程忙或有待决卡且唯一 Stop 可达）→ `none`。
//! - 点击前必须落盘 `set_queue_pauses(key, "interrupt_pending", &pause_token, ...)`。
//! - 单次触发、零自动重试。
//! - 落盘核验（有界 7 秒窗口）：仅 `AbortedMarker` AND `Idle` 且无未配对
//!   `request_user_input` 判为 `interrupted`（保留暂停令牌，避免旧队列自动抢发）；
//!   其余一律返回 `uncertain`，且不清除 `compat_outstanding`。

use serde::Serialize;

use crate::services::codex_desktop_stop::{StopLocateStatus, StopPressOutcome};

/// 落盘核验有界窗口（7 秒，落在任务书 6–8s 要求内）。
pub const VERIFY_TIMEOUT_MS: u64 = 7_000;
/// 落盘核验轮询间隔。
pub const VERIFY_POLL_INTERVAL_MS: u64 = 250;

/// `stopEscape.channel` 枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StopEscapeChannel {
    DesktopIpc,
    NarrowUiStop,
    None,
}

/// 下发给 `GET /session-send-info` 与 `GET /codex/thread` 的只读逃生能力字段。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StopEscapeInfo {
    pub available: bool,
    pub channel: StopEscapeChannel,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<String>,
    pub requires_ax_permission: bool,
}

impl StopEscapeInfo {
    pub fn desktop_ipc() -> Self {
        Self {
            available: true,
            channel: StopEscapeChannel::DesktopIpc,
            reason_code: None,
            requires_ax_permission: false,
        }
    }

    pub fn narrow_ui_ready() -> Self {
        Self {
            available: true,
            channel: StopEscapeChannel::NarrowUiStop,
            reason_code: None,
            requires_ax_permission: false,
        }
    }

    pub fn unavailable(reason_code: impl Into<String>, requires_ax_permission: bool) -> Self {
        Self {
            available: false,
            channel: StopEscapeChannel::None,
            reason_code: Some(reason_code.into()),
            requires_ax_permission,
        }
    }
}

/// 纯函数路由裁决：`desktop_ipc` 优先于 `narrow_ui_stop`。
pub fn resolve_stop_escape(
    desktop_ipc_interrupt_capable: bool,
    on_native_queue: bool,
    target_busy_or_pending: bool,
    locate_status: Option<StopLocateStatus>,
) -> StopEscapeInfo {
    if desktop_ipc_interrupt_capable {
        return StopEscapeInfo::desktop_ipc();
    }
    if !on_native_queue {
        return StopEscapeInfo::unavailable("interrupt_unavailable", false);
    }
    if !target_busy_or_pending {
        return StopEscapeInfo::unavailable("no_active_turn", false);
    }
    match locate_status.unwrap_or(StopLocateStatus::Unavailable) {
        StopLocateStatus::Ready => StopEscapeInfo::narrow_ui_ready(),
        StopLocateStatus::AxPermissionRequired => {
            StopEscapeInfo::unavailable("ax_permission_required", true)
        }
        other => StopEscapeInfo::unavailable(other.reason_code().unwrap_or("stop_ui_unavailable"), false),
    }
}

/// 统一路由入口判定（必须在检查 `expected_turn_id` 之前执行）：
/// Codex App 且 `desktop_ipc` `interrupt` 不可用时，直接走极窄 UI Stop，
/// 避免被 `409 no_expected_turn` 提前拦截。
pub fn should_route_narrow_ui_stop(is_codex_app: bool, ipc_interrupt_capable: bool) -> bool {
    is_codex_app && !ipc_interrupt_capable
}

/// 点击前采集的基线（用于阻止把「历史已中止回合」误判为本次 Stop 生效）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PrePressBaseline {
    pub saw_aborted_marker: bool,
    pub last_activity_at: Option<String>,
    pub watermark_len: Option<u64>,
}

/// 单次落盘核验快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskStopSnapshot {
    pub saw_aborted_marker: bool,
    pub is_idle: bool,
    pub has_unpaired_user_input: bool,
    pub last_activity_at: Option<String>,
    pub watermark_len: Option<u64>,
}

impl DiskStopSnapshot {
    pub fn confirms_interrupted(&self, baseline: &PrePressBaseline) -> bool {
        if !(self.saw_aborted_marker && self.is_idle && !self.has_unpaired_user_input) {
            return false;
        }
        // 若点击前已是 Aborted，必须观察到新的落盘推进（watermark 增长或 last_activity_at 变化）。
        if baseline.saw_aborted_marker {
            let wm_advanced = matches!(
                (self.watermark_len, baseline.watermark_len),
                (Some(now), Some(prev)) if now > prev
            );
            let activity_advanced = match (&self.last_activity_at, &baseline.last_activity_at) {
                (Some(now), Some(prev)) => !now.is_empty() && now != prev,
                (Some(now), None) => !now.is_empty(),
                _ => false,
            };
            return wm_advanced || activity_advanced;
        }
        true
    }
}

/// 编排最终结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NarrowStopOutcome {
    /// 磁盘已确认 `<turn_aborted>` + `Idle`（且无未配对 `request_user_input`）。
    /// 必须保留前置暂停令牌，不得自动放行旧队列。
    Interrupted { queue_pause_kept: bool },
    /// 点击前未命中（无活动回合 / 按钮未找到）。已撤回前置暂停令牌。
    NoActiveTurn { reason_code: String },
    /// 点击前被拒（无权限 / 多窗歧义 / 多 Stop 歧义 / 写暂停失败）。已撤回前置暂停令牌。
    Refused {
        reason_code: String,
        requires_ax_permission: bool,
    },
    /// 已尝试单次触发，但有界窗口内未取得 `<turn_aborted>` + `Idle` 确认。
    /// 保留暂停令牌，且不得清除 `compat_outstanding`。
    Uncertain {
        reason_code: String,
        queue_pause_kept: bool,
    },
}

/// 可测试的编排执行核：保证严格顺序为
/// 1) `set_pause()`（失败即零点击）；
/// 2) 单次 `press_once()`（绝不重试）；
/// 3) 点击前未触发则 `retract_pause()`；
/// 4) 已触发则有界轮询 `poll_disk()`，仅 `AbortedMarker && Idle && !unpaired` 判 `Interrupted`。
pub fn execute_narrow_stop<FSet, FRetract, FPress, FPoll>(
    baseline: &PrePressBaseline,
    mut set_pause: FSet,
    mut retract_pause: FRetract,
    mut press_once: FPress,
    mut poll_disk: FPoll,
    max_polls: usize,
) -> NarrowStopOutcome
where
    FSet: FnMut() -> Result<(), ()>,
    FRetract: FnMut(),
    FPress: FnMut() -> StopPressOutcome,
    FPoll: FnMut() -> DiskStopSnapshot,
{
    if set_pause().is_err() {
        return NarrowStopOutcome::Refused {
            reason_code: "pause_write_failed".to_string(),
            requires_ax_permission: false,
        };
    }

    match press_once() {
        StopPressOutcome::NotFound => {
            retract_pause();
            return NarrowStopOutcome::NoActiveTurn {
                reason_code: "stop_button_not_found".to_string(),
            };
        }
        StopPressOutcome::Ambiguous => {
            retract_pause();
            return NarrowStopOutcome::Refused {
                reason_code: "stop_button_ambiguous".to_string(),
                requires_ax_permission: false,
            };
        }
        StopPressOutcome::AmbiguousWindow => {
            retract_pause();
            return NarrowStopOutcome::Refused {
                reason_code: "ambiguous_window".to_string(),
                requires_ax_permission: false,
            };
        }
        StopPressOutcome::AxPermissionRequired => {
            retract_pause();
            return NarrowStopOutcome::Refused {
                reason_code: "ax_permission_required".to_string(),
                requires_ax_permission: true,
            };
        }
        StopPressOutcome::Unavailable => {
            retract_pause();
            return NarrowStopOutcome::Refused {
                reason_code: "stop_ui_unavailable".to_string(),
                requires_ax_permission: false,
            };
        }
        StopPressOutcome::PressFailed => {
            // AXPress / Invoke 返回 false 时动作可能仍已生效：不重试、不撤回暂停、只读核验。
            for _ in 0..max_polls {
                if poll_disk().confirms_interrupted(baseline) {
                    return NarrowStopOutcome::Interrupted {
                        queue_pause_kept: true,
                    };
                }
            }
            return NarrowStopOutcome::Uncertain {
                reason_code: "stop_press_failed_uncertain".to_string(),
                queue_pause_kept: true,
            };
        }
        StopPressOutcome::Pressed => {}
    }

    for _ in 0..max_polls {
        if poll_disk().confirms_interrupted(baseline) {
            return NarrowStopOutcome::Interrupted {
                queue_pause_kept: true,
            };
        }
    }
    NarrowStopOutcome::Uncertain {
        reason_code: "stop_unverified".to_string(),
        queue_pause_kept: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn route_priority_prefers_desktop_ipc_over_narrow_ui() {
        let info = resolve_stop_escape(true, true, true, Some(StopLocateStatus::AxPermissionRequired));
        assert_eq!(info.channel, StopEscapeChannel::DesktopIpc);
        assert!(info.available);
        assert!(!info.requires_ax_permission);
    }

    #[test]
    fn route_honestly_reports_ax_permission_and_ambiguity() {
        let ax = resolve_stop_escape(false, true, true, Some(StopLocateStatus::AxPermissionRequired));
        assert!(!ax.available);
        assert!(ax.requires_ax_permission);
        assert_eq!(ax.reason_code.as_deref(), Some("ax_permission_required"));

        let amb = resolve_stop_escape(false, true, true, Some(StopLocateStatus::AmbiguousWindow));
        assert!(!amb.available);
        assert!(!amb.requires_ax_permission);
        assert_eq!(amb.reason_code.as_deref(), Some("ambiguous_window"));

        let ready = resolve_stop_escape(false, true, true, Some(StopLocateStatus::Ready));
        assert!(ready.available);
        assert_eq!(ready.channel, StopEscapeChannel::NarrowUiStop);
    }

    #[test]
    fn route_prefers_narrow_ui_before_expected_turn_when_ipc_unavailable() {
        assert!(should_route_narrow_ui_stop(true, false));
        assert!(!should_route_narrow_ui_stop(true, true));
        assert!(!should_route_narrow_ui_stop(false, false));
    }

    #[test]
    fn pause_must_succeed_before_press_and_press_is_single_shot() {
        let log: RefCell<Vec<&'static str>> = RefCell::new(Vec::new());
        let outcome = execute_narrow_stop(
            &PrePressBaseline::default(),
            || {
                log.borrow_mut().push("pause");
                Err(())
            },
            || log.borrow_mut().push("retract"),
            || {
                log.borrow_mut().push("press");
                StopPressOutcome::Pressed
            },
            || DiskStopSnapshot {
                saw_aborted_marker: true,
                is_idle: true,
                has_unpaired_user_input: false,
                last_activity_at: None,
                watermark_len: None,
            },
            3,
        );
        assert_eq!(
            outcome,
            NarrowStopOutcome::Refused {
                reason_code: "pause_write_failed".to_string(),
                requires_ax_permission: false,
            }
        );
        assert_eq!(*log.borrow(), vec!["pause"]);
    }

    #[test]
    fn pre_press_refusal_retracts_pause_without_polling() {
        let log: RefCell<Vec<&'static str>> = RefCell::new(Vec::new());
        let outcome = execute_narrow_stop(
            &PrePressBaseline::default(),
            || {
                log.borrow_mut().push("pause");
                Ok(())
            },
            || log.borrow_mut().push("retract"),
            || {
                log.borrow_mut().push("press");
                StopPressOutcome::AmbiguousWindow
            },
            || {
                log.borrow_mut().push("poll");
                DiskStopSnapshot {
                    saw_aborted_marker: true,
                    is_idle: true,
                    has_unpaired_user_input: false,
                    last_activity_at: None,
                    watermark_len: None,
                }
            },
            3,
        );
        assert_eq!(
            outcome,
            NarrowStopOutcome::Refused {
                reason_code: "ambiguous_window".to_string(),
                requires_ax_permission: false,
            }
        );
        assert_eq!(*log.borrow(), vec!["pause", "press", "retract"]);
    }

    #[test]
    fn verification_requires_aborted_marker_and_idle_without_unpaired_question() {
        let mut press_count = 0usize;
        let mut poll_count = 0usize;
        let ok = execute_narrow_stop(
            &PrePressBaseline::default(),
            || Ok(()),
            || panic!("must not retract after press"),
            || {
                press_count += 1;
                StopPressOutcome::Pressed
            },
            || {
                poll_count += 1;
                DiskStopSnapshot {
                    saw_aborted_marker: poll_count >= 2,
                    is_idle: poll_count >= 2,
                    has_unpaired_user_input: false,
                    last_activity_at: Some("2026-12-19T00:00:02Z".into()),
                    watermark_len: None,
                }
            },
            4,
        );
        assert_eq!(ok, NarrowStopOutcome::Interrupted { queue_pause_kept: true });
        assert_eq!(press_count, 1);

        // 只有 Idle 没有 AbortedMarker → uncertain
        let idle_only = execute_narrow_stop(
            &PrePressBaseline::default(),
            || Ok(()),
            || panic!("must not retract"),
            || StopPressOutcome::Pressed,
            || DiskStopSnapshot {
                saw_aborted_marker: false,
                is_idle: true,
                has_unpaired_user_input: false,
                last_activity_at: None,
                watermark_len: None,
            },
            2,
        );
        assert_eq!(
            idle_only,
            NarrowStopOutcome::Uncertain {
                reason_code: "stop_unverified".to_string(),
                queue_pause_kept: true,
            }
        );

        // 有 AbortedMarker + Idle 但仍有未配对 request_user_input → uncertain
        let unpaired = execute_narrow_stop(
            &PrePressBaseline::default(),
            || Ok(()),
            || panic!("must not retract"),
            || StopPressOutcome::Pressed,
            || DiskStopSnapshot {
                saw_aborted_marker: true,
                is_idle: true,
                has_unpaired_user_input: true,
                last_activity_at: None,
                watermark_len: None,
            },
            2,
        );
        assert_eq!(
            unpaired,
            NarrowStopOutcome::Uncertain {
                reason_code: "stop_unverified".to_string(),
                queue_pause_kept: true,
            }
        );
    }

    #[test]
    fn preexisting_aborted_state_does_not_falsely_verify_new_stop() {
        let baseline = PrePressBaseline {
            saw_aborted_marker: true,
            last_activity_at: Some("2026-12-19T00:00:01Z".into()),
            watermark_len: Some(1024),
        };
        let stale = execute_narrow_stop(
            &baseline,
            || Ok(()),
            || panic!("must not retract"),
            || StopPressOutcome::Pressed,
            || DiskStopSnapshot {
                saw_aborted_marker: true,
                is_idle: true,
                has_unpaired_user_input: false,
                last_activity_at: Some("2026-12-19T00:00:01Z".into()),
                watermark_len: Some(1024),
            },
            2,
        );
        assert_eq!(
            stale,
            NarrowStopOutcome::Uncertain {
                reason_code: "stop_unverified".to_string(),
                queue_pause_kept: true,
            }
        );

        let advanced = execute_narrow_stop(
            &baseline,
            || Ok(()),
            || panic!("must not retract"),
            || StopPressOutcome::Pressed,
            || DiskStopSnapshot {
                saw_aborted_marker: true,
                is_idle: true,
                has_unpaired_user_input: false,
                last_activity_at: Some("2026-12-19T00:00:05Z".into()),
                watermark_len: Some(1280),
            },
            2,
        );
        assert_eq!(
            advanced,
            NarrowStopOutcome::Interrupted {
                queue_pause_kept: true,
            }
        );
    }
}
