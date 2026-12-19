//! Windows 官方 Codex App **原生队列**通道（默认关闭的独立隔离候选）。
//!
//! # 本文件当前状态（T1 GREEN）
//!
//! 实现 T1 范围：资格评估、票据签发/校验、POST 入口复核与接线。
//! **不实现** T2 的真实 CLI 投递、账本阶段与只读历史升级：
//!
//! * [`evaluate_native_queue_admission`] 按契约 §4.2 对宿主/包/CLI/线程/历史事实
//!   做 fail-closed 判断，返回可冻结的宿主代际与版本事实；
//! * [`send_info_native_queue`] 全部通过时**仅**在 `codex_native_queue_ticket`
//!   写一行单次票据（零 CLI、零 `codex_actions`）；
//! * [`session_send_native_queue`] 做入口复核与票据/过期/宿主代际/未决屏障校验；
//!   合法票据在 T1 固定返回 `503 nq_delivery_unavailable`（T2 替换为真实投递）；
//! * 生产 CLI executor 仍是 **不 spawn** 的 stub；唯一真实调用边界计数点在
//!   `cli_exec_boundary`（测试期由 [`record_cli_exec`] 记账）。
//!
//! 生产宿主探测（T1b/T1c-3）：[`live_host_facts`] 只读采集「唯一运行中官方
//! `ChatGPT.exe` 宿主 + Appx 包身份 + 同包 `codex.exe` 路径/摘要/声明 +
//! 线程空闲/正式历史」。单次 sysinfo 进程快照 + 快照父链筛出唯一主进程，对
//! 该 PID **只开一个** `OpenProcess` 句柄读取映像/包族/包全名/创建时间/存活态；
//! 宿主 exe 与包内 `ChatGPT.exe` 按 `(volume_serial, file_index)` 文件身份对位。
//! 同包 CLI 只从安装根解析为绝对路径，4 段逐段禁重解析点，以
//! `FILE_SHARE_READ` 句柄跨 SHA-256 与两条 `--version` / `queue --help` 探针
//! 持有；argv 数组 + `CREATE_NO_WINDOW` + 双管道完整收流 + 统一 3s 硬截止直接
//! spawn（**不经 shell / PATH / `cmd /c`**），冷探测在 `spawn_blocking` 中执行。
//! 任何一步读不到或不符都返回保守事实，绝不猜邻近版本、绝不借用 PATH CLI。
//!
//! 生产探测内核位于 `#[cfg(windows)] pub(crate) mod host_probe_kernel`，测试与
//! 生产构建共用同一编译单元（消除 `not(test)` 盲区）；测试构建（`cfg(test)`）
//! 只在 [`live_host_facts`] 顶层固定返回保守事实：单测不 spawn 真实 CLI、
//! 不读真实 `~/.codex`。本文件不得操作桌面。
//!
//! 契约：`docs/engineering/specs/2026-12-06-codex-windows-native-queue-contract.md`
//! （§1–§4、§8.1–§8.3）；计划：
//! `docs/engineering/plans/2026-12-06-codex-windows-native-queue-phase1.md` T1。

#![allow(dead_code)] // 部分常量/结构由 T2–T4 消费，本步只建立形状。

use std::path::{Path, PathBuf};

// ============================================================
// 常量（契约命名；单一出处）
// ============================================================

/// 候选开关环境变量：只有 Windows debug + 逐字 `1` 才参与选路。
pub const ENV_SEND: &str = "TUVIS_CODEX_NATIVE_QUEUE_SEND";
/// 候选唯一批准线程环境变量：必须是一条小写 UUID。
pub const ENV_THREAD: &str = "TUVIS_CODEX_NATIVE_QUEUE_THREAD";

/// 候选独立 Cookie 名（与 `mam_device` / `mam_uia_candidate_device` 不互通）。
pub const DEVICE_COOKIE_NAME: &str = "mam_nq_candidate_device";
/// 本机批准设备文件（相对隔离数据根 `TUVIS_HOME`）。
pub const APPROVED_DEVICE_FILE: &str = ".tuvis/codex-native-queue-approved-device";

/// 宿主标识（与 UIA 候选同形；不暴露本机身份）。
pub const HOST_ID: &str = "local";
/// 路由字符串（Rust/HTTP/SQLite 唯一取值）。
pub const ROUTE: &str = "desktop_native_queue";

/// CLI `queue` 有界超时（契约 §5.1；实测约 219ms）。
pub const NQ_CLI_TIMEOUT_MS: u64 = 10_000;

/// 只读声明探针单次有界超时（契约 §4.1.3：`--version` / `queue --help` 各 3s）。
pub const NQ_CLI_PROBE_TIMEOUT_MS: u64 = 3_000;

/// 票据有效期（契约 §2.2：预检到发送的一小段时间，不保留长期写权限）。
pub const NATIVE_QUEUE_TICKET_TTL_MS: i64 = 120_000;

/// 已实测官方包全名（契约 §4.1 / §10.1）。
pub const PINNED_PACKAGE_FULL_NAME: &str = "OpenAI.Codex_26.1201.5006.0_x64__2p2nqsd0c76g0";
/// 已实测官方包族名（契约 §4.1）。
pub const PINNED_PACKAGE_FAMILY_NAME: &str = "OpenAI.Codex_2p2nqsd0c76g0";
/// 已实测包版本段（包全名第二段）。
pub const PINNED_PACKAGE_VERSION: &str = "26.1201.5006.0";
/// 已实测同包 CLI 版本。
pub const PINNED_CLI_VERSION: &str = "0.174.0-alpha.17";
/// 已实测同包 `codex.exe` 文件字节 SHA-256（契约 §10.1；2026-12-06 真机只读算定）。
pub const PINNED_NATIVE_QUEUE_CLI_SHA256: &str =
    "c1ef067ded4f73a84d01bef762949b2003e0d69a12d08397b362b343c199d20a";

// ---- 候选开关 / 作用域拒绝码 ----
pub const NQ_CANDIDATE_DISABLED: &str = "nq_candidate_disabled";
/// 原生队列候选与 UIA 候选双开冲突（T1c-1：`gate` 最前置 503）。
pub const NQ_CANDIDATE_CONFLICT: &str = "nq_candidate_conflict";
pub const NQ_SCOPE_INVALID: &str = "nq_scope_invalid";
pub const NQ_DATA_ROOT_NOT_ISOLATED: &str = "nq_data_root_not_isolated";
pub const NQ_CODEX_HOME_OVERRIDE_FORBIDDEN: &str = "nq_codex_home_override_forbidden";

// ---- 设备 / 线程资格拒绝码 ----
pub const NQ_DEVICE_PENDING_APPROVAL: &str = "nq_device_pending_approval";
pub const NQ_DEVICE_NOT_APPROVED: &str = "nq_device_not_approved";
pub const NQ_THREAD_NOT_APPROVED: &str = "nq_thread_not_approved";
pub const NQ_NOT_APP_SESSION: &str = "nq_not_app_session";
pub const NQ_IPC_PREEMPTED: &str = "nq_ipc_preempted";
pub const NQ_THREAD_BUSY: &str = "nq_thread_busy";
pub const NQ_THREAD_IDLE_UNPROVEN: &str = "nq_thread_idle_unproven";
pub const NQ_ACTION_UNRESOLVED: &str = "nq_action_unresolved";
pub const NQ_FORMAL_HISTORY_UNAVAILABLE: &str = "nq_formal_history_unavailable";

// ---- 宿主 / 包 / CLI 拒绝码 ----
pub const NQ_OFFICIAL_HOST_MISSING: &str = "nq_official_host_missing";
pub const NQ_OFFICIAL_HOST_AMBIGUOUS: &str = "nq_official_host_ambiguous";
pub const NQ_PACKAGE_CLI_UNVERIFIED: &str = "nq_package_cli_unverified";
pub const NQ_CLI_NOT_IN_PACKAGE: &str = "nq_cli_not_in_package";
pub const NQ_CLI_DIGEST_MISMATCH: &str = "nq_cli_digest_mismatch";
pub const NQ_CLI_QUEUE_UNSUPPORTED: &str = "nq_cli_queue_unsupported";

// ---- 票据 / 宿主代际 / 投递阶段拒绝码 ----
pub const NQ_TICKET_INVALID: &str = "nq_ticket_invalid";
pub const NQ_TICKET_EXPIRED: &str = "nq_ticket_expired";
pub const NQ_TICKET_STORE_UNAVAILABLE: &str = "nq_ticket_store_unavailable";
pub const NQ_HOST_GENERATION_CHANGED: &str = "nq_host_generation_changed";
pub const NQ_CLI_TIMEOUT: &str = "nq_cli_timeout";
pub const NQ_INTERRUPTED_IN_FLIGHT: &str = "nq_interrupted_in_flight";

// ---- 本步固定申报 / 投递拒绝码 ----
pub const NQ_ADMISSION_INCOMPLETE: &str = "nq_admission_incomplete";
pub const NQ_DELIVERY_UNAVAILABLE: &str = "nq_delivery_unavailable";
pub const NQ_TEXT_ONLY: &str = "nq_text_only";

// ============================================================
// 候选开关与单线程作用域
// ============================================================

/// 候选开关：必须由专用构建且启动守卫成功（或回环宿主测试入口）建立运行态。
///
/// 普通 Windows debug 即使设了环境变量也不放行；未建立运行态时普通路径行为不变。
pub fn candidate_enabled() -> bool {
    #[cfg(windows)]
    {
        super::codex_native_queue_identity::established().is_some()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// 一条原生队列候选作用域：恰好一条已批准测试线程（A）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeQueueScope {
    pub thread_id: String,
}

impl NativeQueueScope {
    /// 该线程是否就是本轮唯一批准线程。
    pub fn allows(&self, thread_id: &str) -> bool {
        self.thread_id == thread_id
    }
}

/// 作用域非法（缺失、非单条、非小写 UUID）。fail-closed，绝不等同于「无限制」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeQueueScopeError {
    Invalid,
}

/// 从原始环境值解析作用域（纯函数；不读进程环境）。
///
/// 只接受**逐字**一条小写 UUID（36 字符、连字符位置固定、十六进制小写）。
/// 不做 trim、不做大小写归一：已设置但不确定的值必须 fail-closed。
pub fn scope_from_value(raw: Option<&str>) -> Result<NativeQueueScope, NativeQueueScopeError> {
    let Some(raw) = raw else {
        return Err(NativeQueueScopeError::Invalid);
    };
    let bytes = raw.as_bytes();
    let shape_ok = bytes.len() == 36
        && bytes.iter().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                *byte == b'-'
            } else {
                byte.is_ascii_digit() || matches!(byte, b'a'..=b'f')
            }
        });
    if !shape_ok {
        return Err(NativeQueueScopeError::Invalid);
    }
    Ok(NativeQueueScope {
        thread_id: raw.to_string(),
    })
}

/// 解析当前进程的候选作用域。
///
/// 候选关闭时仍可解析（调用方先检查 [`candidate_enabled`]）；缺失/非法一律
/// `Invalid`，不回落成「未设置 = 不限制」。
pub fn candidate_scope() -> Result<NativeQueueScope, NativeQueueScopeError> {
    scope_from_value(std::env::var(ENV_THREAD).ok().as_deref())
}

// ============================================================
// 隔离数据根与本机批准设备
// ============================================================

/// 候选必须使用显式、可核验且与日用根不重叠的隔离数据根。
///
/// T1c-1（复审 P1-2）：**独立实现**，不再复用 `codex_uia_scope`（解除对 UIA
/// `STARTUP_SCOPE` 的隐式耦合，并额外排除 UIA 候选的归属标记/批准文件）。
///
/// 可编码判据：
/// * `TUVIS_HOME` 非空、绝对盘符路径、无 `..` 段，自身与（若存在）`.tuvis`、
///   批准文件均无 `FILE_ATTRIBUTE_REPARSE_POINT`；
/// * 规范化后不等于用户主目录、不与 `home\.tuvis` 重叠或互为父子；
/// * 目录内不得存在 `.tuvis-windows-uia-candidate-owner` 或
///   `.tuvis\codex-uia-approved-device`（双候选根混用一律拒绝）。
///
/// 返回规范化后的隔离根（批准文件与绑库检查共用）。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn candidate_data_root_isolated() -> Result<PathBuf, &'static str> {
    use std::path::Component;

    const NOT_ISOLATED: &str = NQ_DATA_ROOT_NOT_ISOLATED;
    if !cfg!(debug_assertions) {
        return Err(NOT_ISOLATED);
    }
    let raw = std::env::var_os("TUVIS_HOME")
        .filter(|value| !value.is_empty())
        .ok_or(NOT_ISOLATED)?;
    let raw_path = Path::new(&raw);
    if !raw_path.is_absolute()
        || raw_path
            .components()
            .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(NOT_ISOLATED);
    }
    // TUVIS_HOME 自身不得是重解析点/目录联接。
    if has_reparse_point(raw_path)? {
        return Err(NOT_ISOLATED);
    }
    let root = std::fs::canonicalize(raw_path).map_err(|_| NOT_ISOLATED)?;
    if !root.is_dir() {
        return Err(NOT_ISOLATED);
    }
    let home = dirs::home_dir().ok_or(NOT_ISOLATED)?;
    let home = std::fs::canonicalize(home).map_err(|_| NOT_ISOLATED)?;
    if root == home {
        return Err(NOT_ISOLATED);
    }
    let daily_data = home.join(".tuvis");
    if root.starts_with(&daily_data) || daily_data.starts_with(&root) {
        return Err(NOT_ISOLATED);
    }
    // `.tuvis` 若已存在：必须是真实目录（无重解析点），且不得指向日用账本目录。
    let data = root.join(".tuvis");
    match std::fs::symlink_metadata(&data) {
        Ok(meta) => {
            if has_reparse_meta(&meta) || !meta.file_type().is_dir() {
                return Err(NOT_ISOLATED);
            }
            let canonical_data = std::fs::canonicalize(&data).map_err(|_| NOT_ISOLATED)?;
            if !canonical_data.starts_with(&root) {
                return Err(NOT_ISOLATED);
            }
            if let Ok(daily_meta) = std::fs::symlink_metadata(&daily_data) {
                if daily_meta.file_type().is_dir()
                    && std::fs::canonicalize(&daily_data).ok().as_deref() == Some(&canonical_data)
                {
                    return Err(NOT_ISOLATED);
                }
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(NOT_ISOLATED),
    }
    // 与 UIA 候选根互斥：归属标记与 UIA 批准文件不得出现在 NQ 根内。
    if std::fs::symlink_metadata(root.join(".tuvis-windows-uia-candidate-owner")).is_ok()
        || std::fs::symlink_metadata(root.join(".tuvis").join("codex-uia-approved-device")).is_ok()
    {
        return Err(NOT_ISOLATED);
    }
    Ok(root)
}

/// 路径本身是否带 `FILE_ATTRIBUTE_REPARSE_POINT`（不存在/不可读 → 视为不可核验）。
#[cfg(target_os = "macos")]
fn has_reparse_point(path: &Path) -> Result<bool, &'static str> {
    let meta = std::fs::symlink_metadata(path).map_err(|_| NQ_DATA_ROOT_NOT_ISOLATED)?;
    Ok(meta.file_type().is_symlink())
}

#[cfg(target_os = "macos")]
fn has_reparse_meta(meta: &std::fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

#[cfg(windows)]
fn has_reparse_point(path: &Path) -> Result<bool, &'static str> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => Ok(has_reparse_meta(&meta)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(NQ_DATA_ROOT_NOT_ISOLATED),
    }
}

#[cfg(windows)]
fn has_reparse_meta(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
}

/// `CODEX_HOME` 非法覆盖检查（契约 §4.2 第 3 行）。
///
/// 只允许「未设置」，或已设置且无重解析点并**精确等于**默认
/// `%USERPROFILE%\.codex`。空串、自定义子目录与其它路径一律
/// `nq_codex_home_override_forbidden`（消除历史「home 下任意目录放行」双源漂移）。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn codex_home_override_refusal() -> Option<&'static str> {
    let raw = std::env::var_os("CODEX_HOME")?;
    let refuse = || Some(NQ_CODEX_HOME_OVERRIDE_FORBIDDEN);
    if raw.is_empty() {
        return refuse();
    }
    let raw_path = Path::new(&raw);
    if !raw_path.is_absolute() || has_reparse_point(raw_path) != Ok(false) {
        return refuse();
    }
    let Ok(custom) = std::fs::canonicalize(raw_path) else {
        return refuse();
    };
    let Some(home) = dirs::home_dir() else {
        return refuse();
    };
    let Ok(default) = std::fs::canonicalize(home.join(".codex")) else {
        // 默认资料根不存在 = 无法证明「精确等于默认」，必须 fail-closed。
        return refuse();
    };
    (custom != default).then_some(NQ_CODEX_HOME_OVERRIDE_FORBIDDEN)
}

/// 读取隔离根下本机批准文件（无重解析点、常规文件、规范化仍在根内）。
#[cfg(any(windows, target_os = "macos"))]
fn approved_device_file(root: &Path) -> Option<String> {
    use std::io::Read;
    let path = root.join(APPROVED_DEVICE_FILE);
    if has_reparse_point(&path) != Ok(false)
        || !std::fs::symlink_metadata(&path).ok()?.file_type().is_file()
    {
        return None;
    }
    let canonical = std::fs::canonicalize(&path).ok()?;
    if !canonical.starts_with(root) {
        return None;
    }
    let mut raw = String::new();
    std::fs::File::open(path)
        .ok()?
        .take(257)
        .read_to_string(&mut raw)
        .ok()?;
    let id = raw.trim();
    (raw.len() <= 256
        && !id.is_empty()
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
    .then(|| id.to_owned())
}

/// 本机批准的配对设备 ID（只读隔离根下的批准文件）。
///
/// 与 UIA 候选同纪律：只认本机文件，不接受远程写入；文件必须是常规文件、
/// 规范化路径仍在隔离根内、内容是单个短设备 ID。任何不符 → `None`（fail-closed）。
/// 根部不满足 NQ 隔离判据（含 UIA 标记/批准文件、重解析点）时同样 `None`。
#[cfg(windows)]
pub(crate) fn approved_device() -> Option<String> {
    if !candidate_enabled() {
        return None;
    }
    let root = candidate_data_root_isolated().ok()?;
    approved_device_file(&root)
}

/// 实际打开的 `main` SQLite 库是否绑定在给定隔离根之内（复审 P0「入口绑库」）。
///
/// 判据经 SQLite 只读 `PRAGMA database_list` 取出 `main` 库文件路径：
/// * 磁盘文件库：规范化路径必须位于隔离根之下（生产构建进一步要求严格等于
///   `<root>\.tuvis\tuvis.db`）；
/// * 内存库（路径为空）：仅 `cfg(test)` 放行，生产构建一律拒绝。
///
/// 任何读不到/规范化失败/越界 → `false`（fail-closed，调用方零写拒绝）。
///
/// 只做一个 `PRAGMA` 读；`DeviceStore::with` 不可重入，调用方必须把它与
/// `device_valid` / `touch_device` 放在**同一次** `with` 闭包内（gate 即如此）。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn conn_store_bound_to_root(conn: &rusqlite::Connection, root: &Path) -> bool {
    let main_file = (|| -> rusqlite::Result<Option<String>> {
        let mut statement = conn.prepare("PRAGMA database_list")?;
        let mut rows = statement.query([])?;
        let mut main = None;
        while let Some(row) = rows.next()? {
            let name: String = row.get(1)?;
            if name == "main" {
                main = row.get::<_, Option<String>>(2)?;
            }
        }
        Ok(main)
    })();
    let Ok(main_file) = main_file else {
        return false;
    };
    match main_file.as_deref().filter(|value| !value.is_empty()) {
        Some(file) => {
            let Ok(db) = std::fs::canonicalize(file) else {
                return false;
            };
            if !db.starts_with(root) {
                return false;
            }
            #[cfg(not(test))]
            if db != root.join(".tuvis").join("tuvis.db") {
                return false;
            }
            true
        }
        None => cfg!(test),
    }
}

/// 本机批准设备 + **实际打开的 SQLite 库**绑定（契约 §4.2 第 4 行；复审 P1-2）。
///
/// 除批准文件本身外，还要求 [`conn_store_bound_to_root`]：批准的设备只对
/// 打开在同一个隔离根内的库生效。任何读不到/不一致 → `None`（零写拒绝）。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn approved_device_for_conn(conn: &rusqlite::Connection) -> Option<String> {
    if !candidate_enabled() {
        return None;
    }
    let root = candidate_data_root_isolated().ok()?;
    let approved = approved_device_file(&root)?;
    conn_store_bound_to_root(conn, &root).then_some(approved)
}

#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn approved_device_for_store(
    store: &crate::remote::pairing::DeviceStore,
) -> Option<String> {
    if !candidate_enabled() {
        return None;
    }
    let root = candidate_data_root_isolated().ok()?;
    let approved = approved_device_file(&root)?;
    if !store.with(|conn| conn_store_bound_to_root(conn, &root)) {
        return None;
    }
    Some(approved)
}

/// 本机批准设备与**绑定连接**的共享闭包判据（GET/POST 预检与冻结入口唯一实现）。
///
/// 绝不允许在 `store.with` / SQLite 事务闭包内访问 `st.store`（会重入
/// `Mutex<Connection>` 死锁）；一律只读当前事务连接。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn is_device_approved_conn(conn: &rusqlite::Connection, device_id: &str) -> bool {
    approved_device_for_conn(conn).as_deref() == Some(device_id)
}

