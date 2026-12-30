//! 普通 Windows dev 的原生文本发送运行策略（计划 Task 3–4）。
//!
//! 计划：`docs/engineering/plans/2026-12-10-codex-ordinary-dev-native-send.md`
//!
//! # 与 M1 / 专用 dev 的边界
//!
//! * **不用 M1 全局单例**：不调用 `codex_native_queue_identity::establish`，不写
//!   `NQ_RUNTIME`，不翻转 `candidate_enabled()`。M1 的票据、IPC 抢占、失败码、
//!   审计与读取范围逐字不变（红线）。
//! * **不用专用固定 A**：普通实例的卡可更换，因此许可按**动作**持有，每次只用
//!   已认证、已证明的那一张卡；不读专用 profile、不带专用端口/Cookie。
//! * **不用请求字段当授权**：`codexRoute`、启动参数里的线程 ID、监听端口号、单独
//!   的 Cargo feature 都不能构造本模块的许可。许可只来自：
//!   1. 本进程是 Windows debug 且编入 `windows-codex-ordinary-native-dev`；
//!   2. 启动装配时登记过本实例的启动代际与设置快照（`OrdinaryDevRuntime`）；
//!   3. 动作级绑定：从**认可的原始根**用真实 `ResolveApprovedA` 得到 `Expected`，
//!      再以 `VerifyBoundA` 复核。
//!
//! # 生命周期（设计「普通 offer 保存方案」）
//!
//! 持久部分复用 `codex_native_queue_ticket`（既有 DAO/字段），内存部分是本模块的
//! 有界 `OfferBook`：保存该原票对应的 `Expected`、reader scope、启动代际、设置
//! epoch 与对位信息。两者都对位才发布 offer；过期清理，满则拒绝且**不顶掉**活跃项。
//! 重启后内存 offer 清空 ⇒ 未登记普通票一律拒绝（不猜测、不重发）。已登记动作
//! 的核对只走持久证据原路（见 Task 4）。

#![cfg(all(
    any(windows, target_os = "macos"),
    any(feature = "codex-native-queue-core", all(debug_assertions, test))
))]

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::remote::codex_native_queue_reader::protocol::Expected;

/// 普通形态的逐能力准入纯策略（计划 Task 3）。
pub(crate) mod capability;
/// 普通形态的可信语义证据装载（计划 Task 3）。
pub(crate) mod evidence;
/// 普通形态的只读能力探测（计划 Task 3）。
pub(crate) mod probe;

// B1：写能力快照从策略模块 re-export（调用方与测试都按本模块路径引用）。
pub(crate) use capability::OrdinaryCapabilitySnapshot;

/// 单动作 offer 的存活上限（与既有 NQ 票一致：120s）。
pub(crate) const ORDINARY_OFFER_TTL_MS: i64 =
    crate::remote::codex_native_queue::NATIVE_QUEUE_TICKET_TTL_MS;

/// 测试夹具使用的中性设置 epoch（生产由设置快照提供）。
#[cfg(test)]
pub(crate) const SNAPSHOT_EPOCH_FOR_TESTS: u64 = 7;

/// 内存 offer 簿的容量上限（满则拒绝新动作，绝不顶掉活跃项）。
pub(crate) const MAX_ACTIVE_OFFERS: usize = 64;
/// 单 `(device_id, thread_id)` 最多保留的最新未消费 offer 数，超限时只淘汰同线程最旧项，
/// 避免单线程频繁刷新 `session-send-info` 占满全局簿从而饿死其他线程。
pub(crate) const MAX_OFFERS_PER_THREAD: usize = 4;

/// 普通实例的运行许可（**只由启动装配构造**，不从请求/环境单值构造）。
///
/// 字段全部是启动期一次性事实：编入特性、启动代际、设置快照 epoch 与实例标识。
#[derive(Debug)]
pub(crate) struct OrdinaryDevRuntime {
    /// 本进程启动代际（进程内单调，重启即变）。
    pub start_generation: u64,
    /// 设置快照 epoch（P0-3：真实设置写入成功时推进，旧 offer 随之失效）。
    settings_epoch: AtomicU64,
    /// 本实例实际 Store 的根标识（用于“普通账本来自本实例实际 Store”的对位）。
    ///
    /// 语义 = **规范化**后的主库父目录（可带 verbatim 前缀）。只用于身份/scope
    /// 摘要与诊断，**不得**当作读者资料根。
    pub store_root_id: String,
    /// 读者资料根 = 主库**原始**开库路径的父目录（P0-1）。
    ///
    /// 与 `store_root_id` 分存：读者侧 `StartupScope` 要求**原始文本逐字**对位，
    /// 用规范化父目录顶替会在 `check_startup_scope` 被 `InvalidRoots` 拒。
    pub reader_data_root: std::path::PathBuf,
    /// 认可的**原始** `.codex` 根（启动期一次性取证，不来自请求/argv）。
    ///
    /// 生产为 `~/.codex` 的原始文本；测试夹具为本用例隔离根下的 `.codex`。
    /// 与 `store_root_id` 一起构成按动作绑定的根对位事实。
    pub codex_home: std::path::PathBuf,
}

impl OrdinaryDevRuntime {
    /// 当前设置 epoch（签票/认票时读；设置写入成功会推进它）。
    pub(crate) fn settings_epoch(&self) -> u64 {
        self.settings_epoch.load(Ordering::SeqCst)
    }

    /// 推进设置 epoch 并撤销**未登记** offer（已登记动作走持久证据，不受影响）。
    ///
    /// 返回撤销条数。只清内存簿，不写账本、不删持久事实、不改道已登记动作。
    pub(crate) fn advance_settings_epoch(&self) -> usize {
        #[cfg(all(windows, feature = "codex-ordinary-native"))]
        let _stop = changing_stop_runtime();
        // **同一把簿锁内**推进 epoch 并清簿：否则「推进后、清簿前」新签的 offer
        // 会带着新 epoch 入簿却逃过本次撤销（老 offer 也可能在新 epoch 下残留）。
        let mut inner = book().lock().unwrap_or_else(|error| error.into_inner());
        self.settings_epoch.fetch_add(1, Ordering::SeqCst);
        let count = inner.entries.len();
        inner.entries.clear();
        count
    }
}

/// 一次已签发的普通 offer（内存簿条目）。
#[derive(Debug, Clone)]
pub(crate) struct OrdinaryOffer {
    /// 原票主键（与 `codex_native_queue_ticket.action_id` 逐字一致）。
    pub action_id: String,
    /// 原票摘要（服务端保存摘要，明文只在客户端）。
    pub digest: String,
    /// 已认证设备。
    pub device_id: String,
    /// 已证明的目标线程。
    pub thread_id: String,
    /// 读者期望描述（ResolveApprovedA 产物，按动作持有）。
    pub expected: Expected,
    /// 本次动作的**私有启动范围**（P0-1）：随每次 reader 调用显式下传，
    /// 不写全局槽（写全局会让两张卡相互覆盖）。
    pub startup: crate::remote::codex_native_queue_reader::process::StartupScope,
    /// 启动代际。
    pub start_generation: u64,
    /// 设置 epoch。
    pub settings_epoch: u64,
    /// 宿主代际（票上冻结值）。
    #[allow(dead_code)]
    pub host_generation: String,
    /// 包/CLI 版本（票上冻结值）。
    #[allow(dead_code)]
    pub package_version: String,
    #[allow(dead_code)]
    pub cli_version: String,
    /// 到期时间（毫秒，与既有 NQ 票同口径）。
    pub expires_at: i64,
    /// Task 3（B1）：签票时冻结的**真实观测**能力快照。
    ///
    /// POST 会在单飞锁内重观测并逐项比对；漂移 ⇒ 拒绝原票，不重签不重投。
    pub capability: capability::OrdinaryCapabilitySnapshot,
    /// 线程忙时仅允许入 Tuvis 本地队列（不直发 codex queue）。
    pub busy_local_only: bool,
}

impl OrdinaryOffer {
    fn matches(
        &self,
        device_id: &str,
        thread_id: &str,
        digest: &str,
        runtime: &OrdinaryDevRuntime,
        now: i64,
    ) -> bool {
        self.device_id == device_id
            && self.thread_id == thread_id
            && self.digest == digest
            && self.start_generation == runtime.start_generation
            && self.settings_epoch == runtime.settings_epoch()
            && self.expires_at > now
    }
}

/// 有界内存 offer 簿（单实例，按设备限量；满则拒绝新动作）。
#[derive(Default)]
struct OfferBookInner {
    entries: Vec<OrdinaryOffer>,
}

impl OfferBookInner {
    /// 清理过期项后插入；同 `(device_id, thread_id)` 超限时先淘汰最旧未消费项防饿死其他线程，
    /// 全局达到上限则 `false`（绝不顶掉其它线程活跃项）。
    fn insert(&mut self, offer: OrdinaryOffer, now: i64) -> bool {
        self.entries.retain(|entry| entry.expires_at > now);
        // 同一 actionId 不得重复占用（重签只允许替换同 id 的旧条目）。
        self.entries
            .retain(|entry| entry.action_id != offer.action_id);
        let same_thread_count = self
            .entries
            .iter()
            .filter(|entry| {
                entry.device_id == offer.device_id && entry.thread_id == offer.thread_id
            })
            .count();
        if same_thread_count >= MAX_OFFERS_PER_THREAD {
            if let Some(oldest_idx) = self.entries.iter().position(|entry| {
                entry.device_id == offer.device_id && entry.thread_id == offer.thread_id
            }) {
                self.entries.remove(oldest_idx);
            }
        }
        if self.entries.len() >= MAX_ACTIVE_OFFERS {
            return false;
        }
        self.entries.push(offer);
        true
    }

    fn take_matching(
        &mut self,
        device_id: &str,
        thread_id: &str,
        action_id: &str,
        digest: &str,
        runtime: &OrdinaryDevRuntime,
        now: i64,
    ) -> Option<OrdinaryOffer> {
        let index = self.entries.iter().position(|entry| {
            entry.action_id == action_id
                && entry.matches(device_id, thread_id, digest, runtime, now)
        })?;
        Some(self.entries.remove(index))
    }

    #[allow(dead_code)]
    fn get(&self, action_id: &str) -> Option<&OrdinaryOffer> {
        self.entries
            .iter()
            .find(|entry| entry.action_id == action_id)
    }

    #[allow(dead_code)]
    fn len_after_cleanup(&mut self, now: i64) -> usize {
        self.entries.retain(|entry| entry.expires_at > now);
        self.entries.len()
    }
}

/// 进程级运行态槽（与 M1 的 `NQ_RUNTIME` 完全分离）。
static ORDINARY_RUNTIME: OnceLock<Mutex<Option<Arc<OrdinaryDevRuntime>>>> = OnceLock::new();
static OFFER_BOOK: OnceLock<Mutex<OfferBookInner>> = OnceLock::new();
/// 进程内启动代际计数器（每次装配 +1；重启归零但进程已不同）。
static START_GENERATION: AtomicU64 = AtomicU64::new(1);

fn runtime_slot() -> &'static Mutex<Option<Arc<OrdinaryDevRuntime>>> {
    ORDINARY_RUNTIME.get_or_init(|| Mutex::new(None))
}

fn book() -> &'static Mutex<OfferBookInner> {
    OFFER_BOOK.get_or_init(|| Mutex::new(OfferBookInner::default()))
}

/// **唯一**的普通运行许可构造点：由 `lib.rs` 的 Windows debug 普通启动装配调用。
///
/// 只接受启动期事实；不接受请求、Cookie、环境变量里的线程 ID，也不读 Cargo
/// feature 名称本身（特性已由编译门决定本模块是否存在）。
/// **仅测试**的旧构造入口（不提供原始根时沿用根标识）。
///
/// 生产装配必须走 [`install_runtime_from_sources`]（它做完整根证明并显式给出
/// 原始读者根）；本函数只为既有测试夹具保留，**不**是生产构造点。
#[cfg(test)]
pub(crate) fn install_runtime(
    store_root_id: String,
    codex_home: std::path::PathBuf,
    settings_epoch: u64,
) -> Arc<OrdinaryDevRuntime> {
    install_runtime_with_reader_root(store_root_id, None, codex_home, settings_epoch)
}

/// 与 [`install_runtime`] 相同，但**显式给出读者原始根**（生产装配用）。
pub(crate) fn install_runtime_with_reader_root(
    store_root_id: String,
    reader_data_root: Option<std::path::PathBuf>,
    codex_home: std::path::PathBuf,
    settings_epoch: u64,
) -> Arc<OrdinaryDevRuntime> {
    #[cfg(all(windows, feature = "codex-ordinary-native"))]
    let _stop = changing_stop_runtime();
    let reader_data_root =
        reader_data_root.unwrap_or_else(|| std::path::PathBuf::from(&store_root_id));
    let runtime = Arc::new(OrdinaryDevRuntime {
        start_generation: START_GENERATION.fetch_add(1, Ordering::SeqCst),
        settings_epoch: AtomicU64::new(settings_epoch),
        store_root_id,
        reader_data_root,
        codex_home,
    });
    *runtime_slot()
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = Some(runtime.clone());
    runtime
}

/// P0-7：普通运行许可的**启动资格**（纯函数，便于逐项测试）。
///
/// 三项**同时**成立才允许装配：
/// 1. 编译期编入了**普通入口**特性（`windows-codex-ordinary-native-dev`）；
///    单凭 `windows-codex-native-core` 只编能力，**不授予**运行许可；
/// 2. 实际 identifier 是普通 Windows 实例（不是 M1/Mac 候选、不是专用 dev）；
/// 3. 候选互斥已判完（M1 候选未接管本次进程）。
///
/// 本函数**不**触碰 DB —— 资格不成立时调用方必须直接返回，绝不先访问惰性库。
pub(crate) fn startup_eligible(
    ordinary_feature_compiled: bool,
    identifier: &str,
    isolated_candidate: bool,
) -> bool {
    let not_windows_candidate = {
        #[cfg(windows)]
        {
            identifier != crate::candidate_guard::WINDOWS_NATIVE_QUEUE_IDENTIFIER
                && identifier != crate::candidate_guard::WINDOWS_CODEX_NATIVE_DEV_IDENTIFIER
        }
        #[cfg(not(windows))]
        {
            true
        }
    };
    ordinary_feature_compiled
        && !isolated_candidate
        && identifier != crate::candidate_guard::CANDIDATE_IDENTIFIER
        && not_windows_candidate
}

/// P0-7：**唯一**的启动装配入口——先判资格，只有资格成立才碰存量。
///
/// 与直接调 [`install_runtime_from_process`] 的差别：本函数把「资格判定」
/// 与「访问 Store」**分成两步**，并在资格不成立时**立即返回 `None`**，
/// 保证 `windows-codex-native-core` 单独编入的构建（`ordinary_feature_compiled == false`）
/// 或任何候选 identifier 下**绝不触碰惰性 DB**。
///
/// 返回 `(是否发生装配, 是否访问了 Store)`，供启动矩阵测试逐项断言。
pub(crate) fn startup_install_if_eligible(
    ordinary_feature_compiled: bool,
    identifier: &str,
    isolated_candidate: bool,
) -> StartupInstallOutcome {
    // 第一步：纯判定（不碰任何 IO）。
    if !startup_eligible(ordinary_feature_compiled, identifier, isolated_candidate) {
        return StartupInstallOutcome {
            installed: false,
            touched_store: false,
        };
    }
    // 第二步：资格成立才访问实际 Store。
    StartupInstallOutcome {
        installed: install_runtime_from_process().is_some(),
        touched_store: true,
    }
}

/// [`startup_install_if_eligible`] 的可观测结果（P0-7 启动矩阵断言用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StartupInstallOutcome {
    /// 是否真的登记了普通运行许可。
    pub installed: bool,
    /// 是否访问了实际 Store（惰性 DB）。
    pub touched_store: bool,
}

/// 一次启动装配所需的**已取得事实**（生产由进程状态取，测试由临时库/合成 home 取）。
///
/// 拆出这层只为让「从 `PRAGMA database_list.main` 取根」的生产逻辑可被真实临时库
/// 驱动（Task 2 Step 1）。**它本身不改变任何判定**：行为仍由
/// [`install_runtime_from_sources`] 逐字决定。
pub(crate) struct StartupSources<'a> {
    /// 已打开的实际 Store 主连接。
    pub conn: &'a rusqlite::Connection,
    /// **可信开库路径**（与 `database::connection` 的 `DB` 初始化同源）。
    ///
    /// 生产 = `app_data_home()/.tuvis/tuvis.db` 的原始文本；测试 = 临时库的原始
    /// 路径。GREEN 阶段它会成为 reader 的原始资料根（不再用规范父目录顶替）。
    pub raw_db_path: &'a std::path::Path,
    /// **原始**默认 `.codex` 根（不来自请求/argv）。
    pub codex_home: &'a std::path::Path,
}

