//! 任务 11-C：极窄 Stop 终止回合 + 自然语言逃生闭环编排。
//!
//! - 统一路由优先级：`desktop_ipc`（IPC interrupt 有效）→ `narrow_ui_stop`
//!   （`desktop_native_queue` 且目标线程忙或有待决卡且唯一 Stop 可达）→ `none`。
//! - 点击前必须落盘 `set_queue_pauses(key, "interrupt_pending", &pause_token, ...)`。
//! - 单次触发、零自动重试。
//! - 落盘核验（有界 7 秒窗口）：仅 `AbortedMarker` AND `Idle` 且无未配对
//!   `request_user_input` 判为 `interrupted`（保留暂停令牌，避免旧队列自动抢发）；
//!   其余一律返回 `uncertain`，且不清除 `compat_outstanding`。

#[cfg(all(windows, feature = "codex-ordinary-native"))]
pub(crate) mod windows_admission;
pub(crate) mod windows_attempt_dto;
#[cfg(all(windows, feature = "codex-ordinary-native"))]
pub(crate) mod windows_ledger;
#[cfg(any(test, all(windows, feature = "codex-ordinary-native")))]
pub(crate) mod windows_preview;
pub(crate) mod windows_route;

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

/// `stopEscape.continueChannel` 枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ContinueEscapeChannel {
    NarrowUiContinue,
    None,
}

/// `stopEscape.composerState` 枚举：远程主按钮三态 + 窗口失配显式态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ComposerControlState {
    Normal,
    RunningStop,
    PausedContinue,
    WindowMismatch,
}

/// Authenticated GET only, not proof of a particular outcome and never write authority.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PastStopGuard {
    pub host_id: String,
    pub session_id: String,
    pub turn_id: String,
    pub read_reference: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GuardScope {
    pub host_id: String,
    pub session_id: String,
}

/// 下发给 `GET /session-send-info`、`GET /codex/thread` 与 `GET /codex/stop-escape` 的只读逃生能力字段。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StopEscapeInfo {
    /// Caller-only target. Never put it on the shared SSE projection.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<windows_route::StopTarget>,
    /// Lift to the caller-only top-level projection; never serialize it recursively in SSE.
    #[serde(skip)]
    pub stop_attempt: Option<windows_attempt_dto::StopAttemptDto>,
    /// Lift only into the authenticated Stop GET that supplied this reference.
    /// It proves non-admissibility for that caller/current target, not past I/O.
    #[serde(skip)]
    pub previous_stop_target_no_longer_admissible: Option<String>,
    #[serde(skip)]
    pub past_stop_guard: Option<PastStopGuard>,
    #[serde(skip)]
    pub clear_damaged_guard: Option<GuardScope>,
    #[serde(skip)]
    pub damaged_check_id: Option<String>,
    pub available: bool,
    pub channel: StopEscapeChannel,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<String>,
    pub requires_ax_permission: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not", default)]
    pub continue_available: bool,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub continue_channel: Option<ContinueEscapeChannel>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub continue_reason_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub composer_state: Option<ComposerControlState>,
}

impl StopEscapeInfo {
    pub fn desktop_ipc() -> Self {
        Self {
            target: None,
            stop_attempt: None,
            previous_stop_target_no_longer_admissible: None,
            past_stop_guard: None,
            clear_damaged_guard: None,
            damaged_check_id: None,
            available: true,
            channel: StopEscapeChannel::DesktopIpc,
            reason_code: None,
            requires_ax_permission: false,
            continue_available: false,
            continue_channel: None,
            continue_reason_code: None,
            composer_state: Some(ComposerControlState::RunningStop),
        }
    }

    pub fn narrow_ui_ready() -> Self {
        Self {
            target: None,
            stop_attempt: None,
            previous_stop_target_no_longer_admissible: None,
            past_stop_guard: None,
            clear_damaged_guard: None,
            damaged_check_id: None,
            available: true,
            channel: StopEscapeChannel::NarrowUiStop,
            reason_code: None,
            requires_ax_permission: false,
            continue_available: false,
            continue_channel: None,
            continue_reason_code: None,
            composer_state: Some(ComposerControlState::RunningStop),
        }
    }

