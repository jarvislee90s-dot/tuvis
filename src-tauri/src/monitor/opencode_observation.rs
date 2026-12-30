//! OpenCode TUI 窗口观察（R1：看板会话匹配的事实来源）。
//!
//! 窗口观察的 R0/R0b 探测中，免配置来源全部
//! 不可用（`/api/tui/*` 不存在、`session/active` 空闲恒空、DB time 族不变、argv/env
//! 无会话、tabs.json 集合级且跨窗覆盖）；**一次配置可用** = TUI 侧只读插件按需同步读
//! `ctx.ui.router.current()`（`GET /current`），插件与 TUI 共亡（端口拒绝 = 窗口消失）。
//!
//! 职责分层（R1 附件约束 5，3s 扫描预算契约见 [`crate::monitor::session_scan`]）：
//! - **异步采集层**（本模块 [`collect_once`]/[`spawn_runtime`]）：读插件自述的端点
//!   登记文件（禁止端口扫描，约束 2）→ 身份核验（pid + boot id + 进程启动时间，约束 1）
//!   → 回环 HTTP 读 `/health` + `/current` → 写进程内快照缓存。**本层任何失败静默降级
//!   为无观察**（保持既有快照值直到新鲜度降级，绝不抛错打断扫描主链路）。
//! - **同步解析消费**（[`crate::monitor::opencode_parser`]）：`find_sessions` 保持同步
//!   `Vec<Session>`，只消费快照解析后的 [`ResolvedObservation`]——活跃卡**只能**来自
//!   「已核验观察的 sessionID」；cwd / 最新历史行 / active API 一律不得再用于产活跃卡
//!   （约束 6，历史/未读语义保留）。
//!
//! 消费语义（附件约束 1-4 + 宪法「读不到保持未知」+ fix round 1 复审 M1/M2）：
//! - `home` 路由（新鲜）→ [`ResolvedObservation::Home`]（权威「无会话」）；
//! - `session` 路由（新鲜）→ [`ResolvedObservation::Opened`]（权威「已打开」，按 ID 读
//!   DB 出卡，空闲也出卡）；
//! - 读失败/过期但**同代际且最后确认是打开** → [`ResolvedObservation::Retained`]（复审
//!   保留最后确认的记录，但不作为活跃卡来源；不重盖新鲜戳、不跨重启持久）；
//! - 其余一切（无登记 / 从未有观察 / 进程退出 / **同 PID 换代** / 身份不符 / 过期且最后
//!   确认非打开 / 未知路由形状）→ [`ResolvedObservation::Unknown`]（**未知 ≠ 首页**：
//!   不产卡也不冒充旧会话）。
//!
//! 代际守卫（复审 M1）：观察身份三元组（pid + boot + 进程启动时间）不止在采集时校验，
//! **消费时逐拍复验**——缓存锚定的 `started_at_ms` 必须与当前进程实例一致；采集器清理
//! 残迹登记时同步失效缓存；采集中途进程退出/换代的迟到读数不得写回
//!（[`generation_matches`] 闸）。
//!
//! 新鲜度（约束 4）：[`OBSERVATION_FRESH_MS`] = 15s ≈ 5 个 3s 扫描周期（采集节奏 2s，
//! 阈值给出 7 拍容错）。阈值内 = 新鲜确认态；阈值外 = 保留态（见上），永不冒充新鲜
//! ——`observed_at` 只有成功读数才推进。

use once_cell::sync::Lazy;
use serde::Deserialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use crate::adapter::AgentProcess;
use crate::services::opencode_native::binding_gate::LockedWindow;
#[cfg(any(windows, target_os = "macos"))]
use crate::services::opencode_native::platform_target::{
    process_alive_state, terminal_candidate, ProcessAliveState, TerminalPresence,
};

#[cfg(any(windows, target_os = "macos"))]
use crate::services::opencode_native::platform_target::terminal_presence;

/// 观察新鲜阈值（毫秒）：超过即从「新鲜确认态」转入「保留态」语义（附件约束 4 +
/// 复审 M2；N 按 3s 扫描节奏定为 5 个扫描周期，记录于模块文档）。
pub const OBSERVATION_FRESH_MS: i64 = 15_000;
/// 采集节奏：略快于 3s 扫描，保证解析侧每次消费都有近 2s 内的读数可取。
pub(crate) const COLLECT_CADENCE_MS: u64 = 2_000;
/// 单次 HTTP 读数超时（回环 + 插件进程内同步读，正常亚毫秒；1.5s 已是极宽上限）。
const FETCH_TIMEOUT: Duration = Duration::from_millis(1500);
/// 响应体上限（/health、/current 都是小 JSON；64KB 与 opencode_native 同量级）。
const MAX_BODY_BYTES: usize = 64 * 1024;
/// 端点登记目录（bridge.json 形态的 Tuvis 私有目录；插件与 Rust 读取侧共用此约定，
/// 一致性由 `plugin_asset_registration_contract_matches_rust_reader` 源码锁看守）。
const REGISTRATION_SUBDIR: &str = ".tuvis/opencode-tui";

/// 解析器消费口径的窗口观察（已把身份核验、新鲜度、读失败全部折叠进来）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedObservation {
    /// 首页（`router.current() == {"type":"home"}`）：权威「无会话」。
    Home,
    /// 会话页（`{"type":"session","sessionID":"ses_…"}`）：该窗口当前打开着这个会话。
    /// **新鲜确认态**：读数在新鲜阈值内。
    Opened {
        /// 已核验的会话 ID（活跃卡唯一来源）。
        session_id: String,
        /// 插件侧报告的目录（若有）；卡片目录仍以 DB 行为权威，本字段只作诊断。
        directory: Option<String>,
    },
    /// **保留态**（fix round 1 / 复审 M2）：读失败超阈值期间的「最后确认打开态」——
    /// 不宣告会话已关闭，也不作为活跃卡来源；不重盖新鲜戳、不跨重启持久。
    /// 恢复新鲜观察后可重新上板。
    /// 进程存活与代际一致仍由消费守卫逐拍校验（窗口真退了代际守卫立即失效保留态）。
    Retained {
        session_id: String,
        directory: Option<String>,
    },
    /// 无观察 / 进程退出 / 代际不符 / 身份不符 / 未知路由形状 / 过期且最后确认非打开。
    /// **未知 ≠ 首页**：不产卡、不冒充旧会话、不清历史（未读语义在 adapter 层保留）。
    Unknown,
}

/// 插件自述的端点登记（`~/.tuvis/opencode-tui/<pid>.json`，0600）。
/// 字段约束 2：端点**只**来自插件自述登记，兔维斯侧禁止任何端口扫描。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registration {
    pub pid: u32,
    /// 本次 TUI 进程 boot 的 UUID（插件 setup 时生成；/health 必须逐字一致）。
    pub boot: String,
    /// 插件回环 HTTP 端口（listen(0) 由内核分配）。
    pub port: u16,
    /// 新版指针还须有以本 boot 命名、内容相同的存续凭证。
    pub lease: bool,
}

/// 登记文件 JSON 形态（多余字段如 `at` 忽略；缺必需字段即非法）。
#[derive(Deserialize)]
struct RegistrationFile {
    pid: u32,
    boot: String,
    port: u16,
    #[serde(default, deserialize_with = "parse_lease_marker")]
    lease: bool,
}

fn parse_lease_marker<'de, D: serde::Deserializer<'de>>(de: D) -> Result<bool, D::Error> {
    if bool::deserialize(de)? {
        Ok(true)
    } else {
        Err(serde::de::Error::custom("invalid observer lease"))
    }
}

/// 一扇已核验窗口的观察（身份三元组 = pid + boot id + 进程启动时间，附件约束 1）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowObservation {
    pub pid: u32,
    pub boot_id: String,
    /// Tuvis 侧 sysinfo 读到的进程启动时刻（epoch 毫秒）；身份防 PID 复用。
    pub started_at_ms: i64,
    /// 读数时刻（epoch 毫秒）；新鲜度阈值以此为锚。
    pub observed_at_ms: i64,
    /// 验收本次观察时冻结的原生进程创建时刻：
    /// - Windows：`GetProcessTimes` 的 100 ns `FILETIME`；
    /// - macOS：`macos_process::process_creation` 的微秒级 `PROC_PIDTBSDINFO`。
    ///
    /// 与 `started_at_ms` 同一次采集写入；消费侧只读这份证据，绝不在出卡或
    /// 分流时按当前 pid 重查（pid 复用会把新进程身份补到旧窗口上）。
    #[cfg(any(test, windows, target_os = "macos"))]
    pub process_creation: Option<u64>,
    pub route: ResolvedObservation,
}

/// 只记成员变化，不记成功心跳。最后一窗离开后仍保留修订，防止同 boot 切走再回。
/// 有界表满时一次性推进所有 SID 的下界，不能因淘汰恢复旧修订。
#[cfg(target_os = "macos")]
struct MembershipRevisions {
    by_session: HashMap<String, (u128, Option<String>)>,
    floor: u128,
    latest: u128,
}

#[cfg(target_os = "macos")]
impl Default for MembershipRevisions {
    fn default() -> Self {
        let nonce = rand::random::<u128>();
        Self {
            by_session: HashMap::new(),
            floor: nonce,
            latest: nonce,
        }
    }
}

// 隔离单例只取起止计数差，区分采样间失联、原生证明变化与显式退役。
#[cfg(all(test, target_os = "macos"))]
pub(crate) mod scope_counts {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    pub(crate) static MASTER_MISSING: AtomicU64 = AtomicU64::new(0);
    pub(super) static DISCONNECTED: AtomicU64 = AtomicU64::new(0);
    thread_local! { pub(crate) static FILE_VIEWS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) }; }
    pub(super) static CHANGED: AtomicU64 = AtomicU64::new(0);
    pub(super) static WITNESS: AtomicU64 = AtomicU64::new(0);
    pub(super) static RETIRED: AtomicU64 = AtomicU64::new(0);

    pub(crate) fn snapshot() -> [u64; 5] {
        [&MASTER_MISSING, &DISCONNECTED, &CHANGED, &WITNESS, &RETIRED]
            .map(|counter| counter.load(Relaxed))
    }
}

#[cfg(target_os = "macos")]
impl MembershipRevisions {
    fn current(&self, sid: &str) -> u128 {
        self.by_session.get(sid).map_or(self.floor, |entry| entry.0)
    }

    fn changed(&mut self, route: &ResolvedObservation) {
        let (ResolvedObservation::Opened { session_id, .. }
        | ResolvedObservation::Retained { session_id, .. }) = route
        else {
            return;
        };
        #[cfg(all(test, target_os = "macos"))]
        scope_counts::CHANGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.advance(session_id);
    }

    fn advance(&mut self, session_id: &str) {
        self.latest = self.latest.wrapping_add(1);
        if self.by_session.len() >= 4096 {
            self.by_session.clear();
            self.floor = self.latest;
        }
        self.by_session
            .insert(session_id.to_owned(), (self.latest, None));
    }
}

/// 进程内观察状态（fix round 3 合并单锁）：观察缓存 + 磁盘登记身份主张共用一把锁——
/// 消费侧一次取锁即得**同一瞬间的成对视图**，杜绝「A 主张 × B 观察」的跨代际拼视图
///（采集层写、解析层读；读写都是亚微秒级内存操作，无 IO 持锁）。
#[derive(Default)]
struct ObservationState {
    #[cfg(target_os = "macos")]
    membership: MembershipRevisions,
    /// pid → 最近一次成功核验的观察（权威身份来源）。
    observations: HashMap<u32, WindowObservation>,
    /// pid → 最近一拍磁盘登记身份主张（boot，**不经 HTTP 核验**，只作消费侧 boot
    /// 比对与换代失效的输入）。
    claims: HashMap<u32, String>,
    /// 与观察一同冻结的采集根与端点。复核不能另猜 HOME 或按 PID 补取新端口。
    registrations: HashMap<u32, SampleSource>,
    disconnected: HashMap<u32, DisconnectedSource>,
    // 展示 TTL / 容量淘汰不证明终端退出。只留拒写所需的进程代际和最后 SID。
    unresolved: HashMap<u32, (u64, String)>,
    #[cfg(any(windows, target_os = "macos"))]
    loaded_observers: HashMap<u32, LoadedObserver>,
}

/// 仅保留最后核实过的只读事实。业务动作和队列另有自己的持久化生命周期。
#[cfg(any(windows, target_os = "macos", test))]
const DISCONNECTED_TTL: Duration = Duration::from_secs(60);
const MAX_DISCONNECTED: usize = 128;

#[derive(Clone)]
struct DisconnectedSource {
    source: SampleSource,
    since: std::time::Instant,
}

/// 每次 HTTP 验收建立独立的 Arc。并发读者持有旧 Arc 期间，即使同毫秒、同路由、
/// 同一进程和插件再次验收，旧读者也不能把新记录撤销。失联保留同一个 Arc。
type SampleSource = std::sync::Arc<(PathBuf, Registration)>;

struct FrozenSample {
    observation: WindowObservation,
    source: SampleSource,
    disconnected: bool,
}

impl FrozenSample {
    fn registration(&self) -> &Registration {
        &self.source.1
    }

    fn home(&self) -> &Path {
        &self.source.0
    }

    fn current_registration(&self) -> Option<Registration> {
        registration_for_incarnation(
            self.home(),
            &LockedWindow {
                pid: self.observation.pid,
                started_at_ms: self.observation.started_at_ms,
                boot: Some(self.observation.boot_id.clone()),
            },
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SampleValidity {
    Current,
    Disconnected,
    Replaced,
    Retired,
}

impl FrozenSample {
    fn check_registration(&self, validity: SampleValidity) -> SampleValidity {
        if validity == SampleValidity::Retired {
            return validity;
        }
        match self.current_registration() {
            Some(reg) if &reg != self.registration() => SampleValidity::Replaced,
            None => SampleValidity::Disconnected,
            Some(_) if self.disconnected => SampleValidity::Disconnected,
            Some(_) => validity,
        }
    }
}

impl ObservationStore {
    /// 单窗核对同样只写回原版本。版本冲突不表示原窗已关闭。
    fn check_sample(&self, sample: &FrozenSample, validity: SampleValidity) -> bool {
        let pid = sample.observation.pid;
        let validity = sample.check_registration(validity);
        let mut state = self.lock();
        if !state.matches_sample(pid, Some(sample)) {
            return false;
        }
        state.apply_validity(pid, validity);
        validity == SampleValidity::Current
    }
}

#[cfg(any(windows, target_os = "macos"))]
fn sample_validity(
    sample: &FrozenSample,
    presence: &impl Fn(u32, u64) -> TerminalPresence,
) -> SampleValidity {
    let row = &sample.observation;
    match row
        .process_creation
        .map(|creation| presence(row.pid, creation))
    {
        Some(TerminalPresence::Closed) => SampleValidity::Retired,
        Some(TerminalPresence::Live) => {
            #[cfg(windows)]
            if !windows_sample_fresh(row) {
                return SampleValidity::Disconnected;
            }
            SampleValidity::Current
        }
        _ => SampleValidity::Disconnected,
    }
}

impl ObservationState {
    fn apply_validity(&mut self, pid: u32, validity: SampleValidity) {
        match validity {
            SampleValidity::Current => {}
            SampleValidity::Disconnected => self.disconnect(pid),
            SampleValidity::Replaced => self.forget_display(pid),
            SampleValidity::Retired => self.forget(pid),
        }
    }

    fn forget_display(&mut self, pid: u32) {
        #[cfg(any(windows, target_os = "macos"))]
        let unresolved = self.observations.get(&pid).and_then(|row| {
            let (ResolvedObservation::Opened { session_id, .. }
            | ResolvedObservation::Retained { session_id, .. }) = &row.route
            else {
                return None;
            };
            Some((row.process_creation?, session_id.clone()))
        });
        // 仅展示失效。TTL 后已没有完整行；再次换登记时仍需保留上次的拒写证据。
        self.clear_display_fields(pid);
        #[cfg(any(windows, target_os = "macos"))]
        if let Some(route) = unresolved {
            self.unresolved.insert(pid, route);
        }
    }

    /// 确认终端退出或进程换代才清除紧凑证据。成功验收新路由时另行替换。
    fn forget(&mut self, pid: u32) {
        self.unresolved.remove(&pid);
        self.clear_display_fields(pid);
    }

    fn clear_display_fields(&mut self, pid: u32) {
        #[cfg(target_os = "macos")]
        if let Some(old) = self.observations.get(&pid) {
            self.membership.changed(&old.route);
        }
        self.observations.remove(&pid);
        self.claims.remove(&pid);
        self.registrations.remove(&pid);
        self.disconnected.remove(&pid);
        #[cfg(any(windows, target_os = "macos"))]
        self.loaded_observers.remove(&pid);
    }

    fn disconnect(&mut self, pid: u32) {
        #[cfg(any(windows, target_os = "macos"))]
        self.loaded_observers.remove(&pid);
        if let Some(source) = self.registrations.remove(&pid) {
            #[cfg(all(test, target_os = "macos"))]
            scope_counts::DISCONNECTED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            #[cfg(target_os = "macos")]
            if let Some(old) = self.observations.get(&pid) {
                self.membership.changed(&old.route);
            }
            self.disconnected.insert(
                pid,
                DisconnectedSource {
                    source,
                    since: std::time::Instant::now(),
                },
            );
            if self.disconnected.len() > MAX_DISCONNECTED {
                if let Some((&oldest, _)) = self
                    .disconnected
                    .iter()
                    .min_by_key(|(_, source)| source.since)
                {
                    self.forget_display(oldest);
                }
            }
        }
    }

    fn source(&self, pid: u32) -> Option<&SampleSource> {
        self.registrations
            .get(&pid)
            .or_else(|| self.disconnected.get(&pid).map(|lost| &lost.source))
    }

    fn freeze(&self, pid: u32) -> Option<FrozenSample> {
        let source = self.source(pid)?;
        let observation = self.observations.get(&pid)?;
        if observation.boot_id != source.1.boot || self.claims.get(&pid) != Some(&source.1.boot) {
            return None;
        }
        Some(FrozenSample {
            observation: observation.clone(),
            source: std::sync::Arc::clone(source),
            disconnected: self.disconnected.contains_key(&pid),
        })
    }

    fn matches_sample(&self, pid: u32, frozen: Option<&FrozenSample>) -> bool {
        match frozen {
            None => self.source(pid).is_none() && !self.observations.contains_key(&pid),
            Some(sample) => {
                self.source(pid)
                    .is_some_and(|current| std::sync::Arc::ptr_eq(current, &sample.source))
                    && self.observations.get(&pid) == Some(&sample.observation)
                    && self.claims.get(&pid) == Some(&sample.registration().boot)
                    && self.disconnected.contains_key(&pid) == sample.disconnected
            }
        }
    }
}

/// 必须先按缓存中的同代身份取候选，再在锁外访问操作系统，并按原记录条件式回收。
/// 插件正常退出后 PID 文件可能消失，因此不能只从本拍枚举出的路径推断死亡。
#[cfg(any(windows, target_os = "macos"))]
fn reconcile_observations(home: &Path, presence: &impl Fn(u32, u64) -> TerminalPresence) {
    let candidates: Vec<_> = {
        let mut state = state_lock();
        let expired: Vec<_> = state
            .disconnected
            .iter()
            .filter(|(_, entry)| entry.since.elapsed() >= DISCONNECTED_TTL)
            .map(|(&pid, _)| pid)
            .collect();
        for pid in expired {
            state.forget_display(pid);
        }
        #[cfg(any(windows, target_os = "macos"))]
        state.loaded_observers.retain(|_, loaded| {
            (0..=OBSERVATION_FRESH_MS).contains(
                &chrono::Utc::now()
                    .timestamp_millis()
                    .saturating_sub(loaded.observed_at_ms),
            )
        });
        // 无任何已核观察的单拍主张不能独立续命。
        let ObservationState {
            observations,
            claims,
            ..
        } = &mut *state;
        claims.retain(|pid, _| observations.contains_key(pid));
        state
            .observations
            .keys()
            .filter_map(|&pid| state.freeze(pid))
            .filter(|sample| sample.home() == home)
            .collect()
    };
    for sample in candidates {
        STATE.check_sample(&sample, sample_validity(&sample, presence));
    }
    // 只清理已确认不存在或换代的紧凑拒写记录。无需重读登记、扫描宿主或发 HTTP。
    let pending: Vec<_> = state_lock()
        .unresolved
        .iter()
        .map(|(&pid, (creation, _))| (pid, *creation))
        .collect();
    for (pid, creation) in pending {
        let gone = match crate::services::opencode_native::process_creation(pid) {
            Some(now) => now != creation,
            None => process_alive_state(pid) == ProcessAliveState::Absent,
        };
        if gone {
            let mut state = state_lock();
            if state
                .unresolved
                .get(&pid)
                .is_some_and(|current| current.0 == creation)
            {
                state.unresolved.remove(&pid);
            }
        }
    }
}

#[cfg(any(windows, target_os = "macos"))]
#[derive(Clone)]
struct LoadedObserver {
    observed_at_ms: i64,
    root: PathBuf,
    loaded_id: Option<String>,
}

/// 每个仍有效的窗口对应一项。旧版没有来源目录时保留未知，防止其它新窗代签。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn loaded_observers() -> Vec<Option<(PathBuf, Option<String>)>> {
    loaded_observers_using(terminal_presence)
}

#[cfg(any(windows, target_os = "macos"))]
fn loaded_observers_using(
    presence: impl Fn(u32, u64) -> TerminalPresence,
) -> Vec<Option<(PathBuf, Option<String>)>> {
    // 只查采集已验收的有限集合。超预算不发布子集，避免遗漏旧版本窗口。
    const MAX_WINDOWS: usize = 128;
    let samples: Vec<_> = {
        let state = state_lock();
        if state.registrations.len() > MAX_WINDOWS {
            return Vec::new();
        }
        state
            .registrations
            .keys()
            .filter_map(|&pid| state.freeze(pid))
            .collect()
    };
    for sample in &samples {
        let row = &sample.observation;
        if !generation_matches(row.started_at_ms, process_fact(row.pid))
            || sample.check_registration(sample_validity(sample, &presence))
                != SampleValidity::Current
        {
            return Vec::new();
        }
    }
    // 不在持锁时查进程或文件。读完后对整个集合再验一次，防止跨代拼接或漏掉新窗。
    let state = state_lock();
    let now = chrono::Utc::now().timestamp_millis();
    if state.registrations.len() != samples.len()
        || samples.iter().any(|sample| {
            let row = &sample.observation;
            !state.matches_sample(row.pid, Some(sample))
                || !(0..=OBSERVATION_FRESH_MS).contains(&now.saturating_sub(row.observed_at_ms))
        })
    {
        return Vec::new();
    }
    // 失联和展示已过期的窗口仍需等待重新验收或确认退出。只附一项未知，
    // 不扩展 PID 集合、不触发额外探测，也不能由其他窗口的版本代签。
    let uncertain = !state.disconnected.is_empty() || !state.unresolved.is_empty();
    samples
        .iter()
        .map(|sample| {
            state
                .loaded_observers
                .get(&sample.observation.pid)
                .map(|loaded| (loaded.root.clone(), loaded.loaded_id.clone()))
        })
        .chain(uncertain.then_some(None))
        .collect()
}

/// 生产采集与生产 Hub 共用一个实例；隔离 Hub 永不读取该实例。
#[derive(Default)]
pub(crate) struct ObservationStore(Mutex<ObservationState>);

impl ObservationStore {
    fn lock(&self) -> std::sync::MutexGuard<'_, ObservationState> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn view(&self) -> ObservationView {
        view_from_state(self, self.lock())
    }
}

static STATE: Lazy<std::sync::Arc<ObservationStore>> =
    Lazy::new(|| std::sync::Arc::new(ObservationStore::default()));

pub(crate) fn production_store() -> std::sync::Arc<ObservationStore> {
    std::sync::Arc::clone(&STATE)
}

fn state_lock() -> std::sync::MutexGuard<'static, ObservationState> {
    STATE.lock()
}