/// 原生队列候选是否与任一 UIA 候选开关/作用域配置双开（复审 P0-2）。
///
/// 判据：NQ 候选开启，且 UIA 的开关/线程/ A-only/候选端口任一环境变量被设置。
/// **`"0"` 显式关闭例外只允许 `TUVIS_CODEX_UIA_SEND` 一个变量**；其余三个变量
/// 只要存在（任意值，含空串/`"0"`）即视为双开误配（复审 P1-5）。双开是服务端
/// 误配故障：`gate` 最前置统一 `503 nq_candidate_conflict`。
pub fn dual_candidate_conflict() -> bool {
    if !candidate_enabled() {
        return false;
    }
    if std::env::var_os("TUVIS_CODEX_UIA_SEND")
        .is_some_and(|value| value != std::ffi::OsString::from("0"))
    {
        return true;
    }
    [
        "TUVIS_CODEX_UIA_THREADS",
        "TUVIS_CODEX_UIA_A_ONLY",
        "TUVIS_WINDOWS_UIA_CANDIDATE_PORT",
    ]
    .iter()
    .any(|key| std::env::var_os(key).is_some())
}

/// 配对分区摘要（不暴露设备 ID；契约 §2.2 域分离 SHA-256）。
pub(crate) fn pairing_scope(device_id: &str) -> String {
    domain_digest(
        b"tuvis/native-queue-pairing-scope/v1\0",
        device_id.as_bytes(),
    )
}

/// 票据摘要（明文 token 绝不落库；契约 §2.2 域分离 SHA-256）。
pub(crate) fn ticket_digest(token: &str) -> String {
    domain_digest(b"tuvis/native-queue-ticket/v1\0", token.as_bytes())
}

/// 宿主代际摘要（对前端只下发不透明摘要，不暴露 PID；契约 §2.2）。
pub(crate) fn host_generation_digest(raw_generation: &str) -> String {
    domain_digest(
        b"tuvis/native-queue-host-gen/v1\0",
        raw_generation.as_bytes(),
    )
}

fn domain_digest(domain: &[u8], payload: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    hash.update(domain);
    hash.update(payload);
    hash.finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

// ============================================================
// 宿主事实与资格评估（契约 §4.2）
// ============================================================

/// 一次资格评估需要的宿主/CLI/线程/历史事实。
///
/// 测试路径由 [`install_test_host_facts`] 注入；生产路径由 [`live_host_facts`]
/// 只读采集（T1b）。任何读不到或不符的字段保持 `None`/`false` = 保守拒绝。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeQueueHostFacts {
    /// 运行中官方宿主是否唯一（0 个或多于 1 个均不得放行）。
    pub host_unique: bool,
    pub package_full_name: Option<String>,
    pub package_family_name: Option<String>,
    pub install_root: Option<PathBuf>,
    pub host_exe: Option<PathBuf>,
    pub host_pid: Option<u32>,
    /// 进程创建时间（100ns 或等价稳定串），与包全名/PID 组成宿主代际。
    pub host_create_time: Option<String>,
    pub cli_path: Option<PathBuf>,
    pub cli_sha256: Option<String>,
    pub cli_version: Option<String>,
    pub queue_help_ok: bool,
    /// `Some(false)` = 已证空闲；`Some(true)` = 忙；`None` = 无法证明。
    pub thread_idle: Option<bool>,
    /// 正式历史快照完整且 `session_meta_id == A`。
    pub formal_snapshot_complete: bool,
    /// 同实例 IPC 已证且当前可用（已证可用时不得被本候选抢占）。
    pub ipc_verified: bool,
}

/// 通过资格评估后可冻结的准入事实（票据只存这些，不存明文 token）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeQueueAdmission {
    /// 内部原始串 `"{package_full_name}:{pid}:{create_time}"`，不直接下发前端。
    pub host_generation: String,
    pub package_version: String,
    pub cli_version: String,
}

/// 同实例 IPC 发送投影的最小准入事实（T1c-2 测试缝形状）。
///
/// 本步只建立数据形状：生产路径尚未消费（`candidate_ipc_send_admission` 接线
/// 留给 T1c-2）。字段语义镜像 `projection_for_admission` 的必要结论：
/// `verified` = Send 已取证可用；`stale` = 投影失效；`pending_empty` = 无未决
/// 意图；`runtime_status` = 线程运行时状态（`"active"` 表示正在运行）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct NativeQueueIpcAdmissionFacts {
    pub verified: bool,
    pub stale: bool,
    pub pending_empty: bool,
    pub runtime_status: String,
}

/// 资格拒绝（契约 §4.2 拒绝码表）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeQueueRefusal {
    OfficialHostMissing,
    OfficialHostAmbiguous,
    PackageCliUnverified,
    CliNotInPackage,
    CliDigestMismatch,
    CliQueueUnsupported,
    ThreadBusy,
    ThreadIdleUnproven,
    FormalHistoryUnavailable,
    IpcPreempted,
    AdmissionIncomplete,
}

impl NativeQueueRefusal {
    pub fn code(self) -> &'static str {
        match self {
            Self::OfficialHostMissing => NQ_OFFICIAL_HOST_MISSING,
            Self::OfficialHostAmbiguous => NQ_OFFICIAL_HOST_AMBIGUOUS,
            Self::PackageCliUnverified => NQ_PACKAGE_CLI_UNVERIFIED,
            Self::CliNotInPackage => NQ_CLI_NOT_IN_PACKAGE,
            Self::CliDigestMismatch => NQ_CLI_DIGEST_MISMATCH,
            Self::CliQueueUnsupported => NQ_CLI_QUEUE_UNSUPPORTED,
            Self::ThreadBusy => NQ_THREAD_BUSY,
            Self::ThreadIdleUnproven => NQ_THREAD_IDLE_UNPROVEN,
            Self::FormalHistoryUnavailable => NQ_FORMAL_HISTORY_UNAVAILABLE,
            Self::IpcPreempted => NQ_IPC_PREEMPTED,
            Self::AdmissionIncomplete => NQ_ADMISSION_INCOMPLETE,
        }
    }
}

fn refusal_reason(code: &str) -> &'static str {
    match code {
        NQ_SCOPE_INVALID => "候选线程作用域缺失或不是一条合法小写 UUID",
        NQ_DATA_ROOT_NOT_ISOLATED => "候选数据根不是隔离根，或无法与日用目录区分",
        NQ_CODEX_HOME_OVERRIDE_FORBIDDEN => "CODEX_HOME 指向非授权覆盖目录",
        NQ_THREAD_NOT_APPROVED => "当前会话不是本轮批准的原线程 A",
        NQ_NOT_APP_SESSION => "当前线程不是 Codex App 会话形态",
        NQ_OFFICIAL_HOST_MISSING => "未发现运行中的官方 Codex 宿主",
        NQ_OFFICIAL_HOST_AMBIGUOUS => "运行中的官方 Codex 宿主身份不唯一",
        NQ_PACKAGE_CLI_UNVERIFIED => "官方包与同包 CLI 组合不在已验白名单内",
        NQ_CLI_NOT_IN_PACKAGE => "CLI 不是官方安装包根内的绝对路径",
        NQ_CLI_DIGEST_MISMATCH => "同包 CLI 文件摘要与钉定值不符",
        NQ_CLI_QUEUE_UNSUPPORTED => "同包 CLI 未通过 queue 子命令声明检查",
        NQ_THREAD_BUSY => "当前线程有活动回合，第一阶段仅在空闲时允许原生队列发送",
        NQ_THREAD_IDLE_UNPROVEN => "无法证明当前线程空闲",
        NQ_ACTION_UNRESOLVED => "该会话有未确认的发送动作，请先到 Windows 电脑上核对",
        NQ_FORMAL_HISTORY_UNAVAILABLE => "正式历史快照不可读或不完整",
        NQ_IPC_PREEMPTED => "已证可用的同实例 IPC 优先",
        _ => "原生队列资格未通过",
    }
}

/// 路径比较串：反斜杠→斜杠、剥掉 `\\?\` 长路径前缀、去尾斜杠、转小写。
///
/// 只用于同形比较，不用于打开文件；Windows 路径大小写不敏感，比较前必须归一。
fn normalized_path_text(raw: &str) -> String {
    let slashed = raw.replace('\\', "/");
    let trimmed = slashed.strip_prefix("//?/").unwrap_or(&slashed);
    trimmed.trim_end_matches('/').to_ascii_lowercase()
}

fn normalized_path(path: &Path) -> String {
    normalized_path_text(&path.to_string_lossy())
}

/// `child` 规范化后是否等于 `root` 或位于 `root` 之下（按路径段，大小写不敏感）。
fn path_within_root(child: &Path, root: &Path) -> bool {
    let child = normalized_path(child);
    let root = normalized_path(root);
    !root.is_empty() && (child == root || child.starts_with(&format!("{root}/")))
}

/// 两个路径规范化后是否同一（大小写不敏感；不解析链接）。
fn paths_equal(left: &Path, right: &Path) -> bool {
    normalized_path(left) == normalized_path(right)
}

/// 同包 CLI 路径必须逐字等于 `install_root/app/resources/codex.exe`（不回退 PATH）。
fn cli_path_in_package(cli_path: &Path, install_root: &Path) -> bool {
    let expected = install_root.join("app").join("resources").join("codex.exe");
    normalized_path(cli_path) == normalized_path(&expected)
}

// ------------------------------------------------------------------
// T1c-3 生产探测内核纯 helper（文件身份 / 严格声明判定）
// ------------------------------------------------------------------

/// 打开文件并取 `(volume_serial, file_index)`；打不开、目录或身份为 0 → `None`。
///
/// 跟随符号链接（取最终目标身份）：同名不同文件/缺失都得不到身份，绝不 panic。
#[cfg(windows)]
fn file_identity(path: &Path) -> Option<(u32, u64)> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };
    let file = std::fs::File::open(path).ok()?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }.ok()?;
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    (index != 0).then_some((info.dwVolumeSerialNumber, index))
}

/// 两个路径是否指向同一文件实体（`GetFileInformationByHandle` 的
/// `(volume_serial, file_index)` 逐字相等）。
///
/// 同一路径、硬链接、大小写/短名/卷别名差异 → true；同名不同文件、缺失路径、
/// 打不开或身份为 0 → false。绝不 panic、绝不按字符串猜。
#[cfg(windows)]
pub(crate) fn same_file_identity(a: &Path, b: &Path) -> bool {
    file_identity(a).is_some_and(|left| file_identity(b) == Some(left))
}

/// 非 Windows 主机没有 `GetFileInformationByHandle`：保守 `false`。
#[cfg(not(windows))]
pub(crate) fn same_file_identity(_a: &Path, _b: &Path) -> bool {
    false
}

/// `codex.exe --version` 严格结论：`exit_code == Some(0)` 且 **stdout** 含钉定
/// CLI 版本；stderr 内容不改变结果（按测试口径）。
///
/// 调用方必须先保证 stdout/stderr 是两路各自完整收流且无 IO 错的独立文本；
/// 任一管道失败/超时的调用方结论是 `None`，不得用本函数放行。
pub(crate) fn version_output_ok(exit_code: Option<i32>, stdout: &str, _stderr: &str) -> bool {
    exit_code == Some(0) && stdout.contains(PINNED_CLI_VERSION)
}

/// `codex.exe queue --help` 严格结论：`exit_code == Some(0)` 且 **stdout** 同时
/// 声明 `--thread` 与 `--message`；其余（含空 stdout、stderr 有错）一律 `false`。
///
/// 与 [`version_output_ok`] 同纪律：只作声明检查，不能让未验新版本放行
/// （白名单判定在评估层）。
pub(crate) fn queue_help_output_ok(exit_code: Option<i32>, stdout: &str, _stderr: &str) -> bool {
    exit_code == Some(0) && stdout.contains("--thread") && stdout.contains("--message")
}

/// 宿主链（宿主/包/同包 CLI/摘要/版本/声明）是否已全部通过，足以继续读线程
/// 与正式历史事实。逐项镜像 [`evaluate_native_queue_admission`] 第 1–5 步。
fn host_chain_ready(facts: &NativeQueueHostFacts) -> bool {
    facts.host_unique
        && facts.host_pid.is_some()
        && facts
            .host_create_time
            .as_deref()
            .is_some_and(|value| !value.is_empty())
        && facts.package_full_name.as_deref() == Some(PINNED_PACKAGE_FULL_NAME)
        && facts.package_family_name.as_deref() == Some(PINNED_PACKAGE_FAMILY_NAME)
        && facts.install_root.as_deref().is_some_and(|root| {
            facts
                .cli_path
                .as_deref()
                .is_some_and(|path| cli_path_in_package(path, root))
        })
        && facts
            .cli_sha256
            .as_deref()
            .is_some_and(|value| value.eq_ignore_ascii_case(PINNED_NATIVE_QUEUE_CLI_SHA256))
        && facts.cli_version.as_deref() == Some(PINNED_CLI_VERSION)
        && facts.queue_help_ok
}

/// **只**验宿主链的准入（P0-2：普通实例不消费「宣告的」忙闲/历史）。
///
/// 与 [`evaluate_native_queue_admission`] 的差别：本函数**不读** `thread_idle` /
/// `formal_snapshot_complete` / `ipc_verified` —— 那三项在普通实例必须由真实
/// reader（`ReadBusyA` / `CaptureWatermarkA`）现场取证，不能拿注入事实顶替。
///
/// 通过后返回 `(host_generation, package_version, cli_version)`；三者都来自
/// **真实**宿主/包/CLI 事实（不是常量）。
pub(crate) fn evaluate_host_chain_only(
    facts: &NativeQueueHostFacts,
) -> Result<(String, String, String), NativeQueueRefusal> {
    if !facts.host_unique {
        return Err(if facts.host_pid.is_none() {
            NativeQueueRefusal::OfficialHostMissing
        } else {
            NativeQueueRefusal::OfficialHostAmbiguous
        });
    }
    if !host_chain_ready(facts) {
        return Err(NativeQueueRefusal::PackageCliUnverified);
    }
    let host_generation =
        host_generation_of(facts).ok_or(NativeQueueRefusal::OfficialHostMissing)?;
    let package_version = facts
        .package_full_name
        .as_deref()
        .and_then(|full| full.split('_').nth(1))
        .filter(|value| *value == PINNED_PACKAGE_VERSION)
        .ok_or(NativeQueueRefusal::PackageCliUnverified)?
        .to_string();
    let cli_version = facts
        .cli_version
        .clone()
        .ok_or(NativeQueueRefusal::PackageCliUnverified)?;
    Ok((host_generation, package_version, cli_version))
}

/// 宿主代际原串：`"{package_full_name}:{pid}:{create_time}"`。
pub(crate) fn host_generation_of(facts: &NativeQueueHostFacts) -> Option<String> {
    let full = facts
        .package_full_name
        .as_deref()
        .filter(|v| !v.is_empty())?;
    let pid = facts.host_pid?;
    let created = facts
        .host_create_time
        .as_deref()
        .filter(|v| !v.is_empty())?;
    Some(format!("{full}:{pid}:{created}"))
}

/// 共享资格评估入口（GET 与 POST 共用；契约 §4.2）。
///
/// 判定顺序与拒绝码严格对齐契约表：宿主唯一性 → 包身份 → 同包 CLI 路径 →
/// CLI 摘要 → 包/CLI 组合与 `queue --help` 声明 → 线程空闲 → 正式历史完整性 →
/// 同实例 IPC 抢占。跨通道未决屏障由调用方在写事务内另行检查。
pub fn evaluate_native_queue_admission(
    _thread_id: &str,
    facts: &NativeQueueHostFacts,
) -> Result<NativeQueueAdmission, NativeQueueRefusal> {
    // 1. 官方宿主唯一性：0 个 → missing；多于 1 个（或身份歧义）→ ambiguous。
    if !facts.host_unique {
        return Err(if facts.host_pid.is_none() {
            NativeQueueRefusal::OfficialHostMissing
        } else {
            NativeQueueRefusal::OfficialHostAmbiguous
        });
    }
    if facts.host_pid.is_none() || facts.host_create_time.as_deref().is_none_or(str::is_empty) {
        return Err(NativeQueueRefusal::OfficialHostMissing);
    }

    // 2. MSIX 系统包身份（包族名 + 精确包全名）。
    let Some(package_full_name) = facts
        .package_full_name
        .as_deref()
        .filter(|value| *value == PINNED_PACKAGE_FULL_NAME)
    else {
        return Err(NativeQueueRefusal::PackageCliUnverified);
    };
    if facts.package_family_name.as_deref() != Some(PINNED_PACKAGE_FAMILY_NAME) {
        return Err(NativeQueueRefusal::PackageCliUnverified);
    }
    let package_version = package_full_name
        .split('_')
        .nth(1)
        .filter(|value| *value == PINNED_PACKAGE_VERSION)
        .ok_or(NativeQueueRefusal::PackageCliUnverified)?
        .to_string();

    // 3. CLI 必须是官方安装包根内的同包绝对路径（严禁 PATH 回退）。
    let (Some(cli_path), Some(install_root)) =
        (facts.cli_path.as_deref(), facts.install_root.as_deref())
    else {
        return Err(NativeQueueRefusal::CliNotInPackage);
    };
    if !cli_path_in_package(cli_path, install_root) {
        return Err(NativeQueueRefusal::CliNotInPackage);
    }

    // 4. 文件字节 SHA-256 必须命中已实测钉定值。
    let digest_ok = facts
        .cli_sha256
        .as_deref()
        .is_some_and(|value| value.eq_ignore_ascii_case(PINNED_NATIVE_QUEUE_CLI_SHA256));
    if !digest_ok {
        return Err(NativeQueueRefusal::CliDigestMismatch);
    }

    // 5. 包与 CLI 组合必须命中已验白名单；`queue --help` 只是声明检查，不能
    //    让未验新版本放行。
    let Some(cli_version) = facts
        .cli_version
        .as_deref()
        .filter(|value| !value.is_empty())
    else {
        return Err(NativeQueueRefusal::PackageCliUnverified);
    };
    if cli_version != PINNED_CLI_VERSION {
        return Err(NativeQueueRefusal::PackageCliUnverified);
    }
    if !facts.queue_help_ok {
        return Err(NativeQueueRefusal::CliQueueUnsupported);
    }

    // 6. 线程空闲证明：必须明确空闲；未知与忙态都不放行。
    match facts.thread_idle {
        Some(false) => {}
        Some(true) => return Err(NativeQueueRefusal::ThreadBusy),
        None => return Err(NativeQueueRefusal::ThreadIdleUnproven),
    }

    // 7. 正式历史必须存在、完整且 `session_meta_id == A`（事实由采集侧保证）。
    if !facts.formal_snapshot_complete {
        return Err(NativeQueueRefusal::FormalHistoryUnavailable);
    }

    // 8. 已证且当前可用的同实例 IPC 不得被本候选抢占。
    if facts.ipc_verified {
        return Err(NativeQueueRefusal::IpcPreempted);
    }

    let host_generation =
        host_generation_of(facts).ok_or(NativeQueueRefusal::OfficialHostMissing)?;
    Ok(NativeQueueAdmission {
        host_generation,
        package_version,
        cli_version: cli_version.to_string(),
    })
}

/// GET `session-send-info` 与 POST `session-send` **共用**的完整资格结论
/// （契约 §4.2；T1c-2 复审 P1-1）。
///
/// 两入口必须消费同一份判定，避免「预检说可以、发送时漂移」的口径分裂。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NativeQueueEligibility {
    /// 同实例 IPC 已取证可用：本候选不抢占（GET 让旧路径申报 `desktop_ipc`，
    /// POST 明确 `409 nq_ipc_preempted`）。`Some(key)` = 已核准且必须透传的
    /// 同实例键（复审 P1-3）；`None` 仅测试事实缝可达。
    IpcVerified(Option<crate::services::codex_desktop_ipc::types::ThreadKey>),
    /// IPC 投影新鲜但忙/有未决意图：`nq_ipc_preempted`。
    IpcPreempted,
    /// 全部资格通过，可继续签票/复核票据。
    Allowed(NativeQueueAdmission),
    /// 静态前置违例（作用域/隔离根/CODEX_HOME/设备批准/线程与 App 形态）：
    /// GET 申报不可注入，POST → 403（零写）。
    StaticRefused(&'static str),
    /// 动态资格违例（IPC/宿主/CLI/空闲/历史/屏障）：GET 申报不可注入，
    /// POST → 409 带精确 `reasonCode`（零写）。
    DynamicRefused(&'static str),
}

/// 同实例 IPC 投影的准入结论（测试构建优先读 [`test_ipc_admission`] 注入事实，
/// 生产构建消费真实 [`candidate_ipc_send_admission_read_only`]）。
///
/// NQ 只做**准入读**：生产投影不得触发持久提示写入（复审 P1-3），因此使用
/// adapter 的纯读投影变体，而不是会入队写穿提示的 `projection_for_admission`。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) async fn nq_ipc_send_admission(
    st: &crate::remote::server::RemoteState,
    key: &crate::services::codex_desktop_ipc::types::ThreadKey,
) -> NativeQueueIpcAdmissionFacts {
    #[cfg(all(test, windows))]
    if let Some(facts) = test_ipc_admission() {
        return facts;
    }
    let (verified, nq_allowed) = candidate_ipc_send_admission_read_only(st, key).await;
    NativeQueueIpcAdmissionFacts {
        verified,
        stale: !verified && !nq_allowed,
        pending_empty: nq_allowed,
        runtime_status: if nq_allowed {
            "idle".into()
        } else {
            "active".into()
        },
    }
}

