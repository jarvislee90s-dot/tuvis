//! 单连接 actor：initialize 握手、RPC 关联、有界 outbound、未知投递边界。
//!
//! 投递语义（spec S5 / 计划 Review Focus 1）：
//! * `NotSent` = **保守判定零投递**：writer 开始尝试写帧之前即失败（排队满、排队中
//!   失活、epoch 不符、连接失败后仍未尝试的队列项）。重试安全。
//! * `UnknownDelivery` = writer 一旦开始尝试写帧，部分写/取消/超时/EOF 一律未知。
//!   **禁止**自动重试、禁止自动 fallback。
//! * `Accepted` 仅当 response 明确 success；明确 error → `Rejected`。
//! * `client-discovery-request` 必须立即回 `canHandle:false`（预留旁路容量，不占
//!   outbound 队列；等待慢 RPC 不得堵住该回包）。
//!
//! epoch 由 supervisor 每次重连递增（actor 不重置为 0）；writer 写帧前复核
//! lease epoch 与 validity 活性信号，防止排队期间 owner 换代后仍写出。
//!
//! 完成权单一权威：RPC 的 oneshot 只存在 pending 表一处；writer/reader 都以
//! envelope_id 从表里取出并完成——先到先得，后到方查无此条。

use super::types::{Delivery, OwnerLease, ProtocolError};
use crate::services::codex_desktop_ipc::late::LateSlotRegistry;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::io::AsyncReadExt;
use tokio::sync::{broadcast, mpsc, oneshot, watch, Mutex};
use tokio::time::Duration;

/// initialize 握手超时（缺省；经 [`ConnTuning`] 可注入收窄——受控时间测试）。
pub const INIT_TIMEOUT: Duration = Duration::from_secs(3);
/// RPC 等待超时（discovery/read/write-ack；覆盖 Desktop 的 discovery 等待窗口）。
/// S3：实际等待取 `min(缺省 RPC 超时, 请求携带的预算截止)`——RPC 纳入统一预算，
/// 子步骤只用剩余预算（设计 §5.1）。
pub const RPC_TIMEOUT: Duration = Duration::from_secs(15);
/// 首字节已写后，余帧不得无限占住连接；超时关闭连接并保留未知投递。
const FRAME_FINISH_TIMEOUT: Duration = Duration::from_secs(5);
/// outbound 有界队列总字节预算。
pub const OUTBOUND_BYTES: usize = 1024 * 1024;
/// 每连接在飞 RPC 上限。
pub const PENDING_RPC: usize = 64;

/// S3 连接级可注入参数（生产 = [`ConnTuning::default`]；测试收窄到受控量级——
/// 仓库既有注参模式（`set_reconcile_period_ms` 等）同款，禁止真实长 sleep 镜像）。
#[derive(Debug, Clone, Copy)]
pub struct ConnTuning {
    pub rpc_timeout: Duration,
    pub init_timeout: Duration,
    /// 迟到槽位 TTL（惰性清理；语义见 `late::LateSlotRegistry`）。
    pub late_slot_ttl: Duration,
    /// 迟到槽位容量（mutation 写前预留；不足写前拒绝）。
    pub late_slot_capacity: usize,
}

impl Default for ConnTuning {
    fn default() -> Self {
        Self {
            rpc_timeout: RPC_TIMEOUT,
            init_timeout: INIT_TIMEOUT,
            late_slot_ttl: crate::services::codex_desktop_ipc::late::DEFAULT_LATE_TTL,
            late_slot_capacity: crate::services::codex_desktop_ipc::late::DEFAULT_LATE_CAPACITY,
        }
    }
}

/// Tuvis 的 clientType（Desktop 原样接受；不做认证依据，spec S2）。
pub const CLIENT_TYPE: &str = "tuvis";

/// S3：RPC 等待超时的机器原因码（连接仍存活——迟到回执仍可能到达，收尾任务
/// 据此决定是否轮询迟到槽位）。
pub const RPC_TIMEOUT_REASON: &str = "timeout";
/// S3：调用方提前放弃（oneshot receiver 被丢）的机器原因码（同上——帧已交给
/// writer，连接仍可能送达迟到回执）。
pub const CALLER_DROPPED_REASON: &str = "caller_dropped";

/// 连接事件（owner/mirror/SSE 上层消费）。
#[derive(Debug, Clone)]
pub enum ConnectionEvent {
    Initialized {
        client_id: String,
        epoch: u64,
    },
    Broadcast {
        epoch: u64,
        frame: Value,
        arrival: super::observation::CaptureClock,
    },
    Disconnected {
        epoch: u64,
    },
}

/// RPC 请求描述。`target` 携带当前 owner lease（服务端解析，spec S3）；
/// `mutating` 标记状态改变操作（未知结果绝不自动重试的那一类）；
/// `validity` 是 owner 活性信号——失效即零投递。
#[derive(Clone)]
pub struct RpcRequest {
    pub method: String,
    pub params: Value,
    /// 按方法版本门（profile 查表；`initialize` 由 router 拦截，None = 不带 version）
    pub version: Option<u32>,
    pub target: Option<OwnerLease>,
    pub mutating: bool,
    pub validity: Option<watch::Receiver<bool>>,
    /// #172：**信封级** `sourceClientId`（我方 clientId）。Desktop 自己的 `sendRequest`
    /// 把它放在信封上（与 `build_broadcast_frame` 的 `sourceClientId` 同位置），
    /// **不在 params 里**——探测的 owner discovery 按上游形态发，减少未知。
    pub source_client_id: Option<String>,
    /// #172：**信封级** `timeoutMs`（上游 `sendRequest` 同样带在信封上）。
    pub timeout_ms: Option<u64>,
    /// S3：绑定动作 id（mutation 专用）——RPC 超时后迟到回执经迟到槽位归还原动作；
    /// `None` = 不预留槽位（读 RPC/无账本动作）。
    pub action_id: Option<String>,
    /// 终审 R2：本次写出是否**依赖兼容授权**（compat 尝试 ∨ 档位 send 来自兼容档）
    /// ——writer 写前与派发权撤销一起原子复核（活门收回 → 零投递）。
    pub compat_licensed: bool,
    /// 终审 F10：**派发前**已存在的 Turn id 集合（mutation 携带；随槽位冻结——
    /// 迟到回执的 stale-turn 判定比对这份快照，而非消费时的当前镜像）。
    pub pre_dispatch_turns: std::collections::HashSet<String>,
    /// S3：统一预算的绝对等待上界（`budget::Deadline` 换算的实际等待上界）；
    /// `None` = 只受缺省 RPC 超时约束。
    pub deadline: Option<tokio::time::Instant>,
    /// H02：**无账本动作**（interrupt）的写边界资格复核——writer 在 write_all 前
    /// 调用；`Some(reason)` → 零首次写出并按明确零投递收尾。账本动作走 claim，
    /// 不使用本钩子。
    pub interaction_recheck: Option<std::sync::Arc<dyn Fn() -> Option<String> + Send + Sync>>,
    /// G04：账本动作的写边界异步复核（完整组投影）；写前调用。
    pub async_write_recheck: Option<crate::services::codex_desktop_ipc::types::AsyncWriteRecheck>,
    /// P1（2026-10-30）：本次写出的已组装文本（仅 start-turn 携带）——随迟到槽位
    /// 冻结，迟到回执的身份校验在 clientId 缺席时可作正文 hash 弱证据比对。
    pub wire_text: Option<String>,
}

/// RPC 结果。`envelope_id` 恒为本次生成的 envelope UUID。
#[derive(Debug, Clone, PartialEq)]
pub struct RpcOutcome {
    pub delivery: Delivery,
    pub envelope_id: String,
    pub result: Option<Value>,
    /// response 顶层 handledByClientId（owner discovery 的 owner 身份来源）
    pub handled_by: Option<String>,
    pub reason_code: Option<String>,
}

impl RpcOutcome {
    fn not_sent(envelope_id: String, reason: &str) -> Self {
        Self {
            delivery: Delivery::NotSent,
            envelope_id,
            result: None,
            handled_by: None,
            reason_code: Some(reason.to_string()),
        }
    }
    pub(crate) fn unknown(envelope_id: String, reason: &str) -> Self {
        Self {
            delivery: Delivery::UnknownDelivery,
            envelope_id,
            result: None,
            handled_by: None,
            reason_code: Some(reason.to_string()),
        }
    }
}

struct PendingRpc {
    method: String,
    tx: oneshot::Sender<RpcOutcome>,
}

/// 经 writer 的帧指令（discovery 回包：reply=None 语义由空 envelope 表达）。
struct FrameCmd {
    envelope_id: String,
    frame: Vec<u8>,
    validity: Option<watch::Receiver<bool>>,
    /// 终审 R2：受控派发权（mutation 专用）——writer 实际写前原子复核。
    action_id: Option<String>,
    /// 终审 R2：本次写出是否依赖兼容授权（活门收回时零投递）。
    compat_licensed: bool,
    /// H02：无账本动作的写边界资格复核。
    interaction_recheck: Option<std::sync::Arc<dyn Fn() -> Option<String> + Send + Sync>>,
    /// G04：账本动作的完整组写边界异步复核。
    async_write_recheck: Option<crate::services::codex_desktop_ipc::types::AsyncWriteRecheck>,
    /// N03：**首次写出硬截止**——writer 授予写权与 write_all 前都要检查；到点即
    /// 强零投递（不再保留“未发帧的永久首写资格”）。
    first_write_deadline: Option<tokio::time::Instant>,
    /// 首字节后按后台预算收尾，显式插队的前台截止只限制首写资格。
    frame_deadline: Option<tokio::time::Instant>,
    /// Task7：调度准入伴随（crate 内 request_with_admission 注入；`None` = 无
    /// 优先伴随，writer 预 claim 准入点直通）。经私有载体（FrameWriteContext）
    /// 而非 public `RpcRequest` 字段传递。
    admission: Option<std::sync::Arc<crate::services::codex_desktop_ipc::types::AttemptAdmission>>,
    auto_relay_first_poll: Option<crate::services::codex_desktop_ipc::adapter::AutoRelayFirstPoll>,
    #[cfg(all(windows, feature = "codex-ordinary-native"))]
    stop_first_poll: Option<super::adapter::StopFirstPoll>,
    /// 自动接力独立首写证据：writer 的首次 poll 结果直接落在这张边界上，
    /// 与 RPC waiter 的存活无关。
    relay_write_boundary:
        Option<std::sync::Arc<crate::services::codex_desktop_ipc::types::RelayWriteBoundary>>,
    /// I2：writer 是否已就本帧给出**明确零写裁决**（`seal_not_sent`）。置位后
    /// `Drop` 不得再用保守的 `mark_possibly_written` 抹掉零写证据；未置位时
    /// （writer 中途取消/异常等）仍按保守语义视为可能已写出。
    write_sealed: bool,
}

// 帧退出时始终通知路由；缺少明确零写裁决时只能保守视为可能写出。
// I2：writer 在首字节之前早退的分支会先封存 `NotSent` 并置 `write_sealed`，
// 此时 Drop 不得把零写证据升级成「可能已写」。
impl Drop for FrameCmd {
    fn drop(&mut self) {
        if self.write_sealed {
            return;
        }
        if let Some(boundary) = self.relay_write_boundary.as_ref() {
            boundary.mark_possibly_written();
        }
    }
}

impl std::fmt::Debug for RpcRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RpcRequest")
            .field("method", &self.method)
            .field("version", &self.version)
            .field("action_id", &self.action_id)
            .field("mutating", &self.mutating)
            .finish_non_exhaustive()
    }
}

impl FrameCmd {
    fn shutdown() -> Self {
        Self {
            envelope_id: String::new(),
            frame: Vec::new(),
            validity: None,
            action_id: None,
            compat_licensed: false,
            interaction_recheck: None,
            async_write_recheck: None,
            first_write_deadline: None,
            frame_deadline: None,
            admission: None,
            auto_relay_first_poll: None,
            #[cfg(all(windows, feature = "codex-ordinary-native"))]
            stop_first_poll: None,
            relay_write_boundary: None,
            write_sealed: false,
        }
    }
    fn is_shutdown(&self) -> bool {
        self.frame.is_empty() && self.envelope_id.is_empty()
    }
    /// I2：writer 在**首字节之前**已证明零写时的统一封存——落明零写裁决到
    /// 首写边界，并置位本帧的封存标志，使随后的 `Drop` 不再用保守的
    /// `mark_possibly_written` 抹掉这条证据。
    ///
    /// 仅用于「本帧从未调用过 poll_write」的分支；一旦经过首写尝试点，必须
    /// 走 [`RelayWriteBoundary::mark_possibly_written`] 的保守语义。
    fn seal_not_sent(&mut self, reason: &str) {
        if let Some(boundary) = self.relay_write_boundary.as_ref() {
            boundary.seal_not_sent(reason);
        }
        self.write_sealed = true;
    }
}

/// outbound 字节预算（排入即计，离开 writer 队列即退）。
#[derive(Default)]
struct Budget {
    bytes: AtomicUsize,
}

