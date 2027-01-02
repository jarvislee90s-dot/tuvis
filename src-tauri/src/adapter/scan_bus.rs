//! 扫描总线：进程内唯一的会话扫描者。
//! 产出 Arc<Snapshot>（版本单调），所有消费方读快照；事件唤醒与动作路径补扫共用同一把单飞。
//!
//! 生命周期（6.1）：工作线程单轮 panic 由 `catch_unwind` 隔离（线程不死）；线程**整体退出**
//! 由 supervisor 发现（心跳过期且无在飞扫描）→ 重建唤醒通道并重启工作线程。扫描 **hang**
//! （在飞超过 120s）**不重启、不清在飞位**，只记 degraded/日志——否则第二个扫描器进场。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use once_cell::sync::Lazy;

use super::cadence::{Cadence, Mode, Signals};
use super::wakeup_coverage::{
    is_tool_uncovered, runtime_hook_coverage_snapshot, RuntimeHookCoverage,
};
use crate::session::{SessionStatus, SessionsResponse, TurnTermination};

/// 同一来源快照里的回合归属事实。`turn_id` 与 `origin_action_id` 都来自宿主，
/// 不是 PID、扫描纪元或本地显示状态；缺席即不可证明，自动接力必须保守阻断。
#[derive(Debug, Clone, PartialEq)]
pub struct RelayObservation {
    pub session_id: String,
    pub agent_type: String,
    pub channel: String,
    pub turn_id: String,
    pub origin_action_id: Option<String>,
    pub status: SessionStatus,
    pub termination: TurnTermination,
    /// 只有宿主的普通输入能力被明确确认时才为 `Some(true)`。
    pub input_writable: Option<bool>,
}

#[cfg(test)]
static TEST_RELAY_OBSERVATIONS: Lazy<
    Mutex<std::collections::HashMap<(String, String), RelayObservation>>,
> = Lazy::new(|| Mutex::new(std::collections::HashMap::new()));

#[cfg(test)]
pub(crate) fn set_relay_observation_for_test(observation: RelayObservation) {
    TEST_RELAY_OBSERVATIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(
            (
                observation.session_id.clone(),
                observation.agent_type.clone(),
            ),
            observation,
        );
}

#[cfg(test)]
pub(crate) fn clear_relay_observation_for_test(session_id: &str, agent_type: &str) {
    TEST_RELAY_OBSERVATIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&(session_id.to_owned(), agent_type.to_owned()));
}

#[cfg(test)]
pub(crate) fn relay_observation_for_test(
    session_id: &str,
    agent_type: &str,
) -> Option<RelayObservation> {
    TEST_RELAY_OBSERVATIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&(session_id.to_owned(), agent_type.to_owned()))
        .cloned()
}
use crate::adapter::{opencode::OpenCodeWindows, WalkedScan};
use crate::monitor::walk_budget::{self, WalkError};

/// 一次扫描的不可变产物；消费方只读，不做原地修改
#[derive(Debug, Clone)]
pub struct Snapshot {
    /// 单调递增的发布版本（每次成功扫描 +1）
    pub version: u64,
    /// 单调递增的**扫描纪元**（每次扫描**启动**时 +1，覆盖未发布/失败的扫描）。
    /// F5：变更命令返回当时的 epoch，前端保留 pending 直到收到 epoch 更大的快照
    pub epoch: u64,
    /// 发布该份 data 时的扫描档位；与 version/data 一起保存在同一个 Arc 中。
    pub mode: Mode,
    /// 扫描完成时刻（用于动作路径的新鲜度判定）
    pub scanned_at: Instant,
    /// 降级产物（空快照 / 补扫超时）：不得当作「新鲜扫描」使用，诊断口可查
    pub degraded: bool,
    pub data: SessionsResponse,
    /// 与 `data` 同一次扫描产生的回合归属事实；无可靠来源时为空。
    pub relay_observations: Vec<RelayObservation>,
    /// 与 data 同次发布的逐窗身份与失联只读内容。
    pub opencode_windows: OpenCodeWindows,
    /// **生成时冻结**的 pid → 进程创建时刻（Windows FILETIME 或 macOS 微秒）。
    /// 与 `data` 同一时刻捕获：消费方（watcher / 看板）只读这份身份，
    /// 绝不在消费时按当前 pid 重新查询——pid 可能已被复用，重查会把新进程的
    /// 身份补到旧行上。
    pub window_creations: std::collections::HashMap<u32, u64>,
}

/// 看板一次性快照：行、生成行时冻结的进程身份与发布版本必须同源交付，
/// 消费方不得按当前 pid 重查，也不得为取得版本另取一份快照。
#[derive(Debug, Clone)]
pub struct RemoteSessionSnapshot {
    pub data: SessionsResponse,
    pub opencode_windows: OpenCodeWindows,
    pub window_creations: std::collections::HashMap<u32, u64>,
    pub version: u64,
}

/// IPC 快照读取载荷；所有字段来自同一份已发布 Arc<Snapshot>。
#[derive(Debug, Clone)]
pub struct SnapshotRead {
    pub opencode_windows: OpenCodeWindows,
    pub version: u64,
    pub epoch: u64,
    pub mode: Mode,
    pub degraded: bool,
    pub data: SessionsResponse,
}

/// 桌面轮询与事件共用相同 DTO。只输出无损字符串和不透明键，不把观察器 boot
/// 直接交给前端。失联卡单独追加，不抬高总线中已确认的活跃数。
fn desktop_data(data: &SessionsResponse, windows: &OpenCodeWindows) -> serde_json::Value {
    let mut wire = serde_json::json!(data);
    let Some(rows) = wire["sessions"].as_array_mut() else {
        return wire;
    };
    let annotate = |row: &mut serde_json::Value, w: &super::opencode::OpenCodeWindow| {
        row["windowIdentity"] = serde_json::json!(w.identity);
        row["windowCreationKey"] = serde_json::json!(w.process_creation.to_string());
        row["windowRevision"] = serde_json::json!(w.revision);
        row["runtimeStateKnown"] = serde_json::json!(w.runtime_state_known);
        row["summaryState"] = serde_json::json!(w.summary_state);
    };
    for (row, session) in rows.iter_mut().zip(&data.sessions) {
        if let Some(window) = windows.for_session(session) {
            annotate(row, window);
        }
    }
    for (window, session) in &windows.disconnected {
        let mut row = serde_json::json!(session);
        annotate(&mut row, window);
        row["windowDisconnected"] = serde_json::json!(true);
        rows.push(row);
    }
    wire
}

impl serde::Serialize for SnapshotRead {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut state = serializer.serialize_struct("SnapshotRead", 5)?;
        state.serialize_field("version", &self.version)?;
        state.serialize_field("epoch", &self.epoch)?;
        state.serialize_field("mode", &self.mode)?;
        state.serialize_field("degraded", &self.degraded)?;
        state.serialize_field("data", &desktop_data(&self.data, &self.opencode_windows))?;
        state.end()
    }
}

/// 动作路径快照读的**完整产物**（R03 修复轮 3 / Blocker 1）：`data` 与决策
/// 元数据（`epoch` / `degraded` / `scanned_at`）来自**同一次** `ensure_fresh`
/// 调用，调用方必须从本结构一次性取全部判据，**不得**再去读 `snapshot()` /
/// `scan_bus::LAST` 的第二份快照——否则「超时降级」标记会被换成另一份（通常是
/// 健康）快照的标记，降级门形同虚设。
///
/// 为什么不复用 [`SnapshotRead`]：那是 IPC 载荷（`Serialize`，无 `Instant`）；
/// 本结构是进程内决策产物。字段语义一一对应，不引入第二套扫描语义。
#[derive(Debug, Clone)]
pub struct FreshSnapshot {
    pub window_creations: std::collections::HashMap<u32, u64>,
    pub version: u64,
    pub data: SessionsResponse,
    /// 该次扫描**启动**时的纪元（与 `Snapshot::epoch` 同义）
    pub epoch: u64,
    /// 降级产物（补扫超时 / 上次超时产物）→ 不得当作「自然终态」证据
    pub degraded: bool,
    /// 扫描完成时刻（诊断/龄判定用）
    pub scanned_at: Instant,
    /// 与同一份 `data` 同时采样的真实 turn 归属；不得从事后另一帧补齐。
    pub relay_observations: Vec<RelayObservation>,
}

#[cfg(test)]
fn attach_test_relay_observations(
    mut data: SessionsResponse,
) -> (SessionsResponse, Vec<RelayObservation>) {
    let mut observations = Vec::new();
    for session in &mut data.sessions {
        let Some(observation) =
            relay_observation_for_test(&session.id, session.agent_type.tool_id())
        else {
            continue;
        };
        // 合成宿主与 Session 的颜色/终态仍必须同源，避免测试拿两份矛盾事实假绿。
        session.status = observation.status.clone();
        session.turn_termination = observation.termination;
        observations.push(observation);
    }
    (data, observations)
}

impl FreshSnapshot {
    /// 由已发布快照派生（生产闭包唯一入口）
    pub fn from_snapshot(snap: &Snapshot) -> Self {
        Self {
            data: snap.data.clone(),
            window_creations: snap.window_creations.clone(),
            version: snap.version,
            epoch: snap.epoch,
            degraded: snap.degraded,
            scanned_at: snap.scanned_at,
            relay_observations: snap.relay_observations.clone(),
        }
    }

    /// 测试夹具：以给定数据构造「健康」快照读（`epoch = 0`、`degraded = false`）。
    ///
    /// 非 jump 路径只消费 `data` / `degraded`；entry/post-stop 的 epoch 判定另有
    /// 测试覆盖缝，故 0 不参与任何断言。生产代码不使用本构造。
    #[cfg(test)]
    pub(crate) fn from_sessions(data: SessionsResponse) -> Self {
        let (data, relay_observations) = attach_test_relay_observations(data);
        Self {
            data,
            window_creations: Default::default(),
            version: 0,
            epoch: 0,
            degraded: false,
            scanned_at: Instant::now(),
            relay_observations,
        }
    }
}

/// 测试/夹具便利：把一份会话载荷当作**健康**快照读（`epoch = 0`、
/// `degraded = false`）。生产代码不得使用（生产只能来自 [`FreshSnapshot::from_snapshot`]，
/// 否则降级标记又被绕开）。
#[cfg(test)]
impl From<SessionsResponse> for FreshSnapshot {
    fn from(data: SessionsResponse) -> Self {
        Self::from_sessions(data)
    }
}

/// 触发一次扫描的原因（用于节流策略区分）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanReason {
    /// 档位定时器到期
    Periodic,
    /// 外部事件唤醒（hook / 文件变动等）
    Event,
    /// 动作路径补扫（ensure_fresh）
    Action,
    /// 进程启动后的首扫
    ColdStart,
}

fn record_scan_reason(reason: ScanReason) {
    let counter = match reason {
        ScanReason::Action => &ACTION_SCANS_TOTAL,
        ScanReason::Event => &EVENT_SCANS_TOTAL,
        ScanReason::Periodic => &PERIODIC_SCANS_TOTAL,
        ScanReason::ColdStart => &COLD_START_SCANS_TOTAL,
    };
    counter.fetch_add(1, Ordering::Relaxed);
}

fn record_worker_round(successful: bool) {
    if successful {
        CONSECUTIVE_WORKER_FAILURES.store(0, Ordering::SeqCst);
    } else {
        CONSECUTIVE_WORKER_FAILURES.fetch_add(1, Ordering::SeqCst);
    }
}

/// 内部唤醒消息：Event 的单调到达时刻与 dirty 水位在发送点固定，worker 延迟取到消息
/// 后不能重新起算合批窗或 5 秒期限。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ScanRequest {
    pub(crate) reason: ScanReason,
    pub(crate) arrived_at: Instant,
    pub(crate) event_watermark: u64,
}

static EVENT_DIRTY_WATERMARK: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct EventArrival {
    arrived_at: Instant,
    watermark: u64,
}

#[derive(Debug, Default)]
struct EventLedger {
    applied_watermark: u64,
    pending: VecDeque<EventArrival>,
}

impl EventLedger {
    fn record(&mut self, arrived_at: Instant) -> u64 {
        let watermark = EVENT_DIRTY_WATERMARK.fetch_add(1, Ordering::SeqCst) + 1;
        self.pending.push_back(EventArrival {
            arrived_at,
            watermark,
        });
        watermark
    }

    fn current_watermark(&self) -> u64 {
        EVENT_DIRTY_WATERMARK.load(Ordering::SeqCst)
    }

    fn pending_requests(&self) -> Vec<ScanRequest> {
        self.pending
            .iter()
            .map(|event| ScanRequest {
                reason: ScanReason::Event,
                arrived_at: event.arrived_at,
                event_watermark: event.watermark,
            })
            .collect()
    }

    fn has_pending_through(&self, watermark: u64) -> bool {
        self.pending
            .iter()
            .any(|event| event.watermark <= watermark)
    }

    fn acknowledge(&mut self, watermark: u64) {
        self.applied_watermark = self.applied_watermark.max(watermark);
        while self
            .pending
            .front()
            .is_some_and(|event| event.watermark <= self.applied_watermark)
        {
            self.pending.pop_front();
        }
    }

    #[cfg(test)]
    fn reset(&mut self) {
        *self = Self::default();
        EVENT_DIRTY_WATERMARK.store(0, Ordering::SeqCst);
    }
}

static EVENT_LEDGER: Lazy<Mutex<EventLedger>> = Lazy::new(|| Mutex::new(EventLedger::default()));

fn pending_event_requests() -> Vec<ScanRequest> {
    EVENT_LEDGER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pending_requests()
}

fn event_watermark_is_pending(watermark: u64) -> bool {
    EVENT_LEDGER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .has_pending_through(watermark)
}

fn current_event_watermark() -> u64 {
    EVENT_LEDGER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .current_watermark()
}

fn acknowledge_event_watermark(watermark: u64) {
    EVENT_LEDGER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .acknowledge(watermark);
}

fn pending_event_batch() -> Option<EventBatch> {
    let requests = pending_event_requests();
    coalesce_event_requests(&requests).map(|(batch, _)| batch)
}

fn scan_request(reason: ScanReason) -> ScanRequest {
    scan_request_with_clock(reason, Instant::now)
}

fn scan_request_with_clock(reason: ScanReason, clock: impl FnOnce() -> Instant) -> ScanRequest {
    let mut ledger = EVENT_LEDGER.lock().unwrap_or_else(|e| e.into_inner());
    let arrived_at = clock();
    let event_watermark = if matches!(reason, ScanReason::Event) {
        ledger.record(arrived_at)
    } else {
        ledger.current_watermark()
    };
    ScanRequest {
        reason,
        arrived_at,
        event_watermark,
    }
}

#[cfg(test)]
fn scan_request_at_for_test(reason: ScanReason, arrived_at: Instant) -> ScanRequest {
    scan_request_with_clock(reason, || arrived_at)
}

#[derive(Debug, Clone, Default)]
pub struct RawFileSessionIdentity {
    pub sessions: Vec<crate::session::Session>,
    pub suppressed_conflict_ids: std::collections::HashSet<String>,
}

static LAST: Lazy<Mutex<Option<Arc<Snapshot>>>> = Lazy::new(|| Mutex::new(None));

// 只发送失效信号。跨线程不传行，SSE 仍从已授权的同一看板源读取最新完整帧。
static WINDOW_UPDATES: Lazy<tokio::sync::watch::Sender<()>> =
    Lazy::new(|| tokio::sync::watch::channel(()).0);

pub(crate) fn subscribe_window_updates() -> tokio::sync::watch::Receiver<()> {
    WINDOW_UPDATES.subscribe()
}

/// 比较逐窗展示事实，排除每拍自增的 revision 和瞬时 CPU。
fn window_display_changed(prev: Option<&Snapshot>, next: &Snapshot) -> bool {
    fn rows(
        snapshot: &Snapshot,
    ) -> impl Iterator<
        Item = (
            &super::opencode::OpenCodeWindow,
            &crate::session::Session,
            bool,
        ),
    > {
        let windows = &snapshot.opencode_windows;
        snapshot
            .data
            .sessions
            .iter()
            .filter_map(|row| windows.for_session(row).map(|w| (w, row, false)))
            .chain(windows.disconnected.iter().map(|(w, row)| (w, row, true)))
    }
    let mut old = prev.into_iter().flat_map(rows);
    for (w, row, disconnected) in rows(next) {
        let Some((prior, data, lost)) = old.next() else {
            return true;
        };
        if disconnected != lost
            || w.identity != prior.identity
            || w.session_id != prior.session_id
            || w.runtime_state_known != prior.runtime_state_known
            || w.summary_state != prior.summary_state
            || w.directory != prior.directory
            || row.status != data.status
            || row.title != data.title
            || row.last_message != data.last_message
            || row.last_message_role != data.last_message_role
            || row.last_activity_at != data.last_activity_at
            || row.project_name != data.project_name
            || row.project_path != data.project_path
        {
            return true;
        }
    }
    old.next().is_some()
}

static LAST_RAW_IDENTITY: Lazy<Mutex<RawFileSessionIdentity>> =
    Lazy::new(|| Mutex::new(RawFileSessionIdentity::default()));
static VERSION: AtomicU64 = AtomicU64::new(0);
/// 扫描纪元：只在**扫描启动**时自增（不是发布时），供 F5 判定「某次扫描是否晚于变更」
static SCAN_EPOCH: AtomicU64 = AtomicU64::new(0);
static MODE: Lazy<Mutex<Mode>> = Lazy::new(|| Mutex::new(Mode::Idle));

/// 进程级单调时钟起点（6.3）：所有持续时间判定共用这一时间基。
/// 只取一次起点，后续都用 `elapsed()`——不同 `Instant` 之间不能相减，统一基准后
/// 才能把「单调毫秒」存进原子量、放进结构体做比较。
static MONO_START: OnceLock<Instant> = OnceLock::new();

/// 进程内单调时钟（自本进程首次调用起）。
/// **持续时间判定只允许用它**：Cadence 降档防抖、在看心跳 TTL、补扫超时窗口、
/// hang 看门狗。墙上时间（[`wall_ms`]）只用于日志与 UI 展示（`scannedAtMs`/stats）。
pub(crate) fn mono_now() -> Duration {
    MONO_START.get_or_init(Instant::now).elapsed()
}

/// 单调毫秒（原子量存储用）：0 预留给「未设置 / 无在飞扫描」哨兵，故下限为 1。
/// 进程运行超过 u64 毫秒（约 5.8 亿年）才会截断，不在现实范围。
fn mono_now_ms() -> u64 {
    (mono_now().as_millis() as u64).max(1)
}

/// 单个窗口的可见性心跳状态：是否在看 + 最近一次心跳时刻（单调时钟）
#[derive(Debug, Clone, Copy)]
struct WatchState {
    watching: bool,
    last_seen: Duration,
}

/// 「有人在看」按**窗口**记账：window label → (watching, last_seen)。
/// 主窗与宠物浮窗是两个 WebView，却共用同一个后端状态：单窗退出（浮窗收起 / 主窗失焦）
/// 不得清掉另一窗的在看状态，也不能用一个布尔/时间戳表示
static WATCH_STATE: Lazy<Mutex<std::collections::HashMap<String, WatchState>>> =
    Lazy::new(|| Mutex::new(std::collections::HashMap::new()));

/// 唤醒通道发送端。**不再是 `OnceLock`**（6.1）：工作线程重启必须能换 sender，
/// 因此用「可替换槽」——取用时短暂加锁后克隆，发送不持锁；重启时旧 sender 取出即丢弃，
/// 旧 worker（若还活着）的 `recv` 立刻返回 Disconnected 并自行退出。
static WORKER_TX: Lazy<Mutex<Option<mpsc::Sender<ScanRequest>>>> = Lazy::new(|| Mutex::new(None));
/// 工作线程代次（每次 spawn +1）：心跳只有**当前代次**能续期——僵尸线程不得为接管者续命
static WORKER_GEN: AtomicU64 = AtomicU64::new(0);
/// 代次交接、扫描准入和 worker 状态副作用共用的线性化门闩。
/// 实际扫描与等待均不持锁；长扫描由 IN_FLIGHT 表示，避免 supervisor 强行接管。
static WORKER_EXECUTION: Lazy<Mutex<()>> = Lazy::new(|| Mutex::new(()));
/// 工作线程心跳（**单调**毫秒）：每圈与每次等待切片刷新；0 = 尚无心跳（视为已过期）
static WORKER_HEARTBEAT_MS: AtomicU64 = AtomicU64::new(0);
/// 仍存活的工作线程数（线程体进出记账）。接管时旧代可能暂时阻塞未退出，但只有当前代有执行权。
static WORKERS_ALIVE: AtomicUsize = AtomicUsize::new(0);
/// supervisor 累计重启次数（诊断/单测）
static WORKER_RESTARTS: AtomicU64 = AtomicU64::new(0);
/// `start()` 幂等闩（原先靠 `TX.set` 判重；通道可替换后改用独立闩）
static STARTED: AtomicBool = AtomicBool::new(false);
static IN_FLIGHT: AtomicBool = AtomicBool::new(false);
/// 没有常驻 worker 时，去重动作 fallback 扫描线程的启动闩。
static FALLBACK_SCAN_LAUNCHED: AtomicBool = AtomicBool::new(false);
/// 在飞扫描的起始时刻（**单调**毫秒）；0 = 无在飞扫描。看门狗据此判定疑似 hang
static SCAN_STARTED_MS: AtomicU64 = AtomicU64::new(0);
/// 进程内累计真实扫描次数（R1 断言「批量只扫一次」与 R4 stats.total 的数据源）
static SCANS_TOTAL: AtomicU64 = AtomicU64::new(0);
static ACTION_SCANS_TOTAL: AtomicU64 = AtomicU64::new(0);
static EVENT_SCANS_TOTAL: AtomicU64 = AtomicU64::new(0);
static PERIODIC_SCANS_TOTAL: AtomicU64 = AtomicU64::new(0);
static COLD_START_SCANS_TOTAL: AtomicU64 = AtomicU64::new(0);
static CONSECUTIVE_WORKER_FAILURES: AtomicU64 = AtomicU64::new(0);
static RETRY_BACKOFF_UNTIL_MS: AtomicU64 = AtomicU64::new(0);
static LAST_SCAN_DURATION_MS: AtomicU64 = AtomicU64::new(0);
const MUTATION_WAIT_SAMPLE_CAPACITY: usize = 128;
static MUTATION_WAIT_SAMPLES_MS: Lazy<Mutex<VecDeque<u64>>> =
    Lazy::new(|| Mutex::new(VecDeque::new()));
static STATS_FILE_LOCK: Lazy<Mutex<()>> = Lazy::new(|| Mutex::new(()));
static STATS_WRITE_SEQUENCE: AtomicU64 = AtomicU64::new(0);
static PROCESS_RUN_ID: Lazy<String> =
    Lazy::new(|| format!("{}-{:032x}", std::process::id(), rand::random::<u128>()));
static PROCESS_TARGET: Lazy<Option<String>> = Lazy::new(|| {
    std::env::current_exe()
        .ok()
        .map(|path| path.to_string_lossy().into_owned())
});
/// 最近一次补扫超时时刻（**单调**毫秒）；0 = 从未超时。30s 内 `scan_bus_status.degraded` 为真
static LAST_TIMEOUT_MS: AtomicU64 = AtomicU64::new(0);

/// 执行权门闩不保护可变堆数据；若持锁操作 panic，取回 guard 并清 poison 即可安全继续。
fn worker_execution_guard() -> MutexGuard<'static, ()> {
    match WORKER_EXECUTION.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            let guard = poisoned.into_inner();
            WORKER_EXECUTION.clear_poison();
            log::error!("scan_bus: worker execution gate poisoned; recovered guard");
            guard
        }
    }
}

/// 在当前 worker 代次下串行执行短状态操作；接管先取得门闩时，旧代操作被拒绝。
fn with_worker_generation<T>(gen: u64, action: impl FnOnce() -> T) -> Option<T> {
    let _guard = worker_execution_guard();
    (WORKER_GEN.load(Ordering::SeqCst) == gen).then(action)
}

fn worker_heartbeat_is_stale() -> bool {
    let heartbeat_ms = WORKER_HEARTBEAT_MS.load(Ordering::SeqCst);
    heartbeat_ms == 0 || mono_now_ms().saturating_sub(heartbeat_ms) >= WORKER_HEARTBEAT_STALE_MS
}

/// 与扫描准入共享门闩的交接点。扫描在飞时不执行交接闭包，下一次 supervisor 巡检重试。
fn try_worker_handoff<T>(handoff: impl FnOnce() -> T) -> Option<T> {
    let _guard = worker_execution_guard();
    if IN_FLIGHT.load(Ordering::SeqCst) || !worker_heartbeat_is_stale() {
        return None;
    }
    Some(handoff())
}

struct ScanFlight {
    started_ms: u64,
    epoch: u64,
}

impl Drop for ScanFlight {
    fn drop(&mut self) {
        let _guard = worker_execution_guard();
        IN_FLIGHT.store(false, Ordering::SeqCst);
        SCAN_STARTED_MS.store(0, Ordering::SeqCst);
    }
}

enum ScanAdmission {
    Started(ScanFlight),
    Busy,
    Stale,
}

/// 单飞准入与代次交接的共同线性化点。epoch 只在真正取得扫描权时递增。
fn try_start_scan(expected_generation: Option<u64>) -> ScanAdmission {
    let guard = worker_execution_guard();
    if expected_generation.is_some_and(|gen| WORKER_GEN.load(Ordering::SeqCst) != gen) {
        return ScanAdmission::Stale;
    }
    if IN_FLIGHT.load(Ordering::SeqCst) {
        return ScanAdmission::Busy;
    }

    IN_FLIGHT.store(true, Ordering::SeqCst);
    let started_ms = mono_now_ms();
    SCAN_STARTED_MS.store(started_ms, Ordering::SeqCst);
    SCANS_TOTAL.fetch_add(1, Ordering::SeqCst);
    let epoch = SCAN_EPOCH.fetch_add(1, Ordering::SeqCst) + 1;
    drop(guard);

    #[cfg(test)]
    fire_scan_start_probe(epoch);

    ScanAdmission::Started(ScanFlight { started_ms, epoch })
}

/// 事件触发扫描的最小间隔上限（Away 档 30s 的间隔会让 hook 事件在 TTL 内等不到扫描）
const EVENT_MIN_GAP_CAP: Duration = Duration::from_secs(5);
const EVENT_BATCH_WINDOW: Duration = Duration::from_millis(500);
const EVENT_BATCH_DEADLINE: Duration = Duration::from_secs(5);
/// 等待在飞扫描的上限：超过后按最近快照降级返回，动作路径不被卡死的扫描拖住
const SCAN_WAIT_LIMIT: Duration = Duration::from_secs(5);
/// 看门狗阈值：在飞超过该时长视为疑似 hang（只告警，**不强杀**——清在飞位会放进
/// 第二份并发扫描，hang 需重启恢复，诊断口见 `scan_bus_status.degraded`）
const HANG_THRESHOLD_MS: u64 = 120_000;
/// 同一段 hang 的告警最小间隔
const HANG_ALERT_INTERVAL_MS: u64 = 120_000;
/// 补扫超时后的 degraded 诊断窗口（R3：超时后 30s 内 status.degraded 恒真）
const TIMEOUT_DEGRADED_WINDOW_MS: u64 = 30_000;
/// 工作线程心跳过期阈值（6.1）：超过该时长没刷新即视为线程已退出/僵死。
/// 必须显著大于单圈最长的**正常**阻塞——等待切片（[`HEARTBEAT_SLICE`]）保证按档位
/// 等待（Away 30s）期间心跳照常刷新，故「睡觉」不会被误判为死亡。
const WORKER_HEARTBEAT_STALE_MS: u64 = 10_000;
/// 工作线程等待唤醒的分片长度：每片前刷新心跳（1s 一次的代价只是一次原子写 + 一次 park）
const HEARTBEAT_SLICE: Duration = Duration::from_secs(1);
/// supervisor 巡检周期
const SUPERVISOR_PERIOD: Duration = Duration::from_secs(5);
/// 「有人在看」心跳的有效期（单调时钟判定）
const WATCH_TTL: Duration = Duration::from_secs(90);
/// 扫描轮次 panic 后的固定退避：连续 panic 时每轮至少间隔这么久（防 panic 风暴）
const PANIC_BACKOFF: Duration = Duration::from_millis(500);
/// walk 失败轮（超时/Busy/Spawn → 降级 Ok(None)）的固定退避（NEEDS_FIX Important-1）：
/// 与 panic 同型的有界重试节奏——过期 Event 批次会让 wait_event_batch 每圈立即
/// 放行，不退避就是每圈立即失败立即重试的风暴（实测 1.6s 内 84 万次）。
const WALK_FAILURE_BACKOFF: Duration = Duration::from_millis(500);
/// F1 门禁：panic 后最迟该时点必须已经发起下一次扫描
const RECOVERY_BOUND: Duration = Duration::from_secs(30);
/// 托盘无状态变化时的最长刷新间隔
const TRAY_REFRESH: Duration = Duration::from_secs(30);

pub fn version() -> u64 {
    VERSION.load(Ordering::SeqCst)
}

/// 当前扫描纪元（最近一次**启动**的扫描序号；无扫描为 0）。
/// 与 `version()` 的区别：epoch 覆盖失败/未发布的扫描，且先于发布可见。
///
/// 递增点 = `scan_once` 赢得单飞后、任何读取之前，因此「纪元 > 门槛」等价于
/// 「该扫描启动于门槛捕获之后」——F5 变更结算正是用这个等价式（见 [`MutationScan`]，
/// 门槛必须在变更写入全部完成之后捕获）。
pub fn scan_epoch() -> u64 {
    SCAN_EPOCH.load(Ordering::SeqCst)
}

/// 进程内真实扫描次数（每次真正启动的 scan_once 计一次）
pub fn scan_total() -> u64 {
    SCANS_TOTAL.load(Ordering::SeqCst)
}

