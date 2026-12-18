//! Codex Desktop IPC 公共类型（计划「文件结构与公共接口总约定」的唯一实现处，后文引用不重定义）。
//!
//! serde 约定：结构体字段 camelCase，枚举值 snake_case；这些类型直接进入远程
//! HTTP/SSE DTO（`remote/codex_ipc.rs`），前端 TS DTO 与此处逐字段对齐。

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// 本机 Thread 复合键。`host_id` 服务端只构造 `local`（探测定案：`durable`/`remote-*`
/// 恒 `no-client-found`），不接受远程输入。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ThreadKey {
    #[serde(rename = "hostId")]
    pub host_id: String,
    #[serde(rename = "threadId")]
    pub thread_id: String,
}

/// H02：无账本动作（interrupt）的写边界资格复核闭包。
pub type InteractionRecheck = std::sync::Arc<dyn Fn() -> Option<String> + Send + Sync>;

/// G04：**写边界异步资格复核**（账本动作专用）——writer 在取得首写权之前于
/// 同一临界区再次投影，逐题核对完整组成员/状态/token；`Some(reason)` = 零首次
/// 写出。与同步 `InteractionRecheck` 区分（后者无投影 IO）。
pub type AsyncWriteRecheck = std::sync::Arc<
    dyn Fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<String>> + Send>>
        + Send
        + Sync,
>;

// ============================================================
// Task7：调度准入标记与私有 Frame 写出伴随（crate 内通用；不依赖 router/业务）
// ============================================================

/// [`AttemptAdmission`] 准入相位（单调推进，绝不回退）。
const ADMISSION_PHASE_PENDING: u8 = 0;
const ADMISSION_PHASE_ADMITTED: u8 = 1;
const ADMISSION_PHASE_CLAIMED: u8 = 2;

/// 调度准入判定闭包：`Some(reason)` = 有更优先的意图在册（busy_before_write 同
/// 源拒绝）；`None` = 可准入。实现方（router）只在唯一 registry **短锁内**检查
/// 有效意图并调用 [`AttemptAdmission::mark_admitted`] 完成线性化——短锁内无
/// DB/await/native 回调。
pub(crate) type AdmissionCheck =
    std::sync::Arc<dyn Fn(&AttemptAdmission) -> Option<String> + Send + Sync>;

/// Task7：**单次真实派发 attempt** 的调度准入标记。每个真实派发 attempt 新建
/// 一个，不跨 attempt 复用；字段私有，经 crate 内方法推进：
/// * `Pending → Admitted`：writer 在原 AsyncWriteRecheck 与 final gate 之后、原
///   claim 之前调用 [`Self::try_admit`]；准入点由 registry 短锁内的 check 闭包
///   `compare_exchange(Pending, Admitted, AcqRel, Acquire)` 线性化。**Admitted
///   只是调度准入，不等于实际写出或活跃 writer 计数**——此后新登记的意图等待
///   已准入 writer，不能倒追回撤；
/// * `Admitted → Claimed`：仅原 claim 真实返回 Claimed 时由 connection 在该臂
///   [`Self::mark_claimed`]（Release store）；其他 claim 结果不标记、不改原拒绝
///   语义。
///
/// 绝不读历史 claimed_at 推断本 Frame 已取得许可（相位只由本 attempt 自身推进）。
#[derive(Clone)]
pub(crate) struct AttemptAdmission {
    inner: std::sync::Arc<AttemptAdmissionInner>,
}

struct AttemptAdmissionInner {
    phase: std::sync::atomic::AtomicU8,
    check: std::sync::Mutex<Option<AdmissionCheck>>,
}

impl std::fmt::Debug for AttemptAdmission {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AttemptAdmission")
            .field("phase", &self.phase_name())
            .finish_non_exhaustive()
    }
}

impl AttemptAdmission {
    /// 新建 Pending 相位的准入标记（check 由 router 注入；无 registry 面
    /// 可传 `None` = 直通准入）。
    pub(crate) fn new(check: Option<AdmissionCheck>) -> Self {
        Self {
            inner: std::sync::Arc::new(AttemptAdmissionInner {
                phase: std::sync::atomic::AtomicU8::new(ADMISSION_PHASE_PENDING),
                check: std::sync::Mutex::new(check),
            }),
        }
    }

    fn phase(&self) -> u8 {
        // is_admitted 同纪律：Acquire 读取
        self.inner.phase.load(std::sync::atomic::Ordering::Acquire)
    }

    fn phase_name(&self) -> &'static str {
        match self.phase() {
            ADMISSION_PHASE_ADMITTED => "admitted",
            ADMISSION_PHASE_CLAIMED => "claimed",
            _ => "pending",
        }
    }

    /// 调度准入：仅在尚未准入时调用 check 闭包（check 在 registry 短锁内检查
    /// 意图并 mark_admitted）。`Some(reason)` = 准入被拒（busy_before_write 同
    /// 源，writer 按明确零投递收尾）；`None` = 已准入（或本就 Admitted/Claimed
    /// ——late 查询不撤已准入）。check 缺席时按可准入直通 CAS。
    pub(crate) fn try_admit(&self) -> Option<String> {
        if self.phase() != ADMISSION_PHASE_PENDING {
            return None;
        }
        let check = self
            .inner
            .check
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(check) = check {
            // check 返回 None 即已同锁 mark_admitted（线性化点在 registry 短锁内）
            return check(self);
        }
        self.mark_admitted();
        None
    }

    /// 标记调度准入（由 check 闭包在 registry 短锁内调用；CAS 单调 Pending→
    /// Admitted，并发竞争失败臂视作已准入——两侧都不再拒）。
    pub(crate) fn mark_admitted(&self) {
        let _ = self.inner.phase.compare_exchange(
            ADMISSION_PHASE_PENDING,
            ADMISSION_PHASE_ADMITTED,
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Acquire,
        );
    }

    /// 标记真实首写权取得（仅 connection 原始 claim 臂调用；Release store——
    /// 后续观察者 Acquire 读取可见）。
    pub(crate) fn mark_claimed(&self) {
        self.inner.phase.store(
            ADMISSION_PHASE_CLAIMED,
            std::sync::atomic::Ordering::Release,
        );
    }

    /// 是否已调度准入（Admitted ∨ Claimed；Acquire 读取）。
    pub(crate) fn is_admitted(&self) -> bool {
        self.phase() != ADMISSION_PHASE_PENDING
    }
}

/// 自动接力单次派发的首写边界：writer 的首次 poll 证据与 RPC waiter 生命周期
/// 解耦。RPC 软超时 / 调用方 future 被丢弃只结束 ACK 等待；首写是否发生仍由
/// writer 在这张边界上裁决，router 据此决定「零写回队」还是保守 Unknown。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RelayWriteState {
    Undecided,
    /// 确证零字节写出（禁止再取首写资格）。
    NotSent(String),
    /// 已有字节写出（或不可证零写）：此后只能按可能已送达处理。
    PossiblyWritten,
}

pub(crate) struct RelayWriteBoundary {
    state: std::sync::Mutex<RelayWriteState>,
    cancelled: std::sync::atomic::AtomicBool,
    notify: tokio::sync::Notify,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RelaySealOutcome {
    NotSent,
    PossiblyWritten,
    Undecided,
}

impl RelayWriteBoundary {
    pub(crate) fn new() -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            state: std::sync::Mutex::new(RelayWriteState::Undecided),
            cancelled: std::sync::atomic::AtomicBool::new(false),
            notify: tokio::sync::Notify::new(),
        })
    }

    fn set(&self, state: RelayWriteState) {
        let mut current = self.state.lock().unwrap_or_else(|e| e.into_inner());
        // 第一次裁决生效：已写出绝不能被后来的零写证据降级。
        if matches!(*current, RelayWriteState::Undecided) {
            *current = state;
            drop(current);
            self.notify.notify_waiters();
        }
    }

    /// writer 在**任何真实字节写出前**的放弃点（资格拒绝/截止/断链/取消）。
    pub(crate) fn seal_not_sent(&self, reason: &str) {
        self.set(RelayWriteState::NotSent(reason.to_owned()));
    }

    /// writer 已取得首写或无法再证明零写。
    pub(crate) fn mark_possibly_written(&self) {
        self.set(RelayWriteState::PossiblyWritten);
    }

    /// router 收尾到期：请求 writer 在下一次 poll 前放弃首写。
    pub(crate) fn cancel(&self) {
        self.cancelled
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancelled.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// 等待取消信号（粘性：已取消立即就绪，不再挂起）。
    pub(crate) async fn cancelled_notified(&self) {
        loop {
            let wait = self.notify.notified();
            tokio::pin!(wait);
            wait.as_mut().enable();
            if self.is_cancelled() {
                return;
            }
            wait.await;
        }
    }

    pub(crate) fn outcome(&self) -> RelaySealOutcome {
        match &*self.state.lock().unwrap_or_else(|e| e.into_inner()) {
            RelayWriteState::Undecided => RelaySealOutcome::Undecided,
            RelayWriteState::NotSent(_) => RelaySealOutcome::NotSent,
            RelayWriteState::PossiblyWritten => RelaySealOutcome::PossiblyWritten,
        }
    }

    pub(crate) fn not_sent_reason(&self) -> Option<String> {
        match &*self.state.lock().unwrap_or_else(|e| e.into_inner()) {
            RelayWriteState::NotSent(reason) => Some(reason.clone()),
            _ => None,
        }
    }

    /// 等待首写裁决，调用方必须提供有限截止时间。
    pub(crate) async fn wait_sealed(&self, deadline: tokio::time::Instant) -> RelaySealOutcome {
        loop {
            let outcome = self.outcome();
            if outcome != RelaySealOutcome::Undecided {
                return outcome;
            }
            let wait = self.notify.notified();
            tokio::pin!(wait);
            wait.as_mut().enable();
            // 注册后再复核，避免裁决发生在检查与挂起之间。
            if self.outcome() != RelaySealOutcome::Undecided {
                return self.outcome();
            }
            if tokio::time::Instant::now() >= deadline {
                return self.outcome();
            }
            let _ = tokio::time::timeout_at(deadline, wait).await;
        }
    }
}

