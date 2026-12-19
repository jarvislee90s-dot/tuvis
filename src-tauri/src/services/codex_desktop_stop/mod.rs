//! 极窄 Stop / Continue 按钮定位与单次触发模块（任务 11-B）。
//!
//! 物理隔离纪律：本模块仅负责在已绑定官方 Codex 桌面宿主窗口内**定位唯一的 Stop /
//! Continue 按钮并执行单次触发**。绝不引用输入框查找、剪贴板、文本写入、键盘注入或任何
//! 审批/提交按钮逻辑。
//!
//! 平台边界：
//! - macOS：实机验证通过，走 `macos_ax`（`AXPress`）。
//! - Windows：未做 UIA 活体取证，已清理 UIA 路径并保持零 UIA / 零 COM 依赖；
//!   统一返回 `Unavailable`（Desktop IPC 可用时仍优先走 `desktop_ipc`）。
//!
//! 语义白名单纪律：
//! - 仅接受按钮角色 + 已启用 + 可触发（macOS `AXPress`）。
//! - 仅接受命中 [`ALLOWED_STOP_LABELS`] / [`ALLOWED_CONTINUE_LABELS`] 且不包含拒绝词的规范化标签。
//! - 唯一性硬门：`== 1` → [`StopLocateStatus::Ready`]；`0` → `NotFound`；
//!   `>= 2` → `Ambiguous`。非唯一或窗口归属歧义一律禁止点击。

use serde::Serialize;

#[cfg(target_os = "macos")]
pub mod macos_ax;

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

/// 允许的 Continue 按钮规范化标签（全小写比较，实机证据：暂停态右下角按钮 `desc="继续"`）。
pub const ALLOWED_CONTINUE_LABELS: &[&str] = &["continue", "resume", "继续", "恢复"];

