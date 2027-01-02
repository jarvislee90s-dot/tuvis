//! Windows 官方 Codex App 原生队列 · 隔离读者绑定内核。
//!
//! 本模块只在 Windows debug 的候选/读者特性构建下编译（模块门见父文件），
//! 由 `codex_native_queue_reader::reader_host::dispatch` 经父模块唯一对宿主
//! 可见的 `execute_reader_operation` 调用。七个固定操作共用同一段
//! 「根 → state 索引 → rollout 句柄 → history 对象」绑定，每次请求独立绑定、
//! 独立关闭，绝不跨请求保留证明。
//!
//! # D1 守门适配层
//!
//! 所有 Win32/SQLite 守门原语集中在文件内 [`d1`] 模块：它是本文件**唯一**
//! 接触 `windows_sqlite` 的位置。D1 守门层从测试探针提升为生产 proof 后，
//! 只需改 [`d1`] 的转发/包装，本文件的绑定与七操作逻辑不动。
//!
//! # 关闭次序
//!
//! 读取与 DTO 构造完成后（同一出口覆盖成功与业务拒绝）：
//! 结束读事务 → 关闭 history 连接 → 关闭 state 连接 → 解除守门 → 释放主库/
//! 伴随/rollout/目录 pin → 销毁样本 → 由 `reader_host` 之后序列化并写帧。
//! `Connection::close` 失败 ⇒ 丢弃业务值、保留 pins 至进程终止、归
//! `CloseFailed/stage=close`。

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use crate::monitor::codex_thread_parser::is_codex_app_thread_source;
use crate::remote::codex_native_queue_reader::protocol;
use crate::services::codex_formal_history::{
    self, FormalAppendError, FormalTurnAppendLimitError, FormalTurnEvent, FormalWatermark,
};

use super::{normalize_windows_path_text, reject_reparse_components};

/// 目录枚举上限（R6 §3：首次发现扫描不递归、上限 4096 条，越限整次拒绝）。
const MAX_DIR_ENTRIES: usize = 4096;
/// 正文页单行所有字段的字节上限（1 MiB）。
const MAX_ROW_FIELD_BYTES: u64 = 1024 * 1024;
/// 正文页窗口原始总量上限（16 MiB）。
const MAX_WINDOW_BYTES: u64 = 16 * 1024 * 1024;
/// 两库共用的 SQL busy 累计预算（100 ms）。
const SQL_BUSY_BUDGET_MS: u64 = 100;

type OsFileId = (u64, u64);

// ============================================================
// 对外窄接口（仅父模块可见）
// ============================================================

/// 受信启动范围：唯一批准线程 A。
#[derive(Debug, Clone, Copy)]
pub(crate) struct ReaderScope<'a> {
    pub thread_id: &'a str,
}

/// 绑定内核真实的阶段停点（测试构建经 `reader_host` 转成 ready/resume）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReaderPoint {
    AfterStateVerified,
    AfterHistoryPinned,
    AfterRolloutVerified,
    AfterSidecarBaseline,
    AfterSqliteOpen,
    BeforeClose,
}

/// 请求级观察器：生产构建为无操作实现（在 `reader_host` 内）；测试构建驱动有限停点。
pub(crate) trait ReaderObserver {
    fn reached(&mut self, point: ReaderPoint) -> Result<(), protocol::ReaderError>;
}

/// 有界 close/unpin 阶段（顺序即实际执行顺序）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReaderClosePhase {
    StateReadTransactionEnded,
    HistoryConnectionClosed,
    StateConnectionClosed,
    MainPinReleased,
    CompanionPinsReleased,
    RolloutHandleReleased,
    SampleBytesDropped,
}

/// 每请求独立诊断计数（测试构建才编码进响应；生产只是廉价整数）。
#[derive(Debug, Clone, Default)]
pub(crate) struct ReaderDiagnostics {
    #[cfg(feature = "native-queue-reader-tests")]
    pub state_path_access_attempts: u32,
    pub state_index_query_attempts: u32,
    pub history_body_query_attempts: u32,
    pub history_body_rows: u32,
    pub history_status_queries: u32,
    pub state_status_queries: u32,
    pub rollout_open_count: u32,
    pub rollout_identity_checks: u32,
    pub rollout_sample_reads: u32,
    pub close_unpin_phases: Vec<ReaderClosePhase>,
}

impl ReaderDiagnostics {
    fn phase(&mut self, phase: ReaderClosePhase) {
        self.close_unpin_phases.push(phase);
    }
}

/// 七个固定操作的唯一入口：一次请求一次绑定、一次关闭。
pub(crate) fn execute_reader_operation(
    scope: ReaderScope<'_>,
    args: &protocol::ReaderArgs,
    observer: &mut dyn ReaderObserver,
    diagnostics: &mut ReaderDiagnostics,
) -> Result<protocol::ReaderSuccess, protocol::ReaderError> {
    let mut session = Session {
        scope,
        observer,
        diag: diagnostics,
        root: None,
        state: None,
        history: None,
        history_conn: None,
        history_proven_absent: false,
        rollout: None,
        busy_deadline: std::time::Instant::now()
            + std::time::Duration::from_millis(SQL_BUSY_BUDGET_MS),
    };
    let outcome = session.run(args);
    match session.finish() {
        // 关闭失败优先于业务值/业务拒绝：丢弃 DTO，保留 pins 至进程终止。
        Err(error) => Err(error),
        Ok(()) => outcome,
    }
}

// ============================================================
// D1 守门窄适配层（本文件唯一接触 windows_sqlite 的位置）
// ============================================================

mod d1 {
    //! 生产 D1 守门的**唯一**接触点：本节之外的代码只认 `PinnedFile`、
    //! `open_readonly_guarded` 与随连接一起返回的 `GuardProof` token。
    //!
    //! 依赖清单（D1 生产 API 迁移点时只改这里）：
    //! - `pin_existing(path) -> io::Result<PinnedFile>`：`OPEN_EXISTING` 语义、
    //!   `FILE_FLAG_OPEN_REPARSE_POINT`、共享读/写、无 delete sharing；
    //! - `probe_absence(path) -> AbsenceProbe`：只有 `ERROR_FILE_NOT_FOUND` 才算
    //!   缺席（`ERROR_PATH_NOT_FOUND`/权限/共享 = `Unproven`）；
    //! - `pin_directory_chain(path) -> io::Result<Vec<File>>`：逐祖先目录 pin；
    //! - `GuardProof::try_arm` 为本次绑定注册**独立命名 VFS**，proof 基线按
    //!   VFS 指针登记（`pAppData` 原样留给 win32），连接按本 proof 的名字打开，
    //!   `db->pVfs` 绑定本代理。
    //!   `GuardProof` 必须与对应连接同生共死：开库失败只 drop 本次 proof，
    //!   不触碰已持有连接的其他 proof；连接确认关闭后才 `release`。
    //!
    //! CREATE 清理事实（已在本文件核实）：`windows_sqlite::proxy_x_open` 对
    //! `kind=="wal"` 且基线为 `SidecarBaseline::Present(pin)` 时执行
    //! `flags &= !SQLITE_OPEN_CREATE` 并核实际句柄 FileId/最终路径，不匹配即
    //! CANTOPEN；基线 `Absent` 直接 deny。故本适配层无需再清 CREATE，也不会因
    //! `sqlite3WalOpen` 的 `READWRITE|CREATE|WAL` 创建空 WAL。

    #[cfg(windows)]
    use super::super::windows_sqlite::{
        pin_directory_chain as raw_pin_directory_chain, pin_existing as raw_pin_existing,
        probe_absence as raw_probe_absence, SidecarBaseline,
    };
    #[cfg(windows)]
    pub(super) use super::super::windows_sqlite::{AbsenceProbe, GuardProof, PinnedFile};

    #[cfg(target_os = "macos")]
    use super::super::posix_sqlite::{
        pin_directory_chain as raw_pin_directory_chain, pin_existing as raw_pin_existing,
        probe_absence as raw_probe_absence, SidecarBaseline,
    };
    #[cfg(target_os = "macos")]
    pub(super) use super::super::posix_sqlite::{AbsenceProbe, GuardProof, PinnedFile};

    use std::path::Path;

    /// 钉住一个已存在对象（`OPEN_EXISTING`、无 delete sharing）。
    pub(super) fn pin_existing(path: &Path) -> std::io::Result<PinnedFile> {
        raw_pin_existing(path)
    }

    /// 缺席证明：只有 `ERROR_FILE_NOT_FOUND` 才是 `Absent`。
    pub(super) fn probe_absence(path: &Path) -> AbsenceProbe {
        raw_probe_absence(path)
    }

    /// 逐层钉住目录链（每个祖先到目标目录），阻止任一组件被重命名。
    pub(super) fn pin_directory_chain(path: &Path) -> std::io::Result<Vec<std::fs::File>> {
        raw_pin_directory_chain(path)
    }

    /// 锁定版 SQLite `mxPathname`（字节数，含伴随后缀）。
    ///
    /// `pagerOpen` 的判据是 `nPathname + 8 > mxPathname` 直接 CANTOPEN，其中
    /// `nPathname` 是**含后缀**的路径字节数、`+8` 是 SQLite 自己的 NUL 与额外
    /// 余量。`mxPathname = MAX_PATH*4 = 1040` 字节。
    pub(super) const MAX_VFS_PATH_BYTES: usize = 1040;
    /// SQLite `pagerOpen` 的 `+8` 余量；恰好也是最长伴随后缀 `-journal` 的字节数。
    ///
    /// 本模块的检查 `路径字节数 + 8 ≤ 1040` 对应 `nPathname + 8 ≤ mxPathname`。
    /// 只用最长后缀 `-journal`(8) 判定即可覆盖 `-wal`/`-shm`(4)：伴随后缀只会
    /// 让路径更长，最长者通过则其余必然通过。
    pub(super) const MAX_SIDECAR_SUFFIX_BYTES: usize = 8;

    /// 复制一个已 pin 句柄（同一对象的新句柄），交给守门层独立持有。
    #[cfg(windows)]
    fn clone_pinned(pin: &PinnedFile) -> std::io::Result<PinnedFile> {
        Ok(PinnedFile {
            handle: pin.handle.try_clone()?,
            file_id: pin.file_id,
            final_path: pin.final_path.clone(),
        })
    }

    #[cfg(target_os = "macos")]
    fn clone_pinned(pin: &PinnedFile) -> std::io::Result<PinnedFile> {
        Ok(PinnedFile {
            handle: pin.handle.try_clone()?,
            file_id: pin.file_id,
            final_path: pin.final_path.clone(),
            size: pin.size,
            birthtime_ns: pin.birthtime_ns,
        })
    }

    /// 在一个已证 baseline 下经命名代理 VFS 只读打开主库。
    ///
    /// 现场约束（协调方实测）：WAL 的 `sqlite3WalOpen` 带 `CREATE`，代理必须清掉
    /// （当前 `windows_sqlite::proxy_x_open` 对已 pin WAL 已清）；SHM 不经代理
    /// `xOpen`，只能靠已 pin 的 SHM 名字 + 受保护祖先约束；`xDelete` 计数不作
    /// 关闭证明。
    #[allow(clippy::result_unit_err)]
    pub(super) fn open_readonly_guarded(
        main: &PinnedFile,
        wal: Option<&PinnedFile>,
        shm: Option<&PinnedFile>,
        path: &Path,
    ) -> Result<(rusqlite::Connection, GuardProof), ()> {
        // 注册/pin 复制失败时不触碰任何既有 proof：state 已持有连接时尤其关键。
        let main = clone_pinned(main).map_err(|_| ())?;
        let wal = match wal {
            Some(pin) => SidecarBaseline::Present(clone_pinned(pin).map_err(|_| ())?),
            None => SidecarBaseline::Absent,
        };
        let shm = match shm {
            Some(pin) => SidecarBaseline::Present(clone_pinned(pin).map_err(|_| ())?),
            None => SidecarBaseline::Absent,
        };
        let proof = GuardProof::try_arm(main, wal, shm, SidecarBaseline::Absent).map_err(|_| ())?;
        match proof.open_readonly(path) {
            // token 与连接一起返回，由 Session 保存到确认 close 之后。
            Ok(conn) => Ok((conn, proof)),
            // 本次 proof 独立回收；不调用无参 release，绝不误伤 state proof。
            Err(_) => {
                drop(proof);
                Err(())
            }
        }
    }
}

// ============================================================
// 错误构造
// ============================================================

use protocol::{ReaderError, ReaderErrorCode, ReaderStage};

fn invalid_roots() -> ReaderError {
    ReaderError::new(ReaderErrorCode::InvalidRoots, ReaderStage::Roots)
}

fn reparse_or_cross_root() -> ReaderError {
    ReaderError::new(ReaderErrorCode::ReparseOrCrossRoot, ReaderStage::Roots)
}

fn binding_mismatch(stage: ReaderStage) -> ReaderError {
    ReaderError::new(ReaderErrorCode::BindingMismatch, stage)
}

fn source_unproven(stage: ReaderStage) -> ReaderError {
    ReaderError::new(ReaderErrorCode::SourceUnproven, stage)
}

