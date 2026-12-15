//! 独立 Windows UIA 结构观察档案的只读适配与离线复算。
//!
//! 输入是 schema `tuvis.readonly.ab-structure-observation.v1` 的四帧脱敏结构
//! 记录（2026-12-03，Store `26.1123.13983.0`），不是产品 `RawFrameBundle`。
//! 本模块**只读**结构、顺序、计数与 run-local token：
//!
//! * 不接触桌面、不初始化 UIA/COM、不启动 Codex；
//! * 不读取正文、真实线程 ID、进程命令行或用户私有原文；
//! * 不把档案自带的 `checks` 当结论——滚动对照、内容重复性、角色依据与正式
//!   历史对位全部从帧内结构重算（`textTag` / `displayLabel` 等字段）。
//!
//! # 正文计数规则
//!
//! 只有 **`textTag` 非空且 `displayLabel` 为空** 的节点才算正文（body）。
//! `displayLabel` 只是采集时记录的 UI 文本标签，仅作人工对照：既不能据此
//! 生成角色，也不能把带标签的节点计成正文。
//!
//! # 档案边界（必须随报告保留）
//!
//! 主滚动容器在采集时由**编辑器祖先**定位；导出已剪去编辑器分支，不能从
//! 本档案独立重建完整祖先链。任何缺失的祖先/兄弟分支都按未知处理，不得
//! 按完整结构计通过。
//!
//! # 选择器规则（architect 裁决 2026-12-04）
//!
//! 任务 1.3 要求先用生产投影的底层观测接口验证「主内容区 + 正确滚动容器」。
//! 裁决后的规则：
//!
//! * scope root = 采集声明的唯一根节点（本档案 node 0，
//!   `scope_root_origin = DeclaredByCapture`）。它是导出范围边界，**不是**离线
//!   重建出来的 composer 祖先链；
//! * 主内容区候选 = scope root 子树内、子树含非空正文的**直接**子节点 ≥ 2 的
//!   节点；
//! * 取 depth 最小者；同最小 depth 并列 → `Ambiguous`，拒绝猜测。禁止用直接
//!   子节点数最多、`displayLabel`、样本名或交替次序破平；
//! * 滚动值只取 scope root 自己的 `vertical` / `percent`；嵌套候选（包括侧栏
//!   先出现的滚动值、嵌套容器报 100%）全部保留，但不得覆盖 scope root；
//!   scope root 读取失败/无 pattern 时输出 unknown，禁止回退到任何子候选或
//!   最低候选。
//!
//! 四帧样本必须选出 node 3（depth 3），不得选第 2 帧 depth 6、直接正文子节点
//! 29 个的嵌套消息容器 node 94。

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// 本适配器唯一接受的观察档案 schema。
pub const AB_STRUCTURE_SCHEMA: &str = "tuvis.readonly.ab-structure-observation.v1";

/// 离线分析报告 schema（CLI `--report` 写出的顶层结构）。
pub const AB_OFFLINE_REPORT_SCHEMA: &str = "tuvis.readonly.ab-offline-analysis.v1";

/// 输入档案字节上限（不解析超限文件，防内存放大）。
pub const AB_STRUCTURE_MAX_BYTES: usize = 8 * 1024 * 1024;

/// 允许的最大帧数（当前样本固定四帧；留出诊断余量）。
pub const AB_STRUCTURE_MAX_FRAMES: usize = 16;

/// 单帧节点上限。
pub const AB_STRUCTURE_MAX_NODES_PER_FRAME: usize = 20_000;

/// 四帧离线回归要求的帧数。
pub const AB_STRUCTURE_EXPECTED_FRAMES: usize = 4;

/// 与生产 `RawScrollObservation::at_end` 相同的底边阈值（>= 99.5%）。
pub const AB_BOTTOM_THRESHOLD_PERCENT: f64 = 99.5;

/// 本轮四帧样本重算出的正文片段数验收期望（step 1..4）。
pub const AB_EXPECTED_BODY_TAG_COUNTS: [usize; AB_STRUCTURE_EXPECTED_FRAMES] = [48, 64, 48, 58];

/// 第 4 帧（离底）与第 3 帧（A 回到底部）不同正文摘要的重合数期望。
pub const AB_EXPECTED_AWAY_RETURN_INTERSECTION: usize = 42;

/// 第 4 帧（离底）与第 2 帧（B 底部）不同正文摘要的重合数期望。
pub const AB_EXPECTED_AWAY_B_INTERSECTION: usize = 0;

/// 采集边界说明。**任何**分析/报告都必须原样保留这条限制，不能把导出范围
/// 说成完整祖先链。
pub const AB_STRUCTURE_LIMITATION: &str = "主滚动容器在采集时由编辑器祖先定位；导出已剪去编辑器分支，不能从本档案独立重建完整祖先链。缺失的祖先/兄弟分支一律按未知处理，不得按完整结构计通过。";

/// 档案来源摘要（不含原文/真实身份）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AbSourceSummary {
    pub schema: String,
    pub official_package: String,
    pub version: String,
    /// scope root 节点 id（本档案为 node 0）。
    pub scope_root_node: u64,
    /// scope root 来源：由采集声明，**不是**离线从档案重建。
    pub scope_root_origin: AbScopeRootOrigin,
    /// 对导出范围的固定中文摘要（不直接回显档案 scope 原文）。
    pub scope_summary: String,
    /// 对采集口径的固定中文摘要（不直接回显档案 interpretation 原文）。
    pub interpretation_summary: String,
    /// 采集边界限制（必须原样保留）。
    pub limitation: String,
    pub frame_count: usize,
}

/// scope root 的来源标记。
///
/// 本档案的根节点是采集时按「composer 所在滚动祖先」声明的导出范围边界；
/// 离线只能复算该范围内的结构，不能声称重建了完整 composer 祖先链。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AbScopeRootOrigin {
    /// 采集声明（DeclaredByCapture）。
    DeclaredByCapture,
}

/// 一帧中的原始结构节点。
///
/// 字段名与档案完全一致（camelCase）。`classTokens` / `automationIdToken` /
/// `textTag` 都是 run-local keyed digest；`displayLabel` 只是 UI 文本标签，
/// 只用于排除正文计数，绝不作为角色证据。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AbNode {
    /// 帧内节点 id（从 0 起）。
    pub n: u64,
    /// 父节点 id；根为 `None`。
    #[serde(default)]
    pub p: Option<u64>,
    /// 在父节点子序列中的兄弟序号（从 0 起，必须连续）。
    pub order: u32,
    /// UIA 控件类型名（`Group` / `Text` / `Button` …）。
    #[serde(rename = "type")]
    pub control_type: String,
    pub offscreen: bool,
    /// ClassName 的安全 token（按空白切分后的 run-local 摘要）。
    #[serde(default)]
    pub class_tokens: Vec<String>,
    /// AutomationId 的安全 token；读不到为空串。
    #[serde(default)]
    pub automation_id_token: String,
    /// 正文摘要 token；`None`/空串 = 无正文。
    #[serde(default)]
    pub text_tag: Option<String>,
    /// 归一化正文长度（诊断用，不参与证明）。
    #[serde(default)]
    pub text_len: Option<u64>,
    /// UI 文本标签（人工对照；不得用于角色）。
    #[serde(default)]
    pub display_label: Option<String>,
    /// ScrollPattern 是否可垂直滚动；`None` = 未读取/不适用。
    #[serde(default)]
    pub vertical: Option<bool>,
    /// 垂直滚动百分比；`None` = 读取失败/不适用。
    #[serde(default)]
    pub percent: Option<f64>,
}