/// 从给定事实装配普通运行许可（生产与测试共用的唯一内核）。
///
/// 返回 `None` = 根证明失败：不装配（fail-closed，绝不先装一个错根的许可
/// 再靠后续容错兜底）。
///
/// 证明顺序（Task 2 Step 3）：
/// 1. **原始开库路径**逐字词法：绝对盘符路径、无 `..`、无空串、无损 UTF-8；
/// 2. `PRAGMA database_list.main` 与原始路径**同一对象**（文本逐字，或文本
///    不同但句柄 FileId 相同——SQLite 的规范写法必须由可信开库原文反证）；
/// 3. 原始路径自身与**全部祖先**无重解析点（不裁前缀、不改大小写）；
/// 4. 读者资料根（原始父目录）与 `.codex` 根互不等于、互不包含、不经别名重合；
/// 5. 两根自身与全部祖先同样无重解析点。
///
/// 通过后：`reader_data_root` 保存**原始**父目录文本（供 `StartupScope` 逐字
/// 对位），`store_root_id` 保存规范化父目录（仅身份/scope 摘要用）。
pub(crate) fn install_runtime_from_sources(
    sources: StartupSources<'_>,
) -> Option<Arc<OrdinaryDevRuntime>> {
    use crate::remote::codex_native_queue_reader::protocol::{
        validate_platform_directory_path, validate_platform_file_path,
    };

    // ---- 1. 原始开库路径词法（无损 UTF-8 + 平台绝对路径 + 无上跳）----
    let raw_db_text = sources.raw_db_path.to_str()?;
    if !validate_platform_file_path(raw_db_text) {
        return None;
    }
    let reader_root = sources.raw_db_path.parent()?;
    let reader_root_text = reader_root.to_str()?;
    if !validate_platform_directory_path(reader_root_text) {
        return None;
    }
    let codex_home_text = sources.codex_home.to_str()?;
    // codex_home 与 DB 根执行**同等**词法校验（平台绝对路径、无上跳、无控制字符）。
    if !validate_platform_directory_path(codex_home_text) {
        return None;
    }

    // ---- 2. main 与原始路径必须是同一对象 ----
    //
    // 无论两种写法是否逐字相等，都要落到同一组**受控句柄**上取证：
    // * 主库必须是**普通文件**（非目录、非重解析点）；
    // * 该文件的最终句柄路径必须与 SQLite 报告的 main 逐字/归一一致；
    // * 文件身份（卷序列号 + FileIndex）必须在两次开句柄间稳定；
    // * 最终路径必须归属已证的原始父目录（不得跨根）。
    //
    // 文本相等分支**不能**跳过这些检查——`PRAGMA database_list` 给的只是路径
    // 文本，不证明随后重新打开的对象仍是 SQLite 已打开的那个。必须取实际句柄。
    let main_path = read_pragma_main_path(sources.conn)?;
    let main_proof =
        prove_store_main_object(sources.conn, &main_path, sources.raw_db_path, reader_root)?;

    // ---- 3. 原始路径与全部祖先无重解析点（两种 main 写法各自独立核验）----
    //
    // 顺序纪律：重解析检查先于任何跟随打开。SQLite 报告的写法在没有独立证明前
    // 也不能跳过（它可能指向别名目录）。
    if !root_chain_has_no_reparse(sources.raw_db_path) {
        return None;
    }
    if !root_chain_has_no_reparse(std::path::Path::new(&main_path)) {
        return None;
    }
    if !root_chain_has_no_reparse(reader_root) {
        return None;
    }
    if !root_chain_has_no_reparse(sources.codex_home) {
        return None;
    }

    // ---- 4. 两根互不等于、互不包含、不经别名重合 ----
    let reader_norm = normalize_root_text(reader_root_text);
    let codex_norm = normalize_root_text(codex_home_text);
    if reader_norm == codex_norm
        || reader_norm.starts_with(&format!("{codex_norm}\\"))
        || codex_norm.starts_with(&format!("{reader_norm}\\"))
    {
        return None;
    }
    // 别名（junction/短名/卷别名）重合：canonicalize 后仍不得交叉。
    let canonical_reader = std::fs::canonicalize(reader_root).ok()?;
    let canonical_codex = std::fs::canonicalize(sources.codex_home).ok()?;
    if canonical_reader == canonical_codex
        || canonical_reader.starts_with(&canonical_codex)
        || canonical_codex.starts_with(&canonical_reader)
    {
        return None;
    }
    if !canonical_reader.is_dir() || !canonical_codex.is_dir() {
        return None;
    }
    // 主库最终路径必须归属已证 Store 根（不裁前缀：用 canonical 归属判据）。
    if !main_proof.final_path.starts_with(&canonical_reader) {
        return None;
    }
    // 两根的目录对象身份必须可证且不同（防大小写/短名/卷别名重合）。
    let reader_dir_id = dir_object_identity(&canonical_reader)?;
    let codex_dir_id = dir_object_identity(&canonical_codex)?;
    if reader_dir_id == codex_dir_id {
        return None;
    }

    // 枚举/标量读取失败一律拒绝：不得用未经证明的默认事实（epoch=0）继续装配。
    let epoch = sources
        .conn
        .query_row("PRAGMA data_version", [], |row| row.get::<_, i64>(0))
        .ok()?;
    // 规范身份用**无损**转换（不得 to_string_lossy 造替换字符路径）。
    let store_root_id = canonical_reader.to_str()?.to_owned();
    Some(install_runtime_with_reader_root(
        store_root_id,
        Some(reader_root.to_path_buf()),
        sources.codex_home.to_path_buf(),
        epoch.max(0) as u64,
    ))
}

/// 读 `PRAGMA database_list` 的 `main` 路径；枚举中途出错即 `None`（不沿用半截结果）。
fn read_pragma_main_path(conn: &rusqlite::Connection) -> Option<String> {
    let mut statement = conn.prepare("PRAGMA database_list").ok()?;
    let mut rows = statement.query([]).ok()?;
    let mut main_path: Option<String> = None;
    loop {
        let row = rows.next().ok()?;
        let Some(row) = row else { break };
        let name: String = row.get(1).ok()?;
        if name == "main" {
            main_path = row.get::<_, Option<String>>(2).ok()?;
        }
    }
    main_path.filter(|value| !value.is_empty())
}

/// 主库对象证明（Task 2 Step 3）：**实际 SQLite 句柄** + 普通文件 + 最终路径 +
/// 稳定文件身份 + 根归属。
///
/// 关键：不能只比较「两次按路径重新打开」的对象——那只能证明路径当前指向同一
/// 文件，不能证明它就是 SQLite **连接实际打开**的那一个。这里先用
/// `SQLITE_FCNTL_WIN32_GET_HANDLE` 取底层句柄身份 `C`，再与可信开库原文打开
/// 的对象身份 `B` 交叉核对，并要求 `final_path(C)` 与 `final_path(B)` 一致。
struct StoreMainProof {
    /// 实际连接句柄的最终规范路径（`GetFinalPathNameByHandleW`）。
    final_path: std::path::PathBuf,
    /// `(volume_serial, file_index)`。
    identity: (u32, u64),
}

impl PartialEq for StoreMainProof {
    fn eq(&self, other: &Self) -> bool {
        self.identity == other.identity
    }
}

/// 取 SQLite 连接**实际打开**的主库句柄身份与最终路径。
///
/// 用 `SQLITE_FCNTL_MAINDB` 核对文件控制号指向 `main`，再
/// `SQLITE_FCNTL_WIN32_GET_HANDLE` 取底 VFS 句柄。取不到即 `None`（不可证）。
#[cfg(windows)]
fn actual_main_handle_proof(conn: &rusqlite::Connection) -> Option<StoreMainProof> {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, GetFinalPathNameByHandleW, BY_HANDLE_FILE_INFORMATION,
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_NAME_NORMALIZED,
    };

    // `SQLITE_FCNTL_MAINDB` 不保证被返回句柄支持；这里用**只读**文件控制取句柄，
    // 并要求返回的 HANDLE 有效。该调用不改连接状态、不写库。
    let mut raw: *mut std::ffi::c_void = std::ptr::null_mut();
    let rc = unsafe {
        rusqlite::ffi::sqlite3_file_control(
            conn.handle(),
            c"main".as_ptr(),
            rusqlite::ffi::SQLITE_FCNTL_WIN32_GET_HANDLE,
            (&mut raw as *mut *mut std::ffi::c_void).cast(),
        )
    };
    if rc != rusqlite::ffi::SQLITE_OK || raw.is_null() || raw == usize::MAX as *mut std::ffi::c_void
    {
        return None;
    }
    let handle = HANDLE(raw);
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(handle, &mut info) }.ok()?;
    // 实际连接对象本身不得是目录或重解析点（重解析点应在打开前已被拒）。
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
        || info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0
    {
        return None;
    }
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    if index == 0 || info.dwVolumeSerialNumber == 0 {
        return None;
    }
    let mut buffer = [0u16; 1024];
    let len = unsafe { GetFinalPathNameByHandleW(handle, &mut buffer, FILE_NAME_NORMALIZED) };
    if len == 0 || len as usize >= buffer.len() {
        return None;
    }
    let final_text = String::from_utf16(&buffer[..len as usize]).ok()?;
    if final_text.is_empty() {
        return None;
    }
    // 句柄是借用的（SQLite 持有），这里只读取、**不关闭**。
    let _ = handle;
    Some(StoreMainProof {
        final_path: std::path::PathBuf::from(final_text),
        identity: (info.dwVolumeSerialNumber, index),
    })
}

/// 对**可信开库原文**开一个受控句柄取证：先用 `FILE_FLAG_OPEN_REPARSE_POINT`
/// 打开（不跟随别名），再核普通文件属性、句柄最终路径与文件身份。
///
/// 句柄在函数内保持到全部字段读完；返回时释放（装配随后仍会复核原始链）。
#[cfg(windows)]
fn main_object_proof(path: &std::path::Path) -> Option<StoreMainProof> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, GetFinalPathNameByHandleW, BY_HANDLE_FILE_INFORMATION,
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_NAME_NORMALIZED, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };

    // 不跟随重解析点 + 不许删除共享（持有期内别人不能替换该名字）。
    let file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
        .ok()?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }.ok()?;
    // 名字本身是重解析点 / 是目录 ⇒ 不可证（在跟随之前就拒）。
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
        || info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0
    {
        return None;
    }
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    if index == 0 || info.dwVolumeSerialNumber == 0 {
        return None;
    }
    let mut buffer = [0u16; 1024];
    let len = unsafe {
        GetFinalPathNameByHandleW(
            HANDLE(file.as_raw_handle()),
            &mut buffer,
            FILE_NAME_NORMALIZED,
        )
    };
    if len == 0 || len as usize >= buffer.len() {
        return None;
    }
    let final_text = String::from_utf16(&buffer[..len as usize]).ok()?;
    if final_text.is_empty() {
        return None;
    }
    Some(StoreMainProof {
        final_path: std::path::PathBuf::from(final_text),
        identity: (info.dwVolumeSerialNumber, index),
    })
}

/// 见 [`StoreMainProof`]：把「实际连接对象」与「可信原文对象」交叉核对。
///
/// 任一步不可证（同义写法不符、实际句柄取不到、身份不一致、最终路径不一致、
/// 跨根）⇒ `None`。
fn prove_store_main_object(
    conn: &rusqlite::Connection,
    main_path: &str,
    raw_db_path: &std::path::Path,
    reader_root: &std::path::Path,
) -> Option<StoreMainProof> {
    // 语义词法：两种写法归一后必须同一路径文本（SQLite 会返回盘符规范写法）。
    if normalize_root_text(main_path) != normalize_root_text(raw_db_path.to_str()?) {
        return None;
    }
    // ① 实际连接句柄（唯一能证明「就是 SQLite 打开的那个对象」）。
    let actual = actual_main_handle_proof(conn)?;
    // ② 可信原文路径的受控句柄（不跟随重解析点）。
    let from_raw = main_object_proof(raw_db_path)?;
    if actual.identity != from_raw.identity {
        return None;
    }
    // ③ 两个句柄的最终路径必须是同一文件（按路径组件比较，不裁前缀）。
    if actual.final_path != from_raw.final_path {
        return None;
    }
    // ④ 归属：最终路径必须落在已证原始父目录内。
    let canonical_root = std::fs::canonicalize(reader_root).ok()?;
    if !from_raw.final_path.starts_with(&canonical_root) {
        return None;
    }
    Some(actual)
}

#[cfg(target_os = "macos")]
fn main_object_proof(path: &std::path::Path) -> Option<StoreMainProof> {
    use std::ffi::{CStr, OsStr};
    use std::os::unix::ffi::OsStrExt;
    if !root_chain_has_no_reparse(path) {
        return None;
    }
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return None;
    }
    let mut st = unsafe { std::mem::zeroed::<libc::stat>() };
    let stat_ok = unsafe { libc::fstat(fd, &mut st) } == 0;
    let mut buf = vec![0_u8; libc::PATH_MAX as usize];
    let path_ok = unsafe { libc::fcntl(fd, libc::F_GETPATH, buf.as_mut_ptr()) } == 0;
    unsafe { libc::close(fd) };
    if !stat_ok || !path_ok || (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
        return None;
    }
    let volume = st.st_dev as u32;
    let index = st.st_ino as u64;
    if volume == 0 || index == 0 {
        return None;
    }
    let final_c = unsafe { CStr::from_ptr(buf.as_ptr().cast()) };
    let final_path = std::path::PathBuf::from(OsStr::from_bytes(final_c.to_bytes()));
    Some(StoreMainProof {
        identity: (volume, index),
        final_path,
    })
}

/// 目录对象身份（`volume_serial, file_index`）；非目录/打不开/身份为 0 ⇒ `None`。
#[cfg(windows)]
fn dir_object_identity(path: &std::path::Path) -> Option<(u32, u64)> {
    use std::os::windows::fs::MetadataExt;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY,
    };

    use std::fs::OpenOptions;
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;

    let file = OpenOptions::new()
        .read(true)
        .share_mode(0x1 | 0x2 | 0x4)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if meta.file_attributes() & FILE_ATTRIBUTE_DIRECTORY.0 == 0 {
        return None;
    }
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }.ok()?;
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    (index != 0 && info.dwVolumeSerialNumber != 0).then_some((info.dwVolumeSerialNumber, index))
}

#[cfg(target_os = "macos")]
fn dir_object_identity(path: &std::path::Path) -> Option<(u32, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_DIRECTORY,
        )
    };
    if fd < 0 {
        return None;
    }
    let mut st = unsafe { std::mem::zeroed::<libc::stat>() };
    let ok = unsafe { libc::fstat(fd, &mut st) } == 0;
    unsafe { libc::close(fd) };
    if !ok || (st.st_mode & libc::S_IFMT) != libc::S_IFDIR {
        return None;
    }
    let volume = st.st_dev as u32;
    let index = st.st_ino as u64;
    (index != 0 && volume != 0).then_some((volume, index))
}

/// 路径文本归一（只用于**比较**）：统一分隔符、剥 verbatim 前缀、去尾分隔符、
/// 转小写。绝不用于生成对外路径。
fn normalize_root_text(value: &str) -> String {
    let mut text = value.trim().replace('/', "\\");
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        if !rest
            .get(..4)
            .is_some_and(|head| head.eq_ignore_ascii_case("UNC\\"))
        {
            text = rest.to_string();
        }
    } else if let Some(rest) = text.strip_prefix(r"\??\") {
        text = rest.to_string();
    }
    while text.len() > 3 && text.ends_with('\\') {
        text.pop();
    }
    text.to_lowercase()
}

/// 路径自身与**全部祖先**都不得带 `FILE_ATTRIBUTE_REPARSE_POINT`。
///
/// 逐祖先对**原始**路径调用属性查询（不 canonicalize——那会静默穿过 junction）。
/// 任一层缺失/不可读/带重解析点 ⇒ `false`（不可证即拒）。
#[cfg(target_os = "macos")]
fn actual_main_handle_proof(conn: &rusqlite::Connection) -> Option<StoreMainProof> {
    use std::ffi::{CStr, OsStr};
    use std::os::unix::ffi::OsStrExt;
    let db_path = conn.path()?;
    if db_path.is_empty() {
        return None;
    }
    let path = std::path::Path::new(db_path);
    if !root_chain_has_no_reparse(path) {
        return None;
    }
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return None;
    }
    let mut st = unsafe { std::mem::zeroed::<libc::stat>() };
    let stat_ok = unsafe { libc::fstat(fd, &mut st) } == 0;
    let mut buf = vec![0_u8; libc::PATH_MAX as usize];
    let path_ok = unsafe { libc::fcntl(fd, libc::F_GETPATH, buf.as_mut_ptr()) } == 0;
    unsafe { libc::close(fd) };
    if !stat_ok || !path_ok || (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
        return None;
    }
    let volume = st.st_dev as u32;
    let index = st.st_ino as u64;
    if volume == 0 || index == 0 {
        return None;
    }
    let final_c = unsafe { CStr::from_ptr(buf.as_ptr().cast()) };
    let final_path = std::path::PathBuf::from(OsStr::from_bytes(final_c.to_bytes()));
    Some(StoreMainProof {
        identity: (volume, index),
        final_path,
    })
}

