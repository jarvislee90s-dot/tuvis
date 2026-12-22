// dsh（DeepSeek harness）监控解析 — M1 只读底座
// 会话存储/事件语义全部依据 M0 探测报告（research/dsh-probe-2026-09-13-report.md）
// 双数据源：storages/session_projcache（首选）+ sessions/<项目>/<会话>/session.vN.jsonl.zstd（兜底）

pub mod decode;
pub mod log;
pub mod preview;
pub mod projcache;
pub mod status;

use crate::adapter::AgentProcess;
use crate::monitor::session_scan::SessionFileScan;
use crate::session::{AgentType, ProcessForm, Session, SessionStatus};
use once_cell::sync::Lazy;
use std::collections::{hash_map::DefaultHasher, HashMap, HashSet};
use std::hash::Hasher;
use std::sync::Mutex;

pub use status::LockState;

// L2 内容缓存（monitor::session_scan 预算层，AGENTS.md 新工具接入模板同款）：
// 代际日志的解析产物按 (mtime, size) 缓存——前端 3 秒轮询下未变化的历史会话
// 零解码零解析。M1 实测真机 77 会话/解压 155MB 每轮全量重扫 12.5s（debug），
// 远超 3s 轮询间隔且跑在 IPC 线程上，是 dev 模式整机卡顿的根因
const DSH_LOG_SCAN: SessionFileScan = SessionFileScan::new("dsh-log");
const DSH_CONTROL_LOG_SCAN: SessionFileScan = SessionFileScan::new("dsh-control-log");
static DSH_GENERATION_PATHS: Lazy<log::GenerationPathCache> =
    Lazy::new(log::GenerationPathCache::default);

type UnknownGenerationKey = (String, i64);
type UnknownGenerationFingerprint = (i64, u64, u64);

#[derive(Default)]
struct UnknownGenerationWarningCache {
    fingerprints: Mutex<HashMap<UnknownGenerationKey, UnknownGenerationFingerprint>>,
}

impl UnknownGenerationWarningCache {
    fn should_warn(
        &self,
        session_id: &str,
        generation: i64,
        header_version: i64,
        content_hash: u64,
        content_size: u64,
    ) -> bool {
        let mut fingerprints = self.fingerprints.lock().unwrap_or_else(|e| e.into_inner());
        let key = (session_id.to_string(), generation);
        let fingerprint = (header_version, content_hash, content_size);
        if let Some(previous) = fingerprints.get_mut(&key) {
            if *previous == fingerprint {
                return false;
            }
            *previous = fingerprint;
            return true;
        }

        fingerprints.insert(key, fingerprint);
        true
    }

    fn retain_existing(&self, live: &HashSet<UnknownGenerationKey>) {
        self.fingerprints
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|key, _| live.contains(key));
    }
}

static DSH_UNKNOWN_GENERATION_WARNINGS: Lazy<UnknownGenerationWarningCache> =
    Lazy::new(UnknownGenerationWarningCache::default);

/// 单个会话代际日志的纯内容解析产物（不含 lock / 时间叠加，可安全跨轮询缓存）
#[derive(Debug, Clone)]
pub(crate) struct DshSessionDigest {
    pub(crate) header: log::DshHeader,
    pub(crate) is_subagent: bool,
    pub(crate) facts: status::TurnFacts,
    /// (role, text) 预览（真人输入/助手回复取 seq 更新者，注入已过滤）
    pub(crate) preview: (Option<String>, Option<String>),
    /// 日志侧标题（session/title 最新事件；projcache 优先的叠加在外层按轮现算）
    pub(crate) log_title: Option<String>,
    /// 事件流最大 time（未读锚点；None = 无 time 字段时外层兜底 mtime）
    pub(crate) max_event_time_ms: Option<i64>,
    /// 所选代际文件 mtime（静默兜底 / last_activity 兜底输入）
    pub(crate) log_mtime_ms: i64,
    /// 内容签名，只在 L2 内容缓存失效并实际读文件后重算
    pub(crate) content_hash: u64,
    pub(crate) log_size_bytes: u64,
}

/// 读取（带 L2 缓存）代际日志解析产物：内容未变 → 同一 Arc 秒回；损坏/不可读
/// → 缓存 None（下次 mtime/size 变化时自动重试，与无缓存版"读不到→跳过"同语义）
fn load_digest(
    scan: &SessionFileScan,
    gen_path: &std::path::Path,
) -> std::sync::Arc<Option<DshSessionDigest>> {
    scan.parse(gen_path, build_digest)
}

/// 返回已匹配主会话的回合事实，复用看板的代际解析缓存。
pub(crate) fn root_turn_facts(
    path: &std::path::Path,
    session_id: &str,
) -> Option<status::TurnFacts> {
    let digest = DSH_CONTROL_LOG_SCAN.parse_checked_identity(path, build_digest)?;
    let digest = digest.as_ref().as_ref()?;
    (digest.header.id == session_id && !digest.is_subagent).then(|| digest.facts.clone())
}

// 纯内容解析（session_scan.rs 要求：时间叠加绝不在此函数内）。
// TEST_DIGEST_CALLS：测试可见的调用计数（thread_local——scan_sessions 是
// 同步调用链，计数与断言同线程，天然免疫并行测试对全局计数器的污染）
#[cfg(test)]
thread_local! {
    pub(crate) static TEST_DIGEST_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static TEST_GENERATION_STAT_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static TEST_SELECTED_GENERATION_VERSION: std::cell::Cell<Option<i64>> = const { std::cell::Cell::new(None) };
}