/// IPC 投影结论是否允许 Native Queue 继续（未取证但也没有新鲜忙/未决意图）。
#[cfg(any(windows, target_os = "macos"))]
async fn candidate_ipc_send_admission_read_only(
    st: &crate::remote::server::RemoteState,
    key: &crate::services::codex_desktop_ipc::types::ThreadKey,
) -> (bool, bool) {
    use crate::services::codex_desktop_ipc::capability::{CodexOperation, EvidenceSource};
    let ipc = st
        .codex_control
        .adapter
        .projection_read_only_for_admission(key)
        .await;
    if ipc.stale {
        return (false, true);
    }
    let verified = ipc
        .effective_operations
        .operations
        .get(&CodexOperation::Send)
        .is_some_and(|status| status.allowed && status.evidence != EvidenceSource::None);
    (
        verified,
        !verified && ipc.pending.is_empty() && ipc.runtime_status != "active",
    )
}

#[cfg(windows)]
fn ipc_projection_allows_nq(facts: &NativeQueueIpcAdmissionFacts) -> bool {
    !facts.stale && facts.pending_empty && facts.runtime_status != "active"
}

/// 静态前置资格（契约 §4.2 第 1–5 行）：全部是纯本机事实，**绝不**触发宿主 /
/// CLI / 正式历史探测（复审 P1-2 检查序）。
///
/// POST 用它在票据事务之前把「静态 403」与「动态 409」分开：静态违例零写拒绝，
/// 通过后才进入票据检查/过期封印；过期封印因此不受忙态/IPC/宿主换代影响
/// （复审 P1-6）。
///
/// 第 6 步（绑定复核）**不在本函数内**：它走隔离读者（`VerifyBoundA`）子进程，
/// 是**阻塞**调用，必须在受控阻塞边界内执行（见 [`evaluate_static_admission_reader`]）。
/// 本函数只做**零阻塞**的纯本机事实判定。
#[cfg(windows)]
pub(crate) fn evaluate_static_admission(
    st: &crate::remote::server::RemoteState,
    device_id: &str,
    session: &crate::session::Session,
) -> Result<(), &'static str> {
    // 1. 候选开关与双开互斥。
    if !candidate_enabled() {
        return Err(NQ_CANDIDATE_DISABLED);
    }
    if dual_candidate_conflict() {
        return Err(NQ_CANDIDATE_CONFLICT);
    }
    let Ok(scope) = candidate_scope() else {
        return Err(NQ_SCOPE_INVALID);
    };
    // 2. 隔离数据根（含批准文件与“实际打开的库”绑定）。
    if candidate_data_root_isolated().is_err() {
        return Err(NQ_DATA_ROOT_NOT_ISOLATED);
    }
    // 3. CODEX_HOME 只允许未设置或精确等于默认 `.codex`。
    if let Some(code) = codex_home_override_refusal() {
        return Err(code);
    }
    // 4. 设备有效且获本机批准（绑定当前打开的库）。
    if approved_device_for_store(&st.store).as_deref() != Some(device_id) {
        return Err(NQ_DEVICE_NOT_APPROVED);
    }
    // 5. 线程白名单与 App 形态（早于任何宿主探测）。
    if session.agent_type.tool_id() != "codex" || !scope.allows(&session.id) {
        return Err(NQ_THREAD_NOT_APPROVED);
    }
    if session.form != crate::session::ProcessForm::App {
        return Err(NQ_NOT_APP_SESSION);
    }
    Ok(())
}

/// 静态资格第 6 步：绑定复核走**隔离读者**（`VerifyBoundA`）。
///
/// Task 1：父端**不再**自己开库比对 FileId 与首行（`verify_unchanged` 的证明部分）；
/// 改由读者子进程在本次绑定内完成「已批准对象 / 索引指针 / 首行」复核并显式关闭。
///
/// **阻塞边界**：`run_once` 是同步函数但会启动子进程并阻塞（预算 1500 ms），因此
/// 调用方必须在 `spawn_blocking` 内调用本函数（见 [`evaluate_static_admission_reader`]）。
/// 本函数**不**跨 `.await` 携带 `rusqlite::Connection`、事务或文件句柄——它只
/// 读运行态里的不可变描述。
///
/// `client` = 本次调用的读者端口 `Arc`：**必须在移入 blocking 闭包前捕获**
/// （`cfg(test)` 的注入缝是线程局部的，跨线程不可见——见设计 §1）。
///
/// # 结构化保证：退路在生产构建里**不存在**
///
/// 「读者路径未建立 → 退回父端复核」这条退路**只在测试/回环构建里存在**
///（`#[cfg(any(test, feature = "native-queue-e2e"))]` 门控）。生产候选构建
/// （`native-queue-phase1-candidate`，不带 `test`、不带 `native-queue-e2e`）
/// **编译产物里没有这条分支**——不是「不触发」而是「不存在」。
///
/// 因此：即使将来有人改了启动接线顺序、或在 `resolve_via_reader` 之前建立了
/// 定位器，生产构建也**不可能**回落父端开库（那条代码不在二进制里）。
#[cfg(windows)]
fn static_admission_verify_via_reader(
    client: Option<
        &std::sync::Arc<
            dyn crate::remote::codex_native_queue_reader::reader_client::ReaderClient,
        >,
    >,
    session: &crate::session::Session,
) -> Result<(), &'static str> {
    // 6. 共用原线程身份定位器复核（资料根 + .codex 根 + 索引 + rollout 首行 + 无重解析点）。
    let Some(rt) = super::codex_native_queue_identity::established() else {
        return Err(NQ_CANDIDATE_DISABLED);
    };
    if rt.locator.thread_id != session.id {
        return Err(NQ_THREAD_NOT_APPROVED);
    }
    // 读者路径**已建立**时（生产候选恒成立）：绑定复核由读者子进程完成。
    // 读者拒绝 → 既有 reason（来源/边车未证 → `nq_not_app_session`；绑定漂移 →
    // `nq_host_generation_changed`；错 A → `nq_thread_not_approved`；可信缺行 →
    // `nq_thread_missing`；传输/预算/协议不可证 → `nq_thread_missing` 组）。
    //
    // 「读者路径已建立」读的是**全局 `Expected` 槽**（生产启动必经
    // `resolve_via_reader` → 登记）；**Task 2 删除父侧内核时一并复核**——见
    // `identity::reader_path_established` 的依赖关系说明。
    if rt.locator.reader_path_established() {
        let Some(client) = client else {
            // 读者路径已建立却没有端口 → 不可证，保守拒绝（绝不回落父端开库）。
            return Err(super::codex_native_queue_identity::NqLocatorError::ThreadMissing
                .reason_code());
        };
        return rt
            .locator
            .verify_via_reader_with(client)
            .map_err(|error| error.locator_error().reason_code());
    }
    // ---- 以下只在测试 / 回环构建存在（生产候选二进制里没有这段）----
    //
    // 读者路径**未建立**：定位器由**父端** `resolve_with_roots` 建立（既有夹具
    // 形态），沿用既有父端复核。
    //
    // **交接**：Task 2 删除旧父侧内核（`bound_verified_locator` / `verify_and_bind`
    // 等）时，**必须同步改造 `codex_native_queue_admission_tests.rs` 的夹具**
    // （注入脚本读者 + `install_test_reader_expected`），否则本分支与被删的父侧
    // 内核一起消失 → 测试编译不过。这条退路正是为那次改造准备的过渡。
    #[cfg(any(test, feature = "native-queue-e2e"))]
    {
        rt.locator
            .verify_unchanged()
            .map_err(|error| error.reason_code())
    }
    // 生产构建：读者路径未建立 = **不可证**，fail-closed（绝不回落父端开库）。
    #[cfg(not(any(test, feature = "native-queue-e2e")))]
    {
        Err(super::codex_native_queue_identity::NqLocatorError::ThreadMissing.reason_code())
    }
}

/// 静态资格（含读者绑定复核）的**异步**入口：在受控阻塞边界内跑读者。
#[cfg(windows)]
async fn evaluate_static_admission_reader(
    st: &crate::remote::server::RemoteState,
    device_id: &str,
    session: &crate::session::Session,
) -> Result<(), &'static str> {
    evaluate_static_admission(st, device_id, session)?;
    // 端口必须在**移入 blocking 闭包之前**捕获：`cfg(test)` 的注入缝是线程局部的。
    let client = super::codex_native_queue_identity::capture_reader_port();
    let probe = session.clone();
    match tokio::task::spawn_blocking(move || {
        static_admission_verify_via_reader(client.as_ref(), &probe)
    })
    .await
    {
        Ok(result) => result,
        // 阻塞任务异常 → 保守拒绝（不可证绝不放行）。
        Err(_) => Err(super::codex_native_queue_identity::NqLocatorError::ThreadMissing.reason_code()),
    }
}

/// GET 与 POST 共用的完整请求资格（契约 §4.2 第 1–11 步；复审 P1-1）。
///
/// 顺序严格前置（复审 P1-2）：静态 1–5 → 同实例 IPC → 未决屏障 →
/// 宿主/CLI/线程/正式历史。静态段与 POST 的票据封印拆分见
/// [`evaluate_static_admission`]。
#[cfg(windows)]
pub(crate) async fn evaluate_request_admission(
    st: &crate::remote::server::RemoteState,
    device_id: &str,
    session: &crate::session::Session,
) -> NativeQueueEligibility {
    if let Err(code) = evaluate_static_admission_reader(st, device_id, session).await {
        return NativeQueueEligibility::StaticRefused(code);
    }
    evaluate_dynamic_admission(st, session).await
}

/// 动态资格（契约 §4.2 第 6–11 步）：同实例 IPC → 未决屏障 → 宿主 / 包 / CLI /
/// 线程空闲 / 正式历史。只在静态段通过后调用。
#[cfg(windows)]
async fn evaluate_dynamic_admission(
    st: &crate::remote::server::RemoteState,
    session: &crate::session::Session,
) -> NativeQueueEligibility {
    // 6. 已证且当前可用的同实例 IPC 不得被抢占。
    match super::codex_ipc::resolve_native_queue_ipc_key(st, session) {
        Ok(key) => {
            let ipc = nq_ipc_send_admission(st, &key).await;
            if ipc.verified {
                return NativeQueueEligibility::IpcVerified(Some(key));
            }
            if !ipc_projection_allows_nq(&ipc) {
                return NativeQueueEligibility::IpcPreempted;
            }
        }
        // 解析不出（未连接/不可寻址）= IPC 未证，继续 NQ 评估。
        Err(code) if code == super::codex_ipc::CANDIDATE_SEND_ROUTE_CHANGED => {}
        Err(code) => return NativeQueueEligibility::StaticRefused(code),
    }
    // 10（前置快检）. 跨通道未决屏障：屏障在场绝不读宿主/签票。
    let barrier = st
        .store
        .with(|conn| {
            crate::database::dao::codex_actions::native_queue_thread_barrier_conn(conn, &session.id)
        })
        .unwrap_or(true);
    if barrier {
        return NativeQueueEligibility::DynamicRefused(NQ_ACTION_UNRESOLVED);
    }
    // 7–9. 官方宿主 / 同包 CLI / 线程空闲（以及 11 正式历史）。
    // 冷探测（377MB SHA-256 + 有界子进程）在 `spawn_blocking` 中执行，
    // 不阻塞 tokio async worker。
    let facts = current_host_facts(&session.id).await;
    if facts.ipc_verified {
        return NativeQueueEligibility::IpcVerified(None);
    }
    match evaluate_native_queue_admission(&session.id, &facts) {
        Ok(admission) => NativeQueueEligibility::Allowed(admission),
        Err(NativeQueueRefusal::IpcPreempted) => NativeQueueEligibility::IpcPreempted,
        Err(refusal) => NativeQueueEligibility::DynamicRefused(refusal.code()),
    }
}

/// 保守（全部未知 / 拒绝）事实：任何探测失败路径的落点，绝不伪造放行。
///
/// **可见性说明（2026-12-12 用户授权方案 A）**：普通 Windows dev 的独立宿主
/// 采集在失败路径上需要同一份保守事实。放宽为 `pub(crate)`，**逻辑逐字未变**。
pub(crate) fn conservative_host_facts_for_ordinary() -> NativeQueueHostFacts {
    conservative_host_facts()
}

/// 保守（全部未知 / 拒绝）事实：任何探测失败路径的落点，绝不伪造放行。
fn conservative_host_facts() -> NativeQueueHostFacts {
    NativeQueueHostFacts {
        host_unique: false,
        package_full_name: None,
        package_family_name: None,
        install_root: None,
        host_exe: None,
        host_pid: None,
        host_create_time: None,
        cli_path: None,
        cli_sha256: None,
        cli_version: None,
        queue_help_ok: false,
        thread_idle: None,
        formal_snapshot_complete: false,
        ipc_verified: false,
    }
}

/// 真正读取正式历史前的唯一记点（复审 P1-5「忙态仍读全历史」）。
///
/// 生产构建为无副作用调用；Windows 测试构建递增 [`formal_history_read_count`]，
/// 供后续用例证明忙态（`Some(true)`）/空闲未知（`None`）时**零**完整 rollout 读取。
#[cfg(windows)]
fn note_formal_history_read() {
    #[cfg(all(test, windows))]
    record_formal_history_read();
}

/// 生产宿主事实入口（T1b；契约 §4.1 / §4.2）。
///
/// * 生产构建：只读探测（[`host_probe_kernel::collect`]）——唯一官方宿主 /
///   Appx 包身份 / 同包 CLI 摘要与声明 / 线程空闲 / 正式历史；
/// * 测试构建：**固定返回保守事实**——单测不得 spawn 真实 CLI、不得读真实
///   `~/.codex`；测试事实由 [`install_test_host_facts`] 注入。探测内核本身在
///   `cfg(test)` 下照常编译（供 T1d-2 直接调用生产共用入口），仅本入口早退。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn live_host_facts(thread_id: &str) -> NativeQueueHostFacts {
    #[cfg(test)]
    let facts = {
        let _ = thread_id;
        // T1c-1 RED 测试缝：任何进入宿主事实采集的路径都计数（即使测试路径
        // 固定返回保守事实）。早拒（错线程/非 App/错根/非法 CODEX_HOME）时必须
        // 观察到计数为 0。
        #[cfg(all(test, windows))]
        record_host_probe_call();
        conservative_host_facts()
    };
    #[cfg(not(test))]
    let facts = host_probe_kernel::collect(thread_id);
    facts
}

/// 生产宿主事实（**显式读者端口**版本）：端口由调用方在**当前线程**捕获。
///
/// 纪律：`cfg(test)` 的注入缝是**线程局部**的；生产采集跑在 `spawn_blocking` 的
/// worker 线程上，因此端口**必须**由调用方在移入 blocking 闭包**之前**捕获
/// 并随闭包移动（见 [`current_host_facts`]）。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn live_host_facts_with_client(
    thread_id: &str,
    reader_client: Option<
        std::sync::Arc<
            dyn crate::remote::codex_native_queue_reader::reader_client::ReaderClient,
        >,
    >,
) -> NativeQueueHostFacts {
    #[cfg(test)]
    {
        let _ = (thread_id, reader_client);
        #[cfg(all(test, windows))]
        record_host_probe_call();
        conservative_host_facts()
    }
    #[cfg(not(test))]
    {
        host_probe_kernel::collect_with_client(thread_id, reader_client)
    }
}

/// 普通 Windows dev 的宿主事实入口（**只暴露事实**，不涉 M1 票/抢占/审计）。
///
/// 与 [`live_host_facts`] 同一采集内核：测试构建只回注入事实（零真实 IO），
/// 生产构建走真实只读探测。调用方（`ordinary_dev_native_send`）只消费宿主代际
/// 与包/CLI 事实，不读 M1 单例、不翻转 `candidate_enabled()`。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn live_host_facts_for_ordinary(thread_id: &str) -> NativeQueueHostFacts {
    #[cfg(test)]
    {
        // 普通 GET/POST 在 tokio worker 线程执行，`cfg(test)` 的线程本地槽不可见；
        // 测试夹具统一装**进程级共享槽**（`install_test_host_facts_shared`），
        // 这里先读共享槽，再回落常规入口（生产路径恒为 `None`）。
        if let Some(facts) = test_host_facts() {
            return facts;
        }
    }
    live_host_facts(thread_id)
}

/// 核对专用的**对账事实**（设计 §4）。
///
/// 与「资格事实」（[`NativeQueueHostFacts`]）分开：对账只回答两件事：
///
/// * 宿主代际（官方宿主探测，仍走 [`host_probe_kernel::collect_read_only`] 的
///   只读分支：不探 CLI 命令、不做完整快照）；
/// * 忙闲的 **typed 三态**（`Ok(Busy/Idle/NoEvidence)` 或 `Err`）。
///
/// `Err`（来源、守门、状态、传输不可证）**绝不**洗成空闲，也不进认领/结案
/// 分支；`NoEvidence` 既不是空闲也不是发送资格。
#[cfg(any(windows, target_os = "macos"))]
#[derive(Debug, Clone)]
pub(crate) struct ReconciliationFacts {
    /// 宿主代际（探测不到完整代际串时为 `None` = 不可证）。
    pub host_generation: Option<String>,
    /// 忙闲的 typed 结果。
    pub busy: Result<crate::remote::codex_native_queue_identity::NqBusy, String>,
}

#[cfg(windows)]
impl ReconciliationFacts {
    /// 兼容字段投影：`Some(true)` 实为**忙**、`Some(false)` 实为**空闲**；
    /// `None` = 无事实/不可证/无证据。
    pub(crate) fn thread_idle(&self) -> Option<bool> {
        match &self.busy {
            Ok(busy) => busy.as_thread_idle(),
            Err(_) => None,
        }
    }
}

/// 普通形态的对账忙闲：按动作只读绑定后取一次 typed `ReadBusyA`。
///
/// 不可证（未装配 / 绑定失败 / 读失败）一律 `Err` —— 绝不洗成 Idle。
/// 未编入普通入口特性时该模块不存在，这里保守返回 `Err`。
#[cfg(all(any(windows, target_os = "macos"), debug_assertions))]
fn ordinary_reconcile_busy(thread_id: &str) -> Result<crate::remote::codex_native_queue_identity::NqBusy, String> {
    #[cfg(any(
        feature = "windows-codex-ordinary-native-dev",
        feature = "codex-ordinary-native-dev"
    ))]
    {
        return crate::remote::ordinary_dev_native_send::reconcile_busy_for_thread(thread_id);
    }
    #[cfg(not(any(
        feature = "windows-codex-ordinary-native-dev",
        feature = "codex-ordinary-native-dev"
    )))]
    {
        let _ = thread_id;
        Err("nq_locator_not_established".to_string())
    }
}

#[cfg(not(all(any(windows, target_os = "macos"), debug_assertions)))]
fn ordinary_reconcile_busy(_thread_id: &str) -> Result<crate::remote::codex_native_queue_identity::NqBusy, String> {
    Err("nq_locator_not_established".to_string())
}

/// 核对专用宿主事实 + 忙闲 typed 三态。
///
/// 保留官方宿主代际探测（只读分支），并按设计 §4 走同一 typed 只读对账核
/// （`ReadBusyA`）：已证宿主分支在 `host_probe_kernel::collect_read_only` 的
/// 只读路径上取忙闲，不探 CLI 命令、不做完整快照。
///
/// 测试/回环宿主：注入的宿主事实优先；忙闲由夹具注入的 reader 客户端给出
/// （未注入脚本 ⇒ `Err` = 不可证，绝不洗成空闲）。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn reconciliation_host_facts(thread_id: &str) -> ReconciliationFacts {
    #[cfg(any(test, feature = "native-queue-e2e"))]
    let injected = test_host_facts();
    #[cfg(not(any(test, feature = "native-queue-e2e")))]
    let injected: Option<NativeQueueHostFacts> = None;

    let facts = match injected {
        Some(facts) => facts,
        #[cfg(test)]
        None => {
            let _ = thread_id;
            conservative_host_facts()
        }
        #[cfg(not(test))]
        None => host_probe_kernel::collect_read_only_identity(thread_id),
    };
    let host_generation = host_generation_of(&facts);
    // 忙闲只在已证宿主分支上走一次 typed `ReadBusyA`：宿主身份采集已显式
    // 不再读忙闲，兼容字段 `thread_idle` 不参与判定，绝不把 Err/NoEvidence
    // 洗成 Idle，也不再起第二个 reader 补证。
    let busy = if host_generation.is_none() {
        Err("nq_host_generation_unproven".to_string())
    } else {
        match crate::remote::codex_native_queue_identity::established() {
            Some(runtime) if runtime.locator.thread_id == thread_id => runtime
                .locator
                .read_busy_via_reader()
                .map_err(|error| format!("{error:?}")),
            // 普通 Windows dev：不建 M1 单例，改用**按动作只读绑定**取一次
            // typed ReadBusyA（同一 scope + Expected，不落全局槽）。
            _ => ordinary_reconcile_busy(thread_id),
        }
    };
    ReconciliationFacts {
        host_generation,
        busy,
    }
}