/// 路径自身与全部祖先都不得是符号链接（macOS `symlink_metadata` 逐段检查）。
#[cfg(target_os = "macos")]
fn root_chain_has_no_reparse(path: &std::path::Path) -> bool {
    let mut any = false;
    for ancestor in path.ancestors() {
        if ancestor.as_os_str().is_empty() {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(ancestor) else {
            return false;
        };
        any = true;
        if meta.file_type().is_symlink() {
            return false;
        }
    }
    any
}

#[cfg(windows)]
fn root_chain_has_no_reparse(path: &std::path::Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

    let mut any = false;
    for ancestor in path.ancestors() {
        if ancestor.as_os_str().is_empty() {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(ancestor) else {
            return false;
        };
        any = true;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return false;
        }
    }
    any
}

/// 从**本进程实际 Store** 取根标识与设置 epoch，然后登记普通运行许可。
///
/// 只由 `lib.rs` 的普通 Windows debug 启动调用一次。取不到实际 Store 主库路径时
/// **不装配**（返回 `None`）——没有「普通账本来自本实例实际 Store」的对位，
/// 普通许可就不成立（设计 §3.2）。
pub(crate) fn install_runtime_from_process() -> Option<Arc<OrdinaryDevRuntime>> {
    let conn = crate::database::connection::DB
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    // 可信开库路径：与 `database::connection` 的 `DB` 初始化**同源**（同一
    // `app_data_home()` + 同一相对段），不是从环境变量另拼的第三份。
    let raw_db_path = crate::database::connection::app_data_home()
        .join(".tuvis")
        .join("tuvis.db");
    // 认可的原始 `.codex` 根：启动期一次性取证（不来自请求/argv）。
    let codex_home = dirs::home_dir()?.join(".codex");
    install_runtime_from_sources(StartupSources {
        conn: &conn,
        raw_db_path: &raw_db_path,
        codex_home: &codex_home,
    })
}

// Windows Stop snapshots the host recovery gate as well as runtime/settings
// generations. Mutating these facts and entering a Stop commit/first poll
// share this short lock. Never acquire DeviceStore or await under this lock.
#[cfg(all(windows, feature = "codex-ordinary-native"))]
static STOP_RUNTIME_CHANGE: std::sync::Mutex<u64> = std::sync::Mutex::new(1);
#[cfg(all(windows, feature = "codex-ordinary-native"))]
fn changing_stop_runtime() -> std::sync::MutexGuard<'static, u64> {
    let mut serial = STOP_RUNTIME_CHANGE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    *serial = serial.saturating_add(1);
    serial
}

#[cfg(all(windows, feature = "codex-ordinary-native"))]
pub(crate) fn stop239_runtime_stamp() -> Option<(u64, u64, u64)> {
    let serial = STOP_RUNTIME_CHANGE.try_lock().ok()?;
    let slot = runtime_slot().try_lock().ok()?;
    let r = slot.as_ref()?;
    (shared_write_gate_open() && *serial < u64::MAX)
        .then(|| (r.start_generation, r.settings_epoch(), *serial))
}
#[cfg(all(windows, feature = "codex-ordinary-native"))]
pub(crate) fn with_stop239_runtime<T>(
    expected: (u64, u64, u64),
    action: impl FnOnce() -> T,
) -> Option<T> {
    let serial = STOP_RUNTIME_CHANGE.try_lock().ok()?;
    let slot = runtime_slot().try_lock().ok()?;
    let r = slot.as_ref()?;
    if !shared_write_gate_open()
        || *serial == u64::MAX
        || (r.start_generation, r.settings_epoch(), *serial) != expected
    {
        return None;
    }
    drop(slot);
    Some(action())
}

/// 当前普通运行许可（未装配 = `None`：普通构建未编入或启动未装配时一律拒绝）。
pub(crate) fn runtime() -> Option<Arc<OrdinaryDevRuntime>> {
    runtime_slot()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
}

/// 清空运行许可与 offer 簿（仅测试与进程退出清理）。
#[allow(dead_code)]
pub(crate) fn reset_runtime() {
    #[cfg(all(windows, feature = "codex-ordinary-native"))]
    let _stop = changing_stop_runtime();
    *runtime_slot()
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = None;
    book()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .entries
        .clear();
}

/// 普通模式是否已装配（**运行态**事实，不等于能力在场）。
pub(crate) fn assembled() -> bool {
    runtime().is_some()
}

/// 由启动代际与 Store 根标识派生的稳定 scope 串（`ordinary-dev:<gen>:<digest>`）。
///
/// 只用启动期事实：不在请求路径上重新拼装其它来源。scope 用于票据/offer 对位，
/// 因此必须**重启即变**（启动代际变化）且与实例 Store 绑定（根标识进入摘要）。
pub(crate) fn scope_id_for(start_generation: u64, store_root_id: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    hash.update(b"tuvis/ordinary-dev-native-scope/v1\0");
    hash.update(start_generation.to_string().as_bytes());
    hash.update(b"\0");
    hash.update(store_root_id.as_bytes());
    let digest: String = hash
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("ordinary-dev:{start_generation}:{digest}")
}

/// 发布一张普通 offer（锁顺序：调用方先持 Store，再进本簿——见设计 §3.6）。
///
/// 返回 `false` = 簿满或已过期，调用方必须**不发布**成功投影。
pub(crate) fn publish_offer(offer: OrdinaryOffer, now: i64) -> bool {
    let mut inner = book().lock().unwrap_or_else(|error| error.into_inner());
    // **同一把簿锁内**复核 epoch：设置写入在「签票评估之后、本函数之前」推进过
    // epoch 时，这张带旧 epoch 的 offer 不得入簿（否则它会绕过撤销窗口生效）。
    let Some(runtime) = runtime() else {
        return false;
    };
    if offer.settings_epoch != runtime.settings_epoch() {
        return false;
    }
    inner.insert(offer, now)
}

/// 读取（不消费）某 action 的 offer（用于 GET 幂等投影 / 状态核对）。
#[allow(dead_code)]
pub(crate) fn peek_offer(action_id: &str) -> Option<OrdinaryOffer> {
    book()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(action_id)
        .cloned()
}

/// 认领（消费）某张 offer：同设备、同目标、同摘要、同代际、未过期，缺一即 `None`。
///
/// 这是 POST 的**同票认证**入口：消费成功后调用方才能把显式许可交给共用内核。
pub(crate) fn take_offer(
    device_id: &str,
    thread_id: &str,
    action_id: &str,
    digest: &str,
    runtime: &OrdinaryDevRuntime,
    now: i64,
) -> Option<OrdinaryOffer> {
    book()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take_matching(device_id, thread_id, action_id, digest, runtime, now)
}

/// 当前活跃 offer 数（清理过期后；诊断与测试断言用）。
#[allow(dead_code)]
pub(crate) fn active_offer_count(now: i64) -> usize {
    book()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .len_after_cleanup(now)
}

/// 设置 epoch 变化时撤销全部未登记 offer（已登记动作走持久证据，不依赖本簿）。
///
/// 返回撤销条数。只清内存簿，不写账本、不删持久事实。
#[allow(dead_code)]
pub(crate) fn revoke_all_offers() -> usize {
    let mut inner = book().lock().unwrap_or_else(|error| error.into_inner());
    let count = inner.entries.len();
    inner.entries.clear();
    count
}

// ============================================================
// 按动作 reader 绑定（设计 §3：普通实例不写 M1 全局绑定槽）
// ============================================================

/// 按动作绑定失败类别（fail-closed；调用方据此给精确拒绝码，不猜）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum BindError {
    /// 未装配普通运行态。
    NotAssembled,
    /// 设备不是本机批准设备（或批准已撤销）。
    DeviceNotApproved,
    /// 目标线程不在当前可信快照/不可证明。
    ThreadNotProven,
    /// 认可根不可证明（跨根/重解析点/来源不可证/历史缺失等）。
    RootUnproven,
    /// 真实忙闲证明为「忙」。
    ThreadBusy,
    /// 真实忙闲不可证（`NoEvidence` / reader 失败）——绝不洗成空闲。
    ThreadIdleUnproven,
    /// 完整水位不可证（`CaptureWatermarkA` 失败/不完整）。
    FormalHistoryUnavailable,
}

#[allow(dead_code)]
impl BindError {
    pub(crate) fn reason_code(self) -> &'static str {
        match self {
            Self::NotAssembled => "codex_windows_native_not_assembled",
            Self::DeviceNotApproved => crate::remote::codex_native_queue::NQ_DEVICE_NOT_APPROVED,
            Self::ThreadNotProven => crate::remote::codex_native_queue::NQ_THREAD_NOT_APPROVED,
            Self::RootUnproven => crate::remote::codex_native_queue::NQ_DATA_ROOT_NOT_ISOLATED,
            Self::ThreadBusy => crate::remote::codex_native_queue::NQ_THREAD_BUSY,
            Self::ThreadIdleUnproven => crate::remote::codex_native_queue::NQ_THREAD_IDLE_UNPROVEN,
            Self::FormalHistoryUnavailable => {
                crate::remote::codex_native_queue::NQ_FORMAL_HISTORY_UNAVAILABLE
            }
        }
    }
}

/// **按动作**建立 reader 绑定：从认可的原始根跑真实 `ResolveApprovedA`，再以
/// `VerifyBoundA` 复核同一 `Expected`。
///
/// 与 M1/专用的差别：
/// * 不调用 `set_reader_expected` / `set_startup_scope`（不写全局槽）；
/// * 不建立 `codex_native_queue_identity::established()`（M1 单例保持缺席）；
/// * `Expected` 随返回的 `OrdinaryOffer` 按动作持有。
///
/// 必须在受控阻塞边界（`spawn_blocking`）内调用：它启动 reader 子进程。
#[allow(dead_code)]
pub(crate) fn bind_action_target(
    runtime: &OrdinaryDevRuntime,
    data_root: &std::path::Path,
    codex_home: &std::path::Path,
    thread_id: &str,
) -> Result<
    (
        Expected,
        crate::remote::codex_native_queue_reader::process::StartupScope,
    ),
    BindError,
> {
    let client = crate::remote::codex_native_queue_identity::capture_reader_port();
    bind_action_target_with(runtime, data_root, codex_home, thread_id, client)
}

/// 与 [`bind_action_target`] 相同证明，但**端口由调用方显式给出**。
///
/// 纪律（设计 §1）：`cfg(test)` 的读者端口是线程局部注入缝——把绑定移入
/// `spawn_blocking` 后会落到另一个线程，线程局部缝不可见。生产与测试都必须
/// 在**移入阻塞闭包之前**捕获 `Arc` 并随闭包移动。
///
/// 本函数是**发送资格**绑定（Idle + 完整水位）。只读正文请用
/// [`bind_action_target_readonly`]（P1-2：正文不受忙闲与水位门约束）。
pub(crate) fn bind_action_target_with(
    runtime: &OrdinaryDevRuntime,
    data_root: &std::path::Path,
    codex_home: &std::path::Path,
    thread_id: &str,
    client: Option<
        std::sync::Arc<dyn crate::remote::codex_native_queue_reader::reader_client::ReaderClient>,
    >,
) -> Result<
    (
        Expected,
        crate::remote::codex_native_queue_reader::process::StartupScope,
    ),
    BindError,
> {
    let (expected, startup, busy_local_only) =
        bind_action_target_for_send_with(runtime, data_root, codex_home, thread_id, client)?;
    if busy_local_only {
        return Err(BindError::ThreadBusy);
    }
    Ok((expected, startup))
}

/// 供 `evaluate_eligibility` 使用的发送前绑定：只做一次 `bind_action_target_readonly` +
/// `ReadBusyA`，遇到 `NqBusy::Busy` 时直接复用当次已证 `(expected, startup)`，消除重复绑定。
pub(crate) fn bind_action_target_for_send_with(
    runtime: &OrdinaryDevRuntime,
    data_root: &std::path::Path,
    codex_home: &std::path::Path,
    thread_id: &str,
    client: Option<
        std::sync::Arc<dyn crate::remote::codex_native_queue_reader::reader_client::ReaderClient>,
    >,
) -> Result<
    (
        Expected,
        crate::remote::codex_native_queue_reader::process::StartupScope,
        bool,
    ),
    BindError,
> {
    let (locator, expected, startup) =
        bind_action_target_readonly(data_root, codex_home, thread_id, client.clone())?;
    let _ = runtime;
    // 发送资格额外要求：**真实**忙闲 `Idle` + 完整水位 `CaptureWatermarkA`。
    // 两者都用同一动作的 scope + Expected 现场取证——不得用注入事实顶替。
    let Some(client) = client.as_ref() else {
        return Err(BindError::RootUnproven);
    };
    match locator.read_busy_with_expected_and_scope(client, &expected, Some(startup.clone())) {
        Ok(crate::remote::codex_native_queue_identity::NqBusy::Idle) => {}
        Ok(crate::remote::codex_native_queue_identity::NqBusy::Busy) => {
            return Ok((expected, startup, true));
        }
        // `NoEvidence` 与 Err 都是「空闲不可证」——绝不放行。
        _ => return Err(BindError::ThreadIdleUnproven),
    }
    locator
        .capture_watermark_with_expected(client, &expected, Some(startup.clone()))
        .map_err(|_| BindError::FormalHistoryUnavailable)?;
    Ok((expected, startup, false))
}

/// **只读绑定**（Task 2 Step 4）：只做 `ResolveApprovedA` + `VerifyBoundA`。
///
/// 与 [`bind_action_target_with`] 的差别：**不**调用 `ReadBusyA` /
/// `CaptureWatermarkA`——正文读取（`ReadMessagesA`）不依赖线程忙闲与写前水位，
/// 忙时仍可读已提交记录（P1-2 裁决）。发送资格仍必须走完整版。
pub(crate) fn bind_action_target_readonly(
    data_root: &std::path::Path,
    codex_home: &std::path::Path,
    thread_id: &str,
    client: Option<
        std::sync::Arc<dyn crate::remote::codex_native_queue_reader::reader_client::ReaderClient>,
    >,
) -> Result<
    (
        crate::remote::codex_native_queue_identity::NativeQueueAppThreadLocator,
        Expected,
        crate::remote::codex_native_queue_reader::process::StartupScope,
    ),
    BindError,
> {
    use crate::remote::codex_native_queue_identity::NativeQueueAppThreadLocator;
    // 词法/形状先拒：不接受空线程、路径分隔符或 `..`（与既有 resolve 同口径）。
    if thread_id.trim().is_empty()
        || thread_id.contains(['/', '\\', '\0'])
        || thread_id.contains("..")
    {
        return Err(BindError::ThreadNotProven);
    }
    // P0-1：按**本次动作**构造私有启动范围（不从全局槽取、不写全局槽）。
    let startup = crate::remote::codex_native_queue_identity::startup_scope_for_approved_paths(
        thread_id, data_root, codex_home,
    )
    .map_err(|_| BindError::ThreadNotProven)?;
    // 真实读者 Resolve + 交叉校验（路径文本、A、来源、首行、对象身份在读者侧完成）。
    let resolve_client = client.clone();
    let (locator, expected) =
        NativeQueueAppThreadLocator::resolve_via_reader_unregistered_with_client(
            data_root,
            codex_home,
            thread_id,
            resolve_client,
            Some(startup.clone()),
        )
        .map_err(|error| match error {
            crate::remote::codex_native_queue_identity::NqLocatorError::ThreadInvalid
            | crate::remote::codex_native_queue_identity::NqLocatorError::ThreadMissing => {
                BindError::ThreadNotProven
            }
            crate::remote::codex_native_queue_identity::NqLocatorError::DataRootNotIsolated
            | crate::remote::codex_native_queue_identity::NqLocatorError::CodexHomeInvalid
            | crate::remote::codex_native_queue_identity::NqLocatorError::SourceUnproven
            | crate::remote::codex_native_queue_identity::NqLocatorError::ReparseOrCrossRoot
            | crate::remote::codex_native_queue_identity::NqLocatorError::Drifted => {
                BindError::RootUnproven
            }
        })?;
    // 绑定复核（`VerifyBoundA`）：同一动作的 scope 与 Expected 一并下传。
    locator
        .verify_bound_with_expected_and_client(&expected, client, Some(startup.clone()))
        .map_err(|_| BindError::RootUnproven)?;
    Ok((locator, expected, startup))
}