fn sidecar_unproven(stage: ReaderStage) -> ReaderError {
    ReaderError::new(ReaderErrorCode::SidecarUnproven, stage)
}

fn not_found(stage: ReaderStage) -> ReaderError {
    ReaderError::new(ReaderErrorCode::NotFound, stage)
}

fn read_unavailable(stage: ReaderStage) -> ReaderError {
    ReaderError::new(ReaderErrorCode::ReadUnavailable, stage)
}

fn sql_busy(stage: ReaderStage) -> ReaderError {
    ReaderError::new(ReaderErrorCode::SqlBusy, stage)
}

fn status_unrecognized(stage: ReaderStage) -> ReaderError {
    ReaderError::new(ReaderErrorCode::StatusUnrecognized, stage)
}

fn snapshot_incomplete() -> ReaderError {
    ReaderError::new(ReaderErrorCode::SnapshotIncomplete, ReaderStage::Rollout)
}

fn watermark_generation_changed() -> ReaderError {
    ReaderError::new(
        ReaderErrorCode::WatermarkGenerationChanged,
        ReaderStage::Rollout,
    )
}

fn watermark_prefix_mismatch() -> ReaderError {
    ReaderError::new(
        ReaderErrorCode::WatermarkPrefixMismatch,
        ReaderStage::Rollout,
    )
}

fn append_prefix_mismatch() -> ReaderError {
    ReaderError::new(ReaderErrorCode::AppendPrefixMismatch, ReaderStage::Rollout)
}

fn append_limit_exceeded() -> ReaderError {
    ReaderError::new(ReaderErrorCode::LimitExceeded, ReaderStage::Business)
}

fn close_failed() -> ReaderError {
    ReaderError::new(ReaderErrorCode::CloseFailed, ReaderStage::Close)
}

/// SQLite 错误 → typed 业务错误（锁冲突单独归 `SqlBusy`，其余不可读）。
fn map_sql_error(error: &rusqlite::Error, stage: ReaderStage) -> ReaderError {
    use rusqlite::ffi::ErrorCode;
    if let rusqlite::Error::SqliteFailure(inner, _) = error {
        if matches!(
            inner.code,
            ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked
        ) {
            return sql_busy(stage);
        }
    }
    read_unavailable(stage)
}

// ============================================================
// Win32 小件（目录身份 / 文件戳）
// ============================================================

/// 目录自身的 Win32 身份（`.codex` 根的 `root_id`）。
#[cfg(windows)]
fn dir_identity(path: &Path) -> Result<OsFileId, ReaderError> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_SHARE_READ, FILE_SHARE_WRITE,
    };

    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
        .open(path)
        .map_err(|_| invalid_roots())?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
        .map_err(|_| invalid_roots())?;
    if info.dwFileAttributes & (FILE_ATTRIBUTE_REPARSE_POINT.0 | FILE_ATTRIBUTE_DIRECTORY.0)
        != FILE_ATTRIBUTE_DIRECTORY.0
    {
        return Err(reparse_or_cross_root());
    }
    let index = ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64;
    let volume = u64::from(info.dwVolumeSerialNumber);
    if volume == 0 || index == 0 {
        return Err(invalid_roots());
    }
    Ok((volume, index))
}

/// 目录自身的 POSIX 身份（`.codex` 根的 `root_id`）。
#[cfg(target_os = "macos")]
fn dir_identity(path: &Path) -> Result<OsFileId, ReaderError> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    super::posix_sqlite::reject_symlink_components(path).map_err(|_| reparse_or_cross_root())?;
    let c_path = CString::new(path.as_os_str().as_bytes()).map_err(|_| invalid_roots())?;
    let fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(invalid_roots());
    }
    let mut st = unsafe { std::mem::zeroed::<libc::stat>() };
    let rc = unsafe { libc::fstat(fd, &mut st) };
    unsafe { libc::close(fd) };
    if rc != 0 {
        return Err(invalid_roots());
    }
    if (st.st_mode & libc::S_IFMT) != libc::S_IFDIR {
        return Err(reparse_or_cross_root());
    }
    let volume = u64::from(st.st_dev as u32);
    let index = st.st_ino as u64;
    if volume == 0 || index == 0 {
        return Err(invalid_roots());
    }
    Ok((volume, index))
}

/// 同句柄文件戳（身份/创建代际/长度）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LiteStamp {
    id: OsFileId,
    created: u64,
    len: u64,
}

#[cfg(windows)]
fn file_stamp_lite(file: &File) -> Result<LiteStamp, ReaderError> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };

    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
        .map_err(|_| read_unavailable(ReaderStage::Rollout))?;
    let join = |high: u32, low: u32| (u64::from(high) << 32) | u64::from(low);
    let index = join(info.nFileIndexHigh, info.nFileIndexLow);
    let created = join(
        info.ftCreationTime.dwHighDateTime,
        info.ftCreationTime.dwLowDateTime,
    );
    let len = join(info.nFileSizeHigh, info.nFileSizeLow);
    if index == 0 || created == 0 {
        return Err(read_unavailable(ReaderStage::Rollout));
    }
    Ok(LiteStamp {
        id: (u64::from(info.dwVolumeSerialNumber), index),
        created,
        len,
    })
}

#[cfg(target_os = "macos")]
fn file_stamp_lite(file: &File) -> Result<LiteStamp, ReaderError> {
    use std::os::unix::io::AsRawFd;
    let mut st = unsafe { std::mem::zeroed::<libc::stat>() };
    if unsafe { libc::fstat(file.as_raw_fd(), &mut st) } != 0 {
        return Err(read_unavailable(ReaderStage::Rollout));
    }
    let volume = u64::from(st.st_dev as u32);
    let index = st.st_ino as u64;
    let len = st.st_size.max(0) as u64;
    let created = if st.st_birthtime >= 0 {
        (st.st_birthtime as u64)
            .saturating_mul(1_000_000_000)
            .saturating_add(st.st_birthtime_nsec.max(0) as u64)
    } else {
        0
    };
    if volume == 0 || index == 0 || created == 0 {
        return Err(read_unavailable(ReaderStage::Rollout));
    }
    Ok(LiteStamp {
        id: (volume, index),
        created,
        len,
    })
}

/// 有界缓冲流式计算 `&File` 前 `len` 字节的 SHA-256。
fn sha256_prefix(file: &File, len: u64) -> Result<[u8; 32], ReaderError> {
    use sha2::{Digest, Sha256};
    let mut file = file;
    file.seek(SeekFrom::Start(0))
        .map_err(|_| read_unavailable(ReaderStage::Rollout))?;
    let mut hasher = Sha256::new();
    let mut remaining = len;
    let mut buffer = [0u8; 32 * 1024];
    while remaining > 0 {
        let want = remaining.min(buffer.len() as u64) as usize;
        file.read_exact(&mut buffer[..want])
            .map_err(|_| read_unavailable(ReaderStage::Rollout))?;
        hasher.update(&buffer[..want]);
        remaining -= want as u64;
    }
    Ok(hasher.finalize().into())
}

fn hex32(bytes: &[u8; 32]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn decode_hex32(value: &str) -> Option<[u8; 32]> {
    if !protocol::is_lower_hex(value, protocol::SHA256_HEX_LEN) {
        return None;
    }
    let mut out = [0u8; 32];
    for (index, pair) in value.as_bytes().as_chunks::<2>().0.iter().enumerate() {
        let text = std::str::from_utf8(pair).ok()?;
        out[index] = u8::from_str_radix(text, 16).ok()?;
    }
    Some(out)
}

fn path_text(path: &Path) -> Result<String, ReaderError> {
    path.to_str().map(str::to_string).ok_or_else(invalid_roots)
}

fn os_file_id_to_dto(id: OsFileId, stage: ReaderStage) -> Result<protocol::FileId, ReaderError> {
    let volume = u32::try_from(id.0).map_err(|_| binding_mismatch(stage))?;
    let dto = protocol::FileId {
        volume,
        index: id.1,
    };
    if !dto.is_nonzero() {
        return Err(binding_mismatch(stage));
    }
    Ok(dto)
}

// ============================================================
// 根与固定库发现
// ============================================================

struct RootsProof {
    codex_home: PathBuf,
    codex_home_id: OsFileId,
    codex_home_final: PathBuf,
    _pins: Vec<File>,
}

fn pin_roots(
    roots: &protocol::Roots,
    expected_root: Option<protocol::FileId>,
) -> Result<RootsProof, ReaderError> {
    let data_root = PathBuf::from(&roots.data_root);
    let codex_home = PathBuf::from(&roots.codex_home);
    // 先按原始路径逐组件查重解析点（canonicalize 会静默穿过 junction）。
    reject_reparse_components(&data_root).map_err(|_| reparse_or_cross_root())?;
    reject_reparse_components(&codex_home).map_err(|_| reparse_or_cross_root())?;
    let mut pins = d1::pin_directory_chain(&codex_home).map_err(|_| invalid_roots())?;
    let mut data_pins = d1::pin_directory_chain(&data_root).map_err(|_| invalid_roots())?;
    pins.append(&mut data_pins);
    let codex_home_id = dir_identity(&codex_home)?;
    if let Some(expected) = expected_root {
        if codex_home_id != (u64::from(expected.volume), expected.index) {
            return Err(binding_mismatch(ReaderStage::Roots));
        }
    }
    let codex_home_final = std::fs::canonicalize(&codex_home).map_err(|_| invalid_roots())?;
    Ok(RootsProof {
        codex_home,
        codex_home_id,
        codex_home_final,
        _pins: pins,
    })
}

/// 固定库名：`state.sqlite` / `state_<N>.sqlite`。
fn is_fixed_state_name(name: &str) -> bool {
    if name == "state.sqlite" {
        return true;
    }
    name.strip_prefix("state_")
        .and_then(|rest| rest.strip_suffix(".sqlite"))
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
}

/// 固定库名：`thread_history.sqlite` / `thread_history_<N>.sqlite`。
fn is_fixed_history_name(name: &str) -> bool {
    if name == "thread_history.sqlite" {
        return true;
    }
    name.strip_prefix("thread_history_")
        .and_then(|rest| rest.strip_suffix(".sqlite"))
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
}

fn fixed_db_version(name: &str, prefix: &str) -> Option<u64> {
    name.strip_prefix(prefix)?
        .strip_suffix(".sqlite")?
        .parse::<u64>()
        .ok()
}

/// 非 Resolve 的固定库路径必须「父目录 = 已证 `.codex` 根 + 固定版式文件名」。
fn fixed_db_path_matches(
    path_text: &str,
    codex_home: &Path,
    is_fixed_name: fn(&str) -> bool,
) -> bool {
    let path = Path::new(path_text);
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    if !is_fixed_name(name) {
        return false;
    }
    match path.parent() {
        Some(parent) => {
            normalize_windows_path_text(&parent.to_string_lossy())
                == normalize_windows_path_text(&codex_home.to_string_lossy())
        }
        None => false,
    }
}

struct DiscoveredRoots {
    state: PathBuf,
    history: Option<PathBuf>,
    history_fallback: PathBuf,
}

/// 首次发现：已 pin 的 `.codex` 根下**不递归**枚举 ≤4096 条，按数值版本优先
/// 只选择固定 `state[_N].sqlite` / `thread_history[_N].sqlite`。
///
/// 任一枚举/编码错误整次拒绝；同一版本号出现两个名字 → 版本歧义拒绝。
fn discover_fixed_roots(codex_home: &Path) -> Result<DiscoveredRoots, ReaderError> {
    let mut state_versions: BTreeMap<u64, PathBuf> = BTreeMap::new();
    let mut history_versions: BTreeMap<u64, PathBuf> = BTreeMap::new();
    let mut state_plain: Option<PathBuf> = None;
    let mut history_plain: Option<PathBuf> = None;
    let mut entries = 0usize;
    let dir = std::fs::read_dir(codex_home).map_err(|_| invalid_roots())?;
    for entry in dir {
        entries += 1;
        if entries > MAX_DIR_ENTRIES {
            return Err(invalid_roots());
        }
        let entry = entry.map_err(|_| invalid_roots())?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| invalid_roots())?;
        if name == "state.sqlite" {
            state_plain = Some(entry.path());
        } else if name == "thread_history.sqlite" {
            history_plain = Some(entry.path());
        } else if let Some(version) = fixed_db_version(&name, "state_") {
            if state_versions.insert(version, entry.path()).is_some() {
                return Err(invalid_roots());
            }
        } else if let Some(version) = fixed_db_version(&name, "thread_history_") {
            if history_versions.insert(version, entry.path()).is_some() {
                return Err(invalid_roots());
            }
        }
    }
    let state = state_versions
        .into_values()
        .next_back()
        .or(state_plain)
        .ok_or_else(|| not_found(ReaderStage::State))?;
    let history = history_versions.into_values().next_back().or(history_plain);
    Ok(DiscoveredRoots {
        state,
        history,
        history_fallback: codex_home.join("thread_history.sqlite"),
    })
}