    pub fn unavailable(reason_code: impl Into<String>, requires_ax_permission: bool) -> Self {
        let code = reason_code.into();
        let composer_state = if code == "stop_window_mismatch" {
            Some(ComposerControlState::WindowMismatch)
        } else {
            Some(ComposerControlState::Normal)
        };
        Self {
            target: None,
            stop_attempt: None,
            previous_stop_target_no_longer_admissible: None,
            past_stop_guard: None,
            clear_damaged_guard: None,
            damaged_check_id: None,
            available: false,
            channel: StopEscapeChannel::None,
            reason_code: Some(code),
            requires_ax_permission,
            continue_available: false,
            continue_channel: None,
            continue_reason_code: None,
            composer_state,
        }
    }

    /// 附加 Continue 按钮探测结果（仅当 Stop 不可用时用于暂停态恢复）。
    pub fn with_continue_probe(mut self, status: StopLocateStatus) -> Self {
        match status {
            StopLocateStatus::Ready => {
                self.continue_available = true;
                self.continue_channel = Some(ContinueEscapeChannel::NarrowUiContinue);
                self.continue_reason_code = None;
                self.composer_state = Some(ComposerControlState::PausedContinue);
            }
            StopLocateStatus::WindowMismatch => {
                self.continue_available = false;
                self.continue_channel = Some(ContinueEscapeChannel::None);
                self.continue_reason_code = Some("continue_window_mismatch".to_string());
                self.composer_state = Some(ComposerControlState::WindowMismatch);
            }
            StopLocateStatus::AxPermissionRequired => {
                self.continue_available = false;
                self.continue_channel = Some(ContinueEscapeChannel::None);
                self.continue_reason_code = Some("ax_permission_required".to_string());
                self.requires_ax_permission = true;
            }
            other => {
                self.continue_available = false;
                self.continue_channel = Some(ContinueEscapeChannel::None);
                self.continue_reason_code = other
                    .reason_code()
                    .map(|code| code.replace("stop_", "continue_"));
            }
        }
        self
    }
}

/// Continue 按钮单次触发 + 短窗只读核验结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NarrowContinueOutcome {
    Continued,
    NoPausedQueue {
        reason_code: String,
    },
    Refused {
        reason_code: String,
        requires_ax_permission: bool,
    },
    Uncertain {
        reason_code: String,
    },
}

/// 可测试的 Continue 执行核：单次触发（零自动重试），随后在短窗内轮询
/// 确认 Continue 按钮消失或 Stop 按钮重新出现（即队列已恢复消费）。
pub fn execute_narrow_continue<FPress, FPollContinue, FPollStop>(
    mut press_once: FPress,
    mut poll_continue: FPollContinue,
    mut poll_stop: FPollStop,
    max_polls: usize,
) -> NarrowContinueOutcome
where
    FPress: FnMut() -> StopPressOutcome,
    FPollContinue: FnMut() -> StopLocateStatus,
    FPollStop: FnMut() -> StopLocateStatus,
{
    match press_once() {
        StopPressOutcome::NotFound => {
            return NarrowContinueOutcome::NoPausedQueue {
                reason_code: "continue_button_not_found".to_string(),
            };
        }
        StopPressOutcome::Ambiguous => {
            return NarrowContinueOutcome::Refused {
                reason_code: "continue_button_ambiguous".to_string(),
                requires_ax_permission: false,
            };
        }
        StopPressOutcome::AmbiguousWindow => {
            return NarrowContinueOutcome::Refused {
                reason_code: "ambiguous_window".to_string(),
                requires_ax_permission: false,
            };
        }
        StopPressOutcome::WindowMismatch => {
            return NarrowContinueOutcome::Refused {
                reason_code: "continue_window_mismatch".to_string(),
                requires_ax_permission: false,
            };
        }
        StopPressOutcome::AxPermissionRequired => {
            return NarrowContinueOutcome::Refused {
                reason_code: "ax_permission_required".to_string(),
                requires_ax_permission: true,
            };
        }
        StopPressOutcome::Unavailable => {
            return NarrowContinueOutcome::Refused {
                reason_code: "continue_ui_unavailable".to_string(),
                requires_ax_permission: false,
            };
        }
        StopPressOutcome::PressFailed => {
            for _ in 0..max_polls {
                if poll_continue() == StopLocateStatus::NotFound
                    || poll_stop() == StopLocateStatus::Ready
                {
                    return NarrowContinueOutcome::Continued;
                }
            }
            return NarrowContinueOutcome::Uncertain {
                reason_code: "continue_press_failed_uncertain".to_string(),
            };
        }
        StopPressOutcome::Pressed => {}
    }

    for _ in 0..max_polls {
        if poll_continue() == StopLocateStatus::NotFound || poll_stop() == StopLocateStatus::Ready {
            return NarrowContinueOutcome::Continued;
        }
    }
    NarrowContinueOutcome::Uncertain {
        reason_code: "continue_unverified".to_string(),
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
        other => {
            StopEscapeInfo::unavailable(other.reason_code().unwrap_or("stop_ui_unavailable"), false)
        }
    }
}

