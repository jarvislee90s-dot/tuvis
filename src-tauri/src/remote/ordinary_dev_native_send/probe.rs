//! 普通 Windows debug 的**只读能力探测与自动重探**（计划 Task 3）。
//!
//! 纪律：
//! * 只做**只读**采集：不写 Codex 资料、不入队、不签发任何授权；
//! * 不复用先按旧包早退的 M1 采集链（那会拿旧钉值前置挡住新组合），
//!   普通形态自己组装观测事实；
//! * 测试构建回**注入事实**（零真实 IO），生产构建走真实只读探测；
//! * 探测缓存键包含宿主代际、CLI 文件身份/长度/mtime、库对象与 schema 信号；
//!   它只决定**何时重探**，不参与授权。
//!
//! 本模块只产出 [`ObservedFacts`]；判定一律走 `capability::evaluate_*`。

#[cfg(all(not(test), target_os = "macos"))]
use crate::remote::ordinary_dev_native_send::capability::OFFICIAL_MACOS_BUNDLE_ID;
use crate::remote::ordinary_dev_native_send::capability::{
    is_official_host_family, ApprovedCli, ArgvContract, ArgvParam, CliObjectStamp, FormalContract,
    HostFacts, ObservedFacts, RuntimeFacts, StorageColumn, StorageContract, StorageMigration,
    StorageTable, CONTRACT_RULE_VERSION,
};

use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::atomic::Ordering;
#[cfg(test)]
use std::sync::Arc;
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

/// 探测缓存键（只决定何时重探，不参与授权）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProbeCacheKey {
    /// 当前包全名。
    pub package_full_name: Option<String>,
    /// 宿主代际（`"{包全名}:{pid}:{create_time}"`）。
    pub host_generation: Option<String>,
    /// 同包 CLI 的文件身份 `(volume, index)`。
    pub cli_identity: Option<(u64, u64)>,
    pub cli_len: Option<u64>,
    pub cli_mtime: Option<u64>,
    /// 相关库对象与 schema 变化信号（`.codex` 下的对象身份摘要）。
    pub storage_signal: Option<String>,
    /// 规则代际（`capability::CONTRACT_RULE_VERSION`）。
    pub rule_generation: u32,
}

/// 一次观测的结果：事实 + 本次缓存键（键只用于下次重探判定）。
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub(crate) struct ProbeObservation {
    pub facts: ObservedFacts,
    pub cache_key: ProbeCacheKey,
    /// 证据记录所需的三项契约（`None` = 该项未证）。
    pub argv: Option<ArgvContract>,
    pub storage: Option<StorageContract>,
    pub formal: Option<FormalContract>,
    /// 注入模式下门禁批准的同包 CLI 对象（`None` = 由宿主事实派生默认对象）。
    pub approved_cli: Option<ApprovedCli>,
}

/// 测试注入缝（仅测试构建；生产恒 `None`）。
#[cfg(test)]
static INJECTED_OBSERVATION: std::sync::Mutex<Option<ProbeObservation>> =
    std::sync::Mutex::new(None);

/// 测试：安装/清除注入观测（`None` = 走真实探测）。
#[cfg(test)]
pub(crate) fn install_test_observation(observation: Option<ProbeObservation>) {
    *INJECTED_OBSERVATION
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = observation;
}

/// 一次观测的产物：事实 +（内核模式下）**同一趟采集**批准的 CLI 对象。
pub(crate) struct ObservedApproval {
    pub facts: ObservedFacts,
    /// 内核模式：与 `facts` 同一趟采集批准的 CLI 对象。注入夹具模式：`None`
    /// （没有真实采集趟，由调用方按旧缝从注入的宿主事实派生）。
    pub approved_cli: Option<ApprovedCli>,
    /// 是否为内核模式（真实采集趟）。非内核模式没有「同趟对象」可言。
    pub kernel: bool,
}

/// 观测**当前**事实（生产与测试共用同一入口）。
///
/// `None` 的 `argv`/`storage`/`formal` 表示该项未证——策略层只关闭受影响能力。
#[allow(dead_code)]
pub(crate) fn observe_facts(
    host_generation: &str,
    expected: &crate::remote::codex_native_queue_reader::protocol::Expected,
    startup: &crate::remote::codex_native_queue_reader::process::StartupScope,
    client: Option<
        std::sync::Arc<dyn crate::remote::codex_native_queue_reader::reader_client::ReaderClient>,
    >,
    runtime: RuntimeFacts,
) -> ObservedFacts {
    observe_with_cli(host_generation, expected, startup, client, runtime).facts
}

/// 观测当前事实，并带回**同一趟采集**批准的 CLI 对象（能力门专用）。
///
/// 能力门的快照与批准对象必须同源：不得先采一趟取事实、再采一趟取对象拼接。
pub(crate) fn observe_with_cli(
    host_generation: &str,
    expected: &crate::remote::codex_native_queue_reader::protocol::Expected,
    startup: &crate::remote::codex_native_queue_reader::process::StartupScope,
    client: Option<
        std::sync::Arc<dyn crate::remote::codex_native_queue_reader::reader_client::ReaderClient>,
    >,
    runtime: RuntimeFacts,
) -> ObservedApproval {
    #[cfg(test)]
    {
        // 测试路由：① 原语替身在装 ⇒ 走**真实采集内核**；② 否则回注入观测
        //（零真实 IO，调用方给的运行态事实覆盖注入值——真实绑定刚证到 Idle +
        // 完整水位时，不得被夹具默认 false 掩盖）；③ 都没有 ⇒ 保守事实。
        if test_primitives().is_some() {
            let (mut facts, approved_cli) = observe_facts_kernel(host_generation, expected);
            facts.runtime = runtime;
            return ObservedApproval {
                facts,
                approved_cli,
                kernel: true,
            };
        }
        if let Some(observation) = INJECTED_OBSERVATION
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
        {
            let mut facts = observation.facts;
            facts.runtime = runtime;
            return ObservedApproval {
                facts,
                approved_cli: None,
                kernel: false,
            };
        }
        let _ = (expected, startup, client);
        let mut facts = conservative_facts((false, false, false));
        facts.runtime = runtime;
        ObservedApproval {
            facts,
            approved_cli: None,
            kernel: false,
        }
    }
    #[cfg(not(test))]
    {
        let _ = (client, startup);
        let (mut facts, approved_cli) = observe_facts_kernel(host_generation, expected);
        // 运行态只由**本次绑定**提供（不在此宣告空闲）。
        facts.runtime = runtime;
        ObservedApproval {
            facts,
            approved_cli,
            kernel: true,
        }
    }
}

/// 不可证时的保守事实：宿主链与三项契约全部为「未证」。
#[cfg(test)]
fn conservative_facts(flags: (bool, bool, bool)) -> ObservedFacts {
    let (family_ok, cli_ok, formal_ok) = flags;
    ObservedFacts {
        host: HostFacts {
            unique_host: family_ok,
            package_full_name: None,
            package_family_name: if family_ok {
                Some("OpenAI.Codex_2p2nqsd0c76g0".to_string())
            } else {
                None
            },
            cli_in_package: cli_ok,
            cli_identity_proven: cli_ok,
            host_alive_and_appx_verified: family_ok,
            cli_version: None,
            cli_sha256: None,
        },
        argv: None,
        storage: None,
        formal: if formal_ok {
            Some(default_formal())
        } else {
            None
        },
        runtime: RuntimeFacts::default(),
    }
}

// ============================================================
// 操作系统原语缝（返工任务一）
// ============================================================

/// 官方宿主的单次观测（进程快照 + 归类 + 单句柄核验）。
pub(crate) enum HostObservation {
    /// 快照内没有官方宿主进程。
    Missing,
    /// 多主进程 / 主进程身份不可证。
    #[allow(dead_code)]
    Ambiguous,
    /// 唯一主宿主：映像 / 包族 / 包全名 / 创建时间 / 存活均已在同一句柄上核过。
    Unique(ProbedHost),
}

/// 唯一主宿主的实测身份（全部为观测值，不含任何钉值）。
#[derive(Debug, Clone)]
pub(crate) struct ProbedHost {
    pub pid: u32,
    pub image: PathBuf,
    pub package_family: String,
    pub package_full_name: String,
    pub created: u64,
}

/// 受控打开的同包 CLI 对象：摘要与身份戳都只从 `reader` 这同一个持有句柄取得。
pub(crate) struct OpenedCli {
    pub reader: Box<dyn CliObjectReader>,
    pub path: PathBuf,
    pub stamp: CliObjectStamp,
}

/// 已持有的 CLI 句柄：可流式读取，也可在同一句柄上复核身份戳。
pub(crate) trait CliObjectReader: std::io::Read + Send {
    /// 同一句柄上的当前身份戳（摘要读完后复核，闭合读中替换窗口）。
    fn restamp(&self) -> Option<CliObjectStamp>;
}

/// 已批准 CLI 对象的**受控持有**：自冻结后一直持有到进程创建完成。
///
/// 持有期间他人不得改写 / 删除该对象（生产为只共享读的受控句柄），丢弃即
/// 释放。它只回答「此刻持有的是不是批准时的那个对象」，不读取内容。
pub(crate) struct HeldCli {
    pub reader: Box<dyn CliObjectReader>,
}

/// 一次有界 CLI 执行的输出（硬截止已由原语实现；超时 / 启动失败 = `None`）。
#[derive(Debug, Clone)]
pub(crate) struct CliRunOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// 操作系统原语缝（返工任务一）。
///
/// 生产实现 [`KernelPrimitives`] 逐项委托 `host_probe_kernel` 的既有只读原语
/// （M1 与专用的采集逻辑逐字不动）；测试注入替身以驱动**真实采集内核**
/// （计数 CLI 执行次数、注入失败），不替换内核本身的判定逻辑。
pub(crate) trait OrdinaryHostPrimitives: Send + Sync {
    /// 观测当前唯一官方宿主。
    fn observe_host(&self) -> HostObservation;
    /// 由实测包全名取受系统托管的安装根。
    fn install_root(&self, package_full_name: &str) -> Option<PathBuf>;
    /// 宿主映像与安装根内宿主可执行文件的文件身份对位（无重解析）。
    fn same_file_identity(&self, image: &Path, expected: &Path) -> bool;
    /// 受控打开同包 CLI（逐段无重解析 + 只读共享 + 句柄身份 + 最终路径归属）。
    fn open_cli(&self, install_root: &Path) -> Option<OpenedCli>;
    /// 按路径只读取对象的当前身份戳（完全共享，不干扰属主进程）。
    fn object_stamp_at(&self, path: &Path) -> Option<CliObjectStamp>;
    /// 有界执行一条 CLI（硬截止，不经 shell）。
    fn run_cli(&self, cli: &Path, args: &[&str], timeout_ms: u64) -> Option<CliRunOutput>;
    /// 只读取 `queue_1.sqlite` 的结构契约。
    fn read_storage_contract(&self, codex_home: &Path) -> Option<StorageContract>;
    /// 受控持有已批准的 CLI 对象：重新沿受控链打开，路径与身份戳都必须与
    /// 批准时一致，否则 `None`（调用方不得执行）。
    ///
    /// 默认不支持持有（`None`）：未实现的替身一律不可执行。
    fn hold_cli(&self, _cli: &ApprovedCli) -> Option<HeldCli> {
        None
    }
}

/// 由已打开句柄取身份戳（`GetFileInformationByHandle`；重解析点 / 目录 /
/// 文件索引 0 ⇒ `None`）。
#[cfg(windows)]
fn stamp_of_handle(file: &std::fs::File) -> Option<CliObjectStamp> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY,
        FILE_ATTRIBUTE_REPARSE_POINT,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }.ok()?;
    if info.dwFileAttributes & (FILE_ATTRIBUTE_REPARSE_POINT.0 | FILE_ATTRIBUTE_DIRECTORY.0) != 0 {
        return None;
    }
    let join = |high: u32, low: u32| (u64::from(high) << 32) | u64::from(low);
    let file_index = join(info.nFileIndexHigh, info.nFileIndexLow);
    if file_index == 0 {
        return None;
    }
    Some(CliObjectStamp {
        volume_serial: info.dwVolumeSerialNumber,
        file_index,
        len: join(info.nFileSizeHigh, info.nFileSizeLow),
        modified: join(
            info.ftLastWriteTime.dwHighDateTime,
            info.ftLastWriteTime.dwLowDateTime,
        ),
    })
}

#[cfg(unix)]
fn stamp_of_handle(file: &std::fs::File) -> Option<CliObjectStamp> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata().ok()?;
    if meta.file_type().is_symlink() || meta.file_type().is_dir() {
        return None;
    }
    let file_index = meta.ino();
    if file_index == 0 {
        return None;
    }
    let modified = (meta.mtime().max(0) as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(meta.mtime_nsec().max(0) as u64);
    Some(CliObjectStamp {
        volume_serial: meta.dev() as u32,
        file_index,
        len: meta.len(),
        modified,
    })
}

/// 按路径只读取对象的身份戳。
///
/// 完全共享（读 / 写 / 删除）：只借用一次句柄元数据，绝不阻塞属主进程对同一
/// 文件的读写或替换。
#[cfg(windows)]
fn stamp_at_path(path: &Path) -> Option<CliObjectStamp> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
        .ok()?;
    stamp_of_handle(&file)
}

#[cfg(unix)]
fn stamp_at_path(path: &Path) -> Option<CliObjectStamp> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .ok()?;
    stamp_of_handle(&file)
}

impl CliObjectReader for std::fs::File {
    fn restamp(&self) -> Option<CliObjectStamp> {
        stamp_of_handle(self)
    }
}

/// 生产原语：逐项委托 `host_probe_kernel` 的既有只读原语（不改它们）。
#[cfg(not(test))]
struct KernelPrimitives;