/// C03：构帧前请求 future 被丢弃时写入首写边界的零写原因码。帧尚未交给 writer
/// 队列 → 结构上可证零字节写出；外层 wrap 到期/调用方取消不得把它误落为 Unknown。
pub(crate) const PRE_FRAME_ZERO_WRITE_REASON: &str = "pre_frame_zero_write";

/// C03：构帧前零写守卫。持有一条尚未交给 writer 的首写边界；若请求 future 在
/// **任何 await 点**被丢弃（外层 wrap 到期、调用方取消），`Drop` 把「零字节可证」
/// 封存到边界上——外层即按明确零写收尾（回队/终态），而不是退化为 Unknown。
///
/// 交棒纪律：帧一旦进入 writer 队列（`FrameCmd` 已生成并入队）必须立即
/// [`Self::disarm`]；此后由 `FrameCmd` 的 Drop / writer 首写裁决负责，守卫不得
/// 再替 writer 声称零写（否则会把已写出的帧误判为可重发）。
pub(crate) struct PreFrameZeroWriteGuard {
    boundary: Option<std::sync::Arc<RelayWriteBoundary>>,
    armed: bool,
    reason: &'static str,
}

impl PreFrameZeroWriteGuard {
    pub(crate) fn new(
        boundary: Option<std::sync::Arc<RelayWriteBoundary>>,
        reason: &'static str,
    ) -> Self {
        Self {
            boundary,
            armed: true,
            reason,
        }
    }

    /// 帧已交给 writer 队列（或调用方已显式封存）：此后 Drop 不再发言。
    pub(crate) fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PreFrameZeroWriteGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if let Some(boundary) = self.boundary.as_deref() {
            boundary.seal_not_sent(self.reason);
        }
    }
}

/// Task7：私有 Frame 写出伴随（crate 内可见、可 Clone）——租约 keepalive 钩子
/// 与调度准入标记成组传递（adapter 私有 start-turn/dispatch → connection crate
/// 内 `request_with_admission`）。不进 public 协议面：`RpcRequest` 字段与 public
/// `request` 签名不变。
#[derive(Clone, Default)]
pub(crate) struct FrameWriteContext {
    /// 原 interaction_hook 参数位内容（租约 keepalive ∨ priority recheck 合成钩子）。
    pub(crate) interaction_hook: Option<InteractionRecheck>,
    /// 本帧的调度准入标记；`None` = 无优先调度伴随（普通读 RPC/假体路径）。
    pub(crate) admission: Option<std::sync::Arc<AttemptAdmission>>,
    /// 自动接力专用首写事务；其他路径不设置。
    pub(crate) auto_relay_write_plan:
        Option<crate::services::codex_control::router::AutoRelayWritePlan>,
    /// 自动接力本次派发的独立首写证据（RPC waiter 生命周期之外）。
    pub(crate) relay_write_boundary: Option<std::sync::Arc<RelayWriteBoundary>>,
    pub(crate) first_write_deadline: Option<tokio::time::Instant>,
}

/// 投递结果。`NotSent` = 保守判定**零投递**（写尝试开始前即失败）；`UnknownDelivery`
/// = 已发出但结果未知——**禁止**自动重试、禁止自动 fallback（spec S5）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Delivery {
    NotSent,
    Accepted,
    Rejected,
    UnknownDelivery,
}

impl Delivery {
    /// 账本/DTO 的稳定字符串（`Delivery` 的 serde 值，单一来源）。
    pub fn as_str(self) -> &'static str {
        match self {
            Delivery::NotSent => "not_sent",
            Delivery::Accepted => "accepted",
            Delivery::Rejected => "rejected",
            Delivery::UnknownDelivery => "unknown_delivery",
        }
    }
}

/// 动作类型。只承载真正可执行的动作，未知协议类别不进这里（投影里走
/// `PendingKind::Unsupported`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionKind {
    Send,
    CommandApproval,
    /// #172/T7：文件变更审批（decision 方法 `thread-follower-file-approval-decision`）
    FileChangeApproval,
    PermissionsApproval,
    UserInput,
    /// F03：异步 Question 的**正式答题**（独立动作类别；进动作账本，但**不进普通
    /// 消息 FIFO**——它开启真实回合并有独立屏障）。
    AsyncQuestion,
    /// 打断桌面当前回合（`thread-follower-interrupt-turn`）。**不进动作账本**（打断
    /// 不经队列登记），只用于 ActionContext/审计语义如实——2026-10-22 复审 P3-3：
    /// 打断审计上下文不再复用 `Send`。
    Interrupt,
}

/// 动作账本状态（`codex_actions.state`；与 Task 7 DAO 共用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionState {
    Queued,
    Reserved,
    Accepted,
    Rejected,
    Unknown,
    Cancelled,
}

/// 控制路由。`HeadlessCompat` 仅普通消息可降级；审批/结构化回答绝不降级为普通消息。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlRoute {
    DesktopIpc,
    HeadlessCompat,
    /// macOS Accessibility 直写通道：**在同一 App 内**向已是当前会话的目标提交纯文本。
    ///
    /// # 与 `DesktopIpc` 的区别（刻意不同）
    ///
    /// | 面 | `DesktopIpc` | `DesktopAx` |
    /// | --- | --- | --- |
    /// | 传输 | IPC 信封 | AX 元素操作 |
    /// | 「已受理」的含义 | App 回执 | 无受理概念，只有只读观察 |
    /// | 送达确认 | 回合/记录绑定 | 消息出现 + 编辑器被消费 |
    /// | 归因上限 | 可到 `Verified` | 无 App 契约时到 `MaybeSubmitted` |
    ///
    /// **不得**把 AX 动作记成 `DesktopIpc`：那会让 IPC 专属的去重、屏障与
    /// 完成证据逻辑误以为拿到了 App 回执。凡是按 `route == DesktopIpc` 判断的地方，
    /// AX 动作都必须落到"不是 IPC"那一侧，并由调用方**显式**处理。
    DesktopAx,
    /// Windows UI Automation 直写通道（默认关闭的开发候选）。
    ///
    /// # 为什么必须是独立取值而不是复用 `DesktopAx`
    ///
    /// Windows 与 macOS 的**身份证据根本不同**：
    ///
    /// | 面 | `DesktopAx`（macOS） | `DesktopUia`（Windows） |
    /// | --- | --- | --- |
    /// | 目标寻址 | 侧栏行 `ChromeAXNodeId` + `aria-current` | **内容区指纹 == rollout 尾部** |
    /// | 是否暴露选中态 | 是 | **否**（2026-11-29 实测无 `SelectionItemPattern`） |
    /// | 是否暴露线程 ID | 部分（侧栏节点身份） | **否**（549 节点 GUID 命中 0） |
    ///
    /// 若把 Windows 动作记成 `DesktopAx`，任何按 `route == DesktopAx` 判断的地方都会
    /// 误以为"侧栏行身份已核对"，而 Windows 上根本拿不到那个信号。因此独立取值，
    /// 让两类证据不可互换。
    DesktopUia,
    /// Windows 官方 Codex App **原生队列**通道（默认关闭的独立隔离候选）。
    ///
    /// 通过当前运行中官方安装包内的 CLI 执行 `queue --thread <A> --message <text>`，
    /// 与 IPC/UIA/AX 的证据面刻意分开：
    ///
    /// * 不是 IPC 回执：`queued_waiting` 只表示 CLI 已受理入队，绝不冒充送达；
    /// * 不是 UIA 证据：不复用 UIA journal/follower/A_ONLY/W4 或票据表；
    /// * 不是 AX：Windows 上不存在的侧栏身份语义。
    ///
    /// 与其它 route 一样由持久账本承载；不得因资格更新而改派既有动作。
    DesktopNativeQueue, // serde snake_case => "desktop_native_queue"
    None,
}