fn build_digest(gen_path: &std::path::Path) -> Option<DshSessionDigest> {
    #[cfg(test)]
    TEST_DIGEST_CALLS.with(|c| c.set(c.get() + 1));
    let bytes = std::fs::read(gen_path).ok()?;
    let mut content_hasher = DefaultHasher::new();
    content_hasher.write(&bytes);
    let content_hash = content_hasher.finish();
    let log_size_bytes = bytes.len() as u64;
    let text = if gen_path.extension().map(|e| e == "zstd").unwrap_or(false) {
        decode::decode_zstd_frames(&bytes).ok()?.text
    } else {
        String::from_utf8_lossy(&bytes).to_string()
    };
    let header = log::parse_header(&text)?;
    let events = log::parse_events(&text);
    let preview = preview::extract(&events);
    let log_title = preview::title(&events, None);
    let max_event_time_ms = events.iter().filter_map(|e| e.time).max();
    let log_mtime_ms = std::fs::metadata(gen_path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_millis() as i64;
    Some(DshSessionDigest {
        is_subagent: log::is_subagent(&header),
        header,
        facts: status::scan_facts(&events),
        preview,
        log_title,
        max_event_time_ms,
        log_mtime_ms,
        content_hash,
        log_size_bytes,
    })
}

/// dsh 数据根：$DSH_HOME 覆盖（M0 F14 优先级：env > ~/.dsh），测试注入用
pub fn dsh_home() -> std::path::PathBuf {
    dsh_home_with(&dirs::home_dir().unwrap_or_default())
}

/// dsh 数据根（home 注入版）：skill_dir_for_tool 注册表与 adapter 保持同一
/// 路径单源（kimi/zcode 的 *_home_with 同款模式）
pub fn dsh_home_with(home_dir: &std::path::Path) -> std::path::PathBuf {
    std::env::var("DSH_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| home_dir.join(".dsh"))
}

/// 桌面宿主特征单源（cmdline_is_dsh_host 桌面分支与跳转分派共用）：
/// 任一参数含 "dsh-desktop-host"（包路径子串，最强特征）或以
/// `\.dsh\profiles\desktop` / `/.dsh/profiles/desktop` 结尾（用户数据 profile 路径）
pub fn cmdline_is_dsh_desktop_host(cmd: &[std::ffi::OsString]) -> bool {
    let tokens: Vec<String> = cmd
        .iter()
        .map(|a| a.to_string_lossy().to_string())
        .collect();
    tokens.iter().any(|t| {
        t.contains("dsh-desktop-host")
            || t.ends_with("\\.dsh\\profiles\\desktop")
            || t.ends_with("/.dsh/profiles/desktop")
    })
}

/// dsh 宿主 cmdline 判定门（单源，M0 §5 + H1 桌面端扩展）：两类形态任一命中即宿主——
/// ① web 宿主：cmdline 含 "dsh"（精确令牌，或 /dsh、\dsh 路径结尾）与 "web"（精确令牌）；
/// ② 桌面宿主（v0.2.0+）：DeepSeek Harness.exe 内嵌 dsh-desktop-host 进程，无 node 令牌，
///    特征判定复用 cmdline_is_dsh_desktop_host；
///    --expose-internals 为 Electron 通用旗子，单独过弱，不作独立判据。
/// find_dsh_processes（进程发现）与 host::tool_host_alive_in（宿主存活判定）
/// 共用本口径，防两处判定漂移
pub fn cmdline_is_dsh_host(cmd: &[std::ffi::OsString]) -> bool {
    let tokens: Vec<String> = cmd
        .iter()
        .map(|a| a.to_string_lossy().to_string())
        .collect();
    let has_dsh = tokens
        .iter()
        .any(|t| t == "dsh" || t.ends_with("/dsh") || t.ends_with("\\dsh"));
    let has_web = tokens.iter().any(|t| t == "web");
    (has_dsh && has_web) || cmdline_is_dsh_desktop_host(cmd)
}

/// 当前桌面上 dsh 桌面端宿主进程 pid（H1 跳转分派用；无则 None → 走 web 宿主路径）
pub fn find_dsh_desktop_host_pid(system: &sysinfo::System) -> Option<u32> {
    system
        .processes()
        .iter()
        .find(|(_, p)| !p.cmd().is_empty() && cmdline_is_dsh_desktop_host(p.cmd()))
        .map(|(pid, _)| pid.as_u32())
}

/// 进程发现：node 进程且 cmdline 含 "dsh" 与 "web" 令牌（M0 §5：进程名是 node，
/// 必须按 cmdline 判定；取命中的第一个作为宿主——esbuild 等子进程 cmdline 无此二令牌）
pub fn find_dsh_processes(system: &sysinfo::System) -> Vec<AgentProcess> {
    let mut out = Vec::new();
    for (pid, process) in system.processes() {
        let cmd = process.cmd();
        if cmd.is_empty() {
            continue;
        }
        // 判定口径单源委托 cmdline_is_dsh_host（host.rs 存活判定同款）
        if cmdline_is_dsh_host(cmd) {
            out.push(AgentProcess {
                pid: pid.as_u32(),
                cpu_usage: process.cpu_usage(),
                cwd: process.cwd().map(|p| p.to_path_buf()),
                exe: process.exe().map(|p| p.to_path_buf()),
                form: ProcessForm::App,
            });
            // R03（复审 P1）：收集**全部** dsh 宿主进程（esbuild 等子进程无此
            // 二令牌不会误入）——多实例扫描需要每个实例各自的宿主 pid；单实例
            // 场景下游取首个的行为不变（顺序保持）。
        }
    }
    out
}

/// 会话锁持有探测（零干扰）：lock 文件不存在 → Unknown；有文件则问 lsof 是否有进程开着它
fn probe_lock_state(session_dir: &std::path::Path) -> LockState {
    let lock = session_dir.join("session.lock");
    if !lock.exists() {
        return LockState::Unknown; // v0 旧目录无锁文件（M0 F3）
    }
    let out = std::process::Command::new("lsof")
        .arg("-t")
        .arg(&lock)
        .output();
    match out {
        Ok(o) if o.status.success() && !String::from_utf8_lossy(&o.stdout).trim().is_empty() => {
            LockState::Held
        }
        Ok(_) => LockState::Free,     // 文件在但无人持有 → 写入者已死
        Err(_) => LockState::Unknown, // lsof 不可用（如 Windows）→ 静默兜底
    }
}

/// 会话聚合：宿主在位时扫描会话目录出卡；未运行 → 无卡。
/// 出现周期对齐 zcode/codex（用户 2026-09-14 验收裁决）：仅最近 24h 有活动的
/// 会话出卡，历史超窗会话不主动上板
pub fn get_dsh_sessions(processes: &[AgentProcess]) -> Vec<Session> {
    get_dsh_sessions_at(&dsh_home(), processes)
}

/// 聚合内核（R03 复审返工：默认 home 注入，测试可隔离真实数据）。
/// **可信 root 优先**——每个已核验实例的 home 用其对应宿主 PID 扫描（归属器
/// 枚举；同 home 多实例已被降级不返回；pid 不在 processes = 该实例宿主未运行
/// → 无卡）。仅归属器未装配时保留默认 home 的旧兼容扫描；已装配时，
/// 缺失或多义的 root 不借用其他宿主 PID。
pub fn get_dsh_sessions_at(
    default_home: &std::path::Path,
    processes: &[AgentProcess],
) -> Vec<Session> {
    let mut cards = Vec::new();
    let mut scanned: std::collections::HashSet<std::path::PathBuf> =
        std::collections::HashSet::new();
    let attributor = INSTANCE_ATTRIBUTOR
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    let roots = attributor
        .as_ref()
        .map(|a| a.attributed_scan_roots())
        .unwrap_or_default();
    for (home, host_pid, instance_id) in &roots {
        if !scanned.insert(home.clone()) {
            continue;
        }
        let Some(host) = processes.iter().find(|p| p.pid == *host_pid) else {
            continue;
        };
        cards.extend(scan_sessions(
            home,
            host,
            &DSH_LOG_SCAN,
            Some(instance_id.as_str()),
        ));
    }
    // 默认 home 兼容卡判据（R02 复审：不得借用别的实例 PID）：
    // * 未装配归属器（旧单实例语义）→ 保留兼容卡；
    // * 归属器在场但**完全没有已核验实例**（roots 为空）→ 保留只读兼容卡，
    //   且卡上 dsh_instance_id 恒为 None（这是「未知单宿主」的既有产品语义）；
    // * 归属器已产出任何 root 时，默认 home 不得再走回退——多义/无核验的 home
    //   若回退，就会拿 processes.first() 冒充该 home 的宿主 PID。
    //
    // P1-3：`roots` 为空**不等于**「唯一未知宿主」——它也可能是「多宿主但一个都
    // 没核验」。后者回退到 `processes.first()` 就是凭空贴 PID（卡片 pid 会被
    // 写路径当成归属线索）。因此兼容卡只在**恰好一个宿主进程**时保留。
    let have_verified_roots = !roots.is_empty();
    let sole_unknown_host = processes.len() == 1;
    if ((!have_verified_roots && sole_unknown_host) || attributor.is_none())
        && !scanned.contains(default_home)
    {
        cards.extend(get_dsh_sessions_in(default_home, processes));
    }
    cards
}

/// home 注入版聚合（审查 I4① 测试面；生产语义同 [`get_dsh_sessions`]）。
pub fn get_dsh_sessions_in(home: &std::path::Path, processes: &[AgentProcess]) -> Vec<Session> {
    let Some(host) = processes.first() else {
        return Vec::new();
    };
    // 卡片实例归属（审查 I4①）：生产装配的归属器只回**已核验**实例；未装配
    // （测试）/ 多义 / 未核验 → None，卡片不带实例 ID，不猜。写路径的归属门在
    // hub（resolve_session），本扫描面只读、不开放新写。
    let instance_id = attributed_instance_id(home);
    scan_sessions(home, host, &DSH_LOG_SCAN, instance_id.as_deref())
}

/// 卡片出现窗口（对齐 zcode `CARD_WINDOW_MS` 语义）：最近 24h 内有活动的会话
/// 才出卡——历史超窗会话不主动上板，开局不再 flood 几十张历史已完成卡
const CARD_WINDOW_MS: i64 = 24 * 3600 * 1000;
/// 出卡上限（对齐 zcode `RECENT_SESSIONS_LIMIT`）：按活跃度倒序取最近 N 张
const RECENT_SESSIONS_LIMIT: usize = 100;

/// 卡片归属钩子槽（审查 I4①）：生产装配安装
/// `services::dsh_control::instances::InstanceAttributor` 实现；`None`
/// （测试/未装配）= 卡片实例 ID 恒 None。RwLock 只在 setup 写一次、扫描线程读。
static INSTANCE_ATTRIBUTOR: std::sync::RwLock<
    Option<std::sync::Arc<dyn crate::services::dsh_control::instances::InstanceAttributor>>,
> = std::sync::RwLock::new(None);

/// 生产装配入口（`production::install_instance_attributor` 调用；幂等覆盖）。
pub fn set_dsh_instance_attributor(
    attributor: std::sync::Arc<dyn crate::services::dsh_control::instances::InstanceAttributor>,
) {
    *INSTANCE_ATTRIBUTOR
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(attributor);
}

/// 归属器测试互斥（R03）：安装/拆除全局态的两个测试串行执行，防并行互踩。
#[cfg(test)]
static ATTRIBUTOR_TEST_LOCK: std::sync::LazyLock<std::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(()));

/// 拆除归属钩子（测试恢复全局态用；生产装配不调用）。
#[cfg(test)]
pub fn clear_dsh_instance_attributor() {
    *INSTANCE_ATTRIBUTOR
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
}

/// 该 home 的已核验实例 ID（钩子缺席 / 多义 / 未核验 → None）。
fn attributed_instance_id(home: &std::path::Path) -> Option<String> {
    INSTANCE_ATTRIBUTOR
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_ref()
        .and_then(|a| a.verified_instance_for_home(home))
}

/// 内部扫描（home 注入，测试直调——避免 DSH_HOME 环境变量在并行测试中互踩）。
/// scan 注入式（R1 同思路）：测试用私有 SessionFileScan，防全局 namespace 被
/// 并行测试的 retain_existing 互踩（含本测试注入条目被别处清掉的时序问题）。
/// `instance_id` = 归属钩子给出的已核验实例 ID（None = 未核验，不猜）。
fn scan_sessions(
    home: &std::path::Path,
    host: &AgentProcess,
    scan: &SessionFileScan,
    instance_id: Option<&str>,
) -> Vec<Session> {
    scan_sessions_with_path_cache(home, host, scan, &DSH_GENERATION_PATHS, instance_id)
}

fn scan_sessions_with_path_cache(
    home: &std::path::Path,
    host: &AgentProcess,
    scan: &SessionFileScan,
    path_cache: &log::GenerationPathCache,
    instance_id: Option<&str>,
) -> Vec<Session> {
    scan_sessions_with_path_cache_at(
        home,
        host,
        scan,
        path_cache,
        std::time::Instant::now(),
        instance_id,
    )
}

#[allow(clippy::too_many_arguments)]
fn scan_sessions_with_path_cache_at(
    home: &std::path::Path,
    host: &AgentProcess,
    scan: &SessionFileScan,
    path_cache: &log::GenerationPathCache,
    now: std::time::Instant,
    instance_id: Option<&str>,
) -> Vec<Session> {
    #[cfg(test)]
    TEST_SELECTED_GENERATION_VERSION.with(|v| v.set(None));
    let sessions_root = home.join("sessions");
    let Ok(entries) = std::fs::read_dir(&sessions_root) else {
        return Vec::new();
    };
    let now_ms = chrono::Utc::now().timestamp_millis();

    // (活跃度毫秒, 卡) 成对收集：窗口过滤 + 活跃度倒序截断后统一出卡
    let mut cards: Vec<(i64, Session)> = Vec::new();
    // 本轮扫描命中的代际日志全集（缓存收敛用，防已删会话的孤儿条目常驻）
    let mut live_logs: std::collections::HashSet<std::path::PathBuf> =
        std::collections::HashSet::new();
    let mut live_unknown_generations: HashSet<UnknownGenerationKey> = HashSet::new();
    for project_dir in entries.flatten() {
        let ppath = project_dir.path();
        if !ppath.is_dir() {
            continue;
        }
        let name = project_dir.file_name().to_string_lossy().to_string();
        if name.starts_with("session_projcache") || name == "workspace.json" {
            continue;
        }
        let Ok(session_dirs) = std::fs::read_dir(&ppath) else {
            continue;
        };
        for sdir in session_dirs.flatten() {
            let spath = sdir.path();
            if !spath.is_dir() {
                continue;
            }
            // 代际选择（取代际最大者）。预过滤反模式禁令（AGENTS.md L3-4）：窗口判定
            // 必须发生在打开/解压文件之前——先 stat 代际文件 mtime，超窗且无缓存命中
            // → 文件不读不解压（冷启动 77 会话 155MB 全量解码的教训）
            let Some((version, gen_path)) = path_cache.generation_logs_at(&spath, now).pop() else {
                continue;
            };
            #[cfg(test)]
            {
                TEST_GENERATION_STAT_CALLS.with(|c| c.set(c.get() + 1));
                TEST_SELECTED_GENERATION_VERSION.with(|v| v.set(Some(version)));
            }
            let mtime_ms = std::fs::metadata(&gen_path)
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64);
            let fresh = match mtime_ms {
                Some(t) => t >= now_ms - CARD_WINDOW_MS,
                None => true, // stat 不可得 → 不预过滤（与无缓存语义一致）
            };
            if !fresh && scan.peek::<Option<DshSessionDigest>>(&gen_path).is_none() {
                continue; // 超窗且从未解析过 → 跳过，文件不打开
            }
            // 缓存保活先于 digest 判空：解析失败缓存为 None 的条目（0 字节新建/
            // 损坏文件）也是有效缓存——若因 None 不保活，retain_existing 当轮逐出，
            // 窗内坏文件每轮重读重解压（L2 对解析失败失效，评审 R4）
            let digest_arc = load_digest(scan, &gen_path);
            live_logs.insert(gen_path);
            let Some(digest) = digest_arc.as_ref().clone() else {
                continue;
            };
            let header = &digest.header;
            if digest.is_subagent {
                continue; // 子 Agent 不出卡（M0 F7）
            }
            // 版本门（设计 P5 + 备忘 A8）：header.version 超出已知集（0..=4）→
            // 降级卡"格式待适配"（未知语义不猜——探测红线），不影响其他会话。
            // v4 纳入（2026-11-13 补齐）：真实 test 会话落盘代际已是 session.v4.jsonl.zstd
            // （事件协议与 v3 同名同形，详情读链 remote::content 已实证可读；事件语义
            // 版本无关，复用 v0–v3 同一套 preview/status/projcache 管线）
            if let Some(v) = header.version {
                if !(0..=4).contains(&v) {
                    live_unknown_generations.insert((header.id.clone(), version));
                    if DSH_UNKNOWN_GENERATION_WARNINGS.should_warn(
                        &header.id,
                        version,
                        v,
                        digest.content_hash,
                        digest.log_size_bytes,
                    ) {
                        ::log::warn!("dsh: 会话 {} 为未知代际 v{}，出降级卡", header.id, v);
                    }
                    // 超窗拦截已前移到 stat 预过滤（两分支共用），此处无需重复
                    cards.push((
                        digest.log_mtime_ms,
                        Session {
                            id: header.id.clone(),
                            agent_type: AgentType::Dsh,
                            project_name: header
                                .cwd
                                .as_deref()
                                .map(crate::monitor::project::project_name_from_path)
                                .unwrap_or_else(|| name.clone()),
                            project_path: header.cwd.clone().unwrap_or_default(),
                            title: Some(format!("dsh 格式待适配（v{}）", v)),
                            git_branch: None,
                            github_url: None,
                            status: SessionStatus::Idle,
                            last_message: None,
                            last_message_role: None,
                            last_message_subagent_report: false,
                            flap_from_subagent_activity: false,
                            last_activity_at: chrono::DateTime::from_timestamp_millis(
                                digest.log_mtime_ms,
                            )
                            .map(|d| d.to_rfc3339())
                            .unwrap_or_default(),
                            pid: host.pid,
                            cpu_usage: host.cpu_usage,
                            active_subagent_count: 0,
                            form: ProcessForm::App,
                            jump_supported: crate::session::jump_supported_for(ProcessForm::App),
                            unread: false,
                            turn_termination: crate::session::TurnTermination::Unknown,
                            unread_turned_green_at_ms: None,
                            // 卡片实例归属（I4①）：归属钩子给出的已核验实例 ID；
                            // 未装配/多义/未核验 → None（不猜）。
                            dsh_instance_id: instance_id.map(str::to_owned),
                            dsh_subagent: Some(digest.is_subagent),
                            pending_object_id: None,
                            status_uncertain: None,
                            status_reason: None,
                        },
                    ));
                    continue;
                }
            }

            // 双源：projcache（identity 过校验才可用；小文件每轮直读——量级远低于日志）
            let cache = projcache::load(home, &header.id)
                .filter(|_| projcache_identity_ok(home, header, version));

            // 状态：lock 交叉判定 + 静默兜底。lock 仅开裔回合才探测（lsof 子进程，
            // 终审 I2）——闭合回合的 derive 不消费 lock，探测是纯浪费
            let lock = if digest.facts.has_open_turn() {
                probe_lock_state(&spath)
            } else {
                LockState::Unknown
            };
            let silence_ms = now_ms - digest.log_mtime_ms;
            let outcome = status::derive_facts(&digest.facts, lock, Some(silence_ms));
            // R03-2：回合结束证据来自既有 `end_kind`（`turn/end.reason.kind` 是宿主
            // 写下的事实）：`completed|max-tokens → Completed`、`aborted → Aborted`、
            // `error|interrupted → Failed`；其余/无 → Unknown。注意 `open_turn` 时
            // `end_kind` 为 None（回合未闭合），自然落 Unknown。
            let turn_termination = match outcome.end_kind.as_deref() {
                Some("completed") | Some("max-tokens") => {
                    crate::session::TurnTermination::Completed
                }
                Some("aborted") => crate::session::TurnTermination::Aborted,
                Some("error") | Some("interrupted") => crate::session::TurnTermination::Failed,
                _ => crate::session::TurnTermination::Unknown,
            };

            let (role, text) = digest.preview.clone();
            let title = cache
                .as_ref()
                .and_then(|c| c.title.clone())
                .or_else(|| digest.log_title.clone());
            let last_activity_ms = cache
                .as_ref()
                .and_then(|c| c.last_prompt_at)
                .or(digest.max_event_time_ms)
                .unwrap_or(digest.log_mtime_ms);

            // 出现周期已在 stat 预过滤统一执行（mtime 口径，含"缓存命中例外"）；
            // 此处不再按 last_activity 重复拦截——两个口径不一致会把缓存命中的
            // 超窗会话重新拦掉（R2 测试抓取），出卡排序活跃度仍用 last_activity
            cards.push((
                last_activity_ms,
                Session {
                    id: header.id.clone(),
                    agent_type: AgentType::Dsh,
                    project_name: header
                        .cwd
                        .as_deref()
                        .map(crate::monitor::project::project_name_from_path)
                        .unwrap_or_else(|| name.clone()),
                    project_path: header.cwd.clone().unwrap_or_default(),
                    title,
                    git_branch: None,
                    github_url: None,
                    status: outcome.status,
                    turn_termination,
                    last_message: text,
                    last_message_role: role,
                    last_message_subagent_report: false,
                    flap_from_subagent_activity: false,
                    last_activity_at: chrono::DateTime::from_timestamp_millis(last_activity_ms)
                        .map(|d| d.to_rfc3339())
                        .unwrap_or_default(),
                    pid: host.pid,
                    cpu_usage: host.cpu_usage,
                    active_subagent_count: 0,
                    form: ProcessForm::App,
                    jump_supported: crate::session::jump_supported_for(ProcessForm::App),
                    // 未读态不由扫描侧自判：dsh 卡是 App 形态，由 adapter 层未读池
                    // 管线（W4）统一标记/清除——绿卡「池行在⇒未读、已读删行⇒P1-3 剔除」，
                    // 与 codex/zcode 数据驱动绿卡同一套出现周期
                    unread: false,
                    unread_turned_green_at_ms: None,
                    // 卡片实例归属（I4①）：同上，只写已核验实例 ID。
                    dsh_instance_id: instance_id.map(str::to_owned),
                    dsh_subagent: Some(digest.is_subagent),
                    pending_object_id: None,
                    status_uncertain: None,
                    status_reason: None,
                },
            ));
        }
    }
    // 收敛缓存：清掉本轮未命中的代际日志条目（会话目录已被删除等）
    scan.retain_existing(&live_logs);
    DSH_UNKNOWN_GENERATION_WARNINGS.retain_existing(&live_unknown_generations);
    take_recent(cards, RECENT_SESSIONS_LIMIT)
}