// ============================================================
// GET · 资格与签票（计划 Task 4 Step 1–2）
// ============================================================

/// 校验普通原生队列消息中的路径型附件引用（`<image path="...">` / `<file path="...">`）。
///
/// 无附件引用标签时直接放行；存在标签时要求：
/// 1. 标签语法完整（`path="..."` 成对闭合且路径非空）；
/// 2. `session_cwd` 与 `session_id` 合法，`<session_cwd>/.tuvis-attachments/<session_id>/`
///    与目标路径沿途均无符号链接/重解析点；
/// 3. 每个路径不含 `..`，且规范化后严格位于 `<session_cwd>/.tuvis-attachments/<session_id>/` 内。
pub(crate) fn validate_path_reference_attachments(
    session_cwd: &str,
    session_id: &str,
    text: &str,
) -> bool {
    let mut paths = Vec::new();
    for prefix in ["<image path=\"", "<file path=\""] {
        let mut rest = text;
        while let Some(idx) = rest.find(prefix) {
            let after = &rest[idx + prefix.len()..];
            let Some(end) = after.find('"') else {
                return false;
            };
            let raw = &after[..end];
            if raw.trim().is_empty() {
                return false;
            }
            paths.push(raw);
            rest = &after[end + 1..];
        }
    }
    if paths.is_empty() {
        return true;
    }
    if session_cwd.trim().is_empty()
        || session_id.trim().is_empty()
        || session_id.contains(['/', '\\', '\0'])
        || session_id.contains("..")
    {
        return false;
    }
    let att_root =
        std::path::Path::new(session_cwd).join(crate::remote::attachments::ATTACHMENT_DIR_NAME);
    let session_dir = att_root.join(session_id);
    if !no_reparse_at(&att_root) || !no_reparse_at(&session_dir) {
        return false;
    }
    let Ok(canon_base) = std::fs::canonicalize(&session_dir) else {
        return false;
    };
    for raw in paths {
        let p = std::path::Path::new(raw);
        if p.components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return false;
        }
        if !no_reparse_at(p) {
            return false;
        }
        let Ok(meta) = std::fs::symlink_metadata(p) else {
            return false;
        };
        if !meta.is_file() {
            return false;
        }
        let Ok(canon_file) = std::fs::canonicalize(p) else {
            return false;
        };
        if !canon_file.starts_with(&canon_base) || canon_file == canon_base {
            return false;
        }
    }
    true
}

fn no_reparse_at(path: &std::path::Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return false;
        }
    }
    true
}

/// 普通 GET 的资格结论。`Some((status, view))` = 由普通策略答复；
/// `None` = 本实例未装配普通运行态，交回既有路径（逐字不变）。
///
/// 成功投影的必要字段（计划 Task 4 Step 2 明文列出）：
/// `injectable=true` / `codexWindowsText.presentation=native_ready` /
/// 单一路由 `desktop_native_queue` / `textOnly=true` /
/// `attachmentUploadOnly=false` / `visibility=after_refresh` /
/// `actionId` + `actionTicket` + `ticketExpiresInMs` + `pairingScope` +
/// `hostId` + `hostGenerationDigest`。
///
/// GET **零动作登记、零执行器调用**：只签一张未消费 NQ 原票并发布内存 offer。
pub(crate) async fn send_info_ordinary(
    st: &crate::remote::server::RemoteState,
    device_id: &str,
    session: &crate::session::Session,
) -> Option<(axum::http::StatusCode, serde_json::Value)> {
    use axum::http::StatusCode;

    let runtime = runtime()?;
    let eval_now = (st.now_source)();
    // 普通形态：在评估资格之前自动释放仅因 `nq_turn_aborted`（明确已送达后被中止）
    // 遗留的硬屏障（绝不触碰损坏/换代/歧义等真正未知动作）。
    #[cfg(not(test))]
    let _ = st.store.with(|conn| {
        crate::database::dao::codex_actions::release_aborted_nq_barriers_conn(
            conn,
            &session.id,
            eval_now,
        )
    });
    // 若桌面端已确认不在运行也不在暂停态（normal 空闲），清除遗留的 interrupt_pending 自动暂停。
    #[cfg(not(test))]
    let pre_escape = probe_ordinary_stop_escape(session, false).await;
    #[cfg(not(test))]
    if matches!(
        session.status,
        crate::session::SessionStatus::Idle | crate::session::SessionStatus::Finished
    ) && pre_escape
        .as_ref()
        .is_some_and(|e| !e.available && !e.continue_available)
    {
        let _ = st.store.with(|conn| {
            crate::database::dao::codex_actions::clear_interrupt_pending_pause_conn(
                conn,
                &session.id,
            )
        });
    }
    // P0-3：**评估与签票分开**。这里只做真实资格评估（不签票、不写账本、
    // 不调用执行器）；任一项未证即返回对应拒绝，绝不先签一张不合格的票。
    //
    // 端口必须在移入阻塞闭包之前捕获（`cfg(test)` 注入缝是线程局部的）。
    let client = crate::remote::codex_native_queue_identity::capture_reader_port();
    let eval_store = st.store.clone();
    let eval_session = session.clone();
    let eval_device = device_id.to_string();
    // **评估之前**固定 epoch：评估可能耗时数秒，期间若真实设置变化，
    // 这张按旧设置算出的 offer 不得贴上新 epoch 生效。
    let eligibility_epoch = runtime.settings_epoch();
    // 评估闭包把**本次实际读到的设置快照**带回来：成功与所有拒绝路径都复用它，
    // 不再各自重读（避免「评估用 A 快照、投影用 B 快照」互相矛盾）。
    let evaluated = tokio::task::spawn_blocking(move || {
        let mut probe = PreferencesProbe::default();
        let outcome = evaluate_eligibility(
            &eval_store,
            &eval_device,
            &eval_session,
            client,
            eval_now,
            &mut probe,
        );
        (outcome, probe)
    })
    .await;
    let (eligibility, preferences_probe) = match evaluated {
        Ok((Ok(eligibility), probe)) => (eligibility, probe),
        Ok((Err(error), probe)) => {
            let status = if error == EligibilityError::DeviceNotApproved {
                StatusCode::FORBIDDEN
            } else {
                StatusCode::OK
            };
            #[cfg_attr(test, allow(unused_mut))]
            let mut view = refused_with(
                device_id,
                error.reason_code(),
                probe.for_projection(),
                Some(diagnostic_code_for(error)),
            );
            #[cfg(not(test))]
            if cfg!(target_os = "macos") && error != EligibilityError::DeviceNotApproved {
                if let Some(escape) = probe_ordinary_stop_escape(session, false).await {
                    view["stopEscape"] = serde_json::json!(escape);
                }
            }
            return Some((status, view));
        }
        Err(_) => {
            // 阻塞任务异常：连设置都没读到，投影不得声称设置可读。
            return Some((
                StatusCode::OK,
                refused_with(
                    device_id,
                    crate::remote::codex_native_queue::NQ_THREAD_IDLE_UNPROVEN,
                    None,
                    None,
                ),
            ));
        }
    };
    let (
        host_generation,
        package_version,
        cli_version,
        startup,
        expected,
        capability,
        mut busy_local_only,
    ) = (
        eligibility.host_generation,
        eligibility.package_version,
        eligibility.cli_version,
        eligibility.startup,
        eligibility.expected,
        eligibility.capability,
        eligibility.busy_local_only,
    );
    #[cfg(not(test))]
    let probed_stop_escape = if cfg!(target_os = "macos") {
        probe_ordinary_stop_escape(session, busy_local_only).await
    } else {
        None
    }; // Windows Stop is resolved separately from the text offer by its caller.
    #[cfg(not(test))]
    let desktop_paused = probed_stop_escape
        .as_ref()
        .is_some_and(|escape| escape.continue_available);
    #[cfg(test)]
    let desktop_paused = false;
    if desktop_paused {
        busy_local_only = true;
    }
    // 发布前再用**评估前固定的**同一个 epoch 比一次（见下方 `settings_epoch()` 复核）。
    // 签真票：复用现有 DAO 与原票字段（action_id / digest / 设备 / 目标 / 路由 /
    // 宿主代际 / 包 / CLI / 到期）。簿满或账本失败**不发布**可发投影。
    let now = (st.now_source)();
    let minted = st.store.with(
        |conn| -> rusqlite::Result<Option<(String, String, String)>> {
            let action_id = crate::services::codex_desktop_ipc::types::new_uuid();
            let token = format!(
                "{}{}",
                crate::remote::random_hex_16(),
                crate::remote::random_hex_16()
            );
            let digest = crate::remote::codex_native_queue::ticket_digest(&token);
            crate::database::dao::codex_actions::mint_native_queue_ticket_conn(
                conn,
                &crate::database::dao::codex_actions::NativeQueueTicketIdentity {
                    action_id: &action_id,
                    digest: &digest,
                    device_id,
                    thread_id: &session.id,
                    host_id: crate::remote::codex_native_queue::HOST_ID,
                },
                &host_generation,
                // P0-3：包/CLI 版本来自**真实**宿主事实的准入结论（不是常量）。
                &package_version,
                &cli_version,
                now.saturating_add(ORDINARY_OFFER_TTL_MS),
            )?;
            Ok(Some((action_id, token, digest)))
        },
    );
    let (action_id, token, digest) = match minted {
        Ok(Some(minted)) => minted,
        Ok(None) => {
            return Some((
                StatusCode::OK,
                refused_with(
                    device_id,
                    crate::remote::codex_native_queue::NQ_TICKET_STORE_UNAVAILABLE,
                    preferences_probe.for_projection(),
                    None,
                ),
            ))
        }
        Err(_) => {
            return Some((
                StatusCode::OK,
                refused_with(
                    device_id,
                    crate::remote::codex_native_queue::NQ_TICKET_STORE_UNAVAILABLE,
                    preferences_probe.for_projection(),
                    None,
                ),
            ))
        }
    };

    // P0-3：签发与发布之间的设置 epoch 复核——期间若真实设置变化，本票作废
    //（不发布半成品；已写票保持未消费，可重领）。
    if runtime.settings_epoch() != eligibility_epoch {
        return Some((
            StatusCode::OK,
            refused_with(
                device_id,
                crate::remote::codex_native_queue::NQ_TICKET_STORE_UNAVAILABLE,
                preferences_probe.for_projection(),
                None,
            ),
        ));
    }
    // offer 与持久票必须**都对位**才发布：簿满即拒绝，且已写票保持未消费（可重领）。
    let offer = OrdinaryOffer {
        action_id: action_id.clone(),
        digest: digest.clone(),
        device_id: device_id.to_string(),
        thread_id: session.id.clone(),
        expected,
        startup,
        start_generation: runtime.start_generation,
        // B1（最终审查）：必须冻结**评估前固定**的 epoch，不得在此重读。
        // 否则「评估用 E1 → 设置推进到 E2 → 这里读到 E2」会把旧资格标成新代际，
        // 使设置更新无法撤销正在签发的旧票。
        settings_epoch: eligibility_epoch,
        host_generation: host_generation.clone(),
        package_version: package_version.clone(),
        cli_version: cli_version.clone(),
        expires_at: now.saturating_add(ORDINARY_OFFER_TTL_MS),
        // Task 3（B3）：冻结签票时的能力契约快照（POST 与临发复核据此比对）。
        // Task 3 B1：冻结**资格评估返回的真实观测快照**（不在此重算 F）。
        capability,
        busy_local_only,
    };
    if !publish_offer(offer, now) {
        return Some((
            StatusCode::OK,
            refused_with(
                device_id,
                crate::remote::codex_native_queue::NQ_TICKET_STORE_UNAVAILABLE,
                preferences_probe.for_projection(),
                None,
            ),
        ));
    }

    // 必须走 NQ 域分离（`tuvis/native-queue-host-gen/v1\0` 前缀）：裸 SHA-256
    // 与其它域的同串会撞出相同摘要，前端/核对端也无从区分域。
    let host_generation_digest =
        crate::remote::codex_native_queue::host_generation_digest(&host_generation);
    let presentation = if busy_local_only {
        "native_queue_busy_local"
    } else {
        "native_ready"
    };
    let reason_code = if desktop_paused {
        serde_json::json!("codex_desktop_paused")
    } else if busy_local_only {
        serde_json::json!(crate::remote::codex_native_queue::NQ_THREAD_BUSY)
    } else {
        serde_json::Value::Null
    };
    let mut view = serde_json::json!({
        "injectable": true,
        "route": crate::remote::codex_native_queue::ROUTE,
        "channels": [crate::remote::codex_native_queue::ROUTE],
        "visibility": "after_refresh",
        "textOnly": false,
        "attachmentUploadOnly": false,
        "attachmentReferenceMode": "local_path",
        "actionId": action_id,
        "actionTicket": token,
        "ticketExpiresInMs": ORDINARY_OFFER_TTL_MS,
        "pairingScope": crate::remote::codex_native_queue::pairing_scope(device_id),
        "hostId": crate::remote::codex_native_queue::HOST_ID,
        "hostGenerationDigest": host_generation_digest,
        "codexWindowsText": {
            "presentation": presentation,
            "reasonCode": reason_code.clone(),
            "environment": "ordinary_native",
        },
    });
    if busy_local_only {
        view["queueLocalOnly"] = serde_json::json!(true);
        view["reasonCode"] = reason_code;
    }
    #[cfg_attr(test, allow(unused_mut))]
    let mut view = {
        // 设置快照（复用 `evaluate_eligibility` 已读到的同一份快照；读失败就省略，不冒充缺省值）。
        if let Some(prefs) = preferences_probe.for_projection() {
            view["codexWindowsText"]["preferences"] = preferences_json(prefs);
        }
        view
    };
    #[cfg(not(test))]
    if let Some(escape) = probed_stop_escape {
        view["stopEscape"] = serde_json::json!(escape);
    }
    Some((StatusCode::OK, view))
}

#[cfg(not(test))]
async fn probe_ordinary_stop_escape(
    session: &crate::session::Session,
    busy_local_only: bool,
) -> Option<crate::remote::codex_stop_escape::StopEscapeInfo> {
    let target_busy_or_pending = busy_local_only
        || matches!(
            session.status,
            crate::session::SessionStatus::Processing
                | crate::session::SessionStatus::Thinking
                | crate::session::SessionStatus::Compacting
                | crate::session::SessionStatus::Waiting
        );
    let pid = session.pid as i32;
    let title_hint = session.title.clone();
    ordinary_blocking(move || {
        crate::remote::codex_stop_escape::probe_narrow_ui_escape(
            pid,
            title_hint.as_deref(),
            target_busy_or_pending,
        )
    })
    .await
    .ok()
}

/// 普通拒绝体（`injectable:false` + 精确 reason，无票、无可用通道）。
///
/// 入口层（`api.rs`）对**不满足普通接管资格**的显式路由请求也用它拒绝，
/// 保证任何情况下都不落入专用编排投影。
/// 无设置快照的拒绝体（设置不可读、或调用方没有快照可给）。
///
/// 需要携带 `preferences` 的路径请用 [`refused_with`]；两者共用同一形状，
/// 本函数只是 `refused_with(.., None, None)` 的简写。
#[allow(dead_code)]
pub(crate) fn refused(device_id: &str, reason_code: &str) -> serde_json::Value {
    refused_with(device_id, reason_code, None, None)
}

fn preferences_json(prefs: &crate::remote::WindowsCodexTextPreferences) -> serde_json::Value {
    serde_json::json!({
        "nativeThread": {
            "effective": prefs.native_thread.effective,
            "explicit": prefs.native_thread.explicit,
        },
        "ipcTextCompat": {
            "effective": prefs.ipc_text_compat.effective,
            "explicit": prefs.ipc_text_compat.explicit,
        },
    })
}

/// 普通拒绝体（带诊断细码与设置快照）。
///
/// * `environment` 在普通运行态装配时恒为 `"ordinary_native"`（不再误报
///   `"inactive"`——那会让前端以为这条通道没启用）；
/// * `preferences` 只在设置读取成功时携带（读失败就省略，不冒充缺省值）；
/// * `diagnosticCode` 是**细码**（与 `reasonCode` 主码不同层），覆盖能力细码与
///   `evidence_revoked` / `evidence_corrupted` / `probe_in_flight` / `probe_unavailable`。
pub(crate) fn refused_with(
    device_id: &str,
    reason_code: &str,
    preferences: Option<&crate::remote::WindowsCodexTextPreferences>,
    diagnostic_code: Option<&str>,
) -> serde_json::Value {
    let mut view = serde_json::json!({
        "injectable": false,
        "route": crate::remote::codex_native_queue::ROUTE,
        "reasonCode": reason_code,
        "textOnly": false,
        "attachmentUploadOnly": false,
        "attachmentReferenceMode": "local_path",
        "codexWindowsText": {
            "presentation": "thread_ineligible",
            "reasonCode": reason_code,
            "environment": "ordinary_native",
        },
        "pairingScope": crate::remote::codex_native_queue::pairing_scope(device_id),
        "hostId": crate::remote::codex_native_queue::HOST_ID,
    });
    if let Some(prefs) = preferences {
        view["codexWindowsText"]["preferences"] = preferences_json(prefs);
    }
    if let Some(code) = diagnostic_code {
        view["diagnosticCode"] = serde_json::json!(code);
        view["codexWindowsText"]["diagnosticCode"] = serde_json::json!(code);
    }
    view
}