/// 能力四档（spec F8）：用户看到的是实际能力，不是「理论上支持」。
/// `ReadOnly`（#172 解耦新增）：**只读链可用、写未开放**——`state` 独立决定「能不能
/// 看」，`send` 独立决定「能不能发」；旧实现要求 `send && state` 才可看，把只读取证
/// 结果绑死在发送能力上。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlAvailability {
    Controllable,
    SendOnly,
    ReadOnly,
    CompatOnly,
    Unavailable,
}

/// 平台能力集。`false` 表示该 build 尚未活体验证，不表示协议实现不存在；
/// 只有 Task 10 真机闭环 PASS 才允许翻转 profile 常量。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapabilitySet {
    pub send: bool,
    pub state: bool,
    pub command: bool,
    pub permissions: bool,
    pub blocking_input: bool,
    /// 打断桌面当前回合（`thread-follower-interrupt-turn`）。`false` = 该 build
    /// 尚未活体验证，**不代表协议不存在**（Desktop 侧方法表已登记该方法）。
    pub interrupt: bool,
}

/// 完成的动作回执（持久化于 `codex_actions.receipt_json`，HTTP 原样返回）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionReceipt {
    #[serde(rename = "actionId")]
    pub action_id: String,
    pub delivery: Delivery,
    pub route: ControlRoute,
    #[serde(rename = "turnId")]
    pub turn_id: Option<String>,
    #[serde(rename = "envelopeId")]
    pub envelope_id: Option<String>,
    #[serde(rename = "reasonCode")]
    pub reason_code: Option<String>,
}

/// 动作视图（发给浏览器；不携带正文/答案）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexActionView {
    #[serde(rename = "actionId")]
    pub action_id: String,
    pub state: ActionState,
    /// 当前设备视角的 FIFO 位置（1 起）；非 queued 为 None。
    pub position: Option<usize>,
    pub receipt: Option<ActionReceipt>,
    /// S3 投递阶段（稳定动作查询的消费面，设计 §5.2 前台五分类的账本投影）：
    /// `queued`（排队/校验等待）/ `dispatching`（reserve 后、终态前——含前台已结束、
    /// 后台收尾中的「待确认」）/ `settled`（账本终态）。由 state 派生，不单独持久化。
    #[serde(default)]
    pub stage: DeliveryStage,
    /// P4：排队正文的展示预览（原样取自账本 `queued_text`，服务端截前 120 个字符
    /// ——按字符边界切，不剥签名、不改内容；前端自行剥移动端签名后缀再截显示长度）。
    /// 仅仍有 queued_text 的行有值；reserved/终态行 queued_text 已清 → None（既有行为）。
    #[serde(
        default,
        rename = "textPreview",
        skip_serializing_if = "Option::is_none"
    )]
    pub text_preview: Option<String>,
    /// 控制路由（`desktop_ipc` / `desktop_native_queue` 等）；旧 JSON 缺省为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<ControlRoute>,
}

/// S3 投递阶段枚举（`CodexActionView.stage`；serde snake_case）。
/// 截止原因不在本枚举——经回执 `reasonCode` 表达（`front_budget_elapsed` /
/// `wrapup_elapsed` / `late_result` / `late_slot_capacity`，单源见
/// `services/codex_control/router.rs` 常量）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryStage {
    /// 排队/校验等待（state=queued）。
    #[default]
    Queued,
    /// 派发中（state=reserved）：前台等待可能已结束，动作由后台预算有界收尾。
    Dispatching,
    /// 账本终态（accepted/rejected/unknown/cancelled）。
    Settled,
}

impl DeliveryStage {
    /// 从账本状态派生投递阶段（`view_of` 单点消费）。
    pub fn of_state(state: ActionState) -> Self {
        match state {
            ActionState::Queued => Self::Queued,
            ActionState::Reserved => Self::Dispatching,
            _ => Self::Settled,
        }
    }
}

/// S4 只读核对结论（`CodexActionVerifyView.outcome`；设计 §6.1 结果表）。
/// 词汇与稳定动作查询同源（stage 复用 [`DeliveryStage`]），不另造分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodexVerifyOutcome {
    /// 明确零投递证明（账本 NotSent 终态 / cancelled）——解除对应投递不确定屏障
    /// （该类动作本就无屏障在册）。
    NotDelivered,
    /// 送达/已受理（账本 accepted 既有事实，或核对经迟到回执/正式 userMessage
    /// 回显收敛 accepted）。运行顺序限制仍按绑定 Turn 实时状态（不立即 flush）。
    Delivered,
    /// 已受理但始终无 turnId 且核对无法补绑——「消息已受理，执行状态待确认」；
    /// 显式解除运行屏障的出口（force-continue）对它开放。
    AcceptedUnbound,
    /// 无证据 / 快照缺失或过期 / 查不到原消息——继续待确认、保留屏障
    ///（「没找到」≠「没发送」）。
    Unresolved,
}

/// S4 只读核对结果（`GET /codex/action/verify`；serde camelCase）。
/// `run_limit_released` = 本次核对按「绑定 Turn 终态证据 + 新鲜目标状态」解除了
/// 运行顺序限制（与设计 §6.1 结果表第 4 行对应）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexActionVerifyView {
    #[serde(rename = "actionId")]
    pub action_id: String,
    pub stage: DeliveryStage,
    pub outcome: CodexVerifyOutcome,
    #[serde(rename = "turnId")]
    pub turn_id: Option<String>,
    pub run_limit_released: bool,
    #[serde(rename = "reasonCode")]
    pub reason_code: Option<String>,
    pub verified_at: i64,
}

/// 队列视图。`blocked_reason_code` 非 None（如 `compat_outstanding`）时排队不派发，
/// 前端必须展示说明而不是让用户盲等。`barrier_action_ids` 是在册屏障的动作清单
///（2026-10-19 无出口屏障修复）：人工解除端点（POST /codex/queue/force-continue）
/// 的靶向清单；`#[serde(default)]` 兼容旧载荷消费方。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexQueueView {
    pub actions: Vec<CodexActionView>,
    #[serde(rename = "blockedReasonCode")]
    pub blocked_reason_code: Option<String>,
    #[serde(default)]
    pub barrier_action_ids: Vec<String>,
    /// 本 Desktop build 是否已活体验证「打断当前回合」（`interrupt` 能力位）。
    /// false = 队列面板**不得**渲染打断按钮（渲染了也只会 503）——2026-10-22 复审
    /// P2-2：无能力 build 的按钮在源头隐藏；`#[serde(default)]` 兼容旧载荷消费方。
    #[serde(default)]
    pub can_interrupt: bool,
    /// 该线程是否存在暂停行。`#[serde(default)]` 兼容旧载荷消费方。
    #[serde(default, rename = "queuePaused")]
    pub queue_paused: bool,
    /// 最早一条暂停行的原因。未暂停时为 None。
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "queuePauseReason"
    )]
    pub queue_pause_reason: Option<String>,
    /// 用户当前核对的最早暂停的稳定身份（现有 pause_token）。恢复请求必须原样
    /// 回传；老库 NULL 行/旧载荷缺省 = None，前端不得猜测清除任意暂停。
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "queuePauseToken"
    )]
    pub queue_pause_token: Option<String>,
    /// 所有暂停行都可在绑定回合到达终态后自动解除。
    #[serde(default)]
    pub stop_pause_auto_resumes: bool,
}

/// 官方 Desktop 持有租约：owner 身份随连接生命周期变化（spec F6），epoch 由
/// supervisor 每次重连递增，generation 按 Thread 单调增加；旧 lease 一律不得用于
/// 后续控制。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnerLease {
    pub key: ThreadKey,
    #[serde(rename = "clientId")]
    pub client_id: String,
    pub epoch: u64,
    pub generation: u64,
}

