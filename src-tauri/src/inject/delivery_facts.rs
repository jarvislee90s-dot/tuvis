//! 底层注入的**投递事实**分类（跨平台，纯函数；供 Windows 写路径、macOS checked
//! 按键路径与批量回执共用）。
//!
//! 语义（round 17 + 1A 窄桥）：
//! - 只有**显式零写证据**才可判「确定零写」：累计 `sent == 0` **且**错误为 122
//!   （缓冲满，语义上未消费任何事件）；macOS 只有「动作未开始」可判零写；
//! - 其余情形——包括已写过事件后的任何失败、以及首次写入的非 122 直接失败——
//!   都**无法证明未写入**，一律归「可能已投递」，必须先核对终端、禁止盲重发；
//! - 某次尝试返回 `Ok(0)` / 122 只说明**本次**零写，绝不能覆盖此前累计的已写事实。

use std::sync::atomic::{AtomicU32, AtomicU8, Ordering};

/// 确定零写前缀（可重试）。
#[cfg(any(windows, test))]
pub(crate) const ERR_ZERO_WRITE: &str = "INJECT_ZERO_WRITE:";
/// 可能已投递前缀（禁止盲重发，须先核对终端）。
#[cfg(any(windows, test))]
pub(crate) const ERR_POSSIBLY_DELIVERED: &str = "INJECT_POSSIBLY_DELIVERED:";

/// 普通写后失败（drain / 采样 / 超时 / 续写）按**累计** `sent` 分类。
#[cfg(any(windows, test))]
pub(crate) fn classify_write_error(sent: usize, message: String) -> String {
    if sent == 0 {
        format!("{ERR_ZERO_WRITE}{message}")
    } else {
        format!("{ERR_POSSIBLY_DELIVERED}{message}")
    }
}

/// `WriteConsoleInputW` **直接返回错误**时的分类：仅「累计 0 且 122」可判零写，
/// 其余（尤其首次非 122 错误）保守判可能已投递。
#[cfg(any(windows, test))]
pub(crate) fn classify_direct_write_error(
    sent: usize,
    insufficient_buffer: bool,
    message: String,
) -> String {
    if sent == 0 && insufficient_buffer {
        format!("{ERR_ZERO_WRITE}{message}")
    } else {
        format!("{ERR_POSSIBLY_DELIVERED}{message}")
    }
}

/// 单次写入尝试的**结构化投递阶段**（1A 窄桥；macOS checked 按键 → 批量账本）。
///
/// 只看底层显式证据，不由停止原因 / `DEADLINE` 文案 / 完成数推断：
/// - [`NotStarted`](Self::NotStarted)：动作未开始，本键确定零写。包括 readiness
///   无键脚本失败、严格编译拒绝（`-2741`）、final 脚本启动前失败、脚本内写语句
///   之前的守卫拒绝（`focus mismatch` / `not found`）、写前闸拒绝；
/// - [`Dispatched`](Self::Dispatched)：写入语句已执行（`found`，或写后
///   `focus drift`——后者已写但结果需人工核对）；
/// - [`UnknownAfterStart`](Self::UnknownAfterStart)：已发起但结果未知（启动后
///   超时/运行期错误/输出不明）——禁止当作零写。
///
/// **当前键的零写绝不能覆盖此前已写/未知**：映射到批量账本时由账本单调语义
/// （`BatchWriteLedger`）保证，不在此枚举内做聚合。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) enum WriteDispatchFact {
    /// 动作未开始（本键确定零写）。
    NotStarted,
    /// 写入语句已执行（含写后漂移）。
    Dispatched,
    /// 已发起但结果未知（不得当作零写）。
    UnknownAfterStart,
}

/// 1B 阶段诊断的最小阶段集合（请求内关联；只记枚举/计数）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeliveryStage {
    /// 宿主 attempt 认领 / 动作绑定。
    ClaimBind,
    /// 选中 tty 与 app-frontmost 核验（仅 macOS checked 路径上报；
    /// Windows 无此阶段，门控避免跨平台死变体告警）。
    #[cfg(target_os = "macos")]
    TerminalTarget,
    /// 锁内屏核验 / Clear / 写前闸（仅 macOS checked 路径上报）。
    #[cfg(target_os = "macos")]
    LockedScreenClear,
    /// final 写脚本是否启动及启动后事实（各平台批量路径均上报：
    /// 外层每动作重置 NotEntered，spawn 后 Started，终局按事实收口）。
    FinalScript,
    /// 逐题回读（只记成功/失败计数，不记题面或答案）。
    QuestionReadback,
    /// Review 页与最终回执。
    ReviewReceipt,
}