/// 一帧脱敏结构记录。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AbFrame {
    /// 操作步骤序号（1..4）。
    pub step: u32,
    /// 采集者标注的视图（如 `A-bottom`）。只作人工对照，不生成角色。
    pub user_selected_view: String,
    /// 帧内时间戳（RFC 3339，UTC）。
    pub timestamp_utc: String,
    /// 本机窗口脱敏 tag（run-local keyed digest）。
    pub local_window_tag: String,
    /// 采集者记录的滚动百分比（诊断对照；分析结论只取 scope root 的节点值）。
    #[serde(default)]
    pub main_scroll_percent: Option<f64>,
    /// 整窗观测节点数（导出有界裁剪前）。
    pub whole_window_nodes_observed: u64,
    /// 遍历是否被截断。未知/截断都不能按完整处理。
    #[serde(default)]
    pub capture_traversal_truncated: Option<bool>,
    /// 档案自报的正文片段数（仅诊断对照，结论必须重算）。
    pub conversation_text_tags_excluding_labels: u64,
    /// 档案自报的显示标签次序（仅诊断对照，结论不使用）。
    #[serde(default)]
    pub display_label_order: String,
    pub nodes: Vec<AbNode>,
}

/// 一份完整的结构观察档案。
///
/// `checks` 字段必须保留以兼容 schema，但分析代码**永不读取**：四个分项结论
/// 只能从帧内节点重算。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AbStructureObservation {
    pub schema: String,
    pub official_package: String,
    pub version: String,
    pub scope: String,
    pub interpretation: String,
    pub frames: Vec<AbFrame>,
    /// 档案自带 checks。保留但永不使用（避免把“声称”当“证据”）。
    #[serde(default)]
    pub checks: serde_json::Value,
}

/// 解析/结构校验拒绝原因。每个分支都给稳定 code 与不含原文的 detail。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AbRefusal {
    /// 超字节预算（不解析）。
    TooLarge { bytes: usize, limit: usize },
    /// JSON 语法/类型不符。
    ParseFailed { line: usize, column: usize },
    /// schema 不是本适配器支持的唯一版本。
    SchemaUnsupported,
    /// 帧数/步骤/时间戳格式/截断标记等不满足回归前提。
    FramesIncomplete { reason: String },
    /// token 字段包含非摘要内容（拒绝原文混入）。
    UnsafeToken {
        frame: u32,
        field: &'static str,
        node: Option<u64>,
    },
    /// 节点树损坏（重复 id、父节点缺失、父在子后、兄弟序号断裂、不可达）。
    BrokenStructure { frame: u32, detail: String },
    /// 单帧节点超预算。
    NodeBudget {
        frame: u32,
        found: usize,
        limit: usize,
    },
    /// 主内容区候选在同 depth 并列，拒绝猜测。
    SelectionAmbiguous {
        frame: u32,
        depth: usize,
        candidates: usize,
    },
    /// 没有任何满足条件的候选。
    ContentScopeMissing { frame: u32 },
}

impl AbRefusal {
    /// 稳定诊断码。
    pub fn code(&self) -> &'static str {
        match self {
            Self::TooLarge { .. } => "too_large",
            Self::ParseFailed { .. } => "parse_failed",
            Self::SchemaUnsupported => "schema_unsupported",
            Self::FramesIncomplete { .. } => "frames_incomplete",
            Self::UnsafeToken { .. } => "unsafe_token",
            Self::BrokenStructure { .. } => "broken_structure",
            Self::NodeBudget { .. } => "node_budget",
            Self::SelectionAmbiguous { .. } => "selection_ambiguous",
            Self::ContentScopeMissing { .. } => "content_scope_missing",
        }
    }

    /// 单行脱敏细节。只允许计数、节点 id、字段名与稳定 reason code。
    pub fn detail(&self) -> String {
        match self {
            Self::TooLarge { bytes, limit } => format!("bytes={bytes} limit={limit}"),
            Self::ParseFailed { line, column } => format!("line={line} column={column}"),
            Self::SchemaUnsupported => format!("expected={AB_STRUCTURE_SCHEMA}"),
            Self::FramesIncomplete { reason } => reason.clone(),
            Self::UnsafeToken { frame, field, node } => match node {
                Some(node) => format!("frame={frame} field={field} node={node}"),
                None => format!("frame={frame} field={field}"),
            },
            Self::BrokenStructure { frame, detail } => format!("frame={frame} {detail}"),
            Self::NodeBudget {
                frame,
                found,
                limit,
            } => format!("frame={frame} found={found} limit={limit}"),
            Self::SelectionAmbiguous {
                frame,
                depth,
                candidates,
            } => format!("frame={frame} depth={depth} candidates={candidates}"),
            Self::ContentScopeMissing { frame } => format!("frame={frame}"),
        }
    }
}

/// bit 级检查状态（滚动对照 / 内容重复性）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AbCheckStatus {
    Passed,
    Failed,
}

/// 角色依据/正式历史的状态。当前档案两项都只能是 `Unproven`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AbEvidenceStatus {
    Proven,
    Unproven,
}

/// 正式历史对位状态（与角色依据分开表达，便于报告逐项核对）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AbFormalHistoryStatus {
    Proven,
    Unproven,
}

/// 滚动观测读取状态（architect 裁决的五态）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AbScrollReadStatus {
    /// 垂直可滚动且百分比在 0..=100（唯一可判 bottom/off-bottom 的状态）。
    Ok,
    /// 明确不可垂直滚动（有 ScrollPattern 但没有垂直方向）。
    NoScroll,
    /// 百分比越界（<0 或 >100）。
    OutOfRange,
    /// 没有 ScrollPattern / 两个字段都缺失。
    PatternUnavailable,
    /// 有垂直滚动能力但百分比读取失败，或字段组合不完整。
    ReadFailed,
}

impl AbScrollReadStatus {
    pub fn code(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::NoScroll => "no_scroll",
            Self::OutOfRange => "out_of_range",
            Self::PatternUnavailable => "pattern_unavailable",
            Self::ReadFailed => "read_failed",
        }
    }
}

/// 运行版本匹配状态。离线档案只能记录采集时的版本，实际宿主匹配留到 POST 写点。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AbVersionStatus {
    /// 只有档案记录的包/版本，未与当前实际宿主比对。
    ArchiveRecordedOnly,
    /// 已与 POST 写点的实际宿主匹配（离线分析不会产生）。
    MatchedActualHost,
}

/// 运行版本结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AbVersionResult {
    pub status: AbVersionStatus,
    pub archive_package: String,
    pub archive_version: String,
    /// 实际宿主匹配位置；离线恒为 `deferred_to_post_write_boundary`。
    pub actual_host_match: String,
}