impl Budget {
    fn try_reserve(&self, n: usize) -> bool {
        let mut cur = self.bytes.load(Ordering::SeqCst);
        loop {
            if cur + n > OUTBOUND_BYTES {
                return false;
            }
            match self
                .bytes
                .compare_exchange(cur, cur + n, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => return true,
                Err(v) => cur = v,
            }
        }
    }
    fn release(&self, n: usize) {
        // 不用 Atomic::fetch_update：新版 Rust 已把它标记为 deprecated，CI 的
        // `-D warnings` 会直接失败。CAS 循环语义相同，且不依赖版本。
        let mut cur = self.bytes.load(Ordering::SeqCst);
        loop {
            let next = cur.saturating_sub(n);
            match self
                .bytes
                .compare_exchange(cur, next, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => return,
                Err(v) => cur = v,
            }
        }
    }
}

/// Task7 测试缝门形态（action_id 精确过滤 + entered/release Notify 对）。
#[cfg(debug_assertions)]
type ClaimGrantedGate = Option<(String, Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>;

struct ConnectionShared {
    epoch: u64,
    profile: super::profile::ProtocolProfile,
    events: broadcast::Sender<ConnectionEvent>,
    pending: Mutex<HashMap<String, PendingRpc>>,
    /// 粘性关闭信号：reader EOF / 强制 shutdown 都置位；writer 在任何等待点
    /// （含首写 Pending）都必须据此收口，不能只依赖 FIFO 队列里的 shutdown 帧。
    close_requested: watch::Sender<bool>,
    close_rx: watch::Receiver<bool>,
    budget: Budget,
    closed: AtomicBool,
    /// initialize 成功后的我方 clientId（状态查询口；广播事件可能被晚订阅者错过）
    client_id: std::sync::Mutex<Option<String>>,
    /// initialize 完成的信号（Some = 我方 clientId）；请求在握手成功前不得写出。
    init: watch::Receiver<Option<String>>,
    /// 缺陷1：init sender 可收尾——握手失败 / writer 收尾时取走并丢弃，让所有
    /// 挂在 `changed()` 上的等待者立即以「断开」唤醒。sender 若被 shared 永久
    /// 持有，握手失败后等待者会永久挂起（closed 置位不唤醒 watch 等待者）。
    init_tx: std::sync::Mutex<Option<watch::Sender<Option<String>>>>,
    /// 2026-10-17 复审 C4：writer 收尾信号——reader 随之退出、io 整体 drop
    ///（split 的两半共享底层 io，只丢 WriteHalf 对端看不到 EOF）。
    teardown_tx: watch::Sender<bool>,
    teardown_rx: watch::Receiver<bool>,
    /// S3：可注入超时/槽位参数。
    tuning: ConnTuning,
    /// S3：迟到结果槽位（适配器级共享、跨连接存活；连接退出只释放未成熟槽位）。
    late: Arc<LateSlotRegistry>,
    /// 终审 R2：**写右判定缝**（mutation 帧实际写前原子复核派发权）——生产 =
    /// remote 层注入（读 `codex_write_revoke` + 兼容许可活值，与人工继续撤销
    /// 事务同一持久源竞争）；`None` = 放行。锁纪律：std::Mutex 短临界区取 Arc
    /// 后即释锁再调用（闭包内自取 DB 锁）。
    write_right_check: std::sync::Mutex<Option<WriteRightCheck>>,
    /// 与解除屏障提交共享的串行化锁：在 `shared.closed.store(true)` 之前获取。
    close_sync: std::sync::Mutex<Option<Arc<tokio::sync::Mutex<()>>>>,
    /// 复审 R-T1：**取得首次写出权**的 claim 闭包（生产 = remote 层注入的两态
    /// CAS：`UPDATE … WHERE revoked IS NULL`，与人工继续撤销事务竞争同一持久行）。
    /// 在最终判定 Allow 之后、真正 write_all 之前执行——这是「首次写出权」的
    /// 线性化点。锁纪律与 write_right_check 相同（std::Mutex 短临界区取 Arc 后
    /// 即释锁再调用，闭包内自取 DB 锁）。
    write_right_claim: std::sync::Mutex<Option<crate::services::codex_control::WriteRightClaim>>,
    /// 终审 R2 测试缝：writer 停在**最终判定之后、claim 之前**（红/绿测试共用
    /// 的定序点——「最终 checker 已读 Allow、写出权尚未取得、帧未写」的窗口；
    /// 复审 R-T1 把缝从最终判定之前搬到此处）。
    write_right_gate: std::sync::Mutex<Option<Arc<tokio::sync::Notify>>>,
    /// 终审 R2 测试缝探针：writer 已到达写右判定点。
    write_right_reached: AtomicBool,
    /// J01 测试缝：异步组复核之后、最终写权 claim 之前。
    final_claim_gate: std::sync::Mutex<Option<Arc<tokio::sync::Notify>>>,
    final_claim_reached: AtomicBool,
    /// Task7 测试缝（仅 debug 构建）：真实 Claimed **之后**的停点门（元组 =
    /// action_id 精确过滤 / entered / release；默认 None = NoOp）。writer 在
    /// claim 实际返回 Claimed 并 mark_claimed（生产保留）后 clone 匹配项并释放
    /// 字段短锁，再 notify/await——不持任何 registry/DB 锁，不改变 claim 资格
    /// 与派发语义。
    #[cfg(debug_assertions)]
    claim_granted_gate: std::sync::Mutex<ClaimGrantedGate>,
}

/// 终审 R2：写右判定闭包形状（action_id + 是否依赖兼容授权）——直接复用
/// codex_control 的判定枚举（连接层已引用其常量；语义单源）。
pub type WriteRightCheck =
    Arc<dyn Fn(&str, bool) -> crate::services::codex_control::WriteGuardVerdict + Send + Sync>;

/// 从 pending 表取出并完成一个 RPC（先到先得）。
async fn complete_pending(shared: &ConnectionShared, envelope_id: &str, outcome: RpcOutcome) {
    let p = shared.pending.lock().await.remove(envelope_id);
    if let Some(p) = p {
        let _ = p.tx.send(outcome);
    }
}

/// 缺陷1：让 init 等待不可恢复地失败——取走并丢弃 sender，唤醒所有仍挂在
/// `changed()` 上的等待者（其 `changed()` 以 Err 返回 → 按断开零投递）。
/// 幂等：握手已成功发值后再调用无害（等待者早已离开等待循环）。
fn fail_init_waiters(shared: &ConnectionShared) {
    // 已知取舍（PR #165 复审 Nit）：mutex 中毒（持有方曾在锁内 panic）时静默跳过
    // 不唤醒——本函数只在断开/收尾路径上调用，中毒属极端场景；漏掉的等待者由
    // 请求侧 `RPC_TIMEOUT` deadline 兜底苏醒（按 initialize_pending 零投递），
    // 不值得为此引入 panic 传播或写恢复逻辑。
    if let Ok(mut slot) = shared.init_tx.lock() {
        *slot = None;
    }
}

/// 连接句柄：克隆即共享。
#[derive(Clone)]
pub struct ConnectionHandle {
    shared: Arc<ConnectionShared>,
    main_tx: mpsc::Sender<FrameCmd>,
    disc_tx: mpsc::Sender<FrameCmd>,
}

impl ConnectionHandle {
    /// 连接 epoch。
    pub fn epoch(&self) -> u64 {
        self.shared.epoch
    }

    pub fn is_closed(&self) -> bool {
        self.shared.closed.load(Ordering::SeqCst)
    }

    /// 握手成功后的我方 clientId（与 Initialized 事件同源；错过广播也能查询）。
    pub fn initialized_client(&self) -> Option<String> {
        self.shared.client_id.lock().ok()?.clone()
    }

    /// 订阅连接事件。
    pub fn subscribe(&self) -> broadcast::Receiver<ConnectionEvent> {
        self.shared.events.subscribe()
    }

    /// 查方法版本（按本连接 profile；未登记方法拒绝）。
    pub fn version_of(&self, method: &str) -> Result<u32, ProtocolError> {
        self.shared.profile.version(method, None)
    }

    /// 发送 broadcast（following 声明等；fire-and-forget：连接死亡返回
    /// Disconnected，由恢复循环重新声明）。
    pub fn broadcast(
        &self,
        method: &str,
        version: u32,
        params: Value,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<(), ProtocolError>> + Send + '_>> {
        let this = self.clone();
        let method = method.to_string();
        Box::pin(async move {
            if this.shared.closed.load(Ordering::SeqCst) {
                return Err(ProtocolError::Disconnected("connection closed".into()));
            }
            let source = this.shared.client_id.lock().ok().and_then(|s| s.clone());
            let frame = build_broadcast_frame(&method, &params, version, source.as_deref())?;
            if !this.shared.budget.try_reserve(frame.len()) {
                return Err(ProtocolError::Capacity("outbound budget full".into()));
            }
            let frame_len = frame.len();
            let cmd = FrameCmd {
                envelope_id: String::new(),
                frame,
                validity: None,
                action_id: None,
                compat_licensed: false,
                interaction_recheck: None,
                async_write_recheck: None,
                first_write_deadline: None,
                frame_deadline: None,
                admission: None,
                auto_relay_first_poll: None,
                #[cfg(all(windows, feature = "codex-ordinary-native"))]
                stop_first_poll: None,
                relay_write_boundary: None,
                write_sealed: false,
            };
            match this.main_tx.try_send(cmd) {
                Ok(()) => Ok(()),
                Err(_) => {
                    // 缺陷3：帧未进入 writer 队列，writer 不会替我们退预算——
                    // 这里退回，否则每次失败泄漏一帧字节，outbound 预算慢性
                    // 耗尽后整条连接瘫痪（不关闭、不触发重连）
                    this.shared.budget.release(frame_len);
                    Err(ProtocolError::Disconnected("connection closed".into()))
                }
            }
        })
    }

    /// 提交一个 RPC。写尝试之前的失败（队列满、epoch 不符、validity 已失活、
    /// 已关闭、握手未成）立即 `NotSent`；写出后的一切非明确回执 `UnknownDelivery`。
    pub fn request(
        &self,
        req: RpcRequest,
    ) -> Pin<Box<dyn std::future::Future<Output = RpcOutcome> + Send + '_>> {
        let this = self.clone();
        Box::pin(async move {
            this.request_inner(
                req,
                None,
                None,
                None,
                None,
                #[cfg(all(windows, feature = "codex-ordinary-native"))]
                None,
            )
            .await
        })
    }

    /// Task7：携带调度准入伴随的 crate 内请求入口（public `RpcRequest` 字段与
    /// `request` 签名不扩——admission 经本私有参数随帧进 writer）。
    pub(crate) fn request_with_admission(
        &self,
        req: RpcRequest,
        admission: Option<
            std::sync::Arc<crate::services::codex_desktop_ipc::types::AttemptAdmission>,
        >,
        auto_relay_first_poll: Option<
            crate::services::codex_desktop_ipc::adapter::AutoRelayFirstPoll,
        >,
        relay_write_boundary: Option<
            std::sync::Arc<crate::services::codex_desktop_ipc::types::RelayWriteBoundary>,
        >,
        first_write_deadline: Option<tokio::time::Instant>,
    ) -> Pin<Box<dyn std::future::Future<Output = RpcOutcome> + Send + '_>> {
        let this = self.clone();
        Box::pin(async move {
            this.request_inner(
                req,
                admission,
                auto_relay_first_poll,
                relay_write_boundary,
                first_write_deadline,
                #[cfg(all(windows, feature = "codex-ordinary-native"))]
                None,
            )
            .await
        })
    }

    /// Private transport for the durable Windows Stop attempt only.
    #[cfg(all(windows, feature = "codex-ordinary-native"))]
    pub(crate) async fn request_windows_stop_claimed(
        &self,
        req: RpcRequest,
        first_poll: super::adapter::StopFirstPoll,
    ) -> RpcOutcome {
        self.request_inner(req, None, None, None, None, Some(first_poll))
            .await
    }

    /// 终审 R2：注入写右判定（生产 = remote 层；`None` = 放行）。连接建立后设置。
    #[doc(hidden)]
    pub fn set_write_right_check(&self, check: Option<WriteRightCheck>) {
        *self
            .shared
            .write_right_check
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = check;
    }

    /// 注入断链置位前必须获取的共享串行化锁（覆盖同代 EOF 尚未标 stale 的窗口）。
    /// 复审 R-T1：注入**取得首次写出权**的 claim（生产 = remote 层；`None` =
    /// 放行）。最终判定之后、write_all 之前执行。
    #[doc(hidden)]
    pub fn set_write_right_claim(
        &self,
        claim: Option<crate::services::codex_control::WriteRightClaim>,
    ) {
        *self
            .shared
            .write_right_claim
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = claim;
    }

    /// 终审 R2 测试缝：注入 writer 定序门（生产恒 None）。
    #[doc(hidden)]
    pub fn set_write_right_gate(&self, gate: Option<Arc<tokio::sync::Notify>>) {
        *self
            .shared
            .write_right_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = gate;
    }

    /// 终审 R2 测试缝探针：writer 是否正停在写右判定前（测试轮询替代固定睡眠）。
    #[doc(hidden)]
    pub fn write_right_gate_reached(&self) -> bool {
        self.shared.write_right_reached.load(Ordering::SeqCst)
    }

    #[doc(hidden)]
    pub fn set_final_claim_gate(&self, gate: Option<Arc<tokio::sync::Notify>>) {
        *self
            .shared
            .final_claim_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = gate;
    }

    #[doc(hidden)]
    pub fn final_claim_gate_reached(&self) -> bool {
        self.shared.final_claim_reached.load(Ordering::SeqCst)
    }

    /// Task7 测试缝（仅 debug 构建）：真实 Claimed 后置停点注入/清除（按
    /// FrameCmd.action_id 精确匹配）。
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub(crate) fn set_claim_granted_gate(&self, gate: ClaimGrantedGate) {
        *self
            .shared
            .claim_granted_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = gate;
    }

    async fn request_inner(
        &self,
        req: RpcRequest,
        admission: Option<
            std::sync::Arc<crate::services::codex_desktop_ipc::types::AttemptAdmission>,
        >,
        auto_relay_first_poll: Option<
            crate::services::codex_desktop_ipc::adapter::AutoRelayFirstPoll,
        >,
        relay_write_boundary: Option<
            std::sync::Arc<crate::services::codex_desktop_ipc::types::RelayWriteBoundary>,
        >,
        first_write_deadline: Option<tokio::time::Instant>,
        #[cfg(all(windows, feature = "codex-ordinary-native"))] stop_first_poll: Option<
            super::adapter::StopFirstPoll,
        >,
    ) -> RpcOutcome {
        let envelope_id = super::types::new_uuid();
        // C03：构帧前零写守卫——本帧尚未进入 writer 队列前，请求 future 被外层
        // wrap 丢弃/取消也必须在首写边界留下「零字节可证」的裁决；一旦帧入队
        // （下方 try_send 成功）立即交棒给 FrameCmd/writer。
        let mut pre_frame_guard = super::types::PreFrameZeroWriteGuard::new(
            relay_write_boundary.clone(),
            super::types::PRE_FRAME_ZERO_WRITE_REASON,
        );
        // 等握手成功（initialized）或连接死亡；握手超时由 handshake 任务执行
        let mut init = self.shared.init.clone();
        let deadline = tokio::time::Instant::now() + self.shared.tuning.init_timeout;
        loop {
            if init.borrow_and_update().is_some() {
                break;
            }
            if self.shared.closed.load(Ordering::SeqCst) {
                seal_pre_frame(relay_write_boundary.as_ref(), "disconnected");
                return RpcOutcome::not_sent(envelope_id, "disconnected");
            }
            // 缺陷1：changed() 用 deadline 包裹——握手失败路径从不向 init 发值
            //（closed 置位也不唤醒 watch 等待者），裸 changed() 会永久挂起并
            // 自持 handle 形成泄漏；超时按握手挂起保守零投递。
            match tokio::time::timeout_at(deadline, init.changed()).await {
                Err(_elapsed) => {
                    seal_pre_frame(relay_write_boundary.as_ref(), "initialize_pending");
                    return RpcOutcome::not_sent(envelope_id, "initialize_pending");
                }
                // init sender 已被收尾取走：连接已死
                Ok(Err(_)) => {
                    seal_pre_frame(relay_write_boundary.as_ref(), "disconnected");
                    return RpcOutcome::not_sent(envelope_id, "disconnected");
                }
                Ok(Ok(())) => {}
            }
        }
        // 排队前复核：owner 换代 / 失活 / 已关闭 → 零投递
        if let Some(lease) = &req.target {
            if lease.epoch != self.shared.epoch {
                seal_pre_frame(relay_write_boundary.as_ref(), "stale_epoch");
                return RpcOutcome::not_sent(envelope_id, "stale_epoch");
            }
        }
        if let Some(mut v) = req.validity.clone() {
            if !*v.borrow_and_update() {
                seal_pre_frame(relay_write_boundary.as_ref(), "owner_invalid");
                return RpcOutcome::not_sent(envelope_id, "owner_invalid");
            }
        }
        if self.shared.closed.load(Ordering::SeqCst) {
            seal_pre_frame(relay_write_boundary.as_ref(), "disconnected");
            return RpcOutcome::not_sent(envelope_id, "disconnected");
        }
        // 在飞上限
        {
            let pending = self.shared.pending.lock().await;
            if pending.len() >= PENDING_RPC {
                seal_pre_frame(relay_write_boundary.as_ref(), "pending_capacity");
                return RpcOutcome::not_sent(envelope_id, "pending_capacity");
            }
        }
        let frame = match build_request_frame(
            &envelope_id,
            &req.method,
            &req.params,
            req.version,
            req.target.as_ref(),
            req.source_client_id.as_deref(),
            req.timeout_ms,
        ) {
            Ok(f) => f,
            Err(e) => {
                seal_pre_frame(relay_write_boundary.as_ref(), e.code());
                return RpcOutcome::not_sent(envelope_id, e.code());
            }
        };
        // 字节预算（预留后失败路径必须退回）
        if !self.shared.budget.try_reserve(frame.len()) {
            seal_pre_frame(relay_write_boundary.as_ref(), "outbound_capacity");
            return RpcOutcome::not_sent(envelope_id, "outbound_capacity");
        }
        // S3 迟到槽位写前预留（mutation 专用，设计 §5.3「超出容量应在投递前明确
        // 拒绝，不能投递后因没有核对槽位而失去跟踪」）：预留失败 = 写前明确零投递。
        // 锁纪律：注册表内部短临界区、无嵌套等待（见 late.rs 模块注释），此处的
        // 释放路径必须与预留成对。**字节预算同样必须退回**（本帧未进入 writer
        // 队列，writer 不会替我们退）——Gate B Critical #2：原实现漏退，容量占满
        // 期间每次被拒的 mutation 永久泄漏一帧字节（回归
        // `late_slot_capacity_refuses_mutation_before_write` 的预算断言盖住）。
        let slot_reserved = if req.mutating {
            if req.action_id.is_some() {
                let target_client = req.target.as_ref().map(|l| l.client_id.clone());
                if !self.shared.late.try_reserve(
                    &envelope_id,
                    self.shared.epoch,
                    target_client.as_deref(),
                    &req.method,
                    req.action_id.as_deref(),
                    req.pre_dispatch_turns.clone(),
                    req.wire_text.clone(),
                ) {
                    self.shared.budget.release(frame.len());
                    seal_pre_frame(relay_write_boundary.as_ref(), "late_slot_capacity");
                    return RpcOutcome::not_sent(envelope_id, "late_slot_capacity");
                }
                true
            } else {
                false
            }
        } else {
            false
        };
        // 登记 waiter 后入队；入队失败退预算
        let (otx, orx) = oneshot::channel();
        {
            let mut pending = self.shared.pending.lock().await;
            if pending.len() >= PENDING_RPC {
                self.shared.budget.release(frame.len());
                if slot_reserved {
                    self.shared.late.release(&envelope_id);
                }
                seal_pre_frame(relay_write_boundary.as_ref(), "pending_capacity");
                return RpcOutcome::not_sent(envelope_id, "pending_capacity");
            }
            pending.insert(
                envelope_id.clone(),
                PendingRpc {
                    method: req.method.clone(),
                    tx: otx,
                },
            );
        }
        let frame_len = frame.len();
        let cmd = FrameCmd {
            envelope_id: envelope_id.clone(),
            frame,
            validity: req.validity,
            action_id: req.action_id.clone(),
            compat_licensed: req.compat_licensed,
            interaction_recheck: req.interaction_recheck.clone(),
            async_write_recheck: req.async_write_recheck.clone(),
            first_write_deadline: first_write_deadline.or(req.deadline),
            frame_deadline: req.deadline,
            admission,
            auto_relay_first_poll,
            relay_write_boundary,
            #[cfg(all(windows, feature = "codex-ordinary-native"))]
            stop_first_poll,
            write_sealed: false,
        };
        if let Err(e) = self.main_tx.try_send(cmd) {
            // I2：帧未进入 writer 队列，零写可证——在丢弃被拒帧之前先封存
            // NotSent（否则其 Drop 会把边界保守升级成 PossibleWritten）。
            let reason = match &e {
                mpsc::error::TrySendError::Full(_) => "outbound_capacity",
                mpsc::error::TrySendError::Closed(_) => "disconnected",
            };
            let mut rejected = match e {
                mpsc::error::TrySendError::Full(c) | mpsc::error::TrySendError::Closed(c) => c,
            };
            rejected.seal_not_sent(reason);
            self.shared.pending.lock().await.remove(&envelope_id);
            // 帧未进入 writer 队列，writer 不会替我们退预算——这里退回
            self.shared.budget.release(frame_len);
            if slot_reserved {
                self.shared.late.release(&envelope_id);
            }
            return RpcOutcome::not_sent(envelope_id, reason);
        }
        // C03：帧已进入 writer 队列——构帧前守卫在此交棒（此后写否由 writer 的
        // 首写裁决 / FrameCmd Drop 负责，守卫不得再声称零写）。
        pre_frame_guard.disarm();
        // S3：等待上界 = min(缺省 RPC 超时, 预算截止)——RPC 纳入统一预算（子步骤
        // 只用剩余预算）。超时/等待者放弃**不删除迟到关联**（旧路径 = 超时即删
        // pending、迟到响应被静默丢弃——已按纪律以槽位正反例替换，见 late.rs 注释）：
        // mutation 槽位继续持有，迟到回执经 handle_response 捕获、由消费方归原动作。
        let wait_until = req
            .deadline
            .map(|d| d.min(tokio::time::Instant::now() + self.shared.tuning.rpc_timeout))
            .unwrap_or_else(|| tokio::time::Instant::now() + self.shared.tuning.rpc_timeout);
        match tokio::time::timeout_at(wait_until, orx).await {
            Ok(Ok(outcome)) => {
                // 明确回执在手：预留槽位使命完成（只清未成熟槽位；已捕获证据不受影响）
                self.shared.late.release(&envelope_id);
                outcome
            }
            // 调用方提前放弃：帧已交给 writer（「断开 POST 不取消已派发写动作」），
            // 回执无人接收；mutation 槽位保留——迟到回执仍可归原动作（等待者丢失
            // 安全收尾：槽位有界、到期清理）
            Ok(Err(_receiver_dropped)) => {
                self.shared.pending.lock().await.remove(&envelope_id);
                RpcOutcome::unknown(envelope_id, CALLER_DROPPED_REASON)
            }
            Err(_elapsed) => {
                self.shared.pending.lock().await.remove(&envelope_id);
                // 超时读/写均未知（不区分是否已写出）
                RpcOutcome::unknown(envelope_id, RPC_TIMEOUT_REASON)
            }
        }
    }

    /// 在普通队列尾部关闭，确保此前的 following:false 先被 writer 处理。
    /// 超时或断链时回退既有的优先关闭；调用方须先撤销写权限。
    pub async fn shutdown_after_queued(&self) {
        let mut teardown = self.shared.teardown_rx.clone();
        let graceful = async {
            if self.shared.closed.load(Ordering::SeqCst) {
                return;
            }
            if self.main_tx.send(FrameCmd::shutdown()).await.is_err() {
                return;
            }
            while !*teardown.borrow_and_update() {
                if teardown.changed().await.is_err() {
                    break;
                }
            }
        };
        if tokio::time::timeout(std::time::Duration::from_secs(2), graceful)
            .await
            .is_err()
        {
            self.shutdown().await;
        }
    }

    /// 请求关闭（writer 收尾：排空未尝试帧 → NotSent，等待中的 → Unknown）。
    pub fn shutdown(&self) -> Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        let main = self.main_tx.clone();
        let disc = self.disc_tx.clone();
        let close = self.shared.close_requested.clone();
        Box::pin(async move {
            // 粘性信号先置位：writer 即使在首写等待点也必须能退出；随后才投递
            // FIFO shutdown（正常排空语义仍由 shutdown_after_queued 负责）。
            let _ = close.send(true);
            let _ = disc.send(FrameCmd::shutdown()).await;
            let _ = main.send(FrameCmd::shutdown()).await;
        })
    }
}