/// 仅测试：清空进程级观察/身份主张/插件装载缓存，避免同一测试二进制内
/// 不同 temp home/窗口的旧观察污染 require_unique 选窗。生产构建不可见。
#[cfg(all(windows, any(test, feature = "opencode-coordinator-tests")))]
pub fn reset_observation_state_for_tests() {
    let mut state = state_lock();
    #[cfg(target_os = "macos")]
    {
        state.membership = MembershipRevisions::default();
    }
    state.observations.clear();
    state.claims.clear();
    state.registrations.clear();
    state.disconnected.clear();
    state.unresolved.clear();
    state.loaded_observers.clear();
}

fn observer_home() -> Option<PathBuf> {
    #[cfg(windows)]
    if let Some(path) = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        return Some(path);
    }
    dirs::home_dir()
}

/// 登记目录（生产）：`~/.tuvis/opencode-tui`。
pub fn registration_dir_for(home: &Path) -> PathBuf {
    home.join(REGISTRATION_SUBDIR)
}

/// 解析登记文件字节（pid 必须为正、boot 非空；port 由 u16 类型天然限域）。
pub(crate) fn parse_registration(bytes: &[u8]) -> Option<Registration> {
    let file: RegistrationFile = serde_json::from_slice(bytes).ok()?;
    if file.pid == 0
        || file.boot.trim().is_empty()
        || (file.lease
            && (file.boot.len() > 128
                || !file
                    .boot
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))))
    {
        return None;
    }
    Some(Registration {
        pid: file.pid,
        boot: file.boot,
        port: file.port,
        lease: file.lease,
    })
}

/// 身份链第 2 环（纯函数）：登记文件必须由**当前进程代际**写下——文件 mtime 不早于
/// 进程启动时刻，否则是 PID 复用前的旧代际残迹（附件约束 1，discovery.rs process_fact
/// 同款守卫思路）。sysinfo 启动时间按整秒向下取整，同代际恒有 `mtime >= started`。
pub(crate) fn verify_incarnation(file_mtime_ms: i64, process_started_at_ms: i64) -> bool {
    file_mtime_ms >= process_started_at_ms
}

/// 解析 `/current` 载荷（`{"route": …, "at": …}`；R0b §9.3 实测形态）：
/// `home` → [`ResolvedObservation::Home`]；`session` + 非空 sessionID →
/// [`ResolvedObservation::Opened`]；其余（plugin 型 / route=null / 形状漂移 / sessionID
/// 空缺）→ [`ResolvedObservation::Unknown`]（不猜）。
pub(crate) fn parse_current(current: &serde_json::Value) -> ResolvedObservation {
    let Some(route) = current.get("route") else {
        return ResolvedObservation::Unknown;
    };
    #[cfg(target_os = "macos")]
    if route.get("type").and_then(|v| v.as_str()) == Some("session")
        && route.get("directory").is_some_and(|v| {
            v.as_str().is_none_or(|dir| {
                !Path::new(dir).is_absolute() || dir.trim() != dir || dir.contains('\0')
            })
        })
    {
        // 显式无效值不能降格为未提供字段。采集端按失证断开旧登记。
        return ResolvedObservation::Unknown;
    }
    match route.get("type").and_then(|t| t.as_str()) {
        Some("home") => ResolvedObservation::Home,
        Some("session") => match route.get("sessionID").and_then(|s| s.as_str()) {
            Some(session_id) if !session_id.trim().is_empty() => ResolvedObservation::Opened {
                session_id: session_id.to_string(),
                directory: route
                    .get("directory")
                    .and_then(|d| d.as_str())
                    .map(str::to_string),
            },
            _ => ResolvedObservation::Unknown,
        },
        _ => ResolvedObservation::Unknown,
    }
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn r3_location_distinguishes_missing_from_invalid_route() {
    let mut route = serde_json::json!({"route":{"type":"session","sessionID":"ses_original"}});
    assert!(matches!(
        parse_current(&route),
        ResolvedObservation::Opened {
            directory: None,
            ..
        }
    ));
    for bad in [
        serde_json::Value::Null,
        serde_json::json!(false),
        serde_json::json!(3),
        serde_json::json!(""),
        serde_json::json!("relative"),
    ] {
        route["route"]["directory"] = bad;
        assert!(
            matches!(parse_current(&route), ResolvedObservation::Unknown),
            "invalid directory accepted"
        );
    }
}

/// 吸收一次成功读数（纯函数，锁内调用）：核验 `/health` 身份（boot + pid 逐字一致，
/// 防同用户进程抢占端口后冒名），核验通过且路由形状已知才写快照。
/// 返回是否写入（false = 拒绝；既有快照保持不变，由新鲜度兜底降级）。
#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) fn absorb_observation(
    snapshot: &mut HashMap<u32, WindowObservation>,
    reg: &Registration,
    started_at_ms: i64,
    health: &serde_json::Value,
    current: &serde_json::Value,
    now_ms: i64,
) -> bool {
    absorb_observation_inner(snapshot, reg, started_at_ms, health, current, now_ms)
}

#[cfg(any(windows, target_os = "macos"))]
fn absorb_observation_with_creation(
    snapshot: &mut HashMap<u32, WindowObservation>,
    reg: &Registration,
    started_at_ms: i64,
    health: &serde_json::Value,
    current: &serde_json::Value,
    now_ms: i64,
    creation: u64,
) -> bool {
    if crate::services::opencode_native::process_creation(reg.pid) != Some(creation) {
        return false;
    }
    absorb_observation_inner(
        snapshot,
        reg,
        started_at_ms,
        health,
        current,
        now_ms,
        creation,
    )
}

fn absorb_observation_inner(
    snapshot: &mut HashMap<u32, WindowObservation>,
    reg: &Registration,
    started_at_ms: i64,
    health: &serde_json::Value,
    current: &serde_json::Value,
    now_ms: i64,
    #[cfg(any(windows, target_os = "macos"))] creation: u64,
) -> bool {
    let health_pid = health.get("pid").and_then(|p| p.as_u64());
    let health_boot = health.get("boot").and_then(|b| b.as_str());
    if health_pid != Some(u64::from(reg.pid)) || health_boot != Some(reg.boot.as_str()) {
        return false;
    }
    let route = parse_current(current);
    if route == ResolvedObservation::Unknown {
        // 未知路由形状（plugin 型 / 形状漂移 / 读失败透传 null）：不写快照——
        // 保留既有观察直到新鲜度降级（约束 3「不清卡」）
        return false;
    }
    // 原生创建身份来自 HTTP 读取前捕获且在验收时复核的同一代际（Windows FILETIME / macOS 微秒）。
    #[cfg(any(windows, target_os = "macos"))]
    let process_creation = Some(creation);
    snapshot.insert(
        reg.pid,
        WindowObservation {
            pid: reg.pid,
            boot_id: reg.boot.clone(),
            started_at_ms,
            observed_at_ms: now_ms,
            #[cfg(any(windows, target_os = "macos"))]
            process_creation,
            // Linux 测试也覆盖 Windows 宿主判定。普通观察没有原生创建证据。
            #[cfg(all(test, not(any(windows, target_os = "macos"))))]
            process_creation: None,
            route,
        },
    );
    true
}

/// 快照 → 解析消费口径（同步，进程事实 + 登记身份主张注入）。
/// 身份三元组（pid + boot + started_at）在**消费侧**全等才可消费：
/// - pid：键位对位（恒成立才走到本函数）；
/// - started_at：`current_started_at_ms` 与缓存逐字一致（进程退出/换代 → Unknown）；
/// - boot：`current_claim_boot`（采集层从磁盘登记刷新的身份主张）与缓存 `boot_id`
///   逐字一致——主张换代 → Unknown，即使缓存仍在新鲜期内、也不得进入保留态
///   （fix round 2 / 复审 M1 残余：伪造或异常复用的同 pid 同启动时间新登记）；
///   主张缺失（None，登记文件被删/尚未采集到）→ 不启用 boot 轴，退回 started_at 守卫。
pub(crate) fn resolve_with(
    cached: Option<&WindowObservation>,
    now_ms: i64,
    current_started_at_ms: Option<i64>,
    current_claim_boot: Option<&str>,
) -> ResolvedObservation {
    let Some(o) = cached else {
        return ResolvedObservation::Unknown;
    };
    // 代际守卫（复审 M1）：进程退出 / 同 PID 换代 → 旧观察立即作废。
    // 启动时刻由同一 process_fact 语义（sysinfo 整秒 ×1000）产出，同代际逐字稳定。
    if !generation_matches(o.started_at_ms, current_started_at_ms) {
        return ResolvedObservation::Unknown;
    }
    // boot 轴守卫（fix round 2，复审 M1 残余）：磁盘登记主张换代（同 pid(+同启动时间)
    // 出现新 boot = 伪造/异常复用信号）→ 旧观察立即不可消费，也不得进入保留态
    if let Some(claim) = current_claim_boot {
        if o.boot_id != claim {
            return ResolvedObservation::Unknown;
        }
    }
    if now_ms.saturating_sub(o.observed_at_ms) <= OBSERVATION_FRESH_MS {
        return o.route.clone();
    }
    // 过期保留态（复审 M2）：读失败不宣告关闭，但也不再是新鲜确认——
    // 显式降为 Retained（不重盖新鲜戳：observed_at 只有成功读数才推进；不跨重启持久）
    match &o.route {
        ResolvedObservation::Opened {
            session_id,
            directory,
        } => ResolvedObservation::Retained {
            session_id: session_id.clone(),
            directory: directory.clone(),
        },
        _ => ResolvedObservation::Unknown,
    }
}

/// 迟到写回 / 消费共用的代际闸（纯函数）：采集/缓存锚定的进程启动时刻必须与**当前**
/// 进程实例逐字一致——`None`（进程已退）或不等（同 PID 新进程）都判换代。
pub(crate) fn generation_matches(collected_started_at_ms: i64, current: Option<i64>) -> bool {
    current == Some(collected_started_at_ms)
}

/// 仅供测试清理单个夹具。生产失效必须在锁内核对登记代际，不能按 PID 盲删。
#[cfg(test)]
fn invalidate(pid: u32) {
    state_lock().observations.remove(&pid);
}

/// 缓存观察与磁盘登记主张是否 boot 冲突（纯函数）：有缓存且 boot 不等 → 冲突
///（同 pid（+同启动时间）出现新 boot 登记 = 伪造/异常复用信号，旧观察不可再消费）。
pub(crate) fn boot_claim_conflicts_with_cached(
    cached: Option<&WindowObservation>,
    claim_boot: &str,
) -> bool {
    matches!(cached, Some(o) if o.boot_id != claim_boot)
}

/// 消费视图：claims 与 observations 的**一次捕获**产物（同一锁内复制，逐字段一致）。
#[derive(Default)]
pub(crate) struct ObservationView {
    /// 整份快照持续竞争，不能解释为无观察、单窗或旧轨资格。
    pub unstable: bool,
    pub observations: HashMap<u32, WindowObservation>,
    pub claims: HashMap<u32, String>,
    /// 与活动集合互斥，只含 Retained，不能给活动卡或写入提供新鲜证明。
    pub disconnected: HashMap<u32, WindowObservation>,
    pub(crate) unresolved: HashMap<u32, (u64, String)>,
}

/// 一致视图捕获（fix round 3）：消费侧必须一次取锁同时拿到 claims 与 observations——
/// 分两次取锁会拼出跨代际不一致视图（用 A 主张否掉换代后 B 的有效观察 → 无谓丢卡）。
pub(crate) fn consistent_view() -> ObservationView {
    let state = state_lock();
    view_from_state(&STATE, state)
}

fn view_from_state<'a>(
    store: &'a ObservationStore,
    state: std::sync::MutexGuard<'a, ObservationState>,
) -> ObservationView {
    view_from_state_using(
        store,
        state,
        #[cfg(any(windows, target_os = "macos"))]
        terminal_candidate,
    )
}

/// 最多取三次完整快照。采集通常两秒才更新一次，持续变化时交给调用方报告
/// 失联，不能把冲突窗口静默排除后给出“唯一窗口”。
const MAX_VIEW_ATTEMPTS: usize = 3;

fn view_from_state_using<'a>(
    store: &'a ObservationStore,
    mut state: std::sync::MutexGuard<'a, ObservationState>,
    #[cfg(any(windows, target_os = "macos"))] presence: impl Fn(u32, u64) -> TerminalPresence,
) -> ObservationView {
    for _ in 0..MAX_VIEW_ATTEMPTS {
        let mut view = ObservationView {
            claims: state.claims.clone(),
            ..Default::default()
        };
        let candidates: Vec<_> = state
            .observations
            .keys()
            .filter_map(|&pid| state.freeze(pid))
            .collect();
        drop(state);
        // 所有系统取证、登记读取均在锁外完成，整批判定前不发布单行。
        let checked: Vec<_> = candidates
            .into_iter()
            .map(|sample| {
                #[cfg(any(windows, target_os = "macos"))]
                let validity = sample_validity(&sample, &presence);
                #[cfg(not(any(windows, target_os = "macos")))]
                let validity = SampleValidity::Current;
                let status = sample.check_registration(validity);
                (sample, status)
            })
            .collect();

        state = store.lock();
        // 包括已经核验过的窗，也包括冻结时不存在的新窗。冲突不是退役，整批重取。
        if state.observations.len() != checked.len()
            || state.claims != view.claims
            || checked
                .iter()
                .any(|(sample, _)| !state.matches_sample(sample.observation.pid, Some(sample)))
        {
            // 另一扇窗刷新不应抹去本轮已发现的失联。只向版本仍匹配的原行
            // 写回失效，冲突行不动，本轮的活动子集一律不发布。
            for (sample, status) in &checked {
                if *status != SampleValidity::Current
                    && state.matches_sample(sample.observation.pid, Some(sample))
                {
                    state.apply_validity(sample.observation.pid, *status);
                }
            }
            continue;
        }
        for (sample, status) in &checked {
            state.apply_validity(sample.observation.pid, *status);
        }
        view.unresolved.clone_from(&state.unresolved);
        drop(state);
        for (sample, status) in checked {
            let mut observation = sample.observation;
            let pid = observation.pid;
            match status {
                SampleValidity::Current => {
                    view.observations.insert(pid, observation);
                }
                SampleValidity::Disconnected => {
                    if let ResolvedObservation::Opened {
                        session_id,
                        directory,
                    } = observation.route
                    {
                        observation.route = ResolvedObservation::Retained {
                            session_id,
                            directory,
                        };
                        view.disconnected.insert(pid, observation);
                    }
                }
                SampleValidity::Replaced | SampleValidity::Retired => {
                    view.claims.remove(&pid);
                }
            }
        }
        return view;
    }
    ObservationView {
        unstable: true,
        ..Default::default()
    }
}

/// 按扫描到的 TUI 进程取解析后的观察快照（同步纯函数：一致视图 + 进程事实注入）。
pub(crate) fn resolved_for_processes_with(
    processes: &[AgentProcess],
    process_fact: &dyn Fn(u32) -> Option<i64>,
    view: &ObservationView,
    now_ms: i64,
) -> Vec<(u32, ResolvedObservation)> {
    processes
        .iter()
        .map(|p| {
            let Some(observation) = view.observations.get(&p.pid) else {
                return (p.pid, ResolvedObservation::Unknown);
            };
            let resolved = resolve_with(
                Some(observation),
                now_ms,
                process_fact(p.pid),
                view.claims.get(&p.pid).map(String::as_str),
            );
            (p.pid, resolved)
        })
        .collect()
}

#[cfg(any(windows, target_os = "macos"))]
fn resolved_for_processes_with_creation(
    processes: &[AgentProcess],
    process_fact: &dyn Fn(u32) -> Option<i64>,
    creation_fact: &dyn Fn(u32) -> Option<u64>,
    view: &ObservationView,
    now_ms: i64,
) -> Vec<(u32, ResolvedObservation)> {
    resolved_for_processes_with(processes, process_fact, view, now_ms)
        .into_iter()
        .map(|(pid, resolved)| {
            let valid = view.observations.get(&pid).is_some_and(|observation| {
                observation.process_creation.is_some()
                    && creation_fact(pid) == observation.process_creation
            });
            (
                pid,
                if valid {
                    resolved
                } else {
                    ResolvedObservation::Unknown
                },
            )
        })
        .collect()
}

/// 按扫描到的 TUI 进程取解析后的观察快照（生产入口：真实进程事实 + 一致视图 + 当前时刻）。
pub fn resolved_for_processes(processes: &[AgentProcess]) -> Vec<(u32, ResolvedObservation)> {
    let now = chrono::Utc::now().timestamp_millis();
    let view = consistent_view();
    #[cfg(any(windows, target_os = "macos"))]
    return resolved_for_processes_with_creation(
        processes,
        &process_fact,
        &crate::services::opencode_native::process_creation,
        &view,
        now,
    );
    #[cfg(not(any(windows, target_os = "macos")))]
    resolved_for_processes_with(processes, &process_fact, &view, now)
}

/// 生产锁定窗口查询（echo-challenge 归属写门用，H03）：返回当前**新鲜 `Opened`**
/// 持有指定会话的 TUI 窗口身份；没有则 `None`（归属不可证，fail-closed）。
///
/// 与活跃卡同一条判定链（单次取锁的一致视图 + 进程事实代际守卫 + boot 主张守卫 +
/// 新鲜阈值）：`Retained`（过期保留态）不作为锁定来源——写门只认新鲜确认。
/// 多窗口同时打开同一会话时取最小 pid（确定性；其余窗口拿不到交付控制文件、
/// 不会应答 challenge）。
pub fn fresh_opened_window(session_id: &str) -> Option<LockedWindow> {
    find_opened_window(session_id, None, false)
}

#[cfg(any(windows, target_os = "macos", test))]
pub(crate) fn fresh_opened_window_for_pid(session_id: &str, pid: u32) -> Option<LockedWindow> {
    find_opened_window(session_id, Some(pid), false)
}

#[cfg(any(windows, target_os = "macos"))]
#[derive(PartialEq, Eq)]
pub struct WindowsOpened {
    pub session_id: String,
    pub directory: Option<String>,
    pub identity: String,
    pub pid: u32,
    /// Windows GetProcessTimes FILETIME（100ns）或 macOS PROC_PIDTBSDINFO 微秒，观察产生时冻结；
    /// 看板/跃迁/seen 只使用此身份，不再携带 sysinfo 毫秒启动时刻。
    pub process_creation: u64,
    /// 插件自登记的 boot 代际（WindowsWindowKey 的一部分）。
    pub boot: Option<String>,
}