/// 滚动候选来源。只有 `ScopeRoot` 的值可以成为结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AbScrollCandidateSource {
    ScopeRoot,
    Other,
}

/// 一个被保留的滚动候选（全部保留，不得只留首个）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AbScrollCandidate {
    pub node: u64,
    pub depth: usize,
    pub vertical: Option<bool>,
    pub percent: Option<f64>,
    pub read: AbScrollReadStatus,
    pub source: AbScrollCandidateSource,
}

/// scope root 自己的滚动观测结论。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AbScopeScroll {
    pub node: u64,
    pub read: AbScrollReadStatus,
    pub percent: Option<f64>,
    pub at_bottom: Option<bool>,
}

/// 主内容区选择结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContentScopeSelection {
    Selected(ContentScope),
    NoCandidate,
    Ambiguous { depth: usize, candidates: usize },
}

/// 被选中的主内容区（子树含正文的直接子节点 ≥ 2，且 depth 最小）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContentScope {
    pub node: u64,
    pub depth: usize,
    pub direct_children: usize,
    /// 直接子节点中，子树含非空正文的个数。
    pub body_children: usize,
    /// 直接子节点中，子树不含任何非空正文的个数（按钮/分隔条/空占位等）。
    pub direct_children_without_body: usize,
    /// 首个到最后一个正文直接子节点之间，不含正文的直接子节点数。
    /// 中间无正文占位会体现在这里；分析不会把它当正文，也不会据此猜角色。
    pub children_without_body_between_bodies: usize,
    pub first_body_child_index: usize,
    pub last_body_child_index: usize,
}

/// 采集顺序中的帧角色（只描述本次回归用法，不生成消息角色）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AbFrameAdmission {
    /// 底部对照帧（滚动 >= 99.5%，允许参与底部内容对照）。
    BottomControl,
    /// 因明确离底被拒绝（滚动 < 99.5%）。
    RejectedOffBottom,
    /// 滚动读取失败/未知，不能按底部或离底任一方向处理。
    RejectedScrollUnknown,
}

/// 单帧摘要（只含结构、计数、token 摘要与状态，不含正文）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AbFrameSummary {
    pub step: u32,
    pub view: String,
    pub timestamp_utc: String,
    pub window_tag: String,
    /// 采集者记录的百分比（诊断）。
    pub reported_scroll_percent: Option<f64>,
    /// scope root 节点读出的百分比（结论来源）；读取失败为 `None`。
    pub selected_scroll_percent: Option<f64>,
    pub scroll_read: AbScrollReadStatus,
    pub at_bottom: Option<bool>,
    /// 采集者记录与 scope root 读数是否一致；任一缺失为 `None`。
    pub reported_scroll_matches_selected: Option<bool>,
    /// 重算的正文片段数（`textTag` 非空且 `displayLabel` 为空）。
    pub body_tag_count: usize,
    /// 重算的显示标签节点数（只作对照）。
    pub label_count: usize,
    /// 档案自报的正文片段数（仅诊断对照）。
    pub archive_reported_body_tag_count: u64,
    pub node_count: usize,
    pub offscreen_node_count: usize,
    pub whole_window_nodes_observed: u64,
    pub traversal_truncated: bool,
    /// 被选中的主内容区与直接子节点统计。
    pub selection: ContentScope,
    pub admission: AbFrameAdmission,
    /// 全部 `vertical` / `percent` 候选（含读取失败与未知，保持导出顺序）。
    pub scroll_candidates: Vec<AbScrollCandidate>,
}

/// 滚动对照结果。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AbScrollResult {
    pub status: AbCheckStatus,
    /// scope root 节点 id（唯一权威滚动源）。
    pub scope_root_node: u64,
    /// scope root 来源标记。
    pub scope_root_origin: AbScopeRootOrigin,
    pub same_window: bool,
    pub timestamps_strictly_increasing: bool,
    pub bottom_threshold_percent: f64,
    pub selected_percents: Vec<Option<f64>>,
    pub per_frame_at_bottom: Vec<Option<bool>>,
    /// 第 4 帧是否由明确的离底读数拒绝。
    pub fourth_off_bottom: bool,
    /// 第 4 帧拒绝依据的稳定码；未成立时为 `not_established_from_scroll`。
    pub fourth_rejection_basis: String,
}

/// 内容重复性结果（全部从 `textTag` / `displayLabel` 重算，绝不读 checks）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AbContentRepetitionResult {
    pub status: AbCheckStatus,
    pub method: String,
    pub body_tag_counts: Vec<usize>,
    pub expected_body_tag_counts: Vec<usize>,
    pub counts_match_expected: bool,
    /// 第 1 帧与第 3 帧正文摘要序列逐项同序相同。
    pub frame1_equals_frame3_ordered: bool,
    /// 第 1 帧与第 2 帧正文摘要序列不同（有序比较）。
    pub frame1_differs_from_frame2_ordered: bool,
    /// 第 4 帧与第 3 帧**去重后**正文摘要交集大小。
    pub frame4_intersects_frame3: usize,
    /// 第 4 帧与第 2 帧**去重后**正文摘要交集大小。
    pub frame4_intersects_frame2: usize,
    pub frame4_intersects_frame3_expected: usize,
    pub frame4_intersects_frame2_expected: usize,
    /// 档案自报的正文档数是否与重算一致（仅诊断，不参与结论）。
    pub archive_reported_counts_match_recomputed: bool,
}

/// 角色依据结果。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AbRoleBasisResult {
    pub status: AbEvidenceStatus,
    pub reasons: Vec<String>,
    pub missing_fields: Vec<String>,
}

/// 正式历史对位结果。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AbFormalHistoryResult {
    pub status: AbFormalHistoryStatus,
    pub reasons: Vec<String>,
    pub missing_fields: Vec<String>,
}

/// 四帧离线复算的完整结果。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AbAnalysis {
    pub source: AbSourceSummary,
    pub version: AbVersionResult,
    pub frames: Vec<AbFrameSummary>,
    pub scroll: AbScrollResult,
    pub content_repetition: AbContentRepetitionResult,
    pub role_basis: AbRoleBasisResult,
    pub formal_history: AbFormalHistoryResult,
    /// 四帧底边/重复性回归是否成立（与角色/历史是否充分无关）。
    pub structural_regression_passed: bool,
    /// T6 准入标志。角色或历史不足时必须为 `false`。
    pub t6_ready: bool,
    /// 最小缺证清单（带 `role:` / `history:` 前缀）。
    pub minimal_missing_evidence: Vec<String>,
}

/// CLI `--report` 写出的离线分析报告。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AbOfflineReport {
    pub report_schema: String,
    pub analyzer: String,
    pub input_path: String,
    pub input_sha256: String,
    pub input_bytes: usize,
    #[serde(flatten)]
    pub analysis: AbAnalysis,
}