/// C03：构帧前明确零写的显式封存（first-decision-wins；`PreFrameZeroWriteGuard`
/// 的通用原因只在 future 被外层丢弃时兜底，不覆盖这里的精确原因）。
fn seal_pre_frame(
    boundary: Option<&Arc<crate::services::codex_desktop_ipc::types::RelayWriteBoundary>>,
    reason: &str,
) {
    if let Some(boundary) = boundary {
        boundary.seal_not_sent(reason);
    }
}

/// 组装 request envelope（本地 follower：envelope **不发 hostId**——thread-follower-*
/// 按基值版本；discovery/following 的 hostId:"local" 放 params，由调用方组装）。
fn build_request_frame(
    envelope_id: &str,
    method: &str,
    params: &Value,
    version: Option<u32>,
    target: Option<&OwnerLease>,
    source_client_id: Option<&str>,
    timeout_ms: Option<u64>,
) -> Result<Vec<u8>, ProtocolError> {
    let mut envelope = json!({
        "type": "request",
        "requestId": envelope_id,
        "method": method,
        "params": params,
    });
    if let Some(v) = version {
        envelope["version"] = json!(v);
    }
    if let Some(lease) = target {
        envelope["targetClientId"] = json!(lease.client_id);
    }
    // #172：信封级 `sourceClientId` / `timeoutMs`（与 broadcast 的 sourceClientId 同位置；
    // Desktop 自己的 `sendRequest` 就是这么发的——不进 params）
    if let Some(source) = source_client_id {
        envelope["sourceClientId"] = json!(source);
    }
    if let Some(ms) = timeout_ms {
        envelope["timeoutMs"] = json!(ms);
    }
    super::codec::encode_frame(&envelope)
}