/// T02（投影落地守卫）：投影的**增量版本束**——SSE 快照/state、GET 读 DTO、轮询
/// 同源下发，前端（`codex-projection-order.ts`）据此把 GET／SSE／手动刷新收进
/// 同一落地守卫：迟到的旧响应不得覆盖新状态。
///
/// 字段与服务端 `supersedes`（`remote/codex_ipc.rs`）的事实模型一一对应
/// （epoch > generation > stale/revision > local_seq）；`instance_id` 绑定本次
/// hub 世系（`CodexControlHub::owner_boot`，同进程重建 hub 也换新）——跨服务
/// 重启的随机 instanceId 之间不可直接比较，前端只在「当前代际最新握手」时允许
/// 切换 instance。**不得**在每次 GET 生成新 instanceId（那会让跨响应比较失效）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectionVersion {
    /// 本 hub 的启动/装配身份（N07 `owner_boot`；进程级世系，非每次请求随机值）。
    pub instance_id: String,
    pub owner_epoch: u64,
    pub owner_generation: u64,
    /// 与投影本体 `revision` 同源（可空：无 Desktop revision 的事件按 local_seq 竞争）。
    pub revision: Option<u64>,
    /// 与投影本体 `local_seq` 同源（终审 F5 的本地发布序号）。
    pub local_seq: u64,
}

// ===== 批次3（合同 §8）：题卡展示冻结 overlay 的 wire DTO（与 FE
// codexQuestionSkipApi.ts 的 GroupDisplayView / QuestionDisplayGroupView /
// QuestionSkipHistoryView / QuestionSkipHistoryQuestion 逐字段相同；camelCase 键 /
// snake_case 枚举值；不下发时整个字段省略 = 前端按 absent 保 lastlegal）=====

/// group4 wire 身份（FE `GroupIdentity4`）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuestionGroupIdentity4 {
    pub thread_id: String,
    pub source_turn_id: String,
    pub source_item_id: String,
    pub content_generation: String,
}

/// 展示决策（FE `"active" | "skipped"`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionDisplayDecision {
    Active,
    Skipped,
}

/// 原生效果（FE `QuestionNativeEffect`；`closed_verified` 之外任何值都不得宣称已关闭）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionNativeEffect {
    ClosedVerified,
    NotPresentVerified,
    Unresolved,
    Unsupported,
}

/// current 展示组视图（FE `QuestionDisplayGroupView`；skip 资格判定用）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuestionDisplayGroupView {
    pub group: QuestionGroupIdentity4,
    /// DB 当前展示 revision（known 无行读视图 = 0；active/0 只用于该读视图）。
    pub revision: i64,
    pub decision: QuestionDisplayDecision,
    /// 该组最新 skip 动作落账 native（restore 不遮蔽；无动作行 = None）。
    #[serde(rename = "latestNativeEffect")]
    pub latest_native_effect: Option<QuestionNativeEffect>,
    /// 机器码（`SkipReason::None` → null，不伪造原因）。
    #[serde(rename = "reasonCode")]
    pub reason_code: Option<String>,
    /// 来源完整性证明（raw source proof；与投影尾窗 truncated 无关）。
    pub source_complete: bool,
    /// 来源声明题数（source builder declared_count，不数 filtered asyncQuestions）。
    #[serde(rename = "sourceQuestionCount")]
    pub source_question_count: usize,
}

/// 历史条目附带的题文快照（FE `QuestionSkipHistoryQuestion`；恢复入口展示事实）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuestionSkipHistoryQuestion {
    #[serde(rename = "questionKey")]
    pub question_key: String,
    #[serde(rename = "questionIndex")]
    pub question_index: i64,
    pub title: String,
    pub options: Vec<String>,
}

/// 历史视图（FE `QuestionSkipHistoryView`；真实承接的跳过事件，restore 只来自这里）。
/// 外层 decision/revision 是该组 DB 当前展示态（restore 后 active 历史保留），
/// 与 latest native 分开表达；旧行 NULL 快照 → `question = null`（不借新代题文）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuestionSkipHistoryView {
    pub group: QuestionGroupIdentity4,
    pub revision: i64,
    pub decision: QuestionDisplayDecision,
    #[serde(rename = "latestNativeEffect")]
    pub latest_native_effect: Option<QuestionNativeEffect>,
    #[serde(rename = "reasonCode")]
    pub reason_code: Option<String>,
    pub question: Option<QuestionSkipHistoryQuestion>,
}

/// Thread 状态投影（spec 3.3：IPC 原始 state 不直接进入远程 API）。正文尾窗
/// 1 MiB / 500 条，超出标 `truncated`。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadProjection {
    #[serde(rename = "threadId")]
    pub thread_id: String,
    pub revision: Option<u64>,
    pub stale: bool,
    pub availability: ControlAvailability,
    pub capabilities: CapabilitySet,
    /// idle / active / failed / unknown（由 runtime status 与 turn history 推得）
    pub runtime_status: String,
    /// 内容健康状态（2026-10-18 形态适配）：与写能力正交——能发送不代表历史已
    /// 载入；读取出错（unsupported）不得呈现为「真实空会话」
    pub content_state: ContentState,
    pub messages: Vec<ProjectedMessage>,
    pub truncated: bool,
    /// 历史代际 token（同代分页锚点）：与消息页 `historyToken` **同构**——绑定线程、
    /// owner 代际、镜像重建代与「尾窗之前消息的身份序」。客户端把尾窗最早一条当
    /// `before_id` 时，必须原样回传本字段；旧载荷缺省为空串（不得据此分页）。
    #[serde(default)]
    pub history_token: String,
    pub pending: Vec<PendingView>,
    /// #172/T9a：探测结论的**只读事实**（这台 build 的读链探测到哪一步了）。
    ///
    /// **只读**：不携带任何写语义，也不改变既有字段的含义——它只是把「为什么这台
    /// build 只能只读/不能写」这一事实如实说给前端看。
    pub probe_status: ProbeStatus,
    /// T03：异步 Question 视图（逐题独立生命周期；老载荷缺字段 → 空数组）。
    ///
    /// **注意**：空数组不等于"没有未答题"——缺字段时按"未知"展示（不据此清卡）。
    #[serde(default, rename = "asyncQuestions")]
    pub async_questions: Vec<crate::services::codex_desktop_ipc::async_question::AsyncQuestionView>,
    /// T02：**逐操作有效集合**（后端唯一事实；spec §3.1「UI 不自行拼按钮」）。
    ///
    /// 老载荷缺字段 → [`super::capability::EffectiveOperations::unknown`]（全部
    /// 操作"未知/不可用"），**不据此推断任何能力**。普通消息仍以既有发送门为准。
    #[serde(default, rename = "effectiveOperations")]
    pub effective_operations: super::capability::EffectiveOperations,
    /// 复审 R-T4 后端：该 Thread 的队列暂停（打断后旧队列冻结，恢复只经用户显式
    /// 「继续发送」）。**队列控制状态有自己的可靠传播**——暂停变化点（前置落行/
    /// 撤回/resume/settle）都重发布该线程投影（local_seq 决胜穿透），不依赖
    /// Desktop 状态帧做必然触发器。读失败按 true 保守（与发送门同口径）。
    #[serde(default, rename = "queuePaused")]
    pub queue_paused: bool,
    /// Owner 代际（epoch, generation）：**不序列化给前端**，只用于 SSE 首快照与
    /// 订阅缓冲事件的先后判定（跨 owner revision 可能回退，不能只比 revision）。
    #[serde(skip)]
    pub owner_epoch: u64,
    #[serde(skip)]
    pub owner_generation: u64,
    /// 终审 F5：**本地投影序号**（与 Desktop revision 完全分离）：快照路径在镜像
    /// 临界区内盖章（= 观察到的版本）；发布路径经发布点的 **CAS 预留**取得
    /// （复审 round 5 W1：以观察版本为比较值预留下一版，观察被越过即重观察——
    /// 不再按发送时刻分配）。用途 = SSE `supersedes` 的最终
    /// 决胜——Desktop 侧标识（epoch/generation/revision/stale）全同时，本地策略
    /// 更新（schema 证据安装/恢复、探测通过的重发布）靠它竞争，**不伪造
    /// revision**；序号单调递增，旧世界的投影不可能反超新序号（不回退）。
    /// 手工构造（测试夹具/旧路径缺省）= 0：与既有「无序号」事件语义一致。
    #[serde(skip, default)]
    pub local_seq: u64,
    /// T02：增量版本束（远程层**发射点**盖章；见 [`ProjectionVersion`]）。
    /// `None` = 未盖章（内部值/旧路径）——序列化时整个字段省略，前端按旧载荷
    /// 退化规则处理（不获得新写资格；写门本就不在前端）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projection_version: Option<ProjectionVersion>,
    /// T03：**新鲜镜像同次观察**的活动回合 id（canonical 序最后一个 `inProgress`
    /// Turn）。它只是前端「停止本轮」按钮的**目标**，**不替代后端 writer 校验**
    /// （expectedTurnId 安全阀照旧）。idle（无活动回合）/unknown/stale/无镜像 →
    /// `None`；旧载荷缺字段 → `None`。投影与该 id 在镜像临界区内同次观察产生，
    /// 不存在"投影新、回合旧"的错位窗口。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_turn_id: Option<String>,
    /// 批次3（合同 §8/§9 首批聚合⑦）：题卡展示冻结 overlay 的 current 账
    /// （每 source group 恰一组）。`None` = 该账省略（history 未装载 / 无健康
    /// current raw）——旧 fixture/旧载荷缺省 None，绝不假填 []。GREEN 由
    /// `display::overlay_projection` 在 mirrors 同次观察装配。
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "questionDisplayGroups"
    )]
    pub question_display_groups: Option<Vec<QuestionDisplayGroupView>>,
    /// 批次3：整线程冻结 skip 历史账（restore 入口的展示事实）。`None` = 账省略；
    /// 已知无行是 `Some(vec![])`，二者不可混。
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "questionSkipHistory"
    )]
    pub question_skip_history: Option<Vec<QuestionSkipHistoryView>>,
    /// 批次3：同观察戳（display 模块私签，携带该次冻结缓存 epoch）。**不上线**
    /// （serde skip）；发布点经 `with_publish_eligibility` 按它核验资格。
    #[serde(skip, default)]
    pub(crate) display_stamp:
        Option<crate::services::codex_question_skip::display::DisplayObservationStamp>,
}