/// 统一路由入口判定（必须在检查 `expected_turn_id` 之前执行）：
/// Codex App 且 `desktop_ipc` `interrupt` 不可用时，直接走极窄 UI Stop，
/// 避免被 `409 no_expected_turn` 提前拦截。
pub fn should_route_narrow_ui_stop(is_codex_app: bool, ipc_interrupt_capable: bool) -> bool {
    is_codex_app && !ipc_interrupt_capable
}

/// 统一只读三态探测（`running_stop` / `paused_continue` / `normal` / `window_mismatch`）。
///
/// 内置 1200ms 短缓存（防 `GET /codex/stop-escape` 与紧随的 `GET /session-send-info`
/// 重复遍历同一 AX 树）；写操作（Stop / Continue）前后应调用 [`invalidate_escape_probe_cache`]。
const ESCAPE_PROBE_CACHE_TTL: std::time::Duration = std::time::Duration::from_millis(1200);

#[derive(Clone)]
struct CachedEscapeProbe {
    key: (i32, Option<String>, bool),
    info: StopEscapeInfo,
    at: std::time::Instant,
}

fn escape_probe_cache() -> &'static std::sync::Mutex<Option<CachedEscapeProbe>> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<Option<CachedEscapeProbe>>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(None))
}

/// 写操作（Stop / Continue）前后立即失效三态探测短缓存。
pub fn invalidate_escape_probe_cache() {
    if let Ok(mut guard) = escape_probe_cache().lock() {
        *guard = None;
    }
}

pub fn probe_narrow_ui_escape(
    pid: i32,
    title_hint: Option<&str>,
    target_busy_or_pending: bool,
) -> StopEscapeInfo {
    if pid <= 0 {
        return resolve_stop_escape(false, true, target_busy_or_pending, None);
    }
    let key = (pid, title_hint.map(str::to_string), target_busy_or_pending);
    if let Ok(guard) = escape_probe_cache().lock() {
        if let Some(entry) = guard.as_ref() {
            if entry.key == key && entry.at.elapsed() < ESCAPE_PROBE_CACHE_TTL {
                return entry.info.clone();
            }
        }
    }
    let (stop_status, cont_status) =
        crate::services::codex_desktop_stop::probe_stop_and_continue_buttons(pid, title_hint);
    let info = match stop_status {
        StopLocateStatus::Ready => StopEscapeInfo::narrow_ui_ready(),
        StopLocateStatus::WindowMismatch => {
            StopEscapeInfo::unavailable("stop_window_mismatch", false)
                .with_continue_probe(StopLocateStatus::WindowMismatch)
        }
        StopLocateStatus::AxPermissionRequired => {
            StopEscapeInfo::unavailable("ax_permission_required", true)
        }
        other => resolve_stop_escape(false, true, target_busy_or_pending, Some(other))
            .with_continue_probe(cont_status),
    };
    if let Ok(mut guard) = escape_probe_cache().lock() {
        *guard = Some(CachedEscapeProbe {
            key,
            info: info.clone(),
            at: std::time::Instant::now(),
        });
    }
    info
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
    #[cfg_attr(test, allow(dead_code))]
    pub stop_button_gone: bool,
}