/// broadcast envelope（following 声明等；sourceClientId 由 router 侧补写，
/// 我方已知 clientId 时主动带上）。
fn build_broadcast_frame(
    method: &str,
    params: &Value,
    version: u32,
    source: Option<&str>,
) -> Result<Vec<u8>, ProtocolError> {
    let mut envelope = json!({
        "type": "broadcast",
        "method": method,
        "version": version,
        "params": params,
    });
    if let Some(s) = source {
        envelope["sourceClientId"] = json!(s);
    }
    super::codec::encode_frame(&envelope)
}

/// 启动连接 actor：io 被 split 为读/写两半；内部异步完成 initialize 握手。
pub fn spawn(
    io: super::transport::BoxIo,
    profile: super::profile::ProtocolProfile,
    epoch: u64,
) -> ConnectionHandle {
    spawn_with_tuning(io, profile, epoch, ConnTuning::default(), Arc::default())
}

/// S3 注参变体：超时/迟到槽位参数与适配器级槽位注册表由调用方注入
/// （生产 = adapter 持有共享注册表，跨连接换代不丢已捕获证据）。
pub fn spawn_with_tuning(
    io: super::transport::BoxIo,
    profile: super::profile::ProtocolProfile,
    epoch: u64,
    tuning: ConnTuning,
    late: Arc<LateSlotRegistry>,
) -> ConnectionHandle {
    spawn_with_tuning_and_close_sync(io, profile, epoch, tuning, late, None)
}

/// 在 reader/writer 任务启动前即装入 `close_sync`，消除 spawn 后再注入的竞态窗口。
pub fn spawn_with_tuning_and_close_sync(
    io: super::transport::BoxIo,
    profile: super::profile::ProtocolProfile,
    epoch: u64,
    tuning: ConnTuning,
    late: Arc<LateSlotRegistry>,
    close_sync: Option<Arc<tokio::sync::Mutex<()>>>,
) -> ConnectionHandle {
    let (events, _) = broadcast::channel(256);
    let (main_tx, main_rx) = mpsc::channel::<FrameCmd>(64);
    let (disc_tx, disc_rx) = mpsc::channel::<FrameCmd>(8);
    let (init_tx, init_rx) = watch::channel(None::<String>);
    let (teardown_tx, teardown_rx) = watch::channel(false);
    let (close_requested, close_rx) = watch::channel(false);
    let shared = Arc::new(ConnectionShared {
        epoch,
        profile,
        events,
        pending: Mutex::new(HashMap::new()),
        close_requested,
        close_rx,
        budget: Budget::default(),
        closed: AtomicBool::new(false),
        client_id: std::sync::Mutex::new(None),
        init: init_rx,
        init_tx: std::sync::Mutex::new(Some(init_tx)),
        teardown_tx,
        teardown_rx,
        tuning,
        late,
        write_right_check: std::sync::Mutex::new(None),
        close_sync: std::sync::Mutex::new(close_sync),
        write_right_claim: std::sync::Mutex::new(None),
        write_right_gate: std::sync::Mutex::new(None),
        write_right_reached: AtomicBool::new(false),
        final_claim_gate: std::sync::Mutex::new(None),
        final_claim_reached: AtomicBool::new(false),
        #[cfg(debug_assertions)]
        claim_granted_gate: std::sync::Mutex::new(None),
    });
    let handle = ConnectionHandle {
        shared: shared.clone(),
        main_tx: main_tx.clone(),
        disc_tx: disc_tx.clone(),
    };
    let (reader_half, writer_half) = tokio::io::split(io);

    // writer：biased——discovery 回包（预留容量）优先于普通 outbound
    let w_shared = shared.clone();
    tokio::spawn(writer_task(writer_half, w_shared, main_rx, disc_rx));

    // reader：解帧 → response 关联 / broadcast / discovery 回包
    let r_shared = shared.clone();
    let r_disc = disc_tx.clone();
    tokio::spawn(reader_task(reader_half, r_shared, r_disc));

    // initialize 握手（复用 outbound 队首；等待显式回执）
    let h = handle.clone();
    let i_shared = shared.clone();
    tokio::spawn(async move {
        initialize_handshake(h, i_shared).await;
    });

    handle
}

/// 粘性关闭等待：关闭请求一旦置位立即就绪（不会因 watch 版本已消费而错过）。
async fn wait_close(shared: &ConnectionShared) {
    let mut rx = shared.close_rx.clone();
    if *rx.borrow() {
        return;
    }
    while !*rx.borrow_and_update() {
        if rx.changed().await.is_err() {
            return;
        }
    }
}

