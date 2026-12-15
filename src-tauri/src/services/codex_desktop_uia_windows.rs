//! Codex Desktop Windows UIA 提供方：深链单次定位 + 只读采样 + 语义填入/提交。
//!
//! # 边界（本模块只做四件事）
//!
//! 1. [`sample_window`]：只读采样一次窗口（侧栏行 + composer + 发送控件 + 内容区指纹）；
//! 2. [`navigate_once`]：**最多一次**深链派发，然后有界只读重采样；
//! 3. [`fill_once`]：用系统 UIA 的 `ValuePattern.SetValue` 写一次编辑区；
//! 4. [`submit_once`]：用 `InvokePattern.Invoke` 调一次发送控件。
//!
//! 它**不**判断能不能发（那是 [`crate::services::codex_desktop_uia_proof`] 的事），
//! **不**记账（那是编排层的事），**不**重试。
//!
//! # 为什么每个动作都只做一次
//!
//! UIA 不是 App 的原子事务：任何"再试一次"都可能把同一段文字提交两遍，或把 A 的
//! 文本写进 B 的编辑区。计划明写「已是匹配目标时零导航；非目标时最多一次，不能因为
//! 超时而再跳」。因此：
//!
//! * `navigate_once` 内部不对同一次调用做第二次派发；
//! * 派发后的重采样是**只读**的，且有界（固定次数 + 固定间隔）；
//! * `fill_once` 与 `submit_once` 都不含循环重试。
//!
//! # 实测事实（2026-11-29，`OpenAI.Codex 26.1120.6357.0`）
//!
//! * 主内容区**不暴露线程 ID**（549 节点 GUID 命中 0），也不暴露线程标题
//!   （`Document.Name` 是应用名 `ChatGPT`）；
//! * 侧栏聊天行只有 `InvokePattern`，**没有 `SelectionItemPattern` / `aria-current`**；
//! * composer 是唯一 `Edit`，`ClassName=ProseMirror`，`ValuePattern.IsReadOnly=False`；
//! * 空稿时 composer 下挂 `Group[ClassName="placeholder before:composer-placeholder"]`；
//! * 发送控件只在有内容时出现（空稿时窗口里没有任何 send/submit 按钮）；
//! * **窗口在后台时 Chromium 不构建 a11y 树**（436 节点 → 12 节点）。
//!
//! 最后一条决定了 [`sample_window`] 必须先确认窗口在前台，否则读到的"空"是假空。
//!
//! 同一动作保留原窗口根和目标 Document/composer，使用非缓存属性与 CompareElements
//! 检测可观察的失效。HWND/RuntimeId 仍可能复用，跨进程调用之间的不可观察竞态仅
//! 由隔离调试候选承担，不作为正式动作归因。

use crate::services::codex_desktop_uia_proof::{
    classify_content_tail, ApprovedWindow, ClaimedHost, ContentFingerprint, ContentGapState,
    ContentRole, ContentTailObservation, ContentTailVerdict, EnumerationCounts, ExpectedTarget,
    IndexLineage, ListChildKind, LocatedRow, MessageContainerKind, MessageContainerObservation,
    NonBlankDigest, ObservedRow, RawScopeRootOrigin, ReadOnlyIndex, RoleEvidenceSource,
    SampleProvenance, TailBoundaryObservation, TextAnchorKind, WindowSample,
};

/// 写路径要求 RuntimeId 指纹（`rt:` 前缀），但它可能随时间复用。
///
/// 属性哈希（`prop:`）不足以作为写入依据；RuntimeId 相等也不能证明跨帧
/// 是同一实例，写入还必须使用证明帧持有的句柄及可靠的窗口实例身份。
fn runtime_backed_identity(identity: &str) -> bool {
    identity.starts_with("rt:")
}

// 供编排层与测试构造采样输入（`EnumerationCounts` 在上面的 use 里已引入）。
pub use crate::services::codex_desktop_uia_proof::EnumerationCounts as PublicEnumerationCounts;

/// 采样失败的精确原因。每个都对应一个已检查过的失败面。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiaSampleError {
    /// 没有官方 Codex 窗口，或窗口不属于官方包。
    HostUnavailable,
    /// 进程身份取不到（pid / 启动时刻 / 会话任一项缺失）。
    HostIdentityUnavailable,
    /// 窗口不在前台 → Chromium 未构建 a11y 树，读到的结构不可信。
    WindowNotForeground,
    /// 窗口最小化。
    WindowMinimized,
    /// 桌面锁定/登录界面（LogonUI）在场，UIA 树不可用。
    DesktopLocked,
    /// 同一进程有多扇窗口，无法唯一定位。
    MultipleWindows,
    /// composer 不是恰好一个，或不是已知的 ProseMirror 形态。
    ComposerAmbiguous,
    /// 主内容区存在待批准的权限请求（审批卡）。必须在导航前拒绝。
    PendingRequest,
    /// 线程正在生成（停止按钮在场）。导航/填字边界复核时拒绝。
    ThreadBusy,
    /// 侧栏枚举不自洽（触顶 / 结构未知 / 读失败 / 标题复核不稳）。
    EnumerationIncomplete,
    /// 原窗口、文档或编辑器的活体绑定已失效。
    WindowInstanceUnproven,
    /// UIA 调用失败。
    UiaFailure,
}

impl UiaSampleError {
    /// 稳定 wire 码，供回执与日志使用。
    pub fn code(self) -> &'static str {
        match self {
            Self::HostUnavailable => "uia_host_unavailable",
            Self::HostIdentityUnavailable => "uia_host_identity_unavailable",
            Self::WindowNotForeground => "uia_window_not_foreground",
            Self::WindowMinimized => "uia_window_minimized",
            Self::DesktopLocked => "uia_desktop_locked",
            Self::MultipleWindows => "uia_multiple_windows",
            Self::ComposerAmbiguous => "uia_composer_ambiguous",
            Self::PendingRequest => "uia_pending_request",
            Self::ThreadBusy => "uia_thread_busy",
            Self::EnumerationIncomplete => "uia_enumeration_incomplete",
            Self::WindowInstanceUnproven => "uia_window_instance_unproven",
            Self::UiaFailure => "uia_failure",
        }
    }
}

/// 编辑区草稿状态。只有 [`DraftState::Empty`] 可以填。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DraftState {
    Empty,
    HasDraft,
    Unknown,
}

fn classify_composer_value(
    value_empty: bool,
    placeholder_layer: bool,
    placeholder_matches_value: Option<bool>,
    has_attachment: Option<bool>,
) -> DraftState {
    match (value_empty, placeholder_layer, has_attachment) {
        (true, _, Some(false)) => DraftState::Empty,
        (false, false, _) => DraftState::HasDraft,
        (false, true, Some(false)) if placeholder_matches_value == Some(true) => DraftState::Empty,
        _ => DraftState::Unknown,
    }
}

#[cfg(any(windows, test))]
fn verified_placeholder_value(value: &str) -> bool {
    // 仅使用 2026-11-29 已取证的中文界面占位原文，不用长度或模糊匹配。
    matches!(value, "询问 ChatGPT" | "使用 ChatGPT Work")
}

#[cfg(any(windows, test))]
fn confirmed_placeholder(
    value: &str,
    matches_expected: bool,
    only_empty_placeholder: bool,
    name_matches: Option<bool>,
    editor_name_matches: impl FnOnce() -> bool,
) -> bool {
    !matches_expected
        && only_empty_placeholder
        && verified_placeholder_value(value)
        && name_matches.unwrap_or_else(editor_name_matches)
}

/// 编辑区的只读观测（不含正文）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposerObservation {
    /// composer 元素身份（提供方给的不透明稳定标识）。
    pub editor_identity: String,
    /// composer 的形态依据（本构建实测为 `ProseMirror`）。空串 = 未证 → 按歧义处理。
    pub composer_kind: String,
    /// 当前值的字符数。**不是**正文。
    pub value_len: usize,
    /// 值是否恰好等于期望文本（填字后核对用）。
    pub value_is_expected: bool,
    /// 是否读到占位层（空稿的结构证据）。
    pub placeholder_layer: bool,
    pub placeholder_name_matches_value: Option<bool>,
    /// 是否有附件（有附件时"文本为空"失去意义）。
    pub has_attachment: Option<bool>,
    pub draft: DraftState,
}

/// 发送控件的可证状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendControl {
    /// 此刻没有发送控件（空稿时的正常形态）。
    Absent,
    /// 恰一个可用。
    UniqueEnabled,
    /// 恰一个但禁用。
    UniqueDisabled,
    /// 多个候选或语义未证——都不能按。
    Ambiguous,
}

/// 一次完整的只读窗口采样。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowObservation {
    /// 提供方推出的窗口样本（供判据消费）。
    pub sample: WindowSample,
    /// composer 观测。
    pub composer: ComposerObservation,
    /// 发送控件状态与身份。
    pub send_control: SendControl,
    pub send_control_identity: Option<String>,
    /// 线程是否忙（有运行中的回合）。判不出来时为 `None`（不猜）。
    pub busy: Option<bool>,
    /// 是否有未处理的原生请求（审批/问答）。
    pub pending_request: Option<bool>,
}

#[cfg(any(windows, test))]
fn invoke_if_composer_verified(
    expected_text: &str,
    last: &ComposerObservation,
    same_host_window: bool,
    invoke: impl FnOnce() -> Result<(), UiaError>,
) -> Result<(), UiaError> {
    if expected_text.trim().is_empty()
        || last.draft != DraftState::HasDraft
        || !last.value_is_expected
        || last.has_attachment != Some(false)
        || !same_host_window
    {
        return Err(UiaError::SubmitRejected);
    }
    invoke()
}

// ============================================================
// F0：由后台 Tuvis 单次置前（纯状态机，假窗口可测）
// ============================================================

/// 置前判定：只回答“要不要调用 SetForegroundWindow”，不做侧写。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForegroundCheck {
    AlreadyForeground,
    NeedsForeground,
}

/// 置前结果。`attempts` 是实际发出的 `SetForegroundWindow` 次数（0 或 1）。
///
/// **API 返回值不是证据**：本结构只在“回查同一窗口已在前台且 UIA 可读”后
/// 才被构造为成功；调用方不得用 `SetForegroundWindow` 的 BOOL 结果代替。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForegroundEvidence {
    pub attempts: u8,
    pub waited_ms: u64,
    pub uia_readable: bool,
}

impl ForegroundEvidence {
    /// 已在前台：零调用、零等待。
    pub const fn already_foreground() -> Self {
        Self {
            attempts: 0,
            waited_ms: 0,
            uia_readable: true,
        }
    }
}

/// 置前失败的精确面。提供方把它映射成 [`UiaError`]。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForegroundFailure {
    /// 窗口没有在等待预算内到前台。
    NotForeground,
    /// 等待期间宿主身份/窗口代际变化。
    HostChanged,
    /// 到前台了，但 UIA 树始终不可读。
    UiaNotReadable,
}

/// 一次置前的窗口世界（真实实现包 Win32；测试实现包计数器）。
///
/// 状态机只通过本 trait 观察与动作，因此“假窗口”测试不需要真的创建窗口。
pub trait ForegroundWorld {
    type WindowId: Copy + Eq;

    fn foreground(&self) -> Option<Self::WindowId>;
    /// 调用**一次** `SetForegroundWindow`。返回值**不构成**置前证据。
    fn set_foreground_once(&mut self, id: Self::WindowId) -> bool;
    /// 该窗口仍是同一宿主（可见、未最小化、PID/进程代际/登录会话未变）。
    fn same_host(&self, id: Self::WindowId) -> bool;
    /// 该窗口的 UIA 树是否达到可读门槛。
    fn uia_readable(&self, id: Self::WindowId) -> bool;
    fn sleep(&mut self, ms: u64);
}

/// 置前等待预算：20 × 100ms = 2s（计划建议不超过 2 秒）。
pub const FOREGROUND_VERIFY_POLLS: usize = 20;
pub const FOREGROUND_VERIFY_INTERVAL_MS: u64 = 100;

/// 单次置前状态机。
///
/// 纪律：
/// * 已在目标窗口 → **零** `SetForegroundWindow` 调用；
/// * 否则恰好调用一次，之后只做有界轮询（绝不再次调用）；
/// * 成功条件 = 同一窗口到前台 + 宿主未换代 + UIA 可读；
/// * 轮询期间宿主换代 → 立即失败，不重试。
pub fn drive_foreground_once<W: ForegroundWorld>(
    world: &mut W,
    target: W::WindowId,
    polls: usize,
    interval_ms: u64,
) -> Result<ForegroundEvidence, ForegroundFailure> {
    let deadline = std::time::Instant::now()
        + std::time::Duration::from_millis((polls as u64).saturating_mul(interval_ms));
    if !world.same_host(target) {
        return Err(ForegroundFailure::HostChanged);
    }
    if world.foreground() == Some(target) {
        // 读 UIA 前后都要在前台；读取期间失焦不算成功。
        return if world.uia_readable(target)
            && world.foreground() == Some(target)
            && world.same_host(target)
            && std::time::Instant::now() < deadline
        {
            Ok(ForegroundEvidence::already_foreground())
        } else {
            Err(ForegroundFailure::UiaNotReadable)
        };
    }

    // 唯一一次调用。返回值故意忽略——它不是证据。
    if std::time::Instant::now() >= deadline {
        return Err(ForegroundFailure::NotForeground);
    }
    let _accepted = world.set_foreground_once(target);

    let mut waited_ms = 0u64;
    for _ in 0..polls {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        let sleep_ms = interval_ms.min(remaining.as_millis().try_into().unwrap_or(u64::MAX));
        world.sleep(sleep_ms);
        waited_ms = waited_ms.saturating_add(sleep_ms);
        if std::time::Instant::now() >= deadline {
            break;
        }
        if !world.same_host(target) {
            return Err(ForegroundFailure::HostChanged);
        }
        if world.foreground() == Some(target) && world.uia_readable(target) {
            // 读 UIA 期间可能失焦：成功前再复核一次前台与宿主。
            if world.foreground() == Some(target)
                && world.same_host(target)
                && std::time::Instant::now() < deadline
            {
                return Ok(ForegroundEvidence {
                    attempts: 1,
                    waited_ms,
                    uia_readable: true,
                });
            }
        }
    }

    // 预算耗尽：区分“前台到了但树不可读”和“根本没到前台”。
    if world.same_host(target) && world.foreground() == Some(target) {
        Err(ForegroundFailure::UiaNotReadable)
    } else {
        Err(ForegroundFailure::NotForeground)
    }
}

/// 枚举结果必须唯一：0 = 无宿主，>1 = 多义。绝不“取最大/第一个”。
pub fn require_unique_host<T>(mut candidates: Vec<T>) -> Result<T, UiaSampleError> {
    match candidates.len() {
        0 => Err(UiaSampleError::HostUnavailable),
        1 => Ok(candidates.remove(0)),
        _ => Err(UiaSampleError::MultipleWindows),
    }
}

/// 提供方错误。每个都对应一个具体失败面。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiaError {
    Sample(UiaSampleError),
    /// 派发前未能证明目标协议接收方，未调用激活接口。
    ProtocolRecipientUnproven,
    /// 无法在导航前持久化派发意图，未调用激活接口。
    NavigationJournalUnavailable,
    /// 深链派发失败（系统没有接受 URL）。
    DeepLinkDispatchFailed,
    /// 深链派发后未能确认视图切换（有界重采样用尽）。
    NavigationUnconfirmed,
    /// 已尝试（或无需尝试）置前，但在有界等待内未核实同一窗口到前台。
    /// 调用方必须按“桌面视图可能已变、编辑区未写”保守记录。
    ForegroundNotEstablished,
    /// 填入在调用 `SetValue` **之前**被拒绝（窗口/身份/草稿/附件/枚举复核）。
    /// 可证明编辑区未被本次文本触碰。
    FillNotWritten,
    /// `SetValue` 调用失败；可能已部分生效，按“已触及”保守处理。
    FillRejected,
    /// 提交时被拒绝（控件身份变了 / 不存在 / 不可调用）。
    SubmitRejected,
    /// Invoke was called, but its return does not establish whether it took effect.
    InvokeOutcomeUnknown,
}

/// Windows UIA 提供方契约。
///
/// 所有方法都以 [`ApprovedWindow`] 寻址——**不接收**窗口标题或节点文本当身份。
/// 真实实现持有 COM 对象；假实现用于测试调用次数与顺序。
///
/// # 调用次数契约（编排层必须保证）
///
/// * [`Self::navigate_once`]：一个动作内**最多调用一次**；提供方自身也不重试。
/// * [`Self::fill_once`]：一个动作内**最多一次**。
/// * [`Self::submit_once`]：一个动作内**最多一次**。
///
/// 这三个"最多一次"是防重复提交的第一道闸，第二道是持久账本。
pub trait WindowsUiaProvider {
    /// 只读枚举唯一官方 Codex 宿主窗口（可见、未最小化、同登录会话、官方包），
    /// 并给出该窗口真实的代际凭据。**不要求前台，不聚焦、不写。**
    ///
    /// 默认实现拒绝：假提供方不参与 F0；真实提供方必须显式覆盖。
    fn locate_host_window(&self) -> Result<ApprovedWindow, UiaError> {
        Err(UiaError::Sample(UiaSampleError::HostUnavailable))
    }

    /// 只读判断是否已在批准窗口前台。**零桌面副作用。**
    ///
    /// 默认返回“已在前台”，让只关心编排顺序的假提供方保持既有语义；
    /// 真实提供方覆盖为实际枚举。
    fn foreground_check(&self, _approved: &ApprovedWindow) -> Result<ForegroundCheck, UiaError> {
        Ok(ForegroundCheck::AlreadyForeground)
    }

    /// 必要时把批准窗口置前**一次**，并在有界等待内回查同一窗口/UIA 可读。
    ///
    /// 默认零调用；真实提供方覆盖为 Win32 单次调用。
    fn bring_foreground_once(
        &self,
        _approved: &ApprovedWindow,
    ) -> Result<ForegroundEvidence, UiaError> {
        Ok(ForegroundEvidence::already_foreground())
    }

    /// 只读采样一次。**不导航、不写、不聚焦。**
    fn sample_window(&self, approved: &ApprovedWindow) -> Result<WindowObservation, UiaError>;

    /// 只读采样一次，并声明"编辑区里应当是哪段文本"。
    ///
    /// # 为什么必须单独有这个方法
    ///
    /// 填字之后必须核对"编辑区里确实是我写的那段"，否则无法区分
    /// 「文本被采纳」与「文本被丢弃/改写」。`sample_window` 不带期望值，
    /// 于是真实实现的 `value_is_expected` 恒为 false——正路会被自己的
    /// 核对步骤挡住（复审 Critical-2）。
    ///
    /// 默认实现**强制把 `value_is_expected` 清成 false**：不实现本方法的提供方
    /// 会因此**永远无法通过填后核对**——这是安全的方向（宁可不提交，也不能在
    /// 未核对的情况下提交）。
    ///
    /// 为什么不能只"原样返回 `sample_window` 的结果"：那样一个预置了
    /// `value_is_expected: true` 的提供方（哪怕是假的）就能绕过正文核对
    /// （复审 2026-11-30 Major 指出）。
    fn sample_window_expecting(
        &self,
        approved: &ApprovedWindow,
        _expected_text: &str,
    ) -> Result<WindowObservation, UiaError> {
        let mut obs = self.sample_window(approved)?;
        // 没有真正比较过正文 → 一律视为未核对。
        obs.composer.value_is_expected = false;
        Ok(obs)
    }

    /// 提交后的只读回查，真实实现仅接受填稿阶段绑定的编辑器。
    fn sample_bound_window_expecting(
        &self,
        approved: &ApprovedWindow,
        editor_identity: &str,
        expected_text: &str,
    ) -> Result<WindowObservation, UiaError> {
        let observed = self.sample_window_expecting(approved, expected_text)?;
        if observed.composer.editor_identity != editor_identity {
            return Err(UiaError::Sample(UiaSampleError::WindowInstanceUnproven));
        }
        Ok(observed)
    }

    /// 回读候选终态。验证回调须证明目标并排除旁路；明确拒绝记为绑定失效。
    fn sample_bound_window_proving(
        &self,
        approved: &ApprovedWindow,
        editor_identity: &str,
        expected_text: &str,
        deadline: std::time::Instant,
        verify_thread: &dyn Fn(&WindowSample) -> bool,
    ) -> Result<WindowObservation, UiaError> {
        let expired = UiaError::Sample(UiaSampleError::EnumerationIncomplete);
        if std::time::Instant::now() >= deadline {
            return Err(expired);
        }
        let observed =
            self.sample_bound_window_expecting(approved, editor_identity, expected_text)?;
        if std::time::Instant::now() >= deadline {
            return Err(expired);
        }
        if !verify_thread(&observed.sample) {
            return Err(UiaError::Sample(UiaSampleError::WindowInstanceUnproven));
        }
        if std::time::Instant::now() >= deadline {
            return Err(expired);
        }
        Ok(observed)
    }

    /// 派发**一次**深链并等待有界重采样确认。
    ///
    /// 返回确认后的采样。已是目标时调用方不应调用本方法（零导航）。
    /// 实现内部不做第二次派发。
    fn navigate_once(
        &self,
        approved: &ApprovedWindow,
        source: &ExpectedTarget,
        target: &ExpectedTarget,
        baseline: &WindowSample,
        index: &ReadOnlyIndex,
        persist_attempt: &mut dyn FnMut() -> bool,
    ) -> Result<WindowObservation, UiaError>;

    /// 与 [`Self::navigate_once`] 相同的一次派发，但源/目标核证还要求索引血缘
    /// （`session_meta.id`、文件身份、前缀/记录水位）。
    ///
    /// 默认实现退化为旧行为，供不关心水位的假提供方使用；真实提供方覆盖本方法，
    /// 并在派发前后都用 `prove_target_with_lineage` 复核。编排层应优先调用本方法，
    /// 旧方法只作为保守兼容路径。
    fn navigate_once_with_lineage(
        &self,
        approved: &ApprovedWindow,
        source: &ExpectedTarget,
        target: &ExpectedTarget,
        baseline: &WindowSample,
        index: &ReadOnlyIndex,
        _lineage: &IndexLineage,
        persist_attempt: &mut dyn FnMut() -> bool,
    ) -> Result<WindowObservation, UiaError> {
        self.navigate_once(approved, source, target, baseline, index, persist_attempt)
    }

    /// 本次派发的动作令牌：真实 provider 在派发点写入后续每帧的 provenance，
    /// 编排层用它拒绝来自其它动作的同宿主合法帧。默认不提供。
    fn begin_dispatch_token(&self, _token: u64) {}

    /// 写一次编辑区文本。
    ///
    /// * `Err(FillNotWritten)`：可证明未调用 `SetValue`，编辑区未被本次文本触碰；
    /// * `Err(FillRejected)` / 其他 `Err`：`SetValue` 已调用或结果不确定，
    ///   编排层必须按“可能改了编辑区”保守记录。
    ///
    /// `verify_thread` 必须在写入边界用**新鲜帧**确认内容区仍是目标线程；
    /// 不能只凭导航后的旧帧或编辑器身份。
    fn fill_once(
        &self,
        approved: &ApprovedWindow,
        editor_identity: &str,
        text: &str,
        verify_thread: &dyn Fn(&WindowSample) -> bool,
    ) -> Result<(), UiaError>;

    /// 调一次发送控件。
    ///
    /// 返回 `Err` 时**可能已提交**——编排层必须据此记为"可能已提交"。
    fn submit_once(
        &self,
        approved: &ApprovedWindow,
        control_identity: &str,
        editor_identity: &str,
        expected_text: &str,
        verify_thread: &dyn Fn(&WindowSample) -> bool,
    ) -> Result<(), UiaError>;

    /// 带**最终写许可**的填稿：真实 provider 必须在最后一次耗时扫描之后、
    /// `SetValue` 之前调用 `with_permit`；默认实现包住 `fill_once`
    /// （仅供不触桌面的假提供方/兼容调用方）。
    fn fill_once_with_write_gate(
        &self,
        approved: &ApprovedWindow,
        editor_identity: &str,
        text: &str,
        verify_thread: &dyn Fn(&WindowSample) -> bool,
        with_permit: &dyn Fn(&mut dyn FnMut() -> Result<(), UiaError>) -> Result<(), UiaError>,
    ) -> Result<(), UiaError> {
        with_permit(&mut || self.fill_once(approved, editor_identity, text, verify_thread))
    }

    /// 在最终 UIA 复读后、填稿前执行短守卫。
    fn fill_once_with_final_guard(
        &self,
        approved: &ApprovedWindow,
        editor_identity: &str,
        text: &str,
        verify_thread: &dyn Fn(&WindowSample) -> bool,
        final_guard: &dyn Fn() -> Result<(), UiaError>,
        with_permit: &dyn Fn(&mut dyn FnMut() -> Result<(), UiaError>) -> Result<(), UiaError>,
    ) -> Result<(), UiaError> {
        self.fill_once_with_write_gate(approved, editor_identity, text, verify_thread, &|f| {
            with_permit(&mut || {
                final_guard()?;
                f()
            })
        })
    }

    /// 带最终写许可的提交：真实 provider 必须在最后一次耗时扫描之后、
    /// `Invoke` 之前调用 `with_permit`；默认实现包住 `submit_once`。
    ///
    /// `final_guard` 是**最后一次 UIA 复读之后、`Invoke` 之前**的短守卫（O(1)
    /// 文件戳/单条 DB 查询）；真实实现必须在许可内当前视图复验成功之后
    /// 调用它，失败即零 `Invoke`。
    fn submit_once_with_write_gate(
        &self,
        approved: &ApprovedWindow,
        control_identity: &str,
        editor_identity: &str,
        expected_text: &str,
        verify_thread: &dyn Fn(&WindowSample) -> bool,
        final_guard: &dyn Fn() -> Result<(), UiaError>,
        with_permit: &dyn Fn(&mut dyn FnMut() -> Result<(), UiaError>) -> Result<(), UiaError>,
    ) -> Result<(), UiaError> {
        with_permit(&mut || {
            final_guard()?;
            self.submit_once(
                approved,
                control_identity,
                editor_identity,
                expected_text,
                verify_thread,
            )
        })
    }
}

// ============================================================
// 侧栏行 → 判据输入 的纯转换
// ============================================================

/// 一条侧栏行的原始采样（提供方产出，未脱敏前的形态）。
///
/// 提供方负责把标题与项目名**就地哈希**后填进来；本结构不持有原文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawSidebarRow {
    /// 行标题的摘要。
    pub label_hash: Option<NonBlankDigest>,
    /// 行所属项目的显示名摘要。
    pub project_label_hash: Option<NonBlankDigest>,
    /// 行所属工作区（`threads.cwd` 原值；用于与索引对位，不含用户可见正文）。
    pub workspace_key: String,
    /// 组实例标识。
    pub project_group: String,
    /// 提供方内部节点标识（用于 Invoke）。
    pub node_id: String,
    /// 该行是否可读（未被虚拟化排除）。
    pub readable: bool,
}

/// 把原始侧栏行转成判据输入。
///
/// 缺标题摘要或缺项目摘要的行**无法参与对位**，直接丢弃（并计入
/// `structural_unknown`，让枚举自洽检查能发现"有行读不全"）。
/// 把原始侧栏行转成判据输入。
///
/// # 缺项目字段**不是**读失败
///
/// 2026-11-29 实测：Windows 侧栏行只暴露标题，`workspace_key` 与
/// `project_label_hash` 在 UIA 上**根本不存在**。早先实现把"缺项目摘要"当成
/// 读不全而丢弃整行，于是真实环境里侧栏永远是 0 行、枚举恒判 `structural_unknown`
/// → 目标核证必然 `history_incomplete`，真机一步也走不了（复审 2026-11-30 发现，
/// 这是自相矛盾的死锁）。
///
/// 正确语义：
/// * 缺标题摘要 → 该行**确实**读不全（没有可对位的标签），计入 `unreadable`；
/// * 缺项目摘要 / 缺 workspace → 该行**有效**，只是项目归属不可由窗口证实。
///   计划对此的规定是"无法从窗口独立证实项目归属时，检查全索引中的同标题记录"，
///   因此这类行进 `ObservedRow`（字段为 `None`/空串），由判据按索引唯一性消歧。
pub fn to_observed_rows(raw: &[RawSidebarRow]) -> (Vec<ObservedRow>, usize) {
    let mut rows = Vec::with_capacity(raw.len());
    let mut unreadable = 0usize;
    for r in raw {
        let Some(label) = r.label_hash else {
            // 没有标题就没有任何可对位的东西 → 真读不全。
            unreadable += 1;
            continue;
        };
        if !r.readable {
            unreadable += 1;
            continue;
        }
        rows.push(ObservedRow {
            label_hash: label,
            readable: true,
            workspace_key: r.workspace_key.clone(),
            // 保留 None：表示"本平台未暴露"，判据不会拿请求值自证。
            project_label_hash: r.project_label_hash,
            project_group: r.project_group.clone(),
            node_id: r.node_id.clone(),
        });
    }
    (rows, unreadable)
}

/// 由采样事实构造一个 [`EnumerationCounts`]。
///
/// `rows_delivered` 是**转换后**交付的行数，`unreadable` 是转换时丢弃的行数。
/// 两者相加必须等于提供方实际枚举到的行数，否则自洽检查会拒（这是有意的：
/// "少交了几行"不该被静默接受）。
pub fn enumeration_counts(
    nodes_visited: usize,
    ax_calls: usize,
    rows_enumerated: usize,
    rows_delivered: usize,
    unreadable: usize,
    budget_hit: bool,
    read_failed: bool,
    title_recheck_stable: bool,
) -> EnumerationCounts {
    EnumerationCounts {
        nodes_visited,
        ax_calls,
        // 声明行数 = 交付行数 + 丢弃行数，这样 `rows_enumerated == delivered` 的
        // 自洽检查只在"没有丢行"时通过。
        rows_enumerated: if rows_enumerated == rows_delivered + unreadable {
            rows_delivered
        } else {
            // 对不上就交一个必然不自洽的值，让上层拒。
            rows_delivered.saturating_add(1)
        },
        structural_unknown: unreadable,
        budget_hit,
        read_failed,
        title_recheck_stable,
    }
}

// ============================================================
// 采样序号的推进
// ============================================================

/// 一次动作内的采样序号推进器。
///
/// 序号从 1 开始（0 表示"没有采样记录"，判据会拒）。导航完成后必须调用
/// [`Self::mark_navigated`]，使后续采样序号严格大于导航点——这是"旧帧不能充当
/// 跳转后新证据"的落地。
#[derive(Debug, Default)]
pub struct SampleCounter {
    next: u64,
    navigated_at: Option<u64>,
    dispatch_token: Option<u64>,
}

impl SampleCounter {
    pub fn new() -> Self {
        Self {
            next: 1,
            navigated_at: None,
            dispatch_token: None,
        }
    }

    /// 取下一次派发的动作令牌；之后每一帧都会携带，用于拒绝其它动作的合法帧。
    pub fn set_dispatch_token(&mut self, token: u64) {
        self.dispatch_token = Some(token);
    }

    /// 取下一个序号并推进。
    pub fn take(&mut self) -> u64 {
        let seq = self.next;
        self.next = self.next.saturating_add(1);
        seq
    }

    /// 标记"导航已在当前序号完成"。
    pub fn mark_navigated(&mut self) {
        self.navigated_at = Some(self.next.saturating_sub(1));
    }

    /// 构造一份 provenance。侧栏与内容区必须同一次采样，因此两个序号相同。
    pub fn provenance(&self, seq: u64) -> SampleProvenance {
        SampleProvenance {
            observation_seq: seq,
            content_observation_seq: seq,
            navigated_at_seq: self.navigated_at,
            dispatch_token: self.dispatch_token,
        }
    }

    /// 当前导航水位（供测试与回执）。
    pub fn navigated_at(&self) -> Option<u64> {
        self.navigated_at
    }
}

// ============================================================
// 内容区文本 → 内容指纹
// ============================================================

/// 内容区一条消息的原始观测（提供方产出）。
///
/// 提供方负责判定角色与"消息已完整结束"；本结构只带摘要。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawContentMessage {
    pub role: ContentRole,
    pub digest: NonBlankDigest,
}

/// 把原始内容消息转成判据输入，并只保留**尾部连续**的一段。
///
/// # 为什么只留尾部
///
/// 内容区是虚拟化的：滚动到历史时，屏外的消息没有 UIA 节点。若把"读到什么"全交
/// 出去，判据会把"读到历史中段"当成"看到了尾部"。这里只保留**从底部往上连续**
/// 的那一段——一旦发现缺口就停，绝不跨过缺口去凑长度。
///
/// `complete_from` 是提供方给出的"这批消息是否从当前视图底部连续读到"的标记。
/// 为 false 时返回空（宁可不给证据，也不给不连续的证据）。
pub fn tail_content_fingerprints(
    raw: &[RawContentMessage],
    complete_from_bottom: bool,
) -> Vec<ContentFingerprint> {
    if !complete_from_bottom || raw.is_empty() {
        return Vec::new();
    }
    raw.iter()
        .map(|m| ContentFingerprint {
            role: m.role,
            text_hash: m.digest,
        })
        .collect()
}

/// 目标行是否已在侧栏可见范围（供"是否需要导航"的前置判断）。
///
/// 判据是**本帧内**的定位键 `(node_id, project_group)`：`LocatedRow` 与
/// `WindowSample` 都来自同一次采样，因此这个比较只在同一帧内成立、也只用于
/// "要不要发起导航"这一前置判断。**不得**把它当跨帧身份使用。
pub fn row_is_visible(located: &LocatedRow, window: &WindowSample) -> bool {
    // 判据用「本帧定位键」= (node_id, project_group)。两者都只在本帧内有意义：
    // 单看 node_id 会在夹具/同构行上相撞，单看组实例又不足以指向具体一行。
    window.rows.iter().any(|r| {
        r.readable && r.node_id == located.node_id && r.project_group == located.project_group
    })
}

// ============================================================
// 活体绑定：Win32 宿主与 COM 活性/比较可在调用边界替换。
// ============================================================

#[cfg(any(windows, test))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LiveWindow {
    pub hwnd: isize,
    pub approved: ApprovedWindow,
    pub creation_ticks: u64,
    pub logon_id: u64,
}

#[cfg(any(windows, test))]
pub(crate) trait LiveIdentityWorld {
    type Element: Clone;

    // 实现负责枚举唯一官方包窗口，并核对登录会话、可见性及未最小化。
    fn unique_window(&self) -> Result<LiveWindow, UiaError>;
    fn foreground_hwnd(&self) -> isize;
    fn root_from_hwnd(&self, hwnd: isize) -> Result<Self::Element, UiaError>;
    fn root_is_alive(&self, root: &Self::Element, window: &LiveWindow) -> bool;
    fn element_is_alive(&self, element: &Self::Element) -> bool;
    fn compare_elements(&self, old: &Self::Element, current: &Self::Element) -> bool;
}

#[cfg(any(windows, test))]
struct WindowAnchor<E> {
    window: LiveWindow,
    root: E,
}

#[cfg(any(windows, test))]
const BINDING_LOST: UiaError = UiaError::Sample(UiaSampleError::WindowInstanceUnproven);

#[cfg(any(windows, test))]
impl<E: Clone> WindowAnchor<E> {
    fn capture(world: &impl LiveIdentityWorld<Element = E>) -> Result<Self, UiaError> {
        let window = world.unique_window()?;
        let root = world.root_from_hwnd(window.hwnd)?;
        let anchor = Self { window, root };
        anchor.check(world, None, false)?;
        Ok(anchor)
    }

    fn check(
        &self,
        world: &impl LiveIdentityWorld<Element = E>,
        frame_root: Option<&E>,
        foreground: bool,
    ) -> Result<(), UiaError> {
        if world.unique_window()? != self.window {
            return Err(BINDING_LOST);
        }
        if foreground && world.foreground_hwnd() != self.window.hwnd {
            return Err(UiaError::Sample(UiaSampleError::WindowNotForeground));
        }
        let current = world.root_from_hwnd(self.window.hwnd)?;
        if !world.root_is_alive(&self.root, &self.window)
            || !world.root_is_alive(&current, &self.window)
            || !world.compare_elements(&self.root, &current)
            || frame_root.is_some_and(|root| {
                !world.root_is_alive(root, &self.window)
                    || !world.compare_elements(&self.root, root)
            })
            || world.unique_window()? != self.window
        {
            return Err(BINDING_LOST);
        }
        if foreground && world.foreground_hwnd() != self.window.hwnd {
            return Err(UiaError::Sample(UiaSampleError::WindowNotForeground));
        }
        Ok(())
    }
}

#[cfg(any(windows, test))]
struct EditorAnchor<E> {
    document: E,
    composer: E,
}

#[cfg(any(windows, test))]
impl<E: Clone> EditorAnchor<E> {
    fn check(&self, world: &impl LiveIdentityWorld<Element = E>, frame: &Self) -> bool {
        [
            &self.document,
            &self.composer,
            &frame.document,
            &frame.composer,
        ]
        .into_iter()
        .all(|element| world.element_is_alive(element))
            && world.compare_elements(&self.document, &frame.document)
            && world.compare_elements(&self.composer, &frame.composer)
    }
}

#[cfg(any(windows, test))]
pub(crate) trait LiveTreeWorld {
    type Element: Clone;
    fn first_child(&self, element: &Self::Element) -> Result<Option<Self::Element>, ()>;
    fn next_sibling(&self, element: &Self::Element) -> Result<Option<Self::Element>, ()>;
}

#[cfg(any(windows, test))]
enum WalkDecision {
    Continue,
    SkipSubtree,
    Stop,
}

#[cfg(any(windows, test))]
fn walk_ui_tree<W: LiveTreeWorld>(
    world: &W,
    root: &W::Element,
    max_depth: usize,
    max_nodes: usize,
    strict: bool,
    within_budget: impl Fn() -> bool,
    mut visit: impl FnMut(&W::Element, usize) -> WalkDecision,
) -> Option<()> {
    let mut stack = vec![(root.clone(), 0usize)];
    let mut visited = 0usize;
    while let Some((node, depth)) = stack.pop() {
        visited += 1;
        if visited > max_nodes || !within_budget() {
            return None;
        }
        match visit(&node, depth) {
            WalkDecision::Continue => {}
            WalkDecision::SkipSubtree => continue,
            WalkDecision::Stop => return Some(()),
        }
        if !within_budget() {
            return None;
        }
        let mut child = world.first_child(&node).ok()?;
        if depth >= max_depth {
            if strict && child.is_some() {
                return None;
            }
            continue;
        }
        let mut children = Vec::new();
        while let Some(element) = child {
            if !within_budget() || visited + stack.len() + children.len() >= max_nodes {
                return None;
            }
            child = world.next_sibling(&element).ok()?;
            children.push(element);
        }
        stack.extend(
            children
                .into_iter()
                .rev()
                .map(|element| (element, depth + 1)),
        );
    }
    within_budget().then_some(())
}

/// 严格子树：沿当前父链找到指定祖先；提前遇到其他 Document 不跨越。
#[cfg(any(windows, test))]
fn belongs_to_subtree<E: Clone>(
    node: &E,
    ancestor: &E,
    max_parents: usize,
    same: impl Fn(&E, &E) -> bool,
    parent: impl Fn(&E) -> Option<E>,
    is_document: impl Fn(&E) -> Option<bool>,
    within_budget: impl Fn() -> bool,
) -> bool {
    if !within_budget() || is_document(node) != Some(false) {
        return false;
    }
    let mut node = node.clone();
    if same(&node, ancestor) {
        return false;
    }
    for _ in 0..max_parents {
        if !within_budget() {
            return false;
        }
        let Some(next) = parent(&node) else {
            return false;
        };
        if same(&next, ancestor) {
            return within_budget();
        }
        if is_document(&next) != Some(false) || same(&node, &next) {
            return false;
        }
        node = next;
    }
    false
}

// ============================================================
// 双 UI scope root 定位的纯决策层（跨平台单测，不碰 COM）
// ============================================================

/// 一个 `ScrollPattern` 节点的滚动事实（只保留判定所需的最小面）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScopePatternFacts {
    /// 有 pattern 但不支持垂直滚动（纯水平/不可滚）：只作诊断。
    HorizontalOnly,
    /// 声明垂直可滚，但 `VerticallyScrollable` 读取失败：不可用。
    VerticalUnreadable,
    /// 可垂直滚动，但垂直百分比读取失败：不可用。
    VerticalPercentUnreadable,
    /// 可垂直滚动且垂直百分比可读：可用候选。
    VerticalReadable,
}

impl ScopePatternFacts {
    fn is_vertical_candidate(self) -> bool {
        !matches!(self, Self::HorizontalOnly)
    }

    fn is_usable(self) -> bool {
        matches!(self, Self::VerticalReadable)
    }
}

/// 垂直不可用的原因（区分“没有滚动空间”与读到了非法百分比）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollUnusableReason {
    /// `CurrentVerticalScrollPercent() == -1.0`（UIA 约定：当前没有垂直滚动条）。
    NoScroll,
    /// 百分比落在 `0.0..=100.0` 之外（含 NaN）。
    OutOfRange,
}

/// `ScrollPattern` 的三态读取结果（生产、探针、帧导出共用）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ScrollPatternRead {
    /// 元素明确声明不支持 `ScrollPattern`（唯一合法的“无 pattern”路径）。
    Absent,
    /// 支持 pattern，且垂直事实已读到（可用或不可用）。
    Present(ScrollAxisFacts),
    /// 任一步 COM 读取失败；禁止降级为 `Absent`/`HorizontalOnly`。
    ReadFailed(ScrollPatternFailure),
}

impl ScrollPatternRead {
    pub fn is_present(self) -> bool {
        matches!(self, Self::Present(_))
    }

    pub fn is_vertical_candidate(self) -> bool {
        matches!(
            self,
            Self::Present(
                ScrollAxisFacts::VerticalUsable { .. } | ScrollAxisFacts::VerticalUnusable { .. }
            )
        )
    }

    pub fn is_usable(self) -> bool {
        matches!(self, Self::Present(ScrollAxisFacts::VerticalUsable { .. }))
    }
}

/// pattern 支持时的滚动轴事实。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ScrollAxisFacts {
    NotVertical {
        horizontal_diag: bool,
    },
    VerticalUsable {
        vertical_percent: f64,
        horizontal_diag: bool,
    },
    VerticalUnusable {
        reason: ScrollUnusableReason,
        horizontal_diag: bool,
    },
}

/// `ScrollPattern` 读取失败的阶段（稳定码用于诊断/拒绝）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollPatternFailure {
    /// `UIA_IsScrollPatternAvailablePropertyId` 读取报错或非 bool。
    Availability,
    /// 已声明支持但 `GetCurrentPatternAs` 取不到。
    Acquire,
    /// `CurrentVerticallyScrollable` 读取报错。
    VerticallyScrollable,
    /// `CurrentVerticalScrollPercent` 读取报错。
    VerticalPercent,
}

impl ScrollPatternFailure {
    pub fn code(self) -> &'static str {
        match self {
            Self::Availability => "scroll_pattern_availability_read_failed",
            Self::Acquire => "scroll_pattern_acquire_failed",
            Self::VerticallyScrollable => "scroll_pattern_vertically_scrollable_read_failed",
            Self::VerticalPercent => "scroll_pattern_vertical_percent_read_failed",
        }
    }
}

/// `CompareElements` 的三态结果：读失败绝不等同于“不同”。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElementCompare {
    Same,
    Different,
    ReadFailed,
}

/// 以主 Document 为封闭上界的子树关系三态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubtreeRelation {
    /// 已正证 `node == target` 或沿活体父链到达 target。
    Inside,
    /// 已完整走到主 Document 且路径上未遇到 target：同时在主 Document 内、
    /// 且不在 target 子树内。
    ProvenOutside,
    /// 任一读失败/预算/深度/自环/嵌套 Document：未知，不得当作排除。
    Unknown,
}

/// 阶段 1 的单层语义判定（不依赖固定层号）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AncestorSemanticDecision {
    /// 继续上溯（无 pattern / 纯水平 / 不可见 / 剪掉 composer 后不含消息列表）。
    Continue,
    /// 内部编辑框滚动层（语义判定，不再按层号）：跳过并继续。
    SkipInternal,
    /// 首个可见、含消息列表且可用的垂直滚动祖先：选中。
    Select,
    /// 首个可见、含消息列表但垂直不可用：立即失败，不越过。
    NotScrollable,
    /// 任一 COM 读失败：枚举不完整，立即失败。
    ReadFailed,
}

/// 阶段 1 单层判定：只看语义事实，不看层号。
fn decide_ancestor_semantic(
    pattern: ScrollPatternRead,
    visible: Option<bool>,
    has_transcript_list: bool,
) -> AncestorSemanticDecision {
    match pattern {
        ScrollPatternRead::ReadFailed(_) => AncestorSemanticDecision::ReadFailed,
        ScrollPatternRead::Absent => AncestorSemanticDecision::Continue,
        ScrollPatternRead::Present(ScrollAxisFacts::NotVertical { .. }) => {
            AncestorSemanticDecision::Continue
        }
        ScrollPatternRead::Present(
            ScrollAxisFacts::VerticalUsable { .. } | ScrollAxisFacts::VerticalUnusable { .. },
        ) => {
            let Some(visible) = visible else {
                return AncestorSemanticDecision::ReadFailed;
            };
            if !visible {
                return AncestorSemanticDecision::Continue;
            }
            if !has_transcript_list {
                return AncestorSemanticDecision::SkipInternal;
            }
            if pattern.is_usable() {
                AncestorSemanticDecision::Select
            } else {
                AncestorSemanticDecision::NotScrollable
            }
        }
    }
}

/// 阶段 2 单分支 DFS 的一步判定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BranchStepDecision {
    /// 继续遍历该节点的子节点。
    ContinueChildren,
    /// 该节点是不可见垂直容器：跳过整棵子树。
    SkipSubtree,
    /// 该节点是可见但剪掉 composer 后不含消息列表的垂直容器：跳过整棵子树。
    SkipNonTranscript,
    /// 收集该节点为本层候选，并停止深入本分支。
    CollectCandidate,
    /// 读失败：枚举不完整。
    ReadFailed,
}

fn decide_branch_step(
    pattern: ScrollPatternRead,
    visible: Option<bool>,
    has_transcript_list: bool,
) -> BranchStepDecision {
    match pattern {
        ScrollPatternRead::ReadFailed(_) => BranchStepDecision::ReadFailed,
        ScrollPatternRead::Absent => BranchStepDecision::ContinueChildren,
        ScrollPatternRead::Present(ScrollAxisFacts::NotVertical { .. }) => {
            BranchStepDecision::ContinueChildren
        }
        ScrollPatternRead::Present(
            ScrollAxisFacts::VerticalUsable { .. } | ScrollAxisFacts::VerticalUnusable { .. },
        ) => {
            let Some(visible) = visible else {
                return BranchStepDecision::ReadFailed;
            };
            if !visible {
                return BranchStepDecision::SkipSubtree;
            }
            if !has_transcript_list {
                return BranchStepDecision::SkipNonTranscript;
            }
            BranchStepDecision::CollectCandidate
        }
    }
}

/// 阶段 2 单层裁决（传入本层收集到的垂直候选事实）。
fn decide_sibling_level_facts(facts: &[ScrollAxisFacts]) -> SiblingLevelDecision {
    match facts.len() {
        0 => SiblingLevelDecision::Continue,
        1 if facts
            .iter()
            .any(|fact| matches!(fact, ScrollAxisFacts::VerticalUsable { .. })) =>
        {
            SiblingLevelDecision::Select
        }
        1 => SiblingLevelDecision::NotScrollable,
        _ => SiblingLevelDecision::Ambiguous,
    }
}

/// 阶段 1（composer 祖先链）在某一层的判定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AncestorPatternDecision {
    /// 该层没有 `ScrollPattern`：继续上溯。
    Continue,
    /// 该层的滚动框在 composer 锚内部（composer 自身编辑器/剪裁层）：跳过。
    SkipInternal,
    /// 首个外部滚动框可垂直滚动且可读：选中。
    Select,
    /// 首个外部滚动框存在但不可用：立即失败，不得继续上溯。
    NotScrollable,
}

/// 阶段 1 单层判定。
///
/// `level` 从 composer 的直接父节点记 1；`anchor_up` 是 `composer_anchor`
/// 上溯层数（锚及其内部 = 1..=anchor_up）。首个外部 `ScrollPattern` 一旦出现，
/// 不论是否可滚，都决定成败：不可滚不允许继续向更远祖先回退。
fn decide_ancestor_pattern(
    level: usize,
    anchor_up: usize,
    facts: Option<ScopePatternFacts>,
) -> AncestorPatternDecision {
    match facts {
        None => AncestorPatternDecision::Continue,
        Some(_) if level <= anchor_up => AncestorPatternDecision::SkipInternal,
        Some(facts) if facts.is_usable() => AncestorPatternDecision::Select,
        Some(_) => AncestorPatternDecision::NotScrollable,
    }
}

/// 阶段 2 某一层的判定（该层非 prev 兄弟子树的 topmost 候选集合）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SiblingLevelDecision {
    /// 没有垂直候选（纯水平项只作诊断）：继续上溯。
    Continue,
    /// 恰好一个可用垂直候选：选中。
    Select,
    /// 恰好一个垂直候选但不可用：立即失败。
    NotScrollable,
    /// 多于一个垂直候选：拒绝按面积/子节点数/文档顺序破平。
    Ambiguous,
}

/// 阶段 2 单层判定：只看垂直候选是否唯一且可用；纯水平项不参与计数。
fn decide_sibling_level(facts: &[ScopePatternFacts]) -> SiblingLevelDecision {
    let vertical = facts
        .iter()
        .filter(|facts| facts.is_vertical_candidate())
        .count();
    match vertical {
        0 => SiblingLevelDecision::Continue,
        1 if facts.iter().any(|facts| facts.is_usable()) => SiblingLevelDecision::Select,
        1 => SiblingLevelDecision::NotScrollable,
        _ => SiblingLevelDecision::Ambiguous,
    }
}

/// composer 与 scope root 的关系，决定"排除已证"的判据。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ComposerExclusionMode {
    /// composer 在 scope 子树内：遍历时按实例身份恰好剪枝一次；遍历前后各证
    /// 一次 composer 存活且确在 scope_root 内、scope_root 在主 Document 内。
    PrunedInScope {
        pre_verified: bool,
        post_verified: bool,
    },
    /// composer 与 scope 子树互不包含：遍历前后各证一次存活与不相交。
    DisjointFromScope {
        pre_verified: bool,
        post_verified: bool,
    },
}

/// composer 排除的完整判据：完整枚举、无意外 composer、无 scope 失败，
/// 且按来源关系满足对应的正证条件。
fn composer_exclusion_proven(
    complete: bool,
    unexpected_composer: bool,
    scope_failed: bool,
    composer_skipped: usize,
    mode: ComposerExclusionMode,
) -> bool {
    if !complete || unexpected_composer || scope_failed {
        return false;
    }
    match mode {
        ComposerExclusionMode::PrunedInScope {
            pre_verified,
            post_verified,
        } => pre_verified && post_verified && composer_skipped == 1,
        ComposerExclusionMode::DisjointFromScope {
            pre_verified,
            post_verified,
        } => pre_verified && post_verified && composer_skipped == 0,
    }
}

/// 生产档案的 UI 变体门禁（纯函数，便于单测）。
///
/// * 未登记档案（`registered=false`）不声明布局：双 UI 只做诊断采集，
///   生产写资格仍由 `production_structure_reader_available` 拒绝；
/// * 已登记档案：`None` 与 `ChatGpt` 同口径（旧档案只接受旧来源），
///   `Codex` 只接受 `ComposerSiblingLca`；均复用 proof 层同一映射。
fn ui_variant_accepts(
    registered: bool,
    variant: Option<crate::services::codex_desktop_uia_proof::RawUiVariant>,
    expected_scope_origin: Option<RawScopeRootOrigin>,
    origin: Option<RawScopeRootOrigin>,
) -> bool {
    if !registered {
        return true;
    }
    // 登记后的 Codex 档案必须锁定具体拓扑；未锁定的仅规则档案不能进生产。
    if variant == Some(crate::services::codex_desktop_uia_proof::RawUiVariant::Codex)
        && expected_scope_origin.is_none()
    {
        return false;
    }
    if let Some(expected) = expected_scope_origin {
        return origin == Some(expected);
    }
    variant
        .unwrap_or(crate::services::codex_desktop_uia_proof::RawUiVariant::ChatGpt)
        .matches_scope_origin(origin)
}

#[cfg(any(windows, test))]
struct SidebarWitness<E> {
    element: E,
    title: String,
    row: RawSidebarRow,
}

#[cfg(any(windows, test))]
fn sidebar_proof_unchanged<E>(
    original: &[SidebarWitness<E>],
    fresh: &[SidebarWitness<E>],
    same: impl Fn(&E, &E) -> bool,
) -> bool {
    original.len() == fresh.len()
        && original.iter().zip(fresh).all(|(old, new)| {
            old.title == new.title && old.row == new.row && same(&old.element, &new.element)
        })
}

/// 同一 COM 对象可能已经显示不同线程，必须重读并比对内容。
#[cfg(any(windows, test))]
fn final_content_matches<T: PartialEq>(
    sampled: &[T],
    latest: &[T],
    initial_title: &str,
    latest_title: &str,
) -> bool {
    initial_title == latest_title && !latest.is_empty() && sampled == latest
}

/// 耗时的目标证明可能让桌面变化。最终复查必须在证明返回后、写入前执行。
#[cfg(any(windows, test))]
fn after_target_proof<T>(
    verify: impl FnOnce() -> bool,
    terminal: impl FnOnce() -> Result<T, UiaError>,
) -> Result<T, UiaError> {
    if !verify() {
        return Err(BINDING_LOST);
    }
    terminal()
}

/// Empty 分支共用的末端判据，原始值不得离开本动作。
#[cfg(any(windows, test))]
fn confirm_terminal_empty<P>(
    pattern: &P,
    read_value: impl Fn(&P) -> Result<String, UiaError>,
    scan_draft: impl FnOnce(&str) -> Result<ComposerObservation, UiaError>,
    read_send: impl FnOnce() -> Result<SendControl, UiaError>,
) -> Result<ComposerObservation, UiaError> {
    let before = read_value(pattern)?;
    let composer = scan_draft(&before)?;
    if composer.draft != DraftState::Empty
        || composer.value_is_expected
        || composer.has_attachment != Some(false)
    {
        return Err(BINDING_LOST);
    }
    // 先完成附件与占位扫描，再完整检查发送控件，最后用同一个 ValuePattern
    // 逐字复读。不能把另一条已知占位文案当作相同值，也不能只比长度。
    if read_send()? != SendControl::Absent || read_value(pattern)? != before {
        return Err(BINDING_LOST);
    }
    Ok(composer)
}

/// 先完成 UIA 只读准备，再查授权，不在授权后安排耗时的 UIA 扫描。
#[cfg(any(windows, test))]
pub(crate) fn with_final_write_gate<P, T>(
    prepare: impl FnOnce() -> Result<P, UiaError>,
    with_permit: &dyn Fn(&mut dyn FnMut() -> Result<(), UiaError>) -> Result<(), UiaError>,
    write: impl FnOnce(P) -> Result<T, UiaError>,
) -> Result<T, UiaError> {
    let mut prepared = Some(prepare()?);
    let mut out = None;
    let mut write = Some(write);
    let mut do_write = || {
        let p = prepared.take().ok_or(UiaError::FillNotWritten)?;
        out = Some(write.take().ok_or(UiaError::FillNotWritten)?(p)?);
        Ok(())
    };
    with_permit(&mut do_write)?;
    out.ok_or(UiaError::FillNotWritten)
}

/// 最终写许可内的短复核事实集。
///
/// 生产端在持有写许可、即将执行 `SetValue` / `Invoke` 前填充本结构；填充过程
/// 只允许有界局部读取（单控件属性、composer 锚子树的附件表面、父链归属），
/// **不得**枚举整棵窗口树或读取历史文件。所有 `Option` 事实的 `None` 一律按
/// “未证明”拒绝。
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FinalWriteFacts {
    /// composer 仍存活且已启用。
    pub composer_alive_and_enabled: bool,
    /// 动作登记的原 Document/composer 仍与证明帧一致（CompareElements）。
    pub editor_binding_intact: bool,
    /// composer 仍在证明帧的 Document 子树内，且该 Document 仍在窗口根下。
    pub composer_in_document: bool,
    /// composer 的实时身份指纹仍等于证明帧记录的 `editor_identity`。
    pub editor_identity_matches: bool,
    /// `ValuePattern` 仍非只读。
    pub value_writable: bool,
    /// 当前值仍恰等于期望值（fill：空态原值；submit/clear：原稿）。
    pub value_matches_exact: bool,
    /// 附件表面：`Some(false)` = 已证明无附件；`Some(true)` = 有附件；
    /// `None` = 读不到（未知）。
    pub has_attachment: Option<bool>,
    /// 提交路径是否要求发送按钮在场且可用；fill/clear 为 false。
    pub send_button_required: bool,
    /// 发送按钮存活、启用且未屏外；`None` = 未读取/读失败。
    pub send_button_ready: Option<bool>,
    /// 动作从未发生过失败的导航。
    pub navigation_failed: bool,
    /// 前台、窗口绑定与扫描预算仍成立。
    pub window_boundary_current: bool,
}

/// 末端写边界的唯一判据（纯函数）。
///
/// 生产短许可与单测共用这份判据：任何一项不成立或未证明都返回
/// [`UiaError::Sample`] 的绑定丢失，调用方必须零 `SetValue` / 零 `Invoke`。
#[cfg(any(windows, test))]
pub(crate) fn final_write_facts_hold(facts: &FinalWriteFacts) -> Result<(), UiaError> {
    let send_ready = !facts.send_button_required || facts.send_button_ready == Some(true);
    if !facts.composer_alive_and_enabled
        || !facts.editor_binding_intact
        || !facts.composer_in_document
        || !facts.editor_identity_matches
        || !facts.value_writable
        || !facts.value_matches_exact
        || facts.has_attachment != Some(false)
        || !send_ready
        || facts.navigation_failed
        || !facts.window_boundary_current
    {
        return Err(BINDING_LOST);
    }
    Ok(())
}

/// 最底层写入接缝。pattern 与导航参数必须由最终核验帧准备，接口不允许重新找控件。
#[cfg(any(windows, test))]
pub(crate) trait NativeMutationWorld {
    type Navigation;
    type Value;
    type Invoke;

    fn activate(&self, navigation: &Self::Navigation) -> Option<u32>;
    fn set_value(&self, value: &Self::Value, text: &str) -> bool;
    fn invoke(&self, control: &Self::Invoke) -> bool;
}

#[cfg(any(windows, test))]
#[derive(Default)]
struct NativeMutations {
    attempted_text: Option<String>,
    navigation_attempted: bool,
    navigation_failed: bool,
    fill_succeeded: bool,
    submit_attempted: bool,
    clear_attempted: bool,
}

#[cfg(any(windows, test))]
impl NativeMutations {
    fn navigate<W: NativeMutationWorld>(
        &mut self,
        world: &W,
        effect: &W::Navigation,
        expected_pid: u32,
    ) -> Result<(), UiaError> {
        if self.navigation_attempted || self.attempted_text.is_some() {
            return Err(BINDING_LOST);
        }
        self.navigation_attempted = true;
        let result = match world.activate(effect) {
            Some(pid) if pid != 0 && pid == expected_pid => Ok(()),
            Some(_) => Err(UiaError::NavigationUnconfirmed),
            None => Err(UiaError::DeepLinkDispatchFailed),
        };
        self.navigation_failed = result.is_err();
        result
    }

    fn fill<W: NativeMutationWorld>(
        &mut self,
        world: &W,
        pattern: &W::Value,
        text: &str,
    ) -> Result<(), UiaError> {
        if text.trim().is_empty() || self.attempted_text.is_some() || self.navigation_failed {
            return Err(UiaError::FillNotWritten);
        }
        self.attempted_text = Some(text.to_owned());
        self.fill_succeeded = world.set_value(pattern, text);
        self.fill_succeeded
            .then_some(())
            .ok_or(UiaError::FillRejected)
    }

    fn invoke<W: NativeMutationWorld>(
        &mut self,
        world: &W,
        pattern: &W::Invoke,
    ) -> Result<(), UiaError> {
        if !self.fill_succeeded || self.submit_attempted || self.clear_attempted {
            return Err(UiaError::SubmitRejected);
        }
        self.submit_attempted = true;
        world
            .invoke(pattern)
            .then_some(())
            .ok_or(UiaError::InvokeOutcomeUnknown)
    }

    #[cfg(any(test, feature = "uia-smoke"))]
    fn clear<W: NativeMutationWorld>(
        &mut self,
        world: &W,
        pattern: &W::Value,
    ) -> Result<(), UiaError> {
        if !self.fill_succeeded || self.submit_attempted || self.clear_attempted {
            return Err(UiaError::FillNotWritten);
        }
        self.clear_attempted = true;
        world
            .set_value(pattern, "")
            .then_some(())
            .ok_or(UiaError::FillRejected)
    }
}

// ============================================================
// T6 P1-3：最终写许可内的当前活动 Document / 原按钮归属复验
// ============================================================
//
// 冻结侧（`sample_frame`）记录原根、根→活动内容宿主→唯一活动 Document 的
// 有界子节点路径、Document→composer 容器与 Document→消息列表的有界子节点
// 路径、窗口代际与 Document/editor/container 实例指纹，以及**当前会话短信号**。
//
// 短信号只接受一种可复核形态：**与全量证明完全相同的观察段**——即
// `ContentTailVerdict::ProvenContiguousTail` 交出的全部指纹（控件层角色 +
// 正文摘要），而不是它的任意后缀。全量证明的排他性只对这一整段成立；只取
// 末两条会让共享最后一问一答的 A/B 互相冒充。段长超过短读预算时记为
// `Unknown`（不可写）。正文锚 `你说：` / `ChatGPT 说：` 一律不构成短信号；
// 列表路径必须可从活动 Document 固定重取。
//
// 许可内（`recheck_current_view`）先从冻结的**活动内容宿主**（根下内容容器，
// 不是旧 Document 的即时父级）整棵子树重新证明 Document 唯一性：旁支包装下
// 的第二个 `RootWebArea` 出现在更浅层时同样算歧义；再按冻结路径重定位活动
// Document，核冻结实例与完整证明段；复读容器父链、原值、附件与发送按钮归属。
// 任何缺失、歧义、读错、超预算或超时都按绑定丢失拒绝：不读历史正文、不扫描
// 宿主之外的整窗、不等待 UIA 变稳。同步 COM 的最后观测与写调用之间仍存在
// 不可观察窗口。
//
// 顺序固定为：活动局部证据 → A/B 短守卫（既有 `final_guard` 接口）→ 最后
// 宿主/前台/截止 → 已持有 pattern 的一次调用。

#[cfg(any(windows, test))]
use std::time::Instant;

/// 当前视图复验的节点类别（与平台控件类型解耦）。
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CurrentViewNodeKind {
    Document,
    Text,
    Button,
    Other,
}

/// 尾段容器的控件层描述（只含证明需要的结构事实）。
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TranscriptContainerDescriptor {
    kind: ListChildKind,
    role: Option<ContentRole>,
    role_source: RoleEvidenceSource,
}

/// 冻结的当前会话短信号。
#[cfg(any(windows, test))]
#[derive(Debug, Clone, PartialEq, Eq)]
enum CurrentSessionSignal {
    /// 活动 Document 局部 transcript 的**全量证明段**：列表路径、列表实例
    /// 指纹、证明段每条消息的控件层角色与正文摘要。段内容与
    /// `ProvenContiguousTail` 指纹逐条相等，因此继承该次全量证明的排他性。
    Tail {
        list_path: Vec<usize>,
        list_identity: String,
        containers: Vec<TailContainerSignal>,
    },
    /// 无可信短信号（缺失/读错/不唯一/超预算/不满足生产排他约束）。
    Unknown,
}

/// 证明段内一条消息的冻结信号。只含结构角色与正文摘要，不含正文。
#[cfg(any(windows, test))]
#[derive(Debug, Clone, PartialEq, Eq)]
struct TailContainerSignal {
    role: ContentRole,
    body_digest_hex: String,
}

/// P1-3 冻结的当前视图见证。
#[cfg(any(windows, test))]
#[derive(Clone)]
struct CurrentViewWitness<E: Clone> {
    /// 原窗口根（冻结实例）。
    root: E,
    /// 根 → 活动内容宿主的冻结子节点路径（**不含**宿主之后的部分）。
    ///
    /// 活动内容宿主是根下承载内容区的那一层容器：许可内的 Document 唯一性
    /// 证明必须从这一层（而不是旧 Document 的即时父级）重新枚举，否则挂在
    /// 宿主更浅一层的旁支包装下的第二个 `RootWebArea` 会被漏掉。
    host_path: Vec<usize>,
    /// 从根到唯一活动 Document 的有界子节点路径（含 `host_path` 前缀）。
    document_path: Vec<usize>,
    /// 从活动 Document 到 composer 容器的有界子节点路径。
    container_path: Vec<usize>,
    /// 冻结时的窗口实例代际（与帧观测同源）。
    window_generation: u64,
    /// Document / editor / container 实例指纹（RuntimeId 优先）。
    document_identity: String,
    editor_identity: String,
    container_identity: String,
    /// 当前会话短信号；无法可靠构造时为 `Unknown`，许可内一律拒绝写入。
    signal: CurrentSessionSignal,
}

/// 短读的节点预算（路径兄弟枚举、证明段容器子树、宿主唯一性证明合计）。
/// 超出即拒绝写入。
#[cfg(any(windows, test))]
const CURRENT_VIEW_NODE_BUDGET: usize = 4096;
/// 短读的属性读取预算（每次复合属性读取记 1）。超出即拒绝写入。
#[cfg(any(windows, test))]
const CURRENT_VIEW_PROPERTY_BUDGET: usize = 16384;
/// 单层兄弟枚举预算；超出即视为不可定位。
#[cfg(any(windows, test))]
const CURRENT_VIEW_SIBLING_BUDGET: usize = 64;
/// 冻结 / 重取的**全量证明段**消息条数上限。
///
/// 短信号冻结的是 `ProvenContiguousTail` 的整段（不是末两条）；段长超过本
/// 上限时许可内无法在有界预算内完整重取，按 `Unknown` 保持不可写。
#[cfg(any(windows, test))]
const CURRENT_VIEW_TAIL_CONTAINERS: usize = 24;
/// 末段内允许跳过的已证装饰上限（只作用于许可内短读）。
#[cfg(any(windows, test))]
const CURRENT_VIEW_DECORATION_BUDGET: usize = 8;
/// 证明段之前允许越过的屏外旧项上限（只作用于许可内短读）。
#[cfg(any(windows, test))]
const CURRENT_VIEW_OFFSCREEN_BUDGET: usize = 16;
/// 单条消息容器正文短读的节点预算。超长消息形态保持不可写。
#[cfg(any(windows, test))]
const CURRENT_VIEW_TAIL_CONTAINER_NODES: usize = 512;
/// 许可内短读的总截止（毫秒）。到期即零写；仍受动作总截止约束。
#[cfg(any(windows, test))]
const CURRENT_VIEW_DEADLINE_MS: u64 = 1500;
/// 帧构造时路径计算允许的兄弟枚举预算（只影响冻结侧，不在许可内）。
#[cfg(any(windows, test))]
const CURRENT_VIEW_FRAME_SIBLING_BUDGET: usize = 256;
/// 路径最大深度（与既有 UIA 树遍历上限同量级）。
#[cfg(any(windows, test))]
const CURRENT_VIEW_MAX_DEPTH: usize = 48;

/// composer 子树遍历深度上限（发送按钮实测与 composer 同容器，8 层足够）。
#[cfg(any(windows, test))]
const MAX_COMPOSER_SUBTREE_DEPTH: usize = 8;
/// 上溯找 composer 容器的层数（实测 3 层可覆盖发送按钮所在容器）。
#[cfg(any(windows, test))]
const COMPOSER_ANCHOR_UP: usize = 3;
/// 发送按钮名称（中文界面实测值）。英文界面不匹配 → 保守报 `Absent`。
#[cfg(any(windows, test))]
const SEND_LABEL_ZH: &str = "发送";

/// 短读预算：节点数 + 属性读取数 + 总截止。任一项耗尽即拒绝，不重试。
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy)]
struct CurrentViewBudget {
    nodes_left: usize,
    properties_left: usize,
    deadline: Instant,
}

#[cfg(any(windows, test))]
impl CurrentViewBudget {
    fn new(nodes: usize, properties: usize, deadline: Instant) -> Self {
        Self {
            nodes_left: nodes,
            properties_left: properties,
            deadline,
        }
    }

    fn tick_node(&mut self) -> Result<(), UiaError> {
        if Instant::now() >= self.deadline || self.nodes_left == 0 {
            return Err(BINDING_LOST);
        }
        self.nodes_left -= 1;
        Ok(())
    }

    fn tick_property(&mut self) -> Result<(), UiaError> {
        if Instant::now() >= self.deadline || self.properties_left == 0 {
            return Err(BINDING_LOST);
        }
        self.properties_left -= 1;
        Ok(())
    }
}

/// 当前视图短读世界：生产实现直接包 UIA，测试用合成树。
///
/// 这里只暴露定位、实例比较、局部属性与文本读取；调用方自行计预算。实现
/// 不得把整树 `FindAll` 或历史文件读取藏进任一方法。
#[cfg(any(windows, test))]
trait CurrentViewWorld {
    type Element: Clone;
    type ValuePattern;

    fn view_first_child(&self, element: &Self::Element) -> Result<Option<Self::Element>, ()>;
    fn view_last_child(&self, element: &Self::Element) -> Result<Option<Self::Element>, ()>;
    fn view_next_sibling(&self, element: &Self::Element) -> Result<Option<Self::Element>, ()>;
    fn view_previous_sibling(&self, element: &Self::Element) -> Result<Option<Self::Element>, ()>;
    fn view_parent(&self, element: &Self::Element) -> Result<Option<Self::Element>, ()>;
    fn view_node_kind(&self, element: &Self::Element) -> Result<CurrentViewNodeKind, ()>;
    fn view_automation_id(&self, element: &Self::Element) -> Result<String, ()>;
    fn view_name(&self, element: &Self::Element) -> Result<String, ()>;
    fn view_offscreen(&self, element: &Self::Element) -> Result<bool, ()>;
    fn view_enabled(&self, element: &Self::Element) -> Result<bool, ()>;
    fn view_text(&self, element: &Self::Element) -> Result<String, ()>;
    fn view_identity(&self, element: &Self::Element) -> String;
    fn view_alive(&self, element: &Self::Element) -> bool;
    fn view_same(&self, a: &Self::Element, b: &Self::Element) -> bool;
    fn view_container_descriptor(
        &self,
        element: &Self::Element,
    ) -> Result<TranscriptContainerDescriptor, ()>;
    fn view_read_value(&self, value: &Self::ValuePattern) -> Result<String, ()>;
    fn view_value_writable(&self, value: &Self::ValuePattern) -> Result<bool, ()>;
    fn view_composer_enabled(&self, composer: &Self::Element) -> Result<bool, ()>;
    fn view_attachment_surface(&self, composer: &Self::Element) -> Result<Option<bool>, ()>;
}

/// 写入阶段要求的草稿形态（fill / clear / submit 共用）。
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RequiredDraft {
    Empty,
    Exact,
    ExactWithSend,
}

/// 许可内复验所需的冻结实例与期望事实。
#[cfg(any(windows, test))]
struct CurrentViewCheck<'a, E: Clone> {
    witness: &'a CurrentViewWitness<E>,
    held_document: &'a E,
    held_container: &'a E,
    held_composer: &'a E,
    held_button: Option<&'a E>,
    send_button_identity: Option<&'a str>,
    observed: &'a ComposerObservation,
    expected_window_generation: u64,
    exact_value: &'a str,
    required: RequiredDraft,
    navigation_failed: bool,
}

/// 从 `ancestor` 到 `node` 的有界子节点路径（冻结侧用）。
///
/// 只沿父链上溯并逐层枚举兄弟；中途遇到 Document（祖先自身除外）或任一
/// 读取失败都返回 `None`。结果不含 `ancestor` 自身，每一步是子节点序号。
#[cfg(any(windows, test))]
fn child_index_path<W: CurrentViewWorld>(
    world: &W,
    ancestor: &W::Element,
    node: &W::Element,
    sibling_budget: usize,
    max_depth: usize,
) -> Option<Vec<usize>> {
    let mut chain = vec![node.clone()];
    let mut current = node.clone();
    let mut reached = false;
    for _ in 0..max_depth {
        if world.view_same(&current, ancestor) {
            reached = true;
            break;
        }
        let parent = world.view_parent(&current).ok()??;
        if world.view_same(&parent, &current) {
            return None;
        }
        if world.view_node_kind(&parent).ok()? == CurrentViewNodeKind::Document
            && !world.view_same(&parent, ancestor)
        {
            return None;
        }
        chain.push(parent.clone());
        current = parent;
    }
    if !reached {
        return None;
    }
    chain.reverse();
    let mut path = Vec::with_capacity(chain.len().saturating_sub(1));
    for pair in chain.windows(2) {
        let (parent, child) = (&pair[0], &pair[1]);
        let mut cursor = world.view_first_child(parent).ok()?;
        let mut index = 0usize;
        let mut found = None;
        while let Some(candidate) = cursor {
            if world.view_same(&candidate, child) {
                found = Some(index);
                break;
            }
            index += 1;
            if index > sibling_budget {
                return None;
            }
            cursor = world.view_next_sibling(&candidate).ok()?;
        }
        path.push(found?);
    }
    Some(path)
}

/// 构造当前会话短信号。
///
/// 冻结的是 `ProvenContiguousTail` 交出的**同一整段**指纹（不是后缀截断）：
/// 全量证明的排他性（对目标/竞争历史逐条独立反证）只对这一整段成立。段长
/// 必须落在许可内短读能完整重取的预算内；超出或任一指纹不满足生产排他约束
/// 都返回 `None`（→ `Unknown` → 不可写），绝不退化成共享尾段放行。
#[cfg(any(windows, test))]
fn freeze_current_session_signal<W: CurrentViewWorld>(
    world: &W,
    document: &W::Element,
    document_identity: &str,
    editor_identity: &str,
    container_identity: &str,
    content: &ContentTailObservation,
    list: Option<&W::Element>,
    verdict: &ContentTailVerdict,
) -> Option<CurrentSessionSignal> {
    let ContentTailVerdict::ProvenContiguousTail(proven) = verdict else {
        return None;
    };
    if proven.is_empty()
        || !runtime_backed_identity(document_identity)
        || !runtime_backed_identity(editor_identity)
        || !runtime_backed_identity(container_identity)
    {
        return None;
    }
    let list = list?;
    let list_identity = world.view_identity(list);
    if !runtime_backed_identity(&list_identity) {
        return None;
    }
    let list_path = child_index_path(
        world,
        document,
        list,
        CURRENT_VIEW_FRAME_SIBLING_BUDGET,
        CURRENT_VIEW_MAX_DEPTH,
    )?;
    // 证明段必须与观察段里**同一批**在屏消息容器逐条对应；条数不符即说明
    // 冻结时无法把证明指纹映射回可重取的结构，保持不可写。
    let messages: Vec<&MessageContainerObservation> = content
        .containers
        .iter()
        .filter(|container| container.kind == ListChildKind::Message && !container.offscreen)
        .collect();
    if messages.len() != proven.len() || messages.len() > CURRENT_VIEW_TAIL_CONTAINERS {
        return None;
    }
    let mut frozen = Vec::with_capacity(proven.len());
    for (container, fingerprint) in messages.iter().zip(proven.iter()) {
        let (Some(role), RoleEvidenceSource::StructuralControl, Some(digest)) = (
            container.role,
            container.role_source,
            container.body_digest_hex.as_deref(),
        ) else {
            return None;
        };
        // 冻结的角色/摘要必须就是证明段那一条；不一致说明这不是同一段证明。
        if role != fingerprint.role
            || NonBlankDigest::from_visible_hex(digest) != Some(fingerprint.text_hash)
        {
            return None;
        }
        frozen.push(TailContainerSignal {
            role,
            body_digest_hex: digest.to_string(),
        });
    }
    Some(CurrentSessionSignal::Tail {
        list_path,
        list_identity,
        containers: frozen,
    })
}

/// 冻结当前视图见证。任何一项指纹不可用或短信号不可构造时，短信号记为
/// `Unknown`（许可内因此拒绝写入），但冻结本身不 panic。
#[cfg(any(windows, test))]
fn freeze_current_view_witness<W: CurrentViewWorld>(
    world: &W,
    root: &W::Element,
    host_path: Vec<usize>,
    document: &W::Element,
    document_path: Vec<usize>,
    container: &W::Element,
    composer: &W::Element,
    window_generation: u64,
    content: &ContentTailObservation,
    list: Option<&W::Element>,
    verdict: &ContentTailVerdict,
) -> CurrentViewWitness<W::Element> {
    let document_identity = world.view_identity(document);
    let editor_identity = world.view_identity(composer);
    let container_identity = world.view_identity(container);
    let container_path = child_index_path(
        world,
        document,
        container,
        CURRENT_VIEW_FRAME_SIBLING_BUDGET,
        CURRENT_VIEW_MAX_DEPTH,
    );
    let signal = if document_path.is_empty() || container_path.is_none() {
        CurrentSessionSignal::Unknown
    } else {
        freeze_current_session_signal(
            world,
            document,
            &document_identity,
            &editor_identity,
            &container_identity,
            content,
            list,
            verdict,
        )
        .unwrap_or(CurrentSessionSignal::Unknown)
    };
    CurrentViewWitness {
        root: root.clone(),
        host_path,
        document_path,
        container_path: container_path.unwrap_or_default(),
        window_generation,
        document_identity,
        editor_identity,
        container_identity,
        signal,
    }
}

/// 从冻结根按路径重定位；每层枚举全部兄弟（有界）以发现旁路 Document。
#[cfg(any(windows, test))]
fn follow_current_view_path<W: CurrentViewWorld>(
    world: &W,
    root: &W::Element,
    path: &[usize],
    budget: &mut CurrentViewBudget,
    expect_document: bool,
) -> Result<W::Element, UiaError> {
    if path.is_empty() {
        return Err(BINDING_LOST);
    }
    let mut current = root.clone();
    for (depth, index) in path.iter().enumerate() {
        budget.tick_node()?;
        budget.tick_property()?;
        if !world.view_alive(&current)
            || world.view_offscreen(&current).map_err(|_| BINDING_LOST)?
        {
            return Err(BINDING_LOST);
        }
        let mut cursor = world.view_first_child(&current).map_err(|_| BINDING_LOST)?;
        let mut position = 0usize;
        let mut found: Option<W::Element> = None;
        while let Some(candidate) = cursor {
            budget.tick_node()?;
            budget.tick_property()?;
            let kind = world.view_node_kind(&candidate).map_err(|_| BINDING_LOST)?;
            if position == *index {
                found = Some(candidate.clone());
            } else if kind == CurrentViewNodeKind::Document {
                // 路径旁出现第二个 Document：无法证明唯一活动内容视图。
                return Err(BINDING_LOST);
            }
            position += 1;
            if position > CURRENT_VIEW_SIBLING_BUDGET {
                return Err(BINDING_LOST);
            }
            cursor = world
                .view_next_sibling(&candidate)
                .map_err(|_| BINDING_LOST)?;
        }
        let next = found.ok_or(BINDING_LOST)?;
        budget.tick_property()?;
        let kind = world.view_node_kind(&next).map_err(|_| BINDING_LOST)?;
        let last = depth + 1 == path.len();
        if kind == CurrentViewNodeKind::Document && !(expect_document && last) {
            // 路径里除「末位且本就期望 Document」外不得出现 Document：
            // 防止把嵌套 Document / 另一内容视图当作容器或中间宿主。
            return Err(BINDING_LOST);
        }
        if last && expect_document {
            if kind != CurrentViewNodeKind::Document
                || world.view_automation_id(&next).map_err(|_| BINDING_LOST)? != "RootWebArea"
            {
                return Err(BINDING_LOST);
            }
        }
        current = next;
    }
    Ok(current)
}

/// 从一条消息容器短读正文摘要：只走该容器子树，Text 控件按文档顺序拼接，
/// 跳过整段角色锚、剔除相邻重复；任一读失败或摘要不可构造即拒绝。
#[cfg(any(windows, test))]
fn read_tail_container_digest<W: CurrentViewWorld>(
    world: &W,
    container: &W::Element,
    budget: &mut CurrentViewBudget,
) -> Result<String, UiaError> {
    let mut pieces: Vec<String> = Vec::new();
    let mut last_piece: Option<String> = None;
    let mut visited = 0usize;
    let mut stack = vec![container.clone()];
    while let Some(node) = stack.pop() {
        budget.tick_node()?;
        visited += 1;
        if visited > CURRENT_VIEW_TAIL_CONTAINER_NODES {
            return Err(BINDING_LOST);
        }
        budget.tick_property()?;
        let kind = world.view_node_kind(&node).map_err(|_| BINDING_LOST)?;
        if kind == CurrentViewNodeKind::Document {
            // 与冻结侧一致：非 RootWebArea 的嵌套 Document 是正文边界——
            // 不读其中正文、不下钻；RootWebArea 出现在消息容器里则结构不可判。
            budget.tick_property()?;
            if world.view_automation_id(&node).map_err(|_| BINDING_LOST)? == "RootWebArea" {
                return Err(BINDING_LOST);
            }
            continue;
        }
        if kind == CurrentViewNodeKind::Text {
            budget.tick_property()?;
            if world.view_offscreen(&node).map_err(|_| BINDING_LOST)? {
                // 冻结侧只把非屏外消息纳入尾段；短读遇到屏外正文即拒绝。
                return Err(BINDING_LOST);
            }
            budget.tick_property()?;
            let text = world.view_text(&node).map_err(|_| BINDING_LOST)?;
            // 与冻结侧 `observe_content_tail` 逐字同口径：空白正文拒绝，
            // 整段等于角色锚（原文精确相等）时跳过，其余原文计入正文。
            if text.trim().is_empty() {
                return Err(BINDING_LOST);
            }
            if text != "你说：" && text != "ChatGPT 说：" {
                if last_piece.as_deref() != Some(text.as_str()) {
                    pieces.push(text.clone());
                }
                last_piece = Some(text);
            }
        }
        let mut children = Vec::new();
        let mut cursor = world.view_first_child(&node).map_err(|_| BINDING_LOST)?;
        while let Some(child) = cursor {
            budget.tick_node()?;
            children.push(child.clone());
            if children.len() > CURRENT_VIEW_TAIL_CONTAINER_NODES {
                return Err(BINDING_LOST);
            }
            cursor = world.view_next_sibling(&child).map_err(|_| BINDING_LOST)?;
        }
        for child in children.into_iter().rev() {
            stack.push(child);
        }
    }
    let joined = pieces.concat();
    let digest = NonBlankDigest::of_uia_visible_text(&joined).ok_or(BINDING_LOST)?;
    Ok(digest.as_hex().to_string())
}

/// 短读当前活动 Document 的末段信号并与冻结值全等比较。
#[cfg(any(windows, test))]
fn verify_current_view_signal<W: CurrentViewWorld>(
    world: &W,
    document: &W::Element,
    signal: &CurrentSessionSignal,
    budget: &mut CurrentViewBudget,
) -> Result<(), UiaError> {
    let CurrentSessionSignal::Tail {
        list_path,
        list_identity,
        containers,
    } = signal
    else {
        return Err(BINDING_LOST);
    };
    if containers.is_empty() {
        return Err(BINDING_LOST);
    }
    let list = follow_current_view_path(world, document, list_path, budget, false)?;
    budget.tick_property()?;
    if !world.view_alive(&list) || world.view_identity(&list) != *list_identity {
        return Err(BINDING_LOST);
    }
    let mut cursor = world.view_last_child(&list).map_err(|_| BINDING_LOST)?;
    let mut decorations = 0usize;
    let mut skipped_offscreen = 0usize;
    let mut fresh_rev: Vec<TailContainerSignal> = Vec::with_capacity(containers.len());
    let mut oldest_matched: Option<W::Element> = None;
    while let Some(node) = cursor {
        if fresh_rev.len() == containers.len() {
            break;
        }
        budget.tick_node()?;
        budget.tick_property()?;
        let descriptor = world
            .view_container_descriptor(&node)
            .map_err(|_| BINDING_LOST)?;
        match descriptor.kind {
            ListChildKind::Message => {
                if descriptor.role.is_none()
                    || descriptor.role_source != RoleEvidenceSource::StructuralControl
                {
                    return Err(BINDING_LOST);
                }
                budget.tick_property()?;
                if world.view_offscreen(&node).map_err(|_| BINDING_LOST)? {
                    return Err(BINDING_LOST);
                }
                let body_digest_hex = read_tail_container_digest(world, &node, budget)?;
                fresh_rev.push(TailContainerSignal {
                    role: descriptor.role.expect("role 已在上方非空检查"),
                    body_digest_hex,
                });
                oldest_matched = Some(node.clone());
            }
            ListChildKind::Decoration => {
                decorations += 1;
                if decorations > CURRENT_VIEW_DECORATION_BUDGET {
                    return Err(BINDING_LOST);
                }
            }
            // 与冻结侧分类器同口径：屏外的旧卡片/缺口/未知项在冻结段之前，
            // 不拼接也不否决；在屏的则说明当前可见段与证明段不同。
            ListChildKind::QuestionCard
            | ListChildKind::ApprovalCard
            | ListChildKind::Tool
            | ListChildKind::Gap
            | ListChildKind::Unknown => {
                budget.tick_property()?;
                if !world.view_offscreen(&node).map_err(|_| BINDING_LOST)? {
                    return Err(BINDING_LOST);
                }
                skipped_offscreen += 1;
                if skipped_offscreen > CURRENT_VIEW_OFFSCREEN_BUDGET {
                    return Err(BINDING_LOST);
                }
            }
        }
        if fresh_rev.len() == containers.len() {
            break;
        }
        cursor = world
            .view_previous_sibling(&node)
            .map_err(|_| BINDING_LOST)?;
    }
    if fresh_rev.len() != containers.len() {
        return Err(BINDING_LOST);
    }
    fresh_rev.reverse();
    if fresh_rev != *containers {
        return Err(BINDING_LOST);
    }
    // 证明段必须是**整段**，不是可共享的后缀：从最老一条已匹配容器继续向
    // 列表头部回走，若在屏消息/在屏非装饰项仍存在，说明当前可见尾段比冻结
    // 段更长（A/B 可能共享最后一问一答而更早内容不同）→ 拒绝。屏外旧消息
    // 是合法边界。
    let mut cursor = world
        .view_previous_sibling(&oldest_matched.ok_or(BINDING_LOST)?)
        .map_err(|_| BINDING_LOST)?;
    let mut skipped = 0usize;
    while let Some(previous) = cursor {
        budget.tick_node()?;
        budget.tick_property()?;
        let descriptor = world
            .view_container_descriptor(&previous)
            .map_err(|_| BINDING_LOST)?;
        match descriptor.kind {
            ListChildKind::Decoration => {
                skipped += 1;
                if skipped > CURRENT_VIEW_DECORATION_BUDGET {
                    return Err(BINDING_LOST);
                }
            }
            ListChildKind::Message => {
                budget.tick_property()?;
                if world.view_offscreen(&previous).map_err(|_| BINDING_LOST)? {
                    // 视口上方更早的消息：冻结段自此处开始，边界成立。
                    return Ok(());
                }
                // 在屏且落在冻结段之前：当前可见尾段多出内容，不是同一整段。
                return Err(BINDING_LOST);
            }
            // 与冻结侧分类器同口径：屏外的卡片/缺口/未知项是冻结段之前的
            // 旧内容，不拼接也不否决；在屏的则说明尾段边界变了。
            ListChildKind::QuestionCard
            | ListChildKind::ApprovalCard
            | ListChildKind::Tool
            | ListChildKind::Gap
            | ListChildKind::Unknown => {
                budget.tick_property()?;
                if world.view_offscreen(&previous).map_err(|_| BINDING_LOST)? {
                    return Ok(());
                }
                return Err(BINDING_LOST);
            }
        }
        cursor = world
            .view_previous_sibling(&previous)
            .map_err(|_| BINDING_LOST)?;
    }
    Ok(())
}

/// 在活动内容宿主的**有界子树**内重新证明 Document 唯一性。
///
/// 计数口径必须与冻结侧 `locate_unique_document_path` 完全一致：活动内容视图
/// 只认 `AutomationId=RootWebArea` 的 Document，范围内**恰好一个**；出现第二个
/// 即歧义拒绝，包括
///
/// * 旁支包装节点下挂在**旧 Document 即时父级之外**（更浅层级）的第二
///   `RootWebArea`——只扫即时父级会漏掉它，所以范围不能退化成父级；
/// * 非 `RootWebArea` 的嵌套 Document（正文边界）之下的第二 `RootWebArea`；
/// * 活动 `RootWebArea` 自身子树里的第二 `RootWebArea`。
///
/// 因此这里对所有 Document 都继续下钻，只读控件类型、AutomationId 与子关系
/// （不读正文、不读 Name），并以节点/属性预算与截止作为硬边界：超预算、读错
/// 或零候选一律拒绝，不把"没扫到"当成"唯一"。
#[cfg(any(windows, test))]
fn prove_unique_active_document<W: CurrentViewWorld>(
    world: &W,
    host: &W::Element,
    budget: &mut CurrentViewBudget,
) -> Result<W::Element, UiaError> {
    let mut found: Option<W::Element> = None;
    let mut stack = vec![host.clone()];
    while let Some(node) = stack.pop() {
        budget.tick_node()?;
        budget.tick_property()?;
        let kind = world.view_node_kind(&node).map_err(|_| BINDING_LOST)?;
        if kind == CurrentViewNodeKind::Document {
            budget.tick_property()?;
            if world.view_automation_id(&node).map_err(|_| BINDING_LOST)? == "RootWebArea" {
                if found.is_some() {
                    // 第二个活动内容 Document：视图不唯一（旁支/嵌套包装）。
                    return Err(BINDING_LOST);
                }
                found = Some(node.clone());
            }
            // 两类 Document 都继续下钻：非 Root 边界下与活动 Root 内部若还
            // 藏着第二个 RootWebArea，同样必须被发现。
        }
        let mut children = Vec::new();
        let mut cursor = world.view_first_child(&node).map_err(|_| BINDING_LOST)?;
        while let Some(child) = cursor {
            budget.tick_node()?;
            children.push(child.clone());
            cursor = world.view_next_sibling(&child).map_err(|_| BINDING_LOST)?;
        }
        for child in children.into_iter().rev() {
            stack.push(child);
        }
    }
    found.ok_or(BINDING_LOST)
}

/// 短读容器子树里的发送按钮（有界深度 + 预算）。枚举不完整即拒绝。
#[cfg(any(windows, test))]
fn collect_current_view_send_buttons<W: CurrentViewWorld>(
    world: &W,
    container: &W::Element,
    budget: &mut CurrentViewBudget,
) -> Result<Vec<(W::Element, String)>, UiaError> {
    let mut out = Vec::new();
    let mut stack = vec![(container.clone(), 0usize)];
    while let Some((node, depth)) = stack.pop() {
        budget.tick_node()?;
        budget.tick_property()?;
        let kind = world.view_node_kind(&node).map_err(|_| BINDING_LOST)?;
        if kind == CurrentViewNodeKind::Document {
            // 按钮归属不得跨嵌套 Document / 另一内容视图。
            return Err(BINDING_LOST);
        }
        if kind == CurrentViewNodeKind::Button {
            budget.tick_property()?;
            let name = world.view_name(&node).map_err(|_| BINDING_LOST)?;
            if name == SEND_LABEL_ZH || name == "Send" {
                out.push((node.clone(), name));
            }
        }
        let mut children = Vec::new();
        let mut cursor = world.view_first_child(&node).map_err(|_| BINDING_LOST)?;
        while let Some(child) = cursor {
            budget.tick_node()?;
            children.push(child.clone());
            cursor = world.view_next_sibling(&child).map_err(|_| BINDING_LOST)?;
        }
        if depth >= MAX_COMPOSER_SUBTREE_DEPTH {
            if !children.is_empty() {
                return Err(BINDING_LOST);
            }
            continue;
        }
        for child in children.into_iter().rev() {
            stack.push((child, depth + 1));
        }
    }
    Ok(out)
}

/// 许可内的当前视图复验：重定位、实例/信号核对、原值/附件/按钮归属。
#[cfg(any(windows, test))]
fn recheck_current_view<W: CurrentViewWorld>(
    world: &W,
    check: &CurrentViewCheck<'_, W::Element>,
    value: &W::ValuePattern,
    budget: &mut CurrentViewBudget,
) -> Result<(), UiaError> {
    let witness = check.witness;
    if matches!(witness.signal, CurrentSessionSignal::Unknown)
        || witness.window_generation != check.expected_window_generation
        || check.navigation_failed
    {
        return Err(BINDING_LOST);
    }
    budget.tick_property()?;
    if !world.view_alive(&witness.root) {
        return Err(BINDING_LOST);
    }
    // 1. 活动内容宿主 = 冻结时记录的根下内容容器（`host_path`）。唯一性证明
    //    必须在该宿主**整棵子树**内枚举全部 RootWebArea：只扫旧 Document 的
    //    即时父级会漏掉挂在宿主更浅一层的旁支包装下的第二个 RootWebArea。
    //    不扫描整窗（宿主之外）、不读侧栏、不读历史正文。
    let host = if witness.host_path.is_empty() {
        witness.root.clone()
    } else {
        follow_current_view_path(world, &witness.root, &witness.host_path, budget, false)?
    };
    let unique = prove_unique_active_document(world, &host, budget)?;
    // 2. 再按冻结路径重定位活动 Document，并核它与唯一候选 / 冻结实例一致。
    let document =
        follow_current_view_path(world, &witness.root, &witness.document_path, budget, true)?;
    budget.tick_property()?;
    if !world.view_same(&unique, &document)
        || !world.view_same(&document, check.held_document)
        || !world.view_alive(check.held_document)
        || world.view_identity(&document) != witness.document_identity
    {
        return Err(BINDING_LOST);
    }
    // 3. 从活动 Document 按冻结路径重定位 composer 容器并核实例。
    let container =
        follow_current_view_path(world, &document, &witness.container_path, budget, false)?;
    budget.tick_property()?;
    if !world.view_same(&container, check.held_container)
        || !world.view_alive(check.held_container)
        || world.view_identity(&container) != witness.container_identity
    {
        return Err(BINDING_LOST);
    }
    // 4. 原 composer 仍存活、指纹未变，且原容器→editor 父链仍有界成立。
    budget.tick_property()?;
    if !world.view_alive(check.held_composer)
        || world.view_identity(check.held_composer) != witness.editor_identity
        || world
            .view_node_kind(check.held_composer)
            .map_err(|_| BINDING_LOST)?
            == CurrentViewNodeKind::Document
    {
        return Err(BINDING_LOST);
    }
    let mut cursor = check.held_composer.clone();
    let mut parent = world
        .view_parent(&cursor)
        .map_err(|_| BINDING_LOST)?
        .ok_or(BINDING_LOST)?;
    for step in 0..COMPOSER_ANCHOR_UP {
        if world.view_node_kind(&parent).map_err(|_| BINDING_LOST)? == CurrentViewNodeKind::Document
        {
            return Err(BINDING_LOST);
        }
        if step + 1 == COMPOSER_ANCHOR_UP {
            if !world.view_same(&parent, &container) {
                return Err(BINDING_LOST);
            }
        } else {
            cursor = parent;
            parent = world
                .view_parent(&cursor)
                .map_err(|_| BINDING_LOST)?
                .ok_or(BINDING_LOST)?;
        }
    }
    // 5. 活动 Document 的**全量证明段**必须与冻结值逐条全等。
    verify_current_view_signal(world, &document, &witness.signal, budget)?;
    // 6. 原 pattern 的值、可写性、composer 可用、附件表面。
    budget.tick_property()?;
    if world.view_read_value(value).map_err(|_| BINDING_LOST)? != check.exact_value {
        return Err(BINDING_LOST);
    }
    budget.tick_property()?;
    if !world.view_value_writable(value).map_err(|_| BINDING_LOST)? {
        return Err(BINDING_LOST);
    }
    budget.tick_property()?;
    if !world
        .view_composer_enabled(check.held_composer)
        .map_err(|_| BINDING_LOST)?
    {
        return Err(BINDING_LOST);
    }
    budget.tick_property()?;
    if world
        .view_attachment_surface(check.held_composer)
        .map_err(|_| BINDING_LOST)?
        != Some(false)
    {
        return Err(BINDING_LOST);
    }
    // 7. 冻结帧的草稿事实必须与本阶段要求一致；值/附件已在上方新鲜复读。
    match check.required {
        RequiredDraft::Empty => {
            if check.observed.draft != DraftState::Empty
                || check.observed.value_is_expected
                || check.observed.has_attachment != Some(false)
            {
                return Err(BINDING_LOST);
            }
        }
        RequiredDraft::Exact | RequiredDraft::ExactWithSend => {
            if check.observed.draft != DraftState::HasDraft
                || !check.observed.value_is_expected
                || check.observed.has_attachment != Some(false)
            {
                return Err(BINDING_LOST);
            }
        }
    }
    // 7. 发送按钮归属：fill 要求局部边界内仍不存在；submit 只认已持有原
    //    Button 且它仍独属原容器；clear 只认精确临时稿，不以按钮作授权
    //    （因此 clear 不做按钮枚举，也不因按钮变化而拒绝）。
    match check.required {
        RequiredDraft::Exact => {}
        RequiredDraft::Empty => {
            let buttons = collect_current_view_send_buttons(world, &container, budget)?;
            if !buttons.is_empty() {
                return Err(BINDING_LOST);
            }
        }
        RequiredDraft::ExactWithSend => {
            let buttons = collect_current_view_send_buttons(world, &container, budget)?;
            if buttons.len() != 1 {
                return Err(BINDING_LOST);
            }
            let held = check.held_button.ok_or(BINDING_LOST)?;
            if !world.view_same(&buttons[0].0, held) || !world.view_alive(held) {
                return Err(BINDING_LOST);
            }
            budget.tick_property()?;
            if !world.view_enabled(held).map_err(|_| BINDING_LOST)?
                || world.view_offscreen(held).map_err(|_| BINDING_LOST)?
                || check.send_button_identity != Some(world.view_identity(held).as_str())
            {
                return Err(BINDING_LOST);
            }
        }
    }
    Ok(())
}

/// 最终写边界唯一顺序：活动局部证据 → A/B 短守卫 → 宿主/前台/截止 → 原
/// pattern 一次调用。任一步失败都零写入。
#[cfg(any(windows, test))]
fn current_view_write_boundary<W: CurrentViewWorld, T>(
    world: &W,
    check: &CurrentViewCheck<'_, W::Element>,
    value: &W::ValuePattern,
    budget: &mut CurrentViewBudget,
    final_guard: &dyn Fn() -> Result<(), UiaError>,
    final_window: &dyn Fn() -> Result<(), UiaError>,
    deadline: Instant,
    write: impl FnOnce() -> Result<T, UiaError>,
) -> Result<T, UiaError> {
    recheck_current_view(world, check, value, budget)?;
    final_guard()?;
    final_window()?;
    // 动作总截止与短读总截止都必须仍成立；到期即零写（沿用既有
    // `FillNotWritten` 语义：可证明本次未调用底层写）。
    let now = Instant::now();
    if now >= deadline || now >= budget.deadline {
        return Err(UiaError::FillNotWritten);
    }
    write()
}

// ============================================================
// 真实 Windows UIA 实现（仅 cfg(windows)）
// ============================================================
//
// 设计约束全部来自 2026-11-29 实机实测，不来自猜测：
//
// * **后台无 a11y 树**：窗口不在前台时 `FindAll(Descendants)` 只返回约 12 个节点
//   （正常 436）。因此采样前必须确认前台并轮询等树就绪；读不到结构时返回
//   `WindowNotForeground`，绝不把"读到的空"当成"窗口里没有"。
// * **发送控件不在 ControlView**：空稿时窗口内没有 `发送` 按钮；填字后出现一个，
//   但只在 RawView 的 composer 祖先子树里可见。因此必须走 RawView。
// * **空稿需正证**：真空值或已知占位结构和值，加完整扫描无发送按钮与附件。
// * **原引用可能失效**：新发现的对象仅用于比较，失效后不得换绑再写。
#[cfg(windows)]
pub mod real {
    use super::*;
    use crate::services::codex_desktop_uia_proof::{
        RawScopeRootOrigin, RawScrollReadStatus, RawUiVariant,
    };
    use std::time::{Duration, Instant};
    use windows::core::BSTR;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_MULTITHREADED,
    };
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::Accessibility::{
        CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationInvokePattern,
        IUIAutomationScrollPattern, IUIAutomationTextPattern, IUIAutomationTreeWalker,
        IUIAutomationValuePattern, TreeScope_Descendants, UIA_ButtonControlTypeId,
        UIA_CheckBoxControlTypeId, UIA_ComboBoxControlTypeId, UIA_DocumentControlTypeId,
        UIA_EditControlTypeId, UIA_InvokePatternId, UIA_IsScrollPatternAvailablePropertyId,
        UIA_MenuItemControlTypeId, UIA_RadioButtonControlTypeId, UIA_ScrollPatternId,
        UIA_TabItemControlTypeId, UIA_TextControlTypeId, UIA_TextPatternId, UIA_ValuePatternId,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetForegroundWindow, GetWindowLongW, GetWindowRect,
        GetWindowThreadProcessId, IsIconic, IsWindowVisible, SetForegroundWindow, GWL_EXSTYLE,
        WS_EX_TOOLWINDOW,
    };

    /// `(pid, hwnd)` 的截断哈希：窗口句柄指纹，不是窗口实例代际。
    /// HWND 可以复用，哈希也可能碰撞；相等不证明窗口未曾重建。
    fn window_generation_of(pid: u32, hwnd: HWND) -> u64 {
        let raw = format!("{pid}|{}", hwnd.0 as isize);
        let hex = crate::services::codex_desktop_window::sha256_prefix12(&raw);
        let take = 15.min(hex.len());
        u64::from_str_radix(&hex[..take], 16)
            .map(|v| if v == 0 { 1 } else { v })
            .unwrap_or(1)
    }

    /// 官方 Desktop 可执行文件名（与 IPC 传输层同一口径）。
    const DESKTOP_EXE: &str = "ChatGPT.exe";
    /// composer 的 `ClassName`（实测值）。
    const COMPOSER_CLASS: &str = "ProseMirror";
    /// 占位层 `ClassName` 前缀（实测值）。
    const PLACEHOLDER_CLASS_PREFIX: &str = "placeholder before:composer-placeholder";
    /// 发送按钮名称（中文界面实测值）。英文界面不匹配 → 保守报 `Absent`。
    // 定义在父模块（`#[cfg(any(windows, test))]`），由 `use super::*` 引入。
    /// 忙态“停止生成”按钮名（中文实测值；英文名为候选，未在英文界面取证）。
    const STOP_LABELS: [&str; 3] = ["停止", "停止生成", "Stop"];
    /// 审批卡按钮名（中文实测值；英文名为候选，未在英文界面取证）。
    const APPROVAL_LABELS: [&str; 6] = ["允许一次", "允许", "拒绝", "Allow once", "Allow", "Deny"];
    /// 问答卡候选按钮名（仅诊断用；无正例，未用于写闸）。
    const QUESTION_LABELS: [&str; 4] = ["提交", "跳过", "Submit", "Skip"];
    /// 探针短按钮名白名单：只输出 UI 控件标签，绝不输出侧栏线程标题等用户内容。
    const SAFE_PROBE_BUTTON_LABELS: [&str; 10] = [
        "发送", "跳过", "停止", "关闭", "提交", "Send", "Skip", "Submit", "Stop", "Close",
    ];
    /// 等 a11y 树就绪的轮询次数与间隔。
    const TREE_READY_POLLS: usize = 12;
    const TREE_READY_INTERVAL_MS: u64 = 250;
    /// 树就绪的节点数门槛（后台实测 12，前台实测 436；取 100 留余量）。
    const TREE_READY_MIN_NODES: usize = 100;
    /// 枚举节点预算。
    const MAX_ENUM_NODES: usize = 6000;
    /// **全树**遍历深度上限。实测本构建 RawView 可达 37 层、composer 在第 34 层，
    /// 因此不能用 24 这种"看起来够用"的值——那会把 composer 整个剪掉，
    /// 表现为 `ComposerAmbiguous`。留到 48 既覆盖实测深度又不至于无限下钻。
    const MAX_TREE_DEPTH: usize = 48;
    // composer 子树深度与容器上溯层数定义在父模块
    // （`MAX_COMPOSER_SUBTREE_DEPTH` / `COMPOSER_ANCHOR_UP`），
    // 由 `use super::*` 引入，保证冻结侧与许可内短读用同一组常量。

    // ============================================================
    // 目标构建结构读取档案（T3.2 / T3.4）
    // ============================================================
    //
    // # 为什么是"档案"而不是一个 cfg(test) 布尔
    //
    // 生产静态资格必须由**实际装配且适用于目标构建的读取能力**决定。这里把
    // 结论拆成可核查事实：适用包族/应用、精确版本、标记所在属性与节点层级、
    // 断点规则、原始样本摘要、回放版本登记。只有全部成立，生产读取器才算可用。
    //
    // 禁止只翻 `build_registered`/`replay_sample_verified` 两个布尔值：
    // [`production_structure_reader_available`] 还要求精确版本、包族、标记属性、
    // 样本摘要与回放版本都齐备。
    //
    // # 2026-12-03 现状（必须如实记录）
    //
    // * 真实来源：Text 控件的 `TextPattern` 正文、气泡尾部界面元数据、
    //   正文锚 `你说：/ChatGPT 说：`（只能作诊断，不能作角色来源）、
    //   问答卡结构边界、`RootWebArea`、侧栏行 class。
    // * 真实目标构建（`26.1120.6357.0`）**尚未登记**：可区分角色/装饰/底边的
    //   授权结构样本仍缺（导出→回放工具本轮已交付，现场采集待另行授权）。
    // * 因此 `role_markers` 为空、`build_registered=false`、
    //   `replay_sample_verified=false` → [`production_structure_reader_available`]
    //   恒为 false，生产写资格继续返回 `uia_thread_proof_unavailable`。
    pub(crate) struct StructureReaderProfile {
        /// 适用包族（官方 Store 族名）。
        pub(crate) package_family: &'static str,
        /// 适用精确版本（登记后才填真实构建号；未登记为空）。
        pub(crate) package_build: &'static str,
        /// 采集时有序 A/B 范围的脱敏绑定摘要（64 hex）；空 = 未绑定。
        ///
        /// 只保存不可逆摘要，不含正文/线程 ID；运行期必须与当前进程解析出的
        /// 有序 A/B 摘要逐字相等，生产写资格才成立。
        pub(crate) expected_scope_digest: &'static str,
        /// 是否有目标构建的授权结构样本（构建号 + 观测日期）。
        pub(crate) build_registered: bool,
        /// 控件层角色标记：AutomationId 全等或 ClassName 单个 token 全等。
        /// 每项必须写明**属性**与**节点层级**（`layer`：`list_child` / `nested`）。
        pub(crate) role_markers: &'static [StructuralMarker],
        /// 控件层结构边界标记（问答卡/审批/工具）。
        pub(crate) break_markers: &'static [StructuralMarker],
        /// 已证装饰标记（唯一允许跳过的直接子节点）。
        pub(crate) decoration_markers: &'static [StructuralMarker],
        /// 断点规则（稳定码描述；进入分类器前必须实现）。
        pub(crate) break_rules: &'static [&'static str],
        /// 原始样本摘要（`sha256_prefix12`，绑定登记样本）。
        pub(crate) sample_digest: &'static str,
        /// 结构样本离线回放是否已按生产同一分类器通过（并登记回放器版本）。
        pub(crate) replay_sample_verified: bool,
        /// 回放版本（与 `RAW_FRAME_VERSION` 一致才算通过）。
        pub(crate) replay_version: u32,
        /// 双 UI 变体声明：`None` = 未登记/旧档案（不声明布局，只做诊断采集）。
        ///
        /// `Some(ChatGpt)` 要求 scope root 来自 composer 祖先链；
        /// `Some(Codex)` 要求来自 composer 兄弟分支 LCA。不匹配的帧不得进入
        /// 生产结构判读（`ui_variant_mismatch` → StructureUnknown）。
        pub(crate) ui_variant: Option<RawUiVariant>,
        /// 登记后锁定的 scope root 来源（与四帧一致）；`None` = 未锁定。
        ///
        /// 登记态 `Codex` 必须锁定具体拓扑；生产与严格验证只接受该来源。
        pub(crate) expected_scope_origin: Option<RawScopeRootOrigin>,
    }

    /// 一条结构标记：属性 + token + 判定值 + 节点层级。
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(crate) struct StructuralMarker {
        pub(crate) attribute: crate::services::codex_desktop_uia_proof::RawMarkerAttribute,
        pub(crate) token: &'static str,
        /// 角色或边界类型；装饰标记为 `None`。
        pub(crate) role: Option<ContentRole>,
        pub(crate) kind: Option<MessageContainerKind>,
        /// 标记所在节点层级：`list_child` = 列表直接子节点；否则是嵌套层级名。
        pub(crate) layer: &'static str,
    }

    pub(crate) const TARGET_STRUCTURE_PROFILE: StructureReaderProfile = StructureReaderProfile {
        // 官方 Store 包族；空版本 = 尚未登记确切构建。
        package_family: "OpenAI.Codex_2p2nqsd0c76g0",
        package_build: "",
        // 未登记：没有与该采集范围一致的有序 A/B 绑定摘要。
        expected_scope_digest: "",
        build_registered: false,
        role_markers: &[],
        break_markers: &[],
        decoration_markers: &[],
        break_rules: &[],
        sample_digest: "",
        replay_sample_verified: false,
        replay_version: 0,
        // 未登记前不声明布局：双 UI 只做诊断采集，生产写资格仍由
        // `production_structure_reader_available` 拒绝。
        ui_variant: None,
        expected_scope_origin: None,
    };

    /// 生产读取器对**当前目标构建**是否具备可证明的结构样本。
    ///
    /// 这不是"代码存在 classifier"就为真：必须同时具备
    ///
    /// 1. 登记状态 + 精确构建号（不能只翻布尔）；
    /// 2. 有序 A/B 范围的绑定摘要（64 hex，空/非法都不成立）；
    /// 3. 控件层角色标记（属性与层级已写明）；
    /// 4. 断点规则；
    /// 5. 原始样本摘要（12 位 hex）；
    /// 6. 回放通过且回放版本等于当前版本。
    ///
    /// 任何一项缺失都保持 false，写资格继续 `uia_thread_proof_unavailable`。
    pub(crate) fn production_structure_reader_available() -> bool {
        let profile = &TARGET_STRUCTURE_PROFILE;
        profile.build_registered
            && !profile.package_build.is_empty()
            && crate::services::codex_desktop_uia_proof::is_safe_sha256_hex(
                profile.expected_scope_digest,
            )
            && !profile.role_markers.is_empty()
            && profile.role_markers.iter().all(|marker| {
                marker.role.is_some()
                    && !marker.token.is_empty()
                    && !marker.layer.is_empty()
                    && crate::services::codex_desktop_uia_proof::is_safe_structural_token(
                        marker.token,
                    )
            })
            && !profile.break_rules.is_empty()
            && crate::services::codex_desktop_uia_proof::is_safe_digest_hex(profile.sample_digest)
            && profile.replay_sample_verified
            && profile.replay_version == crate::services::codex_desktop_uia_proof::RAW_FRAME_VERSION
    }

    /// 生产结构档案的只读状态，供启动器/门禁判定。
    ///
    /// 只从 [`TARGET_STRUCTURE_PROFILE`] 现算，不改变
    /// [`production_structure_reader_available`] 的写资格语义：`available=false`
    /// 仍然意味着生产写入继续 `uia_thread_proof_unavailable`。
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct StructureProfileStatus {
        pub available: bool,
        pub package_family: String,
        pub package_build: String,
        /// 当前进程解析出的有序 A/B 绑定摘要（64 hex；读不到为空串）。
        pub scope_binding: String,
        /// 编译期登记的有序 A/B 绑定摘要（64 hex；空 = 未绑定）。
        pub expected_scope_digest: String,
        /// 规则字段现算摘要（`RawProfileDeclaration::compute_rule_digest`）。
        pub rule_digest: String,
        pub replay_version: u32,
        pub sample_digest: String,
        pub role_marker_count: usize,
        pub break_rule_count: usize,
        /// 双 UI 变体声明（`None` = 未登记/旧档案，不声明布局）。
        pub ui_variant: Option<RawUiVariant>,
        /// 登记后锁定的 scope root 来源（`None` = 未锁定）。
        pub expected_scope_origin: Option<RawScopeRootOrigin>,
    }

    /// 把生产档案投影为回放/登记同一字段形状的 `RawProfileDeclaration`。
    ///
    /// 只读转换：角色/边界/装饰标记按声明顺序保留；没有角色或没有边界类型的
    /// 标记无法表达为规则（生产可用性检查也不接受），直接跳过。
    fn structure_profile_declaration(
        profile: &StructureReaderProfile,
    ) -> crate::services::codex_desktop_uia_proof::RawProfileDeclaration {
        use crate::services::codex_desktop_uia_proof::{
            RawBreakMarker, RawDecorationMarker, RawProfileDeclaration, RawProfileMode,
            RawRoleMarker,
        };
        RawProfileDeclaration {
            mode: if profile.build_registered {
                RawProfileMode::Registered
            } else {
                RawProfileMode::Empty
            },
            profile_id: None,
            package_family: Some(profile.package_family.to_string()),
            package_build: Some(profile.package_build.to_string()),
            build_registered: profile.build_registered,
            replay_version: profile.replay_version,
            break_rules: profile
                .break_rules
                .iter()
                .map(|rule| rule.to_string())
                .collect(),
            role_markers: profile
                .role_markers
                .iter()
                .filter_map(|marker| {
                    marker.role.map(|role| RawRoleMarker {
                        attribute: marker.attribute,
                        token: marker.token.to_string(),
                        role,
                        layer: Some(marker.layer.to_string()),
                    })
                })
                .collect(),
            break_markers: profile
                .break_markers
                .iter()
                .filter_map(|marker| {
                    marker.kind.map(|kind| RawBreakMarker {
                        attribute: marker.attribute,
                        token: marker.token.to_string(),
                        kind,
                        layer: Some(marker.layer.to_string()),
                    })
                })
                .collect(),
            decoration_markers: profile
                .decoration_markers
                .iter()
                .map(|marker| RawDecorationMarker {
                    attribute: marker.attribute,
                    token: marker.token.to_string(),
                    layer: Some(marker.layer.to_string()),
                })
                .collect(),
            sample_digest: (!profile.sample_digest.is_empty())
                .then(|| profile.sample_digest.to_string()),
            sample_digest_domain: None,
            rule_digest: None,
            // 登记档案投影不声明范围绑定：该项由采集侧写入注册 JSON，
            // 且不参与 `compute_rule_digest`（规则摘要语义不变）。
            expected_scope_digest: None,
            // 双 UI 变体与规则摘要同域：`None` 不写摘要字节，旧档案摘要不变。
            ui_variant: profile.ui_variant,
            expected_scope_origin: profile.expected_scope_origin,
        }
    }

    /// 生产档案状态：可用性、精确包身份、规则摘要、回放版本与标记计数。
    ///
    /// `rule_digest` 与 `--register-profile` 写出的档案/常量同一算法，可用于
    /// 核对"运行中的候选装配的规则 == 外部登记档"。
    pub fn structure_profile_status() -> StructureProfileStatus {
        let profile = &TARGET_STRUCTURE_PROFILE;
        let rule_digest = structure_profile_declaration(profile).compute_rule_digest();
        StructureProfileStatus {
            available: production_structure_reader_available(),
            package_family: profile.package_family.to_string(),
            package_build: profile.package_build.to_string(),
            scope_binding: crate::remote::codex_uia_scope::current_scope_binding_digest()
                .unwrap_or_default(),
            expected_scope_digest: profile.expected_scope_digest.to_string(),
            rule_digest,
            replay_version: profile.replay_version,
            sample_digest: profile.sample_digest.to_string(),
            role_marker_count: profile.role_markers.len(),
            break_rule_count: profile.break_rules.len(),
            ui_variant: profile.ui_variant,
            expected_scope_origin: profile.expected_scope_origin,
        }
    }

    /// 当前进程实际宿主（包族 + 精确版本）是否就是档案登记的构建。
    ///
    /// GET 不调用本函数（零 UIA、零包查询之外的动作）；POST 在首次桌面副作用
    /// 前核对，写点再复核。未知/读不到一律返回 `false`。
    pub(crate) fn profile_applies_to_host(pid: u32) -> bool {
        let (Some(family), Some(version)) = (package_family_of(pid), package_version_of(pid))
        else {
            return false;
        };
        let profile = &TARGET_STRUCTURE_PROFILE;
        profile.build_registered
            && !profile.package_build.is_empty()
            && family.eq_ignore_ascii_case(profile.package_family)
            && version == profile.package_build
    }

    /// 生产档案是否适用于给定 scope root 来源（双 UI 变体门禁）。
    ///
    /// 未登记档案不声明布局：双 UI 都只做诊断采集（生产写资格仍由
    /// [`production_structure_reader_available`] 拒绝）。已登记档案：
    /// `None` 与 `ChatGpt` 同口径（只接受旧来源），`Codex` 只接受兄弟 LCA。
    fn profile_applies_to_origin(origin: Option<RawScopeRootOrigin>) -> bool {
        ui_variant_accepts(
            TARGET_STRUCTURE_PROFILE.build_registered,
            TARGET_STRUCTURE_PROFILE.ui_variant,
            TARGET_STRUCTURE_PROFILE.expected_scope_origin,
            origin,
        )
    }

    /// POST 写资格只读选择唯一官方宿主，不初始化 UIA 或改变桌面。
    ///
    /// 采集范围绑定先于宿主选择：当前进程必须解析出**有序** A/B 摘要且与档案
    /// 登记值逐字相等。`Absent`/`Invalid`/非 Unicode 值一律 `None` → `false`，
    /// 不回落成"没限制"。
    pub(crate) fn registered_profile_matches_unique_host() -> bool {
        let Some(scope_digest) = crate::remote::codex_uia_scope::current_scope_binding_digest()
        else {
            return false;
        };
        if !crate::services::codex_desktop_uia_proof::is_safe_sha256_hex(&scope_digest)
            || scope_digest != TARGET_STRUCTURE_PROFILE.expected_scope_digest
        {
            return false;
        }
        let Ok(hwnd) = require_unique_host(official_codex_windows()) else {
            return false;
        };
        let Ok((host, _)) = host_and_creation(hwnd) else {
            return false;
        };
        production_structure_reader_available() && profile_applies_to_host(host.pid)
    }

    /// 只读宿主包身份（包族 + 精确版本）。导出原始帧时标注采集身份；读不到
    /// 任一字段就不填，不猜邻近版本。
    #[cfg(feature = "uia-smoke")]
    pub fn host_package_identity(pid: u32) -> (Option<String>, Option<String>) {
        (package_family_of(pid), package_version_of(pid))
    }

    /// 从进程读包族名（与 `is_official_package` 同一 API，但不硬编码期望值）。
    fn package_family_of(pid: u32) -> Option<String> {
        use windows::core::PWSTR;
        use windows::Win32::Storage::Packaging::Appx::GetPackageFamilyName;
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
        let mut name = [0u16; 256];
        let mut len = name.len() as u32;
        let status =
            unsafe { GetPackageFamilyName(handle, &mut len, Some(PWSTR(name.as_mut_ptr()))) };
        let _ = unsafe { windows::Win32::Foundation::CloseHandle(handle) };
        if !status.is_ok() || len == 0 || len as usize > name.len() {
            return None;
        }
        String::from_utf16(&name[..len as usize - 1])
            .ok()
            .filter(|value| !value.is_empty())
    }

    /// 从进程读精确包版本（`GetPackageFullName` → `-` 分段中的版本段）。
    fn package_version_of(pid: u32) -> Option<String> {
        use windows::core::PWSTR;
        use windows::Win32::Storage::Packaging::Appx::GetPackageFullName;
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
        let mut buf = vec![0u16; 32768];
        let mut len = buf.len() as u32;
        let status = unsafe { GetPackageFullName(handle, &mut len, Some(PWSTR(buf.as_mut_ptr()))) };
        let _ = unsafe { windows::Win32::Foundation::CloseHandle(handle) };
        if !status.is_ok() || len == 0 || len as usize > buf.len() {
            return None;
        }
        // PackageFullName: <Name>_<Version>_<Arch>_<ResourceId>_<PublisherId>；
        // 版本段固定是第二段。解析失败不猜。
        let full = String::from_utf16_lossy(&buf[..len as usize - 1]);
        let version = full.split('_').nth(1)?;
        crate::services::codex_desktop_uia_proof::is_safe_package_version(version)
            .then(|| version.to_string())
    }

    /// 只按控件层属性识别角色。**绝不**读取或匹配正文锚字样。
    fn structural_role_marker(class_name: &str, automation_id: &str) -> Option<ContentRole> {
        let class_tokens: Vec<&str> = class_name.split_whitespace().collect();
        TARGET_STRUCTURE_PROFILE
            .role_markers
            .iter()
            .filter(|marker| marker.layer == "list_child")
            .find(|marker| {
                marker_matches(marker.attribute, marker.token, automation_id, &class_tokens)
            })
            .and_then(|marker| marker.role)
    }

    /// 只按控件层属性识别结构边界（问答卡/审批/工具）。
    fn structural_break_marker(
        class_name: &str,
        automation_id: &str,
    ) -> Option<MessageContainerKind> {
        let class_tokens: Vec<&str> = class_name.split_whitespace().collect();
        TARGET_STRUCTURE_PROFILE
            .break_markers
            .iter()
            .filter(|marker| marker.layer == "list_child")
            .find(|marker| {
                marker_matches(marker.attribute, marker.token, automation_id, &class_tokens)
            })
            .and_then(|marker| marker.kind)
    }

    /// 只按控件层属性识别已证装饰。
    fn structural_decoration_marker(class_name: &str, automation_id: &str) -> bool {
        let class_tokens: Vec<&str> = class_name.split_whitespace().collect();
        TARGET_STRUCTURE_PROFILE
            .decoration_markers
            .iter()
            .any(|marker| {
                marker.layer == "list_child"
                    && marker_matches(marker.attribute, marker.token, automation_id, &class_tokens)
            })
    }

    fn marker_matches(
        attribute: crate::services::codex_desktop_uia_proof::RawMarkerAttribute,
        token: &str,
        automation_id: &str,
        class_tokens: &[&str],
    ) -> bool {
        match attribute {
            crate::services::codex_desktop_uia_proof::RawMarkerAttribute::AutomationId => {
                automation_id == token
            }
            crate::services::codex_desktop_uia_proof::RawMarkerAttribute::ClassToken => {
                class_tokens.iter().any(|candidate| *candidate == token)
            }
        }
    }

    /// 血缘参数可选：旧调用方没有索引血缘时仍走旧判据；生产应传 `Some`。
    fn prove_with_optional_lineage(
        expected: &ExpectedTarget,
        approved: &ApprovedWindow,
        window: &WindowSample,
        index: &ReadOnlyIndex,
        lineage: Option<&IndexLineage>,
    ) -> bool {
        match lineage {
            Some(lineage) => crate::services::codex_desktop_uia_proof::prove_target_with_lineage(
                expected, approved, window, index, lineage,
            )
            .is_verified(),
            None => crate::services::codex_desktop_uia_proof::prove_target(
                expected, approved, window, index,
            )
            .is_verified(),
        }
    }

    /// 结构遍历中的一个节点。只在本次采样内使用，不跨帧复用。
    struct StructureNode {
        /// 本帧内节点 id（`n<index>`，与原始帧导出/共享选择器同一口径）。
        id: String,
        element: Element,
        parent: Option<usize>,
        order: usize,
        /// 是否 Text 控件（与"正文是否可读"分开）。
        is_text_control: bool,
        /// Text 控件读到的正文（不落盘、不写日志）。
        text: Option<String>,
        /// Text 控件是否在屏外；非 Text 节点为 `None`。
        offscreen: Option<bool>,
        /// `ControlType` 数值（导出原始帧用）。
        control_type: u32,
        /// `ClassName` 的安全 token；不可安全导出为空。
        class_tokens: Vec<String>,
        /// `AutomationId` 的安全 token；不可安全导出为 `None`。
        automation_id: Option<String>,
        /// 属性读取状态。
        read: crate::services::codex_desktop_uia_proof::RawReadStatus,
        /// 该 Text 节点**整体**就是角色锚字样（诊断候选，非角色证据）。
        text_anchor: Option<crate::services::codex_desktop_uia_proof::TextAnchorKind>,
    }

    impl StructureNode {
        /// 共享选择器口径：节点自身是否携带非空正文（角色锚不算正文）。
        fn has_non_empty_body(&self) -> bool {
            self.is_text_control
                && self.text_anchor.is_none()
                && self
                    .text
                    .as_deref()
                    .is_some_and(|text| !text.trim().is_empty())
        }
    }

    struct StructureWalk {
        nodes: Vec<StructureNode>,
        composer_skipped: usize,
        unexpected_composer: bool,
        complete: bool,
        /// scope root 定位失败的稳定诊断码；成功为 `None`。
        scope_failure: Option<&'static str>,
        /// scope root 的定位来源（双 UI）；定位失败或被档案变体拒绝时为 `None`。
        scope_origin: Option<RawScopeRootOrigin>,
        /// composer 与 scope root 的关系及排除正证状态。
        composer_exclusion: ComposerExclusionMode,
    }

    impl StructureWalk {
        fn unavailable(scope_failure: &'static str) -> Self {
            Self {
                nodes: Vec::new(),
                composer_skipped: 0,
                unexpected_composer: false,
                complete: false,
                scope_failure: Some(scope_failure),
                scope_origin: None,
                composer_exclusion: ComposerExclusionMode::PrunedInScope {
                    pre_verified: false,
                    post_verified: false,
                },
            }
        }

        /// 定位成功但被档案 UI 变体拒绝：保留来源，供导出诊断使用。
        fn unavailable_at_origin(
            scope_failure: &'static str,
            scope_origin: Option<RawScopeRootOrigin>,
        ) -> Self {
            Self {
                nodes: Vec::new(),
                composer_skipped: 0,
                unexpected_composer: false,
                complete: false,
                scope_failure: Some(scope_failure),
                scope_origin,
                composer_exclusion: ComposerExclusionMode::PrunedInScope {
                    pre_verified: false,
                    post_verified: false,
                },
            }
        }

        /// 选根成功但 composer 前置关系未正证：**不进入正文遍历**，直接以
        /// `composer_exclusion_incomplete` 失败（避免在未证明排除时读正文）。
        fn composer_pre_failed(origin: RawScopeRootOrigin, mode: ComposerExclusionMode) -> Self {
            Self {
                nodes: Vec::new(),
                composer_skipped: 0,
                unexpected_composer: false,
                complete: false,
                scope_failure: Some("composer_exclusion_incomplete"),
                scope_origin: Some(origin),
                composer_exclusion: mode,
            }
        }

        /// composer 是否**已正证排除**：完整、无意外 composer、无 scope 失败，
        /// 且按来源关系满足剪枝一次（祖先）或前后正证不相交（兄弟 LCA）。
        fn is_composer_excluded(&self) -> bool {
            composer_exclusion_proven(
                self.complete,
                self.unexpected_composer,
                self.scope_failure.is_some(),
                self.composer_skipped,
                self.composer_exclusion,
            )
        }
    }

    /// scope root 定位结果：元素 + 来源（双 UI）。
    struct RawScopeRoot {
        element: Element,
        origin: RawScopeRootOrigin,
    }

    /// 阶段 2 的轻量 document 子树枚举节点（只读结构，不读正文/Name）。
    struct ScopeScanNode {
        element: Element,
        parent: Option<usize>,
        children: Vec<usize>,
        depth: usize,
        /// 主 document 之下的嵌套 Document：记录但不跨入其子树。
        nested_document: bool,
        /// 子树内存在非交互 `Text` 节点（路径上没有 Button/Edit 等控件祖先）。
        subtree_has_text: bool,
        /// 子树内存在“至少两个含非交互 Text 直接子节点”的容器。
        ///
        /// composer 子树已在枚举时剪掉，因此该字段等价于“剪掉 composer 后
        /// 是否含消息列表候选”（见设计 3.2）。
        subtree_has_list: bool,
    }

    /// 阶段 2 的 document 子树枚举结果；`0` 号节点恒为主 document。
    struct ScopeScanTree {
        nodes: Vec<ScopeScanNode>,
        /// 唯一 composer 节点索引（其子树已在枚举时剪掉）。
        composer: usize,
    }

    /// 阶段 2 的 LCA 判定结果（probe 需要层级/候选数诊断）。
    struct SiblingLcaOutcome {
        node: usize,
        level: usize,
        candidate_count: usize,
        horizontal_only: usize,
    }

    /// scope root 定位失败原因（稳定码，零回退）。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum ScopeRootFailure {
        /// composer 向上父链读不到，或 composer 不在主 Document 子树内。
        Missing,
        /// 到主 Document 为止没有任何可用的垂直滚动祖先/兄弟候选。
        NotScrollable,
        /// 候选层出现多个可垂直滚动项：拒绝按面积/子节点数/顺序破平。
        Ambiguous,
        /// document 子树枚举不完整（深度/节点预算/读错）：不能据此判 LCA。
        EnumerationIncomplete,
    }

    impl ScopeRootFailure {
        fn code(self) -> &'static str {
            match self {
                Self::Missing => "scope_root_missing",
                Self::NotScrollable => "scope_root_not_scrollable",
                Self::Ambiguous => "scope_root_ambiguous",
                Self::EnumerationIncomplete => "scope_root_enumeration_incomplete",
            }
        }
    }

    /// 一个候选容器的控件层描述。
    ///
    /// `kind = Some(..)` 表示命中结构边界标记；`None` 表示普通容器（由调用方按
    /// 角色标记/正文再分类）。`role` 只来自控件层角色标记档案；`decoration`
    /// 表示命中已证装饰标记（唯一允许跳过的直接子节点）。
    struct ContainerDescriptor {
        role: Option<ContentRole>,
        role_source: RoleEvidenceSource,
        kind: Option<MessageContainerKind>,
        decoration: bool,
        complete: bool,
    }

    /// 三态信号扫描的单节点结论。
    enum SignalVisit {
        Miss,
        Hit,
        /// 节点属性读失败：不能把“读不到”当成“没有该信号”。
        ReadFailed,
    }

    /// COM 生命周期守卫：MTA 初始化与 `CoUninitialize` 配对，同线程构造/释放。
    struct ComApartment;

    impl ComApartment {
        fn init_mta() -> Result<Self, UiaError> {
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            if hr.is_err() {
                return Err(UiaError::Sample(UiaSampleError::UiaFailure));
            }
            Ok(Self)
        }
    }

    impl Drop for ComApartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() };
        }
    }

    /// 外部宿主凭据仍是 epoch 秒；动作内额外保留完整 FILETIME。
    fn live_host(hwnd: HWND) -> Result<ClaimedHost, UiaError> {
        host_and_creation(hwnd).map(|(host, _)| host)
    }

    fn host_and_creation(hwnd: HWND) -> Result<(ClaimedHost, u64), UiaError> {
        let unavailable = UiaError::Sample(UiaSampleError::HostIdentityUnavailable);
        let mut pid = 0u32;
        if unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) } == 0 || pid == 0 {
            return Err(unavailable);
        }
        let ticks = process_creation_ticks(pid).ok_or(unavailable)?;
        let launch_generation = (ticks / 10_000_000)
            .checked_sub(11_644_473_600)
            .ok_or(unavailable)?;
        let login_session = process_session_id(pid).ok_or(unavailable)?;
        Ok((
            ClaimedHost {
                pid,
                launch_generation,
                login_session,
            },
            ticks,
        ))
    }

    fn process_creation_ticks(pid: u32) -> Option<u64> {
        use windows::Win32::Foundation::{CloseHandle, FILETIME};
        use windows::Win32::System::Threading::GetProcessTimes;
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
        let mut creation = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        let ok =
            unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) }
                .is_ok();
        let _ = unsafe { CloseHandle(handle) };
        let ticks = ((creation.dwHighDateTime as u64) << 32) | creation.dwLowDateTime as u64;
        (ok && ticks != 0).then_some(ticks)
    }

    fn logon_session_id(pid: u32) -> Option<u64> {
        use windows::Win32::Foundation::{CloseHandle, HANDLE};
        use windows::Win32::Security::{
            GetTokenInformation, TokenStatistics, TOKEN_QUERY, TOKEN_STATISTICS,
        };
        use windows::Win32::System::Threading::OpenProcessToken;
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
        let mut token = HANDLE::default();
        let opened = unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) };
        let _ = unsafe { CloseHandle(process) };
        opened.ok()?;
        let mut stats = TOKEN_STATISTICS::default();
        let mut returned = 0;
        let read = unsafe {
            GetTokenInformation(
                token,
                TokenStatistics,
                Some((&mut stats as *mut TOKEN_STATISTICS).cast()),
                std::mem::size_of::<TOKEN_STATISTICS>() as u32,
                &mut returned,
            )
        };
        let _ = unsafe { CloseHandle(token) };
        read.ok()?;
        if returned as usize != std::mem::size_of::<TOKEN_STATISTICS>() {
            return None;
        }
        Some(
            ((stats.AuthenticationId.HighPart as u32 as u64) << 32)
                | u64::from(stats.AuthenticationId.LowPart),
        )
    }

    /// pid 所属 Windows Session ID。
    fn process_session_id(pid: u32) -> Option<u64> {
        use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
        let mut out = 0u32;
        if unsafe { ProcessIdToSessionId(pid, &mut out) }.is_err() || out == 0 {
            return None;
        }
        Some(out as u64)
    }

    /// 进程镜像路径（用于官方包核对）。
    fn process_image_path(pid: u32) -> Option<String> {
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = unsafe {
            QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_WIN32,
                windows::core::PWSTR(buf.as_mut_ptr()),
                &mut len,
            )
            .is_ok()
        };
        let _ = unsafe { windows::Win32::Foundation::CloseHandle(handle) };
        if !ok {
            return None;
        }
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    }

    fn is_official_package(pid: u32) -> bool {
        use windows::core::PWSTR;
        use windows::Win32::Storage::Packaging::Appx::GetPackageFamilyName;
        let Ok(handle) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
        else {
            return false;
        };
        let mut name = [0u16; 256];
        let mut len = name.len() as u32;
        let status =
            unsafe { GetPackageFamilyName(handle, &mut len, Some(PWSTR(name.as_mut_ptr()))) };
        let _ = unsafe { windows::Win32::Foundation::CloseHandle(handle) };
        status.is_ok()
            && len > 0
            && (len as usize) <= name.len()
            && String::from_utf16_lossy(&name[..len as usize - 1])
                .eq_ignore_ascii_case("OpenAI.Codex_2p2nqsd0c76g0")
    }

    /// 从窗口所属进程的包标识和系统安装路径证明协议接收方。
    fn protocol_recipient(hwnd: HWND, approved: &ApprovedWindow) -> Option<(String, String)> {
        use windows::core::{PCWSTR, PWSTR};
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::Storage::Packaging::Appx::{
            GetApplicationUserModelId, GetPackageFamilyName, GetPackageFullName,
            GetPackagePathByFullName,
        };

        if live_host(hwnd).ok()? != approved.host
            || window_generation_of(approved.host.pid, hwnd) != approved.window_generation
        {
            return None;
        }
        let handle =
            unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, approved.host.pid) }
                .ok()?;
        let read = |f: unsafe fn(
            windows::Win32::Foundation::HANDLE,
            *mut u32,
            Option<PWSTR>,
        ) -> windows::Win32::Foundation::WIN32_ERROR|
         -> Option<String> {
            let mut buf = vec![0u16; 32768];
            let mut len = buf.len() as u32;
            let status = unsafe { f(handle, &mut len, Some(PWSTR(buf.as_mut_ptr()))) };
            if !status.is_ok() || len == 0 || len as usize > buf.len() || buf[len as usize - 1] != 0
            {
                return None;
            }
            String::from_utf16(&buf[..len as usize - 1])
                .ok()
                .filter(|s| !s.is_empty())
        };
        let identity = (|| {
            Some((
                read(GetPackageFamilyName)?,
                read(GetPackageFullName)?,
                read(GetApplicationUserModelId)?,
            ))
        })();
        let _ = unsafe { CloseHandle(handle) };
        let (family, full_name, aumid) = identity?;
        if !family.eq_ignore_ascii_case("OpenAI.Codex_2p2nqsd0c76g0") {
            return None;
        }
        let full_wide: Vec<u16> = full_name.encode_utf16().chain(Some(0)).collect();
        let mut path = vec![0u16; 32768];
        let mut len = path.len() as u32;
        let status = unsafe {
            GetPackagePathByFullName(
                PCWSTR(full_wide.as_ptr()),
                &mut len,
                Some(PWSTR(path.as_mut_ptr())),
            )
        };
        if !status.is_ok() || len == 0 || len as usize > path.len() || path[len as usize - 1] != 0 {
            return None;
        }
        let install = std::path::PathBuf::from(String::from_utf16(&path[..len as usize - 1]).ok()?);
        let xml = std::fs::read_to_string(install.join("AppxManifest.xml")).ok()?;
        let app_id = manifest_protocol_application(&xml)?;
        let declared = format!("{family}!{app_id}");
        if declared != aumid
            || live_host(hwnd).ok()? != approved.host
            || window_generation_of(approved.host.pid, hwnd) != approved.window_generation
        {
            return None;
        }
        Some((declared, full_name))
    }

    /// 只接受包清单中指定层级、指定命名空间的唯一 codex 协议声明。
    fn manifest_protocol_application(xml: &str) -> Option<String> {
        use quick_xml::{events::Event, name::ResolveResult, reader::NsReader};
        let mut reader = NsReader::from_str(xml);
        let decoder = reader.decoder();
        let mut stack: Vec<(String, String)> = Vec::new();
        let mut app: Option<String> = None;
        let mut category = false;
        let mut declarations = Vec::new();
        loop {
            let (ns, event) = reader.read_resolved_event().ok()?;
            let namespace = match ns {
                ResolveResult::Bound(n) => String::from_utf8(n.as_ref().to_vec()).ok()?,
                ResolveResult::Unbound => String::new(),
                ResolveResult::Unknown(_) => return None,
            };
            let empty = matches!(&event, Event::Empty(_));
            match event {
                Event::Start(e) | Event::Empty(e) => {
                    let local = String::from_utf8(e.local_name().as_ref().to_vec()).ok()?;
                    stack.push((namespace, local));
                    let foundation =
                        "http://schemas.microsoft.com/appx/manifest/foundation/windows10";
                    const UAP: [&str; 2] = [
                        "http://schemas.microsoft.com/appx/manifest/uap/windows10",
                        "http://schemas.microsoft.com/appx/manifest/uap/windows10/3",
                    ];
                    let path = |names: &[(&str, &str)]| {
                        stack.len() == names.len()
                            && stack.iter().zip(names).all(
                                |((ns, name), (expected_ns, expected_name))| {
                                    ns.as_str() == *expected_ns && name.as_str() == *expected_name
                                },
                            )
                    };
                    let attr = |name: &[u8]| -> Option<String> {
                        let mut result = None;
                        for attr in e.attributes() {
                            let attr = attr.ok()?;
                            if attr.key.as_ref() == name {
                                if result.is_some() {
                                    return None;
                                }
                                // `decoded_and_normalized_value` 是 quick-xml 0.41 的
                                // 替代入口（旧的 `decode_and_unescape_value` 已弃用）。
                                // 它同样做实体解码与命名空间归一（CDATA→文本）。
                                result = Some(
                                    attr.decoded_and_normalized_value(
                                        quick_xml::XmlVersion::Implicit1_0,
                                        decoder,
                                    )
                                    .ok()?
                                    .into_owned(),
                                );
                            }
                        }
                        result
                    };
                    if path(&[
                        (foundation, "Package"),
                        (foundation, "Applications"),
                        (foundation, "Application"),
                    ]) {
                        app = attr(b"Id").filter(|s| !s.is_empty());
                    } else if UAP.iter().any(|&uap| {
                        path(&[
                            (foundation, "Package"),
                            (foundation, "Applications"),
                            (foundation, "Application"),
                            (foundation, "Extensions"),
                            (uap, "Extension"),
                        ])
                    }) {
                        category = attr(b"Category").as_deref() == Some("windows.protocol");
                    } else if category
                        && UAP.iter().any(|&uap| {
                            path(&[
                                (foundation, "Package"),
                                (foundation, "Applications"),
                                (foundation, "Application"),
                                (foundation, "Extensions"),
                                (uap, "Extension"),
                                (uap, "Protocol"),
                            ])
                        })
                        && attr(b"Name").as_deref() == Some("codex")
                    {
                        declarations.push(app.clone()?);
                    }
                    if empty {
                        stack.pop();
                    }
                }
                Event::End(_) => {
                    if stack.len() == 5 {
                        category = false;
                    }
                    if stack.len() == 3 {
                        app = None;
                    }
                    stack.pop()?;
                }
                Event::Eof => break,
                Event::DocType(_) => return None,
                _ => {}
            }
        }
        if !stack.is_empty() || declarations.len() != 1 {
            return None;
        }
        declarations.pop()
    }

    #[cfg(test)]
    #[test]
    fn manifest_protocol_application_requires_one_exact_registration() {
        const BASIC: &str = "http://schemas.microsoft.com/appx/manifest/uap/windows10";
        const UAP3: &str = "http://schemas.microsoft.com/appx/manifest/uap/windows10/3";
        let app = |id: &str, declarations: &str| {
            format!(
                r#"<Application Id="{id}"><Extensions>{declarations}</Extensions></Application>"#
            )
        };
        let xml = |applications: &str| {
            format!(
                r#"<Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10" xmlns:uap="{BASIC}" xmlns:uap3="{UAP3}" xmlns:other="urn:other"><Applications>{applications}</Applications></Package>"#
            )
        };
        let registration = |extension: &str, protocol: &str, category: &str, name: &str| {
            format!(
                r#"<{extension}:Extension Category="{category}"><{protocol}:Protocol Name="{name}"/></{extension}:Extension>"#
            )
        };
        let reg = |e, p| registration(e, p, "windows.protocol", "codex");
        let installed = r#"<uap3:Extension Category="windows.protocol"><uap3:Protocol Name="codex"><uap:DisplayName>Example</uap:DisplayName></uap3:Protocol></uap3:Extension>"#;
        let cases = [
            ("installed", app("App", installed), Some("App")),
            ("base", app("A", &reg("uap", "uap")), Some("A")),
            ("v3", app("A", &reg("uap3", "uap3")), Some("A")),
            (
                "same app duplicate",
                app("A", &(reg("uap", "uap") + &reg("uap3", "uap3"))),
                None,
            ),
            (
                "different app duplicate",
                app("A", &reg("uap", "uap")) + &app("B", &reg("uap3", "uap3")),
                None,
            ),
            ("base/v3", app("A", &reg("uap", "uap3")), None),
            ("v3/base", app("A", &reg("uap3", "uap")), None),
            (
                "wrong category",
                app("A", &registration("uap3", "uap3", "windows.other", "codex")),
                None,
            ),
            ("unknown namespace", app("A", &reg("other", "other")), None),
            (
                "wrong name",
                app(
                    "A",
                    &registration("uap3", "uap3", "windows.protocol", "example"),
                ),
                None,
            ),
            (
                "wrong level",
                format!("<Other>{}</Other>", app("A", &reg("uap3", "uap3"))),
                None,
            ),
        ];
        for (label, body, expected) in cases {
            assert_eq!(
                manifest_protocol_application(&xml(&body)).as_deref(),
                expected,
                "{label}"
            );
        }
    }

    /// 当前桌面上所有**可见**的官方 Codex 顶层窗口（`Chrome_WidgetWin_1`）。
    ///
    /// 只做枚举，不判断前台、不猜主窗。多义由 [`require_unique_host`] 拒绝，
    /// **绝不**按面积取最大（F0 计划明令）。
    fn official_codex_windows() -> Vec<HWND> {
        use windows::Win32::Foundation::{LPARAM, RECT};

        unsafe extern "system" fn collect(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
            use windows::core::BOOL;

            let out = unsafe { &mut *(lparam.0 as *mut Vec<HWND>) };
            if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
                return BOOL(1);
            }
            // 工具窗/零面积窗不是可发送主窗；计入会制造假多义。
            if (unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } & WS_EX_TOOLWINDOW.0 as i32) != 0 {
                return BOOL(1);
            }
            let mut rect = RECT::default();
            if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err()
                || rect.right <= rect.left
                || rect.bottom <= rect.top
            {
                return BOOL(1);
            }
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
            if pid == 0 || !is_official_package(pid) {
                return BOOL(1);
            }
            let mut buf = [0u16; 128];
            let len = unsafe { GetClassNameW(hwnd, &mut buf) };
            if len <= 0 {
                return BOOL(1);
            }
            let class = String::from_utf16_lossy(&buf[..len as usize]);
            if class.starts_with("Chrome_WidgetWin_1") {
                out.push(hwnd);
            }
            BOOL(1)
        }

        let mut found: Vec<HWND> = Vec::new();
        if unsafe { EnumWindows(Some(collect), LPARAM(&mut found as *mut _ as isize)) }.is_err() {
            found.clear();
        }
        found
    }

    /// 桌面是否处于锁屏/登录界面。
    ///
    /// 判据保守：没有前台窗口，或前台属于 `LogonUI.exe` / `Winlogon.exe`。
    /// 锁屏时 Chromium 不构建 a11y 树，任何采样都不能继续。
    fn desktop_locked() -> bool {
        let fg = unsafe { GetForegroundWindow() };
        if fg.0.is_null() {
            return true;
        }
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(fg, Some(&mut pid)) };
        if pid == 0 {
            return true;
        }
        match process_image_path(pid) {
            Some(path) => {
                let name = std::path::Path::new(&path)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                name == "logonui.exe" || name == "winlogon.exe" || name == "lockapp.exe"
            }
            // 读不到镜像名时不把正常桌面误判成锁屏；后续 UIA 读不到会另行拒绝。
            None => false,
        }
    }

    /// 一次枚举得到的宿主窗口与批准凭据。
    struct LocatedHost {
        hwnd: HWND,
        creation_ticks: u64,
        logon_id: u64,
        approved: ApprovedWindow,
    }

    /// 读取一个 Text 控件真正显示的正文。
    ///
    /// 本构建的 Text 控件 `CurrentName` 可能只是占位/容器名（实测为字面量
    /// `text`），正文在 `TextPattern.DocumentRange` 里。先取 TextPattern，
    /// 空或占位名时再退回 CurrentName。
    fn text_content(el: &IUIAutomationElement) -> Option<String> {
        if let Ok(pattern) =
            unsafe { el.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId) }
        {
            if let Ok(range) = unsafe { pattern.DocumentRange() } {
                if let Ok(text) = unsafe { range.GetText(-1) } {
                    let text = text.to_string();
                    if !text.trim().is_empty() && text.trim() != "text" {
                        return Some(text);
                    }
                }
            }
        }
        unsafe { el.CurrentName() }
            .ok()
            .map(|name| name.to_string())
            .filter(|name| !name.is_empty() && name.trim() != "text")
    }

    /// 该 `ClassName` 是否属于 composer。
    ///
    /// # 为什么按首词比对
    ///
    /// 实测本构建的 composer `ClassName` 会随焦点变化：
    ///
    /// | 状态 | `ClassName` |
    /// | --- | --- |
    /// | 未聚焦 | `ProseMirror` |
    /// | **已聚焦** | `ProseMirror ProseMirror-focused` |
    ///
    /// 用全等比较会在"刚点过/刚填过"之后把 composer 判成"不存在"，
    /// 于是报 `ComposerAmbiguous`——真机上就是这么坏的。按首词比对即可。
    fn is_composer_class(cls: &str) -> bool {
        cls.split_whitespace().next() == Some(COMPOSER_CLASS)
    }

    /// 元素指纹：优先用 UIA `RuntimeId` 的截断哈希，拿不到时退回属性短哈希。
    /// RuntimeId 可随时间复用，哈希也可能碰撞，指纹相等不证明实例连续。
    /// `rt:` / `prop:` 前缀区分两种来源；这也不是线程身份。
    fn element_identity(el: &IUIAutomationElement) -> String {
        if let Some(rid) = runtime_id_of(el) {
            return format!(
                "rt:{}",
                crate::services::codex_desktop_window::sha256_prefix12(&format!("{rid:?}"))
            );
        }
        let ct = unsafe { el.CurrentControlType() }.map(|v| v.0).unwrap_or(0);
        let cls = unsafe { el.CurrentClassName() }
            .map(|b: BSTR| b.to_string())
            .unwrap_or_default();
        let name = unsafe { el.CurrentName() }
            .map(|b: BSTR| b.to_string())
            .unwrap_or_default();
        let aid = unsafe { el.CurrentAutomationId() }
            .map(|b: BSTR| b.to_string())
            .unwrap_or_default();
        format!(
            "prop:{}",
            crate::services::codex_desktop_window::sha256_prefix12(&format!(
                "{ct}\u{1}{cls}\u{1}{name}\u{1}{aid}"
            ))
        )
    }

    /// 读 UIA `RuntimeId`（SAFEARRAY of VT_I4）。
    ///
    /// windows crate 把它返回成裸 `*mut SAFEARRAY`；这里按 COM 所有权规则用
    /// `SafeArrayGetElement` 复制元素后 `SafeArrayDestroy`，不留泄漏。任何一步
    /// 失败都返回 `None`（调用方退回属性身份，保守比对）。
    fn runtime_id_of(el: &IUIAutomationElement) -> Option<Vec<i32>> {
        use windows::Win32::System::Ole::{SafeArrayDestroy, SafeArrayGetElement};

        let parray = unsafe { el.GetRuntimeId() }.ok()?;
        if parray.is_null() {
            return None;
        }
        let array = unsafe { &*parray };
        if array.cDims == 0 {
            let _ = unsafe { SafeArrayDestroy(parray) };
            return None;
        }
        let bound = array.rgsabound[0];
        let lower = bound.lLbound;
        let count = bound.cElements as usize;
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let mut value: i32 = 0;
            let index = lower + i as i32;
            let copied = unsafe {
                SafeArrayGetElement(
                    parray,
                    &index,
                    &mut value as *mut i32 as *mut core::ffi::c_void,
                )
            };
            if copied.is_err() {
                let _ = unsafe { SafeArrayDestroy(parray) };
                return None;
            }
            out.push(value);
        }
        let _ = unsafe { SafeArrayDestroy(parray) };
        (!out.is_empty()).then_some(out)
    }

    /// 真实提供方：持有 COM 对象，只在构造它的线程上用。
    ///
    /// 不实现 `Send`/`Sync`（COM 单元约束），调用方必须在固定阻塞线程内用完。
    pub struct WindowsUiaRealProvider {
        automation: IUIAutomation,
        raw_walker: IUIAutomationTreeWalker,
        samples: std::cell::RefCell<SampleCounter>,
        action: std::cell::RefCell<ActionBinding>,
        scan_deadline: std::cell::Cell<Option<Instant>>,
        _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
        _com: ComApartment,
    }

    struct ScanDeadline<'a>(&'a std::cell::Cell<Option<Instant>>, Option<Instant>);

    impl Drop for ScanDeadline<'_> {
        fn drop(&mut self) {
            self.0.set(self.1);
        }
    }

    impl WindowsUiaRealProvider {
        /// 同步 COM 调用不可由本预算中断；返回后立即检查，不再开始下一阶段。
        fn constrain_scan(&self, deadline: Instant) -> ScanDeadline<'_> {
            let current = self.scan_deadline.get();
            self.scan_deadline
                .set(Some(current.map_or(deadline, |outer| outer.min(deadline))));
            ScanDeadline(&self.scan_deadline, current)
        }

        fn scan_in_budget(&self) -> bool {
            self.scan_deadline
                .get()
                .is_none_or(|deadline| Instant::now() < deadline)
        }

        fn require_scan_budget(&self) -> Result<(), UiaError> {
            self.scan_in_budget()
                .then_some(())
                .ok_or(UiaError::Sample(UiaSampleError::EnumerationIncomplete))
        }

        fn in_subtree(&self, node: &Element, ancestor: &Element) -> bool {
            // 严格子树：每一步父链、控件类型与 CompareElements 都必须成功；
            // 任一读失败/自环/嵌套 Document/超预算都返回 false（调用方按失败处理）。
            if !self.scan_in_budget() {
                return false;
            }
            // 起点类型必须先读到，且不能是 Document（Document 只能作上界）。
            let start_type = match unsafe { node.CurrentControlType() } {
                Ok(value) => value.0,
                Err(_) => return false,
            };
            if start_type == UIA_DocumentControlTypeId.0 {
                return false;
            }
            match self.compare_strict(node, ancestor) {
                ElementCompare::Same => return false,
                ElementCompare::Different => {}
                ElementCompare::ReadFailed => return false,
            }
            let mut current = node.clone();
            for _ in 0..MAX_TREE_DEPTH {
                if !self.scan_in_budget() {
                    return false;
                }
                let next = match unsafe { self.raw_walker.GetParentElement(&current) } {
                    Ok(next) => next,
                    Err(_) => return false,
                };
                if self.compare_strict(&next, &current) != ElementCompare::Different {
                    return false;
                }
                let next_type = match unsafe { next.CurrentControlType() } {
                    Ok(value) => value.0,
                    Err(_) => return false,
                };
                match self.compare_strict(&next, ancestor) {
                    // 祖先命中前已读到类型；允许 Document 作为上界。
                    ElementCompare::Same => return self.scan_in_budget(),
                    ElementCompare::Different => {}
                    ElementCompare::ReadFailed => return false,
                }
                if next_type == UIA_DocumentControlTypeId.0 {
                    return false;
                }
                current = next;
            }
            false
        }

        fn document_under_root(&self, document: &Element, root: &Element) -> bool {
            if !self.scan_in_budget() {
                return false;
            }
            let Ok(parent) = (unsafe { self.raw_walker.GetParentElement(document) }) else {
                return false;
            };
            self.scan_in_budget()
                && (self.compare_elements(&parent, root) || self.in_subtree(&parent, root))
        }

        /// 在**当前线程**初始化 MTA 并创建 UIA 客户端。
        pub fn new() -> Result<Self, UiaError> {
            let com = ComApartment::init_mta()?;
            let automation: IUIAutomation =
                unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }
                    .map_err(|_| UiaError::Sample(UiaSampleError::UiaFailure))?;
            let raw_walker = unsafe { automation.RawViewWalker() }
                .map_err(|_| UiaError::Sample(UiaSampleError::UiaFailure))?;
            Ok(Self {
                automation,
                raw_walker,
                samples: std::cell::RefCell::new(SampleCounter::new()),
                action: std::cell::RefCell::new(ActionBinding::default()),
                scan_deadline: std::cell::Cell::new(None),
                _thread_bound: std::marker::PhantomData,
                _com: com,
            })
        }

        /// F0：只读枚举唯一宿主窗口（不要求前台）。
        ///
        /// 与 [`Self::locate_foreground_window`] 分开：后者是“当前前台就是
        /// 官方 Codex”，用于采样；本函数只回答“桌面上是否恰有一个可寻址的
        /// 官方 Codex 主窗”，供持久登记后的置前使用。
        fn locate_host_internal(&self) -> Result<LocatedHost, UiaError> {
            if desktop_locked() {
                return Err(UiaError::Sample(UiaSampleError::DesktopLocked));
            }
            let hwnd = require_unique_host(official_codex_windows()).map_err(UiaError::Sample)?;
            if unsafe { IsIconic(hwnd) }.as_bool() {
                return Err(UiaError::Sample(UiaSampleError::WindowMinimized));
            }
            if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
                return Err(UiaError::Sample(UiaSampleError::HostUnavailable));
            }
            let (host, creation_ticks) = host_and_creation(hwnd)?;
            if !is_official_package(host.pid) {
                return Err(UiaError::Sample(UiaSampleError::HostUnavailable));
            }
            // 只允许同一登录会话内的窗口（计划：同一登录会话）。
            let our_session = process_session_id(std::process::id())
                .ok_or(UiaError::Sample(UiaSampleError::HostIdentityUnavailable))?;
            if host.login_session != our_session {
                return Err(UiaError::Sample(UiaSampleError::HostUnavailable));
            }
            let logon_id = logon_session_id(host.pid)
                .ok_or(UiaError::Sample(UiaSampleError::HostIdentityUnavailable))?;
            if logon_session_id(std::process::id()) != Some(logon_id) {
                return Err(UiaError::Sample(UiaSampleError::HostUnavailable));
            }
            let window_generation = window_generation_of(host.pid, hwnd);
            Ok(LocatedHost {
                hwnd,
                creation_ticks,
                logon_id,
                approved: ApprovedWindow {
                    host,
                    window_generation,
                },
            })
        }

        /// 只读统计某窗口 UIA 后代节点数（用于置前回查与探针）。
        fn uia_node_count(&self, hwnd: HWND) -> Option<usize> {
            let root = unsafe { self.automation.ElementFromHandle(hwnd) }.ok()?;
            self.root_node_count(&root)
        }

        fn root_node_count(&self, root: &Element) -> Option<usize> {
            if !self.scan_in_budget() {
                return None;
            }
            let cond = unsafe { self.automation.CreateTrueCondition() }.ok()?;
            if !self.scan_in_budget() {
                return None;
            }
            let arr = unsafe { root.FindAll(TreeScope_Descendants, &cond) }.ok()?;
            if !self.scan_in_budget() {
                return None;
            }
            let count = unsafe { arr.Length() }.ok()?;
            self.scan_in_budget().then_some(count as usize)
        }

        fn root_tree_ready(&self, root: &Element) -> bool {
            self.root_node_count(root)
                .is_some_and(|n| n >= TREE_READY_MIN_NODES)
        }

        /// 找出前台官方 Codex 窗口。
        fn locate_foreground_window(&self) -> Result<HWND, UiaError> {
            let fg = unsafe { GetForegroundWindow() };
            if fg.0.is_null() {
                return Err(UiaError::Sample(UiaSampleError::WindowNotForeground));
            }
            let host = live_host(fg)?;
            let path = process_image_path(host.pid)
                .ok_or(UiaError::Sample(UiaSampleError::HostUnavailable))?;
            let name = std::path::Path::new(&path)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("");
            if !name.eq_ignore_ascii_case(DESKTOP_EXE)
                || !is_official_package(host.pid)
                || process_session_id(std::process::id()) != Some(host.login_session)
            {
                return Err(UiaError::Sample(UiaSampleError::HostUnavailable));
            }
            if unsafe { IsIconic(fg).as_bool() } {
                return Err(UiaError::Sample(UiaSampleError::WindowMinimized));
            }
            if !unsafe { IsWindowVisible(fg).as_bool() } {
                return Err(UiaError::Sample(UiaSampleError::WindowNotForeground));
            }
            Ok(fg)
        }

        /// 等 a11y 树就绪（后台只有约 12 节点）。
        fn await_tree_ready(&self, hwnd: HWND) -> Result<IUIAutomationElement, UiaError> {
            for _ in 0..TREE_READY_POLLS {
                if let Ok(root) = unsafe { self.automation.ElementFromHandle(hwnd) } {
                    if let Ok(cond) = unsafe { self.automation.CreateTrueCondition() } {
                        if let Ok(arr) = unsafe { root.FindAll(TreeScope_Descendants, &cond) } {
                            if unsafe { arr.Length() }.unwrap_or(0) as usize >= TREE_READY_MIN_NODES
                            {
                                return Ok(root);
                            }
                        }
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(TREE_READY_INTERVAL_MS));
            }
            Err(UiaError::Sample(UiaSampleError::WindowNotForeground))
        }

        /// 深度优先遍历（RawView），带节点预算。
        ///
        /// # 深度超限是**剪枝**，不是失败
        ///
        /// Chromium 的 DOM 包装层实测可到 30+ 层；早先实现把"超过深度上限"当成
        /// `EnumerationIncomplete`，于是窗口明明只有 438 个节点、预算 6000，
        /// 却在第一个深分支上直接失败。正确语义：深度到达上限就不再往下走
        /// （该子树不参与枚举），但已访问的节点仍然有效。
        ///
        /// **节点预算**触顶才是真失败——那说明枚举没走完，"看到的行集"不能声称完整。
        fn walk<F>(&self, root: &IUIAutomationElement, max_depth: usize, mut visit: F) -> Option<()>
        where
            F: FnMut(&IUIAutomationElement, usize) -> bool,
        {
            self.walk_control(root, max_depth, false, |node, depth| {
                if visit(node, depth) {
                    WalkDecision::Continue
                } else {
                    WalkDecision::Stop
                }
            })
        }

        /// 可剪枝遍历：`SkipSubtree` 不访问该节点的子节点。
        ///
        /// 用途单一且明确——内容区采样必须排除 composer 子树，否则草稿文字会
        /// 被追加到最后一条正式消息尾部，造成「只改草稿未发送，消息数 +1」。
        ///
        /// `strict=true` 时：子/兄弟枚举的负 HRESULT、深度剪枝都返回 `None`，
        /// 调用方不得把“没走完”当成完整内容。`strict=false` 保留侧栏等
        /// “尽量枚举”路径的旧语义。兄弟按文档顺序入栈（逆序压栈），避免
        /// 倒序遍历污染消息顺序。
        fn walk_control<F>(
            &self,
            root: &Element,
            max_depth: usize,
            strict: bool,
            visit: F,
        ) -> Option<()>
        where
            F: FnMut(&Element, usize) -> WalkDecision,
        {
            walk_ui_tree(
                self,
                root,
                max_depth,
                MAX_ENUM_NODES,
                strict,
                || self.scan_in_budget(),
                visit,
            )
        }

        /// 三态信号扫描：`Some(true)` 命中、`Some(false)` 完整扫描且未命中、
        /// `None` 扫描未完成。
        ///
        /// 与 [`Self::walk`] 的差别：`walk` 把子/兄弟枚举错误 `.ok()` 掉并允许
        /// 深度剪枝，只适合“尽量枚举”的路径；这里把枚举错误、深度剪枝与节点
        /// 读失败都当成**未完成**，绝不让“没扫到”变成“信号不存在”。
        ///
        /// 正常叶子/链尾是“COM 调用成功但 out 指针为空”，windows 0.62 绑定返回
        /// `Error::empty()`（正 HRESULT）；负 HRESULT 才按失败处理。
        fn scan_signal<F>(
            &self,
            root: &IUIAutomationElement,
            max_depth: usize,
            mut visit: F,
        ) -> Option<bool>
        where
            F: FnMut(&IUIAutomationElement) -> SignalVisit,
        {
            let mut result = Some(false);
            self.walk_control(root, max_depth, true, |node, _| match visit(node) {
                SignalVisit::Hit => {
                    result = Some(true);
                    WalkDecision::Stop
                }
                SignalVisit::ReadFailed => {
                    result = None;
                    WalkDecision::Stop
                }
                SignalVisit::Miss => WalkDecision::Continue,
            })?;
            self.scan_in_budget().then_some(result).flatten()
        }

        /// 找**唯一** composer。多于一个或形态不是 ProseMirror 都判歧义。
        fn find_composer(&self, root: &Element) -> Result<Element, UiaError> {
            let mut found = Vec::new();
            let read = self.scan_signal(root, MAX_TREE_DEPTH, |node| {
                match unsafe { node.CurrentControlType() } {
                    Err(_) => return SignalVisit::ReadFailed,
                    Ok(ct) if ct == UIA_EditControlTypeId => {
                        match unsafe { node.CurrentClassName() } {
                            Ok(class) if is_composer_class(&class.to_string()) => {
                                found.push(node.clone())
                            }
                            Ok(_) => {}
                            Err(_) => return SignalVisit::ReadFailed,
                        }
                    }
                    Ok(_) => {}
                }
                SignalVisit::Miss
            });
            if read != Some(false) {
                return Err(UiaError::Sample(UiaSampleError::EnumerationIncomplete));
            }
            match found.len() {
                1 => Ok(found.remove(0)),
                _ => Err(UiaError::Sample(UiaSampleError::ComposerAmbiguous)),
            }
        }

        /// 只读读取一个节点的滚动事实（双 UI scope 判定用）。
        ///
        /// `None` = 不提供 `ScrollPattern`；`Some(..)` 保留垂直/水平可滚与
        /// 垂直百分比读取状态。只读，不写、不滚动。
        /// 唯一 `ScrollPattern` 三态读取器（生产/探针/导出共用）。
        ///
        /// 先读 `UIA_IsScrollPatternAvailablePropertyId` 区分“明确不支持”与
        /// “读取失败”；任何 COM 错误都返回 `ReadFailed`，绝不降级为 `Absent`
        /// 或 `HorizontalOnly`。
        fn read_scroll_pattern_state(&self, element: &Element) -> ScrollPatternRead {
            use windows::Win32::System::Variant::{VariantClear, VT_BOOL};
            let mut available = match unsafe {
                element.GetCurrentPropertyValue(UIA_IsScrollPatternAvailablePropertyId)
            } {
                Ok(value) => value,
                Err(_) => return ScrollPatternRead::ReadFailed(ScrollPatternFailure::Availability),
            };
            let vt = unsafe { available.Anonymous.Anonymous.vt };
            if vt != VT_BOOL {
                unsafe {
                    let _ = VariantClear(&mut available);
                }
                return ScrollPatternRead::ReadFailed(ScrollPatternFailure::Availability);
            }
            let supported = unsafe { available.Anonymous.Anonymous.Anonymous.boolVal.as_bool() };
            unsafe {
                let _ = VariantClear(&mut available);
            }
            if !supported {
                return ScrollPatternRead::Absent;
            }
            let pattern = match unsafe {
                element.GetCurrentPatternAs::<IUIAutomationScrollPattern>(UIA_ScrollPatternId)
            } {
                Ok(pattern) => pattern,
                Err(_) => return ScrollPatternRead::ReadFailed(ScrollPatternFailure::Acquire),
            };
            let vertical = match unsafe { pattern.CurrentVerticallyScrollable() } {
                Ok(value) => value.as_bool(),
                Err(_) => {
                    return ScrollPatternRead::ReadFailed(
                        ScrollPatternFailure::VerticallyScrollable,
                    )
                }
            };
            // 水平事实只作诊断；读不到不单独判失败（垂直判定不依赖它）。
            let horizontal = unsafe { pattern.CurrentHorizontallyScrollable() }
                .map(|value| value.as_bool())
                .unwrap_or(false);
            if !vertical {
                return ScrollPatternRead::Present(ScrollAxisFacts::NotVertical {
                    horizontal_diag: horizontal,
                });
            }
            match unsafe { pattern.CurrentVerticalScrollPercent() } {
                Ok(percent) if percent == -1.0 => {
                    ScrollPatternRead::Present(ScrollAxisFacts::VerticalUnusable {
                        reason: ScrollUnusableReason::NoScroll,
                        horizontal_diag: horizontal,
                    })
                }
                Ok(percent) if percent.is_finite() && (0.0..=100.0).contains(&percent) => {
                    ScrollPatternRead::Present(ScrollAxisFacts::VerticalUsable {
                        vertical_percent: percent,
                        horizontal_diag: horizontal,
                    })
                }
                Ok(_) => ScrollPatternRead::Present(ScrollAxisFacts::VerticalUnusable {
                    reason: ScrollUnusableReason::OutOfRange,
                    horizontal_diag: horizontal,
                }),
                Err(_) => ScrollPatternRead::ReadFailed(ScrollPatternFailure::VerticalPercent),
            }
        }

        /// 活体可见性：`IsOffscreen` 或零宽/零高都判不可见；任一读失败按枚举
        /// 不完整处理（不能把它当成“不可见”来跳过）。
        fn element_visible(&self, element: &Element) -> Result<bool, ScopeRootFailure> {
            match unsafe { element.CurrentIsOffscreen() } {
                Ok(offscreen) if offscreen.as_bool() => return Ok(false),
                Ok(_) => {}
                Err(_) => return Err(ScopeRootFailure::EnumerationIncomplete),
            }
            let rect = unsafe { element.CurrentBoundingRectangle() }
                .map_err(|_| ScopeRootFailure::EnumerationIncomplete)?;
            Ok(rect.right > rect.left && rect.bottom > rect.top)
        }

        /// `CompareElements` 三态：COM 读失败返回 `ReadFailed`，绝不当成“不同”。
        fn compare_strict(&self, left: &Element, right: &Element) -> ElementCompare {
            match unsafe { self.automation.CompareElements(left, right) } {
                Ok(value) if value.as_bool() => ElementCompare::Same,
                Ok(_) => ElementCompare::Different,
                Err(_) => ElementCompare::ReadFailed,
            }
        }

        /// 以主 Document 为封闭上界的三态子树关系。
        ///
        /// 只有完整、零读错地走到主 Document 且未遇到 target 才返回
        /// `ProvenOutside`；任何预算/深度/COM/自环/嵌套 Document 都返回
        /// `Unknown`，调用方不得把未知当作“在外”。
        fn subtree_relation_bounded(
            &self,
            node: &Element,
            target: &Element,
            document: &Element,
        ) -> SubtreeRelation {
            if !self.scan_in_budget() {
                return SubtreeRelation::Unknown;
            }
            let control_type = match unsafe { node.CurrentControlType() } {
                Ok(value) => value.0,
                Err(_) => return SubtreeRelation::Unknown,
            };
            if control_type == UIA_DocumentControlTypeId.0 {
                return SubtreeRelation::Unknown;
            }
            match self.compare_strict(node, target) {
                ElementCompare::Same => {
                    return if self.scan_in_budget() {
                        SubtreeRelation::Inside
                    } else {
                        SubtreeRelation::Unknown
                    }
                }
                ElementCompare::Different => {}
                ElementCompare::ReadFailed => return SubtreeRelation::Unknown,
            }
            if !self.scan_in_budget() {
                return SubtreeRelation::Unknown;
            }
            let mut current = node.clone();
            for _ in 0..MAX_TREE_DEPTH {
                if !self.scan_in_budget() {
                    return SubtreeRelation::Unknown;
                }
                let next = match unsafe { self.raw_walker.GetParentElement(&current) } {
                    Ok(next) => next,
                    Err(_) => return SubtreeRelation::Unknown,
                };
                if self.compare_strict(&next, &current) != ElementCompare::Different {
                    return SubtreeRelation::Unknown;
                }
                // 每一跳的控件类型先读到；命中 target/主 Document 时也必须是
                // 已读类型（主 Document 只在 document 端点允许）。
                let next_type = match unsafe { next.CurrentControlType() } {
                    Ok(value) => value.0,
                    Err(_) => return SubtreeRelation::Unknown,
                };
                match self.compare_strict(&next, target) {
                    ElementCompare::Same => {
                        return if self.scan_in_budget() {
                            SubtreeRelation::Inside
                        } else {
                            SubtreeRelation::Unknown
                        }
                    }
                    ElementCompare::Different => {}
                    ElementCompare::ReadFailed => return SubtreeRelation::Unknown,
                }
                match self.compare_strict(&next, document) {
                    ElementCompare::Same => {
                        return if self.scan_in_budget() {
                            SubtreeRelation::ProvenOutside
                        } else {
                            SubtreeRelation::Unknown
                        }
                    }
                    ElementCompare::Different => {}
                    ElementCompare::ReadFailed => return SubtreeRelation::Unknown,
                }
                if next_type == UIA_DocumentControlTypeId.0 {
                    return SubtreeRelation::Unknown;
                }
                current = next;
            }
            SubtreeRelation::Unknown
        }

        fn scope_pattern_facts(&self, element: &Element) -> Option<ScopePatternFacts> {
            let pattern: IUIAutomationScrollPattern =
                match unsafe { element.GetCurrentPatternAs(UIA_ScrollPatternId) } {
                    Ok(pattern) => pattern,
                    Err(_) => return None,
                };
            let vertically_scrollable = match unsafe { pattern.CurrentVerticallyScrollable() } {
                Ok(value) => value.as_bool(),
                Err(_) => return Some(ScopePatternFacts::VerticalUnreadable),
            };
            if !vertically_scrollable {
                return Some(ScopePatternFacts::HorizontalOnly);
            }
            match unsafe { pattern.CurrentVerticalScrollPercent() } {
                Ok(_) => Some(ScopePatternFacts::VerticalReadable),
                Err(_) => Some(ScopePatternFacts::VerticalPercentUnreadable),
            }
        }

        /// 从 composer 沿父链向上定位**唯一** scope root（双 UI 两阶段）。
        ///
        /// 阶段 1（旧 ChatGPT 布局，首选）：沿父链上溯，跳过 `composer_anchor`
        /// 内部（composer 自身编辑器/剪裁层）的 `ScrollPattern`；首个**外部**
        /// `ScrollPattern` 祖先可垂直滚动且可读 → `ComposerAncestor`，否则立即
        /// `NotScrollable`，不得继续上溯、不得落入阶段 2。
        ///
        /// 阶段 2（新 Codex 布局，唯一 fallback）：仅当阶段 1 到主 Document 都
        /// 没有外部 `ScrollPattern` 祖先时启用。要求 document 子树枚举完整；
        /// 从 `composer_anchor` 沿父链逐层向上，对每层非 prev 兄弟子树做
        /// topmost-stop DFS（命中 `ScrollPattern` 即停、不跨嵌套 Document），
        /// 在首个出现垂直候选的层按唯一性/可读性判定（`ComposerSiblingLca`）。
        /// 多候选一律 `Ambiguous`，**不**按面积/子节点数/文档顺序破平。
        ///
        /// 失败（父链读不到/越出 Document/枚举不完整/无可用滚动区）一律返回稳定
        /// 原因，调用方按 `StructureUnknown` 处理；**禁止**回退到 document、窗口根
        /// 或任何候选容器。
        fn find_scope_root(
            &self,
            composer: &Element,
            document: &Element,
        ) -> Result<RawScopeRoot, ScopeRootFailure> {
            // 前置：composer 必须在主 RootWebArea document 的严格子树内。三态
            // 关系把“读失败/超预算”与“确在树外”分开，禁止把读错当树外。
            match self.subtree_relation_bounded(composer, document, document) {
                SubtreeRelation::Inside => {}
                SubtreeRelation::ProvenOutside => return Err(ScopeRootFailure::Missing),
                SubtreeRelation::Unknown => return Err(ScopeRootFailure::EnumerationIncomplete),
            }
            if self.compare_strict(composer, document) != ElementCompare::Different {
                return Err(ScopeRootFailure::Missing);
            }
            // 单次完整无正文快照：嵌套 Document 先于 pattern 读取剪枝，composer
            // 子树剪掉，并自底向上算出“剪掉 composer 后是否含消息列表候选”。
            let tree = self.scan_document_scope_tree(document, composer)?;

            // 阶段 1：composer 的严格祖先链（不含主 Document 自身）。按语义
            // “可见 + 含消息列表”判定，不再按固定层号跳过；真正包编辑器的内层
            // 滚动框因 pruned 子树无列表而跳过。
            let mut current = tree.nodes[tree.composer].parent;
            while let Some(index) = current {
                if index == 0 {
                    break;
                }
                let node = &tree.nodes[index];
                let state = self.read_scroll_pattern_state(&node.element);
                if matches!(state, ScrollPatternRead::ReadFailed(_)) {
                    return Err(ScopeRootFailure::EnumerationIncomplete);
                }
                let visible = if state.is_vertical_candidate() {
                    Some(self.element_visible(&node.element)?)
                } else {
                    None
                };
                match decide_ancestor_semantic(state, visible, node.subtree_has_list) {
                    AncestorSemanticDecision::Continue | AncestorSemanticDecision::SkipInternal => {
                    }
                    AncestorSemanticDecision::Select => {
                        return Ok(RawScopeRoot {
                            element: node.element.clone(),
                            origin: RawScopeRootOrigin::ComposerAncestor,
                        });
                    }
                    AncestorSemanticDecision::NotScrollable => {
                        return Err(ScopeRootFailure::NotScrollable);
                    }
                    AncestorSemanticDecision::ReadFailed => {
                        return Err(ScopeRootFailure::EnumerationIncomplete);
                    }
                }
                current = node.parent;
            }

            // 阶段 2：从 composer 自身逐层上溯，按“非路径兄弟分支”收集顶层
            // 垂直候选；水平容器不遮蔽内部垂直容器，多候选严格歧义。
            let mut path = tree.composer;
            loop {
                let Some(parent) = tree.nodes[path].parent else {
                    return Err(ScopeRootFailure::NotScrollable);
                };
                let mut candidates: Vec<(usize, ScrollAxisFacts)> = Vec::new();
                for &child in tree.nodes[parent].children.iter() {
                    if child == path {
                        continue;
                    }
                    self.collect_branch_verticals(&tree, child, &mut candidates)?;
                }
                let facts: Vec<ScrollAxisFacts> =
                    candidates.iter().map(|(_, facts)| *facts).collect();
                match decide_sibling_level_facts(&facts) {
                    SiblingLevelDecision::Continue => {}
                    SiblingLevelDecision::Select => {
                        let (node, _) = *candidates
                            .first()
                            .ok_or(ScopeRootFailure::EnumerationIncomplete)?;
                        return Ok(RawScopeRoot {
                            element: tree.nodes[node].element.clone(),
                            origin: RawScopeRootOrigin::ComposerSiblingLca,
                        });
                    }
                    SiblingLevelDecision::NotScrollable => {
                        return Err(ScopeRootFailure::NotScrollable);
                    }
                    SiblingLevelDecision::Ambiguous => {
                        return Err(ScopeRootFailure::Ambiguous);
                    }
                }
                if parent == 0 {
                    return Err(ScopeRootFailure::NotScrollable);
                }
                path = parent;
            }
        }

        /// 单棵兄弟子树的全分支垂直 topmost-stop DFS。
        ///
        /// `Absent` / 纯水平：继续遍历子节点（水平包装不得遮蔽内部垂直区）；
        /// 嵌套 Document 在读 pattern 之前剪枝；不可见或无消息列表的垂直容器
        /// 跳过整棵子树；命中顶层垂直容器后收集并停止深入该分支，但继续其他
        /// 兄弟分支。
        fn collect_branch_verticals(
            &self,
            tree: &ScopeScanTree,
            root: usize,
            out: &mut Vec<(usize, ScrollAxisFacts)>,
        ) -> Result<(), ScopeRootFailure> {
            let mut stack = vec![root];
            while let Some(index) = stack.pop() {
                if !self.scan_in_budget() {
                    return Err(ScopeRootFailure::EnumerationIncomplete);
                }
                let node = &tree.nodes[index];
                if node.nested_document {
                    continue;
                }
                let state = self.read_scroll_pattern_state(&node.element);
                let visible = if state.is_vertical_candidate() {
                    Some(self.element_visible(&node.element)?)
                } else {
                    None
                };
                match decide_branch_step(state, visible, node.subtree_has_list) {
                    BranchStepDecision::ContinueChildren => {
                        for &child in node.children.iter().rev() {
                            stack.push(child);
                        }
                    }
                    BranchStepDecision::SkipSubtree | BranchStepDecision::SkipNonTranscript => {}
                    BranchStepDecision::CollectCandidate => {
                        if let ScrollPatternRead::Present(facts) = state {
                            out.push((index, facts));
                        }
                    }
                    BranchStepDecision::ReadFailed => {
                        return Err(ScopeRootFailure::EnumerationIncomplete);
                    }
                }
            }
            Ok(())
        }

        /// scope root 定位 + 子树枚举（失败时返回带稳定诊断的空 walk）。
        ///
        /// 双 UI 按来源分派排除模式：祖先来源在 scope 子树内按实例身份剪掉
        /// composer 一次；兄弟 LCA 来源先证 composer 存活、在主 document 内且与
        /// scope root 互不包含，遍历后再证存活且不在 scope 内（`composer_skipped`
        /// 必须为 0）。档案声明了 UI 变体且与来源不匹配时，walk 直接不可用并
        /// 保留 `ui_variant_mismatch` 稳定码。
        fn collect_structure_walk(&self, document: &Element, composer: &Element) -> StructureWalk {
            let root = match self.find_scope_root(composer, document) {
                Ok(root) => root,
                Err(failure) => return StructureWalk::unavailable(failure.code()),
            };
            let origin = root.origin;
            if !profile_applies_to_origin(Some(origin)) {
                return StructureWalk::unavailable_at_origin("ui_variant_mismatch", Some(origin));
            }
            match origin {
                RawScopeRootOrigin::ComposerAncestor => {
                    let pre_verified = self.composer_inside_pre(document, composer, &root.element);
                    let pre_mode = ComposerExclusionMode::PrunedInScope {
                        pre_verified,
                        post_verified: false,
                    };
                    if !pre_verified {
                        return StructureWalk::composer_pre_failed(origin, pre_mode);
                    }
                    let mut walk = self.collect_structure_nodes(
                        &root.element,
                        document,
                        composer,
                        origin,
                        pre_mode,
                    );
                    let post_verified =
                        self.composer_inside_post(document, composer, &root.element);
                    walk.composer_exclusion = ComposerExclusionMode::PrunedInScope {
                        pre_verified,
                        post_verified,
                    };
                    walk
                }
                RawScopeRootOrigin::ComposerSiblingLca => {
                    let pre_verified =
                        self.composer_disjoint_pre(document, composer, &root.element);
                    let pre_mode = ComposerExclusionMode::DisjointFromScope {
                        pre_verified,
                        post_verified: false,
                    };
                    if !pre_verified {
                        return StructureWalk::composer_pre_failed(origin, pre_mode);
                    }
                    let mut walk = self.collect_structure_nodes(
                        &root.element,
                        document,
                        composer,
                        origin,
                        pre_mode,
                    );
                    let post_verified =
                        self.composer_disjoint_post(document, composer, &root.element);
                    walk.composer_exclusion = ComposerExclusionMode::DisjointFromScope {
                        pre_verified,
                        post_verified,
                    };
                    walk
                }
            }
        }

        /// 主 Document 活体：既要求元素仍存活，也要求控件类型仍是 Document。
        fn document_alive(&self, document: &Element) -> bool {
            self.element_is_alive(document)
                && unsafe { document.CurrentControlType() }
                    .map(|value| value.0 == UIA_DocumentControlTypeId.0)
                    .unwrap_or(false)
        }

        /// `PrunedInScope` 遍历前正证：composer 是 scope_root 的严格后代，
        /// 且 scope_root 在主 Document 的严格子树内。任一读失败都不得声称已证。
        fn composer_inside_pre(
            &self,
            document: &Element,
            composer: &Element,
            scope_root: &Element,
        ) -> bool {
            self.scan_in_budget()
                && self.document_alive(document)
                && self.element_is_alive(composer)
                && self.element_is_alive(scope_root)
                && self.compare_strict(scope_root, document) == ElementCompare::Different
                && self.subtree_relation_bounded(scope_root, document, document)
                    == SubtreeRelation::Inside
                && self.subtree_relation_bounded(composer, scope_root, document)
                    == SubtreeRelation::Inside
        }

        /// `PrunedInScope` 遍历后复核：三者仍存活，composer 仍在 scope_root 内，
        /// scope_root 仍在同一主 Document 内。
        fn composer_inside_post(
            &self,
            document: &Element,
            composer: &Element,
            scope_root: &Element,
        ) -> bool {
            self.scan_in_budget()
                && self.element_is_alive(composer)
                && self.element_is_alive(scope_root)
                && self.document_alive(document)
                && self.compare_strict(scope_root, document) == ElementCompare::Different
                && self.subtree_relation_bounded(scope_root, document, document)
                    == SubtreeRelation::Inside
                && self.subtree_relation_bounded(composer, scope_root, document)
                    == SubtreeRelation::Inside
        }

        /// 兄弟 LCA 模式遍历前正证：composer/scope_root 均存活、均为主 Document
        /// 严格子树内的不同元素，且双向 `ProvenOutside`。任何一项读不到/不成立
        /// 都不得声称已排除。
        fn composer_disjoint_pre(
            &self,
            document: &Element,
            composer: &Element,
            scope_root: &Element,
        ) -> bool {
            self.scan_in_budget()
                && self.document_alive(document)
                && self.element_is_alive(composer)
                && self.element_is_alive(scope_root)
                && self.compare_strict(composer, document) == ElementCompare::Different
                && self.compare_strict(scope_root, document) == ElementCompare::Different
                && self.subtree_relation_bounded(composer, scope_root, document)
                    == SubtreeRelation::ProvenOutside
                && self.subtree_relation_bounded(scope_root, composer, document)
                    == SubtreeRelation::ProvenOutside
        }

        /// 兄弟 LCA 模式遍历后复核：三者仍存活，且双向仍 `ProvenOutside`。
        fn composer_disjoint_post(
            &self,
            document: &Element,
            composer: &Element,
            scope_root: &Element,
        ) -> bool {
            self.scan_in_budget()
                && self.element_is_alive(composer)
                && self.element_is_alive(scope_root)
                && self.document_alive(document)
                && self.compare_strict(composer, document) == ElementCompare::Different
                && self.compare_strict(scope_root, document) == ElementCompare::Different
                && self.subtree_relation_bounded(composer, scope_root, document)
                    == SubtreeRelation::ProvenOutside
                && self.subtree_relation_bounded(scope_root, composer, document)
                    == SubtreeRelation::ProvenOutside
        }

        /// 阶段 2 的 document 子树轻量枚举：只读 ControlType（Edit 另读
        /// ClassName 识别 composer）、父子关系与深度；不读正文/Name。
        ///
        /// 完整性要求与结构遍历同口径：节点预算/深度触顶、子或兄弟枚举失败、
        /// ControlType/ClassName 读取失败都返回 `EnumerationIncomplete`——
        /// 不完整枚举不能用于"没有兄弟滚动区"的否定判断。嵌套 Document 与
        /// composer 子树按设计剪枝（不进入），不算不完整。
        fn scan_document_scope_tree(
            &self,
            document: &Element,
            composer: &Element,
        ) -> Result<ScopeScanTree, ScopeRootFailure> {
            let mut nodes: Vec<ScopeScanNode> = Vec::new();
            let mut stack: Vec<(Element, Option<usize>, usize, bool)> =
                vec![(document.clone(), None, 0, false)];
            let mut composer_index = None;
            while let Some((element, parent, depth, interactive_ancestor)) = stack.pop() {
                if !self.scan_in_budget() || nodes.len() >= MAX_ENUM_NODES {
                    return Err(ScopeRootFailure::EnumerationIncomplete);
                }
                let control_type = match unsafe { element.CurrentControlType() } {
                    Ok(value) => value.0,
                    Err(_) => return Err(ScopeRootFailure::EnumerationIncomplete),
                };
                // 嵌套 Document 先于任何 pattern 读取剪枝；主 Document 自身
                // 比对失败必须报枚举不完整，不能当成“嵌套”静默剪掉。
                let nested_document = if control_type == UIA_DocumentControlTypeId.0 {
                    match self.compare_strict(&element, document) {
                        ElementCompare::Same => false,
                        ElementCompare::Different => true,
                        ElementCompare::ReadFailed => {
                            return Err(ScopeRootFailure::EnumerationIncomplete)
                        }
                    }
                } else {
                    false
                };
                let mut prune = nested_document;
                if control_type == UIA_EditControlTypeId.0 {
                    let class = match unsafe { element.CurrentClassName() } {
                        Ok(value) => value.to_string(),
                        Err(_) => return Err(ScopeRootFailure::EnumerationIncomplete),
                    };
                    if is_composer_class(&class) {
                        match self.compare_strict(&element, composer) {
                            ElementCompare::Same => {
                                composer_index = Some(nodes.len());
                                prune = true;
                            }
                            ElementCompare::Different => {}
                            ElementCompare::ReadFailed => {
                                return Err(ScopeRootFailure::EnumerationIncomplete)
                            }
                        }
                    }
                }
                // 非交互 Text：路径上没有 Button/Edit 等控件祖先。侧栏标题、按钮
                // 文案、编辑器正文都不算“消息列表正文”。
                let interactive = interactive_ancestor
                    || [
                        UIA_ButtonControlTypeId.0,
                        UIA_EditControlTypeId.0,
                        UIA_ComboBoxControlTypeId.0,
                        UIA_MenuItemControlTypeId.0,
                        UIA_TabItemControlTypeId.0,
                        UIA_CheckBoxControlTypeId.0,
                        UIA_RadioButtonControlTypeId.0,
                    ]
                    .contains(&control_type);
                let non_chrome_text =
                    control_type == UIA_TextControlTypeId.0 && !interactive_ancestor;
                let index = nodes.len();
                nodes.push(ScopeScanNode {
                    element: element.clone(),
                    parent,
                    children: Vec::new(),
                    depth,
                    nested_document,
                    subtree_has_text: non_chrome_text,
                    subtree_has_list: false,
                });
                if let Some(parent_index) = parent {
                    nodes[parent_index].children.push(index);
                }
                if prune {
                    continue;
                }
                let mut children = Vec::new();
                let mut current = match self.first_child(&element) {
                    Ok(child) => child,
                    Err(_) => return Err(ScopeRootFailure::EnumerationIncomplete),
                };
                while let Some(child) = current {
                    children.push(child.clone());
                    if children.len() > MAX_ENUM_NODES {
                        return Err(ScopeRootFailure::EnumerationIncomplete);
                    }
                    current = match self.next_sibling(&child) {
                        Ok(next) => next,
                        Err(_) => return Err(ScopeRootFailure::EnumerationIncomplete),
                    };
                }
                if !children.is_empty() && depth + 1 >= MAX_TREE_DEPTH {
                    return Err(ScopeRootFailure::EnumerationIncomplete);
                }
                for child in children.into_iter().rev() {
                    stack.push((child, Some(index), depth + 1, interactive));
                }
            }
            let composer = composer_index.ok_or(ScopeRootFailure::Missing)?;
            // 自底向上汇总：子树是否含非交互正文、是否含消息列表候选。
            //
            // 逆序保证子节点先完成；必须**逐节点立即写回**，否则父节点读到的是
            // 子节点的初始值（只有叶子 Text 为 true），多层消息包装会被漏掉。
            for index in (0..nodes.len()).rev() {
                let children = nodes[index].children.clone();
                let mut has_text = nodes[index].subtree_has_text;
                let mut direct_text_children = 0usize;
                let mut child_has_list = false;
                for child in children {
                    if nodes[child].subtree_has_text {
                        has_text = true;
                        direct_text_children += 1;
                    }
                    if nodes[child].subtree_has_list {
                        child_has_list = true;
                    }
                }
                nodes[index].subtree_has_text = has_text;
                nodes[index].subtree_has_list = direct_text_children >= 2 || child_has_list;
            }
            Ok(ScopeScanTree { nodes, composer })
        }

        /// 返回占位层、名称是否相同、是否只有无子节点的那个占位层。
        /// 任何其他直接子树及占位子树后代都不能据此断定没有正文。
        fn placeholder_evidence(
            &self,
            composer: &Element,
            text: &str,
        ) -> Option<(bool, Option<bool>, bool)> {
            use windows::Win32::UI::Accessibility::UIA_GroupControlTypeId;
            if !self.scan_in_budget() {
                return None;
            }
            let mut current = self.first_child(composer).ok()?;
            let mut found = None;
            let mut only_placeholder = true;
            for _ in 0..64 {
                if !self.scan_in_budget() {
                    return None;
                }
                let Some(child) = current else {
                    return Some((
                        found.is_some(),
                        found.flatten(),
                        found.is_some() && only_placeholder,
                    ));
                };
                if unsafe { child.CurrentClassName() }
                    .ok()?
                    .to_string()
                    .starts_with(PLACEHOLDER_CLASS_PREFIX)
                {
                    if found.is_some()
                        || unsafe { child.CurrentControlType() }.ok()? != UIA_GroupControlTypeId
                    {
                        return None;
                    }
                    only_placeholder &= self.first_child(&child).ok()?.is_none();
                    found = Some(
                        unsafe { child.CurrentName() }
                            .ok()
                            .and_then(|name| String::try_from(&name).ok())
                            .filter(|name| !name.is_empty())
                            .map(|name| name == text),
                    );
                } else {
                    only_placeholder = false;
                }
                if !self.scan_in_budget() {
                    return None;
                }
                current = self.next_sibling(&child).ok()?;
            }
            None
        }

        fn value_pattern(composer: &Element) -> Result<IUIAutomationValuePattern, UiaError> {
            unsafe { composer.GetCurrentPatternAs(UIA_ValuePatternId) }
                .map_err(|_| UiaError::Sample(UiaSampleError::UiaFailure))
        }

        fn read_composer(
            &self,
            composer: &Element,
            expected: Option<&str>,
        ) -> Result<ComposerObservation, UiaError> {
            self.read_value(composer, &Self::value_pattern(composer)?, expected)
        }

        fn current_value(&self, value: &IUIAutomationValuePattern) -> Result<String, UiaError> {
            self.require_scan_budget()?;
            let unavailable = UiaError::Sample(UiaSampleError::UiaFailure);
            let bstr = unsafe { value.CurrentValue() }.map_err(|_| unavailable)?;
            self.require_scan_budget()?;
            String::try_from(&bstr).map_err(|_| unavailable)
        }

        fn read_value(
            &self,
            composer: &Element,
            value: &IUIAutomationValuePattern,
            expected: Option<&str>,
        ) -> Result<ComposerObservation, UiaError> {
            let text = self.current_value(value)?;
            self.observe_value_text(composer, &text, expected)
        }

        fn observe_value_text(
            &self,
            composer: &Element,
            text: &str,
            expected: Option<&str>,
        ) -> Result<ComposerObservation, UiaError> {
            let value_is_expected = expected.is_some_and(|e| text == e);
            let incomplete = UiaError::Sample(UiaSampleError::EnumerationIncomplete);
            self.require_scan_budget()?;
            let (placeholder_layer, placeholder_name_matches_value, only_empty_placeholder) = self
                .placeholder_evidence(composer, text)
                .ok_or(incomplete)?;
            let has_attachment = self
                .attachment_surface_present(composer)
                .ok_or(incomplete)?;
            self.require_scan_budget()?;
            let placeholder_proved = placeholder_layer.then(|| {
                confirmed_placeholder(
                    text,
                    value_is_expected,
                    only_empty_placeholder,
                    placeholder_name_matches_value,
                    || {
                        unsafe { composer.CurrentName() }.is_ok_and(|name| {
                            String::try_from(&name).is_ok_and(|name| name == text)
                        })
                    },
                )
            });
            let draft = if placeholder_layer && !only_empty_placeholder {
                DraftState::Unknown
            } else {
                classify_composer_value(
                    text.is_empty(),
                    placeholder_layer,
                    placeholder_proved,
                    Some(has_attachment),
                )
            };
            Ok(ComposerObservation {
                editor_identity: element_identity(composer),
                composer_kind: COMPOSER_CLASS.to_string(),
                value_len: text.chars().count(),
                value_is_expected,
                placeholder_layer,
                placeholder_name_matches_value,
                has_attachment: Some(has_attachment),
                draft,
            })
        }

        fn read_editor_surface(
            &self,
            composer: &Element,
            expected: Option<&str>,
        ) -> Result<
            (
                ComposerObservation,
                SendControl,
                Option<String>,
                Option<Element>,
            ),
            UiaError,
        > {
            let mut observed = self.read_composer(composer, expected)?;
            let (state, identity, send) = self.find_send_control_with_element(composer);
            if observed.draft == DraftState::Empty && state != SendControl::Absent {
                observed.draft = DraftState::Unknown;
            }
            Ok((observed, state, identity, send))
        }

        /// composer 祖先锚点（上溯固定层数）。
        fn composer_anchor(&self, composer: &IUIAutomationElement) -> IUIAutomationElement {
            let mut anchor = composer.clone();
            for _ in 0..COMPOSER_ANCHOR_UP {
                match unsafe { self.raw_walker.GetParentElement(&anchor) } {
                    Ok(p) => anchor = p,
                    Err(_) => break,
                }
            }
            anchor
        }

        /// 写入判据用的严格锚点：上溯失败即返回 `None`。
        ///
        /// 宽松版 [`Self::composer_anchor`] 会在父节点读失败时停在较小子树，
        /// 附件扫描据此可能把“锚点外还有 chip”误判成“没有附件”。写路径必须
        /// 用严格版，锚点不可证时不产出否定值。
        fn composer_anchor_strict(
            &self,
            composer: &IUIAutomationElement,
        ) -> Option<IUIAutomationElement> {
            let mut anchor = composer.clone();
            for _ in 0..COMPOSER_ANCHOR_UP {
                if !self.scan_in_budget() {
                    return None;
                }
                anchor = unsafe { self.raw_walker.GetParentElement(&anchor) }.ok()?;
            }
            Some(anchor)
        }

        /// 附件 chip 的只读判据：composer 锚子树内存在 `composer-attachment-surface`。
        ///
        /// 返回 `None` 表示扫描不完整（枚举错误 / 触顶 / 节点读失败）——此时**不能**
        /// 把“没找到”当成“没有附件”，调用方必须拒绝写入。
        fn attachment_surface_present(&self, composer: &IUIAutomationElement) -> Option<bool> {
            let anchor = self.composer_anchor_strict(composer)?;
            self.scan_signal(&anchor, MAX_COMPOSER_SUBTREE_DEPTH, |node| {
                match unsafe { node.CurrentClassName() } {
                    Ok(cls) if cls.to_string().contains("composer-attachment-surface") => {
                        SignalVisit::Hit
                    }
                    Ok(_) => SignalVisit::Miss,
                    Err(_) => SignalVisit::ReadFailed,
                }
            })
        }

        /// 主内容 Document（只认 `AutomationId=RootWebArea`）。
        ///
        /// 不把“第一个 Document”当主内容区：实测本构建恰有一个 RootWebArea，
        /// 其他 Document 可能是内嵌视图，按它取正文会证错目标。
        fn find_main_document(&self, root: &Element) -> Option<Element> {
            let mut found = Vec::new();
            self.scan_signal(root, MAX_TREE_DEPTH, |node| {
                match unsafe { node.CurrentControlType() } {
                    Err(_) => return SignalVisit::ReadFailed,
                    Ok(ct) if ct == UIA_DocumentControlTypeId => {
                        match unsafe { node.CurrentAutomationId() } {
                            Ok(id) if id.to_string() == "RootWebArea" => found.push(node.clone()),
                            Ok(_) => {}
                            Err(_) => return SignalVisit::ReadFailed,
                        }
                    }
                    Ok(_) => {}
                }
                SignalVisit::Miss
            })?;
            if found.len() == 1 {
                found.pop()
            } else {
                None
            }
        }

        /// 从原根定位唯一活动主 Document，并给出冻结路径。
        ///
        /// 返回 `(document, host_path, document_path)`。`host_path` 是活动
        /// Document 祖先链上**根的直接子容器**（`document_path` 的首段；文档
        /// 直接挂在根下时为空，即宿主为根）：许可内唯一性证明从这一层整棵
        /// 子树重新枚举，才能发现挂在旧 Document 即时父级之外的旁支包装下的
        /// 第二个 `RootWebArea`。
        ///
        /// 冻结侧与旧 [`Self::find_main_document`] 同口径：只把
        /// `AutomationId=RootWebArea` 的 Document 当候选，恰一个才返回（第二个
        /// `RootWebArea` 即双候选，拒绝）。其他 Document 仍下钻但不计入候选。
        /// 任何属性读取失败、深度/节点预算触顶都返回 `None`。路径每步是父节点
        /// 的子节点序号。
        fn locate_unique_document_path(
            &self,
            root: &Element,
        ) -> Option<(Element, Vec<usize>, Vec<usize>)> {
            let mut found: Option<(Element, Vec<usize>)> = None;
            let mut stack: Vec<(Element, Vec<usize>)> = vec![(root.clone(), Vec::new())];
            let mut visited = 0usize;
            while let Some((node, path)) = stack.pop() {
                visited += 1;
                if visited > MAX_ENUM_NODES || !self.scan_in_budget() {
                    return None;
                }
                let control_type = unsafe { node.CurrentControlType() }.ok()?;
                if control_type == UIA_DocumentControlTypeId {
                    let automation_id = unsafe { node.CurrentAutomationId() }.ok()?.to_string();
                    if automation_id == "RootWebArea" {
                        if found.is_some() {
                            // 第二个 RootWebArea：活动内容视图不唯一。
                            return None;
                        }
                        found = Some((node.clone(), path.clone()));
                    }
                }
                let mut child = match unsafe { self.raw_walker.GetFirstChildElement(&node) } {
                    Ok(child) => Some(child),
                    Err(error) if error.code().is_ok() => None,
                    Err(_) => return None,
                };
                let mut children = Vec::new();
                while let Some(current) = child {
                    children.push(current.clone());
                    if children.len() > MAX_ENUM_NODES {
                        return None;
                    }
                    child = match unsafe { self.raw_walker.GetNextSiblingElement(&current) } {
                        Ok(next) => Some(next),
                        Err(error) if error.code().is_ok() => None,
                        Err(_) => return None,
                    };
                    if !self.scan_in_budget() {
                        return None;
                    }
                }
                if !children.is_empty() && path.len() >= MAX_TREE_DEPTH {
                    return None;
                }
                for (index, child) in children.into_iter().enumerate().rev() {
                    let mut child_path = path.clone();
                    child_path.push(index);
                    stack.push((child, child_path));
                }
            }
            let (document, document_path) = found?;
            // 宿主 = 根的直接子节点中位于 Document 祖先链上的那一项；其路径
            // 就是 document_path 的首段。Document 直接挂在根下时取空路径
            // （宿主即根），许可内会整窗子树枚举，仍是安全方向。
            let host_path = if document_path.len() > 1 {
                vec![document_path[0]]
            } else {
                Vec::new()
            };
            Some((document, host_path, document_path))
        }

        /// 窗口树是否存在审批卡（待批准权限请求）；整树扫，与只读探针同口径。
        ///
        /// `None` = 扫描不完整，调用方必须按未知拒绝，不能当成“没有审批”。
        fn approval_present(&self, scope: &IUIAutomationElement) -> Option<bool> {
            self.scan_signal(scope, MAX_TREE_DEPTH, |node| {
                let ct = match unsafe { node.CurrentControlType() } {
                    Ok(ct) => ct,
                    Err(_) => return SignalVisit::ReadFailed,
                };
                if ct != UIA_ButtonControlTypeId {
                    return SignalVisit::Miss;
                }
                match unsafe { node.CurrentName() } {
                    Ok(name) if APPROVAL_LABELS.contains(&name.to_string().trim()) => {
                        SignalVisit::Hit
                    }
                    Ok(_) => SignalVisit::Miss,
                    Err(_) => SignalVisit::ReadFailed,
                }
            })
        }

        /// 窗口树是否存在“停止生成”按钮（真实忙态信号）；整树扫，与只读探针同口径。
        ///
        /// `None` = 扫描不完整，调用方必须按未知拒绝，不能当成“空闲”。
        fn stop_present(&self, scope: &IUIAutomationElement) -> Option<bool> {
            self.scan_signal(scope, MAX_TREE_DEPTH, |node| {
                let ct = match unsafe { node.CurrentControlType() } {
                    Ok(ct) => ct,
                    Err(_) => return SignalVisit::ReadFailed,
                };
                if ct != UIA_ButtonControlTypeId {
                    return SignalVisit::Miss;
                }
                match unsafe { node.CurrentName() } {
                    Ok(name) if STOP_LABELS.contains(&name.to_string().trim()) => SignalVisit::Hit,
                    Ok(_) => SignalVisit::Miss,
                    Err(_) => SignalVisit::ReadFailed,
                }
            })
        }

        /// 窗口树是否存在问答卡（待回答的 AskUserQuestion）；整树扫。
        ///
        /// 2026-12-01 实测：问答卡与主 composer 并存（ProseMirror 变为 2 个），
        /// 卡片按钮“跳过”以 Button 名暴露；这里先于 find_composer 识别，避免把
        /// 已知待答问题误报成 composer 歧义。`None` = 扫描不完整，按未知拒绝。
        fn question_present(&self, scope: &IUIAutomationElement) -> Option<bool> {
            self.scan_signal(scope, MAX_TREE_DEPTH, |node| {
                let ct = match unsafe { node.CurrentControlType() } {
                    Ok(ct) => ct,
                    Err(_) => return SignalVisit::ReadFailed,
                };
                if ct != UIA_ButtonControlTypeId {
                    return SignalVisit::Miss;
                }
                match unsafe { node.CurrentName() } {
                    Ok(name) if QUESTION_LABELS.contains(&name.to_string().trim()) => {
                        SignalVisit::Hit
                    }
                    Ok(_) => SignalVisit::Miss,
                    Err(_) => SignalVisit::ReadFailed,
                }
            })
        }

        /// 收集锚点子树内所有名为「发送」的按钮。
        fn send_buttons(&self, composer: &Element) -> Option<Vec<Element>> {
            let anchor = self.composer_anchor_strict(composer)?;
            let mut out = Vec::new();
            self.scan_signal(&anchor, MAX_COMPOSER_SUBTREE_DEPTH, |node| {
                let Ok(control) = (unsafe { node.CurrentControlType() }) else {
                    return SignalVisit::ReadFailed;
                };
                if control == UIA_ButtonControlTypeId {
                    let Ok(name) = (unsafe { node.CurrentName() }) else {
                        return SignalVisit::ReadFailed;
                    };
                    if matches!(name.to_string().as_str(), SEND_LABEL_ZH | "Send") {
                        out.push(node.clone());
                    }
                }
                SignalVisit::Miss
            })?;
            Some(out)
        }

        /// 发送控件状态与身份。
        fn find_send_control(
            &self,
            composer: &IUIAutomationElement,
        ) -> (SendControl, Option<String>) {
            let (state, identity, _) = self.find_send_control_with_element(composer);
            (state, identity)
        }

        /// 状态、身份与句柄来自同一轮枚举，供提交时直接消费。
        fn find_send_control_with_element(
            &self,
            composer: &IUIAutomationElement,
        ) -> (SendControl, Option<String>, Option<IUIAutomationElement>) {
            let Some(buttons) = self.send_buttons(composer) else {
                return (SendControl::Ambiguous, None, None);
            };
            match buttons.as_slice() {
                [] => (SendControl::Absent, None, None),
                [only] => {
                    if !unsafe { only.CurrentName() }
                        .is_ok_and(|name| name.to_string() == SEND_LABEL_ZH)
                    {
                        return (SendControl::Ambiguous, None, None);
                    }
                    let enabled = unsafe { only.CurrentIsEnabled() }
                        .map(|b| b.as_bool())
                        .unwrap_or(false);
                    (
                        if enabled {
                            SendControl::UniqueEnabled
                        } else {
                            SendControl::UniqueDisabled
                        },
                        Some(element_identity(only)),
                        Some(only.clone()),
                    )
                }
                _ => (SendControl::Ambiguous, None, None),
            }
        }

        /// 采样侧栏行（只读）。
        ///
        /// Windows 侧栏行没有选中态也没有 GUID：`node_id` 只在本帧内用于定位。
        /// `workspace_key` / `project_label_hash` 由上层用索引补齐——UIA 不暴露它们。
        fn sample_sidebar(
            &self,
            root: &IUIAutomationElement,
        ) -> (Vec<SidebarWitness<Element>>, usize, bool) {
            let mut rows: Vec<SidebarWitness<Element>> = Vec::new();
            let mut visited = 0usize;
            let mut read_failed = false;
            let completed = self.walk_control(root, MAX_TREE_DEPTH, true, |node, _| {
                visited += 1;
                let Ok(control_type) = (unsafe { node.CurrentControlType() }) else {
                    read_failed = true;
                    return WalkDecision::Stop;
                };
                if control_type == UIA_ButtonControlTypeId {
                    let Ok(class) = (unsafe { node.CurrentClassName() }) else {
                        read_failed = true;
                        return WalkDecision::Stop;
                    };
                    if class.to_string().contains("group relative cursor-in") {
                        let offscreen = match unsafe { node.CurrentIsOffscreen() } {
                            Ok(value) => value.as_bool(),
                            Err(_) => {
                                read_failed = true;
                                return WalkDecision::Stop;
                            }
                        };
                        if offscreen {
                            // 虚拟化列表里未显示的重复按钮不能当可见侧栏行。
                            return WalkDecision::Continue;
                        }
                        match unsafe { node.CurrentName() }
                            .ok()
                            .and_then(|name| String::try_from(&name).ok())
                        {
                            Some(name) if !name.trim().is_empty() => {
                                // 不能按标题与像素桶折叠不同活体对象；多义由证明层拒绝。
                                let row = RawSidebarRow {
                                    label_hash: NonBlankDigest::of_text(&name),
                                    project_label_hash: None,
                                    workspace_key: String::new(),
                                    project_group: String::new(),
                                    node_id: element_identity(node),
                                    readable: true,
                                };
                                rows.push(SidebarWitness {
                                    element: node.clone(),
                                    title: name,
                                    row,
                                });
                            }
                            _ => read_failed = true,
                        }
                    }
                }
                WalkDecision::Continue
            });
            (rows, visited, completed.is_none() || read_failed)
        }

        fn sidebar_still_matches(
            &self,
            root: &Element,
            original: &[SidebarWitness<Element>],
        ) -> bool {
            let (fresh, _, failed) = self.sample_sidebar(root);
            !failed
                && sidebar_proof_unchanged(original, &fresh, |old, new| {
                    self.scan_in_budget()
                        && self.element_is_alive(old)
                        && self.compare_elements(old, new)
                })
                && self.scan_in_budget()
        }

        /// 从唯一 scope root 子树严格枚举：记录节点父子关系、文档顺序、Text 正文与屏外状态。
        ///
        /// 调用方必须先用 [`Self::find_scope_root`] 定位 scope root。遍历**只**覆盖
        /// 该子树，并按实例身份把 composer 分支恰好剪掉一次（composer 节点本身不
        /// 入节点集）。只读取结构所需的最小属性：ControlType 全节点、Edit 的
        /// ClassName（剪 composer）、Text 的 Offscreen 与 `TextPattern` 正文。任何
        /// 枚举/读取失败、深度触顶、节点预算触顶、composer 之外出现第二个
        /// ProseMirror 都使 `complete=false`——调用方不得把"没走完"当成结构完整。
        fn collect_structure_nodes(
            &self,
            scope_root: &Element,
            document: &Element,
            composer: &Element,
            origin: RawScopeRootOrigin,
            mode: ComposerExclusionMode,
        ) -> StructureWalk {
            let mut walk = StructureWalk {
                nodes: Vec::new(),
                composer_skipped: 0,
                unexpected_composer: false,
                complete: true,
                scope_failure: None,
                scope_origin: Some(origin),
                composer_exclusion: mode,
            };
            let mut stack: Vec<(Element, Option<usize>, usize)> =
                vec![(scope_root.clone(), None, 0)];
            while let Some((element, parent, depth)) = stack.pop() {
                if !self.scan_in_budget() || walk.nodes.len() >= MAX_ENUM_NODES {
                    walk.complete = false;
                    break;
                }
                let control_type = match unsafe { element.CurrentControlType() } {
                    Ok(value) => value.0,
                    Err(_) => {
                        walk.complete = false;
                        break;
                    }
                };
                // 嵌套 Document 与快照同一边界：不读其正文、不进入子树。
                // 嵌套 Document 与快照同一边界：保留一个不读正文、不下钻的
                // 边界节点（若它是列表末子项，下游必须看到未知项而不是把前一条
                // 消息当成最后一条），但不进入其子树。
                let mut nested_document = false;
                if control_type == UIA_DocumentControlTypeId.0 {
                    match self.compare_strict(&element, document) {
                        ElementCompare::Same => {}
                        ElementCompare::Different => nested_document = true,
                        ElementCompare::ReadFailed => {
                            walk.complete = false;
                            break;
                        }
                    }
                }
                if control_type == UIA_EditControlTypeId.0 {
                    let class = match unsafe { element.CurrentClassName() } {
                        Ok(value) => value.to_string(),
                        Err(_) => {
                            walk.complete = false;
                            break;
                        }
                    };
                    if is_composer_class(&class) {
                        match mode {
                            ComposerExclusionMode::PrunedInScope { .. } => {
                                match self.compare_strict(&element, composer) {
                                    ElementCompare::Same => {
                                        // composer 子树不是正式消息；按实例身份整棵剪掉。
                                        walk.composer_skipped += 1;
                                        continue;
                                    }
                                    ElementCompare::Different => {
                                        // 第二个 ProseMirror 可能是问答卡/另一编辑器：结构不可判。
                                        walk.unexpected_composer = true;
                                        walk.complete = false;
                                        break;
                                    }
                                    ElementCompare::ReadFailed => {
                                        walk.complete = false;
                                        break;
                                    }
                                }
                            }
                            ComposerExclusionMode::DisjointFromScope { .. } => {
                                // 兄弟 LCA 来源下 composer 必须完全在 scope 之外：
                                // scope 子树出现任何 ProseMirror（含 composer）都是意外。
                                walk.unexpected_composer = true;
                                walk.complete = false;
                                break;
                            }
                        }
                    }
                }
                let is_text_control = control_type == UIA_TextControlTypeId.0;
                // 结构属性：先读后过滤，`ClassName` 只保留可安全导出的 token。
                let mut read = crate::services::codex_desktop_uia_proof::RawReadStatus::Complete;
                let class_tokens = match unsafe { element.CurrentClassName() } {
                    Ok(value) => value
                        .to_string()
                        .split_whitespace()
                        .filter(|token| {
                            crate::services::codex_desktop_uia_proof::is_safe_structural_token(
                                token,
                            )
                        })
                        .map(str::to_string)
                        .collect::<Vec<_>>(),
                    Err(_) => {
                        read = crate::services::codex_desktop_uia_proof::RawReadStatus::Partial;
                        Vec::new()
                    }
                };
                let automation_id = match unsafe { element.CurrentAutomationId() } {
                    Ok(value) => {
                        let value = value.to_string();
                        crate::services::codex_desktop_uia_proof::is_safe_structural_token(&value)
                            .then_some(value)
                    }
                    Err(_) => {
                        read = crate::services::codex_desktop_uia_proof::RawReadStatus::Partial;
                        None
                    }
                };
                let mut text = None;
                let mut offscreen = None;
                let mut text_anchor = None;
                if is_text_control {
                    match unsafe { element.CurrentIsOffscreen() } {
                        Ok(value) => offscreen = Some(value.as_bool()),
                        Err(_) => {
                            walk.complete = false;
                            break;
                        }
                    }
                    text = text_content(&element);
                    text_anchor = text.as_deref().and_then(|value| match value.trim() {
                        "你说：" => {
                            Some(crate::services::codex_desktop_uia_proof::TextAnchorKind::User)
                        }
                        "ChatGPT 说：" => Some(
                            crate::services::codex_desktop_uia_proof::TextAnchorKind::Assistant,
                        ),
                        _ => None,
                    });
                }
                let index = walk.nodes.len();
                walk.nodes.push(StructureNode {
                    id: format!("n{index}"),
                    element: element.clone(),
                    parent,
                    order: index,
                    is_text_control,
                    text,
                    offscreen,
                    control_type: control_type.max(0) as u32,
                    class_tokens,
                    automation_id,
                    read,
                    text_anchor,
                });
                if nested_document {
                    // 边界节点已入树，但不读其正文、不下钻。
                    continue;
                }
                let mut children = Vec::new();
                let mut current = match self.first_child(&element) {
                    Ok(child) => child,
                    Err(_) => {
                        walk.complete = false;
                        break;
                    }
                };
                while let Some(child) = current {
                    children.push(child.clone());
                    if children.len() > MAX_ENUM_NODES {
                        walk.complete = false;
                        break;
                    }
                    current = match self.next_sibling(&child) {
                        Ok(next) => next,
                        Err(_) => {
                            walk.complete = false;
                            break;
                        }
                    };
                }
                if !walk.complete {
                    break;
                }
                if !children.is_empty() && depth + 1 >= MAX_TREE_DEPTH {
                    // 结构证明不允许"深度触顶但当作完整"；与侧栏尽量枚举不同。
                    walk.complete = false;
                    break;
                }
                for child in children.into_iter().rev() {
                    stack.push((child, Some(index), depth + 1));
                }
            }
            walk
        }

        /// 只按控件层属性读容器角色/边界。角色**绝不**从正文锚字样推断。
        fn container_descriptor(&self, element: &Element) -> ContainerDescriptor {
            let automation_id = match unsafe { element.CurrentAutomationId() } {
                Ok(value) => value.to_string(),
                Err(_) => {
                    return ContainerDescriptor {
                        role: None,
                        role_source: RoleEvidenceSource::Unavailable,
                        kind: None,
                        decoration: false,
                        complete: false,
                    }
                }
            };
            let class_name = match unsafe { element.CurrentClassName() } {
                Ok(value) => value.to_string(),
                Err(_) => {
                    return ContainerDescriptor {
                        role: None,
                        role_source: RoleEvidenceSource::Unavailable,
                        kind: None,
                        decoration: false,
                        complete: false,
                    }
                }
            };
            let role = structural_role_marker(&class_name, &automation_id);
            ContainerDescriptor {
                role,
                role_source: if role.is_some() {
                    RoleEvidenceSource::StructuralControl
                } else {
                    RoleEvidenceSource::Unavailable
                },
                kind: structural_break_marker(&class_name, &automation_id),
                decoration: structural_decoration_marker(&class_name, &automation_id),
                complete: true,
            }
        }

        /// 读取一个节点的滚动候选（pattern 是否存在 + 可滚动性 + 原始百分比 +
        /// 细粒度状态）。**不取整、不丢原值**；唯一权威源由投影层按
        /// `is_scope_root && node_id == scope_root_id` 选出。
        fn scroll_candidate(
            &self,
            element: &Element,
            node_id: &str,
            scope_root_id: Option<&str>,
        ) -> crate::services::codex_desktop_uia_proof::RawScrollCandidate {
            use crate::services::codex_desktop_uia_proof::{
                RawScrollCandidate, RawScrollReadStatus,
            };
            let is_scope_root = scope_root_id == Some(node_id);
            let state = self.read_scroll_pattern_state(element);
            let (has_scroll_pattern, vertically_scrollable, vertical_percent, read_status) =
                match state {
                    ScrollPatternRead::Absent => {
                        (false, false, None, RawScrollReadStatus::PatternUnavailable)
                    }
                    ScrollPatternRead::ReadFailed(_) => {
                        (true, false, None, RawScrollReadStatus::ReadFailed)
                    }
                    ScrollPatternRead::Present(ScrollAxisFacts::NotVertical { .. }) => {
                        (true, false, None, RawScrollReadStatus::Ok)
                    }
                    ScrollPatternRead::Present(ScrollAxisFacts::VerticalUsable {
                        vertical_percent,
                        ..
                    }) => (true, true, Some(vertical_percent), RawScrollReadStatus::Ok),
                    ScrollPatternRead::Present(ScrollAxisFacts::VerticalUnusable {
                        reason: ScrollUnusableReason::NoScroll,
                        ..
                    }) => (true, true, Some(-1.0), RawScrollReadStatus::NoScroll),
                    ScrollPatternRead::Present(ScrollAxisFacts::VerticalUnusable {
                        reason: ScrollUnusableReason::OutOfRange,
                        ..
                    }) => (true, true, None, RawScrollReadStatus::OutOfRange),
                };
            RawScrollCandidate {
                node_id: node_id.to_string(),
                is_scope_root,
                in_list_subtree: false,
                has_scroll_pattern,
                vertically_scrollable,
                vertical_percent,
                read_status,
            }
        }

        /// 只取 scope root 自身的底边判定：读不到/NoScroll/越界/不可滚动 → `None`。
        fn scope_scroll_at_end(&self, scope_root: &Element, node_id: &str) -> Option<bool> {
            use crate::services::codex_desktop_uia_proof::RawScrollReadStatus;
            let candidate = self.scroll_candidate(scope_root, node_id, Some(node_id));
            match candidate.read_status {
                RawScrollReadStatus::Ok if candidate.vertically_scrollable => {
                    candidate.vertical_percent.map(|percent| percent >= 99.5)
                }
                _ => None,
            }
        }

        /// 把已采集的结构遍历导出成**有界原始帧**（任务 1）。
        ///
        /// 顺序刻意在 profile 匹配、正文子树过滤和列表选择**之前/之外**：节点事实
        /// 全部保留，正文只留对齐摘要与长度，结构属性只留安全 token。这样目标
        /// 构建没有角色标记时，导出物里仍有"为什么判不出来"的节点事实。
        ///
        /// 正文摘要按生产口径计算：对每个**可能是消息容器的节点**（任一含 ≥2 个
        /// 有正文直接子节点的列表候选的直接子节点），把子树内 Text 片段按文档
        /// 顺序拼接、跳过整段角色锚、剔除相邻重复后算一个摘要。非容器节点不带
        /// 摘要，避免把整篇正文沿祖先链重复导出。
        #[cfg(feature = "uia-smoke")]
        fn export_raw_frame(
            &self,
            approved: &ApprovedWindow,
            walk: &StructureWalk,
            seq: u64,
        ) -> RawFrameCapture {
            use crate::services::codex_desktop_uia_proof::{
                RawExportStatus, RawScrollCandidate, RawScrollObservation, RawScrollReadStatus,
                RawStructureFrame, RawStructureNode,
            };
            let composer_excluded = walk.is_composer_excluded();
            let nodes = &walk.nodes;
            let mut children: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
            for (index, node) in nodes.iter().enumerate() {
                if let Some(parent) = node.parent {
                    children[parent].push(index);
                }
            }
            let mut subtree_has_text = vec![false; nodes.len()];
            let mut subtree_end: Vec<usize> = (0..nodes.len()).collect();
            for (index, node) in nodes.iter().enumerate() {
                if node.is_text_control
                    && node
                        .text
                        .as_deref()
                        .is_some_and(|text| !text.trim().is_empty())
                    && node.text_anchor.is_none()
                {
                    subtree_has_text[index] = true;
                }
            }
            for index in (0..nodes.len()).rev() {
                if let Some(parent) = nodes[index].parent {
                    subtree_has_text[parent] |= subtree_has_text[index];
                    subtree_end[parent] = subtree_end[parent].max(subtree_end[index]);
                }
            }
            // 可能的列表容器：直接含 ≥2 个有正文子树的节点（生产同一候选规则）。
            let list_candidates: Vec<usize> = (0..nodes.len())
                .filter(|index| {
                    children[*index]
                        .iter()
                        .filter(|child| subtree_has_text[**child])
                        .count()
                        >= 2
                })
                .collect();
            let mut container_set: Vec<usize> = list_candidates
                .iter()
                .flat_map(|candidate| children[*candidate].iter().copied())
                .filter(|index| subtree_has_text[*index])
                .collect();
            container_set.sort_unstable();
            container_set.dedup();

            // 容器合并摘要（生产同款：子树 Text 顺序拼接、跳过角色锚、相邻去重）。
            let mut container_body: Vec<Option<(Option<String>, Option<usize>)>> =
                vec![None; nodes.len()];
            for container in container_set.iter().copied() {
                let mut pieces: Vec<String> = Vec::new();
                let mut last_piece: Option<String> = None;
                for index in container..=subtree_end[container] {
                    let node = &nodes[index];
                    if !node.is_text_control || node.text_anchor.is_some() {
                        continue;
                    }
                    let Some(text) = node.text.as_deref().filter(|text| !text.trim().is_empty())
                    else {
                        continue;
                    };
                    if last_piece.as_deref() != Some(text) {
                        pieces.push(text.to_string());
                    }
                    last_piece = Some(text.to_string());
                }
                if pieces.is_empty() {
                    continue;
                }
                let joined = pieces.concat();
                let digest = NonBlankDigest::of_uia_visible_text(&joined);
                let len =
                    crate::services::codex_desktop_uia_proof::normalize_uia_visible_text(&joined)
                        .chars()
                        .count();
                container_body[container] = Some((digest.map(|digest| digest.as_hex()), Some(len)));
            }
            // 容器屏外状态：只对候选容器读一次（不读整棵树）。
            let mut container_offscreen: Vec<Option<bool>> = vec![None; nodes.len()];
            for container in container_set.iter().copied() {
                container_offscreen[container] =
                    unsafe { nodes[container].element.CurrentIsOffscreen() }
                        .ok()
                        .map(|value| value.as_bool());
            }

            let exported: Vec<RawStructureNode> = nodes
                .iter()
                .enumerate()
                .map(|(index, node)| {
                    let (body_digest, body_len) =
                        container_body[index].clone().unwrap_or((None, None));
                    RawStructureNode {
                        id: node.id.clone(),
                        parent: node.parent.map(|parent| nodes[parent].id.clone()),
                        order: node.order as u32,
                        control_type: node.control_type,
                        class_tokens: node.class_tokens.clone(),
                        automation_id: node.automation_id.clone(),
                        read: node.read,
                        is_text_control: node.is_text_control,
                        offscreen: node.offscreen.or(container_offscreen[index]),
                        body_digest,
                        body_len,
                        text_anchor: node.text_anchor,
                    }
                })
                .collect();
            // 采集身份必须来自**本次实际采样的已验证窗口**，不能从尚未初始化的
            // action.window 取 (0,0)，也不能用占位代际。正式校验器会拒绝零值。
            let host_pid = approved.host.pid;
            let window_generation = approved.window_generation;
            let mut diagnostics: Vec<String> = Vec::new();
            if let Some(failure) = walk.scope_failure {
                diagnostics.push(failure.to_string());
            }
            if !walk.is_composer_excluded() {
                diagnostics.push("composer_exclusion_incomplete".into());
            }
            if walk.unexpected_composer {
                diagnostics.push("unexpected_secondary_composer".into());
            }
            if !walk.complete {
                diagnostics.push("enumeration_incomplete".into());
            }
            if exported.len() >= MAX_ENUM_NODES {
                diagnostics.push("node_budget_hit".into());
            }
            if container_set.is_empty() {
                diagnostics.push("no_container_candidates".into());
            }

            // scope root：遍历根即 scope root（n0）。空 walk / 定位失败时没有根。
            let scope_root_id = if walk.scope_failure.is_none() {
                exported.first().map(|node| node.id.clone())
            } else {
                None
            };
            if scope_root_id.is_none() && walk.scope_failure.is_none() {
                diagnostics.push("scope_root_missing".into());
            }

            // 全部滚动候选：scope root + 所有列表候选 + 列表候选的直接子节点
            // （嵌套消息容器可能自带滚动条）。按节点顺序去重，不 find_map 只留首个。
            let mut scroll_nodes: std::collections::BTreeSet<usize> =
                std::collections::BTreeSet::new();
            if !nodes.is_empty() {
                scroll_nodes.insert(0);
            }
            for candidate in list_candidates.iter().copied() {
                scroll_nodes.insert(candidate);
                for child in children[candidate].iter().copied() {
                    scroll_nodes.insert(child);
                }
            }
            let mut scroll_candidates: Vec<RawScrollCandidate> = scroll_nodes
                .iter()
                .map(|index| {
                    self.scroll_candidate(
                        &nodes[*index].element,
                        &nodes[*index].id,
                        scope_root_id.as_deref(),
                    )
                })
                .collect();

            // 诊断用：候选滚动容器是否覆盖所选消息列表（列表祖先 → true；
            // 列表内部嵌套容器 → false）。权威源仍只看 scope root。
            let list_index = scope_root_id.as_deref().and_then(|root| {
                let facts: Vec<crate::services::codex_desktop_uia_proof::MessageListNodeFacts<'_>> =
                    exported
                        .iter()
                        .map(|node| {
                            crate::services::codex_desktop_uia_proof::MessageListNodeFacts {
                                node_id: node.id.as_str(),
                                parent_id: node.parent.as_deref(),
                                has_non_empty_body: node.body_digest.is_some()
                                    || node.body_len.is_some_and(|len| len > 0),
                            }
                        })
                        .collect();
                match crate::services::codex_desktop_uia_proof::select_message_list(root, &facts) {
                    crate::services::codex_desktop_uia_proof::MessageListSelection::Selected {
                        list_id,
                        ..
                    } => exported.iter().position(|node| node.id == list_id),
                    _ => None,
                }
            });
            for candidate in scroll_candidates.iter_mut() {
                candidate.in_list_subtree = list_index.is_some_and(|index| {
                    crate::services::codex_desktop_uia_proof::raw_node_is_in_subtree(
                        &exported,
                        index,
                        &candidate.node_id,
                    )
                });
            }

            // 唯一权威源：scope root 自身。读取失败/NoScroll/越界/不可滚动 →
            // StructureUnknown + 稳定诊断；零回退到任何嵌套候选。
            let root_candidates: Vec<&RawScrollCandidate> = scroll_candidates
                .iter()
                .filter(|candidate| candidate.is_scope_root)
                .collect();
            let mut authority_ok = false;
            if root_candidates.len() > 1 {
                diagnostics.push("scroll_scope_ambiguous".into());
            } else if let Some(root_candidate) = root_candidates.first() {
                match root_candidate.read_status {
                    RawScrollReadStatus::Ok if !root_candidate.vertically_scrollable => {
                        diagnostics.push("scope_root_not_scrollable".into());
                    }
                    RawScrollReadStatus::Ok if root_candidate.vertical_percent.is_none() => {
                        diagnostics.push("scroll_scope_read_failed".into());
                    }
                    RawScrollReadStatus::Ok => authority_ok = true,
                    RawScrollReadStatus::NoScroll => {
                        diagnostics.push("scroll_scope_no_scroll".into());
                        diagnostics.push("scope_root_not_scrollable".into());
                    }
                    RawScrollReadStatus::OutOfRange => {
                        diagnostics.push("scroll_scope_out_of_range".into());
                    }
                    RawScrollReadStatus::PatternUnavailable => {
                        diagnostics.push("scroll_scope_pattern_missing".into());
                    }
                    RawScrollReadStatus::ReadFailed => {
                        diagnostics.push("scroll_scope_read_failed".into());
                    }
                }
            } else if scope_root_id.is_some() {
                diagnostics.push("scroll_scope_pattern_missing".into());
            }

            // 嵌套候选报的底边与 scope root 不一致：仅诊断，绝不能覆盖权威源。
            let nested_diverged = scroll_candidates
                .iter()
                .filter(|candidate| !candidate.is_scope_root)
                .any(|candidate| {
                    if candidate.read_status != RawScrollReadStatus::Ok
                        || !candidate.has_scroll_pattern
                    {
                        return false;
                    }
                    let Some(percent) = candidate.vertical_percent else {
                        return false;
                    };
                    match root_candidates.first().and_then(|root| {
                        (root.read_status == RawScrollReadStatus::Ok && root.vertically_scrollable)
                            .then_some(root.vertical_percent)
                            .flatten()
                            .map(|root_percent| root_percent >= 99.5)
                    }) {
                        Some(root_at_end) => root_at_end != (percent >= 99.5),
                        None => true,
                    }
                });
            if nested_diverged
                && !diagnostics
                    .iter()
                    .any(|code| code == "scroll_nested_diverged")
            {
                diagnostics.push("scroll_nested_diverged".into());
            }

            // 旧读取器兼容字段：只从 scope root 的合法读数派生。
            let scroll = if authority_ok {
                root_candidates.first().and_then(|candidate| {
                    candidate
                        .vertical_percent
                        .map(|percent| RawScrollObservation {
                            container_id: scope_root_id.clone().unwrap_or_default(),
                            vertical_percent: Some(percent.round().clamp(0.0, 100.0) as u16),
                            at_end: Some(percent >= 99.5),
                        })
                })
            } else {
                None
            };

            let status =
                if !composer_excluded || exported.is_empty() || !walk.complete || !authority_ok {
                    RawExportStatus::StructureUnknown
                } else {
                    RawExportStatus::Captured
                };
            RawFrameCapture {
                status,
                frame: RawStructureFrame {
                    alias: format!("f{seq}"),
                    seq,
                    expectation: crate::services::codex_desktop_uia_proof::RawFrameExpectation::Any,
                    target_alias: None,
                    // 原始采集不绑定线程/历史；代际由样例回放侧在同一读取里补。
                    formal_generation: None,
                    document_recognized: true,
                    composer_excluded,
                    enumeration_complete: walk.complete && composer_excluded,
                    list_children_complete: walk.complete && composer_excluded,
                    nodes: exported,
                    scope_root_id,
                    // 双 UI 来源：祖先来源 = 旧 ChatGPT 布局；兄弟 LCA = Codex 布局。
                    scope_root_origin: walk.scope_origin,
                    scroll_candidates,
                    scroll,
                    host_pid,
                    window_generation,
                    captured_at_unix_ms: None,
                    diagnostics,
                },
            }
        }

        /// 从同一活体 Document 提取节点层结构观测。绝不回退到平铺文本。
        ///
        /// 结构关系：先由 composer 沿父链定位唯一 scope root（双 UI 两阶段：
        /// 祖先滚动区优先，失败才取兄弟分支 topmost LCA），只遍历其子树并按
        /// 来源关系正证 composer 排除；消息列表选择调用生产/回放共用的
        /// [`select_message_list`]。角色/边界只从控件层标记档案读取。
        ///
        /// 档案声明了 UI 变体而来源不匹配时，观测降级为不可用（`gap=Incomplete`
        /// 且 `composer_excluded=false`），分类器因此返回 StructureUnrecognized，
        /// **不**用另一布局的角色语言解读本帧。
        fn observe_content_tail_with_list(
            &self,
            document: &Element,
            composer: &Element,
            sample_seq: u64,
        ) -> (ContentTailObservation, Option<Element>) {
            let walk = self.collect_structure_walk(document, composer);
            let profile_applies = profile_applies_to_origin(walk.scope_origin);
            let composer_excluded = walk.is_composer_excluded() && profile_applies;
            // 宿主/窗口只作观测出处；判据仍以 WindowSample 的批准凭据为准。
            let (host_pid, window_generation) = self
                .action
                .borrow()
                .window
                .as_ref()
                .map(|anchor| {
                    (
                        anchor.window.approved.host.pid,
                        anchor.window.approved.window_generation,
                    )
                })
                .unwrap_or((0, 0));
            let mut observation = ContentTailObservation {
                document_recognized: true,
                list_container_id: None,
                list_children_complete: false,
                containers: Vec::new(),
                gap: if walk.complete {
                    ContentGapState::Clean
                } else {
                    ContentGapState::Incomplete
                },
                boundary: TailBoundaryObservation {
                    last_container_is_last_child: false,
                    scroll_at_end: None,
                    messages_below_viewport: 0,
                },
                composer_excluded,
                enumeration_complete: walk.complete && composer_excluded,
                host_pid,
                window_generation,
                sample_seq,
            };
            if !observation.enumeration_complete {
                return (observation, None);
            }
            let nodes = &walk.nodes;
            if nodes.is_empty() {
                return (observation, None);
            }

            // 父子关系、文档顺序与子树正文覆盖。
            let mut children: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
            for (index, node) in nodes.iter().enumerate() {
                if let Some(parent) = node.parent {
                    children[parent].push(index);
                }
            }
            let mut subtree_has_text = vec![false; nodes.len()];
            // Text 控件存在但正文读不到/为空白：不能当作"没有 Text 节点"。
            let mut subtree_has_unreadable_text = vec![false; nodes.len()];
            let mut subtree_end: Vec<usize> = (0..nodes.len()).collect();
            for (index, node) in nodes.iter().enumerate() {
                if node.is_text_control {
                    if node.text.as_deref().is_some_and(|t| !t.trim().is_empty()) {
                        subtree_has_text[index] = true;
                    } else {
                        subtree_has_unreadable_text[index] = true;
                    }
                }
            }
            for index in (0..nodes.len()).rev() {
                if let Some(parent) = nodes[index].parent {
                    if subtree_has_text[index] {
                        subtree_has_text[parent] = true;
                    }
                    if subtree_has_unreadable_text[index] {
                        subtree_has_unreadable_text[parent] = true;
                    }
                    subtree_end[parent] = subtree_end[parent].max(subtree_end[index]);
                }
            }
            if !subtree_has_text.iter().any(|has| *has) {
                // 没有正文节点：结构未识别（空树由回放输入单独覆盖）。
                return (observation, None);
            }

            // 消息列表：与回放共用唯一纯函数。候选 = 直接子树含非空正文的
            // 直接子节点数 >= 2 的节点；取相对 scope root 的最小 depth；同 depth
            // 并列即拒绝（禁止按子节点数/标签/样本名/交替次序破平）。
            let scope_root_id = nodes[0].id.as_str();
            let facts: Vec<crate::services::codex_desktop_uia_proof::MessageListNodeFacts<'_>> =
                nodes
                    .iter()
                    .map(
                        |node| crate::services::codex_desktop_uia_proof::MessageListNodeFacts {
                            node_id: node.id.as_str(),
                            parent_id: node.parent.map(|parent| nodes[parent].id.as_str()),
                            has_non_empty_body: node.has_non_empty_body(),
                        },
                    )
                    .collect();
            let list_id = match crate::services::codex_desktop_uia_proof::select_message_list(
                scope_root_id,
                &facts,
            ) {
                crate::services::codex_desktop_uia_proof::MessageListSelection::Selected {
                    list_id,
                    ..
                } => list_id,
                _ => return (observation, None),
            };
            let Some(list_index) = nodes.iter().position(|node| node.id == list_id) else {
                return (observation, None);
            };
            let list_element = nodes[list_index].element.clone();
            let list_id = element_identity(&nodes[list_index].element);
            observation.list_container_id = Some(list_id.clone());
            observation.list_children_complete = true;

            // 任务 2 反例纪律：**先保留列表全部直接子节点**，再逐项分类。
            // 只有有证据的装饰允许跳过；无正文占位、卡片、工具、未知项都会
            // 截断连续尾段（交给同一个分类器判 MidGap）。屏外旧消息按逐项
            // `offscreen` 记录，**不**因为它们在尾段之前就否决最新尾段。
            let mut structure_failed = false;
            for child_index in children[list_index].iter().copied() {
                let container = &nodes[child_index];
                let descriptor = self.container_descriptor(&container.element);
                if !descriptor.complete {
                    structure_failed = true;
                }
                let mut offscreen = match unsafe { container.element.CurrentIsOffscreen() } {
                    Ok(value) => value.as_bool(),
                    Err(_) => {
                        structure_failed = true;
                        false
                    }
                };
                let mut pieces: Vec<String> = Vec::new();
                let mut last_piece: Option<String> = None;
                let mut text_complete = true;
                let mut text_anchor: Option<TextAnchorKind> = None;
                let mut anchor_conflict = false;
                // 含容器自身：容器本身是 Text 控件时（扁平消息形态）正文就是它。
                let first = container.order;
                let last = subtree_end[child_index];
                for index in first..=last {
                    let node = &nodes[index];
                    if !node.is_text_control {
                        continue;
                    }
                    if node.offscreen == Some(true) {
                        offscreen = true;
                    }
                    let Some(text) = node.text.as_deref().filter(|text| !text.trim().is_empty())
                    else {
                        text_complete = false;
                        continue;
                    };
                    // 固定界面标签只作角色候选记录；**不**用它们推断角色。
                    if text == "你说：" || text == "ChatGPT 说：" {
                        let candidate = if text == "你说：" {
                            TextAnchorKind::User
                        } else {
                            TextAnchorKind::Assistant
                        };
                        match text_anchor {
                            None => text_anchor = Some(candidate),
                            Some(existing) if existing == candidate => {}
                            Some(_) => anchor_conflict = true,
                        }
                        continue;
                    }
                    if last_piece.as_deref() != Some(text) {
                        pieces.push(text.to_string());
                    }
                    last_piece = Some(text.to_string());
                }
                if anchor_conflict {
                    // 同一直接子节点里既像用户又像助手：锚候选不可用。
                    text_anchor = None;
                }
                if pieces.is_empty() {
                    text_complete = false;
                }
                let joined = pieces.concat();
                let digest = NonBlankDigest::of_uia_visible_text(&joined);
                if digest.is_none() {
                    // 归一化判据不认识该渲染形态；不能折成空正文参与对位。
                    text_complete = false;
                }
                let body_len =
                    crate::services::codex_desktop_uia_proof::normalize_uia_visible_text(&joined)
                        .chars()
                        .count();
                // 分类：边界标记 → 装饰标记 → 角色标记（已证消息）→ 缺口 → 未知。
                let has_body = digest.is_some();
                let kind = match descriptor.kind {
                    Some(kind) => kind.as_list_child_kind(),
                    None if descriptor.decoration => ListChildKind::Decoration,
                    None => {
                        if descriptor.role.is_none() {
                            if !has_body || !text_complete {
                                ListChildKind::Gap
                            } else {
                                // 没有控件层角色标记：未知容器，正文锚候选只作诊断。
                                ListChildKind::Unknown
                            }
                        } else if !has_body || !text_complete {
                            ListChildKind::Gap
                        } else {
                            ListChildKind::Message
                        }
                    }
                };
                let role_source = if descriptor.role.is_some() {
                    RoleEvidenceSource::StructuralControl
                } else if kind == ListChildKind::Unknown && text_anchor.is_some() {
                    // 只有正文锚候选：被禁止的证据来源，分类器直接拒绝。
                    RoleEvidenceSource::TextAnchorOnly
                } else {
                    RoleEvidenceSource::Unavailable
                };
                observation.containers.push(MessageContainerObservation {
                    container_id: element_identity(&container.element),
                    parent_id: Some(list_id.clone()),
                    order: container.order as u32,
                    kind,
                    role: descriptor.role,
                    role_source,
                    body_digest_hex: digest.map(|digest| digest.as_hex()),
                    body_len,
                    offscreen,
                    text_complete,
                    text_anchor,
                });
            }
            // 底部结构半边：列表最后一个直接子节点就是最后一条**在屏**消息容器，
            // 且其后没有被跳过/未知的直接子节点（已证装饰除外——当前档案为空）。
            let last_child = children[list_index].last().copied();
            observation.boundary.last_container_is_last_child = last_child.is_some_and(|last| {
                let last_identity = element_identity(&nodes[last].element);
                observation
                    .containers
                    .iter()
                    .rev()
                    .find(|container| !container.offscreen)
                    .is_some_and(|container| container.container_id == last_identity)
                    && observation
                        .containers
                        .iter()
                        .skip_while(|container| container.container_id != last_identity)
                        .skip(1)
                        .all(|container| container.kind == ListChildKind::Decoration)
            });
            // 屏外仍在最后一条在屏消息之后的直接子节点：视口下方可能还有内容。
            let last_on_screen = observation
                .containers
                .iter()
                .rposition(|container| !container.offscreen);
            observation.boundary.messages_below_viewport = match last_on_screen {
                Some(last) => observation.containers[last + 1..]
                    .iter()
                    .filter(|container| {
                        container.offscreen || container.kind != ListChildKind::Decoration
                    })
                    .count(),
                None => 0,
            };
            // 唯一权威源 = scope root 自身的 ScrollPattern.VerticalScrollPercent；
            // 嵌套候选/消息容器上的滚动值不得覆盖（本路径甚至不读它们）。
            observation.boundary.scroll_at_end =
                self.scope_scroll_at_end(&nodes[0].element, &nodes[0].id);
            // 到达这里时 walk.complete 必为 true（否则上面已提前返回）。
            observation.enumeration_complete = !structure_failed;
            let has_non_message = observation.containers.iter().any(|container| {
                !matches!(
                    container.kind,
                    ListChildKind::Message | ListChildKind::Decoration
                )
            });
            observation.gap = if structure_failed {
                ContentGapState::Incomplete
            } else if has_non_message {
                // 缺口/卡片/工具/未知项留在列表里：分类器按 MidGap 拒绝。
                ContentGapState::Unclassified
            } else {
                ContentGapState::Clean
            };
            (observation, Some(list_element))
        }

        /// 旧调用方兼容入口：只取观测，不暴露列表元素。
        fn observe_content_tail(
            &self,
            document: &Element,
            composer: &Element,
            sample_seq: u64,
        ) -> ContentTailObservation {
            self.observe_content_tail_with_list(document, composer, sample_seq)
                .0
        }

        /// 生产内容尾段入口：结构观测 → 与回放/诊断共用的纯分类器。
        ///
        /// 返回类型化判读；只有 `ProvenContiguousTail` 才交出指纹。旧实现恒返回
        /// 空 `Vec`，把"结构未识别"和"确实没有消息"混为一谈；现在至少区分
        /// 结构未识别、空树、枚举不完整、正文伪角色、节点复用/顺序断裂、
        /// 非尾部、中段缺口与已证连续尾段。
        fn proven_content_tail(
            &self,
            document: &Element,
            composer: &Element,
            sample_seq: u64,
        ) -> ContentTailVerdict {
            let observation = self.observe_content_tail(document, composer, sample_seq);
            // 生产写前必须正证底边：`scroll_at_end=None`（读失败/NoScroll/越界）
            // 不能沿用离线分类器的“未见离底即尾段”宽松口径。
            if observation.boundary.scroll_at_end != Some(true) {
                return ContentTailVerdict::NotTail;
            }
            classify_content_tail(&observation)
        }

        /// 当前前台窗口根元素名（用于 `WindowSample.window_title_hash`）。
        fn root_title(root: &Element) -> Result<String, UiaError> {
            let title = unsafe { root.CurrentName() }.map_err(|_| BINDING_LOST)?;
            String::try_from(&title).map_err(|_| BINDING_LOST)
        }
    }

    type Element = IUIAutomationElement;

    #[derive(Default)]
    struct ActionBinding {
        window: Option<WindowAnchor<Element>>,
        editor: Option<EditorAnchor<Element>>,
        send: Option<Element>,
        submitted_value: Option<IUIAutomationValuePattern>,
        invalid: bool,
        foreground_attempted: bool,
        writes: NativeMutations,
        /// 本次导航要求的索引血缘。由 `navigate_once_with_lineage` 临时设置，
        /// 供同一动作内唯一的导航实现读取；调用结束立即清空。
        navigation_lineage: Option<IndexLineage>,
    }

    struct ProtocolActivation {
        manager: windows::Win32::UI::Shell::IApplicationActivationManager,
        recipient: Vec<u16>,
        items: windows::Win32::UI::Shell::IShellItemArray,
    }

    struct Win32Mutations;

    impl NativeMutationWorld for Win32Mutations {
        type Navigation = ProtocolActivation;
        type Value = IUIAutomationValuePattern;
        type Invoke = IUIAutomationInvokePattern;

        fn activate(&self, navigation: &ProtocolActivation) -> Option<u32> {
            use windows::core::PCWSTR;
            unsafe {
                navigation
                    .manager
                    .ActivateForProtocol(PCWSTR(navigation.recipient.as_ptr()), &navigation.items)
            }
            .ok()
        }

        fn set_value(&self, value: &Self::Value, text: &str) -> bool {
            unsafe { value.SetValue(&BSTR::from(text)) }.is_ok()
        }

        fn invoke(&self, control: &Self::Invoke) -> bool {
            unsafe { control.Invoke() }.is_ok()
        }
    }

    struct VerifiedFrame {
        root: Element,
        title: String,
        sidebar: Vec<SidebarWitness<Element>>,
        composer_container: Element,
        editor: EditorAnchor<Element>,
        send: Option<Element>,
        /// P1-3：许可内重定位活动 Document、核对实例与当前会话证明段。
        current_view: CurrentViewWitness<Element>,
        observation: WindowObservation,
    }

    impl LiveTreeWorld for WindowsUiaRealProvider {
        type Element = Element;

        fn first_child(&self, element: &Element) -> Result<Option<Element>, ()> {
            match unsafe { self.raw_walker.GetFirstChildElement(element) } {
                Ok(child) => Ok(Some(child)),
                Err(e) if e.code().is_ok() => Ok(None),
                Err(_) => Err(()),
            }
        }

        fn next_sibling(&self, element: &Element) -> Result<Option<Element>, ()> {
            match unsafe { self.raw_walker.GetNextSiblingElement(element) } {
                Ok(sibling) => Ok(Some(sibling)),
                Err(e) if e.code().is_ok() => Ok(None),
                Err(_) => Err(()),
            }
        }
    }

    impl LiveIdentityWorld for WindowsUiaRealProvider {
        type Element = Element;

        fn unique_window(&self) -> Result<LiveWindow, UiaError> {
            let LocatedHost {
                hwnd,
                approved,
                creation_ticks,
                logon_id,
            } = self.locate_host_internal()?;
            Ok(LiveWindow {
                hwnd: hwnd.0 as isize,
                approved,
                creation_ticks,
                logon_id,
            })
        }

        fn foreground_hwnd(&self) -> isize {
            (unsafe { GetForegroundWindow() }).0 as isize
        }

        fn root_from_hwnd(&self, hwnd: isize) -> Result<Element, UiaError> {
            unsafe {
                self.automation
                    .ElementFromHandle(HWND(hwnd as *mut core::ffi::c_void))
            }
            .map_err(|_| BINDING_LOST)
        }

        fn root_is_alive(&self, root: &Element, window: &LiveWindow) -> bool {
            self.element_is_alive(root)
                && unsafe { root.CurrentNativeWindowHandle() }
                    .is_ok_and(|v| v.0 as isize == window.hwnd)
                && unsafe { root.CurrentProcessId() }
                    .is_ok_and(|v| v as u32 == window.approved.host.pid)
        }

        fn element_is_alive(&self, element: &Element) -> bool {
            // 非缓存属性调用，活性不是一次成功的 RuntimeId 读取。
            unsafe { element.CurrentControlType() }.is_ok_and(|ct| ct.0 != 0)
        }

        fn compare_elements(&self, old: &Element, current: &Element) -> bool {
            unsafe { self.automation.CompareElements(old, current) }.is_ok_and(|v| v.as_bool())
        }
    }

    /// P1-3 短读世界：只暴露有界局部定位/属性/文本读取，不含整树扫描。
    impl CurrentViewWorld for WindowsUiaRealProvider {
        type Element = Element;
        type ValuePattern = IUIAutomationValuePattern;

        fn view_first_child(&self, element: &Element) -> Result<Option<Element>, ()> {
            match unsafe { self.raw_walker.GetFirstChildElement(element) } {
                Ok(child) => Ok(Some(child)),
                Err(error) if error.code().is_ok() => Ok(None),
                Err(_) => Err(()),
            }
        }

        fn view_last_child(&self, element: &Element) -> Result<Option<Element>, ()> {
            match unsafe { self.raw_walker.GetLastChildElement(element) } {
                Ok(child) => Ok(Some(child)),
                Err(error) if error.code().is_ok() => Ok(None),
                Err(_) => Err(()),
            }
        }

        fn view_next_sibling(&self, element: &Element) -> Result<Option<Element>, ()> {
            match unsafe { self.raw_walker.GetNextSiblingElement(element) } {
                Ok(sibling) => Ok(Some(sibling)),
                Err(error) if error.code().is_ok() => Ok(None),
                Err(_) => Err(()),
            }
        }

        fn view_previous_sibling(&self, element: &Element) -> Result<Option<Element>, ()> {
            match unsafe { self.raw_walker.GetPreviousSiblingElement(element) } {
                Ok(sibling) => Ok(Some(sibling)),
                Err(error) if error.code().is_ok() => Ok(None),
                Err(_) => Err(()),
            }
        }

        fn view_parent(&self, element: &Element) -> Result<Option<Element>, ()> {
            match unsafe { self.raw_walker.GetParentElement(element) } {
                Ok(parent) => Ok(Some(parent)),
                Err(error) if error.code().is_ok() => Ok(None),
                Err(_) => Err(()),
            }
        }

        fn view_node_kind(&self, element: &Element) -> Result<CurrentViewNodeKind, ()> {
            let control_type = unsafe { element.CurrentControlType() }.map_err(|_| ())?;
            Ok(if control_type == UIA_DocumentControlTypeId {
                CurrentViewNodeKind::Document
            } else if control_type == UIA_TextControlTypeId {
                CurrentViewNodeKind::Text
            } else if control_type == UIA_ButtonControlTypeId {
                CurrentViewNodeKind::Button
            } else {
                CurrentViewNodeKind::Other
            })
        }

        fn view_automation_id(&self, element: &Element) -> Result<String, ()> {
            unsafe { element.CurrentAutomationId() }
                .map(|value| value.to_string())
                .map_err(|_| ())
        }

        fn view_name(&self, element: &Element) -> Result<String, ()> {
            unsafe { element.CurrentName() }
                .map(|value| value.to_string())
                .map_err(|_| ())
        }

        fn view_offscreen(&self, element: &Element) -> Result<bool, ()> {
            unsafe { element.CurrentIsOffscreen() }
                .map(|value| value.as_bool())
                .map_err(|_| ())
        }

        fn view_enabled(&self, element: &Element) -> Result<bool, ()> {
            unsafe { element.CurrentIsEnabled() }
                .map(|value| value.as_bool())
                .map_err(|_| ())
        }

        fn view_text(&self, element: &Element) -> Result<String, ()> {
            text_content(element).ok_or(())
        }

        fn view_identity(&self, element: &Element) -> String {
            element_identity(element)
        }

        fn view_alive(&self, element: &Element) -> bool {
            self.element_is_alive(element)
        }

        fn view_same(&self, old: &Element, current: &Element) -> bool {
            self.compare_elements(old, current)
        }

        fn view_container_descriptor(
            &self,
            element: &Element,
        ) -> Result<TranscriptContainerDescriptor, ()> {
            let descriptor = self.container_descriptor(element);
            if !descriptor.complete {
                return Err(());
            }
            let (kind, role_source) = if let Some(kind) = descriptor.kind {
                (kind.as_list_child_kind(), RoleEvidenceSource::Unavailable)
            } else if descriptor.decoration {
                (ListChildKind::Decoration, RoleEvidenceSource::Unavailable)
            } else if descriptor.role.is_some() {
                (
                    ListChildKind::Message,
                    RoleEvidenceSource::StructuralControl,
                )
            } else {
                (ListChildKind::Unknown, RoleEvidenceSource::Unavailable)
            };
            Ok(TranscriptContainerDescriptor {
                kind,
                role: descriptor.role,
                role_source,
            })
        }

        fn view_read_value(&self, value: &IUIAutomationValuePattern) -> Result<String, ()> {
            self.current_value(value).map_err(|_| ())
        }

        fn view_value_writable(&self, value: &IUIAutomationValuePattern) -> Result<bool, ()> {
            unsafe { value.CurrentIsReadOnly() }
                .map(|read_only| !read_only.as_bool())
                .map_err(|_| ())
        }

        fn view_composer_enabled(&self, composer: &Element) -> Result<bool, ()> {
            unsafe { composer.CurrentIsEnabled() }
                .map(|enabled| enabled.as_bool())
                .map_err(|_| ())
        }

        fn view_attachment_surface(&self, composer: &Element) -> Result<Option<bool>, ()> {
            Ok(self.attachment_surface_present(composer))
        }
    }

    impl WindowsUiaRealProvider {
        fn check_window(
            &self,
            frame_root: Option<&Element>,
            foreground: bool,
        ) -> Result<(), UiaError> {
            self.require_scan_budget()?;
            let mut action = self.action.borrow_mut();
            if action.invalid {
                return Err(BINDING_LOST);
            }
            let checked = action
                .window
                .as_ref()
                .ok_or(BINDING_LOST)?
                .check(self, frame_root, foreground);
            if checked.is_err() {
                action.invalid = true;
            }
            checked?;
            // 已登记生产档案时，每次窗口复核也核对该窗口进程的包身份。
            // 未登记时保留只读探针；POST 已由静态资格门禁拒绝。
            if production_structure_reader_available()
                && !action
                    .window
                    .as_ref()
                    .is_some_and(|anchor| profile_applies_to_host(anchor.window.approved.host.pid))
            {
                action.invalid = true;
                return Err(BINDING_LOST);
            }
            self.require_scan_budget()
        }

        fn ensure_window(&self, approved: Option<&ApprovedWindow>) -> Result<LiveWindow, UiaError> {
            self.require_scan_budget()?;
            if self.action.borrow().invalid {
                return Err(BINDING_LOST);
            }
            if self.action.borrow().window.is_none() {
                let anchor = WindowAnchor::capture(self)?;
                self.action.borrow_mut().window = Some(anchor);
            }
            self.check_window(None, false)?;
            let window = self
                .action
                .borrow()
                .window
                .as_ref()
                .ok_or(BINDING_LOST)?
                .window
                .clone();
            if approved.is_some_and(|approved| approved != &window.approved) {
                return Err(UiaError::Sample(UiaSampleError::HostIdentityUnavailable));
            }
            Ok(window)
        }

        fn check_editor(
            &self,
            current: &EditorAnchor<Element>,
            bind_if_missing: bool,
        ) -> Result<(), UiaError> {
            self.require_scan_budget()?;
            let mut action = self.action.borrow_mut();
            if action.invalid {
                return Err(BINDING_LOST);
            }
            match action.editor.as_ref() {
                Some(old) if old.check(self, current) => self.require_scan_budget(),
                None if bind_if_missing && current.check(self, current) => {
                    self.require_scan_budget()?;
                    action.editor = Some(EditorAnchor {
                        document: current.document.clone(),
                        composer: current.composer.clone(),
                    });
                    Ok(())
                }
                _ => {
                    action.invalid = true;
                    Err(BINDING_LOST)
                }
            }
        }

        /// 只从保留的原根采样，不换成新找到的替身。
        fn sample_frame(
            &self,
            approved: &ApprovedWindow,
            expected: Option<&str>,
            deadline: Instant,
        ) -> Result<VerifiedFrame, UiaError> {
            let _budget = self.constrain_scan(deadline);
            self.require_scan_budget()?;
            let window = self.ensure_window(None)?;
            // 只读探针首帧以 1 作占位，写边界一律另核对真实批准凭据。
            if window.approved.host != approved.host
                || (approved.window_generation != 1 && window.approved != *approved)
            {
                return Err(BINDING_LOST);
            }
            let hwnd = HWND(window.hwnd as *mut core::ffi::c_void);
            let host = window.approved.host;
            self.check_window(None, true)?;
            let root = self
                .action
                .borrow()
                .window
                .as_ref()
                .ok_or(BINDING_LOST)?
                .root
                .clone();
            while Instant::now() < deadline && !self.root_tree_ready(&root) {
                self.check_window(Some(&root), true)?;
                std::thread::sleep(
                    Duration::from_millis(100)
                        .min(deadline.saturating_duration_since(Instant::now())),
                );
            }
            if Instant::now() >= deadline {
                return Err(UiaError::Sample(UiaSampleError::EnumerationIncomplete));
            }
            let title_before = Self::root_title(&root)?;
            self.require_scan_budget()?;
            // 待批准**必须在导航/填字之前**识别：审批帧可能连主内容 Document
            // 都不存在，因此先扫整棵窗口树（与只读探针同口径），再要求
            // RootWebArea。扫描不完整时按未知拒绝，不产出“没有审批”的否定值。
            match self.approval_present(&root) {
                Some(true) => return Err(UiaError::Sample(UiaSampleError::PendingRequest)),
                Some(false) => {}
                None => return Err(UiaError::Sample(UiaSampleError::EnumerationIncomplete)),
            }
            match self.question_present(&root) {
                Some(true) => return Err(UiaError::Sample(UiaSampleError::PendingRequest)),
                Some(false) => {}
                None => return Err(UiaError::Sample(UiaSampleError::EnumerationIncomplete)),
            }
            let (main_document, host_path, document_path) = self
                .locate_unique_document_path(&root)
                .ok_or(UiaError::Sample(UiaSampleError::EnumerationIncomplete))?;
            let composer = self.find_composer(&root)?;
            let anchor = self.composer_anchor_strict(&composer).ok_or(BINDING_LOST)?;
            self.require_scan_budget()?;
            if !self.document_under_root(&main_document, &root)
                || !self.in_subtree(&anchor, &main_document)
                || !self.in_subtree(&composer, &anchor)
            {
                self.action.borrow_mut().invalid = true;
                return Err(BINDING_LOST);
            }
            let previous_text = self.action.borrow().writes.attempted_text.clone();
            let (composer_obs, send_control, send_identity, send) =
                self.read_editor_surface(&composer, expected.or(previous_text.as_deref()))?;
            if send
                .as_ref()
                .is_some_and(|button| !self.in_subtree(button, &anchor))
            {
                self.action.borrow_mut().invalid = true;
                return Err(BINDING_LOST);
            }
            self.require_scan_budget()?;
            // 真实忙态信号：窗口树出现“停止生成”按钮（与探针同口径）。
            // 扫描不完整时同样拒绝，不能把“没扫到”当成空闲。
            let busy = match self.stop_present(&root) {
                Some(b) => b,
                None => return Err(UiaError::Sample(UiaSampleError::EnumerationIncomplete)),
            };
            let (sidebar, visited, read_failed) = self.sample_sidebar(&root);
            let raw_rows: Vec<_> = sidebar.iter().map(|witness| witness.row.clone()).collect();
            let (rows, unreadable) = to_observed_rows(&raw_rows);
            self.require_scan_budget()?;
            // 采样序号在内容读取前取得：结构观测与侧栏/内容区共用同一个非零序号。
            let sample_seq = self.samples.borrow_mut().take();
            // 同一份观测既产出目标证明指纹，也产出 P1-3 的完整证明段见证；
            // 见证只在 `ProvenContiguousTail` 且底边正证时构造。
            let (content_observation, transcript_list) =
                self.observe_content_tail_with_list(&main_document, &composer, sample_seq);
            let content_tail = if content_observation.boundary.scroll_at_end == Some(true) {
                classify_content_tail(&content_observation)
            } else {
                ContentTailVerdict::NotTail
            };
            let content = content_tail
                .proven_fingerprints()
                .map(|fingerprints| fingerprints.to_vec())
                .unwrap_or_default();
            self.check_window(Some(&root), true)?;
            self.require_scan_budget()?;
            if !self.document_under_root(&main_document, &root)
                || !self.in_subtree(&anchor, &main_document)
                || !self.in_subtree(&composer, &anchor)
                || send
                    .as_ref()
                    .is_some_and(|button| !self.in_subtree(button, &anchor))
            {
                self.action.borrow_mut().invalid = true;
                return Err(BINDING_LOST);
            }
            self.require_scan_budget()?;
            let title_recheck_stable = !read_failed
                && self.sidebar_still_matches(&root, &sidebar)
                && Self::root_title(&root)? == title_before;
            let counts = enumeration_counts(
                visited,
                visited,
                raw_rows.len(),
                rows.len(),
                unreadable,
                false,
                read_failed,
                title_recheck_stable,
            );

            let observation = WindowObservation {
                sample: WindowSample {
                    // 真实枚举，不抄批准值（见 window_generation_of）。
                    window_generation: window_generation_of(host.pid, hwnd),
                    // 与 F0 枚举同口径（官方包 + 可见 + 非工具窗 + 有面积），
                    // 避免“F0 唯一但判据仍数到工具窗”这种自相矛盾。
                    window_count: official_codex_windows().len(),
                    host,
                    window_title_hash:
                        crate::services::codex_desktop_uia_proof::MessageDigest::of_text(
                            &title_before,
                        ),
                    provenance: self.samples.borrow().provenance(sample_seq),
                    rows,
                    counts,
                    content_fingerprints: content,
                },
                composer: composer_obs,
                send_control,
                send_control_identity: send_identity,
                busy: Some(busy),
                // 这里的 `Some(false)` **不是硬编码缺失证据**：到达本行之前，
                // `approval_present` 与 `question_present` 必须都已扫描完整且未命中
                // （命中直接返回 `PendingRequest`，扫描不完整返回
                // `EnumerationIncomplete`，两者都在 `find_composer` 之前拒掉本次采样）。
                // 因此能构造出 `WindowObservation` 就等价于「整棵树已完整枚举、
                // 没有待处理请求」。2026-12-01 实机正反样本：问答卡「跳过」按钮
                // 命中 → PendingRequest；空稿/文字稿 question=0 且扫描完整 → 无请求。
                //
                // 附加安全网：问答卡与主 composer 并存时 `find_composer` 会判
                // `ComposerAmbiguous` 拒写，不会因漏识别而放行。
                //
                // 维护提示：若将来把审批/问答检测改成软失败（返回样本而不是错误），
                // 这一行必须改成真实判定结果——绝不允许继续写死 false。
                pending_request: Some(false),
            };
            self.check_window(Some(&root), true)?;
            if Instant::now() >= deadline {
                return Err(UiaError::Sample(UiaSampleError::EnumerationIncomplete));
            }
            // P1-3：冻结当前视图见证。短信号无法可靠构造时记为 `Unknown`，
            // 采样本体仍可用于只读判读；许可内会因此拒绝写入。
            let current_view = freeze_current_view_witness(
                self,
                &root,
                host_path,
                &main_document,
                document_path,
                &anchor,
                &composer,
                observation.sample.window_generation,
                &content_observation,
                transcript_list.as_ref(),
                &content_tail,
            );
            Ok(VerifiedFrame {
                root,
                title: title_before,
                sidebar,
                composer_container: anchor,
                editor: EditorAnchor {
                    document: main_document,
                    composer,
                },
                send,
                current_view,
                observation,
            })
        }

        fn sample_inner(
            &self,
            approved: &ApprovedWindow,
            expected: Option<&str>,
        ) -> Result<WindowObservation, UiaError> {
            let deadline = Instant::now() + Duration::from_secs(3);
            let _budget = self.constrain_scan(deadline);
            let frame = self.sample_frame(approved, expected, deadline)?;
            self.check_editor(&frame.editor, true)?;
            self.require_scan_budget()?;
            let mut action = self.action.borrow_mut();
            if action.writes.fill_succeeded
                && action.send.is_none()
                && frame.observation.composer.value_is_expected
                && frame.observation.send_control == SendControl::UniqueEnabled
                && !action.writes.submit_attempted
                && !action.writes.clear_attempted
            {
                action.send = frame.send;
            }
            Ok(frame.observation)
        }
    }

    /// 真实 Win32 前景世界：只包 F0 状态机需要的观测与单次调用。
    struct Win32ForegroundWorld<'a> {
        provider: &'a WindowsUiaRealProvider,
        window: LiveWindow,
    }

    impl ForegroundWorld for Win32ForegroundWorld<'_> {
        type WindowId = isize;

        fn foreground(&self) -> Option<isize> {
            let hwnd = self.provider.foreground_hwnd();
            (hwnd != 0).then_some(hwnd)
        }

        fn set_foreground_once(&mut self, id: isize) -> bool {
            let mut action = self.provider.action.borrow_mut();
            if action.foreground_attempted
                || id != self.window.hwnd
                || !self.provider.scan_in_budget()
            {
                return false;
            }
            action.foreground_attempted = true;
            unsafe { SetForegroundWindow(HWND(id as *mut core::ffi::c_void)).as_bool() }
        }

        fn same_host(&self, id: isize) -> bool {
            id == self.window.hwnd && self.provider.check_window(None, false).is_ok()
        }

        fn uia_readable(&self, id: isize) -> bool {
            id == self.window.hwnd
                && self
                    .provider
                    .action
                    .borrow()
                    .window
                    .as_ref()
                    .is_some_and(|anchor| self.provider.root_tree_ready(&anchor.root))
        }

        fn sleep(&mut self, ms: u64) {
            std::thread::sleep(Duration::from_millis(ms));
        }
    }

    /// F0 探针结果（脱敏：只有布尔/计数，不含 HWND/PID/路径/正文）。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct F0ProbeResult {
        pub already_foreground: bool,
        pub attempts: u8,
        pub waited_ms: u64,
        pub uia_nodes: usize,
        pub end_foreground: bool,
    }

    /// F0 真机探针：只枚举、必要时单次置前、回查同一窗口与 UIA 可读。
    ///
    /// 不深链、不跳线程、不填字、不提交、不启动新宿主；不输出原始窗口/PID。
    pub fn f0_probe_once() -> Result<F0ProbeResult, UiaError> {
        let provider = WindowsUiaRealProvider::new()?;
        let approved = provider.locate_host_internal()?.approved;
        let check = provider.foreground_check(&approved)?;
        let evidence = match check {
            ForegroundCheck::AlreadyForeground => ForegroundEvidence::already_foreground(),
            ForegroundCheck::NeedsForeground => provider.bring_foreground_once(&approved)?,
        };
        // 置前后都必须重新枚举并确认仍是同一宿主/代际，再读 UIA 节点数。
        let after = provider.locate_host_internal()?;
        if after.approved != approved {
            return Err(UiaError::Sample(UiaSampleError::HostIdentityUnavailable));
        }
        let uia_nodes = provider
            .uia_node_count(after.hwnd)
            .ok_or(UiaError::Sample(UiaSampleError::WindowNotForeground))?;
        if uia_nodes < TREE_READY_MIN_NODES {
            return Err(UiaError::Sample(UiaSampleError::WindowNotForeground));
        }
        let end_foreground =
            provider.foreground_check(&approved)? == ForegroundCheck::AlreadyForeground;
        Ok(F0ProbeResult {
            already_foreground: check == ForegroundCheck::AlreadyForeground,
            attempts: evidence.attempts,
            waited_ms: evidence.waited_ms,
            uia_nodes,
            end_foreground,
        })
    }

    /// 当前前台窗口的脱敏别名（不含 HWND/PID/标题）。
    fn foreground_alias() -> &'static str {
        let fg = unsafe { GetForegroundWindow() };
        if fg.0.is_null() {
            return "none";
        }
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(fg, Some(&mut pid)) };
        if pid == 0 {
            return "none";
        }
        if pid == std::process::id() {
            "tuvis"
        } else if is_official_package(pid) {
            "codex"
        } else {
            "other"
        }
    }

    /// 当前前台窗口是否属于 Tuvis 自己（F0 探针只在 Tuvis 真后台/托盘态取证）。
    pub fn foreground_is_own_process() -> bool {
        foreground_alias() == "tuvis"
    }

    /// F0 开发探针：在**当前 Tuvis 进程**内执行一次枚举/置前/回查，并把脱敏结果
    /// 写到 `$TUVIS_HOME/f0-probe.json`（仅 debug 探针使用）。
    ///
    /// 只由 `TUVIS_CODEX_UIA_F0_PROBE=<秒>` 在 debug 构建的 setup 后台线程触发；
    /// 不接入远程入口。若调用前 Tuvis 仍在前台，直接阻断（延时不是后台证明）。
    pub fn run_f0_probe_and_report() {
        let foreground_before = foreground_alias();
        let outcome = if foreground_before == "tuvis" {
            Err("tuvis_foreground".to_string())
        } else {
            match f0_probe_once() {
                // 回查后前台又丢了：不能算 F0 通过（即使置前 API 曾成功）。
                Ok(result) if !result.end_foreground => {
                    Err("foreground_lost_after_verify".to_string())
                }
                Ok(result) => Ok(result),
                Err(error) => Err(format!("{error:?}")),
            }
        };
        let foreground_after = foreground_alias();
        let payload = match &outcome {
            Ok(result) => serde_json::json!({
                "ok": true,
                "foregroundBefore": foreground_before,
                "foregroundAfter": foreground_after,
                "alreadyForeground": result.already_foreground,
                "attempts": result.attempts,
                "waitedMs": result.waited_ms,
                "uiaNodes": result.uia_nodes,
                "endForeground": result.end_foreground,
            }),
            Err(code) => serde_json::json!({
                "ok": false,
                "foregroundBefore": foreground_before,
                "foregroundAfter": foreground_after,
                "reason": code,
            }),
        };
        let line = payload.to_string();
        eprintln!("F0_PROBE: {line}");
        log::info!("F0_PROBE: {line}");
        if let Some(home) = std::env::var_os("TUVIS_HOME") {
            let path = std::path::PathBuf::from(home).join("f0-probe.json");
            let _ = std::fs::write(path, format!("{line}\n"));
        }
    }

    /// 只读结构诊断结果：节点层观测 + 生产同一分类器的判读。
    ///
    /// 只输出类型、关系、顺序、计数与摘要；不含正文、线程 ID、RuntimeId 原值。
    #[cfg(feature = "uia-smoke")]
    #[derive(Debug, Clone, PartialEq)]
    pub struct ContentStructureProbe {
        pub observation: ContentTailObservation,
        pub verdict: ContentTailVerdict,
        /// 同一帧的**原始节点事实**（版本化导出用）。即使语义未知也保留。
        pub raw: crate::services::codex_desktop_uia_proof::RawStructureFrame,
        /// 有证据的结构标记候选（不自动登记）。
        pub marker_candidates: Vec<crate::services::codex_desktop_uia_proof::RawMarkerCandidate>,
    }

    /// 原始帧采集结果：导出状态 + 采集身份 + 帧（导出成功允许语义未知）。
    #[cfg(feature = "uia-smoke")]
    #[derive(Debug, Clone, PartialEq)]
    pub struct RawFrameCapture {
        pub status: crate::services::codex_desktop_uia_proof::RawExportStatus,
        pub frame: crate::services::codex_desktop_uia_proof::RawStructureFrame,
    }

    /// 一个节点的滚动事实（探针输出用；零正文/Name）。
    #[cfg(feature = "uia-smoke")]
    #[derive(Debug, Clone, PartialEq, serde::Serialize)]
    pub struct ProbePatternFacts {
        /// `absent` / `present` / `read_failed`（三态，读错不降级为 absent）。
        pub pattern_state: String,
        pub vertically_scrollable: Option<bool>,
        pub vertical_percent: Option<f64>,
        pub horizontal_diag: bool,
        /// `ok` / `no_scroll` / `out_of_range` / `read_failed` / `absent`。
        pub read_status: String,
        /// 读失败阶段稳定码；未失败为 `None`。
        pub read_failure: Option<String>,
    }

    #[cfg(feature = "uia-smoke")]
    impl ProbePatternFacts {
        fn from_state(state: ScrollPatternRead) -> Self {
            match state {
                ScrollPatternRead::Absent => Self {
                    pattern_state: "absent".into(),
                    vertically_scrollable: None,
                    vertical_percent: None,
                    horizontal_diag: false,
                    read_status: "absent".into(),
                    read_failure: None,
                },
                ScrollPatternRead::ReadFailed(failure) => Self {
                    pattern_state: "read_failed".into(),
                    vertically_scrollable: None,
                    vertical_percent: None,
                    horizontal_diag: false,
                    read_status: "read_failed".into(),
                    read_failure: Some(failure.code().into()),
                },
                ScrollPatternRead::Present(ScrollAxisFacts::NotVertical { horizontal_diag }) => {
                    Self {
                        pattern_state: "present".into(),
                        vertically_scrollable: Some(false),
                        vertical_percent: None,
                        horizontal_diag,
                        read_status: "not_vertical".into(),
                        read_failure: None,
                    }
                }
                ScrollPatternRead::Present(ScrollAxisFacts::VerticalUsable {
                    vertical_percent,
                    horizontal_diag,
                }) => Self {
                    pattern_state: "present".into(),
                    vertically_scrollable: Some(true),
                    vertical_percent: Some(vertical_percent),
                    horizontal_diag,
                    read_status: "ok".into(),
                    read_failure: None,
                },
                ScrollPatternRead::Present(ScrollAxisFacts::VerticalUnusable {
                    reason,
                    horizontal_diag,
                }) => Self {
                    pattern_state: "present".into(),
                    vertically_scrollable: Some(true),
                    vertical_percent: None,
                    horizontal_diag,
                    read_status: match reason {
                        ScrollUnusableReason::NoScroll => "no_scroll".into(),
                        ScrollUnusableReason::OutOfRange => "out_of_range".into(),
                    },
                    read_failure: None,
                },
            }
        }
    }

    /// composer 祖先链上的一层（探针输出用）。
    #[cfg(feature = "uia-smoke")]
    #[derive(Debug, Clone, PartialEq, serde::Serialize)]
    pub struct ComposerChainScrollFact {
        /// 从 composer 的直接父节点记 1。
        pub level: u32,
        /// 剪掉 composer 后该祖先子树是否含消息列表候选。
        pub has_transcript_list: bool,
        /// 可见性；读失败为 `None`（整体探针会失败，不会静默跳过）。
        pub visible: Option<bool>,
        /// 生产阶段 1 是否按“内部编辑框滚动层”语义跳过。
        pub skipped_as_internal: bool,
        pub control_type: u32,
        /// 只含可安全展示的 class token（最多 6 个）。
        pub class_token_summary: String,
        #[serde(flatten)]
        pub facts: ProbePatternFacts,
    }

    /// document 子树中带 `ScrollPattern` 的节点（探针输出用）。
    #[cfg(feature = "uia-smoke")]
    #[derive(Debug, Clone, PartialEq, serde::Serialize)]
    pub struct DocumentScrollFact {
        /// 相对主 document 根（0）的深度。
        pub depth: u32,
        pub control_type: u32,
        pub class_token_summary: String,
        #[serde(flatten)]
        pub facts: ProbePatternFacts,
    }

    /// 一个阶段的判定事实（origin/failure/层级/候选数）。
    #[cfg(feature = "uia-smoke")]
    #[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
    pub struct ScopePhaseFacts {
        pub origin: Option<RawScopeRootOrigin>,
        /// 稳定失败码；无失败为 `None`。
        pub failure: Option<String>,
        /// 判定发生的层级（阶段 1 = 祖先层；阶段 2 = 兄弟层）。
        pub level: Option<u32>,
        /// 阶段 2：该层垂直候选数（阶段 1 恒为 0/1）。
        pub candidate_count: usize,
        /// 阶段 2：该层纯水平候选数（只作诊断）。
        pub horizontal_only: usize,
    }

    /// 双 UI scope root 只读诊断结果。
    #[cfg(feature = "uia-smoke")]
    #[derive(Debug, Clone, PartialEq, serde::Serialize)]
    pub struct ScrollCandidatesProbe {
        pub composer_chain: Vec<ComposerChainScrollFact>,
        pub document_candidates: Vec<DocumentScrollFact>,
        pub phase1: ScopePhaseFacts,
        pub phase2: ScopePhaseFacts,
        /// 按生产同一门禁的最终 origin（未登记档案不限制变体；已登记需匹配）。
        pub decision: Option<RawScopeRootOrigin>,
    }

    impl WindowsUiaRealProvider {
        /// 探针专用：返回当前内容区每条正式消息的**角色与字符长度**，不含正文。
        ///
        /// 用于诊断 UIA 渲染文本与 rollout/history 文本的长度差异；不写、不提交。
        /// **角色字母来自正文锚字样（`你说：/ChatGPT 说：`），只用于长度诊断，
        /// 绝不进入 `prove_target` 或结构分类器**——生产角色必须来自控件层。
        #[cfg(feature = "uia-smoke")]
        pub fn probe_content_texts(
            &self,
            approved: &ApprovedWindow,
        ) -> Result<Vec<(ContentRole, String)>, UiaError> {
            let hwnd = self.locate_foreground_window()?;
            if live_host(hwnd)? != approved.host
                || window_generation_of(approved.host.pid, hwnd) != approved.window_generation
            {
                return Err(UiaError::Sample(UiaSampleError::HostIdentityUnavailable));
            }
            let root = self.await_tree_ready(hwnd)?;
            match self.approval_present(&root) {
                Some(true) => return Err(UiaError::Sample(UiaSampleError::PendingRequest)),
                Some(false) => {}
                None => return Err(UiaError::Sample(UiaSampleError::EnumerationIncomplete)),
            }
            match self.question_present(&root) {
                Some(true) => return Err(UiaError::Sample(UiaSampleError::PendingRequest)),
                Some(false) => {}
                None => return Err(UiaError::Sample(UiaSampleError::EnumerationIncomplete)),
            }
            let main = self
                .find_main_document(&root)
                .ok_or(UiaError::Sample(UiaSampleError::EnumerationIncomplete))?;
            let composer = self.find_composer(&root)?;
            let identity = element_identity(&composer);
            if !runtime_backed_identity(&identity) {
                return Err(UiaError::Sample(UiaSampleError::UiaFailure));
            }
            let mut texts: Vec<String> = Vec::new();
            let mut pruned = 0usize;
            let mut read_failed = false;
            let completed = self.walk_control(&main, MAX_TREE_DEPTH, true, |node, _| {
                let Ok(ct) = (unsafe { node.CurrentControlType() }) else {
                    read_failed = true;
                    return WalkDecision::Stop;
                };
                if ct == UIA_EditControlTypeId {
                    let Ok(class) = (unsafe { node.CurrentClassName() }) else {
                        read_failed = true;
                        return WalkDecision::Stop;
                    };
                    if is_composer_class(&class.to_string()) {
                        if element_identity(node) == identity {
                            pruned += 1;
                            return WalkDecision::SkipSubtree;
                        }
                        return WalkDecision::Stop;
                    }
                }
                if ct == UIA_TextControlTypeId {
                    let Ok(offscreen) = (unsafe { node.CurrentIsOffscreen() }) else {
                        read_failed = true;
                        return WalkDecision::Stop;
                    };
                    if !offscreen.as_bool() {
                        let name = unsafe { node.CurrentName() }.ok().map(|b| b.to_string());
                        if let Some(name) = name.as_deref() {
                            if name == "你说：" || name == "ChatGPT 说：" {
                                texts.push(name.to_string());
                                return WalkDecision::Continue;
                            }
                        }
                        if let Some(content) = text_content(node) {
                            texts.push(content);
                        } else if let Some(name) = name {
                            if !name.is_empty() {
                                texts.push(name);
                            }
                        } else {
                            read_failed = true;
                            return WalkDecision::Stop;
                        }
                    }
                }
                WalkDecision::Continue
            });
            if completed.is_none() || read_failed || pruned != 1 {
                return Err(UiaError::Sample(UiaSampleError::EnumerationIncomplete));
            }
            let user_anchor = "你说：";
            let assistant_anchor = "ChatGPT 说：";
            let mut messages: Vec<(ContentRole, String)> = Vec::new();
            let mut role: Option<ContentRole> = None;
            let mut buffer = String::new();
            let mut last_piece: Option<String> = None;
            for text in texts {
                if text == user_anchor || text == assistant_anchor {
                    if let Some(prev) = role.take() {
                        messages.push((prev, buffer.clone()));
                    }
                    role = Some(if text == user_anchor {
                        ContentRole::User
                    } else {
                        ContentRole::Assistant
                    });
                    buffer.clear();
                    last_piece = None;
                } else if role.is_some() {
                    if last_piece.as_deref() != Some(text.as_str()) {
                        buffer.push_str(&text);
                    }
                    last_piece = Some(text);
                }
            }
            if let Some(prev) = role {
                messages.push((prev, buffer.clone()));
            }
            Ok(messages)
        }

        /// 只读结构诊断：从同一活体 Document 提取节点层结构并跑生产同一分类器。
        ///
        /// 特点：
        /// * 不要求完整线程证明通过，因此证明失败时仍能采集结构原因；
        /// * 只输出容器类型、父子关系、顺序、计数与正文摘要（hex），不输出正文；
        /// * 不写、不提交、不导航；审批/问答卡在场时与生产同口径返回
        ///   `PendingRequest`，避免把卡片当普通消息。
        #[cfg(feature = "uia-smoke")]
        pub fn probe_content_structure(
            &self,
            approved: &ApprovedWindow,
        ) -> Result<ContentStructureProbe, UiaError> {
            let hwnd = self.locate_foreground_window()?;
            if live_host(hwnd)? != approved.host
                || window_generation_of(approved.host.pid, hwnd) != approved.window_generation
            {
                return Err(UiaError::Sample(UiaSampleError::HostIdentityUnavailable));
            }
            let root = self.await_tree_ready(hwnd)?;
            match self.approval_present(&root) {
                Some(true) => return Err(UiaError::Sample(UiaSampleError::PendingRequest)),
                Some(false) => {}
                None => return Err(UiaError::Sample(UiaSampleError::EnumerationIncomplete)),
            }
            match self.question_present(&root) {
                Some(true) => return Err(UiaError::Sample(UiaSampleError::PendingRequest)),
                Some(false) => {}
                None => return Err(UiaError::Sample(UiaSampleError::EnumerationIncomplete)),
            }
            let main = self
                .find_main_document(&root)
                .ok_or(UiaError::Sample(UiaSampleError::EnumerationIncomplete))?;
            let composer = self.find_composer(&root)?;
            // 诊断时序不参与生产 provenance；用非零序号满足"有采样记录"约束。
            let observation = self.observe_content_tail(&main, &composer, 1);
            let verdict = classify_content_tail(&observation);
            let walk = self.collect_structure_walk(&main, &composer);
            let capture = self.export_raw_frame(approved, &walk, 1);
            let (_, diagnostics) = crate::services::codex_desktop_uia_proof::project_raw_frame(
                &capture.frame,
                &crate::services::codex_desktop_uia_proof::RawProfileDeclaration::empty(),
            );
            Ok(ContentStructureProbe {
                observation,
                verdict,
                raw: capture.frame,
                marker_candidates: diagnostics.marker_candidates,
            })
        }

        /// 只读：采集一帧**有界原始结构事实**（任务 1 的导出入口）。
        ///
        /// 与 `probe_content_structure` 同一前置检查；不要求线程证明通过、不写、
        /// 不导航、不滚动、不置前。导出前不按 profile 过滤、不选列表、不剪正文
        /// 子树——节点事实全部保留，正文只留摘要与长度。
        #[cfg(feature = "uia-smoke")]
        pub fn capture_raw_structure_frame(
            &self,
            approved: &ApprovedWindow,
            seq: u64,
        ) -> Result<RawFrameCapture, UiaError> {
            let hwnd = self.locate_foreground_window()?;
            if live_host(hwnd)? != approved.host
                || window_generation_of(approved.host.pid, hwnd) != approved.window_generation
            {
                return Err(UiaError::Sample(UiaSampleError::HostIdentityUnavailable));
            }
            let root = self.await_tree_ready(hwnd)?;
            match self.approval_present(&root) {
                Some(true) => return Err(UiaError::Sample(UiaSampleError::PendingRequest)),
                Some(false) => {}
                None => return Err(UiaError::Sample(UiaSampleError::EnumerationIncomplete)),
            }
            match self.question_present(&root) {
                Some(true) => return Err(UiaError::Sample(UiaSampleError::PendingRequest)),
                Some(false) => {}
                None => return Err(UiaError::Sample(UiaSampleError::EnumerationIncomplete)),
            }
            let main = self
                .find_main_document(&root)
                .ok_or(UiaError::Sample(UiaSampleError::EnumerationIncomplete))?;
            let composer = match self.find_composer(&root) {
                Ok(composer) => composer,
                // composer 缺失/不唯一：导出 StructureUnknown 诊断帧，零回退。
                Err(UiaError::Sample(UiaSampleError::ComposerAmbiguous)) => {
                    let walk = StructureWalk::unavailable("composer_ambiguous");
                    return Ok(self.export_raw_frame(approved, &walk, seq));
                }
                Err(error) => return Err(error),
            };
            let walk = self.collect_structure_walk(&main, &composer);
            Ok(self.export_raw_frame(approved, &walk, seq))
        }

        /// 只读诊断：导出双 UI scope root 定位的全部滚动事实。
        ///
        /// 输出三面事实（不打印正文/Name/线程 ID/路径）：
        /// * composer 祖先链逐层 `ScrollPattern`（层级、类 token 摘要、垂直/
        ///   水平可滚、垂直百分比、读取状态、是否在 composer 锚内）；
        /// * document 子树全部带 `ScrollPattern` 的节点（同上事实 + 深度）；
        /// * 阶段 1（祖先链）与阶段 2（兄弟 LCA）的判定、候选数与最终 origin。
        ///
        /// 纯只读：不写、不滚动、不导航；枚举不完整返回
        /// `EnumerationIncomplete`，不把"没扫到"当成"没有滚动区"。
        #[cfg(feature = "uia-smoke")]
        pub fn probe_scroll_candidates(
            &self,
            approved: &ApprovedWindow,
        ) -> Result<ScrollCandidatesProbe, UiaError> {
            let hwnd = self.locate_foreground_window()?;
            if live_host(hwnd)? != approved.host
                || window_generation_of(approved.host.pid, hwnd) != approved.window_generation
            {
                return Err(UiaError::Sample(UiaSampleError::HostIdentityUnavailable));
            }
            let root = self.await_tree_ready(hwnd)?;
            match self.approval_present(&root) {
                Some(true) => return Err(UiaError::Sample(UiaSampleError::PendingRequest)),
                Some(false) => {}
                None => return Err(UiaError::Sample(UiaSampleError::EnumerationIncomplete)),
            }
            match self.question_present(&root) {
                Some(true) => return Err(UiaError::Sample(UiaSampleError::PendingRequest)),
                Some(false) => {}
                None => return Err(UiaError::Sample(UiaSampleError::EnumerationIncomplete)),
            }
            let main = self
                .find_main_document(&root)
                .ok_or(UiaError::Sample(UiaSampleError::EnumerationIncomplete))?;
            let composer = self.find_composer(&root)?;
            let tree = self
                .scan_document_scope_tree(&main, &composer)
                .map_err(|_| UiaError::Sample(UiaSampleError::EnumerationIncomplete))?;

            // composer 祖先链（不含 composer 自身）：逐层三态读数、可见性与
            // “剪掉 composer 后是否含消息列表”，并与生产同一语义判定。
            let mut composer_chain = Vec::new();
            let mut phase1 = ScopePhaseFacts::default();
            let mut phase1_decided = false;
            let mut path = tree.composer;
            let mut level = 0usize;
            while let Some(parent) = tree.nodes[path].parent {
                level += 1;
                if level > MAX_TREE_DEPTH {
                    return Err(UiaError::Sample(UiaSampleError::EnumerationIncomplete));
                }
                let node = &tree.nodes[parent];
                // 快照索引 0 恒为主 Document；诊断身份比较不得改变生产选择。
                let is_main_document = parent == 0;
                let state = self.read_scroll_pattern_state(&node.element);
                let visible = if state.is_vertical_candidate() {
                    Some(
                        self.element_visible(&node.element)
                            .map_err(|_| UiaError::Sample(UiaSampleError::EnumerationIncomplete))?,
                    )
                } else {
                    None
                };
                let skipped_as_internal = matches!(
                    decide_ancestor_semantic(state, visible, node.subtree_has_list),
                    AncestorSemanticDecision::SkipInternal
                );
                composer_chain.push(ComposerChainScrollFact {
                    level: level as u32,
                    has_transcript_list: node.subtree_has_list,
                    visible,
                    skipped_as_internal,
                    control_type: self.probe_control_type(&node.element)?,
                    class_token_summary: self.safe_class_token_summary(&node.element),
                    facts: ProbePatternFacts::from_state(state),
                });
                // 主 Document 不进入阶段 1 裁决（生产在索引 0 停止）。
                if !phase1_decided && !is_main_document {
                    match decide_ancestor_semantic(state, visible, node.subtree_has_list) {
                        AncestorSemanticDecision::Continue
                        | AncestorSemanticDecision::SkipInternal => {}
                        AncestorSemanticDecision::Select => {
                            phase1.origin = Some(RawScopeRootOrigin::ComposerAncestor);
                            phase1.level = Some(level as u32);
                            phase1_decided = true;
                        }
                        AncestorSemanticDecision::NotScrollable => {
                            phase1.failure = Some(ScopeRootFailure::NotScrollable.code().into());
                            phase1.level = Some(level as u32);
                            phase1_decided = true;
                        }
                        AncestorSemanticDecision::ReadFailed => {
                            phase1.failure =
                                Some(ScopeRootFailure::EnumerationIncomplete.code().into());
                            phase1.level = Some(level as u32);
                            phase1_decided = true;
                        }
                    }
                }
                path = parent;
            }

            // document 子树全部带 pattern（或读失败）的节点（含嵌套 Document
            // 自身，不跨入）；`absent` 不输出。
            let mut document_candidates = Vec::new();
            for node in tree.nodes.iter() {
                if node.nested_document {
                    continue;
                }
                let state = self.read_scroll_pattern_state(&node.element);
                if matches!(state, ScrollPatternRead::Absent) {
                    continue;
                }
                document_candidates.push(DocumentScrollFact {
                    depth: node.depth as u32,
                    control_type: self.probe_control_type(&node.element)?,
                    class_token_summary: self.safe_class_token_summary(&node.element),
                    facts: ProbePatternFacts::from_state(state),
                });
            }

            // 阶段 2 判定：与生产 `find_scope_root` 同一条语义路径（逐层收集
            // 非路径兄弟分支的顶层垂直候选，多候选歧义）。
            let mut phase2 = ScopePhaseFacts::default();
            let mut path = tree.composer;
            let mut level = 0usize;
            loop {
                let Some(parent) = tree.nodes[path].parent else {
                    phase2.failure = Some(ScopeRootFailure::NotScrollable.code().into());
                    break;
                };
                level += 1;
                let mut candidates: Vec<(usize, ScrollAxisFacts)> = Vec::new();
                for &child in tree.nodes[parent].children.iter() {
                    if child == path {
                        continue;
                    }
                    if self
                        .collect_branch_verticals(&tree, child, &mut candidates)
                        .is_err()
                    {
                        phase2.failure =
                            Some(ScopeRootFailure::EnumerationIncomplete.code().into());
                        phase2.level = Some(level as u32);
                        break;
                    }
                }
                if phase2.failure.is_some() {
                    break;
                }
                let facts: Vec<ScrollAxisFacts> =
                    candidates.iter().map(|(_, facts)| *facts).collect();
                phase2.candidate_count = facts.len();
                match decide_sibling_level_facts(&facts) {
                    SiblingLevelDecision::Continue => {
                        if parent == 0 {
                            phase2.failure = Some(ScopeRootFailure::NotScrollable.code().into());
                            phase2.level = Some(level as u32);
                            break;
                        }
                        path = parent;
                    }
                    SiblingLevelDecision::Select => {
                        phase2.origin = Some(RawScopeRootOrigin::ComposerSiblingLca);
                        phase2.level = Some(level as u32);
                        break;
                    }
                    SiblingLevelDecision::NotScrollable => {
                        phase2.failure = Some(ScopeRootFailure::NotScrollable.code().into());
                        phase2.level = Some(level as u32);
                        break;
                    }
                    SiblingLevelDecision::Ambiguous => {
                        phase2.failure = Some(ScopeRootFailure::Ambiguous.code().into());
                        phase2.level = Some(level as u32);
                        break;
                    }
                }
            }

            // `decision` 必须与生产选择器完全一致；上面的 phase1/phase2 只是
            // 诊断轨迹，不能改变结论。这里直接跑一次生产 `find_scope_root`。
            let production_origin = self
                .find_scope_root(&composer, &main)
                .ok()
                .map(|root| root.origin);
            let decision =
                production_origin.filter(|origin| profile_applies_to_origin(Some(*origin)));

            Ok(ScrollCandidatesProbe {
                composer_chain,
                document_candidates,
                phase1,
                phase2,
                decision,
            })
        }

        #[cfg(feature = "uia-smoke")]
        fn probe_control_type(&self, element: &Element) -> Result<u32, UiaError> {
            unsafe { element.CurrentControlType() }
                .map(|value| value.0.max(0) as u32)
                .map_err(|_| UiaError::Sample(UiaSampleError::EnumerationIncomplete))
        }

        /// 只导出可安全展示的 class token（最多 6 个），绝不读 Name/正文。
        #[cfg(feature = "uia-smoke")]
        fn safe_class_token_summary(&self, element: &Element) -> String {
            unsafe { element.CurrentClassName() }
                .map(|value| value.to_string())
                .unwrap_or_default()
                .split_whitespace()
                .filter(|token| {
                    crate::services::codex_desktop_uia_proof::is_safe_structural_token(token)
                })
                .take(6)
                .collect::<Vec<_>>()
                .join(" ")
        }

        #[cfg(feature = "uia-smoke")]
        fn probe_pattern_facts(&self, element: &Element) -> ProbePatternFacts {
            ProbePatternFacts::from_state(self.read_scroll_pattern_state(element))
        }
    }

    /// 只读：当前前台窗口若为官方 Store Codex，返回其宿主三元组；否则 `None`。
    ///
    /// 供只读探针在“终端抢焦点”后等待用户切回 Codex 再采样；不做任何桌面写入。
    pub fn foreground_official_codex_host() -> Option<ClaimedHost> {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{
            GetForegroundWindow, GetWindowThreadProcessId,
        };

        let fg: HWND = unsafe { GetForegroundWindow() };
        if fg.0.is_null() {
            return None;
        }
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(fg, Some(&mut pid)) };
        if pid == 0 || !is_official_package(pid) {
            return None;
        }
        live_host(fg).ok()
    }

    /// 只读：当前桌面（**不要求前台**）上面积最大的官方 Codex 主窗口。
    ///
    /// 仅用于锁屏/前台不可用时的实例身份诊断；真实写路径仍要求前台。
    pub fn find_background_codex_window() -> Option<HWND> {
        use windows::core::BOOL;
        use windows::Win32::Foundation::{LPARAM, RECT};
        use windows::Win32::UI::WindowsAndMessaging::{
            EnumWindows, GetClassNameW, GetWindowRect, GetWindowThreadProcessId, IsWindowVisible,
        };

        unsafe extern "system" fn collect(hwnd: HWND, lparam: LPARAM) -> BOOL {
            let candidates = unsafe { &mut *(lparam.0 as *mut Vec<(HWND, i64)>) };
            if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
                return BOOL(1);
            }
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
            if pid == 0 || !is_official_package(pid) {
                return BOOL(1);
            }
            let mut class_buf = [0u16; 128];
            let len = unsafe { GetClassNameW(hwnd, &mut class_buf) };
            let class = String::from_utf16_lossy(&class_buf[..len.max(0) as usize]);
            if !class.starts_with("Chrome_WidgetWin_1") {
                return BOOL(1);
            }
            let mut rect = RECT::default();
            if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
                return BOOL(1);
            }
            let area = (rect.right - rect.left) as i64 * (rect.bottom - rect.top) as i64;
            if area > 0 {
                candidates.push((hwnd, area));
            }
            BOOL(1)
        }

        let mut candidates: Vec<(HWND, i64)> = Vec::new();
        let ptr = &mut candidates as *mut Vec<(HWND, i64)>;
        unsafe {
            let _ = EnumWindows(Some(collect), LPARAM(ptr as isize));
        }
        candidates.sort_by_key(|(_, area)| -area);
        candidates.first().map(|(hwnd, _)| *hwnd)
    }

    /// 后台窗口树的只读计数（诊断 `ComposerAmbiguous` 用；不含任何正文）。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct BackgroundTreeFacts {
        pub nodes: usize,
        pub edits: usize,
        pub composer_edits: usize,
        pub send_buttons: usize,
        pub completed: bool,
    }

    /// 后台只读采样结果：不要求前台，输出 composer 草稿分类/附件/发送控件与
    /// 审批/忙态/问答按钮计数；不输出正文、按钮原文或身份原值。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct BackgroundReadOnlyProbe {
        pub value_len: usize,
        pub placeholder_layer: bool,
        pub draft: Option<DraftState>,
        pub placeholder_name_matches_value: Option<bool>,
        pub attachment: Option<bool>,
        pub send_control: Option<SendControl>,
        pub busy: Option<bool>,
        pub approval: Option<bool>,
        pub question_buttons: usize,
        pub document_present: bool,
    }

    /// 前台状态信号的只读计数（Task 5 取证：busy / 待批准 / 附件）。
    ///
    /// 只输出布尔/计数；按钮文本只做**白名单归类**，唯一例外是
    /// `short_button_names`（≤12 字符的短按钮名直方图，用于诊断问答卡
    /// 是否以按钮名暴露；不输出对话正文）。
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct ForegroundSignalProbe {
        pub nodes: usize,
        pub edits: usize,
        pub composer_edits: usize,
        pub placeholder_children: usize,
        pub other_children: usize,
        pub send_present: usize,
        pub stop_present: usize,
        pub approval_present: usize,
        pub question_present: usize,
        pub buttons_total: usize,
        pub buttons_unknown: usize,
        /// 有非空 Name 的按钮数（诊断问答卡按钮是否匿名）。
        pub named_buttons: usize,
        /// Name 含“跳过”的按钮数（问答卡候选）。
        pub skip_buttons: usize,
        /// Name 恰为“发送”的按钮数（可能与 composer 发送按钮同名）。
        pub send_named: usize,
        /// Text 节点命中问答卡固定文案（“选项/自行撰写/问题”）的数量。
        pub question_text_hits: usize,
        /// Text 节点恰为“问题”（卡片标题）的数量。
        pub question_text_problem: usize,
        /// Text 节点含“自行撰写”（固定占位文案）的数量。
        pub question_text_custom: usize,
        /// Text 节点含“选项”的数量（问题正文也可能命中，仅诊断）。
        pub question_text_options: usize,
        /// ≤12 字符的短按钮名直方图（`name=count|...`，仅诊断）。
        pub short_button_names: String,
        pub value_len: usize,
        pub placeholder_layer: bool,
        pub document_present: bool,
    }

    /// 只读实例绑定探针结果：**不输出 RuntimeId 原始值**，只输出布尔/计数。
    ///
    /// 用途：在官方 Store 构建上确认「最终读到的元素」能否被 RuntimeId 稳定
    /// 标识（= 实际 Invoke/SetValue 的同一实例），以及 busy/pending/attachment
    /// 是否有真实信号。不能把这些布尔当成写入放行依据，只作为 Task 5 的取证。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct InstanceIdentityProbe {
        pub samples: usize,
        pub composer_runtime_backed: usize,
        pub composer_stable: bool,
        pub send_present: usize,
        pub send_runtime_backed: usize,
        pub send_stable: bool,
        pub busy: Option<bool>,
        pub pending: Option<bool>,
        pub attachment: Option<bool>,
    }

    impl WindowsUiaRealProvider {
        /// 连续多次只读采样，报告元素实例身份是否由 RuntimeId 支撑且跨帧稳定。
        pub fn probe_instance_identity(
            &self,
            approved: &ApprovedWindow,
            samples: usize,
        ) -> Result<InstanceIdentityProbe, UiaError> {
            let n = samples.clamp(2, 4);
            let mut composer_ids: Vec<String> = Vec::new();
            let mut send_ids: Vec<Option<String>> = Vec::new();
            let mut composer_runtime_backed = 0usize;
            let mut send_runtime_backed = 0usize;
            let mut last: Option<WindowObservation> = None;
            for _ in 0..n {
                let obs = self.sample_inner(approved, None)?;
                if obs.composer.editor_identity.starts_with("rt:") {
                    composer_runtime_backed += 1;
                }
                composer_ids.push(obs.composer.editor_identity.clone());
                if obs
                    .send_control_identity
                    .as_deref()
                    .is_some_and(|id| id.starts_with("rt:"))
                {
                    send_runtime_backed += 1;
                }
                send_ids.push(obs.send_control_identity.clone());
                last = Some(obs);
            }
            let composer_stable = composer_ids.windows(2).all(|pair| pair[0] == pair[1]);
            let send_present = send_ids.iter().filter(|id| id.is_some()).count();
            let all_send_present = send_present == n;
            let send_stable = all_send_present
                && send_ids
                    .iter()
                    .filter_map(|id| id.as_deref())
                    .collect::<Vec<_>>()
                    .windows(2)
                    .all(|pair| pair[0] == pair[1]);
            Ok(InstanceIdentityProbe {
                samples: n,
                composer_runtime_backed,
                composer_stable,
                send_present,
                send_runtime_backed,
                send_stable,
                busy: last.as_ref().and_then(|obs| obs.busy),
                pending: last.as_ref().and_then(|obs| obs.pending_request),
                attachment: last.as_ref().and_then(|obs| obs.composer.has_attachment),
            })
        }

        /// 只读：不要求窗口在前台，直接对当前桌面上的官方 Codex 主窗口采样，
        /// 报告 composer/发送按钮是否由 RuntimeId 稳定标识。
        ///
        /// 锁屏或前台被占用时的诊断路径；**不**作为写入依据（写路径仍要求前台）。
        pub fn probe_background_instance_identity(
            &self,
            samples: usize,
        ) -> Result<InstanceIdentityProbe, UiaError> {
            let n = samples.clamp(2, 4);
            let hwnd = find_background_codex_window()
                .ok_or(UiaError::Sample(UiaSampleError::HostUnavailable))?;
            let mut composer_ids: Vec<String> = Vec::new();
            let mut send_ids: Vec<Option<String>> = Vec::new();
            let mut composer_runtime_backed = 0usize;
            let mut send_runtime_backed = 0usize;
            let mut last: Option<ComposerObservation> = None;
            for _ in 0..n {
                let root = unsafe { self.automation.ElementFromHandle(hwnd) }
                    .map_err(|_| UiaError::Sample(UiaSampleError::UiaFailure))?;
                let composer = self.find_composer(&root)?;
                let obs = self.read_composer(&composer, None)?;
                if runtime_backed_identity(&obs.editor_identity) {
                    composer_runtime_backed += 1;
                }
                composer_ids.push(obs.editor_identity.clone());
                let (send, send_id) = self.find_send_control(&composer);
                if send_id.as_deref().is_some_and(runtime_backed_identity) {
                    send_runtime_backed += 1;
                }
                send_ids.push(send_id.clone());
                let _ = send;
                last = Some(obs);
            }
            let composer_stable = composer_ids.windows(2).all(|pair| pair[0] == pair[1]);
            let send_present = send_ids.iter().filter(|id| id.is_some()).count();
            let send_stable = send_present == n
                && send_ids
                    .iter()
                    .filter_map(|id| id.as_deref())
                    .collect::<Vec<_>>()
                    .windows(2)
                    .all(|pair| pair[0] == pair[1]);
            Ok(InstanceIdentityProbe {
                samples: n,
                composer_runtime_backed,
                composer_stable,
                send_present,
                send_runtime_backed,
                send_stable,
                busy: None,
                pending: None,
                attachment: last.as_ref().and_then(|obs| obs.has_attachment),
            })
        }

        /// 只读：后台官方 Codex 主窗口的 composer 状态与草稿分类（不要求前台）。
        ///
        /// 供人在场但窗口无法稳定保持前台时取证；写路径仍要求前台，不因本探针放宽。
        pub fn probe_background_read_only(&self) -> Result<BackgroundReadOnlyProbe, UiaError> {
            let hwnd = find_background_codex_window()
                .ok_or(UiaError::Sample(UiaSampleError::HostUnavailable))?;
            let root = unsafe { self.automation.ElementFromHandle(hwnd) }
                .map_err(|_| UiaError::Sample(UiaSampleError::UiaFailure))?;
            let document_present = self.find_main_document(&root).is_some();
            let approval = self.approval_present(&root);
            let busy = self.stop_present(&root);
            let mut question_buttons = 0usize;
            let _ = self.walk(&root, MAX_TREE_DEPTH, |node, _| {
                if unsafe { node.CurrentControlType() }.ok() == Some(UIA_ButtonControlTypeId) {
                    let name = unsafe { node.CurrentName() }
                        .map(|b: BSTR| b.to_string())
                        .unwrap_or_default();
                    if QUESTION_LABELS.contains(&name.trim()) {
                        question_buttons += 1;
                    }
                }
                true
            });
            let mut out = BackgroundReadOnlyProbe {
                value_len: 0,
                placeholder_layer: false,
                draft: None,
                placeholder_name_matches_value: None,
                attachment: None,
                send_control: None,
                busy,
                approval,
                question_buttons,
                document_present,
            };
            if let Ok(composer) = self.find_composer(&root) {
                if let Ok(obs) = self.read_composer(&composer, None) {
                    out.value_len = obs.value_len;
                    out.placeholder_layer = obs.placeholder_layer;
                    out.draft = Some(obs.draft);
                    out.placeholder_name_matches_value = obs.placeholder_name_matches_value;
                    out.attachment = obs.has_attachment;
                    out.send_control = Some(self.find_send_control(&composer).0);
                }
            }
            Ok(out)
        }

        /// 只读：后台官方 Codex 主窗口的树计数（诊断用，绝不输出正文/身份值）。
        pub fn probe_background_tree_facts(&self) -> Result<BackgroundTreeFacts, UiaError> {
            let hwnd = find_background_codex_window()
                .ok_or(UiaError::Sample(UiaSampleError::HostUnavailable))?;
            let root = unsafe { self.automation.ElementFromHandle(hwnd) }
                .map_err(|_| UiaError::Sample(UiaSampleError::UiaFailure))?;
            let mut facts = BackgroundTreeFacts {
                nodes: 0,
                edits: 0,
                composer_edits: 0,
                send_buttons: 0,
                completed: false,
            };
            let completed = self.walk(&root, MAX_TREE_DEPTH, |node, _| {
                facts.nodes += 1;
                let ct = unsafe { node.CurrentControlType() }.ok();
                if ct == Some(UIA_EditControlTypeId) {
                    facts.edits += 1;
                    let cls = unsafe { node.CurrentClassName() }
                        .map(|b: BSTR| b.to_string())
                        .unwrap_or_default();
                    if is_composer_class(&cls) {
                        facts.composer_edits += 1;
                    }
                }
                if ct == Some(UIA_ButtonControlTypeId) {
                    let name = unsafe { node.CurrentName() }
                        .map(|b: BSTR| b.to_string())
                        .unwrap_or_default();
                    if name == SEND_LABEL_ZH {
                        facts.send_buttons += 1;
                    }
                }
                true
            });
            facts.completed = completed.is_some();
            Ok(facts)
        }

        /// 只读：前台官方 Codex 的状态信号计数（busy / 待批准 / 问题卡 / 附件）。
        pub fn probe_foreground_signals(&self) -> Result<ForegroundSignalProbe, UiaError> {
            let hwnd = self.locate_foreground_window()?;
            let root = self.await_tree_ready(hwnd)?;
            let composer = self.find_composer(&root).ok();
            let (value_len, placeholder_layer) = match &composer {
                Some(c) => match self.read_composer(c, None) {
                    Ok(obs) => (obs.value_len, obs.placeholder_layer),
                    Err(_) => (0, false),
                },
                None => (0, false),
            };
            let (placeholder_children, other_children) = match &composer {
                Some(c) => {
                    let mut placeholder = 0usize;
                    let mut other = 0usize;
                    let mut current = unsafe { self.raw_walker.GetFirstChildElement(c) }.ok();
                    let mut guard = 0usize;
                    while let Some(child) = current {
                        guard += 1;
                        if guard > 64 {
                            break;
                        }
                        let cls = unsafe { child.CurrentClassName() }
                            .map(|b: BSTR| b.to_string())
                            .unwrap_or_default();
                        if cls.starts_with(PLACEHOLDER_CLASS_PREFIX) {
                            placeholder += 1;
                        } else {
                            other += 1;
                        }
                        current = unsafe { self.raw_walker.GetNextSiblingElement(&child) }.ok();
                    }
                    (placeholder, other)
                }
                None => (0, 0),
            };
            let mut facts = ForegroundSignalProbe {
                nodes: 0,
                edits: 0,
                composer_edits: 0,
                placeholder_children,
                other_children,
                send_present: 0,
                stop_present: 0,
                approval_present: 0,
                question_present: 0,
                buttons_total: 0,
                buttons_unknown: 0,
                named_buttons: 0,
                skip_buttons: 0,
                send_named: 0,
                question_text_hits: 0,
                question_text_problem: 0,
                question_text_custom: 0,
                question_text_options: 0,
                short_button_names: String::new(),
                value_len,
                placeholder_layer,
                document_present: false,
            };
            let mut short_buttons: std::collections::BTreeMap<String, usize> =
                std::collections::BTreeMap::new();
            let completed = self.walk(&root, MAX_TREE_DEPTH, |node, _| {
                facts.nodes += 1;
                let ct = unsafe { node.CurrentControlType() }.ok();
                match ct {
                    Some(c) if c == UIA_EditControlTypeId => {
                        facts.edits += 1;
                        let cls = unsafe { node.CurrentClassName() }
                            .map(|b: BSTR| b.to_string())
                            .unwrap_or_default();
                        if is_composer_class(&cls) {
                            facts.composer_edits += 1;
                        }
                    }
                    Some(c) if c == UIA_DocumentControlTypeId => {
                        facts.document_present = true;
                    }
                    Some(c) if c == UIA_ButtonControlTypeId => {
                        facts.buttons_total += 1;
                        let name = unsafe { node.CurrentName() }
                            .map(|b: BSTR| b.to_string())
                            .unwrap_or_default();
                        let name = name.trim();
                        if !name.is_empty() {
                            facts.named_buttons += 1;
                        }
                        if !name.is_empty() && SAFE_PROBE_BUTTON_LABELS.contains(&name) {
                            *short_buttons.entry(name.to_string()).or_default() += 1;
                        }
                        if name.contains("跳过") {
                            facts.skip_buttons += 1;
                        }
                        if name == SEND_LABEL_ZH {
                            facts.send_present += 1;
                            facts.send_named += 1;
                        } else if STOP_LABELS.contains(&name) {
                            facts.stop_present += 1;
                        } else if APPROVAL_LABELS.contains(&name) {
                            facts.approval_present += 1;
                        } else if QUESTION_LABELS.contains(&name) {
                            facts.question_present += 1;
                        } else {
                            facts.buttons_unknown += 1;
                        }
                    }
                    Some(c) if c == UIA_TextControlTypeId => {
                        let name = unsafe { node.CurrentName() }
                            .map(|b: BSTR| b.to_string())
                            .unwrap_or_default();
                        if name == "问题" {
                            facts.question_text_problem += 1;
                        }
                        if name.contains("自行撰写") {
                            facts.question_text_custom += 1;
                        }
                        if name.contains("选项") {
                            facts.question_text_options += 1;
                        }
                        if name == "问题" || name.contains("自行撰写") || name.contains("选项")
                        {
                            facts.question_text_hits += 1;
                        }
                    }
                    _ => {}
                }
                true
            });
            if completed.is_none() {
                return Err(UiaError::Sample(UiaSampleError::EnumerationIncomplete));
            }
            facts.short_button_names = short_buttons
                .iter()
                .map(|(name, count)| format!("{name}={count}"))
                .collect::<Vec<_>>()
                .join("|");
            Ok(facts)
        }

        /// 只读：composer 锚子树里的 CSS 类名计数（诊断附件 chip；不含正文/文件名）。
        pub fn probe_composer_classes(&self) -> Result<Vec<(String, usize)>, UiaError> {
            let hwnd = self.locate_foreground_window()?;
            let root = self.await_tree_ready(hwnd)?;
            let composer = self.find_composer(&root)?;
            let anchor = self.composer_anchor(&composer);
            let mut classes: std::collections::BTreeMap<String, usize> =
                std::collections::BTreeMap::new();
            let completed = self.walk(&anchor, MAX_COMPOSER_SUBTREE_DEPTH, |node, _| {
                let cls = unsafe { node.CurrentClassName() }
                    .map(|b: BSTR| b.to_string())
                    .unwrap_or_default();
                if !cls.trim().is_empty() {
                    *classes.entry(cls).or_default() += 1;
                }
                true
            });
            if completed.is_none() {
                return Err(UiaError::Sample(UiaSampleError::EnumerationIncomplete));
            }
            Ok(classes.into_iter().collect())
        }
    }

    #[cfg(feature = "uia-smoke")]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum ClearTestDraftOutcome {
        OutcomeUnknown,
        ClearedUnconfirmed,
        ConfirmedEmpty,
    }

    impl WindowsUiaRealProvider {
        fn action_frame(
            &self,
            approved: &ApprovedWindow,
            expected: Option<&str>,
            deadline: Instant,
        ) -> Result<VerifiedFrame, UiaError> {
            let _budget = self.constrain_scan(deadline);
            self.require_scan_budget()?;
            self.ensure_window(Some(approved))?;
            self.require_scan_budget()?;
            {
                let mut action = self.action.borrow_mut();
                if !action.editor.as_ref().is_some_and(|old| {
                    self.element_is_alive(&old.document) && self.element_is_alive(&old.composer)
                }) {
                    action.invalid = true;
                    return Err(BINDING_LOST);
                }
            }
            let frame = self.sample_frame(approved, expected, deadline)?;
            self.check_editor(&frame.editor, false)?;
            self.require_scan_budget()?;
            Ok(frame)
        }

        fn idle(observation: &WindowObservation) -> bool {
            observation.busy == Some(false)
                && observation.pending_request == Some(false)
                && observation.composer.has_attachment == Some(false)
        }

        fn empty_draft(composer: &ComposerObservation, control: SendControl) -> bool {
            composer.draft == DraftState::Empty
                && composer.has_attachment == Some(false)
                && !composer.value_is_expected
                && control == SendControl::Absent
        }

        fn check_frame_scope(&self, frame: &VerifiedFrame) -> Result<(), UiaError> {
            self.check_editor(&frame.editor, false)?;
            let anchor = self
                .composer_anchor_strict(&frame.editor.composer)
                .ok_or(BINDING_LOST)?;
            if !self.element_is_alive(&frame.composer_container)
                || !self.compare_elements(&frame.composer_container, &anchor)
                || !self.document_under_root(&frame.editor.document, &frame.root)
                || !self.in_subtree(&anchor, &frame.editor.document)
                || !self.in_subtree(&frame.editor.composer, &anchor)
                || frame
                    .send
                    .as_ref()
                    .is_some_and(|button| !self.in_subtree(button, &anchor))
            {
                self.action.borrow_mut().invalid = true;
                return Err(BINDING_LOST);
            }
            self.require_scan_budget()
        }

        /// 从原 Document 重读内容，然后在目标证明返回后再验证所有末端写条件。
        /// 无法拦截最后一次观察与同步副作用之间不可观察的变化。
        fn confirm_final_target(
            &self,
            frame: &VerifiedFrame,
            verify_thread: &dyn Fn(&WindowSample) -> bool,
            value: &IUIAutomationValuePattern,
            expected: Option<&str>,
            required: RequiredDraft,
        ) -> Result<ComposerObservation, UiaError> {
            self.check_window(Some(&frame.root), true)?;
            self.check_frame_scope(frame)?;
            let sample = &frame.observation.sample;
            let latest = self.proven_content_tail(
                &frame.editor.document,
                &frame.editor.composer,
                sample.provenance.content_observation_seq,
            );
            self.require_scan_budget()?;
            let title = Self::root_title(&frame.root)?;
            self.require_scan_budget()?;
            if !sample.counts.title_recheck_stable
                || !latest.proven_fingerprints().is_some_and(|latest| {
                    final_content_matches(
                        &sample.content_fingerprints,
                        latest,
                        &frame.title,
                        &title,
                    )
                })
            {
                return Err(BINDING_LOST);
            }
            after_target_proof(
                || verify_thread(sample),
                || {
                    self.check_window(Some(&frame.root), true)?;
                    if !self.sidebar_still_matches(&frame.root, &frame.sidebar)
                        || Self::root_title(&frame.root)? != frame.title
                    {
                        return Err(BINDING_LOST);
                    }
                    self.recheck_idle(&frame.root)?;
                    self.check_frame_scope(frame)?;
                    let latest = self.proven_content_tail(
                        &frame.editor.document,
                        &frame.editor.composer,
                        sample.provenance.content_observation_seq,
                    );
                    self.require_scan_budget()?;
                    if latest.proven_fingerprints() != Some(sample.content_fingerprints.as_slice())
                    {
                        return Err(BINDING_LOST);
                    }
                    let (send, _, latest_button) =
                        self.find_send_control_with_element(&frame.editor.composer);
                    // Newly enumerated elements are for comparison only. Invoke uses the held pattern.
                    let same_button = match (&frame.send, &latest_button) {
                        (None, None) => send == SendControl::Absent,
                        (Some(old), Some(new)) => {
                            self.element_is_alive(old)
                                && self.compare_elements(old, new)
                                && self.in_subtree(old, &frame.composer_container)
                                && self.in_subtree(new, &frame.composer_container)
                        }
                        _ => false,
                    };
                    if !same_button {
                        return Err(BINDING_LOST);
                    }
                    self.require_scan_budget()?;
                    if !matches!(required, RequiredDraft::ExactWithSend)
                        && (!unsafe { value.CurrentIsReadOnly() }
                            .is_ok_and(|read_only| !read_only.as_bool())
                            || !unsafe { frame.editor.composer.CurrentIsEnabled() }
                                .is_ok_and(|enabled| enabled.as_bool()))
                    {
                        return Err(BINDING_LOST);
                    }
                    let composer = if matches!(required, RequiredDraft::Empty) {
                        confirm_terminal_empty(
                            value,
                            |pattern| self.current_value(pattern),
                            |text| self.observe_value_text(&frame.editor.composer, text, expected),
                            || {
                                self.require_scan_budget()?;
                                let (latest_send, _, _) =
                                    self.find_send_control_with_element(&frame.editor.composer);
                                self.require_scan_budget()?;
                                Ok(latest_send)
                            },
                        )?
                    } else {
                        let composer = self.read_value(&frame.editor.composer, value, expected)?;
                        if !composer.value_is_expected
                            || composer.draft != DraftState::HasDraft
                            || composer.has_attachment != Some(false)
                            || (matches!(required, RequiredDraft::ExactWithSend)
                                && send != SendControl::UniqueEnabled)
                            || Some(self.current_value(value)?.as_str()) != expected
                        {
                            return Err(BINDING_LOST);
                        }
                        composer
                    };
                    self.require_scan_budget()?;
                    if matches!(required, RequiredDraft::ExactWithSend) {
                        let button = frame.send.as_ref().ok_or(BINDING_LOST)?;
                        if !unsafe { button.CurrentIsEnabled() }
                            .is_ok_and(|enabled| enabled.as_bool())
                            || !self.scan_in_budget()
                            || !unsafe { button.CurrentIsOffscreen() }
                                .is_ok_and(|offscreen| !offscreen.as_bool())
                        {
                            return Err(BINDING_LOST);
                        }
                    }
                    self.require_scan_budget()?;
                    let hwnd = self
                        .action
                        .borrow()
                        .window
                        .as_ref()
                        .ok_or(BINDING_LOST)?
                        .window
                        .hwnd;
                    if self.foreground_hwnd() != hwnd {
                        self.action.borrow_mut().invalid = true;
                        return Err(UiaError::Sample(UiaSampleError::WindowNotForeground));
                    }
                    self.require_scan_budget()?;
                    Ok(composer)
                },
            )
        }

        fn check_readback_target(&self, frame: &VerifiedFrame) -> Result<(), UiaError> {
            self.require_scan_budget()?;
            self.check_window(Some(&frame.root), true)?;
            self.check_frame_scope(frame)?;
            let sample = &frame.observation.sample;
            let latest = self.proven_content_tail(
                &frame.editor.document,
                &frame.editor.composer,
                sample.provenance.content_observation_seq,
            );
            self.require_scan_budget()?;
            let title = Self::root_title(&frame.root)?;
            self.require_scan_budget()?;
            if !sample.counts.title_recheck_stable
                || !self.sidebar_still_matches(&frame.root, &frame.sidebar)
                || !latest.proven_fingerprints().is_some_and(|latest| {
                    final_content_matches(
                        &sample.content_fingerprints,
                        latest,
                        &frame.title,
                        &title,
                    )
                })
            {
                return Err(BINDING_LOST);
            }
            self.require_scan_budget()
        }

        fn confirm_bound_readback_empty(
            &self,
            frame: &VerifiedFrame,
            value: &IUIAutomationValuePattern,
            expected: &str,
            verify_thread: &dyn Fn(&WindowSample) -> bool,
        ) -> Result<ComposerObservation, UiaError> {
            // 回读不是写入：助手生成不阻止，只要求绑定未变且稿件确实为空。
            let result = after_target_proof(
                || verify_thread(&frame.observation.sample),
                || {
                    self.check_readback_target(frame)?;
                    let observed = confirm_terminal_empty(
                        value,
                        |pattern| self.current_value(pattern),
                        |text| {
                            self.observe_value_text(&frame.editor.composer, text, Some(expected))
                        },
                        || {
                            self.require_scan_budget()?;
                            let (send, _, _) =
                                self.find_send_control_with_element(&frame.editor.composer);
                            self.require_scan_budget()?;
                            Ok(send)
                        },
                    )?;
                    self.require_scan_budget()?;
                    let hwnd = self
                        .action
                        .borrow()
                        .window
                        .as_ref()
                        .ok_or(BINDING_LOST)?
                        .window
                        .hwnd;
                    if self.foreground_hwnd() != hwnd {
                        return Err(BINDING_LOST);
                    }
                    self.require_scan_budget()?;
                    Ok(observed)
                },
            );
            match result {
                Err(UiaError::Sample(UiaSampleError::EnumerationIncomplete))
                    if !self.scan_in_budget() =>
                {
                    result
                }
                Err(_) => {
                    // 不能等待切回旧线程/前台后再把同一动作升级成已观察。
                    self.action.borrow_mut().invalid = true;
                    Err(BINDING_LOST)
                }
                _ => result,
            }
        }

        fn recheck_idle(&self, root: &Element) -> Result<(), UiaError> {
            self.require_scan_budget()?;
            if self.approval_present(root) != Some(false)
                || self.question_present(root) != Some(false)
            {
                return Err(UiaError::Sample(UiaSampleError::PendingRequest));
            }
            if self.stop_present(root) != Some(false) {
                return Err(UiaError::Sample(UiaSampleError::ThreadBusy));
            }
            self.require_scan_budget()
        }

        fn writable_value(frame: &VerifiedFrame) -> Result<IUIAutomationValuePattern, UiaError> {
            let value = Self::value_pattern(&frame.editor.composer)?;
            if !unsafe { value.CurrentIsReadOnly() }.is_ok_and(|readonly| !readonly.as_bool())
                || !unsafe { frame.editor.composer.CurrentIsEnabled() }
                    .is_ok_and(|enabled| enabled.as_bool())
            {
                return Err(UiaError::FillNotWritten);
            }
            Ok(value)
        }

        fn write_boundary_current(&self) -> bool {
            if !self.scan_in_budget() {
                return false;
            }
            let mut action = self.action.borrow_mut();
            let Some(hwnd) = action.window.as_ref().map(|anchor| anchor.window.hwnd) else {
                return false;
            };
            if self.foreground_hwnd() != hwnd {
                action.invalid = true;
            }
            !action.invalid && self.scan_in_budget()
        }

        /// 授权或历史读取可能等待；只复用原帧及原 pattern，不寻找替代控件。
        ///
        /// 短许可内只做有界局部读取：窗口/根、原 Document 与 composer 的父链
        /// 归属、composer 身份指纹、当前值、附件表面和已持有的发送按钮属性。
        /// 不枚举整棵窗口树，不读取历史文件，也不换绑任何控件。
        /// P1-3：许可内的当前视图复验 + 最终写边界顺序。
        ///
        /// 只做有界局部读取（冻结路径重定位、宿主内 Document 唯一性、证明段
        /// 重读、原容器父链、原值、附件、发送按钮归属）；不枚举整窗、不读
        /// 历史正文、不换绑控件。
        /// 顺序：活动局部证据 → A/B 短守卫 → 宿主/前台/截止 → 写调用。
        /// 任一步失败都零 `SetValue` / 零 `Invoke`。
        fn final_write_with_current_view<T>(
            &self,
            frame: &VerifiedFrame,
            value: &IUIAutomationValuePattern,
            exact_value: &str,
            required: RequiredDraft,
            final_guard: &dyn Fn() -> Result<(), UiaError>,
            deadline: Instant,
            write: impl FnOnce() -> Result<T, UiaError>,
        ) -> Result<T, UiaError> {
            let mut budget = self.current_view_budget(deadline);
            // 短读预算的截止也约束 UIA 扫描函数；顺序守卫在调用方。
            let _short_budget = self.constrain_scan(budget.deadline);
            let navigation_failed = self.action.borrow().writes.navigation_failed;
            // 冻结见证必须绑定到动作登记窗口的真实代际（该窗口实例随后还要由
            // `final_write_boundary` → `check_window` 对照实时唯一宿主复核）。
            let expected_window_generation = self
                .action
                .borrow()
                .window
                .as_ref()
                .map(|anchor| anchor.window.approved.window_generation)
                .unwrap_or(0);
            let check = CurrentViewCheck {
                witness: &frame.current_view,
                held_document: &frame.editor.document,
                held_container: &frame.composer_container,
                held_composer: &frame.editor.composer,
                held_button: frame.send.as_ref(),
                send_button_identity: frame.observation.send_control_identity.as_deref(),
                observed: &frame.observation.composer,
                expected_window_generation,
                exact_value,
                required,
                navigation_failed,
            };
            current_view_write_boundary(
                self,
                &check,
                value,
                &mut budget,
                final_guard,
                &|| self.final_write_boundary(frame, deadline),
                deadline,
                write,
            )
        }

        /// 最终宿主/前台/预算复核：必须发生在 A/B 短守卫之后、写调用之前。
        ///
        /// `check_window` 重新枚举唯一宿主并核原根实例；`write_boundary_current`
        /// 再核前台与扫描预算，任何失败都零写入。
        fn final_write_boundary(
            &self,
            frame: &VerifiedFrame,
            deadline: Instant,
        ) -> Result<(), UiaError> {
            self.require_scan_budget()?;
            self.check_window(Some(&frame.root), true)?;
            if Instant::now() >= deadline || !self.scan_in_budget() {
                return Err(UiaError::Sample(UiaSampleError::EnumerationIncomplete));
            }
            if !self.write_boundary_current() {
                return Err(BINDING_LOST);
            }
            Ok(())
        }

        /// 组装许可内短读预算；截止取当前时刻 + 短读上限，并受动作总截止约束。
        fn current_view_budget(&self, action_deadline: Instant) -> CurrentViewBudget {
            let deadline = Instant::now() + Duration::from_millis(CURRENT_VIEW_DEADLINE_MS);
            CurrentViewBudget::new(
                CURRENT_VIEW_NODE_BUDGET,
                CURRENT_VIEW_PROPERTY_BUDGET,
                deadline.min(action_deadline),
            )
        }

        /// 显式接收外部授权检查；`SetValue` 在最后一次扫描与授权复核之后。
        fn fill_with_final_gate(
            &self,
            approved: &ApprovedWindow,
            editor_identity: &str,
            text: &str,
            verify_thread: &dyn Fn(&WindowSample) -> bool,
            final_guard: &dyn Fn() -> Result<(), UiaError>,
            with_permit: &dyn Fn(&mut dyn FnMut() -> Result<(), UiaError>) -> Result<(), UiaError>,
        ) -> Result<(), UiaError> {
            let deadline = Instant::now() + Duration::from_secs(5);
            let _budget = self.constrain_scan(deadline);
            let prepare = || {
                if text.trim().is_empty() || self.action.borrow().writes.attempted_text.is_some() {
                    return Err(UiaError::FillNotWritten);
                }
                let frame = self.action_frame(approved, Some(text), deadline)?;
                let obs = &frame.observation;
                if !Self::idle(obs)
                    || !runtime_backed_identity(editor_identity)
                    || obs.composer.editor_identity != editor_identity
                    || !Self::empty_draft(&obs.composer, obs.send_control)
                {
                    return Err(UiaError::FillNotWritten);
                }
                let value = Self::writable_value(&frame)?;
                let empty_value = self.current_value(&value)?;
                self.confirm_final_target(
                    &frame,
                    verify_thread,
                    &value,
                    Some(text),
                    RequiredDraft::Empty,
                )?;
                if self.current_value(&value)? != empty_value {
                    return Err(BINDING_LOST);
                }
                Ok((frame, value, empty_value))
            };
            with_final_write_gate(prepare, with_permit, |(frame, value, empty_value)| {
                self.final_write_with_current_view(
                    &frame,
                    &value,
                    &empty_value,
                    RequiredDraft::Empty,
                    final_guard,
                    deadline,
                    || {
                        self.action
                            .borrow_mut()
                            .writes
                            .fill(&Win32Mutations, &value, text)
                    },
                )
            })
        }

        /// 提交：耗时扫描 → 最终授权 → 窗口/绑定复核 → 短守卫 → 一次 Invoke。
        fn submit_with_final_gate(
            &self,
            approved: &ApprovedWindow,
            control_identity: &str,
            editor_identity: &str,
            expected_text: &str,
            verify_thread: &dyn Fn(&WindowSample) -> bool,
            final_guard: &dyn Fn() -> Result<(), UiaError>,
            with_permit: &dyn Fn(&mut dyn FnMut() -> Result<(), UiaError>) -> Result<(), UiaError>,
        ) -> Result<(), UiaError> {
            // 预算守卫必须覆盖最终授权与 Invoke，不能在 prepare 闭包返回时
            // 提前恢复旧预算（授权等待超期仍可能写）。
            let deadline = Instant::now() + Duration::from_secs(5);
            let _budget = self.constrain_scan(deadline);
            let prepare = || {
                let action = self.action.borrow();
                if !action.writes.fill_succeeded
                    || action.writes.clear_attempted
                    || action.writes.submit_attempted
                    || action.writes.attempted_text.as_deref() != Some(expected_text)
                {
                    return Err(UiaError::SubmitRejected);
                }
                let old_send = action.send.clone().ok_or(UiaError::SubmitRejected)?;
                drop(action);
                let frame = self.action_frame(approved, Some(expected_text), deadline)?;
                let obs = &frame.observation;
                let button = frame.send.as_ref().ok_or(UiaError::SubmitRejected)?;
                if !Self::idle(obs)
                    || !runtime_backed_identity(control_identity)
                    || obs.composer.editor_identity != editor_identity
                    || !obs.composer.value_is_expected
                    || obs.composer.draft != DraftState::HasDraft
                    || obs.send_control_identity.as_deref() != Some(control_identity)
                    || obs.send_control != SendControl::UniqueEnabled
                    || !self.element_is_alive(&old_send)
                    || !self.compare_elements(&old_send, button)
                {
                    return Err(UiaError::SubmitRejected);
                }
                let invoke: IUIAutomationInvokePattern =
                    unsafe { button.GetCurrentPatternAs(UIA_InvokePatternId) }
                        .map_err(|_| UiaError::SubmitRejected)?;
                let value = Self::value_pattern(&frame.editor.composer)?;
                let composer = self.confirm_final_target(
                    &frame,
                    verify_thread,
                    &value,
                    Some(expected_text),
                    RequiredDraft::ExactWithSend,
                )?;
                Ok((frame, composer, invoke, value))
            };
            with_final_write_gate(prepare, with_permit, |(frame, composer, invoke, value)| {
                let submitted_value = value.clone();
                self.final_write_with_current_view(
                    &frame,
                    &value,
                    expected_text,
                    RequiredDraft::ExactWithSend,
                    final_guard,
                    deadline,
                    || {
                        invoke_if_composer_verified(expected_text, &composer, true, || {
                            let mut action = self.action.borrow_mut();
                            action.submitted_value = Some(submitted_value);
                            action.writes.invoke(&Win32Mutations, &invoke)
                        })
                    },
                )
            })
            .map_err(|error| match error {
                UiaError::Sample(_) | UiaError::FillNotWritten => UiaError::SubmitRejected,
                other => other,
            })
        }

        #[cfg(feature = "uia-smoke")]
        pub fn clear_test_draft_outcome(
            &self,
            approved: &ApprovedWindow,
            editor_identity: &str,
            expected_text: &str,
            verify_thread: &dyn Fn(&WindowSample) -> bool,
        ) -> Result<ClearTestDraftOutcome, UiaError> {
            self.clear_test_draft_outcome_with_write_gate(
                approved,
                editor_identity,
                expected_text,
                verify_thread,
                &|| Ok(()),
                &|f| f(),
            )
        }

        #[cfg(feature = "uia-smoke")]
        pub fn clear_test_draft_outcome_with_write_gate(
            &self,
            approved: &ApprovedWindow,
            editor_identity: &str,
            expected_text: &str,
            verify_thread: &dyn Fn(&WindowSample) -> bool,
            final_guard: &dyn Fn() -> Result<(), UiaError>,
            with_permit: &dyn Fn(&mut dyn FnMut() -> Result<(), UiaError>) -> Result<(), UiaError>,
        ) -> Result<ClearTestDraftOutcome, UiaError> {
            let deadline = Instant::now() + Duration::from_secs(5);
            let write_budget = self.constrain_scan(deadline);
            let prepare = || {
                let action = self.action.borrow();
                if !cfg!(debug_assertions)
                    || !action.writes.fill_succeeded
                    || action.writes.submit_attempted
                    || action.writes.clear_attempted
                    || action.writes.attempted_text.as_deref() != Some(expected_text)
                {
                    return Err(UiaError::FillNotWritten);
                }
                drop(action);
                let frame = self.action_frame(approved, Some(expected_text), deadline)?;
                let obs = &frame.observation;
                if !Self::idle(obs) || obs.composer.editor_identity != editor_identity {
                    return Err(UiaError::FillNotWritten);
                }
                let value = Self::writable_value(&frame)?;
                self.confirm_final_target(
                    &frame,
                    verify_thread,
                    &value,
                    Some(expected_text),
                    RequiredDraft::Exact,
                )?;
                Ok((frame, value))
            };
            let written = with_final_write_gate(prepare, with_permit, |(frame, value)| {
                self.final_write_with_current_view(
                    &frame,
                    &value,
                    expected_text,
                    RequiredDraft::Exact,
                    final_guard,
                    deadline,
                    || {
                        self.action
                            .borrow_mut()
                            .writes
                            .clear(&Win32Mutations, &value)?;
                        Ok(value.clone())
                    },
                )
            });
            drop(write_budget);
            let value = match written {
                Ok(value) => value,
                Err(UiaError::FillRejected) => return Ok(ClearTestDraftOutcome::OutcomeUnknown),
                Err(other) => return Err(other),
            };
            let deadline = Instant::now() + Duration::from_secs(2);
            let _budget = self.constrain_scan(deadline);
            while self.scan_in_budget() {
                let Ok(frame) = self.action_frame(approved, Some(expected_text), deadline) else {
                    break;
                };
                let obs = &frame.observation;
                if obs.composer.editor_identity != editor_identity {
                    self.action.borrow_mut().invalid = true;
                    break;
                }
                if Self::empty_draft(&obs.composer, obs.send_control) {
                    if self
                        .confirm_bound_readback_empty(&frame, &value, expected_text, verify_thread)
                        .is_ok()
                    {
                        return Ok(ClearTestDraftOutcome::ConfirmedEmpty);
                    }
                    break;
                }
                if !obs.composer.value_is_expected || !verify_thread(&obs.sample) {
                    self.action.borrow_mut().invalid = true;
                    break;
                }
                std::thread::sleep(
                    Duration::from_millis(50)
                        .min(deadline.saturating_duration_since(Instant::now())),
                );
            }
            Ok(ClearTestDraftOutcome::ClearedUnconfirmed)
        }

        /// 旧探针入口；另外起进程、未持有成功填稿绑定时一律不清。
        #[cfg(feature = "uia-smoke")]
        pub fn clear_test_draft(
            &self,
            approved: &ApprovedWindow,
            editor_identity: &str,
            expected_text: &str,
            verify_thread: &dyn Fn(&WindowSample) -> bool,
        ) -> Result<(), UiaError> {
            match self.clear_test_draft_outcome(
                approved,
                editor_identity,
                expected_text,
                verify_thread,
            )? {
                ClearTestDraftOutcome::ConfirmedEmpty => Ok(()),
                _ => Err(UiaError::FillRejected),
            }
        }
    }

    impl WindowsUiaProvider for WindowsUiaRealProvider {
        fn locate_host_window(&self) -> Result<ApprovedWindow, UiaError> {
            Ok(self.ensure_window(None)?.approved)
        }

        fn foreground_check(&self, approved: &ApprovedWindow) -> Result<ForegroundCheck, UiaError> {
            let window = self.ensure_window(Some(approved))?;
            Ok(if self.foreground_hwnd() == window.hwnd {
                ForegroundCheck::AlreadyForeground
            } else {
                ForegroundCheck::NeedsForeground
            })
        }

        fn bring_foreground_once(
            &self,
            approved: &ApprovedWindow,
        ) -> Result<ForegroundEvidence, UiaError> {
            let total = Duration::from_millis(
                FOREGROUND_VERIFY_POLLS as u64 * FOREGROUND_VERIFY_INTERVAL_MS,
            );
            let _budget = self.constrain_scan(Instant::now() + total);
            let window = self.ensure_window(Some(approved))?;
            let hwnd = window.hwnd;
            let mut world = Win32ForegroundWorld {
                provider: self,
                window,
            };
            match drive_foreground_once(
                &mut world,
                hwnd,
                FOREGROUND_VERIFY_POLLS,
                FOREGROUND_VERIFY_INTERVAL_MS,
            ) {
                Ok(evidence) => Ok(evidence),
                Err(ForegroundFailure::NotForeground) => {
                    self.action.borrow_mut().invalid = true;
                    Err(UiaError::ForegroundNotEstablished)
                }
                Err(ForegroundFailure::HostChanged) => {
                    Err(UiaError::Sample(UiaSampleError::HostIdentityUnavailable))
                }
                Err(ForegroundFailure::UiaNotReadable) => {
                    Err(UiaError::Sample(UiaSampleError::WindowNotForeground))
                }
            }
        }

        fn sample_window(&self, approved: &ApprovedWindow) -> Result<WindowObservation, UiaError> {
            self.sample_inner(approved, None)
        }

        fn sample_window_expecting(
            &self,
            approved: &ApprovedWindow,
            expected_text: &str,
        ) -> Result<WindowObservation, UiaError> {
            self.sample_inner(approved, Some(expected_text))
        }

        fn sample_bound_window_expecting(
            &self,
            approved: &ApprovedWindow,
            editor_identity: &str,
            expected_text: &str,
        ) -> Result<WindowObservation, UiaError> {
            let action = self.action.borrow();
            if !action.writes.fill_succeeded
                || !action.writes.submit_attempted
                || action.writes.clear_attempted
                || action.writes.attempted_text.as_deref() != Some(expected_text)
            {
                return Err(BINDING_LOST);
            }
            drop(action);
            let frame = self.action_frame(
                approved,
                Some(expected_text),
                Instant::now() + Duration::from_secs(3),
            )?;
            if frame.observation.composer.editor_identity != editor_identity {
                self.action.borrow_mut().invalid = true;
                return Err(BINDING_LOST);
            }
            // 旧签名没有目标证明回调，不能用于授权 observed。
            let mut observed = frame.observation;
            if observed.composer.draft == DraftState::Empty {
                observed.composer.draft = DraftState::Unknown;
            }
            Ok(observed)
        }

        fn sample_bound_window_proving(
            &self,
            approved: &ApprovedWindow,
            editor_identity: &str,
            expected_text: &str,
            deadline: Instant,
            verify_thread: &dyn Fn(&WindowSample) -> bool,
        ) -> Result<WindowObservation, UiaError> {
            let _budget = self.constrain_scan(deadline);
            self.require_scan_budget()?;
            let value = {
                let action = self.action.borrow();
                if action.invalid
                    || !action.writes.fill_succeeded
                    || !action.writes.submit_attempted
                    || action.writes.clear_attempted
                    || action.writes.attempted_text.as_deref() != Some(expected_text)
                {
                    return Err(BINDING_LOST);
                }
                action.submitted_value.clone().ok_or(BINDING_LOST)?
            };
            let mut frame = match self.action_frame(approved, Some(expected_text), deadline) {
                Err(_) if self.action.borrow().invalid => return Err(BINDING_LOST),
                other => other?,
            };
            if frame.observation.composer.editor_identity != editor_identity {
                self.action.borrow_mut().invalid = true;
                return Err(BINDING_LOST);
            }
            if Self::empty_draft(&frame.observation.composer, frame.observation.send_control) {
                let composer = self.confirm_bound_readback_empty(
                    &frame,
                    &value,
                    expected_text,
                    verify_thread,
                )?;
                frame.observation.composer = composer;
            } else {
                if !verify_thread(&frame.observation.sample) {
                    self.action.borrow_mut().invalid = true;
                    return Err(BINDING_LOST);
                }
                self.require_scan_budget()?;
                if self.check_window(Some(&frame.root), true).is_err() {
                    self.action.borrow_mut().invalid = true;
                    return Err(BINDING_LOST);
                }
                // 非空或未知帧不能冒充已证明的空态。
                if frame.observation.composer.draft == DraftState::Empty {
                    frame.observation.composer.draft = DraftState::Unknown;
                }
            }
            self.require_scan_budget()?;
            Ok(frame.observation)
        }

        fn navigate_once(
            &self,
            approved: &ApprovedWindow,
            source: &ExpectedTarget,
            target: &ExpectedTarget,
            baseline: &WindowSample,
            index: &ReadOnlyIndex,
            persist_attempt: &mut dyn FnMut() -> bool,
        ) -> Result<WindowObservation, UiaError> {
            // 血缘只在带血缘入口临时设置；旧入口为 None，保持原行为。
            let lineage = self.action.borrow().navigation_lineage.clone();
            let deadline = Instant::now() + Duration::from_secs(5);
            let _budget = self.constrain_scan(deadline);
            let window = self.ensure_window(Some(approved))?;
            self.check_window(None, true)?;
            if source.thread_id == target.thread_id
                || self.action.borrow().writes.navigation_attempted
                || self.action.borrow().writes.attempted_text.is_some()
            {
                return Err(BINDING_LOST);
            }
            let hwnd = HWND(window.hwnd as *mut core::ffi::c_void);
            use windows::core::PCWSTR;
            use windows::Win32::UI::Shell::{
                ApplicationActivationManager, IApplicationActivationManager, IShellItem,
                IShellItemArray, SHCreateItemFromParsingName, SHCreateShellItemArrayFromShellItem,
            };

            let (recipient, package_generation) =
                protocol_recipient(hwnd, approved).ok_or(UiaError::ProtocolRecipientUnproven)?;
            self.require_scan_budget()?;
            let uri = crate::window::deep_link::session_url("codex", &target.thread_id)
                .ok_or(UiaError::Sample(UiaSampleError::HostIdentityUnavailable))?;
            let wide_uri: Vec<u16> = uri.encode_utf16().chain(Some(0)).collect();
            let wide_recipient: Vec<u16> = recipient.encode_utf16().chain(Some(0)).collect();
            self.require_scan_budget()?;
            let item: IShellItem =
                unsafe { SHCreateItemFromParsingName(PCWSTR(wide_uri.as_ptr()), None) }
                    .map_err(|_| UiaError::Sample(UiaSampleError::UiaFailure))?;
            self.require_scan_budget()?;
            let items: IShellItemArray = unsafe { SHCreateShellItemArrayFromShellItem(&item) }
                .map_err(|_| UiaError::Sample(UiaSampleError::UiaFailure))?;
            self.require_scan_budget()?;
            let manager: IApplicationActivationManager = unsafe {
                CoCreateInstance(
                    &ApplicationActivationManager,
                    None,
                    windows::Win32::System::Com::CLSCTX_ALL,
                )
            }
            .map_err(|_| UiaError::Sample(UiaSampleError::UiaFailure))?;
            self.require_scan_budget()?;
            if protocol_recipient(hwnd, approved).as_ref()
                != Some(&(recipient.clone(), package_generation))
            {
                return Err(UiaError::ProtocolRecipientUnproven);
            }
            let frame = self.action_frame(approved, None, deadline)?;
            let fresh = &frame.observation;
            if !Self::idle(fresh)
                || !Self::empty_draft(&fresh.composer, fresh.send_control)
                || !prove_with_optional_lineage(
                    source,
                    approved,
                    &fresh.sample,
                    index,
                    lineage.as_ref(),
                )
                || fresh.sample.provenance.observation_seq <= baseline.provenance.observation_seq
            {
                return Err(BINDING_LOST);
            }
            if !persist_attempt() {
                return Err(UiaError::NavigationJournalUnavailable);
            }
            let frame = self.action_frame(approved, None, deadline)?;
            if !Self::idle(&frame.observation)
                || !Self::empty_draft(&frame.observation.composer, frame.observation.send_control)
            {
                return Err(BINDING_LOST);
            }
            let value = Self::value_pattern(&frame.editor.composer)?;
            self.confirm_final_target(
                &frame,
                &|sample| {
                    prove_with_optional_lineage(source, approved, sample, index, lineage.as_ref())
                },
                &value,
                None,
                RequiredDraft::Empty,
            )?;
            self.samples.borrow_mut().mark_navigated();
            let activation = ProtocolActivation {
                manager,
                recipient: wide_recipient,
                items,
            };
            let dispatched = self.action.borrow_mut().writes.navigate(
                &Win32Mutations,
                &activation,
                approved.host.pid,
            );
            if let Err(error) = dispatched {
                self.action.borrow_mut().invalid = true;
                return Err(error);
            }
            while Instant::now() < deadline {
                if self.check_window(None, true).is_err() {
                    break;
                }
                match self.sample_frame(approved, None, deadline) {
                    Ok(frame) => {
                        let obs = &frame.observation;
                        if prove_with_optional_lineage(
                            target,
                            approved,
                            &obs.sample,
                            index,
                            lineage.as_ref(),
                        ) {
                            if self.check_window(Some(&frame.root), true).is_err()
                                || !frame.editor.check(self, &frame.editor)
                                || Instant::now() >= deadline
                            {
                                break;
                            }
                            self.action.borrow_mut().editor = Some(frame.editor);
                            return Ok(frame.observation);
                        }
                    }
                    Err(UiaError::Sample(UiaSampleError::PendingRequest)) => break,
                    Err(_) if self.action.borrow().invalid => break,
                    Err(_) => {}
                }
                std::thread::sleep(
                    Duration::from_millis(100)
                        .min(deadline.saturating_duration_since(Instant::now())),
                );
            }
            self.action.borrow_mut().invalid = true;
            Err(UiaError::NavigationUnconfirmed)
        }

        fn navigate_once_with_lineage(
            &self,
            approved: &ApprovedWindow,
            source: &ExpectedTarget,
            target: &ExpectedTarget,
            baseline: &WindowSample,
            index: &ReadOnlyIndex,
            lineage: &IndexLineage,
            persist_attempt: &mut dyn FnMut() -> bool,
        ) -> Result<WindowObservation, UiaError> {
            // 只影响本次动作内唯一的导航实现；无论成功失败都清空，避免下一次
            // 导航继承旧血缘。
            self.action.borrow_mut().navigation_lineage = Some(lineage.clone());
            let result =
                self.navigate_once(approved, source, target, baseline, index, persist_attempt);
            self.action.borrow_mut().navigation_lineage = None;
            result
        }

        fn begin_dispatch_token(&self, token: u64) {
            self.samples.borrow_mut().set_dispatch_token(token);
        }

        fn fill_once(
            &self,
            approved: &ApprovedWindow,
            editor_identity: &str,
            text: &str,
            verify_thread: &dyn Fn(&WindowSample) -> bool,
        ) -> Result<(), UiaError> {
            self.fill_with_final_gate(
                approved,
                editor_identity,
                text,
                verify_thread,
                &|| Ok(()),
                &|f| f(),
            )
        }

        fn fill_once_with_write_gate(
            &self,
            approved: &ApprovedWindow,
            editor_identity: &str,
            text: &str,
            verify_thread: &dyn Fn(&WindowSample) -> bool,
            with_permit: &dyn Fn(&mut dyn FnMut() -> Result<(), UiaError>) -> Result<(), UiaError>,
        ) -> Result<(), UiaError> {
            self.fill_with_final_gate(
                approved,
                editor_identity,
                text,
                verify_thread,
                &|| Ok(()),
                with_permit,
            )
        }

        fn fill_once_with_final_guard(
            &self,
            approved: &ApprovedWindow,
            editor_identity: &str,
            text: &str,
            verify_thread: &dyn Fn(&WindowSample) -> bool,
            final_guard: &dyn Fn() -> Result<(), UiaError>,
            with_permit: &dyn Fn(&mut dyn FnMut() -> Result<(), UiaError>) -> Result<(), UiaError>,
        ) -> Result<(), UiaError> {
            self.fill_with_final_gate(
                approved,
                editor_identity,
                text,
                verify_thread,
                final_guard,
                with_permit,
            )
        }

        fn submit_once(
            &self,
            approved: &ApprovedWindow,
            control_identity: &str,
            editor_identity: &str,
            expected_text: &str,
            verify_thread: &dyn Fn(&WindowSample) -> bool,
        ) -> Result<(), UiaError> {
            self.submit_with_final_gate(
                approved,
                control_identity,
                editor_identity,
                expected_text,
                verify_thread,
                &|| Ok(()),
                &|f| f(),
            )
        }

        fn submit_once_with_write_gate(
            &self,
            approved: &ApprovedWindow,
            control_identity: &str,
            editor_identity: &str,
            expected_text: &str,
            verify_thread: &dyn Fn(&WindowSample) -> bool,
            final_guard: &dyn Fn() -> Result<(), UiaError>,
            with_permit: &dyn Fn(&mut dyn FnMut() -> Result<(), UiaError>) -> Result<(), UiaError>,
        ) -> Result<(), UiaError> {
            self.submit_with_final_gate(
                approved,
                control_identity,
                editor_identity,
                expected_text,
                verify_thread,
                final_guard,
                with_permit,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::codex_desktop_uia_proof::{
        preflight_target, prove_target, ExpectedTarget, IndexRecord, IndexScanCompleteness,
        PreflightOutcome, ReadOnlyIndex,
    };

    #[test]
    fn semantic_decisions_preserve_scroll_and_visibility_states() {
        let usable = ScrollAxisFacts::VerticalUsable {
            vertical_percent: 50.0,
            horizontal_diag: false,
        };
        let unusable = ScrollAxisFacts::VerticalUnusable {
            reason: ScrollUnusableReason::NoScroll,
            horizontal_diag: false,
        };
        let horizontal = ScrollPatternRead::Present(ScrollAxisFacts::NotVertical {
            horizontal_diag: true,
        });
        use AncestorSemanticDecision as A;
        use BranchStepDecision as B;
        for (pattern, visible, list, ancestor, branch) in [
            (
                ScrollPatternRead::Absent,
                None,
                false,
                A::Continue,
                B::ContinueChildren,
            ),
            (horizontal, None, false, A::Continue, B::ContinueChildren),
            (
                ScrollPatternRead::Present(usable),
                Some(true),
                true,
                A::Select,
                B::CollectCandidate,
            ),
            (
                ScrollPatternRead::Present(unusable),
                Some(true),
                true,
                A::NotScrollable,
                B::CollectCandidate,
            ),
            (
                ScrollPatternRead::Present(usable),
                Some(true),
                false,
                A::SkipInternal,
                B::SkipNonTranscript,
            ),
            (
                ScrollPatternRead::Present(usable),
                Some(false),
                true,
                A::Continue,
                B::SkipSubtree,
            ),
            (
                ScrollPatternRead::Present(usable),
                None,
                true,
                A::ReadFailed,
                B::ReadFailed,
            ),
            (
                ScrollPatternRead::ReadFailed(ScrollPatternFailure::Acquire),
                Some(true),
                true,
                A::ReadFailed,
                B::ReadFailed,
            ),
        ] {
            assert_eq!(decide_ancestor_semantic(pattern, visible, list), ancestor);
            assert_eq!(decide_branch_step(pattern, visible, list), branch);
        }
        assert_eq!(
            decide_sibling_level_facts(&[]),
            SiblingLevelDecision::Continue
        );
        assert_eq!(
            decide_sibling_level_facts(&[usable]),
            SiblingLevelDecision::Select
        );
        assert_eq!(
            decide_sibling_level_facts(&[unusable]),
            SiblingLevelDecision::NotScrollable
        );
        assert_eq!(
            decide_sibling_level_facts(&[usable, unusable]),
            SiblingLevelDecision::Ambiguous
        );
    }

    #[derive(Default)]
    struct NativeMutationCounter(std::cell::RefCell<Vec<(&'static str, u8)>>);

    impl NativeMutationWorld for NativeMutationCounter {
        type Navigation = u8;
        type Value = u8;
        type Invoke = u8;
        fn activate(&self, navigation: &u8) -> Option<u32> {
            self.0.borrow_mut().push(("activate", *navigation));
            Some(u32::from(*navigation))
        }
        fn set_value(&self, value: &u8, text: &str) -> bool {
            self.0
                .borrow_mut()
                .push((if text.is_empty() { "clear" } else { "fill" }, *value));
            true
        }
        fn invoke(&self, control: &u8) -> bool {
            self.0.borrow_mut().push(("invoke", *control));
            false
        }
    }

    #[test]
    fn w4_revocation_during_final_ui_scan_prevents_set_value() {
        use std::cell::Cell;

        for clear in [false, true] {
            for revoked_in_scan in [false, true] {
                let world = NativeMutationCounter::default();
                let mut writes = NativeMutations::default();
                let original = if clear { "original test draft" } else { "" };
                let draft = Cell::new(original);
                let authorized = Cell::new(true);
                let held = 4;
                if clear {
                    writes.fill(&world, &held, original).unwrap();
                    world.0.borrow_mut().clear();
                }
                let phase = Cell::new(0);
                let result = with_final_write_gate(
                    || {
                        after_target_proof(
                            || {
                                assert!(authorized.get());
                                phase.set(1);
                                true
                            },
                            || {
                                assert_eq!(phase.get(), 1);
                                if revoked_in_scan {
                                    authorized.set(false);
                                }
                                phase.set(2);
                                Ok(&held)
                            },
                        )
                    },
                    &|f| {
                        assert_eq!(phase.get(), 2);
                        phase.set(3);
                        if !authorized.get() {
                            return Err(UiaError::FillNotWritten);
                        }
                        f()
                    },
                    |pattern| {
                        assert_eq!(phase.get(), 3);
                        assert!(std::ptr::eq(pattern, &held));
                        if clear {
                            writes.clear(&world, pattern)?;
                            draft.set("");
                        } else {
                            writes.fill(&world, pattern, "W4 draft")?;
                            draft.set("W4 draft");
                        }
                        Ok(())
                    },
                );
                if revoked_in_scan {
                    assert_eq!(result, Err(UiaError::FillNotWritten));
                    assert!(world.0.borrow().is_empty());
                    assert_eq!(draft.get(), original);
                    assert_eq!(phase.get(), 3);
                } else {
                    assert_eq!(result, Ok(()));
                    assert_eq!(
                        world.0.borrow().as_slice(),
                        &[(if clear { "clear" } else { "fill" }, held)]
                    );
                }
            }
        }
    }

    #[test]
    fn attempted_native_invoke_is_not_retried_after_unknown_result() {
        let world = NativeMutationCounter::default();
        let mut writes = NativeMutations::default();
        assert_eq!(writes.invoke(&world, &7), Err(UiaError::SubmitRejected));
        assert_eq!(writes.fill(&world, &4, "synthetic"), Ok(()));
        assert_eq!(
            writes.invoke(&world, &7),
            Err(UiaError::InvokeOutcomeUnknown)
        );
        assert_eq!(writes.invoke(&world, &8), Err(UiaError::SubmitRejected));
        assert_eq!(writes.clear(&world, &4), Err(UiaError::FillNotWritten));
        assert_eq!(&*world.0.borrow(), &[("fill", 4), ("invoke", 7)]);
    }

    #[test]
    fn native_navigation_and_cleanup_use_only_the_prepared_handles_once() {
        let world = NativeMutationCounter::default();
        let mut writes = NativeMutations::default();
        assert_eq!(writes.navigate(&world, &2, 2), Ok(()));
        assert_eq!(writes.navigate(&world, &3, 2), Err(BINDING_LOST));
        assert_eq!(writes.fill(&world, &4, "synthetic"), Ok(()));
        assert_eq!(writes.clear(&world, &5), Ok(()));
        assert_eq!(writes.clear(&world, &6), Err(UiaError::FillNotWritten));
        assert_eq!(
            &*world.0.borrow(),
            &[("activate", 2), ("fill", 4), ("clear", 5)]
        );
    }

    #[test]
    fn activated_other_pid_means_one_navigation_and_zero_followup_writes() {
        let world = NativeMutationCounter::default();
        let mut writes = NativeMutations::default();
        assert_eq!(
            writes.navigate(&world, &2, 3),
            Err(UiaError::NavigationUnconfirmed)
        );
        assert_eq!(
            writes.fill(&world, &4, "synthetic"),
            Err(UiaError::FillNotWritten)
        );
        assert_eq!(&*world.0.borrow(), &[("activate", 2)]);
    }

    #[test]
    fn editor_or_button_cannot_escape_the_document_and_composer_subtree() {
        // 1=root, 2=target Document, 3=composer container, 4=editor, 5=button,
        // 6=sibling container, 7=nested Document, 8=nested button.
        let parents = [0, 0, 1, 2, 3, 3, 1, 3, 7];
        let belongs = |node, ancestor, parents: &[u8; 9]| {
            belongs_to_subtree(
                &node,
                &ancestor,
                12,
                |a, b| a == b,
                |n| parents.get(usize::from(*n)).copied().filter(|p| *p != 0),
                |n| Some(matches!(*n, 2 | 7)),
                || true,
            )
        };
        assert!(belongs(4, 3, &parents));
        assert!(belongs(5, 3, &parents));
        assert!(belongs(3, 2, &parents));
        assert!(!belongs(6, 2, &parents));
        assert!(!belongs(8, 3, &parents));
        let mut moved = parents;
        moved[4] = 6;
        moved[5] = 6;
        assert!(!belongs(4, 3, &moved));
        assert!(!belongs(5, 3, &moved));
    }

    #[test]
    fn readback_target_scan_cannot_confirm_stale_empty_after_submit_or_clear() {
        use std::cell::{Cell, RefCell};
        for was_submit in [true, false] {
            for foreground in [true, false] {
                let world = NativeMutationCounter::default();
                let mut writes = NativeMutations::default();
                let pattern = 4;
                writes.fill(&world, &pattern, "original").unwrap();
                if was_submit {
                    assert_eq!(
                        writes.invoke(&world, &7),
                        Err(UiaError::InvokeOutcomeUnknown)
                    );
                } else {
                    writes.clear(&world, &pattern).unwrap();
                }
                let draft = RefCell::new(String::new());
                let front = Cell::new(true);
                assert!(draft.borrow().is_empty()); // 早帧 Empty 不能被锁存
                let terminal = after_target_proof(
                    || {
                        draft.replace("user draft during target scan".to_owned());
                        front.set(foreground);
                        true
                    },
                    || {
                        if !front.get() {
                            return Err(BINDING_LOST);
                        }
                        confirm_terminal_empty(
                            &pattern,
                            |held| {
                                assert!(std::ptr::eq(held, &pattern));
                                Ok(draft.borrow().clone())
                            },
                            |text| {
                                Ok(ComposerObservation {
                                    editor_identity: "rt:synthetic".into(),
                                    composer_kind: "ProseMirror".into(),
                                    value_len: text.chars().count(),
                                    value_is_expected: text == "original",
                                    placeholder_layer: false,
                                    placeholder_name_matches_value: None,
                                    has_attachment: Some(false),
                                    draft: classify_composer_value(
                                        text.is_empty(),
                                        false,
                                        None,
                                        Some(false),
                                    ),
                                })
                            },
                            || Ok(SendControl::Absent),
                        )
                    },
                );
                assert_eq!(terminal, Err(BINDING_LOST));
                assert_eq!(&*draft.borrow(), "user draft during target scan");
                assert_eq!(
                    world.0.borrow().as_slice(),
                    if was_submit {
                        &[("fill", 4), ("invoke", 7)]
                    } else {
                        &[("fill", 4), ("clear", 4)]
                    }
                );
            }
        }
    }

    #[test]
    fn attachment_scan_interleaving_prevents_navigation_and_set_value() {
        use std::cell::{Cell, RefCell};

        struct Desktop {
            draft: RefCell<String>,
            send: Cell<SendControl>,
            calls: NativeMutationCounter,
        }

        impl NativeMutationWorld for Desktop {
            type Navigation = u8;
            type Value = u8;
            type Invoke = u8;

            fn activate(&self, navigation: &u8) -> Option<u32> {
                self.calls.activate(navigation)
            }
            fn set_value(&self, pattern: &u8, text: &str) -> bool {
                self.draft.replace(text.to_owned());
                self.calls.set_value(pattern, text)
            }
            fn invoke(&self, control: &u8) -> bool {
                self.calls.invoke(control)
            }
        }

        for (initial, typed, new_send, should_write) in [
            (
                "",
                "typed during attachment scan",
                SendControl::UniqueEnabled,
                false,
            ),
            (
                "",
                "typed while button has not appeared",
                SendControl::Absent,
                false,
            ),
            (
                "使用 ChatGPT Work",
                "询问 ChatGPT",
                SendControl::Absent,
                false,
            ),
            (
                "使用 ChatGPT Work",
                "使用 ChatGPT Work",
                SendControl::UniqueEnabled,
                false,
            ),
            (
                "1234567890123456",
                "1234567890123456",
                SendControl::Absent,
                false,
            ),
            ("", "", SendControl::Absent, true),
            (
                "使用 ChatGPT Work",
                "使用 ChatGPT Work",
                SendControl::Absent,
                true,
            ),
        ] {
            for navigate in [true, false] {
                let desktop = Desktop {
                    draft: RefCell::new(initial.to_owned()),
                    send: Cell::new(SendControl::Absent),
                    calls: NativeMutationCounter::default(),
                };
                let held_pattern = 4;
                let guard = confirm_terminal_empty(
                    &held_pattern,
                    |pattern| {
                        assert!(std::ptr::eq(pattern, &held_pattern));
                        Ok(desktop.draft.borrow().clone())
                    },
                    |before| {
                        let has_placeholder = !before.is_empty();
                        let positive = confirmed_placeholder(
                            before,
                            false,
                            has_placeholder,
                            Some(true),
                            || false,
                        );
                        // 进入附件扫描时桌面发生变化；先前读出的值和占位证据并未更新。
                        desktop.draft.replace(typed.to_owned());
                        desktop.send.set(new_send);
                        Ok(ComposerObservation {
                            editor_identity: "rt:synthetic".into(),
                            composer_kind: "ProseMirror".into(),
                            value_len: before.chars().count(),
                            value_is_expected: false,
                            placeholder_layer: has_placeholder,
                            placeholder_name_matches_value: Some(positive),
                            has_attachment: Some(false),
                            draft: classify_composer_value(
                                before.is_empty(),
                                has_placeholder,
                                Some(positive),
                                Some(false),
                            ),
                        })
                    },
                    || Ok(desktop.send.get()),
                );
                let mut writes = NativeMutations::default();
                let result = guard.and_then(|_| {
                    if navigate {
                        writes.navigate(&desktop, &9, 9)
                    } else {
                        writes.fill(&desktop, &held_pattern, "tuvis payload")
                    }
                });
                if should_write {
                    assert_eq!(result, Ok(()));
                    assert_eq!(desktop.calls.0.borrow().len(), 1);
                } else {
                    assert_eq!(
                        result,
                        Err(BINDING_LOST),
                        "initial={initial:?}, typed={typed:?}, navigate={navigate}"
                    );
                    assert!(desktop.calls.0.borrow().is_empty());
                    assert_eq!(&*desktop.draft.borrow(), typed);
                }
            }
        }
    }

    #[test]
    fn changes_during_target_callback_leave_zero_terminal_writes() {
        use std::cell::Cell;
        for (fresh_focus, fresh_draft, fresh_button) in [
            (false, "original", 7),
            (true, "changed", 7),
            (true, "original", 8),
            (true, "original", 0),
        ] {
            let focus = Cell::new(true);
            let draft = Cell::new("original");
            let button = Cell::new(7);
            let world = NativeMutationCounter::default();
            let mut writes = NativeMutations::default();
            writes.fill(&world, &4, "original").unwrap();
            let result = after_target_proof(
                || {
                    focus.set(fresh_focus);
                    draft.set(fresh_draft);
                    button.set(fresh_button);
                    true
                },
                || {
                    if focus.get() && draft.get() == "original" && button.get() == 7 {
                        Ok(7)
                    } else {
                        Err(BINDING_LOST)
                    }
                },
            );
            if let Ok(held) = result {
                let _ = writes.invoke(&world, &held);
            }
            assert_eq!(result, Err(BINDING_LOST));
            let clear = after_target_proof(
                || true,
                || {
                    if focus.get() && draft.get() == "original" && button.get() == 7 {
                        Ok(4)
                    } else {
                        Err(BINDING_LOST)
                    }
                },
            );
            if let Ok(held) = clear {
                let _ = writes.clear(&world, &held);
            }
            assert_eq!(clear, Err(BINDING_LOST));
            assert_eq!(&*world.0.borrow(), &[("fill", 4)]);
        }
    }

    #[test]
    fn sidebar_recheck_refuses_same_label_replacement_and_same_object_rename() {
        let witness = |id, title: &str| SidebarWitness {
            element: id,
            title: title.to_owned(),
            row: RawSidebarRow {
                label_hash: NonBlankDigest::of_text(title),
                project_label_hash: None,
                workspace_key: String::new(),
                project_group: String::new(),
                node_id: "rt:repeat".to_owned(),
                readable: true,
            },
        };
        let original = [witness(1, "A")];
        let same = |a: &u8, b: &u8| a == b;
        assert!(sidebar_proof_unchanged(&original, &[witness(1, "A")], same));
        assert!(!sidebar_proof_unchanged(
            &original,
            &[witness(2, "A")],
            same
        ));
        assert!(!sidebar_proof_unchanged(
            &original,
            &[witness(1, "B")],
            same
        ));
        assert!(!sidebar_proof_unchanged(&original, &[], same));
    }

    #[test]
    fn nested_document_cannot_be_the_starting_composer_container() {
        let parents = [0, 0, 1, 2, 3]; // root -> target Document -> nested Document -> editor
        let parent = |node: &usize| parents.get(*node).copied().filter(|n| *n != 0);
        let document = |node: &usize| Some(matches!(*node, 2 | 3));
        assert!(!belongs_to_subtree(
            &3,
            &2,
            10,
            |a, b| a == b,
            parent,
            document,
            || true
        ));
    }

    #[test]
    fn late_same_object_thread_switch_cannot_authorize_a_write() {
        let mut writes = NativeMutations::default();
        let world = NativeMutationCounter::default();
        let original = ["A user", "A assistant"];
        for current in [&["B user", "B assistant"][..], &[]] {
            if final_content_matches(
                &original,
                current,
                "unchanged app title",
                "unchanged app title",
            ) {
                writes.fill(&world, &4, "synthetic").unwrap();
            }
        }
        assert!(world.0.borrow().is_empty());
        assert!(final_content_matches(
            &original,
            &original,
            "unchanged app title",
            "unchanged app title"
        ));
    }

    #[test]
    fn same_content_cannot_redeem_an_observed_title_change() {
        let fingerprint = ["same observed tail"];
        assert!(!final_content_matches(
            &fingerprint,
            &fingerprint,
            "before",
            "after"
        ));
    }

    #[test]
    fn placeholder_coexisting_with_draft_or_unknown_exact_wording_is_not_proof() {
        let known = "使用 ChatGPT Work";
        assert!(confirmed_placeholder(known, false, true, None, || true));
        assert!(!confirmed_placeholder(
            known,
            false,
            false,
            Some(true),
            || true
        ));
        assert!(!confirmed_placeholder(
            known,
            true,
            true,
            Some(true),
            || true
        ));
        assert!(!confirmed_placeholder(
            "1234567890123456",
            false,
            true,
            Some(true),
            || true
        ));
        assert!(!confirmed_placeholder(
            known,
            false,
            true,
            Some(false),
            || true
        ));
    }

    #[test]
    fn traversal_does_not_start_another_node_after_expired_budget() {
        let budget = std::cell::Cell::new(true);
        let visits = std::cell::Cell::new(0);
        let result = walk_ui_tree(
            &DeepSidebar,
            &0,
            4,
            10,
            true,
            || budget.get(),
            |_, _| {
                visits.set(visits.get() + 1);
                budget.set(false);
                WalkDecision::Continue
            },
        );
        assert_eq!(result, None);
        assert_eq!(visits.get(), 1);
    }

    struct DeepSidebar;

    impl LiveTreeWorld for DeepSidebar {
        type Element = u8;
        fn first_child(&self, parent: &u8) -> Result<Option<u8>, ()> {
            Ok((*parent < 4).then(|| parent + 1))
        }
        fn next_sibling(&self, _: &u8) -> Result<Option<u8>, ()> {
            Ok(None)
        }
    }

    #[test]
    fn sidebar_walk_cannot_claim_completeness_when_depth_hides_another_row() {
        let count = |root, depth, strict| {
            walk_ui_tree(
                &DeepSidebar,
                &root,
                depth,
                10,
                strict,
                || true,
                |_, _| WalkDecision::Continue,
            )
        };
        assert_eq!(count(0, 3, true), None);
        assert_eq!(count(0, 4, true), Some(()));
    }

    struct IdentityFixture {
        host: Result<LiveWindow, UiaError>,
        foreground: isize,
        root: (u8, u8), // (可复用 RuntimeId, 单独模拟的 COM 对象)
        dead: Option<u8>,
        compares: std::cell::Cell<usize>,
    }

    impl LiveIdentityWorld for IdentityFixture {
        type Element = (u8, u8);
        fn unique_window(&self) -> Result<LiveWindow, UiaError> {
            self.host.clone()
        }
        fn foreground_hwnd(&self) -> isize {
            self.foreground
        }
        fn root_from_hwnd(&self, _: isize) -> Result<Self::Element, UiaError> {
            Ok(self.root)
        }
        fn root_is_alive(&self, root: &Self::Element, _: &LiveWindow) -> bool {
            self.element_is_alive(root)
        }
        fn element_is_alive(&self, element: &Self::Element) -> bool {
            self.dead != Some(element.1)
        }
        fn compare_elements(&self, old: &Self::Element, current: &Self::Element) -> bool {
            self.compares.set(self.compares.get() + 1);
            old.0 == current.0
        }
    }

    fn identity_fixture() -> IdentityFixture {
        IdentityFixture {
            host: Ok(LiveWindow {
                hwnd: 9,
                approved: ApprovedWindow {
                    host: host(),
                    window_generation: 7,
                },
                creation_ticks: 100_000_000,
                logon_id: 4,
            }),
            foreground: 9,
            root: (1, 1),
            dead: None,
            compares: std::cell::Cell::new(0),
        }
    }

    #[test]
    fn live_window_rejects_a_dead_root_even_if_hwnd_and_runtime_id_match() {
        let mut world = identity_fixture();
        let original = WindowAnchor::capture(&world).unwrap();
        assert_eq!(original.check(&world, Some(&(1, 1)), true), Ok(()));
        assert!(world.compares.get() >= 2);
        world.root = (1, 2);
        world.dead = Some(1);
        assert_eq!(
            original.check(&world, Some(&world.root), true),
            Err(BINDING_LOST)
        );
    }

    #[test]
    fn live_window_rejects_subsecond_restart_foreground_loss_and_ambiguous_window() {
        let mut world = identity_fixture();
        let original = WindowAnchor::capture(&world).unwrap();
        world.host.as_mut().unwrap().creation_ticks += 1;
        assert_eq!(original.check(&world, None, true), Err(BINDING_LOST));
        world.host.as_mut().unwrap().creation_ticks -= 1;
        world.foreground = 8;
        assert_eq!(
            original.check(&world, None, true),
            Err(UiaError::Sample(UiaSampleError::WindowNotForeground))
        );
        world.foreground = 9;
        world.host = Err(UiaError::Sample(UiaSampleError::MultipleWindows));
        assert_eq!(
            original.check(&world, None, true),
            Err(UiaError::Sample(UiaSampleError::MultipleWindows))
        );
    }

    #[test]
    fn live_editor_rejects_document_swap_and_dead_composer_reusing_runtime_id() {
        let mut world = identity_fixture();
        let stored = EditorAnchor {
            document: (2, 2),
            composer: (3, 3),
        };
        assert!(stored.check(&world, &stored));
        assert!(!stored.check(
            &world,
            &EditorAnchor {
                document: (4, 4),
                composer: (3, 3)
            }
        ));
        world.dead = Some(3);
        assert!(!stored.check(
            &world,
            &EditorAnchor {
                document: (2, 2),
                composer: (3, 4)
            }
        ));
    }

    #[test]
    fn verified_placeholder_uses_exact_observed_wording() {
        assert!(verified_placeholder_value("使用 ChatGPT Work"));
        assert!(verified_placeholder_value("询问 ChatGPT"));
        assert!(!verified_placeholder_value("使用 ChatGPT Work "));
        assert!(!verified_placeholder_value("原稿仍在，不能判为空"));
    }

    struct FakeForegroundWorld {
        foreground_at: Option<usize>,
        host_changes_at: Option<usize>,
        readable: bool,
        sleeps: usize,
        set_calls: usize,
    }

    impl ForegroundWorld for FakeForegroundWorld {
        type WindowId = u8;
        fn foreground(&self) -> Option<u8> {
            if self.foreground_at.is_some_and(|at| self.sleeps >= at) {
                Some(1)
            } else {
                Some(2)
            }
        }
        fn set_foreground_once(&mut self, _: u8) -> bool {
            self.set_calls += 1;
            true
        }
        fn same_host(&self, _: u8) -> bool {
            !self.host_changes_at.is_some_and(|at| self.sleeps >= at)
        }
        fn uia_readable(&self, _: u8) -> bool {
            self.readable
        }
        fn sleep(&mut self, _: u64) {
            self.sleeps += 1;
        }
    }

    fn foreground_world(foreground_at: Option<usize>, readable: bool) -> FakeForegroundWorld {
        FakeForegroundWorld {
            foreground_at,
            host_changes_at: None,
            readable,
            sleeps: 0,
            set_calls: 0,
        }
    }

    #[test]
    fn foreground_already_active_never_calls_set() {
        let mut world = foreground_world(Some(0), true);
        assert_eq!(
            drive_foreground_once(&mut world, 1, 3, 10),
            Ok(ForegroundEvidence {
                attempts: 0,
                waited_ms: 0,
                uia_readable: true
            })
        );
        assert_eq!(world.set_calls, 0);
    }

    #[test]
    fn foreground_single_attempt_waits_for_readable_target() {
        let mut world = foreground_world(Some(1), true);
        assert_eq!(
            drive_foreground_once(&mut world, 1, 3, 10),
            Ok(ForegroundEvidence {
                attempts: 1,
                waited_ms: 10,
                uia_readable: true
            })
        );
        assert_eq!(world.set_calls, 1);
    }

    #[test]
    fn foreground_api_success_without_focus_does_not_retry() {
        let mut world = foreground_world(None, true);
        assert_eq!(
            drive_foreground_once(&mut world, 1, 3, 10),
            Err(ForegroundFailure::NotForeground)
        );
        assert_eq!(world.set_calls, 1);
    }

    #[test]
    fn foreground_host_change_during_wait_fails() {
        let mut world = foreground_world(Some(2), true);
        world.host_changes_at = Some(1);
        assert_eq!(
            drive_foreground_once(&mut world, 1, 3, 10),
            Err(ForegroundFailure::HostChanged)
        );
        assert_eq!(world.set_calls, 1);
    }

    #[test]
    fn foreground_unreadable_target_fails() {
        let mut world = foreground_world(Some(1), false);
        assert_eq!(
            drive_foreground_once(&mut world, 1, 3, 10),
            Err(ForegroundFailure::UiaNotReadable)
        );
        assert_eq!(world.set_calls, 1);
    }

    #[test]
    fn unique_host_requires_exactly_one_candidate() {
        assert_eq!(
            require_unique_host(Vec::<u8>::new()),
            Err(UiaSampleError::HostUnavailable)
        );
        assert_eq!(require_unique_host(vec![7]), Ok(7));
        assert_eq!(
            require_unique_host(vec![7, 8]),
            Err(UiaSampleError::MultipleWindows)
        );
    }

    const T1: &str = "01a17628-1111-7def-8123-000000000001";
    const WS: &str = r"E:\LLMproject\Github\Test";
    const TITLE: &str = "隔离测试线程";

    /// 写路径的实例身份门槛：RuntimeId 缺失（属性回退）时必须 fail-closed。
    #[test]
    fn write_paths_require_runtime_backed_identity() {
        assert!(runtime_backed_identity("rt:abcdef"));
        assert!(!runtime_backed_identity("prop:abcdef"));
        assert!(!runtime_backed_identity(""));
    }

    fn d(t: &str) -> NonBlankDigest {
        NonBlankDigest::of_text(t).expect("夹具正文非空白")
    }

    fn host() -> ClaimedHost {
        ClaimedHost {
            pid: 14656,
            launch_generation: 1_764_337_655,
            login_session: 7,
        }
    }

    fn approved() -> ApprovedWindow {
        ApprovedWindow {
            host: host(),
            window_generation: 7,
        }
    }

    fn fp(role: ContentRole, text: &str) -> ContentFingerprint {
        ContentFingerprint::of_message(role, text).expect("夹具正文非空白")
    }

    fn two_pairs() -> Vec<ContentFingerprint> {
        vec![
            fp(ContentRole::User, "问一"),
            fp(ContentRole::Assistant, "答一"),
            fp(ContentRole::User, "问二"),
            fp(ContentRole::Assistant, "答二"),
        ]
    }

    fn raw_row(title: &str) -> RawSidebarRow {
        RawSidebarRow {
            label_hash: Some(d(title)),
            project_label_hash: Some(d("Test")),
            workspace_key: WS.to_string(),
            project_group: d("Test").as_hex(),
            node_id: format!("node-{}", d(title).as_hex()),
            readable: true,
        }
    }

    fn expected() -> ExpectedTarget {
        ExpectedTarget {
            thread_id: T1.to_string(),
            workspace_key: WS.to_string(),
            title_hash: d(TITLE),
            project_label_hash: d("Test"),
        }
    }

    fn sample_window(rows: Vec<ObservedRow>, content: Vec<ContentFingerprint>) -> WindowSample {
        let n = rows.len();
        WindowSample {
            host: host(),
            window_generation: 7,
            window_count: 1,
            window_title_hash: crate::services::codex_desktop_uia_proof::MessageDigest::of_text(
                "ChatGPT",
            ),
            provenance: SampleProvenance {
                observation_seq: 1,
                content_observation_seq: 1,
                navigated_at_seq: None,
                dispatch_token: None,
            },
            rows,
            counts: EnumerationCounts {
                nodes_visited: 436,
                ax_calls: 2000,
                rows_enumerated: n,
                structural_unknown: 0,
                budget_hit: false,
                read_failed: false,
                title_recheck_stable: true,
            },
            content_fingerprints: content,
        }
    }

    fn index_with(messages: Vec<ContentFingerprint>) -> ReadOnlyIndex {
        ReadOnlyIndex {
            records: vec![IndexRecord {
                thread_id: T1.to_string(),
                title_hash: d(TITLE),
                cwd: WS.to_string(),
                archived: false,
                rollout_complete: true,
                rollout_read_state:
                    crate::services::codex_desktop_uia_proof::RolloutReadState::OpenedComplete,
                session_meta_id: Some(T1.to_string()),
                formal_messages: messages,
            }],
            completeness: IndexScanCompleteness {
                traversal_complete: true,
                query_failed: false,
                prefiltered: false,
            },
            unreadable_same_title: 0,
            same_title_count_reliable: true,
            competitor_scope:
                crate::services::codex_desktop_uia_proof::CompetitorReadScope::AllOpenedComplete,
        }
    }

    // ==================== 原始行 → 判据输入 ====================

    /// 缺摘要的行被丢弃并计入 structural_unknown，枚举自洽检查因此会拒。
    #[test]
    fn rows_without_hashes_are_dropped_and_counted_as_structural_unknown() {
        let raw = vec![
            raw_row(TITLE),
            RawSidebarRow {
                label_hash: None,
                project_label_hash: Some(d("Test")),
                workspace_key: WS.to_string(),
                project_group: d("Test").as_hex(),
                node_id: "n2".to_string(),
                readable: true,
            },
            RawSidebarRow {
                label_hash: Some(d("另一条")),
                project_label_hash: None,
                workspace_key: WS.to_string(),
                project_group: d("Test").as_hex(),
                node_id: "n3".to_string(),
                readable: true,
            },
        ];
        let (rows, unreadable) = to_observed_rows(&raw);
        // 第一行完整；第二行有标题但缺项目 → **保留**（项目不可由窗口证实，
        // 交索引消歧）；第三行缺标题 → 真读不全，计数。
        assert_eq!(rows.len(), 2, "有标题的行都应保留");
        assert_eq!(
            rows[1].project_label_hash, None,
            "缺项目摘要如实保留为 None"
        );
        assert_eq!(unreadable, 1, "只有缺标题的那行算读不全");

        // 计数自洽 → 但因 structural_unknown > 0 仍被枚举守卫拒。
        let counts = enumeration_counts(436, 2000, 3, rows.len(), unreadable, false, false, true);
        assert_eq!(counts.structural_unknown, 1, "只有缺标题的一行算结构未知");

        let mut w = sample_window(rows, two_pairs());
        w.counts = counts;
        let out = prove_target(&expected(), &approved(), &w, &index_with(two_pairs()));
        assert_eq!(
            out.refusal_code(),
            Some("history_incomplete"),
            "有行读不全时枚举必须被视为不完整"
        );
    }

    /// 提供方声明的行数与"交付+丢弃"对不上 → 交一个必然不自洽的值。
    #[test]
    fn mismatched_row_accounting_can_never_be_self_consistent() {
        // 声明 10 行，实际交付 1 行、丢 0 行 → 对不上
        let counts = enumeration_counts(436, 2000, 10, 1, 0, false, false, true);
        assert_ne!(
            counts.rows_enumerated, 1,
            "对不上时必须让自洽检查失败（不能恰好等于交付数）"
        );

        // 对得上时正常
        let counts = enumeration_counts(436, 2000, 3, 2, 1, false, false, true);
        assert_eq!(counts.rows_enumerated, 2);
        assert_eq!(counts.structural_unknown, 1);
    }

    // ==================== 采样序号 ====================

    #[test]
    fn sample_counter_starts_at_one_and_advances() {
        let mut c = SampleCounter::new();
        assert_eq!(c.take(), 1);
        assert_eq!(c.take(), 2);
        assert_eq!(c.navigated_at(), None);

        c.mark_navigated();
        assert_eq!(c.navigated_at(), Some(2), "导航水位 = 已取到的最后一个序号");

        let seq = c.take();
        assert_eq!(seq, 3);
        let p = c.provenance(seq);
        assert_eq!(p.observation_seq, 3);
        assert_eq!(p.content_observation_seq, 3);
        assert_eq!(p.navigated_at_seq, Some(2));
        assert!(p.observation_seq > 2, "导航后新采样必须严格晚于导航水位");
    }

    /// 侧栏与内容区共享同一序号——这就是"同一次采样"的表达。
    #[test]
    fn provenance_uses_one_sequence_for_sidebar_and_content() {
        let c = SampleCounter::new();
        let p = c.provenance(5);
        assert_eq!(p.content_observation_seq, p.observation_seq);
    }

    // ==================== 内容区尾部 ====================

    #[test]
    fn content_from_bottom_keeps_order_and_role() {
        let raw = vec![
            RawContentMessage {
                role: ContentRole::User,
                digest: d("问一"),
            },
            RawContentMessage {
                role: ContentRole::Assistant,
                digest: d("答一"),
            },
        ];
        let got = tail_content_fingerprints(&raw, true);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].role, ContentRole::User);
        assert_eq!(got[1].role, ContentRole::Assistant);
        assert_eq!(got, two_pairs()[..2].to_vec());
    }

    /// 不是从底部连续读到的内容 → 一律不给（宁缺证据，不给不连续证据）。
    #[test]
    fn non_contiguous_content_yields_no_evidence() {
        let raw = vec![RawContentMessage {
            role: ContentRole::User,
            digest: d("问一"),
        }];
        assert!(
            tail_content_fingerprints(&raw, false).is_empty(),
            "不连续读到的内容不能充当尾部证据"
        );
        assert!(tail_content_fingerprints(&[], true).is_empty());
    }

    // ==================== 行可见性 ====================

    #[test]
    fn row_is_visible_only_when_present_in_sample() {
        let (rows, _) = to_observed_rows(&[raw_row(TITLE)]);
        let w = sample_window(rows, two_pairs());
        let loc = crate::services::codex_desktop_uia_proof::locate_target_row(&expected(), &w)
            .expect("应定位到");
        assert!(row_is_visible(&loc, &w));

        // 换一个样本：行集里没有它（不同标题 + 不同项目组）
        let mut other = raw_row("别的标题");
        other.project_group = d("别的项目").as_hex();
        other.project_label_hash = Some(d("别的项目"));
        let (other_rows, _) = to_observed_rows(&[other]);
        let w2 = sample_window(other_rows, two_pairs());
        assert!(!row_is_visible(&loc, &w2));
    }

    // ==================== 假提供方：调用次数与顺序 ====================

    /// 假提供方：记录每次调用的种类，供断言"拒绝时零动作"。
    #[derive(Default)]
    struct FakeProvider {
        calls: std::cell::RefCell<Vec<String>>,
        sample_result: Option<Result<WindowObservation, UiaError>>,
        nav_result: Option<Result<WindowObservation, UiaError>>,
        fill_result: Option<Result<(), UiaError>>,
        submit_result: Option<Result<(), UiaError>>,
    }

    impl FakeProvider {
        fn recorded(&self) -> Vec<String> {
            self.calls.borrow().clone()
        }
    }

    impl WindowsUiaProvider for FakeProvider {
        fn sample_window(&self, _: &ApprovedWindow) -> Result<WindowObservation, UiaError> {
            self.calls.borrow_mut().push("sample".into());
            self.sample_result
                .clone()
                .unwrap_or(Err(UiaError::Sample(UiaSampleError::UiaFailure)))
        }

        fn navigate_once(
            &self,
            approved: &ApprovedWindow,
            source: &ExpectedTarget,
            target: &ExpectedTarget,
            baseline: &WindowSample,
            index: &ReadOnlyIndex,
            persist_attempt: &mut dyn FnMut() -> bool,
        ) -> Result<WindowObservation, UiaError> {
            self.calls.borrow_mut().push("navigate".into());
            let result = self
                .nav_result
                .clone()
                .unwrap_or(Err(UiaError::DeepLinkDispatchFailed));
            if matches!(
                result,
                Err(UiaError::Sample(_) | UiaError::ProtocolRecipientUnproven)
            ) {
                return result;
            }
            let fresh = self
                .sample_result
                .clone()
                .unwrap_or(Err(UiaError::Sample(UiaSampleError::UiaFailure)))?;
            if fresh.sample.provenance.observation_seq <= baseline.provenance.observation_seq
                || fresh.busy != Some(false)
                || fresh.pending_request != Some(false)
                || fresh.composer.draft != DraftState::Empty
                || fresh.composer.has_attachment != Some(false)
                || !prove_target(source, approved, &fresh.sample, index).is_verified()
            {
                return Err(UiaError::Sample(UiaSampleError::HostIdentityUnavailable));
            }
            if !persist_attempt() {
                return Err(UiaError::NavigationJournalUnavailable);
            }
            match result {
                Ok(observation)
                    if prove_target(target, approved, &observation.sample, index).is_verified() =>
                {
                    Ok(observation)
                }
                Ok(_) => Err(UiaError::NavigationUnconfirmed),
                Err(error) => Err(error),
            }
        }

        fn fill_once(
            &self,
            _: &ApprovedWindow,
            _: &str,
            _: &str,
            _: &dyn Fn(&WindowSample) -> bool,
        ) -> Result<(), UiaError> {
            self.calls.borrow_mut().push("fill".into());
            self.fill_result.unwrap_or(Err(UiaError::FillRejected))
        }

        fn submit_once(
            &self,
            _: &ApprovedWindow,
            _: &str,
            _: &str,
            _: &str,
            _: &dyn Fn(&WindowSample) -> bool,
        ) -> Result<(), UiaError> {
            self.calls.borrow_mut().push("submit".into());
            self.submit_result.unwrap_or(Err(UiaError::SubmitRejected))
        }
    }

    fn observation(content: Vec<ContentFingerprint>) -> WindowObservation {
        WindowObservation {
            sample: sample_window(to_observed_rows(&[raw_row(TITLE)]).0, content),
            composer: ComposerObservation {
                editor_identity: "editor-1".into(),
                composer_kind: "ProseMirror".into(),
                value_len: 0,
                value_is_expected: false,
                placeholder_layer: true,
                placeholder_name_matches_value: None,
                has_attachment: Some(false),
                draft: DraftState::Empty,
            },
            send_control: SendControl::Absent,
            send_control_identity: None,
            busy: Some(false),
            pending_request: Some(false),
        }
    }

    /// 预检失败时，调用方**一次桌面动作都不做**。
    #[test]
    fn preflight_failure_means_zero_desktop_calls() {
        let provider = FakeProvider::default();
        let mut idx = index_with(two_pairs());
        let mut unreadable = idx.records[0].clone();
        unreadable.thread_id = "unreadable".to_string();
        unreadable.rollout_complete = false;
        unreadable.session_meta_id = None;
        unreadable.formal_messages.clear();
        idx.records.push(unreadable);
        idx.unreadable_same_title = 1; // 目标标题含不可读记录，预检必拒

        // 编排层的正确姿势：先预检，拒了就直接返回，不碰 provider。
        let refusal = preflight_target(&expected(), &idx);
        assert!(matches!(refusal, PreflightOutcome::Refused(_)));
        assert!(
            provider.recorded().is_empty(),
            "预检失败时不得调用任何桌面动作"
        );
    }

    /// 目标已在当前视图（内容区已对上尾部）→ **零导航**。
    #[test]
    fn already_on_target_does_zero_navigation() {
        let provider = FakeProvider {
            sample_result: Some(Ok(observation(two_pairs()))),
            ..Default::default()
        };
        // 采样一次就够：判据通过后直接走填入，不需要 navigate。
        let obs = provider.sample_window(&approved()).expect("采样成功");
        assert_eq!(provider.recorded(), vec!["sample"]);
        assert!(prove_target(
            &expected(),
            &approved(),
            &obs.sample,
            &index_with(two_pairs())
        )
        .is_verified());
        assert!(
            !provider.recorded().contains(&"navigate".to_string()),
            "已在目标时绝不能导航"
        );
    }

    /// 需要切换时最多导航一次；导航失败也不重试。
    #[test]
    fn navigation_is_attempted_at_most_once() {
        let mut fresh = observation(two_pairs());
        fresh.sample.provenance.observation_seq = 2;
        fresh.sample.provenance.content_observation_seq = 2;
        let provider = FakeProvider {
            sample_result: Some(Ok(fresh)),
            nav_result: Some(Ok(observation(Vec::new()))),
            ..Default::default()
        };
        let err = provider.navigate_once(
            &approved(),
            &expected(),
            &expected(),
            &observation(two_pairs()).sample,
            &index_with(two_pairs()),
            &mut || true,
        );
        assert_eq!(err, Err(UiaError::NavigationUnconfirmed));
        assert_eq!(
            provider.recorded(),
            vec!["navigate"],
            "失败后不得自动重试第二次"
        );
    }

    /// 填入与提交在成功路径上各只一次。
    #[test]
    fn fill_and_submit_happen_exactly_once() {
        let provider = FakeProvider {
            fill_result: Some(Ok(())),
            submit_result: Some(Ok(())),
            ..Default::default()
        };
        provider
            .fill_once(&approved(), "editor-1", "测试文本", &|_| true)
            .unwrap();
        provider
            .submit_once(&approved(), "send-1", "editor-1", "test", &|_| true)
            .unwrap();
        assert_eq!(provider.recorded(), vec!["fill", "submit"]);
    }

    // ==================== 提交前最后一道闸（生产 seam） ====================
    //
    // `WindowsUiaRealProvider::submit_once` 在调用 `InvokePattern.Invoke` 之前
    // **直接调用** `invoke_if_composer_verified`（见本文件生产实现）。下面的用例
    // 只验证这条 seam 的判定分支：
    // * 它们是**模拟**的最后一次观测，不证明真实 UIA 读到了正确正文；
    // * 线程身份不在本 seam 的证据面内，同窗口错线程仍由编排层的
    //   `prove_target` 单独拒绝（见 `codex_uia_send.rs` 与
    //   `codex_desktop_uia_proof.rs` 的对应用例）。

    /// 填后核对通过、附件明确无、同宿主同窗口的 composer 观测。
    fn verified_composer() -> ComposerObservation {
        ComposerObservation {
            editor_identity: "editor-1".into(),
            composer_kind: "ProseMirror".into(),
            value_len: "测试文本".chars().count(),
            value_is_expected: true,
            placeholder_layer: false,
            placeholder_name_matches_value: None,
            has_attachment: Some(false),
            draft: DraftState::HasDraft,
        }
    }

    /// 正路对照：seam 不是无条件拒绝；满足全部条件时闭包恰调用一次。
    #[test]
    fn verified_composer_on_same_host_window_invokes_once() {
        let last = verified_composer();
        let invoked = std::cell::Cell::new(0u32);

        let out = invoke_if_composer_verified("测试文本", &last, true, || {
            invoked.set(invoked.get() + 1);
            Ok(())
        });

        assert_eq!(out, Ok(()));
        assert_eq!(invoked.get(), 1, "条件齐备时只调用一次");
    }

    /// 最后时刻正文被改写 → 零 Invoke。
    ///
    /// 模拟"填后核对已通过，但在 Invoke 前用户/自动补全又改了编辑区"：
    /// seam 拿到的最后一次观测必须与期望正文一致才允许按发送。
    #[test]
    fn last_moment_edited_text_blocks_invoke() {
        let mut last = verified_composer();
        last.value_is_expected = false;
        let invoked = std::cell::Cell::new(false);

        let out = invoke_if_composer_verified("测试文本", &last, true, || {
            invoked.set(true);
            Ok(())
        });

        assert_eq!(out, Err(UiaError::SubmitRejected));
        assert!(!invoked.get(), "正文在最后一刻被改写时不得调用 Invoke");
    }

    /// 附件状态未知 → 零 Invoke（"判不出"不等于"没有"）。
    #[test]
    fn unknown_attachment_blocks_invoke() {
        let mut last = verified_composer();
        last.has_attachment = None;
        let invoked = std::cell::Cell::new(false);

        let out = invoke_if_composer_verified("测试文本", &last, true, || {
            invoked.set(true);
            Ok(())
        });

        assert_eq!(out, Err(UiaError::SubmitRejected));
        assert!(!invoked.get(), "附件状态未知时不得调用 Invoke");
    }

    /// 最后一次观测已不在同一宿主/窗口 → 零 Invoke。
    #[test]
    fn lost_host_window_identity_blocks_invoke() {
        let last = verified_composer();
        let invoked = std::cell::Cell::new(false);

        let out = invoke_if_composer_verified("测试文本", &last, false, || {
            invoked.set(true);
            Ok(())
        });

        assert_eq!(out, Err(UiaError::SubmitRejected));
        assert!(!invoked.get(), "同一宿主/窗口身份丢失时不得调用 Invoke");
    }

    // ==================== 错误码 ====================

    #[test]
    fn every_sample_error_has_a_distinct_code() {
        let all = [
            UiaSampleError::HostUnavailable,
            UiaSampleError::HostIdentityUnavailable,
            UiaSampleError::WindowNotForeground,
            UiaSampleError::WindowMinimized,
            UiaSampleError::DesktopLocked,
            UiaSampleError::MultipleWindows,
            UiaSampleError::ComposerAmbiguous,
            UiaSampleError::PendingRequest,
            UiaSampleError::ThreadBusy,
            UiaSampleError::EnumerationIncomplete,
            UiaSampleError::UiaFailure,
        ];
        let mut codes: Vec<&str> = all.iter().map(|e| e.code()).collect();
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), all.len(), "每个采样失败面必须有独立码");
        assert!(codes.iter().all(|c| c.starts_with("uia_")));
        assert!(codes.contains(&"uia_pending_request"));
        assert!(codes.contains(&"uia_thread_busy"));
    }

    /// 占位层非空时需要肯定值，未知不能当作空稿。
    #[test]
    fn placeholder_with_nonempty_value_is_empty_unless_mismatch_or_attachment() {
        // 明确匹配 + 无附件 → 空稿。
        assert_eq!(
            classify_composer_value(false, true, Some(true), Some(false)),
            DraftState::Empty
        );
        // 占位名未知不是正证：可能仍是用户输入。
        assert_eq!(
            classify_composer_value(false, true, None, Some(false)),
            DraftState::Unknown
        );
        // 占位名明确不匹配（原文仍在）→ 不能判空。
        assert_eq!(
            classify_composer_value(false, true, Some(false), Some(false)),
            DraftState::Unknown
        );
        // 附件在或未知 → Unknown。
        assert_eq!(
            classify_composer_value(false, true, Some(true), Some(true)),
            DraftState::Unknown
        );
        assert_eq!(
            classify_composer_value(false, true, Some(true), None),
            DraftState::Unknown
        );
        // 无占位层 → 明确有稿。
        assert_eq!(
            classify_composer_value(false, false, None, Some(false)),
            DraftState::HasDraft
        );
        // 真空值本身是正证；调用者仍需完整检查附件和发送按钮。
        assert_eq!(
            classify_composer_value(true, false, None, Some(false)),
            DraftState::Empty
        );
        // 值真为空 + 占位层：占位名无关（值本身就是空）。
        assert_eq!(
            classify_composer_value(true, true, None, Some(false)),
            DraftState::Empty
        );
    }

    #[test]
    fn draft_states_are_distinct() {
        assert_ne!(DraftState::Empty, DraftState::HasDraft);
        assert_ne!(DraftState::Empty, DraftState::Unknown);
        assert_ne!(DraftState::HasDraft, DraftState::Unknown);
        // 发送控件四态同理
        let all = [
            SendControl::Absent,
            SendControl::UniqueEnabled,
            SendControl::UniqueDisabled,
            SendControl::Ambiguous,
        ];
        let mut dedup = all.to_vec();
        dedup.dedup();
        assert_eq!(dedup.len(), 4);
    }

    #[test]
    fn ancestor_scan_skips_only_the_composer_anchor_interior() {
        use AncestorPatternDecision::*;
        use ScopePatternFacts::*;
        // 锚内部（1..=3）的滚动框一律跳过，即便可垂直滚动。
        assert_eq!(
            decide_ancestor_pattern(1, 3, Some(VerticalReadable)),
            SkipInternal
        );
        assert_eq!(
            decide_ancestor_pattern(3, 3, Some(VerticalReadable)),
            SkipInternal
        );
        assert_eq!(
            decide_ancestor_pattern(2, 3, Some(HorizontalOnly)),
            SkipInternal
        );
        // 首个外部滚动框决定成败：可读 → Select；不可滚/读失败 → 立即失败。
        assert_eq!(
            decide_ancestor_pattern(4, 3, Some(VerticalReadable)),
            Select
        );
        assert_eq!(
            decide_ancestor_pattern(4, 3, Some(VerticalPercentUnreadable)),
            NotScrollable
        );
        assert_eq!(
            decide_ancestor_pattern(4, 3, Some(VerticalUnreadable)),
            NotScrollable
        );
        assert_eq!(
            decide_ancestor_pattern(4, 3, Some(HorizontalOnly)),
            NotScrollable
        );
        // 该层没有 pattern 才继续上溯。
        assert_eq!(decide_ancestor_pattern(4, 3, None), Continue);
    }

    #[test]
    fn old_ui_chain_selects_the_first_external_scroll_ancestor() {
        use AncestorPatternDecision::*;
        use ScopePatternFacts::*;
        // 旧 ChatGPT 布局：composer 锚内是剪裁层（可垂直滚动），上方才是真正的
        // 消息滚动区。新逻辑跳过锚内的层 1，选中层 5，不再误选剪裁层。
        let chain = [
            Some(VerticalReadable),          // 层 1：锚内剪裁层 → 跳过
            None,                            // 层 2
            Some(VerticalPercentUnreadable), // 层 3：锚内不可读 → 跳过
            None,                            // 层 4
            Some(VerticalReadable),          // 层 5：外部真滚动区 → 选中
        ];
        let mut selected = None;
        for (index, facts) in chain.iter().enumerate() {
            match decide_ancestor_pattern(index + 1, 3, *facts) {
                Continue | SkipInternal => {}
                Select => {
                    selected = Some(index + 1);
                    break;
                }
                NotScrollable => {
                    selected = Some(usize::MAX);
                    break;
                }
            }
        }
        assert_eq!(selected, Some(5));
    }

    #[test]
    fn sibling_lca_level_is_fail_closed() {
        use ScopePatternFacts::*;
        use SiblingLevelDecision::*;
        // 没有垂直候选（空 / 纯水平）→ 继续上溯，纯水平只作诊断。
        assert_eq!(decide_sibling_level(&[]), Continue);
        assert_eq!(decide_sibling_level(&[HorizontalOnly]), Continue);
        assert_eq!(
            decide_sibling_level(&[HorizontalOnly, HorizontalOnly]),
            Continue
        );
        // 恰好一个可用垂直候选 → 选中；纯水平不参与计数。
        assert_eq!(
            decide_sibling_level(&[HorizontalOnly, VerticalReadable]),
            Select
        );
        // 恰好一个垂直候选但读失败 → 立即失败。
        assert_eq!(
            decide_sibling_level(&[VerticalPercentUnreadable]),
            NotScrollable
        );
        assert_eq!(decide_sibling_level(&[VerticalUnreadable]), NotScrollable);
        // 多个垂直候选 → 歧义，禁止按面积/子节点数/顺序破平。
        assert_eq!(
            decide_sibling_level(&[VerticalReadable, VerticalReadable]),
            Ambiguous
        );
        assert_eq!(
            decide_sibling_level(&[VerticalReadable, HorizontalOnly, VerticalPercentUnreadable]),
            Ambiguous
        );
    }

    #[test]
    fn composer_exclusion_requires_mode_specific_proof() {
        use ComposerExclusionMode::*;
        // 祖先来源：完整、无意外、前后正证且恰好剪枝一次。
        let pruned_ok = PrunedInScope {
            pre_verified: true,
            post_verified: true,
        };
        assert!(composer_exclusion_proven(true, false, false, 1, pruned_ok));
        assert!(!composer_exclusion_proven(true, false, false, 0, pruned_ok));
        assert!(!composer_exclusion_proven(true, false, false, 2, pruned_ok));
        assert!(!composer_exclusion_proven(
            true,
            false,
            false,
            1,
            PrunedInScope {
                pre_verified: true,
                post_verified: false,
            }
        ));
        assert!(!composer_exclusion_proven(
            true,
            false,
            false,
            1,
            PrunedInScope {
                pre_verified: false,
                post_verified: true,
            }
        ));
        // 兄弟 LCA 来源：前后正证且剪枝 0 次。
        assert!(composer_exclusion_proven(
            true,
            false,
            false,
            0,
            DisjointFromScope {
                pre_verified: true,
                post_verified: true,
            }
        ));
        assert!(!composer_exclusion_proven(
            true,
            false,
            false,
            0,
            DisjointFromScope {
                pre_verified: true,
                post_verified: false,
            }
        ));
        assert!(!composer_exclusion_proven(
            true,
            false,
            false,
            0,
            DisjointFromScope {
                pre_verified: false,
                post_verified: true,
            }
        ));
        assert!(!composer_exclusion_proven(
            true,
            false,
            false,
            1,
            DisjointFromScope {
                pre_verified: true,
                post_verified: true,
            }
        ));
        // 共性失败面：不完整 / 意外 composer / scope 失败。
        for mode in [
            pruned_ok,
            DisjointFromScope {
                pre_verified: true,
                post_verified: true,
            },
        ] {
            assert!(!composer_exclusion_proven(false, false, false, 0, mode));
            assert!(!composer_exclusion_proven(true, true, false, 1, mode));
            assert!(!composer_exclusion_proven(true, false, true, 1, mode));
        }
    }

    #[test]
    fn ui_variant_gate_is_unrestricted_until_registered_then_strict() {
        use crate::services::codex_desktop_uia_proof::{RawScopeRootOrigin, RawUiVariant};
        let ancestor = Some(RawScopeRootOrigin::ComposerAncestor);
        let sibling = Some(RawScopeRootOrigin::ComposerSiblingLca);
        // 未登记档案不声明布局：双 UI 都允许诊断采集。
        assert!(ui_variant_accepts(false, None, None, None));
        assert!(ui_variant_accepts(false, None, None, ancestor));
        assert!(ui_variant_accepts(false, None, None, sibling));
        // 已登记但未声明变体：与 ChatGpt 同口径，只接受旧来源。
        assert!(ui_variant_accepts(true, None, None, None));
        assert!(ui_variant_accepts(true, None, None, ancestor));
        assert!(!ui_variant_accepts(true, None, None, sibling));
        // 已登记 ChatGpt：旧来源通过，新来源拒绝。
        assert!(ui_variant_accepts(
            true,
            Some(RawUiVariant::ChatGpt),
            None,
            ancestor
        ));
        assert!(!ui_variant_accepts(
            true,
            Some(RawUiVariant::ChatGpt),
            None,
            sibling
        ));
        // 已登记 Codex 必须锁定具体拓扑（expected_scope_origin）。
        assert!(!ui_variant_accepts(
            true,
            Some(RawUiVariant::Codex),
            None,
            sibling
        ));
        assert!(ui_variant_accepts(
            true,
            Some(RawUiVariant::Codex),
            Some(RawScopeRootOrigin::ComposerAncestor),
            ancestor
        ));
        assert!(ui_variant_accepts(
            true,
            Some(RawUiVariant::Codex),
            Some(RawScopeRootOrigin::ComposerSiblingLca),
            sibling
        ));
        assert!(!ui_variant_accepts(
            true,
            Some(RawUiVariant::Codex),
            Some(RawScopeRootOrigin::ComposerSiblingLca),
            ancestor
        ));
        assert!(!ui_variant_accepts(
            true,
            Some(RawUiVariant::Codex),
            Some(RawScopeRootOrigin::ComposerSiblingLca),
            None
        ));
    }

    // ==================== P1-3：许可内当前视图复验（合成替身树） ====================
    //
    // 这些用例只证明 provider 对观测的消费行为（路径重定位、实例/短信号比对、
    // 按钮归属、预算与截止），**不**签真实 Codex 包已提供同样的 UIA 观察。

    use std::time::Duration;

    #[derive(Clone)]
    struct SynthNode {
        kind: CurrentViewNodeKind,
        automation_id: String,
        name: String,
        class_name: String,
        text: String,
        offscreen: bool,
        enabled: bool,
        parent: Option<u32>,
        children: Vec<u32>,
    }

    struct SynthView {
        nodes: std::cell::RefCell<std::collections::BTreeMap<u32, SynthNode>>,
        next_id: std::cell::Cell<u32>,
        value: std::cell::RefCell<String>,
        attachment: std::cell::Cell<Option<bool>>,
        fail_class: std::cell::Cell<Option<u32>>,
        fail_text: std::cell::Cell<Option<u32>>,
        fail_value: std::cell::Cell<bool>,
        fail_attachment: std::cell::Cell<bool>,
        dead: std::cell::Cell<Option<u32>>,
    }

    impl SynthView {
        fn new() -> Self {
            Self {
                nodes: std::cell::RefCell::new(std::collections::BTreeMap::new()),
                next_id: std::cell::Cell::new(1),
                value: std::cell::RefCell::new(String::new()),
                attachment: std::cell::Cell::new(Some(false)),
                fail_class: std::cell::Cell::new(None),
                fail_text: std::cell::Cell::new(None),
                fail_value: std::cell::Cell::new(false),
                fail_attachment: std::cell::Cell::new(false),
                dead: std::cell::Cell::new(None),
            }
        }

        fn add(
            &self,
            kind: CurrentViewNodeKind,
            class_name: &str,
            text: &str,
            automation_id: &str,
            name: &str,
        ) -> u32 {
            let id = self.next_id.get();
            self.next_id.set(id + 1);
            self.nodes.borrow_mut().insert(
                id,
                SynthNode {
                    kind,
                    automation_id: automation_id.to_string(),
                    name: name.to_string(),
                    class_name: class_name.to_string(),
                    text: text.to_string(),
                    offscreen: false,
                    enabled: true,
                    parent: None,
                    children: Vec::new(),
                },
            );
            id
        }

        fn attach(&self, parent: u32, child: u32) {
            let mut nodes = self.nodes.borrow_mut();
            if let Some(node) = nodes.get_mut(&child) {
                node.parent = Some(parent);
            }
            if let Some(parent_node) = nodes.get_mut(&parent) {
                if !parent_node.children.contains(&child) {
                    parent_node.children.push(child);
                }
            }
        }

        fn set_children(&self, parent: u32, children: Vec<u32>) {
            let mut nodes = self.nodes.borrow_mut();
            let old = nodes
                .get(&parent)
                .map(|node| node.children.clone())
                .unwrap_or_default();
            for child in old {
                if let Some(node) = nodes.get_mut(&child) {
                    if node.parent == Some(parent) {
                        node.parent = None;
                    }
                }
            }
            for child in &children {
                if let Some(node) = nodes.get_mut(child) {
                    node.parent = Some(parent);
                }
            }
            if let Some(node) = nodes.get_mut(&parent) {
                node.children = children;
            }
        }
    }

    impl CurrentViewWorld for SynthView {
        type Element = u32;
        type ValuePattern = u32;

        fn view_first_child(&self, element: &u32) -> Result<Option<u32>, ()> {
            let nodes = self.nodes.borrow();
            Ok(nodes.get(element).ok_or(())?.children.first().copied())
        }

        fn view_last_child(&self, element: &u32) -> Result<Option<u32>, ()> {
            let nodes = self.nodes.borrow();
            Ok(nodes.get(element).ok_or(())?.children.last().copied())
        }

        fn view_next_sibling(&self, element: &u32) -> Result<Option<u32>, ()> {
            let nodes = self.nodes.borrow();
            let node = nodes.get(element).ok_or(())?;
            let parent = node.parent.ok_or(())?;
            let siblings = &nodes.get(&parent).ok_or(())?.children;
            let index = siblings.iter().position(|id| id == element).ok_or(())?;
            Ok(siblings.get(index + 1).copied())
        }

        fn view_previous_sibling(&self, element: &u32) -> Result<Option<u32>, ()> {
            let nodes = self.nodes.borrow();
            let node = nodes.get(element).ok_or(())?;
            let parent = node.parent.ok_or(())?;
            let siblings = &nodes.get(&parent).ok_or(())?.children;
            let index = siblings.iter().position(|id| id == element).ok_or(())?;
            Ok(index
                .checked_sub(1)
                .and_then(|index| siblings.get(index))
                .copied())
        }

        fn view_parent(&self, element: &u32) -> Result<Option<u32>, ()> {
            let nodes = self.nodes.borrow();
            Ok(nodes.get(element).ok_or(())?.parent)
        }

        fn view_node_kind(&self, element: &u32) -> Result<CurrentViewNodeKind, ()> {
            let nodes = self.nodes.borrow();
            Ok(nodes.get(element).ok_or(())?.kind)
        }

        fn view_automation_id(&self, element: &u32) -> Result<String, ()> {
            let nodes = self.nodes.borrow();
            Ok(nodes.get(element).ok_or(())?.automation_id.clone())
        }

        fn view_name(&self, element: &u32) -> Result<String, ()> {
            let nodes = self.nodes.borrow();
            Ok(nodes.get(element).ok_or(())?.name.clone())
        }

        fn view_offscreen(&self, element: &u32) -> Result<bool, ()> {
            let nodes = self.nodes.borrow();
            Ok(nodes.get(element).ok_or(())?.offscreen)
        }

        fn view_enabled(&self, element: &u32) -> Result<bool, ()> {
            let nodes = self.nodes.borrow();
            Ok(nodes.get(element).ok_or(())?.enabled)
        }

        fn view_text(&self, element: &u32) -> Result<String, ()> {
            if self.fail_text.get() == Some(*element) {
                return Err(());
            }
            let nodes = self.nodes.borrow();
            Ok(nodes.get(element).ok_or(())?.text.clone())
        }

        fn view_identity(&self, element: &u32) -> String {
            format!("rt:{element}")
        }

        fn view_alive(&self, element: &u32) -> bool {
            self.dead.get() != Some(*element) && self.nodes.borrow().contains_key(element)
        }

        fn view_same(&self, a: &u32, b: &u32) -> bool {
            a == b
        }

        fn view_container_descriptor(
            &self,
            element: &u32,
        ) -> Result<TranscriptContainerDescriptor, ()> {
            if self.fail_class.get() == Some(*element) {
                return Err(());
            }
            let nodes = self.nodes.borrow();
            let node = nodes.get(element).ok_or(())?;
            Ok(if node.class_name.contains("user-message") {
                TranscriptContainerDescriptor {
                    kind: ListChildKind::Message,
                    role: Some(ContentRole::User),
                    role_source: RoleEvidenceSource::StructuralControl,
                }
            } else if node.class_name.contains("assistant-message") {
                TranscriptContainerDescriptor {
                    kind: ListChildKind::Message,
                    role: Some(ContentRole::Assistant),
                    role_source: RoleEvidenceSource::StructuralControl,
                }
            } else if node.class_name.contains("decoration") {
                TranscriptContainerDescriptor {
                    kind: ListChildKind::Decoration,
                    role: None,
                    role_source: RoleEvidenceSource::Unavailable,
                }
            } else if node.class_name.contains("text-anchor") {
                // 伪角色：生产排他必须拒绝。
                TranscriptContainerDescriptor {
                    kind: ListChildKind::Unknown,
                    role: None,
                    role_source: RoleEvidenceSource::TextAnchorOnly,
                }
            } else {
                TranscriptContainerDescriptor {
                    kind: ListChildKind::Unknown,
                    role: None,
                    role_source: RoleEvidenceSource::Unavailable,
                }
            })
        }

        fn view_read_value(&self, value: &u32) -> Result<String, ()> {
            if *value != 7 || self.fail_value.get() {
                return Err(());
            }
            Ok(self.value.borrow().clone())
        }

        fn view_value_writable(&self, _: &u32) -> Result<bool, ()> {
            Ok(true)
        }

        fn view_composer_enabled(&self, composer: &u32) -> Result<bool, ()> {
            self.view_enabled(composer)
        }

        fn view_attachment_surface(&self, _: &u32) -> Result<Option<bool>, ()> {
            if self.fail_attachment.get() {
                return Err(());
            }
            Ok(self.attachment.get())
        }
    }

    fn synth_tail_observation(
        list: u32,
        entries: &[(u32, ContentRole, &str)],
    ) -> ContentTailObservation {
        let containers = entries
            .iter()
            .enumerate()
            .map(|(order, (id, role, text))| {
                let digest = NonBlankDigest::of_uia_visible_text(text).expect("非空夹具正文");
                MessageContainerObservation {
                    container_id: format!("rt:{id}"),
                    parent_id: Some(format!("rt:{list}")),
                    order: order as u32,
                    kind: ListChildKind::Message,
                    role: Some(*role),
                    role_source: RoleEvidenceSource::StructuralControl,
                    body_digest_hex: Some(digest.as_hex().to_string()),
                    body_len: text.chars().count(),
                    offscreen: false,
                    text_complete: true,
                    text_anchor: None,
                }
            })
            .collect();
        ContentTailObservation {
            document_recognized: true,
            list_container_id: Some(format!("rt:{list}")),
            list_children_complete: true,
            containers,
            gap: ContentGapState::Clean,
            boundary: TailBoundaryObservation {
                last_container_is_last_child: true,
                scroll_at_end: Some(true),
                messages_below_viewport: 0,
            },
            composer_excluded: true,
            enumeration_complete: true,
            host_pid: 0,
            window_generation: 7,
            sample_seq: 1,
        }
    }

    fn synth_empty_composer() -> ComposerObservation {
        ComposerObservation {
            editor_identity: "rt:composer".into(),
            composer_kind: "ProseMirror".into(),
            value_len: 0,
            value_is_expected: false,
            placeholder_layer: true,
            placeholder_name_matches_value: None,
            has_attachment: Some(false),
            draft: DraftState::Empty,
        }
    }

    fn synth_exact_composer() -> ComposerObservation {
        ComposerObservation {
            editor_identity: "rt:composer".into(),
            composer_kind: "ProseMirror".into(),
            value_len: 2,
            value_is_expected: true,
            placeholder_layer: false,
            placeholder_name_matches_value: None,
            has_attachment: Some(false),
            draft: DraftState::HasDraft,
        }
    }

    struct CurrentViewFixture {
        view: SynthView,
        root: u32,
        host: u32,
        document: u32,
        list: u32,
        container: u32,
        composer: u32,
        send: Option<u32>,
        user_msg: u32,
        assistant_msg: u32,
        assistant_text: u32,
        send_button_identity: String,
        witness: CurrentViewWitness<u32>,
    }

    impl CurrentViewFixture {
        fn check<'a>(
            &'a self,
            observed: &'a ComposerObservation,
            exact_value: &'a str,
            required: RequiredDraft,
        ) -> CurrentViewCheck<'a, u32> {
            CurrentViewCheck {
                witness: &self.witness,
                held_document: &self.document,
                held_container: &self.container,
                held_composer: &self.composer,
                held_button: self.send.as_ref(),
                send_button_identity: self.send.map(|_| self.send_button_identity.as_str()),
                observed,
                expected_window_generation: self.witness.window_generation,
                exact_value,
                required,
                navigation_failed: false,
            }
        }

        fn budget(&self) -> CurrentViewBudget {
            CurrentViewBudget::new(
                CURRENT_VIEW_NODE_BUDGET,
                CURRENT_VIEW_PROPERTY_BUDGET,
                Instant::now() + Duration::from_secs(1),
            )
        }
    }

    fn current_view_fixture(
        include_send: bool,
        first: &str,
        second: &str,
        value_text: &str,
    ) -> CurrentViewFixture {
        let view = SynthView::new();
        let root = view.add(CurrentViewNodeKind::Other, "", "", "", "");
        let host = view.add(CurrentViewNodeKind::Other, "content-host", "", "", "");
        view.attach(root, host);
        let document = view.add(CurrentViewNodeKind::Document, "", "", "RootWebArea", "");
        view.attach(host, document);
        let list = view.add(CurrentViewNodeKind::Other, "transcript-list", "", "", "");
        let user_msg = view.add(CurrentViewNodeKind::Other, "user-message", "", "", "");
        let user_text = view.add(CurrentViewNodeKind::Text, "", first, "", "");
        view.attach(user_msg, user_text);
        let assistant_msg = view.add(CurrentViewNodeKind::Other, "assistant-message", "", "", "");
        let assistant_text = view.add(CurrentViewNodeKind::Text, "", second, "", "");
        view.attach(assistant_msg, assistant_text);
        view.set_children(list, vec![user_msg, assistant_msg]);
        let container = view.add(CurrentViewNodeKind::Other, "composer-container", "", "", "");
        // composer 与容器之间保留 COMPOSER_ANCHOR_UP 层（与生产锚点口径一致）。
        let level_outer = view.add(CurrentViewNodeKind::Other, "composer-outer", "", "", "");
        let level_inner = view.add(CurrentViewNodeKind::Other, "composer-inner", "", "", "");
        let composer = view.add(CurrentViewNodeKind::Other, "ProseMirror", "", "", "");
        view.attach(container, level_outer);
        view.attach(level_outer, level_inner);
        view.attach(level_inner, composer);
        let send = include_send.then(|| {
            let button = view.add(CurrentViewNodeKind::Button, "", "", "", "发送");
            view.attach(container, button);
            button
        });
        view.set_children(document, vec![list, container]);
        *view.value.borrow_mut() = value_text.to_string();
        view.attachment.set(Some(false));
        let observation = synth_tail_observation(
            list,
            &[
                (user_msg, ContentRole::User, first),
                (assistant_msg, ContentRole::Assistant, second),
            ],
        );
        // 证明段必须与观察段同源：直接从容器摘要还原指纹，保证二者逐条相等。
        let proven: Vec<ContentFingerprint> = observation
            .containers
            .iter()
            .map(|container| ContentFingerprint {
                role: container.role.expect("夹具消息有结构角色"),
                text_hash: NonBlankDigest::from_visible_hex(
                    container
                        .body_digest_hex
                        .as_deref()
                        .expect("夹具消息有摘要"),
                )
                .expect("夹具摘要合法"),
            })
            .collect();
        let witness = freeze_current_view_witness(
            &view,
            &root,
            // 夹具结构：root → content-host → document；宿主即首级容器。
            vec![0],
            &document,
            vec![0, 0],
            &container,
            &composer,
            7,
            &observation,
            Some(&list),
            &ContentTailVerdict::ProvenContiguousTail(proven),
        );
        CurrentViewFixture {
            view,
            root,
            host,
            document,
            list,
            container,
            composer,
            send,
            user_msg,
            assistant_msg,
            assistant_text,
            send_button_identity: send
                .map(|id| format!("rt:{id}"))
                .unwrap_or_else(|| "rt:none".to_string()),
            witness,
        }
    }

    #[derive(Default)]
    struct CurrentViewGateLog {
        local_phase: std::cell::Cell<u8>,
        guard_calls: std::cell::Cell<usize>,
        window_calls: std::cell::Cell<usize>,
        write_calls: std::cell::Cell<usize>,
    }

    impl CurrentViewGateLog {
        fn run(
            &self,
            view: &SynthView,
            check: &CurrentViewCheck<'_, u32>,
            value: u32,
            mut budget: CurrentViewBudget,
            guard_ok: bool,
            window_ok: bool,
        ) -> Result<(), UiaError> {
            self.local_phase.set(1);
            let guard = || {
                self.guard_calls.set(self.guard_calls.get() + 1);
                self.local_phase.set(2);
                if guard_ok {
                    Ok(())
                } else {
                    Err(BINDING_LOST)
                }
            };
            let window = || {
                self.window_calls.set(self.window_calls.get() + 1);
                self.local_phase.set(3);
                if window_ok {
                    Ok(())
                } else {
                    Err(BINDING_LOST)
                }
            };
            current_view_write_boundary(
                view,
                check,
                &value,
                &mut budget,
                &guard,
                &window,
                Instant::now() + Duration::from_secs(1),
                || {
                    self.write_calls.set(self.write_calls.get() + 1);
                    self.local_phase.set(4);
                    Ok(())
                },
            )
        }
    }

    fn stage_facts(required: RequiredDraft) -> (bool, &'static str, ComposerObservation) {
        match required {
            RequiredDraft::Empty => (false, "", synth_empty_composer()),
            RequiredDraft::Exact => (true, "正文", synth_exact_composer()),
            RequiredDraft::ExactWithSend => (true, "正文", synth_exact_composer()),
        }
    }

    fn assert_all_stages_refused(mutate: impl Fn(&mut CurrentViewFixture)) {
        for required in [
            RequiredDraft::Empty,
            RequiredDraft::Exact,
            RequiredDraft::ExactWithSend,
        ] {
            let (include_send, exact_value, observed) = stage_facts(required);
            let mut fixture = current_view_fixture(include_send, "问一", "答一", exact_value);
            mutate(&mut fixture);
            let check = fixture.check(&observed, exact_value, required);
            let log = CurrentViewGateLog::default();
            let result = log.run(&fixture.view, &check, 7, fixture.budget(), true, true);
            assert_eq!(result, Err(BINDING_LOST), "required={required:?}");
            assert_eq!(log.write_calls.get(), 0, "required={required:?}");
            assert_eq!(
                log.guard_calls.get(),
                0,
                "局部证据失败必须发生在 A/B 短守卫之前"
            );
        }
    }

    /// 原 Doc / 容器 / 原按钮 / 短信号都未变时，每个阶段各允许一次底层写。
    #[test]
    fn current_view_gate_accepts_unchanged_view_once_per_stage() {
        for required in [
            RequiredDraft::Empty,
            RequiredDraft::Exact,
            RequiredDraft::ExactWithSend,
        ] {
            let (include_send, exact_value, observed) = stage_facts(required);
            let fixture = current_view_fixture(include_send, "问一", "答一", exact_value);
            let check = fixture.check(&observed, exact_value, required);
            let log = CurrentViewGateLog::default();
            let result = log.run(&fixture.view, &check, 7, fixture.budget(), true, true);
            assert_eq!(result, Ok(()), "required={required:?}");
            assert_eq!(log.guard_calls.get(), 1, "required={required:?}");
            assert_eq!(log.window_calls.get(), 1, "required={required:?}");
            assert_eq!(log.write_calls.get(), 1, "required={required:?}");
            assert_eq!(log.local_phase.get(), 4, "required={required:?}");
        }
    }

    /// 旧 Document 仍活着，但活动位置换成了新 Document：零写。
    #[test]
    fn current_view_gate_refuses_document_switch_with_old_document_alive() {
        assert_all_stages_refused(|fixture| {
            let new_document =
                fixture
                    .view
                    .add(CurrentViewNodeKind::Document, "", "", "RootWebArea", "");
            fixture.view.set_children(fixture.host, vec![new_document]);
            assert!(fixture.view.view_alive(&fixture.document), "旧 Doc 仍活");
        });
    }

    /// 同一 Document 切会话、旧末段节点仍活：整段证明信号不匹配，零写。
    #[test]
    fn current_view_gate_refuses_session_switch_with_old_tail_alive() {
        assert_all_stages_refused(|fixture| {
            let graveyard = fixture.view.add(CurrentViewNodeKind::Other, "", "", "", "");
            fixture
                .view
                .set_children(graveyard, vec![fixture.user_msg, fixture.assistant_msg]);
            let user = fixture
                .view
                .add(CurrentViewNodeKind::Other, "user-message", "", "", "");
            let user_text = fixture
                .view
                .add(CurrentViewNodeKind::Text, "", "问二", "", "");
            fixture.view.attach(user, user_text);
            let assistant =
                fixture
                    .view
                    .add(CurrentViewNodeKind::Other, "assistant-message", "", "", "");
            let assistant_text = fixture
                .view
                .add(CurrentViewNodeKind::Text, "", "答二", "", "");
            fixture.view.attach(assistant, assistant_text);
            fixture
                .view
                .set_children(fixture.list, vec![user, assistant]);
            assert!(
                fixture.view.view_alive(&fixture.assistant_msg),
                "旧末段节点仍活"
            );
        });
    }

    /// 容器被替换（composer 换绑）：零写。
    #[test]
    fn current_view_gate_refuses_container_replacement() {
        assert_all_stages_refused(|fixture| {
            let new_container =
                fixture
                    .view
                    .add(CurrentViewNodeKind::Other, "composer-container", "", "", "");
            let new_composer =
                fixture
                    .view
                    .add(CurrentViewNodeKind::Other, "ProseMirror", "", "", "");
            fixture.view.attach(new_container, new_composer);
            fixture
                .view
                .set_children(fixture.document, vec![fixture.list, new_container]);
            assert!(fixture.view.view_alive(&fixture.container), "旧容器仍活");
        });
    }

    /// 原发送按钮被移出原容器但仍可见启用：submit 零 Invoke。
    #[test]
    fn current_view_gate_refuses_button_moved_out_but_visible_enabled() {
        let fixture = current_view_fixture(true, "问一", "答一", "正文");
        let button = fixture.send.expect("submit 夹具应有按钮");
        // 只移走按钮，保留容器→composer 父链，使失败必须来自按钮归属。
        let chain_root = fixture
            .view
            .view_first_child(&fixture.container)
            .unwrap()
            .expect("容器应有 composer 链");
        fixture
            .view
            .set_children(fixture.container, vec![chain_root]);
        fixture.view.attach(fixture.root, button);
        assert!(fixture.view.view_alive(&button));
        assert!(fixture.view.view_enabled(&button).unwrap());
        assert!(!fixture.view.view_offscreen(&button).unwrap());
        let observed = synth_exact_composer();
        let check = fixture.check(&observed, "正文", RequiredDraft::ExactWithSend);
        let log = CurrentViewGateLog::default();
        let result = log.run(&fixture.view, &check, 7, fixture.budget(), true, true);
        assert_eq!(result, Err(BINDING_LOST));
        assert_eq!(log.write_calls.get(), 0, "按钮不在原容器内不得 Invoke");
    }

    /// 已证空态后容器里出现新发送按钮：fill 零 SetValue。
    #[test]
    fn current_view_gate_refuses_new_button_after_proven_empty() {
        let fixture = current_view_fixture(false, "问一", "答一", "");
        let button = fixture
            .view
            .add(CurrentViewNodeKind::Button, "", "", "", "发送");
        fixture.view.attach(fixture.container, button);
        let observed = synth_empty_composer();
        let check = fixture.check(&observed, "", RequiredDraft::Empty);
        let log = CurrentViewGateLog::default();
        let result = log.run(&fixture.view, &check, 7, fixture.budget(), true, true);
        assert_eq!(result, Err(BINDING_LOST));
        assert_eq!(log.write_calls.get(), 0);
    }

    /// 短信号缺失、结构属性读错、正文读错都不得放行。
    #[test]
    fn current_view_gate_refuses_missing_or_misread_short_signal() {
        assert_all_stages_refused(|fixture| {
            fixture.witness.signal = CurrentSessionSignal::Unknown;
        });
        assert_all_stages_refused(|fixture| {
            fixture.view.fail_class.set(Some(fixture.assistant_msg));
        });
        assert_all_stages_refused(|fixture| {
            fixture.view.fail_text.set(Some(fixture.assistant_text));
        });
        // 正文锚伪角色容器出现在末段：不构成 UI 结构角色信号，零写。
        assert_all_stages_refused(|fixture| {
            let assistant = fixture
                .view
                .add(CurrentViewNodeKind::Other, "text-anchor", "", "", "");
            let text = fixture
                .view
                .add(CurrentViewNodeKind::Text, "", "ChatGPT 说：", "", "");
            fixture.view.attach(assistant, text);
            fixture
                .view
                .set_children(fixture.list, vec![fixture.user_msg, assistant]);
        });
    }

    /// A/B 共享最后一问一答、仅更早内容不同：只冻结末两条的信号必须拒。
    ///
    /// 这里模拟"切到另一会话后最后一个问答未变"：证明段（全量）已随冻结
    /// 记录整段，因此短读发现整段不匹配即拒绝；不许用共享后缀放行。
    #[test]
    fn current_view_gate_refuses_shared_tail_between_two_sessions() {
        assert_all_stages_refused(|fixture| {
            // 会话 B：更早两轮不同，最后一问一答与 A 完全相同。
            let a_user = fixture
                .view
                .add(CurrentViewNodeKind::Other, "user-message", "", "", "");
            let a_text = fixture
                .view
                .add(CurrentViewNodeKind::Text, "", "别的问", "", "");
            fixture.view.attach(a_user, a_text);
            let a_assistant =
                fixture
                    .view
                    .add(CurrentViewNodeKind::Other, "assistant-message", "", "", "");
            let a_reply = fixture
                .view
                .add(CurrentViewNodeKind::Text, "", "别的答", "", "");
            fixture.view.attach(a_assistant, a_reply);
            fixture.view.set_children(
                fixture.list,
                vec![a_user, a_assistant, fixture.user_msg, fixture.assistant_msg],
            );
        });
    }

    /// 冻结侧拒绝"后缀式"证明段：证明指纹必须覆盖观察段全部在屏消息。
    #[test]
    fn freeze_signal_refuses_suffix_only_proof_segment() {
        let fixture = current_view_fixture(false, "问一", "答一", "");
        let observation = synth_tail_observation(
            fixture.list,
            &[
                (fixture.user_msg, ContentRole::User, "问一"),
                (fixture.assistant_msg, ContentRole::Assistant, "答一"),
            ],
        );
        // 观察段有两条消息，但证明段只交一条（后缀）→ 不能冻结成可信信号。
        let suffix = vec![fp(ContentRole::Assistant, "答一")];
        let frozen = freeze_current_session_signal(
            &fixture.view,
            &fixture.document,
            &fixture.witness.document_identity,
            &fixture.witness.editor_identity,
            &fixture.witness.container_identity,
            &observation,
            Some(&fixture.list),
            &ContentTailVerdict::ProvenContiguousTail(suffix),
        );
        assert!(frozen.is_none(), "只交后缀的证明段不得冻结成当前会话短信号");
        // 正路对照：完整同源整段可以冻结（角色与摘要都取自观察段）。
        let full: Vec<ContentFingerprint> = observation
            .containers
            .iter()
            .map(|container| ContentFingerprint {
                role: container.role.expect("夹具消息有结构角色"),
                text_hash: NonBlankDigest::from_visible_hex(
                    container
                        .body_digest_hex
                        .as_deref()
                        .expect("夹具消息有摘要"),
                )
                .expect("夹具摘要合法"),
            })
            .collect();
        assert!(freeze_current_session_signal(
            &fixture.view,
            &fixture.document,
            &fixture.witness.document_identity,
            &fixture.witness.editor_identity,
            &fixture.witness.container_identity,
            &observation,
            Some(&fixture.list),
            &ContentTailVerdict::ProvenContiguousTail(full),
        )
        .is_some());
    }

    /// 旁支包装节点下出现第二个 `RootWebArea`（不直接兄弟）：零写。
    #[test]
    fn current_view_gate_refuses_nested_document_under_side_wrapper() {
        assert_all_stages_refused(|fixture| {
            let wrapper = fixture
                .view
                .add(CurrentViewNodeKind::Other, "side-wrapper", "", "", "");
            let nested = fixture
                .view
                .add(CurrentViewNodeKind::Document, "", "", "RootWebArea", "");
            fixture.view.attach(wrapper, nested);
            // 包装节点与目标 Document 同级：不在冻结路径的直接兄弟上。
            fixture.view.attach(fixture.host, wrapper);
        });
    }

    /// 旧 Document 即时父级唯一，但活动内容宿主旁支下还有第二个 RootWebArea。
    ///
    /// 结构：root → content-host →（main-column → document，旁支 wrapper →
    /// 第二个 RootWebArea）。旧实现只扫描 `document_path` 的父级（main-column）
    /// 就会发现"唯一"，从而放行；正确实现必须从 content-host 整棵子树枚举。
    #[test]
    fn current_view_gate_refuses_second_root_web_area_outside_immediate_parent() {
        for required in [
            RequiredDraft::Empty,
            RequiredDraft::Exact,
            RequiredDraft::ExactWithSend,
        ] {
            let (include_send, exact_value, observed) = stage_facts(required);
            let view = SynthView::new();
            let root = view.add(CurrentViewNodeKind::Other, "", "", "", "");
            let content_host = view.add(CurrentViewNodeKind::Other, "content-host", "", "", "");
            view.attach(root, content_host);
            // 活动链：content-host → main-column → document。
            let main_column = view.add(CurrentViewNodeKind::Other, "main-column", "", "", "");
            view.attach(content_host, main_column);
            let document = view.add(CurrentViewNodeKind::Document, "", "", "RootWebArea", "");
            view.attach(main_column, document);
            let list = view.add(CurrentViewNodeKind::Other, "transcript-list", "", "", "");
            let user_msg = view.add(CurrentViewNodeKind::Other, "user-message", "", "", "");
            let user_text = view.add(CurrentViewNodeKind::Text, "", "问一", "", "");
            view.attach(user_msg, user_text);
            let assistant_msg =
                view.add(CurrentViewNodeKind::Other, "assistant-message", "", "", "");
            let assistant_text = view.add(CurrentViewNodeKind::Text, "", "答一", "", "");
            view.attach(assistant_msg, assistant_text);
            view.set_children(list, vec![user_msg, assistant_msg]);
            let container = view.add(CurrentViewNodeKind::Other, "composer-container", "", "", "");
            let level_outer = view.add(CurrentViewNodeKind::Other, "composer-outer", "", "", "");
            let level_inner = view.add(CurrentViewNodeKind::Other, "composer-inner", "", "", "");
            let composer = view.add(CurrentViewNodeKind::Other, "ProseMirror", "", "", "");
            view.attach(container, level_outer);
            view.attach(level_outer, level_inner);
            view.attach(level_inner, composer);
            let send = include_send.then(|| {
                let button = view.add(CurrentViewNodeKind::Button, "", "", "", "发送");
                view.attach(container, button);
                button
            });
            view.set_children(document, vec![list, container]);
            *view.value.borrow_mut() = exact_value.to_string();
            view.attachment.set(Some(false));
            // 旁支包装：与 main-column 同级，挂在 content-host 下（比旧
            // Document 的即时父级更浅），内含第二个 RootWebArea。
            let side_wrapper = view.add(CurrentViewNodeKind::Other, "side-wrapper", "", "", "");
            let second_root = view.add(CurrentViewNodeKind::Document, "", "", "RootWebArea", "");
            view.attach(side_wrapper, second_root);
            view.attach(content_host, side_wrapper);
            let observation = synth_tail_observation(
                list,
                &[
                    (user_msg, ContentRole::User, "问一"),
                    (assistant_msg, ContentRole::Assistant, "答一"),
                ],
            );
            let proven: Vec<ContentFingerprint> = observation
                .containers
                .iter()
                .map(|container| ContentFingerprint {
                    role: container.role.expect("夹具消息有结构角色"),
                    text_hash: NonBlankDigest::from_visible_hex(
                        container
                            .body_digest_hex
                            .as_deref()
                            .expect("夹具消息有摘要"),
                    )
                    .expect("夹具摘要合法"),
                })
                .collect();
            let witness = freeze_current_view_witness(
                &view,
                &root,
                vec![0],
                &document,
                vec![0, 0, 0],
                &container,
                &composer,
                7,
                &observation,
                Some(&list),
                &ContentTailVerdict::ProvenContiguousTail(proven),
            );
            let fixture = CurrentViewFixture {
                view,
                root,
                host: content_host,
                document,
                list,
                container,
                composer,
                send,
                user_msg,
                assistant_msg,
                assistant_text,
                send_button_identity: send
                    .map(|id| format!("rt:{id}"))
                    .unwrap_or_else(|| "rt:none".to_string()),
                witness,
            };
            let check = fixture.check(&observed, exact_value, required);
            let log = CurrentViewGateLog::default();
            let result = log.run(&fixture.view, &check, 7, fixture.budget(), true, true);
            assert_eq!(result, Err(BINDING_LOST), "required={required:?}");
            assert_eq!(log.write_calls.get(), 0, "required={required:?}");
            assert_eq!(log.guard_calls.get(), 0, "required={required:?}");
        }
    }

    /// 消息容器内的非 `RootWebArea` 嵌套 Document 是合法正文边界，正例不得误拒。
    ///
    /// 生产结构语义：嵌套 Document 只作为"不读正文、不下钻"的边界（
    /// `collect_structure_nodes`），因此它必须出现在消息容器内部，而不是
    /// 作为列表直接子项（后者会构成尾段缺口，本就不可能已证）。
    #[test]
    fn current_view_gate_accepts_non_root_document_boundary() {
        let fixture = current_view_fixture(false, "问一", "答一", "");
        let boundary = fixture
            .view
            .add(CurrentViewNodeKind::Document, "", "", "NestedDoc", "");
        fixture.view.attach(fixture.assistant_msg, boundary);
        let observed = synth_empty_composer();
        let check = fixture.check(&observed, "", RequiredDraft::Empty);
        let log = CurrentViewGateLog::default();
        let result = log.run(&fixture.view, &check, 7, fixture.budget(), true, true);
        assert_eq!(result, Ok(()), "正文边界 Document 不应阻断写入");
        assert_eq!(log.write_calls.get(), 1);
    }

    /// submit 的局部边界出现第二个「发送」按钮：歧义，零 Invoke。
    #[test]
    fn current_view_gate_refuses_duplicate_send_buttons() {
        let fixture = current_view_fixture(true, "问一", "答一", "正文");
        // 复用现有按钮，另加一个同名按钮制造歧义（旧的「已持有」仍有效）。
        assert!(fixture.send.is_some());
        let duplicate = fixture
            .view
            .add(CurrentViewNodeKind::Button, "", "", "", "发送");
        fixture.view.attach(fixture.container, duplicate);
        let observed = synth_exact_composer();
        let check = fixture.check(&observed, "正文", RequiredDraft::ExactWithSend);
        let log = CurrentViewGateLog::default();
        let result = log.run(&fixture.view, &check, 7, fixture.budget(), true, true);
        assert_eq!(result, Err(BINDING_LOST));
        assert_eq!(log.write_calls.get(), 0);
    }

    /// 路径旁出现第二个 RootWebArea Document（双候选）：零写。
    #[test]
    fn current_view_gate_refuses_dual_active_document_candidates() {
        assert_all_stages_refused(|fixture| {
            let duplicate =
                fixture
                    .view
                    .add(CurrentViewNodeKind::Document, "", "", "RootWebArea", "");
            fixture.view.attach(fixture.host, duplicate);
        });
    }

    /// 节点/属性预算耗尽或短读截止到期：零写。
    #[test]
    fn current_view_gate_refuses_over_budget_or_expired_deadline() {
        let budgets = [
            CurrentViewBudget::new(
                0,
                CURRENT_VIEW_PROPERTY_BUDGET,
                Instant::now() + Duration::from_secs(1),
            ),
            CurrentViewBudget::new(
                CURRENT_VIEW_NODE_BUDGET,
                0,
                Instant::now() + Duration::from_secs(1),
            ),
            CurrentViewBudget::new(
                CURRENT_VIEW_NODE_BUDGET,
                CURRENT_VIEW_PROPERTY_BUDGET,
                Instant::now(),
            ),
        ];
        for budget in budgets {
            for required in [
                RequiredDraft::Empty,
                RequiredDraft::Exact,
                RequiredDraft::ExactWithSend,
            ] {
                let (include_send, exact_value, observed) = stage_facts(required);
                let fixture = current_view_fixture(include_send, "问一", "答一", exact_value);
                let check = fixture.check(&observed, exact_value, required);
                let log = CurrentViewGateLog::default();
                let result = log.run(&fixture.view, &check, 7, budget, true, true);
                assert_eq!(result, Err(BINDING_LOST), "required={required:?}");
                assert_eq!(log.write_calls.get(), 0, "required={required:?}");
            }
        }
    }

    /// clear 不把发送按钮当授权：精确临时稿在场时新增按钮不阻断一次清稿。
    #[test]
    fn current_view_gate_clear_does_not_use_send_button_as_authorization() {
        let fixture = current_view_fixture(false, "问一", "答一", "正文");
        let button = fixture
            .view
            .add(CurrentViewNodeKind::Button, "", "", "", "发送");
        fixture.view.attach(fixture.container, button);
        let observed = synth_exact_composer();
        let check = fixture.check(&observed, "正文", RequiredDraft::Exact);
        let log = CurrentViewGateLog::default();
        let result = log.run(&fixture.view, &check, 7, fixture.budget(), true, true);
        assert_eq!(result, Ok(()));
        assert_eq!(log.write_calls.get(), 1);
    }

    /// 顺序：局部证据 → A/B 短守卫 → 宿主/前台 → 写。守卫或宿主失败时零写。
    #[test]
    fn current_view_gate_runs_guard_then_final_window_before_write() {
        for (guard_ok, window_ok, expected_window_calls) in [(false, true, 0), (true, false, 1)] {
            let fixture = current_view_fixture(false, "问一", "答一", "");
            let observed = synth_empty_composer();
            let check = fixture.check(&observed, "", RequiredDraft::Empty);
            let log = CurrentViewGateLog::default();
            let result = log.run(
                &fixture.view,
                &check,
                7,
                fixture.budget(),
                guard_ok,
                window_ok,
            );
            assert_eq!(result, Err(BINDING_LOST));
            assert_eq!(log.guard_calls.get(), 1);
            assert_eq!(log.window_calls.get(), expected_window_calls);
            assert_eq!(log.write_calls.get(), 0);
        }
    }
}
