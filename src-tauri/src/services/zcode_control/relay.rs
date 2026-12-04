//! ZCode 官方 relay terminal 的单连接生命周期（生产计划 T1.2）。
//!
//! # 合同（证据 E1：`relayAuth.ts`／`auth-check.ts`；合同 `auth`/`route` 段；决策 §6.9／§8.10）
//!
//! - **单连接、单 owner**：同一 `device_sid`/role 只允许一条 terminal socket。本模块没有
//!   自动重连/退避路径：KICKED、认证失败、路由窗超时、心跳超时、网络掉线全部终态收口。
//! - **每次连接现取 token**：`connect` 每次都向 [`AuthService::terminal_token`] 申请新的
//!   一次性 relay token（不缓存）；token 只出现在 WS 升级 URL 的 `token` 查询参数里，
//!   不落内存字段、不进日志/错误/事件。
//! - **生产端点固定**：`wss://zcode.z.ai/api/v1/remote/ws2?token=<token>&mid=<mid>`；
//!   `mid` 仅在已保存链接的 `mid` trim 非空时附加（官方条件性）。测试端点注入
//!   （[`RelayClient::with_endpoint`]）不注册任何配置/IPC 入口。
//! - **握手**：`auth_init{device_sid,meta{platform,version,name},client_ts}` →
//!   `auth_ack{device_sid,pair_status:waiting|matched}`；`auth_ack` 必须回显同一
//!   `device_sid`，否则连接立即拒绝且**零后续帧**。`client_ts` 是 epoch **秒**（官方单位，
//!   不是 Tuvis DTO 的毫秒）。
//! - **waiting 不是人工批准**：`waiting` 是合法配对前态（设备不可路由/离线），唯一已配对
//!   状态是 `matched`；`waiting` 在 Tuvis 侧映射为 [`ConnectionState::Connecting`]。
//! - **30s 路由窗**：`auth_ack(waiting)` 后 30s 内未 `matched` → 终态 `offline`，零重连。
//! - **心跳**：`pair_status_query{client_ts}` 基础间隔 5,000ms ± 1,000ms jitter；每次
//!   `auth_ack`/`pair_status_ack` 重置 15,000ms 看门狗，15s 无 ack → `offline` 并断连接。
//!   断开/KICKED/任何终态都取消计时器，零自动重连（依据固定源码 `heartbeat.ts` 与
//!   `heartbeatTiming.ts`；本模块是长驻连接，不以「短时探针无心跳」冒充可用）。
//! - **数据面门禁**：`matched` 之前不发送任何 `data` 帧；[`RelayClient::send_data`] 在未
//!   配对时返回错误且**写零帧**。收帧只在已配对时上报 [`RelayEvent::Data`]。
//! - **入站上限**：单条 WS 消息超过 1,048,576 字节时在 JSON 解析前拒绝（冻结码
//!   `unsupported_protocol`）并关闭连接，绝不上报 `Data`。
//! - **错误卫生**：WS/HTTP 原始错误可能含 URL/token；一律丢弃原文，只映射 [`codes`] 的
//!   冻结码。SID/MID/token/上游文案不进入错误、`Debug` 或事件。
//! - **代际**：显式连接/断开推进 `generation`；迟到的 token 结果、WS 握手结果与旧帧一律
//!   丢弃（不回退状态、不开第二条 socket）。写 `data` 帧前还会复核捕获的代际与配对态。
//! - **换目标必须显式断开**：已有活连接（connecting/paired）时 [`RelayClient::connect`]
//!   只对**同一目标**（`sid` + `mid`；`label` 仅显示）幂等；目标不同返回冻结码 `conflict`
//!   且零新 socket，调用方必须先 `disconnect()`（T7.1 的 `config_changed` 即「先断开再连接」）。
//!
//! # 并发
//!
//! `connect` 用一把异步单飞锁串行化「开始新连接」，且 WS 升级 + `auth_init`→`auth_ack`
//! 共用 15s 总预算。`disconnect` 不等待该锁，已登记活连接时**有界等待连接任务收尸**
//! （生产 15s）后才返回：保证紧随的 `connect` 不会与尚未关闭的旧 socket 重叠而被官方
//! KICK；若 `live` 尚未登记（仍停在 WS 升级前的握手），断开立即返回。注意 actor 收尸
//! 等待有界（15s），但终态事件发送本身没有超时（见下），因此 `disconnect` 的总耗时
//! 仍可能超过该窗。
//! 连接任务独占 socket（split 成 sink/source），`send_data` 只经有界命令通道投递，绝不并发
//! 写 socket。
//!
//! 事件通道是**有界**的，但 State 与 Data 的溢出语义不同：
//! - **State（终态-critical）**：先 `try_send`，队列满时**无超时**地 `send().await`
//!   等待消费端，绝不静默丢弃——终态丢失会让 Hub 永远停在 `paired`。代价如实计入：
//!   等待期间 `emit_lock` 被持有，同一连接的 Data 与心跳状态发送一并阻塞；`connect`
//!   可能在单飞锁内等待消费端，`disconnect` 也可能等待任意久（无超时兜底，终态不丢是
//!   有意取舍）。
//! - **Data（非阻塞）**：保持 `try_send`，队列满时**置位 [`RelayLag`] 并唤醒**消费方，
//!   然后丢弃该帧（绝不阻塞 actor）；消费方据 lag 显式作废投影并重 GET，绝不只读旧缓存。

use std::str::FromStr;
#[cfg(test)]
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::{Sink as _, SinkExt, StreamExt};
use hyper_util::client::proxy::matcher::Matcher;
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot, Notify};
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;

use super::auth::AuthService;
use super::config::validate_official_url;
use super::types::{
    codes, ConnectionState, ConnectionView, QualificationOutcome, RelaySink, WriteQualification,
    WriteReceipt, ZResult, ZcodeError,
};

/// 官方 relay WebSocket 路径（固定源码 `shared/web-remote-relay/contract.ts:102`）。
pub const OFFICIAL_RELAY_WS_PATH: &str = "/api/v1/remote/ws2";
/// 官方 relay WebSocket origin（生产固定值，无配置/IPC 入口；https origin 的 wss 对应）。
pub const OFFICIAL_RELAY_WS_ORIGIN: &str = "wss://zcode.z.ai";
/// 入站帧上限：超过 1,048,576 字节的 WS 消息在 JSON 解析前拒绝（`unsupported_protocol`）。
const MAX_INBOUND_FRAME_BYTES: usize = 1_048_576;

/// 官方 relay 升级后的客户端流（ws/wss 统一为 `MaybeTlsStream`）。
type WsStream =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;
/// 连接任务独占的写半边。
type WsSink = futures::stream::SplitSink<WsStream, Message>;
/// 连接任务独占的读半边。
type WsSource = futures::stream::SplitStream<WsStream>;

/// 从**已保存的官方链接**解析出的连接目标（唯一生产来源，不接受手机自报）。
///
/// 不实现 `Debug`/`Serialize`：`sid`/`mid` 只是定位信息，不写日志、不下发手机。
#[derive(Clone, PartialEq, Eq)]
pub struct DeviceRoute {
    /// 官方链接 `sid` 参数（`auth_init` 的 `device_sid`）。
    pub sid: String,
    /// 官方链接 `mid` 参数（条件性路由；缺失时连接仍可建立但通常保持 `waiting`）。
    pub mid: Option<String>,
    /// 官方链接 `name` 参数（仅供显示，不参与绑定）。
    pub label: Option<String>,
}

impl DeviceRoute {
    /// 从已保存的官方链接解析目标；格式不合法/缺少 `sid` → `needs_config`。
    ///
    /// 只接受与 A4 相同的官方链接格式（`https` + `zcode.z.ai` + `/remote/vN` + 唯一非空
    /// `sid`）；`mid`/`name` 为空白时按缺失处理（官方 `deviceMid?.trim()` 语义）。
    pub fn from_saved_url(url: &str) -> ZResult<Self> {
        let normalized =
            validate_official_url(url).map_err(|_| ZcodeError::of(codes::NEEDS_CONFIG))?;
        let Some(normalized) = normalized else {
            return Err(ZcodeError::of(codes::NEEDS_CONFIG));
        };
        let parsed =
            reqwest::Url::parse(&normalized).map_err(|_| ZcodeError::of(codes::NEEDS_CONFIG))?;
        let mut sid: Option<String> = None;
        let mut mid: Option<String> = None;
        let mut label: Option<String> = None;
        for (key, value) in parsed.query_pairs() {
            match key.as_ref() {
                "sid" => sid = Some(value.into_owned()),
                "mid" => mid = Some(value.into_owned()),
                "name" => label = Some(value.into_owned()),
                _ => {}
            }
        }
        let sid = sid
            .filter(|sid| !sid.trim().is_empty())
            .ok_or_else(|| ZcodeError::of(codes::NEEDS_CONFIG))?;
        Ok(Self {
            sid,
            mid: mid.filter(|mid| !mid.trim().is_empty()),
            label: label.filter(|label| !label.trim().is_empty()),
        })
    }

    /// 是否为同一连接目标：只比较 `sid` + `mid`（`mid` 空白按缺失），`label` 仅显示不参与。
    fn same_target(&self, other: &Self) -> bool {
        fn normalized_mid(target: &DeviceRoute) -> Option<&str> {
            target
                .mid
                .as_deref()
                .map(str::trim)
                .filter(|mid| !mid.is_empty())
        }
        self.sid == other.sid && normalized_mid(self) == normalized_mid(other)
    }
}

/// relay 事件（Hub 的唯一输入口；绝无 JWT/token/URL）。
pub enum RelayEvent {
    /// 已配对的 `data` 帧 payload（官方 `{type:"data",payload}` 的 `payload`）。
    Data(Value),
    /// 连接状态变化（携带 generation，消费方必须丢弃旧代际事件）。
    State(ConnectionView),
}

/// Data 事件溢出信号（可克隆，跨任务共享；不含任何 payload）。
///
/// Data 走 `try_send` 绝不阻塞 actor；队列满时 [`RelayClient`] 只置位本信号并唤醒
/// 消费方。消费方（Hub 事件泵）必须把它当作**投影失效**：作废旧桥投影、把已发布视图
/// 降级为 `ready=false`，下一次 GET 重新 bind/现读，绝不把旧缓存继续当权威。
#[derive(Clone, Default)]
pub struct RelayLag {
    dirty: Arc<std::sync::atomic::AtomicU64>,
    cleared: Arc<std::sync::atomic::AtomicU64>,
    notify: Arc<Notify>,
}

impl RelayLag {
    /// 新建（未溢出）观察口。
    pub fn new() -> Self {
        Self::default()
    }

    /// 置位溢出标记并唤醒等待方（只唤醒当前已注册的等待者）。
    pub fn set(&self) {
        self.dirty.fetch_add(1, Ordering::SeqCst);
        self.notify.notify_waiters();
        // 再留一枚 permit：若等待者在 `notify_waiters` 之后才注册，下一次
        // `changed()` 会立即返回，避免丢唤醒。
        self.notify.notify_one();
    }

    /// 读取尚未由投影作废覆盖的溢出代数，不在读取时开闸。
    pub fn pending_epoch(&self) -> Option<u64> {
        let cleared = self.cleared.load(Ordering::SeqCst);
        let dirty = self.dirty.load(Ordering::SeqCst);
        (dirty > cleared).then_some(dirty)
    }

    /// 仅在相应代数之后的投影作废完成时确认。
    pub fn mark_invalidated(&self, epoch: u64) {
        let bounded = epoch.min(self.dirty.load(Ordering::SeqCst));
        self.cleared.fetch_max(bounded, Ordering::SeqCst);
    }

    /// 等待尚未处理的溢出，先注册再检查以免丢唤醒。
    pub async fn changed(&self) {
        let notified = self.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if self.pending_epoch().is_none() {
            notified.await;
        }
    }

    #[cfg(test)]
    fn take(&self) -> bool {
        if let Some(epoch) = self.pending_epoch() {
            self.mark_invalidated(epoch);
            true
        } else {
            false
        }
    }
}

/// 连接任务命令（唯一写 socket 的路径；有界通道，不在状态锁内 await 网络）。
enum Command {
    SendData {
        /// `send_data` 捕获的代际；actor 写帧前必须与当前代际复核。
        generation: u64,
        payload: Value,
        /// **C01 / R04**：旧式无参写前复核（仅测试假体/兼容路径携带）。
        /// 在 `poll_ready` 成功之后、`start_send` 之前执行；返回 `Some(reason)`
        /// = 拒绝写出（确证零帧）。
        pre_write_recheck: Option<std::sync::Arc<dyn Fn() -> Option<&'static str> + Send + Sync>>,
        /// **C-2**：桥级资格提交（生产写路径）。实现方在自身资格锁存活期间
        /// 调用 `accept`，把最终复核与 `start_send` 做成一次不可分割的提交。
        pre_write_qualification: Option<std::sync::Arc<dyn WriteQualification>>,
        /// 信封 id：写前拒绝时登记到 `refused_envelopes`，供桥判定「确证零写」。
        envelope_id: Option<String>,
        reply: oneshot::Sender<WriteReceipt>,
    },
}

/// 握手结果（`connect` 等它返回）。
enum HandshakeOutcome {
    Established(ConnectionView),
    Failed(ZcodeError),
}

/// 生产时序（可测试注入；默认值全部来自官方源码）。
#[derive(Debug, Clone, Copy)]
struct RelayTiming {
    /// `pair_status_query` 基础间隔：5,000ms。
    heartbeat_interval: Duration,
    /// 心跳 jitter：±1,000ms。
    heartbeat_jitter: Duration,
    /// `auth_ack`/`pair_status_ack` 看门狗：15,000ms。
    ack_timeout: Duration,
    /// `waiting` 路由窗：30,000ms。
    pair_window: Duration,
    /// WS 升级 + auth_init→auth_ack 的连接总预算（生产 15s；测试可缩短）。
    connect_timeout: Duration,
    /// `disconnect` 等待 actor 收尸（旧 socket 关闭）的上界（生产 15s；测试可缩短）。
    shutdown_wait: Duration,
    /// 单帧写 socket 的上限（生产 10s；半开连接 → 离线终态，绝不无限挂起 actor）。
    send_timeout: Duration,
}

impl RelayTiming {
    /// 官方默认时序。
    const fn official() -> Self {
        Self {
            heartbeat_interval: Duration::from_millis(5_000),
            heartbeat_jitter: Duration::from_millis(1_000),
            ack_timeout: Duration::from_millis(15_000),
            pair_window: Duration::from_secs(30),
            connect_timeout: Duration::from_millis(15_000),
            shutdown_wait: Duration::from_millis(15_000),
            send_timeout: Duration::from_secs(10),
        }
    }
}

/// 单 relay 连接的客户端（进程内单实例；跨任务共享）。
///
/// 生产构造只有 [`RelayClient::new`]（固定官方端点）；[`RelayClient::with_endpoint`] 仅
/// 测试可见，不注册配置/IPC。
pub struct RelayClient {
    shared: Arc<Shared>,
}

/// 跨连接共享的可见状态（事件通道、端点、当前视图）。
struct Shared {
    auth: Arc<AuthService>,
    events: mpsc::Sender<RelayEvent>,
    /// Data 溢出信号（State 溢出走背压，不置位）。
    lag: RelayLag,
    /// **C01 / R04**：已交给事件泵、但 Hub **尚未应用**的入站 `data` 帧计数。
    ///
    /// 连接任务把入站帧 `try_send` 进事件泵后即可处理下一条 `SendData`；此时帧
    /// 还在队列里、桥投影尚未包含该增量。写帧复核要求此计数为 0（保守拒发）。
    pending_inbound: Arc<std::sync::atomic::AtomicUsize>,
    /// **C01 / R04（第 7 轮复审 Blocker 2）**：写出前被复核拒绝的帧的**信封 id**。
    ///
    /// 为什么需要它：同步入队 API（`try_send_data_sync*`）在 bridge 状态锁内被调用，
    /// 不能 await 回执，所以「写前拒绝」只能表现为「入队成功但 ACK 超时」。
    /// 调用方（桥）在 ACK 超时时查这个集合：命中即说明**确证零写**，而不是
    /// 「可能已写出」。集合只保留最近若干条，避免无界增长。
    refused_envelopes: Arc<std::sync::Mutex<std::collections::VecDeque<String>>>,
    /// **C01 / R04**：被「写出前复核」拒绝、因而**未真正写出**的出站帧数。
    ///
    /// 这类帧在编码时已消耗 `seq`/`messageSeq`，而对端强制 `seq == previous + 1`；
    /// 桥在下一次编码时按这个欠账回退起始序号，保持序列连续。
    skipped_outbound: Arc<std::sync::atomic::AtomicUsize>,
    ws_origin: String,
    timing: RelayTiming,
    /// **C-2**：受控传输测试缝（生产恒 `None`，见 [`WriteControl`]）。
    ///
    /// 不是「另一个慢 sink」：writer 仍走生产 `poll_ready`/`start_send` 路径，
    /// 本缝只在真实 sink 的 `poll_ready` 之前把写冻结在「已入队、尚未接纳」，
    /// 让测试能在该窗口内触发 disconnect/Stop/桥失效。
    #[cfg(test)]
    write_control: Mutex<Option<Arc<WriteControl>>>,
    state: Mutex<InnerState>,
    /// 单飞锁：同一时刻只允许一个「开始新连接」流程（含 token 与 WS 升级）。
    connect_lock: tokio::sync::Mutex<()>,
    /// 状态事件排序锁：状态更新与事件发送在它下面线性化，避免旧代际事件后到覆盖新状态。
    emit_lock: tokio::sync::Mutex<()>,
    /// 测试观测：已退出的 connection actor 数（`disconnect` 收尸断言用）。
    #[cfg(test)]
    actor_exits: AtomicUsize,
}

struct InnerState {
    /// 显式连接/断开推进；迟到结果依此丢弃。
    generation: u64,
    view: ConnectionView,
    live: Option<Arc<LiveConnection>>,
    /// 当前（或最近一次）连接目标；只在 `live` 存在时参与「换目标」判定。
    route: Option<DeviceRoute>,
}

/// 当前活连接的写入口与取消开关（只在代际匹配时存在）。
struct LiveConnection {
    /// 唯一的「已配对」标志；数据写入门禁在 actor 内再次复核。
    paired: Arc<AtomicBool>,
    commands: mpsc::Sender<Command>,
    shutdown: Mutex<Option<oneshot::Sender<()>>>,
    /// actor 已退出（socket 已关闭）信号；`disconnect` 有界等待它。
    closed: tokio::sync::watch::Receiver<bool>,
}

impl LiveConnection {
    /// 通知连接任务退出（可为重复调用；不阻塞、不需要异步锁）。
    fn signal_shutdown(&self) {
        let sender = self
            .shutdown
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(sender) = sender {
            let _ = sender.send(());
        }
    }

    /// 有界等待 actor 退出（旧 socket 已关闭）；超时返回 `false`（不得无限拖住断开）。
    async fn wait_closed(&self, timeout: Duration) -> bool {
        let mut closed = self.closed.clone();
        if *closed.borrow_and_update() {
            return true;
        }
        match tokio::time::timeout(timeout, closed.changed()).await {
            Ok(Ok(())) => true,
            // 发送端被丢弃同样代表 actor 已不在。
            Ok(Err(_)) => true,
            Err(_) => false,
        }
    }
}

/// actor 退出信号（Drop 保证所有 return/panic 路径都通知等待方）。
struct ClosedSignal(tokio::sync::watch::Sender<bool>);

impl Drop for ClosedSignal {
    fn drop(&mut self) {
        let _ = self.0.send(true);
    }
}

/// 连接任务（独占 socket 的 sink/source 与全部计时器）。
struct ConnectionTask {
    shared: Arc<Shared>,
    sink: WsSink,
    source: WsSource,
    device: DeviceRoute,
    generation: u64,
    paired: Arc<AtomicBool>,
    commands: mpsc::Receiver<Command>,
    shutdown: oneshot::Receiver<()>,
    handshake: Option<oneshot::Sender<HandshakeOutcome>>,
    /// actor 退出信号：`disconnect` 等它落地后才返回（旧 socket 已关闭）。
    closed: Option<tokio::sync::watch::Sender<bool>>,
    /// 写失败后 actor 已进入终态（`run_connection` 收尸退出）。
    terminal: bool,
}

/// 连接任务内的握手/心跳计时状态。
struct SessionState {
    authenticated: bool,
    matched: bool,
    auth_deadline: Option<Instant>,
    pair_deadline: Option<Instant>,
    heartbeat_due: Option<Instant>,
    ack_deadline: Option<Instant>,
}

impl ConnectionTask {
    /// 同步兜底：尽力结算已入队但尚未执行的命令。
    /// 未入队的许可与已取出的命令仍可能只能按未知处理。
    fn drain_unstarted_commands(&mut self) {
        self.commands.close();
        while let Ok(Command::SendData { reply, .. }) = self.commands.try_recv() {
            // 未启动的写：确证零接纳。
            let _ = reply.send(WriteReceipt::not_accepted(ZcodeError::of(codes::NOT_READY)));
        }
    }

    async fn settle_unstarted_commands(&mut self) {
        self.commands.close();
        // close 后已有的发送许可仍可入队；等许可释放后才确认队列完全排空。
        while let Some(Command::SendData { reply, .. }) = self.commands.recv().await {
            let _ = reply.send(WriteReceipt::not_accepted(ZcodeError::of(codes::NOT_READY)));
        }
    }
}

impl Drop for ConnectionTask {
    fn drop(&mut self) {
        // 异常退出时尽力结算已入队命令；无法证明的写出状态保留为未知。
        self.drain_unstarted_commands();
    }
}

/// 测试观测：actor 退出（所有 return 路径，含 panic 展开）时计数。
#[cfg(test)]
struct ActorExitGuard(Arc<Shared>);

#[cfg(test)]
impl Drop for ActorExitGuard {
    fn drop(&mut self) {
        self.0.actor_exits.fetch_add(1, Ordering::SeqCst);
    }
}

/// **C-2 受控传输测试缝**（生产不构造；`#[doc(hidden)]` setter 同 codex
/// `set_write_guard_gate` 的注参纪律）。
///
/// 它包装的是**生产 writer 自己的本次写**，不是替代 sink：
/// - 闸门关闭期间，`send_data_frame` 的 `poll_ready` 返回 `Pending`（真实
///   `WsSink` 尚未被问过），写停在「已入队、尚未接纳」；
/// - `start_send` 计数在 writer 真正把帧交给 transport sink 的同一点递增，
///   因此「资格失效 → 零接纳」与「健康 → 恰一帧」是同一处的观测。
#[cfg(test)]
pub(crate) struct WriteControl {
    gate: Mutex<WriteGate>,
    /// 已停在闸门的 writer 次数（每次关闭最多记一次；测试轮询替代固定睡眠）。
    blocked: AtomicUsize,
    /// 已交给 transport sink（`start_send` 成功）的帧数 = 首次接纳次数。
    accepted: AtomicUsize,
}

#[cfg(test)]
struct WriteGate {
    open: bool,
    waker: Option<std::task::Waker>,
    /// 本次关闭是否已记过一次 `blocked`。
    counted: bool,
}

#[cfg(test)]
impl WriteControl {
    /// 以「关闭」状态注入：下一次写会停在首次接纳之前。
    pub(crate) fn closed() -> Self {
        Self {
            gate: Mutex::new(WriteGate {
                open: false,
                waker: None,
                counted: false,
            }),
            blocked: AtomicUsize::new(0),
            accepted: AtomicUsize::new(0),
        }
    }

    /// 以「放行」状态注入：仍统计真正接纳的帧数（健康路径/接纳后失败用例）。
    pub(crate) fn open() -> Self {
        let control = Self::closed();
        control.release();
        control
    }

    /// 重新关闭闸门（同一测试内做第二段冻结）。
    pub(crate) fn close(&self) {
        let mut gate = self
            .gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        gate.open = false;
        gate.waker = None;
        gate.counted = false;
    }