fn is_app_source(source: &str) -> bool {
    is_codex_app_thread_source(source)
}

// ============================================================
// 数据库 proof（pin + 伴随基线 + 守门连接）
// ============================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DbFamily {
    Rollback,
    /// 活跃形态：WAL 非零，读的是「主库 + WAL」的合并视图。
    Wal,
    /// 静止形态：WAL 存在且为零长（Codex 已 checkpoint），读的是主库本身。
    ///
    /// 与 `Wal` 的区别只在数据新鲜度的证据来源：`Wal` 靠「WAL 帧存在」，
    /// `WalStatic` 靠「读前读后两次观察均为零」。来源可信的七项证明两者完全相同。
    WalStatic,
}

struct DbProof {
    stage: ReaderStage,
    path: PathBuf,
    id: OsFileId,
    main: d1::PinnedFile,
    wal: Option<d1::PinnedFile>,
    shm: Option<d1::PinnedFile>,
    /// 本次基线形态（诊断用；两库证明逻辑共用）。
    family: DbFamily,
}

fn vfs_path_budget_ok(path: &Path) -> bool {
    match path.to_str() {
        // 按**字节**（不是字符数）且含最长伴随后缀。
        Some(text) => text.len() + d1::MAX_SIDECAR_SUFFIX_BYTES <= d1::MAX_VFS_PATH_BYTES,
        None => false,
    }
}

fn sidecar_path(main: &Path, suffix: &str) -> PathBuf {
    let mut name = main.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// 证明一个主库对象与其伴随形态：
/// - 主库同句柄取 FileId/最终路径/长度，核预期与根归属；
/// - 固定头 18/19 偏移定 rollback(1/1) / WAL(2/2)；
/// - rollback：WAL/SHM/journal 三者都必须**已证缺席**；
/// - WAL 模式按 WAL 长度分两形态，**来源证明完全相同**：
///   * 活跃（WAL 非零）：数据可能只在 WAL 里，读的是合并视图；
///   * 静止（WAL 为零）：Codex 已 checkpoint，数据全在主库；
///     额外要求读后对同一固定文件再观察一次长度仍为零，见 `finish`；
/// - 其余形态（WAL 缺失、SHM 缺失或非普通文件、journal 存在、未知头）
///   一律 `SidecarUnproven`。**本函数绝不创建伴随文件**：WAL 与 SHM 都用
///   「打开已存在的对象」取得，缺失即拒。
fn prove_db(
    stage: ReaderStage,
    codex_home_final: &Path,
    root_id: OsFileId,
    path: &Path,
    expected_id: Option<protocol::FileId>,
    #[cfg(feature = "native-queue-reader-tests")] diagnostics: &mut ReaderDiagnostics,
) -> Result<DbProof, ReaderError> {
    if !vfs_path_budget_ok(path) {
        return Err(invalid_roots());
    }
    // 仅覆盖本入口的 state 路径访问，不代表全部操作系统文件访问。
    #[cfg(feature = "native-queue-reader-tests")]
    if stage == ReaderStage::State {
        diagnostics.state_path_access_attempts += 1;
    }
    reject_reparse_components(path).map_err(|_| reparse_or_cross_root())?;
    let main = d1::pin_existing(path).map_err(|_| {
        if expected_id.is_some() {
            // R6 §4：启动已绑定却不可证（消失/被替换）是绑定漂移，不是合法缺席。
            binding_mismatch(stage)
        } else {
            not_found(stage)
        }
    })?;
    if let Some(expected) = expected_id {
        if main.file_id != (u64::from(expected.volume), expected.index) {
            return Err(binding_mismatch(stage));
        }
    }
    if normalize_windows_path_text(&main.final_path.to_string_lossy())
        != normalize_windows_path_text(&path.to_string_lossy())
    {
        return Err(binding_mismatch(stage));
    }
    // 根归属与跨卷：最终路径必须位于已证 `.codex` 根下且同卷。
    if main.file_id.0 != root_id.0 {
        return Err(reparse_or_cross_root());
    }
    let canon_final = std::fs::canonicalize(&main.final_path).map_err(|_| not_found(stage))?;
    if !canon_final.starts_with(codex_home_final) {
        return Err(reparse_or_cross_root());
    }
    // 固定头（从**已 pin 句柄**读取，绝不按路径重开）。
    let mut header = [0u8; 100];
    {
        let mut file = &main.handle;
        file.seek(SeekFrom::Start(0))
            .map_err(|_| sidecar_unproven(stage))?;
        if file.read_exact(&mut header).is_err() {
            return Err(sidecar_unproven(stage));
        }
    }
    if &header[..16] != b"SQLite format 3\0" {
        return Err(sidecar_unproven(stage));
    }
    let (write_version, read_version) = (header[18], header[19]);
    let (family, wal, shm) = match (write_version, read_version) {
        // clean rollback：WAL/SHM/journal 必须全部已证缺席。
        (1, 1) => {
            for suffix in ["-wal", "-shm", "-journal"] {
                if d1::probe_absence(&sidecar_path(&main.final_path, suffix))
                    != d1::AbsenceProbe::Absent
                {
                    return Err(sidecar_unproven(stage));
                }
            }
            (DbFamily::Rollback, None, None)
        }
        // WAL 模式：按 WAL 长度分活跃 / 静止两形态。
        //
        // 两者的**来源证明完全相同**（主库头、FileId、最终路径、根归属、重解析点、
        // journal 缺席、SHM 为已固定普通文件）；差别只在数据新鲜度：
        // - 活跃：WAL 非零，数据可能只在 WAL 里；
        // - 静止：WAL 为零，数据已全部写回主库（Codex 空闲时的真实形态）。
        // 静止形态的额外证据是 `finish` 里对同一已固定文件的读后观察。
        (2, 2) => {
            let wal_path = sidecar_path(&main.final_path, "-wal");
            if !vfs_path_budget_ok(&wal_path) {
                return Err(sidecar_unproven(stage));
            }
            // 先固定 WAL：无论长短都必须拿到句柄，读后复核要用同一个对象。
            let wal = d1::pin_existing(&wal_path).map_err(|_| sidecar_unproven(stage))?;
            let wal_len = wal
                .handle
                .metadata()
                .map_err(|_| sidecar_unproven(stage))?
                .len();
            // SHM 必须存在且为普通文件——两种形态都不放宽。
            let shm_path = sidecar_path(&main.final_path, "-shm");
            if !vfs_path_budget_ok(&shm_path) {
                return Err(sidecar_unproven(stage));
            }
            let shm = d1::pin_existing(&shm_path).map_err(|_| sidecar_unproven(stage))?;
            if !shm
                .handle
                .metadata()
                .map_err(|_| sidecar_unproven(stage))?
                .is_file()
            {
                return Err(sidecar_unproven(stage));
            }
            // journal 必须已证缺席——两种形态都不放宽。
            if d1::probe_absence(&sidecar_path(&main.final_path, "-journal"))
                != d1::AbsenceProbe::Absent
            {
                return Err(sidecar_unproven(stage));
            }
            if wal_len == 0 {
                (DbFamily::WalStatic, Some(wal), Some(shm))
            } else {
                (DbFamily::Wal, Some(wal), Some(shm))
            }
        }
        _ => return Err(sidecar_unproven(stage)),
    };
    Ok(DbProof {
        stage,
        path: main.final_path.clone(),
        id: main.file_id,
        main,
        wal,
        shm,
        family,
    })
}

impl DbProof {
    /// 在本次 proof 下经命名代理 VFS 只读打开。
    ///
    /// 连接与 proof token 一返回就由调用方登记到 `Session`，配置也走统一
    /// 关闭出口；配置失败不会绕过 close/unpin 顺序提前释放目录 pin。
    fn open(&mut self) -> Result<(rusqlite::Connection, d1::GuardProof), ReaderError> {
        // 守门层取得同一对象的独立句柄；主 pin 与 proof token 都留到确认关闭后。
        d1::open_readonly_guarded(&self.main, self.wal.as_ref(), self.shm.as_ref(), &self.path)
            .map_err(|_| read_unavailable(self.stage))
    }

    fn configure(
        &self,
        conn: &rusqlite::Connection,
        busy_remaining: std::time::Duration,
    ) -> rusqlite::Result<()> {
        use rusqlite::config::DbConfig;
        conn.busy_timeout(busy_remaining)?;
        // 关闭时禁止 checkpoint：读取连接不得写主库/WAL。
        conn.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
        if !conn.db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE)? {
            return Err(rusqlite::Error::InvalidQuery);
        }
        conn.execute_batch("PRAGMA temp_store=MEMORY")?;
        Ok(())
    }
}

/// 静止形态的读后观察：对同一个已固定的 WAL 再取一次长度。
///
/// 只在基线为零长（静止形态）时适用；活跃形态不要求 WAL 长度恒定。
/// 返回 `Err` 即拒绝本次，调用方不得发布读取结果。
fn recheck_static_wal_len(proof: &DbProof) -> Result<(), ReaderError> {
    if proof.family != DbFamily::WalStatic {
        return Ok(());
    }
    let Some(wal) = proof.wal.as_ref() else {
        return Err(sidecar_unproven(proof.stage));
    };
    let len_now = wal
        .handle
        .metadata()
        .map_err(|_| sidecar_unproven(proof.stage))?
        .len();
    if len_now != 0 {
        return Err(sidecar_unproven(proof.stage));
    }
    Ok(())
}

// ============================================================
// state 索引行 / history 正文
// ============================================================

struct StateRow {
    source: String,
    archived: Option<i64>,
    rollout_path: Option<String>,
}

/// 读唯一 A 索引行（同一 state 读事务内参数化查询）。
fn read_state_row(
    conn: &rusqlite::Connection,
    thread_id: &str,
    diag: &mut ReaderDiagnostics,
) -> Result<Option<StateRow>, ReaderError> {
    let stage = ReaderStage::State;
    conn.execute_batch("BEGIN")
        .map_err(|error| map_sql_error(&error, stage))?;
    let result = (|| -> Result<Option<StateRow>, ReaderError> {
        // 打点边界：真正准备唯一 A 索引 SQL 之前。
        diag.state_index_query_attempts += 1;
        let mut stmt = conn
            .prepare("SELECT source, archived, rollout_path FROM threads WHERE id = ?1")
            .map_err(|error| map_sql_error(&error, stage))?;
        let mut rows = stmt
            .query([thread_id])
            .map_err(|error| map_sql_error(&error, stage))?;
        let Some(row) = rows.next().map_err(|error| map_sql_error(&error, stage))? else {
            return Ok(None);
        };
        let source = row
            .get::<_, Option<String>>(0)
            .map_err(|error| map_sql_error(&error, stage))?
            .unwrap_or_default();
        let archived = row
            .get::<_, Option<i64>>(1)
            .map_err(|error| map_sql_error(&error, stage))?;
        let rollout_path = row
            .get::<_, Option<String>>(2)
            .map_err(|error| map_sql_error(&error, stage))?;
        Ok(Some(StateRow {
            source,
            archived,
            rollout_path,
        }))
    })();
    match result {
        Ok(row) => {
            conn.execute_batch("COMMIT")
                .map_err(|error| map_sql_error(&error, stage))?;
            Ok(row)
        }
        Err(error) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(error)
        }
    }
}

/// 固定表存在性证明：查精确 `main.sqlite_schema`，不把 `no such table` 字符串当证明。
fn table_present(
    conn: &rusqlite::Connection,
    table: &str,
    stage: ReaderStage,
) -> Result<bool, ReaderError> {
    let mut stmt = conn
        .prepare("SELECT 1 FROM main.sqlite_schema WHERE type='table' AND name=?1")
        .map_err(|error| map_sql_error(&error, stage))?;
    let mut rows = stmt
        .query([table])
        .map_err(|error| map_sql_error(&error, stage))?;
    Ok(rows
        .next()
        .map_err(|error| map_sql_error(&error, stage))?
        .is_some())
}

/// 参数化读 A 最新回合状态（同一读事务内调用）。
fn latest_turn_status(
    conn: &rusqlite::Connection,
    thread_id: &str,
    stage: ReaderStage,
) -> Result<Option<String>, ReaderError> {
    let mut stmt = conn
        .prepare(
            "SELECT status FROM thread_turns WHERE thread_id = ?1 \
             ORDER BY rollout_ordinal DESC LIMIT 1",
        )
        .map_err(|error| map_sql_error(&error, stage))?;
    let mut rows = stmt
        .query([thread_id])
        .map_err(|error| map_sql_error(&error, stage))?;
    let Some(row) = rows.next().map_err(|error| map_sql_error(&error, stage))? else {
        return Ok(None);
    };
    match row.get::<_, Option<String>>(0) {
        Ok(Some(status)) => Ok(Some(status)),
        // 存在但不可辨识（NULL/非文本）：交给调用方按 StatusUnrecognized 处理。
        Ok(None) => Ok(Some(String::new())),
        Err(rusqlite::Error::FromSqlConversionFailure(..)) => Ok(Some(String::new())),
        Err(error) => Err(map_sql_error(&error, stage)),
    }
}