/// 活跃度倒序取最近 `limit` 张（纯函数，LIMIT 语义对齐 zcode SQL `ORDER BY
/// time_updated DESC LIMIT n`）。同毫秒并列时按收集序稳定排序
fn take_recent(cards: Vec<(i64, Session)>, limit: usize) -> Vec<Session> {
    let mut pairs = cards;
    pairs.sort_by_key(|(ms, _)| std::cmp::Reverse(*ms));
    pairs.into_iter().take(limit).map(|(_, s)| s).collect()
}

/// projcache identity 校验（5 字段；坏记录路径在此收敛）
fn projcache_identity_ok(home: &std::path::Path, header: &log::DshHeader, version: i64) -> bool {
    let path = home
        .join("storages/session_projcache/sessions")
        .join(format!("{}.json", header.id));
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
        return false;
    };
    v.get("record")
        .and_then(|r| r.get("identity"))
        .map(|ident| projcache::identity_matches(ident, header, version))
        .unwrap_or(false)
}

// ===== 单元测试：宿主 cmdline 双令牌门（C1 终审：host.rs 存活判定同源口径的防漂移锁）=====
#[cfg(test)]
mod cmdline_gate_tests {
    use super::{cmdline_is_dsh_desktop_host, cmdline_is_dsh_host};
    use std::ffi::OsString;

    fn cmd(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    #[test]
    fn dual_tokens_qualify_as_host() {
        // 精确双令牌（node + dsh + web）
        assert!(cmdline_is_dsh_host(&cmd(&[
            "node",
            "/usr/local/bin/dsh",
            "web"
        ])));
        assert!(cmdline_is_dsh_host(&cmd(&["node", "dsh", "web"])));
        // 令牌顺序无关（extra 参数不影响；但脚本路径须以 /dsh、\dsh 结尾或恰为
        // "dsh"——/opt/dsh/cli.js 这类路径中段形态不算，见 substring 用例）
        assert!(cmdline_is_dsh_host(&cmd(&[
            "/usr/local/bin/node",
            "web",
            "dsh"
        ])));
        assert!(cmdline_is_dsh_host(&cmd(&[
            "node",
            "/opt/dsh",
            "web",
            "--port=4173"
        ])));
    }

    #[test]
    fn path_suffix_dsh_qualifies() {
        // 路径结尾 /dsh（POSIX）与 \dsh（Windows）均算 dsh 令牌
        assert!(cmdline_is_dsh_host(&cmd(&[
            "node",
            "/opt/dsh/bin/dsh",
            "web"
        ])));
        assert!(cmdline_is_dsh_host(&cmd(&[
            "node",
            "C:\\tools\\dsh\\bin\\dsh",
            "web"
        ])));
    }

    #[test]
    fn single_token_is_not_host() {
        // 只含其一 → 非宿主（esbuild 等子进程形态）
        assert!(!cmdline_is_dsh_host(&cmd(&["node", "/opt/dsh/bin/dsh"])));
        assert!(!cmdline_is_dsh_host(&cmd(&["node", "web"])));
        assert!(!cmdline_is_dsh_host(&cmd(&[])));
    }

    #[test]
    fn substring_tokens_do_not_qualify() {
        // "dshweb" 子串不构成 dsh 令牌、"webview" 子串不构成 web 令牌（防误匹配）
        assert!(!cmdline_is_dsh_host(&cmd(&["node", "dshweb", "web"])));
        assert!(!cmdline_is_dsh_host(&cmd(&["node", "dsh", "webview"])));
        // 子串出现在路径中间同样不算（仅路径结尾 /dsh|\dsh 认可）
        assert!(!cmdline_is_dsh_host(&cmd(&[
            "node",
            "/opt/dsh-web/cli.js",
            "web"
        ])));
    }

    #[test]
    fn desktop_host_tokens_qualify() {
        // 实测桌面端 cmdline（v0.2.0-rc.2，2026-09-27 取证，spec §3 证据 4）：
        // "DeepSeek Harness.exe" --expose-internals
        //   "…\app.asar\dsh\node_modules\@deepseek-ai\dsh-desktop-host\lib\index.js"
        //   "…\app.asar\dsh"  "C:\Users\<u>\.dsh\profiles\desktop"  …
        assert!(cmdline_is_dsh_host(&cmd(&[
            r"D:\Program Files\Deepseek-Harness\DeepSeek Harness.exe",
            "--expose-internals",
            r"D:\Program Files\Deepseek-Harness\resources\app.asar\dsh\node_modules\@deepseek-ai\dsh-desktop-host\lib\index.js",
            r"D:\Program Files\Deepseek-Harness\resources\app.asar\dsh",
            r"C:\Users\bunny\.dsh\profiles\desktop",
            r"D:\Program Files\Deepseek-Harness\resources\runtime\primary-runtime",
        ])));
        // POSIX 形态路径同样命中（跨平台口径，macOS 桌面端对齐探测回填前先保口径）
        assert!(cmdline_is_dsh_host(&cmd(&[
            "/Applications/DeepSeek Harness.app/Contents/MacOS/DeepSeek Harness",
            "/Applications/DeepSeek Harness.app/Contents/Resources/app.asar/dsh/node_modules/@deepseek-ai/dsh-desktop-host/lib/index.js",
            "/Users/u/.dsh/profiles/desktop",
        ])));
    }

    #[test]
    fn desktop_tokens_do_not_match_unrelated_electron() {
        // --expose-internals 是 Electron 通用旗子，不能单独作判据；
        // 无 dsh-desktop-host / profiles\desktop 特征的进程不命中
        assert!(!cmdline_is_dsh_host(&cmd(&[
            r"C:\Apps\SomeElectron.exe",
            "--expose-internals",
            r"C:\Apps\some\lib\index.js",
        ])));
    }

    #[test]
    fn desktop_kernel_matches_only_desktop() {
        let desktop = cmd(&[
            r"D:\Program Files\Deepseek-Harness\DeepSeek Harness.exe",
            r"...\@deepseek-ai\dsh-desktop-host\lib\index.js",
            r"C:\Users\bunny\.dsh\profiles\desktop",
        ]);
        let web = cmd(&["node", "dsh", "web"]);
        assert!(cmdline_is_dsh_desktop_host(&desktop));
        assert!(!cmdline_is_dsh_desktop_host(&web));
    }
}

// ===== 集成测试（Task 8）：会话编排流水线（home 注入直调，不触真机 ~/.dsh）=====
#[cfg(test)]
mod generation_warning_tests {
    use super::*;