impl AbOfflineReport {
    pub fn new(
        input_path: impl Into<String>,
        input_sha256: impl Into<String>,
        input_bytes: usize,
        analysis: AbAnalysis,
    ) -> Self {
        Self {
            report_schema: AB_OFFLINE_REPORT_SCHEMA.to_string(),
            analyzer: "uia_smoke --analyze-ab-structure (offline; no UIA/COM initialization)"
                .to_string(),
            input_path: input_path.into(),
            input_sha256: input_sha256.into(),
            input_bytes,
            analysis,
        }
    }
}

/// 正文节点判定：`textTag` 非空且 `displayLabel` 为空。
///
/// `displayLabel` 非空即视为 UI 标签（人工对照），不参与正文计数，更不参与
/// 角色推断。
pub fn is_body_node(node: &AbNode) -> bool {
    node.text_tag.as_deref().is_some_and(|tag| !tag.is_empty())
        && !node
            .display_label
            .as_deref()
            .is_some_and(|label| !label.is_empty())
}

/// 读取一个 `vertical` / `percent` 组合的稳定状态。
pub fn scroll_read_status(vertical: Option<bool>, percent: Option<f64>) -> AbScrollReadStatus {
    match (vertical, percent) {
        (_, Some(value)) if !(0.0..=100.0).contains(&value) => AbScrollReadStatus::OutOfRange,
        (Some(false), _) => AbScrollReadStatus::NoScroll,
        (Some(true), Some(_)) => AbScrollReadStatus::Ok,
        (Some(true), None) => AbScrollReadStatus::ReadFailed,
        (None, Some(_)) => AbScrollReadStatus::ReadFailed,
        (None, None) => AbScrollReadStatus::PatternUnavailable,
    }
}

/// 由百分比得到底边判定；非 `Ok` 状态一律未知。
fn at_bottom(read: AbScrollReadStatus, percent: Option<f64>) -> Option<bool> {
    match (read, percent) {
        (AbScrollReadStatus::Ok, Some(percent)) => Some(percent >= AB_BOTTOM_THRESHOLD_PERCENT),
        _ => None,
    }
}

// ============================================================
// 节点树与纯选择器
// ============================================================

/// 一帧的静态节点树。构建时完成父子/兄弟/可达性校验。
struct FrameTree<'a> {
    nodes: &'a [AbNode],
    root: usize,
    children: Vec<Vec<usize>>,
    depth: Vec<usize>,
    document_order: Vec<usize>,
    body: Vec<bool>,
    subtree_body: Vec<bool>,
}

impl<'a> FrameTree<'a> {
    fn build(frame: &'a AbFrame) -> Result<Self, AbRefusal> {
        let step = frame.step;
        if frame.nodes.is_empty() {
            return Err(AbRefusal::FramesIncomplete {
                reason: format!("nodes_empty step={step}"),
            });
        }
        if frame.nodes.len() > AB_STRUCTURE_MAX_NODES_PER_FRAME {
            return Err(AbRefusal::NodeBudget {
                frame: step,
                found: frame.nodes.len(),
                limit: AB_STRUCTURE_MAX_NODES_PER_FRAME,
            });
        }

        let mut by_id: BTreeMap<u64, usize> = BTreeMap::new();
        for (index, node) in frame.nodes.iter().enumerate() {
            if by_id.insert(node.n, index).is_some() {
                return Err(AbRefusal::BrokenStructure {
                    frame: step,
                    detail: format!("duplicate_node_id node={}", node.n),
                });
            }
        }

        let roots: Vec<usize> = frame
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, node)| node.p.is_none())
            .map(|(index, _)| index)
            .collect();
        let [root] = roots.as_slice() else {
            return Err(AbRefusal::BrokenStructure {
                frame: step,
                detail: format!("root_count found={}", roots.len()),
            });
        };

        let mut children: Vec<Vec<usize>> = vec![Vec::new(); frame.nodes.len()];
        for (index, node) in frame.nodes.iter().enumerate() {
            let Some(parent_id) = node.p else {
                continue;
            };
            let Some(&parent_index) = by_id.get(&parent_id) else {
                return Err(AbRefusal::BrokenStructure {
                    frame: step,
                    detail: format!("missing_parent node={} parent={parent_id}", node.n),
                });
            };
            if parent_id >= node.n {
                return Err(AbRefusal::BrokenStructure {
                    frame: step,
                    detail: format!("parent_not_before_child node={} parent={parent_id}", node.n),
                });
            }
            children[parent_index].push(index);
        }
        for (parent_index, list) in children.iter_mut().enumerate() {
            list.sort_by_key(|index| frame.nodes[*index].order);
            for (expected, child_index) in list.iter().enumerate() {
                let order = frame.nodes[*child_index].order as usize;
                if order != expected {
                    return Err(AbRefusal::BrokenStructure {
                        frame: step,
                        detail: format!(
                            "sibling_order parent={} child={} expected={expected} found={order}",
                            frame.nodes[parent_index].n, frame.nodes[*child_index].n
                        ),
                    });
                }
            }
        }

        let mut depth = vec![0usize; frame.nodes.len()];
        let mut document_order = Vec::with_capacity(frame.nodes.len());
        let mut stack = vec![*root];
        while let Some(index) = stack.pop() {
            document_order.push(index);
            let child_depth = depth[index] + 1;
            for child in children[index].iter().rev() {
                depth[*child] = child_depth;
                stack.push(*child);
            }
        }
        if document_order.len() != frame.nodes.len() {
            return Err(AbRefusal::BrokenStructure {
                frame: step,
                detail: format!(
                    "unreachable_nodes found={} total={}",
                    document_order.len(),
                    frame.nodes.len()
                ),
            });
        }

        let body: Vec<bool> = frame.nodes.iter().map(is_body_node).collect();
        let mut subtree_body = vec![false; frame.nodes.len()];
        for &index in document_order.iter().rev() {
            subtree_body[index] =
                body[index] || children[index].iter().any(|child| subtree_body[*child]);
        }

        Ok(Self {
            nodes: &frame.nodes,
            root: *root,
            children,
            depth,
            document_order,
            body,
            subtree_body,
        })
    }

    fn scope_root_node(&self) -> u64 {
        self.nodes[self.root].n
    }

    fn body_tags(&self) -> Vec<String> {
        self.document_order
            .iter()
            .filter(|index| self.body[**index])
            .filter_map(|index| self.nodes[*index].text_tag.clone())
            .collect()
    }

    /// 主内容区选择（architect 裁决：depth 最小，同最小 depth 并列拒绝）。
    fn select_scope(&self) -> ContentScopeSelection {
        let mut best: Option<(usize, usize)> = None; // (depth, index)
        let mut same_depth: Vec<usize> = Vec::new();
        for (index, _) in self.nodes.iter().enumerate() {
            let body_children = self.children[index]
                .iter()
                .filter(|child| self.subtree_body[**child])
                .count();
            if body_children < 2 {
                continue;
            }
            let depth = self.depth[index];
            match best {
                None => {
                    best = Some((depth, index));
                    same_depth = vec![index];
                }
                Some((best_depth, _)) if depth < best_depth => {
                    best = Some((depth, index));
                    same_depth = vec![index];
                }
                Some((best_depth, _)) if depth == best_depth => {
                    same_depth.push(index);
                }
                _ => {}
            }
        }
        let Some((depth, index)) = best else {
            return ContentScopeSelection::NoCandidate;
        };
        if same_depth.len() > 1 {
            return ContentScopeSelection::Ambiguous {
                depth,
                candidates: same_depth.len(),
            };
        }
        ContentScopeSelection::Selected(self.content_scope(index))
    }

    fn content_scope(&self, index: usize) -> ContentScope {
        let direct = &self.children[index];
        let body_positions: Vec<usize> = direct
            .iter()
            .enumerate()
            .filter(|(_, child)| self.subtree_body[**child])
            .map(|(position, _)| position)
            .collect();
        let first = body_positions.first().copied().unwrap_or(0);
        let last = body_positions.last().copied().unwrap_or(0);
        let between = if body_positions.is_empty() {
            0
        } else {
            (last - first + 1).saturating_sub(body_positions.len())
        };
        ContentScope {
            node: self.nodes[index].n,
            depth: self.depth[index],
            direct_children: direct.len(),
            body_children: body_positions.len(),
            direct_children_without_body: direct.len().saturating_sub(body_positions.len()),
            children_without_body_between_bodies: between,
            first_body_child_index: first,
            last_body_child_index: last,
        }
    }

    /// 全部 `vertical` / `percent` 候选，保持导出顺序；嵌套候选不覆盖 root。
    fn scroll_candidates(&self) -> Vec<AbScrollCandidate> {
        self.nodes
            .iter()
            .enumerate()
            .filter(|(_, node)| node.vertical.is_some() || node.percent.is_some())
            .map(|(index, node)| AbScrollCandidate {
                node: node.n,
                depth: self.depth[index],
                vertical: node.vertical,
                percent: node.percent,
                read: scroll_read_status(node.vertical, node.percent),
                source: if index == self.root {
                    AbScrollCandidateSource::ScopeRoot
                } else {
                    AbScrollCandidateSource::Other
                },
            })
            .collect()
    }

    /// scope root 自己的滚动观测（唯一允许成为结论的读数）。
    fn scope_scroll(&self) -> AbScopeScroll {
        let node = &self.nodes[self.root];
        let read = scroll_read_status(node.vertical, node.percent);
        AbScopeScroll {
            node: node.n,
            read,
            percent: match read {
                AbScrollReadStatus::Ok => node.percent,
                _ => None,
            },
            at_bottom: at_bottom(read, node.percent),
        }
    }
}

