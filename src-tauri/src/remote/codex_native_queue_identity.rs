//! Windows 官方 Codex App 原生队列 · 原线程身份定位器与运行态守卫契约。
//!
//! 统一收口领票、POST 写前复核、正式历史读取与 A 专用会话源：
//! - 绑定同一个隔离资料根、默认 `.codex` 根、正式线程 ID 与已验证的 rollout 文件句柄身份；
//! - 打开正文或执行投递前复核无重解析点、无跨根、无来源漂移；
//! - 生产运行态必须由 `candidate_guard::NativeQueueStartupPermit` 一次性建立。

#[cfg(any(windows, target_os = "macos"))]
use std::path::{Path, PathBuf};
#[cfg(any(windows, target_os = "macos"))]
use std::sync::OnceLock;

#[cfg(any(windows, target_os = "macos"))]
use crate::candidate_guard::NativeQueueStartupPermit;
#[cfg(any(windows, target_os = "macos"))]
use crate::monitor::codex_thread_parser::{is_codex_app_thread_source, CodexThreadRoots};
#[cfg(any(windows, target_os = "macos"))]
use crate::remote::content::{CodexAppFormalReadError, MessagesPage};
#[cfg(any(windows, target_os = "macos"))]
use crate::session::{AgentType, ProcessForm, Session, SessionStatus, SessionsResponse};

// R5-0 探针模块 + 生产 D1 守门原语：只在 Windows debug 的候选/读者特性构建
// 与 lib 测试下编译。模块内部还保留了 R5-0 的用例（`cargo test --lib
// codex_native_queue_identity::windows_sqlite` 过滤）；生产读者只使用 pin/
// 伴随证明/命名代理 VFS 这几个原语（经 `bound::d1` 窄适配层）。
#[cfg(all(
    windows,
    debug_assertions,
    any(
        test,
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        feature = "windows-codex-native-core",
        feature = "windows-codex-ordinary-native-dev",
        feature = "codex-native-queue-core",
        feature = "codex-ordinary-native-dev"
    )
))]
mod windows_sqlite;

#[cfg(all(
    target_os = "macos",
    debug_assertions,
    any(
        test,
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "codex-native-queue-core",
        feature = "codex-ordinary-native-dev"
    )
))]
mod posix_sqlite;

// 隔离读者的绑定内核（七操作的子进程内实现）。模块门与
// `remote::codex_native_queue_reader` 完全一致。
#[cfg(all(
    any(windows, target_os = "macos"),
    debug_assertions,
    any(
        test,
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        feature = "windows-codex-native-core",
        feature = "windows-codex-ordinary-native-dev",
        feature = "codex-native-queue-core",
        feature = "codex-ordinary-native-dev"
    )
))]
mod bound;

/// 受控只读打开已存在的 SQLite 主库（普通形态契约探测用；与 bound 同守门约束，
/// 但不要求读者 `Expected`）。返 `(Connection, GuardProof)`：连接先关，再 drop proof。
#[cfg(all(
    windows,
    debug_assertions,
    any(
        test,
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        feature = "windows-codex-native-core",
        feature = "windows-codex-ordinary-native-dev",
        feature = "codex-native-queue-core",
        feature = "codex-ordinary-native-dev"
    )
))]
pub(crate) use windows_sqlite::open_readonly_guarded_existing;

#[cfg(all(
    target_os = "macos",
    debug_assertions,
    any(
        test,
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "codex-native-queue-core",
        feature = "codex-ordinary-native-dev"
    )
))]
pub(crate) use posix_sqlite::open_readonly_guarded_existing;

/// 读者宿主唯一可见的七操作入口（绑定内核）。
#[cfg(all(
    any(windows, target_os = "macos"),
    debug_assertions,
    any(
        test,
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        feature = "windows-codex-native-core",
        feature = "windows-codex-ordinary-native-dev",
        feature = "codex-native-queue-core",
        feature = "codex-ordinary-native-dev"
    )
))]
pub(super) use bound::{
    execute_reader_operation as execute_reader_operation_raw, ReaderClosePhase, ReaderDiagnostics,
    ReaderObserver, ReaderPoint, ReaderScope,
};

/// 读者宿主唯一可见的七操作入口（**带启动范围对位**的包装层）。
///
/// Task 1 · 步骤 3 补齐项：父端把启动 guard 认可的 A/roots 放进**本次私有环境
/// 白名单**，reader 必须在**首个文件打开前**核对请求的 A/roots 与该范围一致，
/// 不符即拒（错 A 在开库之前拒绝）。
///
/// 本包装层就是那个「首个文件打开前」的检查点：它在进入绑定内核（`bound`）之前
/// 完成对位，因此**零资料文件被打开**。检查不通过时按固定 typed 错误拒绝：
/// 启动范围缺失/残缺/非法（无已批准 A）→ `InvalidThread/request`；
/// 线程不符 → `InvalidThread/request`；根不符 → `InvalidRoots/roots`。
///
/// **fail-closed**：`SCOPE_ENV` 只证启动形态、不证明 A；启动范围必须由父端经本次
/// 私有环境白名单完整注入（批准线程 + 隔离资料根 + 原始 `.codex` 根）。范围缺席
/// 或任一字段残缺/非法时 `startup_scope_from_env()` 返回 `None`，这里直接拒绝，
/// **绝不**落入绑定内核，也绝不从请求帧反推授权。
///
/// 纪律：**裸 raw 测试帮助函数不得从故意破坏的帧反推许可**——启动范围只来自
/// 父端注入的本次私有环境白名单；测试夹具走既有测试缝（显式配置对应范围）。
#[cfg(all(
    any(windows, target_os = "macos"),
    debug_assertions,
    any(
        test,
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        feature = "windows-codex-native-core",
        feature = "windows-codex-ordinary-native-dev",
        feature = "codex-native-queue-core",
        feature = "codex-ordinary-native-dev"
    )
))]
pub(super) fn execute_reader_operation(
    scope: ReaderScope<'_>,
    args: &crate::remote::codex_native_queue_reader::protocol::ReaderArgs,
    observer: &mut dyn ReaderObserver,
    diagnostics: &mut ReaderDiagnostics,
) -> Result<
    crate::remote::codex_native_queue_reader::protocol::ReaderSuccess,
    crate::remote::codex_native_queue_reader::protocol::ReaderError,
> {
    use crate::remote::codex_native_queue_reader::protocol::{
        ReaderArgs, ReaderError, ReaderErrorCode, ReaderStage,
    };
    let Some(startup) = startup_scope_from_env() else {
        return Err(ReaderError::new(
            ReaderErrorCode::InvalidThread,
            ReaderStage::Request,
        ));
    };
    let roots = match args {
        ReaderArgs::ResolveApprovedA(roots) => &roots.roots,
        ReaderArgs::VerifyBoundA(expected) => &expected.roots,
        ReaderArgs::ReadMessagesA(args) => &args.expected.roots,
        ReaderArgs::ReadBusyA(expected) => &expected.roots,
        ReaderArgs::CaptureWatermarkA(expected) => &expected.roots,
        ReaderArgs::VerifyWatermarkA(args) => &args.expected.roots,
        ReaderArgs::ReadAppendEvidenceA(args) => &args.expected.roots,
    };
    crate::remote::codex_native_queue_reader::process::check_startup_scope(
        &startup,
        scope.thread_id,
        roots,
    )?;
    execute_reader_operation_raw(scope, args, observer, diagnostics)
}

/// 从本次子进程的私有环境白名单读取启动范围（缺席 = 未注入）。
#[cfg(all(
    any(windows, target_os = "macos"),
    debug_assertions,
    any(
        test,
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        feature = "windows-codex-native-core",
        feature = "windows-codex-ordinary-native-dev",
        feature = "codex-native-queue-core",
        feature = "codex-ordinary-native-dev"
    )
))]
fn startup_scope_from_env(
) -> Option<crate::remote::codex_native_queue_reader::process::StartupScope> {
    use crate::remote::codex_native_queue_reader::process::{
        StartupScope, APPROVED_CODEX_HOME_ENV, APPROVED_DATA_ROOT_ENV, APPROVED_THREAD_ENV,
    };
    let thread_id = std::env::var(APPROVED_THREAD_ENV).ok();
    let data_root = std::env::var(APPROVED_DATA_ROOT_ENV).ok();
    let codex_home = std::env::var(APPROVED_CODEX_HOME_ENV).ok();
    let from_env = match (thread_id, data_root, codex_home) {
        (Some(thread_id), Some(data_root), Some(codex_home)) => {
            StartupScope::new(&thread_id, &data_root, &codex_home)
        }
        _ => None,
    };
    #[cfg(test)]
    {
        // lib 单测在**本进程内**直接调包装层（没有子进程 env 白名单）：显式范围
        // 由夹具经 `install_test_startup_scope` 安装。生产读者子进程没有 cfg(test)，
        // 此分支不存在，env 缺席必然 fail-closed（不会从帧或全局状态反推授权）。
        if from_env.is_none() {
            return startup_scope();
        }
    }
    from_env
}

#[cfg(any(windows, target_os = "macos"))]
pub(crate) type FileId = (u64, u64);

#[cfg(any(windows, target_os = "macos"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NqLocatorError {
    DataRootNotIsolated,
    CodexHomeInvalid,
    ThreadInvalid,
    ThreadMissing,
    SourceUnproven,
    ReparseOrCrossRoot,
    Drifted,
}

#[cfg(any(windows, target_os = "macos"))]
impl NqLocatorError {
    pub(crate) fn reason_code(self) -> &'static str {
        match self {
            Self::DataRootNotIsolated => "nq_data_root_not_isolated",
            Self::CodexHomeInvalid => "nq_codex_home_override_forbidden",
            Self::ThreadInvalid => "nq_thread_not_approved",
            Self::ThreadMissing => "nq_thread_missing",
            Self::SourceUnproven => "nq_not_app_session",
            Self::ReparseOrCrossRoot => "nq_reparse_or_cross_root",
            Self::Drifted => "nq_host_generation_changed",
        }
    }

    pub(crate) fn into_formal_read_error(self) -> CodexAppFormalReadError {
        match self {
            Self::ThreadInvalid => CodexAppFormalReadError::SessionIdInvalid,
            Self::ThreadMissing => CodexAppFormalReadError::ThreadMissing,
            Self::DataRootNotIsolated
            | Self::CodexHomeInvalid
            | Self::SourceUnproven
            | Self::ReparseOrCrossRoot
            | Self::Drifted => CodexAppFormalReadError::SourceUnproven,
        }
    }
}

// ============================================================
// Task 1 父端 typed 端口（读者侧七操作）
// ============================================================

/// 父端读者调用的失败分类（对外只投影到既有 reason，不新增公开枚举）。
///
/// 设计 §6「拒绝投影」：底层 `ReaderClientError::ReaderRejected(code,stage)`、
/// 父端协议/预算/关闭错误都保留到决策边界；本类型只做**语义归类**，不抹掉
/// 内部 op/code/stage（`ReaderError` 原文保留在 [`NqReaderError::Rejected`]）。
#[cfg(any(windows, target_os = "macos"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NqReaderError {
    /// reader 返回了合法业务拒绝帧（保留精确 code/stage）。
    Rejected(crate::remote::codex_native_queue_reader::protocol::ReaderError),
    /// 传输/宿主/预算/协议/关闭失败（无证）。**不可证绝不洗成空闲或完整**。
    Transport(String),
    /// 父端还没建立 reader 的 `Expected`（尚未 Resolve 成功）。
    NotEstablished,
}