pub fn snapshot() -> Option<Arc<Snapshot>> {
    LAST.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// 读取完整已发布快照；冷启动无快照时等待首次成功发布。
///
/// 返回 `Arc` 而非克隆 data，让 DTO 层同时消费同一 Arc 内的行与冻结身份，
/// 避免「先取 data、再另取身份」跨越发布代次。
pub fn current_snapshot_or_arc() -> Arc<Snapshot> {
    current_snapshot_or_scan()
}

pub fn mode() -> Mode {
    *MODE.lock().unwrap_or_else(|e| e.into_inner())
}

/// NQ 生产候选的**候选短路**（Task 1 · 步骤 4 / 设计 §7）。
///
/// 候选运行态下：
/// - 通用扫描工作线程**根本不启动**（`lib.rs` 启动期按
///   `codex_native_queue_identity::established()` 跳过 `scan_bus::start`）；
/// - 但 `ensure_fresh` 在 sender 缺席时仍能启动**通用 fallback**，
///   `current_snapshot_or_scan` 也会冷启动一次全量扫描——两者都会**打开 B 线程
///   与其它工具历史**（正是要切断的旁路）。
///
/// 因此本短路在**计数、walk、发布之前**返回**内存 A-only 视图**：
/// - 有可信 A → 返回只含 A 的 `SessionsResponse`；
/// - 无可信 A → 返回**空且 degraded**（受限视图，不借普通缓存）。
///
/// 纪律：
/// - **不改变**真实 `epoch` / `scan_total`（不制造「发生过扫描」的证据）；
/// - **不**制造 mutation 已应用证据；
/// - **不**返回之前的普通缓存（raw identity 路径也不许回落到旧通用缓存）；
/// - **零**通用扫描轮次、**零**其它历史打开。
#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope"
    )
))]
fn nq_candidate_a_only_view() -> Option<crate::session::SessionsResponse> {
    crate::remote::codex_native_queue_identity::established()
        .map(|runtime| runtime.locator.a_session_source())
}

/// 该快照是否为「候选 A-only 受限视图」（degraded 且无 epoch 推进）。
#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope"
    )
))]
fn nq_candidate_snapshot() -> Arc<Snapshot> {
    let data = nq_candidate_a_only_view().unwrap_or(crate::session::SessionsResponse {
        sessions: Vec::new(),
        total_count: 0,
        waiting_count: 0,
    });
    let degraded = crate::remote::codex_native_queue_identity::established().is_none();
    Arc::new(Snapshot {
        version: 1,
        epoch: scan_epoch(),
        mode: mode(),
        degraded,
        scanned_at: Instant::now(),
        data,
        relay_observations: Vec::new(),
        opencode_windows: Default::default(),
        window_creations: std::collections::HashMap::new(),
    })
}

/// NQ 候选态是否成立（Windows 候选运行态已建立）。
#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope"
    )
))]
fn nq_candidate_active() -> bool {
    crate::remote::codex_native_queue_identity::established().is_some()
}

/// 原生队列家族未编入（普通 Windows debug/release、非 Windows）：恒非候选。
///
/// 这是编译期事实而非运行态判断——家族未编入时不存在「候选运行态」。
#[cfg(not(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope"
    )
)))]
fn nq_candidate_active() -> bool {
    false
}

/// 无快照时等待首次成功发布；成功空列表与「初始化尚未完成」由 snapshot 是否存在区分。
fn current_snapshot_or_scan() -> Arc<Snapshot> {
    // Task 1 · 步骤 4：候选态**零通用扫描**——直接返回内存 A-only 视图。
    #[cfg(all(
        windows,
        debug_assertions,
        any(
            feature = "native-queue-phase1-candidate",
            feature = "native-queue-reader-tests",
            feature = "native-queue-e2e",
            feature = "windows-codex-dev-scope"
        )
    ))]
    if nq_candidate_active() {
        return nq_candidate_snapshot();
    }
    loop {
        if let Some(s) = snapshot() {
            return s;
        }
        if !IN_FLIGHT.load(Ordering::SeqCst) {
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                scan_once(ScanReason::ColdStart)
            })) {
                Ok(s) if !s.degraded => return s,
                Ok(_) => {}
                Err(e) => {
                    log::error!("scan_bus: 冷启动首扫 panic，等待下一次成功发布（{e:?}）");
                    std::thread::sleep(PANIC_BACKOFF);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

pub fn current_or_scan() -> SessionsResponse {
    current_snapshot_or_scan().data.clone()
}

/// 候选 `/file` 专用：返回去重、白名单过滤与 CLI/Desktop 抑制前的原始会话身份集（冷启动时触发首扫）。
pub fn current_or_scan_raw_identity() -> RawFileSessionIdentity {
    // Task 1 · 步骤 4：候选态**不回落到之前的普通缓存**（那会带出 B / 其它工具
    // 身份）。raw identity 路径返回**空集**：A-only 视图不含其它工具原始身份。
    #[cfg(windows)]
    if nq_candidate_active() {
        return RawFileSessionIdentity::default();
    }
    let _ = current_snapshot_or_scan();
    LAST_RAW_IDENTITY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// 看板专用：从同一份 Arc 一次性取出行、冻结身份和版本；不触发动作补扫。
pub fn current_board_snapshot() -> RemoteSessionSnapshot {
    let snapshot = current_snapshot_or_arc();
    RemoteSessionSnapshot {
        data: snapshot.data.clone(),
        opencode_windows: snapshot.opencode_windows.clone(),
        window_creations: snapshot.window_creations.clone(),
        version: snapshot.version,
    }
}

/// 读取版本化快照；DTO 的元数据与 data 从同一个 Arc 拷贝。
pub fn current_snapshot_read() -> SnapshotRead {
    let snapshot = current_snapshot_or_scan();
    SnapshotRead {
        opencode_windows: snapshot.opencode_windows.clone(),
        version: snapshot.version,
        epoch: snapshot.epoch,
        mode: snapshot.mode,
        degraded: snapshot.degraded,
        data: snapshot.data.clone(),
    }
}

/// NQ 生产候选（P1-1）：以 A 专用源构造桌面首屏快照读载荷。
///
/// 候选运行态下扫描总线工作线程根本不启动（`lib.rs` 启动期按
/// `codex_native_queue_identity::established()` 跳过 `scan_bus::start`），没有也不
/// 允许有已发布快照——因此这里不读缓存、不补扫：`data` 就是已批准的线程 A。
/// `version` 取 1，与 SSE 首帧的 A 分支（`board_frame`）同口径，
/// 使前端版本仲裁把首帧当作有效版本；`epoch` 读总线真实纪元（候选态恒 0，
/// 不伪造扫描发生）；`degraded = false` 表示「A 源已建立且完整」，不是降级空产物。
pub fn nq_candidate_snapshot_read(data: SessionsResponse) -> SnapshotRead {
    SnapshotRead {
        opencode_windows: Default::default(),
        version: 1,
        epoch: scan_epoch(),
        mode: mode(),
        degraded: false,
        data,
    }
}

struct FallbackScanLaunchGuard;

impl Drop for FallbackScanLaunchGuard {
    fn drop(&mut self) {
        FALLBACK_SCAN_LAUNCHED.store(false, Ordering::SeqCst);
    }
}

/// 没有可用 worker sender 时启动一个去重的后台动作扫描。
fn spawn_fallback_scan(reason: ScanReason) -> bool {
    // Task 1 · 步骤 4：候选态**零通用扫描**——sender 缺席时的 fallback 绝不能
    // 启动（它会打开 B 线程与其它工具历史）。
    if nq_candidate_active() {
        return false;
    }
    if IN_FLIGHT.load(Ordering::SeqCst)
        || FALLBACK_SCAN_LAUNCHED
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
    {
        return false;
    }
    let spawn = std::thread::Builder::new()
        .name("tuvis-fallback-scan".into())
        .spawn(move || {
            let _launch = FallbackScanLaunchGuard;
            if let Err(e) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                scan_once(reason);
            })) {
                log::error!("scan_bus: fallback 扫描 panic（{e:?}）");
            }
        });
    match spawn {
        Ok(_) => true,
        Err(e) => {
            FALLBACK_SCAN_LAUNCHED.store(false, Ordering::SeqCst);
            log::error!("scan_bus: 无法启动 fallback 扫描线程（{e}）");
            false
        }
    }
}

/// 安排一次动作补扫：优先使用常驻 worker；sender 不存在或已断开时走单飞后台 fallback。
fn request_fresh_scan() {
    // Task 1 · 步骤 4：候选态**不请求补扫**（候选没有通用扫描可补）。
    if nq_candidate_active() {
        return;
    }
    if IN_FLIGHT.load(Ordering::SeqCst) {
        return;
    }
    let request = scan_request(ScanReason::Action);
    if let Some(tx) = scan_tx() {
        if tx.send_request(request).is_ok() {
            return;
        }
        log::warn!("scan_bus: Action sender 已断开，改由 fallback 线程补扫");
    }
    let _ = spawn_fallback_scan(ScanReason::Action);
}

/// 动作路径：快照龄超过 max_age → 请求补扫并在统一 deadline 内等待，超时返回降级快照。
/// degraded 快照（空/上次超时产物）**永远不算新鲜**，必须重新补扫。
pub fn ensure_fresh(max_age: Duration, wait: Duration) -> Arc<Snapshot> {
    // Task 1 · 步骤 4：候选态**零通用扫描**——直接返回内存 A-only 视图，
    // 绝不请求补扫、绝不启动 fallback、绝不等待通用快照。
    #[cfg(all(
        windows,
        debug_assertions,
        any(
            feature = "native-queue-phase1-candidate",
            feature = "native-queue-reader-tests",
            feature = "native-queue-e2e",
            feature = "windows-codex-dev-scope"
        )
    ))]
    if nq_candidate_active() {
        return nq_candidate_snapshot();
    }
    let deadline = Instant::now() + wait;
    if let Some(s) = snapshot() {
        if !s.degraded && s.scanned_at.elapsed() <= max_age {
            return s;
        }
    }
    request_fresh_scan();
    loop {
        if let Some(s) = snapshot() {
            if !s.degraded && s.scanned_at <= deadline && s.scanned_at.elapsed() <= max_age {
                return s;
            }
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        std::thread::sleep(remaining.min(Duration::from_millis(20)));
    }
    // 超时：记录 30s 诊断窗口，返回 degraded 快照（applied/调用方不得当新鲜用）
    note_timeout();
    degraded_snapshot()
}

/// 动作后补扫（F03 停后复核）：等待一份**启动晚于 `barrier_epoch`** 且非 degraded
/// 的快照。与 [`ensure_fresh`] 的差别：
/// - 不按 `scanned_at` 龄短就复用旧快照——barrier 之前的快照即使刚扫完也不算
///   「本次动作之后启动的扫描」，不能作为「刚才的 Esc 已让回合停」的证据；
/// - 判据是 `snapshot.epoch > barrier_epoch && !degraded`（epoch 在扫描**启动**时
///   递增，严格大于 barrier 才保证该扫描在动作之后启动）。
///
/// 超时返回 degraded 快照（调用方必须按 Held 处理，不得当停证据）。
#[cfg_attr(test, allow(dead_code))]
pub(crate) fn ensure_fresh_after(barrier_epoch: u64, wait: Duration) -> Arc<Snapshot> {
    let deadline = Instant::now() + wait;
    if let Some(s) = snapshot() {
        if !s.degraded && s.epoch > barrier_epoch {
            return s;
        }
    }
    request_fresh_scan();
    let mut last_request = Instant::now();
    loop {
        if let Some(s) = snapshot() {
            if !s.degraded && s.epoch > barrier_epoch {
                return s;
            }
        }
        // 已发布快照仍是 barrier 前产物且当前无在飞扫描（上一次补扫已结束或被
        // 前置的在飞扫描挡回）→ 限频再请求一次；epoch 只在扫描**启动**时递增，
        // 新扫描必然越过 barrier。
        if !IN_FLIGHT.load(Ordering::SeqCst) && last_request.elapsed() >= Duration::from_millis(100)
        {
            request_fresh_scan();
            last_request = Instant::now();
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        std::thread::sleep(remaining.min(Duration::from_millis(20)));
    }
    note_timeout();
    degraded_snapshot()
}

/// 同步执行一次扫描并发布快照（F5：命令层的展示变更必须立即反映，不等档位周期）。
/// 与周期扫描共用同一把单飞：并发时等待现有扫描完成，不会产生第二份快照。
pub fn scan_now_blocking() -> Arc<Snapshot> {
    // Task 1 · 步骤 4：候选态**零通用扫描**。
    #[cfg(all(
        windows,
        debug_assertions,
        any(
            feature = "native-queue-phase1-candidate",
            feature = "native-queue-reader-tests",
            feature = "native-queue-e2e",
            feature = "windows-codex-dev-scope"
        )
    ))]
    if nq_candidate_active() {
        return nq_candidate_snapshot();
    }
    scan_once(ScanReason::Action)
}

/// 变更后补扫的结果。`applied=false` = 等待在飞扫描超时，返回的是**变更前**的
/// 旧快照：调用方不得按成功展示（R1），但可照常刷新缓存等下轮扫描。
///
/// F5（2026-10-31 定案，复核 R-2 修正）：`gate_epoch` 是「变更已反映」的**门槛纪元**，
/// 必须由调用方在**全部变更写入完成之后**捕获（见 [`scan_epoch`]）。
/// `scan_epoch` 在扫描**启动**时递增、先于任何读取，所以
/// 「epoch > 门槛」⟺「该扫描启动于写入完成之后」⟹「它读到的一定含本次变更」。
///
/// 为什么不能在命令入口捕获（旧口径）：入口捕获到的门槛**更小**，于是「入口之后、
/// 写入完成之前」启动的那次扫描（epoch 已越过门槛）会被放行——它读的是旧状态，
/// applied=false 的降级路径上前端却据「epoch > 门槛」清 pending 并写入它的旧载荷，
/// 卡片/未读态当场复活。门槛取晚不取早：偏保守只会多等一次扫描（有界 10s 收口），
/// 偏松则直接错。
#[derive(Debug, Clone)]
pub struct MutationScan {
    pub snapshot: Arc<Snapshot>,
    pub applied: bool,
    pub gate_epoch: u64,
}

fn mutation_snapshot_is_applied(snapshot: &Snapshot, gate_epoch: u64) -> bool {
    !snapshot.degraded && snapshot.epoch > gate_epoch
}

/// 动作 deadline 到期或候选快照不满足成功谓词时，若最新快照仍不足以证明变更已反映，
/// 保持 pending 交给前端 epoch waiter，并请求下一次 Action 收敛。
fn mutation_timeout_result(gate_epoch: u64) -> MutationScan {
    if let Some(current) = snapshot() {
        if mutation_snapshot_is_applied(&current, gate_epoch) {
            return MutationScan {
                snapshot: current,
                applied: true,
                gate_epoch,
            };
        }
    }
    note_timeout();
    request_scan(ScanReason::Action);
    MutationScan {
        snapshot: degraded_snapshot(),
        applied: false,
        gate_epoch,
    }
}

/// 变更后的补扫（R1）：先**有界**等待当前在飞扫描结束，再执行一次在变更之后
/// 启动的扫描。
///
/// 为什么必须等：在飞扫描可能在变更写入前就已读取隐藏集合/已读池，它发布的快照
/// 不含本次变更；直接 scan_once 会等它并返回这份**旧**快照，命令报成功但卡片仍在。
/// 等待期间若有别的线程抢先发起扫描，那次扫描同样在变更之后启动，结果可用。
///
/// `gate_epoch` 由调用方在**全部变更完成之后**捕获并原样回带（见 [`MutationScan`]）：
/// 超时路径下前端以「epoch > 门槛」的快照事件作为变更已反映的凭据。
pub fn scan_after_mutation(wait: Duration, gate_epoch: u64) -> MutationScan {
    let started = Instant::now();
    let result = scan_after_mutation_inner(wait, gate_epoch);
    record_mutation_wait_sample_ms(started.elapsed().as_millis() as u64);
    #[cfg(not(test))]
    refresh_stats_runtime_file();
    result
}

fn scan_after_mutation_inner(wait: Duration, gate_epoch: u64) -> MutationScan {
    // Task 1 · 步骤 4：候选态对 mutation 返回**未应用**且**不自旋、不发补扫**。
    // 候选的通用扫描根本不存在（工作线程不启动），因此「变更已反映」在候选态
    // 永远不可证——如实返回 `applied=false`，不借普通缓存冒充已应用。
    #[cfg(all(
        windows,
        debug_assertions,
        any(
            feature = "native-queue-phase1-candidate",
            feature = "native-queue-reader-tests",
            feature = "native-queue-e2e",
            feature = "windows-codex-dev-scope"
        )
    ))]
    if nq_candidate_active() {
        return MutationScan {
            snapshot: nq_candidate_snapshot(),
            applied: false,
            gate_epoch,
        };
    }
    let deadline = Instant::now() + wait;
    loop {
        if let Some(current) = snapshot() {
            if mutation_snapshot_is_applied(&current, gate_epoch) {
                return MutationScan {
                    snapshot: current,
                    applied: true,
                    gate_epoch,
                };
            }
        }
        if !IN_FLIGHT.load(Ordering::SeqCst) {
            break;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            log::warn!("scan_bus: 变更后等待到达调用方 deadline，返回 applied=false");
            return mutation_timeout_result(gate_epoch);
        }
        std::thread::sleep(remaining.min(Duration::from_millis(10)));
    }
    #[cfg(test)]
    fire_mutation_idle_probe();

    if Instant::now() >= deadline {
        return mutation_timeout_result(gate_epoch);
    }
    let candidate = scan_once_until(ScanReason::Action, deadline);
    if mutation_snapshot_is_applied(&candidate, gate_epoch) {
        return MutationScan {
            snapshot: candidate,
            applied: true,
            gate_epoch,
        };
    }
    log::warn!("scan_bus: 变更后候选快照为 degraded 或未越过 gate epoch，返回 applied=false");
    mutation_timeout_result(gate_epoch)
}

/// 事件唤醒（节流策略在扫描线程内统一处理）。
///
/// 6.1：工作线程重启期间旧通道可能已断开——发送失败**只 warn**（唤醒是可丢的加速信号，
/// 档位周期兜底），绝不阻塞调用方（事件轮询线程 / 命令线程）。
pub fn request_scan(reason: ScanReason) {
    let request = scan_request(reason);
    if let Some(tx) = scan_tx() {
        if tx.send_request(request).is_err() {
            log::warn!(
                "scan_bus: 唤醒通道已断开（工作线程重建中），本次唤醒丢弃: {:?}",
                reason
            );
        }
    }
}

/// 扫描唤醒发送端：生产 = 当前工作线程的通道（[`WORKER_TX`] 槽，可被 supervisor 替换）；
/// 测试可注入 `TEST_TX`（验证 ensure_fresh 等待路径，而无需真的启动扫描线程）。
/// `mpsc::Sender` 是 Clone 的：克隆后即脱离槽锁，发送不阻塞重启。
enum ScanSender {
    Worker(mpsc::Sender<ScanRequest>),
    #[cfg(test)]
    Test(mpsc::Sender<ScanReason>),
}

impl ScanSender {
    fn send_request(&self, request: ScanRequest) -> Result<(), ()> {
        match self {
            Self::Worker(tx) => tx.send(request).map_err(|_| ()),
            #[cfg(test)]
            Self::Test(tx) => tx.send(request.reason).map_err(|_| ()),
        }
    }
}

fn scan_tx() -> Option<ScanSender> {
    #[cfg(test)]
    if let Some(tx) = TEST_TX.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        return Some(ScanSender::Test(tx));
    }
    WORKER_TX
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .map(ScanSender::Worker)
}

/// 记录一次补扫超时（R3：30s 内 status.degraded 为真）。
/// 记账用单调毫秒：系统时间跳变不得拉长/缩短诊断窗口。
fn note_timeout() {
    LAST_TIMEOUT_MS.store(mono_now_ms(), Ordering::SeqCst);
}

/// 前端可见性心跳（窗口级）："有人在看" = 任一窗口可见且聚焦 / 浮窗展开；TTL 90s。
/// 返回本次调用是否构成**该窗口**的上升沿（false/过期/新窗口 → 在看）：
/// 命令层据此立即请求一次 Action 补扫——窗口重新聚焦时数据不必等下一个档位周期。
///
/// 窗口级语义（主窗 "main" 与宠物浮窗 "pet" 各记一份）：
/// * 同一窗口续期 → 不是上升沿；
/// * 某窗口首次在看 / 退出后重新在看 → 是上升沿（即使另一窗口一直在看：
///   「桌宠已展开时主窗重新聚焦」也必须刷新，旧口径会被宠物浮窗吞掉）；
/// * 单窗退订只删自己那份，其他窗口仍生效 → 总体仍在看；
/// * 过期窗口（心跳断供 > 90s）视同已退出，其重新上报算上升沿。
///
/// 判定在锁内「先算前值、改完再算后值」，并发心跳不会各自拿到一次边沿。
pub fn set_user_watching(window: &str, watching: bool) -> bool {
    set_user_watching_at(window, watching, mono_now())
}

/// 心跳记账内核；`now` 注入单调时钟，便于用纯 Duration 验证 TTL 边界。
fn set_user_watching_at(window: &str, watching: bool, now: Duration) -> bool {
    let mut map = WATCH_STATE.lock().unwrap_or_else(|e| e.into_inner());
    // 每次写入顺手修剪过期项：窗口数量固定（main/pet），但断供的窗口不该长期占着 map
    map.retain(|_, st| watch_fresh(st.last_seen, now));
    let before = map.get(window).map(|st| st.watching).unwrap_or(false);
    map.insert(
        window.to_string(),
        WatchState {
            watching,
            last_seen: now,
        },
    );
    !before && watching
}

/// 总体「有人在看」= 任一未过期窗口的心跳为 watching
fn user_watching() -> bool {
    user_watching_at(mono_now())
}

fn user_watching_at(now: Duration) -> bool {
    WATCH_STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .values()
        .any(|st| st.watching && watch_fresh(st.last_seen, now))
}

/// 心跳是否仍在 TTL 内（纯函数，单调 Duration）：恰满 90s 即过期。
/// 单调时钟下 `now >= last_seen`，saturating_sub 仅作纵深防御。
fn watch_fresh(last_seen: Duration, now: Duration) -> bool {
    now.saturating_sub(last_seen) < WATCH_TTL
}

/// 墙上时钟（毫秒）：**只**用于展示/排查（`scan-bus-snapshot.scannedAtMs`、stats 时间戳），
/// 不得参与任何持续时间判定——那是 [`mono_now`] 的职责。
fn wall_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// 远控在线口径：任一 SSE 连接在场，或最近 60s 有 API 请求（见 remote::is_online_now）
fn remote_online() -> bool {
    crate::remote::is_online_now()
}

/// 事件扫描的最小间隔：跟随时长档位，但不超过 5s。
/// Away 档 30s 的间隔太长——hook 事件 30s TTL 会过期，孤立事件必须把扫描提前。
pub(crate) fn event_min_gap(interval: Duration) -> Duration {
    interval.min(EVENT_MIN_GAP_CAP)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EventBatch {
    pub(crate) first_arrived: Instant,
    pub(crate) coalesce_deadline: Instant,
    pub(crate) deadline: Instant,
    pub(crate) event_watermark: u64,
}

/// 从当前 burst 提取首个 Event 的固定合批窗口；窗口外的请求保留供后续批次。
pub(crate) fn coalesce_event_requests(
    requests: &[ScanRequest],
) -> Option<(EventBatch, Vec<ScanRequest>)> {
    let mut events: Vec<_> = requests
        .iter()
        .copied()
        .filter(|request| matches!(request.reason, ScanReason::Event))
        .collect();
    events.sort_by_key(|request| request.arrived_at);
    let first = *events.first()?;
    let coalesce_deadline = first.arrived_at + EVENT_BATCH_WINDOW;
    let mut event_watermark = first.event_watermark;
    for request in events {
        if request.arrived_at < coalesce_deadline {
            event_watermark = event_watermark.max(request.event_watermark);
        }
    }
    let pending = requests
        .iter()
        .copied()
        .filter(|request| {
            !matches!(request.reason, ScanReason::Event) || request.arrived_at >= coalesce_deadline
        })
        .collect();
    Some((
        EventBatch {
            first_arrived: first.arrived_at,
            coalesce_deadline,
            deadline: first.arrived_at + EVENT_BATCH_DEADLINE,
            event_watermark,
        },
        pending,
    ))
}

/// 批次实际期限：最小间隔和 500ms 窗口决定最早扫描时刻，首事件的 5 秒 deadline 限制最晚时刻。
pub(crate) fn event_batch_due_at(
    batch: &EventBatch,
    last_scan_completed: Instant,
    interval: Duration,
) -> Instant {
    let min_gap_at = last_scan_completed + event_min_gap(interval);
    batch.coalesce_deadline.max(min_gap_at).min(batch.deadline)
}

/// Event 批等待：按首事件的 500ms 窗口与 5 秒 deadline 等待新请求；Action 等非 Event
/// 请求立即中断。通道消息只作唤醒，批成员和 watermark 以 EventLedger 的请求时间为准。
fn wait_event_batch(
    rx: &mpsc::Receiver<ScanRequest>,
    mut batch: EventBatch,
    last_scan_completed: Instant,
    interval: Duration,
    gen: u64,
) -> Option<ScanRequest> {
    loop {
        if !worker_is_current(gen) || !event_watermark_is_pending(batch.event_watermark) {
            return None;
        }
        let due_at = event_batch_due_at(&batch, last_scan_completed, interval);
        let remaining = due_at.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            let latest = pending_event_batch()?;
            if latest.first_arrived != batch.first_arrived {
                return None;
            }
            return Some(ScanRequest {
                reason: ScanReason::Event,
                arrived_at: latest.first_arrived,
                event_watermark: latest.event_watermark,
            });
        }
        if !heartbeat(gen) {
            return None;
        }
        match rx.recv_timeout(remaining.min(HEARTBEAT_SLICE)) {
            Ok(request) if matches!(request.reason, ScanReason::Event) => {
                let latest = pending_event_batch()?;
                if latest.first_arrived != batch.first_arrived {
                    return None;
                }
                batch = latest;
            }
            Ok(request) => {
                return Some(ScanRequest {
                    reason: request.reason,
                    arrived_at: request.arrived_at,
                    event_watermark: request.event_watermark.max(batch.event_watermark),
                });
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => return None,
        }
    }
}

/// burst 合并后的扫描原因（R9）：通道里积压的唤醒一并吞掉时，若其中含 Action，
/// 本轮必须记 Action（stats 对账不再误标 Event）；其次取第一个非 Event 原因；
/// 纯 Event 或空 burst 保持原原因。
fn burst_scan_reason(primary: ScanReason, burst: &[ScanReason]) -> ScanReason {
    if burst.iter().any(|r| matches!(r, ScanReason::Action)) {
        return ScanReason::Action;
    }
    burst
        .iter()
        .find(|r| !matches!(r, ScanReason::Event))
        .copied()
        .unwrap_or(primary)
}

/// 单飞扫描：并发调用者等待同一次扫描（返回同一快照）
fn scan_once(reason: ScanReason) -> Arc<Snapshot> {
    scan_once_with_limit(reason, SCAN_WAIT_LIMIT)
}

/// 单飞内核；等待上限参数化（测试用短上限验证「超时降级」而不真等 5s）。
///
/// 超时语义：返回最近快照的降级副本（无快照则空响应快照，**不发布**、不推进版本）；
/// 在飞位保持不动——清位会让等待方又抢到单飞，并发产生第二份扫描。
fn scan_once_with_limit(reason: ScanReason, wait_limit: Duration) -> Arc<Snapshot> {
    scan_once_authorized_until(reason, Instant::now() + wait_limit, None, None)
        .expect("非 worker 扫描没有 generation，不能被执行权检查拒绝")
}

/// 按调用方已创建的绝对 deadline 等待单飞；不在嵌套调用处重新起算等待上限。
fn scan_once_until(reason: ScanReason, deadline: Instant) -> Arc<Snapshot> {
    scan_once_authorized_until(reason, deadline, None, None)
        .expect("非 worker 扫描没有 generation，不能被执行权检查拒绝")
}

/// worker 扫描额外携带 generation；接管先发生时返回 None，不能用降级快照伪装成已执行。
fn scan_once_for_worker(
    reason: ScanReason,
    gen: u64,
    event_watermark: u64,
) -> Option<Arc<Snapshot>> {
    scan_once_authorized_until(
        reason,
        Instant::now() + SCAN_WAIT_LIMIT,
        Some(gen),
        Some(event_watermark),
    )
}

/// 所有扫描入口共用的单飞内核。deadline 在外层创建时可原样传入，确保嵌套等待不重置。
fn scan_once_authorized_until(
    reason: ScanReason,
    deadline: Instant,
    expected_generation: Option<u64>,
    event_watermark: Option<u64>,
) -> Option<Arc<Snapshot>> {
    scan_once_authorized_until_impl(
        reason,
        deadline,
        expected_generation,
        event_watermark,
        walk_budget::SCAN_WALK_BUDGET,
    )
}

/// 单测用：预算参数注入（NEEDS_FIX Important-4——取消全局预算覆写缝，
/// 预算走参数，杜绝跨用例互抢）。
#[cfg(test)]
fn scan_once_with_walk_budget_for_test(
    reason: ScanReason,
    wait_limit: Duration,
    walk_budget: Duration,
) -> Arc<Snapshot> {
    scan_once_authorized_until_impl(reason, Instant::now() + wait_limit, None, None, walk_budget)
        .expect("非 worker 扫描没有 generation，不能被执行权检查拒绝")
}

/// 单飞内核实现（预算参数化；生产入口用 [`walk_budget::SCAN_WALK_BUDGET`]）。
fn scan_once_authorized_until_impl(
    reason: ScanReason,
    deadline: Instant,
    expected_generation: Option<u64>,
    event_watermark: Option<u64>,
    walk_budget: Duration,
) -> Option<Arc<Snapshot>> {
    // Task 1 · 步骤 4：候选态在**计数、walk、发布之前**短路——返回内存 A-only
    // 视图（无可信 A 时空且 degraded）。真实 `epoch` / `scan_total` **不**变化，
    // 不制造「发生过扫描」的证据。
    #[cfg(all(
        windows,
        debug_assertions,
        any(
            feature = "native-queue-phase1-candidate",
            feature = "native-queue-reader-tests",
            feature = "native-queue-e2e",
            feature = "windows-codex-dev-scope"
        )
    ))]
    if nq_candidate_active() {
        return Some(nq_candidate_snapshot());
    }
    let flight = match try_start_scan(expected_generation) {
        ScanAdmission::Started(flight) => {
            record_scan_reason(reason);
            flight
        }
        ScanAdmission::Stale => return None,
        ScanAdmission::Busy => {
            while IN_FLIGHT.load(Ordering::SeqCst) {
                if Instant::now() >= deadline {
                    log::warn!("scan_bus: 等待在飞扫描到达调用方 deadline，按最近的降级快照返回");
                    note_timeout();
                    return Some(degraded_snapshot());
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            if expected_generation.is_some_and(|gen| !worker_is_current(gen)) {
                return None;
            }
            match snapshot() {
                Some(s) => return Some(s),
                // 上一次扫描在首次发布前 panic：重新竞争单飞；失效 worker 会在准入处退出。
                None => {
                    return scan_once_authorized_until_impl(
                        reason,
                        deadline,
                        expected_generation,
                        event_watermark,
                        walk_budget,
                    )
                }
            }
        }
    };
    let started_ms = flight.started_ms;
    let epoch = flight.epoch;
    let captured_event_watermark = event_watermark.unwrap_or_else(current_event_watermark);
    let _flight = flight;
    let started = Instant::now();
    // 发现②加固（2026-11-16 真机证据：scan_bus 扫描线 readdir 楔死 getdirentries
    // 数分钟）：FS 遍历装进请求级死线（见 walk_budget::SCAN_WALK_BUDGET 注）。
    // 超时/Busy → 本轮按「无新数据」处理：不发布新快照（上一轮缓存结果保留）、
    // 记 degraded 诊断窗口，worker 继续节拍；卡住的遍历线程 detached 保留
    // （内核操作不可中断，自愈完成后自行释放计数）。
    let scanned = match walk_budget::run_bounded("scan-bus", walk_budget, scan_walk_walker()) {
        Ok(scanned) => scanned,
        Err(failure) => {
            match failure {
                WalkError::Panicked(payload) => std::panic::resume_unwind(payload),
                WalkError::TimedOut(t) => log::warn!(
                    "scan_bus: 扫描遍历超预算（线 {}，预算 {:?}），本轮按「无新数据」处理，保留上一轮快照",
                    t.name,
                    t.budget
                ),
                WalkError::Busy => log::warn!(
                    "scan_bus: 在飞 FS 遍历达上限（许可 {}/8 或 detached 线程 {}/6），本轮跳过（快失败，不无限堆积）",
                    walk_budget::active_walks(),
                    walk_budget::detached_walk_threads()
                ),
                WalkError::Spawn(e) => log::warn!(
                    "scan_bus: 遍历线程启动失败（{e}），本轮按「无新数据」处理"
                ),
            }
            note_timeout();
            let duration = started.elapsed();
            LAST_SCAN_DURATION_MS.store(duration.as_millis() as u64, Ordering::Relaxed);
            return Some(degraded_snapshot());
        }
    };
    // 提交段在**等待线程**执行（单飞内串行）；超时的 detached 旧线程只持有
    // 纯遍历产物 WalkedScan 与随行冻结的身份，自愈恢复后无处提交（Important-2
    // 结构保证）。身份从扫描行产生时一路透传，发布阶段绝不重查 pid。
    let (walked, frozen_window_creations) = scanned.into_parts();
    let raw_identity = RawFileSessionIdentity {
        sessions: walked.raw_sessions.clone(),
        suppressed_conflict_ids: walked.suppressed_conflict_ids.clone(),
    };
    let windows = walked.opencode_windows.clone();
    let data = super::get_all_sessions_commit(walked);
    *LAST_RAW_IDENTITY.lock().unwrap_or_else(|e| e.into_inner()) = raw_identity;
    let duration = started.elapsed();
    LAST_SCAN_DURATION_MS.store(duration.as_millis() as u64, Ordering::Relaxed);
    let snap = publish(data, frozen_window_creations, windows, started_ms, epoch);
    if !snap.degraded {
        acknowledge_event_watermark(captured_event_watermark);
    }
    // 快照更新通知（F4/F6）：所有真实发布路径（ColdStart/Periodic/Event/Action）都经
    // scan_once → 此处统一 emit，前端据此直接回写 Query 缓存；档位未变化也照常通知
    emit_snapshot_event(&snap, reason);
    // R4：每轮扫描只写一行 stats（覆盖写）；日志不再逐轮打 INFO（F9 ≤1MB/天）
    write_stats(reason, &snap, duration);
    Some(snap)
}

/// 扫描原因的可读名（stats.last_reason；前端/脚本按此对账）
fn reason_name(reason: ScanReason) -> &'static str {
    match reason {
        ScanReason::Periodic => "Periodic",
        ScanReason::Event => "Event",
        ScanReason::Action => "Action",
        ScanReason::ColdStart => "ColdStart",
    }
}