impl ThreadProjection {
    /// 以给定 hub 世系身份现算版本束（发射点调用；只读既有字段，不改投影本身）。
    pub fn projection_version_of(&self, instance_id: &str) -> ProjectionVersion {
        ProjectionVersion {
            instance_id: instance_id.to_string(),
            owner_epoch: self.owner_epoch,
            owner_generation: self.owner_generation,
            revision: self.revision,
            local_seq: self.local_seq,
        }
    }

    /// 外部集成 fixture 的合法补全基座（B1）：外部测试 crate 无法命名 `pub(crate)`
    /// 的 [`ThreadProjection::display_stamp`]，新增展示扩展字段后旧字面量必然
    /// 缺字段编译失败。本基座给全字段中性值；调用方以 `external_fixture_base()`
    /// 起手**逐字段赋值**覆盖其关注的公有字段（结构体更新语法 `..base` 因
    /// FRU 对私有字段可见性要求在外部 crate 不可用，R4 实测）。
    /// `display_stamp` 是 display 模块私签，恒 `None`——外部不能伪造同观察
    /// 资格，`with_publish_eligibility` 的核验语义不受影响。
    ///
    /// 中性值取向：能力全 false / 不可控 / Loading / 队列保守暂停；生产路径
    /// 禁用本基座（仅 fixture 组装用，覆盖后不残留任何占位值进断言）。
    pub fn external_fixture_base() -> Self {
        Self {
            thread_id: String::new(),
            revision: None,
            stale: false,
            availability: ControlAvailability::Unavailable,
            capabilities: CapabilitySet {
                send: false,
                state: false,
                command: false,
                permissions: false,
                blocking_input: false,
                interrupt: false,
            },
            runtime_status: String::new(),
            content_state: ContentState::Loading,
            messages: Vec::new(),
            truncated: false,
            history_token: String::new(),
            pending: Vec::new(),
            async_questions: Vec::new(),
            effective_operations: super::capability::EffectiveOperations::unknown(),
            probe_status: ProbeStatus::idle(),
            queue_paused: true,
            owner_epoch: 0,
            owner_generation: 0,
            local_seq: 0,
            projection_version: None,
            active_turn_id: None,
            question_display_groups: None,
            question_skip_history: None,
            display_stamp: None,
        }
    }
}

/// 探测结论的**只读事实**（#172/T9a；随投影下发）。
///
/// 数据来源全部是既有只读能力：单飞器（在飞探测）+ 探测账本 `codex_ipc_probe` 的
/// `(probe_key, capability='state')` 行。**取不到就不猜**（`state = idle`、
/// `reasonCode = null`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeStatus {
    /// `idle` / `probing` / `probed` / `inconclusive` / `failed`。
    pub state: ProbeStatusState,
    /// 最后一次探测到哪一级（`P0`..`P3`）；无记录 → `null`。
    pub stage: Option<String>,
    /// 机器码（snake_case；词表见 `crate::services::codex_desktop_ipc::reason_code`）。
    /// 无 → `null`。
    #[serde(rename = "reasonCode")]
    pub reason_code: Option<String>,
}

/// 探测只读事实的状态档（与账本 `ProbeState` 同形但**不含** `verified`：
/// `verified` 只来自 shipped 表，不是探测结论）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProbeStatusState {
    /// 尚无该 build 的任何探测记录（`reasonCode` 通常是 `desktop_build_unverified`）。
    Idle,
    /// 探测在飞。
    Probing,
    /// 探测通过（读链已实证）。
    Probed,
    /// 不确定（有 attempt、无结论、非判死——按退避重试）。
    Inconclusive,
    /// 明确失败（协议/连接形态不可用——不自动重试）。
    Failed,
}

impl ProbeStatusState {
    /// 线上/日志词（与 serde 形态一致）。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Probing => "probing",
            Self::Probed => "probed",
            Self::Inconclusive => "inconclusive",
            Self::Failed => "failed",
        }
    }
}

impl Default for ProbeStatus {
    fn default() -> Self {
        Self::idle()
    }
}

impl ProbeStatus {
    /// `idle` + **无码**（取不到：不猜）。
    pub fn idle() -> Self {
        Self {
            state: ProbeStatusState::Idle,
            stage: None,
            reason_code: None,
        }
    }

    /// `idle` + `desktop_build_unverified`（该 build 尚无任何探测记录）。
    pub fn unverified() -> Self {
        Self {
            state: ProbeStatusState::Idle,
            stage: None,
            reason_code: Some(
                crate::services::codex_desktop_ipc::reason_code::DESKTOP_BUILD_UNVERIFIED
                    .to_string(),
            ),
        }
    }

    /// `probing`（探测在飞；级次未知 → `stage = null`）。
    pub fn probing() -> Self {
        Self {
            state: ProbeStatusState::Probing,
            stage: None,
            reason_code: None,
        }
    }
}

/// 内容健康状态（`contentState`）：ready 且真实 0 条才允许显示「暂无消息」；
/// loading/partial 必须标记未全载入；unsupported 表示读取异常待核对。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ContentState {
    /// 首帧 snapshot 未到 / Turn 列表未载完（history.isComplete ≠ true）
    Loading,
    /// Turn 列表与各 turn items 均完整（此时真实 0 条 = 真空会话）
    Ready,
    /// Turn 列表完整但部分 turn 的 items 未载完（itemsPagination 标记）
    Partial,
    /// `turnHistory.history` 形态不可读——读取异常，不冒充空历史
    Unsupported,
}

/// UI-A：canonical `commandExecution` 的安全结构化投影。只含命令、工作目录、
/// 聚合输出、item 原始状态与退出码；不携带 processId/source/原始 action 等内部字段。
/// `status` 不映射 Turn 成功；`durationMs` 语义未验，刻意不投影。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectedCommandExecution {
    pub command: Option<String>,
    pub cwd: Option<String>,
    pub output: Option<String>,
    pub status: Option<String>,
    pub exit_code: Option<i64>,
    /// 任一文本字段发生敏感赋值脱敏即为 true（不说明脱敏原文）。
    pub redacted: bool,
    /// 任一文本字段超过服务端上限即为 true；正文已有显式截断标记。
    pub truncated: bool,
}