/// 阶段结果分类（不含任何正文、答案、凭据、完整 stderr 或屏）。
///
/// `TtyMismatch` / `AppNotFrontmost` 是 `TerminalTarget` 阶段的细分值：实机若聚焦
/// 脚本合并报错，也至少能从这条记录区分「选中 tty 不符」与「终端应用不在前台」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StageOutcome {
    Ok,
    /// 阶段在写入前拒绝（确定零写）。
    ZeroWrite,
    /// 已写入（含写后漂移）。
    Written,
    /// 已发起但结果未知。
    Unknown,
    /// 阶段核验失败（非零写语义，例如回读不符）。
    Failed,
    /// 聚焦脚本报告选中 tty 与目标不符（写前拒绝）。
    TtyMismatch,
    /// 聚焦脚本报告终端应用不在前台（写前拒绝）。
    AppNotFrontmost,
    /// final 子进程已真实 spawn、运行中（**仅诊断**：不改变投递事实/超时判定；
    /// 终局由当次边界事实覆写）。仅 macOS checked 路径产生，测试构建保留。
    #[cfg(any(target_os = "macos", test))]
    Started,
    /// readiness 采样末端两项条件不可分（双失配或采样竞态；写前拒绝的诊断细分，
    /// 不冒充 tty/app 任一侧）。仅 macOS checked 路径产生，测试构建保留。
    #[cfg(any(target_os = "macos", test))]
    Ambiguous,
    /// 本动作尚未进入 final spawn（外层每动作重置值；不得沿用前键结果，
    /// 也不得在 spawn 前冒充 ZeroWrite）。
    NotEntered,
    /// 已进入 Review 阶段、尚未终局（Pending marker；任一失败出口收口 Failed，
    /// 成功收口 Ok）。
    Pending,
}

impl StageOutcome {
    fn code(self) -> u8 {
        match self {
            Self::Ok => 1,
            Self::ZeroWrite => 2,
            Self::Written => 3,
            Self::Unknown => 4,
            Self::Failed => 5,
            Self::TtyMismatch => 6,
            Self::AppNotFrontmost => 7,
            #[cfg(any(target_os = "macos", test))]
            Self::Started => 8,
            #[cfg(any(target_os = "macos", test))]
            Self::Ambiguous => 9,
            Self::NotEntered => 10,
            Self::Pending => 11,
        }
    }

    fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Ok),
            2 => Some(Self::ZeroWrite),
            3 => Some(Self::Written),
            4 => Some(Self::Unknown),
            5 => Some(Self::Failed),
            6 => Some(Self::TtyMismatch),
            7 => Some(Self::AppNotFrontmost),
            #[cfg(any(target_os = "macos", test))]
            8 => Some(Self::Started),
            #[cfg(any(target_os = "macos", test))]
            9 => Some(Self::Ambiguous),
            10 => Some(Self::NotEntered),
            11 => Some(Self::Pending),
            _ => None,
        }
    }
}

/// **每请求**阶段账本（挂在 `BatchWriteLedger` 内，随请求创建/销毁）。
///
/// 不引入全局日志：阶段只通过请求内共享的账本关联；非回读阶段保留最后一次分类，
/// 逐题回读只累加成功/失败计数。快照供 1B 与测试读取，不含任何屏/正文/错误原文。
#[derive(Debug, Default)]
pub(crate) struct DeliveryStageLedger {
    claim_bind: AtomicU8,
    terminal_target: AtomicU8,
    locked_screen_clear: AtomicU8,
    final_script: AtomicU8,
    question_readbacks_ok: AtomicU32,
    question_readbacks_failed: AtomicU32,
    review_receipt: AtomicU8,
}

impl DeliveryStageLedger {
    pub(crate) fn record(&self, stage: DeliveryStage, outcome: StageOutcome) {
        match stage {
            DeliveryStage::QuestionReadback => match outcome {
                StageOutcome::Ok => {
                    self.question_readbacks_ok.fetch_add(1, Ordering::Relaxed);
                }
                _ => {
                    self.question_readbacks_failed
                        .fetch_add(1, Ordering::Relaxed);
                }
            },
            DeliveryStage::ClaimBind => self.claim_bind.store(outcome.code(), Ordering::Relaxed),
            #[cfg(target_os = "macos")]
            DeliveryStage::TerminalTarget => self
                .terminal_target
                .store(outcome.code(), Ordering::Relaxed),
            #[cfg(target_os = "macos")]
            DeliveryStage::LockedScreenClear => self
                .locked_screen_clear
                .store(outcome.code(), Ordering::Relaxed),
            DeliveryStage::FinalScript => {
                self.final_script.store(outcome.code(), Ordering::Relaxed)
            }
            DeliveryStage::ReviewReceipt => {
                self.review_receipt.store(outcome.code(), Ordering::Relaxed)
            }
        }
    }