fn stop_sql_basis(stage: ReaderStage) -> Result<protocol::BusyBasis, ReaderError> {
    match stage {
        ReaderStage::History => Ok(protocol::BusyBasis::History),
        ReaderStage::State => Ok(protocol::BusyBasis::State),
        _ => Err(status_unrecognized(stage)),
    }
}

fn stop_read_transaction<T>(
    conn: &rusqlite::Connection,
    thread: &str,
    stage: ReaderStage,
    read: impl FnOnce(&rusqlite::Connection, &str, ReaderStage) -> Result<Option<T>, ReaderError>,
) -> Result<Option<T>, ReaderError> {
    conn.execute_batch("BEGIN")
        .map_err(|e| map_sql_error(&e, stage))?;
    // The narrow proof's read function distinguishes exact table/true absence from
    // malformed objects (VIEW, case alias, virtual table). No stale-state fallback.
    let result = read(conn, thread, stage);
    match result {
        Ok(value) => {
            conn.execute_batch("COMMIT")
                .map_err(|e| map_sql_error(&e, stage))?;
            Ok(value)
        }
        Err(error) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(error)
        }
    }
}

fn classify_status(status: &str) -> Option<bool> {
    match status {
        "inProgress" | "in_progress" => Some(true),
        "completed" | "failed" | "interrupted" => Some(false),
        _ => None,
    }
}

/// NQ 专用正文读取：自控 SQL 错误与行/字节预算，绝不 `filter_map(Result::ok)`。
fn read_thread_items(
    conn: &rusqlite::Connection,
    thread_id: &str,
    limit: u16,
    diag: &mut ReaderDiagnostics,
) -> Result<protocol::MessagesPage, ReaderError> {
    let stage = ReaderStage::History;
    // 行窗：`min(4096, max(500, 4*limit))`（limit 1–1000）。
    let window = (usize::from(limit).saturating_mul(4)).clamp(500, 4096);
    // 图片生成行的 `item_json` 天然可达数 MB，且**不产出任何正式正文**
    // （`project_thread_item` 没有 `imageGeneration` 分支）。旧实现会先把该
    // 载荷取成 `String`、计入正文预算，再在投影时丢弃——于是一条永不显示的
    // 图片载荷就能让整页文本不可读（2026-12-10 真实线程实测：2.4 MiB 行
    // → `LimitExceeded` → 对外 `nq_thread_missing`）。
    //
    // 修法（窄版 C）：在**查询投影**里对精确匹配的 `imageGeneration` 不取
    // `item_json`，用空串代替。行仍占原行窗位置（不改 `LIMIT` 语义、不先
    // `WHERE` 再 `LIMIT`），Rust 侧因此既不构造大 `String` 也不解析 JSON。
    // 只对这一个已证形态例外，未知类型不放宽。
    let sql = format!(
        "SELECT turn_id, item_type, \
         CASE WHEN item_type = 'imageGeneration' THEN '' ELSE item_json END, \
         created_at_ms FROM thread_items \
         WHERE thread_id = ?1 ORDER BY rollout_ordinal DESC LIMIT {window}"
    );
    // 打点边界：实际 thread_items SQL 的 prepare 入口之前。
    diag.history_body_query_attempts += 1;
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|error| map_sql_error(&error, stage))?;
    let mut rows = stmt
        .query([thread_id])
        .map_err(|error| map_sql_error(&error, stage))?;
    let mut items: Vec<(Option<String>, String, String, Option<i64>)> = Vec::new();
    let mut window_bytes: u64 = 0;
    while let Some(row) = rows.next().map_err(|error| map_sql_error(&error, stage))? {
        let turn_id = row
            .get::<_, Option<String>>(0)
            .map_err(|error| map_sql_error(&error, stage))?;
        let item_type = row
            .get::<_, String>(1)
            .map_err(|error| map_sql_error(&error, stage))?;
        // 先用 `ValueRef` 核字节数再转 owned：超限时不再先分配一份大 `String`。
        let item_json = {
            let raw = row
                .get_ref(2)
                .map_err(|error| map_sql_error(&error, stage))?;
            let text = match raw {
                rusqlite::types::ValueRef::Null => "",
                other => other.as_str().map_err(|_| read_unavailable(stage))?,
            };
            if text.len() as u64 > MAX_ROW_FIELD_BYTES {
                // 可投影行超限：仍整页拒绝，不跳过、不裁正文。
                return Err(protocol::ReaderError::new(
                    ReaderErrorCode::LimitExceeded,
                    ReaderStage::Business,
                ));
            }
            text.to_owned()
        };
        let ts = row
            .get::<_, Option<i64>>(3)
            .map_err(|error| map_sql_error(&error, stage))?;
        let row_bytes = turn_id.as_deref().map_or(0, str::len) as u64
            + item_type.len() as u64
            + item_json.len() as u64;
        if [
            turn_id.as_deref().map_or(0, str::len) as u64,
            item_type.len() as u64,
            item_json.len() as u64,
        ]
        .iter()
        .any(|bytes| *bytes > MAX_ROW_FIELD_BYTES)
            || window_bytes.saturating_add(row_bytes) > MAX_WINDOW_BYTES
        {
            // 越限整页拒绝：不裁正文、不跳过越限行。
            return Err(protocol::ReaderError::new(
                ReaderErrorCode::LimitExceeded,
                ReaderStage::Business,
            ));
        }
        // 打点边界：`rows.next()` 实际得到并通过字段预算的每个正文行。
        diag.history_body_rows += 1;
        window_bytes += row_bytes;
        items.push((turn_id, item_type, item_json, ts));
    }
    if items.is_empty() {
        return Err(not_found(stage));
    }
    items.reverse(); // 「最新在前」→ 文件序
    let mut messages = Vec::new();
    for (turn_id, item_type, item_json, ts) in &items {
        project_thread_item(&mut messages, turn_id.as_deref(), item_type, item_json, *ts);
    }
    // 与既有正式读同口径：取文件序尾部至多 limit 条，seq 重排。
    if messages.len() > usize::from(limit) {
        let cut = messages.len() - usize::from(limit);
        messages.drain(..cut);
    }
    for (index, message) in messages.iter_mut().enumerate() {
        message.seq = index as i64;
    }
    Ok(protocol::MessagesPage {
        messages,
        truncated: false,
        pending_cards: Vec::new(),
    })
}

/// 单条 `thread_items` 行 → 统一消息 DTO（字段形状对齐 `SessionMessage`）。
fn project_thread_item(
    out: &mut Vec<protocol::SessionMessage>,
    turn_id: Option<&str>,
    item_type: &str,
    item_json: &str,
    ts: Option<i64>,
) {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(item_json) else {
        return;
    };
    let turn_block = turn_id
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(|id| protocol::SessionMessageBlock::Turn {
            turn_id: id.to_string(),
        });
    let mut push_text = |role: &str, kind: &str, content: String, collapsed: bool| {
        out.push(protocol::SessionMessage {
            seq: 0,
            role: role.to_string(),
            kind: kind.to_string(),
            content,
            ts,
            tool_name: None,
            tool_args: None,
            collapsed,
            media: Vec::new(),
            blocks: turn_block.clone().into_iter().collect(),
        });
    };
    match item_type {
        "userMessage" => {
            let text = join_text_parts(value.get("content"));
            if !text.trim().is_empty() {
                push_text("user", "user", text, false);
            }
        }
        "agentMessage" => {
            let text = value
                .get("text")
                .and_then(|text| text.as_str())
                .unwrap_or_default();
            if !text.trim().is_empty() {
                if let Some((preamble, plan)) = crate::remote::content::split_proposed_plan(text) {
                    if !preamble.is_empty() {
                        push_text("assistant", "assistant", preamble, false);
                    }
                    push_text("assistant", "plan", plan, false);
                } else {
                    push_text("assistant", "assistant", text.to_string(), false);
                }
            }
        }
        "plan" => {
            let text = value
                .get("text")
                .and_then(|text| text.as_str())
                .or_else(|| value.get("plan").and_then(|plan| plan.as_str()))
                .map(String::from)
                .unwrap_or_else(|| join_text_parts(value.get("content")));
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                push_text("assistant", "plan", trimmed.to_string(), false);
            }
        }
        "commandExecution" => {
            let command = value
                .get("command")
                .and_then(|command| command.as_str())
                .unwrap_or_default();
            out.push(protocol::SessionMessage {
                seq: 0,
                role: "assistant".to_string(),
                kind: "tool-call".to_string(),
                content: if command.is_empty() {
                    "工具调用".to_string()
                } else {
                    command.to_string()
                },
                ts,
                tool_name: Some("exec".to_string()),
                tool_args: Some(serde_json::json!({ "command": command }).to_string()),
                collapsed: true,
                media: Vec::new(),
                blocks: turn_block.clone().into_iter().collect(),
            });
        }
        "reasoning" => {
            let text = value
                .get("summary")
                .and_then(|summary| summary.as_array())
                .map(|array| {
                    array
                        .iter()
                        .filter_map(|item| {
                            item.as_str().map(String::from).or_else(|| {
                                item.get("text")
                                    .and_then(|text| text.as_str())
                                    .map(String::from)
                            })
                        })
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_default();
            if !text.trim().is_empty() {
                push_text("assistant", "thinking", text, true);
            }
        }
        "fileChange" => {
            let paths: Vec<String> = value
                .get("changes")
                .and_then(|changes| changes.as_array())
                .map(|changes| {
                    changes
                        .iter()
                        .filter_map(|change| change.get("path").and_then(|path| path.as_str()))
                        .map(String::from)
                        .collect()
                })
                .unwrap_or_default();
            if !paths.is_empty() {
                out.push(protocol::SessionMessage {
                    seq: 0,
                    role: "assistant".to_string(),
                    kind: "tool-call".to_string(),
                    content: format!("修改 {}", paths.join(", ")),
                    ts,
                    tool_name: Some("file".to_string()),
                    tool_args: serde_json::to_string(
                        &value
                            .get("changes")
                            .cloned()
                            .unwrap_or(serde_json::Value::Null),
                    )
                    .ok(),
                    collapsed: true,
                    media: Vec::new(),
                    blocks: turn_block.clone().into_iter().collect(),
                });
            }
        }
        // imageView / 未知类型 → 跳过（与既有正式读同口径）。
        _ => {}
    }
}

fn join_text_parts(content: Option<&serde_json::Value>) -> String {
    let Some(content) = content else {
        return String::new();
    };
    if let Some(text) = content.as_str() {
        return text.to_string();
    }
    let Some(parts) = content.as_array() else {
        return String::new();
    };
    let mut out: Vec<String> = Vec::new();
    for item in parts {
        if let Some(text) = item.get("text").and_then(|text| text.as_str()) {
            out.push(text.to_string());
        }
    }
    out.join("")
}

// ============================================================
// 水位 / 追加证据 DTO 转换
// ============================================================

fn watermark_dto(watermark: &FormalWatermark) -> Result<protocol::Watermark, ReaderError> {
    let file_id = os_file_id_to_dto(
        (
            u64::from(watermark.file_identity.0),
            watermark.file_identity.1,
        ),
        ReaderStage::Rollout,
    )?;
    Ok(protocol::Watermark {
        file_id,
        file_created: watermark.file_created,
        session_meta_id: watermark.session_meta_id.clone(),
        file_len: watermark.file_len,
        record_count: watermark.record_count,
        prefix_sha256: hex32(&watermark.prefix_sha256),
    })
}

fn formal_watermark_from_dto(
    watermark: &protocol::Watermark,
) -> Result<FormalWatermark, ReaderError> {
    if !watermark.file_id.is_nonzero() {
        return Err(watermark_generation_changed());
    }
    let prefix_sha256 =
        decode_hex32(&watermark.prefix_sha256).ok_or_else(watermark_prefix_mismatch)?;
    Ok(FormalWatermark {
        file_identity: (watermark.file_id.volume, watermark.file_id.index),
        file_created: watermark.file_created,
        session_meta_id: watermark.session_meta_id.clone(),
        file_len: watermark.file_len,
        record_count: watermark.record_count,
        prefix_sha256,
    })
}

fn append_event_dto(event: &FormalTurnEvent) -> Result<protocol::AppendEvent, ReaderError> {
    Ok(match event {
        FormalTurnEvent::UserMessage { record_end, digest } => protocol::AppendEvent::UserMessage {
            record_end: *record_end,
            digest: protocol::Nullable(digest.as_ref().map(hex32)),
        },
        FormalTurnEvent::AbortedMarker { record_end } => protocol::AppendEvent::AbortedMarker {
            record_end: *record_end,
        },
        FormalTurnEvent::FormalAssistantReply { record_end } => {
            protocol::AppendEvent::FormalAssistantReply {
                record_end: *record_end,
            }
        }
        FormalTurnEvent::TurnStarted {
            record_end,
            turn_id,
        } => protocol::AppendEvent::TurnStarted {
            record_end: *record_end,
            turn_id: protocol::Nullable(checked_turn_id(turn_id.as_deref())?),
        },
        FormalTurnEvent::TurnComplete {
            record_end,
            turn_id,
        } => protocol::AppendEvent::TurnComplete {
            record_end: *record_end,
            turn_id: protocol::Nullable(checked_turn_id(turn_id.as_deref())?),
        },
        FormalTurnEvent::MalformedRecord { record_end } => protocol::AppendEvent::MalformedRecord {
            record_end: *record_end,
        },
    })
}

/// 追加证据回合 ID：≤256 UTF-8 字节（R6 §7），不截断后再比；越限整次拒绝。
fn checked_turn_id(turn_id: Option<&str>) -> Result<Option<String>, ReaderError> {
    match turn_id {
        None => Ok(None),
        Some(id) => {
            if id.len() > protocol::MAX_TURN_ID_UTF8_BYTES {
                return Err(append_limit_exceeded());
            }
            Ok(Some(id.to_string()))
        }
    }
}

// ============================================================
// 绑定会话
// ============================================================

struct RolloutBinding {
    pin: d1::PinnedFile,
    id: OsFileId,
}

struct Session<'a> {
    scope: ReaderScope<'a>,
    observer: &'a mut dyn ReaderObserver,
    diag: &'a mut ReaderDiagnostics,
    root: Option<RootsProof>,
    /// 本库 proof、连接与 proof token 一一对应；token 不得跨连接释放。
    state: Option<(DbProof, rusqlite::Connection, d1::GuardProof)>,
    history: Option<DbProof>,
    history_conn: Option<(rusqlite::Connection, d1::GuardProof)>,
    history_proven_absent: bool,
    rollout: Option<RolloutBinding>,
    busy_deadline: std::time::Instant,
}