#[cfg(all(not(test), windows))]
impl OrdinaryHostPrimitives for KernelPrimitives {
    fn observe_host(&self) -> HostObservation {
        use crate::remote::codex_native_queue::host_probe_kernel as kernel;

        let snapshot = kernel::snapshot_processes();
        let pid = match kernel::pick_main_host(&snapshot) {
            kernel::HostPick::Unique(pid) => pid,
            kernel::HostPick::Missing => return HostObservation::Missing,
            kernel::HostPick::Ambiguous(_) => return HostObservation::Ambiguous,
        };
        let Some(candidate) = snapshot.iter().find(|process| process.pid == pid) else {
            return HostObservation::Ambiguous;
        };
        let Some(probe) = kernel::ProcessProbe::open(pid) else {
            return HostObservation::Ambiguous;
        };
        let (Some(image), Some(package_family), Some(package_full_name), Some(created)) = (
            probe.image_path(),
            probe.package_family_name(),
            probe.package_full_name(),
            probe.creation_ticks(),
        ) else {
            return HostObservation::Ambiguous;
        };
        if !probe.is_alive() || !kernel::start_time_matches(created, candidate.start_time) {
            return HostObservation::Ambiguous;
        }
        HostObservation::Unique(ProbedHost {
            pid,
            image,
            package_family,
            package_full_name,
            created,
        })
    }

    fn install_root(&self, package_full_name: &str) -> Option<PathBuf> {
        crate::remote::codex_native_queue::host_probe_kernel::package_install_root(
            package_full_name,
        )
    }

    fn same_file_identity(&self, image: &Path, expected: &Path) -> bool {
        crate::remote::codex_native_queue::host_probe_kernel::same_file_identity_no_reparse(
            image, expected,
        )
    }

    fn open_cli(&self, install_root: &Path) -> Option<OpenedCli> {
        let (file, path, stamp) =
            crate::remote::codex_native_queue::host_probe_kernel::open_cli_shared_read(
                install_root,
            )?;
        Some(OpenedCli {
            reader: Box::new(file),
            path,
            stamp: CliObjectStamp {
                volume_serial: stamp.identity.0,
                file_index: stamp.identity.1,
                len: stamp.len,
                modified: stamp.modified,
            },
        })
    }

    fn object_stamp_at(&self, path: &Path) -> Option<CliObjectStamp> {
        stamp_at_path(path)
    }

    fn hold_cli(&self, cli: &ApprovedCli) -> Option<HeldCli> {
        // 批准路径固定为 `<安装根>/app/resources/codex.exe`：沿**同一受控链**
        // 重新打开（逐段无重解析），而不是按字符串路径直接 open。
        let layout: PathBuf = ["app", "resources", "codex.exe"].iter().collect();
        if !cli.path.ends_with(&layout) {
            return None;
        }
        let install_root = cli.path.parent()?.parent()?.parent()?;
        let (file, path, stamp) =
            crate::remote::codex_native_queue::host_probe_kernel::open_cli_shared_read(
                install_root,
            )?;
        if path != cli.path
            || stamp.identity != (cli.stamp.volume_serial, cli.stamp.file_index)
            || stamp.len != cli.stamp.len
            || stamp.modified != cli.stamp.modified
        {
            return None;
        }
        Some(HeldCli {
            reader: Box::new(file),
        })
    }

    fn run_cli(&self, cli: &Path, args: &[&str], timeout_ms: u64) -> Option<CliRunOutput> {
        crate::remote::codex_native_queue::host_probe_kernel::run_cli_bounded_with_timeout(
            cli, args, timeout_ms,
        )
        .map(|output| CliRunOutput {
            exit_code: output.exit_code,
            stdout: output.stdout,
            stderr: output.stderr,
        })
    }

    fn read_storage_contract(&self, codex_home: &Path) -> Option<StorageContract> {
        read_queue_storage_contract(codex_home)
    }
}

/// 测试：安装/清除操作系统原语替身。
///
/// 装了替身 = 走**真实采集内核**（内核模式）；`None` = 回到注入观测
/// （[`install_test_observation`]）或零真实 IO 的保守事实。
#[cfg(test)]
static TEST_PRIMITIVES: std::sync::Mutex<Option<Arc<dyn OrdinaryHostPrimitives>>> =
    std::sync::Mutex::new(None);

#[cfg(test)]
pub(crate) fn install_test_primitives(primitives: Option<Arc<dyn OrdinaryHostPrimitives>>) {
    *TEST_PRIMITIVES
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = primitives;
    // 换替身即换世界：缓存 / 单飞 / 退避一并清空，用例之间互不串味。
    reset_probe_cache_for_test();
}

#[cfg(test)]
fn test_primitives() -> Option<Arc<dyn OrdinaryHostPrimitives>> {
    TEST_PRIMITIVES
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
}

/// 从读取器流式计算 SHA-256（1 MiB 缓冲；不把整文件读入内存）。
fn sha256_of_reader(mut reader: impl std::io::Read) -> Option<String> {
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

#[allow(clippy::derivable_impls)]
impl Default for HostFacts {
    fn default() -> Self {
        Self {
            unique_host: false,
            package_full_name: None,
            package_family_name: None,
            cli_in_package: false,
            cli_identity_proven: false,
            host_alive_and_appx_verified: false,
            cli_version: None,
            cli_sha256: None,
        }
    }
}

// ============================================================
// 宿主授予：单趟采集 + 安装级缓存 + 单飞重探（返工任务一）
// ============================================================

/// 当前宿主授予：宿主代际、票上冻结的两个版本，以及能力门批准的同包 CLI 对象。
#[derive(Debug, Clone)]
pub(crate) struct HostGrant {
    pub host_generation: String,
    pub package_version: String,
    pub cli_version: String,
    pub approved_cli: ApprovedCli,
}

/// 取宿主授予失败（首个失败项；调用方据此给精确拒绝码，不猜）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GrantRefusal {
    /// 官方宿主 / 同包 CLI 不可证（缺失、歧义、包族不符、CLI 身份未证）。
    HostUnproven,
    /// 包版本段或 CLI 版本读不到。
    PackageCliUnverified,
    /// 本次实测代际与票上冻结值不一致（领票后宿主换代）。
    GenerationChanged,
    /// 探针暂时不可用（另一个在飞 / 同代际退避期）：不是授权判定。
    ProbeBusy(ProbeUnavailable),
}

impl GrantRefusal {
    pub(crate) fn reason_code(self) -> &'static str {
        use crate::remote::codex_native_queue as nq;
        match self {
            Self::HostUnproven => nq::NQ_OFFICIAL_HOST_MISSING,
            Self::PackageCliUnverified | Self::ProbeBusy(_) => nq::NQ_PACKAGE_CLI_UNVERIFIED,
            Self::GenerationChanged => nq::NQ_HOST_GENERATION_CHANGED,
        }
    }

    /// 探针暂时不可用的诊断细码（不是拒绝主码；调用方据此给出精确诊断）。
    #[allow(dead_code)]
    pub(crate) fn diagnostic_code(self) -> Option<&'static str> {
        match self {
            Self::ProbeBusy(unavailable) => Some(unavailable.diagnostic_code()),
            _ => None,
        }
    }
}

/// 探针暂时不可用（不是授权判定，只进诊断细码）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProbeUnavailable {
    /// 另一个探针在飞且未在预算内完成。
    InFlight,
    /// 同一安装代际刚探失败，处于退避期。
    Backoff,
}

#[allow(dead_code)]
impl ProbeUnavailable {
    pub(crate) fn diagnostic_code(self) -> &'static str {
        match self {
            Self::InFlight => "probe_in_flight",
            Self::Backoff => "probe_unavailable",
        }
    }
}

/// 单趟权威采集的产物：宿主链事实 + 已批准 CLI 对象 + argv / 存储契约。
#[derive(Debug, Clone)]
pub(crate) struct OrdinaryCollection {
    pub host: HostFacts,
    pub cli: Option<ApprovedCli>,
    pub argv: Option<ArgvContract>,
    pub storage: Option<StorageContract>,
    pub key: ProbeCacheKey,
    pub unavailable: Option<ProbeUnavailable>,
    /// 本次实测代际与调用方传入的代际不一致（此时其余字段全部保守）。
    pub generation_changed: bool,
    /// 本次冷探针的失败原因（仅本次请求；`None` = 未跑冷探针或已成功）。
    cold_failure: Option<ColdFailure>,
}

/// 已完整探明的安装代际（只缓存「摘要 + 两条声明」全部成功的代际）。
#[derive(Debug, Clone)]
struct CachedInstall {
    package_full_name: String,
    stamp: CliObjectStamp,
    rule_version: u32,
    sha256: String,
    cli_version: String,
    argv: ArgvContract,
}

/// 存储信号：`queue_1.sqlite` 主库对象身份戳 + 其 `-wal` 对象身份戳。
///
/// 库处于 WAL 模式时，结构变更先落 WAL：只看主库会在「主库元数据未变、WAL
/// 已变」时误命中。两者任一变化即重读；主库对象缺席 / 身份不可证 ⇒ 无信号。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct StorageSignal {
    main: CliObjectStamp,
    wal: Option<CliObjectStamp>,
}

impl StorageSignal {
    /// 进缓存键的信号文本。
    fn text(&self) -> String {
        fn stamp_text(stamp: &CliObjectStamp) -> String {
            format!(
                "{:08x}:{:016x}:{:016x}:{:016x}",
                stamp.volume_serial, stamp.file_index, stamp.len, stamp.modified
            )
        }
        match &self.wal {
            Some(wal) => format!("{}+wal:{}", stamp_text(&self.main), stamp_text(wal)),
            None => stamp_text(&self.main),
        }
    }
}

/// 读取当前存储信号（主库对象缺席 / 身份不可证 ⇒ `None`）。只取元数据，不读内容。
fn storage_signal_at(
    primitives: &dyn OrdinaryHostPrimitives,
    codex_home: &Path,
) -> Option<StorageSignal> {
    let main = primitives.object_stamp_at(&codex_home.join("queue_1.sqlite"))?;
    let wal = primitives.object_stamp_at(&codex_home.join("queue_1.sqlite-wal"));
    Some(StorageSignal { main, wal })
}

/// 存储契约缓存项（按 Codex 资料根 + 存储信号；**独立于**安装级探针锁）。
struct StorageCache {
    codex_home: PathBuf,
    signal: StorageSignal,
    contract: StorageContract,
}

static STORAGE_CACHE: Mutex<Option<StorageCache>> = Mutex::new(None);
/// 同一时刻只允许一次存储读取（单飞）。读取期间**不持有**全局探针锁。
static STORAGE_READING: Mutex<()> = Mutex::new(());

/// 在飞的冷探针（单飞 + 代际）。
struct InflightProbe {
    generation: u64,
    started: Instant,
}

/// 同一安装代际探失败后的退避。
struct ProbeBackoff {
    package_full_name: String,
    stamp: CliObjectStamp,
    until: Instant,
    failures: u32,
}

struct ProbeState {
    install: Option<CachedInstall>,
    committed_generation: u64,
    inflight: Option<InflightProbe>,
    backoff: Option<ProbeBackoff>,
}

static PROBE_STATE: Mutex<ProbeState> = Mutex::new(ProbeState {
    install: None,
    committed_generation: 0,
    inflight: None,
    backoff: None,
});
static PROBE_READY: Condvar = Condvar::new();

/// 等待在飞冷探针的预算（冷探针自身上界 = 流式摘要 + 两条 3s 硬截止声明 + 存储读取）。
const PROBE_WAIT_BUDGET_DEFAULT_MS: u64 = 10_000;
/// 探失败后的退避基数与上限。
const PROBE_BACKOFF_BASE_DEFAULT_MS: u64 = 2_000;
const PROBE_BACKOFF_MAX_MS: u64 = 30_000;

#[cfg(test)]
static PROBE_WAIT_BUDGET_TEST_MS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
#[cfg(test)]
static PROBE_BACKOFF_TEST_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn probe_wait_budget() -> Duration {
    #[cfg(test)]
    let test_ms = PROBE_WAIT_BUDGET_TEST_MS.load(Ordering::SeqCst);
    #[cfg(not(test))]
    let test_ms = 0u64;
    Duration::from_millis(if test_ms == 0 {
        PROBE_WAIT_BUDGET_DEFAULT_MS
    } else {
        test_ms
    })
}

fn probe_backoff_base() -> Duration {
    #[cfg(test)]
    let test_ms = PROBE_BACKOFF_TEST_MS.load(Ordering::SeqCst);
    #[cfg(not(test))]
    let test_ms = 0u64;
    Duration::from_millis(if test_ms == 0 {
        PROBE_BACKOFF_BASE_DEFAULT_MS
    } else {
        test_ms
    })
}

fn lock_probe_state() -> std::sync::MutexGuard<'static, ProbeState> {
    PROBE_STATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 测试：设置等待在飞探针的预算（毫秒；`0` = 恢复默认）。
#[cfg(test)]
pub(crate) fn set_probe_wait_budget_for_test(ms: u64) {
    PROBE_WAIT_BUDGET_TEST_MS.store(ms, Ordering::SeqCst);
}

/// 测试：设置探针失败后的退避基数（毫秒；`None` = 恢复默认）。
#[cfg(test)]
pub(crate) fn set_probe_backoff_for_test(base_ms: Option<u64>) {
    PROBE_BACKOFF_TEST_MS.store(base_ms.unwrap_or(0), Ordering::SeqCst);
}

/// 测试：清空探测缓存 / 单飞 / 退避（用例之间隔离；生产不调用）。
#[cfg(test)]
pub(crate) fn reset_probe_cache_for_test() {
    let mut state = lock_probe_state();
    *state = ProbeState {
        install: None,
        committed_generation: 0,
        inflight: None,
        backoff: None,
    };
    drop(state);
    *STORAGE_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    PROBE_READY.notify_all();
}