/// 快照事件里 reason 的线名（`scan-bus-snapshot.reason`，小写下划线）
fn reason_event_label(reason: ScanReason) -> &'static str {
    match reason {
        ScanReason::Periodic => "periodic",
        ScanReason::Event => "event",
        ScanReason::Action => "action",
        ScanReason::ColdStart => "cold_start",
    }
}

/// `scan-bus-snapshot` 载荷（纯函数，可单测）：version/epoch/reason/时间/档位/降级态
/// + 完整 SessionsResponse（camelCase）。前端收到新版本即直接 `setQueryData`，
///   不再为同步数据额外打一次 IPC。
///
/// `scanned_at_ms` 是墙上时间，仅用于展示/排查，不参与任何时效判定（时效用 Instant）。
fn snapshot_payload(snap: &Snapshot, reason: ScanReason, scanned_at_ms: i64) -> serde_json::Value {
    serde_json::json!({
        "version": snap.version,
        "epoch": snap.epoch,
        "reason": reason_event_label(reason),
        "scannedAtMs": scanned_at_ms,
        "mode": snap.mode,
        "degraded": snap.degraded,
        "data": desktop_data(&snap.data, &snap.opencode_windows),
    })
}

/// 快照发布后的统一事件出口（唯一调用点在 scan_once，覆盖全部真实发布路径）。
/// emit 失败只 warn：前端仍有档位轮询兜底，通知本身是加速通道。
fn emit_snapshot_event(snap: &Snapshot, reason: ScanReason) {
    // 展示面时间戳用墙上时钟（前端按真实日期展示），不参与任何时效判定
    let payload = snapshot_payload(snap, reason, wall_ms());
    crate::remote::events::emit_ui("scan-bus-snapshot", payload);
}

/// 共用运行指标；status IPC 与 stats 文件都序列化同一份值。
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ScanBusRuntimeObservability {
    pub(crate) run_id: String,
    pub(crate) process_id: u32,
    pub(crate) target: Option<String>,
    pub(crate) action_scans: u64,
    pub(crate) event_scans: u64,
    pub(crate) periodic_scans: u64,
    pub(crate) cold_start_scans: u64,
    pub(crate) last_duration_ms: u64,
    pub(crate) consecutive_failures: u64,
    pub(crate) retry_backoff_remaining_ms: u64,
    pub(crate) worker_restarts: u64,
    pub(crate) mutation_wait_p95_ms: Option<u64>,
    pub(crate) mutation_wait_samples: usize,
}

fn mutation_wait_p95_ms() -> Option<u64> {
    let mut samples: Vec<u64> = MUTATION_WAIT_SAMPLES_MS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .copied()
        .collect();
    if samples.is_empty() {
        return None;
    }
    samples.sort_unstable();
    let nearest_rank = (samples.len() * 95).div_ceil(100);
    samples.get(nearest_rank.saturating_sub(1)).copied()
}

fn mutation_wait_sample_count() -> usize {
    MUTATION_WAIT_SAMPLES_MS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .len()
}

fn record_mutation_wait_sample_ms(sample_ms: u64) {
    let mut samples = MUTATION_WAIT_SAMPLES_MS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if samples.len() == MUTATION_WAIT_SAMPLE_CAPACITY {
        samples.pop_front();
    }
    samples.push_back(sample_ms);
}

pub(crate) fn runtime_observability() -> ScanBusRuntimeObservability {
    let now_ms = mono_now_ms();
    let backoff_until = RETRY_BACKOFF_UNTIL_MS.load(Ordering::SeqCst);
    ScanBusRuntimeObservability {
        run_id: PROCESS_RUN_ID.clone(),
        process_id: std::process::id(),
        target: PROCESS_TARGET.clone(),
        action_scans: ACTION_SCANS_TOTAL.load(Ordering::Relaxed),
        event_scans: EVENT_SCANS_TOTAL.load(Ordering::Relaxed),
        periodic_scans: PERIODIC_SCANS_TOTAL.load(Ordering::Relaxed),
        cold_start_scans: COLD_START_SCANS_TOTAL.load(Ordering::Relaxed),
        last_duration_ms: LAST_SCAN_DURATION_MS.load(Ordering::Relaxed),
        consecutive_failures: CONSECUTIVE_WORKER_FAILURES.load(Ordering::SeqCst),
        retry_backoff_remaining_ms: backoff_until.saturating_sub(now_ms),
        worker_restarts: WORKER_RESTARTS.load(Ordering::SeqCst),
        mutation_wait_p95_ms: mutation_wait_p95_ms(),
        mutation_wait_samples: mutation_wait_sample_count(),
    }
}

/// stats 单行 JSON（纯函数，可测）：计数 + 最近一轮元数据 + F8 进程刷新耗时
struct StatsWrite<'a> {
    total: u64,
    reason: ScanReason,
    version: u64,
    duration_ms: u64,
    sessions: usize,
    process_refresh_ms: u64,
    updated_at: &'a str,
    runtime: &'a ScanBusRuntimeObservability,
}

fn stats_json(stats: StatsWrite<'_>) -> String {
    serde_json::json!({
        "total": stats.total,
        "last_reason": reason_name(stats.reason),
        "last_version": stats.version,
        "last_duration_ms": stats.duration_ms,
        "last_sessions": stats.sessions,
        "last_process_refresh_ms": stats.process_refresh_ms,
        "updated_at": stats.updated_at,
        "runtime": stats.runtime,
    })
    .to_string()
}

/// stats 文件路径：与日志同目录（release = 真实 `~/.tuvis/logs/`；debug/test 走
/// `app_data_home()`，影子 `TUVIS_HOME` 下不污染真实目录）
fn stats_path() -> std::path::PathBuf {
    crate::database::connection::app_data_home()
        .join(".tuvis")
        .join("logs")
        .join("scan_bus_stats.json")
}

#[cfg(test)]
fn write_stats_to(path: &std::path::Path, payload: &str) {
    write_stats_to_with(path, payload, || {});
}

fn write_stats_using(path: &std::path::Path, build_payload: impl FnOnce() -> String) {
    let _writer = STATS_FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let payload = build_payload();
    write_stats_to_atomic(path, &payload, || {});
}

#[cfg(test)]
fn write_stats_to_with(path: &std::path::Path, payload: &str, before_replace: impl FnOnce()) {
    let _writer = STATS_FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    write_stats_to_atomic(path, payload, before_replace);
}

fn write_stats_to_atomic(path: &std::path::Path, payload: &str, before_replace: impl FnOnce()) {
    let Some(parent) = path.parent() else {
        log::warn!("scan_bus: stats 路径没有父目录（{}）", path.display());
        return;
    };
    if let Err(e) = std::fs::create_dir_all(parent) {
        log::warn!("scan_bus: stats 目录创建失败（{}）: {e}", parent.display());
        return;
    }
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy())
        .unwrap_or_else(|| std::borrow::Cow::Borrowed("scan_bus_stats.json"));
    let temp_path = path.with_file_name(format!(
        ".{file_name}.{}.{}.tmp",
        std::process::id(),
        STATS_WRITE_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)?;
        std::io::Write::write_all(&mut file, payload.as_bytes())?;
        file.sync_all()?;
        drop(file);
        before_replace();
        // 同目录 rename 原子替换：Windows 实现映射 MoveFileExW(REPLACE_EXISTING)，见 hook_listener。
        std::fs::rename(&temp_path, path)?;
        Ok(())
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_file(&temp_path);
        log::warn!("scan_bus: stats 原子写入失败（{}）: {e}", path.display());
    }
}

/// 变更回执收集 mutation wait 样本后刷新文件里的 runtime 段，不改动最近扫描元数据。
#[cfg(not(test))]
fn refresh_stats_runtime_file() {
    let _writer = STATS_FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = stats_path();
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return; // 首扫前还没有 stats 文件，后续真实扫描会创建。
    };
    let Ok(mut value) = serde_json::from_str::<serde_json::Value>(&raw) else {
        log::warn!(
            "scan_bus: runtime stats 合并时读到无效 JSON（{}）",
            path.display()
        );
        return;
    };
    let Ok(runtime) = serde_json::to_value(runtime_observability()) else {
        return;
    };
    let Some(object) = value.as_object_mut() else {
        log::warn!(
            "scan_bus: runtime stats 根值不是 JSON object（{}）",
            path.display()
        );
        return;
    };
    object.insert("runtime".to_string(), runtime);
    write_stats_to_atomic(&path, &value.to_string(), || {});
}

/// 写本轮 stats（覆盖写，单行 JSON）。每轮扫描一次；脚本用 total 前后差值计扫描次数。
fn write_stats(reason: ScanReason, snap: &Snapshot, duration: Duration) {
    let path = stats_path();
    write_stats_using(&path, || {
        let runtime = runtime_observability();
        let updated_at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        stats_json(StatsWrite {
            total: SCANS_TOTAL.load(Ordering::SeqCst),
            reason,
            version: snap.version,
            duration_ms: duration.as_millis() as u64,
            sessions: snap.data.sessions.len(),
            process_refresh_ms: super::last_process_refresh_ms(),
            updated_at: &updated_at,
            runtime: &runtime,
        })
    });
}

/// 无快照时的降级产物：不发布、不推进版本，且**标记 degraded**——
/// 调用方不得把「刚刚构造」误当成「刚扫描过」（scanned_at 只是构造时刻）。
fn empty_snapshot() -> Arc<Snapshot> {
    Arc::new(Snapshot {
        version: VERSION.load(Ordering::SeqCst),
        // 未发布的降级产物不得冒领纪元：沿用当前值（不 +1），仅作展示占位
        epoch: SCAN_EPOCH.load(Ordering::SeqCst),
        mode: mode(),
        scanned_at: Instant::now(),
        degraded: true,
        opencode_windows: Default::default(),
        window_creations: std::collections::HashMap::new(),
        data: SessionsResponse {
            sessions: Vec::new(),
            total_count: 0,
            waiting_count: 0,
        },
        relay_observations: Vec::new(),
    })
}

/// 最近快照的降级副本（超时返回用）：保留版本/扫描时刻/数据，只翻 degraded 标记
fn degraded_snapshot() -> Arc<Snapshot> {
    match snapshot() {
        Some(s) if s.degraded => s,
        Some(s) => Arc::new(Snapshot {
            version: s.version,
            epoch: s.epoch,
            mode: s.mode,
            scanned_at: s.scanned_at,
            degraded: true,
            // 降级快照描述的是同一份 data，沿用原快照冻结的身份。
            opencode_windows: s.opencode_windows.clone(),
            window_creations: s.window_creations.clone(),
            data: s.data.clone(),
            relay_observations: s.relay_observations.clone(),
        }),
        None => empty_snapshot(),
    }
}

/// degraded 判定（纯函数，R3）：在飞超 120s（hang）或最近 30s 内发生过补扫超时。
/// 四个入参都是**单调毫秒**（0 = 未设置），与墙上时间无关。
fn status_degraded(in_flight: bool, started_ms: u64, last_timeout_ms: u64, now_ms: u64) -> bool {
    let hang = in_flight && started_ms > 0 && now_ms.saturating_sub(started_ms) > HANG_THRESHOLD_MS;
    let timed_out =
        last_timeout_ms > 0 && now_ms.saturating_sub(last_timeout_ms) < TIMEOUT_DEGRADED_WINDOW_MS;
    hang || timed_out
}

/// 诊断：扫描是否处于降级态（hang 或近期补扫超时）。`scan_bus_status.degraded` 数据源。
/// 判定**不**清在飞位：hang 只能靠重启恢复，强杀会放进第二份并发扫描。
pub fn is_degraded() -> bool {
    status_degraded(
        IN_FLIGHT.load(Ordering::SeqCst),
        SCAN_STARTED_MS.load(Ordering::SeqCst),
        LAST_TIMEOUT_MS.load(Ordering::SeqCst),
        mono_now_ms(),
    )
}

/// 看门狗判定（纯函数，单调毫秒）：返回应告警的扫描龄（毫秒），None = 本拍不告警。
/// 同一段 hang 每 120s 最多告警一次（last_alert_ms = 上次告警时刻，0 = 尚未告警）。
fn hang_alert_age(
    in_flight: bool,
    started_ms: u64,
    now_ms: u64,
    last_alert_ms: u64,
) -> Option<u64> {
    if !in_flight || started_ms == 0 {
        return None;
    }
    let age = now_ms.saturating_sub(started_ms);
    if age <= HANG_THRESHOLD_MS {
        return None;
    }
    if last_alert_ms > 0 && now_ms.saturating_sub(last_alert_ms) < HANG_ALERT_INTERVAL_MS {
        return None;
    }
    Some(age)
}

/// 发布新快照：版本单调递增，写入瞬间对读者可见。
///
/// 版本在 `LAST` 锁内由**已存快照**派生（而非独立计数器的 fetch_add），并在
/// 同一临界区里「先落快照、后存版本号」：读者若读到新版本号，其对 `LAST` 的
/// 取锁必然发生在发布之后，一定能看到新快照；因此 `version()` 最多短暂滞后，
/// **绝不会领先** `snapshot().version`（否则「读版本→读快照→标记已见」的
/// 消费方会漏掉一次跃迁）。
/// 发布扫描产物与随行冻结的进程身份。
///
/// `window_creations` 必须在扫描行产生时捕获并随产物传入；发布只负责原样保存，
/// 不再按当前 pid 查询，否则 pid 复用会把新代际身份补到旧扫描行上。
fn publish(
    data: SessionsResponse,
    mut window_creations: std::collections::HashMap<u32, u64>,
    mut opencode_windows: OpenCodeWindows,
    started_ms: u64,
    epoch: u64,
) -> Arc<Snapshot> {
    #[cfg(test)]
    let (data, relay_observations) = attach_test_relay_observations(data);
    #[cfg(not(test))]
    let relay_observations = Vec::new();
    let mut data = data;
    let scan_mode = mode();
    let mut guard = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let version = guard.as_ref().map(|s| s.version + 1).unwrap_or(1);
    opencode_windows.finalize(&mut data, version);
    window_creations.retain(|pid, _| {
        data.sessions
            .iter()
            .any(|s| s.agent_type == crate::session::AgentType::OpenCode && s.pid == *pid)
    });
    let snap = Arc::new(Snapshot {
        opencode_windows,
        version,
        epoch,
        mode: scan_mode,
        scanned_at: Instant::now(),
        degraded: false,
        window_creations,
        data,
        relay_observations,
    });
    let previous = guard.replace(snap.clone());
    VERSION.store(version, Ordering::SeqCst);
    // R10：只有**启动晚于超时**的扫描成功才能复位 degraded 窗口。启动早于超时的
    // 扫描（典型：动作补扫超时后，之前那轮在飞扫描才发布）发布的是旧视图，
    // 无条件清零会让 F3 的 30s 诊断窗口毫秒级不可观测。
    clear_timeout_after(
        started_ms,
        || LAST_TIMEOUT_MS.load(Ordering::SeqCst),
        |expected, new| {
            LAST_TIMEOUT_MS.compare_exchange(expected, new, Ordering::SeqCst, Ordering::SeqCst)
        },
    );
    drop(guard);
    if WINDOW_UPDATES.receiver_count() != 0 && window_display_changed(previous.as_deref(), &snap) {
        WINDOW_UPDATES.send_replace(());
    }
    snap
}

/// R10 复位核心（可测）：仅当 `started_ms` 晚于最近一次超时才 CAS 清零。
///
/// 发布期间可能有并发 `note_timeout` 写入更新的超时时刻——CAS `Err` 时按**最新值**
/// 重判，绝不盲清：新一轮超时的 30s 窗口不会被本轮旧扫描的发布抹掉。
fn clear_timeout_after(
    started_ms: u64,
    mut load: impl FnMut() -> u64,
    mut cas: impl FnMut(u64, u64) -> Result<u64, u64>,
) {
    let mut last_timeout = load();
    while started_ms > last_timeout && last_timeout != 0 {
        match cas(last_timeout, 0) {
            Ok(_) => break,
            Err(current) => last_timeout = current,
        }
    }
}

/// 下一圈扫描前的等待（纯函数，6.2「panic 恢复 ≤30s」的证明载体）：
/// * 正常 → 当前档位间隔（下一圈 `recv_timeout` 阻塞等唤醒，超时即周期扫描）；
/// * panic → 固定 [`PANIC_BACKOFF`]，**不叠加**档位间隔：退避结束即立即恢复扫描。
///
/// 旧实现先 `sleep(500ms)` 再按档位等待 ⇒ Away 档最坏 30s + 0.5s = 30.5s，突破
/// F1 门禁。恢复路径的最坏时延 = `PANIC_BACKOFF` + 恢复扫描自身的单飞等待上限
/// [`SCAN_WAIT_LIMIT`]（等待在飞超时后按降级快照返回，本轮仍会结束）
/// ≤ [`RECOVERY_BOUND`] = 30s。连续 panic 时每轮仍退避 500ms，不会形成 panic 风暴。
fn next_scan_wait(panicked: bool, interval: Duration) -> Duration {
    if panicked {
        // debug 构建每轮自检门禁不变式（release 下零成本；常量在两种构建都被引用）
        debug_assert!(
            PANIC_BACKOFF + SCAN_WAIT_LIMIT <= RECOVERY_BOUND,
            "F1: panic 恢复最坏路径必须 ≤30s"
        );
        PANIC_BACKOFF
    } else {
        interval
    }
}

// ─────────────────────── 工作线程生命周期（supervisor，6.1） ───────────────────────

/// 工作线程单圈行为（注入点）：生产 = 真实扫描 + 托盘 + 档位观测（[`scan_worker_round`]）；
/// 单测注入假行为，在不真扫本机的前提下验证心跳 / 断开退出 / 重启接管语义。
///
/// 参数：当前代次、档位状态（由**循环**持有——panic 后仍沿用同一节奏）、唤醒通道、扫描原因。
type WorkerRound = Box<
    dyn FnMut(u64, &mut Cadence, &mpsc::Receiver<ScanRequest>, ScanRequest) -> Option<Instant>
        + Send,
>;

/// 只有扫描发布推进快照版本时，返回可用作最小间隔锚点的真实完成时刻。
fn worker_scan_completed_at(previous_version: u64, snap: &Snapshot) -> Option<Instant> {
    (snap.version > previous_version).then_some(snap.scanned_at)
}

/// 工作线程存活计数守卫：线程体进入 +1、退出（含 panic 展开）-1，供接管重叠与最终退出测试使用。
struct AliveGuard;

impl Drop for AliveGuard {
    fn drop(&mut self) {
        WORKERS_ALIVE.fetch_sub(1, Ordering::SeqCst);
    }
}

/// 工作线程心跳续期：**只有当前代次**能写（`gen` 为 spawn 时分配）。
/// 僵尸线程（旧代次）不得给接管者续命，否则 supervisor 会误以为新线程活着。
fn heartbeat(gen: u64) -> bool {
    with_worker_generation(gen, || {
        WORKER_HEARTBEAT_MS.store(mono_now_ms(), Ordering::SeqCst);
    })
    .is_some()
}

fn worker_is_current(gen: u64) -> bool {
    with_worker_generation(gen, || ()).is_some()
}

/// 分片等待唤醒：总时长 `wait`，每片不超过 [`HEARTBEAT_SLICE`]，**每片前刷新心跳**。
/// 直接 `recv_timeout(30s)`（Away 档）会让心跳停更 30s，被 supervisor 误判成线程已死。
fn recv_reason(
    rx: &mpsc::Receiver<ScanRequest>,
    wait: Duration,
    gen: u64,
) -> Result<ScanRequest, mpsc::RecvTimeoutError> {
    let deadline = Instant::now() + wait;
    loop {
        if !heartbeat(gen) {
            return Err(mpsc::RecvTimeoutError::Disconnected);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(mpsc::RecvTimeoutError::Timeout);
        }
        let slice = remaining.min(HEARTBEAT_SLICE);
        match rx.recv_timeout(slice) {
            Ok(reason) => return Ok(reason),
            Err(mpsc::RecvTimeoutError::Timeout) if slice < remaining => continue,
            Err(e) => return Err(e),
        }
    }
}

/// 工作线程启动内核：分配代次 → 立即刷新心跳（supervisor 不得把「刚启动」误判为死）
/// → 起线程。单轮 panic 仍在 `catch_unwind` 内隔离；通道断开或 generation 失效时退出循环，
/// 线程体 panic 展开则由线程自行结束。
fn spawn_worker(
    rx: mpsc::Receiver<ScanRequest>,
    first_reason: ScanReason,
    round: WorkerRound,
) -> u64 {
    let _guard = worker_execution_guard();
    let gen = WORKER_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    WORKER_HEARTBEAT_MS.store(mono_now_ms(), Ordering::SeqCst);
    spawn_worker_thread(gen, rx, first_reason, round)
}