/// 手机读侧直接取窗口观察，不经过旧终端路径按会话 ID 去重的卡片。
/// 集成夹具经产品看板路径取窗口观察（与看板同一只读入口）。
#[cfg(all(
    any(windows, target_os = "macos"),
    any(test, feature = "opencode-coordinator-tests")
))]
pub fn windows_opened_sessions_for_tests(
    home: &Path,
    session_id: Option<&str>,
) -> Vec<WindowsOpened> {
    windows_opened_sessions(home, session_id)
}

#[cfg(all(
    any(windows, target_os = "macos"),
    any(test, feature = "opencode-coordinator-tests")
))]
pub(crate) fn windows_opened_sessions(home: &Path, session_id: Option<&str>) -> Vec<WindowsOpened> {
    STATE.windows_opened_sessions(home, session_id)
}

#[cfg(any(windows, target_os = "macos"))]
impl ObservationStore {
    pub(crate) fn windows_opened_sessions(
        &self,
        home: &Path,
        session_id: Option<&str>,
    ) -> Vec<WindowsOpened> {
        self.windows_opened_sessions_checked(home, session_id)
            .unwrap_or_default()
    }

    /// None 表示一整批仍不稳定，Some(empty) 才表示稳定地没有匹配窗口。
    pub(crate) fn windows_opened_sessions_checked(
        &self,
        home: &Path,
        session_id: Option<&str>,
    ) -> Option<Vec<WindowsOpened>> {
        self.window_set_checked(home, session_id, false)
            .map(|(opened, _)| opened)
    }

    /// 原窗扫描已经做过整组实体与登记检查。这里仅冻结内存成员和修订，
    /// 全组中任何未上板、未解析或失联成员都不能被当作唯一窗。
    #[cfg(target_os = "macos")]
    pub(crate) fn archive_members(&self) -> HashMap<String, (u128, Vec<String>)> {
        let Ok(state) = self.0.try_lock() else {
            return HashMap::new();
        };
        let mut blocked: std::collections::HashSet<_> = state
            .unresolved
            .values()
            .map(|(_, sid)| sid.clone())
            .collect();
        let mut groups = HashMap::new();
        for (&pid, row) in &state.observations {
            let sid = match &row.route {
                ResolvedObservation::Opened { session_id, .. } => session_id,
                ResolvedObservation::Retained { session_id, .. } => {
                    blocked.insert(session_id.clone());
                    continue;
                }
                _ => continue,
            };
            let Some(creation) = row
                .process_creation
                .filter(|_| !state.disconnected.contains_key(&pid) && state.freeze(pid).is_some())
            else {
                blocked.insert(sid.clone());
                continue;
            };
            let locked = LockedWindow {
                pid,
                started_at_ms: row.started_at_ms,
                boot: Some(row.boot_id.clone()),
            };
            groups
                .entry(sid.clone())
                .or_insert_with(|| (state.membership.current(sid), Vec::new()))
                .1
                .push(windows_window_key(&locked, creation));
        }
        groups.retain(|sid, (_, ids)| {
            ids.sort_unstable();
            !blocked.contains(sid)
        });
        groups
    }

    /// 提交归档时已持有本机 DB 锁，不得等待观察锁。
    #[cfg(target_os = "macos")]
    pub(crate) fn try_membership_revision(&self, sid: &str) -> Option<u128> {
        Some(self.0.try_lock().ok()?.membership.current(sid))
    }

    pub(crate) fn membership_revision(&self, sid: &str) -> u128 {
        #[cfg(target_os = "macos")]
        return self.lock().membership.current(sid);
        #[cfg(windows)]
        {
            let _ = sid;
            0
        }
    }

    /// 原生取证可能比观察心跳慢。只允许同一成员修订的完整结果推进历史，
    /// 同证据不变，失证也记一次变化。只存脱敏摘要，锁内不做 I/O 或散列。
    #[cfg(target_os = "macos")]
    pub(crate) fn record_native_scope(
        &self,
        sid: &str,
        expected: u128,
        witness: String,
    ) -> Option<u128> {
        let mut state = self.lock();
        let history = &mut state.membership;
        if history.current(sid) != expected {
            return None;
        }
        let (revision, previous) = history
            .by_session
            .entry(sid.to_owned())
            .or_insert((expected, None));
        if previous.as_ref().is_some_and(|old| old != &witness) {
            #[cfg(all(test, target_os = "macos"))]
            scope_counts::WITNESS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            history.latest = history.latest.wrapping_add(1);
            *revision = history.latest;
        }
        *previous = Some(witness);
        Some(*revision)
    }

    /// 原服务的正式响应或唯一物理对端已经与旧目标冲突。只撤销读取开始时
    /// 的那一代，不能用拒绝路径顺手给新目标赋权，也不能覆盖另一份较新的确认。
    #[cfg(target_os = "macos")]
    pub(crate) fn invalidate_native_scope(
        &self,
        sid: &str,
        expected: u128,
        epoch_current: impl FnOnce() -> bool,
    ) -> bool {
        let mut state = self.lock();
        // 锁内只读取监听代际原子值。新监听读取成员修订也必须经此锁。
        if state.membership.current(sid) != expected || !epoch_current() {
            return false;
        }
        #[cfg(all(test, target_os = "macos"))]
        scope_counts::RETIRED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        state.membership.advance(sid);
        true
    }

    /// 与读侧从同一批观察提取写冲突。失联/过期项只撤权，不返回成可读窗。
    pub(crate) fn windows_write_set_checked(
        &self,
        home: &Path,
        session_id: &str,
    ) -> Option<(Vec<WindowsOpened>, bool)> {
        self.window_set_checked(home, Some(session_id), true)
    }

    fn window_set_checked(
        &self,
        home: &Path,
        session_id: Option<&str>,
        check_unresolved: bool,
    ) -> Option<(Vec<WindowsOpened>, bool)> {
        #[cfg(all(test, target_os = "macos"))]
        scope_counts::FILE_VIEWS.with(|n| n.set(n.get() + 1));
        let view = self.view();
        if view.unstable {
            return None;
        }
        let now = chrono::Utc::now().timestamp_millis();
        let mut opened: Vec<_> = view
            .observations
            .iter()
            .filter_map(|(&pid, observation)| {
                if !matches!(&observation.route, ResolvedObservation::Opened { session_id: opened, .. } if session_id.is_none_or(|wanted| opened == wanted)) {
                    return None;
                }
                let ResolvedObservation::Opened { session_id, directory } = resolve_with(
                    Some(observation),
                    now,
                    process_fact(pid),
                    view.claims.get(&pid).map(String::as_str),
                ) else {
                    return None;
                };
                let window = LockedWindow {
                    pid,
                    started_at_ms: observation.started_at_ms,
                    boot: Some(observation.boot_id.clone()),
                };
                if !windows_registration_current(home, &window) {
                    return None;
                }
                // 创建身份在验收观察时已冻结；缺失即未知，绝不在出卡时按 pid 重查。
                let creation = observation.process_creation?;
                if crate::services::opencode_native::process_creation(pid) != Some(creation) {
                    return None;
                }
                Some(WindowsOpened {
                    session_id,
                    directory,
                    identity: windows_window_key(&window, creation),
                    pid,
                    process_creation: creation,
                    boot: window.boot.clone(),
                })
            })
            .collect();
        opened.sort_unstable_by_key(|window| window.pid);
        let mut unresolved = false;
        if check_unresolved {
            // 缓存中本来指向同 SID，却因过期、失联、采样期间登记变化等未成为 Opened。
            let opened_pids: std::collections::HashSet<_> =
                opened.iter().map(|window| window.pid).collect();
            unresolved=view.observations.values().chain(view.disconnected.values()).any(|row|{
                matches!(&row.route, ResolvedObservation::Opened {session_id:sid,..} | ResolvedObservation::Retained{session_id:sid,..} if Some(sid.as_str())==session_id)
                && !opened_pids.contains(&row.pid)
            });
            for (&pid, route) in &view.unresolved {
                if Some(route.1.as_str()) != session_id {
                    continue;
                }
                if terminal_candidate(pid, route.0) == TerminalPresence::Closed {
                    let mut state = self.lock();
                    if state.unresolved.get(&pid) == Some(route) {
                        state.unresolved.remove(&pid);
                    } else {
                        return None;
                    }
                } else {
                    unresolved = true;
                }
            }
        }
        Some((opened, unresolved))
    }
}

/// **共享新建物化的归属判据**（2026-12-09 规格复审阻断②）：给定本次已核验 TUI 的
/// pid 与精确创建代际（Unix 毫秒，来自 `window::launch_track` 的定位结论）以及
/// 待确认会话 id，回答「该窗的原生观察是否就是这个会话」：
/// - `Some(true)`：observations 里该 pid 的记录是 `Opened{session_id}`，且观察冻结的
///   创建代际与本次定位一致、与当前进程代际仍一致（新鲜 `Opened`，归属成立）；
/// - `Some(false)`：该 pid 有观察但指另一会话（或代际已变）——**不得**据时间猜；
/// - `None`：该 pid 无观察/路由未知（观察插件未到位等）——未知，调用方按「不能
///   仅凭 discoverer 时间命中确认」失败，绝不冒充成功。
///
/// 与 `windows_opened_window` 的区别：本函数**不查登记文件新鲜度**、不做挑战核验，
/// 只回答「观察记录是否指该会话 + 代际一致」。它只用于**本请求亲手拉起并已精确定位**
/// 的进程上做会话归属限定，安全边界由 pid+代际先行成立。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn windows_opened_session_for(
    pid: u32,
    creation_ms: u64,
    session_id: &str,
) -> Option<bool> {
    Some(
        matches!(windows_creation_observation(pid, creation_ms)?, ResolvedObservation::Opened { session_id: opened, .. } if opened == session_id),
    )
}

/// 持久 confirmed 前的身份复核：给定**投影实际使用的** `expected_identity` 与原
/// OS 创建代际（Windows FILETIME / macOS 微秒），只读观察仍须是同 PID/同代际的
/// `Opened{session_id}` 且身份全等。
/// 不再按裸 SID 另找候选——避免认到同 SID 兄弟窗或换代后的 boot；任一不符 → false。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn windows_opened_identity_matches(
    pid: u32,
    creation_raw: u64,
    session_id: &str,
    expected_identity: &str,
) -> bool {
    if creation_raw == 0 || expected_identity.trim().is_empty() {
        return false;
    }
    STATE
        .windows_opened_window(session_id, pid, Some(expected_identity))
        .is_some_and(|(_, creation)| {
            creation == creation_raw
                && crate::services::opencode_native::process_creation(pid) == Some(creation)
        })
}

/// 首句只能提交给已报告首页、尚未打开别的会话的本次新窗。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn windows_creation_observer_ready(pid: u32, creation_ms: u64) -> bool {
    matches!(
        windows_creation_observation(pid, creation_ms),
        Some(ResolvedObservation::Home)
    )
}

#[cfg(any(windows, target_os = "macos"))]
fn windows_creation_observation(pid: u32, creation_ms: u64) -> Option<ResolvedObservation> {
    let view = consistent_view();
    let observation = view.observations.get(&pid)?;
    let frozen_creation = observation.process_creation?;
    let frozen_ms = crate::services::opencode_native::process_creation_to_unix_ms(frozen_creation)?;
    if frozen_ms != creation_ms
        || crate::services::opencode_native::process_creation(pid) != Some(frozen_creation)
    {
        return None;
    }
    Some(resolve_with(
        Some(observation),
        chrono::Utc::now().timestamp_millis(),
        process_fact(pid),
        view.claims.get(&pid).map(String::as_str),
    ))
}

#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn windows_window_key(window: &LockedWindow, creation: u64) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    hash.update(window.pid.to_le_bytes());
    hash.update(window.started_at_ms.to_le_bytes());
    hash.update(creation.to_le_bytes());
    hash.update(window.boot.as_deref().unwrap_or_default().as_bytes());
    hash.finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(any(windows, target_os = "macos"))]
impl ObservationStore {
    pub(crate) fn windows_opened_window(
        &self,
        session_id: &str,
        pid: u32,
        identity: Option<&str>,
    ) -> Option<(LockedWindow, u64)> {
        let view = self.view();
        let window = view
            .find_opened_window(session_id, identity.map(|_| pid), identity.is_none())
            .filter(|window| window.pid == pid)?;
        let observation = view.observations.get(&pid)?;
        if observation.started_at_ms != window.started_at_ms
            || Some(observation.boot_id.as_str()) != window.boot.as_deref()
            || !matches!(&observation.route, ResolvedObservation::Opened { session_id: opened, .. } if opened == session_id)
        {
            return None;
        }
        let creation = observation.process_creation?;
        if crate::services::opencode_native::process_creation(pid) != Some(creation)
            || identity.is_some_and(|expected| windows_window_key(&window, creation) != expected)
        {
            return None;
        }
        Some((window, creation))
    }
}

fn find_opened_window(
    session_id: &str,
    expected_pid: Option<u32>,
    require_unique: bool,
) -> Option<LockedWindow> {
    STATE.find_opened_window(session_id, expected_pid, require_unique)
}

impl ObservationStore {
    pub(crate) fn find_opened_window(
        &self,
        session_id: &str,
        expected_pid: Option<u32>,
        require_unique: bool,
    ) -> Option<LockedWindow> {
        self.view()
            .find_opened_window(session_id, expected_pid, require_unique)
    }
}

impl ObservationView {
    fn find_opened_window(
        &self,
        session_id: &str,
        expected_pid: Option<u32>,
        require_unique: bool,
    ) -> Option<LockedWindow> {
        self.find_opened_window_using(
            session_id,
            expected_pid,
            require_unique,
            |pid, _observation| {
                #[cfg(any(windows, target_os = "macos"))]
                if _observation.process_creation.is_none()
                    || crate::services::opencode_native::process_creation(pid)
                        != _observation.process_creation
                {
                    return None;
                }
                process_fact(pid)
            },
        )
    }

    fn find_opened_window_using(
        &self,
        session_id: &str,
        expected_pid: Option<u32>,
        require_unique: bool,
        current_start: impl Fn(u32, &WindowObservation) -> Option<i64>,
    ) -> Option<LockedWindow> {
        if self.unstable {
            return None;
        }
        let now = chrono::Utc::now().timestamp_millis();
        let mut locked: Option<LockedWindow> = None;
        for (pid, observation) in &self.observations {
            if expected_pid.is_some_and(|expected| expected != *pid) {
                continue;
            }
            let started = match current_start(*pid, observation) {
                Some(started) => started,
                None => continue,
            };
            let resolved = resolve_with(
                Some(observation),
                now,
                Some(started),
                self.claims.get(pid).map(String::as_str),
            );
            let ResolvedObservation::Opened {
                session_id: opened, ..
            } = resolved
            else {
                continue;
            };
            if opened != session_id {
                continue;
            }
            let candidate = LockedWindow {
                pid: *pid,
                started_at_ms: observation.started_at_ms,
                boot: Some(observation.boot_id.clone()),
            };
            locked = Some(match locked {
                Some(_) if require_unique => return None,
                Some(current) if current.pid <= candidate.pid => current,
                _ => candidate,
            });
        }
        locked
    }
}

/// 登记已经观察到同进程代际的不同 boot 时，可提前否定原插件授权。
pub(crate) fn plugin_boot_changed(window: &LockedWindow) -> bool {
    plugin_boot_changed_using(window, &process_fact, dirs::home_dir)
}

fn plugin_boot_changed_using(
    window: &LockedWindow,
    process: &dyn Fn(u32) -> Option<i64>,
    home: impl FnOnce() -> Option<PathBuf>,
) -> bool {
    let Some(boot) = window.boot.as_deref() else {
        return false;
    };
    if process(window.pid) != Some(window.started_at_ms) {
        return false;
    }
    let Some(home) = home() else {
        return false;
    };
    registration_for_incarnation(&home, window).is_some_and(|reg| reg.boot != boot)
}

/// 登记指针及凭证都只允许本目录普通文件，大小、最终路径、文件类型均逐次复核。
fn read_observer_bytes(path: &Path) -> Option<(i64, Vec<u8>)> {
    use std::io::Read as _;
    let metadata = std::fs::symlink_metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > 4096 {
        return None;
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT.0);
    }
    let file = options.open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() {
        return None;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return None;
        }
    }
    let modified = metadata.modified().ok()?;
    let mtime = i64::try_from(
        modified
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_millis(),
    )
    .ok()?;
    let mut bytes = Vec::new();
    file.take(4097).read_to_end(&mut bytes).ok()?;
    (bytes.len() <= 4096).then_some((mtime, bytes))
}

fn read_registration_file(path: &Path) -> Option<(i64, Registration)> {
    let (mtime, bytes) = read_observer_bytes(path)?;
    let reg = parse_registration(&bytes)?;
    if path.file_name()? != std::ffi::OsStr::new(&format!("{}.json", reg.pid)) {
        return None;
    }
    if reg.lease {
        let live = path.with_file_name(format!("{}.{}.live", reg.pid, reg.boot));
        if read_observer_bytes(&live)?.1 != bytes || read_observer_bytes(path)?.1 != bytes {
            return None;
        }
    }
    Some((mtime, reg))
}

fn registration_for_incarnation(home: &Path, window: &LockedWindow) -> Option<Registration> {
    let path = registration_dir_for(home).join(format!("{}.json", window.pid));
    let (mtime, reg) = read_registration_file(&path)?;
    verify_incarnation(mtime, window.started_at_ms).then_some(reg)
}

#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn windows_registration_current(home: &Path, window: &LockedWindow) -> bool {
    home.is_absolute()
        && registration_for_incarnation(home, window)
            .is_some_and(|reg| window.boot.as_deref() == Some(reg.boot.as_str()))
}

/// 生产进程事实（echo-challenge 写门的换代核对用）：pid → 启动毫秒；拿不到 =
/// `None`（进程已死，fail-closed）。与模块内私有 [`process_fact`] 同一实现。
pub fn production_process_fact(pid: u32) -> Option<i64> {
    process_fact(pid)
}

/// 旧登记是否应停止消费（纯函数）：pid 无存活进程（`process_fact` = None，插件与
/// TUI 共亡后的残迹）或文件早于当前进程代际（PID 复用前的旧残迹）→ 清理。
/// 仅用于内存失效，绝不删除共享登记。代际判定复用 [`verify_incarnation`]。
pub(crate) fn should_prune_registration(
    file_mtime_ms: i64,
    pid: u32,
    process_fact: &dyn Fn(u32) -> Option<i64>,
) -> bool {
    match process_fact(pid) {
        None => true,
        Some(started) => !verify_incarnation(file_mtime_ms, started),
    }
}

/// 生产采集入口（异步，约定 2s 一拍）：枚举登记目录 → 身份核验 → 回环读 /health +
/// /current → 吸收快照。**任何一步失败静默降级**（不写快照 / 退役内存事实），绝不
/// 影响扫描主链路。登记目录不存在 = 全机未装插件 = 全部未知（约束 8）。
pub async fn collect_once() {
    let Some(home) = observer_home() else {
        return;
    };
    collect_once_in(&home).await;
}

#[cfg(all(
    any(windows, target_os = "macos"),
    any(test, feature = "opencode-coordinator-tests")
))]
#[doc(hidden)]
pub async fn collect_once_in_for_tests(home: &Path) {
    collect_once_in(home).await;
}

#[cfg(test)]
pub(crate) fn window_scope_test_lock() -> std::sync::MutexGuard<'static, ()> {
    static SNAPSHOT_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    SNAPSHOT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(all(target_os = "macos", test))]
pub(crate) fn observation_for_pid_for_tests(pid: u32) -> Option<WindowObservation> {
    state_lock().observations.get(&pid).cloned()
}

#[cfg(all(target_os = "macos", test))]
pub(crate) fn expire_window_fixture(pid: u32) {
    let mut state = state_lock();
    if let Some(lost) = state.disconnected.get_mut(&pid) {
        lost.since -= DISCONNECTED_TTL;
    } else {
        state.observations.get_mut(&pid).unwrap().observed_at_ms -= OBSERVATION_FRESH_MS + 1;
    }
}

#[cfg(all(target_os = "macos", test))]
pub(crate) fn remove_observation_for_pid_for_tests(pid: u32) {
    let mut state = state_lock();
    state.forget(pid);
}

/// 旧夹具签名暂留用于交接。安全登记后端接入前不枚举目录、不访问端口。
#[cfg(all(windows, any(test, feature = "opencode-coordinator-tests")))]
pub async fn collect_once_with_process_for_tests(
    _home: &Path,
    _process: impl Fn(u32) -> Option<i64> + Send + Sync,
    _allow_observer: impl Fn(u32, u16) -> bool + Send + Sync,
) -> Result<(), &'static str> {
    Err("isolated observation requires a verified registration backend")
}

async fn collect_once_in(home: &Path) {
    collect_once_in_using(
        home,
        #[cfg(any(windows, target_os = "macos"))]
        terminal_candidate,
    )
    .await;
}

fn observer_identity(payload: &serde_json::Value, reg: &Registration) -> bool {
    payload.get("pid").and_then(|value| value.as_u64()) == Some(u64::from(reg.pid))
        && payload.get("boot").and_then(|value| value.as_str()) == Some(reg.boot.as_str())
}

#[cfg(any(windows, test))]
/// 旧插件仅沿用历史观察契约，不把旧数据说成已经读过新版 tty。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ObserverHost {
    LegacyVerified,
    TtyVerified,
}