/// 选择一帧的主内容区（纯函数；构建静态树并应用 architect 裁决规则）。
///
/// 裁决（2026-12-04）：scope root 由采集声明；候选必须在 scope root 子树内；
/// 取 depth 最小者，同最小 depth 并列即拒绝。禁止用直接子节点数最多、
/// `displayLabel`、样本名或交替次序破平。两种选择规则都不读 `displayLabel`
/// 作为角色。
pub fn select_content_scope(frame: &AbFrame) -> Result<ContentScopeSelection, AbRefusal> {
    Ok(FrameTree::build(frame)?.select_scope())
}

/// 列出一帧全部滚动候选（含读取失败/未知；不得只留首个）。
pub fn collect_scroll_candidates(frame: &AbFrame) -> Result<Vec<AbScrollCandidate>, AbRefusal> {
    Ok(FrameTree::build(frame)?.scroll_candidates())
}

/// 读取 scope root 自己的滚动观测（嵌套/侧栏候选一律不采用）。
pub fn selected_scope_scroll(frame: &AbFrame) -> Result<AbScopeScroll, AbRefusal> {
    Ok(FrameTree::build(frame)?.scope_scroll())
}

/// 按导出文档顺序返回一帧的正文摘要 token（只含 run-local digest）。
pub fn frame_body_tags(frame: &AbFrame) -> Result<Vec<String>, AbRefusal> {
    Ok(FrameTree::build(frame)?.body_tags())
}

// ============================================================
// 解析与校验
// ============================================================

/// 解析并校验一份结构观察档案。
///
/// 校验顺序：字节上限 → JSON → schema → 帧/节点/树/token。`checks` 只被保留，
/// 从不读取。
pub fn parse_ab_structure(raw: &str) -> Result<AbStructureObservation, AbRefusal> {
    if raw.len() > AB_STRUCTURE_MAX_BYTES {
        return Err(AbRefusal::TooLarge {
            bytes: raw.len(),
            limit: AB_STRUCTURE_MAX_BYTES,
        });
    }
    let observation: AbStructureObservation =
        serde_json::from_str(raw).map_err(|error| AbRefusal::ParseFailed {
            line: error.line(),
            column: error.column(),
        })?;
    if observation.schema != AB_STRUCTURE_SCHEMA {
        return Err(AbRefusal::SchemaUnsupported);
    }
    validate_observation(&observation)?;
    Ok(observation)
}

fn validate_observation(observation: &AbStructureObservation) -> Result<(), AbRefusal> {
    if observation.frames.is_empty() {
        return Err(AbRefusal::FramesIncomplete {
            reason: "frame_count found=0".to_string(),
        });
    }
    if observation.frames.len() > AB_STRUCTURE_MAX_FRAMES {
        return Err(AbRefusal::FramesIncomplete {
            reason: format!(
                "frame_count found={} limit={}",
                observation.frames.len(),
                AB_STRUCTURE_MAX_FRAMES
            ),
        });
    }
    if !is_safe_package_name(&observation.official_package) {
        return Err(AbRefusal::UnsafeToken {
            frame: 0,
            field: "officialPackage",
            node: None,
        });
    }
    if !is_safe_version(&observation.version) {
        return Err(AbRefusal::UnsafeToken {
            frame: 0,
            field: "version",
            node: None,
        });
    }

    let mut previous_step: Option<u32> = None;
    for frame in &observation.frames {
        let step = frame.step;
        if previous_step.is_some_and(|previous| step <= previous) {
            return Err(AbRefusal::FramesIncomplete {
                reason: format!("step_order step={step}"),
            });
        }
        previous_step = Some(step);

        if !is_safe_view(&frame.user_selected_view) {
            return Err(AbRefusal::UnsafeToken {
                frame: step,
                field: "userSelectedView",
                node: None,
            });
        }
        if !is_hex_token(&frame.local_window_tag) {
            return Err(AbRefusal::UnsafeToken {
                frame: step,
                field: "localWindowTag",
                node: None,
            });
        }
        if !is_safe_label_order(&frame.display_label_order) {
            return Err(AbRefusal::UnsafeToken {
                frame: step,
                field: "displayLabelOrder",
                node: None,
            });
        }
        if parse_timestamp(&frame.timestamp_utc).is_none() {
            return Err(AbRefusal::FramesIncomplete {
                reason: format!("timestamp_unparsable step={step}"),
            });
        }
        // 未知或截断的遍历都不能按完整处理。
        if frame.capture_traversal_truncated != Some(false) {
            return Err(AbRefusal::FramesIncomplete {
                reason: format!("traversal_not_complete step={step}"),
            });
        }
        if frame.nodes.is_empty() {
            return Err(AbRefusal::FramesIncomplete {
                reason: format!("nodes_empty step={step}"),
            });
        }
        for node in &frame.nodes {
            validate_node_tokens(step, node)?;
        }
        // 树结构（重复 id / 父节点 / 兄弟序 / 可达性）在这里失败即拒绝。
        let _ = FrameTree::build(frame)?;
    }
    Ok(())
}