/// 廉价前置的结论：宿主已证 + 官方包族 + 安装根 + 文件身份 + CLI 已受控打开。
///
/// `opened` 是廉价前置受控打开的**同一个**句柄：冷探针的摘要与身份戳复核都
/// 只从它取得（不重新打开），廉价前置与摘要之间不存在「换对象」窗口。热命中 /
/// 未启动探针时随本值一起释放。
struct CheapHost {
    probed: ProbedHost,
    opened: OpenedCli,
}

/// 廉价前置拒绝的原因（全部未证；零 CLI 执行、零摘要）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CheapRefusal {
    HostUnproven,
    FamilyMismatch,
    CliOutsidePackage,
}

impl CheapHost {
    fn generation(&self) -> String {
        format!(
            "{}:{}:{}",
            self.probed.package_full_name, self.probed.pid, self.probed.created
        )
    }

    /// 本次受控打开的 CLI 路径。
    fn cli_path(&self) -> &Path {
        &self.opened.path
    }

    /// 本次受控打开句柄上的身份戳。
    fn stamp(&self) -> CliObjectStamp {
        self.opened.stamp
    }

    /// 热命中判据：同一安装代际（包全名 + CLI 身份戳 + 规则代际）。
    fn matches(&self, cached: &CachedInstall) -> bool {
        cached.package_full_name == self.probed.package_full_name
            && cached.stamp == self.stamp()
            && cached.rule_version == CONTRACT_RULE_VERSION
    }
}

/// 单趟**廉价前置**：进程快照 → 主宿主 → 单句柄核验 → 官方包族 → 安装根 →
/// 文件身份 → 受控打开 CLI 取身份戳并**持有**。零 CLI 执行、零摘要。
fn cheap_pass(primitives: &dyn OrdinaryHostPrimitives) -> Result<CheapHost, CheapRefusal> {
    let probed = match primitives.observe_host() {
        HostObservation::Unique(host) => host,
        // 0 个官方宿主 / 多主进程 / 身份不可证：都不猜。
        HostObservation::Missing | HostObservation::Ambiguous => {
            return Err(CheapRefusal::HostUnproven)
        }
    };
    let Some(install_root) = primitives.install_root(&probed.package_full_name) else {
        return Err(CheapRefusal::HostUnproven);
    };
    // **官方身份先于任何 CLI 执行**：包族 / Bundle ID 必须逐字等于当前平台官方身份。
    if !is_official_host_family(&probed.package_family) {
        return Err(CheapRefusal::FamilyMismatch);
    }
    // 宿主映像必须是包内那份（句柄身份，不是字符串比较）。
    #[cfg(windows)]
    let expected_exe = install_root.join("app").join("ChatGPT.exe");
    #[cfg(target_os = "macos")]
    let Some(expected_exe) = macos_bundle_executable(&install_root) else {
        return Err(CheapRefusal::HostUnproven);
    };
    if !primitives.same_file_identity(&probed.image, &expected_exe) {
        return Err(CheapRefusal::HostUnproven);
    }
    let Some(opened) = primitives.open_cli(&install_root) else {
        return Err(CheapRefusal::CliOutsidePackage);
    };
    Ok(CheapHost { probed, opened })
}

/// 冷探针失败原因：决定调用方给「宿主未证」还是「同包 CLI 未证」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ColdFailure {
    /// 摘要之前宿主复核不通过（换实例 / 换包 / 非官方包族）。
    HostChanged,
    /// 宿主未变，但 CLI 摘要、身份戳复核或两条声明探针未证。
    CliUnproven,
}

/// 冷探针结论（摘要 + 两条声明全部成功才成立）。
#[derive(Debug, Clone)]
struct ColdInstall {
    sha256: String,
    cli_version: String,
    argv: ArgvContract,
}

/// 本探针代际是否仍是当前代际：已被更新代际接管（在飞席位换人或已有更新
/// 代际提交）的过期探针必须立刻停手。
fn probe_generation_current(generation: u64) -> bool {
    let state = lock_probe_state();
    let current = state
        .inflight
        .as_ref()
        .map(|flight| flight.generation)
        .unwrap_or(state.committed_generation);
    let committed = state.committed_generation;
    drop(state);
    generation >= committed && current == generation
}

/// 声明探针的**执行许可**（真实互斥，不靠时间估计）。
///
/// 一次声明执行（`--version` 或 `queue --help`）在持有本锁的整个临界区内完成：
/// 进入后先复核席位，再启动子进程并等它退出，最后才释放。因此任意时刻至多一条
/// 声明进程——旧代即使在代际检查之后被抢占，也必须先拿到同一许可才能执行，而
/// 拿到时会看到席位已变并停手。
static CLI_PERMIT: Mutex<()> = Mutex::new(());

/// 在声明执行许可内跑一次声明探针（等待有界；等不到即按不可证处理）。
///
/// 许可覆盖的是「一次声明进程从启动到**已确认退出**」的整段，而不只是同步调用
/// 的生命周期：执行前后都检查共享执行器的「后台回收登记」，只有登记为空才放行。
/// 子进程已在同步窗口内确认退出时该检查零开销；仅在确有后台回收时才做**有界**
/// 等待，等不到 ⇒ 本次声明不可证（返回 `None`，调用方进入退避）。
fn with_cli_permit<T>(generation: u64, work: impl FnOnce() -> Option<T>) -> Option<T> {
    let deadline = Instant::now()
        + Duration::from_millis(crate::remote::codex_native_queue::NQ_CLI_PROBE_TIMEOUT_MS + 250);
    let _guard = loop {
        match CLI_PERMIT.try_lock() {
            Ok(guard) => break guard,
            Err(std::sync::TryLockError::Poisoned(poisoned)) => break poisoned.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                if Instant::now() >= deadline {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    };
    // 拿到许可后**重新**核对席位：等许可期间可能已被接管。
    if !probe_generation_current(generation) {
        return None;
    }
    // 进入前清退窗：若上一代还有声明进程在后台收尾，先让它退出，再开始新的。
    if !cli_reap_quiet() {
        return None;
    }
    let result = work();
    // 退出后清退窗：确认本次子进程已真实退出，才允许释放许可。
    if !cli_reap_quiet() {
        return None;
    }
    result
}

/// 等待「后台回收已清空」：只在**确实存在**未确认退出的回收时才等待。
///
/// 正常路径（子进程已在同步窗口内确认退出）计数为 0，直接返回 `true`，不引入
/// 任何固定延迟。存在回收时按有界窗口等待它归零；窗口耗尽仍为正 ⇒ 不可证。
fn cli_reap_quiet() -> bool {
    /// 等待后台回收收敛的上界（kill + wait 通常远快于此）。
    const REAP_WAIT: Duration = Duration::from_millis(120);
    if detached_reapers() == 0 {
        return true;
    }
    let deadline = Instant::now() + REAP_WAIT;
    while Instant::now() < deadline {
        if detached_reapers() == 0 {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    detached_reapers() == 0
}

/// 当前仍在后台收尾、**尚未确认退出**的 CLI 子进程数
/// （共享执行器登记，见 `codex_native_queue::host_probe_kernel::DETACHED_CLI_REAPERS`）。
fn detached_reapers() -> u64 {
    #[cfg(windows)]
    {
        crate::remote::codex_native_queue::host_probe_kernel::DETACHED_CLI_REAPERS
            .load(std::sync::atomic::Ordering::SeqCst)
    }
    #[cfg(not(windows))]
    {
        0
    }
}

/// 读取 `<bundle>/Contents/Info.plist` 中的 XML `<string>` 键值（禁符号链接）。
#[cfg(target_os = "macos")]
fn read_macos_info_plist_value(bundle: &Path, key: &str) -> Option<String> {
    let contents_dir = bundle.join("Contents");
    let contents_meta = std::fs::symlink_metadata(&contents_dir).ok()?;
    if contents_meta.file_type().is_symlink() || !contents_meta.is_dir() {
        return None;
    }
    let plist_path = contents_dir.join("Info.plist");
    let plist_meta = std::fs::symlink_metadata(&plist_path).ok()?;
    if plist_meta.file_type().is_symlink() || !plist_meta.is_file() {
        return None;
    }
    let text = std::fs::read_to_string(&plist_path).ok()?;
    crate::services::codex_desktop_ipc::transport::unix::plist_value(&text, key)
}

/// 解析官方 `.app` 包的主可执行文件路径（优先 `Info.plist` 的 `CFBundleExecutable`，
/// 缺失时仅在 `Contents/MacOS/ChatGPT` 存在且为普通非符号链接文件时兜底；禁止硬编码 `Codex.app` / `ChatGPT.exe`）。
#[cfg(target_os = "macos")]
fn macos_bundle_executable(bundle: &Path) -> Option<PathBuf> {
    let macos_dir = bundle.join("Contents").join("MacOS");
    if let Some(exe_name) = read_macos_info_plist_value(bundle, "CFBundleExecutable") {
        let trimmed = exe_name.trim();
        if trimmed.is_empty()
            || trimmed == "."
            || trimmed == ".."
            || trimmed.contains('/')
            || trimmed.contains('\\')
        {
            return None;
        }
        return Some(macos_dir.join(trimmed));
    }
    let fallback = macos_dir.join("ChatGPT");
    let meta = std::fs::symlink_metadata(&fallback).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return None;
    }
    Some(fallback)
}

/// 过滤 macOS 进程：仅接受 `<bundle>/Contents/MacOS/<executable>` 主进程，
/// 拒绝 `/Helpers/`、`/Frameworks/` 以及带 `--type=...` 参数的渲染/辅助子进程。
#[cfg(target_os = "macos")]
fn macos_official_host_filter(exe: &Path, cmd_args: &[std::ffi::OsString]) -> Option<PathBuf> {
    let exe_str = exe.to_string_lossy();
    if exe_str.contains("/Helpers/") || exe_str.contains("/Frameworks/") {
        return None;
    }
    if cmd_args
        .iter()
        .any(|arg| arg.to_string_lossy().starts_with("--type="))
    {
        return None;
    }
    let bundle = crate::services::codex_desktop_ipc::transport::unix::app_bundle_prefix(&exe_str)?;
    let expected_parent = bundle.join("Contents").join("MacOS");
    if exe.parent() != Some(expected_parent.as_path()) {
        return None;
    }
    Some(bundle)
}

/// POSIX 同文件身份判定：以 `O_RDONLY | O_NOFOLLOW | O_CLOEXEC` 打开双方，
/// 拒绝符号链接/目录，并比较 `(u64::from(st_dev as u32), st_ino)`。
#[cfg(target_os = "macos")]
fn same_file_identity_posix(image: &Path, expected: &Path) -> bool {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let open_regular = |path: &Path| -> Option<(u64, u64)> {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(path)
            .ok()?;
        let meta = file.metadata().ok()?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return None;
        }
        let ino = meta.ino();
        if ino == 0 {
            return None;
        }
        Some((u64::from(meta.dev() as u32), ino))
    };
    let Some(a) = open_regular(image) else {
        return false;
    };
    let Some(b) = open_regular(expected) else {
        return false;
    };
    a == b
}

/// 在官方 macOS `.app` 包内定位并受控打开原生 Mach-O CLI（拒绝 `bin/codex` shell 脚本）。
#[cfg(target_os = "macos")]
fn open_macos_cli_in_bundle(install_root: &Path) -> Option<OpenedCli> {
    use std::os::unix::fs::OpenOptionsExt;
    let path =
        crate::remote::codex_native_queue_macos::macos_native_cli_in_bundle(install_root).ok()?;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&path)
        .ok()?;
    let stamp = stamp_of_handle(&file)?;
    Some(OpenedCli {
        reader: Box::new(file),
        path,
        stamp,
    })
}

/// 持有已批准的 macOS 原生 CLI 句柄：重校验路径属于官方包内原生 CLI 且身份戳未漂移。
#[cfg(all(not(test), target_os = "macos"))]
fn hold_macos_cli(cli: &ApprovedCli) -> Option<HeldCli> {
    use std::os::unix::fs::OpenOptionsExt;
    let exe_str = cli.path.to_string_lossy();
    let bundle = crate::services::codex_desktop_ipc::transport::unix::app_bundle_prefix(&exe_str)?;
    let resolved =
        crate::remote::codex_native_queue_macos::macos_native_cli_in_bundle(&bundle).ok()?;
    if resolved != cli.path {
        return None;
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&cli.path)
        .ok()?;
    let stamp = stamp_of_handle(&file)?;
    if stamp != cli.stamp {
        return None;
    }
    Some(HeldCli {
        reader: Box::new(file),
    })
}

/// 扫描运行中的 macOS 官方 Codex 主进程（`CFBundleIdentifier == "com.openai.codex"`
/// 且 `TeamIdentifier == "2DC432GLL2"`，不硬编码 `ChatGPT.app` / `Codex.app`）。
#[cfg(all(not(test), target_os = "macos"))]
const MACOS_HOST_SCAN_CACHE_TTL: Duration = Duration::from_millis(2000);

#[cfg(all(not(test), target_os = "macos"))]
fn macos_host_scan_cache() -> &'static Mutex<Option<(Instant, Vec<(ProbedHost, PathBuf)>)>> {
    static CACHE: std::sync::OnceLock<Mutex<Option<(Instant, Vec<(ProbedHost, PathBuf)>)>>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

#[cfg(all(not(test), target_os = "macos"))]
fn macos_pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}