/// 生产宿主/CLI 探测内核（Windows 全构建；测试与生产共用同一编译单元）。
///
/// 全部只读：零桌面动作、零 shell、零 PATH。流程（复审 P1-4/P1-5）：
/// 单次进程快照 → 父链防复用筛出唯一主进程 → **单次** `OpenProcess` 句柄读取
/// 映像/包族/包全名/创建时间/存活态 → 宿主 exe 与包内 `ChatGPT.exe` 文件身份
/// 比对 → 同包 CLI 4 段无重解析点 + `FILE_SHARE_READ` 持句柄跨 SHA-256 与探针。
///
/// 可见性：本步（T1d-2 scaffold）只把既有内核以 `pub(crate)` 露出，行为与
/// T1c-4 保持一致；测试构建的安全边界由 [`live_host_facts`] 顶层 `cfg(test)`
/// 保守早退承担，模块内函数不做任何 `cfg(test)` 行为分叉。
#[cfg(target_os = "macos")]
pub(crate) mod host_probe_kernel {
    use std::path::Path;
    use std::time::Duration;

    pub(crate) struct CliOutput {
        pub exit_code: i32,
        pub stdout: String,
        pub stderr: String,
    }

    pub(crate) enum CliRunOutcome {
        SpawnFailed,
        Ran(Option<CliOutput>),
    }

    /// 跨平台有界 CLI 执行：复用 `codex_native_queue_macos::run_bounded_streams`
    /// （绝对路径 + argv 数组 + 进程组超时回收，零 shell / 零 PATH）。
    pub(crate) fn run_cli_classified(
        exe: &Path,
        args: &[&str],
        timeout_ms: u64,
    ) -> CliRunOutcome {
        let Ok(output) = crate::remote::codex_native_queue_macos::run_bounded_streams(
            exe,
            args,
            Duration::from_millis(timeout_ms),
            256 * 1024,
        ) else {
            return CliRunOutcome::SpawnFailed;
        };
        if output.timed_out {
            return CliRunOutcome::Ran(None);
        }
        CliRunOutcome::Ran(Some(CliOutput {
            exit_code: output.status_code.unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }))
    }

    pub(crate) fn collect(_thread_id: &str) -> super::NativeQueueHostFacts {
        super::conservative_host_facts()
    }

    pub(crate) fn collect_with_client(
        _thread_id: &str,
        _reader_client: Option<
            std::sync::Arc<
                dyn crate::remote::codex_native_queue_reader::reader_client::ReaderClient,
            >,
        >,
    ) -> super::NativeQueueHostFacts {
        super::conservative_host_facts()
    }

    pub(crate) fn collect_read_only_identity(_thread_id: &str) -> super::NativeQueueHostFacts {
        #[cfg(not(test))]
        {
            if let Some((pid, package_full_name, created)) =
                crate::remote::ordinary_dev_native_send::probe::probe_macos_unique_host_identity()
            {
                let mut facts = super::conservative_host_facts();
                facts.host_unique = true;
                facts.host_pid = Some(pid);
                facts.package_full_name = Some(package_full_name);
                facts.host_create_time = Some(created.to_string());
                return facts;
            }
        }
        super::conservative_host_facts()
    }
}

#[cfg(windows)]
pub(crate) mod host_probe_kernel {
/// 当前仍有 **detached 回收线程**在收尾的 CLI 子进程数。
///
/// `OwnedChild::drop` 在同步回收窗耗尽时把子进程交给后台线程 kill+wait；该线程
/// 退出前本计数为正。普通形态的声明执行许可（`probe.rs::with_cli_permit`）用它
/// 判断「上一次声明进程是否真的已经退出」，从而保证任意时刻至多一条真实存活的
/// 声明进程，而不只是「同步调用不重叠」。
#[cfg(windows)]
pub(crate) static DETACHED_CLI_REAPERS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

    use super::*;
    use std::time::{Duration, Instant};

    /// 忙闲事实：改由**隔离读者**（`ReadBusyA`）给出 **typed 三态**。
    ///
    /// Task 1：父端**不再**自己开库查 `thread_turns`（`latest_turn_running_on_conns`
    /// 走父端 `bound_verified_locator` 开库）。改由读者子进程在本次绑定内完成
    /// 「history 优先 → 合法回退 state」的判定，父端只拿到 typed 三态：
    /// - `Busy` → 线程忙（`Some(true)`）；
    /// - `Idle` → **已证空闲**（`Some(false)`，唯一可放行的态）；
    /// - `NoEvidence` / 不可证 → `None`（**不可证绝不洗成空闲**）。
    ///
    /// 本函数在**受控阻塞边界**内调用（`current_host_facts` 的 `spawn_blocking`）：
    /// `run_once` 是同步函数但会启动子进程并阻塞（预算 1500 ms）。
    ///
    /// `client` = 本次调用的读者端口 `Arc`（调用方在**移入 blocking 闭包前**捕获；
    /// `cfg(test)` 的注入缝是线程局部的，跨线程不可见）。
    fn locator_thread_idle(
        client: Option<
            &std::sync::Arc<
                dyn crate::remote::codex_native_queue_reader::reader_client::ReaderClient,
            >,
        >,
        thread_id: &str,
    ) -> Option<bool> {
        let runtime = crate::remote::codex_native_queue_identity::established()?;
        if runtime.locator.thread_id != thread_id {
            return None;
        }
        // 读者路径**已建立**时（生产候选恒成立）：忙闲由读者子进程给出 typed 三态。
        //
        // 「读者路径已建立」读的是**全局 `Expected` 槽**（生产启动必经
        // `resolve_via_reader` → 登记）；**Task 2 删除父侧内核时一并复核**——见
        // `identity::reader_path_established` 的依赖关系说明。
        if runtime.locator.reader_path_established() {
            let client = client?;
            return match runtime.locator.read_busy_via_reader_with(client) {
                Ok(busy) => busy.as_thread_idle(),
                // 读者失败/不可证 → 未知（绝不洗成空闲）。
                Err(_) => None,
            };
        }
        // ---- 以下只在测试 / 回环构建存在（生产候选二进制里没有这段）----
        //
        // 读者路径**未建立**：定位器由**父端** `resolve_with_roots` 建立（既有夹具
        // 形态），沿用既有父端忙闲读法。
        //
        // **交接**：Task 2 删除旧父侧内核（`bound_verified_locator` /
        // `latest_turn_running_on_conns`）时，**必须同步改造
        // `codex_native_queue_admission_tests.rs` 的夹具**（注入脚本读者 +
        // `install_test_reader_expected`），否则本分支与被删的父侧内核一起消失。
        #[cfg(any(test, feature = "native-queue-e2e"))]
        {
            let bound =
                crate::remote::codex_native_queue_identity::bound_verified_locator(thread_id)?;
            return crate::services::codex_formal_history::latest_turn_running_on_conns(
                bound.state.conn(),
                bound.history.as_ref().map(|history| history.conn()),
                thread_id,
            );
        }
        // 生产构建：读者路径未建立 = **不可证**（忙闲未知，绝不洗成空闲）。
        #[cfg(not(any(test, feature = "native-queue-e2e")))]
        {
            None
        }
    }

    /// R2-5 测试可见入口（仅 test 构建）：复用上方生产忙闲探测路径，供
    /// `codex_native_queue_admission_tests` 实证未绑定 history 时不得传
    /// `Some(&locator.history_db)`。不改生产行为。
    #[cfg(all(windows, test))]
    pub(crate) fn test_locator_thread_idle(thread_id: &str) -> Option<bool> {
        // 测试可见入口在**当前线程**调用：端口在此处捕获（注入缝线程局部）。
        let client = crate::remote::codex_native_queue_identity::capture_reader_port();
        locator_thread_idle(client.as_ref(), thread_id)
    }

    /// 正式历史完整度：改由**隔离读者**（`CaptureWatermarkA`）给出。
    ///
    /// Task 1：父端**不再**自己开 rollout 读完整快照。读者在本次绑定内用
    /// **同一句柄**完成「完整末行 / 实际长度 / 记录数 / SHA-256 / 首行对位」的
    /// 证明，父端只把有效结果**投影为「完整」**——**不把水位带出资格层**
    /// （写前水位门是 Task 2 的 `VerifyWatermarkA`）。
    ///
    /// 半行/不可读/纯传输失败 → 不完整（不可证）。
    fn locator_formal_complete(
        client: Option<
            &std::sync::Arc<
                dyn crate::remote::codex_native_queue_reader::reader_client::ReaderClient,
            >,
        >,
        thread_id: &str,
    ) -> bool {
        let Some(runtime) = crate::remote::codex_native_queue_identity::established() else {
            return false;
        };
        if runtime.locator.thread_id != thread_id {
            return false;
        }
        // 读者路径**已建立**时（生产候选恒成立）：完整度由读者子进程证明，
        // 父端只把有效结果**投影为「完整」**——水位本身不流出资格层。
        //
        // 「读者路径已建立」读的是**全局 `Expected` 槽**（生产启动必经
        // `resolve_via_reader` → 登记）；**Task 2 删除父侧内核时一并复核**——见
        // `identity::reader_path_established` 的依赖关系说明。
        if runtime.locator.reader_path_established() {
            let Some(client) = client else {
                return false;
            };
            return runtime
                .locator
                .capture_watermark_via_reader_with(client)
                .is_ok_and(|watermark| watermark.session_meta_id == thread_id);
        }
        // ---- 以下只在测试 / 回环构建存在（生产候选二进制里没有这段）----
        //
        // 读者路径**未建立**：定位器由**父端** `resolve_with_roots` 建立（既有夹具
        // 形态），沿用既有父端完整快照读法。
        //
        // **交接**：Task 2 删除旧父侧内核（`bound_verified_locator` /
        // `read_exact_formal_snapshot_from_file`）时，**必须同步改造
        // `codex_native_queue_admission_tests.rs` 的夹具**（注入脚本读者 +
        // `install_test_reader_expected`），否则本分支与被删的父侧内核一起消失。
        #[cfg(any(test, feature = "native-queue-e2e"))]
        {
            let Some(bound) =
                crate::remote::codex_native_queue_identity::bound_verified_locator(thread_id)
            else {
                return false;
            };
            let Some(mut rollout) = bound.rollout else {
                return false;
            };
            #[cfg(all(windows, test))]
            crate::remote::codex_native_queue_identity::note_content_queried_file(&rollout.path);
            return crate::services::codex_formal_history::read_exact_formal_snapshot_from_file(
                &mut rollout.file,
                rollout.file_id,
                thread_id,
            )
            .is_ok_and(|snapshot| snapshot.watermark.session_meta_id == thread_id);
        }
        // 生产构建：读者路径未建立 = **不完整**（不可证，绝不回落父端开库）。
        #[cfg(not(any(test, feature = "native-queue-e2e")))]
        {
            false
        }
    }

    /// 官方宿主可执行文件名（与 IPC 传输层 / UIA 同一口径；宿主不叫 codex）。
    const DESKTOP_EXE: &str = "ChatGPT.exe";
    /// 控制台子进程不建窗口（防闪黑框）。
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    /// Appx 查询缓冲区上限（实际包全名远小于此值）。
    const APPX_BUFFER_UNITS: usize = 32_768;
    /// 单路管道收集上限（契约 §4.1.3：stdout/stderr 各自 64 KiB）。
    const PIPE_CAP_BYTES: usize = 64 * 1024;
    /// 快照父链上溯上限（防环 / 病态深链）。
    const MAX_PARENT_HOPS: usize = 8;
    /// Windows FILETIME 起点（1601-01-01）到 UNIX 纪元的秒数。
    const FILETIME_UNIX_EPOCH_OFFSET_SECS: u64 = 11_644_473_600;

    /// 单次 sysinfo 快照里的一个进程（只保留筛选与父链需要的字段）。
    ///
    /// T1d-2 测试缝：字段 `pub(crate)` 供测试构造合成快照，直接喂生产
    /// [`main_host_pids`] / [`pick_main_host`]。
    pub(crate) struct SnapshotProcess {
        pub(crate) pid: u32,
        pub(crate) parent: Option<u32>,
        pub(crate) start_time: u64,
        pub(crate) is_desktop: bool,
        pub(crate) exe: Option<PathBuf>,
    }

    /// 单次快照的宿主归类（**显式**区分「缺失」与「歧义」，不借伪 PID 判存在性）。
    pub(crate) enum HostPick {
        /// 快照内没有官方宿主进程。
        Missing,
        /// 多主进程 / 主进程身份不可证：附一个**真实快照内**候选 PID 供诊断。
        Ambiguous(Option<u32>),
        /// 唯一主进程。
        Unique(u32),
    }

    /// 从同一快照显式归类宿主：0 个 → Missing；主进程集合恰一条 → Unique；
    /// 其余（多主进程、父链/身份不可证）→ Ambiguous。候选 PID 只取快照内真实
    /// 进程，绝不伪造。
    pub(crate) fn pick_main_host(snapshot: &[SnapshotProcess]) -> HostPick {
        if !snapshot.iter().any(|process| process.is_desktop) {
            return HostPick::Missing;
        }
        let mains = main_host_pids(snapshot);
        match mains.as_slice() {
            [pid] => HostPick::Unique(*pid),
            [] => HostPick::Ambiguous(
                snapshot
                    .iter()
                    .find(|process| process.is_desktop)
                    .map(|process| process.pid),
            ),
            _ => HostPick::Ambiguous(Some(mains[0])),
        }
    }

    /// 采集一次完整宿主事实（只读；任何一步失败都落在保守事实）。
    ///
    /// 拒绝码由 [`evaluate_native_queue_admission`] 按契约顺序产出：
    /// * 快照内 0 个 `ChatGPT.exe` → `host_unique=false, host_pid=None`
    ///   → `nq_official_host_missing`；
    /// * 主进程不唯一，或映像/包身份/创建时间/存活态不可证 → 保守
    ///   `host_unique=false, host_pid=Some(候选)` → `nq_official_host_ambiguous`；
    /// * 唯一宿主但后续任一事实不符 → 保留已证字段、失败字段留空，评估报首个不符项。
    pub(super) fn collect(thread_id: &str) -> NativeQueueHostFacts {
        collect_inner(thread_id, true)
    }

    pub(super) fn collect_read_only(thread_id: &str) -> NativeQueueHostFacts {
        collect_inner(thread_id, false)
    }

    /// 对账专用：只采宿主身份，不在采集内核内读忙闲。
    ///
    /// 调用方随后在已证宿主分支上只启动一次 typed `ReadBusyA`，避免同一对账
    /// 读两次忙闲、并把第一处 `Err` 洗成第二处 `Idle`。
    pub(super) fn collect_read_only_identity(thread_id: &str) -> NativeQueueHostFacts {
        let reader_client = crate::remote::codex_native_queue_identity::capture_reader_port();
        collect_inner_with_client(thread_id, false, false, reader_client)
    }

    /// 采集内核（**显式端口**版本）：读者端口由调用方在**当前线程**捕获后传入。
    ///
    /// 纪律：`cfg(test)` 的注入缝是**线程局部**的；生产采集跑在 `spawn_blocking`
    /// 的 worker 线程上，因此端口**必须**由调用方在移入 blocking 闭包**之前**
    /// 捕获并随闭包移动。
    pub(super) fn collect_with_client(
        thread_id: &str,
        reader_client: Option<
            std::sync::Arc<
                dyn crate::remote::codex_native_queue_reader::reader_client::ReaderClient,
            >,
        >,
    ) -> NativeQueueHostFacts {
        collect_inner_with_client(thread_id, true, true, reader_client)
    }

    pub(super) fn collect_read_only_with_client(
        thread_id: &str,
        reader_client: Option<
            std::sync::Arc<
                dyn crate::remote::codex_native_queue_reader::reader_client::ReaderClient,
            >,
        >,
    ) -> NativeQueueHostFacts {
        collect_inner_with_client(thread_id, false, true, reader_client)
    }

    fn collect_inner(thread_id: &str, probe_cli: bool) -> NativeQueueHostFacts {
        // 读者端口在**当前线程**捕获（注入缝线程局部）；采集内核整体运行在
        // `spawn_blocking` 内，因此这里捕获的 `Arc` 随闭包移动到 worker 线程。
        let reader_client = crate::remote::codex_native_queue_identity::capture_reader_port();
        collect_inner_with_client(thread_id, probe_cli, true, reader_client)
    }

    fn collect_inner_with_client(
        thread_id: &str,
        probe_cli: bool,
        probe_busy: bool,
        reader_client: Option<
            std::sync::Arc<
                dyn crate::remote::codex_native_queue_reader::reader_client::ReaderClient,
            >,
        >,
    ) -> NativeQueueHostFacts {
        let mut facts = conservative_host_facts();
        let snapshot = snapshot_processes();
        let candidate_pid = match pick_main_host(&snapshot) {
            // 0 个官方宿主 = missing（不伪造 PID）。
            HostPick::Missing => return facts,
            HostPick::Ambiguous(candidate) => {
                // 多主进程 / 主进程身份不可证 = ambiguous（附真实快照候选 PID）。
                facts.host_pid = candidate;
                return facts;
            }
            HostPick::Unique(pid) => pid,
        };
        let Some(candidate) = snapshot.iter().find(|process| process.pid == candidate_pid) else {
            facts.host_pid = Some(candidate_pid);
            return facts;
        };
        facts.host_pid = Some(candidate_pid);

        // 单句柄：映像 / 包族 / 包全名 / 创建时间 / 存活态全部在同一 HANDLE 上
        // 顺序读取，闭合 PID 复用窗口。
        let Some(probe) = ProcessProbe::open(candidate_pid) else {
            return facts;
        };
        let Some(image) = probe.image_path() else {
            return facts;
        };
        facts.host_exe = Some(image.clone());
        let (Some(family), Some(full_name), Some(created)) = (
            probe.package_family_name(),
            probe.package_full_name(),
            probe.creation_ticks(),
        ) else {
            // 包身份不可证：host_unique 保持 false → host_ambiguous。
            return facts;
        };
        if !probe.is_alive() {
            return facts;
        }
        // PID 复用防护：句柄读到的创建时间必须与同一快照的启动时间一致。
        if !start_time_matches(created, candidate.start_time) {
            return facts;
        }
        let Some(install_root) = package_install_root(&full_name) else {
            return facts;
        };
        // 宿主映像与 `install_root\app\ChatGPT.exe` 必须文件身份一致（不只字符串；
        // 兼容 8.3 短路径 / 卷别名 / 大小写差异）。
        if !same_file_identity_no_reparse(&image, &install_root.join("app").join(DESKTOP_EXE)) {
            return facts;
        }
        facts.host_unique = true;
        facts.package_family_name = Some(family);
        facts.package_full_name = Some(full_name.clone());
        facts.host_create_time = Some(created.to_string());
        facts.install_root = Some(install_root.clone());
        if !probe_cli {
            if probe_busy {
                facts.thread_idle = locator_thread_idle(reader_client.as_ref(), thread_id);
            }
            return facts;
        }

        // 只有宿主包身份命中已实测白名单，才继续解析/执行同包 CLI——
        // 未验版本不 spawn（白名单外的组合即使 `queue --help` 通过也必拒）。
        if facts.package_full_name.as_deref() != Some(PINNED_PACKAGE_FULL_NAME)
            || facts.package_family_name.as_deref() != Some(PINNED_PACKAGE_FAMILY_NAME)
        {
            return facts;
        }
        if let Some(cli) = verified_cli(&full_name, &install_root) {
            facts.cli_path = Some(cli.path);
            facts.cli_sha256 = Some(cli.sha256);
            facts.cli_version = cli.version_ok.then(|| PINNED_CLI_VERSION.to_string());
            facts.queue_help_ok = cli.queue_help_ok;
        }

        // 线程/正式历史事实只在宿主链已齐备时读取；否则评估在更早步骤即拒绝，
        // 无需白读 `~/.codex`。忙态（Some(true)）与空闲未知（None）**短路跳过**
        // 完整 rollout 读取：评估层会先报 `nq_thread_busy` / `nq_thread_idle_unproven`。
        if host_chain_ready(&facts) {
            if probe_busy {
                facts.thread_idle = locator_thread_idle(reader_client.as_ref(), thread_id);
                if facts.thread_idle == Some(false) {
                    note_formal_history_read();
                    facts.formal_snapshot_complete =
                        locator_formal_complete(reader_client.as_ref(), thread_id);
                }
            }
        }
        facts
    }