    #[test]
    fn unknown_generation_warning_dedupes_by_session_generation_and_content() {
        let warnings = UnknownGenerationWarningCache::default();
        assert!(warnings.should_warn("sid-a", 3, 8, 101, 55));
        assert!(
            !warnings.should_warn("sid-a", 3, 8, 101, 55),
            "同一 session/代际/内容只 warn 一次"
        );
        assert!(
            warnings.should_warn("sid-a", 3, 8, 102, 56),
            "内容变化后重报"
        );
        assert!(
            warnings.should_warn("sid-a", 4, 8, 102, 56),
            "文件代际变化后重报"
        );
        assert!(
            warnings.should_warn("sid-b", 3, 8, 102, 56),
            "会话变化后重报"
        );
    }
}

// ===== 集成测试（Task 8）：会话编排流水线（home 注入直调，不触真机 ~/.dsh）=====
#[cfg(test)]
mod integration_tests {
    use super::*;
    /// 函数内私有缓存实例：namespace 进程内唯一（原子计数后缀）——registry 是
    /// 全局 HashMap、键含 namespace，同名 namespace 的"不同实例"实为同一批条目，
    /// 会互相 retain 清掉对方的注入（本测试并行失败的真根因）
    fn test_scan() -> SessionFileScan {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        SessionFileScan::new(Box::leak(format!("dsh-log-test-{n}").into_boxed_str()))
    }
    use crate::session::{ProcessForm, SessionStatus};

    /// 造一个隔离 dsh home：一个项目 + 一个会话（zstd 单帧事件）
    fn make_home(events: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let sess = dir.path().join("sessions/--tmp-proj--/session-abc");
        std::fs::create_dir_all(&sess).unwrap();
        // JSON 花括号不能进 format! 格式串——header 行用普通字面量变量拼接
        let header_line = "{\"type\":\"session\",\"version\":3,\"id\":\"session-abc\",\"cwd\":\"/tmp/proj\",\"createdAt\":1000,\"isSeeded\":false}";
        let frame =
            zstd::stream::encode_all(format!("{header_line}\n{events}").as_bytes(), 3).unwrap();
        std::fs::write(sess.join("session.v3.jsonl.zstd"), &frame).unwrap();
        dir
    }

    fn write_plain_generation(home: &std::path::Path, generation: i64) {
        let dir = home.join("sessions/--tmp-proj--/session-abc");
        let header =
            "{\"type\":\"session\",\"version\":3,\"id\":\"session-abc\",\"cwd\":\"/tmp/proj\"}\n";
        std::fs::write(dir.join(format!("session.v{generation}.jsonl")), header).unwrap();
    }

    fn fake_host() -> AgentProcess {
        AgentProcess {
            pid: 42,
            cpu_usage: 0.5,
            cwd: None,
            exe: None,
            form: ProcessForm::App,
        }
    }

    #[test]
    fn emits_card_with_status_and_preview() {
        let home = make_home(
            "{\"type\":\"turn/start\",\"seq\":4,\"data\":{}}\n\
             {\"type\":\"user/message\",\"seq\":8,\"data\":{\"content\":[{\"type\":\"text\",\"text\":\"hi\"}],\"source\":{\"kind\":\"user\"}}}\n\
             {\"type\":\"assistant/message\",\"seq\":9,\"data\":{\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"done\"}]}}}\n\
             {\"type\":\"turn/end\",\"seq\":10,\"data\":{\"reason\":{\"kind\":\"completed\"}}}\n",
        );
        let sessions = scan_sessions(home.path(), &fake_host(), &test_scan(), None);
        assert_eq!(sessions.len(), 1);
        let s = &sessions[0];
        assert_eq!(s.id, "session-abc");
        assert_eq!(s.agent_type, crate::session::AgentType::Dsh);
        assert_eq!(s.status, SessionStatus::Finished);
        assert_eq!(s.last_message.as_deref(), Some("done"));
        assert_eq!(s.last_message_role.as_deref(), Some("assistant"));
        assert_eq!(s.form, ProcessForm::App);
        assert_eq!(s.pid, 42);
        // 未读态由 adapter 层未读池管线标记（W4），扫描侧恒 false——
        // 对齐 zcode/codex 数据驱动绿卡的「池行在⇒未读、已读⇒剔除」周期
        assert!(!s.unread, "扫描侧不自判未读（池管线统一标记）");
    }

    // ===== v4 会话看板（2026-11-13 补齐任务；夹具 = 脱敏 v4 形态，事件协议与 v3 同名同形）=====

    /// 读取脱敏夹具（tests/fixtures/dsh/，纯文本 JSONL；zstd 帧编码在测试内现做）
    fn dsh_fixture(name: &str) -> String {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/dsh")
            .join(name);
        std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("读取夹具失败 {p:?}: {e}"))
    }

    /// 造一个隔离 dsh home：脱敏夹具内容按 zstd 单帧落成 `session.v4.jsonl.zstd`
    /// （会话 id 取自夹具 header）
    fn make_v4_home(fixture_name: &str) -> tempfile::TempDir {
        let text = dsh_fixture(fixture_name);
        let header = log::parse_header(&text).expect("夹具 header 可解析");
        let dir = tempfile::tempdir().unwrap();
        let sess = dir
            .path()
            .join("sessions/--tmp-proj--")
            .join(format!("{}-dir", header.id));
        std::fs::create_dir_all(&sess).unwrap();
        let frame = zstd::stream::encode_all(text.as_bytes(), 3).unwrap();
        std::fs::write(sess.join("session.v4.jsonl.zstd"), &frame).unwrap();
        dir
    }

    #[test]
    fn v4_completed_session_emits_full_card() {
        // 已证事实：真实 test 会话的 v4 日志有标题、真人消息、助手回复和回合结束事件。
        // 修复前：版本门把 v4 挡进「格式待适配（v4）」降级卡（Idle / 无消息 / 无标题）
        let home = make_v4_home("sample7-v4-completed.sanitized.jsonl");
        let sessions = scan_sessions(home.path(), &fake_host(), &test_scan(), None);
        assert_eq!(sessions.len(), 1, "v4 会话必须出卡");
        let s = &sessions[0];
        assert_eq!(s.id, "session-v4-completed");
        assert_eq!(s.agent_type, crate::session::AgentType::Dsh);
        assert_eq!(s.project_name, "v4-proj", "项目名来自 header.cwd");
        // 标题取 session/title 最新事件（provider 生成覆盖 fallback，与 v3 同语义）
        assert_eq!(s.title.as_deref(), Some("v4 done"));
        // 末条可见消息 = 助手回复（注入已过滤）
        assert_eq!(s.last_message.as_deref(), Some("v4 done"));
        assert_eq!(s.last_message_role.as_deref(), Some("assistant"));
        // turn/end reason.kind=completed → 绿
        assert_eq!(s.status, SessionStatus::Finished);
        // 活动时间 = 事件流最大 time（1789311220650 = 末条 session/title），非文件 mtime
        assert_eq!(
            s.last_activity_at,
            chrono::DateTime::from_timestamp_millis(1789311220650)
                .unwrap()
                .to_rfc3339()
        );
        // 未读态仍由 adapter 层未读池管线统一标记，扫描侧恒 false
        assert!(!s.unread, "扫描侧不自判未读");
        // 子 Agent 数缺活跃证据 → 不显示（0）
        assert_eq!(s.active_subagent_count, 0);
    }

    #[test]
    fn v4_running_session_maps_processing() {
        // 开回合（turn/start 无 turn/end）+ 无锁文件（Unknown）+ 刚落盘（静默极短）
        // → 黄·运行中（与 v0–v3 同一套判定，lock/静默兜底语义不变）
        let home = make_v4_home("sample8-v4-running.sanitized.jsonl");
        let sessions = scan_sessions(home.path(), &fake_host(), &test_scan(), None);
        assert_eq!(sessions.len(), 1);
        let s = &sessions[0];
        assert_eq!(s.id, "session-v4-running");
        assert_eq!(s.status, SessionStatus::Processing);
        // 末条可见消息 = 真人输入（注入 agent-instructions 已过滤）
        assert_eq!(s.last_message.as_deref(), Some("v4 keep going"));
        assert_eq!(s.last_message_role.as_deref(), Some("user"));
    }

    #[test]
    fn v4_approval_pending_maps_waiting() {
        // 开回合 + approval/asked 未 decided → 红·等待批准（优先于运行中，P2 映射）
        let home = make_v4_home("sample9-v4-approval-pending.sanitized.jsonl");
        let sessions = scan_sessions(home.path(), &fake_host(), &test_scan(), None);
        assert_eq!(sessions.len(), 1);
        let s = &sessions[0];
        assert_eq!(s.id, "session-v4-approval");
        assert_eq!(s.status, SessionStatus::Waiting);
    }