#[cfg(all(not(test), target_os = "macos"))]
fn scan_macos_official_hosts() -> Vec<(ProbedHost, PathBuf)> {
    if let Ok(cache) = macos_host_scan_cache().lock() {
        if let Some((at, entries)) = cache.as_ref() {
            if at.elapsed() < MACOS_HOST_SCAN_CACHE_TTL
                && entries.iter().all(|(host, _)| macos_pid_alive(host.pid))
            {
                return entries.clone();
            }
        }
    }
    let matches = scan_macos_official_hosts_uncached();
    if let Ok(mut cache) = macos_host_scan_cache().lock() {
        *cache = Some((Instant::now(), matches.clone()));
    }
    matches
}

#[cfg(all(not(test), target_os = "macos"))]
fn scan_macos_official_hosts_uncached() -> Vec<(ProbedHost, PathBuf)> {
    use crate::remote::codex_native_queue_macos as macos_cli;
    use crate::services::codex_desktop_ipc::transport::unix as ipc_unix;
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

    let mut sys = System::new();
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing()
            .with_exe(UpdateKind::Always)
            .with_cmd(UpdateKind::Always),
    );
    let mut matches: Vec<(ProbedHost, PathBuf)> = Vec::new();
    for (pid, process) in sys.processes() {
        let Some(exe) = process.exe() else {
            continue;
        };
        let Some(bundle) = macos_official_host_filter(exe, process.cmd()) else {
            continue;
        };
        if !ipc_unix::is_official_codex_bundle(&bundle) {
            continue;
        }
        if macos_cli::verify_official_bundle_signature(&bundle).is_err() {
            continue;
        }
        let Some(expected_exe) = macos_bundle_executable(&bundle) else {
            continue;
        };
        if !same_file_identity_posix(exe, &expected_exe) {
            continue;
        }
        let version = read_macos_info_plist_value(&bundle, "CFBundleShortVersionString")
            .or_else(|| read_macos_info_plist_value(&bundle, "CFBundleVersion"))
            .unwrap_or_else(|| "unknown".to_string());
        matches.push((
            ProbedHost {
                pid: pid.as_u32(),
                image: exe.to_path_buf(),
                package_family: OFFICIAL_MACOS_BUNDLE_ID.to_string(),
                // 使用 `_` 分隔以兼容 `grant_from_collection` 的 `full.split('_').nth(1)` 版本提取。
                package_full_name: format!("{OFFICIAL_MACOS_BUNDLE_ID}_{version}"),
                created: process.start_time(),
            },
            bundle,
        ));
    }
    matches
}

/// 对外暴露的 macOS 唯一官方宿主身份（供对账 `reconciliation_host_facts` 复用）。
/// 仅当存活的官方 `com.openai.codex` + `TeamIdentifier == 2DC432GLL2` 主进程唯一时返回。
#[cfg(all(not(test), target_os = "macos"))]
pub(crate) fn probe_macos_unique_host_identity() -> Option<(u32, String, u64)> {
    let mut matches = scan_macos_official_hosts();
    if matches.len() == 1 {
        let host = matches.remove(0).0;
        Some((host.pid, host.package_full_name, host.created))
    } else {
        None
    }
}

#[cfg(all(not(test), target_os = "macos"))]
impl OrdinaryHostPrimitives for KernelPrimitives {
    fn observe_host(&self) -> HostObservation {
        let mut matches = scan_macos_official_hosts();
        match matches.len() {
            0 => HostObservation::Missing,
            1 => HostObservation::Unique(matches.remove(0).0),
            _ => HostObservation::Ambiguous,
        }
    }

    fn install_root(&self, package_full_name: &str) -> Option<PathBuf> {
        let mut matches: Vec<PathBuf> = scan_macos_official_hosts()
            .into_iter()
            .filter(|(host, _)| host.package_full_name == package_full_name)
            .map(|(_, bundle)| bundle)
            .collect();
        if matches.len() == 1 {
            return Some(matches.remove(0));
        }
        None
    }

    fn same_file_identity(&self, image: &Path, expected: &Path) -> bool {
        same_file_identity_posix(image, expected)
    }

    fn open_cli(&self, install_root: &Path) -> Option<OpenedCli> {
        open_macos_cli_in_bundle(install_root)
    }

    fn object_stamp_at(&self, path: &Path) -> Option<CliObjectStamp> {
        stamp_at_path(path)
    }

    fn hold_cli(&self, cli: &ApprovedCli) -> Option<HeldCli> {
        hold_macos_cli(cli)
    }