impl<'a> Session<'a> {
    // --------------------------------------------------------
    // 七操作分派
    // --------------------------------------------------------

    fn run(&mut self, args: &protocol::ReaderArgs) -> Result<protocol::ReaderSuccess, ReaderError> {
        use protocol::ReaderArgs as Args;
        match args {
            Args::ResolveApprovedA(roots) => self.run_resolve(&roots.roots),
            Args::VerifyBoundA(expected) => {
                self.bind(expected)?;
                Ok(protocol::ReaderSuccess::VerifyBoundA)
            }
            Args::ReadMessagesA(messages) => {
                self.bind(&messages.expected)?;
                self.read_messages(messages.limit)
            }
            Args::ReadBusyA(expected) => {
                self.bind(expected)?;
                self.read_busy()
            }
            Args::CaptureWatermarkA(expected) => {
                self.bind(expected)?;
                self.capture_watermark()
            }
            Args::VerifyWatermarkA(verify) => {
                self.bind(&verify.expected)?;
                self.verify_watermark(&verify.watermark)
            }
            Args::CaptureStopProofA(capture) => {
                self.bind(&capture.expected)?;
                self.capture_stop_proof(&capture.expected, &capture.target_turn_id)
            }
            Args::ReadStopProofA(read) => {
                self.bind(&read.expected)?;
                self.read_stop_proof(&read.expected, &read.pre)
            }
            Args::ReadAppendEvidenceA(append) => {
                self.bind(&append.expected)?;
                self.read_append_evidence(&append.watermark, append.stored_user_end.0)
            }
        }
    }

    // --------------------------------------------------------
    // ResolveApprovedA
    // --------------------------------------------------------

    fn run_resolve(
        &mut self,
        roots: &protocol::Roots,
    ) -> Result<protocol::ReaderSuccess, ReaderError> {
        let root = pin_roots(roots, None)?;
        let codex_home = root.codex_home.clone();
        let codex_home_final = root.codex_home_final.clone();
        let root_id = root.codex_home_id;
        let discovered = discover_fixed_roots(&codex_home)?;
        self.root = Some(root);

        // state：证明 → 伴随基线 → 打开（立即登记，确保任何后续失败都走显式关闭）。
        let mut state = prove_db(
            ReaderStage::State,
            &codex_home_final,
            root_id,
            &discovered.state,
            None,
            #[cfg(feature = "native-queue-reader-tests")]
            self.diag,
        )?;
        self.observer.reached(ReaderPoint::AfterSidecarBaseline)?;
        let busy_remaining = self.busy_remaining();
        let (state_conn, state_proof) = state.open()?;
        // 先登记，再配置；配置失败也走 finish 的统一 close/unpin 出口。
        self.state = Some((state, state_conn, state_proof));
        self.configure_state(busy_remaining)?;
        self.observer.reached(ReaderPoint::AfterSqliteOpen)?;
        let row = {
            let state_conn = self
                .state
                .as_ref()
                .map(|(_, conn, _)| conn)
                .ok_or_else(|| binding_mismatch(ReaderStage::State))?;
            read_state_row(state_conn, self.scope.thread_id, &mut *self.diag)?
        };
        let Some(row) = row else {
            return Err(not_found(ReaderStage::State));
        };
        if row.archived != Some(0) || !is_app_source(&row.source) {
            return Err(source_unproven(ReaderStage::State));
        }
        let (state_id, state_path) = self
            .state
            .as_ref()
            .map(|(proof, _, _)| (proof.id, proof.path.clone()))
            .ok_or_else(|| binding_mismatch(ReaderStage::State))?;
        self.observer.reached(ReaderPoint::AfterStateVerified)?;

        // rollout：索引指针 → 单开并 pin → 同句柄首行。
        let raw_pointer = row
            .rollout_path
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| not_found(ReaderStage::Rollout))?;
        self.pin_rollout(&codex_home_final, root_id, raw_pointer, None, false)?;
        self.observer.reached(ReaderPoint::AfterRolloutVerified)?;
        let identity = {
            let Some(rollout) = self.rollout.as_mut() else {
                return Err(binding_mismatch(ReaderStage::Rollout));
            };
            self.diag.rollout_identity_checks += 1;
            crate::remote::content::verify_codex_app_rollout_identity_from_file(
                &mut rollout.pin.handle,
                self.scope.thread_id,
            )
            .map_err(|_| source_unproven(ReaderStage::Rollout))?
        };
        if identity.session_meta_id != self.scope.thread_id {
            return Err(source_unproven(ReaderStage::Rollout));
        }
        let rollout_id = self
            .rollout
            .as_ref()
            .map(|bound| bound.id)
            .ok_or_else(|| binding_mismatch(ReaderStage::Rollout))?;
        let rollout_path = self
            .rollout
            .as_ref()
            .and_then(|bound| bound.pin.final_path.to_str().map(str::to_string))
            .ok_or_else(invalid_roots)?;

        // history：对象或已证缺席（rollout 已在它之前证明）。
        let (history_path, history_id) = self.take_history_object(
            &discovered.history,
            &discovered.history_fallback,
            &codex_home_final,
            root_id,
        )?;

