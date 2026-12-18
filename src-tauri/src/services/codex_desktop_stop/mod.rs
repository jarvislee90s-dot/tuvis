//! 双端极窄 Stop 按钮定位与单次触发模块（任务 11-B）。
//!
//! 物理隔离纪律：本模块仅负责在已绑定官方 Codex 桌面宿主窗口内**定位唯一的 Stop
//! 按钮并执行单次触发**。绝不引用输入框查找、剪贴板、文本写入、键盘注入或任何
//! 审批/提交按钮逻辑。
//!
//! 语义白名单纪律：
//! - 仅接受按钮角色 + 已启用 + 可触发（macOS `AXPress` / Windows `InvokePattern`）。
//! - 仅接受命中 [`ALLOWED_STOP_LABELS`] 且不包含拒绝词的规范化标签。
//! - 唯一性硬门：`== 1` → [`StopLocateStatus::Ready`]；`0` → `NotFound`；
//!   `>= 2` → `Ambiguous`。非唯一或窗口归属歧义一律禁止点击。
//! - 待实机核对：实机 macOS AX / Windows UIA 真实 Stop 标签采样需在有桌面会话
//!   的宿主上复核。

use serde::Serialize;

#[cfg(target_os = "macos")]
pub mod macos_ax;
#[cfg(windows)]
pub mod windows_uia;

/// 遍历树最大深度上限。
pub const MAX_WALK_DEPTH: usize = 48;
/// 遍历节点上限（防止异常巨大辅助功能树拖垮线程）。
pub const MAX_WALK_NODES: usize = 12_000;

/// 允许的 Stop 按钮规范化标签（全小写比较）。
pub const ALLOWED_STOP_LABELS: &[&str] = &[
    "stop",
    "stop generating",
    "stop response",
    "停止",
    "停止生成",
    "停止响应",
    "中断",
];

/// 一旦出现在标签内即刻拒绝的词（防止误触审批/确认/提问按钮）。
const REJECTED_LABEL_KEYWORDS: &[&str] = &[
    "allow",
    "approve",
    "accept",
    "submit",
    "confirm",
    "send",
    "continue",
    "resume",
    "retry",
    "允许",
    "批准",
    "同意",
    "提交",
    "确认",
    "发送",
    "继续",
    "重试",
];

/// 单个候选按钮的最小只读快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StopButtonCandidate {
    pub label: String,
    pub is_button_role: bool,
    pub enabled: bool,
    pub invocable: bool,
}

/// 定位结果枚举（前后端共享契约）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StopLocateStatus {
    Ready,
    NotFound,
    Ambiguous,
    AmbiguousWindow,
    AxPermissionRequired,
    Unavailable,
}

impl StopLocateStatus {
    pub fn reason_code(self) -> Option<&'static str> {
        match self {
            Self::Ready => None,
            Self::NotFound => Some("stop_button_not_found"),
            Self::Ambiguous => Some("stop_button_ambiguous"),
            Self::AmbiguousWindow => Some("ambiguous_window"),
            Self::AxPermissionRequired => Some("ax_permission_required"),
            Self::Unavailable => Some("stop_ui_unavailable"),
        }
    }
}

/// 单次点击 Stop 的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopPressOutcome {
    Pressed,
    NotFound,
    Ambiguous,
    AmbiguousWindow,
    AxPermissionRequired,
    Unavailable,
    PressFailed,
}

impl StopPressOutcome {
    pub fn into_locate_error(self) -> Option<StopLocateStatus> {
        match self {
            Self::Pressed | Self::PressFailed => None,
            Self::NotFound => Some(StopLocateStatus::NotFound),
            Self::Ambiguous => Some(StopLocateStatus::Ambiguous),
            Self::AmbiguousWindow => Some(StopLocateStatus::AmbiguousWindow),
            Self::AxPermissionRequired => Some(StopLocateStatus::AxPermissionRequired),
            Self::Unavailable => Some(StopLocateStatus::Unavailable),
        }
    }
}