/// 设备批准判定（store 版本；供阻塞闭包内使用，避免持有 `&RemoteState`）。
///
/// `now` 必须是调用方的业务时钟（与请求同源、测试可注入）。这里若自行读系统
/// 时间，注入时钟的测试就会出现「同一请求内两套时钟」的不一致。
pub(crate) fn device_is_approved_in(
    store: &crate::remote::pairing::DeviceStore,
    device_id: &str,
    now: i64,
) -> bool {
    store.with(|conn| crate::remote::pairing::device_valid(conn, device_id, now))
}

/// 普通：有界阻塞边界。
///
/// 生产把进程 / CLI / reader 的同步调用移入 `spawn_blocking`，绝不占住 Tokio
/// async worker；读者端口必须由调用方在移入闭包**之前**捕获并随闭包移动。
pub(crate) async fn ordinary_blocking<T, F>(work: F) -> Result<T, ()>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(work).await.map_err(|_| ())
}

// ============================================================
// POST · 同票认证与共用内核派发（计划 Task 4 Step 3）
// ============================================================

/// 普通 POST 入口：同票认证 → 共用执行内核。
///
/// 顺序（与计划 Task 4 Step 3 逐条对应）：
/// 1. **已登记**的原动作只读重放（不重派、不改写）；
/// 2. 未登记：先拒错路/错票/过期/错代际/非纯文本；
/// 3. 消费内存 offer（同设备/同目标/同摘要/同启动代际/同设置 epoch/未过期）；
/// 4. 把显式许可交给共用内核（`DeliveryEntry::Ordinary`），由内核保留真实未决
///    屏障、门 1 / 门 2、唯一执行调用与结案审计。
///
/// 绝不进入旧 IPC / 无头路径，也不依赖 M1 的 `candidate_enabled()`。
pub(crate) async fn session_send_ordinary(
    st: &crate::remote::server::RemoteState,
    device_id: &str,
    session: &crate::session::Session,
    req: &crate::remote::api::SessionSendReq,
) -> axum::response::Response {
    use crate::remote::codex_native_queue_delivery::DeliveryEntry;
    use axum::http::StatusCode;

    let Some(runtime) = runtime() else {
        return json(
            StatusCode::SERVICE_UNAVAILABLE,
            "codex_windows_native_not_assembled",
        );
    };
    // 目标形态：只接受 Codex App 会话，且不接受 instanceId（纯文本单目标）。
    if session.agent_type.tool_id() != "codex"
        || session.form != crate::session::ProcessForm::App
        || req.instance_id.is_some()
    {
        return json(StatusCode::FORBIDDEN, "codex_send_route_changed");
    }
    // 路径型附件围栏：仅允许严格位于 <session_cwd>/.tuvis-attachments/<session_id>/ 且无重解析点的文件引用。
    if req.bypass_paused_queue == Some(true)
        || !validate_path_reference_attachments(&session.project_path, &session.id, &req.text)
        || req.text.trim().is_empty()
    {
        return json(StatusCode::CONFLICT, "codex_send_route_changed");
    }
    let Some(action_id) = req
        .action_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    else {
        return json(
            StatusCode::NOT_FOUND,
            crate::remote::codex_native_queue::NQ_TICKET_INVALID,
        );
    };
    let Some(token) = req
        .action_ticket
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    else {
        return json(
            StatusCode::NOT_FOUND,
            crate::remote::codex_native_queue::NQ_TICKET_INVALID,
        );
    };

    // [1] 已登记动作：只读重放（绝不重派）。
    if let Some(outcome) =
        crate::remote::codex_native_queue_delivery::replay_existing_native_queue_action(
            st,
            device_id,
            &session.id,
            action_id,
            Some(token),
            &req.text,
            (st.now_source)(),
        )
        .await
    {
        return crate::remote::codex_native_queue::native_queue_delivery_response(outcome);
    }

    // [2] 同票认证：票据必须属于本设备/本目标/本路由且未消费、未过期。
    let digest = crate::remote::codex_native_queue::ticket_digest(token);
    let ticket = st.store.with(|conn| {
        crate::database::dao::codex_actions::read_native_queue_ticket_conn(
            conn,
            &crate::database::dao::codex_actions::NativeQueueTicketIdentity {
                action_id,
                digest: &digest,
                device_id,
                thread_id: &session.id,
                host_id: crate::remote::codex_native_queue::HOST_ID,
            },
        )
    });
    match ticket {
        Ok(Some(ticket)) => {
            if ticket.disposition.as_deref() == Some("registered") {
                // 已被消费但没有可重放动作行：不一致状态，同形 404（不泄露）。
                return json(
                    StatusCode::NOT_FOUND,
                    crate::remote::codex_native_queue::NQ_TICKET_INVALID,
                );
            }
            if (st.now_source)() >= ticket.expires_at {
                // 过期票必须**封印**（`disposition='expired'`）并返回完整的
                // `not_sent` 投影：只回一个 `nq_ticket_expired` 错误体，前端会
                // 误落 unknown。封印与批准/时钟复核在同一 `IMMEDIATE` 事务内完成
                // （普通形态的批准口径 = 设备有效且未吊销）。
                let digest = crate::remote::codex_native_queue::ticket_digest(token);
                let identity = crate::database::dao::codex_actions::NativeQueueTicketIdentity {
                    action_id,
                    digest: &digest,
                    device_id,
                    thread_id: &session.id,
                    host_id: crate::remote::codex_native_queue::HOST_ID,
                };
                let sealed = st.store.with(|conn| {
                    crate::database::dao::codex_actions::inspect_or_expire_native_queue_ticket_conn(
                        conn,
                        &identity,
                        // 普通形态批准口径：设备行存在、未吊销、未过期（与配对认证同一口径）。
                        &|conn| {
                            crate::remote::pairing::device_valid(conn, device_id, (st.now_source)())
                        },
                        &*st.now_source,
                    )
                });
                return match sealed {
                    Ok(
                        crate::database::dao::codex_actions::NativeQueueTicketInspection::ExpiredNow
                        | crate::database::dao::codex_actions::NativeQueueTicketInspection::AlreadyExpired,
                    ) => crate::remote::api::json_no_store(
                        StatusCode::OK,
                        crate::remote::codex_native_queue_delivery::project_native_queue_expired_not_sent(
                            action_id,
                        ),
                    ),
                    // 事务内复核发现撤权：零写、零封印。
                    Ok(crate::database::dao::codex_actions::NativeQueueTicketInspection::AuthRevoked) => {
                        json(
                            StatusCode::FORBIDDEN,
                            crate::remote::codex_native_queue::NQ_DEVICE_NOT_APPROVED,
                        )
                    }
                    Ok(_) => crate::remote::api::json_no_store(
                        StatusCode::OK,
                        crate::remote::codex_native_queue_delivery::project_native_queue_expired_not_sent(
                            action_id,
                        ),
                    ),
                    Err(_) => json(
                        StatusCode::SERVICE_UNAVAILABLE,
                        crate::remote::codex_native_queue::NQ_TICKET_STORE_UNAVAILABLE,
                    ),
                };
            }
            // 票上冻结的宿主代际必须仍是当前代际（领票后漂移零写拦截）。
            // 单趟采集（热命中零 CLI）在有界阻塞边界内执行。只有**真实代际
            // 变化**才报代际变化；宿主缺失 / CLI 未证 / 探针暂不可用 / 阻塞任务
            // 异常一律按未证拒绝，不冒充代际变化。
            let expected_generation = ticket.host_generation.clone();
            let current =
                ordinary_blocking(move || probe::current_grant(Some(&expected_generation))).await;
            match current {
                Ok(Ok(_grant)) => {}
                Ok(Err(probe::GrantRefusal::GenerationChanged)) => {
                    return json(
                        StatusCode::CONFLICT,
                        crate::remote::codex_native_queue::NQ_HOST_GENERATION_CHANGED,
                    )
                }
                Ok(Err(_unproven)) => {
                    return json(
                        StatusCode::CONFLICT,
                        crate::remote::codex_native_queue::NQ_PACKAGE_CLI_UNVERIFIED,
                    )
                }
                Err(()) => {
                    return json(
                        StatusCode::CONFLICT,
                        crate::remote::codex_native_queue::NQ_PACKAGE_CLI_UNVERIFIED,
                    )
                }
            }
        }
        Ok(None) => {
            return json(
                StatusCode::NOT_FOUND,
                crate::remote::codex_native_queue::NQ_TICKET_INVALID,
            )
        }
        Err(_) => {
            return json(
                StatusCode::SERVICE_UNAVAILABLE,
                crate::remote::codex_native_queue::NQ_TICKET_STORE_UNAVAILABLE,
            )
        }
    }

    // [3] 消费内存 offer：设备/目标/摘要/启动代际/设置 epoch/到期全部对位。
    let now = (st.now_source)();
    let Some(offer) = take_offer(device_id, &session.id, action_id, &digest, &runtime, now) else {
        // 内存 offer 缺席：旧 GET / 已重启 / 代际变化 / 已撤权。只读核对原动作的
        // 路径已在 [1] 走过；这里如实拒绝，绝不重新签一份再发。
        return json(
            StatusCode::CONFLICT,
            crate::remote::codex_native_queue::NQ_TICKET_INVALID,
        );
    };
    if !offer.busy_local_only && req.queue_only == Some(true) {
        return json(StatusCode::CONFLICT, "codex_send_route_changed");
    }
    if offer.busy_local_only {
        use crate::database::dao::codex_actions::{
            enqueue_native_queue_local_conn, LocalQueueEnqueueOutcome,
        };
        let device_name = st
            .store
            .with(|conn| {
                conn.query_row(
                    "SELECT device_name FROM paired_devices WHERE device_id = ?1",
                    [device_id],
                    |r| r.get::<_, String>(0),
                )
            })
            .unwrap_or_else(|_| "mobile".to_string());
        let payload_hash = {
            use sha2::Digest;
            sha2::Sha256::digest(req.text.as_bytes())
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        };
        let outcome = st.store.with(|conn| {
            enqueue_native_queue_local_conn(
                conn,
                action_id,
                device_id,
                &device_name,
                &session.id,
                crate::remote::codex_native_queue::HOST_ID,
                &digest,
                &payload_hash,
                &req.text,
                now,
            )
        });
        return match outcome {
            Ok(LocalQueueEnqueueOutcome::Enqueued { position, .. }) => {
                crate::remote::api::json_no_store(
                    StatusCode::OK,
                    serde_json::json!({
                        "status": "desktop_native_queue_local_queued",
                        "route": crate::remote::codex_native_queue::ROUTE,
                        "actionId": action_id,
                        "phase": "local_queued",
                        "position": position,
                    }),
                )
            }
            Ok(LocalQueueEnqueueOutcome::BarrierPresent) => json(
                StatusCode::CONFLICT,
                crate::remote::codex_native_queue::NQ_ACTION_UNRESOLVED,
            ),
            Ok(LocalQueueEnqueueOutcome::DeviceRefused) => json(
                StatusCode::FORBIDDEN,
                crate::remote::codex_native_queue::NQ_DEVICE_NOT_APPROVED,
            ),
            Ok(LocalQueueEnqueueOutcome::TicketInvalid) => json(
                StatusCode::NOT_FOUND,
                crate::remote::codex_native_queue::NQ_TICKET_INVALID,
            ),
            Err(_) => json(
                StatusCode::SERVICE_UNAVAILABLE,
                crate::remote::codex_native_queue::NQ_TICKET_STORE_UNAVAILABLE,
            ),
        };
    }

    // 入口把**本动作已证明**的定位器交给内核（内核不再回查内存簿，也不读 M1 单例）。
    let locator =
        crate::remote::codex_native_queue_identity::NativeQueueAppThreadLocator::from_expected_for_ordinary(
            &offer.expected,
            &offer.thread_id,
        );
    // [3.5] 临发复核**不在入口重复**。
    //
    // 同一能力门（单趟采集）与 typed `ReadBusyA` 已经由内核在单飞锁内、按同一
    // `Expected + StartupScope` 重证一次（见 `codex_native_queue_delivery::
    // ordinary_lock_check`）；此处再采一趟只会增加受控打开次数与阻塞等待，不会
    // 增加任何证据。冻结后的对象复核另有受控持有（`hold_approved_cli`）。
    //
    // [4] 共用执行内核（入口许可 = Ordinary，内核逐字保留屏障/水位/唯一写/结案）。
    let outcome = crate::remote::codex_native_queue_delivery::deliver_native_queue_with(
        st,
        device_id,
        &session.id,
        session,
        action_id,
        Some(token),
        &req.text,
        now,
        DeliveryEntry::Ordinary {
            locator,
            expected: offer.expected.clone(),
            startup: offer.startup.clone(),
            // B1/B4：把签票时冻结的快照带进内核，供**锁内**复核。
            capability: offer.capability.clone(),
        },
        // 冻结事务必须与请求**同一业务时钟**，且事务内要能读到「现在」——包括
        // 注入时钟在事务执行期间的跳变（DAO 已有「慢读期间到期」的契约用例）。
        // 因此直接共享 `now_source`（`Arc`，可克隆），不用「请求时刻 + 单调流逝」
        // 派生：派生时钟观察不到业务时钟自身的跳变。
        st.now_source.clone(),
    )
    .await;
    crate::remote::codex_native_queue::native_queue_delivery_response(outcome)
}

/// 普通拒绝体的最小 JSON 投影（no-store，不含内部路径/票据）。
fn json(status: axum::http::StatusCode, code: &str) -> axum::response::Response {
    crate::remote::api::json_no_store(
        status,
        serde_json::json!({
            "error": code,
            "reasonCode": code,
            "draftMayBeKept": true,
        }),
    )
}

// ============================================================
// P0-3 · 真实资格评估（评估与签票分开）
// ============================================================

/// 本次评估**实际读到的**设置快照（供拒绝/成功投影复用，避免二次读取）。
///
/// 语义：`Read` = 读到且可用；`Unavailable` = 读取不可证（投影省略
/// `preferences`）；`NotRead` = 尚未走到读设置那一步（此时也没有依据声称
/// 设置可读或不可读）。三态分开，避免把「未读」伪装成「不可读」。
#[derive(Debug, Clone, Default)]
pub(crate) struct PreferencesProbe {
    pub snapshot: Option<crate::remote::WindowsCodexTextPreferences>,
    pub state: PreferencesProbeState,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum PreferencesProbeState {
    /// 尚未读（例如在设置之前的早退）。
    #[default]
    NotRead,
    /// 读到。
    Read,
    /// 读取不可证。
    Unavailable,
}

impl PreferencesProbe {
    /// 投影用：只有**确实读到**时才给出快照（不可读/未读一律 `None`）。
    pub(crate) fn for_projection(&self) -> Option<&crate::remote::WindowsCodexTextPreferences> {
        match self.state {
            PreferencesProbeState::Read => self.snapshot.as_ref(),
            _ => None,
        }
    }
}

/// 普通 GET 的真实资格事实（**逐项取证**，任一项未证即拒；不允许常量顶替）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OrdinaryEligibility {
    /// 官方宿主代际（真实探测，不是常量）。
    pub host_generation: String,
    /// 票上冻结的包版本（来自**真实**同包 CLI 事实）。
    pub package_version: String,
    /// 票上冻结的 CLI 版本（来自**真实**同包 CLI 事实）。
    pub cli_version: String,
    /// 本次动作的私有启动范围（P0-1：随每次 reader 调用下传）。
    pub startup: crate::remote::codex_native_queue_reader::process::StartupScope,
    /// 读者期望描述（ResolveApprovedA + VerifyBoundA 产物）。
    pub expected: Expected,
    /// Task 3 B1：签票时的**真实观测**能力快照（GET 冻结它，POST 逐项复核）。
    pub capability: capability::OrdinaryCapabilitySnapshot,
    /// 线程忙时仅允许入 Tuvis 本地队列。
    pub busy_local_only: bool,
}

/// 真实资格评估失败（逐项精确原因；调用方投影对应 reasonCode，不猜）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EligibilityError {
    NotAssembled,
    SettingsUnavailable,
    NativePreferenceOff,
    NotAppSession,
    DeviceNotApproved,
    ThreadNotProven,
    HostUnproven,
    PackageCliUnverified,
    ThreadBusy,
    ThreadIdleUnproven,
    FormalHistoryUnavailable,
    ActionUnresolved,
    QueuePaused,
    WriteGated,
    /// 写能力待取证（计划 Task 3：无有效语义证据时只拒新写）。
    #[allow(dead_code)]
    WriteEvidencePending,
    /// 能力门精确透传（保留 `(reason_code, diagnostic_code)`，避免被吞成默认错误）。
    CapabilityGate {
        reason_code: &'static str,
        diagnostic_code: &'static str,
    },
}