        let expected = protocol::Expected {
            roots: roots.clone(),
            root_id: os_file_id_to_dto(root_id, ReaderStage::Roots)?,
            state: protocol::LocatedObject {
                path: path_text(&state_path)?,
                file_id: os_file_id_to_dto(state_id, ReaderStage::State)?,
            },
            history: protocol::MaybeAbsentObject {
                path: path_text(&history_path)?,
                file_id: protocol::Nullable(match history_id {
                    Some(id) => Some(os_file_id_to_dto(id, ReaderStage::History)?),
                    None => None,
                }),
            },
            rollout: protocol::LocatedObject {
                path: rollout_path,
                file_id: os_file_id_to_dto(rollout_id, ReaderStage::Rollout)?,
            },
            source: row.source,
            originator: identity.originator,
            session_meta: protocol::SessionMetaExpectation {
                id: identity.session_meta_id,
                source: protocol::Nullable(identity.source),
            },
        };
        Ok(protocol::ReaderSuccess::ResolveApprovedA(expected))
    }

    // --------------------------------------------------------
    // 共用首段（非 Resolve）
    // --------------------------------------------------------

    fn bind(&mut self, expected: &protocol::Expected) -> Result<(), ReaderError> {
        let root = pin_roots(&expected.roots, Some(expected.root_id))?;
        let codex_home_final = root.codex_home_final.clone();
        let root_id = root.codex_home_id;

        // state/history 只能根下固定版式库名，且父目录就是已证 `.codex` 根。
        if !fixed_db_path_matches(&expected.state.path, &root.codex_home, is_fixed_state_name) {
            return Err(binding_mismatch(ReaderStage::State));
        }
        if !fixed_db_path_matches(
            &expected.history.path,
            &root.codex_home,
            is_fixed_history_name,
        ) {
            return Err(binding_mismatch(ReaderStage::History));
        }
        self.root = Some(root);

        // state：证明 → 伴随基线 → 打开（立即登记，确保任何后续失败都走显式关闭）。
        let mut state = prove_db(
            ReaderStage::State,
            &codex_home_final,
            root_id,
            Path::new(&expected.state.path),
            Some(expected.state.file_id),
            #[cfg(feature = "native-queue-reader-tests")]
            self.diag,
        )?;
        self.observer.reached(ReaderPoint::AfterSidecarBaseline)?;
        let busy_remaining = self.busy_remaining();
        let (state_conn, state_proof) = state.open()?;
        // 先登记，再配置；配置失败也走 finish 的统一 close/unpin 出口。
        self.state = Some((state, state_conn, state_proof));
        self.configure_state(busy_remaining)?;
        self.observer.reached(ReaderPoint::AfterSqliteOpen)?;
        let row = {
            let state_conn = self
                .state
                .as_ref()
                .map(|(_, conn, _)| conn)
                .ok_or_else(|| binding_mismatch(ReaderStage::State))?;
            read_state_row(state_conn, self.scope.thread_id, &mut *self.diag)?
        };
        let Some(row) = row else {
            return Err(not_found(ReaderStage::State));
        };
        if row.archived != Some(0) || !is_app_source(&row.source) || row.source != expected.source {
            return Err(source_unproven(ReaderStage::State));
        }
        self.observer.reached(ReaderPoint::AfterStateVerified)?;

        // rollout：索引指针先纯文本对位，再单开并 pin，首行从同一句柄读取。
        let raw_pointer = row
            .rollout_path
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| binding_mismatch(ReaderStage::Rollout))?;
        if !super::same_bound_path_text(raw_pointer, Path::new(&expected.rollout.path)) {
            // 指针已变 = 原绑定记录不再被索引引用；绝不打开替代对象。
            return Err(binding_mismatch(ReaderStage::Rollout));
        }
        self.pin_rollout(
            &codex_home_final,
            root_id,
            &expected.rollout.path,
            Some(expected.rollout.file_id),
            true,
        )?;
        self.observer.reached(ReaderPoint::AfterRolloutVerified)?;
        {
            let Some(rollout) = self.rollout.as_mut() else {
                return Err(binding_mismatch(ReaderStage::Rollout));
            };
            self.diag.rollout_identity_checks += 1;
            let identity = crate::remote::content::verify_codex_app_rollout_identity_from_file(
                &mut rollout.pin.handle,
                &expected.session_meta.id,
            )
            .map_err(|_| source_unproven(ReaderStage::Rollout))?;
            if identity.session_meta_id != expected.session_meta.id
                || identity.source != expected.session_meta.source.0
                || identity.originator != expected.originator
            {
                return Err(source_unproven(ReaderStage::Rollout));
            }
        }

        // history：已绑定 → 钉住并证伴随；启动缺席 → 本次仍必须已证缺席。
        match expected.history.file_id.0 {
            Some(history_id) => {
                let proof = prove_db(
                    ReaderStage::History,
                    &codex_home_final,
                    root_id,
                    Path::new(&expected.history.path),
                    Some(history_id),
                    #[cfg(feature = "native-queue-reader-tests")]
                    self.diag,
                )?;
                self.observer.reached(ReaderPoint::AfterHistoryPinned)?;
                self.observer.reached(ReaderPoint::AfterSidecarBaseline)?;
                self.history = Some(proof);
            }
            None => match d1::probe_absence(Path::new(&expected.history.path)) {
                d1::AbsenceProbe::Absent => {
                    self.observer.reached(ReaderPoint::AfterHistoryPinned)?;
                    self.observer.reached(ReaderPoint::AfterSidecarBaseline)?;
                    self.history_proven_absent = true;
                }
                d1::AbsenceProbe::Present => {
                    // 启动未绑定 → 同路径后来出现任何对象都不得补用。
                    return Err(binding_mismatch(ReaderStage::History));
                }
                d1::AbsenceProbe::Unproven(_) => {
                    return Err(sidecar_unproven(ReaderStage::History));
                }
            },
        }
        Ok(())
    }

    /// Resolve 专用：history 对象取已发现固定名并钉住；无对象时证明已证缺席。
    fn take_history_object(
        &mut self,
        discovered: &Option<PathBuf>,
        fallback: &Path,
        codex_home_final: &Path,
        root_id: OsFileId,
    ) -> Result<(PathBuf, Option<OsFileId>), ReaderError> {
        if let Some(path) = discovered {
            let proof = prove_db(
                ReaderStage::History,
                codex_home_final,
                root_id,
                path,
                None,
                #[cfg(feature = "native-queue-reader-tests")]
                self.diag,
            )?;
            let id = proof.id;
            let final_path = proof.path.clone();
            self.observer.reached(ReaderPoint::AfterHistoryPinned)?;
            self.observer.reached(ReaderPoint::AfterSidecarBaseline)?;
            self.history = Some(proof);
            return Ok((final_path, Some(id)));
        }
        match d1::probe_absence(fallback) {
            d1::AbsenceProbe::Absent => {
                self.observer.reached(ReaderPoint::AfterHistoryPinned)?;
                self.observer.reached(ReaderPoint::AfterSidecarBaseline)?;
                self.history_proven_absent = true;
                Ok((fallback.to_path_buf(), None))
            }
            d1::AbsenceProbe::Present | d1::AbsenceProbe::Unproven(_) => {
                Err(sidecar_unproven(ReaderStage::History))
            }
        }
    }

    fn pin_rollout(
        &mut self,
        codex_home_final: &Path,
        root_id: OsFileId,
        path_text: &str,
        expected_id: Option<protocol::FileId>,
        bound_mode: bool,
    ) -> Result<(), ReaderError> {
        let path = Path::new(path_text);
        if !vfs_path_budget_ok(path) {
            return Err(invalid_roots());
        }
        reject_reparse_components(path).map_err(|_| reparse_or_cross_root())?;
        let pin = d1::pin_existing(path).map_err(|_| {
            if bound_mode {
                binding_mismatch(ReaderStage::Rollout)
            } else {
                not_found(ReaderStage::Rollout)
            }
        })?;
        // 实际取得 rollout 叶文件 OS 句柄后立即计数（即使后续身份不符）。
        self.diag.rollout_open_count += 1;
        if let Some(expected) = expected_id {
            if pin.file_id != (u64::from(expected.volume), expected.index) {
                return Err(binding_mismatch(ReaderStage::Rollout));
            }
            if normalize_windows_path_text(&pin.final_path.to_string_lossy())
                != normalize_windows_path_text(&path.to_string_lossy())
            {
                return Err(binding_mismatch(ReaderStage::Rollout));
            }
        }
        if pin.file_id.0 != root_id.0 {
            return Err(reparse_or_cross_root());
        }
        let canon_final =
            std::fs::canonicalize(&pin.final_path).map_err(|_| not_found(ReaderStage::Rollout))?;
        if !canon_final.starts_with(codex_home_final) {
            return Err(reparse_or_cross_root());
        }
        self.rollout = Some(RolloutBinding {
            id: pin.file_id,
            pin,
        });
        Ok(())
    }

    // --------------------------------------------------------
    // ReadMessagesA
    // --------------------------------------------------------

    fn read_messages(&mut self, limit: u16) -> Result<protocol::ReaderSuccess, ReaderError> {
        let busy_remaining = self.busy_remaining();
        let (conn, proof) = {
            let Some(history) = self.history.as_mut() else {
                return Err(not_found(ReaderStage::History));
            };
            history.open()?
        };
        // 连接一建立就登记：token 随连接走，后续任何拒绝都走统一关闭出口。
        self.history_conn = Some((conn, proof));
        self.configure_history(busy_remaining)?;
        self.observer.reached(ReaderPoint::AfterSqliteOpen)?;
        let mut messages = {
            let conn = self
                .history_conn
                .as_ref()
                .map(|(conn, _)| conn)
                .ok_or_else(|| binding_mismatch(ReaderStage::History))?;
            read_thread_items(conn, self.scope.thread_id, limit, &mut *self.diag)?
        };
        if let Some(rollout) = self.rollout.as_mut() {
            messages.pending_cards = scan_pending_cards_from_rollout(&mut rollout.pin.handle);
        }
        Ok(protocol::ReaderSuccess::ReadMessagesA(messages))
    }

    // --------------------------------------------------------
    // ReadBusyA
    // --------------------------------------------------------

    fn read_busy(&mut self) -> Result<protocol::ReaderSuccess, ReaderError> {
        use protocol::{BusyBasis, BusyResult, BusyState};
        if self.state.is_none() {
            return Err(binding_mismatch(ReaderStage::State));
        }

        // 先 history：只有「已证缺席 / 固定表不存在 / A 零行」才允许回退 state。
        let mut fallback_to_state = self.history_proven_absent;
        if self.history.is_some() {
            let busy_remaining = self.busy_remaining();
            let (conn, proof) = {
                let Some(history) = self.history.as_mut() else {
                    return Err(binding_mismatch(ReaderStage::History));
                };
                history.open()?
            };
            // 连接一建立就登记：token 随连接走，后续任何拒绝都走统一关闭出口。
            self.history_conn = Some((conn, proof));
            self.configure_history(busy_remaining)?;
            self.observer.reached(ReaderPoint::AfterSqliteOpen)?;
            // 同一读事务：先证固定表存在/缺席，再参数化查 A 最新回合。
            let outcome = {
                let conn = self
                    .history_conn
                    .as_ref()
                    .map(|(conn, _)| conn)
                    .ok_or_else(|| binding_mismatch(ReaderStage::History))?;
                conn.execute_batch("BEGIN")
                    .map_err(|error| map_sql_error(&error, ReaderStage::History))?;
                let outcome = (|| -> Result<(bool, Option<String>), ReaderError> {
                    let present = table_present(conn, "thread_turns", ReaderStage::History)?;
                    if !present {
                        return Ok((false, None));
                    }
                    self.diag.history_status_queries += 1;
                    let status =
                        latest_turn_status(conn, self.scope.thread_id, ReaderStage::History)?;
                    Ok((true, status))
                })();
                match outcome {
                    Ok(value) => {
                        conn.execute_batch("COMMIT")
                            .map_err(|error| map_sql_error(&error, ReaderStage::History))?;
                        value
                    }
                    Err(error) => {
                        let _ = conn.execute_batch("ROLLBACK");
                        return Err(error);
                    }
                }
            };
            match outcome {
                (false, _) => fallback_to_state = true,
                (true, Some(status)) => {
                    return match classify_status(&status) {
                        Some(true) => Ok(protocol::ReaderSuccess::ReadBusyA(BusyResult {
                            state: BusyState::Busy,
                            basis: BusyBasis::History,
                        })),
                        Some(false) => Ok(protocol::ReaderSuccess::ReadBusyA(BusyResult {
                            state: BusyState::Idle,
                            basis: BusyBasis::History,
                        })),
                        // 存在但值不可辨识：绝不回退 state 洗成空闲。
                        None => Err(status_unrecognized(ReaderStage::History)),
                    };
                }
                // 已证表中 A 零行 → 合法回退 state。
                (true, None) => fallback_to_state = true,
            }
        }
        if !fallback_to_state {
            return Err(read_unavailable(ReaderStage::History));
        }

        // state 回退：同一状态映射与 State basis；表/行亦确无 → NoEvidence。
        let Some((_, state_conn, _)) = self.state.as_ref() else {
            return Err(binding_mismatch(ReaderStage::State));
        };
        state_conn
            .execute_batch("BEGIN")
            .map_err(|error| map_sql_error(&error, ReaderStage::State))?;
        let outcome = (|| -> Result<(bool, Option<String>), ReaderError> {
            let present = table_present(state_conn, "thread_turns", ReaderStage::State)?;
            if !present {
                return Ok((false, None));
            }
            self.diag.state_status_queries += 1;
            let status = latest_turn_status(state_conn, self.scope.thread_id, ReaderStage::State)?;
            Ok((true, status))
        })();
        // 借用结束：读事务无论成败都结清。
        let outcome = match outcome {
            Ok(value) => {
                state_conn
                    .execute_batch("COMMIT")
                    .map_err(|error| map_sql_error(&error, ReaderStage::State))?;
                value
            }
            Err(error) => {
                let _ = state_conn.execute_batch("ROLLBACK");
                return Err(error);
            }
        };
        match outcome {
            (false, _) | (true, None) => Ok(protocol::ReaderSuccess::ReadBusyA(BusyResult {
                state: BusyState::NoEvidence,
                basis: BusyBasis::None,
            })),
            (true, Some(status)) => match classify_status(&status) {
                Some(true) => Ok(protocol::ReaderSuccess::ReadBusyA(BusyResult {
                    state: BusyState::Busy,
                    basis: BusyBasis::State,
                })),
                Some(false) => Ok(protocol::ReaderSuccess::ReadBusyA(BusyResult {
                    state: BusyState::Idle,
                    basis: BusyBasis::State,
                })),
                None => Err(status_unrecognized(ReaderStage::State)),
            },
        }
    }

    // #239 narrow proof. The same bound reader owns all handles and closes them before replying.
    // ReadBusyA alone does not identify a turn; query exact latest turn ID + status and reject
    // duplicate latest ordinals, duplicate IDs, missing fields, or unrecognized statuses.
    fn stop_turn_status(&mut self) -> Result<(String, i64, String, ReaderStage), ReaderError> {
        fn latest(
            conn: &rusqlite::Connection,
            thread: &str,
            stage: ReaderStage,
        ) -> Result<Option<(String, i64, String)>, ReaderError> {
            use crate::remote::codex_native_queue_reader::stop_proof::{
                latest_turn, LatestTurnError,
            };
            latest_turn(conn, thread).map_err(|error| match error {
                LatestTurnError::Sql(error) => map_sql_error(&error, stage),
                LatestTurnError::Ambiguous => status_unrecognized(stage),
            })
        }
        // Prefer history exactly as read_busy does; no fallback for a malformed or ambiguous
        // table/status. Each before/after read is a separate short read transaction.
        if self.history.is_some() {
            if self.history_conn.is_none() {
                let remaining = self.busy_remaining();
                let (conn, proof) = self
                    .history
                    .as_mut()
                    .ok_or_else(|| binding_mismatch(ReaderStage::History))?
                    .open()?;
                self.history_conn = Some((conn, proof));
                self.configure_history(remaining)?;
                self.observer.reached(ReaderPoint::AfterSqliteOpen)?;
            }
            let conn = &self
                .history_conn
                .as_ref()
                .ok_or_else(|| binding_mismatch(ReaderStage::History))?
                .0;
            self.diag.history_status_queries += 1;
            if let Some(value) =
                stop_read_transaction(conn, self.scope.thread_id, ReaderStage::History, latest)?
            {
                return Ok((value.0, value.1, value.2, ReaderStage::History));
            }
        } else if !self.history_proven_absent {
            return Err(read_unavailable(ReaderStage::History));
        }
        let (_, conn, _) = self
            .state
            .as_ref()
            .ok_or_else(|| binding_mismatch(ReaderStage::State))?;
        self.diag.state_status_queries += 1;
        stop_read_transaction(conn, self.scope.thread_id, ReaderStage::State, latest)?
            .map(|value| (value.0, value.1, value.2, ReaderStage::State))
            .ok_or_else(|| status_unrecognized(ReaderStage::State))
    }

    fn stop_index_snapshot(
        &mut self,
        expected: &protocol::Expected,
    ) -> Result<crate::remote::codex_native_queue_reader::stop_proof::StopIndexRow, ReaderError>
    {
        use crate::remote::codex_native_queue_reader::stop_proof::{thread_index, LatestTurnError};
        let stage = ReaderStage::State;
        let (_, conn, _) = self.state.as_ref().ok_or_else(|| binding_mismatch(stage))?;
        self.diag.state_index_query_attempts += 1;
        let row =
            stop_read_transaction(conn, self.scope.thread_id, stage, |conn, thread, stage| {
                thread_index(conn, thread).map_err(|error| match error {
                    LatestTurnError::Sql(error) => map_sql_error(&error, stage),
                    LatestTurnError::Ambiguous => status_unrecognized(stage),
                })
            })?
            .ok_or_else(|| not_found(stage))?;
        if row.archived != 0 || row.source != expected.source || !is_app_source(&row.source) {
            return Err(source_unproven(stage));
        }
        if !super::same_bound_path_text(row.rollout_path.trim(), Path::new(&expected.rollout.path))
        {
            return Err(binding_mismatch(ReaderStage::Rollout));
        }
        let rollout = self
            .rollout
            .as_ref()
            .ok_or_else(|| binding_mismatch(ReaderStage::Rollout))?;
        let expected_id = (
            u64::from(expected.rollout.file_id.volume),
            expected.rollout.file_id.index,
        );
        if rollout.id != expected_id || file_stamp_lite(&rollout.pin.handle)?.id != expected_id {
            return Err(binding_mismatch(ReaderStage::Rollout));
        }
        if expected.history.file_id.0.is_none()
            && !matches!(
                d1::probe_absence(Path::new(&expected.history.path)),
                d1::AbsenceProbe::Absent
            )
        {
            return Err(binding_mismatch(ReaderStage::History));
        }
        Ok(row)
    }

    fn stop_sample(
        &mut self,
        target: &str,
        pre: Option<&protocol::StopPreProof>,
    ) -> Result<
        (
            LiteStamp,
            crate::remote::codex_native_queue_reader::stop_proof::Scan,
        ),
        ReaderError,
    > {
        use crate::remote::codex_native_queue_reader::stop_proof;
        let rollout = self
            .rollout
            .as_mut()
            .ok_or_else(|| binding_mismatch(ReaderStage::Rollout))?;
        let stamp = file_stamp_lite(&rollout.pin.handle)?;
        if stamp.id != rollout.id || stamp.created == 0 {
            return Err(watermark_generation_changed());
        }
        if let Some(pre) = pre {
            let expected_id = (
                u64::from(pre.watermark.file_id.volume),
                pre.watermark.file_id.index,
            );
            if stamp.id != expected_id
                || stamp.created != pre.watermark.file_created
                || stamp.len < pre.watermark.file_len
            {
                return Err(watermark_generation_changed());
            }
        }
        self.diag.rollout_sample_reads += 1;
        rollout
            .pin
            .handle
            .seek(SeekFrom::Start(0))
            .map_err(|_| read_unavailable(ReaderStage::Rollout))?;
        let scan = stop_proof::scan(
            &mut rollout.pin.handle,
            stamp.len,
            self.scope.thread_id,
            target,
            pre,
        )
        .map_err(|_| snapshot_incomplete())?;
        if hex32(&sha256_prefix(&rollout.pin.handle, stamp.len)?) != scan.digest
            || file_stamp_lite(&rollout.pin.handle)? != stamp
        {
            return Err(watermark_prefix_mismatch());
        }
        Ok((stamp, scan))
    }

    fn stop_recheck_sample(&self, stamp: LiteStamp, digest: &str) -> Result<(), ReaderError> {
        let rollout = self
            .rollout
            .as_ref()
            .ok_or_else(|| binding_mismatch(ReaderStage::Rollout))?;
        if file_stamp_lite(&rollout.pin.handle)? != stamp
            || hex32(&sha256_prefix(&rollout.pin.handle, stamp.len)?) != digest
            || file_stamp_lite(&rollout.pin.handle)? != stamp
        {
            return Err(watermark_prefix_mismatch());
        }
        Ok(())
    }

    fn capture_stop_proof(
        &mut self,
        expected: &protocol::Expected,
        target: &str,
    ) -> Result<protocol::ReaderSuccess, ReaderError> {
        let original_index = self.stop_index_snapshot(expected)?;
        let before = self.stop_turn_status()?;
        let (stamp, scan) = self.stop_sample(target, None)?;
        let after = self.stop_turn_status()?;
        self.stop_recheck_sample(stamp, &scan.digest)?;
        if self.stop_index_snapshot(expected)? != original_index {
            return Err(binding_mismatch(ReaderStage::State));
        }
        if before != after
            || after.0 != target
            || classify_status(&after.2) != Some(true)
            || scan.current != target
            || scan.terminal != protocol::StopTerminal::None
            || scan.pending == protocol::StopPending::Unknown
        {
            return Err(status_unrecognized(ReaderStage::Rollout));
        }
        let proof = protocol::StopPreProof {
            watermark: protocol::Watermark {
                file_id: os_file_id_to_dto(stamp.id, ReaderStage::Rollout)?,
                file_created: stamp.created,
                session_meta_id: self.scope.thread_id.to_string(),
                file_len: stamp.len,
                record_count: scan.count,
                prefix_sha256: scan.digest,
            },
            anchor: protocol::StopTurnAnchor {
                turn_id: target.to_string(),
                start_ordinal: scan.start_ordinal,
                start_end: scan.start_end,
                sql_basis: stop_sql_basis(after.3)?,
                sql_ordinal: after.1,
                pending: scan.pending,
            },
            scope_sha256: protocol::StopPreProof::scope_digest(expected)
                .ok_or_else(snapshot_incomplete)?,
        };
        if !proof.eligible(expected, target) {
            return Err(snapshot_incomplete());
        }
        Ok(protocol::ReaderSuccess::CaptureStopProofA(proof))
    }

    fn read_stop_proof(
        &mut self,
        expected: &protocol::Expected,
        pre: &protocol::StopPreProof,
    ) -> Result<protocol::ReaderSuccess, ReaderError> {
        use protocol::{BusyState, StopTerminal};
        let target = &pre.anchor.turn_id;
        if !pre.eligible(expected, target) {
            return Err(binding_mismatch(ReaderStage::Rollout));
        }
        let original_index = self.stop_index_snapshot(expected)?;
        let before = self.stop_turn_status()?;
        let (stamp, scan) = self.stop_sample(target, Some(pre))?;
        let after = self.stop_turn_status()?;
        self.stop_recheck_sample(stamp, &scan.digest)?;
        if self.stop_index_snapshot(expected)? != original_index {
            return Err(binding_mismatch(ReaderStage::State));
        }
        if before != after || after.0 != scan.current {
            return Err(status_unrecognized(ReaderStage::Rollout));
        }
        let busy = if classify_status(&after.2) == Some(true) {
            BusyState::Busy
        } else {
            BusyState::Idle
        };
        if after.0 == *target
            && match scan.terminal {
                StopTerminal::None => busy != BusyState::Busy,
                StopTerminal::Interrupted => after.2 != "interrupted",
                StopTerminal::OtherTerminal => !matches!(after.2.as_str(), "completed" | "failed"),
            }
        {
            return Err(status_unrecognized(ReaderStage::Rollout));
        }
        let proof = protocol::StopProof {
            target_turn_id: target.clone(),
            terminal: scan.terminal,
            terminal_end: protocol::Nullable(scan.terminal_end),
            current_turn_id: scan.current,
            current_sql_basis: stop_sql_basis(after.3)?,
            current_sql_ordinal: after.1,
            busy_state: busy,
            pending: scan.pending,
            complete: true,
            same_scope: true,
            prefix_verified: true,
            sample_len: stamp.len,
            pre_binding_sha256: pre
                .binding_digest(expected)
                .ok_or_else(snapshot_incomplete)?,
        };
        if !proof.matches_pre(expected, pre) {
            return Err(snapshot_incomplete());
        }
        Ok(protocol::ReaderSuccess::ReadStopProofA(proof))
    }

    // --------------------------------------------------------
    // CaptureWatermarkA
    // --------------------------------------------------------

    fn capture_watermark(&mut self) -> Result<protocol::ReaderSuccess, ReaderError> {
        let Some(rollout) = self.rollout.as_mut() else {
            return Err(binding_mismatch(ReaderStage::Rollout));
        };
        self.diag.rollout_sample_reads += 1;
        let snapshot = codex_formal_history::read_exact_formal_snapshot_from_file(
            &mut rollout.pin.handle,
            rollout.id,
            self.scope.thread_id,
        )
        .map_err(|_| snapshot_incomplete())?;
        // 解析后的首行证据仍须与已证明 A 逐字相符（同次样本核验）。
        if snapshot.watermark.session_meta_id != self.scope.thread_id {
            return Err(source_unproven(ReaderStage::Rollout));
        }
        let watermark = watermark_dto(&snapshot.watermark)?;
        Ok(protocol::ReaderSuccess::CaptureWatermarkA(watermark))
    }

    // --------------------------------------------------------
    // VerifyWatermarkA
    // --------------------------------------------------------

    fn verify_watermark(
        &mut self,
        watermark: &protocol::Watermark,
    ) -> Result<protocol::ReaderSuccess, ReaderError> {
        let Some(rollout) = self.rollout.as_ref() else {
            return Err(binding_mismatch(ReaderStage::Rollout));
        };
        let expected_digest =
            decode_hex32(&watermark.prefix_sha256).ok_or_else(watermark_prefix_mismatch)?;
        self.diag.rollout_sample_reads += 1;
        let stamp = file_stamp_lite(&rollout.pin.handle)?;
        let expected_id = (u64::from(watermark.file_id.volume), watermark.file_id.index);
        if stamp.id != rollout.id
            || stamp.id != expected_id
            || stamp.created != watermark.file_created
            || stamp.len != watermark.file_len
            || watermark.session_meta_id != self.scope.thread_id
        {
            return Err(watermark_generation_changed());
        }
        // seek 0，有界缓冲流式**两次**读恰好冻结前缀长度；每遍 SHA-256 必须与冻结值相等。
        for _ in 0..2 {
            let digest = sha256_prefix(&rollout.pin.handle, watermark.file_len)?;
            if digest != expected_digest {
                return Err(watermark_prefix_mismatch());
            }
        }
        // 末尾用同一句柄复核戳与长度；mtime 仅辅助，不替代摘要。
        let after = file_stamp_lite(&rollout.pin.handle)?;
        if after.id != stamp.id || after.created != stamp.created || after.len != stamp.len {
            return Err(watermark_generation_changed());
        }
        Ok(protocol::ReaderSuccess::VerifyWatermarkA)
    }

    // --------------------------------------------------------
    // ReadAppendEvidenceA
    // --------------------------------------------------------

    fn read_append_evidence(
        &mut self,
        watermark: &protocol::Watermark,
        stored_user_end: Option<u64>,
    ) -> Result<protocol::ReaderSuccess, ReaderError> {
        let baseline = formal_watermark_from_dto(watermark)?;
        let Some(rollout) = self.rollout.as_mut() else {
            return Err(binding_mismatch(ReaderStage::Rollout));
        };
        self.diag.rollout_sample_reads += 1;
        let append = codex_formal_history::read_formal_turn_append_from_file_limited(
            &mut rollout.pin.handle,
            &baseline,
            protocol::MAX_APPEND_EVENTS,
            stored_user_end,
        )
        .map_err(|error| match error {
            FormalTurnAppendLimitError::Append(FormalAppendError::GenerationChanged) => {
                watermark_generation_changed()
            }
            FormalTurnAppendLimitError::Append(FormalAppendError::PrefixMismatch) => {
                append_prefix_mismatch()
            }
            FormalTurnAppendLimitError::LimitExceeded => append_limit_exceeded(),
        })?;
        if append.tail_incomplete() && append.last_complete_end() < watermark.file_len {
            // 半行落在冻结前缀内：前缀本身不是完整边界，不可归因。
            return Err(append_prefix_mismatch());
        }
        let sample_len = append.sample_len();
        let last_complete_end = append.last_complete_end();
        let tail_incomplete = append.tail_incomplete();
        let mut events = Vec::with_capacity(append.events.len());
        for event in &append.events {
            events.push(append_event_dto(event)?);
        }
        // `stored_user_end == null` 才返回 null；否则原位置 + 本次流式读取在完整记录边界捕获的摘要。
        let stored_user_anchor = match stored_user_end {
            None => protocol::Nullable(None),
            Some(end) => protocol::Nullable(Some(protocol::UserAnchor {
                record_end: end,
                digest: protocol::Nullable(append.stored_user_digest()),
            })),
        };
        // 整段恰有一条 `UserMessage` 时才存在唯一候选；摘要在流式读取该记录边界时捕获。
        let unique_user_candidate = match append.unique_user_candidate() {
            Some((end, digest)) => protocol::Nullable(Some(protocol::UserAnchor {
                record_end: end,
                digest: protocol::Nullable(Some(digest.to_string())),
            })),
            None => protocol::Nullable(None),
        };
        drop(append);
        Ok(protocol::ReaderSuccess::ReadAppendEvidenceA(
            protocol::AppendEvidence {
                events,
                tail_incomplete,
                sample_len,
                last_complete_end,
                stored_user_anchor,
                unique_user_candidate,
            },
        ))
    }

    // --------------------------------------------------------
    // 关闭出口（成功与业务拒绝共用）
    // --------------------------------------------------------

    fn finish(&mut self) -> Result<(), ReaderError> {
        self.diag.phase(ReaderClosePhase::StateReadTransactionEnded);
        // 停点失败也要继续关闭；关闭成功后返回停点错误。
        let mut observer_error = None;
        if let Err(error) = self.observer.reached(ReaderPoint::BeforeClose) {
            observer_error = Some(error);
        }
        // 静止形态的读后观察：对**同一个已固定**的 WAL 再取一次长度。
        //
        // 它是增量证据，不是全窗口无写入的证明：pin 只防删除与替换，不是内容锁。
        // 若期间有人写入后又被 checkpoint 归零，两次观察都可能为零。真正的发送
        // 前并发防线是冻结水位与临发两道复核（见交付流程），与本观察无关。
        //
        // 变为非零 = 读期间有帧进入 → 本次作废，不发布结果。
        // 取不到长度 = 无法观察 → 同样作废，不用读前结果代替。
        //
        // 字段类型注意：`self.state` 是 `Option<(DbProof, Connection, GuardProof)>`
        // 三元组，`self.history` 是 `Option<DbProof>`。两者形态不同，必须分别取。
        //
        // 错误合并进 `observer_error`：复核失败也必须继续走完显式关闭，
        // 关闭成功后才返回该错误；关闭失败优先。
        if observer_error.is_none() {
            let recheck = match self.state.as_ref() {
                Some((state_proof, _, _)) => recheck_static_wal_len(state_proof),
                None => Ok(()),
            }
            .and_then(|()| match self.history.as_ref() {
                Some(history_proof) => recheck_static_wal_len(history_proof),
                None => Ok(()),
            });
            if let Err(error) = recheck {
                observer_error = Some(error);
            }
        }
        // history 先关、state 后关；关闭成功前 proof 与全部 pin 保持有效。
        if let Some((conn, proof)) = self.history_conn.take() {
            if conn.close().is_err() {
                // 丢弃业务值；history proof/pins 与 state 一起留至进程终止。
                std::mem::forget(proof);
                std::mem::forget(self.history.take());
                std::mem::forget(self.state.take());
                std::mem::forget(self.rollout.take());
                std::mem::forget(self.root.take());
                return Err(close_failed());
            }
            // 连接确认关闭后才释放 history 专属 proof 与主库/伴随 pin。
            drop(proof);
            drop(self.history.take());
            self.diag.phase(ReaderClosePhase::HistoryConnectionClosed);
        }
        if let Some((state_proof, conn, proof)) = self.state.take() {
            if conn.close().is_err() {
                // 未确认关闭：state proof/pins 保留至进程终止，绝不记录假关闭。
                std::mem::forget(proof);
                std::mem::forget(state_proof);
                std::mem::forget(self.rollout.take());
                std::mem::forget(self.root.take());
                return Err(close_failed());
            }
            // 关闭成功后才释放 state 专属 proof 与主 pin —— R6-P02 要求
            // StateConnectionClosed 早于 MainPinReleased。
            drop(proof);
            drop(state_proof);
            self.diag.phase(ReaderClosePhase::StateConnectionClosed);
        }
        // 无参 release_guard 已移除：每个连接只注销自己的 proof，绝无跨库误释放。
        // 关闭成功后按固定顺序记录释放，再释放 rollout 与目录 pin。
        drop(self.history.take());
        self.diag.phase(ReaderClosePhase::MainPinReleased);
        self.diag.phase(ReaderClosePhase::CompanionPinsReleased);
        drop(self.rollout.take());
        self.diag.phase(ReaderClosePhase::RolloutHandleReleased);
        drop(self.root.take());
        self.diag.phase(ReaderClosePhase::SampleBytesDropped);
        match observer_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// 配置已登记的 state 连接；失败不在这里 close，交由 `finish` 统一出口。
    fn configure_state(&self, busy_remaining: std::time::Duration) -> Result<(), ReaderError> {
        let (proof, conn, _) = self
            .state
            .as_ref()
            .ok_or_else(|| binding_mismatch(ReaderStage::State))?;
        proof
            .configure(conn, busy_remaining)
            .map_err(|error| map_sql_error(&error, ReaderStage::State))
    }

    /// 配置已登记的 history 连接；失败同样交由 `finish` 统一出口。
    fn configure_history(&self, busy_remaining: std::time::Duration) -> Result<(), ReaderError> {
        let proof = self
            .history
            .as_ref()
            .ok_or_else(|| binding_mismatch(ReaderStage::History))?;
        let (conn, _) = self
            .history_conn
            .as_ref()
            .ok_or_else(|| binding_mismatch(ReaderStage::History))?;
        proof
            .configure(conn, busy_remaining)
            .map_err(|error| map_sql_error(&error, ReaderStage::History))
    }

    fn busy_remaining(&self) -> std::time::Duration {
        self.busy_deadline
            .saturating_duration_since(std::time::Instant::now())
    }
}