    /// 放行：唤醒停在 `poll_ready` 的 writer，此后不再拦截。
    pub(crate) fn release(&self) {
        let waker = {
            let mut gate = self
                .gate
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            gate.open = true;
            gate.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    /// 已停在闸门的 writer 次数（关闭期间首轮 poll 记一次）。
    pub(crate) fn blocked(&self) -> usize {
        self.blocked.load(Ordering::SeqCst)
    }

    /// 已真正交给 transport sink 的帧数（= 首次接纳次数，测试观测用）。
    pub(crate) fn accepted(&self) -> usize {
        self.accepted.load(Ordering::SeqCst)
    }

    /// `poll_ready` 前咨询：`true` = 放行到真实 sink；`false` = 本次仍未接纳。
    fn poll_open(&self, cx: &mut std::task::Context<'_>) -> bool {
        let mut gate = self
            .gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if gate.open {
            return true;
        }
        if !gate.counted {
            gate.counted = true;
            self.blocked.fetch_add(1, Ordering::SeqCst);
        }
        gate.waker = Some(cx.waker().clone());
        false
    }
}

impl RelayClient {
    /// 生产工厂：固定 `wss://zcode.z.ai`，不读取任何配置。
    pub fn new(auth: Arc<AuthService>, events: mpsc::Sender<RelayEvent>) -> Self {
        Self::with_parts(
            auth,
            events,
            OFFICIAL_RELAY_WS_ORIGIN.to_owned(),
            RelayTiming::official(),
        )
    }

    /// 测试专用端点注入（生产不得调用；不注册任何配置/IPC 入口）。
    #[cfg(test)]
    pub fn with_endpoint(
        auth: Arc<AuthService>,
        events: mpsc::Sender<RelayEvent>,
        ws_origin: String,
    ) -> Self {
        Self::with_parts(auth, events, ws_origin, RelayTiming::official())
    }

    /// 测试专用时序注入（心跳/路由窗/看门狗缩短，测试不真等 15s/30s）。
    #[cfg(test)]
    fn with_endpoint_timing(
        auth: Arc<AuthService>,
        events: mpsc::Sender<RelayEvent>,
        ws_origin: String,
        timing: RelayTiming,
    ) -> Self {
        Self::with_parts(auth, events, ws_origin, timing)
    }

    fn with_parts(
        auth: Arc<AuthService>,
        events: mpsc::Sender<RelayEvent>,
        ws_origin: String,
        timing: RelayTiming,
    ) -> Self {
        Self {
            shared: Arc::new(Shared {
                auth,
                events,
                lag: RelayLag::default(),
                pending_inbound: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                skipped_outbound: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                refused_envelopes: Arc::new(std::sync::Mutex::new(
                    std::collections::VecDeque::new(),
                )),
                ws_origin,
                timing,
                #[cfg(test)]
                write_control: Mutex::new(None),
                state: Mutex::new(InnerState {
                    generation: 0,
                    view: ConnectionView {
                        state: ConnectionState::Offline,
                        generation: 0,
                        reason_code: None,
                        device_label: None,
                    },
                    live: None,
                    route: None,
                }),
                connect_lock: tokio::sync::Mutex::new(()),
                emit_lock: tokio::sync::Mutex::new(()),
                #[cfg(test)]
                actor_exits: AtomicUsize::new(0),
            }),
        }
    }

    /// Data 溢出观察口（可克隆；Hub 事件泵据此作废旧投影并唤醒重 GET）。
    pub fn lag_watcher(&self) -> RelayLag {
        self.shared.lag.clone()
    }

    /// 建立单条 relay 连接（先取新 token，再走官方握手）。
    ///
    /// - 已有活连接（`connecting`/`paired`）且目标是**同一设备**（`sid` + `mid` 相同；
    ///   `label` 仅显示）时是幂等的：返回当前视图，不取 token、不开第二条 socket
    ///   （同 role 第二条 terminal socket 会被官方相互踢掉）。
    /// - 已有活连接但目标不同：返回冻结码 `conflict`，零新 socket、零新 token，旧连接原样
    ///   保留。换/删链接、登出等配置变更必须先 `disconnect()`（T7.1 的 `config_changed`
    ///   即「先推进代际并断开，再连接新目标」），本模块不订阅 auth 事件。
    /// - 返回 `Ok(Connecting)` 表示 `auth_ack(waiting)`（合法配对前态），连接保持并继续
    ///   心跳等待 `matched`；`Ok(Paired)` 表示已配对。
    /// - `Err(code)` 表示 token/网络/协议失败；对应状态已通过 [`RelayEvent::State`] 上报。
    /// - 迟到的 token/握手结果（代际已变）返回 `stale_generation`，绝不回退状态。
    /// - WS 升级 + `auth_init`→`auth_ack` 共用 `connect_timeout` 总预算（生产 15s），
    ///   失败按 `offline` 终态收口并等旧 socket 关闭，绝不悬在 `connecting`。
    pub async fn connect(&self, device: DeviceRoute) -> ZResult<ConnectionView> {
        if device.sid.trim().is_empty() {
            return Err(ZcodeError::of(codes::NEEDS_CONFIG));
        }
        // 单飞：并发 connect 只允许一个真正开始新连接；等待者随后复用活连接。
        let _single_flight = self.shared.connect_lock.lock().await;

        {
            let inner = self.shared.lock();
            if inner.live.is_some()
                && matches!(
                    inner.view.state,
                    ConnectionState::Connecting | ConnectionState::Paired
                )
            {
                // 换目标不得静默复用旧 socket：必须显式 disconnect 后再连。
                let different_target = inner
                    .route
                    .as_ref()
                    .is_some_and(|current| !current.same_target(&device));
                if different_target {
                    return Err(ZcodeError::of(codes::CONFLICT));
                }
                return Ok(inner.view.clone());
            }
        }

        let connecting = self.shared.begin_attempt(&device);
        let generation = connecting.generation;
        self.shared.announce_connecting(connecting).await;

        // 1) 每次连接现取一次性 terminal token（不缓存、用后即弃）。
        //    取 token 在升级预算之外（HTTP 超时 30s 自身有界）：预算从取到 token
        //    之后再起算——否则 token 慢一次就把升级预算吃穿，双路都拿零预算
        //    （2026-11-04 评审 P2-8）。
        let token_result = self.shared.auth.terminal_token().await;
        if !self.shared.is_current(generation) {
            return Err(ZcodeError::of(codes::STALE_GENERATION));
        }
        let token = match token_result {
            Ok(token) => token,
            Err(err) => {
                let state = state_for_code(&err.code);
                self.shared.fail_attempt(generation, state, &err.code).await;
                if !self.shared.is_current(generation) {
                    return Err(ZcodeError::of(codes::STALE_GENERATION));
                }
                return Err(err);
            }
        };

        // 2) 官方升级 URL（token 只在 URL 里，随后立即丢弃持有）。
        let url = match build_relay_url(&self.shared.ws_origin, &token.value, &device) {
            Ok(url) => url,
            Err(err) => {
                self.shared
                    .fail_attempt(generation, ConnectionState::Unknown, codes::UNKNOWN)
                    .await;
                return Err(err);
            }
        };
        drop(token);

        // 升级 + 握手共用的绝对预算；任何一步超时都按同一终态收口。
        let connect_deadline = Instant::now() + self.shared.timing.connect_timeout;

        // 3) WS 升级（有界等待；原始错误可能含 URL，一律丢弃只映射常量码）。
        //    双路兜底：直连先试但只给**总预算一半**（防直连挂起吃光预算让兜底路
        //    饿死）；传输失败（拒连/超时）且系统配置了代理 → CONNECT 隧道兜底
        //    （2026-11-04 Windows 实机取证：系统代理开着但隧道不通时直连官方可达；
        //    反向「直连不可达、代理可达」环境由同一兜底覆盖）。任一路成功即用；
        //    两路都失败 offline 收口。
        let connected = tokio::time::timeout_at(connect_deadline, async {
            let total = connect_deadline.duration_since(Instant::now());
            match tokio::time::timeout_at(
                Instant::now() + total / 2,
                tokio_tungstenite::connect_async(url.as_str()),
            )
            .await
            {
                Ok(Ok((socket, _response))) => Ok(socket),
                _ => connect_ws_via_system_proxy(&url).await,
            }
        })
        .await;
        let socket = match connected {
            Ok(Ok(socket)) => socket,
            _ => {
                self.shared
                    .fail_attempt(generation, ConnectionState::Offline, codes::OFFLINE)
                    .await;
                if !self.shared.is_current(generation) {
                    return Err(ZcodeError::of(codes::STALE_GENERATION));
                }
                return Err(ZcodeError::offline());
            }
        };
        if !self.shared.is_current(generation) {
            close_ws(socket).await;
            return Err(ZcodeError::of(codes::STALE_GENERATION));
        }

        // 4) 登记活连接并启动唯一 actor（socket 的 sink/source 都由它独占）。
        let paired = Arc::new(AtomicBool::new(false));
        let (commands, commands_rx) = mpsc::channel(8);
        let (shutdown, shutdown_rx) = oneshot::channel();
        let (closed_tx, closed_rx) = tokio::sync::watch::channel(false);
        let live = Arc::new(LiveConnection {
            paired: paired.clone(),
            commands,
            shutdown: Mutex::new(Some(shutdown)),
            closed: closed_rx,
        });
        if !self.shared.install_live(generation, live.clone()) {
            live.signal_shutdown();
            close_ws(socket).await;
            return Err(ZcodeError::of(codes::STALE_GENERATION));
        }
        let (handshake, handshake_rx) = oneshot::channel();
        let (sink, source) = socket.split();
        tokio::spawn(run_connection(ConnectionTask {
            shared: self.shared.clone(),
            sink,
            source,
            device,
            generation,
            paired,
            commands: commands_rx,
            shutdown: shutdown_rx,
            handshake: Some(handshake),
            closed: Some(closed_tx),
            terminal: false,
        }));

        // 5) 等握手结果（握手总预算与升级共用 deadline）；返回前再核一次代际。
        match tokio::time::timeout_at(connect_deadline, handshake_rx).await {
            Ok(Ok(HandshakeOutcome::Established(view))) => {
                if !self.shared.is_current(generation) {
                    return Err(ZcodeError::of(codes::STALE_GENERATION));
                }
                Ok(view)
            }
            Ok(Ok(HandshakeOutcome::Failed(err))) => {
                if !self.shared.is_current(generation) {
                    return Err(ZcodeError::of(codes::STALE_GENERATION));
                }
                Err(err)
            }
            Ok(Err(_)) => {
                if !self.shared.is_current(generation) {
                    Err(ZcodeError::of(codes::STALE_GENERATION))
                } else {
                    Err(ZcodeError::offline())
                }
            }
            Err(_) => {
                // 握手上限：先停 actor 并等它关闭旧 socket，再按 offline 终态收口，
                // 避免紧随的重连与旧 owner 重叠被官方 KICK，也避免悬在 connecting。
                let live = { self.shared.lock().live.take() };
                if let Some(live) = &live {
                    live.signal_shutdown();
                }
                self.shared
                    .fail_attempt(generation, ConnectionState::Offline, codes::OFFLINE)
                    .await;
                if let Some(live) = live {
                    let _ = live.wait_closed(self.shared.timing.shutdown_wait).await;
                }
                if !self.shared.is_current(generation) {
                    return Err(ZcodeError::of(codes::STALE_GENERATION));
                }
                Err(ZcodeError::offline())
            }
        }
    }

    /// **C01 / R04**：入站「已交给事件泵、尚未应用」的帧计数（写帧复核要求为 0）。
    ///
    /// 供 `HubBackend::pending_inbound` 取用；trait 侧另有 `has_unapplied_inbound`。
    pub fn pending_inbound_counter(&self) -> &Arc<std::sync::atomic::AtomicUsize> {
        &self.shared.pending_inbound
    }

    /// **C-2** 受控传输测试缝：注入/清除首次接纳前的冻结闸门。
    ///
    /// 生产构造从不调用（恒 `None`）；只改变「本 writer 何时询真实 sink」，
    /// 不替换判据、不替换 sink。`#[doc(hidden)]` 与 codex
    /// `set_write_guard_gate`/`set_conn_tuning` 同款受控注参纪律。
    #[cfg(test)]
    #[doc(hidden)]
    pub(crate) fn set_write_control(&self, control: Option<Arc<WriteControl>>) {
        *self
            .shared
            .write_control
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = control;
    }

    /// 发送一条 `data` 帧；仅 `matched` 后允许，未配对返回错误且不写帧。
    pub async fn send_data(&self, payload: Value) -> ZResult<()> {
        self.send_data_with_write_fact(payload, false, None).await.1
    }

    async fn send_data_with_write_fact(
        &self,
        payload: Value,
        sequenced: bool,
        expected_generation: Option<u64>,
    ) -> (bool, ZResult<()>) {
        let (live, generation) = {
            let inner = self.shared.lock();
            if expected_generation.is_some_and(|expected| expected != inner.generation) {
                return (false, Err(ZcodeError::of(codes::STALE_GENERATION)));
            }
            match &inner.live {
                Some(live)
                    if inner.view.state == ConnectionState::Paired
                        && live.paired.load(Ordering::SeqCst) =>
                {
                    (live.clone(), inner.generation)
                }
                _ => return (false, Err(ZcodeError::of(codes::NOT_READY))),
            }
        };
        let (reply, reply_rx) = oneshot::channel();
        // 有界写：排队 + 回执共享同一上限。半开/拥塞的连接任务可能长时间停在
        // socket 写上；调用方必须拿到真实的 `offline` 终态，而不是无限挂起或
        // 伪装 `not_ready`（T1.2：任何写失败都是离线终态，零自动重发）。
        let deadline = tokio::time::Instant::now() + self.shared.timing.send_timeout;
        let submitted = tokio::time::timeout_at(
            deadline,
            live.commands.send(Command::SendData {
                generation,
                payload,
                pre_write_recheck: None,
                pre_write_qualification: None,
                envelope_id: None,
                reply,
            }),
        )
        .await;
        if !matches!(submitted, Ok(Ok(()))) {
            // 命令未入队：确证零接纳。
            return (false, Err(ZcodeError::offline()));
        }
        // 调用方可先超时，但桥 actor 必须等已入队的序号结算，不能丢掉迟到的零写结论。
        let receipt = if sequenced {
            reply_rx.await.ok()
        } else {
            tokio::time::timeout_at(deadline, reply_rx)
                .await
                .ok()
                .and_then(Result::ok)
        };
        match receipt {
            // 回执自带「是否已接纳」：就绪失败不得再按 offline 冒充可能已写。
            Some(receipt) => (receipt.accepted, receipt.result),
            // actor 未在预算内回执：无法证明是否接纳，按未知保守结算。
            None => (true, Err(ZcodeError::offline())),
        }
    }

    /// 显式断开：推进 generation、取消所有计时器并关闭 socket；无自动重连。
    ///
    /// 不等待 `connect` 的单飞锁（若连接仍停在 WS 升级前的握手，`live` 尚未登记，立即返回）；
    /// 已登记活连接时**有界等待 actor 收尸**（生产 15s）后才返回，保证紧接着的 `connect`
    /// 不会与尚未关闭的旧 socket 重叠。只有状态真正变化（非 `offline`）时才发 State 事件。
    /// 注意：终态 State 发送**没有超时**——事件队列满时本调用会无期限等待消费端，
    /// 因此整体返回时间不以上述 15s 为上界（终态不丢是有意取舍）。
    pub async fn disconnect(&self) {
        // **C-2**：换代与 writer 的首次接纳共用同一把 `state` 锁，因此这里不再
        // 需要「等在途计数归零」——未接纳的写在锁内必然看到新代际并零帧返回，
        // 已接纳的写只能按未知结算（见 `send_data_frame`）。
        let _emit = self.shared.emit_lock.lock().await;
        let (previous_state, view, live) = {
            let mut inner = self.shared.lock();
            let previous_state = inner.view.state;
            inner.generation = inner.generation.wrapping_add(1);
            inner.view.state = ConnectionState::Offline;
            inner.view.reason_code = None;
            inner.view.generation = inner.generation;
            (previous_state, inner.view.clone(), inner.live.take())
        };
        if let Some(live) = &live {
            live.signal_shutdown();
        }
        if previous_state != ConnectionState::Offline {
            // 终态-critical：队列满时无超时等待消费端，绝不静默丢弃 Offline
            //（丢失终态会让 Hub 永远停在 paired；等待时间不设上界）。
            self.shared.send_state(view).await;
        }
        drop(_emit);
        if let Some(live) = live {
            let _ = live.wait_closed(self.shared.timing.shutdown_wait).await;
        }
    }

    /// 测试用当前视图（生产消费方走事件/上层 `connection()`）。
    #[cfg(test)]
    fn view(&self) -> ConnectionView {
        self.shared.current_view()
    }

    /// 测试观测：已退出的 connection actor 数。
    #[cfg(test)]
    fn actors_finished(&self) -> usize {
        self.shared.actor_exits.load(Ordering::SeqCst)
    }
}

/// 写前拒绝记账：该帧已消耗序号但不会写出。
///
/// `skipped_outbound` 供桥在下次编码时回退；信封 id 登记供桥在 ACK 超时时
/// 判定「确证零写」。只在**确证零接纳**的拒绝路径调用（不含代际失效）。
fn record_refused_frame(shared: &Shared, envelope_id: Option<&str>) {
    shared.skipped_outbound.fetch_add(1, Ordering::SeqCst);
    if let Some(id) = envelope_id {
        if let Ok(mut pending) = shared.refused_envelopes.lock() {
            pending.push_back(id.to_owned());
            // 有界：只保留最近 64 条，避免长连接下无界增长。
            while pending.len() > 64 {
                pending.pop_front();
            }
        }
    }
}

impl RelaySink for RelayClient {
    fn send_data(&self, payload: Value) -> futures::future::BoxFuture<'_, ZResult<()>> {
        Box::pin(async move { RelayClient::send_data(self, payload).await })
    }

    /// C01：建立逻辑桥的 data 帧必须落在捕获时的同一物理连接代际上。
    fn send_data_with_expected_generation(
        &self,
        payload: Value,
        expected_generation: u64,
    ) -> futures::future::BoxFuture<'_, ZResult<()>> {
        Box::pin(async move {
            self.send_data_with_write_fact(payload, false, Some(expected_generation))
                .await
                .1
        })
    }

    fn connection_generation(&self) -> Option<u64> {
        Some(self.shared.lock().generation)
    }

    fn send_sequenced_data(
        &self,
        payload: Value,
        expected_generation: Option<u64>,
    ) -> futures::future::BoxFuture<'_, (bool, ZResult<()>)> {
        Box::pin(self.send_data_with_write_fact(payload, true, expected_generation))
    }

    /// C01：某信封是否在写出前被复核拒绝（= 确证零写）。
    fn was_refused_before_write(&self, envelope_id: &str) -> bool {
        self.shared
            .refused_envelopes
            .lock()
            .map(|pending| pending.iter().any(|id| id == envelope_id))
            .unwrap_or(false)
    }

    /// C01：入站「已交给事件泵、尚未应用」计数（写帧复核要求为 0）。
    ///
    /// 必须**覆盖** trait：bridge 经 `Arc<dyn RelaySink>` 调用，继承默认值会拿到
    /// `false`，闸门等于没接（第 6 轮复审抓到的正是这一点）。
    fn has_unapplied_inbound(&self) -> bool {
        self.shared.pending_inbound.load(Ordering::SeqCst) != 0
            || self.shared.lag.pending_epoch().is_some()
    }

    /// C01：被写前复核拒绝、未真正写出的出站帧计数（序号欠账）。
    ///
    /// 同样必须覆盖 trait —— 否则 bridge 的冲销逻辑拿到 `None` 而静默失效。
    fn skipped_outbound(&self) -> Option<&std::sync::atomic::AtomicUsize> {
        Some(&self.shared.skipped_outbound)
    }

    fn enqueue_guarded_data(
        &self,
        expected_generation: Option<u64>,
        payload: Value,
        pre_write_recheck: std::sync::Arc<dyn Fn() -> Option<&'static str> + Send + Sync>,
    ) -> ZResult<oneshot::Receiver<ZResult<()>>> {
        let receipt =
            self.enqueue_send_data(expected_generation, payload, Some(pre_write_recheck), None)?;
        // 兼容旧端口：把接纳回执降级成 `ZResult`（拒绝/接纳失败的 Err 已暗含零写）。
        let (sender, out) = oneshot::channel();
        tokio::spawn(async move {
            let result = match receipt.await {
                Ok(receipt) => receipt.result,
                Err(_) => Err(ZcodeError::offline()),
            };
            let _ = sender.send(result);
        });
        Ok(out)
    }

    /// **C-2**：桥级原子资格提交（生产写路径唯一入口）。
    fn enqueue_qualified_data(
        &self,
        expected_generation: Option<u64>,
        payload: Value,
        qualification: std::sync::Arc<dyn WriteQualification>,
    ) -> ZResult<oneshot::Receiver<WriteReceipt>> {
        self.enqueue_send_data(expected_generation, payload, None, Some(qualification))
    }
}

impl RelayClient {
    /// 入队一条 `SendData`（资格/复核/两者皆无），返回 writer 回执接收端。
    fn enqueue_send_data(
        &self,
        expected_generation: Option<u64>,
        payload: Value,
        pre_write_recheck: Option<std::sync::Arc<dyn Fn() -> Option<&'static str> + Send + Sync>>,
        pre_write_qualification: Option<std::sync::Arc<dyn WriteQualification>>,
    ) -> ZResult<oneshot::Receiver<WriteReceipt>> {
        let (live, generation) = {
            let inner = self.shared.lock();
            if expected_generation.is_some_and(|expected| expected != inner.generation) {
                return Err(ZcodeError::of(codes::STALE_GENERATION));
            }
            match &inner.live {
                Some(live)
                    if inner.view.state == ConnectionState::Paired
                        && live.paired.load(Ordering::SeqCst) =>
                {
                    (live.clone(), inner.generation)
                }
                _ => return Err(ZcodeError::of(codes::NOT_READY)),
            }
        };
        let (reply, receiver) = oneshot::channel();
        live.commands
            .try_send(Command::SendData {
                generation,
                payload,
                pre_write_recheck,
                pre_write_qualification,
                envelope_id: None,
                reply,
            })
            .map_err(|_| ZcodeError::offline())?;
        Ok(receiver)
    }
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, InnerState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn is_current(&self, generation: u64) -> bool {
        self.lock().generation == generation
    }

    fn current_view(&self) -> ConnectionView {
        self.lock().view.clone()
    }

    /// 开始一次新连接：推进代际、登记 `connecting` 视图与目标、停掉任何遗留活连接。
    fn begin_attempt(&self, device: &DeviceRoute) -> ConnectionView {
        let mut inner = self.lock();
        inner.generation = inner.generation.wrapping_add(1);
        let view = ConnectionView {
            state: ConnectionState::Connecting,
            generation: inner.generation,
            reason_code: None,
            device_label: device.label.clone(),
        };
        inner.view = view.clone();
        inner.route = Some(device.clone());
        if let Some(previous) = inner.live.take() {
            previous.signal_shutdown();
        }
        view
    }

    fn install_live(&self, generation: u64, live: Arc<LiveConnection>) -> bool {
        let mut inner = self.lock();
        if inner.generation != generation {
            return false;
        }
        inner.live = Some(live);
        true
    }

    fn clear_live(&self, generation: u64) {
        let mut inner = self.lock();
        if inner.generation == generation {
            inner.live = None;
        }
    }

    /// 发出 `connecting` 事件（若代际/视图已被更新的动作取代则丢弃）。
    ///
    /// State 是终态-critical：队列满时无超时等待消费端（Data 仍非阻塞）。
    async fn announce_connecting(&self, view: ConnectionView) {
        let _emit = self.emit_lock.lock().await;
        {
            let inner = self.lock();
            if inner.generation != view.generation || inner.view != view {
                return;
            }
        }
        self.send_state(view).await;
    }

    /// 线性化状态更新与事件发送；只有状态真的变化才发事件。
    ///
    /// State 是终态-critical：发送先 `try_send`，队列满时**无超时**等待消费端；
    /// 绝不静默丢弃终态（Data 走非阻塞 + 溢出失效，见 [`Self::emit_data`]）。
    async fn transition_state(
        &self,
        generation: u64,
        state: ConnectionState,
        reason: Option<&str>,
    ) -> bool {
        let _emit = self.emit_lock.lock().await;
        let view = {
            let mut inner = self.lock();
            if inner.generation != generation {
                return false;
            }
            let reason_code = reason.map(str::to_owned);
            let changed = inner.view.state != state || inner.view.reason_code != reason_code;
            inner.view.state = state;
            inner.view.reason_code = reason_code;
            if let Some(live) = &inner.live {
                live.paired
                    .store(state == ConnectionState::Paired, Ordering::SeqCst);
            }
            if !changed {
                return false;
            }
            inner.view.clone()
        };
        self.send_state(view).await;
        true
    }

    /// 发送 State 事件：先 `try_send`；只有队列满才 `send().await`——**没有超时**。
    ///
    /// 终态不可丢（丢失会让 Hub 永远停在 `paired`），因此等待消费端的时间不设上界。
    /// 代价必须如实计入：调用方（`announce_connecting`/`transition_state`/`disconnect`）
    /// 在等待期间持有 `emit_lock`，同一连接的 Data 与心跳状态发送一并排队；`connect`
    /// 可能在单飞锁内等待、`disconnect` 可能等待任意久。`Closed`（消费端已消失）则丢弃。
    async fn send_state(&self, view: ConnectionView) {
        match self.events.try_send(RelayEvent::State(view)) {
            Ok(()) => {}
            // 终态-critical：只对罕见的 State 无超时等待消费端腾位（emit_lock 跨等待持有）。
            Err(mpsc::error::TrySendError::Full(event)) => {
                let _ = self.events.send(event).await;
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {}
        }
    }

    /// 发送 Data 事件：**非阻塞**（`try_send`）；队列满时置位 lag + 唤醒消费方后丢帧。
    ///
    /// Data 丢失由消费方（Hub 事件泵）显式作废投影 + 重 GET 兜底；绝不阻塞连接 actor，
    /// 也绝不把 Data 改成 `send().await`。
    async fn emit_data(&self, generation: u64, payload: Value) {
        // 数据与状态事件共用排序锁：断开/终态之后绝不把旧代际 data 上报给桥。
        let _emit = self.emit_lock.lock().await;
        {
            let inner = self.lock();
            if inner.generation != generation || inner.view.state != ConnectionState::Paired {
                return;
            }
        }
        // 先记「待应用」再入队（若先入队，Hub 可能已应用并递减，导致少减一次）。
        self.pending_inbound.fetch_add(1, Ordering::SeqCst);
        match self.events.try_send(RelayEvent::Data(payload)) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(_)) | Err(mpsc::error::TrySendError::Closed(_)) => {
                // 先闭合丢帧屏障，再释放待应用计数，避免中间出现假空窗。
                self.lag.set();
                self.pending_inbound.fetch_sub(1, Ordering::SeqCst);
            }
        }
    }

    async fn fail_attempt(&self, generation: u64, state: ConnectionState, reason: &str) {
        self.transition_state(generation, state, Some(reason)).await;
        self.clear_live(generation);
    }
}