fn validate_node_tokens(step: u32, node: &AbNode) -> Result<(), AbRefusal> {
    if !is_safe_control_type(&node.control_type) {
        return Err(AbRefusal::UnsafeToken {
            frame: step,
            field: "type",
            node: Some(node.n),
        });
    }
    for token in &node.class_tokens {
        if !is_hex_token(token) {
            return Err(AbRefusal::UnsafeToken {
                frame: step,
                field: "classTokens",
                node: Some(node.n),
            });
        }
    }
    if !node.automation_id_token.is_empty() && !is_hex_token(&node.automation_id_token) {
        return Err(AbRefusal::UnsafeToken {
            frame: step,
            field: "automationIdToken",
            node: Some(node.n),
        });
    }
    if let Some(tag) = node.text_tag.as_deref() {
        if !tag.is_empty() && !is_hex_token(tag) {
            return Err(AbRefusal::UnsafeToken {
                frame: step,
                field: "textTag",
                node: Some(node.n),
            });
        }
    }
    if let Some(label) = node.display_label.as_deref() {
        if !is_safe_display_label(label) {
            return Err(AbRefusal::UnsafeToken {
                frame: step,
                field: "displayLabel",
                node: Some(node.n),
            });
        }
    }
    Ok(())
}

/// run-local 摘要 token：16..=64 位、偶数长度、纯十六进制。
fn is_hex_token(value: &str) -> bool {
    (16..=64).contains(&value.len())
        && value.len().is_multiple_of(2)
        && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// UIA 控件类型名：短 ASCII 标识符。
fn is_safe_control_type(value: &str) -> bool {
    !value.is_empty() && value.len() <= 32 && value.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

/// 采集者视图名：短 ASCII 标识符（允许 `-` `_` 空格）。
fn is_safe_view(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b' '))
}

/// 包族/版本：短 ASCII 标识符（允许 `.` `+` `-` `_`）。
fn is_safe_package_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'+' | b'-' | b'_'))
}

fn is_safe_version(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'+' | b'-' | b'_'))
}

/// 显示标签次序（如 `UAUA`）：短 ASCII，仅作结构元数据。
fn is_safe_label_order(value: &str) -> bool {
    value.len() <= 64 && value.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

/// 单个显示标签：限长、无控制字符。只用于排除正文计数，永不输出。
fn is_safe_display_label(value: &str) -> bool {
    value.len() <= 64
        && !value
            .chars()
            .any(|ch| ch.is_control() || ch == '\u{2028}' || ch == '\u{2029}')
}

fn parse_timestamp(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|timestamp| timestamp.with_timezone(&Utc))
}

// ============================================================
// 四帧复算
// ============================================================

/// 解析并复算四帧结构观察档案。
///
/// - 解析/结构校验失败 → `Err(AbRefusal)`；
/// - 结构成立但底边/重复性回归不成立 → `Ok(AbAnalysis)` 且
///   `structural_regression_passed == false`；
/// - 角色/历史不足不影响 `Ok`，但 `t6_ready` 必为 `false`。
pub fn analyze_ab_structure(raw: &str) -> Result<AbAnalysis, AbRefusal> {
    let observation = parse_ab_structure(raw)?;
    if observation.frames.len() != AB_STRUCTURE_EXPECTED_FRAMES {
        return Err(AbRefusal::FramesIncomplete {
            reason: format!(
                "frame_count found={} expected={AB_STRUCTURE_EXPECTED_FRAMES}",
                observation.frames.len()
            ),
        });
    }

    let mut frame_summaries = Vec::with_capacity(observation.frames.len());
    let mut body_orders: Vec<Vec<String>> = Vec::with_capacity(observation.frames.len());
    let mut reported_counts_match = true;
    let mut timestamps: Vec<DateTime<Utc>> = Vec::with_capacity(observation.frames.len());
    let mut scope_root_node: Option<u64> = None;

    for frame in &observation.frames {
        let tree = FrameTree::build(frame)?;
        if scope_root_node.is_none() {
            scope_root_node = Some(tree.scope_root_node());
        }
        let body_tags = tree.body_tags();
        let label_count = frame
            .nodes
            .iter()
            .filter(|node| {
                node.display_label
                    .as_deref()
                    .is_some_and(|label| !label.is_empty())
            })
            .count();
        if frame.conversation_text_tags_excluding_labels as usize != body_tags.len() {
            reported_counts_match = false;
        }
        let selection = match tree.select_scope() {
            ContentScopeSelection::Selected(scope) => scope,
            ContentScopeSelection::NoCandidate => {
                return Err(AbRefusal::ContentScopeMissing { frame: frame.step })
            }
            ContentScopeSelection::Ambiguous { depth, candidates } => {
                return Err(AbRefusal::SelectionAmbiguous {
                    frame: frame.step,
                    depth,
                    candidates,
                })
            }
        };
        let scope_scroll = tree.scope_scroll();
        let scroll_candidates = tree.scroll_candidates();
        let admission = match scope_scroll.at_bottom {
            Some(true) => AbFrameAdmission::BottomControl,
            Some(false) => AbFrameAdmission::RejectedOffBottom,
            None => AbFrameAdmission::RejectedScrollUnknown,
        };
        let reported_matches = match (
            frame.main_scroll_percent,
            scope_scroll.percent,
            scope_scroll.read,
        ) {
            (Some(reported), Some(selected), AbScrollReadStatus::Ok) => {
                Some((reported - selected).abs() < 1e-6)
            }
            _ => None,
        };
        timestamps
            .push(parse_timestamp(&frame.timestamp_utc).expect("parse_ab_structure 已校验时间戳"));
        frame_summaries.push(AbFrameSummary {
            step: frame.step,
            view: frame.user_selected_view.clone(),
            timestamp_utc: frame.timestamp_utc.clone(),
            window_tag: frame.local_window_tag.clone(),
            reported_scroll_percent: frame.main_scroll_percent,
            selected_scroll_percent: scope_scroll.percent,
            scroll_read: scope_scroll.read,
            at_bottom: scope_scroll.at_bottom,
            reported_scroll_matches_selected: reported_matches,
            body_tag_count: body_tags.len(),
            label_count,
            archive_reported_body_tag_count: frame.conversation_text_tags_excluding_labels,
            node_count: frame.nodes.len(),
            offscreen_node_count: frame.nodes.iter().filter(|node| node.offscreen).count(),
            whole_window_nodes_observed: frame.whole_window_nodes_observed,
            traversal_truncated: frame.capture_traversal_truncated == Some(true),
            selection,
            admission,
            scroll_candidates,
        });
        body_orders.push(body_tags);
    }

    let scope_root_node = scope_root_node.unwrap_or(0);
    let scroll = scroll_result(&frame_summaries, &timestamps, scope_root_node);
    let content_repetition = content_repetition_result(&body_orders, reported_counts_match);
    let role_basis = role_basis_result();
    let formal_history = formal_history_result();
    let version = version_result(&observation.official_package, &observation.version);
    let structural_regression_passed = scroll.status == AbCheckStatus::Passed
        && content_repetition.status == AbCheckStatus::Passed;
    let t6_ready = structural_regression_passed
        && role_basis.status == AbEvidenceStatus::Proven
        && formal_history.status == AbFormalHistoryStatus::Proven
        && version.status == AbVersionStatus::MatchedActualHost;
    let minimal_missing_evidence = minimal_missing_evidence(&role_basis, &formal_history);

    Ok(AbAnalysis {
        source: AbSourceSummary {
            schema: observation.schema,
            official_package: observation.official_package,
            version: observation.version,
            scope_root_node,
            scope_root_origin: AbScopeRootOrigin::DeclaredByCapture,
            scope_summary: "单用户操作的官方窗口；仅导出 composer 所在的滚动祖先及其非编辑器分支，不含侧栏、composer 正文、全名、路径或线程标识。".to_string(),
            interpretation_summary: "Windows managed UIA 结构记录；token 为 run-local keyed digest；displayLabel 只是 UI 文本标签，不作结构作者证明；无正式历史读取、无产品回放/提交。".to_string(),
            limitation: AB_STRUCTURE_LIMITATION.to_string(),
            frame_count: frame_summaries.len(),
        },
        version,
        frames: frame_summaries,
        scroll,
        content_repetition,
        role_basis,
        formal_history,
        structural_regression_passed,
        t6_ready,
        minimal_missing_evidence,
    })
}