    #[test]
    fn v4_projcache_identity_gate_still_applies() {
        // projcache 与 v4 日志的 identity 校验按 formatVersion==header.version 等值判定
        // （版本无关）；formatVersion=4 通过 → 缓存标题优先；不匹配 → 回落日志标题
        let home = make_v4_home("sample7-v4-completed.sanitized.jsonl");
        let cache_dir = home.path().join("storages/session_projcache/sessions");
        std::fs::create_dir_all(&cache_dir).unwrap();
        let record = |fv: i64| {
            format!(
                r#"{{"version":7,"record":{{"identity":{{"formatVersion":{fv},"createdAt":1789311220326,"cwd":"/tmp/v4-proj","isSeeded":false}},"rows":{{"title":{{"val":"cache title"}}}}}}}}"#
            )
        };
        std::fs::write(cache_dir.join("session-v4-completed.json"), record(4)).unwrap();
        let sessions = scan_sessions(home.path(), &fake_host(), &test_scan(), None);
        assert_eq!(sessions[0].title.as_deref(), Some("cache title"));

        // formatVersion=3 与 v4 日志不匹配 → 弃缓存，回落日志标题（防张冠李戴）
        std::fs::write(cache_dir.join("session-v4-completed.json"), record(3)).unwrap();
        let sessions = scan_sessions(home.path(), &fake_host(), &test_scan(), None);
        assert_eq!(sessions[0].title.as_deref(), Some("v4 done"));
    }

    #[test]
    fn unknown_future_version_still_degrades_safely() {
        // 未知后续版本（v5）仍安全降级：出「格式待适配」卡（未知语义不猜），
        // 不影响其他会话——放宽 v4 不得连带放开 v5
        let dir = tempfile::tempdir().unwrap();
        let sess = dir.path().join("sessions/--tmp-proj--/session-future");
        std::fs::create_dir_all(&sess).unwrap();
        let frame = zstd::stream::encode_all(
            b"{\"type\":\"session\",\"version\":5,\"id\":\"session-future\",\"cwd\":\"/tmp/proj\"}\n".as_slice(),
            3,
        )
        .unwrap();
        std::fs::write(sess.join("session.v5.jsonl.zstd"), &frame).unwrap();
        let sessions = scan_sessions(dir.path(), &fake_host(), &test_scan(), None);
        assert_eq!(sessions.len(), 1, "降级卡仍出板");
        let s = &sessions[0];
        assert_eq!(s.id, "session-future");
        assert_eq!(s.title.as_deref(), Some("dsh 格式待适配（v5）"));
        assert_eq!(s.status, SessionStatus::Idle);
        assert_eq!(s.last_message, None);
        assert_eq!(s.last_message_role, None);
    }

    #[test]
    fn v4_subagent_still_excluded_from_main_list() {
        // 子会话不上主列表（M0 F7）对 v4 同样生效：origin=subagent / delegationDepth>0
        let dir = tempfile::tempdir().unwrap();
        let sess = dir.path().join("sessions/--tmp-proj--/session-v4-sub");
        std::fs::create_dir_all(&sess).unwrap();
        let frame = zstd::stream::encode_all(
            b"{\"type\":\"session\",\"version\":4,\"id\":\"session-v4-sub\",\"cwd\":\"/tmp/proj\",\"origin\":\"subagent\",\"delegationDepth\":1}\n".as_slice(),
            3,
        )
        .unwrap();
        std::fs::write(sess.join("session.v4.jsonl.zstd"), &frame).unwrap();
        let sessions = scan_sessions(dir.path(), &fake_host(), &test_scan(), None);
        assert!(sessions.is_empty(), "v4 子 Agent 会话不出卡");
    }

    #[test]
    fn v4_detail_and_summary_attribute_messages_identically() {
        // 详情读链（remote::content）与摘要（preview::extract）对同一份 v4 夹具的
        // 消息归属必须一致：真人输入归 user、助手回复归 assistant、注入两侧都过滤
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join(".dsh"); // 详情读链按 home/.dsh 定位数据根
        let text = dsh_fixture("sample7-v4-completed.sanitized.jsonl");
        let sess = home.join("sessions/v4-proj/session-v4-completed");
        std::fs::create_dir_all(&sess).unwrap();
        let frame = zstd::stream::encode_all(text.as_bytes(), 3).unwrap();
        std::fs::write(sess.join("session.v4.jsonl.zstd"), &frame).unwrap();

        // 摘要（扫描侧）
        let sessions =
            crate::monitor::dsh::scan_sessions(home.as_path(), &fake_host(), &test_scan(), None);
        assert_eq!(sessions.len(), 1);
        let summary = &sessions[0];
        assert_eq!(summary.last_message.as_deref(), Some("v4 done"));
        assert_eq!(summary.last_message_role.as_deref(), Some("assistant"));

        // 详情（remote 读链，注入核 tempdir home 直调）
        let page = crate::remote::content::read_session_messages_with(
            tmp.path(),
            "dsh",
            "session-v4-completed",
            50,
        )
        .expect("v4 详情可读");
        let visible: Vec<(String, String)> = page
            .messages
            .iter()
            .map(|m| (m.kind.clone(), m.content.clone()))
            .collect();
        assert_eq!(
            visible,
            vec![
                ("user".to_string(), "v4 hello".to_string()),
                ("assistant".to_string(), "v4 done".to_string()),
            ],
            "详情可见消息：真人输入 + 助手回复，注入（system/agent-instructions/skill-catalog）两侧都不出"
        );
        // 归属一致：摘要末条 ≡ 详情末条
        let last = page.messages.last().unwrap();
        assert_eq!(summary.last_message.as_deref(), Some(last.content.as_str()));
        assert_eq!(
            summary.last_message_role.as_deref(),
            Some(last.role.as_str())
        );
    }

    #[test]
    fn skips_subagent_and_missing_host() {
        // 子 Agent 会话不出卡
        let dir = tempfile::tempdir().unwrap();
        let sess = dir
            .path()
            .join("sessions/--tmp-proj--/3b8a0933-0000-0000-0000-000000000000");
        std::fs::create_dir_all(&sess).unwrap();
        let frame = zstd::stream::encode_all(
            b"{\"type\":\"session\",\"version\":0,\"id\":\"sub-1\",\"cwd\":\"/tmp\",\"origin\":\"subagent\",\"delegationDepth\":1}\n".as_slice(),
            3).unwrap();
        std::fs::write(sess.join("session.jsonl.zstd"), &frame).unwrap();
        let with_host = scan_sessions(dir.path(), &fake_host(), &test_scan(), None);
        assert!(with_host.is_empty(), "子 Agent 过滤");
        // 宿主不在 → 无卡（与其他工具一致；不入扫描，无需 home）
        assert!(get_dsh_sessions(&[]).is_empty());
    }

    #[test]
    fn digest_cache_reuses_unchanged_log() {
        // L2 内容缓存（session_scan.rs 预算层）：(mtime,size) 未变 ⇒ 复用同一份
        // 解析产物 Arc——3 秒轮询下 77 个历史会话不再每轮全量解码
        let home = make_home(
            "{\"type\":\"turn/start\",\"seq\":4,\"data\":{}}\n\
             {\"type\":\"turn/end\",\"seq\":6,\"data\":{\"reason\":{\"kind\":\"completed\"}}}\n",
        );
        let dir = home.path().join("sessions/--tmp-proj--/session-abc");
        let (_, gen) = log::generation_logs(&dir).pop().unwrap();
        // 私有缓存实例：与全局 DSH_LOG_SCAN 隔离——并行测试/真实扫描的
        // retain_existing 会逐出全局命名空间的临时条目（评审 R1 flaky 根因），
        // 断言缓存语义必须用不受外扰的实例
        let scan = SessionFileScan::new("dsh-log-test-isolated");
        let first = load_digest(&scan, &gen);
        let second = load_digest(&scan, &gen);
        assert!(
            std::sync::Arc::ptr_eq(&first, &second),
            "文件未变应命中缓存返回同一 Arc"
        );
        // 逐出隔离回归锁：另一实例对同名文件做全量逐出，不影响本实例的命中
        // （复现 R1 flaky 机理：并行测试/真实扫描清同一全局 namespace）
        let other = SessionFileScan::new("dsh-log-test-other");
        let _ = load_digest(&other, &gen);
        other.retain_existing(&std::collections::HashSet::new());
        let third = load_digest(&scan, &gen);
        assert!(
            std::sync::Arc::ptr_eq(&second, &third),
            "其他实例的逐出不得影响本实例的缓存命中"
        );
    }

    #[test]
    fn hot_generation_path_cache_reduces_enumeration_and_records_stat_count() {
        let home = make_home(
            "{\"type\":\"turn/start\",\"seq\":4,\"data\":{}}\n\
             {\"type\":\"turn/end\",\"seq\":6,\"data\":{\"reason\":{\"kind\":\"completed\"}}}\n",
        );
        let path_cache = log::GenerationPathCache::default();
        let scan = test_scan();
        let host = fake_host();
        TEST_GENERATION_STAT_CALLS.with(|c| c.set(0));

        let first = scan_sessions_with_path_cache(home.path(), &host, &scan, &path_cache, None);
        assert_eq!(first.len(), 1);
        let first_stat_count = TEST_GENERATION_STAT_CALLS.with(std::cell::Cell::get);
        let second = scan_sessions_with_path_cache(home.path(), &host, &scan, &path_cache, None);
        let hot_stat_count = TEST_GENERATION_STAT_CALLS.with(std::cell::Cell::get);

        assert_eq!(second.len(), 1);
        assert_eq!(
            path_cache.enumeration_count(),
            1,
            "两轮热扫只枚举一次代际目录"
        );
        assert_eq!(first_stat_count, 1);
        assert_eq!(
            hot_stat_count, 2,
            "每轮仍 stat 最新代际，维持 L3 预过滤真实性"
        );
        assert!(
            path_cache.enumeration_count() < 2,
            "相同工作量的未缓存基线会枚举两次"
        );
    }