    /// 单次 sysinfo 进程快照（唯一一次全机枚举）。
    pub(crate) fn snapshot_processes() -> Vec<SnapshotProcess> {
        use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
        let mut sys = System::new();
        sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing().with_exe(UpdateKind::Always),
        );
        sys.processes()
            .iter()
            .map(|(pid, process)| {
                let exe = process.exe().map(Path::to_path_buf);
                let named = exe
                    .as_deref()
                    .and_then(Path::file_name)
                    .is_some_and(|name| name.eq_ignore_ascii_case(DESKTOP_EXE))
                    || process
                        .name()
                        .to_string_lossy()
                        .eq_ignore_ascii_case(DESKTOP_EXE);
                SnapshotProcess {
                    pid: pid.as_u32(),
                    parent: process.parent().map(sysinfo::Pid::as_u32),
                    start_time: process.start_time(),
                    is_desktop: named,
                    exe,
                }
            })
            .collect()
    }

    /// 从**同一快照**判定主宿主 PID：沿快照父链（≤8 跳）**逐边**核对启动时间，
    /// 只有每一条边都可信且遇到 `ChatGPT.exe` 父进程时，才判当前进程为
    /// Electron/Chromium 子进程。
    ///
    /// PID 复用防护（T1d-2 复审 P1-3）：
    /// * 任一边的 `cursor.start_time == 0` 或 `parent.start_time == 0`：该边身份
    ///   不可证，保守停止上溯并保留当前进程为主进程；
    /// * `parent.start_time > cursor.start_time`：父进程晚于子进程创建 = PID 复用，
    ///   该边不可信，同样保留当前进程为主进程；
    /// * 父链出现环或自指：整条链不可信（无法证明自己是某个 `ChatGPT.exe` 的后代），
    ///   保守保留为候选主进程，由上层落 `host_ambiguous`。
    pub(crate) fn main_host_pids(snapshot: &[SnapshotProcess]) -> Vec<u32> {
        use std::collections::HashMap;
        let by_pid: HashMap<u32, usize> = snapshot
            .iter()
            .enumerate()
            .map(|(index, process)| (process.pid, index))
            .collect();
        let mut mains: Vec<u32> = snapshot
            .iter()
            .filter(|process| process.is_desktop)
            .filter(|process| {
                // 环/自指必须先于「父进程是宿主 → 我是子进程」的判定：互相指认
                // 父子时任何一方都无法自证，全部保守保留（否则双方都会被判掉）。
                if parent_chain_cycles(process.pid, &by_pid, snapshot) {
                    return true;
                }
                let mut cursor: &SnapshotProcess = process;
                for _ in 0..MAX_PARENT_HOPS {
                    let Some(parent_pid) = cursor.parent else {
                        return true;
                    };
                    let Some(&parent_index) = by_pid.get(&parent_pid) else {
                        return true;
                    };
                    let parent = &snapshot[parent_index];
                    if cursor.start_time == 0
                        || parent.start_time == 0
                        || parent.start_time > cursor.start_time
                    {
                        // 任一边时间缺失或倒挂：PID 复用不可排除，保守保留为主进程。
                        return true;
                    }
                    if parent.is_desktop {
                        return false;
                    }
                    cursor = parent;
                }
                true
            })
            .map(|process| process.pid)
            .collect();
        mains.sort_unstable();
        mains.dedup();
        mains
    }

    /// 从候选进程出发沿快照父链（≤ [`MAX_PARENT_HOPS`] 跳）是否出现环/自指。
    ///
    /// 环链下的「父子」互相指认无法区分真实 Electron 层级，必须整体视为不可信。
    fn parent_chain_cycles(
        start_pid: u32,
        by_pid: &std::collections::HashMap<u32, usize>,
        snapshot: &[SnapshotProcess],
    ) -> bool {
        use std::collections::HashSet;
        let mut visited = HashSet::new();
        visited.insert(start_pid);
        let mut cursor = start_pid;
        for _ in 0..MAX_PARENT_HOPS {
            let Some(&index) = by_pid.get(&cursor) else {
                return false;
            };
            let Some(parent_pid) = snapshot[index].parent else {
                return false;
            };
            if !visited.insert(parent_pid) {
                return true;
            }
            cursor = parent_pid;
        }
        false
    }

    /// 句柄读到的创建时间（100ns）与快照启动时间（UNIX 秒）是否一致。
    ///
    /// 任一来源为 0 时返回 `false`（fail-closed）：无法比对即视为身份不可证，
    /// 由上层落 `host_ambiguous`，不再降级放行。
    pub(crate) fn start_time_matches(created_ticks: u64, snapshot_start_time: u64) -> bool {
        if created_ticks == 0 || snapshot_start_time == 0 {
            return false;
        }
        let unix_secs =
            (created_ticks / 10_000_000).saturating_sub(FILETIME_UNIX_EPOCH_OFFSET_SECS);
        unix_secs.abs_diff(snapshot_start_time) <= 2
    }

    /// 两个路径在同一持有语义下是否同一实体：以 `FILE_FLAG_OPEN_REPARSE_POINT`
    /// + `FILE_SHARE_READ` 只读打开，要求均无重解析点、非目录，且
    /// `(volume_serial, file_index)` 逐字相等。
    ///
    /// 放宽为 `pub(crate)`（同上，仅可见性，逻辑不变）：普通独立采集用它把宿主
    /// 映像与包内 `ChatGPT.exe` 按句柄身份对位。
    pub(crate) fn same_file_identity_no_reparse(left: &Path, right: &Path) -> bool {
        opened_file_identity(left).is_some_and(|identity| {
            opened_file_identity(right).is_some_and(|other| other == identity)
        })
    }

    /// 打开文件并取 `(volume_serial, file_index)`；重解析点/目录/身份 0 → `None`。
    fn opened_file_identity(path: &Path) -> Option<(u32, u64)> {
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::Storage::FileSystem::{
            GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY,
            FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
        };
        let file = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ.0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(path)
            .ok()?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }.ok()?;
        if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
            || info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0
        {
            return None;
        }
        let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
        (index != 0).then_some((info.dwVolumeSerialNumber, index))
    }

    /// 单次 `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` 持有的进程句柄（RAII）。
    ///
    /// 映像路径 / 包族名 / 包全名 / 创建时间 / 存活态全部在**同一 HANDLE** 上
    /// 顺序读取，避免对同一 PID 多次 `OpenProcess` 的 PID 复用窗口。
    pub(crate) struct ProcessProbe {
        handle: windows::Win32::Foundation::HANDLE,
    }

    impl ProcessProbe {
        pub(crate) fn open(pid: u32) -> Option<Self> {
            use windows::Win32::System::Threading::{
                OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
            };
            // `WaitForSingleObject` 需要 SYNCHRONIZE；查询权限只够读映像/包身份。
            // 同一句柄继续承载存活态采样，闭合 PID 复用窗口。
            let handle = unsafe {
                OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                    false,
                    pid,
                )
            }
            .ok()?;
            Some(Self { handle })
        }

        /// 进程映像绝对路径（`QueryFullProcessImageNameW`）。
        pub(crate) fn image_path(&self) -> Option<PathBuf> {
            use windows::core::PWSTR;
            use windows::Win32::System::Threading::{
                QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
            };
            let mut buffer = [0u16; 1024];
            let mut length = buffer.len() as u32;
            unsafe {
                QueryFullProcessImageNameW(
                    self.handle,
                    PROCESS_NAME_WIN32,
                    PWSTR(buffer.as_mut_ptr()),
                    &mut length,
                )
            }
            .ok()?;
            if length == 0 || length as usize > buffer.len() {
                return None;
            }
            let text = unsafe { PWSTR(buffer.as_mut_ptr()).to_string() }.ok()?;
            let path = PathBuf::from(text);
            path.is_absolute().then_some(path)
        }

        /// 包族名（`GetPackageFamilyName`；成功时长度含 NUL）。
        ///
        /// **可见性说明（2026-12-12 用户授权）**：放宽为 `pub(crate)`，供普通
        /// Windows dev 的独立宿主采集（`ordinary_dev_native_send/probe.rs`）复用，
        /// 使普通形态不再经 `live_host_facts` 的旧包全名早退门。**判定逻辑逐字未变**；
        /// M1 与专用路径行为不受影响。
        pub(crate) fn package_family_name(&self) -> Option<String> {
            use windows::core::PWSTR;
            use windows::Win32::Storage::Packaging::Appx::GetPackageFamilyName;
            let mut buffer = [0u16; 256];
            let mut length = buffer.len() as u32;
            let status = unsafe {
                GetPackageFamilyName(self.handle, &mut length, Some(PWSTR(buffer.as_mut_ptr())))
            };
            if !status.is_ok()
                || length == 0
                || length as usize > buffer.len()
                || buffer[length as usize - 1] != 0
            {
                return None;
            }
            String::from_utf16(&buffer[..length as usize - 1])
                .ok()
                .filter(|value| !value.is_empty())
        }

        /// 精确包全名（`GetPackageFullName`；成功时长度含 NUL）。
        ///
        /// 放宽为 `pub(crate)`（同上，仅可见性，逻辑不变）。
        pub(crate) fn package_full_name(&self) -> Option<String> {
            use windows::core::PWSTR;
            use windows::Win32::Storage::Packaging::Appx::GetPackageFullName;
            let mut buffer = vec![0u16; APPX_BUFFER_UNITS];
            let mut length = buffer.len() as u32;
            let status = unsafe {
                GetPackageFullName(self.handle, &mut length, Some(PWSTR(buffer.as_mut_ptr())))
            };
            if !status.is_ok()
                || length == 0
                || length as usize > buffer.len()
                || buffer[length as usize - 1] != 0
            {
                return None;
            }
            String::from_utf16(&buffer[..length as usize - 1])
                .ok()
                .filter(|value| !value.is_empty())
        }

        /// 进程创建时间（`GetProcessTimes` 的 FILETIME 100ns 原值；0 视为不可用）。
        pub(crate) fn creation_ticks(&self) -> Option<u64> {
            use windows::Win32::Foundation::FILETIME;
            use windows::Win32::System::Threading::GetProcessTimes;
            let mut creation = FILETIME::default();
            let mut exit = FILETIME::default();
            let mut kernel = FILETIME::default();
            let mut user = FILETIME::default();
            unsafe {
                GetProcessTimes(
                    self.handle,
                    &mut creation,
                    &mut exit,
                    &mut kernel,
                    &mut user,
                )
            }
            .ok()?;
            let ticks = ((creation.dwHighDateTime as u64) << 32) | creation.dwLowDateTime as u64;
            (ticks != 0).then_some(ticks)
        }

        /// 采样结束仍存活（`WaitForSingleObject(handle, 0) == WAIT_TIMEOUT`）。
        pub(crate) fn is_alive(&self) -> bool {
            use windows::Win32::Foundation::WAIT_TIMEOUT;
            use windows::Win32::System::Threading::WaitForSingleObject;
            (unsafe { WaitForSingleObject(self.handle, 0) }) == WAIT_TIMEOUT
        }
    }

    impl Drop for ProcessProbe {
        fn drop(&mut self) {
            let _ = unsafe { windows::Win32::Foundation::CloseHandle(self.handle) };
        }
    }

    /// 包全名 → 受系统托管的安装根（`GetPackagePathByFullName`，两段式）。
    ///
    /// 放宽为 `pub(crate)`（同上，仅可见性，逻辑不变）：普通独立采集由实测包全名
    /// 取受系统托管的安装根。
    pub(crate) fn package_install_root(full_name: &str) -> Option<PathBuf> {
        use windows::core::{PCWSTR, PWSTR};
        use windows::Win32::Storage::Packaging::Appx::GetPackagePathByFullName;
        let wide: Vec<u16> = full_name.encode_utf16().chain(std::iter::once(0)).collect();
        let mut len: u32 = 0;
        // 第一段只取所需长度（ERROR_INSUFFICIENT_BUFFER = 122）。
        let first = unsafe { GetPackagePathByFullName(PCWSTR(wide.as_ptr()), &mut len, None) };
        if first.0 != 122 || len == 0 || len as usize > APPX_BUFFER_UNITS {
            return None;
        }
        let mut buffer = vec![0u16; len as usize];
        let second = unsafe {
            GetPackagePathByFullName(
                PCWSTR(wide.as_ptr()),
                &mut len,
                Some(PWSTR(buffer.as_mut_ptr())),
            )
        };
        if second.0 != 0 || len == 0 || len as usize > buffer.len() {
            return None;
        }
        let end = buffer.iter().position(|unit| *unit == 0)?;
        let path = PathBuf::from(String::from_utf16(&buffer[..end]).ok()?);
        path.is_absolute().then_some(path)
    }

    /// CLI 文件的持有句柄身份 / 长度 / 修改时间戳。
    #[derive(Clone, Copy)]
    pub(crate) struct CliStamp {
        pub(crate) identity: (u32, u64),
        pub(crate) len: u64,
        pub(crate) modified: u64,
    }

    /// 在同一持有句柄上读身份/长度/mtime；重解析点/目录/身份 0 → `None`。
    fn handle_stamp(file: &std::fs::File) -> Option<CliStamp> {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::Storage::FileSystem::{
            GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY,
            FILE_ATTRIBUTE_REPARSE_POINT,
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }.ok()?;
        if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
            || info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0
        {
            return None;
        }
        let join = |high: u32, low: u32| (u64::from(high) << 32) | u64::from(low);
        let index = join(info.nFileIndexHigh, info.nFileIndexLow);
        if index == 0 {
            return None;
        }
        Some(CliStamp {
            identity: (info.dwVolumeSerialNumber, index),
            len: join(info.nFileSizeHigh, info.nFileSizeLow),
            modified: join(
                info.ftLastWriteTime.dwHighDateTime,
                info.ftLastWriteTime.dwLowDateTime,
            ),
        })
    }

    /// 逐段核验：路径本身不得带 `FILE_ATTRIBUTE_REPARSE_POINT`，且形态必须
    /// 是要求目录 / 常规文件。任何不符 → `None`（不可核验）。
    fn verify_path_segment(path: &Path, want_dir: bool) -> Option<()> {
        use std::os::windows::fs::MetadataExt;
        let meta = std::fs::symlink_metadata(path).ok()?;
        if meta.file_attributes()
            & windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT.0
            != 0
        {
            return None;
        }
        let shape_ok = if want_dir {
            meta.file_type().is_dir()
        } else {
            meta.file_type().is_file()
        };
        shape_ok.then_some(())
    }

    /// 句柄的最终规范路径（`GetFinalPathNameByHandleW`，VOLUME_NAME_DOS）。
    fn final_path_of_handle(file: &std::fs::File) -> Option<PathBuf> {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::Storage::FileSystem::{GetFinalPathNameByHandleW, VOLUME_NAME_DOS};
        let mut buffer = vec![0u16; APPX_BUFFER_UNITS];
        let length = unsafe {
            GetFinalPathNameByHandleW(HANDLE(file.as_raw_handle()), &mut buffer, VOLUME_NAME_DOS)
        };
        if length == 0 || length as usize > buffer.len() {
            return None;
        }
        let end = buffer
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(length as usize);
        if end == 0 {
            return None;
        }
        let path = PathBuf::from(String::from_utf16(&buffer[..end]).ok()?);
        path.is_absolute().then_some(path)
    }

    /// 打开同包 CLI：4 段逐段无重解析点、`FILE_SHARE_READ`（禁写禁删）打开、
    /// 同句柄身份校验 + `GetFinalPathNameByHandleW` 位于安装根内。
    ///
    /// 返回的句柄必须由调用方一直持有到 SHA-256 与两条声明探针 `spawn` 完成，
    /// 消除冷探测窗口内的文件替换 TOCTOU。
    pub(crate) fn open_cli_shared_read(
        install_root: &Path,
    ) -> Option<(std::fs::File, PathBuf, CliStamp)> {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ};

        // 4 段：install_root / app / resources / codex.exe（不向上扫描系统盘祖先，
        // 避免把合法卷挂载点误杀官方包）。
        verify_path_segment(install_root, true)?;
        let app = install_root.join("app");
        verify_path_segment(&app, true)?;
        let resources = app.join("resources");
        verify_path_segment(&resources, true)?;
        let cli = resources.join("codex.exe");
        verify_path_segment(&cli, false)?;

        let file = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ.0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(&cli)
            .ok()?;
        let stamp = handle_stamp(&file)?;
        let final_path = final_path_of_handle(&file)?;
        let canonical_root = std::fs::canonicalize(install_root).ok()?;
        if !path_within_root(&final_path, &canonical_root) {
            return None;
        }
        Some((file, cli, stamp))
    }

    fn sha256_reader(mut reader: impl std::io::Read) -> Option<String> {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        let mut buffer = vec![0u8; 1024 * 1024];
        loop {
            let read = reader.read(&mut buffer).ok()?;
            if read == 0 {
                break;
            }
            hash.update(&buffer[..read]);
        }
        Some(
            hash.finalize()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect(),
        )
    }

    /// 同包 CLI 的只读核验结论（按 `(package_full_name, identity, len, mtime)` 缓存）。
    struct CliCacheEntry {
        package_full_name: String,
        identity: (u32, u64),
        len: u64,
        modified: u64,
        sha256: String,
        version_ok: bool,
        queue_help_ok: bool,
    }

    static CLI_CACHE: std::sync::OnceLock<std::sync::Mutex<Option<CliCacheEntry>>> =
        std::sync::OnceLock::new();

    /// 声明探针 spawn 计数（仅测试构建；只在 pinned 分支两处
    /// `run_cli_bounded_with_timeout` 调用前递增，生产构建零存在/零副作用）。
    #[cfg(test)]
    static DECLARATIVE_PROBE_SPAWN_COUNT: std::sync::atomic::AtomicUsize =
        std::sync::atomic::AtomicUsize::new(0);

    /// 测试期记录一次声明探针 spawn（由 [`verified_cli`] pinned 分支调用）。
    #[cfg(test)]
    fn note_declarative_probe_spawn() {
        DECLARATIVE_PROBE_SPAWN_COUNT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// 读取声明探针 spawn 计数（测试期；用于断言热命中不重复执行探针）。
    #[cfg(test)]
    pub(crate) fn declarative_probe_spawn_count() -> usize {
        DECLARATIVE_PROBE_SPAWN_COUNT.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// 清零声明探针 spawn 计数（测试期；用例开始前在串行锁内调用）。
    #[cfg(test)]
    pub(crate) fn reset_declarative_probe_spawn_count() {
        DECLARATIVE_PROBE_SPAWN_COUNT.store(0, std::sync::atomic::Ordering::SeqCst);
    }

    struct VerifiedCli {
        path: PathBuf,
        sha256: String,
        version_ok: bool,
        queue_help_ok: bool,
    }

    /// 核验同包 `codex.exe`：4 段无重解析点 / 规范化为安装根内 /
    /// SHA-256 命中钉定值 / `--version` 与 `queue --help` 严格声明。
    ///
    /// 摘要不命中时**不 spawn** 未验二进制（评估层已按 `nq_cli_digest_mismatch`
    /// 拒绝）；只有摘要命中钉定值才执行两条 3s 硬截止声明探针。整个冷路径在
    /// 同一 `FILE_SHARE_READ` 句柄持有期内完成 SHA-256 与两次 `spawn`。
    /// 摘要是否命中钉定值（**测试构建的窄缝**：只替换此判定输入）。
    ///
    /// 生产恒为 `sha256 == PINNED_NATIVE_QUEUE_CLI_SHA256`；测试可用
    /// [`install_test_pin_override`] 把任意合成文件的摘要当作「已钉定」，
    /// 从而在**无旧官方包**的环境复现冷/热缓存与探针次数语义。
    ///
    /// 纪律：只改「哪份摘要算命中」，不改缓存算法本身（命中/失配分支、
    /// 身份戳比较与探针次数仍走真实代码）。
    #[cfg(test)]
    static TEST_PIN_OVERRIDE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

    #[cfg(test)]
    fn pinned_digest_matches(sha256: &str) -> bool {
        if let Some(override_digest) = TEST_PIN_OVERRIDE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
        {
            return sha256.eq_ignore_ascii_case(override_digest);
        }
        sha256.eq_ignore_ascii_case(PINNED_NATIVE_QUEUE_CLI_SHA256)
    }

    #[cfg(not(test))]
    fn pinned_digest_matches(sha256: &str) -> bool {
        sha256.eq_ignore_ascii_case(PINNED_NATIVE_QUEUE_CLI_SHA256)
    }

    /// 测试：安装/清除摘要命中替身（`None` = 恢复真实钉定值）。
    #[cfg(test)]
    pub(crate) fn install_test_pin_override(digest: Option<String>) {
        *TEST_PIN_OVERRIDE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = digest;
    }

    /// 测试：清空 CLI 缓存单槽（用例之间隔离；生产不调用）。
    #[cfg(test)]
    pub(crate) fn reset_cli_cache_for_test() {
        if let Some(lock) = CLI_CACHE.get() {
            *lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        }
    }

    fn verified_cli(package_full_name: &str, install_root: &Path) -> Option<VerifiedCli> {
        let (file, cli, stamp) = open_cli_shared_read(install_root)?;

        let lock = CLI_CACHE.get_or_init(|| std::sync::Mutex::new(None));
        let mut guard = lock.lock().ok()?;
        if let Some(cache) = guard.as_ref() {
            if cache.package_full_name == package_full_name
                && cache.identity == stamp.identity
                && cache.len == stamp.len
                && cache.modified == stamp.modified
            {
                // 缓存命中：本次仍以 `FILE_SHARE_READ` 句柄 + 4 段核验精确匹配
                // `(identity, len, mtime)`；函数返回即释放句柄，不跨请求长持。
                return Some(VerifiedCli {
                    path: cli,
                    sha256: cache.sha256.clone(),
                    version_ok: cache.version_ok,
                    queue_help_ok: cache.queue_help_ok,
                });
            }
        }
        // 哈希前身份 = 打开句柄时取得的 stamp；哈希后与 spawn 前再各复核一次。
        let before = stamp;
        let sha256 = sha256_reader(&file)?;
        let after = handle_stamp(&file)?;
        if after.identity != before.identity
            || after.len != before.len
            || after.modified != before.modified
        {
            return None;
        }
        let pinned = pinned_digest_matches(&sha256);
        let (version_ok, queue_help_ok) = if pinned {
            // spawn 前复核身份（同一持有句柄；共享模式禁写禁删）。
            let before_spawn = handle_stamp(&file)?;
            if before_spawn.identity != before.identity {
                return None;
            }
            #[cfg(test)]
            note_declarative_probe_spawn();
            let version_ok =
                run_cli_bounded_with_timeout(&cli, &["--version"], NQ_CLI_PROBE_TIMEOUT_MS)
                    .is_some_and(|output| {
                        version_output_ok(Some(output.exit_code), &output.stdout, &output.stderr)
                    });
            #[cfg(test)]
            note_declarative_probe_spawn();
            let queue_help_ok =
                run_cli_bounded_with_timeout(&cli, &["queue", "--help"], NQ_CLI_PROBE_TIMEOUT_MS)
                    .is_some_and(|output| {
                        queue_help_output_ok(Some(output.exit_code), &output.stdout, &output.stderr)
                    });
            (version_ok, queue_help_ok)
        } else {
            (false, false)
        };
        *guard = Some(CliCacheEntry {
            package_full_name: package_full_name.to_string(),
            identity: stamp.identity,
            len: stamp.len,
            modified: stamp.modified,
            sha256: sha256.clone(),
            version_ok,
            queue_help_ok,
        });
        Some(VerifiedCli {
            path: cli,
            sha256,
            version_ok,
            queue_help_ok,
        })
    }

    /// 一条声明探针的输出（stdout/stderr 为两路各自完整收流的独立文本）。
    pub(crate) struct CliProbeOutput {
        pub(crate) exit_code: i32,
        pub(crate) stdout: String,
        pub(crate) stderr: String,
    }

    /// 管道读线程向收集循环上报的事件。
    ///
    /// `Failed` 覆盖超限与读错：读线程**立即关闭读端**并退出，绝不排空 EOF。
    pub(crate) enum PipeEvent {
        /// 单路读到 EOF，附完整字节（≤ [`PIPE_CAP_BYTES`]）。
        Eof(&'static str, Vec<u8>),
        /// 单路读取失败（超限 / IO 错）。
        Failed(&'static str),
    }

    /// 有界子进程句柄抽象：生产实现为 [`std::process::Child`]，测试可注入替身，
    /// 直接经 [`run_bounded_streams`] 验证读错路径的「立即 kill + wait」。
    pub(crate) trait BoundedChild {
        fn kill(&mut self) -> std::io::Result<()>;
        fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>>;
        fn wait(&mut self) -> std::io::Result<std::process::ExitStatus>;
    }

    impl BoundedChild for std::process::Child {
        fn kill(&mut self) -> std::io::Result<()> {
            std::process::Child::kill(self)
        }

        fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
            std::process::Child::try_wait(self)
        }

        fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
            std::process::Child::wait(self)
        }
    }

    /// 生产子进程句柄的所有权包装（第五轮复审 P1：abort 窗耗尽不得丢弃 `Child`）。
    ///
    /// [`abort_and_reap`] 的固定收尾窗口（`ABORT_REAP_GRACE`）耗尽仍未确认退出时，
    /// 它只能返回（硬截止不得被 `wait` 穿透），但此时**句柄必须仍有归属**：
    /// `OwnedChild` 在 `Drop` 中把真正的 `std::process::Child` **所有权**移交 detached
    /// 线程执行 `kill + wait`，主路径立即返回。正常路径（`wait` 成功或 `try_wait`
    /// 已观测到退出态）只关闭句柄，不额外起线程。
    struct OwnedChild {
        child: Option<std::process::Child>,
        /// 已确认进程退出（`try_wait` 看到退出态，或 `wait` 成功返回）。
        terminated: bool,
    }

    impl OwnedChild {
        fn new(child: std::process::Child) -> Self {
            Self {
                child: Some(child),
                terminated: false,
            }
        }
    }

    impl BoundedChild for OwnedChild {
        fn kill(&mut self) -> std::io::Result<()> {
            match self.child.as_mut() {
                Some(child) => child.kill(),
                None => Err(std::io::Error::other("child handle already handed over")),
            }
        }

        fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
            let Some(child) = self.child.as_mut() else {
                return Ok(None);
            };
            let status = child.try_wait()?;
            if status.is_some() {
                self.terminated = true;
            }
            Ok(status)
        }

        fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
            let Some(child) = self.child.as_mut() else {
                return Err(std::io::Error::other("child handle already handed over"));
            };
            let status = child.wait()?;
            self.terminated = true;
            Ok(status)
        }
    }

    impl Drop for OwnedChild {
        fn drop(&mut self) {
            let Some(mut child) = self.child.take() else {
                return;
            };
            if self.terminated {
                return;
            }
            // 有界回收窗耗尽仍未确认退出：kill 已发出但内核收尾未完成。把句柄
            // 移交 detached 线程（kill 幂等失败可忽略），主路径立即返回，硬截止
            // 不被穿透。**只有 `try_wait()` 得到明确退出状态才解除登记**；查询
            // 失败或线程创建失败一律保留登记（普通声明据此保守拒绝）。
            //
            // 把「本次调用的子进程未在同步窗口内确认退出」这件事登记出去：普通
            // 形态的声明执行许可据此判定「不能保证已退出」，不会让新一代探针在
            // 旧进程仍存活时启动。
            // 先登记「未确认退出」，再移交回收线程。
            DETACHED_CLI_REAPERS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let reapers = &DETACHED_CLI_REAPERS;
            let detached = std::thread::Builder::new()
                .name("nq-cli-reaper".to_string())
                .spawn(move || {
                    // 只有确认子进程**已终止**才解除登记。判定以 `try_wait()` 得到
                    // 明确的退出状态为准：`Some(_)` = 已回收，`None` = 仍在跑。
                    // `wait()`/`try_wait()` 返回 Err 不能当作退出证据。
                    let _ = child.kill();
                    let exited = loop {
                        match child.try_wait() {
                            Ok(Some(_)) => break true,
                            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
                            Err(_) => break false,
                        }
                    };
                    if exited {
                        reapers.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                    }
                    // 无法确认退出：登记保持为正（后续声明探针一律不可证）。
                    // 这是「安全优于可用」的选择——绝不把可能存活的旧进程当成
                    // 已退出；运维可通过重启应用清空该状态。
                });
            // 回收线程创建失败：登记保持为正，后续声明探针一律不可证。
            if detached.is_err() {
                // 句柄已随闭包丢弃，进程由系统回收；计数保持，作为「不可证」标记。
            }
        }
    }

    /// 以绝对路径 + argv 数组 + `CREATE_NO_WINDOW` 执行一次 CLI（绝不经 shell /
    /// PATH / `cmd /c`）。
    ///
    /// * `deadline` 在 `spawn` **之前**建立，进程等待与双管道收流共享这**唯一**
    ///   硬截止（不叠加额外宽限）；
    /// * 两路都必须成功收到 EOF 且单路不超过 64 KiB；任一路 IO 错/超限/超时、
    ///   只收到一路或退出码缺失 → `None`；
    /// * 超时/读错/退出查询失败立即 `kill + wait`；若 [`abort_and_reap`] 的有界
    ///   收尾窗口耗尽仍未确认退出，`Child` 句柄由 [`OwnedChild::drop`] 移交
    ///   detached 线程继续 `kill + wait`（主路径立即返回，最终回收不丢句柄）。
    pub(crate) enum CliRunOutcome {
        SpawnFailed,
        Ran(Option<CliProbeOutput>),
    }

    pub(crate) fn run_cli_bounded_with_timeout(
        cli: &Path,
        args: &[&str],
        timeout_ms: u64,
    ) -> Option<CliProbeOutput> {
        match run_cli_classified(cli, args, timeout_ms) {
            CliRunOutcome::SpawnFailed => None,
            CliRunOutcome::Ran(output) => output,
        }
    }

    pub(crate) fn run_cli_classified(cli: &Path, args: &[&str], timeout_ms: u64) -> CliRunOutcome {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};

        // 唯一硬截止在 spawn 之前建立：启动开销也计入预算。
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        let mut raw_child = match Command::new(cli)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
        {
            Ok(child) => child,
            Err(_) => return CliRunOutcome::SpawnFailed,
        };
        let Some(stdout) = raw_child.stdout.take() else {
            let _ = raw_child.kill();
            let _ = raw_child.wait();
            return CliRunOutcome::Ran(None);
        };
        let Some(stderr) = raw_child.stderr.take() else {
            // 未交给读线程前先释放 stdout 句柄，再终止并回收子进程。
            drop(stdout);
            let _ = raw_child.kill();
            let _ = raw_child.wait();
            return CliRunOutcome::Ran(None);
        };
        let mut child = OwnedChild::new(raw_child);
        CliRunOutcome::Ran(run_bounded_streams_until(
            &mut child, stdout, stderr, deadline,
        ))
    }

    /// 生产/测试共用入口：以 `timeout_ms` 建立唯一硬截止后驱动
    /// [`run_bounded_streams_until`]。
    ///
    /// 测试可直接注入返回 `Err` 的读端与 [`BoundedChild`] 替身，验证读错路径
    /// 立即 `kill + wait` 且不穿透截止。
    pub(crate) fn run_bounded_streams<C: BoundedChild>(
        child: &mut C,
        stdout: impl std::io::Read + Send + 'static,
        stderr: impl std::io::Read + Send + 'static,
        timeout_ms: u64,
    ) -> Option<CliProbeOutput> {
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        run_bounded_streams_until(child, stdout, stderr, deadline)
    }

    /// 单循环并发事件驱动核心（T1d-2 复审 P1-2）。
    ///
    /// 同一循环同时观察：**唯一** `deadline`、两路管道事件与子进程退出态；
    /// 任一异常（`Failed`、同路重复终值、通道断开早于两路终值、`try_wait` 出错、
    /// 超时）立即 [`abort_and_reap`]（先 `kill` 再 `wait`），不等待进程自然退出、
    /// 不排空 EOF、不叠加每路宽限。只有 `exit_status + stdout + stderr` 齐备才
    /// `join` 两读线程并返回 `Some`。
    fn run_bounded_streams_until<C: BoundedChild>(
        child: &mut C,
        stdout: impl std::io::Read + Send + 'static,
        stderr: impl std::io::Read + Send + 'static,
        deadline: Instant,
    ) -> Option<CliProbeOutput> {
        use std::sync::mpsc::{self, RecvTimeoutError};

        let (sender, receiver) = mpsc::channel::<PipeEvent>();
        let stdout_reader = spawn_pipe_reader("stdout", stdout, sender.clone());
        let stderr_reader = spawn_pipe_reader("stderr", stderr, sender);

        let mut exit_status: Option<std::process::ExitStatus> = None;
        let mut stdout_bytes: Option<Vec<u8>> = None;
        let mut stderr_bytes: Option<Vec<u8>> = None;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                abort_and_reap(child, stdout_reader, stderr_reader, deadline);
                return None;
            }
            // 短超时接收让循环及时观察 try_wait 与截止（不阻塞到 deadline 尽头）。
            match receiver.recv_timeout(remaining.min(Duration::from_millis(10))) {
                Ok(PipeEvent::Eof(stream, bytes)) => {
                    let slot = match stream {
                        "stdout" => &mut stdout_bytes,
                        "stderr" => &mut stderr_bytes,
                        _ => {
                            abort_and_reap(child, stdout_reader, stderr_reader, deadline);
                            return None;
                        }
                    };
                    if slot.replace(bytes).is_some() {
                        // 同一路重复终值 = 读线程协议异常。
                        abort_and_reap(child, stdout_reader, stderr_reader, deadline);
                        return None;
                    }
                }
                Ok(PipeEvent::Failed(_)) => {
                    // 超限/读错：立即 kill + wait，不等待进程自然退出。
                    abort_and_reap(child, stdout_reader, stderr_reader, deadline);
                    return None;
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    // 通道断开但两路终值未齐 = 读线程异常退出。
                    if stdout_bytes.is_none() || stderr_bytes.is_none() {
                        abort_and_reap(child, stdout_reader, stderr_reader, deadline);
                        return None;
                    }
                }
            }
            if exit_status.is_none() {
                match child.try_wait() {
                    Ok(Some(status)) => exit_status = Some(status),
                    // 未退出时短暂让出：两路已关管道但进程仍在运行（通道已断开）
                    // 时避免紧循环空转；剩余时间不足 1ms 时按剩余时间封顶。
                    Ok(None) => std::thread::sleep(
                        Duration::from_millis(1)
                            .min(deadline.saturating_duration_since(Instant::now())),
                    ),
                    Err(_) => {
                        abort_and_reap(child, stdout_reader, stderr_reader, deadline);
                        return None;
                    }
                }
            }
            if let (Some(status), Some(stdout), Some(stderr)) = (
                exit_status.as_ref(),
                stdout_bytes.as_ref(),
                stderr_bytes.as_ref(),
            ) {
                // 两路都已送出终值：join 立即返回，确保线程被回收。
                let _ = stdout_reader.join();
                let _ = stderr_reader.join();
                // 正常出口同样受**唯一硬截止**约束（T1 第四轮复审 P1 / 第五轮
                // 复审 P1）：返回 `Some` 前做**最后一次** deadline 检查——即使
                // 结果在 join 期间才越界也不得当作成功。子进程已观测退出，
                // 幂等 kill + wait 立即回收后按异常路径返回 None。
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                return Some(CliProbeOutput {
                    exit_code: status.code()?,
                    stdout: String::from_utf8_lossy(stdout).into_owned(),
                    stderr: String::from_utf8_lossy(stderr).into_owned(),
                });
            }
        }
    }

    /// 异常终止并回收（T1 第四轮复审 P1：硬截止不可被 `wait` 穿透）。
    ///
    /// 先 `kill()`，随后只在**有界收尾窗口**（[`ABORT_REAP_GRACE`]）内用
    /// `try_wait()` 轮询退出态：
    /// * 已确认退出 → 补一次 `wait()`（此时立即返回，确保子进程句柄被回收）；
    /// * 窗口耗尽仍未退出 → **不再阻塞等待**，立即返回；生产路径的句柄由
    ///   [`OwnedChild::drop`] 移交 detached 线程继续 `kill + wait`（最终回收），
    ///   绝不静默丢弃 `Child`（读线程同样只在同一有界窗口内回收）。
    ///
    /// 该窗口与唯一硬截止解耦是为覆盖「截止刚到就 kill」的场景：被 `kill` 的
    /// 子进程需要极短时间完成内核收尾，测试需在返回后观测到它已终止；50ms 是
    /// 固定上限，不会随 deadline 无界等待，也不会拖穿 3s/10s 探针预算。
    fn abort_and_reap<C: BoundedChild>(
        child: &mut C,
        stdout_reader: std::thread::JoinHandle<()>,
        stderr_reader: std::thread::JoinHandle<()>,
        _deadline: Instant,
    ) {
        /// kill 后的固定有界收尾窗口（不随 deadline 放大）。
        const ABORT_REAP_GRACE: Duration = Duration::from_millis(50);
        let _ = child.kill();
        let reap_deadline = Instant::now() + ABORT_REAP_GRACE;
        loop {
            match child.try_wait() {
                Ok(Some(_)) => {
                    // 已确认退出：wait() 只会立即返回（std 语义），用于真正回收。
                    let _ = child.wait();
                    break;
                }
                Ok(None) => {
                    let remaining = reap_deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        break;
                    }
                    std::thread::sleep(remaining.min(Duration::from_millis(1)));
                }
                Err(_) => break,
            }
        }
        for handle in [stdout_reader, stderr_reader] {
            while !handle.is_finished() {
                let remaining = reap_deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                std::thread::sleep(remaining.min(Duration::from_millis(1)));
            }
            if handle.is_finished() {
                let _ = handle.join();
            }
        }
    }

    /// 单路管道读线程：读至 EOF；超过 [`PIPE_CAP_BYTES`] 或 `read()` 报错时
    /// **立即 `drop(pipe)` 关闭读端** → 上报 [`PipeEvent::Failed`] → 退出线程。
    /// 严禁继续循环排空 EOF（那会把硬截止拖穿）。
    pub(crate) fn spawn_pipe_reader(
        name: &'static str,
        mut pipe: impl std::io::Read + Send + 'static,
        sender: std::sync::mpsc::Sender<PipeEvent>,
    ) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            let mut collected = Vec::new();
            let mut buffer = [0u8; 8192];
            let event = loop {
                match pipe.read(&mut buffer) {
                    Ok(0) => break PipeEvent::Eof(name, collected),
                    Ok(read) => {
                        if collected.len().saturating_add(read) > PIPE_CAP_BYTES {
                            // 超限：立即关闭读端并上报失败，不排空 EOF。
                            drop(pipe);
                            break PipeEvent::Failed(name);
                        }
                        collected.extend_from_slice(&buffer[..read]);
                    }
                    Err(_) => {
                        // 读错：同样立即关闭读端并上报失败。
                        drop(pipe);
                        break PipeEvent::Failed(name);
                    }
                }
            };
            let _ = sender.send(event);
        })
    }

    // ------------------------------------------------------------
    // CLI_CACHE 特征化证据测试（Task 7 证据项）
    // ------------------------------------------------------------
    //
    // 本模块是唯一会真实 spawn 已核验 CLI 的单元测试：它直接调用生产核验内核
    // [`verified_cli`]（`--version` / `queue --help` 两条只读声明探针），取证
    // 冷/热缓存与身份戳失配语义。`live_host_facts` 在 `cfg(test)` 下仍固定返回
    // 保守事实（不读真实 `~/.codex`、不控制/重启 Codex）；生产构建不编译本模块。
    #[cfg(test)]
    mod cli_cache_evidence_tests {
        use super::*;

        /// `CLI_CACHE` 是单槽全局缓存；本文件两条证据用例互斥执行，避免互相踩踏。
        static CLI_CACHE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

        fn lock_cli_cache_tests() -> std::sync::MutexGuard<'static, ()> {
            CLI_CACHE_TEST_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
        }

        /// 用例 A（真实安装根，冷/热）：冷填充 = 2 次声明探针；热命中 = 0 新增。
        #[test]
        fn cli_cache_cold_then_hot_on_real_install_root() {
            let _guard = lock_cli_cache_tests();
            reset_declarative_probe_spawn_count();

            let install_root =
                package_install_root(PINNED_PACKAGE_FULL_NAME).unwrap_or_else(|| {
                    panic!(
                        "环境缺证：本机未找到官方 Codex 包 {PINNED_PACKAGE_FULL_NAME} 的安装根，\
                     冷/热证据未成立"
                    )
                });
            let exe = install_root.join("app").join("resources").join("codex.exe");
            let meta = std::fs::metadata(&exe)
                .unwrap_or_else(|error| panic!("环境缺证：无法读取 {}：{error}", exe.display()));
            println!(
                "[cli_cache A] install_root={} exe_len={} exe_mtime={:?}",
                install_root.display(),
                meta.len(),
                meta.modified().ok()
            );

            // 唯一包全名（与另一用例及全局单槽缓存隔离）。
            let package_full_name = "Test.Unique.CliCache.ColdHot_0";

            let cold_started = Instant::now();
            let cold = verified_cli(package_full_name, &install_root)
                .unwrap_or_else(|| panic!("冷路径核验失败：{}", exe.display()));
            let cold_elapsed = cold_started.elapsed();
            println!(
                "[cli_cache A] cold sha256={} version_ok={} queue_help_ok={} spawn={} elapsed={cold_elapsed:?}",
                cold.sha256,
                cold.version_ok,
                cold.queue_help_ok,
                declarative_probe_spawn_count()
            );
            assert!(
                cold.sha256
                    .eq_ignore_ascii_case(PINNED_NATIVE_QUEUE_CLI_SHA256),
                "环境不满足钉定值：实际 sha256={} vs pinned={}；冷/热证据未成立",
                cold.sha256,
                PINNED_NATIVE_QUEUE_CLI_SHA256
            );
            assert_eq!(
                declarative_probe_spawn_count(),
                2,
                "冷填充必须在同一持有句柄上执行 --version 与 queue --help 两次声明探针"
            );
            assert!(cold.version_ok, "--version 声明必须通过");
            assert!(cold.queue_help_ok, "queue --help 声明必须通过");
            assert!(
                paths_equal(&cold.path, &exe),
                "核验路径必须是安装根内 codex.exe：{}",
                cold.path.display()
            );

            let hot_started = Instant::now();
            let hot = verified_cli(package_full_name, &install_root)
                .unwrap_or_else(|| panic!("热路径核验失败：{}", exe.display()));
            let hot_elapsed = hot_started.elapsed();
            println!(
                "[cli_cache A] hot sha256={} version_ok={} queue_help_ok={} spawn={} elapsed={hot_elapsed:?}",
                hot.sha256,
                hot.version_ok,
                hot.queue_help_ok,
                declarative_probe_spawn_count()
            );
            assert_eq!(hot.sha256, cold.sha256, "热命中必须复用同一摘要");
            assert_eq!(hot.version_ok, cold.version_ok);
            assert_eq!(hot.queue_help_ok, cold.queue_help_ok);
            assert_eq!(
                declarative_probe_spawn_count(),
                2,
                "热命中不得重复执行声明探针"
            );
        }

        /// 用例 B（身份戳失配，临时根）：
        /// 冷填充 = 2 次探针；同路径新文件对象使缓存失配并重核验，但摘要不再命中
        /// 钉定值 → 不 spawn、标志位 false；随后新缓存可热命中（spawn 不增）。
        #[test]
        fn cli_cache_identity_stamp_mismatch_revalidates() {
            let _guard = lock_cli_cache_tests();
            reset_declarative_probe_spawn_count();

            let real_root = package_install_root(PINNED_PACKAGE_FULL_NAME).unwrap_or_else(|| {
                panic!(
                    "环境缺证：本机未找到官方 Codex 包 {PINNED_PACKAGE_FULL_NAME} 的安装根，\
                     失配证据未成立"
                )
            });
            let source = real_root.join("app").join("resources").join("codex.exe");
            let source_len = std::fs::metadata(&source)
                .unwrap_or_else(|error| panic!("环境缺证：无法读取 {}：{error}", source.display()))
                .len();

            let temp = tempfile::tempdir().expect("创建临时安装根");
            let root = temp.path().to_path_buf();
            let resources = root.join("app").join("resources");
            std::fs::create_dir_all(&resources).expect("创建 <root>/app/resources");
            let cli = resources.join("codex.exe");
            let copy_started = Instant::now();
            std::fs::copy(&source, &cli).expect("复制同字节 codex.exe 到临时安装根");
            let copy_elapsed = copy_started.elapsed();
            let copied_len = std::fs::metadata(&cli).expect("读取复制文件元数据").len();
            println!(
                "[cli_cache B] temp_root={} source_len={} copied_len={} copy_elapsed={copy_elapsed:?}",
                root.display(),
                source_len,
                copied_len
            );
            assert_eq!(copied_len, source_len, "复制必须字节一致（长度至少一致）");

            let package_full_name = "Test.Unique.CliCache.StampMismatch_0";

            let cold = verified_cli(package_full_name, &root)
                .unwrap_or_else(|| panic!("冷路径核验失败：{}", cli.display()));
            println!(
                "[cli_cache B] cold sha256={} version_ok={} queue_help_ok={} spawn={}",
                cold.sha256,
                cold.version_ok,
                cold.queue_help_ok,
                declarative_probe_spawn_count()
            );
            assert!(
                cold.sha256
                    .eq_ignore_ascii_case(PINNED_NATIVE_QUEUE_CLI_SHA256),
                "复制文件摘要未命中原钉定值：实际 {} vs pinned {}；失配证据未成立",
                cold.sha256,
                PINNED_NATIVE_QUEUE_CLI_SHA256
            );
            assert_eq!(
                declarative_probe_spawn_count(),
                2,
                "冷填充必须执行两次声明探针"
            );
            assert!(cold.version_ok, "临时副本 --version 声明必须通过");
            assert!(cold.queue_help_ok, "临时副本 queue --help 声明必须通过");

            // 原地替换为同路径新文件对象：删除后重建，长度/内容都变化
            // （identity / len / mtime 至少一项变化）。
            let replacement = vec![0x5Au8; 64 * 1024];
            std::fs::remove_file(&cli).expect("删除临时 codex.exe");
            std::fs::write(&cli, &replacement).expect("以新文件对象重建临时 codex.exe");
            let replaced_len = std::fs::metadata(&cli).expect("读取替换文件元数据").len();
            let expected_sha = sha256_reader(std::fs::File::open(&cli).expect("打开替换文件"))
                .expect("计算替换文件摘要");
            println!(
                "[cli_cache B] replaced_len={} replacement_sha256={} pinned={}",
                replaced_len, expected_sha, PINNED_NATIVE_QUEUE_CLI_SHA256
            );
            assert_ne!(replaced_len, copied_len, "替换文件长度必须变化");

            let revalidated = verified_cli(package_full_name, &root)
                .unwrap_or_else(|| panic!("身份戳失配后重核验失败：{}", cli.display()));
            println!(
                "[cli_cache B] after_replace sha256={} version_ok={} queue_help_ok={} spawn={}",
                revalidated.sha256,
                revalidated.version_ok,
                revalidated.queue_help_ok,
                declarative_probe_spawn_count()
            );
            assert_eq!(
                revalidated.sha256, expected_sha,
                "身份戳失配必须重新读取并摘要当前文件"
            );
            assert_ne!(
                revalidated.sha256, cold.sha256,
                "新文件摘要必须与原缓存不同"
            );
            assert!(
                !revalidated
                    .sha256
                    .eq_ignore_ascii_case(PINNED_NATIVE_QUEUE_CLI_SHA256),
                "替换内容不得命中钉定值"
            );
            assert_eq!(
                declarative_probe_spawn_count(),
                2,
                "摘要不命中钉定值时必须不 spawn"
            );
            assert!(
                !revalidated.version_ok,
                "摘要不命中时 version_ok 必须为 false"
            );
            assert!(
                !revalidated.queue_help_ok,
                "摘要不命中时 queue_help_ok 必须为 false"
            );

            let hot_again = verified_cli(package_full_name, &root)
                .unwrap_or_else(|| panic!("失配后新缓存热命中失败：{}", cli.display()));
            println!(
                "[cli_cache B] hot_after_replace sha256={} version_ok={} queue_help_ok={} spawn={}",
                hot_again.sha256,
                hot_again.version_ok,
                hot_again.queue_help_ok,
                declarative_probe_spawn_count()
            );
            assert_eq!(hot_again.sha256, revalidated.sha256);
            assert!(!hot_again.version_ok);
            assert!(!hot_again.queue_help_ok);
            assert_eq!(
                declarative_probe_spawn_count(),
                2,
                "新缓存热命中不得再执行声明探针"
            );
        }
    }

    /// 版本无关的缓存语义夹具（计划 R5 / Task 5 Step 2）。
    ///
    /// 与上面两条「真实旧包」用例的差别：本组用**临时合成文件** + 摘要命中窄缝，
    /// 在**无旧官方包**的环境复现同一段真实缓存代码（`verified_cli`）的语义：
    /// 冷填充两条探针各一次、热命中零新增、同路径身份戳变化后重核验、摘要不命中
    /// 零 spawn 且两个标志为 false。
    ///
    /// 纪律：**不**复制缓存算法、**不**放宽钉定语义——只替换「哪份摘要算命中」
    /// 与「探针输出」；命中/失配分支与身份戳比较仍走生产代码。
    #[cfg(test)]
    mod cli_cache_fixture_tests {
        use super::*;

        static FIXTURE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

        fn lock_fixtures() -> std::sync::MutexGuard<'static, ()> {
            FIXTURE_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
        }

        /// 造一个「安装根」：`app/resources/codex.exe` 为该字节序列的普通文件。
        fn synthetic_install_root(bytes: &[u8]) -> (tempfile::TempDir, std::path::PathBuf) {
            let temp = tempfile::tempdir().expect("临时根");
            let install_root = temp.path().join("pkg");
            let resources = install_root.join("app").join("resources");
            std::fs::create_dir_all(&resources).expect("目录");
            std::fs::write(resources.join("codex.exe"), bytes).expect("写合成 CLI");
            (temp, install_root)
        }

        /// sha256 hex（与生产 `sha256_reader` 同口径）。
        fn digest_of(bytes: &[u8]) -> String {
            sha256_reader(bytes).expect("摘要")
        }

        /// 冷填充 = 两条声明探针各一次；热命中 = 零新增。
        #[test]
        fn cli_cache_fixture_cold_then_hot_zero_spawn() {
            let _guard = lock_fixtures();
            let bytes = b"fixture-codex-cli-cold-hot";
            let (_temp, install_root) = synthetic_install_root(bytes);
            let digest = digest_of(bytes);
            install_test_pin_override(Some(digest.clone()));
            reset_cli_cache_for_test();
            reset_declarative_probe_spawn_count();

            let cold = verified_cli("Test.Fixture.ColdHot_0", &install_root)
                .expect("冷路径必须核验成功");
            assert_eq!(cold.sha256, digest, "摘要必须是合成文件的真实摘要");
            assert_eq!(
                declarative_probe_spawn_count(),
                2,
                "冷填充必须在同一持有句柄上执行 --version 与 queue --help 两次探针"
            );

            let hot = verified_cli("Test.Fixture.ColdHot_0", &install_root)
                .expect("热路径必须命中缓存");
            assert_eq!(hot.sha256, cold.sha256, "热命中复用同一摘要");
            assert_eq!(
                declarative_probe_spawn_count(),
                2,
                "热命中不得重复执行声明探针"
            );

            install_test_pin_override(None);
            reset_cli_cache_for_test();
        }

        /// 摘要不命中 ⇒ **零 spawn** 且两个声明标志均 false。
        #[test]
        fn cli_cache_fixture_digest_miss_spawns_nothing() {
            let _guard = lock_fixtures();
            let bytes = b"fixture-codex-cli-miss";
            let (_temp, install_root) = synthetic_install_root(bytes);
            install_test_pin_override(Some("0".repeat(64)));
            reset_cli_cache_for_test();
            reset_declarative_probe_spawn_count();

            let cold = verified_cli("Test.Fixture.Miss_0", &install_root)
                .expect("摘要不命中仍返回核验结论（但能力位为假）");
            assert!(!cold.version_ok, "摘要不命中不得声称 --version 通过");
            assert!(
                !cold.queue_help_ok,
                "摘要不命中不得声称 queue --help 通过"
            );
            assert_eq!(
                declarative_probe_spawn_count(),
                0,
                "摘要不命中必须零 spawn（不得执行未验二进制）"
            );

            install_test_pin_override(None);
            reset_cli_cache_for_test();
        }

        /// 同路径内容替换（身份戳变化）⇒ 缓存失配并重核验。
        #[test]
        fn cli_cache_fixture_identity_stamp_change_revalidates() {
            let _guard = lock_fixtures();
            let first = b"fixture-codex-cli-v1";
            let (_temp, install_root) = synthetic_install_root(first);
            let cli_path = install_root.join("app").join("resources").join("codex.exe");

            let first_digest = digest_of(first);
            install_test_pin_override(Some(first_digest.clone()));
            reset_cli_cache_for_test();
            reset_declarative_probe_spawn_count();
            let cold =
                verified_cli("Test.Fixture.Stamp_0", &install_root).expect("冷路径必须核验成功");
            assert_eq!(declarative_probe_spawn_count(), 2, "冷填充两次探针");

            // 同路径换成不同长度/内容（身份戳变化；Windows 下 mtime 可能同毫秒，
            // 因此同时改变长度以确保戳必然不同）。
            let second = b"fixture-codex-cli-v2-longer-content";
            std::fs::write(&cli_path, second).expect("替换合成 CLI");
            let second_digest = digest_of(second);
            assert_ne!(second_digest, first_digest, "两次内容必须不同");
            install_test_pin_override(Some(second_digest.clone()));

            let revalidated = verified_cli("Test.Fixture.Stamp_0", &install_root)
                .expect("身份戳失配后必须重核验成功");
            assert_eq!(revalidated.sha256, second_digest, "必须使用新文件的摘要");
            assert_eq!(
                declarative_probe_spawn_count(),
                4,
                "失配后必须重新执行两条声明探针（总 4 次）"
            );
            assert_ne!(cold.sha256, revalidated.sha256, "旧摘要不得被复用");

            install_test_pin_override(None);
            reset_cli_cache_for_test();
        }
    }
}