fn scroll_result(
    frames: &[AbFrameSummary],
    timestamps: &[DateTime<Utc>],
    scope_root_node: u64,
) -> AbScrollResult {
    let same_window = frames
        .windows(2)
        .all(|pair| pair[0].window_tag == pair[1].window_tag);
    let timestamps_strictly_increasing = timestamps.windows(2).all(|pair| pair[0] < pair[1]);
    let selected_percents: Vec<Option<f64>> = frames
        .iter()
        .map(|frame| frame.selected_scroll_percent)
        .collect();
    let per_frame_at_bottom: Vec<Option<bool>> =
        frames.iter().map(|frame| frame.at_bottom).collect();
    let fourth_off_bottom = per_frame_at_bottom
        .get(AB_STRUCTURE_EXPECTED_FRAMES - 1)
        .copied()
        .flatten()
        == Some(false);
    let first_three_at_bottom = per_frame_at_bottom
        .iter()
        .take(AB_STRUCTURE_EXPECTED_FRAMES - 1)
        .all(|bottom| *bottom == Some(true));
    let status = if same_window
        && timestamps_strictly_increasing
        && first_three_at_bottom
        && fourth_off_bottom
    {
        AbCheckStatus::Passed
    } else {
        AbCheckStatus::Failed
    };
    AbScrollResult {
        status,
        scope_root_node,
        scope_root_origin: AbScopeRootOrigin::DeclaredByCapture,
        same_window,
        timestamps_strictly_increasing,
        bottom_threshold_percent: AB_BOTTOM_THRESHOLD_PERCENT,
        selected_percents,
        per_frame_at_bottom,
        fourth_off_bottom,
        fourth_rejection_basis: if fourth_off_bottom {
            "scroll_percent_below_bottom_threshold"
        } else {
            "not_established_from_scroll"
        }
        .to_string(),
    }
}

fn content_repetition_result(
    body_orders: &[Vec<String>],
    archive_reported_counts_match_recomputed: bool,
) -> AbContentRepetitionResult {
    let body_tag_counts: Vec<usize> = body_orders.iter().map(Vec::len).collect();
    let counts_match_expected =
        body_tag_counts.as_slice() == AB_EXPECTED_BODY_TAG_COUNTS.as_slice();
    let frame1_equals_frame3_ordered = body_orders[0] == body_orders[2];
    let frame1_differs_from_frame2_ordered = body_orders[0] != body_orders[1];
    let frame4_intersects_frame3 = intersection_count(&body_orders[3], &body_orders[2]);
    let frame4_intersects_frame2 = intersection_count(&body_orders[3], &body_orders[1]);
    let intersections_match = frame4_intersects_frame3 == AB_EXPECTED_AWAY_RETURN_INTERSECTION
        && frame4_intersects_frame2 == AB_EXPECTED_AWAY_B_INTERSECTION;
    let status = if counts_match_expected
        && frame1_equals_frame3_ordered
        && frame1_differs_from_frame2_ordered
        && intersections_match
    {
        AbCheckStatus::Passed
    } else {
        AbCheckStatus::Failed
    };
    AbContentRepetitionResult {
        status,
        method: "recomputed_from_text_tag_and_display_label_only".to_string(),
        body_tag_counts,
        expected_body_tag_counts: AB_EXPECTED_BODY_TAG_COUNTS.to_vec(),
        counts_match_expected,
        frame1_equals_frame3_ordered,
        frame1_differs_from_frame2_ordered,
        frame4_intersects_frame3,
        frame4_intersects_frame2,
        frame4_intersects_frame3_expected: AB_EXPECTED_AWAY_RETURN_INTERSECTION,
        frame4_intersects_frame2_expected: AB_EXPECTED_AWAY_B_INTERSECTION,
        archive_reported_counts_match_recomputed,
    }
}

fn intersection_count(left: &[String], right: &[String]) -> usize {
    let left: BTreeSet<&str> = left.iter().map(String::as_str).collect();
    let right: BTreeSet<&str> = right.iter().map(String::as_str).collect();
    left.intersection(&right).count()
}

fn role_basis_result() -> AbRoleBasisResult {
    // architect 裁决：角色来源 Unproven。v1 schema 没有逐消息结构角色字段；
    // displayLabel 只作人工对照；批内 HMAC 不能升格为生产常量；扁平多兄弟
    // 布局未归组。不得从视图名、交替次序或样本名猜角色。
    AbRoleBasisResult {
        status: AbEvidenceStatus::Unproven,
        reasons: vec![
            "role_evidence_unproven".to_string(),
            "display_label_is_human_reference_only".to_string(),
            "batch_hmac_not_production_constant".to_string(),
            "flat_multi_sibling_layout_not_grouped".to_string(),
        ],
        missing_fields: vec![
            "per_message_structural_role".to_string(),
            "role_source_control_attribute".to_string(),
            "role_marker_token_allowlist".to_string(),
            "message_container_instance_identity".to_string(),
            "role_stability_across_frames".to_string(),
        ],
    }
}