    fn run_cli(&self, cli: &Path, args: &[&str], timeout_ms: u64) -> Option<CliRunOutput> {
        let output = crate::remote::codex_native_queue_macos::run_bounded_streams(
            cli,
            args,
            Duration::from_millis(timeout_ms),
            256 * 1024,
        )
        .ok()?;
        if output.timed_out {
            return None;
        }
        let exit_code = output.status_code?;
        Some(CliRunOutput {
            exit_code,
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    fn read_storage_contract(&self, codex_home: &Path) -> Option<StorageContract> {
        read_queue_storage_contract(codex_home)
    }
}

/// 冷探针：**同一持有句柄**流式摘要 → 复核身份戳 → `--version` 一次 →
/// `queue --help` 一次。
///
/// 句柄由廉价前置受控打开并持有（不重新打开，两次打开之间的替换窗口因此不存在）。
/// 任一失败 ⇒ `None`。身份戳复核失败时不执行任何声明探针。自身的有界性由两条
/// 声明探针的硬截止（各 `NQ_CLI_PROBE_TIMEOUT_MS`）保证；调用方的等待另有预算。
fn cold_probe(
    primitives: &dyn OrdinaryHostPrimitives,
    cheap: &mut CheapHost,
    generation: u64,
) -> Result<ColdInstall, ColdFailure> {
    // 摘要之前再观测一次宿主：廉价前置与摘要之间换代（换实例 / 换包）时，
    // 不得用旧宿主的结论去执行声明探针。这里只核宿主身份，不再打开 CLI
    // （句柄已在廉价前置受控持有，打开次数与替换窗口都不增加）。
    match primitives.observe_host() {
        HostObservation::Unique(host)
            if host.pid == cheap.probed.pid
                && host.created == cheap.probed.created
                && host.package_full_name == cheap.probed.package_full_name
                && is_official_host_family(&host.package_family) => {}
        _ => return Err(ColdFailure::HostChanged),
    }
    let sha256 = sha256_of_reader(&mut *cheap.opened.reader).ok_or(ColdFailure::CliUnproven)?;
    // 读中替换 ⇒ 身份未证：不执行任何声明探针。
    if cheap.opened.reader.restamp() != Some(cheap.opened.stamp) {
        return Err(ColdFailure::CliUnproven);
    }
    let path = cheap.opened.path.clone();
    let timeout = crate::remote::codex_native_queue::NQ_CLI_PROBE_TIMEOUT_MS;
    // 声明探针一律在**执行许可**内跑：许可持有到子进程退出，进入时复核席位。
    let version = with_cli_permit(generation, || {
        primitives.run_cli(&path, &["--version"], timeout)
    })
    .ok_or(ColdFailure::CliUnproven)?;
    if version.exit_code != 0 {
        return Err(ColdFailure::CliUnproven);
    }
    let cli_version = first_version_token(&version.stdout)
        .or_else(|| first_version_token(&version.stderr))
        .ok_or(ColdFailure::CliUnproven)?;
    let help = with_cli_permit(generation, || {
        primitives.run_cli(&path, &["queue", "--help"], timeout)
    })
    .ok_or(ColdFailure::CliUnproven)?;
    if help.exit_code != 0 {
        return Err(ColdFailure::CliUnproven);
    }
    let argv = parse_queue_usage(&help.stdout).ok_or(ColdFailure::CliUnproven)?;
    Ok(ColdInstall {
        sha256,
        cli_version,
        argv,
    })
}

/// 同一安装代际是否仍在失败退避期内。
fn in_backoff(state: &ProbeState, cheap: &CheapHost) -> bool {
    state.backoff.as_ref().is_some_and(|backoff| {
        backoff.package_full_name == cheap.probed.package_full_name
            && backoff.stamp == cheap.stamp()
            && Instant::now() < backoff.until
    })
}

/// 探针收尾：按是否仍占席位决定提交还是静默退出。
///
/// 只有仍占着在飞席位的代际才有权写缓存 / 退避；被更新代际接管的旧代
/// **不提交、不授权**，其请求按探针暂不可用返回。
fn finish_probe(
    primitives: &dyn OrdinaryHostPrimitives,
    cheap: &CheapHost,
    codex_home: Option<&Path>,
    generation: u64,
    cold: Result<ColdInstall, ColdFailure>,
) -> OrdinaryCollection {
    let mut state = lock_probe_state();
    let owns_seat = state.inflight.as_ref().map(|flight| flight.generation) == Some(generation);
    if !owns_seat {
        drop(state);
        PROBE_READY.notify_all();
        return compose_with_storage(
            primitives,
            cheap,
            None,
            codex_home,
            Some(ProbeUnavailable::InFlight),
        );
    }
    state.inflight = None;
    state.committed_generation = generation;
    match cold.clone() {
        Ok(install) => {
            state.install = Some(CachedInstall {
                package_full_name: cheap.probed.package_full_name.clone(),
                stamp: cheap.stamp(),
                rule_version: CONTRACT_RULE_VERSION,
                sha256: install.sha256,
                cli_version: install.cli_version,
                argv: install.argv,
            });
            state.backoff = None;
        }
        Err(_) => {
            let failures = state
                .backoff
                .as_ref()
                .filter(|backoff| {
                    backoff.package_full_name == cheap.probed.package_full_name
                        && backoff.stamp == cheap.stamp()
                })
                .map(|backoff| backoff.failures + 1)
                .unwrap_or(1);
            let multiplier = 1u32
                .checked_shl(failures.saturating_sub(1).min(16))
                .unwrap_or(u32::MAX);
            let delay = probe_backoff_base()
                .saturating_mul(multiplier)
                .min(Duration::from_millis(PROBE_BACKOFF_MAX_MS));
            state.backoff = Some(ProbeBackoff {
                package_full_name: cheap.probed.package_full_name.clone(),
                stamp: cheap.stamp(),
                until: Instant::now() + delay,
                failures,
            });
        }
    }
    // 本次冷探针失败 ⇒ 本请求**不得**从历史成功缓存恢复授权：那会让一次真实的
    // 现测失败被旧缓存掩盖。同一安装键的成功缓存同时失效（下次必须重探）。
    let failed = cold.is_err();
    if failed
        && state
            .install
            .as_ref()
            .is_some_and(|cached| cheap.matches(cached))
    {
        state.install = None;
    }
    let install = if failed {
        None
    } else {
        state
            .install
            .as_ref()
            .filter(|cached| cheap.matches(cached))
            .cloned()
    };
    drop(state);
    PROBE_READY.notify_all();
    let mut collection = compose_with_storage(primitives, cheap, install, codex_home, None);
    // 本次冷探针的失败原因只对本次请求可见（不缓存、不跨代传染）。
    collection.cold_failure = cold.err();
    collection
}

/// 组装并在**给了资料根**时补存储契约（在全局探针锁之外读取）。
///
/// 授予路径传 `None`（不付读取代价）；观测事实路径传 `Some`（需要结构契约）。
fn compose_with_storage(
    primitives: &dyn OrdinaryHostPrimitives,
    cheap: &CheapHost,
    install: Option<CachedInstall>,
    codex_home: Option<&Path>,
    unavailable: Option<ProbeUnavailable>,
) -> OrdinaryCollection {
    let observed = codex_home.and_then(|root| storage_observe(primitives, root));
    let storage = observed.as_ref().and_then(|item| item.contract.clone());
    let signal = observed.as_ref().map(|item| item.signal.text());
    compose_collection(cheap, install, storage, signal, unavailable)
}

/// 存储契约与它的信号（同一次观测的产物）。
struct StorageObservation {
    signal: StorageSignal,
    contract: Option<StorageContract>,
}

/// 存储契约：按存储信号（主库 + WAL 身份戳）缓存，读取在全局探针锁之外完成。
///
/// **只在需要观测事实时调用**（授予路径不需要存储契约，不得为它付读取代价）。
///
/// 一致性纪律：契约与信号必须是同一次观测的产物，绝不把「旧契约 + 新信号」
/// 拼给调用方。因此每条路径都复采样信号并与契约配对：
///
/// * 无信号（主库对象缺席 / 身份不可证）⇒ 未证：不读取；
/// * 缓存命中且信号未漂移 ⇒ 零读取；
/// * 未命中 ⇒ 单飞读取；读取前后信号必须一致，漂移则在预算内重来（最多 3 次），
///   仍不稳就按未证返回（能力门据此关闭存储能力）；
/// * 等待单飞锁后**重新采样**信号（不沿用等待前的旧信号）。
fn storage_observe(
    primitives: &dyn OrdinaryHostPrimitives,
    codex_home: &Path,
) -> Option<StorageObservation> {
    const ATTEMPTS: usize = 3;
    for _ in 0..ATTEMPTS {
        let before = storage_signal_at(primitives, codex_home)?;
        let lookup = |wanted: &StorageSignal| {
            STORAGE_CACHE
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .as_ref()
                .filter(|cached| cached.codex_home == codex_home && cached.signal == *wanted)
                .map(|cached| cached.contract.clone())
        };
        if let Some(hit) = lookup(&before) {
            // 命中后复采样：等待期间信号变了，这份契约就不属于当前信号。
            if storage_signal_at(primitives, codex_home).as_ref() == Some(&before) {
                return Some(StorageObservation {
                    signal: before,
                    contract: Some(hit),
                });
            }
            continue;
        }
        let _single_flight = STORAGE_READING
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // 等到单飞锁后**重新采样**：不沿用等待前的旧信号。
        let before = storage_signal_at(primitives, codex_home)?;
        if let Some(hit) = lookup(&before) {
            if storage_signal_at(primitives, codex_home).as_ref() == Some(&before) {
                return Some(StorageObservation {
                    signal: before,
                    contract: Some(hit),
                });
            }
            continue;
        }
        let contract = primitives.read_storage_contract(codex_home);
        // 读取前后信号必须一致；漂移 ⇒ 本轮结论作废（不返回、不入缓存），重来。
        if storage_signal_at(primitives, codex_home).as_ref() != Some(&before) {
            continue;
        }
        if let Some(read) = contract.as_ref() {
            *STORAGE_CACHE
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(StorageCache {
                codex_home: codex_home.to_path_buf(),
                signal: before,
                contract: read.clone(),
            });
        }
        return Some(StorageObservation {
            signal: before,
            contract,
        });
    }
    // 预算内始终不稳：本次存储能力按未证处理（不返回任何可能已过期的契约）。
    None
}

fn compose_collection(
    cheap: &CheapHost,
    install: Option<CachedInstall>,
    storage: Option<StorageContract>,
    storage_signal: Option<String>,
    unavailable: Option<ProbeUnavailable>,
) -> OrdinaryCollection {
    OrdinaryCollection {
        host: HostFacts {
            unique_host: true,
            package_full_name: Some(cheap.probed.package_full_name.clone()),
            package_family_name: Some(cheap.probed.package_family.clone()),
            cli_in_package: true,
            cli_identity_proven: install.is_some(),
            host_alive_and_appx_verified: true,
            cli_version: install.as_ref().map(|item| item.cli_version.clone()),
            cli_sha256: install.as_ref().map(|item| item.sha256.clone()),
        },
        cli: install.as_ref().map(|item| ApprovedCli {
            path: cheap.cli_path().to_path_buf(),
            stamp: cheap.stamp(),
            sha256: item.sha256.clone(),
        }),
        argv: install.as_ref().map(|item| item.argv.clone()),
        storage,
        key: ProbeCacheKey {
            package_full_name: Some(cheap.probed.package_full_name.clone()),
            host_generation: Some(cheap.generation()),
            cli_identity: Some((
                u64::from(cheap.stamp().volume_serial),
                cheap.stamp().file_index,
            )),
            cli_len: Some(cheap.stamp().len),
            cli_mtime: Some(cheap.stamp().modified),
            storage_signal,
            rule_generation: CONTRACT_RULE_VERSION,
        },
        unavailable,
        generation_changed: false,
        cold_failure: None,
    }
}

/// 未证采集：宿主链与契约全部为保守值（零 CLI 执行）。
fn unproven_collection() -> OrdinaryCollection {
    OrdinaryCollection {
        host: HostFacts::default(),
        cli: None,
        argv: None,
        storage: None,
        key: ProbeCacheKey {
            package_full_name: None,
            host_generation: None,
            cli_identity: None,
            cli_len: None,
            cli_mtime: None,
            storage_signal: None,
            rule_generation: CONTRACT_RULE_VERSION,
        },
        unavailable: None,
        generation_changed: false,
        cold_failure: None,
    }
}

/// 单趟权威采集（含安装级缓存、单飞重探、有界等待、失败退避与代际丢弃）。
///
/// * 每次调用（含每次从等待中醒来）都重新做廉价前置（宿主 / 包族 / 安装根 /
///   文件身份 / CLI 身份戳）：等待期间宿主或 CLI 对象变了，不得带着旧事实继续；
/// * 安装代际（包全名 + CLI 身份戳 + 规则代际）热命中 ⇒ 零 CLI 执行、零摘要；
/// * 存储契约只在给了 `codex_home` 时读取（授予路径传 `None`，不为它付代价）；
/// * 单飞：同一时刻至多一个冷探针；在飞探针期间旧结果不授权新写，等待有界；
/// * 失去席位（被更新代际接管）的探针**不提交、不授权**，其请求按探针暂不可用
///   返回；接管后新一代须等旧代的声明探针收敛（硬截止 ≤ 3s）才启动自己的声明
///   探针，任意时刻至多一条声明进程。
pub(crate) fn collect(
    primitives: &dyn OrdinaryHostPrimitives,
    codex_home: Option<&Path>,
    expected_generation: Option<&str>,
) -> OrdinaryCollection {
    let deadline = Instant::now() + probe_wait_budget();
    loop {
        let mut cheap = match cheap_pass(primitives) {
            Ok(cheap) => cheap,
            Err(_) => return unproven_collection(),
        };
        // 传入的宿主代际必须与本次实采一致：廉价前置后立即核对，不一致零 CLI 执行。
        if expected_generation.is_some_and(|expected| expected != cheap.generation()) {
            let mut changed = unproven_collection();
            changed.generation_changed = true;
            return changed;
        }
        let mut state = lock_probe_state();
        let in_flight = state
            .inflight
            .as_ref()
            .map(|flight| (flight.generation, flight.started + probe_wait_budget()));
        if let Some((superseded, flight_deadline)) = in_flight {
            if Instant::now() < flight_deadline {
                // 重探期间旧结果不得授权新写：有界等待在飞探针。
                let remaining = deadline
                    .min(flight_deadline)
                    .saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    drop(state);
                    return compose_with_storage(
                        primitives,
                        &cheap,
                        None,
                        codex_home,
                        Some(ProbeUnavailable::InFlight),
                    );
                }
                let (guard, _) = PROBE_READY
                    .wait_timeout(state, remaining)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                drop(guard);
                // 醒来后回到循环顶重新做廉价前置，不沿用等待前的宿主事实。
                continue;
            }
            // 在飞探针已超预算：视为过期，由本次请求接管。旧代若还在跑声明探针，
            // 会在执行许可内收尾（许可保证任意时刻至多一条声明进程）；新一代进入
            // 声明前须拿到同一许可，并在拿到后复核席位。
            let _superseded = superseded;
        } else if let Some(cached) = state
            .install
            .as_ref()
            .filter(|cached| cheap.matches(cached))
            .cloned()
        {
            // 热命中：同一安装代际且没有在飞探针（重探期间旧结果不授权新写）。
            drop(state);
            return compose_with_storage(primitives, &cheap, Some(cached), codex_home, None);
        } else if in_backoff(&state, &cheap) {
            drop(state);
            return compose_with_storage(
                primitives,
                &cheap,
                None,
                codex_home,
                Some(ProbeUnavailable::Backoff),
            );
        }
        let generation =
            crate::remote::ordinary_dev_native_send::capability::next_probe_generation();
        state.inflight = Some(InflightProbe {
            generation,
            started: Instant::now(),
        });
        drop(state);
        let cold = cold_probe(primitives, &mut cheap, generation);
        return finish_probe(primitives, &cheap, codex_home, generation, cold);
    }
}

/// 当前生效的原语：生产恒为内核原语；测试未注入 = 零真实 IO 的空原语。
fn with_primitives<T>(work: impl FnOnce(&dyn OrdinaryHostPrimitives) -> T) -> T {
    #[cfg(test)]
    {
        let injected = test_primitives();
        match injected.as_ref() {
            Some(primitives) => work(primitives.as_ref()),
            None => work(&NoPrimitives),
        }
    }
    #[cfg(not(test))]
    {
        work(&KernelPrimitives)
    }
}

/// 测试：未注入替身时的空原语（官方宿主缺失 ⇒ 一切未证；零真实 IO）。
#[cfg(test)]
struct NoPrimitives;

#[cfg(test)]
impl OrdinaryHostPrimitives for NoPrimitives {
    fn observe_host(&self) -> HostObservation {
        HostObservation::Missing
    }
    fn install_root(&self, _package_full_name: &str) -> Option<PathBuf> {
        None
    }
    fn same_file_identity(&self, _image: &Path, _expected: &Path) -> bool {
        false
    }
    fn open_cli(&self, _install_root: &Path) -> Option<OpenedCli> {
        None
    }
    fn object_stamp_at(&self, _path: &Path) -> Option<CliObjectStamp> {
        None
    }
    fn run_cli(&self, _cli: &Path, _args: &[&str], _timeout_ms: u64) -> Option<CliRunOutput> {
        None
    }
    fn read_storage_contract(&self, _codex_home: &Path) -> Option<StorageContract> {
        None
    }
}

/// 由单趟采集拼装授予。
fn grant_from_collection(
    collection: OrdinaryCollection,
    expected_host_generation: Option<&str>,
) -> Result<HostGrant, GrantRefusal> {
    let Some(approved_cli) = collection.cli.clone() else {
        return Err(match collection.unavailable {
            Some(unavailable) => GrantRefusal::ProbeBusy(unavailable),
            None if collection.generation_changed => GrantRefusal::GenerationChanged,
            // 摘要之前宿主复核失败（换实例 / 换包 / 非官方包族）⇒ 宿主未证。
            None if collection.cold_failure == Some(ColdFailure::HostChanged) => {
                GrantRefusal::HostUnproven
            }
            // 宿主已证，但 CLI 摘要 / 身份戳 / 两条声明探针未证。
            None if collection.cold_failure.is_some() => GrantRefusal::PackageCliUnverified,
            None if collection.host.cli_in_package => GrantRefusal::PackageCliUnverified,
            None => GrantRefusal::HostUnproven,
        });
    };
    let host_generation = collection
        .key
        .host_generation
        .clone()
        .ok_or(GrantRefusal::HostUnproven)?;
    if expected_host_generation.is_some_and(|expected| expected != host_generation) {
        return Err(GrantRefusal::GenerationChanged);
    }
    let package_version = collection
        .host
        .package_full_name
        .as_deref()
        .and_then(|full| full.split('_').nth(1))
        .filter(|value| !value.is_empty())
        .ok_or(GrantRefusal::PackageCliUnverified)?
        .to_string();
    let cli_version = collection
        .host
        .cli_version
        .clone()
        .ok_or(GrantRefusal::PackageCliUnverified)?;
    Ok(HostGrant {
        host_generation,
        package_version,
        cli_version,
        approved_cli,
    })
}

/// 由注入的宿主事实视图拼装授予（仅旧注入夹具；`approved = None` 时按视图派生）。
#[cfg(test)]
fn grant_from_facts(
    facts: &crate::remote::codex_native_queue::NativeQueueHostFacts,
    approved: Option<ApprovedCli>,
) -> Result<HostGrant, GrantRefusal> {
    use crate::remote::codex_native_queue as nq;

    if !facts.host_unique {
        return Err(GrantRefusal::HostUnproven);
    }
    let host_generation = nq::host_generation_of(facts).ok_or(GrantRefusal::HostUnproven)?;
    let package_version = facts
        .package_full_name
        .as_deref()
        .and_then(|full| full.split('_').nth(1))
        .filter(|value| !value.is_empty())
        .ok_or(GrantRefusal::PackageCliUnverified)?
        .to_string();
    let cli_version = facts
        .cli_version
        .clone()
        .filter(|value| !value.is_empty())
        .ok_or(GrantRefusal::PackageCliUnverified)?;
    let approved_cli = match approved {
        Some(cli) => cli,
        None => ApprovedCli {
            path: facts
                .cli_path
                .clone()
                .ok_or(GrantRefusal::PackageCliUnverified)?,
            stamp: CliObjectStamp::default(),
            sha256: facts.cli_sha256.clone().unwrap_or_default(),
        },
    };
    Ok(HostGrant {
        host_generation,
        package_version,
        cli_version,
        approved_cli,
    })
}

#[cfg(test)]
fn check_expected_generation(
    grant: HostGrant,
    expected_host_generation: Option<&str>,
) -> Result<HostGrant, GrantRefusal> {
    match expected_host_generation {
        Some(expected) if expected != grant.host_generation => Err(GrantRefusal::GenerationChanged),
        _ => Ok(grant),
    }
}

/// 当前宿主授予（GET / POST 共用；宿主代际 + 票上冻结的两个版本 + 已批准 CLI 对象）。
///
/// 传入 `expected_host_generation` 时，本次实测代际必须逐字一致，否则拒绝
/// （领票后宿主换代零写拦截）。内核模式为单趟采集：廉价前置后即核对代际，
/// 不一致时零 CLI 执行。
pub(crate) fn current_grant(
    expected_host_generation: Option<&str>,
) -> Result<HostGrant, GrantRefusal> {
    #[cfg(test)]
    {
        if let Some(primitives) = test_primitives() {
            return grant_from_collection(
                collect(primitives.as_ref(), None, expected_host_generation),
                expected_host_generation,
            );
        }
        let facts = crate::remote::codex_native_queue::test_host_facts()
            .ok_or(GrantRefusal::HostUnproven)?;
        let injected = INJECTED_OBSERVATION
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            .and_then(|observation| observation.approved_cli.clone());
        let grant = grant_from_facts(&facts, injected)?;
        check_expected_generation(grant, expected_host_generation)
    }
    #[cfg(not(test))]
    {
        grant_from_collection(
            with_primitives(|primitives| collect(primitives, None, expected_host_generation)),
            expected_host_generation,
        )
    }
}

/// 临发复核已批准 CLI 对象：按路径只读重开并核对身份戳未漂移。
///
/// 同卷同文件号 = 同一对象；长度与最后写入时间也必须一致。任一不符即不可执行。
pub(crate) fn recheck_approved_cli(cli: &ApprovedCli) -> bool {
    #[cfg(test)]
    {
        // 旧注入夹具没有真实对象可核（授予里的身份戳是占位值），不做复核。
        let Some(primitives) = test_primitives() else {
            let _ = cli;
            return true;
        };
        primitives.object_stamp_at(&cli.path) == Some(cli.stamp)
    }
    #[cfg(not(test))]
    {
        with_primitives(|primitives| primitives.object_stamp_at(&cli.path) == Some(cli.stamp))
    }
}

/// 内核模式观测：单趟采集 + 由 `Expected` 派生正式记录契约。
///
/// 返回 `(事实, 同一趟采集批准的 CLI 对象)`。传入的宿主代际必须与本次实采一致
/// （否则零 CLI 执行、整份观测按保守事实返回，调用方据此拒绝）；CLI 对象未批准
/// 时只回宿主链事实（身份未证），不回任何契约。
fn observe_facts_kernel(
    host_generation: &str,
    expected: &crate::remote::codex_native_queue_reader::protocol::Expected,
) -> (ObservedFacts, Option<ApprovedCli>) {
    let collection = with_primitives(|primitives| {
        collect(
            primitives,
            Some(Path::new(&expected.roots.codex_home)),
            Some(host_generation),
        )
    });
    let conservative = ObservedFacts {
        host: HostFacts::default(),
        argv: None,
        storage: None,
        formal: None,
        runtime: RuntimeFacts::default(),
    };
    if collection.key.host_generation.as_deref() != Some(host_generation) {
        return (conservative, None);
    }
    if collection.cli.is_none() {
        let facts = ObservedFacts {
            host: collection.host,
            argv: None,
            storage: None,
            formal: None,
            runtime: RuntimeFacts::default(),
        };
        return (facts, None);
    }
    let facts = ObservedFacts {
        host: collection.host,
        argv: collection.argv,
        storage: collection.storage,
        // 正式记录只认已绑定 reader 的类型化证明（由 `Expected` 派生）。
        formal: formal_contract_from_expected(expected),
        runtime: RuntimeFacts::default(),
    };
    (facts, collection.cli)
}

/// 冻结后受控持有已批准的 CLI 对象（见 [`OrdinaryHostPrimitives::hold_cli`]）。
///
/// 持有句柄上的身份戳必须仍是批准时的那个对象（链路被改 / 读中替换 ⇒ 不可执行）。
/// 测试未注入替身时（旧注入夹具）没有真实对象可持有，返回不持有任何对象的
/// 占位句柄；内核模式与生产一律走原语。
pub(crate) fn hold_approved_cli(cli: &ApprovedCli) -> Option<HeldCli> {
    #[cfg(test)]
    {
        if test_primitives().is_none() {
            // 旧注入夹具：批准对象里的身份戳是占位值，没有真实对象可核。
            return Some(HeldCli {
                reader: Box::new(UnheldObject),
            });
        }
    }
    let held = with_primitives(|primitives| primitives.hold_cli(cli))?;
    (held.reader.restamp()? == cli.stamp).then_some(held)
}

/// 旧注入夹具的占位持有：不对应任何真实文件。
#[cfg(test)]
struct UnheldObject;

#[cfg(test)]
impl std::io::Read for UnheldObject {
    fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
        Ok(0)
    }
}

#[cfg(test)]
impl CliObjectReader for UnheldObject {
    fn restamp(&self) -> Option<CliObjectStamp> {
        None
    }
}

/// 从文本里取首个版本词（`0.177.1` / `0.174.0-alpha.17`）。
pub(crate) fn first_version_token(text: &str) -> Option<String> {
    text.split_whitespace()
        .map(|token| {
            token.trim_matches(|ch: char| !ch.is_ascii_alphanumeric() && ch != '.' && ch != '-')
        })
        .find(|token| {
            let mut parts = token.split('.');
            let is_num = |part: &str| {
                !part.is_empty() && part.chars().next().is_some_and(|c| c.is_ascii_digit())
            };
            is_num(parts.next().unwrap_or(""))
                && is_num(parts.next().unwrap_or(""))
                && parts.next().is_some()
        })
        .map(str::to_string)
}

/// 从 `queue --help` 的 stdout 严格解析 argv 契约。
///
/// 规则（逐项来自**实测**，不靠 `contains` 猜）：
/// * 必须存在唯一一条 `Usage:` 行且以 `queue` 开头；
/// * usage 行里尖括号外的 `--flag` 恰好是 `--thread` 与 `--message` 两个
///   ——出现第三个已消费参数或把二者之一降为可选（`[...]` 内）⇒ 形状已变，不可证；
/// * 两个 flag 都要有 `<VALUE>` 值占位词，且同一 flag 只出现一次；
/// * 禁止参数不得出现在 usage 行。
pub(crate) fn parse_queue_usage(stdout: &str) -> Option<ArgvContract> {
    // 收集**完整的 Usage 语法块**：`Usage:` 起始行 + 紧随其后的缩进续行。
    //
    // 为什么必须含续行：只解析首行会漏掉折行后的额外必填参数（`<ACCOUNT>`）、
    // 重复参数或禁止参数——它们能被折到第二行，而首行仍满足全部条件，最终得到
    // 与正常声明完全相同的契约，F 比对也发现不了。
    //
    // 纪律：块外若还有以 `Usage:` 起始的行 ⇒ 多个 usage ⇒ 不可证；
    // 续行只在「紧跟起始行且以空白缩进」时并入，遇到空行或非缩进行即结束。
    let lines: Vec<&str> = stdout.lines().collect();
    let mut usage_start_indices: Vec<usize> = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if line.trim_start().starts_with("Usage:") {
            usage_start_indices.push(index);
            // 合法性依赖「唯一一条」，多于一条直接拒。
            if usage_start_indices.len() > 1 {
                return None;
            }
        }
    }
    let start = *usage_start_indices.first()?;
    let mut block = lines[start].trim_end().to_string();
    for line in lines.iter().skip(start + 1) {
        // 续行必须缩进且非空；空行或顶格行表示该块结束。
        if line.trim().is_empty() || !line.starts_with([' ', '\t']) {
            break;
        }
        // 顶格的下一段说明（如 `Options:`）不缩进，已在上面拦下。
        block.push(' ');
        block.push_str(line.trim());
    }
    let usage = block.as_str();
    let after_usage = usage.strip_prefix("Usage:").map(str::trim_start)?;
    // **严格语法解析**（不接受任何无法解释的 token）：
    //   Usage: <program> queue --thread <THREAD> --message <TEXT> [OPTIONS]
    //
    // 逐条拒绝（每一条都是「形状已变、不可证」）：
    // * 子命令不是逐字的 `queue`（`dequeue` / `requeue` 都不行）；
    // * 出现 `--flag=<VALUE>` 等号形式（无法与分离传值区分）；
    // * 出现**必需**的额外位置参数（裸 `<ACCOUNT>`）或额外**必需**短选项（`-x`）；
    // * 同一参数重复；
    // * `--thread` / `--message` 之一降为可选（`[...]` 内）；
    // * 出现白名单外的**必需**长参数（含 `--resume` 等禁止参数）。