impl DiskStopSnapshot {
    pub fn confirms_interrupted(&self, baseline: &PrePressBaseline) -> bool {
        if !self.is_idle || self.has_unpaired_user_input {
            return false;
        }
        let wm_advanced = matches!(
            (self.watermark_len, baseline.watermark_len),
            (Some(now), Some(prev)) if now > prev
        );
        let activity_advanced = match (&self.last_activity_at, &baseline.last_activity_at) {
            (Some(now), Some(prev)) => !now.is_empty() && now != prev,
            (Some(now), None) => !now.is_empty(),
            _ => false,
        };
        let advanced = wm_advanced || activity_advanced;

        // 分支 A（既有）：观测到明确的中止标记（若点击前已是 Aborted，必须有新的推进）。
        if self.saw_aborted_marker {
            return if baseline.saw_aborted_marker {
                advanced
            } else {
                true
            };
        }
        // 分支 B（新增）：覆盖 Codex 打断后补写「等待已中断。」+ task_complete 把尾部覆盖为 Completed 的场景。
        self.stop_button_gone && advanced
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
        StopPressOutcome::WindowMismatch => {
            retract_pause();
            return NarrowStopOutcome::Refused {
                reason_code: "stop_window_mismatch".to_string(),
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
        let info = resolve_stop_escape(
            true,
            true,
            true,
            Some(StopLocateStatus::AxPermissionRequired),
        );
        assert_eq!(info.channel, StopEscapeChannel::DesktopIpc);
        assert!(info.available);
        assert!(!info.requires_ax_permission);
    }

    #[test]
    fn route_honestly_reports_ax_permission_and_ambiguity() {
        let ax = resolve_stop_escape(
            false,
            true,
            true,
            Some(StopLocateStatus::AxPermissionRequired),
        );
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
                stop_button_gone: false,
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
                    stop_button_gone: false,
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
                    stop_button_gone: false,
                }
            },
            4,
        );
        assert_eq!(
            ok,
            NarrowStopOutcome::Interrupted {
                queue_pause_kept: true
            }
        );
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
                stop_button_gone: false,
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
                stop_button_gone: false,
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
                stop_button_gone: false,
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
                stop_button_gone: false,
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

    #[test]
    fn invalidate_escape_probe_cache_clears_cached_entry() {
        {
            let mut guard = escape_probe_cache().lock().unwrap();
            *guard = Some(CachedEscapeProbe {
                key: (123, Some("hi".to_string()), false),
                info: StopEscapeInfo::narrow_ui_ready(),
                at: std::time::Instant::now(),
            });
        }
        invalidate_escape_probe_cache();
        assert!(escape_probe_cache().lock().unwrap().is_none());
    }

    #[test]
    fn confirms_interrupted_when_stop_button_gone_and_codex_appends_closing_reply() {
        let baseline = PrePressBaseline {
            saw_aborted_marker: false,
            last_activity_at: Some("2026-12-19T09:20:00Z".into()),
            watermark_len: Some(2000),
        };
        let closing_reply_with_gone_stop = DiskStopSnapshot {
            saw_aborted_marker: false,
            is_idle: true,
            has_unpaired_user_input: false,
            last_activity_at: Some("2026-12-19T09:20:05Z".into()),
            watermark_len: Some(2150),
            stop_button_gone: true,
        };
        assert!(closing_reply_with_gone_stop.confirms_interrupted(&baseline));

        let still_showing_stop = DiskStopSnapshot {
            stop_button_gone: false,
            ..closing_reply_with_gone_stop
        };
        assert!(!still_showing_stop.confirms_interrupted(&baseline));
    }
}