/// 当前进程可用的宿主事实：测试注入优先（绝不读真实 `~/.codex`），否则生产探测。
///
/// 生产冷探测（进程/包/CLI/377MB SHA-256/有界子进程/rollout 读取）**必须**在
/// `tokio::task::spawn_blocking` 中执行，避免阻塞异步 HTTP worker；测试构建的
/// 注入路径无阻塞，直接返回（仍经 [`live_host_facts`] 记录探测入口计数）。
#[cfg(windows)]
async fn current_host_facts(thread_id: &str) -> NativeQueueHostFacts {
    #[cfg(test)]
    {
        test_host_facts().unwrap_or_else(|| live_host_facts(thread_id))
    }
    #[cfg(all(not(test), feature = "native-queue-e2e"))]
    {
        if let Some(facts) = test_host_facts() {
            return facts;
        }
        // 读者端口在**当前线程**捕获（注入缝线程局部），随 blocking 闭包移动。
        let reader_client = super::codex_native_queue_identity::capture_reader_port();
        let thread_id = thread_id.to_owned();
        match tokio::task::spawn_blocking(move || {
            live_host_facts_with_client(&thread_id, reader_client)
        })
        .await
        {
            Ok(facts) => facts,
            Err(_) => conservative_host_facts(),
        }
    }
    #[cfg(all(not(test), not(feature = "native-queue-e2e")))]
    {
        // 读者端口在**当前线程**捕获（注入缝线程局部），随 blocking 闭包移动。
        let reader_client = super::codex_native_queue_identity::capture_reader_port();
        let thread_id = thread_id.to_owned();
        match tokio::task::spawn_blocking(move || {
            live_host_facts_with_client(&thread_id, reader_client)
        })
        .await
        {
            Ok(facts) => facts,
            Err(_) => conservative_host_facts(),
        }
    }
}