#[cfg(test)]
impl Shared {
    /// 受控传输缝：`true` = 放行到真实 sink 的 `poll_ready`；`false` = 本次仍未接纳。
    fn poll_write_gate(&self, cx: &mut std::task::Context<'_>) -> bool {
        let control = self
            .write_control
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        control.is_none_or(|control| control.poll_open(cx))
    }

    /// writer 真正把帧交给 transport sink（`start_send` 成功）后记一次接纳。
    fn record_accepted_frame(&self) {
        let control = self
            .write_control
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if let Some(control) = control {
            control.accepted.fetch_add(1, Ordering::SeqCst);
        }
    }
}

impl ConnectionTask {
    /// 兼容入口：只返回 `ZResult`（仅既有单测使用；生产 actor 走 receipt 版本）。
    #[cfg(test)]
    async fn send_data_frame(
        &mut self,
        generation: u64,
        payload: Value,
        matched: bool,
        pre_write_recheck: Option<&std::sync::Arc<dyn Fn() -> Option<&'static str> + Send + Sync>>,
        envelope_id: Option<&str>,
    ) -> ZResult<()> {
        self.send_data_frame_receipt(
            generation,
            payload,
            matched,
            pre_write_recheck,
            None,
            envelope_id,
        )
        .await
        .result
    }

    /// 写一条已配对的数据帧，返回「接纳事实 + 连接结果」的独立回执。
    ///
    /// **C-2 首次接纳边界**（本文件唯一权威写点）：
    /// 1. `poll_ready`：等真实 transport 可接纳（不持任何锁）。受控传输缝可把写
    ///    冻结在此（生产恒无闸门，见 [`WriteControl`]）；
    /// 2. **桥级资格提交**（`pre_write_qualification`）：实现方在自身资格锁存活
    ///    期间调用 `accept`——`accept` 内部取 relay 状态锁复核代际/配对并同步
    ///    `start_send`（锁序：桥状态锁 → relay 状态锁，无跨锁 await）。因此
    ///    「最后资格复核」与「首次接纳」是一次不可分割的提交：同代 invalidate /
    ///    订阅刷新 / 回合漂移无法插进两者之间；
    /// 3. 旧式 `pre_write_recheck`（仅假体/兼容路径）也在 readiness 之后执行；
    /// 4. 未接纳（就绪失败/资格拒绝/代际失效/start_send 失败）→ `accepted=false`
    ///    = 确证零写；接纳后 flush 失败/超时 → `accepted=true` + Err（未知，
    ///    不报零写、不重投）。
    #[allow(clippy::too_many_arguments)]
    async fn send_data_frame_receipt(
        &mut self,
        generation: u64,
        payload: Value,
        matched: bool,
        pre_write_recheck: Option<&std::sync::Arc<dyn Fn() -> Option<&'static str> + Send + Sync>>,
        pre_write_qualification: Option<&std::sync::Arc<dyn WriteQualification>>,
        envelope_id: Option<&str>,
    ) -> WriteReceipt {
        if generation != self.generation || !self.shared.is_current(generation) {
            return WriteReceipt::not_accepted(ZcodeError::of(codes::STALE_GENERATION));
        }
        if !matched || !self.paired.load(Ordering::SeqCst) {
            return WriteReceipt::not_accepted(ZcodeError::of(codes::NOT_READY));
        }
        let frame = json!({
            "type": "data",
            "payload": payload,
            "client_ts": now_secs(),
        });
        // 编码失败不可能发生在 `Value` 上；零接纳 + 未知（不冒充已写/零写）。
        let Ok(text) = serde_json::to_string(&frame) else {
            return WriteReceipt::not_accepted(ZcodeError::unknown());
        };

        // 1) 等真实 transport 可接纳（不持锁）。受控传输缝（生产 `None`）在真实
        //    sink 的 `poll_ready` 之前冻结本次写，测试据此构造「已入队、尚未接纳」。
        //    这次写的可接纳 + flush 共用同一 send_timeout 预算（与旧单次 send 一致）。
        let deadline = tokio::time::Instant::now() + self.shared.timing.send_timeout;
        #[cfg(test)]
        let gate_shared = self.shared.clone();
        let sink = &mut self.sink;
        let readiness = tokio::time::timeout_at(
            deadline,
            std::future::poll_fn(|cx| {
                #[cfg(test)]
                if !gate_shared.poll_write_gate(cx) {
                    return std::task::Poll::Pending;
                }
                std::pin::Pin::new(&mut *sink).poll_ready(cx)
            }),
        )
        .await;
        match readiness {
            Ok(Ok(())) => {}
            Ok(Err(_)) | Err(_) => {
                // 未等到可接纳（poll_ready 报错/超时）：本帧从未接纳 → 零写。
                // 连接按离线终态收口（offline 只表达连接结果，不表达「可能已写」）。
                self.terminal = true;
                self.paired.store(false, Ordering::SeqCst);
                return WriteReceipt::not_accepted(ZcodeError::offline());
            }
        }

        // 2) 首次接纳提交（同步、无 await）。桥级资格由实现方在自身锁内调用
        //    `accept`：`accept` 取 relay 状态锁复核代际/配对并 `start_send`。
        let refusal_shared = self.shared.clone();
        let committed: Result<(), ZcodeError> = {
            let shared = self.shared.clone();
            let paired = self.paired.clone();
            let accept_text = text.clone();
            let mut accept = move || -> Result<(), ZcodeError> {
                let inner = shared.lock();
                if generation != inner.generation {
                    return Err(ZcodeError::of(codes::STALE_GENERATION));
                }
                if !paired.load(Ordering::SeqCst) {
                    return Err(ZcodeError::of(codes::NOT_READY));
                }
                // `SplitSink::start_send` 是 futures Sink 契约的接纳点：帧进入 sink
                // 的 slot，所有权移交 transport（此后不可撤回）；真正的 tungstenite
                // 写队列在紧随的 flush 中推进。Err = 帧未被接纳。
                std::pin::Pin::new(&mut *sink)
                    .start_send(Message::Text(accept_text.clone().into()))
                    .map_err(|_| ZcodeError::offline())?;
                #[cfg(test)]
                shared.record_accepted_frame();
                Ok(())
            };
            if let Some(qualification) = pre_write_qualification {
                match qualification.qualify(&mut accept) {
                    QualificationOutcome::Refused(reason) => {
                        log::debug!("relay: write qualification refused: {reason}");
                        record_refused_frame(&refusal_shared, envelope_id);
                        return WriteReceipt::not_accepted(ZcodeError::of(codes::NOT_READY));
                    }
                    QualificationOutcome::Committed(result) => result,
                }
            } else {
                // 旧式复核（仅假体/兼容路径）：readiness 之后、接纳之前。
                if let Some(recheck) = pre_write_recheck {
                    if recheck().is_some()
                        || refusal_shared.pending_inbound.load(Ordering::SeqCst) != 0
                        || refusal_shared.lag.pending_epoch().is_some()
                    {
                        record_refused_frame(&refusal_shared, envelope_id);
                        return WriteReceipt::not_accepted(ZcodeError::of(codes::NOT_READY));
                    }
                }
                accept()
            }
        };
        if let Err(error) = committed {
            // start_send 失败 = 帧未被接纳；半开连接按离线终态收口。
            if error.is(codes::OFFLINE) {
                self.terminal = true;
                self.paired.store(false, Ordering::SeqCst);
            }
            return WriteReceipt::not_accepted(error);
        }

        // 3) flush：接纳之后失败/超时只能保留「原动作未知」——该帧可能已经上线。
        let flush = tokio::time::timeout_at(
            deadline,
            std::future::poll_fn(|cx| std::pin::Pin::new(&mut self.sink).poll_flush(cx)),
        )
        .await;
        match flush {
            Ok(Ok(())) => WriteReceipt::accepted(Ok(())),
            Ok(Err(_)) | Err(_) => {
                // 半开 WS：离线终态，actor 退出，绝不继续排队。
                self.terminal = true;
                self.paired.store(false, Ordering::SeqCst);
                WriteReceipt::accepted(Err(ZcodeError::offline()))
            }
        }
    }

    /// 终态收口：置非配对、上报冻结状态、唤醒 connect、清活连接、关 socket。
    async fn fail(&mut self, state: ConnectionState, reason: &'static str, error: ZcodeError) {
        self.paired.store(false, Ordering::SeqCst);
        // 终态通知可能受事件队列背压；先结算尚未进入 socket 的写入。
        self.settle_unstarted_commands().await;
        self.shared
            .transition_state(self.generation, state, Some(reason))
            .await;
        self.complete(HandshakeOutcome::Failed(error));
        self.shared.clear_live(self.generation);
        close_ws_sink(&mut self.sink).await;
    }

    /// 握手成功（waiting/matched）：上报状态并唤醒 connect。
    async fn establish(&mut self, state: ConnectionState) {
        self.shared
            .transition_state(self.generation, state, None)
            .await;
        let view = self.shared.current_view();
        self.complete(HandshakeOutcome::Established(view));
    }

    fn complete(&mut self, outcome: HandshakeOutcome) {
        if let Some(sender) = self.handshake.take() {
            let _ = sender.send(outcome);
        }
    }
}

/// 连接 actor：独占 socket、心跳与全部计时器；任何出口都终态且不重连。
async fn run_connection(mut task: ConnectionTask) {
    // 退出信号覆盖所有 return/panic 路径；后声明的 `_exit` 先 drop，保证计数先于通知。
    let _closed = task.closed.take().map(ClosedSignal);
    #[cfg(test)]
    let _exit = ActorExitGuard(task.shared.clone());
    let generation = task.generation;
    // 任务真正开跑前再核一次代际：spawn 与断开竞态时不得再发 auth_init。
    if !task.shared.is_current(generation) {
        close_ws_sink(&mut task.sink).await;
        task.shared.clear_live(generation);
        return;
    }
    let auth_init = json!({
        "type": "auth_init",
        "device_sid": task.device.sid,
        "meta": {
            "platform": "tuvis",
            "version": env!("CARGO_PKG_VERSION"),
            "name": "tuvis-zcode-bridge",
        },
        "client_ts": now_secs(),
    });
    if !send_json_bounded(&task.shared, &mut task.sink, &auth_init).await {
        task.fail(
            ConnectionState::Offline,
            codes::OFFLINE,
            ZcodeError::offline(),
        )
        .await;
        return;
    }

    let timing = task.shared.timing;
    let mut session = SessionState {
        authenticated: false,
        matched: false,
        auth_deadline: Some(Instant::now() + timing.ack_timeout),
        pair_deadline: None,
        heartbeat_due: None,
        ack_deadline: None,
    };

    loop {
        let now = Instant::now();
        if !session.authenticated {
            if session
                .auth_deadline
                .is_some_and(|deadline| now >= deadline)
            {
                // 升级后迟迟拿不到 auth_ack：按离线终态收口（官方握手定时器同源 15s）。
                task.fail(
                    ConnectionState::Offline,
                    codes::OFFLINE,
                    ZcodeError::offline(),
                )
                .await;
                return;
            }
        } else {
            if session.ack_deadline.is_some_and(|deadline| now >= deadline)
                || session
                    .pair_deadline
                    .is_some_and(|deadline| now >= deadline)
            {
                // 心跳看门狗超时或 30s 路由窗超时：offline 并断连接，零重连。
                task.fail(
                    ConnectionState::Offline,
                    codes::OFFLINE,
                    ZcodeError::offline(),
                )
                .await;
                return;
            }
            if session
                .heartbeat_due
                .is_some_and(|deadline| now >= deadline)
            {
                let query = json!({
                    "type": "pair_status_query",
                    "client_ts": now_secs(),
                });
                if !send_json_bounded(&task.shared, &mut task.sink, &query).await {
                    task.fail(
                        ConnectionState::Offline,
                        codes::OFFLINE,
                        ZcodeError::offline(),
                    )
                    .await;
                    return;
                }
                session.heartbeat_due = Some(Instant::now() + jittered_heartbeat_delay(&timing));
                continue;
            }
        }

        let next_wake = next_wake(&session);
        let sleep = async move {
            match next_wake {
                Some(deadline) => tokio::time::sleep_until(deadline).await,
                None => std::future::pending::<()>().await,
            }
        };
        tokio::select! {
            _ = &mut task.shutdown => {
                // 显式断开/换代：状态已由 disconnect/begin_attempt 处理，这里只负责收尸。
                task.settle_unstarted_commands().await;
                close_ws_sink(&mut task.sink).await;
                task.shared.clear_live(generation);
                return;
            }
            command = task.commands.recv() => {
                match command {
                    Some(Command::SendData {
                        generation,
                        payload,
                        pre_write_recheck,
                        pre_write_qualification,
                        envelope_id,
                        reply,
                    }) => {
                        let receipt = task
                            .send_data_frame_receipt(
                                generation,
                                payload,
                                session.matched,
                                pre_write_recheck.as_ref(),
                                pre_write_qualification.as_ref(),
                                envelope_id.as_deref(),
                            )
                            .await;
                        let _ = reply.send(receipt);
                        if task.terminal {
                            // 先交付本次结果，再由终态入口结算未启动写。
                            task.fail(
                                ConnectionState::Offline,
                                codes::OFFLINE,
                                ZcodeError::offline(),
                            ).await;
                            return;
                        }
                    }
                    None => {
                        close_ws_sink(&mut task.sink).await;
                        task.shared.clear_live(generation);
                        return;
                    }
                }
            }
            incoming = task.source.next() => {
                match incoming {
                    Some(Ok(message)) => {
                        if !handle_incoming(&mut task, message, &mut session).await {
                            // C01：协议错/被踢/超大帧等终态：未开始写的命令确证零写。
                            task.drain_unstarted_commands();
                            return;
                        }
                    }
                    _ => {
                        // 网络掉线/对端关闭：offline 终态，不重连。
                        task.fail(
                            ConnectionState::Offline,
                            codes::OFFLINE,
                            ZcodeError::offline(),
                        )
                        .await;
                        return;
                    }
                }
            }
            _ = sleep => { continue; }
        }
    }
}

/// 处理一条入站消息；返回 `false` 表示 actor 已终态退出。
async fn handle_incoming(
    task: &mut ConnectionTask,
    message: Message,
    session: &mut SessionState,
) -> bool {
    let value = match message {
        Message::Text(text) => {
            if text.len() > MAX_INBOUND_FRAME_BYTES {
                return reject_oversized(task).await;
            }
            serde_json::from_str::<Value>(text.as_str()).ok()
        }
        Message::Binary(bytes) => {
            if bytes.len() > MAX_INBOUND_FRAME_BYTES {
                return reject_oversized(task).await;
            }
            serde_json::from_slice::<Value>(&bytes).ok()
        }
        Message::Ping(payload) => {
            let send_timeout = task.shared.timing.send_timeout;
            if !send_pong_bounded(&mut task.sink, payload.to_vec(), send_timeout).await {
                // 半开 socket：Pong 写不进即离线终态，actor 不在此无限挂起（D1）。
                task.fail(
                    ConnectionState::Offline,
                    codes::OFFLINE,
                    ZcodeError::offline(),
                )
                .await;
                return false;
            }
            return true;
        }
        Message::Pong(_) | Message::Frame(_) => return true,
        Message::Close(_) => {
            task.fail(
                ConnectionState::Offline,
                codes::OFFLINE,
                ZcodeError::offline(),
            )
            .await;
            return false;
        }
    };
    let Some(value) = value else {
        // 非 JSON 帧：官方客户端同样忽略，不据此断言连接损坏。
        return true;
    };

    match value.get("type").and_then(Value::as_str) {
        Some("auth_ack") => {
            if session.authenticated {
                // 官方只在 authenticating 态消费 auth_ack（重复帧忽略）。
                return true;
            }
            let echoed = value.get("device_sid").and_then(Value::as_str);
            if echoed != Some(task.device.sid.as_str()) {
                // 回显不符：拒绝连接，且不进入任何后续帧（心跳/data 都不发）。
                task.fail(
                    ConnectionState::Unknown,
                    codes::UNKNOWN,
                    ZcodeError::unknown(),
                )
                .await;
                return false;
            }
            let Some(pair_status) = value.get("pair_status").and_then(Value::as_str) else {
                task.fail(
                    ConnectionState::Unknown,
                    codes::UNKNOWN,
                    ZcodeError::unknown(),
                )
                .await;
                return false;
            };
            let now = Instant::now();
            session.authenticated = true;
            session.auth_deadline = None;
            session.ack_deadline = Some(now + task.shared.timing.ack_timeout);
            session.heartbeat_due = Some(now + jittered_heartbeat_delay(&task.shared.timing));
            match pair_status {
                "matched" => {
                    session.matched = true;
                    session.pair_deadline = None;
                    task.establish(ConnectionState::Paired).await;
                }
                "waiting" => {
                    // waiting 是合法配对前态：保持连接 + 心跳，等待 matched（路由窗 30s）。
                    session.pair_deadline = Some(now + task.shared.timing.pair_window);
                    task.establish(ConnectionState::Connecting).await;
                }
                _ => {
                    task.fail(
                        ConnectionState::Unknown,
                        codes::UNKNOWN,
                        ZcodeError::unknown(),
                    )
                    .await;
                    return false;
                }
            }
        }
        Some("pair_status_ack") => {
            if !session.authenticated {
                return true;
            }
            let Some(pair_status) = value.get("pair_status").and_then(Value::as_str) else {
                return true;
            };
            let now = Instant::now();
            session.ack_deadline = Some(now + task.shared.timing.ack_timeout);
            match pair_status {
                "matched" => {
                    session.matched = true;
                    session.pair_deadline = None;
                    task.shared
                        .transition_state(task.generation, ConnectionState::Paired, None)
                        .await;
                }
                "waiting" => {
                    if session.matched {
                        // 已配对后降级为 waiting 是官方认可的合法状态；Tuvis 不自动重连，
                        // 重新进入路由窗，窗口内仍未 matched 即 offline 终态。
                        session.matched = false;
                        task.shared
                            .transition_state(task.generation, ConnectionState::Connecting, None)
                            .await;
                    }
                    session
                        .pair_deadline
                        .get_or_insert(now + task.shared.timing.pair_window);
                }
                _ => {
                    task.fail(
                        ConnectionState::Unknown,
                        codes::UNKNOWN,
                        ZcodeError::unknown(),
                    )
                    .await;
                    return false;
                }
            }
        }
        Some("data") => {
            if session.authenticated && session.matched {
                if let Some(payload) = value.get("payload") {
                    task.shared
                        .emit_data(task.generation, payload.clone())
                        .await;
                }
            }
        }
        Some("error") => {
            let code = value.get("code").and_then(Value::as_str).unwrap_or("");
            let (state, reason, error) = match code {
                "KICKED" => (
                    ConnectionState::Conflict,
                    codes::CONFLICT,
                    ZcodeError::of(codes::CONFLICT),
                ),
                "AUTH_FAILED" => (
                    ConnectionState::NeedsAuth,
                    codes::NEEDS_AUTH,
                    ZcodeError::needs_auth(),
                ),
                "WRONG_PARAM" => (
                    ConnectionState::Unknown,
                    codes::UNKNOWN,
                    ZcodeError::unknown(),
                ),
                "INTERNAL" | "DEVICE_OFFLINE" => (
                    ConnectionState::Offline,
                    codes::OFFLINE,
                    ZcodeError::offline(),
                ),
                _ => (
                    ConnectionState::Unknown,
                    codes::UNKNOWN,
                    ZcodeError::unknown(),
                ),
            };
            task.fail(state, reason, error).await;
            return false;
        }
        _ => {}
    }
    true
}

/// 入站帧超限：冻结码 `unsupported_protocol` 终态并关闭连接（零 Data 上报）。
async fn reject_oversized(task: &mut ConnectionTask) -> bool {
    task.fail(
        ConnectionState::Unknown,
        codes::UNSUPPORTED_PROTOCOL,
        ZcodeError::of(codes::UNSUPPORTED_PROTOCOL),
    )
    .await;
    false
}

fn next_wake(session: &SessionState) -> Option<Instant> {
    if !session.authenticated {
        return session.auth_deadline;
    }
    let mut next = session.ack_deadline;
    for candidate in [session.pair_deadline, session.heartbeat_due]
        .into_iter()
        .flatten()
    {
        next = Some(match next {
            Some(current) => current.min(candidate),
            None => candidate,
        });
    }
    next
}

fn state_for_code(code: &str) -> ConnectionState {
    match code {
        codes::NEEDS_CONFIG => ConnectionState::NeedsConfig,
        codes::NEEDS_AUTH => ConnectionState::NeedsAuth,
        codes::OFFLINE => ConnectionState::Offline,
        codes::CONFLICT => ConnectionState::Conflict,
        _ => ConnectionState::Unknown,
    }
}

/// 构造官方 WS 升级 URL：`{origin}/api/v1/remote/ws2?token=...&mid=...`。
fn build_relay_url(origin: &str, token: &str, device: &DeviceRoute) -> ZResult<String> {
    let base = format!("{}{}", origin.trim_end_matches('/'), OFFICIAL_RELAY_WS_PATH);
    let mut url = reqwest::Url::parse(&base).map_err(|_| ZcodeError::unknown())?;
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("token", token);
        if let Some(mid) = device.mid.as_deref().filter(|mid| !mid.trim().is_empty()) {
            query.append_pair("mid", mid);
        }
    }
    Ok(url.to_string())
}

/// WS 兜底：读系统代理（环境变量 / Windows 注册表 / macOS 系统配置，与 reqwest 的
/// `system-proxy` 特性同一读法），对官方升级 URL 做 HTTP CONNECT 隧道，隧道成功后把
/// 裸流交给 tokio-tungstenite 完成 TLS + WS 升级——证书校验与直连同栈（rustls +
/// webpki 根），不因走代理而放松。
///
/// 代理地址**只**来自系统配置，不新增 settings/IPC 入口；CONNECT 的 authority 直接
/// 取自官方升级 URL 的 host:port。任何一步失败都返回 `Err(())`：调用方保留直连的
/// 原始错误做冻结码映射（原始错误可能含 URL，一律不落日志）。
async fn connect_ws_via_system_proxy(url: &str) -> Result<WsStream, ()> {
    let parsed = reqwest::Url::parse(url).map_err(|_| ())?;
    // matcher 只按 http/https scheme 匹配：wss 按 https 查（同一 443 / 同源语义）
    let scheme = match parsed.scheme() {
        "wss" | "https" => "https",
        _ => "http",
    };
    let dst = http::Uri::from_str(&format!("{}://{}", scheme, host_and_port(&parsed)?))
        .map_err(|_| ())?;
    let Some(intercept) = Matcher::from_system().intercept(&dst) else {
        // 系统未配置代理：没有兜底路（返回 Err 让调用方沿用直连的原始错误）
        return Err(());
    };
    let proxy_scheme = intercept.uri().scheme_str();
    // 只支持 HTTP(S) 代理：socks5/socks5h 的 userinfo 是代理凭据但语义完全不同——
    // 把它当 Basic 发给非 HTTP 端点既必然失败也是凭据外泄面（2026-11-04 评审 P2-9）。
    if !matches!(proxy_scheme, Some("http") | Some("https")) {
        return Err(());
    }
    let proxy_host = intercept.uri().host().ok_or(())?.to_owned();
    let proxy_port = intercept.uri().port_u16().unwrap_or(match proxy_scheme {
        Some("https") => 443,
        _ => 80,
    });
    // 认证值是 ready-made "Basic xxx" 头值（hyper-util 解析自代理 URL 的 userinfo）
    let auth = intercept
        .basic_auth()
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    connect_ws_via_proxy(url, &format!("{proxy_host}:{proxy_port}"), auth.as_deref()).await
}