/// 一旦出现在 Continue 标签内即刻拒绝的词（防止误触审批/提交/发送/停止/引导/删除按钮）。
const REJECTED_CONTINUE_KEYWORDS: &[&str] = &[
    "allow",
    "approve",
    "accept",
    "submit",
    "confirm",
    "send",
    "stop",
    "delete",
    "remove",
    "steer",
    "允许",
    "批准",
    "同意",
    "提交",
    "确认",
    "发送",
    "停止",
    "删除",
    "引导",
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
    WindowMismatch,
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
            Self::WindowMismatch => Some("stop_window_mismatch"),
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
    WindowMismatch,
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
            Self::WindowMismatch => Some(StopLocateStatus::WindowMismatch),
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
    TitleMismatch,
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

/// 语义白名单判定：仅允许纯正 Continue/Resume 标签，严格拒绝审批/提交/发送/停止/引导/删除等词。
pub fn is_allowed_continue_label(raw: &str) -> bool {
    let norm = normalize_label(raw);
    if norm.is_empty() {
        return false;
    }
    if REJECTED_CONTINUE_KEYWORDS
        .iter()
        .any(|bad| norm.contains(bad))
    {
        return false;
    }
    ALLOWED_CONTINUE_LABELS
        .iter()
        .any(|allowed| norm == *allowed)
}

/// Continue 按钮唯一性硬门（实机 2026-12-19 证据）：
/// 暂停态下界面同时存在两个 `title="继续"` 的按钮——
/// 1) 队列暂停条右侧：`title="继续"`, `desc=""`
/// 2) 输入框右下角圆形播放键：`title="继续"`, `desc="继续"`
/// 优先用 `desc` 精确命中唯一锁定右下角按钮；`desc` 为 0 时才回退 `title_only`。
pub fn evaluate_continue_candidates(desc_matched: usize, title_only_matched: usize) -> StopLocateStatus {
    match desc_matched {
        1 => StopLocateStatus::Ready,
        n if n > 1 => StopLocateStatus::Ambiguous,
        _ => match title_only_matched {
            0 => StopLocateStatus::NotFound,
            1 => StopLocateStatus::Ready,
            _ => StopLocateStatus::Ambiguous,
        },
    }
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

/// 剥离标题末尾截断省略号（`…` 或 `...`）。
fn strip_trailing_ellipsis(s: &str) -> &str {
    s.trim_end_matches('…').trim_end_matches("...").trim()
}

/// 判断窗口标题是否与目标会话标题对位（防止单窗 App 切换前台会话时跨线程串台）。
pub fn window_title_matches_hint(win_title: &str, target_hint: &str) -> bool {
    let w = normalize_label(win_title);
    let h = normalize_label(target_hint);
    if w.is_empty() || h.is_empty() {
        return false;
    }
    if w == h {
        return true;
    }
    for sep in [" - ", " — ", " – ", " · ", " | ", ": "] {
        if let Some((_, suffix)) = w.rsplit_once(sep) {
            if suffix.trim() == h {
                return true;
            }
        }
    }
    let w_base = strip_trailing_ellipsis(&w);
    let h_base = strip_trailing_ellipsis(&h);
    let min_len = w_base.chars().count().min(h_base.chars().count());
    if min_len >= 8 && (w_base.starts_with(h_base) || h_base.starts_with(w_base)) {
        return true;
    }
    if h_base.chars().count() >= 4 && w.contains(h_base) {
        return true;
    }
    false
}

/// 多窗口歧义与单窗口标题对位判定：
/// - 0 窗 → `NotFound`；
/// - 1 窗 → 有非空 `target_hint` 时严格校标题，失配返回 `TitleMismatch`（防单窗跨线程串台）；
/// - 多窗 → 必须唯一匹配目标标题，否则返回 `AmbiguousWindow`。
pub fn evaluate_window_match(
    windows: &[WindowTitleEntry],
    target_hint: Option<&str>,
) -> WindowMatchDecision {
    match windows.len() {
        0 => WindowMatchDecision::NotFound,
        1 => {
            let Some(hint) = target_hint
                .map(normalize_label)
                .filter(|h| !h.is_empty())
            else {
                return WindowMatchDecision::Unique(0);
            };
            if window_title_matches_hint(&windows[0].title, &hint) {
                WindowMatchDecision::Unique(0)
            } else {
                WindowMatchDecision::TitleMismatch
            }
        }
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
                .filter_map(|(idx, win)| window_title_matches_hint(&win.title, &hint).then_some(idx))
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
    #[cfg(not(target_os = "macos"))]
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
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (pid, target_hint);
        StopPressOutcome::Unavailable
    }
}

/// 跨平台单趟只读探测：同时返回 `(StopLocateStatus, ContinueLocateStatus)`。
/// macOS 合并为一次 AX 树遍历，避免 Stop / Continue 双遍历拖慢热路径。
pub fn probe_stop_and_continue_buttons(
    pid: i32,
    target_hint: Option<&str>,
) -> (StopLocateStatus, StopLocateStatus) {
    #[cfg(target_os = "macos")]
    {
        return macos_ax::probe_stop_and_continue_buttons(pid, target_hint);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (pid, target_hint);
        (StopLocateStatus::Unavailable, StopLocateStatus::Unavailable)
    }
}

/// 跨平台只读探测：检查目标宿主 PID 的窗口内是否存在唯一 Continue 按钮。
pub fn probe_continue_button(pid: i32, target_hint: Option<&str>) -> StopLocateStatus {
    #[cfg(target_os = "macos")]
    {
        return macos_ax::probe_continue_button(pid, target_hint);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (pid, target_hint);
        StopLocateStatus::Unavailable
    }
}

/// 跨平台单次触发：仅当窗口唯一且 Continue 按钮唯一时执行一次点击。绝不重试。
pub fn press_continue_once(pid: i32, target_hint: Option<&str>) -> StopPressOutcome {
    #[cfg(target_os = "macos")]
    {
        return macos_ax::press_continue_once(pid, target_hint);
    }
    #[cfg(not(target_os = "macos"))]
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

    #[test]
    fn continue_label_whitelist_and_desc_priority_gate() {
        assert!(is_allowed_continue_label("继续"));
        assert!(is_allowed_continue_label("Continue"));
        assert!(is_allowed_continue_label("  resume  "));
        assert!(is_allowed_continue_label("恢复"));
        assert!(!is_allowed_continue_label("停止"));
        assert!(!is_allowed_continue_label("允许继续"));
        assert!(!is_allowed_continue_label("引导"));
        assert!(!is_allowed_continue_label("删除队列中第 1 条消息"));

        // 实机暂停态：desc 命中 1 个 + title_only 命中 1 个 → 唯一锁定 desc 命中按钮。
        assert_eq!(evaluate_continue_candidates(1, 1), StopLocateStatus::Ready);
        assert_eq!(
            evaluate_continue_candidates(2, 0),
            StopLocateStatus::Ambiguous
        );
        assert_eq!(evaluate_continue_candidates(0, 1), StopLocateStatus::Ready);
        assert_eq!(
            evaluate_continue_candidates(0, 2),
            StopLocateStatus::Ambiguous
        );
        assert_eq!(
            evaluate_continue_candidates(0, 0),
            StopLocateStatus::NotFound
        );
    }

    #[test]
    fn single_window_title_strict_matching_prevents_cross_thread_mixup() {
        let other = vec![WindowTitleEntry {
            title: "完成 Antigravity P2 至 P4a 接入".into(),
        }];
        assert_eq!(
            evaluate_window_match(&other, Some("hi")),
            WindowMatchDecision::TitleMismatch
        );

        let history = vec![WindowTitleEntry {
            title: "history".into(),
        }];
        assert_eq!(
            evaluate_window_match(&history, Some("hi")),
            WindowMatchDecision::TitleMismatch
        );

        let exact = vec![WindowTitleEntry { title: "hi".into() }];
        assert_eq!(
            evaluate_window_match(&exact, Some("hi")),
            WindowMatchDecision::Unique(0)
        );

        let prefixed = vec![WindowTitleEntry {
            title: "Codex - Fix CI".into(),
        }];
        assert_eq!(
            evaluate_window_match(&prefixed, Some("Fix CI")),
            WindowMatchDecision::Unique(0)
        );

        let truncated = vec![WindowTitleEntry {
            title: "请协助我将 main 合入当前集成分支…".into(),
        }];
        assert_eq!(
            evaluate_window_match(&truncated, Some("请协助我将 main 合入当前集成分支并跑门禁")),
            WindowMatchDecision::Unique(0)
        );
    }
}