// ============================================================
// CLI executor（生产 stub：不 spawn）
// ============================================================

/// 一次 CLI `queue` 调用的结果形状（契约 §5.2）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeQueueCliOutcome {
    /// OS 明确证明子进程从未启动（唯一允许落 `not_sent` 的失败形态）。
    SpawnNotStarted { code: i32 },
    /// 子进程已退出：`queue_id` 仅在 exit 0 且解析到有效 ID 时为 `Some`。
    Exited { code: i32, queue_id: Option<String> },
    /// 超时（kill + wait 后记 `unknown`，绝不重试）。
    Timeout,
}

/// CLI 调用边界抽象；真实实现（同包绝对路径 + argv 数组 + CREATE_NO_WINDOW）
/// 在 T2 提供。本步生产 stub 不 spawn 任何进程。
pub trait NativeQueueCliExecutor {
    fn exec_queue(
        &self,
        cli_path: &Path,
        thread_id: &str,
        raw_text: &str,
        timeout_ms: u64,
    ) -> NativeQueueCliOutcome;
}

/// 唯一 CLI 调用计数点：测试期 +1，生产期无副作用。
///
/// 生产 stub 与 T2 真实 executor 都经过这里，保证「底层提交次数」只有一个
/// 计量点（不是第二套计数器）。
pub(crate) fn cli_exec_boundary() {
    #[cfg(all(
        windows,
        any(test, feature = "native-queue-e2e")
    ))]
    record_cli_exec();
}

/// T1 生产 stub：**不 spawn、不读 PATH、不操作桌面**，固定返回「未启动」。
#[derive(Debug, Default, Clone, Copy)]
pub struct StubNativeQueueCliExecutor;

impl NativeQueueCliExecutor for StubNativeQueueCliExecutor {
    fn exec_queue(
        &self,
        _cli_path: &Path,
        _thread_id: &str,
        _raw_text: &str,
        _timeout_ms: u64,
    ) -> NativeQueueCliOutcome {
        cli_exec_boundary();
        NativeQueueCliOutcome::SpawnNotStarted { code: 0 }
    }
}

// ============================================================
// HTTP 接线助手
// ============================================================

fn not_injectable_with_scope(
    device_id: &str,
    reason_code: &str,
    reason: &str,
) -> serde_json::Value {
    serde_json::json!({
        "injectable": false,
        "route": ROUTE,
        "channels": [ROUTE],
        "reasonCode": reason_code,
        "reason": reason,
        "textOnly": true,
        "attachmentUploadOnly": false,
        "attachmentUnavailableReasonCode": NQ_TEXT_ONLY,
        "pairingScope": pairing_scope(device_id),
        "hostId": HOST_ID,
    })
}

fn not_injectable(device_id: &str, reason_code: &str) -> serde_json::Value {
    let reason = refusal_reason(reason_code);
    not_injectable_with_scope(device_id, reason_code, reason)
}

/// `GET /session-send-info` 的候选分支结论（复审 P1-3：IPC 已证必须透传键）。
#[cfg(windows)]
pub(crate) enum NativeQueueSendInfoOutcome {
    /// 候选自行申报（双开 / 不可注入 / 票据库不可用等）。
    Respond(axum::http::StatusCode, serde_json::Value),
    /// 同实例 IPC 已证可用：本候选不抢占。`Some(key)` = 已核准的同实例键，
    /// 旧路径必须消费它（不得重新解析出别的线程）；`None` 仅测试事实缝可达。
    IpcVerified(Option<crate::services::codex_desktop_ipc::types::ThreadKey>),
}

/// `GET /session-send-info` 的候选分支（契约 §3.2）。
///
/// * 候选关闭 → `None`（旧路径行为完全不变）；
/// * 双开冲突 → `503 nq_candidate_conflict`（纵深防御；`gate` 已最前置拦截）；
/// * 测试事实/真实投影已证同实例 IPC 可用 → [`NativeQueueSendInfoOutcome::IpcVerified`]
///   携带已核准键交旧路径（不抢占、不重新解析）；
/// * 候选开启 → 共享完整资格评估；全部通过时在隔离根数据库**只写一行票据**，
///   不执行 CLI、不写 `codex_actions`。
#[cfg(windows)]
pub(crate) async fn send_info_native_queue(
    st: &crate::remote::server::RemoteState,
    device_id: &str,
    session: &crate::session::Session,
    now: i64,
) -> Option<NativeQueueSendInfoOutcome> {
    use NativeQueueSendInfoOutcome::{IpcVerified, Respond};
    if !candidate_enabled() {
        return None;
    }
    if dual_candidate_conflict() {
        return Some(Respond(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            dual_conflict_body(),
        ));
    }
    let admission = match evaluate_request_admission(st, device_id, session).await {
        NativeQueueEligibility::IpcVerified(key) => return Some(IpcVerified(key)),
        NativeQueueEligibility::IpcPreempted => {
            return Some(Respond(
                axum::http::StatusCode::OK,
                not_injectable(device_id, NQ_IPC_PREEMPTED),
            ))
        }
        NativeQueueEligibility::StaticRefused(code)
        | NativeQueueEligibility::DynamicRefused(code) => {
            return Some(Respond(
                axum::http::StatusCode::OK,
                not_injectable(device_id, code),
            ))
        }
        NativeQueueEligibility::Allowed(admission) => admission,
    };
    // 未决屏障复检与签发在同一个锁内：资格评估到写票之间出现新屏障也绝不签票。
    let minted = st
        .store
        .with(|conn| -> rusqlite::Result<Option<(String, String)>> {
            if crate::database::dao::codex_actions::native_queue_thread_barrier_conn(
                conn,
                &session.id,
            )? {
                return Ok(None);
            }
            let action_id = crate::services::codex_desktop_ipc::types::new_uuid();
            let token = format!("{}{}", super::random_hex_16(), super::random_hex_16());
            let digest = ticket_digest(&token);
            crate::database::dao::codex_actions::mint_native_queue_ticket_conn(
                conn,
                &crate::database::dao::codex_actions::NativeQueueTicketIdentity {
                    action_id: &action_id,
                    digest: &digest,
                    device_id,
                    thread_id: &session.id,
                    host_id: HOST_ID,
                },
                &admission.host_generation,
                &admission.package_version,
                &admission.cli_version,
                now.saturating_add(NATIVE_QUEUE_TICKET_TTL_MS),
            )?;
            Ok(Some((action_id, token)))
        });
    Some(match minted {
        Ok(Some((action_id, action_token))) => Respond(
            axum::http::StatusCode::OK,
            serde_json::json!({
                "injectable": true,
                "route": ROUTE,
                "channels": [ROUTE],
                "visibility": "after_refresh",
                "textOnly": true,
                "attachmentUploadOnly": false,
                "attachmentUnavailableReasonCode": NQ_TEXT_ONLY,
                "actionId": action_id,
                "actionTicket": action_token,
                "ticketExpiresInMs": NATIVE_QUEUE_TICKET_TTL_MS,
                "pairingScope": pairing_scope(device_id),
                "hostId": HOST_ID,
                "hostGenerationDigest": host_generation_digest(&admission.host_generation),
            }),
        ),
        Ok(None) => Respond(
            axum::http::StatusCode::OK,
            not_injectable(device_id, NQ_ACTION_UNRESOLVED),
        ),
        Err(_) => Respond(
            axum::http::StatusCode::OK,
            not_injectable(device_id, NQ_TICKET_STORE_UNAVAILABLE),
        ),
    })
}

/// 双开冲突响应体的唯一构造点（`gate` / handler 纵深共用同一 JSON 形状）。
fn dual_conflict_body() -> serde_json::Value {
    serde_json::json!({
        "error": NQ_CANDIDATE_CONFLICT,
        "reasonCode": NQ_CANDIDATE_CONFLICT,
    })
}

/// 原生队列动态资格冲突响应（409 + 精确 `reasonCode`，零写）。
fn eligibility_conflict_response(reason_code: &str) -> axum::response::Response {
    super::api::json_no_store(
        axum::http::StatusCode::CONFLICT,
        serde_json::json!({
            "error": reason_code,
            "reasonCode": reason_code,
            "route": ROUTE,
        }),
    )
}

/// 过期/已封印票据的 `200 desktop_native_queue_not_sent` 回执（契约 §3.3/§4.2）。
///
/// 唯一投影真值源：与 GET `/codex/action`、POST 冻结入口共用
/// [`crate::remote::codex_native_queue_delivery::project_native_queue_expired_not_sent`]，
/// 三条入口逐字段一致（含非空 `receipt` 对象；绝不出现 `receipt: null`）。
fn ticket_expired_response(action_id: &str) -> axum::response::Response {
    super::api::json_no_store(
        axum::http::StatusCode::OK,
        crate::remote::codex_native_queue_delivery::project_native_queue_expired_not_sent(
            action_id,
        ),
    )
}

/// 票据无效（不存在/归属不符/摘要不符/已消费）：`404 nq_ticket_invalid`。
///
/// 零写零墓碑；同形 404 不泄露票据是否存在。
fn ticket_invalid_response() -> axum::response::Response {
    super::api::json_no_store(
        axum::http::StatusCode::NOT_FOUND,
        serde_json::json!({
            "error": NQ_TICKET_INVALID,
            "reasonCode": NQ_TICKET_INVALID,
        }),
    )
}