/// 投影消息（正文条目）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectedMessage {
    pub id: String,
    pub role: String,
    pub kind: String,
    pub text: String,
    pub ts: Option<i64>,
    /// 稳定回合身份；旧载荷缺省 → None（不参与消息去重/投递判定）。
    #[serde(default)]
    pub turn_id: Option<String>,
    /// **兼容扩展（T15）**：Desktop canonical Turn 实体的原始 `status` 标量
    /// （已知枚举：`inProgress` / `completed` / `failed` / `interrupted` /
    /// `cancelled`）。只在该 Turn 于 canonical 引用链上**无歧义**时下发：
    /// 缺 status、同 turnId 多副本缺状态或状态冲突 → None（不猜）。
    ///
    /// **不是生命周期承诺**：本字段不表示"成功/终态"，消费方必须自行白名单；
    /// 未知值原样透出，绝不映射为 completed。旧载荷缺字段 → None（兼容）。
    /// 超长畸形状态不原样下发：投影前按 `bounded_id` 纪律换成 `sha256:<hex>`
    /// 稳定摘要（常规短值原样保留），避免单条元数据击穿尾窗/历史页预算。
    /// 本字段**不参与**内容指纹与历史页 token（`mirror::fingerprint_message`）——
    /// 回合从 inProgress 转终态不得使已翻出的历史页失效；客户端缓存页可能因此
    /// 保留旧状态（T16 消费时必须定义新鲜度规则）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_status: Option<String>,
    /// UI-A：`commandExecution` 的结构化安全内容；其它 item/旧载荷为 None。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_execution: Option<ProjectedCommandExecution>,
    /// 结构化附件（每消息 ≤128；省略见 `omitted_artifact_count`）。
    #[serde(default)]
    pub artifacts: Vec<ProjectedArtifact>,
    /// 完整 canonical 回合的图片卡总数；尾窗裁剪与 UI 12 图限额都不改变它。
    #[serde(default)]
    pub turn_image_count: usize,
    /// 仅服务端数量／字节预算省略；与 UI 展示限额分开，不保证已进入文件池。
    #[serde(default)]
    pub omitted_artifact_count: usize,
    /// 首条正式答复摘要，供旧客户端显示。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interaction_answer: Option<InteractionAnswerSummary>,
    /// 多题信封的完整答复，按信封顺序排列。单题只下发首条，两个字段均计入消息预算。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub interaction_answers: Vec<InteractionAnswerSummary>,
}

/// 正式答复的安全呈现摘要（T03；`correlated=false` 表示未配对到已知题）。
///
/// **不携带写语义**：它只说明"这条用户消息把哪个题答成了什么"，不提升任何动作
/// 的送达状态（送达与生命周期仍由 `AsyncQuestionView` 的派生状态表达）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InteractionAnswerSummary {
    /// 官方紧凑题目标识（与 `AsyncQuestionView.questionKey` 同一字符串空间）。
    pub question_key: String,
    /// 原题题干（安全展示；来自信封或原题）。
    pub question: String,
    /// 用户答案（安全展示）。
    pub answer: String,
    /// 是否配对到本线程的已知题（外部/引用文本不能自行提升为"已解决"）。
    pub correlated: bool,
}

/// 只读历史消息页状态（计划任务 4 的五个值，逐字对齐；**非正常状态不得被当作
/// 完整空页，也不得被解释为「没有更多」**——`reasonCode` 给出有界机器码）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessagesPageStatus {
    /// 返回了一页更早消息（还可能继续往前翻）。
    Ready,
    /// 真正到头：游标之前没有任何消息（空历史同理）。
    End,
    /// 历史尚未完整取得（Turn 列表不完整或 items 分页未载完）——只读 hydrate 后重试。
    Loading,
    /// 当前无法提供历史页：无镜像 / 镜像预算拒绝 / 结构不可读 / 代际已失效。
    Unavailable,
    /// 游标或历史 token 不再有效：缺游标、游标不存在、token 畸形或前缀已改写。
    CursorInvalid,
}

/// 同代只读消息页（`GET /m/api/v1/codex/thread/messages`）。`messages` 是**严格在
/// 游标之前**的一页（canonical 顺序：旧 → 新，最多 50 条 / 1 MiB 序列化字节）；
/// `historyToken` 是**下一页游标**对应的 token，客户端应原样回传。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessagesPage {
    /// `ready`/`end` 之外恒为空数组（不返回半页）。
    pub messages: Vec<ProjectedMessage>,
    /// 下一页锚点（= 页内最早一条）的历史代际 token；不可继续分页时为空串。
    #[serde(default)]
    pub history_token: String,
    /// 镜像 revision（只作展示/诊断，不参与 token）。
    pub revision: Option<u64>,
    /// 下一页游标（页内最早一条）；`ready` 之外为 null（含 `end`）。
    pub next_before: Option<String>,
    pub status: MessagesPageStatus,
    /// 有界机器码（状态映射见 `mirror::messages_page` 文档）；正常页为 null。
    pub reason_code: Option<String>,
}

/// 附件类别：本地图片卡 / 文档文件 chip / 外链（不经服务端代理下载）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    Image,
    Document,
    ExternalImage,
}

/// 附件来源：五类结构化引用 + 用户 `image.url` 的独立外链分支。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactSource {
    ImageGeneration,
    LocalImage,
    Mention,
    FileChange,
    ImageView,
    ImageUrl,
}

/// 本项目附件契约（与 `src/mobile/codexIpcApi.ts` 的 `ProjectedArtifact` 逐字段
/// 对齐）。`path` 是展示值、`file_key` 是文件池关联键；状态与变更类型只是有界
/// 原始字符串，不代表写盘成功；`unavailable_reason` 只表达「该引用不可预览/
/// 打开」，摘要/元数据的有界截断不写入该字段。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectedArtifact {
    pub artifact_id: String,
    pub kind: ArtifactKind,
    pub source: ArtifactSource,
    pub path: Option<String>,
    pub url: Option<String>,
    pub file_key: Option<String>,
    pub ordinal: usize,
    pub image_index_in_turn: Option<usize>,
    pub summary: Option<String>,
    pub source_status: Option<String>,
    pub change_kind: Option<String>,
    pub unavailable_reason: Option<String>,
}

/// 待处理交互类别。未知 method → `Unsupported`（actionable=false，只显示
/// 「此请求暂不支持远程处理」，不暴露 raw method/参数对象）。
///
/// `FileChangeApproval` 是 #172/T7 新增：`item/fileChange/requestApproval`（文件变更
/// 审批）与命令审批同属 L3，但 decision 方法名不同（`…-file-approval-decision`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingKind {
    CommandApproval,
    FileChangeApproval,
    PermissionsApproval,
    UserInput,
    Unsupported,
}

/// 待处理请求视图。`request_key` 是无损可逆字符串（`n:<十进制>` / `s:<原串>`），
/// 浏览器只回显 key/token；`context_token` 是服务端随机 UUID，绑定
/// boot/epoch/generation/thread/request，不含 owner 文本。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingView {
    #[serde(rename = "requestKey")]
    pub request_key: String,
    #[serde(rename = "contextToken")]
    pub context_token: String,
    pub kind: PendingKind,
    pub actionable: bool,
    #[serde(rename = "disabledReasonCode")]
    pub disabled_reason_code: Option<String>,
    /// 本卡**允许**的决策词（服务端策略单一来源：`accept` / `decline` / `cancel`）。
    /// 空 = 只能到桌面处理；卡片按钮只按这个列表渲染，前端不做策略判断。
    #[serde(rename = "allowedDecisions", default)]
    pub allowed_decisions: Vec<String>,
    pub command: Option<String>,
    pub cwd: Option<String>,
    pub reason: Option<String>,
    /// 文件变更审批（`item/fileChange/requestApproval`）的变更摘要；命令审批为 `None`。
    #[serde(rename = "fileSummary", default)]
    pub file_summary: Option<String>,
    #[serde(rename = "permissionSummary")]
    pub permission_summary: Option<String>,
    pub questions: Vec<QuestionView>,
    /// UI-A：pending 请求 params 自带的稳定归属；缺失/空串 = None，不从 requestKey 猜。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
    /// 与该 turnId 同源且无歧义的原始 Turn 状态；未知/冲突为 None。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_status: Option<String>,
}

/// 结构化问题（Plan blocking input）。`is_secret` 的回答不入审计/日志/错误文本。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuestionView {
    pub id: String,
    pub header: String,
    pub question: String,
    #[serde(rename = "isOther")]
    pub is_other: bool,
    #[serde(rename = "isSecret")]
    pub is_secret: bool,
    pub options: Vec<QuestionOption>,
    /// T04：该题可用的答案策略（后端按**当前已核验契约**给出；前端不自行推断）。
    ///
    /// 老载荷缺字段 → 保守单值（[`AnswerPolicy::conservative`]），不因字段名猜多值。
    #[serde(default)]
    pub answer_policy: AnswerPolicy,
}