/// writer：biased select——discovery 旁路优先。普通帧写前依次：validity 复核 →
/// 写右最终判定（只读）→ 测试缝 → **claim 取得首次写出权**（复审 R-T1 原子线性
/// 化点）；
/// 一旦越过 claim 开始尝试写帧即越过保守投递边界（此后一切非明确回执 = Unknown）。
async fn writer_task<W: tokio::io::AsyncWrite + Unpin + Send>(
    mut io: W,
    shared: Arc<ConnectionShared>,
    mut main_rx: mpsc::Receiver<FrameCmd>,
    mut disc_rx: mpsc::Receiver<FrameCmd>,
) {
    loop {
        let cmd = tokio::select! {
            biased;
            _ = wait_close(&shared) => None,
            c = disc_rx.recv() => c,
            c = main_rx.recv() => c,
        };
        let Some(mut cmd) = cmd else { break };
        if cmd.is_shutdown() {
            break;
        }
        // N03：**首次写出硬截止**——排队/等待期间到点即强零投递（不留“未发帧仍
        // 可无限期取得首写资格”的窗口；已写出后的迟到回执仍按既有语义归账）。
        if cmd
            .first_write_deadline
            .is_some_and(|deadline| tokio::time::Instant::now() >= deadline)
        {
            // I2：尚未调用过 poll_write，零写可证——封存 NotSent，Drop 不得
            // 再按保守语义升级成 PossibleWritten。
            cmd.seal_not_sent("front_budget_exhausted");
            shared.budget.release(cmd.frame.len());
            shared.late.release(&cmd.envelope_id);
            complete_pending(
                &shared,
                &cmd.envelope_id,
                RpcOutcome::not_sent(cmd.envelope_id.clone(), "front_budget_exhausted"),
            )
            .await;
            continue;
        }
        // 写前活性复核：排队期间 owner 失活 → 零投递（跨过此检查即越过边界）
        if let Some(mut v) = cmd.validity.clone() {
            if !*v.borrow_and_update() {
                // I2：零写可证——封存 NotSent（Drop 不得升级）。
                cmd.seal_not_sent("owner_invalid");
                shared.budget.release(cmd.frame.len());
                complete_pending(
                    &shared,
                    &cmd.envelope_id,
                    RpcOutcome::not_sent(cmd.envelope_id.clone(), "owner_invalid"),
                )
                .await;
                continue;
            }
        }
        // 终审 R2：**实际首次写出前的原子复核**——与人工继续撤销事务在同一持久
        // 状态源上竞争（guard Allow 之后帧入队/排队期间的撤销与活门收回在此拦下）。
        // 判定读失败由注入方保守映射为撤销。
        if cmd.action_id.is_some() {
            let check = shared
                .write_right_check
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(check) = check {
                let verdict = (check)(cmd.action_id.as_deref().unwrap_or(""), cmd.compat_licensed);
                match verdict {
                    crate::services::codex_control::WriteGuardVerdict::Allow => {}
                    crate::services::codex_control::WriteGuardVerdict::RejectRevoked => {
                        let reason = crate::services::codex_control::MANUAL_RESUME_REVOKED_REASON;
                        // I2：零写可证——统一经 FrameCmd 封存（含 write_sealed）。
                        cmd.seal_not_sent(reason);
                        let result = if cmd.relay_write_boundary.is_some() {
                            RpcOutcome::not_sent(cmd.envelope_id.clone(), reason)
                        } else {
                            RpcOutcome::unknown(cmd.envelope_id.clone(), reason)
                        };
                        shared.budget.release(cmd.frame.len());
                        shared.late.release(&cmd.envelope_id);
                        complete_pending(&shared, &cmd.envelope_id, result).await;
                        continue;
                    }
                    crate::services::codex_control::WriteGuardVerdict::RejectGuardReadFailed => {
                        // Gate E #5：读失败独立定格码（≠ 人工继续语义；行为仍保守拒）
                        // I2：首字节之前拒绝——零写可证，封存 NotSent（回执仍按
                        // 原语义记 unknown，边界证据独立保存）。
                        cmd.seal_not_sent(
                            crate::services::codex_control::WRITE_GUARD_READ_FAILED_REASON,
                        );
                        shared.budget.release(cmd.frame.len());
                        shared.late.release(&cmd.envelope_id);
                        complete_pending(
                            &shared,
                            &cmd.envelope_id,
                            RpcOutcome::unknown(
                                cmd.envelope_id.clone(),
                                crate::services::codex_control::WRITE_GUARD_READ_FAILED_REASON,
                            ),
                        )
                        .await;
                        continue;
                    }
                    crate::services::codex_control::WriteGuardVerdict::RejectCompatRetracted => {
                        // I2：首字节之前拒绝——零写可证，封存 NotSent。
                        cmd.seal_not_sent("capability_unverified");
                        shared.budget.release(cmd.frame.len());
                        shared.late.release(&cmd.envelope_id);
                        complete_pending(
                            &shared,
                            &cmd.envelope_id,
                            RpcOutcome::not_sent(cmd.envelope_id.clone(), "capability_unverified"),
                        )
                        .await;
                        continue;
                    }
                }
            }
        }
        // 复审 R-T1 测试缝（自最终判定**之前**搬到此处的「判定 Allow 之后、claim
        // 之前」受控窗口）：writer 停在此门时，撤销/开关变化提交后放行——由下方
        // claim CAS 竞争裁决；证明「最终 Allow ≠ 首次写出权」（只读 SELECT 释放
        // DB 锁后仍存在竞争窗，claim 前的窗口才是原子性的试金石）。
        let gate = shared
            .write_right_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(gate) = gate {
            shared.write_right_reached.store(true, Ordering::SeqCst);
            gate.notified().await;
            shared.write_right_reached.store(false, Ordering::SeqCst);
        }
        // N03：**资格授予前**再核首次写出截止——停在 interphase/测试门后到点的帧
        // 不得再取得首写许可（不是只丢帧，而是按强零投递收尾）。
        if cmd
            .first_write_deadline
            .is_some_and(|deadline| tokio::time::Instant::now() >= deadline)
        {
            // I2：尚未 poll_write，零写可证——封存 NotSent。
            cmd.seal_not_sent("front_budget_exhausted");
            shared.budget.release(cmd.frame.len());
            shared.late.release(&cmd.envelope_id);
            complete_pending(
                &shared,
                &cmd.envelope_id,
                RpcOutcome::not_sent(cmd.envelope_id.clone(), "front_budget_exhausted"),
            )
            .await;
            continue;
        }
        // G04：账本动作的**完整组**写边界复核——停在 gate 后到点/被别端改变
        // 任一成员（answered/移除/换 token）都必须零首次写出。此处与首写权
        // 竞争窗口共用同一 writer 序列化点。
        if let Some(recheck) = cmd.async_write_recheck.clone() {
            if let Some(reason) = recheck().await {
                // I2：尚未 poll_write，零写可证——封存 NotSent。
                cmd.seal_not_sent(&reason);
                shared.budget.release(cmd.frame.len());
                shared.late.release(&cmd.envelope_id);
                complete_pending(
                    &shared,
                    &cmd.envelope_id,
                    RpcOutcome::not_sent(cmd.envelope_id.clone(), &reason),
                )
                .await;
                continue;
            }
        }
        // J01 测试缝：异步组复核已返回、最终写权 claim 之前的受控窗口。
        let final_gate = shared
            .final_claim_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(gate) = final_gate {
            shared.final_claim_reached.store(true, Ordering::SeqCst);
            gate.notified().await;
            shared.final_claim_reached.store(false, Ordering::SeqCst);
        }
        // Task7：调度准入（原 AsyncWriteRecheck 与 final gate 之后、原 claim 之前）
        // ——未准入帧在此被拒（busy_before_write 同源，明确零投递收尾：动作按既有
        // known-zero 臂回队不丢消息）；已准入（Admitted/Claimed）不重查——此后新
        // 登记的意图等待已准入 writer，不能倒追回撤。原 native/remote generation/
        // 预算分支不跳过、不重排。
        let admission_reject = cmd.admission.as_ref().and_then(|a| a.try_admit());
        if let Some(reason) = admission_reject {
            // I2：尚未 poll_write，零写可证——封存 NotSent。
            cmd.seal_not_sent(&reason);
            shared.budget.release(cmd.frame.len());
            shared.late.release(&cmd.envelope_id);
            complete_pending(
                &shared,
                &cmd.envelope_id,
                RpcOutcome::not_sent(cmd.envelope_id.clone(), &reason),
            )
            .await;
            continue;
        }
        // 复审 R-T1：**取得首次写出权**（原子线性化点）——单条持久 CAS 与人工
        // 继续/撤销事务竞争同一两态行：撤销先到 → 零首次写出；claim 先到 → 撤销
        // 必输（只收尾取证）。只读判定（上方）释放 DB 锁后到 write_all 之间的
        // 竞争窗由此闭合——跨 worker/OS 抢占下不再依赖「无 await」的协作式假设。
        if cmd.action_id.is_some() {
            let claim = shared
                .write_right_claim
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(claim) = claim {
                let outcome = (claim)(cmd.action_id.as_deref().unwrap_or(""), cmd.compat_licensed);
                match outcome {
                    crate::services::codex_control::WriteRightClaimOutcome::Claimed => {
                        // Task7：真实首写权取得——先标 Claimed（Release store；仅原
                        // 回调实际返回 Claimed 才标记，其他 claim 结果不标记、不改
                        // 原拒绝语义；生产保留），再过默认关闭的观测门（仅 debug
                        // 构建；按 cmd.action_id 精确匹配；clone 后字段短锁即释放，
                        // notify/await 不持任何锁），最后走原 InteractionRecheck——
                        // 资格与派发语义不变。
                        if let Some(admission) = cmd.admission.as_ref() {
                            admission.mark_claimed();
                        }
                        #[cfg(debug_assertions)]
                        {
                            let granted = shared
                                .claim_granted_gate
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .clone();
                            if let Some((gate_action, entered, release)) = granted {
                                if cmd.action_id.as_deref() == Some(gate_action.as_str()) {
                                    entered.notify_one();
                                    release.notified().await;
                                }
                            }
                        }
                    }
                    crate::services::codex_control::WriteRightClaimOutcome::LostToRevoke => {
                        let reason = crate::services::codex_control::MANUAL_RESUME_REVOKED_REASON;
                        // I2：零写可证——统一经 FrameCmd 封存。
                        cmd.seal_not_sent(reason);
                        let result = if cmd.relay_write_boundary.is_some() {
                            RpcOutcome::not_sent(cmd.envelope_id.clone(), reason)
                        } else {
                            RpcOutcome::unknown(cmd.envelope_id.clone(), reason)
                        };
                        shared.budget.release(cmd.frame.len());
                        shared.late.release(&cmd.envelope_id);
                        complete_pending(&shared, &cmd.envelope_id, result).await;
                        continue;
                    }
                    crate::services::codex_control::WriteRightClaimOutcome::CompatRetracted => {
                        // 兼容活门在「最终判定 Allow → claim」窗口被收回（与 claim
                        // 同锁重读）→ 零投递（与写右判定同码同语义）
                        // I2：零写可证——封存 NotSent。
                        cmd.seal_not_sent("capability_unverified");
                        shared.budget.release(cmd.frame.len());
                        shared.late.release(&cmd.envelope_id);
                        complete_pending(
                            &shared,
                            &cmd.envelope_id,
                            RpcOutcome::not_sent(cmd.envelope_id.clone(), "capability_unverified"),
                        )
                        .await;
                        continue;
                    }
                    crate::services::codex_control::WriteRightClaimOutcome::InteractionDenied(
                        reason,
                    ) => {
                        // R01：最终 claim 与交互资格同一同步来源——资格先失效则
                        // **零首次写出**（明确 NotSent，不是 Unknown：本帧未进 socket）。
                        log::info!(
                            "写前资格复核拒绝（零投递 reason={reason}）action={:?}",
                            cmd.action_id
                        );
                        // I2：零写可证——封存 NotSent。
                        cmd.seal_not_sent(&reason);
                        shared.budget.release(cmd.frame.len());
                        shared.late.release(&cmd.envelope_id);
                        complete_pending(
                            &shared,
                            &cmd.envelope_id,
                            RpcOutcome::not_sent(cmd.envelope_id.clone(), &reason),
                        )
                        .await;
                        continue;
                    }
                    crate::services::codex_control::WriteRightClaimOutcome::ReadFailed => {
                        // 账本故障发生在首写之前，封存零写证据并保留真实故障原因。
                        let reason = crate::services::codex_control::WRITE_GUARD_READ_FAILED_REASON;
                        // I2：统一经 FrameCmd 封存（含 write_sealed）。
                        cmd.seal_not_sent(reason);
                        shared.budget.release(cmd.frame.len());
                        shared.late.release(&cmd.envelope_id);
                        complete_pending(
                            &shared,
                            &cmd.envelope_id,
                            RpcOutcome::not_sent(cmd.envelope_id.clone(), reason),
                        )
                        .await;
                        continue;
                    }
                }
            }
        }
        // 账本与业务复核期间 owner 可能换代；旧租约失活后不得再写帧。
        if cmd
            .validity
            .as_ref()
            .is_some_and(|v| !*v.borrow() || v.has_changed().is_err())
        {
            // I2：尚未 poll_write，零写可证——封存 NotSent。
            cmd.seal_not_sent("owner_invalid");
            shared.budget.release(cmd.frame.len());
            shared.late.release(&cmd.envelope_id);
            complete_pending(
                &shared,
                &cmd.envelope_id,
                RpcOutcome::not_sent(cmd.envelope_id.clone(), "owner_invalid"),
            )
            .await;
            continue;
        }
        // N03：写出前再核一次（claim 前取锁/复核可能已经跨过截止）。
        if cmd
            .first_write_deadline
            .is_some_and(|deadline| tokio::time::Instant::now() >= deadline)
        {
            // I2：尚未 poll_write，零写可证——封存 NotSent。
            cmd.seal_not_sent("front_budget_exhausted");
            shared.budget.release(cmd.frame.len());
            shared.late.release(&cmd.envelope_id);
            complete_pending(
                &shared,
                &cmd.envelope_id,
                RpcOutcome::not_sent(cmd.envelope_id.clone(), "front_budget_exhausted"),
            )
            .await;
            continue;
        }
        // 首次 poll_write 若因背压返回 Pending，尚未写出任何字节；唤醒后必须
        // 重新核对资格与租约，不能沿用等待之前的判断。首字节后按未知投递收尾。
        let mut relay_changes = cmd
            .auto_relay_first_poll
            .as_ref()
            .and_then(|gate| gate.subscribe_changes());
        let wait_first = async {
            loop {
                // 必须先标记已观察版本，再检查事实；检查与挂起之间的变化不能被吞掉。
                if let Some((pause, mirror, generation)) = relay_changes.as_mut() {
                    pause.borrow_and_update();
                    mirror.borrow_and_update();
                    generation.borrow_and_update();
                }
                let first_poll = std::future::poll_fn(|cx| {
                    if let Some(boundary) = cmd.relay_write_boundary.as_ref() {
                        if boundary.is_cancelled() {
                            return std::task::Poll::Ready(Err("relay_cancelled".to_string()));
                        }
                    }
                    if let Some(recheck) = cmd.interaction_recheck.as_ref() {
                        if let Some(reason) = recheck() {
                            return std::task::Poll::Ready(Err(reason));
                        }
                    }
                    if cmd
                        .validity
                        .as_ref()
                        .is_some_and(|v| !*v.borrow() || v.has_changed().is_err())
                    {
                        return std::task::Poll::Ready(Err("owner_invalid".to_string()));
                    }
                    if cmd
                        .first_write_deadline
                        .is_some_and(|deadline| tokio::time::Instant::now() >= deadline)
                    {
                        return std::task::Poll::Ready(Err("front_budget_exhausted".to_string()));
                    }
                    #[cfg(all(windows, feature = "codex-ordinary-native"))]
                    if let Some(gate) = cmd.stop_first_poll.as_mut() {
                        return gate
                            .poll(|| std::pin::Pin::new(&mut io).poll_write(cx, &cmd.frame));
                    }
                    if let Some(gate) = cmd.auto_relay_first_poll.as_ref() {
                        gate.poll(cmd.validity.as_ref(), cmd.first_write_deadline, || {
                            std::pin::Pin::new(&mut io).poll_write(cx, &cmd.frame)
                        })
                    } else {
                        std::pin::Pin::new(&mut io)
                            .poll_write(cx, &cmd.frame)
                            .map(Ok)
                    }
                });
                let validity_wait = async {
                    match cmd.validity.clone() {
                        Some(mut validity) => loop {
                            if !*validity.borrow_and_update() || validity.changed().await.is_err() {
                                break;
                            }
                        },
                        None => std::future::pending::<()>().await,
                    }
                };
                let change_wait = async {
                    match relay_changes.as_mut() {
                        Some((pause, mirror, generation)) => tokio::select! {
                            changed = pause.changed() => changed.is_ok(),
                            changed = mirror.changed() => changed.is_ok(),
                            changed = generation.changed() => changed.is_ok(),
                        },
                        None => std::future::pending::<bool>().await,
                    }
                };
                // 粘性关闭（reader EOF / 强制 shutdown）必须能唤醒首写等待点；
                // 不能只依赖 FIFO 队列里的 shutdown 帧——writer 可能正停在这里。
                let close_wait = wait_close(&shared);
                let cancel_wait = async {
                    match cmd.relay_write_boundary.as_ref() {
                        Some(boundary) => boundary.cancelled_notified().await,
                        None => std::future::pending::<()>().await,
                    }
                };
                tokio::select! {
                    _ = async {
                        match cmd.first_write_deadline {
                            Some(deadline) => tokio::time::sleep_until(deadline).await,
                            None => std::future::pending::<()>().await,
                        }
                    } => break Err("front_budget_exhausted".to_string()),
                    result = first_poll => break result,
                    _ = validity_wait => break Err("owner_invalid".to_string()),
                    changed = change_wait => if !changed { break Err("owner_invalid".to_string()); },
                    _ = close_wait => break Err("disconnected".to_string()),
                    _ = cancel_wait => break Err("relay_cancelled".to_string()),
                }
            }
        };
        let first = match wait_first.await {
            Ok(result) => result,
            Err(reason) => {
                // I2：首字节之前放弃（取消/资格/租约/截止/断链）——零写可证，
                // 统一经 FrameCmd 封存，Drop 不得再升级成 PossibleWritten。
                cmd.seal_not_sent(&reason);
                shared.budget.release(cmd.frame.len());
                shared.late.release(&cmd.envelope_id);
                complete_pending(
                    &shared,
                    &cmd.envelope_id,
                    RpcOutcome::not_sent(cmd.envelope_id.clone(), &reason),
                )
                .await;
                continue;
            }
        };
        let written = match first {
            Ok(n) if n > 0 => {
                if let Some(boundary) = cmd.relay_write_boundary.as_ref() {
                    boundary.mark_possibly_written();
                }
                let finish_deadline = tokio::time::Instant::now() + FRAME_FINISH_TIMEOUT;
                let finish_deadline = cmd
                    .frame_deadline
                    .map_or(finish_deadline, |deadline| deadline.min(finish_deadline));
                let mut offset = n;
                let finish = std::future::poll_fn(|cx| {
                    while offset < cmd.frame.len() {
                        if tokio::time::Instant::now() >= finish_deadline {
                            return std::task::Poll::Ready(Err(std::io::Error::new(
                                std::io::ErrorKind::TimedOut,
                                "frame write timed out",
                            )));
                        }
                        match std::pin::Pin::new(&mut io).poll_write(cx, &cmd.frame[offset..]) {
                            std::task::Poll::Ready(Ok(0)) => {
                                return std::task::Poll::Ready(Err(std::io::Error::new(
                                    std::io::ErrorKind::WriteZero,
                                    "zero-byte write",
                                )))
                            }
                            std::task::Poll::Ready(Ok(written)) => offset += written,
                            std::task::Poll::Ready(Err(error)) => {
                                return std::task::Poll::Ready(Err(error))
                            }
                            std::task::Poll::Pending => return std::task::Poll::Pending,
                        }
                    }
                    std::task::Poll::Ready(Ok(()))
                });
                match tokio::time::timeout_at(finish_deadline, finish).await {
                    Ok(result) => result,
                    Err(_) => Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "frame write timed out",
                    )),
                }
            }
            Ok(_) => {
                if let Some(boundary) = cmd.relay_write_boundary.as_ref() {
                    boundary.mark_possibly_written();
                }
                Err(std::io::Error::new(
                    std::io::ErrorKind::WriteZero,
                    "zero-byte write",
                ))
            }
            Err(error) => {
                if let Some(boundary) = cmd.relay_write_boundary.as_ref() {
                    boundary.mark_possibly_written();
                }
                Err(error)
            }
        };
        shared.budget.release(cmd.frame.len());
        if written.is_err() {
            complete_pending(
                &shared,
                &cmd.envelope_id,
                RpcOutcome::unknown(cmd.envelope_id.clone(), "write_failed"),
            )
            .await;
            // S3：写失败即连接将亡，不会再有回执——释放未成熟槽位（有界收尾）
            shared.late.release(&cmd.envelope_id);
            break;
        }
        // 写出成功 ≠ Accepted；等 reader 关联回执
    }
    // writer 退出：排空普通队列中**未尝试**的帧 → NotSent（保守零投递）
    while let Ok(mut cmd) = main_rx.try_recv() {
        if cmd.is_shutdown() {
            continue;
        }
        // I2：队列里未尝试的帧零写可证——封存 NotSent（Drop 不得升级）。
        cmd.seal_not_sent("disconnected");
        shared.budget.release(cmd.frame.len());
        shared.late.release(&cmd.envelope_id);
        complete_pending(
            &shared,
            &cmd.envelope_id,
            RpcOutcome::not_sent(cmd.envelope_id.clone(), "disconnected"),
        )
        .await;
    }
    // 已写出等待回执的 waiter：连接失败 → Unknown（不冒充 NotSent）
    release_pending_as_unknown(&shared).await;
    // 缺陷1第二道保险：丢弃 init sender，握手等待者立即按断开唤醒
    //（不依赖请求侧超时兜底）
    fail_init_waiters(&shared);
    let close_sync = shared
        .close_sync
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if let Some(sync) = close_sync {
        let _sync = sync.lock().await;
        shared.closed.store(true, Ordering::SeqCst);
    } else {
        shared.closed.store(true, Ordering::SeqCst);
    }
    // C4：唤醒 reader 退出（io 整体 drop，对端见 EOF）
    let _ = shared.teardown_tx.send(true);
    let _ = shared.events.send(ConnectionEvent::Disconnected {
        epoch: shared.epoch,
    });
}