#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod tests {
    use super::project_thread_item;

    // 契约对齐：`remote/content.rs` 的 `SessionMessage` 注释规定 `kind` 取值
    // 为 `user / assistant / ...`，前端 `SessionDetail.tsx` 以 `m.kind ===
    // "user"` 判定用户气泡（左右区分）。隔离读者一旦把两者都输出 `"text"`，
    // 远程卡面就退化成单侧气泡。
    #[test]
    fn project_thread_item_emits_user_and_assistant_kinds() {
        let mut out = Vec::new();
        project_thread_item(
            &mut out,
            Some("turn-1"),
            "userMessage",
            r#"{"content":[{"type":"text","text":"hi"}]}"#,
            Some(1_700_000_000_000),
        );
        project_thread_item(
            &mut out,
            Some("turn-1"),
            "agentMessage",
            r#"{"text":"你好！有什么我可以帮你？"}"#,
            Some(1_700_000_001_000),
        );
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].role, "user");
        assert_eq!(out[0].kind, "user");
        assert_eq!(out[1].role, "assistant");
        assert_eq!(out[1].kind, "assistant");
    }

    #[test]
    fn project_thread_item_promotes_proposed_plan_and_plan_item() {
        let mut out = Vec::new();
        project_thread_item(
            &mut out,
            Some("turn-2"),
            "agentMessage",
            r#"{"text":"先说一句。\n<proposed_plan>\n# Plan\n- Step 1\n</proposed_plan>"}"#,
            Some(1_700_000_002_000),
        );
        project_thread_item(
            &mut out,
            Some("turn-3"),
            "plan",
            r##"{"text":"# Direct Plan\n- Do X"}"##,
            Some(1_700_000_003_000),
        );
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].kind, "assistant");
        assert_eq!(out[0].content, "先说一句。");
        assert_eq!(out[1].kind, "plan");
        assert_eq!(out[1].content, "# Plan\n- Step 1");
        assert_eq!(out[2].kind, "plan");
        assert_eq!(out[2].content, "# Direct Plan\n- Do X");
    }

    #[test]
    fn scan_pending_cards_detects_unpaired_question_and_respects_output_and_abort() {
        let lines = [
            r#"{"type":"event_msg","payload":{"type":"task_started"}}"#,
            r#"{"type":"response_item","payload":{"type":"function_call","name":"request_user_input","call_id":"c1","arguments":"{\"questions\":[{\"question\":\"Which option?\",\"options\":[{\"label\":\"Alpha\",\"description\":\"first\"},{\"label\":\"Beta\"}]}]}"}}"#,
        ];
        let cards = super::scan_pending_cards_from_tail(&lines.join("\n"));
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].id, "c1");
        assert_eq!(cards[0].source, "rollout_readonly");
        assert_eq!(cards[0].kind, super::protocol::PendingCardKind::Question);
        assert_eq!(cards[0].prompt, "Which option?");
        assert_eq!(cards[0].options.len(), 2);
        assert_eq!(cards[0].options[0].label, "Alpha");

        // 配对 output 后不再产出卡片
        let paired = [
            lines[0],
            lines[1],
            r#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"c1","output":"Alpha"}}"#,
        ];
        assert!(super::scan_pending_cards_from_tail(&paired.join("\n")).is_empty());

        // 回合中止后不再残留待决卡片
        let aborted = [
            lines[0],
            lines[1],
            r#"{"type":"event_msg","payload":{"type":"turn_aborted"}}"#,
        ];
        assert!(super::scan_pending_cards_from_tail(&aborted.join("\n")).is_empty());
    }

    #[test]
    fn scan_pending_cards_detects_plan_and_approval_notice() {
        let plan_lines = [
            r#"{"type":"event_msg","payload":{"type":"task_started"}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"<proposed_plan>\n# Ship\n1. Test\n</proposed_plan>"}]}}"#,
        ];
        let plan_cards = super::scan_pending_cards_from_tail(&plan_lines.join("\n"));
        assert_eq!(plan_cards.len(), 1);
        assert_eq!(plan_cards[0].kind, super::protocol::PendingCardKind::Plan);
        assert_eq!(plan_cards[0].prompt, "# Ship\n1. Test");

        let approval_lines = [
            r#"{"type":"event_msg","payload":{"type":"task_started"}}"#,
            r#"{"type":"event_msg","payload":{"type":"exec_approval_request","call_id":"ap1","command":"rm -rf tmp"}}"#,
        ];
        let approval_cards = super::scan_pending_cards_from_tail(&approval_lines.join("\n"));
        assert_eq!(approval_cards.len(), 1);
        assert_eq!(
            approval_cards[0].kind,
            super::protocol::PendingCardKind::ApprovalNotice
        );
        assert_eq!(approval_cards[0].id, "ap1");
        assert_eq!(approval_cards[0].prompt, "rm -rf tmp");
    }

    #[test]
    fn scan_pending_cards_detects_require_escalated_function_call_approvals() {
        let exec_lines = [
            r#"{"type":"event_msg","payload":{"type":"task_started"}}"#,
            r#"{"type":"response_item","payload":{"type":"function_call","name":"exec_command","call_id":"call_exec_1","arguments":"{\"cmd\":\"rm -rf tmp\",\"sandbox_permissions\":\"require_escalated\",\"justification\":\"cleanup\"}"}}"#,
        ];
        let cards = super::scan_pending_cards_from_tail(&exec_lines.join("\n"));
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].id, "call_exec_1");
        assert_eq!(cards[0].source, "rollout_readonly");
        assert_eq!(
            cards[0].kind,
            super::protocol::PendingCardKind::ApprovalNotice
        );
        assert!(!cards[0].allows_free_input);
        assert!(cards[0].options.is_empty());
        assert!(cards[0].prompt.contains("rm -rf tmp"));
        assert!(cards[0].prompt.contains("cleanup"));

        // 配对 function_call_output 后清除
        let paired = [
            exec_lines[0],
            exec_lines[1],
            r#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"call_exec_1","output":"ok"}}"#,
        ];
        assert!(super::scan_pending_cards_from_tail(&paired.join("\n")).is_empty());

        // task_complete / turn_aborted / <turn_aborted> 清除待决审批卡
        let task_done = [
            exec_lines[0],
            exec_lines[1],
            r#"{"type":"event_msg","payload":{"type":"task_complete"}}"#,
        ];
        assert!(super::scan_pending_cards_from_tail(&task_done.join("\n")).is_empty());

        let turn_aborted = [
            exec_lines[0],
            exec_lines[1],
            r#"{"type":"event_msg","payload":{"type":"turn_aborted"}}"#,
        ];
        assert!(super::scan_pending_cards_from_tail(&turn_aborted.join("\n")).is_empty());

        let marker_aborted = [
            exec_lines[0],
            exec_lines[1],
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<turn_aborted>user cancelled</turn_aborted>"}]}}"#,
        ];
        assert!(super::scan_pending_cards_from_tail(&marker_aborted.join("\n")).is_empty());

        // shell_command 同样识别
        let shell_lines = [
            r#"{"type":"event_msg","payload":{"type":"task_started"}}"#,
            r#"{"type":"response_item","payload":{"type":"function_call","name":"shell_command","call_id":"call_sh_1","arguments":"{\"command\":\"chmod +x run.sh\",\"sandbox_permissions\":\"require_escalated\",\"justification\":\"make executable\"}"}}"#,
        ];
        let sh_cards = super::scan_pending_cards_from_tail(&shell_lines.join("\n"));
        assert_eq!(sh_cards.len(), 1);
        assert_eq!(sh_cards[0].id, "call_sh_1");
        assert_eq!(
            sh_cards[0].kind,
            super::protocol::PendingCardKind::ApprovalNotice
        );
        assert!(sh_cards[0].prompt.contains("chmod +x run.sh"));
        assert!(sh_cards[0].prompt.contains("make executable"));
    }
}