/// 单题的作答策略（T04，spec §5 功能点 4）。
///
/// 多值允许与否**只来自已核验契约**（当前分支：答案数组、无数量标志、真机多值
/// 记账成功），不来自"字段是数组"这种形状猜测。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnswerPolicy {
    /// 是否允许多值（当前已核验分支：是）。
    pub allow_multiple: bool,
    /// 单题答案数量上限（当前分支 32）。
    pub max_answers: u32,
    /// 是否允许自由文本（逐题 `isOther`，不按整个请求一刀切）。
    pub allow_free_text: bool,
}

impl AnswerPolicy {
    /// 当前已核验分支的策略（数组答案 + min/max 数量）。
    pub fn verified(allow_free_text: bool) -> Self {
        Self {
            allow_multiple: true,
            max_answers: 32,
            allow_free_text,
        }
    }

    /// 保守缺省（老载荷 / 未知分支）：单值、无自由文本。
    pub fn conservative() -> Self {
        Self {
            allow_multiple: false,
            max_answers: 1,
            allow_free_text: false,
        }
    }
}

impl Default for AnswerPolicy {
    fn default() -> Self {
        Self::conservative()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuestionOption {
    pub label: String,
    pub description: String,
}

/// 用户对待处理请求的动作。答案以原问题 ID 为键（不按显示顺序当 ID）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingAction {
    /// 单次批准（当前请求）。
    Approve,
    /// 拒绝当前请求（**不**终止回合）——只发 `decline`。
    Reject,
    /// 拒绝并**终止本轮**——只发 `cancel`（与 Reject 明确分开，不再隐式猜后果）。
    Cancel,
    Answer(BTreeMap<String, Vec<String>>),
}

/// Desktop pending id 按不透明标识处理（spec 3.5）：兼容整数和字符串，拒 float。
/// 不作为 JSON number 发给浏览器——`request_key` 为无损可逆字符串。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum PendingRequestId {
    String(String),
    Integer(serde_json::Number),
}

impl PendingRequestId {
    /// `n:<十进制整数>` / `s:<原字符串>`（无损失逆变换，见 `from_key`）。
    pub fn to_key(&self) -> String {
        match self {
            Self::String(s) => format!("s:{s}"),
            Self::Integer(n) => format!("n:{n}"),
        }
    }

    /// 逆变换；非规范形态（含 float、前缀缺失、非十进制）一律 `InvalidId`。
    pub fn from_key(key: &str) -> Result<Self, ProtocolError> {
        if let Some(rest) = key.strip_prefix("n:") {
            if !is_canonical_decimal(rest) {
                return Err(ProtocolError::InvalidId(format!(
                    "non-canonical integer requestKey: {key}"
                )));
            }
            let n: u64 = rest.parse().map_err(|_| {
                ProtocolError::InvalidId(format!("integer requestKey out of range: {key}"))
            })?;
            Ok(Self::Integer(serde_json::Number::from(n)))
        } else if let Some(rest) = key.strip_prefix("s:") {
            Ok(Self::String(rest.to_string()))
        } else {
            Err(ProtocolError::InvalidId(format!(
                "requestKey missing n:/s: prefix: {key}"
            )))
        }
    }
}

/// 只认 `0` 或不以 0 开头的纯 ASCII 十进制（拒绝 `+5`/`05`/`1.5`/空串）。
fn is_canonical_decimal(s: &str) -> bool {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    s == "0" || !s.starts_with('0')
}

impl<'de> Deserialize<'de> for PendingRequestId {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = serde_json::Value::deserialize(d)?;
        match v {
            serde_json::Value::String(s) => Ok(Self::String(s)),
            serde_json::Value::Number(n) if n.is_i64() || n.is_u64() => Ok(Self::Integer(n)),
            serde_json::Value::Number(_) => Err(serde::de::Error::custom(
                "float pending request id rejected (opaque id must be integer or string)",
            )),
            other => Err(serde::de::Error::custom(format!(
                "pending request id must be a string or integer, got: {other}"
            ))),
        }
    }
}

/// 协议/控制面错误。`reason_code` 上报 HTTP 层时映射为机器码字符串。
#[derive(Debug, Clone, PartialEq)]
pub enum ProtocolError {
    /// 方法不在 profile 版本表（未知 build/method 不盲目启用）
    UnsupportedMethod(String),
    /// requestKey / request id 非法
    InvalidId(String),
    /// 帧长度/UTF-8/JSON 非法（接收侧须关闭该连接）
    InvalidFrame(String),
    /// 状态机非法跃迁（如非法 patch/revision 空洞的具体形态由 mirror 判定）
    InvalidState(String),
    /// 过期上下文：旧 epoch/generation/过期 context_token
    StaleContext(String),
    /// 超出有界资源（帧预算/队列满/镜像预算）
    Capacity(String),
    Timeout(String),
    Disconnected(String),
}

impl std::fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedMethod(m) => write!(f, "unsupported method: {m}"),
            Self::InvalidId(m) => write!(f, "invalid id: {m}"),
            Self::InvalidFrame(m) => write!(f, "invalid frame: {m}"),
            Self::InvalidState(m) => write!(f, "invalid state: {m}"),
            Self::StaleContext(m) => write!(f, "stale context: {m}"),
            Self::Capacity(m) => write!(f, "capacity exceeded: {m}"),
            Self::Timeout(m) => write!(f, "timeout: {m}"),
            Self::Disconnected(m) => write!(f, "disconnected: {m}"),
        }
    }
}

impl std::error::Error for ProtocolError {}

/// 机器码字符串（HTTP 层 reasonCode / 审计用）。
impl ProtocolError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::UnsupportedMethod(_) => "unsupported_method",
            Self::InvalidId(_) => "invalid_id",
            Self::InvalidFrame(_) => "invalid_frame",
            Self::InvalidState(_) => "invalid_state",
            Self::StaleContext(_) => "stale_context",
            Self::Capacity(_) => "capacity",
            Self::Timeout(_) => "timeout",
            Self::Disconnected(_) => "disconnected",
        }
    }
}