    // 程序名允许两种形态：无空格 token，或**带引号**的含空格路径
    // （`"C:\Program Files\Codex\codex.exe"`）。后者必须先整体剥离，否则
    // `split_whitespace` 会把路径拆开导致合法帮助被误拒。
    let (program_tokens, rest) = split_program_name(after_usage)?;
    let _ = program_tokens;
    // 可选段里的**非目标**参数（如 `[OPTIONS]` / `[--verbose]`）不参与授权：
    // 它们未被消费，形状变化不影响 `--thread` / `--message` 的语义。
    // 但目标参数自身出现在可选段内仍然拒（见下方 `flag_is_optional`）。
    let (rest_without_optionals, target_block) = strip_optional_segments(rest);
    let _ = rest_without_optionals;
    // 等号形式一律拒（`--thread=<THREAD>` / `--message=<TEXT>`）——只在
    // **目标参数块**上判，避免可选段里的 `[--foo=bar]` 误伤。
    if target_block.contains('=') {
        return None;
    }
    let tokens: Vec<&str> = target_block.split_whitespace().collect();
    // 第一个 token 必须是子命令 `queue`（程序名已在上面剥离）。
    if tokens.is_empty() || tokens[0] != "queue" {
        return None;
    }
    // 从第 2 个 token 开始（tokens[0] 是 `queue`），只允许严格交替的
    // `--thread <X> --message <Y>`。
    let mut required_params: Vec<ArgvParam> = Vec::new();
    let mut index = 1usize;
    while index < tokens.len() {
        let flag = tokens[index];
        // 只接受两个已知长参数，且不得重复。
        if flag != "--thread" && flag != "--message" {
            return None;
        }
        if required_params.iter().any(|param| param.name == flag) {
            return None;
        }
        // 必须有紧邻的 `<VALUE>` 占位词；缺值或值是另一个 flag ⇒ 拒。
        let raw_value = tokens.get(index + 1)?;
        if !raw_value.starts_with('<') || !raw_value.ends_with('>') {
            return None;
        }
        let value_name = raw_value
            .trim_start_matches('<')
            .trim_end_matches('>')
            .trim();
        if value_name.is_empty() {
            return None;
        }
        // 必填性：出现在方括号可选段内 ⇒ 形状已变，不可证。
        if flag_is_optional(usage, flag) {
            return None;
        }
        required_params.push(ArgvParam {
            name: flag.to_string(),
            value_name: value_name.to_ascii_uppercase(),
            required: true,
            // 语义必须与**规范契约 / 登记黄金向量**逐字一致（`thread id` /
            // `message text`）：它进分项摘要与整体 F，剥离 `--` 得到 `thread`
            // 会让「黄金向量登记的证据」与「真实帮助解析出的契约」不匹配。
            semantic: match flag {
                "--thread" => "thread id",
                _ => "message text",
            }
            .to_string(),
        });
        index += 2;
    }
    // 必须恰好两个、且各出现一次（顺序不限，但不得缺项）。
    if required_params.len() != 2
        || !required_params.iter().any(|param| param.name == "--thread")
        || !required_params
            .iter()
            .any(|param| param.name == "--message")
    {
        return None;
    }
    // 按参数名固定排序：`required_params` 进分项摘要与整体 F，不能随帮助文本的
    // 出现顺序变化（同一 CLI 版本换个顺序打印就会算出不同 F）。
    required_params.sort_by(|left, right| left.name.cmp(&right.name));
    // 帮助文本必须能证明这两个参数**存在且带说明**：只有 Usage 行不足以证明
    // argv 契约（可能是别的子命令同名参数，或缺少选项说明的残缺帮助）。
    if !help_declares_option(stdout, "--thread") || !help_declares_option(stdout, "--message") {
        return None;
    }
    let forbidden = ["--resume", "--remote", "--profile", "--strict-config"];
    // 禁止参数出现在**目标参数块**才拒：可选段里的同名参数（如
    // `[--profile <PROFILE>]`）未被消费，形状变化不影响 `--thread` /
    // `--message` 的语义，不得因此误杀整份帮助（计划 Task 3 Step 4.3）。
    if forbidden.iter().any(|flag| target_block.contains(flag)) {
        return None;
    }
    Some(ArgvContract {
        subcommand: "queue".into(),
        required_params,
        forbidden_params: forbidden.iter().map(|flag| flag.to_string()).collect(),
    })
}

/// 帮助文本里是否存在 `--flag` 的**选项说明**（该 flag 出现在 Usage 之外的行，
/// 且该行含非空说明文字）。
///
/// 只认「说明行」：`Options:` 段内以 `--thread <THREAD>` 开头、后接说明的行；
/// 支持 clap `-h`（同行说明）与 `--help`（下一行缩进说明，且非 `-` 开头的新选项）。
/// Usage 行本身不算说明（它只声明语法，不描述语义）。
fn help_declares_option(stdout: &str, flag: &str) -> bool {
    let lines: Vec<&str> = stdout.lines().collect();
    lines.iter().enumerate().any(|(idx, line)| {
        let trimmed = line.trim_start();
        if trimmed.starts_with("Usage:") {
            return false;
        }
        let Some(rest) = trimmed.strip_prefix(flag) else {
            return false;
        };
        // flag 之后必须是参数占位或空白，不能是 `--threads` 之类的更长名字。
        let boundary_ok = rest.is_empty()
            || rest.starts_with(' ')
            || rest.starts_with('<')
            || rest.starts_with('=');
        if !boundary_ok {
            return false;
        }
        // 去掉参数占位（`<THREAD>` / `=<X>`）后必须还有说明文字。
        let mut remainder = rest.trim_start();
        if let Some(after_eq) = remainder.strip_prefix('=') {
            remainder = after_eq.trim_start();
        }
        if remainder.starts_with('<') {
            if let Some(close) = remainder.find('>') {
                remainder = remainder[close + 1..].trim_start();
            }
        }
        // 同行说明文字至少要有两个连续的非空白字符（排除纯分隔线）。
        if remainder.split_whitespace().any(|word| word.len() >= 2) {
            return true;
        }
        // clap `--help` 长帮助格式：选项与占位独占一行，说明文字在紧随其后的缩进行。
        if remainder.is_empty() {
            if let Some(next_line) = lines.get(idx + 1) {
                let next_trimmed = next_line.trim_start();
                let is_indented = next_line.starts_with([' ', '\t']);
                return is_indented
                    && !next_trimmed.is_empty()
                    && !next_trimmed.starts_with('-')
                    && !next_trimmed.starts_with("Usage:")
                    && next_trimmed.split_whitespace().any(|word| word.len() >= 2);
            }
        }
        false
    })
}

/// usage 行中**尖括号之外**出现的全部 `--flag`（去重、保序）。
/// 剥离 `Usage:` 之后的**程序名**，返回 `(程序名, 其余部分)`。
///
/// 允许两种形态：
/// * 无空格单 token（`codex` / `codex.exe` / `C:\Tools\codex.exe`）；
/// * **带引号**的含空格路径（`"C:\Program Files\Codex\codex.exe"`）。
///
/// 后者若不整体剥离，`split_whitespace` 会把路径拆成多个 token，导致合法帮助
/// 被误拒。引号不配对 ⇒ `None`（不可证）。
fn split_program_name(text: &str) -> Option<(String, &str)> {
    let trimmed = text.trim_start();
    if let Some(rest) = trimmed.strip_prefix('"') {
        let close = rest.find('"')?;
        let program = rest[..close].to_string();
        if program.is_empty() {
            return None;
        }
        return Some((program, rest[close + 1..].trim_start()));
    }
    let mut parts = trimmed.splitn(2, char::is_whitespace);
    let program = parts.next()?.to_string();
    if program.is_empty() {
        return None;
    }
    Some((program, parts.next().unwrap_or("").trim_start()))
}