#[cfg(any(windows, target_os = "macos"))]
impl NqReaderError {
    /// 读者拒绝的语义分类 → 既有 `NqLocatorError`（对外 reason 由此派生）。
    ///
    /// 映射纪律（设计 §6）：
    /// - 来源/边车未证 → `SourceUnproven`（`nq_not_app_session`）；
    /// - 绑定漂移/错配 → `Drifted`（`nq_host_generation_changed`）；
    /// - 跨根/重解析 → `ReparseOrCrossRoot`（`nq_reparse_or_cross_root`）；
    /// - 错 A（请求线程与已批准 A 不符）→ `ThreadInvalid`（`nq_thread_not_approved`）；
    /// - 可信缺行/不可读 → `ThreadMissing`（`nq_thread_missing`）。
    pub(crate) fn locator_error(&self) -> NqLocatorError {
        use crate::remote::codex_native_queue_reader::protocol::{ReaderErrorCode, ReaderStage};
        match self {
            Self::NotEstablished => NqLocatorError::ThreadMissing,
            Self::Transport(_) => NqLocatorError::ThreadMissing,
            Self::Rejected(error) => match error.code {
                ReaderErrorCode::SourceUnproven | ReaderErrorCode::SidecarUnproven => {
                    NqLocatorError::SourceUnproven
                }
                ReaderErrorCode::BindingMismatch => NqLocatorError::Drifted,
                ReaderErrorCode::ReparseOrCrossRoot => NqLocatorError::ReparseOrCrossRoot,
                ReaderErrorCode::InvalidThread => NqLocatorError::ThreadInvalid,
                ReaderErrorCode::InvalidRoots => NqLocatorError::CodexHomeInvalid,
                // NotFound/ReadUnavailable/SqlBusy/StatusUnrecognized/SnapshotIncomplete/
                // LimitExceeded/其它 → 「未能读取定位证明」组：对外保守 `nq_thread_missing`，
                // 内部仍保留 code/stage（不据此认定文件已消失）。
                _ => match error.stage {
                    ReaderStage::Roots => NqLocatorError::CodexHomeInvalid,
                    _ => NqLocatorError::ThreadMissing,
                },
            },
        }
    }

    /// 正式历史读取的对外类型化错误（403 来源未证 / 404 记录缺失）。
    pub(crate) fn into_formal_read_error(&self) -> CodexAppFormalReadError {
        match self.locator_error() {
            NqLocatorError::ThreadInvalid => CodexAppFormalReadError::SessionIdInvalid,
            NqLocatorError::ThreadMissing => CodexAppFormalReadError::ThreadMissing,
            _ => CodexAppFormalReadError::SourceUnproven,
        }
    }
}

/// 读者忙闲的 **typed 三态**（设计 §4）。
///
/// 只有 [`NqBusy::Idle`] 可放行；`Busy` 与 `NoEvidence`/不可证都不放行，且
/// **不可证绝不洗成空闲**。
#[cfg(any(windows, target_os = "macos"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NqBusy {
    Busy,
    Idle,
    /// 两个已证库都确无业务行（合法缺席，**不是** idle）。
    NoEvidence,
}

#[cfg(any(windows, target_os = "macos"))]
impl NqBusy {
    /// 投影到既有 `thread_idle` 字段（语义：`Some(true)` 实为**正在运行**）。
    pub(crate) fn as_thread_idle(self) -> Option<bool> {
        match self {
            Self::Busy => Some(true),
            Self::Idle => Some(false),
            Self::NoEvidence => None,
        }
    }
}

#[cfg(any(windows, target_os = "macos"))]
#[derive(Debug, Clone)]
pub(crate) struct NativeQueueAppThreadLocator {
    pub data_root: PathBuf,
    pub codex_home: PathBuf,
    pub thread_id: String,
    pub state_db: PathBuf,
    pub history_db: PathBuf,
    pub rollout: Option<PathBuf>,
    pub state_id: FileId,
    pub history_id: Option<FileId>,
    pub rollout_id: Option<FileId>,
    pub source: String,
    pub originator: Option<String>,
    /// 首行 `session_meta.id`（绑定时与 `thread_id` 逐字相等）。
    pub session_meta_id: String,
    /// 首行 `payload.source`（缺失为 `None`；存在时必须是 App 白名单值）。
    pub session_meta_source: Option<String>,
}

#[cfg(any(windows, target_os = "macos"))]
#[derive(Debug, Clone)]
pub(crate) struct NativeQueueRuntime {
    pub locator: NativeQueueAppThreadLocator,
    pub test_only: bool,
}

#[cfg(any(windows, target_os = "macos"))]
static NQ_RUNTIME: OnceLock<NativeQueueRuntime> = OnceLock::new();

// 测试专属「实际打开过哪些文件」账本：定位器复核与正式读链的每次真实
// `File::open` 都记一笔，供反例证明从未打开替代资料源（不进入生产构建）。
#[cfg(all(windows, test))]
static OPENED_FILES: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

#[cfg(all(windows, test))]
pub(crate) fn reset_opened_files() {
    OPENED_FILES
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clear();
}

#[cfg(all(windows, test))]
pub(crate) fn opened_files() -> Vec<PathBuf> {
    OPENED_FILES
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
}

#[cfg(all(windows, test))]
pub(crate) fn note_opened_file(path: &Path) {
    OPENED_FILES
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .push(path.to_path_buf());
}

// P1-2 测试专属「正文 / SQLite 查询实际消费过哪些文件」账本，与 OPENED_FILES
// 分离：打开过文件不等于读过正文（`file_id_for_path` 只取句柄身份），本账本
// 精确证明替代文件「零正文读、零 SQLite 查询」——绑定读取入口在真正发起正文
// 查询或 SQLite 打开前调用 `note_content_queried_file`。
#[cfg(all(windows, test))]
static CONTENT_QUERIED_FILES: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

#[cfg(all(windows, test))]
pub(crate) fn reset_content_queried_files() {
    CONTENT_QUERIED_FILES
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clear();
}

#[cfg(all(windows, test))]
pub(crate) fn content_queried_files() -> Vec<PathBuf> {
    CONTENT_QUERIED_FILES
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
}

#[cfg(all(windows, test))]
pub(crate) fn note_content_queried_file(path: &Path) {
    CONTENT_QUERIED_FILES
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .push(path.to_path_buf());
}

/// 指定路径被正文/SQLite 查询消费的次数（按 Windows 路径文本归一后对位）。
#[cfg(all(windows, test))]
pub(crate) fn content_queried_count(path: &Path) -> usize {
    let expected = normalize_windows_path_text(&path.to_string_lossy());
    CONTENT_QUERIED_FILES
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .iter()
        .filter(|recorded| normalize_windows_path_text(&recorded.to_string_lossy()) == expected)
        .count()
}

// P1-2 确定性「校验后替换」测试停点（B0 空壳；B2 按 `verify_and_bind` 最终实现
// 调整位置并保持语义）：三个单次钩子分别在各文件身份核验完成后触发，供测试在
// 该窗口内同名替换 history / rollout，证明替代对象零正文读、零 SQLite 查询。
// `take()` 后执行，不残留（RAII Guard 在用例侧 Drop 清回 None）。
#[cfg(all(windows, test))]
static TEST_AFTER_STATE_VERIFIED_HOOK: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>> =
    std::sync::Mutex::new(None);

#[cfg(all(windows, test))]
static TEST_AFTER_HISTORY_PINNED_HOOK: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>> =
    std::sync::Mutex::new(None);

#[cfg(all(windows, test))]
static TEST_AFTER_ROLLOUT_VERIFIED_HOOK: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>> =
    std::sync::Mutex::new(None);

#[cfg(all(windows, test))]
pub(crate) fn install_test_after_state_verified_hook(hook: Option<Box<dyn FnOnce() + Send>>) {
    *TEST_AFTER_STATE_VERIFIED_HOOK
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = hook;
}

#[cfg(all(windows, test))]
fn run_test_after_state_verified_hook() {
    let hook = TEST_AFTER_STATE_VERIFIED_HOOK
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take();
    if let Some(hook) = hook {
        hook();
    }
}

#[cfg(all(windows, test))]
pub(crate) fn install_test_after_history_pinned_hook(hook: Option<Box<dyn FnOnce() + Send>>) {
    *TEST_AFTER_HISTORY_PINNED_HOOK
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = hook;
}

#[cfg(all(windows, test))]
fn run_test_after_history_pinned_hook() {
    let hook = TEST_AFTER_HISTORY_PINNED_HOOK
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take();
    if let Some(hook) = hook {
        hook();
    }
}

#[cfg(all(windows, test))]
pub(crate) fn install_test_after_rollout_verified_hook(hook: Option<Box<dyn FnOnce() + Send>>) {
    *TEST_AFTER_ROLLOUT_VERIFIED_HOOK
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = hook;
}

#[cfg(all(windows, test))]
fn run_test_after_rollout_verified_hook() {
    let hook = TEST_AFTER_ROLLOUT_VERIFIED_HOOK
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take();
    if let Some(hook) = hook {
        hook();
    }
}

// R5-0 为 P1-A（SQLite 惰性打开纳入对象证明）补的两枚确定性停点。
//
// - `after_sidecar_baseline`：伴随文件（`-wal`/`-shm`/`-journal`）的 pin 或
//   「明确缺席」基线建立之后、`open_readonly_with_timeout` 之前。A1/A2 用它证明
//   「基线 → 真实 open」之间没有任何未受控窗口。调用点由 R5-2 在 `BoundSqliteConn::open`
//   的基线代码之后落位（与既有 `run_test_after_history_pinned_hook` 同点）。
// - `after_sqlite_open_before_first_read`：连接建立之后、任何 schema/pager 读取之前。
//   已实证 `sqlite3_open_v2` 是惰性的（R5-0 p4：open 阶段零 WAL `xOpen`），因此该停点
//   确定早于 pager 的 `xAccess(WAL)`/`xOpen(WAL)`/`xShmMap`。
#[cfg(all(windows, test))]
static TEST_AFTER_SIDECAR_BASELINE_HOOK: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>> =
    std::sync::Mutex::new(None);

#[cfg(all(windows, test))]
static TEST_AFTER_SQLITE_OPEN_HOOK: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>> =
    std::sync::Mutex::new(None);

#[cfg(all(windows, test))]
#[allow(dead_code)] // R5-1/A1 安装，R5-2 才落生产调用点。
pub(crate) fn install_test_after_sidecar_baseline_hook(hook: Option<Box<dyn FnOnce() + Send>>) {
    *TEST_AFTER_SIDECAR_BASELINE_HOOK
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = hook;
}

#[cfg(all(windows, test))]
#[allow(dead_code)] // R5-2 在伴随文件基线之后调用。
fn run_test_after_sidecar_baseline_hook() {
    let hook = TEST_AFTER_SIDECAR_BASELINE_HOOK
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take();
    if let Some(hook) = hook {
        hook();
    }
}

#[cfg(all(windows, test))]
#[allow(dead_code)] // R5-1/A1 安装（本批只落执行点）。
pub(crate) fn install_test_after_sqlite_open_hook(hook: Option<Box<dyn FnOnce() + Send>>) {
    *TEST_AFTER_SQLITE_OPEN_HOOK
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = hook;
}

#[cfg(all(windows, test))]
fn run_test_after_sqlite_open_hook() {
    let hook = TEST_AFTER_SQLITE_OPEN_HOOK
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take();
    if let Some(hook) = hook {
        hook();
    }
}

// 测试运行态必须是进程级而非线程级：生产会话读取/宿主探测会在
// `spawn_blocking` 与多 worker 上调用 `established()`，线程局部缝会让
// 同一请求在不同线程上看到「候选未启用」，测试覆盖不到真实链。
// 所有相关夹具共用 `CANDIDATE_ENV_LOCK` 串行，故不存在跨用例竞争。
#[cfg(all(any(windows, target_os = "macos"), test))]
static TEST_NQ_RUNTIME: std::sync::Mutex<Option<NativeQueueRuntime>> = std::sync::Mutex::new(None);

/// 已建立的读者 `Expected` 描述（Task 1 父端 typed 端口的唯一入参来源）。
///
/// 与运行态**分开存放**有两个原因：
/// 1. 父端定位器结构体保持既有字段集合（不新增字段），既有夹具的结构体字面量
///    继续可用（不逼测试者改夹具）；
/// 2. `Expected` 是**读者侧**的定位描述（路径 + FileId + 来源 + 首行对位），
///    与父端自己的 `state_db`/`history_db`/`rollout` 描述是**两份事实**：
///    父端那份用于展示/会话源，读者那份用于每次新进程的重新绑定。
///
/// 只在 `resolve_via_reader` 成功后写入；**只读不写**（每次调用都重新绑定）。
#[cfg(all(
    any(windows, target_os = "macos"),
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        feature = "windows-codex-native-core",
        feature = "windows-codex-ordinary-native-dev",
        feature = "codex-native-queue-core",
        feature = "codex-ordinary-native-dev",
        test
    )
))]
static READER_EXPECTED: std::sync::OnceLock<
    std::sync::Mutex<Option<crate::remote::codex_native_queue_reader::protocol::Expected>>,