/// 宿主窗口标题摘要（用于多窗口歧义判定）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowTitleEntry {
    pub title: String,
}

/// 多窗口匹配决策。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowMatchDecision {
    Unique(usize),
    NotFound,
    AmbiguousWindow,
}

/// 规范化按钮标签：去首尾空白、折叠连续空白并转小写。
pub fn normalize_label(raw: &str) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// 语义白名单判定：仅允许纯正 Stop 标签，严格拒绝审批/提交/发送等词。
pub fn is_allowed_stop_label(raw: &str) -> bool {
    let norm = normalize_label(raw);
    if norm.is_empty() {
        return false;
    }
    if REJECTED_LABEL_KEYWORDS.iter().any(|bad| norm.contains(bad)) {
        return false;
    }
    ALLOWED_STOP_LABELS.iter().any(|allowed| norm == *allowed)
}

/// 唯一性硬门：`count == 1` → `Ready`，`0` → `NotFound`，`>= 2` → `Ambiguous`。
pub fn evaluate_stop_candidates(candidates: &[StopButtonCandidate]) -> StopLocateStatus {
    let matched = candidates
        .iter()
        .filter(|c| c.is_button_role && c.enabled && c.invocable && is_allowed_stop_label(&c.label))
        .count();
    match matched {
        0 => StopLocateStatus::NotFound,
        1 => StopLocateStatus::Ready,
        _ => StopLocateStatus::Ambiguous,
    }
}

/// 从候选列表中提取唯一命中的索引（仅 `count == 1` 返回 `Some`）。
pub fn unique_stop_candidate_index(
    candidates: &[StopButtonCandidate],
) -> Result<usize, StopLocateStatus> {
    let mut matched: Vec<usize> = candidates
        .iter()
        .enumerate()
        .filter_map(|(idx, c)| {
            (c.is_button_role && c.enabled && c.invocable && is_allowed_stop_label(&c.label))
                .then_some(idx)
        })
        .collect();
    match matched.len() {
        0 => Err(StopLocateStatus::NotFound),
        1 => Ok(matched.remove(0)),
        _ => Err(StopLocateStatus::Ambiguous),
    }
}

/// 多窗口歧义判定：多窗且无法唯一匹配目标线程标题时，返回 `AmbiguousWindow`。
pub fn evaluate_window_match(
    windows: &[WindowTitleEntry],
    target_hint: Option<&str>,
) -> WindowMatchDecision {
    match windows.len() {
        0 => WindowMatchDecision::NotFound,
        1 => WindowMatchDecision::Unique(0),
        _ => {
            let Some(hint) = target_hint
                .map(normalize_label)
                .filter(|h| !h.is_empty())
            else {
                return WindowMatchDecision::AmbiguousWindow;
            };
            let matches: Vec<usize> = windows
                .iter()
                .enumerate()
                .filter_map(|(idx, win)| normalize_label(&win.title).contains(&hint).then_some(idx))
                .collect();
            if matches.len() == 1 {
                WindowMatchDecision::Unique(matches[0])
            } else {
                WindowMatchDecision::AmbiguousWindow
            }
        }
    }
}

/// 跨平台只读探测：检查目标宿主 PID 的窗口内是否存在唯一 Stop 按钮。
pub fn probe_stop_button(pid: i32, target_hint: Option<&str>) -> StopLocateStatus {
    #[cfg(target_os = "macos")]
    {
        return macos_ax::probe_stop_button(pid, target_hint);
    }
    #[cfg(windows)]
    {
        return windows_uia::probe_stop_button(pid, target_hint);
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (pid, target_hint);
        StopLocateStatus::Unavailable
    }
}

