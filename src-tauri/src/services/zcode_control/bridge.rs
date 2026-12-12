//! 工作区桥、任务索引与会话精确绑定（生产计划 T2.2，**只读**）。
//!
//! # 施工顺序（与固定源码/参照实现逐条对齐）
//!
//! 1. `bootstrap-request` → `workspace-list-request`（只读 listing，双源去重）；
//! 2. `workspace-bridge-open{requestId, bridgeSessionId, workspaceKey}`（枚举期**不**带
//!    taskId）→ 等 `workspace-bridge-ready` 的**精确回显**（身份只含请求声明过的字段，
//!    绝不虚构 `bridgeGeneration`/`recoveryId`）；
//! 3. 等桥 ChannelServer 的 `Initialize(200)`（`04 01 06 C8 01 00`；官方 ChannelClient
//!    在它之前不发任何请求）→ `helloConversationV4` → `initializeConversationV4`
//!    `{kind:"clientHello", protocolVersion:3, clientId, clientKind:"web", appVersion}`
//!    （不伪装 desktop-continuous，不提升权限）；
//! 4. WindowController：`EventListen(onDynamicControllerFrame)` → `subscribeControllerV4
//!    {topic:"controller/tasks-index", visibility:"foreground"}`（没有自造的
//!    tasks-index-request）；
//! 5. 精确绑定：会话桥 `workspace-bridge-open{..., workspaceKey, taskId}` → ready →
//!    Initialize → hello/clientHello → `EventListen(onDynamicConversationFrame, workspace)`
//!    → `subscribeConversationV4{workspacePath, workspaceIdentity?, sessionId}` →
//!    ACK 后本地 `activate(subscriptionId)` 放行暂存帧（**不存在** activateConversationV4
//!    RPC；ACK 也不代表快照/control 已到）。
//!
//! # 纪律
//!
//! - **一个 actor 独占全部出站 seq/messageSeq 分配**（[`Command`] 队列串行化发送，
//!   并发 `&self` 调用不会乱序）；requestId 在状态锁内单点分配，发送在锁外进行，
//!   绝不在状态锁内 await 网络。
//! - `bind` 只认**精确相等**的 `taskId == TargetKey.sessionId`：标题/cwd 相似度、手工去
//!   横杠、大小写归一一律不参与；两种 ID 形态（`sess_<uuid>` / `session_<32hex>`）原样
//!   保留。**跨 workspace** 同 taskId 命中多行 → `target_ambiguous`；同 workspace 的
//!   重复行按 `(workspacePath, taskId)` 折叠为同一目标。
//! - 入站帧按 bridgeSessionId/身份、物理 `seq`/`messageSeq`、topic、subscriptionId、
//!   代际逐层过滤；任何缺口/未知 schema/协议不符 → `ready=false`，重订阅取只读快照，
//!   期间控制面零写。
//! - 本模块**不构造任何会话写命令**（T3 起才在 `command.rs` 引入）。

#[cfg(test)]
#[path = "bridge_deadline_tests.rs"]
mod bridge_deadline_tests;

#[cfg(test)]
#[path = "bridge_task_row_schema_tests.rs"]
mod bridge_task_row_schema_tests;

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::{Map, Value};
use tokio::sync::{mpsc, oneshot, watch, Mutex as AsyncMutex, Notify};

use super::capability::confirm::ConfirmationObservation;
use super::capability::state::ZcodeInterfaceEvidence;
use super::codec::{
    crc32_hex, decode_channel, encode_ack, encode_call, encode_frame, encode_listen,
    ChannelMessage, FrameAssembler, RpcIdentity, RESPONSE_TYPE_EVENT_FIRE,
    RESPONSE_TYPE_INITIALIZE, RESPONSE_TYPE_PROMISE_ERROR, RESPONSE_TYPE_PROMISE_SUCCESS,
};
use super::projection::{Projection, CONVERSATION_TOPIC_PREFIX};
use super::selection::parse_selection_view;
use super::types::{
    codes, AcceptWriteFn, BoundTarget, CommandPort, HostBuildProbe, HostEvidence, PendingKind,
    PendingPort, PendingView, QualificationOutcome, RelaySink, SelectionPort, SelectionView,
    SessionView, StopPort, TargetKey, WriteQualification, WriteReceipt, ZResult, ZcodeError,
    PROTOCOL_CLIENT_ID,
};

/// agent 服务 channel（`channels.ts:114`）。
pub const AGENT_CHANNEL: &str = "zcode-agent";
/// 窗口 controller channel（`channels.ts:112`）。
pub const WINDOW_CONTROLLER_CHANNEL: &str = "window-controller";
/// 会话握手两步（`zcodeAgent.ts:881,883`）。
pub const AGENT_HELLO_METHOD: &str = "helloConversationV4";
/// clientHello 回送。
pub const AGENT_CLIENT_HELLO_METHOD: &str = "initializeConversationV4";
/// 会话订阅方法（`zcodeAgent.ts:940`）。
pub const AGENT_SUBSCRIBE_CONVERSATION_METHOD: &str = "subscribeConversationV4";
/// 会话 workspace 级下行帧动态事件（`zcodeAgent.ts:956-960`）。
pub const AGENT_CONVERSATION_FRAME_EVENT: &str = "onDynamicConversationFrame";
/// controller 动态帧事件（`windowController.ts:75-78`）。
pub const CONTROLLER_DYNAMIC_FRAME_EVENT: &str = "onDynamicControllerFrame";
/// controller 订阅方法。
pub const CONTROLLER_SUBSCRIBE_METHOD: &str = "subscribeControllerV4";
/// controller 退订方法（`windowController.ts:77`；窗闭/缺口后尽力退订）。
pub const CONTROLLER_UNSUBSCRIBE_METHOD: &str = "unsubscribeControllerV4";
/// 会话退订方法（`zcodeAgent.ts:940-946`；重订阅前释放旧订阅）。
pub const AGENT_UNSUBSCRIBE_CONVERSATION_METHOD: &str = "unsubscribeConversationV4";
/// controller 任务索引 topic（`controller.ts:9`）。
pub const CONTROLLER_TASKS_INDEX_TOPIC: &str = "controller/tasks-index";
/// v4 wire 协议版本（`core.ts:7`）。
pub const V4_WIRE_PROTOCOL_VERSION: u64 = 3;
/// 工作区桥打开请求类型（app payload）。
pub const WORKSPACE_BRIDGE_OPEN: &str = "workspace-bridge-open";
/// 工作区桥打开成功应答类型。
pub const WORKSPACE_BRIDGE_READY: &str = "workspace-bridge-ready";
/// 工作区桥打开失败应答类型。
pub const WORKSPACE_BRIDGE_ERROR: &str = "workspace-bridge-error";
/// bootstrap 只读请求类型。
pub const BOOTSTRAP_REQUEST: &str = "bootstrap-request";
/// workspace 列表只读请求类型。
pub const WORKSPACE_LIST_REQUEST: &str = "workspace-list-request";
/// 桥 Initialize 的 wire 字节（`serialize([200]) + serialize(undefined)`）。
pub const INITIALIZE_BYTES: [u8; 6] = [0x04, 0x01, 0x06, 0xc8, 0x01, 0x00];
/// 单条 conversation 帧暂存条数上限（ACK 前/重订阅窗口；防恶意帧撑爆内存）。
///
/// 与 codec 的物理分片 `MAX_STAGED_FRAMES` 同名不同义（那是 physical wire 层），
/// 这里限定的是已解包的 conversation logical frame。
pub const MAX_STAGED_CONVERSATION_FRAMES: usize = 1024;
/// 仍可能迟到的退役 controller 订阅；耗尽时拒绝重订阅而不遗忘旧身份。
const MAX_RETIRED_CONTROLLER_SUBSCRIPTIONS: usize = 256;
/// controller 任务索引行数上限（合同 `maxRows=1024`，超出拒收并计数）。
pub const MAX_TASK_ROWS: usize = 1024;
/// 单代际最多枚举的 workspace 数（每个 workspace 一条枚举桥）。
pub const MAX_ENUM_WORKSPACES: usize = 16;
/// 单会话并发分片重组组数上限（参照实现 `CONVERSATION_MAX_FRAGMENT_ASSEMBLIES`）。
pub const MAX_FRAGMENT_ASSEMBLIES: usize = 32;
/// 单条 logical frame 的最大分片数（参照实现同值）。
pub const MAX_LOGICAL_FRAGMENTS: u64 = 1024;
/// 单会话连续重同步次数上限（超过即停在 `ready=false`，不无限重订阅）。
pub const MAX_RESYNCS: u32 = 8;
/// 单个 workspace 枚举桥连续错过 controller 收帧窗（或订阅失败）的重订阅上限。
///
/// 超过即停用该桥的任务索引（不再重订阅），直到换代或该桥物理缺口重置预算；
/// 防止「订阅成功但快照永不到」把每次 `bind` 都变成一次重订阅。
pub const MAX_CONTROLLER_MISSES: u32 = 8;

/// 桥接域的资源界限（与超时一起注入；生产默认值见 [`Default`]）。
#[derive(Debug, Clone, Copy)]
pub(crate) struct BridgeLimits {
    /// 单会话 ACK 前暂存帧的总字节预算。
    pub staged_bytes: usize,
    /// 单条 conversational logical frame 进入投影的字节上限。
    pub projection_bytes: usize,
    /// 绑定会话总数上限。
    pub sessions: usize,
    /// 逻辑桥总数上限。
    pub bridges: usize,
    /// 出站命令队列深度上限（背压可见，避免无界内存）。
    pub command_queue: usize,
}

impl Default for BridgeLimits {
    fn default() -> Self {
        Self {
            staged_bytes: 16 * 1024 * 1024,
            projection_bytes: super::projection::MAX_LOGICAL_FRAME_BYTES,
            sessions: 256,
            bridges: 512,
            command_queue: 256,
        }
    }
}

impl BridgeLimits {
    /// 测试界限（小预算，验证边界而不分配 MB 级负载）。
    #[cfg(test)]
    pub(crate) const fn test() -> Self {
        Self {
            staged_bytes: 64 * 1024,
            projection_bytes: 64 * 1024,
            sessions: 8,
            bridges: 16,
            command_queue: 8,
        }
    }
}

/// clientHello 的 Tuvis 客户端身份（web 终端；不伪装 desktop-continuous）。
const CLIENT_KIND: &str = "web";

/// C01：**调用方**等待 writer 事实的硬上界。
///
/// 它保护调用方不会永远拿不到结果：超时一律按「写出未知」结算（绝不冒充零写/
/// 已写）。注意边界：bridge actor 自身仍会按命令顺序等待 `writer.await`（以及
/// sequenced 分支的 relay 回执）；若连接 actor 存活但卡在非 socket 写路径
/// （事件泵背压/锁等待），actor 侧仍可能被拖住。该残留已记录为 known risk——
/// 要彻底消除需让 actor 的超时与连接重建/收口联动，不能在超时后继续沿用旧计数。
const WRITER_FACT_TIMEOUT: Duration = Duration::from_secs(30);
/// clientHello 的 appVersion（Tuvis 版本标识，不含机器/账号信息）。
const APP_VERSION: &str = "tuvis";
fn unsupported() -> ZcodeError {
    ZcodeError::of(codes::UNSUPPORTED_PROTOCOL)
}

fn stale() -> ZcodeError {
    ZcodeError::of(codes::STALE_GENERATION)
}

fn lock(state: &Mutex<Inner>) -> MutexGuard<'_, Inner> {
    state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 生产时序（探针既有口径；测试用 [`BridgeTiming::test`] 缩短）。
#[derive(Debug, Clone, Copy)]
pub struct BridgeTiming {
    /// app payload（bootstrap/workspace-list/bridge-open）应答窗：10s。
    pub app_request: Duration,
    /// 桥 Initialize 门：15s。
    pub initialize: Duration,
    /// 桥 RPC（hello/clientHello/subscribe/普通读调用）：10s。
    pub rpc: Duration,
    /// controller 快照收帧窗：8s。
    pub task_window: Duration,
    /// 同一会话两次只读重同步的最小间隔（指数退避基数；防重订阅自激）。
    pub resync_backoff: Duration,
    /// controller 收帧窗错过后重订阅的基础退避（指数增长；防 tight loop）。
    pub controller_backoff: Duration,
}

impl Default for BridgeTiming {
    fn default() -> Self {
        Self {
            app_request: Duration::from_secs(10),
            initialize: Duration::from_secs(15),
            rpc: Duration::from_secs(10),
            task_window: Duration::from_secs(8),
            resync_backoff: Duration::from_secs(2),
            controller_backoff: Duration::from_secs(2),
        }
    }
}

impl BridgeTiming {
    /// 测试时序（毫秒级，不真等生产窗口）。
    #[cfg(test)]
    pub(crate) const fn test() -> Self {
        Self {
            app_request: Duration::from_millis(500),
            initialize: Duration::from_millis(500),
            rpc: Duration::from_millis(500),
            task_window: Duration::from_millis(120),
            resync_backoff: Duration::from_millis(60),
            controller_backoff: Duration::from_millis(60),
        }
    }
}

/// 出站命令（唯一写 socket 的路径；actor 在此分配 seq/messageSeq 并串行化发送）。
enum Command {
    /// 发送一条普通 RPC（请求/应答配对由状态锁里的 waiter 完成）。
    SendRpc {
        bridge_id: String,
        id: u32,
        channel: String,
        method: String,
        args: Vec<Value>,
        /// 写前在 actor 内复核的会话就绪闸（`call` 专用；T3 写命令的前置）。
        guard: Option<RpcGuard>,
        reply: oneshot::Sender<(super::types::WriteFact, ZResult<()>)>,
    },
    /// 发送一条事件订阅（EventListen）。
    SendListen {
        bridge_id: String,
        id: u32,
        channel: String,
        event: String,
        arg: Value,
        reply: oneshot::Sender<ZResult<()>>,
    },
    /// 发送一条已构造好的 data payload（app payload / rpc-frame-ack）。
    SendFrame {
        payload: Value,
        /// C01：建立逻辑桥的帧（workspace-bridge-open）必须绑定捕获时的物理
        /// 连接代际，不能在新连接上打开一个本地仍记旧代际的桥。
        expected_generation: Option<u64>,
        reply: Option<oneshot::Sender<ZResult<()>>>,
    },
    /// 尽力发送一条读面生命周期 RPC（退订）；无 waiter、失败静默。
    SendRpcNowait {
        bridge_id: String,
        relay_generation: Option<u64>,
        identity: RpcIdentity,
        id: u32,
        channel: String,
        method: String,
        args: Vec<Value>,
    },
    /// 清空 seq/messageSeq 计数（代际变化后旧桥作废）。
    Reset,
    /// 定向清理单个已退役 bridge 的序号状态（bridge id 全局唯一，绝不误伤新桥）。
    Retire { bridge_id: String },
}

/// `call` 的就绪闸：actor 在真正写帧前复核（gap 与 check 之间零写窗口）。
#[derive(Debug, Clone)]
struct RpcGuard {
    session_id: String,
    generation: u64,
    target: BoundTarget,
    bridge_id: String,
    /// **C01 / R04（review Blocker 1）**：插队写帧随行携带的官方队列身份。
    ///
    /// `None` = 非插队调用（手动停止 / 普通发送 / 读命令），行为不变。
    /// `Some` = 插队 stop/send：actor 在**真正写帧前**用当前投影复核
    /// 「known + 无丢条 + 有序 ID + 处置资格」。命令层的 `confirm_view` 与 actor
    /// 真正写帧之间仍有窗口——期间到达的连续增量会把队列改残损，而 stop 载荷
    /// 只绑定 executionId，宿主无法替我们挡住这次队列漂移。
    queue_expectation: Option<Box<super::local_queue::types::PriorityQueueExpectation>>,
    /// **C01**：操作级最终写前资格（stop 目标回合 / send 空闲输入面）。命令层
    /// 复核与真正写帧之间，回合/交互可能漂移而队列不变——必须由 writer 再核。
    eligibility: super::types::WriteEligibility,
    /// **C-2**：本次调用发起时的失效请求代次（`invalidate()` 取锁前先 +1）。
    ///
    /// 首次接纳提交的最后一步复核它：调用开始之后到达的失效请求（即使正阻塞
    /// 在桥状态锁上、状态尚未清）也必须拒绝本帧。
    invalidate_epoch: u64,
}

/// 每桥出站计数（actor 独占；`seq`/`messageSeq` 从 1 起）。
#[derive(Default, Clone, Copy)]
struct SeqCounters {
    seq: u64,
    message_seq: u64,
}

/// **C01 / R04（review Blocker 1）**：actor 写帧前的就绪 + 队列身份判据。
///
/// 抽成纯函数是为了让「命令层复核通过之后、真正写帧之前到达的漂移」这一分支
/// 可以被直接测试——它正是本轮要关的窗口，而端到端覆盖需要活 socket。
/// 生产路径（`SendRpc` 臂）与测试调用同一份实现，不存在第二套判据。
fn guard_permits_write(inner: &Inner, guard: &RpcGuard) -> bool {
    if guard
        .eligibility
        .deadline
        .is_some_and(|end| tokio::time::Instant::now() >= end)
    {
        return false;
    }
    if inner.generation != guard.generation {
        return false;
    }
    let Some(entry) = inner.sessions.get(&guard.session_id) else {
        return false;
    };
    if !entry.committed
        || entry.needs_resync
        || entry.bridge_id != guard.bridge_id
        || !entry.target.same_binding(&guard.target)
        || !entry.projection.is_ready()
        || !entry.fragments.assemblies.is_empty()
        || inner
            .bridges
            .get(&entry.bridge_id)
            .is_none_or(|bridge| bridge.assembler.active_assemblies() != 0)
    {
        return false;
    }
    let view = entry.projection.view();
    // 投影必须仍属于本次写入的同一桥代际；旧代投影即使 ready 也不能放行。
    if view.generation != guard.generation {
        return false;
    }
    if !inner.index_grants_write(&entry.target) {
        return false;
    }
    if let Some(expected) = guard.queue_expectation.as_ref() {
        if !expected.matches(&view) {
            return false;
        }
    }
    // stop：目标前台回合必须仍是**唯一** primaryTurn（与命令层初检同一排他谓词）。
    // 初检后新增第二个活动工作即使原目标仍在，也不得按旧绑定发出 stop——
    // 「唯一目标」是写入资格的一部分，不是初检的一次性快照。
    if let Some(execution_id) = guard
        .eligibility
        .expected_foreground_execution_id
        .as_deref()
    {
        let still_target = view.control.as_ref().is_some_and(|control| {
            control.active_works.len() == 1
                && control.active_works[0].kind == super::command::STOP_TARGET_KIND
                && control.active_works[0].foreground_execution_id.as_deref() == Some(execution_id)
        });
        if !still_target {
            return false;
        }
    }
    // send：必须仍确认空闲（无未决交互；control 已宣告且无活动工作）。
    if guard.eligibility.requires_idle_input {
        if !entry.projection.host_pending_is_empty() {
            return false;
        }
        if view
            .control
            .as_ref()
            .is_none_or(|control| !control.active_works.is_empty())
        {
            return false;
        }
    }
    true
}

/// 跨桥共享的可变状态（所有字段都在同一把状态锁下线性化）。
struct Inner {
    generation: u64,
    /// 列表域代次（独立于 WorkspaceCache 是否存在）：workspace-list-updated
    /// 递增。列表请求出发时捕获，提交/安装/ACK 时必须复核同一代次。
    listing_epoch: u64,
    bridges: HashMap<String, Bridge>,
    sessions: HashMap<String, SessionEntry>,
    workspaces: Option<WorkspaceCache>,
    app_waiters: HashMap<String, oneshot::Sender<Value>>,
    next_app_request: u64,
    next_bridge_id: u64,
    /// controller 任务索引帧到达通知（收帧窗等待用）。
    enum_notify: Arc<Notify>,
    /// 已通过 `helloConversationV4` 校验（本代际真实观测）。
    hello_known: bool,
    /// 已成功应用有效 conversation snapshot/delta（schema 已识别）。
    schema_known: bool,
    /// hello 校验到的 v4 wire 协议版本（未握手 = `None`）。
    protocol_version: Option<u32>,
    /// 本代际接口形状证据（T3 桥观察采集；invalidate 清空）。
    interface: ZcodeInterfaceEvidence,
    /// 本代际 schema 形状骨架（P1-3 key 指纹分量；invalidate 清空）。
    schema_shape: SchemaShape,
}

impl Default for Inner {
    fn default() -> Self {
        Self {
            generation: 0,
            listing_epoch: 0,
            bridges: HashMap::new(),
            sessions: HashMap::new(),
            workspaces: None,
            app_waiters: HashMap::new(),
            next_app_request: 0,
            next_bridge_id: 0,
            enum_notify: Arc::new(Notify::new()),
            hello_known: false,
            schema_known: false,
            protocol_version: None,
            interface: ZcodeInterfaceEvidence::default(),
            schema_shape: SchemaShape::default(),
        }
    }
}

/// schema 形状指纹（外部评审 P1-3；spec R2「schema 变化即重算」的 key 分量）。
///
/// 只记录 wire 形状的**键名骨架**：hello 应答的顶层键集、首个有效 conversation
/// snapshot 的顶层键集、其 `config` 子对象键集。**绝不**读取任何值——正文、id、
/// 模型名、题干、答案、JWT、链接对指纹不可见（同形状不同内容 → 同指纹）。
///
/// **骨架只取会话状态无关的稳定面**：`pendingInteractions` 的卡骨架**不**参与——
/// 首帧有无卡、首卡题型随会话状态变化，若参与会让同一宿主跨重启/重连得到不同
/// 指纹（账本按旧指纹孤立：confirmed 不命中重开确认窗、degraded 被遗忘），
/// 复审轮已定级 Important 并剔除。hello/snapshot/config 三段键集已足以感知协议
/// 帧形状的升级。
///
/// 指纹 = 键名骨架的稳定哈希（FNV-1a 64，定长 16 位十六进制 id 形状）。用于
/// [`CapabilityKey`] 的 `schema_fingerprint`：renderer 热更改了帧形状但 build/协议
/// 版本未变时，key 换代 → 旧 confirmed/degraded 不命中（失效面不再只靠 build）。
/// hello 与 snapshot 两段骨架都在场才有指纹（缺一 = 形状未观测完整 → `None`）；
/// 骨架按首次观测锁定（同代际后续帧不翻转，避免指纹抖动），`invalidate` 清空。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct SchemaShape {
    hello_keys: Option<Vec<String>>,
    snapshot_keys: Option<Vec<String>>,
    config_keys: Vec<String>,
}

impl SchemaShape {
    /// hello 应答顶层键集（首次观测锁定）。
    pub(crate) fn observe_hello(&mut self, body: &Value) {
        if self.hello_keys.is_some() {
            return;
        }
        if let Some(keys) = Self::sorted_keys(body) {
            self.hello_keys = Some(keys);
        }
    }

    /// conversation snapshot 顶层键集 + `config` 子键集（首次观测锁定）。
    /// pending 卡骨架刻意不采（见类型文档：随会话状态漂移，会分裂账本）。
    pub(crate) fn observe_snapshot(&mut self, snapshot: &Value) {
        if self.snapshot_keys.is_some() {
            return;
        }
        let Some(keys) = Self::sorted_keys(snapshot) else {
            return;
        };
        self.snapshot_keys = Some(keys);
        self.config_keys = snapshot
            .get("config")
            .and_then(Self::sorted_keys)
            .unwrap_or_default();
    }

    /// 定长 16 位十六进制指纹；hello/snapshot 骨架缺一 → `None`。
    pub(crate) fn fingerprint(&self) -> Option<String> {
        let hello = self.hello_keys.as_ref()?;
        let snapshot = self.snapshot_keys.as_ref()?;
        // FNV-1a 64：稳定、无依赖、与哈希器实现/平台无关（std 的 DefaultHasher 不
        // 承诺跨版本稳定，账本 key 要跨升级可比）。
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        let mut feed = |segment: &str| {
            for byte in segment.bytes() {
                hash ^= u64::from(byte);
                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
            hash ^= 0xff;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        };
        feed("hello");
        hello.iter().for_each(|key| feed(key));
        feed("snapshot");
        snapshot.iter().for_each(|key| feed(key));
        feed("config");
        self.config_keys.iter().for_each(|key| feed(key));
        Some(format!("{hash:016x}"))
    }

    /// 全清（换代 invalidate）。
    pub(crate) fn invalidate(&mut self) {
        *self = Self::default();
    }

    /// 对象的键名排序列表（非对象 → `None`）；只取键名，值不可见。
    fn sorted_keys(value: &Value) -> Option<Vec<String>> {
        let object = value.as_object()?;
        let mut keys: Vec<String> = object.keys().cloned().collect();
        keys.sort();
        Some(keys)
    }
}

/// 接口形状采集（T3；spec R3「静默接口解析」）：把真实 hello / 会话帧 / 选择目录
/// 流量里的**方法存在性与形状布尔**喂给 [`ZcodeInterfaceEvidence`]。
///
/// 采集纪律：
/// - 全部只读、零 I/O、幂等 OR 置位（只见过的形状不因后续帧消失而回退）；
/// - 输入 JSON 的题干、选项、答案、命令、JWT、链接等正文**只用于形状判定**，
///   绝不落任何字段——本类型 12 个字段全是 bool，正文无处可存；
/// - 观察挂在「已过 topic/subscriptionId 闸的本代际真实下行帧」上（会话帧在
///   [`apply_frame`] 进入投影前观察；hello 在 kind/协议/connectionId 校验通过后
///   观察；目录在 [`parse_selection_view`] 解析成功后观察）。
///
/// 方法实现放 bridge 侧（控制者裁决允许）：wire 形状（hello 方法表、logical frame
/// 的 snapshot/deltas 包装、getView 目录）是桥的领域知识，`capability/` 纯核保持
/// 零 serde_json 依赖。
impl ZcodeInterfaceEvidence {
    /// hello 方法表存在性：`method_send` / `method_resolve_interaction` /
    /// `method_stop` / `method_selection_get` / `method_selection_switch`。
    ///
    /// - hello 应答带显式方法表（`methods`：方法名数组或方法描述对象）→ 按成员
    ///   判定（缺席方法保持 false，绝不猜测）；
    /// - 无显式方法表 → 只对**已校验的 v4/3 协议面**背书五条控制方法（v3 合同
    ///   钉源 + 实机探针取证；函数自含协议位核对，保证只对 v4 背书）。
    pub(crate) fn observe_hello(&mut self, body: &Value) {
        let Some(object) = body.as_object() else {
            return;
        };
        if let Some(table) = object.get("methods") {
            let has = |name: &str| match table {
                Value::Array(items) => items.iter().any(|item| item.as_str() == Some(name)),
                Value::Object(map) => map.contains_key(name),
                _ => false,
            };
            self.method_send = has(super::command::AGENT_SEND_COMMAND_METHOD);
            self.method_resolve_interaction = has(super::command::RESOLVE_INTERACTION_TYPE);
            self.method_stop = has(super::command::STOP_TYPE);
            self.method_selection_get = has(MODEL_SELECTION_GET_VIEW_METHOD);
            self.method_selection_switch = has(super::selection::SWITCH_MODEL_CONFIG_TYPE);
            // switchCollaborationMode 复用同一 sendConversationCommandV4 方法；以方法表为准。
            self.method_mode_switch = has(super::command::AGENT_SEND_COMMAND_METHOD);
            return;
        }
        if object.get("protocolVersion").and_then(Value::as_u64) == Some(V4_WIRE_PROTOCOL_VERSION) {
            self.method_send = true;
            self.method_resolve_interaction = true;
            self.method_stop = true;
            self.method_selection_get = true;
            self.method_selection_switch = true;
            self.method_mode_switch = self.method_send;
        }
    }

    /// conversation logical frame（`{topic,subscriptionId,fromSeq,toSeq,payload}`）：
    /// `payload.kind = snapshot`（整体）或 `deltas`（`state.updated` 键级整体替换）。
    pub(crate) fn observe_conversation_frame(&mut self, frame: &Value) {
        let Some(payload) = frame.get("payload") else {
            return;
        };
        match payload.get("kind").and_then(Value::as_str) {
            Some("snapshot") => {
                if let Some(snapshot) = payload.get("snapshot") {
                    self.observe_state_object(snapshot);
                }
            }
            Some("deltas") => {
                for delta in payload
                    .get("deltas")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    if delta.get("op").and_then(Value::as_str) == Some("state.updated") {
                        if let Some(patch) = delta.get("patch") {
                            self.observe_state_object(patch);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// 单张 pending 卡：`has_user_input_pending` / `has_permission_pending` /
    /// `has_multi_select` / `has_free_text`。
    ///
    /// 接受两种形状：wire 卡（`kind` 顶层、形状在 `payload` 包装内）与平铺形
    /// （`kind`/`questions` 同层；`kind` 记 `user_input`，与 wire 记法 `userInput`
    /// 同义）。自由作答形状 = `payload.freeText: true`（与 `pending.rs` 的
    /// `free_text_allowed` 同源）**或**任一题 `isOther: true`。
    ///
    /// 入参泛型 [`std::borrow::Borrow`]：直接喂 `Value`（独立观察）或 `&Value`
    /// （帧遍历路径，零克隆）皆可。
    pub(crate) fn observe_pending<B: std::borrow::Borrow<Value>>(&mut self, card: B) {
        let card = card.borrow();
        let Some(object) = card.as_object() else {
            return;
        };
        let payload = object.get("payload").and_then(Value::as_object);
        let kind = object.get("kind").and_then(Value::as_str).or_else(|| {
            payload
                .and_then(|shape| shape.get("kind"))
                .and_then(Value::as_str)
        });
        let shape = payload.unwrap_or(object);
        match kind {
            Some("userInput") | Some("user_input") => {
                self.has_user_input_pending = true;
                for question in shape
                    .get("questions")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    if question.get("multiSelect").and_then(Value::as_bool) == Some(true) {
                        self.has_multi_select = true;
                    }
                    if question.get("isOther").and_then(Value::as_bool) == Some(true) {
                        self.has_free_text = true;
                    }
                }
                if shape.get("freeText").and_then(Value::as_bool) == Some(true) {
                    self.has_free_text = true;
                }
            }
            Some("permission") => self.has_permission_pending = true,
            _ => {}
        }
    }

    /// `model-selection.getView` 组装载荷（`SelectionPort::load` 在
    /// [`parse_selection_view`] 成功后喂入）：`has_model_catalog` /
    /// `has_thought_levels`。
    ///
    /// 只认**当前会话 provider**（`config.provider` 由 load 从会话视图合成）的
    /// 目录条目；其他账号 provider 的模型/档位绝不背书（与解析层的过滤纪律一致）。
    pub(crate) fn observe_selection_catalog(&mut self, raw: &Value) {
        let Some(object) = raw.as_object() else {
            return;
        };
        let Some(provider) = object
            .get("config")
            .and_then(|config| config.get("provider"))
            .and_then(Value::as_str)
        else {
            return;
        };
        for entry in object
            .get("providers")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if entry.get("providerId").and_then(Value::as_str) != Some(provider) {
                continue;
            }
            let Some(models) = entry.get("models").and_then(Value::as_array) else {
                continue;
            };
            if !models.is_empty() {
                self.has_model_catalog = true;
            }
            for model in models {
                let levels = model
                    .get("config")
                    .and_then(|config| config.get("optionSpecs"))
                    .and_then(|specs| specs.get("reasoningLevel"))
                    .and_then(|spec| spec.get("values"))
                    .and_then(Value::as_array);
                if levels.is_some_and(|levels| !levels.is_empty()) {
                    self.has_thought_levels = true;
                }
            }
        }
    }

    /// snapshot / `state.updated` patch 的共用形状面（`control` /
    /// `pendingInteractions` / `config`）。
    fn observe_state_object(&mut self, object: &Value) {
        if let Some(control) = object.get("control") {
            self.has_active_work |= control
                .get("activeWorks")
                .and_then(Value::as_array)
                .is_some_and(|works| !works.is_empty());
        }
        for card in object
            .get("pendingInteractions")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            self.observe_pending(card);
        }
        if let Some(config) = object.get("config") {
            self.has_thought_levels |= config
                .get("thoughtLevels")
                .and_then(Value::as_array)
                .is_some_and(|levels| !levels.is_empty());
            self.has_mode_config |= config
                .get("mode")
                .and_then(Value::as_str)
                .is_some_and(|mode| !mode.is_empty());
        }
    }

    /// 全清（断连/换代 invalidate；语义 = 回到「什么都未见」）。
    pub(crate) fn invalidate(&mut self) {
        *self = Self::default();
    }
}

/// 本代际的 workspace listing 与任务索引缓存（一次枚举，多次绑定共享）。
///
/// controller tasks-index 按**桥的 workspace 作用域**下发（官方订阅带
/// `visibility:"foreground"`）。「单枚举桥返回全局任务索引」是**未验证假设**，
/// 因此这里为每个候选 workspace 各开一条枚举桥并合并行（同键去重）；即使官方
/// 实际返回全局列表，合并结果也只是重复行按 `workspacePath\0taskId` 折叠。
struct WorkspaceCache {
    generation: u64,
    /// 列表域代次：workspace-list-updated 递增。旧列表请求/旧订阅 ACK 不得
    /// 回填新代次缓存（与连接代际分开：同一物理连接内列表可变）。
    listing_epoch: u64,
    entries: Vec<WorkspaceEntry>,
    active_key: Option<String>,
    /// workspaceKey → 枚举桥/订阅状态。
    enum_bridges: BTreeMap<String, EnumBridge>,
    rows: BTreeMap<(String, String), TaskRow>,
    /// 因 1024 行上限被拒的 controller 行数（证据计数）。
    rows_rejected: u64,
    /// 缺口/拒收桥在失效前见过的行：只有被其余健康视图覆盖、或同一 `logEpoch`
    /// 的完整新快照证明其已不存在时才解除隔离（保守拒绝绑定）。
    quarantined_rows: BTreeMap<(String, String), QuarantinedRow>,
    /// 被接受帧的全局序号（跨桥单调）：较新的帧对同一 workspace 的权威性更高。
    next_view_serial: u64,
}

/// 隔离中的任务行 + 观察到它时的 controller 日志代次。
struct QuarantinedRow {
    row: TaskRow,
    /// `None` = 失效时没有可证的日志代次（不得凭新快照断言删除）。
    epoch: Option<String>,
}

/// 单个 workspace 的枚举桥状态。
struct EnumBridge {
    bridge_id: String,
    workspace_path: String,
    controller_subscription: Option<String>,
    controller_epoch: Option<String>,
    controller_cursor: Option<u64>,
    /// 等待订阅 ACK 时暂存原始帧；只在 ACK 确认相同 subscriptionId 后应用。
    controller_subscribing: bool,
    /// 不可识别或越界的索引帧会使当前订阅失效，直到新订阅重建。
    controller_invalid: bool,
    controller_attempt: u64,
    retired_controller_subscriptions: std::collections::BTreeSet<String>,
    retired_controller_bytes: usize,
    retired_controller_budget: usize,
    retired_controller_exhausted: bool,
    staged_controller: Vec<Value>,
    staged_controller_bytes: usize,
    staged_controller_budget: usize,
    controller_staging_overflow: bool,
    subscribed: bool,
    snapshot_seen: bool,
    /// 本订阅的完整窗口索引；不得与其他订阅的快照混写。
    view_rows: std::collections::BTreeSet<TaskRow>,
    /// 本桥代际内曾报告过的工作区路径，失效清空视图时保留。
    seen_workspace_paths: std::collections::BTreeSet<String>,
    /// 路径证据超限时不再声称与任何工作区不相交。
    seen_workspace_paths_overflow: bool,
    /// 该视图最近一次被接受的帧序号（快照或 deltas 都推进）：较新的帧对同一
    /// workspace 的权威性高于较旧视图。
    view_serial: u64,
    /// 连续错过收帧窗（或订阅失败）的次数（快照到达后清零）。
    snapshot_misses: u32,
    /// 下一次允许重订阅的最早时刻（指数退避；防 tight loop）。
    next_subscribe_at: Option<Instant>,
}

impl EnumBridge {
    fn retire_controller_subscription(&mut self, id: &str) {
        if self.retired_controller_subscriptions.contains(id) {
            return;
        }
        if self.retired_controller_subscriptions.len() >= MAX_RETIRED_CONTROLLER_SUBSCRIPTIONS
            || self.retired_controller_bytes.saturating_add(id.len())
                > self.retired_controller_budget
        {
            self.retired_controller_exhausted = true;
            self.controller_attempt = self.controller_attempt.wrapping_add(1).max(1);
            self.controller_subscribing = false;
            self.subscribed = false;
            self.snapshot_seen = false;
            self.staged_controller.clear();
            self.staged_controller_bytes = 0;
            return;
        }
        self.retired_controller_bytes += id.len();
        self.retired_controller_subscriptions.insert(id.to_owned());
    }
}

/// 同一完整视图内 (workspacePath, taskId) 不得指向两个不同的目标身份：
/// 否则任何写入都无法证明唯一（整帧拒收，绝不部分应用）。
/// 同一完整视图内的行是否自洽。
///
/// 只有 `workspaceIdentity` 冲突是帧级错误（同一 workspace 路径不可能有两个身份）。
/// 同一 `taskId` 带不同 `sourceServerId`／`remoteSessionId` 是**合法的多来源歧义**：
/// 它必须保留到绑定阶段由 `confirmed_row` 判 `TARGET_AMBIGUOUS`，不能整帧丢弃。
/// 规范化一份完整视图的行集：
///
/// - 同一 `(workspacePath, taskId)` 只能保留一行（`BTreeSet` 会把「显式身份」与
///   「省略身份」当成两行，导致下游误判歧义）；
/// - 省略身份是通配写法，可覆盖同键的显式行，反之亦可；
/// - 两个**不同**的显式身份指向同一键 = 帧级冲突，返回 `None`（整帧拒收）。
fn normalize_view_rows(
    rows: std::collections::BTreeSet<TaskRow>,
) -> Option<std::collections::BTreeSet<TaskRow>> {
    use std::collections::btree_map::Entry;
    // 键必须包含来源字段：同一 taskId 的**不同来源**是合法歧义（交由
    // `confirmed_row` 判 `TARGET_AMBIGUOUS`），不能在这里被折叠掉。
    type AddressKey = (String, String, Option<String>, Option<String>);
    let mut chosen: std::collections::BTreeMap<AddressKey, TaskRow> =
        std::collections::BTreeMap::new();
    for row in rows {
        let key = (
            row.workspace_path.clone(),
            row.task_id.clone(),
            row.source_server_id.clone(),
            row.remote_session_id.clone(),
        );
        match chosen.entry(key) {
            Entry::Vacant(slot) => {
                slot.insert(row);
            }
            Entry::Occupied(mut slot) => {
                let existing = slot.get();
                let (existing_id, incoming_id) = (
                    existing.workspace_identity.as_deref(),
                    row.workspace_identity.as_deref(),
                );
                let compatible = match (existing_id, incoming_id) {
                    (None, _) | (_, None) => true,
                    (Some(left), Some(right)) => left == right,
                };
                if !compatible {
                    return None;
                }
                // 显式身份比通配写法更具体：显式覆盖通配（决定该行归属哪个
                // workspace identity）；通配不覆盖已有显式。
                if incoming_id.is_some() {
                    slot.insert(row);
                }
            }
        }
    }
    Some(chosen.into_values().collect())
}

impl WorkspaceCache {
    fn has_exhausted_controller(&self) -> bool {
        self.enum_bridges
            .values()
            .any(|bridge| bridge.retired_controller_exhausted)
    }

    /// 能代表其范围做确认的视图：已收到**完整快照**、未被拒收、未耗尽。
    fn confirming_views(&self) -> Vec<&EnumBridge> {
        self.candidate_workspaces()
            .into_iter()
            .filter_map(|(key, _, _)| self.enum_bridges.get(&key))
            .filter(|bridge| {
                bridge.snapshot_seen
                    && !bridge.retired_controller_exhausted
                    && !bridge.controller_invalid
            })
            .collect()
    }

    /// 当前可证的窗口行：全部「确认视图」的行并集。
    ///
    /// 并集是**枚举输出**的正确方向——任一视图报告的目标都必须参与判重，不能被
    /// 另一视图的旧快照遮蔽。删除由各视图自己的 deltas/新快照推进：协议上窗口级
    /// 索引的同一变更会投递到每个订阅，因此并集不会残留已删除行。
    ///
    /// **注意（C-4）**：并集只用于枚举/诊断，**不得**单独授予写权——外桥的陈旧行
    /// 可能回填所属桥已删除的目标。写资格的当代性证明见 [`Self::confirmed_row`]。
    fn all_rows(&self) -> Vec<TaskRow> {
        let mut rows: std::collections::BTreeSet<TaskRow> = std::collections::BTreeSet::new();
        for view in self.confirming_views() {
            rows.extend(view.view_rows.iter().cloned());
        }
        rows.into_iter().collect()
    }

    /// 视图能否代表其范围做**当代**确认（完整快照、未耗尽、未被拒收）。
    fn bridge_confirms(bridge: &EnumBridge) -> bool {
        bridge.snapshot_seen && !bridge.retired_controller_exhausted && !bridge.controller_invalid
    }

    /// 目标 workspace 对应的**所属枚举桥**（按当代 listing 的候选 key 查）。
    fn own_bridge(&self, workspace_path: &str) -> Option<&EnumBridge> {
        self.candidate_workspaces()
            .into_iter()
            .find(|(_, path, _)| path == workspace_path)
            .and_then(|(key, _, _)| self.enum_bridges.get(&key))
    }

    /// 同一**完整地址**（路径 + taskId + 来源 + 远端会话；身份不参与）。
    ///
    /// 删除与唯一性必须按完整地址判定：同一 taskId 的不同来源是合法歧义，
    /// 不能因为路径相同就折叠成一行。
    fn same_address(left: &TaskRow, right: &TaskRow) -> bool {
        left.workspace_path == right.workspace_path
            && left.task_id == right.task_id
            && left.source_server_id == right.source_server_id
            && left.remote_session_id == right.remote_session_id
    }

    /// workspace 身份按「通配兼容」比较：显式身份与省略身份可视为同一行。
    fn identity_compatible(left: &TaskRow, right: &TaskRow) -> bool {
        match (
            left.workspace_identity.as_deref(),
            right.workspace_identity.as_deref(),
        ) {
            (None, _) | (_, None) => true,
            (Some(a), Some(b)) => a == b,
        }
    }

    /// 唯一性判定的目标行：**只能**由所属桥的当代完整视图授予写权。
    ///
    /// C-4 的两条纪律：
    /// 1. **所属桥当代性**：命中行必须出现在「其 workspace_path 对应的枚举桥」的
    ///    当前 `view_rows` 中，且该桥仍是确认视图。外桥仍报的旧行不能授予写权
    ///    ——所属桥已用新快照删除该目标时，外桥的陈旧并集不得把它复活。
    /// 2. **冲突范围当代覆盖**：所有可能冲突范围都必须有当代证据——确认视图的
    ///    行并集参与判重；耗尽/被拒收桥的**当代残存视图**与隔离行参与保守阻断。
    ///    历史路径不重叠**不能**作为互斥证明（只能用于保守阻断，绝不能授予写权）；
    ///    耗尽桥的空列表也不能证明不存在重复。
    fn confirmed_row(&self, session_id: &str) -> ZResult<TaskRow> {
        if !self.rows_ready() {
            return Err(ZcodeError::of(codes::NOT_READY));
        }
        // ① 候选行只来自确认视图（并集里可能含外桥旧行，下一步单独核所属桥）。
        let mut merged: Vec<TaskRow> = Vec::new();
        for view in self.confirming_views() {
            for row in view
                .view_rows
                .iter()
                .filter(|row| row.task_id == session_id)
            {
                match merged
                    .iter_mut()
                    .find(|known| Self::same_address(known, row))
                {
                    Some(known) => {
                        // 同一完整地址在不同视图里出现：身份必须兼容，显式覆盖通配。
                        if !Self::identity_compatible(known, row) {
                            return Err(ZcodeError::of(codes::TARGET_AMBIGUOUS));
                        }
                        if known.workspace_identity.is_none() && row.workspace_identity.is_some() {
                            known.workspace_identity = row.workspace_identity.clone();
                        }
                    }
                    None => merged.push(row.clone()),
                }
            }
        }
        if merged.len() > 1 {
            // 多个**不同完整地址**共用同一 taskId：唯一性不可证。
            return Err(ZcodeError::of(codes::TARGET_AMBIGUOUS));
        }
        // 记录并集观测到的显式身份：外桥可能只带通配身份，所属桥也可能如此。
        let merged_identity = merged
            .iter()
            .find_map(|item| item.workspace_identity.clone());
        let Some(mut row) = merged.pop() else {
            return Err(ZcodeError::of(
                if self.has_exhausted_controller()
                    || self
                        .quarantined_rows
                        .values()
                        .any(|q| q.row.task_id == session_id)
                {
                    codes::NOT_READY
                } else {
                    codes::NO_SESSION
                },
            ));
        };
        // ② 所属桥当代性：该行必须确在所属桥的当前完整视图中。
        let own = self
            .own_bridge(&row.workspace_path)
            .filter(|bridge| Self::bridge_confirms(bridge))
            .ok_or_else(|| ZcodeError::of(codes::NOT_READY))?;
        let verified = own
            .view_rows
            .iter()
            .find(|item| Self::same_address(item, &row) && Self::identity_compatible(item, &row))
            .cloned()
            .ok_or_else(|| ZcodeError::of(codes::NOT_READY))?;
        row = verified;
        if row.workspace_identity.is_none() {
            row.workspace_identity = merged_identity;
        }
        // ③ 冲突范围：确认视图并集参与判重（不同完整地址 = 歧义）。
        for view in self.confirming_views() {
            for item in view
                .view_rows
                .iter()
                .filter(|item| item.task_id == session_id)
            {
                if !Self::same_address(item, &row) || !Self::identity_compatible(item, &row) {
                    return Err(ZcodeError::of(codes::TARGET_AMBIGUOUS));
                }
            }
        }
        // ④ 未确认桥（`rows_ready` 之后只剩耗尽桥）的当代残存视图与隔离行：
        //    任何同名任务的出现都意味着一个不可信视图报告过该会话——不同地址 = 歧义，
        //    同地址也不能证明当前仍唯一（保守 NOT_READY）。空列表不授予写权。
        for (key, _, _) in self.candidate_workspaces() {
            let Some(bridge) = self.enum_bridges.get(&key) else {
                continue;
            };
            if Self::bridge_confirms(bridge) {
                continue;
            }
            let mentions_target = bridge
                .view_rows
                .iter()
                .any(|item| item.task_id == session_id);
            for item in bridge
                .view_rows
                .iter()
                .filter(|item| item.task_id == session_id)
            {
                if !Self::same_address(item, &row) || !Self::identity_compatible(item, &row) {
                    return Err(ZcodeError::of(codes::TARGET_AMBIGUOUS));
                }
            }
            // 耗尽桥：历史路径证据只允许用于**保守阻断**，绝不能用于授予写权。
            // 目标路径属于该桥曾报告的路径集时，该桥可能隐藏同路径的重复目标。
            if bridge.retired_controller_exhausted
                && (bridge.seen_workspace_paths_overflow
                    || bridge.seen_workspace_paths.contains(&row.workspace_path)
                    || bridge.workspace_path == row.workspace_path)
            {
                return Err(ZcodeError::of(codes::NOT_READY));
            }
            if mentions_target {
                return Err(ZcodeError::of(codes::NOT_READY));
            }
        }
        for quarantined in self
            .quarantined_rows
            .values()
            .filter(|q| q.row.task_id == session_id)
        {
            // 隔离行只证明「曾有一个不可信视图报告过该 taskId」：同地址不构成重复
            // （所属桥当代视图已确认该行），不同完整地址才是无法排除的重复目标。
            if !Self::same_address(&quarantined.row, &row)
                || !Self::identity_compatible(&quarantined.row, &row)
            {
                return Err(ZcodeError::of(codes::TARGET_AMBIGUOUS));
            }
        }
        if row.source_server_id.is_some() || row.remote_session_id.is_some() {
            return Err(ZcodeError::of(codes::NOT_READY));
        }
        let entry = self
            .entries
            .iter()
            .find(|entry| entry.workspace_path == row.workspace_path)
            .ok_or_else(|| ZcodeError::of(codes::NO_SESSION))?;
        if row
            .workspace_identity
            .as_ref()
            .is_some_and(|identity| entry.workspace_identity.as_ref() != Some(identity))
        {
            return Err(ZcodeError::of(codes::NOT_READY));
        }
        Ok(row)
    }

    /// **C-4（写资格）**：在只读 [`Self::confirmed_row`] 之上追加「当前覆盖」证明。
    ///
    /// 只读枚举（bind/列表/GET）与写资格**分离**：
    /// - 只读：耗尽桥残存视图为空、历史路径不交、无隔离行时仍可读取目标；
    /// - 写入：必须证明**所有候选范围当前完整覆盖**。耗尽桥的当代视图为空
    ///   不能证明目标缺席，历史路径不交也不是互斥证明（同一目录的不同路径
    ///   拼写/同 taskId 跨 workspace 都合法存在），且协议不提供跨 workspace 的
    ///   taskId 唯一域——因此任何非确认桥都拒绝写，只保留有证据时的健康写入。
    fn write_confirmed_row(&self, session_id: &str) -> ZResult<TaskRow> {
        let row = self.confirmed_row(session_id)?;
        // `rows_ready()` 之后，非确认桥只剩「耗尽桥」：它们不再产出完整快照，
        // 残存视图为空也不构成「目标不存在」的证据。
        for (key, _, _) in self.candidate_workspaces() {
            let Some(bridge) = self.enum_bridges.get(&key) else {
                return Err(ZcodeError::of(codes::NOT_READY));
            };
            if Self::bridge_confirms(bridge) {
                continue;
            }
            return Err(ZcodeError::of(codes::NOT_READY));
        }
        Ok(row)
    }

    fn rows_ready(&self) -> bool {
        let candidates = self.candidate_workspaces();
        if candidates.is_empty() {
            return false;
        }
        let distinct_workspaces: std::collections::BTreeSet<_> = self
            .entries
            .iter()
            .map(|entry| &entry.workspace_key)
            .collect();
        let mut identity_by_path = std::collections::BTreeMap::new();
        let mut path_by_key = std::collections::BTreeMap::new();
        let mut ambiguous_path = false;
        let mut ambiguous_key = false;
        for entry in &self.entries {
            if let Some(previous) = path_by_key.insert(&entry.workspace_key, &entry.workspace_path)
            {
                if previous != &entry.workspace_path {
                    ambiguous_key = true;
                }
            }
            if let Some(previous) =
                identity_by_path.insert(&entry.workspace_path, &entry.workspace_identity)
            {
                if previous != &entry.workspace_identity {
                    ambiguous_path = true;
                }
            }
        }
        let confirming = self.confirming_views();
        if confirming.is_empty() {
            return false;
        }
        // 缺桥/缺快照/被拒收/缺口失效的候选 = 覆盖未知：**本桥**必须重新给出完整
        // 快照，其它桥的旧视图不能替代（可能早于故障、无法证明不含洞）。
        // 耗尽范围不能证明为空；目标自身的覆盖和隔离行由 confirmed_row 核验。
        let unknown_uncovered =
            candidates
                .iter()
                .any(|(key, _, _)| match self.enum_bridges.get(key) {
                    Some(bridge)
                        if bridge.snapshot_seen
                            && !bridge.retired_controller_exhausted
                            && !bridge.controller_invalid =>
                    {
                        false
                    }
                    Some(bridge) if bridge.retired_controller_exhausted => false,
                    _ => true,
                });
        !unknown_uncovered
            && distinct_workspaces.len() <= MAX_ENUM_WORKSPACES
            && !ambiguous_path
            && !ambiguous_key
            && self.all_rows().len() <= MAX_TASK_ROWS
    }

    /// 枚举顺序：active workspace 优先，其余按 listing 顺序；上限
    /// [`MAX_ENUM_WORKSPACES`]（每 workspace 一条桥，防无界枚举）。
    fn candidate_workspaces(&self) -> Vec<(String, String, Option<String>)> {
        let mut candidates: Vec<(String, String, Option<String>)> = Vec::new();
        let mut push = |entry: &WorkspaceEntry| {
            if candidates.len() >= MAX_ENUM_WORKSPACES {
                return;
            }
            if candidates
                .iter()
                .any(|(key, _, _)| key == &entry.workspace_key)
            {
                return;
            }
            candidates.push((
                entry.workspace_key.clone(),
                entry.workspace_path.clone(),
                entry.workspace_identity.clone(),
            ));
        };
        if let Some(active) = &self.active_key {
            if let Some(entry) = self
                .entries
                .iter()
                .find(|entry| &entry.workspace_key == active)
                .or_else(|| {
                    self.entries
                        .iter()
                        .find(|entry| &entry.workspace_path == active)
                })
            {
                push(entry);
            }
        }
        for entry in &self.entries {
            push(entry);
        }
        candidates
    }
}

/// 一条 workspace listing 条目（只读解析产物）。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct WorkspaceEntry {
    workspace_path: String,
    workspace_identity: Option<String>,
    workspace_key: String,
}

/// 一条任务索引行（`address{workspacePath,taskId,workspaceIdentity?}`）。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct TaskRow {
    workspace_path: String,
    task_id: String,
    workspace_identity: Option<String>,
    source_server_id: Option<String>,
    remote_session_id: Option<String>,
}

/// 一个逻辑桥（= 一次 workspace-bridge-open）。
struct Bridge {
    relay_generation: Option<u64>,
    identity: RpcIdentity,
    assembler: FrameAssembler,
    started: Instant,
    initialized: watch::Sender<bool>,
    /// 与 `pending` 共用一个单调 request id 分配器（事件订阅也占号）。
    next_request_id: u32,
    pending: HashMap<u32, (oneshot::Sender<ChannelMessage>, Option<SubscriptionKind>)>,
    /// 调用方已放弃（超时/取消）但可能已写出的会话订阅请求：迟到 ACK 到达时
    /// 按其 subscriptionId 定向退订，避免宿主留下无主订阅。有界（FIFO 淘汰）。
    abandoned_subscriptions: AbandonedSubscriptions,
    /// 已交付给调用方、但其最终是否接受尚未确定的会话订阅 ACK。
    /// 调用方超时/取消时按此立即退订（与 `pending` 同一状态锁内裁决唯一归属）。
    delivered_subscription_acks: DeliveredSubscriptionAcks,
    /// 已验证但尚未完成会话绑定的 hello，仅在提交时并入全局能力证据。
    pending_hello: Option<(u32, Value)>,
    listener: Option<Listener>,
    /// 最近一次入站物理 `seq`（`None` = 尚未绑定，首帧任意）。
    last_seq: Option<u64>,
    /// 最近一次入站的逻辑消息号 `messageSeq`。同一逻辑消息的全部物理分片共享
    /// 该值（只有物理 `seq` 逐片递增），因此水位只能用于丢弃**严格更旧**的
    /// 消息；同值必须交给 [`FrameAssembler`] 按 `(messageSeq, fragmentIndex)`
    /// 去重/组装，否则首片之后的物理分片会被整条丢弃。
    last_message_seq: u64,
}

#[derive(Clone, Copy, Debug)]
enum SubscriptionKind {
    Conversation,
    Controller,
}

/// 已交付给调用方、但其最终是否接受尚未确定的会话订阅 ACK（有界）。
#[derive(Default)]
struct DeliveredSubscriptionAcks {
    subscriptions: HashMap<u32, (String, SubscriptionKind)>,
    order: std::collections::VecDeque<u32>,
}

const MAX_DELIVERED_SUBSCRIPTION_ACKS: usize = 32;

impl DeliveredSubscriptionAcks {
    fn insert(&mut self, id: u32, subscription: String, kind: SubscriptionKind) {
        if self
            .subscriptions
            .insert(id, (subscription, kind))
            .is_none()
        {
            self.order.push_back(id);
            while self.order.len() > MAX_DELIVERED_SUBSCRIPTION_ACKS {
                if let Some(oldest) = self.order.pop_front() {
                    self.subscriptions.remove(&oldest);
                }
            }
        }
    }

    fn take(&mut self, id: u32) -> Option<(String, SubscriptionKind)> {
        let subscription = self.subscriptions.remove(&id)?;
        if let Some(position) = self.order.iter().position(|value| *value == id) {
            self.order.remove(position);
        }
        Some(subscription)
    }
}

/// 已放弃订阅请求的墓碑（有界）。
#[derive(Default)]
struct AbandonedSubscriptions {
    ids: HashMap<u32, SubscriptionKind>,
    order: std::collections::VecDeque<u32>,
}

/// 同时保留的墓碑上限：真实场景只有极少数在途订阅会超时，32 已远超需要。
const MAX_ABANDONED_SUBSCRIPTION_ACKS: usize = 32;

impl AbandonedSubscriptions {
    fn insert(&mut self, id: u32, kind: SubscriptionKind) {
        if self.ids.insert(id, kind).is_none() {
            self.order.push_back(id);
            while self.order.len() > MAX_ABANDONED_SUBSCRIPTION_ACKS {
                if let Some(oldest) = self.order.pop_front() {
                    self.ids.remove(&oldest);
                }
            }
        }
    }

    fn take(&mut self, id: u32) -> Option<SubscriptionKind> {
        let kind = self.ids.remove(&id)?;
        if let Some(position) = self.order.iter().position(|value| *value == id) {
            self.order.remove(position);
        }
        Some(kind)
    }
}

impl Bridge {
    fn new(bridge_id: &str, relay_generation: Option<u64>) -> Self {
        let (initialized, _) = watch::channel(false);
        let identity = RpcIdentity::new(bridge_id);
        Self {
            relay_generation,
            assembler: FrameAssembler::new(identity.clone()),
            identity,
            started: Instant::now(),
            initialized,
            next_request_id: 0,
            pending: HashMap::new(),
            abandoned_subscriptions: AbandonedSubscriptions::default(),
            delivered_subscription_acks: DeliveredSubscriptionAcks::default(),
            pending_hello: None,
            listener: None,
            last_seq: None,
            last_message_seq: 0,
        }
    }
}

/// 事件监听路由（每个桥至多一个监听；id 即 EventListen 请求 id）。
#[derive(Debug, Clone, Copy)]
struct Listener {
    id: u32,
    kind: ListenerKind,
}

/// 监听类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ListenerKind {
    Controller,
    Conversation,
}

/// 一个已绑定会话（投影 + ACK 前暂存 + 重同步标记）。
struct SessionEntry {
    target: BoundTarget,
    bridge_id: String,
    /// 创建期间仅供协议接收暂存；绑定提交前不对读写入口发布。
    committed: bool,
    projection: Projection,
    /// 会话日志头指纹（T5 首次确认的 send 观察面）：快照 `logEpoch:seq` 的 id 形状
    /// 组合，只标识「日志头在哪」，**绝不**承载任何正文。快照整体替换、patch 前进
    /// `seq`、两者皆缺保持不变；无完整 (epoch, seq) 对 = `None`（无指纹证据）。
    log_fingerprint: Option<String>,
    /// 外部评审 C1：`model-selection.getView` 目录缓存（只含当前 provider 的模型/
    /// 档位名，id 形状）。快照 `config` 是扁平形状、不带模型目录，而目录形状
    /// （`has_model_catalog`）又是 model/thought 能力候选的必要条件——若只在写闸
    /// 之后的 `load` 里读目录，能力永远打不开（自锁）。本缓存由
    /// [`BridgeManager::ensure_selection_catalog`] 在读路径惰性填充，与投影 selection
    /// 合并出视图；`load` 直接复用，零额外 RPC。
    catalog: Option<SelectionView>,
    /// 最近一次目录读尝试对应的投影 revision（成功/失败都记；同 revision 不重试，
    /// revision 前进才允许再读——有界、不打爆宿主）。`None` = 本代际尚未尝试。
    catalog_attempted_at: Option<u64>,
    /// 最近一次因 provider 切换而等待异步刷新的 provider。缓存已清空时仍要记住它，
    /// 否则 A→B→C 的 C 帧看到 `catalog=None` 就不再排队刷新。
    catalog_refresh_provider: Option<String>,
    staged: Vec<StagedFrame>,
    staged_bytes: usize,
    /// 暂存帧/在途分片的总字节预算（来自 [`BridgeLimits::staged_bytes`]）。
    staged_budget: usize,
    fragments: ConversationFragments,
    needs_resync: bool,
    /// 物理缺口使在途会话订阅及其暂存快照失效。
    resync_epoch: u64,
    /// 连续重同步次数（成功后清零；超过 [`MAX_RESYNCS`] 停在 ready=false）。
    resync_attempts: u32,
    last_resync_at: Option<Instant>,
    stats: SessionStats,
}

impl SessionEntry {
    fn new(
        target: BoundTarget,
        bridge_id: String,
        projection_bytes: usize,
        staged_budget: usize,
    ) -> Self {
        let projection = Projection::with_limit(target.clone(), projection_bytes);
        Self {
            target,
            bridge_id,
            committed: true,
            projection,
            log_fingerprint: None,
            catalog: None,
            catalog_attempted_at: None,
            catalog_refresh_provider: None,
            staged: Vec::new(),
            staged_bytes: 0,
            staged_budget,
            fragments: ConversationFragments::default(),
            needs_resync: false,
            resync_epoch: 0,
            resync_attempts: 0,
            last_resync_at: None,
            stats: SessionStats::default(),
        }
    }

    /// 投影视图 + 目录缓存合并：快照 `config` 的当前选择三项为准，目录模型列表
    /// 来自缓存（快照不带目录）。当前模型不在目录里时保留快照自带的扁平档位项，
    /// 绝不虚构候选、绝不带入其他 provider。
    fn view_with_catalog(&self) -> SessionView {
        let mut view = self.projection.view();
        if let (Some(current), Some(catalog)) = (view.selection.as_mut(), self.catalog.as_ref()) {
            if catalog.provider == current.provider {
                let mut models = catalog.models.clone();
                // 当前模型若目录里没有（宿主刚换了模型/目录陈旧），保留快照自带项。
                if !models.iter().any(|choice| choice.model_id == current.model) {
                    models.append(&mut current.models);
                }
                current.models = models;
                // C1：目录分组是手机供应商选择器的唯一来源；只复制当前 provider 的
                // models 会让 UI 永远没有第二组。写入资格仍由 build_selection_command
                // 按目标组逐项校验，不因下发目录而放宽。
                current.providers = catalog.providers.clone();
            }
        }
        view
    }
}

/// ACK 前暂存的一条 logical frame。
struct StagedFrame {
    subscription_id: String,
    frame: Value,
}

/// 单会话的分片重组状态（第二层：应用级 logical frame 分片）。
#[derive(Default)]
struct ConversationFragments {
    assemblies: HashMap<String, FragmentAssembly>,
}

impl ConversationFragments {
    fn clear(&mut self) {
        self.assemblies.clear();
    }

    /// 在途分片总字节（用于会话级预算）。
    fn in_flight_bytes(&self) -> usize {
        self.assemblies
            .values()
            .map(|assembly| usize::try_from(assembly.logical_bytes).unwrap_or(usize::MAX))
            .fold(0usize, usize::saturating_add)
    }

    /// 接收一片 `kind:"fragment"` 的 wire candidate（TS `acceptFragment` 对位实现）。
    ///
    /// 键 = `topic\0subscriptionId\0logicalFrameId`；片数/总字节/CRC 冲突或片序号越界
    /// 一律 fail-closed；缺片由一个更高的 `logicalFrameOrdinal` 到来时判定为缺口。
    fn accept(
        &mut self,
        object: &Map<String, Value>,
        topic: &str,
        subscription: &str,
        budget: usize,
    ) -> FragmentOutcome {
        let Some(logical_frame_id) = object
            .get("logicalFrameId")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
        else {
            return FragmentOutcome::Fault;
        };
        let Some(fragment_index) = object.get("fragmentIndex").and_then(Value::as_u64) else {
            return FragmentOutcome::Fault;
        };
        let Some(fragment_count) = object.get("fragmentCount").and_then(Value::as_u64) else {
            return FragmentOutcome::Fault;
        };
        let Some(logical_bytes) = object.get("logicalBytes").and_then(Value::as_u64) else {
            return FragmentOutcome::Fault;
        };
        let Some(checksum) = object
            .get("checksum")
            .and_then(|checksum| checksum.get("value"))
            .and_then(Value::as_str)
        else {
            return FragmentOutcome::Fault;
        };
        let Some(data_base64) = object.get("dataBase64").and_then(Value::as_str) else {
            return FragmentOutcome::Fault;
        };
        let ordinal = object
            .get("logicalFrameOrdinal")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if fragment_count == 0
            || fragment_count > MAX_LOGICAL_FRAGMENTS
            || fragment_index >= fragment_count
            || logical_bytes == 0
            || usize::try_from(logical_bytes).map_or(true, |bytes| bytes > budget)
        {
            return FragmentOutcome::Fault;
        }
        let Ok(chunk) = base64::engine::general_purpose::STANDARD.decode(data_base64) else {
            return FragmentOutcome::Fault;
        };
        if chunk.is_empty() {
            return FragmentOutcome::Fault;
        }
        let key = format!("{topic}\u{0}{subscription}\u{0}{logical_frame_id}");
        // 缺口判定：同一订阅下更新的 logical frame 已开始，而旧的仍未收齐 →
        // 旧帧必定缺片（wire 候选按 physical message 连续下发），不得无限等待。
        let stale: Vec<String> = self
            .assemblies
            .iter()
            .filter(|(known, assembly)| known.as_str() != key && assembly.ordinal < ordinal)
            .map(|(known, _)| known.clone())
            .collect();
        if !stale.is_empty() {
            for known in stale {
                self.assemblies.remove(&known);
            }
            return FragmentOutcome::Fault;
        }
        if !self.assemblies.contains_key(&key) {
            if self.assemblies.len() >= MAX_FRAGMENT_ASSEMBLIES
                || self
                    .in_flight_bytes()
                    .saturating_add(usize::try_from(logical_bytes).unwrap_or(usize::MAX))
                    > budget
            {
                return FragmentOutcome::Fault;
            }
            let chunks = (0..fragment_count).map(|_| None).collect();
            self.assemblies.insert(
                key.clone(),
                FragmentAssembly {
                    fragment_count,
                    logical_bytes,
                    checksum: checksum.to_owned(),
                    ordinal,
                    chunks,
                    received: 0,
                },
            );
        }
        let Some(assembly) = self.assemblies.get_mut(&key) else {
            return FragmentOutcome::Fault;
        };
        if assembly.fragment_count != fragment_count
            || assembly.logical_bytes != logical_bytes
            || assembly.checksum != checksum
            || assembly.ordinal != ordinal
        {
            self.assemblies.remove(&key);
            return FragmentOutcome::Fault;
        }
        let slot = usize::try_from(fragment_index).expect("fragment index fits usize");
        if assembly.chunks[slot].is_some() {
            // 重复片：静默忽略（内存状态不变）。
            return FragmentOutcome::Incomplete;
        }
        assembly.chunks[slot] = Some(chunk);
        assembly.received += 1;
        if assembly.received < usize::try_from(fragment_count).expect("fragment count fits") {
            return FragmentOutcome::Incomplete;
        }
        let Some(assembly) = self.assemblies.remove(&key) else {
            return FragmentOutcome::Fault;
        };
        let expected = usize::try_from(assembly.logical_bytes).expect("logical bytes fit");
        let mut joined = Vec::with_capacity(expected);
        for piece in assembly.chunks.into_iter().flatten() {
            joined.extend_from_slice(&piece);
        }
        if joined.len() != expected
            || crc32_hex(&joined) != assembly.checksum
            // UTF-8 校验：重组结果必须是合法 JSON 文本（官方按 UTF-8 字节拼接）。
            || std::str::from_utf8(&joined).is_err()
        {
            return FragmentOutcome::Fault;
        }
        let Ok(frame) = serde_json::from_slice::<Value>(&joined) else {
            return FragmentOutcome::Fault;
        };
        if frame.get("topic").and_then(Value::as_str) != Some(topic)
            || frame.get("subscriptionId").and_then(Value::as_str) != Some(subscription)
        {
            return FragmentOutcome::Fault;
        }
        FragmentOutcome::Complete(frame)
    }
}

/// 一组在途分片（键 = topic\0subscriptionId\0logicalFrameId）。
struct FragmentAssembly {
    fragment_count: u64,
    logical_bytes: u64,
    checksum: String,
    ordinal: u64,
    chunks: Vec<Option<Vec<u8>>>,
    received: usize,
}

/// 一片分片的处理结果。
enum FragmentOutcome {
    /// 尚未收齐（或重复片）：静默忽略。
    Incomplete,
    /// 重组完成：logical frame。
    Complete(Value),
    /// schema/CRC/片数不符：fail-closed（会话置不新鲜 + 只读重同步）。
    Fault,
}

/// 单会话证据计数（暂存放行 / 只读重订阅；值本身不含任何业务数据）。
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct SessionStats {
    /// ACK 前暂存、激活后成功放行的帧数。
    pub staged_delivered: u64,
    /// 只读重订阅次数。
    pub resyncs: u64,
    /// 成功重组的 logical frame 分片数。
    pub fragments_reassembled: u64,
    /// 分片 schema/CRC/缺口故障次数（每次都要求重同步）。
    pub fragment_faults: u64,
    /// 因条数/字节预算被拒的帧数。
    pub frames_rejected: u64,
}

/// 桥管理器：同一 relay 上按 workspace/session 打开多个逻辑桥。
pub struct BridgeManager {
    shared: Arc<Shared>,
    /// 宿主 APP build 探针（默认读本机安装；测试注入固定值）。
    host_build: HostBuildProbe,
    /// 串行化绑定流程（bootstrap/枚举只做一次；并发 bind 不重复开桥）。
    setup: Arc<AsyncMutex<()>>,
    /// 串行化只读重订阅（缺口后的 snapshot 刷新）。
    resync: AsyncMutex<()>,
}

/// 一帧 `data` 的处理结果：既有错误/ACK 语义 + 本帧造成的会话视图变化。
///
/// `changed` **无论** `result` 成败都会计算：坏 CRC/解码/序号错误同样会把投影标成
/// `ready=false`，上层（Hub 事件泵）必须据此广播降级，否则手机一直停在旧卡面，
/// 直到一次无关 GET 才发现失效。`result` 只表示本帧是否被吸收，不改变「已发生的
/// 状态变化必须被发布」这一纪律。顺序按 sessionId 稳定排序。
#[derive(Debug)]
pub struct DataOutcome {
    /// 本帧是否被吸收（`Err` = 未吸收；ACK/退订仍照常尽力发出）。
    pub result: ZResult<()>,
    /// 本帧造成的会话视图变化（无变化 = 空）。
    pub changed: Vec<SessionView>,
    /// provider 切换后需要异步补读目录的会话。**绝不在收帧路径 await**：
    /// 目录 RPC 的应答也由同一条 Data 消费循环处理，同步等待会自等待超时。
    pub catalog_refresh: Vec<String>,
}

/// 管理器与 actor 共享的部分（状态锁 + sender 通道）。
/// **C-2 测试缝**：写资格提交钩子（生产恒不注入；`None` = 无钩子）。
#[cfg(test)]
type WriteQualificationHook = Arc<dyn Fn() + Send + Sync>;

/// **I10 测试缝**：枚举流程 generation reset 注入钩子（生产恒 `None`）。
#[cfg(test)]
type EnumGenerationResetHook = Arc<dyn Fn(&Shared) + Send + Sync>;

struct Shared {
    state: Arc<Mutex<Inner>>,
    relay: Arc<dyn RelaySink>,
    timing: BridgeTiming,
    limits: BridgeLimits,
    /// 有界命令队列：半开/拥塞时满队列立即以 `offline` 暴露，不无界增长。
    commands: mpsc::Sender<Command>,
    /// **C-2**：失效请求代次。`invalidate()` 在**取桥状态锁之前**先 +1，
    /// writer 的首次接纳提交据此拒绝「请求已到但状态尚未清」窗口内的旧帧。
    invalidate_epoch: std::sync::atomic::AtomicU64,
    /// **C-2 测试缝**：首次接纳提交的最后一次复核通过后、`start_send` 之前
    /// 调用的测试钩子（生产恒 `None`；`take()` 语义 = 只生效一次）。
    #[cfg(test)]
    write_qualification_hook: Mutex<Option<WriteQualificationHook>>,
    /// **I10 测试缝**：真实枚举流程释放锁后、二次取锁前注入 generation reset
    /// （生产恒 `None`）。
    #[cfg(test)]
    enum_generation_reset_hook: Mutex<Option<EnumGenerationResetHook>>,
}

impl BridgeManager {
    /// 生产构造（时序取官方口径）。
    ///
    /// **必须在 Tokio runtime 内构造**：内部会 `tokio::spawn` 出站 actor；
    /// 在 runtime 外调用会 panic（T7.1 Hub 在 Tauri runtime 中装配）。
    pub fn new(relay: Arc<dyn RelaySink>) -> Self {
        Self::with_timing(relay, BridgeTiming::default())
    }

    /// 注入时序（测试专用；生产不注册配置/IPC）。
    pub(crate) fn with_timing(relay: Arc<dyn RelaySink>, timing: BridgeTiming) -> Self {
        Self::with_timing_limits(relay, timing, BridgeLimits::default())
    }

    /// 注入时序与资源界限（测试专用；生产取默认界限）。
    pub(crate) fn with_timing_limits(
        relay: Arc<dyn RelaySink>,
        timing: BridgeTiming,
        limits: BridgeLimits,
    ) -> Self {
        let (commands, receiver) = mpsc::channel(limits.command_queue.max(1));
        let shared = Arc::new(Shared {
            state: Arc::new(Mutex::new(Inner::default())),
            relay,
            timing,
            limits,
            commands,
            invalidate_epoch: std::sync::atomic::AtomicU64::new(0),
            #[cfg(test)]
            write_qualification_hook: Mutex::new(None),
            #[cfg(test)]
            enum_generation_reset_hook: Mutex::new(None),
        });
        tokio::spawn(run_actor(Arc::downgrade(&shared), receiver));
        // TTL 监视器：分片重组过期是**时间驱动**的事实，而 `accept()` 只在有新入站
        // 帧时才被调用。静默丢失末片时永远没有下一帧，过期就永远检测不到——必须
        // 有独立的定时任务把「已过期的组装」标成需要重新同步，下一次读才会重新订阅。
        //
        // **M1（生命周期）**：任务只持 `Weak`，管理器销毁后自动退出——否则这个
        // 长驻任务会永久持有 `Arc<Shared>`，连带 `commands` sender 与状态锁一起
        // 泄漏（每次新建 manager 泄漏一整份实例与定时任务）。
        let setup = Arc::new(AsyncMutex::new(()));
        spawn_assembly_ttl_watch(Arc::downgrade(&shared), Arc::downgrade(&setup));
        Self {
            shared,
            host_build: super::host::default_probe(),
            setup,
            resync: AsyncMutex::new(()),
        }
    }

    /// 注入宿主 build 探针（测试专用；生产固定读本机安装）。
    #[cfg(test)]
    pub(crate) fn with_host_build(mut self, host_build: HostBuildProbe) -> Self {
        self.host_build = host_build;
        self
    }

    /// **C-2 测试缝**：在首次接纳提交的最后一次资格复核之后、`start_send` 之前
    /// 执行一次钩子（桥锁仍存活）。生产恒 `None`。
    #[cfg(test)]
    pub(crate) fn set_write_qualification_hook(&self, hook: Option<WriteQualificationHook>) {
        *self
            .shared
            .write_qualification_hook
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = hook;
    }

    /// **C-2 测试缝**：复现 `invalidate()` 的第一步（取锁前的失效请求代次 +1）。
    #[cfg(test)]
    pub(crate) fn request_invalidation_for_test(&self) {
        self.shared
            .invalidate_epoch
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// **I10 测试缝**：真实枚举流程释放第一把锁后、第二次取锁前注入 generation
    /// reset（模拟换代把 `workspaces` 清空）。
    #[cfg(test)]
    fn set_enum_generation_reset_hook(&self, hook: Option<EnumGenerationResetHook>) {
        *self
            .shared
            .enum_generation_reset_hook
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = hook;
    }

    /// 本轮运行真实观测到的宿主证据（未握手/未应用 schema = 未知）。
    ///
    /// `app_build` 每次调用现读（锁外读 plist，绝不在状态锁内做文件 IO）。
    pub fn host_evidence(&self) -> HostEvidence {
        let app_build = (self.host_build)();
        let inner = lock(&self.shared.state);
        HostEvidence {
            app_build,
            protocol_version: inner.protocol_version,
            schema_known: inner.schema_known,
            hello_known: inner.hello_known,
            interface: inner.interface,
            schema_fingerprint: inner.schema_shape.fingerprint(),
        }
    }

    /// relay 事件泵入口：一条已配对的 `data` payload。
    ///
    /// **兼容包装**：[`Self::on_data_outcome`] 的 `result` + `changed` 合并成旧签名
    /// （`Ok(changed)` / `Err(error)`）。既有调用方/测试可继续只关心错误；需要「错误
    /// 帧也要发布降级视图」的调用方（Hub 事件泵）必须走 `on_data_outcome`。
    pub async fn on_data(&self, payload: Value) -> ZResult<Vec<SessionView>> {
        let DataOutcome {
            result,
            mut changed,
            ..
        } = self.on_data_outcome(payload).await;
        result.map(|()| std::mem::take(&mut changed))
    }

    /// relay 事件泵入口（完整结果）：一条已配对的 `data` payload。
    ///
    /// 只做解析/路由，**不 await 网络**（ACK 走 actor 队列），因此事件泵不会被慢路径拖住；
    /// 缺口/协议不符/坏 CRC/未知 schema 只置 `ready=false` 并标记重同步，读面下次访问时
    /// 取新快照。
    ///
    /// **无论 `result` 成败**都在同一把状态锁内做前后快照 diff（按 sessionId 稳定排序）：
    /// 错误帧同样可能已经改写了投影（例如把会话标成不新鲜），这些变化必须原样上报，
    /// 否则上层无法广播降级。ACK/退订仍照常尽力发出。
    pub async fn on_data_outcome(&self, payload: Value) -> DataOutcome {
        let (result, acks, releases, changed, stale_catalogs) = {
            let mut inner = lock(&self.shared.state);
            // 前/后快照与 `handle_data` 在同一把状态锁内：视图差异就是「本帧」
            // 的效果，不会混入锁外其它调用者的读写。
            // 前后视图都走「投影 + 目录缓存」合并（与读路径同一出口）：广播面若用
            // 原始投影，实时帧会把 GET 合并出的完整模型目录整体覆盖掉（外部评审
            // P2：手机在会话事件上整包覆盖状态，目录随帧丢失且 ready=true 不补拉）。
            let before: HashMap<String, SessionView> = inner
                .sessions
                .iter()
                .filter(|(_, entry)| entry.committed)
                .map(|(session_id, entry)| (session_id.clone(), entry.view_with_catalog()))
                .collect();
            let (result, acks, releases) = inner.handle_data(&payload);
            // 成败都做 diff：错误帧的降级/恢复视图同样是「本帧真实发生的状态变化」。
            let mut changed = Vec::new();
            for (session_id, entry) in inner.sessions.iter() {
                if !entry.committed {
                    continue;
                }
                let after = entry.view_with_catalog();
                if before.get(session_id) != Some(&after) {
                    changed.push(after);
                }
            }
            // 稳定顺序（HashMap 迭代序随机）：同一批变化的事件顺序可复现。
            changed.sort_by(|left, right| left.session_id.cmp(&right.session_id));
            // C1 实时切换：目录缓存按 provider 失效。桌面从 A 切到 B 时，若缓存仍属于
            // A，本帧不能下发空/旧分组；先清缓存，锁外补读 B 目录，再发布刷新后的视图。
            let mut stale_catalogs = Vec::new();
            for view in &changed {
                let Some(entry) = inner.sessions.get_mut(&view.session_id) else {
                    continue;
                };
                let current_provider = entry
                    .projection
                    .view()
                    .selection
                    .as_ref()
                    .map(|current| current.provider.clone());
                let provider_changed = current_provider.as_ref().is_some_and(|current| {
                    entry
                        .catalog
                        .as_ref()
                        .is_some_and(|catalog| catalog.provider != *current)
                        || (entry.catalog.is_none()
                            && entry
                                .catalog_refresh_provider
                                .as_deref()
                                .is_some_and(|provider| provider != current))
                });
                if provider_changed {
                    entry.catalog = None;
                    entry.catalog_attempted_at = None;
                    entry.catalog_refresh_provider = current_provider;
                    stale_catalogs.push(view.session_id.clone());
                }
            }
            (result, acks, releases, changed, stale_catalogs)
        };
        for ack in acks {
            let _ = self.shared.commands.try_send(Command::SendFrame {
                payload: ack,
                expected_generation: None,
                reply: None,
            });
        }
        for release in releases {
            let _ = self.shared.commands.try_send(release);
        }
        DataOutcome {
            result,
            changed,
            catalog_refresh: stale_catalogs,
        }
    }

    /// 连接代际变化：丢弃旧代际的全部桥/投影/临时绑定。
    pub async fn invalidate(&self, generation: u64) {
        // **C-2**：失效请求先行（放在取锁之前）。writer 的最后一次接纳提交会
        // 比对这一代次：请求已到、状态尚未清（本调用可能正阻塞在桥锁上）时，
        // 旧帧也不得被接纳。与 start_send 的互斥由同一把桥锁提供。
        self.shared
            .invalidate_epoch
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        {
            let mut inner = lock(&self.shared.state);
            if generation < inner.generation {
                return;
            }
            // 尽力退订（读面生命周期帧，零写）：会话订阅 + controller 订阅。
            let session_subscriptions: Vec<(String, String)> = inner
                .sessions
                .values()
                .filter_map(|entry| {
                    entry
                        .projection
                        .subscription_id()
                        .map(|subscription| (entry.bridge_id.clone(), subscription.to_owned()))
                })
                .collect();
            let controller_subscriptions: Vec<(String, String)> = inner
                .workspaces
                .as_ref()
                .map(|cache| {
                    cache
                        .enum_bridges
                        .values()
                        .filter_map(|bridge| {
                            bridge
                                .controller_subscription
                                .clone()
                                .map(|subscription| (bridge.bridge_id.clone(), subscription))
                        })
                        .collect()
                })
                .unwrap_or_default();
            let mut releases = Vec::new();
            for (bridge_id, subscription) in session_subscriptions {
                if let Some(command) = inner.release_command(
                    &bridge_id,
                    AGENT_CHANNEL,
                    AGENT_UNSUBSCRIBE_CONVERSATION_METHOD,
                    &subscription,
                ) {
                    releases.push(command);
                }
            }
            for (bridge_id, subscription) in controller_subscriptions {
                if let Some(command) = inner.release_command(
                    &bridge_id,
                    WINDOW_CONTROLLER_CHANNEL,
                    CONTROLLER_UNSUBSCRIBE_METHOD,
                    &subscription,
                ) {
                    releases.push(command);
                }
            }
            inner.generation = generation;
            // 唤醒旧代索引收帧窗，使其及时发现换代而非占用旧绑定闸到超时。
            inner.enum_notify.notify_waiters();
            inner.bridges.clear();
            inner.sessions.clear();
            inner.workspaces = None;
            inner.app_waiters.clear();
            // 证据只属本代际：换代后握手/schema 事实全部作废（未重新取证 = 未知），
            // 接口形状证据一并全清（未重新观察 = 全未见）。
            inner.hello_known = false;
            inner.schema_known = false;
            inner.protocol_version = None;
            inner.interface.invalidate();
            inner.schema_shape.invalidate();
            // C01 顺序铁律：**先**入队旧桥退订（它们仍要沿用旧计数），**最后** Reset。
            // 反过来会让 Reset 把退订帧的序号清零重排（同一 bridge id 上出现
            // seq=1 重复，E 用例已实证）。Reset 仍在持锁期间入队：新代际的桥要先
            // 拿这把锁才能创建/写帧，因此 Reset 必然排在它们之前，不会清掉新桥
            // 计数；try_send 失败时旧计数最多残留（bridge id 唯一，绝不误用），
            // 由下一次换代或定向 Retire 清理。
            for release in releases.drain(..) {
                let _ = self.shared.commands.try_send(release);
            }
            let _ = self.shared.commands.try_send(Command::Reset);
        }
    }

    /// 精确绑定一个会话（bootstrap → 枚举 → 精确 taskId → 会话桥 → 会话订阅）。
    pub(crate) fn cached_target(&self, key: &TargetKey) -> ZResult<BoundTarget> {
        let inner = lock(&self.shared.state);
        inner
            .sessions
            .get(&key.session_id)
            .filter(|entry| entry.committed && entry.target.bridge_generation() == inner.generation)
            .map(|entry| entry.target.clone())
            .ok_or_else(|| ZcodeError::of(codes::NOT_READY))
    }

    pub(crate) async fn bind_current(&self, key: &TargetKey) -> ZResult<BoundTarget> {
        let _setup = self.setup.lock().await;
        let target = self.cached_target(key)?;
        let generation = target.bridge_generation();
        let listing = self
            .shared
            .app_request(WORKSPACE_LIST_REQUEST, None, generation, None)
            .await?;
        let entries = listing
            .get("result")
            .and_then(|v| v.get("workspaces"))
            .and_then(Value::as_array)
            .ok_or_else(|| ZcodeError::of(codes::NOT_READY))?;
        let fresh_entries: Vec<WorkspaceEntry> = entries
            .iter()
            .map(parse_workspace_entry)
            .collect::<Option<_>>()
            .ok_or_else(|| ZcodeError::of(codes::NOT_READY))?;
        let mut matches = fresh_entries
            .iter()
            .filter(|entry| entry.workspace_path == target.workspace_path);
        let entry = matches
            .next()
            .ok_or_else(|| ZcodeError::of(codes::NO_SESSION))?;
        if matches.any(|other| other.workspace_identity != entry.workspace_identity) {
            return Err(ZcodeError::of(codes::TARGET_AMBIGUOUS));
        }
        self.shared.load_tasks(generation).await?;
        let inner = lock(&self.shared.state);
        if inner.generation != generation {
            return Err(stale());
        }
        if !inner
            .sessions
            .get(&key.session_id)
            .is_some_and(|entry| entry.target.same_binding(&target))
        {
            return Err(ZcodeError::of(codes::NOT_READY));
        }
        let cache = inner
            .workspaces
            .as_ref()
            .filter(|cache| cache.generation == generation && cache.rows_ready())
            .ok_or_else(|| ZcodeError::of(codes::NOT_READY))?;
        let fresh_set = fresh_entries
            .iter()
            .collect::<std::collections::BTreeSet<_>>();
        let cached_set = cache
            .entries
            .iter()
            .collect::<std::collections::BTreeSet<_>>();
        if fresh_set.len() != fresh_entries.len()
            || cached_set.len() != cache.entries.len()
            || fresh_set != cached_set
            || !inner.index_fragments_complete(cache)
        {
            return Err(ZcodeError::of(codes::NOT_READY));
        }
        let row = cache.confirmed_row(&key.session_id)?;
        if row
            .workspace_identity
            .as_ref()
            .zip(entry.workspace_identity.as_ref())
            .is_some_and(|(row_id, entry_id)| row_id != entry_id)
        {
            return Err(ZcodeError::of(codes::TARGET_AMBIGUOUS));
        }
        let identity = row
            .workspace_identity
            .clone()
            .or(entry.workspace_identity.clone());
        let workspace_key = identity
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .unwrap_or(&row.workspace_path);
        if row.workspace_path != target.workspace_path
            || identity != target.workspace_identity
            || workspace_key != target.workspace_key
        {
            return Err(ZcodeError::of(codes::NO_SESSION));
        }
        Ok(target)
    }

    pub async fn bind(&self, key: &TargetKey) -> ZResult<BoundTarget> {
        let session_id = key.session_id.as_str();
        // 原样匹配：空/首尾空白/任何归一化都不接受。
        if session_id.is_empty() || session_id.trim() != session_id {
            return Err(ZcodeError::of(codes::NO_SESSION));
        }
        let _setup = self.setup.lock().await;
        let generation = lock(&self.shared.state).generation;
        let cached = {
            let inner = lock(&self.shared.state);
            // N1：只有全部候选耗尽才拒绝缓存绑定；个别候选耗尽交给
            // rows_ready/confirmed_row 的保守规则裁决。
            if inner.workspaces.as_ref().is_some_and(|cache| {
                let candidates = cache.candidate_workspaces();
                !candidates.is_empty()
                    && candidates.iter().all(|(key, _, _)| {
                        cache
                            .enum_bridges
                            .get(key)
                            .is_some_and(|bridge| bridge.retired_controller_exhausted)
                    })
            }) {
                return Err(ZcodeError::of(codes::NOT_READY));
            }
            inner
                .sessions
                .get(session_id)
                .filter(|entry| entry.committed && entry.target.bridge_generation() == generation)
                .map(|entry| entry.target.clone())
        };
        if let Some(target) = cached {
            let needs_refresh = {
                let inner = lock(&self.shared.state);
                !inner
                    .workspaces
                    .as_ref()
                    .is_some_and(|cache| cache.generation == generation && cache.rows_ready())
            };
            if needs_refresh {
                // **C01**：workspace-list-updated 会清空列表条目（entries/rows），
                // 此时仅刷新任务索引不够——候选列表为空，controller 永远不会重订阅。
                // 必须先按官方 listing 重新发现 workspace，再枚举任务。
                let listing_empty = {
                    let inner = lock(&self.shared.state);
                    inner
                        .workspaces
                        .as_ref()
                        .is_none_or(|cache| cache.entries.is_empty())
                };
                if listing_empty {
                    self.shared.load_workspaces(generation).await?;
                }
                self.shared.load_tasks(generation).await?;
            }
            let inner = lock(&self.shared.state);
            if inner.generation != generation
                || !inner
                    .sessions
                    .get(session_id)
                    .is_some_and(|entry| entry.committed && entry.target.same_binding(&target))
            {
                return Err(stale());
            }
            let cache = inner
                .workspaces
                .as_ref()
                .filter(|cache| cache.generation == generation && cache.rows_ready())
                .ok_or_else(|| ZcodeError::of(codes::NOT_READY))?;
            if !inner.index_fragments_complete(cache) {
                return Err(ZcodeError::of(codes::NOT_READY));
            }
            let row = cache.confirmed_row(session_id)?;
            let listing_identity = cache
                .entries
                .iter()
                .find(|entry| entry.workspace_path == row.workspace_path)
                .and_then(|entry| entry.workspace_identity.clone());
            let identity = row.workspace_identity.clone().or(listing_identity);
            let workspace_key = identity
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or(&row.workspace_path);
            if row.workspace_path != target.workspace_path
                || identity != target.workspace_identity
                || workspace_key != target.workspace_key
            {
                return Err(ZcodeError::of(codes::NOT_READY));
            }
            return Ok(target);
        }
        if lock(&self.shared.state).sessions.len() >= self.shared.limits.sessions {
            // 会话数有界：必须由上层释放（换代）或显式回收，绝不无界增长。
            return Err(ZcodeError::of(codes::PAYLOAD_TOO_LARGE));
        }

        let workspaces = self.shared.load_workspaces(generation).await?;
        let rows = self.shared.load_tasks(generation).await?;
        let row = {
            let inner = lock(&self.shared.state);
            let cache = inner
                .workspaces
                .as_ref()
                .filter(|cache| cache.generation == generation)
                .ok_or_else(|| ZcodeError::of(codes::NOT_READY))?;
            cache.confirmed_row(session_id)?
        };
        let entry_identity = workspaces
            .iter()
            .find(|entry| entry.workspace_path == row.workspace_path)
            .and_then(|entry| entry.workspace_identity.clone());
        let workspace_identity = row.workspace_identity.clone().or(entry_identity);
        let workspace_key = workspace_identity
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| row.workspace_path.clone());
        let target = BoundTarget {
            session_id: session_id.to_owned(),
            workspace_path: row.workspace_path.clone(),
            workspace_identity,
            workspace_key,
            generation,
            bridge_generation: None,
            binding_lease: None,
        };
        {
            let inner = lock(&self.shared.state);
            if inner.generation != generation {
                return Err(stale());
            }
            let current = inner.workspaces.as_ref().filter(|cache| {
                cache.generation == generation
                    && cache.rows_ready()
                    && cache.all_rows() == rows
                    && inner.index_confirms_target(&target)
            });
            if current.is_none() {
                return Err(ZcodeError::of(codes::NOT_READY));
            }
        }
        self.shared.open_session(&target, Some(&rows)).await
    }

    /// 读取绑定会话的投影（必要时先按只读方式重取快照）。
    pub async fn session(&self, target: &BoundTarget) -> ZResult<SessionView> {
        self.session_within(target, None).await
    }

    /// 有界只读视图：`budget = Some(t)` 时整次读（含内部重订阅的每个 RPC）不超过
    /// `t`，到期以 `not_ready` 收口（不取消 future、不留下未激活的重订阅）。
    async fn session_within(
        &self,
        target: &BoundTarget,
        budget: Option<Duration>,
    ) -> ZResult<SessionView> {
        let deadline = budget.map(|budget| {
            Instant::now()
                .checked_add(budget)
                .unwrap_or_else(Instant::now)
        });
        let needs_resync = {
            let inner = lock(&self.shared.state);
            if inner.generation != target.bridge_generation() {
                return Err(stale());
            }
            let Some(entry) = inner.sessions.get(&target.session_id) else {
                return Err(ZcodeError::of(codes::NO_SESSION));
            };
            if !entry.target.same_binding(target) {
                return Err(stale());
            }
            if !entry.committed {
                return Err(ZcodeError::of(codes::NOT_READY));
            }
            entry.needs_resync
        };
        if needs_resync {
            self.shared
                .resync_until(target, &self.resync, deadline)
                .await?;
        }
        let inner = lock(&self.shared.state);
        let entry = inner
            .sessions
            .get(&target.session_id)
            .ok_or_else(|| ZcodeError::of(codes::NO_SESSION))?;
        if inner.generation != target.bridge_generation() || !entry.target.same_binding(target) {
            return Err(stale());
        }
        if !entry.committed {
            return Err(ZcodeError::of(codes::NOT_READY));
        }
        Ok(entry.view_with_catalog())
    }

    /// 外部评审 C1：在**读路径**惰性、单飞、有界地取一次 `model-selection.getView`
    /// 目录（绑定会话、投影就绪时才读；不经任何能力闸）——目录形状
    /// （`has_model_catalog` / `has_thought_levels`）是 model/thought 能力候选的必要
    /// 条件，不能只在写闸之后的 [`SelectionPort::load`] 里采集，否则能力永远打不开。
    ///
    /// 节流：同一投影 revision 只尝试一次（成功/失败都记位），revision 前进才允许再读
    /// （有界、不打爆宿主）；失败只记位不报错（读失败 = 本 revision 无目录证据，
    /// resolver 侧按缺形状保守关闭）。`invalidate` 随 `sessions` 整体清空。
    /// 会话未在册/未就绪/代际不符 → 零 RPC。
    pub(crate) async fn ensure_selection_catalog(&self, session_id: &str) -> bool {
        let Some((target, config, provider, revision)) = ({
            let mut inner = lock(&self.shared.state);
            let Some(entry) = inner.sessions.get_mut(session_id) else {
                return false;
            };
            if !entry.committed || !entry.projection.is_ready() {
                return false;
            }
            let view = entry.projection.view();
            let Some(revision) = view.revision else {
                return false;
            };
            if entry.catalog_attempted_at == Some(revision) {
                return false;
            }
            // 占位记尝试（单飞：并发第二个调用方看到同 revision 已记位即退出）。
            entry.catalog_attempted_at = Some(revision);
            let current = view.selection.as_ref();
            let Some(current) = current else {
                return false;
            };
            let provider = current.provider.clone();
            let levels = current
                .models
                .iter()
                .find(|choice| choice.model_id == current.model)
                .map(|choice| choice.thought_levels.clone())
                .unwrap_or_default();
            let config = serde_json::json!({
                "provider": current.provider,
                "model": current.model,
                "thought": current.thought,
                "thoughtLevels": levels,
            });
            Some((entry.target.clone(), config, provider, revision))
        }) else {
            return false;
        };
        let budget = self.shared.timing.rpc;
        let body = match self
            .call_with_timeout(
                &target,
                MODEL_SELECTION_CHANNEL,
                MODEL_SELECTION_GET_VIEW_METHOD,
                Vec::new(),
                budget,
            )
            .await
        {
            Ok(body) => body,
            Err(_) => {
                self.clear_catalog_attempt(session_id, revision);
                return false;
            }
        };
        let mut raw = if body.is_object() {
            body
        } else {
            serde_json::json!({})
        };
        if let Some(object) = raw.as_object_mut() {
            object.insert("config".to_owned(), config);
        }
        let Ok(selection) = parse_selection_view(&raw) else {
            self.clear_catalog_attempt(session_id, revision);
            return false;
        };
        let mut inner = lock(&self.shared.state);
        let Some(entry) = inner.sessions.get_mut(session_id) else {
            return false;
        };
        // RPC 期间 provider 已再次切换/重绑/换代：迟到结果不得写回当前缓存。
        // 同时清掉本 revision 的尝试位，让当前 provider 的下一轮可重试。
        let current = entry.projection.view();
        let still_current = entry.target.same_binding(&target)
            && current.revision == Some(revision)
            && current
                .selection
                .as_ref()
                .is_some_and(|selection| selection.provider == provider);
        if !still_current {
            if entry.catalog_attempted_at == Some(revision) {
                entry.catalog_attempted_at = None;
            }
            return false;
        }
        // T3：目录解析成功即采集目录/档位形状（只认当前 provider；失败不观察）。
        inner.interface.observe_selection_catalog(&raw);
        let Some(entry) = inner.sessions.get_mut(session_id) else {
            return false;
        };
        entry.catalog = Some(selection);
        entry.catalog_refresh_provider = None;
        true
    }

    /// 刷新失败/结果过期后清尝试位；只清仍属于本次 revision 的占位，
    /// 不踩掉更新 revision 的并发尝试。
    fn clear_catalog_attempt(&self, session_id: &str, revision: u64) {
        let mut inner = lock(&self.shared.state);
        if let Some(entry) = inner.sessions.get_mut(session_id) {
            if entry.catalog_attempted_at == Some(revision) {
                entry.catalog_attempted_at = None;
            }
        }
    }

    /// 当前会话的合并视图（供目录刷新任务在 RPC 完成后发布最新帧）。
    pub(crate) fn session_view(&self, session_id: &str) -> Option<SessionView> {
        let inner = lock(&self.shared.state);
        inner
            .sessions
            .get(session_id)
            .filter(|entry| entry.committed)
            .map(|entry| entry.view_with_catalog())
    }

    /// 在绑定会话的桥上发一次 RPC（读调用；T3 起才用于写命令）。
    ///
    /// `ready=false` 时**零发送**（缺口/未取到快照期间控制面零写）。
    pub async fn call(
        &self,
        target: &BoundTarget,
        channel: &str,
        method: &str,
        args: Vec<Value>,
    ) -> ZResult<Value> {
        self.call_with_timeout(target, channel, method, args, self.shared.timing.rpc)
            .await
    }

    /// 带显式应答窗的 RPC（T3 写命令：ACK 窗由调用方给出，如 `command::ACK_TIMEOUT` 20s）。
    ///
    /// `timeout` 直接作为本调用 RPC 待答条目的期限：超窗时**本层**清账
    /// （`unregister_rpc`）并返回 `not_ready`——因此调用方不得再外套超时，
    /// 否则取消 future 会绕过清理，在 pending 里留下永不回收的 waiter。
    pub async fn call_with_timeout(
        &self,
        target: &BoundTarget,
        channel: &str,
        method: &str,
        args: Vec<Value>,
        timeout: Duration,
    ) -> ZResult<Value> {
        // **C-2**：失效请求代次在调用入口捕获：调用开始之后到达的任何
        // invalidate（即使仍阻塞在桥锁上）都让首次接纳提交拒绝本帧。
        let invalidate_epoch = self
            .shared
            .invalidate_epoch
            .load(std::sync::atomic::Ordering::SeqCst);
        let (bridge_id, needs_resync) = {
            let inner = lock(&self.shared.state);
            if inner.generation != target.bridge_generation() {
                return Err(stale());
            }
            let Some(entry) = inner.sessions.get(&target.session_id) else {
                return Err(ZcodeError::of(codes::NO_SESSION));
            };
            if !entry.committed || !entry.target.same_binding(target) {
                return Err(stale());
            }
            (entry.bridge_id.clone(), entry.needs_resync)
        };
        if needs_resync {
            self.shared.resync(target, &self.resync).await?;
        }
        {
            let inner = lock(&self.shared.state);
            let ready = inner
                .sessions
                .get(&target.session_id)
                .map(|entry| entry.projection.is_ready())
                .unwrap_or(false);
            if !ready {
                return Err(ZcodeError::of(codes::NOT_READY));
            }
        }
        // 就绪闸随命令一起交给 actor，在真正写帧前复核：并发缺口 →
        // 「检查通过、写前已失效」的窗口必须零写（quality I-4）。
        let guard = RpcGuard {
            session_id: target.session_id.clone(),
            generation: target.bridge_generation(),
            target: target.clone(),
            bridge_id: bridge_id.clone(),
            queue_expectation: None,
            eligibility: Default::default(),
            invalidate_epoch,
        };
        let message = self
            .shared
            .rpc_call(&bridge_id, channel, method, args, timeout, Some(guard))
            .await?;
        Ok(message.body)
    }

    /// **C-2 / Major 4**：与 [`Self::call_with_timeout`] 同一条路径，额外返回
    /// writer 的三态写出事实（`NotWritten` = 确证零写；`Unknown` = 可能已写）。
    ///
    /// 用于手动 Send/Stop 等普通写入口：就绪失败/代际失效不能再被按错误码
    /// 猜成「可能已写」。
    pub(crate) async fn call_with_timeout_tracked(
        &self,
        target: &BoundTarget,
        channel: &str,
        method: &str,
        args: Vec<Value>,
        timeout: Duration,
    ) -> (super::types::WriteFact, ZResult<Value>) {
        let invalidate_epoch = self
            .shared
            .invalidate_epoch
            .load(std::sync::atomic::Ordering::SeqCst);
        let (bridge_id, needs_resync) = {
            let inner = lock(&self.shared.state);
            if inner.generation != target.bridge_generation() {
                return (super::types::WriteFact::NotWritten, Err(stale()));
            }
            let Some(entry) = inner.sessions.get(&target.session_id) else {
                return (
                    super::types::WriteFact::NotWritten,
                    Err(ZcodeError::of(codes::NO_SESSION)),
                );
            };
            if !entry.committed || !entry.target.same_binding(target) {
                return (super::types::WriteFact::NotWritten, Err(stale()));
            }
            (entry.bridge_id.clone(), entry.needs_resync)
        };
        if needs_resync {
            if let Err(error) = self.shared.resync(target, &self.resync).await {
                return (super::types::WriteFact::NotWritten, Err(error));
            }
        }
        {
            let inner = lock(&self.shared.state);
            let ready = inner
                .sessions
                .get(&target.session_id)
                .map(|entry| entry.projection.is_ready())
                .unwrap_or(false);
            if !ready {
                return (
                    super::types::WriteFact::NotWritten,
                    Err(ZcodeError::of(codes::NOT_READY)),
                );
            }
        }
        let guard = RpcGuard {
            session_id: target.session_id.clone(),
            generation: target.bridge_generation(),
            target: target.clone(),
            bridge_id: bridge_id.clone(),
            queue_expectation: None,
            eligibility: Default::default(),
            invalidate_epoch,
        };
        let (fact, result) = self
            .shared
            .rpc_call_tracked(&bridge_id, channel, method, args, timeout, Some(guard))
            .await;
        match result {
            Ok(message) => (fact, Ok(message.body)),
            Err(error) => (fact, Err(error)),
        }
    }

    /// **C01 / R04**：插队写帧——与 [`Self::call_with_timeout`] 同一条路径，
    /// 额外把官方队列身份塞进 actor 就绪闸，在真正写帧前复核。
    #[allow(clippy::too_many_arguments)]
    pub async fn call_with_timeout_and_queue_expectation(
        &self,
        target: &BoundTarget,
        channel: &str,
        method: &str,
        args: Vec<Value>,
        timeout: Duration,
        queue_item_ids: Vec<String>,
        requires_choice: bool,
        eligibility: super::types::WriteEligibility,
    ) -> super::types::QueueGuardedCall {
        self.call_with_timeout_and_optional_expectation(
            target,
            channel,
            method,
            args,
            timeout,
            Some((queue_item_ids, requires_choice)),
            eligibility,
        )
        .await
    }

    /// **C-2**：只带回合资格、不带队列身份的守卫写入口（手动 Stop）。
    ///
    /// 与队列版本共用同一 writer 就绪闸；区别只在 `queue_expectation = None`
    /// （不按队列身份拒绝），回合资格（`expected_foreground_execution_id`）
    /// 一路带到首次接纳前复核。
    pub async fn call_with_timeout_and_turn_eligibility(
        &self,
        target: &BoundTarget,
        channel: &str,
        method: &str,
        args: Vec<Value>,
        timeout: Duration,
        eligibility: super::types::WriteEligibility,
    ) -> super::types::QueueGuardedCall {
        self.call_with_timeout_and_optional_expectation(
            target,
            channel,
            method,
            args,
            timeout,
            None,
            eligibility,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn call_with_timeout_and_optional_expectation(
        &self,
        target: &BoundTarget,
        channel: &str,
        method: &str,
        args: Vec<Value>,
        timeout: Duration,
        queue: Option<(Vec<String>, bool)>,
        eligibility: super::types::WriteEligibility,
    ) -> super::types::QueueGuardedCall {
        use super::types::QueueGuardedCall;
        let invalidate_epoch = self
            .shared
            .invalidate_epoch
            .load(std::sync::atomic::Ordering::SeqCst);
        // 用纯数据重建判据：`known` 必为 true（调用方只在已知队列上传期望），
        // `held` 用一个「与 ids 完全一致」的占位选择表达「要求处置」。
        let expectation = queue.map(|(queue_item_ids, requires_choice)| {
            super::local_queue::types::PriorityQueueExpectation {
                known: true,
                item_ids: queue_item_ids.clone(),
                held: if requires_choice {
                    Some(super::types::HeldQueueChoice {
                        disposition: super::types::HeldQueueDisposition::KeepQueueAndSend,
                        expected_queue_item_ids: queue_item_ids,
                    })
                } else {
                    None
                },
            }
        });
        let (bridge_id, needs_resync) = {
            let inner = lock(&self.shared.state);
            if inner.generation != target.bridge_generation() {
                return QueueGuardedCall::NotSubmitted(stale());
            }
            let Some(entry) = inner.sessions.get(&target.session_id) else {
                return QueueGuardedCall::NotSubmitted(ZcodeError::of(codes::NO_SESSION));
            };
            if !entry.committed || !entry.target.same_binding(target) {
                return QueueGuardedCall::NotSubmitted(stale());
            }
            (entry.bridge_id.clone(), entry.needs_resync)
        };
        if needs_resync {
            match self.shared.resync(target, &self.resync).await {
                Ok(()) => {}
                Err(error) => return QueueGuardedCall::NotSubmitted(error),
            }
        }
        {
            let inner = lock(&self.shared.state);
            let ready = inner.sessions.get(&target.session_id).is_some_and(|entry| {
                entry.projection.is_ready()
                    && expectation
                        .as_ref()
                        .is_none_or(|expectation| expectation.matches(&entry.projection.view()))
            });
            if !ready {
                return QueueGuardedCall::NotSubmitted(ZcodeError::of(codes::NOT_READY));
            }
        }
        let guard = RpcGuard {
            session_id: target.session_id.clone(),
            generation: target.bridge_generation(),
            target: target.clone(),
            bridge_id: bridge_id.clone(),
            queue_expectation: expectation.map(Box::new),
            eligibility,
            invalidate_epoch,
        };
        let (fact, result) = self
            .shared
            .rpc_call_tracked(&bridge_id, channel, method, args, timeout, Some(guard))
            .await;
        // 三态写出事实直接分流：不再用信封登记表或错误码猜「是否已写」。
        match fact {
            super::types::WriteFact::NotWritten => QueueGuardedCall::NotSubmitted(
                result
                    .err()
                    .unwrap_or_else(|| ZcodeError::of(codes::NOT_READY)),
            ),
            super::types::WriteFact::Written => {
                QueueGuardedCall::Written(result.map(|message| message.body))
            }
            super::types::WriteFact::Unknown => {
                QueueGuardedCall::Unknown(result.err().unwrap_or_else(ZcodeError::unknown))
            }
        }
    }

    /// 测试观测：单会话的暂存/重同步计数（证据只落数值）。
    #[cfg(test)]
    pub(crate) fn session_stats(&self, session_id: &str) -> Option<SessionStats> {
        lock(&self.shared.state)
            .sessions
            .get(session_id)
            .map(|entry| entry.stats)
    }

    /// 测试观测：不触发重同步的只读视图快照。
    #[cfg(test)]
    pub(crate) fn peek_view(&self, session_id: &str) -> Option<SessionView> {
        lock(&self.shared.state)
            .sessions
            .get(session_id)
            .map(|entry| entry.projection.view())
    }

    /// 测试观测：在途 RPC waiter 数（超时清账/迟到应答用例）。
    #[cfg(test)]
    pub(crate) fn pending_count(&self) -> usize {
        lock(&self.shared.state)
            .bridges
            .values()
            .map(|bridge| bridge.pending.len())
            .sum()
    }

    /// 测试观测：已收集的 controller 任务行数（1024 上限断言）。
    #[cfg(test)]
    pub(crate) fn task_rows(&self) -> usize {
        lock(&self.shared.state)
            .workspaces
            .as_ref()
            .map(|cache| cache.rows.len())
            .unwrap_or(0)
    }

    /// 测试观测：因行数上限被拒的 controller 行数。
    #[cfg(test)]
    pub(crate) fn task_rows_rejected(&self) -> u64 {
        lock(&self.shared.state)
            .workspaces
            .as_ref()
            .map(|cache| cache.rows_rejected)
            .unwrap_or(0)
    }
}

/// 官方 snooze 命令的**信封 type**（`command.ts:250-253`）——RPC method 仍是
/// [`AGENT_SEND_COMMAND_METHOD`](super::command::AGENT_SEND_COMMAND_METHOD)，
/// 命令种类只由信封 `type` 区分（与 sendText 同构）。
pub const SNOOZE_INTERACTION_TYPE: &str = "snoozeInteractionAutoResolution";

fn epoch_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

/// snooze 的 ACK 分类（官方 `CommandAck.status`）。
///
/// `accepted`/`duplicate`/`noop` 都是「已暂停」的成功口径：官方语义是「首次有效
/// 操作永久暂停本次自动结束；重复/迟到幂等 noop」（探针 `interactionBridge.ts:655-656`）
/// ——卡若因先前操作已 snoozed，前置条件其实已满足，不得把 noop 折成硬失败（否则
/// 每次作答都会二次 snooze → noop → 零 resolve，卡片永久不可答）。`rejected` 是
/// 宿主显式拒绝（硬失败，零 resolve）；无法解释的应答按保守 `unknown`。
fn classify_snooze_ack(ack: &Value) -> ZResult<()> {
    match ack.get("status").and_then(Value::as_str) {
        Some("accepted") | Some("duplicate") | Some("noop") => Ok(()),
        Some("rejected") => Err(ZcodeError::of(codes::INVALID_ACTION)),
        _ => Err(ZcodeError::unknown()),
    }
}

impl BridgeManager {
    /// 在状态锁内读**精确目标**的宿主 pending 观察：该会话册的观察代数 + 该 id
    /// 是否仍在册。目标换代/未绑定 → `None`（绝不拿兄弟会话的证据顶替）。
    fn host_pending_observation(
        &self,
        target: &BoundTarget,
        interaction_id: &str,
    ) -> Option<(u64, bool)> {
        let inner = lock(&self.shared.state);
        if inner.generation != target.bridge_generation() {
            return None;
        }
        let entry = inner.sessions.get(&target.session_id)?;
        if !entry.committed || !entry.target.same_binding(target) {
            return None;
        }
        let book = entry.projection.pending_book();
        Some((
            book.host_pending_revision(),
            book.host_has_pending(interaction_id),
        ))
    }

    /// T5 确认观察：精确会话的 revision / 当前选择 provider / 日志头指纹。
    ///
    /// 状态锁内**纯读**（零网络、零重订阅、零出站帧）：动作提交路径的 baseline 与
    /// 事件泵的确认观察共用同一来源。会话不存在 → `None`（绝不拿兄弟会话顶替）。
    pub(crate) fn confirmation_observation(
        &self,
        session_id: &str,
    ) -> Option<ConfirmationObservation> {
        let inner = lock(&self.shared.state);
        let entry = inner
            .sessions
            .get(session_id)
            .filter(|entry| entry.committed)?;
        let view = entry.projection.view();
        Some(ConfirmationObservation {
            revision: view.revision,
            provider: view.selection.as_ref().map(|s| s.provider.clone()),
            log_fingerprint: entry.log_fingerprint.clone(),
            // 初始 control 的守卫 id 集合（interrupt 登记面）：宿主未宣告 control
            // = None（无守卫可等待）；宣告了则只留 foregroundExecutionId 的 id 形状。
            active_works: view.control.as_ref().map(|control| {
                control
                    .active_works
                    .iter()
                    .filter_map(|work| work.foreground_execution_id.clone())
                    .collect()
            }),
        })
    }

    /// T5 确认观察：精确会话的日志头指纹（事件泵观察面；缺席 = 无证据）。
    pub(crate) fn log_fingerprint(&self, session_id: &str) -> Option<String> {
        lock(&self.shared.state)
            .sessions
            .get(session_id)
            .filter(|entry| entry.committed)?
            .log_fingerprint
            .clone()
    }

    /// 外部评审 C2：精确会话的**宿主** pending id 集合（pending 首次确认判据的
    /// 唯一撤卡证据源；与 [`Self::wait_host_cleared`] 同一权威源）。会话不在册 →
    /// `None`（无证据，绝不把别的会话集合顶替）。
    pub(crate) fn host_pending_ids(&self, session_id: &str) -> Option<Vec<String>> {
        let inner = lock(&self.shared.state);
        let entry = inner
            .sessions
            .get(session_id)
            .filter(|entry| entry.committed)?;
        Some(entry.projection.pending_book().host_pending_ids())
    }

    /// 三轮 C：精确会话的绑定工作区（`BoundTarget.workspace_path`，宿主 listing
    /// 下发的精确值）。会话未绑定 → `None`。附件上传的项目一致性校验以此为准——
    /// 手机/扫描快照的 project_path 必须与它一致，否则附件会落到 ZCode 工作区之外。
    pub(crate) fn bound_workspace_path(&self, session_id: &str) -> Option<String> {
        let inner = lock(&self.shared.state);
        Some(
            inner
                .sessions
                .get(session_id)
                .filter(|entry| entry.committed)?
                .target
                .workspace_path
                .clone(),
        )
    }
}

/// 按**宿主 pending 卡**的题型推导本次应答所需的全部能力名。
///
/// 稳定顺序固定为 `single_select` → `multi_select` → `free_text`（去重）：
/// 单选/多选按每题的 `multi_select` 归类（客户端选了几个值与此无关），
/// `free_text_allowed` 再叠加自由文本。只有宿主明确建模的问答/审批卡能给出能力名；
/// 其他子类（workspace hook 复核等）一律 `needs_evidence`，绝不按客户端自报猜测。
fn required_capabilities_for_card(card: &PendingView) -> ZResult<Vec<&'static str>> {
    match card.kind {
        PendingKind::Permission => Ok(vec!["approval_reply"]),
        PendingKind::UserInput => {
            // 官方 schema 要求问答至少一题；缺题形状无法推导所需能力 → 保守拒绝。
            if card.questions.is_empty() {
                return Err(ZcodeError::of(codes::NEEDS_EVIDENCE));
            }
            let mut single = false;
            let mut multi = false;
            let mut free_text = false;
            for question in &card.questions {
                if question.multi_select {
                    multi = true;
                } else {
                    single = true;
                }
                if question.free_text_allowed {
                    free_text = true;
                }
            }
            let mut required = Vec::with_capacity(3);
            if single {
                required.push("single_select");
            }
            if multi {
                required.push("multi_select");
            }
            if free_text {
                required.push("free_text");
            }
            Ok(required)
        }
        PendingKind::WorkspaceHookReview => Err(ZcodeError::of(codes::NEEDS_EVIDENCE)),
    }
}

impl PendingPort for BridgeManager {
    /// 精确目标授权：同会话 + 同代际 + 同 workspace 绑定 + 卡仍在册 + 未消费/在途。
    ///
    /// 只置本地 in-flight（重复提交闸），**不**触碰宿主集合；投影不新鲜期间零授权
    /// （`not_ready`，卡片可能已被宿主撤掉/改动）。
    fn authorize_pending<'a>(
        &'a self,
        target: &'a BoundTarget,
        interaction_id: &'a str,
    ) -> futures::future::BoxFuture<'a, ZResult<PendingView>> {
        Box::pin(async move {
            let mut inner = lock(&self.shared.state);
            if inner.generation != target.bridge_generation() {
                return Err(stale());
            }
            let Some(entry) = inner.sessions.get_mut(&target.session_id) else {
                return Err(ZcodeError::of(codes::NO_SESSION));
            };
            // 精确目标：workspace 归属/代际都必须与绑定产物逐字段相等
            // （手机自报的路径不得成为锚）。
            if !entry.target.same_binding(target) {
                return Err(stale());
            }
            if !entry.projection.is_ready() {
                return Err(ZcodeError::of(codes::NOT_READY));
            }
            entry
                .projection
                .pending_book_mut()
                .authorize(target, interaction_id)
        })
    }

    /// 只读推导**精确目标**上宿主卡要求的全部能力（不置在途、不消费、不发帧）。
    ///
    /// 目标校验与 [`Self::authorize_pending`] 同序同码：错代际/错绑定 → `stale`、
    /// 未绑定 → `no_session`、投影不新鲜 → `not_ready`、卡不在册 → `stale_pending`。
    /// 差别只在**不**改写任何状态：本方法可在能力闸判定阶段反复调用。
    fn required_capabilities<'a>(
        &'a self,
        target: &'a BoundTarget,
        interaction_id: &'a str,
    ) -> futures::future::BoxFuture<'a, ZResult<Vec<&'static str>>> {
        Box::pin(async move {
            let inner = lock(&self.shared.state);
            if inner.generation != target.bridge_generation() {
                return Err(stale());
            }
            let Some(entry) = inner.sessions.get(&target.session_id) else {
                return Err(ZcodeError::of(codes::NO_SESSION));
            };
            if !entry.target.same_binding(target) {
                return Err(stale());
            }
            if !entry.projection.is_ready() {
                return Err(ZcodeError::of(codes::NOT_READY));
            }
            let card = entry
                .projection
                .pending_book()
                .pending(interaction_id)
                .ok_or_else(|| ZcodeError::of(codes::STALE_PENDING))?;
            required_capabilities_for_card(card)
        })
    }

    /// 暂停自动结束计时：经既有写命令路径**恰一帧**官方
    /// `snoozeInteractionAutoResolution{interactionId}`；`timeout` 原样交给桥的
    /// RPC 待答条目（超窗由桥清账并返回 `not_ready` → 本层按保守 `unknown`）。
    fn snooze<'a>(
        &'a self,
        target: &'a BoundTarget,
        interaction_id: &'a str,
        client_id: &'a str,
        timeout: Duration,
    ) -> futures::future::BoxFuture<'a, ZResult<()>> {
        Box::pin(async move {
            if interaction_id.trim().is_empty() || interaction_id.trim() != interaction_id {
                return Err(ZcodeError::of(codes::INVALID_ACTION));
            }
            if client_id.trim().is_empty() {
                return Err(ZcodeError::of(codes::INVALID_ACTION));
            }
            let envelope = serde_json::json!({
                "commandId": super::command::new_command_id(),
                // clientId 与 resolve/send 同源：只来自可信调用方上下文（配对门/本机 DB）。
                "clientId": client_id,
                "sessionId": target.session_id,
                "type": SNOOZE_INTERACTION_TYPE,
                "payload": { "interactionId": interaction_id },
                "issuedAt": epoch_ms(),
            });
            let ack = CommandPort::call(
                self,
                target,
                AGENT_CHANNEL,
                super::command::AGENT_SEND_COMMAND_METHOD,
                vec![envelope],
                timeout,
            )
            .await
            .map_err(|error| {
                // 超窗与「就绪闸拒写」在桥层同为 not_ready：不可区分 → 保守 unknown。
                if error.is(codes::NOT_READY) {
                    ZcodeError::unknown()
                } else {
                    error
                }
            })?;
            classify_snooze_ack(&ack)
        })
    }

    fn host_pending_revision(&self, target: &BoundTarget) -> u64 {
        self.host_pending_observation(target, "")
            .map(|(revision, _)| revision)
            .unwrap_or(0)
    }

    fn host_has_pending(&self, target: &BoundTarget, interaction_id: &str) -> bool {
        self.host_pending_observation(target, interaction_id)
            .map(|(_, present)| present)
            .unwrap_or(false)
    }

    /// 有界轮询**精确目标**的宿主终态：代数前进**且**该 id 不在宿主集合 → `true`；
    /// 超时或等待期间目标换代/绑定消失 → `false`。
    ///
    /// 每次判定在状态锁内完成、锁外 `sleep`（≤ [`PENDING_CLEARED_POLL`]），绝不忙等、
    /// 绝不持锁 await；本地消费/授权不推进代数，只有目标自己的整体替换才算数。
    fn wait_host_cleared<'a>(
        &'a self,
        target: &'a BoundTarget,
        interaction_id: &'a str,
        baseline_revision: u64,
        timeout: Duration,
    ) -> futures::future::BoxFuture<'a, bool> {
        Box::pin(async move {
            let deadline = Instant::now()
                .checked_add(timeout)
                .unwrap_or_else(Instant::now);
            loop {
                match self.host_pending_observation(target, interaction_id) {
                    Some((revision, present)) => {
                        if revision > baseline_revision && !present {
                            return true;
                        }
                    }
                    // 目标换代/绑定消失：旧基线不再可比，绝不拿别的会话证据确认。
                    None => return false,
                }
                let now = Instant::now();
                if now >= deadline {
                    return false;
                }
                let remaining = deadline.saturating_duration_since(now);
                tokio::time::sleep(super::types::PENDING_CLEARED_POLL.min(remaining)).await;
            }
        })
    }

    /// 本地消费：只改**精确绑定会话**的册（错会话/错代际/卡不在册 → 零副作用）。
    fn mark_resolved_local(&self, target: &BoundTarget, interaction_id: &str) {
        self.with_exact_book(target, |book| book.mark_resolved_local(interaction_id));
    }

    /// 确证零写后释放本地在途（写后未知不调用）。
    fn clear_local_inflight(&self, target: &BoundTarget, interaction_id: &str) {
        self.with_exact_book(target, |book| book.clear_local_inflight(interaction_id));
    }
}

impl StopPort for BridgeManager {
    /// 精确目标（会话 + 代际 + workspace 绑定）的只读视图；缺口时按只读方式重取快照。
    ///
    /// 任一不匹配都拒绝，绝不退化为「按 sessionId 找一张能读的投影」——兄弟会话的
    /// control 不得成为 stop 守卫来源。`timeout` 是整次读的硬预算：内部重订阅的
    /// 每个 RPC 只拿剩余时间，到期以 `not_ready` 收口（不取消、不留下未激活订阅）。
    fn session<'a>(
        &'a self,
        target: &'a BoundTarget,
        timeout: Duration,
    ) -> futures::future::BoxFuture<'a, ZResult<SessionView>> {
        Box::pin(async move {
            {
                let inner = lock(&self.shared.state);
                if inner.generation != target.bridge_generation() {
                    return Err(stale());
                }
                let Some(entry) = inner.sessions.get(&target.session_id) else {
                    return Err(ZcodeError::of(codes::NO_SESSION));
                };
                if !entry.target.same_binding(target) {
                    return Err(stale());
                }
            }
            // 复用既有只读读面：必要时重订阅取新快照（预算内）；视图仍由精确会话
            // 投影产出。
            BridgeManager::session_within(self, target, Some(timeout)).await
        })
    }

    /// 有界轮询精确目标的停止终态：revision 前进**且**目标 execution 缺席才 `true`；
    /// 其余情形（含 control 未知、投影不新鲜、目标换代/绑定消失）一律轮询到期限后
    /// `false`——绝不拿兄弟会话/旧代际的证据确认，也不把第一个「无证据」当结论
    /// （重同步/缺口期间恢复的已确认 control 仍可在窗前完成判定）。锁内判定、锁外
    /// sleep，绝不持锁 await。
    fn wait_stop_cleared<'a>(
        &'a self,
        target: &'a BoundTarget,
        execution_id: &'a str,
        baseline_revision: u64,
        timeout: Duration,
    ) -> futures::future::BoxFuture<'a, bool> {
        Box::pin(async move {
            let deadline = Instant::now()
                .checked_add(timeout)
                .unwrap_or_else(Instant::now);
            loop {
                if let Some((revision, present)) = self.stop_observation(target, execution_id) {
                    if revision > baseline_revision && !present {
                        return true;
                    }
                }
                let now = Instant::now();
                if now >= deadline {
                    return false;
                }
                let remaining = deadline.saturating_duration_since(now);
                tokio::time::sleep(super::types::STOP_CLEARED_POLL.min(remaining)).await;
            }
        })
    }
}

/// 官方模型目录 channel（`channels.ts:133`；探针 `selectionBridge.ts`）。
pub const MODEL_SELECTION_CHANNEL: &str = "model-selection";
/// 官方模型目录方法（无参 `getView()`）。
pub const MODEL_SELECTION_GET_VIEW_METHOD: &str = "getView";

impl SelectionPort for BridgeManager {
    /// 精确目标的只读视图 + `model-selection.getView()` 目录（只保留当前会话 provider）。
    ///
    /// 顺序：绑定/代际复核（零副作用）→ 有界只读投影（必要时重订阅取新快照）→
    /// `getView`（显式 `timing.rpc` 预算）→ [`parse_selection_view`] 组装。任一失败按
    /// 冻结码返回；**绝不**返回其他账号的 provider 目录，也绝不写任何命令帧。
    fn load<'a>(
        &'a self,
        target: &'a BoundTarget,
    ) -> futures::future::BoxFuture<'a, ZResult<(SessionView, SelectionView)>> {
        Box::pin(async move {
            {
                let inner = lock(&self.shared.state);
                if inner.generation != target.bridge_generation() {
                    return Err(stale());
                }
                let Some(entry) = inner.sessions.get(&target.session_id) else {
                    return Err(ZcodeError::of(codes::NO_SESSION));
                };
                if !entry.target.same_binding(target) {
                    return Err(stale());
                }
            }
            let budget = self.shared.timing.rpc;
            let view = self.session_within(target, Some(budget)).await?;
            if view.session_id != target.session_id {
                return Err(ZcodeError::of(codes::NO_SESSION));
            }
            if view.generation != target.bridge_generation() {
                return Err(stale());
            }
            if !view.ready {
                return Err(ZcodeError::of(codes::NOT_READY));
            }
            // 当前选择三项只来自精确目标的快照 config（绝不取客户端自报/目录显示名）。
            // 快照把官方扁平 `config.thoughtLevels` 只挂在当前模型名下（projection
            // `parse_selection`）：这里合成 `config.thoughtLevels`，供解析层在 getView
            // 未宣告当前模型档位时回退；其他模型拿不到这份档位。
            let (provider, model, thought, thought_levels) = {
                let current = view
                    .selection
                    .as_ref()
                    .ok_or_else(|| ZcodeError::of(codes::NOT_READY))?;
                let levels = current
                    .models
                    .iter()
                    .find(|choice| choice.model_id == current.model)
                    .map(|choice| choice.thought_levels.clone())
                    .unwrap_or_default();
                (
                    current.provider.clone(),
                    current.model.clone(),
                    current.thought.clone(),
                    levels,
                )
            };
            let config = serde_json::json!({
                "provider": provider,
                "model": model,
                "thought": thought,
                "thoughtLevels": thought_levels,
            });
            // 官方 getView 无参（探针 `bridgeRequest(..., {channel:"model-selection",
            // method:"getView"})`）；应答可能带 data/result 包装，解析层同规则解包。
            let body = self
                .call_with_timeout(
                    target,
                    MODEL_SELECTION_CHANNEL,
                    MODEL_SELECTION_GET_VIEW_METHOD,
                    Vec::new(),
                    budget,
                )
                .await?;
            let mut raw = if body.is_object() {
                body
            } else {
                serde_json::json!({})
            };
            if let Some(object) = raw.as_object_mut() {
                object.insert("config".to_owned(), config);
            }
            let selection = parse_selection_view(&raw)?;
            // T3：目录解析成功即采集目录/档位形状（只认当前 provider；失败不观察）。
            // C1：写前新鲜目录同时刷新读路径缓存（同一权威源，视图/下拉与写闸同步）。
            {
                let mut inner = lock(&self.shared.state);
                inner.interface.observe_selection_catalog(&raw);
                if let Some(entry) = inner.sessions.get_mut(&target.session_id) {
                    if entry.target.same_binding(target) {
                        entry.catalog = Some(selection.clone());
                        entry.catalog_attempted_at = view.revision;
                    }
                }
            }
            Ok((view, selection))
        })
    }

    /// 有界轮询**新鲜**选择：只有投影 `ready`、revision 前进且 provider/model/thought
    /// 精确相等才 `true`；超时、目标换代/绑定不符、投影缺口（not ready）→ `false`
    /// （not ready 期间即便旧值恰等于目标也不是新鲜证据）。只读本地投影（不重复打
    /// 目录 RPC），每次读只拿剩余期限作预算；锁内判定、锁外 sleep。
    fn wait_selection<'a>(
        &'a self,
        target: &'a BoundTarget,
        provider: &'a str,
        model: &'a str,
        thought: &'a str,
        baseline_revision: u64,
        timeout: Duration,
    ) -> futures::future::BoxFuture<'a, bool> {
        Box::pin(async move {
            if !self.exact_session_bound(target) {
                return false;
            }
            let deadline = Instant::now()
                .checked_add(timeout)
                .unwrap_or_else(Instant::now);
            loop {
                // 绑定可能在等待期间被同代际改写：每轮都按精确目标复核。
                if !self.exact_session_bound(target) {
                    return false;
                }
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return false;
                }
                match self.session_within(target, Some(remaining)).await {
                    Ok(view) => {
                        let fresh = view.ready
                            && view.session_id == target.session_id
                            && view.generation == target.bridge_generation()
                            && view
                                .revision
                                .is_some_and(|revision| revision > baseline_revision);
                        if fresh {
                            if let Some(current) = view.selection.as_ref() {
                                if current.provider == provider
                                    && current.model == model
                                    && current.thought.as_deref() == Some(thought)
                                {
                                    return true;
                                }
                            }
                        }
                    }
                    // 目标已换代/绑定消失：旧基线不可比，立即收口（绝不拿兄弟会话确认）。
                    Err(error)
                        if error.is(codes::NO_SESSION) || error.is(codes::STALE_GENERATION) =>
                    {
                        return false;
                    }
                    // 瞬时不可读（缺口/重订阅窗口）：不是结论，继续轮询到期限。
                    Err(_) => {}
                }
                let now = Instant::now();
                if now >= deadline {
                    return false;
                }
                let remaining = deadline.saturating_duration_since(now);
                tokio::time::sleep(super::types::SELECTION_POLL.min(remaining)).await;
            }
        })
    }
}

impl BridgeManager {
    /// 精确绑定复核（锁内、零 IO）：代际一致且同 session 的绑定完全相等。
    ///
    /// `session_within` 只校验代际（同代际改写绑定在正常流程不可达），等待类端口
    /// 需要更严的「同 workspace/identity 绑定」口径，避免拿兄弟投影确认。
    fn exact_session_bound(&self, target: &BoundTarget) -> bool {
        let inner = lock(&self.shared.state);
        if inner.generation != target.bridge_generation() {
            return false;
        }
        inner
            .sessions
            .get(&target.session_id)
            .is_some_and(|entry| entry.committed && entry.target.same_binding(target))
    }

    /// 状态锁内读**精确目标**的（投影 revision，目标 execution 是否仍在 control 观测里）。
    ///
    /// 目标换代/绑定不符/投影不新鲜/control 未知/revision 未知 → `None`（无证据，
    /// 绝不把兄弟会话或旧代际的 control 当成本目标的停止终态）。
    fn stop_observation(&self, target: &BoundTarget, execution_id: &str) -> Option<(u64, bool)> {
        let inner = lock(&self.shared.state);
        if inner.generation != target.bridge_generation() {
            return None;
        }
        let entry = inner.sessions.get(&target.session_id)?;
        if !entry.committed || !entry.target.same_binding(target) {
            return None;
        }
        let view = entry.projection.view();
        if !view.ready {
            return None;
        }
        let revision = view.revision?;
        let control = view.control.as_ref()?;
        let present = control
            .active_works
            .iter()
            .any(|work| work.foreground_execution_id.as_deref() == Some(execution_id));
        Some((revision, present))
    }
}

impl BridgeManager {
    /// 在状态锁内对**精确目标**（同会话 + 同代际 + 同 workspace 绑定）的 pending
    /// 册做一次本地状态变更；任一不匹配 → 不做任何事。
    fn with_exact_book(
        &self,
        target: &BoundTarget,
        f: impl FnOnce(&mut super::pending::PendingBook),
    ) {
        let mut inner = lock(&self.shared.state);
        if inner.generation != target.bridge_generation() {
            return;
        }
        let Some(entry) = inner.sessions.get_mut(&target.session_id) else {
            return;
        };
        if !entry.target.same_binding(target) {
            return;
        }
        f(entry.projection.pending_book_mut());
    }
}

impl Shared {
    /// **C-2 测试缝**：取走一次性写资格钩子（生产恒 `None`）。
    #[cfg(test)]
    fn take_write_qualification_hook(&self) -> Option<WriteQualificationHook> {
        self.write_qualification_hook
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }

    /// **I10 测试缝**：在枚举流程的两次取锁之间运行一次 reset 注入。
    #[cfg(test)]
    fn run_enum_generation_reset_hook(&self) {
        let hook = self
            .enum_generation_reset_hook
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(hook) = hook {
            hook(self);
        }
    }

    /// **I10**：重新取 cache 并判定分片是否仍在组装。
    ///
    /// 调用方在**释放锁之后**才走到这里（`load_tasks` 的候选快照与逐桥状态检查之间）。
    /// 期间 `generation reset` 可能把 `workspaces` 清成 `None`——这是可处理失效，
    /// 必须返回 `STALE_GENERATION`/`NOT_READY`，绝不能用 `expect` panic。
    fn fragments_pending_for_generation(&self, generation: u64) -> ZResult<bool> {
        let inner = lock(&self.state);
        if inner.generation != generation {
            return Err(stale());
        }
        let Some(cache) = inner.workspaces.as_ref() else {
            return Err(ZcodeError::of(codes::NOT_READY));
        };
        Ok(!inner.index_fragments_complete(cache))
    }

    /// 只读 app payload 请求（bootstrap/workspace-list/workspace-bridge-open）。
    async fn app_request(
        &self,
        request_type: &str,
        extra: Option<Map<String, Value>>,
        generation: u64,
        relay_generation: Option<u64>,
    ) -> ZResult<Value> {
        let (request_id, receiver) = {
            let mut inner = lock(&self.state);
            inner.next_app_request = inner.next_app_request.wrapping_add(1);
            let request_id = format!("tuvis-{request_type}-{:08x}", inner.next_app_request);
            let (sender, receiver) = oneshot::channel();
            inner.app_waiters.insert(request_id.clone(), sender);
            (request_id, receiver)
        };
        let mut payload = extra.unwrap_or_default();
        payload.insert("zcode_type".to_owned(), Value::from(request_type));
        payload.insert("requestId".to_owned(), Value::from(request_id.clone()));
        let (reply_sender, reply_receiver) = oneshot::channel();
        if self
            .commands
            .send(Command::SendFrame {
                payload: Value::Object(payload),
                expected_generation: relay_generation,
                reply: Some(reply_sender),
            })
            .await
            .is_err()
        {
            lock(&self.state).app_waiters.remove(&request_id);
            return Err(ZcodeError::offline());
        }
        let wait = async move {
            match reply_receiver.await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => return Err(error),
                Err(_) => return Err(ZcodeError::offline()),
            }
            receiver.await.map_err(|_| ZcodeError::offline())
        };
        let result = match tokio::time::timeout(self.timing.app_request, wait).await {
            Ok(Ok(payload)) => {
                if lock(&self.state).generation != generation {
                    Err(stale())
                } else {
                    Ok(payload)
                }
            }
            Ok(Err(error)) => Err(error),
            Err(_) => Err(ZcodeError::of(codes::NOT_READY)),
        };
        if result.is_err() {
            lock(&self.state).app_waiters.remove(&request_id);
        }
        result
    }

    /// 双 listing（bootstrap + workspace-list）去重后的 workspace 条目。
    ///
    /// **C01**：请求出发时捕获列表代次；通知（workspace-list-updated）在途中到达
    /// → 本次结果已过期，拒绝提交（调用方重新发现），绝不把通知前的旧列表装回。
    async fn load_workspaces(&self, generation: u64) -> ZResult<Vec<WorkspaceEntry>> {
        let requested_epoch = {
            let inner = lock(&self.state);
            if let Some(cache) = &inner.workspaces {
                if cache.generation == generation && !cache.entries.is_empty() {
                    return Ok(cache.entries.clone());
                }
            }
            inner.listing_epoch
        };
        let bootstrap = self
            .app_request(BOOTSTRAP_REQUEST, None, generation, None)
            .await?;
        let listing = self
            .app_request(WORKSPACE_LIST_REQUEST, None, generation, None)
            .await?;
        let mut entries: Vec<WorkspaceEntry> = Vec::new();
        let mut active_key: Option<String> = None;
        for payload in [&bootstrap, &listing] {
            let Some(result) = payload.get("result") else {
                continue;
            };
            if active_key.is_none() {
                active_key = result
                    .get("mobileViewState")
                    .and_then(|view| view.get("activeWorkspaceKey"))
                    .and_then(Value::as_str)
                    .or_else(|| result.get("activeWorkspaceKey").and_then(Value::as_str))
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned);
            }
            let Some(items) = result.get("workspaces").and_then(Value::as_array) else {
                continue;
            };
            for item in items {
                let Some(entry) = parse_workspace_entry(item) else {
                    continue;
                };
                // 同一 (path, identity) 只保留一份（实连 bootstrap/workspace-list 同源）。
                let duplicate = entries.iter().any(|known| {
                    known.workspace_path == entry.workspace_path
                        && known.workspace_identity == entry.workspace_identity
                });
                if !duplicate {
                    entries.push(entry);
                }
            }
        }
        if entries.is_empty() {
            return Err(ZcodeError::of(codes::NO_SESSION));
        }
        {
            let mut inner = lock(&self.state);
            if inner.generation != generation {
                return Err(stale());
            }
            // 通知在请求途中到达：旧列表不得回填。
            if inner.listing_epoch != requested_epoch {
                return Err(stale());
            }
            let listing_epoch = inner.listing_epoch;
            match inner.workspaces.as_mut() {
                // 已有缓存时刷新条目但保留枚举桥/订阅状态：重新发现不得丢掉已建立的
                // controller 订阅事实（否则 load_tasks 会误以为从未订阅）。
                Some(cache) if cache.generation == generation => {
                    cache.quarantined_rows.retain(|_, quarantined| {
                        entries
                            .iter()
                            .any(|entry| entry.workspace_path == quarantined.row.workspace_path)
                    });
                    cache.entries = entries.clone();
                    cache.active_key = active_key;
                    cache.listing_epoch = listing_epoch;
                }
                _ => {
                    inner.workspaces = Some(WorkspaceCache {
                        generation,
                        listing_epoch,
                        entries: entries.clone(),
                        active_key,
                        enum_bridges: BTreeMap::new(),
                        rows: BTreeMap::new(),
                        rows_rejected: 0,
                        quarantined_rows: BTreeMap::new(),
                        next_view_serial: 0,
                    });
                }
            }
        }
        Ok(entries)
    }

    /// 主动任务索引（WindowController 订阅）枚举：按候选 workspace 各开一条枚举桥
    /// 并合并行（同键去重）。「单枚举桥返回全局任务索引」是未验证假设（spec I2），
    /// 因此不能只枚举 active workspace；fake 也按桥的 workspace 作用域下发。
    /// 一次枚举多会话绑定共享；缺口后由 [`Self::mark_bridge_unready`] 失效并在此重订阅。
    ///
    /// 收帧窗错过（订阅 ACK 到了但快照没来）不闩死：窗口结束时撤销 `subscribed`
    /// 并记一次 miss，下一次 `load_tasks` 在指数退避后重新 `subscribeControllerV4`；
    /// miss 超过 [`MAX_CONTROLLER_MISSES`] 即停用该桥索引（有界重试）。
    async fn load_tasks(&self, generation: u64) -> ZResult<Vec<TaskRow>> {
        let (candidates, listing_epoch) = {
            let inner = lock(&self.state);
            let Some(cache) = &inner.workspaces else {
                return Err(ZcodeError::of(codes::NOT_READY));
            };
            if cache.generation != generation {
                return Err(stale());
            }
            // N1：耗尽只在「曾报告过的 workspace」上保守拒绝；全部候选都耗尽
            // 时才整体不可用。单 workspace 故障不拖死健康候选。
            if cache.candidate_workspaces().iter().all(|(key, _, _)| {
                cache
                    .enum_bridges
                    .get(key)
                    .is_some_and(|bridge| bridge.retired_controller_exhausted)
            }) {
                return Err(ZcodeError::of(codes::NOT_READY));
            }
            if cache.rows_ready() {
                // 物理分片仍在组装（含静默丢失末片、等待 TTL）时索引不算可用：
                // 不能把「可能缺行」的视图当成完整索引放行。已就绪的桥也要
                // 借这次读触发重订阅，否则 TTL 到期后没有任何路径会再订阅。
                let fragments_pending = !inner.index_fragments_complete(cache);
                if !fragments_pending {
                    return Ok(cache.all_rows());
                }
            }
            (cache.candidate_workspaces(), inner.listing_epoch)
        };

        for (workspace_key, workspace_path, _identity) in &candidates {
            // 耗尽桥不再订阅，但不能阻止后续健康桥恢复。
            if lock(&self.state)
                .workspaces
                .as_ref()
                .and_then(|cache| cache.enum_bridges.get(workspace_key))
                .is_some_and(|bridge| bridge.retired_controller_exhausted)
            {
                continue;
            }
            let existing = {
                let inner = lock(&self.state);
                let Some(cache) = &inner.workspaces else {
                    return Err(ZcodeError::of(codes::NOT_READY));
                };
                // 通知到达后旧候选集不得再开桥/提交订阅。
                if inner.listing_epoch != listing_epoch {
                    return Err(stale());
                }
                cache
                    .enum_bridges
                    .get(workspace_key)
                    .filter(|bridge| inner.bridges.contains_key(&bridge.bridge_id))
                    .map(|bridge| {
                        (
                            bridge.bridge_id.clone(),
                            bridge.subscribed,
                            bridge.controller_subscribing,
                            bridge.snapshot_misses,
                            bridge.next_subscribe_at,
                        )
                    })
            };
            let bridge_id = match existing {
                Some((bridge_id, subscribed, subscribing, misses, next_subscribe_at)) => {
                    // 分片未完成：即使表面就绪也必须重新订阅，取同覆盖范围的新快照。
                    //
                    // I10：这里与上面的候选快照之间**释放过锁**——`generation reset`
                    // 可能把 `workspaces` 清成 `None`。绝不能用 `expect` 假定它还
                    // 在：那是「可处理失效」而不是崩溃。
                    #[cfg(test)]
                    self.run_enum_generation_reset_hook();
                    let fragments_pending = self.fragments_pending_for_generation(generation)?;
                    if fragments_pending && subscribed && !subscribing {
                        // 落到下面的重订阅窗口（旧订阅在发请求前摘掉）。
                    } else if subscribed || subscribing {
                        // 已有订阅在等首个快照（当前收帧窗内）或订阅请求在途：
                        // 不重复订阅（同桥只允许一个在途 attempt）。
                        continue;
                    }
                    if misses >= MAX_CONTROLLER_MISSES {
                        // 有界重试耗尽：该 workspace 的索引停用（换代/缺口重置）。
                        continue;
                    }
                    if next_subscribe_at.is_some_and(|at| Instant::now() < at) {
                        // 退避窗内：本轮不重订阅（防 tight loop）。
                        continue;
                    }
                    bridge_id
                }
                None => {
                    let bridge_id = self
                        .open_bridge(generation, workspace_key, None, false)
                        .await?;
                    let mut inner = lock(&self.state);
                    if inner.listing_epoch != listing_epoch {
                        return Err(stale());
                    }
                    let Some(cache) = inner.workspaces.as_mut() else {
                        return Err(ZcodeError::of(codes::NOT_READY));
                    };
                    if cache.generation != generation {
                        return Err(stale());
                    }
                    cache.enum_bridges.insert(
                        workspace_key.clone(),
                        EnumBridge {
                            bridge_id: bridge_id.clone(),
                            workspace_path: workspace_path.clone(),
                            controller_subscription: None,
                            controller_epoch: None,
                            controller_cursor: None,
                            controller_subscribing: false,
                            controller_invalid: false,
                            controller_attempt: 0,
                            retired_controller_subscriptions: std::collections::BTreeSet::new(),
                            retired_controller_bytes: 0,
                            retired_controller_budget: self.limits.staged_bytes,
                            retired_controller_exhausted: false,
                            staged_controller: Vec::new(),
                            staged_controller_bytes: 0,
                            staged_controller_budget: self.limits.staged_bytes,
                            controller_staging_overflow: false,
                            subscribed: false,
                            snapshot_seen: false,
                            view_rows: Default::default(),
                            seen_workspace_paths: Default::default(),
                            seen_workspace_paths_overflow: false,
                            view_serial: 0,
                            snapshot_misses: 0,
                            next_subscribe_at: None,
                        },
                    );
                    bridge_id
                }
            };
            // 重订阅窗口：旧 subscriptionId 必须在发请求前摘掉。新 id 只有 ACK 才可知，
            // 而 ACK 与首个快照可能落在同一事件泵批次（on_data 顺序处理），
            // 保留旧 id 会把新快照误判为「旧订阅迟到帧」而零应用。
            // 旧订阅尽力退订（读面生命周期帧；失败不影响重订阅）。
            let (attempt, release) = {
                let mut inner = lock(&self.state);
                if inner.generation != generation {
                    return Err(stale());
                }
                let Some(bridge) = inner
                    .workspaces
                    .as_mut()
                    .filter(|cache| cache.generation == generation)
                    .and_then(|cache| cache.enum_bridges.get_mut(workspace_key))
                    .filter(|bridge| bridge.bridge_id == bridge_id)
                else {
                    return Err(stale());
                };
                if bridge.retired_controller_exhausted {
                    bridge.subscribed = false;
                    bridge.snapshot_seen = false;
                    return Err(ZcodeError::of(codes::NOT_READY));
                }
                let previous = bridge.controller_subscription.take();
                if let Some(id) = previous.as_deref() {
                    bridge.retire_controller_subscription(id);
                }
                if bridge.retired_controller_exhausted {
                    if let Some(release) = previous.as_deref().and_then(|id| {
                        inner.release_command(
                            &bridge_id,
                            WINDOW_CONTROLLER_CHANNEL,
                            CONTROLLER_UNSUBSCRIBE_METHOD,
                            id,
                        )
                    }) {
                        let _ = self.commands.try_send(release);
                    }
                    return Err(ZcodeError::of(codes::NOT_READY));
                }
                bridge.controller_attempt = bridge.controller_attempt.wrapping_add(1).max(1);
                let attempt = bridge.controller_attempt;
                bridge.controller_subscribing = true;
                bridge.controller_epoch = None;
                bridge.controller_cursor = None;
                bridge.controller_invalid = false;
                bridge.subscribed = false;
                bridge.staged_controller.clear();
                bridge.staged_controller_bytes = 0;
                bridge.controller_staging_overflow = false;
                bridge.snapshot_seen = false;
                let release = previous.as_deref().and_then(|subscription| {
                    inner.release_command(
                        &bridge_id,
                        WINDOW_CONTROLLER_CHANNEL,
                        CONTROLLER_UNSUBSCRIBE_METHOD,
                        subscription,
                    )
                });
                (attempt, release)
            };
            if let Some(command) = release {
                let _ = self.commands.try_send(command);
            }
            // 取消/超时守卫：调用方被 abort 时把在途位复位，下一次读可立即
            // 重订阅（否则该桥会永久停在 subscribing=true，索引再不可恢复）。
            let inflight = InflightControllerAttempt {
                state: self.state.clone(),
                generation,
                workspace_key: workspace_key.clone(),
                bridge_id: bridge_id.clone(),
                attempt,
                armed: true,
            };
            match self.subscribe_controller(&bridge_id).await {
                Ok((subscription, epoch)) => {
                    let mut inner = lock(&self.state);
                    let belongs_to_attempt = inner.generation == generation
                        && inner.workspaces.as_ref().is_some_and(|cache| {
                            cache.generation == generation
                                && cache.enum_bridges.get(workspace_key).is_some_and(|bridge| {
                                    bridge.bridge_id == bridge_id
                                        && bridge.controller_subscribing
                                        && !bridge.retired_controller_exhausted
                                        && bridge.controller_attempt == attempt
                                })
                        });
                    if !belongs_to_attempt {
                        let mut exhausted_workspace = None;
                        let mut active_to_release = None;
                        if let Some(bridge) = inner
                            .workspaces
                            .as_mut()
                            .filter(|cache| cache.generation == generation)
                            .and_then(|cache| cache.enum_bridges.get_mut(workspace_key))
                            .filter(|bridge| bridge.bridge_id == bridge_id)
                        {
                            bridge.retire_controller_subscription(&subscription);
                            if bridge.retired_controller_exhausted {
                                exhausted_workspace = Some(bridge.workspace_path.clone());
                                active_to_release = bridge.controller_subscription.take();
                            }
                        }
                        if let Some(path) = exhausted_workspace {
                            if let Some(cache) = inner.workspaces.as_mut() {
                                cache.rows.retain(|(workspace, _), _| workspace != &path);
                            }
                            inner.enum_notify.notify_waiters();
                        }
                        if let Some(active) = active_to_release.filter(|id| id != &subscription) {
                            if let Some(release) = inner.release_command(
                                &bridge_id,
                                WINDOW_CONTROLLER_CHANNEL,
                                CONTROLLER_UNSUBSCRIBE_METHOD,
                                &active,
                            ) {
                                let _ = self.commands.try_send(release);
                            }
                        }
                        let release = inner.release_command(
                            &bridge_id,
                            WINDOW_CONTROLLER_CHANNEL,
                            CONTROLLER_UNSUBSCRIBE_METHOD,
                            &subscription,
                        );
                        if let Some(release) = release {
                            let _ = self.commands.try_send(release);
                        }
                        return Err(stale());
                    }
                    let (staged, overflow) = if let Some(bridge) = inner
                        .workspaces
                        .as_mut()
                        .and_then(|cache| cache.enum_bridges.get_mut(workspace_key))
                    {
                        bridge.controller_subscribing = false;
                        bridge.staged_controller_bytes = 0;
                        let staged = std::mem::take(&mut bridge.staged_controller);
                        let overflow = bridge.controller_staging_overflow
                            || bridge
                                .retired_controller_subscriptions
                                .contains(&subscription);
                        if overflow {
                            bridge.controller_subscription = None;
                            bridge.retire_controller_subscription(&subscription);
                            bridge.snapshot_misses = bridge.snapshot_misses.saturating_add(1);
                            bridge.next_subscribe_at = Some(
                                Instant::now()
                                    + controller_backoff(
                                        self.timing.controller_backoff,
                                        bridge.snapshot_misses,
                                    ),
                            );
                        } else {
                            bridge.controller_subscription = Some(subscription.clone());
                            bridge.controller_epoch = Some(epoch.clone());
                            bridge.controller_cursor = None;
                        }
                        bridge.subscribed = !overflow;
                        (staged, overflow)
                    } else {
                        (Vec::new(), true)
                    };
                    if overflow {
                        if let Some(release) = inner.release_command(
                            &bridge_id,
                            WINDOW_CONTROLLER_CHANNEL,
                            CONTROLLER_UNSUBSCRIBE_METHOD,
                            &subscription,
                        ) {
                            let _ = self.commands.try_send(release);
                        }
                        return Err(ZcodeError::of(codes::NOT_READY));
                    }
                    for frame in staged {
                        inner.handle_controller_frame(&bridge_id, &frame);
                    }
                }
                Err(error) => {
                    // 订阅失败同样计入有界退避：网络错误不得变成每次 bind 都重试。
                    let mut inner = lock(&self.state);
                    if inner.generation != generation {
                        return Err(error);
                    }
                    if let Some(cache) = inner
                        .workspaces
                        .as_mut()
                        .filter(|cache| cache.generation == generation)
                    {
                        if let Some(bridge) =
                            cache.enum_bridges.get_mut(workspace_key).filter(|bridge| {
                                bridge.bridge_id == bridge_id
                                    && bridge.controller_attempt == attempt
                                    && bridge.controller_subscribing
                            })
                        {
                            // 已尝试退订的旧 ID 不再恢复为有效订阅。
                            bridge.controller_subscription = None;
                            bridge.controller_subscribing = false;
                            bridge.staged_controller.clear();
                            bridge.staged_controller_bytes = 0;
                            bridge.controller_staging_overflow = false;
                            bridge.subscribed = false;
                            bridge.snapshot_misses = bridge.snapshot_misses.saturating_add(1);
                            bridge.next_subscribe_at = Some(
                                Instant::now()
                                    + controller_backoff(
                                        self.timing.controller_backoff,
                                        bridge.snapshot_misses,
                                    ),
                            );
                        }
                    }
                    return Err(error);
                }
            }
            // 成功/失败都在上面各自收敛了状态：解除守卫（正常 drop，字段释放），
            // 不再用 `mem::forget` 泄漏 Arc/String（M1）。
            inflight.disarm();
        }

        // 有界收帧窗：等全部枚举桥的首个 controller 快照（或窗口到期）。
        let deadline = Instant::now() + self.timing.task_window;
        loop {
            let notify = {
                let inner = lock(&self.state);
                if inner.generation != generation {
                    return Err(stale());
                }
                let Some(cache) = inner.workspaces.as_ref() else {
                    return Err(ZcodeError::of(codes::NOT_READY));
                };
                if cache.rows_ready() {
                    break;
                }
                inner.enum_notify.clone()
            };
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            // 注册 waiter 后复查代际和条件，避免换代或快照落在检查间而丢唤醒。
            let notified = notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let inner = lock(&self.state);
                if inner.generation != generation {
                    return Err(stale());
                }
                let Some(cache) = inner.workspaces.as_ref() else {
                    return Err(ZcodeError::of(codes::NOT_READY));
                };
                if cache.rows_ready() {
                    break;
                }
            }
            let _ = tokio::time::timeout(deadline.saturating_duration_since(now), notified).await;
        }
        {
            let mut inner = lock(&self.state);
            if inner.generation != generation {
                return Err(stale());
            }
            let Some(cache) = inner.workspaces.as_mut() else {
                return Err(ZcodeError::of(codes::NOT_READY));
            };
            if cache.generation != generation {
                return Err(stale());
            }
            if !cache.rows_ready() {
                let now = Instant::now();
                for bridge in cache.enum_bridges.values_mut() {
                    if bridge.controller_subscribing && !bridge.snapshot_seen {
                        // 订阅请求在窗内未完成：撤销在途位，下一次读按退避重试。
                        bridge.controller_subscribing = false;
                        bridge.staged_controller.clear();
                        bridge.staged_controller_bytes = 0;
                        bridge.snapshot_misses = bridge.snapshot_misses.saturating_add(1);
                        bridge.next_subscribe_at = Some(
                            now + controller_backoff(
                                self.timing.controller_backoff,
                                bridge.snapshot_misses,
                            ),
                        );
                        continue;
                    }
                    if bridge.subscribed && !bridge.snapshot_seen {
                        // 窗口内没等到快照：撤销订阅位并进入退避，下一次读可重订阅。
                        bridge.subscribed = false;
                        bridge.snapshot_seen = false;
                        bridge.snapshot_misses = bridge.snapshot_misses.saturating_add(1);
                        bridge.next_subscribe_at = Some(
                            now + controller_backoff(
                                self.timing.controller_backoff,
                                bridge.snapshot_misses,
                            ),
                        );
                    }
                }
            }
        }
        let inner = lock(&self.state);
        let Some(cache) = inner.workspaces.as_ref() else {
            return Err(ZcodeError::of(codes::NOT_READY));
        };
        if inner.generation != generation || cache.generation != generation {
            return Err(stale());
        }
        // N1：个别候选耗尽不拖死健康候选；只有全部耗尽才整体拒绝。
        let all_exhausted = {
            let candidates = cache.candidate_workspaces();
            !candidates.is_empty()
                && candidates.iter().all(|(key, _, _)| {
                    cache
                        .enum_bridges
                        .get(key)
                        .is_some_and(|bridge| bridge.retired_controller_exhausted)
                })
        };
        if all_exhausted || !cache.rows_ready() {
            return Err(ZcodeError::of(codes::NOT_READY));
        }
        Ok(cache.all_rows())
    }

    /// EventListen(onDynamicControllerFrame) → subscribeControllerV4 → ACK。
    async fn subscribe_controller(&self, bridge_id: &str) -> ZResult<(String, String)> {
        let listener_id = self.register_listener(bridge_id, ListenerKind::Controller)?;
        self.send_listen(
            bridge_id,
            listener_id,
            WINDOW_CONTROLLER_CHANNEL,
            CONTROLLER_DYNAMIC_FRAME_EVENT,
            Value::Null,
            self.timing.rpc,
        )
        .await?;
        let params = Value::Object(
            [
                (
                    "topic".to_owned(),
                    Value::from(CONTROLLER_TASKS_INDEX_TOPIC),
                ),
                ("visibility".to_owned(), Value::from("foreground")),
            ]
            .into_iter()
            .collect(),
        );
        let message = self
            .rpc_call(
                bridge_id,
                WINDOW_CONTROLLER_CHANNEL,
                CONTROLLER_SUBSCRIBE_METHOD,
                vec![params],
                self.timing.rpc,
                None,
            )
            .await?;
        let ack = message
            .body
            .get("ack")
            .and_then(Value::as_object)
            .ok_or_else(|| ZcodeError::of(codes::NOT_READY))?;
        if ack.get("mode").and_then(Value::as_str) != Some("snapshot") {
            return Err(ZcodeError::of(codes::NOT_READY));
        }
        let subscription = ack
            .get("subscriptionId")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| ZcodeError::of(codes::NOT_READY))?;
        let epoch = ack
            .get("logEpoch")
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| ZcodeError::of(codes::NOT_READY))?;
        Ok((subscription.to_owned(), epoch.to_owned()))
    }

    /// 打开一个逻辑桥（ready 精确回显 → Initialize 门 → 会话桥补 hello/clientHello）。
    async fn open_bridge(
        &self,
        generation: u64,
        workspace_key: &str,
        task_id: Option<&str>,
        session: bool,
    ) -> ZResult<String> {
        let relay_generation = self.relay.connection_generation();
        let bridge_id = {
            let mut inner = lock(&self.state);
            if inner.generation != generation {
                return Err(stale());
            }
            if inner.bridges.len() >= self.limits.bridges {
                // 逻辑桥总数有界：超限直接拒绝，绝不无界增长。
                return Err(ZcodeError::of(codes::PAYLOAD_TOO_LARGE));
            }
            inner.next_bridge_id = inner
                .next_bridge_id
                .checked_add(1)
                .ok_or_else(|| ZcodeError::of(codes::NOT_READY))?;
            let bridge_id = format!("tuvis-bridge-{:08x}", inner.next_bridge_id);
            inner
                .bridges
                .insert(bridge_id.clone(), Bridge::new(&bridge_id, relay_generation));
            bridge_id
        };
        match self
            .open_bridge_inner(
                generation,
                relay_generation,
                &bridge_id,
                workspace_key,
                task_id,
                session,
            )
            .await
        {
            Ok(()) => Ok(bridge_id),
            Err(error) => {
                self.drop_bridge(&bridge_id);
                Err(error)
            }
        }
    }

    async fn open_bridge_inner(
        &self,
        generation: u64,
        relay_generation: Option<u64>,
        bridge_id: &str,
        workspace_key: &str,
        task_id: Option<&str>,
        session: bool,
    ) -> ZResult<()> {
        let mut extra = Map::new();
        extra.insert("bridgeSessionId".to_owned(), Value::from(bridge_id));
        extra.insert("workspaceKey".to_owned(), Value::from(workspace_key));
        if let Some(task_id) = task_id {
            extra.insert("taskId".to_owned(), Value::from(task_id));
        }
        let response = self
            .app_request(
                WORKSPACE_BRIDGE_OPEN,
                Some(extra),
                generation,
                relay_generation,
            )
            .await?;
        let object = response.as_object().ok_or_else(unsupported)?;
        match object.get("zcode_type").and_then(Value::as_str) {
            Some(WORKSPACE_BRIDGE_READY) => {}
            Some(WORKSPACE_BRIDGE_ERROR) => return Err(ZcodeError::of(codes::NOT_READY)),
            // 未知/残缺 ready：fail-closed，绝不带着可疑身份进入后续流程。
            _ => return Err(unsupported()),
        }
        let nested = object.get("bridge").and_then(Value::as_object);
        let echoed = nested
            .and_then(|bridge| bridge.get("bridgeSessionId"))
            .and_then(Value::as_str)
            .or_else(|| object.get("bridgeSessionId").and_then(Value::as_str));
        if echoed != Some(bridge_id) {
            return Err(unsupported());
        }
        // C01：ready 必须在 open 捕获的同一物理代际上被接受；换代后的 ready
        // 不能把本地桥记成可用（后续 RPC 也只能靠 STALE_GENERATION 兜底）。
        if self.relay.connection_generation() != relay_generation {
            return Err(stale());
        }
        // 请求未声明 bridgeGeneration/recoveryId → ready 回显同样必须缺席
        // （APP 接收侧对身份做严格相等，多写字段的桥不可信）。
        let nested_generation = nested.and_then(|bridge| bridge.get("bridgeGeneration"));
        if object.get("bridgeGeneration").is_some()
            || object.get("recoveryId").is_some()
            || nested_generation.is_some()
        {
            return Err(unsupported());
        }

        // Initialize 门：官方 ChannelClient 在 200 之前不发任何请求。
        let mut initialized = {
            let inner = lock(&self.state);
            inner
                .bridges
                .get(bridge_id)
                .map(|bridge| bridge.initialized.subscribe())
                .ok_or_else(stale)?
        };
        if !*initialized.borrow_and_update() {
            let _ =
                tokio::time::timeout(self.timing.initialize, initialized.wait_for(|value| *value))
                    .await;
        }
        let ready = lock(&self.state)
            .bridges
            .get(bridge_id)
            .map(|bridge| *bridge.initialized.borrow())
            .unwrap_or(false);
        if !ready {
            return Err(ZcodeError::of(codes::NOT_READY));
        }

        if session {
            let hello = self
                .rpc_call(
                    bridge_id,
                    AGENT_CHANNEL,
                    AGENT_HELLO_METHOD,
                    Vec::new(),
                    self.timing.rpc,
                    None,
                )
                .await?;
            let body = hello.body.as_object().ok_or_else(unsupported)?;
            if body.get("kind").and_then(Value::as_str) != Some("hello") {
                return Err(unsupported());
            }
            let protocol_version = body
                .get("protocolVersion")
                .and_then(Value::as_u64)
                .ok_or_else(unsupported)?;
            if protocol_version != V4_WIRE_PROTOCOL_VERSION {
                return Err(unsupported());
            }
            if body
                .get("connectionId")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .is_none()
            {
                return Err(unsupported());
            }
            // hello 已通过形状校验，但绑定尚未提交；先保存在本桥，避免失败握手
            // 把能力证据发布给其他会话。
            {
                let mut inner = lock(&self.state);
                let bridge = inner.bridges.get_mut(bridge_id).ok_or_else(stale)?;
                bridge.pending_hello = Some((
                    u32::try_from(protocol_version).map_err(|_| unsupported())?,
                    hello.body.clone(),
                ));
            }
            let client_hello = Value::Object(
                [
                    ("kind".to_owned(), Value::from("clientHello")),
                    (
                        "protocolVersion".to_owned(),
                        Value::from(V4_WIRE_PROTOCOL_VERSION),
                    ),
                    ("clientId".to_owned(), Value::from(PROTOCOL_CLIENT_ID)),
                    ("clientKind".to_owned(), Value::from(CLIENT_KIND)),
                    ("appVersion".to_owned(), Value::from(APP_VERSION)),
                ]
                .into_iter()
                .collect(),
            );
            self.rpc_call(
                bridge_id,
                AGENT_CHANNEL,
                AGENT_CLIENT_HELLO_METHOD,
                vec![client_hello],
                self.timing.rpc,
                None,
            )
            .await?;
        }
        Ok(())
    }

    /// 建立会话桥 + 会话 topic 订阅，并完成 ACK 后本地激活。
    async fn open_session(
        &self,
        target: &BoundTarget,
        expected_rows: Option<&[TaskRow]>,
    ) -> ZResult<BoundTarget> {
        let bridge_id = self
            .open_bridge(
                target.bridge_generation(),
                &target.workspace_key,
                Some(&target.session_id),
                true,
            )
            .await?;
        let mut bound_target = target.clone();
        bound_target.binding_lease = Some(super::command::new_command_id());
        let inserted = {
            let mut inner = lock(&self.state);
            if inner.generation == target.bridge_generation() {
                let mut entry = SessionEntry::new(
                    bound_target.clone(),
                    bridge_id.clone(),
                    self.limits.projection_bytes,
                    self.limits.staged_bytes,
                );
                entry.committed = false;
                inner.sessions.insert(target.session_id.clone(), entry);
                true
            } else {
                false
            }
        };
        if !inserted {
            self.drop_bridge(&bridge_id);
            return Err(stale());
        }
        let subscription = match self.subscribe_conversation(target, &bridge_id, None).await {
            Ok(subscription) => subscription,
            Err(error) => {
                self.drop_bridge(&bridge_id);
                return Err(error);
            }
        };
        let mut inner = lock(&self.state);
        // C01：首次绑定的归属只认桥身份——订阅期间发生物理缺口会前推
        // resync_epoch（使投影不新鲜），但首次绑定本身仍然成立；缺口由下一次读
        // 触发重订阅恢复，不能把首次 bind 变成 stale_generation 硬失败。
        let belongs_to_attempt = inner.generation == target.bridge_generation()
            && inner
                .sessions
                .get(&target.session_id)
                .is_some_and(|entry| entry.bridge_id == bridge_id);
        if !belongs_to_attempt {
            let release = inner.release_command(
                &bridge_id,
                AGENT_CHANNEL,
                AGENT_UNSUBSCRIBE_CONVERSATION_METHOD,
                &subscription,
            );
            if let Some(release) = release {
                let _ = self.commands.try_send(release);
            }
            return Err(stale());
        }
        let index_valid = expected_rows.is_none_or(|rows| {
            inner.workspaces.as_ref().is_some_and(|cache| {
                cache.generation == target.bridge_generation()
                    && cache.rows_ready()
                    && cache.all_rows() == rows
                    && inner.index_confirms_target(target)
            })
        });
        if !index_valid {
            if let Some(release) = inner.release_command(
                &bridge_id,
                AGENT_CHANNEL,
                AGENT_UNSUBSCRIBE_CONVERSATION_METHOD,
                &subscription,
            ) {
                let _ = self.commands.try_send(release);
            }
            drop(inner);
            self.drop_bridge(&bridge_id);
            return Err(ZcodeError::of(codes::NOT_READY));
        }
        // 同一状态锁内完成索引复核、握手证据合并、暂存放行和绑定发布。
        if let Some((protocol_version, hello)) = inner
            .bridges
            .get_mut(&bridge_id)
            .and_then(|bridge| bridge.pending_hello.take())
        {
            inner.hello_known = true;
            inner.protocol_version = Some(protocol_version);
            inner.interface.observe_hello(&hello);
            inner.schema_shape.observe_hello(&hello);
        }
        let state = &mut *inner;
        let applied = match state.sessions.get_mut(&target.session_id) {
            Some(entry) => {
                let mut observers = Observers {
                    interface: &mut state.interface,
                    schema: &mut state.schema_shape,
                };
                let applied = activate_and_flush(entry, &subscription, &mut observers);
                entry.committed = true;
                applied
            }
            None => false,
        };
        if applied {
            inner.schema_known = true;
        }
        Ok(bound_target)
    }

    /// EventListen(onDynamicConversationFrame, workspace) → subscribeConversationV4 → ACK。
    ///
    /// `deadline = Some(d)` 时两个 RPC 各自只拿剩余预算（到期 → `not_ready`）。
    async fn subscribe_conversation(
        &self,
        target: &BoundTarget,
        bridge_id: &str,
        deadline: Option<Instant>,
    ) -> ZResult<String> {
        let listener_id = self.register_listener(bridge_id, ListenerKind::Conversation)?;
        let mut workspace = Map::new();
        workspace.insert(
            "workspacePath".to_owned(),
            Value::from(target.workspace_path.clone()),
        );
        if let Some(identity) = &target.workspace_identity {
            workspace.insert(
                "workspaceIdentity".to_owned(),
                Value::from(identity.clone()),
            );
        }
        let listen_budget = self.step_budget(deadline)?;
        self.send_listen(
            bridge_id,
            listener_id,
            AGENT_CHANNEL,
            AGENT_CONVERSATION_FRAME_EVENT,
            Value::Object(workspace.clone()),
            listen_budget,
        )
        .await?;
        workspace.insert(
            "sessionId".to_owned(),
            Value::from(target.session_id.clone()),
        );
        let subscribe_budget = self.step_budget(deadline)?;
        let message = self
            .rpc_call(
                bridge_id,
                AGENT_CHANNEL,
                AGENT_SUBSCRIBE_CONVERSATION_METHOD,
                vec![Value::Object(workspace)],
                subscribe_budget,
                None,
            )
            .await?;
        message
            .body
            .get("ack")
            .and_then(|ack| ack.get("subscriptionId"))
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| ZcodeError::of(codes::NOT_READY))
    }

    /// 单步 RPC 预算：无 deadline 沿用 `timing.rpc`；有 deadline 时取剩余（到期即
    /// `not_ready`，绝不发一个必然超期的请求）。
    fn step_budget(&self, deadline: Option<Instant>) -> ZResult<Duration> {
        let Some(deadline) = deadline else {
            return Ok(self.timing.rpc);
        };
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(ZcodeError::of(codes::NOT_READY));
        }
        Ok(remaining.min(self.timing.rpc))
    }

    /// 缺口/协议不符后的只读重订阅（取新快照；不发送任何写命令）。
    ///
    /// 有界退避：连续失败按 `resync_backoff * 2^(n-1)` 冷却，超过 [`MAX_RESYNCS`]
    /// 停在 `ready=false`，绝不让「读一次 → 重订阅一次」自激（C1）。
    async fn resync(&self, target: &BoundTarget, gate: &AsyncMutex<()>) -> ZResult<()> {
        self.resync_until(target, gate, None).await
    }

    /// [`Self::resync`] 的有界版本：`deadline = Some(d)` 时等重订阅闸与每个内部
    /// RPC 都只拿剩余预算（到期 → `not_ready`，由 Err 分支把 `needs_resync` 置回
    /// true，下一次读可继续重试）。绝不把调用方拖过 deadline，也不依赖取消
    /// 在途重订阅来收口（只取消「等闸」这种无副作用的等待）。
    async fn resync_until(
        &self,
        target: &BoundTarget,
        gate: &AsyncMutex<()>,
        deadline: Option<Instant>,
    ) -> ZResult<()> {
        // 另一个重订阅在途时，等闸也必须受预算约束（否则单读会被别人的 2×10s
        // 拖长）。等闸 future 无副作用，超时丢弃安全。
        let _guard = match deadline {
            None => gate.lock().await,
            Some(deadline) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(ZcodeError::of(codes::NOT_READY));
                }
                match tokio::time::timeout(remaining, gate.lock()).await {
                    Ok(guard) => guard,
                    Err(_) => return Err(ZcodeError::of(codes::NOT_READY)),
                }
            }
        };
        let (bridge_id, needs_resync, old_subscription) = {
            let inner = lock(&self.state);
            if inner.generation != target.bridge_generation() {
                return Err(stale());
            }
            let Some(entry) = inner.sessions.get(&target.session_id) else {
                return Err(ZcodeError::of(codes::NO_SESSION));
            };
            if !entry.committed || !entry.target.same_binding(target) {
                return Err(stale());
            }
            (
                entry.bridge_id.clone(),
                entry.needs_resync,
                entry.projection.subscription_id().map(str::to_owned),
            )
        };
        if !needs_resync {
            return Ok(());
        }
        let resync_epoch = {
            let mut inner = lock(&self.state);
            if inner.generation != target.bridge_generation() {
                return Err(stale());
            }
            let Some(entry) = inner.sessions.get_mut(&target.session_id) else {
                return Err(ZcodeError::of(codes::NO_SESSION));
            };
            if entry.bridge_id != bridge_id
                || !entry.committed
                || !entry.target.same_binding(target)
            {
                return Err(stale());
            }
            if entry.resync_attempts >= MAX_RESYNCS {
                // 连续重同步耗尽：停在 ready=false，不再发订阅（防抖动放大）。
                return Err(ZcodeError::of(codes::NOT_READY));
            }
            let backoff = self
                .timing
                .resync_backoff
                .saturating_mul(1u32 << entry.resync_attempts.saturating_sub(1).min(16));
            if let Some(last) = entry.last_resync_at {
                let ready_at = last + backoff;
                if Instant::now() < ready_at {
                    return Err(ZcodeError::of(codes::NOT_READY));
                }
            }
            // 先解除旧订阅 barrier：新订阅的帧（新 subscriptionId）在 ACK 前暂存。
            entry.projection.deactivate();
            entry.fragments.clear();
            entry.staged.clear();
            entry.staged_bytes = 0;
            entry.needs_resync = false;
            entry.resync_attempts = entry.resync_attempts.saturating_add(1);
            entry.last_resync_at = Some(Instant::now());
            entry.stats.resyncs = entry.stats.resyncs.saturating_add(1);
            entry.resync_epoch
        };
        // 尽力退订旧订阅（读面生命周期帧；失败不影响重订阅）。
        if let Some(subscription) = old_subscription {
            let release = {
                let mut inner = lock(&self.state);
                if inner.generation != target.bridge_generation()
                    || !inner.sessions.get(&target.session_id).is_some_and(|entry| {
                        entry.committed
                            && entry.bridge_id == bridge_id
                            && entry.target.same_binding(target)
                    })
                {
                    return Err(stale());
                }
                inner.release_command(
                    &bridge_id,
                    AGENT_CHANNEL,
                    AGENT_UNSUBSCRIBE_CONVERSATION_METHOD,
                    &subscription,
                )
            };
            if let Some(release) = release {
                let _ = self.commands.try_send(release);
            }
        }
        match self
            .subscribe_conversation(target, &bridge_id, deadline)
            .await
        {
            Ok(subscription) => {
                let mut inner = lock(&self.state);
                let belongs_to_attempt = inner.generation == target.bridge_generation()
                    && inner.sessions.get(&target.session_id).is_some_and(|entry| {
                        entry.committed
                            && entry.bridge_id == bridge_id
                            && entry.target.same_binding(target)
                    });
                if !belongs_to_attempt {
                    let release = inner.release_command(
                        &bridge_id,
                        AGENT_CHANNEL,
                        AGENT_UNSUBSCRIBE_CONVERSATION_METHOD,
                        &subscription,
                    );
                    if let Some(release) = release {
                        let _ = self.commands.try_send(release);
                    }
                    return Err(stale());
                }
                if inner
                    .sessions
                    .get(&target.session_id)
                    .is_some_and(|entry| entry.resync_epoch != resync_epoch)
                {
                    if let Some(release) = inner.release_command(
                        &bridge_id,
                        AGENT_CHANNEL,
                        AGENT_UNSUBSCRIBE_CONVERSATION_METHOD,
                        &subscription,
                    ) {
                        let _ = self.commands.try_send(release);
                    }
                    return Err(ZcodeError::of(codes::NOT_READY));
                }
                let mut still_unready = false;
                // 先落到 &mut Inner 再拆字段借用（MutexGuard 的 DerefMut 不能拆字段）。
                let state = &mut *inner;
                let applied = match state.sessions.get_mut(&target.session_id) {
                    Some(entry) => {
                        let mut observers = Observers {
                            interface: &mut state.interface,
                            schema: &mut state.schema_shape,
                        };
                        let applied = activate_and_flush(entry, &subscription, &mut observers);
                        if entry.projection.is_ready() {
                            entry.resync_attempts = 0;
                            entry.last_resync_at = None;
                            entry.needs_resync = false;
                        } else {
                            // 新订阅也没能建立新鲜投影（例如快照仍是坏分片）：
                            // 本次读不得把「重订阅成功」当就绪。
                            still_unready = true;
                        }
                        applied
                    }
                    None => false,
                };
                if applied {
                    inner.schema_known = true;
                }
                if still_unready {
                    Err(ZcodeError::of(codes::NOT_READY))
                } else {
                    Ok(())
                }
            }
            Err(error) => {
                let mut inner = lock(&self.state);
                if inner.generation == target.bridge_generation() {
                    if let Some(entry) = inner.sessions.get_mut(&target.session_id) {
                        if entry.bridge_id == bridge_id && entry.target.same_binding(target) {
                            entry.needs_resync = true;
                        }
                    }
                }
                Err(error)
            }
        }
    }

    fn register_listener(&self, bridge_id: &str, kind: ListenerKind) -> ZResult<u32> {
        let mut inner = lock(&self.state);
        let bridge = inner.bridges.get_mut(bridge_id).ok_or_else(stale)?;
        bridge.next_request_id = bridge.next_request_id.wrapping_add(1).max(1);
        let id = bridge.next_request_id;
        bridge.listener = Some(Listener { id, kind });
        Ok(id)
    }

    fn register_rpc(
        &self,
        bridge_id: &str,
        method: &str,
    ) -> ZResult<(u32, oneshot::Receiver<ChannelMessage>)> {
        let mut inner = lock(&self.state);
        let bridge = inner.bridges.get_mut(bridge_id).ok_or_else(stale)?;
        bridge.next_request_id = bridge.next_request_id.wrapping_add(1).max(1);
        let id = bridge.next_request_id;
        let (sender, receiver) = oneshot::channel();
        let kind = match method {
            AGENT_SUBSCRIBE_CONVERSATION_METHOD => Some(SubscriptionKind::Conversation),
            CONTROLLER_SUBSCRIBE_METHOD => Some(SubscriptionKind::Controller),
            _ => None,
        };
        bridge.pending.insert(id, (sender, kind));
        Ok((id, receiver))
    }

    fn unregister_rpc(&self, bridge_id: &str, id: u32) {
        let mut inner = lock(&self.state);
        if let Some(bridge) = inner.bridges.get_mut(bridge_id) {
            bridge.pending.remove(&id);
        }
    }

    /// 调用失败后的唯一收尾：未决 ACK 留墓碑；已交付但未接受的订阅立即回收。
    fn abandon_rpc_after_failure(&self, bridge_id: &str, id: u32, method: &str) -> Option<Command> {
        let mut inner = lock(&self.state);
        let subscription = inner.bridges.get_mut(bridge_id).and_then(|bridge| {
            if let Some((_, kind)) = bridge.pending.remove(&id) {
                if let Some(kind) = kind {
                    bridge.abandoned_subscriptions.insert(id, kind);
                }
                None
            } else {
                bridge.delivered_subscription_acks.take(id)
            }
        })?;
        let _ = method;
        inner.release_abandoned_subscription(bridge_id, &subscription.0, subscription.1)
    }

    async fn rpc_call(
        &self,
        bridge_id: &str,
        channel: &str,
        method: &str,
        args: Vec<Value>,
        timeout: Duration,
        guard: Option<RpcGuard>,
    ) -> ZResult<ChannelMessage> {
        self.rpc_call_tracked(bridge_id, channel, method, args, timeout, guard)
            .await
            .1
    }

    /// **C01 / R04**：与 `rpc_call` 同一条路径，额外报告「是否已进入 actor 队列」。
    ///
    /// 返回 `(admitted, result)`：
    /// - `admitted == false` → 帧从未进入 actor 队列（relay 命令队列满 / 注册失败），
    ///   **确证零写**；`result` 一定是 `Err`。
    /// - `admitted == true` → 帧已在 actor 队列（可能已写 socket）；此后任何 `Err`
    ///   （含 ACK 超时）都必须按「可能已写出」结算，绝不重发。
    ///
    /// 为什么不能用错误码代替：`not_ready` 同时被用于「未入队」和「等应答超时」，
    /// 前者零写、后者可能已执行，混用会导致重复投递。
    async fn rpc_call_tracked(
        &self,
        bridge_id: &str,
        channel: &str,
        method: &str,
        args: Vec<Value>,
        timeout: Duration,
        guard: Option<RpcGuard>,
    ) -> (super::types::WriteFact, ZResult<ChannelMessage>) {
        let (id, receiver) = match self.register_rpc(bridge_id, method) {
            Ok(pair) => pair,
            Err(error) => return (super::types::WriteFact::NotWritten, Err(error)),
        };
        let (reply_sender, reply_receiver) = oneshot::channel();
        let fail_fast = guard.is_some();
        let deadline_instant = tokio::time::Instant::now() + timeout;
        let deadline = Some(deadline_instant);
        let queued = if fail_fast {
            // 用户面调用：队列满必须立即以真实 offline 暴露（不伪造 not_ready）。
            self.commands
                .try_send(Command::SendRpc {
                    bridge_id: bridge_id.to_owned(),
                    id,
                    channel: channel.to_owned(),
                    method: method.to_owned(),
                    args,
                    guard,
                    reply: reply_sender,
                })
                .is_ok()
        } else {
            // 握手/订阅等内部步骤：等容量（整体受各自超时约束）。
            tokio::time::timeout_at(
                deadline_instant,
                self.commands.send(Command::SendRpc {
                    bridge_id: bridge_id.to_owned(),
                    id,
                    channel: channel.to_owned(),
                    method: method.to_owned(),
                    args,
                    guard,
                    reply: reply_sender,
                }),
            )
            .await
            .is_ok_and(|result| result.is_ok())
        };
        if !queued {
            self.unregister_rpc(bridge_id, id);
            // 未进入 actor 队列 = 确证零写。
            return (
                super::types::WriteFact::NotWritten,
                Err(ZcodeError::offline()),
            );
        }
        // C01：先等 actor 的**真实 writer 事实**（调用方侧有 30s 硬上界；actor
        // 自身仍按命令 FIFO 等 writer，见 WRITER_FACT_TIMEOUT 的 known risk），
        // 再只把剩余预算用于等 ACK。这样「已写但 ACK 超时」与「写出未知」不会
        // 再被压成同一种结果。
        let writer_budget = deadline
            .map(|end| end.saturating_duration_since(tokio::time::Instant::now()))
            .unwrap_or(WRITER_FACT_TIMEOUT)
            .min(WRITER_FACT_TIMEOUT);
        let (fact, writer_result) = match tokio::time::timeout(writer_budget, reply_receiver).await
        {
            Ok(Ok(pair)) => pair,
            // 回执通道被丢弃：无法确认是否写出。
            Ok(Err(_)) => (super::types::WriteFact::Unknown, Err(ZcodeError::offline())),
            // 硬上界到期：命令可能仍在 actor 队列/写路径里，必须按未知结算。
            Err(_) => (
                super::types::WriteFact::Unknown,
                Err(ZcodeError::of(codes::NOT_READY)),
            ),
        };
        if let Err(error) = writer_result {
            if let Some(release) = self.abandon_rpc_after_failure(bridge_id, id, method) {
                let _ = self.commands.try_send(release);
            }
            return (fact, Err(error));
        }
        let ack_budget = deadline
            .map(|end| end.saturating_duration_since(tokio::time::Instant::now()))
            .unwrap_or(timeout);
        let result = match tokio::time::timeout(ack_budget, receiver).await {
            Ok(Ok(message)) => {
                // 已交付且调用方成功取走：清除「归属未定」登记（无需退订）。
                if let Some(bridge) = lock(&self.state).bridges.get_mut(bridge_id) {
                    bridge.delivered_subscription_acks.take(id);
                }
                if message.message_type == RESPONSE_TYPE_PROMISE_ERROR {
                    // 上游原文（可能含路径/正文）绝不下发，只映射冻结码。
                    // 三轮评审 P2-3：官方抛的是普通 Error，序列化后错误标识在
                    // `message`（未必有 `code` 字段）——对唯一允许识别的标识
                    // `fault.command.clientMismatch` 做**精确匹配**（身份不一致是
                    // 确定性客户端缺陷：命令 clientId ≠ 握手身份），其余一律
                    // unknown（既有语义：零重发、保持候选）；均不透传上游原文，
                    // 不属于能力失败（不降级能力，走既有 Err 路径零落账、不重发）。
                    const CLIENT_MISMATCH_FAULT: &str = "fault.command.clientMismatch";
                    let fault_code = message
                        .body
                        .get("message")
                        .and_then(Value::as_str)
                        .or_else(|| message.body.get("code").and_then(Value::as_str));
                    if fault_code == Some(CLIENT_MISMATCH_FAULT) {
                        Err(ZcodeError::of(codes::CLIENT_MISMATCH))
                    } else {
                        Err(ZcodeError::unknown())
                    }
                } else {
                    Ok(message)
                }
            }
            Ok(Err(_)) => {
                if let Some(release) = self.abandon_rpc_after_failure(bridge_id, id, method) {
                    let _ = self.commands.try_send(release);
                }
                Err(ZcodeError::offline())
            }
            Err(_) => {
                if let Some(release) = self.abandon_rpc_after_failure(bridge_id, id, method) {
                    let _ = self.commands.try_send(release);
                }
                Err(ZcodeError::of(codes::NOT_READY))
            }
        };
        (fact, result)
    }

    async fn send_listen(
        &self,
        bridge_id: &str,
        id: u32,
        channel: &str,
        event: &str,
        arg: Value,
        timeout: Duration,
    ) -> ZResult<()> {
        let (reply_sender, reply_receiver) = oneshot::channel();
        let deadline = tokio::time::Instant::now() + timeout;
        match tokio::time::timeout_at(
            deadline,
            self.commands.send(Command::SendListen {
                bridge_id: bridge_id.to_owned(),
                id,
                channel: channel.to_owned(),
                event: event.to_owned(),
                arg,
                reply: reply_sender,
            }),
        )
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(_)) => return Err(ZcodeError::offline()),
            Err(_) => return Err(ZcodeError::of(codes::NOT_READY)),
        }
        match tokio::time::timeout_at(deadline, reply_receiver).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(ZcodeError::offline()),
            Err(_) => Err(ZcodeError::of(codes::NOT_READY)),
        }
    }

    fn drop_bridge(&self, bridge_id: &str) {
        let mut inner = lock(&self.state);
        inner.bridges.remove(bridge_id);
        inner
            .sessions
            .retain(|_, entry| entry.bridge_id != bridge_id);
        if let Some(cache) = inner.workspaces.as_mut() {
            cache
                .enum_bridges
                .retain(|_, bridge| bridge.bridge_id != bridge_id);
        }
        inner.enum_notify.notify_waiters();
        drop(inner);
        // 定向退役：bridge id 全局唯一，即使该命令晚于新桥帧到达也只清旧桥计数。
        let _ = self.commands.try_send(Command::Retire {
            bridge_id: bridge_id.to_owned(),
        });
    }
}

impl Inner {
    /// 已废弃会话订阅的定向回收：绝不退订当前仍被会话投影使用的订阅。
    fn release_abandoned_subscription(
        &mut self,
        bridge_id: &str,
        subscription: &str,
        kind: SubscriptionKind,
    ) -> Option<Command> {
        let (active, channel, method) = match kind {
            SubscriptionKind::Conversation => (
                self.sessions.values().any(|entry| {
                    entry.bridge_id == bridge_id
                        && entry.projection.subscription_id() == Some(subscription)
                }),
                AGENT_CHANNEL,
                AGENT_UNSUBSCRIBE_CONVERSATION_METHOD,
            ),
            SubscriptionKind::Controller => (
                self.workspaces.as_ref().is_some_and(|cache| {
                    cache.enum_bridges.values().any(|bridge| {
                        bridge.bridge_id == bridge_id
                            && bridge.controller_subscription.as_deref() == Some(subscription)
                    })
                }),
                WINDOW_CONTROLLER_CHANNEL,
                CONTROLLER_UNSUBSCRIBE_METHOD,
            ),
        };
        if active {
            return None;
        }
        self.release_command(bridge_id, channel, method, subscription)
    }

    fn index_fragments_complete(&self, cache: &WorkspaceCache) -> bool {
        cache.candidate_workspaces().iter().all(|(key, _, _)| {
            cache
                .enum_bridges
                .get(key)
                .and_then(|index| self.bridges.get(&index.bridge_id))
                .is_some_and(|bridge| bridge.assembler.active_assemblies() == 0)
        })
    }

    /// 读路径确认：当前完整索引中唯一且仍指向原绑定（绑定/读刷新使用）。
    ///
    /// **C-4**：只读与写资格分离——本函数保留 `confirmed_row` 的读语义；写路径
    /// 必须改用 [`Self::index_grants_write`]（额外要求所有候选范围当前完整覆盖）。
    fn index_confirms_target(&self, target: &BoundTarget) -> bool {
        self.index_confirms_target_with(target, |cache, session_id| cache.confirmed_row(session_id))
    }

    /// **C-4（写资格）**：在只读确认之上要求所有候选范围当前完整覆盖。
    ///
    /// 耗尽桥只对**它自己的 workspace** 保守拒绝（`confirmed_row` 已按目标路径
    /// 判定），不得把「一个耗尽桥 + 一个健康 workspace」整体误拒。
    fn index_grants_write(&self, target: &BoundTarget) -> bool {
        self.index_confirms_target_with(target, |cache, session_id| {
            cache.write_confirmed_row(session_id)
        })
    }

    fn index_confirms_target_with(
        &self,
        target: &BoundTarget,
        confirm: impl Fn(&WorkspaceCache, &str) -> ZResult<TaskRow>,
    ) -> bool {
        let Some(cache) = self
            .workspaces
            .as_ref()
            .filter(|cache| cache.generation == target.bridge_generation() && cache.rows_ready())
        else {
            return false;
        };
        // 任何候选枚举桥尚有物理分片未组装时，索引可能正在被替换，不能据旧行放行。
        if !self.index_fragments_complete(cache) {
            return false;
        }
        let Ok(row) = confirm(cache, &target.session_id) else {
            return false;
        };
        let listing_identity = cache
            .entries
            .iter()
            .find(|entry| entry.workspace_path == row.workspace_path)
            .and_then(|entry| entry.workspace_identity.clone());
        if row
            .workspace_identity
            .as_ref()
            .zip(listing_identity.as_ref())
            .is_some_and(|(row_id, listing_id)| row_id != listing_id)
        {
            return false;
        }
        let identity = row
            .workspace_identity
            .as_ref()
            .or(listing_identity.as_ref());
        let key = identity
            .map(|id| id.trim())
            .filter(|id| !id.is_empty())
            .unwrap_or(&row.workspace_path);
        row.workspace_path == target.workspace_path
            && identity == target.workspace_identity.as_ref()
            && key == target.workspace_key
    }

    /// 为一条读面生命周期 RPC（退订）分配 request id 并构造命令。
    ///
    /// 尽力而为：桥已不存在时返回 `None`（不重试、不报错）。
    fn release_command(
        &mut self,
        bridge_id: &str,
        channel: &str,
        method: &str,
        subscription_id: &str,
    ) -> Option<Command> {
        let bridge = self.bridges.get_mut(bridge_id)?;
        bridge.next_request_id = bridge.next_request_id.wrapping_add(1).max(1);
        Some(Command::SendRpcNowait {
            bridge_id: bridge_id.to_owned(),
            relay_generation: bridge.relay_generation,
            identity: bridge.identity.clone(),
            id: bridge.next_request_id,
            channel: channel.to_owned(),
            method: method.to_owned(),
            args: vec![serde_json::json!({"subscriptionId": subscription_id})],
        })
    }

    /// 入站路由：只做纯内存工作；返回值 = 本次要发出的 rpc-frame-ack 与生命周期命令。
    fn handle_data(&mut self, payload: &Value) -> (ZResult<()>, Vec<Value>, Vec<Command>) {
        let mut acks = Vec::new();
        let mut releases = Vec::new();
        let Some(object) = payload.as_object() else {
            return (Ok(()), acks, releases);
        };
        match object.get("zcode_type").and_then(Value::as_str) {
            Some("rpc-frame-ack") => (Ok(()), acks, releases),
            Some("rpc-frame") => {
                let result = self.handle_frame(object, &mut acks, &mut releases);
                (result, acks, releases)
            }
            // 官方 workspace 列表变更通知：列表域整体失效。旧列表/旧订阅 ACK
            // 不得把旧绑定带回可写状态；下一次读按新列表重新发现与订阅。
            Some("workspace-list-updated") => {
                self.invalidate_workspace_listing(object, &mut releases);
                (Ok(()), acks, releases)
            }
            _ => {
                if let Some(request_id) = object.get("requestId").and_then(Value::as_str) {
                    if let Some(waiter) = self.app_waiters.remove(request_id) {
                        let _ = waiter.send(payload.clone());
                    }
                }
                (Ok(()), acks, releases)
            }
        }
    }

    /// 官方 `workspace-list-updated`：列表域整体失效（锁内原子）。
    ///
    /// 为什么必须失效而不是只刷新缓存：旧 workspace 列表对应的会话桥、controller
    /// 订阅与绑定 lease 都属于旧列表事实。通知之后它们不再可信（工作区可能被移除/
    /// 换身份），必须先撤销写资格，再由下一次读重新发现、重新订阅、重新取证。
    /// 递增 `listing_epoch` 用于拒绝通知前发出、通知后才返回的旧列表响应回填。
    fn invalidate_workspace_listing(
        &mut self,
        object: &Map<String, Value>,
        releases: &mut Vec<Command>,
    ) {
        let _ = object;
        // 列表代次放在 Inner：即使 WorkspaceCache 尚未建立（首次发现途中），
        // 通知也必须让在途列表请求失效。
        self.listing_epoch = self.listing_epoch.wrapping_add(1).max(1);
        if let Some(cache) = self.workspaces.as_mut() {
            cache.listing_epoch = self.listing_epoch;
        }
        // 撤销全部会话绑定：旧 bridge/lease 不再有写资格；待新列表确认后重建。
        let session_releases: Vec<(String, String)> = self
            .sessions
            .values()
            .filter_map(|entry| {
                entry
                    .projection
                    .subscription_id()
                    .map(|subscription| (entry.bridge_id.clone(), subscription.to_owned()))
            })
            .collect();
        for (bridge_id, subscription) in session_releases {
            if let Some(command) = self.release_command(
                &bridge_id,
                AGENT_CHANNEL,
                AGENT_UNSUBSCRIBE_CONVERSATION_METHOD,
                &subscription,
            ) {
                releases.push(command);
            }
        }
        for entry in self.sessions.values_mut() {
            // 保留 committed：会话仍存在，只是列表事实失效——必须让 Hub/前端收到
            // ready=false 的降级视图（写资格由 needs_resync + 索引复核拦下）。
            entry.projection.deactivate();
            entry.resync_epoch = entry.resync_epoch.wrapping_add(1);
            entry.staged.clear();
            entry.staged_bytes = 0;
            entry.fragments.clear();
            mark_session_unready(entry);
        }
        // 撤销 controller 订阅与视图，保留桥对象本身（退订后可由下一次 load_tasks
        // 复用同一枚举桥重新订阅）。
        let controller_releases: Vec<(String, String)> = self
            .workspaces
            .as_ref()
            .map(|cache| {
                cache
                    .enum_bridges
                    .values()
                    .filter_map(|bridge| {
                        bridge
                            .controller_subscription
                            .clone()
                            .map(|subscription| (bridge.bridge_id.clone(), subscription))
                    })
                    .collect()
            })
            .unwrap_or_default();
        for (bridge_id, subscription) in controller_releases {
            if let Some(command) = self.release_command(
                &bridge_id,
                WINDOW_CONTROLLER_CHANNEL,
                CONTROLLER_UNSUBSCRIBE_METHOD,
                &subscription,
            ) {
                releases.push(command);
            }
        }
        if let Some(cache) = self.workspaces.as_mut() {
            for bridge in cache.enum_bridges.values_mut() {
                bridge.controller_subscription = None;
                bridge.controller_epoch = None;
                bridge.controller_cursor = None;
                bridge.subscribed = false;
                bridge.snapshot_seen = false;
                bridge.controller_invalid = false;
                bridge.view_rows.clear();
                bridge.controller_attempt = bridge.controller_attempt.wrapping_add(1).max(1);
                bridge.controller_subscribing = false;
                bridge.staged_controller.clear();
                bridge.staged_controller_bytes = 0;
                bridge.controller_staging_overflow = false;
                bridge.snapshot_misses = 0;
                bridge.next_subscribe_at = None;
                bridge.retired_controller_subscriptions.clear();
                bridge.retired_controller_bytes = 0;
                bridge.retired_controller_exhausted = false;
            }
            // 列表条目本身也失效：新工作区/身份只能由下一次列表读取确认。
            cache.entries.clear();
            cache.active_key = None;
            cache.rows.clear();
        }
        // 失效后**退役**所有会话桥与枚举桥对象：保留它们只会让旧 ACK/旧帧继续
        // 占用桥与会话配额，且旧订阅已退订、旧会话不会再有合法快照。下一次读
        // 按新列表重新开桥取新订阅（不依赖旧桥残留状态）。
        let retired_bridge_ids: Vec<String> = self
            .bridges
            .keys()
            .filter(|bridge_id| {
                self.sessions
                    .values()
                    .any(|entry| &entry.bridge_id == *bridge_id)
                    || self.workspaces.as_ref().is_some_and(|cache| {
                        cache
                            .enum_bridges
                            .values()
                            .any(|b| &b.bridge_id == *bridge_id)
                    })
            })
            .cloned()
            .collect();
        for bridge_id in retired_bridge_ids {
            self.bridges.remove(&bridge_id);
        }
        self.sessions.clear();
        if let Some(cache) = self.workspaces.as_mut() {
            // 枚举桥已退役：清空映射，下次发现按新列表重建。
            cache.enum_bridges.clear();
        }
        self.enum_notify.notify_waiters();
    }

    fn handle_frame(
        &mut self,
        object: &Map<String, Value>,
        acks: &mut Vec<Value>,
        releases: &mut Vec<Command>,
    ) -> ZResult<()> {
        let Some(bridge_id) = object
            .get("bridgeSessionId")
            .and_then(Value::as_str)
            .map(str::to_owned)
        else {
            return Ok(());
        };
        if !self.bridges.contains_key(&bridge_id) {
            // 旧桥/异桥帧：静默丢弃（身份核实由 FrameAssembler 再做一次）。
            return Ok(());
        }
        let (seq, message_seq) = match (
            object.get("seq").and_then(Value::as_u64),
            object.get("messageSeq").and_then(Value::as_u64),
        ) {
            (Some(seq), Some(message_seq)) if seq > 0 && message_seq > 0 => (seq, message_seq),
            _ => {
                // 缺 seq/messageSeq = 物理层不可重同步，置不新鲜。
                self.mark_bridge_unready(&bridge_id, releases);
                return Err(unsupported());
            }
        };
        let mut gap = false;
        {
            let Some(bridge) = self.bridges.get(&bridge_id) else {
                return Ok(());
            };
            if let Some(last) = bridge.last_seq {
                if seq <= last {
                    // 重复帧：只确认，不重复交付。
                    return Ok(());
                }
                if seq > last.saturating_add(1) {
                    gap = true;
                }
            }
            // `messageSeq` 是**逻辑消息号**：一条逻辑消息可拆成多条物理帧下发，
            // 全部共享同一 `messageSeq`，只有物理 `seq` 递增。只有严格更旧的消息
            // 才是重复/迟到；同值必须放行给 `FrameAssembler`（它按
            // `(messageSeq, fragmentIndex)` 指纹去重与组装），否则首片之后的
            // 物理分片会被整条丢弃。物理 `seq` 的重复/缺口由上面的 `seq` 检查
            // 拦截；同一 `messageSeq` 换新 `seq` 的重传帧由 `FrameAssembler`
            // 的分片指纹去重。
            if message_seq < bridge.last_message_seq && !gap {
                return Ok(());
            }
        }
        if gap {
            // 物理缺口：本帧及之前丢失的消息都不可信 → 丢弃并重订阅取新快照。
            self.mark_bridge_unready(&bridge_id, releases);
            return Ok(());
        }

        let assembled = {
            let Some(bridge) = self.bridges.get_mut(&bridge_id) else {
                return Ok(());
            };
            let now_ms = u64::try_from(bridge.started.elapsed().as_millis()).unwrap_or(u64::MAX);
            bridge.last_seq = Some(seq);
            bridge.last_message_seq = message_seq;
            bridge
                .assembler
                .accept(Value::Object(object.clone()), now_ms)
        };
        let delivered = match assembled {
            Ok(delivered) => delivered,
            Err(error) => {
                // 坏帧/超限/TTL：整桥置不新鲜，要求重同步（不吞错）。
                self.mark_bridge_unready_with(&bridge_id, releases, false);
                return Err(error);
            }
        };
        if !delivered.is_empty() {
            if let Some(bridge) = self.bridges.get(&bridge_id) {
                acks.push(encode_ack(&bridge.identity, message_seq));
            }
        }

        let mut events: Vec<(ListenerKind, Value)> = Vec::new();
        for bytes in delivered {
            let Ok(message) = decode_channel(&bytes) else {
                self.mark_bridge_unready_with(&bridge_id, releases, false);
                return Err(unsupported());
            };
            match message.message_type {
                RESPONSE_TYPE_INITIALIZE => {
                    if let Some(bridge) = self.bridges.get(&bridge_id) {
                        bridge.initialized.send_replace(true);
                    }
                }
                RESPONSE_TYPE_PROMISE_SUCCESS | RESPONSE_TYPE_PROMISE_ERROR => {
                    if let Some(id) = message.id {
                        let subscription = message
                            .body
                            .get("ack")
                            .and_then(|ack| ack.get("subscriptionId"))
                            .and_then(Value::as_str)
                            .filter(|value| !value.is_empty())
                            .map(str::to_owned);
                        let mut waiter = None;
                        let mut abandoned = None;
                        if let Some(bridge) = self.bridges.get_mut(&bridge_id) {
                            if let Some(pending) = bridge.pending.remove(&id) {
                                waiter = Some(pending);
                            } else {
                                abandoned = bridge.abandoned_subscriptions.take(id);
                            }
                        }
                        match waiter {
                            Some((waiter, kind)) => {
                                // 先登记「已交付、归属未定」，调用方成功取走后再清除；
                                // 其间调用方超时/取消即按此立即退订。
                                if let (Some(subscription), Some(kind)) =
                                    (subscription.as_deref(), kind)
                                {
                                    if let Some(bridge) = self.bridges.get_mut(&bridge_id) {
                                        bridge.delivered_subscription_acks.insert(
                                            id,
                                            subscription.to_owned(),
                                            kind,
                                        );
                                    }
                                }
                                if waiter.send(message).is_err() {
                                    // 调用方已取消（receiver 随 future 丢弃）：宿主已创建的
                                    // 订阅必须定向回收，不能留下无主订阅。
                                    let delivered =
                                        self.bridges.get_mut(&bridge_id).and_then(|bridge| {
                                            bridge.delivered_subscription_acks.take(id)
                                        });
                                    if let Some((delivered, kind)) = delivered {
                                        if let Some(command) = self.release_abandoned_subscription(
                                            &bridge_id, &delivered, kind,
                                        ) {
                                            releases.push(command);
                                        }
                                    }
                                }
                            }
                            None if abandoned.is_some() => {
                                if let (Some(subscription), Some(kind)) =
                                    (subscription.as_deref(), abandoned)
                                {
                                    if let Some(command) = self.release_abandoned_subscription(
                                        &bridge_id,
                                        subscription,
                                        kind,
                                    ) {
                                        releases.push(command);
                                    }
                                }
                            }
                            None => {}
                        }
                    }
                }
                RESPONSE_TYPE_EVENT_FIRE => {
                    if let Some(id) = message.id {
                        if let Some(listener) = self
                            .bridges
                            .get(&bridge_id)
                            .and_then(|bridge| bridge.listener)
                        {
                            if listener.id == id {
                                events.push((listener.kind, message.body));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        for (kind, body) in events {
            match kind {
                ListenerKind::Controller => self.handle_controller_frame(&bridge_id, &body),
                ListenerKind::Conversation => {
                    let session_id = self
                        .sessions
                        .iter()
                        .find(|(_, entry)| entry.bridge_id == bridge_id)
                        .map(|(session_id, _)| session_id.clone());
                    if let Some(session_id) = session_id {
                        self.handle_conversation_frame(&session_id, body);
                    }
                }
            }
        }
        Ok(())
    }

    /// controller 任务索引帧（snapshot 整体替换本 workspace 的行 / deltas upsert+removed）。
    fn handle_controller_frame(&mut self, bridge_id: &str, body: &Value) {
        let Some(object) = body.as_object() else {
            return;
        };
        if object.get("topic").and_then(Value::as_str) != Some(CONTROLLER_TASKS_INDEX_TOPIC) {
            return;
        }
        // 帧必须来自本枚举桥且 topic/subscription 对齐（同桥验证）。
        let Some(subscription) = self.workspaces.as_ref().and_then(|cache| {
            cache
                .enum_bridges
                .values()
                .find(|bridge| {
                    bridge.bridge_id == bridge_id && !bridge.retired_controller_exhausted
                })
                .map(|bridge| bridge.controller_subscription.clone())
        }) else {
            return;
        };
        let Some(frame_subscription) = object
            .get("subscriptionId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        else {
            if let Some(cache) = self.workspaces.as_mut() {
                if let Some(bridge) = cache
                    .enum_bridges
                    .values_mut()
                    .find(|bridge| bridge.bridge_id == bridge_id)
                {
                    let invalidated_rows: Vec<TaskRow> = bridge.view_rows.iter().cloned().collect();
                    let observed_epoch = bridge.controller_epoch.clone();
                    bridge.controller_invalid = true;
                    bridge.staged_controller.clear();
                    bridge.staged_controller_bytes = 0;
                    // 保留 logEpoch：拒收的是这一帧，不是订阅；同一订阅随后的
                    // 完整快照（fromSeq=0、同 epoch）必须能重新建立视图。
                    bridge.controller_cursor = None;
                    bridge.snapshot_seen = false;
                    bridge.view_rows.clear();
                    // 拒收桥的行进入隔离集：只有其它桥的完整视图覆盖、或同一
                    // logEpoch 的完整新快照证明其已不存在时才解除。
                    for row in invalidated_rows {
                        cache
                            .quarantined_rows
                            .entry((row.workspace_path.clone(), row.task_id.clone()))
                            .or_insert(QuarantinedRow {
                                row,
                                epoch: observed_epoch.clone(),
                            });
                    }
                }
            }
            self.enum_notify.notify_waiters();
            return;
        };
        if let Some(subscription) = &subscription {
            if frame_subscription != subscription {
                // 旧订阅（缺口重订阅后迟到）：零应用。
                return;
            }
        } else {
            let Some(bridge) = self.workspaces.as_mut().and_then(|cache| {
                cache
                    .enum_bridges
                    .values_mut()
                    .find(|bridge| bridge.bridge_id == bridge_id)
            }) else {
                return;
            };
            if !bridge.controller_subscribing
                || bridge.controller_staging_overflow
                || bridge
                    .retired_controller_subscriptions
                    .contains(frame_subscription)
            {
                return;
            }
            let Ok(bytes) = serde_json::to_vec(body) else {
                bridge.controller_staging_overflow = true;
                bridge.staged_controller.clear();
                bridge.staged_controller_bytes = 0;
                return;
            };
            if bridge.staged_controller.len() >= MAX_STAGED_CONVERSATION_FRAMES
                || bridge.staged_controller_bytes.saturating_add(bytes.len())
                    > bridge.staged_controller_budget
            {
                bridge.controller_staging_overflow = true;
                bridge.staged_controller.clear();
                bridge.staged_controller_bytes = 0;
                return;
            }
            bridge.staged_controller_bytes += bytes.len();
            bridge.staged_controller.push(body.clone());
            return;
        }
        let Some(cache) = self.workspaces.as_mut() else {
            return;
        };
        let Some(bridge) = cache
            .enum_bridges
            .values()
            .find(|bridge| bridge.bridge_id == bridge_id)
        else {
            return;
        };
        // 窗口级索引可能包含多个工作区。整帧先解析到临时视图，任何坏行或超限
        // 均不部分应用；完整地址包含来源和远端会话，删除也必须精确匹配。
        let payload = object.get("payload").and_then(Value::as_object);
        let mut next = bridge.view_rows.clone();
        let is_snapshot =
            payload.and_then(|p| p.get("kind")).and_then(Value::as_str) == Some("snapshot");
        // 被拒收后视图已清空：同订阅的**完整快照**是唯一合法恢复点（以同覆盖
        // 范围替换旧视图）；deltas 在 invalid 状态下不得应用。
        if bridge.controller_invalid && !is_snapshot {
            return;
        }
        let epoch = object
            .get("logEpoch")
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty());
        let from = object
            .get("fromSeq")
            .and_then(Value::as_u64)
            .filter(|value| *value <= 9_007_199_254_740_991);
        let to = object
            .get("toSeq")
            .and_then(Value::as_u64)
            .filter(|value| *value <= 9_007_199_254_740_991);
        let cursor_valid = match (epoch, from, to) {
            (Some(epoch), Some(from), Some(to))
                if to >= from && bridge.controller_epoch.as_deref() == Some(epoch) =>
            {
                if is_snapshot {
                    from == 0
                        && bridge.controller_cursor.is_none_or(|cursor| to >= cursor)
                        && payload
                            .and_then(|p| p.get("snapshot"))
                            .and_then(Value::as_object)
                            .is_some_and(|snapshot| {
                                snapshot.get("protocolVersion").and_then(Value::as_u64) == Some(1)
                                    && snapshot.get("logEpoch").and_then(Value::as_str)
                                        == Some(epoch)
                            })
                } else {
                    bridge.snapshot_seen && bridge.controller_cursor == Some(from)
                }
            }
            _ => false,
        };
        let valid = cursor_valid
            && payload.is_some_and(
                |payload| match payload.get("kind").and_then(Value::as_str) {
                    Some("snapshot") => payload
                        .get("snapshot")
                        .and_then(|v| v.get("tasks"))
                        .and_then(Value::as_array)
                        .is_some_and(|tasks| {
                            if tasks.len() > MAX_TASK_ROWS {
                                return false;
                            }
                            let parsed: Option<std::collections::BTreeSet<_>> =
                                tasks.iter().map(parse_task_row).collect();
                            if let Some(rows) = parsed {
                                // 同一 (workspacePath, taskId) 的显式身份互相冲突：
                                // 目标唯一性不可证 → 整帧拒收（不部分应用）。
                                match normalize_view_rows(rows) {
                                    Some(rows) => {
                                        next = rows
                                            .into_iter()
                                            .map(|mut row| {
                                                if row.workspace_identity.is_none() {
                                                    row.workspace_identity = bridge
                                                        .view_rows
                                                        .iter()
                                                        .find(|known| {
                                                            known.workspace_path
                                                                == row.workspace_path
                                                                && known.task_id == row.task_id
                                                                && known.source_server_id
                                                                    == row.source_server_id
                                                                && known.remote_session_id
                                                                    == row.remote_session_id
                                                        })
                                                        .and_then(|known| {
                                                            known.workspace_identity.clone()
                                                        });
                                                }
                                                row
                                            })
                                            .collect();
                                        true
                                    }
                                    None => false,
                                }
                            } else {
                                false
                            }
                        }),
                    Some("deltas") if bridge.snapshot_seen => payload
                        .get("deltas")
                        .and_then(Value::as_array)
                        .is_some_and(|deltas| {
                            // 先在副本上完整应用，全部成功才提交给 `next`：
                            // 任何一步失败都不得部分写入（保持整帧拒收语义）。
                            let mut staged = next.clone();
                            for delta in deltas {
                                let row = match delta.get("op").and_then(Value::as_str) {
                                    Some("task.upserted") => delta
                                        .get("task")
                                        .and_then(parse_task_row)
                                        .map(|row| (true, row)),
                                    Some("task.removed") => delta
                                        .get("address")
                                        .and_then(parse_task_address)
                                        .map(|row| (false, row)),
                                    _ => None,
                                };
                                let Some((upsert, mut row)) = row else {
                                    return false;
                                };
                                if upsert {
                                    // C01：同一完整地址换身份 = 目标唯一性不可证 → 整帧
                                    // 拒收（不部分应用）。必须先判冲突再替换：下面的
                                    // `retain` 会把旧行删掉，事后再 normalize 已无从发现
                                    // 「显式旧身份 vs 显式新身份」这对矛盾，冲突会被静默
                                    // 吞成一次普通替换。
                                    let identity_conflict = staged.iter().any(|known| {
                                        known.workspace_path == row.workspace_path
                                            && known.task_id == row.task_id
                                            && known.source_server_id == row.source_server_id
                                            && known.remote_session_id == row.remote_session_id
                                            && matches!(
                                                (
                                                    known.workspace_identity.as_deref(),
                                                    row.workspace_identity.as_deref()
                                                ),
                                                (Some(left), Some(right)) if left != right
                                            )
                                    });
                                    if identity_conflict {
                                        return false;
                                    }
                                    if row.workspace_identity.is_none() {
                                        row.workspace_identity = staged
                                            .iter()
                                            .find(|known| {
                                                known.workspace_path == row.workspace_path
                                                    && known.task_id == row.task_id
                                                    && known.source_server_id
                                                        == row.source_server_id
                                                    && known.remote_session_id
                                                        == row.remote_session_id
                                            })
                                            .and_then(|known| known.workspace_identity.clone());
                                    }
                                    // upsert 按**完整地址**替换（含来源字段）：先移除同一
                                    // 地址的旧行，否则「通配旧行 + 显式新行」会并存。
                                    // 不同来源的同 taskId 不是同一地址，必须各自保留。
                                    staged.retain(|known| {
                                        known.workspace_path != row.workspace_path
                                            || known.task_id != row.task_id
                                            || known.source_server_id != row.source_server_id
                                            || known.remote_session_id != row.remote_session_id
                                    });
                                    staged.insert(row);
                                } else if row.workspace_identity.is_none() {
                                    // 地址未声明身份：删除该地址（含来源字段）的全部行，
                                    // 不能因身份字段不同而留下过期行；不同来源不受影响。
                                    staged.retain(|known| {
                                        known.workspace_path != row.workspace_path
                                            || known.task_id != row.task_id
                                            || known.source_server_id != row.source_server_id
                                            || known.remote_session_id != row.remote_session_id
                                    });
                                } else {
                                    staged.remove(&row);
                                }
                                if staged.len() > MAX_TASK_ROWS {
                                    return false;
                                }
                            }
                            match normalize_view_rows(staged) {
                                Some(rows) => {
                                    next = rows;
                                    true
                                }
                                None => false,
                            }
                        }),
                    _ => false,
                },
            );
        if !valid {
            cache.rows_rejected = cache.rows_rejected.saturating_add(1);
            if let Some(bridge) = cache
                .enum_bridges
                .values_mut()
                .find(|bridge| bridge.bridge_id == bridge_id)
            {
                let invalidated_rows: Vec<TaskRow> = bridge.view_rows.iter().cloned().collect();
                let observed_epoch = bridge.controller_epoch.clone();
                bridge.controller_invalid = true;
                bridge.snapshot_seen = false;
                bridge.view_rows.clear();
                bridge.controller_cursor = None;
                if cursor_valid {
                    // 载荷级拒收（坏行/超限/身份冲突）：帧坏了，流本身仍连续。
                    // 订阅保留，同一订阅的下一份完整快照即可恢复。
                    bridge.next_subscribe_at = None;
                } else {
                    // 游标级失效（缺序/回退/epoch 不符/snapshot 非零起点）：本次
                    // 订阅的流不再可信，必须真实重新订阅后以新快照恢复。
                    bridge.subscribed = false;
                    if let Some(id) = bridge.controller_subscription.take() {
                        bridge.retire_controller_subscription(&id);
                    }
                    bridge.controller_attempt = bridge.controller_attempt.wrapping_add(1).max(1);
                    bridge.controller_subscribing = false;
                    bridge.staged_controller.clear();
                    bridge.staged_controller_bytes = 0;
                    bridge.controller_staging_overflow = false;
                    bridge.snapshot_misses = 0;
                    bridge.next_subscribe_at = None;
                }
                for row in invalidated_rows {
                    cache
                        .quarantined_rows
                        .entry((row.workspace_path.clone(), row.task_id.clone()))
                        .or_insert(QuarantinedRow {
                            row,
                            epoch: observed_epoch.clone(),
                        });
                }
            }
            // 拒收后诊断投影必须同步：rows 只作投影，但被拒收的行不能继续出现。
            cache.rows.clear();
            for row in cache.all_rows() {
                cache
                    .rows
                    .entry((row.workspace_path.clone(), row.task_id.clone()))
                    .or_insert(row);
            }
            self.enum_notify.notify_waiters();
            return;
        }
        if let Some(bridge) = cache
            .enum_bridges
            .values_mut()
            .find(|bridge| bridge.bridge_id == bridge_id)
        {
            for row in &next {
                if !bridge.seen_workspace_paths.contains(&row.workspace_path) {
                    if bridge.seen_workspace_paths.len() >= MAX_TASK_ROWS {
                        bridge.seen_workspace_paths_overflow = true;
                    } else {
                        bridge
                            .seen_workspace_paths
                            .insert(row.workspace_path.clone());
                    }
                }
            }
            bridge.view_rows = next;
            bridge.controller_cursor = to;
            bridge.controller_invalid = false;
            cache.next_view_serial = cache.next_view_serial.saturating_add(1);
            bridge.view_serial = cache.next_view_serial;
            if is_snapshot {
                bridge.snapshot_seen = true;
                bridge.subscribed = true;
                bridge.snapshot_misses = 0;
                bridge.next_subscribe_at = None;
                cache.next_view_serial = cache.next_view_serial.saturating_add(1);
                bridge.view_serial = cache.next_view_serial;
                // 范围由枚举桥绑定的工作区确定，不能从快照中的行推导；空快照
                // 也能证明该范围的删除。日志代次未知或不一致时保留隔离。
                let covered_path = bridge.workspace_path.clone();
                let epoch = bridge.controller_epoch.clone();
                cache.quarantined_rows.retain(|_, quarantined| {
                    !(quarantined.row.workspace_path == covered_path
                        && epoch.is_some()
                        && quarantined.epoch == epoch)
                });
            }
        }
        // 旧统计与诊断视图保留为投影；授权一律使用完整地址并集与逐视图确认。
        cache.rows.clear();
        for row in cache.all_rows() {
            cache
                .rows
                .entry((row.workspace_path.clone(), row.task_id.clone()))
                .or_insert(row);
        }
        self.enum_notify.notify_waiters();
    }

    /// conversation 事件帧：session/topic/subscription 三层过滤 + 应用级分片重组 +
    /// ACK 前暂存。
    fn handle_conversation_frame(&mut self, session_id: &str, body: Value) {
        let Some(entry) = self.sessions.get_mut(session_id) else {
            return;
        };
        let Some(object) = body.as_object() else {
            mark_session_unready(entry);
            return;
        };
        if object.get("wireVersion").and_then(Value::as_u64) != Some(V4_WIRE_PROTOCOL_VERSION) {
            mark_session_unready(entry);
            return;
        }
        let expected_topic = format!("{CONVERSATION_TOPIC_PREFIX}{session_id}");
        if object.get("topic").and_then(Value::as_str) != Some(expected_topic.as_str()) {
            // workspace 级事件会广播兄弟会话帧：异会话零应用。
            return;
        }
        let Some(subscription) = object
            .get("subscriptionId")
            .and_then(Value::as_str)
            .map(str::to_owned)
        else {
            mark_session_unready(entry);
            return;
        };
        let mut applied = false;
        match object.get("kind").and_then(Value::as_str) {
            Some("complete") => {
                let Some(frame) = object.get("frame").cloned() else {
                    mark_session_unready(entry);
                    return;
                };
                let Some(frame_object) = frame.as_object() else {
                    mark_session_unready(entry);
                    return;
                };
                if frame_object.get("topic").and_then(Value::as_str)
                    != Some(expected_topic.as_str())
                    || frame_object.get("subscriptionId").and_then(Value::as_str)
                        != Some(subscription.as_str())
                {
                    mark_session_unready(entry);
                    return;
                }
                let mut observers = Observers {
                    interface: &mut self.interface,
                    schema: &mut self.schema_shape,
                };
                applied = stage_or_apply(entry, frame, subscription, &mut observers);
            }
            Some("fragment") => {
                let budget = entry.staged_budget;
                match entry
                    .fragments
                    .accept(object, &expected_topic, &subscription, budget)
                {
                    FragmentOutcome::Incomplete => {}
                    FragmentOutcome::Complete(frame) => {
                        entry.stats.fragments_reassembled =
                            entry.stats.fragments_reassembled.saturating_add(1);
                        let mut observers = Observers {
                            interface: &mut self.interface,
                            schema: &mut self.schema_shape,
                        };
                        applied = stage_or_apply(entry, frame, subscription, &mut observers);
                    }
                    FragmentOutcome::Fault => {
                        entry.fragments.clear();
                        entry.stats.fragment_faults = entry.stats.fragment_faults.saturating_add(1);
                        mark_session_unready(entry);
                    }
                }
            }
            _ => mark_session_unready(entry),
        }
        // 只有 schema 解析成功并进入投影才算识别（坏帧/暂存/异订阅不算）。
        if applied {
            self.schema_known = true;
        }
    }

    /// 物理缺口/坏帧：整桥水位清空 + 所属会话置不新鲜（下次读触发重订阅）。
    ///
    /// 若该桥是枚举桥：**只**失效本 workspace 的任务行（清快照位、退订旧 controller
    /// 订阅），下一次 `load_tasks` 重新订阅取新快照，绝不把带洞的任务行当新鲜（spec I1）；
    /// 其它 workspace 的枚举桥与行保持新鲜（N1：单桥传输故障不得让其它工作区不可绑定）。
    fn mark_bridge_unready(&mut self, bridge_id: &str, releases: &mut Vec<Command>) {
        self.mark_bridge_unready_with(bridge_id, releases, true)
    }

    /// `seal_subscription = true` 仅用于物理缺序（旧订阅视图不可再信）；
    /// 坏帧（CRC/解码失败）物理流仍连续，只降级 ready，不摘订阅。
    fn mark_bridge_unready_with(
        &mut self,
        bridge_id: &str,
        releases: &mut Vec<Command>,
        seal_subscription: bool,
    ) {
        if let Some(bridge) = self.bridges.get_mut(bridge_id) {
            bridge.assembler.reset();
            bridge.last_seq = None;
            bridge.last_message_seq = 0;
        }
        let mut retired_conversations: Vec<(String, String)> = Vec::new();
        for entry in self.sessions.values_mut() {
            if entry.bridge_id == bridge_id {
                if let Some(subscription) = entry.projection.subscription_id().map(str::to_owned) {
                    retired_conversations.push((entry.bridge_id.clone(), subscription));
                }
                // 物理缺口作废已激活投影（旧快照不得复活）；坏帧只降级。
                if seal_subscription {
                    entry.projection.deactivate();
                }
                entry.resync_epoch = entry.resync_epoch.wrapping_add(1);
                entry.staged.clear();
                entry.staged_bytes = 0;
                entry.fragments.clear();
                mark_session_unready(entry);
            }
        }
        for (bridge_id, subscription) in retired_conversations {
            if let Some(command) = self.release_command(
                &bridge_id,
                AGENT_CHANNEL,
                AGENT_UNSUBSCRIBE_CONVERSATION_METHOD,
                &subscription,
            ) {
                releases.push(command);
            }
        }
        let controller_subscription = self
            .workspaces
            .as_ref()
            .and_then(|cache| {
                cache
                    .enum_bridges
                    .values()
                    .find(|bridge| bridge.bridge_id == bridge_id)
                    .map(|bridge| bridge.controller_subscription.clone())
            })
            .flatten();
        let mut cleared_workspace: Option<String> = None;
        if let Some(cache) = self.workspaces.as_mut() {
            // 缺口前的行进入隔离集：只有其它桥的确认视图覆盖、或随后同范围
            // 完整新快照证明其已不存在时才解除（不凭「曾有行」放行）。
            let broken: Vec<(TaskRow, Option<String>)> = cache
                .enum_bridges
                .values()
                .find(|bridge| bridge.bridge_id == bridge_id)
                .map(|bridge| {
                    let epoch = bridge.controller_epoch.clone();
                    bridge
                        .view_rows
                        .iter()
                        .cloned()
                        .map(|row| (row, epoch.clone()))
                        .collect()
                })
                .unwrap_or_default();
            for (row, epoch) in broken {
                cache
                    .quarantined_rows
                    .entry((row.workspace_path.clone(), row.task_id.clone()))
                    .or_insert(QuarantinedRow { row, epoch });
            }
            if let Some(bridge) = cache
                .enum_bridges
                .values_mut()
                .find(|bridge| bridge.bridge_id == bridge_id)
            {
                cleared_workspace = Some(bridge.workspace_path.clone());
                bridge.snapshot_seen = false;
                bridge.controller_epoch = None;
                bridge.controller_cursor = None;
                bridge.view_rows.clear();
                bridge.subscribed = false;
                if let Some(id) = bridge.controller_subscription.take() {
                    bridge.retire_controller_subscription(&id);
                }
                bridge.controller_attempt = bridge.controller_attempt.wrapping_add(1).max(1);
                bridge.controller_subscribing = false;
                bridge.staged_controller.clear();
                bridge.staged_controller_bytes = 0;
                bridge.controller_staging_overflow = false;
                // 缺口是确定性失败：重试预算重置（下一次读立即重订阅）。
                bridge.snapshot_misses = 0;
                bridge.next_subscribe_at = None;
            }
            if cleared_workspace.is_some() {
                // 旧视图中的同一行不能证明同范围新快照已恢复，隔离留待新快照或列表清理。
                cache.rows.clear();
                for row in cache.all_rows() {
                    cache
                        .rows
                        .entry((row.workspace_path.clone(), row.task_id.clone()))
                        .or_insert(row);
                }
            }
        }
        if cleared_workspace.is_some() {
            if let Some(subscription) = controller_subscription {
                if let Some(command) = self.release_command(
                    bridge_id,
                    WINDOW_CONTROLLER_CHANNEL,
                    CONTROLLER_UNSUBSCRIBE_METHOD,
                    &subscription,
                ) {
                    releases.push(command);
                }
            }
            self.enum_notify.notify_waiters();
        }
    }
}

/// 后台 TTL 监视：把到期的未完成重组标记为「索引不可证」，促使下一次读重新订阅。
///
/// 只做状态标记（不 await 网络），因此不会与事件泵抢锁；`next_expiry_ms()`
/// 无组装时挂起到下一次轮询，空转成本可忽略。
async fn recover_controller_index(shared: &Shared, setup: &AsyncMutex<()>, generation: u64) {
    let _setup = setup.lock().await;
    let _ = shared.load_tasks(generation).await;
}

/// 后台 TTL 监视：把到期的未完成重组标记为「索引不可证」，促使下一次读重新订阅。
///
/// 只做状态标记（不 await 网络），因此不会与事件泵抢锁；`next_expiry_ms()`
/// 无组装时挂起到下一次轮询，空转成本可忽略。
///
/// **M1**：入口持 `Weak<Shared>`/`Weak<AsyncMutex<()>>`。管理器被销毁后升级失败，
/// 任务在第一轮轮询（≤250ms）即退出并释放自身——不再永久持有实例。
fn spawn_assembly_ttl_watch(
    shared: std::sync::Weak<Shared>,
    setup: std::sync::Weak<AsyncMutex<()>>,
) {
    tokio::spawn(async move {
        loop {
            // **M1（生命周期）**：只在读取/更新状态时短暂升级；sleep 期间必须
            // 不持强引用，否则 `BridgeManager::drop` 后本任务会把 `Arc<Shared>`
            // （连同状态锁与命令 sender）拖到下一次醒来，与「销毁后 ≤250ms
            // 退出」的合同不符。
            let sleep_for = {
                let Some(shared) = shared.upgrade() else {
                    return;
                };
                let inner = lock(&shared.state);
                let earliest = inner
                    .bridges
                    .values()
                    .filter_map(|bridge| {
                        // 组装时间戳来自该桥自己的 `started` 单调时钟。
                        let elapsed =
                            u64::try_from(bridge.started.elapsed().as_millis()).unwrap_or(u64::MAX);
                        bridge
                            .assembler
                            .next_expiry_ms()
                            .map(|at| at.saturating_sub(elapsed))
                    })
                    .min();
                match earliest {
                    Some(remaining) => {
                        Duration::from_millis(remaining).max(Duration::from_millis(5))
                    }
                    None => Duration::from_millis(250),
                }
            };
            tokio::time::sleep(sleep_for).await;
            // 醒后重新升级：管理器已销毁 → 立即退出（≤250ms 上界）。
            let resubscribe_generation: Option<u64> = {
                let Some(shared) = shared.upgrade() else {
                    return;
                };
                let mut inner = lock(&shared.state);
                let mut expired: Vec<String> = Vec::new();
                for (bridge_id, bridge) in inner.bridges.iter_mut() {
                    let now =
                        u64::try_from(bridge.started.elapsed().as_millis()).unwrap_or(u64::MAX);
                    // 到期即整条消息不可恢复：与 `accept` 的 TTL 语义一致。
                    if bridge.assembler.expire_due(now) {
                        expired.push(bridge_id.clone());
                    }
                }
                let mut resubscribe_generation: Option<u64> = None;
                for bridge_id in expired {
                    // 到期即整条消息不可恢复：与 `accept` 的 TTL 语义一致——旧订阅的
                    // 后续帧仍可能带着同一 messageSeq 的残余分片，必须重新订阅取新快照。
                    let mut releases = Vec::new();
                    inner.mark_bridge_unready_with(&bridge_id, &mut releases, true);
                    for release in releases {
                        let _ = shared.commands.try_send(release);
                    }
                    resubscribe_generation = Some(inner.generation);
                }
                resubscribe_generation
            };
            if let Some(generation) = resubscribe_generation {
                // 恢复是真实工作，允许在其等待期间持强引用；管理器已销毁则不启动。
                let (Some(shared), Some(setup)) = (shared.upgrade(), setup.upgrade()) else {
                    return;
                };
                // 与 bind 使用同一串行入口，等待期间可能已有其他调用完成恢复。
                recover_controller_index(&shared, &setup, generation).await;
            }
        }
    });
}

/// 在途 controller 订阅 attempt 的取消守卫。
///
/// 只有「调用方 future 被丢弃」这一种路径需要它：正常成功/失败都在
/// `load_tasks` 内显式 `disarm`，之后 Drop 是空操作。
///
/// **M1（生命周期）**：这里不再用 `std::mem::forget(inflight)`。`forget` 会让
/// 守卫持有的 `Arc<Mutex<Inner>>` 与两个 `String` 永不释放——每次成功订阅泄漏
/// 一份，长连接下无界增长。改成 `armed` 标志：正常路径置 `false` 后正常 drop，
/// 字段全部释放；只有调用方被取消时才进入 Drop 的状态复位分支。
struct InflightControllerAttempt {
    state: Arc<Mutex<Inner>>,
    generation: u64,
    workspace_key: String,
    bridge_id: String,
    attempt: u64,
    /// `false` = 本次 attempt 已在 `load_tasks` 内显式收敛，Drop 不再改状态。
    armed: bool,
}

impl InflightControllerAttempt {
    /// 显式收敛后解除守卫：Drop 仍会执行，但只释放字段、不改状态。
    fn disarm(mut self) {
        self.armed = false;
    }
}

impl Drop for InflightControllerAttempt {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut inner = lock(&self.state);
        if inner.generation != self.generation {
            return;
        }
        let Some(cache) = inner
            .workspaces
            .as_mut()
            .filter(|cache| cache.generation == self.generation)
        else {
            return;
        };
        let Some(bridge) = cache
            .enum_bridges
            .get_mut(&self.workspace_key)
            .filter(|bridge| bridge.bridge_id == self.bridge_id)
        else {
            return;
        };
        // 调用方取消 = 本次 attempt 的结果未知：宿主可能已安装订阅，因此旧
        // subscriptionId 无从得知（只能靠迟到 ACK 的定向回收）。这里只复位在途位，
        // **不进退避**：取消是零等待的本地事件，紧随其后的重试必须立即可以发起。
        if bridge.controller_subscribing && bridge.controller_attempt == self.attempt {
            bridge.controller_subscribing = false;
            bridge.staged_controller.clear();
            bridge.staged_controller_bytes = 0;
            bridge.controller_staging_overflow = false;
            bridge.controller_invalid = false;
            bridge.next_subscribe_at = None;
        }
    }
}

/// controller 重订阅退避：`base * 2^(misses-1)`（与会话重同步同构）。
fn controller_backoff(base: Duration, misses: u32) -> Duration {
    base.saturating_mul(1u32 << misses.saturating_sub(1).min(8))
}

/// ACK 前暂存 / 已激活直通（应用级分片重组成功后也走这里）。
///
/// 返回 `true` = 本帧已进入投影（schema 解析成功）；暂存/异订阅不产生证据。
fn stage_or_apply(
    entry: &mut SessionEntry,
    frame: Value,
    subscription: String,
    observers: &mut Observers<'_>,
) -> bool {
    match entry.projection.subscription_id().map(str::to_owned) {
        None => {
            let frame_bytes = serde_json::to_vec(&frame).map(|bytes| bytes.len());
            let frame_bytes = match frame_bytes {
                Ok(bytes) => bytes,
                Err(_) => {
                    entry.stats.frames_rejected = entry.stats.frames_rejected.saturating_add(1);
                    mark_session_unready(entry);
                    return false;
                }
            };
            if entry.staged.len() >= MAX_STAGED_CONVERSATION_FRAMES
                || entry.staged_bytes.saturating_add(frame_bytes) > entry.staged_budget
            {
                // 条数/字节双预算：超限即拒收并置不新鲜（绝不无界增长）。
                entry.stats.frames_rejected = entry.stats.frames_rejected.saturating_add(1);
                mark_session_unready(entry);
                return false;
            }
            entry.staged_bytes = entry.staged_bytes.saturating_add(frame_bytes);
            entry.staged.push(StagedFrame {
                subscription_id: subscription,
                frame,
            });
            false
        }
        Some(bound) if bound == subscription => apply_frame(entry, frame, observers),
        // 旧 subscriptionId（换代/重订阅后迟到）：零应用。
        Some(_) => false,
    }
}

/// ACK 到达后的本地 barrier 放行：只交付匹配 subscriptionId 的暂存帧。
///
/// 帧观察器对（T3 接口形状 + P1-3 schema 形状骨架）：两者都是 `Inner` 的兄弟字段，
/// 调用点在 `&mut Inner` 上拆字段借用后打包传入（一次 `&mut` 不能同时借两个字段）。
struct Observers<'a> {
    interface: &'a mut ZcodeInterfaceEvidence,
    schema: &'a mut SchemaShape,
}

/// 返回 `true` = 至少一帧 schema 解析成功并进入投影（供宿主证据置位）。
fn activate_and_flush(
    entry: &mut SessionEntry,
    subscription: &str,
    observers: &mut Observers<'_>,
) -> bool {
    entry.projection.activate(subscription);
    let staged = std::mem::take(&mut entry.staged);
    entry.staged_bytes = 0;
    let mut applied = false;
    for item in staged {
        if item.subscription_id != subscription {
            continue;
        }
        if apply_frame(entry, item.frame, observers) {
            entry.stats.staged_delivered = entry.stats.staged_delivered.saturating_add(1);
            applied = true;
        }
    }
    applied
}

/// 应用一帧；缺口/未知 schema 时标记重同步（stale/异会话只丢弃）。
fn apply_frame(entry: &mut SessionEntry, frame: Value, observers: &mut Observers<'_>) -> bool {
    let before = entry.projection.applied_frames();
    match entry
        .projection
        .apply(entry.target.bridge_generation(), frame.clone())
    {
        Ok(()) if entry.projection.applied_frames() > before => {
            // 只有投影实际接纳并推进的帧才能成为能力和确认的证据。
            observers.interface.observe_conversation_frame(&frame);
            if let Some(snapshot) = frame
                .get("payload")
                .filter(|payload| payload.get("kind").and_then(Value::as_str) == Some("snapshot"))
                .and_then(|payload| payload.get("snapshot"))
            {
                observers.schema.observe_snapshot(snapshot);
            }
            entry.log_fingerprint =
                advance_log_fingerprint(entry.log_fingerprint.as_deref(), &frame);
            true
        }
        Ok(()) => false,
        Err(error) => {
            if error.is(codes::NOT_READY) || error.is(codes::UNSUPPORTED_PROTOCOL) {
                mark_session_unready(entry);
            }
            false
        }
    }
}

fn mark_session_unready(entry: &mut SessionEntry) {
    entry.needs_resync = true;
    entry.projection.set_ready(false);
}

/// 从一条会话帧推进日志头指纹（T5；spec R4「新用户消息可见」的观察面）。
///
/// 语义：会话日志的头位置由 `(logEpoch, seq)` 标识——新消息（含 send 回显的
/// 用户消息）追加即前进。快照整体替换两个键；`state.updated` patch 通常只带
/// `seq`（沿用旧 epoch）；两者皆缺（pending/control/config 等其他字段的变化）
/// 指纹不变。合成规则：
/// - 无完整 (epoch, seq) 对（从未见过快照或字段缺席）→ `None`：无指纹证据，
///   send 确认保守不升级（绝不用半个指纹伪造「变化」）；
/// - 指纹是 id 形状的 `"{epoch}:{seq}"`，不含任何正文。
fn advance_log_fingerprint(previous: Option<&str>, frame: &Value) -> Option<String> {
    let Some(payload) = frame.get("payload") else {
        return previous.map(str::to_owned);
    };
    // 本帧暴露的 (epoch, seq) 片段：快照整体替换、patch 逐个喂入。
    let mut epoch: Option<String> = None;
    let mut seq: Option<u64> = None;
    let mut touched = false;
    let mut feed = |object: &Value| {
        if let Some(value) = object.get("logEpoch").and_then(Value::as_str) {
            epoch = Some(value.to_owned());
            touched = true;
        }
        if let Some(value) = object.get("seq").and_then(Value::as_u64) {
            seq = Some(value);
            touched = true;
        }
    };
    match payload.get("kind").and_then(Value::as_str) {
        Some("snapshot") => {
            if let Some(snapshot) = payload.get("snapshot") {
                feed(snapshot);
            }
        }
        Some("deltas") => {
            for patch in payload
                .get("deltas")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if patch.get("op").and_then(Value::as_str) == Some("state.updated") {
                    if let Some(patch) = patch.get("patch") {
                        feed(patch);
                    }
                }
            }
        }
        // 其他 payload（controller 帧等）：与会话日志无关，指纹不变。
        _ => return previous.map(str::to_owned),
    }
    if !touched {
        return previous.map(str::to_owned);
    }
    // 本帧缺的半边沿用旧指纹的对应半边（patch 通常只前进 seq）。
    let (previous_epoch, previous_seq) = previous
        .and_then(|value| value.rsplit_once(':'))
        .map(|(epoch, seq)| (Some(epoch.to_owned()), seq.parse::<u64>().ok()))
        .unwrap_or((None, None));
    match (epoch.or(previous_epoch), seq.or(previous_seq)) {
        (Some(epoch), Some(seq)) => Some(format!("{epoch}:{seq}")),
        // 缺任一半：无可用指纹证据（保守方向——send 确认等完整对）。
        _ => None,
    }
}

fn parse_workspace_entry(value: &Value) -> Option<WorkspaceEntry> {
    let object = value.as_object()?;
    let workspace_path = object
        .get("workspacePath")?
        .as_str()
        .filter(|value| !value.is_empty())?;
    let workspace_identity = object
        .get("workspaceIdentity")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let workspace_key = workspace_identity
        .clone()
        .unwrap_or_else(|| workspace_path.to_owned());
    Some(WorkspaceEntry {
        workspace_path: workspace_path.to_owned(),
        workspace_identity,
        workspace_key,
    })
}

fn parse_task_row(value: &Value) -> Option<TaskRow> {
    let object = value.as_object()?;
    let row = parse_task_address(object.get("address")?)?;
    // 官方固定 SHA 的 row 是 strict：外层 membership/sourceAvailability/
    // liveStatus 必须存在且形状正确；未知 membership 键拒绝。
    let membership = object.get("membership")?.as_object()?;
    for key in ["pinned", "archived", "active"] {
        membership.get(key)?.as_bool()?;
    }
    if membership
        .keys()
        .any(|key| !["pinned", "archived", "active"].contains(&key.as_str()))
    {
        return None;
    }
    object.get("sourceAvailability")?.as_str()?;
    object.get("liveStatus")?.as_str()?;
    let meta = object.get("meta")?.as_object()?;
    let nonempty = |key: &str| {
        meta.get(key)?
            .as_str()
            .filter(|value| !value.trim().is_empty())
    };
    if nonempty("taskId")? != row.task_id || nonempty("workspacePath")? != row.workspace_path {
        return None;
    }
    nonempty("traceId")?;
    meta.get("title")?.as_str()?;
    let identity = match meta.get("workspaceIdentity") {
        None => None,
        Some(value) => Some(value.as_str().filter(|value| !value.trim().is_empty())?),
    };
    if identity != row.workspace_identity.as_deref() {
        return None;
    }
    for key in ["createdAt", "updatedAt"] {
        meta.get(key)?
            .as_u64()
            .filter(|value| *value <= 9_007_199_254_740_991)?;
    }
    if ![
        "default",
        "yolo",
        "guarded",
        "plan",
        "edit",
        "acceptEdits",
        "auto",
        "dontAsk",
        "bypassPermissions",
        "autoEdit",
        "build",
    ]
    .contains(&meta.get("mode")?.as_str()?)
    {
        return None;
    }
    Some(row)
}

fn parse_task_address(value: &Value) -> Option<TaskRow> {
    let address = value.as_object()?;
    if address.keys().any(|key| {
        ![
            "workspacePath",
            "taskId",
            "workspaceIdentity",
            "sourceServerId",
            "remoteSessionId",
        ]
        .contains(&key.as_str())
    }) {
        return None;
    }
    let workspace_path = address
        .get("workspacePath")?
        .as_str()
        .filter(|value| !value.trim().is_empty())?;
    let task_id = address
        .get("taskId")?
        .as_str()
        .filter(|value| !value.trim().is_empty())?;
    let optional_nonempty = |key: &str| -> Option<Option<String>> {
        match address.get(key) {
            None => Some(None),
            Some(value) => Some(Some(
                value
                    .as_str()
                    .filter(|value| !value.trim().is_empty())?
                    .to_owned(),
            )),
        }
    };
    let workspace_identity = optional_nonempty("workspaceIdentity")?;
    let source_server_id = optional_nonempty("sourceServerId")?;
    let remote_session_id = optional_nonempty("remoteSessionId")?;
    if remote_session_id.is_some() && workspace_identity.is_none() {
        return None;
    }
    Some(TaskRow {
        workspace_path: workspace_path.to_owned(),
        task_id: task_id.to_owned(),
        workspace_identity,
        source_server_id,
        remote_session_id,
    })
}

/// **C01**：writer 的 `ZResult<()>` → 三态写出事实（不能把「可能已写」当已写）。
/// **C-2**：writer 的「接纳事实 + 连接结果」→ 三态写出事实。
///
/// `accepted == false` 发生在调用 socket sink 之前（编码/就绪/资格/代际），
/// 可确证零写；`accepted == true` 后任何 Err 都只能是未知（可能已写）。
fn write_fact_for(accepted: bool, result: &ZResult<()>) -> super::types::WriteFact {
    if !accepted {
        super::types::WriteFact::NotWritten
    } else if result.is_ok() {
        super::types::WriteFact::Written
    } else {
        super::types::WriteFact::Unknown
    }
}

/// 出站 actor：全部 seq/messageSeq 分配与 socket 写入的唯一串行点。
///
/// **M1**：只持 `Weak<Shared>`——任务存活期间每轮从 `Weak` 升级，管理器销毁后
/// （sender 通道关闭）命令流结束，升级也失败，任务随即退出。这样 actor 与 TTL
/// watcher 都不会把 `Arc<Shared>` 永久挂在后台任务里（否则 manager 一旦 `drop`，
/// 状态锁、relay 句柄与命令通道全部泄漏）。
async fn run_actor(shared: std::sync::Weak<Shared>, mut commands: mpsc::Receiver<Command>) {
    let mut counters: HashMap<String, SeqCounters> = HashMap::new();
    while let Some(command) = commands.recv().await {
        let Some(shared) = shared.upgrade() else {
            // 管理器已销毁：把尚未结算的命令以 offline 结清后退出。
            if let Command::SendRpc { reply, .. } = command {
                let _ = reply.send((
                    super::types::WriteFact::NotWritten,
                    Err(ZcodeError::offline()),
                ));
            }
            continue;
        };
        match command {
            Command::SendRpc {
                bridge_id,
                id,
                channel,
                method,
                args,
                guard,
                reply,
            } => {
                // 调用方已超时且命令尚未执行：不让过期订阅迟到写出。
                if reply.is_closed() {
                    continue;
                }
                // 就绪闸在 actor 内、真正写帧前复核：`call` 的预检之后若发生
                // 并发缺口，这里必须以 `not_ready` 收口且零写（quality I-4）。
                //
                // 所有依赖会话投影的 RPC 都在实际 writer 前复核，恢复用无守卫帧除外。
                // 写出事实：确证未写 / 已写 / 未知（不得用 bool 把后两者混为一谈）。
                let (fact, result) = match &guard {
                    Some(guard) => {
                        // 复核 + 编码 + relay 入队 + 序号前移全在同一临界区（无 await）。
                        let submitted = {
                            let mut inner = lock(&shared.state);
                            if !guard_permits_write(&inner, guard) {
                                Err(ZcodeError::of(codes::NOT_READY))
                            } else {
                                submit_rpc_frame_locked(
                                    &shared, &mut inner, &counters, &bridge_id, id, &channel,
                                    &method, args, guard,
                                )
                            }
                        };
                        match submitted {
                            Err(error) => (super::types::WriteFact::NotWritten, Err(error)),
                            Ok((next, writer)) => {
                                // 同一 actor 串行等待真实 writer，普通帧也不能越过这个结果。
                                let receipt = writer.await.unwrap_or_else(|_| WriteReceipt {
                                    // 回执通道断了：接纳事实无法证明，按未知保守结算。
                                    accepted: true,
                                    result: Err(ZcodeError::offline()),
                                });
                                let fact = receipt.write_fact();
                                if fact != super::types::WriteFact::NotWritten {
                                    // 写出未知也占号，不得复用可能已写的序号。
                                    counters.insert(bridge_id.clone(), next);
                                }
                                (fact, receipt.result)
                            }
                        }
                    }
                    None => {
                        let (accepted, result) = send_rpc_frame(
                            &shared,
                            &mut counters,
                            &bridge_id,
                            id,
                            &channel,
                            &method,
                            args,
                        )
                        .await;
                        (write_fact_for(accepted, &result), result)
                    }
                };
                let _ = reply.send((fact, result));
            }
            Command::SendRpcNowait {
                bridge_id,
                relay_generation,
                identity,
                id,
                channel,
                method,
                args,
            } => {
                // 读面生命周期帧：无 waiter、失败静默（退订是尽力而为）。
                // identity 随命令携带：invalidate 已清空 bridges，仍须发出退订帧。
                let _ = emit_rpc_frame(
                    &shared,
                    &mut counters,
                    &bridge_id,
                    &identity,
                    relay_generation,
                    id,
                    &channel,
                    &method,
                    args,
                )
                .await;
            }
            Command::SendListen {
                bridge_id,
                id,
                channel,
                event,
                arg,
                reply,
            } => {
                let (_, result) = send_listen_frame(
                    &shared,
                    &mut counters,
                    &bridge_id,
                    id,
                    &channel,
                    &event,
                    arg,
                )
                .await;
                let _ = reply.send(result);
            }
            Command::SendFrame {
                payload,
                expected_generation,
                reply,
            } => {
                let result = match expected_generation {
                    Some(generation) => {
                        shared
                            .relay
                            .send_data_with_expected_generation(payload, generation)
                            .await
                    }
                    None => shared.relay.send_data(payload).await,
                };
                if let Some(reply) = reply {
                    let _ = reply.send(result);
                }
            }
            Command::Reset => counters.clear(),
            Command::Retire { bridge_id } => {
                counters.remove(&bridge_id);
            }
        }
    }
}

/// **C01 / R04**：在**已持桥状态锁**时完成「编码 + relay 入队 + 序号前移」。
///
/// 三段必须在同一临界区里一次做完：
/// - 入站增量（`handle_data`）用同一把锁，因此入队之后到达的漂移不可能改已提交帧；
/// - 序号只在**确认入队成功后**前移，`try_send` 失败（队列满/未配对）不消耗序号，
///   否则恢复容量后首帧会跳号（第 3 轮 review Major）。
#[allow(clippy::too_many_arguments)]
fn submit_rpc_frame_locked(
    shared: &Arc<Shared>,
    inner: &mut Inner,
    counters: &HashMap<String, SeqCounters>,
    bridge_id: &str,
    id: u32,
    channel: &str,
    method: &str,
    args: Vec<Value>,
    guard: &RpcGuard,
) -> ZResult<(SeqCounters, oneshot::Receiver<WriteReceipt>)> {
    let (identity, relay_generation) = inner
        .bridges
        .get(bridge_id)
        .map(|bridge| (bridge.identity.clone(), bridge.relay_generation))
        .ok_or_else(stale)?;
    let bytes = encode_call(id, channel, method, args)?;
    let next = counters.get(bridge_id).copied().unwrap_or_default();
    let seq = next.seq.saturating_add(1);
    let message_seq = next.message_seq.saturating_add(1);
    let frame = encode_frame(&identity, seq, message_seq, &bytes)?;
    // **C-2**：把「最后资格复核」+「首次接纳」交给同一个提交对象。writer 在
    // readiness 之后调用它：桥状态锁存活期间完成 relay 代际复核与 `start_send`
    // （桥锁 → relay 锁，无跨锁 await），同代 invalidate / 订阅刷新无法插进中间。
    let qualification: std::sync::Arc<dyn WriteQualification> =
        std::sync::Arc::new(BridgeWriteQualification {
            shared: shared.clone(),
            relay: shared.relay.clone(),
            guard: guard.clone(),
            // 调用发起时的失效请求代次：之后任何 invalidate（即使仍阻塞在桥锁上）
            // 都会让最后复核拒绝本帧。
            invalidate_epoch: guard.invalidate_epoch,
            #[cfg(test)]
            hook: shared.take_write_qualification_hook(),
        });
    let writer = shared
        .relay
        .enqueue_qualified_data(relay_generation, frame, qualification)?;
    Ok((SeqCounters { seq, message_seq }, writer))
}

/// **C-2**：桥级写资格提交。
///
/// `qualify` 在**桥状态锁存活期间**调用 `accept`：accept 内部取 relay 状态锁
/// 复核代际/配对并同步 `start_send`（既有锁序：桥状态锁 → relay 状态锁）。
/// 因此同代 `invalidate` / 订阅刷新 / 回合漂移不可能落在「最后复核通过」与
/// 「首次接纳」之间——它们要么在复核前生效（拒绝），要么在接纳后生效。
struct BridgeWriteQualification {
    shared: Arc<Shared>,
    relay: Arc<dyn RelaySink>,
    guard: RpcGuard,
    /// 提交对象创建时的失效请求代次（`invalidate()` 在取锁前先 +1）。
    invalidate_epoch: u64,
    /// **C-2 测试缝**：最后复核通过后、`start_send` 前执行（生产恒 `None`）。
    #[cfg(test)]
    hook: Option<WriteQualificationHook>,
}

impl WriteQualification for BridgeWriteQualification {
    fn qualify(&self, accept: &mut AcceptWriteFn<'_>) -> QualificationOutcome {
        // **第 6 轮复审 Blocker 1**：入站帧可能已交给事件泵但 Hub 尚未应用，
        // 此时投影不含该增量 —— 读它得到的「队列仍完整」不可信，必须拒发。
        if self.relay.has_unapplied_inbound() {
            return QualificationOutcome::Refused("inbound_not_applied");
        }
        let inner = lock(&self.shared.state);
        // **C01**：同一资格判据（代际 + 队列身份 + stop 回合 / send 空闲）在真正
        // 写 socket 前再核一次；命令层/actor 预检之后到达的漂移不得穿透。
        if !guard_permits_write(&inner, &self.guard) {
            return QualificationOutcome::Refused("write_eligibility_changed");
        }
        #[cfg(test)]
        if let Some(hook) = self.hook.as_ref() {
            // 在桥锁存活期间触发「失效请求」（invalidate 的第一步）。请求会
            // 在原子代次上先行、随后阻塞在本锁上；下面的最后复核必须看见它。
            hook();
        }
        // **最后一道**：失效请求已发生（原子先行）→ 本帧不得接纳。
        if self
            .shared
            .invalidate_epoch
            .load(std::sync::atomic::Ordering::SeqCst)
            != self.invalidate_epoch
        {
            return QualificationOutcome::Refused("invalidation_requested");
        }
        // 桥状态 guard 必须存活到 accept 返回：accept = relay 锁复核 + start_send。
        match accept() {
            Ok(()) => QualificationOutcome::Committed(Ok(())),
            Err(error) => QualificationOutcome::Committed(Err(error)),
        }
    }
}

async fn send_rpc_frame(
    shared: &Shared,
    counters: &mut HashMap<String, SeqCounters>,
    bridge_id: &str,
    id: u32,
    channel: &str,
    method: &str,
    args: Vec<Value>,
) -> (bool, ZResult<()>) {
    let identity_and_generation = {
        let inner = lock(&shared.state);
        inner
            .bridges
            .get(bridge_id)
            .map(|bridge| (bridge.identity.clone(), bridge.relay_generation))
    };
    let (identity, relay_generation) = match identity_and_generation {
        Some(pair) => pair,
        None => return (false, Err(stale())),
    };
    emit_rpc_frame(
        shared,
        counters,
        bridge_id,
        &identity,
        relay_generation,
        id,
        channel,
        method,
        args,
    )
    .await
}

/// 用显式身份发一条 RPC 帧（退订路径：桥可能已被代际清理）。
#[allow(clippy::too_many_arguments)]
async fn emit_rpc_frame(
    shared: &Shared,
    counters: &mut HashMap<String, SeqCounters>,
    bridge_id: &str,
    identity: &RpcIdentity,
    relay_generation: Option<u64>,
    id: u32,
    channel: &str,
    method: &str,
    args: Vec<Value>,
) -> (bool, ZResult<()>) {
    let bytes = match encode_call(id, channel, method, args) {
        Ok(bytes) => bytes,
        // 编码失败发生在任何 socket 之前：确证零写。
        Err(error) => return (false, Err(error)),
    };
    emit_sequenced_frame(
        shared,
        counters,
        bridge_id,
        identity,
        relay_generation,
        &bytes,
    )
    .await
}

async fn send_listen_frame(
    shared: &Shared,
    counters: &mut HashMap<String, SeqCounters>,
    bridge_id: &str,
    id: u32,
    channel: &str,
    event: &str,
    arg: Value,
) -> (bool, ZResult<()>) {
    let identity_and_generation = {
        let inner = lock(&shared.state);
        inner
            .bridges
            .get(bridge_id)
            .map(|bridge| (bridge.identity.clone(), bridge.relay_generation))
    };
    let (identity, relay_generation) = match identity_and_generation {
        Some(pair) => pair,
        None => return (false, Err(stale())),
    };
    let bytes = match encode_listen(id, channel, event, arg) {
        Ok(bytes) => bytes,
        Err(error) => return (false, Err(error)),
    };
    emit_sequenced_frame(
        shared,
        counters,
        bridge_id,
        &identity,
        relay_generation,
        &bytes,
    )
    .await
}

async fn emit_sequenced_frame(
    shared: &Shared,
    counters: &mut HashMap<String, SeqCounters>,
    bridge_id: &str,
    identity: &RpcIdentity,
    relay_generation: Option<u64>,
    bytes: &[u8],
) -> (bool, ZResult<()>) {
    let current = counters.get(bridge_id).copied().unwrap_or_default();
    let next = SeqCounters {
        seq: current.seq.saturating_add(1),
        message_seq: current.message_seq.saturating_add(1),
    };
    let frame = match encode_frame(identity, next.seq, next.message_seq, bytes) {
        Ok(frame) => frame,
        Err(error) => return (false, Err(error)),
    };
    let (accepted, result) = shared
        .relay
        .send_sequenced_data(frame, relay_generation)
        .await;
    if accepted {
        counters.insert(bridge_id.to_owned(), next);
    }
    (accepted, result)
}

#[cfg(test)]
mod tests {
    include!("bridge_resync_binding_tests.rs");
    include!("bridge_c01_gap_ack_tests.rs");

    use super::*;
    use std::collections::{HashMap, HashSet};
    use std::sync::Mutex as StdMutex;
    use std::sync::Weak;

    use futures::future::BoxFuture;
    use serde_json::json;

    use crate::services::zcode_control::codec::{
        crc32_hex, encode_frame, RpcIdentity, RESPONSE_TYPE_EVENT_FIRE,
        RESPONSE_TYPE_PROMISE_SUCCESS,
    };
    use crate::services::zcode_control::command::AGENT_SEND_COMMAND_METHOD;
    use crate::services::zcode_control::projection::CONVERSATION_TOPIC_PREFIX;
    use crate::services::zcode_control::types::{CapabilityPolicy, CapabilityView};

    const SESSION_A: &str = "sess_0f9a1c0d-0000-4000-8000-000000000001";
    const SESSION_B: &str = "sess_0f9a1c0d-0000-4000-8000-000000000002";
    const SESSION_HEX: &str = "session_0123456789abcdef0123456789abcdef";
    const WS_A: &str = "/tmp/synthetic-workspace-a";
    const WS_B: &str = "/tmp/synthetic-workspace-b";

    // -----------------------------------------------------------------------
    // 最小 wire 序列化 / 反序列化（只供 fake 服务端构造入站 Channel 消息）
    // -----------------------------------------------------------------------

    fn write_vql(out: &mut Vec<u8>, value: u32) {
        if value == 0 {
            out.push(0);
            return;
        }
        let mut v = value;
        loop {
            let mut byte = (v & 0x7f) as u8;
            v >>= 7;
            if v > 0 {
                byte |= 0x80;
            }
            out.push(byte);
            if v == 0 {
                return;
            }
        }
    }

    /// **C01 / R04（review Blocker 1）**：真正的写帧点必须能挡住「命令层复核
    /// 通过之后才到达」的队列漂移。
    ///
    /// 端到端覆盖这条窗口需要活 socket，因此这里直接驱动生产路径使用的同一份
    /// `guard_permits_write`：先证明完整投影放行，再把同一会话的投影改成残损，
    /// 断言守卫转为拒绝（`send_rpc_frame` 之前的那道判定）。
    #[test]
    fn c01_write_guard_blocks_drift_arriving_after_command_layer_review() {
        let target = BoundTarget {
            session_id: "sess_c01_guard".to_owned(),
            workspace_path: "/synthetic/c01".to_owned(),
            workspace_identity: None,
            workspace_key: "/synthetic/c01".to_owned(),
            generation: 7,
            bridge_generation: None,
            binding_lease: Some("bridge-x".to_owned()),
        };
        let mut entry =
            SessionEntry::new(target.clone(), "bridge-x".to_owned(), 64 * 1024, 64 * 1024);
        entry.projection.activate("sub-c01");
        // 完整投影：队列一条、自动排水开启。
        let complete = json!({
            "topic": format!("{CONVERSATION_TOPIC_PREFIX}{}", target.session_id),
            "subscriptionId": "sub-c01",
            "toSeq": 1,
            "payload": {
                "kind": "snapshot",
                "snapshot": {
                    "protocolVersion": 1,
                    "sessionId": target.session_id,
                    "logEpoch": "c01-epoch",
                    "seq": 1,
                    "revision": 4,
                    "control": {"activeWorks": []},
                    "pendingInteractions": [],
                    // `matches` 需要可判定的处置模式；startNow = 不要求 heldQueue。
                    "inputRouting": {"mode": "startNow"},
                    "queue": {"items": [{
                        "queueItemId": "queue_a",
                        "text": "queued a",
                        "kind": "sendText",
                        "order": {"queuePosition": 0},
                        "dispatch": {"state": "queued"}
                    }], "autoDrain": true}
                }
            }
        });
        entry
            .projection
            .apply(7, complete)
            .expect("完整快照必须被应用");

        let expectation = super::super::local_queue::types::PriorityQueueExpectation {
            known: true,
            item_ids: vec!["queue_a".to_owned()],
            held: None,
        };
        let guard = RpcGuard {
            session_id: target.session_id.clone(),
            generation: target.bridge_generation(),
            target: target.clone(),
            bridge_id: entry.bridge_id.clone(),
            queue_expectation: Some(Box::new(expectation)),
            eligibility: Default::default(),
            invalidate_epoch: 0,
        };

        // 守卫按公开代际比较；这里让两者一致，确保唯一变量是队列完整性。
        let mut inner = Inner {
            generation: target.generation,
            listing_epoch: 1,
            bridges: HashMap::new(),
            sessions: HashMap::new(),
            workspaces: Some(WorkspaceCache {
                generation: target.bridge_generation(),
                listing_epoch: 1,
                entries: vec![WorkspaceEntry {
                    workspace_path: target.workspace_path.clone(),
                    workspace_identity: target.workspace_identity.clone(),
                    workspace_key: target.workspace_key.clone(),
                }],
                active_key: Some(target.workspace_key.clone()),
                enum_bridges: BTreeMap::from([(
                    target.workspace_key.clone(),
                    EnumBridge {
                        bridge_id: "enum-c01".to_owned(),
                        workspace_path: target.workspace_path.clone(),
                        controller_subscription: Some("controller-c01".to_owned()),
                        controller_epoch: Some("c01-fixture-epoch".to_owned()),
                        controller_cursor: Some(0),
                        controller_subscribing: false,
                        controller_invalid: false,
                        controller_attempt: 1,
                        retired_controller_subscriptions: Default::default(),
                        retired_controller_bytes: 0,
                        retired_controller_budget: 64 * 1024,
                        retired_controller_exhausted: false,
                        staged_controller: Vec::new(),
                        staged_controller_bytes: 0,
                        staged_controller_budget: 64 * 1024,
                        controller_staging_overflow: false,
                        subscribed: true,
                        snapshot_seen: true,
                        seen_workspace_paths: Default::default(),
                        seen_workspace_paths_overflow: false,
                        view_rows: std::collections::BTreeSet::from([TaskRow {
                            workspace_path: target.workspace_path.clone(),
                            task_id: target.session_id.clone(),
                            workspace_identity: target.workspace_identity.clone(),
                            source_server_id: None,
                            remote_session_id: None,
                        }]),
                        view_serial: 1,
                        snapshot_misses: 0,
                        next_subscribe_at: None,
                    },
                )]),
                rows: BTreeMap::from([(
                    (target.workspace_path.clone(), target.session_id.clone()),
                    TaskRow {
                        workspace_path: target.workspace_path.clone(),
                        task_id: target.session_id.clone(),
                        workspace_identity: target.workspace_identity.clone(),
                        source_server_id: None,
                        remote_session_id: None,
                    },
                )]),
                rows_rejected: 0,
                quarantined_rows: BTreeMap::new(),
                next_view_serial: 0,
            }),
            app_waiters: HashMap::new(),
            next_app_request: 0,
            next_bridge_id: 0,
            enum_notify: Arc::new(Notify::new()),
            hello_known: true,
            schema_known: true,
            protocol_version: Some(1),
            interface: crate::services::zcode_control::bridge::ZcodeInterfaceEvidence::default(),
            schema_shape: SchemaShape::default(),
        };
        inner
            .bridges
            .insert(entry.bridge_id.clone(), Bridge::new(&entry.bridge_id, None));
        inner
            .bridges
            .insert("enum-c01".to_owned(), Bridge::new("enum-c01", None));
        inner.sessions.insert(target.session_id.clone(), entry);
        let probe = inner.sessions.get(&target.session_id).expect("entry");
        assert!(
            probe.projection.is_ready(),
            "快照必须让投影进入 ready（否则后续断言无意义）"
        );
        assert!(
            guard_permits_write(&inner, &guard),
            "完整投影 + 相同 ID 时守卫必须放行（否则本用例是空断言）；view={:?}",
            probe.projection.view().queue
        );

        // 命令层复核之后、写帧之前到达的连续增量：队列里多出一条无法解析的条目。
        let drift = inner
            .sessions
            .get_mut(&target.session_id)
            .expect("entry")
            .projection
            .apply(
                7,
                json!({
                    "topic": format!("{CONVERSATION_TOPIC_PREFIX}{}", target.session_id),
                    "subscriptionId": "sub-c01",
                    "fromSeq": 1,
                    "toSeq": 2,
                    "payload": {
                        "kind": "deltas",
                        "deltas": [{
                            "op": "state.updated",
                            "patch": {
                                "revision": 5,
                                "queue": {"items": [
                                    {
                                        "queueItemId": "queue_a",
                                        "text": "queued a",
                                        "kind": "sendText",
                                        "order": {"queuePosition": 0},
                                        "dispatch": {"state": "queued"}
                                    },
                                    {"text": "no identity", "kind": "sendText"}
                                ], "autoDrain": true}
                            }
                        }]
                    }
                }),
            );
        assert!(
            drift.is_ok(),
            "残损增量应被投影接受（展示面可降级），实际 {drift:?}"
        );
        assert!(
            !guard_permits_write(&inner, &guard),
            "写帧前发现丢条必须零写：这正是命令层复核与真正写帧之间的窗口"
        );
    }

    /// **C01 / R04（review Blocker 1）**：最终写帧复核必须沿用命令层初检的
    /// 「唯一 primaryTurn」排他谓词——初检后新增第二个活动工作、即使原目标仍在，
    /// 也不得凭旧绑定发出 stop。
    #[test]
    fn c01_write_guard_requires_unique_primary_turn_after_drift() {
        let target = BoundTarget {
            session_id: "sess_c01_unique".to_owned(),
            workspace_path: "/synthetic/c01-unique".to_owned(),
            workspace_identity: None,
            workspace_key: "/synthetic/c01-unique".to_owned(),
            generation: 7,
            bridge_generation: None,
            binding_lease: Some("bridge-y".to_owned()),
        };
        let mut entry =
            SessionEntry::new(target.clone(), "bridge-y".to_owned(), 64 * 1024, 64 * 1024);
        entry.projection.activate("sub-c01-unique");
        let snapshot = |seq: u64, works: Value| {
            json!({
                "topic": format!("{CONVERSATION_TOPIC_PREFIX}{}", target.session_id),
                "subscriptionId": "sub-c01-unique",
                "toSeq": seq,
                "payload": {
                    "kind": "snapshot",
                    "snapshot": {
                        "protocolVersion": 1,
                        "sessionId": target.session_id,
                        "logEpoch": "c01-unique-epoch",
                        "seq": seq,
                        "revision": seq,
                        "control": {"activeWorks": works},
                        "pendingInteractions": [],
                        "inputRouting": {"mode": "startNow"},
                        "queue": {"items": [], "autoDrain": false}
                    }
                }
            })
        };
        entry
            .projection
            .apply(
                7,
                snapshot(
                    1,
                    json!([{"kind": "primaryTurn", "foregroundExecutionId": "E-1"}]),
                ),
            )
            .expect("唯一目标快照必须被应用");

        let guard = RpcGuard {
            session_id: target.session_id.clone(),
            generation: target.bridge_generation(),
            target: target.clone(),
            bridge_id: entry.bridge_id.clone(),
            queue_expectation: None,
            eligibility: crate::services::zcode_control::types::WriteEligibility {
                expected_foreground_execution_id: Some("E-1".to_owned()),
                requires_idle_input: false,
                deadline: None,
            },
            invalidate_epoch: 0,
        };
        let mut inner = Inner {
            generation: target.generation,
            listing_epoch: 1,
            bridges: HashMap::new(),
            sessions: HashMap::new(),
            // C01 守卫要求写前索引确认（生产语义）：夹具给一份完整单视图索引，
            // 让本测试只验证 pending 判定，而不是在无索引时先被拒。
            workspaces: Some(WorkspaceCache {
                generation: target.bridge_generation(),
                listing_epoch: 1,
                entries: vec![WorkspaceEntry {
                    workspace_path: target.workspace_path.clone(),
                    workspace_identity: None,
                    workspace_key: target.workspace_key.clone(),
                }],
                active_key: Some(target.workspace_key.clone()),
                enum_bridges: BTreeMap::from([(
                    target.workspace_key.clone(),
                    EnumBridge {
                        bridge_id: "enum-c01".to_owned(),
                        workspace_path: target.workspace_path.clone(),
                        controller_subscription: Some("controller-c01".to_owned()),
                        controller_epoch: Some("c01-fixture-epoch".to_owned()),
                        controller_cursor: Some(0),
                        controller_subscribing: false,
                        controller_invalid: false,
                        controller_attempt: 1,
                        retired_controller_subscriptions: Default::default(),
                        retired_controller_bytes: 0,
                        retired_controller_budget: 64 * 1024,
                        retired_controller_exhausted: false,
                        staged_controller: Vec::new(),
                        staged_controller_bytes: 0,
                        staged_controller_budget: 64 * 1024,
                        controller_staging_overflow: false,
                        subscribed: true,
                        snapshot_seen: true,
                        seen_workspace_paths: Default::default(),
                        seen_workspace_paths_overflow: false,
                        view_rows: std::collections::BTreeSet::from([TaskRow {
                            workspace_path: target.workspace_path.clone(),
                            task_id: target.session_id.clone(),
                            workspace_identity: target.workspace_identity.clone(),
                            source_server_id: None,
                            remote_session_id: None,
                        }]),
                        view_serial: 1,
                        snapshot_misses: 0,
                        next_subscribe_at: None,
                    },
                )]),
                rows: BTreeMap::from([(
                    (target.workspace_path.clone(), target.session_id.clone()),
                    TaskRow {
                        workspace_path: target.workspace_path.clone(),
                        task_id: target.session_id.clone(),
                        workspace_identity: None,
                        source_server_id: None,
                        remote_session_id: None,
                    },
                )]),
                rows_rejected: 0,
                quarantined_rows: BTreeMap::new(),
                next_view_serial: 0,
            }),
            app_waiters: HashMap::new(),
            next_app_request: 0,
            next_bridge_id: 0,
            enum_notify: Arc::new(Notify::new()),
            hello_known: true,
            schema_known: true,
            protocol_version: Some(1),
            interface: crate::services::zcode_control::bridge::ZcodeInterfaceEvidence::default(),
            schema_shape: SchemaShape::default(),
        };
        inner
            .bridges
            .insert(entry.bridge_id.clone(), Bridge::new(&entry.bridge_id, None));
        inner
            .bridges
            .insert("enum-c01".to_owned(), Bridge::new("enum-c01", None));
        inner.sessions.insert(target.session_id.clone(), entry);
        assert!(
            guard_permits_write(&inner, &guard),
            "初检通过的唯一 primaryTurn 应放行写帧"
        );

        // 初检后、写帧前新增第二个活动工作（原目标仍在场）。
        inner
            .sessions
            .get_mut(&target.session_id)
            .expect("entry")
            .projection
            .apply(
                7,
                snapshot(
                    2,
                    json!([
                        {"kind": "primaryTurn", "foregroundExecutionId": "E-1"},
                        {"kind": "primaryTurn", "foregroundExecutionId": "E-2"}
                    ]),
                ),
            )
            .expect("第二活动工作快照必须被应用");
        assert!(
            !guard_permits_write(&inner, &guard),
            "目标不再唯一时必须零帧：不得只凭 any() 认定原回合仍在"
        );
    }

    fn c01_idle_guard_with_pending(cards: Vec<Value>) -> (Inner, RpcGuard) {
        let target = BoundTarget {
            session_id: "sess-c01-raw-pending".into(),
            workspace_path: "/synthetic".into(),
            workspace_identity: None,
            workspace_key: "/synthetic".into(),
            generation: 7,
            bridge_generation: None,
            binding_lease: Some("bridge-raw".into()),
        };
        let mut entry =
            SessionEntry::new(target.clone(), "bridge-raw".into(), 64 * 1024, 64 * 1024);
        entry.projection.activate("sub-raw");
        entry.projection.apply(7, json!({
            "topic": format!("{CONVERSATION_TOPIC_PREFIX}{}", target.session_id),
            "subscriptionId": "sub-raw", "toSeq": 1,
            "payload": {"kind": "snapshot", "snapshot": {
                "protocolVersion": 1, "sessionId": target.session_id, "logEpoch": "raw-epoch",
                "seq": 1, "revision": 1, "control": {"activeWorks": []},
                "pendingInteractions": cards, "inputRouting": {"mode": "startNow"},
                "queue": {"items": [], "autoDrain": true}
            }}
        })).expect("快照必须被应用");
        let guard = RpcGuard {
            session_id: target.session_id.clone(),
            generation: target.bridge_generation(),
            target: target.clone(),
            bridge_id: entry.bridge_id.clone(),
            queue_expectation: None,
            eligibility: super::super::types::WriteEligibility {
                expected_foreground_execution_id: None,
                requires_idle_input: true,
                deadline: None,
            },
            invalidate_epoch: 0,
        };
        let mut inner = Inner {
            generation: target.generation,
            listing_epoch: 1,
            bridges: HashMap::new(),
            sessions: HashMap::new(),
            // C01 守卫要求写前索引确认（生产语义）：夹具给一份完整单视图索引，
            // 让本测试只验证 pending 判定，而不是在无索引时先被拒。
            workspaces: Some(WorkspaceCache {
                generation: target.bridge_generation(),
                listing_epoch: 1,
                entries: vec![WorkspaceEntry {
                    workspace_path: target.workspace_path.clone(),
                    workspace_identity: None,
                    workspace_key: target.workspace_key.clone(),
                }],
                active_key: Some(target.workspace_key.clone()),
                enum_bridges: BTreeMap::from([(
                    target.workspace_key.clone(),
                    EnumBridge {
                        bridge_id: "enum-c01".to_owned(),
                        workspace_path: target.workspace_path.clone(),
                        controller_subscription: Some("controller-c01".to_owned()),
                        controller_epoch: Some("c01-fixture-epoch".to_owned()),
                        controller_cursor: Some(0),
                        controller_subscribing: false,
                        controller_invalid: false,
                        controller_attempt: 1,
                        retired_controller_subscriptions: Default::default(),
                        retired_controller_bytes: 0,
                        retired_controller_budget: 64 * 1024,
                        retired_controller_exhausted: false,
                        staged_controller: Vec::new(),
                        staged_controller_bytes: 0,
                        staged_controller_budget: 64 * 1024,
                        controller_staging_overflow: false,
                        subscribed: true,
                        snapshot_seen: true,
                        seen_workspace_paths: Default::default(),
                        seen_workspace_paths_overflow: false,
                        view_rows: std::collections::BTreeSet::from([TaskRow {
                            workspace_path: target.workspace_path.clone(),
                            task_id: target.session_id.clone(),
                            workspace_identity: target.workspace_identity.clone(),
                            source_server_id: None,
                            remote_session_id: None,
                        }]),
                        view_serial: 1,
                        snapshot_misses: 0,
                        next_subscribe_at: None,
                    },
                )]),
                rows: BTreeMap::from([(
                    (target.workspace_path.clone(), target.session_id.clone()),
                    TaskRow {
                        workspace_path: target.workspace_path.clone(),
                        task_id: target.session_id.clone(),
                        workspace_identity: None,
                        source_server_id: None,
                        remote_session_id: None,
                    },
                )]),
                rows_rejected: 0,
                quarantined_rows: BTreeMap::new(),
                next_view_serial: 0,
            }),
            app_waiters: HashMap::new(),
            next_app_request: 0,
            next_bridge_id: 0,
            enum_notify: Arc::new(Notify::new()),
            hello_known: true,
            schema_known: true,
            protocol_version: Some(1),
            interface: ZcodeInterfaceEvidence::default(),
            schema_shape: SchemaShape::default(),
        };
        inner
            .bridges
            .insert(entry.bridge_id.clone(), Bridge::new(&entry.bridge_id, None));
        inner
            .bridges
            .insert("enum-c01".to_owned(), Bridge::new("enum-c01", None));
        inner.sessions.insert(target.session_id, entry);
        (inner, guard)
    }

    #[test]
    fn c01_idle_write_guard_blocks_locally_consumed_but_host_pending() {
        let (empty_inner, empty_guard) = c01_idle_guard_with_pending(vec![]);
        assert!(
            guard_permits_write(&empty_inner, &empty_guard),
            "空闲基线必须允许写入"
        );
        let (mut inner, guard) =
            c01_idle_guard_with_pending(vec![ask_user_question_card("raw-card")]);
        let entry = inner.sessions.get_mut(&guard.session_id).unwrap();
        assert_eq!(entry.projection.view().pending.len(), 1);
        entry
            .projection
            .pending_book_mut()
            .mark_resolved_local("raw-card");
        assert!(entry.projection.view().pending.is_empty());
        assert!(entry.projection.pending_book().host_has_pending("raw-card"));
        assert!(
            !guard_permits_write(&inner, &guard),
            "宿主仍有卡时即使本地消费也不得发送"
        );
    }

    #[test]
    fn c01_idle_write_guard_blocks_unparseable_host_pending() {
        let (inner, guard) = c01_idle_guard_with_pending(vec![
            json!({"interactionId":"raw-unknown", "kind":"futureKind", "payload":{"kind":"futureKind"}}),
        ]);
        let entry = inner.sessions.get(&guard.session_id).unwrap();
        assert!(entry.projection.is_ready());
        assert!(entry.projection.view().pending.is_empty());
        assert!(entry.projection.pending_book().invalid_pending_skipped() > 0);
        assert!(
            !guard_permits_write(&inner, &guard),
            "宿主存在无法解析的卡时不得当作空闲"
        );
    }

    fn write_value(out: &mut Vec<u8>, value: &Value) {
        match value {
            Value::Number(number) => {
                let raw = number.as_u64().expect("test wire integers are unsigned");
                out.push(6);
                write_vql(out, u32::try_from(raw).expect("fits u32"));
            }
            Value::String(text) => {
                out.push(1);
                write_vql(out, u32::try_from(text.len()).expect("fits u32"));
                out.extend_from_slice(text.as_bytes());
            }
            Value::Array(items) => {
                out.push(4);
                write_vql(out, u32::try_from(items.len()).expect("fits u32"));
                for item in items {
                    write_value(out, item);
                }
            }
            other => {
                let encoded = serde_json::to_vec(other).expect("json encode");
                out.push(5);
                write_vql(out, u32::try_from(encoded.len()).expect("fits u32"));
                out.extend_from_slice(&encoded);
            }
        }
    }

    fn channel_message(header: Value, body: &Value) -> Vec<u8> {
        let mut out = Vec::new();
        write_value(&mut out, &header);
        write_value(&mut out, body);
        out
    }

    fn promise_success(id: u32, body: &Value) -> Vec<u8> {
        channel_message(json!([RESPONSE_TYPE_PROMISE_SUCCESS, id]), body)
    }

    fn read_vql(bytes: &[u8], pos: &mut usize) -> u32 {
        let mut value: u32 = 0;
        let mut shift = 0;
        loop {
            let byte = bytes[*pos];
            *pos += 1;
            value |= u32::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return value;
            }
            shift += 7;
        }
    }

    fn read_value(bytes: &[u8], pos: &mut usize) -> Value {
        let tag = bytes[*pos];
        *pos += 1;
        match tag {
            0 => Value::Null,
            6 => Value::from(read_vql(bytes, pos)),
            1 | 2 | 3 | 5 => {
                let len = read_vql(bytes, pos) as usize;
                let slice = &bytes[*pos..*pos + len];
                *pos += len;
                if tag == 5 {
                    serde_json::from_slice(slice).expect("json body")
                } else {
                    Value::String(String::from_utf8(slice.to_vec()).expect("utf8"))
                }
            }
            4 => {
                let len = read_vql(bytes, pos) as usize;
                Value::Array((0..len).map(|_| read_value(bytes, pos)).collect())
            }
            other => panic!("unsupported tag {other}"),
        }
    }

    #[derive(Debug, Clone)]
    struct TestMessage {
        kind: u32,
        id: Option<u32>,
        channel: Option<String>,
        method: Option<String>,
        body: Value,
    }

    fn decode_message(bytes: &[u8]) -> TestMessage {
        let mut pos = 0;
        let header = read_value(bytes, &mut pos);
        let header = header.as_array().expect("header is an array");
        let body = if pos < bytes.len() {
            read_value(bytes, &mut pos)
        } else {
            Value::Null
        };
        TestMessage {
            kind: u32::try_from(header[0].as_u64().expect("kind")).expect("kind fits"),
            id: header
                .get(1)
                .and_then(Value::as_u64)
                .map(|value| u32::try_from(value).expect("id fits")),
            channel: header.get(2).and_then(Value::as_str).map(str::to_owned),
            method: header.get(3).and_then(Value::as_str).map(str::to_owned),
            body,
        }
    }

    // -----------------------------------------------------------------------
    // fake 对端：记录出站帧、按脚本注入应答与事件
    // -----------------------------------------------------------------------

    #[derive(Clone)]
    struct PeerConfig {
        workspaces: Vec<Value>,
        tasks: Vec<Value>,
        active_workspace_key: Option<String>,
        /// 故意错回显的 bridgeSessionId（ready 校验测试）。
        ready_echo: Option<String>,
        /// ready 里多写 bridgeGeneration（请求未声明 → 必须拒绝）。
        ready_extra_generation: bool,
        hello_protocol: u64,
        refuse_open: bool,
        refuse_workspace_key: Option<String>,
        controller_snapshot: bool,
        /// 测试相互独立的工作区覆盖范围。
        controller_workspace_scoped: bool,
        /// 从第 N 次 controller 订阅起才下发快照（收帧窗错过用例）。
        controller_snapshot_from_attempt: u32,
        /// 同一枚举桥第 2 次 controller 订阅时返回的（全量）任务行。
        controller_resubscribe_tasks: Option<Vec<Value>>,
        conversation_snapshot: Option<Value>,
        /// 把首个快照拆成 `kind:"fragment"` 两片下发（CRC32 按 UTF-8 字节）。
        fragmented_snapshot: bool,
        /// 重订阅（第 2+ 次）的快照同样分片下发（退避/抖动用例）。
        fragmented_resync: bool,
        /// 分片发送顺序（可重复以制造 duplicate；缺片以制造 incomplete）。
        fragment_order: Vec<usize>,
        /// 覆盖分片 CRC（坏 checksum fail-closed 用例）。
        fragment_checksum_override: Option<String>,
        /// 这些 RPC 方法不应答（RPC 超时清账用例）。
        silent_methods: Vec<String>,
        /// 第 N 次（1-based）及之后才静默的方法（重订阅有界读用例：首次绑定订阅
        /// 必须成功，后续重订阅不应答）。
        silent_methods_from_call: Vec<(String, u32)>,
        pre_ack_cards: Vec<Value>,
        /// 该桥第 N 个入站帧之后注入物理 seq 缺口。
        gap_after_frames: Option<usize>,
        resync_snapshot: Option<Value>,
        /// 写命令（`sendConversationCommandV4`）的 ACK 应答体（T4.1 B1：
        /// accepted/duplicate/noop/rejected 分类）；`None` = 既有的
        /// `{"method": <method>}` 回显（未知状态）。
        command_ack: Option<Value>,
        /// `model-selection.getView` 的应答体（T6 SelectionPort.load；合成目录）。
        model_selection_view: Option<Value>,
    }

    impl Default for PeerConfig {
        fn default() -> Self {
            Self {
                workspaces: Vec::new(),
                tasks: Vec::new(),
                active_workspace_key: None,
                ready_echo: None,
                ready_extra_generation: false,
                hello_protocol: V4_WIRE_PROTOCOL_VERSION,
                refuse_open: false,
                refuse_workspace_key: None,
                controller_snapshot: true,
                controller_workspace_scoped: false,
                controller_snapshot_from_attempt: 1,
                controller_resubscribe_tasks: None,
                conversation_snapshot: None,
                fragmented_snapshot: false,
                fragmented_resync: false,
                fragment_order: vec![0, 1],
                fragment_checksum_override: None,
                silent_methods: Vec::new(),
                silent_methods_from_call: Vec::new(),
                pre_ack_cards: Vec::new(),
                gap_after_frames: None,
                resync_snapshot: None,
                command_ack: None,
                model_selection_view: None,
            }
        }
    }

    #[derive(Default)]
    struct PeerInner {
        sent: Vec<Value>,
        seq: HashMap<String, u64>,
        message_seq: HashMap<String, u64>,
        initialized: HashSet<String>,
        listen: HashMap<String, u32>,
        conversation_subscriptions: u32,
        /// 每桥 controller 订阅次数（第 2 次起用 resubscribe 行）。
        controller_subscriptions: HashMap<String, u32>,
        /// 每桥 controller 快照实际下发的 taskId（workspace 作用域断言）。
        controller_rows_by_bridge: HashMap<String, Vec<String>>,
        /// bridge → workspacePath（fake 的 workspace 作用域过滤依据）。
        bridge_workspace: HashMap<String, String>,
        bridge_workspace_key: HashMap<String, String>,
        /// 每桥物理 seq/messageSeq 单调校验（fake 自己验证出站帧）。
        last_wire: HashMap<String, (u64, u64)>,
        order_faults: u64,
        /// 每次 RPC 请求的 (bridge, method, requestId)。
        requests: Vec<(String, String, u32)>,
        frames_sent: HashMap<String, usize>,
        gap_injected: HashSet<String>,
        wire_sequences: Vec<(String, u64, u64)>,
    }

    struct Peer {
        config: PeerConfig,
        listing_override: StdMutex<Option<Vec<Value>>>,
        inner: StdMutex<PeerInner>,
        manager: StdMutex<Weak<BridgeManager>>,
        /// 下一次 `send_data` 的写闩（模拟半开 socket / actor 被占住）。
        gate: StdMutex<Option<Arc<tokio::sync::Semaphore>>>,
        stalled: std::sync::atomic::AtomicBool,
    }

    impl Peer {
        fn new(config: PeerConfig) -> Arc<Self> {
            Arc::new(Self {
                config,
                listing_override: StdMutex::new(None),
                inner: StdMutex::new(PeerInner::default()),
                manager: StdMutex::new(Weak::new()),
                gate: StdMutex::new(None),
                stalled: std::sync::atomic::AtomicBool::new(false),
            })
        }

        fn attach(&self, manager: &Arc<BridgeManager>) {
            *self.manager.lock().expect("peer lock") = Arc::downgrade(manager);
        }

        fn sent(&self) -> Vec<Value> {
            self.inner.lock().expect("peer lock").sent.clone()
        }

        /// 让下一条出站帧停在 actor 里（写闩），返回放行句柄。
        fn hold_next_send(&self) -> Arc<tokio::sync::Semaphore> {
            let gate = Arc::new(tokio::sync::Semaphore::new(0));
            *self.gate.lock().expect("peer lock") = Some(gate.clone());
            gate
        }

        fn stalled(&self) -> bool {
            self.stalled.load(std::sync::atomic::Ordering::SeqCst)
        }

        fn order_faults(&self) -> u64 {
            self.inner.lock().expect("peer lock").order_faults
        }

        fn request_ids(&self, method: &str) -> Vec<u32> {
            self.inner
                .lock()
                .expect("peer lock")
                .requests
                .iter()
                .filter(|(_, known, _)| known == method)
                .map(|(_, _, id)| *id)
                .collect()
        }

        fn last_request_id(&self, method: &str) -> Option<u32> {
            self.request_ids(method).last().copied()
        }

        fn controller_rows(&self, bridge: &str) -> Vec<String> {
            self.inner
                .lock()
                .expect("peer lock")
                .controller_rows_by_bridge
                .get(bridge)
                .cloned()
                .unwrap_or_default()
        }

        fn enum_bridge_for_workspace_key(&self, key: &str) -> String {
            let ids = self.enum_bridge_ids();
            let inner = self.inner.lock().expect("peer lock");
            let matches: Vec<_> = ids
                .into_iter()
                .filter(|id| {
                    inner
                        .bridge_workspace_key
                        .get(id)
                        .is_some_and(|value| value == key)
                })
                .collect();
            assert_eq!(matches.len(), 1, "workspace 必须对应唯一枚举桥");
            matches.into_iter().next().unwrap()
        }

        fn enum_bridge_ids(&self) -> Vec<String> {
            self.sent()
                .iter()
                .filter(|payload| {
                    payload.get("zcode_type").and_then(Value::as_str) == Some(WORKSPACE_BRIDGE_OPEN)
                        && payload.get("taskId").is_none()
                })
                .filter_map(|payload| payload.get("bridgeSessionId").and_then(Value::as_str))
                .map(str::to_owned)
                .collect()
        }

        fn session_bridge_id(&self, session_id: &str) -> String {
            self.sent()
                .iter()
                .rev()
                .find(|payload| {
                    payload.get("zcode_type").and_then(Value::as_str) == Some(WORKSPACE_BRIDGE_OPEN)
                        && payload.get("taskId").and_then(Value::as_str) == Some(session_id)
                })
                .and_then(|payload| payload.get("bridgeSessionId").and_then(Value::as_str))
                .map(str::to_owned)
                .expect("session bridge opened")
        }

        fn wire_sequences(&self) -> Vec<(String, u64, u64)> {
            self.inner.lock().expect("peer lock").wire_sequences.clone()
        }

        /// 该桥已注册的 EventListen 请求 id（注入 conversation 事件用）。
        fn listen_id(&self, bridge: &str) -> u32 {
            *self
                .inner
                .lock()
                .expect("peer lock")
                .listen
                .get(bridge)
                .expect("listen registered")
        }

        async fn handle(&self, payload: Value) {
            let gate = { self.gate.lock().expect("peer lock").take() };
            if let Some(gate) = gate {
                // 写闩：先让测试看见「actor 已停住」，再等放行。
                self.stalled
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                let _ = gate.acquire().await;
            }
            let responses = {
                let mut inner = self.inner.lock().expect("peer lock");
                inner.sent.push(payload.clone());
                self.respond(&mut inner, &payload)
            };
            let manager = self.manager.lock().expect("peer lock").upgrade();
            if let Some(manager) = manager {
                for response in responses {
                    manager.on_data(response).await.expect("inbound payload");
                }
            }
        }

        /// 注入一条带新物理 seq 的入站帧（模拟迟到应答）；返回本次变化的会话视图。
        async fn inject_frame(&self, bridge: &str, bytes: Vec<u8>) -> Vec<SessionView> {
            self.inject_outcome(bridge, bytes).await.changed
        }

        /// 同上，但保留完整 [`DataOutcome`]（目录刷新信号测试用）。
        async fn inject_outcome(&self, bridge: &str, bytes: Vec<u8>) -> DataOutcome {
            let frame = {
                let mut inner = self.inner.lock().expect("peer lock");
                self.frame(&mut inner, bridge, bytes)
            };
            let manager = self.manager.lock().expect("peer lock").upgrade();
            if let Some(manager) = manager {
                manager.on_data_outcome(frame).await
            } else {
                DataOutcome {
                    result: Err(ZcodeError::offline()),
                    changed: Vec::new(),
                    catalog_refresh: Vec::new(),
                }
            }
        }

        /// 注入一条迟到/重复的 promise 应答（携带指定 requestId）。
        async fn inject_response(&self, bridge: &str, id: u32, body: &Value) {
            self.inject_frame(bridge, promise_success(id, body)).await;
        }

        fn respond(&self, inner: &mut PeerInner, payload: &Value) -> Vec<Value> {
            let mut out = Vec::new();
            match payload.get("zcode_type").and_then(Value::as_str) {
                Some(BOOTSTRAP_REQUEST) => out.push(json!({
                    "zcode_type": "bootstrap-response",
                    "requestId": payload.get("requestId").cloned().unwrap_or(Value::Null),
                    "result": {
                        "workspaces": self.config.workspaces,
                        "mobileViewState": {"activeWorkspaceKey": self.config.active_workspace_key}
                    }
                })),
                Some(WORKSPACE_LIST_REQUEST) => out.push(json!({
                    "zcode_type": "workspace-list-response",
                    "requestId": payload.get("requestId").cloned().unwrap_or(Value::Null),
                    "result": {
                        "workspaces": self.listing_override.lock().unwrap().clone().unwrap_or_else(|| self.config.workspaces.clone()),
                        "activeWorkspaceKey": self.config.active_workspace_key
                    }
                })),
                Some(WORKSPACE_BRIDGE_OPEN) => self.respond_open(inner, payload, &mut out),
                Some("rpc-frame") => self.respond_rpc(inner, payload, &mut out),
                _ => {}
            }
            out
        }

        fn respond_open(&self, inner: &mut PeerInner, payload: &Value, out: &mut Vec<Value>) {
            let request_id = payload.get("requestId").cloned().unwrap_or(Value::Null);
            if self.config.refuse_open
                || self.config.refuse_workspace_key.as_deref()
                    == payload.get("workspaceKey").and_then(Value::as_str)
                    && self.config.refuse_workspace_key.is_some()
            {
                out.push(json!({
                    "zcode_type": WORKSPACE_BRIDGE_ERROR,
                    "requestId": request_id,
                    "reason": "synthetic-refused",
                    "error": "synthetic"
                }));
                return;
            }
            let requested = payload
                .get("bridgeSessionId")
                .and_then(Value::as_str)
                .expect("bridgeSessionId");
            // 记录该桥的 workspace：controller 任务索引按桥的 workspace 作用域下发
            // （fake 不再把全局行无条件抹平，见 quality I-2）。
            let workspace_key = payload
                .get("workspaceKey")
                .and_then(Value::as_str)
                .unwrap_or_default();
            inner
                .bridge_workspace_key
                .insert(requested.to_owned(), workspace_key.to_owned());
            if let Some(path) = self
                .config
                .workspaces
                .iter()
                .find(|entry| {
                    entry.get("workspaceIdentity").and_then(Value::as_str) == Some(workspace_key)
                        || entry.get("workspacePath").and_then(Value::as_str) == Some(workspace_key)
                })
                .and_then(|entry| entry.get("workspacePath"))
                .and_then(Value::as_str)
            {
                inner
                    .bridge_workspace
                    .insert(requested.to_owned(), path.to_owned());
            }
            let echoed = self
                .config
                .ready_echo
                .clone()
                .unwrap_or_else(|| requested.to_owned());
            let mut ready = json!({
                "zcode_type": WORKSPACE_BRIDGE_READY,
                "requestId": request_id,
                "bridgeSessionId": echoed,
                "bridge": {"bridgeSessionId": echoed, "kind": "workspace"}
            });
            if self.config.ready_extra_generation {
                ready["bridgeGeneration"] = json!(1);
            }
            out.push(ready);
            if inner.initialized.insert(echoed.clone()) {
                out.push(self.frame(inner, &echoed, INITIALIZE_BYTES.to_vec()));
            }
        }

        fn frame(&self, inner: &mut PeerInner, bridge: &str, bytes: Vec<u8>) -> Value {
            let identity = RpcIdentity::new(bridge);
            let seq = self.next_seq(inner, bridge);
            let message_seq = {
                let counter = inner.message_seq.entry(bridge.to_owned()).or_insert(0);
                *counter += 1;
                *counter
            };
            encode_frame(&identity, seq, message_seq, &bytes).expect("encode inbound frame")
        }

        fn next_seq(&self, inner: &mut PeerInner, bridge: &str) -> u64 {
            let previous = *inner.frames_sent.get(bridge).unwrap_or(&0);
            let counter = inner.seq.entry(bridge.to_owned()).or_insert(0);
            *counter += 1;
            if let Some(threshold) = self.config.gap_after_frames {
                if previous >= threshold && inner.gap_injected.insert(bridge.to_owned()) {
                    *counter += 1;
                }
            }
            *inner.frames_sent.entry(bridge.to_owned()).or_insert(0) += 1;
            *counter
        }

        fn respond_rpc(&self, inner: &mut PeerInner, payload: &Value, out: &mut Vec<Value>) {
            let bridge = payload
                .get("bridgeSessionId")
                .and_then(Value::as_str)
                .expect("bridgeSessionId")
                .to_owned();
            // 物理 seq/messageSeq 必须逐桥严格递增（fake 自带失败证据）。
            let seq = payload.get("seq").and_then(Value::as_u64);
            let message_seq = payload.get("messageSeq").and_then(Value::as_u64);
            match (seq, message_seq) {
                (Some(seq), Some(message_seq)) => {
                    let previous = inner.last_wire.get(&bridge).copied().unwrap_or((0, 0));
                    if seq != previous.0 + 1 || message_seq != previous.1 + 1 {
                        inner.order_faults = inner.order_faults.saturating_add(1);
                    }
                    inner.last_wire.insert(bridge.clone(), (seq, message_seq));
                    inner
                        .wire_sequences
                        .push((bridge.clone(), seq, message_seq));
                }
                _ => {
                    inner.order_faults = inner.order_faults.saturating_add(1);
                }
            }
            let data = payload
                .get("dataBase64")
                .and_then(Value::as_str)
                .expect("dataBase64");
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(data)
                .expect("base64");
            let message = decode_message(&bytes);
            match message.kind {
                102 => {
                    if let Some(id) = message.id {
                        inner.listen.insert(bridge, id);
                    }
                }
                100 => {
                    let id = message.id.expect("request id");
                    let method = message.method.clone().unwrap_or_default();
                    inner.requests.push((bridge.clone(), method.clone(), id));
                    let call_index = inner
                        .requests
                        .iter()
                        .filter(|(_, seen, _)| seen == &method)
                        .count() as u32;
                    let silenced = self
                        .config
                        .silent_methods
                        .iter()
                        .any(|silent| silent == &method)
                        || self.config.silent_methods_from_call.iter().any(
                            |(silent, from_call)| silent == &method && call_index >= *from_call,
                        );
                    if silenced {
                        // 不应答：用于验证 RPC 超时清账与迟到应答丢弃。
                        return;
                    }
                    let first = message.body.get(0).cloned().unwrap_or(Value::Null);
                    match method.as_str() {
                        AGENT_UNSUBSCRIBE_CONVERSATION_METHOD | CONTROLLER_UNSUBSCRIBE_METHOD => {
                            out.push(self.frame(
                                inner,
                                &bridge,
                                promise_success(id, &json!({"unsubscribed": true})),
                            ));
                        }
                        AGENT_HELLO_METHOD => {
                            let hello = json!({
                                "kind": "hello",
                                "protocolVersion": self.config.hello_protocol,
                                "connectionId": "synthetic-connection-0001",
                                "clientMode": "web-remote-replayable",
                                "deliveryProfile": "web",
                                "serverTime": 0
                            });
                            out.push(self.frame(inner, &bridge, promise_success(id, &hello)));
                        }
                        AGENT_CLIENT_HELLO_METHOD => {
                            out.push(self.frame(inner, &bridge, promise_success(id, &Value::Null)));
                        }
                        CONTROLLER_SUBSCRIBE_METHOD => {
                            let subscription = format!("ctrl-sub-synthetic-{id}");
                            let ack = json!({"ack": {
                                "subscriptionId": subscription,
                                "mode": "snapshot",
                                "logEpoch": "synthetic-epoch"
                            }});
                            out.push(self.frame(inner, &bridge, promise_success(id, &ack)));
                            if self.config.controller_snapshot {
                                let attempt = inner
                                    .controller_subscriptions
                                    .entry(bridge.clone())
                                    .or_insert(0);
                                *attempt += 1;
                                let attempt = *attempt;
                                // 首次订阅故意不下发快照（收帧窗错过 → 重订阅用例）。
                                if attempt < self.config.controller_snapshot_from_attempt {
                                    return;
                                }
                                let source = if attempt >= 2 {
                                    self.config
                                        .controller_resubscribe_tasks
                                        .as_ref()
                                        .unwrap_or(&self.config.tasks)
                                } else {
                                    &self.config.tasks
                                };
                                // C01 官方模型：WindowController 是**窗口级全局视图**——
                                // 每个订阅都收到同一份全窗口任务集，不能按 workspace
                                // 过滤（按 workspace 分发只是历史假体假设）。
                                let rows: Vec<Value> = if self.config.controller_workspace_scoped {
                                    let workspace = inner.bridge_workspace.get(&bridge);
                                    source
                                        .iter()
                                        .filter(|row| {
                                            row.pointer("/address/workspacePath")
                                                .and_then(Value::as_str)
                                                == workspace.map(String::as_str)
                                        })
                                        .cloned()
                                        .collect()
                                } else {
                                    source.clone()
                                };
                                inner.controller_rows_by_bridge.insert(
                                    bridge.clone(),
                                    rows.iter()
                                        .filter_map(|row| {
                                            row.get("address")
                                                .and_then(|address| address.get("taskId"))
                                                .and_then(Value::as_str)
                                                .map(str::to_owned)
                                        })
                                        .collect(),
                                );
                                let listen = inner.listen.get(&bridge).copied().unwrap_or(0);
                                let event = json!({
                                    "topic": CONTROLLER_TASKS_INDEX_TOPIC,
                                    "subscriptionId": subscription,
                                    "logEpoch": "synthetic-epoch",
                                    "fromSeq": 0,
                                    "toSeq": 1,
                                    "sentAt": 0,
                                    "payload": {
                                        "kind": "snapshot",
                                        "snapshot": {
                                            "protocolVersion": 1,
                                            "logEpoch": "synthetic-epoch",
                                            "tasks": rows
                                        }
                                    }
                                });
                                out.push(self.frame(
                                    inner,
                                    &bridge,
                                    channel_message(
                                        json!([RESPONSE_TYPE_EVENT_FIRE, listen]),
                                        &event,
                                    ),
                                ));
                            }
                        }
                        AGENT_SUBSCRIBE_CONVERSATION_METHOD => {
                            let session_id = first
                                .get("sessionId")
                                .and_then(Value::as_str)
                                .expect("sessionId")
                                .to_owned();
                            inner.conversation_subscriptions += 1;
                            let count = inner.conversation_subscriptions;
                            let subscription = format!("conv-sub-synthetic-{count}");
                            let listen = inner.listen.get(&bridge).copied().unwrap_or(0);
                            let topic = format!("{CONVERSATION_TOPIC_PREFIX}{session_id}");
                            if count == 1 && !self.config.pre_ack_cards.is_empty() {
                                let wire = test_wire(
                                    &topic,
                                    &subscription,
                                    json!({
                                        "kind": "snapshot",
                                        "snapshot": conversation_snapshot(&session_id, 2, self.config.pre_ack_cards.clone())
                                    }),
                                );
                                out.push(self.frame(
                                    inner,
                                    &bridge,
                                    channel_message(
                                        json!([RESPONSE_TYPE_EVENT_FIRE, listen]),
                                        &wire,
                                    ),
                                ));
                            }
                            let ack = json!({"ack": {
                                "subscriptionId": subscription,
                                "mode": "snapshot",
                                "logEpoch": "synthetic-epoch"
                            }});
                            out.push(self.frame(inner, &bridge, promise_success(id, &ack)));
                            let snapshot = if count == 1 {
                                self.config.conversation_snapshot.clone()
                            } else {
                                self.config.resync_snapshot.clone()
                            };
                            if let Some(snapshot) = snapshot {
                                let fragmented = if count == 1 {
                                    self.config.fragmented_snapshot
                                } else {
                                    self.config.fragmented_resync
                                };
                                self.push_conversation_snapshot(
                                    inner,
                                    &bridge,
                                    listen,
                                    &topic,
                                    &subscription,
                                    &snapshot,
                                    u64::from(count),
                                    fragmented,
                                    out,
                                );
                            }
                        }
                        _ => {
                            let body = if method == MODEL_SELECTION_GET_VIEW_METHOD {
                                self.config.model_selection_view.clone()
                            } else {
                                self.config.command_ack.clone()
                            }
                            .unwrap_or_else(|| json!({"method": method}));
                            out.push(self.frame(inner, &bridge, promise_success(id, &body)));
                        }
                    }
                }
                _ => {}
            }
        }

        /// 会话快照下发：完整帧直通；`fragmented_snapshot` 时按 UTF-8 字节两片 + CRC32。
        #[allow(clippy::too_many_arguments)]
        fn push_conversation_snapshot(
            &self,
            inner: &mut PeerInner,
            bridge: &str,
            listen: u32,
            topic: &str,
            subscription: &str,
            snapshot: &Value,
            ordinal: u64,
            fragmented: bool,
            out: &mut Vec<Value>,
        ) {
            let payload = json!({"kind": "snapshot", "snapshot": snapshot});
            if !fragmented {
                let wire = test_wire(topic, subscription, payload);
                out.push(self.frame(
                    inner,
                    bridge,
                    channel_message(json!([RESPONSE_TYPE_EVENT_FIRE, listen]), &wire),
                ));
                return;
            }
            let logical = json!({
                "topic": topic,
                "subscriptionId": subscription,
                "fromSeq": 0,
                "toSeq": 1,
                "sentAt": 0,
                "payload": payload
            });
            let bytes = serde_json::to_vec(&logical).expect("logical frame json");
            let split = (bytes.len() / 2).max(1);
            let chunks = [&bytes[..split], &bytes[split..]];
            let checksum = self
                .config
                .fragment_checksum_override
                .clone()
                .unwrap_or_else(|| crc32_hex(&bytes));
            let logical_id = format!("synthetic-logical-{ordinal}");
            for index in &self.config.fragment_order {
                let chunk = chunks[*index];
                let wire = json!({
                    "wireVersion": V4_WIRE_PROTOCOL_VERSION,
                    "kind": "fragment",
                    "deliveryKind": "initial",
                    "logicalFrameId": logical_id,
                    "logicalFrameOrdinal": ordinal,
                    "topic": topic,
                    "subscriptionId": subscription,
                    "fragmentIndex": *index,
                    "fragmentCount": chunks.len(),
                    "logicalBytes": bytes.len(),
                    "checksum": {"algorithm": "crc32", "value": checksum},
                    "dataBase64": base64::engine::general_purpose::STANDARD.encode(chunk)
                });
                out.push(self.frame(
                    inner,
                    bridge,
                    channel_message(json!([RESPONSE_TYPE_EVENT_FIRE, listen]), &wire),
                ));
            }
        }
    }

    impl RelaySink for Peer {
        fn send_data(&self, payload: Value) -> BoxFuture<'_, ZResult<()>> {
            Box::pin(async move {
                self.handle(payload).await;
                Ok(())
            })
        }

        fn enqueue_guarded_data(
            &self,
            _generation: Option<u64>,
            payload: Value,
            recheck: Arc<dyn Fn() -> Option<&'static str> + Send + Sync>,
        ) -> ZResult<tokio::sync::oneshot::Receiver<ZResult<()>>> {
            let manager = self
                .manager
                .lock()
                .unwrap()
                .upgrade()
                .ok_or_else(|| ZcodeError::of(codes::NOT_READY))?;
            let relay = manager.shared.relay.clone();
            let (reply, receiver) = tokio::sync::oneshot::channel();
            tokio::spawn(async move {
                let result = if recheck().is_some() {
                    Err(ZcodeError::of(codes::NOT_READY))
                } else {
                    relay.send_data(payload).await
                };
                let _ = reply.send(result);
            });
            Ok(receiver)
        }
    }

    // -----------------------------------------------------------------------
    // 合成夹具
    // -----------------------------------------------------------------------

    fn workspace_entry(path: &str, identity: Option<&str>, label: &str) -> Value {
        let mut entry = json!({
            "workspacePath": path,
            "label": label,
            "kind": "project",
            "workspacePurpose": "project"
        });
        if let Some(identity) = identity {
            entry["workspaceIdentity"] = json!(identity);
        }
        entry
    }

    fn task_row(path: &str, task_id: &str, title: &str) -> Value {
        // C01：对齐官方固定 SHA 的严格行 schema（address/meta 必填字段与
        // membership/sourceAvailability/liveStatus 外层）。
        json!({
            "address": {"workspacePath": path, "taskId": task_id},
            "meta": {
                "title": title, "taskId": task_id, "workspacePath": path,
                "traceId": format!("trace-{task_id}"),
                "createdAt": 1_u64, "updatedAt": 1_u64, "mode": "default"
            },
            "membership": {"pinned": false, "archived": false, "active": true},
            "sourceAvailability": "online",
            "liveStatus": "idle"
        })
    }

    fn permission_card(interaction_id: &str) -> Value {
        json!({
            "interactionId": interaction_id,
            "kind": "permission",
            "anchorRowId": 12,
            "createdAt": 1_700_000_000_000u64,
            "payload": {
                "kind": "permission",
                "toolCallId": "call_synthetic_0001",
                "toolName": "Write",
                "summary": "synthetic: write a scratch file",
                "options": [{"optionId": "allowOnce", "label": "Allow once", "kind": "allowOnce"}]
            }
        })
    }

    fn conversation_snapshot(session_id: &str, revision: u64, cards: Vec<Value>) -> Value {
        json!({
            "protocolVersion": 1,
            "sessionId": session_id,
            "logEpoch": "synthetic-epoch",
            "seq": revision,
            "revision": revision,
            "control": {"activeWorks": []},
            "pendingInteractions": cards,
            "config": {
                "provider": "synthetic-provider",
                "model": "synthetic-model-a",
                "thought": "high"
            }
        })
    }

    fn test_wire(topic: &str, subscription: &str, payload: Value) -> Value {
        let (from, to) = match payload.get("kind").and_then(Value::as_str) {
            Some("snapshot") => (0, 1),
            _ => (1, 2),
        };
        json!({
            "wireVersion": V4_WIRE_PROTOCOL_VERSION,
            "kind": "complete",
            "deliveryKind": "initial",
            "logicalFrameId": "synthetic-logical-1",
            "logicalFrameOrdinal": 1,
            "topic": topic,
            "subscriptionId": subscription,
            "frame": {
                "topic": topic,
                "subscriptionId": subscription,
                "fromSeq": from,
                "toSeq": to,
                "sentAt": 0,
                "payload": payload
            }
        })
    }

    async fn manager_with(config: PeerConfig) -> (Arc<BridgeManager>, Arc<Peer>) {
        let peer = Peer::new(config);
        let manager = Arc::new(BridgeManager::with_timing(
            peer.clone(),
            BridgeTiming::test(),
        ));
        peer.attach(&manager);
        manager.invalidate(1).await;
        (manager, peer)
    }

    /// 注入宿主 build 探针的 fake 对端（证据用例；不读真实 `/Applications`）。
    async fn manager_with_host_build(
        config: PeerConfig,
        host_build: HostBuildProbe,
    ) -> (Arc<BridgeManager>, Arc<Peer>) {
        let peer = Peer::new(config);
        let manager = Arc::new(
            BridgeManager::with_timing(peer.clone(), BridgeTiming::test())
                .with_host_build(host_build),
        );
        peer.attach(&manager);
        manager.invalidate(1).await;
        (manager, peer)
    }

    fn app_payloads(peer: &Peer, zcode_type: &str) -> Vec<Value> {
        peer.sent()
            .into_iter()
            .filter(|payload| payload.get("zcode_type").and_then(Value::as_str) == Some(zcode_type))
            .collect()
    }

    fn decode_outbound(payload: &Value) -> TestMessage {
        let data = payload
            .get("dataBase64")
            .and_then(Value::as_str)
            .expect("dataBase64");
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(data)
            .expect("base64");
        decode_message(&bytes)
    }

    fn channel_frames(peer: &Peer) -> Vec<TestMessage> {
        peer.sent()
            .iter()
            .filter(|payload| {
                payload.get("zcode_type").and_then(Value::as_str) == Some("rpc-frame")
            })
            .map(decode_outbound)
            .collect()
    }

    fn basic_config() -> PeerConfig {
        PeerConfig {
            workspaces: vec![
                workspace_entry(WS_A, Some("ws-a-identity"), "A"),
                workspace_entry(WS_B, Some("ws-b-identity"), "B"),
            ],
            tasks: vec![
                task_row(WS_A, SESSION_A, "hi"),
                task_row(WS_B, SESSION_B, "hi"),
            ],
            conversation_snapshot: Some(conversation_snapshot(SESSION_A, 2, Vec::new())),
            ..PeerConfig::default()
        }
    }

    fn key(session_id: &str) -> TargetKey {
        TargetKey {
            session_id: session_id.to_owned(),
        }
    }

    // -----------------------------------------------------------------------
    // 用例
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn same_title_different_workspaces_is_not_a_mapping() {
        let config = PeerConfig {
            workspaces: vec![
                workspace_entry(WS_A, Some("ws-a-identity"), "A"),
                workspace_entry(WS_B, Some("ws-b-identity"), "B"),
            ],
            tasks: vec![
                task_row(WS_A, "sess_dup_exact_0001", "hi"),
                task_row(WS_B, "sess_dup_exact_0001", "hi"),
                task_row(WS_A, SESSION_A, "hi"),
                task_row(WS_B, SESSION_B, "hi"),
            ],
            ..PeerConfig::default()
        };
        let (manager, peer) = manager_with(config).await;
        let mapper_for_duplicate_exact_task_ids = &manager;
        let duplicate_key = key("sess_dup_exact_0001");
        assert!(mapper_for_duplicate_exact_task_ids
            .bind(&duplicate_key)
            .await
            .is_err());
        assert!(manager
            .bind(&duplicate_key)
            .await
            .expect_err("duplicate exact task ids must not be guessed")
            .is(codes::TARGET_AMBIGUOUS));

        // 正控：同标题但 id 唯一的两个会话各自精确绑定到自己的 workspace。
        let a = manager.bind(&key(SESSION_A)).await.expect("bind A");
        let b = manager.bind(&key(SESSION_B)).await.expect("bind B");
        assert_eq!(a.workspace_path, WS_A);
        assert_eq!(b.workspace_path, WS_B);
        assert_ne!(a.workspace_path, b.workspace_path);

        // 标题本身绝不作映射键（没有按标题/相似度查找的入口）。
        assert!(manager
            .bind(&key("hi"))
            .await
            .expect_err("title is not an id")
            .is(codes::NO_SESSION));

        // 按候选 workspace 各一条枚举桥（合并索引才能发现跨 workspace 的重复 id），
        // 再加两个会话桥。
        assert_eq!(app_payloads(&peer, WORKSPACE_BRIDGE_OPEN).len(), 4);
    }

    #[tokio::test]
    async fn both_id_forms_are_preserved_verbatim() {
        let config = PeerConfig {
            workspaces: vec![
                workspace_entry(WS_A, Some("ws-a-identity"), "A"),
                workspace_entry(WS_B, None, "B"),
            ],
            tasks: vec![
                task_row(WS_A, SESSION_A, "same title"),
                task_row(WS_B, SESSION_HEX, "same title"),
            ],
            ..PeerConfig::default()
        };
        let (manager, peer) = manager_with(config).await;
        let a = manager.bind(&key(SESSION_A)).await.expect("bind sess_");
        let b = manager
            .bind(&key(SESSION_HEX))
            .await
            .expect("bind session_");
        assert_eq!(a.session_id, SESSION_A);
        assert_eq!(b.session_id, SESSION_HEX);
        assert_eq!(a.workspace_path, WS_A);
        assert_eq!(b.workspace_path, WS_B);
        // 不做任何去横杠/大小写归一：去掉前缀的写法不得命中。
        assert!(manager
            .bind(&key(SESSION_HEX.trim_start_matches("session_")))
            .await
            .expect_err("no normalization")
            .is(codes::NO_SESSION));

        let opens = app_payloads(&peer, WORKSPACE_BRIDGE_OPEN);
        let task_ids: Vec<&str> = opens
            .iter()
            .filter_map(|payload| payload.get("taskId").and_then(Value::as_str))
            .collect();
        assert_eq!(task_ids, vec![SESSION_A, SESSION_HEX]);
    }

    #[tokio::test]
    async fn fresh_workspace_listing_identity_change_rejects_old_binding() {
        let (manager, peer) = manager_with(basic_config()).await;
        manager.bind(&key(SESSION_A)).await.unwrap();
        let opens = app_payloads(&peer, WORKSPACE_BRIDGE_OPEN).len();
        *peer.listing_override.lock().unwrap() = Some(vec![
            workspace_entry(WS_A, Some("changed-identity"), "A"),
            workspace_entry(WS_B, Some("ws-b-identity"), "B"),
        ]);
        assert!(manager.bind_current(&key(SESSION_A)).await.is_err());
        assert_eq!(app_payloads(&peer, WORKSPACE_BRIDGE_OPEN).len(), opens);
    }
    async fn c01_cached_binding_index_drift(case: &str) {
        let config = PeerConfig {
            workspaces: vec![
                workspace_entry(WS_A, Some("ws-a-identity"), "A"),
                workspace_entry(WS_B, Some("ws-b-identity"), "B"),
            ],
            tasks: vec![task_row(WS_A, SESSION_A, "A")],
            silent_methods_from_call: vec![(CONTROLLER_SUBSCRIBE_METHOD.to_owned(), 3)],
            ..PeerConfig::default()
        };
        let (manager, peer) = manager_with(config).await;
        manager
            .bind(&key(SESSION_A))
            .await
            .expect("完整唯一索引应能绑定 A");
        let (bridge, sub) = {
            let inner = lock(&manager.shared.state);
            let cache = inner.workspaces.as_ref().unwrap();
            assert!(cache.rows_ready());
            assert_eq!(
                cache
                    .rows
                    .values()
                    .filter(|row| row.task_id == SESSION_A)
                    .count(),
                1
            );
            let path = if case == "duplicate" { WS_B } else { WS_A };
            let controller = cache
                .enum_bridges
                .values()
                .find(|item| item.workspace_path == path)
                .unwrap();
            (
                controller.bridge_id.clone(),
                controller.controller_subscription.clone().unwrap(),
            )
        };
        if case == "missing" {
            assert!(manager
                .on_data(json!({"zcode_type": "rpc-frame", "bridgeSessionId": bridge}))
                .await
                .is_err());
        } else {
            let delta = if case == "removed" {
                json!({"op":"task.removed","address":{"workspacePath":WS_A,"taskId":SESSION_A}})
            } else {
                json!({"op":"task.upserted","task":task_row(WS_B, SESSION_A, "duplicate")})
            };
            // delta 游标必须从该桥当前水位连续推进。
            let cursor = {
                let inner = lock(&manager.shared.state);
                inner
                    .workspaces
                    .as_ref()
                    .and_then(|cache| {
                        cache
                            .enum_bridges
                            .values()
                            .find(|item| item.bridge_id == bridge)
                    })
                    .and_then(|item| item.controller_cursor)
                    .unwrap_or(1)
            };
            let _frame = json!({"topic":CONTROLLER_TASKS_INDEX_TOPIC,"subscriptionId":sub,"logEpoch":"synthetic-epoch","fromSeq":cursor,"toSeq":cursor + 1,"payload":{"kind":"deltas","deltas":[delta]}});
            // C01 窗口级全局视图：行从窗口索引消失必须对所有订阅可见——
            // 逐步向每条已订阅桥投递同一条合法 delta（各自游标连续）。
            let peers: Vec<(String, String, u64)> = {
                let inner = lock(&manager.shared.state);
                inner
                    .workspaces
                    .as_ref()
                    .unwrap()
                    .enum_bridges
                    .values()
                    .filter_map(|item| {
                        Some((
                            item.bridge_id.clone(),
                            item.controller_subscription.clone()?,
                            item.controller_cursor?,
                        ))
                    })
                    .collect()
            };
            for (bridge_id, subscription, cursor) in peers {
                let frame = json!({"topic":CONTROLLER_TASKS_INDEX_TOPIC,"subscriptionId":subscription,"logEpoch":"synthetic-epoch","fromSeq":cursor,"toSeq":cursor + 1,"payload":{"kind":"deltas","deltas":[delta.clone()]}});
                lock(&manager.shared.state).handle_controller_frame(&bridge_id, &frame);
            }
        }
        assert!(
            manager.cached_target(&key(SESSION_A)).is_ok(),
            "必须保留旧缓存以测试普通 bind"
        );
        {
            let inner = lock(&manager.shared.state);
            let cache = inner.workspaces.as_ref().unwrap();
            // C01：真值是各桥 view_rows 的并集（cache.rows 仅诊断投影）。
            let count = cache
                .all_rows()
                .into_iter()
                .filter(|row| row.task_id == SESSION_A)
                .count();
            match case {
                "missing" => assert!(!cache.rows_ready()),
                "removed" => {
                    assert!(cache.rows_ready());
                    assert_eq!(count, 0);
                }
                "duplicate" => {
                    assert!(cache.rows_ready());
                    assert_eq!(count, 2);
                }
                _ => unreachable!(),
            }
        }
        let result = manager.bind(&key(SESSION_A)).await;
        let error = result.expect_err("当前索引漂移后普通 bind 不得返回旧缓存");
        if case == "duplicate" {
            assert!(error.is(codes::TARGET_AMBIGUOUS));
        } else {
            // 目标已从窗口索引消失：NOT_READY（索引待刷新）与 NO_SESSION
            // （该会话确实不在索引）都是保守拒绝，不得回退旧缓存绑定。
            assert!(
                error.is(codes::NOT_READY) || error.is(codes::NO_SESSION),
                "索引漂移后必须拒绝旧缓存: {error:?}"
            );
        }
        assert!(
            command_frames(&peer, AGENT_SEND_COMMAND_METHOD).is_empty(),
            "不得发送 stop 或 send 命令"
        );
    }

    #[tokio::test]
    async fn c01_cached_bind_rejects_missing_controller_snapshot() {
        c01_cached_binding_index_drift("missing").await;
    }

    #[tokio::test]
    async fn c01_cached_bind_rejects_removed_target() {
        c01_cached_binding_index_drift("removed").await;
    }

    #[tokio::test]
    async fn c01_cached_bind_rejects_duplicate_across_workspaces() {
        c01_cached_binding_index_drift("duplicate").await;
    }

    #[tokio::test]
    async fn queue_binding_rejects_session_rebind_during_fresh_listing() {
        let (manager, peer) = manager_with(basic_config()).await;
        manager.bind(&key(SESSION_A)).await.unwrap();
        let gate = peer.hold_next_send();
        let worker = manager.clone();
        let task = tokio::spawn(async move { worker.bind_current(&key(SESSION_A)).await });
        wait_until(|| peer.stalled(), "fresh listing stalled").await;
        {
            let mut inner = lock(&manager.shared.state);
            inner
                .sessions
                .get_mut(SESSION_A)
                .unwrap()
                .target
                .workspace_identity = Some("other-identity".into());
        }
        gate.add_permits(1);
        assert!(
            task.await.unwrap().is_err(),
            "a changed session binding cannot reuse old listing"
        );
    }
    #[tokio::test]
    async fn cached_queue_binding_rechecks_live_controller_identity_and_removal() {
        let (manager, peer) = manager_with(basic_config()).await;
        let original = manager.bind(&key(SESSION_A)).await.unwrap();
        let before = app_payloads(&peer, WORKSPACE_BRIDGE_OPEN).len();
        let (bridge, sub) = {
            let inner = lock(&manager.shared.state);
            let entry = inner
                .workspaces
                .as_ref()
                .unwrap()
                .enum_bridges
                .values()
                .find(|b| b.workspace_path == WS_A)
                .unwrap();
            (
                entry.bridge_id.clone(),
                entry.controller_subscription.clone().unwrap(),
            )
        };
        let cursor = std::cell::Cell::new(1_u64);
        let update = |deltas: Vec<Value>| {
            let from = cursor.get();
            cursor.set(from + 1);
            json!({"topic":CONTROLLER_TASKS_INDEX_TOPIC,"subscriptionId":sub,
            "logEpoch":"synthetic-epoch","fromSeq":from,"toSeq":from + 1,"sentAt":0,
            "payload":{"kind":"deltas","deltas":deltas}})
        };
        {
            let mut inner = lock(&manager.shared.state);
            let mut changed = task_row(WS_A, SESSION_A, "changed");
            changed["address"]["workspaceIdentity"] = json!("new-identity");
            changed["meta"]["workspaceIdentity"] = json!("new-identity");
            inner.handle_controller_frame(
                &bridge,
                &update(vec![json!({"op":"task.removed","address":{"workspacePath":WS_A,"taskId":SESSION_A}}), json!({"op":"task.upserted","task":changed})]),
            );
        }
        assert!(
            manager.bind_current(&key(SESSION_A)).await.is_err(),
            "changed identity must reject cached target"
        );
        {
            let mut inner = lock(&manager.shared.state);
            inner.handle_controller_frame(
                &bridge,
                &update(vec![json!({"op":"task.removed","address":{"workspacePath":WS_A,"taskId":SESSION_A,"workspaceIdentity":"new-identity"}}), json!({"op":"task.upserted","task":task_row(WS_A,SESSION_A,"restored")})]),
            );
        }
        assert_eq!(
            manager.bind_current(&key(SESSION_A)).await.unwrap(),
            original
        );
        {
            // 窗口级全局视图：同一变更会投递到每条订阅；夹具逐桥注入同一 delta。
            let subscriptions: Vec<(String, String, u64)> = {
                let inner = lock(&manager.shared.state);
                inner
                    .workspaces
                    .as_ref()
                    .unwrap()
                    .enum_bridges
                    .values()
                    .filter_map(|item| {
                        Some((
                            item.bridge_id.clone(),
                            item.controller_subscription.clone()?,
                            item.controller_cursor.unwrap_or(1),
                        ))
                    })
                    .collect()
            };
            for (bridge_id, subscription, cursor) in subscriptions {
                let frame = json!({"topic":CONTROLLER_TASKS_INDEX_TOPIC,"subscriptionId":subscription,
                    "logEpoch":"synthetic-epoch","fromSeq":cursor,"toSeq":cursor + 1,"sentAt":0,
                    "payload":{"kind":"deltas","deltas":[json!({"op":"task.removed","address":{"workspacePath":WS_A,"taskId":SESSION_A}})]}});
                lock(&manager.shared.state).handle_controller_frame(&bridge_id, &frame);
            }
        }
        assert!(
            manager.bind_current(&key(SESSION_A)).await.is_err(),
            "removed target must reject cached binding"
        );
        assert_eq!(
            app_payloads(&peer, WORKSPACE_BRIDGE_OPEN).len(),
            before,
            "rechecking must not open another bridge"
        );
    }
    #[tokio::test]
    async fn bind_sequence_uses_bootstrap_then_listing_then_exact_task_id() {
        let (manager, peer) = manager_with(basic_config()).await;
        let target = manager.bind(&key(SESSION_A)).await.expect("bind");
        assert_eq!(target.workspace_key, "ws-a-identity");

        let sent = peer.sent();
        assert_eq!(sent[0]["zcode_type"], json!(BOOTSTRAP_REQUEST));
        assert_eq!(sent[1]["zcode_type"], json!(WORKSPACE_LIST_REQUEST));
        assert_eq!(sent[2]["zcode_type"], json!(WORKSPACE_BRIDGE_OPEN));

        let opens = app_payloads(&peer, WORKSPACE_BRIDGE_OPEN);
        // 两个候选 workspace 各一条枚举桥（合并索引），最后一条是会话桥。
        assert_eq!(opens.len(), 3);
        // 枚举期省略 taskId（官方 taskId? 可选；本模块只在绑定会话后携带）。
        assert!(opens[0].get("taskId").is_none());
        assert!(opens[1].get("taskId").is_none());
        assert_eq!(opens[0]["workspaceKey"], json!("ws-a-identity"));
        assert_eq!(opens[1]["workspaceKey"], json!("ws-b-identity"));
        // 会话桥携带精确 taskId + 宿主 workspaceKey。
        assert_eq!(opens[2]["taskId"], json!(SESSION_A));
        assert_eq!(opens[2]["workspaceKey"], json!("ws-a-identity"));

        let frames = channel_frames(&peer);
        let sequence: Vec<(u32, Option<String>, Option<String>)> = frames
            .iter()
            .map(|frame| (frame.kind, frame.channel.clone(), frame.method.clone()))
            .collect();
        let controller_listen = (
            102,
            Some(WINDOW_CONTROLLER_CHANNEL.to_owned()),
            Some(CONTROLLER_DYNAMIC_FRAME_EVENT.to_owned()),
        );
        let controller_subscribe = (
            100,
            Some(WINDOW_CONTROLLER_CHANNEL.to_owned()),
            Some(CONTROLLER_SUBSCRIBE_METHOD.to_owned()),
        );
        assert_eq!(
            sequence,
            vec![
                controller_listen.clone(),
                controller_subscribe.clone(),
                controller_listen,
                controller_subscribe,
                (
                    100,
                    Some(AGENT_CHANNEL.to_owned()),
                    Some(AGENT_HELLO_METHOD.to_owned())
                ),
                (
                    100,
                    Some(AGENT_CHANNEL.to_owned()),
                    Some(AGENT_CLIENT_HELLO_METHOD.to_owned())
                ),
                (
                    102,
                    Some(AGENT_CHANNEL.to_owned()),
                    Some(AGENT_CONVERSATION_FRAME_EVENT.to_owned())
                ),
                (
                    100,
                    Some(AGENT_CHANNEL.to_owned()),
                    Some(AGENT_SUBSCRIBE_CONVERSATION_METHOD.to_owned())
                ),
            ]
        );

        // controller 订阅形状（不自造 tasks-index-request）。
        assert_eq!(
            frames[1].body,
            json!([{"topic": CONTROLLER_TASKS_INDEX_TOPIC, "visibility": "foreground"}])
        );
        // hello 无参 = 空数组（官方 channel.call(..., []) 序列化）。
        assert_eq!(frames[4].body, json!([]));
        let client_hello = &frames[5].body[0];
        assert_eq!(client_hello["protocolVersion"], json!(3));
        assert_eq!(client_hello["clientKind"], json!("web"));
        assert_eq!(client_hello["kind"], json!("clientHello"));
        assert_ne!(client_hello["clientKind"], json!("desktop"));
        // 会话 EventListen 携带 workspace 参数（无 identity 时保持缺席）。
        let listen_arg = &frames[6].body;
        assert_eq!(listen_arg["workspacePath"], json!(WS_A));
        assert_eq!(listen_arg["workspaceIdentity"], json!("ws-a-identity"));
        assert_eq!(frames[7].body[0]["sessionId"], json!(SESSION_A));
    }

    #[tokio::test]
    async fn event_before_subscribe_ack_is_staged_not_lost() {
        let config = PeerConfig {
            workspaces: vec![workspace_entry(WS_A, None, "A")],
            tasks: vec![task_row(WS_A, SESSION_A, "hi")],
            pre_ack_cards: vec![permission_card("pi-synthetic-staged-1")],
            conversation_snapshot: None,
            ..PeerConfig::default()
        };
        let (manager, _peer) = manager_with(config).await;
        let target = manager.bind(&key(SESSION_A)).await.expect("bind");
        let view = manager.session(&target).await.expect("session");
        let matching_staged_frames_delivered_after_ack = view.pending.len();
        assert_eq!(matching_staged_frames_delivered_after_ack, 1);
        assert_eq!(view.pending[0].interaction_id, "pi-synthetic-staged-1");
        assert_eq!(
            manager
                .session_stats(SESSION_A)
                .expect("stats")
                .staged_delivered,
            1
        );
    }

    #[tokio::test]
    async fn wrong_ready_echo_is_rejected() {
        let config = PeerConfig {
            ready_echo: Some("tuvis-bridge-forged-0001".to_owned()),
            ..basic_config()
        };
        let (manager, _peer) = manager_with(config).await;
        let error = manager.bind(&key(SESSION_A)).await.expect_err("wrong echo");
        assert!(error.is(codes::UNSUPPORTED_PROTOCOL));

        // 正控：同一 listing 下正常回显可以绑定。
        let (ok_manager, _ok_peer) = manager_with(basic_config()).await;
        assert!(ok_manager.bind(&key(SESSION_A)).await.is_ok());
    }

    #[tokio::test]
    async fn ready_echo_must_not_add_unrequested_identity() {
        // 请求未声明 bridgeGeneration，ready 却多写 → 身份不成立（严格相等口径）。
        let config = PeerConfig {
            ready_extra_generation: true,
            ..basic_config()
        };
        let (manager, _peer) = manager_with(config).await;
        assert!(manager
            .bind(&key(SESSION_A))
            .await
            .expect_err("extra identity")
            .is(codes::UNSUPPORTED_PROTOCOL));
    }

    #[tokio::test]
    async fn wrong_protocol_version_is_rejected() {
        let config = PeerConfig {
            hello_protocol: 2,
            ..basic_config()
        };
        let (manager, peer) = manager_with(config).await;
        let error = manager.bind(&key(SESSION_A)).await.expect_err("hello v2");
        assert!(error.is(codes::UNSUPPORTED_PROTOCOL));
        // 握手未过：一个会话订阅/事件监听帧都不发。
        let frames = channel_frames(&peer);
        assert!(frames
            .iter()
            .all(|frame| frame.method.as_deref() != Some(AGENT_SUBSCRIBE_CONVERSATION_METHOD)));
        assert!(frames
            .iter()
            .all(|frame| frame.method.as_deref() != Some(AGENT_CONVERSATION_FRAME_EVENT)));
    }

    /// 宿主证据只来自本代际的真实握手/快照：bind 前未知，握手+快照后全面置位，
    /// 换代（invalidate）立即回到未知；已取证宿主策略仍全关。
    #[tokio::test]
    async fn host_evidence_tracks_real_handshake_and_resets_on_invalidate() {
        let host_build: HostBuildProbe = Arc::new(|| Some("3.16.2.8769".to_owned()));
        let (manager, _peer) = manager_with_host_build(basic_config(), host_build).await;

        let before = manager.host_evidence();
        assert_eq!(before.app_build.as_deref(), Some("3.16.2.8769"));
        assert_eq!(before.protocol_version, None);
        assert!(!before.hello_known);
        assert!(!before.schema_known);
        assert_eq!(
            before.policy(),
            CapabilityView::default(),
            "bind 前不得带宿主证据"
        );

        let target = manager.bind(&key(SESSION_A)).await.expect("bind");
        assert!(manager.session(&target).await.expect("session").ready);
        let after = manager.host_evidence();
        assert!(after.hello_known, "hello 校验通过必须置位");
        assert_eq!(
            after.protocol_version,
            Some(3),
            "协议版本取自校验过的 hello"
        );
        assert!(after.schema_known, "有效快照应用后 schema 必须置位");
        assert_eq!(
            after.policy(),
            CapabilityPolicy::for_host("3.16.2.8769", 3, true, true)
        );
        assert_eq!(
            after.policy(),
            CapabilityView::default(),
            "已知宿主仍不得开启生产能力"
        );

        manager.invalidate(2).await;
        let reset = manager.host_evidence();
        assert_eq!(reset.app_build.as_deref(), Some("3.16.2.8769"));
        assert_eq!(reset.protocol_version, None);
        assert!(!reset.hello_known);
        assert!(!reset.schema_known);
        assert_eq!(reset.policy(), CapabilityView::default());
    }

    /// 握手被拒（协议不符）不得留下 hello 证据；schema 未应用即不清零为 true。
    #[tokio::test]
    async fn rejected_hello_records_no_evidence() {
        let host_build: HostBuildProbe = Arc::new(|| Some("3.16.2.8769".to_owned()));
        let config = PeerConfig {
            hello_protocol: 2,
            ..basic_config()
        };
        let (manager, _peer) = manager_with_host_build(config, host_build).await;
        assert!(manager.bind(&key(SESSION_A)).await.is_err());
        let evidence = manager.host_evidence();
        assert!(!evidence.hello_known);
        assert_eq!(evidence.protocol_version, None);
        assert!(!evidence.schema_known);
    }

    async fn assert_failed_hello_attempt_does_not_publish(method: &str) {
        let mut config = single_workspace_config();
        config.tasks.push(task_row(WS_A, SESSION_B, "second"));
        config.silent_methods.push(method.to_owned());
        let (manager, peer) = manager_with(config).await;
        let worker = manager.clone();
        let first = tokio::spawn(async move { worker.bind(&key(SESSION_A)).await });
        wait_until(|| !peer.request_ids(method).is_empty(), "等待失败握手步骤").await;
        let first_result = first.await.unwrap();
        let evidence_after_failure = manager.host_evidence();
        let hello_keys_after_failure = lock(&manager.shared.state).schema_shape.hello_keys.clone();

        let worker = manager.clone();
        let second = tokio::spawn(async move { worker.bind(&key(SESSION_B)).await });
        wait_until(
            || peer.request_ids(method).len() == 2,
            "等待另一会话握手步骤",
        )
        .await;
        let bridge = peer.session_bridge_id(SESSION_B);
        let request = peer.last_request_id(method).unwrap();
        let response = if method == AGENT_CLIENT_HELLO_METHOD {
            Value::Null
        } else {
            json!({"ack": {"subscriptionId": "second-session-sub", "mode": "snapshot", "logEpoch": "synthetic-epoch"}})
        };
        peer.inject_response(&bridge, request, &response).await;
        let second_result = tokio::time::timeout(Duration::from_secs(3), second)
            .await
            .unwrap()
            .unwrap();

        assert!(first_result.is_err(), "未应答的握手步骤必须失败");
        assert!(second_result.is_ok(), "另一会话应能正常提交");
        assert!(
            !evidence_after_failure.hello_known,
            "失败会话不得发布 hello"
        );
        assert_eq!(evidence_after_failure.protocol_version, None);
        assert_eq!(
            evidence_after_failure.interface,
            ZcodeInterfaceEvidence::default()
        );
        assert!(
            hello_keys_after_failure.is_none(),
            "失败会话不得占据 hello 键集"
        );
        assert!(evidence_after_failure.schema_fingerprint.is_none());
    }

    #[tokio::test]
    async fn failed_client_hello_does_not_publish_session_evidence() {
        assert_failed_hello_attempt_does_not_publish(AGENT_CLIENT_HELLO_METHOD).await;
    }

    #[tokio::test]
    async fn failed_conversation_subscribe_does_not_publish_session_evidence() {
        assert_failed_hello_attempt_does_not_publish(AGENT_SUBSCRIBE_CONVERSATION_METHOD).await;
    }

    #[tokio::test]
    async fn invalid_matching_snapshot_does_not_claim_schema_fingerprint() {
        let mut invalid = conversation_snapshot(SESSION_A, 2, Vec::new());
        invalid["sessionId"] = json!(SESSION_B);
        invalid["invalidOnlyKey"] = json!(true);
        let config = PeerConfig {
            conversation_snapshot: Some(invalid),
            ..single_workspace_config()
        };
        let (manager, _peer) = manager_with(config).await;
        manager.bind(&key(SESSION_A)).await.expect("订阅 ACK 成功");
        let after_invalid = manager.host_evidence();
        let (after_valid, expected) = {
            let mut inner = lock(&manager.shared.state);
            let subscription = inner
                .sessions
                .get(SESSION_A)
                .unwrap()
                .projection
                .subscription_id()
                .unwrap()
                .to_owned();
            let valid = conversation_snapshot(SESSION_A, 3, Vec::new());
            let mut expected = SchemaShape {
                hello_keys: inner.schema_shape.hello_keys.clone(),
                ..Default::default()
            };
            expected.observe_snapshot(&valid);
            inner.handle_conversation_frame(
                SESSION_A,
                test_wire(
                    &format!("{CONVERSATION_TOPIC_PREFIX}{SESSION_A}"),
                    &subscription,
                    json!({"kind": "snapshot", "snapshot": valid}),
                ),
            );
            (inner.schema_shape.fingerprint(), expected.fingerprint())
        };
        assert!(!after_invalid.schema_known, "无效快照不得被应用");
        assert!(
            after_invalid.schema_fingerprint.is_none(),
            "无效快照不得占据指纹"
        );
        assert!(expected.is_some());
        assert_eq!(after_valid, expected, "后续有效快照应建立自身指纹");
    }

    /// 坏快照（CRC 故障）不算 schema 已识别：hello 已过但 schema_known 仍为 false。
    #[tokio::test]
    async fn schema_fault_does_not_mark_schema_known() {
        let host_build: HostBuildProbe = Arc::new(|| Some("3.16.2.8769".to_owned()));
        let config = PeerConfig {
            fragmented_snapshot: true,
            fragment_checksum_override: Some("00000000".to_owned()),
            conversation_snapshot: Some(conversation_snapshot(SESSION_A, 7, Vec::new())),
            ..single_workspace_config()
        };
        let (manager, _peer) = manager_with_host_build(config, host_build).await;
        manager.bind(&key(SESSION_A)).await.expect("bind");
        let evidence = manager.host_evidence();
        assert!(evidence.hello_known, "hello 本身已通过校验");
        assert!(!evidence.schema_known, "坏快照不得冒充 schema 已识别");
    }

    // =======================================================================
    // T3：接口形状采集（observe 只存形状布尔；invalidate 全清）
    // =======================================================================

    /// brief Step 1 逐字用例：pending 形状（multiSelect / isOther）→ 形状位。
    #[test]
    fn pending_shape_records_multi_and_free_text() {
        let mut ev = ZcodeInterfaceEvidence::default();
        ev.observe_pending(json!({
            "kind": "user_input",
            "questions": [{ "multiSelect": true, "isOther": true }]
        }));
        assert!(ev.has_user_input_pending);
        assert!(ev.has_multi_select);
        assert!(ev.has_free_text);
    }

    /// brief Step 1 逐字用例：invalidate 把形状位全部清空。
    #[test]
    fn invalidate_clears_interface_evidence() {
        let mut ev = ZcodeInterfaceEvidence {
            method_send: true,
            has_active_work: true,
            ..Default::default()
        };
        ev.invalidate();
        assert!(!ev.method_send);
        assert!(!ev.has_active_work);
    }

    /// 外部评审 P1-3：schema 形状指纹只哈希**键名骨架**（hello/snapshot/config/
    /// pending 卡的顶层键集），绝不哈希值——同形状不同正文/不同值 → 同指纹；
    /// 形状变化（新增/删除顶层键）→ 不同指纹；未观测 → None。
    #[test]
    fn schema_shape_fingerprint_hashes_keys_not_values() {
        let mut a = SchemaShape::default();
        a.observe_hello(&json!({"kind": "hello", "protocolVersion": 3, "connectionId": "c-1"}));
        a.observe_snapshot(&json!({
            "revision": 1, "seq": 1, "logEpoch": "e1",
            "control": {"activeWorks": []},
            "pendingInteractions": [{"kind": "userInput", "payload": {"questions": [{"question": "SECRET-A"}]}}],
            "config": {"provider": "p", "model": "m", "thought": "t"}
        }));
        let fa = a.fingerprint().expect("观测后有指纹");

        // 同形状、不同值/正文（连接 id、revision、题干、模型名全不同）→ 同指纹。
        let mut b = SchemaShape::default();
        b.observe_hello(&json!({"kind": "hello", "protocolVersion": 3, "connectionId": "c-99"}));
        b.observe_snapshot(&json!({
            "revision": 77, "seq": 9, "logEpoch": "e9",
            "control": {"activeWorks": [{"foregroundExecutionId": "x"}]},
            "pendingInteractions": [{"kind": "permission", "payload": {"questions": [{"question": "SECRET-B"}]}}],
            "config": {"provider": "q", "model": "n", "thought": "u"}
        }));
        assert_eq!(a.fingerprint(), b.fingerprint(), "值变化不改形状指纹");

        // 形状变化：snapshot 多一个顶层键 → 不同指纹。
        let mut c = SchemaShape::default();
        c.observe_hello(&json!({"kind": "hello", "protocolVersion": 3, "connectionId": "c-1"}));
        c.observe_snapshot(&json!({
            "revision": 1, "seq": 1, "logEpoch": "e1",
            "control": {"activeWorks": []},
            "pendingInteractions": [],
            "config": {"provider": "p", "model": "m", "thought": "t"},
            "attachments": []
        }));
        assert_ne!(a.fingerprint(), c.fingerprint(), "顶层键集变化改指纹");

        // config 子形状变化（多 thoughtLevels 键）→ 不同指纹。
        let mut d = SchemaShape::default();
        d.observe_hello(&json!({"kind": "hello", "protocolVersion": 3, "connectionId": "c-1"}));
        d.observe_snapshot(&json!({
            "revision": 1, "seq": 1, "logEpoch": "e1",
            "control": {"activeWorks": []},
            "pendingInteractions": [],
            "config": {"provider": "p", "model": "m", "thought": "t", "thoughtLevels": ["x"]}
        }));
        assert_ne!(a.fingerprint(), d.fingerprint(), "config 子形状变化改指纹");

        // 复审轮 Important 回归钉：pending 卡有无 / 首卡题型 / payload 形状都**不**
        // 改指纹——会话状态不属于协议形状，否则同宿主跨重启账本分裂。
        let mut e = SchemaShape::default();
        e.observe_hello(&json!({"kind": "hello", "protocolVersion": 3, "connectionId": "c-1"}));
        e.observe_snapshot(&json!({
            "revision": 1, "seq": 1, "logEpoch": "e1",
            "control": {"activeWorks": []},
            "pendingInteractions": [],
            "config": {"provider": "p", "model": "m", "thought": "t"}
        }));
        assert_eq!(a.fingerprint(), e.fingerprint(), "有卡/无卡同指纹");
        let mut f = SchemaShape::default();
        f.observe_hello(&json!({"kind": "hello", "protocolVersion": 3, "connectionId": "c-1"}));
        f.observe_snapshot(&json!({
            "revision": 1, "seq": 1, "logEpoch": "e1",
            "control": {"activeWorks": []},
            "pendingInteractions": [{"kind": "permission", "payload": {"command": "rm", "options": []}, "extra": 1}],
            "config": {"provider": "p", "model": "m", "thought": "t"}
        }));
        assert_eq!(
            a.fingerprint(),
            f.fingerprint(),
            "卡题型/payload 形状同指纹"
        );

        // 指纹是定长十六进制 id 形状，不含任何原文片段。
        assert_eq!(fa.len(), 16);
        assert!(fa.chars().all(|ch| ch.is_ascii_hexdigit()));
        assert!(!fa.contains("SECRET"));

        // 未观测 → None；invalidate 回到未观测。
        assert!(SchemaShape::default().fingerprint().is_none());
        a.invalidate();
        assert!(a.fingerprint().is_none());
    }

    /// 外部评审 P1-3：桥把 hello + 首个有效 snapshot 的形状指纹暴露到
    /// `HostEvidence.schema_fingerprint`；invalidate 后清空。
    #[tokio::test]
    async fn host_evidence_carries_schema_fingerprint_after_hello_and_snapshot() {
        let config = PeerConfig {
            workspaces: vec![workspace_entry(WS_A, Some("ws-a-identity"), "A")],
            tasks: vec![task_row(WS_A, SESSION_A, "hi")],
            conversation_snapshot: Some(conversation_snapshot(SESSION_A, 2, Vec::new())),
            ..PeerConfig::default()
        };
        let (manager, _peer) = manager_with(config).await;
        assert!(
            manager.host_evidence().schema_fingerprint.is_none(),
            "握手前无 schema 形状"
        );
        let _target = manager.bind(&key(SESSION_A)).await.expect("bind");
        let after = manager.host_evidence();
        let fingerprint = after.schema_fingerprint.expect("hello+snapshot 后有指纹");
        assert_eq!(fingerprint.len(), 16);
        // 换代全清。
        manager.invalidate(2).await;
        assert!(manager.host_evidence().schema_fingerprint.is_none());
    }

    /// 含真实感正文（题干/选项/命令/答案）的样本过 observe 后**只有形状位**变化：
    /// 与全量布尔面逐字段相等——本类型 12 个字段全是 bool，相等断言即证明
    /// 正文（题目、选项、命令、答案）无处可存（spec R3「只记录存在性与形状」）。
    #[test]
    fn observed_evidence_stays_shape_only_and_never_stores_content() {
        let mut ev = ZcodeInterfaceEvidence::default();
        // wire 卡形（kind 顶层 + payload 包装）携带机密正文：只允许点亮形状位。
        ev.observe_pending(json!({
            "interactionId": "pi-secret-1",
            "kind": "userInput",
            "payload": {
                "kind": "userInput",
                "prompt": "机密题干：请选择部署区域？",
                "freeText": true,
                "questions": [{
                    "question": "机密题干：请选择部署区域？",
                    "header": "Region",
                    "multiSelect": true,
                    "options": [{"value": "secret-option", "label": "机密选项"}]
                }],
                "options": [{"optionId": "allowOnce", "label": "机密审批项"}]
            }
        }));
        // snapshot 帧（logical frame 包装）携带机密命令与档位：同样只点亮形状位。
        ev.observe_conversation_frame(&json!({
            "topic": "conversation/sess_x",
            "subscriptionId": "sub-1",
            "fromSeq": 0u64,
            "toSeq": 1u64,
            "payload": {
                "kind": "snapshot",
                "snapshot": {
                    "control": {"activeWorks": [
                        {"kind": "primaryTurn", "foregroundExecutionId": "E-1", "command": "secret-cmd"}
                    ]},
                    "pendingInteractions": [],
                    "config": {
                        "provider": "secret-provider",
                        "model": "secret-model",
                        "thoughtLevels": ["secret-level"]
                    }
                }
            }
        }));
        assert_eq!(
            ev,
            ZcodeInterfaceEvidence {
                has_user_input_pending: true,
                has_multi_select: true,
                has_free_text: true,
                has_active_work: true,
                has_thought_levels: true,
                ..ZcodeInterfaceEvidence::default()
            },
            "证据必须只有形状位差异，正文字段不存在（12 个 bool 逐字段比对）"
        );
    }

    /// hello 方法存在性：显式方法表按成员判定；无表时只对已校验的 v4 协议面
    /// 背书（hello 校验通过才会走到 observe）；未知协议不背书。
    #[test]
    fn hello_records_method_existence() {
        // 显式方法表：成员判定，缺席方法保持 false。
        let mut ev = ZcodeInterfaceEvidence::default();
        ev.observe_hello(&json!({
            "kind": "hello",
            "protocolVersion": 3u64,
            "methods": ["sendConversationCommandV4", "resolveInteraction", "stop"]
        }));
        assert!(ev.method_send);
        assert!(ev.method_resolve_interaction);
        assert!(ev.method_stop);
        assert!(!ev.method_selection_get);
        assert!(!ev.method_selection_switch);

        // 无显式方法表：v4/3 协议面本身携带五条控制方法（合同钉源 + 实机探针）。
        let mut ev = ZcodeInterfaceEvidence::default();
        ev.observe_hello(&json!({
            "kind": "hello",
            "protocolVersion": 3u64,
            "connectionId": "synthetic-connection-0001"
        }));
        assert!(ev.method_send);
        assert!(ev.method_resolve_interaction);
        assert!(ev.method_stop);
        assert!(ev.method_selection_get);
        assert!(ev.method_selection_switch);

        // 非 v4 协议（未取证面）不得背书任何方法。
        let mut ev = ZcodeInterfaceEvidence::default();
        ev.observe_hello(&json!({"kind": "hello", "protocolVersion": 2u64}));
        assert!(!ev.method_send);
        assert!(!ev.method_resolve_interaction);
        assert!(!ev.method_stop);
        assert!(!ev.method_selection_get);
        assert!(!ev.method_selection_switch);
    }

    /// 桥级端到端：握手（v4 协议面方法位）+ 快照（问答卡/审批卡/扁平档位）+
    /// control 增量（activeWorks）+ 选择目录（getView）→ 形状位逐步置位；
    /// 换代（invalidate）全清。
    #[tokio::test]
    async fn bridge_collects_interface_evidence_and_invalidate_clears_it() {
        const PROVIDER: &str = "synthetic-provider";
        const SUB: &str = "conv-sub-synthetic-1";
        let mut snapshot = conversation_snapshot(
            SESSION_A,
            2,
            vec![
                ask_user_question_card("pi-single"),
                multi_select_card("pi-multi"),
                mixed_free_text_card("pi-free"),
                permission_card("pi-permission"),
            ],
        );
        snapshot["config"] = json!({
            "provider": PROVIDER,
            "model": "synthetic-model-a",
            "thought": "low",
            "thoughtLevels": ["low", "high"],
        });
        let config = PeerConfig {
            workspaces: vec![workspace_entry(WS_A, Some("ws-a-identity"), "A")],
            tasks: vec![task_row(WS_A, SESSION_A, "hi")],
            conversation_snapshot: Some(snapshot),
            model_selection_view: Some(json!({
                "providers": [
                    {"providerId": "acct-other", "models": [{"modelId": "other-1"}]},
                    {"providerId": PROVIDER, "models": [
                        {"modelId": "synthetic-model-a", "config": {"optionSpecs": {"reasoningLevel": {"values": ["low", "high"]}}}}
                    ]}
                ]
            })),
            ..PeerConfig::default()
        };
        let (manager, peer) = manager_with(config).await;

        let before = manager.host_evidence().interface_evidence();
        assert_eq!(
            before,
            ZcodeInterfaceEvidence::default(),
            "bind 前接口形状证据全空"
        );

        let target = manager.bind(&key(SESSION_A)).await.expect("bind");
        manager.session(&target).await.expect("session");
        let after_bind = manager.host_evidence().interface_evidence();
        // hello（v4 协议面）→ 五个方法位。
        assert!(after_bind.method_send, "v4 协议面 send 方法");
        assert!(
            after_bind.method_resolve_interaction,
            "v4 协议面 resolve 方法"
        );
        assert!(after_bind.method_stop, "v4 协议面 stop 方法");
        assert!(
            after_bind.method_selection_get,
            "v4 协议面 selection.get 方法"
        );
        assert!(
            after_bind.method_selection_switch,
            "v4 协议面 selection.switch 方法"
        );
        // 基线快照 → pending 形状 + 扁平档位；activeWorks 为空不置位。
        assert!(after_bind.has_user_input_pending, "问答卡在场");
        assert!(after_bind.has_multi_select, "multiSelect=true 的题在场");
        assert!(after_bind.has_free_text, "freeText=true 的卡在场");
        assert!(after_bind.has_permission_pending, "审批卡在场");
        assert!(after_bind.has_thought_levels, "快照扁平档位在场");
        assert!(!after_bind.has_active_work, "基线快照 activeWorks 为空");
        assert!(!after_bind.has_model_catalog, "尚未读目录");

        // control 增量：activeWorks 非空 → 打断形状。
        let active_works = json!([{"kind": "primaryTurn", "foregroundExecutionId": "E-1"}]);
        push_control_delta_on(&peer, SESSION_A, SUB, 1, 2, Some(3), active_works).await;
        let with_work = manager.host_evidence().interface_evidence();
        assert!(with_work.has_active_work, "运行回合在场");

        // 选择目录：getView 应答（只认当前 provider）→ 目录形状。
        let (_, selection) = SelectionPort::load(manager.as_ref(), &target)
            .await
            .expect("load");
        assert_eq!(selection.provider, PROVIDER);
        let with_catalog = manager.host_evidence().interface_evidence();
        assert!(with_catalog.has_model_catalog, "当前 provider 目录非空");

        // 换代（invalidate）：接口形状证据与握手证据一并全清。
        manager.invalidate(2).await;
        let reset = manager.host_evidence().interface_evidence();
        assert_eq!(reset, ZcodeInterfaceEvidence::default(), "换代后全清");
    }

    /// 其他账号 provider 的目录绝不背书 `has_model_catalog`（观察只认当前会话
    /// provider，与 `parse_selection_view` 的过滤纪律一致）。
    #[tokio::test]
    async fn selection_catalog_evidence_ignores_other_providers() {
        let config = PeerConfig {
            workspaces: vec![workspace_entry(WS_A, Some("ws-a-identity"), "A")],
            tasks: vec![task_row(WS_A, SESSION_A, "hi")],
            conversation_snapshot: Some(conversation_snapshot(SESSION_A, 2, Vec::new())),
            // 目录只有其他账号 provider（有模型条目）：
            model_selection_view: Some(json!({
                "providers": [
                    {"providerId": "acct-other", "models": [
                        {"modelId": "other-1", "config": {"optionSpecs": {"reasoningLevel": {"values": ["x"]}}}}
                    ]}
                ]
            })),
            ..PeerConfig::default()
        };
        let (manager, _peer) = manager_with(config).await;
        let target = manager.bind(&key(SESSION_A)).await.expect("bind");
        // load 成功（退化为当前模型 + 快照档位），但目录形状不背书其他账号。
        let (_, _selection) = SelectionPort::load(manager.as_ref(), &target)
            .await
            .expect("load");
        let evidence = manager.host_evidence().interface_evidence();
        assert!(
            !evidence.has_model_catalog,
            "其他账号 provider 的目录不得置位 has_model_catalog"
        );
        assert!(
            !evidence.has_thought_levels,
            "其他账号 provider 的档位不得置位 has_thought_levels"
        );
    }

    /// 外部评审 C1：目录读必须在执行闸**之前**可用——`ensure_selection_catalog`
    /// 惰性单飞地取 getView 目录（不经过能力闸），否则 shipped confirmed / 接口
    /// 候选的 model/thought 永远采不到 `has_model_catalog`（enabled=false → 写闸
    /// 挡住 load → 永远 enabled=false 的自锁）。成功后目录写回投影 selection。
    #[tokio::test]
    async fn ensure_selection_catalog_collects_shapes_without_capability_gate() {
        const PROVIDER: &str = "synthetic-provider";
        let config = PeerConfig {
            workspaces: vec![workspace_entry(WS_A, Some("ws-a-identity"), "A")],
            tasks: vec![task_row(WS_A, SESSION_A, "hi")],
            conversation_snapshot: Some(conversation_snapshot(SESSION_A, 2, Vec::new())),
            model_selection_view: Some(json!({
                "providers": [
                    {"providerId": PROVIDER, "models": [
                        {"modelId": "synthetic-model-a", "config": {"optionSpecs": {"reasoningLevel": {"values": ["low", "high"]}}}},
                        {"modelId": "synthetic-model-b", "config": {"optionSpecs": {"reasoningLevel": {"values": ["low"]}}}}
                    ]}
                ]
            })),
            ..PeerConfig::default()
        };
        let (manager, _peer) = manager_with(config).await;
        let target = manager.bind(&key(SESSION_A)).await.expect("bind");

        // 闸前基线：目录形状缺席——这正是旧世界的自锁点。
        assert!(
            !manager
                .host_evidence()
                .interface_evidence()
                .has_model_catalog
        );

        // 惰性目录读：不经任何能力闸。
        manager.ensure_selection_catalog(SESSION_A).await;

        let evidence = manager.host_evidence().interface_evidence();
        assert!(evidence.has_model_catalog, "闸前目录形状已采集");
        assert!(evidence.has_thought_levels, "档位形状已采集");

        // 目录写回投影：模型/档位下拉的数据源（绝不只留扁平快照 config）。
        let view = manager.session(&target).await.expect("session");
        let selection = view.selection.expect("selection 回写");
        let ids: Vec<&str> = selection
            .models
            .iter()
            .map(|choice| choice.model_id.as_str())
            .collect();
        assert_eq!(ids, ["synthetic-model-a", "synthetic-model-b"]);
    }

    /// 外部评审 C1：懒触发闸——未 bind（无会话在册）零 RPC；同一 revision 只尝试
    /// 一次（失败也记尝试位）；revision 前进后才允许再次尝试（绝不打爆宿主）。
    #[tokio::test]
    async fn ensure_selection_catalog_is_lazy_once_per_revision() {
        const SUB: &str = "conv-sub-synthetic-1";
        // 无 model_selection_view：getView 应答不认识 → load 失败（仍记尝试位）。
        let config = PeerConfig {
            workspaces: vec![workspace_entry(WS_A, Some("ws-a-identity"), "A")],
            tasks: vec![task_row(WS_A, SESSION_A, "hi")],
            conversation_snapshot: Some(conversation_snapshot(SESSION_A, 2, Vec::new())),
            ..PeerConfig::default()
        };
        let (manager, peer) = manager_with(config).await;
        let attempts = || command_frames(&peer, MODEL_SELECTION_GET_VIEW_METHOD).len();

        // 未 bind：零 RPC。
        manager.ensure_selection_catalog(SESSION_A).await;
        assert_eq!(attempts(), 0, "无会话在册不触发目录读");

        // bind 后：第一次调用尝试 getView（失败也记位）。
        let _target = manager.bind(&key(SESSION_A)).await.expect("bind");
        manager.ensure_selection_catalog(SESSION_A).await;
        assert_eq!(attempts(), 1, "本 revision 恰一次目录读");

        // 同 revision 重复触发：缓存闸挡住，零新 RPC。
        manager.ensure_selection_catalog(SESSION_A).await;
        assert_eq!(attempts(), 1, "同 revision 不重试");

        // revision 前进（新快照注入）→ 允许再次尝试。
        push_pending_snapshot_on(&peer, SESSION_A, SUB, 3, Vec::new()).await;
        manager.ensure_selection_catalog(SESSION_A).await;
        assert_eq!(attempts(), 2, "revision 前进后允许再次尝试");
    }

    #[tokio::test]
    async fn missing_seq_triggers_readonly_resync() {
        let config = PeerConfig {
            workspaces: vec![workspace_entry(WS_A, None, "A")],
            tasks: vec![task_row(WS_A, SESSION_A, "hi")],
            conversation_snapshot: Some(conversation_snapshot(SESSION_A, 2, Vec::new())),
            gap_after_frames: Some(4),
            resync_snapshot: Some(conversation_snapshot(
                SESSION_A,
                11,
                vec![permission_card("pi-synthetic-after-resync")],
            )),
            ..PeerConfig::default()
        };
        let (manager, peer) = manager_with(config).await;
        let target = manager.bind(&key(SESSION_A)).await.expect("bind");
        // 第 5 帧（首个快照）物理 seq 跳号 → 该帧丢弃、投影不新鲜。
        let stale = manager.peek_view(SESSION_A).expect("bound");
        assert!(!stale.ready);
        assert_eq!(stale.revision, None);

        // 读取面触发只读重订阅（不是任何 v4 写命令）。
        let resynced = manager.session(&target).await.expect("session");
        assert!(resynced.ready);
        assert_eq!(resynced.revision, Some(11));
        assert_eq!(resynced.pending.len(), 1);
        assert_eq!(manager.session_stats(SESSION_A).expect("stats").resyncs, 1);

        let subscribes = channel_frames(&peer)
            .into_iter()
            .filter(|frame| frame.method.as_deref() == Some(AGENT_SUBSCRIBE_CONVERSATION_METHOD))
            .count();
        assert_eq!(
            subscribes, 2,
            "initial subscribe + one read-only resubscribe"
        );
    }

    #[tokio::test]
    async fn old_generation_is_stale_for_reads_and_calls() {
        let (manager, _peer) = manager_with(basic_config()).await;
        let target = manager.bind(&key(SESSION_A)).await.expect("bind");
        assert_eq!(target.generation, 1);
        manager.invalidate(2).await;
        assert!(manager
            .session(&target)
            .await
            .expect_err("old generation session")
            .is(codes::STALE_GENERATION));
        assert!(manager
            .call(&target, AGENT_CHANNEL, "syntheticRead", vec![])
            .await
            .expect_err("old generation call")
            .is(codes::STALE_GENERATION));

        // 新代际必须重新绑定（旧映射不授权新连接）。
        let rebound = manager.bind(&key(SESSION_A)).await.expect("rebind");
        assert_eq!(rebound.generation, 2);
    }

    #[tokio::test]
    async fn bridge_call_uses_bridge_generation() {
        let (manager, _peer) = manager_with(basic_config()).await;
        let bound = manager.bind(&key(SESSION_A)).await.expect("bind");
        let bridge_generation = bound.generation;

        // 公开代际被覆写、但没有 bridge_generation：桥按投影代际判旧 → stale。
        let mut public_only = bound.clone();
        public_only.generation = bridge_generation + 100;
        assert!(manager
            .call(
                &public_only,
                AGENT_CHANNEL,
                "syntheticRead",
                vec![json!({})],
            )
            .await
            .expect_err("公开代际不得冒充桥代际")
            .is(codes::STALE_GENERATION));

        // Hub 盖好的目标：公开代际分叉，桥内 call/session/精确绑定一律按 bridge_generation。
        let mut stamped = bound.clone();
        stamped.bridge_generation = Some(bridge_generation);
        stamped.generation = bridge_generation + 100;
        let body = manager
            .call(&stamped, AGENT_CHANNEL, "syntheticRead", vec![json!({})])
            .await
            .expect("按桥代际必须可读");
        assert_eq!(body, json!({"method": "syntheticRead"}));
        let view = manager
            .session(&stamped)
            .await
            .expect("按桥代际必须可读投影");
        assert_eq!(view.session_id, SESSION_A);
        assert!(
            manager.exact_session_bound(&stamped),
            "精确绑定复核按桥代际"
        );
    }

    #[tokio::test]
    async fn missing_workspace_identity_is_not_invented() {
        let config = PeerConfig {
            workspaces: vec![workspace_entry(WS_A, None, "A")],
            tasks: vec![task_row(WS_A, SESSION_A, "hi")],
            ..PeerConfig::default()
        };
        let (manager, peer) = manager_with(config).await;
        let target = manager.bind(&key(SESSION_A)).await.expect("bind");
        assert_eq!(target.workspace_identity, None);
        assert_eq!(target.workspace_key, WS_A);

        let frames = channel_frames(&peer);
        let listen = frames
            .iter()
            .find(|frame| frame.method.as_deref() == Some(AGENT_CONVERSATION_FRAME_EVENT))
            .expect("conversation listen");
        assert_eq!(listen.body["workspacePath"], json!(WS_A));
        assert!(listen.body.get("workspaceIdentity").is_none());
        let subscribe = frames
            .iter()
            .find(|frame| frame.method.as_deref() == Some(AGENT_SUBSCRIBE_CONVERSATION_METHOD))
            .expect("conversation subscribe");
        assert!(subscribe.body[0].get("workspaceIdentity").is_none());
    }

    #[tokio::test]
    async fn call_requires_ready_and_returns_bridge_body() {
        let config = PeerConfig {
            conversation_snapshot: None,
            ..basic_config()
        };
        let (manager, peer) = manager_with(config).await;
        let target = manager.bind(&key(SESSION_A)).await.expect("bind");
        assert!(manager
            .call(&target, AGENT_CHANNEL, "syntheticRead", vec![])
            .await
            .expect_err("no snapshot yet")
            .is(codes::NOT_READY));
        assert!(channel_frames(&peer)
            .iter()
            .all(|frame| frame.method.as_deref() != Some("syntheticRead")));

        let (ready_manager, ready_peer) = manager_with(basic_config()).await;
        let ready_target = ready_manager.bind(&key(SESSION_A)).await.expect("bind");
        let body = ready_manager
            .call(
                &ready_target,
                AGENT_CHANNEL,
                "syntheticRead",
                vec![json!({})],
            )
            .await
            .expect("read call");
        assert_eq!(body, json!({"method": "syntheticRead"}));
        let calls = channel_frames(&ready_peer)
            .into_iter()
            .filter(|frame| frame.method.as_deref() == Some("syntheticRead"))
            .count();
        assert_eq!(calls, 1);
    }

    #[tokio::test]
    async fn foreign_bridge_frames_are_ignored() {
        let (manager, peer) = manager_with(basic_config()).await;
        let target = manager.bind(&key(SESSION_A)).await.expect("bind");
        let before = manager.peek_view(SESSION_A).expect("bound");

        // 未知 bridgeSessionId 的合法帧：静默丢弃，不碰已绑定投影。
        let forged = encode_frame(
            &RpcIdentity::new("tuvis-bridge-foreign-0001"),
            1,
            1,
            &channel_message(
                json!([RESPONSE_TYPE_EVENT_FIRE, 7]),
                &test_wire(
                    &format!("{CONVERSATION_TOPIC_PREFIX}{SESSION_A}"),
                    "conv-sub-synthetic-1",
                    json!({
                        "kind": "snapshot",
                        "snapshot": conversation_snapshot(SESSION_A, 99, Vec::new())
                    }),
                ),
            ),
        )
        .expect("forged frame");
        manager
            .on_data(forged)
            .await
            .expect("ignore foreign bridge");

        let after = manager.peek_view(SESSION_A).expect("bound");
        assert_eq!(after.revision, before.revision);
        assert_eq!(after.session_id, target.session_id);
        assert!(!peer.sent().is_empty());
    }

    /// 换代后（Hub 的 Data-lag 失效/KICKED 冲突都走同一条 `invalidate` 路径）：
    /// 旧 `bridgeSessionId` 的迟到合法帧必须被忽略、不得复活旧投影；重新 bind 必须
    /// 开一条**新**桥（bridge id 单调递增）。
    #[tokio::test]
    async fn invalidate_drops_old_bridge_frames_and_rebind_uses_fresh_bridge() {
        let config = PeerConfig {
            // 重新订阅需要一份快照，重绑后才能恢复 ready。
            resync_snapshot: Some(conversation_snapshot(SESSION_A, 5, Vec::new())),
            ..basic_config()
        };
        let (manager, peer) = manager_with(config).await;
        let _first = manager.bind(&key(SESSION_A)).await.expect("bind");
        let old_bridge = peer.session_bridge_id(SESSION_A);
        assert!(
            manager.peek_view(SESSION_A).expect("bound").ready,
            "初始快照已就绪"
        );

        // Hub Data 溢出（apply_relay_lag）与 KICKED 冲突都推进投影代际并作废旧桥。
        manager.invalidate(2).await;
        assert!(manager.peek_view(SESSION_A).is_none(), "换代必须释放旧投影");

        // 旧桥的迟到快照（revision 99）：若旧桥未被作废，它会把投影复活成 revision 99。
        let stale = encode_frame(
            &RpcIdentity::new(&old_bridge),
            1,
            1,
            &channel_message(
                json!([RESPONSE_TYPE_EVENT_FIRE, 7]),
                &test_wire(
                    &format!("{CONVERSATION_TOPIC_PREFIX}{SESSION_A}"),
                    "conv-sub-synthetic-1",
                    json!({
                        "kind": "snapshot",
                        "snapshot": conversation_snapshot(SESSION_A, 99, Vec::new())
                    }),
                ),
            ),
        )
        .expect("stale frame");
        manager
            .on_data(stale)
            .await
            .expect("旧 bridgeSessionId 按未知桥忽略");
        assert!(
            manager.peek_view(SESSION_A).is_none(),
            "旧 bridgeSessionId 的迟到帧不得复活投影"
        );

        let second = manager.bind(&key(SESSION_A)).await.expect("rebind");
        let new_bridge = peer.session_bridge_id(SESSION_A);
        assert_ne!(new_bridge, old_bridge, "重新 bind 必须开新桥");
        assert!(
            bridge_ordinal(&new_bridge) > bridge_ordinal(&old_bridge),
            "新 bridge id 必须单调递增（{old_bridge} -> {new_bridge}）"
        );
        let view = manager.session(&second).await.expect("session");
        assert!(view.ready, "重绑后由 resync 快照恢复 ready");
        assert_eq!(view.revision, Some(5), "新投影来自新桥的快照");
    }

    fn bridge_ordinal(bridge_id: &str) -> u32 {
        u32::from_str_radix(
            bridge_id
                .strip_prefix("tuvis-bridge-")
                .expect("bridge id prefix"),
            16,
        )
        .expect("bridge id hex")
    }

    #[tokio::test]
    async fn refused_bridge_open_maps_to_not_ready() {
        let config = PeerConfig {
            refuse_open: true,
            ..basic_config()
        };
        let (manager, peer) = manager_with(config).await;
        assert!(manager
            .bind(&key(SESSION_A))
            .await
            .expect_err("refused")
            .is(codes::NOT_READY));
        assert!(channel_frames(&peer).is_empty());
    }

    #[tokio::test]
    async fn bind_rejects_empty_or_padded_ids() {
        let (manager, _peer) = manager_with(basic_config()).await;
        assert!(manager.bind(&key("")).await.is_err());
        assert!(manager.bind(&key("   ")).await.is_err());
        assert!(manager
            .bind(&key(&format!(" {SESSION_A} ")))
            .await
            .expect_err("verbatim ids only")
            .is(codes::NO_SESSION));
    }

    // =======================================================================
    // Fix round 1
    // =======================================================================

    async fn wait_until(mut condition: impl FnMut() -> bool, what: &str) {
        for _ in 0..1000 {
            if condition() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        panic!("等待条件超时：{what}");
    }

    async fn manager_with_limits(
        config: PeerConfig,
        limits: BridgeLimits,
    ) -> (Arc<BridgeManager>, Arc<Peer>) {
        let peer = Peer::new(config);
        let manager = Arc::new(BridgeManager::with_timing_limits(
            peer.clone(),
            BridgeTiming::test(),
            limits,
        ));
        peer.attach(&manager);
        manager.invalidate(1).await;
        (manager, peer)
    }

    fn single_workspace_config() -> PeerConfig {
        PeerConfig {
            workspaces: vec![workspace_entry(WS_A, Some("ws-a-identity"), "A")],
            tasks: vec![task_row(WS_A, SESSION_A, "hi")],
            conversation_snapshot: Some(conversation_snapshot(SESSION_A, 2, Vec::new())),
            ..PeerConfig::default()
        }
    }

    // -----------------------------------------------------------------------
    // C1：应用级 conversation 分片重组
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn conversation_topic_fragments_reassembled() {
        let config = PeerConfig {
            fragmented_snapshot: true,
            conversation_snapshot: Some(conversation_snapshot(
                SESSION_A,
                7,
                vec![permission_card("pi-synthetic-fragment-1")],
            )),
            ..single_workspace_config()
        };
        let (manager, _peer) = manager_with(config).await;
        let target = manager.bind(&key(SESSION_A)).await.expect("bind");
        let view = manager.session(&target).await.expect("session");
        assert!(view.ready);
        assert_eq!(view.revision, Some(7));
        assert_eq!(view.pending.len(), 1);
        assert_eq!(view.pending[0].interaction_id, "pi-synthetic-fragment-1");
        let stats = manager.session_stats(SESSION_A).expect("stats");
        assert!(stats.fragments_reassembled >= 1);
        assert_eq!(stats.fragment_faults, 0);
        assert_eq!(stats.resyncs, 0);
    }

    /// 首片已应用但逻辑帧尚未重组时，不得使用上一份 ready 投影写帧。
    #[tokio::test]
    async fn c01_incomplete_physical_fragment_blocks_write_until_reassembled() {
        let (manager, peer) = manager_with(basic_config()).await;
        let target = manager.bind(&key(SESSION_A)).await.unwrap();
        assert!(manager.session(&target).await.unwrap().ready);
        let bridge = peer.session_bridge_id(SESSION_A);
        let listen = peer.listen_id(&bridge);
        let topic = format!("{CONVERSATION_TOPIC_PREFIX}{SESSION_A}");
        // 激活订阅 ID 以本地投影为准（bind 可能经历重订阅，计数不一定是 1）。
        let sub_owned = {
            let inner = lock(&manager.shared.state);
            inner
                .sessions
                .get(SESSION_A)
                .and_then(|entry| entry.projection.subscription_id().map(str::to_owned))
                .expect("active conversation subscription")
        };
        let _sub: &str = sub_owned.as_str();
        let wire = test_wire(
            &topic,
            "conv-sub-synthetic-1",
            json!({
                "kind": "snapshot", "snapshot": conversation_snapshot(SESSION_A, 42, Vec::new())
            }),
        );
        let channel = channel_message(json!([RESPONSE_TYPE_EVENT_FIRE, listen]), &wire);
        let split = channel.len() / 2;
        let (seq_base, message_seq) = {
            let inner = lock(&manager.shared.state);
            let state = inner.bridges.get(&bridge).unwrap();
            (state.last_seq.unwrap_or(0), state.last_message_seq + 1)
        };
        let template = encode_frame(
            &RpcIdentity::new(&bridge),
            seq_base + 1,
            message_seq,
            &channel,
        )
        .unwrap();
        let fragments: Vec<_> = [&channel[..split], &channel[split..]]
            .iter()
            .enumerate()
            .map(|(index, chunk)| {
                let mut payload = template.clone();
                payload["seq"] = json!(seq_base + 1 + index as u64);
                payload["fragmentIndex"] = json!(index);
                payload["fragmentCount"] = json!(2);
                payload["messageBytes"] = json!(channel.len());
                payload["checksum"]["value"] = json!(crc32_hex(&channel));
                payload["dataBase64"] =
                    json!(base64::engine::general_purpose::STANDARD.encode(chunk));
                payload
            })
            .collect();
        manager
            .on_data(fragments[0].clone())
            .await
            .expect("首片可接收");
        let writes = || {
            channel_frames(&peer)
                .iter()
                .filter(|frame| frame.method.as_deref() == Some("c01FragmentWrite"))
                .count()
        };
        let before = writes();
        let result = manager
            .call(&target, AGENT_CHANNEL, "c01FragmentWrite", vec![])
            .await;
        assert!(result.is_err(), "半帧期间不得写：{result:?}");
        assert_eq!(writes(), before, "半帧期间必须零帧");
        manager
            .on_data(fragments[1].clone())
            .await
            .expect("末片可重组");
        assert!(manager.peek_view(SESSION_A).unwrap().ready);
        // 手工注入分片绕过假宿主发帧器，推进其水位以免后续 ACK 被误判为旧帧。
        {
            let mut inner = peer.inner.lock().unwrap();
            inner.seq.insert(bridge.clone(), seq_base + 2);
            inner.message_seq.insert(bridge.clone(), message_seq);
        }
        manager
            .call(&target, AGENT_CHANNEL, "c01FragmentWrite", vec![])
            .await
            .expect("重组后写恢复");
        assert_eq!(writes(), before + 1);
    }

    /// 物理层回归（复审 #1）：同一条逻辑消息的所有物理分片共享 `messageSeq`，
    /// 只有物理 `seq` 逐片递增。旧实现把「`messageSeq` 不大于水位」整帧丢弃，
    /// 且首片到达就推进水位 → 第二片起被误判为重复，整条消息永远无法重组。
    #[tokio::test]
    async fn physical_fragments_sharing_message_seq_are_both_delivered() {
        const SUBSCRIPTION: &str = "conv-sub-synthetic-1";
        let config = PeerConfig {
            // 初始 bind 不下发快照：下面手工注入一条完整的物理分片消息。
            conversation_snapshot: None,
            ..single_workspace_config()
        };
        let (manager, peer) = manager_with(config).await;
        manager.bind(&key(SESSION_A)).await.expect("bind");
        let bridge = peer.session_bridge_id(SESSION_A);
        let listen = peer.listen_id(&bridge);
        let topic = format!("{CONVERSATION_TOPIC_PREFIX}{SESSION_A}");

        // 完整 logical snapshot（revision=42，带一张权限卡）。
        let wire = test_wire(
            &topic,
            SUBSCRIPTION,
            json!({
                "kind": "snapshot",
                "snapshot": conversation_snapshot(
                    SESSION_A,
                    42,
                    vec![permission_card("pi-physical-frag-1")],
                ),
            }),
        );
        // 一条 Channel 消息 = 一条逻辑消息，在**物理层**按字节切成两片：
        // 两片共享 messageSeq，fragmentIndex 0/1，物理 seq 连续递增。
        let channel = channel_message(json!([RESPONSE_TYPE_EVENT_FIRE, listen]), &wire);
        assert!(
            channel.len() > 1,
            "fixture must split into two non-empty chunks"
        );
        let split = (channel.len() / 2).max(1);
        let chunks = [&channel[..split], &channel[split..]];

        // 取桥当前已见水位：两片都必须严格大于它（否则会被物理 seq 去重挡掉）。
        let (seq_base, message_seq) = {
            let inner = lock(&manager.shared.state);
            let bridge_state = inner.bridges.get(&bridge).expect("bridge registered");
            (
                bridge_state.last_seq.unwrap_or(0),
                bridge_state.last_message_seq.saturating_add(1),
            )
        };
        let template = encode_frame(
            &RpcIdentity::new(&bridge),
            seq_base + 1,
            message_seq,
            &channel,
        )
        .expect("encode physical frame");
        let mut payloads = Vec::new();
        for (index, chunk) in chunks.iter().enumerate() {
            let mut payload = template.clone();
            payload["seq"] = json!(seq_base + 1 + index as u64);
            payload["fragmentIndex"] = json!(index);
            payload["fragmentCount"] = json!(2);
            payload["messageBytes"] = json!(channel.len());
            payload["checksum"]["value"] = json!(crc32_hex(&channel));
            payload["dataBase64"] = json!(base64::engine::general_purpose::STANDARD.encode(chunk));
            payloads.push(payload);
        }

        // 该逻辑消息（同桥同 messageSeq）的 ACK 计数：一条逻辑消息只允许一次。
        let acks = |peer: &Peer| {
            peer.sent()
                .into_iter()
                .filter(|payload| {
                    payload.get("zcode_type").and_then(Value::as_str) == Some("rpc-frame-ack")
                        && payload.get("bridgeSessionId").and_then(Value::as_str)
                            == Some(bridge.as_str())
                        && payload.get("ackMessageSeq").and_then(Value::as_u64) == Some(message_seq)
                })
                .count()
        };

        // 第一片只进入物理重组：半条消息绝不进册，也不得 ACK。
        manager
            .on_data(payloads[0].clone())
            .await
            .expect("first physical fragment accepted");
        assert!(
            !manager.peek_view(SESSION_A).expect("bound").ready,
            "half a logical message must not be ready"
        );
        // 让出若干次：若实现错误地对首片发 ACK，必须在这里可见。
        for _ in 0..3 {
            tokio::task::yield_now().await;
        }
        assert_eq!(acks(&peer), 0, "half a logical message must not be acked");

        // 第二片共享同一 messageSeq：旧实现会在这里静默丢弃。
        manager
            .on_data(payloads[1].clone())
            .await
            .expect("second physical fragment accepted");
        let view = manager.peek_view(SESSION_A).expect("bound");
        assert!(view.ready, "both physical fragments must be reassembled");
        assert_eq!(view.revision, Some(42));
        assert_eq!(view.pending.len(), 1);
        assert_eq!(view.pending[0].interaction_id, "pi-physical-frag-1");

        // 先等第一条 ACK 出现，再留稳定窗：若误发第二条（例如首片也 ACK），
        // 它必须在稳定窗内到达并被下面的精确计数抓住。
        wait_until(|| acks(&peer) >= 1, "logical message ack").await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(
            acks(&peer),
            1,
            "one logical message must be acked exactly once"
        );
        assert_eq!(
            manager
                .session_stats(SESSION_A)
                .expect("stats")
                .fragment_faults,
            0,
            "sharing messageSeq is not a fragment fault"
        );
    }

    #[tokio::test]
    async fn fragment_crc_fault_goes_unready() {
        let config = PeerConfig {
            fragmented_snapshot: true,
            fragment_checksum_override: Some("00000000".to_owned()),
            conversation_snapshot: Some(conversation_snapshot(SESSION_A, 7, Vec::new())),
            resync_snapshot: Some(conversation_snapshot(
                SESSION_A,
                26,
                vec![permission_card("pi-synthetic-after-fragment-fault")],
            )),
            ..single_workspace_config()
        };
        let (manager, _peer) = manager_with(config).await;
        let target = manager.bind(&key(SESSION_A)).await.expect("bind");
        let stale = manager.peek_view(SESSION_A).expect("bound");
        assert!(!stale.ready, "坏 checksum 不得进入 ready");
        assert_eq!(stale.revision, None);
        assert!(
            manager
                .session_stats(SESSION_A)
                .expect("stats")
                .fragment_faults
                >= 1
        );

        // 读面触发一次只读重同步（重同步快照为完整帧）。
        let recovered = manager.session(&target).await.expect("session");
        assert!(recovered.ready);
        assert_eq!(recovered.revision, Some(26));
        assert_eq!(recovered.pending.len(), 1);
        assert_eq!(manager.session_stats(SESSION_A).expect("stats").resyncs, 1);
    }

    #[tokio::test]
    async fn fragment_gap_and_duplicate_are_handled() {
        // 缺片（只有 index 0）：不得交付、不得 ready。
        let gap_config = PeerConfig {
            fragmented_snapshot: true,
            fragment_order: vec![0],
            conversation_snapshot: Some(conversation_snapshot(SESSION_A, 9, Vec::new())),
            ..single_workspace_config()
        };
        let (gap_manager, _gap_peer) = manager_with(gap_config).await;
        let gap_target = gap_manager.bind(&key(SESSION_A)).await.expect("bind");
        let gap_view = gap_manager.peek_view(SESSION_A).expect("bound");
        assert!(!gap_view.ready);
        assert_eq!(gap_view.revision, None);
        // 重订阅后仍无快照（fake 不下发）→ 保持不新鲜，绝不带半帧 ready。
        assert!(
            !gap_manager
                .session(&gap_target)
                .await
                .expect("session view")
                .ready
        );

        // 乱序 + 重复片（1,0,1）：仍应恰好重组一次并进册。
        let config = PeerConfig {
            fragmented_snapshot: true,
            fragment_order: vec![1, 0, 1],
            conversation_snapshot: Some(conversation_snapshot(
                SESSION_A,
                7,
                vec![permission_card("pi-synthetic-fragment-out-of-order")],
            )),
            ..single_workspace_config()
        };
        let (manager, _peer) = manager_with(config).await;
        let target = manager.bind(&key(SESSION_A)).await.expect("bind");
        let view = manager.session(&target).await.expect("session");
        assert!(view.ready);
        assert_eq!(view.pending.len(), 1);
        assert_eq!(
            manager
                .session_stats(SESSION_A)
                .expect("stats")
                .fragment_faults,
            0
        );
    }

    #[tokio::test]
    async fn resync_backoff_prevents_tight_loop() {
        let config = PeerConfig {
            fragmented_snapshot: true,
            fragmented_resync: true,
            fragment_checksum_override: Some("00000000".to_owned()),
            conversation_snapshot: Some(conversation_snapshot(SESSION_A, 7, Vec::new())),
            resync_snapshot: Some(conversation_snapshot(SESSION_A, 8, Vec::new())),
            ..single_workspace_config()
        };
        let (manager, peer) = manager_with(config).await;
        let target = manager.bind(&key(SESSION_A)).await.expect("bind");
        assert!(!manager.peek_view(SESSION_A).expect("bound").ready);

        // 第一次读：允许一次重订阅。
        assert!(manager.session(&target).await.is_err());
        let subscribes = |peer: &Peer| {
            channel_frames(peer)
                .into_iter()
                .filter(|frame| {
                    frame.method.as_deref() == Some(AGENT_SUBSCRIBE_CONVERSATION_METHOD)
                })
                .count()
        };
        assert_eq!(subscribes(&peer), 2);

        // 冷却窗内的第二次读：不得再发订阅（无 tight loop）。
        assert!(manager
            .session(&target)
            .await
            .expect_err("backoff")
            .is(codes::NOT_READY));
        assert_eq!(subscribes(&peer), 2);
        assert_eq!(manager.session_stats(SESSION_A).expect("stats").resyncs, 1);

        // 冷却窗过去后允许下一次重订阅。
        tokio::time::sleep(BridgeTiming::test().resync_backoff + Duration::from_millis(30)).await;
        assert!(manager.session(&target).await.is_err());
        assert_eq!(subscribes(&peer), 3);
        assert_eq!(manager.session_stats(SESSION_A).expect("stats").resyncs, 2);
    }

    // -----------------------------------------------------------------------
    // controller 索引失效（spec I1 / quality I-2）
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn c01_complete_empty_snapshot_releases_same_epoch_quarantine() {
        let config = PeerConfig {
            workspaces: vec![workspace_entry(WS_A, Some("ws-a-identity"), "A")],
            tasks: vec![task_row(WS_A, SESSION_A, "hi")],
            controller_resubscribe_tasks: Some(vec![]),
            ..PeerConfig::default()
        };
        let (manager, peer) = manager_with(config).await;
        manager.bind(&key(SESSION_A)).await.unwrap();
        let bridge = peer.enum_bridge_ids()[0].clone();
        assert!(manager
            .on_data(json!({"zcode_type":"rpc-frame", "bridgeSessionId":bridge}))
            .await
            .is_err());
        assert!(!lock(&manager.shared.state)
            .workspaces
            .as_ref()
            .unwrap()
            .quarantined_rows
            .is_empty());
        let rows = manager.shared.load_tasks(1).await.unwrap();
        assert!(rows.is_empty());
        let inner = lock(&manager.shared.state);
        let cache = inner.workspaces.as_ref().unwrap();
        assert!(
            cache.quarantined_rows.is_empty(),
            "同范围同 epoch 的完整空快照必须解除隔离"
        );
        assert!(cache
            .confirmed_row(SESSION_A)
            .unwrap_err()
            .is(codes::NO_SESSION));
    }

    #[tokio::test]
    async fn c01_omitted_upsert_preserves_identity_for_explicit_remove() {
        let mut explicit = task_row(WS_A, SESSION_A, "hi");
        explicit["address"]["workspaceIdentity"] = json!("ws-a-identity");
        explicit["meta"]["workspaceIdentity"] = json!("ws-a-identity");
        let config = PeerConfig {
            workspaces: vec![workspace_entry(WS_A, Some("ws-a-identity"), "A")],
            tasks: vec![explicit],
            ..PeerConfig::default()
        };
        let (manager, _) = manager_with(config).await;
        manager.shared.load_workspaces(1).await.unwrap();
        manager.shared.load_tasks(1).await.unwrap();
        let mut inner = lock(&manager.shared.state);
        let bridge = inner
            .workspaces
            .as_ref()
            .unwrap()
            .enum_bridges
            .values()
            .next()
            .unwrap();
        let bridge_id = bridge.bridge_id.clone();
        let sub = bridge.controller_subscription.clone().unwrap();
        inner.handle_controller_frame(&bridge_id, &json!({
            "topic":CONTROLLER_TASKS_INDEX_TOPIC, "subscriptionId":sub, "logEpoch":"synthetic-epoch", "fromSeq":1, "toSeq":2,
            "payload":{"kind":"deltas", "deltas":[{"op":"task.upserted", "task":task_row(WS_A,SESSION_A,"hi")}]}
        }));
        let view = inner
            .workspaces
            .as_ref()
            .unwrap()
            .enum_bridges
            .values()
            .next()
            .unwrap();
        assert_eq!(
            view.view_rows
                .iter()
                .next()
                .unwrap()
                .workspace_identity
                .as_deref(),
            Some("ws-a-identity")
        );
        inner.handle_controller_frame(&bridge_id, &json!({
            "topic":CONTROLLER_TASKS_INDEX_TOPIC, "subscriptionId":sub, "logEpoch":"synthetic-epoch", "fromSeq":2, "toSeq":3,
            "payload":{"kind":"deltas", "deltas":[{"op":"task.removed", "address":{"workspacePath":WS_A,"taskId":SESSION_A,"workspaceIdentity":"ws-a-identity"}}]}
        }));
        assert!(
            inner.workspaces.as_ref().unwrap().all_rows().is_empty(),
            "显式身份删除必须移除原行"
        );
    }

    #[tokio::test]
    async fn controller_gap_reindexes_before_binding() {
        let config = PeerConfig {
            workspaces: vec![workspace_entry(WS_A, Some("ws-a-identity"), "A")],
            tasks: vec![task_row(WS_A, SESSION_A, "hi")],
            controller_resubscribe_tasks: Some(vec![task_row(
                WS_A,
                "sess_0f9a1c0d-0000-4000-8000-0000000000c3",
                "hi",
            )]),
            ..PeerConfig::default()
        };
        let (manager, peer) = manager_with(config).await;
        assert!(manager.bind(&key(SESSION_A)).await.is_ok());
        let enum_bridge = peer.enum_bridge_ids()[0].clone();

        // controller 物理缺口（缺 seq）：必须让索引失效，而不是继续用旧行。
        let gap = json!({"zcode_type": "rpc-frame", "bridgeSessionId": enum_bridge});
        assert!(manager.on_data(gap).await.is_err());

        // 旧行不得再被当成可绑定目标。
        let stale = manager
            .bind(&key("sess_0f9a1c0d-0000-4000-8000-0000000000c3"))
            .await
            .expect("fresh reindex finds new row");
        assert_eq!(stale.workspace_path, WS_A);
        let controller_subscribes = channel_frames(&peer)
            .into_iter()
            .filter(|frame| frame.method.as_deref() == Some(CONTROLLER_SUBSCRIBE_METHOD))
            .count();
        assert!(controller_subscribes >= 2, "缺口后必须重新订阅任务索引");
        let rows = peer.controller_rows(&enum_bridge);
        assert_eq!(
            rows,
            vec!["sess_0f9a1c0d-0000-4000-8000-0000000000c3".to_owned()],
            "fresh snapshot replaces stale rows"
        );
    }

    /// 单枚举桥的物理缺口只允许让**本 workspace** 的任务行失效：其它 workspace
    /// 的索引必须继续可用（N1），缺口桥随后自愈重订阅。
    #[tokio::test]
    async fn enum_bridge_gap_keeps_other_workspace_rows() {
        let session_b_extra = "sess_0f9a1c0d-0000-4000-8000-0000000000b2";
        let session_a_extra = "sess_0f9a1c0d-0000-4000-8000-0000000000a2";
        let config = PeerConfig {
            workspaces: vec![
                workspace_entry(WS_A, Some("ws-a-identity"), "A"),
                workspace_entry(WS_B, Some("ws-b-identity"), "B"),
            ],
            tasks: vec![
                task_row(WS_A, SESSION_A, "hi"),
                task_row(WS_B, SESSION_B, "hi"),
                task_row(WS_B, session_b_extra, "hi"),
            ],
            controller_resubscribe_tasks: Some(vec![
                task_row(WS_A, SESSION_A, "hi"),
                task_row(WS_A, session_a_extra, "hi"),
                task_row(WS_B, SESSION_B, "hi"),
                task_row(WS_B, session_b_extra, "hi"),
            ]),
            ..PeerConfig::default()
        };
        let (manager, peer) = manager_with(config).await;
        assert!(manager.bind(&key(SESSION_A)).await.is_ok());
        assert_eq!(manager.task_rows(), 3, "两枚举桥的行都已入索引");

        let enum_bridges = peer.enum_bridge_ids();
        assert_eq!(enum_bridges.len(), 2);
        let bridge_a = peer.enum_bridge_for_workspace_key("ws-a-identity");
        let bridge_b = peer.enum_bridge_for_workspace_key("ws-b-identity");
        assert_ne!(bridge_a, bridge_b, "两个工作区必须使用不同枚举桥");
        assert!(peer
            .controller_rows(&bridge_b)
            .contains(&SESSION_B.to_owned()));

        // A 的枚举桥物理缺口：窗口级索引（官方模型）只能整体失效——所有订阅
        // 都携带全窗口行，单桥缺口后任何行都不再可证新鲜。
        let gap = json!({"zcode_type": "rpc-frame", "bridgeSessionId": bridge_a});
        assert!(manager.on_data(gap).await.is_err());
        // 窗口级全局索引：O1 桥缺口的行由 O2 健康桥的完整窗口视图覆盖仍可证
        // （计划 N1：单桥故障不得让其它工作区不可绑定）；缺口桥自己的行不再
        // 以「缺口桥视图」身份参与。
        assert_eq!(
            manager.task_rows(),
            3,
            "健康桥的完整窗口视图继续提供行（N1）"
        );

        // B 的 exact taskId（尚未绑定）在无换代的情况下仍可绑定。
        let b_extra = manager
            .bind(&key(session_b_extra))
            .await
            .expect("B row survives A gap");
        assert_eq!(b_extra.workspace_path, WS_B);

        // A 的枚举桥在同一次 load_tasks 中重订阅并恢复，新行可绑定。
        let a_extra = manager
            .bind(&key(session_a_extra))
            .await
            .expect("A reindex recovers");
        assert_eq!(a_extra.workspace_path, WS_A);

        // 只有 A 桥发生第二次 controller 订阅；B 桥不受波及。
        let subscribes_for = |bridge: &str| {
            peer.sent()
                .into_iter()
                .filter(|payload| {
                    payload.get("zcode_type").and_then(Value::as_str) == Some("rpc-frame")
                        && payload.get("bridgeSessionId").and_then(Value::as_str) == Some(bridge)
                })
                .filter(|payload| {
                    decode_outbound(payload).method.as_deref() == Some(CONTROLLER_SUBSCRIBE_METHOD)
                })
                .count()
        };
        assert_eq!(subscribes_for(&bridge_a), 2);
        assert_eq!(subscribes_for(&bridge_b), 1);
    }

    /// controller 收帧窗错过（订阅 ACK 到了但快照没来）不得永久闩死：
    /// 退避窗过后允许一次新的 subscribeControllerV4，快照到达即恢复绑定。
    #[tokio::test]
    async fn controller_snapshot_timeout_resubscribes() {
        let config = PeerConfig {
            workspaces: vec![workspace_entry(WS_A, Some("ws-a-identity"), "A")],
            tasks: Vec::new(),
            controller_snapshot_from_attempt: 2,
            controller_resubscribe_tasks: Some(vec![task_row(WS_A, SESSION_A, "hi")]),
            ..PeerConfig::default()
        };
        let (manager, peer) = manager_with(config).await;
        let controller_subscribes = || {
            channel_frames(&peer)
                .into_iter()
                .filter(|frame| frame.method.as_deref() == Some(CONTROLLER_SUBSCRIBE_METHOD))
                .count()
        };

        // 首次订阅收到 ACK 但收帧窗内无快照 → 本次绑定无行可用。
        let first = manager
            .bind(&key(SESSION_A))
            .await
            .expect_err("首窗无快照不得绑定成功");
        // 无快照 = 索引不可证；拒绝码可为 no_session 或 not_ready（均保守拒绑）。
        assert!(first.is(codes::NO_SESSION) || first.is(codes::NOT_READY));
        assert_eq!(controller_subscribes(), 1);

        // 退避窗内不得立刻重订阅（防 tight loop），但也不得永久闩死。
        let blocked = manager
            .bind(&key("sess_0f9a1c0d-0000-4000-8000-00000000dead"))
            .await
            .expect_err("退避窗内没有新行");
        assert!(blocked.is(codes::NO_SESSION) || blocked.is(codes::NOT_READY));
        assert_eq!(controller_subscribes(), 1, "退避窗内不得重订阅");

        tokio::time::sleep(BridgeTiming::test().controller_backoff + Duration::from_millis(30))
            .await;
        let target = manager
            .bind(&key(SESSION_A))
            .await
            .expect("退避窗过后必须允许重订阅并恢复");
        assert_eq!(target.workspace_path, WS_A);
        assert_eq!(target.generation, 1, "恢复不得依赖换代");
        assert_eq!(controller_subscribes(), 2);
    }

    async fn controller_scope_fixture() -> (Arc<BridgeManager>, Arc<Peer>, String, String) {
        let config = PeerConfig {
            workspaces: vec![
                workspace_entry(WS_A, Some("ws-a-identity"), "A"),
                workspace_entry(WS_B, Some("ws-b-identity"), "B"),
            ],
            tasks: vec![
                task_row(WS_A, SESSION_A, "A"),
                task_row(WS_B, SESSION_A, "B"),
            ],
            ..PeerConfig::default()
        };
        let (manager, peer) = manager_with(config).await;
        manager.shared.load_workspaces(1).await.unwrap();
        manager.shared.load_tasks(1).await.unwrap();
        let (bridge, subscription) = {
            let inner = lock(&manager.shared.state);
            let cache = inner.workspaces.as_ref().unwrap();
            assert!(cache.rows_ready());
            assert_eq!(
                cache
                    .rows
                    .values()
                    .filter(|row| row.task_id == SESSION_A)
                    .count(),
                2
            );
            let bridge = cache
                .enum_bridges
                .values()
                .find(|bridge| bridge.workspace_path == WS_A)
                .unwrap();
            (
                bridge.bridge_id.clone(),
                bridge.controller_subscription.clone().unwrap(),
            )
        };
        (manager, peer, bridge, subscription)
    }

    async fn controller_scope_assert_foreign_frame(payload: Value) {
        let (manager, peer, bridge, subscription) = controller_scope_fixture().await;
        let b_before = {
            let inner = lock(&manager.shared.state);
            let cache = inner.workspaces.as_ref().unwrap();
            let row = cache
                .rows
                .get(&(WS_B.to_owned(), SESSION_A.to_owned()))
                .unwrap();
            (
                row.workspace_path.clone(),
                row.task_id.clone(),
                row.workspace_identity.clone(),
            )
        };
        lock(&manager.shared.state).handle_controller_frame(&bridge, &json!({
            "topic": CONTROLLER_TASKS_INDEX_TOPIC, "subscriptionId": subscription, "logEpoch": "synthetic-epoch", "fromSeq": if payload["kind"] == "snapshot" { 0 } else { 1 }, "toSeq": if payload["kind"] == "snapshot" { 1 } else { 2 }, "payload": payload
        }));
        {
            let inner = lock(&manager.shared.state);
            let cache = inner.workspaces.as_ref().unwrap();
            let b_after = cache
                .rows
                .get(&(WS_B.to_owned(), SESSION_A.to_owned()))
                .map(|row| {
                    (
                        row.workspace_path.clone(),
                        row.task_id.clone(),
                        row.workspace_identity.clone(),
                    )
                });
            assert_eq!(
                b_after,
                Some(b_before),
                "A bridge must not change B's existing row"
            );
            // C01 窗口级全局视图：A 桥收到全窗口行时 B 行合法存在；真正要守的
            // 是「B 的同 ID 会话不得让 A 被当成全局唯一」（下方 duplicate 断言）。
            assert!(
                cache
                    .rows
                    .contains_key(&(WS_B.to_owned(), SESSION_B.to_owned()))
                    || !payload_has_foreign_row(&payload),
                "窗口级视图应接受合法 B 行: {payload}"
            );
        }
        let opens_before = app_payloads(&peer, WORKSPACE_BRIDGE_OPEN).len();
        let result = manager.bind(&key(SESSION_A)).await;
        assert!(
            result.as_ref().err().is_some_and(
                |error| error.is(codes::TARGET_AMBIGUOUS) || error.is(codes::NOT_READY)
            ),
            "duplicate session must never bind: {result:?}"
        );
        assert_eq!(
            app_payloads(&peer, WORKSPACE_BRIDGE_OPEN).len(),
            opens_before
        );
    }

    fn payload_has_foreign_row(payload: &Value) -> bool {
        let rows = match payload.get("kind").and_then(Value::as_str) {
            Some("snapshot") => payload
                .get("snapshot")
                .and_then(|snapshot| snapshot.get("tasks"))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
            Some("deltas") => payload
                .get("deltas")
                .and_then(Value::as_array)
                .map(|deltas| {
                    deltas
                        .iter()
                        .filter_map(|delta| delta.get("task").cloned())
                        .collect()
                })
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        rows.iter().any(|row| {
            row.get("address")
                .and_then(|address| address.get("workspacePath"))
                .and_then(Value::as_str)
                == Some(WS_B)
        })
    }

    #[tokio::test]
    async fn controller_scope_snapshot_cannot_insert_foreign_workspace_row() {
        controller_scope_assert_foreign_frame(json!({"kind":"snapshot", "snapshot":{"protocolVersion":1,"logEpoch":"synthetic-epoch","tasks":[
            task_row(WS_A, SESSION_A, "A"), task_row(WS_B, SESSION_B, "foreign")
        ]}}))
        .await;
    }

    #[tokio::test]
    async fn controller_scope_upsert_cannot_insert_foreign_workspace_row() {
        controller_scope_assert_foreign_frame(json!({"kind":"deltas", "deltas":[
            {"op":"task.upserted", "task":task_row(WS_B, SESSION_B, "foreign")}
        ]}))
        .await;
    }

    #[tokio::test]
    async fn controller_scope_remove_cannot_hide_foreign_duplicate() {
        controller_scope_assert_foreign_frame(json!({"kind":"deltas", "deltas":[
            {"op":"task.removed", "address":{"workspacePath":WS_B, "taskId":SESSION_A}}
        ]}))
        .await;
    }

    #[tokio::test]
    async fn controller_scope_mixed_deltas_cannot_mutate_foreign_workspace() {
        controller_scope_assert_foreign_frame(json!({"kind":"deltas", "deltas":[
            {"op":"task.upserted", "task":task_row(WS_A, SESSION_A, "valid")},
            {"op":"task.removed", "address":{"workspacePath":WS_B, "taskId":SESSION_A}},
            {"op":"task.upserted", "task":task_row(WS_B, SESSION_B, "foreign")}
        ]}))
        .await;
    }

    #[tokio::test]
    async fn controller_scope_own_snapshot_and_deltas_update_own_rows() {
        let (manager, _, bridge, subscription) = controller_scope_fixture().await;
        let apply = |payload: Value| {
            lock(&manager.shared.state).handle_controller_frame(&bridge, &json!({
            "topic": CONTROLLER_TASKS_INDEX_TOPIC, "subscriptionId": subscription, "logEpoch": "synthetic-epoch", "fromSeq": if payload["kind"] == "snapshot" { 0 } else { 1 }, "toSeq": if payload["kind"] == "snapshot" { 1 } else { 2 }, "payload": payload
        }))
        };
        // C01 官方模型：controller 是**窗口级全局视图**——本订阅的快照整体替换
        // 本桥视图（可包含任意 workspace 的行），但只影响本桥。
        apply(
            json!({"kind":"snapshot", "snapshot":{"protocolVersion":1,"logEpoch":"synthetic-epoch","tasks":[task_row(WS_A, SESSION_B, "new")]}}),
        );
        {
            let inner = lock(&manager.shared.state);
            let cache = inner.workspaces.as_ref().unwrap();
            let own = cache
                .enum_bridges
                .values()
                .find(|item| item.bridge_id == bridge)
                .unwrap();
            assert!(own
                .view_rows
                .iter()
                .any(|row| row.workspace_path == WS_A && row.task_id == SESSION_B));
            assert!(!own
                .view_rows
                .iter()
                .any(|row| row.workspace_path == WS_A && row.task_id == SESSION_A));
            // 其他桥的视图不受本桥快照影响。
            let others = cache
                .enum_bridges
                .values()
                .filter(|item| item.bridge_id != bridge);
            for other in others {
                assert!(!other.view_rows.iter().any(|row| row.task_id == SESSION_B));
            }
        }
        apply(json!({"kind":"deltas", "deltas":[
            {"op":"task.removed", "address":{"workspacePath":WS_A, "taskId":SESSION_B}},
            {"op":"task.upserted", "task":task_row(WS_A, SESSION_A, "restored")}
        ]}));
        let inner = lock(&manager.shared.state);
        let cache = inner.workspaces.as_ref().unwrap();
        let own = cache
            .enum_bridges
            .values()
            .find(|item| item.bridge_id == bridge)
            .unwrap();
        assert!(!own.view_rows.iter().any(|row| row.task_id == SESSION_B));
        assert!(own
            .view_rows
            .iter()
            .any(|row| row.workspace_path == WS_A && row.task_id == SESSION_A));
    }

    #[tokio::test]
    async fn incomplete_workspace_enumeration_does_not_bind_a_unique_visible_task() {
        let paths: Vec<String> = (0..=MAX_ENUM_WORKSPACES)
            .map(|i| format!("/synthetic/workspace-{i}"))
            .collect();
        let workspaces = paths
            .iter()
            .enumerate()
            .map(|(i, path)| workspace_entry(path, None, &format!("workspace-{i}")))
            .collect();
        let config = PeerConfig {
            workspaces,
            tasks: vec![
                task_row(&paths[0], SESSION_A, "visible"),
                task_row(&paths[MAX_ENUM_WORKSPACES], SESSION_A, "omitted"),
            ],
            conversation_snapshot: Some(conversation_snapshot(SESSION_A, 2, Vec::new())),
            ..PeerConfig::default()
        };
        let (manager, peer) = manager_with(config).await;
        let result = manager.bind(&key(SESSION_A)).await;
        assert_eq!(peer.enum_bridge_ids().len(), MAX_ENUM_WORKSPACES);
        let session_opens = peer
            .sent()
            .iter()
            .filter(|frame| {
                frame.get("zcode_type").and_then(Value::as_str) == Some(WORKSPACE_BRIDGE_OPEN)
                    && frame.get("taskId").is_some()
            })
            .count();
        assert!(
            result
                .as_ref()
                .err()
                .is_some_and(|err| err.is(codes::NOT_READY) || err.is(codes::TARGET_AMBIGUOUS))
                && session_opens == 0,
            "截断枚举不得视为全局唯一：result={result:?}, session_opens={session_opens}"
        );
    }

    #[tokio::test]
    async fn rejected_task_rows_do_not_make_a_retained_task_unique() {
        let mut tasks = vec![task_row(WS_A, SESSION_A, "visible")];
        for index in 0..MAX_TASK_ROWS {
            tasks.push(task_row(
                WS_A,
                &format!("sess_0f9a1c0d-0000-4000-8000-{:012}", index + 10_000),
                "filler",
            ));
        }
        let config = PeerConfig {
            workspaces: vec![workspace_entry(WS_A, Some("ws-a-identity"), "A")],
            tasks,
            conversation_snapshot: Some(conversation_snapshot(SESSION_A, 2, Vec::new())),
            ..PeerConfig::default()
        };
        let (manager, peer) = manager_with(config).await;
        let result = manager.bind(&key(SESSION_A)).await;
        assert_eq!(manager.task_rows(), 0);
        assert!(manager.task_rows_rejected() > 0);
        let session_opens = peer
            .sent()
            .iter()
            .filter(|frame| {
                frame.get("zcode_type").and_then(Value::as_str) == Some(WORKSPACE_BRIDGE_OPEN)
                    && frame.get("taskId").is_some()
            })
            .count();
        assert!(
            result
                .as_ref()
                .err()
                .is_some_and(|err| err.is(codes::NOT_READY) || err.is(codes::TARGET_AMBIGUOUS))
                && session_opens == 0,
            "丢弃任务行后不得视为全局唯一：result={result:?}, session_opens={session_opens}"
        );
    }

    #[tokio::test]
    async fn same_path_distinct_workspace_identities_do_not_bind_in_either_order() {
        let mut failures = Vec::new();
        for identities in [["identity-a", "identity-b"], ["identity-b", "identity-a"]] {
            let tasks = identities
                .iter()
                .map(|identity| {
                    let mut row = task_row(WS_A, SESSION_A, "same task");
                    row["address"]["workspaceIdentity"] = json!(identity);
                    row
                })
                .collect();
            let config = PeerConfig {
                workspaces: identities
                    .iter()
                    .map(|identity| workspace_entry(WS_A, Some(identity), identity))
                    .collect(),
                tasks,
                conversation_snapshot: Some(conversation_snapshot(SESSION_A, 2, Vec::new())),
                ..PeerConfig::default()
            };
            let (manager, peer) = manager_with(config).await;
            let result = manager.bind(&key(SESSION_A)).await;
            let session_opens = peer
                .sent()
                .iter()
                .filter(|frame| {
                    frame.get("zcode_type").and_then(Value::as_str) == Some(WORKSPACE_BRIDGE_OPEN)
                        && frame.get("taskId").is_some()
                })
                .count();
            if !result
                .as_ref()
                .err()
                .is_some_and(|err| err.is(codes::NOT_READY) || err.is(codes::TARGET_AMBIGUOUS))
                || session_opens != 0
            {
                failures.push(format!(
                    "identities={identities:?}, result={result:?}, session_opens={session_opens}"
                ));
            }
        }
        assert!(
            failures.is_empty(),
            "不同 identity 不得被覆盖为唯一目标：{failures:?}"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn rejected_multi_workspace_indexes_recover_only_after_all_clean_snapshots() {
        let mut failures = Vec::new();
        for overflow in [true, false] {
            let config = PeerConfig {
                workspaces: vec![
                    workspace_entry(WS_A, Some("ws-a-identity"), "A"),
                    workspace_entry(WS_B, Some("ws-b-identity"), "B"),
                ],
                tasks: vec![
                    task_row(WS_A, SESSION_A, "A"),
                    task_row(WS_B, SESSION_B, "B"),
                ],
                ..PeerConfig::default()
            };
            let (manager, peer) = manager_with(config).await;
            manager.shared.load_workspaces(1).await.unwrap();
            manager.shared.load_tasks(1).await.unwrap();
            let bridges = {
                let inner = lock(&manager.shared.state);
                let cache = inner.workspaces.as_ref().unwrap();
                [WS_A, WS_B].map(|path| {
                    let bridge = cache
                        .enum_bridges
                        .values()
                        .find(|item| item.workspace_path == path)
                        .unwrap();
                    (
                        bridge.bridge_id.clone(),
                        bridge.controller_subscription.clone().unwrap(),
                    )
                })
            };
            let snapshot = |index: usize, tasks: Vec<Value>| {
                let mut inner = lock(&manager.shared.state);
                inner.handle_controller_frame(&bridges[index].0, &json!({
                    "topic": CONTROLLER_TASKS_INDEX_TOPIC, "subscriptionId": bridges[index].1,
                    "logEpoch": "synthetic-epoch", "fromSeq": 0, "toSeq": 1,
                    "payload": {"kind": "snapshot", "snapshot": {"protocolVersion": 1, "logEpoch": "synthetic-epoch", "tasks": tasks}}
                }));
            };
            if overflow {
                let tasks = (0..=MAX_TASK_ROWS)
                    .map(|i| {
                        task_row(
                            WS_A,
                            &format!("sess_0f9a1c0d-0000-4000-8000-{i:012}"),
                            "filler",
                        )
                    })
                    .collect();
                snapshot(0, tasks);
                // 窗口级索引：一次拒收意味着窗口日志可能已丢内容，两个候选桥都必须
                // 重新给出干净快照；这里让 B 也先被拒收，才能验证「只恢复一部分」
                // 不得绑定（否则 B 从未失效，A 单独恢复已足以覆盖窗口）。
                let mut conflicting_b = task_row(WS_B, SESSION_B, "conflict");
                conflicting_b["address"]["workspaceIdentity"] = json!("other-identity");
                snapshot(1, vec![task_row(WS_B, SESSION_B, "B"), conflicting_b]);
            } else {
                let mut conflicting = task_row(WS_A, SESSION_A, "conflict");
                conflicting["address"]["workspaceIdentity"] = json!("other-identity");
                snapshot(0, vec![task_row(WS_A, SESSION_A, "A"), conflicting]);
                let mut conflicting_b = task_row(WS_B, SESSION_B, "conflict");
                conflicting_b["address"]["workspaceIdentity"] = json!("other-identity");
                snapshot(1, vec![task_row(WS_B, SESSION_B, "B"), conflicting_b]);
            }
            assert!(manager.task_rows_rejected() > 0, "必须先实际拒收行");
            let session_opens = || {
                peer.sent()
                    .iter()
                    .filter(|frame| {
                        frame.get("zcode_type").and_then(Value::as_str)
                            == Some(WORKSPACE_BRIDGE_OPEN)
                            && frame.get("taskId").is_some()
                    })
                    .count()
            };
            let opens_before = session_opens();
            let first = manager.bind(&key(SESSION_A)).await;
            assert!(
                first
                    .as_ref()
                    .err()
                    .is_some_and(|error| error.is(codes::NOT_READY)),
                "拒收后必须 NOT_READY: {first:?}"
            );
            snapshot(0, vec![task_row(WS_A, SESSION_A, "clean A")]);
            let partial = manager.bind(&key(SESSION_A)).await;
            assert!(
                partial
                    .as_ref()
                    .err()
                    .is_some_and(|error| error.is(codes::NOT_READY)),
                "仅一桥恢复不得绑定: {partial:?}"
            );
            assert_eq!(session_opens(), opens_before, "拒收期间不得打开会话桥");
            snapshot(1, vec![task_row(WS_B, SESSION_B, "clean B")]);
            let rows = {
                let inner = lock(&manager.shared.state);
                let mut rows = inner
                    .workspaces
                    .as_ref()
                    .unwrap()
                    .rows
                    .values()
                    .map(|row| (row.workspace_path.clone(), row.task_id.clone()))
                    .collect::<Vec<_>>();
                rows.sort();
                rows
            };
            let mut expected = vec![
                (WS_A.to_owned(), SESSION_A.to_owned()),
                (WS_B.to_owned(), SESSION_B.to_owned()),
            ];
            expected.sort();
            if rows != expected {
                failures.push(format!("overflow={overflow}: rows={rows:?}"));
            }
            let result = manager.bind(&key(SESSION_A)).await;
            if !result
                .as_ref()
                .is_ok_and(|target| target.workspace_path == WS_A)
            {
                failures.push(format!(
                    "overflow={overflow}: clean snapshots did not recover: {result:?}"
                ));
            }
            let wrong_opens = peer
                .sent()
                .iter()
                .filter(|frame| {
                    frame.get("zcode_type").and_then(Value::as_str) == Some(WORKSPACE_BRIDGE_OPEN)
                        && frame.get("taskId").and_then(Value::as_str) == Some(SESSION_A)
                        && frame.get("workspaceKey").and_then(Value::as_str)
                            != Some("ws-a-identity")
                })
                .count();
            assert_eq!(wrong_opens, 0, "不得向错误 workspace 打开会话桥");
        }
        assert!(failures.is_empty(), "{failures:?}");
    }

    async fn assert_workspace_key_collision_is_not_unique(workspaces: Vec<Value>) {
        let config = PeerConfig {
            workspaces,
            tasks: vec![
                task_row(WS_A, SESSION_A, "visible"),
                task_row(WS_B, SESSION_A, "hidden"),
            ],
            conversation_snapshot: Some(conversation_snapshot(SESSION_A, 2, Vec::new())),
            ..PeerConfig::default()
        };
        let (manager, peer) = manager_with(config).await;
        let result = manager.bind(&key(SESSION_A)).await;
        let enum_bridges = peer.enum_bridge_ids();
        assert!(
            !enum_bridges.is_empty(),
            "必须通过 controller 快照测试实际任务索引"
        );
        assert!(
            enum_bridges
                .iter()
                .any(|bridge| peer.controller_rows(bridge).contains(&SESSION_A.to_owned())),
            "已枚举桥必须收到目标任务行"
        );
        let session_opens = peer
            .sent()
            .iter()
            .filter(|frame| {
                frame.get("zcode_type").and_then(Value::as_str) == Some(WORKSPACE_BRIDGE_OPEN)
                    && frame.get("taskId").is_some()
            })
            .count();
        assert!(
            result
                .as_ref()
                .err()
                .is_some_and(|err| err.is(codes::NOT_READY) || err.is(codes::TARGET_AMBIGUOUS))
                && session_opens == 0,
            "workspace key 碰撞不得视为全局唯一：result={result:?}, session_opens={session_opens}"
        );
    }

    #[tokio::test]
    async fn shared_identity_for_distinct_paths_does_not_hide_duplicate_session() {
        assert_workspace_key_collision_is_not_unique(vec![
            workspace_entry(WS_A, Some("shared-identity"), "A"),
            workspace_entry(WS_B, Some("shared-identity"), "B"),
        ])
        .await;
    }

    #[tokio::test]
    async fn identity_equal_to_another_path_does_not_hide_duplicate_session() {
        assert_workspace_key_collision_is_not_unique(vec![
            workspace_entry(WS_A, Some(WS_B), "A"),
            workspace_entry(WS_B, None, "B"),
        ])
        .await;
    }

    #[tokio::test]
    async fn task_rows_are_capped_per_contract() {
        let mut tasks = Vec::new();
        for index in 0..MAX_TASK_ROWS {
            tasks.push(task_row(
                WS_A,
                &format!("sess_0f9a1c0d-0000-4000-8000-{index:012}"),
                "hi",
            ));
        }
        let overflow = "sess_0f9a1c0d-0000-4000-8000-00000000ffff";
        tasks.push(task_row(WS_A, overflow, "hi"));
        let config = PeerConfig {
            workspaces: vec![workspace_entry(WS_A, Some("ws-a-identity"), "A")],
            tasks,
            ..PeerConfig::default()
        };
        let (manager, _peer) = manager_with(config).await;
        assert_eq!(
            manager
                .bind(&key(overflow))
                .await
                .expect_err("beyond 1024 rows")
                .code,
            codes::NOT_READY
        );
        // C01 契约：超限快照整帧拒收 → 不保留任何行（含未溢出的前 1024 条）。
        assert_eq!(manager.task_rows(), 0);
        assert!(manager.task_rows_rejected() >= 1);
    }

    // -----------------------------------------------------------------------
    // 多 workspace：fake 按桥作用域（quality I-2 / spec I2）
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn workspace_scope_isolated_per_bridge() {
        let config = PeerConfig {
            active_workspace_key: Some("ws-b-identity".to_owned()),
            workspaces: vec![
                workspace_entry(WS_A, Some("ws-a-identity"), "A"),
                workspace_entry(WS_B, Some("ws-b-identity"), "B"),
            ],
            tasks: vec![
                task_row(WS_A, SESSION_A, "hi"),
                task_row(WS_B, SESSION_B, "hi"),
            ],
            ..PeerConfig::default()
        };
        let (manager, peer) = manager_with(config).await;
        let a = manager.bind(&key(SESSION_A)).await.expect("bind A");
        let b = manager.bind(&key(SESSION_B)).await.expect("bind B");
        assert_eq!(a.workspace_path, WS_A);
        assert_eq!(b.workspace_path, WS_B);

        // C01 官方模型：WindowController 是窗口级全局视图 —— 每个订阅都收到
        // 同一份全窗口任务集；绑定仍必须把 A/B 各自解析到自己的 workspace。
        let enum_bridges = peer.enum_bridge_ids();
        assert_eq!(enum_bridges.len(), 2);
        for bridge in enum_bridges {
            let rows = peer.controller_rows(&bridge);
            assert!(
                rows.contains(&SESSION_A.to_owned()) && rows.contains(&SESSION_B.to_owned()),
                "window-level index must contain both workspaces: {rows:?}"
            );
        }
    }

    // -----------------------------------------------------------------------
    // Actor 内复核 ready（quality I-4）
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn gap_between_check_and_send_writes_zero_frames() {
        let (manager, peer) = manager_with(single_workspace_config()).await;
        let target = manager.bind(&key(SESSION_A)).await.expect("bind");
        let session_bridge = peer.session_bridge_id(SESSION_A);

        let gate = peer.hold_next_send();
        let first = {
            let manager = manager.clone();
            let target = target.clone();
            tokio::spawn(async move {
                manager
                    .call(&target, AGENT_CHANNEL, "firstWrite", vec![json!({})])
                    .await
            })
        };
        wait_until(|| peer.stalled(), "actor stalled on first write").await;

        let second = {
            let manager = manager.clone();
            let target = target.clone();
            tokio::spawn(async move {
                manager
                    .call(&target, AGENT_CHANNEL, "syntheticWrite", vec![json!({})])
                    .await
            })
        };
        wait_until(
            || manager.pending_count() >= 2,
            "second call passed precheck",
        )
        .await;

        // 预检之后、actor 写之前注入物理缺口（session 置 not ready）。
        let gap = json!({"zcode_type": "rpc-frame", "bridgeSessionId": session_bridge});
        assert!(manager.on_data(gap).await.is_err());
        gate.add_permits(1);

        let _ = first.await.expect("first task");
        let error = second
            .await
            .expect("second task")
            .expect_err("gap must zero the write");
        assert!(error.is(codes::NOT_READY));
        let writes = channel_frames(&peer)
            .into_iter()
            .filter(|frame| frame.method.as_deref() == Some("syntheticWrite"))
            .count();
        assert_eq!(writes, 0);
        assert!(manager.pending_count() <= 1);
    }

    // -----------------------------------------------------------------------
    // 字节与会话数上限（quality I-5）
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn staged_bytes_are_bounded() {
        let mut card = permission_card("pi-synthetic-huge");
        card["payload"]["summary"] = json!("x".repeat(4096));
        let config = PeerConfig {
            pre_ack_cards: vec![card],
            conversation_snapshot: None,
            ..single_workspace_config()
        };
        let limits = BridgeLimits {
            staged_bytes: 1024,
            ..BridgeLimits::test()
        };
        let (manager, _peer) = manager_with_limits(config, limits).await;
        let _target = manager.bind(&key(SESSION_A)).await.expect("bind");
        let stats = manager.session_stats(SESSION_A).expect("stats");
        assert_eq!(stats.staged_delivered, 0, "超字节预算的暂存帧必须拒收");
        assert!(stats.frames_rejected >= 1);
        assert!(!manager.peek_view(SESSION_A).expect("bound").ready);
    }

    #[tokio::test]
    async fn session_cap_refuses_further_binds() {
        let limits = BridgeLimits {
            sessions: 1,
            ..BridgeLimits::test()
        };
        let config = PeerConfig {
            workspaces: vec![
                workspace_entry(WS_A, Some("ws-a-identity"), "A"),
                workspace_entry(WS_B, Some("ws-b-identity"), "B"),
            ],
            tasks: vec![
                task_row(WS_A, SESSION_A, "hi"),
                task_row(WS_B, SESSION_B, "hi"),
            ],
            ..PeerConfig::default()
        };
        let (manager, _peer) = manager_with_limits(config, limits).await;
        assert!(manager.bind(&key(SESSION_A)).await.is_ok());
        assert_eq!(
            manager
                .bind(&key(SESSION_B))
                .await
                .expect_err("session cap")
                .code,
            codes::PAYLOAD_TOO_LARGE
        );
    }

    // -----------------------------------------------------------------------
    // 有界命令队列（quality I-6）
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn full_command_queue_returns_offline() {
        let limits = BridgeLimits {
            command_queue: 1,
            ..BridgeLimits::test()
        };
        let (manager, peer) = manager_with_limits(single_workspace_config(), limits).await;
        let target = manager.bind(&key(SESSION_A)).await.expect("bind");

        let gate = peer.hold_next_send();
        let first = {
            let manager = manager.clone();
            let target = target.clone();
            tokio::spawn(async move {
                manager
                    .call(&target, AGENT_CHANNEL, "firstWrite", vec![json!({})])
                    .await
            })
        };
        wait_until(|| peer.stalled(), "actor stalled").await;

        let second = {
            let manager = manager.clone();
            let target = target.clone();
            tokio::spawn(async move {
                manager
                    .call(&target, AGENT_CHANNEL, "secondWrite", vec![json!({})])
                    .await
            })
        };
        let third = {
            let manager = manager.clone();
            let target = target.clone();
            tokio::spawn(async move {
                manager
                    .call(&target, AGENT_CHANNEL, "thirdWrite", vec![json!({})])
                    .await
            })
        };
        // 队列满的一方必须立即拿到真实的 offline（不是伪造 not_ready）。
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            second.is_finished() || third.is_finished(),
            "队列满必须立即失败"
        );
        gate.add_permits(1);

        let first = first.await.expect("first task");
        let second = second.await.expect("second task");
        let third = third.await.expect("third task");
        assert!(first.is_ok(), "in-flight 写应在放行后完成");
        let errors: Vec<_> = [&second, &third]
            .into_iter()
            .filter_map(|result| result.as_ref().err())
            .collect();
        assert_eq!(errors.len(), 1, "恰有一个排队命令被拒");
        assert!(errors[0].is(codes::OFFLINE));
        let written = channel_frames(&peer)
            .into_iter()
            .filter(|frame| {
                matches!(
                    frame.method.as_deref(),
                    Some("firstWrite" | "secondWrite" | "thirdWrite")
                )
            })
            .count();
        assert_eq!(written, 2, "failed command zero writes");
    }

    // -----------------------------------------------------------------------
    // 订阅释放（quality I-3）
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn invalidate_releases_conversation_and_controller_subscriptions() {
        let (manager, peer) = manager_with(single_workspace_config()).await;
        let _target = manager.bind(&key(SESSION_A)).await.expect("bind");
        assert!(manager.peek_view(SESSION_A).is_some());

        manager.invalidate(2).await;
        wait_until(
            || {
                channel_frames(&peer)
                    .iter()
                    .any(|frame| frame.method.as_deref() == Some(CONTROLLER_UNSUBSCRIBE_METHOD))
            },
            "controller unsubscribe",
        )
        .await;

        let frames = channel_frames(&peer);
        let conversation = frames
            .iter()
            .position(|frame| {
                frame.method.as_deref() == Some(AGENT_UNSUBSCRIBE_CONVERSATION_METHOD)
            })
            .expect("conversation unsubscribe");
        let controller = frames
            .iter()
            .position(|frame| frame.method.as_deref() == Some(CONTROLLER_UNSUBSCRIBE_METHOD))
            .expect("controller unsubscribe");
        assert!(
            conversation < controller,
            "先释放会话订阅，再释放 controller"
        );
        assert_eq!(frames[conversation].channel.as_deref(), Some(AGENT_CHANNEL));
        assert_eq!(
            frames[conversation].body,
            json!([{"subscriptionId": "conv-sub-synthetic-1"}])
        );
        assert_eq!(
            frames[controller].channel.as_deref(),
            Some(WINDOW_CONTROLLER_CHANNEL)
        );
        assert_eq!(
            frames[controller].body,
            json!([{"subscriptionId": "ctrl-sub-synthetic-2"}])
        );
        assert!(manager.peek_view(SESSION_A).is_none(), "投影随代际释放");
    }

    // 单线程下投递 ACK 后立即换桥，确保旧任务尚未安装订阅。
    async fn c01_open_session_replace_before_install(
        ack: Value,
    ) -> (Arc<BridgeManager>, Arc<Peer>, String) {
        let config = PeerConfig {
            silent_methods: vec![AGENT_SUBSCRIBE_CONVERSATION_METHOD.to_owned()],
            ..single_workspace_config()
        };
        let (manager, peer) = manager_with(config).await;
        let target = BoundTarget {
            session_id: SESSION_A.to_owned(),
            workspace_path: WS_A.to_owned(),
            workspace_identity: Some("ws-a-identity".to_owned()),
            workspace_key: "ws-a-identity".to_owned(),
            generation: 1,
            bridge_generation: None,
            binding_lease: None,
        };
        let task_manager = manager.clone();
        let task_target = target.clone();
        let task =
            tokio::spawn(async move { task_manager.shared.open_session(&task_target, None).await });
        wait_until(
            || {
                !peer
                    .request_ids(AGENT_SUBSCRIBE_CONVERSATION_METHOD)
                    .is_empty()
            },
            "首次会话订阅请求",
        )
        .await;
        let old_bridge = peer.session_bridge_id(SESSION_A);
        let request = peer
            .last_request_id(AGENT_SUBSCRIBE_CONVERSATION_METHOD)
            .unwrap();
        peer.inject_response(&old_bridge, request, &ack).await;
        {
            let mut inner = lock(&manager.shared.state);
            assert_eq!(inner.sessions.get(SESSION_A).unwrap().bridge_id, old_bridge);
            let new_bridge = "c01-open-replacement".to_owned();
            inner
                .bridges
                .insert(new_bridge.clone(), Bridge::new(&new_bridge, None));
            let mut replacement = SessionEntry::new(target, new_bridge, 65536, 65536);
            replacement
                .projection
                .activate("open-replacement-subscription");
            inner.sessions.insert(SESSION_A.to_owned(), replacement);
        }
        assert!(task.await.expect("首次建桥任务").is_err(), "旧建桥必须失败");
        (manager, peer, old_bridge)
    }

    #[tokio::test(flavor = "current_thread")]
    async fn c01_open_session_ack_for_old_bridge_does_not_install_on_replacement() {
        let (manager, peer, old_bridge) = c01_open_session_replace_before_install(
            json!({"ack": {"subscriptionId": "open-late-old-subscription", "mode": "snapshot", "logEpoch": "synthetic-epoch"}}),
        )
        .await;
        {
            let inner = lock(&manager.shared.state);
            let entry = inner.sessions.get(SESSION_A).expect("新桥会话保留");
            assert_eq!(entry.bridge_id, "c01-open-replacement");
            assert_eq!(
                entry.projection.subscription_id(),
                Some("open-replacement-subscription")
            );
            assert!(!entry.needs_resync);
            assert!(inner.bridges.contains_key("c01-open-replacement"));
        }
        wait_until(
            || {
                peer.sent().iter().any(|payload| {
                    payload.get("bridgeSessionId").and_then(Value::as_str)
                        == Some(old_bridge.as_str())
                        && payload.get("zcode_type").and_then(Value::as_str) == Some("rpc-frame")
                        && payload
                            .get("dataBase64")
                            .and_then(Value::as_str)
                            .and_then(|data| {
                                base64::engine::general_purpose::STANDARD.decode(data).ok()
                            })
                            .map(|bytes| {
                                let frame = decode_message(&bytes);
                                frame.method.as_deref()
                                    == Some(AGENT_UNSUBSCRIBE_CONVERSATION_METHOD)
                                    && frame.body
                                        == json!([{"subscriptionId": "open-late-old-subscription"}])
                            })
                            .unwrap_or(false)
                })
            },
            "首次建桥迟到订阅按旧桥退订",
        )
        .await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn c01_open_session_failure_for_old_bridge_does_not_change_replacement() {
        let (manager, _peer, old_bridge) =
            c01_open_session_replace_before_install(json!({"ack": {}})).await;
        let inner = lock(&manager.shared.state);
        let entry = inner.sessions.get(SESSION_A).expect("新桥会话保留");
        assert_eq!(entry.bridge_id, "c01-open-replacement");
        assert_eq!(
            entry.projection.subscription_id(),
            Some("open-replacement-subscription")
        );
        assert!(!entry.needs_resync);
        assert!(inner.bridges.contains_key("c01-open-replacement"));
        assert!(!inner.bridges.contains_key(&old_bridge), "失败后清理旧桥");
    }

    // 单线程运行时保证注入 ACK 后、被唤醒的订阅任务再次执行前可替换同键条目。
    async fn c01_resync_replace_before_install(
        ack: Value,
    ) -> (Arc<BridgeManager>, Arc<Peer>, String) {
        let config = PeerConfig {
            silent_methods_from_call: vec![(AGENT_SUBSCRIBE_CONVERSATION_METHOD.to_owned(), 2)],
            ..single_workspace_config()
        };
        let (manager, peer) = manager_with(config).await;
        let target = manager.bind(&key(SESSION_A)).await.expect("bind");
        let old_bridge = peer.session_bridge_id(SESSION_A);
        lock(&manager.shared.state)
            .sessions
            .get_mut(SESSION_A)
            .unwrap()
            .needs_resync = true;
        let task_manager = manager.clone();
        let task_target = target.clone();
        let task = tokio::spawn(async move {
            task_manager
                .shared
                .resync(&task_target, &task_manager.resync)
                .await
        });
        wait_until(
            || peer.request_ids(AGENT_SUBSCRIBE_CONVERSATION_METHOD).len() == 2,
            "重订阅请求",
        )
        .await;
        let request = peer
            .last_request_id(AGENT_SUBSCRIBE_CONVERSATION_METHOD)
            .unwrap();
        peer.inject_response(&old_bridge, request, &ack).await;
        {
            let mut inner = lock(&manager.shared.state);
            let new_bridge = "c01-replacement-bridge".to_owned();
            inner
                .bridges
                .insert(new_bridge.clone(), Bridge::new(&new_bridge, None));
            let mut replacement = SessionEntry::new(target, new_bridge, 65536, 65536);
            replacement.projection.activate("replacement-subscription");
            replacement.needs_resync = false;
            inner.sessions.insert(SESSION_A.to_owned(), replacement);
        }
        let _ = task.await.expect("重订阅任务");
        (manager, peer, old_bridge)
    }

    #[tokio::test(flavor = "current_thread")]
    async fn c01_resync_ack_for_old_bridge_does_not_install_on_replacement() {
        let (manager, peer, old_bridge) = c01_resync_replace_before_install(
            json!({"ack": {"subscriptionId": "late-old-subscription", "mode": "snapshot", "logEpoch": "synthetic-epoch"}}),
        )
        .await;
        let installed = lock(&manager.shared.state)
            .sessions
            .get(SESSION_A)
            .unwrap()
            .projection
            .subscription_id()
            .map(str::to_owned);
        assert_eq!(
            installed.as_deref(),
            Some("replacement-subscription"),
            "旧桥 ACK 不得覆盖新桥投影"
        );
        wait_until(
            || {
                peer.sent().iter().any(|payload| {
                    payload.get("bridgeSessionId").and_then(Value::as_str)
                        == Some(old_bridge.as_str())
                        && payload.get("zcode_type").and_then(Value::as_str) == Some("rpc-frame")
                        && payload
                            .get("dataBase64")
                            .and_then(Value::as_str)
                            .and_then(|data| {
                                base64::engine::general_purpose::STANDARD.decode(data).ok()
                            })
                            .map(|bytes| {
                                let frame = decode_message(&bytes);
                                frame.method.as_deref()
                                    == Some(AGENT_UNSUBSCRIBE_CONVERSATION_METHOD)
                                    && frame.body
                                        == json!([{"subscriptionId": "late-old-subscription"}])
                            })
                            .unwrap_or(false)
                })
            },
            "旧桥迟到订阅退订",
        )
        .await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn c01_resync_failure_for_old_bridge_does_not_change_replacement() {
        let (manager, _peer, _) = c01_resync_replace_before_install(json!({"ack": {}})).await;
        let inner = lock(&manager.shared.state);
        let entry = inner.sessions.get(SESSION_A).unwrap();
        assert_eq!(entry.bridge_id, "c01-replacement-bridge");
        assert_eq!(
            entry.projection.subscription_id(),
            Some("replacement-subscription")
        );
        assert!(!entry.needs_resync, "旧桥失败不得让新桥进入重订阅状态");
    }

    async fn c01_controller_replace_before_install(
        ack: Value,
    ) -> (Arc<BridgeManager>, Arc<Peer>, String, String) {
        let config = PeerConfig {
            silent_methods: vec![CONTROLLER_SUBSCRIBE_METHOD.to_owned()],
            ..single_workspace_config()
        };
        let (manager, peer) = manager_with(config).await;
        let entries = manager
            .shared
            .load_workspaces(1)
            .await
            .expect("workspace listing");
        let workspace_key = entries[0].workspace_key.clone();
        let task_manager = manager.clone();
        let task = tokio::spawn(async move { task_manager.shared.load_tasks(1).await });
        wait_until(
            || !peer.request_ids(CONTROLLER_SUBSCRIBE_METHOD).is_empty(),
            "controller 订阅请求",
        )
        .await;
        let old_bridge = peer.enum_bridge_ids()[0].clone();
        let request = peer.last_request_id(CONTROLLER_SUBSCRIBE_METHOD).unwrap();
        peer.inject_response(&old_bridge, request, &ack).await;
        {
            let mut inner = lock(&manager.shared.state);
            let new_bridge = "c01-replacement-controller".to_owned();
            inner
                .bridges
                .insert(new_bridge.clone(), Bridge::new(&new_bridge, None));
            let view_rows: std::collections::BTreeSet<TaskRow> = inner
                .workspaces
                .as_ref()
                .unwrap()
                .rows
                .values()
                .cloned()
                .collect();
            inner.workspaces.as_mut().unwrap().enum_bridges.insert(
                workspace_key.clone(),
                EnumBridge {
                    bridge_id: new_bridge,
                    workspace_path: WS_A.to_owned(),
                    controller_subscription: Some("replacement-controller-subscription".to_owned()),
                    controller_epoch: Some("c01-replacement-fixture-epoch".to_owned()),
                    controller_cursor: Some(0),
                    seen_workspace_paths: view_rows
                        .iter()
                        .map(|row: &TaskRow| row.workspace_path.clone())
                        .collect(),
                    seen_workspace_paths_overflow: false,
                    view_rows,
                    controller_subscribing: false,
                    controller_invalid: false,
                    controller_attempt: 0,
                    retired_controller_subscriptions: std::collections::BTreeSet::new(),
                    retired_controller_bytes: 0,
                    retired_controller_budget: 64 * 1024,
                    retired_controller_exhausted: false,
                    staged_controller: Vec::new(),
                    staged_controller_bytes: 0,
                    staged_controller_budget: 64 * 1024,
                    controller_staging_overflow: false,
                    subscribed: true,
                    snapshot_seen: true,
                    view_serial: 1,
                    snapshot_misses: 0,
                    next_subscribe_at: None,
                },
            );
        }
        let _ = task.await.expect("controller 任务");
        (manager, peer, old_bridge, workspace_key)
    }

    #[tokio::test(flavor = "current_thread")]
    async fn c01_controller_ack_for_old_bridge_does_not_install_on_replacement() {
        let (manager, peer, old_bridge, workspace_key) = c01_controller_replace_before_install(
            json!({"ack": {"subscriptionId": "late-old-controller", "mode": "snapshot", "logEpoch": "synthetic-epoch"}}),
        )
        .await;
        {
            let inner = lock(&manager.shared.state);
            let bridge = &inner.workspaces.as_ref().unwrap().enum_bridges[&workspace_key];
            assert_eq!(
                bridge.controller_subscription.as_deref(),
                Some("replacement-controller-subscription"),
                "旧桥 ACK 不得覆盖新桥订阅"
            );
            assert!(bridge.subscribed && bridge.snapshot_seen);
        }
        wait_until(
            || {
                peer.sent().iter().any(|payload| {
                    payload.get("bridgeSessionId").and_then(Value::as_str)
                        == Some(old_bridge.as_str())
                        && payload.get("zcode_type").and_then(Value::as_str) == Some("rpc-frame")
                        && payload
                            .get("dataBase64")
                            .and_then(Value::as_str)
                            .and_then(|data| {
                                base64::engine::general_purpose::STANDARD.decode(data).ok()
                            })
                            .map(|bytes| {
                                let frame = decode_message(&bytes);
                                frame.method.as_deref() == Some(CONTROLLER_UNSUBSCRIBE_METHOD)
                                    && frame.body
                                        == json!([{"subscriptionId": "late-old-controller"}])
                            })
                            .unwrap_or(false)
                })
            },
            "旧 controller 桥迟到订阅退订",
        )
        .await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn c01_controller_failure_for_old_bridge_does_not_change_replacement() {
        let (manager, _peer, _, workspace_key) =
            c01_controller_replace_before_install(json!({"ack": {}})).await;
        let inner = lock(&manager.shared.state);
        let bridge = &inner.workspaces.as_ref().unwrap().enum_bridges[&workspace_key];
        assert_eq!(bridge.bridge_id, "c01-replacement-controller");
        assert_eq!(
            bridge.controller_subscription.as_deref(),
            Some("replacement-controller-subscription")
        );
        assert!(bridge.subscribed && bridge.snapshot_seen);
        assert_eq!(bridge.snapshot_misses, 0);
        assert!(bridge.next_subscribe_at.is_none());
    }

    async fn c01_manager_waiting_for_controller() -> (Arc<BridgeManager>, Arc<Peer>) {
        let peer = Peer::new(PeerConfig {
            controller_snapshot: false,
            ..single_workspace_config()
        });
        let mut timing = BridgeTiming::test();
        timing.task_window = Duration::from_secs(10);
        let manager = Arc::new(BridgeManager::with_timing(peer.clone(), timing));
        peer.attach(&manager);
        manager.invalidate(1).await;
        (manager, peer)
    }

    async fn c01_wait_for_installed_controller(manager: &BridgeManager) {
        wait_until(
            || {
                lock(&manager.shared.state)
                    .workspaces
                    .as_ref()
                    .is_some_and(|cache| {
                        cache
                            .enum_bridges
                            .values()
                            .any(|bridge| bridge.subscribed && !bridge.snapshot_seen)
                    })
            },
            "controller ACK 已安装、快照尚未到达",
        )
        .await;
    }

    #[tokio::test]
    async fn c01_invalidate_interrupts_load_tasks_waiting_for_controller_snapshot() {
        let (manager, _peer) = c01_manager_waiting_for_controller().await;
        manager
            .shared
            .load_workspaces(1)
            .await
            .expect("workspace listing");
        let old_manager = manager.clone();
        let old = tokio::spawn(async move { old_manager.shared.load_tasks(1).await });
        c01_wait_for_installed_controller(&manager).await;
        manager.invalidate(2).await;
        let result = tokio::time::timeout(Duration::from_secs(1), old)
            .await
            .expect("失效后旧 load_tasks 必须及时退出，不能等待旧收帧窗")
            .expect("旧 load_tasks 任务");
        assert!(result
            .expect_err("旧代必须失败")
            .is(codes::STALE_GENERATION));
    }

    #[tokio::test]
    async fn c01_same_generation_invalidate_interrupts_controller_snapshot_wait() {
        let (manager, _peer) = c01_manager_waiting_for_controller().await;
        manager
            .shared
            .load_workspaces(1)
            .await
            .expect("workspace listing");
        let old_manager = manager.clone();
        let old = tokio::spawn(async move { old_manager.shared.load_tasks(1).await });
        c01_wait_for_installed_controller(&manager).await;
        manager.invalidate(1).await;
        let result = tokio::time::timeout(Duration::from_secs(1), old)
            .await
            .expect("同代清空缓存后不得等待旧收帧窗")
            .expect("load_tasks 任务");
        assert!(result.expect_err("缓存已清空").is(codes::NOT_READY));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn c01_controller_deadline_and_invalidate_returns_stale_generation() {
        let peer = Peer::new(PeerConfig {
            controller_snapshot: false,
            ..single_workspace_config()
        });
        let mut timing = BridgeTiming::test();
        timing.task_window = Duration::from_millis(100);
        let manager = Arc::new(BridgeManager::with_timing(peer.clone(), timing));
        peer.attach(&manager);
        manager.invalidate(1).await;
        manager
            .shared
            .load_workspaces(1)
            .await
            .expect("workspace listing");
        let old_manager = manager.clone();
        let old = tokio::spawn(async move { old_manager.shared.load_tasks(1).await });
        c01_wait_for_installed_controller(&manager).await;
        // 禁止旧任务运行，直至系统时钟越过截止点且换代完成；随后同时处理超时和失效。
        std::thread::sleep(Duration::from_millis(120));
        manager.invalidate(2).await;
        let result = tokio::time::timeout(Duration::from_secs(1), old)
            .await
            .expect("截止与换代后任务必须退出")
            .expect("load_tasks 任务");
        assert!(result
            .expect_err("旧代必须失败")
            .is(codes::STALE_GENERATION));
    }

    #[tokio::test]
    async fn c01_invalidate_unblocks_new_bind_during_old_controller_snapshot_wait() {
        let (manager, peer) = c01_manager_waiting_for_controller().await;
        let old_manager = manager.clone();
        let old = tokio::spawn(async move { old_manager.bind(&key(SESSION_A)).await });
        c01_wait_for_installed_controller(&manager).await;
        manager.invalidate(2).await;
        let new_manager = manager.clone();
        let new = tokio::spawn(async move { new_manager.bind(&key(SESSION_A)).await });
        tokio::time::timeout(Duration::from_secs(1), async {
            wait_until(
                || peer.request_ids(CONTROLLER_SUBSCRIBE_METHOD).len() >= 2,
                "新代 controller 订阅",
            )
            .await;
        })
        .await
        .expect("新代 bind 不得被旧收帧窗阻塞");
        c01_wait_for_installed_controller(&manager).await;
        let (bridge, subscription) = {
            let inner = lock(&manager.shared.state);
            let bridge = inner
                .workspaces
                .as_ref()
                .unwrap()
                .enum_bridges
                .values()
                .next()
                .unwrap();
            (
                bridge.bridge_id.clone(),
                bridge.controller_subscription.clone().unwrap(),
            )
        };
        inject_controller_snapshot(&peer, &bridge, &subscription, SESSION_A).await;
        let result = tokio::time::timeout(Duration::from_secs(1), old)
            .await
            .expect("旧 bind 必须及时退出")
            .expect("旧 bind 任务");
        assert!(result
            .expect_err("旧代必须失败")
            .is(codes::STALE_GENERATION));
        let target = tokio::time::timeout(Duration::from_secs(1), new)
            .await
            .expect("新代 bind 必须完成")
            .expect("新 bind 任务")
            .expect("新代绑定成功");
        assert_eq!(target.bridge_generation(), 2);
    }

    async fn controller_resubscribe_before_ack() -> (
        Arc<BridgeManager>,
        Arc<Peer>,
        String,
        String,
        u32,
        tokio::task::JoinHandle<ZResult<Vec<TaskRow>>>,
    ) {
        let config = PeerConfig {
            controller_snapshot: false,
            silent_methods_from_call: vec![(CONTROLLER_SUBSCRIBE_METHOD.to_owned(), 2)],
            ..single_workspace_config()
        };
        let (manager, peer) = manager_with(config).await;
        manager
            .shared
            .load_workspaces(1)
            .await
            .expect("workspace listing");
        let error = manager
            .shared
            .load_tasks(1)
            .await
            .expect_err("首次订阅无快照时索引未就绪");
        assert!(
            error.is(codes::NOT_READY),
            "无快照必须返回 not_ready: {error:?}"
        );
        let bridge = peer.enum_bridge_ids()[0].clone();
        let old_subscription = {
            let inner = lock(&manager.shared.state);
            inner
                .workspaces
                .as_ref()
                .unwrap()
                .enum_bridges
                .values()
                .next()
                .unwrap()
                .controller_subscription
                .clone()
                .expect("first ACK")
        };
        tokio::time::sleep(BridgeTiming::test().controller_backoff + Duration::from_millis(30))
            .await;
        let task_manager = manager.clone();
        let task = tokio::spawn(async move { task_manager.shared.load_tasks(1).await });
        wait_until(
            || peer.request_ids(CONTROLLER_SUBSCRIBE_METHOD).len() == 2,
            "重订阅请求",
        )
        .await;
        let request = peer.last_request_id(CONTROLLER_SUBSCRIBE_METHOD).unwrap();
        (manager, peer, bridge, old_subscription, request, task)
    }

    async fn inject_controller_snapshot(
        peer: &Peer,
        bridge: &str,
        subscription: &str,
        task_id: &str,
    ) {
        let listen = peer.inner.lock().unwrap().listen[bridge];
        let event = json!({
            "topic": CONTROLLER_TASKS_INDEX_TOPIC,
            "subscriptionId": subscription,
            "logEpoch": "synthetic-epoch",
            "fromSeq": 0,
            "toSeq": 1,
            "sentAt": 0,
            "payload": {"kind": "snapshot", "snapshot": {
                "protocolVersion": 1,
                "logEpoch": "synthetic-epoch",
                "tasks": [task_row(WS_A, task_id, "snapshot")]
            }}
        });
        peer.inject_frame(
            bridge,
            channel_message(json!([RESPONSE_TYPE_EVENT_FIRE, listen]), &event),
        )
        .await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn controller_snapshot_before_ack_is_staged_until_matching_ack() {
        let (manager, peer, bridge, _, request, task) = controller_resubscribe_before_ack().await;
        inject_controller_snapshot(&peer, &bridge, "new-controller", SESSION_A).await;
        {
            let inner = lock(&manager.shared.state);
            let cache = inner.workspaces.as_ref().unwrap();
            assert!(!cache.rows_ready(), "ACK 前快照不得标记 ready");
            assert!(cache.rows.is_empty(), "ACK 前快照不得应用");
        }
        peer.inject_response(
            &bridge,
            request,
            &json!({"ack": {"subscriptionId": "new-controller", "mode": "snapshot", "logEpoch": "synthetic-epoch"}}),
        )
        .await;
        let rows = task.await.expect("重订阅任务").expect("重订阅成功");
        assert_eq!(
            rows.iter()
                .map(|row| row.task_id.as_str())
                .collect::<Vec<_>>(),
            vec![SESSION_A],
            "匹配 ACK 的暂存快照必须应用"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn old_controller_snapshot_before_ack_cannot_make_new_subscription_ready() {
        let (manager, peer, bridge, old_subscription, request, task) =
            controller_resubscribe_before_ack().await;
        inject_controller_snapshot(&peer, &bridge, &old_subscription, SESSION_B).await;
        peer.inject_response(
            &bridge,
            request,
            &json!({"ack": {"subscriptionId": "new-controller", "mode": "snapshot", "logEpoch": "synthetic-epoch"}}),
        )
        .await;
        let error = task
            .await
            .expect("重订阅任务")
            .expect_err("旧快照不能使新订阅就绪");
        assert!(
            error.is(codes::NOT_READY),
            "无新快照必须返回 not_ready: {error:?}"
        );
        let inner = lock(&manager.shared.state);
        let cache = inner.workspaces.as_ref().unwrap();
        assert!(cache.rows.is_empty(), "旧订阅快照不得应用于新订阅");
        assert!(!cache.rows_ready(), "旧订阅快照不得标记新订阅 ready");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn controller_pre_ack_gap_discards_staged_snapshot_and_late_ack() {
        let (manager, peer, bridge, _, request, task) = controller_resubscribe_before_ack().await;
        inject_controller_snapshot(&peer, &bridge, "gap-controller", SESSION_A).await;
        *peer.inner.lock().unwrap().seq.get_mut(&bridge).unwrap() += 1;
        inject_controller_snapshot(&peer, &bridge, "gap-controller", SESSION_B).await;
        peer.inject_response(
            &bridge,
            request,
            &json!({"ack": {"subscriptionId": "gap-controller", "mode": "snapshot", "logEpoch": "synthetic-epoch"}}),
        )
        .await;
        let _ = task.await.expect("重订阅任务结束");
        let inner = lock(&manager.shared.state);
        let cache = inner.workspaces.as_ref().unwrap();
        assert!(!cache.rows_ready(), "物理缺口后的旧 ACK 不得令旧快照 ready");
        assert!(cache.rows.is_empty(), "物理缺口后的旧快照不得重放");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn controller_pre_ack_overflow_releases_subscription_and_backs_off() {
        let (manager, peer, bridge, _, request, task) = controller_resubscribe_before_ack().await;
        {
            let mut inner = lock(&manager.shared.state);
            inner
                .workspaces
                .as_mut()
                .unwrap()
                .enum_bridges
                .values_mut()
                .next()
                .unwrap()
                .staged_controller_budget = 1;
        }
        inject_controller_snapshot(&peer, &bridge, "overflow-controller", SESSION_A).await;
        peer.inject_response(
            &bridge,
            request,
            &json!({"ack": {"subscriptionId": "overflow-controller", "mode": "snapshot", "logEpoch": "synthetic-epoch"}}),
        )
        .await;
        assert!(
            task.await.expect("重订阅任务结束").is_err(),
            "暂存溢出必须拒绝订阅"
        );
        inject_controller_snapshot(&peer, &bridge, "overflow-controller", SESSION_B).await;
        {
            let inner = lock(&manager.shared.state);
            let cache = inner.workspaces.as_ref().unwrap();
            let controller = cache.enum_bridges.values().next().unwrap();
            assert!(
                controller.controller_subscription.is_none(),
                "溢出 ACK 不得安装活跃 ID"
            );
            assert!(!cache.rows_ready(), "后续帧不得令溢出订阅 ready");
            assert!(
                controller
                    .next_subscribe_at
                    .is_some_and(|at| at > Instant::now()),
                "溢出后应进入退避"
            );
        }
        wait_until(
            || {
                channel_frames(&peer).iter().any(|frame| {
                    frame.method.as_deref() == Some(CONTROLLER_UNSUBSCRIBE_METHOD)
                        && frame.body == json!([{"subscriptionId": "overflow-controller"}])
                })
            },
            "溢出订阅退订",
        )
        .await;
        let count = peer.request_ids(CONTROLLER_SUBSCRIBE_METHOD).len();
        let _ = manager.shared.load_tasks(1).await;
        assert_eq!(
            peer.request_ids(CONTROLLER_SUBSCRIBE_METHOD).len(),
            count,
            "退避期间不得重试"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn controller_pre_ack_retired_frames_do_not_consume_staging_budget() {
        let (manager, peer, bridge, old_subscription, request, task) =
            controller_resubscribe_before_ack().await;
        for _ in 0..MAX_STAGED_CONVERSATION_FRAMES {
            inject_controller_snapshot(&peer, &bridge, &old_subscription, SESSION_B).await;
        }
        inject_controller_snapshot(&peer, &bridge, "fresh-controller", SESSION_A).await;
        peer.inject_response(
            &bridge,
            request,
            &json!({"ack": {"subscriptionId": "fresh-controller", "mode": "snapshot", "logEpoch": "synthetic-epoch"}}),
        )
        .await;
        let rows = task
            .await
            .expect("重订阅任务结束")
            .expect("旧帧不得导致溢出");
        assert_eq!(
            rows.iter()
                .map(|row| row.task_id.as_str())
                .collect::<Vec<_>>(),
            vec![SESSION_A]
        );
        assert!(lock(&manager.shared.state)
            .workspaces
            .as_ref()
            .unwrap()
            .rows_ready());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn c01_older_retired_frames_cannot_overflow_next_subscription() {
        let (manager, peer, bridge, old, request, task) = controller_resubscribe_before_ack().await;
        {
            let mut inner = lock(&manager.shared.state);
            inner
                .workspaces
                .as_mut()
                .unwrap()
                .enum_bridges
                .values_mut()
                .next()
                .unwrap()
                .staged_controller_budget = 1;
        }
        inject_controller_snapshot(&peer, &bridge, "controller-b", SESSION_B).await;
        peer.inject_response(
            &bridge,
            request,
            &json!({"ack": {"subscriptionId": "controller-b", "mode": "snapshot", "logEpoch": "synthetic-epoch"}}),
        )
        .await;
        assert!(task.await.unwrap().is_err());
        {
            let mut inner = lock(&manager.shared.state);
            let controller = inner
                .workspaces
                .as_mut()
                .unwrap()
                .enum_bridges
                .values_mut()
                .next()
                .unwrap();
            controller.staged_controller_budget = 64 * 1024;
            controller.next_subscribe_at = None;
        }
        let task_manager = manager.clone();
        let next = tokio::spawn(async move { task_manager.shared.load_tasks(1).await });
        wait_until(
            || peer.request_ids(CONTROLLER_SUBSCRIBE_METHOD).len() == 3,
            "第三次订阅请求",
        )
        .await;
        let request = peer.last_request_id(CONTROLLER_SUBSCRIBE_METHOD).unwrap();
        for _ in 0..MAX_STAGED_CONVERSATION_FRAMES {
            inject_controller_snapshot(&peer, &bridge, &old, SESSION_B).await;
        }
        inject_controller_snapshot(&peer, &bridge, "controller-c", SESSION_A).await;
        peer.inject_response(
            &bridge,
            request,
            &json!({"ack": {"subscriptionId": "controller-c", "mode": "snapshot", "logEpoch": "synthetic-epoch"}}),
        )
        .await;
        let rows = next
            .await
            .unwrap()
            .expect("A 的迟到帧不得挤占 C 的暂存预算");
        assert_eq!(
            rows.iter()
                .map(|row| row.task_id.as_str())
                .collect::<Vec<_>>(),
            vec![SESSION_A]
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn c01_retiring_active_controller_at_capacity_emits_no_subscribe() {
        let (manager, peer) = manager_with(basic_config()).await;
        manager.shared.load_workspaces(1).await.unwrap();
        manager.shared.load_tasks(1).await.unwrap();
        {
            let mut inner = lock(&manager.shared.state);
            let bridge = inner
                .workspaces
                .as_mut()
                .unwrap()
                .enum_bridges
                .values_mut()
                .next()
                .unwrap();
            bridge.retired_controller_budget = bridge.retired_controller_bytes;
            bridge.snapshot_seen = false;
            bridge.subscribed = false;
        }
        let before = peer.request_ids(CONTROLLER_SUBSCRIBE_METHOD).len();
        let _ = manager.shared.load_tasks(1).await;
        assert_eq!(
            peer.request_ids(CONTROLLER_SUBSCRIBE_METHOD).len(),
            before,
            "退役触发耗尽后不得发送新订阅"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn c01_retired_id_capacity_exhaustion_rejects_further_subscriptions() {
        let (manager, peer, bridge, old, request, task) = controller_resubscribe_before_ack().await;
        let mut pending = Some((request, task));
        let mut rejected = false;
        // 对单条物理桥持续制造可达的退役 ID；实现须有有限上限并在耗尽时拒绝。
        for index in 0..=MAX_RETIRED_CONTROLLER_SUBSCRIPTIONS {
            let (request, task) = pending.take().unwrap();
            {
                let mut inner = lock(&manager.shared.state);
                inner
                    .workspaces
                    .as_mut()
                    .unwrap()
                    .enum_bridges
                    .values_mut()
                    .next()
                    .unwrap()
                    .staged_controller_budget = 1;
            }
            let subscription = format!("capacity-controller-{index}");
            inject_controller_snapshot(&peer, &bridge, &subscription, SESSION_B).await;
            peer.inject_response(
                &bridge,
                request,
                &json!({"ack": {"subscriptionId": subscription, "mode": "snapshot", "logEpoch": "synthetic-epoch"}}),
            )
            .await;
            assert!(task.await.unwrap().is_err());
            {
                let mut inner = lock(&manager.shared.state);
                let controller = inner
                    .workspaces
                    .as_mut()
                    .unwrap()
                    .enum_bridges
                    .values_mut()
                    .next()
                    .unwrap();
                controller.next_subscribe_at = None;
                controller.snapshot_misses = 0;
            }
            let before = peer.request_ids(CONTROLLER_SUBSCRIBE_METHOD).len();
            let task_manager = manager.clone();
            let next = tokio::spawn(async move { task_manager.shared.load_tasks(1).await });
            wait_until(
                || {
                    peer.request_ids(CONTROLLER_SUBSCRIBE_METHOD).len() > before
                        || lock(&manager.shared.state)
                            .workspaces
                            .as_ref()
                            .unwrap()
                            .enum_bridges
                            .values()
                            .next()
                            .unwrap()
                            .retired_controller_exhausted
                },
                "订阅发送或退役 ID 容量耗尽",
            )
            .await;
            if lock(&manager.shared.state)
                .workspaces
                .as_ref()
                .unwrap()
                .enum_bridges
                .values()
                .next()
                .unwrap()
                .retired_controller_exhausted
            {
                let outcome = tokio::time::timeout(
                    BridgeTiming::test().task_window + Duration::from_secs(1),
                    next,
                )
                .await
                .expect("收帧窗须有界")
                .unwrap();
                let error = outcome.expect_err("耗尽不得返回成功空索引");
                assert!(
                    error.is(codes::NOT_READY),
                    "耗尽必须返回 NOT_READY: {error:?}"
                );
                assert_eq!(
                    peer.request_ids(CONTROLLER_SUBSCRIBE_METHOD).len(),
                    before,
                    "耗尽后不得发送订阅请求"
                );
                rejected = true;
                break;
            }
            assert!(
                peer.request_ids(CONTROLLER_SUBSCRIBE_METHOD).len() > before,
                "订阅既未拒绝也未发送"
            );
            pending = Some((
                peer.last_request_id(CONTROLLER_SUBSCRIBE_METHOD).unwrap(),
                next,
            ));
        }
        assert!(
            rejected,
            "退役 ID 达到有界容量后必须保守拒绝，不能遗忘仍可达的旧 ID {old}"
        );
        inject_controller_snapshot(&peer, &bridge, &old, SESSION_B).await;
        {
            let inner = lock(&manager.shared.state);
            let cache = inner.workspaces.as_ref().unwrap();
            assert!(!cache.rows_ready(), "耗尽后最早旧帧不得使当前索引 ready");
            assert!(cache.rows.is_empty(), "耗尽后最早旧帧不得写入索引");
        }
        let before = peer.request_ids(CONTROLLER_SUBSCRIBE_METHOD).len();
        let outcome = tokio::time::timeout(
            BridgeTiming::test().task_window + Duration::from_secs(1),
            manager.shared.load_tasks(1),
        )
        .await
        .expect("收帧窗须有界");
        // 执行单 C01c：全部候选桥耗尽且无权威覆盖时返回 NOT_READY——不伪装成
        // 「成功空列表」（空列表会被上层当成「窗口里没有任务」而放行其它判定）。
        let error = outcome.expect_err("耗尽不得返回成功空索引");
        assert!(
            error.is(codes::NOT_READY),
            "耗尽必须返回 NOT_READY: {error:?}"
        );
        assert_eq!(
            peer.request_ids(CONTROLLER_SUBSCRIBE_METHOD).len(),
            before,
            "耗尽后不得发送新订阅请求"
        );
        inject_controller_snapshot(&peer, &bridge, &old, SESSION_B).await;
        let inner = lock(&manager.shared.state);
        let cache = inner.workspaces.as_ref().unwrap();
        assert!(!cache.rows_ready(), "下一次订阅被拒后旧帧不得使索引 ready");
        assert!(cache.rows.is_empty(), "下一次订阅被拒后旧帧不得写入索引");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn c01_invalidated_controller_ack_id_cannot_consume_next_staging_budget() {
        let (manager, peer, bridge, _, request, task) = controller_resubscribe_before_ack().await;
        let gap = json!({"zcode_type": "rpc-frame", "bridgeSessionId": bridge});
        assert!(manager.on_data(gap).await.is_err());
        peer.inject_response(
            &bridge,
            request,
            &json!({"ack": {"subscriptionId": "invalidated-controller", "mode": "snapshot", "logEpoch": "synthetic-epoch"}}),
        )
        .await;
        assert!(task.await.unwrap().is_err(), "失效尝试的 ACK 不得安装");
        let task_manager = manager.clone();
        let next = tokio::spawn(async move { task_manager.shared.load_tasks(1).await });
        wait_until(
            || peer.request_ids(CONTROLLER_SUBSCRIBE_METHOD).len() == 3,
            "失效 ACK 后重订阅",
        )
        .await;
        let request = peer.last_request_id(CONTROLLER_SUBSCRIBE_METHOD).unwrap();
        for _ in 0..MAX_STAGED_CONVERSATION_FRAMES {
            inject_controller_snapshot(&peer, &bridge, "invalidated-controller", SESSION_B).await;
        }
        inject_controller_snapshot(&peer, &bridge, "valid-controller", SESSION_A).await;
        peer.inject_response(
            &bridge,
            request,
            &json!({"ack": {"subscriptionId": "valid-controller", "mode": "snapshot", "logEpoch": "synthetic-epoch"}}),
        )
        .await;
        let rows = next
            .await
            .unwrap()
            .expect("作废 ACK 的旧帧不得挤占有效快照预算");
        assert_eq!(
            rows.iter()
                .map(|row| row.task_id.as_str())
                .collect::<Vec<_>>(),
            vec![SESSION_A]
        );
        assert!(lock(&manager.shared.state)
            .workspaces
            .as_ref()
            .unwrap()
            .rows_ready());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn c01_invalidated_ack_exhaustion_revokes_newer_controller() {
        let (manager, peer, bridge, _, old_request, old_task) =
            controller_resubscribe_before_ack().await;
        assert!(manager
            .on_data(json!({"zcode_type": "rpc-frame", "bridgeSessionId": bridge}))
            .await
            .is_err());

        let task_manager = manager.clone();
        let next = tokio::spawn(async move { task_manager.shared.load_tasks(1).await });
        wait_until(
            || peer.request_ids(CONTROLLER_SUBSCRIBE_METHOD).len() == 3,
            "较新 controller 订阅在途",
        )
        .await;
        let new_request = peer.last_request_id(CONTROLLER_SUBSCRIBE_METHOD).unwrap();
        peer.inject_response(
            &bridge,
            new_request,
            &json!({"ack": {"subscriptionId": "newer-controller", "mode": "snapshot", "logEpoch": "synthetic-epoch"}}),
        )
        .await;
        inject_controller_snapshot(&peer, &bridge, "newer-controller", SESSION_A).await;
        let rows = next.await.unwrap().expect("较新订阅成功");
        assert_eq!(
            rows.iter()
                .map(|row| row.task_id.as_str())
                .collect::<Vec<_>>(),
            vec![SESSION_A]
        );
        {
            let mut inner = lock(&manager.shared.state);
            let cache = inner.workspaces.as_mut().unwrap();
            assert!(cache.rows_ready(), "较新订阅必须先就绪");
            let controller = cache.enum_bridges.values_mut().next().unwrap();
            assert_eq!(
                controller.controller_subscription.as_deref(),
                Some("newer-controller")
            );
            controller.retired_controller_budget = controller.retired_controller_bytes;
        }

        peer.inject_response(
            &bridge,
            old_request,
            &json!({"ack": {"subscriptionId": "invalidated-controller", "mode": "snapshot", "logEpoch": "synthetic-epoch"}}),
        )
        .await;
        assert!(old_task.await.unwrap().is_err(), "作废 ACK 不得安装");
        assert!(
            lock(&manager.shared.state)
                .workspaces
                .as_ref()
                .unwrap()
                .enum_bridges
                .values()
                .next()
                .unwrap()
                .retired_controller_exhausted
        );
        inject_controller_snapshot(&peer, &bridge, "newer-controller", SESSION_B).await;
        let released = tokio::time::timeout(Duration::from_millis(300), async {
            loop {
                if channel_frames(&peer).iter().any(|frame| {
                    frame.method.as_deref() == Some(CONTROLLER_UNSUBSCRIBE_METHOD)
                        && frame.body == json!([{"subscriptionId": "newer-controller"}])
                }) {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .is_ok();
        let inner = lock(&manager.shared.state);
        let cache = inner.workspaces.as_ref().unwrap();
        let controller = cache.enum_bridges.values().next().unwrap();
        assert_eq!(
            (
                cache.rows.is_empty(),
                cache.rows_ready(),
                controller.snapshot_seen,
                controller.controller_subscription.is_none(),
                released
            ),
            (true, false, false, true, true),
            "耗尽后必须清除旧行和 ready、拒绝后续帧，并尽力退订活跃 ID"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn c01_exhausted_workspace_partial_foreign_view_cannot_confirm_other_target() {
        let config = PeerConfig {
            workspaces: vec![
                workspace_entry(WS_A, Some("ws-a-identity"), "A"),
                workspace_entry(WS_B, Some("ws-b-identity"), "B"),
            ],
            tasks: vec![task_row(WS_A, SESSION_A, "target")],
            ..PeerConfig::default()
        };
        let (manager, _peer) = manager_with(config).await;
        manager
            .bind(&key(SESSION_A))
            .await
            .expect("initial binding");
        {
            let mut inner = lock(&manager.shared.state);
            let cache = inner.workspaces.as_mut().unwrap();
            let a = cache
                .enum_bridges
                .values_mut()
                .find(|b| b.workspace_path == WS_A)
                .unwrap();
            a.retired_controller_exhausted = true;
            let b = cache
                .enum_bridges
                .values_mut()
                .find(|b| b.workspace_path == WS_B)
                .unwrap();
            let mut other = b
                .view_rows
                .iter()
                .find(|row| row.workspace_path == WS_A)
                .unwrap()
                .clone();
            b.view_rows.retain(|row| row.workspace_path != WS_A);
            other.task_id = "other-task".to_owned();
            b.view_rows.insert(other);
        }
        let error = manager
            .bind(&key(SESSION_A))
            .await
            .expect_err("partial foreign view cannot prove coverage");
        assert!(
            error.is(codes::NOT_READY),
            "expected NOT_READY, got {error:?}"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn c01_exhausted_workspace_does_not_block_healthy_workspace_index() {
        let config = PeerConfig {
            controller_workspace_scoped: true,
            workspaces: vec![
                workspace_entry(WS_A, Some("ws-a-identity"), "A"),
                workspace_entry(WS_B, Some("ws-b-identity"), "B"),
            ],
            tasks: vec![
                task_row(WS_A, SESSION_A, "A"),
                task_row(WS_B, SESSION_B, "B"),
            ],
            ..PeerConfig::default()
        };
        let (manager, peer) = manager_with(config).await;
        manager
            .shared
            .load_workspaces(1)
            .await
            .expect("workspace listing");
        let initial = manager.shared.load_tasks(1).await.expect("初始索引");
        assert_eq!(initial.len(), 2);
        let bridge_a = peer.enum_bridge_for_workspace_key("ws-a-identity");
        let bridge_b = peer.enum_bridge_for_workspace_key("ws-b-identity");
        assert_ne!(bridge_a, bridge_b, "两工作区必须使用不同的真实桥");
        for bridge in [&bridge_a, &bridge_b] {
            assert!(manager
                .on_data(json!({"zcode_type": "rpc-frame", "bridgeSessionId": bridge}))
                .await
                .is_err());
        }
        {
            let mut inner = lock(&manager.shared.state);
            let a = inner
                .workspaces
                .as_mut()
                .unwrap()
                .enum_bridges
                .values_mut()
                .find(|item| item.bridge_id == bridge_a)
                .unwrap();
            a.retired_controller_budget = a.retired_controller_bytes;
            a.retire_controller_subscription("capacity-overflow-id");
            assert!(a.retired_controller_exhausted);
        }
        let requests_before = peer
            .inner
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter(|(id, method, _)| id == &bridge_a && method == CONTROLLER_SUBSCRIBE_METHOD)
            .count();
        let rows = manager
            .shared
            .load_tasks(1)
            .await
            .expect("健康 workspace 仍可枚举");
        // 窗口级全局视图：健康桥 B 仍携带全窗口行，所以 B 自己的行必须在场；
        // N1 的真实要求是「健康 workspace 仍可绑定」，不是「只剩 B 的行」。
        assert!(
            rows.iter().any(|row| row.task_id == SESSION_B),
            "健康 workspace 的行必须仍可枚举: {rows:?}"
        );
        let bind_b = manager.bind(&key(SESSION_B)).await;
        assert!(bind_b.is_ok(), "健康 workspace 必须仍可绑定");
        let requests_after = peer
            .inner
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter(|(id, method, _)| id == &bridge_a && method == CONTROLLER_SUBSCRIBE_METHOD)
            .count();
        assert_eq!(
            requests_after, requests_before,
            "耗尽 workspace 不得发新订阅"
        );
        // 健康 bridge 的恢复方式可以是缺口后的定向重订阅，也可以是其订阅已自动
        // 续上首个快照（subscribed=true）。N1 的可观察要求是「健康 workspace 仍
        // 可用」，上面的 bind 成功已证明；这里只断言它至少完成过一次订阅。
        assert!(
            peer.inner
                .lock()
                .unwrap()
                .requests
                .iter()
                .filter(|(id, method, _)| id == &bridge_b && method == CONTROLLER_SUBSCRIBE_METHOD)
                .count()
                >= 1,
            "健康 workspace 必须至少完成一次订阅"
        );
    }

    fn r13_dump_views(manager: &BridgeManager, case: &str) {
        let inner = lock(&manager.shared.state);
        let cache = inner.workspaces.as_ref().unwrap();
        for bridge in cache.enum_bridges.values() {
            eprintln!(
                "R13 {case} workspace={} bridge={} snapshot={} invalid={} exhausted={} rows={:?}",
                bridge.workspace_path,
                bridge.bridge_id,
                bridge.snapshot_seen,
                bridge.controller_invalid,
                bridge.retired_controller_exhausted,
                bridge.view_rows
            );
        }
    }

    #[tokio::test]
    async fn c01_old_controller_attempt_drop_preserves_new_inflight_attempt() {
        let (manager, _) = manager_with(basic_config()).await;
        manager.shared.load_workspaces(1).await.unwrap();
        manager.shared.load_tasks(1).await.unwrap();
        let (workspace_key, bridge_id) = {
            let mut inner = lock(&manager.shared.state);
            let cache = inner.workspaces.as_mut().unwrap();
            let (key, bridge) = cache.enum_bridges.iter_mut().next().unwrap();
            bridge.controller_attempt = 2;
            bridge.controller_subscribing = true;
            (key.clone(), bridge.bridge_id.clone())
        };
        drop(InflightControllerAttempt {
            state: manager.shared.state.clone(),
            generation: 1,
            workspace_key: workspace_key.clone(),
            bridge_id,
            attempt: 1,
            // 直接构造守卫以验证 Drop 行为：必须 armed 才会收敛状态。
            armed: true,
        });
        let inner = lock(&manager.shared.state);
        assert!(
            inner.workspaces.as_ref().unwrap().enum_bridges[&workspace_key].controller_subscribing,
            "旧 attempt 取消不能清除新 attempt 的在途状态"
        );
    }

    // -----------------------------------------------------------------------
    // C-4：所属桥当代性 / 冲突范围当代覆盖
    // -----------------------------------------------------------------------

    /// 反例 1：所属桥（A）已用新快照删除目标，外桥（B）仍报旧行 →
    /// 不得授予写权（`all_rows()` 并集会把它带回来；`confirmed_row` 必须
    /// 以所属桥的当代 `view_rows` 为准）。
    #[tokio::test(flavor = "current_thread")]
    async fn c04_deleted_target_hidden_by_foreign_stale_row_is_not_writable() {
        let config = PeerConfig {
            workspaces: vec![
                workspace_entry(WS_A, Some("ws-a-identity"), "A"),
                workspace_entry(WS_B, Some("ws-b-identity"), "B"),
            ],
            tasks: vec![
                task_row(WS_A, SESSION_A, "target"),
                task_row(WS_B, SESSION_B, "other"),
            ],
            ..PeerConfig::default()
        };
        let (manager, peer) = manager_with(config).await;
        manager
            .bind(&key(SESSION_A))
            .await
            .expect("完整索引下先建立绑定");

        // 反例前提：A 的所属桥仍健康，但当代视图不再含目标；B（外桥）仍报旧行。
        {
            let mut inner = lock(&manager.shared.state);
            let cache = inner.workspaces.as_mut().unwrap();
            let b_bridge_id = cache
                .enum_bridges
                .values()
                .find(|bridge| bridge.workspace_path == WS_B)
                .map(|bridge| bridge.bridge_id.clone())
                .expect("B 枚举桥");
            let stale_row = {
                let a = cache
                    .enum_bridges
                    .values()
                    .find(|bridge| bridge.workspace_path == WS_A)
                    .expect("A 枚举桥");
                a.view_rows
                    .iter()
                    .find(|row| row.task_id == SESSION_A)
                    .cloned()
                    .expect("A 当代视图原有目标行")
            };
            let a = cache
                .enum_bridges
                .values_mut()
                .find(|bridge| bridge.workspace_path == WS_A)
                .unwrap();
            // 按 taskId 删除（快照行的 workspace_identity 可能为 `None`，按值删不可靠）。
            a.view_rows.retain(|row| row.task_id != SESSION_A);
            assert!(
                !a.view_rows.iter().any(|row| row.task_id == SESSION_A),
                "前置：所属桥的当代视图必须已不含目标"
            );
            // 所属桥仍确认（有快照、未耗尽、未拒收）：这正是「健康但已删除」。
            assert!(a.snapshot_seen && !a.controller_invalid && !a.retired_controller_exhausted);
            let b = cache
                .enum_bridges
                .values_mut()
                .find(|bridge| bridge.bridge_id == b_bridge_id)
                .unwrap();
            b.view_rows.insert(stale_row);
            assert!(WorkspaceCache::bridge_confirms(b));
            // 并集仍能看到该行（证明本用例不是空断言：旧实现正因此放行）。
            assert!(cache.all_rows().iter().any(|row| row.task_id == SESSION_A));
        }

        let error = manager
            .bind(&key(SESSION_A))
            .await
            .expect_err("所属桥已删除目标时不得沿用外桥旧行");
        assert!(
            error.is(codes::NOT_READY),
            "期望 NOT_READY（所属桥当代视图缺行），实际 {error:?}"
        );
        // 零新 socket/订阅：拒绝发生在索引层，不再追求「换一个桥再试」。
        assert!(peer.enum_bridge_ids().len() <= 2, "不得为旧行新开枚举桥");
    }

    /// 反例 2：耗尽桥 A 的**当代残存视图**里仍有一个同 ID 目标（不同地址），
    /// 但它与目标 workspace 的历史/当代路径证据不相交 → 旧实现会按「路径不重叠」
    /// 放行 B 的同 ID 目标。C-4 要求：耗尽桥无法证明不含重复时不得授予写权。
    ///
    /// 这是与旧实现严格可区分的形态：`seen_workspace_paths` 只含 A 自己的路径，
    /// 确认视图（B）里也没有 A 路径的行——旧三条判据全部通过，只有「不可信视图
    /// 曾报告过同 taskId」这一条能拦下它。
    #[tokio::test(flavor = "current_thread")]
    async fn c04_exhausted_bridge_cannot_hide_healthy_duplicate() {
        let config = PeerConfig {
            workspaces: vec![
                workspace_entry(WS_A, Some("ws-a-identity"), "A"),
                workspace_entry(WS_B, Some("ws-b-identity"), "B"),
            ],
            tasks: vec![task_row(WS_B, SESSION_A, "B")],
            ..PeerConfig::default()
        };
        let (manager, _peer) = manager_with(config).await;
        manager
            .bind(&key(SESSION_A))
            .await
            .expect("初始完整索引可绑定");

        // A 桥耗尽，且它的当代残存视图仍列着 WS_A 里同 taskId 的另一行；
        // 同时把历史路径证据收窄到只有 A 自己的路径（等价于「路径不重叠」）。
        {
            let mut inner = lock(&manager.shared.state);
            let cache = inner.workspaces.as_mut().unwrap();
            let a = cache
                .enum_bridges
                .values_mut()
                .find(|bridge| bridge.workspace_path == WS_A)
                .unwrap();
            a.retired_controller_budget = a.retired_controller_bytes;
            a.retire_controller_subscription("exhaust-now");
            assert!(a.retired_controller_exhausted);
            a.seen_workspace_paths.clear();
            a.seen_workspace_paths.insert(WS_A.to_owned());
            a.seen_workspace_paths_overflow = false;
            a.view_rows.clear();
            a.view_rows.insert(TaskRow {
                workspace_path: WS_A.to_owned(),
                task_id: SESSION_A.to_owned(),
                workspace_identity: Some("ws-a-identity".to_owned()),
                source_server_id: None,
                remote_session_id: None,
            });
            // 前置：路径证据确实与目标（WS_B）不相交——旧实现因此会放行。
            assert!(!a.seen_workspace_paths.contains(WS_B));
            assert!(!WorkspaceCache::bridge_confirms(a));
        }
        let error = manager
            .bind(&key(SESSION_A))
            .await
            .expect_err("耗尽 workspace 无法证明不含同 ID 重复时，健康桥目标也不得放行");
        assert!(
            error.is(codes::NOT_READY) || error.is(codes::TARGET_AMBIGUOUS),
            "期望 NOT_READY/TARGET_AMBIGUOUS（冲突范围无当代覆盖），实际 {error:?}"
        );
    }

    /// 正例：健康匹配仍各写一次（索引权威不因新判定退化）。
    #[tokio::test(flavor = "current_thread")]
    async fn c04_healthy_match_still_binds() {
        let (manager, _peer) = manager_with(single_workspace_config()).await;
        let target = manager
            .bind(&key(SESSION_A))
            .await
            .expect("健康匹配必须绑定");
        assert_eq!(target.session_id, SESSION_A);
        assert_eq!(target.workspace_path, WS_A);
        let row = {
            let inner = lock(&manager.shared.state);
            inner
                .workspaces
                .as_ref()
                .unwrap()
                .confirmed_row(SESSION_A)
                .expect("所属桥当代视图授予写权")
        };
        assert_eq!(row.workspace_path, WS_A);
    }

    /// I10 反例：两次加锁之间发生 generation reset（`workspaces` 变 `None`）→
    /// 必须返回可处理失效，不得 panic。
    #[tokio::test(flavor = "current_thread")]
    async fn i10_generation_reset_between_locks_is_handled_without_panic() {
        let (manager, _peer) = manager_with(basic_config()).await;
        manager.shared.load_workspaces(1).await.unwrap();
        // 第一次加锁拿到候选快照。
        let candidates = {
            let inner = lock(&manager.shared.state);
            inner
                .workspaces
                .as_ref()
                .expect("初始 cache")
                .candidate_workspaces()
        };
        assert!(!candidates.is_empty(), "前置：候选非空");
        // 第二次加锁前换代并清空 workspaces（正是 generation reset 的效果）。
        {
            let mut inner = lock(&manager.shared.state);
            inner.generation = inner.generation.wrapping_add(1);
            inner.workspaces = None;
        }
        // 旧实现这里 `expect("cache checked above")` 会 panic；新实现返回 stale。
        let result = manager.shared.fragments_pending_for_generation(1);
        assert!(
            result.as_ref().err().is_some_and(|error| {
                error.is(codes::STALE_GENERATION) || error.is(codes::NOT_READY)
            }),
            "换代后必须可处理失效而非 panic，实际 {result:?}"
        );
    }

    /// **I10 端到端**：真实枚举流程（`Shared::load_tasks`）在**两次取锁之间**
    /// 发生 generation reset（`workspaces` 清成 `None`）→ 可处理失效，不 panic；
    /// 复位后可重新枚举（不是永久损坏）。
    #[tokio::test(flavor = "current_thread")]
    async fn i10_enumeration_generation_reset_between_locks_is_handled() {
        let (manager, _peer) = manager_with(basic_config()).await;
        manager.shared.load_workspaces(1).await.expect("listing");
        manager.shared.load_tasks(1).await.expect("首次完整索引");
        {
            // 让覆盖状态变为「未知」：`load_tasks` 不早退，强制走逐桥枚举分支
            // （两次取锁之间的真实路径）。
            let mut inner = lock(&manager.shared.state);
            let cache = inner.workspaces.as_mut().unwrap();
            for bridge in cache.enum_bridges.values_mut() {
                bridge.snapshot_seen = false;
            }
        }

        // 在真实枚举流程释放第一把锁之后、第二次取锁之前注入 reset。
        manager.set_enum_generation_reset_hook(Some(Arc::new(|shared| {
            let mut inner = lock(&shared.state);
            inner.generation = inner.generation.wrapping_add(1);
            inner.workspaces = None;
        })));
        let result = manager.shared.load_tasks(1).await;
        assert!(
            result.as_ref().err().is_some_and(|error| {
                error.is(codes::STALE_GENERATION) || error.is(codes::NOT_READY)
            }),
            "两次取锁之间换代必须返回可处理失效（不得 panic），实际 {result:?}"
        );

        // 新代际可重新加载并枚举。
        let generation = lock(&manager.shared.state).generation;
        manager
            .shared
            .load_workspaces(generation)
            .await
            .expect("新代际 listing");
        manager
            .shared
            .load_tasks(generation)
            .await
            .expect("新代际重新枚举");
    }

    /// **C-4（Blocker 3）**：耗尽桥残存视图为空、历史路径不相交、无隔离行时，
    /// 只读枚举保留（可绑定），真实写入口必须零帧（无法证明当前覆盖/互斥）。
    #[tokio::test(flavor = "current_thread")]
    async fn c04_empty_exhausted_residual_view_keeps_reads_but_blocks_writes() {
        let config = PeerConfig {
            workspaces: vec![
                workspace_entry(WS_A, Some("ws-a-identity"), "A"),
                workspace_entry(WS_B, Some("ws-b-identity"), "B"),
            ],
            tasks: vec![task_row(WS_B, SESSION_A, "B")],
            ..PeerConfig::default()
        };
        let (manager, peer) = manager_with(config).await;
        let target = manager
            .bind(&key(SESSION_A))
            .await
            .expect("完整索引下先建立绑定");

        {
            let mut inner = lock(&manager.shared.state);
            let cache = inner.workspaces.as_mut().unwrap();
            let a = cache
                .enum_bridges
                .values_mut()
                .find(|bridge| bridge.workspace_path == WS_A)
                .unwrap();
            a.retired_controller_budget = a.retired_controller_bytes;
            a.retire_controller_subscription("exhaust-now");
            assert!(a.retired_controller_exhausted);
            a.seen_workspace_paths.clear();
            a.seen_workspace_paths.insert(WS_A.to_owned());
            a.seen_workspace_paths_overflow = false;
            // 空残存视图：不报告任何行。
            a.view_rows.clear();
            assert!(a.view_rows.is_empty());
            assert!(
                !a.seen_workspace_paths.contains(WS_B),
                "前置：历史路径证据与目标 workspace 不相交"
            );
            assert!(cache.quarantined_rows.is_empty(), "前置：无隔离行");
        }

        // 只读保留：只读枚举本身仍返回目标（与写资格分离）。
        {
            let inner = lock(&manager.shared.state);
            let cache = inner.workspaces.as_ref().unwrap();
            assert!(
                cache.confirmed_row(SESSION_A).is_ok(),
                "只读枚举不得因耗尽桥空视图被拒"
            );
        }
        assert_eq!(
            manager
                .bind(&key(SESSION_A))
                .await
                .expect("只读绑定仍应可用")
                .session_id,
            SESSION_A
        );

        // 写资格拒绝：真实写入口零帧。
        let requests_before = peer.inner.lock().unwrap().requests.len();
        let error = manager
            .call(&target, AGENT_CHANNEL, "c04WriteProbe", vec![])
            .await
            .expect_err("无法证明当前覆盖时写入必须拒绝");
        assert!(
            error.is(codes::NOT_READY),
            "写拒绝以 not_ready 收口，实际 {error:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        let inner = peer.inner.lock().unwrap();
        assert_eq!(
            inner.requests.len(),
            requests_before,
            "被拒写不得产生任何宿主请求"
        );
        assert_eq!(
            inner
                .requests
                .iter()
                .filter(|(_, method, _)| method == "c04WriteProbe")
                .count(),
            0,
            "空残存视图下的写必须零帧"
        );
    }

    /// **C-4 正例**：证据完整（单一健康 workspace）时写入照常一次。
    #[tokio::test(flavor = "current_thread")]
    async fn c04_healthy_match_still_writes_once() {
        let (manager, peer) = manager_with(single_workspace_config()).await;
        let target = manager
            .bind(&key(SESSION_A))
            .await
            .expect("健康匹配必须绑定");
        manager
            .call(&target, AGENT_CHANNEL, "c04HealthyWrite", vec![])
            .await
            .expect("健康证据下必须授予写资格");
        assert_eq!(
            peer.inner
                .lock()
                .unwrap()
                .requests
                .iter()
                .filter(|(_, method, _)| method == "c04HealthyWrite")
                .count(),
            1,
            "健康写必须恰好一帧"
        );
    }

    /// **M1（TTL 生命周期）**：TTL watcher 在 sleep 期间不得持有 manager 强引用；
    /// manager 销毁后 ≤250ms 退出。
    #[tokio::test(flavor = "current_thread")]
    async fn m1_ttl_watcher_holds_no_strong_ref_while_sleeping() {
        let (manager, _peer) = manager_with(basic_config()).await;
        // 先让 watcher 跑到首轮 sleep（旧实现从这里开始持有强引用）。
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        let shared = Arc::downgrade(&manager.shared);
        drop(manager);
        // 首轮 sleep 为 250ms：30ms 后不得再有强引用（旧实现会在 sleep 期间持有）。
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        assert!(
            shared.upgrade().is_none(),
            "TTL watcher 休眠期间不得持有 manager 强引用"
        );
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(
            shared.upgrade().is_none(),
            "manager 销毁后 TTL watcher 必须退出并释放全部引用"
        );
    }

    async fn c01_assert_partial_index_duplicate_session_not_bound(current: bool) {
        let config = PeerConfig {
            workspaces: vec![
                workspace_entry(WS_A, Some("ws-a-identity"), "A"),
                workspace_entry(WS_B, Some("ws-b-identity"), "B"),
            ],
            tasks: if current {
                vec![task_row(WS_B, SESSION_A, "B")]
            } else {
                vec![
                    task_row(WS_A, SESSION_A, "A"),
                    task_row(WS_B, SESSION_A, "B"),
                    task_row(WS_B, SESSION_B, "healthy"),
                ]
            },
            controller_resubscribe_tasks: Some(vec![
                task_row(WS_A, SESSION_A, "A"),
                task_row(WS_B, SESSION_A, "B"),
            ]),
            ..PeerConfig::default()
        };
        let (manager, peer) = manager_with(config).await;
        manager
            .bind(&key(if current { SESSION_A } else { SESSION_B }))
            .await
            .expect("完整索引下建立健康绑定");
        if current {
            assert!(
                manager.cached_target(&key(SESSION_A)).is_ok(),
                "被测会话必须已有缓存绑定"
            );
        }
        let bridge_a = {
            let inner = lock(&manager.shared.state);
            inner
                .workspaces
                .as_ref()
                .unwrap()
                .enum_bridges
                .values()
                .find(|bridge| bridge.workspace_path == WS_A)
                .unwrap()
                .bridge_id
                .clone()
        };
        r13_dump_views(&manager, "before-gap");
        assert!(manager
            .on_data(json!({"zcode_type": "rpc-frame", "bridgeSessionId": bridge_a}))
            .await
            .is_err());
        {
            let mut inner = lock(&manager.shared.state);
            let a = inner
                .workspaces
                .as_mut()
                .unwrap()
                .enum_bridges
                .values_mut()
                .find(|bridge| bridge.bridge_id == bridge_a)
                .unwrap();
            a.retired_controller_budget = a.retired_controller_bytes;
            a.retire_controller_subscription("capacity-overflow-id");
            assert!(a.retired_controller_exhausted);
        }
        let opens_before = app_payloads(&peer, WORKSPACE_BRIDGE_OPEN).len();
        let subscriptions_before = peer.request_ids(AGENT_SUBSCRIBE_CONVERSATION_METHOD).len();
        let listings_before = app_payloads(&peer, WORKSPACE_LIST_REQUEST).len();
        let result = if current {
            manager.bind_current(&key(SESSION_A)).await
        } else {
            manager.bind(&key(SESSION_A)).await
        };
        if current {
            assert!(
                app_payloads(&peer, WORKSPACE_LIST_REQUEST).len() > listings_before,
                "缓存命中后必须进入刷新路径"
            );
        }
        assert_eq!(
            app_payloads(&peer, WORKSPACE_BRIDGE_OPEN).len(),
            opens_before,
            "不得向错误 workspace 打开会话桥"
        );
        assert_eq!(
            peer.request_ids(AGENT_SUBSCRIBE_CONVERSATION_METHOD).len(),
            subscriptions_before,
            "不得订阅错误会话"
        );
        let error = result.expect_err("未知 workspace 可能含同 ID，不能绑定");
        assert!(
            error.is(codes::NOT_READY) || error.is(codes::TARGET_AMBIGUOUS),
            "同 ID 跨 workspace 必须保守拒绝: {error:?}"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn c01_bind_duplicate_session_with_exhausted_workspace_is_not_ready() {
        c01_assert_partial_index_duplicate_session_not_bound(false).await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn c01_bind_current_duplicate_session_with_exhausted_workspace_is_not_ready() {
        c01_assert_partial_index_duplicate_session_not_bound(true).await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn c01_bind_cached_session_with_exhausted_other_workspace_is_not_ready() {
        let config = PeerConfig {
            workspaces: vec![
                workspace_entry(WS_A, Some("ws-a-identity"), "A"),
                workspace_entry(WS_B, Some("ws-b-identity"), "B"),
            ],
            tasks: vec![task_row(WS_B, SESSION_A, "B")],
            controller_resubscribe_tasks: Some(vec![
                task_row(WS_A, SESSION_A, "A"),
                task_row(WS_B, SESSION_A, "B"),
            ]),
            ..PeerConfig::default()
        };
        let (manager, peer) = manager_with(config).await;
        manager
            .bind(&key(SESSION_A))
            .await
            .expect("完整索引下建立被测会话绑定");
        assert!(
            manager.cached_target(&key(SESSION_A)).is_ok(),
            "被测会话必须已有缓存绑定"
        );
        let bridge_a = {
            let inner = lock(&manager.shared.state);
            inner
                .workspaces
                .as_ref()
                .unwrap()
                .enum_bridges
                .values()
                .find(|bridge| bridge.workspace_path == WS_A)
                .unwrap()
                .bridge_id
                .clone()
        };
        r13_dump_views(&manager, "before-gap");
        assert!(manager
            .on_data(json!({"zcode_type": "rpc-frame", "bridgeSessionId": bridge_a}))
            .await
            .is_err());
        {
            let mut inner = lock(&manager.shared.state);
            let a = inner
                .workspaces
                .as_mut()
                .unwrap()
                .enum_bridges
                .values_mut()
                .find(|bridge| bridge.bridge_id == bridge_a)
                .unwrap();
            a.retired_controller_budget = a.retired_controller_bytes;
            a.retire_controller_subscription("capacity-overflow-id");
            assert!(a.retired_controller_exhausted);
        }
        assert!(
            manager.cached_target(&key(SESSION_A)).is_ok(),
            "耗尽另一 workspace 后缓存仍存在"
        );
        let opens_before = app_payloads(&peer, WORKSPACE_BRIDGE_OPEN).len();
        let subscriptions_before = peer.request_ids(AGENT_SUBSCRIBE_CONVERSATION_METHOD).len();
        let result = manager.bind(&key(SESSION_A)).await;
        assert_eq!(
            app_payloads(&peer, WORKSPACE_BRIDGE_OPEN).len(),
            opens_before,
            "不得向错误 workspace 打开会话桥"
        );
        assert_eq!(
            peer.request_ids(AGENT_SUBSCRIBE_CONVERSATION_METHOD).len(),
            subscriptions_before,
            "不得订阅错误会话"
        );
        assert!(result
            .expect_err("另一 workspace 索引未知时不得返回缓存绑定")
            .is(codes::NOT_READY));
    }

    async fn c01_partial_index_after_open_failure() -> (Arc<BridgeManager>, Arc<Peer>) {
        let config = PeerConfig {
            workspaces: vec![
                workspace_entry(WS_A, Some("ws-a-identity"), "A"),
                workspace_entry(WS_B, Some("ws-b-identity"), "B"),
            ],
            tasks: vec![
                task_row(WS_A, SESSION_A, "A"),
                task_row(WS_B, SESSION_A, "B"),
            ],
            refuse_workspace_key: Some("ws-b-identity".to_owned()),
            ..PeerConfig::default()
        };
        let (manager, peer) = manager_with(config).await;
        manager
            .shared
            .load_workspaces(1)
            .await
            .expect("workspace listing");
        assert!(
            manager.shared.load_tasks(1).await.is_err(),
            "B 开桥必须失败"
        );
        {
            let inner = lock(&manager.shared.state);
            let cache = inner.workspaces.as_ref().unwrap();
            assert_eq!(cache.candidate_workspaces().len(), 2);
            let a = cache
                .enum_bridges
                .values()
                .find(|bridge| bridge.workspace_path == WS_A)
                .expect("A 枚举桥");
            assert!(a.snapshot_seen, "A 的索引快照必须已经成功");
            assert!(
                cache.rows.values().any(|row| row.task_id == SESSION_A),
                "A 必须包含目标行"
            );
            assert!(
                !cache
                    .enum_bridges
                    .values()
                    .any(|bridge| bridge.workspace_path == WS_B),
                "B 不得有枚举桥"
            );
        }
        (manager, peer)
    }

    #[tokio::test(flavor = "current_thread")]
    async fn c01_load_tasks_does_not_accept_index_after_workspace_open_failure() {
        let (manager, _) = c01_partial_index_after_open_failure().await;
        let result = manager.shared.load_tasks(1).await;
        assert!(result.is_err(), "B 缺桥时后续加载不得把 A 的索引视为完整");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn c01_bind_does_not_use_index_after_workspace_open_failure() {
        let (manager, peer) = c01_partial_index_after_open_failure().await;
        let result = manager.bind(&key(SESSION_A)).await;
        let session_opens = app_payloads(&peer, WORKSPACE_BRIDGE_OPEN)
            .into_iter()
            .filter(|payload| payload.get("taskId").is_some())
            .count();
        let subscriptions = peer.request_ids(AGENT_SUBSCRIBE_CONVERSATION_METHOD).len();
        let sessions = lock(&manager.shared.state).sessions.len();
        assert_eq!(
            (result.is_err(), session_opens, subscriptions, sessions),
            (true, 0, 0, 0),
            "B 缺桥时不得绑定 A 或创建会话桥和订阅"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn c01_bind_does_not_treat_missing_workspace_snapshot_as_unique() {
        let config = PeerConfig {
            workspaces: vec![
                workspace_entry(WS_A, Some("ws-a-identity"), "A"),
                workspace_entry(WS_B, Some("ws-b-identity"), "B"),
            ],
            tasks: vec![task_row(WS_B, SESSION_A, "B")],
            controller_snapshot: false,
            ..PeerConfig::default()
        };
        let (manager, peer) = manager_with(config).await;
        let task_manager = manager.clone();
        let task = tokio::spawn(async move { task_manager.bind(&key(SESSION_A)).await });
        wait_until(
            || {
                let inner = lock(&manager.shared.state);
                inner.workspaces.as_ref().is_some_and(|cache| {
                    cache.enum_bridges.len() == 2
                        && cache
                            .enum_bridges
                            .values()
                            .all(|bridge| bridge.controller_subscription.is_some())
                })
            },
            "两工作区订阅 ACK",
        )
        .await;
        let (bridge_b, subscription_b) = {
            let inner = lock(&manager.shared.state);
            let cache = inner.workspaces.as_ref().unwrap();
            let a = cache
                .enum_bridges
                .values()
                .find(|bridge| bridge.workspace_path == WS_A)
                .unwrap();
            assert!(!a.snapshot_seen, "A 尚未收到快照");
            let b = cache
                .enum_bridges
                .values()
                .find(|bridge| bridge.workspace_path == WS_B)
                .unwrap();
            (
                b.bridge_id.clone(),
                b.controller_subscription.clone().unwrap(),
            )
        };
        let listen = peer.inner.lock().unwrap().listen[&bridge_b];
        let event = json!({"topic": CONTROLLER_TASKS_INDEX_TOPIC, "subscriptionId": subscription_b,
            "logEpoch": "synthetic-epoch", "fromSeq": 0, "toSeq": 1, "sentAt": 0,
            "payload": {"kind": "snapshot", "snapshot": {"protocolVersion": 1,
                "logEpoch": "synthetic-epoch", "tasks": [task_row(WS_B, SESSION_A, "B")]}}});
        peer.inject_frame(
            &bridge_b,
            channel_message(json!([RESPONSE_TYPE_EVENT_FIRE, listen]), &event),
        )
        .await;
        let result = tokio::time::timeout(Duration::from_secs(3), task)
            .await
            .expect("bind 必须有界")
            .unwrap();
        assert!(result.is_err(), "A 未收到快照时 B 的目标行不能证明唯一");
        assert!(
            !lock(&manager.shared.state).sessions.contains_key(SESSION_A),
            "不得提交会话"
        );
        assert!(
            peer.request_ids(AGENT_SUBSCRIBE_CONVERSATION_METHOD)
                .is_empty(),
            "不得订阅会话"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn cached_target_is_not_visible_before_conversation_ack() {
        let config = PeerConfig {
            silent_methods: vec![AGENT_SUBSCRIBE_CONVERSATION_METHOD.to_owned()],
            ..single_workspace_config()
        };
        let (manager, peer) = manager_with(config).await;
        let bind_manager = manager.clone();
        let binding = tokio::spawn(async move { bind_manager.bind(&key(SESSION_A)).await });
        wait_until(
            || {
                !peer
                    .request_ids(AGENT_SUBSCRIBE_CONVERSATION_METHOD)
                    .is_empty()
            },
            "会话订阅 ACK 前",
        )
        .await;
        let bridge = peer.session_bridge_id(SESSION_A);
        let request = peer
            .last_request_id(AGENT_SUBSCRIBE_CONVERSATION_METHOD)
            .unwrap();
        let read_manager = manager.clone();
        let reading = tokio::spawn(async move { read_manager.cached_target(&key(SESSION_A)) });
        let before_ack = tokio::time::timeout(Duration::from_secs(3), reading)
            .await
            .expect("并发读取必须有界")
            .unwrap();
        peer.inject_response(
            &bridge,
            request,
            &json!({"ack": {"subscriptionId": "visibility-test-sub", "mode": "snapshot", "logEpoch": "synthetic-epoch"}}),
        )
        .await;
        let bound = tokio::time::timeout(Duration::from_secs(3), binding)
            .await
            .expect("绑定必须有界")
            .unwrap();
        assert!(bound.is_ok(), "有效 ACK 后绑定应成功");
        assert!(before_ack.is_err(), "订阅 ACK 前不得暴露未提交目标");
    }

    async fn provisional_read_setup() -> (
        Arc<BridgeManager>,
        Arc<Peer>,
        BoundTarget,
        String,
        u32,
        tokio::task::JoinHandle<ZResult<BoundTarget>>,
    ) {
        let config = PeerConfig {
            silent_methods: vec![AGENT_SUBSCRIBE_CONVERSATION_METHOD.to_owned()],
            ..single_workspace_config()
        };
        let (manager, peer) = manager_with(config).await;
        let worker = manager.clone();
        let binding = tokio::spawn(async move { worker.bind(&key(SESSION_A)).await });
        wait_until(
            || {
                !peer
                    .request_ids(AGENT_SUBSCRIBE_CONVERSATION_METHOD)
                    .is_empty()
            },
            "等待会话订阅",
        )
        .await;
        let bridge = peer.session_bridge_id(SESSION_A);
        let request = peer
            .last_request_id(AGENT_SUBSCRIBE_CONVERSATION_METHOD)
            .unwrap();
        let target = lock(&manager.shared.state)
            .sessions
            .get(SESSION_A)
            .expect("在途会话")
            .target
            .clone();
        (manager, peer, target, bridge, request, binding)
    }

    macro_rules! provisional_sync_read_test {
        ($name:ident, $read:expr) => {
            #[tokio::test(flavor = "current_thread")]
            async fn $name() {
                let (manager, peer, _, bridge, request, binding) = provisional_read_setup().await;
                let read = $read;
                let before = read(&manager);
                peer.inject_response(&bridge, request, &json!({"ack": {"subscriptionId": "visibility-read-sub", "mode": "snapshot", "logEpoch": "synthetic-epoch"}})).await;
                tokio::time::timeout(Duration::from_secs(3), binding).await.expect("绑定超时").unwrap().expect("绑定成功");
                let after = read(&manager);
                assert!(before.is_none(), "ACK 前不得暴露在途会话");
                assert!(after.is_some(), "合法绑定后应可读取");
            }
        };
    }

    provisional_sync_read_test!(
        provisional_bound_workspace_path_is_hidden,
        |m: &BridgeManager| m.bound_workspace_path(SESSION_A)
    );
    provisional_sync_read_test!(provisional_session_view_is_hidden, |m: &BridgeManager| m
        .session_view(SESSION_A));
    provisional_sync_read_test!(
        provisional_host_pending_ids_are_hidden,
        |m: &BridgeManager| m.host_pending_ids(SESSION_A)
    );

    macro_rules! provisional_observation_test {
        ($name:ident, $observe:expr) => {
            #[tokio::test(flavor = "current_thread")]
            async fn $name() {
                let (manager, peer, target, bridge, request, binding) = provisional_read_setup().await;
                // 构造投影已就绪但尚未提交的边界态，确保 stop 观察不是因缺少 control 而返回 None。
                {
                    let mut inner = lock(&manager.shared.state);
                    let entry = inner.sessions.get_mut(SESSION_A).unwrap();
                    entry.projection.activate("observation-sub");
                    let mut snapshot = conversation_snapshot(SESSION_A, 2, vec![permission_card("observation-pending")]);
                    snapshot["control"] = json!({"activeWorks": [{"kind": "primaryTurn", "foregroundExecutionId": "observation-execution"}]});
                    entry.projection.apply(target.bridge_generation(), json!({
                        "topic": format!("{CONVERSATION_TOPIC_PREFIX}{SESSION_A}"),
                        "subscriptionId": "observation-sub", "toSeq": 1,
                        "payload": {"kind": "snapshot", "snapshot": snapshot}
                    })).expect("投影快照");
                    assert!(entry.projection.view().ready, "观察前投影必须就绪");
                }
                let observe = $observe;
                let before = observe(&manager, &target);
                peer.inject_response(&bridge, request, &json!({"ack": {"subscriptionId": "observation-sub", "mode": "snapshot", "logEpoch": "synthetic-epoch"}})).await;
                let bound = tokio::time::timeout(Duration::from_secs(3), binding).await.expect("绑定超时").unwrap().expect("绑定成功");
                let after = observe(&manager, &bound);
                assert!(!before, "ACK 前不得暴露在途观察");
                assert!(after, "提交后应可观察");
            }
        };
    }

    provisional_observation_test!(
        provisional_observation_host_pending_is_hidden,
        |m: &BridgeManager, t: &BoundTarget| m
            .host_pending_observation(t, "observation-pending")
            .is_some_and(|(_, present)| present)
    );
    provisional_observation_test!(
        provisional_observation_confirmation_is_hidden,
        |m: &BridgeManager, _: &BoundTarget| m.confirmation_observation(SESSION_A).is_some()
    );
    provisional_observation_test!(
        provisional_observation_exact_binding_is_hidden,
        |m: &BridgeManager, t: &BoundTarget| m.exact_session_bound(t)
    );
    provisional_observation_test!(
        provisional_observation_stop_is_hidden,
        |m: &BridgeManager, t: &BoundTarget| m
            .stop_observation(t, "observation-execution")
            .is_some_and(|(_, present)| present)
    );

    #[tokio::test(flavor = "current_thread")]
    async fn provisional_session_target_is_hidden() {
        let (manager, peer, target, bridge, request, binding) = provisional_read_setup().await;
        let before = manager.session(&target).await;
        peer.inject_response(
            &bridge,
            request,
            &json!({"ack": {"subscriptionId": "visibility-session-sub", "mode": "snapshot", "logEpoch": "synthetic-epoch"}}),
        )
        .await;
        let bound = tokio::time::timeout(Duration::from_secs(3), binding)
            .await
            .expect("绑定超时")
            .unwrap()
            .expect("绑定成功");
        let after = manager.session(&bound).await;
        assert!(before
            .expect_err("ACK 前不得读取在途投影")
            .is(codes::NOT_READY));
        assert!(after.is_ok(), "合法绑定后应可读取投影");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn provisional_new_generation_is_hidden_from_inflight_old_session_read() {
        let config = PeerConfig {
            silent_methods_from_call: vec![(AGENT_SUBSCRIBE_CONVERSATION_METHOD.to_owned(), 2)],
            ..single_workspace_config()
        };
        let (manager, peer) = manager_with(config).await;
        let old_target = manager.bind(&key(SESSION_A)).await.expect("旧代绑定");
        lock(&manager.shared.state)
            .sessions
            .get_mut(SESSION_A)
            .unwrap()
            .needs_resync = true;
        let gate = manager.resync.lock().await;
        let worker = manager.clone();
        let reading = tokio::spawn(async move { worker.session(&old_target).await });
        tokio::task::yield_now().await;
        assert!(!reading.is_finished(), "旧读取应等待重同步锁");
        manager.invalidate(2).await;
        let worker = manager.clone();
        let binding = tokio::spawn(async move { worker.bind(&key(SESSION_A)).await });
        wait_until(
            || peer.request_ids(AGENT_SUBSCRIBE_CONVERSATION_METHOD).len() == 2,
            "等待新代订阅",
        )
        .await;
        let bridge = peer.session_bridge_id(SESSION_A);
        let request = peer
            .last_request_id(AGENT_SUBSCRIBE_CONVERSATION_METHOD)
            .unwrap();
        drop(gate);
        let old_read = tokio::time::timeout(Duration::from_secs(3), reading)
            .await
            .expect("旧读取超时")
            .unwrap();
        peer.inject_response(
            &bridge,
            request,
            &json!({"ack": {"subscriptionId": "new-generation-sub", "mode": "snapshot", "logEpoch": "synthetic-epoch"}}),
        )
        .await;
        let new_target = tokio::time::timeout(Duration::from_secs(3), binding)
            .await
            .expect("新绑定超时")
            .unwrap()
            .expect("新绑定成功");
        assert!(old_read
            .expect_err("旧读取不得返回新代在途投影")
            .is(codes::STALE_GENERATION));
        assert!(
            manager.session(&new_target).await.is_ok(),
            "新代合法绑定后应可读取"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn c01_bind_rechecks_index_exhaustion_before_conversation_ack_commit() {
        let config = PeerConfig {
            workspaces: vec![
                workspace_entry(WS_A, Some("ws-a-identity"), "A"),
                workspace_entry(WS_B, Some("ws-b-identity"), "B"),
            ],
            tasks: vec![task_row(WS_B, SESSION_A, "B")],
            silent_methods: vec![AGENT_SUBSCRIBE_CONVERSATION_METHOD.to_owned()],
            ..PeerConfig::default()
        };
        let (manager, peer) = manager_with(config).await;
        manager.shared.load_workspaces(1).await.unwrap();
        let rows = manager.shared.load_tasks(1).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert!(
            lock(&manager.shared.state)
                .workspaces
                .as_ref()
                .unwrap()
                .rows_ready(),
            "绑定前索引完整"
        );
        let task_manager = manager.clone();
        let task = tokio::spawn(async move { task_manager.bind(&key(SESSION_A)).await });
        wait_until(
            || {
                !peer
                    .request_ids(AGENT_SUBSCRIBE_CONVERSATION_METHOD)
                    .is_empty()
            },
            "会话订阅 ACK 前",
        )
        .await;
        let bridge = peer.session_bridge_id(SESSION_A);
        let request = peer
            .last_request_id(AGENT_SUBSCRIBE_CONVERSATION_METHOD)
            .unwrap();
        r13_dump_views(&manager, "before-ack-exhaustion");
        {
            let mut inner = lock(&manager.shared.state);
            let a = inner
                .workspaces
                .as_mut()
                .unwrap()
                .enum_bridges
                .values_mut()
                .find(|item| item.workspace_path == WS_A)
                .unwrap();
            a.retired_controller_budget = a.retired_controller_bytes;
            a.retire_controller_subscription("capacity-overflow-id");
            assert!(a.retired_controller_exhausted, "ACK 前 A 已耗尽");
        }
        peer.inject_response(
            &bridge,
            request,
            &json!({"ack": {"subscriptionId": "c01-exhaustion-sub", "mode": "snapshot", "logEpoch": "synthetic-epoch"}}),
        )
        .await;
        let result = tokio::time::timeout(Duration::from_secs(3), task)
            .await
            .expect("bind 必须有界")
            .unwrap();
        assert!(result.is_err(), "索引在 ACK 前失效时不得提交旧目标");
        let evidence = manager.host_evidence();
        assert!(!evidence.hello_known, "索引失效的会话不得发布 hello");
        assert_eq!(evidence.protocol_version, None);
        assert_eq!(evidence.interface, ZcodeInterfaceEvidence::default());
        assert!(evidence.schema_fingerprint.is_none());
        {
            let inner = lock(&manager.shared.state);
            assert!(
                inner.schema_shape.hello_keys.is_none(),
                "索引失效的会话不得占据 hello 键集"
            );
            assert!(!inner.sessions.contains_key(SESSION_A), "失败须清理会话");
            assert!(!inner.bridges.contains_key(&bridge), "失败须清理已建桥");
        }
        wait_until(
            || {
                channel_frames(&peer).iter().any(|frame| {
                    frame.method.as_deref() == Some(AGENT_UNSUBSCRIBE_CONVERSATION_METHOD)
                        && frame.body == json!([{"subscriptionId": "c01-exhaustion-sub"}])
                })
            },
            "清理会话订阅",
        )
        .await;
    }

    async fn c01_manager_resubscribe_setup() -> (Arc<BridgeManager>, Arc<Peer>, String) {
        let mut config = single_workspace_config();
        config.tasks.push(task_row(WS_A, SESSION_B, "second"));
        config.silent_methods_from_call = vec![(CONTROLLER_SUBSCRIBE_METHOD.to_owned(), 2)];
        let (manager, peer) = manager_with(config).await;
        manager.bind(&key(SESSION_A)).await.expect("初始绑定");
        let bridge_id = peer.enum_bridge_ids()[0].clone();
        {
            let mut inner = lock(&manager.shared.state);
            let bridge = inner
                .workspaces
                .as_mut()
                .unwrap()
                .enum_bridges
                .values_mut()
                .next()
                .unwrap();
            // 与生产重订阅窗口同形：清订阅面，但不改动 attempt/subscribing 以外的
            // 协议身份；下一次 load_tasks 会分配新 attempt 并在 ACK 时校验它。
            bridge.subscribed = false;
            bridge.snapshot_seen = false;
            bridge.next_subscribe_at = None;
            bridge.controller_invalid = false;
            bridge.staged_controller.clear();
            bridge.staged_controller_bytes = 0;
            bridge.controller_staging_overflow = false;
            bridge.controller_subscribing = false;
            // 测试注入的 ACK 是新订阅，不得命中上一轮留下的退役集。
            bridge.retired_controller_subscriptions.clear();
            bridge.retired_controller_bytes = 0;
        }
        (manager, peer, bridge_id)
    }

    async fn c01_assert_manager_subscribe_serialized(mixed: bool) {
        let (manager, peer, bridge_id) = c01_manager_resubscribe_setup().await;
        let subscribes_before = peer.request_ids(CONTROLLER_SUBSCRIBE_METHOD).len();
        let first_manager = manager.clone();
        let first = tokio::spawn(async move {
            if mixed {
                first_manager.bind(&key(SESSION_B)).await
            } else {
                first_manager.bind_current(&key(SESSION_A)).await
            }
        });
        wait_until(
            || peer.request_ids(CONTROLLER_SUBSCRIBE_METHOD).len() == subscribes_before + 1,
            "首个重订阅在途",
        )
        .await;
        // 在途期间不得有第二个同桥 attempt 发出（manager 串行化 + 在途位）。
        let second_manager = manager.clone();
        let second =
            tokio::spawn(async move { second_manager.bind_current(&key(SESSION_A)).await });
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(
            peer.request_ids(CONTROLLER_SUBSCRIBE_METHOD).len(),
            subscribes_before + 1,
            "同桥不得同时发出多个 controller 订阅"
        );
        // 先给在途的第一请求 ACK：它必须被安装为当前订阅。
        let request = peer
            .last_request_id(CONTROLLER_SUBSCRIBE_METHOD)
            .expect("在途请求");
        peer.inject_response(
            &bridge_id,
            request,
            &json!({"ack": {"subscriptionId": "c01-manager-new", "mode": "snapshot", "logEpoch": "synthetic-epoch"}}),
        )
        .await;
        inject_controller_snapshot(&peer, &bridge_id, "c01-manager-new", SESSION_A).await;
        let _ = first.await.expect("首个入口结束");
        let _ = second.await.expect("第二个入口结束");
        // 下一入口必须复用已安装的订阅，不新增 attempt、不覆盖。
        assert_eq!(
            peer.request_ids(CONTROLLER_SUBSCRIBE_METHOD).len(),
            subscribes_before + 1,
            "ACK 后的下一入口必须复用现有订阅"
        );
        let inner = lock(&manager.shared.state);
        let bridge = inner
            .workspaces
            .as_ref()
            .unwrap()
            .enum_bridges
            .values()
            .next()
            .unwrap();
        assert_eq!(
            bridge.controller_subscription.as_deref(),
            Some("c01-manager-new"),
            "订阅不得被并发入口覆盖"
        );
        assert!(bridge.snapshot_seen, "ACK 后的完整快照必须使视图就绪");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn c01_bind_current_concurrent_controller_subscribe_is_serialized() {
        c01_assert_manager_subscribe_serialized(false).await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn c01_bind_and_bind_current_controller_subscribe_is_serialized() {
        c01_assert_manager_subscribe_serialized(true).await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn c01_failed_bind_current_can_retry_controller_subscription() {
        let (manager, peer, bridge_id) = c01_manager_resubscribe_setup().await;
        let worker = manager.clone();
        let first = tokio::spawn(async move { worker.bind_current(&key(SESSION_A)).await });
        wait_until(
            || peer.request_ids(CONTROLLER_SUBSCRIBE_METHOD).len() == 2,
            "待失败的订阅",
        )
        .await;
        let request = peer.last_request_id(CONTROLLER_SUBSCRIBE_METHOD).unwrap();
        peer.inject_response(&bridge_id, request, &json!({"ack": {}}))
            .await;
        assert!(first.await.expect("首次任务").is_err());
        tokio::time::sleep(BridgeTiming::test().controller_backoff + Duration::from_millis(30))
            .await;
        let worker = manager.clone();
        let retry = tokio::spawn(async move { worker.bind_current(&key(SESSION_A)).await });
        wait_until(
            || peer.request_ids(CONTROLLER_SUBSCRIBE_METHOD).len() == 3,
            "失败后重新订阅",
        )
        .await;
        let request = peer.last_request_id(CONTROLLER_SUBSCRIBE_METHOD).unwrap();
        peer.inject_response(
            &bridge_id,
            request,
            &json!({"ack": {"subscriptionId": "c01-failure-retry", "mode": "snapshot", "logEpoch": "synthetic-epoch"}}),
        )
        .await;
        inject_controller_snapshot(&peer, &bridge_id, "c01-failure-retry", SESSION_A).await;
        retry.await.expect("重试任务").expect("失败后可恢复绑定");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn c01_cancelled_bind_current_can_retry_controller_subscription() {
        let (manager, peer, bridge_id) = c01_manager_resubscribe_setup().await;
        let worker = manager.clone();
        let first = tokio::spawn(async move { worker.bind_current(&key(SESSION_A)).await });
        wait_until(
            || peer.request_ids(CONTROLLER_SUBSCRIBE_METHOD).len() == 2,
            "待取消的订阅",
        )
        .await;
        first.abort();
        assert!(first.await.unwrap_err().is_cancelled());
        let worker = manager.clone();
        let retry = tokio::spawn(async move { worker.bind_current(&key(SESSION_A)).await });
        wait_until(
            || peer.request_ids(CONTROLLER_SUBSCRIBE_METHOD).len() == 3,
            "取消后重新订阅",
        )
        .await;
        let request = peer.last_request_id(CONTROLLER_SUBSCRIBE_METHOD).unwrap();
        peer.inject_response(
            &bridge_id,
            request,
            &json!({"ack": {"subscriptionId": "c01-retry", "mode": "snapshot", "logEpoch": "synthetic-epoch"}}),
        )
        .await;
        inject_controller_snapshot(&peer, &bridge_id, "c01-retry", SESSION_A).await;
        retry.await.expect("重试任务").expect("取消后可恢复绑定");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn concurrent_controller_subscriptions_on_same_bridge_do_not_leak() {
        let config = PeerConfig {
            silent_methods: vec![CONTROLLER_SUBSCRIBE_METHOD.to_owned()],
            ..single_workspace_config()
        };
        let (manager, peer) = manager_with(config).await;
        let entries = manager
            .shared
            .load_workspaces(1)
            .await
            .expect("workspace listing");
        let workspace_key = entries[0].workspace_key.clone();
        let first_manager = manager.clone();
        let first = tokio::spawn(async move { first_manager.shared.load_tasks(1).await });
        wait_until(
            || peer.request_ids(CONTROLLER_SUBSCRIBE_METHOD).len() == 1,
            "第一个 controller 订阅",
        )
        .await;
        let bridge_id = peer.enum_bridge_ids()[0].clone();
        // 第一请求在途时，第二个入口必须等待/复用，不得再发一个 attempt。
        let second_manager = manager.clone();
        let second = tokio::spawn(async move { second_manager.shared.load_tasks(1).await });
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(
            peer.request_ids(CONTROLLER_SUBSCRIBE_METHOD).len(),
            1,
            "在途 attempt 期间不得并发订阅同一物理桥"
        );
        assert_eq!(peer.enum_bridge_ids(), vec![bridge_id.clone()]);
        let requests = peer.request_ids(CONTROLLER_SUBSCRIBE_METHOD);
        peer.inject_response(
            &bridge_id,
            requests[0],
            &json!({"ack": {"subscriptionId": "concurrent-first", "mode": "snapshot", "logEpoch": "synthetic-epoch"}}),
        )
        .await;
        inject_controller_snapshot(&peer, &bridge_id, "concurrent-first", SESSION_A).await;
        let _ = first.await.expect("第一个任务结束");
        let _ = second.await.expect("第二个任务结束");
        assert_eq!(
            peer.request_ids(CONTROLLER_SUBSCRIBE_METHOD).len(),
            1,
            "ACK 之后不得再发替代 attempt"
        );
        let retained = lock(&manager.shared.state)
            .workspaces
            .as_ref()
            .unwrap()
            .enum_bridges[&workspace_key]
            .controller_subscription
            .clone();
        assert_eq!(
            retained.as_deref(),
            Some("concurrent-first"),
            "唯一安装的订阅必须被保留"
        );
        // 唯一安装的订阅不得被自己退订（无泄漏路径）。
        assert!(
            !channel_frames(&peer).iter().any(|frame| {
                frame.method.as_deref() == Some(CONTROLLER_UNSUBSCRIBE_METHOD)
                    && frame.body == json!([{"subscriptionId": "concurrent-first"}])
            }),
            "保留的 controller 订阅不得被退订"
        );
    }

    #[tokio::test]
    async fn resync_unsubscribes_old_subscription_first() {
        let config = PeerConfig {
            gap_after_frames: Some(4),
            resync_snapshot: Some(conversation_snapshot(SESSION_A, 11, Vec::new())),
            ..single_workspace_config()
        };
        let (manager, peer) = manager_with(config).await;
        let target = manager.bind(&key(SESSION_A)).await.expect("bind");
        assert!(!manager.peek_view(SESSION_A).expect("bound").ready);
        assert!(manager.session(&target).await.expect("session").ready);

        let methods: Vec<String> = channel_frames(&peer)
            .into_iter()
            .filter(|frame| frame.channel.as_deref() == Some(AGENT_CHANNEL))
            .filter_map(|frame| frame.method)
            .collect();
        let unsubscribe = methods
            .iter()
            .position(|method| method == AGENT_UNSUBSCRIBE_CONVERSATION_METHOD)
            .expect("unsubscribe emitted");
        let resubscribe = methods
            .iter()
            .enumerate()
            .filter(|(index, method)| {
                *index > unsubscribe && *method == AGENT_SUBSCRIBE_CONVERSATION_METHOD
            })
            .map(|(index, _)| index)
            .next()
            .expect("resubscribe");
        assert!(unsubscribe < resubscribe, "退订必须先于重订阅");
    }

    // -----------------------------------------------------------------------
    // 测试缺口（quality I-7）
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn rpc_timeout_clears_pending_and_late_reply_is_ignored() {
        let config = PeerConfig {
            silent_methods: vec!["silentRead".to_owned()],
            ..single_workspace_config()
        };
        let (manager, peer) = manager_with(config).await;
        let target = manager.bind(&key(SESSION_A)).await.expect("bind");
        let session_bridge = peer.session_bridge_id(SESSION_A);

        assert!(manager
            .call(&target, AGENT_CHANNEL, "silentRead", vec![json!({})])
            .await
            .expect_err("timeout")
            .is(codes::NOT_READY));
        assert_eq!(manager.pending_count(), 0, "超时必须清账");

        let late_id = peer.last_request_id("silentRead").expect("request id");
        peer.inject_response(&session_bridge, late_id, &json!({"late": true}))
            .await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(manager.pending_count(), 0, "迟到应答不得复活 waiter");

        // 后续调用不受迟到 id 影响。
        let body = manager
            .call(&target, AGENT_CHANNEL, "syntheticRead", vec![json!({})])
            .await
            .expect("read");
        assert_eq!(body, json!({"method": "syntheticRead"}));
    }

    #[tokio::test]
    async fn duplicate_response_after_success_is_ignored() {
        let (manager, peer) = manager_with(single_workspace_config()).await;
        let target = manager.bind(&key(SESSION_A)).await.expect("bind");
        let session_bridge = peer.session_bridge_id(SESSION_A);
        let id = {
            let body = manager
                .call(&target, AGENT_CHANNEL, "syntheticRead", vec![json!({})])
                .await
                .expect("read");
            assert_eq!(body, json!({"method": "syntheticRead"}));
            peer.last_request_id("syntheticRead").expect("id")
        };
        // 重复应答（同一 requestId，新物理 seq）：静默丢弃。
        peer.inject_response(&session_bridge, id, &json!({"duplicate": true}))
            .await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(manager.pending_count(), 0);
        assert!(manager
            .call(&target, AGENT_CHANNEL, "syntheticRead2", vec![])
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn request_ids_are_unique_under_concurrency() {
        let (manager, peer) = manager_with(single_workspace_config()).await;
        let target = manager.bind(&key(SESSION_A)).await.expect("bind");
        let calls = ["readA", "readB", "readC", "readD"].map(|method| {
            let manager = manager.clone();
            let target = target.clone();
            tokio::spawn(async move {
                manager
                    .call(&target, AGENT_CHANNEL, method, vec![json!({})])
                    .await
                    .map(|body| (method.to_owned(), body))
            })
        });
        let mut ids = Vec::new();
        for call in calls {
            let (method, body) = call.await.expect("task").expect("call");
            assert_eq!(body, json!({"method": method}));
            ids.extend(peer.request_ids(&method));
        }
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 4, "并发 requestId 必须唯一");
        assert_eq!(peer.order_faults(), 0, "seq/messageSeq 必须严格递增");
    }

    // =======================================================================
    // T4.1 Slice B1：pending 授权与 snooze 端口（合成夹具，不读真实账号/DB）
    // =======================================================================

    /// 问答卡（AskUserQuestion；题干/选项全为合成值）。
    fn ask_user_question_card(interaction_id: &str) -> Value {
        json!({
            "interactionId": interaction_id,
            "kind": "userInput",
            "anchorRowId": 31,
            "createdAt": 1_700_000_000_500u64,
            "autoResolution": {"state": "visibleCountdown"},
            "payload": {
                "kind": "userInput",
                "prompt": "synthetic: pick one",
                "freeText": false,
                "toolCallId": "call_synthetic_b1",
                "toolName": "AskUserQuestion",
                "schema": {"interaction": "AskUserQuestion"},
                "questions": [{
                    "question": "Which color?",
                    "header": "Color",
                    "options": [
                        {"value": "Red", "label": "Red"},
                        {"value": "Blue", "label": "Blue"}
                    ]
                }]
            }
        })
    }

    fn pending_config(cards: Vec<Value>) -> PeerConfig {
        PeerConfig {
            workspaces: vec![workspace_entry(WS_A, Some("ws-a-identity"), "A")],
            tasks: vec![task_row(WS_A, SESSION_A, "hi")],
            conversation_snapshot: Some(conversation_snapshot(SESSION_A, 2, cards)),
            ..PeerConfig::default()
        }
    }

    /// 多选题卡（`multiSelect=true`，`freeText=false`）。
    fn multi_select_card(interaction_id: &str) -> Value {
        json!({
            "interactionId": interaction_id,
            "kind": "userInput",
            "anchorRowId": 32,
            "createdAt": 1_700_000_000_600u64,
            "payload": {
                "kind": "userInput",
                "prompt": "synthetic: pick many",
                "freeText": false,
                "toolCallId": "call_synthetic_multi",
                "toolName": "AskUserQuestion",
                "schema": {"interaction": "AskUserQuestion"},
                "questions": [{
                    "question": "Which colors?",
                    "header": "Colors",
                    "multiSelect": true,
                    "options": [
                        {"value": "Red", "label": "Red"},
                        {"value": "Blue", "label": "Blue"}
                    ]
                }]
            }
        })
    }

    /// 混合题卡：单选题 + 宿主允许自由文本（`freeText=true`）。
    fn mixed_free_text_card(interaction_id: &str) -> Value {
        json!({
            "interactionId": interaction_id,
            "kind": "userInput",
            "anchorRowId": 33,
            "createdAt": 1_700_000_000_700u64,
            "payload": {
                "kind": "userInput",
                "prompt": "synthetic: pick one or type",
                "freeText": true,
                "toolCallId": "call_synthetic_mixed",
                "toolName": "AskUserQuestion",
                "schema": {"interaction": "AskUserQuestion"},
                "questions": [
                    {
                        "question": "Which color?",
                        "header": "Color",
                        "options": [
                            {"value": "Red", "label": "Red"},
                            {"value": "Blue", "label": "Blue"}
                        ]
                    },
                    {
                        "question": "Sizes?",
                        "header": "Size",
                        "options": [
                            {"value": "S", "label": "S"},
                            {"value": "M", "label": "M"}
                        ]
                    }
                ]
            }
        })
    }

    /// 注入一帧宿主 `snapshot`（pending 集合整体替换 → 观察代数 +1）；
    /// 返回本次变化的会话视图。
    async fn push_pending_snapshot(peer: &Peer, cards: Vec<Value>) -> Vec<SessionView> {
        push_pending_snapshot_on(peer, SESSION_A, "conv-sub-synthetic-1", 5, cards).await
    }

    /// 向指定会话的当前订阅注入一帧宿主 `snapshot`；返回本次变化的会话视图。
    async fn push_pending_snapshot_on(
        peer: &Peer,
        session_id: &str,
        subscription: &str,
        revision: u64,
        cards: Vec<Value>,
    ) -> Vec<SessionView> {
        let bridge = peer.session_bridge_id(session_id);
        let listen = peer.listen_id(&bridge);
        let topic = format!("{CONVERSATION_TOPIC_PREFIX}{session_id}");
        let wire = test_wire(
            topic.as_str(),
            subscription,
            json!({
                "kind": "snapshot",
                "snapshot": conversation_snapshot(session_id, revision, cards)
            }),
        );
        peer.inject_frame(
            &bridge,
            channel_message(json!([RESPONSE_TYPE_EVENT_FIRE, listen]), &wire),
        )
        .await
    }

    fn command_frames(peer: &Peer, method: &str) -> Vec<TestMessage> {
        channel_frames(peer)
            .into_iter()
            .filter(|frame| frame.method.as_deref() == Some(method))
            .collect()
    }

    /// 授权返回**精确卡**；错会话/错代际/卡已撤/重复提交一律 stale，零宿主改动。
    #[tokio::test]
    async fn authorize_pending_returns_exact_card_and_rejects_stale() {
        const PENDING: &str = "pi-synthetic-b1-0001";
        let (manager, _peer) =
            manager_with(pending_config(vec![ask_user_question_card(PENDING)])).await;
        let target = manager.bind(&key(SESSION_A)).await.expect("bind");
        let view_card = manager.session(&target).await.expect("session").pending[0].clone();

        let authorized = manager
            .authorize_pending(&target, PENDING)
            .await
            .expect("exact target authorizes the projected card");
        assert_eq!(
            authorized, view_card,
            "must return the host-projected card verbatim"
        );
        assert_eq!(authorized.interaction_id, PENDING);
        assert_eq!(
            authorized.questions[0].question_text, "Which color?",
            "question text is the host original value"
        );

        // 授权不动宿主集合/观察代数（本地 in-flight ≠ 宿主收口）。
        let revision = manager.host_pending_revision(&target);
        assert!(manager.host_has_pending(&target, PENDING));

        let duplicate = manager
            .authorize_pending(&target, PENDING)
            .await
            .expect_err("duplicate local submit while in flight");
        assert!(duplicate.is(codes::STALE_PENDING));

        let unknown_anchor = manager
            .authorize_pending(&target, "pi-synthetic-b1-9999")
            .await
            .expect_err("unknown anchor");
        assert!(unknown_anchor.is(codes::STALE_PENDING));

        let mut stale_generation = target.clone();
        stale_generation.generation += 1;
        assert!(manager
            .authorize_pending(&stale_generation, PENDING)
            .await
            .expect_err("generation moved on")
            .is(codes::STALE_GENERATION));

        let mut sibling = target.clone();
        sibling.session_id = SESSION_B.to_owned();
        assert!(manager
            .authorize_pending(&sibling, PENDING)
            .await
            .expect_err("unbound sibling session")
            .is(codes::NO_SESSION));

        assert_eq!(manager.host_pending_revision(&target), revision);
        assert!(
            manager.host_has_pending(&target, PENDING),
            "stale attempts must not clear the host set"
        );
    }

    /// 宿主卡题型推导**全部**所需能力；读取只读（不置本地在途）。
    #[tokio::test]
    async fn required_capabilities_follow_host_card_types() {
        const MULTI: &str = "pi-synthetic-caps-multi";
        const MIXED: &str = "pi-synthetic-caps-mixed";
        const PERMISSION: &str = "pi-synthetic-caps-permission";

        // 多选题卡 → 只需 multi_select（与客户端勾选数量无关）。
        let (manager, _peer) = manager_with(pending_config(vec![multi_select_card(MULTI)])).await;
        let target = manager.bind(&key(SESSION_A)).await.expect("bind");
        assert_eq!(
            manager
                .required_capabilities(&target, MULTI)
                .await
                .expect("host card caps"),
            vec!["multi_select"]
        );
        // 只读：同一张卡随后仍可正常授权（证明没有偷偷置 in-flight）。
        manager
            .authorize_pending(&target, MULTI)
            .await
            .expect("required_capabilities must not set local in-flight");

        // 混合单选 + 自由文本 → 两项都要，稳定顺序 single_select、free_text。
        let (manager, _peer) =
            manager_with(pending_config(vec![mixed_free_text_card(MIXED)])).await;
        let target = manager.bind(&key(SESSION_A)).await.expect("bind");
        assert_eq!(
            manager
                .required_capabilities(&target, MIXED)
                .await
                .expect("host card caps"),
            vec!["single_select", "free_text"]
        );

        // 权限审批卡 → approval_reply（与问答题型无关）。
        let (manager, _peer) =
            manager_with(pending_config(vec![permission_card(PERMISSION)])).await;
        let target = manager.bind(&key(SESSION_A)).await.expect("bind");
        assert_eq!(
            manager
                .required_capabilities(&target, PERMISSION)
                .await
                .expect("host card caps"),
            vec!["approval_reply"]
        );
    }

    /// 缺卡/错代际/未绑定/投影不新鲜：能力推导按 `authorize_pending` 同语义报错，
    /// 绝不按「没有卡」放行成空能力集。
    #[tokio::test]
    async fn required_capabilities_reject_missing_stale_or_unready() {
        const PENDING: &str = "pi-synthetic-caps-errors";
        let (manager, _peer) =
            manager_with(pending_config(vec![ask_user_question_card(PENDING)])).await;
        let target = manager.bind(&key(SESSION_A)).await.expect("bind");

        let missing = manager
            .required_capabilities(&target, "pi-synthetic-caps-absent")
            .await
            .expect_err("missing card");
        assert!(missing.is(codes::STALE_PENDING));

        let mut stale_generation = target.clone();
        stale_generation.generation += 1;
        assert!(manager
            .required_capabilities(&stale_generation, PENDING)
            .await
            .expect_err("generation moved on")
            .is(codes::STALE_GENERATION));

        let mut sibling = target.clone();
        sibling.session_id = SESSION_B.to_owned();
        assert!(manager
            .required_capabilities(&sibling, PENDING)
            .await
            .expect_err("unbound sibling session")
            .is(codes::NO_SESSION));

        // 无会话快照 = 投影不新鲜：不得返回任何能力名（不猜题型）。
        let mut unready_config = pending_config(Vec::new());
        unready_config.conversation_snapshot = None;
        let (unready_manager, _peer) = manager_with(unready_config).await;
        let unready_target = unready_manager.bind(&key(SESSION_A)).await.expect("bind");
        assert!(unready_manager
            .required_capabilities(&unready_target, PENDING)
            .await
            .expect_err("unready projection")
            .is(codes::NOT_READY));
    }

    /// snooze 恰一帧官方 `snoozeInteractionAutoResolution{interactionId}`；ACK 映射固定。
    #[tokio::test]
    async fn snooze_sends_one_frame_and_maps_ack() {
        const PENDING: &str = "pi-synthetic-b1-0002";
        const SNOOZE_TYPE: &str = "snoozeInteractionAutoResolution";
        const CLIENT: &str = "phone-synthetic-b1";

        // accepted / duplicate / noop → Ok（noop = 已暂停的幂等回放，前置条件已满足）。
        for ack in [
            json!({"status": "accepted"}),
            json!({"status": "duplicate"}),
            json!({"status": "noop"}),
        ] {
            let config = PeerConfig {
                command_ack: Some(ack.clone()),
                ..pending_config(vec![ask_user_question_card(PENDING)])
            };
            let (manager, peer) = manager_with(config).await;
            let target = manager.bind(&key(SESSION_A)).await.expect("bind");

            manager
                .snooze(&target, PENDING, CLIENT, Duration::from_millis(120))
                .await
                .unwrap_or_else(|error| panic!("accepted/duplicate/noop must succeed: {error:?}"));

            let frames = command_frames(&peer, AGENT_SEND_COMMAND_METHOD);
            assert_eq!(
                frames.len(),
                1,
                "exactly one official command frame ({ack})"
            );
            let frame = &frames[0];
            assert_eq!(frame.channel.as_deref(), Some(AGENT_CHANNEL));
            let params = &frame.body[0];
            assert_eq!(params["workspacePath"], json!(WS_A));
            assert_eq!(
                params.get("workspaceIdentity"),
                Some(&json!("ws-a-identity"))
            );
            let envelope = &params["envelope"];
            assert_eq!(envelope["type"], json!(SNOOZE_TYPE));
            assert_eq!(envelope["payload"], json!({"interactionId": PENDING}));
            assert_eq!(
                envelope["clientId"],
                json!(CLIENT),
                "snooze 必须用可信设备 id（与 resolve 同源）"
            );
            assert_eq!(
                envelope["sessionId"],
                json!(SESSION_A),
                "target session only"
            );
            assert_eq!(
                params.as_object().expect("params").len(),
                3,
                "no extra wire fields"
            );
        }

        // rejected → Err(invalid_action)（硬失败）；恰一帧。
        let config = PeerConfig {
            command_ack: Some(json!({"status": "rejected"})),
            ..pending_config(vec![ask_user_question_card(PENDING)])
        };
        let (manager, peer) = manager_with(config).await;
        let target = manager.bind(&key(SESSION_A)).await.expect("bind");
        assert!(manager
            .snooze(&target, PENDING, CLIENT, Duration::from_millis(120))
            .await
            .expect_err("rejected command")
            .is(codes::INVALID_ACTION));
        assert_eq!(command_frames(&peer, AGENT_SEND_COMMAND_METHOD).len(), 1);

        // 应答窗超窗（桥按调用方期限收口）→ Err(unknown)，零重发。
        let config = PeerConfig {
            silent_methods: vec![AGENT_SEND_COMMAND_METHOD.to_owned()],
            ..pending_config(vec![ask_user_question_card(PENDING)])
        };
        let (manager, peer) = manager_with(config).await;
        let target = manager.bind(&key(SESSION_A)).await.expect("bind");
        assert!(manager
            .snooze(&target, PENDING, CLIENT, Duration::from_millis(60))
            .await
            .expect_err("ack window expired")
            .is(codes::UNKNOWN));
        assert_eq!(
            command_frames(&peer, AGENT_SEND_COMMAND_METHOD).len(),
            1,
            "timeout must never resend"
        );
    }

    /// 宿主终态：只有**目标会话册**代数前进**且**该 id 消失才 true；卡仍在/无帧都 false。
    #[tokio::test]
    async fn wait_host_cleared_requires_revision_advance() {
        const PENDING: &str = "pi-synthetic-b1-0003";
        let (manager, peer) =
            manager_with(pending_config(vec![ask_user_question_card(PENDING)])).await;
        let target = manager.bind(&key(SESSION_A)).await.expect("bind");
        let baseline = manager.host_pending_revision(&target);
        assert_eq!(
            baseline, 1,
            "initial host snapshot is the first replacement"
        );
        assert!(manager.host_has_pending(&target, PENDING));

        // 无宿主帧：代数没前进 → 超时 false（绝不把「本地等待」当撤卡）。
        assert!(
            !manager
                .wait_host_cleared(&target, PENDING, baseline, Duration::from_millis(30))
                .await,
            "no host replacement must not confirm"
        );

        // 代数前进但卡仍在：false。
        push_pending_snapshot(&peer, vec![ask_user_question_card(PENDING)]).await;
        assert!(manager.host_pending_revision(&target) > baseline);
        assert!(
            !manager
                .wait_host_cleared(&target, PENDING, baseline, Duration::from_millis(30))
                .await,
            "revision advanced but the card is still on the host"
        );

        // 代数前进 + 卡消失：在途等待在撤卡帧到达后 true。
        let waiter = {
            let manager = manager.clone();
            let target = target.clone();
            let id = PENDING.to_owned();
            tokio::spawn(async move {
                manager
                    .wait_host_cleared(&target, &id, baseline, Duration::from_millis(600))
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        push_pending_snapshot(&peer, Vec::new()).await;
        assert!(
            waiter.await.expect("waiter task"),
            "advance + absent is confirmed"
        );
        assert!(!manager.host_has_pending(&target, PENDING));

        // 撤卡之后再用旧基线：代数已前进且 id 缺席 → 立即 true（不会卡住）。
        assert!(
            manager
                .wait_host_cleared(&target, PENDING, baseline, Duration::from_millis(30))
                .await
        );
    }

    /// 宿主观察代数单调不减（每次整体替换 +1；本轮测试内严格递增）。
    #[tokio::test]
    async fn host_pending_revision_is_monotonic() {
        const PENDING: &str = "pi-synthetic-b1-0004";
        let (manager, peer) =
            manager_with(pending_config(vec![ask_user_question_card(PENDING)])).await;
        let target = manager.bind(&key(SESSION_A)).await.expect("bind");

        let mut previous = manager.host_pending_revision(&target);
        assert!(previous >= 1);
        for cards in [
            vec![ask_user_question_card(PENDING)],
            Vec::new(),
            vec![ask_user_question_card(PENDING)],
        ] {
            push_pending_snapshot(&peer, cards).await;
            let current = manager.host_pending_revision(&target);
            assert!(
                current > previous,
                "each host replacement advances the revision ({current} > {previous})"
            );
            previous = current;
        }
        assert!(manager.host_pending_revision(&target) >= previous);
    }

    /// 宿主终态证据必须**按目标会话册**取：兄弟会话的撤卡/换代绝不冒充本卡收口。
    #[tokio::test]
    async fn wait_host_cleared_is_target_scoped() {
        const PENDING_A: &str = "pi-synthetic-b1-0005";
        const PENDING_B: &str = "pi-synthetic-b1-0006";
        let config = PeerConfig {
            workspaces: vec![
                workspace_entry(WS_A, Some("ws-a-identity"), "A"),
                workspace_entry(WS_B, Some("ws-b-identity"), "B"),
            ],
            tasks: vec![
                task_row(WS_A, SESSION_A, "hi"),
                task_row(WS_B, SESSION_B, "hi"),
            ],
            conversation_snapshot: Some(conversation_snapshot(
                SESSION_A,
                2,
                vec![ask_user_question_card(PENDING_A)],
            )),
            // 第二个会话订阅走 resync 快照（Peer 的订阅序号 2 → B）。
            resync_snapshot: Some(conversation_snapshot(
                SESSION_B,
                2,
                vec![ask_user_question_card(PENDING_B)],
            )),
            ..PeerConfig::default()
        };
        let (manager, peer) = manager_with(config).await;
        let target_a = manager.bind(&key(SESSION_A)).await.expect("bind A");
        let target_b = manager.bind(&key(SESSION_B)).await.expect("bind B");
        assert_eq!(target_a.generation, target_b.generation);
        let baseline_a = manager.host_pending_revision(&target_a);
        assert!(manager.host_has_pending(&target_a, PENDING_A));
        assert!(manager.host_has_pending(&target_b, PENDING_B));

        // ① 兄弟会话（B）撤卡：A 的代数/集合不动，等待不得被判 true。
        push_pending_snapshot_on(&peer, SESSION_B, "conv-sub-synthetic-2", 5, Vec::new()).await;
        assert!(
            !manager.host_has_pending(&target_b, PENDING_B),
            "B 的撤卡帧必须落在 B 册"
        );
        assert_eq!(
            manager.host_pending_revision(&target_a),
            baseline_a,
            "B 的帧不得推进 A 的观察代数"
        );
        assert!(manager.host_has_pending(&target_a, PENDING_A));
        assert!(
            !manager
                .wait_host_cleared(&target_a, PENDING_A, baseline_a, Duration::from_millis(30))
                .await,
            "other session's clear must not confirm A"
        );

        // ② 换代清册后旧目标不可再用：即使兄弟会话重新挂册把全局代数推过基线，
        //    旧 targets 也绝不能被判 confirmed（目标已换代 → false）。
        let stale_a = target_a.clone();
        manager.invalidate(target_a.generation + 1).await;
        let _rebound_b = manager.bind(&key(SESSION_B)).await.expect("rebind B");
        push_pending_snapshot_on(&peer, SESSION_B, "conv-sub-synthetic-3", 6, Vec::new()).await;
        assert_eq!(
            manager.host_pending_revision(&stale_a),
            0,
            "stale target has no host evidence"
        );
        assert!(!manager.host_has_pending(&stale_a, PENDING_A));
        assert!(
            !manager
                .wait_host_cleared(&stale_a, PENDING_A, baseline_a, Duration::from_millis(30))
                .await,
            "generation change must never be confirmed by sibling evidence"
        );
    }

    // =======================================================================
    // T4.2 Slice A：stop 授权端口（合成夹具，不读真实账号/DB）
    // =======================================================================

    /// 带 control 的会话快照（execution id 全为合成值）。
    fn control_snapshot(session_id: &str, revision: u64, execution_ids: &[&str]) -> Value {
        let works: Vec<Value> = execution_ids
            .iter()
            .map(|id| json!({"kind": "primaryTurn", "foregroundExecutionId": id}))
            .collect();
        let mut snapshot = conversation_snapshot(session_id, revision, Vec::new());
        snapshot["control"] = json!({"activeWorks": works});
        snapshot
    }

    /// 注入一条 control 增量（只有 `state.updated` 的键级整体替换）。
    ///
    /// `revision = None` 模拟「撤项但宿主 revision 未前进」的迟到/迟滞帧：观察到的
    /// control 变了，但没有任何可确认的宿主水位。返回本次变化的会话视图。
    #[allow(clippy::too_many_arguments)]
    async fn push_control_delta_on(
        peer: &Peer,
        session_id: &str,
        subscription: &str,
        from: u64,
        to: u64,
        revision: Option<u64>,
        active_works: Value,
    ) -> Vec<SessionView> {
        let mut patch = json!({"control": {"activeWorks": active_works}});
        if let Some(revision) = revision {
            patch["revision"] = json!(revision);
        }
        push_patch_on(peer, session_id, subscription, from, to, patch).await
    }

    /// 推一条任意 `state.updated` patch 的 delta（与 [`push_control_delta_on`] 同一
    /// 封装；R1 用它证明「新卡随同代增量到达」也会产出会话变化视图）。
    async fn push_patch_on(
        peer: &Peer,
        session_id: &str,
        subscription: &str,
        from: u64,
        to: u64,
        patch: Value,
    ) -> Vec<SessionView> {
        let bridge = peer.session_bridge_id(session_id);
        let listen = peer.listen_id(&bridge);
        let topic = format!("{CONVERSATION_TOPIC_PREFIX}{session_id}");
        let wire = json!({
            "wireVersion": V4_WIRE_PROTOCOL_VERSION,
            "kind": "complete",
            "deliveryKind": "initial",
            "logicalFrameId": format!("synthetic-control-{to}"),
            "logicalFrameOrdinal": to,
            "topic": topic,
            "subscriptionId": subscription,
            "frame": {
                "topic": topic,
                "subscriptionId": subscription,
                "fromSeq": from,
                "toSeq": to,
                "sentAt": 0,
                "payload": {
                    "kind": "deltas",
                    "deltas": [{"op": "state.updated", "patch": patch}]
                }
            }
        });
        peer.inject_frame(
            &bridge,
            channel_message(json!([RESPONSE_TYPE_EVENT_FIRE, listen]), &wire),
        )
        .await
    }

    // =======================================================================
    // Data 变化的会话视图（Hub 发布面的桥侧证据）
    // =======================================================================

    /// Data 帧必须报告**本次变化**的会话视图：绑定后一条 conversation delta 返回恰好
    /// 一条该会话的视图（revision/control 已更新）；重放同一帧（投影不变）返回空。
    ///
    /// 上层（Hub 事件泵）就是靠这份返回值把会话变化发布给手机；只更新桥内投影而
    /// 不报告变化的实现必须在这里失败。
    #[tokio::test]
    async fn on_data_reports_changed_session_views() {
        const EXEC: &str = "E-synthetic-view-change";
        const SUB: &str = "conv-sub-synthetic-1";
        let (manager, peer) = manager_with(single_workspace_config()).await;
        let target = manager.bind(&key(SESSION_A)).await.expect("bind");
        let baseline = manager.session(&target).await.expect("session");
        assert!(baseline.ready, "订阅快照必须先建立就绪投影");
        assert_eq!(baseline.revision, Some(2));

        // revision 前进 + control 出现：必须恰好报告一条本会话视图。
        let active_works = json!([{"kind": "primaryTurn", "foregroundExecutionId": EXEC}]);
        let changed =
            push_control_delta_on(&peer, SESSION_A, SUB, 1, 2, Some(3), active_works.clone()).await;
        assert_eq!(changed.len(), 1, "一帧只改变一个已绑定会话");
        let view = &changed[0];
        assert_eq!(view.session_id, SESSION_A);
        assert!(view.ready);
        assert_eq!(view.revision, Some(3), "变化视图必须带新 revision");
        let control = view.control.as_ref().expect("control 已观测");
        assert_eq!(control.active_works.len(), 1);
        assert_eq!(
            control.active_works[0].foreground_execution_id.as_deref(),
            Some(EXEC)
        );
        assert_eq!(view.generation, baseline.generation, "桥投影代际不变");

        // 重放同一 logical frame（toSeq 不前进）：投影守恒 → 空（不得重复上报）。
        let unchanged =
            push_control_delta_on(&peer, SESSION_A, SUB, 1, 2, Some(3), active_works).await;
        assert!(unchanged.is_empty(), "无变化的帧不得报告会话变化");
        assert_eq!(
            manager.session(&target).await.expect("session").revision,
            Some(3)
        );
    }

    /// R1：同代增量新增/撤下一张 pending 卡，桥必须产出**会话变化视图**（Hub 据此
    /// 发布 SSE 帧；手机凭这一帧即可答题，不需要重进页面/补 GET）。
    #[tokio::test]
    async fn live_delta_reports_new_pending_card_in_changed_view() {
        const SUB: &str = "conv-sub-synthetic-1";
        let (manager, peer) = manager_with(single_workspace_config()).await;
        let target = manager.bind(&key(SESSION_A)).await.expect("bind");
        let baseline = manager.session(&target).await.expect("session");
        assert!(baseline.ready);
        assert!(baseline.pending.is_empty(), "首拍快照无卡");

        // 同代增量：宿主新开一张 permission 卡（官方卡形状）。
        let card = json!({
            "interactionId": "perm-call_live_1",
            "kind": "permission",
            "anchorRowId": 5,
            "createdAt": 1_700_000_000_000u64,
            "payload": {
                "kind": "permission",
                "toolCallId": "call_live_1",
                "toolName": "Bash",
                "summary": "synthetic: live permission",
                "freeText": true,
                "options": [{"optionId": "allowOnce", "label": "Allow once", "kind": "allowOnce"}]
            }
        });
        let changed = push_patch_on(
            &peer,
            SESSION_A,
            SUB,
            1,
            2,
            json!({"revision": 3, "pendingInteractions": [card]}),
        )
        .await;
        assert_eq!(changed.len(), 1, "新卡必须产出会话变化视图");
        let view = &changed[0];
        assert!(view.ready);
        assert_eq!(view.revision, Some(3));
        assert_eq!(view.pending.len(), 1);
        assert_eq!(view.pending[0].interaction_id, "perm-call_live_1");
        assert_eq!(
            view.pending[0].options[0].option_id, "allowOnce",
            "选项身份原样透传到变化视图"
        );

        // 宿主撤卡（整数组替换为空）：同样必须产出变化视图，卡不得残留。
        let cleared = push_patch_on(
            &peer,
            SESSION_A,
            SUB,
            2,
            3,
            json!({"revision": 4, "pendingInteractions": []}),
        )
        .await;
        assert_eq!(cleared.len(), 1);
        assert!(cleared[0].pending.is_empty(), "撤卡必须反映到变化视图");
    }

    /// 坏帧（CRC 校验失败）同样必须报告它造成的投影降级：`on_data_outcome` 返回
    /// `Err` **且** `changed` 含 `ready=false` 的会话；无变化的错误帧 `changed` 为空；
    /// 随后有效快照恢复 `ready=true`（证明自愈路径）。
    ///
    /// 旧实现只在 `result.is_ok()` 时做前后 diff：错误帧把投影标成不新鲜后，降级视图
    /// 被整包丢弃，Hub 因此永远收不到失效通知（手机停留在旧卡面，直到一次无关 GET）。
    #[tokio::test]
    async fn on_data_outcome_reports_degraded_views_on_frame_error() {
        const SUB: &str = "conv-sub-synthetic-1";
        let (manager, peer) = manager_with(single_workspace_config()).await;
        let target = manager.bind(&key(SESSION_A)).await.expect("bind");
        let baseline = manager.session(&target).await.expect("session");
        assert!(baseline.ready, "订阅快照必须先建立就绪投影");
        assert_eq!(baseline.revision, Some(2));

        let bridge = peer.session_bridge_id(SESSION_A);
        let listen = peer.listen_id(&bridge);
        let topic = format!("{CONVERSATION_TOPIC_PREFIX}{SESSION_A}");

        // 逐帧构造合法消息再破坏物理 CRC（seq/messageSeq 由 fake 严格递增）。
        let bad_frame = || {
            let mut inner = peer.inner.lock().expect("peer lock");
            let mut frame = peer.frame(
                &mut inner,
                &bridge,
                channel_message(
                    json!([RESPONSE_TYPE_EVENT_FIRE, listen]),
                    &test_wire(
                        &topic,
                        SUB,
                        json!({
                            "kind": "snapshot",
                            "snapshot": conversation_snapshot(SESSION_A, 9, Vec::new()),
                        }),
                    ),
                ),
            );
            frame["checksum"]["value"] = json!("00000000");
            frame
        };

        // 第一次坏帧：投影 ready true→false，必须仍然上报这条降级视图。
        let outcome = manager.on_data_outcome(bad_frame()).await;
        let error = outcome.result.expect_err("坏 CRC 必须返回错误");
        assert!(error.is(codes::UNSUPPORTED_PROTOCOL));
        assert_eq!(outcome.changed.len(), 1, "错误帧必须仍报告降级视图");
        let degraded = &outcome.changed[0];
        assert_eq!(degraded.session_id, SESSION_A);
        assert!(!degraded.ready, "错误帧已把投影标成不新鲜");
        assert_eq!(degraded.revision, Some(2), "降级不得改写既有 revision");
        assert_eq!(degraded.generation, baseline.generation);
        assert!(!manager.peek_view(SESSION_A).expect("bound").ready);

        // 投影已不新鲜后的再次坏帧：无变化 → changed 为空；兼容包装 on_data 仍返回 Err。
        let outcome = manager.on_data_outcome(bad_frame()).await;
        assert!(outcome.result.is_err());
        assert!(outcome.changed.is_empty(), "无变化的错误帧不得伪造变化");
        let error = manager
            .on_data(bad_frame())
            .await
            .expect_err("on_data 兼容包装不得吞错");
        assert!(error.is(codes::UNSUPPORTED_PROTOCOL));

        // 有效快照（同订阅）恢复 ready=true，并报告恢复视图。
        let recovered_frame = {
            let mut inner = peer.inner.lock().expect("peer lock");
            peer.frame(
                &mut inner,
                &bridge,
                channel_message(
                    json!([RESPONSE_TYPE_EVENT_FIRE, listen]),
                    &test_wire(
                        &topic,
                        SUB,
                        json!({
                            "kind": "snapshot",
                            "snapshot": conversation_snapshot(SESSION_A, 9, Vec::new()),
                        }),
                    ),
                ),
            )
        };
        let outcome = manager.on_data_outcome(recovered_frame).await;
        assert!(outcome.result.is_ok(), "有效快照必须被吸收");
        assert_eq!(outcome.changed.len(), 1, "恢复也必须报告变化");
        assert!(outcome.changed[0].ready, "恢复视图必须 ready=true");
        assert_eq!(outcome.changed[0].revision, Some(9));
        assert!(manager.peek_view(SESSION_A).expect("bound").ready);
    }

    // =======================================================================
    // T6：SelectionPort 生产实现（合成夹具，不读真实账号/DB）
    // =======================================================================

    /// 带官方扁平 `config.thoughtLevels` 的会话快照（B4 形状，无 `config.models`）。
    fn selection_snapshot(
        session_id: &str,
        revision: u64,
        provider: &str,
        model: &str,
        thought: Option<&str>,
        levels: &[&str],
    ) -> Value {
        let mut snapshot = conversation_snapshot(session_id, revision, Vec::new());
        snapshot["config"] = json!({
            "provider": provider,
            "model": model,
            "thought": thought,
            "thoughtLevels": levels,
        });
        snapshot
    }

    /// 注入一条选择增量（config 键级整体替换 + revision 前进）；返回变化的会话视图。
    #[allow(clippy::too_many_arguments)]
    async fn push_selection_delta_outcome_on(
        peer: &Peer,
        session_id: &str,
        subscription: &str,
        from: u64,
        to: u64,
        revision: u64,
        provider: &str,
        model: &str,
        thought: &str,
    ) -> DataOutcome {
        let bridge = peer.session_bridge_id(session_id);
        let listen = peer.listen_id(&bridge);
        let topic = format!("{CONVERSATION_TOPIC_PREFIX}{session_id}");
        let patch = json!({
            "revision": revision,
            "config": {"provider": provider, "model": model, "thought": thought},
        });
        let wire = json!({
            "wireVersion": V4_WIRE_PROTOCOL_VERSION,
            "kind": "complete",
            "deliveryKind": "initial",
            "logicalFrameId": format!("synthetic-selection-{to}"),
            "logicalFrameOrdinal": to,
            "topic": topic,
            "subscriptionId": subscription,
            "frame": {
                "topic": topic,
                "subscriptionId": subscription,
                "fromSeq": from,
                "toSeq": to,
                "sentAt": 0,
                "payload": {
                    "kind": "deltas",
                    "deltas": [{"op": "state.updated", "patch": patch}]
                }
            }
        });
        peer.inject_outcome(
            &bridge,
            channel_message(json!([RESPONSE_TYPE_EVENT_FIRE, listen]), &wire),
        )
        .await
    }

    /// 兼容旧测试：只取变化视图的包装。
    #[allow(clippy::too_many_arguments)]
    async fn push_selection_delta_on(
        peer: &Peer,
        session_id: &str,
        subscription: &str,
        from: u64,
        to: u64,
        revision: u64,
        provider: &str,
        model: &str,
        thought: &str,
    ) -> Vec<SessionView> {
        push_selection_delta_outcome_on(
            peer,
            session_id,
            subscription,
            from,
            to,
            revision,
            provider,
            model,
            thought,
        )
        .await
        .changed
    }

    /// stop 端口的会话视图必须按**精确目标**取：兄弟会话的 control 绝不冒充本目标，
    /// 伪造 workspace 绑定/未绑定会话一律拒绝。
    #[tokio::test]
    async fn stop_port_session_is_target_scoped() {
        const EXEC_A: &str = "E-synthetic-stop-a";
        const EXEC_B: &str = "E-synthetic-stop-b";
        let config = PeerConfig {
            workspaces: vec![
                workspace_entry(WS_A, Some("ws-a-identity"), "A"),
                workspace_entry(WS_B, Some("ws-b-identity"), "B"),
            ],
            tasks: vec![
                task_row(WS_A, SESSION_A, "hi"),
                task_row(WS_B, SESSION_B, "hi"),
            ],
            // 会话 A 走首个订阅；会话 B 走重订阅（订阅序号 2 → B）。
            conversation_snapshot: Some(control_snapshot(SESSION_A, 2, &[EXEC_A])),
            resync_snapshot: Some(control_snapshot(SESSION_B, 2, &[EXEC_B])),
            ..PeerConfig::default()
        };
        let (manager, _peer) = manager_with(config).await;
        let target_a = manager.bind(&key(SESSION_A)).await.expect("bind A");
        let target_b = manager.bind(&key(SESSION_B)).await.expect("bind B");

        let view_a = StopPort::session(manager.as_ref(), &target_a, Duration::from_secs(1))
            .await
            .expect("A session");
        let view_b = StopPort::session(manager.as_ref(), &target_b, Duration::from_secs(1))
            .await
            .expect("B session");
        assert_eq!(view_a.session_id, SESSION_A);
        assert_eq!(view_b.session_id, SESSION_B);
        assert_eq!(
            view_a
                .control
                .as_ref()
                .expect("A control")
                .active_works
                .iter()
                .filter_map(|work| work.foreground_execution_id.as_deref())
                .collect::<Vec<_>>(),
            vec![EXEC_A],
            "session A must only see its own observed execution"
        );
        assert_eq!(
            view_b
                .control
                .as_ref()
                .expect("B control")
                .active_works
                .iter()
                .filter_map(|work| work.foreground_execution_id.as_deref())
                .collect::<Vec<_>>(),
            vec![EXEC_B],
            "session B must only see its own observed execution"
        );

        // 同 sessionId 但 workspace 绑定被改写（手机自报形状）不是精确目标。
        let mut forged = target_a.clone();
        forged.workspace_key = "ws-b-identity".to_owned();
        assert!(
            StopPort::session(manager.as_ref(), &forged, Duration::from_secs(1))
                .await
                .expect_err("forged workspace binding")
                .is(codes::STALE_GENERATION),
            "workspace binding mismatch must never read another target's projection"
        );

        // 未绑定的会话：no_session（绝不借 A 的投影顶替）。
        let mut unbound = target_a.clone();
        unbound.session_id = "sess_0f9a1c0d-0000-4000-8000-00000000ffff".to_owned();
        assert!(
            StopPort::session(manager.as_ref(), &unbound, Duration::from_secs(1))
                .await
                .expect_err("unbound sibling")
                .is(codes::NO_SESSION)
        );
    }

    /// 停止终态必须**同时**满足「该目标 revision 前进」且「目标 execution 缺席」：
    /// 缺一项都不确认；有界轮询在两项都满足后返回 true。
    #[tokio::test]
    async fn wait_stop_cleared_requires_revision_and_target_absent() {
        const EXEC: &str = "E-synthetic-stop-1";
        const SUB: &str = "conv-sub-synthetic-1";
        let config = PeerConfig {
            workspaces: vec![workspace_entry(WS_A, Some("ws-a-identity"), "A")],
            tasks: vec![task_row(WS_A, SESSION_A, "hi")],
            conversation_snapshot: Some(control_snapshot(SESSION_A, 2, &[EXEC])),
            ..PeerConfig::default()
        };
        let (manager, peer) = manager_with(config).await;
        let target = manager.bind(&key(SESSION_A)).await.expect("bind");
        let view = StopPort::session(manager.as_ref(), &target, Duration::from_secs(1))
            .await
            .expect("session");
        let baseline = view.revision.expect("host revision");
        assert_eq!(baseline, 2);

        // 无宿主帧：revision 未前进 → false（绝不把「本地等待」当停止）。
        assert!(
            !manager
                .wait_stop_cleared(&target, EXEC, baseline, Duration::from_millis(30))
                .await,
            "no host frame must not confirm"
        );

        // 目标从 control 消失但 revision 未前进：false（缺水位不算证据）。
        push_control_delta_on(&peer, SESSION_A, SUB, 1, 2, None, json!([])).await;
        let current = manager.session(&target).await.expect("session");
        assert_eq!(current.revision, Some(2), "delta without revision keeps it");
        assert!(current
            .control
            .as_ref()
            .expect("control")
            .active_works
            .is_empty());
        assert!(
            !manager
                .wait_stop_cleared(&target, EXEC, baseline, Duration::from_millis(30))
                .await,
            "target absent without a revision advance must not confirm"
        );

        // revision 前进但目标仍在：false。
        push_control_delta_on(
            &peer,
            SESSION_A,
            SUB,
            2,
            3,
            Some(3),
            json!([{"kind": "primaryTurn", "foregroundExecutionId": EXEC}]),
        )
        .await;
        assert!(
            !manager
                .wait_stop_cleared(&target, EXEC, baseline, Duration::from_millis(30))
                .await,
            "revision advance with the target still observed must not confirm"
        );

        // 等待中「revision 前进 + 目标缺席」：true。
        let baseline = 3;
        let waiter = {
            let manager = manager.clone();
            let target = target.clone();
            let execution = EXEC.to_owned();
            tokio::spawn(async move {
                manager
                    .wait_stop_cleared(&target, &execution, baseline, Duration::from_millis(600))
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        push_control_delta_on(&peer, SESSION_A, SUB, 3, 4, Some(4), json!([])).await;
        assert!(
            waiter.await.expect("waiter task"),
            "advance + absent is confirmed by bounded polling"
        );
    }

    /// control 未知不是结论：`wait_stop_cleared` 必须轮询到期限（首个 `None` 不提前
    /// 返回），且等待中恢复的已确认 control 必须能完成判定。
    #[tokio::test]
    async fn wait_stop_cleared_polls_unknown_control_to_deadline() {
        const EXEC: &str = "E-synthetic-stop-2";
        const SUB: &str = "conv-sub-synthetic-1";
        let mut without_control = conversation_snapshot(SESSION_A, 2, Vec::new());
        without_control
            .as_object_mut()
            .expect("snapshot object")
            .remove("control");
        let config = PeerConfig {
            workspaces: vec![workspace_entry(WS_A, Some("ws-a-identity"), "A")],
            tasks: vec![task_row(WS_A, SESSION_A, "hi")],
            conversation_snapshot: Some(without_control),
            ..PeerConfig::default()
        };
        let (manager, peer) = manager_with(config).await;
        let target = manager.bind(&key(SESSION_A)).await.expect("bind");
        let view = StopPort::session(manager.as_ref(), &target, Duration::from_secs(1))
            .await
            .expect("session");
        assert!(view.control.is_none(), "夹具必须是未知 control");
        let baseline = view.revision.expect("host revision");

        // ① 一直未知：false 只由期限给出（首个 None 不是结论）。
        let started = Instant::now();
        assert!(
            !manager
                .wait_stop_cleared(&target, EXEC, baseline, Duration::from_millis(80))
                .await
        );
        assert!(
            started.elapsed() >= Duration::from_millis(50),
            "unknown control 必须轮询到期限，不能首个 None 就返回"
        );

        // ② 等待中恢复已确认 control（目标不在场）且 revision 前进 → true。
        let waiter = {
            let manager = manager.clone();
            let target = target.clone();
            tokio::spawn(async move {
                manager
                    .wait_stop_cleared(&target, EXEC, baseline, Duration::from_millis(600))
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        push_control_delta_on(&peer, SESSION_A, SUB, 1, 2, Some(3), json!([])).await;
        assert!(
            waiter.await.expect("waiter task"),
            "恢复的已确认 control 必须能完成判定"
        );
    }

    /// 停止终态严格按**精确目标**取证：兄弟会话撤掉自己的执行不得确认本目标；
    /// 本目标仍在 control 里（哪怕多了新执行）不得确认；只有原目标确已消失才确认。
    #[tokio::test]
    async fn wait_stop_cleared_is_target_scoped_for_stop() {
        const EXEC_A: &str = "E-synthetic-stop-a";
        const EXEC_B: &str = "E-synthetic-stop-b";
        const NEW: &str = "E-synthetic-stop-new";
        const SUB_A: &str = "conv-sub-synthetic-1";
        const SUB_B: &str = "conv-sub-synthetic-2";
        let config = PeerConfig {
            workspaces: vec![
                workspace_entry(WS_A, Some("ws-a-identity"), "A"),
                workspace_entry(WS_B, Some("ws-b-identity"), "B"),
            ],
            tasks: vec![
                task_row(WS_A, SESSION_A, "hi"),
                task_row(WS_B, SESSION_B, "hi"),
            ],
            conversation_snapshot: Some(control_snapshot(SESSION_A, 2, &[EXEC_A])),
            resync_snapshot: Some(control_snapshot(SESSION_B, 2, &[EXEC_B])),
            ..PeerConfig::default()
        };
        let (manager, peer) = manager_with(config).await;
        let target_a = manager.bind(&key(SESSION_A)).await.expect("bind A");
        let _target_b = manager.bind(&key(SESSION_B)).await.expect("bind B");
        let baseline = StopPort::session(manager.as_ref(), &target_a, Duration::from_secs(1))
            .await
            .expect("A session")
            .revision
            .expect("A revision");

        // ① 兄弟会话（B）撤掉自己的执行：A 的目标仍在 → 不得确认（轮询到期限）。
        push_control_delta_on(&peer, SESSION_B, SUB_B, 1, 2, Some(3), json!([])).await;
        assert!(
            !manager
                .wait_stop_cleared(&target_a, EXEC_A, baseline, Duration::from_millis(60))
                .await,
            "other session's clear must not confirm A"
        );
        let view_a = StopPort::session(manager.as_ref(), &target_a, Duration::from_secs(1))
            .await
            .expect("A session");
        assert!(
            view_a
                .control
                .expect("A control")
                .active_works
                .iter()
                .any(|work| work.foreground_execution_id.as_deref() == Some(EXEC_A)),
            "B 的帧不得污染 A 的 control"
        );

        // ② revision 前进、原目标仍在、场上多了新执行 → 不得确认。
        push_control_delta_on(
            &peer,
            SESSION_A,
            SUB_A,
            1,
            2,
            Some(3),
            json!([
                {"kind": "primaryTurn", "foregroundExecutionId": EXEC_A},
                {"kind": "primaryTurn", "foregroundExecutionId": NEW}
            ]),
        )
        .await;
        assert!(
            !manager
                .wait_stop_cleared(&target_a, EXEC_A, baseline, Duration::from_millis(60))
                .await,
            "revision advance with the target still observed must not confirm"
        );

        // ③ 原目标确已消失（新执行仍在场）且 revision 再前进 → 确认。
        let waiter = {
            let manager = manager.clone();
            let target_a = target_a.clone();
            tokio::spawn(async move {
                manager
                    .wait_stop_cleared(&target_a, EXEC_A, 3, Duration::from_millis(600))
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        push_control_delta_on(
            &peer,
            SESSION_A,
            SUB_A,
            2,
            3,
            Some(4),
            json!([{"kind": "primaryTurn", "foregroundExecutionId": NEW}]),
        )
        .await;
        assert!(
            waiter.await.expect("waiter task"),
            "原目标确已消失时（即便新执行在场）必须确认"
        );
    }

    /// 精确目标的会话读把**硬预算**分给内部重订阅 RPC：宿主静默时按预算
    /// `not_ready` 收口，绝不把调用方拖过窗（I-1：10s 窗不得被单读拖成 ~30s）。
    #[tokio::test]
    async fn stop_port_session_honours_budget_during_resync() {
        let config = PeerConfig {
            workspaces: vec![workspace_entry(WS_A, None, "A")],
            tasks: vec![task_row(WS_A, SESSION_A, "hi")],
            conversation_snapshot: Some(conversation_snapshot(SESSION_A, 2, Vec::new())),
            // 首个快照物理 seq 跳号 → 投影不新鲜，下一次读触发只读重订阅。
            gap_after_frames: Some(4),
            // 首次绑定订阅必须成功；第 2 次（读触发的重订阅）起宿主静默，
            // 只有读预算能收口。
            silent_methods_from_call: vec![(AGENT_SUBSCRIBE_CONVERSATION_METHOD.to_owned(), 2)],
            ..PeerConfig::default()
        };
        let (manager, _peer) = manager_with(config).await;
        let target = manager.bind(&key(SESSION_A)).await.expect("bind");
        assert!(!manager.peek_view(SESSION_A).expect("bound").ready);

        let started = Instant::now();
        let error = StopPort::session(manager.as_ref(), &target, Duration::from_millis(80))
            .await
            .expect_err("a silent resubscribe must not outlive the read budget");
        let elapsed = started.elapsed();
        assert!(
            error.is(codes::NOT_READY),
            "预算到期如实收口, got {error:?}"
        );
        assert!(
            elapsed >= Duration::from_millis(50),
            "应等到预算到期而不是立刻失败，got {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_millis(500),
            "单次读不得超过自己的预算（80ms），got {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn physical_seq_and_message_seq_are_strictly_increasing() {
        let (manager, peer) = manager_with(single_workspace_config()).await;
        let target = manager.bind(&key(SESSION_A)).await.expect("bind");
        assert!(manager
            .call(&target, AGENT_CHANNEL, "readOne", vec![])
            .await
            .is_ok());
        assert!(manager
            .call(&target, AGENT_CHANNEL, "readTwo", vec![])
            .await
            .is_ok());
        assert_eq!(peer.order_faults(), 0);
        let mut per_bridge: HashMap<String, Vec<(u64, u64)>> = HashMap::new();
        for (bridge, seq, message_seq) in peer.wire_sequences() {
            per_bridge
                .entry(bridge)
                .or_default()
                .push((seq, message_seq));
        }
        for (bridge, sequences) in per_bridge {
            for (expected, (seq, message_seq)) in (1u64..).zip(sequences) {
                assert_eq!(seq, expected, "bridge {bridge} seq");
                assert_eq!(message_seq, expected, "bridge {bridge} messageSeq");
            }
        }
    }

    // =======================================================================
    // T6 Fix round 1：SelectionPort 生产实现（load / wait_selection）
    // =======================================================================

    /// `load` 走官方 `model-selection.getView`（无参只读）并只保留当前 provider 目录。
    #[tokio::test]
    async fn selection_load_queries_get_view_and_filters_current_provider() {
        const PROVIDER: &str = "synthetic-provider";
        let config = PeerConfig {
            workspaces: vec![workspace_entry(WS_A, Some("ws-a-identity"), "A")],
            tasks: vec![task_row(WS_A, SESSION_A, "hi")],
            conversation_snapshot: Some(selection_snapshot(
                SESSION_A,
                2,
                PROVIDER,
                "synthetic-model-a",
                Some("low"),
                &["low", "high"],
            )),
            model_selection_view: Some(json!({
                "data": {"providers": [
                    {"providerId": "acct-other", "models": [
                        {"modelId": "other-1", "config": {"optionSpecs": {"reasoningLevel": {"values": ["x"]}}}}
                    ]},
                    {"providerId": PROVIDER, "models": [
                        {"modelId": "synthetic-model-a", "config": {"optionSpecs": {"reasoningLevel": {"values": ["low", "high"]}}}},
                        {"modelId": "synthetic-model-b", "config": {"optionSpecs": {"reasoningLevel": {"values": ["low"]}}}}
                    ]}
                ]}
            })),
            ..PeerConfig::default()
        };
        let (manager, peer) = manager_with(config).await;
        let target = manager.bind(&key(SESSION_A)).await.expect("bind");
        let (view, selection) = SelectionPort::load(manager.as_ref(), &target)
            .await
            .expect("load");
        assert_eq!(view.session_id, SESSION_A);
        assert!(view.ready);
        assert_eq!(selection.provider, PROVIDER);
        assert_eq!(selection.model, "synthetic-model-a");
        assert_eq!(selection.thought.as_deref(), Some("low"));
        let ids: Vec<&str> = selection
            .models
            .iter()
            .map(|choice| choice.model_id.as_str())
            .collect();
        assert_eq!(ids, ["synthetic-model-a", "synthetic-model-b"]);
        assert!(!ids.contains(&"other-1"), "其他账号 provider 目录绝不下发");

        let requests: Vec<TestMessage> = channel_frames(&peer)
            .into_iter()
            .filter(|message| message.method.as_deref() == Some(MODEL_SELECTION_GET_VIEW_METHOD))
            .collect();
        assert_eq!(requests.len(), 1, "恰一次只读 getView");
        assert_eq!(
            requests[0].channel.as_deref(),
            Some(MODEL_SELECTION_CHANNEL)
        );
        assert_eq!(requests[0].body, json!([]), "getView 必须无参");
    }

    /// C1 回归：目录解析出的全部 provider 分组必须随生产读路径下发，不能只
    /// 复制当前 provider 的 models。手写 DTO 测试不能替代本用例。
    #[tokio::test]
    async fn selection_load_exposes_provider_groups_through_session_view() {
        const PROVIDER: &str = "synthetic-provider";
        const OTHER: &str = "synthetic-provider-b";
        let config = PeerConfig {
            workspaces: vec![workspace_entry(WS_A, Some("ws-a-identity"), "A")],
            tasks: vec![task_row(WS_A, SESSION_A, "hi")],
            conversation_snapshot: Some(selection_snapshot(
                SESSION_A,
                2,
                PROVIDER,
                "same-model",
                Some("low"),
                &["low"],
            )),
            model_selection_view: Some(json!({
                "providers": [
                    {"providerId": PROVIDER, "providerName": "A", "models": [
                        {"modelId": "same-model", "config": {"optionSpecs": {"reasoningLevel": {"values": ["low"]}}}}
                    ]},
                    {"providerId": OTHER, "providerName": "B", "models": [
                        {"modelId": "same-model", "config": {"optionSpecs": {"reasoningLevel": {"values": ["high"]}}}}
                    ]}
                ]
            })),
            ..PeerConfig::default()
        };
        let (manager, _peer) = manager_with(config).await;
        let target = manager.bind(&key(SESSION_A)).await.expect("bind");
        let (_, selection) = SelectionPort::load(manager.as_ref(), &target)
            .await
            .expect("load");
        assert_eq!(selection.providers.len(), 2, "解析层必须保留两组");
        let view = StopPort::session(manager.as_ref(), &target, std::time::Duration::from_secs(1))
            .await
            .expect("session");
        let providers = view
            .selection
            .as_ref()
            .expect("selection")
            .providers
            .clone();
        assert_eq!(
            providers
                .iter()
                .map(|provider| provider.provider_id.as_str())
                .collect::<Vec<_>>(),
            [PROVIDER, OTHER],
            "生产读路径必须下发两组，而不是空数组"
        );
    }

    /// C1 实时切换：桌面从 A 切到 B 的投影帧到达时，缓存仍属于 A；必须在
    /// 发布本帧前刷新 B 的目录，不能把手机已有分组清空等下一次手动 GET。
    #[tokio::test]
    async fn provider_switch_refreshes_catalog_before_publishing_live_frame() {
        const PROVIDER_A: &str = "synthetic-provider-a";
        const PROVIDER_B: &str = "synthetic-provider-b";
        let config = PeerConfig {
            workspaces: vec![workspace_entry(WS_A, Some("ws-a-identity"), "A")],
            tasks: vec![task_row(WS_A, SESSION_A, "hi")],
            conversation_snapshot: Some(selection_snapshot(
                SESSION_A,
                2,
                PROVIDER_A,
                "a-only",
                Some("low"),
                &["low"],
            )),
            model_selection_view: Some(json!({
                "providers": [
                    {"providerId": PROVIDER_A, "models": [
                        {"modelId": "a-only", "config": {"optionSpecs": {"reasoningLevel": {"values": ["low"]}}}}
                    ]},
                    {"providerId": PROVIDER_B, "available": true, "models": [
                        {"modelId": "b-only", "config": {"optionSpecs": {"reasoningLevel": {"values": ["high"]}}}}
                    ]}
                ]
            })),
            ..PeerConfig::default()
        };
        let (manager, peer) = manager_with(config).await;
        let target = manager.bind(&key(SESSION_A)).await.expect("bind");
        let (_, initial) = SelectionPort::load(manager.as_ref(), &target)
            .await
            .expect("initial catalog");
        assert_eq!(initial.providers.len(), 2, "初始目录两组");

        let get_views = || {
            channel_frames(&peer)
                .into_iter()
                .filter(|message| {
                    message.method.as_deref() == Some(MODEL_SELECTION_GET_VIEW_METHOD)
                })
                .count()
        };
        let before = get_views();
        let outcome = push_selection_delta_outcome_on(
            &peer,
            SESSION_A,
            "conv-sub-synthetic-1",
            1,
            2,
            3,
            PROVIDER_B,
            "b-only",
            "high",
        )
        .await;
        assert_eq!(get_views(), before, "收帧路径绝不能同步等待目录 RPC");
        assert_eq!(outcome.catalog_refresh, vec![SESSION_A.to_owned()]);
        let stale = outcome
            .changed
            .iter()
            .find(|view| view.session_id == SESSION_A)
            .expect("切换帧必须发布会话");
        assert!(
            stale
                .selection
                .as_ref()
                .is_some_and(|selection| selection.providers.is_empty()),
            "旧 A 目录不得随 B 投影借出"
        );

        assert!(manager.ensure_selection_catalog(SESSION_A).await);
        let view = manager.session_view(SESSION_A).expect("refreshed view");
        let selection = view.selection.as_ref().expect("selection");
        assert_eq!(selection.provider, PROVIDER_B);
        assert_eq!(selection.model, "b-only");
        assert_eq!(selection.providers.len(), 2, "异步刷新后不得丢分组");
        let b = selection
            .providers
            .iter()
            .find(|provider| provider.provider_id == PROVIDER_B)
            .expect("B 分组");
        assert_eq!(b.models[0].model_id, "b-only");
        assert!(
            !selection
                .providers
                .iter()
                .any(|provider| provider.provider_id == PROVIDER_A
                    && provider
                        .models
                        .iter()
                        .any(|model| model.model_id == "b-only")),
            "A 不得借用 B 的模型"
        );
    }

    /// C1 迟到结果：A→B→C 期间 B 的目录 RPC 迟到，绝不能把 C 的缓存覆盖回 B；
    /// 失败/过期后仍可在当前 revision 重试 C。
    #[tokio::test]
    async fn late_provider_catalog_result_does_not_overwrite_newer_provider() {
        const PROVIDER_A: &str = "synthetic-provider-a";
        const PROVIDER_B: &str = "synthetic-provider-b";
        const PROVIDER_C: &str = "synthetic-provider-c";
        let config = PeerConfig {
            workspaces: vec![workspace_entry(WS_A, Some("ws-a-identity"), "A")],
            tasks: vec![task_row(WS_A, SESSION_A, "hi")],
            conversation_snapshot: Some(selection_snapshot(
                SESSION_A,
                2,
                PROVIDER_A,
                "a-only",
                Some("low"),
                &["low"],
            )),
            model_selection_view: Some(json!({
                "providers": [
                    {"providerId": PROVIDER_A, "models": [
                        {"modelId": "a-only", "config": {"optionSpecs": {"reasoningLevel": {"values": ["low"]}}}}
                    ]},
                    {"providerId": PROVIDER_B, "available": true, "models": [
                        {"modelId": "b-only", "config": {"optionSpecs": {"reasoningLevel": {"values": ["high"]}}}}
                    ]},
                    {"providerId": PROVIDER_C, "available": true, "models": [
                        {"modelId": "c-only", "config": {"optionSpecs": {"reasoningLevel": {"values": ["medium"]}}}}
                    ]}
                ]
            })),
            ..PeerConfig::default()
        };
        let (manager, peer) = manager_with(config).await;
        let target = manager.bind(&key(SESSION_A)).await.expect("bind");
        SelectionPort::load(manager.as_ref(), &target)
            .await
            .expect("initial catalog");
        push_selection_delta_outcome_on(
            &peer,
            SESSION_A,
            "conv-sub-synthetic-1",
            1,
            2,
            3,
            PROVIDER_B,
            "b-only",
            "high",
        )
        .await;

        let gate = peer.hold_next_send();
        let worker = manager.clone();
        let late_b = tokio::spawn(async move { worker.ensure_selection_catalog(SESSION_A).await });
        wait_until(|| peer.stalled(), "B 的目录 RPC 应停在 actor").await;
        let c_outcome = push_selection_delta_outcome_on(
            &peer,
            SESSION_A,
            "conv-sub-synthetic-1",
            2,
            3,
            4,
            PROVIDER_C,
            "c-only",
            "medium",
        )
        .await;
        assert_eq!(c_outcome.catalog_refresh, vec![SESSION_A.to_owned()]);
        gate.add_permits(1);
        assert!(!late_b.await.expect("late B task"), "迟到的 B 结果必须丢弃");

        assert!(manager.ensure_selection_catalog(SESSION_A).await);
        let view = manager.session_view(SESSION_A).expect("C view");
        let selection = view.selection.as_ref().expect("selection");
        assert_eq!(selection.provider, PROVIDER_C);
        assert_eq!(selection.model, "c-only");
        assert_eq!(selection.providers.len(), 3);
        assert!(selection
            .providers
            .iter()
            .find(|provider| provider.provider_id == PROVIDER_C)
            .is_some_and(|provider| provider.models[0].model_id == "c-only"));
    }

    /// 目录读失败必须清尝试位：同一 revision 的第二次调用仍会重试（有界重试的桥侧前提）。
    #[tokio::test]
    async fn failed_catalog_read_clears_attempt_for_same_revision_retry() {
        const PROVIDER: &str = "synthetic-provider";
        let config = PeerConfig {
            workspaces: vec![workspace_entry(WS_A, Some("ws-a-identity"), "A")],
            tasks: vec![task_row(WS_A, SESSION_A, "hi")],
            conversation_snapshot: Some(selection_snapshot(
                SESSION_A,
                2,
                PROVIDER,
                "model-a",
                Some("low"),
                &["low"],
            )),
            model_selection_view: Some(json!({"providers": "not-an-array"})),
            ..PeerConfig::default()
        };
        let (manager, peer) = manager_with(config).await;
        manager.bind(&key(SESSION_A)).await.expect("bind");
        assert!(!manager.ensure_selection_catalog(SESSION_A).await);
        assert!(!manager.ensure_selection_catalog(SESSION_A).await);
        let get_views = channel_frames(&peer)
            .into_iter()
            .filter(|message| message.method.as_deref() == Some(MODEL_SELECTION_GET_VIEW_METHOD))
            .count();
        assert_eq!(get_views, 2, "失败后同 revision 必须允许再试");
    }

    /// 快照扁平 `config.thoughtLevels` 必须经**生产** `BridgeManager::load` 回退到
    /// 当前模型（getView 未宣告该模型档位时）；不是只在纯解析器里成立。
    #[tokio::test]
    async fn snapshot_thought_levels_fallback_works_through_bridge_load() {
        const PROVIDER: &str = "synthetic-provider";
        let config = PeerConfig {
            workspaces: vec![workspace_entry(WS_A, Some("ws-a-identity"), "A")],
            tasks: vec![task_row(WS_A, SESSION_A, "hi")],
            conversation_snapshot: Some(selection_snapshot(
                SESSION_A,
                2,
                PROVIDER,
                "synthetic-model-a",
                Some("high"),
                &["low", "high"],
            )),
            // 当前 provider 目录在，但当前模型没有 optionSpecs：唯一合法来源是快照。
            model_selection_view: Some(json!({
                "providers": [{
                    "providerId": PROVIDER,
                    "models": [{"modelId": "synthetic-model-a"}],
                }]
            })),
            ..PeerConfig::default()
        };
        let (manager, _peer) = manager_with(config).await;
        let target = manager.bind(&key(SESSION_A)).await.expect("bind");
        let (_, selection) = SelectionPort::load(manager.as_ref(), &target)
            .await
            .expect("load");
        let current = selection
            .models
            .iter()
            .find(|choice| choice.model_id == selection.model)
            .expect("current model");
        assert_eq!(
            current.thought_levels,
            vec!["low", "high"],
            "快照扁平档位必须经生产 load 回退到当前模型"
        );
    }

    /// 生效确认必须有**新鲜且 ready** 的精确选择：revision 未前进、模型不等、
    /// 投影 not ready 一律 false；目标换代/绑定不符立即收口。
    #[tokio::test]
    async fn wait_selection_requires_ready_and_exact_match() {
        const PROVIDER: &str = "synthetic-provider";
        const SUB: &str = "conv-sub-synthetic-1";
        let config = PeerConfig {
            workspaces: vec![workspace_entry(WS_A, Some("ws-a-identity"), "A")],
            tasks: vec![task_row(WS_A, SESSION_A, "hi")],
            conversation_snapshot: Some(selection_snapshot(
                SESSION_A,
                2,
                PROVIDER,
                "synthetic-model-a",
                Some("low"),
                &["low", "high"],
            )),
            ..PeerConfig::default()
        };
        let (manager, peer) = manager_with(config).await;
        let target = manager.bind(&key(SESSION_A)).await.expect("bind");
        let baseline = manager
            .session(&target)
            .await
            .expect("session")
            .revision
            .expect("revision");
        assert_eq!(baseline, 2);

        // ① revision 未前进：即便已在目标值也不是「已生效」的新鲜证据。
        assert!(
            !manager
                .wait_selection(
                    &target,
                    PROVIDER,
                    "synthetic-model-a",
                    "low",
                    baseline,
                    Duration::from_millis(40),
                )
                .await
        );

        // ② 等待中 revision 前进 + 三项精确 → true。
        let waiter = {
            let manager = manager.clone();
            let target = target.clone();
            tokio::spawn(async move {
                manager
                    .wait_selection(
                        &target,
                        "synthetic-provider",
                        "synthetic-model-b",
                        "low",
                        baseline,
                        Duration::from_millis(600),
                    )
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        push_selection_delta_on(
            &peer,
            SESSION_A,
            SUB,
            1,
            2,
            3,
            PROVIDER,
            "synthetic-model-b",
            "low",
        )
        .await;
        assert!(waiter.await.expect("waiter task"), "新鲜精确选择必须确认");

        // ③ 模型不等：false（当前已是 model-b）。
        assert!(
            !manager
                .wait_selection(
                    &target,
                    PROVIDER,
                    "synthetic-model-a",
                    "low",
                    baseline,
                    Duration::from_millis(40),
                )
                .await
        );

        // ④ 投影 not ready（revision 已前进且三项精确）：绝不假确认。
        lock(&manager.shared.state)
            .sessions
            .get_mut(SESSION_A)
            .expect("bound session")
            .projection
            .set_ready(false);
        assert!(
            !manager
                .wait_selection(
                    &target,
                    PROVIDER,
                    "synthetic-model-b",
                    "low",
                    baseline,
                    Duration::from_millis(40),
                )
                .await,
            "not ready must never confirm"
        );

        // ⑤ 同 sessionId 但 workspace 绑定不符：立即 false（绝不读兄弟投影）。
        let mut forged = target.clone();
        forged.workspace_key = "ws-b-identity".to_owned();
        assert!(
            !manager
                .wait_selection(
                    &forged,
                    PROVIDER,
                    "synthetic-model-b",
                    "low",
                    baseline,
                    Duration::from_millis(120),
                )
                .await,
            "forged binding must never confirm"
        );
    }
}