/// 剥离 `[...]` **可选段**，返回 `(原文, 去掉可选段后的目标块)`。
///
/// 语义：可选段里的参数**未被消费**（用户不传也能跑），它们的增删不改变
/// `--thread` / `--message` 的已消费形状，因此不应导致误拒。但目标参数若自己
/// 落在可选段内，由 [`flag_is_optional`] 单独判（必须拒）。
///
/// 括号不配平 ⇒ 两个返回都保留原文（交由后续严格解析拒绝），绝不静默修补。
fn strip_optional_segments(text: &str) -> (String, String) {
    let mut without = String::with_capacity(text.len());
    let mut depth = 0usize;
    for ch in text.chars() {
        match ch {
            '[' => depth += 1,
            ']' => {
                if depth == 0 {
                    // 不配平：保留原文，交给后续解析拒绝。
                    return (text.to_string(), text.to_string());
                }
                depth = depth.saturating_sub(1);
            }
            other => {
                if depth == 0 {
                    without.push(other);
                }
            }
        }
    }
    if depth != 0 {
        return (text.to_string(), text.to_string());
    }
    (
        text.to_string(),
        without.split_whitespace().collect::<Vec<_>>().join(" "),
    )
}

/// 只读列出表列名已移除；本文件的 SQLite 打开仅限 `queue_1.sqlite`（队列存储契约）。
#[allow(dead_code)]
fn usage_flags(usage: &str) -> Vec<String> {
    let chars: Vec<char> = usage.chars().collect();
    let mut flags: Vec<String> = Vec::new();
    let mut index = 0usize;
    let mut in_placeholder = false;
    while index < chars.len() {
        match chars[index] {
            '<' => in_placeholder = true,
            '>' => in_placeholder = false,
            '-' if !in_placeholder && chars.get(index + 1) == Some(&'-') => {
                let start = index;
                index += 2;
                while index < chars.len()
                    && (chars[index].is_ascii_alphanumeric() || chars[index] == '-')
                {
                    index += 1;
                }
                let flag: String = chars[start..index].iter().collect();
                if !flags.contains(&flag) {
                    flags.push(flag);
                }
                continue;
            }
            _ => {}
        }
        index += 1;
    }
    flags
}