/// 在线性化门闩已由调用方持有时装配线程；代次先激活，线程不能抢在交接完成前工作。
fn spawn_worker_thread(
    gen: u64,
    rx: mpsc::Receiver<ScanRequest>,
    first_reason: ScanReason,
    mut round: WorkerRound,
) -> u64 {
    std::thread::spawn(move || {
        WORKERS_ALIVE.fetch_add(1, Ordering::SeqCst);
        let _alive = AliveGuard;
        let mut cadence = Cadence::new(mono_now());
        // 首个扫描原因：冷启动 / supervisor 重启后立即补一次，保证恢复即新鲜
        let mut first = Some(scan_request(first_reason));
        // F1：上一轮 panic 后已完成退避，本圈必须**立即**恢复扫描（不等档位间隔）
        let mut recovering = false;
        let mut last_scan_completed = Instant::now()
            .checked_sub(Duration::from_secs(60))
            .unwrap_or_else(Instant::now);
        loop {
            if !heartbeat(gen) {
                break;
            }
            // 取因必须留在 catch_unwind 之外：本轮无论是否 panic，下一圈都要回到
            // 等待继续接收唤醒——线程自杀式退出等于看板永久冻结
            // mut：事件延后等待可能被 Action 中断并以新原因扫描（R2）
            let request = match first.take() {
                Some(request) => request,
                None if recovering => {
                    recovering = false;
                    // 恢复扫描：500ms 退避已在上一圈结束时完成，这里不再等档位间隔；
                    // 期间排队的唤醒由下方 burst 合并（含 Action 时按 Action 记账）
                    scan_request(ScanReason::Periodic)
                }
                None => {
                    // 优先消费已有唤醒；若通道消息已丢但 dirty watermark 仍有未确认 Event，
                    // 从 EventLedger 恢复首个待扫批次，不让 sender 短暂断开吞掉变化。
                    match rx.try_recv() {
                        Ok(request) => request,
                        Err(mpsc::TryRecvError::Disconnected) => break,
                        Err(mpsc::TryRecvError::Empty) => {
                            if let Some(batch) = pending_event_batch() {
                                ScanRequest {
                                    reason: ScanReason::Event,
                                    arrived_at: batch.first_arrived,
                                    event_watermark: batch.event_watermark,
                                }
                            } else {
                                // 分片等待：长档位等待期间心跳照常刷新。
                                match recv_reason(
                                    &rx,
                                    next_scan_wait(false, cadence.mode().interval()),
                                    gen,
                                ) {
                                    Ok(request) => request,
                                    Err(mpsc::RecvTimeoutError::Timeout) => {
                                        scan_request(ScanReason::Periodic)
                                    }
                                    // 通道断开 = supervisor 已重建通道（本线程被接管）：退出
                                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                                }
                            }
                        }
                    }
                }
            };
            // 取到首个原因或接收返回后都要校验；generation 切换先于检查时不再处理原因。
            if !worker_is_current(gen) {
                break;
            }
            // 突发合并：一次 recv 之后把通道里积压的原因全部吞掉（移动端详情页并发
            // 挂载多端点会连发多条 Action）——一批突发只换一次扫描。纯 Event 突发仍
            // 走既有合并节流（窗口内一次扫描，不会被放大）；积压里含 Action 时本轮
            // **原因记 Action**（R9：stats 不再误标 Event）。
            let Some(burst) = with_worker_generation(gen, || {
                let mut burst = Vec::new();
                while let Ok(r) = rx.try_recv() {
                    burst.push(r);
                }
                burst
            }) else {
                break;
            };
            let burst_reasons: Vec<_> = burst.iter().map(|request| request.reason).collect();
            let reason = burst_scan_reason(request.reason, &burst_reasons);
            if !worker_is_current(gen) {
                break;
            }
            let mut requests = Vec::with_capacity(1 + burst.len());
            requests.push(request);
            requests.extend(burst);
            let scan_request = if matches!(reason, ScanReason::Event) {
                let Some(batch) = pending_event_batch() else {
                    continue; // channel 中可能残留一个已被 Action/其他健康快照确认的旧 Event
                };
                let Some(batch_request) = wait_event_batch(
                    &rx,
                    batch,
                    last_scan_completed,
                    cadence.mode().interval(),
                    gen,
                ) else {
                    if !worker_is_current(gen) {
                        break;
                    }
                    continue;
                };
                batch_request
            } else {
                let selected = requests
                    .iter()
                    .find(|request| request.reason == reason)
                    .copied()
                    .unwrap_or(request);
                let event_watermark = requests
                    .iter()
                    .map(|request| request.event_watermark)
                    .max()
                    .unwrap_or(selected.event_watermark);
                ScanRequest {
                    reason,
                    arrived_at: selected.arrived_at,
                    event_watermark,
                }
            };
            // F1 自愈：每轮工作（扫描 / 托盘 / 信号 / 档位 / emit）整体 catch_unwind。
            // 命令层已改为只读快照，唯一的扫描线程一旦被 panic 展开掉，看板与托盘就会
            // 冻结到重启——此处捕获后继续循环，并在退避 500ms 后**立即**恢复扫描
            // （不叠加档位间隔，见 next_scan_wait）。
            // scan_once 内的 Drop 守卫会在展开时清 IN_FLIGHT，下一圈不会自锁。
            let round_ref = &mut round;
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                round_ref(gen, &mut cadence, &rx, scan_request)
            }));
            // 单圈可能阻塞在扫描外。若其间已被接管，忽略旧代结果并退出，不记录恢复状态。
            if !worker_is_current(gen) {
                break;
            }
            let panicked = outcome.is_err();
            // NEEDS_FIX Important-1：降级轮判定须在 match 移动 outcome 前完成。
            let degraded_round = matches!(&outcome, Ok(None));
            match outcome {
                Ok(Some(scanned_at)) => {
                    last_scan_completed = scanned_at;
                    record_worker_round(true);
                }
                Ok(None) => record_worker_round(false),
                Err(e) => {
                    record_worker_round(false);
                    log::error!("scan_bus: 扫描轮次 panic，已捕获并继续（{:?}）", e);
                }
            }
            #[cfg(not(test))]
            refresh_stats_runtime_file();
            // 6.2：panic 后只退避 500ms 就立即恢复扫描（不叠加档位间隔）；连续 panic
            // 时每轮仍隔 500ms，保留防风暴能力。恢复路径最坏 ≤30s 的论证见 next_scan_wait。
            // NEEDS_FIX Important-1：walk 失败轮（超时/Busy/Spawn → Ok(None)，Event
            // watermark 不确认）与未确认 Event 批次组合会形成**无等待重试风暴**——
            // 批次 5s 期限已过时 wait_event_batch 每圈立即放行（实测 1.6s 内 84 万次
            // 重试）。降级轮同样按 500ms 有界退避：dirty watermark 保留（下轮重取
            // 同一批次），重试时刻经 RETRY_BACKOFF_UNTIL_MS 独立记录。
            let retry_backoff = if panicked {
                Some(next_scan_wait(true, cadence.mode().interval()))
            } else if degraded_round {
                Some(WALK_FAILURE_BACKOFF)
            } else {
                None
            };
            if let Some(backoff) = retry_backoff {
                if !heartbeat(gen) {
                    break;
                }
                RETRY_BACKOFF_UNTIL_MS.store(
                    mono_now_ms().saturating_add(backoff.as_millis() as u64),
                    Ordering::SeqCst,
                );
                #[cfg(not(test))]
                refresh_stats_runtime_file();
                std::thread::sleep(backoff);
                if !worker_is_current(gen) {
                    break;
                }
                RETRY_BACKOFF_UNTIL_MS.store(0, Ordering::SeqCst);
                #[cfg(not(test))]
                refresh_stats_runtime_file();
                recovering = true;
            }
        }
        log::warn!("scan_bus: 工作线程退出（代次 {gen}）");
    });
    gen
}

/// 生产单圈行为：事件节流 → 扫描 → 托盘 → 档位观测（原连线在此整体收拢）。
fn scan_worker_round(app: tauri::AppHandle) -> WorkerRound {
    let mut last_tray = Instant::now()
        .checked_sub(Duration::from_secs(60))
        .unwrap_or_else(Instant::now);
    let mut last_tray_state = TrayState::UNKNOWN;
    Box::new(
        move |gen: u64,
              cadence: &mut Cadence,
              _rx: &mpsc::Receiver<ScanRequest>,
              request: ScanRequest| {
            let reason = request.reason;
            if !worker_is_current(gen) {
                return None;
            }
            let previous_version = snapshot().map_or(0, |current| current.version);
            // R4：每轮扫描的 reason/version/耗时写入 scan_bus_stats.json（覆盖写），
            // 不再逐轮打 INFO（F9 日志体积 ≤1MB/天；档位切换 INFO 保留）
            let snap = scan_once_for_worker(reason, gen, request.event_watermark)?;
            with_worker_generation(gen, || {
                update_tray(&app, &snap, &mut last_tray, &mut last_tray_state);
            })?;
            let signals = Signals {
                active_sessions: has_active_sessions(&snap.data),
                remote_online: remote_online(),
                user_watching: user_watching(),
                // 扫描 Phase 1 刚记录的在跑工具（不另起进程扫描）+ 快照里的
                // 活跃会话兜底：dsh/openclaw 无事件覆盖，节奏下限 Idle 10s
                uncovered_tool_running: uncovered_tool_active(
                    &super::running_tool_ids(),
                    &snap.data,
                ),
            };
            let _ = with_worker_generation(gen, || {
                if let Some(mode) = cadence.observe(signals, mono_now()) {
                    *MODE.lock().unwrap_or_else(|e| e.into_inner()) = mode;
                    log::info!("scan_bus: mode → {:?}", mode);
                    crate::remote::events::emit_ui(
                        "scan-bus-mode",
                        serde_json::json!({ "mode": mode }),
                    );
                }
            });
            worker_scan_completed_at(previous_version, &snap)
        },
    )
}

/// supervisor 本拍动作（纯判定）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SupervisorAction {
    /// 线程存活（或长扫描未到 hang 阈值）：什么都不做
    Keep,
    /// 线程已退出/僵死且无在飞扫描：重建通道 + 重启
    Respawn,
    /// 在飞扫描超 hang 阈值：只告警，**不重启、不清在飞位**
    Degraded { scan_age_ms: u64 },
}

/// supervisor 判定（纯函数，全部入参为**单调**毫秒）：
///
/// * 心跳新鲜（< [`WORKER_HEARTBEAT_STALE_MS`]）→ Keep；
/// * 心跳过期且**无在飞扫描** → Respawn（线程确已不在工作，重建不会与扫描并发）；
/// * 心跳过期但**有在飞扫描**：扫描龄 > [`HANG_THRESHOLD_MS`] → Degraded；
///   否则 Keep——长扫描本身就会让心跳停更，不能据此重启，也不能清在飞位
///   （清位会放进第二份并发扫描，双份快照/双倍 IO）。
///
/// `heartbeat_age_ms = u64::MAX` 表示「从未有心跳」（0 哨兵），一律按过期处理。
fn supervisor_action(heartbeat_age_ms: u64, in_flight: bool, scan_age_ms: u64) -> SupervisorAction {
    if heartbeat_age_ms < WORKER_HEARTBEAT_STALE_MS {
        return SupervisorAction::Keep;
    }
    if !in_flight {
        return SupervisorAction::Respawn;
    }
    if scan_age_ms > HANG_THRESHOLD_MS {
        SupervisorAction::Degraded { scan_age_ms }
    } else {
        SupervisorAction::Keep
    }
}

/// supervisor 单拍内核（判定 + 注入的「重启 / 告警」动作，时钟全由调用方给）：
/// 便于在虚拟时间轴上验证「hang 只告警一次」「不重启」等语义，无需真等 120s。
fn supervise_tick(
    heartbeat_age_ms: u64,
    in_flight: bool,
    started_ms: u64,
    now_ms: u64,
    last_alert_ms: &mut u64,
    respawn: impl FnOnce(),
    mut alert: impl FnMut(u64),
) -> SupervisorAction {
    let scan_age_ms = if in_flight && started_ms > 0 {
        now_ms.saturating_sub(started_ms)
    } else {
        0
    };
    let action = supervisor_action(heartbeat_age_ms, in_flight, scan_age_ms);
    match action {
        SupervisorAction::Respawn => respawn(),
        SupervisorAction::Degraded { .. } => {
            // 同一段 hang 每 [`HANG_ALERT_INTERVAL_MS`] 最多告警一次（沿用既有窗口）
            if let Some(age) = hang_alert_age(in_flight, started_ms, now_ms, *last_alert_ms) {
                *last_alert_ms = now_ms;
                alert(age);
            }
        }
        SupervisorAction::Keep => {}
    }
    action
}

/// 重建唤醒通道（可测内核）：新 sender 入槽并丢弃旧 sender；旧 worker 的等待会断开，
/// 执行权门闩与 generation 校验同时保证只有新代能继续工作。
/// 返回（新接收端，是否真的丢弃过旧 sender）。
fn rebuild_channel(
    slot: &Mutex<Option<mpsc::Sender<ScanRequest>>>,
) -> (mpsc::Receiver<ScanRequest>, bool) {
    let (tx, rx) = mpsc::channel();
    let had_old = slot
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .replace(tx)
        .is_some();
    WORKER_RESTARTS.fetch_add(1, Ordering::SeqCst);
    (rx, had_old)
}

/// 重启工作线程：换通道 → 起新 worker（立即 ColdStart 补扫）→ 记账。
/// 只在 [`supervisor_action`] 判定 Respawn（无在飞扫描）时调用。
fn respawn_worker(build_round: &mut dyn FnMut() -> WorkerRound) -> u64 {
    let Some((gen, had_old)) = try_worker_handoff(|| {
        let (rx, had_old) = rebuild_channel(&WORKER_TX);
        let gen = WORKER_GEN.fetch_add(1, Ordering::SeqCst) + 1;
        CONSECUTIVE_WORKER_FAILURES.store(0, Ordering::SeqCst);
        RETRY_BACKOFF_UNTIL_MS.store(0, Ordering::SeqCst);
        WORKER_HEARTBEAT_MS.store(mono_now_ms(), Ordering::SeqCst);
        spawn_worker_thread(gen, rx, ScanReason::ColdStart, build_round());
        (gen, had_old)
    }) else {
        log::debug!("scan_bus: 接管复核发现扫描已开始或 worker 心跳已恢复，本拍取消重启");
        return WORKER_RESTARTS.load(Ordering::SeqCst);
    };
    if !had_old {
        log::warn!("scan_bus: 重启时槽内没有旧唤醒通道（异常装配）");
    }
    let restarts = WORKER_RESTARTS.load(Ordering::SeqCst);
    log::warn!(
        "scan_bus: 工作线程已重启（代次 {gen}，累计 {restarts} 次），重建期间丢失的唤醒按丢弃处理"
    );
    restarts
}

/// supervisor 常驻循环：每 [`SUPERVISOR_PERIOD`] 巡检一次心跳 / 在飞 / 扫描龄。
/// 这是 degraded 诊断的**唯一**出口（原 worker 内看门狗已并入此处，避免重复 emit）。
fn spawn_supervisor(mut build_round: impl FnMut() -> WorkerRound + Send + 'static) {
    std::thread::spawn(move || {
        let mut last_alert_ms = 0u64;
        loop {
            std::thread::sleep(SUPERVISOR_PERIOD);
            // 只用单调毫秒：系统时间跳变不得误报/漏报
            let now = mono_now_ms();
            let heartbeat_ms = WORKER_HEARTBEAT_MS.load(Ordering::SeqCst);
            let heartbeat_age_ms = if heartbeat_ms == 0 {
                u64::MAX // 从未心跳：按过期处理
            } else {
                now.saturating_sub(heartbeat_ms)
            };
            let in_flight = IN_FLIGHT.load(Ordering::SeqCst);
            let started_ms = SCAN_STARTED_MS.load(Ordering::SeqCst);
            supervise_tick(
                heartbeat_age_ms,
                in_flight,
                started_ms,
                now,
                &mut last_alert_ms,
                || {
                    respawn_worker(&mut build_round);
                },
                |age| {
                    log::error!(
                        "scan_bus: 扫描疑似 hang（已 {age}ms 未完成）——不强杀在飞扫描、不清在飞位，需重启恢复"
                    );
                    crate::remote::events::emit_ui(
                        "scan-bus-degraded",
                        serde_json::json!({ "ageMs": age }),
                    );
                },
            );
        }
    });
}

/// 生产启动：工作线程（首个扫描立即执行，之后按档位）+ supervisor 巡检。
pub fn start(app: tauri::AppHandle) {
    if STARTED.swap(true, Ordering::SeqCst) {
        return; // 幂等：已启动则直接返回
    }
    let (tx, rx) = mpsc::channel::<ScanRequest>();
    *WORKER_TX.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
    // 每个 worker 需要自己的单圈状态（托盘节流/档位），故用工厂：首次与重启各建一份
    let build_round = {
        let app = app.clone();
        move || scan_worker_round(app.clone())
    };
    let first_round = build_round();
    spawn_worker(rx, ScanReason::ColdStart, first_round);
    spawn_supervisor(build_round);
}

/// 托盘判重状态：标题依赖 waiting / processing，tooltip 还依赖 total。
/// 三者任一变化都必须立即刷新托盘——只比较前两项会让「会话总数变了但无等待、
/// 无处理」的 tooltip 更新被 30s 限频拖住（P3 审查项）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TrayState {
    waiting: usize,
    processing: bool,
    total: usize,
}

impl TrayState {
    /// 首轮哨兵：与任何真实快照都不同（真实会话数不可能为 `usize::MAX`）
    const UNKNOWN: Self = Self {
        waiting: usize::MAX,
        processing: false,
        total: usize::MAX,
    };

    fn from_snapshot(snap: &Snapshot) -> Self {
        Self {
            waiting: snap.data.waiting_count,
            processing: snap.data.sessions.iter().any(|s| {
                matches!(
                    s.status,
                    SessionStatus::Processing | SessionStatus::Thinking | SessionStatus::Compacting
                )
            }),
            total: snap.data.total_count,
        }
    }
}

/// 托盘是否需要刷新：三字段任一变化 → 立即刷新；三字段都没变 → 仅当
/// 距上次刷新已满 [`TRAY_REFRESH`] 时兜底刷新一次。
fn tray_should_update(prev: TrayState, next: TrayState, since_last: Duration) -> bool {
    prev != next || since_last >= TRAY_REFRESH
}

/// 托盘状态：状态变化（含总会话数）立即刷新，无变化时最多每 30s 刷一次
fn update_tray(
    app: &tauri::AppHandle,
    snap: &Snapshot,
    last_tray: &mut Instant,
    last_state: &mut TrayState,
) {
    let next = TrayState::from_snapshot(snap);
    if !tray_should_update(*last_state, next, last_tray.elapsed()) {
        return;
    }
    *last_tray = Instant::now();
    *last_state = next;
    crate::plugins::system_tray::update_tray_status(app, next.waiting, next.total, next.processing);
}

/// 活跃判定：处理中 / 思考中 / 压缩中 / 等待输入都算「需要盯」
fn status_is_active(status: &SessionStatus) -> bool {
    matches!(
        status,
        SessionStatus::Processing
            | SessionStatus::Thinking
            | SessionStatus::Compacting
            | SessionStatus::Waiting
    )
}

