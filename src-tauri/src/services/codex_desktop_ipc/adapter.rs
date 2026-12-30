//! DesktopIpcAdapter：Desktop IPC 控制面门面（connection/owners/mirror/pending 的
//! 单一编排点）。与 `inject/headless` 平行，不共用其 transport/envelope/并发额度。
//!
//! 纪律（计划 Task 6）：
//! * 所有写入在派发前**最后复核**（lease 现行 + pending 现存 + token 有效 + 能力
//!   已验证），响应前读到的过期 lease 不算授权（writer 侧还有 validity 复核兜底）；
//! * start-turn 只带 `conversationId/turnStart{request{threadId,input,text_elements,
//!   clientUserMessageId},context{}}`——不发 model/权限/collaboration 覆盖；
//! * 两类审批各走各的 wire：command → `decision:"accept"|"decline"`；permissions →
//!   回显服务端保存的原 permissions（批准）或 `{}`（拒绝）+ `scope:"turn"`，
//!   绝不混用、绝不接受远端上送的自定义 permissions；
//! * 阻塞问答按原 qid 映射，不能漏答/混入未知 qid；`isOther=false` 禁自由文本；
//!   `isSecret` 的回答不进日志/错误文本（不回显保证）；
//! * 锁纪律：所有互斥锁只在同步临界区持有，不跨 await；
//! * 忙 Thread 留队由 router（Task 7）调度；审批/问答不等普通消息队列。

use super::async_question::AsyncAnswerRoute;
use super::capability::{
    CodexOperation, ContractEvidenceStore, ContractTarget, DesktopContractEvidence,
    DesktopContractReader, EffectiveOperations, ObservedOperationsSource, OperationContext,
    OperationPolicy, ProductionContractReader, CONTRACT_RULE_VERSION,
};
use super::connection::{ConnectionEvent, ConnectionHandle, RpcOutcome, RpcRequest};
use super::mirror::{FormalEchoMatch, ThreadMirror};
use super::owners::{
    bind_lease, declare_following, discover_owner, wait_first_snapshot_rx, FollowingSet,
    OwnerLeaseProof,
};
use super::pending::{parse_request_key, DECISION_ACCEPT, DECISION_CANCEL, DECISION_DECLINE};
use super::probe::runner::{ProbeOutcome, ProbeRunner, ProbeStage};
use super::probe::schema_probe::{SchemaEvidence, SchemaProbeOutcome};
use super::probe::{ProbeLedger, CAP_SCHEMA, CAP_SEND, CAP_STATE};
use super::profile::ProtocolProfile;
use super::types::{
    CapabilitySet, ContentState, ControlAvailability, Delivery, MessagesPage, MessagesPageStatus,
    OwnerLease, PendingAction, PendingKind, PendingView, ProbeStatus, ProtocolError, ThreadKey,
    ThreadProjection,
};
use crate::services::codex_question_skip::live::{
    owner_lease_encoding, Claim, ClaimKind, ClaimsLayer, ClaimsScope, ClaimsUpdate, LiveRefusal,
    QuestionSkipLive, SourceObservation,
};
use crate::services::codex_question_skip::source::{build_source_snapshot, SourceStamp};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::{broadcast, Mutex};

/// 终审 F4：写边界守卫闭包形状（action_id + 是否依赖兼容授权 → 判定）。
pub type WriteGuardFn =
    Arc<dyn Fn(&str, bool) -> crate::services::codex_control::WriteGuardVerdict + Send + Sync>;

/// 连接工厂（生产：endpoint 解析 + transport；测试：注入 ScriptedPeer 的 io）。
///
/// R3（2026-10-17 审计）：连接必须绑定 endpoint 身份（build 门）——[`Connector::connect_endpoint`]
/// 返回 `(io, endpoint)`，adapter 每次连接按 endpoint 重算 profile；旧式只产 io 的
/// 实现走 [`Connector::connect`]（无 endpoint → closed profile，A 写全关）。
/// 两个方法互为缺省委托：实现者必须至少覆盖其一，否则运行时无限递归。
pub trait Connector: Send + Sync {
    /// 连接并携带 endpoint 身份（platform/build 来源；R3 每次连接重算能力的依据）。
    #[allow(clippy::type_complexity)]
    fn connect_endpoint(
        &self,
    ) -> Pin<
        Box<
            dyn std::future::Future<
                    Output = Result<
                        (super::transport::BoxIo, super::transport::DesktopEndpoint),
                        ProtocolError,
                    >,
                > + Send
                + '_,
        >,
    > {
        Box::pin(async move {
            let io = self.connect().await?;
            // 旧式实现不暴露 endpoint：按无 endpoint 处理（closed profile，只读仍可）
            let endpoint = super::transport::DesktopEndpoint {
                platform: std::env::consts::OS.to_string(),
                path: String::new(),
                build: None,
            };
            Ok((io, endpoint))
        })
    }

    /// 兼容旧形态：仅连接（缺省委托 `connect_endpoint`，丢弃 endpoint）。
    fn connect(
        &self,
    ) -> Pin<
        Box<
            dyn std::future::Future<Output = Result<super::transport::BoxIo, ProtocolError>>
                + Send
                + '_,
        >,
    > {
        Box::pin(async move { Ok(self.connect_endpoint().await?.0) })
    }
}

/// 生产连接器：resolve endpoint → transport::connect（endpoint 身份不丢弃，R3）。
pub struct ProductionConnector {
    pub resolver: Arc<dyn super::transport::EndpointResolver>,
}

impl Connector for ProductionConnector {
    fn connect_endpoint(
        &self,
    ) -> Pin<
        Box<
            dyn std::future::Future<
                    Output = Result<
                        (super::transport::BoxIo, super::transport::DesktopEndpoint),
                        ProtocolError,
                    >,
                > + Send
                + '_,
        >,
    > {
        Box::pin(async move {
            let endpoint: super::transport::DesktopEndpoint = self.resolver.resolve()?;
            let io = super::transport::connect(&endpoint).await?;
            Ok((io, endpoint))
        })
    }
}

/// 交互提交互斥条目（R4 + 2026-10-17 复审 C3）：`Dispatching` = 已派发待回执；
/// `BlockedUnknown` = 未知投递——同 (thread, request_key) 不得借新 actionId 再发。
/// **屏障按完整上下文分代**：`token` 记录 Unknown 提交所用的 contextToken——该
/// pending 消失或重现换 token（服务端新世界）即由状态应用驱动清理，旧 Unknown
/// 不再挡新卡；旧 token 本身仍被 pending 投影器拒绝。
#[derive(Debug, Clone)]
struct InflightEntry {
    state: InflightState,
    /// BlockedUnknown 时的提交上下文 token（Dispatching 为 None）
    token: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InflightState {
    Dispatching,
    BlockedUnknown,
}

/// #172：当前「尚无证据」档 build 的探测目标（键含 `cli_id`，算一次即缓存）。
#[derive(Debug, Clone, PartialEq, Eq)]
struct ProbeTarget {
    /// 目标所属连接代际；同 build 重连也必须隔离异步指纹回填。
    epoch: u64,
    platform: String,
    build: String,
    /// 账本主键（`platform|build|cli_id|epoch`）；`None` = 尚未计算（算 `cli_id` 可能
    /// 要跑一次 `codex.exe --version`，只在真正探测时按需算，不拖慢连接路径）。
    key: Option<String>,
}

/// 投影仅消费版本匹配的内存结论；在途加载不持有应用锁。
#[derive(Default)]
struct ProbeStatusCache {
    version: u64,
    value: Option<(u64, String, ProbeStatus)>,
    loading: bool,
}

/// S1：官方 schema 证据槽（连接代际, 绑定目标, 决策词证据, 取证时间）。
type SchemaEvidenceSlot = (u64, Option<ProbeTarget>, SchemaEvidence, i64);

/// T02：逐操作契约证据槽（连接代际, 绑定目标, 证据）。
type ContractEvidenceSlot = (u64, Option<ProbeTarget>, DesktopContractEvidence);

/// #172：debug 专用强制开关（`TUVIS_CODEX_IPC_FORCE_UNVERIFIED=1`）——把**已验证**
/// build 也压到「尚无证据」档，好在真机上跑探测分支（本机 4894 已 shipped，否则永远
/// 走不到未知 build 的路径）。**release 构建恒 false**：`cfg!(debug_assertions)` 是
/// 编译期常量，发行包里这条分支被消掉，用户无法借此关掉能力门。
fn force_unverified() -> bool {
    cfg!(debug_assertions)
        && std::env::var("TUVIS_CODEX_IPC_FORCE_UNVERIFIED")
            .map(|v| v.trim() == "1")
            .unwrap_or(false)
}

/// H02：设备有效性只读源（生产 = 配对表；interrupt 写边界许可使用）。
/// N01：当前包内容身份——与**目标代际**绑定；换代后旧 SHA 不得再代表当前包。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageIdentity {
    pub epoch: u64,
    pub probe_key: String,
    pub sha256: String,
}

/// C03：一次**已落账**的包内容 SHA 核验（按连接代际 + stat 指纹键控）。
///
/// 帧路径用 `(len, mtime)` 快筛是**必要非充分**条件（同 len/保留 mtime 的内容
/// 替换可绕过）；本缓存记录「该代际、该 stat 形态下实际哈希出的内容 SHA」——
/// 展示沿用只有在它等于被识别记录的 SHA 时才可当作已确认身份。每代际最多一次
/// 整包哈希（帧路径零重读）。
#[derive(Debug, Clone, PartialEq, Eq)]
struct PackageShaVerification {
    epoch: u64,
    fingerprint: (u64, i64),
    /// 当前包内容哈希；`None` = 哈希失败（stat 成功但读不了）——按「未通过」
    /// 处理且不再自动重试（诚实保守，换代即失效）。
    sha256: Option<String>,
}

pub type DeviceValidSource = std::sync::Arc<dyn Fn(&str) -> bool + Send + Sync>;

#[cfg(test)]
#[derive(Default)]
struct TransitionTestProbe {
    subscribed: std::sync::atomic::AtomicBool,
    processed: std::sync::atomic::AtomicUsize,
    lagged: std::sync::atomic::AtomicBool,
}
/// Task5：答题伴随入参（crate 内）——「仅本题先发」消费结果 + 租约 keepalive
/// 钩子成组传递（避免伴随入口在语义参数列上继续加参）。钩子经私有载体（Task7
/// `FrameWriteContext`：interaction 钩子 + 调度准入标记）带进
/// RpcRequest/FrameCmd（真实答题 Frame 未离开 writer 前串行租约不释放）；
/// `None` = 无租约路径，行为与升级前逐字一致。
pub(crate) struct AnswerDispatchContext {
    pub(crate) route: AsyncAnswerRoute,
    pub(crate) bypass_paused_queue: bool,
    pub(crate) write_context: Option<super::types::FrameWriteContext>,
}

/// A2.2/T8：版本化内存事实条目（队列暂停）。`version` 在值变化时单调递增，
/// 晚到的后台装载按版本与目标身份安装，不覆盖更新事实。
struct PauseFact {
    version: u64,
    paused: Option<bool>,
}

struct AdapterInner {
    #[cfg(test)]
    transition_test_probe: TransitionTestProbe,
    #[cfg(test)]
    cleanup_gate: std::sync::Mutex<
        Option<(
            tokio::sync::oneshot::Sender<()>,
            tokio::sync::oneshot::Receiver<()>,
        )>,
    >,
    connector: Arc<dyn Connector>,
    /// 当前连接的 profile（R3：动态）。初始为构造入参（首个连接前的基线）；
    /// 每次连接按 endpoint build 重算（登记 build → 证据档；未知 build → 兼容
    /// 发送档；空 build/无 endpoint → `closed()`）。
    /// 同步短临界区读写，绝不跨 await 持有、不与其他锁嵌套。
    profile: std::sync::Mutex<ProtocolProfile>,
    /// S2 复核后正名（原 `build_send_verified`）：**当前连接档位的 send 能力位快照**。
    /// `None` = 本进程内还没成功建连过；`Some(bit)` = 最近一次成功 resolve 的档位的
    /// `capabilities.send`（shipped 证据档 = 真证据；未知 build 的兼容档 = 「可尝试」
    /// 档位，**不等于已取证**）。
    ///
    /// 为什么要与 [`profile`] 分开记：连接失败会把 profile 回落 `closed()`（R3 的
    /// 「Desktop 缺席」诚实缺省），此时能力位不再回答「这台 build 的档位带不带写」。
    /// 旧注释「兼容档 send 开 = 按『已验证』记 true（headless 兜底口径不变）」的
    /// 依托——Desktop 自动 headless 兜底臂——已随 S2 删除（设计 §1.4/§4.1），本标志
    /// 不再表达「已验证」；现消费者只有两个：①「未知 build 可尝试发送」判据
    /// （`send_gate_static` / 派发侧 compat 门，`!snapshot` = 未取证可尝试）；
    /// ②判死档下区分「已取证 build 瞬时断链」与「从未取证」（前者给
    /// `capability_unavailable`，后者 `capability_unverified`）。
    profile_send_capable: std::sync::Mutex<Option<bool>>,
    /// Gate A #2：**最近一次成功建连（或装配期 resolve）的证据档**。与
    /// [`profile_send_capable`] 同点写入、同样不看连接存活——断链把 profile 回落
    /// `closed()` 是「Desktop 缺席」的诚实投影，但**「已取证」是持久事实**，DTO 的
    /// shipped 判定读这里而不是当前 profile（否则 shipped build 的
    /// `evidenced.{state,send}` 随链路抖动翻转，违反 S1 登记契约）。
    last_resolved_evidence: std::sync::Mutex<Option<super::profile::EvidenceLevel>>,
    /// #172：只读探测单飞器（同一 `probe_key` 同刻只有一条探测在飞）。
    probe: Arc<ProbeRunner>,
    /// #172：探测账本（remote 层注入 `DeviceStore` 实现；`None` = 不查不写账本，
    /// 仍可探测——测试与「账本不可用」降级路径）。
    probe_ledger: std::sync::Mutex<Option<Arc<dyn ProbeLedger>>>,
    /// #172：当前「**尚无证据**」档 build 的探测目标（shipped build → `None`；
    /// 连接失败回落 closed 时保留原目标，便于重连后复用同一键）。
    probe_target: std::sync::Mutex<Option<ProbeTarget>>,
    /// #172/T8 测试缝：固定账本键（生产恒 `None` → 真实计算；测试避免 spawn
    /// 本机 `codex.exe --version` 取 `cli_id`）。
    probe_key_override: std::sync::Mutex<Option<String>>,
    /// A2.3/T8：探测键解析换代号——每次 `resolve_probe_key_with` 发号一次，
    /// 只有「仍是最新发出」的解析允许回填 target 键，挂起中的旧解析不得覆盖
    /// 已完成的更新解析（同代旧 cli-a 晚到不得替换 cli-b）。
    probe_key_generation: std::sync::atomic::AtomicU64,
    /// A2.2/T8：队列暂停**版本化内存事实**（投影/盖章消费面只读内存；事实源
    /// DB 读全部在镜像临界区外的刷新点完成）。`paused: None` = 未装载。
    pause_facts: std::sync::Mutex<HashMap<String, PauseFact>>,
    /// 终审 Blocker 1：暂停事实后台刷新去重（thread_id）。
    pause_fact_kick: std::sync::Mutex<std::collections::HashSet<String>>,
    /// 终审 Blocker 1：适配事实后台刷新在飞去重。
    adapt_fact_kick: std::sync::atomic::AtomicBool,
    /// A2.2/T8：自动适配**生效值**内存事实（`None` = 未装载 → 缺省开）。
    /// 活值门闭包（可能读设置 DB）不再被镜像临界区内的 caps/policy 求值调用。
    adapt_fact: std::sync::Mutex<(u64, Option<bool>)>,
    /// A2/M4：自动适配事实的读取世代（读取前登记、安装时核对——迟到读不覆盖新读）。
    adapt_fact_reads: std::sync::Mutex<u64>,
    /// A2/M4：暂停事实的读取世代（同上，按 thread_id）。
    pause_fact_reads: std::sync::Mutex<HashMap<String, u64>>,
    /// A2.2/T8：投影路径 hints 冷载的在飞去重（thread_id 集合）。
    interaction_hint_kicks: std::sync::Mutex<std::collections::HashSet<String>>,
    /// A3.1/T9：单写 worker 入队口。终审 Blocker 3：改 `Mutex<Option<Sender>>`——
    /// 停机时 take 并 drop（worker 的 recv 收到 None 从而退出），恢复时重建
    /// 通道与 worker（OnceLock 无法 take，会导致 resume 后任务无 worker 消费）。
    hint_write_jobs:
        std::sync::Mutex<Option<tokio::sync::mpsc::UnboundedSender<AuthorizedHintObservation>>>,
    /// A6 终审 B3：worker 句柄（停机时有界等待；**共享槽**——等待期间取走
    /// 会丢失监督，改由后台回收者持有并在完成时清位）。
    hint_write_worker: Arc<std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>>,
    /// 终审 Blocker 2：worker 运行代次——stop/start/入队/回收全部以代次仲裁：
    /// 旧代次的回收者不得清新代次句柄；旧代次 worker 不得继续消费新通道。
    hint_write_epoch: Arc<std::sync::atomic::AtomicU64>,
    /// A6 终审 B3：worker 准入开关——停机时置 false 并唤醒接收端，空闲 worker
    /// 得以退出（Inner 自身持 sender，光靠弱引用无法让空闲 recv 返回）。
    hint_write_open: Arc<std::sync::atomic::AtomicBool>,
    /// A3.1/T9：真实写失败监督面（最近一次分类记录；诊断与测试读取）。
    hint_write_supervision: Arc<std::sync::Mutex<Option<HintWriteSupervision>>>,
    /// #172：探测预算（生产 = P1/P2/P3 2/3/3s；测试可收紧，免得真等 8s）。
    probe_budget: std::sync::Mutex<super::probe::runner::ProbeBudget>,
    conn: Mutex<Option<ConnectionHandle>>,
    /// follow 互斥（C2）：settle 对账与派发路径可能并发 ensure 同一 thread——
    /// 冷启动竞跑会产生重复 discovery/绑定（lease 翻代）。持锁串行化 follow 段；
    /// 后到者在锁内重查新鲜镜像即短路。
    ensure_lock: tokio::sync::Mutex<()>,
    owners: Mutex<OwnerRegistry>,
    mirrors: Mutex<HashMap<ThreadKey, ThreadMirror>>,
    auto_relay_mirror_changes: tokio::sync::watch::Sender<u64>,
    /// Source/live 门禁共享事实（本批装配：hub 用同一份 `Arc<QuestionSkipLive>`
    /// 注入 adapter 与 ActionStore；未装配 = 所有权威事实 Unknown → 全部保守拒绝，
    /// 已知且健康的真实镜像必须存在正向路径，见 freeze 出口）。
    question_skip_live: std::sync::OnceLock<Arc<QuestionSkipLive>>,
    question_display: std::sync::OnceLock<
        Arc<crate::services::codex_question_skip::display::QuestionDisplayStore>,
    >,
    /// C4：全体镜像字节账本（生产 64MiB；所有镜像共用一份）
    mirror_ledger: Arc<std::sync::Mutex<super::mirror::MirrorLedger>>,
    answer_validity: Arc<super::answer_validity::AnswerValidityLedger>,
    followings: Mutex<FollowingSet>,
    remote_write_generation: Arc<super::observation::RemoteWriteGeneration>,
    /// 与解除屏障 SQLite 落账共享的串行化锁（`tokio::sync::Mutex`）：
    /// 所有实时状态变更（`mirror.apply`、失效、`epoch` 换代、`conn` 置位关闭、owner 失效/重绑/释放、写权限撤销）
    /// 均在**实际修改状态之前**取得该锁；解除提交仅在 `spawn_blocking` 线程经 `blocking_lock`
    /// 持锁核验并 `tx.commit()`。锁序：`permit_gate -> DeviceStore -> final_gate_sync -> (conn / mirrors -> owners)`。
    /// 绝不在此锁内读取设置库、绝不反向获取 `permit_gate` 或 `DeviceStore`。
    final_gate_sync: Arc<tokio::sync::Mutex<()>>,
    #[cfg(all(test, windows, feature = "codex-ordinary-native"))]
    stop239_resume_commit_gate_hook: std::sync::Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,

    /// 静态写门版本：每次 `set_profile`、`set_auto_adapt_gate` 或 `adapt_fact` 变化/清空递增。
    static_gate_version: AtomicU64,
    estimate_pins: std::sync::atomic::AtomicUsize,
    connection_lifecycle: tokio::sync::Mutex<()>,
    #[cfg(all(test, feature = "codex-native-queue-core"))]
    stop_cleanup_gate: std::sync::Mutex<Option<StopCleanupGate>>,
    release_follow_gate: std::sync::Mutex<Option<Arc<tokio::sync::Notify>>>,
    release_follow_reached: AtomicBool,
    body_events: std::sync::Mutex<Option<super::observation::BodyEventSender>>,
    body_generation: AtomicU64,
    body_trackers:
        std::sync::Mutex<HashMap<ThreadKey, (u64, u64, u64, super::observation::BodyPatchTracker)>>,
    /// (thread_id, request_key) → 提交互斥（R4；独立短锁，不与 mirrors/owners 嵌套）。
    inflight: Mutex<HashMap<(String, String), InflightEntry>>,
    /// 只读 hydrate（load-complete-history）状态机（2026-10-18 形态适配，替代旧
    /// 「曾请求」HashSet）：per-thread 记 owner 世代 / 已试次数 / 在飞——在飞去重、
    /// 失败有界重试（不是「曾请求即永久锁死」）、换代即重置（旧世代回执不污染）。
    history_hydrations: Mutex<HashMap<ThreadKey, Hydration>>,
    /// 事件转发任务单飞标志（每 adapter 生命周期至多一个 forward_events）。
    forward_alive: AtomicBool,
    /// 重连恢复循环单飞标志（R2.5）。
    recovering: AtomicBool,
    /// 同 socket 恢复的工作队列与消费者资格（第四轮复审 B2 结构化）：pending 与
    /// running 同锁——「取空待办」与「释放消费者资格」在**同一临界区**完成，
    /// 退出判定与并发入队之间不存在窗口。
    recovery_queue: std::sync::Mutex<RecoveryQueue>,
    /// shutdown 信号（恢复循环/重拉循环的退出条件）。
    stopping: AtomicBool,
    /// C3 测试缝：respond 两阶段间的可注入等待（生产恒 None → 零开销直通）；
    /// 回归测试用它固定「阶段 1 读镜像之后、阶段 3 取 lease 之前」的 owner 换代。
    interphase_gate: std::sync::Mutex<Option<Arc<tokio::sync::Notify>>>,
    /// 终审 R2：写右判定（生产 = remote 层注入；每次新连接 spawn 后转发给连接）。
    write_right_check:
        std::sync::Mutex<Option<crate::services::codex_control::WriteGuardVerdictChecker>>,
    /// 复审 R-T1：取得首次写出权的 claim（生产 = remote 层注入的两态 CAS；
    /// 每次新连接 spawn 后转发给连接——最终判定之后、write_all 之前执行）。
    write_right_claim: std::sync::Mutex<Option<crate::services::codex_control::WriteRightClaim>>,
    /// 复审 R-T4：队列暂停事实源（生产 = remote 层注入：读 `codex_queue_pause`
    /// 是否有任意行；读失败按 true 保守——与发送门同口径）。`None` = false
    ///（未装配，如纯 adapter 单测）。镜像层不知道账本，投影由 adapter 盖章。
    /// 锁纪律：std::Mutex 短临界区取 Arc 后即释锁再调用（闭包内自取 DB 锁，
    /// 与 write_right_check 同款；盖章点均在镜像锁之外）。
    queue_pause_source: std::sync::Mutex<Option<QueuePauseSource>>,
    /// 复审 round 4（V1）：`republish_thread_projection` 已发布过的 queuePaused 值
    ///（按 ThreadKey）。**按实际状态变化发布**——暂停事实不变时（调度循环消费自身
    /// 通知 / 周期对账反复结算），重发布被抑制：旧实现每次 settle 只要读到暂停还在
    /// 就无条件重发布，`publish_event` 每次分配新 local_seq，scheduler 收到自己的
    /// 投影再次结算再发布——无外部输入的调度自激循环（CPU/DB/SSE 持续空转，去重
    /// 挡不住递增序号）。std::Mutex 短临界区（不跨 await），与 queue_pause_source
    /// 同款锁纪律。复审 round 6（Q1-W1 收口）：该锁同时是「去重判定 + CAS 预留 +
    /// 登记」原子段（`pause_publish_grant_display`）的临界区——tracker 与发布资格的取得
    /// 同步可见，并发去重不再漏看待提交值。复审 round 7（Q1）：判定基准改为临界区
    /// 内重读的暂停事实（发布头/先前观察都不证明事实未变），登记与广播同用重读值。
    pause_published: std::sync::Mutex<HashMap<ThreadKey, bool>>,
    /// 第四轮复审 B3 测试缝：follow 的 bind 与 declare 之间的可注入等待
    /// （生产恒 None → 零开销直通）；回归固定「bind/declare 间卸载」交错。
    follow_gate: std::sync::Mutex<Option<Arc<tokio::sync::Notify>>>,
    /// B3 测试缝探针：任务已到达 follow gate。
    follow_gate_reached: AtomicBool,
    /// 终审 F4 测试缝：写边界守卫调用**前**的可注入等待（生产恒 None 直通）；
    /// 回归固定「守卫判定前插入人工继续」的交错。
    write_guard_gate: std::sync::Mutex<Option<Arc<tokio::sync::Notify>>>,
    /// 终审 F4 测试缝探针：任务已到达 write guard（供测试轮询替代固定睡眠）。
    write_guard_reached: AtomicBool,
    /// 夹具缝（N03 首写截止后的窗口解耦）：`true` 时本次派发**不携带**
    /// `first_write_deadline`（writer 不再在首字节前按收尾预算强零投递）。
    ///
    /// 仅用于制造「Router 已结算、FrameCmd 仍停在被控 poll_write」的测试窗口：
    /// N03 起 `FrameCmd.first_write_deadline` 与 router 的收尾预算（wrap）是**同一
    /// 绝对时刻**（都来自 `RpcRequest.deadline`），到点 writer 会与结算同时收尾，
    /// 该窗口在生产语义下不存在。启用本缝后 RPC 等待上界退化为
    /// `ConnTuning::rpc_timeout`（连接层取 min(rpc_timeout, deadline)，deadline=None），
    /// 夹具据此可让结算先行、帧仍在写。
    ///
    /// **仅 debug 构建存在（2026-12-04 T04 技术裁决）**：可改变异步截止的开关不得
    /// 随 release 产物发布；集成测试按 dev profile 编译，仍可使用。
    #[cfg(debug_assertions)]
    suppress_frame_first_write_deadline: AtomicBool,
    /// #172/T7：官方 schema 证据（未知 build 的审批决策词来源；`None` = 尚未取证）。
    /// 有它就能在「无真机审批证据」的 build 上安全开放 `accept` + `cancel`。
    /// S1：四元组含 `evidenced_at`（取证时间进 DTO；持久副本见探测账本的
    /// `codex_ipc_schema_evidence` 表——重启由 [`Self::ensure_schema_evidence`] 先装回）。
    schema_evidence: std::sync::Mutex<Option<SchemaEvidenceSlot>>,
    /// #172/T7-R4：schema 探针对完整指纹与连接代际**各跑一次**的单飞标志（结论为 `Unknown` 时也不重跑：
    /// 探针失败即「未知」，重跑只会再拿同一个 `Unknown`；账本行已记 `inconclusive`
    /// + 退避窗口，跨重启的复用由账本负责）。
    schema_probe_ran: tokio::sync::Mutex<Option<(u64, String)>>,
    /// #172/T7-R4 测试缝：注入 schema 探针结论（生产恒 `None` → 真跑 CLI；
    /// 测试注入后**绝不 spawn 真实 codex.exe**）。
    schema_probe_override: std::sync::Mutex<Option<SchemaProbeOutcome>>,
    /// 终审 F2 测试缝：身份最终检查**通过后、安装前**被调用的同步闭包（生产恒
    /// `None` 直通）。用于定序回归——在此窗口强制换代/换指纹，验证安装是否仍受
    /// 取证时捕获的身份约束（旧代际结论不得落新身份）。
    schema_install_gate: std::sync::Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    /// 复审 round 3（T3）测试缝 ×3：取快照定序窗（生产恒 `None` 直通）。
    ///
    /// * `projection_presnapshot_gate`：`projection()` 镜像锁临界区**之前**——
    ///   旧代码在此前已锁外读 caps/policy；窗口内「设置/证据翻转 + 真实重发布」
    ///   可整体越过本任务（重发布会推进投影序号），随后本任务以旧内容进临界区
    ///   盖不晚于该事件的序号——内容与序号不一致，真新策略可被吞。
    /// * `projection_sealed_gate`：临界区**之后、返回前**——旧代码在此后还有
    ///   「锁外用最新序号无条件重盖章」（复审 T3 主缺陷）。
    /// * `fresh_snapshot_gate`：`fresh_projection` 旧代码的 caps 锁外先读窗口
    ///   （读后、镜像锁前）。
    ///
    /// 三缝均为 `Arc<dyn Fn>`：runner **先取出、释放缝锁、后调用**——缝回调里若
    /// 再入任何取快照路径（如触发重发布），不得被缝自身的锁挡住（Box+持锁调用
    /// 会自锁死）。
    projection_presnapshot_gate: std::sync::Mutex<Option<std::sync::Arc<dyn Fn() + Send + Sync>>>,
    projection_sealed_gate: std::sync::Mutex<Option<std::sync::Arc<dyn Fn() + Send + Sync>>>,
    fresh_snapshot_gate: std::sync::Mutex<Option<std::sync::Arc<dyn Fn() + Send + Sync>>>,
    /// 复审 round 4（V3）测试缝，round 5（W1）后置：重发布路径「检查（refresh）
    /// 已通过、最终发布序号尚未取得」的定序窗（生产恒 `None` 直通）。T3 三缝只停
    /// **取快照**；本缝停**发布**——窗内完成「设置关闭 + 新禁用策略发布」后放行，
    /// 验证迟到旧 payload 不得靠发布点重新分配的更大序号覆盖新状态。`Arc<dyn Fn>`
    /// 同款纪律：runner 先取出、释放缝锁、后调用（缝回调内再入重发布不得被缝自身
    /// 锁挡死）。
    republish_publish_gate: std::sync::Mutex<Option<std::sync::Arc<dyn Fn() + Send + Sync>>>,
    /// 复审 round 5（W1/V3 收口）测试缝：普通 state-changed 发布「镜像锁已释放、
    /// `cleanup_inflight_for().await` 等待完成、发布序号尚未取得」的定序窗（生产
    /// 恒 `None` 直通）。复审原文指认的生产异步路径：fresh payload 已生成 → 释放
    /// 镜像锁 → 等待窗内「关闭设置 + 新禁用策略发布」整体完成 → 旧 payload 照旧
    /// 发布取得更大序号。`Arc<dyn Fn>` 同款纪律（runner 先取锁、后调用）。
    state_publish_gate: std::sync::Mutex<Option<std::sync::Arc<dyn Fn() + Send + Sync>>>,
    /// 复审 round 6（Q1）测试缝：四条直接发布路径（state-changed / publish_
    /// projection / client-status-changed / mark-all-stale）「caps 已锁外读取、
    /// 尚未取得镜像锁」的观察边界窗（生产恒 `None` 直通）。参数 = 路径标签，
    /// 测试按标签只停被测路径。窗内「关闭设置 + 新禁用策略发布」整体完成后放行：
    /// 旧代码以锁外旧 caps 生成的 payload 照旧盖章/预留发布，availability 回翻；
    /// 修复后 caps 与盖章同一临界区，放行后读取即新禁用状态。
    caps_observe_gate: std::sync::Mutex<Option<CapsObserveGate>>,
    /// 复审 round 6（Q1-W1 收口）测试缝：暂停 tracker「发布资格已预留（CAS 成功）、
    /// tracker 尚未登记」的并发窗（生产恒 `None` 直通）。窗内插一条真实 resume：
    /// 旧代码去重读到旧 tracker 值误抑制恢复通知，旧暂停值随后照旧提交广播，真实
    /// 暂停反被去重吞掉；修复后预留与登记同一临界区，窗内 resume 读到待发布值照常
    /// 发布恢复事实，后续第三次真实变化仍可通知。
    pause_reserve_gate: std::sync::Mutex<Option<std::sync::Arc<dyn Fn() + Send + Sync>>>,
    /// 复审 round 7（Q1）测试缝：暂停重发布「投影观察与 refresh 全部完成、去重
    /// 判定 grant 尚未进入」的定序窗（生产恒 None 直通）。窗内可整体完成一次同值
    /// 恢复（真实 resume 清行 + 其 republish 收敛），验证放行后的 grant 不以缝前
    /// 旧观察提交暂停事实。`Arc<dyn Fn>` 同款纪律：runner 先取出、释放缝锁、后调用。
    pause_observe_gate: std::sync::Mutex<Option<std::sync::Arc<dyn Fn() + Send + Sync>>>,
    /// #172/T9a：探测只读事实的**缓存**（账本 `state` 行的结论）。
    ///
    /// 为什么要缓存：投影在每次状态变化时都会重建（多处发布点），每次都查账本
    /// 会把 SQLite 读放大成热路径负担。账本 `state` 行的**唯一写者**是本 adapter
    /// 的 [`DesktopIpcAdapter::ensure_read_evidence`]（remote 层只写 `send` 行），
    /// 故在写点与 build 目标变更点失效即可保持准确。
    probe_status_cache: std::sync::Mutex<ProbeStatusCache>,
    /// S1：**自动适配门**（新设置「自动适配」的生效值来源；生产 = remote 层注入的
    /// settings 读取闭包，缺省开）。`None` = 未注入 → 恒开（适配器单测不依赖 DB）。
    /// 契约：只读查询、必须快（投影热路径会调）、**活值**（开关翻转即刻生效）。
    auto_adapt_gate: std::sync::Mutex<Option<Arc<dyn Fn() -> bool + Send + Sync>>>,
    /// 终审 F4：**写边界守卫**（mutation 专用）——生产 = remote 层注入（撤销标记
    /// 读取 + 兼容许可活值重读）；`None` = 恒放行（适配器单测不依赖 DB）。
    /// 契约：只读、必须快、在 dispatch 进入连接 writer 队列**之前**调用（该点与
    /// 写帧之间只剩 conn 锁与 mpsc 入队——已是可达的最晚判定点）。
    /// 第二参 = 本次写出**依赖兼容授权**（compat 尝试 ∨ 档位 send 能力来自兼容档
    /// 而非已验证证据）——活门收回时这两类写出都必须拒绝。
    write_guard: std::sync::Mutex<Option<WriteGuardFn>>,
    /// T02：**契约证据槽**（连接代际, 绑定目标, 证据）——只由
    /// [`Self::install_contract_evidence`] 在身份守卫下写入。
    contract_evidence: std::sync::Mutex<Option<ContractEvidenceSlot>>,
    /// R07：最近一次**已完成识别**的展示记录（同一完整目标的 support 结论 +
    /// 能力身份）。真实重连换代让 [`Self::contract_evidence`] 槽失配时，投影的
    /// `support` 与 `capability_identity` 沿用本记录（**纯展示**，不进授权）；
    /// 重新识别完成即覆盖；目标身份变化时因比对失败而不沿用。
    display_support: std::sync::Mutex<Option<super::capability::DisplaySupport>>,
    /// C03：最近一次落账的包内容 SHA 核验（单槽：只服务**当前代际 + 当前 stat**，
    /// 键不匹配即视同未核验）。展示沿用前必须命中且等于记录 SHA。
    package_sha_verify: std::sync::Mutex<Option<PackageShaVerification>>,
    /// C03：在飞核验标记 `(epoch, fingerprint)`——防投影热路径每帧重复触发整包
    /// 哈希；落账时清除。
    package_sha_verify_inflight: std::sync::Mutex<Option<(u64, (u64, i64))>>,
    /// C03：继承窗内自动触发后台核验（生产恒开；测试可关掉后手动驱动
    /// [`Self::verify_package_sha_now`] 取确定性）。
    package_sha_auto_verify: AtomicBool,
    /// T02：契约证据的**读取器**（生产 = 真实包只读解析；测试注入受控 reader，
    /// 绝不扫描/连接本机 App）。
    contract_reader: std::sync::Mutex<Option<Arc<dyn DesktopContractReader>>>,
    /// T02：契约证据的持久存储（生产 = DB DAO；测试注入内存实现）。
    contract_store: std::sync::Mutex<Option<Arc<dyn ContractEvidenceStore>>>,
    /// T02：**契约识别单飞**（`tokio::sync::Mutex`：任务取消即释放，等待者随后
    /// 重试；不在取消后留下"已识别"假记录）。
    contract_inflight: tokio::sync::Mutex<()>,
    /// T02：本代际 + 指纹已尝试识别的标记（失败/成功都记；成功由证据槽表达，
    /// 失败由 [`Self::contract_failure`] 表达）——避免每次投影热路径重读安装包。
    contract_attempted: std::sync::Mutex<Option<(u64, String)>>,
    /// T02：最近一次契约识别失败（阶段 + 错误码；与成功证据分离，暂时失败不抹成功）。
    contract_failure: std::sync::Mutex<Option<(u64, String, String)>>,
    /// T02：契约安装定序缝（测试用：读取返回后、身份守卫安装前；生产恒 None）。
    contract_install_gate: std::sync::Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    /// T02：目标解析测试缝（生产恒 None → 走官方运行包定位）。
    contract_target_override: std::sync::Mutex<Option<ContractTarget>>,
    /// T02：本机真实成功证据来源（生产由 remote 层注入；缺省 = 无成功证据）。
    observed_operations: std::sync::Mutex<Option<Arc<dyn ObservedOperationsSource>>>,
    /// T03：异步题持久提示的存储（生产 = DB DAO；缺省 = 无提示）。
    interaction_hint_store:
        std::sync::Mutex<Option<Arc<dyn super::async_question::InteractionHintStore>>>,
    /// R01：**交互资格事实快照**（投影临界区内同步写入；claim 在同一把资格闸下
    /// 读取）。只含判定所需的标量/键，不含正文。
    interaction_facts: std::sync::Mutex<HashMap<ThreadKey, InteractionFacts>>,
    /// J01：账本动作的完整组绑定（action_id → 来源/成员）。
    group_bindings: std::sync::Mutex<HashMap<String, GroupBinding>>,
    /// H02：设备有效性只读源（生产 = 配对表；interrupt 写边界许可使用）。
    device_valid_source: std::sync::Mutex<Option<DeviceValidSource>>,
    /// H01：当前已识别包的**内容 SHA**（成功证据的完整身份之一）。
    package_sha: std::sync::Mutex<Option<PackageIdentity>>,
    /// H01 测试缝：覆盖包 SHA（生产恒 None → 取已识别证据的 SHA）。
    package_sha_override: std::sync::Mutex<Option<String>>,
    /// H02 测试缝：写边界资格复核的会合点（生产恒 None——闭包不阻塞）。
    recheck_barrier: std::sync::Mutex<Option<Arc<std::sync::Barrier>>>,
    recheck_reached: std::sync::atomic::AtomicBool,
    /// R01：资格闸——投影写事实与首次写出 claim 共用（std 短临界区，闭包内不出让
    /// 执行权、无 await）：先失效先胜出，claim 之后才允许写出。
    interaction_gate: std::sync::Mutex<()>,
    /// T03：已装载提示缓存（thread_id → 提示；镜像锁内只读它，不读 DB）。
    interaction_hint_io: tokio::sync::Mutex<()>,
    interaction_hints_cache:
        std::sync::Mutex<HashMap<String, Arc<Vec<super::async_question::InteractionHint>>>>,
    hint_observations: std::sync::Mutex<Option<HintObservationState>>,
    /// S1：本进程内已确立的**读链成功证据**（与能力位分离——S0 §3.1 裁决：兼容档
    /// state=true 表达「可尝试」，不等于已取证；探测触发与否看证据，不看能力位）。
    /// Some(target) = 该连接代际 + build 目标已有成功证据（账本命中或探测通过）。
    state_evidence: std::sync::Mutex<Option<ProbeTarget>>,
    /// S3：迟到结果槽位（跨连接共享——换代不丢已捕获证据；连接退出只释放未成熟槽位）。
    late: Arc<super::late::LateSlotRegistry>,
    /// S3：连接级超时/槽位参数注参（受控时间测试；生产 = 缺省常量）。
    conn_tuning: std::sync::Mutex<super::connection::ConnTuning>,
    epoch: AtomicU64,
    /// 终审 F5：本地投影序号（单调递增；发布点经 [`DesktopIpcAdapter::
    /// reserve_publish_seq`]**CAS 预留**，复审 round 5 W1 起不再有无条件
    /// fetch_add 的发布点；快照路径 [`DesktopIpcAdapter::seal_snapshot_seq`]
    /// load 不递增）——本地策略更新（schema 证据安装/恢复、探测通过）与
    /// Desktop 状态帧竞争 SSE 下发时的决胜字段，见 `types::ThreadProjection::
    /// local_seq`。
    projection_seq: AtomicU64,
    events: broadcast::Sender<ThreadProjection>,
}

use super::owners::OwnerRegistry;

struct HintObservationState {
    state: super::hint_state::HintState,
    scopes: HashMap<ThreadKey, (super::types::OwnerLease, u64)>,
}

#[derive(Clone)]
struct AuthorizedHintObservation {
    observation: super::hint_state::HintObservation,
    permit: super::hint_commit::HintCommitPermit,
    scope: u64,
}

/// A3.1/T9：真实写失败监督记录（生产结果面；worker 的最近一次分类）。
/// 生产可见性 = [`DesktopIpcAdapter::record_hint_write_supervision`] 的
/// `log::warn` 同步输出；本结构保留记录供诊断/测试读取（字段在 lib 构建
/// 下无读取方 → 显式 allow，终审 B3 处置）。
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub(crate) struct HintWriteSupervision {
    pub(crate) thread_id: String,
    pub(crate) class: super::hint_writer::WriteFailureClass,
    pub(crate) detail: String,
    pub(crate) at_ms: i64,
    /// 终审 Minor 2：定位一次具体失败的字段——attempt（本键连续失败次数）、
    /// next_retry_at_ms（退避到期）、batch_size（本页行数）。
    pub(crate) attempt: u32,
    pub(crate) next_retry_at_ms: Option<u64>,
    pub(crate) batch_size: usize,
}

/// A3.1/T9：worker 退避时钟（真实毫秒；Scheduler 退避阶梯 1/4/16s 封顶 60s）。
fn worker_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or_default()
}

/// Desktop IPC 适配器（克隆共享）。
/// 复审 R-T4：队列暂停事实源（thread_id → 是否存在任意暂停行；读失败按 true
/// 保守）。生产装配在 remote 层 `with_parts`（读 `codex_queue_pause`）。
pub(crate) type QueuePauseSource = std::sync::Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// 复审 round 6（Q1）：caps 观察边界缝的回调形状（按路径标签停窗；生产恒
/// `None` 直通）。
pub type CapsObserveGate = std::sync::Arc<dyn Fn(&str) + Send + Sync>;

/// 复审 round 6（Q1-W1 收口）：[`DesktopIpcAdapter::pause_publish_grant_display`] 的结果。
enum PausePublishGrant {
    /// 重读事实与 tracker 记录值相同（含他人在途已登记的待发布值）→ 抑制
    ///（V1「按实际状态变化发布」的静默语义；在途值也是真实将要落地的值）。
    /// 复审 round 7（Q1）起「记录值」的判定基准 = grant 临界区内**重读**的事实。
    Deduped,
    /// 观察被并发发布越过 → 调用方重观察重试。tracker **未动**——放弃/重观察
    /// 的尝试不留未发布值的假记录（W1 语义保持）。
    Conflict,
    /// 取得发布资格（预留序号）且 tracker 已在同一临界区登记。携带 grant 临界区
    /// 内**重读**的暂停事实——调用方必须在广播前以其覆盖投影（round 7 Q1：广播
    /// 内容必须是提交边界的重核值，不是先前的观察值）。
    Granted(u64, bool),
}

/// R01：一个 Thread 的**交互资格事实快照**（投影临界区内同步写入）。
///
/// 只存判定用标量/键：不含正文、不含信封。`operations` 与卡片/详情同源
/// （`project_mirror` 同一份求值结果），因此 claim 时的「当前是否允许」不需要
/// 二次读 DB 证据或重算策略。
#[derive(Debug, Clone)]
struct InteractionFacts {
    stale: bool,
    runtime_status: String,
    /// 逐操作策略（与投影下发同一份事实）。
    operations: super::capability::EffectiveOperations,
    /// 同上但**视为未暂停**（仅一次性越队授权使用；其余门不变）。
    operations_unpaused: super::capability::EffectiveOperations,
    /// 队列暂停（暂停时仅显式越队授权可答）。
    queue_paused: bool,
    /// 原生 pending：`(request_key, context_token, actionable, kind_str)`。
    pending: Vec<(String, String, bool, String)>,
    /// 异步题：`(question_key, context_token, state_str, actionable, disabled_reason,
    /// source_turn_id, source_item_id)`（J01：最终写权按完整组核对）。
    questions: Vec<QuestionFact>,
    /// 当前活动回合（定向打断的安全阀核对；镜像事实）。
    active_turn_id: Option<String>,
    /// Epoch/lease generation/mirror revision of the prepublished active turn.
    stop_frame: Option<(u64, u64, u64)>,
    /// Unique terminal tail of the exact prepublished idle mirror revision.
    #[cfg(all(windows, feature = "codex-ordinary-native"))]
    stop_latest_terminal: Option<String>,
}

/// J01：组答题写入时绑定的**完整动作身份**（来源 + 成员 key/token）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GroupBinding {
    pub route: AsyncAnswerRoute,
    pub complete_group: bool,
    pub source_turn_id: String,
    pub source_item_id: String,
    pub members: Vec<(String, String)>,
}

type QuestionFact = (String, String, String, bool, Option<String>, String, String);

impl InteractionFacts {
    fn from_projection(
        p: &super::types::ThreadProjection,
        operations: super::capability::EffectiveOperations,
        operations_unpaused: super::capability::EffectiveOperations,
        queue_paused: bool,
    ) -> Self {
        Self {
            stale: p.stale,
            runtime_status: p.runtime_status.clone(),
            operations,
            operations_unpaused,
            queue_paused,
            pending: p
                .pending
                .iter()
                .map(|pending| {
                    (
                        pending.request_key.clone(),
                        pending.context_token.clone(),
                        pending.actionable,
                        pending_kind_key(pending.kind).to_string(),
                    )
                })
                .collect(),
            questions: p
                .async_questions
                .iter()
                .map(|question| {
                    (
                        question.question_key.clone(),
                        question.context_token.clone(),
                        question.state.as_str().to_string(),
                        question.actionable,
                        question.disabled_reason_code.clone(),
                        question.source_turn_id.clone(),
                        question.source_item_id.clone(),
                    )
                })
                .collect(),
            active_turn_id: None,
            stop_frame: None,
            #[cfg(all(windows, feature = "codex-ordinary-native"))]
            stop_latest_terminal: None,
        }
    }
}

/// R01：pending 类别 → 稳定字符串（与 `ActionKind` 账本口径一致，用于 claim 比对）。
fn pending_kind_key(kind: super::types::PendingKind) -> &'static str {
    match kind {
        super::types::PendingKind::CommandApproval => "command_approval",
        super::types::PendingKind::FileChangeApproval => "file_change_approval",
        super::types::PendingKind::PermissionsApproval => "permissions_approval",
        super::types::PendingKind::UserInput => "user_input",
        super::types::PendingKind::Unsupported => "unsupported",
    }
}

pub(crate) enum UnboundSendCompletion {
    Missing,
    Hold,
    FormalTerminal(String),
    HashTerminal,
}

#[derive(Clone)]
pub struct DesktopIpcAdapter {
    inner: Arc<AdapterInner>,
}

struct PendingEstimate {
    adapter: DesktopIpcAdapter,
    key: ThreadKey,
    ticket: Option<u64>,
    transferred: bool,
}
impl Drop for PendingEstimate {
    fn drop(&mut self) {
        if self.transferred {
            return;
        }
        if self.ticket.is_none() {
            let remaining = self
                .adapter
                .inner
                .estimate_pins
                .fetch_sub(1, Ordering::SeqCst)
                - 1;
            if remaining == 0
                && !self
                    .adapter
                    .inner
                    .remote_write_generation
                    .valid(self.adapter.inner.remote_write_generation.capture())
            {
                let adapter = self.adapter.clone();
                tauri::async_runtime::spawn(async move {
                    adapter.shutdown_if_unused().await;
                });
            }
            return;
        }
        let adapter = self.adapter.clone();
        let key = self.key.clone();
        let ticket = self.ticket;
        tauri::async_runtime::spawn(async move {
            adapter
                .release_following(
                    &key,
                    super::owners::FollowPurpose::TokenizerEstimate,
                    ticket,
                )
                .await;
            adapter.finish_estimate_pin().await;
        });
    }
}

pub struct FollowLease {
    adapter: DesktopIpcAdapter,
    key: ThreadKey,
    purpose: super::owners::FollowPurpose,
    ticket: Option<u64>,
    released: std::sync::atomic::AtomicBool,
}
impl FollowLease {
    pub async fn is_current(&self) -> bool {
        if self.released.load(Ordering::SeqCst) {
            return false;
        }
        let following = self.adapter.inner.followings.lock().await;
        if self.released.load(Ordering::SeqCst) {
            return false;
        }
        match self.purpose {
            super::owners::FollowPurpose::Remote => following.is_remote_following(&self.key),
            super::owners::FollowPurpose::TokenizerEstimate => self
                .ticket
                .is_some_and(|ticket| following.has_estimate_ticket(&self.key, ticket)),
        }
    }
    async fn cleanup(
        adapter: DesktopIpcAdapter,
        key: ThreadKey,
        purpose: super::owners::FollowPurpose,
        ticket: Option<u64>,
    ) {
        adapter.release_following(&key, purpose, ticket).await;
        if purpose == super::owners::FollowPurpose::TokenizerEstimate {
            adapter.finish_estimate_pin().await;
        }
    }
    pub async fn release(&self) {
        if !self.released.swap(true, Ordering::SeqCst) {
            let task = tokio::spawn(Self::cleanup(
                self.adapter.clone(),
                self.key.clone(),
                self.purpose,
                self.ticket,
            ));
            let _ = task.await;
        }
    }
}
impl Drop for FollowLease {
    fn drop(&mut self) {
        if !self.released.swap(true, Ordering::SeqCst) {
            let work = Self::cleanup(
                self.adapter.clone(),
                self.key.clone(),
                self.purpose,
                self.ticket,
            );
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(work);
            } else {
                tauri::async_runtime::spawn(work);
            }
        }
    }
}

/// C03：自动接力写边界的**单次镜像快照**。
///
/// 与 [`DesktopIpcAdapter::send_gate_snapshot`] 的差别：
/// - stale 镜像按「不可确认」处理（旧快照不得放行自动接力）；
/// - 在同一把 mirrors 锁内同时判定「期望前序是否仍是 relay tail」、未决审批/答题
///   与可输入状态，避免两次读之间被新回合或新审批穿透。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayTailEvidence {
    Unprovable,
    Empty,
    Terminal {
        turn_id: String,
        outcome: super::mirror::TurnOutcome,
    },
}

#[cfg(test)]
type TestInsideFinalCommitGateHook = Arc<dyn Fn() + Send + Sync>;

#[cfg(test)]
fn test_inside_final_commit_gate_hook(
) -> &'static std::sync::Mutex<Option<TestInsideFinalCommitGateHook>> {
    static HOOK: std::sync::OnceLock<std::sync::Mutex<Option<TestInsideFinalCommitGateHook>>> =
        std::sync::OnceLock::new();
    HOOK.get_or_init(|| std::sync::Mutex::new(None))
}

#[cfg(all(test, feature = "codex-native-queue-core"))]
pub(crate) struct TestInsideFinalCommitGateGuard;

#[cfg(all(test, feature = "codex-native-queue-core"))]
impl Drop for TestInsideFinalCommitGateGuard {
    fn drop(&mut self) {
        *test_inside_final_commit_gate_hook()
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }
}

#[cfg(test)]
fn run_test_inside_final_commit_gate_hook() {
    let hook = test_inside_final_commit_gate_hook()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if let Some(hook) = hook {
        hook();
    }
}

#[cfg(all(test, feature = "codex-native-queue-core"))]
type StopCleanupGate = Arc<
    dyn Fn(u64) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> + Send + Sync,
>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveClearExpectation {
    pub key: ThreadKey,
    pub epoch: u64,
    pub owner_lease: OwnerLease,
    pub revision: Option<u64>,
    pub write_generation: u64,
    pub static_gate_version: u64,
}

/// A separate opaque expectation for a verified Stop's own hold. It neither
/// grants Send nor depends on whether this Desktop build supports text Send.
#[cfg(all(windows, feature = "codex-ordinary-native"))]
pub(crate) struct StopResumeClearExpectation(LiveClearExpectation, String);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveCommitCheck {
    Clear,
    Busy,
    Pending,
    Unconfirmed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoRelayGateSnapshot {
    pub tail_evidence: RelayTailEvidence,
    pub known: bool,
    pub busy: bool,
    pub pending: bool,
    /// 当前 mirror 的 relay tail（None = 无可证回合）。
    ///
    /// `Some(None)`（入队时确认无在跑回合）的写前不变量 = 这里必须仍为 None；
    /// check() 之后出现的新回合（即使已完成）不得被当作放行证据。
    pub latest_tail: Option<String>,
    /// 期望前序是否仍是当前 relay tail（expected 缺席时恒 false）。
    pub predecessor_is_tail: bool,
    /// 与 tail 和可输入状态来自同一份镜像的前序结果；不可证时为 Unknown。
    pub predecessor_outcome: super::mirror::TurnOutcome,
    /// 等待账本期间的镜像身份与版本；只用于判定快照是否仍有效。
    pub mirror_lease: Option<super::types::OwnerLease>,
    pub mirror_revision: Option<u64>,
    pub mirror_build_generation: Option<u64>,
}

impl AutoRelayGateSnapshot {
    fn unknown() -> Self {
        Self {
            tail_evidence: RelayTailEvidence::Unprovable,
            known: false,
            busy: true,
            pending: true,
            latest_tail: None,
            predecessor_is_tail: false,
            predecessor_outcome: super::mirror::TurnOutcome::Unknown,
            mirror_lease: None,
            mirror_revision: None,
            mirror_build_generation: None,
        }
    }
}

pub(crate) struct AutoRelayFirstPoll {
    inner: std::sync::Weak<AdapterInner>,
    target: super::types::OwnerLease,
    write_generation: u64,
    plan: crate::services::codex_control::router::AutoRelayWritePlan,
}

impl AutoRelayFirstPoll {
    pub(crate) fn subscribe_changes(
        &self,
    ) -> Option<(
        tokio::sync::watch::Receiver<u64>,
        tokio::sync::watch::Receiver<u64>,
        tokio::sync::watch::Receiver<u64>,
    )> {
        let inner = self.inner.upgrade()?;
        Some((
            self.plan.store.subscribe_auto_relay_changes(),
            inner.auto_relay_mirror_changes.subscribe(),
            inner.remote_write_generation.subscribe(),
        ))
    }

    pub(crate) fn poll(
        &self,
        validity: Option<&tokio::sync::watch::Receiver<bool>>,
        deadline: Option<tokio::time::Instant>,
        poll_io: impl FnOnce() -> std::task::Poll<std::io::Result<usize>>,
    ) -> std::task::Poll<Result<std::io::Result<usize>, String>> {
        use std::task::Poll;
        let Some(inner) = self.inner.upgrade() else {
            return Poll::Ready(Err("owner_invalid".into()));
        };
        let adapter = DesktopIpcAdapter {
            inner: inner.clone(),
        };
        let expected = self.plan.predecessor.as_ref().and_then(|id| id.as_deref());
        let caps = adapter.current_caps();
        let candidate = match inner.mirrors.try_lock() {
            Ok(mirrors) => mirrors
                .get(&self.plan.key)
                .map(|mirror| {
                    DesktopIpcAdapter::auto_relay_snapshot_from_mirror(mirror, caps, expected)
                })
                .unwrap_or_else(AutoRelayGateSnapshot::unknown),
            Err(_) => AutoRelayGateSnapshot::unknown(),
        };
        let resume_check = self.plan.resumed_check(&candidate);
        let result = self.plan.store.with_auto_relay_store_state(
            &self.plan.key,
            resume_check,
            |(paused, resumed)| {
                if let Some(reason) = self.plan.reject_reason(&candidate, paused, resumed) {
                    return Poll::Ready(Err(reason.into()));
                }
                let Ok(mirrors) = inner.mirrors.try_lock() else {
                    return Poll::Ready(Err("busy_before_write".into()));
                };
                let Ok(owners) = inner.owners.try_lock() else {
                    return Poll::Ready(Err("owner_invalid".into()));
                };
                let Some(mirror) = mirrors.get(&self.plan.key) else {
                    return Poll::Ready(Err("busy_before_write".into()));
                };
                let current =
                    DesktopIpcAdapter::auto_relay_snapshot_from_mirror(mirror, caps, expected);
                if current != candidate
                    || current.mirror_lease.as_ref() != Some(&self.target)
                    || !owners.is_current(&self.target)
                {
                    return Poll::Ready(Err("owner_invalid".into()));
                }
                if let Some(reason) = self.plan.reject_reason(&current, paused, resumed) {
                    return Poll::Ready(Err(reason.into()));
                }
                if validity.is_some_and(|v| !*v.borrow() || v.has_changed().is_err()) {
                    return Poll::Ready(Err("owner_invalid".into()));
                }
                if deadline.is_some_and(|d| tokio::time::Instant::now() >= d) {
                    return Poll::Ready(Err("front_budget_exhausted".into()));
                }
                inner
                    .remote_write_generation
                    .with_first_write(self.write_generation, || {
                        if deadline.is_some_and(|d| tokio::time::Instant::now() >= d) {
                            Poll::Ready(Err("front_budget_exhausted".into()))
                        } else {
                            poll_io().map(Ok)
                        }
                    })
                    .unwrap_or_else(|| Poll::Ready(Err("remote_stopped".into())))
            },
        );
        result.unwrap_or_else(|_| Poll::Ready(Err("state_unknown".into())))
    }
}

// Dedicated Stop write gate, separate from ordinary actions. The caller serializes
// device authorization and the durable proof check with its callback; this module
// serializes owner/connection/policy changes with the actual first poll.
#[cfg(all(windows, feature = "codex-ordinary-native"))]
pub(crate) type StopPoll = std::task::Poll<Result<std::io::Result<usize>, String>>;
#[cfg(all(windows, feature = "codex-ordinary-native"))]
pub(crate) type StopWriteDeviceGate =
    Arc<dyn Fn(&mut dyn FnMut() -> StopPoll) -> StopPoll + Send + Sync>;

#[cfg(all(windows, feature = "codex-ordinary-native"))]
pub(crate) struct StopFirstPoll {
    adapter: DesktopIpcAdapter,
    key: ThreadKey,
    turn: String,
    route: crate::database::dao::codex_windows_stop_attempt::EvidenceRoute,
    deadline: std::time::Instant,
    boundary: Arc<crate::database::dao::codex_windows_stop_attempt::WriteBoundary>,
    device_gate: StopWriteDeviceGate,
    entered: Option<crate::database::dao::codex_windows_stop_attempt::Entered>,
}

#[cfg(all(windows, feature = "codex-ordinary-native"))]
impl StopFirstPoll {
    pub(crate) fn poll(
        &mut self,
        poll_io: impl FnOnce() -> std::task::Poll<std::io::Result<usize>>,
    ) -> StopPoll {
        use std::task::Poll;
        let reject = || Poll::Ready(Err("stop_target_unverified".into()));
        let mut io = Some(poll_io);
        let mut admitted_poll = || {
            let result = self.adapter.with_stop_ipc_facts(&self.key, |facts| {
                if !facts.matches_claimed_stop(&self.route, &self.turn)
                    || std::time::Instant::now() >= self.deadline
                {
                    return reject();
                }
                if self.entered.is_none() {
                    self.entered = self.boundary.try_enter(self.deadline);
                    if self.entered.is_none() {
                        return reject();
                    }
                }
                // Retain Entered across Pending and the frame continuation. A timeout,
                // cancellation or reply alone cannot prove the frame writer has finished.
                match io.take() {
                    Some(poll_io) => poll_io().map(Ok),
                    None => reject(),
                }
            });
            result.unwrap_or_else(|_| reject())
        };
        (self.device_gate)(&mut admitted_poll)
    }
}

/// Stop-only per-key policy and owner facts. No transcript or process handles.
#[derive(Debug, Clone)]
pub(crate) struct StopIpcFacts {
    pub connected: bool,
    pub operation: super::capability::OperationStatus,
    pub connection_epoch: u64,
    pub owner_epoch: u64,
    pub owner_generation: u64,
    pub write_generation: u64,
    pub policy_version: u64,
    pub fresh: bool,
    pub active_turn: Option<String>,
}

#[cfg(all(windows, feature = "codex-ordinary-native"))]
impl StopIpcFacts {
    /// Equality is exact; never reinterpret a stale IPC authorization as a UIA route.
    pub(crate) fn matches_claimed_stop(
        &self,
        route: &crate::database::dao::codex_windows_stop_attempt::EvidenceRoute,
        turn: &str,
    ) -> bool {
        use crate::database::dao::codex_windows_stop_attempt::EvidenceRoute;
        matches!(route, EvidenceRoute::Ipc {
            connection_epoch, owner_epoch, owner_generation,
            write_generation, policy_version,
        } if *connection_epoch != 0 && self.connection_epoch == *connection_epoch
            && *owner_epoch == *connection_epoch && self.owner_epoch == *owner_epoch
            && *owner_generation != 0 && self.owner_generation == *owner_generation
            && *write_generation != 0 && self.write_generation == *write_generation
            && *policy_version != 0 && self.policy_version == *policy_version)
            && self.connected
            && self.fresh
            && self.operation.implemented
            && self.operation.allowed
            && self.operation.reason_code.is_none()
            && self.operation.evidence != super::capability::EvidenceSource::None
            && self.active_turn.as_deref() == Some(turn)
    }
}

impl DesktopIpcAdapter {
    fn notify_auto_relay_mirror_change(&self) {
        self.inner
            .auto_relay_mirror_changes
            .send_modify(|revision| *revision = revision.wrapping_add(1));
    }

    pub async fn acquire_following(
        &self,
        key: &ThreadKey,
        purpose: super::owners::FollowPurpose,
    ) -> Result<FollowLease, ProtocolError> {
        let generation = if purpose == super::owners::FollowPurpose::Remote {
            let Some(g) = self.inner.remote_write_generation.running_capture_token() else {
                return Err(ProtocolError::Disconnected("remote stopped".into()));
            };
            g
        } else {
            self.inner.remote_write_generation.capture()
        };
        let mut pending = if purpose == super::owners::FollowPurpose::TokenizerEstimate {
            self.inner.estimate_pins.fetch_add(1, Ordering::SeqCst);
            self.inner.stopping.store(false, Ordering::SeqCst);
            Some(PendingEstimate {
                adapter: self.clone(),
                key: key.clone(),
                ticket: None,
                transferred: false,
            })
        } else {
            None
        };
        let _lifecycle = self.inner.connection_lifecycle.lock().await;
        if purpose == super::owners::FollowPurpose::TokenizerEstimate {
            self.inner.stopping.store(false, Ordering::SeqCst);
        }
        if purpose == super::owners::FollowPurpose::Remote
            && !self.inner.remote_write_generation.valid(generation)
        {
            return Err(ProtocolError::Disconnected("remote stopped".into()));
        }
        self.ensure_for_purpose(key, purpose, pending.as_mut().map(|p| &mut p.ticket))
            .await?;
        if purpose == super::owners::FollowPurpose::Remote
            && !self.inner.remote_write_generation.valid(generation)
        {
            self.release_following_locked(key, purpose, None).await;
            return Err(ProtocolError::Disconnected("remote stopped".into()));
        }
        if purpose == super::owners::FollowPurpose::TokenizerEstimate {
            self.seed_body_baseline(key).await;
        }
        let ticket = pending.as_ref().and_then(|p| p.ticket);
        if let Some(pending) = &mut pending {
            pending.transferred = true;
        }
        Ok(FollowLease {
            adapter: self.clone(),
            key: key.clone(),
            purpose,
            ticket,
            released: std::sync::atomic::AtomicBool::new(false),
        })
    }

    async fn seed_body_baseline(&self, key: &ThreadKey) {
        let current = self.inner.owners.lock().await.current(key);
        let Some(current) = current else { return };
        let mirrors = self.inner.mirrors.lock().await;
        let Some(mirror) = mirrors.get(key) else {
            return;
        };
        if mirror.is_stale() || mirror.lease() != Some(&current) {
            return;
        }
        let (Some(state), Some(revision)) = (mirror.observation_state(), mirror.revision()) else {
            return;
        };
        let mut trackers = self
            .inner
            .body_trackers
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let slot = self
            .inner
            .body_events
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Some(sender) = slot.as_ref() else { return };
        let generation = self.inner.body_generation.load(Ordering::SeqCst);
        let identity = (generation, current.epoch, current.generation);
        if trackers
            .get(key)
            .is_some_and(|(g, e, n, _)| (*g, *e, *n) == identity)
        {
            return;
        }
        let mut tracker = super::observation::BodyPatchTracker::default();
        tracker.baseline(state);
        let scope = super::observation::CaptureScope {
            capture_generation: generation,
            owner_epoch: current.epoch,
            owner_generation: current.generation,
            host_key: key.host_id.clone(),
            thread_key: key.thread_id.clone(),
        };
        if sender.try_send(super::observation::BodyFrame {
            scope,
            revision,
            clock: super::connection::capture_clock(),
            changes: vec![super::observation::BodyChange::Baseline],
        }) {
            trackers.insert(key.clone(), (identity.0, identity.1, identity.2, tracker));
        }
    }

    #[doc(hidden)]
    pub fn set_release_follow_gate_for_tests(&self, gate: Option<Arc<tokio::sync::Notify>>) {
        *self
            .inner
            .release_follow_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = gate;
    }
    #[doc(hidden)]
    pub fn release_follow_gate_reached_for_tests(&self) -> bool {
        self.inner.release_follow_reached.load(Ordering::SeqCst)
    }

    fn invalidate_body_observation(&self) {
        let mut trackers = self
            .inner
            .body_trackers
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        trackers.clear();
        if let Some(sender) = self
            .inner
            .body_events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            sender.invalidate();
        }
    }

    /// 返回与已接收 owner 代际一致的来源 build。
    pub fn source_build_for_epoch(&self, epoch: u64) -> Option<String> {
        let before = self.inner.epoch.load(Ordering::SeqCst);
        if before != epoch {
            return None;
        }
        let profile = self.current_profile();
        let after = self.inner.epoch.load(Ordering::SeqCst);
        if before != after || profile.build.is_empty() {
            return None;
        }
        Some(profile.build)
    }

    pub fn subscribe_body_events(&self) -> super::observation::BodyEventReceiver {
        let (sender, receiver) = super::observation::body_event_channel(128);
        let mut trackers = self
            .inner
            .body_trackers
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        trackers.clear();
        let mut slot = self
            .inner
            .body_events
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        self.inner.body_generation.fetch_add(1, Ordering::SeqCst);
        if let Some(old) = slot.as_ref() {
            old.close();
        }
        *slot = Some(sender);
        receiver
    }

    pub fn new(connector: Arc<dyn Connector>, profile: ProtocolProfile) -> Self {
        Self::with_answer_validity(
            connector,
            profile,
            Arc::new(super::answer_validity::AnswerValidityLedger::default()),
        )
    }

    /// 串行重装时使用上一实例的运行期账本；调用方须先停用旧实例。
    pub fn with_answer_validity(
        connector: Arc<dyn Connector>,
        profile: ProtocolProfile,
        answer_validity: Arc<super::answer_validity::AnswerValidityLedger>,
    ) -> Self {
        Self {
            inner: Arc::new(AdapterInner {
                connector,
                profile: std::sync::Mutex::new(profile.clone()),
                // 构造期基线 profile 来自装配时 resolve 到的 build（生产）/ 注入基线
                //（测试）：**有写能力证据才记 true**，无证据保持 None（按「未取证」处理）
                profile_send_capable: std::sync::Mutex::new(
                    profile.capabilities.send.then_some(true),
                ),
                last_resolved_evidence: std::sync::Mutex::new(Some(profile.evidence)),
                probe: Arc::new(ProbeRunner::new()),
                probe_ledger: std::sync::Mutex::new(None),
                // 构造期基线 profile 若已是「尚无证据」档（生产装配时 resolve 到未知
                // build / 测试注入），先把探测目标记下来：连接暂不可达也能查账本
                probe_target: std::sync::Mutex::new(profile.is_probe_eligible().then(|| {
                    ProbeTarget {
                        epoch: 0,
                        platform: profile.platform.clone(),
                        build: profile.build.clone(),
                        key: None,
                    }
                })),
                probe_key_override: std::sync::Mutex::new(None),
                probe_key_generation: std::sync::atomic::AtomicU64::new(0),
                pause_facts: std::sync::Mutex::new(HashMap::new()),
                pause_fact_kick: std::sync::Mutex::new(std::collections::HashSet::new()),
                adapt_fact_kick: std::sync::atomic::AtomicBool::new(false),
                adapt_fact: std::sync::Mutex::new((0, None)),
                adapt_fact_reads: std::sync::Mutex::new(0),
                pause_fact_reads: std::sync::Mutex::new(HashMap::new()),
                interaction_hint_kicks: std::sync::Mutex::new(std::collections::HashSet::new()),
                hint_write_jobs: std::sync::Mutex::new(None),
                hint_write_worker: Arc::new(std::sync::Mutex::new(None)),
                hint_write_epoch: Arc::new(std::sync::atomic::AtomicU64::new(1)),
                hint_write_open: Arc::new(std::sync::atomic::AtomicBool::new(true)),
                hint_write_supervision: Arc::new(std::sync::Mutex::new(None)),
                probe_budget: std::sync::Mutex::new(super::probe::runner::ProbeBudget::default()),
                conn: Mutex::new(None),
                ensure_lock: tokio::sync::Mutex::new(()),
                owners: Mutex::new(OwnerRegistry::default()),
                mirrors: Mutex::new(HashMap::new()),
                auto_relay_mirror_changes: tokio::sync::watch::channel(0).0,
                question_skip_live: std::sync::OnceLock::new(),
                question_display: std::sync::OnceLock::new(),
                mirror_ledger: Arc::new(std::sync::Mutex::new(
                    super::mirror::MirrorLedger::global(),
                )),
                answer_validity,
                followings: Mutex::new(FollowingSet::default()),
                remote_write_generation: Arc::default(),
                final_gate_sync: Arc::new(tokio::sync::Mutex::new(())),
                #[cfg(all(test, windows, feature = "codex-ordinary-native"))]
                stop239_resume_commit_gate_hook: std::sync::Mutex::new(None),
                static_gate_version: AtomicU64::new(1),
                estimate_pins: std::sync::atomic::AtomicUsize::new(0),
                connection_lifecycle: tokio::sync::Mutex::new(()),
                #[cfg(all(test, feature = "codex-native-queue-core"))]
                stop_cleanup_gate: std::sync::Mutex::new(None),
                release_follow_gate: std::sync::Mutex::new(None),
                release_follow_reached: AtomicBool::new(false),
                body_events: std::sync::Mutex::new(None),
                body_generation: AtomicU64::new(0),
                body_trackers: std::sync::Mutex::new(HashMap::new()),
                inflight: Mutex::new(HashMap::new()),
                history_hydrations: Mutex::new(HashMap::new()),
                forward_alive: AtomicBool::new(false),
                recovering: AtomicBool::new(false),
                recovery_queue: std::sync::Mutex::new(RecoveryQueue::default()),
                stopping: AtomicBool::new(false),
                interphase_gate: std::sync::Mutex::new(None),
                write_right_check: std::sync::Mutex::new(None),
                write_right_claim: std::sync::Mutex::new(None),
                queue_pause_source: std::sync::Mutex::new(None),
                pause_published: std::sync::Mutex::new(HashMap::new()),
                follow_gate: std::sync::Mutex::new(None),
                follow_gate_reached: AtomicBool::new(false),
                write_guard_gate: std::sync::Mutex::new(None),
                write_guard_reached: AtomicBool::new(false),
                #[cfg(debug_assertions)]
                suppress_frame_first_write_deadline: AtomicBool::new(false),
                schema_evidence: std::sync::Mutex::new(None),
                schema_probe_ran: tokio::sync::Mutex::new(None),
                schema_probe_override: std::sync::Mutex::new(None),
                schema_install_gate: std::sync::Mutex::new(None),
                projection_presnapshot_gate: std::sync::Mutex::new(None),
                projection_sealed_gate: std::sync::Mutex::new(None),
                fresh_snapshot_gate: std::sync::Mutex::new(None),
                republish_publish_gate: std::sync::Mutex::new(None),
                state_publish_gate: std::sync::Mutex::new(None),
                caps_observe_gate: std::sync::Mutex::new(None),
                pause_reserve_gate: std::sync::Mutex::new(None),
                pause_observe_gate: std::sync::Mutex::new(None),
                contract_evidence: std::sync::Mutex::new(None),
                display_support: std::sync::Mutex::new(None),
                package_sha_verify: std::sync::Mutex::new(None),
                package_sha_verify_inflight: std::sync::Mutex::new(None),
                package_sha_auto_verify: std::sync::atomic::AtomicBool::new(true),
                contract_reader: std::sync::Mutex::new(None),
                contract_store: std::sync::Mutex::new(None),
                contract_inflight: tokio::sync::Mutex::new(()),
                contract_attempted: std::sync::Mutex::new(None),
                contract_failure: std::sync::Mutex::new(None),
                contract_install_gate: std::sync::Mutex::new(None),
                contract_target_override: std::sync::Mutex::new(None),
                observed_operations: std::sync::Mutex::new(None),
                #[cfg(test)]
                transition_test_probe: TransitionTestProbe::default(),
                #[cfg(test)]
                cleanup_gate: std::sync::Mutex::new(None),
                interaction_hint_store: std::sync::Mutex::new(None),
                interaction_hint_io: tokio::sync::Mutex::new(()),
                interaction_hints_cache: std::sync::Mutex::new(HashMap::new()),
                hint_observations: std::sync::Mutex::new(None),
                interaction_facts: std::sync::Mutex::new(HashMap::new()),
                group_bindings: std::sync::Mutex::new(HashMap::new()),
                interaction_gate: std::sync::Mutex::new(()),
                device_valid_source: std::sync::Mutex::new(None),
                package_sha: std::sync::Mutex::new(None),
                package_sha_override: std::sync::Mutex::new(None),
                recheck_barrier: std::sync::Mutex::new(None),
                recheck_reached: std::sync::atomic::AtomicBool::new(false),
                probe_status_cache: std::sync::Mutex::new(ProbeStatusCache::default()),
                auto_adapt_gate: std::sync::Mutex::new(None),
                write_guard: std::sync::Mutex::new(None),
                state_evidence: std::sync::Mutex::new(None),
                late: Arc::default(),
                conn_tuning: std::sync::Mutex::new(super::connection::ConnTuning::default()),
                epoch: AtomicU64::new(0),
                projection_seq: AtomicU64::new(0),
                events: broadcast::channel(256).0,
            }),
        }
    }

    /// 获取运行期账本，仅供旧实例停止后的串行重装接续。
    pub fn answer_validity(&self) -> Arc<super::answer_validity::AnswerValidityLedger> {
        self.inner.answer_validity.clone()
    }

    // ------------------------------------------------------------------
    // Source/live 门禁（source-live-contract §2/§3/§6）：共享 live 装配、
    // 同锁 raw 冻结出口、独立 async 出口与 Claims adapter 层接点。
    // ------------------------------------------------------------------

    /// hub 装配点：与 ActionStore 共享同一份 `Arc<QuestionSkipLive>`。
    pub(crate) fn set_question_skip_live(&self, live: Arc<QuestionSkipLive>) {
        let _ = self.inner.question_skip_live.set(live);
    }

    /// 未装配 → None（所有权威事实 Unknown，冻结出口/装载接点保守拒绝）。
    pub(crate) fn question_skip_live(&self) -> Option<Arc<QuestionSkipLive>> {
        self.inner.question_skip_live.get().cloned()
    }

    pub(crate) fn set_question_skip_display(
        &self,
        display: Arc<crate::services::codex_question_skip::display::QuestionDisplayStore>,
    ) {
        let _ = self.inner.question_display.set(display);
    }

    async fn ensure_question_display(&self, key: &ThreadKey) {
        if let Some(display) = self.inner.question_display.get() {
            display.ensure_loaded(key).await;
        }
    }

    /// 与原题体同一次镜像观察；这里只读冻结缓存，不访问数据库。
    fn overlay_question_display_locked(
        &self,
        key: &ThreadKey,
        mirror: Option<&ThreadMirror>,
        projection: &mut ThreadProjection,
    ) {
        let Some(display) = self.inner.question_display.get() else {
            return;
        };
        let history = display.try_frozen(key);
        let source = self
            .question_skip_live()
            .ok_or(LiveRefusal::Unknown)
            .and_then(|live| {
                let mirror = mirror.ok_or(LiveRefusal::Unknown)?;
                let refresh = live.begin_source_refresh(key)?;
                let observed =
                    self.freeze_question_skip_source_locked(key, mirror, refresh.base_source_seq());
                live.finish_source_refresh(refresh, observed)
            });
        crate::services::codex_question_skip::display::overlay_projection(
            projection,
            source.as_ref().map_err(Clone::clone),
            history.as_ref(),
        );
    }

    /// 展示写入后的完整重观察使用既有发布序号；不借队列暂停去重。
    pub(crate) async fn publish_question_skip_changed(&self, key: &ThreadKey) {
        let projection = self.projection(key).await;
        self.publish_fresh_projection(key, projection).await;
    }

    /// 同锁冻结 raw 与真实健康（修复合同 §1）：调用者已持有 inner.mirrors；本函数
    /// 内部**不再取得 mirrors/owners 锁**——owner proof 由调用者在
    /// `owners.try_lock + is_current` 同锁点经 `mirror.bind_owner_proof` 装订。
    /// 从同一 mirror 的 raw_state、lease、owner proof、build_generation、stale、
    /// 真实 budget_refused 和 raw coverage 生成 SourceStamp 并调用既有 builder；
    /// 已知且健康的真实镜像必须存在正向路径（不能恒拒冒充接线）。最后参数 =
    /// 票据捕获的候选 sourceSeq（mutation/refresh 各自传入，不对外发布）。
    pub(crate) fn freeze_question_skip_source_locked(
        &self,
        key: &ThreadKey,
        mirror: &ThreadMirror,
        base_source_seq: u64,
    ) -> Result<SourceObservation, LiveRefusal> {
        // 真实协议 build 身份从现 profile 真实出口取；未知 build 身份拒绝。
        let build = self.current_profile().build;
        if build.trim().is_empty() {
            return Err(LiveRefusal::SourceIncomplete);
        }
        let Some(lease) = mirror.lease() else {
            return Err(LiveRefusal::Unknown);
        };
        let Some(proof) = mirror.owner_proof() else {
            return Err(LiveRefusal::Unknown);
        };
        // proof.lease 与 mirror.lease 全等；撤销经原子信号立即可见。
        if proof.lease() != lease {
            return Err(LiveRefusal::ScopeChanged);
        }
        if !proof.is_live() {
            return Err(LiveRefusal::OwnerLost);
        }
        if mirror.is_stale() || mirror.budget_refused() {
            // stale / 真实预算拒绝（含保旧 raw 的预算拒绝）→ 健康拒绝，保旧值
            // 也不能通过。
            return Err(LiveRefusal::SourceIncomplete);
        }
        if mirror.raw_provenance() != super::mirror::RawProvenance::WholeInput {
            // 无 WholeInput 证明 → raw coverage 未知：truncated 不能填 Some(false)。
            return Err(LiveRefusal::SourceIncomplete);
        }
        let Some(state) = mirror.raw_state() else {
            return Err(LiveRefusal::SourceIncomplete);
        };
        let stamp = SourceStamp {
            owner_lease: Some(owner_lease_encoding(lease)),
            owner_epoch: lease.epoch,
            owner_generation: lease.generation,
            mirror_build_generation: mirror.build_generation(),
            // 候选值；不对外发布，finish 按语义比较封定真实 sourceSeq。
            source_seq: base_source_seq,
            stale: false,
            budget_refused: Some(false),
            // WholeInput provenance → raw 本体未截断；展示尾窗 truncated 不冒充。
            truncated: Some(false),
            // 复用既有完整性事实（turn 列表）；逐 turn 分页/引用完整性由 builder 校验。
            raw_complete: Some(mirror.is_history_complete()),
            display_local_seq: self.inner.projection_seq.load(Ordering::SeqCst),
        };
        let snapshot = build_source_snapshot(&key.thread_id, state, &stamp)
            .map_err(|_| LiveRefusal::SourceIncomplete)?;
        Ok(SourceObservation {
            snapshot,
            proof: proof.clone(),
            build,
        })
    }

    /// Claims adapter 层（修复合同 §2）：生产写入口走 typed
    /// `begin_claims_change`（Adapter + **Full**——inflight 复制完整当前占位集合
    /// 才可全量替换）。begin 发生在变更（inflight 锁）之前：失效先行，不能因
    /// 变更未开始而暂时视为 clear。未装配 live → None（事实保持未知）。
    fn begin_claims_adapter_layer(&self, thread_id: &str) -> Option<ClaimsUpdate> {
        let live = self.question_skip_live()?;
        let key = ThreadKey {
            host_id: "local".into(),
            thread_id: thread_id.to_string(),
        };
        live.begin_claims_change(&key, ClaimsLayer::Adapter, ClaimsScope::Full)
            .ok()
    }

    /// Claims adapter 层提交单点：**必须在原 inflight 短锁内调用**（变更/复制与
    /// finish 之间无 await）——同层同 key 旧写结果不能晚到覆盖新写。Full 整层
    /// 替换（含没有 actionId 的 Dispatching）；Err 打回该层 Unknown。
    fn submit_adapter_claims_locked(
        &self,
        update: Option<ClaimsUpdate>,
        observed: Result<Vec<Claim>, LiveRefusal>,
    ) {
        let Some(update) = update else {
            return;
        };
        if let Some(live) = self.question_skip_live() {
            let _ = live.finish_claims_change(update, observed);
        }
    }

    /// 测试读取原在途集合。
    #[cfg(test)]
    pub(crate) async fn question_skip_claims(&self, key: &ThreadKey) -> Vec<Claim> {
        let inflight = self.inner.inflight.lock().await;
        Self::collect_adapter_claims(&inflight, &key.thread_id)
    }

    /// B2 初装载（F6.26/M3 审查修复）：Adapter 层完整读取并经票据协议提交——
    /// begin 票（失效先行）→ inflight 短锁内复制完整在途占位集合（含无 actionId
    /// 的 Dispatching）→ 同锁内 finish Full 替换（变更/复制与 finish 之间无
    /// await，同层同 key 旧写不能晚到覆盖）。热重启在途占位按当前真值装载，
    /// 不被「空集」冒充全读证明。返回该层是否权威提交成功（begin/finish 失败
    /// = false，该层保持 Unknown；B-R1 首用装载据此判断是否标记已装载）。
    /// 未装配 live → false（保守，不假成功）。
    pub(crate) async fn refresh_adapter_claims_on_load(&self, key: &ThreadKey) -> bool {
        let Some(update) = self.begin_claims_adapter_layer(&key.thread_id) else {
            return false;
        };
        let inflight = self.inner.inflight.lock().await;
        let observed = Ok(Self::collect_adapter_claims(&inflight, &key.thread_id));
        match self.question_skip_live() {
            Some(live) => live.finish_claims_change(update, observed).is_ok(),
            None => false,
        }
    }

    /// inflight 当前完整占位集合（含没有 actionId 的 Dispatching）。
    fn collect_adapter_claims(
        inflight: &HashMap<(String, String), InflightEntry>,
        thread_id: &str,
    ) -> Vec<Claim> {
        inflight
            .iter()
            .filter(|((tid, _), _)| tid == thread_id)
            .map(|((_, request_key), entry)| Claim {
                question_key: request_key.clone(),
                action_id: None,
                kind: match entry.state {
                    InflightState::Dispatching => ClaimKind::InFlight,
                    InflightState::BlockedUnknown => ClaimKind::Unknown,
                },
            })
            .collect()
    }

    /// Source 槽位失效单点（合同 §6 接点表）：begin → finish Err，槽位打回
    /// Unknown。未装配 live 时为 no-op（证据本就 Unknown）。
    pub(crate) fn invalidate_question_skip_source(&self, key: &ThreadKey, refusal: LiveRefusal) {
        if let Some(live) = self.question_skip_live() {
            if let Ok(update) = live.begin_source_change(key) {
                let _ = live.finish_source_change(update, Err(refusal));
            }
        }
    }

    /// #172/T7：注入官方 schema 证据（生产由装配期一次性探测填入；测试直接注入）。
    pub fn set_schema_evidence(&self, evidence: Option<SchemaEvidence>) {
        *self
            .inner
            .schema_evidence
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = evidence.map(|ev| {
            (
                self.inner.epoch.load(Ordering::SeqCst),
                self.probe_target_snapshot(),
                ev,
                chrono::Utc::now().timestamp_millis(),
            )
        });
    }

    /// S1：把 schema 决策词证据装进**取证时捕获的身份**（终审 F2）。
    ///
    /// `captured` = 取证/装回发起时的 (epoch, target) 快照。安装前在
    /// [`Self::with_current_probe_target`] 共用身份守卫下比对当前身份——「最终
    /// 检查通过后、安装前」另一 worker 完成换代时，本安装**放弃**（旧代际结论
    /// 不得标注为新身份，§3.4「旧代际异步结果不得安装到新连接」）。守卫内只取
    /// `schema_evidence` 锁，不复用其他锁（锁序纪律：不嵌套、不跨 await）。
    ///
    /// 返回是否已安装（false = 身份已换代，调用方随之放弃记账/重发布）。
    fn install_schema_evidence(
        &self,
        captured: &ProbeTarget,
        evidence: SchemaEvidence,
        evidenced_at: i64,
    ) -> bool {
        self.with_current_probe_target(captured, || {
            let slot = Some((
                captured.epoch,
                Some(captured.clone()),
                evidence,
                evidenced_at,
            ));
            *self
                .inner
                .schema_evidence
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = slot;
        })
        .is_some()
    }

    /// 终审 R4/R6：**自动适配状态变更通知**（toggle 命令链调用；enabled = 重开，
    /// false = 关闭）。
    ///
    /// 终审 R4：调度用 `tauri::async_runtime::spawn`（内部自带全局 runtime，任意
    /// 线程可用——无当前 Tokio runtime 语境的同步命令线程也能安排任务），**不依赖
    /// 调用线程**的 `Handle::try_current()`（那在真实同步命令路径上会失败并静默
    /// 丢弃通知）。停机态不触发（stop 后不再有任何新探测/安装/重发布）。
    ///
    /// 行为：重开（true）→ 补触发 schema 按需取证（证据门照旧：已有成功证据零
    /// 重探、迟到结果身份守卫不变）；**开/关都重发布**已跟随线程的投影——
    /// `approval_policy` 与 `attemptable` 是活值，重发布让 SSE 下游收到生产真实
    /// 会发的 availability/可尝试翻转帧（终审 R6 后端半边；F2 安装身份守卫不变）。
    pub fn notify_auto_adapt_changed(&self, enabled: bool) {
        // 已知新值立即写入内存事实并推进 static_gate_version（避免持 DeviceStore 时重入读 DB）。
        self.apply_adapt_fact_known(enabled);
        // 停机态不触发（stop 后不再有任何新探测/安装/重发布）。
        if self.inner.stopping.load(Ordering::SeqCst) {
            return;
        }
        let adapter = self.clone();
        tauri::async_runtime::spawn(async move {
            adapter.run_auto_adapt_notify(enabled).await;
        });
    }

    /// T08：**已在异步上下文内**调用（移动端点）——用当前 tokio 运行时派生。
    ///
    /// 为什么分开：`tauri::async_runtime::spawn` 会懒初始化其全局运行时；在已有
    /// 运行时里做该初始化会阻塞（T08 集成测试实证的死锁）。同步命令线程仍走
    /// [`Self::notify_auto_adapt_changed`]（那里没有当前运行时可用）。
    pub fn notify_auto_adapt_changed_async(&self, enabled: bool) {
        self.apply_adapt_fact_known(enabled);
        if self.inner.stopping.load(Ordering::SeqCst) {
            return;
        }
        let adapter = self.clone();
        tokio::spawn(async move {
            adapter.run_auto_adapt_notify(enabled).await;
        });
    }

    /// 通知主体：重开 = 只读按需取证（schema 决策词 + 当前包契约识别，spec §3.2：
    /// 不自动批准、不发送、不恢复队列）；**开/关都重发布**已跟随线程的投影。
    async fn run_auto_adapt_notify(self, enabled: bool) {
        // A2.2/T8：变化点同步刷新内存事实（toggle 通知即变化点）——关断后的
        // 撤回与下一投影立即生效，不等落库。
        self.refresh_adapt_fact();
        if enabled {
            self.ensure_schema_evidence().await;
            self.ensure_contract_evidence().await;
        }
        self.republish_all_projections().await;
    }

    /// #172/T7-R4 测试缝：注入 schema 探针的**结论**（`Known` / `Unknown`）。
    ///
    /// 注入后 [`ensure_schema_evidence`](Self::ensure_schema_evidence) 直接采用注入结果，
    /// **不跑真实 CLI**——测试绝不 spawn 本机的 `codex.exe`（那会真的执行
    /// `app-server generate-json-schema`，既慢又不受控）。
    ///
    /// 传 `None` = 回到「真跑 CLI」的生产行为。注入为空**且**已有证据时仍按幂等
    /// 直接返回（证据检查在注入检查之前）。
    #[doc(hidden)]
    pub fn set_schema_probe_override(&self, outcome: Option<SchemaProbeOutcome>) {
        *self
            .inner
            .schema_probe_override
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = outcome;
    }

    /// #172/T7-R4：**官方 schema 探针的结论落进探测账本**（`capability = "schema"`）。
    ///
    /// 为什么要有这一层：`state` 行只说「这台 build 的**读链**有没有证据」，说不清
    /// 「这台 build 的**审批决策词**从哪来」。把 schema 探针的结论也记一行，
    /// 「build × 能力」的数据集才完整（后续人工提升 shipped 表时可回看依据）。
    ///
    /// 流程（幂等 + 只跑一次；S1 起先装持久证据，再跑探针）：
    /// 1. 自动适配关闭 → 直接返回（**活值门**：关闭后迟到的探针结论不得安装、
    ///    不得解锁兼容审批——设计 §3.3）；
    /// 2. 取探测目标（`probe_target_snapshot()` + `resolve_probe_key()`）：取不到
    ///    target → **直接返回，不记账**（无法归因的行宁可没有，也不能错记到别的
    ///    build 上）；
    /// 3. **同一完整指纹与连接代际已完成探测** → 直接返回；
    /// 4. **持久决策词证据命中 → 原地装回**（零 CLI 重跑、零重记账——重启恢复即此
    ///    路径；装回绑定当前身份，旧代际/旧指纹的行不安装）；
    /// 5. 跑探针（`probe_schema()` 内部已 3s 有界 + 临时目录用完即删；测试走注入
    ///    结论，绝不 spawn 真实 CLI）；
    /// 6. `Known(evidence)` → 装证据 + 决策词落持久表 + 记 `Probed` + **原地重发布
    ///    已跟随线程**（比首快照晚到也原地解锁已打开的审批卡）；`Unknown{error_code}`
    ///    → **不装证据**（审批保持「到桌面处理」）+ 记 `Inconclusive`（带错误码）。
    ///
    /// schema 内容指纹随结论写入账本，供审批词表归因。
    pub async fn ensure_schema_evidence(&self) {
        if !self.auto_adapt_enabled() {
            // 关闭 = 阻止兼容审批决策的取证与安装（已安装的在证值由 approval_policy
            // 的活值门即时压回空档，见下）。
            return;
        }
        // 归因：拿不到 build 目标就没有 probe_key——**不记账**（宁可缺行，不可错记）。
        let Some(target) = self.probe_target_snapshot() else {
            log::info!("codex-ipc schema: 未取到 build 目标（无法归因），不探不记账");
            return;
        };
        let epoch = target.epoch;
        let probe_key = self.resolve_probe_key(&target).await;
        let bound_target = self.probe_target_snapshot();
        if self.inner.epoch.load(Ordering::SeqCst) != epoch
            || !bound_target.as_ref().is_some_and(|current| {
                current.epoch == target.epoch
                    && current.platform == target.platform
                    && current.build == target.build
            })
        {
            return;
        }
        // 锁覆盖探测；取消时自动释放，且仅完成后标记已探测。
        let mut ran = self.inner.schema_probe_ran.lock().await;
        // S1：持久决策词证据命中 → **先于单飞检查**原地装回（零 CLI 重跑）。装回在
        // ran 之前：持久证据 = 成功证据，本轮 epoch 是否跑过 CLI 探针只约束 CLI
        // 重跑，不约束证据装回（「成功后一次不确定」不得遮住既有成功证据，设计
        // §3.2）。装回前复核身份：换代的持久行不属于本连接。
        if let Some(persisted) = self
            .probe_ledger()
            .as_ref()
            .and_then(|l| l.load_schema_evidence(&probe_key))
        {
            if self.inner.epoch.load(Ordering::SeqCst) != epoch
                || self.probe_target_snapshot() != bound_target
            {
                return; // 身份已变化：旧代际的持久证据不安装到新连接。
            }
            log::info!(
                "codex-ipc schema: key={probe_key} 持久决策词证据命中，零重跑装回（fingerprint={}）",
                persisted.fingerprint
            );
            *ran = Some((epoch, probe_key.clone()));
            // 终审 F2 测试缝：恢复分支同样暴露「检查后、装回前」窗口（生产直通）。
            self.run_schema_install_gate();
            // 装回绑定**取证时捕获的身份**（与最终检查同一份快照，含完整指纹）：
            // 窗口内换代 → 放弃装回（不发布旧档）。
            let captured = bound_target.clone().unwrap_or_else(|| target.clone());
            if !self.install_schema_evidence(
                &captured,
                SchemaEvidence {
                    fingerprint: persisted.fingerprint,
                    command_decisions: persisted.command_decisions,
                    file_decisions: persisted.file_decisions,
                },
                persisted.evidenced_at,
            ) {
                log::info!(
                    "codex-ipc schema: key={probe_key} 恢复装回时身份已换代，放弃（不装旧代际证据）"
                );
                return;
            }
            self.republish_all_projections().await;
            return;
        }
        if ran.as_ref() == Some(&(epoch, probe_key.clone())) {
            return;
        }
        let started = std::time::Instant::now();
        // 测试缝：注入结论时**不跑真实 CLI**（生产恒 None → 真跑）。
        let outcome = match self.schema_probe_override() {
            Some(injected) => injected,
            None => super::probe::schema_probe::probe_schema().await,
        };
        let duration_ms = started.elapsed().as_millis() as u64;
        if self.inner.epoch.load(Ordering::SeqCst) != epoch
            || self.probe_target_snapshot() != bound_target
        {
            return; // 身份已变化，拒收旧异步结果（也不记账）。
        }
        *ran = Some((epoch, probe_key.clone()));
        // 终审 F2 测试缝：在「最终身份检查通过后、安装前」暴露定序窗口（生产直通）。
        self.run_schema_install_gate();
        match outcome {
            SchemaProbeOutcome::Known(evidence) => {
                // §4.11 观测：结构化日志（打指纹与两个决策词列表；不记正文）。
                log::info!(
                    "codex-ipc schema: key={probe_key} fingerprint={} command={:?} file={:?} durationMs={duration_ms}",
                    evidence.fingerprint,
                    evidence.command_decisions,
                    evidence.file_decisions
                );
                let fingerprint = evidence.fingerprint.clone();
                let evidenced_at = chrono::Utc::now().timestamp_millis();
                // 终审 F2：安装绑定取证时捕获的身份（`bound_target` = 最终身份检查
                // 所比对的那份快照——含 resolve 后的完整指纹）；窗口内换代 → 不
                // 安装、不记账、不重发布（A 的结论不得错落到 B 的账上/解锁 B 的卡）。
                let captured = bound_target.clone().unwrap_or_else(|| target.clone());
                if !self.install_schema_evidence(&captured, evidence.clone(), evidenced_at) {
                    log::info!(
                        "codex-ipc schema: key={probe_key} 结论到达时身份已换代，拒收（不记账）"
                    );
                    return;
                }
                if let Some(ledger) = self.probe_ledger() {
                    // stage 记 P3：账本的 `probe_stage` 只有 P0–P3 词表，schema 探针
                    // 属「读链末端的能力取证」，归入 P3（不改 DAO 的词表）。
                    ledger.record(
                        &probe_key,
                        CAP_SCHEMA,
                        &ProbeOutcome::Probed {
                            stage: ProbeStage::P3,
                            revision: None,
                            duration_ms,
                        },
                        // 官方 schema 的内容指纹（文件名+大小的 sha256）：让「build × 能力」
                        // 数据集能追到具体 schema 版本
                        Some(&fingerprint),
                    );
                    // S1：决策词**持久**保存（只存指纹重建不了词，设计 §3.2）——
                    // 重启后零 CLI 重跑恢复审批档。
                    ledger.store_schema_evidence(&probe_key, &evidence, evidenced_at);
                }
                // S1：比首快照晚到也要原地解锁——已跟随线程立即重发布新审批档。
                self.republish_all_projections().await;
            }
            SchemaProbeOutcome::Unknown { error_code } => {
                // 拿不到就保持关闭（审批卡走「到桌面处理」），不重试、不猜。
                log::info!(
                    "codex-ipc schema: key={probe_key} 未取证（{error_code}），审批保持关闭"
                );
                if let Some(ledger) = self.probe_ledger() {
                    ledger.record(
                        &probe_key,
                        CAP_SCHEMA,
                        &ProbeOutcome::Inconclusive {
                            stage: ProbeStage::P3,
                            error_code,
                            duration_ms,
                        },
                        // 未取证 → 没有指纹可给
                        None,
                    );
                }
            }
        }
    }

    /// S1：把当前策略下已跟随线程的投影**原地重发布**（成功证据加载/更新通知）。
    ///
    /// 消费方 = `subscribe()` 的广播（SSE thread/events 与队列调度同源）：schema
    /// 证据安装/恢复、只读探测通过都会走这里，让已打开的审批卡与「已适配」状态
    /// **不需要重新进入会话**即更新（设计 §3.4「不能出现第一次进入禁用、重新进入
    /// 才解锁」）。无镜像的 key 跳过（不发布 stale 空投影）。
    /// A2.2/T8：remote 装配的 observed 刷新回调也经此重发布。
    pub(crate) async fn republish_all_projections(&self) {
        for key in followed_keys(self).await {
            if !self.has_mirror(&key).await {
                continue;
            }
            let p = self.projection(&key).await;
            // 复审 round 4（V3）：观察被后续发布越过 → 重观察（见 refresh 的
            // 内容版本/传输顺序分离论证）。
            let p = self.refresh_if_projection_stale(&key, p).await;
            // 复审 round 5（W1/V3 收口）测试缝：**检查（refresh）已通过、最终发布
            // 序号尚未取得**的定序窗（生产恒 None 直通）。
            self.run_republish_publish_gate();
            // 复审 round 5（W1）：发布走全入口统一的内容版本协议——CAS 预留；
            // 窗内被并发发布越过 → 重观察后再预留（round 4 的 refresh 只是前置
            // 快速路径，强制边界在预留这一步）。
            self.publish_fresh_projection(&key, p).await;
        }
    }

    /// 复审 round 4（V3）：**内容版本轴与传输顺序分离**的重发布守卫。
    ///
    /// `p.local_seq` = 投影内容生成（镜像临界区盖章）时观察到的版本（
    /// `seal_snapshot_seq`）；`projection_seq` 当前头 = 本 adapter 已发布到的
    /// 位置。两者相等 = 盖章以来无任何发布，观察仍是最新的——发布点分配新序号
    /// 是合法的内容版本推进（终审 F5 的穿透语义保持）。**小于**头 = 本观察已被
    /// 后续发布越过（典型：定序窗内设置翻转 + 新策略发布完成）——旧 payload 若
    /// 照旧发布，`publish_event` 会按发送时间重赋更大序号，「发送得晚」被当成
    /// 「内容更新」：SSE supersedes 判它覆盖新状态（迟到旧启用按钮压回禁用卡，
    /// Desktop 静默后长期停留旧策略）。此时**丢弃旧观察、重新观察**：新内容的
    /// 盖章即当前头，序号分配表示的是实际观察到的状态而非发送时刻；旧 payload
    /// 不取得覆盖新状态的资格，也不伪造 Desktop revision。无新增锁（两次
    /// atomic load）。
    ///
    /// 复审 round 5（W1/V3 收口）：round 4 的检查与发布仍是两步——检查通过后
    /// 到取号之间的窗口依然裸奔。**强制边界收敛到发布点的 CAS 预留**
    /// （`reserve_publish_seq`，见 `publish_fresh_projection`）；本检查保留为
    /// 前置快速路径（少一次注定失败的预留 + 缝窗口语义不变）。
    async fn refresh_if_projection_stale(
        &self,
        key: &ThreadKey,
        p: ThreadProjection,
    ) -> ThreadProjection {
        let head = self.inner.projection_seq.load(Ordering::SeqCst);
        if p.local_seq >= head {
            return p;
        }
        self.projection(key).await
    }

    /// 终审 F2 测试缝：注入「最终检查后、安装前」的回调（生产恒 `None` 直通）。
    #[doc(hidden)]
    pub fn set_schema_install_gate(&self, gate: Option<Box<dyn Fn() + Send + Sync>>) {
        *self
            .inner
            .schema_install_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = gate;
    }

    /// 跑一次安装前测试缝（生产恒 None → 零开销直通）。
    fn run_schema_install_gate(&self) {
        if let Some(g) = self
            .inner
            .schema_install_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            g();
        }
    }

    /// 复审 round 3（T3）测试缝注入 ×3（生产恒 `None` 直通；语义见字段注释）。
    #[doc(hidden)]
    pub fn set_projection_presnapshot_gate(
        &self,
        gate: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
    ) {
        *self
            .inner
            .projection_presnapshot_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = gate;
    }

    #[doc(hidden)]
    pub fn set_projection_sealed_gate(&self, gate: Option<std::sync::Arc<dyn Fn() + Send + Sync>>) {
        *self
            .inner
            .projection_sealed_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = gate;
    }

    #[doc(hidden)]
    pub fn set_fresh_snapshot_gate(&self, gate: Option<std::sync::Arc<dyn Fn() + Send + Sync>>) {
        *self
            .inner
            .fresh_snapshot_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = gate;
    }

    /// 复审 round 4（V3）测试缝注入（生产恒 `None` 直通；语义见字段注释）。
    #[doc(hidden)]
    pub fn set_republish_publish_gate(&self, gate: Option<std::sync::Arc<dyn Fn() + Send + Sync>>) {
        *self
            .inner
            .republish_publish_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = gate;
    }

    /// 复审 round 5（W1/V3 收口）测试缝注入（生产恒 `None` 直通；语义见字段注释）。
    #[doc(hidden)]
    pub fn set_state_publish_gate(&self, gate: Option<std::sync::Arc<dyn Fn() + Send + Sync>>) {
        *self
            .inner
            .state_publish_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = gate;
    }

    /// 复审 round 6（Q1）测试缝注入（生产恒 `None` 直通；语义见字段注释）。
    /// 参数 = 路径标签（`state_changed` / `publish_projection` /
    /// `client_status_changed` / `mark_all_mirrors_stale`）。
    #[doc(hidden)]
    pub fn set_caps_observe_gate(&self, gate: Option<CapsObserveGate>) {
        *self
            .inner
            .caps_observe_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = gate;
    }

    /// 复审 round 6（Q1-W1 收口）测试缝注入（生产恒 `None` 直通；语义见字段注释）。
    #[doc(hidden)]
    pub fn set_pause_reserve_gate(&self, gate: Option<std::sync::Arc<dyn Fn() + Send + Sync>>) {
        *self
            .inner
            .pause_reserve_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = gate;
    }

    /// 复审 round 7（Q1）测试缝注入（生产恒 `None` 直通；语义见字段注释）。
    #[doc(hidden)]
    pub fn set_pause_observe_gate(&self, gate: Option<std::sync::Arc<dyn Fn() + Send + Sync>>) {
        *self
            .inner
            .pause_observe_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = gate;
    }

    fn run_projection_presnapshot_gate(&self) {
        // 先取出、释放缝锁、后调用——缝回调可再入取快照路径（触发重发布等），
        // 持锁调用会自锁死。
        let g = self
            .inner
            .projection_presnapshot_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(g) = g.as_ref() {
            g();
        }
    }

    fn run_projection_sealed_gate(&self) {
        let g = self
            .inner
            .projection_sealed_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(g) = g.as_ref() {
            g();
        }
    }

    fn run_fresh_snapshot_gate(&self) {
        let g = self
            .inner
            .fresh_snapshot_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(g) = g.as_ref() {
            g();
        }
    }

    /// 复审 round 4（V3）：跑一次重发布发布缝（生产恒 None → 零开销直通）。
    fn run_republish_publish_gate(&self) {
        let g = self
            .inner
            .republish_publish_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(g) = g.as_ref() {
            g();
        }
    }

    /// 复审 round 5（W1）：跑一次 state-changed 发布缝（生产恒 None → 零开销直通）。
    fn run_state_publish_gate(&self) {
        let g = self
            .inner
            .state_publish_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(g) = g.as_ref() {
            g();
        }
    }

    /// 复审 round 6（Q1）：跑一次 caps 观察边界缝（生产恒 None → 零开销直通）。
    /// 先取出、释放缝锁、后调用——缝回调内可再入发布/取快照路径（伙伴重发布），
    /// 持锁调用会自锁死（T3 缝同款纪律）。
    fn run_caps_observe_gate(&self, path: &'static str) {
        let g = self
            .inner
            .caps_observe_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(g) = g.as_ref() {
            g(path);
        }
    }

    /// 复审 round 6（Q1-W1 收口）：跑一次暂停 tracker 预留缝（生产恒 None 直通）。
    fn run_pause_reserve_gate(&self) {
        let g = self
            .inner
            .pause_reserve_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(g) = g.as_ref() {
            g();
        }
    }

    /// 复审 round 7（Q1）：跑一次暂停重发布观察缝（生产恒 None → 零开销直通）。
    /// 先取出、释放缝锁、后调用（缝回调可阻塞等待伙伴动作，持锁调用会自锁死）。
    fn run_pause_observe_gate(&self) {
        let g = self
            .inner
            .pause_observe_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(g) = g.as_ref() {
            g();
        }
    }

    /// 取出测试缝注入的 schema 探针结论（生产恒 `None`）。
    fn schema_probe_override(&self) -> Option<SchemaProbeOutcome> {
        self.inner
            .schema_probe_override
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 当前生效的**审批决策策略**（服务端单一来源）：
    ///
    /// * 有真机证据（shipped profile 的 `command` 能力）→ `accept` + `decline`；
    /// * 未知 build 但 schema 已取证、且两个词都在 → `accept` + `cancel`；
    /// * 其余 → 空（卡片只显示「到桌面处理」，且 `respond` 拒发）。
    pub fn approval_policy(&self) -> super::pending::DecisionPolicy {
        if self.current_caps().command {
            return super::pending::DecisionPolicy::evidence();
        }
        // S1（设计 §3.3）：自动适配关闭 → 兼容审批决策一并关闭（已验证 build 的
        // 证据档已在上面返回，不受影响）；**缓存事实**门——本方法在镜像临界区内
        // 被消费（T8：临界区不读 DB），事实在投影入口锁外刷新（A6 终审回归修复）；
        // 关闭后迟到的 schema 结果同样不得恢复未知版本操作。
        if !self.adapt_enabled_cached() {
            return super::pending::DecisionPolicy::default();
        }
        let evidence = self
            .inner
            .schema_evidence
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        match evidence {
            Some((epoch, target, ev, _))
                if epoch == self.inner.epoch.load(Ordering::SeqCst)
                    && target == self.probe_target_snapshot() =>
            {
                {
                    // R09：按 schema **实际词表**逐类构造（命令策略不再覆盖文件策略）。
                    let words = |allows: &dyn Fn(&str) -> bool| {
                        [
                            super::pending::DECISION_ACCEPT,
                            super::pending::DECISION_DECLINE,
                            super::pending::DECISION_CANCEL,
                        ]
                        .into_iter()
                        .filter(|word| allows(word))
                        .map(str::to_string)
                        .collect::<Vec<_>>()
                    };
                    // 命令侧沿用既有已核验口径（未知 build 不开 decline：语义差异会
                    // 让用户误以为"拒绝后回合继续"）；文件侧按 R09 采用 schema 实际词
                    // （含 decline 才能表达"拒绝但继续"）。
                    let command = words(&|word| {
                        ev.command_allows(word)
                            && (word == super::pending::DECISION_ACCEPT
                                || word == super::pending::DECISION_CANCEL)
                    });
                    let file = words(&|word| ev.file_allows(word));
                    // 至少要有 accept 才开放该类的任何决策（否则空策略）。
                    let keep = |mut list: Vec<String>| {
                        if list
                            .iter()
                            .any(|word| word == super::pending::DECISION_ACCEPT)
                        {
                            list
                        } else {
                            list.clear();
                            list
                        }
                    };
                    super::pending::DecisionPolicy::schema_with_words(keep(command), keep(file))
                }
            }
            _ => super::pending::DecisionPolicy::default(),
        }
    }

    /// 当前连接的 profile（R3 动态值；clone 出短临界区）。
    /// H02：注入设备有效性只读源（生产 = 配对表同库查询）。
    #[doc(hidden)]
    pub fn set_device_valid_source(&self, source: Option<DeviceValidSource>) {
        *self
            .inner
            .device_valid_source
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = source;
    }

    fn device_is_valid(&self, device_id: &str) -> bool {
        self.inner
            .device_valid_source
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|check| check(device_id))
    }

    /// H01 测试缝：覆盖当前包内容 SHA（生产不调用）。
    #[doc(hidden)]
    pub fn set_package_sha_override(&self, sha: Option<String>) {
        *self
            .inner
            .package_sha_override
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = sha;
    }

    /// H01：当前**完整目标**（probe key + 包内容 SHA）；任一缺失 → 无目标（不授权）。
    pub(crate) fn observed_target(
        &self,
    ) -> Option<crate::services::codex_desktop_ipc::capability::ObservedTarget> {
        let probe_key = self.observed_probe_key()?;
        let current_epoch = self.inner.epoch.load(std::sync::atomic::Ordering::SeqCst);
        let sha = self
            .inner
            .package_sha_override
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .or_else(|| {
                self.inner
                    .package_sha
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_ref()
                    .filter(|identity| {
                        identity.epoch == current_epoch && identity.probe_key == probe_key
                    })
                    .map(|identity| identity.sha256.clone())
            })?;
        Some(
            crate::services::codex_desktop_ipc::capability::ObservedTarget {
                probe_key,
                package_sha256: sha,
            },
        )
    }

    /// H02 测试缝：写边界复核会合（生产不调用）。
    #[doc(hidden)]
    pub fn set_interaction_recheck_barrier(&self, barrier: Option<Arc<std::sync::Barrier>>) {
        *self
            .inner
            .recheck_barrier
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = barrier;
    }

    /// H02 测试缝：复核是否已到达（有界轮询用）。
    #[doc(hidden)]
    pub fn interaction_recheck_reached(&self) -> bool {
        self.inner
            .recheck_reached
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// H02：写边界复核的会合（生产恒 None → 直通）。
    fn run_interaction_recheck_gate(&self) {
        let barrier = self
            .inner
            .recheck_barrier
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(barrier) = barrier {
            self.inner
                .recheck_reached
                .store(true, std::sync::atomic::Ordering::SeqCst);
            let _ = barrier.wait();
            self.inner
                .recheck_reached
                .store(false, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// H01：当前观察目标的 probe key（无则 None——成功证据不跨目标复用）。
    pub(crate) fn observed_probe_key(&self) -> Option<String> {
        if let Some(key) = self
            .inner
            .probe_key_override
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            return Some(key);
        }
        self.inner
            .probe_target
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(|target| target.key.clone())
    }

    fn current_profile(&self) -> ProtocolProfile {
        self.inner.profile.lock().expect("profile lock").clone()
    }

    /// 更新当前 profile（同步短临界区；guard 不进入 async 栈帧）。
    fn set_profile(&self, profile: ProtocolProfile) {
        *self.inner.profile.lock().expect("profile lock") = profile;
        self.inner
            .static_gate_version
            .fetch_add(1, Ordering::SeqCst);
    }

    fn current_caps(&self) -> CapabilitySet {
        self.current_profile().capabilities
    }

    /// 本 build 的能力基线（能力四档的来源；R3：读当前连接的动态 profile，
    /// 无连接/未知 build → closed）。
    pub fn capabilities(&self) -> CapabilitySet {
        self.current_caps()
    }

    /// 终审 Gate F Major 2：**投影用有效 caps**——设置活门并入投影：关闭自动适配
    /// 且未知 build（compat 档，证据级别 Unverified）→ send 压 false →
    /// availability 翻 read_only（兼容档在场时 caps.send=true 是**连接时装入**的
    /// 档位，活门翻转必须即刻生效——与 [`Self::send_gate_static`] Unverified 活值
    /// 回撤同源同语义；重开由同一活值自动翻回，无特判）。已验证 build（Shipped）
    /// 不受开关连带影响（F3/F9/T6 语义保持：按已验证能力运行）。仅用于**投影**
    /// 位点（availability/可尝试呈现）；协议能力检查（start_turn 等）仍用
    /// [`Self::current_caps`]。
    fn effective_projection_caps(&self) -> CapabilitySet {
        // A6 终审回归修复：镜像临界区消费 → 缓存事实（入口锁外已刷新）。
        let mut caps = self.current_caps();
        let profile = self.current_profile();
        if !self.adapt_enabled_cached()
            && profile.evidence == super::profile::EvidenceLevel::Unverified
            && caps.send
        {
            caps.send = false;
        }
        caps
    }

    /// S2 正名（原 `build_send_verified`）：最近一次成功建连档位的 send 能力位
    /// 快照（`None` 视为 false）。**不表达「已验证」**——未知 build 兼容档同样记
    /// true；语义与消费者见 [`AdapterInner.profile_send_capable`] 注释。
    pub fn profile_send_capable(&self) -> bool {
        self.profile_send_capable_opt().unwrap_or(false)
    }

    /// **本连接档位的发送能力是否已取证**（严格判据）。
    ///
    /// 与 [`Self::profile_send_capable`] 的区别：后者是「最近一次建连档位的 send
    /// 位快照」，未知 build 的兼容档同样为 true；本方法要求证据档为**已取证**
    /// （`Shipped`）且该档位 `send` 为真。供总纲 D24(d)「IPC 发送能力已证」使用。
    ///
    /// 读「最近一次成功建连的证据档」而非当前 profile：断链会把当前 profile 回落
    /// `closed`，但已取证 build 的档位历史不得因此失忆（与 DTO 的 shipped 判定同源）。
    pub fn send_capability_proven(&self) -> bool {
        self.last_resolved_evidence_opt() == Some(super::profile::EvidenceLevel::Shipped)
            && self.profile_send_capable_opt() == Some(true)
    }

    /// 同上的 `Option` 形态（`None` = 本进程还没成功建连过；send_gate_static 用它
    /// 区分「从未取证」与「取证过但档位无写」）。
    pub fn profile_send_capable_opt(&self) -> Option<bool> {
        *self
            .inner
            .profile_send_capable
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Gate A #2：最近一次成功建连的证据档（DTO「已取证」的 shipped 判定来源；
    /// 不随断链回落——断链只回落当前 profile，不失忆档位历史）。
    fn last_resolved_evidence_opt(&self) -> Option<super::profile::EvidenceLevel> {
        *self
            .inner
            .last_resolved_evidence
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// **S2 可发送判据（静态部分，单点）**——send-info 与 session-send 的服务端门
    /// 同源消费（实时守卫见 `send_gate_snapshot` / router 两道门）。
    ///
    /// * shipped 证据档：按证据位（已验证 build 恒按证据，自动适配不放开也不收紧）；
    /// * 判死档（closed）：不可尝试；若快照显示该 build 档位带写（已取证 build 的
    ///   瞬时断链）返回 `capability_unavailable`，否则 `capability_unverified`；
    /// * 未知 build（兼容档/只读档/未验证档）：自动适配开 = 可按协议守卫尝试
    ///   （发送本身提供写证据，设计 §3.3）；关 = 不可尝试。
    ///
    /// `Err(code)` = 不可尝试及其理由码；`Ok(())` = 可尝试（仍需实时守卫放行）。
    /// 终审 Blocker 5：**投影路径**专用（镜像锁内调用）——未知 build 档读
    /// 本帧固定的内存事实 `adapt_enabled_cached()`，与 `effective_operations`
    /// 的求值依据同一版事实（不再在锁内二次活读设置 DB，也不出现「Send 撤了
    /// 但审批仍按旧值放开」的同帧矛盾）。
    ///
    /// 写边界/DTO 仍用 [`Self::send_gate_static`]（活值，F4 合同）。
    fn send_gate_static_cached(&self) -> Result<(), &'static str> {
        let profile = self.current_profile();
        match profile.evidence {
            super::profile::EvidenceLevel::Closed => {
                if self.profile_send_capable_opt() == Some(true) {
                    Err("capability_unavailable")
                } else {
                    Err("capability_unverified")
                }
            }
            super::profile::EvidenceLevel::Shipped => {
                if profile.capabilities.send {
                    Ok(())
                } else {
                    Err("capability_unverified")
                }
            }
            super::profile::EvidenceLevel::Unverified => {
                if self.adapt_enabled_cached() {
                    Ok(())
                } else {
                    Err("capability_unverified")
                }
            }
        }
    }

    pub fn send_gate_static(&self) -> Result<(), &'static str> {
        let profile = self.current_profile();
        match profile.evidence {
            super::profile::EvidenceLevel::Closed => {
                if self.profile_send_capable_opt() == Some(true) {
                    Err("capability_unavailable")
                } else {
                    Err("capability_unverified")
                }
            }
            super::profile::EvidenceLevel::Shipped => {
                if profile.capabilities.send {
                    Ok(())
                } else {
                    Err("capability_unverified")
                }
            }
            super::profile::EvidenceLevel::Unverified => {
                // Gate A #1：自动适配关 = **活值**阻止未知 build 普通发送（设计
                // §3.3）——兼容档连接在场（caps.send=true）不构成豁免：档位是连接
                // 时装入的，开关翻转必须即刻生效。与 DTO `attemptable.send` 的活值
                // 回撤同源同答案（send-info 与 DTO 不得给出相反结论）。
                if self.auto_adapt_enabled() {
                    Ok(())
                } else {
                    Err("capability_unverified")
                }
            }
        }
    }

    // ========================================================
    // S1：自动适配门 + 读链证据旗标 + 适配状态 DTO
    // ========================================================

    /// 终审 F4 测试/装配缝：注入**写边界守卫**（生产 = remote 层的撤销标记读取 +
    /// 兼容许可活值；`None` = 恒放行，适配器单测不依赖 DB）。守卫在 dispatch 进
    /// writer 队列前调用——「已过上层检查但帧未写」的在飞动作在此与人工继续
    /// 原子竞争（同一持久撤销标记）。锁纪律：std::Mutex 短临界区取 Arc 后即释锁
    /// 再调用（闭包内自取 DB 锁，不与 adapter 锁嵌套）。
    #[doc(hidden)]
    pub fn set_write_guard(&self, guard: Option<WriteGuardFn>) {
        *self
            .inner
            .write_guard
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = guard;
    }

    /// 终审 F4 测试缝探针：是否有任务正停在 write guard（测试轮询替代固定睡眠）。
    #[doc(hidden)]
    pub fn write_guard_gate_reached(&self) -> bool {
        self.inner.write_guard_reached.load(Ordering::SeqCst)
    }

    /// 夹具缝（仅 debug 构建/测试装配）：抑制随帧下发的 `first_write_deadline`，
    /// 使「Router 已结算、FrameCmd 仍停在被控 poll_write」的窗口可被构造
    /// （N03 起该截止与收尾预算同一绝对时刻，生产语义下窗口不存在）。
    /// **不随 release 产物发布**（2026-12-04 T04 技术裁决：可改变异步截止的开关
    /// 不得留在生产树；集成测试按 dev profile 编译仍可使用）。
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn set_suppress_frame_first_write_deadline_for_tests(&self, suppress: bool) {
        self.inner
            .suppress_frame_first_write_deadline
            .store(suppress, Ordering::SeqCst);
    }

    /// 随帧首写截止的装配点：夹具缝按开关抑制；release 恒原样下传（该开关在生产
    /// 构建中不存在）。
    #[cfg(debug_assertions)]
    fn frame_first_write_deadline(
        &self,
        deadline: Option<tokio::time::Instant>,
    ) -> Option<tokio::time::Instant> {
        if self
            .inner
            .suppress_frame_first_write_deadline
            .load(Ordering::SeqCst)
        {
            None
        } else {
            deadline
        }
    }

    #[cfg(not(debug_assertions))]
    fn frame_first_write_deadline(
        &self,
        deadline: Option<tokio::time::Instant>,
    ) -> Option<tokio::time::Instant> {
        deadline
    }

    /// 终审 F4 测试缝：注入写边界守卫**调用前**的等待（生产恒 None）。
    #[doc(hidden)]
    pub fn set_write_guard_gate(&self, gate: Option<Arc<tokio::sync::Notify>>) {
        *self
            .inner
            .write_guard_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = gate;
    }

    /// 终审 R2：现行连接的**写右判定**注入（生产在 ensure_connection 后由 remote
    /// 层设置一次；测试经本缝在现行连接上注入/清除）。`None` = 清除。
    /// 终审 R2（同步源 setter）：只写判定源字段（后续新连接 spawn 时继承转发）。
    /// 用于同步装配（`with_parts`）——不可在运行中连接上直接生效；需要即时转发
    /// 请用 async 版 [`Self::set_write_right_check`]。
    #[doc(hidden)]
    pub(crate) fn set_write_right_check_source(
        &self,
        check: Option<crate::services::codex_control::WriteGuardVerdictChecker>,
    ) {
        *self
            .inner
            .write_right_check
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = check;
    }

    /// 复审 R-T1（同步源 setter）：只写 claim 源字段（后续新连接 spawn 时继承
    /// 转发）——与 [`Self::set_write_right_check_source`] 同款装配纪律。
    #[doc(hidden)]
    pub(crate) fn set_write_right_claim_source(
        &self,
        claim: Option<crate::services::codex_control::WriteRightClaim>,
    ) {
        *self
            .inner
            .write_right_claim
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = claim;
    }

    /// 复审 R-T4（同步源 setter）：队列暂停事实源——remote 层在 `with_parts`
    /// 装配（读持久暂停行是否存在）；投影盖章与 republish 消费。
    #[doc(hidden)]
    pub(crate) fn set_queue_pause_source(&self, source: Option<QueuePauseSource>) {
        *self
            .inner
            .queue_pause_source
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = source;
    }

    #[doc(hidden)]
    pub async fn set_write_right_check(
        &self,
        check: Option<crate::services::codex_control::WriteGuardVerdictChecker>,
    ) {
        let conn = self.inner.conn.lock().await.clone();
        if let Some(conn) = conn {
            conn.set_write_right_check(check);
        }
    }

    /// J01 测试缝：异步组复核之后、最终 claim 之前的 gate。
    #[doc(hidden)]
    pub async fn set_final_claim_gate_for_tests(&self, gate: Option<Arc<tokio::sync::Notify>>) {
        let conn = self.inner.conn.lock().await.clone();
        if let Some(conn) = conn {
            conn.set_final_claim_gate(gate);
        }
    }

    /// Task7 测试缝（仅 debug 构建）：真实 Claimed 后置停点门（元组 = action_id
    /// 精确过滤 / entered / release；默认 None）。转接现行连接的同名默认关闭字段。
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub async fn set_claim_granted_gate_for_tests(
        &self,
        gate: Option<(String, Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>,
    ) {
        let conn = self.inner.conn.lock().await.clone();
        if let Some(conn) = conn {
            conn.set_claim_granted_gate(gate);
        }
    }

    #[doc(hidden)]
    pub async fn final_claim_gate_reached(&self) -> bool {
        let conn = self.inner.conn.lock().await.clone();
        conn.map(|conn| conn.final_claim_gate_reached())
            .unwrap_or(false)
    }

    /// 终审 R2 测试缝：现行连接的 writer 定序门注入/清除。
    #[doc(hidden)]
    pub async fn set_write_right_gate_for_tests(&self, gate: Option<Arc<tokio::sync::Notify>>) {
        let conn = self.inner.conn.lock().await.clone();
        if let Some(conn) = conn {
            conn.set_write_right_gate(gate);
        }
    }

    /// 复审 R-T1 测试缝：现行连接的 claim 注入/清除（DB 读失败反例等）。
    #[doc(hidden)]
    pub async fn set_write_right_claim_for_tests(
        &self,
        claim: Option<crate::services::codex_control::WriteRightClaim>,
    ) {
        let conn = self.inner.conn.lock().await.clone();
        if let Some(conn) = conn {
            conn.set_write_right_claim(claim);
        }
    }

    /// 终审 R2 测试缝探针：writer 是否停在现行连接的写右判定前。
    #[doc(hidden)]
    pub async fn write_right_gate_reached_for_tests(&self) -> bool {
        let conn = self.inner.conn.lock().await.clone();
        conn.is_some_and(|c| c.write_right_gate_reached())
    }
    /// 终审 F4：写边界守卫的读取（None = 放行；见 [`AdapterInner.write_guard`]）。
    /// 测试缝：守卫闭包调用前若注入了等待门则先等待（固定「判定前交错」）。
    fn write_guard_verdict(
        &self,
        action_id: &str,
        compat: bool,
    ) -> crate::services::codex_control::WriteGuardVerdict {
        let guard = self
            .inner
            .write_guard
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        match guard {
            Some(g) => g(action_id, compat),
            None => crate::services::codex_control::WriteGuardVerdict::Allow,
        }
    }

    /// S1 测试/装配缝：注入「自动适配」设置的**活值**读取闭包（生产 = remote 层的
    /// settings 读取；`None` = 恒开，适配器单测不依赖 DB）。契约见
    /// [`AdapterInner.auto_adapt_gate`]。
    #[doc(hidden)]
    pub fn set_auto_adapt_gate(&self, gate: Option<Arc<dyn Fn() -> bool + Send + Sync>>) {
        *self
            .inner
            .auto_adapt_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = gate;
        self.inner
            .static_gate_version
            .fetch_add(1, Ordering::SeqCst);
        // A2.2/T8：门即事实源——装配/换缝后同步刷新内存事实一次，未装载缺省
        // 不再参与后续求值（测试缝直接 set gate 的语义与生产 notify 入口一致）。
        self.refresh_adapt_fact();
    }

    /// S3：注入连接级参数（受控时间测试收窄超时/槽位容量；生产恒缺省常量）。
    #[doc(hidden)]
    pub fn set_conn_tuning(&self, tuning: super::connection::ConnTuning) {
        *self
            .inner
            .conn_tuning
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = tuning;
    }

    fn conn_tuning(&self) -> super::connection::ConnTuning {
        *self
            .inner
            .conn_tuning
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// S3：迟到槽位注册表（生产消费口 = [`Self::take_ready_late_results`]；
    /// 测试可直接注入/检查）。
    pub fn late_registry(&self) -> Arc<super::late::LateSlotRegistry> {
        self.inner.late.clone()
    }

    /// S3：排空全部已捕获的迟到结果（后台对账兜底消费口；等待者丢失/收尾已结束的
    /// 迟到证据由此归还原动作）。
    pub async fn take_ready_late_results(&self) -> Vec<super::late::LateResult> {
        self.inner.late.take_ready()
    }

    /// 【Gate B 复审】定向消费：只取指定 action 的成熟迟到结论（只读核对步骤②
    /// 专用——异动作证据留给调度循环对账，核对预算不被软化）。
    pub async fn take_ready_late_results_for(
        &self,
        action_id: &str,
    ) -> Vec<super::late::LateResult> {
        self.inner.late.take_ready_for(action_id)
    }

    /// 自动适配生效值（缺省开；活值——开关翻转即刻约束新的探测/安装/审批档）。
    /// A2.2/T8：自动适配生效值改读**内存事实**——活值门闭包（可能读设置 DB）
    /// 不再被镜像临界区内的 caps/policy 求值调用。事实未装载 → 缺省开（既有
    /// 缺省语义）并后台刷新一次（去重）；变化点（toggle 的 notify）同步刷新。
    /// A6 终审回归修复：活值门恢复**同步直读**（写边界/DTO/取证门等全部非临
    /// 界区消费点保持旧时序语义——`f4_auto_adapt_off_must_reread_live_gate_...`
    /// 与六个 R3 失败用例的合同面）。镜像临界区内的消费点改用
    /// [`Self::adapt_enabled_cached`]（见各站点注释；T8：临界区不读 DB）。
    fn auto_adapt_enabled(&self) -> bool {
        self.auto_adapt_gate_read().unwrap_or(true)
    }

    /// A2.2/T8：镜像临界区内的自动适配生效值——只读内存事实（缺省开）。
    /// 事实在投影/发布/写门入口（锁外）经 [`Self::refresh_adapt_fact`] 同步刷新。
    fn adapt_enabled_cached(&self) -> bool {
        self.inner
            .adapt_fact
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .1
            .unwrap_or(true)
    }

    /// A2.2/T8：变化点同步刷新自动适配事实（notify 入口；闭包单次调用）。
    /// A2/M4：gate 锁只用于取闭包（闭包可能读设置 DB，不得持锁调用）；
    /// 读取世代在取值前登记，迟到读不覆盖新读。
    /// 已知开关新值直接落内存事实并推进代际与 `static_gate_version`（纯内存短锁，零 DB 读）。
    fn apply_adapt_fact_known(&self, value: bool) {
        let mut reads = self
            .inner
            .adapt_fact_reads
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *reads += 1;
        drop(reads);
        let mut fact = self
            .inner
            .adapt_fact
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if fact.1 != Some(value) {
            fact.0 = fact.0.wrapping_add(1);
            fact.1 = Some(value);
            self.inner
                .static_gate_version
                .fetch_add(1, Ordering::SeqCst);
        }
    }

    pub(crate) fn refresh_adapt_fact(&self) {
        // 终审 M2：**先登记读世代、再克隆闭包**——换源（set_auto_adapt_gate）
        // 会推进世代，旧闭包因此拿不到「更新」的号（旧实现先 clone 再登记，
        // 换源时旧闭包反而取得较新号）。
        let generation = {
            let mut reads = self
                .inner
                .adapt_fact_reads
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            *reads += 1;
            *reads
        };
        let gate = self
            .inner
            .auto_adapt_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(gate) = gate else {
            // 终审 M2：换到 None（卸载门）——使旧缓存失效，而不是保留旧值。
            let mut fact = self
                .inner
                .adapt_fact
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let current_reads = self
                .inner
                .adapt_fact_reads
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if *current_reads == generation {
                drop(current_reads);
                if fact.1.is_some() {
                    fact.0 = fact.0.wrapping_add(1);
                    fact.1 = None;
                    self.inner
                        .static_gate_version
                        .fetch_add(1, Ordering::SeqCst);
                }
            }
            return;
        };
        let value = gate();
        let mut fact = self
            .inner
            .adapt_fact
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let current_reads = self
            .inner
            .adapt_fact_reads
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if *current_reads != generation {
            return;
        }
        drop(current_reads);
        if fact.1 != Some(value) {
            fact.0 = fact.0.wrapping_add(1);
            fact.1 = Some(value);
            self.inner
                .static_gate_version
                .fetch_add(1, Ordering::SeqCst);
        }
    }

    /// A2.2/T8：活值门闭包单次调用（供后台刷新的阻塞池使用）。
    fn auto_adapt_gate_read(&self) -> Option<bool> {
        self.inner
            .auto_adapt_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|g| g())
    }

    /// 读链成功证据是否对**当前**连接代际 + build 目标成立（S1；不查账本、纯内存）。
    fn state_evidence_current(&self) -> bool {
        let slot = self
            .inner
            .state_evidence
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(ev) = slot else {
            return false;
        };
        match self.probe_target_snapshot() {
            Some(t) => {
                t.epoch == ev.epoch
                    && t.platform == ev.platform
                    && t.build == ev.build
                    && (t.key.is_none() || ev.key.is_none() || t.key == ev.key)
            }
            None => false,
        }
    }

    /// 在当前连接代际 + build 目标下确立读链成功证据（探测通过 / 测试直调时用；
    /// 目标已换代时静默丢弃——旧代际证据不跨代安装）。
    ///
    /// **锁纪律**：本方法会取 `probe_target` 锁做身份复核——**不得**在
    /// [`Self::with_current_probe_target`] 的闭包里调用（那把锁已被闭包外层持有，
    /// `std::sync::Mutex` 不可重入，同线程再取即自锁死）；身份守卫内的调用点
    /// （账本命中）用 [`Self::store_state_evidence`]。
    fn mark_state_evidenced(&self, target: &ProbeTarget) {
        let current = self.probe_target_snapshot();
        let still_current = self.inner.epoch.load(Ordering::SeqCst) == target.epoch
            && current.as_ref().is_some_and(|t| {
                t.epoch == target.epoch && t.platform == target.platform && t.build == target.build
            });
        if still_current {
            self.store_state_evidence(target);
        }
    }

    /// S1：无复核写旗标——**只**取 `state_evidence` 锁。调用方必须已在身份守卫内
    /// （`with_current_probe_target` 闭包已复核过代际与 build 目标）。
    fn store_state_evidence(&self, target: &ProbeTarget) {
        *self
            .inner
            .state_evidence
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(target.clone());
    }

    /// S1：**适配状态 DTO**（权威形状见 `adapt_status::CodexAdaptStatus`；S2/S5/R1
    /// 只消费它）。`auto_adapt_explicit` = 新设置的用户显式选择（`None` = 从未写过
    /// → 缺省开；生效值在 DTO 内单点计算）。
    ///
    /// 只读：不查账本写路径、不建连、不发帧；账本读两次（state/send 行）+ 一次
    /// 指纹解析（同 build 已缓存则零开销）。
    pub async fn adapt_status(
        &self,
        auto_adapt_explicit: Option<bool>,
    ) -> super::adapt_status::CodexAdaptStatus {
        self.adapt_status_inner(auto_adapt_explicit, true).await
    }

    pub async fn adapt_status_cached(
        &self,
        auto_adapt_explicit: Option<bool>,
    ) -> super::adapt_status::CodexAdaptStatus {
        self.adapt_status_inner(auto_adapt_explicit, false).await
    }

    async fn adapt_status_inner(
        &self,
        auto_adapt_explicit: Option<bool>,
        resolve_fingerprint: bool,
    ) -> super::adapt_status::CodexAdaptStatus {
        use super::adapt_status::{
            AttemptableSet, CodexAdaptStatus, EvidencedSet, FailureObservation, SchemaEvidenceDto,
        };
        let profile = self.current_profile();
        let caps = profile.capabilities;
        // 终审：DTO 是**准入读**——先把适配事实刷新到最新，保证同一份 DTO 内的
        // gate_on 与投影 effectiveOperations 来自同一版事实。
        self.refresh_adapt_fact();
        let gate_on = self.auto_adapt_enabled();
        // Gate A #2：「已取证」的 shipped 判定读**最近一次成功建连的证据档**——
        // 断链把当前 profile 回落 closed 后，shipped build 的已取证维度不得失忆。
        let shipped =
            self.last_resolved_evidence_opt() == Some(super::profile::EvidenceLevel::Shipped);
        let target = self.probe_target_snapshot();
        let probe_key = match &target {
            Some(t) if resolve_fingerprint => Some(self.resolve_probe_key(t).await),
            Some(t) => t.key.clone(),
            None => None,
        };
        let ledger = self.probe_ledger();
        let state_row = probe_key
            .as_ref()
            .zip(ledger.as_ref())
            .and_then(|(k, l)| l.get(k, CAP_STATE));
        let send_row = probe_key
            .as_ref()
            .zip(ledger.as_ref())
            .and_then(|(k, l)| l.get(k, CAP_SEND));
        // schema 证据只认**绑定当前身份**（epoch + 完整指纹）的在证值——旧代际/旧
        // 指纹的异步回填不得计入（§3.4）。
        let schema_ev = self
            .inner
            .schema_evidence
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let schema_current = schema_ev
            .filter(|(epoch, bound, _, _)| {
                *epoch == self.inner.epoch.load(Ordering::SeqCst)
                    && bound.as_ref() == target.as_ref()
            })
            .map(|(_, _, ev, at)| (ev, at));
        // 「已取证」：shipped 表真机证据 ∨ 持久账本证据 ∨ 本进程已确立的证据旗标。
        let evidenced_state = shipped
            || state_row.as_ref().is_some_and(|e| e.evidenced)
            || self.state_evidence_current();
        // Gate A #2：写档证据与**当前能力位**解耦（caps.send 随断链回落，证据不回
        // 落）——shipped 判据看「最近一次建连的档位带写」快照（profile_send_capable
        // 与证据档同点写、同样持久）。
        let evidenced_send = (shipped && self.profile_send_capable_opt() == Some(true))
            || send_row.as_ref().is_some_and(|e| e.evidenced);
        // 最近失败观测（与成功证据分离的一条线）：state/send 两行里取最近的一条。
        let last_failure = [
            state_row.as_ref().map(|e| (CAP_STATE, e)),
            send_row.as_ref().map(|e| (CAP_SEND, e)),
        ]
        .into_iter()
        .flatten()
        .filter(|(_, e)| {
            matches!(
                e.state,
                crate::database::dao::codex_ipc_probe::ProbeState::Failed
                    | crate::database::dao::codex_ipc_probe::ProbeState::Inconclusive
            )
        })
        .max_by_key(|(_, e)| e.last_seen_at.unwrap_or(i64::MIN))
        .map(|(capability, e)| FailureObservation {
            capability: capability.to_string(),
            state: e.state.as_str().to_string(),
            stage: e.stage.clone(),
            error_code: e.error_code.clone(),
            observed_at: e.last_seen_at,
            next_retry_at: e.next_retry_at,
        });
        // 「可尝试」：档位能力位 ∧（自动适配开 ∨ shipped 证据档）。开关关闭时未知
        // build 的兼容档发送位**活值回撤**（Gate A #1：send_gate_static 同款活值，
        // 两处同源同答案）；断链回落 closed 档后能力位归零（可尝试随链路回落，
        // 与已取证分列）。
        CodexAdaptStatus {
            auto_adapt_enabled: auto_adapt_explicit.unwrap_or(true),
            auto_adapt_explicit,
            platform: profile.platform.clone(),
            desktop_build: if profile.build.is_empty() {
                None
            } else {
                Some(profile.build.clone())
            },
            probe_key: probe_key.clone(),
            connection_epoch: self.inner.epoch.load(Ordering::SeqCst),
            attemptable: AttemptableSet {
                send: caps.send && (gate_on || shipped),
                state: caps.state,
            },
            evidenced: EvidencedSet {
                state: evidenced_state,
                send: evidenced_send,
                schema: schema_current.is_some(),
            },
            schema_evidence: schema_current.map(|(ev, at)| SchemaEvidenceDto {
                fingerprint: ev.fingerprint,
                command_decisions: ev.command_decisions,
                file_decisions: ev.file_decisions,
                evidenced_at: at,
            }),
            last_failure,
            probe_status: if resolve_fingerprint {
                self.probe_status().await
            } else {
                target
                    .as_ref()
                    .zip(probe_key.as_ref())
                    .and_then(|(target, key)| {
                        self.inner
                            .probe_status_cache
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .value
                            .as_ref()
                            .filter(|(epoch, current, _)| *epoch == target.epoch && current == key)
                            .map(|(_, _, status)| status.clone())
                    })
                    .unwrap_or_else(ProbeStatus::idle)
            },
        }
    }

    // ========================================================
    // #172：能力探测（惰性只读；账本优先；单飞）
    // ========================================================

    /// 注入探测账本（生产 `DeviceStore` 实现；测试内存实现）。不注入 = 不查不写，
    /// 仍可探测（降级路径：结论不跨重启复用）。
    pub fn set_probe_ledger(&self, ledger: Arc<dyn ProbeLedger>) {
        *self
            .inner
            .probe_ledger
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(ledger);
        // #172/T9a：账本换手 → 探测只读事实的缓存作废（下次现查）。
        self.invalidate_probe_status_cache();
    }

    // ========================================================
    // #172/T9a：探测结论的只读事实（probe_status）
    // ========================================================

    /// #172/T9a：**这台 build 的读链探测到哪一步了**（只读事实）。
    ///
    /// 数据来源全是既有只读能力，**不新增任何副作用**（不写账本、不建连、不发帧）：
    /// * **在飞** → `probing`（单飞器 `is_flight_active`；同 build 的不同线程
    ///   各有一条单飞键，故按 build 前缀匹配）；
    /// * **账本 `state` 行** → `probed` / `inconclusive` / `failed`
    ///   （映射见 [`super::reason_code::probe_status_from`]）；
    /// * **该 build 尚无任何探测记录** → `idle` + `desktop_build_unverified`；
    /// * **取不到**（无 build 目标 / 账本不可用）→ `idle` + **无码**（不猜）。
    pub async fn probe_status(&self) -> ProbeStatus {
        let Some(target) = self.probe_target_snapshot() else {
            return ProbeStatus::idle();
        };
        let version = self
            .inner
            .probe_status_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .version;
        if version == u64::MAX {
            return ProbeStatus::idle();
        }
        let probe_key = self.resolve_probe_key(&target).await;
        let cached = self.with_current_probe_identity(&target, Some(&probe_key), || {
            if self.inner.probe.is_flight_active(&probe_key) {
                return Some(ProbeStatus::probing());
            }
            let cache = self
                .inner
                .probe_status_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if cache.version != version {
                return Some(ProbeStatus::idle());
            }
            cache.value.as_ref().and_then(|(epoch, key, status)| {
                (*epoch == target.epoch && key == &probe_key).then(|| status.clone())
            })
        });
        match cached {
            None => return ProbeStatus::idle(),
            Some(Some(status)) => return status,
            Some(None) => {}
        }
        let loader = self.clone();
        let key = probe_key.clone();
        let Ok(Ok(status)) =
            tokio::task::spawn_blocking(move || loader.load_probe_status(&key)).await
        else {
            // 未取得结论时不缓存，让后续观察有机会重新加载。
            return ProbeStatus::idle();
        };
        let installed = self
            .with_current_probe_identity(&target, Some(&probe_key), || {
                let mut cache = self
                    .inner
                    .probe_status_cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if cache.version != version || cache.version == u64::MAX {
                    return false;
                }
                cache.value = Some((target.epoch, probe_key.clone(), status.clone()));
                true
            })
            .unwrap_or(false);
        if installed {
            status
        } else {
            ProbeStatus::idle()
        }
    }

    /// 读账本 `state` 行 → 探测只读事实（**只读**：不写账本、不触发探测）。
    fn load_probe_status(
        &self,
        probe_key: &str,
    ) -> Result<ProbeStatus, super::probe::ProbeLedgerReadError> {
        let Some(ledger) = self.probe_ledger() else {
            // 账本不可用 → 取不到，不猜（不报「未验证」——那也是猜）
            return Ok(ProbeStatus::idle());
        };
        Ok(match ledger.try_get(probe_key, CAP_STATE)? {
            Some(entry) => super::reason_code::probe_status_from(
                entry.state,
                entry.stage.as_deref(),
                entry.error_code.as_deref(),
            ),
            // 该 build 尚无任何探测记录 → idle + desktop_build_unverified
            None => ProbeStatus::unverified(),
        })
    }

    /// 探测只读事实的缓存作废（账本写点 / build 目标变更点调用）。
    fn invalidate_probe_status_cache(&self) {
        let mut cache = self
            .inner
            .probe_status_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        cache.version = cache.version.saturating_add(1);
        cache.value = None;
    }

    /// 给投影盖上探测只读事实（#172/T9a；**单一盖章点**）。
    ///
    /// 镜像层不知道账本与单飞器，故由 adapter 在**发布前**统一盖；既有字段的
    /// 语义一字不动——本方法只写 `probe_status` 这一个**只读**字段。
    fn stamp_probe_status(&self, mut p: ThreadProjection) -> ThreadProjection {
        let Some(target) = self.probe_target_snapshot() else {
            p.probe_status = ProbeStatus::idle();
            return p;
        };
        let key = self.observed_probe_key();
        #[cfg(test)]
        self.run_caps_observe_gate("probe_stamp_before_cache");
        // 按 target → cache 的既有锁序同时核对当前世代和缓存；不能在闭包内再取 target。
        let decision = self.with_current_probe_identity(&target, key.as_deref(), || {
            if key
                .as_deref()
                .is_some_and(|key| self.inner.probe.is_flight_active(key))
            {
                return (ProbeStatus::probing(), None);
            }
            let mut cache = self
                .inner
                .probe_status_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some((epoch, cached_key, status)) = &cache.value {
                if *epoch == target.epoch && key.as_ref() == Some(cached_key) {
                    return (status.clone(), None);
                }
                // 旧键不能作为本次加载成功的依据，也不得令失败重发布自激。
                cache.value = None;
                cache.version = cache.version.saturating_add(1);
            }
            if cache.loading || cache.version == u64::MAX {
                (ProbeStatus::idle(), None)
            } else {
                cache.loading = true;
                (ProbeStatus::idle(), Some(cache.version))
            }
        });
        let (status, start) = decision.unwrap_or_else(|| (ProbeStatus::idle(), None));
        p.probe_status = status;
        if let Some(start_version) = start {
            let adapter = self.clone();
            tokio::spawn(async move {
                let _ = adapter.probe_status().await;
                let republish = {
                    let mut cache = adapter
                        .inner
                        .probe_status_cache
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    cache.loading = false;
                    cache.value.is_some() || cache.version != start_version
                };
                if republish && !adapter.inner.stopping.load(Ordering::SeqCst) {
                    adapter.republish_all_projections().await;
                }
            });
        }
        p
    }

    /// 复审 R-T4：给投影盖**队列暂停事实**（单一盖章点；probe_status 同款纪律
    /// ——镜像层不知道账本，由 adapter 在发布/快照前统一盖）。同步、只读账本。
    /// T02/T03：**影像临界区内的唯一投影入口**——先求值逐操作策略，再投影。
    ///
    /// 为什么在临界区内先求值：`effectiveOperations` 与 `asyncQuestions` 必须来自
    /// 同一份事实（否则会出现"策略说可答、题说运行中"的自相矛盾快照）。
    /// 求值只读内存事实（caps／证据槽／成功证据／镜像预览／暂停事实），
    /// **不读 SQLite、不扫安装包、不跨 await**。
    fn project_mirror(
        &self,
        key: &ThreadKey,
        mirror: &mut super::mirror::ThreadMirror,
        caps: CapabilitySet,
    ) -> (
        ThreadProjection,
        HashMap<String, super::async_question::AnswerWitness>,
    ) {
        // H02：暂停事实与投影/资格事实在**同一临界区**读取（调用方持镜像锁）——
        // 旧代码在锁外先读、锁内后写事实，旧观察会把新暂停事实覆盖回 false，
        // 让 writer 无越队就放行。锁序仍为 镜像 → 设置/账本单条读（既有纪律）。
        let queue_paused = self.queue_paused_of(key);
        let (runtime_status, has_pending) = mirror.operation_preview();
        let operations = self.compute_operations(runtime_status.clone(), has_pending, queue_paused);
        // R01：越队授权消费后仍要求其余门（运行中/审批/证据）不通过则不予放行。
        // 终审 Blocker 1：`operations_unpaused` 是**越队授权**语义（`bypass_paused_queue`）
        // ——该路径的暂停门由 router 的持久行权威判定，故此处按「未暂停」求值，
        // 不受展示事实未装载的保守值影响。
        let operations_unpaused = self.compute_operations(runtime_status, has_pending, false);
        mirror.set_effective_operations(operations.clone());
        // T03：持久提示的**已装载副本**（锁内不读 DB）；未装载 → 无提示（保守同前）。
        let hints = self
            .inner
            .interaction_hints_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key.thread_id)
            .cloned();
        mirror.set_interaction_hints(hints);
        let (mut projection, witnesses) = mirror.project_with_witnesses(caps);
        // B01：可用性必须由**同一份逐操作结论**推导，而不是 profile caps 快照。
        // 契约匹配（或兼容档）让 Send 通过后，未知 build 也能进入可发送/可交互
        // 态；自动适配关闭时 send_gate_static 会否掉 Send，结论同步回退只读。
        // 终审 Blocker 5：本处在镜像临界区内 → 读本帧固定的事实（cached），
        // 与 effective_operations 同源；写边界仍用活值版（send_gate_static）。
        let send_static_ok = self.send_gate_static_cached().is_ok();
        let mut operations = projection.effective_operations.clone();
        if let Some(status) = operations
            .operations
            .get_mut(&super::capability::CodexOperation::Send)
        {
            if !send_static_ok {
                status.allowed = false;
                status.reason_code = Some("capability_unverified".into());
            }
        }
        projection.effective_operations = operations.clone();
        mirror.set_effective_operations(operations.clone());
        let send_allowed = operations
            .operations
            .get(&super::capability::CodexOperation::Send)
            .is_some_and(|status| status.allowed);
        // 读链可用：镜像已建立（revision 存在）或 profile 明确给出 state。
        let read_capable = caps.state || projection.revision.is_some();
        projection.availability = match (send_allowed, read_capable) {
            (true, true) => super::types::ControlAvailability::Controllable,
            (true, false) => super::types::ControlAvailability::SendOnly,
            (false, true) => super::types::ControlAvailability::ReadOnly,
            (false, false) => super::types::ControlAvailability::CompatOnly,
        };
        let mut facts = InteractionFacts::from_projection(
            &projection,
            operations,
            operations_unpaused,
            queue_paused,
        );
        facts.active_turn_id = mirror.active_turn_id();
        facts.stop_frame = mirror
            .lease()
            .zip(mirror.revision())
            .map(|(lease, rev)| (lease.epoch, lease.generation, rev));
        #[cfg(all(windows, feature = "codex-ordinary-native"))]
        {
            facts.stop_latest_terminal = mirror
                .raw_state()
                .filter(|raw| {
                    raw.pointer("/threadRuntimeStatus/type")
                        .and_then(Value::as_str)
                        == Some("idle")
                })
                .filter(|_| !facts.stale && facts.active_turn_id.is_none())
                .and_then(|raw| {
                    super::history_view::HistoryView::new(raw).stop_latest_unique_terminal()
                })
                .map(str::to_owned);
        }
        self.store_interaction_facts(key, facts);
        self.overlay_question_display_locked(key, Some(mirror), &mut projection);
        (projection, witnesses)
    }

    /// R01：写入资格事实快照（与 claim 共用资格闸——先失效先胜出）。
    fn store_interaction_facts(&self, key: &ThreadKey, facts: InteractionFacts) {
        let _gate = self
            .inner
            .interaction_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        self.inner
            .interaction_facts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.clone(), facts);
    }

    /// **持资格闸执行**：判定通过后立即在闸内执行 `allowed`（生产 = claim CAS）。
    /// 判定与 claim 之间不允许任何事实更新插入——这就是「资格检查与首次写出权
    /// 竞争绑定」的线性化点。
    /// J01：把本动作的完整组身份绑定到最终写权判定（在取得任何写权之前写入；
    /// 与 `interaction_gate` 的最终裁决配合，不依赖外层预检快照）。
    pub(crate) fn bind_group_action(
        &self,
        action_id: &str,
        source_turn_id: &str,
        source_item_id: &str,
        members: Vec<(String, String)>,
        route: AsyncAnswerRoute,
        complete_group: bool,
    ) -> bool {
        let binding = GroupBinding {
            route,
            complete_group,
            source_turn_id: source_turn_id.to_string(),
            source_item_id: source_item_id.to_string(),
            members,
        };
        let mut bindings = self
            .inner
            .group_bindings
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = bindings.get(action_id) {
            return existing == &binding;
        }
        bindings.insert(action_id.to_string(), binding);
        true
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn with_interaction_verdict<T>(
        &self,
        action_id: &str,
        kind: crate::services::codex_desktop_ipc::types::ActionKind,
        thread_id: &str,
        request_key: Option<&str>,
        context_token: Option<&str>,
        bypass_paused: bool,
        async_route: Option<AsyncAnswerRoute>,
        allowed: impl FnOnce() -> T,
    ) -> Result<T, String> {
        let _gate = self
            .inner
            .interaction_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(reason) = self.interaction_verdict_locked(
            action_id,
            (kind, async_route),
            thread_id,
            request_key,
            context_token,
            bypass_paused,
        ) {
            return Err(reason);
        }
        Ok(allowed())
    }

    /// 判定主体（**必须持资格闸调用**；见 [`Self::with_interaction_verdict`]）。
    fn interaction_verdict_locked(
        &self,
        action_id: &str,
        interaction: (
            crate::services::codex_desktop_ipc::types::ActionKind,
            Option<AsyncAnswerRoute>,
        ),
        thread_id: &str,
        request_key: Option<&str>,
        context_token: Option<&str>,
        bypass_paused: bool,
    ) -> Option<String> {
        use crate::services::codex_desktop_ipc::types::ActionKind;
        let (kind, async_route) = interaction;
        let async_route = async_route.unwrap_or(AsyncAnswerRoute::IdleStart);
        // 只对**交互写**做逐题/逐请求复核；普通消息保持既有发送门语义。
        let operation = match kind {
            ActionKind::UserInput => super::capability::CodexOperation::BlockingInput,
            ActionKind::CommandApproval => super::capability::CodexOperation::CommandApproval,
            ActionKind::FileChangeApproval => super::capability::CodexOperation::FileChangeApproval,
            ActionKind::AsyncQuestion => async_route.operation(),
            _ => return None,
        };
        let facts = {
            let facts = self
                .inner
                .interaction_facts
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            facts
                .get(&ThreadKey {
                    host_id: "local".into(),
                    thread_id: thread_id.to_string(),
                })
                .cloned()
        };
        let Some(facts) = facts else {
            return Some("stale_context".into());
        };
        if facts.stale {
            return Some("stale_context".into());
        }
        // 暂停：只有显式越队授权才使用"视为未暂停"的策略（其余门同源）。
        let policy = if bypass_paused && facts.queue_paused {
            &facts.operations_unpaused
        } else {
            &facts.operations
        };
        let Some(status) = policy.get(operation) else {
            return Some("operation_not_implemented".into());
        };
        if !status.allowed {
            return Some(
                status
                    .reason_code
                    .clone()
                    .unwrap_or_else(|| "not_actionable".into()),
            );
        }
        match kind {
            ActionKind::AsyncQuestion => {
                if !async_route.runtime_matches(&facts.runtime_status) {
                    return Some("busy_before_write".into());
                }
                let (Some(question_key), Some(token)) = (request_key, context_token) else {
                    return Some("stale_context".into());
                };
                let Some(question) = facts
                    .questions
                    .iter()
                    .find(|question| question.0 == question_key)
                else {
                    // 已不在投影里（已答/已消失/换上下文）→ 零写出。
                    return Some("stale_context".into());
                };
                if question.1 != token {
                    return Some("stale_context".into());
                }
                // 已答/已结束：即使投影还带着旧条目也不得再提交。
                if question.2 == "answered" || question.2 == "ended" || question.2 == "cancelled" {
                    return Some("not_actionable".into());
                }
                // H03：越队授权**只**能放宽"该题仅因 operation_queue_paused 暂不可
                // 提交"。历史缺页 Unknown、stale、内容换代等其他不可提交原因一律
                // 保持拒绝——不能让越队把"不知道为什么不能答"也一起放过。
                if !question.3 {
                    let pause_only = bypass_paused
                        && question.2 == "temporarily_blocked"
                        && question.4.as_deref() == Some("operation_queue_paused");
                    if !pause_only {
                        return Some(
                            question
                                .4
                                .clone()
                                .unwrap_or_else(|| "not_actionable".into()),
                        );
                    }
                }
                // J01：组绑定存在时，**最终写权判定**逐题核对完整成员集合和状态；
                // 这不依赖 hook 返回时的旧快照，而是在 interaction_gate 内读取
                // 最新发布的本地事实，再执行 CAS。
                let binding = self
                    .inner
                    .group_bindings
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(action_id)
                    .cloned();
                if let Some(binding) = binding {
                    if binding.route != async_route {
                        return Some("stale_context".into());
                    }
                    let expected: std::collections::BTreeSet<String> =
                        binding.members.iter().map(|(key, _)| key.clone()).collect();
                    for (key, token) in &binding.members {
                        let Some(question) =
                            facts.questions.iter().find(|question| question.0 == *key)
                        else {
                            return Some("stale_context".into());
                        };
                        if question.1 != *token
                            || question.5 != binding.source_turn_id
                            || question.6 != binding.source_item_id
                            || matches!(
                                question.2.as_str(),
                                "answered" | "ended" | "cancelled" | "rejected"
                            )
                        {
                            return Some("question_already_answered".into());
                        }
                        if !question.3 {
                            let pause_only = bypass_paused
                                && question.2 == "temporarily_blocked"
                                && question.4.as_deref() == Some("operation_queue_paused");
                            if !pause_only {
                                return Some(
                                    question
                                        .4
                                        .clone()
                                        .unwrap_or_else(|| "not_actionable".into()),
                                );
                            }
                        }
                    }
                    let live: std::collections::BTreeSet<String> = facts
                        .questions
                        .iter()
                        .filter(|question| {
                            question.5 == binding.source_turn_id
                                && question.6 == binding.source_item_id
                                && !matches!(
                                    question.2.as_str(),
                                    "answered" | "ended" | "cancelled" | "rejected"
                                )
                        })
                        .map(|question| question.0.clone())
                        .collect();
                    if binding.complete_group && live != expected {
                        return Some("answers_mismatch".into());
                    }
                } else if async_route == AsyncAnswerRoute::ActiveSteer {
                    return Some("stale_context".into());
                }
                None
            }
            _ => {
                let (Some(request_key), Some(token)) = (request_key, context_token) else {
                    return Some("stale_context".into());
                };
                let expected_kind = match kind {
                    ActionKind::CommandApproval => "command_approval",
                    ActionKind::FileChangeApproval => "file_change_approval",
                    ActionKind::UserInput => "user_input",
                    _ => "unsupported",
                };
                let Some(pending) = facts
                    .pending
                    .iter()
                    .find(|pending| pending.0 == request_key)
                else {
                    return Some("stale_context".into());
                };
                if pending.1 != token {
                    return Some("stale_context".into());
                }
                if pending.3 != expected_kind {
                    return Some("action_mismatch".into());
                }
                if !pending.2 {
                    return Some("not_actionable".into());
                }
                None
            }
        }
    }

    /// 由运行态/pending/暂停 + 缓存事实求值策略（纯内存）。
    fn compute_operations(
        &self,
        runtime_status: String,
        blocking_pending: bool,
        queue_paused: bool,
    ) -> EffectiveOperations {
        let context = self.operation_context_from(runtime_status, blocking_pending, queue_paused);
        let mut operations = OperationPolicy.evaluate(&context);
        // T03：能力身份在装配处填充（投影与详情端点同源——都经本函数）。
        // None = 无目标/未识别；同目标短断链不变（展示保留的前提），换代即失效。
        // R07：同一完整目标真实重连（代际更换）期间沿用上次识别的展示身份。
        operations.capability_identity = self.capability_identity();
        operations
    }

    /// T03：能力身份摘要（无路径）= 当前代际+目标下**已装载**契约证据的
    /// `probe_key + 包 SHA + 规则版本` 摘要。判定与 [`Self::current_contract_facts`]
    /// 同一条件（槽命中当前代际与目标）——identity 为 `Some` ⟺ 契约识别已完成。
    ///
    /// R07：槽因**真实重连换代**失配但目标身份（platform/build/探测键）未变时，
    /// 沿用上次识别记录的展示身份（前端据此保留上次支持展示）；目标身份变化
    /// （新 build/包 SHA/规则版本）→ `None`，不得沿用。
    /// 无目标/未识别 → `None`。**不参与授权**，仅供前端区分展示目标。
    fn capability_identity(&self) -> Option<String> {
        let epoch = self.inner.epoch.load(Ordering::SeqCst);
        let target = self.probe_target_snapshot();
        let slot = self
            .inner
            .contract_evidence
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some((slot_epoch, slot_target, evidence)) = slot {
            if slot_epoch == epoch && slot_target == target {
                return Some(super::capability::capability_identity_of(
                    &evidence.probe_key,
                    &evidence.package_sha256,
                    evidence.rule_version,
                ));
            }
        }
        // 同身份重连：沿用上次识别记录的展示身份（不参与授权，仅展示）。
        // R07 修复轮 1：识别**失败**（本代际已有失败记录）时不沿用——否则展示身份
        // 会与「识别未完成」的事实冲突，且失败持续会让旧身份无限存续。
        let failed_now = self
            .inner
            .contract_failure
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|(failure_epoch, _, _)| *failure_epoch == epoch);
        if failed_now {
            return None;
        }
        // C03：与 support 沿用同一道**内容门**——本代际 SHA 核验**通过**才发布展示
        // 身份；未核验（待核对）或不通过一律 `None`（旧 SHA 不得冒充当前已确认身份）。
        let record = self.display_record_for_current_target()?;
        let fingerprint = record.package_fingerprint?;
        match self.package_sha_verification_for(fingerprint) {
            Some(Some(sha)) if sha == record.package_sha256 => Some(record.identity),
            _ => None,
        }
    }

    /// R07：真实重连期间（证据槽尚未重新装回）沿用上次识别结论的 support 展示。
    ///
    /// **只在"等识别／换代失配"窗生效**：`contract_identified` 为真 = 实时事实优先；
    /// `contract_error` 在场 = **识别失败**，不得展示"已支持"（否则与原因码
    /// `operation_contract_unmatched` 自相矛盾，且失败持续会让假"已支持"无限延续）。
    /// 记录按**同一完整目标**（platform/build/探测键/包指纹）匹配，任一变化即不沿用。
    fn reconnect_display_support(
        &self,
        contract_identified: bool,
        contract_error: Option<&str>,
    ) -> (
        std::collections::BTreeMap<CodexOperation, super::capability::SupportState>,
        bool,
    ) {
        if contract_identified || contract_error.is_some() {
            return (std::collections::BTreeMap::new(), false);
        }
        // C03：stat 快筛相等 ≠ 内容相等。沿用前本代际必须完成一次**内容 SHA 核验**：
        // * 通过（= 被识别那份）→ 沿用且身份已确认（`verified=true`）；
        // * 不通过（内容不同 / 哈希失败）→ 记录对本代际失效，走真实识别中；
        // * 尚未核验 → 「待核对」沿用展示（支持如实显示、身份不发布），同时触发
        //   后台核验（每代际一次，帧路径零重读整包）。
        let Some(record) = self.display_record_for_current_target() else {
            return (std::collections::BTreeMap::new(), false);
        };
        let Some(fingerprint) = record.package_fingerprint else {
            return (std::collections::BTreeMap::new(), false);
        };
        match self.package_sha_verification_for(fingerprint) {
            Some(Some(sha)) if sha == record.package_sha256 => (record.support, true),
            Some(_) => (std::collections::BTreeMap::new(), false),
            None => {
                self.kick_package_sha_verification(&record.probe_key, fingerprint);
                (record.support, false)
            }
        }
    }

    /// R07：当前目标是否命中「上次识别记录」——判据四条缺一不可：
    ///
    /// 1. **代际已换代**（`record.epoch != 当前 epoch`）：同代际下证据槽为空 =
    ///    "未识别/被清空"，不得用旧记录冒充展示事实；
    /// 2. **同目标身份**（platform + build 相同；双方都解析出探测键时键必须一致——
    ///    `cli_id` 变化 = 新目标）；
    /// 3. **包内容指纹一致**（R17 的 `(len, mtime)`；stat 变化/读不到 → 新包，拒绝
    ///    沿用——覆盖"同 build 换包 + 适配关闭时包内容永不复查"的死角）；
    /// 4. 槽未命中当前代际（调用方已保证：实时事实优先）。
    ///
    /// 命中 → 可沿用展示事实；否则 `None`（走真实识别中）。
    fn display_record_for_current_target(&self) -> Option<super::capability::DisplaySupport> {
        let record = self
            .inner
            .display_support
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()?;
        // ① 只有**真实重连**（代际前进）才沿用；同代际 = 未识别，不猜。
        if record.epoch == self.inner.epoch.load(Ordering::SeqCst) {
            return None;
        }
        // ② 目标身份必须相同。
        let target = self.probe_target_snapshot()?;
        if record.platform != target.platform || record.build != target.build {
            return None;
        }
        if let (Some(record_key), Some(current_key)) =
            (record.probe_key.as_deref(), target.key.as_deref())
        {
            if record_key != current_key {
                return None;
            }
        }
        // ③ 包内容指纹必须一致（记录时没取到指纹 → 保守不沿用）。
        let recorded = record.package_fingerprint?;
        if recorded != self.current_package_fingerprint(&record.probe_key)? {
            return None;
        }
        Some(record)
    }

    /// R07：当前包文件的 `(len, mtime_ms)` 指纹（一次 stat；读不到 → `None`）。
    ///
    /// 与 R17 复用前核对同款口径；契约目标定位失败**不**回退成"无指纹"——一处失败
    /// 即拒绝沿用（宁可显示识别中，不可拿旧结论冒充新包）。
    fn current_package_fingerprint(&self, probe_key: &Option<String>) -> Option<(u64, i64)> {
        self.current_package_stamp(probe_key)
            .map(|(_, fingerprint)| fingerprint)
    }

    /// C03：当前包文件的**路径 + (len, mtime_ms)** stat（一次目标定位 + 一次 stat）。
    /// 快筛与内容核验共用同一份观测；读不到 → `None`（拒绝沿用）。
    fn current_package_stamp(
        &self,
        probe_key: &Option<String>,
    ) -> Option<(std::path::PathBuf, (u64, i64))> {
        let probe_key = probe_key.as_deref()?;
        let epoch = self.inner.epoch.load(Ordering::SeqCst);
        let target = self.contract_target_for(probe_key, epoch).ok()?;
        let meta = std::fs::metadata(&target.package_path).ok()?;
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)?;
        Some((target.package_path, (meta.len(), mtime)))
    }

    /// C03：本代际 + 该 stat 指纹下已落账的内容 SHA 核验结果。
    /// `Some(Some(sha))` = 已核验（比对 `record.package_sha256` 定通过/不通过）；
    /// `Some(None)` = 已核验但哈希失败（按不通过）；`None` = 本代际尚未核验。
    fn package_sha_verification_for(&self, fingerprint: (u64, i64)) -> Option<Option<String>> {
        let epoch = self.inner.epoch.load(Ordering::SeqCst);
        self.inner
            .package_sha_verify
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .filter(|entry| entry.epoch == epoch && entry.fingerprint == fingerprint)
            .map(|entry| entry.sha256.clone())
    }

    /// C03：落账一次核验结果（并释放在飞标记）。同键重复落账以最后为准。
    fn settle_package_sha_verification(
        &self,
        epoch: u64,
        fingerprint: (u64, i64),
        sha256: Option<String>,
    ) {
        *self
            .inner
            .package_sha_verify
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(PackageShaVerification {
            epoch,
            fingerprint,
            sha256,
        });
        // 无条件释放在飞标记：标记只防重复触发，落账即代表本轮结束（包在核验期间
        // 被替换的极端情形下，旧标记残留最多导致一次重复哈希，无正确性影响）。
        *self
            .inner
            .package_sha_verify_inflight
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// C03：对**当前代际 + 当前包**做一次内容 SHA 核验并落账。
    ///
    /// 生产路径由 [`Self::kick_package_sha_verification`] 在继承窗内自动触发（按
    /// 代际 + stat 指纹单飞，帧路径零重读整包）；`#[doc(hidden)]` 供测试确定性
    /// 驱动。返回哈希结果（`None` = stat/哈希失败）。
    #[doc(hidden)]
    pub async fn verify_package_sha_now(&self, probe_key: Option<&str>) -> Option<String> {
        let (path, fingerprint) = self.current_package_stamp(&probe_key.map(str::to_string))?;
        let epoch = self.inner.epoch.load(Ordering::SeqCst);
        let sha = tokio::task::spawn_blocking(move || {
            super::probe::desktop_contract::hash_package(&path).ok()
        })
        .await
        .ok()
        .flatten();
        self.settle_package_sha_verification(epoch, fingerprint, sha.clone());
        sha
    }

    /// C03：继承窗内（快筛相等、本代际未核验）触发一次**后台**内容 SHA 核验。
    ///
    /// 按代际 + stat 指纹单飞（在飞/已落账不再触发）；无 tokio runtime（纯同步
    /// 上下文）或测试关闭自动核验时跳过——帧按「待核对」如实展示，下帧重试。
    /// 核验落账后主动重发布：让「待核对 → 已核对/不沿用」的展示事实变化即时到达
    /// 前端（不等下一轮 3s 轮询；重发布按 revision 去重，无变化则静默）。
    fn kick_package_sha_verification(&self, probe_key: &Option<String>, fingerprint: (u64, i64)) {
        if !self
            .inner
            .package_sha_auto_verify
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return;
        }
        let epoch = self.inner.epoch.load(Ordering::SeqCst);
        {
            let done = self
                .inner
                .package_sha_verify
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if done
                .as_ref()
                .is_some_and(|entry| entry.epoch == epoch && entry.fingerprint == fingerprint)
            {
                return;
            }
        }
        {
            let mut inflight = self
                .inner
                .package_sha_verify_inflight
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if inflight.as_ref() == Some(&(epoch, fingerprint)) {
                return;
            }
            *inflight = Some((epoch, fingerprint));
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            // 无 runtime：放弃本次触发（清标记，帧按"待核对"展示，下帧重试）。
            *self
                .inner
                .package_sha_verify_inflight
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = None;
            return;
        };
        let this = self.clone();
        let probe_key = probe_key.clone();
        handle.spawn(async move {
            this.verify_package_sha_now(probe_key.as_deref()).await;
            this.republish_all_projections().await;
        });
    }

    /// T04：按当前镜像事实求值策略（短锁读预览；不在锁内求值）。
    async fn compute_operations_for(
        &self,
        key: &ThreadKey,
        queue_paused: bool,
    ) -> EffectiveOperations {
        // A6 终审回归修复：写门在锁外同步刷新自动适配事实（临界区消费面用
        // 缓存事实；本刷新保证 f4 的「写边界现读」语义——事实源即设置 DB）。
        self.refresh_adapt_fact();
        let preview = {
            let mirrors = self.inner.mirrors.lock().await;
            mirrors.get(key).map(|mirror| mirror.operation_preview())
        };
        match preview {
            Some((runtime_status, has_pending)) => {
                self.compute_operations(runtime_status, has_pending, queue_paused)
            }
            None => self.compute_operations("unknown".to_string(), false, queue_paused),
        }
    }

    /// 由事实片段 + 缓存证据组装策略上下文。
    fn operation_context_from(
        &self,
        runtime_status: String,
        blocking_pending: bool,
        queue_paused: bool,
    ) -> OperationContext {
        let mut shipped = std::collections::BTreeMap::new();
        let caps = self.current_caps();
        shipped.insert(CodexOperation::Send, caps.send);
        shipped.insert(CodexOperation::CommandApproval, caps.command);
        // 精确逐能力：file 审批没有独立的 shipped 位——**不**用 command 批量制造
        //（spec §3.2：其他 build 的成功不能平移到这里）。
        shipped.insert(CodexOperation::BlockingInput, caps.blocking_input);
        shipped.insert(CodexOperation::Interrupt, caps.interrupt);

        // H01：成功证据按**当前完整目标**限定（跨 build/包 SHA/规则不通用）。
        let observed_target = self.observed_target();
        let observed = self
            .inner
            .observed_operations
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|source| source.observed(observed_target.as_ref()))
            .unwrap_or_default();

        // schema 取证（未知 build 的审批词）也是证据来源之一：与卡片同一策略。
        let approval = self.approval_policy();
        let schema_command = approval
            .for_kind(super::types::PendingKind::CommandApproval)
            .iter()
            .any(|word| word == super::pending::DECISION_ACCEPT);
        let schema_file = approval
            .for_kind(super::types::PendingKind::FileChangeApproval)
            .iter()
            .any(|word| word == super::pending::DECISION_ACCEPT);
        let mut schema = std::collections::BTreeMap::new();
        schema.insert(CodexOperation::CommandApproval, schema_command);
        schema.insert(CodexOperation::FileChangeApproval, schema_file);

        let (contract, contract_identified, contract_error) = self.current_contract_facts();
        // R07：**仅展示**的「同身份上次已支持」事实——槽失配（真实重连换代）但
        // 目标身份未变时，沿用上次识别结论的 support 展示面。不进 contract/
        // evidence/allowed：`contract` 仍为空、`contract_identified` 仍为 false。
        // 识别**失败**时（`contract_error` 在场）不沿用：否则与原因码
        // `operation_contract_unmatched` 自相矛盾。
        let (display_support, display_identity_verified) =
            self.reconnect_display_support(contract_identified, contract_error.as_deref());

        // 目标新鲜度 = **连接在场**（内存事实；不 try_lock 造成抖动）。
        // 为什么不再要求 probe_target：shipped 证据档的会话本来就没有探测目标，把
        // "可写"绑到探测目标上会让已验证 build 的审批/问答被误判为 stale。镜像
        // stale（断链/换代）由投影路径的 `stale` 字段另行撤回动作。
        let target_fresh = self.current_conn_alive();
        OperationContext {
            target_fresh,
            // A6 终审回归修复：本结构在镜像临界区内被消费（project_mirror）→
            // 缓存事实；写门路径在 compute_operations_for 入口锁外刷新事实。
            auto_adapt_enabled: self.adapt_enabled_cached(),
            runtime_status,
            blocking_pending,
            queue_paused,
            read_evidence: self.state_evidence_current(),
            shipped,
            observed,
            schema,
            contract,
            contract_identified,
            contract_error,
            display_support,
            // C03：`true` = 本代际内容 SHA 核验通过（展示身份可当作已确认）；
            // `false` = 待核对（支持可沿用、身份不发布）。
            display_identity_verified,
        }
    }

    /// 连接是否在场（内存判据，不 try_lock：并发发布时不得抖成"不可用"）。
    fn current_conn_alive(&self) -> bool {
        match self.inner.conn.try_lock() {
            Ok(guard) => guard.as_ref().is_some_and(|conn| !conn.is_closed()),
            // 锁被别的任务暂持：连接状态未知 → 保守按"在场"（stale 判据另有兜底），
            // 避免瞬时策略抖动引发无意义重发布。
            Err(_) => true,
        }
    }

    /// 当前契约事实（证据槽命中当前代际+目标才采纳；否则只可能给出失败码）。
    /// 当前目标的契约事实：`(逐操作匹配, 识别已完成, 失败码)`。
    ///
    /// 识别已完成 = 当前代际／目标的证据槽已装载（包已读、规则已跑）——此时
    /// `匹配` 里缺的操作是"规则未匹配"，不是"还没识别"；失败或未尝试都为 `false`。
    fn current_contract_facts(
        &self,
    ) -> (
        std::collections::BTreeMap<CodexOperation, super::capability::ContractMatch>,
        bool,
        Option<String>,
    ) {
        let epoch = self.inner.epoch.load(Ordering::SeqCst);
        let target = self.probe_target_snapshot();
        let slot = self
            .inner
            .contract_evidence
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some((slot_epoch, slot_target, evidence)) = slot {
            if slot_epoch == epoch && slot_target == target {
                return (evidence.matches, true, None);
            }
        }
        let failure = self
            .inner
            .contract_failure
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        match failure {
            Some((failure_epoch, _key, code)) if failure_epoch == epoch => {
                (std::collections::BTreeMap::new(), false, Some(code))
            }
            _ => (std::collections::BTreeMap::new(), false, None),
        }
    }

    /// T02 测试缝：注入契约读取器（生产缺省 = 真实包只读解析）。
    #[doc(hidden)]
    pub fn set_contract_reader(&self, reader: Option<Arc<dyn DesktopContractReader>>) {
        *self
            .inner
            .contract_reader
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = reader;
    }

    /// T02：注入契约证据持久存储（生产 = DB DAO）。
    pub fn set_contract_evidence_store(&self, store: Option<Arc<dyn ContractEvidenceStore>>) {
        *self
            .inner
            .contract_store
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = store;
    }

    /// T02：注入本机真实成功证据来源（生产由 remote 层注入）。
    pub fn set_observed_operations_source(
        &self,
        source: Option<Arc<dyn ObservedOperationsSource>>,
    ) {
        *self
            .inner
            .observed_operations
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = source;
    }

    /// T03：注入异步题持久提示存储（生产 = DB DAO）。
    pub fn set_interaction_hint_store(
        &self,
        store: Option<Arc<dyn super::async_question::InteractionHintStore>>,
    ) {
        *self
            .inner
            .interaction_hint_store
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = store;
    }

    /// A2.2/T8：投影路径的 hints 冷载触发——**不等待装载**；装载在
    /// `interaction_hint_io` 串行纪律内后台完成，安装后按当前身份重观察并
    /// 重发布（T8「完成后对当前镜像重新观察、合并与重发布」）。未装载投影
    /// 如实 Unknown/Loading。`ensure_interaction_hints` 的同步语义保留给
    /// 显式调用方与首帧路径。
    fn kick_interaction_hints_background(&self, key: &ThreadKey) {
        {
            let cache = self
                .inner
                .interaction_hints_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if cache.contains_key(&key.thread_id) {
                return;
            }
        }
        {
            let mut kicks = self
                .inner
                .interaction_hint_kicks
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if !kicks.insert(key.thread_id.clone()) {
                return;
            }
        }
        let adapter = self.clone();
        let key = key.clone();
        tokio::spawn(async move {
            let loaded_before = {
                adapter
                    .inner
                    .interaction_hints_cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .contains_key(&key.thread_id)
            };
            adapter.ensure_interaction_hints(&key).await;
            let loaded_after = {
                adapter
                    .inner
                    .interaction_hints_cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .contains_key(&key.thread_id)
            };
            // 装载确实带来了新事实（此前未装载）→ 重观察重发布；失败/无存储
            // 不发布（未装载保持如实 Unknown/Loading）。
            // A2/M2：走内容版本协议发布（publish_fresh_projection）——不经
            // pause-dedup 入口（暂停位不变时不得吞掉 hints 已变化的投影）。
            if !loaded_before && loaded_after {
                let projection = adapter.projection(&key).await;
                adapter.publish_fresh_projection(&key, projection).await;
            }
            adapter
                .inner
                .interaction_hint_kicks
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&key.thread_id);
        });
    }

    /// T03：装载某线程的持久提示（**每线程一次**；DB 读取在镜像锁外）。
    ///
    /// 读失败 / 无存储 → 不缓存（保持 Unknown 的保守语义；不合成"已答"）。
    /// 终审 Major 4：**writer 就绪**标记——与展示缓存（hints）就绪分开跟踪。
    /// `load` 成功只代表展示缓存可用；`begin_epoch()` 暂态失败时不得被视为
    /// 「该线程已初始化」，否则 cache 命中会永久跳过初始化、capture 恒退出。
    fn hint_writer_ready(&self) -> bool {
        self.inner
            .hint_observations
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }

    pub async fn ensure_interaction_hints(&self, key: &ThreadKey) {
        // A2/M2 + 终审 Major 4：缓存与 writer 就绪**分别**判定——展示缓存已装载
        // 但 writer 未就绪（epoch 初始化失败）时仍要继续初始化步骤。
        {
            let cache = self
                .inner
                .interaction_hints_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if cache.contains_key(&key.thread_id) && self.hint_writer_ready() {
                return;
            }
        }
        let _io = self.inner.interaction_hint_io.lock().await;
        if !self.load_interaction_hints_locked(key).await {
            return;
        }
        let initialized = self
            .inner
            .hint_observations
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some();
        if !initialized {
            let store = self
                .inner
                .interaction_hint_store
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(store) = store {
                if let Ok(Ok(epoch)) =
                    tokio::task::spawn_blocking(move || store.begin_epoch()).await
                {
                    if let Ok(state) = super::hint_state::HintState::new(epoch) {
                        *self
                            .inner
                            .hint_observations
                            .lock()
                            .unwrap_or_else(|e| e.into_inner()) = Some(HintObservationState {
                            state,
                            scopes: HashMap::new(),
                        });
                    }
                }
            }
        }
    }

    async fn load_interaction_hints_locked(&self, key: &ThreadKey) -> bool {
        {
            let cache = self
                .inner
                .interaction_hints_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if cache.contains_key(&key.thread_id) {
                return true;
            }
        }
        let store = self
            .inner
            .interaction_hint_store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(store) = store else {
            return false;
        };
        let thread_id = key.thread_id.clone();
        let loaded = tokio::task::spawn_blocking(move || store.load(&thread_id))
            .await
            .ok()
            .flatten();
        let Some(rows) = loaded else {
            return false;
        };
        let hints: Vec<super::async_question::InteractionHint> = rows
            .into_iter()
            .map(super::async_question::InteractionHint::from_stored)
            .collect();
        {
            // 终审 Blocker 4：**统一锁序 hint_observations → interaction_hints_cache**
            //（与 capture 的登记路径一致）。旧实现先取 cache 再取 observations，
            // 与持镜像锁的观察登记并发时构成循环等待。观察态快照在取 cache 之前
            // 一次性取得（快照语义不变：合并仍以观察态优先）。
            let observed_facts: Vec<super::async_question::InteractionHint> = {
                let observations = self
                    .inner
                    .hint_observations
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                observations
                    .as_ref()
                    .map(|observations| observations.state.latest_facts(&key.thread_id))
                    .unwrap_or_default()
            };
            let mut cache = self
                .inner
                .interaction_hints_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            // A2.2/T8（r5）：装载晚于新观察时**合并而非整表替换**。优先级：
            // 观察状态已登记的事实（capture 经 HintState::observe 注册，cache
            // 逐出后仍在）> cache 既有行（慢 kick 与同步装载竞态）> 迟到的
            // 持久行；仅补充更高层缺失的身份。装载失败已在上方早退，不假清。
            let existing = cache.get(&key.thread_id).cloned();
            let mut merged: Vec<super::async_question::InteractionHint> =
                Vec::with_capacity(observed_facts.len());
            let same_identity =
                |a: &super::async_question::InteractionHint,
                 b: &super::async_question::InteractionHint| {
                    a.source_turn_id == b.source_turn_id
                        && a.source_item_id == b.source_item_id
                        && a.question_index == b.question_index
                };
            for hint in observed_facts
                .into_iter()
                .chain(existing.iter().flat_map(|rows| rows.iter().cloned()))
            {
                if !merged.iter().any(|kept| same_identity(kept, &hint)) {
                    merged.push(hint);
                }
            }
            for hint in hints {
                if !merged.iter().any(|kept| same_identity(kept, &hint)) {
                    merged.push(hint);
                }
            }
            cache.insert(key.thread_id.clone(), Arc::new(merged));
        }
        true
    }

    #[cfg(test)]
    fn capture_hint_observation(
        &self,
        key: &ThreadKey,
        mirror: &ThreadMirror,
        questions: &[super::async_question::AsyncQuestionView],
    ) -> Option<AuthorizedHintObservation> {
        let witnesses = mirror
            .observation_state()
            .map(|state| super::async_question::answer_witnesses(&key.thread_id, state))
            .unwrap_or_default();
        self.capture_hint_observation_with_witnesses(key, mirror, questions, &witnesses)
    }

    fn capture_hint_observation_with_witnesses(
        &self,
        key: &ThreadKey,
        mirror: &ThreadMirror,
        questions: &[super::async_question::AsyncQuestionView],
        current_witnesses: &HashMap<String, super::async_question::AnswerWitness>,
    ) -> Option<AuthorizedHintObservation> {
        if mirror.is_stale() {
            return None;
        }
        let owner = mirror.lease()?.clone();
        let permit = mirror.hint_permit()?;
        if permit.lease() != &owner {
            return None;
        }
        // 此检查只是淘汰已知失效的侧载；提交仍由原 permit 的 gate 保护。
        // 终审 Blocker 2：改用**非阻塞**检查——观察登记在镜像锁内执行，阻塞地
        // 取提交 gate 会让转发器等在飞 COMMIT 上（gate 后仍由 write_batch 的
        // permit.lock() 做权威复核）。
        if permit.is_fenced_nonblocking() {
            return None;
        }
        if !self
            .inner
            .interaction_hints_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&key.thread_id)
        {
            return None;
        }
        let scope = permit.scope_id();
        let previous = self
            .inner
            .interaction_hints_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key.thread_id)
            .cloned()?;
        let hints: Vec<_> = questions
            .iter()
            .map(|question| {
                let direct = current_witnesses.get(&question.question_key).cloned();
                let prior = previous.iter().find(|h| {
                    h.source_turn_id == question.source_turn_id
                        && h.source_item_id == question.source_item_id
                        && h.question_index == question.question_index
                });
                let witness = direct
                    .clone()
                    .or_else(|| prior.and_then(|h| h.witness.clone()));
                let evidence_state = if direct.is_some()
                    && question.state == super::async_question::InteractionState::Answered
                {
                    Some("valid".to_string())
                } else if witness.is_some() {
                    Some("unverified".to_string())
                } else {
                    None
                };
                super::async_question::InteractionHint {
                    thread_id: key.thread_id.clone(),
                    source_turn_id: question.source_turn_id.clone(),
                    source_item_id: question.source_item_id.clone(),
                    question_index: question.question_index,
                    last_fact: match question.state {
                        super::async_question::InteractionState::Answered => "answered",
                        super::async_question::InteractionState::Unknown => "unknown",
                        _ => "pending",
                    }
                    .into(),
                    witness,
                    evidence_state,
                }
            })
            .collect();
        let mut observations = self
            .inner
            .hint_observations
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let observations = observations.as_mut()?;
        // A3.2/T9：有界观察——token 不携带 dirty 集；本次登记的事实就是上方
        // 构造的 hints（合并与续批都从 entries 有界派生）。
        let observation = observations
            .state
            .observe_scoped_bounded(
                key.clone(),
                owner.clone(),
                mirror.build_generation(),
                scope,
                hints.clone(),
            )
            .ok()?;
        observations.scopes.insert(key.clone(), (owner, scope));
        let mut cache = self
            .inner
            .interaction_hints_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = cache.get_mut(&key.thread_id) {
            let mut merged = (**existing).clone();
            for hint in &hints {
                if let Some(slot) = merged.iter_mut().find(|h| {
                    h.source_turn_id == hint.source_turn_id
                        && h.source_item_id == hint.source_item_id
                        && h.question_index == hint.question_index
                }) {
                    *slot = hint.clone();
                } else {
                    merged.push(hint.clone());
                }
            }
            *existing = Arc::new(merged);
        }
        Some(AuthorizedHintObservation {
            observation,
            permit,
            scope,
        })
    }

    /// A4/T10：临界区外撤销排空——gate 等待放阻塞池（forwarder/调用方不 await
    /// 完成）；旧 authority 的迟到撤销恒安全：换代 bind 已建新
    /// HintLeaseAuthority 实例，旧实例 fence 不触碰新 lease。
    fn spawn_authority_revocations(
        &self,
        authorities: Vec<Arc<super::hint_commit::HintLeaseAuthority>>,
    ) {
        if authorities.is_empty() {
            return;
        }
        tokio::spawn(async move {
            for authority in authorities {
                // gate 等待可能横跨在飞提交（T10 合同：撤销后台等待 gate）。
                let _ = tokio::task::spawn_blocking(move || authority.revoke_owner()).await;
            }
        });
    }

    /// A3.1/T9：写任务入队（首个任务装配唯一 worker；调用方不等待提交）。
    /// 同键以最新观察为准；L2 位置合同保留（写穿仍由正常发布分支发起）。
    /// A6 终审 B3：worker 只持 `AdapterInner` **弱引用**——外部引用全部释放后
    /// 任务退出（不构成 Arc 环；JoinHandle 存 Inner 供停机有界等待）。
    fn enqueue_persist_authorized_hints(&self, authorized: AuthorizedHintObservation) {
        // 终审 Blocker 2：准入判定与通道装配在**同一把锁**内完成——消除
        // 「锁外检查 open → 停机取走 sender → 本调用重建通道」的窗口。
        let sender = {
            let mut slot = self
                .inner
                .hint_write_jobs
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if !self
                .inner
                .hint_write_open
                .load(std::sync::atomic::Ordering::Acquire)
            {
                return;
            }
            match slot.as_ref() {
                Some(sender) => sender.clone(),
                None => {
                    // 仅当槽位无**存活** worker 时装配；已结束的句柄由本处清理。
                    {
                        let mut worker = self
                            .inner
                            .hint_write_worker
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        if worker.as_ref().is_some_and(|h| h.is_finished()) {
                            *worker = None;
                        }
                        if worker.is_some() {
                            // 旧 worker 仍存活（停机等待超时）：本运行不接管。
                            return;
                        }
                    }
                    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
                    let weak_inner = Arc::downgrade(&self.inner);
                    let open = self.inner.hint_write_open.clone();
                    let worker_slot = self.inner.hint_write_worker.clone();
                    let handle =
                        tokio::spawn(Self::run_hint_write_worker(weak_inner, open, receiver));
                    let cleanup_handle = handle.abort_handle();
                    *worker_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
                    let cleanup = worker_slot.clone();
                    tokio::spawn(async move {
                        while !cleanup_handle.is_finished() {
                            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                        }
                        // 终审 Blocker 2：句柄只由**对应任务**清理（槽内仍是该句柄时）。
                        // 句柄只由对应任务清理：本任务已结束，且槽内句柄也已结束
                        //（若槽内已是新运行的句柄，则不动它）。
                        let mut slot = cleanup.lock().unwrap_or_else(|e| e.into_inner());
                        if slot.as_ref().is_some_and(|h| h.is_finished()) {
                            *slot = None;
                        }
                    });
                    *slot = Some(sender.clone());
                    sender
                }
            }
        };
        let _ = sender.send(authorized);
    }

    fn record_hint_write_supervision(
        inner: &AdapterInner,
        thread_id: &str,
        class: super::hint_writer::WriteFailureClass,
        detail: String,
        attempt: u32,
        next_retry_at_ms: Option<u64>,
        batch_size: usize,
    ) {
        log::warn!(
            "codex hints 写失败监督面：thread={thread_id} class={class:?} attempt={attempt}              next_retry_at_ms={next_retry_at_ms:?} batch={batch_size} detail={detail}"
        );
        *inner
            .hint_write_supervision
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(HintWriteSupervision {
            thread_id: thread_id.to_owned(),
            class,
            detail,
            at_ms: chrono::Utc::now().timestamp_millis(),
            attempt,
            next_retry_at_ms,
            batch_size,
        });
    }

    /// A3.1 前的直接落库路径（仅测试）：pr202/过渡面用例需要同步完成语义；
    /// 生产路径一律走 [`Self::enqueue_persist_authorized_hints`] 的单 worker。
    #[cfg(test)]
    async fn persist_authorized_hints(&self, authorized: AuthorizedHintObservation) {
        let _ = Self::execute_hint_write(&self.inner, authorized).await;
    }

    /// A3.1/T9：单写 worker 主循环——每活跃适配运行唯一；Scheduler 驱动
    /// 有界批次/公平轮转；真实失败分类到达监督面；全程零 Desktop mutation、
    /// 零 B2 补读（只消费观察登记的 dirty 项）。
    ///
    /// A6 终审 B1/M1/B3 修复：
    /// * job **保留至线程排空**——续批（批次写满）与暂态重试复用同一观察
    ///   （批次内容由 execute_hint_write 每轮从 entries 现派生）；
    /// * 满载 `DeferredStale` 的键进恢复队列，槽位腾出后自动重新准入；
    /// * 暂态失败**出队计时**（retrying 表 + 定时唤醒），退避期间不忙转、
    ///   不饿死其他线程；
    /// * 弱引用生命周期：外部引用全部释放 → 升级失败 → 任务退出。
    async fn run_hint_write_worker(
        weak_inner: std::sync::Weak<AdapterInner>,
        open: Arc<std::sync::atomic::AtomicBool>,
        mut receiver: tokio::sync::mpsc::UnboundedReceiver<AuthorizedHintObservation>,
    ) {
        use super::hint_writer::{Enqueue, Scheduler, WriteFailureClass};
        const HINT_WRITE_WORKER_THREADS: usize = 128;
        const RETRY_WAKE_SLICE_MS: u64 = 200;
        /// 终审 M1：每轮最多消费的入队条数（有界工作）。
        const ENTRY_DRAIN_LIMIT: usize = 64;
        let mut scheduler = Scheduler::new(HINT_WRITE_WORKER_THREADS);
        // 同键最新观察（DeferredStale 也保留——恢复准入后即可写）。
        let mut jobs: HashMap<ThreadKey, AuthorizedHintObservation> = HashMap::new();
        let mut deferred: std::collections::VecDeque<ThreadKey> = Default::default();
        // 暂态失败的出队退避（键 → 到期毫秒）；到期由主循环恢复准入。
        let mut retrying: HashMap<ThreadKey, u64> = HashMap::new();
        // 入队（含满载恢复判定）。
        macro_rules! schedule_key {
            ($scheduler:expr, $deferred:expr, $key:expr) => {
                match $scheduler.enqueue($key.clone()) {
                    Enqueue::DeferredStale => $deferred.push_back($key),
                    _ => {}
                }
            };
        }
        // 槽位腾出后的递延恢复（FIFO；仍满则止）。
        macro_rules! recover_deferred {
            ($scheduler:expr, $deferred:expr) => {
                while let Some(key) = $deferred.front() {
                    match $scheduler.enqueue(key.clone()) {
                        Enqueue::DeferredStale => break,
                        _ => {
                            $deferred.pop_front();
                        }
                    }
                }
            };
        }
        loop {
            // 0) 准入关闭/外部引用全部释放 → 任务退出（终审 Blocker 3）。
            //    停机时 shutdown() 置 open=false 并 drop sender 侧唤醒，空闲 recv
            //    因此返回；Weak 升级失败（外部引用全释放）同样退出。
            if !open.load(std::sync::atomic::Ordering::Acquire) {
                break;
            }
            let Some(inner) = weak_inner.upgrade() else {
                break;
            };
            // 1) 到期的退避键恢复准入（FIFO 由 scheduler 队列承接）。
            let now = worker_now_ms();
            let due_keys: Vec<ThreadKey> = retrying
                .iter()
                .filter(|(_, due)| **due <= now)
                .map(|(key, _)| key.clone())
                .collect();
            for key in due_keys {
                retrying.remove(&key);
                schedule_key!(scheduler, deferred, key);
            }
            // 2) 非阻塞排空入队口（**每轮有界**——持续输入不得无限推迟落库：
            //    终审 M1）。同键以最新观察为准（满队列保最新否定）。
            let mut drained = 0usize;
            while drained < ENTRY_DRAIN_LIMIT {
                let Ok(job) = receiver.try_recv() else {
                    break;
                };
                drained += 1;
                let key = job.observation.key.clone();
                jobs.insert(key.clone(), job);
                schedule_key!(scheduler, deferred, key);
            }
            // 3) 调度出队；无待办则等待（有退避在飞 → 定时唤醒；否则阻塞）。
            let Some(key) = scheduler.next() else {
                // 终审 Blocker 3：等待输入前**释放强引用**——否则空闲 worker
                // 通过 Inner 的 sender 把自己的通道钉活，外部释放后永不退出。
                // 终审 M1：若退避在取样后到期，下一轮循环会重新走到期恢复分支，
                // 因此这里的等待上界取 RETRY_WAKE_SLICE_MS（不无限阻塞）。
                drop(inner);
                let now = worker_now_ms();
                // 最近一次到期（早退避先恢复）；未到期 → 定时唤醒等新任务，
                // 无退避在飞 → 阻塞等待（A6 终审 B1：退避不忙转、不饿死）。
                let due = retrying.values().copied().min();
                if let Some(due) = due.filter(|&due| due > now) {
                    let wait = (due - now).clamp(1, RETRY_WAKE_SLICE_MS);
                    if let Ok(Some(job)) = tokio::time::timeout(
                        std::time::Duration::from_millis(wait),
                        receiver.recv(),
                    )
                    .await
                    {
                        let key = job.observation.key.clone();
                        jobs.insert(key.clone(), job);
                        schedule_key!(scheduler, deferred, key);
                    }
                } else {
                    // 终审 M1：即使暂无待办，也按切片醒来重扫（retrying 可能在
                    // 取样后到期；空转成本为每片一次比较）。
                    match tokio::time::timeout(
                        std::time::Duration::from_millis(RETRY_WAKE_SLICE_MS),
                        receiver.recv(),
                    )
                    .await
                    {
                        Ok(Some(job)) => {
                            let key = job.observation.key.clone();
                            jobs.insert(key.clone(), job);
                            schedule_key!(scheduler, deferred, key);
                        }
                        Ok(None) => break,
                        Err(_) => {}
                    }
                }
                continue;
            };
            // 4) 真实落库（job 保留在 map：批次内容每轮现派生）。
            let Some(job) = jobs.get(&key) else {
                scheduler.complete(&key, false);
                jobs.remove(&key);
                recover_deferred!(scheduler, deferred);
                continue;
            };
            let execution = Self::execute_hint_write(&inner, job.clone()).await;
            match execution {
                Ok(more) => {
                    scheduler.clear_retry(&key);
                    // 终审 Blocker 3：more = 本线程仍有续页 → 重排（still_dirty），
                    // 其他线程先得到服务；排空则丢弃观察。
                    scheduler.complete(&key, more);
                    if !more {
                        jobs.remove(&key);
                    }
                }
                Err((class, detail)) => {
                    // 终审 Minor 2：监督记录带 attempt / 下次退避到期 / 批次规模；
                    // 暂态的退避到期在此登记一次（下方分支复用，不重复计数）。
                    let attempt = if scheduler.retry_due(&key).is_some() {
                        2u32
                    } else {
                        1
                    };
                    let next_due = if matches!(class, WriteFailureClass::Temporary) {
                        Some(scheduler.note_failure(&key, worker_now_ms()))
                    } else {
                        None
                    };
                    Self::record_hint_write_supervision(
                        &inner,
                        &key.thread_id,
                        class,
                        detail,
                        attempt,
                        next_due,
                        0,
                    );
                    match class {
                        WriteFailureClass::Temporary => {
                            // 暂态：退避到期已在监督记录时登记一次（next_due），
                            // 此处只出队重排（不重复计数）。
                            scheduler.complete(&key, false);
                            if let Some(due) = next_due {
                                retrying.insert(key, due);
                            }
                        }
                        // 终态/栅栏：保持 dirty（不写成功报文），条件改变（新
                        // 观察）后由新任务恢复；不在退避阶梯上空转。
                        WriteFailureClass::Terminal | WriteFailureClass::Fenced => {
                            scheduler.clear_retry(&key);
                            scheduler.complete(&key, false);
                            jobs.remove(&key);
                        }
                    }
                }
            }
            // 5) 槽位腾出后的递延恢复。
            recover_deferred!(scheduler, deferred);
        }
    }

    /// A3.1/T9：执行真实落库（io 锁串行）。**页循环**：按 `prepare_page_bounded`
    /// 的游标与页状态推进（256 键/4 MiB 每批；每批一次真实 `write_batch` 事务 +
    /// `apply_report`），直到 Complete / 无可写页——257+ 键、稀疏 dirty、超大键
    /// （页空 → 有后续键则跳过推进，无后续键即止）都在本次服务内收敛。
    /// 观察已被新观察接管/无待写事实 = `Ok(())`（正常生命周期，不记监督）；
    /// 失败返回分类（durable 不动，后续按类恢复）。
    /// A6 终审 B1：不再丢弃游标/状态——旧实现的「固定从头扫描」使首 256 项
    /// 干净或首项超大时的后续 dirty 永远写不到。
    async fn execute_hint_write(
        inner: &AdapterInner,
        authorized: AuthorizedHintObservation,
    ) -> Result<bool, (super::hint_writer::WriteFailureClass, String)> {
        use super::async_question::HintStoreError;
        use super::hint_state::PageStatus;
        use super::hint_writer::WriteFailureClass;
        let _io = inner.interaction_hint_io.lock().await;
        let sent = authorized.observation.clone();
        {
            let observations = inner
                .hint_observations
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let Some(observations) = observations.as_ref() else {
                return Ok(false);
            };
            if observations.scopes.get(&sent.key) != Some(&(sent.owner.clone(), authorized.scope)) {
                return Ok(false);
            }
        }
        let store = inner
            .interaction_hint_store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(store) = store else {
            return Err((WriteFailureClass::Terminal, "hint store missing".into()));
        };
        let mut cursor = None;
        // 终审 Blocker 4：本次服务内的超大键跳过集（不进游标）。
        let mut skip = std::collections::HashSet::new();
        loop {
            let (page, next, status) = {
                let observations = inner
                    .hint_observations
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let Some(observations) = observations.as_ref() else {
                    return Ok(false);
                };
                observations.state.prepare_page_bounded_skipping(
                    &sent,
                    Some(authorized.scope),
                    cursor.as_ref(),
                    super::hint_state::HINT_BATCH_KEY_LIMIT,
                    super::hint_state::HINT_BATCH_BYTE_BUDGET,
                    &mut skip,
                )
            };
            if page.hints.is_empty() {
                // 终审 Blocker 1：**凡是带有效游标的续页都必须推进**——空 `More`
                // 页（前 256 键全干净、其后仍有 dirty）与 `Oversized`（超大键已
                // 越过）都是「本页无可写、但扫描未到底」；只有 Complete/Stale/
                // InvalidBudget 或游标缺失才结束。旧实现只放行 Oversized → 空
                // More 页会丢弃其后的全部 dirty 项。
                match (status, next) {
                    // 空页但带游标：继续（空 More / Oversized 越过）。
                    (PageStatus::More, Some(next)) => cursor = Some(next),
                    (PageStatus::Oversized, next) => {
                        // 终审 Blocker 4：超大键已进 skip（游标不含它）；记可见失败，
                        // 有游标则继续、无游标（起点即超大键）则结束本次服务。
                        Self::record_hint_write_supervision(
                            inner,
                            &sent.key.thread_id,
                            super::hint_writer::WriteFailureClass::Terminal,
                            "hint entry exceeds batch byte budget; skipped".into(),
                            1,
                            None,
                            0,
                        );
                        match next {
                            Some(_next) => return Ok(true),
                            None => return Ok(false),
                        }
                    }
                    _ => break,
                }
                continue;
            }
            // A6 终审 B1 修复：apply_report_scoped 需要与报文**同源**的 observation
            //（token 有界化后 sent.hints 为空；本页行必须挂进批内 observation，
            // 否则 Applied 无人认领、dirty 不清 → 后续观察重复落库）。
            let page_observation = super::hint_state::HintObservation {
                key: sent.key.clone(),
                owner: sent.owner.clone(),
                mirror_generation: sent.mirror_generation,
                hints: page.hints.clone(),
            };
            let batch = page.hints.clone();
            let epoch = batch[0].version.epoch;
            let permit = authorized.permit.clone();
            let store_for_write = store.clone();
            let result = tokio::task::spawn_blocking(move || {
                store_for_write.write_batch(
                    epoch,
                    &batch,
                    chrono::Utc::now().timestamp_millis(),
                    &permit,
                )
            })
            .await;
            let report = match result {
                Ok(Ok(report)) => report,
                Ok(Err(error)) => {
                    let class = match &error {
                        HintStoreError::Fenced
                        | HintStoreError::OwnerFenced
                        | HintStoreError::ScopeFenced => WriteFailureClass::Fenced,
                        HintStoreError::VersionCollision
                        | HintStoreError::VersionExhausted
                        | HintStoreError::Storage => WriteFailureClass::Temporary,
                        HintStoreError::InvalidData => WriteFailureClass::Terminal,
                    };
                    return Err((class, format!("{error:?}")));
                }
                Err(join_error) => {
                    return Err((
                        WriteFailureClass::Temporary,
                        format!("hint write task join failed: {join_error}"),
                    ));
                }
            };
            {
                let mut observations = inner
                    .hint_observations
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let Some(observations) = observations.as_mut() else {
                    return Ok(false);
                };
                if observations.scopes.get(&sent.key)
                    != Some(&(sent.owner.clone(), authorized.scope))
                {
                    return Ok(false);
                }
                observations.state.apply_report_scoped(
                    &page_observation,
                    authorized.scope,
                    &report,
                );
            }
            // 终审 Blocker 3：**每页后让位**——More 表示本线程仍有续批，返回
            // true 由 worker 重排到队尾（其他线程因此获得公平轮转）。
            match status {
                PageStatus::More => return Ok(true),
                _ => return Ok(false),
            }
        }
        Ok(false)
    }

    /// R18：把投影里的题目事实写穿到持久提示（**仅变化时落库**；无存储/无题即跳过）。
    ///
    /// 只写"事实"（answered/pending/unknown），不写题干/答案/信封。用途：重启后相关
    /// 历史未加载时仍能给「已知但未核对」的题一个占位，而不是把"没看到"当"没答过"。
    #[cfg(test)]
    async fn persist_interaction_hints(
        &self,
        key: &ThreadKey,
        questions: &[super::async_question::AsyncQuestionView],
    ) {
        if questions.is_empty() {
            return;
        }
        let _io = self.inner.interaction_hint_io.lock().await;
        if !self.load_interaction_hints_locked(key).await {
            return;
        }
        let store = self
            .inner
            .interaction_hint_store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(store) = store else {
            return;
        };
        let mut changed: Vec<super::async_question::InteractionHint> = Vec::new();
        {
            let cache = self
                .inner
                .interaction_hints_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let existing = cache.get(&key.thread_id);
            for question in questions {
                let fact = match question.state {
                    super::async_question::InteractionState::Answered => "answered",
                    super::async_question::InteractionState::Unknown => "unknown",
                    _ => "pending",
                };
                let unchanged = existing.is_some_and(|hints| {
                    hints.iter().any(|hint| {
                        hint.thread_id == key.thread_id
                            && hint.source_turn_id == question.source_turn_id
                            && hint.source_item_id == question.source_item_id
                            && hint.question_index == question.question_index
                            && hint.last_fact == fact
                    })
                });
                if !unchanged {
                    changed.push(super::async_question::InteractionHint {
                        thread_id: key.thread_id.clone(),
                        source_turn_id: question.source_turn_id.clone(),
                        source_item_id: question.source_item_id.clone(),
                        question_index: question.question_index,
                        last_fact: fact.to_string(),
                        witness: None,
                        evidence_state: None,
                    });
                }
            }
        }
        if changed.is_empty() {
            return;
        }
        let rows = changed.clone();
        let at = chrono::Utc::now().timestamp_millis();
        let written = rows.clone();
        // 落库在阻塞池（不持任何锁、不阻塞投影路径）；失败由存储自身记日志。
        let _ = tokio::task::spawn_blocking(move || {
            for hint in &written {
                store.upsert(hint, at);
            }
        })
        .await;
        // 写穿缓存（下一轮比较据此去重）。
        let mut cache = self
            .inner
            .interaction_hints_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let entry = cache
            .entry(key.thread_id.clone())
            .or_insert_with(|| Arc::new(Vec::new()));
        let mut merged = (**entry).clone();
        for hint in rows {
            if let Some(slot) = merged.iter_mut().find(|existing| {
                existing.source_turn_id == hint.source_turn_id
                    && existing.source_item_id == hint.source_item_id
                    && existing.question_index == hint.question_index
            }) {
                *slot = hint;
            } else {
                merged.push(hint);
            }
        }
        *entry = Arc::new(merged);
    }

    /// T02 测试缝：**同步**安装一份契约证据（绑定当前代际与探测目标）。
    ///
    /// 集成测试的 fixture 是同步构造的（不能 await `ensure_contract_evidence`）；
    /// 生产代码只经 [`Self::ensure_contract_evidence`] 的读取+守卫路径安装。
    #[doc(hidden)]
    pub fn set_contract_evidence_snapshot(
        &self,
        evidence: super::capability::DesktopContractEvidence,
    ) {
        let epoch = self.inner.epoch.load(Ordering::SeqCst);
        // 与 probe_target 锁定同一个 probe_key（若尚未解析），并推进世代防止后台
        // `ensure_schema_evidence` 迟到的 `resolve_probe_key_with` 原地改写 `target.key`。
        let target = {
            let mut slot = self
                .inner
                .probe_target
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(cur) = slot.as_mut() {
                if cur.key.is_none() {
                    cur.key = Some(evidence.probe_key.clone());
                    self.inner
                        .probe_key_generation
                        .fetch_add(1, Ordering::SeqCst);
                }
            }
            slot.clone()
        };
        *self
            .inner
            .contract_evidence
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some((epoch, target, evidence));
    }

    /// T02 测试缝：契约安装定序窗（生产恒 None）。
    #[doc(hidden)]
    pub fn set_contract_install_gate(&self, gate: Option<Box<dyn Fn() + Send + Sync>>) {
        *self
            .inner
            .contract_install_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = gate;
    }

    /// C03 测试缝：开关继承窗内的**自动**后台 SHA 核验（生产恒开）。测试关掉后
    /// 手动驱动 [`Self::verify_package_sha_now`]，让「待核对 → 已核对」两相都可
    /// 确定性断言。
    #[doc(hidden)]
    pub fn set_package_sha_auto_verify_enabled(&self, enabled: bool) {
        self.inner
            .package_sha_auto_verify
            .store(enabled, std::sync::atomic::Ordering::SeqCst);
    }

    /// T02 测试缝：固定契约目标（生产恒 None → 官方运行包定位）。
    #[doc(hidden)]
    pub fn set_contract_target_override(&self, target: Option<ContractTarget>) {
        *self
            .inner
            .contract_target_override
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = target;
    }

    fn run_contract_install_gate(&self) {
        let gate = self
            .inner
            .contract_install_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(gate) = gate {
            gate();
        }
    }

    /// T02：把证据装进**读取发起时捕获的身份**（旧代际/旧目标的迟到结果不安装、
    /// 不落账）。返回是否安装。
    ///
    /// R07：安装成功即刷新**展示记录**（这次**实际展示**的 support 快照 + 能力身份）
    /// ——后续真实重连换代导致槽失配时，投影沿用它与 [`Self::capability_identity`]
    /// 的展示面（不参与授权）。
    fn install_contract_evidence(
        &self,
        captured: &ProbeTarget,
        probe_key: &str,
        evidence: DesktopContractEvidence,
    ) -> bool {
        // 展示记录在锁外先算好（`with_current_probe_target` 闭包持 target 锁，
        // 闭包内不取 profile 锁，避免锁序纠缠）。
        let record = super::capability::DisplaySupport {
            epoch: captured.epoch,
            platform: captured.platform.clone(),
            build: captured.build.clone(),
            probe_key: captured.key.clone().or_else(|| Some(probe_key.to_string())),
            // C03：包指纹 = **取证时**绑定——证据自带读前读后一致的 (len, mtime)
            //（`read_desktop_contract` 的同一观测），与 `package_sha256` 同源；不是
            // 安装时对盘上文件的另一次 stat（那会把 A 的结论配上 B 的指纹）。证据
            // 未带指纹（老证据）→ None = 保守不沿用。
            package_fingerprint: evidence.package_size.zip(evidence.package_mtime_ms),
            // C03：取证时的内容 SHA 随记录走——重连沿用前按它核验当前包。
            package_sha256: evidence.package_sha256.clone(),
            identity: super::capability::capability_identity_of(
                &evidence.probe_key,
                &evidence.package_sha256,
                evidence.rule_version,
            ),
            support: self.support_snapshot_for(&captured.key, probe_key, &evidence),
        };
        // 注意：`with_current_probe_target` 内部持 `probe_target` 锁执行闭包——
        // 闭包内**不得**再调 `probe_target_snapshot()`（同锁重入 = 自锁死）。
        // 槽位里存发起时捕获的同一份目标（守卫已保证它仍是当前目标）。
        self.with_current_probe_target(captured, || {
            *self
                .inner
                .package_sha
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(PackageIdentity {
                epoch: captured.epoch,
                probe_key: probe_key.to_string(),
                sha256: evidence.package_sha256.clone(),
            });
            *self
                .inner
                .contract_evidence
                .lock()
                .unwrap_or_else(|e| e.into_inner()) =
                Some((captured.epoch, Some(captured.clone()), evidence));
            *self
                .inner
                .contract_failure
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = None;
            *self
                .inner
                .display_support
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(record.clone());
        })
        .is_some()
    }

    /// R07（Important-2）：安装时的逐操作 support **展示快照**——用同一
    /// [`super::capability::OperationPolicy`] 在"无展示事实"的上下文上求一次值，
    /// 因而天然覆盖 shipped / observed / contract / schema **全部**证据来源
    /// （靠 schema 或真实成功放行、契约未匹配的操作——未知 build 审批是典型——
    /// 记录里也是 `Supported`，不会在重连窗被降级成 `Unmatched`）。
    ///
    /// 上下文取 `idle` + 无 pending/pause：support **只**取决于证据与识别完成度，
    /// 与运行态/暂停无关（T03 语义），故这些运行态字段取值不影响结果。
    fn support_snapshot_for(
        &self,
        captured_key: &Option<String>,
        probe_key: &str,
        evidence: &DesktopContractEvidence,
    ) -> std::collections::BTreeMap<CodexOperation, super::capability::SupportState> {
        let caps = self.current_caps();
        let mut shipped = std::collections::BTreeMap::new();
        shipped.insert(CodexOperation::Send, caps.send);
        shipped.insert(CodexOperation::CommandApproval, caps.command);
        // 精确逐能力：file 审批没有独立 shipped 位（与投影路径同一口径）。
        shipped.insert(CodexOperation::BlockingInput, caps.blocking_input);
        shipped.insert(CodexOperation::Interrupt, caps.interrupt);

        // 与投影同一份事实来源：observed 按**当前完整目标**（probe key + 包 SHA），
        // schema 走当前审批策略（未知 build 的合法词来源）。
        let observed_target = Some(super::capability::ObservedTarget {
            probe_key: captured_key
                .clone()
                .unwrap_or_else(|| probe_key.to_string()),
            package_sha256: evidence.package_sha256.clone(),
        });
        let observed = self
            .inner
            .observed_operations
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|source| source.observed(observed_target.as_ref()))
            .unwrap_or_default();
        let approval = self.approval_policy();
        let mut schema = std::collections::BTreeMap::new();
        for (kind, operation) in [
            (
                super::types::PendingKind::CommandApproval,
                CodexOperation::CommandApproval,
            ),
            (
                super::types::PendingKind::FileChangeApproval,
                CodexOperation::FileChangeApproval,
            ),
        ] {
            let on = approval
                .for_kind(kind)
                .iter()
                .any(|word| word == super::pending::DECISION_ACCEPT);
            schema.insert(operation, on);
        }

        let context = OperationContext {
            target_fresh: true,
            auto_adapt_enabled: true,
            runtime_status: "idle".into(),
            blocking_pending: false,
            queue_paused: false,
            read_evidence: false,
            shipped,
            observed,
            schema,
            contract: evidence.matches.clone(),
            contract_identified: true,
            contract_error: None,
            display_support: std::collections::BTreeMap::new(),
            display_identity_verified: false,
        };
        OperationPolicy
            .evaluate(&context)
            .operations
            .into_iter()
            .map(|(operation, status)| (operation, status.support))
            .collect()
    }

    /// 只读诊断不建立连接、不生成投影事件、不写穿交互提示。
    pub async fn desktop_observation(
        &self,
        key: Option<&ThreadKey>,
    ) -> super::adapt_status::DesktopObservation {
        let epoch = self.inner.epoch.load(Ordering::SeqCst);
        let connected = self
            .inner
            .conn
            .lock()
            .await
            .as_ref()
            .is_some_and(|conn| !conn.is_closed() && conn.epoch() == epoch);
        let mirrors = self.inner.mirrors.lock().await;
        let same_epoch = self.inner.epoch.load(Ordering::SeqCst) == epoch;
        let connected = connected && same_epoch;
        let mirror = key
            .and_then(|key| mirrors.get(key))
            .filter(|m| m.revision().is_some());
        super::adapt_status::DesktopObservation {
            endpoint: if connected {
                "connected"
            } else {
                "ownership_unknown"
            },
            accessibility: super::adapt_status::accessibility_status(),
            thread: match mirror {
                Some(m) if connected && !m.is_stale() => "ipc_observed",
                Some(_) => "stale",
                None => "unknown",
            },
        }
    }

    pub fn diagnostic_operations(&self, key: Option<&ThreadKey>) -> EffectiveOperations {
        let observed = key.and_then(|key| {
            self.inner
                .interaction_facts
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(key)
                .filter(|facts| !facts.stale)
                .map(|facts| {
                    (
                        facts.runtime_status.clone(),
                        !facts.pending.is_empty(),
                        facts.queue_paused,
                    )
                })
        });
        let (runtime, pending, paused) =
            observed.unwrap_or_else(|| ("unknown".into(), false, false));
        let mut operations = self.compute_operations(runtime, pending, paused);
        if self.send_gate_static_cached().is_err() {
            if let Some(send) = operations.operations.get_mut(&CodexOperation::Send) {
                send.allowed = false;
                send.reason_code = Some("capability_unverified".into());
            }
        }
        operations
    }

    /// T02：逐操作有效集合（异步入口：先用已装载/持久证据，缺则只读识别一次）。
    ///
    /// 与投影路径同一算法：这里返回的集合就是投影里的 `effectiveOperations`
    /// （调用方不自行拼按钮）。
    /// **不触发包扫描**：契约识别由连接建立/会话打开路径按需触发（单飞、幂等），
    /// 端点门/队列视图只消费**当前已装载**的事实（避免每次轮询重读安装包）。
    pub async fn effective_operations(&self, key: &ThreadKey) -> EffectiveOperations {
        self.projection(key).await.effective_operations
    }

    /// T02：按需识别当前运行包的逐操作契约（幂等；单飞；取消安全）。
    ///
    /// 顺序（每一步都重新核对身份才有资格继续）：
    /// 1. 自动适配关闭 → 不取新证据（已装证据保留，活门在策略里压回）；
    /// 2. 取当前探测目标与完整指纹（拿不到 → 不识别、不落账）；
    /// 3. 证据槽已命中当前代际+目标 → 直接返回（零重读）；
    /// 4. **持久证据命中 → 零重读装回**（重启恢复路径；同键多包指纹 → 不猜）；
    /// 5. 单飞识别（取消即释放；失败记阶段/错误码，不抹历史成功）；
    /// 6. 身份守卫下安装 + 落账 + 重发布（无 Desktop 新帧也能推达 UI）。
    pub async fn ensure_contract_evidence(&self) {
        if !self.auto_adapt_enabled() {
            return;
        }
        let Some(target) = self.probe_target_snapshot() else {
            return;
        };
        let epoch = target.epoch;
        let probe_key = self.resolve_probe_key(&target).await;
        let bound_target = self.probe_target_snapshot();
        if self.inner.epoch.load(Ordering::SeqCst) != epoch
            || !bound_target.as_ref().is_some_and(|current| {
                current.epoch == target.epoch
                    && current.platform == target.platform
                    && current.build == target.build
            })
        {
            return;
        }
        // 槽命中：同一代际 + 同一目标 + 同一指纹 → 零重读。
        if self.contract_slot_matches(epoch, &probe_key) {
            return;
        }
        // 持久证据：重启/重连零重读装回（失败观测不抹成功）。
        // R17：复用前**核对当前包内容**（大小 + mtime）——同 build/CLI 但包被替换时
        // 旧结论不得安装；老行未记录指纹 → 同样不复用（重新只读识别）。
        let current_package = self
            .contract_target_for(&probe_key, epoch)
            .ok()
            .and_then(|target| std::fs::metadata(&target.package_path).ok())
            .and_then(|meta| {
                let mtime = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as i64);
                mtime.map(|mtime| (meta.len(), mtime))
            });
        // H14：stat 只是快速预筛；**内容哈希**一致才允许复用缓存结论。
        let current_sha = if current_package.is_some() {
            let package_path = self
                .contract_target_for(&probe_key, epoch)
                .ok()
                .map(|target| target.package_path);
            match package_path {
                Some(path) => tokio::task::spawn_blocking(move || {
                    super::probe::desktop_contract::hash_package(&path)
                })
                .await
                .ok()
                .and_then(Result::ok),
                None => None,
            }
        } else {
            None
        };
        if let Some(rows) = self
            .contract_store_ref()
            .and_then(|store| store.load(&probe_key, CONTRACT_RULE_VERSION))
        {
            if let Some(evidence) = DesktopContractEvidence::from_rows(&rows, CONTRACT_RULE_VERSION)
                .and_then(|evidence| evidence.pinned_to_current_package(current_package))
                .filter(|evidence| current_sha.as_deref() == Some(evidence.package_sha256.as_str()))
            {
                self.run_contract_install_gate();
                let captured = bound_target.clone().unwrap_or_else(|| target.clone());
                if !self.install_contract_evidence(&captured, &probe_key, evidence) {
                    return;
                }
                *self
                    .inner
                    .contract_attempted
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some((epoch, probe_key));
                self.republish_all_projections().await;
                return;
            }
        }
        // 单飞：等待者与后来的调用在同一把锁上排队；任务取消即释放。
        let _guard = self.inner.contract_inflight.lock().await;
        // 双检：等待期间可能已有别的任务装好。
        if self.contract_slot_matches(epoch, &probe_key) || self.auto_adapt_disabled_now() {
            return;
        }
        let attempted = self
            .inner
            .contract_attempted
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if attempted.as_ref() == Some(&(epoch, probe_key.clone())) {
            return;
        }
        let contract_target = match self.contract_target_for(&probe_key, epoch) {
            Ok(target) => target,
            Err(error) => {
                self.record_contract_failure(epoch, &probe_key, &error);
                return;
            }
        };
        let reader = self
            .inner
            .contract_reader
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .unwrap_or_else(|| Arc::new(ProductionContractReader));
        let evidence = reader.read(contract_target).await;
        // 身份守卫：读取返回后、安装前（窗内换代/换目标 → 拒绝）。
        self.run_contract_install_gate();
        let captured = bound_target.clone().unwrap_or_else(|| target.clone());
        match evidence {
            Ok(evidence) => {
                if !self.install_contract_evidence(&captured, &probe_key, evidence.clone()) {
                    log::info!(
                        "codex-ipc contract: key={probe_key} 证据到达时身份已换代，拒收（不落账）"
                    );
                    return;
                }
                *self
                    .inner
                    .contract_attempted
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some((epoch, probe_key.clone()));
                if let Some(store) = self.contract_store_ref() {
                    store.store(&evidence, chrono::Utc::now().timestamp_millis());
                }
                log::info!(
                    "codex-ipc contract: key={probe_key} sha={} matches={:?}",
                    evidence.package_sha256,
                    evidence
                        .matches
                        .iter()
                        .map(|(op, m)| (*op, m.base_version))
                        .collect::<Vec<_>>()
                );
                self.republish_all_projections().await;
            }
            Err(error) => {
                self.record_contract_failure(epoch, &probe_key, &error);
            }
        }
    }

    fn auto_adapt_disabled_now(&self) -> bool {
        !self.auto_adapt_enabled()
    }

    fn contract_store_ref(&self) -> Option<Arc<dyn ContractEvidenceStore>> {
        self.inner
            .contract_store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn contract_slot_matches(&self, epoch: u64, probe_key: &str) -> bool {
        if self.inner.epoch.load(Ordering::SeqCst) != epoch {
            return false;
        }
        let Some(current) = self.probe_target_snapshot() else {
            return false;
        };
        let Some(key) = current.key.as_deref() else {
            return false;
        };
        if key != probe_key {
            return false;
        }
        let slot = self
            .inner
            .contract_evidence
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        matches!(slot, Some((slot_epoch, slot_target, _)) if slot_epoch == epoch && slot_target == Some(current))
    }

    fn record_contract_failure(&self, epoch: u64, probe_key: &str, error: &ProtocolError) {
        let code = super::probe::desktop_contract::contract_error_code(error);
        log::info!("codex-ipc contract: key={probe_key} 识别失败（{code}），对应动作保持关闭");
        *self
            .inner
            .contract_attempted
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some((epoch, probe_key.to_string()));
        *self
            .inner
            .contract_failure
            .lock()
            .unwrap_or_else(|e| e.into_inner()) =
            Some((epoch, probe_key.to_string(), code.to_string()));
    }

    fn contract_target_for(
        &self,
        probe_key: &str,
        epoch: u64,
    ) -> Result<ContractTarget, ProtocolError> {
        if let Some(target) = self
            .inner
            .contract_target_override
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            return Ok(target);
        }
        let target = self.probe_target_snapshot().ok_or_else(|| {
            ProtocolError::InvalidState("no probe target for contract discovery".into())
        })?;
        // 用**已解析的完整指纹**构造 ProbeKey（含 cli_id 段）：契约证据的复用键
        // 必须与账本同键，否则同一 build 会因缺 cli_id 被当成两个目标。
        let mut parts = probe_key.split('|');
        let platform = parts.next().unwrap_or(&target.platform).to_string();
        let build = parts.next().filter(|part| *part != "-").map(str::to_string);
        let cli = parts.next().filter(|part| *part != "-").map(str::to_string);
        let key = super::probe::fingerprint::ProbeKey::new(
            &platform,
            build.as_deref().or(Some(target.build.as_str())),
            cli.as_deref(),
        );
        super::probe::desktop_contract::resolve_contract_target_for(&platform, &key, epoch)
    }

    fn stamp_queue_pause(&self, key: &ThreadKey, mut p: ThreadProjection) -> ThreadProjection {
        p.queue_paused = self.queue_paused_of(key);
        p
    }

    /// 该 Thread 是否处于队列暂停（EXISTS 任意行；读失败按 true 保守——与
    /// router 的 `queue_paused_or_fallback` 同口径；未装配事实源 = false）。
    /// A2.2/T8：队列暂停**内存事实**（投影/盖章消费面）。镜像临界区内一律读本
    /// 方法——事实源（可能读 DB）只在镜像锁外的刷新点同步调用（`projection`
    /// 入口、`fresh_projection`/`publish_projection` 入口、republish 变化点，
    /// 与既有 T02「锁外读」同形）；装载前如实给缺省 `false`。权威写门另行直读
    /// 事实源（[`Self::queue_paused_authoritative`]）。
    /// 暂停事实（投影/展示面）。终审 Blocker 1：事实改后台装载后，**未装载必须
    /// 保守视为「暂停」**——否则 kick 装载前的窗口会把暂停队列当未暂停放开
    ///（b06/f08p_r06 的「暂停时默认不可提交」合同）。装载值为 false 才放开。
    fn queue_paused_of(&self, key: &ThreadKey) -> bool {
        self.inner
            .pause_facts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key.thread_id)
            .and_then(|f| f.paused)
            .unwrap_or(true)
    }

    /// A2.2/T8：**权威写门**消费面——直读事实源（语义与既有 T02 锁外读一致；
    /// mutation 的最终资格复核不用可能滞后的展示事实）。
    fn queue_paused_authoritative(&self, key: &ThreadKey) -> bool {
        let src = self
            .inner
            .queue_pause_source
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        src.map(|f| f(&key.thread_id)).unwrap_or(false)
    }

    /// A2.2/T8：变化点同步刷新（republish 入口）——事实源单次调用 + 版本化安装。
    /// 返回值 = 本次是否发生事实变化（供变化点决定是否重发布）。
    /// A2/M4：读取世代在取值前登记（按 thread_id），迟到读不覆盖新读。
    /// 终审 Blocker 1：**后台**刷新暂停事实（状态帧/GET/重发布路径用）——
    /// 事实源可能读共享 DeviceStore，绝不能在广播路径同步调用。
    /// 装载/变化后由变化点重发布（暂停位变化 → 发布）。
    fn kick_pause_fact(&self, key: &ThreadKey) {
        {
            let mut kicks = self
                .inner
                .pause_fact_kick
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if !kicks.insert(key.thread_id.clone()) {
                return;
            }
        }
        let adapter = self.clone();
        let key = key.clone();
        tauri::async_runtime::spawn(async move {
            // 终审 Major 2：**先领读世代再读取**（旧实现读完后才领号，导致
            // 更晚开始的读可能拿到更小的号，晚到覆写新值）。
            let generation = {
                let mut reads = adapter
                    .inner
                    .pause_fact_reads
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let entry = reads.entry(key.thread_id.clone()).or_insert(0);
                *entry += 1;
                *entry
            };
            let read = {
                let adapter_read = adapter.clone();
                let key_read = key.clone();
                tokio::task::spawn_blocking(move || {
                    adapter_read.queue_paused_source_read(&key_read)
                })
                .await
                .ok()
                .flatten()
            };
            if let Some(value) = read {
                let changed = adapter.install_pause_fact(&key, value, generation);
                if changed {
                    adapter.republish_thread_projection(&key).await;
                }
            }
            adapter
                .inner
                .pause_fact_kick
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&key.thread_id);
        });
    }

    /// 终审 Blocker 1：**后台**刷新适配事实（同上；变化 → 重发布）。
    fn kick_adapt_fact(&self) {
        if self
            .inner
            .adapt_fact_kick
            .swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            return;
        }
        let generation = {
            let mut reads = self
                .inner
                .adapt_fact_reads
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            *reads += 1;
            *reads
        };
        let adapter = self.clone();
        tauri::async_runtime::spawn(async move {
            let read = {
                let adapter_read = adapter.clone();
                tokio::task::spawn_blocking(move || adapter_read.auto_adapt_gate_read())
                    .await
                    .ok()
                    .flatten()
            };
            if let Some(value) = read {
                let changed = {
                    // 终审 Major 2：安装前核对读世代（晚到结果不覆盖更新的读）。
                    let reads = adapter
                        .inner
                        .adapt_fact_reads
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    if *reads != generation {
                        drop(reads);
                        adapter
                            .inner
                            .adapt_fact_kick
                            .store(false, std::sync::atomic::Ordering::Release);
                        return;
                    }
                    drop(reads);
                    let mut fact = adapter
                        .inner
                        .adapt_fact
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    let changed = fact.1 != Some(value);
                    if changed {
                        fact.0 = fact.0.wrapping_add(1);
                        fact.1 = Some(value);
                    }
                    changed
                };
                if changed {
                    adapter.republish_all_projections().await;
                }
            }
            adapter
                .inner
                .adapt_fact_kick
                .store(false, std::sync::atomic::Ordering::Release);
        });
    }

    fn refresh_pause_fact(&self, key: &ThreadKey) -> bool {
        let generation = {
            let mut reads = self
                .inner
                .pause_fact_reads
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let entry = reads.entry(key.thread_id.clone()).or_insert(0);
            *entry += 1;
            *entry
        };
        let Some(value) = self.queue_paused_source_read(key) else {
            return false;
        };
        self.install_pause_fact(key, value, generation)
    }

    fn queue_paused_source_read(&self, key: &ThreadKey) -> Option<bool> {
        let src = self
            .inner
            .queue_pause_source
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        src.map(|f| f(&key.thread_id))
    }

    fn install_pause_fact(&self, key: &ThreadKey, paused: bool, generation: u64) -> bool {
        // 终审 M2：世代核对与安装**同一临界区**——先取 facts 锁，再在锁内比较
        // 读取世代；否则「核对通过 → 释放 reads → 新读完成安装 → 本读覆写」的
        // 窗口仍会让旧结果覆盖新值（锁序固定 reads → facts，与其他站点一致）。
        let mut facts = self
            .inner
            .pause_facts
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        {
            let reads = self
                .inner
                .pause_fact_reads
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if reads.get(&key.thread_id).copied().unwrap_or(0) != generation {
                return false;
            }
        }
        let fact = facts.entry(key.thread_id.clone()).or_insert(PauseFact {
            version: 0,
            paused: None,
        });
        let changed = fact.paused != Some(paused);
        if changed {
            fact.version = fact.version.wrapping_add(1);
            fact.paused = Some(paused);
        }
        changed
    }

    /// 复审 R-T4：**单线程**投影重发布（暂停变化点触发：前置落行/撤回/resume/
    /// settle）——发布序号经 CAS 预留（round 5 W1），SSE 下游按 F5 决胜穿透收到
    /// `queuePaused` 翻转帧。无镜像的 key 跳过（不发布 stale 空投影，与
    /// `republish_all_projections` 同纪律；恢复出口 = 连接复活后的状态帧流量）。
    ///
    /// 复审 round 4（V1）：**按实际状态变化发布**——本路径发布的语义事实只有
    /// `queuePaused`（revision 等其余字段由 Desktop 状态帧路径自然推进）。与
    /// [`Self::pause_published`] 记录的上次发布值相同 → 跳过发布：调度循环消费
    /// 自身通知 / 周期对账反复结算同一线程时，不得因暂停事实不变而再次发布
    ///（旧实现的无界自激循环：settle→republish→新 local_seq→settle→…）。真实
    /// 翻转（落行 true / 撤回·resume false）与「镜像缺席错过窗口后的首次收敛」
    /// （tracker 无记录）照常发布——resume 的反向通知不受影响。
    ///
    /// 复审 round 7（Q1）：`projection()` 盖章的 `queue_paused` 只是**先前观察**，
    /// 不再参与去重判定——事实以 grant 临界区内的重读值为准（见
    /// [`Self::pause_publish_grant_display`]），广播内容同样是重核值。同值恢复（观察后、
    /// grant 前真实 resume 清行）由此正确收敛为静默，旧观察无法复活成 stale true。
    pub async fn republish_thread_projection(&self, key: &ThreadKey) {
        if !self.has_mirror(key).await {
            return;
        }
        // 终审 Blocker 1：变化点刷新暂停事实——**写者已提交后**调用本入口，
        // 允许一次同步读（这是「落行→通知」链路唯一可接受的读点，且不在广播
        // 临界区内）；广播/GET 路径一律走 kick（见 projection/publish_projection）。
        self.refresh_pause_fact(key);
        self.kick_adapt_fact();
        let p = self.projection(key).await;
        // 复审 round 4（V3）：同 `republish_all_projections`——观察被后续发布越过
        // 时重观察，暂停事实以重观察值为准做去重判定。
        let p = self.refresh_if_projection_stale(key, p).await;
        // 复审 round 7（Q1）测试缝：观察与 refresh 全部完成、grant 循环之前的定序
        // 窗（生产恒 None 直通）。窗内完成的同值恢复等事实变更，不得被缝前旧观察
        // 的提交越过。
        self.run_pause_observe_gate();
        // 复审 round 5（W1）：同全入口协议——CAS 预留发布序号，观察被越过 →
        // 重观察后再预留（重试有界且只由别人的真实发布驱动，不构成自激环）；
        // tracker 在实际取得发布资格后才提交（round 4 的「检查后即记录」会让
        // 放弃的尝试留下未发布值的假记录，后续同值真实发布会被误抑制）。
        // 复审 round 6（Q1-W1 收口）：去重判定、CAS 预留与 tracker 登记**同一
        // std::Mutex 临界区**（无 await，可短临界区持有）——旧实现三步分离，
        // 「资格已预留、tracker 未登记」的跨线程窗里，并发 resume 的去重判定读
        // 不到待提交值而误抑制恢复事实；旧暂停值随后照旧广播，DB 已恢复而投影
        // 说暂停，第三次真实变化反被去重吞掉（Q1② 红测窗口）。
        // 复审 round 7（Q1）：去重判定的事实输入改为 grant 临界区内重读
        // （`p.queue_paused` 只是先前观察，不传入）——观察后、提交前完成的同值
        // 恢复不再能被旧观察越过（红测
        // `sse_pause_stale_observation_cannot_survive_same_value_resume`）。
        let mut p = p;
        let mut retries = 0u32;
        loop {
            match self.pause_publish_grant_display(key, p.local_seq, p.display_stamp.as_ref()) {
                PausePublishGrant::Deduped => return,
                PausePublishGrant::Granted(seq, paused) => {
                    // 复审 round 7（Q1）：广播内容 = grant 临界区内的重核值（不是
                    // 本函数先前的观察值）——发布的事实与去重判定/tracker 登记同源。
                    p.queue_paused = paused;
                    // 复审 round 6（Q1-W1 收口）测试缝：**资格已取得、tracker 已
                    // 登记**（同一临界区完成后的合法定序点；生产恒 None 直通）。
                    self.run_pause_reserve_gate();
                    self.publish_at_seq(p, seq).await;
                    return;
                }
                PausePublishGrant::Conflict if retries >= Self::PUBLISH_REOBSERVE_MAX => return,
                PausePublishGrant::Conflict => {
                    retries += 1;
                    p = self.projection(key).await;
                }
            }
        }
    }

    /// 复审 round 6（Q1-W1 收口）：**去重判定 + 发布资格预留 + tracker 登记**的
    /// 原子段。三步在同一 `pause_published` 短临界区内完成（CAS 是纯原子操作、
    /// 无 await，同步短临界区合法；该锁只被本路径使用、无反向持有者，无新锁序）：
    /// 并发同路径发布者要么整体看到登记前状态、要么整体看到登记后状态，不再能
    /// 观察到「资格已预留、tracker 未登记」的中间态（Q1② 窗口闭合）。CAS 失败
    /// 不登记（W1：不留假记录）。
    ///
    /// 复审 round 7（Q1）：**暂停事实在本临界区内重读**（[`Self::queue_paused_of`]
    /// ，同步 SQLite 读），去重、登记与返回值一律以重读值为准——调用方先前的
    /// 观察（`projection()` 内 `stamp_queue_pause` 盖章）到本 grant 之间隔着 await
    /// 点与多线程切换，同值恢复（真实 resume 清行）可在该窗内完成，旧观察不再
    /// 代表当前事实；发布头只证明「已发布位置」，不证明暂停事实未变。事实读取
    /// 与去重判定/预留/登记由此同一原子边界，正确性论证：
    ///
    /// * 每个真实 DB 变更点（打断前置落行 / 撤回 / resume 清行）之后，同一 actor
    ///   **顺序**调用 `republish_thread_projection`（写→通知串行）；最后一次执行
    ///   到 grant 的重发布在锁内重读 DB ⇒ 要么广播当前事实、要么因「重读值 ==
    ///   上次广播值」正确去重——旧观察不再参与暂停事实判断，stale true 无法经
    ///   CAS 合法提交（settle 因 paused=false 不再主动重发布，也不能靠它纠偏）。
    /// * `Granted` 携带重读值，调用方在 `publish_at_seq` 前把它盖进投影——广播
    ///   内容必须是重核值。
    ///
    /// 锁序（round 7 审计结论，无反向边、无死锁环）：`pause_published` →
    /// `queue_pause_source`（短暂 clone 后即释锁）→ DB 连接（`DeviceStore::with`
    /// 闭包内，出闭包即释放）。全库无任何路径**持有** `queue_pause_source` 或
    /// DB 连接反向调用本方法：resume 端点（`clear_queue_pause` 返回后才
    /// `republish_thread_projection`）、interrupt 撤回臂（`clear_queue_pause_
    /// owned` 同理）、settle（`queue_pause` 读毕语句即结束）各写点均在调用
    /// republish 之前完成并释放连接锁；`pause_published` 全库仅本方法使用。
    ///
    /// 仅测试调用（生产一律走 [`Self::pause_publish_grant_display`]）。
    #[cfg(test)]
    fn pause_publish_grant(&self, key: &ThreadKey, observed: u64) -> PausePublishGrant {
        self.pause_publish_grant_display(key, observed, None)
    }

    fn pause_publish_grant_display(
        &self,
        key: &ThreadKey,
        observed: u64,
        stamp: Option<&crate::services::codex_question_skip::display::DisplayObservationStamp>,
    ) -> PausePublishGrant {
        let mut st = self
            .inner
            .pause_published
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // 复审 round 7（Q1）：以受保护提交边界的重读值为准（未装配事实源 = false，
        // 与 `queue_paused_of` 缺省口径一致）。
        let paused = self.queue_paused_of(key);
        if st.get(key).is_some_and(|prev| *prev == paused) {
            return PausePublishGrant::Deduped;
        }
        let reserved = match (self.inner.question_display.get(), stamp) {
            (Some(display), Some(stamp)) => display
                .with_publish_eligibility(stamp, || self.reserve_publish_seq(observed))
                .ok()
                .flatten(),
            _ => self.reserve_publish_seq(observed),
        };
        match reserved {
            Some(seq) => {
                st.insert(key.clone(), paused);
                PausePublishGrant::Granted(seq, paused)
            }
            None => PausePublishGrant::Conflict,
        }
    }

    /// 是否正在跑只读探测（#172 的「探测中」信号；T9 用它渲染骨架态）。
    pub fn probe_in_progress(&self) -> bool {
        self.inner.probe.inflight() > 0
    }

    /// 测试缝：收紧探测预算（生产恒 2/3/3s；用例不必真等 8s）。
    #[doc(hidden)]
    pub fn set_probe_budget(&self, budget: super::probe::runner::ProbeBudget) {
        *self
            .inner
            .probe_budget
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = budget;
    }

    fn probe_budget(&self) -> super::probe::runner::ProbeBudget {
        *self
            .inner
            .probe_budget
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// 当前是否处于「尚无证据、可探测」档（唯一允许探测的证据级别）。
    pub fn probe_eligible(&self) -> bool {
        self.current_profile().is_probe_eligible()
    }

    /// **首次 `state` 访问触发的只读探测**（#172；S1 改判据：看**证据**不看能力位）。
    ///
    /// 顺序（都不得阻断读路径）：
    /// 1. 本进程已确立读链证据（账本命中 / 探测通过，按连接代际 + build 目标隔离）
    ///    → 直接返回。兼容档 `state=true` 只是「可尝试」，**不能**再当「已取证」
    ///    短路（S0 §3.1 裁决：两维度分列）；
    /// 2. 非「尚无证据」档（closed / 不可达）→ 不探；
    /// 3. 自动适配关闭 → 不**自动**探（设计 §3.3；手动重探是显式入口，后续任务接线）；
    /// 4. 算/取指纹键（同 build 只算一次）→ 查账本：
    ///    * 有成功证据（含「成功后失败」的行）→ 确立证据，**零帧**复用；
    ///    * `failed` → 本 build 已判死（明确协议错），**本轮不探**（换 build /
    ///      `PROBE_EPOCH` 变更 / 用户显式重探才会再来）；
    ///    * `inconclusive` 未到重试点 → 本轮不探（到点后才重试）；
    /// 5. 探测（P0 `ensure_connection` + P1–P3）→ 落账本；通过才确立证据并**原地
    ///    重发布**已跟随线程（「已适配」投影随即生效）。
    ///
    /// 探测失败**不阻断**后续读路径（follow 照常尝试，读不通自有别的原因）。
    pub async fn ensure_read_evidence(&self, key: &ThreadKey) {
        if self.state_evidence_current() {
            return; // 本进程已确立证据（同代零帧复用）
        }
        if !self.probe_eligible() {
            return; // closed / 不可达：不探（判死档不因触发而复活）
        }
        if !self.auto_adapt_enabled() {
            return; // 关闭自动适配：阻止新的未知 build 自动探测（设计 §3.3）
        }
        // 已跟随该线程 = 生产读链在跑：探测会用临时 follow/unfollow 打扰它（wire 上
        // 后到的 following:false 会撤掉生产跟随）——此时不探，交给后续触发点。
        if self.inner.followings.lock().await.is_following(key) {
            return;
        }
        let Some(mut target) = self.probe_target_snapshot() else {
            return; // 还没 resolve 到 build：无法归因，不探（等下次连接）
        };
        let mut probe_key = self.resolve_probe_key(&target).await;
        if self.reuse_ledger_evidence(&target, &probe_key) {
            return;
        }
        let conn = match self.ensure_connection().await {
            Ok(conn) => conn,
            Err(e) => {
                // P0 不可达 = **没有证据**（Desktop 可能只是没起/冷启动），不是协议被
                // 证伪——记 inconclusive（带错误码），到退避点后再试。
                log::info!(
                    "codex-ipc probe: P0 不可达（{}），本轮不探（key={probe_key}）",
                    e.code()
                );
                self.apply_read_probe_result(
                    &target,
                    &probe_key,
                    &ProbeOutcome::Inconclusive {
                        stage: ProbeStage::P0,
                        error_code: e.code().to_string(),
                        duration_ms: 0,
                    },
                );
                return;
            }
        };
        // 建连可能换代：重新绑定该连接的目标与指纹，不能带着旧 key 探测新连接。
        let Some(connected_target) = self.probe_target_snapshot() else {
            return;
        };
        if connected_target.epoch != conn.epoch() {
            return;
        }
        if target.epoch != connected_target.epoch {
            target = connected_target;
            probe_key = self.resolve_probe_key(&target).await;
        }
        if self.with_current_probe_target(&target, || ()).is_none() {
            return;
        }
        // 单飞键带上线程：同 build 的两个线程各自触发时，A 线程的「无 owner」不得
        // 直接当成 B 线程的结论（账本键仍不含线程——那才是跨线程复用的粒度）。
        let flight_key = format!("{probe_key}|{}|{}", target.epoch, key.thread_id);
        let outcome = self
            .inner
            .probe
            .run(
                &flight_key,
                super::probe::runner::probe_read_with_budget(&conn, key, self.probe_budget()),
            )
            .await;
        // §4.11 观测：结构化日志（不记正文；供排障与人工提升 shipped 表时检索）
        log::info!(
            "codex-ipc probe: key={probe_key} stage={} ok={} error={:?} durationMs={}",
            outcome.stage().as_str(),
            matches!(outcome, ProbeOutcome::Probed { .. }),
            outcome.error_code(),
            outcome.duration_ms()
        );
        if !self.apply_read_probe_result(&target, &probe_key, &outcome) {
            return;
        }
        if matches!(outcome, ProbeOutcome::Probed { .. }) {
            // S1：探测通过 = 成功证据确立（账本命中同一把钥匙）＋ 已跟随线程原地
            // 重发布（探测只读事实「已适配」不靠下一次状态变化才生效）。
            self.mark_state_evidenced(&target);
            self.republish_all_projections().await;
        }
        // #172/T9a：把「用户看到什么」也记进日志（只读事实的中文原文；供排障）
        let status = super::reason_code::probe_status_from(
            outcome.as_state(),
            Some(outcome.stage().as_str()),
            outcome.error_code(),
        );
        let reason = status.reason_code.as_deref().unwrap_or("-");
        log::info!(
            "codex-ipc probe status: state={} reason={reason} userMessage={}",
            status.state.as_str(),
            status
                .reason_code
                .as_deref()
                .and_then(super::reason_code::message_of)
                .unwrap_or("-")
        );
    }

    /// 账本复用（**账本命中必须零帧**）：命中 `probed`/`verified` → 提升 `state` 并
    /// 返回 `true`；`failed` → 返回 `true`（本 build 已判死，本轮不探）；
    /// `inconclusive` 未到重试点 → 返回 `true`（本轮不探，但能力仍关）。
    fn reuse_ledger_evidence(&self, target: &ProbeTarget, probe_key: &str) -> bool {
        if self.with_current_probe_target(target, || ()).is_none() {
            return true;
        }
        let Some(ledger) = self.probe_ledger() else {
            return false;
        };
        let Some(entry) = ledger.get(probe_key, CAP_STATE) else {
            return false;
        };
        // 账本读取期间也可能重连；效果必须在身份守卫内提交。
        self.with_current_probe_target_ref(target, |current| {
            // A2.3：完整身份含解析键——解析键已被更新解析换走时，旧键的证据
            // 不得授权当前目标（也不得写入 state_evidence）。
            if current.key.as_deref().is_some_and(|k| k != probe_key) {
                return false;
            }
            // S1：命中判据 = **有成功证据**（`evidenced`：证据列或旧数据兼容的
            // state∈probed|verified）——「成功后失败」的行照样复用，不再重探
            //（设计 §3.2：成功证据不因后续超时/断链失效）。
            if entry.evidenced {
                log::info!("codex-ipc probe: 账本命中，零帧复用（key={probe_key}）");
                self.set_state_capability(true);
                // 身份守卫内写旗标：用无复核版（probe_target 锁已由外层持有，
                // mark_state_evidenced 在这里再取同一把锁会自锁死）。
                self.store_state_evidence(target);
                return true;
            }
            match entry.state {
                crate::database::dao::codex_ipc_probe::ProbeState::Probed
                | crate::database::dao::codex_ipc_probe::ProbeState::Verified => {
                    log::info!("codex-ipc probe: 账本命中，零帧复用（key={probe_key}）");
                    self.set_state_capability(true);
                    self.store_state_evidence(target);
                    true
                }
                // 明确失败 = 这个 build 已经判死：本轮不探（换 build / epoch 变更 /
                // 用户显式重探才会再来）——否则每次详情页访问都会白跑一遍 15s 探测。
                crate::database::dao::codex_ipc_probe::ProbeState::Failed => true,
                // 不确定：到退避点才重试；窗口内本轮不探
                crate::database::dao::codex_ipc_probe::ProbeState::Inconclusive => {
                    let now = chrono::Utc::now().timestamp_millis();
                    entry.next_retry_at.is_some_and(|at| at > now)
                }
                _ => false,
            }
        })
        .unwrap_or(true)
    }

    /// 与重连身份更新共用 target 锁；同步效果全部完成后才允许切换目标。
    fn with_current_probe_target<T>(
        &self,
        target: &ProbeTarget,
        action: impl FnOnce() -> T,
    ) -> Option<T> {
        let slot = self
            .inner
            .probe_target
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let current = slot.as_ref()?;
        if current.epoch != target.epoch
            || self.inner.epoch.load(Ordering::SeqCst) != target.epoch
            || current.platform != target.platform
            || current.build != target.build
        {
            return None;
        }
        Some(action())
    }

    /// A2.3：同 [`Self::with_current_probe_target`]，闭包接收当前目标引用——
    /// 回填效果需要核对解析键时使用（同一锁内读键，不得重入取锁）。
    fn with_current_probe_target_ref<T>(
        &self,
        target: &ProbeTarget,
        action: impl FnOnce(&ProbeTarget) -> T,
    ) -> Option<T> {
        let slot = self
            .inner
            .probe_target
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let current = slot.as_ref()?;
        if current.epoch != target.epoch
            || self.inner.epoch.load(Ordering::SeqCst) != target.epoch
            || current.platform != target.platform
            || current.build != target.build
        {
            return None;
        }
        Some(action(current))
    }

    /// probe 展示缓存额外绑定当前完整键；只用于短内存操作，不在闭包里读 DB。
    fn with_current_probe_identity<T>(
        &self,
        target: &ProbeTarget,
        expected_key: Option<&str>,
        action: impl FnOnce() -> T,
    ) -> Option<T> {
        // 与 observed_probe_key 保持 override → target 顺序，再由调用方取 cache。
        let override_key = self
            .inner
            .probe_key_override
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let slot = self
            .inner
            .probe_target
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let current = slot.as_ref()?;
        if current.epoch != target.epoch
            || self.inner.epoch.load(Ordering::SeqCst) != target.epoch
            || current.platform != target.platform
            || current.build != target.build
            || override_key.as_deref().or(current.key.as_deref()) != expected_key
        {
            return None;
        }
        Some(action())
    }

    fn apply_read_probe_result(
        &self,
        target: &ProbeTarget,
        key: &str,
        outcome: &ProbeOutcome,
    ) -> bool {
        // A2.3：账本记录在目标**短锁外**执行——Store 等待不得拖住投影要用的
        // probe_target 锁；落账前与效果回填前各核一次完整身份（记录期间可能
        // 重连/换代），旧代结果不得落账本也不得解锁新连接。
        if self.with_current_probe_target(target, || ()).is_none() {
            return false;
        }
        if let Some(ledger) = self.probe_ledger() {
            ledger.record(key, CAP_STATE, outcome, None);
            self.invalidate_probe_status_cache();
        }
        self.with_current_probe_target(target, || {
            if matches!(outcome, ProbeOutcome::Probed { .. }) {
                self.set_state_capability(true);
            }
        })
        .is_some()
    }

    fn probe_ledger(&self) -> Option<Arc<dyn ProbeLedger>> {
        self.inner
            .probe_ledger
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn probe_target_snapshot(&self) -> Option<ProbeTarget> {
        self.inner
            .probe_target
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// #172/T8：**当前 build 的账本键**（探测/兼容发送的归因用）。
    ///
    /// 拿不到 build 目标（还没 resolve 到 build）→ `None` = **不记账**（宁可缺行，
    /// 不可错记——错记会把别的 build 的证据算到本 build 头上）。
    pub async fn current_probe_key(&self) -> Option<String> {
        let target = self.probe_target_snapshot()?;
        let key = self.resolve_probe_key(&target).await;
        self.with_current_probe_target(&target, || key)
    }

    /// #172/T8 测试缝：固定账本键（生产恒 `None`）。
    ///
    /// 为什么需要：真实键含 `cli_id` 段——它要跑本机 `codex.exe --version`（spawn）。
    /// 测试里绝不 spawn 本机 CLI，故用固定键把归因钉死（断言也据此写死）。
    #[doc(hidden)]
    pub fn set_probe_key_override(&self, key: Option<String>) {
        let mut current = self
            .inner
            .probe_key_override
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if *current != key {
            *current = key;
            self.invalidate_probe_status_cache();
        }
    }

    /// 取（并缓存）该 build 的账本键：`cli_id` 可能要跑一次 `codex.exe --version`
    /// （2s 上限），放阻塞线程池，避免卡住 async worker；同 build 只算一次。
    async fn resolve_probe_key(&self, target: &ProbeTarget) -> String {
        // 测试缝优先：固定键（避免测试里跑本机 CLI 指纹探测——它会 spawn
        // `codex.exe --version`；生产恒 None → 走真实计算）。
        if let Some(fixed) = self
            .inner
            .probe_key_override
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            return fixed;
        }
        if let Some(key) = &target.key {
            return key.clone();
        }
        self.resolve_probe_key_with(target, async {
            let platform = target.platform.clone();
            let build = target.build.clone();
            tokio::task::spawn_blocking(move || {
                super::probe::fingerprint::probe_key(&platform, Some(build.as_str())).to_key()
            })
            .await
            .unwrap_or_else(|_| {
                super::probe::fingerprint::ProbeKey::new(
                    &target.platform,
                    Some(target.build.as_str()),
                    None,
                )
                .to_key()
            })
        })
        .await
    }

    async fn resolve_probe_key_with<F>(&self, target: &ProbeTarget, compute: F) -> String
    where
        F: std::future::Future<Output = String>,
    {
        // A2.3：先取换代号再计算——完成时仍「最新发出」才允许回填；同代挂起的
        // 旧解析晚到不得替换已完成的更新解析（cli-b 已装后 cli-a 不得覆盖）。
        let ticket = self
            .inner
            .probe_key_generation
            .fetch_add(1, Ordering::SeqCst);
        let computed = compute.await;
        // 在 target 锁内核对连接代际与目标身份，拒绝同 build 重连的旧计算。
        let mut slot = self
            .inner
            .probe_target
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(cur) = slot.as_mut() {
            if cur.epoch == target.epoch
                && self.inner.epoch.load(Ordering::SeqCst) == target.epoch
                && cur.platform == target.platform
                && cur.build == target.build
                && self.inner.probe_key_generation.load(Ordering::SeqCst) == ticket + 1
            {
                if cur.key.as_ref().is_some_and(|old| old != &computed) {
                    self.invalidate_probe_status_cache();
                }
                cur.key = Some(computed.clone());
            }
        }
        computed
    }

    /// 提升本进程 profile 的 `state` 能力（探测通过 / 账本命中）。**只动 state**：
    /// 写能力仍由 shipped 证据或后续 L2 开关决定。
    fn set_state_capability(&self, on: bool) {
        let mut profile = self.inner.profile.lock().expect("profile lock");
        if profile.is_probe_eligible() && profile.capabilities.state != on {
            profile.capabilities.state = on;
        }
    }

    /// 订阅投影事件（REST/SSE/队列调度共用）。
    /// 广播一份投影：代际已由 `ThreadMirror::project` 从**绑定的 lease** 填好
    ///（广播事件与 GET/SSE 首快照同源），此处不再二次盖章——否则会把「新 owner 的
    /// 代际」盖到旧 owner 尚未清理的镜像上，制造虚假的新状态。
    ///
    /// 复审 round 5（W1/V3 收口）：本方法退位为「按已预留序号广播」的底层——
    /// 序号只能来自 [`Self::reserve_publish_seq`] 的成功预留；全部发布入口经
    /// [`Self::publish_fresh_projection`]（内容版本协议），不再有无条件
    /// fetch_add 的发布点（旧 `publish_event` 已删除）。
    async fn publish_at_seq(&self, mut p: ThreadProjection, seq: u64) {
        // T02：`effectiveOperations` 由镜像临界区内的 `project_mirror` 求值并写入
        // 投影本体（与 `asyncQuestions` 同一份事实），发布点不再二次覆盖。
        p.local_seq = seq;
        let _ = self.inner.events.send(p);
    }

    /// 复审 round 5（W1/V3 收口）：**发布资格预留（CAS）**——内容版本协议的核心。
    ///
    /// 以 `observed`（投影内容生成时镜像临界区内的盖章 = `seal_snapshot_seq()`）
    /// 为比较值对发布头做 compare_exchange：成功 = 自观察以来无任何发布越过本
    /// 观察 → 原子取得该内容的发布资格并**预留下一版**（返回 `Some(observed+1)`，
    /// 即发布序号）；失败 = 观察已被后续发布越过 → 返回 `None`，调用方**重观察
    /// 或放弃**。「检查通过」与「取得发布资格」由此成为同一个原子步骤——复审
    /// W1 指认的「refresh 通过后仍无条件 fetch_add」两步窗（republish 检查后 /
    /// state-changed 等待窗后）不再能把旧观察发布成更大序号；传输到达顺序不给
    /// 旧内容升级资格，内容版本轴与传输顺序分离的原则保持（序号表示重观察
    /// 所见而非发送时刻）。无新增锁（单条 CAS）。
    fn reserve_publish_seq(&self, observed: u64) -> Option<u64> {
        self.inner
            .projection_seq
            .compare_exchange(observed, observed + 1, Ordering::SeqCst, Ordering::SeqCst)
            .ok()
            .map(|_| observed + 1)
    }

    /// 重观察重试上限。每次重试都对应「别的发布者真实推进了发布头」（CAS 失败
    /// 的唯一原因），不由自身发布驱动、无反馈回路——有界即不构成自激环；耗尽
    /// 放弃是保守出口（绝不以更晚序号发布更旧内容）。8 连续并发发布越过重观察
    /// 窗在单机桌面量级不可达。
    const PUBLISH_REOBSERVE_MAX: u32 = 8;

    /// 复审 round 5（W1/V3 收口）：**全发布入口统一的内容版本协议**——CAS 预留
    /// 加有界重观察。观察被越过 → `projection()` 重观察（新内容的盖章即当前头，
    /// 内容/序号/账本事实同源）后再预留；重试只在别的发布者真实推进了发布头时
    /// 发生，耗尽即放弃。适用于无内容级去重门的入口（去重门在
    /// `republish_thread_projection` 内联循环处理）。
    async fn publish_fresh_projection(&self, key: &ThreadKey, p: ThreadProjection) -> bool {
        let mut p = p;
        if self.inner.question_display.get().is_some() && p.display_stamp.is_none() {
            p = self.projection(key).await;
        }
        let mut retries = 0u32;
        loop {
            let reserved = match (self.inner.question_display.get(), p.display_stamp.as_ref()) {
                (Some(display), Some(stamp)) => display
                    .with_publish_eligibility(stamp, || self.reserve_publish_seq(p.local_seq))
                    .ok()
                    .flatten(),
                _ => self.reserve_publish_seq(p.local_seq),
            };
            if let Some(seq) = reserved {
                self.publish_at_seq(p, seq).await;
                return true;
            }
            if retries >= Self::PUBLISH_REOBSERVE_MAX {
                return false;
            }
            retries += 1;
            p = self.projection(key).await;
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<ThreadProjection> {
        self.inner.events.subscribe()
    }

    /// 终审 R5/Gate F：快照盖章单点——返回当前投影序号基线（**load，不递增**）。
    ///
    /// 必须在**镜像锁临界区内**调用：本 load 之后完成的镜像 mutation + 发布，其
    /// fetch_add 必然晚于本 load（mutation 需要同一把锁）→ 其 seq 严格大于盖章值，
    /// 不会被合并门/supersedes 误丢；反之任何 seq ≤ 盖章值的帧，其 mutation 可证
    /// 先于快照读取（内容已包含或已被更晚策略覆盖）——TOCTOU 小窗由此闭合。
    /// `projection()` 与 `fresh_projection` 两条快路径共用本 helper，不再分叉。
    fn seal_snapshot_seq(&self) -> u64 {
        self.inner.projection_seq.load(Ordering::SeqCst)
    }

    /// 确保连接存活（每次重连 epoch 递增，不重置为 0）。
    /// R3：每次连接按 endpoint 重算 profile（未知 build/无 endpoint → closed）；
    /// 连接失败同样落到 closed——Desktop 晚启动不需要重启 Tuvis，投影照常给出
    /// stale/CompatOnly。身份安装锁序 conn → target → profile，同步段不跨 await。
    async fn ensure_connection(&self) -> Result<ConnectionHandle, ProtocolError> {
        if self.is_stopping() {
            // C4：shutdown / stopping 后不再新建连接（有测速租约时 is_stopping() 为 false）
            return Err(ProtocolError::Disconnected("adapter shutting down".into()));
        }
        {
            let conn = self.inner.conn.lock().await;
            if let Some(c) = conn.as_ref() {
                if !c.is_closed() {
                    return Ok(c.clone());
                }
            }
        }
        // 连接 + endpoint 身份（R3：resolver 产 endpoint，build 不丢弃）
        let (io, endpoint) = match self.inner.connector.connect_endpoint().await {
            Ok(v) => v,
            Err(e) => {
                // 无 endpoint（Desktop 缺席等）：与 final_gate_sync 串行后再落 closed 档
                let _sync = self.inner.final_gate_sync.lock().await;
                self.set_profile(ProtocolProfile::closed());
                return Err(e);
            }
        };
        // endpoint → profile（R3：登记 build → 证据档；未知 build → 兼容发送档
        // （send/state 开，2026-10-22 用户裁决）；空 build/无 endpoint → closed）。
        // S1（设计 §3.3）：自动适配**关闭**时未知 build 装「只读可尝试」档
        // （发送关；已验证 build 不受影响，按已验证能力运行）。
        let profile = match super::profile::profile_for(
            &endpoint.platform,
            endpoint.build.as_deref().unwrap_or(""),
        ) {
            Some(p) => p,
            None if !endpoint.build.as_deref().unwrap_or("").is_empty()
                && !self.auto_adapt_enabled() =>
            {
                super::profile::compat_readonly_profile(
                    &endpoint.platform,
                    endpoint.build.as_deref().unwrap_or(""),
                )
            }
            None => super::profile::profile_for_or_compat(
                &endpoint.platform,
                endpoint.build.as_deref().unwrap_or(""),
            ),
        };
        // S2 复核（原「按已验证记 true」语义随兜底臂废除）：留存的是**当前档位的
        // send 能力位快照**（不看连接存活；连接失败路径不覆盖）。它不再声称「已
        // 验证」——未知 build 的兼容档 send 开只表达「可尝试」；消费者见字段注释。
        *self
            .inner
            .profile_send_capable
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(profile.capabilities.send);
        // Gate A #2：同点留存证据档（已取证不随断链失忆，见字段注释）。
        *self
            .inner
            .last_resolved_evidence
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(profile.evidence);
        // #172 debug 专用强制开关：把任何档压回「尚无证据」档（能力位全关，可
        // 探测），真机才能跑到未知 build 的探测分支；release 构建恒不触发。
        let forced_unverified = force_unverified();
        let build = endpoint.build.clone().unwrap_or_default();
        let profile = if forced_unverified {
            ProtocolProfile::unverified(&endpoint.platform, &build)
        } else {
            profile
        };
        // 双检：另一任务可能已重连（固定锁序 final_gate_sync → conn → target → profile）。
        let (conn, epoch) = {
            let _sync = self.inner.final_gate_sync.lock().await;
            let mut guard = self.inner.conn.lock().await;
            if let Some(c) = guard.as_ref() {
                if !c.is_closed() {
                    return Ok(c.clone());
                }
            }
            // 固定锁序 conn → target → profile；同步段内安装整组身份。
            let mut target = self
                .inner
                .probe_target
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let epoch = self.inner.epoch.fetch_add(1, Ordering::SeqCst) + 1;
            *target = profile.is_probe_eligible().then(|| ProbeTarget {
                epoch,
                platform: endpoint.platform.clone(),
                build,
                key: None,
            });
            self.set_profile(profile.clone());
            let conn = super::connection::spawn_with_tuning_and_close_sync(
                io,
                profile.clone(),
                epoch,
                self.conn_tuning(),
                self.inner.late.clone(),
                Some(self.inner.final_gate_sync.clone()),
            );
            // 终审 R2：写右判定随连接注入（每次新连接重新转发——连接级缝逐连接）
            {
                let checker = self
                    .inner
                    .write_right_check
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                conn.set_write_right_check(checker);
                // 复审 R-T1：claim（取得首次写出权）随连接注入——同一装配纪律
                let claim = self
                    .inner
                    .write_right_claim
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                conn.set_write_right_claim(claim);
            }
            *guard = Some(conn.clone());
            (conn, epoch)
        };
        #[cfg(test)]
        {
            let gate = self.inner.cleanup_gate.lock().unwrap().take();
            if let Some((reached, release)) = gate {
                let _ = reached.send(());
                let _ = release.await;
            }
        }
        // #172/T9a：build 目标变了 → 探测只读事实的缓存作废（账本键换了）
        self.invalidate_probe_status_cache();
        // 已释放 conn 锁：换代清理（短锁逐个）。A4/T10：撤销后台化。
        let pending_revocations = {
            let mut owners = self.inner.owners.lock().await;
            owners.reset(epoch);
            owners.take_pending_revocations()
        };
        self.spawn_authority_revocations(pending_revocations);
        // 每次连接均检查当前完整指纹；覆盖已知版本升级到未知版本。
        let adapter_for_schema = self.clone();
        tokio::spawn(async move {
            adapter_for_schema.ensure_schema_evidence().await;
            // T02：进入会话后按需识别当前包契约（只读、单飞、失败不判死）；
            // 旧代际迟到结果由安装守卫拒绝。
            adapter_for_schema.ensure_contract_evidence().await;
        });
        // 旧镜像全部标 stale（重新 following 的 snapshot 复活）。
        // A4/T10：迟到清理按**世系限定**——只 stale 不再属于当前注册表绑定的
        // lease 的镜像；fresh current lease 的镜像（新 lease 先取 fresh revision
        // 的场景）不得被迟到清理踩掉。
        let mut stale_any = false;
        {
            let mut mirrors = self.inner.mirrors.lock().await;
            let owners = self.inner.owners.lock().await;
            for mirror in mirrors.values_mut() {
                let still_current = mirror.lease().is_some_and(|lease| owners.is_current(lease));
                if !still_current {
                    mirror.mark_stale();
                    stale_any = true;
                }
            }
        }
        if stale_any {
            self.notify_auto_relay_mirror_change();
        }
        // Source/live（合同 §6 行 2）：连接世系变化（owners.reset 已原子撤销全部
        // proof）——换代后不保留可用 source，槽位同步打回 Unknown。
        // A4/T10：同样按世系限定——当前 lease 仍在册的线程不踩 source。
        if let Some(live) = self.question_skip_live() {
            let retired_keys: Vec<ThreadKey> = {
                let mirrors = self.inner.mirrors.lock().await;
                let owners = self.inner.owners.lock().await;
                mirrors
                    .keys()
                    .filter(|key| owners.current(key).is_none())
                    .cloned()
                    .collect()
            };
            for key in retired_keys {
                if let Ok(update) = live.begin_source_change(&key) {
                    let _ = live.finish_source_change(update, Err(LiveRefusal::OwnerLost));
                }
            }
        }
        // 事件转发任务单飞（恢复期间由恢复任务在 follow 前自行就位，不在此 spawn）
        if !self.inner.recovering.load(Ordering::SeqCst)
            && !self.inner.forward_alive.swap(true, Ordering::SeqCst)
        {
            spawn_forward_task(self.clone(), conn.clone());
        }
        Ok(conn)
    }

    /// 确保线程已发现 owner、声明 following 并收到 snapshot；返回投影。
    /// C2：follow 段经 ensure_lock 串行化——settle 对账与派发路径并发 ensure 时，
    /// 后到者持锁后重查新鲜镜像即短路（不产生第二次 discovery/绑定）。
    pub async fn ensure_thread(&self, key: &ThreadKey) -> Result<ThreadProjection, ProtocolError> {
        let Some(generation) = self.inner.remote_write_generation.running_capture_token() else {
            return Err(ProtocolError::Disconnected("remote stopped".into()));
        };
        let _lifecycle = self.inner.connection_lifecycle.lock().await;
        if !self.inner.remote_write_generation.valid(generation) {
            return Err(ProtocolError::Disconnected("remote stopped".into()));
        }
        let result = self
            .ensure_for_purpose(key, super::owners::FollowPurpose::Remote, None)
            .await;
        if !self.inner.remote_write_generation.valid(generation) {
            self.release_following_locked(key, super::owners::FollowPurpose::Remote, None)
                .await;
            return Err(ProtocolError::Disconnected("remote stopped".into()));
        }
        result
    }

    async fn ensure_for_purpose(
        &self,
        key: &ThreadKey,
        purpose: super::owners::FollowPurpose,
        mut registered: Option<&mut Option<u64>>,
    ) -> Result<ThreadProjection, ProtocolError> {
        let conn = self.ensure_connection().await?;
        self.ensure_read_evidence(key).await;
        let evicted = {
            let mut f = self.inner.followings.lock().await;
            match purpose {
                super::owners::FollowPurpose::Remote => f
                    .reserve_remote(key.clone())
                    .ok_or_else(|| ProtocolError::Capacity("following set full (64)".into()))?,
                super::owners::FollowPurpose::TokenizerEstimate => {
                    let ticket = f
                        .acquire_estimate(key.clone())
                        .ok_or_else(|| ProtocolError::Capacity("following set full (64)".into()))?;
                    if let Some(flag) = registered.as_mut() {
                        **flag = Some(ticket);
                    }
                    None
                }
            }
        };
        if let Some(victim) = evicted {
            self.invalidate_body_observation();
            self.release_following_locked(&victim, super::owners::FollowPurpose::Remote, None)
                .await;
        }
        if let Some(p) = self.fresh_projection(key).await {
            return Ok(p);
        }
        let _ensure = self.inner.ensure_lock.lock().await;
        if let Some(p) = self.fresh_projection(key).await {
            return Ok(p);
        }
        if let Err(error) = self.follow_thread(&conn, key).await {
            if registered.is_none() {
                self.release_following_locked(key, purpose, None).await;
            }
            return Err(error);
        }
        Ok(self.projection(key).await)
    }

    /// 已跟随且新鲜的投影（短锁；None = 需要 follow）。
    ///
    /// #172/T9a：探测只读事实在镜像锁**之外**再盖（读账本/单飞器，不得持镜像锁）。
    async fn fresh_projection(&self, key: &ThreadKey) -> Option<ThreadProjection> {
        self.ensure_question_display(key).await;
        // A2.2/T8：冷载后台触发——首快照不再等 hints 装载（未装载如实呈现，
        // 装载完成后重观察重发布）。首帧帧路径（handle_state_changed）保留
        // 同步 ensure 的 F1.06 合同。
        self.kick_interaction_hints_background(key);
        // 终审 Blocker 1：后台刷新（同上）。
        self.kick_pause_fact(key);
        self.kick_adapt_fact();
        // T3 红测缝：旧代码 caps 锁外先读后、镜像锁前的窗口（生产恒 None 直通）。
        // 修复后 caps 在临界区内读取，本缝退化为「先跑窗口动作再取快照」的无害定序。
        self.run_fresh_snapshot_gate();
        let mut p = {
            let mut mirrors = self.inner.mirrors.lock().await;
            // T3（复审 round 3）：caps 与盖章**同一临界区**——快路径首快照的内容
            // 同样必须是序号实际观察到的版本。Gate F Nit ②「设置 DB 读留在锁外」
            // 在快照路径上作废（内容与序号一致优先，见 [`Self::projection`] 同款
            // 论证；发布路径不受影响）。
            let caps = self.effective_projection_caps();
            let p = mirrors
                .get_mut(key)
                .filter(|m| !m.is_stale() && m.revision().is_some())
                .map(|m| {
                    let (projection, witnesses) = self.project_mirror(key, m, caps);
                    let hint = self.capture_hint_observation_with_witnesses(
                        key,
                        m,
                        &projection.async_questions,
                        &witnesses,
                    );
                    (projection, hint)
                });
            // Gate F Major 1：快路径首快照同样盖章（临界区内，见 seal_snapshot_seq）
            //——第二订阅者/重连与事件共享同一条本地排序轴。
            p.map(|(mut p, hint)| {
                p.local_seq = self.seal_snapshot_seq();
                (p, hint)
            })
        };
        match p.as_mut() {
            Some(_) => {
                let (p, hint) = p.take().expect("just checked");
                if let Some(hint) = hint {
                    // A3.1/T9：授权侧载写穿入队单 worker（A2.2/T8 起即离开发布
                    // 线程；durable 在 worker 内有界批次/退避收敛）。
                    self.enqueue_persist_authorized_hints(hint);
                }
                // 复审 R-T4：快路径同样盖队列暂停事实（与 projection() 同源）
                let p = self.stamp_queue_pause(key, p);
                Some(self.stamp_probe_status(p))
            }
            None => None,
        }
    }

    /// 当前镜像里处于 `inProgress` 的活动回合 id（2026-10-22 原生回合打断扩展）：
    /// 端点打断阀值的回退来源——在册屏障不存在（回合由桌面手打产生）时，用它
    /// 定位目标。无镜像 / stale / 无活动回合 → None——端点据此如实拒绝，不盲发
    /// （P1-1 纪律不变：有阀值才发，只是阀值来源多一级）。
    pub async fn mirror_active_turn_id(&self, key: &ThreadKey) -> Option<String> {
        let mirrors = self.inner.mirrors.lock().await;
        mirrors.get(key).and_then(|m| m.active_turn_id())
    }

    /// 恢复任务的 follow 统一入口（第三轮复审 B3）：**前置核验**仍有关注（已卸载
    /// 的 key——含 B2 待办合并进来的——直接跳过，不 discovery、不重建镜像）；
    /// follow 完成后**事后复查**，途中被退出关注的（discovery/following 已在途）
    /// 立即回收复活物（following:false + lease + 镜像）——撤销使旧恢复工作失效，
    /// 不只在任务开始时查一次。
    async fn follow_if_following(
        &self,
        conn: &ConnectionHandle,
        key: &ThreadKey,
    ) -> Result<(), ProtocolError> {
        {
            let f = self.inner.followings.lock().await;
            if !f.is_following(key) {
                return Ok(()); // 已卸载：跳过（不重新订阅、不复活镜像）
            }
        }
        // 第四轮复审 B3：成功/错误/取消**所有出口都过统一收尾**——本任务可能已
        // declare(true) 而本地关注已被撤销；错误出口不得 `?` 早退跳过撤销核验
        let result = self.follow_thread(conn, key).await;
        if !self.inner.followings.lock().await.is_following(key) {
            // unfollow 幂等重定义版：有复活 lease/mirror 即回收（含补偿 false）
            self.unfollow(key).await;
        }
        result
    }

    /// 可复用的 follow 流程（R2.5：ensure_thread 与重连恢复共用）：
    /// 建镜像（接 snapshot）→ discovery → 绑定 → following → 等 snapshot。
    /// 锁序纪律（R5）：mirrors → owners，各自短临界区，绝不嵌套、不跨 await 持锁。
    async fn follow_thread(
        &self,
        conn: &ConnectionHandle,
        key: &ThreadKey,
    ) -> Result<(), ProtocolError> {
        // mirror 必须在 following 声明前就位（snapshot 由事件转发落进来；
        // C4：镜像挂全体字节账本）
        {
            let mut mirrors = self.inner.mirrors.lock().await;
            mirrors.entry(key.clone()).or_insert_with(|| {
                let mut mirror =
                    ThreadMirror::with_ledger(key.clone(), self.inner.mirror_ledger.clone());
                mirror.set_answer_validity_ledger(self.inner.answer_validity.clone());
                mirror
            });
        }
        // discovery（await 不持锁）→ 绑定（短锁）。
        // 第三轮复审 B3：discovery 在途期间关注可能已被撤销——回包后**bind/declare
        // 之前**核验，已卸载则清除为接 snapshot 而建的空镜像并 bail（不绑定 lease、
        // 不声明 following:true）。调用方按失败退避，下一轮前置核验跳过。
        let owner_id = discover_owner(conn, key).await?;
        {
            let f = self.inner.followings.lock().await;
            if !f.is_following(key) {
                let removed = self.inner.mirrors.lock().await.remove(key);
                self.notify_auto_relay_mirror_change();
                drop(removed);
                return Err(ProtocolError::StaleContext(
                    "unfollowed during discovery".into(),
                ));
            }
        }
        let lease = {
            let _final_gate_guard = self.inner.final_gate_sync.lock().await;
            let mut owners = self.inner.owners.lock().await;
            let lease = bind_lease(&mut owners, key, owner_id, conn.epoch());
            // A4/T10：bind 的换代撤销在临界区外后台执行。
            let pending = owners.take_pending_revocations();
            drop(owners);
            drop(_final_gate_guard);
            self.spawn_authority_revocations(pending);
            lease
        };
        // 新 follow（owner 换代）：load-complete-history 每 follow 至多一次（R1）
        self.inner.history_hydrations.lock().await.remove(key);
        // B3 测试缝：bind 与 declare 之间的可注入等待（生产恒 None 直通）
        let gate = self.inner.follow_gate.lock().expect("gate lock").clone();
        if let Some(gate) = gate {
            self.inner.follow_gate_reached.store(true, Ordering::SeqCst);
            gate.notified().await;
            self.inner
                .follow_gate_reached
                .store(false, Ordering::SeqCst);
        }
        // 第四轮复审 B3：declare **之前**最后核验——bind/declare 窗口内已卸载则
        // 不声明（清刚 bind 的复活 lease 与镜像，bail 交调用方退避/跳过）
        if !self.inner.followings.lock().await.is_following(key) {
            let (pending, removed) = {
                let _final_gate_guard = self.inner.final_gate_sync.lock().await;
                let mut mirrors = self.inner.mirrors.lock().await;
                let mut owners = self.inner.owners.lock().await;
                owners.release(key);
                let pending = owners.take_pending_revocations();
                let removed = mirrors.remove(key);
                (pending, removed)
            };
            self.spawn_authority_revocations(pending);
            self.notify_auto_relay_mirror_change();
            drop(removed);
            return Err(ProtocolError::StaleContext(
                "unfollowed before declare".into(),
            ));
        }
        let mut validity = {
            let owners = self.inner.owners.lock().await;
            owners.validity(&lease)
        };
        // 早快照契约（owners::wait_first_snapshot 文档）：先订阅再 declare——
        // 唯一 snapshot 可能在 declare 回执后、本任务恢复前就被 reader 发布，
        // 迟到订阅会永久丢失它（tokio broadcast 无回放）。
        let mut snapshot_rx = conn.subscribe();
        declare_following(conn, key).await?;
        // 第四轮复审 B3：declare **之后**复查——declare 前已发生的 unfollow 把
        // following:false 发上了 wire，本任务刚发出的 true 就是「false 之后的
        // 迟到 true」，必须由本任务**直接向 wire** 补偿撤销（不依赖本地 lease/
        // mirror 是否还在——它们可能已被 unfollow 清空），随后清本地并按失败退出
        if !self.inner.followings.lock().await.is_following(key) {
            if let Ok(version) = conn.version_of("thread-stream-following-changed") {
                let _ = conn
                    .broadcast(
                        "thread-stream-following-changed",
                        version,
                        serde_json::json!({
                            "conversationId": key.thread_id,
                            "hostId": key.host_id,
                            "following": false,
                        }),
                    )
                    .await;
            }
            let (pending, removed) = {
                let _final_gate_guard = self.inner.final_gate_sync.lock().await;
                let mut mirrors = self.inner.mirrors.lock().await;
                let mut owners = self.inner.owners.lock().await;
                owners.release(key);
                let pending = owners.take_pending_revocations();
                let removed = mirrors.remove(key);
                (pending, removed)
            };
            self.spawn_authority_revocations(pending);
            self.notify_auto_relay_mirror_change();
            drop(removed);
            return Err(ProtocolError::StaleContext(
                "unfollowed around declare".into(),
            ));
        }
        // 换代兜底：following 声明后 lease 失效（如 Desktop 断开）则失败重试
        if !*validity.borrow_and_update() {
            return Err(ProtocolError::StaleContext(
                "lease lost during follow".into(),
            ));
        }
        wait_first_snapshot_rx(&mut snapshot_rx, key).await?;
        let _ = &mut validity;
        self.wait_fresh_projection(key).await?;
        Ok(())
    }

    async fn wait_fresh_projection(&self, key: &ThreadKey) -> Result<(), ProtocolError> {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            {
                let mirrors = self.inner.mirrors.lock().await;
                if let Some(m) = mirrors.get(key) {
                    if !m.is_stale() && m.revision().is_some() {
                        return Ok(());
                    }
                }
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(ProtocolError::Timeout(
                    "snapshot not applied in time".into(),
                ));
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    /// 当前投影（不触发连接；未跟随/无状态 → stale 空投影）。
    ///
    /// #172/T7：投影前把当前**审批策略**下发给镜像——`allowedDecisions` 只在这里算，
    /// 前端不重复策略。
    ///
    /// #172/T9a：镜像锁**之外**再盖探测只读事实（盖章要读账本/单飞器，不得持镜像锁）。
    pub async fn projection(&self, key: &ThreadKey) -> ThreadProjection {
        self.projection_with_persist(key, true).await
    }

    /// 纯读投影（准入读专用）：与 [`projection`] 同一内容，但**不**写穿任何
    /// 持久提示（复审 P1-3：NQ 候选的 IPC 准入读不得产生持久写入）。
    ///
    /// 先同步装载 pause/adapt 各一次（与 `projection_for_admission` 同纪律），
    /// 再走只读投影；题目显示缓存只读、不落库。
    #[allow(dead_code)]
    pub(crate) async fn projection_read_only_for_admission(
        &self,
        key: &ThreadKey,
    ) -> ThreadProjection {
        self.refresh_pause_fact(key);
        self.refresh_adapt_fact();
        self.projection_with_persist(key, false).await
    }

    async fn projection_with_persist(
        &self,
        key: &ThreadKey,
        persist_hints: bool,
    ) -> ThreadProjection {
        self.ensure_question_display(key).await;
        // T3 红测缝：进入临界区前插窗（生产恒 None 直通）。修复后内容读取在临界
        // 区内，本缝只验证「窗口内完成翻转+重发布」的定序不再产生旧内容新序号。
        self.run_projection_presnapshot_gate();
        // T02：暂停事实在**镜像锁外**读取（锁内不读 DB）；策略求值仍与投影同一临界区。
        // 无镜像回退分支的策略求值需要暂停事实（有镜像时由 project_mirror 在临界区
        // 内自读，保证与资格事实同一观察点）。
        // 终审 Blocker 1：读内存事实。**未装载时**在锁外装载一次（本方法是
        // HTTP/准入读路径——组提交/作答/队列视图都经它取资格事实；不装载会让
        // 保守缺省把已暂停的队列误判，或把显式授权误拒）。已装载后全部走内存，
        // 无逐帧 DB 读；广播路径（handle_state_changed）不经此入口。
        // 暂停事实：沿用既有 T02 纪律——**镜像锁外**单条 EXISTS 读（不新增等待，
        // 原实现即在锁外同步读；pause 是准入资格事实，缓存过期会误判已暂停队列）。
        // 适配事实：后台 kick（设置读不阻塞投影；写边界仍有活值门）。
        self.refresh_pause_fact(key);
        self.kick_adapt_fact();
        let queue_paused = self.queue_paused_of(key);
        // T03：持久提示每线程装载一次（A2.2/T8：冷载后台触发，锁外；读失败保持
        // Unknown 保守语义——投影不等待装载）。
        self.kick_interaction_hints_background(key);
        // T3（复审 round 3）：caps/policy 与序号基线在**同一临界区**内读取——快照
        // 携带的序号必须是内容实际观察到的版本。任何 seq ≤ 盖章值的事件：其镜像
        // 变更与 caps/policy 观测都可证先于本临界区（发布点在镜像交互与内容生成
        // 之后；重发布的内容生成走同一条临界区纪律）→ 内容已包含或已被更晚策略
        // 覆盖，丢弃不丢真。旧代码在临界区前锁外读 caps/policy（Gate F Nit ②）+
        // 临界区后锁外重盖章（R5），两个窗口都能给旧内容盖上更晚的序号、把同
        // revision 的真新策略当「已合并」去重丢弃（设置/证据变化不依赖镜像锁）。
        // 设置读取是单条索引 SQL，量级远低于正确性代价——宁可持锁多读。复审
        // round 6（Q1）：**发布路径同规**——W1 起 payload 以临界区内盖章声明观察
        // 版本、CAS 以它为比较值，「读 caps → 取得镜像锁」的锁外窗同样能把旧
        // caps 生成的 payload 发成更大序号（availability 回翻覆盖新禁用），故四条
        // 直接发布路径（handle_state_changed / publish_projection /
        // handle_client_status_changed / mark_all_mirrors_stale）的 caps 观察一并
        // 挪进临界区，与快照路径同一边界。
        let (mut p, hint_observation) = {
            let mut mirrors = self.inner.mirrors.lock().await;
            let caps = self.effective_projection_caps();
            let policy = self.approval_policy();
            let sealed = self.seal_snapshot_seq();
            match mirrors.get_mut(key) {
                Some(m) => {
                    m.set_approval_policy(Some(policy));
                    let (mut p, witnesses) = self.project_mirror(key, m, caps);
                    p.local_seq = sealed;
                    let hint = self.capture_hint_observation_with_witnesses(
                        key,
                        m,
                        &p.async_questions,
                        &witnesses,
                    );
                    (p, hint)
                }
                // 无镜像回退分支同样以临界区内的基线盖章：revision=None 的空投影
                // 仅与 revision=None 事件按 local_seq 竞争，而该类事件（本地重发
                // 布）必须镜像在场才会发布——此处无被回退风险，R5「空投影也盖章」
                // 语义保持。
                None => (
                    ThreadProjection {
                        thread_id: key.thread_id.clone(),
                        revision: None,
                        stale: true,
                        availability: ControlAvailability::CompatOnly,
                        capabilities: caps,
                        runtime_status: "unknown".into(),
                        content_state: ContentState::Loading,
                        messages: Vec::new(),
                        truncated: false,
                        history_token: String::new(),
                        pending: Vec::new(),
                        // 无镜像：无题目可投影（不是"没有未答题"的事实）。
                        async_questions: Vec::new(),
                        // 无镜像也要给出**当前证据**（断链只撤回动作，不抹掉"已识别"）；
                        // 运行态按 unknown 保守处理。
                        effective_operations: self.compute_operations(
                            "unknown".to_string(),
                            false,
                            queue_paused,
                        ),
                        probe_status: ProbeStatus::idle(),
                        queue_paused: false,
                        owner_epoch: 0,
                        owner_generation: 0,
                        local_seq: sealed,
                        // T02：版本束由远程层**发射点**盖章（adapter 不知道 hub 世系身份）。
                        projection_version: None,
                        // T03：无镜像 = 无同次观察的活动回合事实 → None（不猜）。
                        active_turn_id: None,
                        // 批次3（合同 §8）：无镜像回退分支无 DB 账事实 → 两账全省略
                        // + 无戳（不是假 []；装载走 ensure_loaded/overlay 投影点）。
                        question_display_groups: None,
                        question_skip_history: None,
                        display_stamp: None,
                    },
                    None,
                ),
            }
        };
        // 无镜像时仍可恢复已存历史；这里只消费此前装载的冻结缓存。
        if p.revision.is_none() && p.display_stamp.is_none() {
            let mirrors = self.inner.mirrors.lock().await;
            if !mirrors.contains_key(key) {
                self.overlay_question_display_locked(key, None, &mut p);
                p.local_seq = self.seal_snapshot_seq();
            }
        }
        // T3 红测缝：临界区后插窗（生产恒 None 直通）。
        self.run_projection_sealed_gate();
        // 复审 R-T4：队列暂停事实盖章（镜像层不知道账本；空投影也盖——暂停是
        // 账本事实，不随镜像在场与否漂移）。盖章（内容+序号）已定稿，此处只叠
        // 更晚读取的账本事实——内容只会比序号声称的更新，不会更旧。
        let p = self.stamp_queue_pause(key, p);
        let p = self.stamp_probe_status(p);
        // R18：题目事实写穿持久提示（仅变化时落库；重启后未加载的题有占位）。
        // 准入纯读投影（persist_hints=false）绝不入队任何持久写入（复审 P1-3）。
        if persist_hints {
            if let Some(hint) = hint_observation {
                // A2.2/T8 + A3.1/T9：写穿入队单 worker——投影/GET 路径不等待提交
                //（慢库合同），durable 在 worker 内有界批次/退避收敛。
                self.enqueue_persist_authorized_hints(hint);
            }
        }
        p
    }

    /// 终审 Blocker 1：**准入读**入口——先同步装载 pause/adapt 各一次（单行
    /// EXISTS / settings 读，锁外），再走只读投影。仅供需要「当前新鲜资格」的
    /// 调用方（组提交/作答/队列视图/DTO/优先处理决策），广播与 SSE 不用它。
    pub async fn projection_for_admission(&self, key: &ThreadKey) -> ThreadProjection {
        self.refresh_pause_fact(key);
        self.refresh_adapt_fact();
        self.projection(key).await
    }

    /// 该 Thread 是否已有镜像（分页端点前置：无镜像才走有界 ensure/hydrate）。
    pub async fn has_mirror(&self, key: &ThreadKey) -> bool {
        self.inner.mirrors.lock().await.contains_key(key)
    }

    /// 同代只读历史页：取镜像锁 → **同步**分页 → 释放；不跨 await 持锁、不重扫
    /// rollout/磁盘。无镜像 → `unavailable/mirror_unavailable`（不是 `end`）。
    pub async fn messages_page(
        &self,
        key: &ThreadKey,
        cursor: Option<&str>,
        history_token: &str,
        limit: usize,
    ) -> MessagesPage {
        let mirrors = self.inner.mirrors.lock().await;
        match mirrors.get(key) {
            Some(mirror) => mirror.messages_page(cursor, history_token, limit),
            None => MessagesPage {
                messages: Vec::new(),
                history_token: String::new(),
                revision: None,
                next_before: None,
                status: MessagesPageStatus::Unavailable,
                reason_code: Some("mirror_unavailable".into()),
            },
        }
    }

    /// 同步忙快照（Codex Desktop IPC Task 8 加性接口：`DesktopDispatch::thread_busy`
    /// 的 R2.3 忙判定消费；不跨 await）。active/unknown（含快照缺字段）按「忙」保守
    /// ——消息留队等 idle 边沿接力；idle/failed 不忙；锁被占（镜像正在写）也按忙保守。
    /// 无镜像（未跟随）= 不忙（派发路径 ensure_thread 先行，正常不可达此态）。
    pub fn busy_snapshot(&self, key: &ThreadKey) -> bool {
        let caps = self.current_caps();
        match self.inner.mirrors.try_lock() {
            Ok(mirrors) => mirrors
                .get(key)
                .map(|m| {
                    matches!(
                        m.project(caps).runtime_status.as_str(),
                        "active" | "unknown"
                    )
                })
                .unwrap_or(false),
            Err(_) => true,
        }
    }

    /// Strict in-memory per-operation policy. Excludes general projection, package
    /// verification, display fallbacks, subscription, observed() and evidence refresh.
    fn cached_stop_policy(&self) -> Result<super::capability::OperationStatus, &'static str> {
        let op = CodexOperation::Interrupt;
        let shipped = self.current_caps().interrupt;
        let mut context = OperationContext {
            target_fresh: true, // the caller independently checks the live connection and owner
            auto_adapt_enabled: self.adapt_enabled_cached(),
            ..Default::default()
        };
        context.shipped.insert(op, shipped);
        if !shipped {
            let (contract, identified, error) = self.current_contract_facts();
            context.contract_identified = identified;
            context.contract_error = error;
            let contract_has_stop = contract.contains_key(&op);
            context.contract = contract;
            // Preserve explicit adapt-denied even if the socket has gone away. An
            // old positive display record is used ONLY to deny, never to allow.
            if !context.auto_adapt_enabled
                && self
                    .inner
                    .display_support
                    .try_lock()
                    .map_err(|_| "stop_state_busy")?
                    .as_ref()
                    .is_some_and(|record| {
                        matches!(
                            record.support.get(&op),
                            Some(super::capability::SupportState::Supported)
                        )
                    })
            {
                return Err(super::reason_code::OPERATION_AUTO_ADAPT_OFF);
            }
            if !contract_has_stop {
                if let Some(target) = self.observed_target() {
                    if let Some(source) = self
                        .inner
                        .observed_operations
                        .try_lock()
                        .map_err(|_| "stop_state_busy")?
                        .clone()
                    {
                        let has = source
                            .peek_fresh(&target, op)
                            .ok_or("stop_ipc_evidence_unavailable")?;
                        context.observed.insert(op, has);
                    }
                }
            }
        }
        OperationPolicy
            .evaluate(&context)
            .operations
            .remove(&op)
            .ok_or("stop_policy_unknown")
    }

    /// Read-only observation for an ordinary Windows Stop. It never starts a follow,
    /// builds history, refreshes evidence or emits a projection. Contention is not
    /// evidence of disconnection (in particular it must not authorize a fallback).
    pub(crate) fn stop_ipc_facts(&self, key: &ThreadKey) -> Result<StopIpcFacts, &'static str> {
        self.with_stop_ipc_facts(key, |facts| facts.clone())
    }

    /// Exact Stop snapshot while holding the same mutation-order gate as
    /// connection replacement, mirror/owner changes and policy revocation.
    /// Use only for a bounded synchronous commit or first-poll callback.
    pub(crate) fn with_stop_ipc_facts<R>(
        &self,
        key: &ThreadKey,
        read: impl FnOnce(&StopIpcFacts) -> R,
    ) -> Result<R, &'static str> {
        let _order = self
            .inner
            .final_gate_sync
            .try_lock()
            .map_err(|_| "stop_state_busy")?;
        if !self.is_remote_admitting() {
            return Err("stop_writes_disabled");
        }
        let epoch = self.connection_epoch();
        let conn = self.inner.conn.try_lock().map_err(|_| "stop_state_busy")?;
        let connected = match conn.as_ref() {
            Some(c) if !c.is_closed() && c.epoch() != epoch => {
                return Err("stop_target_unverified")
            }
            c => c.is_some_and(|c| !c.is_closed()),
        };
        let mirrors = self
            .inner
            .mirrors
            .try_lock()
            .map_err(|_| "stop_state_busy")?;
        let owners = self
            .inner
            .owners
            .try_lock()
            .map_err(|_| "stop_state_busy")?;
        let owner = owners.current(key);
        let mirror = mirrors.get(key);
        let fresh = mirror.is_some_and(|m| {
            !m.is_stale()
                && m.raw_state().is_some()
                && owner.as_ref().is_some_and(|lease| {
                    &lease.key == key && owners.is_current(lease) && m.lease() == Some(lease)
                })
        });
        let active_turn = if connected && fresh {
            let (owner, rev) = owner
                .as_ref()
                .zip(mirror.and_then(|m| m.revision()))
                .ok_or("stop_target_unverified")?;
            let facts = self
                .inner
                .interaction_facts
                .try_lock()
                .map_err(|_| "stop_state_busy")?;
            let published = facts
                .get(key)
                .filter(|f| !f.stale && f.stop_frame == Some((owner.epoch, owner.generation, rev)))
                .ok_or("stop_target_unverified")?;
            if published
                .active_turn_id
                .as_ref()
                .is_some_and(|s| s.len() > 256)
            {
                return Err("stop_target_unverified");
            }
            published.active_turn_id.clone()
        } else {
            None
        };
        let owner_epoch = owner.as_ref().map_or(0, |l| l.epoch);
        let owner_generation = owner.as_ref().map_or(0, |l| l.generation);
        drop(owners);
        drop(mirrors);
        drop(conn);
        let operation = self.cached_stop_policy()?;
        let facts = StopIpcFacts {
            connected,
            operation,
            connection_epoch: epoch,
            owner_epoch,
            owner_generation,
            write_generation: self.capture_write_generation(),
            policy_version: self.static_gate_version(),
            fresh,
            active_turn,
        };
        // Coordinated stop may enter Stopping directly under the lifecycle mutex,
        // without this adapter's final_gate_sync. Reuse its first-write gate so
        // the lifecycle token cannot change between the frozen snapshot and
        // native first poll/admission or a synchronous claim commit.
        self.inner
            .remote_write_generation
            .with_first_write(facts.write_generation, || {
                if self.inner.stopping.load(Ordering::SeqCst) {
                    Err("stop_writes_disabled")
                } else {
                    Ok(read(&facts))
                }
            })
            .ok_or("stop_writes_disabled")?
    }

    /// Claim commit under the same adapter facts gate as the actual first poll.
    /// Caller has already taken the authorized DeviceStore / permit gate.
    #[cfg(all(windows, feature = "codex-ordinary-native"))]
    pub(crate) fn with_stop_claim_gate(
        &self,
        key: &ThreadKey,
        turn: &str,
        route: &crate::database::dao::codex_windows_stop_attempt::EvidenceRoute,
        commit: impl FnOnce() -> Result<(), crate::database::dao::codex_windows_stop_attempt::Refusal>,
    ) -> Result<(), crate::database::dao::codex_windows_stop_attempt::Refusal> {
        use crate::database::dao::codex_windows_stop_attempt::Refusal;
        self.with_stop_ipc_facts(key, |facts| {
            if facts.matches_claimed_stop(route, turn) {
                commit()
            } else {
                Err(Refusal::Stale)
            }
        })
        .map_err(|_| Refusal::Unavailable)?
    }

    /// Narrow Stop is never a fall-through for a rejected IPC authorization.
    /// The caller already holds the device permit gate and a frozen verified
    /// UIA candidate; this rechecks only IPC absence and the authorization
    /// generations, without new observation or provider calls.
    #[cfg(all(windows, feature = "codex-ordinary-native"))]
    pub(crate) fn with_stop_narrow_facts<R>(
        &self,
        key: &ThreadKey,
        turn: &str,
        expected: &StopIpcFacts,
        commit: impl FnOnce() -> R,
    ) -> Result<R, crate::database::dao::codex_windows_stop_attempt::Refusal> {
        use super::reason_code as codes;
        use crate::database::dao::codex_windows_stop_attempt::Refusal;
        self.with_stop_ipc_facts(key, |f| {
            let op = &f.operation;
            // Exactly the T1 route policy: explicit/current absence only.
            let policy_eligible = match op.reason_code.as_deref() {
                Some(c) => matches!(
                    c,
                    codes::OPERATION_TARGET_STALE
                        | codes::OPERATION_NO_EVIDENCE
                        | codes::OPERATION_NOT_IMPLEMENTED
                        | codes::OPERATION_CONTRACT_UNMATCHED
                ),
                None => op.allowed,
            };
            let missing_ipc = !f.connected
                || (!op.implemented || op.evidence == super::capability::EvidenceSource::None);
            let target_current = !f.connected
                || (f.fresh
                    && f.connection_epoch != 0
                    && f.owner_epoch == f.connection_epoch
                    && f.owner_generation != 0
                    && f.active_turn.as_deref() == Some(turn));
            if crate::remote::codex_stop_escape::windows_route::same_stop_ipc_generation(
                expected, f,
            ) && policy_eligible
                && missing_ipc
                && target_current
            {
                Ok(commit())
            } else {
                Err(Refusal::Stale)
            }
        })
        .map_err(|_| Refusal::Unavailable)?
    }

    /// 当前 IPC 连接代际。
    pub fn connection_epoch(&self) -> u64 {
        self.inner.epoch.load(Ordering::SeqCst)
    }

    /// 当前远程写许可代际。
    pub fn capture_write_generation(&self) -> u64 {
        self.inner.remote_write_generation.capture()
    }

    /// 当前静态写门版本。
    pub fn static_gate_version(&self) -> u64 {
        self.inner.static_gate_version.load(Ordering::SeqCst)
    }

    /// 当前权威生命周期状态（`Running(g) / Stopping(g) / Stopped(g)`）。
    pub fn lifecycle_state(&self) -> super::observation::RemoteLifecycleState {
        self.inner.remote_write_generation.state()
    }

    /// 当前是否仍在接受新的远程操作 / 人工解除（仅 `Running(_)` 且未停机时为 `true`）。
    pub fn is_remote_admitting(&self) -> bool {
        self.inner
            .remote_write_generation
            .running_generation()
            .is_some()
            && !self.inner.stopping.load(Ordering::SeqCst)
    }

    /// 停机入口：原子进入 `Stopping(g)` 并返回该代票据；已 `Stopped(_)` 返回 `None`。
    pub fn begin_remote_stop(&self) -> Option<u64> {
        self.inner.remote_write_generation.begin_stop()
    }

    /// 捕获完整实时 Clear 期望（`key + epoch + owner_lease + revision + write_generation + static_gate_version`）。
    ///
    /// 按 `mirrors -> owners` 锁序短读，不构造完整历史投影、不读取设置库。
    pub async fn capture_live_clear_expectation(
        &self,
        key: &ThreadKey,
        write_generation: u64,
        static_gate_version: u64,
    ) -> Option<LiveClearExpectation> {
        if !self.is_remote_admitting()
            || !self.inner.remote_write_generation.valid(write_generation)
            || self.static_gate_version() != static_gate_version
            || self.send_gate_static_cached().is_err()
        {
            return None;
        }
        let epoch = self.inner.epoch.load(Ordering::SeqCst);
        if epoch == 0 {
            return None;
        }
        {
            let conn_guard = self.inner.conn.lock().await;
            let alive = conn_guard
                .as_ref()
                .is_some_and(|c| !c.is_closed() && c.epoch() == epoch);
            if !alive {
                return None;
            }
        }
        let mirrors = self.inner.mirrors.lock().await;
        let owners = self.inner.owners.lock().await;
        let owner_lease = owners.current(key)?;
        if owner_lease.key != *key || owner_lease.epoch != epoch || !owners.is_current(&owner_lease)
        {
            return None;
        }
        let mirror = mirrors.get(key)?;
        if mirror.is_stale() || mirror.raw_state().is_none() || mirror.lease() != Some(&owner_lease)
        {
            return None;
        }
        let (runtime_status, has_pending) = mirror.operation_preview();
        if has_pending || matches!(runtime_status.as_str(), "active" | "unknown") {
            return None;
        }
        Some(LiveClearExpectation {
            key: key.clone(),
            epoch,
            owner_lease,
            revision: mirror.revision(),
            write_generation,
            static_gate_version,
        })
    }

    /// Stop review recovery needs a proven live Idle/Clear target, not text
    /// Send capability. Called only while final_gate_sync is held. No history
    /// rebuild, new follow, probe, or DB read is allowed here.
    #[cfg(all(windows, feature = "codex-ordinary-native"))]
    fn stop_resume_clear_locked(
        &self,
        key: &ThreadKey,
        original_turn: &str,
        write_generation: u64,
        static_gate_version: u64,
    ) -> Result<LiveClearExpectation, LiveCommitCheck> {
        let unknown = LiveCommitCheck::Unconfirmed;
        if write_generation == 0
            || static_gate_version == 0
            || !self.is_remote_admitting()
            || self.capture_write_generation() != write_generation
            || self.static_gate_version() != static_gate_version
        {
            return Err(unknown);
        }
        let epoch = self.connection_epoch();
        let conn = self.inner.conn.try_lock().map_err(|_| unknown)?;
        if epoch == 0
            || !conn
                .as_ref()
                .is_some_and(|c| !c.is_closed() && c.epoch() == epoch)
        {
            return Err(unknown);
        }
        let mirrors = self.inner.mirrors.try_lock().map_err(|_| unknown)?;
        let owners = self.inner.owners.try_lock().map_err(|_| unknown)?;
        let owner_lease = owners.current(key).ok_or(unknown)?;
        let mirror = mirrors.get(key).ok_or(unknown)?;
        let revision = mirror.revision().ok_or(unknown)?;
        if owner_lease.key != *key
            || owner_lease.epoch != epoch
            || owner_lease.generation == 0
            || !owners.is_current(&owner_lease)
            || mirror.lease() != Some(&owner_lease)
            || mirror.is_stale()
        {
            return Err(unknown);
        }
        // A missing/malformed request array is not proof of zero pending requests.
        // Read this exact raw frame plus its revision-matched published facts;
        // do not reconstruct history under a SQL commit gate.
        let raw = mirror.raw_state().ok_or(unknown)?;
        let requests = raw
            .get("requests")
            .and_then(Value::as_array)
            .ok_or(unknown)?;
        if !requests.is_empty() {
            return Err(LiveCommitCheck::Pending);
        }
        match raw
            .get("threadRuntimeStatus")
            .and_then(|v| v.get("type"))
            .and_then(Value::as_str)
        {
            Some("idle") => {}
            Some("active") => return Err(LiveCommitCheck::Busy),
            _ => return Err(unknown),
        }
        let facts = self
            .inner
            .interaction_facts
            .try_lock()
            .map_err(|_| unknown)?;
        let published = facts
            .get(key)
            .filter(|f| !f.stale && f.stop_frame == Some((epoch, owner_lease.generation, revision)))
            .ok_or(unknown)?;
        if !published.pending.is_empty() {
            return Err(LiveCommitCheck::Pending);
        }
        // The aggregate IPC projection marks historical failed turns as
        // "failed" even when the exact raw frame explicitly declares Idle.
        // Raw systemError/unknown were rejected above; any real in-progress
        // turn makes this same-frame projection active or has active_turn_id.
        // The caller additionally requires independent fresh formal Idle/Clear.
        if published.active_turn_id.is_some() || published.runtime_status == "active" {
            return Err(LiveCommitCheck::Busy);
        }
        if !matches!(published.runtime_status.as_str(), "idle" | "failed") {
            return Err(unknown);
        }
        if original_turn.is_empty()
            || published.stop_latest_terminal.as_deref() != Some(original_turn)
        {
            return Err(unknown);
        }
        Ok(LiveClearExpectation {
            key: key.clone(),
            epoch,
            owner_lease,
            revision: Some(revision),
            write_generation,
            static_gate_version,
        })
    }

    /// Read the exact live source used by the Stop-specific final gate. We do
    /// not open the text Send gate or infer Idle from missing/disconnected data.
    #[cfg(all(windows, feature = "codex-ordinary-native"))]
    pub(crate) async fn capture_stop_resume_clear_expectation(
        &self,
        key: &ThreadKey,
        original_turn: &str,
        write_generation: u64,
        static_gate_version: u64,
    ) -> Option<StopResumeClearExpectation> {
        let _order = self.inner.final_gate_sync.try_lock().ok()?;
        let clear = self
            .stop_resume_clear_locked(key, original_turn, write_generation, static_gate_version)
            .ok()?;
        self.inner
            .remote_write_generation
            .with_first_write(write_generation, || {
                (!self.inner.stopping.load(Ordering::SeqCst))
                    .then_some(StopResumeClearExpectation(clear, original_turn.to_owned()))
            })
            .flatten()
    }

    /// Stop-specific final SQL commit. The live identity/pending/Idle revision
    /// is frozen under the adapter mutation-order gate. Coordinated Stop
    /// enters Stopping directly under RemoteWriteGeneration's mutex, so
    /// holding final_gate_sync alone is insufficient: serialize the actual
    /// commit against that generation lock as well.
    ///
    /// This is called on spawn_blocking, never on an async IPC worker.
    /// Caller already owns the outer authenticated DeviceStore/permit and
    /// runtime gates; no callback may reenter them, adapter locks, or lifecycle.
    #[cfg(all(windows, feature = "codex-ordinary-native"))]
    pub(crate) fn with_stop_resume_commit_gate<R>(
        &self,
        key: &ThreadKey,
        expected: StopResumeClearExpectation,
        commit: impl FnOnce() -> R,
    ) -> Result<R, LiveCommitCheck> {
        let _order = self.inner.final_gate_sync.blocking_lock();
        let StopResumeClearExpectation(expected, original_turn) = expected;
        let live = self.stop_resume_clear_locked(
            key,
            &original_turn,
            expected.write_generation,
            expected.static_gate_version,
        )?;
        if live != expected {
            return Err(LiveCommitCheck::Unconfirmed);
        }
        self.inner
            .remote_write_generation
            .with_first_write(expected.write_generation, || {
                if self.inner.stopping.load(Ordering::SeqCst) {
                    return Err(LiveCommitCheck::Unconfirmed);
                }
                #[cfg(test)]
                {
                    let hook = self
                        .inner
                        .stop239_resume_commit_gate_hook
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    if let Some(hook) = hook {
                        hook();
                    }
                }
                Ok(commit())
            })
            .ok_or(LiveCommitCheck::Unconfirmed)?
    }

    #[cfg(all(test, windows, feature = "codex-ordinary-native"))]
    pub(crate) fn set_stop239_resume_commit_gate_hook_for_test(
        &self,
        hook: Option<Arc<dyn Fn() + Send + Sync>>,
    ) {
        *self
            .inner
            .stop239_resume_commit_gate_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = hook;
    }

    #[cfg(all(test, windows, feature = "codex-ordinary-native"))]
    pub(crate) async fn disable_text_send_for_stop239_test(&self) {
        let _guard = self.inner.final_gate_sync.lock().await;
        let mut profile = self.current_profile();
        assert_eq!(profile.evidence, super::profile::EvidenceLevel::Shipped);
        profile.capabilities.send = false;
        self.set_profile(profile);
        assert!(self.send_gate_static_cached().is_err());
        assert!(self.send_gate_static().is_err());
    }

    #[cfg(all(test, feature = "codex-native-queue-core"))]
    pub(crate) fn install_test_inside_final_commit_gate_hook(
        hook: Arc<dyn Fn() + Send + Sync>,
    ) -> TestInsideFinalCommitGateGuard {
        *test_inside_final_commit_gate_hook()
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(hook);
        TestInsideFinalCommitGateGuard
    }

    #[cfg(all(test, feature = "codex-native-queue-core"))]
    pub(crate) async fn current_owner_lease_for_test(&self, key: &ThreadKey) -> Option<OwnerLease> {
        self.inner.owners.lock().await.current(key)
    }

    /// 在与镜像变更、owner 失效/重绑/释放、连接关闭/换代及写权限撤销共享的串行化锁内，
    /// 核验完整实时身份并提交 SQLite 事务。
    ///
    /// 注意：**只能在 `tokio::task::spawn_blocking` 或非 async 线程调用**（内部使用 `blocking_lock`
    /// 避免阻塞 IPC 异步工作线程）。`commit()` 会执行 SQLite 磁盘提交，因此本锁不是「纯内存锁」。
    /// `conn`、`mirrors`、`owners` 仅做 `try_lock` 且在 `commit()` 前释放；不构造完整历史投影、
    /// 绝不在此锁内读取设置库。
    pub fn with_final_commit_gate<R, F>(
        &self,
        key: &ThreadKey,
        expected: LiveClearExpectation,
        commit: F,
    ) -> Result<R, LiveCommitCheck>
    where
        F: FnOnce() -> R,
    {
        let _sync = self.inner.final_gate_sync.blocking_lock();
        if expected.key != *key {
            return Err(LiveCommitCheck::Unconfirmed);
        }
        if !self.is_remote_admitting() {
            return Err(LiveCommitCheck::Unconfirmed);
        }
        if expected.epoch == 0 || self.inner.epoch.load(Ordering::SeqCst) != expected.epoch {
            return Err(LiveCommitCheck::Unconfirmed);
        }
        if !self
            .inner
            .remote_write_generation
            .valid(expected.write_generation)
        {
            return Err(LiveCommitCheck::Unconfirmed);
        }
        if self.inner.static_gate_version.load(Ordering::SeqCst) != expected.static_gate_version
            || self.send_gate_static_cached().is_err()
        {
            return Err(LiveCommitCheck::Unconfirmed);
        }
        {
            let conn_guard = self
                .inner
                .conn
                .try_lock()
                .map_err(|_| LiveCommitCheck::Unconfirmed)?;
            let alive_same_epoch = conn_guard
                .as_ref()
                .is_some_and(|c| !c.is_closed() && c.epoch() == expected.epoch);
            if !alive_same_epoch {
                return Err(LiveCommitCheck::Unconfirmed);
            }
        }
        let gate_state = {
            let mirrors = self
                .inner
                .mirrors
                .try_lock()
                .map_err(|_| LiveCommitCheck::Unconfirmed)?;
            let owners = self
                .inner
                .owners
                .try_lock()
                .map_err(|_| LiveCommitCheck::Unconfirmed)?;
            if owners.current(key).as_ref() != Some(&expected.owner_lease)
                || !owners.is_current(&expected.owner_lease)
            {
                LiveCommitCheck::Unconfirmed
            } else {
                let Some(mirror) = mirrors.get(key) else {
                    return Err(LiveCommitCheck::Unconfirmed);
                };
                if mirror.is_stale()
                    || mirror.raw_state().is_none()
                    || mirror.lease() != Some(&expected.owner_lease)
                {
                    LiveCommitCheck::Unconfirmed
                } else {
                    let (runtime_status, has_pending) = mirror.operation_preview();
                    if has_pending {
                        LiveCommitCheck::Pending
                    } else if matches!(runtime_status.as_str(), "active" | "unknown") {
                        LiveCommitCheck::Busy
                    } else if mirror.revision() != expected.revision {
                        LiveCommitCheck::Unconfirmed
                    } else {
                        LiveCommitCheck::Clear
                    }
                }
            }
        };
        if gate_state != LiveCommitCheck::Clear {
            return Err(gate_state);
        }
        #[cfg(test)]
        run_test_inside_final_commit_gate_hook();
        Ok(commit())
    }

    /// S2：同步**发送守卫三态快照** `(状态可确认, 忙, 有未处理原生请求)`（flush
    /// 接力的廉价判定；不触发连接）。无镜像 / 锁被占（镜像正在写）= 不可确认
    /// （调用方按 StateUnknown 冻结——不能借空缓存证明没有审批）；有镜像 →
    /// 任一 pending 在场即 pending=true（含不支持的审批/问答——设计 §4.2「任何
    /// 未处理的原生请求不得仅因 idle 放行普通消息」）。
    pub fn send_gate_snapshot(&self, key: &ThreadKey) -> (bool, bool, bool) {
        let caps = self.current_caps();
        match self.inner.mirrors.try_lock() {
            Ok(mirrors) => match mirrors.get(key) {
                Some(m) => {
                    let p = m.project(caps);
                    (
                        true,
                        matches!(p.runtime_status.as_str(), "active" | "unknown"),
                        !p.pending.is_empty(),
                    )
                }
                None => (false, false, false),
            },
            Err(_) => (false, true, true),
        }
    }

    /// C03：自动接力写边界的单次镜像快照（含 stale 判定与前序 tail 对位）。
    pub fn auto_relay_gate_snapshot(
        &self,
        key: &ThreadKey,
        expected_turn_id: Option<&str>,
    ) -> AutoRelayGateSnapshot {
        let caps = self.current_caps();
        match self.inner.mirrors.try_lock() {
            Ok(mirrors) => mirrors
                .get(key)
                .map(|m| Self::auto_relay_snapshot_from_mirror(m, caps, expected_turn_id))
                .unwrap_or_else(AutoRelayGateSnapshot::unknown),
            Err(_) => AutoRelayGateSnapshot::unknown(),
        }
    }

    fn auto_relay_snapshot_from_mirror(
        m: &ThreadMirror,
        caps: CapabilitySet,
        expected_turn_id: Option<&str>,
    ) -> AutoRelayGateSnapshot {
        if m.is_stale() {
            return AutoRelayGateSnapshot::unknown();
        }
        let p = m.project(caps);
        let Some(state) = m.observation_state() else {
            return AutoRelayGateSnapshot::unknown();
        };
        let Some(latest) = super::history_view::HistoryView::new(state).relay_tail() else {
            return AutoRelayGateSnapshot::unknown();
        };
        let host_idle = state
            .get("threadRuntimeStatus")
            .and_then(|status| status.get("type"))
            .and_then(Value::as_str)
            == Some("idle");
        let predecessor_is_tail = match expected_turn_id {
            Some(expected) => latest == Some(expected),
            None => false,
        };
        let tail_evidence = match latest {
            None => RelayTailEvidence::Empty,
            Some(turn_id) => match m.turn_outcome(turn_id) {
                super::mirror::TurnOutcome::Unknown => RelayTailEvidence::Unprovable,
                outcome => RelayTailEvidence::Terminal {
                    turn_id: turn_id.to_owned(),
                    outcome,
                },
            },
        };
        AutoRelayGateSnapshot {
            tail_evidence,
            known: true,
            busy: !host_idle || matches!(p.runtime_status.as_str(), "active" | "unknown"),
            // 展示投影会过滤无法识别的请求；写门只能接受原始列表明确为空。
            pending: !state
                .get("requests")
                .and_then(Value::as_array)
                .is_some_and(Vec::is_empty)
                || !p.pending.is_empty(),
            latest_tail: latest.map(str::to_owned),
            predecessor_is_tail,
            predecessor_outcome: expected_turn_id
                .filter(|_| predecessor_is_tail)
                .map(|id| m.turn_outcome(id))
                .unwrap_or(super::mirror::TurnOutcome::Unknown),
            mirror_lease: m.lease().cloned(),
            mirror_revision: m.revision(),
            mirror_build_generation: Some(m.build_generation()),
        }
    }

    /// 正式消息身份核验（2026-10-20 复审 P1）：该 Turn 中是否已有本次请求的
    /// `userMessage.clientId`。仅用于 A 路 start-turn 回执关联，不参与展示。
    pub async fn turn_has_client_message(
        &self,
        key: &ThreadKey,
        turn_id: &str,
        client_message_id: &str,
    ) -> bool {
        let mirrors = self.inner.mirrors.lock().await;
        mirrors
            .get(key)
            .is_some_and(|m| m.turn_has_client_message(turn_id, client_message_id))
    }

    /// P1 弱证据（2026-10-30）：ack 的 Turn 内正文 hash 与本次 wire 一致的
    /// userMessage 条数（0/1/多）。只读；无镜像/锁不可得 → 0（保守）。
    pub async fn count_turn_user_messages_with_text_hash(
        &self,
        key: &ThreadKey,
        turn_id: &str,
        text_hash: &str,
    ) -> usize {
        let mirrors = self.inner.mirrors.lock().await;
        mirrors
            .get(key)
            .map(|m| m.count_user_messages_with_text_hash(turn_id, text_hash))
            .unwrap_or(0)
    }

    /// P2 native 屏障核对（2026-10-30）：全镜像唯一正文 hash 匹配的 userMessage
    /// 所在 Turn（0 条/多义/stale/无镜像 → None）。只读。
    pub async fn unique_turn_of_user_message_text_hash(
        &self,
        key: &ThreadKey,
        text_hash: &str,
    ) -> Option<String> {
        let mirrors = self.inner.mirrors.lock().await;
        mirrors
            .get(key)
            .and_then(|m| m.unique_turn_of_user_message_text_hash(text_hash))
    }

    /// S4 只读核对补绑：在当前镜像全部 Turn 中查找承载本动作正式消息身份
    ///（`userMessage.clientId`）的 Turn。只读（不加锁写入、不发帧）；无镜像/stale/
    /// 查不到 → None。多义（多个 Turn 都有该 clientId）→ None（无法确定归属，
    /// 放弃同步维持现状——不猜纪律）。
    pub async fn turn_of_client_message(
        &self,
        key: &ThreadKey,
        client_message_id: &str,
    ) -> Option<String> {
        let mirrors = self.inner.mirrors.lock().await;
        let m = mirrors.get(key)?;
        if m.is_stale() {
            return None;
        }
        let ids = m.turn_ids_of_client_message(client_message_id);
        if ids.len() != 1 {
            return None;
        }
        ids.into_iter().next()
    }

    /// T1（B6-01/X0）：**实体级**唯一正式回显所属 Turn（canonical 镜像中恰好一个
    /// `userMessage` 实体承载该 clientId——同 Turn 重复实体同样否决；按 Turn 去重
    /// 不足以证明唯一）。stale / 无镜像 / 非唯一 → `None`。
    pub async fn unique_formal_echo_turn(
        &self,
        key: &ThreadKey,
        client_message_id: &str,
    ) -> Option<String> {
        let mirrors = self.inner.mirrors.lock().await;
        let m = mirrors.get(key)?;
        if m.is_stale() {
            return None;
        }
        m.unique_formal_echo_turn(client_message_id)
    }

    /// 未绑定普通发送的正式身份、终态和兼容正文证据都取自同一镜像。
    pub(crate) async fn unbound_send_completion(
        &self,
        key: &ThreadKey,
        client_message_id: &str,
        wire_hash: Option<&str>,
    ) -> UnboundSendCompletion {
        let mirrors = self.inner.mirrors.lock().await;
        let Some(mirror) = mirrors.get(key).filter(|mirror| !mirror.is_stale()) else {
            return UnboundSendCompletion::Hold;
        };
        match mirror.formal_echo_match(client_message_id) {
            FormalEchoMatch::Unique(turn) if mirror.turn_is_terminal(&turn) => {
                UnboundSendCompletion::FormalTerminal(turn)
            }
            FormalEchoMatch::Unique(_) | FormalEchoMatch::Ambiguous => UnboundSendCompletion::Hold,
            FormalEchoMatch::Missing => match wire_hash {
                None => UnboundSendCompletion::Missing,
                Some(hash) => {
                    if mirror
                        .unique_turn_of_user_message_text_hash(hash)
                        .is_some_and(|turn| mirror.turn_is_terminal(&turn))
                    {
                        UnboundSendCompletion::HashTerminal
                    } else {
                        UnboundSendCompletion::Hold
                    }
                }
            },
        }
    }

    /// active 答题只读送达核对：接受正式用户回显或已确认 steering 的精确 cmid。
    /// 不读取 params 的请求回声，不推导题目生命周期，也不建立回合屏障。
    pub(crate) async fn turn_of_async_answer_message(
        &self,
        key: &ThreadKey,
        client_message_id: &str,
    ) -> Option<String> {
        if client_message_id.is_empty() {
            return None;
        }
        let mirrors = self.inner.mirrors.lock().await;
        let mirror = mirrors.get(key)?;
        if mirror.is_stale() {
            return None;
        }
        let state = mirror.raw_state()?;
        let view = super::history_view::HistoryView::new(state);
        let mut found = None;
        for turn in view.turns() {
            let matched = turn.items.iter().any(|item| {
                let identity = match item.get("type").and_then(Value::as_str) {
                    Some("userMessage") => item.get("clientId"),
                    Some("steeringUserMessage") => item.get("clientUserMessageId"),
                    _ => None,
                };
                identity.and_then(Value::as_str) == Some(client_message_id)
                    && super::async_question::formal_answer_text(item)
                        .and_then(|text| super::async_question::parse_answer_envelope(&text))
                        .is_some()
            });
            if matched {
                if found.is_some_and(|previous| previous != turn.turn_id) {
                    return None;
                }
                found = Some(turn.turn_id);
            }
        }
        found.map(str::to_owned)
    }

    /// 同时读取入口运行态并绑定显式插队的 owner 与回合观察。
    pub(crate) async fn priority_turn_scope(
        &self,
        key: &ThreadKey,
        requested_stop: Option<&str>,
    ) -> Option<(
        crate::services::codex_control::SendGate,
        Arc<super::mirror::PriorityTurnScope>,
    )> {
        use crate::services::codex_control::SendGate;
        let mut mirrors = self.inner.mirrors.lock().await;
        let mirror = mirrors.get_mut(key)?;
        let (runtime, pending) = mirror.operation_preview();
        let gate = if mirror.is_stale() {
            SendGate::StateUnknown
        } else if pending {
            SendGate::NativePending
        } else {
            match runtime.as_str() {
                // 新鲜镜像的 unknown 沿用入口的停止确认语义。发送仍须通过下方的写前门。
                "active" | "unknown" => SendGate::Busy,
                "idle" | "failed" => SendGate::Clear,
                _ => SendGate::StateUnknown,
            }
        };
        let expected_stop = requested_stop.filter(|_| gate == SendGate::Busy);
        Some((gate, mirror.watch_priority_turns(expected_stop)?))
    }

    /// 无法读取镜像时等待。若连接刚换代，或曾有新回合，本次授权失效。
    pub(crate) fn priority_scope_gate(
        &self,
        key: &ThreadKey,
        scope: &super::mirror::PriorityTurnScope,
        stopped_turn: Option<&str>,
        remote_generation: u64,
    ) -> Option<crate::services::codex_control::SendGate> {
        use crate::services::codex_control::SendGate;
        let lease = &scope.lease;
        if !self.inner.remote_write_generation.valid(remote_generation)
            || self.inner.epoch.load(Ordering::SeqCst) != lease.epoch
        {
            return None;
        }
        {
            let Ok(owners) = self.inner.owners.try_lock() else {
                return Some(SendGate::StateUnknown);
            };
            if !owners.is_current(lease) {
                return None;
            }
        }
        let Ok(mirrors) = self.inner.mirrors.try_lock() else {
            return Some(SendGate::StateUnknown);
        };
        let mirror = mirrors.get(key)?;
        if scope.invalid()
            || mirror.lease() != Some(lease)
            || mirror.is_stale()
            || stopped_turn.is_some_and(|turn| {
                // 已核对的目标终态可跨历史窗口裁剪，仍在窗口内的目标必须继续通过终态校验。
                !mirror.turn_is_terminal(turn)
                    && (!scope.observed_stop_terminal(turn) || mirror.turn_ids().contains(turn))
            })
        {
            return None;
        }
        let (runtime, pending) = mirror.operation_preview();
        if pending {
            return Some(SendGate::NativePending);
        }
        match runtime.as_str() {
            "active" => None,
            "idle" | "failed" => Some(SendGate::Clear),
            _ => Some(SendGate::StateUnknown),
        }
    }

    /// **派发边界快照**（2026-10-20 复审 P1）：ensure 之后、start-turn 之前的忙态与
    /// 已存在 Turn 集合，**同一把镜像锁**取出（保证两判据来自同一时刻状态）。
    /// 忙 = active/unknown **或任一 pending 在场**（S2：入队与写出之间新出现的原生
    /// 请求同样冻结派发——「已在队列中的普通消息不被 idle 假象穿透」）；无镜像 =
    /// 不忙（ensure 失败路径另由 start_turn 如实 NotSent）；锁被占（镜像正在写）=
    /// 忙（保守留队）。
    pub fn pre_write_snapshot(&self, key: &ThreadKey) -> (bool, std::collections::HashSet<String>) {
        let caps = self.current_caps();
        match self.inner.mirrors.try_lock() {
            Ok(mirrors) => match mirrors.get(key) {
                Some(m) => {
                    let p = m.project(caps);
                    let busy = matches!(p.runtime_status.as_str(), "active" | "unknown")
                        || !p.pending.is_empty();
                    (busy, m.turn_ids())
                }
                None => (false, std::collections::HashSet::new()),
            },
            Err(_) => (true, std::collections::HashSet::new()),
        }
    }

    /// 2026-10-17 复审 C1：绑定 Turn 的终态证据——该 turnId 的实体在当前镜像中以
    /// 终态（completed/failed）出现才 true。无镜像/镜像 stale/锁被占（镜像正在写）
    /// → false（保守不释放：屏障宁可多留一拍，绝不因证据缺失放行第二条）。
    pub fn turn_evidence_terminal(&self, key: &ThreadKey, turn_id: &str) -> bool {
        match self.inner.mirrors.try_lock() {
            Ok(mirrors) => mirrors
                .get(key)
                .map(|m| m.turn_is_terminal(turn_id))
                .unwrap_or(false),
            Err(_) => false,
        }
    }

    /// R03 第 7 修轮：自动接力只认 Completed；失败/打断仍保留独立终止结果。
    pub fn turn_outcome(&self, key: &ThreadKey, turn_id: &str) -> super::mirror::TurnOutcome {
        match self.inner.mirrors.try_lock() {
            Ok(mirrors) => mirrors
                .get(key)
                .map(|m| m.turn_outcome(turn_id))
                .unwrap_or(super::mirror::TurnOutcome::Unknown),
            Err(_) => super::mirror::TurnOutcome::Unknown,
        }
    }

    /// 当前镜像的**实际最新 Turn**若已终止则返回其 id；最新实体活动、状态未知、
    /// 镜像 stale/缺失/锁被占时均为 None。绝不倒扫越过实际前序去找更旧成功。
    pub fn latest_terminal_turn(&self, key: &ThreadKey) -> Option<String> {
        match self.inner.mirrors.try_lock() {
            Ok(mirrors) => mirrors.get(key).and_then(|mirror| {
                if mirror.is_stale() {
                    return None;
                }
                let view = super::history_view::HistoryView::new(mirror.observation_state()?);
                let latest = view.turns().into_iter().next_back()?;
                mirror
                    .turn_is_terminal(latest.turn_id)
                    .then(|| latest.turn_id.to_owned())
            }),
            Err(_) => None,
        }
    }

    /// 接力前序：最新宿主回合不一定由 Tuvis 发起。只有完整且空的镜像能证明无前序。
    /// 外层 None 表示镜像不可确认，Some(None) 表示确实没有回合。
    pub(crate) fn relay_predecessor(&self, key: &ThreadKey) -> Option<Option<String>> {
        let mirrors = self.inner.mirrors.try_lock().ok()?;
        let mirror = mirrors.get(key)?;
        if mirror.is_stale() {
            return None;
        }
        let view = super::history_view::HistoryView::new(mirror.observation_state()?);
        view.relay_tail().map(|tail| tail.map(str::to_owned))
    }

    /// §12.1：期望前序仍须是当前 canonical 序列的最新实体，才采用它自己的结果。
    /// 任何更新实体（含未知状态）、空镜像、stale、锁冲突或读取错误都保守 Unknown。
    pub fn latest_turn_outcome(
        &self,
        key: &ThreadKey,
        expected_turn_id: &str,
    ) -> super::mirror::TurnOutcome {
        match self.inner.mirrors.try_lock() {
            Ok(mirrors) => mirrors
                .get(key)
                .and_then(|mirror| {
                    if mirror.is_stale() {
                        return None;
                    }
                    let state = mirror.observation_state()?;
                    let latest = super::history_view::HistoryView::new(state).relay_tail()??;
                    (latest == expected_turn_id).then(|| mirror.turn_outcome(expected_turn_id))
                })
                .unwrap_or(super::mirror::TurnOutcome::Unknown),
            Err(_) => super::mirror::TurnOutcome::Unknown,
        }
    }

    /// 退出跟随（2026-10-17 复审 C4 收口：最后一引用退出 = 真正退场）——
    /// 向 Desktop 声明 `following:false`、回收 owner lease（后续该 owner 的帧无
    /// 授权可套）、删除镜像（字节账本随 Drop 释放；卸载后的帧**不复活镜像**）。
    /// 未在跟随（幂等）→ 零副作用。
    pub async fn unfollow(&self, key: &ThreadKey) {
        // 先撤回需求，不能等待在途 discovery；其回包前的复核会阻止复活。
        let still_following = {
            let mut following = self.inner.followings.lock().await;
            following.release_purpose(key, super::owners::FollowPurpose::Remote);
            following.is_following(key)
        };
        if still_following {
            return;
        }
        if let Ok(_lifecycle) = self.inner.connection_lifecycle.try_lock() {
            if !self.inner.followings.lock().await.is_following(key) {
                self.release_following_locked(key, super::owners::FollowPurpose::Remote, None)
                    .await;
            }
        } else {
            let adapter = self.clone();
            let key = key.clone();
            tokio::spawn(async move {
                let _lifecycle = adapter.inner.connection_lifecycle.lock().await;
                if !adapter.inner.followings.lock().await.is_following(&key) {
                    adapter
                        .release_following_locked(&key, super::owners::FollowPurpose::Remote, None)
                        .await;
                }
            });
        }
    }

    async fn release_following(
        &self,
        key: &ThreadKey,
        purpose: super::owners::FollowPurpose,
        ticket: Option<u64>,
    ) {
        let _lifecycle = self.inner.connection_lifecycle.lock().await;
        self.release_following_locked(key, purpose, ticket).await;
    }

    async fn release_following_locked(
        &self,
        key: &ThreadKey,
        purpose: super::owners::FollowPurpose,
        ticket: Option<u64>,
    ) {
        let (found, was_following, still_following, last_estimate) = {
            let mut following = self.inner.followings.lock().await;
            let had_estimate = following.is_estimate_following(key);
            let (found, removed) = if purpose == super::owners::FollowPurpose::TokenizerEstimate {
                ticket
                    .map(|id| following.release_estimate(key, id))
                    .unwrap_or((false, false))
            } else {
                (true, following.release_purpose(key, purpose))
            };
            (
                found,
                removed,
                following.is_following(key),
                had_estimate && !following.is_estimate_following(key),
            )
        };
        if !found {
            return;
        }
        if last_estimate {
            self.invalidate_body_observation();
        }
        if still_following {
            return;
        }
        let gate = self
            .inner
            .release_follow_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(gate) = gate {
            self.inner
                .release_follow_reached
                .store(true, Ordering::SeqCst);
            gate.notified().await;
            self.inner
                .release_follow_reached
                .store(false, Ordering::SeqCst);
        }
        // C4：只对**真正声明过 following**（有现行 lease）的 thread 发 following:false
        //——ensure 失败回滚（discovery 未成功、从未声明）只回收名额，不发噪声帧
        let had_lease = self.inner.owners.lock().await.current(key).is_some();
        let had_mirror = self.inner.mirrors.lock().await.contains_key(key);
        // 第三轮复审 B3：幂等 = 「真的无物可回收」——following 集合、lease、镜像
        // 三者皆无才早退。在途恢复任务复活出的 lease/镜像（following 已被撤销）
        // 必须同样被回收，不能因 was_following=false 提前返回而滞留。
        if !was_following && !had_lease && !had_mirror {
            return;
        }
        if had_lease && !self.is_stopping() {
            if let Some(conn) = current_conn(self).await {
                if let Ok(version) = conn.version_of("thread-stream-following-changed") {
                    let _ = conn
                        .broadcast(
                            "thread-stream-following-changed",
                            version,
                            serde_json::json!({
                                "conversationId": key.thread_id,
                                "hostId": key.host_id,
                                "following": false,
                            }),
                        )
                        .await;
                }
            }
        }
        let (pending, removed) = {
            let _final_gate_guard = self.inner.final_gate_sync.lock().await;
            let mut mirrors = self.inner.mirrors.lock().await;
            let mut owners = self.inner.owners.lock().await;
            owners.release(key);
            let pending = owners.take_pending_revocations();
            let removed = mirrors.remove(key);
            (pending, removed)
        };
        self.spawn_authority_revocations(pending);
        // Source/live（合同 §6 行 2）：unfollow/release 已原子撤销 proof；移除镜像
        // 前先失效受影响 source（换代/移除后不保留可用 source）。
        self.invalidate_question_skip_source(key, LiveRefusal::Unknown);
        self.notify_auto_relay_mirror_change();
        drop(removed); // Drop 释放字节账本占用
    }

    /// C4：进入停机——恢复循环/重拉/转发不再重启，ensure 不再新建连接；
    /// 已派发动作的独立落账任务不受影响（只经 store/conn 完成落账）。
    async fn finish_estimate_pin(&self) {
        self.inner.estimate_pins.fetch_sub(1, Ordering::SeqCst);
        self.shutdown_if_unused().await;
    }

    /// 与新测速连接串行，避免迟到的远程关闭任务关掉新连接。
    pub async fn shutdown_if_unused(&self) {
        self.shutdown_if_unused_for(None).await;
    }

    async fn shutdown_if_unused_for(&self, expected_stopped_gen: Option<u64>) {
        let _lifecycle = self.inner.connection_lifecycle.lock().await;
        let stopped_ok = match expected_stopped_gen {
            Some(g) => self.inner.remote_write_generation.is_stopped_gen(g),
            None => matches!(
                self.inner.remote_write_generation.state(),
                super::observation::RemoteLifecycleState::Stopped(_)
            ),
        };
        if self.inner.estimate_pins.load(Ordering::SeqCst) == 0 && stopped_ok {
            if let Some(g) = expected_stopped_gen {
                if !self.inner.remote_write_generation.is_stopped_gen(g) {
                    return;
                }
            }
            self.inner.stopping.store(true, Ordering::SeqCst);
            // 终审 Blocker 3（生产停机路径）：远程停止也走**同一** worker 监督——
            // 关准入 + 断开入队口 + 3s 有界等待（超时句柄仍被回收者持有）。
            self.inner
                .hint_write_open
                .store(false, std::sync::atomic::Ordering::Release);
            self.inner
                .hint_write_epoch
                .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            let sender = self
                .inner
                .hint_write_jobs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            drop(sender);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while std::time::Instant::now() < deadline
                && self
                    .inner
                    .hint_write_worker
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_some()
            {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            if let Some(conn) = self.inner.conn.lock().await.clone() {
                conn.shutdown_after_queued().await;
            }
        }
    }

    pub fn remote_generation(&self) -> u64 {
        self.inner.remote_write_generation.capture()
    }

    /// 收回远程用途；估算用途继续持有相同线程时不发送取消跟随。
    /// 过期票据（非 `Stopped(generation)`）为完整 no-op。
    pub async fn finish_remote_shutdown(&self, generation: u64) {
        {
            let _lifecycle = self.inner.connection_lifecycle.lock().await;
            if !self
                .inner
                .remote_write_generation
                .is_stopped_gen(generation)
            {
                return;
            }
            let keys = self.inner.followings.lock().await.remote_keys();
            for key in keys {
                if !self
                    .inner
                    .remote_write_generation
                    .is_stopped_gen(generation)
                {
                    return;
                }
                self.release_following_locked(&key, super::owners::FollowPurpose::Remote, None)
                    .await;
            }
        }
        self.shutdown_if_unused_for(Some(generation)).await;
    }

    /// 异步串行撤销远程写权限：先持 `final_gate_sync`，再原子转入 `Stopped`。
    pub async fn revoke_remote_writes_synced(&self) {
        let _sync = self.inner.final_gate_sync.lock().await;
        self.inner.remote_write_generation.stop();
    }

    /// 按票据代际启动/复用**唯一**后台清理任务，在资源实际清理完成后才发布 `Stopped(g)`。
    pub fn begin_remote_stop_coordinated(
        &self,
    ) -> (u64, Option<tokio::sync::watch::Receiver<bool>>) {
        use super::observation::BeginStopResult;
        match self.inner.remote_write_generation.begin_stop_coordinated() {
            BeginStopResult::Started { gen, done_rx } => {
                self.spawn_stop_cleanup_once(gen);
                (gen, Some(done_rx))
            }
            BeginStopResult::AlreadyStopping { gen, done_rx } => (gen, Some(done_rx)),
            BeginStopResult::AlreadyStopped(gen) => (gen, None),
        }
    }

    #[cfg(all(test, feature = "codex-native-queue-core"))]
    pub(crate) fn set_stop_cleanup_gate(&self, gate: Option<StopCleanupGate>) {
        *self
            .inner
            .stop_cleanup_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = gate;
    }

    fn spawn_stop_cleanup_once(&self, target_gen: u64) {
        let adapter = self.clone();
        let fut = async move {
            adapter.run_stop_cleanup_task(target_gen).await;
        };
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(fut);
        } else {
            tauri::async_runtime::spawn(fut);
        }
    }

    fn reopen_hint_writer_if_idle(&self) {
        let worker_busy = self
            .inner
            .hint_write_worker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some();
        if !worker_busy {
            self.inner
                .hint_write_epoch
                .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            self.inner
                .hint_write_open
                .store(true, std::sync::atomic::Ordering::Release);
        }
    }

    async fn run_stop_cleanup_task(&self, target_gen: u64) {
        struct CleanupGuard {
            adapter: DesktopIpcAdapter,
            target_gen: u64,
            finished: bool,
        }
        impl Drop for CleanupGuard {
            fn drop(&mut self) {
                if !self.finished {
                    self.adapter
                        .inner
                        .remote_write_generation
                        .abort_cleanup_without_stopped(self.target_gen);
                }
            }
        }
        let mut guard = CleanupGuard {
            adapter: self.clone(),
            target_gen,
            finished: false,
        };
        // 1. 先等待在途持门提交退出 `final_gate_sync`（此时已处于 `Stopping(target_gen)`，新提交均会被拒绝）。
        {
            let _sync = self.inner.final_gate_sync.lock().await;
        }
        // 2. 在 `connection_lifecycle` 保护下完成真实异步资源释放；不误删 `TokenizerEstimate` 租约。
        {
            let _lifecycle = self.inner.connection_lifecycle.lock().await;
            if !self
                .inner
                .remote_write_generation
                .is_stopping_gen(target_gen)
            {
                guard.finished = true;
                self.inner
                    .remote_write_generation
                    .abort_cleanup_without_stopped(target_gen);
                return;
            }
            let keys = self.inner.followings.lock().await.remote_keys();
            for key in keys {
                if !self
                    .inner
                    .remote_write_generation
                    .is_stopping_gen(target_gen)
                {
                    guard.finished = true;
                    self.inner
                        .remote_write_generation
                        .abort_cleanup_without_stopped(target_gen);
                    return;
                }
                self.release_following_locked(&key, super::owners::FollowPurpose::Remote, None)
                    .await;
            }
            #[cfg(all(test, feature = "codex-native-queue-core"))]
            {
                let hook = self
                    .inner
                    .stop_cleanup_gate
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                if let Some(hook) = hook {
                    hook(target_gen).await;
                }
            }
            if self.inner.estimate_pins.load(Ordering::SeqCst) == 0
                && self
                    .inner
                    .remote_write_generation
                    .is_stopping_gen(target_gen)
            {
                self.inner
                    .hint_write_open
                    .store(false, std::sync::atomic::Ordering::Release);
                self.inner
                    .hint_write_epoch
                    .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                let sender = self
                    .inner
                    .hint_write_jobs
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take();
                drop(sender);
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
                while std::time::Instant::now() < deadline
                    && self
                        .inner
                        .hint_write_worker
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .is_some()
                {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
                if let Some(conn) = self.inner.conn.lock().await.clone() {
                    conn.shutdown_after_queued().await;
                }
            }
        }
        // 3. 全部资源实际清理完成后才发布 `Stopped(target_gen)`（或若有排队重启则原子转 `Running(target_gen+1)`）。
        self.inner.remote_write_generation.publish_cleanup_finished(
            target_gen,
            || {
                if self.inner.estimate_pins.load(Ordering::SeqCst) == 0 {
                    self.inner.stopping.store(true, Ordering::SeqCst);
                }
            },
            |_next| {
                self.inner.stopping.store(false, Ordering::SeqCst);
                self.reopen_hint_writer_if_idle();
            },
        );
        guard.finished = true;
    }

    /// 等待指定代际的唯一清理任务完成；过期票据立即返回且为完整 no-op。
    pub async fn wait_remote_stop(
        &self,
        ticket_gen: u64,
        done_rx: Option<tokio::sync::watch::Receiver<bool>>,
    ) {
        let Some(mut rx) = done_rx.or_else(|| {
            self.inner
                .remote_write_generation
                .cleanup_done_rx_for(ticket_gen)
        }) else {
            return;
        };
        let _ = rx.wait_for(|&done| done).await;
    }

    /// 若当前有停机清理正在进行，等待其完成。
    pub async fn wait_running(&self) {
        if let Some(mut rx) = self.inner.remote_write_generation.active_cleanup_rx() {
            let _ = rx.wait_for(|&done| done).await;
        }
    }

    /// 异步重启：若旧代仍在清理中则等待其完成后再确保进入 `Running(g+1)`。
    pub async fn resume_async(&self) -> u64 {
        use super::observation::ResumeDecision;
        self.refresh_adapt_fact();
        match self.inner.remote_write_generation.request_resume(|_| {
            self.inner.stopping.store(false, Ordering::SeqCst);
            self.reopen_hint_writer_if_idle();
        }) {
            ResumeDecision::ResumedNow(g) => g,
            ResumeDecision::WaitCleanup { mut done_rx } => {
                let _ = done_rx.wait_for(|&done| done).await;
                self.refresh_adapt_fact();
                if let Some(g) = self.inner.remote_write_generation.running_generation() {
                    g
                } else {
                    self.inner.remote_write_generation.resume_next_and(|_| {
                        self.inner.stopping.store(false, Ordering::SeqCst);
                        self.reopen_hint_writer_if_idle();
                    })
                }
            }
        }
    }

    /// 按票据代际完成停机（兼容入口）：直接等待唯一清理任务完成。
    pub async fn complete_remote_stop(&self, ticket_gen: u64) -> bool {
        let had_active = self
            .inner
            .remote_write_generation
            .cleanup_done_rx_for(ticket_gen);
        if had_active.is_some() {
            self.wait_remote_stop(ticket_gen, had_active).await;
            return true;
        }
        false
    }

    /// 关闭远程写权限；仍有测速租约时保留只读连接。
    ///
    /// 严禁在 `try_lock()` 失败时绕过 `final_gate_sync` 直接 `stop()`：
    /// 先原子进入 `Stopping(g)`；非 async 线程使用 `blocking_lock()` 完成到 `Stopped(g)`；
    /// async 线程若门正忙则派生 `complete_remote_stop(g)` 等待提交门释放（过期票据为 no-op）。
    pub fn begin_remote_shutdown(&self) -> bool {
        let ticket_gen = self.begin_remote_stop();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let Some(ticket_gen) = ticket_gen else {
                return self.inner.estimate_pins.load(Ordering::SeqCst) == 0;
            };
            if let Ok(_guard) = self.inner.final_gate_sync.try_lock() {
                self.inner
                    .remote_write_generation
                    .complete_stop_and(ticket_gen, || {
                        if self.inner.estimate_pins.load(Ordering::SeqCst) == 0 {
                            self.inner.stopping.store(true, Ordering::SeqCst);
                        }
                    });
                return self.inner.estimate_pins.load(Ordering::SeqCst) == 0;
            }
            let adapter = self.clone();
            handle.spawn(async move {
                let _ = adapter.complete_remote_stop(ticket_gen).await;
            });
            return self.inner.estimate_pins.load(Ordering::SeqCst) == 0;
        }
        let _guard = self.inner.final_gate_sync.blocking_lock();
        if let Some(ticket_gen) = ticket_gen {
            self.inner
                .remote_write_generation
                .complete_stop_and(ticket_gen, || {
                    if self.inner.estimate_pins.load(Ordering::SeqCst) == 0 {
                        self.inner.stopping.store(true, Ordering::SeqCst);
                    }
                });
        }
        self.inner.estimate_pins.load(Ordering::SeqCst) == 0
    }

    pub fn begin_shutdown(&self) {
        let ticket_gen = self.begin_remote_stop();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let Some(ticket_gen) = ticket_gen else {
                self.inner.stopping.store(true, Ordering::SeqCst);
                return;
            };
            if let Ok(_guard) = self.inner.final_gate_sync.try_lock() {
                self.inner
                    .remote_write_generation
                    .complete_stop_and(ticket_gen, || {
                        self.inner.stopping.store(true, Ordering::SeqCst);
                    });
                return;
            }
            let adapter = self.clone();
            handle.spawn(async move {
                let _ = adapter.complete_remote_stop(ticket_gen).await;
            });
            return;
        }
        let _guard = self.inner.final_gate_sync.blocking_lock();
        if let Some(ticket_gen) = ticket_gen {
            self.inner
                .remote_write_generation
                .complete_stop_and(ticket_gen, || {
                    self.inner.stopping.store(true, Ordering::SeqCst);
                });
        } else {
            self.inner.stopping.store(true, Ordering::SeqCst);
        }
    }

    /// C4：从停机恢复（hub.start 热重启路径）——若旧代仍在清理中则登记排队，
    /// 等待旧代清理完成后原子转 `Running(g+1)`；否则立即转 `Running(g+1)`。
    pub fn resume(&self) {
        self.refresh_adapt_fact();
        let _ = self.inner.remote_write_generation.request_resume(|_| {
            self.inner.stopping.store(false, Ordering::SeqCst);
            self.reopen_hint_writer_if_idle();
        });
    }

    /// C4 探针：是否处于停机或停机中态（有测速租约时保留只读连接，返回 `false`）。
    #[doc(hidden)]
    pub fn is_stopping(&self) -> bool {
        self.inner.stopping.load(Ordering::SeqCst)
            || (self.inner.estimate_pins.load(Ordering::SeqCst) == 0
                && matches!(
                    self.inner.remote_write_generation.state(),
                    super::observation::RemoteLifecycleState::Stopping(_)
                        | super::observation::RemoteLifecycleState::Stopped(_)
                ))
    }

    /// 原生 start turn（text 为已组装文本——来源标记由 router 恰好组装一次）。
    pub async fn start_turn(
        &self,
        key: &ThreadKey,
        action_id: &str,
        text: &str,
        client_message_id: &str,
    ) -> RpcOutcome {
        self.start_turn_with(
            key,
            action_id,
            text,
            client_message_id,
            false,
            None,
            Default::default(),
            None,
            None,
            None,
        )
        .await
    }

    /// **兼容发送变体（#172/T8）**：本 build 的写能力**未取证**时，用户在设置页显式
    /// 开启「兼容发送（实验）」后，允许走**同一条 start_turn 路径**尝试写出
    /// （wire 形态逐字不变——只放开能力门，不改协议）。
    ///
    /// 为什么放在 adapter 而不是调用方：`start_turn` 的能力门是「这个 build 能不能写」
    /// 的**最后一道**防线，绕过它就等于在未验证 build 上盲发。放行许可只能来自
    /// **同一个**设置键 + 同一个 build 证据判据（remote 层与派发层共用）。
    pub async fn start_turn_compat(
        &self,
        key: &ThreadKey,
        action_id: &str,
        text: &str,
        client_message_id: &str,
    ) -> RpcOutcome {
        self.start_turn_with(
            key,
            action_id,
            text,
            client_message_id,
            true,
            None,
            Default::default(),
            None,
            None,
            None,
        )
        .await
    }

    /// S3：带预算上界的 start_turn 变体（A 路派发缝消费）——RPC 等待取
    /// `min(缺省 RPC 超时, 截止)`，子步骤只用剩余预算（设计 §5.1）。
    pub async fn start_turn_bounded(
        &self,
        key: &ThreadKey,
        action_id: &str,
        text: &str,
        client_message_id: &str,
        deadline: Option<tokio::time::Instant>,
        pre_dispatch_turns: std::collections::HashSet<String>,
    ) -> RpcOutcome {
        self.start_turn_with(
            key,
            action_id,
            text,
            client_message_id,
            false,
            deadline,
            pre_dispatch_turns,
            None,
            None,
            None,
        )
        .await
    }

    /// G04：异步组答题专用——带**完整组写边界复核**的 start-turn。
    #[allow(clippy::too_many_arguments)]
    pub async fn start_turn_group_bounded(
        &self,
        key: &ThreadKey,
        action_id: &str,
        text: &str,
        client_message_id: &str,
        deadline: Option<tokio::time::Instant>,
        pre_dispatch_turns: std::collections::HashSet<String>,
        recheck: super::types::AsyncWriteRecheck,
    ) -> RpcOutcome {
        self.start_turn_with(
            key,
            action_id,
            text,
            client_message_id,
            false,
            deadline,
            pre_dispatch_turns,
            Some(recheck),
            None,
            None,
        )
        .await
    }

    /// S3：[`start_turn_bounded`](Self::start_turn_bounded) 的兼容发送变体。
    pub async fn start_turn_compat_bounded(
        &self,
        key: &ThreadKey,
        action_id: &str,
        text: &str,
        client_message_id: &str,
        deadline: Option<tokio::time::Instant>,
        pre_dispatch_turns: std::collections::HashSet<String>,
    ) -> RpcOutcome {
        self.start_turn_with(
            key,
            action_id,
            text,
            client_message_id,
            true,
            deadline,
            pre_dispatch_turns,
            None,
            None,
            None,
        )
        .await
    }

    /// start turn 主体（`compat` = 兼容发送许可；false = 既有语义逐字不变）。
    /// S3：`deadline` = 本动作的后台收尾预算（RPC 等待只用剩余预算，可能已写出时
    /// 上层按「待确认」收尾——绝不因预算记 NotSent）。超参上限是**刻意**豁免
    ///（与 upsert_ok_conn 同理：形参按语义成列，不为省参数打乱列序引入错位风险）。
    /// Task5：`write_context.interaction_hook` = 租约 keepalive 钩子（crate 内带
    /// 租约伴随路径直呼本主体传入；经 dispatch 的 prior_recheck 包装进入
    /// RpcRequest/FrameCmd 钩子链，持有到帧离开 writer；缺省 None 与升级前逐字
    /// 一致）。Task7：`write_context.admission` = 调度准入标记（经 dispatch →
    /// crate 内 request_with_admission 随帧进 writer）。
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn start_turn_with(
        &self,
        key: &ThreadKey,
        action_id: &str,
        text: &str,
        client_message_id: &str,
        compat: bool,
        deadline: Option<tokio::time::Instant>,
        pre_dispatch_turns: std::collections::HashSet<String>,
        async_write_recheck: Option<super::types::AsyncWriteRecheck>,
        source_generation: Option<u64>,
        write_context: Option<super::types::FrameWriteContext>,
    ) -> RpcOutcome {
        let write_generation =
            source_generation.unwrap_or_else(|| self.inner.remote_write_generation.capture());
        let envelope_id = super::types::new_uuid();
        // C03：构帧前零写守卫——本函数早退（能力门/owner 失活）均发生在 FrameCmd
        // 生成之前；显式封精确原因，future 被外层 wrap 丢弃时由守卫兜底。
        let relay_write_boundary = write_context
            .as_ref()
            .and_then(|context| context.relay_write_boundary.clone());
        let mut pre_frame_guard = super::types::PreFrameZeroWriteGuard::new(
            relay_write_boundary.clone(),
            super::types::PRE_FRAME_ZERO_WRITE_REASON,
        );
        // R3：能力读当前连接的动态 profile（无连接/未知 build → closed → 拒）
        // #172/T8：兼容发送许可只放开「写能力未取证」这一档；**已验证 build 的行为
        // 完全不变**（它的 caps.send 本来就是 true，根本进不到这个分支）。
        // G01：自动适配关闭时建连可能装入 compat_readonly（send=false），随后
        // 开启适配并匹配契约——实际派发必须与投影/发送门同源放行，不能被旧连接
        // 的 send 位永久卡死；关闭/断链/换目标时 `send_gate_static` 仍会拒绝。
        let send_gate_ok = self.send_gate_static().is_ok();
        if !self.current_caps().send && !compat && !send_gate_ok {
            seal_pre_frame(relay_write_boundary.as_ref(), "capability_unavailable");
            return not_sent(&envelope_id, "capability_unavailable");
        }
        let compat = compat || (!self.current_caps().send && send_gate_ok);
        let (lease, validity) = {
            let owners = self.inner.owners.lock().await;
            match current_lease(&owners, key) {
                Some(l) => {
                    let v = owners.validity(&l);
                    (l, v)
                }
                None => {
                    seal_pre_frame(relay_write_boundary.as_ref(), "stale_context");
                    return not_sent(&envelope_id, "stale_context");
                }
            }
        };
        let params = json!({
            "conversationId": key.thread_id,
            "turnStart": {
                "request": {
                    "threadId": key.thread_id,
                    "input": [{ "type": "text", "text": text, "text_elements": [] }],
                    "clientUserMessageId": client_message_id,
                },
                "context": {},
            }
        });
        // 版本不在此解析：dispatch 统一按方法表查（无连接 → disconnected，
        // 方法缺失 → unsupported_method，均为零投递）。
        let dispatch_fut = self.dispatch(
            "thread-follower-start-turn",
            None,
            params,
            lease,
            validity,
            Some(action_id),
            deadline,
            compat,
            pre_dispatch_turns,
            write_context,
            async_write_recheck,
            // P1：随迟到槽位冻结本次 wire 文本（迟到回执弱证据核对的比对源）
            Some(text.to_string()),
            write_generation,
        );
        // 交棒给 dispatch 层守卫（其首次 poll 即建立）——此后由下层负责。
        pre_frame_guard.disarm();
        dispatch_fut.await
    }

    /// 打断桌面当前回合（`thread-follower-interrupt-turn` v4，2026-10-21 新增）。
    ///
    /// 协议契约（由 Desktop 打包产物静态取证：`app.asar` 方法表 + handler + 打断
    /// 状态机）：
    /// - method `thread-follower-interrupt-turn`，基值版本 **4**；
    /// - params `{conversationId, mode, expectedTurnId}`；`mode` 取 `user-stop`
    ///   （等价用户手动按 Stop）或 `system`；`expectedTurnId` 是**安全阀**——与
    ///   当前活动回合不一致时 Desktop 静默不动作（不误伤别的回合）；
    /// - 返回 `{interruptedTurnId, ok}`（`goalPauseError` 只在 mode=user-stop 且
    ///   goal 暂停失败时出现，且仍带 interruptedTurnId）。
    ///
    /// 版本纪律：Desktop 侧版本协商对「params 缺 `expectedTurnId` 的 interrupt」
    /// 期望版本 **3**、带上则期望基值 **4**。本实现**始终带上 expectedTurnId**
    /// （缺省由调用方给出在册屏障绑定的 turnId），故固定走基值 4。
    ///
    /// **安全阀硬门（2026-10-22 复审 P1-1）**：`expected_turn_id == None` →
    /// `not_sent("expected_turn_missing")`，**零 IPC 写入**。缺该参数的 interrupt
    /// Desktop 照收不误（期望版本还会回落 3），等于无阀打断当前活动回合——含用户
    /// 在桌面手开的、与队列无关的回合。阀值必须由调用方（端点）取到：请求显式
    /// 携带，或从在册原生屏障绑定 turnId 读出；两路都取不到就拒发，不做回退。
    ///
    /// 打断后 Desktop 把该回合 status 置 `interrupted`——镜像终态门已认该状态
    /// （`mirror.rs turn_is_terminal`），屏障随之释放、队列接力下一条。
    /// T06：打断当前是否允许（逐操作策略）。**实际语义（2026-10-29 修正过时表述）**：
    /// 策略对 Interrupt **不以运行态/「有无活动回合」作门**（镜像运行态滞后于桌面
    /// 真实回合；spec §10）——门 = 证据（契约匹配/精确 shipped/真实成功）+ 自动适配
    /// 活门 + 目标在场；「有没有可打断的回合」由 `expectedTurnId` 安全阀承载
    /// （端点取不到阀值 → 409 拒发，adapter 对 None 阀值零 IPC 写入）。
    async fn interrupt_allowed(&self) -> bool {
        let queue_paused = false;
        // 无法从 key 侧取暂停事实时按 false（打断要求暂停**前置**建立，不是入参）。
        self.compute_operations_for_key_unknown_pause(queue_paused)
            .allows(CodexOperation::Interrupt)
    }

    /// 无 key 视角的策略求值（打断门）：运行态取任一在场镜像的预览（同源事实）。
    fn compute_operations_for_key_unknown_pause(&self, queue_paused: bool) -> EffectiveOperations {
        let preview = self.inner.mirrors.try_lock().ok().and_then(|mirrors| {
            mirrors
                .values()
                .next()
                .map(|mirror| mirror.operation_preview())
        });
        match preview {
            Some((runtime_status, has_pending)) => {
                self.compute_operations(runtime_status, has_pending, queue_paused)
            }
            None => self.compute_operations("unknown".to_string(), false, queue_paused),
        }
    }

    /// R01：打断的写前资格复核（同一资格闸/同一事实；返回 Some = 零指令）。
    fn interrupt_verdict(&self, key: &ThreadKey, expected_turn_id: &str) -> Option<String> {
        let _gate = self
            .inner
            .interaction_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let facts = self
            .inner
            .interaction_facts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .cloned();
        // 无镜像事实（尚未投影/单测直连）→ 交回既有门（证据 + expectedTurnId）。
        let facts = facts?;
        if facts.stale {
            return Some("stale_context".into());
        }
        let Some(status) = facts
            .operations
            .get(super::capability::CodexOperation::Interrupt)
        else {
            return Some("operation_not_implemented".into());
        };
        if !status.allowed {
            return Some(
                status
                    .reason_code
                    .clone()
                    .unwrap_or_else(|| "capability_unavailable".into()),
            );
        }
        if let Some(active) = facts.active_turn_id.as_deref() {
            if active != expected_turn_id {
                return Some("stale_context".into());
            }
        }
        None
    }

    pub async fn interrupt_turn(
        &self,
        key: &ThreadKey,
        expected_turn_id: Option<&str>,
    ) -> RpcOutcome {
        self.interrupt_turn_bounded(key, expected_turn_id, super::budget::Deadline::none(), None)
            .await
    }

    /// R13：带前台预算的打断（零预算 = **零帧**；临近到期同样不写）。
    pub async fn interrupt_turn_bounded(
        &self,
        key: &ThreadKey,
        expected_turn_id: Option<&str>,
        deadline: super::budget::Deadline,
        device_id: Option<&str>,
    ) -> RpcOutcome {
        let write_generation = self.inner.remote_write_generation.capture();
        let envelope_id = super::types::new_uuid();
        if deadline.is_expired() {
            return not_sent(&envelope_id, "front_budget_exhausted");
        }
        // T06：打断能力改由**逐操作策略**判定（契约匹配/精确 shipped/真实成功），
        // 不再只看静态 `caps.interrupt`——未知 build 的已匹配 v4 契约可以定向打断。
        // 求值只读内存事实；不重置任何预算。
        if !self.interrupt_allowed().await {
            return not_sent(&envelope_id, "capability_unavailable");
        }
        // 安全阀硬门（复审 P1-1）：无阀值一律拒发、零 IPC 写入（理由见函数注释）。
        let Some(expected_turn_id) = expected_turn_id else {
            return not_sent(&envelope_id, "expected_turn_missing");
        };
        // R01：最终资格复核（目标仍在 + 逐操作允许）——不满足零指令。
        if let Some(reason) = self.interrupt_verdict(key, expected_turn_id) {
            return not_sent(&envelope_id, &reason);
        }
        let (lease, validity) = {
            let owners = self.inner.owners.lock().await;
            match current_lease(&owners, key) {
                Some(l) => {
                    let v = owners.validity(&l);
                    (l, v)
                }
                None => return not_sent(&envelope_id, "stale_context"),
            }
        };
        let version = {
            let conn = self.inner.conn.lock().await;
            match conn
                .as_ref()
                .map(|c| c.version_of("thread-follower-interrupt-turn"))
            {
                Some(Ok(v)) => v,
                _ => return not_sent(&envelope_id, "disconnected"),
            }
        };
        let params = json!({
            "conversationId": key.thread_id,
            "mode": "user-stop",
            "expectedTurnId": expected_turn_id,
        });
        // H02：interrupt 无账本 claim，改用**写边界短命许可**（writer 在 write_all
        // 前调用本闭包；资格先失效 → 零首次写出）。
        let recheck_adapter = self.clone();
        let recheck_key = key.clone();
        let recheck_expected = expected_turn_id.to_string();
        let recheck_device = device_id.map(str::to_string);
        let recheck: super::types::InteractionRecheck = std::sync::Arc::new(move || {
            // 测试缝（生产直通）：停在 writer 写边界前，便于窗口内变更事实。
            recheck_adapter.run_interaction_recheck_gate();
            // H02：短命许可**携设备**——撤设备后即使镜像不变也必须零帧。
            if let Some(device_id) = recheck_device.as_deref() {
                let ok = recheck_adapter.device_is_valid(device_id);
                eprintln!("[h02dbg] interrupt device={device_id} ok={ok}");
                if !ok {
                    return Some("device_revoked".into());
                }
            }
            recheck_adapter.interrupt_verdict(&recheck_key, &recheck_expected)
        });
        self.dispatch(
            "thread-follower-interrupt-turn",
            Some(version),
            params,
            lease,
            validity,
            // 打断不进动作账本：不预留迟到槽位（打断回执超时按既有 Unknown 语义）
            None,
            // N03：打断同样携首次写出截止（writer 到点零帧）。
            deadline.instant(),
            false,
            Default::default(),
            // H02：写边界短命许可随私有载体传递（无调度准入伴随——打断无优先意图）。
            Some(super::types::FrameWriteContext {
                interaction_hook: Some(recheck),
                admission: None,
                auto_relay_write_plan: None,
                relay_write_boundary: None,
                first_write_deadline: None,
            }),
            None,
            None,
            write_generation,
        )
        .await
    }

    /// Windows ordinary-only Stop: claim is provided by the durable attempt store.
    /// It has no fallback and never acquires another owner or reconnects here.
    #[cfg(all(windows, feature = "codex-ordinary-native"))]
    pub(crate) async fn interrupt_windows_stop_claimed(
        &self,
        key: &ThreadKey,
        expected_turn_id: &str,
        route: crate::database::dao::codex_windows_stop_attempt::EvidenceRoute,
        deadline: std::time::Instant,
        boundary: Arc<crate::database::dao::codex_windows_stop_attempt::WriteBoundary>,
        device_gate: StopWriteDeviceGate,
    ) -> RpcOutcome {
        let envelope = super::types::new_uuid();
        if std::time::Instant::now() >= deadline {
            return not_sent(&envelope, "front_budget_exhausted");
        }
        if !self
            .stop_ipc_facts(key)
            .is_ok_and(|facts| facts.matches_claimed_stop(&route, expected_turn_id))
        {
            return not_sent(&envelope, "stop_target_unverified");
        }
        let (lease, validity) = {
            let owners = self.inner.owners.lock().await;
            match current_lease(&owners, key) {
                Some(lease) => {
                    let valid = owners.validity(&lease);
                    (lease, valid)
                }
                None => return not_sent(&envelope, "stop_target_unverified"),
            }
        };
        let Some(conn) = self.inner.conn.lock().await.clone() else {
            return not_sent(&envelope, "disconnected");
        };
        let Ok(version) = conn.version_of("thread-follower-interrupt-turn") else {
            return not_sent(&envelope, "capability_unavailable");
        };
        let first_poll = StopFirstPoll {
            adapter: self.clone(),
            key: key.clone(),
            turn: expected_turn_id.into(),
            route,
            deadline,
            boundary,
            device_gate,
            entered: None,
        };
        conn.request_windows_stop_claimed(
            RpcRequest {
                method: "thread-follower-interrupt-turn".into(),
                params: json!({
                    "conversationId": key.thread_id,
                    "mode": "user-stop",
                    "expectedTurnId": expected_turn_id,
                }),
                version: Some(version),
                target: Some(lease),
                mutating: true,
                validity: Some(validity),
                source_client_id: None,
                timeout_ms: None,
                action_id: None,
                compat_licensed: false,
                deadline: Some(tokio::time::Instant::from_std(deadline)),
                pre_dispatch_turns: Default::default(),
                interaction_recheck: None,
                async_write_recheck: None,
                wire_text: None,
            },
            first_poll,
        )
        .await
    }

    /// 审批/作答。requestKey/contextToken 回显校验；服务端保存的 pending 上下文是
    /// 唯一事实源（远端不上送 owner/permissions/raw method）。
    /// 2026-10-17 复审 C3：拆锁后的最终复核携带**完整上下文代际**——阶段 1 记录镜像
    /// 绑定的 owner lease；阶段 3 的现行 lease 必须与其同代（client/epoch/generation
    /// 全同），并在 owners 复核后以短锁重验镜像非 stale 且 token 仍有效（卡内容/存在
    /// 未变）。两阶段间 owner 换代/参数变化 → 旧载荷零写入（stale_context）。
    pub async fn respond(
        &self,
        key: &ThreadKey,
        request_key: &str,
        context_token: &str,
        action: PendingAction,
        action_id: &str,
    ) -> RpcOutcome {
        self.respond_bounded(
            key,
            request_key,
            context_token,
            action,
            action_id,
            super::budget::Deadline::none(),
        )
        .await
    }

    /// T07：**异步 Question 的空闲正式答题**——构造官方信封并经 start-turn 一次
    /// 提交（独立动作，绝不借普通消息 FIFO／steer）。
    ///
    /// 准入（全部在写出前再次复核）：
    /// * 该题在**当前投影**里存在、`contextToken` 一致、状态 = Pending/可提交；
    /// * 答案 ≤ 10_000 字符、最终信封 ≤ 64 KiB（超限明确零投递）；
    /// * 写前状态复核：仍 idle、无原生阻塞请求、投影不 stale（变 busy → NotSent，
    ///   保稿且不退回 FIFO、不自动重发）；
    /// * `bypass_paused_queue` 只影响路由层的一次性 grant（这里不自动清暂停）。
    pub async fn answer_async(
        &self,
        key: &ThreadKey,
        action_id: &str,
        command: &super::async_question::AsyncAnswerCommand,
        client_message_id: &str,
        bypass_paused_queue: bool,
        deadline: super::budget::Deadline,
    ) -> RpcOutcome {
        self.answer_async_ordinary(
            key,
            action_id,
            command,
            client_message_id,
            deadline,
            AnswerDispatchContext {
                route: AsyncAnswerRoute::IdleStart,
                bypass_paused_queue,
                write_context: None,
            },
        )
        .await
    }

    /// Task5：答题派发的带钩子伴随方法（crate 内）——业务主体与
    /// [`Self::answer_async`] 逐字一致，仅把租约 keepalive 钩子随
    /// interaction_recheck 链带进 RpcRequest/FrameCmd（真实答题 Frame 未离开
    /// writer 前串行租约不释放）。**仅延长生命周期**：单题/组题判定、
    /// AsyncWriteRecheck、首次写权 claim、回答信封、B1.3 事实与暂停归属全部不变。
    pub(crate) async fn answer_async_ordinary(
        &self,
        key: &ThreadKey,
        action_id: &str,
        command: &super::async_question::AsyncAnswerCommand,
        client_message_id: &str,
        deadline: super::budget::Deadline,
        context: AnswerDispatchContext,
    ) -> RpcOutcome {
        let write_generation = self.inner.remote_write_generation.capture();
        let envelope_id = super::types::new_uuid();
        if deadline.is_expired() {
            return not_sent(&envelope_id, "front_budget_exhausted");
        }
        if command.answer.chars().count() > super::async_question::MAX_ANSWER_CHARS {
            return not_sent(&envelope_id, "answer_too_long");
        }
        let Some((item_id, index)) =
            super::async_question::parse_question_key(&command.question_key)
        else {
            return not_sent(&envelope_id, "invalid_id");
        };
        // 投影是唯一事实源：题目存在性、token 绑定、生命周期状态都在这里复核。
        let projection = self.projection(key).await;
        if projection.stale {
            return not_sent(&envelope_id, "stale_context");
        }
        let terminal = |state: super::async_question::InteractionState| {
            matches!(
                state,
                super::async_question::InteractionState::Answered
                    | super::async_question::InteractionState::Ended
                    | super::async_question::InteractionState::Cancelled
                    | super::async_question::InteractionState::Rejected
            )
        };
        let is_group = !command.answers.is_empty();
        // B05：组答题必须**整组同源**、整组成员齐全、一次信封；单题路径保持原状。
        let (group, paused_only) = if is_group {
            let mut entries = Vec::with_capacity(command.answers.len());
            let mut keys = std::collections::BTreeSet::new();
            for answer in &command.answers {
                if !keys.insert(answer.question_key.clone()) {
                    return not_sent(&envelope_id, "answers_mismatch");
                }
                let Some(question) = projection
                    .async_questions
                    .iter()
                    .find(|question| question.question_key == answer.question_key)
                else {
                    return not_sent(&envelope_id, "stale_context");
                };
                let expected_token = if answer.context_token.is_empty() {
                    command.context_token.as_str()
                } else {
                    answer.context_token.as_str()
                };
                if question.context_token != expected_token {
                    return not_sent(&envelope_id, "stale_context");
                }
                if terminal(question.state) {
                    return not_sent(&envelope_id, "question_already_answered");
                }
                entries.push((question, answer.answer.clone()));
            }
            let Some((first, _)) = entries.first() else {
                return not_sent(&envelope_id, "answers_mismatch");
            };
            let source = (first.source_turn_id.clone(), first.source_item_id.clone());
            let group_all: Vec<_> = projection
                .async_questions
                .iter()
                .filter(|question| {
                    question.source_turn_id == source.0 && question.source_item_id == source.1
                })
                .collect();
            // G08：别端已答必须在用户显式复核集合里；剩余集合必须精确等于
            // “整组 − 已确认已答”，不能少答、不能跨组替换、不能重答已答。
            let ack: std::collections::BTreeSet<String> = command
                .acknowledged_answered
                .iter()
                .map(|key| key.trim().to_string())
                .filter(|key| !key.is_empty())
                .collect();
            let answered_keys: std::collections::BTreeSet<String> = group_all
                .iter()
                .filter(|question| {
                    question.state == super::async_question::InteractionState::Answered
                })
                .map(|question| question.question_key.clone())
                .collect();
            if !answered_keys.is_subset(&ack) {
                return not_sent(&envelope_id, "question_already_answered");
            }
            if group_all.iter().any(|question| {
                terminal(question.state)
                    && question.state != super::async_question::InteractionState::Answered
            }) {
                return not_sent(&envelope_id, "not_actionable");
            }
            let live_keys: std::collections::BTreeSet<String> = group_all
                .iter()
                .filter(|question| {
                    question.state != super::async_question::InteractionState::Answered
                })
                .map(|question| question.question_key.clone())
                .collect();
            if live_keys != keys {
                return not_sent(&envelope_id, "answers_mismatch");
            }
            let paused_only = context.bypass_paused_queue
                && entries.iter().all(|(question, _)| {
                    question.state == super::async_question::InteractionState::TemporarilyBlocked
                        && question.disabled_reason_code.as_deref()
                            == Some("operation_queue_paused")
                });
            if entries
                .iter()
                .any(|(question, _)| !question.actionable && !paused_only)
            {
                let reason = entries
                    .iter()
                    .find(|(question, _)| !question.actionable && !paused_only)
                    .and_then(|(question, _)| question.disabled_reason_code.as_deref())
                    .unwrap_or("not_actionable");
                return not_sent(&envelope_id, reason);
            }
            (entries, paused_only)
        } else {
            let Some(question) = projection
                .async_questions
                .iter()
                .find(|question| question.question_key == command.question_key)
            else {
                return not_sent(&envelope_id, "stale_context");
            };
            if question.context_token != command.context_token {
                return not_sent(&envelope_id, "stale_context");
            }
            if terminal(question.state) {
                return not_sent(&envelope_id, "not_actionable");
            }
            let paused_only = context.bypass_paused_queue
                && question.state == super::async_question::InteractionState::TemporarilyBlocked
                && question.disabled_reason_code.as_deref() == Some("operation_queue_paused");
            if !question.actionable && !paused_only {
                return not_sent(
                    &envelope_id,
                    question
                        .disabled_reason_code
                        .as_deref()
                        .unwrap_or("not_actionable"),
                );
            }
            (vec![(question, command.answer.clone())], paused_only)
        };
        let _ = paused_only;
        let envelope = if is_group {
            let parts: Vec<(String, u32, String, String)> = group
                .iter()
                .map(|(question, answer)| {
                    let (item, index) =
                        super::async_question::parse_question_key(&question.question_key)
                            .unwrap_or((question.source_item_id.clone(), question.question_index));
                    (item, index, question.title.clone(), answer.clone())
                })
                .collect();
            super::async_question::compose_async_answers(&parts)
        } else {
            super::async_question::compose_async_answer(
                &item_id,
                index,
                &group[0].0.title,
                &group[0].1,
            )
        };
        if envelope.len() > super::async_question::MAX_ENVELOPE_BYTES {
            return not_sent(&envelope_id, "answer_too_large");
        }
        // 写前只复核冻结路径，不因等待期间的状态翻转自动改发另一种 RPC。
        let route = context.route;
        let pre_write = self.projection(key).await;
        if pre_write.stale
            || !pre_write.pending.is_empty()
            || !route.runtime_matches(&pre_write.runtime_status)
        {
            return not_sent(&envelope_id, "busy_before_write");
        }
        let expected: Vec<(String, String)> = group
            .iter()
            .map(|(question, _)| {
                (
                    question.question_key.clone(),
                    question.context_token.clone(),
                )
            })
            .collect();
        let expected_keys: std::collections::BTreeSet<String> =
            expected.iter().map(|(key, _)| key.clone()).collect();
        let source = (
            group[0].0.source_turn_id.clone(),
            group[0].0.source_item_id.clone(),
        );
        if !self.bind_group_action(
            action_id,
            &source.0,
            &source.1,
            expected.clone(),
            route,
            is_group,
        ) {
            return not_sent(&envelope_id, "stale_context");
        }
        let recheck_adapter = self.clone();
        let recheck_key = key.clone();
        let recheck: super::types::AsyncWriteRecheck = std::sync::Arc::new(move || {
            let adapter = recheck_adapter.clone();
            let key = recheck_key.clone();
            let expected = expected.clone();
            let expected_keys = expected_keys.clone();
            let source = source.clone();
            Box::pin(async move {
                let projection = adapter.projection(&key).await;
                if projection.stale
                    || !projection.pending.is_empty()
                    || !route.runtime_matches(&projection.runtime_status)
                {
                    return Some("busy_before_write".to_string());
                }
                for (question_key, token) in &expected {
                    let Some(question) = projection
                        .async_questions
                        .iter()
                        .find(|question| question.question_key == *question_key)
                    else {
                        return Some("stale_context".to_string());
                    };
                    if question.context_token != *token
                        || question.source_turn_id != source.0
                        || question.source_item_id != source.1
                        || matches!(
                            question.state,
                            super::async_question::InteractionState::Answered
                                | super::async_question::InteractionState::Ended
                                | super::async_question::InteractionState::Cancelled
                                | super::async_question::InteractionState::Rejected
                        )
                    {
                        return Some("question_already_answered".to_string());
                    }
                }
                if is_group {
                    let live_keys: std::collections::BTreeSet<String> = projection
                        .async_questions
                        .iter()
                        .filter(|question| {
                            question.source_turn_id == source.0
                                && question.source_item_id == source.1
                                && !matches!(
                                    question.state,
                                    super::async_question::InteractionState::Answered
                                        | super::async_question::InteractionState::Ended
                                        | super::async_question::InteractionState::Cancelled
                                        | super::async_question::InteractionState::Rejected
                                )
                        })
                        .map(|question| question.question_key.clone())
                        .collect();
                    if live_keys != expected_keys {
                        return Some("answers_mismatch".to_string());
                    }
                }
                None
            })
        });
        let outcome = match route {
            AsyncAnswerRoute::IdleStart => {
                self.start_turn_with(
                    key,
                    action_id,
                    &envelope,
                    client_message_id,
                    false,
                    deadline.instant(),
                    Default::default(),
                    is_group.then_some(recheck),
                    Some(write_generation),
                    context.write_context.clone(),
                )
                .await
            }
            AsyncAnswerRoute::ActiveSteer => {
                let (lease, validity) = {
                    let owners = self.inner.owners.lock().await;
                    let Some(lease) = current_lease(&owners, key) else {
                        return not_sent(&envelope_id, "stale_context");
                    };
                    let validity = owners.validity(&lease);
                    (lease, validity)
                };
                let (cwd, workspace_roots) = {
                    let mirrors = self.inner.mirrors.lock().await;
                    let Some(state) = mirrors.get(key).and_then(ThreadMirror::raw_state) else {
                        return not_sent(&envelope_id, "stale_context");
                    };
                    let Some(cwd) = state
                        .get("cwd")
                        .and_then(Value::as_str)
                        .filter(|cwd| !cwd.is_empty())
                    else {
                        return not_sent(&envelope_id, "stale_context");
                    };
                    (
                        cwd.to_string(),
                        state
                            .get("workspaceRoots")
                            .filter(|roots| roots.is_array())
                            .cloned()
                            .unwrap_or_else(|| json!([])),
                    )
                };
                let params = json!({
                    "conversationId": key.thread_id,
                    "input": [{"type":"text", "text":envelope, "text_elements":[]}],
                    "clientUserMessageId": client_message_id,
                    "attachments": [],
                    "restoreMessage": {
                        "id": client_message_id,
                        "text": envelope,
                        "cwd": cwd,
                        "createdAt": chrono::Utc::now().timestamp_millis(),
                        "context": {
                            "prompt": envelope,
                            "turnTrigger": "send_user_message_async_question",
                            "addedFiles": [], "fileAttachments": [], "imageAttachments": [],
                            "ideContext": null, "workspaceRoots": workspace_roots,
                        },
                        "responsesapiClientMetadata": {"source":"codex"},
                    },
                });
                let expected_owner = lease.client_id.clone();
                let mut out = self
                    .dispatch(
                        "thread-follower-steer-turn",
                        None,
                        params,
                        lease,
                        validity,
                        Some(action_id),
                        deadline.instant(),
                        false,
                        Default::default(),
                        context.write_context.clone(),
                        Some(recheck),
                        Some(envelope),
                        write_generation,
                    )
                    .await;
                if out.delivery == Delivery::Accepted {
                    if let Some(reason) = async_steer_ack_refusal(
                        out.result.as_ref(),
                        out.handled_by.as_deref(),
                        Some(&expected_owner),
                    ) {
                        out.delivery = Delivery::UnknownDelivery;
                        out.result = None;
                        out.reason_code = Some(reason.into());
                    }
                }
                out
            }
        };
        // 受理后核对：原题是否已由原会话正式答复派生为 Answered（更强证据）。
        outcome
    }

    /// T04：某原生请求的解决证据（响应条目优先于单纯消失；只读镜像，不写）。
    pub async fn native_request_resolution(
        &self,
        key: &ThreadKey,
        request_key: &str,
    ) -> super::pending::NativeResolution {
        self.native_request_resolution_since(key, request_key, None)
            .await
            .0
    }

    /// N02：带**效果基线**的原生解决证据——只有镜像在基线之后推进（或 owner
    /// 换代）时，完成条目才算本动作的效果；stale 镜像一律不提升成功。
    ///
    /// 返回 `(resolution, revision)`，调用方可以记录新的基线。
    pub async fn native_request_resolution_since(
        &self,
        key: &ThreadKey,
        request_key: &str,
        baseline_revision: Option<u64>,
    ) -> (super::pending::NativeResolution, u64) {
        let Ok(request_id) = super::pending::parse_request_key(request_key) else {
            return (super::pending::NativeResolution::Ended, 0);
        };
        let id_value = serde_json::to_value(&request_id).unwrap_or(serde_json::Value::Null);
        let mirrors = self.inner.mirrors.lock().await;
        let Some(mirror) = mirrors.get(key) else {
            return (super::pending::NativeResolution::Ended, 0);
        };
        let revision = mirror.revision().unwrap_or(0);
        if mirror.is_stale() {
            return (super::pending::NativeResolution::Ended, revision);
        }
        if baseline_revision.is_some_and(|baseline| revision <= baseline) {
            // 没有比派发基线更新的事实 → 不能拿旧完成条目当本动作效果。
            return (super::pending::NativeResolution::Ended, revision);
        }
        let Some(raw) = mirror.raw_state() else {
            return (super::pending::NativeResolution::Ended, revision);
        };
        (
            super::pending::resolve_native_request(raw, &id_value, true),
            revision,
        )
    }

    /// T04：带**前台总预算**的原生响应（子步骤只用剩余预算；到点按"可能已写出"
    /// 收尾，绝不记 NotSent）。
    ///
    /// `deadline` 是调用方已经起算的绝对截止（点击起 30s）；本方法**不重置**它。
    pub async fn respond_bounded(
        &self,
        key: &ThreadKey,
        request_key: &str,
        context_token: &str,
        action: PendingAction,
        action_id: &str,
        deadline: super::budget::Deadline,
    ) -> RpcOutcome {
        let write_generation = self.inner.remote_write_generation.capture();
        let envelope_id = super::types::new_uuid();
        let caps = self.current_caps();
        if deadline.is_expired() {
            // 前台预算已耗尽：零派发（不是"已送达"）。
            return not_sent(&envelope_id, "front_budget_exhausted");
        }
        // A2.2/T8：放行门是 mutation 资格面——直读事实源（不用展示内存事实）。
        let queue_paused = self.queue_paused_authoritative(key);
        // T04：放行门用的逐操作策略在**镜像锁外**求值（只读同一份事实；避免在
        // 持锁路径里再取 profile/settings 锁）。
        let operations = self.compute_operations_for(key, queue_paused).await;
        let inflight_key = (key.thread_id.clone(), request_key.to_string());
        // 阶段 1（R5 短锁：只持 mirrors）：stale 门（R4.1）+ 全部 mirror 读 + 镜像
        // 绑定的 owner lease（C3 同代复核锚）
        let policy = self.approval_policy();
        let snap = {
            let mirrors = self.inner.mirrors.lock().await;
            let Some(mirror) = mirrors.get(key) else {
                return not_sent(&envelope_id, "stale_context");
            };
            if mirror.is_stale() {
                return not_sent(&envelope_id, "stale_context");
            }
            RespondSnapshot::collect(
                mirror,
                caps,
                &policy,
                &operations,
                request_key,
                context_token,
            )
        };
        // 阶段 2（R5 短锁：只持 inflight）：清理已消失/换 token 的 Blocked + 抢占提交权
        // Source/live（修复合同 §2）：变更前同步失效 Claims adapter 层，变更与
        // 完整占位集合提交同在原 inflight 锁内完成（期间无 await）。
        let claims_update = self.begin_claims_adapter_layer(&key.thread_id);
        {
            let mut inflight = self.inner.inflight.lock().await;
            let live: std::collections::HashMap<&str, &str> = snap
                .live_pendings
                .iter()
                .map(|(rk, tk)| (rk.as_str(), tk.as_str()))
                .collect();
            inflight.retain(|(tid, rk), entry| {
                !(tid == &key.thread_id
                    && entry.state == InflightState::BlockedUnknown
                    && match live.get(rk.as_str()) {
                        // pending 消失 → 屏障解除
                        None => true,
                        // 重现但换 token（新世界）→ 旧 Unknown 不挡新卡
                        Some(cur) => Some(*cur) != entry.token.as_deref(),
                    })
            });
            if inflight.contains_key(&inflight_key) {
                self.submit_adapter_claims_locked(claims_update, Err(LiveRefusal::Unknown));
                return not_sent(&envelope_id, "pending_submit_in_progress");
            }
            inflight.insert(
                inflight_key.clone(),
                InflightEntry {
                    state: InflightState::Dispatching,
                    token: None,
                },
            );
            let claims = Self::collect_adapter_claims(&inflight, &key.thread_id);
            self.submit_adapter_claims_locked(claims_update, Ok(claims));
        }
        // 校验 + wire 组装（不持任何锁；失败必须退掉提交权）。
        // C3 同代复核锚在 snap 被消耗前取出
        let mirror_lease = snap.mirror_lease.clone();
        let prepared = match snap.into_prepared(key, request_key, context_token, &action) {
            Ok(p) => p,
            Err(reason) => {
                let update = self.begin_claims_adapter_layer(&key.thread_id);
                let mut inflight = self.inner.inflight.lock().await;
                inflight.remove(&inflight_key);
                let claims = Self::collect_adapter_claims(&inflight, &key.thread_id);
                self.submit_adapter_claims_locked(update, Ok(claims));
                drop(inflight);
                return not_sent(&envelope_id, &reason);
            }
        };
        // C3 测试缝：阶段 1/2 与阶段 3 之间可注入等待（生产恒直通）
        //（先绑定 clone 再判——if let 暂存的 MutexGuard 会跨 await，破坏 Send）
        let gate = self
            .inner
            .interphase_gate
            .lock()
            .expect("gate lock")
            .clone();
        if let Some(gate) = gate {
            gate.notified().await;
        }
        // 阶段 3（R5 短锁：只持 owners）：lease 最后复核（响应前读到的过期 lease 不算
        // 授权）+ C3 同代复核——现行 lease 必须就是阶段 1 镜像所绑定的那一代
        let lease_valid = {
            let owners = self.inner.owners.lock().await;
            match current_lease(&owners, key) {
                Some(l) if Some(&l) == mirror_lease.as_ref() => {
                    let v = owners.validity(&l);
                    Some((l, v))
                }
                // 无 lease / 已换代（阶段 1 之后 owner 失效或被接管）：旧载荷零写入
                _ => None,
            }
        };
        let (lease, validity) = match lease_valid {
            Some(v) => v,
            None => {
                let update = self.begin_claims_adapter_layer(&key.thread_id);
                let mut inflight = self.inner.inflight.lock().await;
                inflight.remove(&inflight_key);
                let claims = Self::collect_adapter_claims(&inflight, &key.thread_id);
                self.submit_adapter_claims_locked(update, Ok(claims));
                drop(inflight);
                return not_sent(&envelope_id, "stale_context");
            }
        };
        // 阶段 3.5（C3 短锁：只持 mirrors）：镜像复核——非 stale 且 token 仍绑定当前
        // 上下文（卡还在场、内容/方法未变；流式 revision 前进不影响同 token）
        let reverified = {
            let mirrors = self.inner.mirrors.lock().await;
            mirrors
                .get(key)
                .is_some_and(|m| !m.is_stale() && m.token_valid(request_key, context_token))
        };
        if !reverified {
            let update = self.begin_claims_adapter_layer(&key.thread_id);
            let mut inflight = self.inner.inflight.lock().await;
            inflight.remove(&inflight_key);
            let claims = Self::collect_adapter_claims(&inflight, &key.thread_id);
            self.submit_adapter_claims_locked(update, Ok(claims));
            drop(inflight);
            return not_sent(&envelope_id, "stale_context");
        }
        let outcome = self
            .dispatch(
                prepared.method,
                None,
                prepared.params,
                lease,
                validity,
                // S3：审批 mutation 绑定动作 id（迟到回执经槽位 + 对账兜底归原动作）
                Some(action_id),
                // T04：前台绝对截止向下传递（连接层取 min(缺省 RPC 超时, 截止)）。
                deadline.instant(),
                false,
                // 终审 F10：审批路径无写前镜像快照点——空集 = 「快照缺失」语义
                //（validate 对空集退化为纯身份等待，不误判 stale_turn_echo）
                Default::default(),
                // 审批/问答有账本 claim，不再叠加无账本复核。
                None,
                None,
                None,
                write_generation,
            )
            .await;
        // T04：Accepted 之后按**更强证据**复核解决状态——响应条目
        // `userInputResponse.completed` 优先；只有请求消失而原因不明时才写
        // "请求已结束"（绝不因"不在 requests 里"就猜已答）。
        let mut outcome = outcome;
        if outcome.delivery == Delivery::Accepted && matches!(action, PendingAction::Answer(_)) {
            outcome.reason_code = match self.native_request_resolution(key, request_key).await {
                super::pending::NativeResolution::Answered => None,
                super::pending::NativeResolution::Ended => Some("request_ended".to_string()),
                super::pending::NativeResolution::Pending => None,
            };
        }
        // R4.3 + C3：Accepted/Rejected/NotSent（保守零投递，可重试）释放提交权；
        // UnknownDelivery → 保留为 Blocked（记提交所用 token 分代，状态应用驱动清理）。
        // Source/live（修复合同 §2）：unknown 结算同步更新 Claims adapter 层
        //（变更与完整集合提交同在原 inflight 锁内完成）。
        {
            let update = self.begin_claims_adapter_layer(&key.thread_id);
            let mut inflight = self.inner.inflight.lock().await;
            if outcome.delivery == Delivery::UnknownDelivery {
                inflight.insert(
                    inflight_key,
                    InflightEntry {
                        state: InflightState::BlockedUnknown,
                        token: Some(context_token.to_string()),
                    },
                );
            } else {
                inflight.remove(&inflight_key);
            }
            let claims = Self::collect_adapter_claims(&inflight, &key.thread_id);
            self.submit_adapter_claims_locked(update, Ok(claims));
        }
        outcome
    }

    /// 统一派发：mutating RPC（未知结果绝不自动重试——connection 语义保证）。
    ///
    /// **版本号唯一来源 = profile 方法表**：这里按方法名查表（`version_of`），任何调用
    /// 点都不得自带版本——组装侧硬编码会绕过单一真相源。方法不在表里 = **明确方法
    /// 缺失** → `NotSent`（零投递），绝不用猜测版本瞎发；**新增方法必须先有真机证据
    /// 才能进表**（`profile::method_table` 注释）。
    /// S3：`action_id`（mutation 迟到槽位归属）/ `deadline`（统一预算的等待上界——
    /// 连接层取 min(缺省 RPC 超时, 截止)）。
    #[allow(clippy::too_many_arguments)]
    async fn dispatch(
        &self,
        method: &str,
        version: Option<u32>,
        params: Value,
        target: OwnerLease,
        validity: tokio::sync::watch::Receiver<bool>,
        action_id: Option<&str>,
        deadline: Option<tokio::time::Instant>,
        compat_attempt: bool,
        pre_dispatch_turns: std::collections::HashSet<String>,
        // Task7：私有 Frame 写出伴随（原 interaction_recheck 参数位）——interaction
        // 钩子沿原链合成；admission 随帧进 writer（预 claim 点 try_admit、Claimed
        // 臂 mark_claimed），经 crate 内 request_with_admission 传递，public
        // `RpcRequest`/`request` 面不扩。
        write_context: Option<super::types::FrameWriteContext>,
        async_write_recheck: Option<super::types::AsyncWriteRecheck>,
        // P1（2026-10-30）：本次写出的已组装文本（仅 start-turn 携带；随迟到槽位
        // 冻结，供迟到回执的正文 hash 弱证据核对）。
        wire_text: Option<String>,
        write_generation: u64,
    ) -> RpcOutcome {
        let envelope_id = super::types::new_uuid();
        // C03：构帧前零写守卫（本函数任何早退都发生在 FrameCmd 生成之前——writer
        // 的封口点触达不到这张本次派发新建的边界）。future 被外层 wrap 丢弃时
        // 由守卫兜底封存；各显式否决臂先封精确原因（first-decision-wins）。
        let relay_write_boundary = write_context
            .as_ref()
            .and_then(|context| context.relay_write_boundary.clone());
        let mut pre_frame_guard = super::types::PreFrameZeroWriteGuard::new(
            relay_write_boundary.clone(),
            super::types::PRE_FRAME_ZERO_WRITE_REASON,
        );
        if !self.inner.remote_write_generation.valid(write_generation) {
            seal_pre_frame(relay_write_boundary.as_ref(), "remote_stopped");
            return not_sent(&envelope_id, "remote_stopped");
        }
        let conn = self.inner.conn.lock().await.clone();
        let Some(conn) = conn else {
            seal_pre_frame(relay_write_boundary.as_ref(), "disconnected");
            return not_sent(&envelope_id, "disconnected");
        };
        // 方法缺失 = 明确协议错（unsupported_method）→ 零投递，保持既有 not_sent 语义；
        // 显式版本（interrupt 基值 4 纪律）跳过查表。
        let version = match version {
            Some(v) => v,
            None => match conn.version_of(method) {
                Ok(v) => v,
                Err(e) => {
                    seal_pre_frame(relay_write_boundary.as_ref(), e.code());
                    return not_sent(&envelope_id, e.code());
                }
            },
        };
        // 终审 F4 **写边界守卫**：mutation 在进入连接 writer 队列之前核「派发权
        // 撤销 + 兼容许可活值」。这是可达的最晚判定点（此点之后只剩 mpsc 入队与
        // writer 的 validity 复核）——上层检查通过之后才发生的撤销在此被拦截，
        // 旧动作零首次写出（撤销臂语义：定格 manual_resume_revoked 的 Unknown）。
        // 守卫失败（DB 读错）由闭包自身映射为 Reject（保守拒绝）——本层不猜。
        // 「依赖兼容授权」= 显式 compat 尝试 ∨ 当前档位 send 能力来自兼容档
        //（证据级别 Unverified 且 send 开——关闭自动适配后这类档位本不该再写）。
        // 终审 R2：该票据随帧携带，writer 写前原子复核（活门收回 → 零投递）。
        let compat_licensed = compat_attempt || {
            let p = self.current_profile();
            p.evidence == super::profile::EvidenceLevel::Unverified && p.capabilities.send
        };
        // C03 封口前置：**适配器层否决发生在 FrameCmd 构造之前**——本函数的任何
        // `return` 都早于 `RpcRequest`/`FrameCmd` 的生成，writer 侧的封口点
        // （`FrameCmd::seal_not_sent` / Drop）触达不到这张 boundary（它是本次派发
        // 新建的私有实例）。若不在此显式封口，router 的 `seal_dispatch_outcome`
        // 只能在 `wait_sealed` 上等满 wrap 预算（默认 120s），期间 Thread 派发锁
        // 与整个调度循环（逐 Thread `await settle_thread`）一起停摆。故取值上移到
        // 所有否决臂之前，单点复用，绝不重复取。
        //
        // **C03 收口：本函数所有早退（含构帧前）都在同一张边界上封存明确零写**：
        // 上方代次/无连接/版本查表已显式封精确原因，下方守卫块 4 个否决臂同样封
        // 同码；`pre_frame_guard` 兜底「future 在外层 wrap 到期/取消时被丢弃」的
        // 路径（结构上可证零字节 → 不得退化为 Unknown）。帧进入 writer 队列后
        // 守卫必须交棒（见函数末尾 disarm）。
        if let Some(action_id) = action_id {
            // 终审 F4 测试缝：守卫判定前可注入等待（生产恒 None 直通）——固定
            // 「上层检查已过、守卫未判」窗口内的人工继续交错。
            let gate = self
                .inner
                .write_guard_gate
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(gate) = gate {
                self.inner.write_guard_reached.store(true, Ordering::SeqCst);
                gate.notified().await;
                self.inner
                    .write_guard_reached
                    .store(false, Ordering::SeqCst);
            }
            if !self.inner.remote_write_generation.valid(write_generation) {
                // 适配器层否决在 FrameCmd 构造前，writer 封口不可达——显式封口。
                if let Some(boundary) = relay_write_boundary.as_deref() {
                    boundary.seal_not_sent("remote_stopped");
                }
                return not_sent(&envelope_id, "remote_stopped");
            }
            match self.write_guard_verdict(action_id, compat_licensed) {
                crate::services::codex_control::WriteGuardVerdict::Allow => {}
                crate::services::codex_control::WriteGuardVerdict::RejectRevoked => {
                    // 适配器层否决在 FrameCmd 构造前，writer 封口不可达——显式封口。
                    if let Some(boundary) = relay_write_boundary.as_deref() {
                        boundary.seal_not_sent(
                            crate::services::codex_control::MANUAL_RESUME_REVOKED_REASON,
                        );
                    }
                    return RpcOutcome::unknown(
                        envelope_id,
                        crate::services::codex_control::MANUAL_RESUME_REVOKED_REASON,
                    );
                }
                crate::services::codex_control::WriteGuardVerdict::RejectGuardReadFailed => {
                    // Gate C #4：读失败独立定格码（非人工继续语义）
                    // 适配器层否决在 FrameCmd 构造前，writer 封口不可达——显式封口。
                    if let Some(boundary) = relay_write_boundary.as_deref() {
                        boundary.seal_not_sent(
                            crate::services::codex_control::WRITE_GUARD_READ_FAILED_REASON,
                        );
                    }
                    return RpcOutcome::unknown(
                        envelope_id,
                        crate::services::codex_control::WRITE_GUARD_READ_FAILED_REASON,
                    );
                }
                crate::services::codex_control::WriteGuardVerdict::RejectCompatRetracted => {
                    // 适配器层否决在 FrameCmd 构造前，writer 封口不可达——显式封口。
                    if let Some(boundary) = relay_write_boundary.as_deref() {
                        boundary.seal_not_sent("capability_unverified");
                    }
                    return not_sent(&envelope_id, "capability_unverified");
                }
            }
        }
        let gate = self.inner.remote_write_generation.clone();
        let prior_recheck = write_context
            .as_ref()
            .and_then(|c| c.interaction_hook.clone());
        let interaction_recheck: super::types::InteractionRecheck = Arc::new(move || {
            if let Some(reason) = prior_recheck.as_ref().and_then(|check| check()) {
                return Some(reason);
            }
            (!gate.valid(write_generation)).then(|| "remote_stopped".to_string())
        });
        // Task7：调度准入伴随随帧进 writer（无伴随帧走旧 public request 逐字不变）。
        let frame_admission = write_context.as_ref().and_then(|c| c.admission.clone());
        let auto_relay_first_poll = match write_context
            .as_ref()
            .and_then(|c| c.auto_relay_write_plan.clone())
        {
            Some(plan) if plan.key == target.key => Some(AutoRelayFirstPoll {
                inner: Arc::downgrade(&self.inner),
                target: target.clone(),
                write_generation,
                plan,
            }),
            Some(_) => {
                seal_pre_frame(relay_write_boundary.as_ref(), "owner_invalid");
                return not_sent(&envelope_id, "owner_invalid");
            }
            None => None,
        };
        let request = RpcRequest {
            method: method.to_string(),
            params,
            version: Some(version),
            target: Some(target),
            mutating: true,
            validity: Some(validity),
            source_client_id: None,
            timeout_ms: None,
            action_id: action_id.map(str::to_string),
            compat_licensed,
            // 夹具缝（仅 debug 构建生效；见 [`Self::frame_first_write_deadline`]）。
            deadline: self.frame_first_write_deadline(deadline),
            pre_dispatch_turns,
            interaction_recheck: Some(interaction_recheck),
            async_write_recheck,
            wire_text,
        };
        let first_write_deadline = write_context.and_then(|context| context.first_write_deadline);
        let request_fut = if frame_admission.is_some()
            || first_write_deadline.is_some()
            || auto_relay_first_poll.is_some()
            || relay_write_boundary.is_some()
        {
            conn.request_with_admission(
                request,
                frame_admission,
                auto_relay_first_poll,
                relay_write_boundary,
                first_write_deadline,
            )
        } else {
            conn.request(request)
        };
        // C03：帧交给连接层（request_inner 在首次 poll 建立自己的构帧前守卫）——
        // 此处起写否不再属于本层，守卫立即交棒。
        pre_frame_guard.disarm();
        request_fut.await
    }

    pub fn shutdown(&self) -> Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        let inner = self.inner.clone();
        Box::pin(async move {
            let conn = inner.conn.lock().await.clone();
            if let Some(conn) = conn {
                conn.shutdown().await;
            }
            // 终审 Blocker 3：先关准入并唤醒——空闲 worker 的 recv 因此返回，
            // 它才会在看到 open=false 时退出；否则弱引用无法让它停止。
            inner
                .hint_write_open
                .store(false, std::sync::atomic::Ordering::Release);
            // 终审 Blocker 2：推进运行代次——旧回收者与新运行隔离。
            inner
                .hint_write_epoch
                .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            // 真正断开入队口：take 出 sender 并 drop → worker 的 recv 得到 None
            //（或在下一次循环头看到 open=false）→ 退出。resume 后由入队口重建。
            let sender = inner
                .hint_write_jobs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            drop(sender);
            // 有界等待完成；超时**不清槽**——后台回收者仍持有句柄（监督不丢失）。
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            loop {
                let finished = inner
                    .hint_write_worker
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_none();
                if finished || std::time::Instant::now() >= deadline {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
    }

    /// C3 测试缝：注入 respond 两阶段间的等待门（生产不调用——恒直通）。
    #[doc(hidden)]
    pub fn set_respond_interphase_gate(&self, gate: Arc<tokio::sync::Notify>) {
        *self.inner.interphase_gate.lock().expect("gate lock") = Some(gate);
    }

    /// B3 测试缝：注入 follow 的 bind/declare 间等待门（生产不调用——恒直通）。
    #[doc(hidden)]
    pub fn set_follow_gate(&self, gate: Arc<tokio::sync::Notify>) {
        *self.inner.follow_gate.lock().expect("gate lock") = Some(gate);
    }

    /// B3 测试缝：任务是否已到达 follow gate。
    #[doc(hidden)]
    pub fn follow_gate_reached(&self) -> bool {
        self.inner.follow_gate_reached.load(Ordering::SeqCst)
    }

    /// C3 测试缝：该 (thread, request_key) 是否已抢占提交权（回归测试固定
    /// 「respond 已过阶段 2、停在测试缝」的时序用）。
    #[doc(hidden)]
    pub fn inflight_claimed(&self, thread_id: &str, request_key: &str) -> bool {
        self.inner
            .inflight
            .try_lock()
            .map(|g| g.contains_key(&(thread_id.to_string(), request_key.to_string())))
            .unwrap_or(false)
    }
}

/// steer 的 ACK 证明受理，不证明原题已答；缺失/错归属只保留未知投递。
pub(crate) fn async_steer_ack_refusal(
    result: Option<&Value>,
    handled_by: Option<&str>,
    expected_owner: Option<&str>,
) -> Option<&'static str> {
    let expected_owner = expected_owner.filter(|owner| !owner.trim().is_empty());
    if expected_owner.is_none() || expected_owner != handled_by {
        return Some("client_message_unverified");
    }
    let turn = result
        .and_then(|result| {
            result
                .pointer("/result/turnId")
                .or_else(|| result.get("turnId"))
        })
        .and_then(Value::as_str)
        .filter(|turn| !turn.trim().is_empty());
    if turn.is_none() {
        return Some("turn_unconfirmed");
    }
    None
}

fn not_sent(envelope_id: &str, reason: &str) -> RpcOutcome {
    RpcOutcome {
        delivery: Delivery::NotSent,
        envelope_id: envelope_id.to_string(),
        result: None,
        handled_by: None,
        reason_code: Some(reason.to_string()),
    }
}

/// C03：构帧前明确零写的显式封存（first-decision-wins；`PreFrameZeroWriteGuard`
/// 的通用原因只在请求 future 被外层丢弃时兜底，不覆盖这里的精确原因）。
fn seal_pre_frame(
    boundary: Option<&Arc<crate::services::codex_desktop_ipc::types::RelayWriteBoundary>>,
    reason: &str,
) {
    if let Some(boundary) = boundary {
        boundary.seal_not_sent(reason);
    }
}

fn current_lease(owners: &OwnerRegistry, key: &ThreadKey) -> Option<OwnerLease> {
    let lease = owners.current(key)?;
    owners.is_current(&lease).then_some(lease)
}

/// 审批/作答类方法名（集中登记，避免散落在组装与派发两侧）。
///
/// **版本号唯一来源 = [`ProtocolProfile`] 方法表**（`profile::method_table`）：这些常量
/// 只钉方法名，版本一律由 [`DesktopIpcAdapter::dispatch`] 用 `conn.version_of` 解析；
/// 方法不在表里 = 明确方法缺失 → `NotSent`（零投递），绝不带猜测版本瞎发。
/// **新增方法必须先有真机证据才能进表**（见 observed/README.md）。
const METHOD_COMMAND_DECISION: &str = "thread-follower-command-approval-decision";
const METHOD_FILE_DECISION: &str = "thread-follower-file-approval-decision";
const METHOD_PERMISSIONS_RESPONSE: &str = "thread-follower-permissions-request-approval-response";
const METHOD_SUBMIT_USER_INPUT: &str = "thread-follower-submit-user-input";

/// T04：阻塞问答的服务端上限（spec §5 功能点 3/4）。
const MAX_BLOCKING_QUESTIONS: usize = 32;
const MAX_BLOCKING_ANSWERS_PER_QUESTION: usize = 32;
const MAX_BLOCKING_ANSWER_CHARS: usize = 10_000;
const MAX_BLOCKING_TOTAL_BYTES: usize = 64 * 1024;

/// 审批类 pending → 对应决策方法名（command / file 各用各的方法，绝不混用）。
/// 非审批类（permissions / 问答 / 不支持）没有「决策词」方法，返回 `None`。
fn decision_method(kind: &PendingKind) -> Option<&'static str> {
    match kind {
        PendingKind::CommandApproval => Some(METHOD_COMMAND_DECISION),
        // 官方方法表 `26.1016.6573.0` 已核对：file 决策方法与 command 并列登记为 v1
        PendingKind::FileChangeApproval => Some(METHOD_FILE_DECISION),
        _ => None,
    }
}

/// respond 的镜像侧快照（阶段 1 的产物；收集于 mirrors 短锁内，之后不持锁使用）。
#[derive(Clone)]
struct RespondSnapshot {
    /// 能力基线（阶段 1 取自当前动态 profile）
    caps: CapabilitySet,
    /// T04：逐操作有效集合（F02 阻塞问答的放行门；不再只看静态 `caps.blocking_input`）。
    operations: EffectiveOperations,
    /// 当前投影中的 (request_key, context_token) 全集（R4/C3 Blocked 清理依据——
    /// 屏障按完整上下文分代，重现换 token 即解除）
    live_pendings: Vec<(String, String)>,
    /// 当前投影中的本请求卡（存在性 + kind + questions）
    pending: Option<PendingView>,
    /// token 是否绑定当前上下文
    token_valid: bool,
    /// 阶段 1 镜像绑定的 owner lease（C3 同代复核锚：阶段 3 现行 lease 必须与之全同）
    mirror_lease: Option<OwnerLease>,
    /// 服务端保存的原 permissions 回显源（requests[].params.permissions）
    raw_requests: Option<Value>,
    request_id: Option<Value>,
}

impl RespondSnapshot {
    /// 阶段 1：mirrors 短锁内完成全部 mirror 读（R4.1 stale 门已由调用方先行）。
    fn collect(
        mirror: &ThreadMirror,
        caps: CapabilitySet,
        policy: &super::pending::DecisionPolicy,
        operations: &EffectiveOperations,
        request_key: &str,
        _token: &str,
    ) -> Self {
        let projection = mirror.project_with_policy(caps, policy);
        let live_pendings = projection
            .pending
            .iter()
            .map(|p| (p.request_key.clone(), p.context_token.clone()))
            .collect();
        let pending = projection
            .pending
            .iter()
            .find(|p| p.request_key == request_key)
            .cloned();
        // requestKey 无损可逆；解析失败按 invalid_id 拒（阶段 2.5 报告）
        let request_id = parse_request_key(request_key)
            .ok()
            .and_then(|id| serde_json::to_value(&id).ok());
        // R1：raw_state 即 conversationState 本体，requests 按根直读
        let raw_requests = mirror
            .raw_state()
            .and_then(|raw| raw.get("requests").cloned());
        Self {
            caps,
            operations: operations.clone(),
            live_pendings,
            pending,
            token_valid: mirror.token_valid(request_key, _token),
            mirror_lease: mirror.lease().cloned(),
            raw_requests,
            request_id,
        }
    }

    /// 阶段 2.5：校验 + wire 组装（不持任何锁）。Err = 拒绝原因（零投递）。
    fn into_prepared(
        self,
        key: &ThreadKey,
        request_key: &str,
        context_token: &str,
        action: &PendingAction,
    ) -> Result<PreparedRespond, String> {
        // pending 现存
        let pending = self.pending.ok_or_else(|| "stale_context".to_string())?;
        // token 绑定当前上下文（过期卡拒绝）
        if !self.token_valid {
            return Err("stale_context".into());
        }
        let request_id_value = self.request_id.ok_or_else(|| "invalid_id".to_string())?;
        let caps = self.caps;
        // (方法名, 决策词)；决策词只对 command/file 有意义，其余为空串。
        // **这里不写版本号**：版本唯一来源是方法表，由派发侧 `dispatch` 用
        // `conn.version_of(method)` 解析（方法缺失 → NotSent，见 dispatch 注释）。
        let (method, decision_word): (&'static str, &str) = match (&pending.kind, action) {
            // 命令 / 文件变更审批：**决策词由服务端策略给定的 allowedDecisions 决定**
            // （单一来源；未知 build 只有 accept/cancel，已知 build 有 accept/decline）
            (
                PendingKind::CommandApproval | PendingKind::FileChangeApproval,
                PendingAction::Approve | PendingAction::Reject | PendingAction::Cancel,
            ) => {
                let method =
                    decision_method(&pending.kind).ok_or_else(|| "unsupported".to_string())?;
                // T05：三个动作**各自只对应一个词**（不再由一个 reject 隐式猜
                // cancel）：Approve→accept、Reject→decline、Cancel→cancel。
                // 词不在本卡合法列表 → 明确拒绝（零写出），不静默换词。
                let candidates: &[&str] = match action {
                    PendingAction::Approve => &[DECISION_ACCEPT],
                    PendingAction::Reject => &[DECISION_DECLINE],
                    _ => &[DECISION_CANCEL],
                };
                let word = pick_decision(&pending.allowed_decisions, candidates)
                    .ok_or_else(|| "action_mismatch".to_string())?;
                (method, word)
            }
            (PendingKind::PermissionsApproval, PendingAction::Approve | PendingAction::Reject) => {
                if !caps.permissions {
                    return Err("capability_unavailable".into());
                }
                (METHOD_PERMISSIONS_RESPONSE, "")
            }
            (PendingKind::UserInput, PendingAction::Answer(_)) => {
                // T04：放行门 = 当前逐操作策略（契约匹配/精确 shipped/真实成功），
                // 不再只看静态 `caps.blocking_input`——当前 Mac 契约无需新 build
                // 白名单即可正式回答。未识别/关闭适配 → 保留摘要走回原端。
                if !self.operations.allows(CodexOperation::BlockingInput) {
                    return Err(self
                        .operations
                        .get(CodexOperation::BlockingInput)
                        .and_then(|status| status.reason_code.clone())
                        .unwrap_or_else(|| "capability_unavailable".into()));
                }
                (METHOD_SUBMIT_USER_INPUT, "")
            }
            (PendingKind::Unsupported, _) => return Err("unsupported".into()),
            _ => return Err("action_mismatch".into()),
        };
        let approve = matches!(action, PendingAction::Approve);
        let params = match (&pending.kind, action) {
            // command / file 共用同一决策体：只发 decision 词，绝不携带 permissions 对象
            (PendingKind::CommandApproval | PendingKind::FileChangeApproval, _) => {
                json!({
                    "conversationId": key.thread_id,
                    "requestId": request_id_value,
                    "decision": decision_word,
                })
            }
            (PendingKind::PermissionsApproval, _) => {
                // permissions 变体：批准=回显服务端保存的原 permissions；拒绝={}；scope=turn
                let original = self
                    .raw_requests
                    .and_then(|r| r.as_array().cloned())
                    .and_then(|arr| {
                        arr.iter()
                            .find(|r| {
                                r.get("id")
                                    .map(|id| id == &request_id_value)
                                    .unwrap_or(false)
                            })
                            .cloned()
                    })
                    .and_then(|req| {
                        req.get("params")
                            .and_then(|p| p.get("permissions"))
                            .cloned()
                    });
                let permissions = if approve {
                    original.unwrap_or(json!({}))
                } else {
                    json!({})
                };
                json!({
                    "conversationId": key.thread_id,
                    "requestId": request_id_value,
                    "response": { "permissions": permissions, "scope": "turn" },
                })
            }
            (PendingKind::UserInput, PendingAction::Answer(answers)) => {
                // 按 qid 精确映射：不能漏答/多答/混入未知 qid；isOther=false 禁自由文本。
                // T04 追加：题数/题 id 唯一/单题答案数/单答案长度/总字节全部在服务端
                // 校验（前端隐藏控件不代替写出边界校验）。
                let questions = &pending.questions;
                if questions.len() > MAX_BLOCKING_QUESTIONS {
                    return Err("too_many_questions".into());
                }
                let mut seen = std::collections::HashSet::new();
                for q in questions {
                    if !seen.insert(q.id.as_str()) {
                        return Err("duplicate_question".into());
                    }
                }
                if answers.len() != questions.len() {
                    return Err("answers_mismatch".into());
                }
                let mut mapped = serde_json::Map::new();
                let mut total_bytes = 0usize;
                for q in questions {
                    let Some(entries) = answers.get(&q.id) else {
                        return Err("answers_mismatch".into());
                    };
                    if entries.is_empty() {
                        return Err("answers_mismatch".into());
                    }
                    let policy = q.answer_policy;
                    if !policy.allow_multiple && entries.len() > 1 {
                        return Err("answer_not_multiple".into());
                    }
                    if entries.len() > MAX_BLOCKING_ANSWERS_PER_QUESTION
                        || entries.len() as u32 > policy.max_answers.max(1)
                    {
                        return Err("too_many_answers".into());
                    }
                    for entry in entries {
                        if entry.chars().count() > MAX_BLOCKING_ANSWER_CHARS {
                            return Err("answer_too_long".into());
                        }
                        total_bytes += entry.len();
                        if !policy.allow_free_text
                            && !q.options.iter().any(|option| &option.label == entry)
                        {
                            return Err("answer_not_option".into());
                        }
                    }
                    mapped.insert(q.id.clone(), json!({ "answers": entries }));
                }
                if total_bytes > MAX_BLOCKING_TOTAL_BYTES {
                    return Err("answers_too_large".into());
                }
                json!({
                    "conversationId": key.thread_id,
                    "requestId": request_id_value,
                    "response": { "answers": Value::Object(mapped) },
                })
            }
            _ => return Err("action_mismatch".into()),
        };
        let _ = request_key;
        let _ = context_token;
        Ok(PreparedRespond { method, params })
    }
}

/// wire 组装完成后的派发载荷。
///
/// **不携带版本号**：版本唯一来源是 profile 方法表，由 [`DesktopIpcAdapter::dispatch`]
/// 在真正派发前按方法名解析（方法不在表里 → NotSent）。组装侧若自带版本，等于绕过
/// 单一真相源——这正是本结构此前硬编码 `version = 1` 的问题。
#[derive(Debug)]
struct PreparedRespond {
    method: &'static str,
    params: Value,
}

/// 从策略给的 `allowedDecisions` 里按**优先级**挑一个词（候选取自语义正确的集合）。
///
/// 例：拒绝的候选是 `[decline, cancel]`——策略同时给了两个词时先用 `decline`
///（回合继续），只给 `cancel` 时才用它（终止本轮）。
fn pick_decision<'a>(allowed: &[String], candidates: &[&'a str]) -> Option<&'a str> {
    candidates
        .iter()
        .copied()
        .find(|word| allowed.iter().any(|w| w == word))
}

// Source/live M2 actor 回归（仅测试构建）：真实 handle_state_changed 生产面 +
// 真 OwnerRegistry/mirror/profile；guard 全部为实际 CachedLiveAttemptGuard。
#[cfg(test)]
#[path = "adapter_source_actor_tests.rs"]
mod source_actor_tests;

// ============================================================
// R1/R2：broadcast 事件转发（need_snapshot 闭环 / owner 失效 / 迟到帧 /
// following 查询 / 断线重连恢复）。锁纪律（R5）：全程顺序短锁，绝不嵌套。
// ============================================================

/// forward_events 的单飞 spawn。独立非 async 函数：把 forward_events 的 future
/// 类型移出 ensure_connection 的协程内部类型，断开 ensure→forward→recovery→ensure
/// 的递归类型环（否则该环上 auto trait Send 不可计算，编译报 cycle）。
fn spawn_forward_task(adapter: DesktopIpcAdapter, conn: ConnectionHandle) {
    tokio::spawn(async move { forward_events(adapter, conn).await });
}

/// broadcast 事件转发主循环：state/信号处理；断线 → 全体 stale + 发布 → 单飞
/// 交接给重连恢复任务后退出（新连接的事件处理由恢复任务在 follow 前先行就位）。
async fn forward_events(adapter: DesktopIpcAdapter, conn: ConnectionHandle) {
    let mut rx = conn.subscribe();
    #[cfg(test)]
    adapter
        .inner
        .transition_test_probe
        .subscribed
        .store(true, Ordering::Release);
    loop {
        match rx.recv().await {
            Ok(ConnectionEvent::Broadcast { frame, arrival, .. }) => {
                #[cfg(test)]
                let tracked = frame["method"] == "client-status-changed"
                    && frame["params"]["clientId"] == "owner-b";
                handle_broadcast(&adapter, &conn, frame, arrival).await;
                #[cfg(test)]
                if tracked {
                    adapter
                        .inner
                        .transition_test_probe
                        .processed
                        .fetch_add(1, Ordering::AcqRel);
                }
            }
            Ok(ConnectionEvent::Initialized { .. }) => continue,
            Ok(ConnectionEvent::Disconnected { .. }) => break,
            Err(err) => {
                #[cfg(test)]
                if matches!(err, tokio::sync::broadcast::error::RecvError::Lagged(_)) {
                    adapter
                        .inner
                        .transition_test_probe
                        .lagged
                        .store(true, Ordering::Release);
                }
                #[cfg(not(test))]
                let _ = err;
                break;
            }
        }
    }
    // 断链或广播接收丢帧均使测速候选失效。
    adapter.invalidate_body_observation();
    // 连接断开：全体 mirror stale + 发布（保留视图只读）
    mark_all_mirrors_stale(&adapter, false).await;
    adapter.inner.forward_alive.store(false, Ordering::SeqCst);
    if adapter.inner.stopping.load(Ordering::SeqCst) {
        return;
    }
    // 单飞交接（R2.5：AtomicBool 防并发恢复；已有恢复在跑则本任务直接退出）
    if adapter.inner.recovering.swap(true, Ordering::SeqCst) {
        return;
    }
    spawn_recovery_task(adapter);
}

/// 恢复任务的单飞 spawn（独立非 async 函数，理由同 [`spawn_forward_task`]）。
fn spawn_recovery_task(adapter: DesktopIpcAdapter) {
    tokio::spawn(async move {
        let recovered = recovery_loop(&adapter).await;
        adapter.inner.recovering.store(false, Ordering::SeqCst);
        if recovered.is_none() {
            // shutdown：转发任务已随断线退出，恢复任务也退出
            adapter.inner.forward_alive.store(false, Ordering::SeqCst);
        }
    });
}

/// 同 socket 恢复的工作队列与消费者资格（第四轮复审 B2）：pending 与 running
/// 同锁。「取空待办」与「释放消费者资格」在 [`Self::take_or_release`] 的**同一
/// 临界区**内完成——任务退出判定与并发入队之间不存在可插入窗口：take 空 ⇒
/// 资格已原子释放，其后到达的 [`Self::enqueue`] 必然拿到资格并启动新任务
///（`pending=[B], running=false` 无消费者的状态不可能出现）。
#[derive(Default)]
struct RecoveryQueue {
    pending: Vec<ThreadKey>,
    running: bool,
}

impl RecoveryQueue {
    /// spawn 侧：并入 keys 并竞争消费者资格；`true` = 本调用者须启动任务。
    fn enqueue(&mut self, keys: impl IntoIterator<Item = ThreadKey>) -> bool {
        self.pending.extend(keys);
        if self.running {
            // 在飞任务会在下一轮 take_or_release 消费（同锁，绝不丢）
            return false;
        }
        self.running = true;
        true
    }

    /// 任务侧：原子取走全部待办；**为空时同时释放消费者资格**（B2 不变量）。
    fn take_or_release(&mut self) -> Option<Vec<ThreadKey>> {
        let keys = std::mem::take(&mut self.pending);
        if keys.is_empty() {
            self.running = false;
            None
        } else {
            Some(keys)
        }
    }

    /// 任务侧中途退出（连接断/停机）：keys 放回待办并释放资格（同一临界区；
    /// 其后的 enqueue 拿到资格即成为新消费者，keys 不丢）。
    fn requeue_and_release(&mut self, keys: impl IntoIterator<Item = ThreadKey>) {
        self.pending.extend(keys);
        self.running = false;
    }
}

/// 2026-10-17 复审 C2 / 第三轮复审 B2：**同 socket 恢复**——owner 失效
///（client-status-changed disconnected）或 `ipc-connection-reset` 后，连接本身
/// 仍活着，连接级恢复循环（由断线驱动）不会触发；若无人重新 discovery/follow，
/// 重新接管的 owner 帧因无 lease 被丢、视图永久 stale。单飞只避免重复工作：
/// 后到失效事件的 keys 在待办锁内并入（绝不丢弃），由在飞任务继续消费。
fn spawn_same_socket_recovery(adapter: DesktopIpcAdapter, keys: Vec<ThreadKey>) {
    if keys.is_empty() || adapter.inner.stopping.load(Ordering::SeqCst) {
        return;
    }
    // B2：入队并竞争消费者资格（同锁原子）——在飞任务存在时直接返回，后到
    // 事件由它继续消费；退出边界瞬间入队的由继任任务接管（RecoveryQueue 契约）
    let start = {
        let mut queue = adapter.inner.recovery_queue.lock().expect("queue lock");
        queue.enqueue(keys)
    };
    if start {
        tokio::spawn(run_same_socket_recovery(adapter));
    }
}

/// 同 socket 恢复主循环（第四轮复审 B2 重构）：每轮 `take_or_release` 取走全部
/// 待办为**一批**；批内失败的 keys 就地退避重试（预算 3 轮，只约束本批——预算
/// 耗尽仅放弃本批，**绝不 clear 共享待办**，等待期间后到的 keys 由下一轮
/// take 消费）；已卸载的 key 由 [`DesktopIpcAdapter::follow_if_following`] 跳过/
/// 回收（B3）。连接断开/停机时未完成 keys 放回队列并释放资格（同临界区）。
async fn run_same_socket_recovery(adapter: DesktopIpcAdapter) {
    loop {
        if adapter.inner.stopping.load(Ordering::SeqCst) {
            // 停机：待办放回（进程退出即随进程消失），资格原子释放
            let mut queue = adapter.inner.recovery_queue.lock().expect("queue lock");
            let leftover = queue.take_or_release();
            if let Some(keys) = leftover {
                queue.requeue_and_release(keys);
            }
            return;
        }
        // 唯一取待办点：空 ⇒ 资格已在同一临界区释放 ⇒ 退出（其后 enqueue 必有
        // 新消费者——B2 原子交接不变量）
        let Some(keys) = ({
            let mut queue = adapter.inner.recovery_queue.lock().expect("queue lock");
            queue.take_or_release()
        }) else {
            break;
        };
        let Some(conn) = current_conn(&adapter).await else {
            // 连接已断：keys 放回待办 + 资格释放（同临界区），让位连接级恢复；
            // 后续事件 enqueue 拿到资格即继续消费
            let mut queue = adapter.inner.recovery_queue.lock().expect("queue lock");
            queue.requeue_and_release(keys);
            return;
        };
        // —— 本批：批内退避重试，预算只约束本批 keys ——
        let mut batch: Vec<ThreadKey> = keys;
        let mut rounds = 0u32;
        loop {
            let mut still_failed: Vec<ThreadKey> = Vec::new();
            for key in &batch {
                if adapter.follow_if_following(&conn, key).await.is_err() {
                    still_failed.push(key.clone());
                }
            }
            if still_failed.is_empty() {
                break;
            }
            rounds += 1;
            if rounds >= 3 {
                // 本批预算耗尽：仅放弃本批失败 keys（与旧约定一致的有界资源）。
                // **共享待办不 clear**——本批等待响应期间后到的 keys 一次都未被
                // 尝试，由循环头 take_or_release 继续消费（B2 回归 2）
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            if adapter.inner.stopping.load(Ordering::SeqCst) {
                let mut queue = adapter.inner.recovery_queue.lock().expect("queue lock");
                queue.requeue_and_release(still_failed);
                return;
            }
            let Some(conn2) = current_conn(&adapter).await else {
                // 连接断：失败 keys 放回待办 + 资格释放，让位连接级恢复
                let mut queue = adapter.inner.recovery_queue.lock().expect("queue lock");
                queue.requeue_and_release(still_failed);
                return;
            };
            let _ = conn2;
            batch = still_failed;
        }
    }
}

/// R2.5 重连恢复循环：退避 1/2/4/8/16/30s（成功归零——本函数成功即返回）；
/// 每轮 ensure_connection → 新连接的事件转发先行就位（swap 幂等防重复）→
/// 对关注集中每个 thread 重新 discover→bind→declare→等 snapshot（B3：经
/// follow_if_following 统一入口——在途退出关注的 key 跳过/回收）。仅退出于
/// shutdown（None）或恢复成功（Some）。
async fn recovery_loop(adapter: &DesktopIpcAdapter) -> Option<ConnectionHandle> {
    let backoffs = [1u64, 2, 4, 8, 16, 30];
    let mut round = 0usize;
    loop {
        if adapter.inner.stopping.load(Ordering::SeqCst) {
            return None;
        }
        if let Ok(conn) = adapter.ensure_connection().await {
            // 新连接的事件处理先行：follow 的 snapshot 由它落进镜像
            if !adapter.inner.forward_alive.swap(true, Ordering::SeqCst) {
                spawn_forward_task(adapter.clone(), conn.clone());
            }
            let keys = followed_keys(adapter).await;
            let mut all_ok = true;
            for key in &keys {
                // B3：恢复统一入口——在途退出关注的 key 跳过/回收，不复活订阅
                if adapter.follow_if_following(&conn, key).await.is_err() {
                    all_ok = false;
                    break;
                }
            }
            if all_ok {
                return Some(conn);
            }
            // 某 thread follow 失败：整轮退避重试（连接可能又断了）
        }
        let delay = backoffs[round.min(backoffs.len() - 1)];
        round += 1;
        tokio::time::sleep(std::time::Duration::from_secs(delay)).await;
    }
}

async fn handle_broadcast(
    adapter: &DesktopIpcAdapter,
    conn: &ConnectionHandle,
    frame: Value,
    arrival: super::observation::CaptureClock,
) {
    match frame.get("method").and_then(|m| m.as_str()) {
        Some("thread-stream-state-changed") => handle_state_changed(adapter, frame, arrival).await,
        Some("client-status-changed") => handle_client_status_changed(adapter, &frame).await,
        // 连接级信号：全体 stale + 发布，并**同 socket 重跟随**（C2：Desktop 侧要求
        // 重置状态时连接未断——只 stale 不重跟随会让视图永久停在旧世界）
        Some("ipc-connection-reset") => {
            adapter.invalidate_body_observation();
            mark_all_mirrors_stale(adapter, false).await;
            let keys = followed_keys(adapter).await;
            spawn_same_socket_recovery(adapter.clone(), keys);
        }
        Some("thread-stream-following-status-requested") => {
            handle_following_status(adapter, conn, &frame).await;
        }
        _ => {}
    }
}

// ------------------------------------------------------------
// Source/live M2 actor 暂停缝（仅测试构建）：匹配目标 ThreadKey 的 state-changed
// handler 在「mutation 票捕获后、ensure_interaction_hints await 前」驻停——覆盖
// 生产 await 窗口内 hub stop/start（generation 切换）或首 attach（None→Some）与
// mirrors 锁内重开票的真实交错。生产构建该函数与静态均不存在，零开销。
// ------------------------------------------------------------

#[cfg(test)]
type SourceActorPauseGate = (
    String,
    tokio::sync::oneshot::Sender<()>,
    tokio::sync::oneshot::Receiver<()>,
);

#[cfg(test)]
static SOURCE_ACTOR_PAUSE_GATES: std::sync::Mutex<Vec<SourceActorPauseGate>> =
    std::sync::Mutex::new(Vec::new());

/// 驻停点：仅命中 armed 的 thread_id；一次性取走 gate 后等待 resume。
///
/// **按 thread_id 存多槽而不是全局单槽**：并行测试各自武装自己的 thread_id，
/// 单槽会让后武装者覆盖先武装者（丢弃其 entered sender）→ 先者收到 `RecvError`
/// 并误判「handler 没到驻停点」。同 ID 重复武装仍只服务一次（取走唯一命中项）。
#[cfg(test)]
async fn test_pause_after_source_ticket(thread_id: &str) {
    let gate = {
        let mut gates = SOURCE_ACTOR_PAUSE_GATES
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        gates
            .iter()
            .position(|(id, _, _)| id == thread_id)
            .map(|index| gates.remove(index))
    };
    if let Some((_, entered, resume)) = gate {
        let _ = entered.send(());
        let _ = resume.await;
    }
}

/// 测试侧武装：handler 到驻停点后经 entered 放行测试，resume 释放 handler。
#[cfg(test)]
fn arm_source_actor_pause(
    thread_id: &str,
) -> (
    tokio::sync::oneshot::Receiver<()>,
    tokio::sync::oneshot::Sender<()>,
) {
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (resume_tx, resume_rx) = tokio::sync::oneshot::channel();
    SOURCE_ACTOR_PAUSE_GATES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .push((thread_id.to_string(), entered_tx, resume_rx));
    (entered_rx, resume_tx)
}

/// RAII 清理：只移除本测试武装的那一槽（按 thread_id 精确匹配），既不留跨测试
/// 驻停点，也不误清并行测试仍在等待的槽。
#[cfg(test)]
fn clear_source_actor_pause(thread_id: &str) {
    let mut gates = SOURCE_ACTOR_PAUSE_GATES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    gates.retain(|(id, _, _)| id != thread_id);
}

/// state-changed：来源核对（R2.4）→ 原子应用 → changed 发布 / need_snapshot 或
/// 非法增量 → stale 发布 + 有界重拉（R1）→ 不完整历史 → 只读 load-complete-history。
async fn handle_state_changed(
    adapter: &DesktopIpcAdapter,
    frame: Value,
    arrival: super::observation::CaptureClock,
) {
    let conversation_id = frame["params"]["conversationId"].as_str().unwrap_or("");
    if conversation_id.is_empty() {
        return;
    }
    let key = ThreadKey {
        host_id: "local".into(),
        thread_id: conversation_id.to_string(),
    };
    let source = frame["sourceClientId"].as_str();
    // 短锁 1：现行 lease（缺失 = 旧 owner 迟到帧，丢弃）
    let lease = {
        let owners = adapter.inner.owners.lock().await;
        owners.current(&key)
    };
    let Some(lease) = lease else { return };
    // R2.4：帧来源必须与现行 lease 一致——旧 owner 迟到帧不得污染新镜像
    if source != Some(lease.client_id.as_str()) {
        return;
    }
    // Source/live 门禁（修复合同 §1）：已识别待处理 ThreadKey 后，先 begin
    // **mutation 票**（同步失效 + 推进 mutationRevision + 登记在途），再进入可能
    // 等待的镜像处理；取得 mirrors 锁后在同一无 await 同步段内完成 apply→freeze→
    // finish_source_change，按实际镜像串行修改顺序记账。任何早退/失败路径都必须
    // finish 票（错误/取消不漏票），旧 owner 帧不得发布 healthy。
    let source_live = adapter.question_skip_live();
    let mut source_update = source_live
        .as_ref()
        .and_then(|live| live.begin_source_change(&key).ok());
    #[cfg(test)]
    test_pause_after_source_ticket(&key.thread_id).await;
    // 首帧投影必须先看到已持久化的历史身份；不能在生成投影后才加载，
    // 否则旧题的正式答复会从广播与本次写穿中遗漏。
    // 终审 Blocker 5：真实状态帧路径改为**后台 kick**（不再逐帧同步等 hints DB
    // 与写 worker 共用的 io 锁）；未装载如实呈现，装载完成后自行重观察重发布。
    adapter.kick_interaction_hints_background(&key);
    // 暂停事实沿用既有 T02 纪律（镜像锁外单条 EXISTS 读，与原实现一致）；
    // 适配事实走后台 kick（设置读不阻塞转发器）。
    adapter.refresh_pause_fact(&key);
    adapter.kick_adapt_fact();
    let estimate_followed = adapter
        .inner
        .followings
        .lock()
        .await
        .is_estimate_following(&key);
    let (capture_generation, mut producer) = if estimate_followed {
        let slot = adapter
            .inner
            .body_events
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        match slot.as_ref().and_then(|sender| sender.begin_producer()) {
            Some(guard) => (
                Some(adapter.inner.body_generation.load(Ordering::SeqCst)),
                Some(guard),
            ),
            None => (None, None),
        }
    } else {
        (None, None)
    };
    // 直接借用接收帧，避免为测速再复制整帧正文。
    let change = &frame["params"]["change"];
    // 复审 round 6（Q1）测试缝：「caps 观察窗」（修复后 caps 在临界区内读取，本缝
    // 退化为「先跑窗口动作再取快照」的无害定序——窗内完成的翻转/重发布随后被临界
    // 区内的最新观察吸收）。
    adapter.run_caps_observe_gate("state_changed");
    // 短锁 2：原子应用（先持 final_gate_sync，确保 mirror.apply 与解除屏障提交严格串行）。
    let mut fresh: Option<(ThreadProjection, Option<AuthorizedHintObservation>)> = None;
    let mut need_recover = false;
    let mut history_needed = false;
    let _final_gate_guard = adapter.inner.final_gate_sync.lock().await;
    {
        let mut mirrors = adapter.inner.mirrors.lock().await;
        let Some(mirror) = mirrors.get_mut(&key) else {
            // 缺镜像 = Unknown/拒绝，不是健康空线程（合同 §6）；票不得悬空。
            if let (Some(live), Some(update)) = (&source_live, source_update.take()) {
                let _ = live.finish_source_change(update, Err(LiveRefusal::Unknown));
            }
            return; // 未跟随的 thread 不建镜像、不投影
        };
        // 在镜像应用的同一临界区复核 owner。只尝试锁，避免与其他路径形成反向等待。
        // 无法取得锁时丢弃该帧并将镜像标 stale，不能把缺失增量当作连续状态。
        let owners = match adapter.inner.owners.try_lock() {
            Ok(owners) => owners,
            Err(_) => {
                mirror.mark_stale();
                // owners 忙导致 mark_stale 的早退同样 finish 为拒绝——同锁同步段
                // 内完成（修复合同 §1）。
                if let (Some(live), Some(update)) = (&source_live, source_update.take()) {
                    let _ = live.finish_source_change(update, Err(LiveRefusal::Busy));
                }
                drop(mirrors);
                adapter.notify_auto_relay_mirror_change();
                adapter.invalidate_body_observation();
                drop(producer.take());
                publish_projection(adapter, &key).await;
                spawn_stale_refollow(adapter.clone(), key.clone(), current_conn(adapter).await);
                return;
            }
        };
        if !owners.is_current(&lease) {
            // 旧 owner 帧：不发布 healthy，票完成失败观察。
            if let (Some(live), Some(update)) = (&source_live, source_update.take()) {
                let _ = live.finish_source_change(update, Err(LiveRefusal::ScopeChanged));
            }
            return;
        }
        if let Some(authority) = owners.authority(&lease) {
            mirror.bind_hint_authority(authority);
        }
        // Source/live（合同 §3）：owners.try_lock + is_current 同锁点装订 owner
        // 活性证明，随 mirror 冻结；撤销经原子信号早于镜像刷新可见。clone 一份
        // 供 apply 后重绑（apply 的新 lease 路径 clear_state 会清 proof）。
        let mut source_owner_proof: Option<OwnerLeaseProof> = None;
        if let Some(proof) = owners.live_proof(&lease) {
            source_owner_proof = Some(proof.clone());
            mirror.bind_owner_proof(proof);
        }
        // Source/live（M2 callsite 代际核对，修复合同 §4）：mutation 票的 begin 在
        // ensure_interaction_hints await 之前——窗口内同 hub 重启（generation 切
        // 换）或首 attach 后，旧世代票的 finish 会被世代核拒绝，真实镜像变更不入
        // 当前 cache；None（begin 失败/未装配重开）也不能静默放行当前 Ready 缓存
        // 漏真实更改。故 apply 前在 mirrors 锁内核对：世代不符/缺失一律重开当前
        // 世代 mutation（旧票 Drop 只清旧 cell 原子在途），再 apply→freeze→finish
        // 同段。此处 begin 仍失败（closed/poison/溢出）= 无票可漏、读侧同样拒绝。
        // 若 generation 在持镜像锁后再切：新世代冷 cache 的 getter 会等本镜像锁，
        // 顺序安全（不牺牲测速只读连接——estimate_pins 只读路径不经本段）。
        // 首 attach 补点：入口捕获的 live Arc 也可能为 None（Hub 在 await 窗口内
        // 才 set_live）——mirrors 锁内**重新获取当前 Arc**再判/重开票，否则
        // apply B 仍无票、当前 cache 可留 A。OnceLock 只装不卸：取当前优先、
        // 旧值兜底（语义上旧值与当前一致）。
        let source_live = adapter.question_skip_live().or(source_live);
        if !matches!(
            (&source_live, source_update.as_ref()),
            (Some(live), Some(update)) if live.current_generation() == Some(update.generation())
        ) {
            source_update = source_live
                .as_ref()
                .and_then(|live| live.begin_source_change(&key).ok());
        }
        let mut trackers = adapter
            .inner
            .body_trackers
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let identity = capture_generation
            .filter(|generation| {
                adapter.inner.body_generation.load(Ordering::SeqCst) == *generation
            })
            .map(|generation| (generation, lease.epoch, lease.generation));
        let mut temporary_reservation = None;
        let mut budget_refused = false;
        let mut prepared = identity
            .filter(|_| change["type"] == "patches")
            .and_then(|id| trackers.get(&key).filter(|(g, e, n, _)| (*g, *e, *n) == id))
            .and_then(|(_, _, _, tracker)| {
                mirror.observation_state().and_then(|state| {
                    let bytes = tracker.temporary_bytes(state, change);
                    let slot = adapter
                        .inner
                        .body_events
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    temporary_reservation = slot.as_ref().and_then(|sender| {
                        if tracker.exceeds_item_limit(state, change) {
                            sender.reject_budget();
                            None
                        } else {
                            sender.try_reserve_temporary(bytes)
                        }
                    });
                    if temporary_reservation.is_none() {
                        budget_refused = true;
                        return None;
                    }
                    Some(tracker.prepare(state, change))
                })
            });
        if budget_refused {
            trackers.clear();
        }
        let apply_result = mirror.apply(&lease, change);
        match apply_result {
            Ok(eff) => {
                if eff.changed {
                    if let (Some(id), Some(revision), Some(state)) = (
                        identity,
                        change["revision"].as_u64(),
                        mirror.observation_state(),
                    ) {
                        let changes = if change["type"] == "snapshot" {
                            let mut tracker = super::observation::BodyPatchTracker::default();
                            tracker.baseline(state);
                            trackers.insert(key.clone(), (id.0, id.1, id.2, tracker));
                            vec![super::observation::BodyChange::Baseline]
                        } else if let (Some(prepared), Some((_, _, _, tracker))) =
                            (prepared.take(), trackers.get_mut(&key))
                        {
                            tracker.finish(state, prepared)
                        } else {
                            let mut tracker = super::observation::BodyPatchTracker::default();
                            tracker.baseline(state);
                            trackers.insert(key.clone(), (id.0, id.1, id.2, tracker));
                            vec![super::observation::BodyChange::Baseline]
                        };
                        let slot = adapter
                            .inner
                            .body_events
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        if adapter.inner.body_generation.load(Ordering::SeqCst) == id.0 {
                            if let Some(sender) = slot.as_ref() {
                                let scope = super::observation::CaptureScope {
                                    capture_generation: id.0,
                                    owner_epoch: id.1,
                                    owner_generation: id.2,
                                    host_key: key.host_id.clone(),
                                    thread_key: key.thread_id.clone(),
                                };
                                if !sender.try_send(super::observation::BodyFrame {
                                    scope,
                                    revision,
                                    clock: arrival,
                                    changes,
                                }) {
                                    trackers.clear();
                                }
                            }
                        }
                    }
                    drop(prepared);
                    drop(temporary_reservation.take());
                    drop(producer.take());
                    drop(owners);
                    // 复审 round 6（Q1）：caps 与盖章**同一临界区**——发布 payload
                    // 声称的观察版本（seal）必须与生成它的 caps 观察同一边界。旧
                    // 代码在锁外读 caps：窗内完成的「关闭设置 + 禁用发布（seq=N）」
                    // 会被旧 caps 生成的 payload 以 seal=N、CAS(N→N+1) 合法覆盖，
                    // availability 从 read_only 回翻（W1 的 CAS 只封「检查后」窗，
                    // 封不了「读 caps → 取得镜像锁」窗）。锁纪律（T3 同款论证）：持
                    // 镜像锁读取 caps = profile（std 叶子锁）+ auto_adapt_gate（std
                    // 短锁 → 设置 DB 单条读，生产闭包在 gate 锁内调用——该锁序自
                    // round 3 起即存在于 projection()/fresh_projection() 快照路径，
                    // 经 Gate G/H/I 复核；反向序不存在——设置 DB 锁持有者是同步代
                    // 码，不可能再 await 镜像锁）。
                    let caps = adapter.effective_projection_caps();
                    let (mut proj, witnesses) = adapter.project_mirror(&key, mirror, caps);
                    // 复审 round 5（W1）：发布路径的 payload 也以**镜像临界区内**
                    // 的盖章声明其内容版本（T3 快照同款边界）——发布点的 CAS 以
                    // 它为比较值，「内容观察」与「发布资格取得」才有共同的版本轴。
                    proj.local_seq = adapter.seal_snapshot_seq();
                    let hint = adapter.capture_hint_observation_with_witnesses(
                        &key,
                        mirror,
                        &proj.async_questions,
                        &witnesses,
                    );
                    fresh = Some((proj, hint));
                    // 2026-10-19 复审 P2-2：触发判据 = 列表不完整 **或** items 未加载/
                    // 淘汰（itemsView）——列表完整不代表正文完整，不能等 Desktop
                    // 自己打开才补全
                    if mirror.needs_hydration() {
                        history_needed = true;
                    }
                } else {
                    drop(prepared);
                    drop(temporary_reservation.take());
                    drop(producer.take());
                    if eff.need_snapshot {
                        // revision 缺口/未知 change 形态/缺 revision：stale + 重拉
                        need_recover = true;
                    }
                }
            }
            Err(_) => {
                drop(prepared);
                drop(temporary_reservation.take());
                drop(producer.take());
                // 非法/预算超限：apply 内已置 stale；同样触发有界重拉
                need_recover = true;
            }
        }
        // Source/live：apply 的新 lease 路径走 clear_state，会清掉 apply 前装订的
        // owner proof——同锁以当前 lease 的**已验证** proof 重绑（原子 live + 完整
        // lease 全等复核，不伪造）；proof 失效/lease 漂移不重绑 → freeze 按
        // 未知/撤销拒绝（错误/旧 owner 帧路径照旧拒）。
        if let Some(proof) = source_owner_proof.as_ref() {
            if proof.is_live() && proof.lease() == &lease {
                mirror.bind_owner_proof(proof.clone());
            }
        }
        // Source/live 门禁（修复合同 §1）：apply 的任何结果（changed/QUIET/
        // need_snapshot/Err）都在**同一 mirrors 无 await 同步段内** freeze →
        // finish_source_change——按实际镜像串行修改顺序记账；need_snapshot/error
        // 保留旧 raw 也完成失败观察，不能因未发 projection 而留下旧 healthy。
        // 有其他在途 mutation 时 finish 只记账不发布（内部返回 Updating）。
        if let (Some(live), Some(update)) = (source_live.as_ref(), source_update.take()) {
            let observed =
                adapter.freeze_question_skip_source_locked(&key, mirror, update.base_source_seq());
            let _ = live.finish_source_change(update, observed);
        }
        if let Some((projection, _)) = fresh.as_mut() {
            adapter.overlay_question_display_locked(&key, Some(mirror), projection);
        }
    }
    drop(_final_gate_guard);
    if fresh.is_some() || need_recover {
        adapter.notify_auto_relay_mirror_change();
    }
    if need_recover {
        if estimate_followed {
            adapter.invalidate_body_observation();
        }
        // 先发布 stale 投影（SSE 不能停在旧视图），再有界重拉
        publish_projection(adapter, &key).await;
        spawn_stale_refollow(adapter.clone(), key.clone(), current_conn(adapter).await);
    }
    if let Some((p, hint_observation)) = fresh {
        // C3：状态应用驱动的提交屏障清理——pending 消失或重现换 token 即解除旧
        // Unknown 屏障（不等下一次 respond 入口），新卡立即可答
        cleanup_inflight_for(adapter, &key.thread_id, &p.pending).await;
        // 复审 round 5（W1/V3 收口）测试缝：镜像锁已释放、cleanup 等待已完成、
        // 发布序号尚未取得的定序窗（生产恒 None 直通）——复审原文指认的生产
        // 异步竞争窗。
        adapter.run_state_publish_gate();
        // 复审 round 4（V1）一致性：队列暂停事实盖章（镜像锁已释放）——状态帧
        // 路径的发布若漏盖，暂停中的线程会带着 mirror 缺省 false 广播「未暂停」
        // 假状态。#172/T9a：探测只读事实。
        // 复审 round 5（W1）：发布走全入口统一的内容版本协议——CAS 预留（比较值
        // = 临界区内的盖章）；等待窗内被并发发布越过 → 重观察后再预留，旧观察
        // 不再以发送时刻取得更大序号（W1② 红测窗口）。
        let p = adapter.stamp_queue_pause(&key, p);
        let p = adapter.stamp_probe_status(p);
        // L2（2026-11-05）：**状态帧推送路径也要写穿持久提示**。
        // 此前全仓库只有 `projection()` 尾部（:4730）会 persist，而桌面端作答
        // 走的是 `handle_state_changed` 的这条正常发布分支——于是「移动端视图
        // 实时清卡、DB hint 仍停在 pending」；页面没开该会话时更是无限期滞后，
        // 下次投影又会拿旧 hint 产出占位/待作答。
        // 空列表仍会检查同 scope 的待写事实；镜像锁已释放后再执行数据库写入。
        // A2.2/T8 + A3.1/T9：写穿入队单 worker——L2 位置合同保留（写穿仍由
        // 正常发布分支发起），桌面答完后的广播不再被落库等待拖住。
        if let Some(hint) = hint_observation {
            adapter.enqueue_persist_authorized_hints(hint);
        }
        adapter.publish_fresh_projection(&key, p).await;
        if history_needed {
            maybe_request_complete_history(adapter, &key).await;
        }
    }
}

/// C3：把该 thread 的 BlockedUnknown 提交屏障与当前投影对齐——(request_key, token)
/// 仍与在场卡完全一致才保留；消失/换 token 的旧屏障解除（Dispatching 不动）。
async fn cleanup_inflight_for(
    adapter: &DesktopIpcAdapter,
    thread_id: &str,
    pending: &[PendingView],
) {
    let live: std::collections::HashMap<&str, &str> = pending
        .iter()
        .map(|p| (p.request_key.as_str(), p.context_token.as_str()))
        .collect();
    // Source/live（修复合同 §2）：token 变化清理既有未知占位时，先失效 Claims
    // adapter 层再变更，变更与完整占位集合提交同在原 inflight 锁内完成（不借此
    // 无条件推进 sourceSeq——闸门事实不进 source 语义键）。
    let claims_update = adapter.begin_claims_adapter_layer(thread_id);
    let mut inflight = adapter.inner.inflight.lock().await;
    inflight.retain(|(tid, rk), entry| {
        !(tid == thread_id
            && entry.state == InflightState::BlockedUnknown
            && match live.get(rk.as_str()) {
                None => true,
                Some(cur) => Some(*cur) != entry.token.as_deref(),
            })
    });
    let claims = DesktopIpcAdapter::collect_adapter_claims(&inflight, thread_id);
    adapter.submit_adapter_claims_locked(claims_update, Ok(claims));
    drop(inflight);
}

/// R1：消费 need_snapshot/apply error 的有界重拉——复用 probe 定案
///（再声明 following 即得新 snapshot），最多 3 次、间隔 500ms；成功即停，
/// 3 次失败保持 stale 并停止（等下次事件/ensure 救活）。
fn spawn_stale_refollow(
    adapter: DesktopIpcAdapter,
    key: ThreadKey,
    conn: Option<ConnectionHandle>,
) {
    let Some(conn) = conn else { return };
    tokio::spawn(async move {
        for attempt in 0..3u32 {
            if attempt > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            }
            if adapter.inner.stopping.load(Ordering::SeqCst) || conn.is_closed() {
                return;
            }
            if is_fresh(&adapter, &key).await {
                return; // 已被并发恢复救活
            }
            if declare_following(&conn, &key).await.is_err() {
                continue;
            }
            // 等新 snapshot 落进镜像（正常路径恢复）
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
            loop {
                if is_fresh(&adapter, &key).await {
                    return;
                }
                if std::time::Instant::now() >= deadline {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        }
        // 3 次失败：保持 stale 并停止（等下次事件/ensure）
    });
}

async fn is_fresh(adapter: &DesktopIpcAdapter, key: &ThreadKey) -> bool {
    let mirrors = adapter.inner.mirrors.lock().await;
    mirrors
        .get(key)
        .is_some_and(|m| !m.is_stale() && m.revision().is_some())
}

/// 发布该 thread 的当前投影（短锁读取后发广播）。
async fn publish_projection(adapter: &DesktopIpcAdapter, key: &ThreadKey) {
    adapter.ensure_question_display(key).await;
    // A2.2/T8：冷载后台触发——发布路径不等待 hints 装载（慢库合同 r1/r2）。
    adapter.kick_interaction_hints_background(key);
    // 终审 Blocker 1：发布路径只后台刷新（不读共享 Store）。
    adapter.kick_pause_fact(key);
    adapter.kick_adapt_fact();
    // 复审 round 6（Q1）测试缝：「caps 观察窗」（修复后 caps 在临界区内读取，无害
    // 定序——见 handle_state_changed 同款注释）。
    adapter.run_caps_observe_gate("publish_projection");
    // T02：暂停事实在镜像锁外读取。
    let projection = {
        let mut mirrors = adapter.inner.mirrors.lock().await;
        // 复审 round 6（Q1）：caps 与盖章同一临界区（Q1① 同款论证与锁纪律）——
        // 窗内完成的禁用发布不得被锁外旧 caps 生成的 payload 覆盖。
        let caps = adapter.effective_projection_caps();
        mirrors.get_mut(key).map(|m| {
            let (mut p, witnesses) = adapter.project_mirror(key, m, caps);
            // 复审 round 5（W1）：发布 payload 以镜像临界区内的盖章声明内容版本
            //（handle_state_changed 同款）——发布点的 CAS 以它为比较值。
            p.local_seq = adapter.seal_snapshot_seq();
            let hint = adapter.capture_hint_observation_with_witnesses(
                key,
                m,
                &p.async_questions,
                &witnesses,
            );
            (p, hint)
        })
    };
    if let Some((p, hint)) = projection {
        if let Some(hint) = hint {
            // A2.2/T8 + A3.1/T9：写穿入队单 worker（interaction_hint_io 串行
            // 纪律由 worker 保留）。
            adapter.enqueue_persist_authorized_hints(hint);
        }
        // 复审 R-T4：队列暂停事实（镜像锁已释放）+ #172/T9a：探测只读事实。
        // 复审 round 5（W1）：CAS 预留发布（全入口统一协议）；被并发发布越过
        // → 重观察后再预留。
        let p = adapter.stamp_queue_pause(key, p);
        let p = adapter.stamp_probe_status(p);
        adapter.publish_fresh_projection(key, p).await;
    }
}

async fn current_conn(adapter: &DesktopIpcAdapter) -> Option<ConnectionHandle> {
    let conn = adapter.inner.conn.lock().await;
    conn.as_ref().filter(|c| !c.is_closed()).cloned()
}

/// 只读 hydrate 状态（per thread）：owner 世代隔离 + 有界重试。
#[derive(Clone, Copy)]
struct Hydration {
    /// 发起时的 owner generation（换代即重置，旧世代回执一律不收敛新世代）
    generation: u64,
    attempts: u32,
    in_flight: bool,
}

/// 每 (thread, owner 世代) 的只读加载尝试上限（超过即本 follow 放弃自动加载，
/// 等待重跟随/换代重置；只读加载绝不自动重试写操作）。
const HYDRATE_MAX_ATTEMPTS: u32 = 3;
/// 重试间隔（有界退避，非风暴）。
const HYDRATE_RETRY_MS: u64 = 1_000;
/// 成功后等镜像吃到对应 snapshot 的预算（revision 核对；**超时按未收敛处理**
/// ——走有界重试，不虚称收敛；无 revision 载荷的回执才按事件流推进直接收敛）。
const HYDRATE_SETTLE_MS: u64 = 5_000;

/// R1.4 + 2026-10-18 形态适配：Turn 列表不完整（history.isComplete ≠ true）→ v1
/// **只读** load-complete-history（mutating=false，params 带 conversationId 与
/// hostId）。状态机语义：
/// * **在飞去重**：同 thread 已有在飞加载 → 本次触发直接返回；
/// * **换代隔离**：记录发起时的 owner generation——换代（follow 重绑即清）后旧
///   状态作废，旧连接的迟到回执不收敛新世代；
/// * **有界重试**：失败/超时不再「曾请求即永久锁死」——attempts < 上限时退避重试；
/// * **结果核对**：RPC Accepted 且返回目标 revision → 等镜像 revision 追平才算
///   收敛（无 revision 载荷按事件流推进处理，直接收敛）。
async fn maybe_request_complete_history(adapter: &DesktopIpcAdapter, key: &ThreadKey) {
    // 当前 lease 世代（无 lease = 不该有镜像触发，防御返回）
    let generation = match adapter.inner.owners.lock().await.current(key) {
        Some(lease) => lease.generation,
        None => return,
    };
    // 短锁：在飞去重 + 占位（占位在任务收尾统一清）
    {
        let mut hydrations = adapter.inner.history_hydrations.lock().await;
        match hydrations.get_mut(key) {
            Some(h) if h.generation == generation => {
                if h.in_flight {
                    return; // 在飞：去重
                }
                if h.attempts >= HYDRATE_MAX_ATTEMPTS {
                    return; // 本 follow 放弃（重跟随/换代后重置）
                }
                h.in_flight = true;
            }
            Some(_) => {
                // 换代残留：重置计数
                *hydrations.get_mut(key).unwrap() = Hydration {
                    generation,
                    attempts: 0,
                    in_flight: true,
                };
            }
            None => {
                hydrations.insert(
                    key.clone(),
                    Hydration {
                        generation,
                        attempts: 0,
                        in_flight: true,
                    },
                );
            }
        }
    }
    let Some(conn) = current_conn(adapter).await else {
        // 连接缺位：清在飞（下一次事件可再触发）
        // P3-1（复审）：清位须同代——旧触发不得误清新世代的在飞占位
        if let Some(h) = adapter.inner.history_hydrations.lock().await.get_mut(key) {
            if h.generation == generation {
                h.in_flight = false;
            }
        }
        return;
    };
    let Ok(version) = conn.version_of("thread-follower-load-complete-history") else {
        if let Some(h) = adapter.inner.history_hydrations.lock().await.get_mut(key) {
            if h.generation == generation {
                h.in_flight = false;
            }
        }
        return;
    };
    let c = conn.clone();
    let k = key.clone();
    let adapter = adapter.clone();
    tokio::spawn(async move {
        let mut attempt = {
            let mut hydrations = adapter.inner.history_hydrations.lock().await;
            // P2-1（复审）：占位可能在 spawn 前的 await 点被 follow 重绑清态——
            // 已被清除 = 本次加载本就作废（新世代自己会发起），直接退出不 panic
            match hydrations.get_mut(&k) {
                Some(h) if h.generation == generation => {
                    h.attempts += 1;
                    h.attempts
                }
                _ => return,
            }
        };
        loop {
            // 换代守卫：owner 已换代 → 本次加载作废（状态已随 follow 重绑清除）
            let current_generation = adapter
                .inner
                .owners
                .lock()
                .await
                .current(&k)
                .map(|l| l.generation);
            if current_generation != Some(generation) {
                break;
            }
            // 只读：mutating=false、不携带 target/validity（结果只影响后续 snapshot；
            // 调用形态与复审探针实测成功形态一致——broadcast 定位 owner）
            let outcome = c
                .request(RpcRequest {
                    method: "thread-follower-load-complete-history".into(),
                    params: json!({ "conversationId": k.thread_id, "hostId": k.host_id }),
                    version: Some(version),
                    target: None,
                    mutating: false,
                    validity: None,
                    source_client_id: None,
                    timeout_ms: None,
                    action_id: None,
                    compat_licensed: false,
                    deadline: None,
                    pre_dispatch_turns: Default::default(),
                    interaction_recheck: None,
                    async_write_recheck: None,
                    wire_text: None,
                })
                .await;
            let accepted = matches!(outcome.delivery, super::types::Delivery::Accepted);
            let target_rev = outcome
                .result
                .as_ref()
                .and_then(|r| r.get("revision"))
                .and_then(Value::as_u64);
            if accepted {
                // 结果核对：有目标 revision → 等镜像追平（有界）；无 → snapshot 由
                // 事件流推进，直接收敛
                let settled = match target_rev {
                    Some(target) => {
                        let deadline = tokio::time::Instant::now()
                            + std::time::Duration::from_millis(HYDRATE_SETTLE_MS);
                        loop {
                            let current = {
                                let mirrors = adapter.inner.mirrors.lock().await;
                                mirrors.get(&k).and_then(|m| m.revision())
                            };
                            if current.is_some_and(|rev| rev >= target) {
                                break true;
                            }
                            if tokio::time::Instant::now() >= deadline {
                                break false; // 目标 revision 未达成 = 未收敛（走有界重试）
                            }
                            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                        }
                    }
                    None => true,
                };
                if settled {
                    break;
                }
                // revision 未追平：按失败走有界重试
            }
            if attempt >= HYDRATE_MAX_ATTEMPTS {
                break; // 有界：本 follow 放弃（重跟随/换代后可再发起）
            }
            tokio::time::sleep(std::time::Duration::from_millis(HYDRATE_RETRY_MS)).await;
            // 退避后再验世代（睡眠期间可能已换代/断开）
            let still_same = adapter
                .inner
                .owners
                .lock()
                .await
                .current(&k)
                .map(|l| l.generation)
                == Some(generation);
            if !still_same {
                break;
            }
            let mut hydrations = adapter.inner.history_hydrations.lock().await;
            match hydrations.get_mut(&k) {
                Some(h) if h.generation == generation => {
                    h.attempts += 1;
                    attempt = h.attempts;
                }
                _ => break, // 已被重跟随清态：让新世代自己发起
            }
        }
        // 收口：本世代在飞标志清位（成功收敛 / 放弃都一样——放弃态由 attempts 上限
        // 挡住后续触发）
        let mut hydrations = adapter.inner.history_hydrations.lock().await;
        if let Some(h) = hydrations.get_mut(&k) {
            if h.generation == generation {
                h.in_flight = false;
            }
        }
    });
}

/// R2.1：owner 广播 disconnected → 清该 client 全部 lease；受影响 thread 的
/// mirror invalidate（视图+token 全清）并逐个发布 stale 投影。
async fn handle_client_status_changed(adapter: &DesktopIpcAdapter, frame: &Value) {
    let Some(client_id) = frame["params"]["clientId"].as_str() else {
        return;
    };
    if frame["params"]["status"].as_str() != Some("disconnected") {
        return;
    }
    // 先持 final_gate_sync 再读取/作废 owners 与 mirrors，确保权威 lease 作废不会抢在解除提交之前生效。
    adapter.run_caps_observe_gate("client_status_changed");
    let pending_revocations;
    let affected: Vec<ThreadKey>;
    let mut projections = Vec::new();
    {
        let _final_gate_guard = adapter.inner.final_gate_sync.lock().await;
        let mut mirrors = adapter.inner.mirrors.lock().await;
        let candidates: Vec<ThreadKey> = mirrors.keys().cloned().collect();
        let (aff, pending) = {
            let mut owners = adapter.inner.owners.lock().await;
            let aff: Vec<ThreadKey> = candidates
                .into_iter()
                .filter(|k| {
                    owners
                        .current(k)
                        .map(|l| l.client_id == client_id)
                        .unwrap_or(false)
                })
                .collect();
            owners.invalidate_client(client_id);
            let pending = owners.take_pending_revocations();
            (aff, pending)
        };
        affected = aff;
        pending_revocations = pending;
        if !affected.is_empty() {
            // 复审 round 6（Q1）：caps 与盖章同一临界区（Q1① 同款论证与锁纪律）。
            let caps = adapter.effective_projection_caps();
            for key in &affected {
                if let Some(m) = mirrors.get_mut(key) {
                    m.invalidate();
                    let (mut p, _) = adapter.project_mirror(key, m, caps);
                    // 复审 round 5（W1）：发布 payload 以镜像临界区内的盖章声明内容
                    // 版本——发布点的 CAS 以它为比较值。
                    p.local_seq = adapter.seal_snapshot_seq();
                    projections.push((key.clone(), p));
                }
            }
        }
    }
    adapter.spawn_authority_revocations(pending_revocations);
    if affected.is_empty() {
        return;
    }
    // Source/live（修复合同 §6 行 2）：owner 撤销已通过 proof 原子可见（不等取得
    // mirrors 锁）；此处同步失效受影响 source 与 Claims adapter 层——换代/失效后
    // 不保留可用 source，adapter 占位范围打回 Unknown（较早读出的空集合/鉴权结果
    // 不能覆盖真实撤销）。
    if let Some(live) = adapter.question_skip_live() {
        for key in &affected {
            if let Ok(update) = live.begin_source_change(key) {
                let _ = live.finish_source_change(update, Err(LiveRefusal::OwnerLost));
            }
            if let Ok(update) =
                live.begin_claims_change(key, ClaimsLayer::Adapter, ClaimsScope::Full)
            {
                let _ = live.finish_claims_change(update, Err(LiveRefusal::Unknown));
            }
        }
    }
    let affected_observation = {
        let trackers = adapter
            .inner
            .body_trackers
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        affected.iter().any(|key| trackers.contains_key(key))
    };
    if affected_observation {
        adapter.invalidate_body_observation();
    }
    if !projections.is_empty() {
        adapter.notify_auto_relay_mirror_change();
    }
    {
        let mut inflight = adapter.inner.inflight.lock().await;
        inflight.retain(|(tid, _), _| !affected.iter().any(|k| &k.thread_id == tid));
    }
    for (key, p) in projections {
        // 复审 round 4（V1）一致性：队列暂停事实盖章（镜像锁已释放）——失效投影
        // 若漏盖，暂停中的线程会在断连广播里带 mirror 缺省 false（假「未暂停」）。
        // #172/T9a：探测只读事实。
        // 复审 round 5（W1）：CAS 预留发布（全入口统一协议）；被并发发布越过
        // → 重观察后再预留（重观察经 `projection()` 出口，失效镜像给出同样
        // 如实的 stale 内容）。
        let p = adapter.stamp_queue_pause(&key, p);
        let p = adapter.stamp_probe_status(p);
        adapter.publish_fresh_projection(&key, p).await;
    }
    // 2026-10-17 复审 C2：owner 失效但 socket 仍活着——连接级恢复循环不会触发；
    // 主动重新 discovery/follow 让新 owner 接管（重新接管的帧才能落进镜像），
    // 不依赖手机下次 GET
    spawn_same_socket_recovery(adapter.clone(), affected);
}
/// R2.3：owner 问「谁在跟随」——当前关注集包含该 conversation 才回
/// broadcast thread-stream-following-changed {following:true}（version 按表）。
async fn handle_following_status(
    adapter: &DesktopIpcAdapter,
    conn: &ConnectionHandle,
    frame: &Value,
) {
    let Some(conversation_id) = frame["params"]["conversationId"].as_str() else {
        return;
    };
    let key = ThreadKey {
        host_id: "local".into(),
        thread_id: conversation_id.to_string(),
    };
    let following = {
        let f = adapter.inner.followings.lock().await;
        f.is_following(&key)
    };
    if !following {
        return;
    }
    let Ok(version) = conn.version_of("thread-stream-following-changed") else {
        return;
    };
    let _ = conn
        .broadcast(
            "thread-stream-following-changed",
            version,
            json!({
                "conversationId": conversation_id,
                "hostId": "local",
                "following": true,
            }),
        )
        .await;
}

/// 全部 mirror stale + 发布。`invalidate=true`（owner 失效）清视图与 token；
/// `false`（断线/reset）保留最后视图只读。
async fn mark_all_mirrors_stale(adapter: &DesktopIpcAdapter, invalidate: bool) {
    // 复审 round 6（Q1）测试缝：「caps 观察窗」（修复后 caps 在临界区内读取，无害
    // 定序——见 handle_state_changed 同款注释）。
    adapter.run_caps_observe_gate("mark_all_mirrors_stale");
    let mut projections = Vec::new();
    {
        let _final_gate_guard = adapter.inner.final_gate_sync.lock().await;
        let mut mirrors = adapter.inner.mirrors.lock().await;
        // 复审 round 6（Q1）：caps 与盖章同一临界区（Q1① 同款论证与锁纪律）。
        let caps = adapter.effective_projection_caps();
        for (key, mirror) in mirrors.iter_mut() {
            let publish = if invalidate {
                mirror.invalidate();
                true
            } else if !mirror.is_stale() {
                mirror.mark_stale();
                true
            } else {
                false
            };
            if publish {
                // Source/live（合同 §6 行 2）：先失效受影响 source（mirror 已置
                // stale/invalidate，槽位不得保留可用 source）。
                adapter.invalidate_question_skip_source(key, LiveRefusal::SourceIncomplete);
                let (mut p, _) = adapter.project_mirror(key, mirror, caps);
                // 复审 round 5（W1）：发布 payload 以镜像临界区内的盖章声明其内容
                // 版本——发布点的 CAS 以它为比较值。
                p.local_seq = adapter.seal_snapshot_seq();
                projections.push((key.clone(), p));
            }
        }
    }
    if !projections.is_empty() {
        adapter.notify_auto_relay_mirror_change();
    }
    for (key, p) in projections {
        // 复审 round 4（V1）一致性：队列暂停事实盖章（镜像锁已释放）——断线/reset
        // 的 stale 投影若漏盖，暂停中的线程会带 mirror 缺省 false 广播假「未暂停」。
        // #172/T9a：探测只读事实。
        // 复审 round 5（W1）：CAS 预留发布（全入口统一协议）；被并发发布越过
        // → 重观察后再预留。
        let p = adapter.stamp_queue_pause(&key, p);
        let p = adapter.stamp_probe_status(p);
        adapter.publish_fresh_projection(&key, p).await;
    }
}

/// 关注集中的 thread（mirror 键 ∩ 关注集；两锁顺序读取，不嵌套）。
async fn followed_keys(adapter: &DesktopIpcAdapter) -> Vec<ThreadKey> {
    let mirror_keys: Vec<ThreadKey> = {
        let mirrors = adapter.inner.mirrors.lock().await;
        mirrors.keys().cloned().collect()
    };
    let followings = adapter.inner.followings.lock().await;
    mirror_keys
        .into_iter()
        .filter(|k| followings.is_following(k))
        .collect()
}

#[cfg(test)]
mod recovery_queue_tests {
    //! 第四轮复审 B2：RecoveryQueue 交接契约——「取空待办」与「释放消费者资格」
    //! 原子性（同一临界区）与多生产者零丢失。

    use super::*;

    fn key(id: &str) -> ThreadKey {
        ThreadKey {
            host_id: "local".into(),
            thread_id: id.into(),
        }
    }

    /// B2 契约：take 空 = 资格原子释放；随后 enqueue 必然获得新消费者资格，
    /// `pending=[B], running=false`（无消费者）的状态不可能出现。
    #[test]
    fn take_empty_releases_running_atomically_and_later_enqueue_gets_consumer() {
        let mut q = RecoveryQueue::default();
        assert!(q.enqueue([key("A")]), "首个入队者获得消费者资格");
        assert_eq!(q.take_or_release(), Some(vec![key("A")]));
        // 任务处理完（批为空）再 take：空 ⇒ 原子释放资格
        assert_eq!(q.take_or_release(), None);
        assert!(!q.running, "资格已随 take 空原子释放");
        // 退出边界瞬间入队 B：必然拿到资格（新消费者接管），不出现无消费者状态
        assert!(q.enqueue([key("B")]), "资格释放后的入队必须获得新消费者");
        assert_eq!(q.take_or_release(), Some(vec![key("B")]));
        assert_eq!(q.take_or_release(), None);
        assert!(!q.running);
    }

    /// B2 契约：在飞期间入队不获资格（单飞），但 keys 必在待办中等待消费
    ///（任务已把首批 take 走，后到的 B 单独等下一轮）。
    #[test]
    fn enqueue_while_running_waits_in_pending() {
        let mut q = RecoveryQueue::default();
        assert!(q.enqueue([key("A")]));
        assert_eq!(q.take_or_release(), Some(vec![key("A")]), "首批被任务取走");
        assert!(!q.enqueue([key("B")]), "在飞期间入队不获资格");
        assert_eq!(q.pending.len(), 1, "B 必在待办等待消费");
        assert_eq!(q.take_or_release(), Some(vec![key("B")]));
    }

    /// B2 契约：中途退出（连接断/停机）= keys 放回 + 资格释放（同临界区）。
    #[test]
    fn requeue_and_release_keeps_keys_and_frees_consumer() {
        let mut q = RecoveryQueue::default();
        assert!(q.enqueue([key("A")]));
        q.requeue_and_release([key("A"), key("B")]);
        assert!(!q.running);
        assert_eq!(q.pending.len(), 3, "原 A（未消费）+ 放回的 A/B 都在待办");
        assert!(q.enqueue([key("C")]), "资格已释放：后来者接管");
        let taken = q.take_or_release().expect("keys");
        assert_eq!(
            taken.len(),
            4,
            "放回的 keys（原A+放回A/B）与新入队 C 都被一并消费"
        );
    }

    /// B2 压力：多生产者并发入队、单消费者循环 take_or_release——零丢失、零重复、
    /// 终态 running=false 且 pending 空（真实线程交错打在交接窗口上）。
    #[test]
    fn concurrent_producers_single_consumer_lose_nothing() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::Arc;
        const PRODUCERS: usize = 4;
        const PER_PRODUCER: usize = 500;
        let queue = Arc::new(std::sync::Mutex::new(RecoveryQueue::default()));
        let consumed = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let done = Arc::new(AtomicBool::new(false));
        let produced_total = Arc::new(AtomicUsize::new(0));

        let mut handles = Vec::new();
        for p in 0..PRODUCERS {
            let queue = queue.clone();
            let consumed = consumed.clone();
            let produced_total = produced_total.clone();
            handles.push(std::thread::spawn(move || {
                for i in 0..PER_PRODUCER {
                    let k = key(&format!("p{p}-i{i}"));
                    let start = {
                        let mut q = queue.lock().unwrap();
                        q.enqueue([k])
                    };
                    produced_total.fetch_add(1, Ordering::SeqCst);
                    if start {
                        // 本线程获得消费者资格：驱动消费循环至 take 空（原子释放）
                        loop {
                            let consumed_now = {
                                let mut q = queue.lock().unwrap();
                                q.take_or_release()
                            };
                            match consumed_now {
                                Some(keys) => {
                                    let mut c = consumed.lock().unwrap();
                                    c.extend(keys.into_iter().map(|k| k.thread_id));
                                }
                                None => break, // 资格已原子释放；由后续 enqueue 接管
                            }
                        }
                    }
                }
            }));
        }
        // 独立常驻消费者（任意时刻拿到资格就消费）
        let consumer_queue = queue.clone();
        let consumer_consumed = consumed.clone();
        let consumer_done = done.clone();
        let consumer = std::thread::spawn(move || loop {
            if consumer_done.load(Ordering::SeqCst) {
                break;
            }
            let consumed_now = {
                let mut q = consumer_queue.lock().unwrap();
                q.take_or_release()
            };
            match consumed_now {
                Some(keys) => {
                    let mut c = consumer_consumed.lock().unwrap();
                    c.extend(keys.into_iter().map(|k| k.thread_id));
                }
                None => std::thread::sleep(std::time::Duration::from_micros(50)),
            }
        });
        for h in handles {
            h.join().unwrap();
        }
        // 全部生产完成后等消费者排空，再停
        loop {
            let consumed_now = {
                let mut q = queue.lock().unwrap();
                q.take_or_release()
            };
            match consumed_now {
                Some(keys) => {
                    let mut c = consumed.lock().unwrap();
                    c.extend(keys.into_iter().map(|k| k.thread_id));
                }
                None => break,
            }
        }
        done.store(true, Ordering::SeqCst);
        consumer.join().unwrap();

        let produced = produced_total.load(Ordering::SeqCst);
        let mut c = consumed.lock().unwrap();
        assert_eq!(c.len(), produced, "零丢失（含资格交接窗口）");
        c.sort();
        c.dedup();
        assert_eq!(c.len(), produced, "零重复消费");
        let q = queue.lock().unwrap();
        assert!(q.pending.is_empty() && !q.running, "终态无残留无消费者");
    }
}

#[cfg(test)]
mod dispatch_tests {
    //! T7-R3：派发版本号**只从方法表解析**——方法不在表里 = 明确方法缺失 →
    //! `NotSent`（证明不再像旧实现那样在组装侧硬编码 `version = 1` 放行）。
    //! 方法表新增项（file 决策方法）的取证见 profile.rs 单测与 observed/README.md。

    use super::*;
    use crate::services::codex_desktop_ipc::connection;

    type ConnectFuture<'a> = Pin<
        Box<
            dyn std::future::Future<Output = Result<super::super::transport::BoxIo, ProtocolError>>
                + Send
                + 'a,
        >,
    >;

    /// 本模块不建真实连接：dispatch 在版本解析阶段即返回，连接只作为 `Some` 存在。
    pub(super) struct NoopConnector;

    impl Connector for NoopConnector {
        fn connect(&self) -> ConnectFuture<'_> {
            Box::pin(async { Err(ProtocolError::Disconnected("test connector".into())) })
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[expect(clippy::await_holding_lock)]
    async fn b1_probe_stamp_does_not_wait_for_real_device_store() {
        use crate::remote::codex_ipc::StoreProbeLedger;
        use crate::remote::pairing::DeviceStore;
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        let _ = crate::database::schema::init(&conn);
        crate::database::migration::migrate(&conn).unwrap();
        let db = Arc::new(std::sync::Mutex::new(conn));
        let adapter = DesktopIpcAdapter::new(
            Arc::new(NoopConnector),
            ProtocolProfile::unverified("macos", "test-build"),
        );
        adapter.set_probe_key_override(Some("macos|test-build|cli|1".into()));
        adapter.set_probe_ledger(Arc::new(StoreProbeLedger::for_test(DeviceStore::Owned(
            db.clone(),
        ))));
        let projection = ThreadMirror::new(ThreadKey {
            host_id: "local".into(),
            thread_id: "probe-test".into(),
        })
        .project(adapter.current_caps());
        // 持锁等待 stamp 完成，验证真实设备库忙时读取状态仍能返回。
        let guard = db.lock().unwrap();
        let worker = adapter.clone();
        let mut stamp = tokio::spawn(async move { worker.stamp_probe_status(projection) });
        // 超时仅限制测试等待；先释放真实共享 DB 锁，再检查结果，避免遗留阻塞任务。
        let result = tokio::time::timeout(std::time::Duration::from_secs(1), &mut stamp).await;
        drop(guard);
        match result {
            Ok(joined) => assert_eq!(
                joined.expect("stamp task must not panic").probe_status,
                ProbeStatus::idle()
            ),
            Err(_) => {
                let _ = stamp.await;
                panic!("probe stamp must not wait for DeviceStore mutex");
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn b1_probe_stamp_rejects_old_epoch_during_invalidation_window() {
        let adapter = DesktopIpcAdapter::new(
            Arc::new(NoopConnector),
            ProtocolProfile::unverified("macos", "test-build"),
        );
        let probe_key = "macos|test-build|cli|1";
        adapter.set_probe_key_override(Some(probe_key.into()));
        adapter.inner.probe_status_cache.lock().unwrap().value =
            Some((0, probe_key.into(), ProbeStatus::unverified()));
        let projection = ThreadMirror::new(ThreadKey {
            host_id: "local".into(),
            thread_id: "probe-test".into(),
        })
        .project(adapter.current_caps());
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let entered = Arc::new(std::sync::Mutex::new(Some(entered_tx)));
        let (resume_tx, resume_rx) = std::sync::mpsc::channel();
        let resume = Arc::new(std::sync::Mutex::new(resume_rx));
        adapter.set_caps_observe_gate(Some(Arc::new(move |path| {
            if path == "probe_stamp_before_cache" {
                if let Some(tx) = entered.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                let _ = resume.lock().unwrap().recv();
            }
        })));
        let worker = adapter.clone();
        let stamp = tokio::spawn(async move { worker.stamp_probe_status(projection) });
        entered_rx.await.unwrap();
        adapter.inner.epoch.store(1, Ordering::SeqCst);
        *adapter.inner.probe_target.lock().unwrap() = Some(ProbeTarget {
            epoch: 1,
            platform: "macos".into(),
            build: "test-build".into(),
            key: None,
        });
        // 故意还未 invalidate，覆盖真实连接换代与缓存失效之间的窗口。
        resume_tx.send(()).unwrap();
        let result = stamp.await.unwrap();
        adapter.set_caps_observe_gate(None);
        assert_eq!(
            result.probe_status,
            ProbeStatus::idle(),
            "old epoch status must not stamp new epoch"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn b1_probe_failed_new_key_does_not_republish_old_cache() {
        struct PanicLedger(Arc<AtomicU64>);
        impl ProbeLedger for PanicLedger {
            fn get(&self, _: &str, _: &str) -> Option<super::super::probe::ProbeLedgerEntry> {
                self.0.fetch_add(1, Ordering::SeqCst);
                panic!("controlled probe read failure");
            }
            fn record(&self, _: &str, _: &str, _: &ProbeOutcome, _: Option<&str>) {}
        }
        let adapter = DesktopIpcAdapter::new(
            Arc::new(NoopConnector),
            ProtocolProfile::unverified("macos", "test-build"),
        );
        let calls = Arc::new(AtomicU64::new(0));
        adapter.set_probe_ledger(Arc::new(PanicLedger(calls.clone())));
        adapter.set_probe_key_override(Some("new-key".into()));
        adapter.inner.probe_status_cache.lock().unwrap().value =
            Some((0, "old-key".into(), ProbeStatus::unverified()));
        let projection = ThreadMirror::new(ThreadKey {
            host_id: "local".into(),
            thread_id: "probe-test".into(),
        })
        .project(adapter.current_caps());
        assert_eq!(
            adapter.stamp_probe_status(projection).probe_status,
            ProbeStatus::idle()
        );
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            loop {
                if !adapter.inner.probe_status_cache.lock().unwrap().loading {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("probe loader should finish after controlled failure");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(
            adapter
                .inner
                .probe_status_cache
                .lock()
                .unwrap()
                .value
                .is_none(),
            "old-key fact must not be treated as the new-key load result"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn b1_probe_old_key_load_cannot_replace_new_key() {
        struct OrderedLedger {
            entered: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
            release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
        }
        impl ProbeLedger for OrderedLedger {
            fn get(&self, key: &str, _: &str) -> Option<super::super::probe::ProbeLedgerEntry> {
                if key == "old-key" {
                    if let Some(tx) = self.entered.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                    self.release.lock().unwrap().recv().unwrap();
                }
                None
            }
            fn record(&self, _: &str, _: &str, _: &ProbeOutcome, _: Option<&str>) {}
        }
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let adapter = DesktopIpcAdapter::new(
            Arc::new(NoopConnector),
            ProtocolProfile::unverified("macos", "test-build"),
        );
        adapter.set_probe_ledger(Arc::new(OrderedLedger {
            entered: std::sync::Mutex::new(Some(entered_tx)),
            release: std::sync::Mutex::new(release_rx),
        }));
        adapter.set_probe_key_override(Some("old-key".into()));
        let old_adapter = adapter.clone();
        let old = tokio::spawn(async move { old_adapter.probe_status().await });
        entered_rx.await.unwrap();
        adapter.set_probe_key_override(Some("new-key".into()));
        assert_eq!(adapter.probe_status().await, ProbeStatus::unverified());
        release_tx.send(()).unwrap();
        let _ = old.await.unwrap();
        let cache = adapter.inner.probe_status_cache.lock().unwrap();
        assert_eq!(
            cache.value.as_ref().map(|(_, key, _)| key.as_str()),
            Some("new-key")
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[expect(clippy::await_holding_lock)]
    async fn b1_probe_record_db_wait_does_not_block_projection() {
        use crate::remote::codex_ipc::StoreProbeLedger;
        use crate::remote::pairing::DeviceStore;
        struct RecordingLedger {
            inner: StoreProbeLedger,
            entered: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
        }
        impl ProbeLedger for RecordingLedger {
            fn get(
                &self,
                key: &str,
                capability: &str,
            ) -> Option<super::super::probe::ProbeLedgerEntry> {
                self.inner.get(key, capability)
            }
            fn record(
                &self,
                key: &str,
                capability: &str,
                outcome: &ProbeOutcome,
                fingerprint: Option<&str>,
            ) {
                if let Some(tx) = self.entered.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                self.inner.record(key, capability, outcome, fingerprint);
            }
        }
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        let _ = crate::database::schema::init(&conn);
        crate::database::migration::migrate(&conn).unwrap();
        let db = Arc::new(std::sync::Mutex::new(conn));
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let adapter = DesktopIpcAdapter::new(
            Arc::new(NoopConnector),
            ProtocolProfile::unverified("macos", "test-build"),
        );
        adapter.set_probe_key_override(Some("macos|test-build|cli|1".into()));
        adapter.set_probe_ledger(Arc::new(RecordingLedger {
            inner: StoreProbeLedger::for_test(DeviceStore::Owned(db.clone())),
            entered: std::sync::Mutex::new(Some(entered_tx)),
        }));
        let target = adapter.probe_target_snapshot().unwrap();
        let projection = ThreadMirror::new(ThreadKey {
            host_id: "local".into(),
            thread_id: "probe-test".into(),
        })
        .project(adapter.current_caps());
        // 让探针写入卡在数据库锁上，再验证 stamp 仍能完成。
        let guard = db.lock().unwrap();
        let writing = adapter.clone();
        let writer = tokio::task::spawn_blocking(move || {
            writing.apply_read_probe_result(
                &target,
                "macos|test-build|cli|1",
                &ProbeOutcome::Probed {
                    stage: ProbeStage::P3,
                    revision: Some(1),
                    duration_ms: 1,
                },
            )
        });
        entered_rx.await.unwrap();
        let stamping = adapter.clone();
        let mut stamp = tokio::spawn(async move { stamping.stamp_probe_status(projection) });
        let result = tokio::time::timeout(std::time::Duration::from_secs(1), &mut stamp).await;
        drop(guard);
        writer.await.unwrap();
        match result {
            Ok(joined) => {
                joined.expect("stamp task must not panic");
            }
            Err(_) => {
                let _ = stamp.await;
                panic!("probe DB write must not hold a projection lock");
            }
        }
    }

    #[tokio::test]
    async fn b1_probe_sql_failure_is_not_cached_as_missing_record() {
        use crate::remote::codex_ipc::StoreProbeLedger;
        use crate::remote::pairing::DeviceStore;
        let db = Arc::new(std::sync::Mutex::new(
            rusqlite::Connection::open_in_memory().unwrap(),
        ));
        let adapter = DesktopIpcAdapter::new(
            Arc::new(NoopConnector),
            ProtocolProfile::unverified("macos", "test-build"),
        );
        adapter.set_probe_key_override(Some("macos|test-build|cli|1".into()));
        adapter.set_probe_ledger(Arc::new(StoreProbeLedger::for_test(DeviceStore::Owned(
            db.clone(),
        ))));
        // 尚无表：这是 SQL 错误，不是“查询成功但没有记录”。
        assert_eq!(adapter.probe_status().await, ProbeStatus::idle());
        assert!(adapter
            .inner
            .probe_status_cache
            .lock()
            .unwrap()
            .value
            .is_none());
        {
            let conn = db.lock().unwrap();
            let _ = crate::database::schema::init(&conn);
            crate::database::migration::migrate(&conn).unwrap();
        }
        assert_eq!(
            adapter.probe_status().await,
            ProbeStatus::unverified(),
            "恢复后必须重新查询"
        );
    }

    #[tokio::test]
    async fn schema_evidence_is_bound_to_identity_and_reprobed() {
        let adapter = DesktopIpcAdapter::new(
            Arc::new(NoopConnector),
            ProtocolProfile::unverified("macos", "unknown-a"),
        );
        adapter.set_probe_key_override(Some("macos|unknown-a|cli-a|1".into()));
        adapter.set_schema_probe_override(Some(SchemaProbeOutcome::Known(SchemaEvidence {
            fingerprint: "schema-a".into(),
            command_decisions: vec!["accept".into(), "cancel".into()],
            file_decisions: vec![],
        })));
        adapter.ensure_schema_evidence().await;
        assert!(!adapter.approval_policy().is_empty());
        adapter.inner.epoch.fetch_add(1, Ordering::SeqCst);
        *adapter.inner.probe_target.lock().unwrap() = Some(ProbeTarget {
            epoch: 1,
            platform: "macos".into(),
            build: "unknown-b".into(),
            key: None,
        });
        adapter.set_probe_key_override(Some("macos|unknown-b|cli-b|1".into()));
        assert!(adapter.approval_policy().is_empty(), "旧证据不得跨身份复用");
        adapter.ensure_schema_evidence().await;
        assert!(!adapter.approval_policy().is_empty(), "新身份应重新取证");
    }

    #[tokio::test]
    async fn b1_older_same_epoch_probe_key_resolution_cannot_replace_newer() {
        let adapter = DesktopIpcAdapter::new(
            Arc::new(NoopConnector),
            ProtocolProfile::unverified("macos", "same-build"),
        );
        adapter.set_probe_ledger(Arc::new(ProbedLedger::default()));
        let target = adapter.probe_target_snapshot().unwrap();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let old_adapter = adapter.clone();
        let old_target = target.clone();
        let old = tokio::spawn(async move {
            old_adapter
                .resolve_probe_key_with(&old_target, async {
                    started_tx.send(()).unwrap();
                    release_rx.await.unwrap();
                    "cli-a".to_string()
                })
                .await
        });
        started_rx.await.unwrap();
        adapter
            .resolve_probe_key_with(&target, async { "cli-b".to_string() })
            .await;
        release_tx.send(()).unwrap();
        assert_eq!(old.await.unwrap(), "cli-a");
        let _ = adapter.reuse_ledger_evidence(&target, "cli-a");
        assert!(
            !adapter.state_evidence_current(),
            "stale key evidence must not authorize the current target"
        );
        assert_eq!(
            adapter.probe_target_snapshot().unwrap().key.as_deref(),
            Some("cli-b")
        );
    }

    #[tokio::test]
    async fn old_fingerprint_cannot_fill_reconnected_target() {
        let adapter = DesktopIpcAdapter::new(
            Arc::new(NoopConnector),
            ProtocolProfile::unverified("macos", "same-build"),
        );
        let old_target = adapter.probe_target_snapshot().unwrap();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (finish_tx, finish_rx) = tokio::sync::oneshot::channel();
        let old_adapter = adapter.clone();
        let old = tokio::spawn(async move {
            old_adapter
                .resolve_probe_key_with(&old_target, async {
                    started_tx.send(()).unwrap();
                    finish_rx.await.unwrap();
                    "cli-a".to_string()
                })
                .await
        });
        started_rx.await.unwrap();
        // build 不变，连接与 CLI 已换代；先清空新 target，再放行旧计算。
        adapter.inner.epoch.fetch_add(1, Ordering::SeqCst);
        *adapter.inner.probe_target.lock().unwrap() = Some(ProbeTarget {
            epoch: 1,
            platform: "macos".into(),
            build: "same-build".into(),
            key: None,
        });
        finish_tx.send(()).unwrap();
        assert_eq!(old.await.unwrap(), "cli-a");
        assert_eq!(
            adapter.probe_target_snapshot().unwrap().key,
            None,
            "旧 CLI 指纹不得污染新连接的缓存"
        );
        let new_target = adapter.probe_target_snapshot().unwrap();
        adapter
            .resolve_probe_key_with(&new_target, async { "cli-b".to_string() })
            .await;
        assert_eq!(
            adapter.probe_target_snapshot().unwrap().key.as_deref(),
            Some("cli-b")
        );
    }

    #[derive(Default)]
    struct ProbedLedger {
        records: AtomicU64,
        gets: AtomicU64,
    }
    impl ProbeLedger for ProbedLedger {
        fn get(&self, key: &str, _: &str) -> Option<super::super::probe::ProbeLedgerEntry> {
            self.gets.fetch_add(1, Ordering::SeqCst);
            (key == "cli-a").then_some(super::super::probe::ProbeLedgerEntry {
                state: crate::database::dao::codex_ipc_probe::ProbeState::Probed,
                next_retry_at: None,
                stage: None,
                error_code: None,
                fingerprint: None,
                evidenced: true,
                evidenced_at: None,
                last_seen_at: None,
            })
        }
        fn record(&self, key: &str, _: &str, _: &ProbeOutcome, _: Option<&str>) {
            assert_eq!(key, "cli-b", "旧结果不得落账");
            self.records.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// 终审 F2（探针臂）：**旧 schema 结论不得落新身份**——定序窗口 = 最终身份
    /// 检查通过后、安装前。A 的 CLI 探针结论到达安装点时另一 worker 已换代到 B：
    /// A 的证据不得安装到 B（审批策略不得因旧证据解锁）、不得替 B 记账；B 自身
    /// 的证据路径不受影响（换回新身份的探针照常安装）。
    #[tokio::test]
    async fn late_schema_result_cannot_install_onto_new_generation() {
        let adapter = DesktopIpcAdapter::new(
            Arc::new(NoopConnector),
            ProtocolProfile::unverified("macos", "same-build"),
        );
        adapter.set_probe_key_override(Some("macos|same-build|cli-a|1".into()));
        adapter.set_schema_probe_override(Some(SchemaProbeOutcome::Known(SchemaEvidence {
            fingerprint: "schema-of-A".into(),
            command_decisions: vec!["accept".into(), "cancel".into()],
            file_decisions: vec![],
        })));
        // 定序：A 的结论过了最终身份检查、到达安装点时，切换到 B（换代 + 换指纹）。
        let a = adapter.clone();
        adapter.set_schema_install_gate(Some(Box::new(move || {
            a.inner.epoch.fetch_add(1, Ordering::SeqCst);
            let mut slot = a.inner.probe_target.lock().unwrap();
            *slot = Some(ProbeTarget {
                epoch: 1,
                platform: "macos".into(),
                build: "same-build".into(),
                key: None,
            });
        })));
        adapter.ensure_schema_evidence().await;
        assert!(
            adapter.approval_policy().is_empty(),
            "A 的证据不得安装到 B：B 的审批策略不得被旧代际结论解锁"
        );
        // B 自身的证据路径不受影响：清掉定序缝，B 身份重新取证照常安装。
        adapter.set_probe_key_override(Some("macos|same-build|cli-b|1".into()));
        adapter.set_schema_install_gate(None);
        adapter.ensure_schema_evidence().await;
        assert!(
            !adapter.approval_policy().is_empty(),
            "B 自身的取证应正常安装（不被 A 的迟到结果挤占）"
        );
    }

    /// 终审 F2（持久恢复臂）：同类窗口——持久决策词证据命中后的最终身份检查通过、
    /// 装回前换代到 B：A 的持久证据不得装进 B 身份（B 的策略保持空，直到 B 自己
    /// 命中/取证自己的证据）。
    #[tokio::test]
    async fn persisted_schema_restore_cannot_install_onto_new_generation() {
        #[derive(Default)]
        struct PersistedLedger {
            words: std::sync::Mutex<Option<super::super::probe::PersistedSchemaEvidence>>,
        }
        impl ProbeLedger for PersistedLedger {
            fn get(&self, _: &str, _: &str) -> Option<super::super::probe::ProbeLedgerEntry> {
                None
            }
            fn record(&self, _: &str, _: &str, _: &ProbeOutcome, _: Option<&str>) {}
            fn load_schema_evidence(
                &self,
                _probe_key: &str,
            ) -> Option<super::super::probe::PersistedSchemaEvidence> {
                self.words.lock().unwrap().clone()
            }
            fn store_schema_evidence(
                &self,
                _: &str,
                _: &super::super::probe::schema_probe::SchemaEvidence,
                _: i64,
            ) {
            }
        }
        let adapter = DesktopIpcAdapter::new(
            Arc::new(NoopConnector),
            ProtocolProfile::unverified("macos", "same-build"),
        );
        adapter.set_probe_key_override(Some("macos|same-build|cli-a|1".into()));
        adapter.set_probe_ledger(Arc::new(PersistedLedger {
            words: std::sync::Mutex::new(Some(super::super::probe::PersistedSchemaEvidence {
                fingerprint: "persisted-of-A".into(),
                command_decisions: vec!["accept".into(), "cancel".into()],
                file_decisions: vec![],
                evidenced_at: 1_000,
            })),
        }));
        // 定序：持久证据命中后的身份检查通过、装回前切换到 B。
        let a = adapter.clone();
        adapter.set_schema_install_gate(Some(Box::new(move || {
            a.inner.epoch.fetch_add(1, Ordering::SeqCst);
            let mut slot = a.inner.probe_target.lock().unwrap();
            *slot = Some(ProbeTarget {
                epoch: 1,
                platform: "macos".into(),
                build: "same-build".into(),
                key: None,
            });
        })));
        adapter.ensure_schema_evidence().await;
        assert!(
            adapter.approval_policy().is_empty(),
            "A 的持久证据不得装进 B：恢复窗口换代的结论同样不跨身份"
        );
    }

    /// Gate A #2：**已取证不随断链回落**——shipped build 的 profile 随断链回落
    /// `closed()`（R3 诚实缺省），但「已取证」维度必须继续如实：证据档看**最近一次
    /// 成功建连的档位**（持久留存），不看当前连接。「可尝试」维度则随断链回落
    /// （两维度分列，S0 §3.1 裁决）。
    #[tokio::test]
    async fn shipped_build_evidenced_survives_link_down() {
        let adapter = DesktopIpcAdapter::new(
            Arc::new(NoopConnector),
            crate::services::codex_desktop_ipc::profile::profile_for("macos", "26.1013.31256")
                .expect("shipped build"),
        );
        let status = adapter.adapt_status(None).await;
        assert!(
            status.evidenced.state && status.evidenced.send,
            "链路健康时 shipped 即已取证"
        );
        // 断链：profile 回落 closed（ensure_connection 失败臂同款手工复现）
        adapter.set_profile(ProtocolProfile::closed());
        let status = adapter.adapt_status(None).await;
        assert!(
            status.evidenced.state,
            "已取证（读链）不随断链回落——S1 登记契约"
        );
        assert!(
            status.evidenced.send,
            "已取证（写档）不随断链回落——S1 登记契约"
        );
        assert!(
            !status.attemptable.send,
            "「可尝试」随断链回落（closed 档能力位全关；与已取证分列）"
        );
    }

    /// S1/T4：**旧 epoch 成功不解锁新连接**——读链证据旗标按「连接代际 + build 目标」
    /// 隔离：旧代际确立的证据在换代（同 build 重连）后立即失效，新连接的首次触发必须
    /// 重新走「查账本/重探」路径（不得因旧代际的在途成功短路）。兼容档 state=true
    /// 只是「可尝试」，不是代际间的免检通行证（S0 §3.1 两维度裁决）。
    #[tokio::test]
    async fn old_epoch_success_does_not_unlock_reconnected_target() {
        let adapter = DesktopIpcAdapter::new(
            Arc::new(NoopConnector),
            crate::services::codex_desktop_ipc::profile::compat_send_profile("macos", "same-build"),
        );
        let ledger = Arc::new(ProbedLedger::default());
        adapter.set_probe_ledger(ledger.clone());
        adapter.set_probe_key_override(Some("cli-a".into()));
        let old_target = adapter.probe_target_snapshot().unwrap();
        // 旧代际内：探测成功确立证据（旗标对当前 target 成立）
        adapter.mark_state_evidenced(&old_target);
        assert!(
            adapter.state_evidence_current(),
            "旧代际内证据旗标成立（同代复用不重探）"
        );
        // 换代（同 build 重连，epoch 递增、target 换新）
        {
            let mut slot = adapter.inner.probe_target.lock().unwrap();
            adapter.inner.epoch.fetch_add(1, Ordering::SeqCst);
            *slot = Some(ProbeTarget {
                epoch: 1,
                platform: "macos".into(),
                build: "same-build".into(),
                key: None,
            });
        }
        assert!(
            !adapter.state_evidence_current(),
            "换代后旧代际证据旗标必须失效"
        );
        // 新连接首次触发：必须实际查账本（cli-b 无证据 → 继续走探/连路径），
        // 不得因旧代际成功而短路——「旧 epoch 成功不解锁新连接」的可观察面。
        adapter.set_probe_key_override(Some("cli-b".into()));
        let key = ThreadKey {
            host_id: "local".into(),
            thread_id: "t-new-conn".into(),
        };
        adapter.ensure_read_evidence(&key).await;
        assert_eq!(
            ledger.gets.load(Ordering::SeqCst),
            1,
            "换代后必须重新查账本（不得凭旧 epoch 成功短路）"
        );
        // 新代际 DTO 口径：尚无成功证据（旧 epoch 的成功不计入新连接）
        let status = adapter.adapt_status(None).await;
        assert!(!status.evidenced.state, "新连接尚无成功证据");
        assert_eq!(
            status.connection_epoch, 1,
            "DTO 携带当前连接代际（在途结果隔离键）"
        );
    }

    #[tokio::test]
    async fn old_read_key_cannot_unlock_reconnected_target() {
        let adapter = DesktopIpcAdapter::new(
            Arc::new(NoopConnector),
            ProtocolProfile::unverified("macos", "same-build"),
        );
        adapter.set_probe_ledger(Arc::new(ProbedLedger::default()));
        let old_target = adapter.probe_target_snapshot().unwrap();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (finish_tx, finish_rx) = tokio::sync::oneshot::channel();
        let a = adapter.clone();
        let old = tokio::spawn(async move {
            let key = a
                .resolve_probe_key_with(&old_target, async {
                    started_tx.send(()).unwrap();
                    finish_rx.await.unwrap();
                    "cli-a".to_string()
                })
                .await;
            a.reuse_ledger_evidence(&old_target, &key)
        });
        started_rx.await.unwrap();
        {
            let mut slot = adapter.inner.probe_target.lock().unwrap();
            adapter.inner.epoch.fetch_add(1, Ordering::SeqCst);
            *slot = Some(ProbeTarget {
                epoch: 1,
                platform: "macos".into(),
                build: "same-build".into(),
                key: None,
            });
            adapter.set_profile(ProtocolProfile::unverified("macos", "same-build"));
        }
        finish_tx.send(()).unwrap();
        old.await.unwrap();
        assert!(!adapter.capabilities().state, "A 的 probed 账本不得解锁 B");
    }

    #[tokio::test]
    async fn old_read_result_cannot_record_or_unlock_reconnected_target() {
        let adapter = DesktopIpcAdapter::new(
            Arc::new(NoopConnector),
            ProtocolProfile::unverified("macos", "same-build"),
        );
        let ledger = Arc::new(ProbedLedger::default());
        adapter.set_probe_ledger(ledger.clone());
        let old_target = adapter.probe_target_snapshot().unwrap();
        let (finish_tx, finish_rx) = tokio::sync::oneshot::channel();
        let a = adapter.clone();
        let old = tokio::spawn(async move {
            let outcome = finish_rx.await.unwrap();
            a.apply_read_probe_result(&old_target, "cli-a", &outcome)
        });
        {
            let mut slot = adapter.inner.probe_target.lock().unwrap();
            adapter.inner.epoch.fetch_add(1, Ordering::SeqCst);
            *slot = Some(ProbeTarget {
                epoch: 1,
                platform: "macos".into(),
                build: "same-build".into(),
                key: None,
            });
            adapter.set_profile(ProtocolProfile::unverified("macos", "same-build"));
        }
        let outcome = ProbeOutcome::Probed {
            stage: ProbeStage::P3,
            revision: Some(1),
            duration_ms: 0,
        };
        finish_tx.send(outcome.clone()).unwrap();
        assert!(!old.await.unwrap());
        assert_eq!(ledger.records.load(Ordering::SeqCst), 0);
        assert!(!adapter.capabilities().state, "A 的探测成功不得解锁 B");
        let current = adapter.probe_target_snapshot().unwrap();
        assert!(adapter.apply_read_probe_result(&current, "cli-b", &outcome));
        assert_eq!(ledger.records.load(Ordering::SeqCst), 1);
        assert!(adapter.capabilities().state, "B 自己的证据应能解锁 B");
    }

    fn lease() -> OwnerLease {
        OwnerLease {
            key: ThreadKey {
                host_id: "local".into(),
                thread_id: "t-1".into(),
            },
            client_id: "owner-1".into(),
            epoch: 1,
            generation: 1,
        }
    }

    /// 回归：未进表方法即便拿到一条活连接也只能 `NotSent`，reason 为方法缺失码
    ///（旧硬编码路径会以 v1 发出 → 这里会变成非 NotSent，用例即变红）。
    #[tokio::test]
    async fn dispatch_rejects_method_missing_from_table() {
        let (io, _peer) = tokio::io::duplex(64 * 1024);
        let conn = connection::spawn(Box::new(io), ProtocolProfile::closed(), 1);
        let adapter = DesktopIpcAdapter::new(Arc::new(NoopConnector), ProtocolProfile::closed());
        *adapter.inner.conn.lock().await = Some(conn.clone());
        let (_tx, validity) = tokio::sync::watch::channel(true);
        //「形似官方方法但未进表」：正是硬编码时代会被放行的名字
        //（interrupt-turn 已随原生打断功能入表，另取形似名）
        let outcome = adapter
            .dispatch(
                "thread-follower-interrupt-turn-legacy",
                None,
                json!({}),
                lease(),
                validity,
                None,
                None,
                false,
                Default::default(),
                None,
                None,
                None,
                adapter.inner.remote_write_generation.capture(),
            )
            .await;
        assert_eq!(outcome.delivery, Delivery::NotSent, "未进表方法必须零投递");
        assert_eq!(
            outcome.reason_code.as_deref(),
            Some("unsupported_method"),
            "reason = 方法缺失码（不是 disconnected / 放行）"
        );
        assert!(outcome.result.is_none());
        conn.shutdown().await;
    }

    /// 方法名集中登记：command / file 各用各的决策方法，且两条都必须在方法表里
    /// （版本唯一来源）；非决策类不伪造决策方法。
    #[test]
    fn decision_methods_resolve_from_method_table() {
        let profile = ProtocolProfile::closed();
        for kind in [
            PendingKind::CommandApproval,
            PendingKind::FileChangeApproval,
        ] {
            let method = decision_method(&kind).expect("审批类必须有决策方法");
            assert_eq!(
                profile.version(method, None),
                Ok(1),
                "{method} 必须登记在方法表且为 v1"
            );
        }
        assert_eq!(
            decision_method(&PendingKind::CommandApproval),
            Some(METHOD_COMMAND_DECISION)
        );
        assert_eq!(
            decision_method(&PendingKind::FileChangeApproval),
            Some(METHOD_FILE_DECISION)
        );
        assert_ne!(
            METHOD_COMMAND_DECISION, METHOD_FILE_DECISION,
            "command / file 决策方法互不替代"
        );
        // 非决策类没有「决策词」方法
        assert_eq!(decision_method(&PendingKind::PermissionsApproval), None);
        assert_eq!(decision_method(&PendingKind::UserInput), None);
        assert_eq!(decision_method(&PendingKind::Unsupported), None);
        // 原生打断方法已登记（基值 4，2026-10-21 静态取证；main 合并）
        assert_eq!(
            profile.version("thread-follower-interrupt-turn", None),
            Ok(4),
            "interrupt-turn 必须从方法表取版本（基值 4）"
        );
        // 未登记方法 → UnsupportedMethod（单一真相源明确拒绝，不猜版本）
        assert_eq!(
            profile.version("thread-follower-interrupt-turn-legacy", None),
            Err(ProtocolError::UnsupportedMethod(
                "thread-follower-interrupt-turn-legacy".into()
            ))
        );
    }
}

#[cfg(test)]
mod blocking_answer_validation_tests {
    //! T04：阻塞问答的服务端校验（未知 qid／缺题／非法选项／多值边界）——
    //! **零写出**语义由 `into_prepared` 的 Err 保证（派发前的最后一道组装门）。

    use super::*;
    use crate::services::codex_desktop_ipc::capability::{
        ContractMatch, EffectiveOperations, OperationContext, OperationPolicy,
    };
    use crate::services::codex_desktop_ipc::types::{
        AnswerPolicy, PendingKind, QuestionOption, QuestionView,
    };

    fn ops_allowing_blocking() -> EffectiveOperations {
        let mut context = OperationContext {
            target_fresh: true,
            auto_adapt_enabled: true,
            runtime_status: "idle".into(),
            blocking_pending: true,
            queue_paused: false,
            read_evidence: true,
            shipped: Default::default(),
            observed: Default::default(),
            schema: Default::default(),
            contract: Default::default(),
            contract_identified: true,
            contract_error: None,
            display_support: Default::default(),
            display_identity_verified: false,
        };
        context.contract.insert(
            CodexOperation::BlockingInput,
            ContractMatch {
                method: "thread-follower-submit-user-input".into(),
                base_version: 1,
                request_rule: "conversationId+requestId+response".into(),
                response_rule: "ok".into(),
                semantic_rule: "blocking user-input v1".into(),
            },
        );
        OperationPolicy.evaluate(&context)
    }

    fn question(id: &str, options: &[&str], is_other: bool) -> QuestionView {
        QuestionView {
            id: id.into(),
            header: String::new(),
            question: format!("题 {id}"),
            is_other,
            is_secret: false,
            options: options
                .iter()
                .map(|label| QuestionOption {
                    label: (*label).into(),
                    description: String::new(),
                })
                .collect(),
            answer_policy: AnswerPolicy::verified(is_other),
        }
    }

    fn snapshot(questions: Vec<QuestionView>, token_valid: bool) -> RespondSnapshot {
        let pending = crate::services::codex_desktop_ipc::types::PendingView {
            request_key: "n:187".into(),
            context_token: "tok".into(),
            kind: PendingKind::UserInput,
            actionable: true,
            disabled_reason_code: None,
            allowed_decisions: Vec::new(),
            command: None,
            cwd: None,
            reason: None,
            file_summary: None,
            permission_summary: None,
            questions,
            turn_id: None,
            item_id: None,
            turn_status: None,
        };
        RespondSnapshot {
            caps: CapabilitySet {
                send: true,
                state: true,
                command: false,
                permissions: false,
                blocking_input: false,
                interrupt: false,
            },
            operations: ops_allowing_blocking(),
            live_pendings: vec![("n:187".into(), "tok".into())],
            pending: Some(pending),
            token_valid,
            mirror_lease: None,
            raw_requests: None,
            request_id: Some(serde_json::json!(187)),
        }
    }

    fn key() -> ThreadKey {
        ThreadKey {
            host_id: "local".into(),
            thread_id: "thread-1".into(),
        }
    }

    fn answers(pairs: &[(&str, &[&str])]) -> PendingAction {
        PendingAction::Answer(
            pairs
                .iter()
                .map(|(qid, values)| {
                    (
                        (*qid).to_string(),
                        values.iter().map(|v| (*v).to_string()).collect::<Vec<_>>(),
                    )
                })
                .collect(),
        )
    }

    /// 未知 build（静态 `caps.blocking_input=false`）经契约匹配放行：多题多值一帧
    /// 正式响应（不是普通消息、不是 steer）。
    #[test]
    fn f08p_t04_unknown_build_blocking_multi_is_formal_response() {
        let snap = snapshot(
            vec![
                question("m1", &["甲", "乙", "丙"], false),
                question("m2", &["是", "否"], false),
                question("m3", &["北京", "上海"], true),
            ],
            true,
        );
        let prepared = snap
            .into_prepared(
                &key(),
                "n:187",
                "tok",
                &answers(&[("m1", &["甲", "丙"]), ("m2", &["是"]), ("m3", &["自填"])]),
            )
            .expect("contract-matched blocking answer must be allowed");
        assert_eq!(prepared.method, "thread-follower-submit-user-input");
        assert_eq!(
            prepared.params["response"]["answers"]["m1"],
            serde_json::json!({"answers": ["甲", "丙"]})
        );
        assert_eq!(
            prepared.params["response"]["answers"]["m3"],
            serde_json::json!({"answers": ["自填"]})
        );
        assert_eq!(prepared.params["requestId"], serde_json::json!(187));
    }

    /// 未知 qid / 缺题 / 非法选项 / 超数量 → 组装门拒绝（零写出）。
    #[test]
    fn f08p_t04_unknown_qid_missing_required_or_illegal_option_zero_write() {
        let snap = snapshot(
            vec![
                question("q1", &["甲", "乙"], false),
                question("q2", &["是"], false),
            ],
            true,
        );
        // 未知 qid（多答一题）
        let err = snap
            .clone()
            .into_prepared(
                &key(),
                "n:187",
                "tok",
                &answers(&[("q1", &["甲"]), ("q2", &["是"]), ("q9", &["x"])]),
            )
            .expect_err("unknown qid must be rejected");
        assert_eq!(err, "answers_mismatch");
        // 缺题
        let err = snap
            .clone()
            .into_prepared(&key(), "n:187", "tok", &answers(&[("q1", &["甲"])]))
            .expect_err("missing question must be rejected");
        assert_eq!(err, "answers_mismatch");
        // 非法选项（isOther=false 时只能选给定标签）
        let err = snap
            .clone()
            .into_prepared(
                &key(),
                "n:187",
                "tok",
                &answers(&[("q1", &["丙"]), ("q2", &["是"])]),
            )
            .expect_err("illegal option must be rejected");
        assert_eq!(err, "answer_not_option");
        // 超单题数量上限（32）
        let many: Vec<&str> = (0..33).map(|_| "甲").collect();
        let err = snap
            .clone()
            .into_prepared(
                &key(),
                "n:187",
                "tok",
                &answers(&[("q1", &many), ("q2", &["是"])]),
            )
            .expect_err("too many answers must be rejected");
        assert_eq!(err, "too_many_answers");
        // 超长答案（10_000 字符）
        let long = "x".repeat(10_001);
        let err = snap
            .clone()
            .into_prepared(
                &key(),
                "n:187",
                "tok",
                &answers(&[("q1", &[long.as_str()]), ("q2", &["是"])]),
            )
            .expect_err("too long answer must be rejected");
        assert_eq!(err, "answer_too_long");
    }

    /// T05：Reject 只发 decline、Cancel 只发 cancel——**拒绝不得隐式转成终止**。
    #[test]
    fn f08p_t05_reject_never_silently_cancels_turn() {
        let mut pending = crate::services::codex_desktop_ipc::types::PendingView {
            request_key: "n:18".into(),
            context_token: "tok".into(),
            kind: PendingKind::CommandApproval,
            actionable: true,
            disabled_reason_code: None,
            // 显式列表只给了 accept + cancel（没有 decline）
            allowed_decisions: vec!["accept".into(), "cancel".into()],
            command: Some("echo hi".into()),
            cwd: None,
            reason: None,
            file_summary: None,
            permission_summary: None,
            questions: Vec::new(),
            turn_id: None,
            item_id: None,
            turn_status: None,
        };
        let snap = RespondSnapshot {
            caps: CapabilitySet {
                send: true,
                state: true,
                command: true,
                permissions: false,
                blocking_input: false,
                interrupt: false,
            },
            operations: ops_allowing_blocking(),
            live_pendings: vec![("n:18".into(), "tok".into())],
            pending: Some(pending.clone()),
            token_valid: true,
            mirror_lease: None,
            raw_requests: None,
            request_id: Some(serde_json::json!(18)),
        };
        let err = snap
            .clone()
            .into_prepared(&key(), "n:18", "tok", &PendingAction::Reject)
            .expect_err("未列 decline 时拒绝不得悄悄发 cancel");
        assert_eq!(err, "action_mismatch");
        // Cancel 明确发 cancel。
        let prepared = snap
            .clone()
            .into_prepared(&key(), "n:18", "tok", &PendingAction::Cancel)
            .expect("cancel 合法");
        assert_eq!(prepared.params["decision"], serde_json::json!("cancel"));
        // Approve 发 accept。
        let prepared = snap
            .into_prepared(&key(), "n:18", "tok", &PendingAction::Approve)
            .expect("approve 合法");
        assert_eq!(prepared.params["decision"], serde_json::json!("accept"));
        // 允许 decline 时 Reject 只发 decline（不转 cancel）。
        pending.allowed_decisions = vec!["accept".into(), "decline".into(), "cancel".into()];
        let snap = RespondSnapshot {
            caps: CapabilitySet {
                send: true,
                state: true,
                command: true,
                permissions: false,
                blocking_input: false,
                interrupt: false,
            },
            operations: ops_allowing_blocking(),
            live_pendings: vec![("n:18".into(), "tok".into())],
            pending: Some(pending),
            token_valid: true,
            mirror_lease: None,
            raw_requests: None,
            request_id: Some(serde_json::json!(18)),
        };
        let prepared = snap
            .into_prepared(&key(), "n:18", "tok", &PendingAction::Reject)
            .expect("reject 合法");
        assert_eq!(prepared.params["decision"], serde_json::json!("decline"));
    }

    /// 旧 token（卡换代）→ stale_context（零写出）；单值策略不允许多值。
    #[test]
    fn f08p_t04_request_id_reused_after_epoch_rejects_old_token() {
        let snap = snapshot(vec![question("q1", &["甲"], false)], false);
        let err = snap
            .into_prepared(&key(), "n:187", "old-token", &answers(&[("q1", &["甲"])]))
            .expect_err("stale token must be rejected");
        assert_eq!(err, "stale_context");

        // 保守单值策略（老载荷缺 answerPolicy）拒绝多值。
        let mut single = question("q1", &["甲", "乙"], false);
        single.answer_policy = AnswerPolicy::conservative();
        let snap = snapshot(vec![single], true);
        let err = snap
            .into_prepared(&key(), "n:187", "tok", &answers(&[("q1", &["甲", "乙"])]))
            .expect_err("single-value policy must reject multiple");
        assert_eq!(err, "answer_not_multiple");
    }
}

#[cfg(test)]
mod publish_protocol_tests {
    //! 复审 round 5（W1/V3 收口）：发布点内容版本协议的单元钉——CAS 预留语义与
    //! 去重 tracker 的「只读判定 / 取得资格后才提交」拆分。定序级端到端验收在
    //! `tests/codex_ipc_remote.rs` 的 sse_publish_window_* / sse_state_changed_
    //! publish_window_* 两条真实 SSE 红测。

    use super::*;

    pub(super) struct NoopConnector;
    impl Connector for NoopConnector {
        fn connect(
            &self,
        ) -> Pin<
            Box<
                dyn std::future::Future<
                        Output = Result<super::super::transport::BoxIo, ProtocolError>,
                    > + Send
                    + '_,
            >,
        > {
            Box::pin(async { Err(ProtocolError::Disconnected("test connector".into())) })
        }
    }

    fn adapter() -> DesktopIpcAdapter {
        DesktopIpcAdapter::new(Arc::new(NoopConnector), ProtocolProfile::closed())
    }

    fn key(id: &str) -> ThreadKey {
        ThreadKey {
            host_id: "local".into(),
            thread_id: id.into(),
        }
    }

    /// CAS 预留语义：预留成功 = 观察仍是当前头（原子推进恰一版）；观察被越过 =
    /// None 且**头不得被失败尝试推进**——「检查」与「取得发布资格」由此同一原子
    /// 步骤（W1：不再分离 load 与无条件 fetch_add）。
    #[test]
    fn reserve_publish_seq_grants_only_when_observation_is_current() {
        let a = adapter();
        assert_eq!(a.inner.projection_seq.load(Ordering::SeqCst), 0);
        assert_eq!(
            a.reserve_publish_seq(0),
            Some(1),
            "当前观察取得资格并预留下一版"
        );
        assert_eq!(a.inner.projection_seq.load(Ordering::SeqCst), 1);
        assert_eq!(
            a.reserve_publish_seq(0),
            None,
            "过期观察（头已 1）不得取得资格"
        );
        assert_eq!(
            a.inner.projection_seq.load(Ordering::SeqCst),
            1,
            "失败的预留不得推进发布头"
        );
        assert_eq!(
            a.reserve_publish_seq(1),
            Some(2),
            "与头一致的观察照常取得资格"
        );
    }

    /// 去重 tracker 与发布资格的**原子 grant**：放弃的尝试（CAS 失败耗尽重试后
    /// 返回 Conflict）不得在 tracker 留下未发布值的假记录，否则后续同值的真实
    /// 发布会被误抑制（暂停事实从未到达 SSE 却被当成「已发布过」）。旧实现
    /// `pause_publish_changed` 检查即记录 → 第二次判定即 false，本用例红。W1 语义
    /// 在 round 6（Q1）的融合 API 下保持并加固：去重判定、CAS 预留、登记同一
    /// 临界区（并发读者看不到中间态）。复审 round 7（Q1）：事实在 grant 临界区内
    /// 重读并以重读值为准——「观察后、grant 前事实经真实落行 + 同值恢复回到原值」
    /// 时，旧观察不得作为提交依据复活为 stale 广播（端到端定序见红测
    /// `sse_pause_stale_observation_cannot_survive_same_value_resume`）。
    #[test]
    fn pause_publish_tracker_records_only_on_grant() {
        let a = adapter();
        let k = key("t-1");
        // 注入事实源（原子布尔扮演真实 DB 暂停行的存在/清行；true = 暂停中）。
        let fact = Arc::new(AtomicBool::new(true));
        let fact2 = fact.clone();
        a.set_queue_pause_source(Some(Arc::new(move |_tid: &str| {
            fact2.load(Ordering::SeqCst)
        })));
        // A2.2/T8：grant 读内存事实，生产形刷新入口与 republish 一致——
        // 生产每个真实变更点（落行/清行）后经 republish 入口同步刷新，
        // 本用例在每次事实翻转后补同形刷新，断言一字不改。
        a.refresh_pause_fact(&k);
        assert!(
            matches!(a.pause_publish_grant(&k, 999), PausePublishGrant::Conflict),
            "过期观察（头为 0）不得取得资格"
        );
        assert!(
            matches!(
                a.pause_publish_grant(&k, 0),
                PausePublishGrant::Granted(1, true)
            ),
            "失败的尝试（Conflict）不得记账：同值真实尝试仍应取得资格并发布（携带重读值）"
        );
        assert!(
            matches!(a.pause_publish_grant(&k, 1), PausePublishGrant::Deduped),
            "已登记（=已发布）的值抑制同值发布（V1 静默语义）"
        );
        // 真实恢复：事实翻转 false，重读 ≠ tracker → 放行并携带重读值。
        fact.store(false, Ordering::SeqCst);
        a.refresh_pause_fact(&k);
        assert!(
            matches!(
                a.pause_publish_grant(&k, 1),
                PausePublishGrant::Granted(2, false)
            ),
            "反向翻转照常放行"
        );
        // round 7 Q1 缺陷窗：A 真实落行（观察到 true）→ B 同值恢复清行，两步都在
        // A 的 grant 之前完成 → grant 重读 false == tracker false → 正确去重；
        // 修复前旧观察 true 经参数传入会广播 stale true 并登记（红测定序的单元面）。
        fact.store(true, Ordering::SeqCst);
        fact.store(false, Ordering::SeqCst);
        a.refresh_pause_fact(&k);
        assert!(
            matches!(a.pause_publish_grant(&k, 2), PausePublishGrant::Deduped),
            "重读事实==上次广播值 → 去重（同值恢复不作废、也不复活旧观察）"
        );
        // 第三次真实变化照常通知（不被 stale true 吞掉）。
        fact.store(true, Ordering::SeqCst);
        a.refresh_pause_fact(&k);
        assert!(matches!(
            a.pause_publish_grant(&k, 2),
            PausePublishGrant::Granted(3, true)
        ));
        assert!(matches!(
            a.pause_publish_grant(&k, 3),
            PausePublishGrant::Deduped
        ));
    }
}

#[cfg(test)]
mod contract_evidence_tests {
    //! T02：逐操作契约证据的安装/持久/取消/静默（adapter 级定序）。
    //! 受控 reader + 内存 store：**不扫描、不连接本机 App，不读真实安装包**。

    use super::*;

    /// 本模块不建真实连接：契约识别只取决于注入的 reader。
    pub(super) struct NoopConnector;

    impl Connector for NoopConnector {
        fn connect(
            &self,
        ) -> Pin<
            Box<
                dyn std::future::Future<
                        Output = Result<super::super::transport::BoxIo, ProtocolError>,
                    > + Send
                    + '_,
            >,
        > {
            Box::pin(async { Err(ProtocolError::Disconnected("test connector".into())) })
        }
    }

    // ============================================================
    // T02：逐操作契约证据的安装/持久/取消/静默（adapter 级定序）
    // ============================================================

    use crate::database::dao::codex_ipc_probe::StoredContractEvidence;
    use crate::services::codex_desktop_ipc::capability::{
        ContractEvidenceStore, ContractMatch, DesktopContractEvidence, DesktopContractReader,
        CONTRACT_RULE_VERSION,
    };

    fn t02_key(id: &str) -> ThreadKey {
        ThreadKey {
            host_id: "local".into(),
            thread_id: id.into(),
        }
    }

    fn t02_evidence() -> DesktopContractEvidence {
        let mut matches = std::collections::BTreeMap::new();
        for (operation, method, version) in [
            (CodexOperation::Send, "thread-follower-start-turn", 2),
            (
                CodexOperation::BlockingInput,
                "thread-follower-submit-user-input",
                1,
            ),
            (
                CodexOperation::AsyncAnswerIdle,
                "thread-follower-start-turn",
                2,
            ),
            (
                CodexOperation::Interrupt,
                "thread-follower-interrupt-turn",
                4,
            ),
        ] {
            matches.insert(
                operation,
                ContractMatch {
                    method: method.into(),
                    base_version: version,
                    request_rule: "conversationId".into(),
                    response_rule: "ok".into(),
                    semantic_rule: "rule".into(),
                },
            );
        }
        DesktopContractEvidence {
            probe_key: "macos|build-a|cli-a|1".into(),
            package_sha256: "a".repeat(64),
            rule_version: CONTRACT_RULE_VERSION,
            matches,
            package_size: None,
            package_mtime_ms: None,
        }
    }

    /// 受控读取器：可注入证据或错误，可注入"门"制造在途/取消窗；记录调用次数。
    struct ScriptedReader {
        calls: AtomicU64,
        evidence: Option<DesktopContractEvidence>,
        gate: Option<Arc<tokio::sync::Notify>>,
    }

    impl ScriptedReader {
        fn ok() -> Self {
            Self {
                calls: AtomicU64::new(0),
                evidence: Some(t02_evidence()),
                gate: None,
            }
        }
        /// R17：证据带**真实临时包**的大小/mtime（重启复用前的核对能通过）。
        fn ok_pinned_to(path: &std::path::Path) -> Self {
            let meta = std::fs::metadata(path).expect("temp package");
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64);
            let mut evidence = t02_evidence();
            evidence.package_size = Some(meta.len());
            evidence.package_mtime_ms = mtime;
            // H14：缓存复用要核对**内容哈希**——脚本证据必须与真实临时包一致。
            evidence.package_sha256 =
                crate::services::codex_desktop_ipc::probe::desktop_contract::hash_package(path)
                    .expect("hash temp package");
            Self {
                calls: AtomicU64::new(0),
                evidence: Some(evidence),
                gate: None,
            }
        }
        fn failing() -> Self {
            Self {
                calls: AtomicU64::new(0),
                evidence: None,
                gate: None,
            }
        }
    }

    impl DesktopContractReader for ScriptedReader {
        fn read(
            &self,
            _target: ContractTarget,
        ) -> Pin<
            Box<
                dyn std::future::Future<Output = Result<DesktopContractEvidence, ProtocolError>>
                    + Send,
            >,
        > {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let evidence = self.evidence.clone();
            let gate = self.gate.clone();
            Box::pin(async move {
                if let Some(gate) = gate {
                    gate.notified().await;
                }
                evidence.ok_or_else(|| ProtocolError::InvalidState("scripted failure".into()))
            })
        }
    }

    /// 内存持久存储：记录写入次数；`load` 按 (probe_key, rule_version) 过滤。
    #[derive(Default)]
    pub(super) struct MemoryContractStore {
        rows: std::sync::Mutex<Vec<StoredContractEvidence>>,
        stores: AtomicU64,
    }

    impl ContractEvidenceStore for MemoryContractStore {
        fn load(&self, probe_key: &str, rule_version: u32) -> Option<Vec<StoredContractEvidence>> {
            let rows: Vec<_> = self
                .rows
                .lock()
                .unwrap()
                .iter()
                .filter(|row| row.probe_key == probe_key && row.rule_version == rule_version)
                .cloned()
                .collect();
            (!rows.is_empty()).then_some(rows)
        }

        fn store(&self, evidence: &DesktopContractEvidence, at_ms: i64) {
            self.stores.fetch_add(1, Ordering::SeqCst);
            let mut rows = self.rows.lock().unwrap();
            for (operation, matched) in &evidence.matches {
                rows.push(StoredContractEvidence {
                    probe_key: evidence.probe_key.clone(),
                    operation: operation.as_str().into(),
                    rule_version: evidence.rule_version,
                    package_sha256: evidence.package_sha256.clone(),
                    method: matched.method.clone(),
                    base_version: matched.base_version,
                    request_rule: matched.request_rule.clone(),
                    response_rule: matched.response_rule.clone(),
                    semantic_rule: matched.semantic_rule.clone(),
                    evidenced_at: at_ms,
                    observed_at: at_ms,
                    package_size: evidence.package_size.map(|v| v as i64),
                    package_mtime_ms: evidence.package_mtime_ms,
                });
            }
        }
    }

    fn t02_adapter_at(build: &str, package: &std::path::Path) -> DesktopIpcAdapter {
        let adapter = t02_adapter(build);
        adapter.set_contract_target_override(Some(ContractTarget {
            probe_key: crate::services::codex_desktop_ipc::probe::fingerprint::ProbeKey::new(
                "macos",
                Some(build),
                Some("cli-a"),
            ),
            connection_epoch: 0,
            package_path: package.to_path_buf(),
            cli_path: std::path::PathBuf::from("/nonexistent/codex"),
        }));
        adapter
    }

    fn t02_adapter(build: &str) -> DesktopIpcAdapter {
        let adapter = DesktopIpcAdapter::new(
            Arc::new(NoopConnector),
            ProtocolProfile::unverified("macos", build),
        );
        adapter.set_probe_key_override(Some(format!("macos|{build}|cli-a|1")));
        adapter.set_contract_target_override(Some(ContractTarget {
            probe_key: crate::services::codex_desktop_ipc::probe::fingerprint::ProbeKey::new(
                "macos",
                Some(build),
                Some("cli-a"),
            ),
            connection_epoch: 0,
            package_path: std::path::PathBuf::from("/nonexistent/app.asar"),
            cli_path: std::path::PathBuf::from("/nonexistent/codex"),
        }));
        adapter
    }

    fn t02_evidence_installed(adapter: &DesktopIpcAdapter) -> bool {
        adapter
            .inner
            .contract_evidence
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|(epoch, _, _)| *epoch == adapter.inner.epoch.load(Ordering::SeqCst))
    }

    /// 复审 T02 核心定序：读取返回后身份已换代 → 证据**不安装、不落账**，
    /// 新目标的相关操作保持关闭。
    #[tokio::test]
    async fn f08p_t02_late_contract_not_installed_or_persisted() {
        let adapter = t02_adapter("build-a");
        let store = Arc::new(MemoryContractStore::default());
        adapter.set_contract_evidence_store(Some(store.clone()));
        let reader = Arc::new(ScriptedReader::ok());
        adapter.set_contract_reader(Some(reader.clone()));
        let gate_adapter = adapter.clone();
        adapter.set_contract_install_gate(Some(Box::new(move || {
            // 窗内重连到 build-b（新代际 + 新目标 + 新指纹）
            gate_adapter.inner.epoch.fetch_add(1, Ordering::SeqCst);
            *gate_adapter.inner.probe_target.lock().unwrap() = Some(ProbeTarget {
                epoch: 1,
                platform: "macos".into(),
                build: "build-b".into(),
                key: Some("macos|build-b|cli-b|1".into()),
            });
        })));
        adapter.ensure_contract_evidence().await;
        assert_eq!(reader.calls.load(Ordering::SeqCst), 1, "读取确实发生");
        assert!(!t02_evidence_installed(&adapter), "旧目标证据不得安装");
        assert_eq!(store.stores.load(Ordering::SeqCst), 0, "旧目标证据不得落账");
        let ops = adapter
            .projection(&t02_key("t-late"))
            .await
            .effective_operations;
        assert!(!ops.allows(CodexOperation::BlockingInput));
        assert!(!ops.allows(CodexOperation::AsyncAnswerIdle));
    }

    /// 成功证据跨"暂时失败 + 重启"保留：第二个 adapter 直接走持久证据，零重读。
    #[tokio::test]
    async fn f08p_t02_success_survives_failure_restart() {
        // R17：复用持久证据前要核对**当前包内容**——本用例给真实临时包，
        // 指纹一致才允许零重读；包变化/指纹缺失的用例见 codex_evidence 单测。
        let dir = tempfile::tempdir().unwrap();
        let package = dir.path().join("app.asar");
        std::fs::write(&package, b"official-package-bytes").unwrap();
        let store = Arc::new(MemoryContractStore::default());
        let first = t02_adapter_at("build-a", &package);
        first.set_contract_evidence_store(Some(store.clone()));
        let reader = Arc::new(ScriptedReader::ok_pinned_to(&package));
        first.set_contract_reader(Some(reader.clone()));
        first.ensure_contract_evidence().await;
        assert_eq!(reader.calls.load(Ordering::SeqCst), 1);
        assert!(t02_evidence_installed(&first));
        assert_eq!(store.stores.load(Ordering::SeqCst), 1);

        // 重启：新 adapter + 同一持久存储 + **会失败**的 reader。
        let restarted = t02_adapter_at("build-a", &package);
        restarted.set_contract_evidence_store(Some(store.clone()));
        let failing = Arc::new(ScriptedReader::failing());
        restarted.set_contract_reader(Some(failing.clone()));
        restarted.ensure_contract_evidence().await;
        assert_eq!(
            failing.calls.load(Ordering::SeqCst),
            0,
            "持久成功证据命中时不得重跑完整识别"
        );
        assert!(t02_evidence_installed(&restarted));
        let projection = restarted.projection(&t02_key("t-restart")).await;
        assert_eq!(
            projection
                .effective_operations
                .get(CodexOperation::BlockingInput)
                .unwrap()
                .evidence,
            crate::services::codex_desktop_ipc::capability::EvidenceSource::ContractMatched,
            "恢复后仍有当前契约证据（断链只是临时状态，不是永久不支持）"
        );

        // 暂时失败不抹去历史成功：清掉内存槽后重跑，持久证据装回。
        restarted.inner.contract_evidence.lock().unwrap().take();
        restarted.ensure_contract_evidence().await;
        assert!(t02_evidence_installed(&restarted), "持久成功证据重新装回");
    }

    /// 读取任务被取消：单飞锁释放，后来者可重试（不留假"已识别"）。
    #[tokio::test]
    async fn f08p_t02_cancelled_reader_wakes_waiters_and_retries() {
        let adapter = t02_adapter("build-a");
        let gate = Arc::new(tokio::sync::Notify::new());
        let reader = Arc::new(ScriptedReader {
            calls: AtomicU64::new(0),
            evidence: Some(t02_evidence()),
            gate: Some(gate.clone()),
        });
        adapter.set_contract_reader(Some(reader.clone()));

        let task_adapter = adapter.clone();
        let task = tokio::spawn(async move { task_adapter.ensure_contract_evidence().await });
        while reader.calls.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
        task.abort();
        let _ = task.await;
        assert!(!t02_evidence_installed(&adapter), "取消不得留下证据");

        // 后来者重试：reader 换成就绪的，必须能装好证据。
        gate.notify_waiters();
        let retry_reader = Arc::new(ScriptedReader::ok());
        adapter.set_contract_reader(Some(retry_reader.clone()));
        adapter.ensure_contract_evidence().await;
        assert_eq!(
            retry_reader.calls.load(Ordering::SeqCst),
            1,
            "取消后必须重试"
        );
        assert!(t02_evidence_installed(&adapter));
    }

    /// T03：能力身份在装配投影处填充——已识别目标恒携带（与契约证据槽同代同目标）；
    /// 短断链（镜像 stale、无换代）identity 不变；换包 SHA 即变；未识别 → None。
    #[tokio::test]
    async fn t03_capability_identity_stamped_at_assembly_and_stable_across_short_disconnect() {
        let adapter = t02_adapter("build-a");
        adapter.set_contract_reader(Some(Arc::new(ScriptedReader::ok())));
        adapter.ensure_contract_evidence().await;
        assert!(t02_evidence_installed(&adapter));
        let first = adapter.projection(&t02_key("t-id")).await;
        let identity = first
            .effective_operations
            .capability_identity
            .clone()
            .expect("已识别目标必须携带能力身份");
        assert_eq!(
            identity,
            super::super::capability::capability_identity_of(
                "macos|build-a|cli-a|1",
                &"a".repeat(64),
                CONTRACT_RULE_VERSION,
            ),
            "identity = 完整目标指纹 + 包 SHA + 规则版本（无路径摘要）"
        );

        // 短断链（镜像 stale、代际未换代）：identity 不变——前端可据此保留上次
        // 支持展示（展示信息，不装进授权证据）。
        {
            let mut mirrors = adapter.inner.mirrors.lock().await;
            let mut mirror =
                ThreadMirror::with_ledger(t02_key("t-id"), adapter.inner.mirror_ledger.clone());
            mirror.mark_stale();
            mirrors.insert(t02_key("t-id"), mirror);
        }
        let second = adapter.projection(&t02_key("t-id")).await;
        assert!(second.stale, "前置：镜像已 stale");
        assert_eq!(
            second.effective_operations.capability_identity.as_deref(),
            Some(identity.as_str()),
            "同目标短断链 identity 不变"
        );

        // 换包 SHA（同 build 被替换包）：身份失效——旧展示不得装进新目标。
        let target = adapter.probe_target_snapshot().unwrap();
        let mut replaced = t02_evidence();
        replaced.package_sha256 = "b".repeat(64);
        assert!(adapter.install_contract_evidence(&target, "macos|build-a|cli-a|1", replaced));
        let third = adapter.projection(&t02_key("t-id")).await;
        assert_ne!(
            third.effective_operations.capability_identity.as_deref(),
            Some(identity.as_str()),
            "包内容变了 → 身份变化"
        );

        // 未识别（无槽）→ None：不猜。
        *adapter.inner.contract_evidence.lock().unwrap() = None;
        let fourth = adapter.projection(&t02_key("t-id")).await;
        assert!(fourth.effective_operations.capability_identity.is_none());
    }

    // ============================================================
    // R07（D3）：真实重连的**展示稳定**——同一完整目标换 epoch 期间沿用上次
    // 已支持事实（仅 support/identity 展示面），证据装回即回到实时事实；
    // 身份变化（新 build/包 SHA/规则）一律不沿用。
    // ============================================================

    /// 真实重连（epoch 增、槽保留）→ `support` 不得回落到 identifying；
    /// `capabilityIdentity` 沿用；`allowed`/`evidence` 一字不动（展示事实不授权）。
    ///
    /// 用**真实临时包**（R07 修复轮 1：沿用判据含包指纹 `(len, mtime)`，假路径无法
    /// 核对 stat → 展开放弃沿用）。
    #[tokio::test]
    async fn d3_reconnect_keeps_display_support_for_same_identity() {
        let dir = tempfile::tempdir().unwrap();
        let package = dir.path().join("app.asar");
        std::fs::write(&package, b"official-package-bytes").unwrap();
        let adapter = t02_adapter_at("build-a", &package);
        adapter.set_contract_reader(Some(Arc::new(ScriptedReader::ok_pinned_to(&package))));
        adapter.ensure_contract_evidence().await;
        assert!(t02_evidence_installed(&adapter));

        let before = adapter.projection(&t02_key("t-d3")).await;
        let identity = before
            .effective_operations
            .capability_identity
            .clone()
            .expect("已识别目标必须携带能力身份");
        let blocked_before = before
            .effective_operations
            .get(CodexOperation::BlockingInput)
            .expect("status")
            .clone();
        assert_eq!(
            blocked_before.support,
            crate::services::codex_desktop_ipc::capability::SupportState::Supported,
            "前置：已识别目标"
        );

        // 真实重连：代际 +1，目标（platform/build）不变——旧证据槽随之失配。
        {
            let mut target = adapter.inner.probe_target.lock().unwrap();
            let key = target.as_ref().and_then(|t| t.key.clone());
            let epoch = adapter.inner.epoch.fetch_add(1, Ordering::SeqCst) + 1;
            *target = Some(ProbeTarget {
                epoch,
                platform: "macos".into(),
                build: "build-a".into(),
                key,
            });
        }
        // C03：展示身份/支持的发布前须完成本代际内容 SHA 核验（同一未变包 → 通过）。
        adapter
            .verify_package_sha_now(Some("macos|build-a|cli-a|1"))
            .await;

        let during = adapter.projection(&t02_key("t-d3")).await;
        let blocked = during
            .effective_operations
            .get(CodexOperation::BlockingInput)
            .expect("status");
        assert_eq!(
            blocked.support,
            crate::services::codex_desktop_ipc::capability::SupportState::Supported,
            "同身份重连期间不得把已支持闪成识别中"
        );
        assert_eq!(
            during.effective_operations.capability_identity.as_deref(),
            Some(identity.as_str()),
            "同身份重连沿用展示身份（前端据此保留上次展示）"
        );
        // 展示事实**不改授权**：证据槽此代际未装载 → 无证据、不允许。
        assert!(!blocked.allowed, "展示事实不得产生写资格");
        assert_eq!(
            blocked.evidence,
            crate::services::codex_desktop_ipc::capability::EvidenceSource::None,
            "展示事实不得冒充证据"
        );

        // 证据装回（真实恢复路径）→ 回到实时事实。
        adapter.ensure_contract_evidence().await;
        assert!(t02_evidence_installed(&adapter));
        let after = adapter.projection(&t02_key("t-d3")).await;
        let status = after
            .effective_operations
            .get(CodexOperation::BlockingInput)
            .expect("status");
        assert_eq!(
            status.support,
            crate::services::codex_desktop_ipc::capability::SupportState::Supported
        );
        assert_eq!(
            status.evidence,
            crate::services::codex_desktop_ipc::capability::EvidenceSource::ContractMatched,
            "证据装回后 support 依据实时事实（不是展示回退）"
        );
    }

    /// 适配关闭 + 同身份重连：取证函数直接退出不会重装证据 → 展示沿用上次支持，
    /// 原因如实报「适配已关闭」（allowed 仍 false）。
    #[tokio::test]
    async fn d3_auto_adapt_off_same_identity_keeps_supported_display() {
        let dir = tempfile::tempdir().unwrap();
        let package = dir.path().join("app.asar");
        std::fs::write(&package, b"official-package-bytes").unwrap();
        let adapter = t02_adapter_at("build-a", &package);
        let reader = Arc::new(ScriptedReader::ok_pinned_to(&package));
        adapter.set_contract_reader(Some(reader.clone()));
        adapter.ensure_contract_evidence().await;
        assert!(t02_evidence_installed(&adapter));
        let identity = adapter
            .projection(&t02_key("t-d3-off"))
            .await
            .effective_operations
            .capability_identity
            .clone()
            .expect("已识别目标必须携带能力身份");

        // 关闭自动适配（活值门）→ 取证函数不再重取；再真实重连（epoch 增，槽保留）。
        adapter.set_auto_adapt_gate(Some(Arc::new(|| false)));
        {
            let mut target = adapter.inner.probe_target.lock().unwrap();
            let key = target.as_ref().and_then(|t| t.key.clone());
            let epoch = adapter.inner.epoch.fetch_add(1, Ordering::SeqCst) + 1;
            *target = Some(ProbeTarget {
                epoch,
                platform: "macos".into(),
                build: "build-a".into(),
                key,
            });
        }
        adapter.ensure_contract_evidence().await;
        assert_eq!(
            reader.calls.load(Ordering::SeqCst),
            1,
            "适配关闭时不重取证据（既有语义不变）"
        );
        // C03：展示身份/支持的发布前须完成本代际内容 SHA 核验（同一未变包 → 通过）。
        adapter
            .verify_package_sha_now(Some("macos|build-a|cli-a|1"))
            .await;

        let during = adapter.projection(&t02_key("t-d3-off")).await;
        let status = during
            .effective_operations
            .get(CodexOperation::AsyncAnswerIdle)
            .expect("status");
        assert_eq!(
            status.support,
            crate::services::codex_desktop_ipc::capability::SupportState::Supported,
            "适配关闭 + 同身份重连不得长期显示识别中"
        );
        assert!(!status.allowed);
        assert_eq!(
            status.reason_code.as_deref(),
            Some(crate::services::codex_desktop_ipc::reason_code::OPERATION_AUTO_ADAPT_OFF),
            "原因如实报「适配已关闭」"
        );
        assert_eq!(
            during.effective_operations.capability_identity.as_deref(),
            Some(identity.as_str())
        );
        assert_eq!(
            status.evidence,
            crate::services::codex_desktop_ipc::capability::EvidenceSource::None,
            "展示事实不得冒充证据（授权面保持无证据）"
        );
    }

    /// A→B 换目标（build 变）→ 身份变 → 不沿用；同 build 换包 SHA 同理。
    #[tokio::test]
    async fn d3_identity_change_does_not_inherit_display_support() {
        // (a) 换 build：新目标不得继承旧目标的支持展示与身份。
        // 真实临时包（否则沿用判据先被包指纹拒绝，测不到 build 判据本身）。
        let dir = tempfile::tempdir().unwrap();
        let package = dir.path().join("app.asar");
        std::fs::write(&package, b"official-package-bytes").unwrap();
        let adapter = t02_adapter_at("build-a", &package);
        adapter.set_contract_reader(Some(Arc::new(ScriptedReader::ok_pinned_to(&package))));
        adapter.ensure_contract_evidence().await;
        assert!(adapter
            .projection(&t02_key("t-d3-ab"))
            .await
            .effective_operations
            .capability_identity
            .is_some());

        {
            let mut target = adapter.inner.probe_target.lock().unwrap();
            let epoch = adapter.inner.epoch.fetch_add(1, Ordering::SeqCst) + 1;
            *target = Some(ProbeTarget {
                epoch,
                platform: "macos".into(),
                build: "build-b".into(),
                key: Some("macos|build-b|cli-b|1".into()),
            });
        }
        let changed = adapter.projection(&t02_key("t-d3-ab")).await;
        assert!(
            changed.effective_operations.capability_identity.is_none(),
            "新目标不得沿用旧身份"
        );
        assert_ne!(
            changed
                .effective_operations
                .get(CodexOperation::AsyncAnswerIdle)
                .expect("status")
                .support,
            crate::services::codex_desktop_ipc::capability::SupportState::Supported,
            "新目标不继承旧目标的支持展示"
        );
        assert!(!changed
            .effective_operations
            .allows(CodexOperation::AsyncAnswerIdle));

        // (b) 同 build、包内容 SHA 变（且新证据未匹配异步答题）→ 身份变、展示不沿用。
        let replaced_adapter = t02_adapter("build-a");
        replaced_adapter.set_contract_reader(Some(Arc::new(ScriptedReader::ok())));
        replaced_adapter.ensure_contract_evidence().await;
        let old_identity = replaced_adapter
            .projection(&t02_key("t-d3-sha"))
            .await
            .effective_operations
            .capability_identity
            .clone()
            .expect("已识别目标必须携带能力身份");
        let mut replaced = t02_evidence();
        replaced.package_sha256 = "b".repeat(64);
        replaced.matches.remove(&CodexOperation::AsyncAnswerIdle);
        replaced_adapter.set_contract_evidence_snapshot(replaced);
        let after = replaced_adapter.projection(&t02_key("t-d3-sha")).await;
        assert_ne!(
            after.effective_operations.capability_identity.as_deref(),
            Some(old_identity.as_str()),
            "包内容变了 → 身份变化"
        );
        assert_eq!(
            after
                .effective_operations
                .get(CodexOperation::AsyncAnswerIdle)
                .expect("status")
                .support,
            crate::services::codex_desktop_ipc::capability::SupportState::Unmatched,
            "新身份按真实事实（识别完成但未匹配），不沿用旧支持"
        );
    }

    // ============================================================
    // R07 修复轮 1：审查 Important 1-4 的反例
    // ============================================================

    /// 便利：真实重连（代际 +1、目标保留）。
    fn simulate_reconnect(adapter: &DesktopIpcAdapter, build: &str, key: Option<String>) {
        let mut target = adapter.inner.probe_target.lock().unwrap();
        let epoch = adapter.inner.epoch.fetch_add(1, Ordering::SeqCst) + 1;
        *target = Some(ProbeTarget {
            epoch,
            platform: "macos".into(),
            build: build.into(),
            key,
        });
    }

    /// Important-1：重连后**识别失败**（`contract_error` 在场）不得仍展示上次支持
    /// ——否则用户看到「已支持 + 该版本未匹配」自相矛盾；失败持续则假"已支持"无限
    /// 延续。展示沿用只覆盖"等识别/换代号失配"窗。
    #[tokio::test]
    async fn d3_r1_contract_failure_drops_display_support() {
        let dir = tempfile::tempdir().unwrap();
        let package = dir.path().join("app.asar");
        std::fs::write(&package, b"official-package-bytes").unwrap();
        let adapter = t02_adapter_at("build-a", &package);
        adapter.set_contract_reader(Some(Arc::new(ScriptedReader::ok_pinned_to(&package))));
        adapter.ensure_contract_evidence().await;
        assert!(t02_evidence_installed(&adapter));
        let before = adapter.projection(&t02_key("t-r1")).await;
        assert_eq!(
            before
                .effective_operations
                .get(CodexOperation::AsyncAnswerIdle)
                .expect("status")
                .support,
            crate::services::codex_desktop_ipc::capability::SupportState::Supported
        );

        // 真实重连 + 识别失败（readers 换成会失败的）。
        adapter.set_contract_reader(Some(Arc::new(ScriptedReader::failing())));
        simulate_reconnect(&adapter, "build-a", Some("macos|build-a|cli-a|1".into()));
        adapter.ensure_contract_evidence().await;

        let during = adapter.projection(&t02_key("t-r1")).await;
        let status = during
            .effective_operations
            .get(CodexOperation::AsyncAnswerIdle)
            .expect("status");
        assert_ne!(
            status.support,
            crate::services::codex_desktop_ipc::capability::SupportState::Supported,
            "识别失败不得继续展示「已支持」（与原因码 operation_contract_unmatched 自相矛盾）"
        );
        assert_eq!(
            status.support,
            crate::services::codex_desktop_ipc::capability::SupportState::Identifying,
            "失败窗按真实事实（未识别）"
        );
        assert_eq!(
            status.reason_code.as_deref(),
            Some(crate::services::codex_desktop_ipc::reason_code::OPERATION_CONTRACT_UNMATCHED),
            "失败窗原因是「契约未匹配/识别失败」（与 support=identifying 不再矛盾）"
        );
        // 身份也不得沿用（展示记录整体失效）。
        assert!(
            during.effective_operations.capability_identity.is_none(),
            "识别失败不得沿用展示身份"
        );
    }

    /// Important-2：展示记录是**上次展示快照**，不是重新推导——靠 schema / 真实
    /// 成功放行、契约未匹配的操作（未知 build 审批是典型）记录里必须是 Supported。
    #[tokio::test]
    async fn d3_r1_display_record_includes_schema_and_observed_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let package = dir.path().join("app.asar");
        std::fs::write(&package, b"official-package-bytes").unwrap();
        let adapter = t02_adapter_at("build-a", &package);
        // 未知 build 的典型形态：契约识别完成但审批未匹配 + schema 已取到 accept 词。
        adapter.set_contract_reader(Some(Arc::new(ScriptedReader::ok_pinned_to(&package))));
        adapter.set_schema_evidence(Some(SchemaEvidence {
            fingerprint: "fp".into(),
            command_decisions: vec![
                crate::services::codex_desktop_ipc::pending::DECISION_ACCEPT.into(),
                crate::services::codex_desktop_ipc::pending::DECISION_DECLINE.into(),
            ],
            file_decisions: vec![
                crate::services::codex_desktop_ipc::pending::DECISION_ACCEPT.into(),
                crate::services::codex_desktop_ipc::pending::DECISION_CANCEL.into(),
            ],
        }));
        adapter.ensure_contract_evidence().await;
        assert!(t02_evidence_installed(&adapter));

        // 前置：t02_evidence 不含命令审批 → 契约未匹配，但 schema 让它是 Supported。
        let before = adapter.projection(&t02_key("t-r2")).await;
        assert_eq!(
            before
                .effective_operations
                .get(CodexOperation::CommandApproval)
                .expect("status")
                .support,
            crate::services::codex_desktop_ipc::capability::SupportState::Supported,
            "前置：schema 证据让命令审批显示已支持"
        );

        // 真实重连窗：不得把刚显示的「已支持」降级成「未匹配」。
        simulate_reconnect(&adapter, "build-a", Some("macos|build-a|cli-a|1".into()));
        let during = adapter.projection(&t02_key("t-r2")).await;
        assert_eq!(
            during
                .effective_operations
                .get(CodexOperation::CommandApproval)
                .expect("status")
                .support,
            crate::services::codex_desktop_ipc::capability::SupportState::Supported,
            "记录须是上次展示快照（含 schema 证据），不是重新推导的 unmatched"
        );
    }

    /// Important-3：同 build 换包 + 适配关闭（取证函数首行退出、包内容永不复查）→
    /// 旧 SHA 派生的展示不得无限沿用。展示记录带包指纹，stat 变化/读不到即拒绝。
    #[tokio::test]
    async fn d3_r1_package_replacement_under_auto_adapt_off_drops_display() {
        let dir = tempfile::tempdir().unwrap();
        let package = dir.path().join("app.asar");
        std::fs::write(&package, b"official-package-bytes").unwrap();

        let adapter = t02_adapter_at("build-a", &package);
        adapter.set_contract_reader(Some(Arc::new(ScriptedReader::ok_pinned_to(&package))));
        adapter.ensure_contract_evidence().await;
        assert!(t02_evidence_installed(&adapter));
        let identity = adapter
            .projection(&t02_key("t-r3"))
            .await
            .effective_operations
            .capability_identity
            .clone()
            .expect("已识别目标必须携带能力身份");

        // 包被替换（内容+大小都变）；适配关闭 → 取证函数不再复查包内容。
        std::fs::write(&package, b"REPLACED-package-bytes-longer").unwrap();
        adapter.set_auto_adapt_gate(Some(Arc::new(|| false)));
        simulate_reconnect(&adapter, "build-a", Some("macos|build-a|cli-a|1".into()));
        adapter.ensure_contract_evidence().await;

        let during = adapter.projection(&t02_key("t-r3")).await;
        assert_ne!(
            during.effective_operations.capability_identity.as_deref(),
            Some(identity.as_str()),
            "包指纹变了 → 不得沿用旧 SHA 派生的展示身份"
        );
        assert!(
            during.effective_operations.capability_identity.is_none(),
            "包指纹变了 → 展示身份为空（按识别中走真实路径）"
        );
        assert_ne!(
            during
                .effective_operations
                .get(CodexOperation::AsyncAnswerIdle)
                .expect("status")
                .support,
            crate::services::codex_desktop_ipc::capability::SupportState::Supported,
            "包指纹变了 → 不得沿用旧包的「已支持」"
        );
        // 对照：未换包时同身份重连仍沿用（证明拒绝源于包指纹而非关适配）。
        let intact_dir = tempfile::tempdir().unwrap();
        let intact = intact_dir.path().join("app.asar");
        std::fs::write(&intact, b"official-package-bytes").unwrap();
        let intact_adapter = t02_adapter_at("build-a", &intact);
        intact_adapter.set_contract_reader(Some(Arc::new(ScriptedReader::ok_pinned_to(&intact))));
        intact_adapter.ensure_contract_evidence().await;
        intact_adapter.set_auto_adapt_gate(Some(Arc::new(|| false)));
        simulate_reconnect(
            &intact_adapter,
            "build-a",
            Some("macos|build-a|cli-a|1".into()),
        );
        // C03：对照臂同一未变包 → 内容 SHA 核验通过 → 沿用 + 身份发布。
        intact_adapter
            .verify_package_sha_now(Some("macos|build-a|cli-a|1"))
            .await;
        let kept = intact_adapter.projection(&t02_key("t-r3b")).await;
        assert_eq!(
            kept.effective_operations
                .get(CodexOperation::AsyncAnswerIdle)
                .expect("status")
                .support,
            crate::services::codex_desktop_ipc::capability::SupportState::Supported,
            "未换包时同身份重连仍沿用（对照）"
        );
        assert!(kept.effective_operations.capability_identity.is_some());
    }

    /// Important-4：展示沿用必须**可被前端识别**——`OperationStatus.supportInherited`
    /// 只在沿用展示事实时置 true（生产路径可达的"连接恢复中"信号）。
    #[tokio::test]
    async fn d3_r1_support_inherited_flag_marks_display_retention() {
        let dir = tempfile::tempdir().unwrap();
        let package = dir.path().join("app.asar");
        std::fs::write(&package, b"official-package-bytes").unwrap();
        let adapter = t02_adapter_at("build-a", &package);
        adapter.set_contract_reader(Some(Arc::new(ScriptedReader::ok_pinned_to(&package))));
        adapter.ensure_contract_evidence().await;
        let before = adapter.projection(&t02_key("t-r4")).await;
        assert!(
            !before
                .effective_operations
                .get(CodexOperation::AsyncAnswerIdle)
                .expect("status")
                .support_inherited,
            "实时事实不标沿用"
        );

        simulate_reconnect(&adapter, "build-a", Some("macos|build-a|cli-a|1".into()));
        let during = adapter.projection(&t02_key("t-r4")).await;
        assert!(
            during
                .effective_operations
                .get(CodexOperation::AsyncAnswerIdle)
                .expect("status")
                .support_inherited,
            "重连窗沿用展示事实 → 置 supportInherited（前端据此显示「连接恢复中」）"
        );
        // 展示事实不授权：allowed 仍 false（无当前证据）。
        assert!(
            !during
                .effective_operations
                .get(CodexOperation::AsyncAnswerIdle)
                .expect("status")
                .allowed
        );

        // 证据装回 → 恢复实时事实，标记清除。
        adapter.ensure_contract_evidence().await;
        let after = adapter.projection(&t02_key("t-r4")).await;
        assert!(
            !after
                .effective_operations
                .get(CodexOperation::AsyncAnswerIdle)
                .expect("status")
                .support_inherited,
            "恢复实时事实后标记清除"
        );
    }

    // ============================================================
    // C03（R07 残留）：展示身份的包归属——快筛 (len, mtime) 相等不证明内容相等。
    // 记录绑定**取证时**指纹 + 内容 SHA；重连沿用前按代际完成一次内容 SHA 核验。
    // ============================================================

    /// 同长度、保留 mtime、内容不同的包替换（C03 缺口 1 的形态；h14 只改过长度）。
    fn swap_same_stat(package: &std::path::Path, new_content: &[u8]) {
        let meta = std::fs::metadata(package).expect("package stat");
        let mtime = meta.modified().expect("package mtime");
        assert_eq!(
            meta.len(),
            new_content.len() as u64,
            "测试前提：替换内容与原包同长度"
        );
        std::fs::write(package, new_content).expect("rewrite package");
        std::fs::File::options()
            .write(true)
            .open(package)
            .unwrap()
            .set_modified(mtime)
            .unwrap();
        let after = std::fs::metadata(package).expect("replaced package stat");
        assert_eq!(after.len(), meta.len(), "复核：长度未变");
        assert_eq!(after.modified().unwrap(), mtime, "复核：mtime 保留");
    }

    /// C03 缺口 1 / 验收 1：已识别 A → 关适配 → **同长度、保留 mtime、内容不同**的
    /// B 替换 → 同 build 重连。stat 快筛相等不再足以继承——本代际内容 SHA 核验
    /// 未落账时只能如实展示「上次识别结果，当前包身份待核对」（支持沿用、身份不
    /// 发布）；核验完成且**不同** → 一律不沿用（关适配下也成立：核验是展示完整性
    /// 检查，不依赖自动适配开关）。
    #[tokio::test]
    async fn c03_same_stat_package_swap_under_auto_adapt_off_does_not_inherit() {
        let dir = tempfile::tempdir().unwrap();
        let package = dir.path().join("app.asar");
        std::fs::write(&package, b"official-package-bytes").unwrap();
        let adapter = t02_adapter_at("build-a", &package);
        adapter.set_contract_reader(Some(Arc::new(ScriptedReader::ok_pinned_to(&package))));
        adapter.ensure_contract_evidence().await;
        assert!(t02_evidence_installed(&adapter));

        // 关适配 + 同 len/保留 mtime 换内容（stat 完全相同）+ 真实重连。
        adapter.set_auto_adapt_gate(Some(Arc::new(|| false)));
        swap_same_stat(&package, b"REPLACED-package-bytes");
        // 测试手动驱动核验（关掉自动后台触发取确定性；生产默认开）。
        adapter.set_package_sha_auto_verify_enabled(false);
        simulate_reconnect(&adapter, "build-a", Some("macos|build-a|cli-a|1".into()));
        adapter.ensure_contract_evidence().await;

        // 帧 1（本代际 SHA 核验未落账）：「待核对」态——支持沿用展示，但身份不发布、
        // 核对标记未置位（与已确认能力明确区分）。
        let pending = adapter.projection(&t02_key("t-c03a")).await;
        let pending_status = pending
            .effective_operations
            .get(CodexOperation::AsyncAnswerIdle)
            .expect("status")
            .clone();
        assert_eq!(
            pending_status.support,
            crate::services::codex_desktop_ipc::capability::SupportState::Supported,
            "核验未完成：如实展示「上次识别结果」"
        );
        assert!(
            pending_status.support_inherited,
            "待核对沿用也是沿用（标记在）"
        );
        assert!(
            !pending_status.support_identity_verified,
            "待核对态必须与已确认能力区分（前端换「待核对」文案）"
        );
        assert!(
            pending.effective_operations.capability_identity.is_none(),
            "不能把旧 SHA 当作当前已确认身份（核验未通过前不发布展示身份）"
        );

        // 本代际内容 SHA 核验完成：当前包内容 ≠ 被识别的那份 → 一律不沿用。
        let sha = adapter
            .verify_package_sha_now(Some("macos|build-a|cli-a|1"))
            .await;
        assert!(sha.is_some(), "核验确实对当前包完成了内容哈希");
        let settled = adapter.projection(&t02_key("t-c03a")).await;
        let status = settled
            .effective_operations
            .get(CodexOperation::AsyncAnswerIdle)
            .expect("status");
        assert_ne!(
            status.support,
            crate::services::codex_desktop_ipc::capability::SupportState::Supported,
            "同 len/mtime 不同 SHA：不继承当前支持（关适配下也成立）"
        );
        assert_eq!(
            status.support,
            crate::services::codex_desktop_ipc::capability::SupportState::Identifying,
            "已核对且不同 → 按真实事实（未识别）"
        );
        assert!(!status.support_inherited, "核对不通过 → 沿用标记撤下");
        assert!(
            settled.effective_operations.capability_identity.is_none(),
            "SHA 不同 → 不得发布 A 的身份"
        );
    }

    /// C03 缺口 2 / 验收 2：异步读完 A、**安装前**包换成 B——展示记录必须绑定
    /// **取证时**的 (len, mtime) 与 A 的内容 SHA，不得在安装时另一次 stat 把 A 的
    /// 结论与 B 的文件指纹配对（B 无需保留 A 的 mtime）。此后普通重连不得命中
    /// 该记录。
    #[tokio::test]
    async fn c03_package_swapped_between_read_and_install_binds_forensic_fingerprint() {
        let dir = tempfile::tempdir().unwrap();
        let package = dir.path().join("app.asar");
        std::fs::write(&package, b"official-package-bytes").unwrap();
        let stat_a = std::fs::metadata(&package).unwrap();
        let mtime_a = stat_a
            .modified()
            .unwrap()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        let sha_a =
            crate::services::codex_desktop_ipc::probe::desktop_contract::hash_package(&package)
                .unwrap();

        let adapter = t02_adapter_at("build-a", &package);
        // reader 在构造时钉住 A 的内容 SHA 与 (len, mtime)（取证时绑定）。
        adapter.set_contract_reader(Some(Arc::new(ScriptedReader::ok_pinned_to(&package))));
        // 安装定序缝：读取返回后、安装前 → 包被换成 B（不同长度，mtime 自然变化）。
        let swap_path = package.clone();
        adapter.set_contract_install_gate(Some(Box::new(move || {
            std::fs::write(&swap_path, b"package-swapped-during-install-window").unwrap();
        })));
        adapter.ensure_contract_evidence().await;
        assert!(
            t02_evidence_installed(&adapter),
            "A 的证据在身份守卫下安装（C03 只约束展示记录的绑定，不动授权面）"
        );

        // 展示记录：指纹必须 = 取证时 A 的 (len, mtime)、SHA = A 的内容哈希——
        // 绝不是安装时对盘上 B 另一次 stat 的结果。
        let record = adapter
            .inner
            .display_support
            .lock()
            .unwrap()
            .clone()
            .expect("安装成功必须刷新展示记录");
        assert_eq!(
            record.package_fingerprint,
            Some((stat_a.len(), mtime_a)),
            "记录指纹 = 取证时绑定并核验的 (len, mtime)，不是安装时的另一次 stat"
        );
        assert_eq!(record.package_sha256, sha_a, "记录 SHA = 取证时那份内容");
        assert_ne!(
            record.package_fingerprint,
            std::fs::metadata(&package).ok().and_then(|meta| {
                meta.modified()
                    .ok()
                    .and_then(|t| {
                        t.duration_since(std::time::UNIX_EPOCH)
                            .ok()
                            .map(|d| d.as_millis() as i64)
                    })
                    .map(|mtime| (meta.len(), mtime))
            }),
            "安装时盘上已是 B（不同长度）——记录指纹不得是它"
        );

        // 此后普通重连（关适配，不重识别）：记录指纹（A）与当前包（B）不符 →
        // 支持展示与身份一律不沿用。
        adapter.set_auto_adapt_gate(Some(Arc::new(|| false)));
        adapter.set_package_sha_auto_verify_enabled(false);
        simulate_reconnect(&adapter, "build-a", Some("macos|build-a|cli-a|1".into()));
        let during = adapter.projection(&t02_key("t-c03b")).await;
        assert!(
            during.effective_operations.capability_identity.is_none(),
            "A 的结论不得借 B 的文件指纹沿用（B 未保留 A 的 mtime）"
        );
        assert_ne!(
            during
                .effective_operations
                .get(CodexOperation::AsyncAnswerIdle)
                .expect("status")
                .support,
            crate::services::codex_desktop_ipc::capability::SupportState::Supported,
            "取证后安装前换包：A 的支持展示不得落到 B 上"
        );
    }

    /// 事实不变 → 同一策略 revision（静默期零新增投影）；无镜像时重发布静默；
    /// 证据命中不重读安装包。
    #[tokio::test]
    async fn f08p_t02_policy_republish_order_and_quiet() {
        let adapter = t02_adapter("build-a");
        let reader = Arc::new(ScriptedReader::ok());
        adapter.set_contract_reader(Some(reader.clone()));
        let mut events = adapter.subscribe();
        adapter.ensure_contract_evidence().await;
        assert!(t02_evidence_installed(&adapter));
        assert!(events.try_recv().is_err(), "没有镜像时重发布必须静默");
        let first = adapter.projection(&t02_key("t-quiet")).await;
        let second = adapter.projection(&t02_key("t-quiet")).await;
        assert_eq!(
            first.effective_operations.policy_revision, second.effective_operations.policy_revision,
            "同一组事实 → 同一策略版本（否则下游会被无谓刷新）"
        );
        adapter.ensure_contract_evidence().await;
        assert_eq!(
            reader.calls.load(Ordering::SeqCst),
            1,
            "证据命中后不得重读安装包"
        );
    }

    /// C03 验收 3 / 正例对照：**同一未变包**重连——本代际内容 SHA 核验通过后，
    /// 支持照常沿用且 `support_identity_verified` 置位（与「待核对」明确区分）；
    /// 核验前不得提前置位。
    #[tokio::test]
    async fn c03_unchanged_package_inherits_only_after_sha_verification() {
        let dir = tempfile::tempdir().unwrap();
        let package = dir.path().join("app.asar");
        std::fs::write(&package, b"official-package-bytes").unwrap();
        let adapter = t02_adapter_at("build-a", &package);
        adapter.set_contract_reader(Some(Arc::new(ScriptedReader::ok_pinned_to(&package))));
        adapter.ensure_contract_evidence().await;
        assert!(t02_evidence_installed(&adapter));

        // 关适配 + 真实重连（包未变，stat 快筛相等；关掉自动核验取确定性）。
        adapter.set_auto_adapt_gate(Some(Arc::new(|| false)));
        adapter.set_package_sha_auto_verify_enabled(false);
        simulate_reconnect(&adapter, "build-a", Some("macos|build-a|cli-a|1".into()));

        // 核验前：「待核对」沿用——支持如实显示、沿用标记在、已确认标记不在。
        let pending = adapter.projection(&t02_key("t-c03c")).await;
        let pending_status = pending
            .effective_operations
            .get(CodexOperation::AsyncAnswerIdle)
            .expect("status");
        assert_eq!(
            pending_status.support,
            crate::services::codex_desktop_ipc::capability::SupportState::Supported,
            "核验未完成：如实展示「上次识别结果」"
        );
        assert!(pending_status.support_inherited, "待核对沿用也是沿用");
        assert!(
            !pending_status.support_identity_verified,
            "核验通过前不得置已确认位"
        );

        // 本代际内容 SHA 核验通过（同一份包）→ 已确认沿用。
        let sha = adapter
            .verify_package_sha_now(Some("macos|build-a|cli-a|1"))
            .await;
        assert!(sha.is_some(), "核验确实对当前包完成了内容哈希");
        let verified = adapter.projection(&t02_key("t-c03c")).await;
        let verified_status = verified
            .effective_operations
            .get(CodexOperation::AsyncAnswerIdle)
            .expect("status");
        assert_eq!(
            verified_status.support,
            crate::services::codex_desktop_ipc::capability::SupportState::Supported,
            "同一未变包：核验通过后支持照常恢复展示"
        );
        assert!(verified_status.support_inherited);
        assert!(
            verified_status.support_identity_verified,
            "核验通过 → 与「待核对」明确区分（已确认）"
        );
    }
}

#[cfg(test)]
mod h14_package_content_tests {
    use super::*;
    use crate::services::codex_desktop_ipc::capability::{
        ContractMatch, DesktopContractEvidence, CONTRACT_RULE_VERSION,
    };
    use crate::services::codex_desktop_ipc::probe::desktop_contract::hash_package;
    use std::sync::atomic::{AtomicU64, Ordering};

    use crate::services::codex_desktop_ipc::adapter::contract_evidence_tests::{
        MemoryContractStore, NoopConnector,
    };

    struct FailingReader {
        calls: AtomicU64,
    }

    impl crate::services::codex_desktop_ipc::capability::DesktopContractReader for FailingReader {
        fn read(
            &self,
            _target: crate::services::codex_desktop_ipc::capability::ContractTarget,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<
                        Output = Result<DesktopContractEvidence, super::ProtocolError>,
                    > + Send,
            >,
        > {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async {
                Err(super::ProtocolError::InvalidState(
                    "scripted failure".into(),
                ))
            })
        }
    }

    /// N01：当前包身份与**目标代际**绑定——重连换代后旧 SHA 不得代表当前包。
    #[test]
    fn n01_package_identity_is_generation_bound() {
        let adapter = DesktopIpcAdapter::new(
            Arc::new(NoopConnector),
            ProtocolProfile::unverified("macos", "build-a"),
        );
        adapter.set_probe_key_override(Some("macos|build-a|cli|1".into()));
        let epoch = adapter
            .inner
            .epoch
            .load(std::sync::atomic::Ordering::SeqCst);
        *adapter
            .inner
            .package_sha
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(super::PackageIdentity {
            epoch,
            probe_key: "macos|build-a|cli|1".into(),
            sha256: "sha-a".into(),
        });
        assert_eq!(
            adapter.observed_target().map(|t| t.package_sha256),
            Some("sha-a".into())
        );
        // 模拟重连换代：连接 epoch 前进后，旧身份槽必须失效。
        adapter
            .inner
            .epoch
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        assert!(
            adapter.observed_target().is_none(),
            "换代后旧 SHA 不得代表当前包"
        );
        // 新代际写入新身份（真实哈希成功安装）→ 只对新包生效。
        let epoch = adapter
            .inner
            .epoch
            .load(std::sync::atomic::Ordering::SeqCst);
        *adapter
            .inner
            .package_sha
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(super::PackageIdentity {
            epoch,
            probe_key: "macos|build-a|cli|1".into(),
            sha256: "sha-b".into(),
        });
        assert_eq!(
            adapter.observed_target().map(|t| t.package_sha256),
            Some("sha-b".into())
        );
    }

    /// H14：**同 size/mtime 但内容不同** → 旧契约结论不得安装（内容哈希核对）。
    #[tokio::test]
    async fn h14_same_stat_different_content_is_not_reused() {
        let dir = tempfile::tempdir().unwrap();
        let package = dir.path().join("app.asar");
        std::fs::write(&package, b"AAAA-official").unwrap();
        let meta = std::fs::metadata(&package).unwrap();
        let mtime = meta.modified().unwrap();
        let sha = hash_package(&package).unwrap();

        let store = Arc::new(MemoryContractStore::default());
        let mut matches = std::collections::BTreeMap::new();
        matches.insert(
            crate::services::codex_desktop_ipc::capability::CodexOperation::AsyncAnswerIdle,
            ContractMatch {
                method: "thread-follower-start-turn".into(),
                base_version: 2,
                request_rule: "conversationId+turnStart".into(),
                response_rule: "result.result".into(),
                semantic_rule: "envelope".into(),
            },
        );
        let evidence = DesktopContractEvidence {
            probe_key: "macos|build-a|cli-a|1".into(),
            package_sha256: sha,
            rule_version: CONTRACT_RULE_VERSION,
            matches,
            package_size: Some(meta.len()),
            package_mtime_ms: mtime
                .duration_since(std::time::UNIX_EPOCH)
                .ok()
                .map(|d| d.as_millis() as i64),
        };
        {
            use crate::services::codex_desktop_ipc::capability::ContractEvidenceStore;
            store.store(&evidence, 1);
        }

        // 覆盖为**同长度**内容并恢复 mtime（stat 完全相同、内容不同）
        std::fs::write(&package, b"BBBB-official").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&package)
            .unwrap()
            .set_modified(mtime)
            .unwrap();

        let adapter = DesktopIpcAdapter::new(
            Arc::new(NoopConnector),
            ProtocolProfile::unverified("macos", "build-a"),
        );
        adapter.set_probe_key_override(Some("macos|build-a|cli-a|1".into()));
        adapter.set_contract_target_override(Some(
            crate::services::codex_desktop_ipc::capability::ContractTarget {
                probe_key: crate::services::codex_desktop_ipc::probe::fingerprint::ProbeKey::new(
                    "macos",
                    Some("build-a"),
                    Some("cli-a"),
                ),
                connection_epoch: 0,
                package_path: package.clone(),
                cli_path: std::path::PathBuf::from("/nonexistent/codex"),
            },
        ));
        adapter.set_contract_evidence_store(Some(store));
        let reader = Arc::new(FailingReader {
            calls: AtomicU64::new(0),
        });
        adapter.set_contract_reader(Some(reader.clone()));
        adapter.ensure_contract_evidence().await;
        assert_eq!(
            reader.calls.load(Ordering::SeqCst),
            1,
            "内容变化必须重新识别（不得复用旧结论）"
        );
        assert!(
            !adapter
                .projection(&crate::services::codex_desktop_ipc::types::ThreadKey {
                    host_id: "local".into(),
                    thread_id: "t".into(),
                })
                .await
                .effective_operations
                .allows(
                    crate::services::codex_desktop_ipc::capability::CodexOperation::AsyncAnswerIdle
                ),
            "旧结论不得生效"
        );
    }
}

/// L2 位置回归锁（2026-11-05）：授权侧载的写穿必须挂在
/// **`handle_state_changed` 的正常发布分支**（`publish_fresh_projection(&key, p)`
/// 之前），而不是只挂在 `publish_projection`（异常恢复路径）或 `projection()`
/// （轮询路径）。
///
/// 为什么需要这条锁：`publish_projection` 只在 `need_recover` 时调用
/// （adapter.rs 两处：stale 恢复与 need_snapshot），桌面端正常作答**不经过**
/// 它。第一版实现误挂在 `publish_projection`，等于没修——桌面答完后 DB hint
/// 依旧停在 pending。本测试用源码形态断言钉死正确位置：未来若有人把它挪走，
/// 这里会失败而不是静默退化。
#[cfg(test)]
mod l2_persist_call_site_tests {
    /// 取 `handle_state_changed` 到文件末尾的切片（该函数是文件的最后一个
    /// 大函数之一，其后的 `publish_projection` 等工具函数也在切片内——
    /// 我们只关心“正常分支里是否有 persist 调用”）。
    #[test]
    fn persist_runs_on_normal_state_publish_branch() {
        let src = include_str!("adapter.rs");
        // 正常分支的标志：`publish_fresh_projection(&key, p)` 带 &key
        // （`publish_projection` 里是 `publish_fresh_projection(key, p)`，无 &）。
        let marker = "adapter.publish_fresh_projection(&key, p).await;";
        let at = src
            .find(marker)
            .expect("正常发布分支必须存在（handle_state_changed 的 fresh 分支）");
        // 发布前尝试写穿；只有写入成功时才表示 DB 已记下，失败仍可发布观察。
        // A2.2：源码上游文本增删会平移字节偏移，2000 字节回溯点可能落在多字节
        // 字符中间——右向吸附到字符边界，窗口语义（最多回溯 2000 字节）不变。
        let mut start = at.saturating_sub(2000);
        while start < at && !src.is_char_boundary(start) {
            start += 1;
        }
        let window = &src[start..at];
        assert!(
            window.contains("persist_authorized_hints(hint)"),
            "handle_state_changed 正常发布分支必须先写穿持久提示（L2）；\
             若挪到 publish_projection（异常恢复路径）等于没修。窗口片段：\n{window}"
        );
    }

    /// 恢复路径也只持久化同次镜像观察捕获的授权侧载。
    #[test]
    fn recovery_publish_uses_authorized_observation() {
        let src = include_str!("adapter.rs");
        let fn_start = src
            .find("async fn publish_projection(adapter: &DesktopIpcAdapter, key: &ThreadKey) {")
            .expect("publish_projection 必须存在");
        let tail = &src[fn_start..];
        let fn_end = tail
            .find("\nasync fn current_conn(")
            .expect("publish_projection 之后应紧跟 current_conn");
        let body = &tail[..fn_end];
        assert!(
            body.contains("capture_hint_observation") && body.contains("persist_authorized_hints"),
            "publish_projection 必须使用同次观察的授权侧载"
        );
    }
}

#[cfg(test)]
mod pr202_hint_init_tests {
    use super::*;
    use crate::database::dao::codex_interactions::StoredInteractionHint;
    use crate::services::codex_desktop_ipc::async_question::{
        AsyncQuestionView, InteractionHint, InteractionHintStore, InteractionState,
    };
    use std::sync::atomic::{AtomicBool, AtomicUsize};

    #[tokio::test]
    async fn b1_serial_adapter_rebuild_preserves_retired_sources() {
        let (old, key, _) = setup();
        let ledger = old.answer_validity();
        let witness = |id: &str| super::super::async_question::AnswerWitness {
            proof_version: 1,
            answer_turn_id: "turn".into(),
            answer_item_id: id.into(),
            answer_digest: "digest".into(),
        };
        assert!(ledger.apply(&key, "q", Some("v1"), Some(&witness("old")), &[]));
        assert!(ledger.apply(&key, "q", Some("v2"), Some(&witness("new")), &[]));
        old.begin_shutdown();
        old.shutdown().await;
        drop(old);
        let replacement = DesktopIpcAdapter::with_answer_validity(
            Arc::new(super::publish_protocol_tests::NoopConnector),
            ProtocolProfile::closed(),
            ledger,
        );
        assert!(!replacement
            .inner
            .answer_validity
            .allows_candidate(&key, "q", "old"));
        assert!(replacement
            .inner
            .answer_validity
            .allows_candidate(&key, "q", "new"));
    }

    #[tokio::test]
    async fn b1_replayed_witness_is_not_persisted_valid() {
        use super::super::hint_state::WriteOutcome;
        use crate::remote::codex_evidence::StoreInteractionHints;
        use crate::remote::pairing::DeviceStore;
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        let _ = crate::database::schema::init(&conn);
        crate::database::migration::migrate(&conn).unwrap();
        let store = Arc::new(StoreInteractionHints::new(DeviceStore::Owned(Arc::new(
            std::sync::Mutex::new(conn),
        ))));
        let adapter = DesktopIpcAdapter::new(
            Arc::new(super::publish_protocol_tests::NoopConnector),
            ProtocolProfile::closed(),
        );
        adapter.set_interaction_hint_store(Some(store.clone()));
        let key = ThreadKey {
            host_id: "local".into(),
            thread_id: "replay".into(),
        };
        adapter.ensure_interaction_hints(&key).await;
        let lease = super::super::types::OwnerLease {
            key: key.clone(),
            client_id: "owner".into(),
            epoch: 1,
            generation: 1,
        };
        let mut mirror = ThreadMirror::new(key.clone());
        mirror.set_answer_validity_ledger(adapter.inner.answer_validity.clone());
        mirror.bind_hint_authority(super::super::hint_commit::HintLeaseAuthority::new(
            lease.clone(),
        ));
        let envelope = super::super::async_question::compose_async_answer("call-1", 0, "Q", "A");
        let state = serde_json::json!({"turnHistory":{"history":{"isComplete":true,"entitiesByKey":{
            "q":{"turnId":"q","status":"completed","items":[{"type":"agentMessage","id":"call-1","questions":[{"title":"Q"}]}]},
            "a":{"turnId":"a","status":"completed","items":[{"type":"userMessage","id":"answer-1","content":[{"type":"text","text":envelope}]}]}
        },"islands":[{"entries":[{"value":"q"},{"value":"a"}]}]}}});
        mirror
            .apply(
                &lease,
                &serde_json::json!({"type":"snapshot","revision":1,"conversationState":state}),
            )
            .unwrap();
        super::super::async_question::WITNESS_ANALYSIS_PASSES.with(|count| count.set(0));
        let (projection, witnesses) = mirror.project_with_witnesses(adapter.current_caps());
        assert_eq!(
            projection.async_questions[0].state,
            InteractionState::Answered
        );
        let old = adapter
            .capture_hint_observation_with_witnesses(
                &key,
                &mirror,
                &projection.async_questions,
                &witnesses,
            )
            .unwrap();
        let analysis_passes =
            super::super::async_question::WITNESS_ANALYSIS_PASSES.with(|count| count.get());
        assert_eq!(
            analysis_passes, 1,
            "projection and capture must share one analysis"
        );
        let old_observation = old.observation.clone();
        let old_scope = old.scope;
        adapter.persist_authorized_hints(old).await;
        mirror.apply(&lease, &serde_json::json!({"type":"patches","baseRevision":1,"revision":2,"patches":[{"op":"replace","path":["turnHistory","history","entitiesByKey","q","items",0,"questions",0,"title"],"value":"Q1"}]})).unwrap();
        mirror.apply(&lease, &serde_json::json!({"type":"patches","baseRevision":2,"revision":3,"patches":[{"op":"replace","path":["turnHistory","history","entitiesByKey","q","items",0,"questions",0,"title"],"value":"Q"}]})).unwrap();
        let replay = mirror.project(adapter.current_caps());
        assert_eq!(replay.async_questions[0].state, InteractionState::Unknown);
        let newer = adapter
            .capture_hint_observation(&key, &mirror, &replay.async_questions)
            .unwrap();
        {
            let mut guard = adapter.inner.hint_observations.lock().unwrap();
            let observations = guard.as_mut().unwrap();
            let late_ack: Vec<_> = old_observation
                .hints
                .iter()
                .cloned()
                .map(WriteOutcome::Applied)
                .collect();
            observations
                .state
                .apply_report_scoped(&old_observation, old_scope, &late_ack);
        }
        adapter.persist_authorized_hints(newer).await;
        let rows = store.load(&key.thread_id).unwrap();
        let row = rows
            .iter()
            .find(|row| row.source_item_id == "call-1")
            .unwrap();
        assert_eq!(row.last_fact, "unknown");
        assert_ne!(row.evidence_state.as_deref(), Some("valid"));
    }

    #[tokio::test]
    async fn b1_revocations_survive_remote_stop_start() {
        let (adapter, key, _) = setup();
        let ledger = &adapter.inner.answer_validity;
        let witness = |id: &str| super::super::async_question::AnswerWitness {
            proof_version: 1,
            answer_turn_id: "turn".into(),
            answer_item_id: id.into(),
            answer_digest: "digest".into(),
        };
        assert!(ledger.apply(
            &key,
            "question",
            Some("before"),
            Some(&witness("answer-1")),
            &[]
        ));
        assert!(ledger.apply(
            &key,
            "question",
            Some("after"),
            Some(&witness("answer-2")),
            &[]
        ));
        assert!(!ledger.allows_candidate(&key, "question", "answer-1"));
        adapter.begin_remote_shutdown();
        adapter.shutdown().await;
        adapter.resume();
        assert!(!ledger.allows_candidate(&key, "question", "answer-1"));
        assert!(ledger.allows_candidate(&key, "question", "answer-2"));
    }

    #[derive(Default)]
    struct MemoryHints {
        rows: std::sync::Mutex<Vec<StoredInteractionHint>>,
        loads: AtomicUsize,
        fail_next_load: AtomicBool,
        writes: AtomicUsize,
        fail_next_write: AtomicBool,
        fence_next_write: AtomicBool,
        ack_gate:
            std::sync::Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
    }

    impl InteractionHintStore for MemoryHints {
        fn load(&self, thread_id: &str) -> Option<Vec<StoredInteractionHint>> {
            self.loads.fetch_add(1, Ordering::SeqCst);
            if self.fail_next_load.swap(false, Ordering::SeqCst) {
                return None;
            }
            Some(
                self.rows
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|row| row.thread_id == thread_id)
                    .cloned()
                    .collect(),
            )
        }

        fn begin_epoch(&self) -> Result<i64, super::super::async_question::HintStoreError> {
            Ok(1)
        }
        fn write_batch(
            &self,
            _epoch: i64,
            hints: &[super::super::hint_state::VersionedHint],
            at_ms: i64,
            permit: &super::super::hint_commit::HintCommitPermit,
        ) -> Result<
            super::super::async_question::BatchWriteReport,
            super::super::async_question::HintStoreError,
        > {
            use super::super::async_question::HintStoreError;
            use super::super::hint_state::WriteOutcome;
            self.writes.fetch_add(1, Ordering::SeqCst);
            if self.fence_next_write.swap(false, Ordering::SeqCst) {
                return Err(HintStoreError::OwnerFenced);
            }
            if self.fail_next_write.swap(false, Ordering::SeqCst) {
                return Err(HintStoreError::Storage);
            }
            let mut rows = self.rows.lock().unwrap();
            let guard = permit.lock().map_err(|_| HintStoreError::Fenced)?;
            for h in hints {
                let row = h
                    .hint
                    .to_stored(at_ms, Some(h.version.epoch), Some(h.version.sequence));
                if let Some(existing) = rows.iter_mut().find(|r| {
                    r.thread_id == row.thread_id
                        && r.source_turn_id == row.source_turn_id
                        && r.source_item_id == row.source_item_id
                        && r.question_index == row.question_index
                }) {
                    *existing = row;
                } else {
                    rows.push(row);
                }
            }
            drop(guard);
            drop(rows);
            if let Some((reached, release)) = self.ack_gate.lock().unwrap().take() {
                reached.send(()).unwrap();
                release
                    .recv_timeout(std::time::Duration::from_secs(10))
                    .unwrap();
            }
            Ok(hints.iter().cloned().map(WriteOutcome::Applied).collect())
        }

        fn upsert(&self, hint: &InteractionHint, at_ms: i64) {
            self.writes.fetch_add(1, Ordering::SeqCst);
            if self.fail_next_write.swap(false, Ordering::SeqCst) {
                return;
            }
            let row = StoredInteractionHint {
                thread_id: hint.thread_id.clone(),
                source_turn_id: hint.source_turn_id.clone(),
                source_item_id: hint.source_item_id.clone(),
                question_index: hint.question_index,
                last_fact: hint.last_fact.clone(),
                updated_at: at_ms,
                observation_epoch: None,
                observation_seq: None,
                proof_version: None,
                answer_turn_id: None,
                answer_item_id: None,
                answer_digest: None,
                evidence_state: None,
            };
            let mut rows = self.rows.lock().unwrap();
            if let Some(slot) = rows.iter_mut().find(|old| {
                old.thread_id == row.thread_id
                    && old.source_turn_id == row.source_turn_id
                    && old.source_item_id == row.source_item_id
                    && old.question_index == row.question_index
            }) {
                *slot = row;
            } else {
                rows.push(row);
            }
        }
    }

    fn setup() -> (DesktopIpcAdapter, ThreadKey, Arc<MemoryHints>) {
        let adapter = DesktopIpcAdapter::new(
            Arc::new(super::publish_protocol_tests::NoopConnector),
            ProtocolProfile::closed(),
        );
        let key = ThreadKey {
            host_id: "local".into(),
            thread_id: "th".into(),
        };
        let store = Arc::new(MemoryHints::default());
        store.rows.lock().unwrap().push(StoredInteractionHint {
            thread_id: "th".into(),
            source_turn_id: "t-old".into(),
            source_item_id: "old-item".into(),
            question_index: 0,
            last_fact: "pending".into(),
            updated_at: 1,
            observation_epoch: None,
            observation_seq: None,
            proof_version: None,
            answer_turn_id: None,
            answer_item_id: None,
            answer_digest: None,
            evidence_state: None,
        });
        adapter.set_interaction_hint_store(Some(store.clone()));
        (adapter, key, store)
    }

    fn new_question() -> AsyncQuestionView {
        AsyncQuestionView {
            question_key: "[\"request_user_input_async\",\"new-item\",0]".into(),
            context_token: "test-only".into(),
            source_turn_id: "t-new".into(),
            source_item_id: "new-item".into(),
            question_index: 0,
            title: "测试题".into(),
            options: vec![],
            state: InteractionState::Pending,
            actionable: true,
            disabled_reason_code: None,
        }
    }

    async fn live_mirror(adapter: &DesktopIpcAdapter, key: &ThreadKey) -> ThreadMirror {
        adapter.ensure_interaction_hints(key).await;
        let lease = super::super::types::OwnerLease {
            key: key.clone(),
            client_id: "owner".into(),
            epoch: 1,
            generation: 1,
        };
        let authority = super::super::hint_commit::HintLeaseAuthority::new(lease.clone());
        let mut mirror = ThreadMirror::new(key.clone());
        mirror.bind_hint_authority(authority);
        mirror
            .apply(
                &lease,
                &serde_json::json!({"type":"snapshot", "revision":1, "conversationState":{}}),
            )
            .unwrap();
        mirror
    }

    #[tokio::test]
    async fn b1_loading_failure_after_other_thread_initialized_never_seeds_cache() {
        let (adapter, first, store) = setup();
        adapter.ensure_interaction_hints(&first).await;
        let second = ThreadKey {
            host_id: "local".into(),
            thread_id: "other".into(),
        };
        store.rows.lock().unwrap().push(StoredInteractionHint {
            thread_id: "other".into(),
            source_turn_id: "old".into(),
            source_item_id: "old-item".into(),
            question_index: 0,
            last_fact: "pending".into(),
            updated_at: 1,
            observation_epoch: None,
            observation_seq: None,
            proof_version: None,
            answer_turn_id: None,
            answer_item_id: None,
            answer_digest: None,
            evidence_state: None,
        });
        store.fail_next_load.store(true, Ordering::SeqCst);
        adapter.ensure_interaction_hints(&second).await;
        let lease = super::super::types::OwnerLease {
            key: second.clone(),
            client_id: "owner".into(),
            epoch: 1,
            generation: 1,
        };
        let mut mirror = ThreadMirror::new(second.clone());
        mirror.bind_hint_authority(super::super::hint_commit::HintLeaseAuthority::new(
            lease.clone(),
        ));
        mirror
            .apply(
                &lease,
                &serde_json::json!({"type":"snapshot", "revision":1, "conversationState":{}}),
            )
            .unwrap();
        assert!(adapter
            .capture_hint_observation(&second, &mirror, &[new_question()])
            .is_none());
        assert_eq!(store.writes.load(Ordering::SeqCst), 0);
        adapter.ensure_interaction_hints(&second).await;
        let observation = adapter
            .capture_hint_observation(&second, &mirror, &[new_question()])
            .unwrap();
        adapter.persist_authorized_hints(observation).await;
        let cache = adapter.inner.interaction_hints_cache.lock().unwrap();
        let rows = cache.get("other").unwrap();
        assert!(rows.iter().any(|row| row.source_item_id == "old-item"));
        assert!(rows.iter().any(|row| row.source_item_id == "new-item"));
    }

    #[tokio::test]
    async fn b1_empty_projection_retries_existing_dirty() {
        let (adapter, key, store) = setup();
        let mirror = live_mirror(&adapter, &key).await;
        store.fail_next_write.store(true, Ordering::SeqCst);
        let first = adapter
            .capture_hint_observation(&key, &mirror, &[new_question()])
            .unwrap();
        adapter.persist_authorized_hints(first).await;
        let empty = adapter
            .capture_hint_observation(&key, &mirror, &[])
            .unwrap();
        adapter.persist_authorized_hints(empty).await;
        assert_eq!(store.writes.load(Ordering::SeqCst), 2);
        assert!(store
            .rows
            .lock()
            .unwrap()
            .iter()
            .any(|row| row.source_item_id == "new-item"));
    }

    #[tokio::test]
    async fn b1_adapter_owner_fenced_does_not_advance_durable() {
        let (adapter, key, store) = setup();
        let mirror = live_mirror(&adapter, &key).await;
        let authorized = adapter
            .capture_hint_observation(&key, &mirror, &[new_question()])
            .unwrap();
        let observation = authorized.observation.clone();
        let scope = authorized.scope;
        // A3.2/T9：capture token 有界化，断言经实际写批（prepare_batch_scoped）。
        let batch_before = {
            let observations = adapter.inner.hint_observations.lock().unwrap();
            let state = &observations.as_ref().unwrap().state;
            let batch = state.prepare_batch_scoped(&observation, scope);
            assert_eq!(batch.len(), 1, "实际写批携带 new-item 最新事实");
            assert_eq!(batch[0].hint.source_item_id, "new-item");
            batch
        };
        store.fence_next_write.store(true, Ordering::SeqCst);
        adapter.persist_authorized_hints(authorized).await;
        let observations = adapter.inner.hint_observations.lock().unwrap();
        let state = &observations.as_ref().unwrap().state;
        assert!(state.durable_for_test(&batch_before[0].hint).is_none());
        assert_eq!(
            state.prepare_batch_scoped(&observation, scope),
            batch_before,
            "fenced 后批次保持（重试面不变）"
        );
        assert!(!store
            .rows
            .lock()
            .unwrap()
            .iter()
            .any(|row| row.source_item_id == "new-item"));
    }

    #[tokio::test]
    async fn b1_unknown_observation_does_not_mark_witness_valid() {
        let (adapter, key, _) = setup();
        adapter.ensure_interaction_hints(&key).await;
        let lease = super::super::types::OwnerLease {
            key: key.clone(),
            client_id: "owner".into(),
            epoch: 1,
            generation: 1,
        };
        let mut mirror = ThreadMirror::new(key.clone());
        mirror.bind_hint_authority(super::super::hint_commit::HintLeaseAuthority::new(
            lease.clone(),
        ));
        let envelope = super::super::async_question::compose_async_answer("call-1", 0, "Q", "A");
        let state = serde_json::json!({"turnHistory":{"history":{"isComplete":true,"entitiesByKey":{
            "q":{"turnId":"q","items":[{"type":"agentMessage","id":"call-1","questions":[{"title":"Q"}]}]},
            "a":{"turnId":"a","items":[{"type":"userMessage","id":"answer","content":[{"type":"text","text":envelope}]}]}
        },"islands":[{"entries":[{"value":"q"},{"value":"a"}]}]}}});
        mirror
            .apply(
                &lease,
                &serde_json::json!({"type":"snapshot","revision":1,"conversationState":state}),
            )
            .unwrap();
        let mut question = new_question();
        question.question_key = super::super::async_question::question_item_id("call-1", 0);
        question.source_turn_id = "q".into();
        question.source_item_id = "call-1".into();
        question.state = InteractionState::Unknown;
        let observed = adapter
            .capture_hint_observation(&key, &mirror, &[question])
            .unwrap();
        // A3.2/T9：capture token 有界化，断言经实际写批（prepare_batch_scoped）
        // + durable 查询：unknown 观察不得把 witness 标记为 valid。
        let observations = adapter.inner.hint_observations.lock().unwrap();
        let state = &observations.as_ref().unwrap().state;
        let batch = state.prepare_batch_scoped(&observed.observation, observed.scope);
        assert_eq!(batch.len(), 1, "实际写批携带 call-1 最新事实");
        assert_ne!(
            batch[0].hint.evidence_state.as_deref(),
            Some("valid"),
            "unknown 观察不得把 witness 标记为 valid"
        );
        assert_eq!(batch[0].hint.last_fact, "unknown");
        assert!(state.durable_for_test(&batch[0].hint).is_none());
    }

    #[tokio::test]
    async fn b1_new_scope_empty_observation_does_not_retry_old_dirty() {
        let (adapter, key, store) = setup();
        let mut mirror = live_mirror(&adapter, &key).await;
        store.fail_next_write.store(true, Ordering::SeqCst);
        let mut answered = new_question();
        answered.state = InteractionState::Answered;
        let old = adapter
            .capture_hint_observation(&key, &mirror, &[answered])
            .unwrap();
        adapter.persist_authorized_hints(old).await;
        mirror.mark_stale();
        let lease = mirror.lease().unwrap().clone();
        mirror.apply(&lease, &serde_json::json!({"type":"patches", "baseRevision":1, "revision":2, "patches":[]})).unwrap();
        let new = adapter
            .capture_hint_observation(&key, &mirror, &[])
            .unwrap();
        adapter.persist_authorized_hints(new).await;
        assert_eq!(
            store.writes.load(Ordering::SeqCst),
            1,
            "旧 scope 未重见的 dirty 不得重试"
        );
    }

    #[tokio::test]
    async fn b1_adapter_older_observation_cannot_replace_new_fact() {
        let (adapter, key, store) = setup();
        let mirror = live_mirror(&adapter, &key).await;
        let old = adapter
            .capture_hint_observation(&key, &mirror, &[new_question()])
            .unwrap();
        let mut answered = new_question();
        answered.state = InteractionState::Answered;
        let new = adapter
            .capture_hint_observation(&key, &mirror, &[answered])
            .unwrap();
        adapter.persist_authorized_hints(new).await;
        adapter.persist_authorized_hints(old).await;
        let rows = store.rows.lock().unwrap();
        assert_eq!(
            rows.iter()
                .find(|row| row.source_item_id == "new-item")
                .unwrap()
                .last_fact,
            "answered"
        );
        assert_eq!(store.writes.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn b1_pending_answered_pending_is_not_content_deduped() {
        let (adapter, key, store) = setup();
        let mirror = live_mirror(&adapter, &key).await;
        for state in [
            InteractionState::Pending,
            InteractionState::Answered,
            InteractionState::Pending,
        ] {
            let mut question = new_question();
            question.state = state;
            let observation = adapter
                .capture_hint_observation(&key, &mirror, &[question])
                .unwrap();
            adapter.persist_authorized_hints(observation).await;
        }
        let rows = store.rows.lock().unwrap();
        let row = rows
            .iter()
            .find(|row| row.source_item_id == "new-item")
            .unwrap();
        assert_eq!(row.last_fact, "pending");
        assert_eq!(row.observation_seq, Some(3));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn b1_revoked_scope_ack_cannot_clear_new_dirty() {
        let (adapter, key, store) = setup();
        let mut mirror = live_mirror(&adapter, &key).await;
        let (reached_tx, reached_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        *store.ack_gate.lock().unwrap() = Some((reached_tx, release_rx));
        let old = adapter
            .capture_hint_observation(&key, &mirror, &[new_question()])
            .unwrap();
        let writer = adapter.clone();
        let pending = tokio::spawn(async move {
            writer.persist_authorized_hints(old).await;
        });
        reached_rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
        let lease = mirror.lease().unwrap().clone();
        mirror
            .apply(
                &lease,
                &serde_json::json!({"type":"snapshot", "revision":2, "conversationState":{}}),
            )
            .unwrap();
        let mut answered = new_question();
        answered.state = InteractionState::Answered;
        let current = adapter
            .capture_hint_observation(&key, &mirror, &[answered])
            .unwrap();
        release_tx.send(()).unwrap();
        pending.await.unwrap();
        adapter.persist_authorized_hints(current).await;
        let rows = store.rows.lock().unwrap();
        assert_eq!(
            rows.iter()
                .find(|row| row.source_item_id == "new-item")
                .unwrap()
                .last_fact,
            "answered"
        );
        assert_eq!(store.writes.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn b1_hint_write_failure_retries() {
        let (adapter, key, store) = setup();
        adapter.ensure_interaction_hints(&key).await;
        let lease = super::super::types::OwnerLease {
            key: key.clone(),
            client_id: "owner".into(),
            epoch: 1,
            generation: 1,
        };
        let authority = super::super::hint_commit::HintLeaseAuthority::new(lease.clone());
        let mut mirror = ThreadMirror::new(key.clone());
        mirror.bind_hint_authority(authority);
        mirror
            .apply(
                &lease,
                &serde_json::json!({"type":"snapshot", "revision":1, "conversationState":{}}),
            )
            .unwrap();
        store.fail_next_write.store(true, Ordering::SeqCst);
        let first = adapter
            .capture_hint_observation(&key, &mirror, &[new_question()])
            .unwrap();
        adapter.persist_authorized_hints(first).await;
        assert!(!store
            .rows
            .lock()
            .unwrap()
            .iter()
            .any(|r| r.source_item_id == "new-item"));
        let second = adapter
            .capture_hint_observation(&key, &mirror, &[new_question()])
            .unwrap();
        adapter.persist_authorized_hints(second).await;
        assert_eq!(
            store.writes.load(Ordering::SeqCst),
            2,
            "失败后同一事实必须再次写入"
        );
        assert!(store
            .rows
            .lock()
            .unwrap()
            .iter()
            .any(|r| r.source_item_id == "new-item"));
    }

    #[tokio::test]
    async fn pr202_first_persist_loads_old_hints() {
        let (adapter, key, store) = setup();
        adapter
            .persist_interaction_hints(&key, &[new_question()])
            .await;
        adapter.ensure_interaction_hints(&key).await;
        assert_eq!(store.loads.load(Ordering::SeqCst), 1);
        let cache = adapter.inner.interaction_hints_cache.lock().unwrap();
        let rows = cache.get("th").unwrap();
        assert!(rows.iter().any(|row| row.source_item_id == "old-item"));
        assert!(rows.iter().any(|row| row.source_item_id == "new-item"));
    }

    #[tokio::test]
    async fn pr202_load_failure_does_not_mark_cache_loaded() {
        let (adapter, key, store) = setup();
        store.fail_next_load.store(true, Ordering::SeqCst);
        adapter
            .persist_interaction_hints(&key, &[new_question()])
            .await;
        assert!(!adapter
            .inner
            .interaction_hints_cache
            .lock()
            .unwrap()
            .contains_key("th"));
        adapter
            .persist_interaction_hints(&key, &[new_question()])
            .await;
        let cache = adapter.inner.interaction_hints_cache.lock().unwrap();
        let rows = cache.get("th").unwrap();
        assert!(rows.iter().any(|row| row.source_item_id == "old-item"));
        assert!(rows.iter().any(|row| row.source_item_id == "new-item"));
    }
    #[tokio::test]
    async fn pr202_hints_stay_thread_scoped() {
        let (adapter, key, store) = setup();
        let other = ThreadKey {
            host_id: "local".into(),
            thread_id: "other".into(),
        };
        let mut same = new_question();
        same.source_item_id = "old-item".into();
        adapter.persist_interaction_hints(&other, &[same]).await;
        adapter.ensure_interaction_hints(&key).await;
        let cache = adapter.inner.interaction_hints_cache.lock().unwrap();
        assert!(cache["th"].iter().all(|hint| hint.thread_id == "th"));
        assert!(cache["other"].iter().all(|hint| hint.thread_id == "other"));
        assert_eq!(store.loads.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn pr202_load_and_persist_are_serialized() {
        struct BlockingHints {
            inner: Arc<MemoryHints>,
            started: std::sync::mpsc::Sender<()>,
            release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
        }
        impl InteractionHintStore for BlockingHints {
            fn load(&self, thread_id: &str) -> Option<Vec<StoredInteractionHint>> {
                self.started.send(()).unwrap();
                self.release.lock().unwrap().recv().unwrap();
                self.inner.load(thread_id)
            }
            fn upsert(&self, hint: &InteractionHint, at_ms: i64) {
                self.inner.upsert(hint, at_ms);
            }
        }
        let (adapter, key, store) = setup();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        adapter.set_interaction_hint_store(Some(Arc::new(BlockingHints {
            inner: store.clone(),
            started: started_tx,
            release: std::sync::Mutex::new(release_rx),
        })));
        let loader = adapter.clone();
        let loader_key = key.clone();
        let load = tokio::spawn(async move { loader.ensure_interaction_hints(&loader_key).await });
        tokio::task::spawn_blocking(move || started_rx.recv().unwrap())
            .await
            .unwrap();
        let writer = adapter.clone();
        let writer_key = key.clone();
        let persist = tokio::spawn(async move {
            writer
                .persist_interaction_hints(&writer_key, &[new_question()])
                .await
        });
        tokio::task::yield_now().await;
        assert!(!persist.is_finished());
        release_tx.send(()).unwrap();
        load.await.unwrap();
        persist.await.unwrap();
        let cache = adapter.inner.interaction_hints_cache.lock().unwrap();
        assert!(cache["th"]
            .iter()
            .any(|row| row.source_item_id == "old-item"));
        assert!(cache["th"]
            .iter()
            .any(|row| row.source_item_id == "new-item"));
        assert_eq!(store.loads.load(Ordering::SeqCst), 1);
    }
}

#[cfg(test)]
mod b1_transition_forwarder_tests {
    use super::super::async_question::{InteractionHint, InteractionHintStore};
    use super::super::hint_state::{HintVersion, VersionedHint};
    use super::*;
    use crate::remote::codex_evidence::StoreInteractionHints;
    use crate::remote::pairing::DeviceStore;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tokio::io::AsyncWriteExt;

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn b1_revocation_during_slow_commit_does_not_stall_other_threads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("isolated.sqlite");
        let writer = rusqlite::Connection::open(&path).unwrap();
        writer.execute_batch("PRAGMA journal_mode=DELETE").unwrap();
        writer.busy_timeout(Duration::from_secs(20)).unwrap();
        let _ = crate::database::schema::init(&writer);
        crate::database::migration::migrate(&writer).unwrap();
        let epoch =
            crate::database::dao::codex_interactions::next_hint_epoch_conn(&writer).unwrap();
        let reader = rusqlite::Connection::open(&path).unwrap();
        reader
            .execute_batch("BEGIN; SELECT count(*) FROM codex_interaction_hints")
            .unwrap();
        let store = StoreInteractionHints::new(DeviceStore::Owned(Arc::new(Mutex::new(writer))));
        let adapter = DesktopIpcAdapter::new(
            Arc::new(super::publish_protocol_tests::NoopConnector),
            super::super::profile::ProtocolProfile::closed(),
        );
        let a = ThreadKey {
            host_id: "local".into(),
            thread_id: "a".into(),
        };
        let b = ThreadKey {
            host_id: "local".into(),
            thread_id: "b".into(),
        };
        let c = ThreadKey {
            host_id: "local".into(),
            thread_id: "c".into(),
        };
        let (authority, permit, b_validity, mut c_validity) = {
            let mut owners = adapter.inner.owners.lock().await;
            let lease_a = owners.bind(a.clone(), "owner-a".into(), 1);
            let lease_b = owners.bind(b.clone(), "owner-b".into(), 1);
            let lease_c = owners.bind(c.clone(), "owner-c".into(), 1);
            let authority = owners.authority(&lease_a).unwrap();
            (
                authority.clone(),
                authority.rotate_scope().unwrap(),
                owners.validity(&lease_b),
                owners.validity(&lease_c),
            )
        };
        {
            let mut mirrors = adapter.inner.mirrors.lock().await;
            mirrors.insert(a.clone(), ThreadMirror::new(a.clone()));
            mirrors.insert(b.clone(), ThreadMirror::new(b.clone()));
            mirrors.insert(c.clone(), ThreadMirror::new(c.clone()));
        }
        let fact = VersionedHint {
            hint: InteractionHint {
                thread_id: "a".into(),
                source_turn_id: "turn".into(),
                source_item_id: "item".into(),
                question_index: 0,
                last_fact: "unknown".into(),
                witness: None,
                evidence_state: None,
            },
            version: HintVersion { epoch, sequence: 1 },
        };
        let gate_probe = permit.clone();
        let release_gate_probe = permit.clone();
        let write =
            tokio::task::spawn_blocking(move || store.write_batch(epoch, &[fact], 1, &permit));
        let observe_path = path.clone();
        let pending = tokio::task::spawn_blocking(move || {
            let observer = rusqlite::Connection::open(observe_path).unwrap();
            observer.busy_timeout(Duration::ZERO).unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while std::time::Instant::now() < deadline {
                if matches!(observer.query_row("SELECT count(*) FROM codex_interaction_hints", [], |r| r.get::<_, i64>(0)), Err(rusqlite::Error::SqliteFailure(ref e, _)) if e.code == rusqlite::ErrorCode::DatabaseBusy) && gate_probe.test_gate_held() { return true; }
                std::thread::yield_now();
            }
            false
        }).await.unwrap();
        if !pending {
            reader.execute_batch("ROLLBACK").unwrap();
            let _ = write.await;
            panic!("failed to establish real pending COMMIT");
        }
        let (client, mut peer) = tokio::io::duplex(65536);
        let conn = super::super::connection::spawn(
            Box::new(client),
            super::super::profile::ProtocolProfile::closed(),
            1,
        );
        let forward_adapter = adapter.clone();
        let forward_conn = conn.clone();
        let mut forward =
            tokio::spawn(async move { forward_events(forward_adapter, forward_conn).await });
        let probe = &adapter.inner.transition_test_probe;
        let subscribed = tokio::time::timeout(Duration::from_secs(3), async {
            while !probe.subscribed.load(Ordering::Acquire) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .is_ok();
        let event = |client: &str| serde_json::json!({"type":"broadcast","method":"client-status-changed","version":0,"params":{"clientId":client,"status":"disconnected"}});
        peer.write_all(&super::super::codec::encode_frame(&event("owner-a")).unwrap())
            .await
            .unwrap();
        let revoke_entered = tokio::time::timeout(Duration::from_secs(3), async {
            while !authority.test_revoke_contended() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .is_ok();
        let mut batches = 0;
        if subscribed && revoke_entered {
            for batch in 1..=17 {
                for _ in 0..16 {
                    peer.write_all(&super::super::codec::encode_frame(&event("owner-b")).unwrap())
                        .await
                        .unwrap();
                }
                let handled = tokio::time::timeout(Duration::from_secs(2), async {
                    while probe.processed.load(Ordering::Acquire) < batch * 16 {
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .is_ok();
                if !handled {
                    break;
                }
                batches = batch;
            }
        }
        let progressed = !*b_validity.borrow();
        let mut end_marker = false;
        if batches == 17 {
            peer.write_all(&super::super::codec::encode_frame(&event("owner-c")).unwrap())
                .await
                .unwrap();
            end_marker = tokio::time::timeout(Duration::from_secs(2), c_validity.changed())
                .await
                .is_ok()
                && !*c_validity.borrow();
        }
        let no_lag = !probe.lagged.load(Ordering::Acquire);
        let alive = !forward.is_finished();
        let gate_before_release = release_gate_probe.test_gate_held();
        reader.execute_batch("ROLLBACK").unwrap();
        let write_result = write.await;
        adapter.begin_shutdown();
        drop(peer);
        let forward_outcome = tokio::time::timeout(Duration::from_secs(3), &mut forward).await;
        let forward_joined = matches!(&forward_outcome, Ok(Ok(())));
        let observed_after_abort = if forward_outcome.is_err() {
            forward.abort();
            tokio::time::timeout(Duration::from_secs(3), &mut forward)
                .await
                .is_ok()
        } else {
            true
        };
        let old_fenced = release_gate_probe.test_owner_fenced_nonblocking();
        assert!(subscribed, "forwarder did not subscribe");
        assert!(
            revoke_entered,
            "A did not contend on the original authority gate"
        );
        assert!(
            gate_before_release,
            "original gate was not held at reader release"
        );
        assert!(
            matches!(write_result, Ok(Ok(_))),
            "writer must join and commit normally"
        );
        assert_eq!(old_fenced, Ok(true), "A old permit must be owner-fenced after transition; errors identify a busy or poisoned gate");
        assert!(
            observed_after_abort,
            "forwarder did not exit within the bounded observation after abort"
        );
        assert!(
            forward_joined,
            "forwarder did not finish normally after cleanup"
        );
        assert_eq!(
            batches, 17,
            "not all 272 B events completed while A COMMIT was held"
        );
        assert!(progressed, "B event stalled behind A's COMMIT");
        assert!(
            end_marker,
            "end marker after 272 events did not reach forwarder"
        );
        assert!(no_lag, "forwarder received Lagged");
        assert!(alive, "forwarder exited before the end marker");
    }
}

#[cfg(test)]
mod b1_connection_cleanup_transition_tests {
    use super::*;
    use std::collections::VecDeque;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::time::{timeout, Duration};

    struct OneConnector(std::sync::Mutex<Option<super::super::transport::BoxIo>>);
    impl Connector for OneConnector {
        fn connect_endpoint(
            &self,
        ) -> Pin<
            Box<
                dyn std::future::Future<
                        Output = Result<
                            (
                                super::super::transport::BoxIo,
                                super::super::transport::DesktopEndpoint,
                            ),
                            ProtocolError,
                        >,
                    > + Send
                    + '_,
            >,
        > {
            Box::pin(async move {
                let io = self
                    .0
                    .lock()
                    .unwrap()
                    .take()
                    .ok_or_else(|| ProtocolError::Disconnected("fixture exhausted".into()))?;
                Ok((
                    io,
                    super::super::transport::DesktopEndpoint {
                        platform: "windows".into(),
                        path: "fixture".into(),
                        build: Some("26.1013.3656.0".into()),
                    },
                ))
            })
        }
    }
    struct Peer {
        io: tokio::io::DuplexStream,
        decoder: super::super::codec::FrameDecoder,
        frames: VecDeque<Value>,
    }
    impl Peer {
        async fn receive(&mut self) -> Result<Value, String> {
            loop {
                if let Some(v) = self.frames.pop_front() {
                    return Ok(v);
                }
                let mut buf = [0u8; 16384];
                let n = self.io.read(&mut buf).await.map_err(|e| e.to_string())?;
                if n == 0 {
                    return Err("EOF".into());
                }
                self.frames
                    .extend(self.decoder.push(&buf[..n]).map_err(|e| format!("{e:?}"))?);
            }
        }
        async fn send(&mut self, v: Value) -> Result<(), String> {
            self.io
                .write_all(&super::super::codec::encode_frame(&v).map_err(|e| format!("{e:?}"))?)
                .await
                .map_err(|e| e.to_string())
        }
    }
    #[cfg(all(windows, feature = "codex-ordinary-native"))]
    async fn stop239_resume_clear_fixture() -> (DesktopIpcAdapter, ThreadKey, Peer) {
        let (io, remote) = tokio::io::duplex(65536);
        let mut profile = super::super::profile::profile_for("windows", "26.1013.3656.0").unwrap();
        // Deliberately test read-only text capability with a positive Stop profile.
        // This does not register any real Windows build capability.
        profile.capabilities.interrupt = true;
        let a = DesktopIpcAdapter::new(
            Arc::new(OneConnector(std::sync::Mutex::new(None))),
            profile.clone(),
        );
        let conn = super::super::connection::spawn_with_tuning_and_close_sync(
            Box::new(io),
            profile,
            1,
            Default::default(),
            Arc::default(),
            Some(a.inner.final_gate_sync.clone()),
        );
        a.inner.epoch.store(1, Ordering::SeqCst);
        *a.inner.conn.lock().await = Some(conn.clone());
        let key = ThreadKey {
            host_id: "local".into(),
            thread_id: "resume-fixture".into(),
        };
        let owner = a
            .inner
            .owners
            .lock()
            .await
            .bind(key.clone(), "owner".into(), 1);
        let mut mirror = ThreadMirror::new(key.clone());
        mirror
            .apply(
                &owner,
                &json!({"type":"snapshot","revision":1,
            "conversationState":{"turns":[],"requests":[],"threadRuntimeStatus":{"type":"idle"},
                "turnHistory":{"kind":"canonical","history":{"isComplete":true,
                    "entitiesByKey":{"turn:target":{"turnId":"stop-target","status":"completed","items":[]}},
                    "islands":[{"entries":[{"key":"turn:target","value":"turn:target"}]}]}}}}),
            )
            .unwrap();
        let operations = super::super::capability::EffectiveOperations::default();
        let mut facts = InteractionFacts::from_projection(
            &mirror.project(a.current_caps()),
            operations.clone(),
            operations,
            false,
        );
        facts.stop_frame = Some((owner.epoch, owner.generation, 1));
        facts.stop_latest_terminal = mirror
            .raw_state()
            .and_then(|raw| {
                super::super::history_view::HistoryView::new(raw).stop_latest_unique_terminal()
            })
            .map(str::to_owned);
        a.inner.mirrors.lock().await.insert(key.clone(), mirror);
        a.inner
            .interaction_facts
            .lock()
            .unwrap()
            .insert(key.clone(), facts);
        let mut peer = Peer {
            io: remote,
            decoder: super::super::codec::FrameDecoder::new(),
            frames: VecDeque::new(),
        };
        let init = timeout(Duration::from_secs(3), peer.receive())
            .await
            .unwrap()
            .unwrap();
        peer.send(
            json!({"type":"response","requestId":init["requestId"],"resultType":"success",
            "method":"initialize","handledByClientId":"owner","result":{"clientId":"owner"}}),
        )
        .await
        .unwrap();
        timeout(Duration::from_secs(3), async {
            while conn.initialized_client().is_none() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        a.disable_text_send_for_stop239_test().await;
        (a, key, peer)
    }

    #[cfg(all(windows, feature = "codex-ordinary-native"))]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn stop239_resume_clear_is_not_text_send_and_rejects_stop_first() {
        let (a, key, _peer) = stop239_resume_clear_fixture().await;
        let generation = a.capture_write_generation();
        let policy = a.static_gate_version();
        // Red against old generic clear policy: exact Idle/Clear yet text Send disabled.
        assert!(a
            .capture_live_clear_expectation(&key, generation, policy)
            .await
            .is_none());
        let expected = a
            .capture_stop_resume_clear_expectation(&key, "stop-target", generation, policy)
            .await
            .expect("Stop-specific clear remains available");
        // A published in-progress turn contradicting Idle must not clear the hold.
        {
            let _order = a.inner.final_gate_sync.lock().await;
            a.inner
                .interaction_facts
                .lock()
                .unwrap()
                .get_mut(&key)
                .unwrap()
                .active_turn_id = Some("other-turn".into());
        }
        assert!(a
            .capture_stop_resume_clear_expectation(&key, "stop-target", generation, policy)
            .await
            .is_none());
        {
            let _order = a.inner.final_gate_sync.lock().await;
            a.inner
                .interaction_facts
                .lock()
                .unwrap()
                .get_mut(&key)
                .unwrap()
                .active_turn_id = None;
        }
        assert!(a.begin_remote_stop().is_some());
        let result = tokio::task::spawn_blocking(move || {
            a.with_stop_resume_commit_gate(&key, expected, || panic!("stopping first: zero commit"))
        })
        .await
        .unwrap();
        assert_eq!(result, Err::<(), _>(LiveCommitCheck::Unconfirmed));
    }

    #[cfg(all(windows, feature = "codex-ordinary-native"))]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn stop239_resume_clear_accepts_historical_failed_not_live_error() {
        let (a, key, _peer) = stop239_resume_clear_fixture().await;
        for (revision, raw_runtime, tail_status, tail_id, newer, allowed) in [
            (2, "idle", "completed", "stop-target", false, true),
            (3, "idle", "inProgress", "stop-target", false, false),
            (4, "systemError", "completed", "stop-target", false, false),
            (5, "unknown", "completed", "stop-target", false, false),
            (6, "idle", "completed", "stop-target", true, false),
            (7, "idle", "completed", "different-target", false, false),
        ] {
            {
                let _order = a.inner.final_gate_sync.lock().await;
                let owner = a.inner.owners.lock().await.current(&key).unwrap();
                let mut mirrors = a.inner.mirrors.lock().await;
                let mirror = mirrors.get_mut(&key).unwrap();
                let mut snapshot = json!({
                    "type":"snapshot","revision":revision,
                    "conversationState":{
                        "turns":[], "requests":[],
                        "threadRuntimeStatus":{"type":raw_runtime},
                        "turnHistory":{"kind":"canonical","history":{
                            "isComplete":true,
                            "entitiesByKey":{
                                "turn:old":{"turnId":"historical-failed","status":"failed","items":[]},
                                "turn:tail":{"turnId":tail_id,"status":tail_status,"items":[]}
                            },
                            "islands":[{"entries":[
                                {"key":"turn:old","value":"turn:old"},
                                {"key":"turn:tail","value":"turn:tail"}
                            ]}]
                        }}
                    }
                });
                if newer {
                    let history = snapshot
                        .pointer_mut("/conversationState/turnHistory/history")
                        .unwrap();
                    history["entitiesByKey"]["turn:newer"] =
                        json!({"turnId":"newer-completed","status":"completed","items":[]});
                    history["islands"][0]["entries"]
                        .as_array_mut()
                        .unwrap()
                        .push(json!({"key":"turn:newer","value":"turn:newer"}));
                }
                mirror.apply(&owner, &snapshot).unwrap();
                let projection = mirror.project(a.current_caps());
                if allowed {
                    // This must be produced by actual mirror aggregation, not
                    // an injected contradictory runtime_status test field.
                    assert_eq!(projection.runtime_status, "failed");
                    assert!(mirror.active_turn_id().is_none());
                }
                let operations = super::super::capability::EffectiveOperations::default();
                let mut facts = InteractionFacts::from_projection(
                    &projection,
                    operations.clone(),
                    operations,
                    false,
                );
                facts.active_turn_id = mirror.active_turn_id();
                facts.stop_frame = Some((owner.epoch, owner.generation, revision));
                facts.stop_latest_terminal = mirror
                    .raw_state()
                    .and_then(|raw| {
                        super::super::history_view::HistoryView::new(raw)
                            .stop_latest_unique_terminal()
                    })
                    .map(str::to_owned);
                a.inner
                    .interaction_facts
                    .lock()
                    .unwrap()
                    .insert(key.clone(), facts);
            }
            let clear = a
                .capture_stop_resume_clear_expectation(
                    &key,
                    "stop-target",
                    a.capture_write_generation(),
                    a.static_gate_version(),
                )
                .await;
            assert_eq!(clear.is_some(), allowed, "{raw_runtime}/{tail_status}");
            if let Some(clear) = clear {
                let a = a.clone();
                let key = key.clone();
                assert_eq!(
                    tokio::task::spawn_blocking(move || a.with_stop_resume_commit_gate(
                        &key,
                        clear,
                        || 7
                    ))
                    .await
                    .unwrap(),
                    Ok(7)
                );
            }
        }
    }

    #[cfg(all(windows, feature = "codex-ordinary-native"))]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn stop239_resume_sql_commit_wins_before_coordinated_stop() {
        let (a, key, _peer) = stop239_resume_clear_fixture().await;
        let expected = a
            .capture_stop_resume_clear_expectation(
                &key,
                "stop-target",
                a.capture_write_generation(),
                a.static_gate_version(),
            )
            .await
            .unwrap();
        let (inside_tx, mut inside_rx) = tokio::sync::mpsc::channel(1);
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let release_rx = std::sync::Mutex::new(Some(release_rx));
        a.set_stop239_resume_commit_gate_hook_for_test(Some(Arc::new(move || {
            let _ = inside_tx.try_send(());
            release_rx
                .lock()
                .unwrap()
                .take()
                .unwrap()
                .recv_timeout(Duration::from_secs(5))
                .unwrap();
        })));
        let committed = Arc::new(AtomicBool::new(false));
        let db = Arc::new(std::sync::Mutex::new(
            rusqlite::Connection::open_in_memory().unwrap(),
        ));
        db.lock()
            .unwrap()
            .execute_batch("CREATE TABLE accepted (x INTEGER)")
            .unwrap();
        let writer = {
            let a = a.clone();
            let committed = committed.clone();
            let db = db.clone();
            tokio::task::spawn_blocking(move || {
                let mut db = db.lock().unwrap();
                let tx = db.transaction().unwrap();
                tx.execute("INSERT INTO accepted VALUES(1)", []).unwrap();
                a.with_stop_resume_commit_gate(&key, expected, || {
                    tx.commit().unwrap();
                    committed.store(true, Ordering::SeqCst);
                })
            })
        };
        timeout(Duration::from_secs(3), inside_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let (attempted_tx, attempted_rx) = tokio::sync::oneshot::channel();
        let mut stopper = {
            let a = a.clone();
            let committed = committed.clone();
            tokio::task::spawn_blocking(move || {
                let _ = attempted_tx.send(());
                let stop = a.begin_remote_stop();
                (stop, committed.load(Ordering::SeqCst))
            })
        };
        attempted_rx.await.unwrap();
        let early = timeout(Duration::from_millis(100), &mut stopper).await;
        // Always release the fixture even on old-code failures, avoiding deadlock.
        release_tx.send(()).unwrap();
        let result = writer.await.unwrap();
        let stop_was_blocked = early.is_err();
        let stop_result = match early {
            Ok(joined) => joined.unwrap(),
            Err(_) => stopper.await.unwrap(),
        };
        assert!(
            stop_was_blocked,
            "coordinated stop must serialize with actual SQL commit"
        );
        assert_eq!(result, Ok(()));
        assert!(stop_result.0.is_some() && stop_result.1);
        assert_eq!(
            db.lock()
                .unwrap()
                .query_row("SELECT count(*) FROM accepted", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
        a.set_stop239_resume_commit_gate_hook_for_test(None);
    }

    /// Real connection writer + in-memory duplex peer: mutate auth, target or
    /// policy while a frame is parked at the writer gate, after initial route
    /// validation. The setup uses synthetic shipped capability strictly in tests.
    #[cfg(all(windows, feature = "codex-ordinary-native"))]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn stop239_claimed_writer_rechecks_at_first_poll() {
        use super::super::types::Delivery;
        use crate::database::dao::codex_windows_stop_attempt::{EvidenceRoute, WriteBoundary};
        for change in [
            "none", "device", "turn", "policy", "closed", "stopping", "deadline",
        ] {
            let (io, remote) = tokio::io::duplex(65536);
            let mut profile =
                super::super::profile::profile_for("windows", "26.1013.3656.0").unwrap();
            profile.capabilities.interrupt = true; // test-only, no production profile mutation
            let a = DesktopIpcAdapter::new(
                Arc::new(OneConnector(std::sync::Mutex::new(None))),
                profile.clone(),
            );
            let conn = super::super::connection::spawn_with_tuning_and_close_sync(
                Box::new(io),
                profile,
                1,
                Default::default(),
                Arc::default(),
                Some(a.inner.final_gate_sync.clone()),
            );
            a.inner.epoch.store(1, Ordering::SeqCst);
            *a.inner.conn.lock().await = Some(conn.clone());
            let key = ThreadKey {
                host_id: "local".into(),
                thread_id: "fixture-thread".into(),
            };
            let owner = a
                .inner
                .owners
                .lock()
                .await
                .bind(key.clone(), "owner".into(), 1);
            let mut mirror = ThreadMirror::new(key.clone());
            mirror.apply(&owner, &json!({"type":"snapshot","revision":1,
                "conversationState":{"turns":[],"requests":[],"threadRuntimeStatus":{"type":"active"}}})).unwrap();
            let operations = super::super::capability::EffectiveOperations::default();
            let mut facts = InteractionFacts::from_projection(
                &mirror.project(a.current_caps()),
                operations.clone(),
                operations,
                false,
            );
            facts.active_turn_id = Some("original-turn".into());
            facts.stop_frame = Some((owner.epoch, owner.generation, 1));
            a.inner.mirrors.lock().await.insert(key.clone(), mirror);
            a.inner
                .interaction_facts
                .lock()
                .unwrap()
                .insert(key.clone(), facts);
            let mut peer = Peer {
                io: remote,
                decoder: super::super::codec::FrameDecoder::new(),
                frames: VecDeque::new(),
            };
            let init = timeout(Duration::from_secs(3), peer.receive())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(init["method"], "initialize");
            peer.send(
                json!({"type":"response","requestId":init["requestId"],"resultType":"success",
                "method":"initialize","handledByClientId":"owner","result":{"clientId":"owner"}}),
            )
            .await
            .unwrap();
            timeout(Duration::from_secs(3), async {
                while conn.initialized_client().is_none() {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            let snap = a.stop_ipc_facts(&key).unwrap();
            let route = EvidenceRoute::Ipc {
                connection_epoch: snap.connection_epoch,
                owner_epoch: snap.owner_epoch,
                owner_generation: snap.owner_generation,
                write_generation: snap.write_generation,
                policy_version: snap.policy_version,
            };
            assert!(snap.matches_claimed_stop(&route, "original-turn"));
            let auth = Arc::new(AtomicBool::new(true));
            let auth_gate = auth.clone();
            let gate: StopWriteDeviceGate = Arc::new(move |poll| {
                if auth_gate.load(Ordering::SeqCst) {
                    poll()
                } else {
                    std::task::Poll::Ready(Err("device_revoked".into()))
                }
            });
            let boundary = Arc::new(WriteBoundary::default());
            let pending = Arc::new(tokio::sync::Notify::new());
            conn.set_write_right_gate(Some(pending.clone()));
            let deadline = std::time::Instant::now()
                + Duration::from_millis(if change == "deadline" { 400 } else { 3000 });
            let task = {
                let a = a.clone();
                let key = key.clone();
                let boundary = boundary.clone();
                tokio::spawn(async move {
                    a.interrupt_windows_stop_claimed(
                        &key,
                        "original-turn",
                        route,
                        deadline,
                        boundary,
                        gate,
                    )
                    .await
                })
            };
            timeout(Duration::from_secs(3), async {
                while !conn.write_right_gate_reached() {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            match change {
                "device" => auth.store(false, Ordering::SeqCst),
                "turn" => {
                    let _gate = a.inner.final_gate_sync.lock().await;
                    a.inner
                        .interaction_facts
                        .lock()
                        .unwrap()
                        .get_mut(&key)
                        .unwrap()
                        .active_turn_id = Some("new-turn".into());
                }
                "policy" => {
                    let _gate = a.inner.final_gate_sync.lock().await;
                    a.inner.static_gate_version.fetch_add(1, Ordering::SeqCst);
                }
                "closed" => {
                    a.revoke_remote_writes_synced().await;
                }
                "stopping" => {
                    assert!(a.begin_remote_stop().is_some());
                }
                "deadline" => {
                    tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await
                }
                _ => {}
            }
            pending.notify_one();
            if change == "none" {
                let frame = timeout(Duration::from_secs(3), peer.receive())
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(frame["method"], "thread-follower-interrupt-turn");
                assert_eq!(frame["params"]["expectedTurnId"], "original-turn");
                peer.send(json!({"type":"response","requestId":frame["requestId"],"resultType":"success",
                    "method":"thread-follower-interrupt-turn","handledByClientId":"owner","result":{"ok":true}})).await.unwrap();
                let outcome = timeout(Duration::from_secs(3), task)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(outcome.delivery, Delivery::Accepted);
                assert!(boundary
                    .try_enter(std::time::Instant::now() + Duration::from_secs(1))
                    .is_none());
            } else {
                let outcome = timeout(Duration::from_secs(3), task)
                    .await
                    .unwrap()
                    .unwrap();
                assert_ne!(outcome.delivery, Delivery::Accepted, "{change}");
                assert!(
                    timeout(Duration::from_millis(100), peer.receive())
                        .await
                        .is_err(),
                    "{change}"
                );
                // No actual writer boundary was entered; the synthetic test boundary remains unused.
                assert!(
                    boundary
                        .try_enter(std::time::Instant::now() + Duration::from_secs(1))
                        .is_some(),
                    "{change}"
                );
            }
            a.begin_shutdown();
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn b1_late_connection_cleanup_preserves_fresh_current_lease_mirror() {
        let (client, server) = tokio::io::duplex(65536);
        let adapter = DesktopIpcAdapter::new(
            Arc::new(OneConnector(std::sync::Mutex::new(Some(Box::new(client))))),
            ProtocolProfile::closed(),
        );
        adapter.inner.epoch.store(1, Ordering::SeqCst);
        let old_key = ThreadKey {
            host_id: "local".into(),
            thread_id: "old".into(),
        };
        let fresh_key = ThreadKey {
            host_id: "local".into(),
            thread_id: "new".into(),
        };
        let old_lease =
            adapter
                .inner
                .owners
                .lock()
                .await
                .bind(old_key.clone(), "old-owner".into(), 1);
        let mut old_mirror = ThreadMirror::new(old_key.clone());
        old_mirror
            .apply(
                &old_lease,
                &json!({"type":"snapshot","revision":1,"conversationState":{}}),
            )
            .unwrap();
        {
            let mut mirrors = adapter.inner.mirrors.lock().await;
            mirrors.insert(old_key.clone(), old_mirror);
            mirrors.insert(fresh_key.clone(), ThreadMirror::new(fresh_key.clone()));
        }
        adapter
            .inner
            .followings
            .lock()
            .await
            .follow(fresh_key.clone());
        let (reached_tx, reached_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        *adapter.inner.cleanup_gate.lock().unwrap() = Some((reached_tx, release_rx));
        let bootstrap_adapter = adapter.clone();
        let mut bootstrap =
            tokio::spawn(async move { bootstrap_adapter.ensure_connection().await });
        let mut peer = Peer {
            io: server,
            decoder: super::super::codec::FrameDecoder::new(),
            frames: VecDeque::new(),
        };
        let a = adapter.clone();
        let k = fresh_key.clone();
        let mut recovery = None;
        let exercise = timeout(Duration::from_secs(8), async {
            reached_rx.await.map_err(|e| e.to_string())?;
            let init = peer.receive().await?;
            if init["method"] != "initialize" { return Err("missing initialize".into()); }
            peer.send(json!({"type":"response","requestId":init["requestId"],"resultType":"success","method":"initialize","handledByClientId":"fixture-client","result":{"clientId":"fixture-client"}})).await?;
            let recovery_adapter = a.clone();
            recovery = Some(tokio::spawn(async move { recovery_loop(&recovery_adapter).await }));
            while !a.inner.transition_test_probe.subscribed.load(Ordering::Acquire) { tokio::task::yield_now().await; }
            let disc = peer.receive().await?;
            if disc["method"] != "thread-owner-discovery" { return Err(format!("unexpected discovery: {disc}")); }
            peer.send(json!({"type":"response","requestId":disc["requestId"],"resultType":"success","method":"thread-owner-discovery","handledByClientId":"new-owner","result":{"supportsUntrustedAppInput":true}})).await?;
            let following = peer.receive().await?;
            if following["method"] != "thread-stream-following-changed" { return Err(format!("unexpected following: {following}")); }
            peer.send(json!({"type":"broadcast","method":"thread-stream-state-changed","version":11,"sourceClientId":"new-owner","params":{"conversationId":k.thread_id,"hostId":"local","change":{"type":"snapshot","revision":42,"conversationState":{"turns":[],"requests":[],"threadRuntimeStatus":{"type":"active"}}}}})).await?;
            loop {
                let mirrors = a.inner.mirrors.lock().await;
                if mirrors.get(&k).is_some_and(|m| !m.is_stale() && m.revision() == Some(42) && m.lease().is_some_and(|l| l.epoch == 2 && l.client_id == "new-owner")) { break; }
                drop(mirrors);
                tokio::task::yield_now().await;
            }
            let recovery_handle = recovery.as_mut().ok_or("missing recovery task")?;
            let joined = timeout(Duration::from_secs(5), recovery_handle).await;
            // JoinHandle 只要返回就已消费；先取走句柄再处理 JoinError/None。
            if joined.is_ok() { recovery.take(); }
            let recovered = joined.map_err(|_| "recovery timeout")?.map_err(|e| e.to_string())?;
            if recovered.is_none() { return Err("recovery returned None".into()); }
            Ok::<_, String>(())
        }).await;
        let old_before = {
            let mirrors = adapter.inner.mirrors.lock().await;
            mirrors.get(&old_key).is_some_and(|m| {
                !m.is_stale() && m.revision() == Some(1) && m.lease() == Some(&old_lease)
            })
        };
        let _ = release_tx.send(());
        let bootstrap_result = timeout(Duration::from_secs(5), &mut bootstrap).await;
        if bootstrap_result.is_err() {
            bootstrap.abort();
            let _ = timeout(Duration::from_secs(1), &mut bootstrap).await;
        }
        let current_lease = adapter.inner.owners.lock().await.current(&fresh_key);
        let (old_stale, new_fresh) = {
            let mirrors = adapter.inner.mirrors.lock().await;
            (
                mirrors.get(&old_key).is_some_and(|m| {
                    m.is_stale() && m.revision() == Some(1) && m.lease() == Some(&old_lease)
                }),
                mirrors.get(&fresh_key).is_some_and(|m| {
                    !m.is_stale()
                        && m.revision() == Some(42)
                        && m.lease().is_some_and(|l| {
                            l.epoch == 2
                                && l.client_id == "new-owner"
                                && Some(l) == current_lease.as_ref()
                        })
                }),
            )
        };
        adapter.begin_shutdown();
        drop(peer);
        let recovery_result = match recovery {
            Some(mut task) => {
                let result = timeout(Duration::from_secs(5), &mut task).await;
                if result.is_err() {
                    task.abort();
                    let _ = timeout(Duration::from_secs(1), &mut task).await;
                }
                Some(result)
            }
            None => None,
        };
        assert!(
            matches!(bootstrap_result, Ok(Ok(Ok(_)))),
            "bootstrap did not exit successfully"
        );
        assert!(
            matches!(exercise, Ok(Ok(()))),
            "real recovery path did not reach a fresh snapshot: {exercise:?}"
        );
        assert!(
            recovery_result.is_none(),
            "recovery required cleanup rather than completing before cleanup"
        );
        assert!(
            old_before,
            "old epoch mirror must be fresh with its original lease and revision before cleanup"
        );
        assert!(
            old_stale,
            "old epoch mirror must become stale while retaining its original lease and revision"
        );
        assert!(
            new_fresh,
            "late cleanup must not stale the fresh current epoch mirror"
        );
    }
}

#[cfg(test)]
mod b1_a22_contract_tests {
    //! A2.2（B1 §10 T8）：五个缺失合同用例。
    //!
    //! 夹具纪律：真实共享 Store（`StoreInteractionHints` + 隔离 SQLite，
    //! journal_mode=DELETE）+ 可控真实 DB 锁（`std::sync::Mutex` guard），
    //! 不用假 Store 冒充；每用例独立隔离库与 adapter；用例内使用的
    //! per-adapter 测试缝（gate/override/pause source）结束显式复位。
    //! 「后台装载」在当前实现中不存在独立后台任务（`ensure_interaction_hints`
    //! 内联 await），用例 5 以「逐出 cache 后的再装载」作为当前实现下唯一
    //! 可再现的「晚于新观察的装载」测试缝（详见该用例注释）。

    use super::super::async_question::{InteractionHint, InteractionHintStore, InteractionState};
    use super::*;
    use crate::remote::codex_evidence::StoreInteractionHints;
    use crate::remote::pairing::DeviceStore;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    fn a22_key(thread_id: &str) -> ThreadKey {
        ThreadKey {
            host_id: "local".into(),
            thread_id: thread_id.into(),
        }
    }

    /// 隔离真实 SQLite（journal_mode=DELETE）+ schema/migration。
    fn a22_isolated_db() -> (
        tempfile::TempDir,
        Arc<std::sync::Mutex<rusqlite::Connection>>,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a22-isolated.sqlite");
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch("PRAGMA journal_mode=DELETE").unwrap();
        let _ = crate::database::schema::init(&conn);
        crate::database::migration::migrate(&conn).unwrap();
        (dir, Arc::new(std::sync::Mutex::new(conn)))
    }

    /// 带一道题的镜像（answered=true 时正式答复信封在场 → Answered）。
    fn a22_question_mirror(key: &ThreadKey, answered: bool) -> ThreadMirror {
        let lease = super::super::types::OwnerLease {
            key: key.clone(),
            client_id: "owner".into(),
            epoch: 1,
            generation: 1,
        };
        let mut mirror = ThreadMirror::new(key.clone());
        mirror.bind_hint_authority(super::super::hint_commit::HintLeaseAuthority::new(
            lease.clone(),
        ));
        let envelope = super::super::async_question::compose_async_answer("call-1", 0, "Q", "A");
        let mut entities = serde_json::Map::new();
        entities.insert(
            "q".into(),
            serde_json::json!({"turnId":"q","status":"completed","items":[
                {"type":"agentMessage","id":"call-1","questions":[{"title":"Q"}]}
            ]}),
        );
        let mut island = vec![serde_json::json!({"value":"q"})];
        if answered {
            entities.insert(
                "a".into(),
                serde_json::json!({"turnId":"a","status":"completed","items":[
                    {"type":"userMessage","id":"answer-1","content":[{"type":"text","text":envelope}]}
                ]}),
            );
            island.push(serde_json::json!({"value":"a"}));
        }
        let state = serde_json::json!({"turnHistory":{"history":{"isComplete":true,
            "entitiesByKey": serde_json::Value::Object(entities),
            "islands":[{"entries": island}]}}});
        mirror
            .apply(
                &lease,
                &serde_json::json!({"type":"snapshot","revision":1,"conversationState":state}),
            )
            .unwrap();
        mirror
    }

    fn a22_preload_hint(store: &StoreInteractionHints, thread_id: &str, fact: &str) {
        store.upsert(
            &InteractionHint {
                thread_id: thread_id.into(),
                source_turn_id: "q".into(),
                source_item_id: "call-1".into(),
                question_index: 0,
                last_fact: fact.into(),
                witness: None,
                evidence_state: None,
            },
            1,
        );
    }

    /// T8 合同 1：持真实共享 DB 锁期间，经直接发布入口投递 >256 条合法状态帧 +
    /// 尾标记，同一订阅者必须全部到达、无 Lagged，投影不被 hints 落库等待拖住。
    ///
    /// 当前实现 `publish_projection` 在广播发送**之前** await
    /// `persist_authorized_hints`（调用方写穿）——首帧带待写事实 → 落库阻塞在
    /// 被占用的 DeviceStore 连接锁上 → 广播停滞。预期 RED。
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[expect(clippy::await_holding_lock)]
    async fn b1_slow_store_does_not_drop_broadcasts() {
        let (_dir, conn) = a22_isolated_db();
        let store = Arc::new(StoreInteractionHints::new(DeviceStore::Owned(conn.clone())));
        let adapter = DesktopIpcAdapter::new(
            Arc::new(super::publish_protocol_tests::NoopConnector),
            ProtocolProfile::closed(),
        );
        adapter.set_interaction_hint_store(Some(store.clone()));
        let key = a22_key("a22-slow-store");
        adapter
            .inner
            .mirrors
            .lock()
            .await
            .insert(key.clone(), a22_question_mirror(&key, false));
        let marker_key = a22_key("a22-slow-store-marker");
        adapter
            .inner
            .mirrors
            .lock()
            .await
            .insert(marker_key.clone(), ThreadMirror::new(marker_key.clone()));
        // 占锁前热装载两个线程（cache 命中，消除冷加载干扰；首帧观察仍有待写事实）。
        adapter.ensure_interaction_hints(&key).await;
        adapter.ensure_interaction_hints(&marker_key).await;

        let mut rx = adapter.subscribe();
        let burst_seen = Arc::new(AtomicUsize::new(0));
        let marker_seen = Arc::new(AtomicBool::new(false));
        let lagged_seen = Arc::new(AtomicBool::new(false));
        let drain_thread = marker_key.thread_id.clone();
        let d_burst = burst_seen.clone();
        let d_marker = marker_seen.clone();
        let d_lagged = lagged_seen.clone();
        let drain = tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(p) => {
                        if p.thread_id == drain_thread {
                            d_marker.store(true, Ordering::Release);
                        } else {
                            d_burst.fetch_add(1, Ordering::AcqRel);
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        d_lagged.store(true, Ordering::Release);
                    }
                    Err(_) => break,
                }
            }
        });

        // 持有真实共享 DB 锁（std::sync::Mutex guard）期间投递 300 帧发布 + 尾标记。
        // 保持落库受阻，直到记录广播和尾标记的接收结果。
        let guard = conn.lock().unwrap();
        let publisher = adapter.clone();
        let burst_key = key.clone();
        let mkey = marker_key.clone();
        let burst = tokio::spawn(async move {
            for _ in 0..300 {
                publish_projection(&publisher, &burst_key).await;
                tokio::task::yield_now().await;
            }
            publish_projection(&publisher, &mkey).await;
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline
            && !(marker_seen.load(Ordering::Acquire) && burst_seen.load(Ordering::Acquire) >= 300)
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let received = burst_seen.load(Ordering::Acquire);
        let marker = marker_seen.load(Ordering::Acquire);
        let lagged = lagged_seen.load(Ordering::Acquire);
        drop(guard);
        // 放锁后让写穿收敛（RED 下阻塞的落库在此完成），避免残留任务跨用例。
        let _ = tokio::time::timeout(Duration::from_secs(10), burst).await;
        drain.abort();
        eprintln!(
            "slow-store: received={received}/300 marker={marker} lagged={lagged} (锁持有窗口内)"
        );
        assert_eq!(
            received, 300,
            "持真实 DB 锁期间广播必须全部到达（当前实现 hints 落库在调用方写穿，发布路径被落库等待拖住）"
        );
        assert!(marker, "尾标记必须在 300 帧全部到达后可见");
        assert!(!lagged, "订阅者不得 Lagged 丢帧");
    }

    /// T8 合同 2：同一真实共享 Store 的 DB 锁被占用时，热（已装载）与冷（未装载）
    /// 两条 `projection(&key)` 都必须在 1s 内完成；未装载的如实 Unknown/Loading
    /// 语义，不得悬挂。
    ///
    /// 当前实现：热线程在 `projection()` 尾部 await 写穿落库、冷线程在
    /// `ensure_interaction_hints` 内联 await 冷加载，两条都会被占用的 DB 锁拖死。
    /// 预期 RED。
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[expect(clippy::await_holding_lock)]
    async fn b1_projection_never_waits_for_hint_db_lock() {
        let (_dir, conn) = a22_isolated_db();
        let store = Arc::new(StoreInteractionHints::new(DeviceStore::Owned(conn.clone())));
        let adapter = DesktopIpcAdapter::new(
            Arc::new(super::publish_protocol_tests::NoopConnector),
            ProtocolProfile::closed(),
        );
        adapter.set_interaction_hint_store(Some(store.clone()));
        let hot = a22_key("a22-lock-hot");
        adapter
            .inner
            .mirrors
            .lock()
            .await
            .insert(hot.clone(), a22_question_mirror(&hot, false));
        let cold = a22_key("a22-lock-cold");
        adapter
            .inner
            .mirrors
            .lock()
            .await
            .insert(cold.clone(), a22_question_mirror(&cold, false));
        // 热线程占锁前装载；冷线程保持未装载。
        adapter.ensure_interaction_hints(&hot).await;

        // 让热、冷线程的 projection 都在 hints 数据库锁被占用时完成。
        let guard = conn.lock().unwrap();
        let hot_done = tokio::time::timeout(Duration::from_secs(1), adapter.projection(&hot)).await;
        let cold_done =
            tokio::time::timeout(Duration::from_secs(1), adapter.projection(&cold)).await;
        drop(guard);
        assert!(
            hot_done.is_ok(),
            "已装载热线程的 projection 不得等 hints 落库锁（1s 超时；当前实现在 projection 尾部 await 写穿落库）"
        );
        assert!(
            cold_done.is_ok(),
            "未装载冷线程的 projection 不得等 hints 冷加载（1s 超时）；未装载须如实 Unknown/Loading，不得悬挂"
        );
    }

    /// T8 合同 3：先建立已缓存自适应允许（兼容审批决策词 + 写资格），再关闭自动
    /// 适配开关；关闭后写资格即时撤销（下一投影不再授予），且无需等落库。
    #[tokio::test]
    async fn b1_auto_adapt_off_revokes_cached_allowance() {
        let adapter = DesktopIpcAdapter::new(
            Arc::new(super::publish_protocol_tests::NoopConnector),
            ProtocolProfile::unverified("macos", "unknown-a"),
        );
        adapter.set_probe_key_override(Some("macos|unknown-a|cli-a|1".into()));
        adapter.set_schema_probe_override(Some(SchemaProbeOutcome::Known(SchemaEvidence {
            fingerprint: "schema-a".into(),
            command_decisions: vec!["accept".into(), "cancel".into()],
            file_decisions: vec![],
        })));
        adapter.ensure_schema_evidence().await;
        assert!(
            !adapter.approval_policy().is_empty(),
            "前置：自适应允许（兼容审批决策词）已缓存"
        );
        assert!(
            adapter.send_gate_static().is_ok(),
            "前置：未知 build 兼容档写资格在场（自动适配开）"
        );
        let key = a22_key("a22-adapt");
        adapter
            .inner
            .mirrors
            .lock()
            .await
            .insert(key.clone(), ThreadMirror::new(key.clone()));

        // 关闭开关：同一活值门 + 通知主体（生产 toggle 的 notify 主体），不等落库。
        adapter.set_auto_adapt_gate(Some(Arc::new(|| false)));
        let started = Instant::now();
        adapter.clone().run_auto_adapt_notify(false).await;
        assert!(
            adapter.approval_policy().is_empty(),
            "关闭后兼容审批允许即时撤销（活值门，无需等落库）"
        );
        let after = tokio::time::timeout(Duration::from_secs(1), adapter.projection(&key))
            .await
            .expect("关闭后下一投影不得等落库（1s 超时）");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "撤销必须即时完成，不等任何落库"
        );
        assert!(
            !adapter.send_gate_static().is_ok(),
            "下一投影不再授予未知 build 写资格（活值回撤）"
        );
        assert!(!after.capabilities.send, "投影能力位同步回撤");

        // 清理 per-adapter 测试缝。
        adapter.set_auto_adapt_gate(None);
        adapter.set_schema_probe_override(None);
        adapter.set_probe_key_override(None);
    }

    /// T8 合同 4：切换队列暂停事实后，同一线程新投影可见暂停状态变化且发布版本
    /// 推进；旧观察不得以旧版本重发（同值重复通知去重、版本严格递增）。
    #[tokio::test]
    async fn b1_pause_change_updates_projection_version() {
        let adapter = DesktopIpcAdapter::new(
            Arc::new(super::publish_protocol_tests::NoopConnector),
            ProtocolProfile::closed(),
        );
        let key = a22_key("a22-pause");
        adapter
            .inner
            .mirrors
            .lock()
            .await
            .insert(key.clone(), ThreadMirror::new(key.clone()));
        let paused = Arc::new(AtomicBool::new(false));
        let flag = paused.clone();
        adapter.set_queue_pause_source(Some(Arc::new(move |_: &str| flag.load(Ordering::Acquire))));
        // 终审 Blocker 1：事实未装载时投影保守按暂停（写资格安全侧）；本用例
        // 验证「变化点刷新 + 去重 + 版本推进」，故先按生产变化点装载一次事实。
        adapter.refresh_pause_fact(&key);
        let mut rx = adapter.subscribe();
        let p0 = adapter.projection(&key).await;
        assert!(!p0.queue_paused, "前置：未暂停");

        // 切换暂停事实（对应生产的落行变化点）→ 变化点重发布入口。
        paused.store(true, Ordering::Release);
        adapter.republish_thread_projection(&key).await;
        let e1 = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("暂停变化点必须发布")
            .expect("broadcast 不得关闭");
        assert!(e1.queue_paused, "同一线程新投影可见暂停状态变化");
        assert!(
            e1.local_seq > p0.local_seq,
            "发布版本必须推进（旧观察不得以旧版本重发）"
        );

        // 同值重复通知：去重，不再发布。
        adapter.republish_thread_projection(&key).await;
        assert!(
            tokio::time::timeout(Duration::from_millis(300), rx.recv())
                .await
                .is_err(),
            "同值重复通知不得再发布（旧观察不得以旧版本重发）"
        );

        // resume 反向变化：同样发布且版本继续推进。
        paused.store(false, Ordering::Release);
        adapter.republish_thread_projection(&key).await;
        let e2 = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("resume 变化点必须发布")
            .expect("broadcast 不得关闭");
        assert!(!e2.queue_paused, "恢复事实可见");
        assert!(e2.local_seq > e1.local_seq, "发布版本继续推进（严格递增）");

        // 清理 per-adapter 测试缝。
        adapter.set_queue_pause_source(None);
    }

    /// T8 合同 5：装载晚于一次新观察完成时，装载结果不得覆盖新观察已确立的事实
    /// （对照新事实读投影）；装载前投影如实呈现，不假清不假同步。
    ///
    /// 当前实现的装载是 `ensure_interaction_hints` 内联一次性读（cache 命中即跳过、
    /// 无后台装载），「晚于新观察的装载」以「逐出 cache 后的再装载」缝再现：
    /// 新观察经 `capture_hint_observation` 把 answered 合并进 cache 而 store 仍是
    /// 旧 pending（未落库），晚到的装载当前实现整表 `insert` 替换 → 新事实丢失。
    /// 预期 RED。
    #[tokio::test]
    async fn b1_late_load_does_not_replace_new_observation() {
        let (_dir, conn) = a22_isolated_db();
        let store = Arc::new(StoreInteractionHints::new(DeviceStore::Owned(conn.clone())));
        let adapter = DesktopIpcAdapter::new(
            Arc::new(super::publish_protocol_tests::NoopConnector),
            ProtocolProfile::closed(),
        );
        adapter.set_interaction_hint_store(Some(store.clone()));
        let key = a22_key("a22-late-load");
        a22_preload_hint(&store, &key.thread_id, "pending");
        adapter.ensure_interaction_hints(&key).await;
        let mirror = a22_question_mirror(&key, true);
        adapter
            .inner
            .mirrors
            .lock()
            .await
            .insert(key.clone(), mirror);

        // 新观察：窗口内正式答复在场 → Answered；capture 合并新事实（不落库，
        // 保持 store 侧旧 pending —— 与「落库晚于装载」的真实时序同构）。
        let questions = {
            let mut mirrors = adapter.inner.mirrors.lock().await;
            let mirror = mirrors.get_mut(&key).unwrap();
            let projection = mirror.project(adapter.current_caps());
            assert_eq!(
                projection.async_questions[0].state,
                InteractionState::Answered,
                "前置：新观察确立 Answered（状态权威）"
            );
            projection.async_questions
        };
        let captured = {
            let mirrors = adapter.inner.mirrors.lock().await;
            let mirror = mirrors.get(&key).unwrap();
            adapter
                .capture_hint_observation(&key, mirror, &questions)
                .expect("新观察必须可捕获")
        };
        let _ = captured;
        {
            let cache = adapter.inner.interaction_hints_cache.lock().unwrap();
            assert!(
                cache[&key.thread_id]
                    .iter()
                    .any(|h| h.source_item_id == "call-1" && h.last_fact == "answered"),
                "前置：新观察事实已合并进 cache（store 侧仍为 pending，未落库）"
            );
        }

        // 装载前投影如实呈现（cache 在场，窗口内事实以状态分析为权威）。
        let mirrors = adapter.inner.mirrors.lock().await;
        let before_load = mirrors.get(&key).unwrap().project(adapter.current_caps());
        drop(mirrors);
        assert_eq!(
            before_load.async_questions[0].state,
            InteractionState::Answered,
            "装载前投影对照新事实如实呈现，不假清不假同步"
        );

        // 晚到的装载（逐出 cache 强制再装载；store 仍是旧 pending）。
        {
            let mut cache = adapter.inner.interaction_hints_cache.lock().unwrap();
            cache.remove(&key.thread_id);
        }
        adapter.ensure_interaction_hints(&key).await;
        {
            let cache = adapter.inner.interaction_hints_cache.lock().unwrap();
            assert!(
                cache[&key.thread_id]
                    .iter()
                    .any(|h| h.source_item_id == "call-1" && h.last_fact == "answered"),
                "晚到的装载不得覆盖新观察已确立的事实（必须合并而非整表替换；当前实现整表 insert → 新事实丢失）"
            );
        }
        let after = adapter.projection(&key).await;
        assert_eq!(
            after.async_questions[0].state,
            InteractionState::Answered,
            "对照新事实读投影：窗口内事实以状态分析为权威，装载不得使投影回退"
        );
    }

    /// A1 跟进（Major #4）生产入口测量：512 回合密集镜像（每回合一题一答）装入
    /// adapter mirrors，其一题经账本预置退役；经**生产入口**
    /// `projection`（GET）与 `republish_thread_projection`（重发布）各跑一次并
    /// 计时。断言：退役题 Unknown、其余题 Answered、订阅帧数符合发布次数语义
    ///（单次变化点重发布恰好一帧，无 Lagged）。另以一次真实注入拒绝重跑
    /// projection：拒绝路径投影仍完成、事实如实（全 Unknown 不假答）。
    /// 墙钟只记录不断言（eprintln 微秒）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn b1_dense_multiturn_production_get_republish_measurement() {
        use crate::services::codex_desktop_ipc::answer_validity::AnswerValidityLedger;
        use crate::services::codex_desktop_ipc::async_question::FAIL_WITNESS_ANALYSIS_AFTER;
        use std::time::Instant;
        let adapter = DesktopIpcAdapter::new(
            Arc::new(super::publish_protocol_tests::NoopConnector),
            ProtocolProfile::closed(),
        );
        let key = a22_key("a22-dense-prod");
        let ledger = Arc::new(AnswerValidityLedger::default());
        let lease = super::super::types::OwnerLease {
            key: key.clone(),
            client_id: "owner".into(),
            epoch: 1,
            generation: 1,
        };
        let mut mirror = ThreadMirror::new(key.clone());
        mirror.set_answer_validity_ledger(ledger.clone());
        mirror.bind_hint_authority(super::super::hint_commit::HintLeaseAuthority::new(
            lease.clone(),
        ));
        let question_count = 512usize;
        let mut entities = serde_json::Map::new();
        let mut entries = Vec::with_capacity(question_count);
        for index in 0..question_count {
            let turn_key = format!("turn:t{index}");
            let question =
                serde_json::json!(["request_user_input_async", format!("call-{index}"), 0])
                    .to_string();
            let envelope = format!(
                "<send_user_message_question_reply>\n[{{\"questionItemId\":{},\"question\":\"Q\",\"answer\":\"A\"}}]\n</send_user_message_question_reply>",
                serde_json::to_string(&question).unwrap()
            );
            entities.insert(
                turn_key.clone(),
                serde_json::json!({
                    "turnId": format!("t{index}"),
                    "status": "completed",
                    "items": [
                        {"type":"agentMessage","id":format!("call-{index}"),"questions":[{"title":"Q"}]},
                        {"type":"userMessage","id":format!("answer-{index}"),
                         "content":[{"type":"text","text":envelope}]}
                    ]
                }),
            );
            entries.push(serde_json::json!({"value": turn_key}));
        }
        let state = serde_json::json!({"turnHistory":{"history":{"isComplete":true,
            "entitiesByKey": serde_json::Value::Object(entities),
            "islands":[{"entries": entries}]}}});
        mirror
            .apply(
                &lease,
                &serde_json::json!({"type":"snapshot","revision":1,"conversationState":state}),
            )
            .unwrap();
        // 预置退役：题 0（账本级 retire_if_observed，与生产退役同一入口）。
        let q0 = crate::services::codex_desktop_ipc::async_question::question_item_id("call-0", 0);
        let witness = ledger
            .current_witness(&key, &q0)
            .expect("前置：基线证人已在账本");
        assert!(
            ledger.retire_if_observed(&key, &q0, &witness),
            "前置：预置退役必须成功"
        );
        adapter
            .inner
            .mirrors
            .lock()
            .await
            .insert(key.clone(), mirror);
        let mut rx = adapter.subscribe();

        // GET（生产 projection 入口）计时 + 退役/在场语义。
        let started = Instant::now();
        let projection = adapter.projection(&key).await;
        let get_us = started.elapsed().as_micros();
        assert_eq!(projection.async_questions.len(), question_count);
        assert_eq!(
            projection
                .async_questions
                .iter()
                .filter(|q| q.state == InteractionState::Unknown)
                .count(),
            1,
            "预置退役题必须 Unknown"
        );
        assert_eq!(
            projection
                .async_questions
                .iter()
                .filter(|q| q.state == InteractionState::Answered)
                .count(),
            question_count - 1,
            "其余题 Answered"
        );

        // 重发布（生产变化点入口）计时 + 订阅帧数语义（单次变化点恰好一帧）。
        let started = Instant::now();
        adapter.republish_thread_projection(&key).await;
        let republish_us = started.elapsed().as_micros();
        let frame = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("重发布必须发布一帧")
            .expect("broadcast 不得关闭");
        assert_eq!(frame.thread_id, key.thread_id);
        assert!(
            tokio::time::timeout(Duration::from_millis(200), rx.recv())
                .await
                .is_err(),
            "单次变化点重发布只发布一帧（多余帧或 Lagged 视为失败）"
        );
        eprintln!(
            "dense-prod: questions={question_count} get_us={get_us} republish_us={republish_us} frames=1 lagged=false"
        );

        // 拒绝路径：注入一次分析拒绝 → 投影仍完成、事实如实（全 Unknown 不假答）。
        FAIL_WITNESS_ANALYSIS_AFTER.with(|remaining| remaining.set(Some(0)));
        let started = Instant::now();
        let refused = tokio::time::timeout(Duration::from_secs(5), adapter.projection(&key))
            .await
            .expect("拒绝路径投影不得悬挂");
        let refused_us = started.elapsed().as_micros();
        FAIL_WITNESS_ANALYSIS_AFTER.with(|remaining| remaining.set(None));
        assert_eq!(
            refused
                .async_questions
                .iter()
                .filter(|q| q.state == InteractionState::Unknown)
                .count(),
            question_count,
            "分析拒绝路径：全部题如实 Unknown（不假答、不悬挂）"
        );
        eprintln!(
            "dense-prod-refused: questions={question_count} get_us={refused_us} unknown={question_count}/{question_count}"
        );
    }
}

#[cfg(test)]
mod b1_t101_handoff_tests {
    //! A4（T10.1：异步撤销、停止监督与活连接串行交接）。
    //! 夹具风格对照 `b1_connection_cleanup_transition_tests`（活 fake IPC 双工 +
    //! 真实 bootstrap/恢复任务）。合同点 = 串行重装/退场状态/交接凭据（当前实现
    //! 未建的部分在 red-analysis.md 逐条写明「合同点 = X，当前实现 = Y」）。

    use super::*;
    use std::collections::VecDeque;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::time::{timeout, Duration};

    struct TwoConnector(std::sync::Mutex<VecDeque<super::super::transport::BoxIo>>);
    impl Connector for TwoConnector {
        fn connect_endpoint(
            &self,
        ) -> Pin<
            Box<
                dyn std::future::Future<
                        Output = Result<
                            (
                                super::super::transport::BoxIo,
                                super::super::transport::DesktopEndpoint,
                            ),
                            ProtocolError,
                        >,
                    > + Send
                    + '_,
            >,
        > {
            Box::pin(async move {
                let io = self
                    .0
                    .lock()
                    .unwrap()
                    .pop_front()
                    .ok_or_else(|| ProtocolError::Disconnected("fixture exhausted".into()))?;
                Ok((
                    io,
                    super::super::transport::DesktopEndpoint {
                        platform: "windows".into(),
                        path: "fixture".into(),
                        build: Some("26.1013.3656.0".into()),
                    },
                ))
            })
        }
    }

    struct Peer {
        io: tokio::io::DuplexStream,
        decoder: super::super::codec::FrameDecoder,
        frames: VecDeque<Value>,
    }
    impl Peer {
        fn new(io: tokio::io::DuplexStream) -> Self {
            Self {
                io,
                decoder: super::super::codec::FrameDecoder::new(),
                frames: VecDeque::new(),
            }
        }
        async fn receive(&mut self) -> Result<Value, String> {
            loop {
                if let Some(v) = self.frames.pop_front() {
                    return Ok(v);
                }
                let mut buf = [0u8; 16384];
                let n = self.io.read(&mut buf).await.map_err(|e| e.to_string())?;
                if n == 0 {
                    return Err("EOF".into());
                }
                self.frames
                    .extend(self.decoder.push(&buf[..n]).map_err(|e| format!("{e:?}"))?);
            }
        }
        async fn send(&mut self, v: Value) -> Result<(), String> {
            self.io
                .write_all(&super::super::codec::encode_frame(&v).map_err(|e| format!("{e:?}"))?)
                .await
                .map_err(|e| e.to_string())
        }
    }

    fn hand_key(id: &str) -> ThreadKey {
        ThreadKey {
            host_id: "local".into(),
            thread_id: id.into(),
        }
    }

    fn hand_question() -> super::super::async_question::AsyncQuestionView {
        super::super::async_question::AsyncQuestionView {
            question_key: super::super::async_question::question_item_id("call-1", 0),
            context_token: "test-only".into(),
            source_turn_id: "q".into(),
            source_item_id: "call-1".into(),
            question_index: 0,
            title: "Q".into(),
            options: vec![],
            state: super::super::async_question::InteractionState::Unknown,
            actionable: false,
            disabled_reason_code: None,
        }
    }

    fn qa_snapshot() -> Value {
        let envelope = super::super::async_question::compose_async_answer("call-1", 0, "Q", "A");
        serde_json::json!({"turns":[],"requests":[],"threadRuntimeStatus":{"type":"active"},
            "turnHistory":{"history":{"isComplete":true,"entitiesByKey":{
                "q":{"turnId":"q","items":[{"type":"agentMessage","id":"call-1","questions":[{"title":"Q"}]}]},
                "a":{"turnId":"a","items":[{"type":"userMessage","id":"answer-1","content":[{"type":"text","text":envelope}]}]}
            },"islands":[{"entries":[{"value":"q"},{"value":"a"}]}]}}})
    }

    /// 单连接 bootstrap：initialize → （首次时 recovery_loop）→ discovery →
    /// following → snapshot（revision/client 由调用方指定）。第二次连接的
    /// recovery 由断链的 forwarder 自动单飞派发（spawn_recovery_task）。
    async fn bootstrap_epoch(
        adapter: &DesktopIpcAdapter,
        peer: &mut Peer,
        key: &ThreadKey,
        client: &str,
        revision: u64,
        conversation_state: Value,
        spawn_recovery: bool,
    ) -> Result<(), String> {
        let init = timeout(Duration::from_secs(5), peer.receive())
            .await
            .map_err(|_| "bootstrap: initialize 未到达".to_string())??;
        if init["method"] != "initialize" {
            return Err(format!("missing initialize: {init}"));
        }
        peer.send(
            serde_json::json!({"type":"response","requestId":init["requestId"],"resultType":"success",
                "method":"initialize","handledByClientId":client,"result":{"clientId":client}}),
        )
        .await?;
        if spawn_recovery {
            let recovery_adapter = adapter.clone();
            tokio::spawn(async move { recovery_loop(&recovery_adapter).await });
        }
        while !adapter
            .inner
            .transition_test_probe
            .subscribed
            .load(Ordering::Acquire)
        {
            tokio::task::yield_now().await;
        }
        let disc = timeout(Duration::from_secs(5), peer.receive())
            .await
            .map_err(|_| "bootstrap: discovery 未到达".to_string())??;
        if disc["method"] != "thread-owner-discovery" {
            return Err(format!("unexpected discovery: {disc}"));
        }
        peer.send(
            serde_json::json!({"type":"response","requestId":disc["requestId"],"resultType":"success",
                "method":"thread-owner-discovery","handledByClientId":client,
                "result":{"supportsUntrustedAppInput":true}}),
        )
        .await?;
        let following = timeout(Duration::from_secs(5), peer.receive())
            .await
            .map_err(|_| "bootstrap: following-changed 未到达".to_string())??;
        if following["method"] != "thread-stream-following-changed" {
            return Err(format!("unexpected following: {following}"));
        }
        peer.send(
            serde_json::json!({"type":"broadcast","method":"thread-stream-state-changed","version":11,
                "sourceClientId":client,"params":{"conversationId":key.thread_id,"hostId":"local",
                "change":{"type":"snapshot","revision":revision,"conversationState":conversation_state}}}),
        )
        .await?;
        Ok(())
    }

    async fn wait_fresh_mirror(
        adapter: &DesktopIpcAdapter,
        key: &ThreadKey,
        revision: u64,
        client: &str,
    ) -> bool {
        let deadline = std::time::Instant::now() + Duration::from_secs(8);
        while std::time::Instant::now() < deadline {
            let mirrors = adapter.inner.mirrors.lock().await;
            if mirrors.get(key).is_some_and(|m| {
                !m.is_stale()
                    && m.revision() == Some(revision)
                    && m.lease().is_some_and(|l| l.client_id == client)
            }) {
                return true;
            }
            drop(mirrors);
            tokio::task::yield_now().await;
        }
        false
    }

    /// T10.1 合同 1：retiring 实例的在途观察者（驻停在 mutation 票后的 handler）
    /// 完成或被明确拒绝前，替代活跃实例（新代接管）不得启动。
    ///
    /// 可观察对照：在途观察者驻停（resume 未发送）期间，替代连接的 initialize
    /// 不得到达（接管未启动）。当前实现：断链即 recovery/ensure_connection 接管
    /// ——initialize 在观察者驻停期间到达 → RED。
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn b1_active_adapter_handoff_waits_for_observers() {
        let (client_io, server) = tokio::io::duplex(65536);
        let (client_io2, server2) = tokio::io::duplex(65536);
        let adapter = DesktopIpcAdapter::new(
            Arc::new(TwoConnector(std::sync::Mutex::new(VecDeque::from([
                Box::new(client_io) as super::super::transport::BoxIo,
                Box::new(client_io2) as super::super::transport::BoxIo,
            ])))),
            ProtocolProfile::closed(),
        );
        adapter.inner.epoch.store(1, Ordering::SeqCst);
        let key = hand_key("hand-a");
        adapter.inner.followings.lock().await.follow(key.clone());
        let mut pre_mirror = ThreadMirror::new(key.clone());
        pre_mirror.set_answer_validity_ledger(adapter.inner.answer_validity.clone());
        adapter
            .inner
            .mirrors
            .lock()
            .await
            .insert(key.clone(), pre_mirror);
        let bootstrap_adapter = adapter.clone();
        let _bootstrap = tokio::spawn(async move { bootstrap_adapter.ensure_connection().await });
        let mut peer = Peer::new(server);
        bootstrap_epoch(
            &adapter,
            &mut peer,
            &key,
            "owner-1",
            42,
            serde_json::json!({"turns":[],"requests":[],"threadRuntimeStatus":{"type":"active"}}),
            true,
        )
        .await
        .unwrap();
        assert!(
            wait_fresh_mirror(&adapter, &key, 42, "owner-1").await,
            "前置：epoch-1 镜像在场"
        );
        // 在途观察者驻停（mutation 票后）。
        let (entered_rx, resume_tx) = arm_source_actor_pause("hand-a");
        peer.send(
            serde_json::json!({"type":"broadcast","method":"thread-stream-state-changed","version":11,
                "sourceClientId":"owner-1","params":{"conversationId":key.thread_id,"hostId":"local",
                "change":{"type":"patches","baseRevision":42,"revision":43,"patches":[
                    {"op":"replace","path":["threadRuntimeStatus","type"],"value":"busy"}]}}}),
        )
        .await
        .unwrap();
        timeout(Duration::from_secs(5), entered_rx)
            .await
            .expect("观察者必须到达驻停点")
            .expect("entered channel");
        // 断链 → recovery/ensure_connection（新代接管）。
        drop(peer);
        let mut peer2 = Peer::new(server2);
        // 合同可观察对照：观察者仍驻停期间，替代连接的 initialize 不得到达。
        let init_arrived = timeout(Duration::from_secs(3), peer2.receive())
            .await
            .is_ok();
        resume_tx.send(()).unwrap();
        clear_source_actor_pause("hand-a");
        let landed = wait_fresh_mirror(&adapter, &key, 100, "owner-2").await;
        assert!(
            !init_arrived && !landed,
            "合同点=替代接管须等在途观察者完成/拒绝；当前实现=断链即接管\
            （initialize 在观察者驻停期间到达：init_arrived={init_arrived}，\
             新代落地={landed}）→ RED"
        );
        adapter.begin_shutdown();
    }

    /// T10.1 合同 2：换代后旧实例的迟到帧/恢复不得变更共享账本（owners /
    /// answer_validity）——迟到 old-epoch 帧的观察者（驻停后跨换代恢复）不得
    /// 改写新代 lease/revision，也不得凭其改写退役/复活旧证人。
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn b1_old_observer_cannot_mutate_ledger_after_handoff() {
        let (client_io, server) = tokio::io::duplex(65536);
        let (client_io2, server2) = tokio::io::duplex(65536);
        let adapter = DesktopIpcAdapter::new(
            Arc::new(TwoConnector(std::sync::Mutex::new(VecDeque::from([
                Box::new(client_io) as super::super::transport::BoxIo,
                Box::new(client_io2) as super::super::transport::BoxIo,
            ])))),
            ProtocolProfile::closed(),
        );
        adapter.inner.epoch.store(1, Ordering::SeqCst);
        let key = hand_key("hand-b");
        adapter.inner.followings.lock().await.follow(key.clone());
        let mut pre_mirror = ThreadMirror::new(key.clone());
        pre_mirror.set_answer_validity_ledger(adapter.inner.answer_validity.clone());
        adapter
            .inner
            .mirrors
            .lock()
            .await
            .insert(key.clone(), pre_mirror);
        let bootstrap_adapter = adapter.clone();
        let _bootstrap = tokio::spawn(async move { bootstrap_adapter.ensure_connection().await });
        let mut peer = Peer::new(server);
        bootstrap_epoch(
            &adapter,
            &mut peer,
            &key,
            "owner-1",
            42,
            qa_snapshot(),
            true,
        )
        .await
        .unwrap();
        assert!(wait_fresh_mirror(&adapter, &key, 42, "owner-1").await);
        let qk = super::super::async_question::question_item_id("call-1", 0);
        let witness_before = adapter
            .inner
            .answer_validity
            .current_witness(&key, &qk)
            .expect("前置：W1 已入账本");
        // 在途观察者驻停（旧代改写答复正文的帧）。
        let (entered_rx, resume_tx) = arm_source_actor_pause("hand-b");
        let rewritten = {
            let envelope =
                super::super::async_question::compose_async_answer("call-1", 0, "Q", "A2");
            serde_json::json!({"type":"broadcast","method":"thread-stream-state-changed","version":11,
                "sourceClientId":"owner-1","params":{"conversationId":key.thread_id,"hostId":"local",
                "change":{"type":"patches","baseRevision":42,"revision":43,"patches":[
                    {"op":"replace","path":["turnHistory","history","entitiesByKey","turn:a","items",0,"content",0,"text"],
                     "value":envelope}]}}})
        };
        peer.send(rewritten).await.unwrap();
        timeout(Duration::from_secs(5), entered_rx)
            .await
            .expect("旧代观察者必须到达驻停点")
            .expect("entered channel");
        // 旧代观察者驻停期间断链；单写转发的 forwarder 被驻停 handler 阻塞，
        // 断链事件在其恢复后才被处理（换代在恢复后启动）——恢复时旧代 lease
        // 已非现行，旧观察者的写请求在 apply 前被 is_current 拒绝。
        drop(peer);
        resume_tx.send(()).unwrap();
        clear_source_actor_pause("hand-b");
        let mut peer2 = Peer::new(server2);
        bootstrap_epoch(
            &adapter,
            &mut peer2,
            &key,
            "owner-2",
            100,
            qa_snapshot(),
            false,
        )
        .await
        .expect("新代 bootstrap 必须完成");
        assert!(
            wait_fresh_mirror(&adapter, &key, 100, "owner-2").await,
            "新代镜像已落地"
        );
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
        let current_client = adapter
            .inner
            .owners
            .lock()
            .await
            .current(&key)
            .map(|lease| lease.client_id.clone());
        let mirrors = adapter.inner.mirrors.lock().await;
        let mirror = mirrors.get(&key).unwrap();
        assert!(
            mirror.revision() == Some(100)
                && mirror
                    .lease()
                    .is_some_and(|l| l.client_id == "owner-2" && l.epoch >= 2),
            "换代后旧观察者恢复不得改写新代 lease/revision"
        );
        drop(mirrors);
        assert!(
            current_client
                .as_ref()
                .is_some_and(|client| client == "owner-2"),
            "owners 现行 lease 保持新代"
        );
        assert!(
            adapter
                .inner
                .answer_validity
                .allows_candidate(&key, &qk, "answer-1"),
            "旧代改写帧不得使 W1 退役（账本不被迟到观察者变更）"
        );
        assert_eq!(
            adapter.inner.answer_validity.current_witness(&key, &qk),
            Some(witness_before),
            "账本证人保持（不被迟到观察者改写）"
        );
        adapter.begin_shutdown();
        drop(peer2);
    }

    /// T10.1 合同 3：重装（同实例重连，新代 + 活动连接）保留已退役证人——
    /// retired 不清、退役答复重放不复活，且新代在活动连接下正常出 Fresh 镜像。
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn b1_reinstall_preserves_retired_witnesses_with_active_connection() {
        let (client_io, server) = tokio::io::duplex(65536);
        let (client_io2, server2) = tokio::io::duplex(65536);
        let adapter = DesktopIpcAdapter::new(
            Arc::new(TwoConnector(std::sync::Mutex::new(VecDeque::from([
                Box::new(client_io) as super::super::transport::BoxIo,
                Box::new(client_io2) as super::super::transport::BoxIo,
            ])))),
            ProtocolProfile::closed(),
        );
        adapter.inner.epoch.store(1, Ordering::SeqCst);
        let key = hand_key("hand-c");
        adapter.inner.followings.lock().await.follow(key.clone());
        let mut pre_mirror = ThreadMirror::new(key.clone());
        pre_mirror.set_answer_validity_ledger(adapter.inner.answer_validity.clone());
        adapter
            .inner
            .mirrors
            .lock()
            .await
            .insert(key.clone(), pre_mirror);
        let bootstrap_adapter = adapter.clone();
        let _bootstrap = tokio::spawn(async move { bootstrap_adapter.ensure_connection().await });
        let mut peer = Peer::new(server);
        bootstrap_epoch(
            &adapter,
            &mut peer,
            &key,
            "owner-1",
            42,
            qa_snapshot(),
            true,
        )
        .await
        .unwrap();
        assert!(wait_fresh_mirror(&adapter, &key, 42, "owner-1").await);
        let qk = super::super::async_question::question_item_id("call-1", 0);
        let witness = adapter
            .inner
            .answer_validity
            .current_witness(&key, &qk)
            .expect("前置：W1 在场");
        assert!(
            adapter
                .inner
                .answer_validity
                .retire_if_observed(&key, &qk, &witness),
            "前置：预置退役成功"
        );
        // 重装：断链 → 同实例重连（新代、活动连接、内容原样恢复）。
        drop(peer);
        let mut peer2 = Peer::new(server2);
        bootstrap_epoch(
            &adapter,
            &mut peer2,
            &key,
            "owner-2",
            100,
            qa_snapshot(),
            false,
        )
        .await
        .expect("新代 bootstrap 必须完成");
        assert!(wait_fresh_mirror(&adapter, &key, 100, "owner-2").await);
        // 断言：retired 不清 + 重放不复活 + 新代活动连接正常。
        assert!(
            !adapter
                .inner
                .answer_validity
                .allows_candidate(&key, &qk, "answer-1"),
            "重装后已退役证人必须保留（retired 不清）"
        );
        let projection = adapter.projection(&key).await;
        assert_eq!(projection.async_questions.len(), 1);
        assert_eq!(
            projection.async_questions[0].state,
            super::super::async_question::InteractionState::Unknown,
            "退役答复重放不得复活（新代投影 Unknown）"
        );
        assert!(!projection.stale, "新代在活动连接下出 Fresh 投影");
        adapter.begin_shutdown();
        drop(peer2);
    }

    /// T10.1 合同 4：交接/停止的 3s 等待上界超时后，旧任务仍被监督（不得
    /// abort / 声称已终止）——其副作用在自然完成后完整可见，监督面（单写
    /// worker）继续消费后续任务。
    ///
    /// 合同点 = 停止对 hint-write worker 的 ≤3s 受控等待 + 句柄保留；当前实现
    /// = 无受控等待（worker 由 Arc 托管自然存活、无 join/abort 面）→ 该子点
    /// 在 red-analysis.md 记录为未实现面；本用例钉住可观察面：在飞写不被
    /// abort、效果完整、worker 在 shutdown 后仍继续消费。
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[expect(clippy::await_holding_lock)]
    async fn b1_handoff_timeout_keeps_old_tasks_supervised() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a4-handoff.sqlite");
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch("PRAGMA journal_mode=DELETE").unwrap();
        let _ = crate::database::schema::init(&conn);
        crate::database::migration::migrate(&conn).unwrap();
        let conn = Arc::new(std::sync::Mutex::new(conn));
        let store = Arc::new(crate::remote::codex_evidence::StoreInteractionHints::new(
            crate::remote::pairing::DeviceStore::Owned(conn.clone()),
        ));
        let adapter = DesktopIpcAdapter::new(
            Arc::new(super::publish_protocol_tests::NoopConnector),
            ProtocolProfile::closed(),
        );
        adapter.set_interaction_hint_store(Some(store.clone()));
        let key = hand_key("hand-d");
        let lease = super::super::types::OwnerLease {
            key: key.clone(),
            client_id: "owner".into(),
            epoch: 1,
            generation: 1,
        };
        let mut mirror = ThreadMirror::new(key.clone());
        mirror.bind_hint_authority(super::super::hint_commit::HintLeaseAuthority::new(
            lease.clone(),
        ));
        mirror
            .apply(
                &lease,
                &serde_json::json!({"type":"snapshot","revision":1,"conversationState":{}}),
            )
            .unwrap();
        adapter.ensure_interaction_hints(&key).await;
        let authorized = adapter
            .capture_hint_observation(&key, &mirror, &[hand_question()])
            .expect("capture 必须可注册（写批来源）");
        // 慢写在飞：占用真实 DB 锁（std::sync::Mutex guard）。
        // 让旧写入在关闭和任务让步期间仍卡在数据库锁上。
        let guard = conn.lock().unwrap();
        adapter.enqueue_persist_authorized_hints(authorized);
        // 3s 等待上界窗口：无受控等待面（合同点未实现），期间任务不得被 abort。
        adapter.begin_shutdown();
        for _ in 0..30 {
            tokio::task::yield_now().await;
        }
        drop(guard);
        // 副作用在自然完成后完整可见（未被 abort/回滚）。
        let reader = rusqlite::Connection::open(&path).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut rows = 0i64;
        while std::time::Instant::now() < deadline {
            rows = reader
                .query_row("SELECT count(*) FROM codex_interaction_hints", [], |r| {
                    r.get(0)
                })
                .unwrap_or(0);
            if rows >= 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(rows >= 1, "在飞写任务不被 abort：副作用完整落库");
        // 监督面（单写 worker）在 shutdown 后继续消费后续任务：第二次 capture
        // 携带新事实（Answered）→ 新 dirty → 批次非空 → 同行 UPSERT 为 answered
        //（store 每提示身份一行，行数不变、事实值更新）。
        let mut answered_question = hand_question();
        answered_question.state = super::super::async_question::InteractionState::Answered;
        let authorized2 = adapter
            .capture_hint_observation(&key, &mirror, &[answered_question])
            .expect("二次 capture");
        adapter.enqueue_persist_authorized_hints(authorized2);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut answered_rows = 0i64;
        while std::time::Instant::now() < deadline {
            answered_rows = reader
                .query_row(
                    "SELECT count(*) FROM codex_interaction_hints WHERE last_fact = 'answered'",
                    [],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            if answered_rows >= 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            answered_rows >= 1,
            "监督面（单写 worker）在 shutdown 后继续消费任务：新事实经 UPSERT 落库"
        );
        eprintln!("handoff-timeout: answered_rows_after_shutdown_write={answered_rows}");
    }
}