> = std::sync::OnceLock::new();

/// 测试构建专用的 `Expected` 覆盖（供夹具注入脚本读者结果）。
#[cfg(all(
    any(windows, target_os = "macos"),
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        feature = "windows-codex-native-core",
        feature = "windows-codex-ordinary-native-dev",
        feature = "codex-native-queue-core",
        feature = "codex-ordinary-native-dev",
        test
    )
))]
static TEST_READER_EXPECTED: std::sync::Mutex<
    Option<crate::remote::codex_native_queue_reader::protocol::Expected>,
> = std::sync::Mutex::new(None);

/// 父端本次启动认可的范围（A + 隔离资料根 + 原始 `.codex` 根）。
///
/// 由启动接线（`lib.rs`）在**启动 guard 认可之后**登记；每次读者调用都把它
/// 放进本次子进程的私有环境白名单，reader 在首个文件打开前对位。
///
/// 纪律：这三个值**只**来自启动 guard 认可的启动范围；父端**不得**从 HTTP /
/// SQLite 记录 / argv 用户参数 / PATH 取得。
#[cfg(all(
    any(windows, target_os = "macos"),
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        feature = "windows-codex-native-core",
        feature = "windows-codex-ordinary-native-dev",
        feature = "codex-native-queue-core",
        feature = "codex-ordinary-native-dev",
        test
    )
))]
static STARTUP_SCOPE: std::sync::OnceLock<
    std::sync::Mutex<Option<crate::remote::codex_native_queue_reader::process::StartupScope>>,
> = std::sync::OnceLock::new();

#[cfg(all(
    any(windows, target_os = "macos"),
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        feature = "windows-codex-native-core",
        feature = "windows-codex-ordinary-native-dev",
        feature = "codex-native-queue-core",
        feature = "codex-ordinary-native-dev",
        test
    )
))]
fn startup_scope_slot() -> &'static std::sync::Mutex<
    Option<crate::remote::codex_native_queue_reader::process::StartupScope>,
> {
    STARTUP_SCOPE.get_or_init(|| std::sync::Mutex::new(None))
}

/// 由启动 guard 认可的**原始路径**构造本次启动范围（严格无损 UTF-8）。
///
/// R6 §3 要求路径无损 UTF-8：`to_string_lossy` 会把非 UTF-8 单元替换成 U+FFFD，
/// 使原本不允许的路径通过词法校验，还可能与（同样 lossy 的）请求根对位成功。
/// 这里对 `OsStr` 做严格 `to_str()`，任一路径不可无损表示就直接拒绝（fail-closed），
/// 绝不用替换字符造出一个「看起来合法」的授权范围。
#[cfg(all(
    any(windows, target_os = "macos"),
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        feature = "windows-codex-native-core",
        feature = "windows-codex-ordinary-native-dev",
        feature = "codex-native-queue-core",
        feature = "codex-ordinary-native-dev",
        test
    )
))]
pub(crate) fn startup_scope_for_approved_paths(
    thread_id: &str,
    data_root: &std::path::Path,
    codex_home: &std::path::Path,
) -> Result<crate::remote::codex_native_queue_reader::process::StartupScope, NqLocatorError> {
    use crate::remote::codex_native_queue_reader::{
        process::StartupScope, protocol::is_lower_uuid,
    };
    if !is_lower_uuid(thread_id) {
        return Err(NqLocatorError::ThreadInvalid);
    }
    let data_root_text = data_root
        .to_str()
        .ok_or(NqLocatorError::DataRootNotIsolated)?;
    let codex_home_text = codex_home
        .to_str()
        .ok_or(NqLocatorError::CodexHomeInvalid)?;
    StartupScope::new(thread_id, data_root_text, codex_home_text)
        .ok_or(NqLocatorError::CodexHomeInvalid)
}

/// 登记本次启动认可的范围（启动接线调用一次）。
#[cfg(all(
    any(windows, target_os = "macos"),
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        feature = "windows-codex-native-core",
        feature = "windows-codex-ordinary-native-dev",
        feature = "codex-native-queue-core",
        feature = "codex-ordinary-native-dev",
        test
    )
))]
pub(crate) fn set_startup_scope(
    scope: crate::remote::codex_native_queue_reader::process::StartupScope,
) {
    *startup_scope_slot()
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = Some(scope);
}

/// 已登记的启动认可范围（缺席 = 未登记）。
#[cfg(all(
    any(windows, target_os = "macos"),
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        feature = "windows-codex-native-core",
        feature = "windows-codex-ordinary-native-dev",
        feature = "codex-native-queue-core",
        feature = "codex-ordinary-native-dev",
        test
    )
))]
fn startup_scope() -> Option<crate::remote::codex_native_queue_reader::process::StartupScope> {
    startup_scope_slot()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
}

/// 测试夹具：注入/清空启动认可范围。
#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        feature = "windows-codex-native-core",
        feature = "windows-codex-ordinary-native-dev",
        test
    )
))]
pub(crate) fn install_test_startup_scope(
    scope: Option<crate::remote::codex_native_queue_reader::process::StartupScope>,
) {
    *startup_scope_slot()
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = scope;
}

#[cfg(all(
    any(windows, target_os = "macos"),
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        feature = "windows-codex-native-core",
        feature = "windows-codex-ordinary-native-dev",
        feature = "codex-native-queue-core",
        feature = "codex-ordinary-native-dev",
        test
    )
))]
fn reader_expected_slot(
) -> &'static std::sync::Mutex<Option<crate::remote::codex_native_queue_reader::protocol::Expected>>
{
    READER_EXPECTED.get_or_init(|| std::sync::Mutex::new(None))
}

/// 记录已建立的读者 `Expected`（只在 `resolve_via_reader` 成功后调用一次）。
#[cfg(all(
    any(windows, target_os = "macos"),
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        feature = "windows-codex-native-core",
        feature = "windows-codex-ordinary-native-dev",
        feature = "codex-native-queue-core",
        feature = "codex-ordinary-native-dev",
        test
    )
))]
pub(crate) fn set_reader_expected(
    expected: crate::remote::codex_native_queue_reader::protocol::Expected,
) {
    *reader_expected_slot()
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = Some(expected);
}

/// 读取已建立的读者 `Expected`（非 Resolve 操作的唯一入参来源）。
#[cfg(all(
    any(windows, target_os = "macos"),
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        feature = "windows-codex-native-core",
        feature = "windows-codex-ordinary-native-dev",
        feature = "codex-native-queue-core",
        feature = "codex-ordinary-native-dev",
        test
    )
))]
fn reader_expected() -> Option<crate::remote::codex_native_queue_reader::protocol::Expected> {
    #[cfg(test)]
    if let Some(expected) = TEST_READER_EXPECTED
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
    {
        return Some(expected);
    }
    reader_expected_slot()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
}

/// 测试夹具：注入/清空读者 `Expected`。
#[cfg(all(
    windows,
    debug_assertions,
    any(
        feature = "native-queue-phase1-candidate",
        feature = "native-queue-reader-tests",
        feature = "native-queue-e2e",
        feature = "windows-codex-dev-scope",
        feature = "windows-codex-native-core",
        feature = "windows-codex-ordinary-native-dev",
        test
    )
))]
pub(crate) fn install_test_reader_expected(
    expected: Option<crate::remote::codex_native_queue_reader::protocol::Expected>,
) {
    *TEST_READER_EXPECTED
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = expected;
}

/// 测试：普通夹具的忙闲三态（`ReadBusyA` 的真实返回来源）。
///
/// 放在本模块是为了让 `admission_tests`（集成夹具）与
/// `server::ordinary_dev_native_send_tests`（HTTP 整链）都能访问，避免跨私有模块。
#[cfg(all(windows, test))]
static ORDINARY_FIXTURE_BUSY: std::sync::Mutex<Option<NqBusy>> = std::sync::Mutex::new(None);

#[cfg(all(windows, test))]
pub(crate) fn install_ordinary_fixture_busy(busy: NqBusy) {
    *ORDINARY_FIXTURE_BUSY
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = Some(busy);
}

#[cfg(all(windows, test))]
pub(crate) fn reset_ordinary_fixture_busy() {
    *ORDINARY_FIXTURE_BUSY
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = None;
}

#[cfg(all(windows, test))]
pub(crate) fn ordinary_fixture_busy() -> NqBusy {
    ORDINARY_FIXTURE_BUSY
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .unwrap_or(NqBusy::Idle)
}

/// 测试断言用：全局读者 `Expected` 槽是否为空（普通按动作绑定必须保持为空）。
#[cfg(all(windows, test))]
/// 测试断言用：全局**启动范围**槽是否为空（普通按动作绑定必须保持为空）。
#[cfg(all(windows, test))]
pub(crate) fn startup_scope_slot_is_empty_for_test() -> bool {
    startup_scope().is_none()
}

/// 测试断言用：M1 运行态是否缺席（普通按动作绑定不得建立全局单例）。
#[cfg(all(windows, test))]
pub(crate) fn m1_runtime_absent_for_test() -> bool {
    established().is_none()
}

pub(crate) fn reader_expected_slot_is_empty_for_test() -> bool {
    TEST_READER_EXPECTED
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .is_none()
        && reader_expected_slot()
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_none()
}

/// 一次性建立原生队列运行态；普通 debug / 错 identifier / 无守卫许可一律拒绝。
#[cfg(windows)]
pub(crate) fn establish(
    _permit: NativeQueueStartupPermit,
    runtime: NativeQueueRuntime,
) -> Result<(), &'static str> {
    NQ_RUNTIME
        .set(runtime)
        .map_err(|_| "native_queue_runtime_already_established")
}

#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn established() -> Option<NativeQueueRuntime> {
    #[cfg(test)]
    if let Some(rt) = TEST_NQ_RUNTIME
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
    {
        return Some(rt);
    }
    NQ_RUNTIME.get().cloned()
}

#[cfg(all(windows, test))]
pub(crate) fn install_test_native_queue_runtime(runtime: Option<NativeQueueRuntime>) {
    *TEST_NQ_RUNTIME
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = runtime;
}

/// 单次开句柄并**钉住**绑定对象；身份 / 最终路径 / 根归属全部由同一句柄证明。
///
/// 固定顺序：
/// 1. 原始路径逐祖先 `reject_reparse_components`（防父目录 junction/symlink）；
/// 2. 单次 `OpenOptions` 打开：`FILE_FLAG_OPEN_REPARSE_POINT` +
///    `FILE_SHARE_READ | FILE_SHARE_WRITE`（**不含 `FILE_SHARE_DELETE`**），
///    句柄存活期间 Windows 对 `DeleteFile`/rename 直接返回共享冲突，
///    同时完全允许 Codex App / SQLite 正常读写；
/// 3. 同句柄 `GetFileInformationByHandle`：拒绝 reparse / 目录 / 零身份，
///    预期 `FileId` 不符立即 `Drifted`；
/// 4. 同句柄 `GetFinalPathNameByHandleW`：最终规范路径必须位于 canonical root
///    之下，且与预期路径一致。
///
/// 任一失败（尤其 `Drifted`）都发生在**零正文读取、零 SQLite 打开**之前：
/// 替代对象不可能被消费。
#[cfg(target_os = "macos")]
fn open_pinned_file(
    root: &Path,
    path: &Path,
    expected_path: Option<&Path>,
    expected_id: Option<FileId>,
) -> Result<(std::fs::File, FileId, PathBuf), NqLocatorError> {
    let pinned =
        posix_sqlite::pin_existing(path).map_err(|_| NqLocatorError::ReparseOrCrossRoot)?;
    if let Some(exp_id) = expected_id {
        if pinned.file_id != exp_id {
            return Err(NqLocatorError::Drifted);
        }
    }
    let root_norm = normalize_windows_path_text(&root.to_string_lossy());
    let final_norm = normalize_windows_path_text(&pinned.final_path.to_string_lossy());
    let root_prefix = if root_norm.ends_with('/') {
        root_norm.clone()
    } else {
        format!("{root_norm}/")
    };
    if final_norm != root_norm && !final_norm.starts_with(&root_prefix) {
        return Err(NqLocatorError::ReparseOrCrossRoot);
    }
    if let Some(exp_path) = expected_path {
        if normalize_windows_path_text(&pinned.final_path.to_string_lossy())
            != normalize_windows_path_text(&exp_path.to_string_lossy())
        {
            return Err(NqLocatorError::Drifted);
        }
    }
    Ok((pinned.handle, pinned.file_id, pinned.final_path))
}