/// 资格失败的**诊断细码**（与 `reason_code` 主码不同层；供前端精确展示）。
///
/// 覆盖六类能力细码与证据/探针细码；无更细原因时返回 `None`（不硬造）。
fn diagnostic_code_for(error: EligibilityError) -> &'static str {
    use crate::remote::codex_native_queue as nq;
    match error {
        // 证据细码（Task 3）+ 探针细码（Task 1）。
        EligibilityError::WriteEvidencePending => "write_evidence_pending",
        // 只读契约 / 正式记录 / 忙闲 / 主机链等主码本身已足够精确：
        // 细码与主码同值时也返回，前端可统一读取 `diagnosticCode`。
        EligibilityError::NotAssembled => "not_assembled",
        EligibilityError::SettingsUnavailable => "settings_unavailable",
        EligibilityError::NativePreferenceOff => "native_preference_off",
        EligibilityError::NotAppSession => "not_app_session",
        EligibilityError::DeviceNotApproved => "device_not_approved",
        EligibilityError::ThreadNotProven => "thread_not_proven",
        EligibilityError::HostUnproven => "host_unproven",
        EligibilityError::PackageCliUnverified => "package_cli_unverified",
        EligibilityError::ThreadBusy => "thread_busy",
        EligibilityError::ThreadIdleUnproven => "thread_idle_unproven",
        EligibilityError::FormalHistoryUnavailable => "formal_history_unavailable",
        EligibilityError::ActionUnresolved => nq::NQ_ACTION_UNRESOLVED,
        EligibilityError::QueuePaused => "queue_paused",
        EligibilityError::WriteGated => "write_gated",
        EligibilityError::CapabilityGate {
            diagnostic_code, ..
        } => diagnostic_code,
    }
}

impl EligibilityError {
    pub(crate) fn reason_code(self) -> &'static str {
        use crate::remote::codex_native_queue as nq;
        match self {
            Self::NotAssembled => "codex_windows_native_not_assembled",
            Self::SettingsUnavailable => "codex_windows_text_settings_unavailable",
            Self::NativePreferenceOff => "codex_windows_text_routes_disabled",
            Self::NotAppSession => nq::NQ_NOT_APP_SESSION,
            Self::DeviceNotApproved => nq::NQ_DEVICE_NOT_APPROVED,
            Self::ThreadNotProven => nq::NQ_THREAD_NOT_APPROVED,
            Self::HostUnproven => nq::NQ_OFFICIAL_HOST_MISSING,
            Self::PackageCliUnverified => nq::NQ_PACKAGE_CLI_UNVERIFIED,
            Self::ThreadBusy => nq::NQ_THREAD_BUSY,
            Self::ThreadIdleUnproven => nq::NQ_THREAD_IDLE_UNPROVEN,
            Self::FormalHistoryUnavailable => nq::NQ_FORMAL_HISTORY_UNAVAILABLE,
            Self::ActionUnresolved => nq::NQ_ACTION_UNRESOLVED,
            Self::QueuePaused => "queue_paused",
            Self::WriteGated => "codex_windows_text_write_gated",
            Self::WriteEvidencePending => {
                crate::remote::ordinary_dev_native_send::capability::ORDINARY_WRITE_EVIDENCE_PENDING
            }
            Self::CapabilityGate { reason_code, .. } => reason_code,
        }
    }
}

/// 真实资格评估：**只取证、不签票、不写账本、不调用执行器**。
///
/// 逐项顺序（低成本先拒、昂贵事实在后）：
/// 1. 普通运行态已装配；
/// 2. 设置快照可读且原生偏好为开（`codex_windows_text_routes_disabled` 否则）；
/// 3. 会话是 Codex App 形态；
/// 4. 设备有效且未吊销（共享设备门）；
/// 5. 暂停 / 未决屏障（共用门）；
/// 6. 真实官方宿主 + 同包 CLI（`live_host_facts_for_ordinary`，不是常量）；
/// 7. 真实忙闲（`ReadBusyA`，按动作 scope）；
/// 8. 完整水位（`CaptureWatermarkA`，按动作 scope）；
/// 9. 按动作 reader 绑定（`ResolveApprovedA` + `VerifyBoundA`，按动作 scope）。
///
/// 任一项失败即返回对应错误，**调用方不得签票**。
pub(crate) fn evaluate_eligibility(
    store: &crate::remote::pairing::DeviceStore,
    device_id: &str,
    session: &crate::session::Session,
    client: Option<
        std::sync::Arc<dyn crate::remote::codex_native_queue_reader::reader_client::ReaderClient>,
    >,
    // 业务时钟（与请求同源；设备时效等判定用它，测试可注入推进）。
    now: i64,
    // 出参：本次**实际读到**的设置快照（成功与拒绝路径共用，杜绝二次读取）。
    preferences_probe: &mut PreferencesProbe,
) -> Result<OrdinaryEligibility, EligibilityError> {
    let runtime = runtime().ok_or(EligibilityError::NotAssembled)?;
    // P0-5：恢复必须先于原生资格。未完成/失败 ⇒ 不评估、不签票。
    if !native_ready_allowed() {
        return Err(EligibilityError::NotAssembled);
    }
    if session.agent_type.tool_id() != "codex" || session.form != crate::session::ProcessForm::App {
        return Err(EligibilityError::NotAppSession);
    }
    // 1) 设置快照（checked read；不可证不洗缺省）。
    //    读到即写入出参：后续成功/拒绝投影必须复用**同一份**快照，
    //    否则「评估用 A、投影用 B」会让原因码与设置显示互相矛盾。
    let prefs = match store.with(crate::remote::read_windows_codex_text_settings_conn) {
        Ok(prefs) => {
            preferences_probe.snapshot = Some(prefs);
            preferences_probe.state = PreferencesProbeState::Read;
            prefs
        }
        Err(_) => {
            preferences_probe.state = PreferencesProbeState::Unavailable;
            return Err(EligibilityError::SettingsUnavailable);
        }
    };
    if !prefs.native_thread.effective {
        return Err(EligibilityError::NativePreferenceOff);
    }
    // 2) 设备有效且未吊销。
    if !device_is_approved_in(store, device_id, now) {
        return Err(EligibilityError::DeviceNotApproved);
    }
    // 3) 暂停态与本地队列既有待发项：均不拒也不插队直发，统一强制走 `busy_local_only`
    //    排到 Tuvis 本地队列末尾（保 FIFO 且符合「暂停后新消息留兔维斯」规则）。
    let paused = match store
        .with(|conn| crate::database::dao::codex_actions::queue_pause_conn(conn, &session.id))
    {
        Ok(Some(_)) => true,
        Ok(None) => false,
        Err(_) => return Err(EligibilityError::QueuePaused),
    };
    let has_local_queued = store
        .with(|conn| {
            crate::database::dao::codex_actions::next_native_queue_local_conn(conn, &session.id)
                .map(|opt| opt.is_some())
        })
        .unwrap_or(true);
    let active_nq_turn = store
        .with(|conn| {
            crate::database::dao::codex_actions::has_active_in_flight_nq_turn_conn(
                conn,
                &session.id,
            )
        })
        .unwrap_or(false);
    // 4) 入本地队屏障：仅真正未知/异常或非 NQ 的未决动作才拦截；
    //    正常在跑的 NQ 回合（queued_waiting / observed_in_thread）允许继续入 Tuvis 本地队。
    let barrier = store
        .with(|conn| {
            crate::database::dao::codex_actions::native_queue_local_enqueue_blocked_conn(
                conn,
                &session.id,
            )
        })
        .unwrap_or(true);
    if barrier {
        return Err(EligibilityError::ActionUnresolved);
    }
    // 4.5) 共享写门（P0-3）：关闭即不签票（不进入任何昂贵探测）。
    if !shared_write_gate_open() {
        return Err(EligibilityError::WriteGated);
    }
    // 5) 真实宿主 / 同包 CLI：**普通形态自己判**（P0-2）。
    //
    // 纪律：**不得**调用 `evaluate_host_chain_only` —— 它内部按 M1 钉值逐字比较
    // 包全名 / CLI 版本 / CLI 摘要（`host_chain_ready`），新版本包会在那里被
    // `nq_package_cli_unverified` 拒掉，与 R1（版本不作普通授权键）直接冲突。
    // 普通形态只取**事实**（宿主代际 + 版本段），身份 / 包族 / CLI 归属交给
    // `capability::evaluate_one(OrdinaryHostCli)` 按普通规则判定。
    //
    // 普通实例同样**不得**消费注入/宣告的 `thread_idle` / `formal_snapshot_complete`
    // ——那两项必须由下面真实 reader 现场取证（忙闲 `ReadBusyA`、水位
    // `CaptureWatermarkA`），否则「宣告空闲+历史完整」就能换来一张不合格的票。
    // B3（2026-12-12 授权方案 A）：走**普通单趟采集**，不经 `live_host_facts`
    // 的旧包全名早退门——否则新版本 Codex 在签票阶段就会被拒。授予携带宿主
    // 代际、两个实测版本与已批准 CLI 对象（热命中零 CLI）。
    let grant = probe::current_grant(None).map_err(|refusal| match refusal {
        probe::GrantRefusal::HostUnproven => EligibilityError::HostUnproven,
        probe::GrantRefusal::PackageCliUnverified
        | probe::GrantRefusal::GenerationChanged
        | probe::GrantRefusal::ProbeBusy(_) => EligibilityError::PackageCliUnverified,
    })?;
    let (host_generation, package_version, cli_version) = (
        grant.host_generation,
        grant.package_version,
        grant.cli_version,
    );
    // 6) 按动作绑定（scope + Expected 都随动作持有）。
    //
    // P0-1：资料根必须是**原始**开库父目录（`reader_data_root`），不得用规范
    // 化的 `store_root_id` 顶替——后者会让读者侧 scope 逐字对位失败。
    let map_bind_err = |error: BindError| match error {
        BindError::DeviceNotApproved => EligibilityError::DeviceNotApproved,
        BindError::ThreadNotProven => EligibilityError::ThreadNotProven,
        BindError::RootUnproven => EligibilityError::FormalHistoryUnavailable,
        BindError::NotAssembled => EligibilityError::NotAssembled,
        BindError::ThreadBusy => EligibilityError::ThreadBusy,
        BindError::ThreadIdleUnproven => EligibilityError::ThreadIdleUnproven,
        BindError::FormalHistoryUnavailable => EligibilityError::FormalHistoryUnavailable,
    };
    let (expected, startup, busy_local_only) = if paused || has_local_queued || active_nq_turn {
        let (_locator, expected, startup) = bind_action_target_readonly(
            &runtime.reader_data_root,
            &runtime.codex_home,
            &session.id,
            client.clone(),
        )
        .map_err(map_bind_err)?;
        (expected, startup, true)
    } else {
        bind_action_target_for_send_with(
            &runtime,
            &runtime.reader_data_root,
            &runtime.codex_home,
            &session.id,
            client.clone(),
        )
        .map_err(map_bind_err)?
    };
    // 7) 逐能力准入（计划 Task 3 Step 4）：写能力必须由「观测 + 语义证据」
    //    的同一结论放行；未取得证据 ⇒ 不签票（`nq_write_evidence_pending`）。
    //    B1：gate 返回**本次真实观测快照**，由调用方原样冻结（不得重算）。
    let capability = ordinary_write_capability_gate(&host_generation, &expected, &startup, client)
        .map_err(
            |(reason_code, diagnostic_code)| EligibilityError::CapabilityGate {
                reason_code,
                diagnostic_code,
            },
        )?;
    Ok(OrdinaryEligibility {
        host_generation,
        package_version,
        cli_version,
        startup,
        expected,
        capability,
        busy_local_only,
    })
}

/// 普通形态的对账忙闲（Task 4）：按动作只读绑定后取一次 typed `ReadBusyA`。
///
/// 不可证（未装配 / 绑定失败 / 读失败）一律 `Err` —— 绝不洗成 Idle。
#[allow(dead_code)]
pub(crate) fn reconcile_busy_for_thread(
    thread_id: &str,
) -> Result<crate::remote::codex_native_queue_identity::NqBusy, String> {
    #[cfg(test)]
    if let Some(hook) = test_reconcile_busy_hook()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
    {
        return hook(thread_id);
    }
    let runtime = runtime().ok_or_else(|| "nq_locator_not_established".to_string())?;
    let client = crate::remote::codex_native_queue_identity::capture_reader_port()
        .ok_or_else(|| "nq_locator_not_established".to_string())?;
    let (locator, expected, startup) = bind_action_target_readonly(
        &runtime.reader_data_root,
        &runtime.codex_home,
        thread_id,
        Some(client.clone()),
    )
    .map_err(|error| format!("{error:?}"))?;
    locator
        .read_busy_with_expected_and_scope(&client, &expected, Some(startup))
        .map_err(|error| format!("{error:?}"))
}

#[cfg(test)]
type TestReconcileBusyHook = Arc<
    dyn Fn(&str) -> Result<crate::remote::codex_native_queue_identity::NqBusy, String>
        + Send
        + Sync,
>;

#[cfg(test)]
fn test_reconcile_busy_hook() -> &'static std::sync::Mutex<Option<TestReconcileBusyHook>> {
    static HOOK: std::sync::OnceLock<std::sync::Mutex<Option<TestReconcileBusyHook>>> =
        std::sync::OnceLock::new();
    HOOK.get_or_init(|| std::sync::Mutex::new(None))
}

#[cfg(all(test, feature = "codex-native-queue-core"))]
pub(crate) struct TestReconcileBusyGuard;

#[cfg(all(test, feature = "codex-native-queue-core"))]
impl Drop for TestReconcileBusyGuard {
    fn drop(&mut self) {
        *test_reconcile_busy_hook()
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = None;
    }
}

#[cfg(all(test, feature = "codex-native-queue-core"))]
pub(crate) fn install_test_reconcile_busy_hook(
    hook: TestReconcileBusyHook,
) -> TestReconcileBusyGuard {
    *test_reconcile_busy_hook()
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = Some(hook);
    TestReconcileBusyGuard
}

#[cfg(all(test, feature = "codex-native-queue-core"))]
pub(crate) fn install_test_runtime_guard() -> TestRuntimeGuard {
    let runtime = Arc::new(OrdinaryDevRuntime {
        start_generation: 1,
        store_root_id: "test-store-root".to_string(),
        reader_data_root: std::path::PathBuf::from("/tmp/tuvis-test-reader-data"),
        codex_home: std::path::PathBuf::from("/tmp/tuvis-test-codex-home"),
        settings_epoch: std::sync::atomic::AtomicU64::new(1),
    });
    *runtime_slot()
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = Some(runtime);
    TestRuntimeGuard
}

#[cfg(all(test, feature = "codex-native-queue-core"))]
pub(crate) struct TestRuntimeGuard;

#[cfg(all(test, feature = "codex-native-queue-core"))]
impl Drop for TestRuntimeGuard {
    fn drop(&mut self) {
        reset_runtime();
    }
}