/// 经指定代理建立 CONNECT 隧道并完成 WS 升级（`proxy_authority` = "host:port"）。
///
/// 与系统代理解析分离，便于用本机假代理做确定性测试。失败一律收敛为 `Err(())`，
/// 不携带任何原始错误/代理地址（避免凭据或网络拓扑进入日志）。
async fn connect_ws_via_proxy(
    url: &str,
    proxy_authority: &str,
    proxy_auth: Option<&str>,
) -> Result<WsStream, ()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    // 1) TCP 连代理
    let mut stream = tokio::net::TcpStream::connect(proxy_authority)
        .await
        .map_err(|_| ())?;
    // 2) CONNECT 隧道：authority 直接取自官方升级 URL 的 host:port
    let target = host_and_port(&reqwest::Url::parse(url).map_err(|_| ())?)?;
    let mut request = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}");
    if let Some(auth) = proxy_auth {
        request.push_str("\r\nProxy-Authorization: ");
        request.push_str(auth);
    }
    request.push_str("\r\n\r\n");
    stream.write_all(request.as_bytes()).await.map_err(|_| ())?;
    // 3) 校验代理响应：只读响应头（16KB 上限），状态码解析为数字判 2xx
    //    （字符串前缀 `2` 会误收 `2000` 之类，2026-11-04 评审 P3-17）。
    let mut head = Vec::new();
    let mut chunk = [0u8; 512];
    loop {
        let read = stream.read(&mut chunk).await.map_err(|_| ())?;
        if read == 0 {
            return Err(());
        }
        head.extend_from_slice(&chunk[..read]);
        if head.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
        if head.len() > 16 * 1024 {
            return Err(());
        }
    }
    let status = String::from_utf8_lossy(&head)
        .split_whitespace()
        .nth(1)
        .and_then(|status| status.parse::<u16>().ok())
        .ok_or(())?;
    if !(200..300).contains(&status) {
        return Err(());
    }
    // 4) 隧道后的裸流交给既有 TLS+WS 栈升级（wss 在此做 rustls 证书校验，与直连
    //    同栈）。读到 `\r\n\r\n` 后同批残留字节直接丢弃是安全的：TLS 场景下服务端
    //    不会在客户端发 ClientHello 前抢发数据。
    let (socket, _response) = tokio_tungstenite::client_async_tls(url, stream)
        .await
        .map_err(|_| ())?;
    Ok(socket)
}

/// 取 URL 的 `host:port`（端口缺省按 ws/wss 已知默认；IPv6 host 自带方括号）。
fn host_and_port(url: &reqwest::Url) -> Result<String, ()> {
    let host = url.host_str().ok_or(())?;
    let port = url.port_or_known_default().ok_or(())?;
    Ok(format!("{host}:{port}"))
}

/// 下一次心跳延迟：`interval ± jitter`（官方 `heartbeatTiming` 公式，下界至少 1ms）。
fn jittered_heartbeat_delay(timing: &RelayTiming) -> Duration {
    let base = u64::try_from(timing.heartbeat_interval.as_millis())
        .unwrap_or(u64::MAX)
        .max(1);
    let jitter = u64::try_from(timing.heartbeat_jitter.as_millis()).unwrap_or(0);
    if jitter == 0 {
        return Duration::from_millis(base);
    }
    let low = base.saturating_sub(jitter).max(1);
    let high = base.saturating_add(jitter);
    Duration::from_millis(rand::random_range(low..=high))
}

async fn send_json(sink: &mut WsSink, value: &Value) -> Result<(), ()> {
    let text = serde_json::to_string(value).map_err(|_| ())?;
    sink.send(Message::Text(text.into())).await.map_err(|_| ())
}

/// 有上限的控制帧写（auth_init/心跳）；半开连接必须在 `send_timeout` 内失败。
async fn send_json_bounded(shared: &Shared, sink: &mut WsSink, value: &Value) -> bool {
    matches!(
        tokio::time::timeout(shared.timing.send_timeout, send_json(sink, value)).await,
        Ok(Ok(()))
    )
}

/// 有上限的 Pong 回写：对端停止读取时 Pong 同样可能永久阻塞，
/// 不得让 actor 停在 `handle_incoming` 里（残留 D1）。
async fn send_pong_bounded(sink: &mut WsSink, payload: Vec<u8>, timeout: Duration) -> bool {
    matches!(
        tokio::time::timeout(timeout, sink.send(Message::Pong(payload.into()))).await,
        Ok(Ok(()))
    )
}

/// 关闭 socket 也必须有界：半开连接上的 Close 同样可能永久阻塞。
async fn close_ws_sink(sink: &mut WsSink) {
    let _ = tokio::time::timeout(Duration::from_secs(2), sink.send(Message::Close(None))).await;
}