/// 已写出等待回执的 waiter：连接失败 → Unknown（结果未知）。
/// S3 安全收尾：死连接不会再有回执——未成熟槽位一并释放（有界资源）；已捕获
/// 证据的槽位保留（`release` 只清未成熟），消费方仍可归还原动作。
async fn release_pending_as_unknown(shared: &ConnectionShared) {
    let mut pending = shared.pending.lock().await;
    for (eid, p) in pending.drain() {
        // 缺陷2：回执必须携带原 envelope UUID（契约见 RpcOutcome——envelope_id
        // 恒为本次生成的 envelope UUID），不得用 "released" 占位串顶替
        let _ = p.tx.send(RpcOutcome::unknown(eid.clone(), "disconnected"));
        shared.late.release(&eid);
    }
}

pub(crate) fn capture_clock() -> super::observation::CaptureClock {
    use std::sync::OnceLock;
    use std::time::{Instant, SystemTime, UNIX_EPOCH};
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    let ns = ORIGIN
        .get_or_init(Instant::now)
        .elapsed()
        .as_nanos()
        .saturating_add(1);
    let wall = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    super::observation::CaptureClock {
        mono_ns: u64::try_from(ns).unwrap_or(u64::MAX),
        wall_ms: i64::try_from(wall).unwrap_or(i64::MAX),
    }
}

async fn reader_task<R: tokio::io::AsyncRead + Unpin + Send>(
    mut io: R,
    shared: Arc<ConnectionShared>,
    disc_tx: mpsc::Sender<FrameCmd>,
) {
    let mut decoder = super::codec::FrameDecoder::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut teardown = shared.teardown_rx.clone();
    loop {
        tokio::select! {
            read = io.read(&mut buf) => {
                match read {
                    Ok(0) => break,
                    Ok(n) => {
                        let arrival = capture_clock();
                        let frames = match decoder.push(&buf[..n]) {
                            Ok(f) => f,
                            Err(_) => break, // 帧违规：关闭连接（不重放）
                        };
                        for frame in frames {
                            handle_frame(&shared, frame, &disc_tx, arrival).await;
                        }
                    }
                    Err(_) => break,
                }
            }
            // C4：writer 已收尾（shutdown/write-fail）→ reader 退出、io 整体 drop
            _ = teardown.changed() => {
                if *teardown.borrow_and_update() {
                    break;
                }
            }
        }
    }
    // reader 断开：唤醒 writer 收尾（writer 排空未尝试帧并广播 Disconnected）。
    // 粘性关闭信号先置位：writer 可能正停在无自唤醒的首写等待点，FIFO shutdown
    // 帧到不了它；关闭信号必须能直接打断该等待。
    let _ = shared.close_requested.send(true);
    let _ = disc_tx.send(FrameCmd::shutdown()).await;
}

async fn handle_frame(
    shared: &Arc<ConnectionShared>,
    frame: Value,
    disc_tx: &mpsc::Sender<FrameCmd>,
    arrival: super::observation::CaptureClock,
) {
    match frame.get("type").and_then(|t| t.as_str()) {
        Some("response") => {
            let rid = frame
                .get("requestId")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            handle_response(shared, rid, frame).await;
        }
        Some("broadcast") => {
            let _ = shared.events.send(ConnectionEvent::Broadcast {
                epoch: shared.epoch,
                frame,
                arrival,
            });
        }
        Some("client-discovery-request") => {
            // 必答 canHandle:false（旁路预留容量；被问即答，不等任何 RPC）
            let rid = frame.get("requestId").cloned().unwrap_or(json!(null));
            let reply = json!({
                "type": "client-discovery-response",
                "requestId": rid,
                "response": { "canHandle": false }
            });
            if let Ok(bytes) = super::codec::encode_frame(&reply) {
                let _ = disc_tx.try_send(FrameCmd {
                    envelope_id: String::new(),
                    frame: bytes,
                    validity: None,
                    action_id: None,
                    compat_licensed: false,
                    interaction_recheck: None,
                    async_write_recheck: None,
                    first_write_deadline: None,
                    frame_deadline: None,
                    admission: None,
                    auto_relay_first_poll: None,
                    #[cfg(all(windows, feature = "codex-ordinary-native"))]
                    stop_first_poll: None,
                    relay_write_boundary: None,
                    write_sealed: false,
                });
            }
        }
        _ => {
            // 未知 envelope：忽略（Desktop 未来扩展面；不冒进关闭）
        }
    }
}

/// 回执关联：`requestId` 命中即视为该 pending 的回执；仅当响应**携带** `method`
/// 且与 pending 不一致时才放回等待（超时兜底）。
///
/// method 缺省 ≠ 不匹配：Windows 实测（2026-10-21）router 级错误响应是
/// `{"type":"response","requestId":…,"resultType":"error","error":"no-client-found"}`
/// ——**没有 method 字段**。旧实现要求 method 相等，会把这条回执扔回 pending，
/// 于是 owner discovery 失败要卡到 15s RPC 超时才返回（#172 探测会把「无 owner」
/// 误判成超时）。
///
/// S3 迟到关联：pending 查无此条（RPC 超时/等待者放弃已移除 waiter）→ 迟到响应
/// **不再静默丢弃**——mutation 槽位在场且尚无结论时捕获（同一证据只收敛一次）；
/// 无槽位（读 RPC/未预留/已消费/已过期）→ 丢弃（显式语义，见 late.rs 模块注释）。
async fn handle_response(shared: &Arc<ConnectionShared>, rid: String, frame: Value) {
    let mut pending = shared.pending.lock().await;
    if let Some(p) = pending.remove(&rid) {
        // 只有响应自带 method（router 的 normal 回执）才做方法一致性校验
        if let Some(method) = frame.get("method").and_then(|m| m.as_str()) {
            if method != p.method.as_str() {
                pending.insert(rid, p);
                return;
            }
        }
        let handled_by = frame
            .get("handledByClientId")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let outcome = if frame.get("resultType").and_then(|r| r.as_str()) == Some("success") {
            RpcOutcome {
                delivery: Delivery::Accepted,
                envelope_id: rid,
                result: frame.get("result").cloned(),
                handled_by,
                reason_code: None,
            }
        } else {
            RpcOutcome {
                delivery: Delivery::Rejected,
                envelope_id: rid.clone(),
                result: frame.get("error").cloned(),
                handled_by,
                reason_code: Some("rejected".into()),
            }
        };
        let _ = p.tx.send(outcome);
        return;
    }
    drop(pending);
    // S3：迟到响应捕获（槽位持有；envelope 绑定原尝试）。注意 pending 锁已放——
    // 注册表锁与 pending 锁之间无嵌套等待（短临界区），不构成锁序面。
    let delivery = if frame.get("resultType").and_then(|r| r.as_str()) == Some("success") {
        Delivery::Accepted
    } else {
        Delivery::Rejected
    };
    let handled_by = frame
        .get("handledByClientId")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let filled = shared.late.fill(
        &rid,
        super::late::LateOutcome {
            delivery,
            result: frame.get("result").cloned(),
            handled_by,
        },
    );
    if filled {
        log::info!("codex_ipc: 捕获迟到回执 envelope={rid}（待消费归还原动作）");
    }
}

/// initialize 握手（3s 超时；initialize 不依赖 version——router 拦截）。
async fn initialize_handshake(handle: ConnectionHandle, shared: Arc<ConnectionShared>) {
    let envelope_id = super::types::new_uuid();
    let frame = json!({
        "type": "request",
        "requestId": envelope_id,
        "method": "initialize",
        "params": { "clientType": CLIENT_TYPE }
    });
    let bytes = match super::codec::encode_frame(&frame) {
        Ok(b) => b,
        // 握手早退也是失败路径：收尾 init（等待者按断开唤醒，不靠 15s 超时兜底）
        Err(_) => {
            fail_init_waiters(&shared);
            return;
        }
    };
    if !shared.budget.try_reserve(bytes.len()) {
        fail_init_waiters(&shared);
        return;
    }
    let bytes_len = bytes.len();
    let (otx, orx) = oneshot::channel();
    {
        let mut pending = shared.pending.lock().await;
        pending.insert(
            envelope_id.clone(),
            PendingRpc {
                method: "initialize".into(),
                tx: otx,
            },
        );
    }
    if handle
        .main_tx
        .try_send(FrameCmd {
            envelope_id: envelope_id.clone(),
            frame: bytes,
            validity: None,
            action_id: None,
            compat_licensed: false,
            interaction_recheck: None,
            async_write_recheck: None,
            first_write_deadline: None,
            frame_deadline: None,
            admission: None,
            auto_relay_first_poll: None,
            #[cfg(all(windows, feature = "codex-ordinary-native"))]
            stop_first_poll: None,
            relay_write_boundary: None,
            write_sealed: false,
        })
        .is_err()
    {
        shared.pending.lock().await.remove(&envelope_id);
        // 缺陷3：预留在先，入队失败退回全额（原 release(0) 泄漏握手帧预算）
        shared.budget.release(bytes_len);
        // 握手已不可恢复失败：唤醒等待者（第二道保险，writer 收尾也会做）
        fail_init_waiters(&shared);
        return;
    }
    let outcome = match tokio::time::timeout(shared.tuning.init_timeout, orx).await {
        Ok(Ok(o)) => o,
        _ => {
            shared.pending.lock().await.remove(&envelope_id);
            // 握手失败：等同连接不可用（唤醒 writer 收尾；请求门控随 closed 生效）
            let _ = handle.main_tx.send(FrameCmd::shutdown()).await;
            // 缺陷1：握手失败路径必须让 init 等待者可唤醒（writer 收尾兜底之外
            // 的直接保险；幂等）
            fail_init_waiters(&shared);
            return;
        }
    };
    let client_id = outcome
        .result
        .as_ref()
        .and_then(|r| r.get("clientId"))
        .and_then(|c| c.as_str())
        .map(str::to_string);
    if outcome.delivery != Delivery::Accepted || client_id.is_none() {
        let _ = handle.main_tx.send(FrameCmd::shutdown()).await;
        // 缺陷1：同上——握手失败路径唤醒 init 等待者
        fail_init_waiters(&shared);
        return;
    }
    if let Ok(mut slot) = shared.client_id.lock() {
        *slot = client_id.clone();
    }
    let _ = shared.events.send(ConnectionEvent::Initialized {
        client_id: client_id.clone().unwrap(),
        epoch: shared.epoch,
    });
    if let Ok(tx) = shared.init_tx.lock() {
        if let Some(tx) = tx.as_ref() {
            let _ = tx.send(Some(client_id.unwrap()));
        }
    }
}

#[cfg(test)]
mod tests {
    //! 缺陷3回归：入队失败路径必须全额退回字节预算。不 spawn writer——
    //! 手工搭最小连接环境，main 队列接收端预先丢弃 → try_send 必 Closed，
    //! 确定性地命中失败分支（经 spawn 走队列打满是竞态）。

    use super::*;

    /// 最小连接环境：返回 (shared, main 发送端)；main 接收端已丢弃。
    fn test_shared() -> (Arc<ConnectionShared>, mpsc::Sender<FrameCmd>) {
        let (events, _) = broadcast::channel(16);
        let (init_tx, init_rx) = watch::channel(None::<String>);
        let (teardown_tx, teardown_rx) = watch::channel(false);
        let (close_requested, close_rx) = watch::channel(false);
        let profile =
            crate::services::codex_desktop_ipc::profile::profile_for("macos", "26.1013.31256")
                .expect("测试 profile 必须命中");
        let shared = Arc::new(ConnectionShared {
            epoch: 1,
            profile,
            events,
            pending: Mutex::new(HashMap::new()),
            close_requested,
            close_rx,
            budget: Budget::default(),
            closed: AtomicBool::new(false),
            client_id: std::sync::Mutex::new(None),
            init: init_rx,
            init_tx: std::sync::Mutex::new(Some(init_tx)),
            teardown_tx,
            teardown_rx,
            tuning: ConnTuning::default(),
            late: Arc::default(),
            write_right_check: std::sync::Mutex::new(None),
            close_sync: std::sync::Mutex::new(None),
            write_right_claim: std::sync::Mutex::new(None),
            write_right_gate: std::sync::Mutex::new(None),
            write_right_reached: AtomicBool::new(false),
            final_claim_gate: std::sync::Mutex::new(None),
            final_claim_reached: AtomicBool::new(false),
            #[cfg(debug_assertions)]
            claim_granted_gate: std::sync::Mutex::new(None),
        });
        let (main_tx, main_rx) = mpsc::channel::<FrameCmd>(64);
        drop(main_rx);
        (shared, main_tx)
    }