#[cfg(windows)]
fn open_pinned_file(
    root: &Path,
    path: &Path,
    expected_path: Option<&Path>,
    expected_id: Option<FileId>,
) -> Result<(std::fs::File, FileId, PathBuf), NqLocatorError> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
        FILE_SHARE_WRITE,
    };

    // 1. 原始路径逐祖先查重解析点（防父目录 junction/symlink 静默换树）。
    reject_reparse_components(path)?;
    // 2. 单次打开并钉住对象（关键：显式不含 FILE_SHARE_DELETE）。
    #[cfg(all(windows, test))]
    note_opened_file(path);
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
        .open(path)
        .map_err(|_| NqLocatorError::ThreadMissing)?;
    // 3. 同一句柄取身份：拒绝 reparse / 目录 / 零身份；预期身份不符立即漂移。
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
        .map_err(|_| NqLocatorError::ThreadMissing)?;
    if info.dwFileAttributes & (FILE_ATTRIBUTE_REPARSE_POINT.0 | FILE_ATTRIBUTE_DIRECTORY.0) != 0 {
        return Err(NqLocatorError::ReparseOrCrossRoot);
    }
    let index = ((info.nFileIndexHigh as u64) << 32) | (info.nFileIndexLow as u64);
    let actual_id = (info.dwVolumeSerialNumber as u64, index);
    if actual_id.0 == 0 || actual_id.1 == 0 {
        return Err(NqLocatorError::ThreadMissing);
    }
    if let Some(expected) = expected_id {
        if actual_id != expected {
            return Err(NqLocatorError::Drifted);
        }
    }
    // 4. 同一句柄取最终规范路径：必须落在 canonical root 之下且与预期路径一致。
    let final_path = final_path_by_handle(&file)?;
    let canon_root = std::fs::canonicalize(root).map_err(|_| NqLocatorError::CodexHomeInvalid)?;
    let canon_final =
        std::fs::canonicalize(&final_path).map_err(|_| NqLocatorError::ThreadMissing)?;
    if !canon_final.starts_with(&canon_root) {
        return Err(NqLocatorError::ReparseOrCrossRoot);
    }
    if let Some(expected_path) = expected_path {
        if normalize_windows_path_text(&canon_final.to_string_lossy())
            != normalize_windows_path_text(&expected_path.to_string_lossy())
        {
            return Err(NqLocatorError::Drifted);
        }
    }
    #[cfg(all(windows, test))]
    note_opened_file(&canon_final);
    Ok((file, actual_id, canon_final))
}

/// 从已开句柄取最终规范路径（`FILE_NAME_NORMALIZED`，DOS 卷路径）。
#[cfg(windows)]
fn final_path_by_handle(file: &std::fs::File) -> Result<PathBuf, NqLocatorError> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{GetFinalPathNameByHandleW, FILE_NAME_NORMALIZED};

    let mut buffer = vec![0u16; 32_768];
    let len = unsafe {
        GetFinalPathNameByHandleW(
            HANDLE(file.as_raw_handle()),
            &mut buffer,
            FILE_NAME_NORMALIZED,
        )
    };
    if len == 0 || len as usize >= buffer.len() {
        return Err(NqLocatorError::ThreadMissing);
    }
    Ok(PathBuf::from(String::from_utf16_lossy(
        &buffer[..len as usize],
    )))
}

/// 已钉住主 DB 的只读 SQLite 连接。
///
/// 字段顺序是安全契约：Rust 按声明顺序自上而下 drop，因此 `conn` 必须先于
/// `_pin` 关闭——确保 SQLite 释放前文件一直持有无 `FILE_SHARE_DELETE` 的钉句柄。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) struct BoundSqliteConn {
    conn: rusqlite::Connection,
    id: FileId,
    _pin: std::fs::File,
    path: PathBuf,
}

#[cfg(any(windows, target_os = "macos"))]
impl BoundSqliteConn {
    /// 先钉主 DB（校验 `FileId` / 最终路径 / 无重解析点），拒绝 `-wal`/`-shm`
    /// 重解析点，再在 `_pin` 持续存活期间只读打开 SQLite。
    fn open(
        root: &Path,
        path: &Path,
        expected_path: Option<&Path>,
        expected_id: Option<FileId>,
        _kind: BoundDbKind,
    ) -> Result<Self, NqLocatorError> {
        let (pin, id, final_path) = open_pinned_file(root, path, expected_path, expected_id)?;
        // 伴随文件必须是普通文件：存在且为重解析点 → 拒绝。
        for suffix in ["-wal", "-shm"] {
            let mut companion = final_path.as_os_str().to_os_string();
            companion.push(suffix);
            if path_is_reparse_point(Path::new(&companion)) {
                return Err(NqLocatorError::ReparseOrCrossRoot);
            }
        }
        // P1-2 测试停点：history `_pin` 已生效、SQLite 打开之前的确定性窗口
        // （证明操作系统拒绝替换钉句柄）。
        #[cfg(all(windows, test))]
        if _kind == BoundDbKind::History {
            run_test_after_history_pinned_hook();
        }
        #[cfg(all(windows, test))]
        note_content_queried_file(&final_path);
        let conn = crate::monitor::sqlite::open_readonly_with_timeout(&final_path)
            .ok_or(NqLocatorError::ThreadMissing)?;
        // R5 测试停点：连接已建立、尚未发生任何 pager 读取。SQLite 的打开是惰性的
        // （R5-0 实证），`-wal`/`-shm` 的真正 `xOpen`/`xShmMap` 发生在此后的首个
        // schema 读；A1/A2 在这里放「连接已开但首个 pager 读取前」的替换/晚到。
        #[cfg(all(windows, test))]
        run_test_after_sqlite_open_hook();
        Ok(Self {
            conn,
            id,
            _pin: pin,
            path: final_path,
        })
    }

    pub(crate) fn conn(&self) -> &rusqlite::Connection {
        &self.conn
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(any(windows, target_os = "macos"))]
#[derive(Clone, Copy, PartialEq, Eq)]
enum BoundDbKind {
    State,
    History,
}

/// 已验证并**钉住**的 rollout 句柄：首行 / 完整快照 / 追加段都从该句柄读取，
/// 绝不再按路径重开。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) struct BoundRolloutFile {
    pub(crate) file: std::fs::File,
    pub(crate) file_id: FileId,
    pub(crate) path: PathBuf,
}

#[cfg(any(windows, target_os = "macos"))]
impl BoundRolloutFile {
    fn open(
        root: &Path,
        path: &Path,
        expected_path: Option<&Path>,
        expected_id: Option<FileId>,
    ) -> Result<Self, NqLocatorError> {
        let (file, file_id, path) = open_pinned_file(root, path, expected_path, expected_id)?;
        Ok(Self {
            file,
            file_id,
            path,
        })
    }
}

/// 一次性验证并绑定全部消费对象：state/history 为「钉句柄 + 只读连接」，
/// rollout 为已验句柄。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) struct VerifiedBoundLocator {
    pub(crate) state: BoundSqliteConn,
    pub(crate) history: Option<BoundSqliteConn>,
    pub(crate) rollout: Option<BoundRolloutFile>,
}

#[cfg(all(test, windows))]
static VERIFY_UNCHANGED_CALLS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
#[cfg(all(test, windows))]
static BOUND_VERIFIED_LOCATOR_CALLS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(all(test, windows))]
pub(crate) fn reset_parent_locator_call_counters() {
    use std::sync::atomic::Ordering;
    VERIFY_UNCHANGED_CALLS.store(0, Ordering::SeqCst);
    BOUND_VERIFIED_LOCATOR_CALLS.store(0, Ordering::SeqCst);
}

#[cfg(all(test, windows))]
pub(crate) fn parent_locator_call_counts() -> (usize, usize) {
    use std::sync::atomic::Ordering;
    (
        VERIFY_UNCHANGED_CALLS.load(Ordering::SeqCst),
        BOUND_VERIFIED_LOCATOR_CALLS.load(Ordering::SeqCst),
    )
}

/// 复用已建立的运行态定位器完成 `verify_and_bind`（线程不符/未绑定一律 `None`）。
#[cfg(windows)]
pub(crate) fn bound_verified_locator(thread_id: &str) -> Option<VerifiedBoundLocator> {
    #[cfg(all(test, windows))]
    BOUND_VERIFIED_LOCATOR_CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let runtime = established()?;
    if runtime.locator.thread_id != thread_id {
        return None;
    }
    runtime.locator.verify_and_bind().ok()
}

/// 在**解析别名之前**检查原始路径及其每一级父组件。
///
/// `canonicalize` 会静默穿过同卷 junction / 符号链接；若只在规范路径上查重解析点，
/// 就看不到原始路径里的别名。本函数逐祖先对原始路径调用 `GetFileAttributesW`，
/// 任一带 `FILE_ATTRIBUTE_REPARSE_POINT` 即 fail-closed。
#[cfg(windows)]
fn reject_reparse_components(original: &Path) -> Result<(), NqLocatorError> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{
        GetFileAttributesW, FILE_ATTRIBUTE_REPARSE_POINT, INVALID_FILE_ATTRIBUTES,
    };

    for ancestor in original.ancestors() {
        if ancestor.as_os_str().is_empty() {
            continue;
        }
        let wide: Vec<u16> = ancestor
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let attrs = unsafe { GetFileAttributesW(PCWSTR(wide.as_ptr())) };
        if attrs != INVALID_FILE_ATTRIBUTES && (attrs & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
            return Err(NqLocatorError::ReparseOrCrossRoot);
        }
    }
    Ok(())
}

/// Windows 路径文本归一：统一分隔符、剥 verbatim 前缀、忽略大小写与尾分隔符。
///
/// 只用于**比较**索引指针与绑定路径，不做任何文件系统访问——打开候选对象前
/// 必须先用它判定指针是否仍是启动时绑定的那一条。
#[cfg(target_os = "macos")]
fn reject_reparse_components(original: &Path) -> Result<(), NqLocatorError> {
    posix_sqlite::reject_symlink_components(original)
        .map_err(|_| NqLocatorError::ReparseOrCrossRoot)
}