/// 票据/账本存储不可读或写前事务失败：`503 nq_ticket_store_unavailable`。
///
/// GET `/codex/action` 原生队列分支与 POST 预检/冻结共用本映射（P2：绝不冒充
/// `200 not_sent`，也不降级为通用 `500 internal`）。
pub(crate) fn store_unavailable_response() -> axum::response::Response {
    super::api::json_no_store(
        axum::http::StatusCode::SERVICE_UNAVAILABLE,
        serde_json::json!({
            "error": NQ_TICKET_STORE_UNAVAILABLE,
            "reasonCode": NQ_TICKET_STORE_UNAVAILABLE,
        }),
    )
}

/// 投递不可用（非 Windows / 候选关闭纵深 / 历史占位）：`503 nq_delivery_unavailable`。
fn delivery_unavailable_response() -> axum::response::Response {
    super::api::json_no_store(
        axum::http::StatusCode::SERVICE_UNAVAILABLE,
        serde_json::json!({
            "error": NQ_DELIVERY_UNAVAILABLE,
            "reasonCode": NQ_DELIVERY_UNAVAILABLE,
        }),
    )
}

/// 一次投递结论 → HTTP 响应（T2-3 唯一映射点；首 POST / 同 ID 重放共用）。
///
/// | 结论 | HTTP | 说明 |
/// | --- | --- | --- |
/// | `Projected` | `200` | 统一投影（queued/observed/replied/unknown/not_sent） |
/// | `PayloadConflict` | `409` | `action_payload_conflict`（0 CLI） |
/// | `Conflict` | `409` | 动态资格/写前冻结拒绝（精确 `reasonCode`，0 写） |
/// | `TicketInvalid` | `404` | `nq_ticket_invalid`（零写零墓碑） |
/// | `NotFound` | `404` | `no_action`（错设备/线程/路由；零泄露） |
/// | `Forbidden` | `403` | 设备撤权/非批准线程 |
/// | `StoreUnavailable` | `503` | `nq_ticket_store_unavailable` |
/// | `Unavailable` | `503` | `nq_delivery_unavailable` |
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn native_queue_delivery_response(
    outcome: crate::remote::codex_native_queue_delivery::NativeQueueDeliveryOutcome,
) -> axum::response::Response {
    use crate::remote::codex_native_queue_delivery::NativeQueueDeliveryOutcome as Outcome;
    use axum::http::StatusCode;
    match outcome {
        Outcome::Projected(value) => super::api::json_no_store(StatusCode::OK, value),
        Outcome::PayloadConflict => super::api::json_no_store(
            StatusCode::CONFLICT,
            serde_json::json!({
                "error": "action_payload_conflict",
                "reasonCode": "action_payload_conflict",
            }),
        ),
        Outcome::Conflict(reason_code) => eligibility_conflict_response(reason_code),
        Outcome::TicketInvalid => ticket_invalid_response(),
        Outcome::NotFound => super::api::json_no_store(
            StatusCode::NOT_FOUND,
            serde_json::json!({"error": "no_action", "reasonCode": "no_action"}),
        ),
        Outcome::Forbidden => super::api::forbidden_defense(),
        Outcome::StoreUnavailable => store_unavailable_response(),
        Outcome::Unavailable => delivery_unavailable_response(),
    }
}

/// `POST /session-send` 的候选分支（`codexRoute == "desktop_native_queue"`）。
///
/// 入口前置（T1 起保留）：
///
/// * 双开冲突 → `503 nq_candidate_conflict`；
/// * 静态前置违例（作用域/隔离根/CODEX_HOME/设备批准/非 Codex/非 App）→ 403；
/// * **票据检查/过期封印先于动态资格**（复审 P1-6）：票据缺失/不存在/摘要或
///   归属不符 → 404 `nq_ticket_invalid`；票据过期 → 单事务原子封印 →
///   200 `not_sent (nq_ticket_expired)`，不受忙/IPC/宿主换代影响；
///   `registered`（已消费）→ T2-3 幂等重放（锁内复查：全匹配投影 / 异载荷
///   409 / 错归属 404），绝不改写、绝不返 `200 not_sent`；封印失败 →
///   503 `nq_ticket_store_unavailable`；
/// * 只有 `Active` 票据才进入动态资格（IPC/宿主/CLI/空闲/历史/屏障）→ 409 +
///   精确 `reasonCode`；
/// * 票据 `package_version`/`cli_version` 与实时事实不符 → 409 `nq_package_cli_unverified`；
/// * 实时宿主代际与票据不符 → 409 `nq_host_generation_changed`；
/// * 其余合法票据 → **T2-3 一次投递**（[`crate::remote::codex_native_queue_delivery::deliver_native_queue`]：
///   线程单飞 + 写前冻结 + 唯一一次 CLI + 结案 CAS），按
///   [`native_queue_delivery_response`] 统一映射。
#[cfg(windows)]
pub(crate) async fn session_send_native_queue(
    st: &crate::remote::server::RemoteState,
    device_id: &str,
    session: &crate::session::Session,
    text: &str,
    action_id: Option<&str>,
    action_ticket: Option<&str>,
    now: i64,
) -> axum::response::Response {
    use crate::database::dao::codex_actions as dao;

    if text.trim().is_empty() {
        return super::api::bad_request();
    }
    if !candidate_enabled() {
        return delivery_unavailable_response();
    }
    if dual_candidate_conflict() {
        return super::api::json_no_store(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            dual_conflict_body(),
        );
    }
    // 静态归属先于票据与动态资格：只读本机配置，绝不触发宿主/CLI/历史探测。
    // Task 1：第 6 步（绑定复核）走隔离读者（`VerifyBoundA`），是阻塞子进程
    // 调用 → 必须在受控阻塞边界内执行（`evaluate_static_admission_reader`）。
    if evaluate_static_admission_reader(st, device_id, session)
        .await
        .is_err()
    {
        return super::api::forbidden_defense();
    }
    // 票据静态归属/生命周期检查先于动态资格（复审 P1-6）：过期票据的封印是
    // 稳定终局，不因线程变忙、IPC 抢占或宿主换代而改变（过期票只读核对）。
    let Some(action_id) = action_id.filter(|value| !value.is_empty()) else {
        return ticket_invalid_response();
    };
    let Some(token) = action_ticket.filter(|value| !value.is_empty()) else {
        return ticket_invalid_response();
    };
    let digest = ticket_digest(token);
    let inspected = st.store.with(|conn| {
        // 批准闭包与实时时钟一律在 DAO 的 `IMMEDIATE` 事务内消费（P1-4）：
        // 绝不复用 `evaluate_static_admission` 的事务外批准结论或入口旧时钟。
        dao::inspect_or_expire_native_queue_ticket_conn(
            conn,
            &dao::NativeQueueTicketIdentity {
                action_id,
                digest: &digest,
                device_id,
                thread_id: &session.id,
                host_id: HOST_ID,
            },
            &|conn| is_device_approved_conn(conn, device_id),
            &*st.now_source,
        )
    });
    let ticket = match inspected {
        Ok(dao::NativeQueueTicketInspection::NotFound) => return ticket_invalid_response(),
        // 事务内复核发现批准撤销或设备失效：零写、零封印，统一 403（绝不凭
        // 事务外批准把过期票投影为 `not_sent`）。
        Ok(dao::NativeQueueTicketInspection::AuthRevoked) => {
            return super::api::forbidden_defense()
        }
        // T2-3：票据已被先前/并发投递消费（`registered`）不是新的非法票据——
        // 只允许按同一 `actionId` 幂等重放。交给投递编排做锁内复查：全匹配 →
        // 既有投影（0 CLI）；异载荷 → 409；错归属 → 404；绝不再新写/再 spawn。
        // （api.rs 的入口级只读重放已覆盖绝大多数重放；这里是并发竞态的兜底。）
        //
        // 但 `registered` 却没有对应的动作行属于不一致状态（例如手工改库）：
        // 保持 T1 的 404 `nq_ticket_invalid`，绝不因票据被消费就跳过动作身份。
        Ok(dao::NativeQueueTicketInspection::AlreadyRegistered) => {
            match st.store.with(|conn| dao::get_row(conn, action_id)) {
                Err(_) => return store_unavailable_response(),
                Ok(Some(row))
                    if row.route
                        == crate::services::codex_desktop_ipc::types::ControlRoute::DesktopNativeQueue
                        && row.kind == "send"
                        && row.device_id == device_id
                        && row.thread_id == session.id => {}
                // 无行或归属不符：同形 404（零写零墓碑，不泄露存在性）。
                Ok(_) => return ticket_invalid_response(),
            }
            let outcome = crate::remote::codex_native_queue_delivery::deliver_native_queue(
                st,
                device_id,
                &session.id,
                session,
                action_id,
                Some(token),
                text,
                now,
            )
            .await;
            return native_queue_delivery_response(outcome);
        }
        Ok(dao::NativeQueueTicketInspection::AlreadyExpired)
        | Ok(dao::NativeQueueTicketInspection::ExpiredNow) => {
            return ticket_expired_response(action_id)
        }
        Ok(dao::NativeQueueTicketInspection::Active(ticket)) => ticket,
        // DB 错误 / 封印未生效：绝不冒充 `200 not_sent`。
        Err(_) => return store_unavailable_response(),
    };

    // 只有仍有效（未过期、未登记）的原票才进入完整动态资格复查。
    let eligibility = evaluate_dynamic_admission(st, session).await;
    let admission = match eligibility {
        NativeQueueEligibility::Allowed(admission) => admission,
        refusal => {
            if let Some(outcome) =
                crate::remote::codex_native_queue_delivery::replay_existing_native_queue_action(
                    st,
                    device_id,
                    &session.id,
                    action_id,
                    Some(token),
                    text,
                    (st.now_source)(),
                )
                .await
            {
                return native_queue_delivery_response(outcome);
            }
            return match refusal {
                NativeQueueEligibility::IpcVerified(_) | NativeQueueEligibility::IpcPreempted => {
                    eligibility_conflict_response(NQ_IPC_PREEMPTED)
                }
                NativeQueueEligibility::StaticRefused(_) => super::api::forbidden_defense(),
                NativeQueueEligibility::DynamicRefused(code) => eligibility_conflict_response(code),
                NativeQueueEligibility::Allowed(_) => unreachable!(),
            };
        }
    };

    // 实时宿主代际必须与票据冻结值逐字一致。
    if admission.host_generation != ticket.host_generation {
        return eligibility_conflict_response(NQ_HOST_GENERATION_CHANGED);
    }
    // 票据冻结的包版本/CLI 版本必须与实时事实逐字一致（领票后漂移零写拦截）。
    if admission.package_version != ticket.package_version
        || admission.cli_version != ticket.cli_version
    {
        return eligibility_conflict_response(NQ_PACKAGE_CLI_UNVERIFIED);
    }

    // T2-3：合法原票进入一次投递（线程单飞 + 写前冻结 + 唯一一次 CLI + 结案）。
    // 投递函数在锁内再次按同一幂等判据复查 `actionId`（并发后到者 0 CLI）。
    let outcome = crate::remote::codex_native_queue_delivery::deliver_native_queue(
        st,
        device_id,
        &session.id,
        session,
        action_id,
        Some(token),
        text,
        now,
    )
    .await;
    native_queue_delivery_response(outcome)
}

// ============================================================
// 测试缝（只存在于 Windows 测试构建；生产路径不依赖）
// ============================================================
//
// 隔离纪律（2026-12-08 门禁竞态修复）：
// * `cfg(test)`：宿主事实与 IPC 投影事实是**线程本地**槽位。`cargo test` 默认
//   并行测试线程下，每个用例独占自己线程的槽；`reset_test_state()` 只清当前
//   线程，绝不会清掉别的用例刚装好的事实（修复默认并行线程下 R4 用例读到
//   `None` → 保守 `nq_official_host_missing` 的漂移失败）。
// * 个别多线程用例（`#[tokio::test(flavor = "multi_thread")]`）的请求在 worker
//   线程上消费事实：额外提供**显式**的进程级共享槽
//   [`install_test_host_facts_shared`]。它只允许在 `CANDIDATE_ENV_LOCK` 持锁期
//   内安装/清理——持锁用例之间因此互不可见（读侧先查线程本地，再回退共享槽）。
// * `native-queue-e2e` 特性构建（非测试）：回环宿主是单用途进程、axum 多线程
//   worker 共享事实，保持进程级全局槽。

/// 线程本地宿主事实（`None` = 未注入；生产路径永不读取）。
#[cfg(all(test, windows))]
thread_local! {
    static TEST_HOST_FACTS: std::cell::RefCell<Option<NativeQueueHostFacts>> =
        std::cell::RefCell::new(None);
    static TEST_IPC_ADMISSION: std::cell::RefCell<Option<NativeQueueIpcAdmissionFacts>> =
        std::cell::RefCell::new(None);
}

/// 跨线程共享的测试宿主事实（仅测试构建；供多线程用例显式安装，见模块注释）。
#[cfg(all(test, windows))]
static TEST_HOST_FACTS_SHARED: std::sync::Mutex<Option<NativeQueueHostFacts>> =
    std::sync::Mutex::new(None);

/// `native-queue-e2e` 回环宿主的进程级宿主事实（T4-1；生产候选 exe 不编译）。
#[cfg(all(windows, feature = "native-queue-e2e", not(test)))]
static TEST_HOST_FACTS: std::sync::Mutex<Option<NativeQueueHostFacts>> =
    std::sync::Mutex::new(None);

/// 唯一 CLI 调用边界计数（测试期由 [`record_cli_exec`] 递增）。
///
/// 计数面覆盖 lib 单测与 `native-queue-e2e` 集成测试（后者以 `not(test)`
/// 形态链接 lib，需要公开读取口供零 CLI 断言；不影响任何产品资格判定）。
#[cfg(all(
    windows,
    any(test, feature = "native-queue-e2e")
))]
static CLI_EXEC_COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// 宿主事实采集入口计数（测试期由 [`record_host_probe_call`] 递增）。
///
/// T1c-1 RED：错线程 / 非 App / 错根 / 非法 `CODEX_HOME` 必须在任何宿主探测
/// 之前被拒，因此该计数必须保持 0。
#[cfg(all(test, windows))]
static HOST_PROBE_CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// 正式历史真实读取次数（测试期由 [`record_formal_history_read`] 递增）。
///
/// 复审 P1-5：忙态（`Some(true)`）/空闲未知（`None`）必须在读取完整 rollout
/// 之前短路，该计数保持 0。
#[cfg(all(test, windows))]
static FORMAL_HISTORY_READS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// 安装/清除当前线程的测试宿主事实（每个用例先 `reset_test_state()` 再注入）。
#[cfg(all(test, windows))]
pub(crate) fn install_test_host_facts(facts: Option<NativeQueueHostFacts>) {
    TEST_HOST_FACTS.with(|slot| *slot.borrow_mut() = facts);
}

/// 安装/清除回环宿主进程级测试宿主事实（仅 `native-queue-e2e` 非测试构建）。
#[cfg(all(windows, feature = "native-queue-e2e", not(test)))]
pub(crate) fn install_test_host_facts(facts: Option<NativeQueueHostFacts>) {
    *TEST_HOST_FACTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = facts;
}

/// 安装/清除跨线程共享的测试宿主事实。
///
/// 仅供「请求必须跑在 tokio worker 线程上」的多线程用例；调用方必须保证
/// 安装与清理都发生在同一把 `CANDIDATE_ENV_LOCK` 持锁期内（其余夹具都要拿
/// 那把锁，因此不会读到别的用例的共享事实）。
#[cfg(all(test, windows))]
pub(crate) fn install_test_host_facts_shared(facts: Option<NativeQueueHostFacts>) {
    *TEST_HOST_FACTS_SHARED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = facts;
}

/// 读取测试宿主事实（复制；线程本地优先，未注入 = `None`）。
#[cfg(all(test, windows))]
pub(crate) fn test_host_facts() -> Option<NativeQueueHostFacts> {
    TEST_HOST_FACTS
        .with(|slot| slot.borrow().clone())
        .or_else(|| {
            TEST_HOST_FACTS_SHARED
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        })
}

#[cfg(all(target_os = "macos", any(test, feature = "native-queue-e2e")))]
pub(crate) fn test_host_facts() -> Option<NativeQueueHostFacts> {
    None
}

/// 读取回环宿主进程级测试宿主事实（复制；未注入 = `None`）。
#[cfg(all(windows, feature = "native-queue-e2e", not(test)))]
pub(crate) fn test_host_facts() -> Option<NativeQueueHostFacts> {
    TEST_HOST_FACTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// `native-queue-e2e` 回环宿主的**公开**注入缝（T4-1）。
///
/// 仅 `native-queue-e2e` 特性构建包含本函数；生产候选 exe 与 release 构建
/// 不编译该特性，故函数不存在、注入不可达。`src/bin` 下的回环宿主是独立
/// crate target，无法调用 `pub(crate)` 测试缝，故这里只暴露这一个最小入口。
#[cfg(all(windows, feature = "native-queue-e2e", not(test)))]
pub fn install_native_queue_e2e_host_facts(facts: Option<NativeQueueHostFacts>) {
    install_test_host_facts(facts);
}

/// 安装/清除当前线程的测试同实例 IPC 投影事实（T1c-2 接线前只保证可注入）。
#[cfg(all(test, windows))]
pub(crate) fn install_test_ipc_admission(facts: Option<NativeQueueIpcAdmissionFacts>) {
    TEST_IPC_ADMISSION.with(|slot| *slot.borrow_mut() = facts);
}

/// 读取测试同实例 IPC 投影事实（复制；未注入 = `None`）。
#[cfg(all(test, windows))]
pub(crate) fn test_ipc_admission() -> Option<NativeQueueIpcAdmissionFacts> {
    TEST_IPC_ADMISSION.with(|slot| slot.borrow().clone())
}

/// 宿主探测入口计数 +1（只由 [`live_host_facts`] 的测试路径调用）。
/// 测试：M1 IPC 解析入口计数（P0-2 证明普通 POST 不调用它）。
#[cfg(all(test, windows))]
static IPC_RESOLUTION_CALLS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(all(test, windows))]
pub(crate) fn record_ipc_resolution_call() {
    IPC_RESOLUTION_CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

#[cfg(all(test, windows))]
pub(crate) fn ipc_resolution_calls() -> usize {
    IPC_RESOLUTION_CALLS.load(std::sync::atomic::Ordering::SeqCst)
}

#[cfg(all(test, windows))]
pub(crate) fn record_host_probe_call() {
    HOST_PROBE_CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

/// 读取宿主探测入口计数（T1c-1 早拒用例期望 0）。
#[cfg(all(test, windows))]
pub(crate) fn host_probe_call_count() -> usize {
    HOST_PROBE_CALLS.load(std::sync::atomic::Ordering::SeqCst)
}

/// CLI 调用边界计数 +1（只由 [`cli_exec_boundary`] 调用）。
#[cfg(all(
    windows,
    any(test, feature = "native-queue-e2e")
))]
pub(crate) fn record_cli_exec() {
    CLI_EXEC_COUNT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

/// 读取 CLI 调用边界计数（T1 期望恒 0；集成测试同款零调用断言）。
#[cfg(all(
    windows,
    any(test, feature = "native-queue-e2e")
))]
pub fn cli_exec_count() -> usize {
    CLI_EXEC_COUNT.load(std::sync::atomic::Ordering::SeqCst)
}

/// 复位 CLI 调用边界计数（测试夹具隔离用；生产构建不存在）。
#[cfg(all(
    windows,
    any(test, feature = "native-queue-e2e")
))]
pub fn reset_cli_exec_count() {
    CLI_EXEC_COUNT.store(0, std::sync::atomic::Ordering::SeqCst);
}

/// 正式历史真实读取次数 +1（只由 [`note_formal_history_read`] 调用）。
#[cfg(all(test, windows))]
pub(crate) fn record_formal_history_read() {
    FORMAL_HISTORY_READS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

/// 读取正式历史真实读取次数（忙态/空闲未知用例期望 0）。
#[cfg(all(test, windows))]
pub(crate) fn formal_history_read_count() -> usize {
    FORMAL_HISTORY_READS.load(std::sync::atomic::Ordering::SeqCst)
}

/// 清空**当前线程**的测试宿主事实、IPC 投影事实，并复位进程级共享槽与计数
/// （用例间隔离）。
///
/// 宿主/IPC 事实以线程本地为主：默认并行测试线程下本函数不会越过线程边界
/// 清除其他用例刚注入的事实（修复 R4 用例读到 `None` → 保守
/// `nq_official_host_missing` 的漂移失败）。共享槽与三个计数仍是进程级状态，
/// 故调用方必须持有 `CANDIDATE_ENV_LOCK`（既有夹具纪律）再调用，避免与并发
/// 用例互相清零。
#[cfg(all(test, windows))]
pub(crate) fn reset_test_state() {
    install_test_host_facts(None);
    install_test_ipc_admission(None);
    install_test_host_facts_shared(None);
    CLI_EXEC_COUNT.store(0, std::sync::atomic::Ordering::SeqCst);
    HOST_PROBE_CALLS.store(0, std::sync::atomic::Ordering::SeqCst);
    FORMAL_HISTORY_READS.store(0, std::sync::atomic::Ordering::SeqCst);
    IPC_RESOLUTION_CALLS.store(0, std::sync::atomic::Ordering::SeqCst);
}

#[cfg(test)]
pub(crate) static CANDIDATE_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