/// 普通 GET 的**能力准入**结论（计划 Task 3 Step 4：GET / offer / POST / 临发复核
/// 共用同一能力结论）。
///
/// 返回 `Ok(())` = 写能力（`enqueue_loaded_idle_text`）可用；`Err(code)` = 该能力
/// 的首个失败主码（调用方据此拒绝签票，**不**回落旧通道）。
///
/// 证据来源：本机证据文件（`evidence.rs`）按当前 F 读取；**测试构建恒为空**
/// （缺失即 pending，绝不读真实 `%LOCALAPPDATA%`）。
pub(crate) fn ordinary_write_capability_gate(
    host_generation: &str,
    expected: &Expected,
    startup: &crate::remote::codex_native_queue_reader::process::StartupScope,
    client: Option<
        std::sync::Arc<dyn crate::remote::codex_native_queue_reader::reader_client::ReaderClient>,
    >,
) -> Result<capability::OrdinaryCapabilitySnapshot, (&'static str, &'static str)> {
    use crate::remote::ordinary_dev_native_send::capability as cap;

    // ① 本次**真实**只读观测（宿主链 + argv/storage/formal 契约）。
    //    运行态事实只由本次绑定提供（`bind_action_target_with` 已现场证到
    //    Idle + 完整水位），不得用 `RuntimeFacts::default()` 抹掉。
    let runtime_facts = cap::RuntimeFacts {
        idle: true,
        watermark_complete: true,
    };
    // 单趟采集：事实与已批准 CLI 对象必须同源，不得采两趟再拼接。
    let observed = probe::observe_with_cli(
        host_generation,
        expected,
        startup,
        client.clone(),
        runtime_facts,
    );
    let facts = observed.facts;
    // ② 语义证据：本机证据文件（测试构建按注入/恒空）。
    // B2：按**本次真实观测算出的 F** 选证据记录（不是「同操作第一条」）。
    let current_f = cap::snapshot_fingerprint_of(&facts);
    let evidence = evidence::load_for_runtime(current_f.as_deref());
    let semantic = evidence.semantic();
    // 证据在场但不可用（撤销 / 损坏 / 只登记了旧 F）时，把**细码**透传给调用方，
    // 不要一律压成 `ORDINARY_WRITE_EVIDENCE_PENDING`（那会让用户无从判断原因）。
    let evidence_diagnostic = match &evidence {
        evidence::EvidenceLoad::Unusable(code) => Some(*code),
        _ => None,
    };
    let report = cap::evaluate_all(&facts, semantic);
    if !report.write_allowed() {
        let conclusion = report.get(cap::OrdinaryCapability::EnqueueLoadedIdleText);
        let reason_code = conclusion
            .and_then(|c| c.reason_code)
            .unwrap_or(cap::ORDINARY_WRITE_EVIDENCE_PENDING);
        let conclusion_diag = conclusion.and_then(|c| c.diagnostic_code);
        // 前置能力未过时保留其细码；仅在等待语义证据时用 evidence_revoked / evidence_corrupted 细化。
        let diagnostic_code =
            if conclusion_diag == Some("write_evidence_pending") || conclusion_diag.is_none() {
                evidence_diagnostic.unwrap_or("write_evidence_pending")
            } else {
                conclusion_diag.unwrap_or("write_evidence_pending")
            };
        return Err((reason_code, diagnostic_code));
    }
    // ③ 冻结本次**真实观测**（B1：不得用规则常量重算 F）。版本一律取**实测值**
    //    （`ObservedFacts.host`），不由调用方传入以免与事实脱节。
    let package_version = facts
        .host
        .package_full_name
        .as_deref()
        .and_then(|full| full.split('_').nth(1))
        .filter(|value| !value.is_empty())
        .ok_or((
            cap::ORDINARY_WRITE_EVIDENCE_PENDING,
            "package_cli_unverified",
        ))?;
    let cli_version = facts
        .host
        .cli_version
        .as_deref()
        .filter(|value| !value.is_empty())
        .ok_or((
            cap::ORDINARY_WRITE_EVIDENCE_PENDING,
            "package_cli_unverified",
        ))?;
    // ③b B1-1a：**实际执行一次 ReadMessagesA** 作为正式记录契约证据。
    //
    // 为什么必需：`Expected` 只证明对象绑定与首行身份，不证明「正文真的读得
    // 出来」。反例：history 文件在、`thread_turns` 正常、线程空闲，但
    // `thread_items` 丢了 `item_json` —— 没有这一步就会产出与正常库相同的 F，
    // 而真实正文查询在 SQL prepare 阶段失败。
    //
    // 纪律：用**同一** `Expected + StartupScope`（不新建绑定、不换根）；
    // 失败一律拒写（零签票、零派发）。`limit=1` 只为证明读路径可用，
    // 不落正文、不参与 F、不写日志。
    let Some(client) = client.as_ref() else {
        return Err((cap::ORDINARY_WRITE_EVIDENCE_PENDING, "probe_unavailable"));
    };
    let locator =
        crate::remote::codex_native_queue_identity::NativeQueueAppThreadLocator::from_expected_for_ordinary(
            expected,
            &expected.session_meta.id,
        );
    if locator
        .read_messages_with_expected_and_scope(client, expected, 1, Some(startup.clone()))
        .is_err()
    {
        return Err((
            crate::remote::codex_native_queue::NQ_FORMAL_HISTORY_UNAVAILABLE,
            "formal_records_changed",
        ));
    }
    // 已批准 CLI 对象：内核模式必须是**同一趟**采集的产物（不得另采一趟再
    // 拼接）；注入夹具模式没有真实采集趟，按旧缝由注入的宿主事实派生。传入的
    // 宿主代际必须与本次实测一致（采集内核已核对）。
    let approved_cli = match (observed.kernel, observed.approved_cli) {
        (_, Some(cli)) => cli,
        // 内核模式拿不到同趟批准对象 = 事实与对象不同源，拒绝。
        (true, None) => {
            return Err((
                crate::remote::codex_native_queue::NQ_PACKAGE_CLI_UNVERIFIED,
                "package_cli_unverified",
            ))
        }
        (false, None) => {
            probe::current_grant(Some(host_generation))
                .map_err(|refusal| {
                    let diag = match refusal {
                        probe::GrantRefusal::HostUnproven => "host_unproven",
                        _ => "package_cli_unverified",
                    };
                    (refusal.reason_code(), diag)
                })?
                .approved_cli
        }
    };
    cap::snapshot_from_observed(
        &facts,
        host_generation,
        package_version,
        cli_version,
        &approved_cli,
        semantic,
    )
    .ok_or((
        cap::ORDINARY_WRITE_EVIDENCE_PENDING,
        "write_evidence_pending",
    ))
}

// ============================================================
// P0-6 · 普通实例正文读取（ReadMessagesA，失败零回退）
// ============================================================

/// 普通实例正文的**读源裁决**（P1-2 收窄；单一入口，一次快照定论）。
///
/// 判形**只看**调用方给的已认证服务端快照；判不出来时**拒绝**，绝不落到父端
/// rollout / 父端 history SQLite（那会绕过隔离读者，也违反「无法区分时拒绝」）。
///
/// | 快照事实 | 裁决 |
/// | --- | --- |
/// | 同 ID 恰好一条 `App` Codex，且无同 ID CLI | `AppReader`（走隔离读者） |
/// | 同 ID 恰好一条 CLI Codex，且无同 ID App | `LegacyUntouched`（原样交既有读源） |
/// | 同 ID 同种形态多条 / App+CLI 混排 | `Refuse`（身份歧义） |
/// | 同 ID 无 Codex 会话 | `Refuse`（无活卡，独立历史身份不可证） |
///
/// 注意与既有 `unique_file_session` 的口径差异：后者在候选作用域下也要求同 ID
/// **只有一条**会话。这里对齐同一精神——**不猜**，但把「唯一 CLI」明确划成
/// 「与本读源无关、交回既有策略」而不是「拒绝」，因为 CLI 正文从不由本读者提供。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OrdinaryReadSourceDecision {
    /// 唯一 App：只经隔离读者。
    AppReader,
    /// 唯一 CLI：本读者不接管，原样交既有读源。
    LegacyUntouched,
    /// 身份歧义或无活卡：拒绝（不探测任何读源）。
    Refuse,
}

/// 见 [`OrdinaryReadSourceDecision`]：一次快照定论。
pub(crate) fn ordinary_read_source_for_snapshot(
    sessions: &[crate::session::Session],
    session_id: &str,
) -> OrdinaryReadSourceDecision {
    use crate::session::ProcessForm;
    let mut apps = 0usize;
    let mut clis = 0usize;
    for session in sessions {
        if session.id != session_id || session.agent_type.tool_id() != "codex" {
            continue;
        }
        match session.form {
            ProcessForm::App => apps += 1,
            ProcessForm::Cli => clis += 1,
        }
    }
    match (apps, clis) {
        (1, 0) => OrdinaryReadSourceDecision::AppReader,
        (0, 1) => OrdinaryReadSourceDecision::LegacyUntouched,
        _ => OrdinaryReadSourceDecision::Refuse,
    }
}

/// 普通正文读取失败类别（调用方据此给 403/404；不泄露内部路径）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OrdinaryReadError {
    /// 来源不可证（App 来源/首行/对象身份等七项来源校验之一失败）。
    SourceUnproven,
    /// 线程索引/记录缺失或损坏。
    ThreadMissing,
    /// 运行态未装配或绑定失败（不可证）。
    NotProven,
}

/// 普通实例读取 Codex App 正式正文：**只**经按动作绑定的隔离读者
/// （`ReadMessagesA`）。
///
/// 纪律（P0-6）：
/// * 不复用通用 App 读源，不在父端打开 history 库（拒绝显式 `sqlite_history`）；
/// * 七项来源证明与静止 WAL 读后复核由读者内核在子进程内完成；
/// * 失败**零回退**（不落 rollout、不落父端 SQLite、不改用其它通道）。
///
/// 必须在受控阻塞边界内调用（启动 reader 子进程）。
pub(crate) fn read_messages_ordinary(
    _st: &crate::remote::server::RemoteState,
    session_id: &str,
    limit: usize,
    client: std::sync::Arc<
        dyn crate::remote::codex_native_queue_reader::reader_client::ReaderClient,
    >,
) -> Result<crate::remote::content::MessagesPage, OrdinaryReadError> {
    let runtime = runtime().ok_or(OrdinaryReadError::NotProven)?;
    // P1-2：正文读取只做**只读绑定**（Resolve + VerifyBound）——不查忙闲、不冻结
    // 水位，忙时仍可读已提交记录。根仍是**原始**开库父目录（P0-1）。
    let (locator, expected, startup) = bind_action_target_readonly(
        &runtime.reader_data_root,
        &runtime.codex_home,
        session_id,
        Some(client.clone()),
    )
    .map_err(|error| match error {
        BindError::RootUnproven => OrdinaryReadError::SourceUnproven,
        BindError::ThreadNotProven => OrdinaryReadError::ThreadMissing,
        BindError::ThreadBusy
        | BindError::ThreadIdleUnproven
        | BindError::FormalHistoryUnavailable => OrdinaryReadError::NotProven,
        BindError::DeviceNotApproved | BindError::NotAssembled => OrdinaryReadError::NotProven,
    })?;
    locator
        .read_messages_with_expected_and_scope(&client, &expected, limit, Some(startup))
        .map_err(|error| match error.into_formal_read_error() {
            crate::remote::content::CodexAppFormalReadError::SourceUnproven => {
                OrdinaryReadError::SourceUnproven
            }
            _ => OrdinaryReadError::ThreadMissing,
        })
}

// ============================================================
// P0-5 · 原动作只读核对 / 恢复（仅用持久证据）
// ============================================================

/// 按**持久动作事实**重建定位器（重启后原路核对用；不依赖内存 offer）。
///
/// 纪律（P0-5）：
/// * 只读：读 `codex_actions` 行（路由/设备/目标）+ `codex_native_queue_ticket`
///   行（原票归属）——两者都必须与请求一致，否则 `None`（不猜测、不软授权）。
/// * 不重派：本函数**只产定位器**，调用方（对账内核）只做只读核对。
/// * 不用内存 offer：重启后 offer 簿已空，仍可据此恢复原路核对。
/// * 缺证保持未知：任何一项读不到/不符都返回 `None`，调用方保留原阶段与屏障。
///
/// Task 4：返回**完整只读绑定**（locator + Expected + StartupScope），
/// 使对账的 `ReadAppendEvidenceA` 也按本动作下传 scope，而不落回全局槽。
pub(crate) fn recover_binding_from_persistent_action(
    conn: &rusqlite::Connection,
    action_id: &str,
    thread_id: &str,
) -> Option<(
    crate::remote::codex_native_queue_identity::NativeQueueAppThreadLocator,
    Expected,
    crate::remote::codex_native_queue_reader::process::StartupScope,
)> {
    let runtime = runtime()?;
    // ① 动作行必须存在、是原生队列 send、且目标就是本次线程。
    let row = crate::database::dao::codex_actions::get_row(conn, action_id).ok()??;
    if row.route != crate::services::codex_desktop_ipc::types::ControlRoute::DesktopNativeQueue
        || row.kind != "send"
        || row.thread_id != thread_id
    {
        return None;
    }
    // ② 原票行必须属于同一设备 / 同一目标 / 同一宿主。
    let ticket = conn
        .query_row(
            "SELECT device_id, thread_id, host_id FROM codex_native_queue_ticket \
             WHERE action_id=?1 AND route='desktop_native_queue'",
            [action_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )
        .ok()?;
    if ticket.0 != row.device_id
        || ticket.1 != thread_id
        || ticket.2 != crate::remote::codex_native_queue::HOST_ID
    {
        return None;
    }
    // ③ 用该实例的认可根重新解析（读者内完成七项来源校验）。
    //    这里不启动新动作、不写账本：Resolve 只读。
    //    P1-3：对账只需**只读绑定**（不查忙闲/水位）；根用原始开库父目录（P0-1）。
    let (locator, expected, startup) = bind_action_target_readonly(
        &runtime.reader_data_root,
        &runtime.codex_home,
        thread_id,
        crate::remote::codex_native_queue_identity::capture_reader_port(),
    )
    .ok()?;
    Some((locator, expected, startup))
}

// ============================================================
// P0-5 · 就绪门（恢复先于原生资格）
// ============================================================

/// 普通运行态的就绪状态（P0-5：恢复必须**先于**原生资格）。
///
/// * `Unrecovered`：启动后尚未完成保守恢复 —— 不发布原生资格；
/// * `Ready`：恢复成功，允许资格评估与签票；
/// * `Failed`：恢复失败 —— 保持未就绪，已登记动作的未决屏障原样保留。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RecoveryState {
    Unrecovered,
    Ready,
    Failed,
}

static RECOVERY_STATE: AtomicU64 = AtomicU64::new(0);

fn recovery_code(state: RecoveryState) -> u64 {
    match state {
        RecoveryState::Unrecovered => 0,
        RecoveryState::Ready => 1,
        RecoveryState::Failed => 2,
    }
}

/// 恢复成功：放行原生资格。
/// 新监听开始：把恢复状态重置为「未恢复」。
///
/// 恢复成功才 `mark_recovered_ready()`：否则上一轮监听留下的 Ready 会让新监听
/// 在恢复完成前就放行普通原生资格。
pub(crate) fn mark_recovering() {
    #[cfg(all(windows, feature = "codex-ordinary-native"))]
    let _stop = changing_stop_runtime();
    RECOVERY_STATE.store(recovery_code(RecoveryState::Unrecovered), Ordering::SeqCst);
}

pub(crate) fn mark_recovered_ready() {
    #[cfg(all(windows, feature = "codex-ordinary-native"))]
    let _stop = changing_stop_runtime();
    RECOVERY_STATE.store(recovery_code(RecoveryState::Ready), Ordering::SeqCst);
}

/// 测试：构造一张带**指定 epoch** 的 offer（只用于 Epoch 原子化用例）。
///
/// 目的：把「读设置时捕获的 epoch」与「插入簿时的当前 epoch」分开，直接驱动
/// `publish_offer` 的复核分支。`expected` / `startup` 由调用方经真实夹具绑定
/// 取得，保证 offer 形状合法——这样 `false` 只可能来自 epoch 复核。
#[cfg(test)]
pub(crate) fn tests_offer_with_epoch(
    action_id: &str,
    settings_epoch: u64,
    now: i64,
    expected: crate::remote::codex_native_queue_reader::protocol::Expected,
    startup: crate::remote::codex_native_queue_reader::process::StartupScope,
) -> OrdinaryOffer {
    let runtime = runtime().expect("测试构造 offer 前必须已装配普通运行态");
    let approved_cli = capability::ApprovedCli {
        path: std::path::PathBuf::from(r"C:\synthetic\codex.exe"),
        stamp: capability::CliObjectStamp::default(),
        sha256: "0".repeat(64),
    };
    let capability = capability::OrdinaryCapabilitySnapshot {
        fingerprint: "0".repeat(64),
        argv_hash: "0".repeat(64),
        storage_hash: "0".repeat(64),
        formal_hash: "0".repeat(64),
        rule_version: capability::CONTRACT_RULE_VERSION,
        host_generation: runtime.reader_data_root.to_string_lossy().into_owned(),
        package_version: "0.0.0".into(),
        cli_version: "0.0.0".into(),
        cli_sha256: "0".repeat(64),
        approved_cli,
        evidence_fingerprint: None,
        probe_generation: capability::next_probe_generation(),
    };
    OrdinaryOffer {
        action_id: action_id.to_string(),
        digest: "d".repeat(64),
        device_id: "task5-device".into(),
        thread_id: expected.session_meta.id.clone(),
        expected,
        startup,
        start_generation: runtime.start_generation,
        settings_epoch,
        host_generation: runtime.reader_data_root.to_string_lossy().into_owned(),
        package_version: "0.0.0".into(),
        cli_version: "0.0.0".into(),
        expires_at: now.saturating_add(ORDINARY_OFFER_TTL_MS),
        capability,
        busy_local_only: false,
    }
}

/// 测试：把就绪状态复位为「未恢复」（模拟启动后尚未完成恢复）。
#[cfg(test)]
pub(crate) fn mark_recoverable_for_test_unrecovered() {
    #[cfg(all(windows, feature = "codex-ordinary-native"))]
    let _stop = changing_stop_runtime();
    RECOVERY_STATE.store(recovery_code(RecoveryState::Unrecovered), Ordering::SeqCst);
}