    #[test]
    fn generation_discovery_respects_active_and_idle_scan_intervals() {
        let home = make_home(
            "{\"type\":\"turn/start\",\"seq\":4,\"data\":{}}\n\
             {\"type\":\"turn/end\",\"seq\":6,\"data\":{\"reason\":{\"kind\":\"completed\"}}}\n",
        );
        let path_cache = log::GenerationPathCache::default();
        let scan = test_scan();
        let host = fake_host();
        let base = std::time::Instant::now();

        scan_sessions_with_path_cache_at(home.path(), &host, &scan, &path_cache, base, None);
        assert_eq!(
            TEST_SELECTED_GENERATION_VERSION.with(std::cell::Cell::get),
            Some(3)
        );
        write_plain_generation(home.path(), 4);

        scan_sessions_with_path_cache_at(
            home.path(),
            &host,
            &scan,
            &path_cache,
            base + std::time::Duration::from_secs(2),
            None,
        );
        assert_eq!(
            TEST_SELECTED_GENERATION_VERSION.with(std::cell::Cell::get),
            Some(3),
            "Active 2s scan may hit the live path index before its 2.5s TTL"
        );
        scan_sessions_with_path_cache_at(
            home.path(),
            &host,
            &scan,
            &path_cache,
            base + std::time::Duration::from_secs(4),
            None,
        );
        assert_eq!(
            TEST_SELECTED_GENERATION_VERSION.with(std::cell::Cell::get),
            Some(4),
            "the next Active scan after the 2.5s refresh deadline must discover v4"
        );

        write_plain_generation(home.path(), 5);
        scan_sessions_with_path_cache_at(
            home.path(),
            &host,
            &scan,
            &path_cache,
            base + std::time::Duration::from_secs(14),
            None,
        );
        assert_eq!(
            TEST_SELECTED_GENERATION_VERSION.with(std::cell::Cell::get),
            Some(5),
            "Idle 10s polling naturally crosses the TTL and discovers v5 on its next scan"
        );
        assert_eq!(path_cache.enumeration_count(), 3);
    }

    #[test]
    fn broken_generation_content_can_recover_without_path_reenumeration() {
        let home = make_home_timed("session-recovery", chrono::Utc::now().timestamp_millis());
        let session_dir = home.path().join("sessions/--tmp-proj--/session-recovery");
        let (_, generation_path) = log::generation_logs(&session_dir).pop().unwrap();
        let path_cache = log::GenerationPathCache::default();
        let scan = test_scan();
        let host = fake_host();
        std::fs::write(&generation_path, b"broken").unwrap();
        assert!(
            scan_sessions_with_path_cache(home.path(), &host, &scan, &path_cache, None).is_empty()
        );
        let enum_after_failure = path_cache.enumeration_count();

        let valid = "{\"type\":\"session\",\"version\":3,\"id\":\"session-recovery\",\"cwd\":\"/tmp/proj\"}\n{\"type\":\"turn/end\",\"seq\":2,\"data\":{\"reason\":{\"kind\":\"completed\"}}}\n";
        let frame = zstd::stream::encode_all(valid.as_bytes(), 3).unwrap();
        std::fs::write(&generation_path, frame).unwrap();
        let recovered = scan_sessions_with_path_cache(home.path(), &host, &scan, &path_cache, None);

        assert_eq!(recovered.len(), 1, "文件内容修复后 L2 缓存失效并恢复出卡");
        assert_eq!(
            path_cache.enumeration_count(),
            enum_after_failure,
            "修复同一路径的文件不需重枚举目录"
        );
    }

    #[test]
    fn parse_failure_entry_survives_retain_and_is_not_reparsed() {
        // 评审 R4 回归锁：解析失败缓存为 None 的条目也是有效缓存（mtime/size
        // 未变 ⇒ 下轮免重读）。若 None 条目不参与 live_logs 保活，retain_existing
        // 当轮逐出 → 窗内损坏/0 字节文件每轮重复读取解压，L2 对解析失败失效
        let now = chrono::Utc::now().timestamp_millis();
        let home = make_home_timed("session-broken", now);
        let dir = home.path().join("sessions/--tmp-proj--/session-broken");
        let (_, gen) = log::generation_logs(&dir).pop().unwrap();
        std::fs::write(&gen, b"not-a-zstd-file").unwrap(); // 覆写为非法字节，mtime 即刻 fresh
        let host = fake_host();
        let scan = test_scan();
        TEST_DIGEST_CALLS.with(|c| c.set(0));
        assert!(
            scan_sessions(home.path(), &host, &scan, None).is_empty(),
            "解析失败不出卡"
        );
        let second = scan_sessions(home.path(), &host, &scan, None);
        assert!(second.is_empty(), "两轮均不出卡");
        TEST_DIGEST_CALLS.with(|c| {
            assert_eq!(
                c.get(),
                1,
                "第二轮应命中 None 缓存条目，不得重复读取解析失败文件"
            );
        });
    }