#[cfg(any(windows, test))]
fn windows_host_from_current(
    reg: &Registration,
    current: &serde_json::Value,
) -> Option<ObserverHost> {
    if !observer_identity(current, reg) {
        return None;
    }
    match (reg.lease, current.get("lease"), current.get("tty")) {
        (false, None, None) => Some(ObserverHost::LegacyVerified),
        (true, Some(serde_json::Value::Bool(true)), Some(tty))
            if tty.get("stdin").and_then(|v| v.as_bool()) == Some(true)
                && tty.get("stdout").and_then(|v| v.as_bool()) == Some(true) =>
        {
            Some(ObserverHost::TtyVerified)
        }
        _ => None,
    }
}

/// Windows 的进程状态只证明进程在。宿主资格必须来自同一代、同 boot
/// 的已验收读数，且当前登记与 lease 仍在，不能从裸 FILETIME 合成。
#[cfg(any(windows, test))]
pub(crate) fn windows_observer_host(pid: u32, creation: u64) -> Option<ObserverHost> {
    let sample = state_lock().freeze(pid)?;
    if sample.observation.process_creation != Some(creation) {
        return None;
    }
    let validity = if windows_sample_fresh(&sample.observation) {
        SampleValidity::Current
    } else {
        SampleValidity::Disconnected
    };
    STATE
        .check_sample(&sample, validity)
        .then_some(if sample.registration().lease {
            ObserverHost::TtyVerified
        } else {
            ObserverHost::LegacyVerified
        })
}

#[cfg(any(windows, test))]
fn windows_sample_fresh(observation: &WindowObservation) -> bool {
    (0..=OBSERVATION_FRESH_MS).contains(
        &chrono::Utc::now()
            .timestamp_millis()
            .saturating_sub(observation.observed_at_ms),
    )
}

/// 共享 PID 路径没有原子条件删除。即使本轮已确认旧进程死亡，也只退休
/// 捕获的内存身份，永不按路径删除后继刚刚写下的登记或探针授权。
fn retire_registration(home: &Path, reg: &Registration, frozen: Option<&FrozenSample>) {
    if let Some(sample) =
        frozen.filter(|sample| sample.home() == home && sample.registration() == reg)
    {
        STATE.check_sample(sample, SampleValidity::Retired);
    }
}

async fn collect_once_in_using(
    home: &Path,
    #[cfg(any(windows, target_os = "macos"))] presence: impl Fn(u32, u64) -> TerminalPresence
        + Send
        + Sync,
) {
    collect_once_with_facts(
        home,
        #[cfg(any(windows, target_os = "macos"))]
        presence,
        process_fact,
    )
    .await;
}

async fn collect_once_with_facts(
    home: &Path,
    #[cfg(any(windows, target_os = "macos"))] presence: impl Fn(u32, u64) -> TerminalPresence
        + Send
        + Sync,
    process_start: impl Fn(u32) -> Option<i64> + Send + Sync,
) {
    #[cfg(any(windows, target_os = "macos"))]
    reconcile_observations(home, &presence);
    let dir = registration_dir_for(home);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return; // 未装插件 / 目录未建：静默降级为无观察
    };
    let client = http_client();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Some((mtime, reg)) = read_registration_file(&path) else {
            continue;
        };
        let inspected = state_lock().freeze(reg.pid);
        let lose_inspected = || {
            if let Some(sample) = inspected
                .as_ref()
                .filter(|s| s.home() == home && s.registration() == &reg)
            {
                STATE.check_sample(sample, SampleValidity::Disconnected);
            }
        };
        let start = process_start(reg.pid);
        if should_prune_registration(mtime, reg.pid, &|_| start) {
            #[cfg(any(windows, target_os = "macos"))]
            if start.is_none() && process_alive_state(reg.pid) != ProcessAliveState::Absent {
                lose_inspected();
                continue; // 权限或瞬时读取失败不能删除登记。
            }
            retire_registration(home, &reg, inspected.as_ref());
            continue;
        }
        let Some(started) = start else {
            continue;
        };
        #[cfg(any(windows, target_os = "macos"))]
        let Some(creation) = crate::services::opencode_native::process_creation(reg.pid) else {
            lose_inspected();
            continue;
        };
        #[cfg(any(windows, target_os = "macos"))]
        if presence(reg.pid, creation) != TerminalPresence::Live
            || !crate::services::opencode_native::process_creation_to_unix_ms(creation)
                .is_some_and(|ms| u64::try_from(mtime).is_ok_and(|mtime| mtime >= ms))
        {
            lose_inspected();
            continue;
        }
        let window = LockedWindow {
            pid: reg.pid,
            started_at_ms: started,
            boot: Some(reg.boot.clone()),
        };
        if registration_for_incarnation(home, &window).as_ref() != Some(&reg) {
            lose_inspected();
            continue;
        }
        // 身份主张登记（fix round 2，复审 M1 残余）：磁盘登记的 boot 每拍刷新；
        // 与缓存 boot 冲突 = 同 pid(+同启动时间) 换代登记（伪造/异常复用）→
        // **立即**失效旧缓存——即使本轮 HTTP 读失败，旧观察也不再被消费/保留。
        // 主张登记与冲突失效在同一把锁内完成（fix round 3：不留可拼视图的窗口）
        let before_http = {
            let mut state = state_lock();
            if !state.matches_sample(reg.pid, inspected.as_ref()) {
                continue;
            }
            let conflicted =
                boot_claim_conflicts_with_cached(state.observations.get(&reg.pid), &reg.boot);
            if conflicted
                || state
                    .source(reg.pid)
                    .is_some_and(|source| source.0 != home || source.1 != reg)
            {
                state.forget_display(reg.pid);
            }
            state.claims.insert(reg.pid, reg.boot.clone());
            state.freeze(reg.pid)
        };
        let health = fetch_json(client, reg.port, "/health").await;
        let current = if health
            .as_ref()
            .is_some_and(|value| observer_identity(value, &reg))
        {
            fetch_json(client, reg.port, "/current").await
        } else {
            None
        };
        let current_valid = match &current {
            // 旧版 macOS 插件的 /current 不带身份。只兼容双字段均缺席的旧形态，
            // 前后两次健康检查及同代登记均须一致，不能忽略显式冲突。
            #[cfg(target_os = "macos")]
            Some(value)
                if !reg.lease
                    && value.get("lease").is_none()
                    && value.get("pid").is_none()
                    && value.get("boot").is_none() =>
            {
                fetch_json(client, reg.port, "/health")
                    .await
                    .as_ref()
                    .is_some_and(|health| observer_identity(health, &reg))
            }
            #[cfg(windows)]
            Some(value) => windows_host_from_current(&reg, value).is_some(),
            #[cfg(not(windows))]
            Some(value) => {
                observer_identity(value, &reg)
                    && match value.get("lease") {
                        Some(marker) => reg.lease && marker == true,
                        None => !reg.lease,
                    }
            }
            None => false,
        };
        // 热重载不改变进程启动时间。即使 HTTP 超时也要复查同 PID、boot 和端口。
        let live_registration = registration_for_incarnation(home, &window);
        if live_registration.as_ref() != Some(&reg) || !current_valid {
            let mut state = state_lock();
            if state.claims.get(&reg.pid) == Some(&reg.boot)
                && state.matches_sample(reg.pid, before_http.as_ref())
            {
                match live_registration {
                    Some(claim) if claim != reg => {
                        state.forget_display(reg.pid);
                        state.claims.insert(reg.pid, claim.boot);
                    }
                    _ => state.disconnect(reg.pid),
                }
            }
            continue;
        }
        let (Some(health), Some(current)) = (health, current) else {
            continue;
        };
        let final_start = process_start(reg.pid);
        #[cfg(any(windows, target_os = "macos"))]
        let final_presence = presence(reg.pid, creation);
        #[cfg(any(windows, target_os = "macos"))]
        let retired = final_presence == TerminalPresence::Closed;
        #[cfg(not(any(windows, target_os = "macos")))]
        let retired = false;
        #[cfg(any(windows, target_os = "macos"))]
        let unknown = final_presence == TerminalPresence::Unknown;
        #[cfg(not(any(windows, target_os = "macos")))]
        let unknown = false;
        let now = chrono::Utc::now().timestamp_millis();
        let mut state = state_lock();
        if state.claims.get(&reg.pid) != Some(&reg.boot)
            || !state.matches_sample(reg.pid, before_http.as_ref())
        {
            continue;
        }
        if retired || final_start.is_some_and(|current| current != started) {
            state.forget(reg.pid);
            continue;
        }
        if unknown || final_start.is_none() {
            state.disconnect(reg.pid);
            continue;
        }
        #[cfg(any(windows, target_os = "macos"))]
        {
            if let Some(root) = current
                .get("installRoot")
                .and_then(|value| value.as_str())
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
            {
                state.loaded_observers.insert(
                    reg.pid,
                    LoadedObserver {
                        observed_at_ms: now,
                        root,
                        loaded_id: current
                            .get("loadedId")
                            .and_then(|value| value.as_str())
                            .filter(|id| {
                                id.len() == 64
                                    && id
                                        .bytes()
                                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                            })
                            .map(str::to_owned),
                    },
                );
            } else {
                state.loaded_observers.remove(&reg.pid);
            }
        }
        #[cfg(any(windows, target_os = "macos"))]
        let accepted = absorb_observation_with_creation(
            &mut state.observations,
            &reg,
            started,
            &health,
            &current,
            now,
            creation,
        );
        #[cfg(not(any(windows, target_os = "macos")))]
        let accepted = absorb_observation(
            &mut state.observations,
            &reg,
            started,
            &health,
            &current,
            now,
        );
        if accepted {
            #[cfg(target_os = "macos")]
            {
                let next = &state.observations[&reg.pid];
                let previous = before_http.as_ref().map(|sample| &sample.observation);
                if previous.is_none_or(|old| {
                    old.route != next.route
                        || old.boot_id != next.boot_id
                        || old.process_creation != next.process_creation
                        || now.saturating_sub(old.observed_at_ms) > OBSERVATION_FRESH_MS
                }) {
                    let route = next.route.clone();
                    if let Some(old) = previous {
                        state.membership.changed(&old.route);
                    }
                    state.membership.changed(&route);
                }
            }
            state.unresolved.remove(&reg.pid);
            state.disconnected.remove(&reg.pid);
            state
                .registrations
                .insert(reg.pid, (home.to_path_buf(), reg).into());
        } else {
            state.disconnect(reg.pid);
        }
    }
}

/// 后台采集循环（lib.rs setup 调用）：每 [`COLLECT_CADENCE_MS`] 一拍。
/// 失败静默（collect_once 内部已降级），循环本身永不退出。
pub fn spawn_runtime() {
    tauri::async_runtime::spawn(async move {
        loop {
            collect_once().await;
            tokio::time::sleep(Duration::from_millis(COLLECT_CADENCE_MS)).await;
        }
    });
}

/// 共享 HTTP 客户端（禁重定向 + 关代理 + 超时；与 opencode_native/client.rs 同一加固口径：
/// 回环端点遇 302 一律失败而不是跟出去）。
fn http_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_millis(500))
            .timeout(FETCH_TIMEOUT)
            .no_proxy()
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    })
}

/// 单端点 JSON 读数（生产 fetch 缝；测试用 mock TCP 服务覆盖）。
async fn fetch_json(client: &reqwest::Client, port: u16, path: &str) -> Option<serde_json::Value> {
    let url = format!("http://127.0.0.1:{port}{path}");
    let response = client.get(url).send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    read_json_body_capped(response).await
}