/// UUID v4（自实现：仓库无 uuid crate 依赖，`rand::fill` 为既有惯例）。
/// 三类 UUID（action / envelope / clientUserMessageId）都从这里出，连续生成互不相等，
/// 且满足 [`crate::inject::headless::codex::is_uuid`]。
pub fn new_uuid() -> String {
    let mut b = [0u8; 16];
    rand::fill(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40; // version 4
    b[8] = (b[8] & 0x3f) | 0x80; // RFC 4122 variant
    let hex = |slice: &[u8]| -> String {
        slice
            .iter()
            .map(|x| format!("{x:02x}"))
            .collect::<Vec<_>>()
            .join("")
    };
    format!(
        "{}-{}-{}-{}-{}",
        hex(&b[0..4]),
        hex(&b[4..6]),
        hex(&b[6..8]),
        hex(&b[8..10]),
        hex(&b[10..16])
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_id_key_roundtrips_losslessly() {
        // 浏览器侧大整数精度：9007199254740993 > 2^53，只有 key 字符串形态无损
        let big = PendingRequestId::from_key("n:9007199254740993").unwrap();
        assert_eq!(big.to_key(), "n:9007199254740993");
        assert_eq!(
            serde_json::to_value(&big).unwrap(),
            serde_json::json!(9007199254740993u64)
        );
        assert_ne!(
            PendingRequestId::from_key("n:12").unwrap(),
            PendingRequestId::from_key("s:12").unwrap()
        );
        // 整数与字符串互逆
        let s = PendingRequestId::String("abc/日本:12".into());
        assert_eq!(PendingRequestId::from_key(&s.to_key()).unwrap(), s);
        let n = PendingRequestId::Integer(serde_json::Number::from(12u64));
        assert_eq!(PendingRequestId::from_key(&n.to_key()).unwrap(), n);
    }

    #[test]
    fn pending_id_rejects_float_and_malformed_keys() {
        assert_eq!(
            PendingRequestId::from_key("n:1.5").unwrap_err(),
            ProtocolError::InvalidId("non-canonical integer requestKey: n:1.5".into())
        );
        assert!(matches!(
            PendingRequestId::from_key("12"),
            Err(ProtocolError::InvalidId(_))
        ));
        assert!(matches!(
            PendingRequestId::from_key("n:+5"),
            Err(ProtocolError::InvalidId(_))
        ));
        assert!(matches!(
            PendingRequestId::from_key("n:05"),
            Err(ProtocolError::InvalidId(_))
        ));
        assert!(matches!(
            PendingRequestId::from_key("x:12"),
            Err(ProtocolError::InvalidId(_))
        ));
    }

    #[test]
    fn pending_id_deserialize_rejects_float_wire_value() {
        let v: PendingRequestId = serde_json::from_value(serde_json::json!(12)).unwrap();
        assert_eq!(
            v,
            PendingRequestId::Integer(serde_json::Number::from(12u64))
        );
        let v: PendingRequestId = serde_json::from_value(serde_json::json!("req-9")).unwrap();
        assert_eq!(v, PendingRequestId::String("req-9".into()));
        // f64 形态（1e2 也算 float）拒绝——不透明标识不接受浮点
        assert!(serde_json::from_value::<PendingRequestId>(serde_json::json!(1.5)).is_err());
        assert!(serde_json::from_value::<PendingRequestId>(serde_json::json!(1e2)).is_err());
        assert!(serde_json::from_value::<PendingRequestId>(serde_json::json!(null)).is_err());
    }

    #[test]
    fn uuids_are_distinct_and_is_uuid_compatible() {
        let a = new_uuid();
        let b = new_uuid();
        let c = new_uuid();
        assert_ne!(a, b);
        assert_ne!(b, c);
        assert_ne!(a, c);
        for u in [a, b, c] {
            assert!(
                crate::inject::headless::codex::is_uuid(&u),
                "{u} 不满足 is_uuid"
            );
        }
    }

    #[test]
    fn shared_types_serialize_camel_case_snake_enums() {
        let caps = CapabilitySet {
            send: true,
            state: true,
            command: false,
            permissions: false,
            blocking_input: false,
            interrupt: false,
        };
        let v = serde_json::to_value(caps).unwrap();
        assert!(v.get("send").is_some());
        assert!(v.get("blockingInput").is_some());
        assert_eq!(
            serde_json::to_value(Delivery::UnknownDelivery).unwrap(),
            serde_json::json!("unknown_delivery")
        );
        assert_eq!(
            serde_json::to_value(ControlAvailability::CompatOnly).unwrap(),
            serde_json::json!("compat_only")
        );
        // #172 解耦：只读档的线上词固定为 read_only（前端 TS 联合类型同源）
        assert_eq!(
            serde_json::to_value(ControlAvailability::ReadOnly).unwrap(),
            serde_json::json!("read_only")
        );
        let view = CodexQueueView {
            actions: vec![CodexActionView {
                action_id: "a1".into(),
                state: ActionState::Queued,
                position: Some(1),
                receipt: None,
                stage: DeliveryStage::Queued,
                text_preview: None,
                route: Some(ControlRoute::DesktopIpc),
            }],
            blocked_reason_code: None,
            barrier_action_ids: Vec::new(),
            can_interrupt: false,
            queue_paused: false,
            queue_pause_reason: None,
            queue_pause_token: None,
            stop_pause_auto_resumes: false,
        };
        let v = serde_json::to_value(&view).unwrap();
        assert!(v["actions"][0]["actionId"].is_string());
        assert_eq!(v["actions"][0]["route"], serde_json::json!("desktop_ipc"));
        assert_eq!(
            serde_json::to_value(ControlRoute::DesktopNativeQueue).unwrap(),
            serde_json::json!("desktop_native_queue")
        );
        // 旧 JSON 缺 route 时反序列化仍兼容为 None。
        let legacy: CodexActionView = serde_json::from_value(serde_json::json!({
            "actionId": "a0",
            "state": "queued",
            "position": 1,
            "receipt": null,
        }))
        .unwrap();
        assert_eq!(legacy.route, None);
        assert!(v["blockedReasonCode"].is_null());
        // 复审 P2-2：能力位恒序列化（camelCase），消费方据此隐藏打断按钮
        assert_eq!(v["canInterrupt"], serde_json::json!(false));
    }

    /// T03：`activeTurnId` 序列化形状锁——None 时整个字段省略（旧载荷兼容面）；
    /// Some 时 camelCase 随投影下发；旧载荷（缺字段）反序列化 → None（不崩）。
    #[test]
    fn active_turn_id_omitted_when_none_and_camel_case_when_some() {
        let base = || ThreadProjection {
            thread_id: "th-1".into(),
            revision: Some(1),
            stale: false,
            availability: ControlAvailability::Controllable,
            capabilities: CapabilitySet {
                send: true,
                state: true,
                command: false,
                permissions: false,
                blocking_input: false,
                interrupt: false,
            },
            runtime_status: "active".into(),
            content_state: ContentState::Ready,
            messages: Vec::new(),
            truncated: false,
            history_token: String::new(),
            pending: Vec::new(),
            async_questions: Vec::new(),
            effective_operations:
                crate::services::codex_desktop_ipc::capability::EffectiveOperations::unknown(),
            probe_status: ProbeStatus::idle(),
            queue_paused: false,
            owner_epoch: 0,
            owner_generation: 0,
            local_seq: 0,
            projection_version: None,
            active_turn_id: None,
            // 批次3（合同 §8）：展示 overlay 账/戳由 display 模块装配；诚实缺省 None。
            question_display_groups: None,
            question_skip_history: None,
            display_stamp: None,
        };
        // None：字段整个省略。
        let raw = serde_json::to_value(base()).unwrap();
        assert!(raw.get("activeTurnId").is_none());
        // Some：camelCase 键名。
        let mut with_turn = base();
        with_turn.active_turn_id = Some("turn-9".into());
        let v = serde_json::to_value(&with_turn).unwrap();
        assert_eq!(v["activeTurnId"], serde_json::json!("turn-9"));
        // 旧载荷（缺字段）→ None（不崩、不猜）。
        let legacy: ThreadProjection = serde_json::from_value(raw).unwrap();
        assert!(legacy.active_turn_id.is_none());
    }

    /// T02：`projectionVersion` 序列化形状锁——未盖章（None）整个字段省略
    /// （旧客户端兼容面）；盖章后 camelCase 子字段与既有 skip 字段同源；
    /// 旧载荷（缺字段）反序列化 → None。
    #[test]
    fn projection_version_serializes_camel_case_and_absent_when_none() {
        let mut p = ThreadProjection {
            thread_id: "th-1".into(),
            revision: Some(50),
            stale: false,
            availability: ControlAvailability::Controllable,
            capabilities: CapabilitySet {
                send: true,
                state: true,
                command: true,
                permissions: false,
                blocking_input: true,
                interrupt: false,
            },
            runtime_status: "idle".into(),
            content_state: ContentState::Ready,
            messages: Vec::new(),
            truncated: false,
            history_token: String::new(),
            pending: Vec::new(),
            async_questions: Vec::new(),
            effective_operations:
                crate::services::codex_desktop_ipc::capability::EffectiveOperations::unknown(),
            probe_status: ProbeStatus::idle(),
            queue_paused: false,
            owner_epoch: 2,
            owner_generation: 3,
            local_seq: 7,
            projection_version: None,
            active_turn_id: None,
            // 批次3（合同 §8）：展示 overlay 账/戳由 display 模块装配；诚实缺省 None。
            question_display_groups: None,
            question_skip_history: None,
            display_stamp: None,
        };
        // 未盖章：字段整个省略（不给前端可误信的半截版本束）
        let raw = serde_json::to_value(&p).unwrap();
        assert!(
            raw.get("projectionVersion").is_none(),
            "未盖章投影不得输出 projectionVersion"
        );
        // 发射点盖章：camelCase 子字段逐一与既有 skip 字段同源
        p.projection_version = Some(p.projection_version_of("boot-1"));
        let v = serde_json::to_value(&p).unwrap();
        let ver = v
            .get("projectionVersion")
            .expect("盖章后 projectionVersion 必须随投影下发");
        assert_eq!(ver["instanceId"], serde_json::json!("boot-1"));
        assert_eq!(ver["ownerEpoch"], serde_json::json!(2));
        assert_eq!(ver["ownerGeneration"], serde_json::json!(3));
        assert_eq!(ver["revision"], serde_json::json!(50));
        assert_eq!(ver["localSeq"], serde_json::json!(7));
        // 新载荷反序列化 round-trip；旧载荷（缺字段）→ None（不崩、按旧语义）
        let round: ThreadProjection = serde_json::from_value(v).unwrap();
        assert_eq!(
            round.projection_version,
            Some(ProjectionVersion {
                instance_id: "boot-1".into(),
                owner_epoch: 2,
                owner_generation: 3,
                revision: Some(50),
                local_seq: 7,
            })
        );
        let legacy: ThreadProjection = serde_json::from_value(raw).unwrap();
        assert!(legacy.projection_version.is_none());
        // skip 字段（owner_epoch 等）反序列化即缺省 0——这正是版本束必须随线上
        // 载荷下发排序信息的原因（服务端内存值不经 serde 往返）。
        assert_eq!(legacy.owner_epoch, 0);
        assert_eq!(legacy.local_seq, 0);
    }
}