/// 跨平台单次触发：仅当窗口唯一且 Stop 按钮唯一时执行一次点击。绝不重试。
pub fn press_stop_once(pid: i32, target_hint: Option<&str>) -> StopPressOutcome {
    #[cfg(target_os = "macos")]
    {
        return macos_ax::press_stop_once(pid, target_hint);
    }
    #[cfg(windows)]
    {
        return windows_uia::invoke_stop_once(pid, target_hint);
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (pid, target_hint);
        StopPressOutcome::Unavailable
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn btn(label: &str) -> StopButtonCandidate {
        StopButtonCandidate {
            label: label.to_string(),
            is_button_role: true,
            enabled: true,
            invocable: true,
        }
    }

    #[test]
    fn label_whitelist_accepts_en_and_zh_stop_variants() {
        for label in [
            "Stop",
            "  stop generating  ",
            "Stop Response",
            "停止",
            "停止生成",
            "停止响应",
            "中断",
        ] {
            assert!(is_allowed_stop_label(label), "expected allowed: {label}");
        }
    }

    #[test]
    fn label_whitelist_rejects_approval_submit_and_mixed_labels() {
        for label in [
            "",
            "Allow",
            "Approve",
            "Submit",
            "Confirm",
            "Send",
            "允许",
            "批准",
            "提交",
            "确认",
            "发送",
            "Stop and approve",
            "Stop and submit",
            "Allow stop",
            "Retry",
            "Continue",
        ] {
            assert!(!is_allowed_stop_label(label), "expected rejected: {label}");
        }
    }

    #[test]
    fn uniqueness_hard_gate_enforces_exact_single_match() {
        assert_eq!(evaluate_stop_candidates(&[]), StopLocateStatus::NotFound);
        assert_eq!(
            evaluate_stop_candidates(&[btn("Allow"), btn("Submit")]),
            StopLocateStatus::NotFound
        );
        assert_eq!(
            evaluate_stop_candidates(&[btn("Stop")]),
            StopLocateStatus::Ready
        );
        assert_eq!(
            unique_stop_candidate_index(&[btn("Allow"), btn("停止生成")]),
            Ok(1)
        );
        assert_eq!(
            evaluate_stop_candidates(&[btn("Stop"), btn("停止生成")]),
            StopLocateStatus::Ambiguous
        );
        assert_eq!(
            unique_stop_candidate_index(&[btn("Stop"), btn("Stop")]),
            Err(StopLocateStatus::Ambiguous)
        );
    }

    #[test]
    fn non_button_disabled_or_non_invocable_candidates_are_ignored() {
        let mut disabled = btn("Stop");
        disabled.enabled = false;
        let mut text_node = btn("Stop");
        text_node.is_button_role = false;
        let mut non_invocable = btn("Stop");
        non_invocable.invocable = false;
        assert_eq!(
            evaluate_stop_candidates(&[disabled, text_node, non_invocable]),
            StopLocateStatus::NotFound
        );
        assert_eq!(
            evaluate_stop_candidates(&[
                StopButtonCandidate {
                    label: "Stop".into(),
                    is_button_role: true,
                    enabled: false,
                    invocable: true,
                },
                btn("Stop"),
            ]),
            StopLocateStatus::Ready
        );
    }

    #[test]
    fn multi_window_ambiguity_gate_requires_unique_match() {
        assert_eq!(
            evaluate_window_match(&[], None),
            WindowMatchDecision::NotFound
        );
        assert_eq!(
            evaluate_window_match(&[WindowTitleEntry { title: "Codex".into() }], None),
            WindowMatchDecision::Unique(0)
        );
        let two = vec![
            WindowTitleEntry {
                title: "Codex - Refactor auth".into(),
            },
            WindowTitleEntry {
                title: "Codex - Fix CI".into(),
            },
        ];
        assert_eq!(
            evaluate_window_match(&two, None),
            WindowMatchDecision::AmbiguousWindow
        );
        assert_eq!(
            evaluate_window_match(&two, Some("Codex")),
            WindowMatchDecision::AmbiguousWindow
        );
        assert_eq!(
            evaluate_window_match(&two, Some("Fix CI")),
            WindowMatchDecision::Unique(1)
        );
    }
}