    struct NeverReadyWriter(Arc<tokio::sync::Notify>);

    impl tokio::io::AsyncWrite for NeverReadyWriter {
        fn poll_write(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
            _: &[u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            self.0.notify_one();
            std::task::Poll::Pending
        }
        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
        fn poll_shutdown(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    async fn never_ready_case(expire: bool) {
        let (shared, _) = test_shared();
        let (main_tx, main_rx) = mpsc::channel(4);
        let (_disc_tx, disc_rx) = mpsc::channel(4);
        let (lease_tx, lease_rx) = watch::channel(true);
        let (tx, rx) = oneshot::channel();
        shared.pending.lock().await.insert(
            "never-ready".into(),
            PendingRpc {
                method: "test".into(),
                tx,
            },
        );
        let frame = b"never-ready-frame".to_vec();
        assert!(shared.budget.try_reserve(frame.len()));
        main_tx
            .send(FrameCmd {
                envelope_id: "never-ready".into(),
                frame,
                validity: Some(lease_rx),
                action_id: None,
                compat_licensed: false,
                interaction_recheck: None,
                async_write_recheck: None,
                frame_deadline: None,
                first_write_deadline: expire
                    .then(|| tokio::time::Instant::now() + std::time::Duration::from_millis(250)),
                admission: None,
                auto_relay_first_poll: None,
                #[cfg(all(windows, feature = "codex-ordinary-native"))]
                stop_first_poll: None,
                relay_write_boundary: None,
                write_sealed: false,
            })
            .await
            .unwrap();
        let entered = Arc::new(tokio::sync::Notify::new());
        let task = tokio::spawn(writer_task(
            NeverReadyWriter(entered.clone()),
            shared,
            main_rx,
            disc_rx,
        ));
        tokio::time::timeout(std::time::Duration::from_secs(2), entered.notified())
            .await
            .expect("未进入 Pending");
        if !expire {
            lease_tx.send_replace(false);
        }
        let result = tokio::time::timeout(std::time::Duration::from_secs(2), rx).await;
        if result.is_err() {
            task.abort();
        }
        let outcome = result
            .expect("底层不唤醒时截止或租约失效必须唤醒 writer")
            .unwrap();
        assert_eq!(outcome.delivery, Delivery::NotSent);
        assert_eq!(outcome.envelope_id, "never-ready");
        assert_eq!(
            outcome.reason_code.as_deref(),
            Some(if expire {
                "front_budget_exhausted"
            } else {
                "owner_invalid"
            })
        );
        let _ = main_tx.send(FrameCmd::shutdown()).await;
        tokio::time::timeout(std::time::Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn c03_claim_read_failure_seals_not_sent_before_poll() {
        use crate::services::codex_control::{
            WriteRightClaimOutcome, WRITE_GUARD_READ_FAILED_REASON,
        };
        use crate::services::codex_desktop_ipc::types::{RelaySealOutcome, RelayWriteBoundary};
        let (shared, _) = test_shared();
        *shared.write_right_claim.lock().unwrap() =
            Some(Arc::new(|_, _| WriteRightClaimOutcome::ReadFailed));
        let (main_tx, main_rx) = mpsc::channel(4);
        let (_disc_tx, disc_rx) = mpsc::channel(4);
        let (tx, rx) = oneshot::channel();
        shared.pending.lock().await.insert(
            "claim-failed".into(),
            PendingRpc {
                method: "test".into(),
                tx,
            },
        );
        let boundary = RelayWriteBoundary::new();
        let frame = b"start-turn".to_vec();
        assert!(shared.budget.try_reserve(frame.len()));
        main_tx
            .send(FrameCmd {
                envelope_id: "claim-failed".into(),
                frame,
                validity: None,
                action_id: Some("action".into()),
                compat_licensed: false,
                interaction_recheck: None,
                async_write_recheck: None,
                first_write_deadline: None,
                frame_deadline: None,
                admission: None,
                auto_relay_first_poll: None,
                #[cfg(all(windows, feature = "codex-ordinary-native"))]
                stop_first_poll: None,
                relay_write_boundary: Some(boundary.clone()),
                write_sealed: false,
            })
            .await
            .unwrap();
        let polled = Arc::new(tokio::sync::Notify::new());
        let task = tokio::spawn(writer_task(
            NeverReadyWriter(polled.clone()),
            shared,
            main_rx,
            disc_rx,
        ));
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(2), rx)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(outcome.delivery, Delivery::NotSent);
        assert_eq!(
            outcome.reason_code.as_deref(),
            Some(WRITE_GUARD_READ_FAILED_REASON)
        );
        assert_eq!(boundary.outcome(), RelaySealOutcome::NotSent);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(30), polled.notified())
                .await
                .is_err()
        );
        main_tx.send(FrameCmd::shutdown()).await.unwrap();
        task.await.unwrap();
    }

    #[tokio::test]
    async fn c03_disconnect_drains_queued_frame_with_not_sent_boundary() {
        use crate::services::codex_desktop_ipc::types::{RelaySealOutcome, RelayWriteBoundary};
        let (shared, _) = test_shared();
        let (main_tx, main_rx) = mpsc::channel(4);
        let (_disc_tx, disc_rx) = mpsc::channel(4);
        let (tx, rx) = oneshot::channel();
        shared.pending.lock().await.insert(
            "disconnect".into(),
            PendingRpc {
                method: "test".into(),
                tx,
            },
        );
        let boundary = RelayWriteBoundary::new();
        let frame = b"start-turn".to_vec();
        assert!(shared.budget.try_reserve(frame.len()));
        main_tx
            .send(FrameCmd {
                envelope_id: "disconnect".into(),
                frame,
                validity: None,
                action_id: Some("action".into()),
                compat_licensed: false,
                interaction_recheck: None,
                async_write_recheck: None,
                first_write_deadline: None,
                frame_deadline: None,
                admission: None,
                auto_relay_first_poll: None,
                #[cfg(all(windows, feature = "codex-ordinary-native"))]
                stop_first_poll: None,
                relay_write_boundary: Some(boundary.clone()),
                write_sealed: false,
            })
            .await
            .unwrap();
        shared.close_requested.send_replace(true);
        writer_task(tokio::io::sink(), shared, main_rx, disc_rx).await;
        let outcome = rx.await.unwrap();
        assert_eq!(outcome.delivery, Delivery::NotSent);
        assert_eq!(outcome.reason_code.as_deref(), Some("disconnected"));
        assert_eq!(boundary.outcome(), RelaySealOutcome::NotSent);
        assert_eq!(boundary.not_sent_reason().as_deref(), Some("disconnected"));
    }

    #[tokio::test(start_paused = true)]
    async fn partial_frame_finishes_after_priority_front_deadline() {
        use tokio::io::AsyncReadExt;
        let (shared, _) = test_shared();
        let (main_tx, main_rx) = mpsc::channel(4);
        let (_disc_tx, disc_rx) = mpsc::channel(4);
        // 一字节缓冲确保首写后还有余帧，读端暂停时无法继续写完。
        let (writer, mut reader) = tokio::io::duplex(1);
        let now = tokio::time::Instant::now();
        let mut cmd = FrameCmd::shutdown();
        cmd.envelope_id = "partial-priority".into();
        cmd.frame = b"abc".to_vec();
        cmd.first_write_deadline = Some(now + Duration::from_millis(100));
        cmd.frame_deadline = Some(now + Duration::from_secs(2));
        assert!(shared.budget.try_reserve(cmd.frame.len()));
        main_tx.send(cmd).await.unwrap();
        let task = tokio::spawn(writer_task(writer, shared, main_rx, disc_rx));
        let mut bytes = [0; 3];
        reader.read_exact(&mut bytes[..1]).await.unwrap();
        tokio::time::advance(Duration::from_millis(200)).await;
        reader.read_exact(&mut bytes[1..]).await.unwrap();
        assert_eq!(&bytes, b"abc");
        main_tx.send(FrameCmd::shutdown()).await.unwrap();
        task.await.unwrap();
    }

    #[tokio::test]
    async fn never_ready_writer_deadline_expires_without_io_wakeup() {
        never_ready_case(true).await;
    }
    /// I2 回归（评审 I2）：writer 在**首字节之前**早退（例：首次写出截止到期）
    /// 时，必须先封存 `NotSent`；随后 `FrameCmd::drop` 不得再用保守的
    /// `mark_possibly_written` 把零写证据抹成「可能已写」。这正是 router
    /// `seal_dispatch_outcome` 决定「零写回队」还是「永久 Unknown」的唯一依据
    /// ——证据被 Drop 覆盖会直接导致可安全回队的动作被判未知。
    #[tokio::test]
    async fn early_exit_seals_not_sent_and_drop_keeps_it() {
        use crate::services::codex_desktop_ipc::types::{RelaySealOutcome, RelayWriteBoundary};
        let (shared, _) = test_shared();
        let (main_tx, main_rx) = mpsc::channel(4);
        let (_disc_tx, disc_rx) = mpsc::channel(4);
        let (tx, rx) = oneshot::channel();
        shared.pending.lock().await.insert(
            "expired-early".into(),
            PendingRpc {
                method: "start-turn".into(),
                tx,
            },
        );
        let boundary = RelayWriteBoundary::new();
        let frame = b"start-turn-frame".to_vec();
        assert!(shared.budget.try_reserve(frame.len()));
        // 截止已过期：writer 应在任何 poll_write 之前就走零写早退。
        main_tx
            .send(FrameCmd {
                envelope_id: "expired-early".into(),
                frame,
                validity: None,
                action_id: Some("action".into()),
                compat_licensed: false,
                interaction_recheck: None,
                async_write_recheck: None,
                first_write_deadline: Some(tokio::time::Instant::now()),
                frame_deadline: None,
                admission: None,
                auto_relay_first_poll: None,
                #[cfg(all(windows, feature = "codex-ordinary-native"))]
                stop_first_poll: None,
                relay_write_boundary: Some(boundary.clone()),
                write_sealed: false,
            })
            .await
            .unwrap();
        // 让 writer 处理该帧（frame 在 writer 栈上 drop 之后才结束）——直接以
        // shutdown 收尾整个 writer，确保 FrameCmd 已完成 Drop。
        let task = tokio::spawn(writer_task(
            NeverReadyWriter(Arc::new(tokio::sync::Notify::new())),
            shared,
            main_rx,
            disc_rx,
        ));
        let outcome = tokio::time::timeout(Duration::from_secs(2), rx)
            .await
            .expect("早退必须完成 pending")
            .unwrap();
        assert_eq!(outcome.delivery, Delivery::NotSent);
        assert_eq!(
            outcome.reason_code.as_deref(),
            Some("front_budget_exhausted")
        );
        assert_eq!(boundary.outcome(), RelaySealOutcome::NotSent);
        assert_eq!(
            boundary.not_sent_reason().as_deref(),
            Some("front_budget_exhausted")
        );
        main_tx.send(FrameCmd::shutdown()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap();
        // writer 已退出、FrameCmd 早已 drop——零写证据必须仍在。
        assert_eq!(
            boundary.outcome(),
            RelaySealOutcome::NotSent,
            "早退封存后 Drop 不得把零写证据升级成 PossibleWritten"
        );
    }

    #[tokio::test]
    async fn never_ready_writer_lease_revocation_wakes_without_io_wakeup() {
        never_ready_case(false).await;
    }

    struct BackpressuredWriter {
        first: bool,
        fail_after_byte: bool,
        on_pending: Box<dyn FnOnce() + Send>,
        bytes: Arc<std::sync::Mutex<Vec<u8>>>,
        written: Arc<tokio::sync::Notify>,
    }

    impl tokio::io::AsyncWrite for BackpressuredWriter {
        fn poll_write(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
            buf: &[u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            if self.first {
                self.first = false;
                (std::mem::replace(&mut self.on_pending, Box::new(|| {})))();
                cx.waker().wake_by_ref();
                return std::task::Poll::Pending;
            }
            let mut bytes = self.bytes.lock().unwrap();
            if self.fail_after_byte && !bytes.is_empty() {
                return std::task::Poll::Ready(Err(std::io::Error::other("test write failure")));
            }
            let n = if self.fail_after_byte { 1 } else { buf.len() };
            bytes.extend_from_slice(&buf[..n]);
            self.written.notify_one();
            std::task::Poll::Ready(Ok(n))
        }

        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }

        fn poll_shutdown(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    async fn backpressure_case(
        change: &'static str,
        fail_after_byte: bool,
    ) -> (RpcOutcome, Vec<u8>) {
        let (shared, _) = test_shared();
        let (main_tx, main_rx) = mpsc::channel(4);
        let (_disc_tx, disc_rx) = mpsc::channel(4);
        let (lease_tx, lease_rx) = watch::channel(true);
        let lease_control = lease_tx.clone();
        let paused = Arc::new(AtomicBool::new(false));
        let check_paused = paused.clone();
        let interaction_recheck = Arc::new(move || {
            check_paused
                .load(Ordering::SeqCst)
                .then(|| "queue_paused".to_string())
        });
        let bytes = Arc::new(std::sync::Mutex::new(Vec::new()));
        let written = Arc::new(tokio::sync::Notify::new());
        let writer = BackpressuredWriter {
            first: true,
            fail_after_byte,
            on_pending: Box::new(move || match change {
                "pause" => paused.store(true, Ordering::SeqCst),
                "lease" => {
                    lease_control.send_replace(false);
                }
                _ => {}
            }),
            bytes: bytes.clone(),
            written: written.clone(),
        };
        let (tx, rx) = oneshot::channel();
        shared.pending.lock().await.insert(
            "original-envelope".into(),
            PendingRpc {
                method: "test".into(),
                tx,
            },
        );
        let frame = b"original-frame".to_vec();
        assert!(shared.budget.try_reserve(frame.len()));
        main_tx
            .send(FrameCmd {
                envelope_id: "original-envelope".into(),
                frame,
                validity: Some(lease_rx),
                action_id: None,
                compat_licensed: false,
                interaction_recheck: Some(interaction_recheck),
                async_write_recheck: None,
                first_write_deadline: None,
                frame_deadline: None,
                admission: None,
                auto_relay_first_poll: None,
                #[cfg(all(windows, feature = "codex-ordinary-native"))]
                stop_first_poll: None,
                relay_write_boundary: None,
                write_sealed: false,
            })
            .await
            .unwrap();
        let task = tokio::spawn(writer_task(writer, shared.clone(), main_rx, disc_rx));
        if change == "none" && !fail_after_byte {
            tokio::time::timeout(std::time::Duration::from_secs(2), written.notified())
                .await
                .expect("writer 未恢复");
            handle_response(
                &shared,
                "original-envelope".into(),
                json!({"resultType":"success"}),
            )
            .await;
        } else if !fail_after_byte {
            // 若缺陷让帧写出，关闭 writer 以取得明确结果而非无限等待回执。
            tokio::time::timeout(std::time::Duration::from_secs(2), async {
                tokio::select! {
                    _ = written.notified() => { main_tx.send(FrameCmd::shutdown()).await.unwrap(); }
                    _ = async { while shared.pending.lock().await.contains_key("original-envelope") { tokio::task::yield_now().await; } } => {}
                }
            }).await.expect("writer 未完成");
        }
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(2), rx)
            .await
            .expect("writer 未完成")
            .unwrap();
        if !task.is_finished() {
            let _ = main_tx.send(FrameCmd::shutdown()).await;
        }
        tokio::time::timeout(std::time::Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap();
        let captured = bytes.lock().unwrap().clone();
        (outcome, captured)
    }

    #[tokio::test]
    async fn backpressure_then_pause_sends_no_bytes() {
        let (outcome, bytes) = backpressure_case("pause", false).await;
        assert!(bytes.is_empty(), "暂停提交后仍写出 {bytes:?}");
        assert_eq!(outcome.delivery, Delivery::NotSent);
        assert_eq!(outcome.envelope_id, "original-envelope");
    }

    #[tokio::test]
    async fn backpressure_then_lease_revocation_sends_no_bytes() {
        let (outcome, bytes) = backpressure_case("lease", false).await;
        assert!(bytes.is_empty(), "旧租约撤销后仍写出 {bytes:?}");
        assert_eq!(outcome.delivery, Delivery::NotSent);
        assert_eq!(outcome.envelope_id, "original-envelope");
    }

    #[tokio::test]
    async fn backpressure_without_pause_writes_original_frame() {
        let (outcome, bytes) = backpressure_case("none", false).await;
        assert_eq!(bytes, b"original-frame");
        assert_eq!(outcome.delivery, Delivery::Accepted);
        assert_eq!(outcome.envelope_id, "original-envelope");
    }

    #[tokio::test]
    async fn backpressure_failure_after_first_byte_is_unknown() {
        let (outcome, bytes) = backpressure_case("none", true).await;
        assert_eq!(bytes, b"o");
        assert_eq!(outcome.delivery, Delivery::UnknownDelivery);
        assert_eq!(outcome.envelope_id, "original-envelope");
    }

    /// C03 首字节竞争回归（writer 层）：首字节已经真实写出后，即使暂停复核
    /// 随后生效，本次尝试也已越过保守投递边界——必须仍按 `UnknownDelivery`
    /// 收尾，**不得**改判为零写 `NotSent`/回队。防的是「在部分写之后重跑资格
    /// 复核并返回 NotSent」这类错误修复：仅未写出任何字节时才允许零写。
    struct OneByteThenErrorWriter {
        wrote_first: bool,
        bytes: Arc<std::sync::Mutex<Vec<u8>>>,
        first_byte: Arc<tokio::sync::Notify>,
        rest_entered: Arc<tokio::sync::Notify>,
        rest_waker: Arc<std::sync::Mutex<Option<std::task::Waker>>>,
        released: Arc<AtomicBool>,
    }

    impl tokio::io::AsyncWrite for OneByteThenErrorWriter {
        fn poll_write(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
            buf: &[u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            if !self.wrote_first {
                let n = buf.len().min(1);
                assert!(n > 0, "测试帧不得为空");
                self.bytes.lock().unwrap().extend_from_slice(&buf[..n]);
                self.wrote_first = true;
                self.first_byte.notify_one();
                return std::task::Poll::Ready(Ok(n));
            }
            if !self.released.load(Ordering::SeqCst) {
                *self.rest_waker.lock().unwrap() = Some(cx.waker().clone());
                self.rest_entered.notify_one();
                return std::task::Poll::Pending;
            }
            std::task::Poll::Ready(Err(std::io::Error::other(
                "test write failure after first byte",
            )))
        }

        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }

        fn poll_shutdown(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn pause_after_first_byte_stays_unknown_not_zero_write() {
        let (shared, _) = test_shared();
        let (main_tx, main_rx) = mpsc::channel(4);
        let (_disc_tx, disc_rx) = mpsc::channel(4);
        let paused = Arc::new(AtomicBool::new(false));
        let check_paused = paused.clone();
        let interaction_recheck = Arc::new(move || {
            check_paused
                .load(Ordering::SeqCst)
                .then(|| "queue_paused".to_string())
        });
        let bytes = Arc::new(std::sync::Mutex::new(Vec::new()));
        let first_byte = Arc::new(tokio::sync::Notify::new());
        let rest_entered = Arc::new(tokio::sync::Notify::new());
        let rest_waker = Arc::new(std::sync::Mutex::new(None));
        let released = Arc::new(AtomicBool::new(false));
        let (tx, rx) = oneshot::channel();
        shared.pending.lock().await.insert(
            "one-byte".into(),
            PendingRpc {
                method: "test".into(),
                tx,
            },
        );
        let frame = b"one-byte-frame".to_vec();
        assert!(shared.budget.try_reserve(frame.len()));
        main_tx
            .send(FrameCmd {
                envelope_id: "one-byte".into(),
                frame,
                validity: None,
                action_id: None,
                compat_licensed: false,
                interaction_recheck: Some(interaction_recheck),
                async_write_recheck: None,
                first_write_deadline: None,
                frame_deadline: None,
                admission: None,
                auto_relay_first_poll: None,
                #[cfg(all(windows, feature = "codex-ordinary-native"))]
                stop_first_poll: None,
                relay_write_boundary: None,
                write_sealed: false,
            })
            .await
            .unwrap();
        let writer = OneByteThenErrorWriter {
            wrote_first: false,
            bytes: bytes.clone(),
            first_byte: first_byte.clone(),
            rest_entered: rest_entered.clone(),
            rest_waker: rest_waker.clone(),
            released: released.clone(),
        };
        let task = tokio::spawn(writer_task(writer, shared.clone(), main_rx, disc_rx));
        tokio::time::timeout(Duration::from_secs(2), first_byte.notified())
            .await
            .expect("首字节必须已写出");
        tokio::time::timeout(Duration::from_secs(2), rest_entered.notified())
            .await
            .expect("余段写入必须停在首字节之后");
        assert_eq!(bytes.lock().unwrap().as_slice(), b"o");

        // 首字节已越过保守边界：此刻暂停生效也不能把结果改判为零写。
        paused.store(true, Ordering::SeqCst);
        released.store(true, Ordering::SeqCst);
        if let Some(waker) = rest_waker.lock().unwrap().take() {
            waker.wake();
        }
        let outcome = tokio::time::timeout(Duration::from_secs(2), rx)
            .await
            .expect("writer 必须完成")
            .unwrap();
        assert_eq!(outcome.delivery, Delivery::UnknownDelivery);
        assert_eq!(outcome.reason_code.as_deref(), Some("write_failed"));
        assert_eq!(outcome.envelope_id, "one-byte");
        assert_eq!(
            bytes.lock().unwrap().as_slice(),
            b"o",
            "首字节已写出后不得改判为零写"
        );
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap();
    }

    /// 缺陷3回归：broadcast 入队失败（Closed）必须退回预留字节——原实现直接
    /// 返回 Err，每次失败泄漏一帧预算，1MiB outbound 预算慢性耗尽后整条
    /// 连接瘫痪（不关闭、不触发重连）。
    #[tokio::test]
    async fn broadcast_enqueue_failure_releases_budget() {
        let (shared, main_tx) = test_shared();
        let handle = ConnectionHandle {
            shared: shared.clone(),
            main_tx,
            disc_tx: mpsc::channel(1).0,
        };

        let params = serde_json::json!({ "blob": "x".repeat(4096) });
        let result = handle
            .broadcast("thread-stream-following-changed", 1, params)
            .await;
        assert!(result.is_err(), "接收端已关：broadcast 必须报错");

        // 预算必须全额退回：失败后仍能一次性预留整段 OUTBOUND_BYTES
        assert!(
            shared.budget.try_reserve(OUTBOUND_BYTES),
            "入队失败的帧必须退回字节预算（否则 outbound 慢性耗尽）"
        );
    }

    /// 缺陷3回归：initialize 握手入队失败必须退回握手帧全额预留
    /// （原 release(0) 等于不退）；同时 pending 表不留残条、init sender
    /// 已收尾（等待者可唤醒）。
    #[tokio::test]
    async fn handshake_enqueue_failure_releases_budget() {
        let (shared, main_tx) = test_shared();
        let handle = ConnectionHandle {
            shared: shared.clone(),
            main_tx,
            disc_tx: mpsc::channel(1).0,
        };

        initialize_handshake(handle, shared.clone()).await;

        assert!(
            shared.budget.try_reserve(OUTBOUND_BYTES),
            "握手入队失败必须退回全额预留（原 release(0) 泄漏握手帧）"
        );
        assert!(
            shared.pending.try_lock().unwrap().is_empty(),
            "失败路径不得在 pending 表留残条"
        );
        assert!(
            shared.init_tx.lock().unwrap().is_none(),
            "握手不可恢复失败后 init sender 必须已收尾（等待者可唤醒）"
        );
    }

    /// T0 回归：router 级错误响应**不带 `method`**（Windows 4894 实测
    /// `{"type":"response","requestId":…,"resultType":"error","error":"no-client-found"}`）。
    /// requestId 命中且 method 缺省 → 必须按该 pending 完成（Rejected），不得扔回
    /// pending 等到 15s RPC 超时。
    #[tokio::test]
    async fn method_less_error_response_completes_pending() {
        let (shared, _main_tx) = test_shared();
        let envelope = "env-methodless";
        let (tx, mut rx) = oneshot::channel();
        shared.pending.lock().await.insert(
            envelope.to_string(),
            PendingRpc {
                method: "thread-owner-discovery".into(),
                tx,
            },
        );

        handle_response(
            &shared,
            envelope.to_string(),
            serde_json::json!({
                "type": "response",
                "requestId": envelope,
                "resultType": "error",
                "error": "no-client-found",
            }),
        )
        .await;

        let outcome = rx
            .try_recv()
            .expect("method 缺省的错误回执必须完成 pending（不能卡到 15s 超时）");
        assert_eq!(outcome.delivery, Delivery::Rejected);
        assert_eq!(
            outcome.result,
            Some(serde_json::json!("no-client-found")),
            "error 字段原样交给上层归因（no-client-found ≠ 协议失败）"
        );
        assert_eq!(outcome.envelope_id, envelope);
        assert!(
            shared.pending.lock().await.is_empty(),
            "完成的 pending 必须从表中移除"
        );
    }

    /// T0 回归：响应携带 method 但与 pending 不一致 → 放回等待（超时兜底），
    /// 不得误完成别的 RPC。
    #[tokio::test]
    async fn method_mismatch_keeps_pending() {
        let (shared, _main_tx) = test_shared();
        let envelope = "env-mismatch";
        let (tx, mut rx) = oneshot::channel();
        shared.pending.lock().await.insert(
            envelope.to_string(),
            PendingRpc {
                method: "thread-follower-start-turn".into(),
                tx,
            },
        );

        handle_response(
            &shared,
            envelope.to_string(),
            serde_json::json!({
                "type": "response",
                "requestId": envelope,
                "resultType": "success",
                "method": "thread-owner-discovery",
                "result": {},
            }),
        )
        .await;

        assert!(
            matches!(rx.try_recv(), Err(oneshot::error::TryRecvError::Empty)),
            "方法不一致的响应不得完成 pending"
        );
        assert_eq!(
            shared
                .pending
                .lock()
                .await
                .get(envelope)
                .map(|p| p.method.as_str()),
            Some("thread-follower-start-turn"),
            "方法不一致的响应必须放回等待"
        );
    }
}