/// 活跃会话 id（字典序 + 去重）。**唯一活跃口径**：节奏判定
/// （[`has_active_sessions`]）与事件唤醒的监控集合（`wakeup::monitored_ids`）
/// 都经本函数，避免两套判断随状态枚举演进而漂移。
pub(crate) fn active_session_ids(resp: &SessionsResponse) -> Vec<String> {
    let mut ids: Vec<String> = resp
        .sessions
        .iter()
        .filter(|s| status_is_active(&s.status))
        .map(|s| s.id.clone())
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

pub fn has_active_sessions(resp: &SessionsResponse) -> bool {
    !active_session_ids(resp).is_empty()
}

/// 未覆盖工具是否有「需要盯」的迹象：进程在跑，或存在活跃会话。
/// `running_tools` 由调用方注入（生产来自扫描 Phase 1 的 `running_tool_ids()`），
/// 纯函数便于单测，不会另起第二套进程扫描。
fn uncovered_tool_active(running_tools: &[String], resp: &SessionsResponse) -> bool {
    let runtime = runtime_hook_coverage_snapshot();
    uncovered_tool_active_with_coverage(running_tools, resp, &runtime)
}

fn uncovered_tool_active_with_coverage(
    running_tools: &[String],
    resp: &SessionsResponse,
    runtime: &RuntimeHookCoverage,
) -> bool {
    let uncovered = |tool: &str| is_tool_uncovered(tool, runtime);
    running_tools.iter().any(|id| uncovered(id))
        || resp
            .sessions
            .iter()
            .any(|s| uncovered(s.agent_type.tool_id()) && status_is_active(&s.status))
}

/// 单测用：清空全部进程内状态（不含通道，测试不启动扫描线程）
#[cfg(test)]
pub fn reset_for_test() {
    let _execution = worker_execution_guard();
    EVENT_LEDGER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .reset();
    *LAST.lock().unwrap_or_else(|e| e.into_inner()) = None;
    VERSION.store(0, Ordering::SeqCst);
    SCAN_EPOCH.store(0, Ordering::SeqCst);
    *MODE.lock().unwrap_or_else(|e| e.into_inner()) = Mode::Idle;
    WATCH_STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    IN_FLIGHT.store(false, Ordering::SeqCst);
    FALLBACK_SCAN_LAUNCHED.store(false, Ordering::SeqCst);
    SCAN_STARTED_MS.store(0, Ordering::SeqCst);
    SCANS_TOTAL.store(0, Ordering::SeqCst);
    ACTION_SCANS_TOTAL.store(0, Ordering::SeqCst);
    EVENT_SCANS_TOTAL.store(0, Ordering::SeqCst);
    PERIODIC_SCANS_TOTAL.store(0, Ordering::SeqCst);
    COLD_START_SCANS_TOTAL.store(0, Ordering::SeqCst);
    CONSECUTIVE_WORKER_FAILURES.store(0, Ordering::SeqCst);
    RETRY_BACKOFF_UNTIL_MS.store(0, Ordering::SeqCst);
    LAST_SCAN_DURATION_MS.store(0, Ordering::SeqCst);
    MUTATION_WAIT_SAMPLES_MS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    LAST_TIMEOUT_MS.store(0, Ordering::SeqCst);
    TEST_RELAY_OBSERVATIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    // 「在跑工具」是扫描 Phase 1 的进程事实，跨用例会互相污染（本机可能真在跑 dsh）
    super::record_running_tools(std::iter::empty());
    // R11：一并清测试通道，防止某用例中途 panic 留下死通道影响后续用例
    *TEST_TX.lock().unwrap_or_else(|e| e.into_inner()) = None;
    // 扫描启动探针同理：用例 panic 时不得残留到下一个用例
    *SCAN_START_PROBE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *MUTATION_IDLE_PROBE
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = None;
    // 遍历注入缝同理（发现②预算回归用；预算已改参数注入，无全局覆写）
    *WALK_OVERRIDE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    // 6.1：清工作线程记账。丢掉槽内 sender ⇒ 用例遗留的 worker 因通道断开而自行退出
    // （`WORKERS_ALIVE` 是活体计数，不在此清零——由线程体自己减）
    *WORKER_TX.lock().unwrap_or_else(|e| e.into_inner()) = None;
    WORKER_GEN.store(0, Ordering::SeqCst);
    WORKER_HEARTBEAT_MS.store(0, Ordering::SeqCst);
    WORKER_RESTARTS.store(0, Ordering::SeqCst);
}

/// 单测用：把工作线程心跳改成指定单调毫秒（0 = 从未心跳 → supervisor 视为过期）
#[cfg(test)]
fn set_worker_heartbeat_for_test(ms: u64) {
    WORKER_HEARTBEAT_MS.store(ms, Ordering::SeqCst);
}

/// 单测用：往全局唤醒槽装一个 sender（模拟「已有工作线程通道」）
#[cfg(test)]
fn set_worker_tx_for_test(tx: Option<mpsc::Sender<ScanRequest>>) {
    *WORKER_TX.lock().unwrap_or_else(|e| e.into_inner()) = tx;
}

/// 单测用：读 supervisor 累计重启次数
#[cfg(test)]
fn worker_restarts_for_test() -> u64 {
    WORKER_RESTARTS.load(Ordering::SeqCst)
}

/// 单测用：等待条件成立（有界，避免用例挂死）
#[cfg(test)]
fn wait_until_for_test(mut cond: impl FnMut() -> bool, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if cond() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    cond()
}

/// 单测用：注入扫描唤醒发送端（让 ensure_fresh 走「有扫描线程」的等待路径）
#[cfg(test)]
pub(crate) fn set_test_tx_for_test(tx: Option<mpsc::Sender<ScanReason>>) {
    *TEST_TX.lock().unwrap_or_else(|e| e.into_inner()) = tx;
}

/// 单测用：占位/释放「在飞扫描」（模拟卡住的扫描，验证等待上限与诊断口）
#[cfg(test)]
pub(crate) fn set_in_flight_for_test(on: bool) {
    let _execution = worker_execution_guard();
    IN_FLIGHT.store(on, Ordering::SeqCst);
    if on {
        SCAN_STARTED_MS.store(mono_now_ms(), Ordering::SeqCst);
    } else {
        SCAN_STARTED_MS.store(0, Ordering::SeqCst);
    }
}

/// 单测用：发布一份由闭包产出的快照（epoch 随发布自增，模拟真实发布路径）。
/// 测试发布没有 adapter 行产生阶段，身份恒空，不得在发布时重查 pid。
#[cfg(test)]
pub fn publish_for_test(f: impl FnOnce() -> SessionsResponse) -> Arc<Snapshot> {
    let epoch = SCAN_EPOCH.fetch_add(1, Ordering::SeqCst) + 1;
    publish(
        f(),
        std::collections::HashMap::new(),
        Default::default(),
        mono_now_ms(),
        epoch,
    )
}

/// 单测用：把扫描纪元直接推到指定值（F01 派发边界用例显式构造「决策 epoch /
/// 注入过程中启动的扫描 epoch」时序，不依赖真实扫描）。
///
/// **调用方必须持 [`test_guard`]**：`SCAN_EPOCH` 是进程级原子量，与 scan_bus 自身
/// 及其它模块（`remote::server` / `commands::session`）的 reset/publish 共用同一把
/// 测试锁，否则并行用例互相改写会让边界断言假红。生产路径没有等价写入口。
#[cfg(test)]
pub(crate) fn set_scan_epoch_for_test(epoch: u64) {
    SCAN_EPOCH.store(epoch, Ordering::SeqCst);
}

/// 单测用：以指定启动时刻（单调毫秒）发布（验证 R10 的超时窗口复位条件）
#[cfg(test)]
pub(crate) fn publish_at_for_test(
    started_ms: u64,
    f: impl FnOnce() -> SessionsResponse,
) -> Arc<Snapshot> {
    let epoch = SCAN_EPOCH.fetch_add(1, Ordering::SeqCst) + 1;
    publish(
        f(),
        std::collections::HashMap::new(),
        Default::default(),
        started_ms,
        epoch,
    )
}

/// 单测用：直接设置最近一次超时时刻（单调毫秒，R10 复位条件用例）
#[cfg(test)]
pub(crate) fn set_last_timeout_for_test(ms: u64) {
    LAST_TIMEOUT_MS.store(ms, Ordering::SeqCst);
}

/// 全局测试锁：本模块的进程共享状态（LAST / VERSION / MODE / WATCH_UNTIL /
/// IN_FLIGHT）会被跨模块测试读写（如 `remote::server` 的 SSE 用例种子快照），
/// 并行执行会互相踩踏 → 凡触碰这些状态的测试一律持本锁串行化。
#[cfg(test)]
static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 单测用：扫描唤醒发送端注入（`OnceLock<TX>` 在测试进程内不可重置，用本槽位模拟
/// 「扫描线程已启动」，见 `scan_tx`）。测试结束须置回 None，避免影响未启动线程的用例。
#[cfg(test)]
static TEST_TX: Lazy<Mutex<Option<mpsc::Sender<ScanReason>>>> = Lazy::new(|| Mutex::new(None));

/// 单测用：扫描启动探针——`scan_once` 赢得单飞、`SCAN_EPOCH` 自增后、真正扫描前调用，
/// 入参为本次扫描的 epoch。用于断言「epoch 先于发布递增」与「快照携带启动时 epoch」。
#[cfg(test)]
type ScanStartProbe = Box<dyn FnOnce(u64) + Send>;

#[cfg(test)]
static SCAN_START_PROBE: Lazy<Mutex<Option<ScanStartProbe>>> = Lazy::new(|| Mutex::new(None));

/// 单测用：暂停在变更补扫确认空闲、尝试单飞之前，固定被其他线程抢先准入的竞态。
#[cfg(test)]
type MutationIdleProbe = Box<dyn FnOnce() + Send>;

#[cfg(test)]
static MUTATION_IDLE_PROBE: Lazy<Mutex<Option<MutationIdleProbe>>> = Lazy::new(|| Mutex::new(None));

#[cfg(test)]
fn set_mutation_idle_probe_for_test(probe: MutationIdleProbe) {
    *MUTATION_IDLE_PROBE
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(probe);
}

#[cfg(test)]
fn fire_mutation_idle_probe() {
    let probe = MUTATION_IDLE_PROBE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    if let Some(probe) = probe {
        probe();
    }
}

#[cfg(test)]
fn set_scan_start_probe_for_test(probe: ScanStartProbe) {
    *SCAN_START_PROBE.lock().unwrap_or_else(|e| e.into_inner()) = Some(probe);
}

#[cfg(test)]
fn fire_scan_start_probe(epoch: u64) {
    let probe = SCAN_START_PROBE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    if let Some(probe) = probe {
        probe(epoch);
    }
}

/// 单测用：扫描遍历注入缝（2026-11-16 真机发现②预算回归；A06 IO 探针预算族
/// 夹具同型）：默认真实遍历段 `get_all_sessions_walk`；注入慢遍历验证「超时轮
/// 保留上一轮快照、worker 不死、下一轮恢复」，不依赖真实慢盘/内核楔死形态。
#[cfg(test)]
type ScanWalkOverride = Box<dyn Fn() -> WalkedScan + Send>;

#[cfg(test)]
static WALK_OVERRIDE: Lazy<Mutex<Option<ScanWalkOverride>>> = Lazy::new(|| Mutex::new(None));

#[cfg(test)]
fn set_scan_walk_override_for_test(walk: Option<ScanWalkOverride>) {
    *WALK_OVERRIDE.lock().unwrap_or_else(|e| e.into_inner()) = walk;
}

/// 冻结扫描行产出时的 pid → 进程创建时刻。
///
/// 在 adapter 的 `find_sessions` 返回后立即捕获：此时扫描行刚与进程事实关联，
/// 捕获的是这一行所属代际，而不是提交段或发布段按当前 pid 重新解释的结果。
/// pid 在后续文件解析期间可能退出并被复用；发布时重查会把新进程身份补到旧行上。
/// 扫描行 + 行产生时冻结的创建身份。
///
/// 身份由 `get_all_sessions_walk` 在「行与进程事实关联的那一刻」写入 `WalkedScan`
/// 并一路透传；这里只做透传，**绝不**在遍历返回后按 pid 补查（补查拿到的是当下
/// 进程身份，pid 被复用就会把新身份贴到旧行上）。
struct ScannedRows {
    walked: WalkedScan,
}

impl ScannedRows {
    fn new(walked: WalkedScan) -> Self {
        Self { walked }
    }

    /// 拆出提交产物与按 (session_id, pid) 归一的身份表。
    ///
    /// 快照的 `window_creations` 契约是 `pid → creation`，而遍历段按
    /// `(session_id, pid)` 冻结——同一 pid 只能对应一个当前会话（观察层保证），
    /// 这里做一次显式折叠：同 pid 出现互不相同身份时不猜，直接丢弃该键。
    fn into_parts(self) -> (WalkedScan, std::collections::HashMap<u32, u64>) {
        let mut by_pid = std::collections::HashMap::new();
        let mut ambiguous = std::collections::HashSet::new();
        for ((_session_id, pid), creation) in self.walked.window_creations.iter() {
            match by_pid.get(pid) {
                Some(existing) if *existing != *creation => {
                    ambiguous.insert(*pid);
                }
                _ => {
                    by_pid.insert(*pid, *creation);
                }
            }
        }
        for pid in ambiguous {
            by_pid.remove(&pid);
        }
        (self.walked, by_pid)
    }
}

/// 遍历执行体：cfg(test) 注入缝优先（take 消费，慢遍历只咬一轮），生产 =
/// 真实遍历段 `get_all_sessions_walk`（NEEDS_FIX Important-2：detached 段纯遍历，
/// 提交段 `get_all_sessions_commit` 由等待线程执行）。Box 形态满足 run_bounded
/// 的 `Send + 'static`。
fn scan_walk_walker() -> Box<dyn FnOnce() -> ScannedRows + Send> {
    #[cfg(test)]
    {
        let override_walk: Option<ScanWalkOverride> = WALK_OVERRIDE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(walk) = override_walk {
            return Box::new(move || ScannedRows::new(walk()));
        }
    }
    Box::new(|| ScannedRows::new(super::get_all_sessions_walk()))
}

/// 单测用：获取全局测试锁（本模块测试与 `remote::server` SSE 测试共用同一把，
/// 避免任一侧的 reset/seed 插进另一侧「种子 → 断言」窗口，见 test_guard 使用方）
#[cfg(test)]
pub(crate) fn test_guard() -> std::sync::MutexGuard<'static, ()> {
    TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// 无真实进程、默认库或网络。注入两侧独立事实，走正式关联、去重、发布和 DTO。
#[cfg(all(test, any(windows, target_os = "macos")))]
pub(crate) fn publish_window_fixture(input: &[(u32, &str, &str)]) -> Arc<Snapshot> {
    publish_window_fixture_with(input, |_, _| {})
}

#[cfg(all(test, any(windows, target_os = "macos")))]
pub(crate) fn publish_window_fixture_with(
    input: &[(u32, &str, &str)],
    before_commit: impl FnOnce(&mut Vec<crate::session::Session>, &mut OpenCodeWindows),
) -> Arc<Snapshot> {
    use crate::monitor::opencode_observation::{
        ObservationView, ResolvedObservation, WindowObservation,
    };
    let mut view = ObservationView::default();
    let mut captured = std::collections::HashMap::new();
    let mut processes = Vec::new();
    for &(pid, boot, sid) in input {
        let creation = 133_700_000_000_000_000 + u64::from(pid);
        processes.push(super::AgentProcess {
            pid,
            cpu_usage: 0.,
            cwd: None,
            exe: None,
            form: crate::session::ProcessForm::Cli,
        });
        captured.insert(pid, (1000, creation));
        view.claims.insert(pid, boot.to_string());
        view.observations.insert(
            pid,
            WindowObservation {
                pid,
                started_at_ms: 1000,
                observed_at_ms: 2000,
                boot_id: boot.to_string(),
                process_creation: Some(creation),
                route: ResolvedObservation::Opened {
                    session_id: sid.to_string(),
                    directory: None,
                },
            },
        );
    }
    let (mut sessions, mut windows) = crate::monitor::opencode_parser::scan_windows(
        &processes,
        &captured,
        &view,
        2001,
        snapshot().as_deref(),
    );
    super::dedup_sessions(&mut sessions, &windows);
    before_commit(&mut sessions, &mut windows);
    let creations = super::freeze_row_creations(&sessions, &captured)
        .into_iter()
        .map(|((_, pid), creation)| (pid, creation))
        .collect();
    publish(
        SessionsResponse {
            total_count: sessions.len(),
            waiting_count: 0,
            sessions,
        },
        creations,
        windows,
        mono_now_ms(),
        scan_epoch(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{AgentType, ProcessForm, Session};
    use std::collections::HashMap;
    use std::time::Duration;

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn r3_display_f2_freeze_keeps_unleased_and_waiting_rows() {
        use crate::adapter::opencode::{OpenCodeDisplayLease, OpenCodeSummaryState};
        let _guard = test_guard();
        reset_for_test();
        let original = publish_window_fixture(&[
            (11, "a", "ses_X"),
            (12, "b", "ses_X"),
            (13, "hidden", "ses_X"),
        ]);
        let mut data = original.data.clone();
        data.sessions.truncate(2);
        data.sessions[0].project_path = "parent/original".into();
        data.sessions[0].project_name = "private".into();
        data.sessions[1].title = Some("no lease".into());
        let mut windows = original.opencode_windows.clone();
        windows.active[0].display_lease = Some(OpenCodeDisplayLease(std::sync::Weak::new()));
        windows.active[0].summary_state = OpenCodeSummaryState::Text;
        data.sessions[0].last_message = Some("private".into());
        let mut other = session("ses_X", AgentType::Claude, SessionStatus::Waiting);
        other.pid = 11;
        other.title = Some("waiting".into());
        data.sessions.insert(0, other);
        data.waiting_count = 1;
        let snap = publish(
            data,
            original.window_creations.clone(),
            windows,
            mono_now_ms(),
            scan_epoch(),
        );
        assert_eq!(snap.opencode_windows.active.len(), 2);
        assert!(!snap.window_creations.contains_key(&13));
        assert_eq!((snap.data.total_count, snap.data.waiting_count), (3, 1));
        let event = snapshot_payload(&snap, ScanReason::Event, 12);
        assert_eq!(
            event["data"],
            serde_json::json!(current_snapshot_read())["data"]
        );
        let rows = &event["data"]["sessions"];
        assert_eq!(rows[0]["title"], "waiting");
        assert!(rows[0].get("summaryState").is_none());
        assert_eq!(rows[2]["title"], "no lease");
        assert_eq!(rows[1]["projectPath"], "parent/original");
        assert_eq!(rows[1]["projectName"], "original");
        assert!(rows[1]["lastMessage"].is_null());
        reset_for_test();
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn r3_scan_window_identity_desktop_wire_and_old_snapshot_are_frozen() {
        let _guard = test_guard();
        reset_for_test();
        let snap = publish_window_fixture(&[(11, "old-boot", "ses_X"), (12, "b", "ses_X")]);
        let board = current_board_snapshot();
        let read = current_snapshot_read();
        let next = publish_window_fixture(&[(11, "new-boot", "ses_X")]);
        let desktop = serde_json::to_value(read).unwrap();
        let event = snapshot_payload(&snap, ScanReason::Event, 12);
        assert_eq!(desktop["data"], event["data"]);
        assert_eq!(desktop["version"], board.version);
        assert_eq!(board.opencode_windows.active.len(), 2);
        assert_eq!(board.data.total_count, 2);
        let row = &desktop["data"]["sessions"][0];
        assert_eq!(
            row["windowIdentity"],
            board.opencode_windows.active[0].identity
        );
        assert_eq!(row["windowCreationKey"], "133700000000000011");
        assert_eq!(row["windowRevision"], snap.version);
        assert_eq!(row["runtimeStateKnown"], false);
        assert_eq!(row["summaryState"], "unknown");
        assert_eq!(row["lastActivityAt"], "");
        assert_eq!(row["title"], serde_json::Value::Null);
        assert_eq!(row["lastMessage"], serde_json::Value::Null);
        assert_ne!(
            row["windowIdentity"],
            next.opencode_windows.active[0].identity
        );
        assert!(!desktop.to_string().contains("old-boot"));
        reset_for_test();
    }

    fn resp(status: SessionStatus) -> crate::session::SessionsResponse {
        crate::session::SessionsResponse {
            sessions: vec![],
            total_count: 0,
            waiting_count: if matches!(status, SessionStatus::Waiting) {
                1
            } else {
                0
            },
        }
    }

    fn session(id: &str, tool: AgentType, status: SessionStatus) -> Session {
        Session {
            id: id.to_string(),
            agent_type: tool,
            project_name: "p".into(),
            project_path: "p".into(),
            title: None,
            git_branch: None,
            github_url: None,
            status,
            last_message: None,
            last_message_role: None,
            last_message_subagent_report: false,
            flap_from_subagent_activity: false,
            last_activity_at: String::new(),
            turn_termination: crate::session::TurnTermination::Unknown,
            unread_turned_green_at_ms: None,
            dsh_instance_id: None,
            dsh_subagent: None,
            pid: 1,
            cpu_usage: 0.0,
            active_subagent_count: 0,
            form: ProcessForm::Cli,
            jump_supported: true,
            unread: false,
        }
    }

    #[test]
    fn publish_increments_version_and_stores_snapshot() {
        let _guard = test_guard();
        reset_for_test();
        let s1 = publish_for_test(|| resp(SessionStatus::Idle));
        let s2 = publish_for_test(|| resp(SessionStatus::Idle));
        let stored = snapshot().unwrap();
        assert_eq!(s1.version, 1);
        assert_eq!(s2.version, 2);
        assert_eq!(stored.version, 2);
        // 发布后 version() 不得领先快照版本（原子发布不变式）
        assert_eq!(stored.version, version());
    }

    #[test]
    fn synthetic_degraded_snapshot_does_not_advance_worker_scan_anchor() {
        let _guard = test_guard();
        reset_for_test();
        let placeholder = empty_snapshot();
        assert!(placeholder.degraded);
        assert_eq!(
            worker_scan_completed_at(0, &placeholder),
            None,
            "无已发布快照时的占位构造时间不是真实扫描完成时间"
        );

        let published = publish_for_test(|| resp(SessionStatus::Idle));
        assert_eq!(
            worker_scan_completed_at(0, &published),
            Some(published.scanned_at),
            "真实发布推进版本后应更新扫描锚点"
        );
    }

    #[test]
    fn snapshot_read_uses_metadata_from_published_arc() {
        let _guard = test_guard();
        reset_for_test();
        *MODE.lock().unwrap_or_else(|e| e.into_inner()) = Mode::Away;
        let published = publish_for_test(|| resp(SessionStatus::Idle));
        *MODE.lock().unwrap_or_else(|e| e.into_inner()) = Mode::Active;

        let read = current_snapshot_read();
        assert_eq!(read.version, published.version);
        assert_eq!(read.epoch, published.epoch);
        assert_eq!(read.mode, Mode::Away, "读口不得另读后来变化的全局 MODE");
        assert_eq!(read.degraded, published.degraded);
        assert_eq!(read.data.total_count, published.data.total_count);
        assert_eq!(read.data.waiting_count, published.data.waiting_count);
        let json = serde_json::to_value(read).unwrap();
        assert_eq!(json["version"].as_u64(), Some(published.version));
        assert_eq!(json["epoch"].as_u64(), Some(published.epoch));
        assert_eq!(json["mode"].as_str(), Some("away"));
        assert_eq!(json["degraded"].as_bool(), Some(false));
        assert_eq!(json["data"]["totalCount"].as_u64(), Some(0));
    }

    #[test]
    fn current_or_scan_waits_for_successful_initial_snapshot() {
        let _guard = test_guard();
        reset_for_test();
        let flight = match try_start_scan(None) {
            ScanAdmission::Started(flight) => flight,
            _ => panic!("首扫屏障必须取得扫描单飞权"),
        };
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let scan = std::thread::spawn(move || {
            let _ = started_tx.send(());
            let _ = release_rx.recv();
            let published = publish(
                resp(SessionStatus::Idle),
                HashMap::new(),
                Default::default(),
                flight.started_ms,
                flight.epoch,
            );
            drop(flight);
            published
        });
        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("首扫应在屏障处等待");

        let (response_tx, response_rx) = mpsc::channel();
        let reader = std::thread::spawn(move || {
            response_tx.send(current_or_scan()).unwrap();
        });
        let early = response_rx.recv_timeout(SCAN_WAIT_LIMIT + Duration::from_millis(200));
        let returned_early = early.is_ok();

        release_tx.send(()).unwrap();
        let published = scan.join().expect("屏障首扫线程不得 panic");
        let response = match early {
            Ok(response) => response,
            Err(mpsc::RecvTimeoutError::Timeout) => response_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("成功发布首扫后读取方必须返回"),
            Err(mpsc::RecvTimeoutError::Disconnected) => panic!("读取线程意外退出"),
        };
        reader.join().expect("首读线程不得 panic");

        assert!(
            !returned_early,
            "成功首扫发布前不得把 degraded 空回执返回成普通空列表"
        );
        assert!(response.sessions.is_empty(), "本用例的成功扫描结果应为空");
        assert_eq!(response.total_count, published.data.total_count);
        assert!(!snapshot().unwrap().degraded);
    }

    #[test]
    fn scan_walk_timeout_keeps_previous_snapshot_and_recovers_next_round() {
        // NEEDS_FIX Important-4：接线测试共用生产容量计数器 → 统一隔离锁串行
        let _walk_isolation = crate::monitor::walk_budget::walk_test_guard();
        let _guard = test_guard();
        reset_for_test();
        // 上一轮缓存：正常发布 seed（v1）
        let seed = publish_for_test(|| resp(SessionStatus::Idle));
        std::thread::sleep(Duration::from_millis(5));
        // 注入慢遍历（1.2s）+ 150ms 预算（参数注入，Important-4）：本轮必然超预算
        set_scan_walk_override_for_test(Some(Box::new(|| {
            std::thread::sleep(Duration::from_millis(1200));
            crate::adapter::WalkedScan {
                #[cfg(target_os = "macos")]
                archive_scan: Default::default(),
                sessions: vec![],
                raw_sessions: vec![],
                suppressed_conflict_ids: std::collections::HashSet::new(),
                running_tools: Vec::new(),
                workbuddy_host_alive: false,
                observations: Vec::new(),
                hook_events: std::collections::HashMap::new(),
                persisted_clears: Default::default(),
                pending_clears: Default::default(),
                spool_groups: vec![],
                workbuddy_compensation:
                    crate::monitor::workbuddy_parser::WorkbuddyCompensationPlan::empty(),
                opencode_windows: Default::default(),
                window_creations: std::collections::HashMap::new(),
            }
        })));
        let started = Instant::now();
        let snap = scan_once_with_walk_budget_for_test(
            ScanReason::Periodic,
            Duration::from_millis(2000),
            Duration::from_millis(150),
        );
        let elapsed = started.elapsed();
        assert!(snap.degraded, "超时轮必须按降级快照返回");
        assert!(
            elapsed < Duration::from_secs(1),
            "超时轮必须有界返回（实际 {elapsed:?}）"
        );
        let kept = snapshot().unwrap();
        assert_eq!(
            kept.version, seed.version,
            "超时轮不得发布新快照——保留上一轮缓存结果"
        );
        // 下一轮恢复：撤掉慢遍历，新轮正常发布（worker 不死、节拍继续）
        set_scan_walk_override_for_test(None);
        let next = scan_once_with_limit(ScanReason::Event, Duration::from_millis(2000));
        assert!(!next.degraded, "撤掉慢遍历后下一轮必须恢复正常");
        assert!(next.version > seed.version, "恢复轮必须发布新版本");
    }

    /// NEEDS_FIX Important-1 回归：walk 失败轮（降级 Ok(None)、Event watermark 不确认）
    /// 必须获得**有界重试退避**。否则「过期 Event 批次 + 降级轮」组合成无等待重试风暴：
    /// 批次 5s 期限已过 → wait_event_batch 每圈立即放行 → 立即扫描 → 立即再降级 → 循环。
    #[test]
    fn degraded_rounds_back_off_event_batch_retries() {
        let _guard = test_guard();
        reset_for_test();
        assert!(wait_until_for_test(
            || WORKERS_ALIVE.load(Ordering::SeqCst) == 0,
            Duration::from_secs(3)
        ));
        let (tx, rx) = mpsc::channel::<ScanRequest>();
        set_worker_tx_for_test(Some(tx.clone()));
        let round_starts: Arc<Mutex<Vec<Instant>>> = Arc::new(Mutex::new(Vec::new()));
        let starts_for_round = Arc::clone(&round_starts);
        let round: WorkerRound = Box::new(move |_gen, _cadence, _rx, _request| {
            starts_for_round
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(Instant::now());
            // 模拟 walk 失败轮：不发布新快照（Ok(None)）、不确认 Event watermark
            None
        });
        // 过期 Event 批次（first_arrived 早于 5s 窗口 8s）→ 每圈立即放行
        let expired_event =
            scan_request_at_for_test(ScanReason::Event, Instant::now() - Duration::from_secs(8));
        tx.send(expired_event).unwrap();
        spawn_worker(rx, ScanReason::Periodic, round);
        // Minor 复审：断言按**实际相邻间隔**计，不按固定采样窗计数（慢 CI 脆）。
        // 观测窗 3s：至少两轮失败重试（退避不得停止重试），且全部相邻间隔 ≥ 400ms
        //（标称退避 500ms；快 CI 间隔只会更大，慢 CI 轮次更少但间隔判据不变）。
        // 修复前一次性运行证据：同窗形态 1.6s 采样 846,410 轮（间隔 ≈ 0）。
        std::thread::sleep(Duration::from_millis(3000));
        let starts = round_starts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        assert!(
            starts.len() >= 2,
            "退避不得停止重试（3s 观测窗内仅 {} 轮）",
            starts.len()
        );
        for pair in starts.windows(2) {
            let gap = pair[1].saturating_duration_since(pair[0]);
            assert!(
                gap >= Duration::from_millis(400),
                "降级轮之间必须有退避间隔（实际 {gap:?} = 无退避重试风暴）"
            );
        }
        // 收尾：模拟接管（代次推进）让 worker 退出——降级轮退避循环与 panic 恢复
        // 循环同型，通道断开只在回到 recv 分支时可见，接管检查（worker_is_current）
        // 是循环内每圈必经的退出缝。
        set_worker_tx_for_test(None);
        drop(tx);
        WORKER_GEN.fetch_add(1, Ordering::SeqCst);
        assert!(wait_until_for_test(
            || WORKERS_ALIVE.load(Ordering::SeqCst) == 0,
            Duration::from_secs(3)
        ));
    }

    #[test]
    fn ensure_fresh_returns_cached_within_window() {
        let _guard = test_guard();
        reset_for_test();
        let _ = publish_for_test(|| resp(SessionStatus::Idle));
        let s = ensure_fresh(Duration::from_secs(60), Duration::from_millis(10));
        assert_eq!(s.version, 1, "窗口内的快照不应触发补扫");
    }

    #[test]
    fn ensure_fresh_falls_back_when_no_scanner_thread() {
        let _guard = test_guard();
        reset_for_test();
        // 未 start（无通道）→ 后台 fallback 扫描完成后返回首次成功快照
        let s = ensure_fresh(Duration::from_secs(60), Duration::from_secs(10));
        assert!(s.version >= 1);
        assert!(!s.degraded);
    }

    #[test]
    fn ensure_fresh_without_sender_times_out_while_fallback_scan_continues() {
        let _guard = test_guard();
        reset_for_test();
        let seeded = publish_for_test(|| resp(SessionStatus::Idle));
        std::thread::sleep(Duration::from_millis(1));

        let (scan_started_tx, scan_started_rx) = mpsc::channel();
        let (release_scan_tx, release_scan_rx) = mpsc::channel();
        set_scan_start_probe_for_test(Box::new(move |_| {
            let _ = scan_started_tx.send(());
            let _ = release_scan_rx.recv();
        }));
        let (result_tx, result_rx) = mpsc::channel();
        let caller = std::thread::spawn(move || {
            let result = ensure_fresh(Duration::ZERO, Duration::from_millis(50));
            result_tx.send(result).unwrap();
        });

        scan_started_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("无 sender 时应启动后台 fallback 扫描");
        let early_result = result_rx.recv_timeout(Duration::from_millis(250));
        let deadline_returned = early_result.is_ok();
        let scan_still_running = IN_FLIGHT.load(Ordering::SeqCst);

        release_scan_tx.send(()).unwrap();
        let result = match early_result {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => result_rx
                .recv_timeout(Duration::from_secs(10))
                .expect("释放扫描屏障后动作读取线程必须退出"),
            Err(mpsc::RecvTimeoutError::Disconnected) => panic!("动作读取线程意外退出"),
        };
        caller.join().expect("动作读取线程不得 panic");
        assert!(
            deadline_returned,
            "无 sender 分支必须遵守调用方 wait，不能同步等完整扫描"
        );
        assert!(result.degraded, "短 deadline 到期必须返回 degraded 快照");
        assert!(scan_still_running, "调用方超时不得取消后台扫描");
        assert!(wait_until_for_test(
            || snapshot().is_some_and(|s| s.version > seeded.version)
                && !IN_FLIGHT.load(Ordering::SeqCst)
                && !FALLBACK_SCAN_LAUNCHED.load(Ordering::SeqCst),
            Duration::from_secs(10)
        ));
    }

    #[test]
    fn ensure_fresh_uses_caller_deadline_for_existing_scan() {
        let _guard = test_guard();
        reset_for_test();
        let seeded = publish_for_test(|| resp(SessionStatus::Idle));
        let flight = match try_start_scan(None) {
            ScanAdmission::Started(flight) => flight,
            _ => panic!("慢扫描应取得单飞权"),
        };
        let (scan_started_tx, scan_started_rx) = mpsc::channel();
        let (release_scan_tx, release_scan_rx) = mpsc::channel();
        let scan = std::thread::spawn(move || {
            let _ = scan_started_tx.send(());
            let _ = release_scan_rx.recv();
            let published = publish(
                resp(SessionStatus::Idle),
                HashMap::new(),
                Default::default(),
                flight.started_ms,
                flight.epoch,
            );
            drop(flight);
            published
        });
        scan_started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("慢扫描应在屏障处等待");

        let (tx, _rx) = mpsc::channel();
        set_test_tx_for_test(Some(tx));
        let (result_tx, result_rx) = mpsc::channel();
        let caller = std::thread::spawn(move || {
            let result = ensure_fresh(Duration::ZERO, Duration::from_millis(50));
            result_tx.send(result).unwrap();
        });
        let early_result = result_rx.recv_timeout(Duration::from_millis(250));
        let deadline_returned = early_result.is_ok();
        let scan_still_running = IN_FLIGHT.load(Ordering::SeqCst);

        release_scan_tx.send(()).unwrap();
        let result = match early_result {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => result_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("释放慢扫描后动作读取线程必须退出"),
            Err(mpsc::RecvTimeoutError::Disconnected) => panic!("动作读取线程意外退出"),
        };
        caller.join().expect("动作读取线程不得 panic");
        let published = scan.join().expect("慢扫描线程不得 panic");
        set_test_tx_for_test(None);

        assert!(deadline_returned, "已有慢扫描也必须遵守调用方 wait");
        assert!(result.degraded);
        assert_eq!(result.version, seeded.version);
        assert!(scan_still_running, "等待超时不得清除在飞标志");
        assert!(published.version > seeded.version);
        assert!(!IN_FLIGHT.load(Ordering::SeqCst));
    }

    /// Task 2（F4/F6）：窗口级 watching——每个 WebView 独立记账。
    /// 某窗口 false→true（或新窗口首次 true）就是该窗口的上升沿，命令层据此补扫：
    /// 「桌宠已展开时主窗重新聚焦」也必须能刷新（旧的全局上升沿会吞掉这一情形）。
    #[test]
    fn per_window_watching_reports_rising_edge_for_each_window() {
        let _guard = test_guard();
        reset_for_test();
        assert!(set_user_watching("main", true), "首次开始观察 = 上升沿");
        assert!(!set_user_watching("main", true), "心跳续期不是上升沿");
        assert!(
            set_user_watching("pet", true),
            "另一窗口首次在看也是上升沿（桌宠在场不吞主窗聚焦）"
        );
        assert!(!set_user_watching("pet", true), "pet 续期不是上升沿");
        assert!(user_watching(), "任一窗口在看 = 总体在看");
        assert!(!set_user_watching("pet", false), "单窗退出不是上升沿");
        assert!(user_watching(), "main 仍在看");
        assert!(
            !set_user_watching("main", false),
            "最后一个窗口退出是下降沿"
        );
        assert!(!user_watching(), "全部窗口退出后不再是在看");
        assert!(
            set_user_watching("main", true),
            "全部退出后重新观察 = 上升沿"
        );
    }

    /// Task 2：TTL 按窗口判定——心跳断供超过 90s 的窗口不再算「在看」，
    /// 它重新上报时算该窗口的上升沿（窗口从不可见→可见允许一次即时刷新）。
    /// 6.3：注入单调 Duration（不受进程启动时刻/墙上时间影响）。
    #[test]
    fn expired_window_does_not_count_as_watching_and_reentry_is_rising_edge() {
        let _guard = test_guard();
        reset_for_test();
        let now = WATCH_TTL * 3;
        {
            let mut map = WATCH_STATE.lock().unwrap_or_else(|e| e.into_inner());
            map.insert(
                "pet".to_string(),
                WatchState {
                    watching: true,
                    last_seen: now - WATCH_TTL - Duration::from_millis(1),
                },
            );
            map.insert(
                "main".to_string(),
                WatchState {
                    watching: true,
                    last_seen: now,
                },
            );
        }
        assert!(user_watching_at(now), "未过期的 main 仍算在看");
        assert!(
            set_user_watching_at("pet", true, now),
            "过期窗口重新上报 = 该窗口上升沿"
        );
        // 过期项在写入时被修剪，不会长期占着 map
        let map_len = WATCH_STATE.lock().unwrap_or_else(|e| e.into_inner()).len();
        assert_eq!(map_len, 2, "只剩 main 与刚续期的 pet");

        {
            let mut map = WATCH_STATE.lock().unwrap_or_else(|e| e.into_inner());
            for st in map.values_mut() {
                st.last_seen = now - WATCH_TTL - Duration::from_millis(1);
            }
        }
        assert!(!user_watching_at(now), "全部窗口过期后不再是在看");
    }

    /// 6.3：心跳 TTL 边界（纯 Duration 单调时间）——恰满 90s 即过期，前 1ms 有效
    #[test]
    fn watch_ttl_boundary_is_exact_on_monotonic_time() {
        let now = WATCH_TTL * 2;
        assert!(watch_fresh(now, now), "刚上报的心跳必须有效");
        assert!(watch_fresh(now - WATCH_TTL + Duration::from_millis(1), now));
        assert!(!watch_fresh(now - WATCH_TTL, now), "恰满 TTL 即过期");
        assert!(!watch_fresh(
            now - WATCH_TTL - Duration::from_millis(1),
            now
        ));
    }

    /// Task 2：`scan_epoch` 在扫描**启动**时 +1（不是发布时）——F5 据此判定
    /// 「某次扫描是否晚于变更」。探测钩子在启动点断言：此刻已可见新 epoch，
    /// 而共享快照仍是上一份（发布尚未发生）。
    #[test]
    fn epoch_increments_at_scan_start_and_is_written_into_snapshot() {
        let _guard = test_guard();
        reset_for_test();
        let seeded = publish_for_test(|| resp(SessionStatus::Idle));
        let observed = Arc::new(Mutex::new(None::<(u64, Option<u64>)>));
        let sink = observed.clone();
        set_scan_start_probe_for_test(Box::new(move |epoch| {
            *sink.lock().unwrap_or_else(|e| e.into_inner()) =
                Some((epoch, snapshot().map(|s| s.epoch)));
        }));
        let snap = scan_once_with_limit(ScanReason::Periodic, Duration::from_millis(50));
        let (epoch_at_start, published_before) = observed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .expect("扫描启动钩子必须被调用");
        assert_eq!(
            epoch_at_start, snap.epoch,
            "快照 epoch 必须来自扫描启动时递增的值"
        );
        assert!(
            snap.epoch > seeded.epoch,
            "epoch 必须单调递增（{} -> {}）",
            seeded.epoch,
            snap.epoch
        );
        assert_eq!(
            published_before,
            Some(seeded.epoch),
            "启动点共享快照仍是上一份：证明 epoch 先于发布递增"
        );
        assert_eq!(scan_epoch(), snap.epoch);
        let next = publish_for_test(|| resp(SessionStatus::Idle));
        assert!(next.epoch > snap.epoch, "后续发布 epoch 继续单调");
    }

    /// Task 2：`scan-bus-snapshot` 载荷纯函数——字段齐全、reason/mode 用小写线名、
    /// data 随响应走 camelCase（前端直接 setQueryData，无需再拉 IPC）。
    #[test]
    fn snapshot_payload_contains_full_snapshot_fields() {
        let _guard = test_guard();
        reset_for_test();
        *MODE.lock().unwrap_or_else(|e| e.into_inner()) = Mode::Away;
        let snap = publish_for_test(|| SessionsResponse {
            sessions: vec![session("s1", AgentType::Claude, SessionStatus::Waiting)],
            total_count: 1,
            waiting_count: 1,
        });
        *MODE.lock().unwrap_or_else(|e| e.into_inner()) = Mode::Active;
        let payload = snapshot_payload(&snap, ScanReason::Event, 1_700_000_000_123);
        assert_eq!(payload["version"].as_u64(), Some(snap.version));
        assert_eq!(payload["epoch"].as_u64(), Some(snap.epoch));
        assert_eq!(payload["reason"].as_str(), Some("event"));
        assert_eq!(payload["scannedAtMs"].as_i64(), Some(1_700_000_000_123));
        assert_eq!(payload["mode"].as_str(), Some("away"));
        assert_eq!(payload["degraded"].as_bool(), Some(false));
        assert_eq!(payload["data"]["totalCount"].as_u64(), Some(1));
        assert_eq!(payload["data"]["waitingCount"].as_u64(), Some(1));
        assert!(payload["data"]["sessions"].is_array());
        assert!(
            payload["data"].get("total_count").is_none(),
            "data 必须 camelCase（与 get_all_sessions 契约一致）"
        );
    }

    /// Task 2：事件 reason 标签覆盖全部真实发布路径（ColdStart/Periodic/Event/Action）
    #[test]
    fn reason_event_labels_cover_all_publish_paths() {
        assert_eq!(reason_event_label(ScanReason::ColdStart), "cold_start");
        assert_eq!(reason_event_label(ScanReason::Periodic), "periodic");
        assert_eq!(reason_event_label(ScanReason::Event), "event");
        assert_eq!(reason_event_label(ScanReason::Action), "action");
    }

    /// Fix 1：事件扫描的最小间隔跟随时长档位，但硬顶 5s。
    /// Away 档 30s 的间隔太长——hook 事件 30s TTL 会过期，孤立事件必须把扫描提前。
    #[test]
    fn event_min_gap_follows_mode_capped_at_five_seconds() {
        assert_eq!(
            event_min_gap(Duration::from_secs(2)),
            Duration::from_secs(2),
            "Active 档的最小间隔就是档位间隔"
        );
        assert_eq!(
            event_min_gap(Duration::from_secs(10)),
            Duration::from_secs(5),
            "Idle 档硬顶 5s"
        );
        assert_eq!(
            event_min_gap(Duration::from_secs(30)),
            Duration::from_secs(5),
            "Away 档硬顶 5s"
        );
    }

    /// F6 回归锁：孤立 Event 有 500ms 合批与到达时刻 deadline，等待期间 Action 不得被裸 sleep 阻塞。
    #[test]
    fn event_batch_uses_interruptible_deadline_wait() {
        let src = include_str!("scan_bus.rs");
        let impl_end = src.find("mod tests").expect("测试模块标记缺失");
        let anchor = "let scan_request = if matches!(reason, ScanReason::Event)";
        let idx = src.find(anchor).expect("scan_bus.rs 缺少 Event 节流分支");
        assert!(idx < impl_end, "锚点必须命中实现处的节流分支");
        let open = idx + src[idx..].find('{').expect("Event 分支缺少左括号");
        let mut depth = 0usize;
        let mut close = None;
        for (offset, ch) in src[open..].char_indices() {
            match ch {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(open + offset);
                        break;
                    }
                }
                _ => {}
            }
        }
        let close = close.expect("Event 节流分支缺少右括号");
        let branch = &src[idx..=close];
        assert!(
            branch.contains("wait_event_batch"),
            "Event 分支必须使用到达时间调度器，实际分支: {branch}"
        );
        assert!(
            !branch.contains("sleep("),
            "事件延后不得裸睡（会阻塞 Action），实际分支: {branch}"
        );
        let wait_fn = src
            .find("fn wait_event_batch(")
            .expect("缺少 wait_event_batch");
        let wait_end = src[wait_fn..]
            .find("\n}\n")
            .map(|i| wait_fn + i + 2)
            .unwrap_or(src.len());
        let wait_body = &src[wait_fn..wait_end];
        assert!(
            wait_body.contains("recv_timeout") && wait_body.contains("event_batch_due_at"),
            "Event 等待必须同时监听新唤醒并使用绝对 deadline"
        );
        assert!(
            src.contains("EVENT_BATCH_WINDOW")
                && src.contains("EVENT_BATCH_DEADLINE")
                && src.contains("fn event_min_gap(")
                && src.contains("fn wait_event_batch("),
            "事件最小间隔与可中断等待须为独立纯函数（可单测）"
        );
    }

    #[test]
    fn event_arrival_time_is_captured_under_the_watermark_lock() {
        let src = include_str!("scan_bus.rs");
        let start = src
            .find("\nfn scan_request_with_clock(")
            .expect("request construction must have a clock-injection seam");
        let end = src[start..]
            .find("\n}\n")
            .map(|i| start + i + 2)
            .expect("request construction must close");
        let body = &src[start..=end];
        let lock = body
            .find("EVENT_LEDGER.lock()")
            .expect("event ledger must be locked before assigning its sequence");
        let timestamp = body
            .find("let arrived_at = clock();")
            .expect("request arrival time must be captured by the clock seam");
        assert!(
            lock < timestamp,
            "arrival timestamp and event watermark must share the ledger ordering"
        );
    }

    /// Fix 2：扫描 hang 时等待方必须有上限——超时返回最近快照（版本不变），
    /// 且**不得**清掉在飞位（否则会放进第二份并发扫描）。
    #[test]
    fn scan_wait_timeout_returns_recent_snapshot_without_version_bump() {
        let _guard = test_guard();
        reset_for_test();
        let seeded = publish_for_test(|| resp(SessionStatus::Idle));
        set_in_flight_for_test(true); // 模拟一次卡住的在飞扫描
        let started = Instant::now();
        let got = scan_once_with_limit(ScanReason::Action, Duration::from_millis(100));
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "等待上限必须生效（实际 {:?}）",
            started.elapsed()
        );
        assert_eq!(
            got.version, seeded.version,
            "超时应返回旧快照，不发布新版本"
        );
        assert_eq!(version(), seeded.version, "超时不得推进版本号");
        assert!(
            IN_FLIGHT.load(Ordering::SeqCst),
            "等待方不得清掉在飞位（并发第二份扫描会污染快照）"
        );
        set_in_flight_for_test(false);
    }

    /// Fix 2：看门狗判定（纯函数）——超阈值才告警，同一段 hang 每 120s 最多一次。
    /// 刻意**不**做「超时强杀」：清在飞位会放进第二份并发扫描，hang 只能靠重启恢复。
    #[test]
    fn hang_alert_fires_after_threshold_and_not_repeats_within_interval() {
        // 未在飞 / 无起点 → 不告警
        assert_eq!(hang_alert_age(false, 1_000, 200_000, 0), None);
        assert_eq!(hang_alert_age(true, 0, 200_000, 0), None);
        // 恰在阈值上不算超（必须 > 120s）
        assert_eq!(hang_alert_age(true, 10_000, 10_000 + 120_000, 0), None);
        let first = hang_alert_age(true, 10_000, 10_000 + 120_001, 0);
        assert_eq!(first, Some(120_001));
        // 上次告警后 120s 内不重复
        let alert_at = 10_000 + 120_001;
        assert_eq!(
            hang_alert_age(true, 10_000, alert_at + 119_999, alert_at),
            None
        );
        // 满 120s 再告警
        assert_eq!(
            hang_alert_age(true, 10_000, alert_at + 120_000, alert_at),
            Some(alert_at + 120_000 - 10_000)
        );
    }

    /// 6.2：panic 恢复路径——退避 500ms 后**立即**恢复扫描，不叠加档位间隔。
    /// 旧实现（sleep 500ms + 按档位等待）在 Away 档最坏 30.5s，突破 F1 ≤30s 门禁。
    #[test]
    fn panic_recovery_backs_off_then_scans_immediately_within_30s() {
        // 正常路径等待档位间隔；恢复路径与档位无关（三种档位一律 500ms）
        for interval in [
            Mode::Active.interval(),
            Mode::Idle.interval(),
            Mode::Away.interval(),
        ] {
            assert_eq!(next_scan_wait(false, interval), interval);
            assert_eq!(
                next_scan_wait(true, interval),
                PANIC_BACKOFF,
                "panic 后的等待不得叠加档位间隔（Away 30.5s 即由此而来）"
            );
        }
        // 最坏恢复时延 = 退避 + 恢复扫描自身的单飞等待上限（超时降级返回，本轮仍结束）
        let worst = PANIC_BACKOFF + SCAN_WAIT_LIMIT;
        assert!(
            worst <= RECOVERY_BOUND,
            "panic 恢复最坏 {worst:?} 必须 ≤ {RECOVERY_BOUND:?}"
        );
        assert_eq!(RECOVERY_BOUND, Duration::from_secs(30), "F1 门禁是 30s");
        assert_eq!(PANIC_BACKOFF, Duration::from_millis(500));

        // 虚拟时钟推演：连续 panic 时每次恢复扫描都在上一次退避后立即发起
        // （间隔恰为 500ms，≥500ms 的防风暴下限），首次恢复远早于 30s。
        let mut clock = Duration::ZERO;
        let mut starts = Vec::new();
        for _ in 0..10 {
            clock += next_scan_wait(true, Mode::Away.interval());
            starts.push(clock);
        }
        assert_eq!(starts[0], PANIC_BACKOFF);
        assert!(starts[0] <= RECOVERY_BOUND, "首次恢复必须 ≤30s");
        for pair in starts.windows(2) {
            assert!(
                pair[1] - pair[0] >= Duration::from_millis(500),
                "连续 panic 必须保留 ≥500ms 退避（防风暴）"
            );
        }
    }

    /// 6.3：进程级单调时钟只前进；且与 `Instant` 同一基准（不同调用间可安全相减）
    #[test]
    fn mono_now_is_monotonic_and_shared_across_calls() {
        let baseline = mono_now();
        let instant = Instant::now();
        std::thread::sleep(Duration::from_millis(5));
        let later = mono_now();
        assert!(later >= baseline, "单调时钟不得回退");
        assert!(later > baseline, "跨 5ms 的两次采样必须前进");
        // 每次调用都基于同一 OnceLock 起点：增量与 Instant 自测一致（允许调度抖动）
        assert!(later - baseline >= Duration::from_millis(4));
        assert!(instant.elapsed() >= Duration::from_millis(4));
        assert!(mono_now_ms() >= 1, "0 是「未设置」哨兵，单调毫秒下限为 1");
    }

    /// 6.3 回归锁：节奏/心跳/超时/hang 判定全部读单调时钟；墙上时间只用于展示面。
    #[test]
    fn duration_decisions_read_only_the_monotonic_clock() {
        let src = include_str!("scan_bus.rs");
        let impl_end = src.find("mod tests").expect("测试模块标记缺失");
        let body = &src[..impl_end];
        assert!(body.contains("fn mono_now() -> Duration"));
        assert!(body.contains("fn mono_now_ms() -> u64"));
        assert!(
            body.contains("Cadence::new(mono_now())"),
            "Cadence 必须注入单调时钟"
        );
        assert!(
            body.contains("cadence.observe(signals, mono_now())"),
            "Cadence 观测必须注入单调时钟"
        );
        assert!(
            body.contains("last_seen: Duration"),
            "心跳时刻必须是单调 Duration"
        );
        assert!(body.contains("static SCAN_STARTED_MS: AtomicU64"));
        assert!(body.contains("static LAST_TIMEOUT_MS: AtomicU64"));
        // 墙上时间只允许出现在两个展示面：payload 的 scannedAtMs 与 stats 的 updated_at
        assert_eq!(
            body.matches("Utc::now").count(),
            2,
            "chrono 墙上时间只允许在 wall_ms / write_stats 两处（展示面）"
        );
        assert!(body.contains("fn wall_ms() -> i64"));
    }

    #[test]
    fn event_arrivals_499ms_apart_across_ticks_share_batch() {
        let first_at = Instant::now();
        let requests = [
            ScanRequest {
                reason: ScanReason::Event,
                arrived_at: first_at,
                event_watermark: 10,
            },
            ScanRequest {
                reason: ScanReason::Event,
                arrived_at: first_at + Duration::from_millis(499),
                event_watermark: 11,
            },
        ];

        let (batch, pending) = coalesce_event_requests(&requests).unwrap();
        assert_eq!(batch.first_arrived, first_at);
        assert_eq!(batch.event_watermark, 11);
        assert_eq!(
            batch.coalesce_deadline,
            first_at + Duration::from_millis(500)
        );
        assert!(pending.is_empty());
    }

    #[test]
    fn event_after_500ms_window_remains_independent() {
        let first_at = Instant::now();
        let later = ScanRequest {
            reason: ScanReason::Event,
            arrived_at: first_at + Duration::from_millis(501),
            event_watermark: 12,
        };
        let requests = [
            ScanRequest {
                reason: ScanReason::Event,
                arrived_at: first_at,
                event_watermark: 10,
            },
            later,
        ];

        let (batch, pending) = coalesce_event_requests(&requests).unwrap();
        assert_eq!(batch.event_watermark, 10);
        assert_eq!(pending, vec![later]);
    }

    #[test]
    fn event_deadline_counts_time_queued_during_slow_scan() {
        let first_at = Instant::now();
        let (batch, _) = coalesce_event_requests(&[ScanRequest {
            reason: ScanReason::Event,
            arrived_at: first_at,
            event_watermark: 20,
        }])
        .unwrap();
        let slow_scan_completed = first_at + Duration::from_secs(8);
        let due_at = event_batch_due_at(&batch, slow_scan_completed, Duration::from_secs(30));

        assert_eq!(due_at, first_at + Duration::from_secs(5));
        assert!(due_at <= slow_scan_completed, "过期 deadline 应立即执行");
    }

    #[test]
    fn event_during_scan_has_newer_dirty_watermark() {
        let _guard = test_guard();
        reset_for_test();
        let first = scan_request_at_for_test(ScanReason::Event, Instant::now());
        let captured = first.event_watermark;
        let during_scan =
            scan_request_at_for_test(ScanReason::Event, first.arrived_at + Duration::from_secs(2));

        assert!(during_scan.event_watermark > captured);
        acknowledge_event_watermark(captured);
        assert_eq!(pending_event_requests(), vec![during_scan]);
    }

    #[test]
    fn deadline_rechecks_ledger_for_same_window_event_before_channel_send() {
        let _guard = test_guard();
        reset_for_test();
        let first_arrival = Instant::now() - Duration::from_millis(501);
        let first = scan_request_at_for_test(ScanReason::Event, first_arrival);
        let batch = pending_event_batch().expect("first event must create a batch");
        let same_window = scan_request_at_for_test(
            ScanReason::Event,
            first_arrival + Duration::from_millis(499),
        );
        let (_tx, rx) = mpsc::channel::<ScanRequest>();

        let request = wait_event_batch(
            &rx,
            batch,
            first_arrival - Duration::from_secs(10),
            Duration::from_secs(5),
            WORKER_GEN.load(Ordering::SeqCst),
        )
        .expect("due batch must still exist");

        assert_eq!(request.event_watermark, same_window.event_watermark);
        assert!(request.event_watermark > first.event_watermark);
        reset_for_test();
    }

    #[test]
    fn slow_scan_event_keeps_arrival_deadline_for_followup_scan() {
        let _guard = test_guard();
        reset_for_test();
        assert!(wait_until_for_test(
            || WORKERS_ALIVE.load(Ordering::SeqCst) == 0,
            Duration::from_secs(3)
        ));

        let (tx, rx) = mpsc::channel::<ScanRequest>();
        set_worker_tx_for_test(Some(tx.clone()));
        let (initial_scan_started_tx, initial_scan_started_rx) = mpsc::channel();
        let (release_initial_tx, release_initial_rx) = mpsc::channel();
        let (event_scan_tx, event_scan_rx) = mpsc::channel();
        let round: WorkerRound = Box::new(
            move |_gen: u64,
                  _cadence: &mut Cadence,
                  _rx: &mpsc::Receiver<ScanRequest>,
                  request: ScanRequest| {
                acknowledge_event_watermark(request.event_watermark);
                if matches!(request.reason, ScanReason::ColdStart) {
                    initial_scan_started_tx.send(()).unwrap();
                    release_initial_rx.recv().unwrap();
                } else if matches!(request.reason, ScanReason::Event) {
                    event_scan_tx.send(request).unwrap();
                }
                Some(Instant::now())
            },
        );
        spawn_worker(rx, ScanReason::ColdStart, round);
        initial_scan_started_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("冷启动扫描必须进入屏障");

        // 用事件到达时刻构造慢扫期间已超时的事件；释放扫描后不得从完成时重新等 5 秒。
        let first_arrival = Instant::now() - Duration::from_secs(8);
        let first_event = scan_request_at_for_test(ScanReason::Event, first_arrival);
        let independent_event = scan_request_at_for_test(
            ScanReason::Event,
            first_arrival + Duration::from_millis(501),
        );
        tx.send(first_event).unwrap();
        tx.send(independent_event).unwrap();
        release_initial_tx.send(()).unwrap();
        let first_scan = event_scan_rx
            .recv_timeout(Duration::from_millis(300))
            .expect("deadline 已经过期，慢扫结束后应立即执行 Event followup");
        assert_eq!(first_scan.event_watermark, first_event.event_watermark);
        let second_scan = event_scan_rx
            .recv_timeout(Duration::from_millis(300))
            .expect("500ms 窗口外的独立 Event 必须保留为下一批");
        assert_eq!(
            second_scan.event_watermark,
            independent_event.event_watermark
        );
        assert!(pending_event_requests().is_empty());

        set_worker_tx_for_test(None);
        drop(tx);
        assert!(wait_until_for_test(
            || WORKERS_ALIVE.load(Ordering::SeqCst) == 0,
            Duration::from_secs(3)
        ));
    }

    #[test]
    fn event_gap_uses_scan_publish_time_not_worker_round_end() {
        let _guard = test_guard();
        reset_for_test();
        assert!(wait_until_for_test(
            || WORKERS_ALIVE.load(Ordering::SeqCst) == 0,
            Duration::from_secs(3)
        ));

        let (tx, rx) = mpsc::channel::<ScanRequest>();
        set_worker_tx_for_test(Some(tx.clone()));
        let (cold_round_tx, cold_round_rx) = mpsc::channel();
        let (event_scan_tx, event_scan_rx) = mpsc::channel();
        let round: WorkerRound = Box::new(
            move |_gen: u64,
                  _cadence: &mut Cadence,
                  _rx: &mpsc::Receiver<ScanRequest>,
                  request: ScanRequest| {
                acknowledge_event_watermark(request.event_watermark);
                if matches!(request.reason, ScanReason::ColdStart) {
                    cold_round_tx.send(()).unwrap();
                    // 模拟扫描早已发布，但 round 余下工作刚刚结束。
                    Some(Instant::now() - Duration::from_secs(10))
                } else if matches!(request.reason, ScanReason::Event) {
                    event_scan_tx.send(()).unwrap();
                    Some(Instant::now())
                } else {
                    None
                }
            },
        );
        spawn_worker(rx, ScanReason::ColdStart, round);
        cold_round_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("冷启动 round 必须完成");

        let event = scan_request(ScanReason::Event);
        tx.send(event).unwrap();
        let scanned_within_coalesce_window = event_scan_rx
            .recv_timeout(Duration::from_millis(800))
            .is_ok();

        set_worker_tx_for_test(None);
        drop(tx);
        assert!(wait_until_for_test(
            || WORKERS_ALIVE.load(Ordering::SeqCst) == 0,
            Duration::from_secs(3)
        ));
        assert!(
            scanned_within_coalesce_window,
            "最小间隔应从扫描发布时刻计算，worker round 的尾部工作不应再加 5 秒"
        );
    }

    #[test]
    fn action_preempts_event_batch_and_gap_wait() {
        let _guard = test_guard();
        reset_for_test();
        let event = scan_request_at_for_test(ScanReason::Event, Instant::now());
        let action = scan_request(ScanReason::Action);
        let (tx, rx) = mpsc::channel::<ScanRequest>();
        tx.send(action).unwrap();
        let batch = pending_event_batch().expect("Event ledger must expose first batch");
        let started = Instant::now();

        let request = wait_event_batch(
            &rx,
            batch,
            Instant::now(),
            Duration::from_secs(30),
            WORKER_GEN.load(Ordering::SeqCst),
        )
        .expect("Action must preempt Event wait");

        assert_eq!(request.reason, ScanReason::Action);
        assert_eq!(request.event_watermark, event.event_watermark);
        assert!(started.elapsed() < Duration::from_millis(100));
        reset_for_test();
    }

    /// R3：ensure_fresh 超时必须返回 degraded=true 的快照，并在 30s 窗口内把
    /// `scan_bus_status.degraded` 置真；超窗后（纯函数注入时钟）恢复 false。
    #[test]
    fn ensure_fresh_timeout_marks_degraded() {
        let _guard = test_guard();
        reset_for_test();
        let (tx, _rx) = mpsc::channel();
        set_test_tx_for_test(Some(tx));
        set_in_flight_for_test(true); // 无快照 + 在飞：补扫永远等不到新快照
        let snap = ensure_fresh(Duration::from_secs(2), Duration::from_millis(100));
        assert!(snap.degraded, "超时返回的快照必须标记 degraded");
        let status = crate::commands::session::scan_bus_status();
        assert_eq!(
            status.get("degraded").and_then(|x| x.as_bool()),
            Some(true),
            "超时后 state.degraded 必须为 true"
        );
        assert!(
            status
                .get("snapshotAgeMs")
                .and_then(|x| x.as_u64())
                .is_none(),
            "无快照时 snapshotAgeMs 必须为 null"
        );
        // 30s 窗口：29.9s 仍降级，满 30s 恢复
        let now = 1_000_000;
        assert!(status_degraded(false, 0, now - 29_999, now));
        assert!(!status_degraded(false, 0, now - 30_000, now));
        assert!(!status_degraded(false, 0, 0, now));
        // hang 判定仍优先
        assert!(status_degraded(true, now - 120_001, 0, now));
        set_test_tx_for_test(None);
        set_in_flight_for_test(false);
    }

    /// R4：stats 单行 JSON 必须包含计数、最近一轮元数据与 F8 的进程刷新耗时。
    #[test]
    fn stats_payload_contains_count_f8_and_last_round_fields() {
        let runtime = runtime_observability();
        let payload = stats_json(StatsWrite {
            total: 42,
            reason: ScanReason::Event,
            version: 7,
            duration_ms: 31,
            sessions: 3,
            process_refresh_ms: 12,
            updated_at: "2026-10-30T12:00:00.000Z",
            runtime: &runtime,
        });
        assert!(!payload.contains('\n'), "stats 必须是单行 JSON（覆盖写）");
        let v: serde_json::Value = serde_json::from_str(&payload).expect("stats 必须是合法 JSON");
        assert_eq!(v["total"].as_u64(), Some(42));
        assert_eq!(v["last_reason"].as_str(), Some("Event"));
        assert_eq!(v["last_version"].as_u64(), Some(7));
        assert_eq!(v["last_duration_ms"].as_u64(), Some(31));
        assert_eq!(v["last_sessions"].as_u64(), Some(3));
        assert_eq!(v["last_process_refresh_ms"].as_u64(), Some(12));
        assert_eq!(v["updated_at"].as_str(), Some("2026-10-30T12:00:00.000Z"));
        assert!(v["runtime"]["runId"].as_str().is_some());
        assert_eq!(
            v["runtime"]["processId"].as_u64(),
            Some(std::process::id() as u64)
        );
    }

    #[test]
    fn runtime_observability_reports_identity_reason_counts_and_failure_state() {
        let _guard = test_guard();
        reset_for_test();
        let initial = runtime_observability();
        assert_eq!(initial.action_scans, 0);
        assert_eq!(initial.event_scans, 0);
        assert_eq!(initial.periodic_scans, 0);
        assert_eq!(initial.cold_start_scans, 0);
        assert_eq!(initial.consecutive_failures, 0);
        assert_eq!(initial.retry_backoff_remaining_ms, 0);
        assert_eq!(initial.worker_restarts, 0);
        assert_eq!(initial.mutation_wait_p95_ms, None);
        assert_eq!(initial.mutation_wait_samples, 0);

        record_scan_reason(ScanReason::Action);
        record_scan_reason(ScanReason::Event);
        record_scan_reason(ScanReason::Periodic);
        record_scan_reason(ScanReason::ColdStart);
        record_worker_round(false);
        record_worker_round(false);
        RETRY_BACKOFF_UNTIL_MS.store(mono_now_ms() + 500, Ordering::SeqCst);
        LAST_SCAN_DURATION_MS.store(123, Ordering::SeqCst);
        WORKER_RESTARTS.store(3, Ordering::SeqCst);

        let metrics = runtime_observability();
        assert!(!metrics.run_id.is_empty());
        assert_eq!(metrics.process_id, std::process::id());
        assert!(metrics.target.is_some());
        assert_eq!(metrics.action_scans, 1);
        assert_eq!(metrics.event_scans, 1);
        assert_eq!(metrics.periodic_scans, 1);
        assert_eq!(metrics.cold_start_scans, 1);
        assert_eq!(metrics.consecutive_failures, 2);
        assert!(metrics.retry_backoff_remaining_ms <= 500);
        assert_eq!(metrics.worker_restarts, 3);
        assert_eq!(metrics.last_duration_ms, 123);
    }

    #[test]
    fn successful_worker_round_clears_consecutive_failures() {
        let _guard = test_guard();
        reset_for_test();
        record_worker_round(false);
        record_worker_round(false);
        record_worker_round(true);
        assert_eq!(runtime_observability().consecutive_failures, 0);
    }

    #[test]
    fn mutation_wait_p95_uses_nearest_rank_from_recent_samples() {
        let _guard = test_guard();
        reset_for_test();
        for value in [10, 20, 30, 40] {
            record_mutation_wait_sample_ms(value);
        }
        assert_eq!(mutation_wait_p95_ms(), Some(40));
        assert_eq!(mutation_wait_sample_count(), 4);
    }

    /// R4：stats 写入后可被脚本按同一字段名读回（覆盖写，旧内容不残留）。
    #[test]
    fn stats_file_is_overwritten_with_latest_round() {
        let dir = std::env::temp_dir().join(format!("tuvis-stats-test-{}", std::process::id()));
        let path = dir.join("scan_bus_stats.json");
        let runtime = runtime_observability();
        write_stats_to(
            &path,
            &stats_json(StatsWrite {
                total: 1,
                reason: ScanReason::ColdStart,
                version: 1,
                duration_ms: 10,
                sessions: 0,
                process_refresh_ms: 5,
                updated_at: "t1",
                runtime: &runtime,
            }),
        );
        write_stats_to(
            &path,
            &stats_json(StatsWrite {
                total: 2,
                reason: ScanReason::Periodic,
                version: 2,
                duration_ms: 11,
                sessions: 1,
                process_refresh_ms: 6,
                updated_at: "t2",
                runtime: &runtime,
            }),
        );
        let text = std::fs::read_to_string(&path).expect("stats 文件应存在");
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["total"].as_u64(), Some(2));
        assert_eq!(v["last_reason"].as_str(), Some("Periodic"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stats_payload_is_built_under_the_publication_lock() {
        let _guard = test_guard();
        let dir = std::env::temp_dir().join(format!("tuvis-stats-lock-{}", std::process::id()));
        let path = dir.join("scan_bus_stats.json");
        write_stats_using(&path, || {
            assert!(
                STATS_FILE_LOCK.try_lock().is_err(),
                "runtime metrics must be read after acquiring the same lock used for publication"
            );
            "{\"built_under_lock\":true}".to_string()
        });
        let value: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(value["built_under_lock"].as_bool(), Some(true));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stats_target_stays_old_until_atomic_replacement() {
        let dir = std::env::temp_dir().join(format!("tuvis-stats-atomic-{}", std::process::id()));
        let path = dir.join("scan_bus_stats.json");
        write_stats_to(&path, "{\"round\":1}");

        let (ready_tx, ready_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let write_path = path.clone();
        let writer = std::thread::spawn(move || {
            write_stats_to_with(&write_path, "{\"round\":2}", || {
                ready_tx.send(()).unwrap();
                release_rx.recv().unwrap();
            });
        });

        ready_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("临时 JSON 写完后必须到达原子替换屏障");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "{\"round\":1}",
            "rename 前读者必须仍看到旧完整 JSON"
        );
        release_tx.send(()).unwrap();
        writer.join().unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "{\"round\":2}",
            "rename 后读者必须看到新完整 JSON"
        );
        let temp_files = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.path() != path)
            .count();
        assert_eq!(temp_files, 0, "成功替换后临时文件必须回收");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// F5：变更成功后返回的 `gate_epoch` 原样回带，且补扫快照的 epoch（扫描启动
    /// 序号）必须晚于它——applied=true 的 version 才可当作「变更已反映」的凭据。
    #[test]
    fn mutation_success_reports_gate_epoch_and_newer_scan_epoch() {
        let _guard = test_guard();
        reset_for_test();
        let seeded = publish_for_test(|| resp(SessionStatus::Idle));
        let gate_epoch = scan_epoch();
        assert_eq!(gate_epoch, seeded.epoch, "入口捕获的是当前已发布的纪元");
        let result = scan_after_mutation(Duration::from_millis(100), gate_epoch);
        assert!(result.applied, "无在飞扫描时补扫必须成功");
        assert_eq!(
            result.gate_epoch, gate_epoch,
            "请求纪元必须原样回带（前端以此做 epoch 门控）"
        );
        assert!(
            result.snapshot.epoch > gate_epoch,
            "applied=true 的快照必须来自晚于请求启动的扫描（{} -> {}）",
            gate_epoch,
            result.snapshot.epoch
        );
        assert_eq!(
            result.snapshot.epoch,
            scan_epoch(),
            "返回快照携带的正是最近一次启动的扫描纪元"
        );
    }

    #[test]
    fn mutation_success_requires_healthy_snapshot_after_gate() {
        let _guard = test_guard();
        reset_for_test();
        let published = publish_for_test(|| resp(SessionStatus::Idle));
        let gate_epoch = published.epoch;
        let stale = Snapshot {
            version: published.version,
            epoch: gate_epoch,
            mode: published.mode,
            scanned_at: published.scanned_at,
            degraded: false,
            opencode_windows: published.opencode_windows.clone(),
            window_creations: published.window_creations.clone(),
            data: published.data.clone(),
            relay_observations: Vec::new(),
        };
        let degraded = Snapshot {
            version: published.version + 1,
            epoch: gate_epoch + 1,
            mode: published.mode,
            scanned_at: published.scanned_at,
            degraded: true,
            opencode_windows: published.opencode_windows.clone(),
            window_creations: published.window_creations.clone(),
            data: published.data.clone(),
            relay_observations: Vec::new(),
        };

        assert!(mutation_snapshot_is_applied(&published, gate_epoch - 1));
        assert!(!mutation_snapshot_is_applied(&stale, gate_epoch));
        assert!(!mutation_snapshot_is_applied(&degraded, gate_epoch));
    }

    /// F5：超时（applied=false）路径仍必须回带请求纪元——前端据此等待
    /// `epoch > gate_epoch` 的快照事件，而不是立刻清 pending。
    #[test]
    fn mutation_timeout_still_reports_gate_epoch() {
        let _guard = test_guard();
        reset_for_test();
        let seeded = publish_for_test(|| resp(SessionStatus::Idle));
        let (tx, _rx) = mpsc::channel();
        set_test_tx_for_test(Some(tx));
        set_in_flight_for_test(true);
        let gate_epoch = scan_epoch();
        let result = scan_after_mutation(Duration::from_millis(50), gate_epoch);
        assert!(!result.applied);
        assert_eq!(result.gate_epoch, gate_epoch);
        assert!(
            result.snapshot.epoch <= gate_epoch,
            "超时返回的是变更前的旧快照（epoch 不得越过请求纪元）"
        );
        assert_eq!(result.snapshot.epoch, seeded.epoch);
        set_test_tx_for_test(None);
        set_in_flight_for_test(false);
    }

    /// R8：变更补扫等待在飞超时后，必须补排一次 Action——
    /// 否则在飞扫描早于变更，旧快照发布后卡片要等 10–30s 才收敛。
    #[test]
    fn mutation_timeout_requests_followup_action_scan() {
        let _guard = test_guard();
        reset_for_test();
        let _ = publish_for_test(|| resp(SessionStatus::Idle));
        let (tx, rx) = mpsc::channel();
        set_test_tx_for_test(Some(tx));
        set_in_flight_for_test(true); // 占位：模拟早于变更启动的在飞扫描
        let before_scans = scan_total();
        let gate_epoch = scan_epoch();
        let result = scan_after_mutation(Duration::from_millis(100), gate_epoch);
        assert!(!result.applied, "在飞超时必须 applied=false");
        assert_eq!(result.gate_epoch, gate_epoch);
        assert!(is_degraded(), "超时必须进入 degraded 30s 窗口");

        // 模拟扫描线程消费补排的 Action 并完成一次新扫描
        let consumer = std::thread::spawn(move || {
            let reason = rx
                .recv_timeout(Duration::from_secs(2))
                .expect("超时后必须补排 Action");
            // R11：只允许补排一条 Action（不得重复排队放大扫描）
            assert!(
                rx.try_recv().is_err(),
                "补排 Action 只能有一条，实际通道仍有积压"
            );
            scan_once(reason)
        });
        set_in_flight_for_test(false); // 释放在飞占位
        let snap = consumer.join().expect("补扫线程失败");
        assert!(
            scan_total() > before_scans,
            "超时后必须发生一次后续扫描（计数未增长）"
        );
        assert!(
            snap.version > result.snapshot.version,
            "后续扫描必须发布更新版本（{} -> {}）",
            result.snapshot.version,
            snap.version
        );
        set_test_tx_for_test(None);
    }

    #[test]
    fn mutation_scan_race_keeps_single_deadline_and_reports_not_applied() {
        let _guard = test_guard();
        reset_for_test();
        let seeded = publish_for_test(|| resp(SessionStatus::Idle));
        let gate_epoch = seeded.epoch;
        let wait = Duration::from_secs(1);

        let (idle_tx, idle_rx) = mpsc::channel();
        let (release_action_tx, release_action_rx) = mpsc::channel();
        set_mutation_idle_probe_for_test(Box::new(move || {
            idle_tx.send(()).expect("动作线程应到达空闲检查屏障");
            release_action_rx.recv().expect("测试应释放动作线程屏障");
        }));

        let (wake_tx, wake_rx) = mpsc::channel();
        set_test_tx_for_test(Some(wake_tx));

        let (scan_started_tx, scan_started_rx) = mpsc::channel();
        let (release_scan_tx, release_scan_rx) = mpsc::channel();
        let (action_started_tx, action_started_rx) = mpsc::channel();
        let (result_tx, result_rx) = mpsc::channel();
        let action = std::thread::spawn(move || {
            action_started_tx
                .send(Instant::now())
                .expect("应记录动作线程启动时刻");
            result_tx
                .send(scan_after_mutation(wait, gate_epoch))
                .expect("动作结果应可交给测试线程");
        });
        let action_started = action_started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("动作线程应启动");

        idle_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("动作线程应先观察到空闲并停在屏障");

        let competing_scan = std::thread::spawn(move || {
            let flight = match try_start_scan(None) {
                ScanAdmission::Started(flight) => flight,
                _ => panic!("竞争扫描必须在动作线程释放前取得单飞权"),
            };
            scan_started_tx
                .send(())
                .expect("应通知竞争扫描已抢到单飞权");
            release_scan_rx.recv().expect("测试应释放竞争扫描屏障");
            publish(
                resp(SessionStatus::Idle),
                HashMap::new(),
                Default::default(),
                flight.started_ms,
                flight.epoch,
            )
        });
        scan_started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("竞争线程应先取得单飞权");
        let preparation_elapsed = action_started.elapsed();
        let released_at = Instant::now();
        release_action_tx.send(()).expect("动作线程屏障应可释放");

        let result = result_rx
            .recv_timeout(Duration::from_secs(7))
            .expect("动作线程必须在有界时间内返回");
        let elapsed_after_release = released_at.elapsed();
        release_scan_tx.send(()).expect("竞争扫描屏障应可释放");
        let competing_snapshot = competing_scan.join().expect("竞争扫描线程不得 panic");
        action.join().expect("动作线程不得 panic");
        set_test_tx_for_test(None);

        assert!(
            preparation_elapsed < wait,
            "测试屏障必须在动作 deadline 内建立，准备耗时 {preparation_elapsed:?}"
        );
        assert!(
            elapsed_after_release < wait + Duration::from_secs(1),
            "竞争扫描等待不得重置为内部 5s 上限，释放后耗时 {elapsed_after_release:?}"
        );
        assert!(!result.applied, "降级旧快照不得报告 applied=true");
        assert!(result.snapshot.degraded);
        assert!(result.snapshot.epoch <= gate_epoch);
        assert!(competing_snapshot.epoch > gate_epoch);
        assert!(matches!(wake_rx.try_recv(), Ok(ScanReason::Action)));
        assert!(wake_rx.try_recv().is_err(), "失败结算只补排一条 Action");
    }

    /// R9：burst 中混有 Action 时，本轮扫描原因必须记 Action（而不是 Event），
    /// 保证 stats 可对账；纯 Event burst 仍记 Event。
    #[test]
    fn burst_with_action_reports_action_not_event() {
        use ScanReason::{Action, ColdStart, Event, Periodic};
        assert!(matches!(burst_scan_reason(Event, &[Event]), Event));
        assert!(matches!(
            burst_scan_reason(Event, &[Event, Action, Event]),
            Action
        ));
        assert!(matches!(
            burst_scan_reason(Event, &[Event, ColdStart]),
            ColdStart
        ));
        assert!(matches!(burst_scan_reason(Periodic, &[Event]), Periodic));
        assert!(matches!(burst_scan_reason(Action, &[]), Action));
    }

    /// R9/R10：成功发布新快照复位补扫超时窗口——但只允许**启动晚于超时**的扫描复位。
    #[test]
    fn publish_resets_degraded_timeout_window() {
        let _guard = test_guard();
        reset_for_test();
        note_timeout();
        assert!(is_degraded(), "刚超时后应处于 degraded 窗口");
        let now = mono_now_ms();
        set_last_timeout_for_test(now);
        let _ = publish_at_for_test(now + 1, || resp(SessionStatus::Idle));
        assert!(!is_degraded(), "启动晚于超时的成功发布应复位窗口");
    }

    /// R10：启动早于超时的扫描发布的是旧视图，不得抹掉刚记的超时窗口。
    #[test]
    fn publish_keeps_timeout_window_when_scan_started_before_it() {
        let _guard = test_guard();
        reset_for_test();
        // 单调毫秒下限为 1，max(2) 保证 now-1 仍是合法的「早于超时」启动时刻
        let now = mono_now_ms().max(2);
        set_last_timeout_for_test(now);
        assert!(is_degraded());
        let _ = publish_at_for_test(now - 1, || resp(SessionStatus::Idle));
        assert!(
            is_degraded(),
            "started<timeout 的发布必须保留 degraded 窗口（F3 可观测性）"
        );
        let _ = publish_at_for_test(now + 1, || resp(SessionStatus::Idle));
        assert!(!is_degraded(), "下一次启动晚于超时的扫描发布后复位");
    }

    /// R10 CAS Err（扫描在飞期间并发记录新超时）：发布方按最新值重判，
    /// 不盲清——新一轮超时的 30s 窗口保留。
    #[test]
    fn clear_timeout_keeps_newer_timeout_on_cas_conflict() {
        let mut cas_calls = Vec::new();
        clear_timeout_after(
            100,
            || 50,
            |expected, new| {
                cas_calls.push((expected, new));
                // 模拟并发 note_timeout 在 load 与 CAS 之间写入更新的超时时刻
                Err(150)
            },
        );
        assert_eq!(
            cas_calls,
            vec![(50, 0)],
            "CAS 冲突后应停止写入，最新超时窗口不得被旧扫描抹掉"
        );
    }

    /// R10 CAS Err（并发发布已清零窗口）：本轮无需再写，直接收敛。
    #[test]
    fn clear_timeout_stops_when_concurrent_publish_already_cleared() {
        let mut cas_calls = 0;
        clear_timeout_after(
            100,
            || 50,
            |_, _| {
                cas_calls += 1;
                Err(0)
            },
        );
        assert_eq!(cas_calls, 1, "读到最新值 0 后应退出重试循环");
    }

    /// R10 CAS Ok：启动晚于超时的发布只清零一次；无超时窗口时一次 CAS 都不发。
    #[test]
    fn clear_timeout_clears_once_when_cas_succeeds() {
        let mut cas_calls = Vec::new();
        clear_timeout_after(
            100,
            || 50,
            |expected, new| {
                cas_calls.push((expected, new));
                Ok(expected)
            },
        );
        assert_eq!(cas_calls, vec![(50, 0)]);

        let mut cas_calls = 0;
        clear_timeout_after(
            100,
            || 0,
            |_, _| {
                cas_calls += 1;
                Ok(0)
            },
        );
        assert_eq!(cas_calls, 0, "无窗口（0）时不得触发 CAS");
    }

    #[test]
    fn has_active_sessions_detects_processing() {
        let _guard = test_guard();
        // 无 Session 公有构造样板 → 改为对六个状态逐一断言判定函数，
        // 再验证空会话响应不被误判为活跃
        for status in [
            SessionStatus::Processing,
            SessionStatus::Thinking,
            SessionStatus::Compacting,
            SessionStatus::Waiting,
        ] {
            assert!(status_is_active(&status), "{status:?} 应算活跃");
        }
        for status in [SessionStatus::Idle, SessionStatus::Finished] {
            assert!(!status_is_active(&status), "{status:?} 不应算活跃");
        }
        assert!(!has_active_sessions(&resp(SessionStatus::Idle)));
        assert!(!has_active_sessions(&resp(SessionStatus::Finished)));
    }

    /// 事件唤醒的监控集合与节奏判定的活跃口径必须同源：`active_session_ids`
    /// 是 `has_active_sessions` 的唯一实现（Task 1 / F6）。
    #[test]
    fn active_session_ids_is_the_single_source_for_has_active_sessions() {
        let mixed = SessionsResponse {
            sessions: vec![
                session("b", AgentType::Claude, SessionStatus::Thinking),
                session("a", AgentType::Dsh, SessionStatus::Waiting),
                session("a", AgentType::Dsh, SessionStatus::Processing), // 重复 id 去重
                session("idle", AgentType::Claude, SessionStatus::Idle),
                session("done", AgentType::Codex, SessionStatus::Finished),
            ],
            total_count: 5,
            waiting_count: 1,
        };
        assert_eq!(
            active_session_ids(&mixed),
            vec!["a".to_string(), "b".to_string()]
        );
        assert!(has_active_sessions(&mixed));
        assert_eq!(
            has_active_sessions(&mixed),
            !active_session_ids(&mixed).is_empty()
        );

        let idle = SessionsResponse {
            sessions: vec![session("x", AgentType::Claude, SessionStatus::Finished)],
            total_count: 1,
            waiting_count: 0,
        };
        assert!(active_session_ids(&idle).is_empty());
        assert!(!has_active_sessions(&idle));
    }

    /// 无事件覆盖工具有进程在跑或存在活跃会话时，节奏下限必须锁在 Idle。
    #[test]
    fn uncovered_tool_active_uses_runtime_coverage_table() {
        let mut runtime = RuntimeHookCoverage::default();
        runtime.set("claude", true);
        runtime.set("kimi", true);

        let none = resp(SessionStatus::Idle);
        for tool in ["dsh", "openclaw", "workbuddy", "zcode", "codex"] {
            assert!(
                uncovered_tool_active_with_coverage(&[tool.to_string()], &none, &runtime),
                "{tool} 运行时必须限制在 Idle"
            );
        }
        assert!(!uncovered_tool_active_with_coverage(
            &["claude".to_string()],
            &none,
            &runtime,
        ));
        assert!(!uncovered_tool_active_with_coverage(
            &["kimi".to_string()],
            &none,
            &runtime,
        ));
        assert!(!uncovered_tool_active_with_coverage(
            &["opencode".to_string()],
            &none,
            &runtime,
        ));

        // 进程探测缺失时用活跃会话兜底
        let live_dsh = SessionsResponse {
            sessions: vec![session("s", AgentType::Dsh, SessionStatus::Processing)],
            total_count: 1,
            waiting_count: 0,
        };
        assert!(uncovered_tool_active_with_coverage(
            &[],
            &live_dsh,
            &runtime
        ));
        let live_openclaw = SessionsResponse {
            sessions: vec![session("s", AgentType::OpenClaw, SessionStatus::Waiting)],
            total_count: 1,
            waiting_count: 1,
        };
        assert!(uncovered_tool_active_with_coverage(
            &[],
            &live_openclaw,
            &runtime,
        ));

        // 未覆盖工具的 Idle 会话不算「需要盯」；活跃的其他工具会话也不算缺口
        let idle_dsh = SessionsResponse {
            sessions: vec![session("s", AgentType::Dsh, SessionStatus::Idle)],
            total_count: 1,
            waiting_count: 0,
        };
        assert!(!uncovered_tool_active_with_coverage(
            &[],
            &idle_dsh,
            &runtime
        ));
        let live_claude = SessionsResponse {
            sessions: vec![session("s", AgentType::Claude, SessionStatus::Thinking)],
            total_count: 1,
            waiting_count: 0,
        };
        assert!(!uncovered_tool_active_with_coverage(
            &[],
            &live_claude,
            &runtime
        ));
    }

    #[test]
    fn workbuddy_and_zcode_processes_raise_away_to_idle() {
        let runtime = RuntimeHookCoverage::default();
        let none = resp(SessionStatus::Idle);

        for tool in ["workbuddy", "zcode"] {
            let uncovered =
                uncovered_tool_active_with_coverage(&[tool.to_string()], &none, &runtime);
            assert!(uncovered, "{tool} 空闲进程被发现后必须使用 Idle 档");

            let mut cadence = Cadence::new(Duration::ZERO);
            let away = Signals {
                active_sessions: false,
                remote_online: false,
                user_watching: false,
                uncovered_tool_running: false,
            };
            cadence.observe(away, Duration::ZERO);
            assert_eq!(
                cadence.observe(away, Duration::from_secs(10)),
                Some(Mode::Away)
            );
            assert_eq!(
                cadence.observe(
                    Signals {
                        uncovered_tool_running: uncovered,
                        ..away
                    },
                    Duration::from_secs(11),
                ),
                Some(Mode::Idle),
                "{tool} 新任务发现后不得保留 Away 30s"
            );
        }
    }

    // ─────────────────── 6.1 工作线程生命周期（supervisor） ───────────────────

    #[test]
    fn scan_admission_and_takeover_share_execution_gate() {
        let _guard = test_guard();
        reset_for_test();
        WORKER_GEN.store(41, Ordering::SeqCst);

        let flight = match try_start_scan(Some(41)) {
            ScanAdmission::Started(flight) => flight,
            _ => panic!("当前代 worker 必须能取得空闲扫描权"),
        };
        assert!(IN_FLIGHT.load(Ordering::SeqCst));

        let mut handed_off = false;
        let refused = try_worker_handoff(|| {
            handed_off = true;
            WORKER_GEN.store(42, Ordering::SeqCst);
        });
        assert!(refused.is_none(), "扫描在飞时不得接管");
        assert!(!handed_off, "在飞时不得执行交接闭包");
        assert_eq!(WORKER_GEN.load(Ordering::SeqCst), 41);

        drop(flight);
        WORKER_HEARTBEAT_MS.store(mono_now_ms(), Ordering::SeqCst);
        let fresh_heartbeat = try_worker_handoff(|| {
            handed_off = true;
            WORKER_GEN.store(42, Ordering::SeqCst);
        });
        assert!(
            fresh_heartbeat.is_none(),
            "刚续期的 worker 不得被旧判定接管"
        );
        assert!(!handed_off, "心跳已恢复时不得执行交接闭包");
        assert_eq!(WORKER_GEN.load(Ordering::SeqCst), 41);

        WORKER_HEARTBEAT_MS.store(0, Ordering::SeqCst);
        let accepted = try_worker_handoff(|| {
            handed_off = true;
            WORKER_GEN.store(42, Ordering::SeqCst);
        });
        assert!(accepted.is_some(), "扫描空闲后允许交接");
        assert!(handed_off);
        assert!(matches!(try_start_scan(Some(41)), ScanAdmission::Stale));
        assert!(!IN_FLIGHT.load(Ordering::SeqCst));
    }

    /// 假单圈：只计数，不真扫本机（工作线程循环本身是生产代码，跑真循环）
    fn counting_round(scans: &Arc<AtomicUsize>) -> WorkerRound {
        let scans = scans.clone();
        Box::new(
            move |gen: u64,
                  _cadence: &mut Cadence,
                  _rx: &mpsc::Receiver<ScanRequest>,
                  request: ScanRequest| {
                let _ = with_worker_generation(gen, || {
                    scans.fetch_add(1, Ordering::SeqCst);
                    acknowledge_event_watermark(request.event_watermark);
                });
                Some(Instant::now())
            },
        )
    }

    /// 6.1 判定三态与阈值边界（纯函数）：
    /// 心跳 10s 过期、hang 120s、在飞但无起点（scan_age=0）不得误判。
    #[test]
    fn supervisor_action_covers_three_states_at_exact_thresholds() {
        // 心跳新鲜 → Keep（无论是否在飞）
        assert_eq!(supervisor_action(0, false, 0), SupervisorAction::Keep);
        assert_eq!(supervisor_action(9_999, false, 0), SupervisorAction::Keep);
        assert_eq!(
            supervisor_action(9_999, true, 200_000),
            SupervisorAction::Keep
        );

        // 心跳过期（恰满 10s 即过期）+ 无在飞 → Respawn
        assert_eq!(
            supervisor_action(WORKER_HEARTBEAT_STALE_MS, false, 0),
            SupervisorAction::Respawn
        );
        assert_eq!(
            supervisor_action(60_000, false, 0),
            SupervisorAction::Respawn
        );
        assert_eq!(
            supervisor_action(u64::MAX, false, 0),
            SupervisorAction::Respawn
        );

        // 心跳过期但**有在飞**：未到 hang 阈值 → Keep（长扫描不等于线程已死）
        assert_eq!(
            supervisor_action(WORKER_HEARTBEAT_STALE_MS, true, 0),
            SupervisorAction::Keep,
            "在飞但扫描起点未知（0）不得判 hang"
        );
        assert_eq!(
            supervisor_action(60_000, true, HANG_THRESHOLD_MS),
            SupervisorAction::Keep,
            "恰在 120s 阈值上不算超"
        );
        // 超过 hang 阈值 → Degraded（不重启）
        assert_eq!(
            supervisor_action(60_000, true, HANG_THRESHOLD_MS + 1),
            SupervisorAction::Degraded {
                scan_age_ms: HANG_THRESHOLD_MS + 1
            }
        );
        assert_eq!(
            supervisor_action(u64::MAX, true, 300_000),
            SupervisorAction::Degraded {
                scan_age_ms: 300_000
            }
        );
        // 阈值常量本身是契约（心跳 10s / hang 120s）
        assert_eq!(WORKER_HEARTBEAT_STALE_MS, 10_000);
        assert_eq!(HANG_THRESHOLD_MS, 120_000);
    }

    /// 6.1 在飞 hang：虚拟时间轴上跑 150s，一次都不重启，degraded 只发一次。
    #[test]
    fn in_flight_hang_degrades_exactly_once_without_respawn() {
        let started = 1_000_000u64;
        let mut last_alert = 0u64;
        let mut respawns = 0u32;
        let mut alerts: Vec<u64> = Vec::new();
        let mut degraded_ticks = 0u32;
        for tick in 1..=30u64 {
            // 每 5s 一拍；心跳早已停更（模拟工作线程卡死），且有在飞扫描
            let now = started + tick * 5_000;
            let action = supervise_tick(
                u64::MAX,
                true,
                started,
                now,
                &mut last_alert,
                || respawns += 1,
                |age| alerts.push(age),
            );
            let scan_age = now - started;
            if scan_age <= HANG_THRESHOLD_MS {
                assert_eq!(
                    action,
                    SupervisorAction::Keep,
                    "未到 hang 阈值（{scan_age}ms）不得判降级"
                );
            } else {
                assert!(
                    matches!(action, SupervisorAction::Degraded { .. }),
                    "超过 hang 阈值必须降级（{scan_age}ms）"
                );
                degraded_ticks += 1;
            }
        }
        assert_eq!(respawns, 0, "在飞 hang 绝不允许重启（第二个扫描器会进场）");
        assert_eq!(degraded_ticks, 6, "125s..150s 共 6 拍处于降级态");
        assert_eq!(alerts.len(), 1, "同一段 hang 只告警一次（120s 节流）");
        assert_eq!(alerts[0], HANG_THRESHOLD_MS + 5_000);
    }

    /// 6.1 supervisor 只判定不干预：源码级保证它**绝不**改写在飞位 / 扫描起点。
    /// （清在飞位会放进第二份并发扫描，双份快照/双倍 IO。）
    #[test]
    fn supervisor_never_touches_in_flight_state() {
        let src = include_str!("scan_bus.rs");
        let at = src
            .find("fn spawn_supervisor")
            .expect("缺少 supervisor 循环");
        // 只看 supervisor 函数体（到 `start` 为止；其后的单测辅助函数会故意改写这些原子量）
        let end = src[at..]
            .find("\n/// 生产启动")
            .map(|i| at + i)
            .expect("缺少 start 锚点");
        let supervisor = &src[at..end];
        assert!(
            !supervisor.contains("IN_FLIGHT.store"),
            "supervisor 不得清/置在飞位"
        );
        assert!(
            !supervisor.contains("SCAN_STARTED_MS.store"),
            "supervisor 不得改写扫描起点"
        );
        assert!(
            supervisor.contains("supervise_tick"),
            "supervisor 必须走可测判定内核"
        );
    }

    /// 6.1 重建通道：旧 sender 取出即丢弃（旧 worker 见 disconnect 自行退出），新通道可用。
    #[test]
    fn rebuild_channel_drops_old_sender_and_installs_new_one() {
        let _guard = test_guard();
        reset_for_test();
        let slot: Mutex<Option<mpsc::Sender<ScanRequest>>> = Mutex::new(None);
        let (old_tx, old_rx) = mpsc::channel::<ScanRequest>();
        *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(old_tx.clone());
        drop(old_tx); // 槽内是旧通道**唯一**的 sender（生产同款：调用方只做瞬时克隆）

        let (new_rx, had_old) = rebuild_channel(&slot);
        assert!(had_old, "重启必须看到旧 sender 并把它丢弃");
        assert_eq!(worker_restarts_for_test(), 1);

        assert!(
            old_rx.recv_timeout(Duration::from_millis(50)).is_err(),
            "旧通道必须立即断开（旧 worker 据此退出）"
        );
        {
            let tx = slot
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
                .expect("槽内必须是新 sender");
            tx.send(ScanRequest {
                reason: ScanReason::Event,
                arrived_at: Instant::now(),
                event_watermark: 0,
            })
            .expect("新 sender 必须可用");
        }
        assert!(matches!(
            new_rx.recv_timeout(Duration::from_millis(200)),
            Ok(request) if matches!(request.reason, ScanReason::Event)
        ));
    }

    /// 6.1 端到端重启：旧 worker 心跳停更 → supervisor 判定 Respawn → 重建通道并起新
    /// worker（立即冷启动扫描）→ 旧 worker 因通道断开退出 → 只剩一个 worker →
    /// 重启后 `request_scan` 仍能把新 worker 唤醒。
    #[test]
    fn respawn_rebuilds_channel_and_leaves_exactly_one_live_worker() {
        let _guard = test_guard();
        reset_for_test();
        assert!(
            wait_until_for_test(
                || WORKERS_ALIVE.load(Ordering::SeqCst) == 0,
                Duration::from_secs(3)
            ),
            "reset 后不得残留存活 worker"
        );

        let scans = Arc::new(AtomicUsize::new(0));
        // 1) 旧 worker：真实工作线程循环 + 假单圈（不真扫本机）
        let (old_tx, old_rx) = mpsc::channel::<ScanRequest>();
        set_worker_tx_for_test(Some(old_tx));
        spawn_worker(old_rx, ScanReason::ColdStart, counting_round(&scans));
        assert!(
            wait_until_for_test(|| scans.load(Ordering::SeqCst) >= 1, Duration::from_secs(3)),
            "工作线程启动后必须立即执行一次冷启动扫描"
        );
        assert_eq!(WORKERS_ALIVE.load(Ordering::SeqCst), 1);

        // 2) 旧 worker 异常退出：心跳停更（0 = 从未心跳，supervisor 视为过期）
        set_worker_heartbeat_for_test(0);
        let mut last_alert = 0u64;
        let mut respawns = 0u32;
        let mut alerts = 0u32;
        let mut build = || counting_round(&scans);
        let now = mono_now_ms();
        let action = supervise_tick(
            u64::MAX,
            false,
            0,
            now,
            &mut last_alert,
            || {
                respawns += 1;
                respawn_worker(&mut build);
            },
            |_| alerts += 1,
        );
        assert_eq!(
            action,
            SupervisorAction::Respawn,
            "心跳过期且无在飞扫描必须重启"
        );
        assert_eq!(respawns, 1);
        assert_eq!(alerts, 0, "重启路径不得同时发 degraded");
        assert_eq!(worker_restarts_for_test(), 1);
        // 新 worker 立即冷启动扫描一次（保证恢复后状态新鲜）
        assert!(
            wait_until_for_test(|| scans.load(Ordering::SeqCst) >= 2, Duration::from_secs(3)),
            "重启后的 worker 必须立即补一次扫描"
        );

        // 3) 旧通道被丢弃 → 旧 worker 自行退出：同一时刻最终只剩一个 worker
        assert!(
            wait_until_for_test(
                || WORKERS_ALIVE.load(Ordering::SeqCst) == 1,
                Duration::from_secs(3)
            ),
            "重启后必须只剩一个有效 worker（实际 {}）",
            WORKERS_ALIVE.load(Ordering::SeqCst)
        );

        // 4) 重启后 request_scan 走新 sender：新 worker 被唤醒再扫一次
        let before = scans.load(Ordering::SeqCst);
        request_scan(ScanReason::Action);
        assert!(
            wait_until_for_test(
                || scans.load(Ordering::SeqCst) > before,
                Duration::from_secs(3)
            ),
            "重启后 request_scan 必须能唤醒新 worker"
        );
        assert_eq!(WORKERS_ALIVE.load(Ordering::SeqCst), 1, "始终单 worker");

        // 收尾：断开通道让 worker 退出，不污染后续用例
        set_worker_tx_for_test(None);
        assert!(wait_until_for_test(
            || WORKERS_ALIVE.load(Ordering::SeqCst) == 0,
            Duration::from_secs(3)
        ));
    }

    #[test]
    fn old_generation_cannot_resume_work_after_takeover() {
        let _guard = test_guard();
        reset_for_test();
        assert!(wait_until_for_test(
            || WORKERS_ALIVE.load(Ordering::SeqCst) == 0,
            Duration::from_secs(3)
        ));

        let old_scans = Arc::new(AtomicUsize::new(0));
        let old_updates = Arc::new(AtomicUsize::new(0));
        let new_scans = Arc::new(AtomicUsize::new(0));
        let new_updates = Arc::new(AtomicUsize::new(0));
        let (entered_tx, entered_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();
        let (old_done_tx, old_done_rx) = mpsc::channel();
        let (old_tx, old_rx) = mpsc::channel();
        set_worker_tx_for_test(Some(old_tx.clone()));

        let old_scans_in_round = old_scans.clone();
        let old_updates_in_round = old_updates.clone();
        let old_round: WorkerRound = Box::new(
            move |gen: u64,
                  _cadence: &mut Cadence,
                  _rx: &mpsc::Receiver<ScanRequest>,
                  request: ScanRequest| {
                with_worker_generation(gen, || {
                    old_scans_in_round.fetch_add(1, Ordering::SeqCst);
                    acknowledge_event_watermark(request.event_watermark);
                    publish_for_test(|| resp(SessionStatus::Idle));
                });
                // 固定在旧扫描发布后、托盘更新前阻塞，模拟接管时旧代仍停在单圈处理里。
                entered_tx.send(()).unwrap();
                resume_rx.recv().unwrap();
                let late_scan = scan_once_for_worker(ScanReason::Event, gen, 0);
                let late_update = with_worker_generation(gen, || {
                    old_updates_in_round.fetch_add(1, Ordering::SeqCst);
                });
                old_done_tx
                    .send((late_scan.is_none(), late_update.is_none()))
                    .unwrap();
                Some(Instant::now())
            },
        );
        spawn_worker(old_rx, ScanReason::ColdStart, old_round);
        entered_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("旧 worker 应进入屏障");

        old_tx
            .send(scan_request(ScanReason::Event))
            .expect("旧通道应能积压一个事件");
        set_worker_heartbeat_for_test(0);

        let next_scans = new_scans.clone();
        let next_updates = new_updates.clone();
        let mut build_round = move || {
            let next_scans = next_scans.clone();
            let next_updates = next_updates.clone();
            Box::new(
                move |gen: u64,
                      _cadence: &mut Cadence,
                      _rx: &mpsc::Receiver<ScanRequest>,
                      request: ScanRequest| {
                    with_worker_generation(gen, || {
                        next_scans.fetch_add(1, Ordering::SeqCst);
                        next_updates.fetch_add(1, Ordering::SeqCst);
                        acknowledge_event_watermark(request.event_watermark);
                        publish_for_test(|| resp(SessionStatus::Idle));
                    });
                    Some(Instant::now())
                },
            ) as WorkerRound
        };
        respawn_worker(&mut build_round);
        assert!(wait_until_for_test(
            || new_scans.load(Ordering::SeqCst) == 1,
            Duration::from_secs(3)
        ));
        let published_version = snapshot().expect("新代应发布首扫").version;
        assert_eq!(new_updates.load(Ordering::SeqCst), 1);
        assert_eq!(
            WORKERS_ALIVE.load(Ordering::SeqCst),
            2,
            "新代必须能在旧线程仍被屏障阻塞时完成首扫"
        );

        resume_tx.send(()).unwrap();
        let (late_scan_denied, late_update_denied) = old_done_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("旧 worker 应从屏障恢复");
        assert!(late_scan_denied, "旧代恢复后不得开始另一轮扫描");
        assert!(late_update_denied, "旧代恢复后不得更新托盘或 MODE");
        assert_eq!(
            old_scans.load(Ordering::SeqCst),
            1,
            "接管前已完成的扫描保留"
        );
        assert_eq!(old_updates.load(Ordering::SeqCst), 0);
        assert_eq!(snapshot().unwrap().version, published_version);
        assert!(wait_until_for_test(
            || WORKERS_ALIVE.load(Ordering::SeqCst) == 1,
            Duration::from_secs(3)
        ));

        set_worker_tx_for_test(None);
        assert!(wait_until_for_test(
            || WORKERS_ALIVE.load(Ordering::SeqCst) == 0,
            Duration::from_secs(3)
        ));
    }

    /// 6.1 等待期间的唤醒丢失只 warn、不阻塞：通道已断开时 `request_scan` 必须立即返回。
    #[test]
    fn request_scan_on_dead_channel_warns_without_blocking() {
        let _guard = test_guard();
        reset_for_test();
        let (tx, rx) = mpsc::channel::<ScanRequest>();
        drop(rx); // 工作线程已退出：通道断开
        set_worker_tx_for_test(Some(tx));
        let started = Instant::now();
        request_scan(ScanReason::Action);
        assert!(
            started.elapsed() < Duration::from_millis(100),
            "唤醒丢弃不得阻塞调用方（实际 {:?}）",
            started.elapsed()
        );
        // 槽内 sender 仍是活的（可重连），只是本次发送失败——不得 panic/自旋
        set_worker_tx_for_test(None);
    }

    /// 6.1 心跳契约：按档位等待（最长 Away 30s）期间心跳必须持续刷新——
    /// 否则 supervisor 会把「正常睡觉」误判成线程已死并重启（双 worker 风险）。
    #[test]
    fn waiting_worker_keeps_heartbeat_fresh_and_exits_on_disconnect() {
        let _guard = test_guard();
        reset_for_test();
        assert!(wait_until_for_test(
            || WORKERS_ALIVE.load(Ordering::SeqCst) == 0,
            Duration::from_secs(3)
        ));
        let scans = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = mpsc::channel::<ScanRequest>();
        spawn_worker(rx, ScanReason::ColdStart, counting_round(&scans));
        assert!(wait_until_for_test(
            || WORKERS_ALIVE.load(Ordering::SeqCst) == 1,
            Duration::from_secs(3)
        ));

        // 工人此刻应处于「档位等待」（Idle 10s）：跨过 2.5s 后心跳必须仍在一个切片
        // 附近——裸 `recv_timeout(档位间隔)` 会让心跳停更到档位末尾（age≈2500ms），
        // 判据收到 1.4s 才能把「整段等待」与「分片刷新（≤1s）」区分开。
        std::thread::sleep(Duration::from_millis(2_500));
        let hb = WORKER_HEARTBEAT_MS.load(Ordering::SeqCst);
        assert!(hb > 0, "工作线程必须写出心跳");
        let age = mono_now_ms().saturating_sub(hb);
        assert!(
            age < 1_400,
            "等待唤醒期间心跳停更（age={age}ms）——会把正常睡觉误判为线程已死"
        );
        assert_eq!(WORKERS_ALIVE.load(Ordering::SeqCst), 1);

        // 通道断开（= supervisor 重建通道接管）→ 旧 worker 自行退出
        drop(tx);
        assert!(
            wait_until_for_test(
                || WORKERS_ALIVE.load(Ordering::SeqCst) == 0,
                Duration::from_secs(3)
            ),
            "通道断开后工作线程必须退出（否则重启会出现两个 worker）"
        );
    }

    /// 6.1 分片等待语义：长等待被切成 ≤1s 的片（每片刷新心跳），
    /// 收到唤醒立即返回、无唤醒则整段超时。
    #[test]
    fn recv_reason_slices_long_wait_and_returns_promptly_on_wakeup() {
        let _guard = test_guard();
        reset_for_test();
        let gen = WORKER_GEN.load(Ordering::SeqCst);
        let (tx, rx) = mpsc::channel::<ScanRequest>();

        // 等待进行中探查心跳：2.5s 的等待在 1.5s 处必须已有新心跳
        // （裸 `recv_timeout(整段)` 会让心跳停在起点，age≈1.5s）
        let waiter =
            std::thread::spawn(move || recv_reason(&rx, Duration::from_millis(2_500), gen));
        std::thread::sleep(Duration::from_millis(1_500));
        let hb = WORKER_HEARTBEAT_MS.load(Ordering::SeqCst);
        assert!(hb > 0, "等待中必须写出心跳");
        let age = mono_now_ms().saturating_sub(hb);
        assert!(
            age < 1_200,
            "长等待必须按片刷新心跳（age={age}ms，整段等待则为 ~1500ms）"
        );

        // 无唤醒：整段等待后超时
        assert!(matches!(
            waiter.join().expect("等待线程不得 panic"),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));

        // 有唤醒：立即返回原因（不继续等剩余时长）
        drop(tx);
        let (tx2, rx2) = mpsc::channel::<ScanRequest>();
        tx2.send(scan_request(ScanReason::Action))
            .expect("通道应可发送");
        let began = Instant::now();
        assert!(matches!(
            recv_reason(&rx2, Duration::from_secs(5), gen),
            Ok(request) if matches!(request.reason, ScanReason::Action)
        ));
        assert!(
            began.elapsed() < Duration::from_secs(1),
            "收到唤醒不得继续等"
        );
        assert_eq!(HEARTBEAT_SLICE, Duration::from_secs(1));
    }

    /// Task 6（P3）：托盘三字段任一变化都必须立即刷新——tooltip 还依赖
    /// `total_count`，只比较 waiting/processing 会让「总会话数变化但无等待、
    /// 无处理」的更新被 30s 限频拖住。
    #[test]
    fn tray_updates_on_each_field_change_within_rate_limit() {
        let base = TrayState {
            waiting: 1,
            processing: false,
            total: 3,
        };
        let recent = Duration::from_secs(1); // 远未到 30s 限频窗口
        assert!(
            tray_should_update(base, TrayState { waiting: 2, ..base }, recent),
            "等待数变化必须立即刷新"
        );
        assert!(
            tray_should_update(
                base,
                TrayState {
                    processing: true,
                    ..base
                },
                recent
            ),
            "处理态变化必须立即刷新"
        );
        assert!(
            tray_should_update(base, TrayState { total: 4, ..base }, recent),
            "总会话数变化必须立即刷新（tooltip 依赖 total_count）"
        );
    }

    /// Task 6（P3）：三字段都没变时 30s 限频仍生效；满窗口兜底刷新一次；
    /// 首轮哨兵（[`TrayState::UNKNOWN`]）必须触发首次刷新。
    #[test]
    fn tray_suppresses_unchanged_updates_until_refresh_window() {
        let state = TrayState {
            waiting: 0,
            processing: false,
            total: 2,
        };
        assert!(!tray_should_update(state, state, Duration::from_millis(0)));
        assert!(!tray_should_update(
            state,
            state,
            TRAY_REFRESH - Duration::from_millis(1)
        ));
        assert!(
            tray_should_update(state, state, TRAY_REFRESH),
            "满 30s 必须兜底刷新"
        );
        assert!(
            tray_should_update(TrayState::UNKNOWN, state, Duration::from_millis(0)),
            "首轮哨兵必须触发首次刷新"
        );
    }

    /// Task 6（P3）：`TrayState::from_snapshot` 映射三字段（processing 只认
    /// Processing / Thinking / Compacting，Waiting 不算处理中）。
    #[test]
    fn tray_state_reads_all_three_fields_from_snapshot() {
        let snap = Snapshot {
            version: 1,
            epoch: 1,
            mode: Mode::Idle,
            scanned_at: Instant::now(),
            degraded: false,
            opencode_windows: Default::default(),
            window_creations: std::collections::HashMap::new(),
            data: SessionsResponse {
                sessions: vec![
                    session("s1", AgentType::Claude, SessionStatus::Thinking),
                    session("s2", AgentType::Claude, SessionStatus::Waiting),
                ],
                total_count: 2,
                waiting_count: 1,
            },
            relay_observations: Vec::new(),
        };
        assert_eq!(
            TrayState::from_snapshot(&snap),
            TrayState {
                waiting: 1,
                processing: true,
                total: 2
            }
        );
    }
}

// ==== P1-1：候选模式下桌面双命令必须先分流到 A 专用源 ====
//
// 缺口：`commands::session::get_sessions_snapshot`（与 `get_all_sessions`）在候选
// 运行态已建立时仍先调用 `current_snapshot_or_scan()` → `scan_once(ColdStart)`，
// 通用扫描会枚举/打开 B 线程与其它工具历史。期望：命令先取
// `crate::remote::nq_a_session_source()`（与 remote 生产装配同源），命中即返回，
// 通用扫描调用计数为 0。
//
// B0 起 `[dev-dependencies]` 已启用 tauri `test` feature（`2.12.0` 中 `test = []`，
// 零新增 crate、`Cargo.lock` 零新增依赖），`commands::session::get_all_sessions`
// 与 `plugins::system_tray` 已最小泛型化，因此本模块现在同时覆盖：
// 1) `get_sessions_snapshot` 的裸命令调用；
// 2) `get_all_sessions` 的裸命令调用（`tauri::test::mock_app()` 提供 AppHandle）；
// 3) 两条命令经真实 `generate_handler!` + `tauri::test::get_ipc_response` 的 IPC 全链
//    （注册名、参数反序列化、AppHandle 注入、响应序列化）；
// 4) 清除候选运行态后的负例：确认命令确实回到通用扫描总线（防固定返回 A 的替身）。
// `commands::session::nq_candidate_desktop_snapshot_dispatch_tests` 的源码顺序锁保留
// 作为额外防回归锁，不删改。
#[cfg(all(test, windows))]
mod nq_desktop_snapshot_dispatch_tests {
    use super::{
        reset_for_test, scan_total, set_scan_walk_override_for_test, snapshot, test_guard,
    };
    use crate::remote::codex_native_queue_identity as identity;
    use rusqlite::Connection;
    use std::path::{Path, PathBuf};

    const THREAD_A: &str = "01a17628-1111-7def-8123-0000000000a1";
    const THREAD_B: &str = "01a17628-1111-7def-8123-0000000000b2";
    const B_BODY: &str = "NQ-P1-DESKTOP-B-BODY-SENTINEL";
    const OTHER_BODY: &str = "NQ-P1-DESKTOP-OTHER-HISTORY-SENTINEL";

    /// RED 减震：缺陷现状下命令会真的走通用扫描；用注入遍历替换成空产物，把
    /// 遍历代价压到 0、并且不打开真实用户历史。`scan_total()` 在遍历**之前**
    /// 递增，所以「通用扫描被调用」依然可观测。GREEN 分流后该闭包不会被消费，
    /// Drop/手动 disarm 都会把全局槽清回 None，不污染后续用例。
    struct EmptyWalkGuard;

    impl EmptyWalkGuard {
        fn arm() -> Self {
            set_scan_walk_override_for_test(Some(Box::new(|| crate::adapter::WalkedScan {
                #[cfg(target_os = "macos")]
                archive_scan: Default::default(),
                persisted_clears: None,
                spool_groups: Vec::new(),
                pending_clears: std::collections::HashSet::new(),
                sessions: vec![],
                raw_sessions: vec![],
                suppressed_conflict_ids: std::collections::HashSet::new(),
                running_tools: Vec::new(),
                workbuddy_host_alive: false,
                observations: Vec::new(),
                hook_events: std::collections::HashMap::new(),
                workbuddy_compensation:
                    crate::monitor::workbuddy_parser::WorkbuddyCompensationPlan::empty(),
                opencode_windows: Default::default(),
                window_creations: std::collections::HashMap::new(),
            })));
            Self
        }

        fn disarm(&self) {
            set_scan_walk_override_for_test(None);
        }
    }

    impl Drop for EmptyWalkGuard {
        fn drop(&mut self) {
            set_scan_walk_override_for_test(None);
        }
    }

    /// 磁盘隔离根：A/B 两条 App 线程 + 另一工具历史都在临时目录里建立。
    /// 定位器夹具与 `remote::nq_a_only_source_tests::NqEnv` 同形。
    struct Fixture {
        _lock: std::sync::MutexGuard<'static, ()>,
        _root: tempfile::TempDir,
        old: Vec<(&'static str, Option<std::ffi::OsString>)>,
        b_rollout: PathBuf,
        other_history: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let lock = crate::remote::codex_native_queue::CANDIDATE_ENV_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let root = tempfile::tempdir().expect("隔离根");
            std::fs::create_dir(root.path().join(".tuvis")).expect(".tuvis");
            let keys = [
                "TUVIS_HOME",
                crate::remote::codex_native_queue::ENV_SEND,
                crate::remote::codex_native_queue::ENV_THREAD,
                "TUVIS_CODEX_UIA_SEND",
                "TUVIS_CODEX_UIA_THREADS",
                "CODEX_HOME",
            ];
            let old = keys.iter().map(|k| (*k, std::env::var_os(k))).collect();
            std::env::set_var("TUVIS_HOME", root.path());
            std::env::set_var(crate::remote::codex_native_queue::ENV_SEND, "1");
            std::env::set_var(crate::remote::codex_native_queue::ENV_THREAD, THREAD_A);
            std::env::remove_var("TUVIS_CODEX_UIA_SEND");
            std::env::remove_var("TUVIS_CODEX_UIA_THREADS");
            std::env::remove_var("CODEX_HOME");

            let codex_home = root.path().join(".codex");
            let sessions = codex_home.join("sessions/2026/12/07");
            std::fs::create_dir_all(&sessions).expect("sessions 目录");
            let rollout_a = sessions.join(format!("rollout-a-{THREAD_A}.jsonl"));
            let b_rollout = sessions.join(format!("rollout-b-{THREAD_B}.jsonl"));
            std::fs::write(
                &rollout_a,
                format!(
                    "{}\n{}\n",
                    serde_json::json!({"ordinal":0,"type":"session_meta","payload":{"id":THREAD_A,"originator":"Codex Desktop","cwd":"C:/tmp/a"}}),
                    serde_json::json!({"ordinal":1,"type":"event_msg","payload":{"type":"item_completed","thread_id":THREAD_A,"item":{"type":"userMessage","text":"A-BODY"}}})
                ),
            )
            .expect("A rollout");
            std::fs::write(
                &b_rollout,
                format!(
                    "{}\n{}\n",
                    serde_json::json!({"ordinal":0,"type":"session_meta","payload":{"id":THREAD_B,"originator":"Codex Desktop","cwd":"C:/tmp/b"}}),
                    serde_json::json!({"ordinal":1,"type":"event_msg","payload":{"type":"item_completed","thread_id":THREAD_B,"item":{"type":"userMessage","text":B_BODY}}})
                ),
            )
            .expect("B rollout");
            let db = Connection::open(codex_home.join("state_5.sqlite")).expect("state db");
            db.execute_batch(
                "CREATE TABLE threads(id TEXT PRIMARY KEY, source TEXT, archived INTEGER, rollout_path TEXT NOT NULL); DELETE FROM threads;",
            )
            .expect("threads 表");
            for (id, path) in [(THREAD_A, &rollout_a), (THREAD_B, &b_rollout)] {
                db.execute(
                    "INSERT INTO threads VALUES(?1,'app',0,?2)",
                    rusqlite::params![id, path.to_string_lossy()],
                )
                .expect("线程行");
            }
            drop(db);
            let other_history = root.path().join(".dsh/sessions/other.jsonl");
            std::fs::create_dir_all(other_history.parent().unwrap()).expect("dsh 目录");
            std::fs::write(&other_history, OTHER_BODY).expect("另一工具历史");

            let locator = identity::NativeQueueAppThreadLocator::resolve_with_roots(
                PathBuf::from(root.path()),
                codex_home,
                THREAD_A,
            )
            .expect("A 定位器");
            identity::install_test_native_queue_runtime(Some(identity::NativeQueueRuntime {
                locator,
                test_only: true,
            }));
            // 定位器解析本身会打开 A 的索引/rollout；账本从这里起只记命令执行期。
            identity::reset_opened_files();
            Self {
                _lock: lock,
                _root: root,
                old,
                b_rollout,
                other_history,
            }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            identity::install_test_native_queue_runtime(None);
            for (key, previous) in &self.old {
                match previous {
                    Some(v) => std::env::set_var(key, v),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    /// 某条路径在「实际打开过的文件」账本里的出现次数（canonicalize 后比较，
    /// 兼容临时目录的短名/verbatim 前缀差异）。
    fn opened_count(path: &Path) -> usize {
        let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        identity::opened_files()
            .iter()
            .filter(|p| std::fs::canonicalize(p).unwrap_or_else(|_| (*p).clone()) == target)
            .count()
    }

    /// 候选分流的三条共用硬断言（R1-1/R1-2/R1-3 的 A 面）：
    /// 仅批准线程 A、零通用扫描、B 与其它工具历史零打开、正文哨兵零出现。
    fn assert_serves_only_a_without_generic_scan(
        fixture: &Fixture,
        data: &crate::session::SessionsResponse,
        context: &str,
    ) {
        assert_eq!(
            scan_total(),
            0,
            "{context}：候选模式下不得触发通用扫描（scan_total 必须为 0）"
        );
        assert_eq!(
            data.sessions.len(),
            1,
            "{context}：只允许批准线程 A，实际: {data:?}"
        );
        assert_eq!(data.sessions[0].id, THREAD_A, "{context}：会话 ID 必须是 A");
        assert_eq!(data.total_count, 1, "{context}：total_count 必须为 1");
        let json = serde_json::to_string(data).expect("序列化");
        assert!(
            !json.contains(THREAD_B),
            "{context}：B 不得出现在首屏快照: {json}"
        );
        assert!(
            !json.contains(B_BODY),
            "{context}：B 正文不得被打开: {json}"
        );
        assert!(
            !json.contains(OTHER_BODY),
            "{context}：另一工具历史不得被打开: {json}"
        );
        assert_eq!(
            opened_count(&fixture.b_rollout),
            0,
            "{context}：B 线程 rollout 打开次数必须为 0: {:?}",
            identity::opened_files()
        );
        assert_eq!(
            opened_count(&fixture.other_history),
            0,
            "{context}：另一工具历史打开次数必须为 0: {:?}",
            identity::opened_files()
        );
    }

    /// 负例共用核对：通用扫描必须真的发生，且产物就是 `EmptyWalkGuard` 的空列表
    /// （证明命令没有硬编码返回 A 的替身）。
    fn assert_generic_scan_returns_empty_walk(
        data: &crate::session::SessionsResponse,
        context: &str,
    ) {
        assert!(
            scan_total() >= 1,
            "{context}：候选运行态清除后必须走通用扫描总线（scan_total 需 >= 1）"
        );
        assert!(
            data.sessions.is_empty(),
            "{context}：返回必须与 EmptyWalkGuard 产出一致（空列表），实际: {data:?}"
        );
        assert_eq!(
            data.total_count, 0,
            "{context}：total_count 必须与空遍历一致"
        );
        let json = serde_json::to_string(data).expect("序列化");
        assert!(
            !json.contains(THREAD_A),
            "{context}：清除候选运行态后不得再返回 A 专用源: {json}"
        );
    }

    /// 构造最小测试 App：真实 `generate_handler!` 注册两条桌面命令，真实
    /// `mock_context` + `noop_assets`，真实 `WebviewWindow`（MockRuntime IPC 全链）。
    fn build_ipc_test_app() -> (
        tauri::App<tauri::test::MockRuntime>,
        tauri::WebviewWindow<tauri::test::MockRuntime>,
    ) {
        let app = tauri::test::mock_builder()
            .invoke_handler(tauri::generate_handler![
                crate::commands::session::get_all_sessions,
                crate::commands::session::get_sessions_snapshot
            ])
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .expect("mock tauri App 必须可构建");
        let webview = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .expect("mock WebviewWindow 必须可构建");
        (app, webview)
    }

    /// 经真实 IPC 分发调用一条命令，返回 `Ok(serde_json::Value)` / `Err(错误值)`。
    fn invoke_via_ipc(
        webview: &tauri::WebviewWindow<tauri::test::MockRuntime>,
        cmd: &str,
    ) -> Result<serde_json::Value, serde_json::Value> {
        tauri::test::get_ipc_response(
            webview,
            tauri::webview::InvokeRequest {
                cmd: cmd.into(),
                callback: tauri::ipc::CallbackFn(0),
                error: tauri::ipc::CallbackFn(1),
                url: "http://tauri.localhost"
                    .parse()
                    .expect("IPC 请求 URL 必须可解析"),
                body: tauri::ipc::InvokeBody::default(),
                headers: Default::default(),
                invoke_key: tauri::test::INVOKE_KEY.to_string(),
            },
        )
        .map(|body| {
            body.deserialize::<serde_json::Value>()
                .expect("IPC 响应必须是合法 JSON")
        })
    }

    /// 解析 `get_sessions_snapshot` 的 IPC JSON：`SnapshotRead` 只派生 Serialize
    /// （线上字段即真相），因此从 `data` 子对象反序列化回 `SessionsResponse`，
    /// 并核对结构字段齐全（version/epoch/mode/degraded）——防止拿到一个空壳也蒙混。
    fn snapshot_payload_from_ipc(
        value: &serde_json::Value,
    ) -> (crate::session::SessionsResponse, bool) {
        for key in ["version", "epoch", "mode", "degraded", "data"] {
            assert!(
                value.get(key).is_some(),
                "快照 IPC 响应缺字段 `{key}`: {value}"
            );
        }
        let degraded = value["degraded"]
            .as_bool()
            .unwrap_or_else(|| panic!("degraded 必须是布尔值: {value}"));
        let data: crate::session::SessionsResponse = serde_json::from_value(value["data"].clone())
            .expect("快照 IPC 的 data 必须可反序列化为 SessionsResponse");
        (data, degraded)
    }

    /// R1-1：候选运行态 + 无 worker + 无缓存时，直接调用真实
    /// `commands::session::get_all_sessions(app.handle().clone())`（AppHandle 来自
    /// `tauri::test::mock_app()`）：
    /// 1) 返回只含批准线程 A（len=1、total_count=1）；
    /// 2) 通用扫描调用计数为 0；
    /// 3) B 线程与其它工具历史文件的打开次数为 0。
    ///
    /// 托盘预设刷新分支在计数未变化时是 no-op；夹具的 `last_preset_count` 在首次
    /// 读库后可能与 0 不等，因此该分支可能真的走到 `update_tray_with_presets`——
    /// 这正是 B0 泛型化 + `try_state` 容错要覆盖的路径（MockRuntime 无托盘时静默）。
    #[test]
    fn r1_1_get_all_sessions_serves_a_without_generic_scan() {
        let fixture = Fixture::new();
        assert!(
            identity::established().is_some(),
            "前置：NQ 测试运行态已建立"
        );
        let _guard = test_guard();
        reset_for_test();
        assert!(snapshot().is_none(), "前置：不得有缓存快照");
        let walk = EmptyWalkGuard::arm();

        let app = tauri::test::mock_app();
        let response = tauri::async_runtime::block_on(crate::commands::session::get_all_sessions(
            app.handle().clone(),
        ));
        walk.disarm();

        assert_serves_only_a_without_generic_scan(&fixture, &response, "R1-1 裸命令");
    }

    /// R1-2：同一个候选前置下，经真实 `generate_handler!` + `get_ipc_response` 分发
    /// 依次调用 `"get_all_sessions"` 与 `"get_sessions_snapshot"`：
    /// 两条真实 IPC 均 Ok，均只含 A、scan_total==0、B 与其他历史零打开；
    /// 快照 `degraded == false`。
    #[test]
    fn r1_2_desktop_commands_serve_a_through_real_ipc_dispatch() {
        let fixture = Fixture::new();
        assert!(
            identity::established().is_some(),
            "前置：NQ 测试运行态已建立"
        );
        let _guard = test_guard();
        reset_for_test();
        assert!(snapshot().is_none(), "前置：不得有缓存快照");
        let walk = EmptyWalkGuard::arm();
        let (_app, webview) = build_ipc_test_app();

        let all_sessions = invoke_via_ipc(&webview, "get_all_sessions")
            .unwrap_or_else(|error| panic!("get_all_sessions IPC 必须 Ok，实际错误: {error}"));
        let all_sessions: crate::session::SessionsResponse =
            serde_json::from_value(all_sessions).expect("get_all_sessions 响应必须可反序列化");
        assert_serves_only_a_without_generic_scan(
            &fixture,
            &all_sessions,
            "R1-2 get_all_sessions IPC",
        );

        let snapshot_json = invoke_via_ipc(&webview, "get_sessions_snapshot")
            .unwrap_or_else(|error| panic!("get_sessions_snapshot IPC 必须 Ok，实际错误: {error}"));
        let (snapshot_data, degraded) = snapshot_payload_from_ipc(&snapshot_json);
        assert_serves_only_a_without_generic_scan(
            &fixture,
            &snapshot_data,
            "R1-2 get_sessions_snapshot IPC",
        );
        assert!(
            !degraded,
            "已建立的 A 专用源不得被标记为 degraded（快照 IPC）"
        );
        walk.disarm();
    }

    /// R1-3（防替身负例）：清除测试 NQ 运行态并移除 `ENV_SEND` 后调用两条命令：
    /// 通用扫描必须真的发生（`scan_total() >= 1`），返回与 `EmptyWalkGuard` 产出一致
    /// （空列表），彻底反证 R1-1/R1-2 不是「固定返回 A」的假替身。
    #[test]
    fn r1_3_generic_scan_runs_when_candidate_runtime_is_cleared() {
        let _fixture = Fixture::new();
        // 负例前置：运行态与候选开关都不在场（只看本进程内测试运行态 + 环境变量，
        // 不触碰真实配对/投递）。
        identity::install_test_native_queue_runtime(None);
        std::env::remove_var(crate::remote::codex_native_queue::ENV_SEND);
        assert!(identity::established().is_none(), "前置：NQ 运行态已清除");
        let _guard = test_guard();
        reset_for_test();
        assert!(snapshot().is_none(), "前置：不得有缓存快照");
        let walk = EmptyWalkGuard::arm();

        let (_app, webview) = build_ipc_test_app();
        let all_sessions = invoke_via_ipc(&webview, "get_all_sessions")
            .unwrap_or_else(|error| panic!("负例 get_all_sessions IPC 必须 Ok，实际错误: {error}"));
        let all_sessions: crate::session::SessionsResponse =
            serde_json::from_value(all_sessions).expect("get_all_sessions 响应必须可反序列化");
        assert_generic_scan_returns_empty_walk(&all_sessions, "R1-3 get_all_sessions IPC");

        // 二次调用：快照命令也必须继续走通用总线（单飞，不计新扫描但读已发布快照）。
        let snapshot_json =
            invoke_via_ipc(&webview, "get_sessions_snapshot").unwrap_or_else(|error| {
                panic!("负例 get_sessions_snapshot IPC 必须 Ok，实际错误: {error}")
            });
        let (snapshot_data, degraded) = snapshot_payload_from_ipc(&snapshot_json);
        assert!(
            scan_total() >= 1,
            "R1-3 get_sessions_snapshot IPC：必须仍走通用扫描总线"
        );
        assert!(
            snapshot_data.sessions.is_empty(),
            "R1-3 get_sessions_snapshot IPC：返回必须与 EmptyWalkGuard 产出一致（空列表），实际: {snapshot_data:?}"
        );
        assert!(
            snapshot_data.total_count == 0,
            "R1-3 get_sessions_snapshot IPC：total_count 必须与空遍历一致"
        );
        assert!(
            !degraded,
            "R1-3 快照来自已发布的空遍历结果，不是超时降级产物"
        );
        walk.disarm();
    }

    /// P1-1 行为级 RED：候选运行态 + 无 worker + 无缓存时调用真实的
    /// `get_sessions_snapshot` 命令：
    /// 1) 返回只含批准线程 A 的快照（保留 SnapshotRead 结构）；
    /// 2) 通用扫描调用计数为 0；
    /// 3) B 线程与其它工具历史文件的打开次数为 0。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn nq_candidate_desktop_snapshot_read_serves_a_without_generic_scan() {
        let fixture = Fixture::new();
        assert!(
            identity::established().is_some(),
            "前置：NQ 测试运行态已建立"
        );
        let _guard = test_guard();
        reset_for_test();
        assert!(snapshot().is_none(), "前置：不得有缓存快照");
        let walk = EmptyWalkGuard::arm();

        let read = crate::commands::session::get_sessions_snapshot()
            .await
            .expect("桌面首屏快照命令必须成功");
        walk.disarm();

        assert_eq!(
            scan_total(),
            0,
            "候选模式下桌面首屏快照不得触发通用扫描（scan_total 必须为 0）"
        );
        assert_eq!(
            read.data.sessions.len(),
            1,
            "只允许批准线程 A，实际: {:?}",
            read.data
        );
        assert_eq!(read.data.sessions[0].id, THREAD_A);
        assert_eq!(read.data.total_count, 1);
        assert!(!read.degraded, "已建立的 A 专用源不得被标记为 degraded");
        let json = serde_json::to_string(&read.data).expect("序列化");
        assert!(!json.contains(THREAD_B), "B 不得出现在首屏快照: {json}");
        assert!(!json.contains(B_BODY), "B 正文不得被打开: {json}");
        assert!(!json.contains(OTHER_BODY), "另一工具历史不得被打开: {json}");
        assert_eq!(
            opened_count(&fixture.b_rollout),
            0,
            "B 线程 rollout 打开次数必须为 0: {:?}",
            identity::opened_files()
        );
        assert_eq!(
            opened_count(&fixture.other_history),
            0,
            "另一工具历史打开次数必须为 0: {:?}",
            identity::opened_files()
        );
    }
}