    /// 1B / 测试读取快照；生产在每次批量 POST 结束时以 debug 日志消费
    /// （见 `remote::api::session_question_submit_batch_in`）。
    pub(crate) fn snapshot(&self) -> DeliveryStageSnapshot {
        DeliveryStageSnapshot {
            claim_bind: StageOutcome::from_code(self.claim_bind.load(Ordering::Relaxed)),
            terminal_target: StageOutcome::from_code(self.terminal_target.load(Ordering::Relaxed)),
            locked_screen_clear: StageOutcome::from_code(
                self.locked_screen_clear.load(Ordering::Relaxed),
            ),
            final_script: StageOutcome::from_code(self.final_script.load(Ordering::Relaxed)),
            question_readbacks_ok: self.question_readbacks_ok.load(Ordering::Relaxed),
            question_readbacks_failed: self.question_readbacks_failed.load(Ordering::Relaxed),
            review_receipt: StageOutcome::from_code(self.review_receipt.load(Ordering::Relaxed)),
        }
    }
}

/// 阶段账本的只读快照（枚举/计数，无屏面或正文）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) struct DeliveryStageSnapshot {
    pub claim_bind: Option<StageOutcome>,
    pub terminal_target: Option<StageOutcome>,
    pub locked_screen_clear: Option<StageOutcome>,
    pub final_script: Option<StageOutcome>,
    pub question_readbacks_ok: u32,
    pub question_readbacks_failed: u32,
    pub review_receipt: Option<StageOutcome>,
}

/// 聚焦脚本的写前拒绝细分（GUI 错误合并时仍可区分两种实机失败）。
/// 仅 macOS checked 路径产生/消费（applescript/engine 均 macOS 门控），
/// 非 macOS 不编译此类型（cfg(test) 亦无消费者，收窄至 target_os）。
#[cfg(target_os = "macos")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FocusDenial {
    /// 选中 tab/session 的 tty 与目标不符。
    TtyMismatch,
    /// 终端应用不在前台（System Events frontmost=false）。
    AppNotFrontmost,
    /// readiness 采样末端不可分（双失配/竞态；诊断细分，不冒充任一侧）。
    Ambiguous,
}

/// macOS checked 按键路径向调用方上报结构化事实与阶段（唯一桥）。
///
/// 生产实现是 `question::LedgerObserver`（事实写批量账本、阶段写请求内阶段账本）；
/// 测试可自行实现，确保脚本屏路径与生产路径共用同一事实模型。
#[cfg(any(target_os = "macos", test))]
pub(crate) trait DeliveryObserver {
    /// 单次写入尝试的投递事实（每次尝试至多一次，由上报方保证）。
    fn fact(&self, fact: WriteDispatchFact);
    /// 请求内阶段（枚举，不含屏/正文）。
    fn stage(&self, stage: DeliveryStage, outcome: StageOutcome);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 反例①：先写过事件、随后 `Ok(0)`/122 重试采样失败 → 必须「可能已投递」。
    #[test]
    fn retry_zero_write_does_not_erase_prior_written_fact() {
        let msg = classify_write_error(1, "sample failed".to_string());
        assert!(msg.starts_with(ERR_POSSIBLY_DELIVERED), "{msg}");
        let msg = classify_write_error(0, "sample failed".to_string());
        assert!(msg.starts_with(ERR_ZERO_WRITE), "{msg}");
    }

    /// 反例②：首次 FFI 非 122 直接失败不能判零写；显式 0+122 才可判零写。
    #[test]
    fn first_non_122_direct_error_is_possibly_delivered() {
        let msg = classify_direct_write_error(0, false, "WriteConsoleInput 失败（0x57）".into());
        assert!(msg.starts_with(ERR_POSSIBLY_DELIVERED), "{msg}");
        let msg = classify_direct_write_error(0, true, "122".into());
        assert!(msg.starts_with(ERR_ZERO_WRITE), "{msg}");
        let msg = classify_direct_write_error(3, true, "122".into());
        assert!(msg.starts_with(ERR_POSSIBLY_DELIVERED), "{msg}");
    }
}