/// 响应体读取：先看声明长度，再按累计字节停下（分块/EOF 定界响应也能在上限处
/// 中止，M1）——预算检查必须发生在**读取过程中**，不得把整个响应体读完再检查，
/// 否则「无 Content-Length 的超大响应」会把观察循环拖满 FETCH_TIMEOUT。
/// （与 opencode_native/client.rs::read_body_capped 同一加固口径。）
async fn read_json_body_capped(mut response: reqwest::Response) -> Option<serde_json::Value> {
    if response
        .content_length()
        .is_some_and(|length| length > MAX_BODY_BYTES as u64)
    {
        return None;
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if body.len() + chunk.len() > MAX_BODY_BYTES {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).ok()
}

/// 生产进程事实：pid 的启动时刻（epoch 毫秒；拿不到 = 进程已死，fail-closed）。
/// 与 services::opencode_native::projection::production_process_fact 同款实现
///（sysinfo 启动秒 × 1000；0/负值拒绝）。
pub(crate) fn process_fact(pid: u32) -> Option<i64> {
    let pid = sysinfo::Pid::from_u32(pid);
    let mut system = sysinfo::System::new();
    system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
    let process = system.process(pid)?;
    let started_secs = i64::try_from(process.start_time()).ok()?;
    if started_secs <= 0 {
        return None;
    }
    started_secs.checked_mul(1000)
}

/// TUI 侧只读插件资产（装载形态 `<OpenCode 配置目录>/plugins/tuvis-route-observer/tui.mjs`，
/// v2.4.1 loader 枚举 `plugin/` 与 `plugins/`、不改 config）。只读路由 + 自述端点登记，
/// 与本模块的登记读取/身份核验共用同一文件契约。
///
/// 当前仅测试消费（契约锁测试看守两端漂移）：生产安装入口（写插件目录 / 注册 / 卸载）
/// 属 R4 安装 UI 范围（附件约束 7「剩余限制」），接线时移除 cfg(test) 改为安装写入源。
#[cfg(test)]
pub(crate) const TUI_PLUGIN_ASSET: &str = include_str!("opencode_tui_route.mjs");

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const PID: u32 = 56019;
    const BOOT: &str = "0f6e2c1e-3a44-4c8b-9a10-5e2f1d3b7a90";
    const PORT: u16 = 51401;
    const STARTED_AT_MS: i64 = 1_700_000_000_000;
    /// Windows 夹具冻结的进程创建时刻（只用于测试观察结构，不写生产路径）。
    const PROCESS_CREATION_FIXTURE: u64 = 133_000_000_000_000_000;

    #[cfg(target_os = "macos")]
    #[test]
    fn r3_shared_session_fix1_delayed_native_scope_cannot_undo_loss() {
        let store = ObservationStore::default();
        let initial = store.membership_revision("sid");
        assert_eq!(
            store.record_native_scope("sid", initial, "proof".into()),
            Some(initial)
        );
        let lost = store
            .record_native_scope("sid", initial, String::new())
            .unwrap();
        assert_ne!(lost, initial);
        assert_eq!(
            store.record_native_scope("sid", initial, "proof".into()),
            None
        );
        assert_eq!(store.membership_revision("sid"), lost);
        let restored = store
            .record_native_scope("sid", lost, "proof".into())
            .unwrap();
        assert_ne!(restored, initial);
        assert_ne!(restored, lost);
        assert_eq!(
            store.record_native_scope("sid", restored, "proof".into()),
            Some(restored)
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn r3_shared_session_store_lifetime_and_history_are_part_of_revision() {
        let store = std::sync::Arc::new(ObservationStore::default());
        let other_handle = store.clone();
        let opened = ResolvedObservation::Opened {
            session_id: "sid".into(),
            directory: None,
        };
        store.lock().membership.changed(&opened);
        let original = store.membership_revision("sid");
        assert_eq!(other_handle.membership_revision("sid"), original);
        let restarted = ObservationStore::default();
        restarted.lock().membership.changed(&opened);
        assert_ne!(restarted.membership_revision("sid"), original);
        let mut state = store.lock();
        state.membership.changed(&ResolvedObservation::Opened {
            session_id: "other".into(),
            directory: None,
        });
        assert_eq!(state.membership.current("sid"), original);
        for i in 0..4096 {
            state.membership.changed(&ResolvedObservation::Opened {
                session_id: format!("other-{i}"),
                directory: None,
            });
        }
        assert!(state.membership.by_session.len() <= 4096);
        assert_ne!(state.membership.current("sid"), original);
    }

    fn absorb_test_observation(
        snapshot: &mut HashMap<u32, WindowObservation>,
        reg: &Registration,
        started_at_ms: i64,
        health: &serde_json::Value,
        current: &serde_json::Value,
        now_ms: i64,
    ) -> bool {
        absorb_observation_inner(
            snapshot,
            reg,
            started_at_ms,
            health,
            current,
            now_ms,
            #[cfg(any(windows, target_os = "macos"))]
            PROCESS_CREATION_FIXTURE,
        )
    }

    fn registration_bytes() -> Vec<u8> {
        json!({ "pid": PID, "boot": BOOT, "port": PORT, "at": STARTED_AT_MS + 5_000 })
            .to_string()
            .into_bytes()
    }

    fn registration() -> Registration {
        parse_registration(&registration_bytes()).expect("合法登记必须可解析")
    }

    fn health_ok() -> serde_json::Value {
        json!({ "boot": BOOT, "pid": PID })
    }

    fn current_home() -> serde_json::Value {
        json!({ "route": { "type": "home" }, "at": 1 })
    }

    fn current_session(sid: &str) -> serde_json::Value {
        json!({ "route": { "type": "session", "sessionID": sid }, "at": 2 })
    }

    fn stored(pid: u32, observed_at_ms: i64, route: ResolvedObservation) -> WindowObservation {
        WindowObservation {
            pid,
            boot_id: BOOT.to_string(),
            started_at_ms: STARTED_AT_MS,
            observed_at_ms,
            #[cfg(any(test, windows, target_os = "macos"))]
            process_creation: Some(PROCESS_CREATION_FIXTURE),
            route,
        }
    }

    /// 旧 HTTP 读数返回前 PID 在同一 sysinfo 秒内复用，不能将新 FILETIME
    /// 拼到旧路由上。PID 为虚构值，创建时间全部由测试夹具提供。
    #[cfg(windows)]
    #[test]
    fn windows_inflight_old_reading_must_not_acquire_reused_pid_creation() {
        use crate::services::opencode_native::set_process_creation_for_tests;

        const SYNTHETIC_PID: u32 = 0xffff_ffe5;
        let old_creation = PROCESS_CREATION_FIXTURE;
        let new_creation = old_creation + 1;
        let reg = Registration {
            pid: SYNTHETIC_PID,
            boot: BOOT.to_owned(),
            port: PORT,
            lease: false,
        };
        let health = json!({ "boot": BOOT, "pid": SYNTHETIC_PID });
        let current = current_session("ses_old_inflight");
        let mut snapshot = HashMap::new();

        set_process_creation_for_tests(SYNTHETIC_PID, old_creation);
        // 模拟 /health 与 /current 在旧代际发出，新代际在响应验收前出现。
        set_process_creation_for_tests(SYNTHETIC_PID, new_creation);
        let accepted = absorb_observation_with_creation(
            &mut snapshot,
            &reg,
            STARTED_AT_MS,
            &health,
            &current,
            STARTED_AT_MS + 1,
            old_creation,
        );
        assert!(
            !accepted && !snapshot.contains_key(&SYNTHETIC_PID),
            "旧路由不得与新 FILETIME 组成窗口证据：{:?}",
            snapshot.get(&SYNTHETIC_PID)
        );
    }

    // ==== RED-2 断言（GREEN 实现后转绿）====

    /// /current 路由解析三态：home → Home；session → Opened；plugin 型/缺 route/空
    /// sessionID → Unknown（未知形状不猜，R0b §9.6 边界 3）
    #[test]
    fn parse_current_routes_home_session_and_unknown_shapes() {
        assert_eq!(parse_current(&current_home()), ResolvedObservation::Home);
        assert_eq!(
            parse_current(&current_session("ses_abc")),
            ResolvedObservation::Opened {
                session_id: "ses_abc".to_string(),
                directory: None
            }
        );
        // session 带 directory（若上游未来携带）→ 原样携带，仍是 Opened
        assert_eq!(
            parse_current(&json!({
                "route": {"type": "session", "sessionID": "ses_d", "directory": "/w"},
                "at": 3
            })),
            ResolvedObservation::Opened {
                session_id: "ses_d".to_string(),
                directory: Some("/w".to_string())
            }
        );
        for shape in [
            json!({ "route": { "type": "plugin", "id": "x" }, "at": 4 }),
            json!({ "route": null, "at": 5 }),
            json!({ "at": 6 }),
            json!({ "route": { "type": "session" }, "at": 7 }),
            json!({ "route": { "type": "session", "sessionID": "  " }, "at": 8 }),
        ] {
            assert_eq!(
                parse_current(&shape),
                ResolvedObservation::Unknown,
                "未知形状必须保守降级：{shape}"
            );
        }
    }

    /// 登记解析：合法形态通过；缺字段 / pid=0 / 空 boot / 非法 JSON / 越界端口全拒
    #[test]
    fn parse_registration_validates_fields_and_rejects_garbage() {
        let reg = registration();
        assert_eq!(reg.pid, PID);
        assert_eq!(reg.boot, BOOT);
        assert_eq!(reg.port, PORT);
        for bad in [
            json!({ "pid": PID, "boot": BOOT }).to_string(), // 缺 port
            json!({ "pid": 0, "boot": BOOT, "port": PORT }).to_string(), // pid=0
            json!({ "pid": PID, "boot": "  ", "port": PORT }).to_string(), // 空 boot
            json!({ "pid": PID, "port": PORT }).to_string(), // 缺 boot
            json!({ "boot": BOOT, "port": PORT }).to_string(), // 缺 pid
            json!({ "pid": PID, "boot": BOOT, "port": 70000 }).to_string(), // 越界端口
            "not json".to_string(),
        ] {
            assert!(
                parse_registration(bad.as_bytes()).is_none(),
                "非法登记必须拒绝：{bad}"
            );
        }
    }

    /// 身份链（约束 1）：登记文件 mtime 早于进程启动 = 上一代际残迹（PID 复用）→ 拒绝；
    /// 同代际（mtime ≥ 启动时刻）→ 通过
    #[test]
    fn verify_incarnation_rejects_stale_registration_pid_reuse() {
        assert!(
            !verify_incarnation(STARTED_AT_MS - 1, STARTED_AT_MS),
            "文件早于进程启动 = 旧代际残迹，不得复活"
        );
        assert!(verify_incarnation(STARTED_AT_MS, STARTED_AT_MS));
        assert!(verify_incarnation(STARTED_AT_MS + 5_000, STARTED_AT_MS));
    }

    /// 吸收核验（约束 1/2）：/health 的 boot 与 pid 必须与登记逐字一致——同用户进程
    /// 抢占端口（冒名）时拿不到 boot UUID，必须拒绝且不写快照
    #[test]
    fn absorb_rejects_boot_or_pid_mismatch() {
        let mut snapshot = HashMap::new();
        let reg = registration();
        let squatter_health = json!({ "boot": "other-boot", "pid": PID });
        assert!(!absorb_test_observation(
            &mut snapshot,
            &reg,
            STARTED_AT_MS,
            &squatter_health,
            &current_session("ses_a"),
            1_000
        ));
        let wrong_pid_health = json!({ "boot": BOOT, "pid": 999 });
        assert!(!absorb_test_observation(
            &mut snapshot,
            &reg,
            STARTED_AT_MS,
            &wrong_pid_health,
            &current_session("ses_a"),
            1_000
        ));
        assert!(snapshot.is_empty(), "身份不符不得写快照");
    }

    /// 吸收正例：session / home 都写快照（home 也是权威读数——「无会话」必须能上板）
    #[test]
    fn absorb_writes_fresh_observation_for_opened_and_home() {
        let mut snapshot = HashMap::new();
        let reg = registration();
        assert!(absorb_test_observation(
            &mut snapshot,
            &reg,
            STARTED_AT_MS,
            &health_ok(),
            &current_session("ses_a"),
            1_000
        ));
        assert_eq!(
            snapshot.get(&PID).map(|o| o.route.clone()),
            Some(ResolvedObservation::Opened {
                session_id: "ses_a".to_string(),
                directory: None
            })
        );
        let written = snapshot.get(&PID).unwrap();
        assert_eq!(written.boot_id, BOOT);
        assert_eq!(written.started_at_ms, STARTED_AT_MS);
        assert_eq!(written.observed_at_ms, 1_000);
        assert_eq!(written.pid, PID);

        // 随后读到 home：覆盖为 Home（权威「无」）
        assert!(absorb_test_observation(
            &mut snapshot,
            &reg,
            STARTED_AT_MS,
            &health_ok(),
            &current_home(),
            2_000
        ));
        assert_eq!(
            snapshot.get(&PID).map(|o| o.route.clone()),
            Some(ResolvedObservation::Home)
        );
    }

    /// 路由形状漂移（Unknown）：不改写快照——保留旧观察直到新鲜度降级（约束 3 不清卡）
    #[test]
    fn absorb_unknown_route_keeps_previous_observation() {
        let mut snapshot = HashMap::new();
        snapshot.insert(PID, stored(PID, 1_000, ResolvedObservation::Home));
        let reg = registration();
        assert!(!absorb_test_observation(
            &mut snapshot,
            &reg,
            STARTED_AT_MS,
            &health_ok(),
            &json!({ "route": { "type": "plugin", "id": "x" }, "at": 9 }),
            2_000
        ));
        assert_eq!(
            snapshot.get(&PID).map(|o| o.observed_at_ms),
            Some(1_000),
            "未知形状不得覆盖既有观察"
        );
    }

    /// 新鲜确认态（约束 4 的「确认」面）：阈值内原样透传（边界 = 仍新鲜）；
    /// 无缓存 = Unknown
    #[test]
    fn resolve_passes_fresh_route_within_threshold() {
        let fresh_opened = stored(PID, 10_000, opened_a());
        assert_eq!(
            resolve_with(
                Some(&fresh_opened),
                10_000 + OBSERVATION_FRESH_MS,
                Some(STARTED_AT_MS),
                None
            ),
            opened_a(),
            "阈值边界（=）仍算新鲜确认"
        );
        let fresh_home = stored(PID, 10_000, ResolvedObservation::Home);
        assert_eq!(
            resolve_with(Some(&fresh_home), 11_000, Some(STARTED_AT_MS), None),
            ResolvedObservation::Home,
            "新鲜 Home 权威透传"
        );
        assert_eq!(
            resolve_with(None, 0, Some(STARTED_AT_MS), None),
            ResolvedObservation::Unknown,
            "无缓存 = 未知"
        );
    }

    /// 复审 M1 主判据：同 PID、新启动时间（进程换代）、旧缓存仍在有效期内
    /// → 不得沿用旧卡（Unknown）；进程退出同理；只有同代际才透传确认态
    #[test]
    fn same_pid_new_generation_does_not_inherit_cached_observation() {
        let fresh = stored(PID, 10_000, opened_a()); // observed 10s，缓存新鲜
        let now = 10_000 + 1_000;
        assert_eq!(
            resolve_with(Some(&fresh), now, Some(STARTED_AT_MS + 60_000), None),
            ResolvedObservation::Unknown,
            "同 PID 新启动时间（换代）→ 旧观察作废，即使仍在新鲜期内"
        );
        assert_eq!(
            resolve_with(Some(&fresh), now, None, None),
            ResolvedObservation::Unknown,
            "进程已退 → 观察作废（确认的退出移除卡）"
        );
        assert_eq!(
            resolve_with(Some(&fresh), now, Some(STARTED_AT_MS), None),
            opened_a(),
            "同代际 → 新鲜确认态照常透传"
        );
    }

    /// 复审 M2 主判据：过期（持续读失败超阈值）时保留**最后确认状态**——
    /// 确认过的 Opened 以 Retained 保留卡（读失败不宣告关闭）；
    /// 确认过的 Home / 从未有观察 → Unknown（保守维持无卡，不冒充权威 home-now）
    #[test]
    fn stale_confirmed_opened_is_retained_but_home_and_missing_are_not() {
        let confirmed_opened = stored(PID, 10_000, opened_a());
        let stale_now = 10_000 + OBSERVATION_FRESH_MS + 1;
        assert_eq!(
            resolve_with(
                Some(&confirmed_opened),
                stale_now,
                Some(STARTED_AT_MS),
                None
            ),
            ResolvedObservation::Retained {
                session_id: "ses_a".to_string(),
                directory: None
            },
            "持续读失败超阈值：确认过的 Opened 保留卡，不得当作已关闭"
        );
        let confirmed_home = stored(PID, 10_000, ResolvedObservation::Home);
        assert_eq!(
            resolve_with(Some(&confirmed_home), stale_now, Some(STARTED_AT_MS), None),
            ResolvedObservation::Unknown,
            "过期 + 最后确认 Home：保守维持无卡（不是权威 home-now）"
        );
        assert_eq!(
            resolve_with(
                Some(&confirmed_home),
                stale_now,
                Some(STARTED_AT_MS + 60_000),
                None
            ),
            ResolvedObservation::Unknown,
            "过期 + 换代：双重作废"
        );
    }

    /// 复审 M2 发布行为：恢复读数回到确认状态——保留态之后一次成功读数立即接管
    ///（成功 Home → 无卡；成功 Opened(B) → 确认 B）
    #[test]
    fn recovery_returns_to_confirmed_state_after_retention() {
        let mut snapshot = HashMap::new();
        snapshot.insert(PID, stored(PID, 10_000, opened_a()));
        let stale_now = 10_000 + OBSERVATION_FRESH_MS + 1;
        assert_eq!(
            resolve_with(snapshot.get(&PID), stale_now, Some(STARTED_AT_MS), None),
            ResolvedObservation::Retained {
                session_id: "ses_a".to_string(),
                directory: None
            }
        );
        // 恢复：确认 Home → 卡移除
        assert!(absorb_test_observation(
            &mut snapshot,
            &registration(),
            STARTED_AT_MS,
            &health_ok(),
            &current_home(),
            stale_now + 2_000
        ));
        assert_eq!(
            resolve_with(
                snapshot.get(&PID),
                stale_now + 2_000,
                Some(STARTED_AT_MS),
                None
            ),
            ResolvedObservation::Home,
            "恢复读数 → 回到确认态（Home 权威移除卡）"
        );
        // 再恢复：确认 Opened(B) → 确认 B
        assert!(absorb_test_observation(
            &mut snapshot,
            &registration(),
            STARTED_AT_MS,
            &health_ok(),
            &current_session("ses_b"),
            stale_now + 4_000
        ));
        assert_eq!(
            resolve_with(
                snapshot.get(&PID),
                stale_now + 4_000,
                Some(STARTED_AT_MS),
                None
            ),
            ResolvedObservation::Opened {
                session_id: "ses_b".to_string(),
                directory: None
            },
            "恢复读数 → 回到确认态（确认 B）"
        );
    }

    /// 迟到写回闸（复审 M1）：采集锚定的启动时刻必须与当前进程实例逐字一致；
    /// 进程退出（None）或换代（新启动时间）→ 迟到结果不得写回
    #[test]
    fn generation_matches_guards_late_write_back() {
        assert!(generation_matches(STARTED_AT_MS, Some(STARTED_AT_MS)));
        assert!(
            !generation_matches(STARTED_AT_MS, Some(STARTED_AT_MS + 60_000)),
            "同 PID 新进程 = 换代，迟到结果不得写回"
        );
        assert!(!generation_matches(STARTED_AT_MS, None), "进程已退不得写回");
    }

    /// 缓存失效（复审 M1）：窗口死亡 / 换代 / 迟到写回被拒时移除缓存条目
    #[test]
    fn invalidate_removes_cached_observation() {
        let _guard = global_state_guard();
        set_snapshot_for_test(vec![stored(PID, 1_000, opened_a())]);
        assert!(
            state_lock().observations.contains_key(&PID),
            "前置：缓存在场"
        );
        invalidate(PID);
        assert!(
            !state_lock().observations.contains_key(&PID),
            "失效后缓存条目必须移除"
        );
        set_snapshot_for_test(Vec::new());
    }

    fn opened_a() -> ResolvedObservation {
        ResolvedObservation::Opened {
            session_id: "ses_a".to_string(),
            directory: None,
        }
    }

    /// 解析消费缝（进程事实注入）：按进程 pid 对位出观察；缓存缺失的进程 = Unknown
    #[test]
    fn resolved_for_processes_maps_pid_and_defaults_unknown() {
        let now = 10_000 + 1_000;
        let procs = [
            AgentProcess {
                pid: 11,
                cpu_usage: 0.0,
                cwd: None,
                exe: None,
                form: crate::session::ProcessForm::Cli,
            },
            AgentProcess {
                pid: 22,
                cpu_usage: 0.0,
                cwd: None,
                exe: None,
                form: crate::session::ProcessForm::Cli,
            },
        ];
        let fact = |pid: u32| (pid == 11).then_some(STARTED_AT_MS);
        let view = ObservationView {
            unstable: false,
            disconnected: HashMap::new(),
            unresolved: HashMap::new(),
            observations: HashMap::from([(11u32, stored(11, 10_000, opened_a()))]),
            claims: HashMap::from([(11u32, BOOT.to_string())]),
        };
        let resolved = resolved_for_processes_with(&procs, &fact, &view, now);
        assert_eq!(resolved.len(), 2);
        assert_eq!(resolved[0].0, 11);
        assert_eq!(resolved[0].1, opened_a(), "同代际且新鲜 → 确认态");
        assert_eq!(resolved[1].0, 22);
        assert_eq!(resolved[1].1, ResolvedObservation::Unknown, "无缓存 = 未知");
    }

    #[cfg(windows)]
    #[test]
    fn windows_scan_rejects_same_second_reused_pid_filetime() {
        const PID: u32 = 0xffff_ffd1;
        let process = AgentProcess {
            pid: PID,
            cpu_usage: 0.0,
            cwd: None,
            exe: None,
            form: crate::session::ProcessForm::Cli,
        };
        let view = ObservationView {
            unstable: false,
            disconnected: HashMap::new(),
            unresolved: HashMap::new(),
            observations: HashMap::from([(PID, stored(PID, 10_000, opened_a()))]),
            claims: HashMap::from([(PID, BOOT.to_string())]),
        };
        crate::services::opencode_native::set_process_creation_for_tests(
            PID,
            PROCESS_CREATION_FIXTURE + 1,
        );
        let result =
            resolved_for_processes_with(&[process], &|_| Some(STARTED_AT_MS), &view, 11_000);
        assert_eq!(
            result[0].1,
            ResolvedObservation::Unknown,
            "同秒复用不得沿用旧 SID"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_scan_rejects_missing_observation_filetime() {
        const PID: u32 = 0xffff_ffd2;
        let process = AgentProcess {
            pid: PID,
            cpu_usage: 0.0,
            cwd: None,
            exe: None,
            form: crate::session::ProcessForm::Cli,
        };
        let mut observation = stored(PID, 10_000, opened_a());
        observation.process_creation = None;
        let view = ObservationView {
            unstable: false,
            disconnected: HashMap::new(),
            unresolved: HashMap::new(),
            observations: HashMap::from([(PID, observation)]),
            claims: HashMap::from([(PID, BOOT.to_string())]),
        };
        crate::services::opencode_native::set_process_creation_for_tests(
            PID,
            PROCESS_CREATION_FIXTURE,
        );
        let result =
            resolved_for_processes_with(&[process], &|_| Some(STARTED_AT_MS), &view, 11_000);
        assert_eq!(
            result[0].1,
            ResolvedObservation::Unknown,
            "缺失观察 FILETIME 不得推断"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_scan_accepts_matching_filetime() {
        const PID: u32 = 0xffff_ffd3;
        let process = AgentProcess {
            pid: PID,
            cpu_usage: 0.0,
            cwd: None,
            exe: None,
            form: crate::session::ProcessForm::Cli,
        };
        let view = ObservationView {
            unstable: false,
            disconnected: HashMap::new(),
            unresolved: HashMap::new(),
            observations: HashMap::from([(PID, stored(PID, 10_000, opened_a()))]),
            claims: HashMap::from([(PID, BOOT.to_string())]),
        };
        crate::services::opencode_native::set_process_creation_for_tests(
            PID,
            PROCESS_CREATION_FIXTURE,
        );
        let result =
            resolved_for_processes_with(&[process], &|_| Some(STARTED_AT_MS), &view, 11_000);
        assert_eq!(result[0].1, opened_a());
    }

    /// 消费链端到端（复审 M1）：同 PID 换代 / 进程死亡在**发布口径**直接 Unknown，
    /// 即使缓存仍在新鲜期内——登记 mtime 纯函数之外，缓存消费链也要有守卫
    #[test]
    fn resolved_for_processes_rejects_generation_mismatch_and_dead_process() {
        let now = 10_000 + 1_000;
        let procs = [AgentProcess {
            pid: 11,
            cpu_usage: 0.0,
            cwd: None,
            exe: None,
            form: crate::session::ProcessForm::Cli,
        }];
        let view = ObservationView {
            unstable: false,
            disconnected: HashMap::new(),
            unresolved: HashMap::new(),
            observations: HashMap::from([(11u32, stored(11, 10_000, opened_a()))]),
            claims: HashMap::from([(11u32, BOOT.to_string())]),
        };
        // 同 PID、新启动时间（旧缓存仍在有效期内）
        let recycled = |pid: u32| (pid == 11).then_some(STARTED_AT_MS + 60_000);
        let resolved = resolved_for_processes_with(&procs, &recycled, &view, now);
        assert_eq!(
            resolved[0].1,
            ResolvedObservation::Unknown,
            "PID 复用 + 新鲜期内旧缓存 → 不得沿用旧卡"
        );
        // 进程死亡
        let dead = |_pid: u32| None;
        let resolved = resolved_for_processes_with(&procs, &dead, &view, now);
        assert_eq!(
            resolved[0].1,
            ResolvedObservation::Unknown,
            "进程死亡 → 观察作废（确认的退出移除卡）"
        );
    }

    /// 登记残迹清理判据：pid 死（process_fact=None）→ 清；文件早于进程启动（PID 复用）
    /// → 清；活进程的新鲜登记 → 保留
    #[test]
    fn should_prune_registration_rules() {
        let fact = |pid: u32| (pid == PID).then_some(STARTED_AT_MS);
        assert!(
            should_prune_registration(STARTED_AT_MS, 42, &fact),
            "pid 已死 → 清"
        );
        assert!(
            should_prune_registration(STARTED_AT_MS - 1, PID, &fact),
            "早于当前代际的残迹 → 清"
        );
        assert!(
            !should_prune_registration(STARTED_AT_MS + 1_000, PID, &fact),
            "活进程的新鲜登记 → 保留"
        );
    }

    // ==== Fix round 2（复审 M1 残余：boot 轴进入消费与写回）====

    /// 复审 M1 残余主判据（复审指定场景）：同 PID、**同启动时间**、登记 boot 换代
    /// （伪造/异常复用）→ 旧观察不得被消费，也不得进入保留态（不无限 Retained）；
    /// 主张一致或主张缺失时语义不变
    #[test]
    fn same_started_time_different_boot_claim_stops_consumption_and_retention() {
        let confirmed = stored(PID, 10_000, opened_a()); // boot = BOOT，缓存新鲜
        let now_fresh = 11_000;
        let stale_now = 10_000 + OBSERVATION_FRESH_MS + 1;
        // 新鲜期内：boot 主张换代 → 拒绝消费
        assert_eq!(
            resolve_with(
                Some(&confirmed),
                now_fresh,
                Some(STARTED_AT_MS),
                Some("forged-boot")
            ),
            ResolvedObservation::Unknown,
            "同 pid 同启动时间、boot 换代 → 不得沿用旧观察（三元组不全等）"
        );
        // 过期 + boot 换代 → 不得 Retained（不无限保留）
        assert_eq!(
            resolve_with(
                Some(&confirmed),
                stale_now,
                Some(STARTED_AT_MS),
                Some("forged-boot")
            ),
            ResolvedObservation::Unknown,
            "boot 换代后过期不得进入保留态"
        );
        // 主张一致 → 原有语义不变（新鲜确认 / 过期保留）
        assert_eq!(
            resolve_with(Some(&confirmed), now_fresh, Some(STARTED_AT_MS), Some(BOOT)),
            opened_a(),
            "主张一致 → 确认态照常"
        );
        assert_eq!(
            resolve_with(Some(&confirmed), stale_now, Some(STARTED_AT_MS), Some(BOOT)),
            ResolvedObservation::Retained {
                session_id: "ses_a".to_string(),
                directory: None
            },
            "主张一致 → 过期保留态照常"
        );
        // 主张缺失（登记被删/未采集到）→ 不启用 boot 轴，退回 started_at 守卫语义
        assert_eq!(
            resolve_with(Some(&confirmed), now_fresh, Some(STARTED_AT_MS), None),
            opened_a(),
            "主张缺失 → boot 轴不启用"
        );
    }

    /// boot 冲突判据（纯函数）：有缓存且 boot 不等 → 冲突；主张一致 / 无缓存 → 不冲突
    #[test]
    fn boot_claim_conflicts_with_cached_rules() {
        let cached = stored(PID, 1_000, opened_a());
        assert!(
            boot_claim_conflicts_with_cached(Some(&cached), "forged-boot"),
            "boot 不同 → 冲突"
        );
        assert!(
            !boot_claim_conflicts_with_cached(Some(&cached), BOOT),
            "boot 相同 → 不冲突"
        );
        assert!(
            !boot_claim_conflicts_with_cached(None, "whatever"),
            "无缓存 → 无从冲突（消费侧本来就 Unknown）"
        );
    }

    /// 复审指定流程：同 pid(+启动时间) 新 boot 登记出现 → 采集层立即失效旧缓存；
    /// 随后新读数失败（无 absorb）→ 无缓存可消费：不消费旧观察、不无限 Retained
    #[test]
    fn boot_claim_change_invalidates_cache_and_no_infinite_retention() {
        let _guard = global_state_guard();
        set_snapshot_for_test(vec![stored(PID, 1_000, opened_a())]); // 旧 boot = BOOT
                                                                     // 采集层换代处置（与 collect_once 同款单锁复合）：主张登记 + 冲突判定 + 失效
        {
            let mut state = state_lock();
            let conflicted =
                boot_claim_conflicts_with_cached(state.observations.get(&PID), "forged-boot");
            assert!(conflicted, "前置：缓存 boot 与磁盘主张冲突");
            state.claims.insert(PID, "forged-boot".to_string());
            state.observations.remove(&PID);
        }
        assert!(
            !state_lock().observations.contains_key(&PID),
            "换代后旧缓存必须移除"
        );
        // 新读数失败（本测试不做 absorb）→ 消费侧无缓存：Unknown（不是 Retained）
        let stale_now = 1_000 + OBSERVATION_FRESH_MS + 1;
        let resolved = resolve_with(
            state_lock().observations.get(&PID),
            stale_now,
            Some(STARTED_AT_MS),
            Some("forged-boot"),
        );
        assert_eq!(
            resolved,
            ResolvedObservation::Unknown,
            "换代失效 + 新读数失败 → 不消费旧观察、不无限 Retained"
        );
        // 登记清理路径同步删除身份主张
        state_lock().claims.remove(&PID);
        assert!(
            !state_lock().claims.contains_key(&PID),
            "登记清理路径必须同步删除身份主张"
        );
        set_snapshot_for_test(Vec::new());
    }

    /// 发布口径全链（复审 M1 残余）：消费与写回两侧核对完整身份三元组——
    /// pid（键位）+ started_at（活进程）+ boot（磁盘登记主张）任一不符 → Unknown
    #[test]
    fn resolved_for_processes_checks_full_identity_triple() {
        let now = 10_000 + 1_000;
        let procs = [AgentProcess {
            pid: 11,
            cpu_usage: 0.0,
            cwd: None,
            exe: None,
            form: crate::session::ProcessForm::Cli,
        }];
        let same_started = |pid: u32| (pid == 11).then_some(STARTED_AT_MS);
        let obs_a = HashMap::from([(11u32, stored(11, 10_000, opened_a()))]); // boot = BOOT
                                                                              // boot 轴冲突（同 pid 同启动时间、主张换代）
        let view = ObservationView {
            unstable: false,
            disconnected: HashMap::new(),
            unresolved: HashMap::new(),
            observations: obs_a.clone(),
            claims: HashMap::from([(11u32, "forged-boot".to_string())]),
        };
        let resolved = resolved_for_processes_with(&procs, &same_started, &view, now);
        assert_eq!(
            resolved[0].1,
            ResolvedObservation::Unknown,
            "三元组 boot 轴不符 → 发布 Unknown"
        );
        // 主张一致 → 确认态
        let view = ObservationView {
            unstable: false,
            disconnected: HashMap::new(),
            unresolved: HashMap::new(),
            observations: obs_a.clone(),
            claims: HashMap::from([(11u32, BOOT.to_string())]),
        };
        let resolved = resolved_for_processes_with(&procs, &same_started, &view, now);
        assert_eq!(resolved[0].1, opened_a(), "三元组全等 → 确认态");
        // 主张缺失 → boot 轴不启用
        let view = ObservationView {
            unstable: false,
            disconnected: HashMap::new(),
            unresolved: HashMap::new(),
            observations: obs_a,
            claims: HashMap::new(),
        };
        let resolved = resolved_for_processes_with(&procs, &same_started, &view, now);
        assert_eq!(resolved[0].1, opened_a(), "主张缺失 → started_at 守卫语义");
    }

    // ==== Fix round 3（消费视图一致性）====

    /// 复审 fix round 3 确定性交错序列：主张复制后、快照复制前发生换代——
    /// 一致视图语义下任何一拍都只能看到「同一瞬间的 (claims, observations) 对」：
    /// 拍 1 (A 主张, A 观察) → 出卡；换代拍 (B 主张, 无观察) → 诚实 Unknown（≤1 采集拍，
    /// M1 要求旧 boot 立即失效的固有代价）；拍 3 (B 主张, B 观察) → **最终产卡**。
    /// 「A 主张 × B 观察」的拼视图在单次捕获下**构造上不存在**——卡片永不因内部
    /// 快照不一致而消失
    #[test]
    fn consistent_view_sequence_final_card_survives_generation_transition() {
        let now = 10_000 + 1_000;
        let procs = [AgentProcess {
            pid: 11,
            cpu_usage: 0.0,
            cwd: None,
            exe: None,
            form: crate::session::ProcessForm::Cli,
        }];
        let same_started = |pid: u32| (pid == 11).then_some(STARTED_AT_MS);
        let obs_a = HashMap::from([(11u32, stored(11, 10_000, opened_a()))]); // boot = BOOT
        let obs_b = HashMap::from([(
            11u32,
            WindowObservation {
                boot_id: "new-boot".to_string(),
                ..stored(11, 20_000, opened_a())
            },
        )]);

        // 拍 1：A 主张 + A 观察（同代际新鲜）→ 出卡
        let view = ObservationView {
            unstable: false,
            disconnected: HashMap::new(),
            unresolved: HashMap::new(),
            observations: obs_a.clone(),
            claims: HashMap::from([(11u32, BOOT.to_string())]),
        };
        assert_eq!(
            resolved_for_processes_with(&procs, &same_started, &view, now)[0].1,
            opened_a(),
            "换代前：确认态出卡"
        );

        // 换代拍：B 主张已登记、B 观察尚未核验（读失败/在途）→ 诚实 Unknown
        let view = ObservationView {
            unstable: false,
            disconnected: HashMap::new(),
            unresolved: HashMap::new(),
            observations: HashMap::new(),
            claims: HashMap::from([(11u32, "new-boot".to_string())]),
        };
        assert_eq!(
            resolved_for_processes_with(&procs, &same_started, &view, now)[0].1,
            ResolvedObservation::Unknown,
            "换代过渡拍：无同代际观察可消费（旧 boot 已按 M1 失效）"
        );

        // 拍 3：B 主张 + B 观察（新代际核验成功）→ **最终产卡**，不因内部不一致继续丢卡
        let view = ObservationView {
            unstable: false,
            disconnected: HashMap::new(),
            unresolved: HashMap::new(),
            observations: obs_b.clone(),
            claims: HashMap::from([(11u32, "new-boot".to_string())]),
        };
        assert_eq!(
            resolved_for_processes_with(&procs, &same_started, &view, now)[0].1,
            opened_a(),
            "换代完成：新观察必须产卡——不得被陈旧 A 主张否掉（fix round 3 主判据）"
        );
    }

    /// 结构锁（fix round 3）：生产入口的一致视图必须**单次取锁**同时捕获 claims 与
    /// observations——`consistent_view()` 内部不得出现第二次取锁，入口本体不得各自取锁
    ///（两锁拼接会产出任一瞬间都不存在过的「A 主张 × B 观察」组合 → 无谓丢卡一拍）
    #[test]
    fn resolved_for_processes_captures_view_under_single_lock() {
        let src = include_str!("opencode_observation.rs");
        let body = function_body(src, "pub(crate) fn consistent_view()");
        assert!(
            body.contains("state_lock()"),
            "一致视图必须经合并状态单次取锁：{body}"
        );
        assert!(
            !body.contains("claims_lock()") && !body.contains("snapshot_lock()"),
            "consistent_view 内不得分两次取锁（跨代际拼视图根源）：{body}"
        );
        let entry = function_body(src, "pub fn resolved_for_processes(");
        assert!(
            entry.contains("consistent_view()"),
            "生产入口必须取一致视图：{entry}"
        );
        assert!(
            !entry.contains("claims_lock()") && !entry.contains("snapshot_lock()"),
            "生产入口本体不得各自取锁（与 consistent_view 内部捕获叠加仍是两段式）：{entry}"
        );
    }

    /// 从源码提取函数体（按花括号配对；签名必须唯一命中）。家族先例：
    /// commands/session.rs r1_mutation_scan_tests 同款 helper
    fn function_body<'a>(src: &'a str, signature: &str) -> &'a str {
        let start = src.find(signature).unwrap_or_else(|| {
            panic!("函数签名缺失：{signature}");
        });
        let open = src[start..].find('{').expect("函数体缺失") + start;
        let mut depth = 0usize;
        for (i, c) in src[open..].char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return &src[open..=open + i];
                    }
                }
                _ => {}
            }
        }
        panic!("函数体未闭合：{signature}");
    }

    /// 端点登记契约（约束 2，源码锁）：插件资产与 Rust 读取侧共用同一目录与 JSON 键，
    /// 任何一端漂移都会让观察链整体失效——本锁逼两端同步改
    #[test]
    fn plugin_asset_registration_contract_matches_rust_reader() {
        // 装载目录约定（R0b §9.2：入口文件名必须是 tui.mjs）
        assert!(TUI_PLUGIN_ASSET.contains("opencode-tui"), "登记目录约定");
        assert!(
            TUI_PLUGIN_ASSET.contains("0o600"),
            "登记文件必须 0600（bridge.json 形态）"
        );
        assert!(TUI_PLUGIN_ASSET.contains("0o700"), "登记目录必须 0700");
        assert!(TUI_PLUGIN_ASSET.contains("127.0.0.1"), "HTTP 只绑回环");
        assert!(
            TUI_PLUGIN_ASSET.contains("router.current"),
            "只读路由观察（R0b 读数通道）"
        );
        assert!(
            TUI_PLUGIN_ASSET.contains("sessionID"),
            "会话路由键名（上游 router 形态）"
        );
        // 登记 JSON 键锁：插件写出的对象与 Registration 字段（pid/boot/port）逐键一致
        assert!(
            TUI_PLUGIN_ASSET
                .contains("JSON.stringify({ pid: process.pid, boot: BOOT, port, at: Date.now(), lease: true })"),
            "登记 JSON 键（pid/boot/port）必须与 Registration 字段一致"
        );
        // H03 echo-challenge 探针通道锁：控制文件名 / 交付键 / ack 协议形态两端一致
        assert!(
            TUI_PLUGIN_ASSET.contains("\".probe\""),
            "探针控制文件后缀必须与 write_probe_control 的 PROBE_CONTROL_SUFFIX 一致"
        );
        assert!(
            TUI_PLUGIN_ASSET.contains("expectPid"),
            "控制文件必须携带 expectPid（插件自检身份，多 TUI 只有被锁定窗口应答）"
        );
        assert!(
            TUI_PLUGIN_ASSET.contains("chal:") && TUI_PLUGIN_ASSET.contains("ack:"),
            "challenge/ack 标题协议前缀必须与 binding_gate 同形"
        );
        assert!(
            TUI_PLUGIN_ASSET.contains("session.update"),
            "ack 写通道 = fresh client.session.update（仅探针标题，唯一写动作）"
        );
        // I5/I6 授权与 ACK 生命周期锁：绑定轮次 nonce、进程代际 expectBoot、有效期
        // deadlineMs、ACK 串行化、未知结果保守去重（answered 只进不出）。
        assert!(
            TUI_PLUGIN_ASSET.contains("deadlineMs")
                && TUI_PLUGIN_ASSET.contains("expectBoot")
                && TUI_PLUGIN_ASSET.contains("current.nonce === nonce"),
            "插件必须复核授权轮次/代际/有效期（控制文件授权生命周期）"
        );
        assert!(
            TUI_PLUGIN_ASSET.contains("ackBusy"),
            "ACK 任务必须串行化（旧请求迟到不得覆盖新轮槽位）"
        );
        // I6 残余修正：授权复核必须出现在**最后一次异步等待之后**（读侧 + 写侧各
        // 一次），槽位读取与真正写之间不得再有任何 await。
        assert!(
            TUI_PLUGIN_ASSET
                .matches("authorizedFor(control, nonce)")
                .count()
                >= 2,
            "授权复核必须双点存在（读侧 + 写前最后一次异步之后）"
        );
        // 轮次隔离断言：守卫按 nonce 判旧轮 ack（Rust 侧 evaluate_observation
        // NonceMismatch 既有用例 + 插件只答当前授权轮）。
        assert!(
            TUI_PLUGIN_ASSET.contains("current.nonce === nonce"),
            "插件只答当前授权轮 nonce（轮次隔离）"
        );
        assert!(
            !TUI_PLUGIN_ASSET.contains("answered.delete") && !TUI_PLUGIN_ASSET.contains("clear()"),
            "写结果未知必须保守去重：answered 集合只进不出，绝不无界重写/清空遗忘"
        );
        // 只读边界（附件约束 7 + H03 收窄）：不得出现导航调用形态（router.navigate(...)）、
        // 不得创建会话（探针会话只由兔维斯写门创建）
        assert!(
            !TUI_PLUGIN_ASSET.contains("navigate("),
            "插件必须只读：不得出现导航调用形态"
        );
        assert!(
            !TUI_PLUGIN_ASSET.contains("createSession"),
            "插件不得写会话数据"
        );
        assert!(
            !TUI_PLUGIN_ASSET.contains("event.subscribe")
                && !TUI_PLUGIN_ASSET.contains("events.on"),
            "插件不得订阅事件（既裁决：tick 轮询是唯一检测通道）"
        );
        // Rust 读取侧目录与插件写入目录同源
        let home = Path::new("/Users/example");
        assert_eq!(
            registration_dir_for(home),
            home.join(".tuvis/opencode-tui"),
            "登记目录两侧必须一致"
        );
    }

    /// 生产 fetch 缝（mock 回环 TCP）：/health、/current 可读可解析；404/断连 → None；
    /// 超限响应体 → None
    #[tokio::test]
    async fn production_fetch_reads_health_and_current_with_bounds() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                let mut buf = [0u8; 2048];
                let _ = sock.read(&mut buf).await;
                let peeked = String::from_utf8_lossy(&buf);
                if peeked.contains("GET /health") {
                    let body = format!("{{\"boot\":\"{BOOT}\",\"pid\":{PID}}}");
                    let _ = sock
                        .write_all(
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                body.len(),
                                body
                            )
                            .as_bytes(),
                        )
                        .await;
                } else if peeked.contains("GET /current") {
                    let body = json!({ "route": { "type": "session", "sessionID": "ses_live" } })
                        .to_string();
                    let _ = sock
                        .write_all(
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                body.len(),
                                body
                            )
                            .as_bytes(),
                        )
                        .await;
                } else {
                    let _ = sock
                        .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await;
                }
                let _ = sock.shutdown().await;
            }
        });

        let client = http_client();
        let health = fetch_json(client, port, "/health")
            .await
            .expect("mock /health 必须可读");
        assert_eq!(health["boot"], BOOT);
        let current = fetch_json(client, port, "/current")
            .await
            .expect("mock /current 必须可读");
        assert_eq!(parse_current(&current).session_id(), Some("ses_live"));
        assert!(
            fetch_json(client, port, "/nope").await.is_none(),
            "404 必须 None（不产观察）"
        );
        assert!(
            fetch_json(client, 1, "/health").await.is_none(),
            "端口拒绝（TUI 已退）必须 None"
        );
        server.abort();
        let _ = server.await;
    }

    /// M1：无 Content-Length 的超限响应（靠 EOF 定界、服务端不主动关流）——
    /// 读取必须在**累计字节越限处中止**，而不是把整个响应体读完（等 EOF/超时）再检查。
    /// 旧实现（先 `bytes()` 全读、后比长度）会把观察循环拖满 FETCH_TIMEOUT。
    #[tokio::test]
    async fn oversize_body_without_content_length_aborts_read() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let mut buf = [0u8; 2048];
            let _ = sock.read(&mut buf).await;
            // 无 Content-Length、无 chunked：HTTP/1.1 的 EOF 定界响应
            let _ = sock
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n",
                )
                .await;
            // 持续写超过 64KB 且不关流：新实现在累计越限处中止（对端断开使写入失败退出）；
            // 旧实现会一路读到 FETCH_TIMEOUT 才以 None 收场。
            let chunk = [b'a'; 4096];
            loop {
                if sock.write_all(&chunk).await.is_err() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let _ = sock.shutdown().await;
        });

        let client = http_client();
        let started = std::time::Instant::now();
        let result = tokio::time::timeout(
            Duration::from_millis(700),
            fetch_json(client, port, "/health"),
        )
        .await;
        assert!(
            result.is_ok(),
            "读取必须在 700ms 内返回（不得等满 FETCH_TIMEOUT 才发现超限）"
        );
        assert!(result.unwrap().is_none(), "超限响应必须 None（不产观察）");
        assert!(
            started.elapsed() < Duration::from_millis(700),
            "越限中止必须发生在完整读取之前"
        );
        server.abort();
        let _ = server.await;
    }

    /// Windows 观察输出必须与扫描/seen 同口径：process_creation 是 FILETIME 100ns，
    /// WindowsOpened 不再携带 sysinfo 毫秒启动时刻，杜绝两种单位混比。
    #[cfg(windows)]
    #[tokio::test]
    // 有意串行：global_state_guard 串行化触及进程级全局快照的用例（见其注），
    // guard 须活到用例尾（collect await 期间不得放行并行 teardown 清快照）。
    #[allow(clippy::await_holding_lock)]
    async fn windows_opened_sessions_freezes_filetime_creation() {
        let pid = std::process::id();
        let home = tempfile::tempdir().expect("临时 home 必须可建");
        let home_path = home.path().to_path_buf();
        let creation = crate::services::opencode_native::process_creation(pid)
            .expect("本测试进程必须可取得 FILETIME");
        let _guard = global_state_guard();
        {
            let mut state = state_lock();
            state.observations.remove(&pid);
            state.claims.remove(&pid);
            state.loaded_observers.remove(&pid);
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("mock 观察者必须可监听回环");
        let port = listener.local_addr().expect("mock 端口必须可读").port();
        let registration_dir = registration_dir_for(&home_path);
        std::fs::create_dir_all(&registration_dir).expect("登记目录必须可建");
        std::fs::write(
            registration_dir.join(format!("{pid}.json")),
            json!({ "pid": pid, "boot": BOOT, "port": port, "at": 1 }).to_string(),
        )
        .expect("登记必须可写");
        let server = tokio::spawn(async move {
            use tokio::io::AsyncReadExt as _;
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                let mut head = Vec::new();
                let mut chunk = [0u8; 1024];
                loop {
                    match sock.read(&mut chunk).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            head.extend_from_slice(&chunk[..n]);
                            if head.windows(4).any(|window| window == b"\r\n\r\n") {
                                break;
                            }
                        }
                    }
                }
                let body = if head.starts_with(b"GET /health ") {
                    json!({ "pid": pid, "boot": BOOT }).to_string()
                } else {
                    json!({
                        "pid": pid,
                        "boot": BOOT,
                        "route": { "type": "session", "sessionID": "ses_filetime" }
                    })
                    .to_string()
                };
                write_http_json_response(&mut sock, &body).await;
            }
        });

        let collect_home = home_path.clone();
        collect_once_in(&collect_home).await;
        server.abort();
        let _ = server.await;
        let opened = windows_opened_sessions(&home_path, Some("ses_filetime"));
        {
            let mut state = state_lock();
            state.observations.remove(&pid);
            state.claims.remove(&pid);
            state.loaded_observers.remove(&pid);
        }
        let window = opened
            .into_iter()
            .find(|window| window.pid == pid)
            .expect("真实观察必须产出 WindowsOpened");
        assert_eq!(window.process_creation, creation);
        assert!(
            window.process_creation > u64::from(u32::MAX),
            "FILETIME 不是 epoch ms"
        );
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn same_sid_store() -> (tempfile::TempDir, ObservationStore) {
        let home = tempfile::tempdir().unwrap();
        let dir = registration_dir_for(home.path());
        std::fs::create_dir_all(&dir).unwrap();
        let store = ObservationStore::default();
        for pid in [PID, PID + 1] {
            let reg = Registration {
                pid,
                ..registration()
            };
            std::fs::write(
                dir.join(format!("{pid}.json")),
                json!({"pid":pid,"boot":BOOT,"port":PORT}).to_string(),
            )
            .unwrap();
            let mut state = store.lock();
            state.claims.insert(pid, BOOT.into());
            state.observations.insert(
                pid,
                stored(pid, chrono::Utc::now().timestamp_millis() - 100, opened_a()),
            );
            state
                .registrations
                .insert(pid, (home.path().to_owned(), reg).into());
        }
        (home, store)
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn r3_archive_fix1_batch_members_reject_unresolved_and_retained_siblings() {
        let (_home, store) = same_sid_store();
        let before = scope_counts::FILE_VIEWS.with(|n| n.get());
        let groups = store.archive_members();
        assert_eq!(groups["ses_a"].1.len(), 2);
        assert_eq!(groups["ses_a"].0, store.membership_revision("ses_a"));
        store
            .lock()
            .unresolved
            .insert(PID + 2, (PROCESS_CREATION_FIXTURE, "ses_a".into()));
        assert!(store.archive_members().is_empty());
        {
            let mut state = store.lock();
            state.unresolved.clear();
            state.observations.get_mut(&PID).unwrap().route = ResolvedObservation::Retained {
                session_id: "ses_a".into(),
                directory: None,
            };
        }
        assert!(store.archive_members().is_empty());
        assert_eq!(scope_counts::FILE_VIEWS.with(|n| n.get()), before);
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn refresh_same_sid(store: &ObservationStore, pid: u32) -> i64 {
        let mut state = store.lock();
        let source = state.registrations[&pid].as_ref().clone();
        state.registrations.insert(pid, source.into());
        let observed = &mut state.observations.get_mut(&pid).unwrap().observed_at_ms;
        *observed += 1;
        *observed
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn r3_terminal_presence_retry_keeps_other_windows_confirmed_loss() {
        let (_home, store) = same_sid_store();
        let seen = std::cell::Cell::new(false);
        let view = view_from_state_using(&store, store.lock(), |pid, _| {
            if pid == PID && !seen.replace(true) {
                refresh_same_sid(&store, PID + 1);
                TerminalPresence::Unknown
            } else {
                TerminalPresence::Live
            }
        });
        assert!(!view.unstable);
        assert!(
            view.disconnected.contains_key(&PID),
            "不能因为 B 刷新，丢失 A 的失联证据"
        );
        assert!(view.observations.contains_key(&(PID + 1)));
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn r3_terminal_presence_new_sibling_during_verification_is_included() {
        let (_home, store) = same_sid_store();
        let sibling = {
            let mut state = store.lock();
            let sample = state.freeze(PID + 1).unwrap();
            state.forget(PID + 1);
            sample
        };
        let published = std::cell::Cell::new(false);
        let view = view_from_state_using(&store, store.lock(), |_, _| {
            if !published.replace(true) {
                let mut state = store.lock();
                state.claims.insert(PID + 1, BOOT.to_owned());
                state
                    .observations
                    .insert(PID + 1, sibling.observation.clone());
                state
                    .registrations
                    .insert(PID + 1, std::sync::Arc::clone(&sibling.source));
            }
            TerminalPresence::Live
        });
        assert!(!view.unstable);
        assert_eq!(view.observations.len(), 2);
        assert!(view
            .find_opened_window_using("ses_a", None, true, |_, row| Some(row.started_at_ms))
            .is_none());
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn r3_terminal_presence_dual_window_refresh_never_implies_single_window() {
        let (_home, store) = same_sid_store();
        let refreshed = std::cell::Cell::new(None);
        let view = view_from_state_using(&store, store.lock(), |pid, _| {
            if pid == PID + 1 && refreshed.get().is_none() {
                refreshed.set(Some(refresh_same_sid(&store, pid)));
            }
            TerminalPresence::Live
        });
        assert!(!view.unstable);
        assert_eq!(view.observations.len(), 2, "B 正常刷新不得只返回 A");
        assert!(view
            .find_opened_window_using("ses_a", None, true, |_, row| Some(row.started_at_ms))
            .is_none());
        assert_eq!(
            view.observations[&(PID + 1)].observed_at_ms,
            refreshed.get().unwrap()
        );
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn r3_terminal_presence_refresh_of_already_checked_window_retries_whole_view() {
        let (_home, store) = same_sid_store();
        let first = std::cell::Cell::new(None);
        let refreshed = std::cell::Cell::new(None);
        let view = view_from_state_using(&store, store.lock(), |pid, _| {
            if let Some(previous) = first.get() {
                if previous != pid && refreshed.get().is_none() {
                    refreshed.set(Some(refresh_same_sid(&store, previous)));
                }
            } else {
                first.set(Some(pid));
            }
            TerminalPresence::Live
        });
        assert_eq!(view.observations.len(), 2);
        assert_eq!(
            view.observations[&first.get().unwrap()].observed_at_ms,
            refreshed.get().unwrap()
        );
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn r3_terminal_presence_continuous_refresh_never_publishes_writable_subset() {
        let (_home, store) = same_sid_store();
        let attempts = std::cell::Cell::new(0);
        let view = view_from_state_using(&store, store.lock(), |pid, _| {
            if pid == PID + 1 {
                attempts.set(attempts.get() + 1);
                assert!(attempts.get() <= 3, "整份视图只能有限重取");
                refresh_same_sid(&store, pid);
            }
            TerminalPresence::Live
        });
        assert!(view.unstable);
        assert!(
            view.observations.is_empty(),
            "持续竞争不能向唯一选窗提供单侧结果"
        );
        assert!(view
            .find_opened_window_using("ses_a", None, true, |_, row| Some(row.started_at_ms))
            .is_none());
        assert!(attempts.get() > 1);
        assert_eq!(store.lock().registrations.len(), 2);
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn r3_terminal_presence_consumed_lease_loss_requires_new_http_even_after_restore() {
        let home = tempfile::tempdir().unwrap();
        let dir = registration_dir_for(home.path());
        std::fs::create_dir_all(&dir).unwrap();
        let pointer = dir.join(format!("{PID}.json"));
        let lease = dir.join(format!("{PID}.{BOOT}.live"));
        let bytes = json!({"pid":PID, "boot":BOOT, "port":PORT, "lease":true}).to_string();
        std::fs::write(&pointer, &bytes).unwrap();
        std::fs::write(&lease, &bytes).unwrap();
        let (_, reg) = read_registration_file(&pointer).unwrap();
        let origin = ObservationStore::default();
        let sibling = ObservationStore::default();
        for store in [&origin, &sibling] {
            let mut state = store.lock();
            state.claims.insert(PID, BOOT.into());
            state.observations.insert(
                PID,
                stored(PID, chrono::Utc::now().timestamp_millis(), opened_a()),
            );
            state
                .registrations
                .insert(PID, (home.path().to_owned(), reg.clone()).into());
        }
        let read = |store: &ObservationStore| {
            view_from_state_using(store, store.lock(), |pid, creation| {
                assert_eq!((pid, creation), (PID, PROCESS_CREATION_FIXTURE));
                TerminalPresence::Live
            })
        };
        assert!(read(&origin).observations.contains_key(&PID));
        std::fs::remove_file(&lease).unwrap();
        assert!(read(&origin).disconnected.contains_key(&PID));
        std::fs::write(&lease, &bytes).unwrap();
        let second = read(&origin);
        assert!(
            second.observations.is_empty(),
            "仅恢复文件不能重新获得旧 Opened"
        );
        assert_eq!(second.disconnected[&PID].route.session_id(), Some("ses_a"));
        assert!(
            read(&sibling).observations.contains_key(&PID),
            "不能把另一仓库的同 PID 一并失效"
        );
        let delayed = view_from_state_using(&sibling, sibling.lock(), |_, _| {
            let mut state = sibling.lock();
            state
                .registrations
                .insert(PID, (home.path().to_owned(), reg.clone()).into());
            TerminalPresence::Unknown
        });
        assert!(delayed.observations.is_empty());
        assert!(
            read(&sibling).observations.contains_key(&PID),
            "同刻的新验收不能被旧消费失败撤销"
        );
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn r3_terminal_presence_delayed_reaper_cannot_retire_same_millisecond_successor() {
        let _guard = global_state_guard();
        let home = tempfile::tempdir().unwrap();
        let path = registration_dir_for(home.path());
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join(format!("{PID}.json")), registration_bytes()).unwrap();
        let old = stored(PID, chrono::Utc::now().timestamp_millis(), opened_a());
        let publish = || {
            let mut state = state_lock();
            state.claims.insert(PID, BOOT.into());
            state.observations.insert(PID, old.clone());
            state
                .registrations
                .insert(PID, (home.path().to_owned(), registration()).into());
        };
        publish();
        reconcile_observations(home.path(), &|_, _| {
            // 后继的时间、SID、boot、创建代际也完全相同，只有本次验收版本不同。
            publish();
            TerminalPresence::Closed
        });
        let mut state = state_lock();
        let kept = state.registrations.contains_key(&PID);
        state.forget(PID);
        assert!(kept, "迟到的上一拍不能撤销新确认");
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r3_location_malformed_route_disconnects_the_previous_live_sample() {
        let _guard = global_state_guard();
        let pid = std::process::id();
        state_lock().forget(pid);
        let home = tempfile::tempdir().unwrap();
        let dir = registration_dir_for(home.path());
        std::fs::create_dir_all(&dir).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        std::fs::write(
            dir.join(format!("{pid}.json")),
            json!({"pid":pid,"boot":BOOT,"port":port}).to_string(),
        )
        .unwrap();
        let server = tokio::spawn(async move {
            for malformed in [false, true, false] {
                for _ in 0..2 {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    read_http_request_head(&mut socket).await;
                    let mut sample = json!({"pid":pid,"boot":BOOT,"route":{"type":"session","sessionID":"ses_loc"}});
                    if malformed {
                        sample["route"]["directory"] = serde_json::Value::Null;
                    }
                    write_http_json_response(&mut socket, &sample.to_string()).await;
                }
            }
        });
        let live = |_, _| TerminalPresence::Live;
        collect_once_in_using(home.path(), live).await;
        assert!(state_lock().registrations.contains_key(&pid));
        let before = STATE.membership_revision("ses_loc");
        collect_once_in_using(home.path(), live).await;
        let lost = view_from_state_using(&STATE, state_lock(), live);
        assert!(lost.disconnected.contains_key(&pid) && !lost.observations.contains_key(&pid));
        collect_once_in_using(home.path(), live).await;
        assert!(state_lock().registrations.contains_key(&pid));
        assert_ne!(before, STATE.membership_revision("ses_loc"));
        state_lock().forget(pid);
        server.abort();
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r3_terminal_presence_final_unknown_must_revoke_old_freshness() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let _guard = global_state_guard();
        let pid = std::process::id();
        state_lock().forget(pid);
        let home = tempfile::tempdir().unwrap();
        let dir = registration_dir_for(home.path());
        std::fs::create_dir_all(&dir).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        std::fs::write(
            dir.join(format!("{pid}.json")),
            json!({"pid":pid,"boot":BOOT,"port":port}).to_string(),
        )
        .unwrap();
        let server = tokio::spawn(async move {
            loop {
                let (mut sock, _) = listener.accept().await.unwrap();
                read_http_request_head(&mut sock).await;
                let reply =
                    json!({"pid":pid, "boot":BOOT,"route":{"type":"session","sessionID":"ses_f2"}});
                write_http_json_response(&mut sock, &reply.to_string()).await;
            }
        });
        let live = |_, _| TerminalPresence::Live;
        collect_once_in_using(home.path(), live).await;
        assert!(state_lock().registrations.contains_key(&pid));
        let calls = AtomicUsize::new(0);
        collect_once_in_using(home.path(), |_, _| {
            if calls.fetch_add(1, Ordering::SeqCst) == 2 {
                TerminalPresence::Unknown
            } else {
                TerminalPresence::Live
            }
        })
        .await;
        assert_eq!(
            calls.load(Ordering::SeqCst),
            3,
            "缓存清查、采集前、HTTP 返回后各一次"
        );
        let lost = view_from_state_using(&STATE, state_lock(), live);
        collect_once_in_using(home.path(), live).await;
        let fresh = view_from_state_using(&STATE, state_lock(), live);
        let checks = AtomicUsize::new(0);
        collect_once_with_facts(home.path(), live, |candidate| {
            if checks.fetch_add(1, Ordering::SeqCst) == 0 {
                process_fact(candidate)
            } else {
                None
            }
        })
        .await;
        let unreadable = view_from_state_using(&STATE, state_lock(), live);
        state_lock().forget(pid);
        server.abort();
        assert_eq!(checks.load(Ordering::SeqCst), 2);
        assert!(unreadable.disconnected.contains_key(&pid));
        assert!(!unreadable.observations.contains_key(&pid));
        assert!(!lost.observations.contains_key(&pid));
        assert!(lost.disconnected.contains_key(&pid));
        assert!(fresh.observations.contains_key(&pid));
    }

    #[test]
    fn r3_terminal_presence_windows_frozen_host_expires_or_loses_lease_without_filetime_change() {
        let _guard = global_state_guard();
        let pid = 0xffff_ffe0;
        let home = tempfile::tempdir().unwrap();
        let dir = registration_dir_for(home.path());
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{pid}.json"));
        let live = dir.join(format!("{pid}.{BOOT}.live"));
        let new = json!({"pid":pid,"boot":BOOT,"port":PORT,"lease":true}).to_string();
        std::fs::write(&path, &new).unwrap();
        std::fs::write(&live, &new).unwrap();
        let (_, reg) = read_registration_file(&path).unwrap();
        let now = chrono::Utc::now().timestamp_millis();
        let creation = PROCESS_CREATION_FIXTURE;
        assert_eq!(windows_observer_host(pid, creation), None);
        {
            let mut state = state_lock();
            state.observations.insert(pid, stored(pid, now, opened_a()));
            state.claims.insert(pid, BOOT.into());
            state
                .registrations
                .insert(pid, (home.path().to_owned(), reg).into());
        }
        assert_eq!(
            windows_observer_host(pid, creation),
            Some(ObserverHost::TtyVerified)
        );
        assert_eq!(windows_observer_host(pid, creation + 1), None);
        std::fs::remove_file(&live).unwrap();
        assert_eq!(windows_observer_host(pid, creation), None);
        std::fs::write(&live, &new).unwrap();
        state_lock()
            .observations
            .get_mut(&pid)
            .unwrap()
            .observed_at_ms = now - OBSERVATION_FRESH_MS - 1;
        assert_eq!(windows_observer_host(pid, creation), None);
        state_lock().forget(pid);
    }

    #[test]
    fn r3_terminal_presence_windows_same_filetime_requires_legacy_or_fresh_tty() {
        let mut reg = registration();
        let mut current = json!({"pid":PID,"boot":BOOT,"route":{"type":"home"}});
        assert_eq!(
            windows_host_from_current(&reg, &current),
            Some(ObserverHost::LegacyVerified)
        );
        reg.lease = true;
        assert_eq!(windows_host_from_current(&reg, &current), None);
        current["lease"] = json!(true);
        for tty in [
            json!(null),
            json!({"stdin":true}),
            json!({"stdin":1,"stdout":true}),
            json!({"stdin":false,"stdout":true}),
            json!({"stdin":true,"stdout":false}),
        ] {
            current["tty"] = tty;
            assert_eq!(windows_host_from_current(&reg, &current), None);
        }
        current["tty"] = json!({"stdin":true,"stdout":true});
        assert_eq!(
            windows_host_from_current(&reg, &current),
            Some(ObserverHost::TtyVerified)
        );
        reg.lease = false;
        assert_eq!(windows_host_from_current(&reg, &current), None);
        reg.lease = true;
        current["boot"] = json!("another-boot");
        assert_eq!(windows_host_from_current(&reg, &current), None);
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn r3_terminal_presence_unknown_history_is_bounded_and_expires_without_more_probes() {
        let _guard = global_state_guard();
        let home = tempfile::tempdir().unwrap();
        let mut state = state_lock();
        for offset in 0..(MAX_DISCONNECTED as u32 + 8) {
            let pid = 0xffff_0200 + offset;
            state.observations.insert(pid, stored(pid, 1, opened_a()));
            state.claims.insert(pid, BOOT.into());
            state.registrations.insert(
                pid,
                (
                    home.path().to_owned(),
                    Registration {
                        pid,
                        ..registration()
                    },
                )
                    .into(),
            );
            state.disconnect(pid);
        }
        assert_eq!(state.disconnected.len(), MAX_DISCONNECTED);
        for source in state.disconnected.values_mut() {
            source.since -= DISCONNECTED_TTL;
        }
        drop(state);
        reconcile_observations(home.path(), &|_, _| {
            panic!("过期失联缓存不能再触发系统取证")
        });
        let state = state_lock();
        assert!(state.disconnected.is_empty());
        assert!(!state.observations.keys().any(|&pid| pid >= 0xffff_0200));
    }

    #[test]
    fn r3_terminal_presence_new_pointer_needs_matching_live_record_and_safe_boot() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(format!("{PID}.json"));
        let live = root.path().join(format!("{PID}.{BOOT}.live"));
        let new = json!({"pid":PID,"boot":BOOT,"port":PORT,"lease":true}).to_string();
        std::fs::write(&path, &new).unwrap();
        assert!(read_registration_file(&path).is_none());
        std::fs::write(&live, registration_bytes()).unwrap();
        assert!(read_registration_file(&path).is_none());
        std::fs::write(&live, &new).unwrap();
        assert!(read_registration_file(&path).is_some());
        std::fs::remove_file(&live).unwrap();
        assert!(read_registration_file(&path).is_none());
        for bad in [json!(false), json!(null), json!(1)] {
            std::fs::write(
                &path,
                json!({"pid":PID,"boot":BOOT,"port":PORT,"lease":bad}).to_string(),
            )
            .unwrap();
            assert!(read_registration_file(&path).is_none());
        }
        std::fs::write(
            &path,
            json!({"pid":PID,"boot":"../bad","port":PORT,"lease":true}).to_string(),
        )
        .unwrap();
        assert!(read_registration_file(&path).is_none());
        std::fs::write(&path, registration_bytes()).unwrap();
        assert_eq!(read_registration_file(&path).unwrap().1, registration());
        #[cfg(unix)]
        {
            std::fs::write(&path, &new).unwrap();
            let outside = tempfile::NamedTempFile::new().unwrap();
            std::fs::write(outside.path(), &new).unwrap();
            std::os::unix::fs::symlink(outside.path(), live).unwrap();
            assert!(read_registration_file(&path).is_none());
        }
    }

    #[test]
    fn r3_terminal_presence_stale_cleanup_cannot_unlink_successor_or_probe() {
        let _guard = global_state_guard();
        let home = tempfile::tempdir().unwrap();
        let dir = registration_dir_for(home.path());
        std::fs::create_dir_all(&dir).unwrap();
        let old = registration();
        let path = dir.join(format!("{PID}.json"));
        let probe = dir.join(format!("{PID}.probe"));
        std::fs::write(&path, registration_bytes()).unwrap();
        let (_, frozen) = read_registration_file(&path).unwrap();
        assert_eq!(frozen, old);
        let inspected = {
            let mut state = state_lock();
            state
                .observations
                .insert(PID, stored(PID, STARTED_AT_MS, opened_a()));
            state.claims.insert(PID, BOOT.into());
            state
                .registrations
                .insert(PID, (home.path().to_owned(), frozen.clone()).into());
            state.freeze(PID).unwrap()
        };
        // 确定性停点：旧代判据完成后、进入清理前，后继已同时发布登记及探针。
        let next = json!({"pid":PID, "boot":"next", "port":PORT+1}).to_string();
        let next_probe = json!({"expectPid":PID,"expectBoot":"next"}).to_string();
        std::fs::write(&path, &next).unwrap();
        std::fs::write(&probe, &next_probe).unwrap();
        state_lock().claims.insert(PID, "next".into());
        retire_registration(home.path(), &frozen, Some(&inspected));
        let claim = state_lock().claims.remove(&PID);
        state_lock().forget(PID);
        assert_eq!(claim.as_deref(), Some("next"));
        assert_eq!(std::fs::read_to_string(path).unwrap(), next);
        assert_eq!(std::fs::read_to_string(probe).unwrap(), next_probe);
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r3_terminal_presence_missing_registration_preserves_recovery_until_reverified() {
        let _guard = global_state_guard();
        let pid = std::process::id();
        let home = tempfile::tempdir().unwrap();
        let dir = registration_dir_for(home.path());
        std::fs::create_dir_all(&dir).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let path = dir.join(format!("{pid}.json"));
        let reg = json!({"pid":pid,"boot":BOOT,"port":port}).to_string();
        std::fs::write(&path, &reg).unwrap();
        let during_read = path.clone();
        let server = tokio::spawn(async move {
            for step in 0..4 {
                let boot = if step == 3 { "next" } else { BOOT };
                for current in [false, true] {
                    let (mut sock, _) = listener.accept().await.unwrap();
                    read_http_request_head(&mut sock).await;
                    if current && step == 1 {
                        std::fs::remove_file(&during_read).unwrap();
                    }
                    let reply = json!({"pid":pid, "boot":boot,
                        "route":{"type":"session","sessionID":format!("session_{step}")}});
                    write_http_json_response(&mut sock, &reply.to_string()).await;
                }
            }
        });
        let live = |candidate, _| {
            assert_eq!(candidate, pid);
            TerminalPresence::Live
        };
        collect_once_in_using(home.path(), live).await;
        let original = state_lock().observations[&pid].clone();
        collect_once_in_using(home.path(), live).await;
        let retained = state_lock().observations.get(&pid).cloned();
        let lost = view_from_state_using(&STATE, state_lock(), live);
        assert!(!lost.observations.contains_key(&pid));
        assert_eq!(
            lost.disconnected[&pid].route.session_id(),
            Some("session_0")
        );
        assert!(matches!(
            lost.disconnected[&pid].route,
            ResolvedObservation::Retained { .. }
        ));
        std::fs::write(&path, &reg).unwrap();
        assert!(!view_from_state_using(&STATE, state_lock(), live)
            .observations
            .contains_key(&pid));
        collect_once_in_using(home.path(), live).await;
        let recovered = state_lock().observations.get(&pid).cloned();
        let fresh = view_from_state_using(&STATE, state_lock(), live);
        assert!(fresh.observations.contains_key(&pid));
        assert!(!fresh.disconnected.contains_key(&pid));
        std::fs::write(
            &path,
            json!({"pid":pid,"boot":"next","port":port}).to_string(),
        )
        .unwrap();
        collect_once_in_using(home.path(), live).await;
        server.await.unwrap();
        let mut state = state_lock();
        let successor = state.observations.remove(&pid).unwrap();
        state.registrations.remove(&pid);
        state.claims.remove(&pid);
        assert_eq!(retained, Some(original));
        assert_eq!(recovered.unwrap().route.session_id(), Some("session_2"));
        assert_eq!(successor.boot_id, "next");
        assert_eq!(successor.route.session_id(), Some("session_3"));
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r3_terminal_presence_closed_or_missing_registration_reaps_only_frozen_rows() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let _guard = global_state_guard();
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(registration_dir_for(home.path())).unwrap();
        let calls = AtomicUsize::new(0);
        let closed = |pid: u32, generation: u64| {
            assert!(pid > 0xffff_0000);
            assert_eq!(generation, PROCESS_CREATION_FIXTURE);
            calls.fetch_add(1, Ordering::SeqCst);
            TerminalPresence::Closed
        };
        let mut remaining = 0;
        for round in 0..4 {
            for index in 0..12 {
                let pid = 0xffff_0100 + round * 12 + index;
                let mut state = state_lock();
                state.observations.insert(
                    pid,
                    stored(pid, chrono::Utc::now().timestamp_millis(), opened_a()),
                );
                state.claims.insert(pid, BOOT.into());
                state.registrations.insert(
                    pid,
                    (
                        home.path().to_owned(),
                        Registration {
                            pid,
                            ..registration()
                        },
                    )
                        .into(),
                );
            }
            collect_once_in_using(home.path(), closed).await;
            remaining += state_lock()
                .observations
                .keys()
                .filter(|&&pid| pid > 0xffff_0000)
                .count();
        }
        collect_once_in_using(home.path(), closed).await;
        let mut state = state_lock();
        for pid in 0xffff_0100..0xffff_0130 {
            state.observations.remove(&pid);
            state.claims.remove(&pid);
            state.registrations.remove(&pid);
        }
        assert_eq!(remaining, 0);
        assert_eq!(calls.load(Ordering::SeqCst), 48);
    }

    /// 明示不一致不能降为旧插件兼容形态。只替换终端事实，不绕过真实登记、
    /// HTTP、创建代际或状态锁；初次有效读数后再切换错误，验证旧窗立即失去资格。
    #[cfg(any(windows, target_os = "macos"))]
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r3_terminal_presence_rejects_partial_or_conflicting_current_identity() {
        let _guard = global_state_guard();
        let pid = std::process::id();
        let home = tempfile::tempdir().unwrap();
        let dir = registration_dir_for(home.path());
        std::fs::create_dir_all(&dir).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let reg = json!({"pid": pid, "boot": BOOT, "port": port});
        std::fs::write(dir.join(format!("{pid}.json")), reg.to_string()).unwrap();
        let cases = [
            json!({"pid": pid}),
            json!({"boot": BOOT}),
            json!({"pid": pid.to_string(), "boot": BOOT}),
            json!({"pid": pid, "boot": 5}),
            json!({"pid": pid, "boot": "retired"}),
            json!({"pid": pid + 1, "boot": BOOT}),
        ];
        let (tx, mut rx) = tokio::sync::mpsc::channel::<serde_json::Value>(1);
        let server = tokio::spawn(async move {
            while let Some(mut current) = rx.recv().await {
                current["route"] = json!({"type": "session", "sessionID":"ses_response"});
                for body in [&reg, &current] {
                    let (mut sock, _) = listener.accept().await.unwrap();
                    read_http_request_head(&mut sock).await;
                    write_http_json_response(&mut sock, &body.to_string()).await;
                }
            }
        });
        let present = |candidate, _| {
            assert_eq!(candidate, pid);
            TerminalPresence::Live
        };
        for invalid in cases {
            tx.send(json!({"pid":pid,"boot":BOOT})).await.unwrap();
            collect_once_in_using(home.path(), present).await;
            let prior = {
                let state = state_lock();
                assert!(state.registrations.contains_key(&pid));
                state.observations[&pid].clone()
            };
            tx.send(invalid).await.unwrap();
            collect_once_in_using(home.path(), present).await;
            let state = state_lock();
            assert!(!state.registrations.contains_key(&pid));
            assert_eq!(state.observations[&pid], prior);
        }
        drop(tx);
        server.await.unwrap();
        let mut state = state_lock();
        state.forget(pid);
    }

    /// 仅创建本轮的 PTY 与短命子进程。shell 退出后子进程继续读管道，
    /// 原 PID、创建代际、观察器 /health 和 /current 均未改变。
    #[cfg(target_os = "macos")]
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r3_terminal_presence_revoked_pty_rejects_still_healthy_observer() {
        use std::io::{BufRead, BufReader, Write};
        use std::process::{Command, Stdio};
        let _guard = global_state_guard();
        let mut fixture = Command::new("python3")
            .args([
                "-I",
                "-u",
                "-c",
                r#"
import os, pty, signal, sys
r, w = os.pipe()
gate, release = os.pipe()
leader, master = pty.fork()
if leader == 0:
    os.close(r)
    os.close(release)
    signal.signal(signal.SIGHUP, lambda *_: os._exit(0))
    signal.alarm(15)
    if os.fork() == 0:
        signal.signal(signal.SIGHUP, signal.SIG_IGN)
        signal.alarm(15)
        os.write(w, (str(os.getpid()) + '\n').encode())
        os.read(gate, 1)
        os.write(w, b'done\n')
        os._exit(0)
    signal.pause()
    os._exit(0)
os.close(w)
os.close(gate)
pipe = os.fdopen(r)
print(pipe.readline().strip())
sys.stdin.readline()
os.close(master)
assert os.waitpid(leader, 0)[1] == 0
print('revoked')
sys.stdin.readline()
os.close(release)
assert pipe.readline().strip() == 'done'
"#,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(fixture.stdout.take().unwrap()).lines();
        let pid: u32 = lines.next().unwrap().unwrap().parse().unwrap();
        let home = tempfile::tempdir().unwrap();
        let dir = registration_dir_for(home.path());
        std::fs::create_dir_all(&dir).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let reg = json!({"pid": pid, "boot": BOOT, "port": port});
        std::fs::write(dir.join(format!("{pid}.json")), reg.to_string()).unwrap();
        let server = tokio::spawn(async move {
            loop {
                let (mut sock, _) = listener.accept().await.unwrap();
                read_http_request_head(&mut sock).await;
                let payload = json!({"pid":pid, "boot":BOOT, "route":{"type":"session", "sessionID":"ses_pty"}});
                write_http_json_response(&mut sock, &payload.to_string()).await;
            }
        });
        collect_once_in(home.path()).await;
        let live = windows_opened_sessions(home.path(), Some("ses_pty"));
        let creation = crate::services::opencode_native::process_creation(pid).unwrap();
        let live_presence = terminal_presence(pid, creation);
        let registration = dir.join(format!("{pid}.json"));
        let changed = json!({"pid":pid,"boot":BOOT,"port":port.saturating_sub(1)});
        std::fs::write(&registration, changed.to_string()).unwrap();
        assert!(windows_opened_sessions(home.path(), Some("ses_pty")).is_empty());
        std::fs::write(&registration, reg.to_string()).unwrap();
        assert!(windows_opened_sessions(home.path(), Some("ses_pty")).is_empty());
        collect_once_in(home.path()).await;
        assert!(observation_for_pid_for_tests(pid).is_some());
        writeln!(fixture.stdin.as_mut().unwrap()).unwrap();
        assert_eq!(lines.next().unwrap().unwrap(), "revoked");
        let revoked_presence = terminal_presence(pid, creation);
        let revoked = windows_opened_sessions(home.path(), Some("ses_pty"));
        collect_once_in(home.path()).await;
        let refreshed = windows_opened_sessions(home.path(), Some("ses_pty"));
        let retained = observation_for_pid_for_tests(pid);
        let still_healthy = fetch_json(http_client(), port, "/health").await.unwrap();
        let still_open = fetch_json(http_client(), port, "/current").await.unwrap();
        drop(fixture.stdin.take());
        assert!(fixture.wait().unwrap().success());
        server.abort();
        remove_observation_for_pid_for_tests(pid);
        assert!(retained.is_none(), "已确认关闭的缓存不能持续占用扫描预算");
        assert_eq!(live_presence, TerminalPresence::Live);
        assert_eq!(revoked_presence, TerminalPresence::Closed);
        assert_eq!(live.len(), 1);
        assert_eq!(still_healthy["boot"], BOOT);
        assert_eq!(still_open["route"]["sessionID"], "ses_pty");
        assert!(revoked.is_empty(), "已撤销 PTY 不得继续消费旧观察");
        assert!(refreshed.is_empty(), "健康观察器不能让已撤销 PTY 续期");
    }

    /// mock 观察者辅助：读一个无 body 的 HTTP 请求头。
    #[cfg(any(windows, target_os = "macos"))]
    async fn read_http_request_head(sock: &mut tokio::net::TcpStream) {
        use tokio::io::AsyncReadExt as _;
        let mut head = Vec::new();
        let mut chunk = [0u8; 1024];
        loop {
            match sock.read(&mut chunk).await {
                Ok(0) | Err(_) => return,
                Ok(n) => {
                    head.extend_from_slice(&chunk[..n]);
                    if head.windows(4).any(|window| window == b"\r\n\r\n") {
                        return;
                    }
                }
            }
        }
    }

    /// mock 观察者辅助：回写 JSON 响应并关流。
    #[cfg(any(windows, target_os = "macos"))]
    async fn write_http_json_response(sock: &mut tokio::net::TcpStream, body: &str) {
        use tokio::io::AsyncWriteExt as _;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = sock.write_all(response.as_bytes()).await;
        let _ = sock.shutdown().await;
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn r3_diagnostics_fix1_lost_observer_counts_as_unknown_until_retirement() {
        let _guard = global_state_guard();
        let pid = std::process::id();
        state_lock().unresolved.insert(pid, (1, "fixture".into()));
        let samples = loaded_observers_using(|_, _| TerminalPresence::Live);
        state_lock().forget(pid);
        assert!(samples.contains(&None));
        assert!(!loaded_observers_using(|_, _| TerminalPresence::Live).contains(&None));
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn r3_diagnostics_observer_load_uses_only_current_verified_samples() {
        let _guard = global_state_guard();
        let pid = std::process::id();
        state_lock().forget(pid);
        let home = tempfile::tempdir().unwrap();
        let dir = registration_dir_for(home.path());
        std::fs::create_dir_all(&dir).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let path = dir.join(format!("{pid}.json"));
        let reg = json!({"pid":pid,"boot":BOOT,"port":port});
        std::fs::write(&path, reg.to_string()).unwrap();
        let root = home.path().join("config");
        let id = "a".repeat(64);
        let current =
            json!({"pid":pid,"boot":BOOT,"route":{"type":"home"},"installRoot":root,"loadedId":id});
        let server = tokio::spawn(async move {
            for body in [
                reg.clone(),
                json!({"pid":pid,"boot":BOOT,"route":{"type":"home"}}),
                reg.clone(),
                current.clone(),
                reg,
                current,
            ] {
                let (mut sock, _) = listener.accept().await.unwrap();
                read_http_request_head(&mut sock).await;
                write_http_json_response(&mut sock, &body.to_string()).await;
            }
        });
        let present = |_, _| TerminalPresence::Live;
        collect_once_in_using(home.path(), present).await;
        assert_eq!(loaded_observers_using(present), vec![None]);
        collect_once_in_using(home.path(), present).await;
        let registered = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        collect_once_in_using(home.path(), present).await;
        assert_eq!(loaded_observers_using(present), vec![None]);
        std::fs::write(&path, registered).unwrap();
        assert_eq!(loaded_observers_using(present), vec![None]);
        collect_once_in_using(home.path(), present).await;
        server.await.unwrap();
        assert_eq!(
            loaded_observers_using(present),
            vec![Some((root, Some(id)))]
        );
        assert!(loaded_observers_using(|_, _| TerminalPresence::Closed).is_empty());
        std::fs::remove_file(path).unwrap();
        assert!(loaded_observers_using(present).is_empty());
        state_lock().forget(pid);
    }

    /// 双端回归（登记换代 × 在途 /current 竞态）：采集已发出 /current 后挂起，
    /// 测试把真实登记文件从旧 boot 推进到新 boot，再放行旧代际响应。旧响应迟到
    /// 返回后不得写入观察、不得装载旧 installRoot，身份主张必须推进到新 boot
    ///（同 pid 新代际不得继承旧窗口状态）。
    ///
    /// 回归 bug：HTTP 结束后仍以进入本轮时的 `reg` 为准，会把旧代际会话与装载根
    /// 带进新代际（Windows 热重载期间的真实竞态）。
    // 串行化锁是 std::sync::Mutex（与既有全局态用例共用）；本用例在 current-thread
    // 运行时上只等本地 mock 服务，持锁跨 await 不会阻塞任何需要该锁的任务。
    #[allow(clippy::await_holding_lock)]
    #[cfg(any(windows, target_os = "macos"))]
    #[tokio::test]
    async fn r3_terminal_presence_boot_advance_during_inflight_current_discards_old_reading() {
        use tokio::sync::oneshot;

        const OLD_BOOT: &str = "windows-regression-old-boot";
        const NEW_BOOT: &str = "windows-regression-new-boot";
        const OLD_SESSION: &str = "ses_old_generation";

        let pid = std::process::id();
        let home = tempfile::tempdir().expect("临时 home 必须可建");
        let home_path = home.path().to_path_buf();
        let old_root = home_path.join("old-install-root");

        // 进程级共享态：与其它全局态用例串行化，并清掉同 pid 可能的残迹。
        let _guard = global_state_guard();
        {
            let mut state = state_lock();
            state.observations.remove(&pid);
            state.claims.remove(&pid);
            #[cfg(any(windows, target_os = "macos"))]
            state.loaded_observers.remove(&pid);
        }

        // 真实登记文件（collect_once_in 的读取对象）：旧 boot + mock 观察者端口。
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("mock 观察者必须可监听回环");
        let port = listener.local_addr().expect("mock 端口必须可读").port();
        let registration_dir = registration_dir_for(&home_path);
        std::fs::create_dir_all(&registration_dir).expect("登记目录必须可建");
        let registration_path = registration_dir.join(format!("{pid}.json"));
        std::fs::write(
            &registration_path,
            json!({ "pid": pid, "boot": OLD_BOOT, "port": port, "at": 1 }).to_string(),
        )
        .expect("旧代际登记必须可写");

        let (current_seen_tx, current_seen_rx) = oneshot::channel();
        let (release_current_tx, release_current_rx) = oneshot::channel();
        let old_root_for_server = old_root.clone();
        let server = tokio::spawn(async move {
            // /health：旧代际身份合法应答（采集随后进入 /current）。
            let (mut health_sock, _) = listener.accept().await.expect("mock /health 连接");
            read_http_request_head(&mut health_sock).await;
            write_http_json_response(
                &mut health_sock,
                &json!({ "pid": pid, "boot": OLD_BOOT }).to_string(),
            )
            .await;

            // /current：先挂起，等测试推进真实登记后再回旧代际载荷。
            let (mut current_sock, _) = listener.accept().await.expect("mock /current 连接");
            read_http_request_head(&mut current_sock).await;
            let _ = current_seen_tx.send(());
            let _ = release_current_rx.await;
            write_http_json_response(
                &mut current_sock,
                &json!({
                    "pid": pid,
                    "boot": OLD_BOOT,
                    "route": { "type": "session", "sessionID": OLD_SESSION },
                    "installRoot": old_root_for_server.to_string_lossy().into_owned(),
                    "at": 1
                })
                .to_string(),
            )
            .await;
        });

        let collect_home = home_path.clone();
        let mut collect = tokio::spawn(async move {
            // 本进程承载 HTTP 夹具，不代表真实 TUI。只注入本用例的终端事实。
            collect_once_in_using(&collect_home, move |candidate, _| {
                assert_eq!(candidate, pid);
                TerminalPresence::Live
            })
            .await;
        });

        // 若采集在 /current 之前就结束（登记被判残迹/目录未建），给出明确失败原因。
        tokio::time::timeout(Duration::from_secs(10), async {
            tokio::select! {
                seen = current_seen_rx => {
                    seen.expect("mock /current 信号通道不得关闭");
                }
                finished = &mut collect => {
                    panic!("collect_once_in 未等到 /current 即结束：{finished:?}");
                }
            }
        })
        .await
        .expect("采集必须在 10s 内经 /health 进入 /current");

        // /current 在途期间推进真实登记：同 pid、同端口、新 boot。
        std::fs::write(
            &registration_path,
            json!({ "pid": pid, "boot": NEW_BOOT, "port": port, "at": 2 }).to_string(),
        )
        .expect("新代际登记必须可写");
        release_current_tx
            .send(())
            .expect("mock /current 必须仍等待放行");

        tokio::time::timeout(Duration::from_secs(10), collect)
            .await
            .expect("collect_once_in 必须在 10s 内结束")
            .expect("collect_once_in 任务不得 panic");
        server.abort();
        let _ = server.await;

        let (observation, loaded_root, claim) = {
            let state = state_lock();
            (
                state.observations.get(&pid).cloned(),
                state.loaded_observers.get(&pid).map(|o| o.root.clone()),
                state.claims.get(&pid).cloned(),
            )
        };
        // 先清理共享态：断言失败也不污染其它用例。
        {
            let mut state = state_lock();
            state.observations.remove(&pid);
            state.claims.remove(&pid);
            #[cfg(any(windows, target_os = "macos"))]
            state.loaded_observers.remove(&pid);
        }

        assert!(
            observation.is_none(),
            "旧代际 /current 响应不得写入观察（会复活旧会话）：{observation:?}"
        );
        assert!(
            loaded_root.is_none(),
            "旧代际 installRoot 不得作为装载根进入新代际：{loaded_root:?}"
        );
        assert_eq!(
            claim.as_deref(),
            Some(NEW_BOOT),
            "磁盘登记已换代，身份主张必须推进到新 boot"
        );
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn macos_window_observation_freezes_microsecond_creation_and_rejects_drift() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let pid = std::process::id();
        let expected_creation = crate::services::opencode_native::process_creation(pid)
            .expect("macOS 当前进程必须可取得微秒级 PROC_PIDTBSDINFO");
        let started_ms = process_fact(pid).expect("当前进程启动时间");

        // 1. 纯函数吸收：冻结真实微秒代际；传入漂移代际必须拒绝且不落快照。
        let reg = Registration {
            pid,
            boot: BOOT.to_owned(),
            port: PORT,
            lease: false,
        };
        let health = json!({ "boot": BOOT, "pid": pid });
        let current = current_session("ses_macos_obs");
        let mut snapshot = HashMap::new();
        assert!(!absorb_observation_with_creation(
            &mut snapshot,
            &reg,
            started_ms,
            &health,
            &current,
            started_ms + 10,
            expected_creation + 1,
        ));
        assert!(snapshot.is_empty());
        assert!(absorb_observation_with_creation(
            &mut snapshot,
            &reg,
            started_ms,
            &health,
            &current,
            started_ms + 10,
            expected_creation,
        ));
        assert_eq!(
            snapshot.get(&pid).and_then(|obs| obs.process_creation),
            Some(expected_creation)
        );

        // 2. 消费侧校验：代际匹配返回 Opened，漂移或缺失返回 Unknown。
        let proc_item = [AgentProcess {
            pid,
            cpu_usage: 0.0,
            cwd: None,
            exe: None,
            form: crate::session::ProcessForm::Cli,
        }];
        let view = ObservationView {
            unstable: false,
            disconnected: HashMap::new(),
            unresolved: HashMap::new(),
            observations: snapshot,
            claims: HashMap::from([(pid, BOOT.to_owned())]),
        };
        assert_eq!(
            resolved_for_processes_with_creation(
                &proc_item,
                &|_| Some(started_ms),
                &|_| Some(expected_creation),
                &view,
                started_ms + 100
            )[0]
            .1,
            ResolvedObservation::Opened {
                session_id: "ses_macos_obs".to_owned(),
                directory: None
            }
        );
        assert_eq!(
            resolved_for_processes_with_creation(
                &proc_item,
                &|_| Some(started_ms),
                &|_| Some(expected_creation + 1),
                &view,
                started_ms + 100
            )[0]
            .1,
            ResolvedObservation::Unknown
        );

        // 3. 隔离 collect_once_in 实采冻结：校验与 macos_process::process_creation 精确一致。
        let home = tempfile::tempdir().expect("临时隔离 home");
        let reg_dir = registration_dir_for(home.path());
        std::fs::create_dir_all(&reg_dir).expect("建隔离登记目录");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("绑定 mock 观察者");
        let port = listener.local_addr().expect("读取 mock 端口").port();
        std::fs::write(
            reg_dir.join(format!("{pid}.json")),
            json!({ "pid": pid, "boot": BOOT, "port": port, "at": started_ms + 1000 }).to_string(),
        )
        .expect("写隔离登记文件");
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                let mut buf = [0u8; 1024];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]);
                let body = if head.starts_with("GET /health ") {
                    json!({ "pid": pid, "boot": BOOT }).to_string()
                } else {
                    json!({
                        "route": { "type": "session", "sessionID": "ses_macos_live" },
                        "at": started_ms + 1000
                    })
                    .to_string()
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            }
        });

        let _guard = global_state_guard();
        remove_observation_for_pid_for_tests(pid);
        collect_once_in_using(home.path(), |candidate, creation| {
            assert_eq!((candidate, creation), (pid, expected_creation));
            TerminalPresence::Live
        })
        .await;
        server.abort();
        let _ = server.await;
        let captured = observation_for_pid_for_tests(pid);
        remove_observation_for_pid_for_tests(pid);

        let captured = captured.expect("collect_once_in 必须写入 macOS 观察");
        assert_eq!(captured.process_creation, Some(expected_creation));
        assert_eq!(
            captured.route,
            ResolvedObservation::Opened {
                session_id: "ses_macos_live".to_owned(),
                directory: None
            }
        );
    }

    // ==== 测试注入缝 ====

    /// 全局快照/主张表是进程级共享态，触及它们的用例必须共用同一把锁串行化
    ///（家族先例：monitor::test_env::HOME_ENV_LOCK；并行 teardown 清空缓存会互踩他测）
    fn global_state_guard() -> std::sync::MutexGuard<'static, ()> {
        super::window_scope_test_lock()
    }

    fn set_snapshot_for_test(entries: Vec<WindowObservation>) {
        state_lock().observations = entries.into_iter().map(|o| (o.pid, o)).collect();
    }

    impl ResolvedObservation {
        /// 测试便利：Opened / Retained 的 session_id 投影
        fn session_id(&self) -> Option<&str> {
            match self {
                ResolvedObservation::Opened { session_id, .. }
                | ResolvedObservation::Retained { session_id, .. } => Some(session_id),
                _ => None,
            }
        }
    }
}