/// 扫描 rollout 尾部最大字节数（只读，不影响正式历史读）。
const PENDING_CARD_TAIL_MAX_BYTES: u64 = 512 * 1024;

/// 从已绑定 rollout 句柄尾部只读扫描待决卡片快照（任务 11-A）。
/// 任何 I/O 失败都静默降级为空列表，不阻塞 `ReadMessagesA` 正文读取。
fn scan_pending_cards_from_rollout(file: &mut std::fs::File) -> Vec<protocol::PendingCardSnapshot> {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(len) = file.metadata().map(|m| m.len()) else {
        return Vec::new();
    };
    if len == 0 {
        return Vec::new();
    }
    let start = len.saturating_sub(PENDING_CARD_TAIL_MAX_BYTES);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return Vec::new();
    }
    let mut buf = Vec::new();
    if file
        .take(PENDING_CARD_TAIL_MAX_BYTES)
        .read_to_end(&mut buf)
        .is_err()
    {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&buf);
    let tail = if start > 0 {
        match text.find('\n') {
            Some(idx) => &text[idx + 1..],
            None => return Vec::new(),
        }
    } else {
        &text
    };
    scan_pending_cards_from_tail(tail)
}

/// 复用常驻编译的 `remote::content::scan_pending_cards_from_tail`，转为隔离读者协议结构。
pub(crate) fn scan_pending_cards_from_tail(tail: &str) -> Vec<protocol::PendingCardSnapshot> {
    crate::remote::content::scan_pending_cards_from_tail(tail)
        .into_iter()
        .map(|card| protocol::PendingCardSnapshot {
            id: card.id,
            source: card.source,
            kind: match card.kind {
                crate::remote::content::PendingCardKind::Question => {
                    protocol::PendingCardKind::Question
                }
                crate::remote::content::PendingCardKind::Plan => protocol::PendingCardKind::Plan,
                crate::remote::content::PendingCardKind::ApprovalNotice => {
                    protocol::PendingCardKind::ApprovalNotice
                }
            },
            prompt: card.prompt,
            options: card
                .options
                .into_iter()
                .map(|opt| protocol::PendingCardOption {
                    label: opt.label,
                    description: opt.description,
                })
                .collect(),
            allows_free_input: card.allows_free_input,
        })
        .collect()
}