    /// 造一个带显式事件 time 的隔离 dsh home（单会话，completed 收尾）
    fn make_home_timed(session_id: &str, event_time_ms: i64) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let sess = dir.path().join("sessions/--tmp-proj--").join(session_id);
        std::fs::create_dir_all(&sess).unwrap();
        let frame = zstd::stream::encode_all(
            format!(
                "{{\"type\":\"session\",\"version\":3,\"id\":\"{sid}\",\"cwd\":\"/tmp/proj\",\"createdAt\":1000,\"isSeeded\":false}}\n{{\"type\":\"turn/end\",\"seq\":2,\"time\":{t},\"data\":{{\"reason\":{{\"kind\":\"completed\"}}}}}}\n",
                sid = session_id,
                t = event_time_ms
            )
            .as_bytes(),
            3,
        )
        .unwrap();
        std::fs::write(sess.join("session.v3.jsonl.zstd"), &frame).unwrap();
        dir
    }

    /// 持有同一把全局锁，并在断言 panic 时恢复安装前归属器。
    struct AttributorTestGuard {
        previous:
            Option<std::sync::Arc<dyn crate::services::dsh_control::instances::InstanceAttributor>>,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl AttributorTestGuard {
        fn acquire() -> Self {
            let lock = ATTRIBUTOR_TEST_LOCK
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let previous = INSTANCE_ATTRIBUTOR
                .read()
                .unwrap_or_else(|p| p.into_inner())
                .clone();
            Self {
                previous,
                _lock: lock,
            }
        }
    }

    impl Drop for AttributorTestGuard {
        fn drop(&mut self) {
            *INSTANCE_ATTRIBUTOR
                .write()
                .unwrap_or_else(|p| p.into_inner()) = self.previous.take();
        }
    }

    struct TestHost(std::process::Child);

    impl TestHost {
        fn id(&self) -> u32 {
            self.0.id()
        }

        fn stop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    impl Drop for TestHost {
        fn drop(&mut self) {
            self.stop();
        }
    }

    /// roots 会随活体发现变化；失去可信归属或多义时，不返回该 home 的 root。
    #[derive(Default)]
    struct DynamicRootAttributor {
        roots: std::sync::RwLock<Vec<(std::path::PathBuf, u32, String)>>,
    }

    impl crate::services::dsh_control::instances::InstanceAttributor for DynamicRootAttributor {
        fn verified_instance_for_home(&self, home: &std::path::Path) -> Option<String> {
            let roots = self.roots.read().unwrap();
            let mut matching = roots.iter().filter(|(root, _, _)| root == home);
            let first = matching.next()?;
            matching.next().is_none().then(|| first.2.clone())
        }

        fn attributed_scan_roots(&self) -> Vec<(std::path::PathBuf, u32, String)> {
            let roots = self.roots.read().unwrap();
            roots
                .iter()
                .filter(|(home, _, _)| {
                    roots.iter().filter(|(other, _, _)| other == home).count() == 1
                })
                .cloned()
                .collect()
        }
    }

    #[test]
    fn unknown_single_host_still_emits_default_home_card() {
        let _attributor_guard = AttributorTestGuard::acquire();
        let home = make_home_timed(
            "session-unknown-single-host",
            chrono::Utc::now().timestamp_millis(),
        );
        let mut host = fake_host();
        host.pid = 41004;
        // 生产会装配归属器；尚无可信 root 的未知单宿主仍须保留默认 home 只读兼容卡。
        set_dsh_instance_attributor(std::sync::Arc::new(DynamicRootAttributor::default()));
        let cards = get_dsh_sessions_at(home.path(), std::slice::from_ref(&host));
        assert_eq!(cards.len(), 1, "未知单宿主应出一张兼容卡，不能空集合通过");
        assert_eq!(cards[0].id, "session-unknown-single-host");
        assert_eq!(cards[0].pid, 41004, "兼容卡归属唯一运行宿主");
        assert_eq!(cards[0].dsh_instance_id, None, "未知归属不得编造实例 ID");
    }

    #[test]
    fn default_home_with_ambiguous_owners_does_not_borrow_custom_host_pid() {
        let _attributor_guard = AttributorTestGuard::acquire();
        let now = chrono::Utc::now().timestamp_millis();
        let home_a = make_home_timed("session-ambiguous-a", now);
        let home_b = make_home_timed("session-unambiguous-b", now);
        let mut host_a = fake_host();
        host_a.pid = 41001;
        let mut host_b = fake_host();
        host_b.pid = 41002;
        let mut other_owner_a = fake_host();
        other_owner_a.pid = 41003;
        // 同一默认 home 有两个归属；符合生产归属器契约，仅 B 留在扫描 roots。
        set_dsh_instance_attributor(std::sync::Arc::new(DynamicRootAttributor {
            roots: std::sync::RwLock::new(vec![
                (
                    home_a.path().to_path_buf(),
                    host_a.pid,
                    "inst-a-desktop".into(),
                ),
                (
                    home_a.path().to_path_buf(),
                    other_owner_a.pid,
                    "inst-a-web".into(),
                ),
                (home_b.path().to_path_buf(), host_b.pid, "inst-b".into()),
            ]),
        }));
        // 故意让 B 排第一，捕获默认 home 回退误用 processes.first()。
        let cards = get_dsh_sessions_at(home_a.path(), &[host_b, host_a, other_owner_a]);
        assert!(
            cards.iter().all(|s| s.id != "session-ambiguous-a"),
            "默认 home 归属多义时不得任取其他宿主 PID，实际 {:?}",
            cards
                .iter()
                .map(|s| (&s.id, s.pid, &s.dsh_instance_id))
                .collect::<Vec<_>>()
        );
        assert!(cards.iter().any(|s| s.id == "session-unambiguous-b"
            && s.pid == 41002
            && s.dsh_instance_id.as_deref() == Some("inst-b")));
    }

    /// 审查 I4①：归属钩子接线后 DSH 卡片携带已核验实例 ID；未装配/拆除 → None。
    /// 假归属器按 home 作用域返回（不影响并行测试的其他临时 home）。
    /// R03（复审 P1）回归锁：归属器枚举非全局 home 扫描根——自定义 B home 的
    /// 卡片出板且带 B 实例 ID、宿主 pid 归属正确；pid 不在 processes = B 未运行
    /// → 无卡。
    /// R03（复审 P1）验收：**真实发现入口 → 聚合出卡**——spawn 真实 node 宿主
    /// 进程（cmdline 带 dsh+web 令牌），find_dsh_processes 收集全部（不截断首项），
    /// 聚合（注入默认 home 隔离真实数据）按可信 root 的 PID 对位出卡；进程顺序
    /// 置换不改变归属；A 消失后 A 卡不再出现。
    #[test]
    fn real_discovery_feeds_multi_instance_aggregation() {
        let _attributor_guard = AttributorTestGuard::acquire();
        use std::process::{Command, Stdio};
        // 两个真实 node 宿主进程（长驻，cmdline 含 dsh+web 令牌）
        let node = std::env::var("NODE_BIN").unwrap_or_else(|_| "node".into());
        let spawn_host = || {
            Command::new(&node)
                .args(["-e", "setInterval(()=>{},1000)"])
                // 令牌放 `--` 之后的 argv（node 不解析为选项；进程存活且
                // cmdline 含 dsh+web 二令牌供发现判定）
                .args(["--", "dsh", "web"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("node 可启动")
        };
        let mut host_a = TestHost(spawn_host());
        let host_b = TestHost(spawn_host());
        std::thread::sleep(std::time::Duration::from_millis(300)); // 等 ps 可见
        let mut system = sysinfo::System::new();
        // cmd 信息必须显式收集（nothing() 不含 cmd——与适配器生产刷新同口径）
        system.refresh_processes_specifics(
            sysinfo::ProcessesToUpdate::All,
            true,
            sysinfo::ProcessRefreshKind::nothing().with_cmd(sysinfo::UpdateKind::Always),
        );
        let discovered = find_dsh_processes(&system);
        let pids: Vec<u32> = discovered.iter().map(|p| p.pid).collect();
        assert!(
            pids.contains(&host_a.id()) && pids.contains(&host_b.id()),
            "发现必须收集全部宿主（A/B 均在列），实际: {pids:?}"
        );

        // 两个 temp home（A=默认、B=自定义），各挂一个会话目录
        let temp = tempfile::tempdir().unwrap();
        let default_home = temp.path().join("default");
        let custom_b = temp.path().join("custom-b");
        for (home, sid) in [(&default_home, "session-a"), (&custom_b, "session-b")] {
            let dir = home.join("sessions/project").join(sid);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("session.jsonl"),
                format!(
                    r#"{{"id":"{sid}"}}
"#
                ),
            )
            .unwrap();
        }
        let pid_a = host_a.id();
        let pid_b = host_b.id();
        let attributor = std::sync::Arc::new(DynamicRootAttributor {
            roots: std::sync::RwLock::new(vec![
                (default_home.clone(), pid_a, "inst-a".into()),
                (custom_b.clone(), pid_b, "inst-b".into()),
            ]),
        });
        set_dsh_instance_attributor(attributor.clone());

        // 场景 1：A/B 并存（进程顺序置换——B 在前）。
        let mut procs = discovered.clone();
        procs.reverse(); // 顺序置换：first = B，若首项截断/错位即失败
        let cards = get_dsh_sessions_at(&default_home, &procs);
        let a_card = cards
            .iter()
            .find(|s| s.dsh_instance_id.as_deref() == Some("inst-a"))
            .expect("A 卡必须出板");
        let b_card = cards
            .iter()
            .find(|s| s.dsh_instance_id.as_deref() == Some("inst-b"))
            .expect("B 卡必须出板（不得被首项截断）");
        assert_eq!(
            a_card.pid, pid_a,
            "A 卡 pid 归属 A 宿主（默认 home 不附 B PID）"
        );
        assert_eq!(b_card.pid, pid_b, "B 卡 pid 归属 B 宿主");

        // A 真退出后重跑发现；roots 同步失去 A，保留其新鲜历史文件。
        host_a.stop();
        system.refresh_processes_specifics(
            sysinfo::ProcessesToUpdate::All,
            true,
            sysinfo::ProcessRefreshKind::nothing().with_cmd(sysinfo::UpdateKind::Always),
        );
        let procs_b = find_dsh_processes(&system);
        assert!(
            !procs_b.iter().any(|p| p.pid == pid_a),
            "A 已从真实发现消失"
        );
        assert!(procs_b.iter().any(|p| p.pid == pid_b), "B 仍在真实发现中");
        attributor
            .roots
            .write()
            .unwrap()
            .retain(|(_, pid, _)| *pid != pid_a);
        let cards = get_dsh_sessions_at(&default_home, &procs_b);
        assert!(
            cards.iter().all(|s| s.id != "session-a"),
            "默认 home A 同时从 processes/roots 消失后不得借 B PID 出卡，实际 {:?}",
            cards
                .iter()
                .map(|s| (&s.id, s.pid, &s.dsh_instance_id))
                .collect::<Vec<_>>()
        );
        assert!(
            cards.iter().any(|s| s.id == "session-b"
                && s.pid == pid_b
                && s.dsh_instance_id.as_deref() == Some("inst-b")),
            "B 照常出卡"
        );
        // TestHost / AttributorTestGuard 在正常返回与 panic 时均回收现场。
    }

    #[test]
    fn attributed_scan_roots_extend_cards_to_custom_instance_homes() {
        let _attributor_guard = AttributorTestGuard::acquire();
        use crate::services::dsh_control::instances::InstanceAttributor;
        struct MultiRootAttributor {
            root_a: std::path::PathBuf,
            root_b: std::path::PathBuf,
            pid_b: u32,
        }
        impl InstanceAttributor for MultiRootAttributor {
            fn verified_instance_for_home(&self, home: &std::path::Path) -> Option<String> {
                if home == self.root_a {
                    Some("inst-a".into())
                } else if home == self.root_b {
                    Some("inst-b".into())
                } else {
                    None
                }
            }
            fn attributed_scan_roots(&self) -> Vec<(std::path::PathBuf, u32, String)> {
                vec![
                    (self.root_a.clone(), 41001, "inst-a".into()),
                    (self.root_b.clone(), self.pid_b, "inst-b".into()),
                ]
            }
        }
        let home_b = make_home_timed(
            "session-r03-b",
            chrono::Utc::now().timestamp_millis() - 60_000,
        );
        let root_b = home_b.path().to_path_buf();
        let default_home = tempfile::tempdir().unwrap();
        // 宿主进程 pid 必须在 processes 里才能出卡
        let mut host_b = fake_host();
        host_b.pid = 424_242;
        set_dsh_instance_attributor(std::sync::Arc::new(MultiRootAttributor {
            root_a: std::path::PathBuf::from("/nonexistent-a"),
            root_b: root_b.clone(),
            pid_b: 424_242,
        }));
        let cards = get_dsh_sessions_at(default_home.path(), std::slice::from_ref(&host_b));
        let b_card = cards
            .iter()
            .find(|s| s.dsh_instance_id.as_deref() == Some("inst-b"));
        assert!(b_card.is_some(), "B home 的卡片必须出板且带 B 实例 ID");
        assert_eq!(b_card.unwrap().pid, 424_242, "卡片 pid 归属 B 宿主进程");
        // 拆除后以有真实会话的 B home 作为默认根，验证旧兼容扫描确实出卡。
        clear_dsh_instance_attributor();
        let cards = get_dsh_sessions_at(&root_b, std::slice::from_ref(&host_b));
        assert_eq!(cards.len(), 1, "拆除归属器后仍须保留默认 home 的只读卡");
        assert_eq!(cards[0].id, "session-r03-b");
        assert_eq!(cards[0].pid, 424_242);
        assert_eq!(cards[0].dsh_instance_id, None, "拆除后不再声明实例归属");
    }

    #[test]
    fn dsh_cards_carry_verified_instance_id_when_attributor_installed() {
        let _attributor_guard = AttributorTestGuard::acquire();
        use crate::services::dsh_control::instances::InstanceAttributor;
        struct ScopedAttributor(std::path::PathBuf, &'static str);
        impl InstanceAttributor for ScopedAttributor {
            fn verified_instance_for_home(&self, home: &std::path::Path) -> Option<String> {
                if home == self.0 {
                    Some(self.1.to_string())
                } else {
                    None
                }
            }
        }
        let home = make_home_timed(
            "session-inst",
            chrono::Utc::now().timestamp_millis() - 60_000,
        );
        let host = fake_host();
        // 未装配：卡片不带实例 ID。
        let cards = get_dsh_sessions_in(home.path(), std::slice::from_ref(&host));
        assert_eq!(cards.len(), 1);
        assert!(
            cards[0].dsh_instance_id.is_none(),
            "未装配归属器时卡片不得带实例 ID"
        );
        // 装配（仅本 home 作用域）：卡片带已核验实例 ID。
        set_dsh_instance_attributor(std::sync::Arc::new(ScopedAttributor(
            home.path().to_path_buf(),
            "inst-verified",
        )));
        let cards = get_dsh_sessions_in(home.path(), std::slice::from_ref(&host));
        assert_eq!(cards.len(), 1);
        assert_eq!(
            cards[0].dsh_instance_id.as_deref(),
            Some("inst-verified"),
            "接线后卡片必须携带已核验实例 ID"
        );
        // 拆除：恢复全局 None（并行测试零影响）。
        clear_dsh_instance_attributor();
        let cards = get_dsh_sessions_in(home.path(), &[host]);
        assert!(cards[0].dsh_instance_id.is_none());
    }

    #[test]
    fn sessions_outside_card_window_do_not_emit() {
        // 出现周期（对齐 zcode 24h 窗口，用户 2026-09-14 验收裁决）：超窗历史
        // 会话不主动上板。窗口口径 = 代际文件 mtime（AGENTS.md L3-4 预过滤的
        // 判定依据，事件 time 可以更老——mtime 新说明文件刚被 dsh 触碰过）
        let now = chrono::Utc::now().timestamp_millis();
        let old_home = make_home_timed("session-old", now - 25 * 3600 * 1000);
        // 事件 time 超窗 25h，但把代际文件 mtime 也拨到 25h 前（真实历史会话形态）
        let dir = old_home.path().join("sessions/--tmp-proj--/session-old");
        let (_, gen) = log::generation_logs(&dir).pop().unwrap();
        filetime::set_file_mtime(
            &gen,
            filetime::FileTime::from_unix_time((now - 25 * 3600 * 1000) / 1000, 0),
        )
        .unwrap();
        let fresh_home = make_home_timed("session-fresh", now - 3600 * 1000);
        let host = fake_host();
        assert!(
            scan_sessions(old_home.path(), &host, &test_scan(), None).is_empty(),
            "超窗历史会话不出卡"
        );
        assert_eq!(
            scan_sessions(fresh_home.path(), &host, &test_scan(), None).len(),
            1,
            "窗内会话出卡"
        );
    }

    #[test]
    fn cold_scan_skips_stale_digest_and_cache_hit_exception_works() {
        // R2（AGENTS.md L3-4）：冷缓存下超窗文件不得被打开/解压——行为证明：
        // 超窗会话的日志写成非法 zstd 字节（若被打开，build_digest 只是失败，
        // 无法区分；改用独占方式——将超窗文件替换为 FIFO 不可行，测试环境用
        // chmod 000 目录替代：文件在不可读目录下，若预过滤生效 scan 不触它，
        // 不会产生任何权限错误日志路径；直接断言=出卡结果不受影响 + 超窗无卡）
        let now = chrono::Utc::now().timestamp_millis();
        let home = make_home_timed("session-fresh", now - 3600 * 1000);
        // 再造一个超窗会话，其目录置为不可读（打开必失败）
        let stale_dir = home.path().join("sessions/--tmp-proj--/session-stale");
        std::fs::create_dir_all(&stale_dir).unwrap();
        std::fs::write(
            stale_dir.join("session.v3.jsonl.zstd"),
            zstd::stream::encode_all(
                format!(
                    "{{\"type\":\"session\",\"version\":3,\"id\":\"session-stale\",\"cwd\":\"/tmp/proj\",\"createdAt\":1,\"isSeeded\":false}}\n{{\"type\":\"turn/end\",\"seq\":2,\"time\":{}}}\n",
                    now - 48 * 3600 * 1000
                )
                .as_bytes(),
                3,
            )
            .unwrap(),
        )
        .unwrap();
        // 预过滤依据 mtime——把代际文件 mtime 拨回 48h 前
        let stale_gen = stale_dir.join("session.v3.jsonl.zstd");
        let old = filetime::FileTime::from_unix_time((now - 48 * 3600 * 1000) / 1000, 0);
        filetime::set_file_mtime(&stale_gen, old).unwrap();

        let host = fake_host();
        // 两次 scan 共用同一私有实例（缓存例外跨 scan 验证的前提）
        let scan = test_scan();
        TEST_DIGEST_CALLS.with(|c| c.set(0));
        let cards = scan_sessions(home.path(), &host, &scan, None);
        assert_eq!(cards.len(), 1, "仅窗内会话出卡");
        assert_eq!(cards[0].id, "session-fresh");
        // 机器证明（评审 Minor）：冷扫描只解析窗内 fresh 一次——超窗 stale 未被
        // 打开/解压（本线程计数=1 而非 2）
        TEST_DIGEST_CALLS.with(|c| {
            assert_eq!(
                c.get(),
                1,
                "冷扫描应只解析 fresh 一次，超窗文件不进 build_digest"
            );
        });
        // 缓存例外回归锁：超窗但曾解析过（缓存命中）→ 仍参与出卡。
        // 第一次 scan 预过滤跳过了 stale（缓存里没有），手动向同一实例注入
        // 一条（键=48h 前 mtime，与 peek 比对键一致），再扫应例外出卡
        scan.parse(&stale_gen, build_digest);
        TEST_DIGEST_CALLS.with(|c| c.set(0));
        let cards2 = scan_sessions(home.path(), &host, &scan, None);
        let ids: Vec<String> = cards2.iter().map(|c| c.id.clone()).collect();
        assert_eq!(
            cards2.len(),
            2,
            "缓存命中的超窗会话应例外出卡，实得 {:?}",
            ids
        );
        assert!(ids.iter().any(|i| i == "session-stale"));
        // 例外路径同样零新增解析：stale 走 peek 缓存命中，fresh 未变化
        TEST_DIGEST_CALLS.with(|c| {
            assert_eq!(
                c.get(),
                0,
                "第二次扫描应全缓存命中（含超窗例外），零 build_digest 调用"
            );
        });
    }

    #[test]
    fn take_recent_keeps_latest_and_truncates() {
        // 活跃度倒序 + LIMIT 截断（纯函数，对齐 zcode ORDER BY time_updated DESC LIMIT）
        let mk = |id: &str| Session {
            id: id.into(),
            agent_type: AgentType::Dsh,
            project_name: "p".into(),
            project_path: String::new(),
            title: None,
            git_branch: None,
            github_url: None,
            status: SessionStatus::Idle,
            last_message: None,
            last_message_role: None,
            last_message_subagent_report: false,
            flap_from_subagent_activity: false,
            last_activity_at: String::new(),
            pid: 1,
            cpu_usage: 0.0,
            active_subagent_count: 0,
            form: ProcessForm::App,
            jump_supported: true,
            unread: false,
            turn_termination: crate::session::TurnTermination::Unknown,
            unread_turned_green_at_ms: None,
            dsh_instance_id: None,
            dsh_subagent: None,
            pending_object_id: None,
            status_uncertain: None,
            status_reason: None,
        };
        let cards = vec![(100, mk("old")), (300, mk("new")), (200, mk("mid"))];
        let out = take_recent(cards, 2);
        assert_eq!(out.len(), 2, "LIMIT 截断");
        assert_eq!(out[0].id, "new", "活跃度最高者在前");
        assert_eq!(out[1].id, "mid");
    }

    #[test]
    fn digest_invalidates_when_log_appends() {
        // 追加一帧（size 变化）→ 缓存必须失效：completed → error，Finished → Waiting
        let home = make_home(
            "{\"type\":\"turn/start\",\"seq\":4,\"data\":{}}\n\
             {\"type\":\"turn/end\",\"seq\":6,\"data\":{\"reason\":{\"kind\":\"completed\"}}}\n",
        );
        let host = fake_host();
        assert_eq!(
            scan_sessions(home.path(), &host, &test_scan(), None)[0].status,
            SessionStatus::Finished
        );
        let dir = home.path().join("sessions/--tmp-proj--/session-abc");
        let (_, gen) = log::generation_logs(&dir).pop().unwrap();
        let mut bytes = std::fs::read(&gen).unwrap();
        bytes.extend_from_slice(
            &zstd::stream::encode_all(
                b"{\"type\":\"turn/end\",\"seq\":9,\"data\":{\"reason\":{\"kind\":\"error\"}}}\n"
                    .as_slice(),
                3,
            )
            .unwrap(),
        );
        std::fs::write(&gen, &bytes).unwrap();
        let cards = scan_sessions(home.path(), &host, &test_scan(), None);
        assert_eq!(
            cards[0].status,
            SessionStatus::Waiting,
            "追加 error 帧后应重扫"
        );
    }

    // ===== R03-2（2026-11-27）：回合结束证据 =====
    //
    // dsh 的 `turn/end.reason.kind` 是宿主写下的事实，直接映射：
    // `completed|max-tokens → Completed`、`aborted → Aborted`、
    // `error|interrupted → Failed`；无 turn/end → `Unknown`。

    /// `aborted` vs `completed`：同为出卡会话，证据必须分开。
    #[test]
    fn turn_termination_dsh_aborted_vs_completed() {
        use crate::session::TurnTermination;

        let run_case = |tag: &str, events: &str| {
            let home = make_home(events);
            let host = fake_host();
            let cards = scan_sessions(home.path(), &host, &test_scan(), None);
            assert_eq!(cards.len(), 1, "{tag}：应出卡");
            (cards[0].status.clone(), cards[0].turn_termination)
        };

        let (completed_status, completed) = run_case(
            "completed",
            "{\"type\":\"turn/start\",\"seq\":4,\"data\":{}}\n\
             {\"type\":\"turn/end\",\"seq\":6,\"data\":{\"reason\":{\"kind\":\"completed\"}}}\n",
        );
        assert_eq!(
            completed_status,
            SessionStatus::Finished,
            "前提：completed 收尾仍判 Finished（颜色语义不改）"
        );
        assert_eq!(
            completed,
            TurnTermination::Completed,
            "end_kind=completed 是宿主报告的回合完成"
        );

        let (aborted_status, aborted) = run_case(
            "aborted",
            "{\"type\":\"turn/start\",\"seq\":4,\"data\":{}}\n\
             {\"type\":\"turn/end\",\"seq\":6,\"data\":{\"reason\":{\"kind\":\"aborted\"}}}\n",
        );
        assert_eq!(
            aborted_status,
            SessionStatus::Idle,
            "前提：aborted 仍判 Idle（用户取消不点红，颜色语义不改）"
        );
        assert_eq!(
            aborted,
            TurnTermination::Aborted,
            "end_kind=aborted 不得冒充 Completed"
        );

        let (_, failed) = run_case(
            "error",
            "{\"type\":\"turn/start\",\"seq\":4,\"data\":{}}\n\
             {\"type\":\"turn/end\",\"seq\":6,\"data\":{\"reason\":{\"kind\":\"error\"}}}\n",
        );
        assert_eq!(
            failed,
            TurnTermination::Failed,
            "end_kind=error 是宿主报告的回合失败"
        );

        // 无 turn/end（仅 turn/start 且 lock=Unknown 静默未超阈 → Processing）：
        // 无结束事实 → Unknown
        let (_, no_end) = run_case(
            "no-end",
            "{\"type\":\"turn/start\",\"seq\":4,\"data\":{}}\n",
        );
        assert_eq!(
            no_end,
            TurnTermination::Unknown,
            "无 turn/end → 无结束证据（Unknown）"
        );
    }

    /// P1-3：`roots` 为空且**多个**宿主进程在场时，不得用 `processes.first()`
    /// 给默认 home 贴任何 PID。
    ///
    /// 为什么这是安全相关：`roots` 为空有两种含义——「唯一未知宿主」和「多宿主
    /// 但一个都没核验」。前者回退是既有产品语义（无选择时的只读兼容卡）；后者
    /// 回退等于凭进程表顺序编造归属，卡片上的 pid 又会被写路径当成线索。
    /// 这里用真实会话文件 + 多进程表把二者区分开。
    #[test]
    fn default_home_does_not_borrow_a_pid_when_multiple_hosts_are_unattributed() {
        let _attributor_guard = AttributorTestGuard::acquire();
        use crate::services::dsh_control::instances::InstanceAttributor;

        /// 归属器在场但**一个实例都认不出来**（roots 为空）。
        struct NothingVerified;
        impl InstanceAttributor for NothingVerified {
            fn verified_instance_for_home(&self, _home: &std::path::Path) -> Option<String> {
                None
            }
            fn attributed_scan_roots(&self) -> Vec<(std::path::PathBuf, u32, String)> {
                Vec::new()
            }
        }

        let home = make_home_timed(
            "session-p13",
            chrono::Utc::now().timestamp_millis() - 60_000,
        );
        // 多宿主：两个进程都在表里，归属器一个都不认。
        let mut host_a = fake_host();
        host_a.pid = 5_101;
        let mut host_b = fake_host();
        host_b.pid = 5_102;
        set_dsh_instance_attributor(std::sync::Arc::new(NothingVerified));

        let cards = get_dsh_sessions_at(home.path(), &[host_a.clone(), host_b.clone()]);
        assert!(
            cards.is_empty(),
            "多宿主且无核验归属时不得借任一 PID 出卡（不猜测归属）；实际 {} 张，pid={:?}",
            cards.len(),
            cards.iter().map(|c| c.pid).collect::<Vec<_>>()
        );

        // 对照：**唯一**宿主时保留只读兼容卡（既有产品语义，pid 就是那唯一一个）。
        let cards = get_dsh_sessions_at(home.path(), std::slice::from_ref(&host_a));
        assert_eq!(
            cards.len(),
            1,
            "唯一未知宿主的只读兼容卡语义必须保留（否则单实例用户开局就见不到历史卡）"
        );
        assert_eq!(cards[0].pid, 5_101);
        assert_eq!(
            cards[0].dsh_instance_id, None,
            "未核验归属的兼容卡不得声明实例 ID"
        );
    }
}