/// 该 flag 是否出现在 `[...]` 可选段内。
fn flag_is_optional(usage: &str, flag: &str) -> bool {
    let chars: Vec<char> = usage.chars().collect();
    let mut depth = 0usize;
    for (index, ch) in chars.iter().enumerate() {
        match ch {
            '[' => depth += 1,
            ']' => depth = depth.saturating_sub(1),
            '-' if depth > 0 => {
                let rest: String = chars[index..].iter().collect();
                if rest.starts_with(flag) {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

/// 在帮助文本里找 `--flag <VALUE>` 形式的**值占位词**。
///
/// 只接受尖括号包裹的占位词（`<THREAD>` / `<TEXT>`），且同一 flag 只允许出现一次。
#[allow(dead_code)]
fn required_value_name(stdout: &str, flag: &str) -> Option<String> {
    let mut found: Option<String> = None;
    for line in stdout.lines() {
        let Some(index) = line.find(flag) else {
            continue;
        };
        let rest = line[index + flag.len()..].trim_start();
        let Some(open) = rest.find('<') else { continue };
        let Some(close_rel) = rest[open..].find('>') else {
            continue;
        };
        let value = rest[open + 1..open + close_rel].trim();
        if value.is_empty() {
            continue;
        }
        if found.is_some() {
            // 同一参数出现两次 ⇒ 歧义。
            return None;
        }
        found = Some(value.to_ascii_uppercase());
    }
    found
}

/// `.codex\queue_1.sqlite` 的**只读**结构契约：成功迁移 + 两张表。
///
/// 只读打开（`SQLITE_OPEN_READ_ONLY`），**不创建**任何伴随文件；读不到/结构不符
/// ⇒ `None`（只关闭写侧，不影响正文）。
pub(crate) fn read_queue_storage_contract(codex_home: &std::path::Path) -> Option<StorageContract> {
    let db_path = codex_home.join("queue_1.sqlite");
    // 路径链逐段无重解析点（重解析点属性判定；`is_symlink()` 覆盖不全）。
    if !crate::remote::ordinary_dev_native_send::evidence::path_chain_has_no_reparse(codex_home)
        || !crate::remote::ordinary_dev_native_send::evidence::path_chain_has_no_reparse(&db_path)
    {
        return None;
    }
    let metadata = std::fs::symlink_metadata(&db_path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    let before_stamp = stamp_at_path(&db_path)?;
    // 受控只读打开（受控原语内部已做伴随基线证明与代理 VFS 守门）。
    let (conn, proof) =
        crate::remote::codex_native_queue_identity::open_readonly_guarded_existing(&db_path)
            .ok()?;
    let contract = read_queue_storage_contract_from_conn(&conn);
    // 顺序纪律：先关连接，再释放 proof（pins 必须在连接关闭后 drop）。
    let _ = conn.close();
    proof.release();
    // 读后复核：库文件对象身份必须与打开前一致（读中替换 ⇒ 本次结论不可信）。
    if stamp_at_path(&db_path)? != before_stamp {
        return None;
    }
    contract
}

/// 从已打开的受控只读连接读取迁移表与两张表结构。
fn read_queue_storage_contract_from_conn(conn: &rusqlite::Connection) -> Option<StorageContract> {
    // 迁移表：只取成功迁移（`success = 1`）。
    let mut migrations = Vec::new();
    let mut statement = conn
        .prepare("SELECT version, description, checksum FROM _sqlx_migrations WHERE success = 1 ORDER BY version")
        .ok()?;
    let rows = statement
        .query_map([], |row| {
            Ok(StorageMigration {
                version: row.get::<_, i64>(0)?,
                description: row.get::<_, String>(1)?,
                checksum: row
                    .get::<_, Option<Vec<u8>>>(2)
                    .ok()
                    .flatten()
                    .map(hex_encode),
            })
        })
        .ok()?;
    for row in rows {
        migrations.push(row.ok()?);
    }
    if migrations.is_empty() {
        return None;
    }
    let mut tables = Vec::new();
    for table in ["queued_items", "queued_thread_revisions"] {
        tables.push(read_table_contract(conn, table)?);
    }
    Some(StorageContract { migrations, tables })
}

/// 读一张表的列定义（保持 `pragma table_info` 的列序）。
fn read_table_contract(conn: &rusqlite::Connection, table: &str) -> Option<StorageTable> {
    let mut statement = conn.prepare(&format!("PRAGMA table_info({table})")).ok()?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, i64>(5)?,
            ))
        })
        .ok()?;
    let mut columns = Vec::new();
    for row in rows {
        let (name, column_type, not_null, default_value, primary_key) = row.ok()?;
        columns.push(StorageColumn {
            name,
            column_type: column_type.trim().to_ascii_uppercase(),
            not_null: not_null != 0,
            primary_key: primary_key != 0,
            // 默认值原文进 F（`None` 省略键，与黄金向量形状一致）。
            default_value: default_value.filter(|value| !value.is_empty()),
            // 复合主键顺序进 F（非主键 ⇒ None 省略键）。
            primary_key_order: (primary_key != 0).then_some(primary_key),
        });
    }
    if columns.is_empty() {
        return None;
    }
    Some(StorageTable {
        name: table.to_string(),
        columns,
    })
}

fn hex_encode(bytes: Vec<u8>) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// 正式记录契约：**由已绑定 reader 的类型化证明派生**（Task 3 B1-1）。
///
/// 输入 `Expected` 是读者子进程在**本动作绑定内**产出的证明（state/history/rollout
/// 三对象的路径 + FileId、来源、originator、session_meta 首行对位）。因此：
/// * **不**在父进程重新打开正式库（那会绕过隔离 reader 的边界）；
/// * 列清单 = reader **实际消费**的列（`read_thread_items` 的 SELECT 与
///   `thread_turns` 的 status 查询），逐项固定，改 reader SQL 必须同步改这里；
/// * 来源 / originator 取 `Expected` 的**实测值**（不是规则常量冒充）；
/// * 规则档（事件形状、用户记录规则、完成规则、解析版本）随代码交付。
///
/// 任一必需证明缺失（来源空、originator 不在白名单、history 路径为空等）
/// ⇒ `None`（只关写能力，不影响独立正文）。
pub(crate) fn formal_contract_from_expected(
    expected: &crate::remote::codex_native_queue_reader::protocol::Expected,
) -> Option<FormalContract> {
    // 来源必须是白名单内的实测值（reader 已按 App 来源证明过）。
    let source = expected.source.trim();
    if source.is_empty() || !source_allowlist().iter().any(|item| item == source) {
        return None;
    }
    // originator 同理（reader 侧只允许两个合法原串）。
    let originator = expected.originator.trim();
    if originator.is_empty() || !originator_allowlist().iter().any(|item| item == originator) {
        return None;
    }
    // history 必须**已证存在**：reader 的 `read_messages` 在 `history` 缺席时直接
    // `not_found`（见 `bound.rs` 的 `read_messages`），正文根本读不出来。因此
    // 「已证缺席」不能当作正式记录契约已证——那会把不可读伪装成已证。
    expected.history.file_id.0?;
    // history 路径必须存在（可以是「已证缺席」，但路径文本不能空）。
    if expected.history.path.trim().is_empty() {
        return None;
    }
    // rollout 路径与 session_meta 首行必须对位（reader 已证；这里再核一次形状）。
    if expected.rollout.path.trim().is_empty() || expected.session_meta.id.trim().is_empty() {
        return None;
    }
    Some(FormalContract {
        // reader 实际消费的 state 列（`threads` 索引：id/source/archived/rollout_path）。
        state_columns: vec![
            "archived".into(),
            "id".into(),
            "rollout_path".into(),
            "source".into(),
        ],
        // reader 实际消费的 history 列（`read_thread_items` 的 SELECT +
        // `thread_turns` 的 status 查询；**逐列对照** `bound.rs`，不多不少）。
        history_columns: vec![
            "created_at_ms".into(),
            "item_json".into(),
            "item_type".into(),
            "rollout_ordinal".into(),
            "status".into(),
            "thread_id".into(),
            "turn_id".into(),
        ],
        rollout_event_shapes: rollout_event_shapes(),
        source_allowlist: source_allowlist(),
        // **规范化类别**而不是原串进 F：两个合法原串属于同一获证语义类别
        // （都是「官方 Codex 桌面 App 的正式来源」），各自派生不同 F 会让
        // 同一台机器切换 App 变体后既有证据失效——那是保守误拒，不是安全收益。
        // 原串本身仍被上面逐字校验（诊断可保留原串）。
        originators: originator_categories(),
        user_record_rule: USER_RECORD_RULE.to_string(),
        completion_rule: COMPLETION_RULE.to_string(),
        parser_rule_version: FORMAL_PARSE_RULE_VERSION,
    })
}

/// 正式记录**规则档**常量（随代码交付的允许列表与规则版本）。
///
/// 纪律：这些是「规则要求什么」，不是「本次观测到了什么」。进 F 只表达规则版本；
/// 真实列名由 [`formal_contract_from_expected`] 按 reader 实际消费的列固定。
const USER_RECORD_RULE: &str =
    "response_item message role=user (非中止墓碑) 或 event_msg userMessage item_completed";
const COMPLETION_RULE: &str =
    "event_msg task_started → 同回合 response_item message role=assistant（排除 commentary、正文非空）→ event_msg task_complete";
const FORMAL_PARSE_RULE_VERSION: u32 = 1;

fn rollout_event_shapes() -> Vec<String> {
    // 与 `codex_desktop_uia_support` 的真实解析口径**逐字对齐**：
    // * `session_meta`（rollout 首行身份）；
    // * `event_msg`（`task_started` / `task_complete` / 中止墓碑）；
    // * `response_item`（`message` + `role=user|assistant`，助手回复排除 `commentary`）。
    vec![
        "session_meta".into(),
        "event_msg".into(),
        "response_item".into(),
    ]
}

fn source_allowlist() -> Vec<String> {
    // 实机 Codex Desktop App 在 state_5.sqlite 中记录为 `vscode`（由下方
    // `originator_allowlist` 区分桌面 App 与 VS Code 插件），测试夹具另用 `app`。
    vec!["app".into(), "vscode".into()]
}

/// originator 的**规范化类别**（进 F 的形态）。
///
/// 两个合法原串同属「官方 Codex 桌面 App 正式来源」这一个语义类别，因此进 F
/// 时归一；原串本体的逐字校验仍在上游做（拒绝非法值）。这样同一台机器上
/// `Codex Desktop` 与 `codex_work_desktop` 两个变体共享同一份语义证据。
fn originator_categories() -> Vec<String> {
    vec!["codex-desktop-app".to_string()]
}

fn originator_allowlist() -> Vec<String> {
    // 与 reader 协议层**逐字一致**的两个合法原串（`protocol.rs:397` 的校验口径）。
    // 漏掉任何一个都会让合法的 Codex Work 桌面 App 被误拒。
    vec![
        crate::remote::codex_native_queue_reader::protocol::ORIGINATOR_CODEX_DESKTOP.to_string(),
        crate::remote::codex_native_queue_reader::protocol::ORIGINATOR_CODEX_WORK_DESKTOP
            .to_string(),
    ]
}

/// 规则侧正式记录契约（**仅**用于测试夹具与黄金向量；生产不得走这里）。
/// 黄金正式记录契约：与生产派生（`formal_contract_from_expected`）**逐字同形**。
///
/// 两侧必须完全一致，否则「登记脚本写出的黄金向量」与「运行端真实观测」会算出
/// 不同 F，证据永远无法命中。因此这里直接复用生产侧同一组常量与列表构造器
/// （唯一差别是 `history_columns` 取 reader 实际消费的完整列清单）。
#[allow(dead_code)]
fn default_formal() -> FormalContract {
    FormalContract {
        // 与生产同形：reader 实际消费的 state 列按同一顺序进 F。
        state_columns: vec![
            "archived".into(),
            "id".into(),
            "rollout_path".into(),
            "source".into(),
        ],
        // reader 实际消费的 history 列（`read_thread_items` 的 SELECT +
        // `thread_turns` 的 status 查询；逐列对照 `bound.rs`，不多不少）。
        history_columns: vec![
            "created_at_ms".into(),
            "item_json".into(),
            "item_type".into(),
            "rollout_ordinal".into(),
            "status".into(),
            "thread_id".into(),
            "turn_id".into(),
        ],
        rollout_event_shapes: rollout_event_shapes(),
        source_allowlist: source_allowlist(),
        // 与生产同形：进 F 的是**规范化类别**，不是原串。
        originators: originator_categories(),
        user_record_rule: USER_RECORD_RULE.to_string(),
        completion_rule: COMPLETION_RULE.to_string(),
        parser_rule_version: FORMAL_PARSE_RULE_VERSION,
    }
}

/// 规则侧 argv 契约（`codex queue` 的唯一已消费形状）。
///
/// 仅在**声明探针已通过**时由调用方使用；本函数不做 spawn。
#[allow(dead_code)]
pub(crate) fn canonical_argv_contract() -> ArgvContract {
    ArgvContract {
        subcommand: "queue".into(),
        // 与生产解析同形：`required_params` 按参数名排序（稳定 F，不随帮助文本顺序）。
        required_params: vec![
            ArgvParam {
                name: "--message".into(),
                value_name: "TEXT".into(),
                required: true,
                semantic: "message text".into(),
            },
            ArgvParam {
                name: "--thread".into(),
                value_name: "THREAD".into(),
                required: true,
                semantic: "thread id".into(),
            },
        ],
        forbidden_params: vec![
            "--resume".into(),
            "--remote".into(),
            "--profile".into(),
            "--strict-config".into(),
        ],
    }
}

/// 规则侧 queue 存储契约（现场 `queue_1.sqlite` 的两张表形状）。
#[allow(dead_code)]
pub(crate) fn canonical_storage_contract() -> StorageContract {
    // 与生产观测（`read_table_contract`）**逐字同形**：`PRAGMA table_info` 对
    // 主键列给出的 `pk` 序号是非零值，黄金向量必须同形，否则同一张表在「真实
    // 观测」与「黄金向量」两侧会算出不同的 F（证据永远无法命中）。
    let column = |name: &str, column_type: &str, primary_key: bool| StorageColumn {
        name: name.into(),
        column_type: column_type.into(),
        not_null: true,
        primary_key,
        default_value: None,
        primary_key_order: primary_key.then_some(1),
    };
    StorageContract {
        migrations: vec![
            StorageMigration {
                version: 1,
                description: "create queued items".into(),
                checksum: None,
            },
            StorageMigration {
                version: 2,
                description: "create queued thread revisions".into(),
                checksum: None,
            },
        ],
        tables: vec![
            StorageTable {
                name: "queued_items".into(),
                columns: vec![
                    column("id", "TEXT", true),
                    column("thread_id", "TEXT", false),
                    column("payload_json", "TEXT", false),
                    column("queue_order", "INTEGER", false),
                    column("created_at_ms", "INTEGER", false),
                    column("updated_at_ms", "INTEGER", false),
                ],
            },
            StorageTable {
                name: "queued_thread_revisions".into(),
                columns: vec![
                    column("revision", "INTEGER", true),
                    column("thread_id", "TEXT", false),
                ],
            },
        ],
    }
}

/// 规则侧正式记录契约。
#[allow(dead_code)]
pub(crate) fn canonical_formal_contract() -> FormalContract {
    default_formal()
}

/// 只读导出：把本次观测到的三项契约与 F/分项摘要输出为 JSON 文本。
///
/// 供主会话白名单取证（Task 6 Step 4）直接复用：**只读**、不写文件、不入队、
/// 不签发授权。输出形状与 `scripts/register-ordinary-queue-evidence.mjs` 的
/// `report.contracts` 及四个摘要字段逐字对齐，因此可以直接作为取证报告骨架：
///
/// ```json
/// {
///   "argv": { ... }, "storage": { ... }, "formal": { ... },
///   "argvHash": "...", "storageHash": "...", "formalHash": "...", "fingerprint": "..."
/// }
/// ```
///
/// 任一项契约缺失 ⇒ `None`（不导出半份契约，避免把「未证」伪装成已证）。
#[allow(dead_code)]
pub(crate) fn export_observed_contracts_json(facts: &ObservedFacts) -> Option<String> {
    let argv = facts.argv.as_ref()?;
    let storage = facts.storage.as_ref()?;
    let formal = facts.formal.as_ref()?;
    let view = serde_json::json!({
        "argv": argv,
        "storage": storage,
        "formal": formal,
        "argvHash": crate::remote::ordinary_dev_native_send::capability::argv_contract_hash(argv),
        "storageHash": crate::remote::ordinary_dev_native_send::capability::storage_contract_hash(storage),
        "formalHash": crate::remote::ordinary_dev_native_send::capability::formal_contract_hash(formal),
        "fingerprint": crate::remote::ordinary_dev_native_send::capability::contract_fingerprint(
            argv, storage, formal
        ),
    });
    serde_json::to_string_pretty(&view).ok()
}

#[cfg(all(test, target_os = "macos"))]
mod macos_probe_tests {
    use super::*;
    use crate::remote::ordinary_dev_native_send::capability::{
        evaluate_one, OrdinaryCapability, OFFICIAL_MACOS_BUNDLE_ID, OFFICIAL_PACKAGE_FAMILY,
        ORDINARY_WRITE_EVIDENCE_PENDING,
    };
    use std::ffi::OsString;
    use std::os::unix::fs::symlink;

    fn write_info_plist(bundle: &Path, bundle_id: &str, executable: &str, version: &str) {
        let contents = bundle.join("Contents");
        std::fs::create_dir_all(contents.join("MacOS")).unwrap();
        let plist = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>{bundle_id}</string>
<key>CFBundleExecutable</key><string>{executable}</string>
<key>CFBundleShortVersionString</key><string>{version}</string>
</dict></plist>"#
        );
        std::fs::write(contents.join("Info.plist"), plist).unwrap();
    }

    fn write_macho_stub(path: &Path) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let mut bytes = vec![0_u8; 64];
        bytes[..4].copy_from_slice(&[0xCF, 0xFA, 0xED, 0xFE]);
        std::fs::write(path, bytes).unwrap();
    }

    fn write_shell_stub(path: &Path) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, b"#!/bin/sh\necho wrapper\n").unwrap();
    }

    #[test]
    fn macos_official_host_filter_accepts_main_and_rejects_helpers() {
        let main_exe = Path::new("/Applications/CustomCodex.app/Contents/MacOS/ChatGPT");
        assert_eq!(
            macos_official_host_filter(main_exe, &[OsString::from(main_exe)]),
            Some(PathBuf::from("/Applications/CustomCodex.app"))
        );

        let helper_exe = Path::new(
            "/Applications/CustomCodex.app/Contents/Frameworks/Helper.app/Contents/MacOS/Helper",
        );
        assert_eq!(macos_official_host_filter(helper_exe, &[]), None);

        let helpers_dir_exe =
            Path::new("/Applications/CustomCodex.app/Contents/Helpers/Sub.app/Contents/MacOS/Sub");
        assert_eq!(macos_official_host_filter(helpers_dir_exe, &[]), None);

        assert_eq!(
            macos_official_host_filter(
                main_exe,
                &[OsString::from(main_exe), OsString::from("--type=renderer"),],
            ),
            None
        );
    }

    #[test]
    fn same_file_identity_posix_handles_same_different_and_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let file_a = dir.path().join("a");
        let file_b = dir.path().join("b");
        let link_to_a = dir.path().join("link_a");
        std::fs::write(&file_a, b"alpha").unwrap();
        std::fs::write(&file_b, b"beta").unwrap();
        symlink(&file_a, &link_to_a).unwrap();

        assert!(same_file_identity_posix(&file_a, &file_a));
        assert!(!same_file_identity_posix(&file_a, &file_b));
        assert!(!same_file_identity_posix(&link_to_a, &file_a));
        assert!(!same_file_identity_posix(&file_a, &link_to_a));
    }

    #[test]
    fn open_macos_cli_rejects_shell_wrapper_and_accepts_macho() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("AnyName.app");
        let trap = bundle.join("Contents/Resources/codex-cli/bin/codex");
        write_shell_stub(&trap);
        assert!(open_macos_cli_in_bundle(&bundle).is_none());

        let real = bundle.join("Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex");
        write_macho_stub(&real);
        let opened = open_macos_cli_in_bundle(&bundle).expect("macho cli should open");
        assert_eq!(opened.path, real);
        assert_eq!(opened.reader.restamp(), Some(opened.stamp));
    }

    struct FakeMacosPrimitives {
        bundle: PathBuf,
        observed: ProbedHost,
        image_override: Option<PathBuf>,
    }

    impl OrdinaryHostPrimitives for FakeMacosPrimitives {
        fn observe_host(&self) -> HostObservation {
            HostObservation::Unique(self.observed.clone())
        }
        fn install_root(&self, _package_full_name: &str) -> Option<PathBuf> {
            Some(self.bundle.clone())
        }
        fn same_file_identity(&self, image: &Path, expected: &Path) -> bool {
            let actual = self.image_override.as_deref().unwrap_or(image);
            same_file_identity_posix(actual, expected)
        }
        fn open_cli(&self, install_root: &Path) -> Option<OpenedCli> {
            open_macos_cli_in_bundle(install_root)
        }
        fn object_stamp_at(&self, path: &Path) -> Option<CliObjectStamp> {
            stamp_at_path(path)
        }
        fn run_cli(&self, _cli: &Path, _args: &[&str], _timeout_ms: u64) -> Option<CliRunOutput> {
            None
        }
        fn read_storage_contract(&self, _codex_home: &Path) -> Option<StorageContract> {
            None
        }
    }

    #[test]
    fn cheap_pass_accepts_macos_bundle_id_and_rejects_wrong_family_or_exe() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("RenamedDesktop.app");
        write_info_plist(
            &bundle,
            OFFICIAL_MACOS_BUNDLE_ID,
            "ChatGPT",
            "26.1215.40051",
        );
        let exe = bundle.join("Contents/MacOS/ChatGPT");
        let other_exe = bundle.join("Contents/MacOS/Other");
        write_macho_stub(&exe);
        write_macho_stub(&other_exe);
        let cli = bundle.join("Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex");
        write_macho_stub(&cli);

        let ok = FakeMacosPrimitives {
            bundle: bundle.clone(),
            observed: ProbedHost {
                pid: 4242,
                image: exe.clone(),
                package_family: OFFICIAL_MACOS_BUNDLE_ID.to_string(),
                package_full_name: format!("{OFFICIAL_MACOS_BUNDLE_ID}_26.1215.40051"),
                created: 100,
            },
            image_override: None,
        };
        assert!(cheap_pass(&ok).is_ok());

        let wrong_family = FakeMacosPrimitives {
            bundle: bundle.clone(),
            observed: ProbedHost {
                package_family: OFFICIAL_PACKAGE_FAMILY.to_string(),
                ..ok.observed.clone()
            },
            image_override: None,
        };
        assert_eq!(
            cheap_pass(&wrong_family).err(),
            Some(CheapRefusal::FamilyMismatch)
        );

        let wrong_exe = FakeMacosPrimitives {
            bundle,
            observed: ok.observed.clone(),
            image_override: Some(other_exe),
        };
        assert_eq!(
            cheap_pass(&wrong_exe).err(),
            Some(CheapRefusal::HostUnproven)
        );
    }

    #[test]
    fn missing_evidence_returns_native_refusal_not_capability_unverified() {
        let facts = ObservedFacts {
            host: HostFacts {
                unique_host: true,
                package_full_name: Some(format!("{OFFICIAL_MACOS_BUNDLE_ID}_26.1215.40051")),
                package_family_name: Some(OFFICIAL_MACOS_BUNDLE_ID.to_string()),
                cli_in_package: true,
                cli_identity_proven: true,
                host_alive_and_appx_verified: true,
                cli_version: Some("0.177.1".to_string()),
                cli_sha256: Some("abc".to_string()),
            },
            argv: Some(canonical_argv_contract()),
            storage: Some(canonical_storage_contract()),
            formal: Some(canonical_formal_contract()),
            runtime: RuntimeFacts {
                idle: true,
                watermark_complete: true,
            },
        };
        let conclusion = evaluate_one(OrdinaryCapability::EnqueueLoadedIdleText, &facts, None);
        assert!(!conclusion.allowed);
        assert_eq!(
            conclusion.reason_code,
            Some(ORDINARY_WRITE_EVIDENCE_PENDING)
        );
        assert_eq!(conclusion.diagnostic_code, Some("write_evidence_pending"));
        assert_ne!(conclusion.reason_code, Some("capability_unverified"));
        assert_ne!(conclusion.diagnostic_code, Some("capability_unverified"));
    }
}
