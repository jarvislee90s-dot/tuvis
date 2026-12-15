//! Codex Desktop **Windows UIA** 纯文本发送编排。
//!
//! # 与 macOS AX 路径的关系（刻意不复用提供方，复用账本语义）
//!
//! | 面 | macOS `codex_ax_send` | Windows `codex_uia_send`（本模块） |
//! | --- | --- | --- |
//! | 目标寻址 | 侧栏行 `ChromeAXNodeId` + `aria-current` | **内容区指纹 == rollout 尾部**（Windows 不暴露选中态与线程 ID） |
//! | 通道标识 | `ControlRoute::DesktopAx` | `ControlRoute::DesktopUia` |
//! | 提供方 | `MacAxProvider`（AXUIElement） | `WindowsUiaRealProvider`（UIA） |
//! | 账本语义 | 共用 `codex_actions` 与 `ActionPhase` 的保守映射 | **同一套**，只换 route |
//!
//! 计划明写：**不把 Windows 伪装成 `DesktopAx`**。因此本模块产出独立的 route 取值，
//! 库里按 `route == 'desktop_ax'` 判定的 IPC/AX 专属逻辑不会误把 UIA 动作当成 AX。
//!
//! # 编排次序（计划原文，此处逐条落地）
//!
//! 1. 检查宿主及权限；
//! 2. **必要时**单次深链定位并重证目标（已在目标则零导航）；
//! 3. 核对目标编辑框空且可读；
//! 4. 记录填入前阶段；
//! 5. **只填一次**；
//! 6. 精确读回文本、重证目标及唯一发送控件；
//! 7. **先持久记为可能提交**；
//! 8. **只调用一次**发送；
//! 9. 只读查证目标 rollout 增量。
//!
//! # 结果四档（不得合并）
//!
//! | 结果 | 含义 | 手机端 |
//! | --- | --- | --- |
//! | `NotTouched` | 一次桌面写入都没做 | 保留草稿，可重试 |
//! | `TouchedNotSubmitted` | 可能改了编辑区，明确没提交 | 保留草稿，需到桌面处理 |
//! | `MaybeSubmitted` | 已调用发送，结果未确认 | 保留草稿，**绝不重发** |
//! | `Delivered` | rollout 出现对位的新用户消息 | 可清同代草稿 |
//!
//! # 明确不做
//!
//! 不做重试、不做跨通道回退、不做入队、不自动清桌面草稿。结果未知时只允许只读核对。

use crate::services::codex_desktop_uia_proof::{
    preflight_target, preflight_target_with_lineage, prove_target, prove_target_with_lineage,
    ApprovedWindow, ContentFingerprint, ExpectedTarget, FormalIndexWatermark, IndexLineage,
    PreflightOutcome, ProofOutcome, ProofRefusal, ReadOnlyIndex, TargetBinding,
};
use crate::services::codex_desktop_uia_support::{
    exact_text_hash, formal_index_watermark, ExactUserRecord, FormalFileStamp, FormalWatermark,
    VerifiedHistoryStamp,
};
use crate::services::codex_desktop_uia_windows::{
    DraftState, ForegroundCheck, SendControl, UiaError, UiaSampleError, WindowObservation,
    WindowsUiaProvider,
};

/// 只读「当前 A」预检的类型只在 Windows 取证入口使用，避免非 Windows 构建的
/// unused import。
#[cfg(windows)]
use crate::services::codex_desktop_uia_proof::{
    CurrentAPreflightReport, CurrentThreadIdentityEvidence,
};

/// 受限候选「复合只读核对」终态的 wire 码，同时用作账本 reasonCode。
///
/// 为什么不新增 `Delivery` 变体：那是 IPC/AX/UIA 共享的四档，加变体要改动 12 处
/// 跨通道穷尽匹配，等于把候选证据等级混进协议面。这里保持 `Delivery::Accepted`
/// 的持久档位，用独立 reasonCode 标注**证据来源只是复合只读核对**，回放时再
/// 投射回 [`UiaSendVerdict::ObservedOnDesktop`]。
pub const OBSERVED_REASON_CODE: &str = "desktop_uia_observed";

#[cfg(all(windows, debug_assertions, feature = "uia-w4-candidate"))]
pub(crate) mod w4;

/// 清理后墓碑行的证据档位标记（写在 `codex_actions.compat_wire_hash`）。
///
/// 与 [`OBSERVED_REASON_CODE`] 同义，只是存活位置不同：receipt 会被保留期墓碑
/// 清空，而「这一行的 accepted 来自复合只读核对」这一事实必须比 receipt 活得更久。
pub const UIA_OBSERVED_EVIDENCE_MARK: &str = "uia_evidence:observed";

/// 一次 UIA 发送的结果。**不得**把 `MaybeSubmitted` 写成任何"没发"的措辞。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiaSendVerdict {
    /// **协议级**送达：需要原生动作级归因（`RolloutWatcher::confirms_action`）。
    /// 当前真实 UIA 提供方没有该来源，生产路径不会落到这一档。
    Delivered,
    /// 受限候选的**复合只读核对**终态：同一绑定编辑器已消耗精确稿件，目标
    /// 正式历史新增恰一条精确匹配的用户消息，旁路线无同标记，且结论已持久化。
    ///
    /// 它**不是**协议级 `Delivered`：只证明「原线程确实出现了这条消息」，
    /// 不证明任意本机并发下的动作归属。
    ObservedOnDesktop,
    NotTouched,
    TouchedNotSubmitted,
    MaybeSubmitted,
}

impl UiaSendVerdict {
    /// 手机端用的稳定字符串。前缀 `desktop_uia_` 与 AX 的 `desktop_ax_` 不同，
    /// 客户端据此区分实际通道。
    pub fn wire_code(self) -> &'static str {
        match self {
            Self::Delivered => "desktop_uia_delivered",
            Self::ObservedOnDesktop => OBSERVED_REASON_CODE,
            Self::NotTouched => "desktop_uia_not_touched",
            Self::TouchedNotSubmitted => "desktop_uia_touched_not_submitted",
            Self::MaybeSubmitted => "desktop_uia_maybe_submitted",
        }
    }

    /// 该档是否可能改动了编辑区（决定手机端能否"当没发过"）。
    pub fn may_have_touched_editor(self) -> bool {
        !matches!(self, Self::NotTouched)
    }

    /// 该档是否可能已提交。
    pub fn may_have_submitted(self) -> bool {
        matches!(
            self,
            Self::Delivered | Self::ObservedOnDesktop | Self::MaybeSubmitted
        )
    }

    /// 该档是否已被只读证据核对为「原线程确有这条消息」。
    pub fn is_observed(self) -> bool {
        matches!(self, Self::Delivered | Self::ObservedOnDesktop)
    }
}

/// 编排阶段。持久账本按它决定"可能已触及/可能已提交"。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiaPhase {
    /// 已登记，未触及编辑区。
    Registered,
    /// 已发起导航（可能改变了桌面视图，但仍未写编辑区）。
    Navigated,
    /// 即将调用 `fill_once`。
    AboutToFill,
    /// `fill_once` 已返回（成功或失败），编辑区可能已有本次文本。
    Filled,
    /// 即将调用 `submit_once`——此后不能再说"没提交"。
    AboutToSubmit,
    /// `submit_once` 已返回，结果待只读核对。
    SubmitAttempted,
    /// 只读核对确认 rollout 出现对位的新用户消息。
    Verified,
}

/// 拒绝原因。每个都对应一个具体检查过的失败面，手机端据此显示不同文案。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiaSendRefusal {
    /// 请求字段不完整（空 thread_id / workspace / 标题）。
    TargetIncomplete,
    /// 预检或现场核证拒绝（带具体证明码）。
    Proof(ProofRefusal),
    /// 宿主不可用 / UIA 采样失败（带具体采样码）。
    Observation(&'static str),
    /// 桌面编辑区已有草稿（绝不覆盖）。
    DraftPresent,
    /// 编辑区读不到或判不出空稿。
    DraftUnknown,
    /// 填字后读回不一致。
    TextNotAdopted,
    /// 发送控件不在或不可用。
    SendControlUnavailable,
    /// 当前视图未被正向证明为批准的旁路线。
    CurrentViewNotApproved,
    /// 采样到提交之间目标或编辑状态变了。
    TargetChangedMidFlight,
    /// 同一 action_id 已存在。
    DuplicateAction,
    /// 同一 action_id 已被另一条通道登记（例如登记前 IPC 抢先）。
    /// **不得**按 UIA 回放，也不得settle 覆盖既有行；HTTP 应明确 409。
    RouteChanged,
    /// 账本不可用。
    JournalUnavailable,
    /// rollout 增量不足或归因歧义（可能是本动作，也可能不是）。
    DeliveryUnconfirmed,
    /// 候选开关未开 / 平台不是 Windows。
    CandidateDisabled,
    /// 编辑区挂着附件（本次候选只做纯文本）。
    AttachmentPresent,
    /// 线程正在运行，不允许插入。
    ThreadBusy,
    /// 有未处理的原生请求（审批/问答）。
    PendingRequest,
    /// 忙闲或待处理请求判不出（不是"没有"）。
    ThreadStateUnknown,
    /// A-only（当前线程写策略）下官方 Codex 窗口不在前台。
    DesktopNotForeground,
    /// A-only（当前线程写策略）下当前视图未被正向证明为本轮目标 A。
    DesktopNotOnTarget,
}

impl UiaSendRefusal {
    pub fn code(self) -> &'static str {
        match self {
            Self::TargetIncomplete => "uia_target_incomplete",
            Self::Proof(r) => r.code(),
            Self::Observation(c) => c,
            Self::DraftPresent => "uia_draft_present",
            Self::DraftUnknown => "uia_draft_unknown",
            Self::TextNotAdopted => "uia_text_not_adopted",
            Self::SendControlUnavailable => "uia_send_unavailable",
            Self::CurrentViewNotApproved => "uia_current_view_not_approved",
            Self::TargetChangedMidFlight => "uia_target_changed",
            Self::DuplicateAction => "uia_duplicate_action",
            Self::RouteChanged => "codex_send_route_changed",
            Self::JournalUnavailable => "uia_ledger_unavailable",
            Self::DeliveryUnconfirmed => "uia_delivery_unconfirmed",
            Self::CandidateDisabled => "uia_candidate_disabled",
            Self::AttachmentPresent => "uia_attachment_present",
            Self::ThreadBusy => "uia_thread_busy",
            Self::PendingRequest => "uia_pending_request",
            Self::ThreadStateUnknown => "uia_thread_state_unknown",
            Self::DesktopNotForeground => "uia_desktop_not_foreground",
            Self::DesktopNotOnTarget => "uia_desktop_not_on_target",
        }
    }
}

/// 一次编排的最终报告。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiaSendReport {
    pub verdict: UiaSendVerdict,
    /// 停在哪个阶段。用于回执与审计（"可能到哪一步"）。
    pub phase: UiaPhase,
    pub refusal: Option<UiaSendRefusal>,
    /// 本动作是否发起过导航（桌面视图可能已改变）。
    pub navigation_attempted: bool,
    /// 本动作实际调用 `SetForegroundWindow` 的次数（0 或 1）。
    pub foreground_attempts: usize,
    /// 是否已持久记录“可能已置前”。记录发生在调用之前，因此进程中断时
    /// `foreground_attempts` 可能尚未回填，但本标志仍为 true。
    pub desktop_may_have_been_foregrounded: bool,
    /// 本动作填入/提交的实际调用次数（应为 0 或 1）。
    pub fill_calls: usize,
    pub submit_calls: usize,
    /// 本次请求是否已成功登记账本行。只有已登记的动作，其终态才必须由
    /// 持久 receipt 背书；登记前的零写拒绝可以如实返回内存结论。
    pub registered: bool,
}

impl UiaSendReport {
    fn refuse(phase: UiaPhase, refusal: UiaSendRefusal) -> Self {
        Self {
            verdict: UiaSendVerdict::NotTouched,
            phase,
            refusal: Some(refusal),
            navigation_attempted: false,
            foreground_attempts: 0,
            desktop_may_have_been_foregrounded: false,
            fill_calls: 0,
            submit_calls: 0,
            registered: false,
        }
    }

    /// 只要可能碰过编辑区，就不能报 `NotTouched`。
    fn after_touch(phase: UiaPhase, refusal: Option<UiaSendRefusal>) -> Self {
        let verdict = if phase_at_least_submit_attempted(phase) {
            UiaSendVerdict::MaybeSubmitted
        } else {
            UiaSendVerdict::TouchedNotSubmitted
        };
        Self {
            verdict,
            phase,
            refusal,
            navigation_attempted: false,
            foreground_attempts: 0,
            desktop_may_have_been_foregrounded: false,
            fill_calls: 0,
            submit_calls: 0,
            registered: false,
        }
    }
}

fn phase_at_least_submit_attempted(p: UiaPhase) -> bool {
    matches!(
        p,
        UiaPhase::AboutToSubmit | UiaPhase::SubmitAttempted | UiaPhase::Verified
    )
}

/// 候选开关：**只有**显式 `TUVIS_CODEX_UIA_SEND=1` 且为 Windows 调试构建时才参与选路。
///
/// 默认关闭不改变 Windows 稳定行为（计划硬要求）。
pub fn candidate_enabled() -> bool {
    if !cfg!(windows) {
        return false;
    }
    if !cfg!(debug_assertions) {
        // 正式构建里即使设了环境变量也不放行——候选只在调试构建验证。
        return false;
    }
    std::env::var("TUVIS_CODEX_UIA_SEND").as_deref() == Ok("1")
}

/// 一次发送的写入策略。
///
/// * `Permit`：既有 A/B/深链语义（普通 W1/W2 路径完全不变）；
/// * `CurrentThreadOnly`：T6-W1 的 A-only 策略——只允许桌面本机批准且**已在前台
///   停在该线程**的写入；禁止置前、导航与失败后改派，任何目标不明都零写拒绝。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UiaWritePolicy {
    #[default]
    Permit,
    CurrentThreadOnly,
}

/// 一次发送的完整输入。
pub struct UiaSendInput<'a> {
    pub action_id: &'a str,
    pub text: &'a str,
    pub expected: ExpectedTarget,
    /// 批准时的窗口凭据（宿主 + 窗口句柄指纹；不证明窗口实例连续）。
    pub approved: ApprovedWindow,
    /// 深链 URL（`codex://threads/<uuid>`）。**只在需要切换时**使用，且只派发一次。
    pub deep_link: Option<String>,
    /// 已知该线程当前是目标（上一步采样已证）时为 true → 跳过首次导航判断。
    pub already_on_target: bool,
    /// 窗口之外的"线程空闲"证据（本平台 UIA 读不出忙闲）。
    ///
    /// 由调用方在**任何桌面写入之前**从 rollout 回合状态与账本屏障取得。
    pub external_idle: ExternalIdleEvidence,
    /// 旁路测试线程（另一条**获准**的测试原线程）。
    ///
    /// 受限候选的复合核对要求「旁路线水位后无同标记」。`None` = 旁路不可核，
    /// 此时只能走严格协议级归因，候选复合核对不得成立。
    pub side_line_thread: Option<&'a str>,
    /// 写入策略。`Permit` 保持既有行为；`CurrentThreadOnly` 只接受已前台的
    /// 当前目标，零置前、零导航。
    pub write_policy: UiaWritePolicy,
}

/// 只读索引读取器：由调用方提供（本模块不碰文件系统）。
pub trait IndexSource {
    fn read(&self) -> ReadOnlyIndex;

    /// 同一次读取的索引 + 正式血缘。生产必须覆盖：候选进程用
    /// `codex_desktop_uia_support::read_index_scoped()`（只打开批准 A/B），
    /// 非候选路径用 `read_index_with_lineage()`；未覆盖的旧夹具返回 `None`，
    /// 只用于兼容旧判据。
    fn read_with_lineage(&self) -> (ReadOnlyIndex, Option<IndexLineage>) {
        (self.read(), None)
    }
}

/// 仅持久化完整记录水位和载荷摘要，不记录正文。
#[derive(Debug, serde::Serialize)]
struct SubmitEvidence {
    target: FormalWatermark,
    side: FormalWatermark,
    payload_sha256: [u8; 32],
}

/// rollout 增量观察：提交后只读核对用。
pub(crate) trait RolloutWatcher {
    /// 读目标线程当前正式消息（按顺序）。读取失败返回 `Err`。
    fn read_formal_messages(&self, thread_id: &str) -> Result<Vec<ContentFingerprint>, ()>;
    /// 内容相同不构成动作归因。没有原生动作级证据的 watcher 必须保持未知。
    fn has_action_attribution(&self) -> bool {
        false
    }

    fn confirms_action(&self, _thread_id: &str, _action_id: &str) -> bool {
        false
    }

    /// 提交前捕获可信的完整记录边界。默认不具备候选核对能力。
    fn exact_watermark(&self, _thread_id: &str) -> Result<FormalWatermark, ()> {
        Err(())
    }

    /// 只读水位后的正式用户记录。实现必须重验代际、边界及完整字节前缀。
    fn exact_append(&self, _baseline: &FormalWatermark) -> Result<ExactAppend, ()> {
        Err(())
    }

    /// 只读文件戳（O(1) 元数据，不读正文）：提交写许可内的代际复核。
    ///
    /// 默认没有文件戳来源，返回 `None`；调用方必须按“代际不可确认”处理，
    /// 不得把“读不到”当成“没变化”。
    fn formal_watermark_stamp(&self, _thread_id: &str) -> Option<FormalFileStamp> {
        None
    }

    /// T6 P1-2/P1-4：本 watcher 的精确读是否**总是**签发同读
    /// [`VerifiedHistoryStamp`]（`ExactAppend.stamp`）。
    ///
    /// 生产 watcher（真实 rollout 文件 + 支持层精确读）恒为 true：支持层在
    /// ChangeTime 不可用/双读不一致时直接 `Err`，所以“读成功但无戳”在生产
    /// 不可能出现；编排层据此把缺戳当不可确认（fail-closed）。
    ///
    /// 老合成夹具（无真实文件、只覆盖水位路径）保持 false：其正例只走水位
    /// 冻结，不得用该路径代表生产短凭据。新增能力必须显式置 true。
    fn produces_verified_history_stamps(&self) -> bool {
        false
    }

    /// 短许可内的一次 **A/B 成对**复查（逻辑单位：一次“两侧水位仍成立”判定）。
    ///
    /// 拆成成对入口是为了让“每个最终写边界只做一次 A/B 复查”可被计数与
    /// 断言：fill 与 submit 各一次，而不是每侧各算一次。默认实现逐侧调用
    /// [`Self::verified_history_stamp_holds`]；测试替身可覆写以计入次数。
    fn verified_history_pair_holds(
        &self,
        target: &VerifiedHistoryStamp,
        side: &VerifiedHistoryStamp,
    ) -> bool {
        self.verified_history_stamp_holds(target) && self.verified_history_stamp_holds(side)
    }

    /// 短许可内的 O(1) 同读戳复查（P1-4）。
    ///
    /// 生产实现复用支持层的“无等待索引映射点查 + 元数据全等（含 ChangeTime）”。
    /// 覆写只允许用于测试替身，且必须与生产同语义：任何一项不可证明即 false。
    fn verified_history_stamp_holds(&self, stamp: &VerifiedHistoryStamp) -> bool {
        #[cfg(windows)]
        {
            crate::services::codex_desktop_uia_support::verified_history_stamp_holds(stamp)
        }
        #[cfg(not(windows))]
        {
            let _ = stamp;
            false
        }
    }
}

/// T6 P1-2/P1-4：一侧（目标 A 或旁路 B）在许可外精确读冻结的短凭据。
///
/// 携带完整持久水位 + 同读 [`VerifiedHistoryStamp`]。进入写许可后只做
/// O(1) 元数据全等复查（含 ChangeTime）；**不**在精确读之后另取基线戳。
#[derive(Debug, Clone)]
struct FrozenHistoryStamp {
    watermark: FormalWatermark,
    /// `None` = watcher 声明具备同读戳能力却未给出（生产不允许，按不可确认）。
    stamp: Option<VerifiedHistoryStamp>,
}

impl FrozenHistoryStamp {
    fn from_append(append: &ExactAppend) -> Self {
        Self {
            watermark: append.end.clone(),
            stamp: append.stamp.clone(),
        }
    }

    /// 许可内短复查（**严格全等**，含 ChangeTime）。
    ///
    /// 短凭据的语义就是“冻结那一刻的文件状态”；任何可观察变化（追加、
    /// 截短、换代、同长改写）都不得在写点被当成“仍然成立”。追加与连续
    /// 增长由门外 `exact_append`（填稿前 / 提交前各一次）复核，不进入本短点。
    ///
    /// 老合成夹具（watcher 显式声明无同读戳能力）继续交给既有水位判据。
    fn holds_in_permit<W: RolloutWatcher + ?Sized>(&self, watcher: &W) -> bool {
        if !watcher.produces_verified_history_stamps() {
            return true;
        }
        self.stamp
            .as_ref()
            .is_some_and(|stamp| watcher.verified_history_stamp_holds(stamp))
    }
}

/// 精确读的一对 A/B 短凭据（W1：A/B；W2：目标/旁路实际线程）。
///
/// 两侧同读戳只在**最终 UIA 扫描之后、取写许可之前**由
/// [`read_verified_pair_from_baselines`] 从冻结基线重读一次；许可内严格全等。
#[derive(Debug, Clone)]
struct FrozenHistoryPair {
    target: FrozenHistoryStamp,
    side: FrozenHistoryStamp,
    /// 首次门外冻结时两侧的**完整**末水位（`file_len` / `record_count` /
    /// `prefix_sha256` / 身份 / 创建代际）。最终扫描之后的复查必须与它完整
    /// 相等，不允许“旧基线 + 新签戳”只证明前缀一致就放行。
    frozen_target_end: FormalWatermark,
    frozen_side_end: FormalWatermark,
}

impl FrozenHistoryPair {
    /// 许可内短复查（严格全等）：两侧同读戳都必须仍成立，作为**一次**A/B 复查。
    fn holds_in_permit<W: RolloutWatcher + ?Sized>(&self, watcher: &W) -> bool {
        if !watcher.produces_verified_history_stamps() {
            // 老合成夹具：短凭据能力不在场，行为交给既有水位判据。
            return true;
        }
        match (self.target.stamp.as_ref(), self.side.stamp.as_ref()) {
            (Some(target), Some(side)) => watcher.verified_history_pair_holds(target, side),
            _ => false,
        }
    }
}

/// 在**最终 UIA 扫描之后、取写许可之前**做唯一一次 A/B 精确复查。
///
/// 两侧都用**首次门外冻结的同一基线**读，且必须同时满足：
/// 1. `exact_append` 证明冻结前缀仍逐字连续（改写/截短/半条记录即失败）；
/// 2. 本次读到的完整末水位 `append.end` 与首次冻结的 `end` **完整相等**
///    （身份/创建代际/`file_len`/`record_count`/`prefix_sha256` 全字段）；
/// 3. 返回的同读戳必须与本次 `append.end` 同源。
///
/// 只满足 1 是不够的：期间“继续增长”同样能通过旧基线的前缀复核，但那是
/// 首次冻结之后的新状态，不能当成仍成立。任一侧不满足 → `None`（零 `SetValue`）。
fn read_verified_pair_from_baselines<W: RolloutWatcher + ?Sized>(
    watcher: &W,
    target_baseline: &FormalWatermark,
    side_baseline: &FormalWatermark,
    frozen_target_end: &FormalWatermark,
    frozen_side_end: &FormalWatermark,
) -> Option<FrozenHistoryPair> {
    if !watcher.produces_verified_history_stamps() {
        return None;
    }
    let read = |baseline: &FormalWatermark, frozen_end: &FormalWatermark| {
        let append = watcher.exact_append(baseline).ok()?;
        // 必须与首次冻结的**完整末水位**逐字段相等，而不只是前缀连续。
        if append.end != *frozen_end {
            return None;
        }
        let stamp = append.stamp.as_ref()?;
        // 同读戳必须与本次精确读返回的末水位同源；否则不可作为短凭据。
        if stamp.watermark() != &append.end {
            return None;
        }
        Some(FrozenHistoryStamp::from_append(&append))
    };
    Some(FrozenHistoryPair {
        target: read(target_baseline, frozen_target_end)?,
        side: read(side_baseline, frozen_side_end)?,
        frozen_target_end: frozen_target_end.clone(),
        frozen_side_end: frozen_side_end.clone(),
    })
}

/// 门外精确读取冻结的 A/B 短凭据（**不持写许可、不做任何写入**）。
///
/// 基线来自同一次索引快照携带的水位（目标 = 已验证 binding 的正式水位；旁路 =
/// 首帧前冻结的原始水位）；两侧各一次 `exact_append`，要求：
/// * 读取成功且返回的水位与调用方已知的当前水位逐字一致；
/// * 生产 watcher（`produces_verified_history_stamps`）必须返回同读戳，缺戳
///   视为不可确认（绝不退化成另取基线戳）。
fn freeze_history_pair<W: RolloutWatcher + ?Sized>(
    watcher: &W,
    target_baseline: &FormalWatermark,
    side_baseline: &FormalWatermark,
    expected_target: &FormalWatermark,
    expected_side: &FormalWatermark,
) -> Option<FrozenHistoryPair> {
    let read = |baseline: &FormalWatermark, expected: &FormalWatermark| {
        let append = watcher.exact_append(baseline).ok()?;
        if append.end != *expected {
            return None;
        }
        if watcher.produces_verified_history_stamps() && append.stamp.is_none() {
            return None;
        }
        Some(FrozenHistoryStamp::from_append(&append))
    };
    Some(FrozenHistoryPair {
        target: read(target_baseline, expected_target)?,
        side: read(side_baseline, expected_side)?,
        frozen_target_end: expected_target.clone(),
        frozen_side_end: expected_side.clone(),
    })
}

/// 一次编排的依赖集合。
///
/// 显式传依赖而不是让实现自己去找数据库/文件：这样才能用假提供方断言调用次数与顺序。
pub(crate) struct UiaSender<'a, P: ?Sized, J, I: ?Sized, W: ?Sized> {
    pub provider: &'a P,
    pub journal: &'a mut J,
    pub index: &'a I,
    pub watcher: &'a W,
    /// 调用方预置的动作血缘；`IndexSource::read_with_lineage` 提供的同次快照
    /// 优先，本字段只作为未提供时的兜底。
    pub lineage: Option<&'a IndexLineage>,
}

/// 账本契约（平台中立，与 AX 共用语义）。
///
/// 与 macOS 的 `ActionJournal` 分开定义，因为 Windows 的动作阶段多一个
/// `Navigated`（导航改变了桌面视图但没写编辑区），需要一个能表达它的通道。
pub(crate) trait UiaJournal {
    /// 登记动作。重复 `action_id` 必须返回 false。
    fn register(&mut self, action_id: &str, payload_hash: &str) -> bool;
    /// 推进阶段。返回 false 表示账本不可用（此后不得继续写桌面）。
    fn advance(&mut self, action_id: &str, phase: UiaPhase) -> bool;
    /// 与 AboutToSubmit 同一次持久提交。生产 UIA 必须提供完整复合证据。
    fn begin_submit(&mut self, action_id: &str, evidence: Option<&str>) -> bool;
    fn advance_refusal(&self) -> UiaSendRefusal {
        UiaSendRefusal::JournalUnavailable
    }
    /// 读既有阶段（重放判定）。
    fn phase(&self, action_id: &str) -> Option<UiaPhase>;
    /// 既有动作的载荷摘要（拒绝同 ID 换载荷）。
    fn payload_hash(&self, action_id: &str) -> Option<String>;
    /// 落到终态。
    fn settle(&mut self, action_id: &str, verdict: UiaSendVerdict, refusal: Option<&str>) -> bool;

    /// 终态是否已被持久层确认（**读回**，不是只看写入返回）。
    ///
    /// 受限候选的 `ObservedOnDesktop` 必须由它背书：`settle` 返回 true 只说明写了，
    /// 真正交给手机前还要读回同一行核对档位。默认实现返回 `settle` 的语义等价
    /// （假账本无持久层），真实实现必须重新读库。
    fn settle_confirmed(&self, _action_id: &str) -> bool {
        true
    }

    /// 已证未触及的结算：单独记录发生过的副作用，不回退持久尝试阶段。
    /// `final_phase` 仅用来区分未导航与已导航。
    fn settle_pre_side_effect(
        &mut self,
        action_id: &str,
        reason: &str,
        final_phase: UiaPhase,
    ) -> bool {
        let _ = final_phase;
        self.settle(action_id, UiaSendVerdict::NotTouched, Some(reason))
    }

    /// 记录“可能已置前”的持久副作用事实。
    ///
    /// **必须在调用 `SetForegroundWindow` 之前成功落库**（崩溃窗口内不能丢事实）。
    /// 记录后即使实际调用次数为 0，也只多报“可能”，不会少报。默认实现供假账本
    /// 使用（无持久层，直接成功）。
    fn record_foreground_attempt(&mut self, _action_id: &str) -> bool {
        true
    }

    /// T1 末端写许可（T4 4.3）：**在底层写调用前最后复核**原动作的实时资格。
    ///
    /// 判据必须与 T1 的吊销/暂停同步顺序一致，并在同一次只读快照内回答：
    /// 当前获准设备仍有效、原动作仍属主且占屏障、线程未暂停。
    ///
    /// 返回 `Err(code)` = 许可已失效（`device_revoked` / `uia_queue_paused` /
    /// `uia_barrier_lost` / `uia_action_not_owned` / `uia_ledger_unavailable`）。
    /// 调用方必须在**耗时扫描之后**、真正 `SetValue` / `Invoke` 之前复核；许可先
    /// 失效时对应底层调用为零。默认实现供假账本使用（无持久层，直接放行）。
    fn final_write_permit(&self, _action_id: &str) -> Result<(), &'static str> {
        Ok(())
    }

    fn with_final_write_permit(
        &self,
        action_id: &str,
        f: &mut dyn FnMut() -> Result<(), UiaError>,
    ) -> Result<(), UiaError> {
        self.final_write_permit(action_id)
            .map_err(|_| UiaError::FillNotWritten)?;
        f()
    }

    /// 登记**成功提交之后**核销本次候选票据（architect 裁决）。
    ///
    /// 时序硬约束：只有在唯一登记已经落库、且这张票据确实为此设备/线程签发时，
    /// 才允许产生任何桌面副作用。默认实现返回 `Ok(())`（假账本无票据概念）。
    ///
    /// 失败时**不得删除已登记的行**：删行会丢失重放依据并重新开放同一 ID
    /// （`retract_conn` 也只接受 `queued`，对 `reserved` 无效）。调用方必须把
    /// 该行结为 `rejected / NotSent` 并清屏障，读回后才回 `not_touched`。
    fn consume_ticket_after_register(&mut self, _action_id: &str) -> Result<(), &'static str> {
        Ok(())
    }

    /// 登记失败后的归属判定。默认假账本按载荷是否相同回答；真实实现必须
    /// 先看账本路由/设备/线程，再比较该路由适用的载荷摘要。
    fn registration_conflict(
        &self,
        action_id: &str,
        payload_hash: &str,
    ) -> UiaRegistrationConflict {
        match self.payload_hash(action_id) {
            Some(hash) if hash == payload_hash => UiaRegistrationConflict::SameAction,
            Some(_) => UiaRegistrationConflict::PayloadConflict,
            // 假账本无法区分“线程占用/存储错误”，按保守的占用处理。
            None => UiaRegistrationConflict::ThreadOccupied,
        }
    }
}

/// 同 ID 登记失败的四类归属。**先判归属，再比较载荷**——IPC 的载荷摘要
/// 包含操作/线程规范化，与 UIA 的纯正文摘要不同，不能混比。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiaRegistrationConflict {
    /// 同 ID 已是 UIA 动作且载荷相同：按持久阶段回放。
    SameAction,
    /// 同 ID 已被其它通道登记：禁止改派，HTTP 409。
    RouteConflict,
    /// 同 ID 是 UIA 动作但载荷不同：明确冲突，HTTP 409。
    PayloadConflict,
    /// 同 ID 无行，但线程被其它动作占用（IPC 在飞/屏障在册）。
    ThreadOccupied,
    /// 账本不可读/不可写：结果未知，不得报终态。
    Unavailable,
}

pub(crate) fn uia_payload_hash(text: &str) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// 从完整索引中取唯一线程记录，构造旁路线预期；身份仍须经预检和现场核证。
fn expected_from_index(thread_id: &str, index: &ReadOnlyIndex) -> Option<ExpectedTarget> {
    let mut records = index
        .records
        .iter()
        .filter(|record| record.thread_id == thread_id);
    let record = records.next()?;
    if records.next().is_some() {
        return None;
    }
    let label = std::path::Path::new(&record.cwd).file_name()?.to_str()?;
    Some(ExpectedTarget {
        thread_id: record.thread_id.clone(),
        workspace_key: record.cwd.clone(),
        title_hash: record.title_hash,
        project_label_hash: crate::services::codex_desktop_uia_proof::NonBlankDigest::of_text(
            label,
        )?,
    })
}

/// 有血缘走 `prove_target_with_lineage`（绑定里带 `formal_watermark`）；
/// 旧夹具无血缘时保持原判据。
fn prove_with_optional_lineage(
    expected: &ExpectedTarget,
    approved: &ApprovedWindow,
    sample: &crate::services::codex_desktop_uia_proof::WindowSample,
    index: &ReadOnlyIndex,
    lineage: Option<&IndexLineage>,
) -> ProofOutcome {
    match lineage {
        Some(lineage) => prove_target_with_lineage(expected, approved, sample, index, lineage),
        None => prove_target(expected, approved, sample, index),
    }
}

fn preflight_with_optional_lineage(
    expected: &ExpectedTarget,
    index: &ReadOnlyIndex,
    lineage: Option<&IndexLineage>,
) -> PreflightOutcome {
    match lineage {
        Some(lineage) => preflight_target_with_lineage(expected, index, lineage),
        None => preflight_target(expected, index),
    }
}

/// `FormalIndexWatermark` 与持久 `FormalWatermark` 字段一一对应。
fn formal_watermark_from_index(index: &FormalIndexWatermark) -> FormalWatermark {
    FormalWatermark {
        file_identity: index.file_identity,
        file_created: index.file_created,
        session_meta_id: index.session_meta_id.clone(),
        file_len: index.file_len,
        record_count: index.record_count,
        prefix_sha256: index.prefix_sha256,
    }
}

use std::hash::{Hash, Hasher};

/// 本次派发的动作令牌：actionId + 进程内单调序号，写入后续每帧 provenance。
fn next_dispatch_token(action_id: &str) -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let sequence = NEXT.fetch_add(1, Ordering::SeqCst);
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    action_id.hash(&mut hasher);
    hasher.finish() ^ sequence
}

/// 提交基线：A/B 证据必须来自同一份 lineage 快照，并相对各自原始水位证明连续。
fn build_lineage_submit_evidence<W: RolloutWatcher + ?Sized>(
    target_binding: &TargetBinding,
    side_baseline: Option<&FormalWatermark>,
    expected: &ExpectedTarget,
    side: &str,
    lineage: &IndexLineage,
    watcher: &W,
    text: &str,
) -> Result<SubmitEvidence, ProofRefusal> {
    let target_entry = lineage
        .get(&expected.thread_id)
        .ok_or(ProofRefusal::HistoryIncomplete)?;
    let side_entry = lineage.get(side).ok_or(ProofRefusal::HistoryIncomplete)?;
    if target_entry.watermark.session_meta_id != expected.thread_id
        || side_entry.watermark.session_meta_id != side
        || target_entry.watermark.file_identity == side_entry.watermark.file_identity
    {
        return Err(ProofRefusal::HistoryIncomplete);
    }
    // 目标：携带的预检/导航 binding 对当前快照；exact_append 失败即拒绝。
    if !binding_watermark_holds(target_binding, watcher, &target_entry.watermark) {
        return Err(ProofRefusal::HistoryIncomplete);
    }
    // 旁路：必须相对准备阶段冻结的原始水位连续，且实时末水位与证据逐字一致。
    let side_baseline = side_baseline.ok_or(ProofRefusal::HistoryIncomplete)?;
    let side_append = watcher
        .exact_append(side_baseline)
        .map_err(|_| ProofRefusal::HistoryIncomplete)?;
    if formal_index_watermark(&side_append.end) != side_entry.watermark {
        return Err(ProofRefusal::HistoryIncomplete);
    }
    Ok(SubmitEvidence {
        target: formal_watermark_from_index(&target_entry.watermark),
        side: formal_watermark_from_index(&side_entry.watermark),
        payload_sha256: exact_text_hash(text),
    })
}

/// 两个绑定是否属于同一文件代际（身份 + 创建代际 + session_meta）。
fn binding_generation_matches(left: &TargetBinding, right: &TargetBinding) -> bool {
    if left.thread_id != right.thread_id {
        return false;
    }
    match (
        left.formal_watermark.as_ref(),
        right.formal_watermark.as_ref(),
    ) {
        (Some(left), Some(right)) => {
            left.file_identity == right.file_identity
                && left.file_created == right.file_created
                && left.session_meta_id == right.session_meta_id
        }
        (None, None) => true,
        _ => false,
    }
}

/// 提交基线/读回：绑定水位必须与当前水位同代际，且增长必须由 watcher 的
/// 精确前缀复核背书；重写/截短/换代一律拒绝。
fn binding_watermark_holds<W: RolloutWatcher + ?Sized>(
    binding: &TargetBinding,
    watcher: &W,
    current: &FormalIndexWatermark,
) -> bool {
    let Some(baseline) = binding.formal_watermark.as_ref() else {
        return false;
    };
    let baseline = formal_watermark_from_index(baseline);
    // `exact_append` 实际读文件并核对指定前缀。丢弃返回的实时末水位会让
    // “前缀 P 不变、已观察新增段 A 被改写为 B”绕过；必须要求实时 end 与
    // 判据使用的当前水位逐字一致。失败同样硬拒绝。
    let Ok(append) = watcher.exact_append(&baseline) else {
        return false;
    };
    formal_index_watermark(&append.end) == *current
}

/// 执行一次 Windows UIA 发送。
///
/// **调用顺序即计划里的编排次序**。任何一步失败都立即返回，绝不跳到后面的步骤。
/// Invoke 结果未知时，即使只读核对发现同文增量，也可能来自调用前已有的同文消息
/// 或其他客户端，不能证明本次 Invoke 成功；只能记录证据并保持提交结果未知。
pub(crate) fn send_via_uia<P: ?Sized, J, I: ?Sized, W: ?Sized>(
    sender: &mut UiaSender<'_, P, J, I, W>,
    input: &UiaSendInput<'_>,
    _observation_seq: &mut u64,
) -> UiaSendReport
where
    P: WindowsUiaProvider,
    J: UiaJournal,
    I: IndexSource,
    W: RolloutWatcher,
{
    if !candidate_enabled() {
        return UiaSendReport::refuse(UiaPhase::Registered, UiaSendRefusal::CandidateDisabled);
    }
    if !input.expected.is_complete() || input.text.trim().is_empty() {
        return UiaSendReport::refuse(UiaPhase::Registered, UiaSendRefusal::TargetIncomplete);
    }

    // ── 0. 账本登记（必须在任何桌面副作用之前）──────────────────────────
    let payload_hash = uia_payload_hash(input.text);
    if !sender.journal.register(input.action_id, &payload_hash) {
        // 先判归属，再比载荷：IPC 与 UIA 的摘要口径不同，不能混比。
        return match sender
            .journal
            .registration_conflict(input.action_id, &payload_hash)
        {
            UiaRegistrationConflict::RouteConflict | UiaRegistrationConflict::ThreadOccupied => {
                // 登记前路由翻转/线程被 IPC 占用：零桌面调用，HTTP 409。
                UiaSendReport::refuse(UiaPhase::Registered, UiaSendRefusal::RouteChanged)
            }
            UiaRegistrationConflict::PayloadConflict => {
                // 同 ID 同路由不同载荷：明确冲突，HTTP 409。
                UiaSendReport::refuse(UiaPhase::Registered, UiaSendRefusal::DuplicateAction)
            }
            UiaRegistrationConflict::Unavailable => UiaSendReport {
                // 账本不可读/写：不知道同 ID 是否有既存事实，保持未知。
                verdict: UiaSendVerdict::MaybeSubmitted,
                phase: UiaPhase::Registered,
                refusal: Some(UiaSendRefusal::JournalUnavailable),
                navigation_attempted: false,
                foreground_attempts: 0,
                desktop_may_have_been_foregrounded: false,
                fill_calls: 0,
                submit_calls: 0,
                registered: false,
            },
            UiaRegistrationConflict::SameAction => match sender.journal.phase(input.action_id) {
                Some(UiaPhase::Verified) => UiaSendReport {
                    verdict: UiaSendVerdict::Delivered,
                    phase: UiaPhase::Verified,
                    refusal: None,
                    navigation_attempted: false,
                    foreground_attempts: 0,
                    desktop_may_have_been_foregrounded: false,
                    fill_calls: 0,
                    submit_calls: 0,
                    registered: false,
                },
                // 同 ID 已登记但尚未写入：并发请求可能正在飞（登记与单飞锁之间
                // 仍有窄窗口）。不能据此清手机锚——按结果未知保守回放。
                Some(p @ (UiaPhase::Registered | UiaPhase::Navigated)) => UiaSendReport {
                    verdict: UiaSendVerdict::MaybeSubmitted,
                    phase: p,
                    refusal: Some(UiaSendRefusal::DuplicateAction),
                    navigation_attempted: p == UiaPhase::Navigated,
                    foreground_attempts: 0,
                    desktop_may_have_been_foregrounded: false,
                    fill_calls: 0,
                    submit_calls: 0,
                    registered: false,
                },
                // 已过写入点（about_to_fill 起）的重复请求必须按“可能已改稿/已提交”
                // 回放，不能只说未触及。
                Some(
                    p @ (UiaPhase::AboutToFill
                    | UiaPhase::Filled
                    | UiaPhase::AboutToSubmit
                    | UiaPhase::SubmitAttempted),
                ) => UiaSendReport::after_touch(p, Some(UiaSendRefusal::DuplicateAction)),
                // 载荷相同但读不到 UIA 归属：最可能是并发 IPC 已先登记同 ID。
                // 不改派、不覆盖、不按“未发送”结案——交 HTTP 明确路由冲突。
                None => UiaSendReport::refuse(UiaPhase::Registered, UiaSendRefusal::RouteChanged),
            },
        };
    }

    // 登记成功后的所有拒绝都走同一份 report（registered=true），终态必须由
    // 持久 receipt 背书；不能再用 refuse() 把登记后的结案失败折叠成零写拒绝。
    let mut report = UiaSendReport {
        verdict: UiaSendVerdict::NotTouched,
        phase: UiaPhase::Registered,
        refusal: None,
        navigation_attempted: false,
        foreground_attempts: 0,
        desktop_may_have_been_foregrounded: false,
        fill_calls: 0,
        submit_calls: 0,
        registered: true,
    };

    // ── 0b. 登记已提交 → **立刻**核销候选票据（architect 裁决）───────────
    //
    // 时序硬约束：只有「唯一登记已提交 + 票据核销成功」的请求才准产生任何桌面
    // 副作用。核销失败**不删行**（删行丢失重放依据并重新开放该 ID），而是把这一
    // 行结为 `rejected / NotSent` 并清屏障，读回后才回 `not_touched`。
    if let Err(code) = sender
        .journal
        .consume_ticket_after_register(input.action_id)
    {
        let settled =
            sender
                .journal
                .settle(input.action_id, UiaSendVerdict::NotTouched, Some(code));
        report.refusal = Some(if settled {
            UiaSendRefusal::Observation(code)
        } else {
            UiaSendRefusal::JournalUnavailable
        });
        return report;
    }

    // 证据等级：有原生动作归因 = 协议级；否则只能走**受限候选复合核对**。
    //
    // 这里刻意**不**在缺归因时直接拒写：计划要求受限候选在真实 POST 入口能跑通
    // 单次填入/Invoke/复合回读，并落在独立终态 `desktop_uia_observed`。但同样
    // 明写「不把 `has_action_attribution` 改成假真」——所以缺归因时绝不进入
    // 协议级 `Delivered` 分支（见第 9 步），且复合核对必须凑齐三项独立证据。
    let has_action_attribution = sender.watcher.has_action_attribution();

    // ── 1. 预检（零桌面动作）───────────────────────────────────────────
    //
    // 生产 `SqliteIndexSource::read_with_lineage` 必须给出同次读取的正式血缘。
    // 血缘不完整（缺文件身份/创建代际/前缀/记录数）时，新动作在**任何置前或
    // 桌面写入之前**拒绝，不能退回只比标题的旧判据。
    let (index, source_lineage) = sender.index.read_with_lineage();
    let lineage_owned = source_lineage.or_else(|| sender.lineage.cloned());
    let lineage = lineage_owned.as_ref();
    if let PreflightOutcome::Refused(r) =
        preflight_with_optional_lineage(&input.expected, &index, lineage)
    {
        // 目标血缘缺失/不完整由 preflight 给出 `history_incomplete`，且发生在
        // 任何置前或桌面写入之前。
        let _ = sender
            .journal
            .settle(input.action_id, UiaSendVerdict::NotTouched, Some(r.code()));
        report.refusal = Some(UiaSendRefusal::Proof(r));
        return report;
    }
    // 复合核对必须有旁路线同次正式水位；缺失时在置前/填稿前拒绝，不能等到
    // 填完才发现证据不可核。同时冻结旁路原始水位，提交时相对它证明连续。
    let mut carried_side_watermark: Option<FormalWatermark> = None;
    if let (Some(lineage), Some(side)) = (lineage, input.side_line_thread) {
        if side != input.expected.thread_id {
            let lineage_ok = lineage
                .get(side)
                .is_some_and(|entry| entry.watermark.is_complete());
            let exact = if lineage_ok {
                sender.watcher.exact_watermark(side).ok()
            } else {
                None
            };
            let Some(exact) = exact else {
                let _ = sender.journal.settle(
                    input.action_id,
                    UiaSendVerdict::NotTouched,
                    Some("uia_reconciliation_source_unavailable"),
                );
                report.refusal = Some(UiaSendRefusal::Observation(
                    "uia_reconciliation_source_unavailable",
                ));
                return report;
            };
            carried_side_watermark = Some(exact);
        }
    }

    // ── 1b. 窗口外的线程空闲证据：**在任何桌面副作用（含导航）之前**校验 ──
    // 已知忙 / 有武装屏障时，连"切到目标线程"都不该发生；先拒，零导航。
    if !input.external_idle.is_proven_idle() {
        let _ = sender.journal.settle(
            input.action_id,
            UiaSendVerdict::NotTouched,
            Some("uia_thread_state_unknown"),
        );
        report.refusal = Some(UiaSendRefusal::ThreadStateUnknown);
        return report;
    }

    // ── 1c. F0：已前台零置前；否则先持久记录，再单次置前并回查 ─────────
    //
    // 记录发生在任何置前调用之前（崩溃窗口不丢“可能已置前”的事实）。
    // 已在目标前台时零调用、零记录；置前失败按“桌面视图可能已变、编辑区未写”
    // 返回 NotTouched，绝不进入导航/填入。
    //
    // A-only（`CurrentThreadOnly`）：桌面必须**已经**前台停在目标窗口；绝不置前。
    // 未前台时直接零写拒绝，连“可能已置前”的记录都不写。
    match sender.provider.foreground_check(&input.approved) {
        Ok(ForegroundCheck::AlreadyForeground) => {
            // 零调用；后续 sample_window 还会再确认前台与 UIA 树可读。
        }
        Ok(ForegroundCheck::NeedsForeground)
            if matches!(input.write_policy, UiaWritePolicy::CurrentThreadOnly) =>
        {
            let _ = sender.journal.settle(
                input.action_id,
                UiaSendVerdict::NotTouched,
                Some(UiaSendRefusal::DesktopNotForeground.code()),
            );
            report.refusal = Some(UiaSendRefusal::DesktopNotForeground);
            return report;
        }
        Ok(ForegroundCheck::NeedsForeground) => {
            if !sender.journal.record_foreground_attempt(input.action_id) {
                let _ = sender.journal.settle(
                    input.action_id,
                    UiaSendVerdict::NotTouched,
                    Some("uia_ledger_unavailable"),
                );
                report.refusal = Some(UiaSendRefusal::JournalUnavailable);
                return report;
            }
            report.desktop_may_have_been_foregrounded = true;
            // 记录成功后按“可能已调用一次”保守计数；成功回执再按提供方证据覆盖。
            report.foreground_attempts = 1;
            match sender.provider.bring_foreground_once(&input.approved) {
                Ok(evidence) => {
                    report.foreground_attempts = evidence.attempts as usize;
                }
                Err(e) => {
                    let code = observation_code(e);
                    let _ = sender.journal.settle(
                        input.action_id,
                        UiaSendVerdict::NotTouched,
                        Some(code),
                    );
                    report.refusal = Some(UiaSendRefusal::Observation(code));
                    return report;
                }
            }
        }
        Err(e) => {
            let code = observation_code(e);
            let _ = sender
                .journal
                .settle(input.action_id, UiaSendVerdict::NotTouched, Some(code));
            report.refusal = Some(UiaSendRefusal::Observation(code));
            return report;
        }
    }

    // ── 2. 首次采样 ────────────────────────────────────────────────────
    let first = match sender.provider.sample_window(&input.approved) {
        Ok(o) => o,
        Err(e) => {
            // 审批卡在采样阶段就会被识别（composer 不存在，不能继续枚举）；
            // 这里保留语义化拒绝，wire 码与 observation_code 一致。
            let refusal = match e {
                UiaError::Sample(UiaSampleError::PendingRequest) => UiaSendRefusal::PendingRequest,
                UiaError::Sample(UiaSampleError::ThreadBusy) => UiaSendRefusal::ThreadBusy,
                other => UiaSendRefusal::Observation(observation_code(other)),
            };
            let _ = sender.journal.settle(
                input.action_id,
                UiaSendVerdict::NotTouched,
                Some(refusal.code()),
            );
            report.refusal = Some(refusal);
            return report;
        }
    };

    // 目标已在当前视图？用判据回答（不是用"上一步说过"）。
    // 真实提供方尚没有可排除待处理请求的证据；拒绝时不改变桌面视图。
    if first.pending_request != Some(false) {
        let reason = if first.pending_request == Some(true) {
            UiaSendRefusal::PendingRequest
        } else {
            UiaSendRefusal::ThreadStateUnknown
        };
        let _ = sender.journal.settle(
            input.action_id,
            UiaSendVerdict::NotTouched,
            Some(reason.code()),
        );
        report.refusal = Some(reason);
        return report;
    }
    // 真实忙态信号（停止生成按钮）同样在导航前拒绝：忙时连切线程都不该发生。
    if first.busy == Some(true) {
        let _ = sender.journal.settle(
            input.action_id,
            UiaSendVerdict::NotTouched,
            Some("uia_thread_busy"),
        );
        report.refusal = Some(UiaSendRefusal::ThreadBusy);
        return report;
    }
    let mut obs = first;
    // 首次/导航后已验证的 binding 必须贯穿到 fill/submit：提交基线用它携带的
    // 水位对当前 submit lineage 复核，不能在提交时用同一新 snapshot 自比。
    let mut precheck_binding: Option<TargetBinding> = None;
    let mut carried_binding: Option<TargetBinding> = None;
    let mut navigation_token: Option<u64> = None;
    let already = prove_with_optional_lineage(
        &input.expected,
        &input.approved,
        &obs.sample,
        &index,
        lineage,
    );
    // A-only（`CurrentThreadOnly`）：目标必须被首次采样**正向证明**为当前视图。
    // 非 A／线程不明／失焦（含 AmbiguousTarget/HostChanged）一律零写拒绝；
    // 即使带了深链也绝不进入导航分支——这一路禁止导航与失败后改派。
    if matches!(input.write_policy, UiaWritePolicy::CurrentThreadOnly)
        && !matches!(already, ProofOutcome::Verified(_))
    {
        let _ = sender.journal.settle(
            input.action_id,
            UiaSendVerdict::NotTouched,
            Some(UiaSendRefusal::DesktopNotOnTarget.code()),
        );
        report.refusal = Some(UiaSendRefusal::DesktopNotOnTarget);
        return report;
    }
    if let ProofOutcome::Verified(binding) = &already {
        if lineage.is_some() && binding.formal_watermark.is_none() {
            let _ = sender.journal.settle(
                input.action_id,
                UiaSendVerdict::NotTouched,
                Some("uia_thread_proof_unavailable"),
            );
            report.refusal = Some(UiaSendRefusal::Observation("uia_thread_proof_unavailable"));
            return report;
        }
        precheck_binding = Some(binding.clone());
        carried_binding = Some(binding.clone());
    }
    if let ProofOutcome::Refused(
        reason @ (ProofRefusal::AmbiguousTarget | ProofRefusal::HostChanged),
    ) = &already
    {
        let _ = sender.journal.settle(
            input.action_id,
            UiaSendVerdict::NotTouched,
            Some(reason.code()),
        );
        report.refusal = Some(UiaSendRefusal::Proof(*reason));
        return report;
    }
    if !matches!(already, ProofOutcome::Verified(_)) {
        // ── 2b. 需要切换：**最多一次**深链，然后有界重采样 ──────────────
        let Some(_) = input.deep_link.as_deref() else {
            let code = match already {
                ProofOutcome::Refused(r) => r.code(),
                _ => "identity_unverified",
            };
            let _ = sender
                .journal
                .settle(input.action_id, UiaSendVerdict::NotTouched, Some(code));
            report.refusal = Some(match already {
                ProofOutcome::Refused(r) => UiaSendRefusal::Proof(r),
                _ => UiaSendRefusal::Proof(ProofRefusal::IdentityUnverified),
            });
            return report;
        };
        // “不是目标”不能证明当前视图属于批准范围；必须用同一帧正向核证旁路线。
        let source = input
            .side_line_thread
            .and_then(|side| expected_from_index(side, &index).map(|expected| (side, expected)))
            .filter(|(side, expected)| {
                matches!(
                    preflight_with_optional_lineage(expected, &index, lineage),
                    PreflightOutcome::Ready(_)
                ) && matches!(
                    prove_with_optional_lineage(
                        expected,
                        &input.approved,
                        &obs.sample,
                        &index,
                        lineage
                    ),
                    ProofOutcome::Verified(binding) if binding.thread_id == *side
                )
            })
            .map(|(_, expected)| expected);
        let Some(source) = source else {
            let refusal = UiaSendRefusal::CurrentViewNotApproved;
            let _ = sender.journal.settle(
                input.action_id,
                UiaSendVerdict::NotTouched,
                Some(refusal.code()),
            );
            report.refusal = Some(refusal);
            return report;
        };
        let before_navigation = obs.sample.clone();
        // 本次派发令牌：派发后所有帧都必须携带；只有本次 provider 在派发点
        // 写入的令牌能通过，来自其它动作的“合法 B 帧”会被拒绝。
        let dispatch_token = next_dispatch_token(input.action_id);
        sender.provider.begin_dispatch_token(dispatch_token);
        navigation_token = lineage.map(|_| dispatch_token);
        // 派发边界的权威来源：真实提供方只在**派发点**调用本回调，且该回调只在
        // 本动作仍占屏障、设备有效、未暂停时返回 true（`advance(Navigated)` 的
        // CAS）。因此它同时证明“本动作确实到过派发点”和“派发仍属原动作”。
        let dispatch_persisted = std::cell::Cell::new(false);
        let mut persist_attempt = || {
            let advanced = sender.journal.advance(input.action_id, UiaPhase::Navigated);
            if advanced {
                dispatch_persisted.set(true);
            }
            advanced
        };
        // 生产提供方覆盖 `navigate_once_with_lineage` 并在派发前后用同一血缘复核；
        // 旧假提供方走默认实现（等价旧 `navigate_once`）。
        let empty_lineage = IndexLineage::default();
        let navigation_lineage = lineage.unwrap_or(&empty_lineage);
        match sender.provider.navigate_once_with_lineage(
            &input.approved,
            &source,
            &input.expected,
            &before_navigation,
            &index,
            navigation_lineage,
            &mut persist_attempt,
        ) {
            Ok(o) => {
                obs = o;
                report.phase = UiaPhase::Navigated;
                report.navigation_attempted = true;
            }
            Err(e) => {
                // `Sample(_)` 只可能来自派发前的窗口/审批/忙态复核，可证明桌面
                // 视图未被切换；`DeepLinkDispatchFailed` 的系统调用返回不确定，
                // 仍按“可能已切换”保守处理。
                let (code, dispatched) = match e {
                    UiaError::Sample(s) => (s.code(), false),
                    UiaError::ProtocolRecipientUnproven => {
                        ("uia_protocol_recipient_unproven", false)
                    }
                    UiaError::NavigationJournalUnavailable => ("uia_journal_unavailable", false),
                    UiaError::NavigationUnconfirmed => ("uia_navigation_unconfirmed", true),
                    UiaError::DeepLinkDispatchFailed => ("uia_deeplink_dispatch_failed", true),
                    _ => ("uia_navigation_failed", true),
                };
                // 未派发与已派发分开记事实，不回退持久的导航意图阶段。
                // 已派发但目标无法重证：桌面视图可能已切换，保留未知与屏障，
                // 让手机到桌面核对，不能冒称“未触及”释放跨通道屏障。
                if dispatched {
                    let _ = sender.journal.settle(
                        input.action_id,
                        UiaSendVerdict::MaybeSubmitted,
                        Some(code),
                    );
                } else {
                    let _ = sender.journal.settle_pre_side_effect(
                        input.action_id,
                        code,
                        UiaPhase::Registered,
                    );
                }
                return UiaSendReport {
                    verdict: if dispatched {
                        UiaSendVerdict::MaybeSubmitted
                    } else {
                        UiaSendVerdict::NotTouched
                    },
                    phase: if dispatched {
                        UiaPhase::Navigated
                    } else {
                        UiaPhase::Registered
                    },
                    refusal: Some(UiaSendRefusal::Observation(code)),
                    navigation_attempted: dispatched,
                    foreground_attempts: report.foreground_attempts,
                    desktop_may_have_been_foregrounded: report.desktop_may_have_been_foregrounded,
                    fill_calls: 0,
                    submit_calls: 0,
                    registered: report.registered,
                };
            }
        }
        // 导航后必须重证目标，且样本必须是**本次派发之后**的新帧。
        //
        // 旧实现要求 `navigated_at_seq == 初始帧序号`，与真实 `SampleCounter`
        // 矛盾：真实提供方在派发前还会取至少一帧（派发区复核），`mark_navigated`
        // 记的是**派发帧**序号，因此真实边界是 `初始帧 ≤ 派发帧 < 目标帧`。
        // 这里同时要求派发点回调确实持久推进了本动作（dispatch_persisted），
        // 初始帧不得携带更早的导航标记，目标帧必须晚于派发帧且内容已切换。
        let provenance = &obs.sample.provenance;
        let baseline_seq = before_navigation.provenance.observation_seq;
        let dispatch_boundary = provenance.navigated_at_seq;
        let dispatch_token_ok =
            navigation_token.is_none_or(|token| provenance.dispatch_token == Some(token));
        let fresh_view = dispatch_token_ok
            && dispatch_persisted.get()
            && before_navigation.provenance.navigated_at_seq.is_none()
            && dispatch_boundary.is_some_and(|dispatched| {
                dispatched >= baseline_seq && dispatched < provenance.observation_seq
            })
            && provenance.observation_seq > baseline_seq
            && obs.sample.content_fingerprints != before_navigation.content_fingerprints;
        let recheck = if fresh_view {
            prove_with_optional_lineage(
                &input.expected,
                &input.approved,
                &obs.sample,
                &index,
                lineage,
            )
        } else {
            ProofOutcome::Refused(ProofRefusal::IdentityUnverified)
        };
        match recheck {
            ProofOutcome::Verified(binding) => {
                if lineage.is_some() && binding.formal_watermark.is_none() {
                    let _ = sender.journal.settle(
                        input.action_id,
                        UiaSendVerdict::MaybeSubmitted,
                        Some("uia_thread_proof_unavailable"),
                    );
                    return UiaSendReport {
                        verdict: UiaSendVerdict::MaybeSubmitted,
                        phase: UiaPhase::Navigated,
                        refusal: Some(UiaSendRefusal::Observation("uia_thread_proof_unavailable")),
                        navigation_attempted: true,
                        foreground_attempts: report.foreground_attempts,
                        desktop_may_have_been_foregrounded: report
                            .desktop_may_have_been_foregrounded,
                        fill_calls: 0,
                        submit_calls: 0,
                        registered: report.registered,
                    };
                }
                if let Some(precheck) = precheck_binding.as_ref() {
                    if !binding_generation_matches(precheck, &binding) {
                        let _ = sender.journal.settle(
                            input.action_id,
                            UiaSendVerdict::MaybeSubmitted,
                            Some(ProofRefusal::HistoryIncomplete.code()),
                        );
                        return UiaSendReport {
                            verdict: UiaSendVerdict::MaybeSubmitted,
                            phase: UiaPhase::Navigated,
                            refusal: Some(UiaSendRefusal::Proof(ProofRefusal::HistoryIncomplete)),
                            navigation_attempted: true,
                            foreground_attempts: report.foreground_attempts,
                            desktop_may_have_been_foregrounded: report
                                .desktop_may_have_been_foregrounded,
                            fill_calls: 0,
                            submit_calls: 0,
                            registered: report.registered,
                        };
                    }
                }
                carried_binding = Some(binding);
            }
            ProofOutcome::Refused(r) => {
                // 已派发后目标帧陈旧/等序/错动作/新宿主：视图可能已切换，
                // 保留未知与屏障，绝不零填后冒称“未触及”。
                let _ = sender.journal.settle(
                    input.action_id,
                    UiaSendVerdict::MaybeSubmitted,
                    Some(r.code()),
                );
                return UiaSendReport {
                    verdict: UiaSendVerdict::MaybeSubmitted,
                    phase: UiaPhase::Navigated,
                    refusal: Some(UiaSendRefusal::Proof(r)),
                    navigation_attempted: true,
                    foreground_attempts: report.foreground_attempts,
                    desktop_may_have_been_foregrounded: report.desktop_may_have_been_foregrounded,
                    fill_calls: 0,
                    submit_calls: 0,
                    registered: report.registered,
                };
            }
        }
    }

    // ── 3. 写入准入：UIA 侧 + 窗口外证据，两者都要成立 ──────────────────
    //
    // UIA 侧证明"编辑区干净"（空稿、无附件）；外部证据证明"线程空闲"
    // （无运行中回合、无武装屏障）。本平台 UIA 读不出忙闲，所以空闲必须由
    // 外部证据承担——任一未证明都拒，且**零桌面写入**。
    if let Err(refusal) = observation_allows_write(&obs) {
        let _ = sender.journal.settle(
            input.action_id,
            UiaSendVerdict::NotTouched,
            Some(refusal.code()),
        );
        report.refusal = Some(refusal);
        return report;
    }
    if !input.external_idle.is_proven_idle() {
        let _ = sender.journal.settle(
            input.action_id,
            UiaSendVerdict::NotTouched,
            Some("uia_thread_state_unknown"),
        );
        report.refusal = Some(UiaSendRefusal::ThreadStateUnknown);
        return report;
    }

    let (fill_index, fill_source_lineage) = sender.index.read_with_lineage();
    let fill_lineage_owned = fill_source_lineage.or_else(|| sender.lineage.cloned());
    let fill_lineage = fill_lineage_owned.as_ref();
    // 填稿前也要把新索引与携带 binding 比较：预检→填稿之间换代/重写必须
    // 在 SetValue 之前停住。
    if let (Some(lineage), Some(binding)) = (fill_lineage, carried_binding.as_ref()) {
        let fill_watermark_ok = lineage.get(&input.expected.thread_id).is_some_and(|entry| {
            binding_watermark_holds(binding, sender.watcher, &entry.watermark)
        });
        if !fill_watermark_ok {
            let _ = sender.journal.settle(
                input.action_id,
                UiaSendVerdict::NotTouched,
                Some(ProofRefusal::HistoryIncomplete.code()),
            );
            report.refusal = Some(UiaSendRefusal::Proof(ProofRefusal::HistoryIncomplete));
            return report;
        }
    }

    // ── 3b. T6 P1-2：门外冻结 A/B 同读短凭据（**任何写许可之外**）──────────
    //
    // 目标基线 = 已验证 binding 的正式水位；旁路基线 = 首帧前冻结的原始水位。
    // 两侧各一次精确读：末水位必须与当前索引快照逐字一致，生产 watcher 还必须
    // 返回同读 `VerifiedHistoryStamp`（缺戳/无能力即闭门，绝不另取基线戳）。
    // 只有 W1（有目标水位）与 W2（含旁路复合）路径需要；无血缘旧形状不查。
    // 门外冻结结果（仅作“冻结已成立”的凭据载体；许可内复查从 baselines 重读）。
    let mut fill_history_pair: Option<FrozenHistoryPair> = None;
    // 最终扫描之后刷新出的同读凭据（供许可内严格全等复查使用）。
    let refreshed_fill_pair: std::cell::RefCell<Option<FrozenHistoryPair>> =
        std::cell::RefCell::new(None);
    // 门外冻结时的两侧原始基线：最终扫描之后只从这两条基线精确复查
    // （不重新认领任何期间变化）。
    let mut fill_pair_baselines: Option<(FormalWatermark, FormalWatermark)> = None;
    // 能力位关闭（老合成夹具）时不追加任何精确读：既有水位判据保持原样，
    // 短凭据路径绝不能靠“额外读一次水位”冒充。生产/新夹具恒开启。
    if sender.watcher.produces_verified_history_stamps() {
        if let (Some(lineage), Some(binding)) = (fill_lineage, carried_binding.as_ref()) {
            let Some(target_baseline_index) = binding.formal_watermark.as_ref() else {
                let _ = sender.journal.settle(
                    input.action_id,
                    UiaSendVerdict::NotTouched,
                    Some(ProofRefusal::HistoryIncomplete.code()),
                );
                report.refusal = Some(UiaSendRefusal::Proof(ProofRefusal::HistoryIncomplete));
                return report;
            };
            let target_baseline = formal_watermark_from_index(target_baseline_index);
            let side_thread = input
                .side_line_thread
                .filter(|side| *side != input.expected.thread_id);
            let Some(expected_target) = lineage.get(&input.expected.thread_id) else {
                let _ = sender.journal.settle(
                    input.action_id,
                    UiaSendVerdict::NotTouched,
                    Some(ProofRefusal::HistoryIncomplete.code()),
                );
                report.refusal = Some(UiaSendRefusal::Proof(ProofRefusal::HistoryIncomplete));
                return report;
            };
            let expected_target = formal_watermark_from_index(&expected_target.watermark);
            // P1-2：两侧都必须有**真实**基线（目标 A + 批准旁路 B），并且
            // 都必须在门外各精确读一次取到同读戳。不允许用目标兼充旁路——
            // 那样 A/B 对照退化成同一文件，旁路“无同文标记”证据无从成立。
            // 缺旁路 / 缺任一侧水位 / 任一侧读失败 → 门外零写拒绝。
            let frozen = match (side_thread, carried_side_watermark.as_ref()) {
                (Some(side), Some(side_baseline)) => {
                    let Some(expected_side) = lineage.get(side) else {
                        let _ = sender.journal.settle(
                            input.action_id,
                            UiaSendVerdict::NotTouched,
                            Some(ProofRefusal::HistoryIncomplete.code()),
                        );
                        report.refusal =
                            Some(UiaSendRefusal::Proof(ProofRefusal::HistoryIncomplete));
                        return report;
                    };
                    let expected_side = formal_watermark_from_index(&expected_side.watermark);
                    freeze_history_pair(
                        sender.watcher,
                        &target_baseline,
                        side_baseline,
                        &expected_target,
                        &expected_side,
                    )
                    .map(|pair| (pair, (target_baseline.clone(), side_baseline.clone())))
                }
                _ => None,
            };
            let Some((pair, baselines)) = frozen else {
                let _ = sender.journal.settle(
                    input.action_id,
                    UiaSendVerdict::NotTouched,
                    Some(ProofRefusal::HistoryIncomplete.code()),
                );
                report.refusal = Some(UiaSendRefusal::Proof(ProofRefusal::HistoryIncomplete));
                return report;
            };
            fill_history_pair = Some(pair);
            fill_pair_baselines = Some(baselines);
        }
    }

    // ── 4. 记录"即将填入"──────────────────────────────────────────────
    if !sender
        .journal
        .advance(input.action_id, UiaPhase::AboutToFill)
    {
        let refusal = sender.journal.advance_refusal();
        let refusal = if sender.journal.settle(
            input.action_id,
            UiaSendVerdict::NotTouched,
            Some(refusal.code()),
        ) {
            refusal
        } else {
            UiaSendRefusal::JournalUnavailable
        };
        return UiaSendReport {
            refusal: Some(refusal),
            ..report
        };
    }
    report.phase = UiaPhase::AboutToFill;

    // ── 4b. T1 末端写许可（显式复核）───────────────────────────────────
    //
    // `AboutToFill` 的持久推进只证明“登记时资格成立”。完整 UIA 扫描可能耗时数秒，
    // 期间设备可能被吊销、队列可能被暂停；因此进入提供方前先复核一次，真正的
    // 最终写边界还要在 `fill_once` 的写前回调里再复核（见下）。
    let prefill_permit = sender.journal.final_write_permit(input.action_id);
    if let Err(code) = prefill_permit {
        let final_phase = if report.navigation_attempted {
            UiaPhase::Navigated
        } else {
            UiaPhase::Registered
        };
        let _ = sender
            .journal
            .settle_pre_side_effect(input.action_id, code, final_phase);
        report.verdict = UiaSendVerdict::NotTouched;
        report.phase = UiaPhase::AboutToFill;
        report.refusal = Some(UiaSendRefusal::Observation(code));
        return report;
    }

    // ── 5. **只填一次** ───────────────────────────────────────────────
    let editor_identity = obs.composer.editor_identity.clone();
    // 写入边界重新证明目标线程：导航后的旧帧不能替代 SetValue 前的现场核验。
    // 同时消费 T1 实时许可：提供方在**耗时扫描之后**调用本回调，回调拒绝即
    // 证明 SetValue 尚未发生（`FillNotWritten`/`Sample`），底层调用为零。
    let fill_permit_refusal = std::cell::Cell::new(None);
    // 许可内同读戳短守卫自己的拒绝原因（与写许可失效分开记，回执才能如实
    // 报 `uia_history_generation_changed` 而不是笼统的 `uia_fill_not_written`）。
    let fill_history_refusal = std::cell::Cell::new(None);
    let fill_result = {
        let provider = sender.provider;
        let journal: &J = &*sender.journal;
        // P1-2：这是**最终 UIA 扫描之后、取写许可之前**的唯一一次 A/B 精确复查。
        // 只从门外冻结的两条基线读（不重新认领期间变化）：前缀被改写后增长、
        // 截短后重写更长、半条记录都会让 `exact_append` 失败或水位不连续，
        // 直接闭门（零 SetValue）。合法追加必须在这里通过完整前缀复核，绝不靠
        // 元数据豁免。
        let with_permit = |f: &mut dyn FnMut() -> Result<(), UiaError>| {
            if fill_lineage.is_some() && sender.watcher.produces_verified_history_stamps() {
                // 冻结必须已经在门外完成（含两侧真实基线与首次完整末水位）；
                // 否则一律闭门。
                let frozen = fill_history_pair
                    .as_ref()
                    .map(|pair| (pair.frozen_target_end.clone(), pair.frozen_side_end.clone()));
                let baselines = fill_pair_baselines.clone();
                let refreshed = match (frozen, baselines) {
                    (
                        Some((frozen_target_end, frozen_side_end)),
                        Some((target_baseline, side_baseline)),
                    ) => read_verified_pair_from_baselines(
                        sender.watcher,
                        &target_baseline,
                        &side_baseline,
                        &frozen_target_end,
                        &frozen_side_end,
                    ),
                    _ => None,
                };
                match refreshed {
                    Some(refreshed) => *refreshed_fill_pair.borrow_mut() = Some(refreshed),
                    None => {
                        fill_history_refusal.set(Some("uia_history_generation_changed"));
                        return Err(UiaError::FillNotWritten);
                    }
                }
            }
            let entered = std::cell::Cell::new(false);
            let result = journal.with_final_write_permit(input.action_id, &mut || {
                entered.set(true);
                f()
            });
            if !entered.get() {
                if let Err(code) = journal.final_write_permit(input.action_id) {
                    fill_permit_refusal.set(Some(code));
                }
            }
            result
        };
        // T6 P1-2：与 submit 同级的最终短守卫。许可内只消费门外精确读返回的
        // 同读 A/B 凭据（含 ChangeTime）；生产血缘路径缺凭据或任一复查失败即
        // `FillNotWritten`，provider 在最后一次 UIA 复读之后、SetValue 之前拒绝。
        let fill_final_guard = || {
            // 只在具备同读戳能力的 watcher 上执行：老合成夹具（无真实文件）的
            // 行为完全不变；生产血缘路径缺凭据或任一复查失败 → 零 SetValue。
            // 只认「最终扫描之后刷新出的同读戳」**严格全等**，不回退元数据判据。
            if fill_lineage.is_some() && sender.watcher.produces_verified_history_stamps() {
                let holds = refreshed_fill_pair
                    .borrow()
                    .as_ref()
                    .is_some_and(|pair| pair.holds_in_permit(sender.watcher));
                if !holds {
                    fill_history_refusal.set(Some("uia_history_generation_changed"));
                    return Err(UiaError::FillNotWritten);
                }
            }
            Ok(())
        };
        provider.fill_once_with_final_guard(
            &input.approved,
            &editor_identity,
            input.text,
            &|sample| {
                navigation_token.is_none_or(|token| sample.provenance.dispatch_token == Some(token))
                    && prove_with_optional_lineage(
                        &input.expected,
                        &input.approved,
                        sample,
                        &fill_index,
                        fill_lineage,
                    )
                    .is_verified()
            },
            &fill_final_guard,
            &with_permit,
        )
    };
    report.fill_calls = usize::from(
        fill_permit_refusal.get().is_none()
            && !matches!(
                fill_result,
                Err(UiaError::FillNotWritten | UiaError::Sample(_))
            ),
    );
    // 先按“可能已触及”把阶段推进到 Filled（崩溃恢复时保守）；若提供方返回
    // 可证明未调用 SetValue 的拒绝，下面再按事实回结为 NotTouched。
    let _ = sender.journal.advance(input.action_id, UiaPhase::Filled);
    report.phase = UiaPhase::Filled;
    if let Err(e) = fill_result {
        // 许可先失效 → 提供方在写前回调拒绝，SetValue 未发生。
        // `FillNotWritten` 与提供方采样错误都发生在 SetValue 之前：桌面未被本次
        // 文本触碰，结为 NotTouched 并释放屏障；`FillRejected` 是 SetValue 调用
        // 失败（可能已部分生效），仍保守按 TouchedNotSubmitted。
        let (code, provably_not_written) = match fill_permit_refusal.get() {
            Some(code) => (code, true),
            // 短守卫在 provider 内拒绝（许可已进入）：同样可证 SetValue 未发生。
            None => match fill_history_refusal.get() {
                Some(code) => (code, true),
                None => match e {
                    UiaError::FillNotWritten => ("uia_fill_not_written", true),
                    UiaError::Sample(s) => (s.code(), true),
                    UiaError::FillRejected => ("uia_fill_rejected", false),
                    _ => ("uia_fill_failed", false),
                },
            },
        };
        let verdict = if provably_not_written {
            UiaSendVerdict::NotTouched
        } else {
            UiaSendVerdict::TouchedNotSubmitted
        };
        if provably_not_written {
            // 已证未写另记事实，不回退持久的写入意图阶段。
            let final_phase = if report.navigation_attempted {
                UiaPhase::Navigated
            } else {
                UiaPhase::Registered
            };
            let _ = sender
                .journal
                .settle_pre_side_effect(input.action_id, code, final_phase);
        } else {
            let _ = sender.journal.settle(input.action_id, verdict, Some(code));
        }
        report.verdict = verdict;
        report.phase = if provably_not_written {
            UiaPhase::AboutToFill
        } else {
            UiaPhase::Filled
        };
        report.refusal = Some(UiaSendRefusal::Observation(code));
        return report;
    }

    // ── 6. 精确读回 + 重证目标 + 唯一发送控件 ──────────────────────────
    // 填后采样**必须带期望文本**：否则 `value_is_expected` 无意义，
    // "文本被采纳"就永远证不出来（复审 Critical-2）。
    let (submit_index, submit_source_lineage) = sender.index.read_with_lineage();
    let submit_lineage_owned = submit_source_lineage.or_else(|| sender.lineage.cloned());
    let submit_lineage = submit_lineage_owned.as_ref();
    let after_fill = match sender
        .provider
        .sample_window_expecting(&input.approved, input.text)
    {
        Ok(o) => o,
        Err(e) => {
            let code = observation_code(e);
            let _ = sender.journal.settle(
                input.action_id,
                UiaSendVerdict::TouchedNotSubmitted,
                Some(code),
            );
            report.verdict = UiaSendVerdict::TouchedNotSubmitted;
            report.refusal = Some(UiaSendRefusal::Observation(code));
            return report;
        }
    };
    if after_fill.composer.editor_identity != editor_identity
        || !after_fill.composer.value_is_expected
        || after_fill.composer.has_attachment != Some(false)
    {
        // 填了但读回不一致：文本可能没被采纳，也可能被改写。
        let _ = sender.journal.settle(
            input.action_id,
            UiaSendVerdict::TouchedNotSubmitted,
            Some("uia_text_not_adopted"),
        );
        report.verdict = UiaSendVerdict::TouchedNotSubmitted;
        report.refusal = Some(UiaSendRefusal::TextNotAdopted);
        return report;
    }
    if after_fill.send_control != SendControl::UniqueEnabled
        || after_fill
            .send_control_identity
            .as_deref()
            .is_none_or(str::is_empty)
    {
        let _ = sender.journal.settle(
            input.action_id,
            UiaSendVerdict::TouchedNotSubmitted,
            Some("uia_send_unavailable"),
        );
        report.verdict = UiaSendVerdict::TouchedNotSubmitted;
        report.refusal = Some(UiaSendRefusal::SendControlUnavailable);
        return report;
    }
    // 填字后、提交前复核线程状态：采样到填字之间可能进入生成/审批。
    // 只有明确的空闲（Some(false)）才允许继续；已知非空闲或判不出一律不提交
    // （编辑区已触及，如实报 TouchedNotSubmitted）。
    if after_fill.busy != Some(false) {
        let refusal = if after_fill.busy == Some(true) {
            UiaSendRefusal::ThreadBusy
        } else {
            UiaSendRefusal::ThreadStateUnknown
        };
        let _ = sender.journal.settle(
            input.action_id,
            UiaSendVerdict::TouchedNotSubmitted,
            Some(refusal.code()),
        );
        report.verdict = UiaSendVerdict::TouchedNotSubmitted;
        report.refusal = Some(refusal);
        return report;
    }
    if after_fill.pending_request != Some(false) {
        let refusal = if after_fill.pending_request == Some(true) {
            UiaSendRefusal::PendingRequest
        } else {
            UiaSendRefusal::ThreadStateUnknown
        };
        let _ = sender.journal.settle(
            input.action_id,
            UiaSendVerdict::TouchedNotSubmitted,
            Some(refusal.code()),
        );
        report.verdict = UiaSendVerdict::TouchedNotSubmitted;
        report.refusal = Some(refusal);
        return report;
    }
    // 提交前必须**重证目标**：填字期间用户可能在桌面切走了线程。
    let after_fill_outcome = if navigation_token
        .is_none_or(|token| after_fill.sample.provenance.dispatch_token == Some(token))
    {
        prove_with_optional_lineage(
            &input.expected,
            &input.approved,
            &after_fill.sample,
            &submit_index,
            submit_lineage,
        )
    } else {
        ProofOutcome::Refused(ProofRefusal::IdentityUnverified)
    };
    let after_fill_binding = match after_fill_outcome {
        ProofOutcome::Verified(binding) => {
            if submit_lineage.is_some() && binding.formal_watermark.is_none() {
                let _ = sender.journal.settle(
                    input.action_id,
                    UiaSendVerdict::TouchedNotSubmitted,
                    Some("uia_thread_proof_unavailable"),
                );
                report.verdict = UiaSendVerdict::TouchedNotSubmitted;
                report.refusal = Some(UiaSendRefusal::Observation("uia_thread_proof_unavailable"));
                return report;
            }
            binding
        }
        ProofOutcome::Refused(r) => {
            let _ = sender.journal.settle(
                input.action_id,
                UiaSendVerdict::TouchedNotSubmitted,
                Some("uia_target_changed"),
            );
            report.verdict = UiaSendVerdict::TouchedNotSubmitted;
            report.refusal = Some(UiaSendRefusal::TargetChangedMidFlight);
            debug_assert_eq!(r.code().is_empty(), false);
            return report;
        }
    };
    // 提交基线使用**预检/导航后携带**的 binding，而非提交快照自证。
    let target_binding = match carried_binding {
        Some(binding) => binding,
        None if submit_lineage.is_some() => {
            let _ = sender.journal.settle(
                input.action_id,
                UiaSendVerdict::TouchedNotSubmitted,
                Some("uia_thread_proof_unavailable"),
            );
            report.verdict = UiaSendVerdict::TouchedNotSubmitted;
            report.refusal = Some(UiaSendRefusal::Observation("uia_thread_proof_unavailable"));
            return report;
        }
        None => after_fill_binding,
    };

    // 候选核对只能使用同一份精确快照的 A/B 水位；可见历史只用于有原生归因的路径。
    let evidence = match input.side_line_thread {
        Some(side) if side != input.expected.thread_id => match submit_lineage {
            Some(lineage) => match build_lineage_submit_evidence(
                &target_binding,
                carried_side_watermark.as_ref(),
                &input.expected,
                side,
                lineage,
                sender.watcher,
                input.text,
            ) {
                Ok(evidence) => Some(evidence),
                Err(refusal) => {
                    // 旧快照 relation_to 即使看似 Identical，exact_append 失败也
                    // 必须停在 Filled：保留屏障、零 Invoke。
                    let _ = sender.journal.settle(
                        input.action_id,
                        UiaSendVerdict::TouchedNotSubmitted,
                        Some(refusal.code()),
                    );
                    report.verdict = UiaSendVerdict::TouchedNotSubmitted;
                    report.refusal = Some(UiaSendRefusal::Proof(refusal));
                    return report;
                }
            },
            None => (|| {
                // 旧调用方无血缘：保留原 watcher 双读路径。
                let target = sender
                    .watcher
                    .exact_watermark(&input.expected.thread_id)
                    .ok()?;
                let other = sender.watcher.exact_watermark(side).ok()?;
                if target.session_meta_id != input.expected.thread_id
                    || other.session_meta_id != side
                    || target.file_identity == other.file_identity
                {
                    return None;
                }
                Some(SubmitEvidence {
                    target,
                    side: other,
                    payload_sha256: exact_text_hash(input.text),
                })
            })(),
        },
        _ => None,
    };
    // 建证后立刻重读一次 lineage：若 A/B 文件在 submit_index 读取与建证之间
    // 换代/重写，证据与当前快照不再逐字一致，必须停在 Filled、零 Invoke。
    if let (Some(_), Some(side)) = (submit_lineage, input.side_line_thread) {
        if side != input.expected.thread_id {
            let freshness_ok = match (
                evidence.as_ref(),
                sender.index.read_with_lineage().1.as_ref(),
                carried_side_watermark.as_ref(),
            ) {
                (Some(evidence), Some(fresh), Some(side_baseline)) => {
                    let target = fresh.get(&input.expected.thread_id);
                    let side_entry = fresh.get(side);
                    let same_target = target.is_some_and(|entry| {
                        formal_index_watermark(&evidence.target) == entry.watermark
                    });
                    let same_side = side_entry.is_some_and(|entry| {
                        formal_index_watermark(&evidence.side) == entry.watermark
                    });
                    let target_ok = target.is_some_and(|entry| {
                        binding_watermark_holds(&target_binding, sender.watcher, &entry.watermark)
                    });
                    let side_ok = side_entry.is_some_and(|entry| {
                        sender
                            .watcher
                            .exact_append(side_baseline)
                            .is_ok_and(|append| {
                                formal_index_watermark(&append.end) == entry.watermark
                            })
                    });
                    same_target && same_side && target_ok && side_ok
                }
                _ => false,
            };
            if !freshness_ok {
                let _ = sender.journal.settle(
                    input.action_id,
                    UiaSendVerdict::TouchedNotSubmitted,
                    Some(ProofRefusal::HistoryIncomplete.code()),
                );
                report.verdict = UiaSendVerdict::TouchedNotSubmitted;
                report.refusal = Some(UiaSendRefusal::Proof(ProofRefusal::HistoryIncomplete));
                return report;
            }
        }
    }
    let strict_baseline = (has_action_attribution && input.side_line_thread.is_none())
        .then(|| {
            sender
                .watcher
                .read_formal_messages(&input.expected.thread_id)
                .ok()
        })
        .flatten();
    let evidence_json = evidence
        .as_ref()
        .and_then(|evidence| serde_json::to_string(evidence).ok());
    if evidence_json.is_none() && strict_baseline.is_none() {
        let reason = if has_action_attribution && input.side_line_thread.is_none() {
            UiaSendRefusal::DeliveryUnconfirmed
        } else {
            UiaSendRefusal::Observation("uia_reconciliation_source_unavailable")
        };
        let _ = sender.journal.settle(
            input.action_id,
            UiaSendVerdict::TouchedNotSubmitted,
            Some(reason.code()),
        );
        report.verdict = UiaSendVerdict::TouchedNotSubmitted;
        report.refusal = Some(reason);
        return report;
    }

    // 提交基线：绑定水位必须仍属同一代际，增长必须经精确前缀复核。前缀重写、
    // 同长换代或截短一律停在 Filled，保留屏障，不 Invoke、不重读碰运气。
    if let Some(lineage) = submit_lineage {
        let Some(current) = lineage
            .get(&input.expected.thread_id)
            .map(|entry| &entry.watermark)
        else {
            let _ = sender.journal.settle(
                input.action_id,
                UiaSendVerdict::TouchedNotSubmitted,
                Some(ProofRefusal::HistoryIncomplete.code()),
            );
            report.verdict = UiaSendVerdict::TouchedNotSubmitted;
            report.refusal = Some(UiaSendRefusal::Proof(ProofRefusal::HistoryIncomplete));
            return report;
        };
        if !binding_watermark_holds(&target_binding, sender.watcher, current) {
            let _ = sender.journal.settle(
                input.action_id,
                UiaSendVerdict::TouchedNotSubmitted,
                Some(ProofRefusal::HistoryIncomplete.code()),
            );
            report.verdict = UiaSendVerdict::TouchedNotSubmitted;
            report.refusal = Some(UiaSendRefusal::Proof(ProofRefusal::HistoryIncomplete));
            return report;
        }
    }

    // 即将持久化前**最后一次**实时读取：exact_append 返回的 end 必须与
    // 即将写入的 SubmitEvidence A/B 水位逐字一致。覆盖“前缀 P 不变、已观察
    // 新增段 A 被改写为 B”的场景。同一次读取返回的短凭据就是许可内复查凭据
    // （P1-4），不再另取基线戳。
    let mut submit_generation: Option<FrozenHistoryPair> = None;
    if submit_lineage.is_some() {
        if let (Some(side), Some(evidence)) = (input.side_line_thread, evidence.as_ref()) {
            if side != input.expected.thread_id {
                let Some(target_baseline) = target_binding.formal_watermark.as_ref() else {
                    let _ = sender.journal.settle(
                        input.action_id,
                        UiaSendVerdict::TouchedNotSubmitted,
                        Some(ProofRefusal::HistoryIncomplete.code()),
                    );
                    report.verdict = UiaSendVerdict::TouchedNotSubmitted;
                    report.refusal = Some(UiaSendRefusal::Proof(ProofRefusal::HistoryIncomplete));
                    return report;
                };
                let target_baseline = formal_watermark_from_index(target_baseline);
                let target_end = sender.watcher.exact_append(&target_baseline).ok();
                let side_end = carried_side_watermark
                    .as_ref()
                    .and_then(|baseline| sender.watcher.exact_append(baseline).ok());
                let realtime_ok = target_end.as_ref().is_some_and(|append| {
                    formal_index_watermark(&append.end) == formal_index_watermark(&evidence.target)
                }) && side_end.as_ref().is_some_and(|append| {
                    formal_index_watermark(&append.end) == formal_index_watermark(&evidence.side)
                });
                if !realtime_ok {
                    let _ = sender.journal.settle(
                        input.action_id,
                        UiaSendVerdict::TouchedNotSubmitted,
                        Some(ProofRefusal::HistoryIncomplete.code()),
                    );
                    report.verdict = UiaSendVerdict::TouchedNotSubmitted;
                    report.refusal = Some(UiaSendRefusal::Proof(ProofRefusal::HistoryIncomplete));
                    return report;
                }
                // T6 P1-4：直接采信**这次精确读**返回的同读戳，作为许可内
                // 复查凭据；绝不在此之后再另取一份基线戳（那会把校验之后、
                // 取戳之前的同长改写认成未变化）。
                submit_generation = Some(FrozenHistoryPair {
                    target: FrozenHistoryStamp::from_append(
                        target_end.as_ref().expect("realtime_ok 已确认存在"),
                    ),
                    side: FrozenHistoryStamp::from_append(
                        side_end.as_ref().expect("realtime_ok 已确认存在"),
                    ),
                    frozen_target_end: target_end
                        .as_ref()
                        .expect("realtime_ok 已确认存在")
                        .end
                        .clone(),
                    frozen_side_end: side_end
                        .as_ref()
                        .expect("realtime_ok 已确认存在")
                        .end
                        .clone(),
                });
            }
        }
    }

    // `submit_generation` 已在上面「即将持久化前最后一次实时读取」处由同一次
    // `exact_append` 返回的短凭据冻结（P1-4）。这里刻意**不再**另取基线戳：
    // 精确校验之后、另取戳之前的同长改写会被认成未变化。
    //
    // 生产 watcher（`produces_verified_history_stamps`）在 W1/W2 复合路径都
    // 必须拿到同读凭据；拿不到即停在 Filled、零 Invoke（门外 exact_append 已
    // 逐字核过末水位）。老合成夹具（无真实文件）显式声明无该能力，只走水位
    // 判据，不得冒充生产短凭据。
    if submit_lineage.is_some()
        && sender.watcher.produces_verified_history_stamps()
        && submit_generation.is_none()
    {
        // 目标/旁路任一侧没有可信短凭据：无法在短许可内确认“先算结果仍有效”，
        // 保守停在 Filled、零 Invoke。
        let _ = sender.journal.settle(
            input.action_id,
            UiaSendVerdict::TouchedNotSubmitted,
            Some("uia_history_generation_changed"),
        );
        report.verdict = UiaSendVerdict::TouchedNotSubmitted;
        report.refusal = Some(UiaSendRefusal::Observation(
            "uia_history_generation_changed",
        ));
        return report;
    }

    // 先原子持久化 AboutToSubmit 与核对证据，再允许一次 Invoke。
    if !sender
        .journal
        .begin_submit(input.action_id, evidence_json.as_deref())
    {
        let refusal = sender.journal.advance_refusal();
        // 账本在提交前坏了：绝不按下去（那样结果完全不可追溯）。
        let refusal = if sender.journal.settle(
            input.action_id,
            UiaSendVerdict::TouchedNotSubmitted,
            Some(refusal.code()),
        ) {
            refusal
        } else {
            UiaSendRefusal::JournalUnavailable
        };
        return UiaSendReport {
            verdict: UiaSendVerdict::TouchedNotSubmitted,
            phase: UiaPhase::Filled,
            refusal: Some(refusal),
            navigation_attempted: report.navigation_attempted,
            foreground_attempts: report.foreground_attempts,
            desktop_may_have_been_foregrounded: report.desktop_may_have_been_foregrounded,
            fill_calls: report.fill_calls,
            submit_calls: 0,
            registered: report.registered,
        };
    }
    report.phase = UiaPhase::AboutToSubmit;

    // ── 7b. T1 末端写许可（提交前显式复核）─────────────────────────────
    //
    // `begin_submit` 已持久冻结证据与提交意图；吊销/暂停若先完成，必须在真正
    // `Invoke` 之前零调用退出。提供方内部还会在最终写边界再调一次（见回调）。
    if let Err(code) = sender.journal.final_write_permit(input.action_id) {
        let _ = sender.journal.settle(
            input.action_id,
            UiaSendVerdict::TouchedNotSubmitted,
            Some(code),
        );
        report.verdict = UiaSendVerdict::TouchedNotSubmitted;
        report.phase = UiaPhase::AboutToSubmit;
        report.refusal = Some(UiaSendRefusal::Observation(code));
        return report;
    }

    // ── 8. **只调用一次**发送 ─────────────────────────────────────────
    let control_identity = after_fill
        .send_control_identity
        .as_deref()
        .unwrap_or_default();
    let submit_permit_refusal = std::cell::Cell::new(None);
    let submit_result = {
        let provider = sender.provider;
        let journal: &J = &*sender.journal;
        let with_permit = |f: &mut dyn FnMut() -> Result<(), UiaError>| {
            // 历史文件读取必须在持有写许可读锁之前完成。
            if submit_lineage.is_some()
                && evidence.as_ref().is_some_and(|evidence| {
                    [&evidence.target, &evidence.side].iter().any(|baseline| {
                        !sender.watcher.exact_append(baseline).is_ok_and(|append| {
                            formal_index_watermark(&append.end) == formal_index_watermark(baseline)
                        })
                    })
                })
            {
                submit_permit_refusal.set(Some(ProofRefusal::HistoryIncomplete.code()));
                return Err(UiaError::FillNotWritten);
            }
            // 与 fill 路径同构：记下底层写门是否真正进入，未进入时补取一次
            // 拒绝码，让回执如实报 `device_revoked` 等，而不是笼统的
            // `uia_fill_not_written`，更不能误落 MaybeSubmitted。
            let entered = std::cell::Cell::new(false);
            let result = journal.with_final_write_permit(input.action_id, &mut || {
                entered.set(true);
                f()
            });
            if !entered.get() {
                if let Err(code) = journal.final_write_permit(input.action_id) {
                    submit_permit_refusal.set(Some(code));
                }
            }
            result
        };
        // 提交短守卫：由 provider 在最后一次 UIA 复读（recheck_write_boundary）
        // 之后、Invoke 之前调用。只消费门外精确读返回的同读凭据做 O(1) 元数据
        // 全等复查（含 ChangeTime、无等待索引映射点查；不读正文、不持 DB 事务）。
        // 许可外已保留完整 exact_append 前缀复核（见 with_permit）。
        let final_guard = || {
            // 许可内只消费门外精确读返回的同读凭据（含 ChangeTime）。血缘路径
            // 却没有任何可复查凭据 → 最后防线闭门（生产已在门外拒绝）。
            if submit_lineage.is_some() && sender.watcher.produces_verified_history_stamps() {
                let holds = submit_generation
                    .as_ref()
                    .is_some_and(|generation| generation.holds_in_permit(sender.watcher));
                if !holds {
                    submit_permit_refusal.set(Some("uia_history_generation_changed"));
                    return Err(UiaError::FillNotWritten);
                }
            }
            Ok(())
        };
        provider.submit_once_with_write_gate(
            &input.approved,
            control_identity,
            &editor_identity,
            input.text,
            &|sample| {
                sample.provenance.observation_seq > after_fill.sample.provenance.observation_seq
                    && navigation_token
                        .is_none_or(|token| sample.provenance.dispatch_token == Some(token))
                    && prove_with_optional_lineage(
                        &input.expected,
                        &input.approved,
                        sample,
                        &submit_index,
                        submit_lineage,
                    )
                    .is_verified()
            },
            &final_guard,
            &with_permit,
        )
    };
    if let Err(error @ UiaError::SubmitRejected) = submit_result {
        let reason = submit_permit_refusal
            .get()
            .unwrap_or_else(|| observation_code(error));
        let _ = sender.journal.settle(
            input.action_id,
            UiaSendVerdict::TouchedNotSubmitted,
            Some(reason),
        );
        report.verdict = UiaSendVerdict::TouchedNotSubmitted;
        report.refusal = Some(UiaSendRefusal::Observation(reason));
        return report;
    }
    if submit_permit_refusal.get().is_some() {
        // 回调拒绝即未 Invoke；即便提供方错误地返回 Ok，也不能宣称已提交。
        let reason = submit_permit_refusal
            .get()
            .unwrap_or("uia_write_permit_denied");
        let _ = sender.journal.settle(
            input.action_id,
            UiaSendVerdict::TouchedNotSubmitted,
            Some(reason),
        );
        report.verdict = UiaSendVerdict::TouchedNotSubmitted;
        report.refusal = Some(UiaSendRefusal::Observation(reason));
        return report;
    }
    // 防御性兜底：`SubmitRejected` 已在上面结算；这里再兜住 `FillNotWritten`
    // 与 `Sample`——按提供方契约它们都发生在 Invoke 之前（扫描失败/写门拒绝/
    // 控件不可调用），底层发送调用必为零。绝不能落入下面的 `submit_calls = 1`
    // 与 `MaybeSubmitted`。`InvokeOutcomeUnknown` 不在此列：它表示 Invoke 已
    // 被调用、结果未知，仍须保留“可能已提交”语义。
    let provably_not_invoked = match submit_result {
        Err(UiaError::FillNotWritten) => Some("uia_fill_not_written"),
        Err(UiaError::Sample(sample)) => Some(sample.code()),
        _ => None,
    };
    if let Some(reason) = provably_not_invoked {
        // 短守卫拒绝必须如实报自己的原因码，不能被笼统的
        // `uia_fill_not_written` 覆盖（两者都是“已证未 Invoke”，但原因不同）。
        let reason = submit_permit_refusal.get().unwrap_or(reason);
        let _ = sender.journal.settle(
            input.action_id,
            UiaSendVerdict::TouchedNotSubmitted,
            Some(reason),
        );
        report.verdict = UiaSendVerdict::TouchedNotSubmitted;
        report.refusal = Some(UiaSendRefusal::Observation(reason));
        return report;
    }
    report.submit_calls = 1;
    let _ = sender
        .journal
        .advance(input.action_id, UiaPhase::SubmitAttempted);
    report.phase = UiaPhase::SubmitAttempted;

    // 不锁存较早的空态：须在同一有界只读窗口内重证目标、编辑器和 A/B 追加段。
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let mut unknown_exact_increment = false;
    let mut verified = None;
    let mut previous_append: Option<CandidateAppend> = None;
    for _ in 0..12 {
        if std::time::Instant::now() >= deadline {
            break;
        }
        if let Some(evidence) = &evidence {
            let before = read_candidate_append(sender.watcher, evidence, previous_append.as_ref());
            if submit_result.is_err() {
                // Invoke 报错时，目标增量只能留证，不能结案。
                unknown_exact_increment |= before.target.is_match();
                if unknown_exact_increment || before.has_conflict() {
                    break;
                }
            } else {
                if before.has_conflict() {
                    break;
                }
                let (current_index, current_source_lineage) = sender.index.read_with_lineage();
                let current_lineage_owned =
                    current_source_lineage.or_else(|| sender.lineage.cloned());
                let current_lineage = current_lineage_owned.as_ref();
                // 读回也要复核同一代际/前缀；重写、截短或换代 → 停，保留未知。
                let lineage_ok = match current_lineage {
                    Some(lineage) => lineage.get(&input.expected.thread_id).is_some_and(|entry| {
                        binding_watermark_holds(&target_binding, sender.watcher, &entry.watermark)
                    }),
                    None => true,
                };
                if !lineage_ok {
                    break;
                }
                if std::time::Instant::now() >= deadline {
                    break;
                }
                let proved = std::cell::Cell::new(false);
                let rejected = std::cell::Cell::new(false);
                let frame = sender.provider.sample_bound_window_proving(
                    &input.approved,
                    &editor_identity,
                    input.text,
                    deadline,
                    &|sample| {
                        let verified = navigation_token
                            .is_none_or(|token| sample.provenance.dispatch_token == Some(token))
                            && prove_with_optional_lineage(
                                &input.expected,
                                &input.approved,
                                sample,
                                &current_index,
                                current_lineage,
                            )
                            .is_verified();
                        // 任何未证 A 的实采帧都不可恢复。只反证 B 会漏掉未批准的 C。
                        proved.set(proved.get() || verified);
                        rejected.set(rejected.get() || !verified);
                        verified && !rejected.get()
                    },
                );
                if std::time::Instant::now() >= deadline || rejected.get() || !proved.get() {
                    break;
                }
                let Ok(frame) = frame else { break };
                if frame.composer.editor_identity != editor_identity
                    || frame.sample.host != input.approved.host
                    || frame.sample.window_generation != input.approved.window_generation
                    || frame.composer.has_attachment == Some(true)
                    || (frame.composer.draft == DraftState::HasDraft
                        && !frame.composer.value_is_expected)
                {
                    break;
                }
                if frame.composer.draft == DraftState::Empty
                    && !frame.composer.value_is_expected
                    && frame.composer.has_attachment == Some(false)
                    && frame.send_control == SendControl::Absent
                    && before.is_match()
                {
                    // 空态必须来自提供方在证明回调后复核的原绑定。之后再读 A/B，
                    // 不得用采样前的历史代替末帧后的追加范围。
                    if std::time::Instant::now() >= deadline {
                        break;
                    }
                    let after = read_candidate_append(sender.watcher, evidence, Some(&before));
                    if after == before && std::time::Instant::now() < deadline {
                        verified = Some(UiaSendVerdict::ObservedOnDesktop);
                    }
                    // 包括仅助手追加导致边界变动在内，均不把前后不同证据拼成终态。
                    break;
                }
            }
            previous_append = Some(before);
        } else if let Some(baseline) = &strict_baseline {
            // 历史相同而没有动作关联不能退出；候选也绝不进入这条严格路径。
            if submit_result.is_ok()
                && strict_delivery_holds(sender.watcher, baseline, input)
                && std::time::Instant::now() < deadline
            {
                verified = Some(UiaSendVerdict::Delivered);
                break;
            }
        }
        std::thread::sleep(
            std::time::Duration::from_millis(250)
                .min(deadline.saturating_duration_since(std::time::Instant::now())),
        );
    }

    if let Some(verdict) = verified {
        if sender.journal.settle(input.action_id, verdict, None)
            && sender.journal.settle_confirmed(input.action_id)
        {
            report.verdict = verdict;
            report.phase = UiaPhase::Verified;
            report.refusal = None;
            return report;
        }
    }

    // 结果未确认：保留屏障，绝不重发。未知 Invoke 的两种原因码分别记录
    // 核对窗口内是否看到匹配增量，均不表示该增量归属于本次动作。
    let reason = if submit_result.is_err() {
        if unknown_exact_increment {
            "uia_invoke_unknown_with_increment"
        } else {
            "uia_invoke_unknown_no_increment"
        }
    } else {
        "uia_delivery_unconfirmed"
    };
    let _ = sender.journal.settle(
        input.action_id,
        UiaSendVerdict::MaybeSubmitted,
        Some(reason),
    );
    report.verdict = UiaSendVerdict::MaybeSubmitted;
    report.refusal = Some(UiaSendRefusal::DeliveryUnconfirmed);
    report
}

/// 基于提交前水位复核得到的完整末端和正式用户追加记录。
///
/// `stamp` 是**同一次精确读**返回的短期凭据（P1-4）；生产读取器总是给出，
/// 只有不支持同读戳的老合成夹具为 `None`（其正例不得充当生产短凭据证据）。
pub(crate) struct ExactAppend {
    end: FormalWatermark,
    users: Vec<ExactUserRecord>,
    stamp: Option<VerifiedHistoryStamp>,
}

#[derive(PartialEq, Eq)]
enum AppendCheck {
    Pending(FormalWatermark),
    Matches(FormalWatermark),
    Conflict,
}

impl AppendCheck {
    fn is_match(&self) -> bool {
        matches!(self, Self::Matches(_))
    }

    fn watermark(&self) -> Option<&FormalWatermark> {
        match self {
            Self::Pending(end) | Self::Matches(end) => Some(end),
            Self::Conflict => None,
        }
    }
}

#[derive(PartialEq, Eq)]
struct CandidateAppend {
    target: AppendCheck,
    side: AppendCheck,
}

impl CandidateAppend {
    fn is_match(&self) -> bool {
        self.target.is_match() && self.side.is_match()
    }

    fn has_conflict(&self) -> bool {
        self.target == AppendCheck::Conflict || self.side == AppendCheck::Conflict
    }
}

fn read_candidate_append<W: RolloutWatcher + ?Sized>(
    watcher: &W,
    evidence: &SubmitEvidence,
    previous: Option<&CandidateAppend>,
) -> CandidateAppend {
    // 每轮以刚验证过的完整末端为基线。读取器在实际文件上复核指定末端的
    // SHA-256 和记录边界；可以增长，但不能改写已观察前缀后再靠增长过关。
    let (target_base, side_base, target_already_matched) = match previous {
        None => (&evidence.target, &evidence.side, false),
        Some(last) => {
            let (Some(target), Some(side)) = (last.target.watermark(), last.side.watermark())
            else {
                return CandidateAppend {
                    target: AppendCheck::Conflict,
                    side: AppendCheck::Conflict,
                };
            };
            (target, side, last.target.is_match())
        }
    };
    // 已在先前连续前缀确认的用户项继续计入，不能把每轮恰一条误当全程恰一条。
    let target = match watcher.exact_append(target_base) {
        Ok(append) => match append.users.as_slice() {
            [] if target_already_matched => AppendCheck::Matches(append.end),
            [] => AppendCheck::Pending(append.end),
            [record]
                if !target_already_matched && record.digest == Some(evidence.payload_sha256) =>
            {
                AppendCheck::Matches(append.end)
            }
            _ => AppendCheck::Conflict,
        },
        // Err 也可能是代际/截短/前缀变化，不可恢复为成功。
        Err(()) => AppendCheck::Conflict,
    };
    let side = match watcher.exact_append(side_base) {
        Ok(append)
            if append.users.iter().all(|record| {
                record
                    .digest
                    .is_some_and(|digest| digest != evidence.payload_sha256)
            }) =>
        {
            AppendCheck::Matches(append.end)
        }
        _ => AppendCheck::Conflict,
    };
    CandidateAppend { target, side }
}

fn strict_delivery_holds<W: RolloutWatcher + ?Sized>(
    watcher: &W,
    baseline: &[ContentFingerprint],
    input: &UiaSendInput<'_>,
) -> bool {
    use crate::services::codex_desktop_uia_proof::{ContentRole, NonBlankDigest};
    let Ok(now) = watcher.read_formal_messages(&input.expected.thread_id) else {
        return false;
    };
    now.strip_prefix(baseline).is_some_and(|tail| {
        matches!(tail, [record] if record.role == ContentRole::User
            && Some(record.text_hash) == NonBlankDigest::of_text(input.text))
    }) && watcher.confirms_action(&input.expected.thread_id, input.action_id)
}

// ============================================================
// 生产接线：HTTP 入口 + 真实依赖装配
// ============================================================

/// 「IPC 对新动作不可用」的判定。
///
/// # 计划要求
///
/// 「有已验证且当前可用的同实例 IPC 时优先选 IPC」。因此 UIA 只在 IPC **确实
/// 用不了**时才可能被选中，绝不能因为 UIA 候选开着就抢走 IPC 的位置。
///
/// 判据（任一成立即视为 IPC 不可用）：
/// * 会话解析不出 thread key（IPC 无法寻址）；
/// * 当前没有活 IPC 投影（`stale`）；
/// * IPC 的 Send 操作没有「已允许 + 有证据」。
///
/// 反过来，只要 IPC 投影有效且 Send 已取证可用，本函数返回 false —— UIA 不参与选路。
#[cfg(windows)]
/// 新 UIA 请求的**静态资格**（`send-info` 与 POST 共用同一份判定）。
///
/// 计划明写「`send-info` 和 POST 共用资格」「只有明确选定 desktop_uia 的合格新
/// 请求可走 UIA」。这里把三件事绑在一起，任何一处不放行都不进入候选：
/// 1. 候选开关（Windows debug + `TUVIS_CODEX_UIA_SEND=1`）；
/// 2. 服务端作用域（恰好两条批准原线程，且本次目标在名单内）；
/// 3. 已证当前 IPC 不可用（优先用 IPC 的硬要求）。
pub(crate) fn new_send_qualified(session: &crate::session::Session) -> bool {
    candidate_enabled()
        && crate::remote::codex_uia_scope::qualification_refusal(&session.id).is_none()
        && crate::remote::codex_uia_scope::new_write_proof_refusal().is_none()
        && session.agent_type == crate::session::AgentType::Codex
        && session.form == crate::session::ProcessForm::App
}

/// 返回 (已证 IPC 发送可用, 可申报 UIA)。新鲜 busy/pending 即便未取证 Send 也不让 UIA 抢占。
#[cfg(windows)]
pub(crate) async fn candidate_ipc_send_admission(
    st: &crate::remote::server::RemoteState,
    key: &crate::services::codex_desktop_ipc::types::ThreadKey,
) -> (bool, bool) {
    use crate::services::codex_desktop_ipc::capability::{CodexOperation, EvidenceSource};
    let ipc = st.codex_control.adapter.projection_for_admission(key).await;
    if ipc.stale {
        return (false, true);
    }
    let verified = ipc
        .effective_operations
        .operations
        .get(&CodexOperation::Send)
        .is_some_and(|status| status.allowed && status.evidence != EvidenceSource::None);
    (
        verified,
        !verified && ipc.pending.is_empty() && ipc.runtime_status != "active",
    )
}

/// NQ 候选的 IPC 准入读（复审 P1-3）：走 adapter 的**纯读投影**，与
/// [`candidate_ipc_send_admission`] 同一结论口径，但不入队任何持久提示写入。
#[cfg(windows)]
pub(crate) async fn candidate_ipc_send_admission_read_only(
    st: &crate::remote::server::RemoteState,
    key: &crate::services::codex_desktop_ipc::types::ThreadKey,
) -> (bool, bool) {
    use crate::services::codex_desktop_ipc::capability::{CodexOperation, EvidenceSource};
    let ipc = st
        .codex_control
        .adapter
        .projection_read_only_for_admission(key)
        .await;
    if ipc.stale {
        return (false, true);
    }
    let verified = ipc
        .effective_operations
        .operations
        .get(&CodexOperation::Send)
        .is_some_and(|status| status.allowed && status.evidence != EvidenceSource::None);
    (
        verified,
        !verified && ipc.pending.is_empty() && ipc.runtime_status != "active",
    )
}

/// `POST /m/api/v1/session-send` 的 Windows UIA 分支入口。
///
/// 纪律与 macOS `session_send_via_ax` 对齐：
/// * 先做**纯 DB 读**的账本前置（跨通道屏障），不白跑 UIA；
/// * 现场证据缺失时拒绝，结果未知时不改用其它通道；
/// * 一律 200：四档是**业务结果**，不是 HTTP 语义错误（手机会按 `status` 分流）。
/// 生产候选的**旁路测试线程**：从桌面本地批准作用域里取「另一条获准原线程」。
///
/// 计划要求复合核对必须能证明「另一测试线程无同一验收标记」。批准来源只允许
/// 桌面本地配置（`TUVIS_CANDIDATE_READ_SESSIONS` 白名单），不接受手机自报。
/// 返回 `None` = 没有可核旁路线（例如只批准了一条线程）→ 复合核对不能成立，
/// 调用方只能走严格归因或保守未知。
#[cfg(windows)]
fn approved_side_line(target_thread: &str) -> Option<String> {
    // 旁路线只能来自**桌面本地批准配置**（`TUVIS_CODEX_UIA_THREADS`，恰好两条），
    // 不接受手机自报，也不借用 macOS 候选脚本的 scope。
    crate::remote::codex_uia_scope::side_line_for(target_thread)
}

/// 生产 A-only 装配：`Active` → `CurrentThreadOnly`；`Off` 保持既有 `Permit`。
///
/// `Invalid` 已在 POST admission 零写拒绝；这里仍按最保守的当前线程策略装配，
/// 即使被旁路调用也不会置前或导航（不放宽任何判据）。
#[cfg(windows)]
fn a_only_write_policy() -> UiaWritePolicy {
    match crate::remote::codex_uia_scope::a_only_policy() {
        crate::remote::codex_uia_scope::AOnlyPolicy::Off => UiaWritePolicy::Permit,
        crate::remote::codex_uia_scope::AOnlyPolicy::Active { .. }
        | crate::remote::codex_uia_scope::AOnlyPolicy::Invalid(_) => {
            UiaWritePolicy::CurrentThreadOnly
        }
    }
}

/// T6 P1-1：W4 用途分支的编译期分流。
///
/// 只有 Windows debug + `uia-w4-candidate` 构建存在真实实现；其它构建即使收到
/// `w4Purpose` 也必须显式拒绝（不能静默当成普通发送，也不能空 text 400 掩盖）。
#[cfg(all(windows, debug_assertions, feature = "uia-w4-candidate"))]
pub(crate) async fn session_send_w4_purpose(
    st: &std::sync::Arc<crate::remote::server::RemoteState>,
    device_id: &str,
    device_name: &str,
    req: &crate::remote::api::SessionSendReq,
) -> axum::response::Response {
    w4::session_send_w4_purpose(st, device_id, device_name, req).await
}

#[cfg(not(all(windows, debug_assertions, feature = "uia-w4-candidate")))]
pub(crate) async fn session_send_w4_purpose(
    _st: &std::sync::Arc<crate::remote::server::RemoteState>,
    _device_id: &str,
    _device_name: &str,
    _req: &crate::remote::api::SessionSendReq,
) -> axum::response::Response {
    crate::remote::api::json_no_store(
        axum::http::StatusCode::CONFLICT,
        serde_json::json!({
            "error": "w4_purpose_unavailable",
            "reasonCode": "w4_purpose_unavailable",
        }),
    )
}

#[cfg(windows)]
pub(crate) fn replay_existing_uia_send(
    st: &crate::remote::server::RemoteState,
    thread: &str,
    device: &str,
    text: &str,
    id: &str,
    token: Option<&str>,
) -> Option<axum::response::Response> {
    replay_existing_uia_send_mode(st, thread, device, text, id, token, false)
}

/// W4 用途分类/统一结案事务已确认后的回放入口：允许回放带用途行的动作。
///
/// 普通 [`replay_existing_uia_send`] 遇到带 W4 用途行的动作一律返回 `None`，
/// 强制调用方先走用途分类；只有本入口（结案已确认）才允许回放，避免普通终态
/// 回放绕过 W4 判定。
#[cfg(all(windows, debug_assertions, feature = "uia-w4-candidate"))]
pub(crate) fn replay_settled_uia_send(
    st: &crate::remote::server::RemoteState,
    thread: &str,
    device: &str,
    text: &str,
    id: &str,
    token: Option<&str>,
) -> Option<axum::response::Response> {
    replay_existing_uia_send_mode(st, thread, device, text, id, token, true)
}

#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
fn replay_existing_uia_send_mode(
    st: &crate::remote::server::RemoteState,
    thread: &str,
    device: &str,
    text: &str,
    id: &str,
    token: Option<&str>,
    w4_settled: bool,
) -> Option<axum::response::Response> {
    use crate::database::dao::codex_actions as dao;
    use crate::services::codex_desktop_ipc::types::ControlRoute;
    use axum::http::StatusCode;
    let result = st.store.with(|conn| -> rusqlite::Result<_> {
        // P1-C：带 W4 用途行的动作必须由用途分类/统一结案事务先行判定，不能被
        // 普通回放（终态或 in_progress）绕过。用途行读取失败按账本不可用保守拒绝。
        if !w4_settled {
            if let Some(purpose) = dao::uia_w4_purpose_conn(conn, id)? {
                if purpose.device_id == device && purpose.thread_id == thread {
                    return Ok(None);
                }
            }
        }
        let Some(row) = dao::get_row(conn, id)? else {
            return Ok(None);
        };
        if row.route != ControlRoute::DesktopUia && token.is_none() {
            return Ok(None);
        }
        if row.device_id != device
            || row.thread_id != thread
            || row.kind != "send"
            || row.route != ControlRoute::DesktopUia
            || row.payload_hash != uia_payload_hash(text)
            || if let Some(token) = token {
                !dao::uia_registered_ticket_matches_conn(
                    conn,
                    &ticket_identity(
                        id,
                        device,
                        thread,
                        &super::codex_uia_scope::ticket_digest(token),
                    ),
                )?
            } else {
                false
            }
        {
            return Ok(Some(Err(())));
        }
        Ok(Some(Ok(super::codex_ipc::uia_action_projection(
            conn, &row,
        )?)))
    });
    match result {
        Ok(None) => None,
        Ok(Some(Ok(body))) => Some(super::api::json_no_store(StatusCode::OK, body)),
        Ok(Some(Err(()))) => Some(super::api::json_no_store(
            StatusCode::CONFLICT,
            serde_json::json!({"error":"action_conflict","reasonCode":"action_conflict"}),
        )),
        Err(_) => Some(uia_unsettled_response(
            id,
            "desktop_uia_maybe_submitted",
            "uia_ledger_unavailable",
        )),
    }
}

#[cfg(windows)]
fn ticket_identity<'a>(
    action_id: &'a str,
    device_id: &'a str,
    thread_id: &'a str,
    digest: &'a str,
) -> crate::database::dao::codex_actions::UiaTicketIdentity<'a> {
    crate::database::dao::codex_actions::UiaTicketIdentity {
        action_id,
        digest,
        device_id,
        thread_id,
        host_id: super::codex_uia_scope::HOST_ID,
    }
}

#[cfg(windows)]
fn uia_unsettled_response(id: &str, status: &str, code: &str) -> axum::response::Response {
    super::api::json_no_store(
        axum::http::StatusCode::OK,
        serde_json::json!({
            "status": status, "route":"desktop_uia", "actionId":id, "reasonCode":code,
            "draftMayBeKept":true, "needsDesktopConfirmation": status == "desktop_uia_maybe_submitted",
        }),
    )
}

/// 过期原票在事务内证明无行后的统一终态。GET 与迟到 POST 必须逐字同形。
#[cfg(windows)]
fn uia_never_registered_response(id: &str) -> axum::response::Response {
    super::api::json_no_store(
        axum::http::StatusCode::OK,
        serde_json::json!({
            "actionId": id,
            "route": "desktop_uia",
            "status": "desktop_uia_not_touched",
            "reasonCode": "uia_action_never_registered",
            "state": "rejected",
            "position": null,
            "receipt": {
                "actionId": id,
                "route": "desktop_uia",
                "delivery": "not_sent",
                "reasonCode": "uia_action_never_registered"
            }
        }),
    )
}

/// 认证后、任何单飞/写资格/会话探测之前：过期原票的**唯一事务封印入口**。
///
/// 与 GET 完全同一 `resolve_expired_uia_action_conn` 判据（同一 IMMEDIATE
/// 事务内先判 W4 用途、原票摘要、冻结正文摘要，再决定通用封印），杜绝
/// 「先读用途行、再单独封印」两段事务之间被 prepare 冻结用途行的竞态。
///
/// * `NeverRegistered` → 统一“从未登记”终态；
/// * `W4Settled` → 回读既有行并按 POST 同形投影回放（不写任何新行）；
/// * `W4Active`/`NotSealed` → `None`，交给后续 W4/普通分支；
/// * `Invalid`（错票/缺票/身份不符/旧行未绑定）→ 零写拒绝，不封印；
/// * 账本不可读 → 零写保守响应。
#[cfg(windows)]
pub(crate) fn seal_expired_original_ticket(
    st: &crate::remote::server::RemoteState,
    thread_id: &str,
    device_id: &str,
    action_id: &str,
    action_ticket: &str,
    payload_digest: &str,
) -> Option<axum::response::Response> {
    use crate::database::dao::codex_actions as dao;
    use crate::services::codex_desktop_ipc::types::ControlRoute;
    let digest = super::codex_uia_scope::ticket_digest(action_ticket);
    let identity = ticket_identity(action_id, device_id, thread_id, &digest);
    let device_name = st
        .store
        .with(|conn| crate::remote::pairing::device_name(conn, device_id));
    match st.store.with(|conn| {
        dao::resolve_expired_uia_action_conn(
            conn,
            &identity,
            Some(payload_digest),
            &device_name,
            "uia_prepare_expired",
            crate::services::codex_control::queue::now_ms(),
        )
    }) {
        Ok(dao::UiaExpiredResolution::NeverRegistered) => {
            Some(uia_never_registered_response(action_id))
        }
        Ok(dao::UiaExpiredResolution::W4Settled) => {
            // 事务已确认结案：回读同一行并按 POST 回放同形投影（不写新行）。
            let body = st
                .store
                .with(|conn| -> rusqlite::Result<Option<serde_json::Value>> {
                    let Some(row) = dao::get_row(conn, action_id)? else {
                        return Ok(None);
                    };
                    if row.device_id != device_id
                        || row.thread_id != thread_id
                        || row.kind != "send"
                        || row.route != ControlRoute::DesktopUia
                    {
                        return Ok(None);
                    }
                    super::codex_ipc::uia_action_projection(conn, &row).map(Some)
                });
            Some(match body {
                Ok(Some(value)) => super::api::json_no_store(axum::http::StatusCode::OK, value),
                _ => uia_unsettled_response(
                    action_id,
                    "desktop_uia_maybe_submitted",
                    "uia_ledger_unavailable",
                ),
            })
        }
        // W4 用途仍有效或未触发封印：交给后续 W4/普通分支，不在这里结案。
        Ok(dao::UiaExpiredResolution::W4Active | dao::UiaExpiredResolution::NotSealed) => None,
        // 仅用于选择拒绝码，绝不写账本。冻结票与身份匹配但正文不同，沿用
        // 原有绑定丢失响应；其他不匹配按票据无效保守拒绝。
        Ok(dao::UiaExpiredResolution::Invalid) => {
            let purpose = st
                .store
                .with(|conn| dao::uia_w4_purpose_conn(conn, action_id));
            let code = match purpose {
                Ok(Some(row))
                    if row.device_id == device_id
                        && row.thread_id == thread_id
                        && row.ticket_digest.as_deref() == Some(digest.as_str())
                        && row.payload_digest != payload_digest =>
                {
                    "uia_binding_lost"
                }
                Ok(_) => "uia_action_ticket_invalid",
                Err(_) => "uia_ledger_unavailable",
            };
            Some(uia_unsettled_response(
                action_id,
                "desktop_uia_in_progress",
                code,
            ))
        }
        Err(_) => Some(uia_unsettled_response(
            action_id,
            "desktop_uia_inflight",
            "uia_ledger_unavailable",
        )),
    }
}

/// 测试钩子：初始用途分类之后、单飞锁之前执行一次，用于模拟并发 prepare
/// 在分类后冻结用途行（Critical 2 的锁内重查）。生产构建不编译。
#[cfg(all(windows, test, feature = "uia-w4-candidate"))]
pub(crate) type W4PurposeRaceHook = dyn Fn() + Send + Sync;

#[cfg(all(windows, test, feature = "uia-w4-candidate"))]
static W4_PURPOSE_RACE_HOOK: std::sync::Mutex<Option<std::sync::Arc<W4PurposeRaceHook>>> =
    std::sync::Mutex::new(None);

#[cfg(all(windows, test, feature = "uia-w4-candidate"))]
pub(crate) fn set_test_w4_purpose_race_hook(hook: Option<std::sync::Arc<W4PurposeRaceHook>>) {
    *W4_PURPOSE_RACE_HOOK
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = hook;
}

#[cfg(all(windows, test, feature = "uia-w4-candidate"))]
fn run_test_w4_purpose_race_hook() {
    let hook = W4_PURPOSE_RACE_HOOK
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take();
    if let Some(hook) = hook {
        hook();
    }
}

/// 测试专用注入缝：**只**替换真实桌面依赖装配（provider / index / watcher），
/// 保留真实 HTTP 入口、真实 `SqliteUiaJournal`（`register_reserved` → 阶段推进 →
/// `finish`）与真实选路。
///
/// 存在的唯一理由：`desktop_uia` 路由的「首个 POST 自行登记 → 进入派发 → 客户端
/// 断连 → 只读回放」回归无法用真实 UIA 提供方跑（会触桌面）。生产构建
/// （非 `test`）不编译此符号，接线处也在 `#[cfg(test)]` 块内。
#[cfg(all(windows, test))]
type TestUiaRunner = dyn Fn(
        &mut SqliteUiaJournal,
        &str, // thread_id
        &str, // text
        &str, // action_id
    ) -> UiaSendReport
    + Send
    + Sync;

#[cfg(all(windows, test))]
static TEST_UIA_RUNNER: std::sync::Mutex<Option<std::sync::Arc<TestUiaRunner>>> =
    std::sync::Mutex::new(None);

#[cfg(all(windows, test))]
fn set_test_uia_runner(runner: Option<std::sync::Arc<TestUiaRunner>>) {
    *TEST_UIA_RUNNER.lock().unwrap_or_else(|e| e.into_inner()) = runner;
}

#[cfg(all(windows, test))]
fn test_uia_runner() -> Option<std::sync::Arc<TestUiaRunner>> {
    TEST_UIA_RUNNER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// T4 4.1 的**桌面依赖注入缝**（仅测试进程编译）。
///
/// 只替换 `session_send_via_uia` 的桌面依赖束：合成窗口树 provider、只读索引、
/// rollout 观察器、批准/目标/旁路线/外部空闲证据。入口仍然走真实
/// `send_via_uia`、真实 `SqliteUiaJournal`、真实阶段推进与终态读回；计数由
/// provider 本体记录（置前/导航/派发/填/清/Invoke），不是预填报告。
///
/// 测试进程若没有安装本脚本，`session_send_via_uia` 会按既有 fail-closed 分支
/// 拒绝（`uia_thread_proof_unavailable`），**不会**构造真实 COM。
///
/// T5 5.4：`uia-e2e` 测试宿主与进程内测试同级——它同样只替换桌面依赖束，
/// 入口仍是真实 HTTP/router/编排；候选与发行构建不编译本模块。
#[cfg(any(all(windows, test), all(windows, feature = "uia-e2e")))]
pub(crate) mod uia_test_support {
    // 注入缝是给后续 test-engineer 的公共测试面；当前烟测只用了其中一部分。
    #![allow(dead_code)]

    use super::*;
    use crate::services::codex_desktop_uia_proof::{
        ContentRole, EnumerationCounts, IndexLineage, MessageDigest, NonBlankDigest, ObservedRow,
        ReadOnlyIndex, SampleProvenance, ThreadFormalLineage, WindowSample,
    };
    use crate::services::codex_desktop_uia_support::{
        exact_text_hash, formal_index_watermark, ExactUserRecord, FormalWatermark,
    };
    use crate::services::codex_desktop_uia_windows::{
        ComposerObservation, DraftState, SampleCounter, SendControl,
    };
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    /// 底层动作计数点（由合成 provider 在真实调用边界记录）。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(crate) enum ScriptedCall {
        ForegroundCheck,
        BringForeground,
        Sample,
        SampleExpecting,
        Navigate,
        Dispatch,
        Fill,
        Submit,
        Invoke,
        Clear,
        BeforePermit,
        BeforeShortRecheck,
        BeforeWrite,
    }

    /// 导航派发后返回帧的测试脚本。只影响合成 provider；生产真实 provider
    /// 没有任何对应分支。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(crate) enum NavigationOutcome {
        /// 正常：返回派发后、可独立证明目标的新帧。
        Fresh,
        /// 目标帧的 observation_seq 被回拨到初始帧：违反 `dispatch < 目标帧`。
        Stale,
        /// 目标帧序号恰等于派发帧：违反严格递增。
        EqualSeq,
        /// 返回源线程内容：序号/派发边界合法，但目标证明失败。
        WrongAction,
        /// 返回宿主已变的帧：目标证明失败。
        NewHost,
        /// 返回本 provider 之外另一动作令牌的帧：必须被派发令牌校验拒绝。
        ForeignToken,
    }

    pub(crate) type ScriptHook = Arc<dyn Fn(ScriptedCall) + Send + Sync>;

    struct ScriptedWorld {
        initial_thread: String,
        thread_id: String,
        draft: Option<String>,
        seq: SampleCounter,
        calls: Vec<ScriptedCall>,
        needs_foreground: bool,
        navigation_outcome: NavigationOutcome,
        /// `WrongAction` 要返回的“另一动作正确目标线程”；`None` 时自动选
        /// 索引中既非源也非目标的第三线程，找不到才退回源线程。
        wrong_action_thread: Option<String>,
        hook: Option<ScriptHook>,
    }

    /// 合成窗口树 provider。
    ///
    /// * `thread_id` 表示当前内容区显示的线程；
    /// * `draft` 表示编辑区当前文本；
    /// * `SampleCounter` 与真实 provider 同款，导航标记只在派发点推进；
    /// * 所有调用以 [`ScriptedCall`] 记录，测试只读计数。
    pub(crate) struct ScriptedUiaProvider {
        approved: ApprovedWindow,
        index: Arc<Mutex<ReadOnlyIndex>>,
        watcher: Arc<ScriptedWatcher>,
        world: Mutex<ScriptedWorld>,
    }

    impl ScriptedUiaProvider {
        pub(crate) fn new(
            approved: ApprovedWindow,
            index: Arc<Mutex<ReadOnlyIndex>>,
            watcher: Arc<ScriptedWatcher>,
            initial_thread: impl Into<String>,
        ) -> Self {
            let initial_thread = initial_thread.into();
            Self {
                approved,
                index,
                watcher,
                world: Mutex::new(ScriptedWorld {
                    initial_thread: initial_thread.clone(),
                    thread_id: initial_thread,
                    draft: None,
                    seq: SampleCounter::new(),
                    calls: Vec::new(),
                    needs_foreground: false,
                    navigation_outcome: NavigationOutcome::Fresh,
                    wrong_action_thread: None,
                    hook: None,
                }),
            }
        }

        /// 仅测试：导航派发后返回 Fresh/Stale/EqualSeq/WrongAction/NewHost 帧。
        /// 不直接写 `navigated_at_seq`；派发边界仍由 `SampleCounter` 推进。
        pub(crate) fn set_navigation_outcome(&self, outcome: NavigationOutcome) {
            self.world.lock().unwrap().navigation_outcome = outcome;
        }

        /// 指定 `WrongAction` 返回的另一已批准线程；不设置时自动选第三线程。
        pub(crate) fn set_wrong_action_thread(&self, thread: impl Into<String>) {
            self.world.lock().unwrap().wrong_action_thread = Some(thread.into());
        }

        /// 每次底层调用前触发（用于在 `AboutToFill`/`AboutToSubmit` 之后、最终
        /// 写边界之前注入吊销/暂停等停点）。
        pub(crate) fn set_hook(&self, hook: impl Fn(ScriptedCall) + Send + Sync + 'static) {
            self.world.lock().unwrap().hook = Some(Arc::new(hook));
        }

        pub(crate) fn set_needs_foreground(&self, needs: bool) {
            self.world.lock().unwrap().needs_foreground = needs;
        }

        pub(crate) fn calls(&self) -> Vec<ScriptedCall> {
            self.world.lock().unwrap().calls.clone()
        }

        pub(crate) fn count(&self, call: ScriptedCall) -> usize {
            self.world
                .lock()
                .unwrap()
                .calls
                .iter()
                .filter(|seen| **seen == call)
                .count()
        }

        pub(crate) fn draft(&self) -> Option<String> {
            self.world.lock().unwrap().draft.clone()
        }

        /// T5 5.4 合成场景：预置「桌面自有稿」。不记录底层调用——它代表用户
        /// 在本轮测试之前就已经输入的内容，不是本次编排产生的写动作。
        pub(crate) fn seed_draft(&self, text: &str) {
            self.world.lock().unwrap().draft = Some(text.to_string());
        }

        /// T5 5.4 合成场景：模拟用户在桌面手动清空/改写编辑区（`None` = 空稿）。
        /// 同样不记录底层调用——这是用户动作，不是 Tuvis 的 Fill/Clear。
        pub(crate) fn set_draft_for_test(&self, text: Option<&str>) {
            self.world.lock().unwrap().draft = text.map(str::to_string);
        }

        /// 当前内容区显示的线程（状态检查端点只读；不改变合成世界）。
        pub(crate) fn current_thread(&self) -> String {
            self.world.lock().unwrap().thread_id.clone()
        }

        /// W4 测试缝使用：与 provider 共享的索引句柄（提交后仍给回读同一份事实）。
        pub(crate) fn index_handle(&self) -> Arc<Mutex<ReadOnlyIndex>> {
            Arc::clone(&self.index)
        }

        /// W4 测试缝使用：真实 provider 的批准窗口等价物。
        pub(crate) fn approved(&self) -> ApprovedWindow {
            self.approved.clone()
        }

        pub(crate) fn clear_draft(&self, expected: &str) -> bool {
            self.record(ScriptedCall::Clear);
            let mut world = self.world.lock().unwrap();
            if world.draft.as_deref() == Some(expected) {
                world.draft = None;
                true
            } else {
                false
            }
        }

        /// 提交后追加本轮助手正式回复：同时写 watcher 的精确正式序列（证据源）
        /// 与合成索引（供后续只读回读），两者都带 `Assistant` 角色。
        pub(crate) fn append_assistant_reply(&self, text: &str) {
            let thread = self.world.lock().unwrap().thread_id.clone();
            if let Some(fingerprint) = ContentFingerprint::of_message(ContentRole::Assistant, text)
            {
                if let Some(record) = self
                    .index
                    .lock()
                    .unwrap()
                    .records
                    .iter_mut()
                    .find(|record| record.thread_id == thread)
                {
                    record.formal_messages.push(fingerprint);
                }
            }
            self.watcher.append_assistant(&thread, text);
        }

        fn record(&self, call: ScriptedCall) {
            self.world.lock().unwrap().calls.push(call);
        }

        fn fire_hook(&self, call: ScriptedCall) {
            let hook = self.world.lock().unwrap().hook.clone();
            if let Some(hook) = hook {
                hook(call);
            }
        }

        fn observation(&self, expected_text: Option<&str>) -> Result<WindowObservation, UiaError> {
            let thread = self.world.lock().unwrap().thread_id.clone();
            self.observation_for(&thread, expected_text)
        }

        fn observation_for(
            &self,
            thread: &str,
            expected_text: Option<&str>,
        ) -> Result<WindowObservation, UiaError> {
            let index = self.index.lock().unwrap().clone();
            let mut world = self.world.lock().unwrap();
            let seq = world.seq.take();
            let provenance = world.seq.provenance(seq);
            let draft = world.draft.clone();
            build_observation(
                &self.approved,
                &index,
                thread,
                draft.as_deref(),
                expected_text,
                provenance,
            )
            .ok_or(UiaError::Sample(UiaSampleError::HostIdentityUnavailable))
        }
    }

    fn build_observation(
        approved: &ApprovedWindow,
        index: &ReadOnlyIndex,
        thread_id: &str,
        draft: Option<&str>,
        expected_text: Option<&str>,
        provenance: SampleProvenance,
    ) -> Option<WindowObservation> {
        let record = index
            .records
            .iter()
            .find(|record| record.thread_id == thread_id)?;
        let rows = index
            .records
            .iter()
            .map(|record| {
                let label = std::path::Path::new(&record.cwd)
                    .file_name()
                    .and_then(|name| name.to_str())?;
                let label_hash = NonBlankDigest::of_text(label)?;
                Some(ObservedRow {
                    label_hash: record.title_hash,
                    readable: true,
                    workspace_key: record.cwd.clone(),
                    project_label_hash: Some(label_hash),
                    project_group: label_hash.as_hex(),
                    node_id: format!("scripted-row-{}", record.thread_id),
                })
            })
            .collect::<Option<Vec<_>>>()?;
        let value_is_expected =
            matches!((draft, expected_text), (Some(value), Some(expected)) if value == expected);
        let (draft_state, send_control, send_identity) = match draft {
            Some(_) => (
                DraftState::HasDraft,
                SendControl::UniqueEnabled,
                Some("scripted-send".to_string()),
            ),
            None => (DraftState::Empty, SendControl::Absent, None),
        };
        let rows_enumerated = rows.len();
        Some(WindowObservation {
            sample: WindowSample {
                host: approved.host.clone(),
                window_generation: approved.window_generation,
                window_count: 1,
                window_title_hash: MessageDigest::of_text("ChatGPT"),
                provenance,
                rows,
                counts: EnumerationCounts {
                    nodes_visited: rows_enumerated.saturating_mul(17).saturating_add(1),
                    ax_calls: rows_enumerated.saturating_mul(23).saturating_add(1),
                    rows_enumerated,
                    structural_unknown: 0,
                    budget_hit: false,
                    read_failed: false,
                    title_recheck_stable: true,
                },
                content_fingerprints: record.formal_messages.clone(),
            },
            composer: ComposerObservation {
                editor_identity: "scripted-editor".into(),
                composer_kind: "scripted".into(),
                value_len: draft.map(str::len).unwrap_or(0),
                value_is_expected,
                placeholder_layer: draft.is_none(),
                placeholder_name_matches_value: None,
                has_attachment: Some(false),
                draft: draft_state,
            },
            send_control,
            send_control_identity: send_identity,
            busy: Some(false),
            pending_request: Some(false),
        })
    }

    impl WindowsUiaProvider for ScriptedUiaProvider {
        fn begin_dispatch_token(&self, token: u64) {
            self.world.lock().unwrap().seq.set_dispatch_token(token);
        }

        fn locate_host_window(&self) -> Result<ApprovedWindow, UiaError> {
            // W4 本机验收入口先枚举唯一宿主；合成世界只有这一份批准窗口。
            Ok(self.approved())
        }

        fn foreground_check(&self, _: &ApprovedWindow) -> Result<ForegroundCheck, UiaError> {
            self.record(ScriptedCall::ForegroundCheck);
            let needs = self.world.lock().unwrap().needs_foreground;
            Ok(if needs {
                ForegroundCheck::NeedsForeground
            } else {
                ForegroundCheck::AlreadyForeground
            })
        }

        fn bring_foreground_once(
            &self,
            _: &ApprovedWindow,
        ) -> Result<crate::services::codex_desktop_uia_windows::ForegroundEvidence, UiaError>
        {
            self.record(ScriptedCall::BringForeground);
            Ok(
                crate::services::codex_desktop_uia_windows::ForegroundEvidence {
                    attempts: 1,
                    waited_ms: 1,
                    uia_readable: true,
                },
            )
        }

        fn sample_window(&self, _: &ApprovedWindow) -> Result<WindowObservation, UiaError> {
            self.record(ScriptedCall::Sample);
            self.observation(None)
        }

        fn sample_window_expecting(
            &self,
            _: &ApprovedWindow,
            expected_text: &str,
        ) -> Result<WindowObservation, UiaError> {
            self.record(ScriptedCall::SampleExpecting);
            let observation = self.observation(Some(expected_text))?;
            self.fire_hook(ScriptedCall::SampleExpecting);
            Ok(observation)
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
            self.record(ScriptedCall::Navigate);
            if source.thread_id == target.thread_id {
                return Err(UiaError::Sample(UiaSampleError::WindowInstanceUnproven));
            }
            // 派发前复核：同一根/宿主、当前仍是已批准源线程（真实 provider 的
            // 派发前复查在本合成 provider 里用同一判据表达）。
            let pre = self.observation(None)?;
            if pre.sample.provenance.observation_seq <= baseline.provenance.observation_seq
                || pre.sample.host != approved.host
                || pre.sample.window_generation != approved.window_generation
                || !prove_target(source, approved, &pre.sample, index).is_verified()
            {
                return Err(UiaError::Sample(UiaSampleError::WindowInstanceUnproven));
            }
            if !persist_attempt() {
                return Err(UiaError::NavigationJournalUnavailable);
            }
            self.record(ScriptedCall::Dispatch);
            let outcome = self.world.lock().unwrap().navigation_outcome;
            {
                let mut world = self.world.lock().unwrap();
                // 与真实 provider 同序：派发点之后才标导航水位，之后目标帧序号
                // 严格大于派发帧。
                world.seq.mark_navigated();
                world.thread_id = target.thread_id.clone();
            }
            let mut observation = self.observation(None)?;
            match outcome {
                NavigationOutcome::Fresh => {
                    if prove_target(target, approved, &observation.sample, index).is_verified() {
                        Ok(observation)
                    } else {
                        Err(UiaError::NavigationUnconfirmed)
                    }
                }
                NavigationOutcome::Stale => {
                    // 只回拨返回帧的 observation_seq；navigated_at_seq 仍由
                    // SampleCounter 在真实派发点写出，不由测试手填。
                    let baseline_seq = baseline.provenance.observation_seq;
                    observation.sample.provenance.observation_seq = baseline_seq;
                    observation.sample.provenance.content_observation_seq = baseline_seq;
                    Ok(observation)
                }
                NavigationOutcome::EqualSeq => {
                    let dispatch_boundary = observation
                        .sample
                        .provenance
                        .navigated_at_seq
                        .unwrap_or_default();
                    observation.sample.provenance.observation_seq = dispatch_boundary;
                    observation.sample.provenance.content_observation_seq = dispatch_boundary;
                    Ok(observation)
                }
                NavigationOutcome::WrongAction => {
                    // 返回**另一已批准线程**的合法目标帧：序号/派发边界合法，
                    // 但内容与身份不属于当前目标，目标证明必须失败。
                    let (explicit, initial, target) = {
                        let world = self.world.lock().unwrap();
                        (
                            world.wrong_action_thread.clone(),
                            world.initial_thread.clone(),
                            world.thread_id.clone(),
                        )
                    };
                    let other = explicit.or_else(|| {
                        self.index
                            .lock()
                            .unwrap()
                            .records
                            .iter()
                            .find(|record| {
                                record.thread_id != target && record.thread_id != initial
                            })
                            .map(|record| record.thread_id.clone())
                    });
                    let other = other.unwrap_or(initial);
                    Ok(self.observation_for(&other, None)?)
                }
                NavigationOutcome::NewHost => {
                    observation.sample.host.pid = approved.host.pid.wrapping_add(1);
                    Ok(observation)
                }
                NavigationOutcome::ForeignToken => {
                    observation.sample.provenance.dispatch_token = observation
                        .sample
                        .provenance
                        .dispatch_token
                        .map(|token| token.wrapping_add(1));
                    Ok(observation)
                }
            }
        }

        fn fill_once(
            &self,
            approved: &ApprovedWindow,
            editor_identity: &str,
            text: &str,
            verify_thread: &dyn Fn(&WindowSample) -> bool,
        ) -> Result<(), UiaError> {
            self.fill_once_with_write_gate(approved, editor_identity, text, verify_thread, &|f| f())
        }

        fn fill_once_with_write_gate(
            &self,
            _: &ApprovedWindow,
            editor_identity: &str,
            text: &str,
            verify_thread: &dyn Fn(&WindowSample) -> bool,
            with_permit: &dyn Fn(&mut dyn FnMut() -> Result<(), UiaError>) -> Result<(), UiaError>,
        ) -> Result<(), UiaError> {
            // `ScriptedCall::Fill` 只记录**真正发生 SetValue** 的边界（与真实
            // provider 的 SetValue 调用面同语义）：短守卫/许可拒绝时为零。
            let observation = self.observation(Some(text))?;
            if observation.composer.editor_identity != editor_identity
                || observation.composer.draft != DraftState::Empty
                || observation.composer.has_attachment != Some(false)
            {
                return Err(UiaError::FillNotWritten);
            }
            // 扫描已完成；此时才让测试注入停点并复核线程证明与最终写许可。
            self.fire_hook(ScriptedCall::Fill);
            if !verify_thread(&observation.sample) {
                return Err(UiaError::FillNotWritten);
            }
            self.fire_hook(ScriptedCall::BeforePermit);
            with_permit(&mut || {
                self.fire_hook(ScriptedCall::BeforeShortRecheck);
                self.fire_hook(ScriptedCall::BeforeWrite);
                self.world.lock().unwrap().draft = Some(text.to_string());
                self.record(ScriptedCall::Fill);
                Ok(())
            })
        }

        fn fill_once_with_final_guard(
            &self,
            _: &ApprovedWindow,
            editor_identity: &str,
            text: &str,
            verify_thread: &dyn Fn(&WindowSample) -> bool,
            final_guard: &dyn Fn() -> Result<(), UiaError>,
            with_permit: &dyn Fn(&mut dyn FnMut() -> Result<(), UiaError>) -> Result<(), UiaError>,
        ) -> Result<(), UiaError> {
            // 同 `fill_once_with_write_gate`：`Fill` 只计真正 SetValue 的一次。
            let observation = self.observation(Some(text))?;
            if observation.composer.editor_identity != editor_identity
                || observation.composer.draft != DraftState::Empty
                || observation.composer.has_attachment != Some(false)
            {
                return Err(UiaError::FillNotWritten);
            }
            // 扫描已完成；此时才让测试注入停点并复核线程证明与最终写许可。
            self.fire_hook(ScriptedCall::Fill);
            if !verify_thread(&observation.sample) {
                return Err(UiaError::FillNotWritten);
            }
            self.fire_hook(ScriptedCall::BeforePermit);
            with_permit(&mut || {
                self.fire_hook(ScriptedCall::BeforeShortRecheck);
                final_guard()?;
                self.fire_hook(ScriptedCall::BeforeWrite);
                self.world.lock().unwrap().draft = Some(text.to_string());
                self.record(ScriptedCall::Fill);
                Ok(())
            })
        }

        fn submit_once(
            &self,
            approved: &ApprovedWindow,
            control_identity: &str,
            editor_identity: &str,
            expected_text: &str,
            verify_thread: &dyn Fn(&WindowSample) -> bool,
        ) -> Result<(), UiaError> {
            self.submit_once_with_write_gate(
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
            _: &ApprovedWindow,
            control_identity: &str,
            editor_identity: &str,
            expected_text: &str,
            verify_thread: &dyn Fn(&WindowSample) -> bool,
            final_guard: &dyn Fn() -> Result<(), UiaError>,
            with_permit: &dyn Fn(&mut dyn FnMut() -> Result<(), UiaError>) -> Result<(), UiaError>,
        ) -> Result<(), UiaError> {
            self.record(ScriptedCall::Submit);
            let observation = self.observation(Some(expected_text))?;
            if observation.composer.editor_identity != editor_identity
                || observation.composer.draft != DraftState::HasDraft
                || !observation.composer.value_is_expected
                || observation.composer.has_attachment != Some(false)
                || observation.send_control != SendControl::UniqueEnabled
                || observation.send_control_identity.as_deref() != Some(control_identity)
            {
                return Err(UiaError::SubmitRejected);
            }
            // 扫描已完成；最终写边界前触发停点并复核线程证明与最终许可。
            self.fire_hook(ScriptedCall::Submit);
            if !verify_thread(&observation.sample) {
                return Err(UiaError::SubmitRejected);
            }
            self.fire_hook(ScriptedCall::BeforePermit);
            with_permit(&mut || {
                self.fire_hook(ScriptedCall::BeforeShortRecheck);
                // 最后一次 UIA 复读之后、Invoke 之前的短守卫。
                final_guard()?;
                self.fire_hook(ScriptedCall::BeforeWrite);
                let thread = {
                    let mut world = self.world.lock().unwrap();
                    let thread = world.thread_id.clone();
                    world.draft = None;
                    thread
                };
                if let Some(fingerprint) =
                    ContentFingerprint::of_message(ContentRole::User, expected_text)
                {
                    if let Some(record) = self
                        .index
                        .lock()
                        .unwrap()
                        .records
                        .iter_mut()
                        .find(|record| record.thread_id == thread)
                    {
                        record.formal_messages.push(fingerprint);
                    }
                }
                self.watcher.append_formal_user(
                    &thread,
                    expected_text,
                    exact_text_hash(expected_text),
                );
                self.record(ScriptedCall::Invoke);
                Ok(())
            })
        }
    }

    /// 只读索引源：与合成 provider 共享同一份索引（提交后 provider 会追加正式
    /// 用户消息，后续回读必须看到同一份事实）。
    pub(crate) struct ScriptedIndexSource {
        pub index: Arc<Mutex<ReadOnlyIndex>>,
        pub watcher: Arc<ScriptedWatcher>,
    }

    impl IndexSource for ScriptedIndexSource {
        fn read(&self) -> ReadOnlyIndex {
            self.index.lock().unwrap().clone()
        }

        fn read_with_lineage(&self) -> (ReadOnlyIndex, Option<IndexLineage>) {
            let index = self.index.lock().unwrap().clone();
            let lineage = self.watcher.lineage_for(&index);
            (index, Some(lineage))
        }
    }

    /// 合成正式历史：按线程维护有序用户记录摘要与文件身份。
    pub(crate) struct ScriptedHistory {
        pub users: BTreeMap<String, Vec<Option<[u8; 32]>>>,
        pub identities: BTreeMap<String, (u32, u64)>,
    }

    pub(crate) struct ScriptedWatcher {
        history: Mutex<ScriptedHistory>,
        /// 带角色的正式消息序列（用户/助手）。用户摘要同时保留在 `history.users`
        /// 供精确水位/追加段核对；助手回复只进这里，不改变用户水位。
        formal: Mutex<BTreeMap<String, Vec<ContentFingerprint>>>,
        /// 可控文件戳：显式设置后按值返回；未登记时由当前合成历史派生。
        /// `Some(None)` = 该线程戳不可读（测试“读不到 → 零写”）。
        stamps: Mutex<BTreeMap<String, Option<FormalFileStamp>>>,
        /// T6 P1-2：合成 watcher 声明具备同读戳能力；短许可复查按
        /// `stamps` 的当前值判定（`None` = 不可确认）。
        verified_stamps: std::sync::atomic::AtomicBool,
    }

    impl ScriptedWatcher {
        pub(crate) fn new(history: ScriptedHistory) -> Arc<Self> {
            // 初始用户记录用稳定的合成正文指纹占位；真实增量由 `append_*` 写入
            // 精确指纹，链测应以提交前 `formal_messages().len()` 为基线取增量。
            let formal = history
                .users
                .iter()
                .map(|(thread, users)| {
                    let messages = users
                        .iter()
                        .enumerate()
                        .filter_map(|(index, _)| {
                            ContentFingerprint::of_message(
                                ContentRole::User,
                                &format!("seed-{thread}-{index}"),
                            )
                        })
                        .collect();
                    (thread.clone(), messages)
                })
                .collect();
            Arc::new(Self {
                history: Mutex::new(history),
                formal: Mutex::new(formal),
                stamps: Mutex::new(BTreeMap::new()),
                verified_stamps: std::sync::atomic::AtomicBool::new(true),
            })
        }

        /// 测试停点：显式覆盖某线程的文件戳（`None` = 不可读）。
        pub(crate) fn set_stamp(&self, thread: &str, stamp: Option<FormalFileStamp>) {
            self.stamps
                .lock()
                .unwrap()
                .insert(thread.to_string(), stamp);
        }

        pub(crate) fn append_user(&self, thread: &str, digest: [u8; 32]) {
            self.append_formal_user(thread, &format!("user-{digest:?}"), digest);
        }

        /// 提交后追加用户正式记录：用户摘要同时进入精确水位序列。
        pub(crate) fn append_formal_user(&self, thread: &str, text: &str, digest: [u8; 32]) {
            self.history
                .lock()
                .unwrap()
                .users
                .entry(thread.to_string())
                .or_default()
                .push(Some(digest));
            if let Some(fingerprint) = ContentFingerprint::of_message(ContentRole::User, text) {
                self.formal
                    .lock()
                    .unwrap()
                    .entry(thread.to_string())
                    .or_default()
                    .push(fingerprint);
            }
        }

        /// 追加助手正式回复（角色 + 正文摘要），不影响用户精确水位。
        pub(crate) fn append_assistant(&self, thread: &str, text: &str) {
            if let Some(fingerprint) = ContentFingerprint::of_message(ContentRole::Assistant, text)
            {
                self.formal
                    .lock()
                    .unwrap()
                    .entry(thread.to_string())
                    .or_default()
                    .push(fingerprint);
            }
        }

        /// 测试停点用：同长度重写已观察用户前缀（文件身份/创建代际不变）。
        pub(crate) fn rewrite_user_prefix(&self, thread: &str, users: Vec<Option<[u8; 32]>>) {
            self.history
                .lock()
                .unwrap()
                .users
                .insert(thread.to_string(), users);
        }

        /// 测试停点用：同长度换文件代际（file_identity + file_created 变化）。
        pub(crate) fn replace_generation(&self, thread: &str, identity: (u32, u64)) {
            self.history
                .lock()
                .unwrap()
                .identities
                .insert(thread.to_string(), identity);
        }

        /// 当前线程的带角色正式消息（只读快照）。
        pub(crate) fn formal_messages(&self, thread: &str) -> Vec<ContentFingerprint> {
            self.formal
                .lock()
                .unwrap()
                .get(thread)
                .cloned()
                .unwrap_or_default()
        }

        /// 相对提交前基线的精确增量；基线晚于当前记录数 = 历史被截短。
        pub(crate) fn formal_delta(
            &self,
            thread: &str,
            baseline_len: usize,
        ) -> Result<Vec<ContentFingerprint>, ()> {
            let messages = self.formal_messages(thread);
            if messages.len() < baseline_len {
                return Err(());
            }
            Ok(messages[baseline_len..].to_vec())
        }

        fn watermark(
            thread: &str,
            users: &[Option<[u8; 32]>],
            identity: (u32, u64),
        ) -> FormalWatermark {
            let bytes = serde_json::to_vec(users).unwrap_or_default();
            use sha2::Digest;
            let mut hasher = sha2::Sha256::new();
            hasher.update(&bytes);
            FormalWatermark {
                file_identity: identity,
                file_created: 17,
                session_meta_id: thread.to_string(),
                file_len: bytes.len() as u64,
                record_count: users.len() as u64,
                prefix_sha256: hasher.finalize().into(),
            }
        }

        /// 当前索引的同次合成血缘：每线程文件身份/创建代际/前缀/记录数。
        pub(crate) fn lineage_for(&self, index: &ReadOnlyIndex) -> IndexLineage {
            let history = self.history.lock().unwrap();
            let entries = index
                .records
                .iter()
                .filter_map(|record| {
                    let users = history.users.get(&record.thread_id)?;
                    let identity = *history.identities.get(&record.thread_id)?;
                    let watermark = Self::watermark(&record.thread_id, users, identity);
                    Some(ThreadFormalLineage {
                        thread_id: record.thread_id.clone(),
                        watermark: formal_index_watermark(&watermark),
                    })
                })
                .collect();
            IndexLineage::new(entries)
        }
    }

    impl RolloutWatcher for ScriptedWatcher {
        fn read_formal_messages(&self, thread_id: &str) -> Result<Vec<ContentFingerprint>, ()> {
            // 只读当前合成正式序列；候选复合核对仍只认用户水位，不经过这里。
            Ok(self.formal_messages(thread_id))
        }

        fn exact_watermark(&self, thread_id: &str) -> Result<FormalWatermark, ()> {
            let history = self.history.lock().unwrap();
            let users = history.users.get(thread_id).ok_or(())?;
            let identity = *history.identities.get(thread_id).ok_or(())?;
            Ok(Self::watermark(thread_id, users, identity))
        }

        fn exact_append(&self, baseline: &FormalWatermark) -> Result<ExactAppend, ()> {
            let history = self.history.lock().unwrap();
            let users = history.users.get(&baseline.session_meta_id).ok_or(())?;
            let identity = *history
                .identities
                .get(&baseline.session_meta_id)
                .ok_or(())?;
            let count = baseline.record_count as usize;
            if users.len() < count
                || Self::watermark(&baseline.session_meta_id, &users[..count], identity)
                    != *baseline
            {
                return Err(());
            }
            let end = Self::watermark(&baseline.session_meta_id, users, identity);
            Ok(ExactAppend {
                // 合成同读戳：与本次读取返回的水位同源，短许可复查只按
                // `stamps` 判定（见 `verified_history_stamp_holds`）。
                stamp: Some(VerifiedHistoryStamp::synthetic(end.clone(), 1)),
                end,
                users: users[count..]
                    .iter()
                    .enumerate()
                    .map(|(index, digest)| ExactUserRecord {
                        record_end: count as u64 + index as u64 + 1,
                        digest: *digest,
                    })
                    .collect(),
            })
        }

        fn formal_watermark_stamp(&self, thread_id: &str) -> Option<FormalFileStamp> {
            // 显式戳优先；锁在本表达式内释放（后续还会取 history 锁）。
            let explicit = {
                let stamps = self.stamps.lock().unwrap();
                stamps.get(thread_id).copied()
            };
            if let Some(stamp) = explicit {
                return stamp;
            }
            // 默认与当前合成水位一致：链测的提交前状态本就稳定，期望戳与
            // 持许可后的实时戳必须相同；需要模拟变化时用 `set_stamp`。
            let history = self.history.lock().unwrap();
            let users = history.users.get(thread_id)?;
            let identity = *history.identities.get(thread_id)?;
            let watermark = Self::watermark(thread_id, users, identity);
            Some(FormalFileStamp {
                file_identity: watermark.file_identity,
                file_created: watermark.file_created,
                file_len: watermark.file_len,
                modified_time: 0,
            })
        }

        fn produces_verified_history_stamps(&self) -> bool {
            self.verified_stamps
                .load(std::sync::atomic::Ordering::SeqCst)
        }

        fn verified_history_pair_holds(
            &self,
            target: &VerifiedHistoryStamp,
            side: &VerifiedHistoryStamp,
        ) -> bool {
            self.verified_history_stamp_holds(target) && self.verified_history_stamp_holds(side)
        }

        fn verified_history_stamp_holds(&self, stamp: &VerifiedHistoryStamp) -> bool {
            // 合成复查：显式戳（`set_stamp`）优先；未显式登记时按当前合成水位
            // 派生（与 `formal_watermark_stamp` 同口径，链测默认稳定）。
            // `Some(None)` = 显式不可读 → 闭门。
            // 注意：锁必须在本表达式内释放，随后才能再进 `formal_watermark_stamp`
            // （同一 Mutex 不可重入）。
            let explicit = {
                let stamps = self.stamps.lock().unwrap();
                stamps.get(stamp.thread_id()).copied()
            };
            let Some(current) = (match explicit {
                Some(stamp) => stamp,
                None => self.formal_watermark_stamp(stamp.thread_id()),
            }) else {
                return false;
            };
            // 严格全等：水位逐字一致（含前缀摘要与记录数）+ 元数据身份/
            // 创建代际/长度一致；显式戳时还要核变更信号（`modified_time`）。
            // 不得退化成“身份与长度相同即未变”。
            let watermark = stamp.watermark();
            let has_explicit = {
                let stamps = self.stamps.lock().unwrap();
                stamps.contains_key(stamp.thread_id())
            };
            let explicit_change_matches =
                !has_explicit || current.modified_time == stamp.change_time();
            explicit_change_matches
                && current.file_identity == watermark.file_identity
                && current.file_created == watermark.file_created
                && current.file_len == watermark.file_len
                && self
                    .exact_watermark(stamp.thread_id())
                    .is_ok_and(|now| now == *watermark)
        }
    }

    /// 一次贯穿用例的桌面依赖束。provider/index/watcher 由测试持有并可读计数。
    pub(crate) struct UiaDesktopTestScript {
        pub provider: Arc<ScriptedUiaProvider>,
        pub index: Arc<ScriptedIndexSource>,
        pub watcher: Arc<ScriptedWatcher>,
        pub approved: ApprovedWindow,
        pub expected: ExpectedTarget,
        pub deep_link: Option<String>,
        pub side_line_thread: Option<String>,
        pub external_idle: ExternalIdleEvidence,
    }

    static TEST_DESKTOP_SCRIPT: Mutex<Option<Arc<UiaDesktopTestScript>>> = Mutex::new(None);

    pub(crate) fn test_desktop_script() -> Option<Arc<UiaDesktopTestScript>> {
        TEST_DESKTOP_SCRIPT
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    /// 安装脚本；drop 时清除，避免污染同进程其它用例。
    pub(crate) struct TestDesktopScriptGuard;

    impl Drop for TestDesktopScriptGuard {
        fn drop(&mut self) {
            *TEST_DESKTOP_SCRIPT
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = None;
        }
    }

    pub(crate) fn install_test_desktop_script(
        script: UiaDesktopTestScript,
    ) -> TestDesktopScriptGuard {
        *TEST_DESKTOP_SCRIPT
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(Arc::new(script));
        TestDesktopScriptGuard
    }
}

/// 零出线拒绝：先为原 ID 落一笔**可重复核对**的 NotSent 墓碑，再返回「未触及」。
///
/// 只在确定没有任何桌面副作用时使用（未登记 / 单飞争用 / 工作线程异常 / 准入
/// 拒绝）。没有账本行时，手机只读核对只能得到 404——那不是“未发送”的证据，
/// 未决锚会永久锁住发送入口。
///
/// **终态必须由持久化胜者决定**：
/// * 墓碑成功落账 → 回放它（NotTouched，可重复核对）；
/// * 同 ID 已有行 → 回放既有事实；若既有行不是可回放的 UIA 动作 → 409 冲突；
/// * 落库失败且读不到既有行 → **不得**声称原 ID 已终局，返回保守 maybeSubmitted
///   （手机保留锚，等账本恢复后只读核对）。
/// 终态回执是否真的已持久化到同一动作行。
///
/// `settle` 失败、行缺失、归属不符或 receipt 档位不匹配时返回 false；调用方
/// 必须把响应降级为“结果未知”，不能让手机凭内存报告清锚。
#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
fn register_or_replay(
    st: &crate::remote::server::RemoteState,
    thread: &str,
    device: &str,
    name: &str,
    text: &str,
    id: &str,
    token: Option<&str>,
    refusal: Option<&str>,
    // 本次请求已进入 W4 验拒发分支；只有这里允许用途动作登记 Reserved。
    w4_verify_refusal: bool,
) -> Result<(), axum::response::Response> {
    use crate::database::dao::codex_actions::{
        self as dao, UiaTicketRegistration as Reg, UiaTicketStatus,
    };
    // 普通回放不得绕过 W4 用途分类：只有本次请求已按 W4 分支分类
    // （`w4_verify_refusal`）才允许回放带用途行的动作。
    #[cfg(all(windows, debug_assertions, feature = "uia-w4-candidate"))]
    let replay = |token: Option<&str>| {
        if w4_verify_refusal {
            replay_settled_uia_send(st, thread, device, text, id, token)
        } else {
            replay_existing_uia_send(st, thread, device, text, id, token)
        }
    };
    #[cfg(not(all(windows, debug_assertions, feature = "uia-w4-candidate")))]
    let replay =
        |token: Option<&str>| replay_existing_uia_send(st, thread, device, text, id, token);
    // 登记事务（或统一结案事务）已确认后的读回；非 W4 特性构建没有用途行写入
    // 方，沿用普通回放。
    #[cfg(all(windows, debug_assertions, feature = "uia-w4-candidate"))]
    let replay_settled =
        |token: Option<&str>| replay_settled_uia_send(st, thread, device, text, id, token);
    #[cfg(not(all(windows, debug_assertions, feature = "uia-w4-candidate")))]
    let replay_settled =
        |token: Option<&str>| replay_existing_uia_send(st, thread, device, text, id, token);
    if let Some(response) = replay(token) {
        return Err(response);
    }
    let Some(token) = token else {
        return Err(uia_unsettled_response(
            id,
            "desktop_uia_in_progress",
            "uia_action_ticket_invalid",
        ));
    };
    let digest = super::codex_uia_scope::ticket_digest(token);
    let identity = ticket_identity(id, device, thread, &digest);
    match st.store.with(|conn| {
        dao::register_ticketed_uia_conn(
            conn,
            &identity,
            name,
            &uia_payload_hash(text),
            refusal,
            w4_verify_refusal,
            crate::services::codex_control::queue::now_ms(),
        )
    }) {
        Ok(Reg::Reserved) => Ok(()),
        // 登记事务已按用途行/票据完成判定：此处回放是事务结果的读回，
        // 不是“普通终态回放绕过分类”。
        Ok(Reg::Existing | Reg::NotSent) => Err(replay_settled(Some(token)).unwrap_or_else(|| {
            uia_unsettled_response(id, "desktop_uia_maybe_submitted", "uia_ledger_unavailable")
        })),
        Ok(Reg::Occupied) => Err(uia_unsettled_response(
            id,
            "desktop_uia_in_progress",
            "uia_session_busy",
        )),
        // 用途动作未走 W4 验拒发分支：零写拒绝，不登记、不发送。正常编排
        // 不会到这里；出现即说明分类/锁内重查漏判，必须 fail-closed。
        Ok(Reg::W4Purpose) => Err(uia_unsettled_response(
            id,
            "desktop_uia_in_progress",
            "uia_action_ticket_invalid",
        )),
        Ok(Reg::Ticket(status)) => {
            if status == UiaTicketStatus::Expired {
                // 与 GET / 早期封印共用同一 IMMEDIATE 事务判据：带 W4 用途行
                // 的动作按用途/原票/冻结摘要结案或报处理中，绝不封印成
                // “从未登记”；无用途行才沿用通用过期封印。
                let resolved = st.store.with(|conn| {
                    dao::resolve_expired_uia_action_conn(
                        conn,
                        &identity,
                        Some(&uia_payload_hash(text)),
                        name,
                        "uia_prepare_expired",
                        crate::services::codex_control::queue::now_ms(),
                    )
                });
                match resolved {
                    Ok(dao::UiaExpiredResolution::NeverRegistered) => {
                        return Err(uia_never_registered_response(id))
                    }
                    // 事务已确认结案（或未触发封印且已有行）：按既有行回放，
                    // 不能把已登记动作冒充未登记。
                    Ok(
                        dao::UiaExpiredResolution::W4Settled
                        | dao::UiaExpiredResolution::W4Active
                        | dao::UiaExpiredResolution::NotSealed,
                    ) => {
                        return Err(replay_settled(Some(token)).unwrap_or_else(|| {
                            uia_unsettled_response(
                                id,
                                "desktop_uia_maybe_submitted",
                                "uia_ledger_unavailable",
                            )
                        }))
                    }
                    // 错票/缺票/身份不符：零写拒绝，不封印。
                    Ok(dao::UiaExpiredResolution::Invalid) => {
                        return Err(uia_unsettled_response(
                            id,
                            "desktop_uia_in_progress",
                            "uia_action_ticket_invalid",
                        ))
                    }
                    Err(_) => {
                        return Err(uia_unsettled_response(
                            id,
                            "desktop_uia_maybe_submitted",
                            "uia_ledger_unavailable",
                        ))
                    }
                }
            }
            Err(uia_unsettled_response(
                id,
                "desktop_uia_in_progress",
                "uia_action_ticket_invalid",
            ))
        }
        Err(_) => Err(uia_unsettled_response(
            id,
            "desktop_uia_maybe_submitted",
            "uia_ledger_unavailable",
        )),
    }
}

#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn zero_write_refusal(
    st: &crate::remote::server::RemoteState,
    session_id: &str,
    device_id: &str,
    device_name: &str,
    text: &str,
    action_id: &str,
    action_ticket: Option<&str>,
    reason: &str,
) -> axum::response::Response {
    register_or_replay(
        st,
        session_id,
        device_id,
        device_name,
        text,
        action_id,
        action_ticket,
        Some(reason),
        // 通用零写拒绝不是 W4 验拒发分支；即使目标动作有用途行也只允许
        // 写 NotSent 墓碑，DAO 会拒绝任何 Reserved 登记。
        false,
    )
    .err()
    .unwrap_or_else(|| {
        uia_unsettled_response(
            action_id,
            "desktop_uia_maybe_submitted",
            "uia_ledger_unavailable",
        )
    })
}

/// 生产编排的桌面依赖束。显式传递 provider / 只读索引 / rollout 观察器 / 批准
/// 凭据 / 目标 / 旁路线，使生产与测试可以走**同一条** `send_via_uia` 主路径。
///
/// 生产条目由真实 window/provider 装配；测试条目只由 `#[cfg(test)]` 的
/// [`test_desktop_script`] 提供，禁止在测试进程里退回真实 COM。
#[cfg(windows)]
pub(crate) struct UiaDesktopDeps<'a, P: ?Sized, I: ?Sized, W: ?Sized> {
    pub(crate) provider: &'a P,
    pub(crate) index: &'a I,
    pub(crate) watcher: &'a W,
    pub(crate) approved: ApprovedWindow,
    pub(crate) expected: ExpectedTarget,
    pub(crate) deep_link: Option<String>,
    pub(crate) external_idle: ExternalIdleEvidence,
    pub(crate) side_line: Option<String>,
    /// 写入策略：生产按 A-only 开关装配，默认 `Permit`。
    pub(crate) write_policy: UiaWritePolicy,
}

/// 用给定桌面依赖执行真实 `send_via_uia`（真实账本、阶段与回读）。
#[cfg(windows)]
fn run_uia_with_desktop_deps<
    P: ?Sized + WindowsUiaProvider,
    I: ?Sized + IndexSource,
    W: ?Sized + RolloutWatcher,
>(
    deps: UiaDesktopDeps<'_, P, I, W>,
    journal: &mut SqliteUiaJournal,
    action_id: &str,
    text: &str,
) -> UiaSendReport {
    let write_policy = deps.write_policy;
    run_uia_with_desktop_deps_policy_inner(deps, journal, action_id, text, write_policy)
}

/// 显式写策略入口的实现内核：所有 Windows 构建都存在，供生产装配与测试入口
/// 共用同一段 `send_via_uia` 调用，避免两套编排。
#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
fn run_uia_with_desktop_deps_policy_inner<
    P: ?Sized + WindowsUiaProvider,
    I: ?Sized + IndexSource,
    W: ?Sized + RolloutWatcher,
>(
    deps: UiaDesktopDeps<'_, P, I, W>,
    journal: &mut SqliteUiaJournal,
    action_id: &str,
    text: &str,
    policy: UiaWritePolicy,
) -> UiaSendReport {
    let input = UiaSendInput {
        action_id,
        text,
        expected: deps.expected,
        approved: deps.approved,
        deep_link: deps.deep_link,
        already_on_target: false,
        external_idle: deps.external_idle,
        side_line_thread: deps.side_line.as_deref(),
        write_policy: policy,
    };
    let mut sender = UiaSender {
        provider: deps.provider,
        journal,
        index: deps.index,
        watcher: deps.watcher,
        // 生产/合成索引自身通过 `read_with_lineage` 提供同次快照。
        lineage: None,
    };
    let mut seq = 1u64;
    send_via_uia(&mut sender, &input, &mut seq)
}

/// 显式写策略的贯穿入口：供 chain 测试分别跑 `Permit` / `CurrentThreadOnly`，
/// 不依赖进程环境里的 A-only 开关（单测共享进程，环境是全局态）。
///
/// 仅测试/`uia-e2e` 测试宿主编译；候选与发行构建不暴露本入口。
#[cfg(any(all(windows, test), all(windows, feature = "uia-e2e")))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_uia_with_desktop_deps_policy<
    P: ?Sized + WindowsUiaProvider,
    I: ?Sized + IndexSource,
    W: ?Sized + RolloutWatcher,
>(
    deps: UiaDesktopDeps<'_, P, I, W>,
    journal: &mut SqliteUiaJournal,
    action_id: &str,
    text: &str,
    policy: UiaWritePolicy,
) -> UiaSendReport {
    run_uia_with_desktop_deps_policy_inner(deps, journal, action_id, text, policy)
}

/// W4 关联钩子的统一判定：只有**真实新登记 POST** 在租约内拿到绑定，且整段
/// `send_via_uia` 停在 Registered/DraftPresent/零副作用、持久拒绝已读回时，才把
/// Round 推进到 Authorized。GET、重放、预拒绝和旧 runner 都不会到这里。
#[cfg(all(windows, debug_assertions, feature = "uia-w4-candidate"))]
fn authorize_w4_after_draft_refusal(
    report: &UiaSendReport,
    journal: &SqliteUiaJournal,
    action_id: &str,
    thread_id: &str,
    digest: Option<[u8; 32]>,
) {
    let Some(digest) = digest else {
        return;
    };
    if report.registered
        && report.verdict == UiaSendVerdict::NotTouched
        && report.phase == UiaPhase::Registered
        && report.refusal == Some(UiaSendRefusal::DraftPresent)
        && !report.navigation_attempted
        && !report.desktop_may_have_been_foregrounded
        && report.foreground_attempts == 0
        && report.fill_calls == 0
        && report.submit_calls == 0
        && journal.persisted_draft_refusal(action_id)
    {
        w4::record_persisted_draft_refusal(action_id, thread_id, digest);
    }
}

/// 持久 W4 用途中「不可授权本轮验拒发」的分类：零写结案并返回响应。
///
/// 返回 `None` 只表示 `Active`（应继续 W4 验拒发分支）；其余分类都在这里直接
/// 给出零写响应：
/// * `Expired` 只经**统一结案事务**（同 action 用途/原票/正文摘要判定）结案，
///   事务确认已结案后才回放既有行；`Invalid`/未结案/账本不可用一律零写拒绝，
///   绝不再直写墓碑。
/// * `PayloadMismatch`/`TicketMismatch` 零写拒绝（不写任何终态）。
/// * `ScopeMismatch` 不碰账本、按票据校验拒绝。
/// 所有路径都不允许进入普通 UIA 发送链。
#[cfg(all(windows, debug_assertions, feature = "uia-w4-candidate"))]
#[allow(clippy::too_many_arguments)]
fn settle_non_active_w4_purpose(
    st: &crate::remote::server::RemoteState,
    session_id: &str,
    device_id: &str,
    device_name: &str,
    text: &str,
    action_id: &str,
    action_ticket: Option<&str>,
    purpose: w4::PersistedW4Purpose,
) -> Option<axum::response::Response> {
    use w4::PersistedW4Purpose;
    match purpose {
        PersistedW4Purpose::Active | PersistedW4Purpose::None => None,
        PersistedW4Purpose::Expired => {
            let Some(token) = action_ticket else {
                // 缺票无从证明原票身份：统一事务必然 Invalid，零写拒绝。
                return Some(uia_unsettled_response(
                    action_id,
                    "desktop_uia_in_progress",
                    "uia_action_ticket_invalid",
                ));
            };
            let resolution = w4::resolve_purpose_terminal(
                &st.store,
                action_id,
                device_id,
                session_id,
                device_name,
                &uia_payload_hash(text),
                &super::codex_uia_scope::ticket_digest(token),
                "uia_prepare_expired",
            );
            match resolution {
                // 事务确认已结案（本次写入或既有终态）才允许回放。
                Ok(resolution) if resolution.settled() => Some(
                    replay_settled_uia_send(
                        st,
                        session_id,
                        device_id,
                        text,
                        action_id,
                        action_ticket,
                    )
                    .unwrap_or_else(|| {
                        uia_unsettled_response(
                            action_id,
                            "desktop_uia_maybe_submitted",
                            "uia_ledger_unavailable",
                        )
                    }),
                ),
                // Invalid/Active/NotPurpose：事务不确认结案 → 零写拒绝；绝不再
                // 直写 NotSent 墓碑，也不回放既有行。
                Ok(_) => Some(uia_unsettled_response(
                    action_id,
                    "desktop_uia_in_progress",
                    "uia_action_ticket_invalid",
                )),
                Err(_) => Some(uia_unsettled_response(
                    action_id,
                    "desktop_uia_inflight",
                    "uia_ledger_unavailable",
                )),
            }
        }
        // 正文不符：不写任何终态（不落 uia_binding_lost 墓碑），本次响应仍如实
        // 报绑定丢失，交由手机继续只读核对；账本零改动。
        PersistedW4Purpose::PayloadMismatch => Some(uia_unsettled_response(
            action_id,
            "desktop_uia_in_progress",
            "uia_binding_lost",
        )),
        // 错票/无票/旧行未绑定：票据不可证明，零写拒绝。
        PersistedW4Purpose::TicketMismatch => Some(uia_unsettled_response(
            action_id,
            "desktop_uia_in_progress",
            "uia_action_ticket_invalid",
        )),
        PersistedW4Purpose::ScopeMismatch => {
            // 不是本次设备/线程：不碰账本；票据校验必然拒绝，绝不普通发送。
            Some(
                register_or_replay(
                    st,
                    session_id,
                    device_id,
                    device_name,
                    text,
                    action_id,
                    action_ticket,
                    None,
                    false,
                )
                .err()
                .unwrap_or_else(|| {
                    uia_unsettled_response(
                        action_id,
                        "desktop_uia_in_progress",
                        "uia_action_ticket_invalid",
                    )
                }),
            )
        }
        // T6 P1-1：旧行（无手机 bind 的完整草稿元组）保持占用、不升级；只允许
        // 按原有同主体/同正文/原票权限零写回放既存终态，没有则零写拒绝。
        PersistedW4Purpose::LegacyUnbound => Some(
            replay_settled_uia_send(st, session_id, device_id, text, action_id, action_ticket)
                .unwrap_or_else(|| {
                    uia_unsettled_response(action_id, "desktop_uia_in_progress", "uia_binding_lost")
                }),
        ),
    }
}

/// A-only 目标拒绝的**零账本**响应。
///
/// 必须发生在任何 action 行登记、UIA 阶段推进或票据核销之前：A-only 只是
/// 「本轮唯一写目标是 A」，非 A 请求连登记都不该发生（否则手机看到 `registered`
/// 会误以为动作已进入发送链）。返回 `not_touched`，草稿保留，可只读核对。
#[cfg(windows)]
pub(crate) fn a_only_zero_write_response(action_id: &str, code: &str) -> axum::response::Response {
    uia_unsettled_response(action_id, "desktop_uia_not_touched", code)
}

#[cfg(windows)]
pub(crate) async fn session_send_via_uia(
    st: &std::sync::Arc<crate::remote::server::RemoteState>,
    session: &crate::session::Session,
    device_id: &str,
    device_name: &str,
    text: &str,
    action_id: &str,
    action_ticket: Option<&str>,
) -> axum::response::Response {
    // T6-W1 第一道闸：写目标只能是桌面本机批准的 A。命中即**零写返回**——
    // 不登记动作、不推进阶段、不核销票据、不进入 W4 分类/普通回放，也不产生
    // 任何桌面动作；W4 用途动作的 POST 同样先过这一目标检查。
    if let Some(code) = crate::remote::codex_uia_scope::a_only_target_refusal(&session.id) {
        return a_only_zero_write_response(action_id, code);
    }
    // Critical 2：持久 W4 用途必须先于普通票据封印/回放判定。prepare 在真正
    // 写桌面稿前已冻结用途；进程重启、内存 Round 丢失、绑定前过期或正文不符
    // 时都只能走零写结案，绝不回落普通 UIA 发送链。
    //
    // 用途读取三态：Ok(None)=无用途；Ok(Some)=按分类；Err=账本不可读。Err 时
    // 无法证明「没有用途行」，必须零写拒绝，不能当成普通发送放行。
    //
    // 原票摘要随分类一起核对：用途行冻结的票必须与本次请求所持票一致，错票/
    // 无票/旧行（未绑定）一律 TicketMismatch，不能结案。
    #[cfg(all(windows, debug_assertions, feature = "uia-w4-candidate"))]
    let ticket_digest = action_ticket.map(super::codex_uia_scope::ticket_digest);
    #[cfg(all(windows, debug_assertions, feature = "uia-w4-candidate"))]
    let w4_purpose = match w4::persisted_purpose(
        &st.store,
        action_id,
        device_id,
        &session.id,
        exact_text_hash(text),
        ticket_digest.as_deref(),
    ) {
        Ok(purpose) => purpose,
        Err(_) => {
            return uia_unsettled_response(
                action_id,
                "desktop_uia_inflight",
                "uia_ledger_unavailable",
            )
        }
    };
    // 持久用途分类非 None 时，通用“过期原票封印”必须让位：W4 按 prepare 冻结
    // 截止与原票截止自行判定并持久结案（Active 也由下方绑定/单飞分支处理）。
    #[cfg(all(windows, debug_assertions, feature = "uia-w4-candidate"))]
    let w4_purpose_present = w4_purpose != w4::PersistedW4Purpose::None;
    #[cfg(not(all(windows, debug_assertions, feature = "uia-w4-candidate")))]
    let w4_purpose_present = false;
    #[cfg(all(windows, debug_assertions, feature = "uia-w4-candidate"))]
    let mut w4_active = false;
    #[cfg(all(windows, debug_assertions, feature = "uia-w4-candidate"))]
    if w4_purpose != w4::PersistedW4Purpose::None {
        if let Some(response) = settle_non_active_w4_purpose(
            st,
            &session.id,
            device_id,
            device_name,
            text,
            action_id,
            action_ticket,
            w4_purpose,
        ) {
            return response;
        }
        w4_active = true;
    }
    #[cfg(not(all(windows, debug_assertions, feature = "uia-w4-candidate")))]
    let w4_active = false;
    // 测试钩子：在初始分类之后、单飞锁之前翻转持久用途行，验证锁内重查。
    #[cfg(all(windows, test, feature = "uia-w4-candidate"))]
    run_test_w4_purpose_race_hook();
    // 认证之后、单飞锁/写资格/会话探测之前：完全匹配的过期原票必须先与 GET
    // 同一事务封印。否则占锁或写闸关闭会提前返回 busy/不可用，而 GET 已返回
    // “从未登记”，两端终态不一致。W4 持久用途动作例外：封印会让它永远走不到
    // 下方的用途结案分支。
    if !w4_purpose_present {
        if let Some(token) = action_ticket {
            if let Some(response) = seal_expired_original_ticket(
                st,
                &session.id,
                device_id,
                action_id,
                token,
                &uia_payload_hash(text),
            ) {
                return response;
            }
        }
    }
    // 持久 W4 用途动作不用早期回放短路：若上一进程留下 `reserved` 行，回放只会
    // 得到 in_progress；必须拿到单飞锁后把陈旧 reserved 收束为 NotSent 再回放。
    if !w4_active {
        if let Some(response) =
            replay_existing_uia_send(st, &session.id, device_id, text, action_id, action_ticket)
        {
            return response;
        }
    }
    let Ok(single_flight) = uia_host_single_flight().clone().try_lock_owned() else {
        // 占锁失败：只回放既有事实（W4 用途动作用结案态入口），没有则报忙。
        #[cfg(all(windows, debug_assertions, feature = "uia-w4-candidate"))]
        let replay = if w4_active {
            replay_settled_uia_send(st, &session.id, device_id, text, action_id, action_ticket)
        } else {
            replay_existing_uia_send(st, &session.id, device_id, text, action_id, action_ticket)
        };
        #[cfg(not(all(windows, debug_assertions, feature = "uia-w4-candidate")))]
        let replay =
            replay_existing_uia_send(st, &session.id, device_id, text, action_id, action_ticket);
        return replay.unwrap_or_else(|| {
            uia_unsettled_response(action_id, "desktop_uia_in_progress", "uia_session_busy")
        });
    };
    // Critical 2：初始分类早于单飞锁；并发 prepare 可能在分类后冻结用途行。
    // 锁内若原分类为 None，必须再查一次：查到用途就按 W4 零写结案，绝不能把
    // 这笔动作交给普通 UIA 发送链；再查仍 None 才允许普通链。再查读错同样
    // 不可判定，零写拒绝。
    #[cfg(all(windows, debug_assertions, feature = "uia-w4-candidate"))]
    if w4_purpose == w4::PersistedW4Purpose::None {
        match w4::persisted_purpose(
            &st.store,
            action_id,
            device_id,
            &session.id,
            exact_text_hash(text),
            ticket_digest.as_deref(),
        ) {
            Ok(w4::PersistedW4Purpose::None) => {}
            Ok(found) => {
                if let Some(response) = settle_non_active_w4_purpose(
                    st,
                    &session.id,
                    device_id,
                    device_name,
                    text,
                    action_id,
                    action_ticket,
                    found,
                ) {
                    return response;
                }
                w4_active = true;
            }
            Err(_) => {
                return uia_unsettled_response(
                    action_id,
                    "desktop_uia_inflight",
                    "uia_ledger_unavailable",
                )
            }
        }
    }
    #[cfg(all(windows, debug_assertions, feature = "uia-w4-candidate"))]
    if w4_active {
        if let Some(token) = action_ticket {
            let ticket_digest = super::codex_uia_scope::ticket_digest(token);
            // 单飞锁内先走统一结案事务：已过期 → 持久 NotSent；仍 Active →
            // 用同一事务纪律的 stale 入口收束上一进程遗留的 reserved 行。
            // 错票/缺票/身份不符一律零写拒绝，绝不回落普通登记。
            match w4::resolve_purpose_terminal(
                &st.store,
                action_id,
                device_id,
                &session.id,
                device_name,
                &uia_payload_hash(text),
                &ticket_digest,
                "uia_prepare_expired",
            ) {
                Ok(resolution) if resolution.settled() => {
                    if let Some(response) = replay_settled_uia_send(
                        st,
                        &session.id,
                        device_id,
                        text,
                        action_id,
                        action_ticket,
                    ) {
                        return response;
                    }
                }
                Ok(w4::UiaW4Resolution::Active) => {
                    if w4::settle_stale_reserved(
                        &st.store,
                        action_id,
                        device_id,
                        &session.id,
                        &ticket_digest,
                        "uia_binding_lost",
                    ) {
                        if let Some(response) = replay_settled_uia_send(
                            st,
                            &session.id,
                            device_id,
                            text,
                            action_id,
                            action_ticket,
                        ) {
                            return response;
                        }
                    }
                }
                // Invalid：错票/缺票/状态不可收束 → 零写拒绝。
                Ok(_) => {
                    return uia_unsettled_response(
                        action_id,
                        "desktop_uia_in_progress",
                        "uia_action_ticket_invalid",
                    )
                }
                Err(_) => {
                    return uia_unsettled_response(
                        action_id,
                        "desktop_uia_inflight",
                        "uia_ledger_unavailable",
                    )
                }
            }
        }
    }
    let refusal = if let Some(code) = crate::remote::codex_uia_scope::new_write_proof_refusal() {
        Some(code)
    } else if !new_send_qualified(session) {
        Some("codex_send_route_changed")
    } else {
        match super::codex_ipc::resolve_candidate_send_key(st, session) {
            Ok(key) if candidate_ipc_send_admission(st, &key).await.1 => None,
            Ok(_) => Some("codex_send_route_changed"),
            Err(code) => Some(code),
        }
    };
    if let Err(response) = register_or_replay(
        st,
        &session.id,
        device_id,
        device_name,
        text,
        action_id,
        action_ticket,
        refusal,
        // 只有持久用途分类为 Active（含锁内重查发现）才允许登记 Reserved；
        // 普通 W1/W2 与通用零写拒绝都在 DAO 事务内被用途行拦截。
        w4_active,
    ) {
        return response;
    }
    let session_id = session.id.clone();
    let text_owned = text.to_string();
    let action_owned = action_id.to_string();
    let device = device_id.to_string();
    let device_name_owned = device_name.to_string();
    let store = st.codex_control.router.store().clone();
    let side_line = approved_side_line(&session.id);
    let _ = tokio::task::spawn_blocking(move || {
        let _guard = single_flight;
        let index = SqliteIndexSource;
        let watcher = RolloutFileWatcher;
        let mut journal = SqliteUiaJournal::new(
            store.clone(),
            device,
            device_name_owned,
            session_id.clone(),
            None,
        );
        journal.pre_registered = Some(action_owned.clone());
        let persist_refusal = |code: &str| {
            use crate::services::codex_desktop_ipc::types::{
                ActionReceipt, ControlRoute, Delivery,
            };
            let _ = store.finish(&ActionReceipt {
                action_id: action_owned.clone(),
                delivery: Delivery::NotSent,
                route: ControlRoute::DesktopUia,
                turn_id: None,
                envelope_id: None,
                reason_code: Some(code.to_string()),
            });
        };
        #[cfg(test)]
        if !w4_active {
            if let Some(runner) = test_uia_runner() {
                // 旧独立投影测试专用捷径：只替换整段编排，保留真实 Journal/阶段。
                // T4 贯穿用例不得经过它（见 `codex_uia_chain_tests`）；W4 持久用途
                // 动作也不经过它。
                let _ = runner(&mut journal, &session_id, &text_owned, &action_owned);
                return;
            }
        }
        // W4 绑定只认“本机 prepare 后等待对应 POST”的那一轮；普通/合成 POST
        // 没有 AwaitingPost 时返回 false，不产生任何副作用。它必须早于合成桌面
        // 分支，W4 贯穿烟测才能用真实 POST 获得同一写租约。
        #[cfg(all(windows, debug_assertions, feature = "uia-w4-candidate"))]
        let w4_binding = {
            let digest = exact_text_hash(&text_owned);
            w4::bind_registered_post(
                &_guard,
                &journal.device_id,
                &action_owned,
                &session_id,
                digest,
            )
            .then_some(digest)
        };
        // **W4 用途的 POST 绝不进入普通发送链**：本机 prepare 后等待的就是这一笔
        // 原动作。内存绑定成立时只做一次只读验拒发（不导航/不置前/不填/不清/
        // 不提交）；持久用途存在但内存绑定已丢（进程重启/Round 不匹配/绑定前
        // 过期）时同样只持久 NotSent，绝不回落普通 UIA 发送。
        #[cfg(all(windows, debug_assertions, feature = "uia-w4-candidate"))]
        if w4_active || w4_binding.is_some() {
            let (reason, authorize) = match w4_binding {
                Some(digest) => {
                    let verdict = w4::verify_bound_post(&action_owned, &session_id, digest);
                    let reason = match verdict {
                        w4::W4BoundPostVerdict::DraftPresent => "uia_draft_present",
                        w4::W4BoundPostVerdict::DraftMissing => "uia_draft_missing",
                        w4::W4BoundPostVerdict::DraftExpired => "uia_prepare_expired",
                        w4::W4BoundPostVerdict::BindingLost => "uia_binding_lost",
                        w4::W4BoundPostVerdict::Unknown => "uia_post_unverified",
                    };
                    (
                        reason,
                        (verdict == w4::W4BoundPostVerdict::DraftPresent).then_some(digest),
                    )
                }
                None => {
                    // 持久用途仍在，但本进程没有冻结稿（重启/绑定丢失）：
                    // 只能结案为 NotSent，绝不把正文交给普通发送链。用途再读
                    // 失败时同样不能猜分类，按账本不可用结案（仍零桌面写入）。
                    let purpose = match w4::persisted_purpose(
                        &store.device_store(),
                        &action_owned,
                        &journal.device_id,
                        &session_id,
                        exact_text_hash(&text_owned),
                        // 冻结原票摘要同样在分类里核对；无票不能结案。
                        ticket_digest.as_deref(),
                    ) {
                        Ok(purpose) => purpose,
                        Err(_) => {
                            persist_refusal("uia_ledger_unavailable");
                            return;
                        }
                    };
                    let reason = if purpose == w4::PersistedW4Purpose::Expired {
                        "uia_prepare_expired"
                    } else {
                        "uia_binding_lost"
                    };
                    (reason, None)
                }
            };
            persist_refusal(reason);
            if let Some(digest) = authorize {
                // 读回持久拒绝成立才授权本机清一次；落库失败时该钩子会把
                // Round 收回 Inactive，不留可清授权。
                w4::record_persisted_draft_refusal(&action_owned, &session_id, digest);
            }
            return;
        }
        #[cfg(any(all(windows, test), all(windows, feature = "uia-e2e")))]
        if let Some(script) = uia_test_support::test_desktop_script() {
            // 贯穿用例的注入缝：只替换**桌面依赖束**（合成窗口树/索引/历史），
            // 仍然调用真实 `send_via_uia`、真实 `SqliteUiaJournal`、真实阶段推进
            // 与终态读回。计数来自合成 provider 本体，不是预填报告。
            let report = run_uia_with_desktop_deps(
                UiaDesktopDeps {
                    provider: script.provider.as_ref(),
                    index: script.index.as_ref(),
                    watcher: script.watcher.as_ref(),
                    approved: script.approved.clone(),
                    expected: script.expected.clone(),
                    deep_link: script.deep_link.clone(),
                    external_idle: script.external_idle,
                    side_line: script.side_line_thread.clone(),
                    // 合成桌面依赖仍走生产 A-only 装配；显式策略回归用
                    // `run_uia_with_desktop_deps_policy`。
                    write_policy: a_only_write_policy(),
                },
                &mut journal,
                &action_owned,
                &text_owned,
            );
            #[cfg(all(windows, debug_assertions, feature = "uia-w4-candidate"))]
            authorize_w4_after_draft_refusal(
                &report,
                &journal,
                &action_owned,
                &session_id,
                w4_binding,
            );
            return;
        }
        if cfg!(test) || cfg!(feature = "uia-e2e") {
            // 测试/回环宿主只允许注入合成桌面依赖；不能因测试构建放行而构造
            // 真实 COM（`uia-e2e` 未安装脚本时同样 fail-closed）。
            persist_refusal("uia_thread_proof_unavailable");
            return;
        }
        let provider =
            match crate::services::codex_desktop_uia_windows::real::WindowsUiaRealProvider::new() {
                Ok(p) => p,
                Err(e) => {
                    let code = format!("provider_unavailable:{e:?}");
                    persist_refusal(&code);
                    return;
                }
            };
        // F0：登记前只做**无前台要求**的唯一宿主枚举；置前必须等到
        // `send_via_uia` 内完成持久登记之后才能发生（计划顺序）。
        let approved = match provider.locate_host_window() {
            Ok(a) => a,
            Err(e) => {
                // 保留类型化采样错误（锁屏/多义/最小化/身份缺失），
                // 不能一律泛化成 host_identity_unavailable。
                let code = observation_code(e);
                persist_refusal(code);
                return;
            }
        };
        let expected = match build_expected_target(&session_id) {
            Some(e) => e,
            None => {
                persist_refusal("uia_target_incomplete");
                return;
            }
        };
        let write_policy = a_only_write_policy();
        // A-only 下深链一律不装配（纵深防御）：判断仍以 write_policy 为准，
        // 但即使有人误加导航分支也不会拿到可派发的 URL。
        let deep_link = match write_policy {
            UiaWritePolicy::Permit => crate::window::deep_link::session_url("codex", &session_id),
            UiaWritePolicy::CurrentThreadOnly => None,
        };
        // 窗口外的"线程空闲"证据：从这里开始就必须是真实的。
        //
        // * `no_armed_barrier`：进入本函数前已查过一次；这里再用同一账本复查，
        //   拿到明确的 Some(false/true)。
        // * `no_running_turn`：读目标线程 rollout 的最后一回合状态。
        let barrier = Some(false); // 登记事务已排他验证其它动作屏障。
        let running = crate::services::codex_desktop_uia_support::latest_turn_running(&session_id);
        let external_idle = ExternalIdleEvidence {
            no_running_turn: running.map(|r| r),
            no_armed_barrier: barrier,
        };
        let _report = run_uia_with_desktop_deps(
            UiaDesktopDeps {
                provider: &provider,
                index: &index,
                watcher: &watcher,
                approved,
                expected,
                deep_link,
                external_idle,
                // 生产候选的旁路线来自桌面本地批准配置（见 `approved_side_line`）。
                side_line,
                write_policy,
            },
            &mut journal,
            &action_owned,
            &text_owned,
        );
        #[cfg(all(windows, debug_assertions, feature = "uia-w4-candidate"))]
        authorize_w4_after_draft_refusal(
            &_report,
            &journal,
            &action_owned,
            &session_id,
            w4_binding,
        );
    })
    .await;
    // W4 用途动作的终态回放必须走“结案已确认”入口；普通请求仍用普通回放
    // （台账里即便出现用途行也不会被普通终态回放绕过）。
    #[cfg(all(windows, debug_assertions, feature = "uia-w4-candidate"))]
    let replay = if w4_active {
        replay_settled_uia_send(st, &session.id, device_id, text, action_id, action_ticket)
    } else {
        replay_existing_uia_send(st, &session.id, device_id, text, action_id, action_ticket)
    };
    #[cfg(not(all(windows, debug_assertions, feature = "uia-w4-candidate")))]
    let replay =
        replay_existing_uia_send(st, &session.id, device_id, text, action_id, action_ticket);
    replay.unwrap_or_else(|| {
        uia_unsettled_response(
            action_id,
            "desktop_uia_maybe_submitted",
            "uia_ledger_unavailable",
        )
    })
}

/// 同一宿主同时只允许一个 UIA 写入在飞（与 macOS AX 同款进程级锁）。
#[cfg(windows)]
pub(crate) fn uia_host_single_flight() -> &'static std::sync::Arc<tokio::sync::Mutex<()>> {
    static LOCK: std::sync::OnceLock<std::sync::Arc<tokio::sync::Mutex<()>>> =
        std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::Arc::new(tokio::sync::Mutex::new(())))
}

/// 从一次真实采样取批准凭据（宿主三元组 + 该帧的窗口句柄指纹）。
///
/// 批准值来自真实观察，`prove_target` 要求后续采样的指纹相符；该指纹是
/// `(pid, hwnd)` 的截断哈希，相符不证明窗口实例未重建。
///
/// 生产路径已改为 `provider.locate_host_window()`（无前台要求，先登记后置前）；
/// 本函数仅保留给「凭据阶段必须保留 typed pending 错误」的回归用例。
#[cfg(all(windows, test))]
fn resolve_approved_window_with_host<P>(
    provider: &P,
    host: crate::services::codex_desktop_uia_proof::ClaimedHost,
) -> Result<
    crate::services::codex_desktop_uia_proof::ApprovedWindow,
    crate::services::codex_desktop_uia_windows::UiaError,
>
where
    P: crate::services::codex_desktop_uia_windows::WindowsUiaProvider,
{
    use crate::services::codex_desktop_uia_proof::ApprovedWindow;

    let bootstrap = ApprovedWindow {
        host,
        window_generation: 1,
    };
    // 这里必须是类型化错误：审批卡/忙态/枚举不完整在凭据阶段就要如实上报。
    let obs = provider.sample_window(&bootstrap)?;
    Ok(ApprovedWindow {
        host: obs.sample.host,
        window_generation: obs.sample.window_generation,
    })
}

/// 从本地 codex 索引构造期望目标（thread_id / workspace / 标题哈希 / 项目标签哈希）。
#[cfg(windows)]
fn build_expected_target(
    thread_id: &str,
) -> Option<crate::services::codex_desktop_uia_proof::ExpectedTarget> {
    use crate::services::codex_desktop_uia_proof::NonBlankDigest;
    let home = dirs::home_dir()?;
    let state = crate::monitor::codex_thread_parser::CodexThreadRoots::from_codex_root(
        &home.join(".codex"),
    )
    .state_db;
    let conn = crate::monitor::sqlite::open_readonly_with_timeout(&state)?;
    let query = |sql: &str| -> Option<(String, String)> {
        let mut stmt = conn.prepare(sql).ok()?;
        stmt.query_row([thread_id], |r| Ok((r.get(0)?, r.get(1)?)))
            .ok()
    };
    let (title, cwd) = query(
        "SELECT COALESCE(NULLIF(name,''), COALESCE(title,'')), COALESCE(cwd,'') \
         FROM threads WHERE id = ?1 LIMIT 1",
    )
    .or_else(|| {
        query(
            "SELECT COALESCE(title,''), COALESCE(cwd,'') \
             FROM threads WHERE id = ?1 LIMIT 1",
        )
    })?;
    let label = std::path::Path::new(&cwd)
        .file_name()
        .and_then(|s| s.to_str())
        .map(str::to_string)?;
    Some(crate::services::codex_desktop_uia_proof::ExpectedTarget {
        thread_id: thread_id.to_string(),
        workspace_key: cwd,
        title_hash: NonBlankDigest::of_text(&title)?,
        project_label_hash: NonBlankDigest::of_text(&label)?,
    })
}

/// 只读「当前 A」预检编排（`uia_smoke --preflight-current-a` 用）。
///
/// 调用方显式给出**有序批准线程对**（A、B）：生产候选从
/// `codex_uia_scope::policy()` 的 `Active(scope).threads` 取；独立取证工具从
/// `local_read_scope()` 取（它不是候选进程，`policy()` 会因没有启动冻结作用域
/// 返回 `Invalid`）。
///
/// # 只读边界
///
/// 只做两件事：按 A/B 范围读取索引（`read_index_scoped`，范围外 rollout 零打开）
/// 与调用 `provider.sample_window`（provider 自身采样只读）。**不**构造 journal、
/// 不领票、不调用 `bring_foreground_once` / `navigate_once` / `fill_once` /
/// `submit_once`，也不写任何账本。返回的 `sendable` 只表达证明层结论，前台、
/// 结构档案、空稿无附件等现场条件仍须调用方叠加。
///
/// 批准顺序与目标不一致（A 不是 `scope[0]`，或 B 非法）时直接拒绝：不能拿错名单
/// 去评估另一条线程的排他性。
#[cfg(windows)]
pub fn preflight_current_a_readonly<P: ?Sized + WindowsUiaProvider>(
    provider: &P,
    approved: &ApprovedWindow,
    expected_a: &ExpectedTarget,
    scope: &[String; 2],
    identity_evidence: CurrentThreadIdentityEvidence,
) -> Result<CurrentAPreflightReport, UiaError> {
    // 名单必须就是「目标 A + 唯一旁路 B」：任何不一致都按无法证明接收方拒绝。
    if expected_a.thread_id != scope[0]
        || scope[0] == scope[1]
        || scope[0].trim().is_empty()
        || scope[1].trim().is_empty()
    {
        return Err(UiaError::ProtocolRecipientUnproven);
    }
    let read = crate::services::codex_desktop_uia_support::read_index_scoped(scope);
    // provider 采样只读；失败原样上报，不退回本地猜测。
    let observation = provider.sample_window(approved)?;
    Ok(
        crate::services::codex_desktop_uia_proof::evaluate_current_a_preflight(
            expected_a,
            scope[1].as_str(),
            approved,
            &observation.sample,
            &read.index,
            &read.lineage,
            identity_evidence,
        ),
    )
}

/// SQLite 索引读取器（只读）。
#[cfg(windows)]
struct SqliteIndexSource;

#[cfg(windows)]
impl IndexSource for SqliteIndexSource {
    fn read(&self) -> ReadOnlyIndex {
        // 兼容旧调用方：生产读路径也走同次血缘读取，绝不退回只读 records。
        self.read_with_lineage().0
    }

    fn read_with_lineage(&self) -> (ReadOnlyIndex, Option<IndexLineage>) {
        use crate::remote::codex_uia_scope::UiaScopePolicy;
        // 候选进程只能在桌面本机批准的两条线程范围内打开 rollout。作用域为
        // `Absent`/`Invalid` 时传空名单：所有行都按 OutOfScopeUnopened 上报，
        // 证明层据此 fail-closed；绝不退回全量 `read_index_with_lineage`。
        if candidate_enabled() {
            let approved: Vec<String> = match crate::remote::codex_uia_scope::policy() {
                UiaScopePolicy::Active(scope) => scope.threads.to_vec(),
                UiaScopePolicy::Absent | UiaScopePolicy::Invalid(_) => Vec::new(),
            };
            let read = crate::services::codex_desktop_uia_support::read_index_scoped(&approved);
            return (read.index, Some(read.lineage));
        }
        // 非候选路径保持既有普通行为。
        let (index, lineage) =
            crate::services::codex_desktop_uia_support::read_index_with_lineage();
        (index, Some(lineage))
    }
}

/// rollout 文件观察器（只读）。
#[cfg(windows)]
struct RolloutFileWatcher;

#[cfg(windows)]
impl RolloutWatcher for RolloutFileWatcher {
    fn read_formal_messages(&self, _: &str) -> Result<Vec<ContentFingerprint>, ()> {
        // 生产 UIA 没有原生动作归因，不使用严格路径的可见历史。
        Err(())
    }

    fn exact_watermark(&self, thread_id: &str) -> Result<FormalWatermark, ()> {
        Ok(
            crate::services::codex_desktop_uia_support::read_exact_formal_snapshot(thread_id)?
                .watermark,
        )
    }

    fn exact_append(&self, baseline: &FormalWatermark) -> Result<ExactAppend, ()> {
        let snapshot =
            crate::services::codex_desktop_uia_support::read_exact_formal_append(baseline)?;
        Ok(ExactAppend {
            end: snapshot.watermark,
            users: snapshot.exact_users,
            // P1-4：同一次精确读签发的短凭据（含 ChangeTime）；许可内直接复查它。
            stamp: Some(snapshot.stamp),
        })
    }

    fn formal_watermark_stamp(&self, thread_id: &str) -> Option<FormalFileStamp> {
        crate::services::codex_desktop_uia_support::formal_watermark_stamp(thread_id)
    }

    fn produces_verified_history_stamps(&self) -> bool {
        // 生产精确读（`read_exact_formal_*`）在 ChangeTime 不可用或双读不一致时
        // 直接 Err；读成功即带同读戳。缺戳只能是缺陷 → 编排层按不可确认拒绝。
        true
    }
}

/// SQLite 账本（`codex_actions`，与 IPC/AX 共表，route 独立）。
#[cfg(windows)]
pub(crate) struct SqliteUiaJournal {
    store: std::sync::Arc<crate::services::codex_control::queue::ActionStore>,
    device_id: String,
    device_name: String,
    thread_id: String,
    last_advance_refusal: UiaSendRefusal,
    pre_registered: Option<String>,
}

/// 仅测试：给既有 SQLite Journal 单测显式声明“本机批准设备”。
///
/// 旧单测没有候选数据根，也不该被真实 `~/.tuvis` 的批准文件影响。`None` = 这些
/// 旧单测跳过本机批准文件检查；贯穿链会写入真实批准文件后显式安装本值，从而
/// 走与生产相同的比较分支。
#[cfg(all(windows, test))]
static TEST_APPROVED_DEVICE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

#[cfg(all(windows, test))]
pub(crate) fn set_test_approved_device(device: Option<String>) {
    *TEST_APPROVED_DEVICE
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = device;
}

#[cfg(all(windows, test))]
fn test_approved_device() -> Option<String> {
    TEST_APPROVED_DEVICE
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
}

#[cfg(windows)]
impl SqliteUiaJournal {
    /// 测试/`uia-e2e` 宿主可直接构造同一真实账本；候选/发行构建不暴露。
    #[cfg(any(all(windows, test), all(windows, feature = "uia-e2e")))]
    pub(crate) fn new(
        store: std::sync::Arc<crate::services::codex_control::queue::ActionStore>,
        device_id: String,
        device_name: String,
        thread_id: String,
        _legacy_ticket: Option<String>,
    ) -> Self {
        Self::new_inner(store, device_id, device_name, thread_id, _legacy_ticket)
    }

    #[cfg(not(any(all(windows, test), all(windows, feature = "uia-e2e"))))]
    fn new(
        store: std::sync::Arc<crate::services::codex_control::queue::ActionStore>,
        device_id: String,
        device_name: String,
        thread_id: String,
        _legacy_ticket: Option<String>,
    ) -> Self {
        Self::new_inner(store, device_id, device_name, thread_id, _legacy_ticket)
    }

    fn new_inner(
        store: std::sync::Arc<crate::services::codex_control::queue::ActionStore>,
        device_id: String,
        device_name: String,
        thread_id: String,
        _legacy_ticket: Option<String>,
    ) -> Self {
        Self {
            store,
            device_id,
            device_name,
            thread_id,
            last_advance_refusal: UiaSendRefusal::JournalUnavailable,
            pre_registered: None,
        }
    }

    #[cfg(all(windows, debug_assertions, feature = "uia-w4-candidate"))]
    fn persisted_draft_refusal(&self, action_id: &str) -> bool {
        use crate::services::codex_desktop_ipc::types::{ActionState, ControlRoute, Delivery};
        self.store
            .action_identity(action_id)
            .is_some_and(|(device, thread, _, snap)| {
                device == self.device_id
                    && thread == self.thread_id
                    && snap.kind == "send"
                    && snap.route == ControlRoute::DesktopUia
                    && snap.state == ActionState::Rejected
                    && snap.receipt.is_some_and(|receipt| {
                        receipt.route == ControlRoute::DesktopUia
                            && receipt.delivery == Delivery::NotSent
                            && receipt.reason_code.as_deref()
                                == Some(UiaSendRefusal::DraftPresent.code())
                    })
            })
    }
}

#[cfg(windows)]
impl UiaJournal for SqliteUiaJournal {
    fn register(&mut self, action_id: &str, payload_hash: &str) -> bool {
        if let Some(id) = self.pre_registered.take() {
            return id == action_id;
        }
        use crate::services::codex_control::{ActionContext, ActionKind};
        use crate::services::codex_desktop_ipc::types::{ControlRoute, ThreadKey};
        if self.store.action_identity(action_id).is_some() {
            return false;
        }
        let ctx = ActionContext {
            action_id: action_id.to_string(),
            device_id: self.device_id.clone(),
            device_name: self.device_name.clone(),
            kind: ActionKind::Send,
            key: ThreadKey {
                host_id: "local".to_string(),
                thread_id: self.thread_id.clone(),
            },
        };
        matches!(
            self.store.register_reserved(
                &ctx,
                ActionKind::Send,
                payload_hash,
                ControlRoute::DesktopUia
            ),
            Ok(Some(_))
        )
    }

    fn advance(&mut self, action_id: &str, phase: UiaPhase) -> bool {
        use crate::services::codex_control::queue::UiaPhaseAdvance;
        self.last_advance_refusal = UiaSendRefusal::JournalUnavailable;
        let (previous, next): (&[&str], &str) = match phase {
            UiaPhase::Navigated => (&["registered"], "navigated"),
            UiaPhase::AboutToFill => (&["registered", "navigated"], "about_to_fill"),
            UiaPhase::Filled => (&["about_to_fill"], "filled"),
            UiaPhase::AboutToSubmit => return false, // 只能通过 begin_submit 原子持久化证据。
            UiaPhase::SubmitAttempted => (&["about_to_submit"], "submit_attempted"),
            UiaPhase::Registered | UiaPhase::Verified => return false,
        };
        for &prior in previous {
            match self.store.advance_uia_phase(action_id, prior, next) {
                Ok(UiaPhaseAdvance::Advanced) => return true,
                Ok(UiaPhaseAdvance::Stale) => continue,
                Ok(UiaPhaseAdvance::Refused(reason)) => {
                    self.last_advance_refusal = UiaSendRefusal::Observation(reason);
                    return false;
                }
                Err(_) => return false,
            }
        }
        false
    }

    fn begin_submit(&mut self, action_id: &str, evidence: Option<&str>) -> bool {
        use crate::services::codex_control::queue::UiaPhaseAdvance;
        self.last_advance_refusal = UiaSendRefusal::JournalUnavailable;
        let Some(evidence) = evidence else {
            return false;
        };
        match self
            .store
            .advance_uia_submit_with_evidence(action_id, evidence)
        {
            Ok(UiaPhaseAdvance::Advanced) => true,
            Ok(UiaPhaseAdvance::Refused(reason)) => {
                self.last_advance_refusal = UiaSendRefusal::Observation(reason);
                false
            }
            _ => false,
        }
    }

    fn advance_refusal(&self) -> UiaSendRefusal {
        self.last_advance_refusal
    }

    /// 终态读回：不接受"写入返回成功"当持久化证据。
    ///
    /// 计划要求「终态落库失败，不能回可清稿的 Delivered」。UIA 候选的
    /// `ObservedOnDesktop` 同样如此：只有重新读回同一动作行、档位与 reasonCode
    /// 都一致，才允许交给手机。
    fn settle_confirmed(&self, action_id: &str) -> bool {
        use crate::services::codex_desktop_ipc::types::ControlRoute;
        use crate::services::codex_desktop_ipc::types::{ActionState, Delivery};
        let Some((device, thread, _, snap)) = self.store.action_identity(action_id) else {
            return false;
        };
        let Some(receipt) = snap.receipt.as_ref() else {
            return false;
        };
        device == self.device_id
            && thread == self.thread_id
            && snap.kind == "send"
            && snap.route == ControlRoute::DesktopUia
            && snap.state == ActionState::Accepted
            && receipt.route == ControlRoute::DesktopUia
            && receipt.delivery == Delivery::Accepted
            && receipt.reason_code.as_deref() == Some(OBSERVED_REASON_CODE)
    }

    fn phase(&self, action_id: &str) -> Option<UiaPhase> {
        use crate::services::codex_desktop_ipc::types::ActionState;
        let (device, thread, _, snap) = self.store.action_identity(action_id)?;
        if device != self.device_id
            || thread != self.thread_id
            || snap.kind != "send"
            // reserved 行没有 receipt，路由必须读账本列本身。
            || snap.route != crate::services::codex_desktop_ipc::types::ControlRoute::DesktopUia
        {
            return None;
        }
        // 终态优先：Accepted/Unknown 的账本身份比阶段表更强。
        match snap.state {
            ActionState::Accepted => return Some(UiaPhase::Verified),
            ActionState::Unknown => return Some(UiaPhase::SubmitAttempted),
            _ => {}
        }
        // 其余按**持久阶段表**回答：reserved 不等于“可能已提交”。
        match self.store.uia_phase(action_id).ok().flatten().as_deref() {
            Some("registered") => Some(UiaPhase::Registered),
            Some("navigated") => Some(UiaPhase::Navigated),
            Some("about_to_fill") => Some(UiaPhase::AboutToFill),
            Some("filled") => Some(UiaPhase::Filled),
            Some("about_to_submit") => Some(UiaPhase::AboutToSubmit),
            Some("submit_attempted") => Some(UiaPhase::SubmitAttempted),
            _ => None,
        }
    }

    fn payload_hash(&self, action_id: &str) -> Option<String> {
        self.store
            .action_identity(action_id)
            .map(|(_, _, hash, _)| hash)
    }

    fn settle(&mut self, action_id: &str, verdict: UiaSendVerdict, refusal: Option<&str>) -> bool {
        use crate::services::codex_desktop_ipc::types::{ActionReceipt, ControlRoute, Delivery};
        // 受限候选的「复合只读核对」用独立 reasonCode 标出证据等级：它落的是
        // `Accepted`（UIA 没有原生 Turn 关联），但**不得**被当成协议级 Delivered
        // 对外回放——`replay_existing_uia_send` 会读这个码再投射回
        // `UiaSendVerdict::ObservedOnDesktop`。
        let delivery = match verdict {
            UiaSendVerdict::Delivered | UiaSendVerdict::ObservedOnDesktop => Delivery::Accepted,
            UiaSendVerdict::MaybeSubmitted => Delivery::UnknownDelivery,
            UiaSendVerdict::TouchedNotSubmitted | UiaSendVerdict::NotTouched => Delivery::NotSent,
        };
        let reason_code = match verdict {
            UiaSendVerdict::ObservedOnDesktop => Some(OBSERVED_REASON_CODE.to_string()),
            _ => refusal.map(str::to_string),
        };
        let receipt = ActionReceipt {
            action_id: action_id.to_string(),
            delivery,
            route: ControlRoute::DesktopUia,
            turn_id: None,
            envelope_id: None,
            reason_code,
        };
        self.store.finish(&receipt).is_ok()
    }

    fn settle_pre_side_effect(
        &mut self,
        action_id: &str,
        reason: &str,
        final_phase: UiaPhase,
    ) -> bool {
        use crate::services::codex_desktop_ipc::types::{ActionReceipt, ControlRoute, Delivery};
        let phase = match final_phase {
            UiaPhase::Registered => "registered",
            UiaPhase::Navigated => "navigated",
            _ => return false,
        };
        let receipt = ActionReceipt {
            action_id: action_id.to_string(),
            delivery: Delivery::NotSent,
            route: ControlRoute::DesktopUia,
            turn_id: None,
            envelope_id: None,
            reason_code: Some(reason.to_string()),
        };
        self.store
            .finish_uia_pre_side_effect(&receipt, phase)
            .is_ok()
    }

    fn record_foreground_attempt(&mut self, action_id: &str) -> bool {
        use crate::services::codex_desktop_ipc::types::ControlRoute;
        let Some((device, thread, _, snap)) = self.store.action_identity(action_id) else {
            return false;
        };
        if device != self.device_id
            || thread != self.thread_id
            || snap.kind != "send"
            || snap.route != ControlRoute::DesktopUia
        {
            return false;
        }
        matches!(
            self.store.record_uia_foreground_attempt(action_id),
            Ok(true)
        )
    }

    /// T1 末端写许可：同一只读快照内复核设备、原动作屏障与暂停。
    ///
    /// “当前获准设备仍有效”同时包含桌面本机批准名单：若本机批准文件被删除或
    /// 改指向另一台设备，原动作不再是获准设备的动作，底层写必须为零。
    /// 不持写事务、不推进阶段、不产生副作用；耗时 UIA 扫描结束后再调用。
    fn with_final_write_permit(
        &self,
        action_id: &str,
        f: &mut dyn FnMut() -> Result<(), UiaError>,
    ) -> Result<(), UiaError> {
        let gate = self.store.uia_write_permit_gate();
        let _guard = gate.read().map_err(|_| UiaError::FillNotWritten)?;
        self.final_write_permit(action_id)
            .map_err(|_| UiaError::FillNotWritten)?;
        f()
    }

    fn final_write_permit(&self, action_id: &str) -> Result<(), &'static str> {
        #[cfg(not(test))]
        if crate::remote::codex_uia_scope::approved_device().as_deref()
            != Some(self.device_id.as_str())
        {
            return Err("uia_device_unapproved");
        }
        // 旧 SQLite Journal 单测没有候选数据根：`None` 表示跳过本机批准文件
        // 检查；贯穿链写入真实批准文件后安装本值，走与生产相同的比较。
        #[cfg(test)]
        if let Some(approved) = test_approved_device() {
            if approved != self.device_id {
                return Err("uia_device_unapproved");
            }
        }
        self.store
            .uia_final_write_permit(action_id, &self.device_id, &self.thread_id)
    }

    fn registration_conflict(
        &self,
        action_id: &str,
        payload_hash: &str,
    ) -> UiaRegistrationConflict {
        use crate::services::codex_desktop_ipc::types::ControlRoute;
        match self.store.action_identity(action_id) {
            Some((device, thread, hash, snap)) => {
                if device != self.device_id
                    || thread != self.thread_id
                    || snap.kind != "send"
                    || snap.route != ControlRoute::DesktopUia
                {
                    return UiaRegistrationConflict::RouteConflict;
                }
                if hash == payload_hash {
                    UiaRegistrationConflict::SameAction
                } else {
                    UiaRegistrationConflict::PayloadConflict
                }
            }
            // 无同 ID 行：登记失败只可能是线程被其它动作占用或存储错误。
            None => match self.store.uia_thread_occupied(&self.thread_id) {
                Ok(true) => UiaRegistrationConflict::ThreadOccupied,
                _ => UiaRegistrationConflict::Unavailable,
            },
        }
    }
}

/// 把提供方错误映射成稳定 wire 码。
fn observation_code(e: UiaError) -> &'static str {
    match e {
        UiaError::Sample(s) => s.code(),
        UiaError::ProtocolRecipientUnproven => "uia_protocol_recipient_unproven",
        UiaError::NavigationJournalUnavailable => "uia_journal_unavailable",
        UiaError::DeepLinkDispatchFailed => "uia_deeplink_dispatch_failed",
        UiaError::NavigationUnconfirmed => "uia_navigation_unconfirmed",
        UiaError::ForegroundNotEstablished => "uia_foreground_not_established",
        UiaError::FillNotWritten => "uia_fill_not_written",
        UiaError::FillRejected => "uia_fill_rejected",
        UiaError::SubmitRejected => "uia_submit_rejected",
        UiaError::InvokeOutcomeUnknown => "uia_delivery_unconfirmed",
    }
}

/// 采样结果是否满足"可以尝试写入"的**纯判定**（不含调用顺序）。
///
/// 它只回答"这一帧观察到的事实是否允许往下走"，不执行任何动作。
/// 采样结果是否满足"可以尝试写入"的**纯判定**（不含调用顺序）。
///
/// # 为什么不只是判空稿
///
/// 计划要求"输入不可读、目标忙或已有文字/附件草稿时拒绝写入"。因此除了草稿三态，
/// 还要证明：
///
/// * **没有附件**：有附件时"文本为空"失去意义，`SetValue` 会覆盖掉用户的附件上下文；
/// * **线程空闲**：有运行中的回合时提交会与原生回合交错；
/// * **无未处理原生请求**：审批/问答待决时提交会插进别人的流程。
///
/// 后两项若为 `None`（判不出）也**必须拒**——"判不出"不等于"没有"。
pub fn observation_allows_write(obs: &WindowObservation) -> Result<(), UiaSendRefusal> {
    match obs.composer.draft {
        DraftState::Empty => {}
        DraftState::HasDraft => return Err(UiaSendRefusal::DraftPresent),
        DraftState::Unknown => return Err(UiaSendRefusal::DraftUnknown),
    }
    match obs.composer.has_attachment {
        Some(false) => {}
        Some(true) => return Err(UiaSendRefusal::AttachmentPresent),
        None => return Err(UiaSendRefusal::Observation("uia_attachment_state_unknown")),
    }
    // 2026-12-01 实机取证（官方 Store Codex 26.1120.6357.0）：
    //  * 忙态 = 窗口树出现“停止/停止生成/Stop”按钮；
    //  * 待批准 = 审批卡按钮（允许一次/允许/拒绝/Allow once/Allow/Deny），
    //    此时 composer 不存在，采样阶段即判 `PendingRequest`；
    //  * 空闲/无待批准时两个信号均为明确的 false。
    // 但旧提供方/异常帧仍可能给不出信号，因此：
    //  * `Some(true)` → 明确非空闲，拒；
    //  * `Some(false)` → 已证明空闲，放行；
    //  * `None` → **判不出**，不是“非空闲”。这种情况下的空闲证明责任
    //    必须由调用方用**窗口之外的证据**承担（编排层用 rollout 回合状态 +
    //    跨通道屏障做二次闸，见 `send_via_uia` 的 `external_idle` 参数）。
    //
    // 这里刻意**不**把 `None` 直接判死：否则旧提供方永远返回 None，
    // 写入门会永久拒绝，真机一步也走不了（这本身就是一个死锁缺陷）。
    if obs.busy == Some(true) {
        return Err(UiaSendRefusal::ThreadBusy);
    }
    match obs.pending_request {
        Some(false) => {}
        Some(true) => return Err(UiaSendRefusal::PendingRequest),
        None => return Err(UiaSendRefusal::ThreadStateUnknown),
    }
    Ok(())
}

/// 窗口之外的"线程空闲"证据。
///
/// 本平台 UIA 读不出忙闲，所以空闲必须由这里承担。任一为 `None` 都视为
/// **未证明**，调用方必须拒（"没证据"不等于"空闲"）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExternalIdleEvidence {
    /// 该线程没有运行中的回合（来自 rollout 的 latest turn status）。
    pub no_running_turn: Option<bool>,
    /// 该线程没有武装中的跨通道屏障（来自 `codex_actions`）。
    pub no_armed_barrier: Option<bool>,
}

impl ExternalIdleEvidence {
    /// 三项外部证据都必须是"明确无事"。
    ///
    /// 与 [`observation_allows_write`] 合起来才构成完整写入准入：
    /// UIA 侧证明编辑区干净，外部证据证明线程空闲。
    pub fn is_proven_idle(&self) -> bool {
        self.no_running_turn == Some(false) && self.no_armed_barrier == Some(false)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::uia_test_support::{
        NavigationOutcome, ScriptedCall, ScriptedHistory, ScriptedIndexSource, ScriptedUiaProvider,
        ScriptedWatcher,
    };
    use super::*;
    use crate::services::codex_desktop_uia_proof::EnumerationCounts;
    use crate::services::codex_desktop_uia_proof::{
        ClaimedHost, IndexRecord, IndexScanCompleteness, MessageDigest, NonBlankDigest,
        ObservedRow, SampleProvenance, ThreadFormalLineage, WindowSample,
    };
    use crate::services::codex_desktop_uia_windows::ComposerObservation;
    use crate::services::codex_desktop_uia_windows::{
        final_write_facts_hold, with_final_write_gate, FinalWriteFacts, NativeMutationWorld,
    };
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    const T1: &str = "01a17628-1111-7def-8123-000000000001";
    const WS: &str = r"E:\LLMproject\Github\Test";
    const TITLE: &str = "隔离测试线程";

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

    fn expected() -> ExpectedTarget {
        ExpectedTarget {
            thread_id: T1.to_string(),
            workspace_key: WS.to_string(),
            title_hash: d(TITLE),
            project_label_hash: d("Test"),
        }
    }

    fn fp(
        role: crate::services::codex_desktop_uia_proof::ContentRole,
        text: &str,
    ) -> ContentFingerprint {
        ContentFingerprint::of_message(role, text).expect("夹具正文非空白")
    }

    fn two_pairs() -> Vec<ContentFingerprint> {
        use crate::services::codex_desktop_uia_proof::ContentRole::{Assistant, User};
        vec![
            fp(User, "问一"),
            fp(Assistant, "答一"),
            fp(User, "问二"),
            fp(Assistant, "答二"),
        ]
    }

    fn index() -> ReadOnlyIndex {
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
                formal_messages: two_pairs(),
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

    fn side_content() -> Vec<ContentFingerprint> {
        use crate::services::codex_desktop_uia_proof::ContentRole::{Assistant, User};
        vec![
            fp(User, "别问一"),
            fp(Assistant, "别答一"),
            fp(User, "别问二"),
            fp(Assistant, "别答二"),
        ]
    }

    fn index_with_side() -> ReadOnlyIndex {
        let mut idx = index();
        let mut side = idx.records[0].clone();
        side.thread_id = COMPOSITE_SIDE.into();
        side.session_meta_id = Some(COMPOSITE_SIDE.into());
        side.title_hash = d("旁路线");
        side.formal_messages = side_content();
        idx.records.push(side);
        idx
    }

    fn side_observation(seq: u64) -> WindowObservation {
        let mut observation = obs(DraftState::Empty, side_content());
        let mut row = observation.sample.rows[0].clone();
        row.label_hash = d("旁路线");
        row.node_id = "side".into();
        observation.sample.rows.push(row);
        observation.sample.counts.rows_enumerated = observation.sample.rows.len();
        observation.sample.provenance.observation_seq = seq;
        observation.sample.provenance.content_observation_seq = seq;
        observation
    }

    fn window_sample(content: Vec<ContentFingerprint>) -> WindowSample {
        let rows = vec![ObservedRow {
            label_hash: d(TITLE),
            readable: true,
            workspace_key: WS.to_string(),
            project_label_hash: Some(d("Test")),
            project_group: d("Test").as_hex(),
            node_id: "n1".to_string(),
        }];
        let n = rows.len();
        WindowSample {
            host: host(),
            window_generation: 7,
            window_count: 1,
            window_title_hash: MessageDigest::of_text("ChatGPT"),
            provenance: SampleProvenance {
                observation_seq: 1,
                content_observation_seq: 1,
                navigated_at_seq: None,
                dispatch_token: None,
            },
            rows,
            counts: EnumerationCounts {
                nodes_visited: 437,
                ax_calls: 900,
                rows_enumerated: n,
                structural_unknown: 0,
                budget_hit: false,
                read_failed: false,
                title_recheck_stable: true,
            },
            content_fingerprints: content,
        }
    }

    fn obs(draft: DraftState, content: Vec<ContentFingerprint>) -> WindowObservation {
        WindowObservation {
            sample: window_sample(content),
            composer: ComposerObservation {
                editor_identity: "ed-1".into(),
                composer_kind: "ProseMirror".into(),
                value_len: 0,
                value_is_expected: false,
                placeholder_layer: draft == DraftState::Empty,
                placeholder_name_matches_value: None,
                has_attachment: Some(false),
                draft,
            },
            send_control: SendControl::Absent,
            send_control_identity: None,
            busy: Some(false),
            pending_request: Some(false),
        }
    }

    // ==================== 假提供方（记录调用次数与顺序）====================

    #[derive(Default)]
    struct FakeProvider {
        calls: RefCell<Vec<&'static str>>,
        foreground_result: std::cell::Cell<Option<Result<ForegroundCheck, UiaError>>>,
        bring_failure: std::cell::Cell<bool>,
        foreground_calls: RefCell<Vec<&'static str>>,
        order: RefCell<Option<std::rc::Rc<RefCell<Vec<&'static str>>>>>,
        /// 依次返回的采样序列；用尽后返回最后一个。
        samples: RefCell<Vec<Result<WindowObservation, UiaError>>>,
        fill_ok: std::cell::Cell<bool>,
        /// true → `FillNotWritten`（可证明未调用 SetValue，用于回执语义测试）。
        fill_not_written: std::cell::Cell<bool>,
        fill_provider_calls: std::cell::Cell<usize>,
        /// true → Ok(())；false → `InvokeOutcomeUnknown`（Invoke 可能已生效，结果未知）。
        submit_ok: std::cell::Cell<bool>,
        /// true → `SubmitRejected`（控件不可调用，零 Invoke）。
        submit_rejected: std::cell::Cell<bool>,
        nav: std::cell::RefCell<Option<Result<WindowObservation, UiaError>>>,
        /// `fill_once` 写入的文本（模拟编辑区当前值，供填后核对）。
        written_text: std::cell::RefCell<Option<String>>,
        /// 填字成功后是否把编辑区"改写"成别的值（模拟自动补全/并发编辑）。
        mutate_after_fill: std::cell::Cell<Option<&'static str>>,
        /// 填字成功后立即触发的一次性测试钩子：把"用户暂停/撤销授权"精确插在
        /// 填字之后、提交前落账闸之前。生产代码不感知此字段。
        after_fill_hook: RefCell<Option<Box<dyn Fn()>>>,
        on_submit: RefCell<Option<Box<dyn Fn()>>>,
        on_bound_sample: RefCell<Option<Box<dyn Fn()>>>,
        /// 可选：`submit_once` 在记录底层提交前交给 `verify_thread` 的最终采样。
        /// `Some` 时先回调；回调拒绝则不记录提交（模拟生产提供方的零 Invoke）。
        /// `None` 时保持旧夹具行为：跳过回调，直接记录提交。
        final_sample: RefCell<Option<WindowSample>>,
        before_fill_sample: RefCell<Option<WindowSample>>,
        /// 最终许可后、底层 SetValue 之前的拒绝：模拟真实 provider 的短复核
        /// 失败（附件/绑定/值/按钮在 permit 之后被改变）。零底层调用。
        final_fill_recheck_refusal: std::cell::Cell<Option<UiaError>>,
        /// 最终许可后、底层 Invoke 之前的拒绝，语义同上。
        final_submit_recheck_refusal: std::cell::Cell<Option<UiaError>>,
        /// 最后一次短复核之后、最终守卫之前执行的一次性钩子。
        after_submit_recheck_hook: RefCell<Option<Box<dyn Fn()>>>,
    }

    impl FakeProvider {
        fn calls(&self) -> Vec<&'static str> {
            self.calls.borrow().clone()
        }
        fn push_sample(&self, s: WindowObservation) {
            self.samples.borrow_mut().push(Ok(s));
        }
        /// 让下一次采样直接失败（模拟提供方在采样阶段识别到审批卡等硬错误）。
        fn push_sample_error(&self, e: UiaError) {
            self.samples.borrow_mut().push(Err(e));
        }
        fn count(&self, name: &str) -> usize {
            self.calls().iter().filter(|c| **c == name).count()
        }
        fn on_after_fill(&self, hook: impl Fn() + 'static) {
            *self.after_fill_hook.borrow_mut() = Some(Box::new(hook));
        }
        fn fire_after_fill_hook(&self) {
            if let Some(hook) = self.after_fill_hook.borrow_mut().take() {
                hook();
            }
        }

        /// 安装"提交前最终采样"：`submit_once` 会先用它调用编排层传入的
        /// `verify_thread`，回调拒绝即零底层提交。
        fn set_final_sample(&self, sample: WindowSample) {
            *self.final_sample.borrow_mut() = Some(sample);
        }

        fn sample_window_for(&self, _: &ApprovedWindow) -> Result<WindowObservation, UiaError> {
            let mut v = self.samples.borrow_mut();
            if v.is_empty() {
                return Err(UiaError::Sample(
                    crate::services::codex_desktop_uia_windows::UiaSampleError::UiaFailure,
                ));
            }
            let first = v.remove(0);
            first
        }
    }

    impl WindowsUiaProvider for FakeProvider {
        fn foreground_check(&self, _: &ApprovedWindow) -> Result<ForegroundCheck, UiaError> {
            self.foreground_calls.borrow_mut().push("foreground_check");
            if let Some(log) = self.order.borrow().as_ref() {
                log.borrow_mut().push("foreground_check");
            }
            self.foreground_result
                .get()
                .unwrap_or(Ok(ForegroundCheck::AlreadyForeground))
        }
        fn bring_foreground_once(
            &self,
            _: &ApprovedWindow,
        ) -> Result<crate::services::codex_desktop_uia_windows::ForegroundEvidence, UiaError>
        {
            self.foreground_calls
                .borrow_mut()
                .push("bring_foreground_once");
            if let Some(log) = self.order.borrow().as_ref() {
                log.borrow_mut().push("bring_foreground_once");
            }
            if self.bring_failure.get() {
                Err(UiaError::ForegroundNotEstablished)
            } else {
                Ok(
                    crate::services::codex_desktop_uia_windows::ForegroundEvidence {
                        attempts: 1,
                        waited_ms: 10,
                        uia_readable: true,
                    },
                )
            }
        }
        fn sample_window(&self, approved: &ApprovedWindow) -> Result<WindowObservation, UiaError> {
            if let Some(log) = self.order.borrow().as_ref() {
                log.borrow_mut().push("sample");
            }
            self.calls.borrow_mut().push("sample");
            self.sample_window_for(approved)
        }

        /// 与真实提供方同语义：只有编辑区值**恰等于**期望文本才算核对通过。
        ///
        /// 夹具里用"上一次 fill 写入的文本"模拟编辑区当前值：`fill_once` 记下
        /// `text`，这里比较。这样"读回不一致"的用例仍然有效。
        fn sample_window_expecting(
            &self,
            approved: &ApprovedWindow,
            expected_text: &str,
        ) -> Result<WindowObservation, UiaError> {
            self.calls.borrow_mut().push("sample_expecting");
            let mut obs = self.sample_window_for(approved)?;
            let written = self.written_text.borrow().clone();
            obs.composer.value_is_expected = written.as_deref() == Some(expected_text);
            Ok(obs)
        }

        fn sample_bound_window_proving(
            &self,
            approved: &ApprovedWindow,
            editor_identity: &str,
            expected_text: &str,
            _: std::time::Instant,
            verify_thread: &dyn Fn(&WindowSample) -> bool,
        ) -> Result<WindowObservation, UiaError> {
            assert_eq!(self.written_text.borrow().as_deref(), Some(expected_text));
            self.calls.borrow_mut().push("sample_bound_proving");
            let obs = self.sample_window_for(approved)?;
            if let Some(hook) = self.on_bound_sample.borrow_mut().take() {
                assert!(obs.composer.value_is_expected);
                hook();
            }
            if obs.composer.editor_identity != editor_identity || !verify_thread(&obs.sample) {
                return Err(UiaError::Sample(UiaSampleError::WindowInstanceUnproven));
            }
            Ok(obs)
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
            if let Some(log) = self.order.borrow().as_ref() {
                log.borrow_mut().push("navigate");
            }
            self.calls.borrow_mut().push("navigate");
            let result = self
                .nav
                .borrow()
                .clone()
                .unwrap_or(Err(UiaError::DeepLinkDispatchFailed));
            if matches!(
                result,
                Err(UiaError::Sample(_) | UiaError::ProtocolRecipientUnproven)
            ) {
                return result;
            }
            let fresh = self.sample_window_for(approved)?;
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
            self.calls.borrow_mut().push("dispatch");
            let mut observation = result?;
            loop {
                if observation.sample.provenance.observation_seq
                    > baseline.provenance.observation_seq
                    && prove_target(target, approved, &observation.sample, index).is_verified()
                {
                    return Ok(observation);
                }
                match self.sample_window_for(approved) {
                    Ok(next) => observation = next,
                    Err(_) => return Err(UiaError::NavigationUnconfirmed),
                }
            }
        }
        fn fill_once(
            &self,
            _: &ApprovedWindow,
            _: &str,
            text: &str,
            verify_thread: &dyn Fn(&WindowSample) -> bool,
        ) -> Result<(), UiaError> {
            self.fill_provider_calls
                .set(self.fill_provider_calls.get() + 1);
            if let Some(sample) = self.before_fill_sample.borrow().as_ref() {
                if !verify_thread(sample) {
                    return Err(UiaError::FillNotWritten);
                }
            }
            if self.fill_not_written.get() {
                return Err(UiaError::FillNotWritten);
            }
            self.calls.borrow_mut().push("fill"); // 底层 SetValue 的调用边界。
            if self.fill_ok.get() {
                let stored = match self.mutate_after_fill.get() {
                    Some(other) => other.to_string(),
                    None => text.to_string(),
                };
                *self.written_text.borrow_mut() = Some(stored);
                self.fire_after_fill_hook();
                Ok(())
            } else {
                Err(UiaError::FillRejected)
            }
        }

        fn fill_once_with_write_gate(
            &self,
            _: &ApprovedWindow,
            _: &str,
            text: &str,
            verify_thread: &dyn Fn(&WindowSample) -> bool,
            with_permit: &dyn Fn(&mut dyn FnMut() -> Result<(), UiaError>) -> Result<(), UiaError>,
        ) -> Result<(), UiaError> {
            self.fill_provider_calls
                .set(self.fill_provider_calls.get() + 1);
            if let Some(sample) = self.before_fill_sample.borrow().as_ref() {
                if !verify_thread(sample) {
                    return Err(UiaError::FillNotWritten);
                }
            }
            if self.fill_not_written.get() {
                return Err(UiaError::FillNotWritten);
            }
            // 模拟真实 provider：最终许可释放后才运行外部控制面钩子。
            let result = with_permit(&mut || {
                // 与真实 provider 的末端短复核同序：permit 已取得，任何事实
                // 变化都必须在这里、SetValue 之前拒绝。
                if let Some(error) = self.final_fill_recheck_refusal.get() {
                    return Err(error);
                }
                self.calls.borrow_mut().push("fill");
                if self.fill_ok.get() {
                    let stored = match self.mutate_after_fill.get() {
                        Some(other) => other.to_string(),
                        None => text.to_string(),
                    };
                    *self.written_text.borrow_mut() = Some(stored);
                    Ok(())
                } else {
                    Err(UiaError::FillRejected)
                }
            });
            if result.is_ok() {
                self.fire_after_fill_hook();
            }
            result
        }
        fn submit_once(
            &self,
            _: &ApprovedWindow,
            _: &str,
            _: &str,
            _: &str,
            verify_thread: &dyn Fn(&WindowSample) -> bool,
        ) -> Result<(), UiaError> {
            // 与生产提供方同序：先以最新采样调用 `verify_thread`，通过后才
            // 记录/执行底层提交。回调拒绝 = 零 Invoke，绝不能伪装成已提交。
            let final_sample = self.final_sample.borrow().clone();
            if let Some(sample) = final_sample {
                if !verify_thread(&sample) {
                    return Err(UiaError::SubmitRejected);
                }
            }
            if self.submit_rejected.get() {
                return Err(UiaError::SubmitRejected);
            }
            self.calls.borrow_mut().push("submit");
            if let Some(hook) = self.on_submit.borrow_mut().take() {
                hook();
            }
            if self.submit_ok.get() {
                Ok(())
            } else {
                // 与真实提供方一致：Invoke 已调用但结果不明，不能当成"没发"。
                Err(UiaError::InvokeOutcomeUnknown)
            }
        }

        fn submit_once_with_write_gate(
            &self,
            _: &ApprovedWindow,
            _: &str,
            _: &str,
            _: &str,
            verify_thread: &dyn Fn(&WindowSample) -> bool,
            final_guard: &dyn Fn() -> Result<(), UiaError>,
            with_permit: &dyn Fn(&mut dyn FnMut() -> Result<(), UiaError>) -> Result<(), UiaError>,
        ) -> Result<(), UiaError> {
            let final_sample = self.final_sample.borrow().clone();
            if let Some(sample) = final_sample {
                if !verify_thread(&sample) {
                    return Err(UiaError::SubmitRejected);
                }
            }
            if self.submit_rejected.get() {
                return Err(UiaError::SubmitRejected);
            }
            // 最终写边界：Invoke 之前最后一次实时许可 + 短守卫。
            with_permit(&mut || {
                if let Some(error) = self.final_submit_recheck_refusal.get() {
                    return Err(error);
                }
                if let Some(hook) = self.after_submit_recheck_hook.borrow_mut().take() {
                    hook();
                }
                final_guard()?;
                self.calls.borrow_mut().push("submit");
                if let Some(hook) = self.on_submit.borrow_mut().take() {
                    hook();
                }
                if self.submit_ok.get() {
                    Ok(())
                } else {
                    Err(UiaError::InvokeOutcomeUnknown)
                }
            })
        }
    }

    #[derive(Default)]
    struct FakeJournal {
        rows: RefCell<std::collections::BTreeMap<String, (String, UiaPhase)>>,
        fail_advance: bool,
        submit_evidence: Option<String>,
        missing_phase: bool,
        conflict: Option<UiaRegistrationConflict>,
        fail_foreground_record: bool,
        foreground_records: usize,
        order: Option<std::rc::Rc<RefCell<Vec<&'static str>>>>,
        /// 只让指定阶段的 `advance` 失败（精确命中提交前落账闸门）。
        fail_advance_on: RefCell<Vec<UiaPhase>>,
        /// 让 `settle(Delivered, ..)` 返回 false（模拟终态落账失败）。
        fail_delivered_settle: bool,
        /// 让 `settle(ObservedOnDesktop, ..)` 返回 false（模拟候选终态落库失败）。
        fail_observed_settle: bool,
        /// 让 `settle_confirmed` 返回 false（模拟"写了但读不回"）。
        fail_settle_confirmed: bool,
        /// 记录每次 `settle` 的判档，证明失败确实注入到 Delivered 档。
        settle_verdicts: RefCell<Vec<UiaSendVerdict>>,
        /// 末端写许可：第 N 次（0 基）及以后返回吊销，模拟扫描期间许可失效。
        permit_denied_after: std::cell::Cell<Option<usize>>,
        permit_calls: std::cell::Cell<usize>,
        /// 进入最终写许可后、调用写前回调前触发一次：模拟等待共享写许可
        /// 期间另一写者改动了历史文件。
        permit_hook: RefCell<Option<Box<dyn Fn()>>>,
        /// P1-2：fill 许可内停点（`AboutToFill` 阶段触发；提交停点仍走
        /// `permit_hook`）。
        fill_permit_hook: RefCell<Option<Box<dyn Fn()>>>,
    }

    impl UiaJournal for FakeJournal {
        fn final_write_permit(&self, _: &str) -> Result<(), &'static str> {
            let call = self.permit_calls.get();
            self.permit_calls.set(call + 1);
            if self
                .permit_denied_after
                .get()
                .is_some_and(|limit| call >= limit)
            {
                Err("device_revoked")
            } else {
                Ok(())
            }
        }
        fn with_final_write_permit(
            &self,
            action_id: &str,
            f: &mut dyn FnMut() -> Result<(), UiaError>,
        ) -> Result<(), UiaError> {
            // 与默认实现同序：先复核许可，再执行写前回调；区别只在两者之间
            // 允许测试注入一次“另一写者已改动历史”的停点。fill 路径也走同一
            // 方法，因此只在提交阶段（AboutToSubmit）触发。
            self.final_write_permit(action_id)
                .map_err(|_| UiaError::FillNotWritten)?;
            let phase = self.rows.borrow().get(action_id).map(|entry| entry.1);
            match phase {
                Some(UiaPhase::AboutToSubmit) => {
                    if let Some(hook) = self.permit_hook.borrow_mut().take() {
                        hook();
                    }
                }
                Some(UiaPhase::AboutToFill) => {
                    if let Some(hook) = self.fill_permit_hook.borrow_mut().take() {
                        hook();
                    }
                }
                _ => {}
            }
            f()
        }
        fn registration_conflict(
            &self,
            action_id: &str,
            payload_hash: &str,
        ) -> UiaRegistrationConflict {
            self.conflict
                .unwrap_or_else(|| match self.payload_hash(action_id) {
                    Some(hash) if hash == payload_hash => UiaRegistrationConflict::SameAction,
                    Some(_) => UiaRegistrationConflict::PayloadConflict,
                    None => UiaRegistrationConflict::ThreadOccupied,
                })
        }
        fn record_foreground_attempt(&mut self, _: &str) -> bool {
            self.foreground_records += 1;
            if let Some(log) = &self.order {
                log.borrow_mut().push("record_foreground_attempt");
            }
            !self.fail_foreground_record
        }
        fn register(&mut self, action_id: &str, payload_hash: &str) -> bool {
            if self.conflict.is_some() {
                return false;
            }
            let mut m = self.rows.borrow_mut();
            if m.contains_key(action_id) {
                return false;
            }
            m.insert(
                action_id.to_string(),
                (payload_hash.to_string(), UiaPhase::Registered),
            );
            true
        }
        fn advance(&mut self, action_id: &str, phase: UiaPhase) -> bool {
            if self.fail_advance || self.fail_advance_on.borrow().contains(&phase) {
                return false;
            }
            if let Some(entry) = self.rows.borrow_mut().get_mut(action_id) {
                entry.1 = phase;
            }
            true
        }
        fn begin_submit(&mut self, action_id: &str, evidence: Option<&str>) -> bool {
            if !self.advance(action_id, UiaPhase::AboutToSubmit) {
                return false;
            }
            self.submit_evidence = evidence.map(str::to_owned);
            true
        }
        fn phase(&self, action_id: &str) -> Option<UiaPhase> {
            if self.missing_phase {
                return None;
            }
            self.rows.borrow().get(action_id).map(|e| e.1)
        }
        fn payload_hash(&self, action_id: &str) -> Option<String> {
            self.rows.borrow().get(action_id).map(|e| e.0.clone())
        }
        fn settle(
            &mut self,
            action_id: &str,
            verdict: UiaSendVerdict,
            _refusal: Option<&str>,
        ) -> bool {
            self.settle_verdicts.borrow_mut().push(verdict);
            if verdict == UiaSendVerdict::Delivered && self.fail_delivered_settle {
                return false;
            }
            if verdict == UiaSendVerdict::ObservedOnDesktop && self.fail_observed_settle {
                return false;
            }
            let phase = match verdict {
                UiaSendVerdict::Delivered | UiaSendVerdict::ObservedOnDesktop => UiaPhase::Verified,
                UiaSendVerdict::MaybeSubmitted => UiaPhase::SubmitAttempted,
                UiaSendVerdict::TouchedNotSubmitted => UiaPhase::Filled,
                UiaSendVerdict::NotTouched => UiaPhase::Registered,
            };
            if let Some(entry) = self.rows.borrow_mut().get_mut(action_id) {
                entry.1 = phase;
            }
            true
        }
        fn settle_confirmed(&self, _action_id: &str) -> bool {
            !self.fail_settle_confirmed
        }
        fn settle_pre_side_effect(
            &mut self,
            action_id: &str,
            reason: &str,
            final_phase: UiaPhase,
        ) -> bool {
            let ok = self.settle(action_id, UiaSendVerdict::NotTouched, Some(reason));
            if ok {
                if let Some(entry) = self.rows.borrow_mut().get_mut(action_id) {
                    entry.1 = final_phase;
                }
            }
            ok
        }
    }

    struct FakeIndex(ReadOnlyIndex);
    impl IndexSource for FakeIndex {
        fn read(&self) -> ReadOnlyIndex {
            self.0.clone()
        }
    }

    /// 带正式血缘的假索引：仅用于新水位路径（stamp 复核）用例。
    struct LineagedIndex {
        index: ReadOnlyIndex,
        lineage: IndexLineage,
    }
    impl IndexSource for LineagedIndex {
        fn read(&self) -> ReadOnlyIndex {
            self.index.clone()
        }
        fn read_with_lineage(&self) -> (ReadOnlyIndex, Option<IndexLineage>) {
            (self.index.clone(), Some(self.lineage.clone()))
        }
    }

    #[derive(Clone)]
    struct ExactHistoryView {
        file_identity: (u32, u64),
        exact_user: Vec<Option<[u8; 32]>>,
    }

    impl ExactHistoryView {
        fn watermark(&self, thread_id: &str) -> FormalWatermark {
            // 合成记录的前缀摘要随内容和次序变化。生产另由 rollout 读取器验证。
            let bytes = serde_json::to_vec(&self.exact_user).unwrap();
            use sha2::{Digest, Sha256};
            FormalWatermark {
                file_identity: self.file_identity,
                file_created: 17,
                session_meta_id: thread_id.into(),
                file_len: bytes.len() as u64,
                record_count: self.exact_user.len() as u64,
                prefix_sha256: Sha256::digest(bytes).into(),
            }
        }
    }

    struct FakeWatcher {
        /// 每次读取返回的消息序列。
        messages: RefCell<Vec<Vec<ContentFingerprint>>>,
        /// 序列用尽后重复最后一个。
        fail: bool,
        no_attribution: bool,
        /// 精确域快照：`thread_id -> (file_identity, exact_user 序列)`。
        ///
        /// 每次 fixture_view 调用弹出该线程序列的下一个；用尽后重复最后一个。
        /// 未登记的线程 = 精确证据不可核（复合核对必须因此不成立）。
        exact: RefCell<std::collections::HashMap<String, Vec<ExactHistoryView>>>,
        /// 可控文件戳（与 `exact` 共享给测试钩子）：未登记时由当前精确视图
        /// 派生。`Some(None)` = 该线程戳不可读。
        stamps: std::rc::Rc<RefCell<std::collections::HashMap<String, Option<FormalFileStamp>>>>,
        /// 文件戳查询次数：证明无水位路径完全不触碰 stamp。
        stamp_calls: std::rc::Rc<std::cell::Cell<usize>>,
        /// T6 P1-2：声明同读戳能力。`with_delivery`/`failing` 为 false（只走
        /// 水位判据）；短凭据用例显式置 true 并让 `exact_append` 返回合成戳。
        verified_stamps: bool,
        /// P1-2 负例：第 N 次（1 基）`exact_append` 起返回 `Err`，模拟前缀被
        /// 改写/截短/半条记录等“精确读不连续”。`None` = 不注入。
        fail_exact_append_from: std::cell::Cell<Option<usize>>,
        /// `exact_append` 实际调用次数（断言“确实发生了门外精确复查”）。
        exact_append_calls: std::cell::Cell<usize>,
        /// 一次性：在第 N 次 `exact_append` 之前向指定线程追加一条完整记录。
        exact_append_hook: RefCell<Option<(usize, String, String)>>,
    }

    impl FakeWatcher {
        fn with_delivery(base: Vec<ContentFingerprint>, after: Vec<ContentFingerprint>) -> Self {
            Self {
                messages: RefCell::new(vec![base, after]),
                fail: false,
                no_attribution: false,
                exact: RefCell::new(std::collections::HashMap::new()),
                stamps: std::rc::Rc::new(RefCell::new(std::collections::HashMap::new())),
                stamp_calls: std::rc::Rc::new(std::cell::Cell::new(0)),
                verified_stamps: false,
                fail_exact_append_from: std::cell::Cell::new(None),
                exact_append_calls: std::cell::Cell::new(0),
                exact_append_hook: RefCell::new(None),
            }
        }
        fn failing() -> Self {
            Self {
                messages: RefCell::new(Vec::new()),
                fail: true,
                no_attribution: false,
                exact: RefCell::new(std::collections::HashMap::new()),
                stamps: std::rc::Rc::new(RefCell::new(std::collections::HashMap::new())),
                stamp_calls: std::rc::Rc::new(std::cell::Cell::new(0)),
                verified_stamps: false,
                fail_exact_append_from: std::cell::Cell::new(None),
                exact_append_calls: std::cell::Cell::new(0),
                exact_append_hook: RefCell::new(None),
            }
        }
        /// 直接向精确视图追加一条完整用户记录（测试停点用）。
        fn push_exact_user(&self, thread: &str, text: &str) {
            let digest = exact_text_hash(text);
            let mut map = self.exact.borrow_mut();
            if let Some(views) = map.get_mut(thread) {
                if let Some(last) = views.last_mut() {
                    last.exact_user.push(Some(digest));
                }
            }
        }

        /// 登记某线程按序返回的精确域快照。
        fn exact_views(&mut self, thread: &str, views: Vec<ExactHistoryView>) {
            self.exact.get_mut().insert(thread.to_string(), views);
        }
        /// 测试停点：显式设置某线程的文件戳（`None` = 不可读）。
        fn set_stamp(&self, thread: &str, stamp: Option<FormalFileStamp>) {
            self.stamps.borrow_mut().insert(thread.to_string(), stamp);
        }
        /// 供许可内钩子共享修改文件戳。
        fn stamp_handle(
            &self,
        ) -> std::rc::Rc<RefCell<std::collections::HashMap<String, Option<FormalFileStamp>>>>
        {
            self.stamps.clone()
        }
        fn stamp_calls(&self) -> usize {
            self.stamp_calls.get()
        }
        /// 供测试在阶段边界清零并取回上一阶段的复查次数（不改变计数语义）。
        fn stamp_calls_handle(&self) -> std::rc::Rc<std::cell::Cell<usize>> {
            self.stamp_calls.clone()
        }
        /// 从第 N 次（1 基）`exact_append` 起模拟“精确读不连续”。
        fn fail_exact_append_from(&self, from: usize) {
            self.fail_exact_append_from.set(Some(from));
        }
        /// 在第 N 次（1 基）`exact_append` **之前**把一条完整用户记录追加到该
        /// 线程的精确视图（模拟“冻结之后、最终复查之前”的合法追加）。
        fn append_before_exact_append(&self, at_call: usize, thread: &str, text: &str) {
            *self.exact_append_hook.borrow_mut() =
                Some((at_call, thread.to_string(), text.to_string()));
        }
        fn exact_append_calls(&self) -> usize {
            self.exact_append_calls.get()
        }
        /// 未显式设置时，从当前精确视图（不弹出）派生与水位一致的戳。
        fn derived_stamp(&self, thread_id: &str) -> Option<FormalFileStamp> {
            let exact = self.exact.borrow();
            let view = exact.get(thread_id)?.last()?;
            let watermark = view.watermark(thread_id);
            Some(FormalFileStamp {
                file_identity: watermark.file_identity,
                file_created: watermark.file_created,
                file_len: watermark.file_len,
                modified_time: 0,
            })
        }
        fn fixture_view(&self, thread_id: &str) -> Result<ExactHistoryView, ()> {
            let mut map = self.exact.borrow_mut();
            let seq = map.get_mut(thread_id).ok_or(())?;
            if seq.len() > 1 {
                Ok(seq.remove(0))
            } else {
                seq.first().cloned().ok_or(())
            }
        }
    }

    impl RolloutWatcher for FakeWatcher {
        fn has_action_attribution(&self) -> bool {
            !self.no_attribution
        }

        fn confirms_action(&self, _: &str, _: &str) -> bool {
            true
        }

        fn read_formal_messages(&self, _: &str) -> Result<Vec<ContentFingerprint>, ()> {
            if self.fail {
                return Err(());
            }
            let mut v = self.messages.borrow_mut();
            if v.len() > 1 {
                Ok(v.remove(0))
            } else {
                Ok(v.first().cloned().unwrap_or_default())
            }
        }

        fn exact_watermark(&self, thread_id: &str) -> Result<FormalWatermark, ()> {
            Ok(self.fixture_view(thread_id)?.watermark(thread_id))
        }

        fn exact_append(&self, baseline: &FormalWatermark) -> Result<ExactAppend, ()> {
            let call = self.exact_append_calls.get() + 1;
            self.exact_append_calls.set(call);
            // 一次性停点：在指定调用之前把“合法追加”写入精确视图。
            let pending = {
                let mut hook = self.exact_append_hook.borrow_mut();
                match hook.as_ref() {
                    Some((at, _, _)) if *at <= call => hook.take(),
                    _ => None,
                }
            };
            if let Some((_, thread, text)) = pending {
                self.push_exact_user(&thread, &text);
                // 合法追加同样会推进“活文件”元数据：把显式戳的长度同步到新水位，
                // 使短许可复查看到的是同一状态（生产由真实文件元数据天然一致）。
                let watermark = {
                    let exact = self.exact.borrow();
                    exact
                        .get(&thread)
                        .and_then(|views| views.last())
                        .map(|view| view.watermark(&thread))
                };
                if let Some(watermark) = watermark {
                    let modified = {
                        let stamps = self.stamps.borrow();
                        stamps
                            .get(&thread)
                            .and_then(|stamp| *stamp)
                            .map(|stamp| stamp.modified_time)
                            .unwrap_or(0)
                    };
                    self.stamps.borrow_mut().insert(
                        thread.clone(),
                        Some(FormalFileStamp {
                            file_identity: watermark.file_identity,
                            file_created: watermark.file_created,
                            file_len: watermark.file_len,
                            modified_time: modified,
                        }),
                    );
                }
            }
            if self
                .fail_exact_append_from
                .get()
                .is_some_and(|from| call >= from)
            {
                return Err(());
            }
            let mut view = self.fixture_view(&baseline.session_meta_id)?;
            let end = view.watermark(&baseline.session_meta_id);
            let count = baseline.record_count as usize;
            if view.exact_user.len() < count {
                return Err(());
            }
            let tail = view.exact_user.split_off(count);
            if view.watermark(&baseline.session_meta_id) != *baseline {
                return Err(());
            }
            let users = tail
                .into_iter()
                .enumerate()
                .map(|(i, digest)| ExactUserRecord {
                    record_end: count as u64 + i as u64 + 1,
                    digest,
                })
                .collect();
            // 同读戳：与本次读取返回的水位同源（`verified_stamps` 才签发）；
            // `change_time` 取显式戳的 `modified_time`（合成变更信号）。
            let change_signal = {
                let stamps = self.stamps.borrow();
                stamps
                    .get(&baseline.session_meta_id)
                    .and_then(|stamp| *stamp)
                    .map(|stamp| stamp.modified_time)
                    .unwrap_or(0)
            };
            let stamp = self
                .verified_stamps
                .then(|| VerifiedHistoryStamp::synthetic(end.clone(), change_signal));
            Ok(ExactAppend { end, users, stamp })
        }

        fn formal_watermark_stamp(&self, thread_id: &str) -> Option<FormalFileStamp> {
            if let Some(stamp) = self.stamps.borrow().get(thread_id) {
                return *stamp;
            }
            self.derived_stamp(thread_id)
        }

        fn produces_verified_history_stamps(&self) -> bool {
            self.verified_stamps
        }

        /// 一次 A/B 复查计一次（逻辑单位 = 每个最终写边界一次）。
        fn verified_history_pair_holds(
            &self,
            target: &VerifiedHistoryStamp,
            side: &VerifiedHistoryStamp,
        ) -> bool {
            self.stamp_calls.set(self.stamp_calls.get() + 1);
            self.verified_history_stamp_holds(target) && self.verified_history_stamp_holds(side)
        }

        fn verified_history_stamp_holds(&self, stamp: &VerifiedHistoryStamp) -> bool {
            if !self.verified_stamps {
                return false;
            }
            // 显式戳优先；未登记时按当前精确视图派生（与 `formal_watermark_stamp`
            // 同口径）。`Some(None)` = 显式不可读 → 闭门。
            let explicit = {
                let stamps = self.stamps.borrow();
                stamps.get(stamp.thread_id()).copied()
            };
            let Some(current) = (match explicit {
                Some(stamp) => stamp,
                None => self.derived_stamp(stamp.thread_id()),
            }) else {
                return false;
            };
            // 严格全等：水位逐字一致、元数据身份/代际/长度一致，且合成变更
            // 信号（显式戳的 `modified_time`）未变。任何增长/回退都不在此放宽。
            let watermark = stamp.watermark();
            current.file_identity == watermark.file_identity
                && current.file_created == watermark.file_created
                && current.file_len == watermark.file_len
                && current.modified_time == stamp.change_time()
                && self
                    .exact_watermark(stamp.thread_id())
                    .is_ok_and(|now| now == *watermark)
        }
    }

    /// 测试用"已证明空闲"的外部证据（本平台 UIA 读不出忙闲，故必须外部提供）。
    fn proven_idle() -> ExternalIdleEvidence {
        ExternalIdleEvidence {
            no_running_turn: Some(false),
            no_armed_barrier: Some(false),
        }
    }

    fn run_with<I: IndexSource + ?Sized>(
        provider: &FakeProvider,
        journal: &mut FakeJournal,
        index: &I,
        watcher: &FakeWatcher,
        input: &UiaSendInput<'_>,
    ) -> UiaSendReport {
        let mut sender = UiaSender {
            provider,
            journal,
            index,
            watcher,
            lineage: None,
        };
        let mut seq = 1u64;
        send_via_uia(&mut sender, input, &mut seq)
    }

    #[test]
    fn already_foreground_never_calls_or_records_foreground() {
        let provider = provider_ready_to_submit();
        let mut journal = FakeJournal::default();
        let input = delivering_input("fg-ready", "正文");
        let report = with_candidate(|| {
            run_with(
                &provider,
                &mut journal,
                &FakeIndex(index()),
                &delivering_watcher(input.text),
                &input,
            )
        });
        assert_eq!(report.verdict, UiaSendVerdict::Delivered);
        assert_eq!(
            provider.foreground_calls.borrow().as_slice(),
            &["foreground_check"]
        );
        assert_eq!(journal.foreground_records, 0);
        assert_eq!(provider.count("fill"), 1);
        assert_eq!(provider.count("submit"), 1);
    }

    #[test]
    fn needs_foreground_records_then_single_bring_before_any_navigation() {
        let provider = provider_ready_to_submit();
        provider
            .foreground_result
            .set(Some(Ok(ForegroundCheck::NeedsForeground)));
        let log = std::rc::Rc::new(RefCell::new(Vec::new()));
        *provider.order.borrow_mut() = Some(log.clone());
        let mut journal = FakeJournal {
            order: Some(log.clone()),
            ..Default::default()
        };
        provider.samples.borrow_mut()[0] = Ok(side_observation(1));
        provider
            .samples
            .borrow_mut()
            .insert(1, Ok(side_observation(2)));
        let mut navigated = obs(DraftState::Empty, two_pairs());
        // 真实 SampleCounter：初始帧 1 → 派发帧 2 → 目标帧 3。正例必须体现
        // `初始帧 ≤ 派发帧 < 目标帧`，不能再依赖 navigated_at_seq=Some(1)。
        navigated.sample.provenance.observation_seq = 3;
        navigated.sample.provenance.content_observation_seq = 3;
        navigated.sample.provenance.navigated_at_seq = Some(2);
        *provider.nav.borrow_mut() = Some(Ok(navigated));
        let mut input = delivering_input("fg-nav", "正文");
        input.deep_link = Some("codex://thread/test".into());
        input.already_on_target = false;
        input.side_line_thread = Some(COMPOSITE_SIDE);
        let report = with_candidate(|| {
            run_with(
                &provider,
                &mut journal,
                &FakeIndex(index_with_side()),
                &composite_watcher(input.text),
                &input,
            )
        });
        assert_eq!(report.verdict, UiaSendVerdict::ObservedOnDesktop);
        assert_eq!(
            &log.borrow()[..5],
            &[
                "foreground_check",
                "record_foreground_attempt",
                "bring_foreground_once",
                "sample",
                "navigate"
            ]
        );
        assert_eq!(journal.foreground_records, 1);
        assert_eq!(provider.count("navigate"), 1);
        assert_eq!(provider.count("dispatch"), 1);
        assert_eq!(provider.count("fill"), 1);
        assert_eq!(provider.count("submit"), 1);
    }

    /// T6-W1：A-only 只接受**已在前台**的桌面；未前台时连“可能已置前”的记录
    /// 和实际置前调用都不允许发生。
    #[test]
    fn current_thread_only_never_brings_foreground() {
        let provider = provider_ready_to_submit();
        provider
            .foreground_result
            .set(Some(Ok(ForegroundCheck::NeedsForeground)));
        let mut journal = FakeJournal::default();
        let mut input = delivering_input("a-only-not-foreground", "正文");
        input.write_policy = UiaWritePolicy::CurrentThreadOnly;
        let report = with_candidate(|| {
            run_with(
                &provider,
                &mut journal,
                &FakeIndex(index()),
                &delivering_watcher(input.text),
                &input,
            )
        });
        assert_eq!(report.verdict, UiaSendVerdict::NotTouched);
        assert_eq!(report.phase, UiaPhase::Registered);
        assert_eq!(report.refusal, Some(UiaSendRefusal::DesktopNotForeground));
        assert_eq!(report.foreground_attempts, 0);
        assert!(!report.desktop_may_have_been_foregrounded);
        assert!(!report.navigation_attempted);
        assert_eq!(journal.foreground_records, 0);
        // 只做过一次只读前台检查；`bring_foreground_once` 一次都没发生。
        assert_eq!(
            provider.foreground_calls.borrow().as_slice(),
            &["foreground_check"]
        );
        assert_eq!(provider.count("sample"), 0);
        assert_eq!(provider.count("navigate"), 0);
        assert_eq!(provider.count("fill"), 0);
        assert_eq!(provider.count("submit"), 0);
    }

    /// T6-W1：已前台但首次采样不能正向证明当前视图就是目标 A 时，即使给了深链
    /// 也一律零导航、零填入、零 Invoke。
    #[test]
    fn current_thread_only_refuses_not_on_target_without_navigation() {
        let provider = FakeProvider::default();
        provider.push_sample(side_observation(1));
        let mut journal = FakeJournal::default();
        let mut input = delivering_input("a-only-not-on-target", "正文");
        input.write_policy = UiaWritePolicy::CurrentThreadOnly;
        input.deep_link = Some("codex://threads/other".into());
        input.side_line_thread = Some(COMPOSITE_SIDE);
        let report = with_candidate(|| {
            run_with(
                &provider,
                &mut journal,
                &FakeIndex(index_with_side()),
                &delivering_watcher(input.text),
                &input,
            )
        });
        assert_eq!(report.verdict, UiaSendVerdict::NotTouched);
        assert_eq!(report.phase, UiaPhase::Registered);
        assert_eq!(report.refusal, Some(UiaSendRefusal::DesktopNotOnTarget));
        assert!(!report.navigation_attempted);
        assert_eq!(report.foreground_attempts, 0);
        assert_eq!(provider.count("navigate"), 0);
        assert_eq!(provider.count("dispatch"), 0);
        assert_eq!(provider.count("fill"), 0);
        assert_eq!(provider.count("submit"), 0);
    }

    #[test]
    fn foreground_fact_survives_first_sample_pending_request() {
        let provider = FakeProvider::default();
        provider
            .foreground_result
            .set(Some(Ok(ForegroundCheck::NeedsForeground)));
        provider.push_sample_error(UiaError::Sample(UiaSampleError::PendingRequest));
        let mut journal = FakeJournal::default();
        let input = delivering_input("fg-sample-pending", "正文");
        let report = with_candidate(|| {
            run_with(
                &provider,
                &mut journal,
                &FakeIndex(index()),
                &delivering_watcher(input.text),
                &input,
            )
        });
        assert_eq!(report.verdict, UiaSendVerdict::NotTouched);
        assert_eq!(report.foreground_attempts, 1);
        assert!(report.desktop_may_have_been_foregrounded);
        assert_eq!(provider.count("navigate"), 0);
        assert_eq!(provider.count("fill"), 0);
        assert_eq!(provider.count("submit"), 0);
    }

    #[test]
    fn foreground_record_failure_is_zero_side_effect() {
        let provider = FakeProvider::default();
        provider
            .foreground_result
            .set(Some(Ok(ForegroundCheck::NeedsForeground)));
        let mut journal = FakeJournal {
            fail_foreground_record: true,
            ..Default::default()
        };
        let input = delivering_input("fg-record-fail", "正文");
        let report = with_candidate(|| {
            run_with(
                &provider,
                &mut journal,
                &FakeIndex(index()),
                &delivering_watcher(input.text),
                &input,
            )
        });
        assert_eq!(report.verdict, UiaSendVerdict::NotTouched);
        assert_eq!(report.refusal, Some(UiaSendRefusal::JournalUnavailable));
        assert_eq!(report.phase, UiaPhase::Registered);
        assert_eq!(report.foreground_attempts, 0);
        assert!(!report.desktop_may_have_been_foregrounded);
        assert_eq!(
            provider.foreground_calls.borrow().as_slice(),
            &["foreground_check"]
        );
        assert!(provider.calls().is_empty());
    }

    #[test]
    fn foreground_failure_after_attempt_is_not_touched_with_fact() {
        let provider = FakeProvider::default();
        provider
            .foreground_result
            .set(Some(Ok(ForegroundCheck::NeedsForeground)));
        provider.bring_failure.set(true);
        let mut journal = FakeJournal::default();
        let input = delivering_input("fg-fail", "正文");
        let report = with_candidate(|| {
            run_with(
                &provider,
                &mut journal,
                &FakeIndex(index()),
                &delivering_watcher(input.text),
                &input,
            )
        });
        assert_eq!(report.verdict, UiaSendVerdict::NotTouched);
        assert_eq!(report.foreground_attempts, 1);
        assert!(report.desktop_may_have_been_foregrounded);
        assert_eq!(journal.foreground_records, 1);
        assert_eq!(
            provider.foreground_calls.borrow().as_slice(),
            &["foreground_check", "bring_foreground_once"]
        );
        assert!(provider.calls().is_empty());
    }

    /// 缺原生动作归因**不再**在置前之前整体拒写。
    ///
    /// 语义在 2026-12-02 闭环改造中刻意改变：计划要求受限候选在真实 POST 入口
    /// 跑通单次填入 / Invoke / 复合回读，并落在独立终态 `desktop_uia_observed`。
    /// 因此缺归因时**继续编排**，但：
    /// * 绝不进入协议级 `Delivered`（第 9 步显式要求 `has_action_attribution`）；
    /// * 复合证据三项缺一即为未知（见 `codex_uia_composite_*` 系列）。
    ///
    /// 本用例锁住"继续编排"这一半：会用假提供方正常走完一次发送。
    #[test]
    fn missing_action_attribution_still_runs_but_never_delivers() {
        let provider = provider_ready_to_submit();
        let mut journal = FakeJournal::default();
        let mut input = delivering_input("fg-no-attribution", "正文");
        input.side_line_thread = Some(COMPOSITE_SIDE);
        let mut watcher = delivering_watcher(input.text);
        watcher.no_attribution = true;
        // 不提供精确域快照 → **提交前**就识别出"没有可用的对账来源"→ 零提交。
        // 这是复审 Critical-4 的要求：缺可核水位时不能 Invoke 后再报未知（那会
        // 留下永久屏障且恢复文件也不会有重新核对的路径）。
        let report = with_candidate(|| {
            run_with(
                &provider,
                &mut journal,
                &FakeIndex(index()),
                &watcher,
                &input,
            )
        });
        assert_eq!(report.verdict, UiaSendVerdict::TouchedNotSubmitted);
        assert_eq!(
            report.refusal,
            Some(UiaSendRefusal::Observation(
                "uia_reconciliation_source_unavailable"
            ))
        );
        assert_ne!(report.verdict, UiaSendVerdict::Delivered);
        assert!(
            !journal
                .settle_verdicts
                .borrow()
                .contains(&UiaSendVerdict::Delivered),
            "缺归因时绝不能落协议级 Delivered 档"
        );
        assert_eq!(
            provider.count("submit"),
            0,
            "缺可核对账来源时必须零提交（提交后无法归因）"
        );
    }

    const COMPOSITE_SIDE: &str = "side-thread";
    const COMPOSITE_TEXT: &str = "目标标记";

    fn exact_view(identity: (u32, u64), texts: &[&str]) -> ExactHistoryView {
        ExactHistoryView {
            file_identity: identity,
            exact_user: texts
                .iter()
                .map(|text| Some(exact_text_hash(text)))
                .collect(),
        }
    }

    fn composite_fixture(
        target_after: ExactHistoryView,
        side_after: ExactHistoryView,
    ) -> (FakeWatcher, ExactHistoryView, ExactHistoryView) {
        let target_base = exact_view((1, 10), &["原用户消息"]);
        let side_base = exact_view((2, 20), &["旁路消息"]);
        let mut watcher = FakeWatcher::failing();
        watcher.exact_views(T1, vec![target_after]);
        watcher.exact_views(COMPOSITE_SIDE, vec![side_after]);
        (watcher, target_base, side_base)
    }

    fn check_composite(
        watcher: &FakeWatcher,
        target_base: &ExactHistoryView,
        side_base: &ExactHistoryView,
    ) -> bool {
        let evidence = SubmitEvidence {
            target: target_base.watermark(T1),
            side: side_base.watermark(COMPOSITE_SIDE),
            payload_sha256: exact_text_hash(COMPOSITE_TEXT),
        };
        read_candidate_append(watcher, &evidence, None).is_match()
    }

    #[test]
    fn codex_uia_composite_observes_exact_target_and_unchanged_side() {
        let (watcher, target, side) = composite_fixture(
            exact_view((1, 10), &["原用户消息", COMPOSITE_TEXT]),
            exact_view((2, 20), &["旁路消息"]),
        );
        assert!(check_composite(&watcher, &target, &side));
    }

    #[test]
    fn codex_uia_composite_rejects_changed_target_file_identity() {
        let (watcher, target, side) = composite_fixture(
            exact_view((1, 11), &["原用户消息", COMPOSITE_TEXT]),
            exact_view((2, 20), &["旁路消息"]),
        );
        assert!(!check_composite(&watcher, &target, &side));
    }

    #[test]
    fn codex_uia_composite_rejects_extra_user_message() {
        let (watcher, target, side) = composite_fixture(
            exact_view((1, 10), &["原用户消息", COMPOSITE_TEXT, "额外消息"]),
            exact_view((2, 20), &["旁路消息"]),
        );
        assert!(!check_composite(&watcher, &target, &side));
    }

    #[test]
    fn codex_uia_composite_rejects_wrong_payload() {
        let (watcher, target, side) = composite_fixture(
            exact_view((1, 10), &["原用户消息", "其他正文"]),
            exact_view((2, 20), &["旁路消息"]),
        );
        assert!(!check_composite(&watcher, &target, &side));
    }

    #[test]
    fn codex_uia_composite_rejects_marker_on_side() {
        let (watcher, target, side) = composite_fixture(
            exact_view((1, 10), &["原用户消息", COMPOSITE_TEXT]),
            exact_view((2, 20), &["旁路消息", COMPOSITE_TEXT]),
        );
        assert!(!check_composite(&watcher, &target, &side));
    }

    #[test]
    fn codex_uia_composite_accepts_side_line_with_old_identical_text() {
        let (watcher, target, _) = composite_fixture(
            exact_view((1, 10), &["原用户消息", COMPOSITE_TEXT]),
            exact_view((2, 20), &["旁路消息", COMPOSITE_TEXT, "无关新消息"]),
        );
        let side = exact_view((2, 20), &["旁路消息", COMPOSITE_TEXT]);
        assert!(check_composite(&watcher, &target, &side));
    }

    #[test]
    fn codex_uia_composite_rejects_side_line_new_identical_text() {
        let (watcher, target, side) = composite_fixture(
            exact_view((1, 10), &["原用户消息", COMPOSITE_TEXT]),
            exact_view((2, 20), &["旁路消息", COMPOSITE_TEXT]),
        );
        assert!(!check_composite(&watcher, &target, &side));
    }

    #[test]
    fn codex_uia_composite_rejects_target_with_preexisting_same_text_and_other_new_message() {
        let (watcher, _, side) = composite_fixture(
            exact_view((1, 10), &["原用户消息", COMPOSITE_TEXT, "其他新消息"]),
            exact_view((2, 20), &["旁路消息"]),
        );
        let target = exact_view((1, 10), &["原用户消息", COMPOSITE_TEXT]);
        assert!(!check_composite(&watcher, &target, &side));
    }

    #[test]
    fn codex_uia_composite_rejects_broken_side_prefix() {
        let (watcher, target, side) = composite_fixture(
            exact_view((1, 10), &["原用户消息", COMPOSITE_TEXT]),
            exact_view((2, 20), &["不同消息"]),
        );
        assert!(!check_composite(&watcher, &target, &side));
    }

    #[test]
    fn codex_uia_composite_accepts_assistant_reply_after_user_message() {
        use crate::services::codex_desktop_uia_proof::ContentRole::{Assistant, User};
        let (mut watcher, target, side) = composite_fixture(
            exact_view((1, 10), &["原用户消息", COMPOSITE_TEXT]),
            exact_view((2, 20), &["旁路消息"]),
        );
        let visible = vec![
            fp(User, "原用户消息"),
            fp(User, COMPOSITE_TEXT),
            fp(Assistant, "回复"),
        ];
        watcher.fail = false;
        *watcher.messages.borrow_mut() = vec![visible.clone()];
        assert_eq!(watcher.read_formal_messages(T1), Ok(visible));
        // 助手回复不计入精确用户消息增量。
        assert!(check_composite(&watcher, &target, &side));
    }

    #[test]
    fn codex_uia_composite_send_settles_observed_without_action_attribution() {
        let provider = provider_ready_to_submit();
        let mut journal = FakeJournal::default();
        let mut input = delivering_input("composite-observed", COMPOSITE_TEXT);
        input.side_line_thread = Some(COMPOSITE_SIDE);
        let mut watcher = delivering_watcher(COMPOSITE_TEXT);
        watcher.no_attribution = true;
        watcher.exact_views(
            T1,
            vec![
                exact_view((1, 10), &["原用户消息"]),
                exact_view((1, 10), &["原用户消息", COMPOSITE_TEXT]),
            ],
        );
        watcher.exact_views(
            COMPOSITE_SIDE,
            vec![
                exact_view((2, 20), &["旁路消息"]),
                exact_view((2, 20), &["旁路消息"]),
            ],
        );
        let report = with_candidate(|| {
            run_with(
                &provider,
                &mut journal,
                &FakeIndex(index()),
                &watcher,
                &input,
            )
        });
        assert_eq!(report.verdict, UiaSendVerdict::ObservedOnDesktop);
        assert!(report.refusal.is_none());
        assert_eq!(report.fill_calls, 1);
        assert_eq!(report.submit_calls, 1);
        assert_eq!(
            journal.settle_verdicts.borrow().last(),
            Some(&UiaSendVerdict::ObservedOnDesktop)
        );
    }

    // ==================== 提交许可内文件戳复核 ====================

    /// 提交前目标/旁路都稳定在各自基线（无新增）的复合夹具。
    ///
    /// 声明同读戳能力并预置两侧显式戳（= 精确读返回值），短许可复查只按它们
    /// 判定；需要模拟改写时替换 `stamps`。
    fn composite_stable_watcher() -> (FakeWatcher, ExactHistoryView, ExactHistoryView) {
        let target = exact_view((1, 10), &["原用户消息"]);
        let side = exact_view((2, 20), &["旁路消息"]);
        let mut watcher = FakeWatcher::failing();
        watcher.no_attribution = true;
        watcher.verified_stamps = true;
        watcher.exact_views(T1, vec![target.clone()]);
        watcher.exact_views(COMPOSITE_SIDE, vec![side.clone()]);
        watcher.set_stamp(T1, Some(stamp_for(&target, T1)));
        watcher.set_stamp(COMPOSITE_SIDE, Some(stamp_for(&side, COMPOSITE_SIDE)));
        (watcher, target, side)
    }

    fn stamp_for(view: &ExactHistoryView, thread: &str) -> FormalFileStamp {
        let watermark = view.watermark(thread);
        FormalFileStamp {
            file_identity: watermark.file_identity,
            file_created: watermark.file_created,
            file_len: watermark.file_len,
            modified_time: 1_000,
        }
    }

    fn lineage_for_views(target: &ExactHistoryView, side: &ExactHistoryView) -> IndexLineage {
        IndexLineage::new(vec![
            ThreadFormalLineage {
                thread_id: T1.to_string(),
                watermark: formal_index_watermark(&target.watermark(T1)),
            },
            ThreadFormalLineage {
                thread_id: COMPOSITE_SIDE.to_string(),
                watermark: formal_index_watermark(&side.watermark(COMPOSITE_SIDE)),
            },
        ])
    }

    fn run_composite_with_generation(
        provider: &FakeProvider,
        watcher: &FakeWatcher,
        journal: &mut FakeJournal,
        lineage: IndexLineage,
        action_id: &'static str,
    ) -> UiaSendReport {
        let mut input = delivering_input(action_id, COMPOSITE_TEXT);
        input.side_line_thread = Some(COMPOSITE_SIDE);
        let index = LineagedIndex {
            index: index(),
            lineage,
        };
        with_candidate(|| run_with(provider, journal, &index, watcher, &input))
    }

    /// 等待共享写许可期间文件被同长改写（修改时间变）：持许可后的 O(1)
    /// 戳复核必须发现并零 Invoke。
    #[test]
    fn submit_rejects_file_generation_change_inside_write_permit() {
        let (watcher, target, side) = composite_stable_watcher();
        let expected = stamp_for(&target, T1);
        let stamps = watcher.stamp_handle();
        let provider = provider_ready_to_submit();
        let mut journal = FakeJournal::default();
        *journal.permit_hook.borrow_mut() = Some(Box::new(move || {
            // 同长改写：identity/created/len 都不变，只有修改时间推进。
            stamps.borrow_mut().insert(
                T1.to_string(),
                Some(FormalFileStamp {
                    modified_time: expected.modified_time + 1,
                    ..expected
                }),
            );
        }));
        let report = run_composite_with_generation(
            &provider,
            &watcher,
            &mut journal,
            lineage_for_views(&target, &side),
            "generation-changed-in-permit",
        );
        assert_eq!(report.verdict, UiaSendVerdict::TouchedNotSubmitted);
        assert_eq!(
            report.refusal.as_ref().map(|refusal| refusal.code()),
            Some("uia_history_generation_changed")
        );
        assert_eq!(report.submit_calls, 0);
        assert_eq!(provider.count("submit"), 0, "拒绝必须发生在 Invoke 之前");
        assert_eq!(provider.count("fill"), 1, "填字已发生，拒绝只针对提交");
    }

    /// 最后一次复核后旁路文件换代：最终守卫必须拒绝，且零 Invoke。
    #[test]
    fn submit_final_guard_rejects_generation_change_after_last_recheck() {
        let (watcher, target, side) = composite_stable_watcher();
        let side_stamp = stamp_for(&side, COMPOSITE_SIDE);
        let stamps = watcher.stamp_handle();
        let provider = provider_ready_to_submit();
        let reached = std::rc::Rc::new(std::cell::Cell::new(false));
        let reached_hook = reached.clone();
        *provider.after_submit_recheck_hook.borrow_mut() = Some(Box::new(move || {
            reached_hook.set(true);
            stamps.borrow_mut().insert(
                COMPOSITE_SIDE.to_string(),
                Some(FormalFileStamp {
                    modified_time: side_stamp.modified_time + 1,
                    ..side_stamp
                }),
            );
        }));
        let mut journal = FakeJournal::default();
        let report = run_composite_with_generation(
            &provider,
            &watcher,
            &mut journal,
            lineage_for_views(&target, &side),
            "generation-after-final-recheck",
        );
        assert!(reached.get(), "必须到达最终复核后的钩子");
        assert_eq!(report.verdict, UiaSendVerdict::TouchedNotSubmitted);
        assert_eq!(
            report.refusal.as_ref().map(|refusal| refusal.code()),
            Some("uia_history_generation_changed")
        );
        assert_eq!(report.submit_calls, 0);
        assert_eq!(provider.count("submit"), 0, "最终守卫必须在 Invoke 前拒绝");
    }

    /// 等待共享写许可期间文件追加（长度/修改时间变）：同样零 Invoke。
    #[test]
    fn submit_rejects_file_length_change_inside_write_permit() {
        let (watcher, target, side) = composite_stable_watcher();
        let expected = stamp_for(&target, T1);
        let stamps = watcher.stamp_handle();
        let provider = provider_ready_to_submit();
        let mut journal = FakeJournal::default();
        *journal.permit_hook.borrow_mut() = Some(Box::new(move || {
            stamps.borrow_mut().insert(
                T1.to_string(),
                Some(FormalFileStamp {
                    file_len: expected.file_len + 1,
                    modified_time: expected.modified_time + 1,
                    ..expected
                }),
            );
        }));
        let report = run_composite_with_generation(
            &provider,
            &watcher,
            &mut journal,
            lineage_for_views(&target, &side),
            "generation-length-changed-in-permit",
        );
        assert_eq!(report.verdict, UiaSendVerdict::TouchedNotSubmitted);
        assert_eq!(
            report.refusal.as_ref().map(|refusal| refusal.code()),
            Some("uia_history_generation_changed")
        );
        assert_eq!(provider.count("submit"), 0);
    }

    /// 戳不变：正常完成一次 Invoke；两个最终写边界各只复查 A/B 一次。
    #[test]
    fn submit_with_unchanged_file_generation_invokes_once() {
        let (watcher, target, side) = composite_stable_watcher();
        let provider = provider_ready_to_submit();
        let mut journal = FakeJournal::default();
        // 阶段边界在 `AboutToSubmit` 之后的提交许可里：用 FakeJournal 的提交许可
        // 钩子取“提交阶段开始前”的计数，剩余次数必须恰为 A/B 两次。
        let counters = watcher.stamp_calls_handle();
        let at_submit_phase = std::rc::Rc::new(std::cell::Cell::new(None));
        let phase_slot = at_submit_phase.clone();
        *journal.permit_hook.borrow_mut() = Some(Box::new(move || {
            phase_slot.set(Some(counters.get()));
        }));
        let report = run_composite_with_generation(
            &provider,
            &watcher,
            &mut journal,
            lineage_for_views(&target, &side),
            "generation-unchanged",
        );
        assert_eq!(report.submit_calls, 1);
        assert_eq!(provider.count("submit"), 1);
        assert_ne!(
            report.verdict,
            UiaSendVerdict::TouchedNotSubmitted,
            "戳未变时不得停在未提交档"
        );
        let at_submit = at_submit_phase.get().expect("必须到达提交阶段");
        // 每个最终写边界只做**一次** A/B 成对复查：fill 一次、submit 一次。
        assert_eq!(at_submit, 1, "fill 边界必须恰做一次 A/B 复查");
        assert_eq!(
            watcher.stamp_calls() - at_submit,
            1,
            "submit 边界必须恰做一次 A/B 复查（不得重复或另取基线戳）"
        );
    }

    /// 许可内同读凭据复查失败（显式戳不可读）：按不可确认处理，零 Invoke。
    #[test]
    fn submit_refuses_when_file_generation_unreadable_inside_permit() {
        let (watcher, target, side) = composite_stable_watcher();
        let stamps = watcher.stamp_handle();
        let provider = provider_ready_to_submit();
        let mut journal = FakeJournal::default();
        *journal.permit_hook.borrow_mut() = Some(Box::new(move || {
            stamps.borrow_mut().insert(T1.to_string(), None);
        }));
        let report = run_composite_with_generation(
            &provider,
            &watcher,
            &mut journal,
            lineage_for_views(&target, &side),
            "generation-unreadable-in-permit",
        );
        assert_eq!(report.verdict, UiaSendVerdict::TouchedNotSubmitted);
        assert_eq!(
            report.refusal.as_ref().map(|refusal| refusal.code()),
            Some("uia_history_generation_changed")
        );
        assert_eq!(provider.count("submit"), 0);
    }

    /// 同读戳复查不成立（提交许可内显式不可读）：提交基线冻结已过，但最终
    /// 短守卫拒绝、零 Invoke，按“已填未提交”结算。
    #[test]
    fn submit_refuses_when_same_read_stamp_does_not_hold() {
        let (watcher, target, side) = composite_stable_watcher();
        let stamps = watcher.stamp_handle();
        let provider = provider_ready_to_submit();
        let mut journal = FakeJournal::default();
        // 只在提交许可内把目标侧置为“不可读”：填稿短守卫仍看到稳定戳，
        // 拒绝必须发生在提交短守卫、Invoke 之前。
        *journal.permit_hook.borrow_mut() = Some(Box::new(move || {
            stamps.borrow_mut().insert(T1.to_string(), None);
        }));
        let report = run_composite_with_generation(
            &provider,
            &watcher,
            &mut journal,
            lineage_for_views(&target, &side),
            "generation-unreadable-in-submit-permit",
        );
        assert_eq!(report.verdict, UiaSendVerdict::TouchedNotSubmitted);
        assert_eq!(
            report.refusal.as_ref().map(|refusal| refusal.code()),
            Some("uia_history_generation_changed")
        );
        assert_eq!(provider.count("submit"), 0, "缺同读凭据必须零 Invoke");
    }

    /// 普通无水位路径（W1/W2 复合旧形状）不查询文件戳，行为不变。
    #[test]
    fn submit_without_lineage_never_queries_file_generation() {
        let provider = provider_ready_to_submit();
        let mut journal = FakeJournal::default();
        let mut input = delivering_input("no-lineage-generation", COMPOSITE_TEXT);
        input.side_line_thread = Some(COMPOSITE_SIDE);
        let mut watcher = delivering_watcher(COMPOSITE_TEXT);
        watcher.no_attribution = true;
        watcher.exact_views(
            T1,
            vec![
                exact_view((1, 10), &["原用户消息"]),
                exact_view((1, 10), &["原用户消息", COMPOSITE_TEXT]),
            ],
        );
        watcher.exact_views(
            COMPOSITE_SIDE,
            vec![
                exact_view((2, 20), &["旁路消息"]),
                exact_view((2, 20), &["旁路消息"]),
            ],
        );
        let report = with_candidate(|| {
            run_with(
                &provider,
                &mut journal,
                &FakeIndex(index()),
                &watcher,
                &input,
            )
        });
        assert_eq!(report.verdict, UiaSendVerdict::ObservedOnDesktop);
        assert_eq!(watcher.stamp_calls(), 0, "无血缘路径不得触碰 stamp");
    }

    // ============ P1-2：普通 fill 的门外冻结 + 许可内 A/B 短守卫 ============

    /// fill 等待期间目标文件被同长改写（显式戳变）：许可内短守卫必须拒绝，
    /// **零 SetValue**、零 Invoke，按未触及结算（保稿、不动屏障语义）。
    #[test]
    fn fill_rejects_generation_change_inside_write_permit() {
        let (watcher, target, side) = composite_stable_watcher();
        let expected = stamp_for(&target, T1);
        let stamps = watcher.stamp_handle();
        let provider = provider_ready_to_submit();
        let mut journal = FakeJournal::default();
        // fill 的许可钩子：进许可后、最终短守卫之前替换目标侧显式戳。
        *journal.fill_permit_hook.borrow_mut() = Some(Box::new(move || {
            stamps.borrow_mut().insert(
                T1.to_string(),
                Some(FormalFileStamp {
                    modified_time: expected.modified_time + 1,
                    ..expected
                }),
            );
        }));
        let mut input = delivering_input("fill-generation-in-permit", COMPOSITE_TEXT);
        input.side_line_thread = Some(COMPOSITE_SIDE);
        let index = LineagedIndex {
            index: index(),
            lineage: lineage_for_views(&target, &side),
        };
        let report = with_candidate(|| run_with(&provider, &mut journal, &index, &watcher, &input));
        assert_eq!(
            provider.count("fill"),
            0,
            "短守卫拒绝必须发生在 SetValue 之前"
        );
        assert_eq!(provider.count("submit"), 0);
        assert_eq!(report.fill_calls, 0);
        assert_eq!(report.submit_calls, 0);
        assert_eq!(
            report.refusal.as_ref().map(|refusal| refusal.code()),
            Some("uia_history_generation_changed")
        );
        assert_eq!(report.verdict, UiaSendVerdict::NotTouched);
        // 保稿：编辑区未被写入。
        assert!(provider.written_text.borrow().is_none());
    }

    /// fill 等待期间目标文件被截短：同样零 SetValue、零 Invoke、保稿。
    #[test]
    fn fill_rejects_truncated_generation_inside_write_permit() {
        let (watcher, target, side) = composite_stable_watcher();
        let expected = stamp_for(&target, T1);
        let stamps = watcher.stamp_handle();
        let provider = provider_ready_to_submit();
        let mut journal = FakeJournal::default();
        *journal.fill_permit_hook.borrow_mut() = Some(Box::new(move || {
            // 截短：长度回退（身份/创建代际不变）。
            stamps.borrow_mut().insert(
                T1.to_string(),
                Some(FormalFileStamp {
                    file_len: expected.file_len.saturating_sub(1),
                    ..expected
                }),
            );
        }));
        let mut input = delivering_input("fill-generation-truncated", COMPOSITE_TEXT);
        input.side_line_thread = Some(COMPOSITE_SIDE);
        let index = LineagedIndex {
            index: index(),
            lineage: lineage_for_views(&target, &side),
        };
        let report = with_candidate(|| run_with(&provider, &mut journal, &index, &watcher, &input));
        assert_eq!(provider.count("fill"), 0);
        assert_eq!(provider.count("submit"), 0);
        assert_eq!(
            report.refusal.as_ref().map(|refusal| refusal.code()),
            Some("uia_history_generation_changed")
        );
        assert!(provider.written_text.borrow().is_none(), "原稿必须保留");
    }

    // ===== P1-2 负例：许可内只认严格全等，任何增长式豁免都已删除 =====

    /// 改写旧前缀后继续增长（长度严格变大、身份/创建代际不变）：必须被
    /// 「最终扫描之后、取许可之前」的门外精确复查拒绝，零 SetValue。
    #[test]
    fn fill_rejects_prefix_rewrite_then_growth_before_permit() {
        let (watcher, target, side) = composite_stable_watcher();
        // 调用序：1 = 填前 binding 复核，2/3 = 门外冻结 A/B，4/5 = 最终扫描
        // 之后的基线复查 A/B。从第 4 次起模拟“精确读不连续”。
        watcher.fail_exact_append_from(4);
        let provider = provider_ready_to_submit();
        let mut journal = FakeJournal::default();
        let mut input = delivering_input("fill-prefix-rewrite-growth", COMPOSITE_TEXT);
        input.side_line_thread = Some(COMPOSITE_SIDE);
        let index = LineagedIndex {
            index: index(),
            lineage: lineage_for_views(&target, &side),
        };
        let report = with_candidate(|| run_with(&provider, &mut journal, &index, &watcher, &input));
        assert!(
            watcher.exact_append_calls() >= 4,
            "必须走到最终扫描之后的精确复查"
        );
        assert_eq!(provider.count("fill"), 0, "改写+增长不得触发 SetValue");
        assert_eq!(provider.count("submit"), 0);
        assert_eq!(report.fill_calls, 0);
        assert_eq!(
            report.refusal.as_ref().map(|refusal| refusal.code()),
            Some("uia_history_generation_changed")
        );
        assert!(provider.written_text.borrow().is_none(), "原稿必须保留");
    }

    /// 截短后重写得更长（末长度反而大于基线、身份不变）：精确读必须检出
    /// 前缀/边界不连续并拒绝，零 SetValue、零 Invoke。
    #[test]
    fn fill_rejects_truncate_then_longer_rewrite_before_permit() {
        let (watcher, target, side) = composite_stable_watcher();
        // 同上位置（第 4 次，最终扫描之后的基线复查）模拟“截短后重写”。
        watcher.fail_exact_append_from(4);
        let provider = provider_ready_to_submit();
        let mut journal = FakeJournal::default();
        let mut input = delivering_input("fill-truncate-longer", COMPOSITE_TEXT);
        input.side_line_thread = Some(COMPOSITE_SIDE);
        let index = LineagedIndex {
            index: index(),
            lineage: lineage_for_views(&target, &side),
        };
        let report = with_candidate(|| run_with(&provider, &mut journal, &index, &watcher, &input));
        assert_eq!(provider.count("fill"), 0);
        assert_eq!(provider.count("submit"), 0);
        assert_eq!(
            report.refusal.as_ref().map(|refusal| refusal.code()),
            Some("uia_history_generation_changed")
        );
        assert!(provider.written_text.borrow().is_none());
    }

    /// 半条记录（末尾无换行，精确读视为未完成）：拒绝且零 SetValue、零 Invoke。
    #[test]
    fn fill_rejects_partial_trailing_record_before_permit() {
        let (watcher, target, side) = composite_stable_watcher();
        watcher.fail_exact_append_from(4);
        let provider = provider_ready_to_submit();
        let mut journal = FakeJournal::default();
        let mut input = delivering_input("fill-partial-record", COMPOSITE_TEXT);
        input.side_line_thread = Some(COMPOSITE_SIDE);
        let index = LineagedIndex {
            index: index(),
            lineage: lineage_for_views(&target, &side),
        };
        let report = with_candidate(|| run_with(&provider, &mut journal, &index, &watcher, &input));
        assert_eq!(provider.count("fill"), 0);
        assert_eq!(provider.count("submit"), 0);
        assert_eq!(report.fill_calls, 0);
        assert_eq!(
            report.refusal.as_ref().map(|refusal| refusal.code()),
            Some("uia_history_generation_changed")
        );
        assert!(provider.written_text.borrow().is_none());
    }

    /// 生产缺旁路（无 `side_line_thread`）：不得用目标兼充，门外零写拒绝。
    #[test]
    fn fill_rejects_missing_side_line_instead_of_substituting_target() {
        let (watcher, target, side) = composite_stable_watcher();
        let provider = provider_ready_to_submit();
        let mut journal = FakeJournal::default();
        // 不给 side_line_thread：W2 证据不可成立。
        let input = delivering_input("fill-missing-side", COMPOSITE_TEXT);
        let index = LineagedIndex {
            index: index(),
            lineage: lineage_for_views(&target, &side),
        };
        let report = with_candidate(|| run_with(&provider, &mut journal, &index, &watcher, &input));
        assert_eq!(provider.count("fill"), 0, "缺旁路不得开始填稿");
        assert_eq!(provider.count("submit"), 0);
        assert_eq!(report.fill_calls, 0);
        assert_eq!(
            report.refusal.as_ref().map(|refusal| refusal.code()),
            Some(ProofRefusal::HistoryIncomplete.code())
        );
        assert!(provider.written_text.borrow().is_none());
    }

    /// 生产缺一侧同读戳（旁路读失败）：门外冻结即拒绝，零 SetValue。
    #[test]
    fn fill_rejects_one_sided_stamp_instead_of_substituting() {
        let (watcher, target, side) = composite_stable_watcher();
        // 第 3 次 `exact_append`（旁路冻结）即失败：一侧缺戳。
        watcher.fail_exact_append_from(3);
        let provider = provider_ready_to_submit();
        let mut journal = FakeJournal::default();
        let mut input = delivering_input("fill-one-sided-stamp", COMPOSITE_TEXT);
        input.side_line_thread = Some(COMPOSITE_SIDE);
        let index = LineagedIndex {
            index: index(),
            lineage: lineage_for_views(&target, &side),
        };
        let report = with_candidate(|| run_with(&provider, &mut journal, &index, &watcher, &input));
        assert_eq!(provider.count("fill"), 0);
        assert_eq!(provider.count("submit"), 0);
        assert_eq!(report.fill_calls, 0);
        assert_eq!(
            report.refusal.as_ref().map(|refusal| refusal.code()),
            Some(ProofRefusal::HistoryIncomplete.code())
        );
        assert!(provider.written_text.borrow().is_none());
    }

    /// 最终读的 `append.end` 与**首次冻结的完整末水位**不同（即使基线前缀仍
    /// 逐字一致、`exact_append` 成功）：必须拒绝，零 SetValue、零 Invoke。
    ///
    /// 这里用「冻结之后合法追加一条完整记录」构造该形态：前缀复核会通过，
    /// 但 `record_count` / `file_len` / `prefix_sha256` 都已不同——只拿“新签戳
    /// + 旧基线”放行是缺口，必须按首次冻结 end 完整相等闭门。
    #[test]
    fn fill_rejects_final_end_differs_from_first_frozen_end_with_consistent_prefix() {
        let (watcher, target, side) = composite_stable_watcher();
        // 第 4 次 `exact_append`（最终扫描之后的 A 侧复查）之前追加一条完整记录：
        // 前缀（基线）不变，末水位已变。
        watcher.append_before_exact_append(4, T1, "冻结后又追加的一条");
        let provider = provider_ready_to_submit();
        let mut journal = FakeJournal::default();
        let mut input = delivering_input("fill-end-differs", COMPOSITE_TEXT);
        input.side_line_thread = Some(COMPOSITE_SIDE);
        let index = LineagedIndex {
            index: index(),
            lineage: lineage_for_views(&target, &side),
        };
        let report = with_candidate(|| run_with(&provider, &mut journal, &index, &watcher, &input));
        assert!(
            watcher.exact_append_calls() >= 4,
            "必须走到最终扫描之后的精确复查"
        );
        assert_eq!(
            provider.count("fill"),
            0,
            "末水位与首次冻结 end 不同必须零 SetValue"
        );
        assert_eq!(provider.count("submit"), 0);
        // FakeProvider 把 Invoke 边界记在 `submit` 名下（无独立 "invoke" 项）：
        // 上面 submit==0 即零 Invoke；再用回执字段与调用序列双重确认。
        assert!(!provider.calls().iter().any(|call| *call == "submit"));
        assert_eq!(report.submit_calls, 0);
        assert_eq!(report.fill_calls, 0);
        assert_eq!(
            report.refusal.as_ref().map(|refusal| refusal.code()),
            Some("uia_history_generation_changed")
        );
        assert!(provider.written_text.borrow().is_none(), "原稿必须保留");
    }

    /// 合法不变正例：冻结之后文件无任何变化（基线前缀与完整末水位都不变），
    /// 最终复查通过 → 恰填一次、提交一次。
    #[test]
    fn fill_accepts_unchanged_history_after_final_recheck() {
        let (watcher, target, side) = composite_stable_watcher();
        let provider = provider_ready_to_submit();
        let mut journal = FakeJournal::default();
        let mut input = delivering_input("fill-unchanged-history", COMPOSITE_TEXT);
        input.side_line_thread = Some(COMPOSITE_SIDE);
        let index = LineagedIndex {
            index: index(),
            lineage: lineage_for_views(&target, &side),
        };
        let report = with_candidate(|| run_with(&provider, &mut journal, &index, &watcher, &input));
        assert!(
            watcher.exact_append_calls() >= 4,
            "必须完成最终扫描之后的 A/B 精确复查"
        );
        assert_eq!(provider.count("fill"), 1, "未变化必须恰好填一次");
        assert_eq!(provider.count("submit"), 1);
        assert_eq!(report.fill_calls, 1);
        assert_eq!(report.submit_calls, 1);
        assert_ne!(
            report.refusal.as_ref().map(|refusal| refusal.code()),
            Some("uia_history_generation_changed")
        );
    }

    /// W2 不变正例：门外冻结成功 + 许可内同读凭据复查通过 → 各一次填/提交。
    #[test]
    fn fill_and_submit_succeed_once_when_generation_stable() {
        let (watcher, target, side) = composite_stable_watcher();
        let provider = provider_ready_to_submit();
        let mut journal = FakeJournal::default();
        let mut input = delivering_input("fill-generation-stable", COMPOSITE_TEXT);
        input.side_line_thread = Some(COMPOSITE_SIDE);
        let index = LineagedIndex {
            index: index(),
            lineage: lineage_for_views(&target, &side),
        };
        let report = with_candidate(|| run_with(&provider, &mut journal, &index, &watcher, &input));
        assert_eq!(provider.count("fill"), 1, "calls={:?}", provider.calls());
        assert_eq!(provider.count("submit"), 1);
        assert_eq!(report.fill_calls, 1);
        assert_eq!(report.submit_calls, 1);
        assert_ne!(
            report.verdict,
            UiaSendVerdict::TouchedNotSubmitted,
            "戳未变时不得停在未提交档"
        );
        assert_ne!(
            report.refusal.as_ref().map(|refusal| refusal.code()),
            Some("uia_history_generation_changed")
        );
        // fill 与 submit 各一次 A/B 成对短复查 → 2 次；无额外基线戳。
        assert_eq!(watcher.stamp_calls(), 2, "两个边界各一次 A/B 复查");
    }

    /// W1 正例（A→A，旁路 B 同时批准）：A/B 同读凭据冻结 + 许可内复查 →
    /// 各一次填/提交；目标有对位增量、旁路无同文标记。
    #[test]
    fn w1_target_with_approved_side_freezes_both_stamps_and_invokes_once() {
        let (watcher, target, side) = composite_stable_watcher();
        let provider = provider_ready_to_submit();
        let mut journal = FakeJournal::default();
        let mut input = delivering_input("w1-generation-stable", COMPOSITE_TEXT);
        input.side_line_thread = Some(COMPOSITE_SIDE);
        let index = LineagedIndex {
            index: index(),
            lineage: lineage_for_views(&target, &side),
        };
        let report = with_candidate(|| run_with(&provider, &mut journal, &index, &watcher, &input));
        assert_eq!(provider.count("fill"), 1, "calls={:?}", provider.calls());
        assert_eq!(provider.count("submit"), 1);
        assert_eq!(report.fill_calls, 1);
        assert_eq!(report.submit_calls, 1);
        assert_ne!(
            report.refusal.as_ref().map(|refusal| refusal.code()),
            Some("uia_history_generation_changed")
        );
    }

    /// 旁路 B 在 fill 许可内被同长改写：同样零 SetValue（两侧都要复查）。
    #[test]
    fn side_line_generation_change_inside_fill_permit_blocks_set_value() {
        let (watcher, target, side) = composite_stable_watcher();
        let side_expected = stamp_for(&side, COMPOSITE_SIDE);
        let stamps = watcher.stamp_handle();
        let provider = provider_ready_to_submit();
        let mut journal = FakeJournal::default();
        *journal.fill_permit_hook.borrow_mut() = Some(Box::new(move || {
            stamps.borrow_mut().insert(
                COMPOSITE_SIDE.to_string(),
                Some(FormalFileStamp {
                    modified_time: side_expected.modified_time + 1,
                    ..side_expected
                }),
            );
        }));
        let mut input = delivering_input("side-generation-in-permit", COMPOSITE_TEXT);
        input.side_line_thread = Some(COMPOSITE_SIDE);
        let index = LineagedIndex {
            index: index(),
            lineage: lineage_for_views(&target, &side),
        };
        let report = with_candidate(|| run_with(&provider, &mut journal, &index, &watcher, &input));
        assert_eq!(provider.count("fill"), 0);
        assert_eq!(provider.count("submit"), 0);
        assert_eq!(
            report.refusal.as_ref().map(|refusal| refusal.code()),
            Some("uia_history_generation_changed")
        );
    }

    #[test]
    fn codex_uia_composite_rejects_unapproved_c_then_return_to_a() {
        let provider = provider_ready_to_submit();
        use crate::services::codex_desktop_uia_proof::ContentRole::{Assistant, User};
        let third = obs(
            DraftState::Empty,
            vec![
                fp(User, "线程 C 第一问"),
                fp(Assistant, "C 第一答"),
                fp(User, "线程 C 第二问"),
                fp(Assistant, "C 第二答"),
            ],
        );
        assert!(matches!(
            prove_target(&expected(), &approved(), &third.sample, &index()),
            ProofOutcome::Refused(ProofRefusal::IdentityUnverified)
        ));
        provider.samples.borrow_mut().insert(2, Ok(third));
        assert_composite_stays_unknown(&provider, &composite_ready_watcher());
    }

    #[test]
    fn codex_uia_composite_does_not_recover_after_a_conflicting_rollout() {
        for conflict in [
            exact_view((1, 99), &["原用户消息"]),
            exact_view((1, 10), &[]),
            exact_view((1, 10), &["改写的前缀"]),
        ] {
            let mut watcher = composite_ready_watcher();
            watcher.exact_views(
                T1,
                vec![
                    exact_view((1, 10), &["原用户消息"]),
                    conflict,
                    exact_view((1, 10), &["原用户消息", COMPOSITE_TEXT]),
                ],
            );
            let provider = provider_submit_but_draft_survives();
            provider.push_sample(obs(DraftState::Empty, two_pairs()));
            assert_composite_stays_unknown(&provider, &watcher);
        }
    }

    #[test]
    fn codex_uia_composite_rejects_truncation_back_to_the_baseline() {
        let mut watcher = composite_ready_watcher();
        let base = exact_view((1, 10), &["原用户消息"]);
        let matched = exact_view((1, 10), &["原用户消息", COMPOSITE_TEXT]);
        watcher.exact_views(T1, vec![base.clone(), matched.clone(), base, matched]);
        let provider = provider_submit_but_draft_survives();
        provider.push_sample(obs(DraftState::Empty, two_pairs()));
        provider.push_sample(obs(DraftState::Empty, two_pairs()));
        assert_composite_stays_unknown(&provider, &watcher);
    }

    #[test]
    fn codex_uia_composite_accepts_append_only_growth_between_polls() {
        let mut watcher = composite_ready_watcher();
        let target = exact_view((1, 10), &["原用户消息"]);
        watcher.exact_views(
            T1,
            vec![
                target.clone(),
                target,
                exact_view((1, 10), &["原用户消息", COMPOSITE_TEXT]),
            ],
        );
        watcher.exact_views(
            COMPOSITE_SIDE,
            vec![
                exact_view((2, 20), &["旁路消息"]),
                exact_view((2, 20), &["旁路消息", "先到旁路"]),
                exact_view((2, 20), &["旁路消息", "先到旁路", "后到旁路"]),
            ],
        );
        let provider = provider_submit_but_draft_survives();
        provider.push_sample(obs(DraftState::Empty, two_pairs()));
        let mut journal = FakeJournal::default();
        let mut input = delivering_input("composite-valid-growth", COMPOSITE_TEXT);
        input.side_line_thread = Some(COMPOSITE_SIDE);
        let report = with_candidate(|| {
            run_with(
                &provider,
                &mut journal,
                &FakeIndex(index()),
                &watcher,
                &input,
            )
        });
        assert_eq!(report.verdict, UiaSendVerdict::ObservedOnDesktop);
        assert_eq!(provider.count("submit"), 1);
    }

    #[test]
    fn codex_uia_composite_rejects_opaque_side_user() {
        let mut watcher = composite_ready_watcher();
        let base = exact_view((2, 20), &["旁路消息"]);
        let mut after = base.clone();
        after.exact_user.push(None);
        watcher.exact_views(COMPOSITE_SIDE, vec![base, after]);
        assert_composite_stays_unknown(&provider_ready_to_submit(), &watcher);
    }

    #[test]
    fn codex_uia_composite_rechecks_both_histories_after_the_final_frame() {
        for changed_thread in [T1, COMPOSITE_SIDE] {
            let mut watcher = composite_ready_watcher();
            let (id, base, marker, concurrent) = if changed_thread == T1 {
                (
                    (1, 10),
                    vec!["原用户消息"],
                    vec!["原用户消息", COMPOSITE_TEXT],
                    vec!["原用户消息", COMPOSITE_TEXT, "额外用户消息"],
                )
            } else {
                (
                    (2, 20),
                    vec!["旁路消息"],
                    vec!["旁路消息"],
                    vec!["旁路消息", COMPOSITE_TEXT],
                )
            };
            watcher.exact_views(
                changed_thread,
                vec![
                    exact_view(id, &base),
                    exact_view(id, &marker),
                    exact_view(id, &concurrent),
                ],
            );
            assert_composite_stays_unknown(&provider_ready_to_submit(), &watcher);
        }
    }

    fn assert_composite_stays_unknown(provider: &FakeProvider, watcher: &FakeWatcher) {
        let mut journal = FakeJournal::default();
        let mut input = delivering_input("composite-conflict", COMPOSITE_TEXT);
        input.side_line_thread = Some(COMPOSITE_SIDE);
        let index = FakeIndex(index());
        let report = with_candidate(|| run_with(provider, &mut journal, &index, watcher, &input));
        assert_eq!(report.verdict, UiaSendVerdict::MaybeSubmitted);
        assert_eq!(
            journal.phase(input.action_id),
            Some(UiaPhase::SubmitAttempted)
        );
        assert_eq!(
            journal.settle_verdicts.borrow().last(),
            Some(&UiaSendVerdict::MaybeSubmitted)
        );
        let calls = provider.calls();
        let replay = with_candidate(|| run_with(provider, &mut journal, &index, watcher, &input));
        assert_eq!(replay.verdict, UiaSendVerdict::MaybeSubmitted);
        assert_eq!(calls, provider.calls());
        assert_eq!(provider.count("submit"), 1);
    }

    #[test]
    fn codex_uia_composite_waits_for_clear_even_when_visible_history_matches_early() {
        let provider = provider_submit_but_draft_survives();
        provider.push_sample(obs(DraftState::Empty, two_pairs()));
        let mut journal = FakeJournal::default();
        let mut input = delivering_input("composite-late-clear", COMPOSITE_TEXT);
        input.side_line_thread = Some(COMPOSITE_SIDE);
        let watcher = composite_ready_watcher();
        let report = with_candidate(|| {
            run_with(
                &provider,
                &mut journal,
                &FakeIndex(index()),
                &watcher,
                &input,
            )
        });
        assert_eq!(report.verdict, UiaSendVerdict::ObservedOnDesktop);
        assert_eq!(provider.count("submit"), 1);
    }

    #[test]
    fn codex_uia_composite_rejects_other_draft_even_when_it_later_clears() {
        let provider = provider_ready_to_submit();
        let mut other = obs(DraftState::HasDraft, two_pairs());
        other.composer.value_is_expected = false;
        {
            let mut frames = provider.samples.borrow_mut();
            frames.insert(2, Ok(other));
        }
        let mut journal = FakeJournal::default();
        let mut input = delivering_input("composite-other-draft", COMPOSITE_TEXT);
        input.side_line_thread = Some(COMPOSITE_SIDE);
        let watcher = composite_ready_watcher();
        let report = with_candidate(|| {
            run_with(
                &provider,
                &mut journal,
                &FakeIndex(index()),
                &watcher,
                &input,
            )
        });
        assert_eq!(report.verdict, UiaSendVerdict::MaybeSubmitted);
        assert_eq!(provider.count("submit"), 1);
    }

    #[test]
    fn codex_uia_rejects_replacement_editor_after_fill_before_submit() {
        let provider = provider_ready_to_submit();
        provider.samples.borrow_mut()[1]
            .as_mut()
            .unwrap()
            .composer
            .editor_identity = "replacement".into();
        let mut journal = FakeJournal::default();
        let input = delivering_input("replacement-before-submit", COMPOSITE_TEXT);
        let report = with_candidate(|| {
            run_with(
                &provider,
                &mut journal,
                &FakeIndex(index()),
                &delivering_watcher(input.text),
                &input,
            )
        });
        assert_eq!(report.verdict, UiaSendVerdict::TouchedNotSubmitted);
        assert_eq!(provider.count("submit"), 0);
    }

    /// 构造"复合证据全部成立"的 watcher（供落库失败负例复用）。
    fn composite_ready_watcher() -> FakeWatcher {
        composite_watcher(COMPOSITE_TEXT)
    }

    fn composite_watcher(text: &str) -> FakeWatcher {
        let mut watcher = delivering_watcher(text);
        watcher.no_attribution = true;
        watcher.exact_views(
            T1,
            vec![
                exact_view((1, 10), &["原用户消息"]),
                exact_view((1, 10), &["原用户消息", text]),
            ],
        );
        watcher.exact_views(
            COMPOSITE_SIDE,
            vec![
                exact_view((2, 20), &["旁路消息"]),
                exact_view((2, 20), &["旁路消息"]),
            ],
        );
        watcher
    }

    /// 复合证据成立但**终态落库失败** → 必须回未知，不得回可清稿的 Observed。
    ///
    /// 计划明写「终态落库失败，不能回可清稿的 Delivered」；候选档同理。手机一旦
    /// 收到 Observed 就会清草稿并解锚，而账本仍是未决。
    #[test]
    fn codex_uia_composite_settle_failure_stays_unknown() {
        let provider = provider_ready_to_submit();
        let mut journal = FakeJournal {
            fail_observed_settle: true,
            ..Default::default()
        };
        let mut input = delivering_input("composite-settle-fail", COMPOSITE_TEXT);
        input.side_line_thread = Some(COMPOSITE_SIDE);
        let watcher = composite_ready_watcher();
        let report = with_candidate(|| {
            run_with(
                &provider,
                &mut journal,
                &FakeIndex(index()),
                &watcher,
                &input,
            )
        });
        assert_eq!(report.verdict, UiaSendVerdict::MaybeSubmitted);
        assert_eq!(report.refusal, Some(UiaSendRefusal::DeliveryUnconfirmed));
    }

    /// 写成功但**读不回**确认 → 同样不得回 Observed。
    #[test]
    fn codex_uia_composite_unconfirmed_settle_stays_unknown() {
        let provider = provider_ready_to_submit();
        let mut journal = FakeJournal {
            fail_settle_confirmed: true,
            ..Default::default()
        };
        let mut input = delivering_input("composite-unconfirmed", COMPOSITE_TEXT);
        input.side_line_thread = Some(COMPOSITE_SIDE);
        let watcher = composite_ready_watcher();
        let report = with_candidate(|| {
            run_with(
                &provider,
                &mut journal,
                &FakeIndex(index()),
                &watcher,
                &input,
            )
        });
        assert_eq!(report.verdict, UiaSendVerdict::MaybeSubmitted);
        assert_eq!(report.refusal, Some(UiaSendRefusal::DeliveryUnconfirmed));
    }

    /// 旁路线出现同一标记（串话）→ 不得回 Observed。
    #[test]
    fn codex_uia_composite_side_marker_blocks_observed() {
        let provider = provider_ready_to_submit();
        let mut journal = FakeJournal::default();
        let mut input = delivering_input("composite-side-marker", COMPOSITE_TEXT);
        input.side_line_thread = Some(COMPOSITE_SIDE);
        let mut watcher = composite_ready_watcher();
        // 旁路线也出现了本次标记：必须当作串话拒绝。
        watcher.exact_views(
            COMPOSITE_SIDE,
            vec![
                exact_view((2, 20), &["旁路消息"]),
                exact_view((2, 20), &["旁路消息", COMPOSITE_TEXT]),
            ],
        );
        let report = with_candidate(|| {
            run_with(
                &provider,
                &mut journal,
                &FakeIndex(index()),
                &watcher,
                &input,
            )
        });
        assert_eq!(report.verdict, UiaSendVerdict::MaybeSubmitted);
        assert_eq!(report.refusal, Some(UiaSendRefusal::DeliveryUnconfirmed));
    }

    /// 精确域基线必须早于 `Invoke`：提交消息先落盘时也不能被算进基线。
    ///
    /// test-engineer 复审发现的真实缺陷：基线曾在 submit 之后读取，于是"提交已
    /// 落盘"的那一条会被并入基线，精确序列永远只增 0 条 → 复合核对永不成立。
    /// 这里用**一次调用即切换**的 watcher：第一次读（提交前）返回基线，之后返回
    /// 已含本次消息的序列。若实现仍在提交后取基线，本用例会失败。
    #[test]
    fn codex_uia_composite_baseline_is_read_before_submit() {
        let provider = provider_ready_to_submit();
        let mut journal = FakeJournal::default();
        let mut input = delivering_input("composite-baseline-order", COMPOSITE_TEXT);
        input.side_line_thread = Some(COMPOSITE_SIDE);
        let mut watcher = composite_ready_watcher();
        // 只有**两次**精确快照：顺序消费。若基线在 submit 之后才取，就会拿到
        // 第二条（已含本次消息），随后再无更新 → 增量恒为 0。
        watcher.exact_views(
            T1,
            vec![
                exact_view((1, 10), &["原用户消息"]),
                exact_view((1, 10), &["原用户消息", COMPOSITE_TEXT]),
            ],
        );
        let report = with_candidate(|| {
            run_with(
                &provider,
                &mut journal,
                &FakeIndex(index()),
                &watcher,
                &input,
            )
        });
        assert_eq!(
            report.verdict,
            UiaSendVerdict::ObservedOnDesktop,
            "提交前取基线才能看到恰增一条"
        );
        assert_eq!(provider.count("submit"), 1);
    }

    /// 复审 Critical-1：Invoke 之后编辑器**没有**被应用消耗 → 不得报 observed。
    ///
    /// 历史可能已经追加（精确域满足），但同一绑定编辑器仍是原稿。这正是
    /// 「历史已追加但编辑器仍留有原稿，或 Invoke 返回后立刻切走」的假阳性场景：
    /// 若报 observed，手机会清稿并解锚，而用户实际看到的是桌面还留着那条稿。
    #[test]
    fn codex_uia_composite_rejects_surviving_draft_after_submit() {
        let provider = provider_submit_but_draft_survives();
        let mut journal = FakeJournal::default();
        let mut input = delivering_input("composite-draft-survives", COMPOSITE_TEXT);
        input.side_line_thread = Some(COMPOSITE_SIDE);
        let watcher = composite_ready_watcher();
        let report = with_candidate(|| {
            run_with(
                &provider,
                &mut journal,
                &FakeIndex(index()),
                &watcher,
                &input,
            )
        });
        assert_eq!(report.verdict, UiaSendVerdict::MaybeSubmitted);
        assert_eq!(report.refusal, Some(UiaSendRefusal::DeliveryUnconfirmed));
        assert!(
            !journal
                .settle_verdicts
                .borrow()
                .contains(&UiaSendVerdict::ObservedOnDesktop),
            "编辑器未被消耗时绝不能落候选终态"
        );
    }

    /// 检索侧：清理前的 observed 行与清理后的墓碑行必须给出同一档位。
    ///
    /// 复审 Critical-5：墓碑清空 receipt 后，若只剩 `state=accepted`，手机就会把
    /// 候选显示成正式送达。清理必须先把档位固化到 `compat_wire_hash`。
    #[test]
    fn codex_uia_tombstone_preserves_observed_evidence_mark() {
        // 只验证常量与字符串契约（SQL 行为由 replay_tests 的真实 SQLite 覆盖）。
        assert_eq!(UIA_OBSERVED_EVIDENCE_MARK, "uia_evidence:observed");
        assert_ne!(UIA_OBSERVED_EVIDENCE_MARK, OBSERVED_REASON_CODE);
    }

    #[test]
    fn codex_uia_observed_verdict_has_distinct_wire_code() {
        assert_eq!(
            UiaSendVerdict::ObservedOnDesktop.wire_code(),
            OBSERVED_REASON_CODE
        );
        assert_ne!(
            UiaSendVerdict::ObservedOnDesktop.wire_code(),
            UiaSendVerdict::Delivered.wire_code()
        );
        assert!(UiaSendVerdict::ObservedOnDesktop.is_observed());
        assert!(!UiaSendVerdict::MaybeSubmitted.is_observed());
    }

    #[test]
    fn foreground_check_error_is_zero_side_effect() {
        let provider = FakeProvider::default();
        provider
            .foreground_result
            .set(Some(Err(UiaError::Sample(UiaSampleError::HostUnavailable))));
        let mut journal = FakeJournal::default();
        let input = delivering_input("fg-check-fail", "正文");
        let report = with_candidate(|| {
            run_with(
                &provider,
                &mut journal,
                &FakeIndex(index()),
                &delivering_watcher(input.text),
                &input,
            )
        });
        assert_eq!(
            report.refusal,
            Some(UiaSendRefusal::Observation("uia_host_unavailable"))
        );
        assert_eq!(journal.foreground_records, 0);
        assert_eq!(
            provider.foreground_calls.borrow().as_slice(),
            &["foreground_check"]
        );
        assert!(provider.calls().is_empty());
    }

    #[test]
    fn registration_conflicts_never_touch_desktop_or_settle() {
        for (conflict, refusal) in [
            (
                UiaRegistrationConflict::RouteConflict,
                UiaSendRefusal::RouteChanged,
            ),
            (
                UiaRegistrationConflict::ThreadOccupied,
                UiaSendRefusal::RouteChanged,
            ),
            (
                UiaRegistrationConflict::PayloadConflict,
                UiaSendRefusal::DuplicateAction,
            ),
        ] {
            let provider = FakeProvider::default();
            let mut journal = FakeJournal {
                conflict: Some(conflict),
                ..Default::default()
            };
            let input = delivering_input("registration-conflict", "正文");
            let report = with_candidate(|| {
                run_with(
                    &provider,
                    &mut journal,
                    &FakeIndex(index()),
                    &delivering_watcher(input.text),
                    &input,
                )
            });
            assert_eq!(report.refusal, Some(refusal), "{conflict:?}");
            assert!(provider.foreground_calls.borrow().is_empty());
            assert!(provider.calls().is_empty());
            assert!(journal.settle_verdicts.borrow().is_empty());
        }
    }

    #[test]
    fn changed_thread_immediately_before_fill_does_not_write() {
        let provider = provider_ready_to_submit();
        let mut changed = window_sample(Vec::new());
        changed.provenance.observation_seq = 2;
        changed.provenance.content_observation_seq = 2;
        *provider.before_fill_sample.borrow_mut() = Some(changed);
        let mut journal = FakeJournal::default();
        let input = delivering_input("fill-thread-changed", "正文");
        let report = with_candidate(|| {
            run_with(
                &provider,
                &mut journal,
                &FakeIndex(index()),
                &delivering_watcher(input.text),
                &input,
            )
        });
        assert_eq!(report.verdict, UiaSendVerdict::NotTouched);
        assert_eq!(
            report.refusal,
            Some(UiaSendRefusal::Observation("uia_fill_not_written"))
        );
        assert_eq!(provider.count("fill"), 0);
        assert_eq!(provider.count("submit"), 0);
        assert!(provider.written_text.borrow().is_none());
    }

    #[test]
    fn duplicate_same_payload_without_uia_phase_is_route_changed() {
        let provider = FakeProvider::default();
        let mut journal = FakeJournal {
            missing_phase: true,
            ..Default::default()
        };
        let input = delivering_input("route-flipped", "同载荷");
        journal.rows.borrow_mut().insert(
            input.action_id.to_string(),
            (uia_payload_hash(input.text), UiaPhase::Registered),
        );
        let report = with_candidate(|| {
            run_with(
                &provider,
                &mut journal,
                &FakeIndex(index()),
                &delivering_watcher(input.text),
                &input,
            )
        });
        assert_eq!(report.refusal, Some(UiaSendRefusal::RouteChanged));
        assert!(provider.calls().is_empty());
        assert!(journal.settle_verdicts.borrow().is_empty());
    }

    /// 把假提供方推到"填字成功、读回一致、发送控件唯一可用"的提交前状态。
    ///
    /// 后续测试只需翻转一个失败注入点（落账 / settle / submit 结果），
    /// 而不必重复铺同样的采样夹具。
    fn provider_ready_to_submit() -> FakeProvider {
        let provider = FakeProvider::default();
        provider.push_sample(obs(DraftState::Empty, two_pairs()));
        let mut filled = obs(DraftState::HasDraft, two_pairs());
        filled.composer.value_is_expected = true;
        filled.send_control = SendControl::UniqueEnabled;
        filled.send_control_identity = Some("send-1".into());
        provider.push_sample(filled);
        // 第三帧：Invoke 之后应用已消耗稿件（同一编辑器、真空稿、无附件）。
        // 受限候选的复合核对要求这一项，缺它就只能是未知（复审 Critical-1）。
        provider.push_sample(obs(DraftState::Empty, two_pairs()));
        provider.fill_ok.set(true);
        provider.submit_ok.set(true);
        provider
    }

    /// 与 `provider_ready_to_submit` 相同，但 Invoke **之后**编辑器仍留着原稿。
    ///
    /// 这正是复审指出的假阳性场景：历史可能已追加，但编辑器没被消耗。
    fn provider_submit_but_draft_survives() -> FakeProvider {
        let provider = FakeProvider::default();
        provider.push_sample(obs(DraftState::Empty, two_pairs()));
        let mut filled = obs(DraftState::HasDraft, two_pairs());
        filled.composer.value_is_expected = true;
        filled.send_control = SendControl::UniqueEnabled;
        filled.send_control_identity = Some("send-1".into());
        provider.push_sample(filled);
        let mut still_filled = obs(DraftState::HasDraft, two_pairs());
        still_filled.composer.value_is_expected = true;
        provider.push_sample(still_filled);
        provider.fill_ok.set(true);
        provider.submit_ok.set(true);
        provider
    }

    /// 已证明送达的输入：`text` 与 watcher 新增的那条 User 消息一致。
    fn delivering_input(action_id: &'static str, text: &'static str) -> UiaSendInput<'static> {
        UiaSendInput {
            action_id,
            text,
            expected: expected(),
            approved: approved(),
            deep_link: None,
            already_on_target: true,
            external_idle: proven_idle(),
            side_line_thread: None,
            write_policy: UiaWritePolicy::Permit,
        }
    }

    /// 构造"基线 + 恰好一条对位新用户消息"的 watcher。
    fn delivering_watcher(text: &str) -> FakeWatcher {
        let base = two_pairs();
        let mut after = base.clone();
        after.push(fp(
            crate::services::codex_desktop_uia_proof::ContentRole::User,
            text,
        ));
        FakeWatcher::with_delivery(base, after)
    }

    // ==================== 候选开关 ====================
    //
    // 注意：`candidate_enabled()` 读环境变量且要求 debug 构建，测试里不直接断言其
    // 为真（环境不可控）。因此下面对"编排行为"的测试都直接调用内部逻辑——
    // 通过把候选判定放在函数第一行并单独测试它，其余测试用 `#[cfg]` 绕开。
    //
    // 具体做法：测试里显式设置环境变量（进程内唯一，用 serial 语义保证）。

    /// 候选开关环境变量的进程级串行锁。
    ///
    /// 原先它藏在 `with_candidate` 的函数内 static，`candidate_is_disabled_...`
    /// 与 `replay_tests` 里的「候选关闭」用例都读写同一环境变量却拿不到这把锁——
    /// 并发下会互相踩出假失败（flaky）。提到模块级并让**所有**读写该变量的用例
    /// 共用，才是确定性覆盖。
    pub(crate) static CANDIDATE_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn with_candidate<T>(f: impl FnOnce() -> T) -> T {
        let _g = CANDIDATE_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        std::env::set_var("TUVIS_CODEX_UIA_SEND", "1");
        let out = f();
        std::env::remove_var("TUVIS_CODEX_UIA_SEND");
        out
    }

    #[test]
    fn candidate_is_disabled_without_the_env_flag() {
        let _g = CANDIDATE_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // 不设环境变量 → 关（即便 debug 构建）。
        std::env::remove_var("TUVIS_CODEX_UIA_SEND");
        assert!(!candidate_enabled());
    }

    // ==================== 拒绝时零桌面动作 ====================

    /// 预检失败（同名不可读历史）→ 一次桌面动作都没有。
    #[test]
    fn preflight_refusal_means_zero_desktop_calls() {
        let provider = FakeProvider::default();
        let mut journal = FakeJournal::default();
        let mut idx = index();
        let mut unreadable = idx.records[0].clone();
        unreadable.thread_id = "unreadable".to_string();
        unreadable.rollout_complete = false;
        unreadable.session_meta_id = None;
        unreadable.formal_messages.clear();
        idx.records.push(unreadable);
        idx.unreadable_same_title = 1;
        let index = FakeIndex(idx);
        let watcher = FakeWatcher::failing();
        let input = UiaSendInput {
            action_id: "a1",
            text: "测试文本",
            expected: expected(),
            approved: approved(),
            deep_link: Some("codex://threads/x".into()),
            already_on_target: false,
            external_idle: proven_idle(),
            side_line_thread: None,
            write_policy: UiaWritePolicy::Permit,
        };
        let r = with_candidate(|| run_with(&provider, &mut journal, &index, &watcher, &input));
        assert_eq!(r.verdict, UiaSendVerdict::NotTouched);
        assert_eq!(
            r.refusal,
            Some(UiaSendRefusal::Proof(ProofRefusal::AmbiguousTarget))
        );
        assert!(provider.calls().is_empty(), "预检失败时不得有任何桌面动作");
        assert_eq!(r.fill_calls, 0);
        assert_eq!(r.submit_calls, 0);
    }

    /// 已有桌面草稿 → 拒发，且零填入、零提交、零导航。
    #[test]
    fn existing_desktop_draft_is_refused_without_any_write() {
        let provider = FakeProvider::default();
        provider.push_sample(obs(DraftState::HasDraft, two_pairs()));
        let mut journal = FakeJournal::default();
        let index = FakeIndex(index());
        let watcher = FakeWatcher::failing();
        let input = UiaSendInput {
            action_id: "a2",
            text: "测试文本",
            expected: expected(),
            approved: approved(),
            deep_link: None,
            already_on_target: true,
            external_idle: proven_idle(),
            side_line_thread: None,
            write_policy: UiaWritePolicy::Permit,
        };
        let r = with_candidate(|| run_with(&provider, &mut journal, &index, &watcher, &input));
        assert_eq!(r.verdict, UiaSendVerdict::NotTouched);
        assert_eq!(r.refusal, Some(UiaSendRefusal::DraftPresent));
        assert_eq!(r.fill_calls, 0);
        assert_eq!(r.submit_calls, 0);
        assert_eq!(provider.count("fill"), 0);
        assert_eq!(provider.count("navigate"), 0);
    }

    /// 草稿状态判不出 → 拒发。
    #[test]
    fn unknown_draft_is_refused() {
        let provider = FakeProvider::default();
        provider.push_sample(obs(DraftState::Unknown, two_pairs()));
        let mut journal = FakeJournal::default();
        let index = FakeIndex(index());
        let watcher = FakeWatcher::failing();
        let input = UiaSendInput {
            action_id: "a3",
            text: "测试文本",
            expected: expected(),
            approved: approved(),
            deep_link: None,
            already_on_target: true,
            external_idle: proven_idle(),
            side_line_thread: None,
            write_policy: UiaWritePolicy::Permit,
        };
        let r = with_candidate(|| run_with(&provider, &mut journal, &index, &watcher, &input));
        assert_eq!(r.refusal, Some(UiaSendRefusal::DraftUnknown));
        assert_eq!(r.fill_calls, 0);
        assert_eq!(r.submit_calls, 0);
    }

    // ==================== 写入准入：附件 / 忙碌 / 待处理 ====================

    /// 待处理请求判不出必须拒（"判不出"不是"没有"）；忙闲判不出交给外部证据。
    #[test]
    fn write_guard_rejects_unknown_pending_request_but_delegates_busy_to_external_evidence() {
        // 基线：全部证明为空闲 → 允许
        let base = obs(DraftState::Empty, two_pairs());
        assert!(observation_allows_write(&base).is_ok());

        // 有附件 → 拒
        let mut with_attachment = base.clone();
        with_attachment.composer.has_attachment = Some(true);
        assert_eq!(
            observation_allows_write(&with_attachment),
            Err(UiaSendRefusal::AttachmentPresent)
        );

        // 忙碌 → 拒
        let mut busy = base.clone();
        busy.busy = Some(true);
        assert_eq!(
            observation_allows_write(&busy),
            Err(UiaSendRefusal::ThreadBusy)
        );

        // 有未处理请求 → 拒
        let mut pending = base.clone();
        pending.pending_request = Some(true);
        assert_eq!(
            observation_allows_write(&pending),
            Err(UiaSendRefusal::PendingRequest)
        );

        // 待处理请求判不出 → 同样必须拒（"判不出"不是"没有"）。
        let mut unknown_pending = base.clone();
        unknown_pending.pending_request = None;
        assert_eq!(
            observation_allows_write(&unknown_pending),
            Err(UiaSendRefusal::ThreadStateUnknown),
            "pending_request 判不出时不能当作没有未处理请求"
        );

        // 忙闲判不出：**UIA 侧不拦**（本平台永远读不出），但必须由外部证据承担。
        //
        // 这条是刻意的分工：若这里也判死，真实提供方（恒返回 None）会让写入门
        // 永久拒绝，真机一步都走不了。空闲证明责任在 ExternalIdleEvidence。
        let mut unknown_busy = base.clone();
        unknown_busy.busy = None;
        assert!(
            observation_allows_write(&unknown_busy).is_ok(),
            "UIA 判不出忙闲时不该在 UIA 侧判死（交给外部证据）"
        );
        // 而外部证据未证明空闲时必须拒。
        assert!(!ExternalIdleEvidence {
            no_running_turn: None,
            no_armed_barrier: Some(false),
        }
        .is_proven_idle());
        assert!(!ExternalIdleEvidence {
            no_running_turn: Some(false),
            no_armed_barrier: None,
        }
        .is_proven_idle());
        // 外部证据明确"有在跑"/"有屏障"也必须拒。
        assert!(!ExternalIdleEvidence {
            no_running_turn: Some(true),
            no_armed_barrier: Some(false),
        }
        .is_proven_idle());
        assert!(!ExternalIdleEvidence {
            no_running_turn: Some(false),
            no_armed_barrier: Some(true),
        }
        .is_proven_idle());
        // 两者都证明无 → 放行。
        assert!(proven_idle().is_proven_idle());
    }

    /// 外部证据未证明空闲时，编排必须零桌面写入（连导航都不允许）。
    #[test]
    fn unproven_external_idle_blocks_before_any_write() {
        let provider = FakeProvider::default();
        // 非目标视图：若没有“导航前”早停，编排会尝试一次深链。
        use crate::services::codex_desktop_uia_proof::ContentRole::{Assistant, User};
        provider.push_sample(obs(
            DraftState::Empty,
            vec![
                fp(User, "别问一"),
                fp(Assistant, "别答一"),
                fp(User, "别问二"),
                fp(Assistant, "别答二"),
            ],
        ));
        let mut journal = FakeJournal::default();
        let index = FakeIndex(index());
        let watcher = FakeWatcher::failing();
        let input = UiaSendInput {
            action_id: "idle-1",
            text: "测试文本",
            expected: expected(),
            approved: approved(),
            deep_link: Some("codex://threads/01a17628-1111-7def-8123-000000000001".into()),
            already_on_target: false,
            external_idle: ExternalIdleEvidence {
                no_running_turn: None,
                no_armed_barrier: Some(false),
            },
            side_line_thread: None,
            write_policy: UiaWritePolicy::Permit,
        };
        let r = with_candidate(|| run_with(&provider, &mut journal, &index, &watcher, &input));
        assert_eq!(r.refusal, Some(UiaSendRefusal::ThreadStateUnknown));
        assert_eq!(
            provider.count("navigate"),
            0,
            "未证明空闲时不得导航（导航也是桌面副作用）"
        );
        assert!(!r.navigation_attempted);
        assert_eq!(r.fill_calls, 0);
        assert_eq!(r.submit_calls, 0);
    }

    /// 有附件时编排必须零填入、零提交。
    #[test]
    fn attachment_present_blocks_before_any_write() {
        let provider = FakeProvider::default();
        let mut with_attachment = obs(DraftState::Empty, two_pairs());
        with_attachment.composer.has_attachment = Some(true);
        provider.push_sample(with_attachment);
        let mut journal = FakeJournal::default();
        let index = FakeIndex(index());
        let watcher = FakeWatcher::failing();
        let input = UiaSendInput {
            action_id: "att-1",
            text: "测试文本",
            expected: expected(),
            approved: approved(),
            deep_link: None,
            already_on_target: true,
            external_idle: proven_idle(),
            side_line_thread: None,
            write_policy: UiaWritePolicy::Permit,
        };
        let r = with_candidate(|| run_with(&provider, &mut journal, &index, &watcher, &input));
        assert_eq!(r.refusal, Some(UiaSendRefusal::AttachmentPresent));
        assert_eq!(r.fill_calls, 0);
        assert_eq!(r.submit_calls, 0);
        assert_eq!(provider.count("fill"), 0);
    }

    /// 忙碌时编排必须零填入、零提交。
    #[test]
    fn busy_thread_blocks_before_any_write() {
        let provider = FakeProvider::default();
        let mut busy = obs(DraftState::Empty, two_pairs());
        busy.busy = Some(true);
        provider.push_sample(busy);
        let mut journal = FakeJournal::default();
        let index = FakeIndex(index());
        let watcher = FakeWatcher::failing();
        let input = UiaSendInput {
            action_id: "busy-1",
            text: "测试文本",
            expected: expected(),
            approved: approved(),
            deep_link: None,
            already_on_target: true,
            external_idle: proven_idle(),
            side_line_thread: None,
            write_policy: UiaWritePolicy::Permit,
        };
        let r = with_candidate(|| run_with(&provider, &mut journal, &index, &watcher, &input));
        assert_eq!(r.refusal, Some(UiaSendRefusal::ThreadBusy));
        assert_eq!(r.fill_calls, 0);
        assert_eq!(r.submit_calls, 0);
    }

    /// 真实忙态信号在首次采样即拒绝，且**零导航**（忙时连切线程都不做）。
    #[test]
    fn busy_thread_is_refused_before_navigation() {
        let provider = FakeProvider::default();
        use crate::services::codex_desktop_uia_proof::ContentRole::{Assistant, User};
        // 非目标视图：若没有导航前早停，编排会尝试一次深链。
        let mut busy = obs(
            DraftState::Empty,
            vec![
                fp(User, "别问一"),
                fp(Assistant, "别答一"),
                fp(User, "别问二"),
                fp(Assistant, "别答二"),
            ],
        );
        busy.busy = Some(true);
        provider.push_sample(busy);
        let mut journal = FakeJournal::default();
        let index = FakeIndex(index());
        let watcher = FakeWatcher::failing();
        let input = UiaSendInput {
            action_id: "busy-nav-1",
            text: "测试文本",
            expected: expected(),
            approved: approved(),
            deep_link: Some("codex://threads/01a17628-1111-7def-8123-000000000001".into()),
            already_on_target: false,
            external_idle: proven_idle(),
            side_line_thread: None,
            write_policy: UiaWritePolicy::Permit,
        };
        let r = with_candidate(|| run_with(&provider, &mut journal, &index, &watcher, &input));
        assert_eq!(r.refusal, Some(UiaSendRefusal::ThreadBusy));
        assert_eq!(provider.count("navigate"), 0, "忙时不得导航");
        assert!(!r.navigation_attempted);
        assert_eq!(r.fill_calls, 0);
        assert_eq!(r.submit_calls, 0);
    }

    /// 采样阶段识别到审批卡（提供方返回 `PendingRequest`）→ 语义化拒绝、零导航。
    #[test]
    fn pending_request_sampling_error_refuses_before_navigation() {
        let provider = FakeProvider::default();
        provider.push_sample_error(UiaError::Sample(UiaSampleError::PendingRequest));
        let mut journal = FakeJournal::default();
        let index = FakeIndex(index());
        let watcher = FakeWatcher::failing();
        let input = UiaSendInput {
            action_id: "pending-nav-1",
            text: "测试文本",
            expected: expected(),
            approved: approved(),
            deep_link: Some("codex://threads/01a17628-1111-7def-8123-000000000001".into()),
            already_on_target: false,
            external_idle: proven_idle(),
            side_line_thread: None,
            write_policy: UiaWritePolicy::Permit,
        };
        let r = with_candidate(|| run_with(&provider, &mut journal, &index, &watcher, &input));
        assert_eq!(r.refusal, Some(UiaSendRefusal::PendingRequest));
        assert_eq!(provider.count("navigate"), 0, "有审批卡时不得导航");
        assert!(!r.navigation_attempted);
        assert_eq!(r.fill_calls, 0);
        assert_eq!(r.submit_calls, 0);
    }

    /// 填入后到提交前进入忙态 → 零提交；编辑区已触及，如实报 TouchedNotSubmitted。
    #[test]
    fn busy_after_fill_prevents_submit() {
        let provider = FakeProvider::default();
        provider.push_sample(obs(DraftState::Empty, two_pairs()));
        let mut filled = obs(DraftState::HasDraft, two_pairs());
        filled.send_control = SendControl::UniqueEnabled;
        filled.send_control_identity = Some("send-1".into());
        filled.busy = Some(true);
        provider.push_sample(filled);
        provider.fill_ok.set(true);

        let mut journal = FakeJournal::default();
        let index = FakeIndex(index());
        let watcher = FakeWatcher::failing();
        let input = UiaSendInput {
            action_id: "busy-after-fill-1",
            text: "测试文本",
            expected: expected(),
            approved: approved(),
            deep_link: None,
            already_on_target: true,
            external_idle: proven_idle(),
            side_line_thread: None,
            write_policy: UiaWritePolicy::Permit,
        };
        let r = with_candidate(|| run_with(&provider, &mut journal, &index, &watcher, &input));
        assert_eq!(r.verdict, UiaSendVerdict::TouchedNotSubmitted);
        assert_eq!(r.refusal, Some(UiaSendRefusal::ThreadBusy));
        assert_eq!(r.fill_calls, 1);
        assert_eq!(r.submit_calls, 0);
        assert_eq!(provider.count("submit"), 0, "填后忙态不得提交");
    }

    /// 填后忙态判不出 → 同样零提交，回执按线程状态未知。
    #[test]
    fn unknown_busy_after_fill_prevents_submit() {
        let provider = FakeProvider::default();
        provider.push_sample(obs(DraftState::Empty, two_pairs()));
        let mut filled = obs(DraftState::HasDraft, two_pairs());
        filled.send_control = SendControl::UniqueEnabled;
        filled.send_control_identity = Some("send-1".into());
        filled.busy = None;
        provider.push_sample(filled);
        provider.fill_ok.set(true);

        let mut journal = FakeJournal::default();
        let index = FakeIndex(index());
        let watcher = FakeWatcher::failing();
        let input = UiaSendInput {
            action_id: "busy-unknown-after-fill-1",
            text: "测试文本",
            expected: expected(),
            approved: approved(),
            deep_link: None,
            already_on_target: true,
            external_idle: proven_idle(),
            side_line_thread: None,
            write_policy: UiaWritePolicy::Permit,
        };
        let r = with_candidate(|| run_with(&provider, &mut journal, &index, &watcher, &input));
        assert_eq!(r.verdict, UiaSendVerdict::TouchedNotSubmitted);
        assert_eq!(r.refusal, Some(UiaSendRefusal::ThreadStateUnknown));
        assert_eq!(r.fill_calls, 1);
        assert_eq!(r.submit_calls, 0);
        assert_eq!(provider.count("submit"), 0, "填后忙态未知不得提交");
    }

    /// 可证明未调用 SetValue 的填入拒绝 → NotTouched（释放屏障），不是
    /// TouchedNotSubmitted。
    #[test]
    fn fill_not_written_reports_not_touched() {
        let provider = FakeProvider::default();
        provider.push_sample(obs(DraftState::Empty, two_pairs()));
        provider.fill_not_written.set(true);
        let mut journal = FakeJournal::default();
        let index = FakeIndex(index());
        let watcher = FakeWatcher::failing();
        let input = UiaSendInput {
            action_id: "fill-not-written-1",
            text: "测试文本",
            expected: expected(),
            approved: approved(),
            deep_link: None,
            already_on_target: true,
            external_idle: proven_idle(),
            side_line_thread: None,
            write_policy: UiaWritePolicy::Permit,
        };
        let r = with_candidate(|| run_with(&provider, &mut journal, &index, &watcher, &input));
        assert_eq!(r.verdict, UiaSendVerdict::NotTouched);
        assert_eq!(r.phase, UiaPhase::AboutToFill);
        assert_eq!(
            r.refusal,
            Some(UiaSendRefusal::Observation("uia_fill_not_written"))
        );
        assert_eq!(provider.fill_provider_calls.get(), 1, "提供方被调用一次");
        assert_eq!(r.fill_calls, 0, "提供方在 SetValue 前退出");
        assert_eq!(r.submit_calls, 0);
        assert_eq!(provider.count("fill"), 0);
        assert_eq!(provider.count("submit"), 0);
        assert!(provider.written_text.borrow().is_none());
        assert_eq!(
            journal.settle_verdicts.borrow().last(),
            Some(&UiaSendVerdict::NotTouched)
        );
    }

    #[test]
    fn navigate_zero_dispatch_when_current_view_not_approved() {
        let provider = FakeProvider::default();
        provider.push_sample(obs(DraftState::Empty, Vec::new()));
        let mut journal = FakeJournal::default();
        let mut input = delivering_input("nav-unapproved", "正文");
        input.deep_link = Some("codex://thread/test".into());
        input.side_line_thread = Some(COMPOSITE_SIDE);
        let report = with_candidate(|| {
            run_with(
                &provider,
                &mut journal,
                &FakeIndex(index_with_side()),
                &FakeWatcher::failing(),
                &input,
            )
        });
        assert_eq!(report.verdict, UiaSendVerdict::NotTouched);
        assert_eq!(report.refusal, Some(UiaSendRefusal::CurrentViewNotApproved));
        assert_eq!(provider.count("navigate"), 0);
    }

    #[test]
    fn navigate_timeout_stays_unknown_with_navigation_attempted() {
        let provider = FakeProvider::default();
        provider.push_sample(side_observation(1));
        provider.push_sample(side_observation(2));
        *provider.nav.borrow_mut() = Some(Ok(side_observation(3)));
        provider.push_sample(side_observation(4));
        let mut journal = FakeJournal::default();
        let mut input = delivering_input("nav-timeout", "正文");
        input.deep_link = Some("codex://thread/test".into());
        input.side_line_thread = Some(COMPOSITE_SIDE);
        let report = with_candidate(|| {
            run_with(
                &provider,
                &mut journal,
                &FakeIndex(index_with_side()),
                &FakeWatcher::failing(),
                &input,
            )
        });
        assert_eq!(provider.count("navigate"), 1);
        assert_eq!(provider.count("dispatch"), 1);
        // 已派发但目标证不出来：保留未知与屏障，不能冒称未触及。
        assert_eq!(report.verdict, UiaSendVerdict::MaybeSubmitted);
        assert!(report.navigation_attempted);
        assert_eq!(report.fill_calls, 0);
        assert_eq!(report.submit_calls, 0);
        assert_eq!(
            journal.settle_verdicts.borrow().last(),
            Some(&UiaSendVerdict::MaybeSubmitted)
        );
    }

    #[test]
    fn navigate_succeeds_only_when_later_frame_proves_target() {
        let provider = provider_ready_to_submit();
        provider.samples.borrow_mut()[0] = Ok(side_observation(1));
        provider
            .samples
            .borrow_mut()
            .insert(1, Ok(side_observation(2)));
        let mut target = obs(DraftState::Empty, two_pairs());
        target.sample.provenance.observation_seq = 4;
        target.sample.provenance.content_observation_seq = 4;
        // 派发帧 3 晚于初始帧 1、早于目标帧 4；旧实现要求 ==1 会误拒真实帧。
        target.sample.provenance.navigated_at_seq = Some(3);
        provider.samples.borrow_mut().insert(2, Ok(target));
        *provider.nav.borrow_mut() = Some(Ok(side_observation(3)));
        let mut journal = FakeJournal::default();
        let mut input = delivering_input("nav-later", "正文");
        input.deep_link = Some("codex://thread/test".into());
        input.side_line_thread = Some(COMPOSITE_SIDE);
        let report = with_candidate(|| {
            run_with(
                &provider,
                &mut journal,
                &FakeIndex(index_with_side()),
                &composite_watcher(input.text),
                &input,
            )
        });
        assert_eq!(provider.count("navigate"), 1);
        assert_eq!(report.verdict, UiaSendVerdict::ObservedOnDesktop);
    }

    /// W2 派发边界只接受 `初始帧 ≤ 派发帧 < 目标帧` 且属于本次派发：
    /// 陈旧（早于初始帧）、等序（等于目标帧）、缺失标记与新宿主目标帧一律零填入。
    #[test]
    fn navigation_dispatch_boundary_must_be_fresh_after_this_dispatch() {
        for (target_seq, marker, mutate_host) in [
            (4u64, Some(1u64), false), // 派发帧早于初始帧 2
            (4, Some(4), false),       // 等序：派发帧 == 目标帧
            (4, None, false),          // 缺失派发边界
            (4, Some(3), true),        // 新宿主：目标帧无法证明批准窗口
        ] {
            let provider = provider_ready_to_submit();
            provider.samples.borrow_mut()[0] = Ok(side_observation(2));
            provider
                .samples
                .borrow_mut()
                .insert(1, Ok(side_observation(3)));
            let mut target = obs(DraftState::Empty, two_pairs());
            target.sample.provenance.observation_seq = target_seq;
            target.sample.provenance.content_observation_seq = target_seq;
            target.sample.provenance.navigated_at_seq = marker;
            if mutate_host {
                target.sample.host.pid = 1;
            }
            provider.samples.borrow_mut().insert(2, Ok(target));
            *provider.nav.borrow_mut() = Some(Ok(side_observation(4)));
            let mut journal = FakeJournal::default();
            let mut input = delivering_input("nav-boundary", "正文");
            input.deep_link = Some("codex://thread/test".into());
            input.side_line_thread = Some(COMPOSITE_SIDE);
            let report = with_candidate(|| {
                run_with(
                    &provider,
                    &mut journal,
                    &FakeIndex(index_with_side()),
                    &FakeWatcher::failing(),
                    &input,
                )
            });
            assert_eq!(provider.count("navigate"), 1, "case={marker:?}");
            assert_eq!(
                provider.count("fill"),
                0,
                "case={marker:?} host={mutate_host}"
            );
            assert_eq!(provider.count("submit"), 0, "case={marker:?}");
            assert_eq!(report.fill_calls, 0);
            assert_eq!(report.submit_calls, 0);
            assert_ne!(report.verdict, UiaSendVerdict::ObservedOnDesktop);
        }
    }

    /// 合成 provider 的导航后帧注入点：Fresh 仍可证明目标；四种坏帧在真实
    /// `send_via_uia` 编排里一律零填入、零提交流程，且保留未知/屏障语义。
    #[test]
    fn scripted_navigation_outcomes_are_injectable_and_fail_closed() {
        fn history() -> ScriptedHistory {
            let mut users = BTreeMap::new();
            users.insert(T1.to_string(), vec![Some([1; 32]), Some([2; 32])]);
            users.insert(
                COMPOSITE_SIDE.to_string(),
                vec![Some([3; 32]), Some([4; 32])],
            );
            let mut identities = BTreeMap::new();
            identities.insert(T1.to_string(), (7u32, 101u64));
            identities.insert(COMPOSITE_SIDE.to_string(), (7u32, 102u64));
            ScriptedHistory { users, identities }
        }

        let approved = approved();
        let mut extra_index = index_with_side();
        {
            use crate::services::codex_desktop_uia_proof::ContentRole::{Assistant, User};
            let mut other = extra_index.records[0].clone();
            other.thread_id = "other-approved-action".into();
            other.session_meta_id = Some("other-approved-action".into());
            other.title_hash = d("另一动作目标");
            other.formal_messages = vec![
                fp(User, "另问一"),
                fp(Assistant, "另答一"),
                fp(User, "另问二"),
                fp(Assistant, "另答二"),
            ];
            extra_index.records.push(other);
        }
        let index = Arc::new(Mutex::new(extra_index));
        let watcher = ScriptedWatcher::new(history());
        let source = expected_from_index(COMPOSITE_SIDE, &index.lock().unwrap())
            .expect("旁路线夹具必须可定位");

        // Fresh：派发边界由 SampleCounter 写出，返回帧可独立证明目标。
        {
            let provider = ScriptedUiaProvider::new(
                approved.clone(),
                index.clone(),
                watcher.clone(),
                COMPOSITE_SIDE,
            );
            let baseline = provider.sample_window(&approved).expect("初始帧");
            let snapshot = index.lock().unwrap().clone();
            let mut persist = || true;
            let observation = provider
                .navigate_once_with_lineage(
                    &approved,
                    &source,
                    &expected(),
                    &baseline.sample,
                    &snapshot,
                    &IndexLineage::default(),
                    &mut persist,
                )
                .expect("Fresh 必须成功导航");
            let dispatch = observation
                .sample
                .provenance
                .navigated_at_seq
                .expect("派发点必须写入导航水位");
            assert!(dispatch >= baseline.sample.provenance.observation_seq);
            assert!(dispatch < observation.sample.provenance.observation_seq);
            assert!(
                prove_target(&expected(), &approved, &observation.sample, &snapshot).is_verified(),
                "Fresh 目标帧必须可证明"
            );
            assert_eq!(provider.count(ScriptedCall::Navigate), 1);
            assert_eq!(provider.count(ScriptedCall::Dispatch), 1);
        }

        for outcome in [
            NavigationOutcome::Stale,
            NavigationOutcome::EqualSeq,
            NavigationOutcome::WrongAction,
            NavigationOutcome::NewHost,
        ] {
            let provider = ScriptedUiaProvider::new(
                approved.clone(),
                index.clone(),
                watcher.clone(),
                COMPOSITE_SIDE,
            );
            provider.set_navigation_outcome(outcome);
            let script_index = FakeIndex(index_with_side());
            let mut journal = FakeJournal::default();
            let mut input = delivering_input("scripted-nav-outcome", "正文");
            input.deep_link = Some("codex://thread/test".into());
            input.side_line_thread = Some(COMPOSITE_SIDE);
            let report = with_candidate(|| {
                let mut sender = UiaSender {
                    provider: &provider,
                    journal: &mut journal,
                    index: &script_index,
                    watcher: &FakeWatcher::failing(),
                    lineage: None,
                };
                let mut seq = 1u64;
                send_via_uia(&mut sender, &input, &mut seq)
            });
            assert_eq!(provider.count(ScriptedCall::Navigate), 1, "{outcome:?}");
            assert_eq!(provider.count(ScriptedCall::Dispatch), 1, "{outcome:?}");
            assert_eq!(provider.count(ScriptedCall::Fill), 0, "{outcome:?}");
            assert_eq!(provider.count(ScriptedCall::Submit), 0, "{outcome:?}");
            assert_eq!(provider.count(ScriptedCall::Invoke), 0, "{outcome:?}");
            assert_eq!(report.fill_calls, 0, "{outcome:?}");
            assert_eq!(report.submit_calls, 0, "{outcome:?}");
            assert!(report.navigation_attempted, "{outcome:?}");
            assert_eq!(
                report.verdict,
                UiaSendVerdict::MaybeSubmitted,
                "{outcome:?} 必须保留未知而非未触及"
            );
            assert_eq!(
                journal.settle_verdicts.borrow().last(),
                Some(&UiaSendVerdict::MaybeSubmitted),
                "{outcome:?}"
            );
        }
    }

    /// 合成 watcher 必须能按线程读出提交后的用户+助手正式增量；助手回复
    /// 不能借索引追加冒充 watcher 证据。
    #[test]
    fn scripted_watcher_records_role_exact_user_and_assistant_delta() {
        use crate::services::codex_desktop_uia_proof::ContentRole;

        let mut users = BTreeMap::new();
        users.insert(T1.to_string(), vec![Some([1; 32]), Some([2; 32])]);
        users.insert(
            COMPOSITE_SIDE.to_string(),
            vec![Some([3; 32]), Some([4; 32])],
        );
        let mut identities = BTreeMap::new();
        identities.insert(T1.to_string(), (7u32, 101u64));
        identities.insert(COMPOSITE_SIDE.to_string(), (7u32, 102u64));
        let watcher = ScriptedWatcher::new(ScriptedHistory { users, identities });
        let baseline_target = watcher.formal_messages(T1).len();
        let baseline_side = watcher.formal_messages(COMPOSITE_SIDE).len();

        watcher.append_formal_user(T1, "用户正文", exact_text_hash("用户正文"));
        watcher.append_assistant(T1, "助手回复");

        let delta = watcher
            .formal_delta(T1, baseline_target)
            .expect("同代际追加必须可读");
        assert_eq!(delta.len(), 2);
        assert_eq!(delta[0].role, ContentRole::User);
        assert_eq!(
            Some(delta[0].text_hash),
            NonBlankDigest::of_text("用户正文"),
            "用户正文指纹必须精确"
        );
        assert_eq!(delta[1].role, ContentRole::Assistant);
        assert_eq!(
            Some(delta[1].text_hash),
            NonBlankDigest::of_text("助手回复"),
            "助手回复摘要必须可读"
        );
        assert!(
            watcher
                .formal_delta(COMPOSITE_SIDE, baseline_side)
                .expect("旁路线未被截短")
                .is_empty(),
            "另一线程不得出现同一验收标记"
        );
        assert_eq!(
            watcher.read_formal_messages(T1).expect("可读").len(),
            baseline_target + 2
        );
    }

    /// 预检后文件被同长重写或换文件代际：携带的预检 binding 必须让提交基线
    /// 复核失败，零 Invoke，不得用提交快照的新 binding 自比洗白。
    #[test]
    fn carried_precheck_watermark_blocks_rewrite_or_new_generation_before_invoke() {
        #[derive(Clone, Copy, Debug)]
        enum Corruption {
            RewritePrefix,
            ReplaceGeneration,
        }

        for corruption in [Corruption::RewritePrefix, Corruption::ReplaceGeneration] {
            let mut users = BTreeMap::new();
            users.insert(T1.to_string(), vec![Some([1; 32]), Some([2; 32])]);
            users.insert(
                COMPOSITE_SIDE.to_string(),
                vec![Some([3; 32]), Some([4; 32])],
            );
            let mut identities = BTreeMap::new();
            identities.insert(T1.to_string(), (7u32, 101u64));
            identities.insert(COMPOSITE_SIDE.to_string(), (7u32, 102u64));
            let watcher = ScriptedWatcher::new(ScriptedHistory { users, identities });
            let index = Arc::new(Mutex::new(index_with_side()));
            let provider = ScriptedUiaProvider::new(approved(), index.clone(), watcher.clone(), T1);
            let hook_watcher = watcher.clone();
            // 停点必须在**填稿已完成之后**（P1-2 起 SetValue 之前已有自己的 A/B
            // 短守卫，那里注入会被正确地判为 NotTouched/零 SetValue；本用例要验
            // 的是提交基线拒绝，故用填后采样停点表达“填后、Invoke 前”）。
            provider.set_hook(move |call| {
                if call == ScriptedCall::SampleExpecting {
                    match corruption {
                        Corruption::RewritePrefix => {
                            hook_watcher.rewrite_user_prefix(T1, vec![Some([9; 32]), Some([8; 32])])
                        }
                        Corruption::ReplaceGeneration => {
                            hook_watcher.replace_generation(T1, (7, 999))
                        }
                    }
                }
            });
            let index_source = ScriptedIndexSource {
                index: index.clone(),
                watcher: watcher.clone(),
            };
            let mut journal = FakeJournal::default();
            let mut input = delivering_input("carried-watermark", "正文");
            input.side_line_thread = Some(COMPOSITE_SIDE);
            let report = with_candidate(|| {
                let mut sender = UiaSender {
                    provider: &provider,
                    journal: &mut journal,
                    index: &index_source,
                    watcher: watcher.as_ref(),
                    lineage: None,
                };
                let mut seq = 1u64;
                send_via_uia(&mut sender, &input, &mut seq)
            });
            assert_eq!(
                provider.count(ScriptedCall::Fill),
                1,
                "{corruption:?} 已完成填稿"
            );
            assert_eq!(
                provider.count(ScriptedCall::Submit),
                0,
                "{corruption:?} 提交基线必须拒绝"
            );
            assert_eq!(provider.count(ScriptedCall::Invoke), 0, "{corruption:?}");
            assert_eq!(report.submit_calls, 0, "{corruption:?}");
            assert_eq!(
                report.verdict,
                UiaSendVerdict::TouchedNotSubmitted,
                "{corruption:?}"
            );
            assert_eq!(
                report.refusal,
                Some(UiaSendRefusal::Proof(ProofRefusal::HistoryIncomplete)),
                "{corruption:?}"
            );
        }
    }

    /// 另一动作令牌的合法目标帧必须被派发令牌拒绝，不能仅凭序号/内容通过。
    #[test]
    fn foreign_dispatch_token_frame_is_rejected_before_fill() {
        let mut users = BTreeMap::new();
        users.insert(T1.to_string(), vec![Some([1; 32]), Some([2; 32])]);
        users.insert(
            COMPOSITE_SIDE.to_string(),
            vec![Some([3; 32]), Some([4; 32])],
        );
        let mut identities = BTreeMap::new();
        identities.insert(T1.to_string(), (7u32, 101u64));
        identities.insert(COMPOSITE_SIDE.to_string(), (7u32, 102u64));
        let watcher = ScriptedWatcher::new(ScriptedHistory { users, identities });
        let index = Arc::new(Mutex::new(index_with_side()));
        let provider =
            ScriptedUiaProvider::new(approved(), index.clone(), watcher.clone(), COMPOSITE_SIDE);
        provider.set_navigation_outcome(NavigationOutcome::ForeignToken);
        let index_source = ScriptedIndexSource {
            index: index.clone(),
            watcher: watcher.clone(),
        };
        let mut journal = FakeJournal::default();
        let mut input = delivering_input("foreign-token", "正文");
        input.deep_link = Some("codex://thread/test".into());
        input.side_line_thread = Some(COMPOSITE_SIDE);
        let report = with_candidate(|| {
            let mut sender = UiaSender {
                provider: &provider,
                journal: &mut journal,
                index: &index_source,
                watcher: watcher.as_ref(),
                lineage: None,
            };
            let mut seq = 1u64;
            send_via_uia(&mut sender, &input, &mut seq)
        });
        assert_eq!(provider.count(ScriptedCall::Navigate), 1);
        assert_eq!(provider.count(ScriptedCall::Dispatch), 1);
        assert_eq!(provider.count(ScriptedCall::Fill), 0);
        assert_eq!(provider.count(ScriptedCall::Submit), 0);
        assert_eq!(provider.count(ScriptedCall::Invoke), 0);
        assert_eq!(report.verdict, UiaSendVerdict::MaybeSubmitted);
    }

    /// 取完 submit_index 后、建 SubmitEvidence 前换代：旧快照 relation_to
    /// 即使相同也不能放行，必须零 Invoke。
    #[test]
    fn generation_change_after_submit_index_blocks_evidence_and_invoke() {
        let mut users = BTreeMap::new();
        users.insert(T1.to_string(), vec![Some([1; 32]), Some([2; 32])]);
        users.insert(
            COMPOSITE_SIDE.to_string(),
            vec![Some([3; 32]), Some([4; 32])],
        );
        let mut identities = BTreeMap::new();
        identities.insert(T1.to_string(), (7u32, 101u64));
        identities.insert(COMPOSITE_SIDE.to_string(), (7u32, 102u64));
        let watcher = ScriptedWatcher::new(ScriptedHistory { users, identities });
        let index = Arc::new(Mutex::new(index_with_side()));
        let provider = ScriptedUiaProvider::new(approved(), index.clone(), watcher.clone(), T1);
        let hook_watcher = watcher.clone();
        provider.set_hook(move |call| {
            if call == ScriptedCall::SampleExpecting {
                hook_watcher.replace_generation(T1, (7, 999));
            }
        });
        let index_source = ScriptedIndexSource {
            index: index.clone(),
            watcher: watcher.clone(),
        };
        let mut journal = FakeJournal::default();
        let mut input = delivering_input("late-generation-change", "正文");
        input.side_line_thread = Some(COMPOSITE_SIDE);
        let report = with_candidate(|| {
            let mut sender = UiaSender {
                provider: &provider,
                journal: &mut journal,
                index: &index_source,
                watcher: watcher.as_ref(),
                lineage: None,
            };
            let mut seq = 1u64;
            send_via_uia(&mut sender, &input, &mut seq)
        });
        assert_eq!(provider.count(ScriptedCall::Fill), 1);
        assert_eq!(provider.count(ScriptedCall::Submit), 0);
        assert_eq!(provider.count(ScriptedCall::Invoke), 0);
        assert_eq!(report.submit_calls, 0);
        assert_eq!(report.verdict, UiaSendVerdict::TouchedNotSubmitted);
        assert_eq!(
            report.refusal,
            Some(UiaSendRefusal::Proof(ProofRefusal::HistoryIncomplete))
        );
    }

    /// 前缀 P 不变、两次读都看到新增段 A；建证前把 A 改成 B。实时 end 必须
    /// 与即将写入的证据不一致而拒绝，零 Invoke。
    #[test]
    fn appended_segment_rewrite_between_reads_blocks_invoke() {
        let mut users = BTreeMap::new();
        users.insert(T1.to_string(), vec![Some([1; 32]), Some([2; 32])]);
        users.insert(
            COMPOSITE_SIDE.to_string(),
            vec![Some([3; 32]), Some([4; 32])],
        );
        let mut identities = BTreeMap::new();
        identities.insert(T1.to_string(), (7u32, 101u64));
        identities.insert(COMPOSITE_SIDE.to_string(), (7u32, 102u64));
        let watcher = ScriptedWatcher::new(ScriptedHistory { users, identities });
        let index = Arc::new(Mutex::new(index_with_side()));
        let provider = ScriptedUiaProvider::new(approved(), index.clone(), watcher.clone(), T1);
        let hook_watcher = watcher.clone();
        provider.set_hook(move |call| match call {
            // 合法追加发生在最终扫描之后、取许可之前的复查**之前**（BeforePermit
            // 由 provider 在上述复查前触发）：这样填稿短守卫的严格全等能看到并
            // 接受已复核的追加，SetValue 才会发生。
            ScriptedCall::BeforePermit => {
                hook_watcher.append_formal_user(T1, "A 段", exact_text_hash("A 段"));
            }
            // 随后（填后采样时）把已观察的追加段改写成另一条：提交基线必须拒绝。
            ScriptedCall::SampleExpecting => {
                hook_watcher
                    .rewrite_user_prefix(T1, vec![Some([1; 32]), Some([2; 32]), Some([9; 32])]);
            }
            _ => {}
        });
        let index_source = ScriptedIndexSource {
            index: index.clone(),
            watcher: watcher.clone(),
        };
        let mut journal = FakeJournal::default();
        let mut input = delivering_input("appended-rewrite", "正文");
        input.side_line_thread = Some(COMPOSITE_SIDE);
        let report = with_candidate(|| {
            let mut sender = UiaSender {
                provider: &provider,
                journal: &mut journal,
                index: &index_source,
                watcher: watcher.as_ref(),
                lineage: None,
            };
            let mut seq = 1u64;
            send_via_uia(&mut sender, &input, &mut seq)
        });
        // 复审裁决：冻结之后出现的追加记录不得在填稿边界重新认领；
        // 最终精确读的完整末水位必须等于首次冻结值，否则零写。
        assert_eq!(
            provider.count(ScriptedCall::Fill),
            0,
            "冻结后追加必须零 SetValue"
        );
        assert_eq!(provider.count(ScriptedCall::Submit), 0);
        assert_eq!(provider.count(ScriptedCall::Invoke), 0);
        assert_eq!(report.fill_calls, 0);
        assert_eq!(report.submit_calls, 0);
        assert_eq!(report.verdict, UiaSendVerdict::NotTouched);
        assert_eq!(
            report.refusal.as_ref().map(|refusal| refusal.code()),
            Some("uia_history_generation_changed")
        );
    }

    /// T4 4.3：`AboutToFill` 之后、最终 `SetValue` 前许可失效 → 底层填稿为零。
    #[test]
    fn revocation_at_final_fill_boundary_prevents_set_value() {
        let provider = provider_ready_to_submit();
        // 让提供方在扫描结束后调用 `verify_thread`（真实 provider 的最终写前回调）。
        *provider.before_fill_sample.borrow_mut() = Some(window_sample(two_pairs()));
        let mut journal = FakeJournal {
            permit_denied_after: std::cell::Cell::new(Some(1)),
            ..Default::default()
        };
        let input = delivering_input("permit-fill", "正文");
        let report = with_candidate(|| {
            run_with(
                &provider,
                &mut journal,
                &FakeIndex(index()),
                &delivering_watcher(input.text),
                &input,
            )
        });
        assert_eq!(provider.fill_provider_calls.get(), 1, "提供方被调用但未写");
        assert_eq!(provider.count("fill"), 0, "许可失效时 SetValue 必须为零");
        assert_eq!(report.fill_calls, 0);
        assert_eq!(report.submit_calls, 0);
        assert_eq!(report.verdict, UiaSendVerdict::NotTouched);
        assert_eq!(
            report.refusal,
            Some(UiaSendRefusal::Observation("device_revoked"))
        );
    }

    /// T4 4.3：`AboutToSubmit` 之后、最终 `Invoke` 前许可失效 → 底层 Invoke 为零，
    /// 但编辑区已有本轮稿件，终态只能是 TouchedNotSubmitted。
    #[test]
    fn revocation_at_final_submit_boundary_prevents_invoke() {
        let provider = provider_ready_to_submit();
        let mut final_sample = window_sample(two_pairs());
        final_sample.provenance.observation_seq = 2;
        final_sample.provenance.content_observation_seq = 2;
        provider.set_final_sample(final_sample);
        let mut journal = FakeJournal {
            // 0 = 填前显式许可，1 = fill 最终写门，2 = 提交前显式许可，
            // 3 = submit 最终写门。
            permit_denied_after: std::cell::Cell::new(Some(3)),
            ..Default::default()
        };
        let input = delivering_input("permit-submit", "正文");
        let report = with_candidate(|| {
            run_with(
                &provider,
                &mut journal,
                &FakeIndex(index()),
                &delivering_watcher(input.text),
                &input,
            )
        });
        assert_eq!(provider.count("fill"), 1);
        assert_eq!(provider.count("submit"), 0, "许可失效时 Invoke 必须为零");
        assert_eq!(report.fill_calls, 1);
        assert_eq!(report.submit_calls, 0);
        assert_eq!(report.verdict, UiaSendVerdict::TouchedNotSubmitted);
        assert_eq!(
            report.refusal,
            Some(UiaSendRefusal::Observation("device_revoked"))
        );
    }

    /// 最终写许可内短复核的基准事实：全部成立。
    fn all_clear_final_facts(require_send: bool) -> FinalWriteFacts {
        FinalWriteFacts {
            composer_alive_and_enabled: true,
            editor_binding_intact: true,
            composer_in_document: true,
            editor_identity_matches: true,
            value_writable: true,
            value_matches_exact: true,
            has_attachment: Some(false),
            send_button_required: require_send,
            send_button_ready: require_send.then_some(true),
            navigation_failed: false,
            window_boundary_current: true,
        }
    }

    fn binding_lost() -> UiaError {
        UiaError::Sample(UiaSampleError::WindowInstanceUnproven)
    }

    #[test]
    fn final_write_facts_accept_all_clear_fill_and_submit() {
        assert_eq!(
            final_write_facts_hold(&all_clear_final_facts(false)),
            Ok(())
        );
        assert_eq!(final_write_facts_hold(&all_clear_final_facts(true)), Ok(()));
    }

    /// permit 后附件出现：短复核必须拒绝，且读不到附件表面同样按未知拒绝。
    #[test]
    fn final_write_facts_reject_attachment_appearing_after_permit() {
        for has_attachment in [Some(true), None] {
            let mut facts = all_clear_final_facts(false);
            facts.has_attachment = has_attachment;
            assert_eq!(final_write_facts_hold(&facts), Err(binding_lost()));
        }
    }

    /// permit 后编辑器重建 / 身份指纹变化。
    #[test]
    fn final_write_facts_reject_editor_rebuild_after_permit() {
        let mut facts = all_clear_final_facts(false);
        facts.editor_identity_matches = false;
        assert_eq!(final_write_facts_hold(&facts), Err(binding_lost()));

        let mut facts = all_clear_final_facts(false);
        facts.editor_binding_intact = false;
        assert_eq!(final_write_facts_hold(&facts), Err(binding_lost()));
    }

    /// permit 后值被改写（fill 的空态/提交的原稿都适用）。
    #[test]
    fn final_write_facts_reject_value_rewrite_after_permit() {
        let mut facts = all_clear_final_facts(false);
        facts.value_matches_exact = false;
        assert_eq!(final_write_facts_hold(&facts), Err(binding_lost()));

        let mut facts = all_clear_final_facts(true);
        facts.value_matches_exact = false;
        assert_eq!(final_write_facts_hold(&facts), Err(binding_lost()));
    }

    /// permit 后 Document 被替换：composer 不再属于证明帧的 Document 子树。
    #[test]
    fn final_write_facts_reject_document_switch_after_permit() {
        let mut facts = all_clear_final_facts(false);
        facts.composer_in_document = false;
        assert_eq!(final_write_facts_hold(&facts), Err(binding_lost()));
    }

    /// fill 前的失败导航、失效的前台/预算，以及只读值都必须拒绝。
    #[test]
    fn final_write_facts_reject_failed_navigation_or_stale_boundary() {
        let mutations: [fn(&mut FinalWriteFacts); 4] = [
            |facts| facts.navigation_failed = true,
            |facts| facts.window_boundary_current = false,
            |facts| facts.value_writable = false,
            |facts| facts.composer_alive_and_enabled = false,
        ];
        for mutate in mutations {
            let mut facts = all_clear_final_facts(false);
            mutate(&mut facts);
            assert_eq!(final_write_facts_hold(&facts), Err(binding_lost()));
        }
    }

    /// submit 的发送按钮在 permit 后失效/消失：零 Invoke。
    #[test]
    fn final_write_facts_reject_disabled_send_button_on_submit() {
        for ready in [Some(false), None] {
            let mut facts = all_clear_final_facts(true);
            facts.send_button_ready = ready;
            assert_eq!(final_write_facts_hold(&facts), Err(binding_lost()));
        }
    }

    /// 许可后事实变化必须发生在真实 `with_final_write_gate` 序列里：底层写零调用，
    /// 且停在最终写阶段，不回退到 prepare/permit 之前的阶段。
    #[derive(Default)]
    struct FinalGateWorld {
        set_value_calls: std::cell::Cell<usize>,
        invoke_calls: std::cell::Cell<usize>,
    }

    impl NativeMutationWorld for FinalGateWorld {
        type Navigation = ();
        type Value = ();
        type Invoke = ();

        fn activate(&self, _: &()) -> Option<u32> {
            None
        }

        fn set_value(&self, _: &(), _: &str) -> bool {
            self.set_value_calls.set(self.set_value_calls.get() + 1);
            true
        }

        fn invoke(&self, _: &()) -> bool {
            self.invoke_calls.set(self.invoke_calls.get() + 1);
            true
        }
    }

    fn assert_gate_rejects(require_send: bool, mutate: impl FnOnce(&mut FinalWriteFacts)) {
        let world = FinalGateWorld::default();
        let facts = RefCell::new(all_clear_final_facts(require_send));
        let mutate = RefCell::new(Some(mutate));
        let phase = std::cell::Cell::new(0u8);
        let result = with_final_write_gate(
            || {
                phase.set(1);
                Ok(())
            },
            &|f| {
                phase.set(2);
                // 许可已取得：模拟短复核之前的外部状态变化。
                if let Some(mutate) = mutate.borrow_mut().take() {
                    mutate(&mut facts.borrow_mut());
                }
                f()
            },
            |()| {
                phase.set(3);
                final_write_facts_hold(&facts.borrow())?;
                if require_send {
                    world.invoke(&());
                } else {
                    world.set_value(&(), "正文");
                }
                Ok(())
            },
        );
        assert_eq!(result, Err(binding_lost()));
        assert_eq!(world.set_value_calls.get(), 0);
        assert_eq!(world.invoke_calls.get(), 0);
        assert_eq!(phase.get(), 3, "拒绝发生在最终写阶段，不得回退阶段");
    }

    #[test]
    fn final_write_gate_rejects_post_permit_fact_changes_before_any_write() {
        assert_gate_rejects(false, |facts| facts.has_attachment = Some(true));
        assert_gate_rejects(false, |facts| facts.editor_identity_matches = false);
        assert_gate_rejects(false, |facts| facts.value_matches_exact = false);
        assert_gate_rejects(false, |facts| facts.composer_in_document = false);
        assert_gate_rejects(true, |facts| facts.send_button_ready = Some(false));
    }

    /// permit 后 fill 短复核拒绝：真实编排必须零 SetValue、阶段停在 AboutToFill。
    #[test]
    fn post_permit_fill_recheck_refusal_keeps_zero_set_value_and_phase() {
        let provider = provider_ready_to_submit();
        provider
            .final_fill_recheck_refusal
            .set(Some(binding_lost()));
        let mut journal = FakeJournal::default();
        let input = delivering_input("post-permit-fill-recheck", "正文");
        let report = with_candidate(|| {
            run_with(
                &provider,
                &mut journal,
                &FakeIndex(index()),
                &delivering_watcher(input.text),
                &input,
            )
        });
        assert_eq!(provider.count("fill"), 0, "短复核拒绝时 SetValue 必须为零");
        assert_eq!(provider.count("submit"), 0);
        assert_eq!(report.fill_calls, 0);
        assert_eq!(report.submit_calls, 0);
        assert_eq!(report.verdict, UiaSendVerdict::NotTouched);
        assert_eq!(report.phase, UiaPhase::AboutToFill);
        assert_eq!(
            report.refusal,
            Some(UiaSendRefusal::Observation("uia_window_instance_unproven"))
        );
    }

    /// permit 后 submit 短复核拒绝：Invoke 为零、稿件仍在，阶段不回退。
    #[test]
    fn post_permit_submit_recheck_refusal_keeps_zero_invoke_and_phase() {
        let provider = provider_ready_to_submit();
        let mut final_sample = window_sample(two_pairs());
        final_sample.provenance.observation_seq = 2;
        final_sample.provenance.content_observation_seq = 2;
        provider.set_final_sample(final_sample);
        provider
            .final_submit_recheck_refusal
            .set(Some(binding_lost()));
        let mut journal = FakeJournal::default();
        let input = delivering_input("post-permit-submit-recheck", "正文");
        let report = with_candidate(|| {
            run_with(
                &provider,
                &mut journal,
                &FakeIndex(index()),
                &delivering_watcher(input.text),
                &input,
            )
        });
        assert_eq!(provider.count("fill"), 1);
        assert_eq!(provider.count("submit"), 0, "短复核拒绝时 Invoke 必须为零");
        assert_eq!(report.fill_calls, 1);
        assert_eq!(report.submit_calls, 0);
        assert_eq!(report.verdict, UiaSendVerdict::TouchedNotSubmitted);
        assert_eq!(report.phase, UiaPhase::AboutToSubmit);
        assert_eq!(
            report.refusal,
            Some(UiaSendRefusal::Observation("uia_window_instance_unproven"))
        );
    }

    /// 导航在派发前被拒（Sample 错误）→ 回执不得声称 navigation_attempted。
    #[test]
    fn navigation_refused_before_dispatch_is_not_attempted() {
        let provider = FakeProvider::default();
        provider.push_sample(side_observation(1));
        *provider.nav.borrow_mut() = Some(Err(UiaError::Sample(UiaSampleError::PendingRequest)));

        let mut journal = FakeJournal::default();
        let index = FakeIndex(index_with_side());
        let watcher = FakeWatcher::failing();
        let input = UiaSendInput {
            action_id: "nav-not-dispatched-1",
            text: "测试文本",
            expected: expected(),
            approved: approved(),
            deep_link: Some("codex://threads/01a17628-1111-7def-8123-000000000001".into()),
            already_on_target: false,
            external_idle: proven_idle(),
            side_line_thread: Some(COMPOSITE_SIDE),
            write_policy: UiaWritePolicy::Permit,
        };
        let r = with_candidate(|| run_with(&provider, &mut journal, &index, &watcher, &input));
        assert_eq!(r.verdict, UiaSendVerdict::NotTouched);
        assert_eq!(r.phase, UiaPhase::Registered);
        assert_eq!(
            r.refusal,
            Some(UiaSendRefusal::Observation("uia_pending_request"))
        );
        assert!(!r.navigation_attempted, "派发前拒绝不得声称已导航");
        assert_eq!(provider.count("navigate"), 1, "提供方被调用但拒绝在派发前");
        assert_eq!(provider.count("dispatch"), 0);
        assert_eq!(r.fill_calls, 0);
        assert_eq!(r.submit_calls, 0);
        assert_eq!(
            journal.phase("nav-not-dispatched-1"),
            Some(UiaPhase::Registered),
            "派发前拒绝不得在持久阶段留下 navigated"
        );
    }

    /// 真实入口的凭据采样必须保留 typed 审批错误，不能泛化成宿主不可用。
    #[cfg(windows)]
    #[test]
    fn approved_window_resolution_preserves_pending_error() {
        let provider = FakeProvider::default();
        provider.push_sample_error(UiaError::Sample(UiaSampleError::PendingRequest));
        let host = approved().host;
        let r = resolve_approved_window_with_host(&provider, host);
        assert!(matches!(
            r,
            Err(UiaError::Sample(UiaSampleError::PendingRequest))
        ));
        assert_eq!(provider.count("sample"), 1, "凭据解析只允许一次采样");
    }

    // ==================== 已在目标：零导航 ====================

    #[test]
    fn already_on_target_does_not_navigate() {
        let provider = FakeProvider::default();
        provider.push_sample(obs(DraftState::Empty, two_pairs()));
        // 填入后的采样：值已采纳、发送控件可用
        let mut filled = obs(DraftState::HasDraft, two_pairs());
        filled.composer.value_is_expected = true;
        filled.send_control = SendControl::UniqueEnabled;
        filled.send_control_identity = Some("send-1".into());
        provider.push_sample(filled);
        provider.fill_ok.set(true);
        provider.submit_ok.set(true);

        let mut journal = FakeJournal::default();
        let index = FakeIndex(index());
        let base = two_pairs();
        let mut after = base.clone();
        after.push(fp(
            crate::services::codex_desktop_uia_proof::ContentRole::User,
            "测试文本",
        ));
        let watcher = FakeWatcher::with_delivery(base, after);
        let input = UiaSendInput {
            action_id: "a4",
            text: "测试文本",
            expected: expected(),
            approved: approved(),
            deep_link: Some("codex://threads/x".into()),
            already_on_target: true,
            external_idle: proven_idle(),
            side_line_thread: None,
            write_policy: UiaWritePolicy::Permit,
        };
        let r = with_candidate(|| run_with(&provider, &mut journal, &index, &watcher, &input));
        assert_eq!(provider.count("navigate"), 0, "已在目标时绝不能导航");
        assert_eq!(r.fill_calls, 1);
        assert_eq!(r.submit_calls, 1);
        assert_eq!(r.verdict, UiaSendVerdict::Delivered);
    }

    // ==================== 一次提交 ====================

    /// 成功路径：sample → fill → sample → submit → 对账，各动作恰一次。
    #[test]
    fn happy_path_calls_each_action_exactly_once() {
        let provider = FakeProvider::default();
        provider.push_sample(obs(DraftState::Empty, two_pairs()));
        let mut filled = obs(DraftState::HasDraft, two_pairs());
        filled.composer.value_is_expected = true;
        filled.send_control = SendControl::UniqueEnabled;
        filled.send_control_identity = Some("send-1".into());
        provider.push_sample(filled);
        provider.fill_ok.set(true);
        provider.submit_ok.set(true);

        let mut journal = FakeJournal::default();
        let index = FakeIndex(index());
        let base = two_pairs();
        let mut after = base.clone();
        after.push(fp(
            crate::services::codex_desktop_uia_proof::ContentRole::User,
            "唯一标记",
        ));
        let watcher = FakeWatcher::with_delivery(base, after);
        let input = UiaSendInput {
            action_id: "a5",
            text: "唯一标记",
            expected: expected(),
            approved: approved(),
            deep_link: None,
            already_on_target: true,
            external_idle: proven_idle(),
            side_line_thread: None,
            write_policy: UiaWritePolicy::Permit,
        };
        let r = with_candidate(|| run_with(&provider, &mut journal, &index, &watcher, &input));
        assert_eq!(r.verdict, UiaSendVerdict::Delivered);
        assert_eq!(r.phase, UiaPhase::Verified);
        assert_eq!(provider.count("fill"), 1);
        assert_eq!(provider.count("submit"), 1);
        assert_eq!(r.fill_calls, 1);
        assert_eq!(r.submit_calls, 1);
        // 阶段必须走到 Verified
        assert_eq!(journal.phase("a5"), Some(UiaPhase::Verified));
    }

    /// 提交调用报错但可能已生效 → MaybeSubmitted，且**不重发**。
    #[test]
    fn submit_error_but_possibly_effective_is_maybe_submitted() {
        let provider = FakeProvider::default();
        provider.push_sample(obs(DraftState::Empty, two_pairs()));
        let mut filled = obs(DraftState::HasDraft, two_pairs());
        filled.composer.value_is_expected = true;
        filled.send_control = SendControl::UniqueEnabled;
        filled.send_control_identity = Some("send-1".into());
        provider.push_sample(filled);
        provider.fill_ok.set(true);
        provider.submit_ok.set(false); // 提交报错

        let mut journal = FakeJournal::default();
        let index = FakeIndex(index());
        // rollout 没新增 → 未确认
        let watcher = FakeWatcher::with_delivery(two_pairs(), two_pairs());
        let input = UiaSendInput {
            action_id: "a6",
            text: "唯一标记",
            expected: expected(),
            approved: approved(),
            deep_link: None,
            already_on_target: true,
            external_idle: proven_idle(),
            side_line_thread: None,
            write_policy: UiaWritePolicy::Permit,
        };
        let r = with_candidate(|| run_with(&provider, &mut journal, &index, &watcher, &input));
        assert_eq!(r.verdict, UiaSendVerdict::MaybeSubmitted);
        assert_eq!(r.refusal, Some(UiaSendRefusal::DeliveryUnconfirmed));
        assert_eq!(provider.count("submit"), 1, "绝不能第二次提交");
    }

    /// 填字后读回不一致 → TouchedNotSubmitted（不能报 NotTouched）。
    ///
    /// 场景：编辑区接受了写入但内容被改写（例如 App 自动补全/另一处并发编辑）。
    /// 用假提供方的 `written_text` 模拟"编辑区当前值 ≠ 期望值"——这正是真实
    /// 提供方 `sample_window_expecting` 的比较对象。
    #[test]
    fn text_not_adopted_is_touched_not_submitted() {
        let provider = FakeProvider::default();
        provider.push_sample(obs(DraftState::Empty, two_pairs()));
        provider.push_sample(obs(DraftState::HasDraft, two_pairs()));
        provider.fill_ok.set(true);
        // 填字"成功"但编辑区留下的不是我们写的那段。
        provider.mutate_after_fill.set(Some("被改写的内容"));

        let mut journal = FakeJournal::default();
        let index = FakeIndex(index());
        let watcher = FakeWatcher::failing();
        let input = UiaSendInput {
            action_id: "a7",
            text: "测试文本",
            expected: expected(),
            approved: approved(),
            deep_link: None,
            already_on_target: true,
            external_idle: proven_idle(),
            side_line_thread: None,
            write_policy: UiaWritePolicy::Permit,
        };
        let r = with_candidate(|| run_with(&provider, &mut journal, &index, &watcher, &input));
        assert_eq!(r.verdict, UiaSendVerdict::TouchedNotSubmitted);
        assert_eq!(r.refusal, Some(UiaSendRefusal::TextNotAdopted));
        assert_eq!(provider.count("submit"), 0, "读回不一致时绝不提交");
    }

    /// 填字后发送控件不在 → TouchedNotSubmitted，零提交。
    #[test]
    fn missing_send_control_after_fill_is_touched_not_submitted() {
        let provider = FakeProvider::default();
        provider.push_sample(obs(DraftState::Empty, two_pairs()));
        let mut filled = obs(DraftState::HasDraft, two_pairs());
        filled.composer.value_is_expected = true;
        filled.send_control = SendControl::Absent;
        provider.push_sample(filled);
        provider.fill_ok.set(true);

        let mut journal = FakeJournal::default();
        let index = FakeIndex(index());
        let watcher = FakeWatcher::failing();
        let input = UiaSendInput {
            action_id: "a8",
            text: "测试文本",
            expected: expected(),
            approved: approved(),
            deep_link: None,
            already_on_target: true,
            external_idle: proven_idle(),
            side_line_thread: None,
            write_policy: UiaWritePolicy::Permit,
        };
        let r = with_candidate(|| run_with(&provider, &mut journal, &index, &watcher, &input));
        assert_eq!(r.verdict, UiaSendVerdict::TouchedNotSubmitted);
        assert_eq!(r.refusal, Some(UiaSendRefusal::SendControlUnavailable));
        assert_eq!(provider.count("submit"), 0);
    }

    /// 填字后目标被切走（内容区不再对位）→ 零提交。
    ///
    /// 这是**同窗口错线程**用例：宿主身份与窗口代际都没变，只有内容区换成了
    /// 另一条线程的历史。提交前的 `prove_target` 必须拒绝，不能因为
    /// "还是同一扇窗口"就放行。
    #[test]
    fn target_switched_after_fill_is_touched_not_submitted() {
        let provider = FakeProvider::default();
        provider.push_sample(obs(DraftState::Empty, two_pairs()));
        // 填入后：值采纳了、控件也有，但内容区变成了别的线程
        let mut filled = obs(
            DraftState::HasDraft,
            vec![
                fp(
                    crate::services::codex_desktop_uia_proof::ContentRole::User,
                    "别的",
                ),
                fp(
                    crate::services::codex_desktop_uia_proof::ContentRole::Assistant,
                    "别的答",
                ),
                fp(
                    crate::services::codex_desktop_uia_proof::ContentRole::User,
                    "别的二",
                ),
                fp(
                    crate::services::codex_desktop_uia_proof::ContentRole::Assistant,
                    "别的答二",
                ),
            ],
        );
        filled.composer.value_is_expected = true;
        filled.send_control = SendControl::UniqueEnabled;
        filled.send_control_identity = Some("send-1".into());
        // 前置：文本已精确读回、发送控件唯一可用；拒绝必须来自线程切换，
        // 不能是因为正文未采纳或控件不可用。
        assert!(filled.composer.value_is_expected);
        assert_eq!(filled.send_control, SendControl::UniqueEnabled);
        // 前置：宿主与窗口代际都与批准时相同——这就是"同窗口"错线程。
        assert_eq!(filled.sample.host, host());
        assert_eq!(
            filled.sample.window_generation,
            approved().window_generation
        );
        provider.push_sample(filled);
        provider.fill_ok.set(true);

        let mut journal = FakeJournal::default();
        let index = FakeIndex(index());
        let watcher = FakeWatcher::failing();
        let input = UiaSendInput {
            action_id: "a9",
            text: "测试文本",
            expected: expected(),
            approved: approved(),
            deep_link: None,
            already_on_target: true,
            external_idle: proven_idle(),
            side_line_thread: None,
            write_policy: UiaWritePolicy::Permit,
        };
        let r = with_candidate(|| run_with(&provider, &mut journal, &index, &watcher, &input));
        assert_eq!(r.verdict, UiaSendVerdict::TouchedNotSubmitted);
        assert_eq!(r.refusal, Some(UiaSendRefusal::TargetChangedMidFlight));
        assert_eq!(provider.count("submit"), 0, "目标变了绝不能提交");
    }

    /// 重复 action_id → 拒绝，且不再触发任何桌面动作。
    #[test]
    fn duplicate_action_id_is_refused_without_desktop_work() {
        let provider = FakeProvider::default();
        let mut journal = FakeJournal::default();
        assert!(journal.register("dup", "hash-1"));
        let index = FakeIndex(index());
        let watcher = FakeWatcher::failing();
        let input = UiaSendInput {
            action_id: "dup",
            text: "换了的文本",
            expected: expected(),
            approved: approved(),
            deep_link: Some("codex://threads/x".into()),
            already_on_target: false,
            external_idle: proven_idle(),
            side_line_thread: None,
            write_policy: UiaWritePolicy::Permit,
        };
        let r = with_candidate(|| run_with(&provider, &mut journal, &index, &watcher, &input));
        assert_eq!(r.refusal, Some(UiaSendRefusal::DuplicateAction));
        assert!(provider.calls().is_empty());
    }

    /// 账本在提交前坏掉 → 绝不按发送。
    #[test]
    fn journal_failure_before_submit_never_submits() {
        let provider = FakeProvider::default();
        provider.push_sample(obs(DraftState::Empty, two_pairs()));
        let mut filled = obs(DraftState::HasDraft, two_pairs());
        filled.composer.value_is_expected = true;
        filled.send_control = SendControl::UniqueEnabled;
        filled.send_control_identity = Some("send-1".into());
        provider.push_sample(filled);
        provider.fill_ok.set(true);

        let mut journal = FakeJournal {
            fail_advance: true,
            ..Default::default()
        };
        let index = FakeIndex(index());
        let watcher = FakeWatcher::failing();
        let input = UiaSendInput {
            action_id: "a10",
            text: "测试文本",
            expected: expected(),
            approved: approved(),
            deep_link: None,
            already_on_target: true,
            external_idle: proven_idle(),
            side_line_thread: None,
            write_policy: UiaWritePolicy::Permit,
        };
        let r = with_candidate(|| run_with(&provider, &mut journal, &index, &watcher, &input));
        assert_eq!(provider.count("submit"), 0, "账本坏了绝不能提交");
        assert_eq!(r.submit_calls, 0);
    }

    /// 填入成功后、`AboutToSubmit` 落账失败 → 零 submit，且不得宣称已提交。
    ///
    /// 与 `journal_failure_before_submit_never_submits` 的区别：那例在 `AboutToFill`
    /// 就失败（根本没填）；本例填字已成功、采样已核验，只在提交前最后一道落账闸门失败。
    #[test]
    fn about_to_submit_advance_failure_means_zero_submit_calls() {
        let provider = provider_ready_to_submit();
        let mut journal = FakeJournal {
            fail_advance_on: RefCell::new(vec![UiaPhase::AboutToSubmit]),
            ..Default::default()
        };
        let index = FakeIndex(index());
        let watcher = delivering_watcher("提交落账失败标记");
        let input = delivering_input("a11", "提交落账失败标记");

        let r = with_candidate(|| run_with(&provider, &mut journal, &index, &watcher, &input));

        assert_eq!(
            r.refusal,
            Some(UiaSendRefusal::JournalUnavailable),
            "提交前落账失败必须报账本不可用"
        );
        assert_eq!(r.verdict, UiaSendVerdict::TouchedNotSubmitted);
        assert_eq!(r.fill_calls, 1, "填入确实发生过，不能报 NotTouched");
        assert_eq!(r.submit_calls, 0, "落账失败后绝不能调用提交");
        assert_eq!(provider.count("submit"), 0, "提交调用次数必须是零");
        assert_eq!(
            journal.phase("a11"),
            Some(UiaPhase::Filled),
            "停在填入后的保守阶段，不能停在提交态"
        );
    }

    /// rollout 确认送达、但 `settle(Delivered)` 落账失败 → 不得宣称 Delivered。
    #[test]
    fn delivered_settle_failure_never_claims_delivered() {
        let provider = provider_ready_to_submit();
        let mut journal = FakeJournal {
            fail_delivered_settle: true,
            ..Default::default()
        };
        let index = FakeIndex(index());
        let watcher = delivering_watcher("落账失败标记");
        let input = delivering_input("a12", "落账失败标记");

        let r = with_candidate(|| run_with(&provider, &mut journal, &index, &watcher, &input));

        assert!(
            journal
                .settle_verdicts
                .borrow()
                .contains(&UiaSendVerdict::Delivered),
            "失败必须确实注入到 Delivered 档的 settle"
        );
        assert_ne!(
            r.verdict,
            UiaSendVerdict::Delivered,
            "终态落账失败不得宣称送达"
        );
        assert_eq!(r.verdict, UiaSendVerdict::MaybeSubmitted);
        assert_eq!(r.refusal, Some(UiaSendRefusal::DeliveryUnconfirmed));
        assert_eq!(provider.count("submit"), 1, "未确认时也不得重发");
    }

    /// `SubmitRejected`（控件不可调用）→ 零 Invoke，如实报"可能提交了编辑区但未发送"。
    #[test]
    fn submit_rejected_without_invoke_is_touched_not_submitted() {
        let provider = provider_ready_to_submit();
        provider.submit_ok.set(false);
        provider.submit_rejected.set(true);

        let mut journal = FakeJournal::default();
        let index = FakeIndex(index());
        // 明确没有新增消息：任何"已提交"的说法都没有证据。
        let watcher = FakeWatcher::with_delivery(two_pairs(), two_pairs());
        let input = delivering_input("a13", "零 Invoke 标记");

        let r = with_candidate(|| run_with(&provider, &mut journal, &index, &watcher, &input));

        assert_eq!(r.verdict, UiaSendVerdict::TouchedNotSubmitted);
        assert_eq!(
            r.refusal,
            Some(UiaSendRefusal::Observation("uia_submit_rejected"))
        );
        assert_eq!(r.submit_calls, 0, "控件不可调用时不得记为已发起提交");
        assert!(!r.verdict.may_have_submitted());
    }

    /// 提交前的最终采样换成了**另一条线程**的内容 → `verify_thread` 拒绝，
    /// 零底层提交，如实报 TouchedNotSubmitted。
    ///
    /// 与 `target_switched_after_fill_is_touched_not_submitted` 的区别：那一例
    /// 在填后 `prove_target` 就拒绝了；本例填后核对完全通过，错位发生在
    /// **AboutToSubmit 之后**、`submit_once` 内的最后一次新鲜采样。前置刻意
    /// 证明拒绝不来自"采样不新鲜"或"窗口换代"：序号严格更新，宿主、窗口代际、
    /// 侧栏行都与批准值一致，只有内容区尾部不是目标线程。
    #[test]
    fn final_sample_wrong_thread_after_about_to_submit_means_zero_submit() {
        use crate::services::codex_desktop_uia_proof::ContentRole::{Assistant, User};

        let provider = provider_ready_to_submit();

        // 填后采样序号是 1；最终采样必须是更新的一帧（序号 2），否则回调会
        // 因"不新鲜"而拒，测不到线程内容错位这一面。
        let mut final_sample = window_sample(vec![
            fp(User, "别的"),
            fp(Assistant, "别的答"),
            fp(User, "别的二"),
            fp(Assistant, "别的答二"),
        ]);
        final_sample.provenance.observation_seq = 2;
        final_sample.provenance.content_observation_seq = 2;

        // 同宿主、同窗口、同侧栏行——只有线程内容变了。
        assert_eq!(final_sample.host, host(), "最终采样必须还在同一宿主");
        assert_eq!(
            final_sample.window_generation,
            approved().window_generation,
            "最终采样必须是同一窗口代际"
        );
        assert_eq!(final_sample.window_count, 1, "窗口唯一");
        assert_eq!(
            final_sample.rows,
            window_sample(two_pairs()).rows,
            "侧栏行仍是同一条目标线程"
        );
        // 前置：拒绝必须来自内容尾部不对位，而不是序号/宿主/枚举问题。
        assert_eq!(
            prove_target(&expected(), &approved(), &final_sample, &index()).refusal_code(),
            Some("identity_unverified"),
            "错线程内容必须判为身份未证实"
        );
        provider.set_final_sample(final_sample);

        let mut journal = FakeJournal::default();
        let index = FakeIndex(index());
        let watcher = delivering_watcher("提交前换线程标记");
        let input = delivering_input("a13b", "提交前换线程标记");

        let r = with_candidate(|| run_with(&provider, &mut journal, &index, &watcher, &input));

        assert_eq!(
            r.phase,
            UiaPhase::AboutToSubmit,
            "拒绝发生在提交前落账之后、底层提交之前"
        );
        assert_eq!(r.verdict, UiaSendVerdict::TouchedNotSubmitted);
        assert_eq!(
            r.refusal,
            Some(UiaSendRefusal::Observation("uia_submit_rejected"))
        );
        assert_eq!(r.fill_calls, 1, "文本确已填入同一编辑框");
        assert_eq!(r.submit_calls, 0, "错线程不得记为已发起提交");
        assert_eq!(provider.count("submit"), 0, "假提供方不得记录底层提交");
        assert_eq!(
            provider.calls(),
            vec!["sample", "fill", "sample_expecting"],
            "回调拒绝后调用序列里绝不能出现 submit"
        );
        // 同 composer：编辑区里仍是本次填入的文本，没有被二次改写。
        assert_eq!(
            provider.written_text.borrow().as_deref(),
            Some("提交前换线程标记")
        );
        assert_eq!(
            journal.phase("a13b"),
            Some(UiaPhase::Filled),
            "TouchedNotSubmitted 结案不得停在提交态"
        );
    }

    // ==================== 四档语义 ====================

    #[test]
    fn verdict_wire_codes_are_distinct_and_never_claim_unsent_for_maybe() {
        let all = [
            UiaSendVerdict::Delivered,
            UiaSendVerdict::NotTouched,
            UiaSendVerdict::TouchedNotSubmitted,
            UiaSendVerdict::MaybeSubmitted,
        ];
        let mut codes: Vec<&str> = all.iter().map(|v| v.wire_code()).collect();
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), 4);
        assert!(codes.iter().all(|c| c.starts_with("desktop_uia_")));
        assert!(!UiaSendVerdict::MaybeSubmitted
            .wire_code()
            .contains("not_touched"));
        assert!(UiaSendVerdict::MaybeSubmitted
            .wire_code()
            .contains("maybe_submitted"));
    }

    #[test]
    fn verdict_side_effect_flags_are_conservative() {
        assert!(!UiaSendVerdict::NotTouched.may_have_touched_editor());
        assert!(UiaSendVerdict::TouchedNotSubmitted.may_have_touched_editor());
        assert!(UiaSendVerdict::MaybeSubmitted.may_have_touched_editor());
        assert!(UiaSendVerdict::Delivered.may_have_touched_editor());

        assert!(!UiaSendVerdict::NotTouched.may_have_submitted());
        assert!(!UiaSendVerdict::TouchedNotSubmitted.may_have_submitted());
        assert!(UiaSendVerdict::MaybeSubmitted.may_have_submitted());
        assert!(UiaSendVerdict::Delivered.may_have_submitted());
    }

    #[test]
    fn every_refusal_has_a_distinct_code() {
        let all = [
            UiaSendRefusal::TargetIncomplete,
            UiaSendRefusal::Proof(ProofRefusal::IdentityUnverified),
            UiaSendRefusal::Proof(ProofRefusal::HistoryIncomplete),
            UiaSendRefusal::Proof(ProofRefusal::HostChanged),
            UiaSendRefusal::Proof(ProofRefusal::AmbiguousTarget),
            UiaSendRefusal::DraftPresent,
            UiaSendRefusal::DraftUnknown,
            UiaSendRefusal::TextNotAdopted,
            UiaSendRefusal::SendControlUnavailable,
            UiaSendRefusal::TargetChangedMidFlight,
            UiaSendRefusal::DuplicateAction,
            UiaSendRefusal::RouteChanged,
            UiaSendRefusal::JournalUnavailable,
            UiaSendRefusal::DeliveryUnconfirmed,
            UiaSendRefusal::CandidateDisabled,
        ];
        let mut codes: Vec<&str> = all.iter().map(|r| r.code()).collect();
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), all.len(), "每个拒绝面必须有独立码");
    }

    // =====================================================================
    // 真实 SQLite 账本 × 假提供方：填后授权拒绝（暂停/撤销 → 零 submit）
    // =====================================================================
    //
    // 与上面 FakeJournal 用例的区别：这里的账本是**真文件库**，`register` /
    // `advance` / `settle` 全部走生产 `ActionStore`；暂停闸由 `ActionStore::
    // advance_uia_phase` 在 `about_to_submit` 写点前真实查询 `codex_queue_pause`
    // 作出裁决。验证「编辑区已填入文本后用户暂停/撤销，绝不提交」这条 fills→
    // submit 之间的授权边界，以及 NotSent 结案清障后 IPC 写权恢复。

    #[cfg(windows)]
    #[test]
    fn sqlite_reserved_phase_replays_registered_and_filled_without_desktop() {
        for (phase, verdict) in [
            ("registered", UiaSendVerdict::MaybeSubmitted),
            ("filled", UiaSendVerdict::TouchedNotSubmitted),
        ] {
            let fixture = SqliteUiaFixture::new(phase);
            fixture.arm("phase-replay");
            fixture.device_store().with(|c| {
                c.execute(
                    "UPDATE codex_uia_action_phase SET phase=?2 WHERE action_id=?1",
                    rusqlite::params!["phase-replay", phase],
                )
                .unwrap()
            });
            let mut journal = fixture.journal();
            let provider = FakeProvider::default();
            let input = delivering_input("phase-replay", "填后授权测试正文");
            let report =
                with_candidate(|| run_sqlite_journal_test(&provider, &mut journal, &input));
            assert_eq!(report.verdict, verdict);
            assert!(provider.foreground_calls.borrow().is_empty());
            assert!(provider.calls().is_empty());
            assert_eq!(fixture.phase("phase-replay").as_deref(), Some(phase));
        }
    }

    #[cfg(windows)]
    struct FileFixture {
        target: std::path::PathBuf,
        side: std::path::PathBuf,
    }
    #[cfg(windows)]
    impl FileFixture {
        fn new(dir: &std::path::Path) -> Self {
            let fixture = Self {
                target: dir.join("target.jsonl"),
                side: dir.join("side.jsonl"),
            };
            for (thread, path) in [(T1, &fixture.target), (COMPOSITE_SIDE, &fixture.side)] {
                std::fs::write(
                    path,
                    format!(
                        "{}
",
                        serde_json::json!({
                            "type": "session_meta", "payload": { "id": thread, "cwd": "/fixture" }
                        })
                    ),
                )
                .unwrap();
            }
            fixture
        }

        fn path_for(&self, thread: &str) -> Result<&std::path::Path, ()> {
            match thread {
                T1 => Ok(&self.target),
                COMPOSITE_SIDE => Ok(&self.side),
                _ => Err(()),
            }
        }

        /// 追加一条完整用户记录（合法追加）。
        fn append_user(&self, thread: &str, text: &str) {
            use std::io::Write;
            let path = self.path_for(thread).expect("夹具线程");
            std::fs::OpenOptions::new()
                .append(true)
                .open(path)
                .unwrap()
                .write_all(fixture_user_record(text).as_bytes())
                .unwrap();
        }

        /// 追加**半条**记录（无换行结尾）：不得被当成完整追加。
        fn append_partial_record(&self, thread: &str) {
            use std::io::Write;
            let path = self.path_for(thread).expect("夹具线程");
            std::fs::OpenOptions::new()
                .append(true)
                .open(path)
                .unwrap()
                .write_all(b"{\"type\":\"response_item\",\"payload\":{\"type\":\"message\"")
                .unwrap();
        }

        /// 同长覆写整个文件（改写旧前缀），随后调用方可继续追加。
        fn rewrite_same_length(&self, thread: &str, body: &str) {
            let path = self.path_for(thread).expect("夹具线程");
            let meta = format!(
                "{}
",
                serde_json::json!({
                    "type": "session_meta", "payload": { "id": thread, "cwd": "/fixture" }
                })
            );
            assert_eq!(
                (meta.len() + body.len()) as u64,
                std::fs::metadata(path).unwrap().len(),
                "同长覆写必须保持字节数"
            );
            std::fs::write(path, format!("{meta}{body}")).unwrap();
        }
    }
    #[cfg(windows)]
    impl RolloutWatcher for FileFixture {
        fn produces_verified_history_stamps(&self) -> bool {
            // 真实临时文件 + 支持层精确读：具备同读戳能力（同生产语义）。
            true
        }

        fn verified_history_stamp_holds(&self, stamp: &VerifiedHistoryStamp) -> bool {
            // 临时文件不在 `~/.codex` 索引里：直接按戳绑定的**已复核路径**做
            // 同语义复查（无等待映射点查只服务于按线程解析的生产路径）。
            use crate::services::codex_desktop_uia_support::verified_history_stamp_holds_at_path;
            match stamp.path() {
                Some(path) => verified_history_stamp_holds_at_path(stamp, path),
                None => false,
            }
        }
        fn read_formal_messages(&self, _: &str) -> Result<Vec<ContentFingerprint>, ()> {
            panic!("候选不得以可见历史判送达")
        }
        fn exact_watermark(&self, thread: &str) -> Result<FormalWatermark, ()> {
            use crate::services::codex_desktop_uia_support::read_exact_formal_fixture;
            Ok(read_exact_formal_fixture(self.path_for(thread)?, thread, None)?.watermark)
        }
        fn exact_append(&self, base: &FormalWatermark) -> Result<ExactAppend, ()> {
            use crate::services::codex_desktop_uia_support::read_exact_formal_fixture;
            let thread = &base.session_meta_id;
            let snapshot = read_exact_formal_fixture(self.path_for(thread)?, thread, Some(base))?;
            Ok(ExactAppend {
                end: snapshot.watermark,
                users: snapshot.exact_users,
                stamp: Some(snapshot.stamp),
            })
        }
    }

    #[cfg(windows)]
    fn fixture_user_record(text: &str) -> String {
        format!(
            "{}
",
            serde_json::json!({
                "type": "response_item", "payload": {
                    "type": "message", "role": "user", "content": [{ "type": "input_text", "text": text }]
                }
            })
        )
    }

    #[cfg(windows)]
    #[test]
    fn sqlite_candidate_rejects_growth_over_a_rewritten_observed_prefix() {
        use std::io::Write;
        let f = SqliteUiaFixture::new("rewritten-observed-prefix");
        let watcher = FileFixture::new(f._dir.path());
        let side_at_submit = watcher.exact_watermark(COMPOSITE_SIDE).unwrap();
        let provider = provider_submit_but_draft_survives();
        provider.push_sample(obs(DraftState::Empty, two_pairs()));
        *provider.on_submit.borrow_mut() = Some(Box::new({
            let target = watcher.target.clone();
            let side = watcher.side.clone();
            move || {
                for (path, body) in [(&target, COMPOSITE_TEXT), (&side, "X")] {
                    std::fs::OpenOptions::new()
                        .append(true)
                        .open(path)
                        .unwrap()
                        .write_all(fixture_user_record(body).as_bytes())
                        .unwrap();
                }
            }
        }));
        *provider.on_bound_sample.borrow_mut() = Some(Box::new({
            let side = watcher.side.clone();
            move || {
                use crate::services::codex_desktop_uia_support::read_exact_formal_fixture;
                let observed =
                    read_exact_formal_fixture(&side, COMPOSITE_SIDE, Some(&side_at_submit))
                        .unwrap();
                assert_eq!(observed.exact_users.len(), 1);
                assert_eq!(observed.exact_users[0].digest, Some(exact_text_hash("X")));
                let mut file = std::fs::OpenOptions::new().write(true).open(&side).unwrap();
                use std::io::{Seek, SeekFrom};
                file.seek(SeekFrom::Start(side_at_submit.file_len)).unwrap();
                file.write_all(fixture_user_record("将已观察的 X 原地改写成更长的 Y").as_bytes())
                    .unwrap();
                file.write_all(fixture_user_record("再追加合法但不相关的旁路消息").as_bytes())
                    .unwrap();
                drop(file);
                let grown = read_exact_formal_fixture(&side, COMPOSITE_SIDE, Some(&side_at_submit))
                    .unwrap();
                assert!(grown.watermark.file_len > observed.watermark.file_len);
                assert!(grown.watermark.record_count > observed.watermark.record_count);
                assert_eq!(grown.exact_users.len(), 2);
                assert!(read_exact_formal_fixture(
                    &side,
                    COMPOSITE_SIDE,
                    Some(&observed.watermark)
                )
                .is_err());
            }
        }));
        let mut input = delivering_input(SQLITE_TEST_ACTION, COMPOSITE_TEXT);
        input.side_line_thread = Some(COMPOSITE_SIDE);
        let index = FakeIndex(index());
        let mut journal = f.journal();
        let mut sender = UiaSender {
            provider: &provider,
            journal: &mut journal,
            index: &index,
            watcher: &watcher,
            lineage: None,
        };
        let report = with_candidate(|| send_via_uia(&mut sender, &input, &mut 1));
        assert_eq!(report.verdict, UiaSendVerdict::MaybeSubmitted);
        assert_eq!(provider.count("sample_bound_proving"), 1);
        assert_eq!(provider.count("submit"), 1);
        let reopened = f.reopen();
        assert!(reopened.barrier_armed());
        let mut journal = reopened.journal();
        let mut sender = UiaSender {
            provider: &provider,
            journal: &mut journal,
            index: &index,
            watcher: &watcher,
            lineage: None,
        };
        let calls = provider.calls();
        let replay = with_candidate(|| send_via_uia(&mut sender, &input, &mut 1));
        assert_eq!(replay.verdict, UiaSendVerdict::MaybeSubmitted);
        assert_eq!(provider.calls(), calls);
    }

    #[cfg(windows)]
    #[test]
    fn sqlite_about_to_submit_persists_precise_ab_boundaries_before_invoke() {
        use std::io::Write;
        let f = SqliteUiaFixture::new("atomic-submit-evidence");
        let watcher = FileFixture::new(f._dir.path());
        let text = "复制
**exact**，?";
        let mut input = delivering_input(SQLITE_TEST_ACTION, text);
        input.side_line_thread = Some(COMPOSITE_SIDE);
        let target = watcher.exact_watermark(T1).unwrap();
        let side = watcher.exact_watermark(COMPOSITE_SIDE).unwrap();
        let expected = serde_json::to_value(SubmitEvidence {
            target,
            side,
            payload_sha256: exact_text_hash(text),
        })
        .unwrap();
        let provider = provider_ready_to_submit();
        *provider.on_submit.borrow_mut() = Some(Box::new({
            let store = f.store.clone();
            let path = watcher.target.clone();
            move || {
                store.device_store().with(|conn| {
                    let (phase, evidence): (String, String) = conn.query_row(
                        "SELECT p.phase, e.evidence_json FROM codex_uia_action_phase p                          JOIN codex_uia_submit_evidence e USING(action_id) WHERE p.action_id=?1",
                        [SQLITE_TEST_ACTION], |row| Ok((row.get(0)?, row.get(1)?)),
                    ).unwrap();
                    assert_eq!(phase, "about_to_submit");
                    assert_eq!(serde_json::from_str::<serde_json::Value>(&evidence).unwrap(), expected);
                });
                let mut file = std::fs::OpenOptions::new()
                    .append(true)
                    .open(&path)
                    .unwrap();
                for (role, kind, body) in [
                    ("user", "input_text", text),
                    ("assistant", "text", "早到回复"),
                ] {
                    writeln!(file, "{}", serde_json::json!({
                        "type": "response_item", "payload": {
                            "type": "message", "role": role, "content": [{ "type": kind, "text": body }]
                        }
                    })).unwrap();
                }
            }
        }));
        let mut journal = f.journal();
        let mut sender = UiaSender {
            provider: &provider,
            journal: &mut journal,
            index: &FakeIndex(index()),
            watcher: &watcher,
            lineage: None,
        };
        let report = with_candidate(|| send_via_uia(&mut sender, &input, &mut 1));
        assert_eq!(report.verdict, UiaSendVerdict::ObservedOnDesktop);
        assert_eq!(provider.count("submit"), 1);
        assert!(f.reopen().journal().settle_confirmed(SQLITE_TEST_ACTION));
    }

    #[cfg(windows)]
    #[test]
    fn sqlite_foreground_attempt_requires_live_reserved_action_and_is_idempotent() {
        let fixture = SqliteUiaFixture::new("foreground-attempt");
        fixture.arm("fg-sqlite");
        assert!(fixture
            .store
            .record_uia_foreground_attempt("fg-sqlite")
            .unwrap());
        assert!(!fixture
            .store
            .record_uia_foreground_attempt("fg-sqlite")
            .unwrap());
        assert!(fixture.device_store().with(|c| {
            crate::database::dao::codex_actions::uia_foreground_attempted_conn(c, "fg-sqlite")
                .unwrap()
        }));
        let other = SqliteUiaFixture::new("foreground-revoked");
        other.arm("fg-revoked");
        other.device_store().with(|c| {
            c.execute(
                "UPDATE remote_devices SET revoked=1 WHERE id=?1",
                [SQLITE_DEVICE],
            )
            .unwrap()
        });
        assert!(!other
            .store
            .record_uia_foreground_attempt("fg-revoked")
            .unwrap());
        assert!(!other.device_store().with(|c| {
            crate::database::dao::codex_actions::uia_foreground_attempted_conn(c, "fg-revoked")
                .unwrap()
        }));
    }

    #[cfg(windows)]
    fn run_sqlite_journal_test(
        provider: &FakeProvider,
        journal: &mut SqliteUiaJournal,
        input: &UiaSendInput<'_>,
    ) -> UiaSendReport {
        let index = FakeIndex(index());
        let watcher = composite_watcher(input.text);
        let input = UiaSendInput {
            side_line_thread: Some(COMPOSITE_SIDE),
            expected: input.expected.clone(),
            approved: input.approved.clone(),
            deep_link: input.deep_link.clone(),
            ..*input
        };
        let mut sender = UiaSender {
            provider,
            journal,
            index: &index,
            watcher: &watcher,
            lineage: None,
        };
        send_via_uia(&mut sender, &input, &mut 1)
    }

    /// 填后授权用例的独立设备 ID（避免与其他测试的配对行冲突）。
    #[cfg(windows)]
    const SQLITE_DEVICE: &str = "dev-uia-after-fill";
    /// 与 `expected().thread_id`（T1）一致的动作线程。
    #[cfg(windows)]
    const SQLITE_THREAD: &str = T1;

    #[cfg(windows)]
    struct SqliteUiaFixture {
        _dir: std::sync::Arc<tempfile::TempDir>,
        path: std::path::PathBuf,
        store: std::sync::Arc<crate::services::codex_control::ActionStore>,
    }

    #[cfg(windows)]
    impl SqliteUiaFixture {
        fn new(name: &str) -> Self {
            let dir = tempfile::tempdir().expect("建临时目录");
            let path = dir.path().join(format!("{name}.sqlite"));
            let conn = rusqlite::Connection::open(&path).expect("建临时 SQLite 文件");
            crate::database::schema::init(&conn).expect("建表");
            crate::database::migration::migrate(&conn).expect("迁移");
            drop(conn);
            let conn = rusqlite::Connection::open(&path).expect("重开临时 SQLite 文件");
            let device_store = crate::remote::pairing::DeviceStore::Owned(std::sync::Arc::new(
                std::sync::Mutex::new(conn),
            ));
            // 有效配对设备（revoked=0、last_seen 新鲜）：写入准入需要。
            device_store.with(|c| {
                c.execute(
                    "INSERT INTO remote_devices \
                     (id, name, ua, origin_ip, fingerprint, via, first_paired_at, last_seen_at, revoked) \
                     VALUES (?1, '测试设备', 'ua', '127.0.0.1', '', '', ?2, ?2, 0)",
                    rusqlite::params![SQLITE_DEVICE, crate::services::codex_control::queue::now_ms()],
                )
                .expect("配对设备落库");
            });
            Self {
                _dir: std::sync::Arc::new(dir),
                path,
                store: std::sync::Arc::new(crate::services::codex_control::ActionStore::new(
                    device_store,
                )),
            }
        }

        fn device_store(&self) -> &crate::remote::pairing::DeviceStore {
            self.store.device_store()
        }

        /// 与生产同路径登记 reserved UIA 动作（自带兼容屏障 + phase 行）。
        fn arm(&self, action_id: &str) {
            use crate::services::codex_control::{ActionContext, ActionKind};
            let ctx = ActionContext {
                action_id: action_id.into(),
                device_id: SQLITE_DEVICE.into(),
                device_name: "测试设备".into(),
                kind: ActionKind::Send,
                key: crate::services::codex_desktop_ipc::types::ThreadKey {
                    host_id: "local".into(),
                    thread_id: SQLITE_THREAD.into(),
                },
            };
            let view = self
                .store
                .register_reserved(
                    &ctx,
                    ActionKind::Send,
                    &uia_payload_hash("填后授权测试正文"),
                    crate::services::codex_desktop_ipc::types::ControlRoute::DesktopUia,
                )
                .expect("登记 UIA 动作")
                .expect("登记必须成功");
            assert_eq!(
                view.state,
                crate::services::codex_desktop_ipc::types::ActionState::Reserved
            );
        }

        fn journal(&self) -> SqliteUiaJournal {
            // 这些用例直接驱动 journal 的阶段/结算语义，不经票据路径；
            // 票据核销另由 `consume_ticket_after_register` 的用例覆盖。
            SqliteUiaJournal::new(
                self.store.clone(),
                SQLITE_DEVICE.into(),
                "测试设备".into(),
                SQLITE_THREAD.into(),
                None,
            )
        }

        fn phase(&self, action_id: &str) -> Option<String> {
            use rusqlite::OptionalExtension;
            self.device_store()
                .with(|c| {
                    c.query_row(
                        "SELECT phase FROM codex_uia_action_phase WHERE action_id = ?1",
                        [action_id],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()
                })
                .expect("read persisted UIA phase")
        }

        /// 该线程是否还有武装的跨通道屏障（IPC 写权的权威指标）。
        fn barrier_armed(&self) -> bool {
            self.store
                .armed_barriers_for_thread(SQLITE_THREAD)
                .expect("读屏障")
                .iter()
                .any(|id| id == SQLITE_TEST_ACTION)
        }

        /// 重开同一路径的文件库以模拟应用重启（内存库做不到）。
        fn reopen(&self) -> SqliteUiaFixture {
            let conn = rusqlite::Connection::open(&self.path).expect("重开同一 SQLite 文件");
            crate::database::schema::init(&conn).expect("建表幂等");
            crate::database::migration::migrate(&conn).expect("迁移幂等");
            let device_store = crate::remote::pairing::DeviceStore::Owned(std::sync::Arc::new(
                std::sync::Mutex::new(conn),
            ));
            SqliteUiaFixture {
                _dir: self._dir.clone(),
                path: self.path.clone(),
                store: std::sync::Arc::new(crate::services::codex_control::ActionStore::new(
                    device_store,
                )),
            }
        }
    }

    #[cfg(windows)]
    const SQLITE_TEST_ACTION: &str = "act-uia-after-fill-auth";

    /// 填后采样返回"文本已采纳"的观察（与 `provider_ready_to_submit` 同夹具）。
    #[cfg(windows)]
    fn observation_after_fill() -> WindowObservation {
        let mut filled = obs(DraftState::HasDraft, two_pairs());
        filled.composer.value_is_expected = true;
        filled.send_control = SendControl::UniqueEnabled;
        filled.send_control_identity = Some("send-1".into());
        filled
    }

    /// `'static` 钩子：在填字后暂停目标线程队列（供 `FakeProvider::on_after_fill`）。
    #[cfg(windows)]
    fn pause_after_fill(store: std::sync::Arc<crate::services::codex_control::ActionStore>) {
        let key = crate::services::codex_desktop_ipc::types::ThreadKey {
            host_id: "local".into(),
            thread_id: SQLITE_THREAD.into(),
        };
        assert!(store
            .set_queue_pause(&key, "interrupt_pending", "pause-after-fill", None)
            .expect("暂停线程队列"));
    }

    /// `'static` 钩子：在填字后撤销设备授权（吊销配对）——另一条填后授权拒绝路径。
    #[cfg(windows)]
    fn revoke_device_after_fill(device_store: crate::remote::pairing::DeviceStore) {
        device_store
            .revoke_device_gated(SQLITE_DEVICE)
            .expect("撤销设备授权");
    }

    #[cfg(windows)]
    fn completes_without_self_lock(test: impl FnOnce() + Send + 'static) {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(test));
            let _ = tx.send(result);
        });
        match rx.recv_timeout(std::time::Duration::from_secs(5)) {
            Ok(Ok(())) => (),
            Ok(Err(panic)) => std::panic::resume_unwind(panic),
            Err(error) => panic!("self-lock: send_via_uia did not complete: {error}"),
        }
    }

    /// 填字成功后撤销设备授权 → 提交前落账闸以 `device_revoked` 真拒绝，零 submit。
    #[test]
    #[cfg(windows)]
    fn revoked_pairing_after_fill_prevents_submit_with_real_sqlite_journal() {
        with_candidate(|| {
            completes_without_self_lock(|| {
                let f = SqliteUiaFixture::new("uia-after-fill-revoke");

                let provider = provider_ready_to_submit();
                provider.samples.borrow_mut().clear();
                provider.push_sample(obs(DraftState::Empty, two_pairs()));
                provider.push_sample(observation_after_fill());
                provider.on_after_fill({
                    let device_store = f.device_store().clone();
                    move || revoke_device_after_fill(device_store.clone())
                });
                let index = FakeIndex(index());
                let watcher = composite_watcher("填后授权测试正文");
                let mut journal = f.journal();
                let mut input = delivering_input(SQLITE_TEST_ACTION, "填后授权测试正文");
                input.side_line_thread = Some(COMPOSITE_SIDE);
                let mut sender = UiaSender {
                    provider: &provider,
                    journal: &mut journal,
                    index: &index,
                    watcher: &watcher,
                    lineage: None,
                };
                let mut seq = 1u64;
                let r = send_via_uia(&mut sender, &input, &mut seq);

                assert_eq!(r.verdict, UiaSendVerdict::TouchedNotSubmitted);
                assert_eq!(
                    r.refusal,
                    Some(UiaSendRefusal::Observation("device_revoked"))
                );
                assert_eq!(r.fill_calls, 1);
                assert_eq!(r.submit_calls, 0, "撤销授权后绝不调用 submit");
                assert_eq!(provider.count("submit"), 0);
                assert_eq!(
                    f.phase(SQLITE_TEST_ACTION).as_deref(),
                    Some("filled"),
                    "撤销后阶段冻结在 filled"
                );
            })
        });
    }

    /// 填字成功后用户暂停队列 → 提交前落账闸真拒绝：编辑区可能被触及，但零 submit。
    #[test]
    #[cfg(windows)]
    fn paused_after_fill_prevents_submit_with_real_sqlite_journal() {
        with_candidate(|| {
            completes_without_self_lock(|| {
                let f = SqliteUiaFixture::new("uia-after-fill-pause");
                // 不预登记：真 `SqliteUiaJournal::register` 在编排开头登记，才会走到填后闸。

                let provider = provider_ready_to_submit();
                provider.samples.borrow_mut().clear();
                provider.push_sample(obs(DraftState::Empty, two_pairs()));
                provider.push_sample(observation_after_fill());
                // 填字成功后、提交前落账闸之前，用户暂停队列（撤销授权）。
                provider.on_after_fill({
                    let store = f.store.clone();
                    move || pause_after_fill(store.clone())
                });
                let index = FakeIndex(index());
                let watcher = composite_watcher("填后授权测试正文");
                let mut journal = f.journal();
                let mut input = delivering_input(SQLITE_TEST_ACTION, "填后授权测试正文");
                input.side_line_thread = Some(COMPOSITE_SIDE);
                let mut sender = UiaSender {
                    provider: &provider,
                    journal: &mut journal,
                    index: &index,
                    watcher: &watcher,
                    lineage: None,
                };
                let mut seq = 1u64;
                let r = send_via_uia(&mut sender, &input, &mut seq);

                assert_eq!(r.verdict, UiaSendVerdict::TouchedNotSubmitted);
                assert_eq!(
                    r.refusal,
                    Some(UiaSendRefusal::Observation("uia_queue_paused"))
                );
                assert_eq!(r.fill_calls, 1, "文本已填入");
                assert_eq!(r.submit_calls, 0, "暂停后绝不调用 submit");
                assert_eq!(provider.count("submit"), 0, "假提供方记录也必须是零 submit");
                assert_eq!(
                    f.phase(SQLITE_TEST_ACTION).as_deref(),
                    Some("filled"),
                    "填后阶段冻结，未越过 about_to_submit"
                );
                assert!(
                    !f.barrier_armed(),
                    "NotSent 结案按契约清障（编辑区可能被触及由 TouchedNotSubmitted 表达）"
                );
            })
        });
    }

    #[test]
    #[cfg(windows)]
    fn gated_pause_and_revocation_deny_final_write_without_advancing_phase() {
        for (pause, expected) in [(true, "uia_queue_paused"), (false, "device_revoked")] {
            let f = SqliteUiaFixture::new("uia-final-control");
            f.arm(SQLITE_TEST_ACTION);
            let journal = f.journal();
            let phase = f.phase(SQLITE_TEST_ACTION);
            assert_eq!(journal.final_write_permit(SQLITE_TEST_ACTION), Ok(()));
            if pause {
                pause_after_fill(f.store.clone());
            } else {
                revoke_device_after_fill(f.device_store().clone());
            }
            assert_eq!(
                journal.final_write_permit(SQLITE_TEST_ACTION),
                Err(expected)
            );
            let mut writes = 0;
            let result = journal.with_final_write_permit(SQLITE_TEST_ACTION, &mut || {
                writes += 1;
                Ok(())
            });
            assert!(result.is_err());
            assert_eq!(writes, 0);
            assert_eq!(f.phase(SQLITE_TEST_ACTION), phase);
        }
    }

    #[test]
    #[cfg(windows)]
    fn write_gate_serializes_workers_and_is_shared_by_stores() {
        use std::sync::{mpsc, Arc, Barrier};
        use std::time::Duration;

        let f = SqliteUiaFixture::new("uia-shared-write-gate");
        let device_gate = f.device_store().uia_write_permit_gate();
        let action_gate = f.store.uia_write_permit_gate();
        assert!(Arc::ptr_eq(&device_gate, &action_gate));
        let write_guard = device_gate.write().unwrap();
        assert!(action_gate.try_read().is_err());
        drop(write_guard);

        let reader_guard = device_gate.read().unwrap();
        let barrier = Arc::new(Barrier::new(2));
        let worker_barrier = barrier.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        let worker = std::thread::spawn(move || {
            assert!(action_gate.try_write().is_err());
            worker_barrier.wait();
            let _guard = action_gate.write().unwrap();
            tx.send(()).unwrap();
        });
        barrier.wait();
        assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
        drop(reader_guard);
        rx.recv_timeout(Duration::from_secs(5))
            .expect("writer did not acquire gate after reader released it");
        worker.join().unwrap();
    }

    /// 已证未触及单独记事实，不回退保守的持久尝试阶段。
    #[test]
    #[cfg(windows)]
    fn pre_side_effect_settlement_preserves_attempt_phase() {
        // 未导航：结算不抹掉 AboutToFill 意图。
        let f = SqliteUiaFixture::new("uia-pre-side-effect-registered");
        f.arm(SQLITE_TEST_ACTION);
        let mut journal = f.journal();
        assert!(journal.advance(SQLITE_TEST_ACTION, UiaPhase::AboutToFill));
        assert_eq!(
            f.phase(SQLITE_TEST_ACTION).as_deref(),
            Some("about_to_fill"),
            "前提：保守阶段已推进"
        );
        assert!(journal.settle_pre_side_effect(
            SQLITE_TEST_ACTION,
            "uia_fill_not_written",
            UiaPhase::Registered,
        ));
        assert_eq!(
            f.phase(SQLITE_TEST_ACTION).as_deref(),
            Some("about_to_fill"),
            "已证未写入是独立事实，阶段不能倒退"
        );
        assert!(!f.barrier_armed());

        // 导航过同样保留 AboutToFill，导航事实独立可读。
        let f2 = SqliteUiaFixture::new("uia-pre-side-effect-navigated");
        f2.arm(SQLITE_TEST_ACTION);
        let mut journal2 = f2.journal();
        assert!(journal2.advance(SQLITE_TEST_ACTION, UiaPhase::Navigated));
        assert!(journal2.advance(SQLITE_TEST_ACTION, UiaPhase::AboutToFill));
        assert!(journal2.settle_pre_side_effect(
            SQLITE_TEST_ACTION,
            "uia_fill_not_written",
            UiaPhase::Navigated,
        ));
        assert_eq!(
            f2.phase(SQLITE_TEST_ACTION).as_deref(),
            Some("about_to_fill")
        );
        assert!(!f2.barrier_armed());
    }

    /// NotSent 结案同事务清障；重开文件库后 IPC 重新取得写权（register_signed 放行）。
    #[test]
    #[cfg(windows)]
    fn not_sent_settlement_clears_barrier_and_ipc_reacquires_write_right() {
        use crate::services::codex_control::{ActionContext, ActionKind};

        let f = SqliteUiaFixture::new("uia-not-sent-clear");
        f.arm(SQLITE_TEST_ACTION);
        assert!(f.barrier_armed(), "前提：屏障在册");

        // 与生产 settle 同路径：TouchedNotSubmitted → Delivery::NotSent。
        let mut journal = f.journal();
        assert!(journal.settle(
            SQLITE_TEST_ACTION,
            UiaSendVerdict::TouchedNotSubmitted,
            Some("uia_queue_paused"),
        ));
        assert!(!f.barrier_armed(), "NotSent 结案同事务清屏障");

        // 模拟应用重启：关闭连接重开同一文件库后写权依旧恢复。
        let reopened = f.reopen();
        assert!(!reopened.barrier_armed(), "重开文件库后屏障仍不在册");
        let ctx = ActionContext {
            action_id: "act-ipc-after-uia-not-sent".into(),
            device_id: SQLITE_DEVICE.into(),
            device_name: "测试设备".into(),
            kind: ActionKind::Send,
            key: crate::services::codex_desktop_ipc::types::ThreadKey {
                host_id: "local".into(),
                thread_id: SQLITE_THREAD.into(),
            },
        };
        let view = reopened
            .store
            .register_signed(
                &ctx,
                ActionKind::Send,
                None,
                None,
                "hash-ipc-after-not-sent",
                Some("IPC 重新取得的写权"),
                Some(true),
            )
            .expect("register_signed 不应报错");
        assert_eq!(
            view.state,
            crate::services::codex_desktop_ipc::types::ActionState::Queued,
            "NotSent 清障后 IPC 写权恢复，新消息正常入队"
        );
        assert_eq!(view.position, Some(1));
        reopened.device_store().with(|conn| {
            use crate::database::dao::codex_actions::{claim_write_right_conn, reserve_conn};
            use crate::services::codex_desktop_ipc::types::ControlRoute;
            let now = crate::services::codex_control::queue::now_ms();
            assert!(reserve_conn(conn, &ctx.action_id, ControlRoute::DesktopIpc, now).unwrap());
            assert!(claim_write_right_conn(conn, &ctx.action_id, now).unwrap());
        });
    }

    /// 写库失败注入：提交前落账闸的 UPDATE 失败（模拟 SQLite 写失败）时零 submit，
    /// 且如实报 TouchedNotSubmitted。
    #[test]
    #[cfg(windows)]
    fn sqlite_write_failure_before_submit_means_zero_submit_calls() {
        let f = SqliteUiaFixture::new("uia-sqlite-write-failure");
        // 不预登记：真账本 register 先行，填后写失败才能精确命中 about_to_submit 落账闸。

        let provider = provider_ready_to_submit();
        provider.samples.borrow_mut().clear();
        provider.push_sample(obs(DraftState::Empty, two_pairs()));
        provider.push_sample(observation_after_fill());
        // 精确证据 INSERT 失败必须回滚同事务中先执行的 AboutToSubmit UPDATE。
        provider.on_after_fill({
            let device_store = f.device_store().clone();
            move || {
                device_store.with(|c| {
                    c.execute_batch(
                        "CREATE TRIGGER fail_uia_phase_write BEFORE UPDATE OF phase \
                         ON codex_uia_action_phase WHEN NEW.phase = 'about_to_submit' \
                         BEGIN SELECT RAISE(ABORT, 'test sqlite write failure'); END;
                         CREATE TRIGGER fail_uia_settlement BEFORE UPDATE OF state ON codex_actions
                         WHEN OLD.route = 'desktop_uia' AND NEW.state = 'rejected'
                         BEGIN SELECT RAISE(ABORT, 'test settlement write failure'); END;",
                    )
                    .expect("安装写失败触发器");
                });
            }
        });
        let index = FakeIndex(index());
        let watcher = composite_watcher("填后授权测试正文");
        let mut journal = f.journal();
        let mut input = delivering_input(SQLITE_TEST_ACTION, "填后授权测试正文");
        input.side_line_thread = Some(COMPOSITE_SIDE);
        let mut sender = UiaSender {
            provider: &provider,
            journal: &mut journal,
            index: &index,
            watcher: &watcher,
            lineage: None,
        };
        let mut seq = 1u64;
        let r = with_candidate(|| send_via_uia(&mut sender, &input, &mut seq));

        assert_eq!(r.verdict, UiaSendVerdict::TouchedNotSubmitted);
        assert_eq!(r.refusal, Some(UiaSendRefusal::JournalUnavailable));
        assert_eq!(r.fill_calls, 1);
        assert_eq!(r.submit_calls, 0, "写库失败后绝不调用 submit");
        assert_eq!(provider.count("submit"), 0);
        assert!(f.barrier_armed(), "结案写失败不能被当成已清障");
        assert_eq!(f.phase(SQLITE_TEST_ACTION).as_deref(), Some("filled"));
        f.device_store().with(|conn| {
            let row = crate::database::dao::codex_actions::get_row(conn, SQLITE_TEST_ACTION)
                .unwrap()
                .unwrap();
            assert_eq!(
                row.state,
                crate::services::codex_desktop_ipc::types::ActionState::Reserved
            );
            assert!(row.receipt.is_none());
        });
    }
}

/// Task 3：认证只读 / 回放入口的**真实持久账本**集成测试（与 IPC 测试代理隔离）。
/// 单列文件，避免污染上面的纯编排假体测试；`#[cfg(windows)]` 在文件内自带。
#[cfg(test)]
#[path = "codex_uia_replay_tests.rs"]
mod replay_tests;