fn formal_history_result() -> AbFormalHistoryResult {
    // architect 裁决：正式历史 Unproven——无 pre/post 夹读水位、无线程/文件
    // 代际，且可见摘要域是 run-local HMAC，不能与 rollout SHA-256 直接比较。
    AbFormalHistoryResult {
        status: AbFormalHistoryStatus::Unproven,
        reasons: vec![
            "formal_history_unproven".to_string(),
            "no_pre_post_watermark_pair".to_string(),
            "no_thread_or_file_generation".to_string(),
            "run_local_hmac_digest_domain".to_string(),
        ],
        missing_fields: vec![
            "pre_post_watermark_pair".to_string(),
            "formal_history_records".to_string(),
            "formal_message_role_digest_pairs".to_string(),
            "thread_identity_binding".to_string(),
            "file_generation_binding".to_string(),
        ],
    }
}

fn version_result(package: &str, version: &str) -> AbVersionResult {
    // 离线只记录档案声明的包/版本；实际宿主匹配必须留到 POST 写点确认。
    AbVersionResult {
        status: AbVersionStatus::ArchiveRecordedOnly,
        archive_package: package.to_string(),
        archive_version: version.to_string(),
        actual_host_match: "deferred_to_post_write_boundary".to_string(),
    }
}

fn minimal_missing_evidence(
    role_basis: &AbRoleBasisResult,
    formal_history: &AbFormalHistoryResult,
) -> Vec<String> {
    role_basis
        .missing_fields
        .iter()
        .map(|field| format!("role:{field}"))
        .chain(
            formal_history
                .missing_fields
                .iter()
                .map(|field| format!("history:{field}")),
        )
        .chain(std::iter::once(
            "version:actual_host_match_at_post_write_boundary".to_string(),
        ))
        .collect()
}

// ============================================================
// 报告文本（stdout 只允许结构/计数/token 摘要/状态）
// ============================================================

/// 生成 stdout 摘要行。调用方只能输出这些行或等价的脱敏字段。
pub fn summary_lines(analysis: &AbAnalysis) -> Vec<String> {
    let mut lines = Vec::new();
    lines.push(format!(
        "AB_SOURCE: schema={} package={} version={} frames={} scopeRoot={} scopeRootOrigin={}",
        analysis.source.schema,
        analysis.source.official_package,
        analysis.source.version,
        analysis.source.frame_count,
        analysis.source.scope_root_node,
        match analysis.source.scope_root_origin {
            AbScopeRootOrigin::DeclaredByCapture => "declared_by_capture",
        },
    ));
    lines.push(format!(
        "AB_VERSION: status={} archivePackage={} archiveVersion={} actualHostMatch={}",
        match analysis.version.status {
            AbVersionStatus::ArchiveRecordedOnly => "archive_recorded_only",
            AbVersionStatus::MatchedActualHost => "matched_actual_host",
        },
        analysis.version.archive_package,
        analysis.version.archive_version,
        analysis.version.actual_host_match,
    ));
    for frame in &analysis.frames {
        lines.push(format!(
            "AB_FRAME: step={} view={} timestamp={} windowTag={} node={} depth={} scroll={} scrollRead={} atBottom={} bodyTagCount={} labelCount={} directChildren={} bodyChildren={} withoutBody={} nodeCount={} admission={}",
            frame.step,
            frame.view,
            frame.timestamp_utc,
            frame.window_tag,
            frame.selection.node,
            frame.selection.depth,
            frame
                .selected_scroll_percent
                .map(|value| format!("{value:.14}"))
                .unwrap_or_else(|| "unknown".to_string()),
            frame.scroll_read.code(),
            frame
                .at_bottom
                .map(|value| value.to_string())
                .unwrap_or_else(|| "unknown".to_string()),
            frame.body_tag_count,
            frame.label_count,
            frame.selection.direct_children,
            frame.selection.body_children,
            frame.selection.direct_children_without_body,
            frame.node_count,
            match frame.admission {
                AbFrameAdmission::BottomControl => "bottom_control",
                AbFrameAdmission::RejectedOffBottom => "rejected_off_bottom",
                AbFrameAdmission::RejectedScrollUnknown => "rejected_scroll_unknown",
            },
        ));
    }
    lines.push(format!(
        "AB_SCROLL: status={} scopeRoot={} scopeRootOrigin={} sameWindow={} timestampsIncreasing={} percents={} atBottom={} fourthOffBottom={} fourthBasis={}",
        match analysis.scroll.status {
            AbCheckStatus::Passed => "passed",
            AbCheckStatus::Failed => "failed",
        },
        analysis.scroll.scope_root_node,
        match analysis.scroll.scope_root_origin {
            AbScopeRootOrigin::DeclaredByCapture => "declared_by_capture",
        },
        analysis.scroll.same_window,
        analysis.scroll.timestamps_strictly_increasing,
        analysis
            .scroll
            .selected_percents
            .iter()
            .map(|value| value
                .map(|value| format!("{value:.14}"))
                .unwrap_or_else(|| "unknown".to_string()))
            .collect::<Vec<_>>()
            .join("/"),
        analysis
            .scroll
            .per_frame_at_bottom
            .iter()
            .map(|value| value
                .map(|value| value.to_string())
                .unwrap_or_else(|| "unknown".to_string()))
            .collect::<Vec<_>>()
            .join("/"),
        analysis.scroll.fourth_off_bottom,
        analysis.scroll.fourth_rejection_basis,
    ));
    lines.push(format!(
        "AB_REPETITION: status={} method={} bodyCounts={} expected={} countsMatch={} frame1EqFrame3Ordered={} frame1NeFrame2Ordered={} awayIntersectsReturn={} awayIntersectsB={}",
        match analysis.content_repetition.status {
            AbCheckStatus::Passed => "passed",
            AbCheckStatus::Failed => "failed",
        },
        analysis.content_repetition.method,
        analysis
            .content_repetition
            .body_tag_counts
            .iter()
            .map(usize::to_string)
            .collect::<Vec<_>>()
            .join("/"),
        analysis
            .content_repetition
            .expected_body_tag_counts
            .iter()
            .map(usize::to_string)
            .collect::<Vec<_>>()
            .join("/"),
        analysis.content_repetition.counts_match_expected,
        analysis.content_repetition.frame1_equals_frame3_ordered,
        analysis.content_repetition.frame1_differs_from_frame2_ordered,
        analysis.content_repetition.frame4_intersects_frame3,
        analysis.content_repetition.frame4_intersects_frame2,
    ));
    lines.push(format!(
        "AB_ROLE: status={} reasons={} missing={}",
        match analysis.role_basis.status {
            AbEvidenceStatus::Proven => "proven",
            AbEvidenceStatus::Unproven => "unproven",
        },
        analysis.role_basis.reasons.join(","),
        analysis.role_basis.missing_fields.join(","),
    ));
    lines.push(format!(
        "AB_HISTORY: status={} reasons={} missing={}",
        match analysis.formal_history.status {
            AbFormalHistoryStatus::Proven => "proven",
            AbFormalHistoryStatus::Unproven => "unproven",
        },
        analysis.formal_history.reasons.join(","),
        analysis.formal_history.missing_fields.join(","),
    ));
    lines.push(format!(
        "AB_RESULT: structuralRegressionPassed={} t6Ready={} limitation={}",
        analysis.structural_regression_passed, analysis.t6_ready, analysis.source.limitation,
    ));
    lines
}