/// 恢复失败：保持未就绪（不发布资格、不清屏障、不重派）。
pub(crate) fn mark_recovery_failed() {
    #[cfg(all(windows, feature = "codex-ordinary-native"))]
    let _stop = changing_stop_runtime();
    RECOVERY_STATE.store(recovery_code(RecoveryState::Failed), Ordering::SeqCst);
}

/// 当前恢复状态。
pub(crate) fn recovery_state() -> RecoveryState {
    match RECOVERY_STATE.load(Ordering::SeqCst) {
        1 => RecoveryState::Ready,
        2 => RecoveryState::Failed,
        _ => RecoveryState::Unrecovered,
    }
}

/// 原生资格是否已放行（仅 `Ready` 可放行）。
pub(crate) fn native_ready_allowed() -> bool {
    recovery_state() == RecoveryState::Ready
}

/// 测试缝：强制共享写门关闭（`None` = 恢复真实判据）。
#[cfg(all(windows, test))]
static WRITE_GATE_FORCED_CLOSED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// 测试：强制写门关闭/恢复（P0-3「写门关」逐项取证用）。
#[cfg(all(windows, test))]
pub(crate) fn force_write_gate_closed(closed: bool) {
    #[cfg(all(windows, feature = "codex-ordinary-native"))]
    let _stop = changing_stop_runtime();
    WRITE_GATE_FORCED_CLOSED.store(closed, Ordering::SeqCst);
}

/// 普通实例的**共享写门**判据（P0-3）。
///
/// 普通 dev 的 HTTP 面没有独立于「运行态成立」的全局关闭位：恢复已成功
/// （`Ready`）且未被撤销即视为写门开。恢复失败/未恢复一律关（已由
/// `native_ready_allowed` 前置拒绝）。此函数只表达「运行态自身是否仍允许写」，
/// 不替代设备/暂停/屏障/水位等逐项门。
pub(crate) fn shared_write_gate_open() -> bool {
    #[cfg(all(windows, test))]
    if WRITE_GATE_FORCED_CLOSED.load(Ordering::SeqCst) {
        return false;
    }
    native_ready_allowed()
}

// ============================================================
// Task 8 · 空闲自动派发循环（仅扫描 desktop_native_queue 本地 queued 项）
// ============================================================

static ORDINARY_FLUSH_MUTEX: std::sync::OnceLock<tokio::sync::Mutex<()>> =
    std::sync::OnceLock::new();
#[allow(dead_code)]
static ORDINARY_FLUSH_HANDLE: std::sync::OnceLock<
    std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
> = std::sync::OnceLock::new();

#[cfg(not(test))]
fn log_ordinary_reconcile_issue(stage: &str, thread_id: &str, action_id: &str, detail: &str) {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    static LAST_LOG: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
    const INTERVAL: Duration = Duration::from_secs(30);

    let key = format!("{stage}:{action_id}");
    let now = Instant::now();
    let should_log = {
        let map = LAST_LOG.get_or_init(|| Mutex::new(HashMap::new()));
        let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
        if guard.len() > 256 {
            guard.retain(|_, ts| now.duration_since(*ts) < INTERVAL);
        }
        if guard.len() >= 256 {
            guard.clear();
        }
        match guard.get(&key) {
            Some(prev) if now.duration_since(*prev) < INTERVAL => false,
            _ => {
                guard.insert(key, now);
                true
            }
        }
    };
    if should_log {
        log::warn!(
            "ordinary_nq reconcile issue stage={stage} thread_id={thread_id} action_id={action_id} detail={detail}"
        );
    }
}

#[cfg(not(test))]
fn format_nq_reader_err(err: &crate::remote::codex_native_queue_identity::NqReaderError) -> String {
    match err {
        crate::remote::codex_native_queue_identity::NqReaderError::Rejected(r) => {
            format!("rejected:{:?}:{:?}", r.code, r.stage)
        }
        crate::remote::codex_native_queue_identity::NqReaderError::Transport(msg) => {
            format!("transport:{msg}")
        }
        crate::remote::codex_native_queue_identity::NqReaderError::NotEstablished => {
            "not_established".to_string()
        }
    }
}

pub(crate) async fn flush_ordinary_local_queue_once(
    st: &std::sync::Arc<crate::remote::server::RemoteState>,
) -> bool {
    if !assembled()
        || !shared_write_gate_open()
        || crate::remote::codex_native_queue::candidate_enabled()
    {
        return false;
    }
    let Some(runtime) = runtime() else {
        return false;
    };
    let prefs_ok = st
        .store
        .with(crate::remote::read_windows_codex_text_settings_conn)
        .map(|prefs| prefs.native_thread.effective)
        .unwrap_or(false);
    if !prefs_ok {
        return false;
    }
    let mutex = ORDINARY_FLUSH_MUTEX.get_or_init(|| tokio::sync::Mutex::new(()));
    let _guard = mutex.lock().await;

    let threads = match st.store.with(|conn| {
        crate::database::dao::codex_actions::threads_with_native_queue_local_work_conn(conn)
    }) {
        Ok(v) => v,
        Err(_) => return false,
    };
    if threads.is_empty() {
        return false;
    }

    let mut dispatched = false;
    for thread_id in threads {
        let now = (st.now_source)();
        // 自动释放仅因 `nq_turn_aborted`（明确已送达后被打断）遗留的屏障；
        // 绝不触碰损坏/换代/歧义等真正未知动作。
        #[cfg(not(test))]
        let _ = st.store.with(|conn| {
            crate::database::dao::codex_actions::release_aborted_nq_barriers_conn(
                conn, &thread_id, now,
            )
        });
        let barrier_active = st
            .store
            .with(|conn| {
                crate::database::dao::codex_actions::native_queue_dispatch_barrier_conn(
                    conn, &thread_id,
                )
            })
            .unwrap_or(true);
        if barrier_active {
            // 遇到在途原生队列屏障时，锁外执行一次同源三段式只读对账，
            // 避免前端未轮询 GET 导致首条已完成的动作永久阻塞本地排队消息。
            let inflight_id = st
                .store
                .with(|conn| {
                    crate::database::dao::codex_native_queue::latest_outstanding_native_queue_for_thread_conn(
                        conn, &thread_id,
                    )
                })
                .ok()
                .flatten();
            if let Some(action_id) = inflight_id {
                let tid_for_host = thread_id.clone();
                #[cfg_attr(test, allow(clippy::single_match))]
                match ordinary_blocking(move || {
                    crate::remote::codex_native_queue::reconciliation_host_facts(&tid_for_host)
                })
                .await
                {
                    Ok(host) => {
                        #[cfg(not(test))]
                        if host.host_generation.is_none() || host.busy.is_err() {
                            log_ordinary_reconcile_issue(
                                "host_facts",
                                &thread_id,
                                &action_id,
                                &format!(
                                    "host_generation_present={} busy_err={}",
                                    host.host_generation.is_some(),
                                    host.busy
                                        .as_ref()
                                        .err()
                                        .map(String::as_str)
                                        .unwrap_or("none")
                                ),
                            );
                        }
                        let prepared = match st.store.with(|conn| {
                            crate::remote::codex_native_queue_delivery::prepare_reconcile_reader(
                                conn,
                                &action_id,
                                host.host_generation.as_deref(),
                                crate::remote::codex_native_queue_delivery::reconcile_busy_from_host(&host),
                            )
                        }) {
                            Ok(Some(inputs)) => Some(inputs),
                            Ok(None) => {
                                #[cfg(not(test))]
                                log_ordinary_reconcile_issue(
                                    "prepare_reader_none",
                                    &thread_id,
                                    &action_id,
                                    "prepare_reconcile_reader returned Ok(None)",
                                );
                                None
                            }
                            Err(err) => {
                                #[cfg(not(test))]
                                log_ordinary_reconcile_issue(
                                    "prepare_reader_err",
                                    &thread_id,
                                    &action_id,
                                    &format!("{err}"),
                                );
                                #[cfg(test)]
                                let _ = err;
                                None
                            }
                        };
                        if let Some(inputs) = prepared {
                            #[cfg_attr(test, allow(clippy::single_match))]
                            match ordinary_blocking(move || inputs.read_append()).await {
                                Ok(append) => {
                                    #[cfg(not(test))]
                                    if let Err(ref reader_err) = append {
                                        log_ordinary_reconcile_issue(
                                            "read_append_err",
                                            &thread_id,
                                            &action_id,
                                            &format_nq_reader_err(reader_err),
                                        );
                                    }
                                    let reconcile_now = (st.now_source)();
                                    let res = st.store.with(|conn| {
                                        crate::remote::codex_native_queue_delivery::reconcile_native_queue_history_prepared(
                                            conn,
                                            &action_id,
                                            host.host_generation.as_deref(),
                                            crate::remote::codex_native_queue_delivery::reconcile_busy_from_host(&host),
                                            reconcile_now,
                                            Some(append),
                                        )
                                    });
                                    #[cfg(not(test))]
                                    if let Err(db_err) = res {
                                        log_ordinary_reconcile_issue(
                                            "reconcile_db_err",
                                            &thread_id,
                                            &action_id,
                                            &format!("{db_err}"),
                                        );
                                    }
                                    #[cfg(test)]
                                    let _ = res;
                                }
                                Err(()) => {
                                    #[cfg(not(test))]
                                    log_ordinary_reconcile_issue(
                                        "read_append_join_err",
                                        &thread_id,
                                        &action_id,
                                        "ordinary_blocking returned Err",
                                    );
                                }
                            }
                        }
                    }
                    Err(()) => {
                        #[cfg(not(test))]
                        log_ordinary_reconcile_issue(
                            "host_facts_join_err",
                            &thread_id,
                            &action_id,
                            "ordinary_blocking returned Err",
                        );
                    }
                }
            }
        }
        #[cfg(not(test))]
        let _ = st.store.with(|conn| {
            crate::database::dao::codex_actions::release_aborted_nq_barriers_conn(
                conn, &thread_id, now,
            )
        });
        let st_for_session = st.clone();
        let tid_for_session = thread_id.clone();
        let session = ordinary_blocking(move || {
            crate::remote::api::find_session_sync(&st_for_session, &tid_for_session)
        })
        .await
        .ok()
        .flatten();
        let session = match session {
            Some(s) => s,
            None => continue,
        };
        if session.agent_type.tool_id() != "codex"
            || session.form != crate::session::ProcessForm::App
        {
            continue;
        }
        // 三态对齐：
        // - State 3 (paused_continue) 或 State 2 (running_stop)：暂缓向 Codex 派发，安全留在 Tuvis 本地队；
        // - State 1 (normal 且回合已空闲)：仅自动解除 interrupt_pending 临时暂停（绝不碰用户手动暂停）。
        #[cfg(not(test))]
        {
            let escape = probe_ordinary_stop_escape(&session, false).await;
            if let Some(info) = escape.as_ref() {
                if info.continue_available || info.available {
                    continue;
                }
            }
            if matches!(
                session.status,
                crate::session::SessionStatus::Idle | crate::session::SessionStatus::Finished
            ) {
                let _ = st.store.with(|conn| {
                    crate::database::dao::codex_actions::clear_interrupt_pending_pause_conn(
                        conn, &thread_id,
                    )
                });
            }
        }
        let eligible_head = st.store.with(|conn| {
            if crate::database::dao::codex_actions::queue_pause_conn(conn, &thread_id)?.is_some() {
                return Ok(None);
            }
            if crate::database::dao::codex_actions::native_queue_dispatch_barrier_conn(
                conn, &thread_id,
            )? {
                return Ok(None);
            }
            crate::database::dao::codex_actions::next_native_queue_local_conn(conn, &thread_id)
        });
        let Ok(Some(head)) = eligible_head else {
            continue;
        };
        if !device_is_approved_in(&st.store, &head.device_id, now) {
            continue;
        }
        let Some(raw_text) = head.queued_text.clone() else {
            continue;
        };
        if !validate_path_reference_attachments(&session.project_path, &thread_id, &raw_text) {
            let _ = st.store.with(|conn| {
                conn.execute(
                    "UPDATE codex_actions SET state='rejected', queued_text=NULL, updated_at=?2 \
                     WHERE action_id=?1 AND state='queued'",
                    rusqlite::params![&head.action_id, now],
                )
            });
            continue;
        }
        let client = crate::remote::codex_native_queue_identity::capture_reader_port();
        let runtime_clone = runtime.clone();
        let tid_for_probe = thread_id.clone();
        let ready = ordinary_blocking(move || {
            let grant = probe::current_grant(None).ok()?;
            let (expected, startup) = bind_action_target_with(
                &runtime_clone,
                &runtime_clone.reader_data_root,
                &runtime_clone.codex_home,
                &tid_for_probe,
                client.clone(),
            )
            .ok()?;
            let capability = ordinary_write_capability_gate(
                &grant.host_generation,
                &expected,
                &startup,
                client,
            )
            .ok()?;
            let locator =
                crate::remote::codex_native_queue_identity::NativeQueueAppThreadLocator::from_expected_for_ordinary(
                    &expected,
                    &tid_for_probe,
                );
            Some((locator, expected, startup, capability))
        })
        .await
        .ok()
        .flatten();
        let Some((locator, expected, startup, capability)) = ready else {
            continue;
        };
        let outcome =
            crate::remote::codex_native_queue_delivery::deliver_ordinary_local_queued_action(
                st,
                &head.device_id,
                &thread_id,
                &session,
                &head.action_id,
                &raw_text,
                (st.now_source)(),
                crate::remote::codex_native_queue_delivery::DeliveryEntry::Ordinary {
                    locator,
                    expected,
                    startup,
                    capability,
                },
                st.now_source.clone(),
            )
            .await;
        if !matches!(
            outcome,
            crate::remote::codex_native_queue_delivery::NativeQueueDeliveryOutcome::Unavailable
        ) {
            dispatched = true;
        }
    }
    dispatched
}

#[allow(dead_code)]
pub(crate) fn abort_ordinary_flush_loop() {
    if let Some(slot) = ORDINARY_FLUSH_HANDLE.get() {
        if let Ok(mut guard) = slot.lock() {
            if let Some(handle) = guard.take() {
                handle.abort();
            }
        }
    }
}

#[allow(dead_code)]
pub(crate) fn spawn_ordinary_flush_loop(st: std::sync::Arc<crate::remote::server::RemoteState>) {
    if !assembled() || crate::remote::codex_native_queue::candidate_enabled() {
        return;
    }
    let slot = ORDINARY_FLUSH_HANDLE.get_or_init(|| std::sync::Mutex::new(None));
    let mut guard = match slot.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    if let Some(old) = guard.take() {
        old.abort();
    }
    let handle = tokio::spawn(async move {
        let mut backoff_ms = 2000u64;
        loop {
            tokio::time::sleep(std::time::Duration::from_millis(backoff_ms)).await;
            let did_work = flush_ordinary_local_queue_once(&st).await;
            let has_pending_work = st
                .store
                .with(|conn| {
                    crate::database::dao::codex_actions::threads_with_native_queue_local_work_conn(
                        conn,
                    )
                })
                .map(|threads| !threads.is_empty())
                .unwrap_or(false);
            backoff_ms = if did_work || has_pending_work {
                1000
            } else {
                3000
            };
        }
    });
    *guard = Some(handle);
}

#[cfg(all(test, target_os = "macos"))]
mod macos_startup_tests {
    use super::*;

    #[test]
    fn macos_install_runtime_from_sources_accepts_posix_store_and_codex_home() {
        reset_runtime();
        let base_raw = std::env::temp_dir().join(format!(
            "tuvis-macos-ordinary-startup-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base_raw);
        std::fs::create_dir_all(&base_raw).expect("create temp base");
        let base = std::fs::canonicalize(&base_raw).expect("canonicalize temp base");

        let store_dir = base.join("store");
        let codex_home = base.join("codex-home");
        std::fs::create_dir_all(&store_dir).expect("create store dir");
        std::fs::create_dir_all(&codex_home).expect("create codex home");
        let db_path = store_dir.join("tuvis.db");
        let conn = rusqlite::Connection::open(&db_path).expect("open temp sqlite");
        conn.execute_batch("CREATE TABLE t (id INTEGER PRIMARY KEY);")
            .expect("init schema");

        let installed = install_runtime_from_sources(StartupSources {
            conn: &conn,
            raw_db_path: &db_path,
            codex_home: &codex_home,
        });
        let is_assembled = assembled();

        reset_runtime();
        drop(conn);
        let _ = std::fs::remove_dir_all(&base_raw);

        assert!(
            installed.is_some(),
            "macOS POSIX store and codex_home must assemble runtime"
        );
        assert!(is_assembled);
    }
}