#[cfg(windows)]
fn normalize_windows_path_text(value: &str) -> String {
    let mut text = value.trim().replace('/', "\\");
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        // `\\?\UNC\...` 不剥前缀（无法与 `\\server\share` 安全对位，fail-closed）。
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

#[cfg(target_os = "macos")]
fn normalize_windows_path_text(value: &str) -> String {
    crate::remote::codex_native_queue_reader::process::normalize_scope_path_text(value)
}

/// 索引 `rollout_path` 原始串是否仍指向启动时绑定的 rollout（纯文本比较）。
#[cfg(any(windows, target_os = "macos"))]
fn same_bound_path_text(raw: &str, bound: &Path) -> bool {
    let raw = raw.trim();
    if raw.is_empty() {
        return false;
    }
    normalize_windows_path_text(raw) == normalize_windows_path_text(&bound.to_string_lossy())
}

/// 路径是否已在磁盘上出现（纯属性查询，不打开/不读内容）。
#[cfg(target_os = "macos")]
fn path_present(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

#[cfg(target_os = "macos")]
fn path_is_reparse_point(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|meta| meta.file_type().is_symlink())
        .unwrap_or(false)
}

#[cfg(windows)]
fn path_present(path: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{GetFileAttributesW, INVALID_FILE_ATTRIBUTES};

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe { GetFileAttributesW(PCWSTR(wide.as_ptr())) != INVALID_FILE_ATTRIBUTES }
}

/// 路径本身是否为重解析点（只查该组件，不牵连同义父目录）。
#[cfg(windows)]
fn path_is_reparse_point(path: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{
        GetFileAttributesW, FILE_ATTRIBUTE_REPARSE_POINT, INVALID_FILE_ATTRIBUTES,
    };

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let attrs = unsafe { GetFileAttributesW(PCWSTR(wide.as_ptr())) };
    attrs != INVALID_FILE_ATTRIBUTES && (attrs & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0
}

#[cfg(any(windows, target_os = "macos"))]
impl NativeQueueAppThreadLocator {
    /// 解析并证明批准线程 A 的完整身份（资料根 + `.codex` 根 + 索引 + rollout 首行 + 句柄身份）。
    pub(crate) fn resolve(thread_id: &str) -> Result<Self, NqLocatorError> {
        let data_root = super::codex_native_queue::candidate_data_root_isolated()
            .map_err(|_| NqLocatorError::DataRootNotIsolated)?;
        if super::codex_native_queue::codex_home_override_refusal().is_some() {
            return Err(NqLocatorError::CodexHomeInvalid);
        }
        let home = dirs::home_dir().ok_or(NqLocatorError::CodexHomeInvalid)?;
        // canonicalize 之前核验原始 `.codex` 组件：`~/.codex` 本身是 junction/
        // 符号链接时拒绝，绝不静默跟随到另一棵目录再绑定身份。只查该组件，
        // 不因用户主目录上级存在同义路径而误拒。
        let raw_codex_home = home.join(".codex");
        if path_is_reparse_point(&raw_codex_home) {
            return Err(NqLocatorError::ReparseOrCrossRoot);
        }
        let codex_home =
            std::fs::canonicalize(&raw_codex_home).map_err(|_| NqLocatorError::CodexHomeInvalid)?;
        Self::resolve_with_roots(data_root, codex_home, thread_id)
    }

    /// 使用显式资料根与 `.codex` 根解析并证明原线程身份（供生产与测试共用）。
    pub(crate) fn resolve_with_roots(
        data_root: PathBuf,
        codex_home: PathBuf,
        thread_id: &str,
    ) -> Result<Self, NqLocatorError> {
        if thread_id.trim().is_empty()
            || thread_id.contains(['/', '\\', '\0'])
            || thread_id.contains("..")
        {
            return Err(NqLocatorError::ThreadInvalid);
        }
        let roots = CodexThreadRoots::from_codex_root(&codex_home);
        // state / history 从打开到取身份、最终路径全部由同一钉句柄证明；
        // 启动绑定即无「校验句柄已关闭 → 按路径另开」缝隙。
        let state =
            BoundSqliteConn::open(&codex_home, &roots.state_db, None, None, BoundDbKind::State)?;
        let state_db = state.path().to_path_buf();
        let state_id = state.id;
        let row = state
            .conn()
            .query_row(
                "SELECT source, archived, rollout_path FROM threads WHERE id = ?1",
                [thread_id],
                |r| {
                    Ok((
                        r.get::<_, Option<String>>(0)?,
                        r.get::<_, Option<i64>>(1)?,
                        r.get::<_, Option<String>>(2)?,
                    ))
                },
            )
            .map_err(|_| NqLocatorError::ThreadMissing)?;

        let source = row.0.unwrap_or_default();
        if row.1 != Some(0) || !is_codex_app_thread_source(&source) {
            return Err(NqLocatorError::SourceUnproven);
        }
        // P1-2 测试停点：state 索引核验完成、history/rollout 打开之前的确定性窗口。
        #[cfg(all(windows, test))]
        run_test_after_state_verified_hook();
        // 绑定规范后的 history 路径本身（而不是下次按 home 重选的最新版）。
        let history = if roots.history_db.exists() {
            Some(BoundSqliteConn::open(
                &codex_home,
                &roots.history_db,
                None,
                None,
                BoundDbKind::History,
            )?)
        } else {
            None
        };
        let (history_db, history_id) = match &history {
            Some(bound) => (bound.path().to_path_buf(), Some(bound.id)),
            None => (roots.history_db.clone(), None),
        };

        let rollout_raw = row.2.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let (rollout, rollout_id, originator, session_meta_id, session_meta_source) =
            if let Some(raw_path) = rollout_raw {
                // 顺序：原始路径逐组件查重解析点 → 单句柄身份/最终路径核验 →
                // 首行从**同一句柄**读取。任何别名/跨根/替代对象在首行前被拒绝。
                let p = PathBuf::from(raw_path);
                let mut bound = BoundRolloutFile::open(&codex_home, &p, None, None)?;
                // P1-2 测试停点：rollout 句柄身份核验完成、读首行之前的确定性窗口。
                #[cfg(all(windows, test))]
                run_test_after_rollout_verified_hook();
                #[cfg(all(windows, test))]
                note_content_queried_file(&bound.path);
                let meta = super::content::verify_codex_app_rollout_identity_from_file(
                    &mut bound.file,
                    thread_id,
                )
                .map_err(|e| match e {
                    CodexAppFormalReadError::SourceUnproven => NqLocatorError::SourceUnproven,
                    _ => NqLocatorError::ThreadMissing,
                })?;
                if meta.session_meta_id != thread_id {
                    return Err(NqLocatorError::SourceUnproven);
                }
                (
                    Some(bound.path),
                    Some(bound.file_id),
                    Some(meta.originator.clone()),
                    meta.session_meta_id,
                    meta.source,
                )
            } else {
                (None, None, None, String::new(), None)
            };

        Ok(Self {
            data_root,
            codex_home,
            thread_id: thread_id.to_string(),
            state_db,
            history_db,
            rollout,
            state_id,
            history_id,
            rollout_id,
            source,
            originator,
            session_meta_id,
            session_meta_source,
        })
    }

    /// 打开正文或 POST 写前复核：一次性验证并**绑定**全部消费对象。
    ///
    /// 固定顺序（每一步失败都在零正文读、零未验证查询之前）：
    /// 1. 钉住 state 主库并在同一连接上查 `threads`，校验 `archived` / `source`；
    /// 2. 按启动时 `history_id` 决定 history：绑定过必须仍是同一 `FileId`；
    ///    未绑定则同路径出现任何对象即漂移（绝不补用、绝不传路径）；
    /// 3. 索引 `rollout_path` 先纯文本对位（不符绝不打开替代对象），再钉句柄，
    ///    首行从**同一句柄**读取并逐字段对位。
    pub(crate) fn verify_and_bind(&self) -> Result<VerifiedBoundLocator, NqLocatorError> {
        // 1. state：钉主库（无 FILE_SHARE_DELETE）+ 只读查询连接。
        let state = BoundSqliteConn::open(
            &self.codex_home,
            &self.state_db,
            Some(&self.state_db),
            Some(self.state_id),
            BoundDbKind::State,
        )?;
        let row = state
            .conn()
            .query_row(
                "SELECT source, archived, rollout_path FROM threads WHERE id = ?1",
                [self.thread_id.as_str()],
                |r| {
                    Ok((
                        r.get::<_, Option<String>>(0)?,
                        r.get::<_, Option<i64>>(1)?,
                        r.get::<_, Option<String>>(2)?,
                    ))
                },
            )
            .map_err(|_| NqLocatorError::Drifted)?;
        let source = row.0.unwrap_or_default();
        if row.1 != Some(0) || !is_codex_app_thread_source(&source) || source != self.source {
            return Err(NqLocatorError::SourceUnproven);
        }
        // P1-2 测试停点：state 核验后、history/rollout 打开之前的确定性窗口。
        #[cfg(all(windows, test))]
        run_test_after_state_verified_hook();
        // 2. history 与 state/rollout 同等绑定：
        // * 启动时绑定过 → 现在必须仍是同一对象（消失/同名替换 = 身份不可证明）；
        // * 启动时未绑定 → 同一路径后来出现任何对象都不得补用。
        let history = match self.history_id {
            Some(expected_hid) => Some(BoundSqliteConn::open(
                &self.codex_home,
                &self.history_db,
                Some(&self.history_db),
                Some(expected_hid),
                BoundDbKind::History,
            )?),
            None => {
                if path_present(&self.history_db) {
                    return Err(NqLocatorError::Drifted);
                }
                None
            }
        };
        // 3. rollout：先纯文本对位索引指针，再钉句柄，首行从同一句柄读取。
        let rollout = match &self.rollout {
            Some(expected_rollout) => {
                let Some(expected_rid) = self.rollout_id else {
                    return Err(NqLocatorError::Drifted);
                };
                let raw = row
                    .2
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or(NqLocatorError::Drifted)?;
                // 打开被绑定对象之前先比较索引指针：指针已变 = 原绑定记录不再被
                // 索引引用，立即漂移；绝不打开替代对象取身份或首行（零句柄、零正文）。
                if !same_bound_path_text(raw, expected_rollout) {
                    return Err(NqLocatorError::Drifted);
                }
                let mut bound = BoundRolloutFile::open(
                    &self.codex_home,
                    expected_rollout,
                    Some(expected_rollout),
                    Some(expected_rid),
                )?;
                // P1-2 测试停点：rollout 句柄身份核验完成、读首行之前的确定性窗口。
                #[cfg(all(windows, test))]
                run_test_after_rollout_verified_hook();
                #[cfg(all(windows, test))]
                note_content_queried_file(expected_rollout);
                let meta = super::content::verify_codex_app_rollout_identity_from_file(
                    &mut bound.file,
                    &self.thread_id,
                )
                .map_err(|error| match error {
                    CodexAppFormalReadError::SourceUnproven => NqLocatorError::SourceUnproven,
                    _ => NqLocatorError::Drifted,
                })?;
                if meta.session_meta_id != self.session_meta_id
                    || meta.source != self.session_meta_source
                    || meta.originator != self.originator.as_deref().unwrap_or_default()
                {
                    return Err(NqLocatorError::SourceUnproven);
                }
                Some(bound)
            }
            None => None,
        };
        Ok(VerifiedBoundLocator {
            state,
            history,
            rollout,
        })
    }

    /// 打开正文或 POST 写前复核：只要求证明绑定仍成立（绑定对象随返回值析构）。
    pub(crate) fn verify_unchanged(&self) -> Result<(), NqLocatorError> {
        #[cfg(all(test, windows))]
        VERIFY_UNCHANGED_CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.verify_and_bind().map(|_| ())
    }

    /// A 专用会话源：仅返回已批准的唯一 A，零通用历史扫描。
    pub(crate) fn a_session_source(&self) -> SessionsResponse {
        SessionsResponse {
            sessions: vec![Session {
                id: self.thread_id.clone(),
                agent_type: AgentType::Codex,
                project_name: String::new(),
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
                pid: 0,
                cpu_usage: 0.0,
                active_subagent_count: 0,
                form: ProcessForm::App,
                jump_supported: false,
                unread: false,
                unread_turned_green_at_ms: None,
                dsh_instance_id: None,
                dsh_subagent: None,
                turn_termination: crate::session::TurnTermination::Unknown,
            }],
            total_count: 1,
            waiting_count: 0,
        }
    }

    /// 经已验证绑定读取正式历史消息。
    ///
    /// 正文查询直接复用 `verify_and_bind` 返回的 history 连接（钉句柄跨
    /// SQLite 打开与查询），绝不再按路径另开库；未绑定 history 返回
    /// `ThreadMissing`，绝不补用后来出现的库。
    pub(crate) fn read_formal_messages(
        &self,
        limit: usize,
    ) -> Result<MessagesPage, CodexAppFormalReadError> {
        let bound = self
            .verify_and_bind()
            .map_err(NqLocatorError::into_formal_read_error)?;
        let Some(history) = bound.history else {
            return Err(CodexAppFormalReadError::ThreadMissing);
        };
        super::content::read_codex_thread_rows_bound(history.conn(), &self.thread_id, limit)
            .map_err(|_| CodexAppFormalReadError::ThreadMissing)
    }
}

// ============================================================
// Task 1 · 父端 typed 端口（读者侧七操作）
// ============================================================
//
// 契约（设计 §1 / §5 / §6）：
// - 父端**只造 `ReaderCall`、核 `ReaderSuccess` 变体及跨字段约束**；不持有
//   连接、句柄或跨操作 proof，不实现 SQL；
// - 每次调用都是**一次新读者进程**：自己重新绑定、自己关闭，父端不留证明；
// - `run_once` 是**同步**函数但会启动子进程并阻塞（预算 2500/1500/3500 ms）：
//   调用方必须在**受控阻塞边界**内调用它（`tokio::task::spawn_blocking`），
//   且**不得跨 `.await` 携带 `rusqlite::Connection`、事务或文件句柄**。
//
// 本文件里的端口方法只做「造调用 → 跑 → 核变体」；**不**跨 await，也不碰
// 账本连接（账本连接只在 `codex_native_queue.rs` 的既有阻塞闭包内使用）。

/// 一次读者调用的公共骨架：造 `ReaderCall` → 跑 → 核 `ReaderSuccess` 变体。
///
/// `op` 决定期望的成功变体；**变体不匹配**一律按传输失败拒绝（不当作成功）。
///
/// `client` = **本次调用**的读者端口 `Arc`：
/// - 生产构建：缓存的生产端口；
/// - `cfg(test)`：当前线程注入的脚本端口（**必须在移入 blocking 闭包前捕获**——
///   注入缝是线程局部的，跨线程不可见）。
#[cfg(any(windows, target_os = "macos"))]
fn run_reader_typed_with(
    client: &std::sync::Arc<
        dyn crate::remote::codex_native_queue_reader::reader_client::ReaderClient,
    >,
    thread_id: &str,
    operation: crate::remote::codex_native_queue_reader::reader_client::ReaderOperation,
) -> Result<crate::remote::codex_native_queue_reader::protocol::ReaderSuccess, NqReaderError> {
    // M1 / 专用路径：启动范围来自**全局槽**（行为逐字不变）。
    run_reader_typed_with_scope(client, thread_id, operation, startup_scope())
}

/// 显式启动范围的读者调用骨架（**普通 dev 按动作**路径）。
///
/// P0-1：普通实例不登记全局 `startup_scope()`，因此必须把**同一动作**的
/// `StartupScope` 逐次显式带进每次 reader 调用（绑定、忙闲、两道水位、追加证据）。
/// 绝不为普通路径补写全局槽——那会让两张卡相互覆盖。
#[cfg(any(windows, target_os = "macos"))]
fn run_reader_typed_with_scope(
    client: &std::sync::Arc<
        dyn crate::remote::codex_native_queue_reader::reader_client::ReaderClient,
    >,
    thread_id: &str,
    operation: crate::remote::codex_native_queue_reader::reader_client::ReaderOperation,
    startup: Option<crate::remote::codex_native_queue_reader::process::StartupScope>,
) -> Result<crate::remote::codex_native_queue_reader::protocol::ReaderSuccess, NqReaderError> {
    use crate::remote::codex_native_queue_reader::protocol::{ReaderOp, ReaderSuccess};
    use crate::remote::codex_native_queue_reader::reader_client::{
        run_once_with, ReaderCall, ReaderClientError,
    };
    let expected_op = operation.op();
    let mut call = ReaderCall::new(thread_id.to_string(), operation);
    // 本次启动认可的范围随调用进入私有环境白名单：reader 在**首个文件打开前**
    // 核对请求的 A/roots 与它一致。
    if let Some(startup) = startup {
        call = call.with_startup(startup);
    }
    let outcome = run_once_with(client, &call).map_err(|error| match error {
        // reader 返回了合法业务拒绝帧：保留精确 code/stage（不改写）。
        ReaderClientError::ReaderRejected(error) => NqReaderError::Rejected(error),
        // 传输/宿主/预算/协议/关闭失败：**无证**。绝不洗成空闲或完整。
        other => NqReaderError::Transport(format!("{other:?}")),
    })?;
    // 跨字段约束：响应的 op 必须与请求的 op 逐字一致（`run_once` 已核 id/op，
    // 这里再核一次成功变体与 op 的配对，防止变体错位被当成成功）。
    if outcome.result.op() != expected_op {
        return Err(NqReaderError::Transport("reader_result_op_mismatch".into()));
    }
    let success = outcome.result;
    let matched = matches!(
        (&success, expected_op),
        (
            ReaderSuccess::ResolveApprovedA(_),
            ReaderOp::ResolveApprovedA
        ) | (ReaderSuccess::VerifyBoundA, ReaderOp::VerifyBoundA)
            | (ReaderSuccess::ReadMessagesA(_), ReaderOp::ReadMessagesA)
            | (ReaderSuccess::ReadBusyA(_), ReaderOp::ReadBusyA)
            | (
                ReaderSuccess::CaptureWatermarkA(_),
                ReaderOp::CaptureWatermarkA
            )
            | (ReaderSuccess::VerifyWatermarkA, ReaderOp::VerifyWatermarkA)
            | (
                ReaderSuccess::ReadAppendEvidenceA(_),
                ReaderOp::ReadAppendEvidenceA
            )
    );
    if !matched {
        return Err(NqReaderError::Transport(
            "reader_result_variant_mismatch".into(),
        ));
    }
    Ok(success)
}

/// 一次读者调用的公共骨架（**当前线程**的端口）。
///
/// 只能在**当前线程**调用（即调用方已经在受控阻塞边界内）。若调用方需要把
/// 读者调用移入 `spawn_blocking`，必须改用
/// [`run_reader_typed_with`] 并**先捕获**端口 `Arc`（注入缝是线程局部的）。
#[cfg(any(windows, target_os = "macos"))]
fn run_reader_typed(
    thread_id: &str,
    operation: crate::remote::codex_native_queue_reader::reader_client::ReaderOperation,
) -> Result<crate::remote::codex_native_queue_reader::protocol::ReaderSuccess, NqReaderError> {
    use crate::remote::codex_native_queue_reader::reader_client::capture_reader_client;
    let client = capture_reader_client()
        .ok_or_else(|| NqReaderError::Transport("reader_client_unavailable".into()))?;
    run_reader_typed_with(&client, thread_id, operation)
}

/// 捕获「本次调用」的读者端口 `Arc`（供调用方移入 blocking 闭包）。
///
/// 纪律（设计 §1）：注入缝是**线程局部**的——把读者调用移入 `spawn_blocking`
/// 后会落到另一个线程，线程局部缝**不可见**。调用方必须在移入前捕获本 `Arc`。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn capture_reader_port(
) -> Option<std::sync::Arc<dyn crate::remote::codex_native_queue_reader::reader_client::ReaderClient>>
{
    crate::remote::codex_native_queue_reader::reader_client::capture_reader_client()
}

#[cfg(any(windows, target_os = "macos"))]
impl NativeQueueAppThreadLocator {
    /// 启动时解析并证明批准线程 A（`ResolveApprovedA`）。
    ///
    /// 这是**唯一**建立读者 `Expected` 的入口：父端只拿到**期望定位描述**
    /// （路径 + FileId + 来源 + 首行对位），不拿句柄、不拿连接、不拿跨操作
    /// proof。
    ///
    /// `roots` 必须是**启动 guard 认可**的隔离资料根与原始默认 `.codex` 根；
    /// 父端不得从 HTTP / SQLite 记录 / argv 用户参数 / PATH 取得这两个值。
    ///
    /// 成功时**同时**登记读者 `Expected`（供后续六操作使用）。
    pub(crate) fn resolve_via_reader(
        data_root: &Path,
        codex_home: &Path,
        thread_id: &str,
    ) -> Result<Self, NqLocatorError> {
        let (locator, expected) =
            Self::resolve_via_reader_unregistered(data_root, codex_home, thread_id)?;
        // 只有干净结果才登记（登记即后续六操作的唯一入参来源）。
        set_reader_expected(expected);
        Ok(locator)
    }

    /// 与 [`resolve_via_reader`] 同一套证明，但**不写全局 `Expected` 槽**。
    ///
    /// 供普通 Windows dev 的**按动作** reader 绑定使用：普通实例允许多张卡先后
    /// 绑定，若每次 Resolve 都覆盖全局槽，两张卡的 `Expected` 会相互覆盖（设计
    /// 「不允许全局 reader 槽在两张卡间相互覆盖」）。调用方拿到
    /// `(locator, expected)` 后按动作持有 `expected`，供该 offer 的后续操作使用。
    pub(crate) fn resolve_via_reader_unregistered(
        data_root: &Path,
        codex_home: &Path,
        thread_id: &str,
    ) -> Result<
        (
            Self,
            crate::remote::codex_native_queue_reader::protocol::Expected,
        ),
        NqLocatorError,
    > {
        let client = capture_reader_port();
        Self::resolve_via_reader_unregistered_with_client(
            data_root,
            codex_home,
            thread_id,
            client,
            startup_scope(),
        )
    }

    /// 与 [`resolve_via_reader_unregistered`] 相同，但端口由调用方显式给出。
    ///
    /// 跨 blocking 边界时必须用本入口（线程局部注入缝跨线程不可见）。
    pub(crate) fn resolve_via_reader_unregistered_with_client(
        data_root: &Path,
        codex_home: &Path,
        thread_id: &str,
        client: Option<
            std::sync::Arc<
                dyn crate::remote::codex_native_queue_reader::reader_client::ReaderClient,
            >,
        >,
        startup: Option<crate::remote::codex_native_queue_reader::process::StartupScope>,
    ) -> Result<
        (
            Self,
            crate::remote::codex_native_queue_reader::protocol::Expected,
        ),
        NqLocatorError,
    > {
        use crate::remote::codex_native_queue_reader::protocol::{ReaderSuccess, Roots, RootsArgs};
        use crate::remote::codex_native_queue_reader::reader_client::ReaderOperation;
        // 严格无损 UTF-8：不可无损表示的原始路径直接拒，绝不用 to_string_lossy
        // 造出一个能与 scope 对位成功的替换字符路径（R6 §3）。
        let data_root_text = path_text(data_root).ok_or(NqLocatorError::DataRootNotIsolated)?;
        let codex_home_text = path_text(codex_home).ok_or(NqLocatorError::CodexHomeInvalid)?;
        let roots = RootsArgs {
            roots: Roots {
                data_root: data_root_text.clone(),
                codex_home: codex_home_text.clone(),
            },
        };
        let Some(client) = client else {
            return Err(NqLocatorError::ThreadMissing);
        };
        let success = run_reader_typed_with_scope(
            &client,
            thread_id,
            ReaderOperation::ResolveApprovedA(roots),
            startup,
        )
        .map_err(|error| {
            // 诊断：把 reader 的原始错误（含 stage）打到 stderr。`locator_error()`
            // 会把 stage 折叠成单一 reason，排查时看不出是 state 行、rollout
            // 首行还是 history 证明失败。
            eprintln!("NQ_RESOLVE_RAW_ERR={error:?}");
            error.locator_error()
        })?;
        let ReaderSuccess::ResolveApprovedA(expected) = success else {
            return Err(NqLocatorError::ThreadMissing);
        };
        // 跨字段约束：reader 回传的 `Expected` 必须与本次请求的 A 逐字对位，
        // 且其 `roots` 必须逐字等于父端认可的根（reader 不得自行换根）。
        expected
            .validate(thread_id)
            .map_err(|_| NqLocatorError::ThreadMissing)?;
        if expected.roots.data_root != data_root_text
            || expected.roots.codex_home != codex_home_text
            || expected.session_meta.id != thread_id
        {
            return Err(NqLocatorError::ThreadInvalid);
        }
        let locator = Self::from_expected(data_root, codex_home, thread_id, &expected);
        Ok((locator, expected))
    }

    /// 由 reader 的 `Expected` 构造父端定位器（**普通 dev 按动作**版本）。
    ///
    /// 普通 dev 不建立全局运行态：定位器直接由 offer 持有的 `Expected` 重建，
    /// 只保存描述（路径 + FileId + 来源 + 首行对位），不保存任何句柄。
    pub(crate) fn from_expected_for_ordinary(
        expected: &crate::remote::codex_native_queue_reader::protocol::Expected,
        thread_id: &str,
    ) -> Self {
        Self {
            data_root: PathBuf::from(&expected.roots.data_root),
            codex_home: PathBuf::from(&expected.roots.codex_home),
            thread_id: thread_id.to_string(),
            state_db: PathBuf::from(&expected.state.path),
            history_db: PathBuf::from(&expected.history.path),
            rollout: Some(PathBuf::from(&expected.rollout.path)),
            state_id: (
                u64::from(expected.state.file_id.volume),
                expected.state.file_id.index,
            ),
            history_id: expected
                .history
                .file_id
                .0
                .map(|id| (u64::from(id.volume), id.index)),
            rollout_id: Some((
                u64::from(expected.rollout.file_id.volume),
                expected.rollout.file_id.index,
            )),
            source: expected.source.clone(),
            originator: Some(expected.originator.clone()),
            session_meta_id: expected.session_meta.id.clone(),
            session_meta_source: expected.session_meta.source.0.clone(),
        }
    }

    /// 由 reader 的 `Expected` 构造父端定位器（只保存描述，不保存任何句柄）。
    #[cfg(any(windows, target_os = "macos"))]
    fn from_expected(
        data_root: &Path,
        codex_home: &Path,
        thread_id: &str,
        expected: &crate::remote::codex_native_queue_reader::protocol::Expected,
    ) -> Self {
        Self {
            data_root: data_root.to_path_buf(),
            codex_home: codex_home.to_path_buf(),
            thread_id: thread_id.to_string(),
            state_db: PathBuf::from(&expected.state.path),
            history_db: PathBuf::from(&expected.history.path),
            rollout: Some(PathBuf::from(&expected.rollout.path)),
            state_id: (
                u64::from(expected.state.file_id.volume),
                expected.state.file_id.index,
            ),
            // `file_id: null` = 已证启动缺席（`history_id = None`）；路径仍固定保留。
            history_id: expected
                .history
                .file_id
                .0
                .map(|id| (u64::from(id.volume), id.index)),
            rollout_id: Some((
                u64::from(expected.rollout.file_id.volume),
                expected.rollout.file_id.index,
            )),
            source: expected.source.clone(),
            originator: Some(expected.originator.clone()),
            session_meta_id: expected.session_meta.id.clone(),
            session_meta_source: expected.session_meta.source.0.clone(),
        }
    }

    /// 已建立的 reader `Expected`（非 Resolve 操作的唯一入参来源）。
    #[cfg(any(windows, target_os = "macos"))]
    fn reader_expected(
        &self,
    ) -> Result<crate::remote::codex_native_queue_reader::protocol::Expected, NqReaderError> {
        // 跨字段约束：已登记的 `Expected` 必须与本定位器的 A 逐字一致（防止
        // 运行态与读者描述错位——例如夹具换了定位器但没换 `Expected`）。
        let expected = reader_expected().ok_or(NqReaderError::NotEstablished)?;
        if expected.session_meta.id != self.thread_id {
            return Err(NqReaderError::NotEstablished);
        }
        Ok(expected)
    }

    /// 读者路径是否**已建立**（`Expected` 已登记且与本定位器的 A 一致）。
    ///
    /// 生产候选：启动接线必经 `resolve_via_reader` → `set_reader_expected` →
    /// **恒为 true**。
    ///
    /// 测试 / 回环宿主：定位器可能由**父端** `resolve_with_roots` 建立（既有夹具
    /// 形态），此时**没有**读者 `Expected`——读者路径未建立，调用方据此决定
    /// 是否走读者复核，或退回既有父端复核（**仅此形态**，生产不发生）。
    ///
    /// # 依赖关系（Task 2 删除父侧内核时一并复核）
    ///
    /// 本判定读的是**全局 `Expected` 槽**（`READER_EXPECTED`），**不是**定位器
    /// 自身的属性——「定位器从哪来」仍不是定位器自带的字段。当前形态下这没问题：
    /// 生产启动必经 `resolve_via_reader`（`lib.rs`）→ 登记 `Expected`；父端
    /// `resolve_with_roots` 只在测试/回环夹具里出现。
    ///
    /// **Task 2 删除父侧内核（`bound_verified_locator` / `verify_and_bind` /
    /// `latest_turn_running_on_conns` / 父端快照读法）时，必须一并复核本判定**：
    /// 那时「读者路径未建立」的退路随之消失，本函数退化为「生产恒 true」的常量，
    /// 可直接删除本函数与调用点的分支。
    ///
    /// 另注：父端 `resolve_with_roots` 与读者 `resolve_via_reader` **并存**是刻意的
    /// 过渡形态——前者供既有夹具（父端读法断言），后者供生产（读者读法）。
    #[cfg(windows)]
    pub(crate) fn reader_path_established(&self) -> bool {
        self.reader_expected().is_ok()
    }

    /// 已建立的 reader `Expected`（IPC 寻址用；缺席 = 未建立）。
    ///
    /// 只给「按已证 A 定位描述寻址」的窄调用点用（IPC 候选支路）：它只需要
    /// `rollout.path` 这一条**已证**路径文本，不触发任何读者调用、不开任何库。
    #[cfg(windows)]
    pub(crate) fn reader_expected_for_ipc(
        &self,
    ) -> Option<crate::remote::codex_native_queue_reader::protocol::Expected> {
        let expected = reader_expected()?;
        if expected.session_meta.id != self.thread_id {
            return None;
        }
        Some(expected)
    }

    /// 绑定复核（`VerifyBoundA`）：证明已批准对象、索引指针与首行仍然成立。
    ///
    /// 替代父端 `verify_unchanged` 的**证明部分**：父端不再自己开库、比对
    /// FileId 与首行；这些全部在读者子进程内完成并显式关闭。
    ///
    /// `client` = 本次调用的读者端口 `Arc`（调用方在**移入 blocking 闭包前**
    /// 捕获；注入缝是线程局部的）。
    pub(crate) fn verify_via_reader_with(
        &self,
        client: &std::sync::Arc<
            dyn crate::remote::codex_native_queue_reader::reader_client::ReaderClient,
        >,
    ) -> Result<(), NqReaderError> {
        use crate::remote::codex_native_queue_reader::protocol::ReaderSuccess;
        use crate::remote::codex_native_queue_reader::reader_client::ReaderOperation;
        let expected = self.reader_expected()?;
        let success = run_reader_typed_with(
            client,
            &self.thread_id,
            ReaderOperation::VerifyBoundA(expected),
        )?;
        match success {
            ReaderSuccess::VerifyBoundA => Ok(()),
            _ => Err(NqReaderError::Transport(
                "reader_result_variant_mismatch".into(),
            )),
        }
    }

    /// 绑定复核（`VerifyBoundA`）——**当前线程**的端口版本。
    pub(crate) fn verify_via_reader(&self) -> Result<(), NqReaderError> {
        use crate::remote::codex_native_queue_reader::reader_client::capture_reader_client;
        let client = capture_reader_client()
            .ok_or_else(|| NqReaderError::Transport("reader_client_unavailable".into()))?;
        self.verify_via_reader_with(&client)
    }

    /// 绑定复核（`VerifyBoundA`）——**显式 `Expected`** 版本（不读全局槽）。
    ///
    /// 普通 Windows dev 的按动作绑定专用：`Expected` 由同一动作的
    /// `resolve_via_reader_unregistered` 产出并按 offer 持有，绝不在两张卡之间
    /// 通过全局槽相互覆盖（设计 §3.6 / Task 3 Step 3）。
    pub(crate) fn verify_bound_with_expected(
        &self,
        expected: &crate::remote::codex_native_queue_reader::protocol::Expected,
    ) -> Result<(), NqReaderError> {
        let client = capture_reader_port();
        self.verify_bound_with_expected_and_client(expected, client, startup_scope())
    }

    /// 与 [`verify_bound_with_expected`] 相同，但端口由调用方显式给出
    /// （跨 blocking 边界必须用本入口）。
    pub(crate) fn verify_bound_with_expected_and_client(
        &self,
        expected: &crate::remote::codex_native_queue_reader::protocol::Expected,
        client: Option<
            std::sync::Arc<
                dyn crate::remote::codex_native_queue_reader::reader_client::ReaderClient,
            >,
        >,
        startup: Option<crate::remote::codex_native_queue_reader::process::StartupScope>,
    ) -> Result<(), NqReaderError> {
        use crate::remote::codex_native_queue_reader::protocol::ReaderSuccess;
        use crate::remote::codex_native_queue_reader::reader_client::ReaderOperation;
        // 跨字段：显式 `Expected` 必须与本定位器的 A 逐字一致（防止错配）。
        if expected.session_meta.id != self.thread_id {
            return Err(NqReaderError::NotEstablished);
        }
        let client =
            client.ok_or_else(|| NqReaderError::Transport("reader_client_unavailable".into()))?;
        let success = run_reader_typed_with_scope(
            &client,
            &self.thread_id,
            ReaderOperation::VerifyBoundA(expected.clone()),
            startup,
        )?;
        match success {
            ReaderSuccess::VerifyBoundA => Ok(()),
            _ => Err(NqReaderError::Transport(
                "reader_result_variant_mismatch".into(),
            )),
        }
    }

    /// 正式历史读取（`ReadMessagesA`）：正文只来自已绑定的 history 库。
    ///
    /// 父端**不实现 SQL、不持有连接**；页内容由读者按既定行窗/预算产出，父端
    /// 只恢复既有 `MessagesPage` / `ThreadHistory` 来源标识。
    ///
    /// `client` = 本次调用的读者端口 `Arc`（调用方在**移入 blocking 闭包前**
    /// 捕获；注入缝是线程局部的）。
    pub(crate) fn read_messages_via_reader_with(
        &self,
        client: &std::sync::Arc<
            dyn crate::remote::codex_native_queue_reader::reader_client::ReaderClient,
        >,
        limit: usize,
    ) -> Result<MessagesPage, NqReaderError> {
        let expected = self.reader_expected()?;
        self.read_messages_with_expected_and_scope(client, &expected, limit, startup_scope())
    }

    /// 正式正文（`ReadMessagesA`）——**显式 `Expected` + 启动范围**（普通 dev）。
    ///
    /// P0-1 / P0-6：普通实例不读全局 `Expected`、不写全局 scope；两者都随
    /// 本次动作显式传入，正文只由该动作绑定的隔离读者产出。
    pub(crate) fn read_messages_with_expected_and_scope(
        &self,
        client: &std::sync::Arc<
            dyn crate::remote::codex_native_queue_reader::reader_client::ReaderClient,
        >,
        expected: &crate::remote::codex_native_queue_reader::protocol::Expected,
        limit: usize,
        startup: Option<crate::remote::codex_native_queue_reader::process::StartupScope>,
    ) -> Result<MessagesPage, NqReaderError> {
        use crate::remote::codex_native_queue_reader::protocol::ReaderSuccess;
        use crate::remote::codex_native_queue_reader::reader_client::ReaderOperation;
        if expected.session_meta.id != self.thread_id {
            return Err(NqReaderError::NotEstablished);
        }
        let limit = u16::try_from(limit.clamp(1, 1000)).unwrap_or(1000);
        let success = run_reader_typed_with_scope(
            client,
            &self.thread_id,
            ReaderOperation::ReadMessagesA {
                expected: expected.clone(),
                limit,
            },
            startup,
        )?;
        let ReaderSuccess::ReadMessagesA(page) = success else {
            return Err(NqReaderError::Transport(
                "reader_result_variant_mismatch".into(),
            ));
        };
        Ok(super::content::messages_page_from_reader(page))
    }

    /// 正式历史读取（`ReadMessagesA`）——**当前线程**的端口版本。
    pub(crate) fn read_messages_via_reader(
        &self,
        limit: usize,
    ) -> Result<MessagesPage, NqReaderError> {
        use crate::remote::codex_native_queue_reader::reader_client::capture_reader_client;
        let client = capture_reader_client()
            .ok_or_else(|| NqReaderError::Transport("reader_client_unavailable".into()))?;
        self.read_messages_via_reader_with(&client, limit)
    }

    /// 忙闲（`ReadBusyA`）：**typed 三态**，只有 `Idle` 可放行。
    ///
    /// `NoEvidence`（两个已证库都确无业务行）与任何不可证都**不**等于空闲。
    pub(crate) fn read_busy_via_reader_with(
        &self,
        client: &std::sync::Arc<
            dyn crate::remote::codex_native_queue_reader::reader_client::ReaderClient,
        >,
    ) -> Result<NqBusy, NqReaderError> {
        self.read_busy_via_reader_with_scope(client, startup_scope())
    }

    /// 忙闲（`ReadBusyA`）——**显式启动范围**版本（普通 dev 按动作路径）。
    pub(crate) fn read_busy_via_reader_with_scope(
        &self,
        client: &std::sync::Arc<
            dyn crate::remote::codex_native_queue_reader::reader_client::ReaderClient,
        >,
        startup: Option<crate::remote::codex_native_queue_reader::process::StartupScope>,
    ) -> Result<NqBusy, NqReaderError> {
        let expected = self.reader_expected()?;
        self.read_busy_with_expected_and_scope(client, &expected, startup)
    }

    /// 忙闲（`ReadBusyA`）——**显式 `Expected` + 启动范围**（普通 dev 按动作）。
    pub(crate) fn read_busy_with_expected_and_scope(
        &self,
        client: &std::sync::Arc<
            dyn crate::remote::codex_native_queue_reader::reader_client::ReaderClient,
        >,
        expected: &crate::remote::codex_native_queue_reader::protocol::Expected,
        startup: Option<crate::remote::codex_native_queue_reader::process::StartupScope>,
    ) -> Result<NqBusy, NqReaderError> {
        use crate::remote::codex_native_queue_reader::protocol::{
            BusyBasis, BusyState, ReaderSuccess,
        };
        use crate::remote::codex_native_queue_reader::reader_client::ReaderOperation;
        if expected.session_meta.id != self.thread_id {
            return Err(NqReaderError::NotEstablished);
        }
        let success = run_reader_typed_with_scope(
            client,
            &self.thread_id,
            ReaderOperation::ReadBusyA(expected.clone()),
            startup,
        )?;
        let ReaderSuccess::ReadBusyA(result) = success else {
            return Err(NqReaderError::Transport(
                "reader_result_variant_mismatch".into(),
            ));
        };
        // 跨字段约束：`NoEvidence` 只允许 `None` basis；`Busy/Idle` 必须有
        // `History`/`State` basis（无 basis 的状态值不可证 → 不可证不洗空闲）。
        match (result.state, result.basis) {
            (BusyState::Busy, BusyBasis::History | BusyBasis::State) => Ok(NqBusy::Busy),
            (BusyState::Idle, BusyBasis::History | BusyBasis::State) => Ok(NqBusy::Idle),
            (BusyState::NoEvidence, BusyBasis::None) => Ok(NqBusy::NoEvidence),
            _ => Err(NqReaderError::Transport("reader_busy_shape_invalid".into())),
        }
    }

    /// 忙闲（`ReadBusyA`）——**当前线程**的端口版本。
    pub(crate) fn read_busy_via_reader(&self) -> Result<NqBusy, NqReaderError> {
        use crate::remote::codex_native_queue_reader::reader_client::capture_reader_client;
        let client = capture_reader_client()
            .ok_or_else(|| NqReaderError::Transport("reader_client_unavailable".into()))?;
        self.read_busy_via_reader_with(&client)
    }

    /// 完整度（`CaptureWatermarkA`）：捕获正式 rollout 的完整水位。
    ///
    /// 资格层**只投影「完整」**，不把水位带出资格层（写前水位门是 Task 2）。
    pub(crate) fn capture_watermark_via_reader_with(
        &self,
        client: &std::sync::Arc<
            dyn crate::remote::codex_native_queue_reader::reader_client::ReaderClient,
        >,
    ) -> Result<crate::remote::codex_native_queue_reader::protocol::Watermark, NqReaderError> {
        let expected = self.reader_expected()?;
        self.capture_watermark_with_expected(client, &expected, startup_scope())
    }

    /// 完整度（`CaptureWatermarkA`）——**显式 `Expected`** 版本（不读全局槽）。
    ///
    /// 普通 Windows dev 的按动作派发专用：`Expected` 随 offer 持有并显式传入。
    pub(crate) fn capture_watermark_with_expected(
        &self,
        client: &std::sync::Arc<
            dyn crate::remote::codex_native_queue_reader::reader_client::ReaderClient,
        >,
        expected: &crate::remote::codex_native_queue_reader::protocol::Expected,
        startup: Option<crate::remote::codex_native_queue_reader::process::StartupScope>,
    ) -> Result<crate::remote::codex_native_queue_reader::protocol::Watermark, NqReaderError> {
        use crate::remote::codex_native_queue_reader::protocol::ReaderSuccess;
        use crate::remote::codex_native_queue_reader::reader_client::ReaderOperation;
        if expected.session_meta.id != self.thread_id {
            return Err(NqReaderError::NotEstablished);
        }
        let expected = expected.clone();
        let success = run_reader_typed_with_scope(
            client,
            &self.thread_id,
            ReaderOperation::CaptureWatermarkA(expected),
            startup,
        )?;
        let ReaderSuccess::CaptureWatermarkA(watermark) = success else {
            return Err(NqReaderError::Transport(
                "reader_result_variant_mismatch".into(),
            ));
        };
        Ok(watermark)
    }

    /// 完整度（`CaptureWatermarkA`）——**当前线程**的端口版本。
    pub(crate) fn capture_watermark_via_reader(
        &self,
    ) -> Result<crate::remote::codex_native_queue_reader::protocol::Watermark, NqReaderError> {
        use crate::remote::codex_native_queue_reader::reader_client::capture_reader_client;
        let client = capture_reader_client()
            .ok_or_else(|| NqReaderError::Transport("reader_client_unavailable".into()))?;
        self.capture_watermark_via_reader_with(&client)
    }

    /// 水位复核（`VerifyWatermarkA`）——**Task 2 的写门端口**，本步只提供。
    ///
    /// `gate` 只影响父端预算（门 1 / 门 2），不进协议帧。
    pub(crate) fn verify_watermark_via_reader(
        &self,
        watermark: &crate::remote::codex_native_queue_reader::protocol::Watermark,
        gate: crate::remote::codex_native_queue_reader::reader_client::WatermarkGate,
    ) -> Result<(), NqReaderError> {
        use crate::remote::codex_native_queue_reader::protocol::ReaderSuccess;
        use crate::remote::codex_native_queue_reader::reader_client::ReaderOperation;
        let expected = self.reader_expected()?;
        self.verify_watermark_with_expected(&expected, watermark, gate)
    }

    /// 水位复核（`VerifyWatermarkA`）——**显式 `Expected`** 版本（不读全局槽）。
    pub(crate) fn verify_watermark_with_expected(
        &self,
        expected: &crate::remote::codex_native_queue_reader::protocol::Expected,
        watermark: &crate::remote::codex_native_queue_reader::protocol::Watermark,
        gate: crate::remote::codex_native_queue_reader::reader_client::WatermarkGate,
    ) -> Result<(), NqReaderError> {
        // M1 / 专用：显式 `Expected`，启动范围仍取全局槽（逐字不变）。
        self.verify_watermark_with_expected_and_scope(expected, watermark, gate, startup_scope())
    }

    /// 水位复核（`VerifyWatermarkA`）——**显式 `Expected` + 启动范围**（普通 dev）。
    pub(crate) fn verify_watermark_with_expected_and_scope(
        &self,
        expected: &crate::remote::codex_native_queue_reader::protocol::Expected,
        watermark: &crate::remote::codex_native_queue_reader::protocol::Watermark,
        gate: crate::remote::codex_native_queue_reader::reader_client::WatermarkGate,
        startup: Option<crate::remote::codex_native_queue_reader::process::StartupScope>,
    ) -> Result<(), NqReaderError> {
        // 端口取自本线程（同步调用方所在线程）。
        let client = capture_reader_port()
            .ok_or_else(|| NqReaderError::Transport("reader_client_unavailable".into()))?;
        self.verify_watermark_with_expected_scope_and_client(
            expected, watermark, gate, startup, &client,
        )
    }

    /// 水位复核（`VerifyWatermarkA`）——**显式 `Expected` + 启动范围 + 端口**
    /// （普通 dev）。供阻塞池线程使用：端口由调用方线程捕获后显式下传，不读
    /// 线程局部注入缝。
    pub(crate) fn verify_watermark_with_expected_scope_and_client(
        &self,
        expected: &crate::remote::codex_native_queue_reader::protocol::Expected,
        watermark: &crate::remote::codex_native_queue_reader::protocol::Watermark,
        gate: crate::remote::codex_native_queue_reader::reader_client::WatermarkGate,
        startup: Option<crate::remote::codex_native_queue_reader::process::StartupScope>,
        client: &std::sync::Arc<
            dyn crate::remote::codex_native_queue_reader::reader_client::ReaderClient,
        >,
    ) -> Result<(), NqReaderError> {
        use crate::remote::codex_native_queue_reader::protocol::ReaderSuccess;
        use crate::remote::codex_native_queue_reader::reader_client::ReaderOperation;
        if expected.session_meta.id != self.thread_id {
            return Err(NqReaderError::NotEstablished);
        }
        let success = run_reader_typed_with_scope(
            client,
            &self.thread_id,
            ReaderOperation::VerifyWatermarkA {
                expected: expected.clone(),
                watermark: watermark.clone(),
                gate,
            },
            startup,
        )?;
        match success {
            ReaderSuccess::VerifyWatermarkA => Ok(()),
            _ => Err(NqReaderError::Transport(
                "reader_result_variant_mismatch".into(),
            )),
        }
    }

    /// 追加证据（`ReadAppendEvidenceA`）——**Task 2 的结案端口**，本步只提供。
    pub(crate) fn read_append_evidence_via_reader(
        &self,
        watermark: &crate::remote::codex_native_queue_reader::protocol::Watermark,
        stored_user_end: Option<u64>,
    ) -> Result<crate::remote::codex_native_queue_reader::protocol::AppendEvidence, NqReaderError>
    {
        use crate::remote::codex_native_queue_reader::protocol::ReaderSuccess;
        use crate::remote::codex_native_queue_reader::reader_client::ReaderOperation;
        let expected = self.reader_expected()?;
        self.read_append_evidence_with_expected(&expected, watermark, stored_user_end)
    }

    /// 追加证据（`ReadAppendEvidenceA`）——**显式 `Expected`** 版本（不读全局槽）。
    pub(crate) fn read_append_evidence_with_expected(
        &self,
        expected: &crate::remote::codex_native_queue_reader::protocol::Expected,
        watermark: &crate::remote::codex_native_queue_reader::protocol::Watermark,
        stored_user_end: Option<u64>,
    ) -> Result<crate::remote::codex_native_queue_reader::protocol::AppendEvidence, NqReaderError>
    {
        self.read_append_evidence_with_expected_and_scope(
            expected,
            watermark,
            stored_user_end,
            startup_scope(),
        )
    }

    /// 追加证据（`ReadAppendEvidenceA`）——**显式 `Expected` + 启动范围**（普通 dev）。
    pub(crate) fn read_append_evidence_with_expected_and_scope(
        &self,
        expected: &crate::remote::codex_native_queue_reader::protocol::Expected,
        watermark: &crate::remote::codex_native_queue_reader::protocol::Watermark,
        stored_user_end: Option<u64>,
        startup: Option<crate::remote::codex_native_queue_reader::process::StartupScope>,
    ) -> Result<crate::remote::codex_native_queue_reader::protocol::AppendEvidence, NqReaderError>
    {
        use crate::remote::codex_native_queue_reader::protocol::ReaderSuccess;
        use crate::remote::codex_native_queue_reader::reader_client::ReaderOperation;
        if expected.session_meta.id != self.thread_id {
            return Err(NqReaderError::NotEstablished);
        }
        let client = capture_reader_port()
            .ok_or_else(|| NqReaderError::Transport("reader_client_unavailable".into()))?;
        let success = run_reader_typed_with_scope(
            &client,
            &self.thread_id,
            ReaderOperation::ReadAppendEvidenceA {
                expected: expected.clone(),
                watermark: watermark.clone(),
                stored_user_end,
            },
            startup,
        )?;
        let ReaderSuccess::ReadAppendEvidenceA(evidence) = success else {
            return Err(NqReaderError::Transport(
                "reader_result_variant_mismatch".into(),
            ));
        };
        Ok(evidence)
    }
}

/// 严格无损路径文本（协议只接受 UTF-8 盘符绝对路径）。
///
/// 不再用 `to_string_lossy`：非 UTF-8 单元会被替换成 U+FFFD，可能让非法路径通过
/// 校验并与 scope 对位成功。不可无损表示返回 `None`，调用方 fail-closed 拒绝。
#[cfg(any(windows, target_os = "macos"))]
fn path_text(path: &Path) -> Option<String> {
    path.to_str().map(str::to_owned)
}