async fn close_ws(mut socket: WsStream) {
    let _ = socket.send(Message::Close(None)).await;
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::super::auth::{AuthService, OAuthProvider, OpenAuthorize};
    use super::*;
    use base64::Engine as _;
    use futures::{SinkExt, StreamExt};
    use std::collections::{HashMap, VecDeque};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::{mpsc, Semaphore};
    use tokio::task::JoinHandle;
    use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
    use tokio_tungstenite::tungstenite::Message;

    // ───────────────────────── 合成夹具（无真实账号/网络/DB/链接） ─────────────────────────

    const SYNTHETIC_CODE: &str = "synthetic-code-0001";
    const SYNTHETIC_TOKEN_1: &str = "syntheticrelaytoken01";
    const SYNTHETIC_TOKEN_2: &str = "syntheticrelaytoken02";
    const SYNTHETIC_SID: &str = "synthetic-sid-0001";
    const SYNTHETIC_MID: &str = "synthetic-mid-0001";

    fn base64url(bytes: &[u8]) -> String {
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
    }

    /// 合成 JWT：三段形状，payload 只含合成 sub 与 exp。
    fn synthetic_jwt(exp: u64) -> String {
        format!(
            "{}.{}.synthetic-signature",
            base64url(br#"{"alg":"none","typ":"JWT"}"#),
            base64url(format!(r#"{{"sub":"synthetic-account","exp":{exp}}}"#).as_bytes())
        )
    }

    fn valid_jwt() -> String {
        synthetic_jwt(now_secs() + 3600)
    }

    fn expired_jwt() -> String {
        synthetic_jwt(now_secs().saturating_sub(3600))
    }

    fn test_client() -> reqwest::Client {
        // 与 auth 测试同口径：显式禁用系统代理，避免本机代理劫持 127.0.0.1
        reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("测试 HTTP 客户端")
    }

    fn route(mid: Option<&str>) -> DeviceRoute {
        DeviceRoute {
            sid: SYNTHETIC_SID.to_string(),
            mid: mid.map(str::to_string),
            label: Some("Synthetic Device".to_string()),
        }
    }

    fn route_for(sid: &str, mid: Option<&str>, label: &str) -> DeviceRoute {
        DeviceRoute {
            sid: sid.to_string(),
            mid: mid.map(str::to_string),
            label: Some(label.to_string()),
        }
    }

    /// 原始 WS（不经过 RelayClient）：用于直接驱动 actor 路径与 owner 模型自检。
    async fn raw_auth_socket(origin: &str, sid: &str) -> WsStream {
        let (mut socket, _) = tokio_tungstenite::connect_async(format!(
            "{origin}{OFFICIAL_RELAY_WS_PATH}?token=synthetic"
        ))
        .await
        .expect("raw socket");
        socket
            .send(Message::text(
                json!({
                    "type": "auth_init",
                    "device_sid": sid,
                    "meta": {"platform": "tuvis", "version": "0", "name": "test"},
                    "client_ts": now_secs(),
                })
                .to_string(),
            ))
            .await
            .expect("raw auth_init");
        socket
    }

    fn fast_timing(
        heartbeat_interval: Duration,
        ack_timeout: Duration,
        pair_window: Duration,
    ) -> RelayTiming {
        RelayTiming {
            heartbeat_interval,
            heartbeat_jitter: Duration::ZERO,
            ack_timeout,
            pair_window,
            connect_timeout: Duration::from_secs(2),
            shutdown_wait: Duration::from_secs(2),
            send_timeout: Duration::from_secs(2),
        }
    }

    async fn wait_until(mut condition: impl FnMut() -> bool, what: &str) {
        for _ in 0..800 {
            if condition() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        panic!("等待条件超时：{what}");
    }

    /// 从事件通道取下一条 State（有界 timeout；Data/关闭都视为失败）。
    async fn recv_state(receiver: &mut mpsc::Receiver<RelayEvent>) -> ConnectionView {
        match tokio::time::timeout(Duration::from_secs(2), receiver.recv()).await {
            Ok(Some(RelayEvent::State(view))) => view,
            Ok(Some(RelayEvent::Data(_))) => panic!("期望 State 事件，收到 Data"),
            Ok(None) => panic!("事件通道在 State 到达前关闭"),
            Err(_) => panic!("等待 State 事件超时"),
        }
    }

    // ───────────────────────── fake 授权/令牌 HTTP ─────────────────────────

    struct FakeAuthState {
        jwt: String,
        exchange_count: usize,
        token_count: usize,
        tokens: VecDeque<String>,
        token_status: u16,
        token_gate: Option<Arc<Semaphore>>,
    }

    struct FakeAuthHttp {
        origin: String,
        state: Arc<Mutex<FakeAuthState>>,
        task: JoinHandle<()>,
    }

    impl Drop for FakeAuthHttp {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    impl FakeAuthHttp {
        async fn start() -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("fake 端口");
            let port = listener.local_addr().expect("fake 地址").port();
            let state = Arc::new(Mutex::new(FakeAuthState {
                jwt: valid_jwt(),
                exchange_count: 0,
                token_count: 0,
                tokens: VecDeque::from([SYNTHETIC_TOKEN_1.to_string()]),
                token_status: 200,
                token_gate: None,
            }));
            let task = tokio::spawn(serve_auth(listener, state.clone()));
            Self {
                origin: format!("http://127.0.0.1:{port}"),
                state,
                task,
            }
        }

        fn set_jwt(&self, jwt: impl Into<String>) {
            self.state.lock().unwrap().jwt = jwt.into();
        }

        fn set_tokens(&self, tokens: &[&str]) {
            self.state.lock().unwrap().tokens = tokens.iter().map(|t| (*t).to_string()).collect();
        }

        fn set_token_status(&self, status: u16) {
            self.state.lock().unwrap().token_status = status;
        }

        /// 挂起下一次终端 token 响应（测试放行前不返回），返回放行句柄。
        fn hold_next_token(&self) -> Arc<Semaphore> {
            let gate = Arc::new(Semaphore::new(0));
            self.state.lock().unwrap().token_gate = Some(gate.clone());
            gate
        }

        fn exchange_count(&self) -> usize {
            self.state.lock().unwrap().exchange_count
        }

        fn token_count(&self) -> usize {
            self.state.lock().unwrap().token_count
        }
    }

    async fn serve_auth(listener: TcpListener, state: Arc<Mutex<FakeAuthState>>) {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let state = state.clone();
            tokio::spawn(async move {
                handle_auth_request(stream, state).await;
            });
        }
    }

    async fn handle_auth_request(mut stream: TcpStream, state: Arc<Mutex<FakeAuthState>>) {
        let Some((_method, path, _body)) = read_http_request(&mut stream).await else {
            return;
        };
        let (status, body, gate) = {
            let mut state = state.lock().unwrap();
            if path.starts_with(super::super::auth::OAUTH_TOKEN_PATH) {
                state.exchange_count += 1;
                (
                    200,
                    format!(
                        r#"{{"code":0,"msg":"ok","data":{{"token":"{}"}}}}"#,
                        state.jwt
                    ),
                    None,
                )
            } else if path.starts_with(super::super::auth::RELAY_TOKEN_PATH) {
                state.token_count += 1;
                let gate = state.token_gate.take();
                if state.token_status == 401 {
                    (
                        401,
                        r#"{"code":401,"msg":"synthetic-upstream"}"#.to_string(),
                        gate,
                    )
                } else {
                    let token = state
                        .tokens
                        .pop_front()
                        .unwrap_or_else(|| SYNTHETIC_TOKEN_1.to_string());
                    (
                        200,
                        format!(
                            r#"{{"code":0,"msg":"ok","data":{{"token":"{token}","expires_in":60}}}}"#
                        ),
                        gate,
                    )
                }
            } else {
                (404, "{}".to_string(), None)
            }
        };
        if let Some(gate) = gate {
            let _ = gate.acquire().await;
        }
        let head = format!(
            "HTTP/1.1 {status} FAKE\r\n\
             Content-Type: application/json\r\n\
             Content-Length: {}\r\n\
             Connection: close\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(head.as_bytes()).await;
        let _ = stream.write_all(body.as_bytes()).await;
        let _ = stream.flush().await;
    }

    async fn read_http_request(stream: &mut TcpStream) -> Option<(String, String, Vec<u8>)> {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 2048];
        let header_end = loop {
            let read = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut chunk))
                .await
                .ok()?
                .ok()?;
            if read == 0 {
                return None;
            }
            buf.extend_from_slice(&chunk[..read]);
            if let Some(position) = buf.windows(4).position(|window| window == b"\r\n\r\n") {
                break position + 4;
            }
            if buf.len() > 64 * 1024 {
                return None;
            }
        };
        let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
        let request_line = head.lines().next()?;
        let mut parts = request_line.split_whitespace();
        let method = parts.next()?.to_string();
        let path = parts.next()?.to_string();
        let content_length = head
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().ok())
                    .flatten()
            })
            .unwrap_or(0);
        let mut body = buf[header_end..].to_vec();
        while body.len() < content_length {
            let read = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut chunk))
                .await
                .ok()?
                .ok()?;
            if read == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..read]);
        }
        Some((method, path, body))
    }

    async fn wait_for_authorize_url(slot: &Arc<Mutex<Option<String>>>) -> String {
        for _ in 0..600 {
            if let Some(url) = slot.lock().unwrap().clone() {
                return url;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("授权 URL 未在时限内产生");
    }

    /// 走一次完整 fake OAuth（BigModel 通道），返回已持有内存 JWT 的 AuthService。
    async fn authorized_service(fake: &FakeAuthHttp) -> Arc<AuthService> {
        let auth = Arc::new(AuthService::with_endpoints(
            test_client(),
            fake.origin.clone(),
            fake.origin.clone(),
        ));
        let slot: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let open_slot = slot.clone();
        let open: OpenAuthorize = Arc::new(move |url: String| {
            *open_slot.lock().unwrap() = Some(url);
            Ok(())
        });
        let task = tokio::spawn({
            let auth = auth.clone();
            async move { auth.authorize(OAuthProvider::Bigmodel, open).await }
        });
        let authorize_url = wait_for_authorize_url(&slot).await;
        let parsed = reqwest::Url::parse(&authorize_url).expect("授权 URL");
        let params: HashMap<String, String> = parsed.query_pairs().into_owned().collect();
        let redirect = params
            .get("redirect")
            .or_else(|| params.get("redirect_uri"))
            .expect("授权 URL 必带回环 redirect")
            .clone();
        let state = params.get("state").expect("授权 URL 必带 state").clone();
        let response = test_client()
            .get(format!("{redirect}?state={state}&code={SYNTHETIC_CODE}"))
            .send()
            .await
            .expect("投递回调");
        assert_eq!(response.status(), 200, "正确 state 的回调应被接受");
        task.await
            .expect("授权任务不应 panic")
            .expect("fake 授权应成功");
        assert_eq!(fake.exchange_count(), 1);
        auth
    }

    // ───────────────────────── fake relay WebSocket ─────────────────────────

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum HandshakeMode {
        Waiting,
        Matched,
        WrongSidWaiting,
        MissingSidWaiting,
        Kicked,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum HeartbeatReply {
        Waiting,
        Matched,
        Ignore,
    }

    #[derive(Clone)]
    struct RelayScript {
        handshake: HandshakeMode,
        heartbeat: HeartbeatReply,
        match_after_heartbeats: Option<usize>,
        kick_after_heartbeats: Option<usize>,
        close_after_match: bool,
        data_before_ack: Option<Value>,
        data_after_match: Option<Value>,
        /// 配对后立即连发的 `data` 帧数（容量 1 的队列会被撞满，验证 Data 溢出）。
        data_burst_after_match: Option<usize>,
        /// 等待事件消费者排空握手状态，再放行入站数据。
        data_burst_gate: Option<Arc<Semaphore>>,
        /// 配对后立即下发一条超过入站上限的帧（字节数，不含 JSON 信封）。
        oversized_after_match: Option<usize>,
        ack_gate: Option<Arc<Semaphore>>,
        /// 配对后停止读取（半开连接：客户端写 socket 会阻塞）。
        stall_after_match: bool,
    }

    impl Default for RelayScript {
        fn default() -> Self {
            Self {
                handshake: HandshakeMode::Waiting,
                heartbeat: HeartbeatReply::Waiting,
                match_after_heartbeats: None,
                kick_after_heartbeats: None,
                close_after_match: false,
                data_before_ack: None,
                data_after_match: None,
                data_burst_after_match: None,
                data_burst_gate: None,
                oversized_after_match: None,
                ack_gate: None,
                stall_after_match: false,
            }
        }
    }

    struct RelayState {
        script: RelayScript,
        sockets_opened: usize,
        connections_closed: usize,
        uris: Vec<String>,
        client_frames: Vec<Value>,
        heartbeats: usize,
        data_payloads: Vec<Value>,
        /// 单 owner 模型：sid → 当前持有 socket 的连接 id。
        owner: HashMap<String, u64>,
        next_connection_id: u64,
        /// 因旧 owner 尚未关闭而被拒的新连接数（官方 KICK 行为）。
        kicks_sent: usize,
    }

    struct FakeRelay {
        origin: String,
        state: Arc<Mutex<RelayState>>,
        task: JoinHandle<()>,
    }

    impl Drop for FakeRelay {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    impl FakeRelay {
        async fn start(script: RelayScript) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0")
                .await
                .expect("fake WS 端口");
            let port = listener.local_addr().expect("fake WS 地址").port();
            let state = Arc::new(Mutex::new(RelayState {
                script,
                sockets_opened: 0,
                connections_closed: 0,
                uris: Vec::new(),
                client_frames: Vec::new(),
                heartbeats: 0,
                data_payloads: Vec::new(),
                owner: HashMap::new(),
                next_connection_id: 0,
                kicks_sent: 0,
            }));
            let task = tokio::spawn(serve_relay(listener, state.clone()));
            Self {
                origin: format!("ws://127.0.0.1:{port}"),
                state,
                task,
            }
        }

        fn hold_ack(&self) -> Arc<Semaphore> {
            let gate = Arc::new(Semaphore::new(0));
            self.state.lock().unwrap().script.ack_gate = Some(gate.clone());
            gate
        }

        fn sockets_opened(&self) -> usize {
            self.state.lock().unwrap().sockets_opened
        }

        fn connections_closed(&self) -> usize {
            self.state.lock().unwrap().connections_closed
        }

        fn uris(&self) -> Vec<String> {
            self.state.lock().unwrap().uris.clone()
        }

        fn client_frames(&self) -> Vec<Value> {
            self.state.lock().unwrap().client_frames.clone()
        }

        fn heartbeats(&self) -> usize {
            self.state.lock().unwrap().heartbeats
        }

        fn data_payloads(&self) -> Vec<Value> {
            self.state.lock().unwrap().data_payloads.clone()
        }

        fn kicks_sent(&self) -> usize {
            self.state.lock().unwrap().kicks_sent
        }
    }

    /// 单 owner 模型的持有者登记：socket 任务结束时释放（模拟官方「旧连接关闭后才允许新连接」）。
    struct OwnerGuard {
        state: Arc<Mutex<RelayState>>,
        sid: String,
        connection_id: u64,
    }

    impl Drop for OwnerGuard {
        fn drop(&mut self) {
            let mut state = self.state.lock().unwrap();
            if state.owner.get(&self.sid) == Some(&self.connection_id) {
                state.owner.remove(&self.sid);
            }
        }
    }

    async fn serve_relay(listener: TcpListener, state: Arc<Mutex<RelayState>>) {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let state = state.clone();
            tokio::spawn(async move {
                handle_relay_connection(stream, state).await;
            });
        }
    }

    fn json_message(message: Message) -> Option<Value> {
        match message {
            Message::Text(text) => serde_json::from_str(text.as_str()).ok(),
            Message::Binary(bytes) => serde_json::from_slice(bytes.as_ref()).ok(),
            _ => None,
        }
    }

    async fn send_server_json(
        socket: &mut tokio_tungstenite::WebSocketStream<TcpStream>,
        value: &Value,
    ) {
        let _ = socket.send(Message::text(value.to_string())).await;
    }

    async fn close_server_socket(socket: &mut tokio_tungstenite::WebSocketStream<TcpStream>) {
        let _ = socket.close(None).await;
    }

    // accept_hdr_async 的 Err 侧固定为 Response（约 136B），测试夹具无优化空间。
    #[allow(clippy::result_large_err)]
    async fn handle_relay_connection(stream: TcpStream, state: Arc<Mutex<RelayState>>) {
        let uri_slot: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let captured = uri_slot.clone();
        let Ok(mut socket) = tokio_tungstenite::accept_hdr_async(
            stream,
            move |request: &Request, response: Response| {
                *captured.lock().unwrap() = Some(request.uri().to_string());
                Ok(response)
            },
        )
        .await
        else {
            return;
        };
        {
            let mut state = state.lock().unwrap();
            state.sockets_opened += 1;
            if let Some(uri) = uri_slot.lock().unwrap().take() {
                state.uris.push(uri);
            }
        }

        // 首个 JSON 帧必须是 auth_init（客户端在 open 后立即发）。
        let mut auth_init = None;
        while let Some(message) = socket.next().await {
            let Ok(message) = message else {
                break;
            };
            if let Some(value) = json_message(message) {
                state.lock().unwrap().client_frames.push(value.clone());
                if value.get("type").and_then(Value::as_str) == Some("auth_init") {
                    auth_init = Some(value);
                    break;
                }
            }
        }
        let Some(auth_init) = auth_init else {
            return;
        };
        let sid = auth_init
            .get("device_sid")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();

        // 单 owner：同 sid 的新连接在旧 socket 关闭前一律被拒（官方 KICKED 行为）。
        // 这条模型让「disconnect 后立即 connect」的重叠窗口可以被测试捕获。
        let connection_id = {
            let mut state = state.lock().unwrap();
            state.next_connection_id += 1;
            let id = state.next_connection_id;
            if state.owner.contains_key(&sid) {
                state.kicks_sent += 1;
                None
            } else {
                state.owner.insert(sid.clone(), id);
                Some(id)
            }
        };
        let Some(connection_id) = connection_id else {
            send_server_json(&mut socket, &json!({"type": "error", "code": "KICKED"})).await;
            close_server_socket(&mut socket).await;
            state.lock().unwrap().connections_closed += 1;
            return;
        };
        let _owner = OwnerGuard {
            state: state.clone(),
            sid: sid.clone(),
            connection_id,
        };

        let script = state.lock().unwrap().script.clone();

        if let Some(payload) = script.data_before_ack.clone() {
            send_server_json(&mut socket, &json!({"type": "data", "payload": payload})).await;
        }
        if let Some(gate) = script.ack_gate.clone() {
            let _ = gate.acquire().await;
        }

        let mut matched = match script.handshake {
            HandshakeMode::Kicked => {
                send_server_json(&mut socket, &json!({"type": "error", "code": "KICKED"})).await;
                close_server_socket(&mut socket).await;
                state.lock().unwrap().connections_closed += 1;
                return;
            }
            mode => {
                let pair_status = if mode == HandshakeMode::Matched {
                    "matched"
                } else {
                    "waiting"
                };
                let mut ack = json!({"type": "auth_ack", "pair_status": pair_status});
                match mode {
                    HandshakeMode::WrongSidWaiting => {
                        ack["device_sid"] = json!("synthetic-sid-wrong");
                    }
                    HandshakeMode::MissingSidWaiting => {}
                    _ => {
                        ack["device_sid"] = json!(sid);
                    }
                }
                send_server_json(&mut socket, &ack).await;
                mode == HandshakeMode::Matched
            }
        };
        if matched {
            if let Some(size) = script.oversized_after_match {
                let blob = "x".repeat(size);
                let frame = json!({"type": "data", "payload": {"blob": blob}});
                send_server_json(&mut socket, &frame).await;
            }
            if let Some(payload) = script.data_after_match.clone() {
                send_server_json(&mut socket, &json!({"type": "data", "payload": payload})).await;
            }
            if let Some(count) = script.data_burst_after_match {
                if let Some(gate) = &script.data_burst_gate {
                    let _ = gate.acquire().await;
                }
                // 连发多帧：消费端停摆时容量 1 的队列必然溢出（Data 不得阻塞 actor）。
                for seq in 0..count {
                    send_server_json(
                        &mut socket,
                        &json!({"type": "data", "payload": {"burstSeq": seq}}),
                    )
                    .await;
                }
            }
            if script.close_after_match {
                close_server_socket(&mut socket).await;
                state.lock().unwrap().connections_closed += 1;
                return;
            }
        }

        if matched && script.stall_after_match {
            // 半开连接：socket 保持打开但不再读取（客户端写满缓冲后阻塞）。
            std::future::pending::<()>().await;
        }

        let mut heartbeat_count = 0usize;
        while let Some(message) = socket.next().await {
            let Ok(message) = message else {
                break;
            };
            match message {
                Message::Close(_) => break,
                Message::Text(_) | Message::Binary(_) => {}
                _ => continue,
            }
            let Some(value) = json_message(message) else {
                continue;
            };
            state.lock().unwrap().client_frames.push(value.clone());
            match value.get("type").and_then(Value::as_str) {
                Some("pair_status_query") => {
                    heartbeat_count += 1;
                    state.lock().unwrap().heartbeats += 1;
                    if let Some(threshold) = script.kick_after_heartbeats {
                        if heartbeat_count >= threshold {
                            send_server_json(
                                &mut socket,
                                &json!({"type": "error", "code": "KICKED"}),
                            )
                            .await;
                            close_server_socket(&mut socket).await;
                            state.lock().unwrap().connections_closed += 1;
                            return;
                        }
                    }
                    let reply = match script.match_after_heartbeats {
                        Some(threshold) if heartbeat_count >= threshold => HeartbeatReply::Matched,
                        _ => script.heartbeat,
                    };
                    match reply {
                        HeartbeatReply::Waiting => {
                            send_server_json(
                                &mut socket,
                                &json!({"type": "pair_status_ack", "pair_status": "waiting"}),
                            )
                            .await;
                        }
                        HeartbeatReply::Matched => {
                            send_server_json(
                                &mut socket,
                                &json!({"type": "pair_status_ack", "pair_status": "matched"}),
                            )
                            .await;
                            matched = true;
                        }
                        HeartbeatReply::Ignore => {}
                    }
                }
                Some("data") => {
                    let payload = value.get("payload").cloned().unwrap_or(Value::Null);
                    state.lock().unwrap().data_payloads.push(payload);
                }
                _ => {}
            }
        }
        let _ = matched;
        state.lock().unwrap().connections_closed += 1;
    }

    // ───────────────────────── 事件收集 ─────────────────────────

    struct EventLog {
        states: Arc<Mutex<Vec<ConnectionView>>>,
        data: Arc<Mutex<Vec<Value>>>,
        task: JoinHandle<()>,
    }

    impl Drop for EventLog {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    impl EventLog {
        fn start() -> (mpsc::Sender<RelayEvent>, Self) {
            let (sender, mut receiver) = mpsc::channel(128);
            let states = Arc::new(Mutex::new(Vec::new()));
            let data = Arc::new(Mutex::new(Vec::new()));
            let task = tokio::spawn({
                let states = states.clone();
                let data = data.clone();
                async move {
                    while let Some(event) = receiver.recv().await {
                        match event {
                            RelayEvent::State(view) => states.lock().unwrap().push(view),
                            RelayEvent::Data(payload) => data.lock().unwrap().push(payload),
                        }
                    }
                }
            });
            (sender, Self { states, data, task })
        }

        fn states(&self) -> Vec<ConnectionView> {
            self.states.lock().unwrap().clone()
        }

        fn last_state(&self) -> Option<ConnectionView> {
            self.states.lock().unwrap().last().cloned()
        }

        fn data(&self) -> Vec<Value> {
            self.data.lock().unwrap().clone()
        }

        async fn wait_state(
            &self,
            predicate: impl Fn(&ConnectionView) -> bool,
            what: &str,
        ) -> ConnectionView {
            for _ in 0..1000 {
                if let Some(view) = self.states().into_iter().rev().find(|view| predicate(view)) {
                    return view;
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
            panic!("等待状态超时：{what}");
        }

        async fn wait_data(&self, count: usize, what: &str) -> Vec<Value> {
            for _ in 0..1000 {
                let data = self.data();
                if data.len() >= count {
                    return data;
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
            panic!("等待数据超时：{what}");
        }
    }

    // ───────────────────────── 测试辅助 ─────────────────────────

    fn relay_client(
        auth: Arc<AuthService>,
        events: mpsc::Sender<RelayEvent>,
        origin: &str,
    ) -> RelayClient {
        RelayClient::with_endpoint(auth, events, origin.to_string())
    }

    fn relay_client_with_timing(
        auth: Arc<AuthService>,
        events: mpsc::Sender<RelayEvent>,
        origin: &str,
        timing: RelayTiming,
    ) -> RelayClient {
        RelayClient::with_endpoint_timing(auth, events, origin.to_string(), timing)
    }

    fn query_params(uri: &str) -> HashMap<String, String> {
        let absolute = if uri.starts_with('/') {
            format!("ws://placeholder{uri}")
        } else {
            uri.to_string()
        };
        reqwest::Url::parse(&absolute)
            .expect("fake relay URI 应可解析")
            .query_pairs()
            .into_owned()
            .collect()
    }

    fn assert_secret_free(err: &ZcodeError, secrets: &[&str]) {
        let text = format!("{err} {err:?}");
        for secret in secrets {
            assert!(!text.contains(secret), "错误不得包含 {secret}：{text}");
        }
    }

    // ───────────────────────── 必需断言 1 ─────────────────────────

    /// 两个并发 connect 只开一条 socket，且每连接只取一次 token。
    #[tokio::test]
    async fn concurrent_connect_uses_one_socket() {
        let fake_auth = FakeAuthHttp::start().await;
        let auth = authorized_service(&fake_auth).await;
        let fake_relay = FakeRelay::start(RelayScript::default()).await;
        let gate = fake_relay.hold_ack();
        let (events, log) = EventLog::start();
        let client = Arc::new(relay_client(auth, events, &fake_relay.origin));

        let first = tokio::spawn({
            let client = client.clone();
            async move { client.connect(route(Some(SYNTHETIC_MID))).await }
        });
        let second = tokio::spawn({
            let client = client.clone();
            async move { client.connect(route(Some(SYNTHETIC_MID))).await }
        });

        wait_until(|| fake_relay.sockets_opened() == 1, "首条 socket 建立").await;
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        let sockets_opened_for_two_connects = fake_relay.sockets_opened();
        assert_eq!(sockets_opened_for_two_connects, 1);

        gate.add_permits(1);
        let first_view = first.await.expect("任务不应 panic").expect("首个 connect");
        let second_view = second
            .await
            .expect("任务不应 panic")
            .expect("第二个 connect");
        assert_eq!(first_view.state, ConnectionState::Connecting);
        assert_eq!(first_view.generation, second_view.generation);
        assert_eq!(fake_relay.sockets_opened(), 1);
        assert_eq!(fake_auth.token_count(), 1);
        assert_eq!(
            log.last_state().map(|view| view.state),
            Some(ConnectionState::Connecting)
        );

        client.disconnect().await;
    }

    // ───────────────────────── 必需断言 2 ─────────────────────────

    /// waiting 是合法配对前态，不能当作人工批准/已配对。
    #[tokio::test]
    async fn waiting_is_not_human_approval() {
        let fake_auth = FakeAuthHttp::start().await;
        let auth = authorized_service(&fake_auth).await;
        let fake_relay = FakeRelay::start(RelayScript::default()).await;
        let (events, log) = EventLog::start();
        let client = relay_client(auth, events, &fake_relay.origin);

        let view = client
            .connect(route(Some(SYNTHETIC_MID)))
            .await
            .expect("waiting 应建立连接");
        let waiting_connection_is_paired = view.is_paired();
        assert!(!waiting_connection_is_paired);
        assert_eq!(view.state, ConnectionState::Connecting);

        let observed = log
            .wait_state(
                |view| view.state == ConnectionState::Connecting,
                "connecting",
            )
            .await;
        assert_eq!(observed.state, ConnectionState::Connecting);
        assert!(!observed.is_paired());
        client.disconnect().await;
    }

    // ───────────────────────── 必需断言 3 ─────────────────────────

    /// KICKED 立即冲突终态，零自动重连、零后续心跳。
    #[tokio::test]
    async fn kicked_is_terminal() {
        let fake_auth = FakeAuthHttp::start().await;
        let auth = authorized_service(&fake_auth).await;
        let fake_relay = FakeRelay::start(RelayScript {
            handshake: HandshakeMode::Kicked,
            ..RelayScript::default()
        })
        .await;
        let (events, log) = EventLog::start();
        let client = relay_client_with_timing(
            auth,
            events,
            &fake_relay.origin,
            fast_timing(
                Duration::from_millis(20),
                Duration::from_millis(100),
                Duration::from_secs(5),
            ),
        );

        let err = client
            .connect(route(Some(SYNTHETIC_MID)))
            .await
            .expect_err("KICKED 必须终态失败");
        assert_eq!(err.code, codes::CONFLICT);
        let view = log
            .wait_state(|view| view.state == ConnectionState::Conflict, "conflict")
            .await;
        assert_eq!(view.state, ConnectionState::Conflict);
        assert_eq!(view.reason_code.as_deref(), Some(codes::CONFLICT));

        tokio::time::sleep(Duration::from_millis(120)).await;
        let reconnects_after_kicked = fake_relay.sockets_opened().saturating_sub(1);
        assert_eq!(reconnects_after_kicked, 0);
        assert_eq!(fake_relay.heartbeats(), 0, "KICKED 后不得再发心跳");
    }

    // ───────────────────────── 必需断言 4 ─────────────────────────

    /// 未 paired 时发送返回错误且写零 data 帧。
    #[tokio::test]
    async fn unpaired_cannot_send_data() {
        let fake_auth = FakeAuthHttp::start().await;
        let auth = authorized_service(&fake_auth).await;
        let fake_relay = FakeRelay::start(RelayScript::default()).await;
        let (events, _log) = EventLog::start();
        let client = relay_client(auth, events, &fake_relay.origin);

        let view = client
            .connect(route(Some(SYNTHETIC_MID)))
            .await
            .expect("waiting 应建立连接");
        assert!(!view.is_paired());
        let err = client
            .send_data(json!({"hello": "world"}))
            .await
            .expect_err("未配对发送必须失败");
        assert_eq!(err.code, codes::NOT_READY);

        tokio::time::sleep(Duration::from_millis(30)).await;
        let unpaired_data_frames = fake_relay.data_payloads().len();
        assert_eq!(unpaired_data_frames, 0);
        let data_frames = fake_relay
            .client_frames()
            .into_iter()
            .filter(|frame| frame.get("type").and_then(Value::as_str) == Some("data"))
            .count();
        assert_eq!(data_frames, 0);
        client.disconnect().await;
    }

    // ───────────────────────── 必需断言 5 ─────────────────────────

    /// 15s（测试注入短窗）无 pair_status_ack → offline 并断连接；关闭后零心跳、零重连。
    #[tokio::test]
    async fn heartbeat_missing_ack_is_offline_without_reconnect() {
        let fake_auth = FakeAuthHttp::start().await;
        let auth = authorized_service(&fake_auth).await;
        let fake_relay = FakeRelay::start(RelayScript {
            heartbeat: HeartbeatReply::Ignore,
            ..RelayScript::default()
        })
        .await;
        let (events, log) = EventLog::start();
        let client = relay_client_with_timing(
            auth,
            events,
            &fake_relay.origin,
            fast_timing(
                Duration::from_millis(20),
                Duration::from_millis(100),
                Duration::from_secs(5),
            ),
        );

        let view = client
            .connect(route(Some(SYNTHETIC_MID)))
            .await
            .expect("waiting 应建立连接");
        assert!(!view.is_paired());
        assert!(fake_relay.heartbeats() == 0, "心跳只应在 auth_ack 之后开始");

        let after_15s_without_pair_status = log
            .wait_state(
                |view| view.state == ConnectionState::Offline,
                "心跳超时 offline",
            )
            .await;
        assert_eq!(
            after_15s_without_pair_status.state,
            ConnectionState::Offline
        );

        let heartbeat_at_close = fake_relay.heartbeats();
        assert!(heartbeat_at_close >= 1, "超时前应已发出心跳");
        tokio::time::sleep(Duration::from_millis(120)).await;
        let heartbeat_after_close = fake_relay.heartbeats().saturating_sub(heartbeat_at_close);
        assert_eq!(heartbeat_after_close, 0);
        assert_eq!(fake_relay.sockets_opened(), 1);
    }

    // ───────────────────────── 其余生命周期覆盖 ─────────────────────────

    /// SID 回显不符：连接被拒绝，且客户端零后续帧（不发心跳/数据）。
    #[tokio::test]
    async fn sid_echo_mismatch_rejects() {
        let fake_auth = FakeAuthHttp::start().await;
        let auth = authorized_service(&fake_auth).await;
        let fake_relay = FakeRelay::start(RelayScript {
            handshake: HandshakeMode::WrongSidWaiting,
            ..RelayScript::default()
        })
        .await;
        let (events, log) = EventLog::start();
        let client = relay_client(auth, events, &fake_relay.origin);

        let err = client
            .connect(route(Some(SYNTHETIC_MID)))
            .await
            .expect_err("SID 回显不符必须拒绝");
        assert_eq!(err.code, codes::UNKNOWN);
        let view = log
            .wait_state(|view| view.state == ConnectionState::Unknown, "unknown")
            .await;
        assert_eq!(view.state, ConnectionState::Unknown);

        tokio::time::sleep(Duration::from_millis(40)).await;
        let frames = fake_relay.client_frames();
        let after_auth_init = frames
            .iter()
            .filter(|frame| frame.get("type").and_then(Value::as_str) != Some("auth_init"))
            .count();
        assert_eq!(after_auth_init, 0, "拒绝后不得再发任何帧");
        assert_eq!(fake_relay.sockets_opened(), 1);
    }

    /// auth_ack 完全缺少 device_sid：同样拒绝（回显是硬要求），零后续帧。
    #[tokio::test]
    async fn missing_sid_ack_rejects() {
        let fake_auth = FakeAuthHttp::start().await;
        let auth = authorized_service(&fake_auth).await;
        let fake_relay = FakeRelay::start(RelayScript {
            handshake: HandshakeMode::MissingSidWaiting,
            ..RelayScript::default()
        })
        .await;
        let (events, log) = EventLog::start();
        let client = relay_client(auth, events, &fake_relay.origin);

        let err = client
            .connect(route(Some(SYNTHETIC_MID)))
            .await
            .expect_err("缺少 SID 回显必须拒绝");
        assert_eq!(err.code, codes::UNKNOWN);
        log.wait_state(|view| view.state == ConnectionState::Unknown, "unknown")
            .await;
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(
            fake_relay
                .client_frames()
                .iter()
                .filter(|frame| frame.get("type").and_then(Value::as_str) != Some("auth_init"))
                .count(),
            0
        );
    }

    /// 网络掉线（配对后被断开）→ offline，零重连。
    #[tokio::test]
    async fn network_drop_is_offline() {
        let fake_auth = FakeAuthHttp::start().await;
        let auth = authorized_service(&fake_auth).await;
        let fake_relay = FakeRelay::start(RelayScript {
            handshake: HandshakeMode::Matched,
            close_after_match: true,
            ..RelayScript::default()
        })
        .await;
        let (events, log) = EventLog::start();
        let client = relay_client(auth, events, &fake_relay.origin);

        let view = client
            .connect(route(Some(SYNTHETIC_MID)))
            .await
            .expect("matched 应建立连接");
        assert!(view.is_paired());
        log.wait_state(|view| view.state == ConnectionState::Paired, "paired")
            .await;
        let offline = log
            .wait_state(|view| view.state == ConnectionState::Offline, "offline")
            .await;
        assert_eq!(offline.state, ConnectionState::Offline);
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert_eq!(fake_relay.sockets_opened(), 1);
    }

    /// 缺 mid 仍可连接，但 waiting 不得被当作 paired；auth_init 形状/秒级时间戳正确。
    #[tokio::test]
    async fn missing_mid_still_connects_but_is_not_paired() {
        let fake_auth = FakeAuthHttp::start().await;
        let auth = authorized_service(&fake_auth).await;
        let fake_relay = FakeRelay::start(RelayScript::default()).await;
        let (events, _log) = EventLog::start();
        let client = relay_client(auth, events, &fake_relay.origin);

        let view = client
            .connect(route(None))
            .await
            .expect("缺 mid 也应连上 relay");
        assert_eq!(view.state, ConnectionState::Connecting);
        assert!(!view.is_paired());

        let uris = fake_relay.uris();
        let params = query_params(&uris[0]);
        assert_eq!(
            params.get("token").map(String::as_str),
            Some(SYNTHETIC_TOKEN_1)
        );
        assert!(!params.contains_key("mid"), "缺省 mid 不得写入升级 URL");
        assert_eq!(
            uris[0].split('?').next().unwrap_or_default(),
            OFFICIAL_RELAY_WS_PATH
        );

        let frames = fake_relay.client_frames();
        let auth_init = frames
            .iter()
            .find(|frame| frame.get("type").and_then(Value::as_str) == Some("auth_init"))
            .expect("必须发送 auth_init");
        assert_eq!(auth_init["device_sid"], SYNTHETIC_SID);
        assert_eq!(auth_init["meta"]["platform"], "tuvis");
        let client_ts = auth_init["client_ts"]
            .as_u64()
            .expect("client_ts 必须是整数");
        assert!(
            client_ts < 10_000_000_000,
            "client_ts 必须是 epoch 秒而不是毫秒"
        );
        assert!(client_ts + 5 >= now_secs(), "client_ts 不得落后当前时间");
        client.disconnect().await;
    }

    /// 每次 connect 现取新 token（不缓存、不复用旧 token）。
    #[tokio::test]
    async fn each_connect_mints_a_new_token() {
        let fake_auth = FakeAuthHttp::start().await;
        fake_auth.set_tokens(&[SYNTHETIC_TOKEN_1, SYNTHETIC_TOKEN_2]);
        let auth = authorized_service(&fake_auth).await;
        let fake_relay = FakeRelay::start(RelayScript {
            handshake: HandshakeMode::Matched,
            ..RelayScript::default()
        })
        .await;
        let (events, _log) = EventLog::start();
        let client = relay_client(auth, events, &fake_relay.origin);

        assert!(client
            .connect(route(Some(SYNTHETIC_MID)))
            .await
            .expect("首次连接")
            .is_paired());
        client.disconnect().await;
        wait_until(|| fake_relay.connections_closed() >= 1, "首条 socket 关闭").await;

        assert!(client
            .connect(route(Some(SYNTHETIC_MID)))
            .await
            .expect("第二次连接")
            .is_paired());
        assert_eq!(fake_auth.token_count(), 2);
        let tokens: Vec<Option<String>> = fake_relay
            .uris()
            .iter()
            .map(|uri| query_params(uri).get("token").cloned())
            .collect();
        assert_eq!(tokens.len(), 2);
        assert_eq!(tokens[0].as_deref(), Some(SYNTHETIC_TOKEN_1));
        assert_eq!(tokens[1].as_deref(), Some(SYNTHETIC_TOKEN_2));
        assert_ne!(tokens[0], tokens[1]);
        client.disconnect().await;
    }

    /// 已过期的账号 JWT：在任何 HTTP 请求之前 needs_auth，且零 socket。
    #[tokio::test]
    async fn expired_token_requires_auth() {
        let fake_auth = FakeAuthHttp::start().await;
        fake_auth.set_jwt(expired_jwt());
        let auth = authorized_service(&fake_auth).await;
        let fake_relay = FakeRelay::start(RelayScript::default()).await;
        let (events, log) = EventLog::start();
        let client = relay_client(auth, events, &fake_relay.origin);

        let err = client
            .connect(route(Some(SYNTHETIC_MID)))
            .await
            .expect_err("过期凭据必须 needs_auth");
        assert_eq!(err.code, codes::NEEDS_AUTH);
        assert_eq!(fake_auth.token_count(), 0, "过期凭据不得发起 token 请求");
        let view = log
            .wait_state(
                |view| view.state == ConnectionState::NeedsAuth,
                "needs_auth",
            )
            .await;
        assert_eq!(view.state, ConnectionState::NeedsAuth);
        assert_eq!(fake_relay.sockets_opened(), 0);
    }

    /// 已配对时重复 connect：复用同一条 socket、不再取 token。
    #[tokio::test]
    async fn duplicate_connect_reuses_live_socket() {
        let fake_auth = FakeAuthHttp::start().await;
        let auth = authorized_service(&fake_auth).await;
        let fake_relay = FakeRelay::start(RelayScript {
            handshake: HandshakeMode::Matched,
            ..RelayScript::default()
        })
        .await;
        let (events, _log) = EventLog::start();
        let client = relay_client(auth, events, &fake_relay.origin);

        let first = client
            .connect(route(Some(SYNTHETIC_MID)))
            .await
            .expect("首次连接");
        let second = client
            .connect(route(Some(SYNTHETIC_MID)))
            .await
            .expect("重复 connect");
        assert!(first.is_paired());
        assert_eq!(first, second);
        assert_eq!(fake_relay.sockets_opened(), 1);
        assert_eq!(fake_auth.token_count(), 1);
        client.disconnect().await;
    }

    /// disconnect：推进 generation、offline、取消计时器（关闭后零心跳）。
    #[tokio::test]
    async fn disconnect_clears_timers() {
        let fake_auth = FakeAuthHttp::start().await;
        let auth = authorized_service(&fake_auth).await;
        let fake_relay = FakeRelay::start(RelayScript::default()).await;
        let (events, log) = EventLog::start();
        let client = relay_client_with_timing(
            auth,
            events,
            &fake_relay.origin,
            fast_timing(
                Duration::from_millis(20),
                Duration::from_secs(5),
                Duration::from_secs(5),
            ),
        );

        let before = client
            .connect(route(Some(SYNTHETIC_MID)))
            .await
            .expect("waiting 应建立连接");
        wait_until(|| fake_relay.heartbeats() >= 1, "心跳启动").await;
        client.disconnect().await;
        let after = client.view();
        assert_eq!(after.state, ConnectionState::Offline);
        assert!(
            after.generation > before.generation,
            "断开必须推进 generation"
        );
        log.wait_state(|view| view.state == ConnectionState::Offline, "offline")
            .await;

        wait_until(|| fake_relay.connections_closed() >= 1, "socket 关闭").await;
        let heartbeats_at_close = fake_relay.heartbeats();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(fake_relay.heartbeats(), heartbeats_at_close);
        assert_eq!(fake_relay.sockets_opened(), 1);
    }

    /// 迟到的 token 结果（已经现取但代际已变）不得建立活连接。
    #[tokio::test]
    async fn late_connect_after_generation_change_is_discarded() {
        let fake_auth = FakeAuthHttp::start().await;
        let auth = authorized_service(&fake_auth).await;
        let fake_relay = FakeRelay::start(RelayScript::default()).await;
        let gate = fake_auth.hold_next_token();
        let (events, log) = EventLog::start();
        let client = Arc::new(relay_client(auth, events, &fake_relay.origin));

        let pending = tokio::spawn({
            let client = client.clone();
            async move { client.connect(route(Some(SYNTHETIC_MID))).await }
        });
        wait_until(|| fake_auth.token_count() == 1, "token 请求在途").await;

        client.disconnect().await;
        gate.add_permits(1);
        let err = pending
            .await
            .expect("任务不应 panic")
            .expect_err("旧代际连接结果必须丢弃");
        assert_eq!(err.code, codes::STALE_GENERATION);

        tokio::time::sleep(Duration::from_millis(40)).await;
        assert_eq!(fake_relay.sockets_opened(), 0, "代际已变后不得开 socket");
        assert_eq!(
            log.last_state().map(|view| view.state),
            Some(ConnectionState::Offline)
        );
    }

    /// 迟到的握手结果（disconnect 后 ack 才到）不得回退状态/产生 paired 事件。
    #[tokio::test]
    async fn late_handshake_after_disconnect_is_discarded() {
        let fake_auth = FakeAuthHttp::start().await;
        let auth = authorized_service(&fake_auth).await;
        let fake_relay = FakeRelay::start(RelayScript::default()).await;
        let gate = fake_relay.hold_ack();
        let (events, log) = EventLog::start();
        let client = Arc::new(relay_client(auth, events, &fake_relay.origin));

        let pending = tokio::spawn({
            let client = client.clone();
            async move { client.connect(route(Some(SYNTHETIC_MID))).await }
        });
        wait_until(
            || {
                fake_relay.sockets_opened() == 1
                    && fake_relay
                        .client_frames()
                        .iter()
                        .any(|frame| frame.get("type").and_then(Value::as_str) == Some("auth_init"))
            },
            "握手在途",
        )
        .await;

        client.disconnect().await;
        gate.add_permits(1);
        let err = pending
            .await
            .expect("任务不应 panic")
            .expect_err("旧代际握手结果必须丢弃");
        assert_eq!(err.code, codes::STALE_GENERATION);

        tokio::time::sleep(Duration::from_millis(40)).await;
        assert_eq!(fake_relay.sockets_opened(), 1);
        assert!(
            !log.states()
                .iter()
                .any(|view| view.state == ConnectionState::Paired),
            "旧代际不得产生 paired 事件"
        );
        assert_eq!(
            log.last_state().map(|view| view.state),
            Some(ConnectionState::Offline)
        );
    }

    /// 30s 路由窗（测试注入短窗）无 matched → offline，零重连。
    #[tokio::test]
    async fn pair_window_timeout_is_offline_without_reconnect() {
        let fake_auth = FakeAuthHttp::start().await;
        let auth = authorized_service(&fake_auth).await;
        let fake_relay = FakeRelay::start(RelayScript {
            heartbeat: HeartbeatReply::Ignore,
            ..RelayScript::default()
        })
        .await;
        let (events, log) = EventLog::start();
        let client = relay_client_with_timing(
            auth,
            events,
            &fake_relay.origin,
            fast_timing(
                Duration::from_secs(5),
                Duration::from_secs(5),
                Duration::from_millis(80),
            ),
        );

        let view = client
            .connect(route(Some(SYNTHETIC_MID)))
            .await
            .expect("waiting 应建立连接");
        assert!(!view.is_paired());
        let offline = log
            .wait_state(
                |view| view.state == ConnectionState::Offline,
                "路由窗 offline",
            )
            .await;
        assert_eq!(offline.state, ConnectionState::Offline);
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert_eq!(fake_relay.sockets_opened(), 1);
    }

    /// waiting 后由心跳 pair_status_ack 升级为 matched（唯一 paired 来源）。
    #[tokio::test]
    async fn heartbeat_matched_upgrades_waiting_to_paired() {
        let fake_auth = FakeAuthHttp::start().await;
        let auth = authorized_service(&fake_auth).await;
        let fake_relay = FakeRelay::start(RelayScript {
            heartbeat: HeartbeatReply::Waiting,
            match_after_heartbeats: Some(2),
            ..RelayScript::default()
        })
        .await;
        let (events, log) = EventLog::start();
        let client = relay_client_with_timing(
            auth,
            events,
            &fake_relay.origin,
            fast_timing(
                Duration::from_millis(10),
                Duration::from_secs(5),
                Duration::from_secs(5),
            ),
        );

        let view = client
            .connect(route(Some(SYNTHETIC_MID)))
            .await
            .expect("waiting 应建立连接");
        assert!(!view.is_paired());
        let paired = log
            .wait_state(|view| view.is_paired(), "heartbeat paired")
            .await;
        assert_eq!(paired.state, ConnectionState::Paired);
        assert!(fake_relay.heartbeats() >= 2);
        client.disconnect().await;
    }

    /// 数据帧只在 paired 后上报（配对前的 data 帧忽略）。
    #[tokio::test]
    async fn data_events_only_when_paired() {
        let fake_auth = FakeAuthHttp::start().await;
        let auth = authorized_service(&fake_auth).await;
        let fake_relay = FakeRelay::start(RelayScript {
            handshake: HandshakeMode::Matched,
            data_before_ack: Some(json!({"pre": "ignored"})),
            data_after_match: Some(json!({"post": "delivered"})),
            ..RelayScript::default()
        })
        .await;
        let (events, log) = EventLog::start();
        let client = relay_client(auth, events, &fake_relay.origin);

        assert!(client
            .connect(route(Some(SYNTHETIC_MID)))
            .await
            .expect("matched 应建立连接")
            .is_paired());
        let data = log.wait_data(1, "paired data").await;
        assert_eq!(data.len(), 1);
        assert_eq!(data[0], json!({"post": "delivered"}));
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(log.data().len(), 1, "配对前的 data 帧不得上报");
        client.disconnect().await;
    }

    /// 错误（Display/Debug）不含 token/SID/MID/回环地址/WS 原文/Bearer。
    #[tokio::test]
    async fn errors_never_contain_secrets() {
        let secrets = [
            SYNTHETIC_TOKEN_1,
            SYNTHETIC_SID,
            SYNTHETIC_MID,
            "127.0.0.1",
            "ws://",
            "wss://",
            "Bearer",
            "synthetic-upstream",
        ];

        // 401：AUTH 失败只映射 needs_auth
        let fake_auth = FakeAuthHttp::start().await;
        let auth = authorized_service(&fake_auth).await;
        fake_auth.set_token_status(401);
        let fake_relay = FakeRelay::start(RelayScript::default()).await;
        let (events, log) = EventLog::start();
        let client = relay_client(auth, events, &fake_relay.origin);
        let err = client
            .connect(route(Some(SYNTHETIC_MID)))
            .await
            .expect_err("401 必须失败");
        assert_eq!(err.code, codes::NEEDS_AUTH);
        assert_secret_free(&err, &secrets);
        log.wait_state(
            |view| view.state == ConnectionState::NeedsAuth,
            "needs_auth",
        )
        .await;

        // WS 连接被拒：只映射 offline，不回显 endpoint
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("临时端口");
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let fake_auth = FakeAuthHttp::start().await;
        let auth = authorized_service(&fake_auth).await;
        let (events, _log) = EventLog::start();
        let client = relay_client(auth, events, &format!("ws://127.0.0.1:{port}"));
        let err = client
            .connect(route(Some(SYNTHETIC_MID)))
            .await
            .expect_err("连接拒绝必须失败");
        assert_eq!(err.code, codes::OFFLINE);
        assert_secret_free(&err, &secrets);
    }

    /// 生产时序与官方源码一致；心跳 jitter 落在 4,000–6,000ms。
    #[test]
    fn official_timing_matches_source() {
        let timing = RelayTiming::official();
        assert_eq!(timing.heartbeat_interval, Duration::from_millis(5_000));
        assert_eq!(timing.heartbeat_jitter, Duration::from_millis(1_000));
        assert_eq!(timing.ack_timeout, Duration::from_millis(15_000));
        assert_eq!(timing.pair_window, Duration::from_secs(30));
        assert_eq!(timing.connect_timeout, Duration::from_millis(15_000));
        assert_eq!(timing.shutdown_wait, Duration::from_millis(15_000));
        for _ in 0..64 {
            let delay = jittered_heartbeat_delay(&timing);
            assert!(delay >= Duration::from_millis(4_000));
            assert!(delay <= Duration::from_millis(6_000));
        }
    }

    /// 生产 URL 形状：wss + 官方主机/路径 + token；mid 条件性附加。
    #[test]
    fn production_url_shape() {
        let with_mid = build_relay_url(
            OFFICIAL_RELAY_WS_ORIGIN,
            SYNTHETIC_TOKEN_1,
            &route(Some(SYNTHETIC_MID)),
        )
        .expect("URL 应可构造");
        let parsed = reqwest::Url::parse(&with_mid).expect("URL 应合法");
        assert_eq!(parsed.scheme(), "wss");
        assert_eq!(parsed.host_str(), Some("zcode.z.ai"));
        assert_eq!(parsed.path(), OFFICIAL_RELAY_WS_PATH);
        let params = query_params(&with_mid);
        assert_eq!(
            params.get("token").map(String::as_str),
            Some(SYNTHETIC_TOKEN_1)
        );
        assert_eq!(params.get("mid").map(String::as_str), Some(SYNTHETIC_MID));

        let without_mid =
            build_relay_url(OFFICIAL_RELAY_WS_ORIGIN, SYNTHETIC_TOKEN_1, &route(None))
                .expect("URL 应可构造");
        assert!(!query_params(&without_mid).contains_key("mid"));
        let blank_mid = build_relay_url(
            OFFICIAL_RELAY_WS_ORIGIN,
            SYNTHETIC_TOKEN_1,
            &route(Some("   ")),
        )
        .expect("URL 应可构造");
        assert!(!query_params(&blank_mid).contains_key("mid"));
    }

    /// 目标只能来自已保存的官方链接；mid/name 缺失或空白时按缺失处理。
    #[test]
    fn device_route_from_saved_url() {
        let url = format!(
            "https://zcode.z.ai/remote/v4?sid={SYNTHETIC_SID}&mid={SYNTHETIC_MID}&name=%E5%85%94%E5%AD%90"
        );
        let route = DeviceRoute::from_saved_url(&url).expect("官方链接应可解析");
        assert_eq!(route.sid, SYNTHETIC_SID);
        assert_eq!(route.mid.as_deref(), Some(SYNTHETIC_MID));
        assert_eq!(route.label.as_deref(), Some("兔子"));

        let no_mid = format!("https://zcode.z.ai/remote/v5?sid={SYNTHETIC_SID}&mid=%20");
        let route = DeviceRoute::from_saved_url(&no_mid).expect("官方链接应可解析");
        assert_eq!(route.mid, None);
        assert_eq!(route.label, None);

        let err = match DeviceRoute::from_saved_url(&format!(
            "http://zcode.z.ai/remote/v4?sid={SYNTHETIC_SID}"
        )) {
            Ok(_) => panic!("非 https 链接必须拒绝"),
            Err(err) => err,
        };
        assert_eq!(err.code, codes::NEEDS_CONFIG);
    }

    /// wire DTO：state 为 snake_case，字段为 camelCase。
    #[test]
    fn connection_view_serializes_wire_shape() {
        let view = ConnectionView {
            state: ConnectionState::NeedsAuth,
            generation: 7,
            reason_code: Some(codes::NEEDS_AUTH.to_string()),
            device_label: Some("Synthetic Device".to_string()),
        };
        let json = serde_json::to_value(&view).expect("应可序列化");
        assert_eq!(json["state"], "needs_auth");
        assert_eq!(json["generation"], 7);
        assert_eq!(json["reasonCode"], "needs_auth");
        assert_eq!(json["deviceLabel"], "Synthetic Device");
        assert!(!view.is_paired());
    }

    /// 配对后 send_data 才写帧；帧形状为官方 data 信封，client_ts 为秒。
    #[tokio::test]
    async fn send_data_after_paired_writes_official_frame() {
        let fake_auth = FakeAuthHttp::start().await;
        let auth = authorized_service(&fake_auth).await;
        let fake_relay = FakeRelay::start(RelayScript {
            handshake: HandshakeMode::Matched,
            ..RelayScript::default()
        })
        .await;
        let (events, _log) = EventLog::start();
        let client = relay_client(auth, events, &fake_relay.origin);

        assert!(client
            .connect(route(Some(SYNTHETIC_MID)))
            .await
            .expect("matched 应建立连接")
            .is_paired());
        client
            .send_data(json!({"action": "synthetic"}))
            .await
            .expect("配对后发送应成功");
        wait_until(|| fake_relay.data_payloads().len() == 1, "data 帧到达").await;
        assert_eq!(
            fake_relay.data_payloads()[0],
            json!({"action": "synthetic"})
        );

        let frames = fake_relay.client_frames();
        let data_frame = frames
            .iter()
            .find(|frame| frame.get("type").and_then(Value::as_str) == Some("data"))
            .expect("必须写出 data 帧");
        let client_ts = data_frame["client_ts"].as_u64().expect("data client_ts");
        assert!(client_ts < 10_000_000_000);
        client.disconnect().await;
    }

    // ───────────────────────── 修复轮 1：owner／活性／上限回归 ─────────────────────────

    /// 已有活连接时换目标：必须 conflict（零新 socket、零新 token），显式断开后才能连。
    #[tokio::test]
    async fn route_mismatch_requires_explicit_disconnect() {
        let fake_auth = FakeAuthHttp::start().await;
        fake_auth.set_tokens(&[SYNTHETIC_TOKEN_1, SYNTHETIC_TOKEN_2]);
        let auth = authorized_service(&fake_auth).await;
        let fake_relay = FakeRelay::start(RelayScript {
            heartbeat: HeartbeatReply::Matched,
            ..RelayScript::default()
        })
        .await;
        let gate = fake_relay.hold_ack();
        let (events, log) = EventLog::start();
        let client = Arc::new(relay_client_with_timing(
            auth,
            events,
            &fake_relay.origin,
            fast_timing(
                Duration::from_millis(10),
                Duration::from_secs(5),
                Duration::from_secs(5),
            ),
        ));

        let route_a = route_for(SYNTHETIC_SID, Some(SYNTHETIC_MID), "Device A");
        let route_b = route_for("synthetic-sid-0002", Some(SYNTHETIC_MID), "Device B");

        // A 握手在途（ack 被挂起）：B 必须被单飞锁挡住，不得插队。
        let first = tokio::spawn({
            let client = client.clone();
            let route_a = route_a.clone();
            async move { client.connect(route_a).await }
        });
        wait_until(
            || {
                fake_relay.sockets_opened() == 1
                    && fake_relay
                        .client_frames()
                        .iter()
                        .any(|frame| frame.get("type").and_then(Value::as_str) == Some("auth_init"))
            },
            "A 握手在途",
        )
        .await;
        let second = tokio::spawn({
            let client = client.clone();
            let route_b = route_b.clone();
            async move { client.connect(route_b).await }
        });
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(!second.is_finished(), "同 role 单飞：A 握手期间 B 不得插队");

        gate.add_permits(1);
        let first_view = first.await.expect("任务不应 panic").expect("A 应建立连接");
        assert_eq!(first_view.state, ConnectionState::Connecting);
        let err = second
            .await
            .expect("任务不应 panic")
            .expect_err("换目标必须显式 disconnect");
        assert_eq!(err.code, codes::CONFLICT);
        assert_eq!(fake_relay.sockets_opened(), 1, "换目标不得开新 socket");
        assert_eq!(fake_auth.token_count(), 1, "换目标不得取新 token");
        assert_eq!(client.view().device_label.as_deref(), Some("Device A"));

        // A 经心跳升级为 Paired 后，换目标仍然是 conflict（A 原样保留且可用）。
        log.wait_state(|view| view.is_paired(), "A paired").await;
        let err = client
            .connect(route_b.clone())
            .await
            .expect_err("已配对时换目标同样必须先断开");
        assert_eq!(err.code, codes::CONFLICT);
        assert_eq!(fake_relay.sockets_opened(), 1);
        assert_eq!(fake_auth.token_count(), 1);
        client
            .send_data(json!({"target": "A"}))
            .await
            .expect("A 仍可发数据");
        wait_until(|| fake_relay.data_payloads().len() == 1, "A 数据帧").await;

        // 显式断开后，B 才能建立连接。
        client.disconnect().await;
        gate.add_permits(1);
        let b_view = client.connect(route_b).await.expect("断开后 B 应可连接");
        assert_eq!(b_view.device_label.as_deref(), Some("Device B"));
        assert_eq!(fake_relay.sockets_opened(), 2);
        assert_eq!(fake_auth.token_count(), 2);
        client.disconnect().await;
    }

    /// disconnect 必须等 actor 收尸：紧随的 connect 不得与旧 socket 重叠而被官方 KICK。
    #[tokio::test]
    async fn disconnect_then_connect_does_not_race_owner() {
        let fake_auth = FakeAuthHttp::start().await;
        fake_auth.set_tokens(&[SYNTHETIC_TOKEN_1, SYNTHETIC_TOKEN_2]);
        let auth = authorized_service(&fake_auth).await;
        let fake_relay = FakeRelay::start(RelayScript {
            handshake: HandshakeMode::Matched,
            ..RelayScript::default()
        })
        .await;
        let (events, _log) = EventLog::start();
        let client = relay_client(auth, events, &fake_relay.origin);

        assert!(client
            .connect(route(Some(SYNTHETIC_MID)))
            .await
            .expect("首连")
            .is_paired());
        client.disconnect().await;
        assert_eq!(
            client.actors_finished(),
            1,
            "disconnect 返回时旧 actor 必须已退出（旧 socket 已关闭）"
        );

        let second = client
            .connect(route(Some(SYNTHETIC_MID)))
            .await
            .expect("断开后立即重连");
        assert!(second.is_paired(), "重连不得被旧 owner KICK");
        assert_eq!(fake_relay.kicks_sent(), 0);
        assert_eq!(fake_relay.sockets_opened(), 2);
        client.disconnect().await;
    }

    /// fake 单 owner 模型自检：同 sid 旧 socket 未关闭时，新 socket 必须被 KICKED。
    #[tokio::test]
    async fn fake_single_owner_kicks_second_socket() {
        let fake_relay = FakeRelay::start(RelayScript::default()).await;
        let mut first = raw_auth_socket(&fake_relay.origin, SYNTHETIC_SID).await;
        let ack = tokio::time::timeout(Duration::from_secs(2), first.next())
            .await
            .expect("首条 ack 超时")
            .expect("首条帧")
            .expect("首条帧可读");
        let ack = json_message(ack).expect("auth_ack 是 JSON");
        assert_eq!(ack["type"], "auth_ack");

        let mut second = raw_auth_socket(&fake_relay.origin, SYNTHETIC_SID).await;
        let kicked = tokio::time::timeout(Duration::from_secs(2), second.next())
            .await
            .expect("第二条应被拒")
            .expect("第二条帧")
            .expect("第二条帧可读");
        let kicked = json_message(kicked).expect("error 帧是 JSON");
        assert_eq!(kicked["type"], "error");
        assert_eq!(kicked["code"], "KICKED");
        assert_eq!(fake_relay.kicks_sent(), 1);
    }

    /// 终态 State 不得被有界队列静默丢弃：队列满时 `disconnect` 必须等消费端腾位，
    /// drain 后仍能收到 Offline（旧实现 `try_send` 丢掉终态并立刻返回）。
    #[tokio::test]
    async fn full_state_queue_backpressures_disconnect_until_offline_is_queued() {
        let fake_auth = FakeAuthHttp::start().await;
        let auth = authorized_service(&fake_auth).await;
        // waiting 握手只产生一条 State（Connecting），容量 1 恰好留满。
        let fake_relay = FakeRelay::start(RelayScript::default()).await;
        let (events, mut receiver) = mpsc::channel(1);
        let client = Arc::new(relay_client(auth, events, &fake_relay.origin));

        let view = tokio::time::timeout(
            Duration::from_secs(2),
            client.connect(route(Some(SYNTHETIC_MID))),
        )
        .await
        .expect("waiting 握手不得被事件队列拖死")
        .expect("waiting 应建立连接");
        assert_eq!(view.state, ConnectionState::Connecting);

        let disconnect = tokio::spawn({
            let client = client.clone();
            async move { client.disconnect().await }
        });
        // 消费者停摆：Offline 必须被背压住（等队列腾位），而不是静默丢弃后立刻返回。
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(
            !disconnect.is_finished(),
            "队列满时 Offline 必须背压等待消费端，不得 try_send 丢弃"
        );

        let queued = recv_state(&mut receiver).await;
        assert_eq!(queued.state, ConnectionState::Connecting, "握手状态在队首");

        tokio::time::timeout(Duration::from_secs(2), disconnect)
            .await
            .expect("消费端腾位后 disconnect 必须完成")
            .expect("disconnect 任务不得 panic");
        let offline = recv_state(&mut receiver).await;
        assert_eq!(
            offline.state,
            ConnectionState::Offline,
            "终态 Offline 不得被队列丢弃"
        );
    }

    /// 真实入站 Close 遇到满事件队列时，未启动的写仍须先结算为确证零写。
    #[tokio::test]
    async fn c01_inbound_close_backpressure_settles_unstarted_write_before_state_drains() {
        let fake_auth = FakeAuthHttp::start().await;
        let auth = authorized_service(&fake_auth).await;
        let fake_relay = FakeRelay::start(RelayScript {
            handshake: HandshakeMode::Matched,
            close_after_match: true,
            ..RelayScript::default()
        })
        .await;
        let (events, mut receiver) = mpsc::channel(1);
        let client = relay_client(auth, events.clone(), &fake_relay.origin);
        let generation = client.view().generation;
        client.shared.lock().view.state = ConnectionState::Paired;
        events
            .try_send(RelayEvent::State(client.view()))
            .expect("填满事件通道");
        let socket = raw_auth_socket(&fake_relay.origin, "c01-close-backpressure").await;
        let (sink, source) = socket.split();
        let (commands, commands_rx) = mpsc::channel(1);
        let (shutdown, shutdown_rx) = oneshot::channel();
        let paired = Arc::new(AtomicBool::new(true));
        let (_closed_tx, closed) = tokio::sync::watch::channel(false);
        client.shared.lock().live = Some(Arc::new(LiveConnection {
            paired: paired.clone(),
            commands,
            shutdown: Mutex::new(Some(shutdown)),
            closed,
        }));
        let mut result = client
            .enqueue_guarded_data(
                Some(generation),
                json!({"probe": "must-not-write"}),
                Arc::new(|| None),
            )
            .expect("生产写入口应接受排队命令");
        let mut task = ConnectionTask {
            shared: client.shared.clone(),
            sink,
            source,
            device: route_for("c01-close-backpressure", None, "Raw"),
            generation,
            paired,
            commands: commands_rx,
            shutdown: shutdown_rx,
            handshake: None,
            closed: None,
            terminal: false,
        };
        let driver = tokio::spawn(async move {
            let message = loop {
                let message = task
                    .source
                    .next()
                    .await
                    .expect("收到真实 Close")
                    .expect("Close 可读");
                if matches!(message, Message::Close(_)) {
                    break message;
                }
            };
            let mut session = SessionState {
                authenticated: true,
                matched: true,
                auth_deadline: None,
                pair_deadline: None,
                heartbeat_due: None,
                ack_deadline: None,
            };
            if !handle_incoming(&mut task, message, &mut session).await {
                task.drain_unstarted_commands();
            }
        });
        wait_until(
            || client.view().state == ConnectionState::Offline,
            "入站 Close 已进入终态",
        )
        .await;
        let early = tokio::time::timeout(Duration::from_millis(200), &mut result).await;
        // 即使断言失败也先腾出队列，避免残留被背压的 actor。
        let _ = receiver.recv().await.expect("排空原状态");
        tokio::time::timeout(Duration::from_secs(2), driver)
            .await
            .expect("终态应完成")
            .expect("driver 不得 panic");
        let terminal = recv_state(&mut receiver).await;
        assert_eq!(terminal.state, ConnectionState::Offline);
        assert!(fake_relay.data_payloads().is_empty(), "未启动写必须零帧");
        let error = early
            .expect("终态事件背压期间，未启动写必须已结算")
            .expect("不得丢弃写回执")
            .expect_err("未启动写必须拒绝");
        assert_eq!(error.code, codes::NOT_READY);
    }

    /// 关闭接收端后，先前取得的 permit 仍可提交；终态不能遗漏这条未写命令。
    #[tokio::test]
    async fn c01_inbound_close_settles_command_submitted_through_outstanding_permit() {
        let fake_auth = FakeAuthHttp::start().await;
        let auth = authorized_service(&fake_auth).await;
        let fake_relay = FakeRelay::start(RelayScript {
            handshake: HandshakeMode::Matched,
            close_after_match: true,
            ..RelayScript::default()
        })
        .await;
        let (events, mut receiver) = mpsc::channel(1);
        let client = relay_client(auth, events.clone(), &fake_relay.origin);
        let generation = client.view().generation;
        client.shared.lock().view.state = ConnectionState::Paired;
        events
            .try_send(RelayEvent::State(client.view()))
            .expect("填满事件通道");
        let socket = raw_auth_socket(&fake_relay.origin, "c01-close-permit").await;
        let (sink, source) = socket.split();
        let (commands, commands_rx) = mpsc::channel(1);
        let permit = commands
            .clone()
            .reserve_owned()
            .await
            .expect("先取得 permit");
        let (_shutdown, shutdown_rx) = oneshot::channel();
        let mut task = ConnectionTask {
            shared: client.shared.clone(),
            sink,
            source,
            device: route_for("c01-close-permit", None, "Raw"),
            generation,
            paired: Arc::new(AtomicBool::new(true)),
            commands: commands_rx,
            shutdown: shutdown_rx,
            handshake: None,
            closed: None,
            terminal: false,
        };
        let driver = tokio::spawn(async move {
            let message = loop {
                let message = task
                    .source
                    .next()
                    .await
                    .expect("真实 Close")
                    .expect("帧可读");
                if matches!(message, Message::Close(_)) {
                    break message;
                }
            };
            let mut session = SessionState {
                authenticated: true,
                matched: true,
                auth_deadline: None,
                pair_deadline: None,
                heartbeat_due: None,
                ack_deadline: None,
            };
            if !handle_incoming(&mut task, message, &mut session).await {
                task.drain_unstarted_commands();
            }
        });
        let closed = tokio::time::timeout(Duration::from_millis(500), async {
            while !commands.is_closed() {
                tokio::task::yield_now().await;
            }
        })
        .await;
        let (reply, mut result) = oneshot::channel();
        permit.send(Command::SendData {
            generation,
            payload: json!({"probe":"late-permit"}),
            pre_write_recheck: None,
            pre_write_qualification: None,
            envelope_id: None,
            reply,
        });
        let early = tokio::time::timeout(Duration::from_millis(200), &mut result).await;
        let _ = receiver.recv().await.expect("排空原状态");
        tokio::time::timeout(Duration::from_secs(2), driver)
            .await
            .expect("driver 完成")
            .expect("driver 不 panic");
        let terminal = recv_state(&mut receiver).await;
        assert_eq!(terminal.state, ConnectionState::Offline);
        assert!(
            fake_relay.data_payloads().is_empty(),
            "permit 命令不得上 wire"
        );
        closed.expect("通知终态前必须关闭写队列");
        let receipt = early
            .expect("终态通知前必须结算 permit 写")
            .expect("回执不得丢失");
        assert!(
            !receipt.accepted,
            "未启动写必须回执 accepted=false（确证零写）"
        );
        let error = receipt.result.expect_err("未启动写须拒绝");
        assert_eq!(error.code, codes::NOT_READY);
    }

    /// Data 溢出必须显式置位 lag 且不阻塞连接 actor（消费端停摆时连发两帧）。
    #[tokio::test]
    async fn data_overflow_sets_lag_without_blocking_actor() {
        let fake_auth = FakeAuthHttp::start().await;
        let auth = authorized_service(&fake_auth).await;
        let fake_relay = FakeRelay::start(RelayScript {
            handshake: HandshakeMode::Matched,
            data_burst_after_match: Some(2),
            ..RelayScript::default()
        })
        .await;
        // 容量 1：把握手的两条 State 先取空，随后两帧 data 必然撞满队列。
        let (events, mut receiver) = mpsc::channel(1);
        let client = Arc::new(relay_client(auth, events, &fake_relay.origin));
        let lag = client.lag_watcher();

        let connect = tokio::spawn({
            let client = client.clone();
            async move { client.connect(route(Some(SYNTHETIC_MID))).await }
        });
        assert_eq!(
            recv_state(&mut receiver).await.state,
            ConnectionState::Connecting
        );
        assert_eq!(
            recv_state(&mut receiver).await.state,
            ConnectionState::Paired
        );
        tokio::time::timeout(Duration::from_secs(2), connect)
            .await
            .expect("握手不得被事件队列拖死")
            .expect("connect 任务不得 panic")
            .expect("matched 应建立连接");

        // 消费端保持停摆：第一帧入队（满），第二帧溢出 → lag 置位。
        wait_until(|| lag.take(), "Data 溢出置位 lag").await;

        // Data 溢出不得卡死 actor：已配对连接仍可写帧。
        tokio::time::timeout(
            Duration::from_secs(2),
            client.send_data(json!({"probe": "lag"})),
        )
        .await
        .expect("Data 溢出不得阻塞连接 actor")
        .expect("溢出后写帧仍应成功");
        wait_until(
            || {
                fake_relay
                    .data_payloads()
                    .iter()
                    .any(|p| p["probe"] == "lag")
            },
            "溢出后 actor 仍处理写命令",
        )
        .await;
        assert_eq!(client.view().state, ConnectionState::Paired);
    }

    /// 溢出后的投影尚未作废时，即使队列已排空，写前守卫仍须视为有未应用入站。
    #[tokio::test]
    async fn c01_data_overflow_keeps_write_guard_closed_until_projection_invalidated() {
        let fake_auth = FakeAuthHttp::start().await;
        let auth = authorized_service(&fake_auth).await;
        let burst_gate = Arc::new(Semaphore::new(0));
        let fake_relay = FakeRelay::start(RelayScript {
            handshake: HandshakeMode::Matched,
            data_burst_after_match: Some(2),
            data_burst_gate: Some(burst_gate.clone()),
            ..RelayScript::default()
        })
        .await;
        let (events, mut receiver) = mpsc::channel(1);
        let client = Arc::new(relay_client(auth, events, &fake_relay.origin));
        let lag = client.lag_watcher();
        let connect = tokio::spawn({
            let client = client.clone();
            async move { client.connect(route(Some(SYNTHETIC_MID))).await }
        });
        assert_eq!(
            recv_state(&mut receiver).await.state,
            ConnectionState::Connecting
        );
        assert_eq!(
            recv_state(&mut receiver).await.state,
            ConnectionState::Paired
        );
        connect.await.expect("connect 任务").expect("配对成功");
        burst_gate.add_permits(1);
        tokio::time::timeout(Duration::from_secs(2), lag.changed())
            .await
            .expect("必须发生溢出");
        assert!(matches!(receiver.recv().await, Some(RelayEvent::Data(_))));
        client
            .pending_inbound_counter()
            .fetch_sub(1, Ordering::SeqCst);
        assert_eq!(client.pending_inbound_counter().load(Ordering::SeqCst), 0);
        assert!(
            client.has_unapplied_inbound(),
            "丢失帧已不在计数中，但旧投影尚未作废，不得允许写前守卫放行"
        );
    }

    /// 事件接收端消失时，`send_state` 的 Closed 分支不得把 connect/disconnect 挂死。
    #[tokio::test]
    async fn dropped_event_receiver_never_blocks_connect_or_disconnect() {
        let fake_auth = FakeAuthHttp::start().await;
        let auth = authorized_service(&fake_auth).await;
        let fake_relay = FakeRelay::start(RelayScript {
            handshake: HandshakeMode::Matched,
            ..RelayScript::default()
        })
        .await;
        // 容量 1 且接收端立即 drop：所有 State 发送都命中 Closed（无消费者可等）。
        let (events, receiver) = mpsc::channel(1);
        drop(receiver);
        let client = relay_client(auth, events, &fake_relay.origin);

        let view = tokio::time::timeout(
            Duration::from_secs(2),
            client.connect(route(Some(SYNTHETIC_MID))),
        )
        .await
        .expect("接收端已 drop 时 connect 不得挂死")
        .expect("matched 应建立连接");
        assert!(view.is_paired());

        tokio::time::timeout(Duration::from_secs(2), client.disconnect())
            .await
            .expect("接收端已 drop 时 disconnect 不得挂死");
        assert_eq!(client.view().state, ConnectionState::Offline);
    }

    /// 超过 1MiB 的入站帧在 JSON 解析前拒绝：unsupported_protocol 终态、零 Data。
    #[tokio::test]
    async fn oversized_inbound_frame_is_rejected() {
        let fake_auth = FakeAuthHttp::start().await;
        let auth = authorized_service(&fake_auth).await;
        let fake_relay = FakeRelay::start(RelayScript {
            handshake: HandshakeMode::Matched,
            oversized_after_match: Some(MAX_INBOUND_FRAME_BYTES + 4096),
            ..RelayScript::default()
        })
        .await;
        let (events, log) = EventLog::start();
        let client = relay_client(auth, events, &fake_relay.origin);

        client
            .connect(route(Some(SYNTHETIC_MID)))
            .await
            .expect("握手本身应完成");
        let rejected = log
            .wait_state(
                |view| view.reason_code.as_deref() == Some(codes::UNSUPPORTED_PROTOCOL),
                "超限帧拒绝",
            )
            .await;
        assert_eq!(rejected.state, ConnectionState::Unknown);
        wait_until(|| fake_relay.connections_closed() >= 1, "超限后关闭 socket").await;
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(log.data().is_empty(), "超限帧不得上报 Data");
    }

    /// **C-2（首次接纳边界）**：writer 等在 `poll_ready`、尚未接纳时换代，
    /// 旧代动作必须零帧，且 `disconnect` **不得**等待该未接纳的写。
    ///
    /// 受控传输缝把生产 writer 冻结在「已入队、真实 sink 尚未接纳」：
    /// - 修复前（在途计数 + disconnect 等归零）`disconnect` 会被未接纳的写拖住，
    ///   放行后该帧仍会写进旧 socket；
    /// - 修复后换代与接纳共用 `state` 锁：放行后 writer 看到新代际，`start_send`
    ///   不发生（`accepted == 0`），宿主一帧都收不到。
    #[tokio::test]
    async fn c2_disconnect_while_waiting_for_transport_acceptance_writes_nothing() {
        let fake_auth = FakeAuthHttp::start().await;
        let auth = authorized_service(&fake_auth).await;
        let fake_relay = FakeRelay::start(RelayScript {
            handshake: HandshakeMode::Matched,
            ..RelayScript::default()
        })
        .await;
        let (events, _log) = EventLog::start();
        let patient = Arc::new(relay_client(auth, events, &fake_relay.origin));
        let control = Arc::new(WriteControl::closed());
        patient.set_write_control(Some(control.clone()));

        assert!(patient
            .connect(route(Some(SYNTHETIC_MID)))
            .await
            .expect("matched 应建立连接")
            .is_paired());
        let generation = patient.view().generation;

        let writer = tokio::spawn({
            let patient = patient.clone();
            async move {
                patient
                    .send_sequenced_data(json!({"c2": "gated-before-accept"}), None)
                    .await
            }
        });
        wait_until(
            || control.blocked() >= 1,
            "writer 必须停在首次接纳前的传输闸门",
        )
        .await;
        assert_eq!(control.accepted(), 0, "停在 poll_ready 时不得接纳任何帧");

        // 换代不得等这条未接纳的写：generation 立即推进。
        let disconnect = tokio::spawn({
            let patient = patient.clone();
            async move { patient.disconnect().await }
        });
        wait_until(
            || patient.view().generation == generation + 1,
            "disconnect 必须独立推进代际（不得等待未接纳写）",
        )
        .await;

        control.release();
        let (may_have_written, result) = tokio::time::timeout(Duration::from_secs(5), writer)
            .await
            .expect("writer 不得挂死")
            .expect("writer 任务不得 panic");
        assert!(!may_have_written, "资格失效的旧代写必须确证零写");
        assert_eq!(
            result.expect_err("旧代际写必须被拒").code,
            codes::STALE_GENERATION
        );
        let _ = tokio::time::timeout(Duration::from_secs(5), disconnect)
            .await
            .expect("disconnect 必须收尸完成");

        assert_eq!(
            control.accepted(),
            0,
            "资格失效发生在首次接纳之前 → transport 零接纳"
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(
            fake_relay.data_payloads().is_empty(),
            "旧代写不得有任何帧到达宿主"
        );
    }

    /// **C-2（健康路径）**：释放闸门后恰好接纳一帧、到达宿主一帧，不重投。
    #[tokio::test]
    async fn c2_healthy_write_is_accepted_exactly_once() {
        let fake_auth = FakeAuthHttp::start().await;
        let auth = authorized_service(&fake_auth).await;
        let fake_relay = FakeRelay::start(RelayScript {
            handshake: HandshakeMode::Matched,
            ..RelayScript::default()
        })
        .await;
        let (events, _log) = EventLog::start();
        let patient = Arc::new(relay_client(auth, events, &fake_relay.origin));
        let control = Arc::new(WriteControl::closed());
        patient.set_write_control(Some(control.clone()));

        assert!(patient
            .connect(route(Some(SYNTHETIC_MID)))
            .await
            .expect("matched 应建立连接")
            .is_paired());

        let writer = tokio::spawn({
            let patient = patient.clone();
            async move {
                patient
                    .send_sequenced_data(json!({"c2": "healthy-once"}), None)
                    .await
            }
        });
        wait_until(
            || control.blocked() >= 1,
            "writer 必须停在首次接纳前的传输闸门",
        )
        .await;
        assert_eq!(control.accepted(), 0, "闸门未开时不得接纳");
        control.release();
        let (may_have_written, result) = tokio::time::timeout(Duration::from_secs(5), writer)
            .await
            .expect("writer 不得挂死")
            .expect("writer 任务不得 panic");
        assert!(may_have_written, "健康写必须按已写结算");
        result.expect("健康写必须成功");
        assert_eq!(control.accepted(), 1, "健康写必须在首次接纳点恰好接纳一次");
        wait_until(
            || fake_relay.data_payloads().len() == 1,
            "健康帧必须到达宿主",
        )
        .await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(fake_relay.data_payloads().len(), 1, "健康写不得重复写出");
        assert_eq!(control.accepted(), 1, "健康写不得重投");
        patient.disconnect().await;
    }

    /// **C-2 / C01**：桥级资格复核必须发生在 readiness **之后**的首次接纳点。
    ///
    /// 冻结期间把复核结论从「放行」改为「拒绝」（模拟排队/等传输期间回合或队列
    /// 漂移），放行后必须零接纳。若复核仍在入队时执行（旧位置），本帧会被写出、
    /// `accepted` 变 1 —— 该断言直接钉住复核位置。
    #[tokio::test]
    async fn c2_guarded_recheck_runs_at_acceptance_not_at_enqueue() {
        let fake_auth = FakeAuthHttp::start().await;
        let auth = authorized_service(&fake_auth).await;
        let fake_relay = FakeRelay::start(RelayScript {
            handshake: HandshakeMode::Matched,
            ..RelayScript::default()
        })
        .await;
        let (events, _log) = EventLog::start();
        let patient = relay_client(auth, events, &fake_relay.origin);
        let control = Arc::new(WriteControl::closed());
        patient.set_write_control(Some(control.clone()));

        assert!(patient
            .connect(route(Some(SYNTHETIC_MID)))
            .await
            .expect("matched 应建立连接")
            .is_paired());

        let verdict = Arc::new(Mutex::new(None::<&'static str>));
        let recheck: Arc<dyn Fn() -> Option<&'static str> + Send + Sync> = {
            let verdict = verdict.clone();
            Arc::new(move || *verdict.lock().expect("裁决锁"))
        };
        let receiver = patient
            .enqueue_guarded_data(None, json!({"c2": "guarded-drift"}), recheck)
            .expect("已配对时必须能入队");
        wait_until(|| control.blocked() >= 1, "守卫写必须停在首次接纳前").await;
        assert_eq!(control.accepted(), 0, "入队/等传输期间不得接纳");

        // 等传输期间资格失效（队列/回合/覆盖漂移）。
        *verdict.lock().expect("裁决锁") = Some("write_eligibility_changed");
        control.release();

        let result = tokio::time::timeout(Duration::from_secs(5), receiver)
            .await
            .expect("writer 回执不得挂死")
            .expect("writer 通道不得断");
        assert_eq!(
            result.expect_err("资格在接纳点失效必须零帧拒绝").code,
            codes::NOT_READY
        );
        assert_eq!(
            control.accepted(),
            0,
            "复核拒绝必须在 start_send 之前 → transport 零接纳"
        );
        assert_eq!(
            RelaySink::skipped_outbound(&patient)
                .expect("生产实现必须提供欠账计数")
                .load(Ordering::SeqCst),
            1,
            "拒绝帧必须登记序号欠账（与旧写前拒绝同一记账）"
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(fake_relay.data_payloads().is_empty(), "被拒帧不得到达宿主");
        patient.disconnect().await;
    }

    /// **C-2（接纳后失败）**：`start_send` 已把帧交给 transport 后 flush 失败/超时，
    /// 只能按未知（`may_have_written = true`）结算，不得报零写、不得重投。
    #[tokio::test]
    async fn c2_flush_failure_after_acceptance_is_unknown_and_never_resent() {
        let fake_auth = FakeAuthHttp::start().await;
        let auth = authorized_service(&fake_auth).await;
        let fake_relay = FakeRelay::start(RelayScript {
            handshake: HandshakeMode::Matched,
            heartbeat: HeartbeatReply::Matched,
            stall_after_match: true,
            ..RelayScript::default()
        })
        .await;
        let (events, _log) = EventLog::start();
        let timing = RelayTiming {
            send_timeout: Duration::from_millis(500),
            ..fast_timing(
                Duration::from_secs(1),
                Duration::from_secs(5),
                Duration::from_secs(5),
            )
        };
        let patient = relay_client_with_timing(auth, events, &fake_relay.origin, timing);
        let control = Arc::new(WriteControl::open());
        patient.set_write_control(Some(control.clone()));

        assert!(patient
            .connect(route(Some(SYNTHETIC_MID)))
            .await
            .expect("matched 应建立连接")
            .is_paired());

        // 4MiB 帧：对端停止读取 → start_send 入队（接纳）后 flush 阻塞到超时。
        let payload = json!({"blob": "z".repeat(4 * 1024 * 1024)});
        let (may_have_written, result) = tokio::time::timeout(
            Duration::from_secs(5),
            patient.send_sequenced_data(payload, None),
        )
        .await
        .expect("writer 必须在上限内收口");
        assert!(
            may_have_written,
            "接纳后的 flush 失败必须按未知（可能已写）结算，不得报零写"
        );
        assert_eq!(
            result.expect_err("flush 失败必须回 Err").code,
            codes::OFFLINE
        );
        assert_eq!(
            control.accepted(),
            1,
            "flush 失败前帧必须已在首次接纳点交给 transport 一次"
        );
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(
            control.accepted(),
            1,
            "接纳后的失败不得重投（接纳次数不得增长）"
        );
        assert_eq!(
            patient.view().state,
            ConnectionState::Offline,
            "flush 失败必须收口为离线终态"
        );
        assert!(
            fake_relay.data_payloads().is_empty(),
            "对端停止读取时不得把「接纳」伪报为已送达"
        );
        let _ = patient.disconnect().await;
    }

    /// **C-2 / Major 4**：就绪超时发生在首次接纳之前 → 回执 `accepted=false`
    /// （确证零写）；`offline` 只表达连接结果，不得再被当成「可能已写」。
    #[tokio::test]
    async fn c2_readiness_timeout_reports_zero_acceptance() {
        let fake_auth = FakeAuthHttp::start().await;
        let auth = authorized_service(&fake_auth).await;
        let fake_relay = FakeRelay::start(RelayScript {
            handshake: HandshakeMode::Matched,
            ..RelayScript::default()
        })
        .await;
        let (events, _log) = EventLog::start();
        let timing = RelayTiming {
            send_timeout: Duration::from_millis(80),
            ..fast_timing(
                Duration::from_secs(1),
                Duration::from_secs(5),
                Duration::from_secs(5),
            )
        };
        let patient = relay_client_with_timing(auth, events, &fake_relay.origin, timing);
        let control = Arc::new(WriteControl::closed());
        patient.set_write_control(Some(control.clone()));
        assert!(patient
            .connect(route(Some(SYNTHETIC_MID)))
            .await
            .expect("matched 应建立连接")
            .is_paired());

        // 闸门保持关闭超过 send_timeout：本帧从未被接纳。
        let (accepted, result) = tokio::time::timeout(
            Duration::from_secs(5),
            patient.send_sequenced_data(json!({"c2": "readiness-timeout"}), None),
        )
        .await
        .expect("writer 必须在上限内收口");
        assert!(!accepted, "就绪超时不得报已接纳（必须确证零写）");
        assert_eq!(
            result.expect_err("就绪超时必须回 Err").code,
            codes::OFFLINE,
            "连接结果仍是 offline，但接纳事实由 accepted=false 单独表达"
        );
        assert_eq!(control.accepted(), 0, "就绪超时不得有任何接纳");
        assert!(
            fake_relay.data_payloads().is_empty(),
            "就绪超时不得写出任何帧"
        );
    }
    #[tokio::test]
    async fn send_path_rechecks_generation_before_write() {
        let fake_auth = FakeAuthHttp::start().await;
        fake_auth.set_tokens(&[SYNTHETIC_TOKEN_1, SYNTHETIC_TOKEN_2]);
        let auth = authorized_service(&fake_auth).await;
        let fake_relay = FakeRelay::start(RelayScript {
            handshake: HandshakeMode::Matched,
            ..RelayScript::default()
        })
        .await;
        let (events, _log) = EventLog::start();
        let client = relay_client(auth, events, &fake_relay.origin);

        assert!(client
            .connect(route(Some(SYNTHETIC_MID)))
            .await
            .expect("matched 应建立连接")
            .is_paired());
        client.disconnect().await;
        let generation = client.view().generation;

        // 用一条独立 socket（不同 sid，避免 owner 干扰）直接驱动 actor 写路径。
        let raw_sid = "synthetic-sid-raw";
        let socket = raw_auth_socket(&fake_relay.origin, raw_sid).await;
        let (sink, source) = socket.split();
        let (commands, commands_rx) = mpsc::channel(1);
        let (_shutdown, shutdown_rx) = oneshot::channel();
        let mut task = ConnectionTask {
            shared: client.shared.clone(),
            sink,
            source,
            device: route_for(raw_sid, None, "Raw"),
            generation,
            paired: Arc::new(AtomicBool::new(true)),
            commands: commands_rx,
            shutdown: shutdown_rx,
            handshake: None,
            closed: None,
            terminal: false,
        };
        let _commands = commands;

        task.send_data_frame(generation, json!({"seq": 1}), true, None, None)
            .await
            .expect("当前代际应写出");
        wait_until(|| fake_relay.data_payloads().len() == 1, "当前代际 data").await;

        client.disconnect().await; // 推进代际（无 live，只换代）
        assert!(client.view().generation > generation);
        let err = task
            .send_data_frame(generation, json!({"seq": 2}), true, None, None)
            .await
            .expect_err("旧代际必须丢帧");
        assert_eq!(err.code, codes::STALE_GENERATION);
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert_eq!(fake_relay.data_payloads().len(), 1, "旧代际不得写帧");
    }

    /// **C01 / R04（review 第 3 轮 Blocker 1）**：写出前的最后一道复核必须能
    /// 拦下「已入队、写 socket 前才到达」的队列漂移。
    ///
    /// 这正是复审给出的可复现时序：帧已进连接命令队列，随后一条连续增量把队列
    /// 改残损，再放行写出。旧实现只核代际与配对，会照写 1 帧。
    #[tokio::test]
    async fn c01_pre_write_recheck_blocks_frame_when_queue_drifted_after_enqueue() {
        let fake_auth = FakeAuthHttp::start().await;
        fake_auth.set_tokens(&[SYNTHETIC_TOKEN_1, SYNTHETIC_TOKEN_2]);
        let auth = authorized_service(&fake_auth).await;
        let fake_relay = FakeRelay::start(RelayScript {
            handshake: HandshakeMode::Matched,
            ..RelayScript::default()
        })
        .await;
        let (events, _log) = EventLog::start();
        let client = relay_client(auth, events, &fake_relay.origin);
        assert!(client
            .connect(route(Some(SYNTHETIC_MID)))
            .await
            .expect("matched 应建立连接")
            .is_paired());
        client.disconnect().await;
        let generation = client.view().generation;

        // 每次断言都用一条独立 socket（不同 sid，避免 owner 干扰）。
        let make_task = |raw_sid: &'static str| {
            let origin = fake_relay.origin.clone();
            let shared = client.shared.clone();
            async move {
                let socket = raw_auth_socket(&origin, raw_sid).await;
                let (sink, source) = socket.split();
                let (commands, commands_rx) = mpsc::channel(1);
                let (_shutdown, shutdown_rx) = oneshot::channel();
                let task = ConnectionTask {
                    shared,
                    sink,
                    source,
                    device: route_for(raw_sid, None, "Raw"),
                    generation,
                    paired: Arc::new(AtomicBool::new(true)),
                    commands: commands_rx,
                    shutdown: shutdown_rx,
                    handshake: None,
                    closed: None,
                    terminal: false,
                };
                (task, commands, _shutdown)
            }
        };

        // ① 无复核：照写（证明本用例不是空断言）。
        let (mut task, _c1, _s1) = make_task("c01-raw-a").await;
        task.send_data_frame(generation, json!({"seq": 1}), true, None, None)
            .await
            .expect("无复核时应写出");
        wait_until(|| fake_relay.data_payloads().len() == 1, "基线 data").await;

        // ② 复核失败（模拟入队后队列被改残损）：零帧。
        let drifted: Arc<dyn Fn() -> Option<&'static str> + Send + Sync> =
            Arc::new(|| Some("queue_identity_changed"));
        let (mut task, _c2, _s2) = make_task("c01-raw-b").await;
        let err = task
            .send_data_frame(generation, json!({"seq": 2}), true, Some(&drifted), None)
            .await
            .expect_err("写出前复核失败必须零帧");
        assert_eq!(err.code, codes::NOT_READY);
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert_eq!(
            fake_relay.data_payloads().len(),
            1,
            "复核拒绝后不得多写一帧"
        );

        // ③ 复核通过：照写。
        let ok: Arc<dyn Fn() -> Option<&'static str> + Send + Sync> = Arc::new(|| None);
        let (mut task, _c3, _s3) = make_task("c01-raw-c").await;
        task.send_data_frame(generation, json!({"seq": 3}), true, Some(&ok), None)
            .await
            .expect("复核通过应写出");
        wait_until(|| fake_relay.data_payloads().len() == 2, "复核通过 data").await;

        client.disconnect().await;
    }

    /// **C01 / R04（review 第 5 轮新增破坏）**：写前复核拒绝的帧不得让对端
    /// 看到序号缺口。
    ///
    /// 对端强制 `seq == previous + 1`。被拒帧在编码时已消耗序号，因此在
    /// `send_data_frame` 里记账，桥在下次编码时按欠账回退。
    #[tokio::test]
    async fn c01_rejected_frame_records_seq_debt_for_next_encoding() {
        let fake_auth = FakeAuthHttp::start().await;
        fake_auth.set_tokens(&[SYNTHETIC_TOKEN_1, SYNTHETIC_TOKEN_2]);
        let auth = authorized_service(&fake_auth).await;
        let fake_relay = FakeRelay::start(RelayScript {
            handshake: HandshakeMode::Matched,
            ..RelayScript::default()
        })
        .await;
        let (events, _log) = EventLog::start();
        let client = relay_client(auth, events, &fake_relay.origin);
        assert!(client
            .connect(route(Some(SYNTHETIC_MID)))
            .await
            .expect("matched 应建立连接")
            .is_paired());
        client.disconnect().await;
        let generation = client.view().generation;

        let socket = raw_auth_socket(&fake_relay.origin, "c01-seq-debt").await;
        let (sink, source) = socket.split();
        let (commands, commands_rx) = mpsc::channel(1);
        let (_shutdown, shutdown_rx) = oneshot::channel();
        let mut task = ConnectionTask {
            shared: client.shared.clone(),
            sink,
            source,
            device: route_for("c01-seq-debt", None, "Raw"),
            generation,
            paired: Arc::new(AtomicBool::new(true)),
            commands: commands_rx,
            shutdown: shutdown_rx,
            handshake: None,
            closed: None,
            terminal: false,
        };
        let _commands = commands;

        // 经 trait 取值（与 bridge 的调用路径一致，不绕固有方法）。
        let debt = RelaySink::skipped_outbound(&client).expect("生产实现必须提供欠账计数");
        assert_eq!(debt.load(Ordering::SeqCst), 0, "初始无欠账");

        let drifted: Arc<dyn Fn() -> Option<&'static str> + Send + Sync> =
            Arc::new(|| Some("queue_identity_changed"));
        let err = task
            .send_data_frame(generation, json!({"seq": 1}), true, Some(&drifted), None)
            .await
            .expect_err("复核失败必须零帧");
        assert_eq!(err.code, codes::NOT_READY);
        assert_eq!(
            debt.load(Ordering::SeqCst),
            1,
            "被拒帧必须登记 1 个序号欠账，供下次编码回退"
        );

        // 复核通过时不再增账。
        let ok: Arc<dyn Fn() -> Option<&'static str> + Send + Sync> = Arc::new(|| None);
        task.send_data_frame(generation, json!({"seq": 2}), true, Some(&ok), None)
            .await
            .expect("复核通过应写出");
        assert_eq!(debt.load(Ordering::SeqCst), 1, "成功写出不增账");

        client.disconnect().await;
    }

    /// **C01（第 6 轮复审）**：闸门必须真的接在生产 `RelaySink` 上。
    ///
    /// 上一轮我犯了三类同类错误：trait 方法没有生产实现覆盖、闭包没调用它、
    /// 改了字段却改错分支。这条直接对"接线"断言，防止再退化。
    #[tokio::test]
    async fn c01_queue_gate_wiring_is_live_on_production_relay() {
        let fake_auth = FakeAuthHttp::start().await;
        fake_auth.set_tokens(&[SYNTHETIC_TOKEN_1, SYNTHETIC_TOKEN_2]);
        let auth = authorized_service(&fake_auth).await;
        let fake_relay = FakeRelay::start(RelayScript {
            handshake: HandshakeMode::Matched,
            ..RelayScript::default()
        })
        .await;
        let (events, _log) = EventLog::start();
        let client = relay_client(auth, events, &fake_relay.origin);

        // ① 生产实现必须覆盖 skipped_outbound（否则 bridge 拿到 None，冲销永不执行）。
        let debt = RelaySink::skipped_outbound(&client);
        assert!(
            debt.is_some(),
            "生产 relay 必须提供序号欠账计数，否则 bridge 的冲销是死代码"
        );

        // ② 入站闸：0 放行、>0 拒发（第 6 轮复审的可执行反例）。
        assert!(
            !RelaySink::has_unapplied_inbound(&client),
            "无待应用入站帧时不得拒发"
        );
        client
            .pending_inbound_counter()
            .store(1, std::sync::atomic::Ordering::SeqCst);
        assert!(
            RelaySink::has_unapplied_inbound(&client),
            "存在待应用入站帧时必须拒发"
        );
        client
            .pending_inbound_counter()
            .store(0, std::sync::atomic::Ordering::SeqCst);

        // ③ 欠账可被 bridge 以 swap(0) 消费。
        debt.expect("counter")
            .store(2, std::sync::atomic::Ordering::SeqCst);
        let consumed = RelaySink::skipped_outbound(&client)
            .expect("counter")
            .swap(0, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(consumed, 2, "欠账必须能被读走并清零");
    }

    /// 已配对后收到 KICKED：Conflict 终态、零重连、心跳停止。
    #[tokio::test]
    async fn paired_kick_is_terminal_and_stops_heartbeats() {
        let fake_auth = FakeAuthHttp::start().await;
        let auth = authorized_service(&fake_auth).await;
        let fake_relay = FakeRelay::start(RelayScript {
            handshake: HandshakeMode::Matched,
            kick_after_heartbeats: Some(2),
            ..RelayScript::default()
        })
        .await;
        let (events, log) = EventLog::start();
        let client = relay_client_with_timing(
            auth,
            events,
            &fake_relay.origin,
            fast_timing(
                Duration::from_millis(10),
                Duration::from_secs(5),
                Duration::from_secs(5),
            ),
        );

        assert!(client
            .connect(route(Some(SYNTHETIC_MID)))
            .await
            .expect("matched 应建立连接")
            .is_paired());
        let conflict = log
            .wait_state(
                |view| view.state == ConnectionState::Conflict,
                "paired KICKED",
            )
            .await;
        assert_eq!(conflict.reason_code.as_deref(), Some(codes::CONFLICT));
        tokio::time::sleep(Duration::from_millis(40)).await;
        let heartbeats_at_close = fake_relay.heartbeats();
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert_eq!(
            fake_relay.heartbeats(),
            heartbeats_at_close,
            "KICKED 后心跳必须停止"
        );
        assert_eq!(fake_relay.sockets_opened(), 1, "KICKED 零自动重连");
        wait_until(
            || fake_relay.connections_closed() >= 1,
            "KICKED 后关闭 socket",
        )
        .await;
    }

    /// 重复 disconnect 只在状态真正变化时发 State（不得重复 Offline）。
    #[tokio::test]
    async fn repeated_disconnect_emits_single_offline() {
        let fake_auth = FakeAuthHttp::start().await;
        let auth = authorized_service(&fake_auth).await;
        let fake_relay = FakeRelay::start(RelayScript::default()).await;
        let (events, log) = EventLog::start();
        let client = relay_client(auth, events, &fake_relay.origin);

        let before = client
            .connect(route(Some(SYNTHETIC_MID)))
            .await
            .expect("waiting 应建立连接");
        client.disconnect().await;
        client.disconnect().await;
        tokio::time::sleep(Duration::from_millis(30)).await;

        let offline_states = log
            .states()
            .into_iter()
            .filter(|view| view.state == ConnectionState::Offline)
            .count();
        assert_eq!(offline_states, 1, "重复断开不得重复发 Offline");
        assert_eq!(
            client.view().generation,
            before.generation + 2,
            "每次断开仍推进代际"
        );
        assert_eq!(fake_relay.sockets_opened(), 1);
    }

    /// 握手上限：对端不 ack 时 connect 有界失败并落 Offline 终态，绝不悬在 connecting。
    #[tokio::test]
    async fn connect_failure_does_not_stay_connecting() {
        let fake_auth = FakeAuthHttp::start().await;
        let auth = authorized_service(&fake_auth).await;
        let fake_relay = FakeRelay::start(RelayScript::default()).await;
        let gate = fake_relay.hold_ack();
        let (events, log) = EventLog::start();
        let timing = RelayTiming {
            connect_timeout: Duration::from_millis(150),
            ..fast_timing(
                Duration::from_secs(1),
                Duration::from_secs(5),
                Duration::from_secs(5),
            )
        };
        let client = relay_client_with_timing(auth, events, &fake_relay.origin, timing);

        let err = tokio::time::timeout(
            Duration::from_secs(2),
            client.connect(route(Some(SYNTHETIC_MID))),
        )
        .await
        .expect("connect 不得无限挂起")
        .expect_err("对端不 ack 必须失败");
        assert_eq!(err.code, codes::OFFLINE);
        assert_eq!(
            client.view().state,
            ConnectionState::Offline,
            "失败后不得停在 connecting"
        );
        assert_eq!(client.view().reason_code.as_deref(), Some(codes::OFFLINE));
        log.wait_state(
            |view| view.state == ConnectionState::Offline,
            "超时 offline",
        )
        .await;

        gate.add_permits(1);
        wait_until(|| fake_relay.connections_closed() >= 1, "超时后关闭 socket").await;
        assert_eq!(fake_relay.sockets_opened(), 1);
        tokio::time::timeout(Duration::from_secs(1), client.disconnect())
            .await
            .expect("失败后 disconnect 应立即返回");
    }

    /// **C01 / R04**：socket 写失败时，writer 回执必须先结算 `offline`（或 `unknown`），
    /// 之后终态 State 才允许被满事件通道排空；旧 socket 的后续写不得再成功。
    ///
    /// 半开 WS 上连发两条 data：第一条撞写超时 → actor 进入终态；第二条虽然已在
    /// `send_data` 入口看到 `paired`，也必须随第一条失败结算，且不得再写新帧。
    /// 事件通道容量 1（由 Connecting 占满）：写失败产生的 Offline 终态必须背压等待，
    /// 消费端 drain 后仍拿到 Offline。
    #[tokio::test]
    async fn c01_write_failure_receipt_settles_before_terminal_state_drains() {
        use tokio::sync::oneshot;

        let fake_auth = FakeAuthHttp::start().await;
        let auth = authorized_service(&fake_auth).await;
        let fake_relay = FakeRelay::start(RelayScript {
            handshake: HandshakeMode::Matched,
            heartbeat: HeartbeatReply::Matched,
            stall_after_match: true,
            ..RelayScript::default()
        })
        .await;
        // 容量 1：握手 Connecting 占满，写失败的 Offline 必须背压等待 drain。
        let (events, mut receiver) = mpsc::channel(1);
        let timing = RelayTiming {
            send_timeout: Duration::from_millis(120),
            ..fast_timing(
                Duration::from_secs(1),
                Duration::from_secs(5),
                Duration::from_secs(5),
            )
        };
        let client = Arc::new(relay_client_with_timing(
            auth,
            events,
            &fake_relay.origin,
            timing,
        ));

        let connect = tokio::spawn({
            let client = client.clone();
            async move { client.connect(route(Some(SYNTHETIC_MID))).await }
        });
        assert_eq!(
            recv_state(&mut receiver).await.state,
            ConnectionState::Connecting,
            "握手 Connecting 占满容量 1 的事件通道"
        );
        let view = tokio::time::timeout(Duration::from_secs(2), connect)
            .await
            .expect("握手不得被满事件通道拖死")
            .expect("connect 任务不得 panic")
            .expect("matched 应建立连接");
        assert_eq!(view.state, ConnectionState::Paired);

        let blob = json!({"blob": "y".repeat(4 * 1024 * 1024)});
        let (first_tx, first_rx) = oneshot::channel();
        let first_writer = tokio::spawn({
            let client = client.clone();
            let payload = blob.clone();
            async move {
                let result = client.send_sequenced_data(payload, None).await;
                let _ = first_tx.send(result);
            }
        });

        // 第一条回执先结算（写失败 → offline/unknown），此时终态 State 尚未被消费。
        let (may_have_written, failure) = tokio::time::timeout(Duration::from_secs(2), first_rx)
            .await
            .expect("writer 回执必须在终态 State drain 前结算")
            .expect("writer 任务不得 panic");
        let failure = failure.expect_err("写失败必须回 Err");
        assert!(
            failure.is(codes::OFFLINE) || failure.is(codes::UNKNOWN),
            "写失败必须回 offline/unknown，实际：{failure:?}"
        );

        // 第二条写：入口仍短暂看到 paired，但同一 actor 串行等待第一条结果后才处理它，
        // 必须沿用失败收口，不得用旧连接再写出新帧。
        let (second_tx, second_rx) = oneshot::channel();
        let second_writer = tokio::spawn({
            let client = client.clone();
            async move {
                let result = client
                    .send_sequenced_data(json!({"after": "failure"}), None)
                    .await;
                let _ = second_tx.send(result);
            }
        });
        let (_, second) = tokio::time::timeout(Duration::from_secs(2), second_rx)
            .await
            .expect("后续写回执必须及时结算")
            .expect("writer 任务不得 panic");
        let second = second.expect_err("失败连接上的后续写不得成功");
        assert!(
            second.is(codes::OFFLINE) || second.is(codes::UNKNOWN) || second.is(codes::NOT_READY),
            "后续写必须失败，实际：{second:?}"
        );
        tokio::time::timeout(Duration::from_secs(2), first_writer)
            .await
            .expect("writer 任务不得挂死")
            .expect("writer 任务不得 panic");
        tokio::time::timeout(Duration::from_secs(2), second_writer)
            .await
            .expect("writer 任务不得挂死")
            .expect("writer 任务不得 panic");
        let _ = may_have_written;

        // 回执已结算：状态视图已切到 Offline，但终态通知若被满队列静默丢弃，
        // 有界 drain 就看不到同代际 Offline（在下面 timeout 处失败）。
        // 先确认视图确实已经离线，避免把「尚未收口」误判为「通知丢失」。
        wait_until(
            || client.view().state == ConnectionState::Offline,
            "写失败后视图转 offline",
        )
        .await;

        // 有界 drain：按序消费陈旧事件，直到拿到与连接同代际的 Offline 终态。
        // 若写失败时 try_send 丢了终态，这里会在超时处失败（而不是误读旧 Paired）。
        let generation = view.generation;
        let mut terminal = None;
        for _ in 0..4 {
            let event = tokio::time::timeout(Duration::from_secs(2), receiver.recv())
                .await
                .expect("终态 Offline 必须仍在事件通道里")
                .expect("事件通道不得提前关闭");
            match event {
                RelayEvent::State(state)
                    if state.state == ConnectionState::Offline
                        && state.generation == generation =>
                {
                    terminal = Some(state);
                    break;
                }
                RelayEvent::State(_) => {}
                RelayEvent::Data(_) => panic!("drain 中不得混入 Data 事件"),
            }
        }
        let terminal = terminal.expect("drain 后必须拿到同代际的 Offline 终态");
        assert_eq!(
            terminal.reason_code.as_deref(),
            Some(codes::OFFLINE),
            "写失败终态原因必须是 offline"
        );
        // 旧连接已关闭，不得再产生新 data 帧（半开 socket 永不读取）。
        tokio::time::sleep(Duration::from_millis(40)).await;
        let data = fake_relay.data_payloads();
        assert!(
            data.iter().all(|payload| payload.get("after").is_none()),
            "失败连接上的后续写不得写出任何帧"
        );
    }

    /// 半开 WS：对端停止读取 → `send_data` 必须在上限内以离线终态返回，
    /// 不得把 actor 无限挂死，也不得以 `not_ready` 冒充排队失败。
    #[tokio::test]
    async fn stalled_write_is_bounded_and_goes_offline() {
        let fake_auth = FakeAuthHttp::start().await;
        let auth = authorized_service(&fake_auth).await;
        let fake_relay = FakeRelay::start(RelayScript {
            handshake: HandshakeMode::Matched,
            heartbeat: HeartbeatReply::Matched,
            stall_after_match: true,
            ..RelayScript::default()
        })
        .await;
        let (events, log) = EventLog::start();
        let timing = RelayTiming {
            send_timeout: Duration::from_millis(120),
            ..fast_timing(
                Duration::from_secs(1),
                Duration::from_secs(5),
                Duration::from_secs(5),
            )
        };
        let client = relay_client_with_timing(auth, events, &fake_relay.origin, timing);
        let view = client
            .connect(route(Some(SYNTHETIC_MID)))
            .await
            .expect("paired");
        assert_eq!(view.state, ConnectionState::Paired);

        // 足够大，确保写满本机 socket 缓冲（对端完全不读）。
        let payload = json!({"blob": "x".repeat(4 * 1024 * 1024)});
        let started = Instant::now();
        let error = tokio::time::timeout(Duration::from_secs(3), client.send_data(payload))
            .await
            .expect("写帧不得无限挂起")
            .expect_err("半开连接必须失败");
        assert!(error.is(codes::OFFLINE), "实际错误：{error:?}");
        assert!(
            started.elapsed() < Duration::from_millis(1_500),
            "写超时必须及时收口"
        );

        log.wait_state(
            |view| view.state == ConnectionState::Offline,
            "半开写失败 → 离线终态",
        )
        .await;
        assert_eq!(client.view().state, ConnectionState::Offline);
    }

    /// 心跳 Pong 回写同样必须有界：对端不读但发 Ping 时，Pong 写不得把 actor
    /// 永久挂在 `handle_incoming`（残留 D1）。
    #[tokio::test]
    async fn pong_write_is_bounded_on_half_open_socket() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            let (_stream, _peer) = listener.accept().await.expect("accept");
            // 半开：连接保持打开但从不读取。
            std::future::pending::<()>().await;
        });
        let stream = TcpStream::connect(addr).await.expect("connect");
        let stream = stream.into_std().expect("std stream");
        stream.set_nonblocking(true).expect("nonblocking");
        let stream = TcpStream::from_std(stream).expect("tokio stream");
        // 先把本端发送缓冲灌满：此后任何写都无法前进（对端永不读取）。
        let chunk = [0u8; 16 * 1024];
        let mut written = 0usize;
        loop {
            loop {
                match stream.try_write(&chunk) {
                    Ok(size) => {
                        written += size;
                        assert!(written < 64 * 1024 * 1024, "发送缓冲未能在有界写入内填满");
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(error) => panic!("填充发送缓冲失败：{error}"),
                }
            }
            // 等在途 ACK 结算后复查：仍写不进才算真正灌满。
            tokio::time::sleep(Duration::from_millis(20)).await;
            match stream.try_write(&[0u8; 1]) {
                Ok(_) => continue,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(error) => panic!("复查发送缓冲失败：{error}"),
            }
        }
        let socket = tokio_tungstenite::WebSocketStream::from_raw_socket(
            tokio_tungstenite::MaybeTlsStream::Plain(stream),
            tokio_tungstenite::tungstenite::protocol::Role::Client,
            None,
        )
        .await;
        let (mut sink, _source) = socket.split();

        let started = Instant::now();
        let bounded = tokio::time::timeout(
            Duration::from_secs(2),
            send_pong_bounded(&mut sink, Vec::new(), Duration::from_millis(80)),
        )
        .await
        .expect("Pong 写不得无限挂起");
        assert!(!bounded, "半开连接上的 Pong 写必须超时失败");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "Pong 写超时必须及时收口"
        );
        server.abort();
    }

    // ───────────────────────── CONNECT 隧道兜底（本机假代理/假 WS） ─────────────────────────

    /// 假 WS 回显服务器：收到的每个 Text 帧加 `echo:` 前缀回发。
    async fn start_ws_echo_server() -> (u16, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("WS 回显监听");
        let port = listener.local_addr().expect("WS 回显地址").port();
        let task = tokio::spawn(async move {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let Ok(mut socket) = tokio_tungstenite::accept_async(stream).await else {
                return;
            };
            while let Some(Ok(message)) = socket.next().await {
                if let Message::Text(text) = message {
                    let reply = format!("echo:{}", text.as_str());
                    if socket.send(Message::text(reply)).await.is_err() {
                        break;
                    }
                }
            }
        });
        (port, task)
    }

    /// 读一段 HTTP 请求头（截止 `\r\n\r\n`），返回（头文本，同批多读到的剩余字节）。
    async fn read_proxy_head(stream: &mut TcpStream) -> Option<(String, Vec<u8>)> {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 1024];
        loop {
            let read = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut chunk))
                .await
                .ok()?
                .ok()?;
            if read == 0 {
                return None;
            }
            buf.extend_from_slice(&chunk[..read]);
            if let Some(position) = buf.windows(4).position(|window| window == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&buf[..position + 4]).to_string();
                return Some((head, buf[position + 4..].to_vec()));
            }
            if buf.len() > 16 * 1024 {
                return None;
            }
        }
    }

    /// 假 CONNECT 代理（200 隧道）：记录请求头后从 CONNECT 行取 authority 连目标，
    /// 回 200 并做双向字节转发。
    async fn start_tunneling_proxy() -> (u16, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("假代理监听");
        let port = listener.local_addr().expect("假代理地址").port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut client, _)) = listener.accept().await else {
                    return;
                };
                let recorded = recorded.clone();
                tokio::spawn(async move {
                    let Some((head, leftover)) = read_proxy_head(&mut client).await else {
                        return;
                    };
                    recorded.lock().unwrap().push(head.clone());
                    // CONNECT 行形如 `CONNECT host:port HTTP/1.1`
                    let authority = head
                        .lines()
                        .next()
                        .and_then(|line| line.split_whitespace().nth(1));
                    let Some(authority) = authority else {
                        return;
                    };
                    let Ok(mut upstream) = TcpStream::connect(authority).await else {
                        let _ = client.write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n").await;
                        return;
                    };
                    if client
                        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                        .await
                        .is_err()
                    {
                        return;
                    }
                    // 建隧道前同批读到的字节属于隧道内容，先转发给目标
                    if !leftover.is_empty() && upstream.write_all(&leftover).await.is_err() {
                        return;
                    }
                    let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
                });
            }
        });
        (port, requests)
    }

    /// 假代理：读完请求头后回固定原始字节（不建隧道），用于非 2xx / 垃圾响应用例。
    async fn start_static_proxy(raw_response: Vec<u8>) -> (u16, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("假代理监听");
        let port = listener.local_addr().expect("假代理地址").port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut client, _)) = listener.accept().await else {
                    return;
                };
                let recorded = recorded.clone();
                let raw_response = raw_response.clone();
                tokio::spawn(async move {
                    let Some((head, _)) = read_proxy_head(&mut client).await else {
                        return;
                    };
                    recorded.lock().unwrap().push(head);
                    let _ = client.write_all(&raw_response).await;
                    let _ = client.flush().await;
                });
            }
        });
        (port, requests)
    }

    /// 正例：CONNECT 隧道建立后经隧道完成 WS 升级，数据帧可往返；
    /// 代理收到的请求行精确为 `CONNECT <ws host:port> HTTP/1.1`。
    #[tokio::test]
    async fn connect_via_proxy_tunnels_connect_and_completes_ws_upgrade() {
        let (ws_port, ws_task) = start_ws_echo_server().await;
        let (proxy_port, proxy_requests) = start_tunneling_proxy().await;
        let url = format!("ws://127.0.0.1:{ws_port}/synthetic-relay");

        let mut socket = tokio::time::timeout(
            Duration::from_secs(10),
            connect_ws_via_proxy(&url, &format!("127.0.0.1:{proxy_port}"), None),
        )
        .await
        .expect("CONNECT 隧道不得挂起")
        .expect("隧道建立后 WS 升级必须成功");

        // 经隧道发一帧，收一帧回显
        socket
            .send(Message::text("probe-frame"))
            .await
            .expect("隧道内写帧");
        let reply = tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .expect("隧道内读帧不得挂起")
            .expect("回显帧必须到达")
            .expect("回显帧必须可解析");
        assert_eq!(reply, Message::text("echo:probe-frame"));

        wait_until(
            || !proxy_requests.lock().unwrap().is_empty(),
            "代理收到 CONNECT",
        )
        .await;
        let request_line = proxy_requests.lock().unwrap()[0]
            .lines()
            .next()
            .unwrap_or_default()
            .to_string();
        assert_eq!(
            request_line,
            format!("CONNECT 127.0.0.1:{ws_port} HTTP/1.1"),
            "CONNECT 目标必须是升级 URL 的 host:port"
        );
        ws_task.abort();
    }

    /// 负例：代理回非 2xx 时隧道必须失败（且 CONNECT 已真实到达代理）。
    #[tokio::test]
    async fn connect_via_proxy_fails_on_non_2xx_tunnel_response() {
        let (proxy_port, proxy_requests) =
            start_static_proxy(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n".to_vec())
                .await;

        let result = tokio::time::timeout(
            Duration::from_secs(10),
            connect_ws_via_proxy(
                "ws://127.0.0.1:9/synthetic-relay",
                &format!("127.0.0.1:{proxy_port}"),
                None,
            ),
        )
        .await
        .expect("非 2xx 必须及时收敛");
        assert!(result.is_err(), "403 隧道响应不得被当作成功");

        wait_until(
            || !proxy_requests.lock().unwrap().is_empty(),
            "代理收到 CONNECT",
        )
        .await;
    }

    /// 正例：注入代理凭据时 CONNECT 请求头携带精确的 Proxy-Authorization 行。
    #[tokio::test]
    async fn connect_via_proxy_sends_proxy_authorization_header() {
        let (ws_port, ws_task) = start_ws_echo_server().await;
        let (proxy_port, proxy_requests) = start_tunneling_proxy().await;
        let url = format!("ws://127.0.0.1:{ws_port}/synthetic-relay");

        let result = tokio::time::timeout(
            Duration::from_secs(10),
            connect_ws_via_proxy(
                &url,
                &format!("127.0.0.1:{proxy_port}"),
                Some("Basic dXNlcjpwYXNz"),
            ),
        )
        .await
        .expect("CONNECT 隧道不得挂起");
        assert!(result.is_ok(), "携带代理凭据的隧道必须成功升级");

        wait_until(
            || !proxy_requests.lock().unwrap().is_empty(),
            "代理收到 CONNECT",
        )
        .await;
        let head = proxy_requests.lock().unwrap()[0].clone();
        assert!(
            head.lines()
                .any(|line| line == "Proxy-Authorization: Basic dXNlcjpwYXNz"),
            "必须发送精确的代理认证头"
        );
        ws_task.abort();
    }

    /// 负例：代理回非 HTTP 垃圾字节时必须失败，不得误判为隧道成功。
    #[tokio::test]
    async fn connect_via_proxy_rejects_garbage_tunnel_response() {
        let (proxy_port, _proxy_requests) =
            start_static_proxy(b"not-http-garbage-bytes\r\n\r\n".to_vec()).await;

        let result = tokio::time::timeout(
            Duration::from_secs(10),
            connect_ws_via_proxy(
                "ws://127.0.0.1:9/synthetic-relay",
                &format!("127.0.0.1:{proxy_port}"),
                None,
            ),
        )
        .await
        .expect("垃圾响应必须及时收敛");
        assert!(result.is_err(), "非 HTTP 响应不得被当作隧道成功");
    }

    /// `host_and_port`：显式端口直取；ws→80、wss→443 默认；IPv6 host 自带方括号。
    #[test]
    fn host_and_port_defaults_and_explicit_ports() {
        let parse = |url: &str| reqwest::Url::parse(url).expect("测试 URL 应合法");
        let authority = |url: &str| host_and_port(&parse(url)).expect("URL 必须能取 host:port");

        assert_eq!(
            authority("ws://127.0.0.1:8080/synthetic"),
            "127.0.0.1:8080",
            "显式端口必须直取"
        );
        assert_eq!(
            authority("ws://relay.example/synthetic"),
            "relay.example:80",
            "ws 缺省端口是 80"
        );
        assert_eq!(
            authority("wss://relay.example/synthetic"),
            "relay.example:443",
            "wss 缺省端口是 443"
        );
        assert_eq!(
            authority("ws://[::1]:8080/synthetic"),
            "[::1]:8080",
            "IPv6 host 必须带方括号"
        );
    }
}
