//! Windows 原生队列 · D1 守门层：最薄命名 VFS 代理 + 对象 pin（生产原语）。
//!
//! 来源：本文件原为 R5-0 可行性探针（`docs/engineering/decisions/
//! 2026-12-08-native-queue-p1-r3-architect-plan.md` §2 / §6 A1–A4 / §7）。
//! R6 起提升为生产守门层，由 `bound.rs` 的 `mod d1` 窄适配层经 10 个生产名字
//! （`pin_existing` / `probe_absence` / `pin_directory_chain` / `PinnedFile` /
//! `AbsenceProbe` / `arm_guard` / `disarm_guard` / `open_readonly_via_proxy` /
//! `register_proxy_vfs` / `SidecarBaseline`）接触；20 个 `r5_0_*` 探针与
//! 测试夹具已迁至 `windows_sqlite/probes.rs`（仅 `#[cfg(test)]` 编译）。
//!
//! 本文件提供的生产原语：
//!
//! 1. **对象 pin**：`pin_existing` / `PinnedFile`（`OPEN_EXISTING`、
//!    `FILE_FLAG_OPEN_REPARSE_POINT`、共享读/写、**无 delete sharing**）与
//!    `pin_directory_chain`（祖先目录全链 pin）；
//! 2. **缺席证明**：`probe_absence` / `AbsenceProbe`（只有
//!    `ERROR_FILE_NOT_FOUND` 才算缺席；`ERROR_PATH_NOT_FOUND`/权限/共享一律
//!    `Unproven`）；
//! 3. **命名 VFS 代理**：`register_proxy_vfs` + `arm_guard`/`disarm_guard` +
//!    `open_readonly_via_proxy`。逐字段复制锁定版 bundled `win32` VFS（`szOsFile`
//!    / `mxPathname` / `pAppData` / 其余回调全部透明转发），只拦 `xOpen` /
//!    `xAccess` / `xDelete`，用「先 pin、后放行」约束 SQLite 实际打开的对象；
//! 4. **FFI panic 边界**（R6 §2「FFI 不允许 panic 穿越」）：三个 `extern "C"`
//!    回调体全部包在 `catch_unwind` 内；panic 时记录 typed 守门错误、清
//!    `pMethods`、返回 fail-closed 错误码，绝不静默放行；
//! 5. **per-binding token 形态 API**：`GuardProof`（`try_arm` /
//!    `open_readonly` / `release`）。每个 proof 注册一个独立命名的 VFS，
//!    `GuardState` 按 VFS 指针登记在旁路表（`pAppData` 原样留给 win32），
//!    回调只按传入的 `sqlite3_vfs*` 取本 proof 状态；底 VFS `xOpen` 也收
//!    当前代理指针，使 `db->pVfs`
//!    与实际连接绑定。生产路径不再共享可覆盖的进程级 proof；
//!    `arm_guard`/`disarm_guard` 仅供 R5-0 探针使用。
//!
//! 编译门：父模块 `codex_native_queue_identity.rs` 已声明
//! `#[cfg(all(windows, debug_assertions, any(test, feature = "native-queue-*")))]`，
//! 本文件不重复加 `#[cfg(windows)]` 门；探针/夹具集中在 `probes.rs`。

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicPtr, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

use rusqlite::ffi;
use rusqlite::{Connection, OpenFlags};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{
    GetFileInformationByHandle, GetFinalPathNameByHandleW, BY_HANDLE_FILE_INFORMATION,
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_NAME_NORMALIZED, FILE_SHARE_READ, FILE_SHARE_WRITE,
};

/// 探针用命名 VFS。只注册一次，**不**设为默认。
const PROBE_VFS_NAME: &str = "nq_r5_0_probe_guard";

pub(crate) type FileId = (u64, u64);

// ===========================================================================
// 一、文件身份与 pin
// ===========================================================================

/// 一个「已按句柄证明、且以无 `FILE_SHARE_DELETE` 共享模式钉住」的对象。
///
/// 权限选择（对应架构 §2 第 1 条）：
/// - `GENERIC_READ` 单读访问：不阻碍 Codex App / SQLite 的读写打开；
/// - `FILE_SHARE_READ | FILE_SHARE_WRITE`、**不含 `FILE_SHARE_DELETE`**：
///   句柄存活期间 `DeleteFileW` / `MoveFileExW` 必然共享冲突（Windows 语义）；
/// - `FILE_FLAG_OPEN_REPARSE_POINT`：钉住的是名字本身，重解析点不会被跟随；
/// - 打开后同一句柄取 `FileId` + `GetFinalPathNameByHandleW` 最终路径。
pub(crate) struct PinnedFile {
    pub handle: File,
    pub file_id: FileId,
    pub final_path: PathBuf,
}

impl std::fmt::Debug for PinnedFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PinnedFile")
            .field("file_id", &self.file_id)
            .field("final_path", &self.final_path)
            .finish()
    }
}

/// 只有身份与最终路径，供 `xOpen` 后置核验使用（不携带句柄，避免把 pin 所有权搬进回调）。
#[derive(Debug, Clone)]
struct ExpectedObject {
    file_id: FileId,
    final_path: PathBuf,
}

impl PinnedFile {
    fn expected(&self) -> ExpectedObject {
        ExpectedObject {
            file_id: self.file_id,
            final_path: self.final_path.clone(),
        }
    }
}

fn file_id_and_final_path(handle: HANDLE) -> io::Result<(FileId, PathBuf)> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(handle, &mut info) }
        .map_err(|error| io::Error::other(format!("GetFileInformationByHandle: {error}")))?;
    if info.dwFileAttributes & (FILE_ATTRIBUTE_REPARSE_POINT.0 | FILE_ATTRIBUTE_DIRECTORY.0) != 0 {
        return Err(io::Error::other("reparse point or directory"));
    }
    let index = ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64;
    let id = (info.dwVolumeSerialNumber as u64, index);
    if id.0 == 0 || id.1 == 0 {
        return Err(io::Error::other("zero file identity"));
    }
    let mut buffer = vec![0u16; 32_768];
    let len = unsafe { GetFinalPathNameByHandleW(handle, &mut buffer, FILE_NAME_NORMALIZED) };
    if len == 0 || len as usize >= buffer.len() {
        return Err(io::Error::other("GetFinalPathNameByHandleW"));
    }
    Ok((
        id,
        PathBuf::from(String::from_utf16_lossy(&buffer[..len as usize])),
    ))
}

/// 以 `OPEN_EXISTING` 语义钉住一个已存在对象；不存在时不创建。
pub(crate) fn pin_existing(path: &Path) -> io::Result<PinnedFile> {
    let handle = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
        .open(path)?;
    let (file_id, final_path) = file_id_and_final_path(HANDLE(handle.as_raw_handle()))?;
    Ok(PinnedFile {
        handle,
        file_id,
        final_path,
    })
}

fn file_id_and_final_path_raw(raw: *mut c_void) -> io::Result<(FileId, PathBuf)> {
    if raw.is_null() || raw == usize::MAX as *mut c_void {
        return Err(io::Error::other("invalid handle"));
    }
    file_id_and_final_path(HANDLE(raw))
}

/// 缺席证明：只有 `ERROR_FILE_NOT_FOUND`（且不是 `ERROR_PATH_NOT_FOUND`）才算
/// 「名字缺席、父目录仍在」。其余（权限、共享冲突、路径丢失、重解析点）一律 `Unproven`。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum AbsenceProbe {
    Absent,
    Present,
    Unproven(u32),
}

pub(crate) fn probe_absence(path: &Path) -> AbsenceProbe {
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{GetFileAttributesW, INVALID_FILE_ATTRIBUTES};
    const ERROR_FILE_NOT_FOUND: u32 = 2;
    const ERROR_PATH_NOT_FOUND: u32 = 3;

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let attrs = unsafe { GetFileAttributesW(PCWSTR(wide.as_ptr())) };
    if attrs != INVALID_FILE_ATTRIBUTES {
        return AbsenceProbe::Present;
    }
    let code = unsafe { windows::Win32::Foundation::GetLastError().0 };
    if code == ERROR_FILE_NOT_FOUND {
        return AbsenceProbe::Absent;
    }
    if code == ERROR_PATH_NOT_FOUND {
        // 父目录都不在了：命名空间不再可信，不能当缺席。
        return AbsenceProbe::Unproven(code);
    }
    AbsenceProbe::Unproven(code)
}

/// Windows 路径文本归一（与 `identity.rs::normalize_windows_path_text` 同规则；
/// 探针自带一份，不依赖生产私有函数）。
pub(crate) fn normalize_path_text(value: &str) -> String {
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

fn same_path(left: &Path, right: &Path) -> bool {
    normalize_path_text(&left.to_string_lossy()) == normalize_path_text(&right.to_string_lossy())
}

/// 逐层钉住目录链（每个祖先到目标目录），阻止任一组件被重命名。
///
/// 目录必须 `FILE_FLAG_BACKUP_SEMANTICS` 才能打开；共享模式同样不含 `FILE_SHARE_DELETE`。
pub(crate) fn pin_directory_chain(path: &Path) -> io::Result<Vec<File>> {
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, OPEN_EXISTING,
    };

    let mut pins = Vec::new();
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component.as_os_str());
        if !current.is_absolute() {
            continue;
        }
        let wide: Vec<u16> = current
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let handle = unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                FILE_SHARE_READ.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                None,
            )
        }
        .map_err(|error| io::Error::other(format!("CreateFileW(dir): {error}")))?;
        let owned = unsafe { OwnedHandle::from_raw_handle(handle.0) };
        pins.push(File::from(owned));
    }
    Ok(pins)
}

// ===========================================================================
// 二、守门状态与命名 VFS 代理
// ===========================================================================

/// 伴随文件基线：已证明缺席，或已 pin 的现存对象。
pub(crate) enum SidecarBaseline {
    Absent,
    Present(PinnedFile),
}

/// 一次 VFS 回调的观测记录（给断言与失败原文用）。
#[derive(Debug, Clone)]
pub(crate) struct CallRecord {
    pub op: &'static str,
    pub kind: &'static str,
    pub path: String,
    pub flags: i32,
    pub outcome: String,
}

impl std::fmt::Display for CallRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} kind={} flags=0x{:x} outcome={} path={}",
            self.op, self.kind, self.flags, self.outcome, self.path
        )
    }
}

type StopHook = Box<dyn FnOnce() + Send>;

struct GuardState {
    armed: bool,
    main: Option<PinnedFile>,
    wal: Option<SidecarBaseline>,
    shm: Option<SidecarBaseline>,
    journal: Option<SidecarBaseline>,
    records: Vec<CallRecord>,
    /// `xAccess` 委托底层**之前**运行的一次性停点（`kind` 命中才触发）。
    access_stop: Option<(&'static str, StopHook)>,
    access_stop_runs: u32,
    /// `xOpen` 委托底层**之前**运行的一次性停点（`kind` 命中才触发）。
    open_stop: Option<(&'static str, StopHook)>,
    open_stop_runs: u32,
    /// 主库/WAL 的 post-open「实际句柄」核验计数。
    main_verifies: u32,
    main_mismatches: u32,
    wal_verifies: u32,
    wal_mismatches: u32,
}

impl GuardState {
    const fn new() -> GuardState {
        GuardState {
            armed: false,
            main: None,
            wal: None,
            shm: None,
            journal: None,
            records: Vec::new(),
            access_stop: None,
            access_stop_runs: 0,
            open_stop: None,
            open_stop_runs: 0,
            main_verifies: 0,
            main_mismatches: 0,
            wal_verifies: 0,
            wal_mismatches: 0,
        }
    }

    fn record(
        &mut self,
        op: &'static str,
        kind: &'static str,
        path: &str,
        flags: i32,
        outcome: impl Into<String>,
    ) {
        self.records.push(CallRecord {
            op,
            kind,
            path: path.to_string(),
            flags,
            outcome: outcome.into(),
        });
    }

    fn scope_paths(&self) -> Option<(String, String, String, String)> {
        let main = normalize_path_text(&self.main.as_ref()?.final_path.to_string_lossy());
        let wal = format!("{main}-wal");
        let shm = format!("{main}-shm");
        let journal = format!("{main}-journal");
        Some((main, wal, shm, journal))
    }
}

/// R5-0 探针专用状态。生产 proof 不碰这里；`arm_guard`/`disarm_guard`
/// 及 `guard()` 只服务 `probes.rs`，这样既有 20 个探针不用改夹具。
static PROBE_STATE: Mutex<GuardState> = Mutex::new(GuardState::new());

fn guard() -> MutexGuard<'static, GuardState> {
    PROBE_STATE
        .lock()
        .unwrap_or_else(|error| error.into_inner())
}

/// 守门状态登记表：`pAppData` 必须原样留给 win32（其 `winOpen` 会把
/// `pAppData` 当 `winVfsAppData*` 读取 I/O 方法表）。proof 状态按 VFS 指针
/// 存在这张旁路表里，回调只按传入的 `sqlite3_vfs*` 查自己的状态。
///
/// 表项存地址整数而不是裸指针，保证 `OnceLock<Mutex<_>>` 为 `Sync`。
static VFS_STATES: OnceLock<Mutex<BTreeMap<usize, usize>>> = OnceLock::new();

fn vfs_states() -> &'static Mutex<BTreeMap<usize, usize>> {
    VFS_STATES.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn bind_vfs_state(vfs: *mut ffi::sqlite3_vfs, state: &Mutex<GuardState>) {
    let key = vfs as usize;
    let value = state as *const Mutex<GuardState> as usize;
    vfs_states()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert(key, value);
}

fn unbind_vfs_state(vfs: *mut ffi::sqlite3_vfs) {
    vfs_states()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .remove(&(vfs as usize));
}

/// 从回调收到的 `sqlite3_vfs*` 取本 proof 的状态；不读全局代理、不改 `pAppData`。
///
/// 返回的引用生命周期由调用方保证：VFS 必须仍注册且 proof 仍存活。
unsafe fn state_from_vfs<'a>(vfs: *mut ffi::sqlite3_vfs) -> Option<&'a Mutex<GuardState>> {
    if vfs.is_null() {
        return None;
    }
    let state_addr = {
        let states = vfs_states()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        states.get(&(vfs as usize)).copied()?
    };
    Some(unsafe { &*(state_addr as *const Mutex<GuardState>) })
}

/// `nq_r5_0_probe_guard`：`zName` 必须是地址稳定的 C 串。
static PROBE_VFS_NAME_C: &CStr = c"nq_r5_0_probe_guard";
static BASE_VFS: AtomicPtr<ffi::sqlite3_vfs> = AtomicPtr::new(std::ptr::null_mut());
static PROXY_VFS: AtomicPtr<ffi::sqlite3_vfs> = AtomicPtr::new(std::ptr::null_mut());
static PROOF_VFS_SEQ: AtomicU64 = AtomicU64::new(0);
static REGISTER_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn register_lock() -> MutexGuard<'static, ()> {
    REGISTER_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|error| error.into_inner())
}

fn ensure_base_vfs() -> Result<*mut ffi::sqlite3_vfs, String> {
    let base = BASE_VFS.load(Ordering::SeqCst);
    if !base.is_null() {
        return Ok(base);
    }
    if unsafe { ffi::sqlite3_initialize() } != ffi::SQLITE_OK {
        return Err("sqlite3_initialize failed".to_string());
    }
    let base = unsafe { ffi::sqlite3_vfs_find(c"win32".as_ptr()) };
    if base.is_null() {
        return Err("win32 vfs not found".to_string());
    }
    BASE_VFS.store(base, Ordering::SeqCst);
    Ok(base)
}

/// 一个生产 proof 独占的命名 VFS 句柄；Drop 时先注销再释放 VFS，
/// 随后自动 drop 本 proof 的 `GuardState`（含主库/伴随 pins）。
struct ProofVfsHandle {
    /// 地址稳定的 VFS 名，`GuardProof::open_readonly` 按名字打开。
    name: CString,
    vfs: *mut ffi::sqlite3_vfs,
    state: Box<Mutex<GuardState>>,
}

impl Drop for ProofVfsHandle {
    fn drop(&mut self) {
        // 调用契约：连接已显式 close；此时没有 pFile->pVfs 再指向本 VFS。
        unsafe { ffi::sqlite3_vfs_unregister(self.vfs) };
        unbind_vfs_state(self.vfs);
        unsafe { drop(Box::from_raw(self.vfs)) };
    }
}

fn register_dedicated_vfs() -> Result<ProofVfsHandle, String> {
    let _held = register_lock();
    let base = ensure_base_vfs()?;
    let seq = PROOF_VFS_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    let name = CString::new(format!("nq_d1_guard_{}_{}", std::process::id(), seq))
        .map_err(|error| format!("proof vfs name: {error}"))?;
    let state = Box::new(Mutex::new(GuardState::new()));
    // 逐字段继承基础 VFS；pAppData 必须原样保留（win32 的 winOpen 要用它取 I/O 方法表）。
    // 只替换三个守门入口，状态走 VFS_STATES 旁路表。
    let mut vfs = unsafe { *base };
    vfs.zName = name.as_ptr().cast();
    vfs.xOpen = Some(proxy_x_open);
    vfs.xAccess = Some(proxy_x_access);
    vfs.xDelete = Some(proxy_x_delete);
    let boxed = Box::into_raw(Box::new(vfs));
    bind_vfs_state(boxed, &state);
    let rc = unsafe { ffi::sqlite3_vfs_register(boxed, 0) };
    if rc != ffi::SQLITE_OK {
        // 注册失败不能留下“已注册”状态，也不能泄漏刚建的 VFS。
        unbind_vfs_state(boxed);
        unsafe { drop(Box::from_raw(boxed)) };
        return Err(format!("sqlite3_vfs_register rc={rc}"));
    }
    Ok(ProofVfsHandle {
        name,
        vfs: boxed,
        state,
    })
}

/// 注册（或重复获取）测试专用命名 VFS。底层固定取锁定版 bundled `win32` VFS。
pub(crate) fn register_proxy_vfs() -> Result<(), String> {
    let _held = register_lock();
    if !PROXY_VFS.load(Ordering::SeqCst).is_null() {
        return Ok(());
    }
    let base = ensure_base_vfs()?;
    // 逐字段继承：iVersion / szOsFile / mxPathname / pAppData / 其余回调全部透明转发。
    // 只替换三个守门入口；探针状态走 VFS_STATES 旁路表，不覆盖 pAppData。
    let mut vfs = unsafe { *base };
    vfs.zName = PROBE_VFS_NAME_C.as_ptr().cast();
    vfs.xOpen = Some(proxy_x_open);
    vfs.xAccess = Some(proxy_x_access);
    vfs.xDelete = Some(proxy_x_delete);
    let boxed = Box::into_raw(Box::new(vfs));
    bind_vfs_state(boxed, &PROBE_STATE);
    let rc = unsafe { ffi::sqlite3_vfs_register(boxed, 0) };
    if rc != ffi::SQLITE_OK {
        unbind_vfs_state(boxed);
        unsafe { drop(Box::from_raw(boxed)) };
        return Err(format!("sqlite3_vfs_register rc={rc}"));
    }
    PROXY_VFS.store(boxed, Ordering::SeqCst);
    Ok(())
}

/// 武装守门：记录主库与三个伴随名的基线，并清空观测记录。
///
/// `journal` 基线也必须给：干净 rollback 形态为 `Absent`；出现即 fail-closed。
pub(crate) fn arm_guard(
    main: PinnedFile,
    wal: SidecarBaseline,
    shm: SidecarBaseline,
    journal: SidecarBaseline,
) {
    let mut state = guard();
    state.armed = true;
    state.main = Some(main);
    state.wal = Some(wal);
    state.shm = Some(shm);
    state.journal = Some(journal);
    state.records.clear();
    state.access_stop = None;
    state.open_stop = None;
    state.access_stop_runs = 0;
    state.open_stop_runs = 0;
    state.main_verifies = 0;
    state.main_mismatches = 0;
    state.wal_verifies = 0;
    state.wal_mismatches = 0;
}

/// 解除守门并丢弃 pins（pins 在这里 drop，必须在 Connection 关闭之后调用）。
pub(crate) fn disarm_guard() {
    let mut state = guard();
    state.armed = false;
    state.main = None;
    state.wal = None;
    state.shm = None;
    state.journal = None;
    state.access_stop = None;
    state.open_stop = None;
}

/// 经探针命名 VFS 只读打开。
pub(crate) fn open_readonly_via_proxy(path: &Path) -> rusqlite::Result<Connection> {
    Connection::open_with_flags_and_vfs(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        PROBE_VFS_NAME,
    )
}

fn classify_open(flags: i32) -> &'static str {
    let file_type = flags & 0x000F_FF00;
    if file_type & ffi::SQLITE_OPEN_MAIN_DB != 0 {
        "main_db"
    } else if file_type & ffi::SQLITE_OPEN_WAL != 0 {
        "wal"
    } else if file_type & ffi::SQLITE_OPEN_MAIN_JOURNAL != 0 {
        "main_journal"
    } else if file_type & ffi::SQLITE_OPEN_SUPER_JOURNAL != 0 {
        "super_journal"
    } else if file_type & ffi::SQLITE_OPEN_SUBJOURNAL != 0 {
        "subjournal"
    } else if file_type & ffi::SQLITE_OPEN_TEMP_DB != 0 {
        "temp_db"
    } else if file_type & ffi::SQLITE_OPEN_TEMP_JOURNAL != 0 {
        "temp_journal"
    } else if file_type & ffi::SQLITE_OPEN_TRANSIENT_DB != 0 {
        "transient_db"
    } else {
        "other"
    }
}

fn cstr_or_empty(pointer: *const c_char) -> String {
    if pointer.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(pointer) }
        .to_string_lossy()
        .into_owned()
}

/// `SQLITE_FCNTL_WIN32_GET_HANDLE`：拿到底 VFS 对**实际打开对象**的 Win32 句柄。
unsafe fn actual_open_handle(file: *mut ffi::sqlite3_file) -> Option<*mut c_void> {
    let methods = unsafe { (*file).pMethods.as_ref() }?;
    let control = methods.xFileControl?;
    let mut raw: *mut c_void = std::ptr::null_mut();
    let rc = unsafe {
        control(
            file,
            ffi::SQLITE_FCNTL_WIN32_GET_HANDLE,
            (&mut raw as *mut *mut c_void).cast(),
        )
    };
    if rc == ffi::SQLITE_OK {
        Some(raw)
    } else {
        None
    }
}

/// 关闭一个已由底 VFS 打开、但我们要拒绝的 `sqlite3_file`，并把 `pMethods` 置空。
///
/// **必须置空**：`sqlite3OsOpen` 有 `assert(rc==SQLITE_OK || pFile->pMethods==0)`，
/// 而且 `sqlite3OsClose` 只认 `pMethods` 判断是否已打开。`winClose` 自己不清
/// `pMethods`，所以代理在 xOpen 失败返回前必须清（否则调用方的 close 会二次关闭
/// 一个已置 NULL 的句柄）。
unsafe fn close_and_null_methods(file: *mut ffi::sqlite3_file) {
    if let Some(methods) = unsafe { (*file).pMethods.as_ref() } {
        if let Some(close) = methods.xClose {
            unsafe { close(file) };
        }
    }
    unsafe { (*file).pMethods = std::ptr::null() };
}

/// 依据期望核验实际打开的句柄；不匹配时立刻关闭并清 `pMethods`。
///
/// 返回 `Ok(true)` = 核验通过；`Ok(false)` = 失配且已关闭（`pMethods` 已置空）；
/// `Err(())` = 取不到句柄（调用方必须同样关闭并置空）。
unsafe fn verify_and_close_on_mismatch(
    file: *mut ffi::sqlite3_file,
    expected: &ExpectedObject,
) -> Result<bool, ()> {
    let Some(raw) = (unsafe { actual_open_handle(file) }) else {
        return Err(());
    };
    let Ok((file_id, final_path)) = file_id_and_final_path_raw(raw) else {
        return Err(());
    };
    if file_id == expected.file_id && same_path(&final_path, &expected.final_path) {
        return Ok(true);
    }
    unsafe { close_and_null_methods(file) };
    Ok(false)
}

unsafe fn proxy_x_open_inner(
    _vfs: *mut ffi::sqlite3_vfs,
    name: *const c_char,
    file: *mut ffi::sqlite3_file,
    mut flags: i32,
    out_flags: *mut c_int,
) -> c_int {
    let base = BASE_VFS.load(Ordering::SeqCst);
    let Some(state_mutex) = (unsafe { state_from_vfs(_vfs) }) else {
        return ffi::SQLITE_CANTOPEN;
    };
    if base.is_null() || file.is_null() {
        return ffi::SQLITE_CANTOPEN;
    }
    let path = cstr_or_empty(name);
    let kind = classify_open(flags);
    // 委托底层时把**当前 proof 的命名 VFS**传下去：底 VFS 会把
    // `pFile->pVfs` 记成它，关闭阶段的 `winShmPurge → xDelete` 因此仍经过
    // 本 proof 的守门入口。绝不回退到全局代理，否则两条连接会串状态。
    let vfs_for_base = _vfs;

    let mut expected: Option<ExpectedObject> = None;
    let mut deny: Option<&'static str> = None;
    let mut fire_open_stop = false;
    {
        let mut state = state_mutex
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let normalized = normalize_path_text(&path);
        if state.armed && !normalized.is_empty() {
            let scope = state.scope_paths();
            let (main, wal, shm, journal) = match &scope {
                Some((main, wal, shm, journal)) => (
                    Some(main.as_str()),
                    wal.as_str(),
                    shm.as_str(),
                    journal.as_str(),
                ),
                None => (None, "", "", ""),
            };
            let is_main = main == Some(normalized.as_str());
            let is_wal = normalized == wal;
            let is_shm = normalized == shm;
            let is_journal = normalized == journal;
            if is_main {
                if let Some(pin) = state.main.as_ref() {
                    expected = Some(pin.expected());
                }
            } else if is_wal || kind == "wal" {
                match state.wal.as_ref() {
                    Some(SidecarBaseline::Present(pin)) => {
                        // 已 pin 的 WAL：清掉 CREATE，只允许打开原对象。
                        flags &= !ffi::SQLITE_OPEN_CREATE;
                        expected = Some(pin.expected());
                    }
                    Some(SidecarBaseline::Absent) => deny = Some("denied_unpinned_wal"),
                    None => deny = Some("denied_unarmed_wal"),
                }
            } else if is_shm || kind == "shm" {
                // SHM 不该走 xOpen；真来了就拒绝（它必须由 xShmMap 内部打开）。
                deny = Some("denied_direct_shm_open");
            } else if is_journal || kind == "main_journal" {
                deny = Some("denied_rollback_journal");
            }
        }
        if let Some(reason) = deny {
            state.record("xOpen", kind, &path, flags, reason);
            // 失败返回前必须满足 sqlite3OsOpen 的后置条件：pMethods == NULL。
            unsafe { (*file).pMethods = std::ptr::null() };
            return ffi::SQLITE_CANTOPEN;
        }
        if state.armed {
            if let Some((stop_kind, _)) = state.open_stop.as_ref() {
                if *stop_kind == kind {
                    fire_open_stop = true;
                }
            }
        }
        state.record("xOpen", kind, &path, flags, "delegating");
    }

    if fire_open_stop {
        let hook = {
            let mut state = state_mutex
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            match state.open_stop.take() {
                Some((_, hook)) => {
                    state.open_stop_runs += 1;
                    Some(hook)
                }
                None => None,
            }
        };
        if let Some(hook) = hook {
            hook();
            return unsafe { proxy_x_open_inner(_vfs, name, file, flags, out_flags) };
        }
    }

    let rc = match unsafe { (*base).xOpen } {
        Some(open) => unsafe { open(vfs_for_base, name, file, flags, out_flags) },
        None => ffi::SQLITE_CANTOPEN,
    };

    let mut state = state_mutex
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if rc != ffi::SQLITE_OK {
        state.record("xOpen", kind, &path, flags, format!("base_rc={rc}"));
        return rc;
    }
    if !state.armed {
        state.record("xOpen", kind, &path, flags, "ok_unarmed");
        return rc;
    }
    if let Some(expected) = expected {
        match unsafe { verify_and_close_on_mismatch(file, &expected) } {
            Ok(true) => {
                if kind == "wal" {
                    state.wal_verifies += 1;
                } else {
                    state.main_verifies += 1;
                }
                state.record("xOpen", kind, &path, flags, "ok_verified");
            }
            Ok(false) => {
                if kind == "wal" {
                    state.wal_mismatches += 1;
                } else {
                    state.main_mismatches += 1;
                }
                state.record("xOpen", kind, &path, flags, "post_verify_mismatch");
                return ffi::SQLITE_CANTOPEN;
            }
            Err(()) => {
                if kind == "wal" {
                    state.wal_mismatches += 1;
                } else {
                    state.main_mismatches += 1;
                }
                state.record("xOpen", kind, &path, flags, "post_verify_unavailable");
                unsafe { close_and_null_methods(file) };
                return ffi::SQLITE_CANTOPEN;
            }
        }
    } else {
        state.record("xOpen", kind, &path, flags, "ok_unverified");
    }
    rc
}

unsafe fn proxy_x_access_inner(
    _vfs: *mut ffi::sqlite3_vfs,
    name: *const c_char,
    flags: c_int,
    out: *mut c_int,
) -> c_int {
    let base = BASE_VFS.load(Ordering::SeqCst);
    let Some(state_mutex) = (unsafe { state_from_vfs(_vfs) }) else {
        return ffi::SQLITE_IOERR_ACCESS;
    };
    if base.is_null() || out.is_null() {
        return ffi::SQLITE_IOERR_ACCESS;
    }
    let path = cstr_or_empty(name);
    let kind = {
        let state = state_mutex
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if path.is_empty() {
            "access_empty"
        } else {
            let normalized = normalize_path_text(&path);
            match state.scope_paths() {
                Some((main, wal, shm, journal)) => {
                    if normalized == main {
                        "access_main"
                    } else if normalized == wal {
                        match state.wal.as_ref() {
                            Some(SidecarBaseline::Absent) => "wal_absent",
                            Some(SidecarBaseline::Present(_)) => "wal_present",
                            None => "wal_unknown",
                        }
                    } else if normalized == shm {
                        match state.shm.as_ref() {
                            Some(SidecarBaseline::Absent) => "shm_absent",
                            Some(SidecarBaseline::Present(_)) => "shm_present",
                            None => "shm_unknown",
                        }
                    } else if normalized == journal {
                        match state.journal.as_ref() {
                            Some(SidecarBaseline::Absent) => "journal_absent",
                            Some(SidecarBaseline::Present(_)) => "journal_present",
                            None => "journal_unknown",
                        }
                    } else {
                        "access_other"
                    }
                }
                None => "access_other",
            }
        }
    };

    // 委托前一次性停点：模拟「基线后、真实 xOpen/xShmMap 前」的空窗。
    let hook = {
        let mut state = state_mutex
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let matches = state
            .access_stop
            .as_ref()
            .is_some_and(|(stop_kind, _)| *stop_kind == kind);
        if state.armed && matches {
            match state.access_stop.take() {
                Some((_, hook)) => {
                    state.access_stop_runs += 1;
                    Some(hook)
                }
                None => None,
            }
        } else {
            None
        }
    };
    if let Some(hook) = hook {
        hook();
    }

    let rc = match unsafe { (*base).xAccess } {
        Some(access) => unsafe { access(base, name, flags, out) },
        None => ffi::SQLITE_IOERR_ACCESS,
    };
    let exists = rc == ffi::SQLITE_OK && unsafe { *out } != 0;

    let mut state = state_mutex
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if !state.armed || matches!(kind, "access_other" | "access_empty") {
        state.record(
            "xAccess",
            kind,
            &path,
            flags,
            format!("rc={rc} exists={exists} transparent"),
        );
        return rc;
    }
    // 缺席后出现 = 晚到，fail-closed。已 pin 的文件被报「不存在」只在零长度时合法
    // （`winAccess` 把零长度当缺席），因此这里只拦「缺席 → 出现」。
    let late = matches!(kind, "wal_absent" | "shm_absent" | "journal_absent") && exists;
    if late {
        state.record(
            "xAccess",
            kind,
            &path,
            flags,
            format!("rc={rc} exists={exists} late_sidecar_denied"),
        );
        return ffi::SQLITE_IOERR_ACCESS;
    }
    state.record(
        "xAccess",
        kind,
        &path,
        flags,
        format!("rc={rc} exists={exists}"),
    );
    rc
}

unsafe fn proxy_x_delete_inner(
    _vfs: *mut ffi::sqlite3_vfs,
    name: *const c_char,
    sync_dir: c_int,
) -> c_int {
    let base = BASE_VFS.load(Ordering::SeqCst);
    let Some(state_mutex) = (unsafe { state_from_vfs(_vfs) }) else {
        return ffi::SQLITE_IOERR_DELETE;
    };
    if base.is_null() {
        return ffi::SQLITE_IOERR_DELETE;
    }
    let path = cstr_or_empty(name);
    let mut state = state_mutex
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let normalized = normalize_path_text(&path);
    let in_scope = state.armed
        && !normalized.is_empty()
        && state
            .scope_paths()
            .is_some_and(|(main, wal, shm, journal)| {
                normalized == main
                    || normalized == wal
                    || normalized == shm
                    || normalized == journal
            });
    if in_scope {
        // 读作用域内绝不允许删除目标库或伴随文件（含关闭期 cleanup）。
        state.record("xDelete", "scope", &path, 0, "denied_guard_delete");
        return ffi::SQLITE_IOERR_DELETE;
    }
    state.record("xDelete", "other", &path, 0, "delegating");
    drop(state);
    match unsafe { (*base).xDelete } {
        Some(delete) => unsafe { delete(base, name, sync_dir) },
        None => ffi::SQLITE_IOERR_DELETE,
    }
}

// ===========================================================================
// 三、FFI panic 边界（R6 §2：panic 一律不得穿越 `extern "C"` 回调）
// ===========================================================================

/// FFI 回调内 panic 的 typed 守门错误计数（`ffi_panic_fail_closed`）。
///
/// 用原子计数而不是布尔量/锁：panic 可能发生在持锁路径上，panic 处理器
/// 不能再依赖守门互斥量可用（也不能再 panic）。
static FFI_PANIC_FAULTS: AtomicU32 = AtomicU32::new(0);

/// 记录一次「FFI 回调内 panic」的 typed 守门错误。
///
/// 观测账本只是尽力而为：再次包一层 `catch_unwind`，即使账本写入本身失败
/// （例如互斥量被 panic 污染后的分配失败），也绝不让 panic 二次展开。
fn record_ffi_panic(op: &'static str, path: &str, vfs: *mut ffi::sqlite3_vfs) {
    FFI_PANIC_FAULTS.fetch_add(1, Ordering::SeqCst);
    let _ = std::panic::catch_unwind(|| {
        if let Some(state_mutex) = unsafe { state_from_vfs(vfs) } {
            let mut state = state_mutex
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            state.record(op, "ffi_panic", path, 0, "ffi_panic_fail_closed");
        }
    });
}

/// `xOpen` 的 FFI 边界：panic 时清 `pMethods`（`sqlite3OsOpen` 后置条件：
/// `rc != SQLITE_OK ⇒ pFile->pMethods == NULL`）并返回 `SQLITE_CANTOPEN`。
///
/// 绝不静默放行：不返回 `SQLITE_OK`，调用方（SQLite pager）必然把它当打开失败。
unsafe extern "C" fn proxy_x_open(
    _vfs: *mut ffi::sqlite3_vfs,
    name: *const c_char,
    file: *mut ffi::sqlite3_file,
    flags: i32,
    out_flags: *mut c_int,
) -> c_int {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        proxy_x_open_inner(_vfs, name, file, flags, out_flags)
    })) {
        Ok(rc) => rc,
        Err(_) => {
            record_ffi_panic("xOpen", &cstr_or_empty(name), _vfs);
            // 已拿到 VFS 文件槽时先满足 os_unix/os_win 的「失败即 pMethods=NULL」契
            // 约；底 VFS 已打开的句柄随 `sqlite3_file` 一起被调用方丢弃（宁可泄漏
            // 一个句柄，也不二次关闭或把未验证对象交给 pager）。
            if !file.is_null() {
                unsafe { (*file).pMethods = std::ptr::null() };
            }
            ffi::SQLITE_CANTOPEN
        }
    }
}

/// `xAccess` 的 FFI 边界：panic 时返回 `SQLITE_IOERR_ACCESS`（并把 `out` 清 0）。
///
/// 绝不静默放行：错误码让 pager 的「这是不是一个 WAL 库」判定失败为 IO 错误，
/// 不会再按「文件存在」继续打开未证明的伴随文件。
unsafe extern "C" fn proxy_x_access(
    _vfs: *mut ffi::sqlite3_vfs,
    name: *const c_char,
    flags: c_int,
    out: *mut c_int,
) -> c_int {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        proxy_x_access_inner(_vfs, name, flags, out)
    })) {
        Ok(rc) => rc,
        Err(_) => {
            record_ffi_panic("xAccess", &cstr_or_empty(name), _vfs);
            if !out.is_null() {
                unsafe { *out = 0 };
            }
            ffi::SQLITE_IOERR_ACCESS
        }
    }
}

/// `xDelete` 的 FFI 边界：panic 时返回 `SQLITE_IOERR_DELETE`（拒绝删除）。
///
/// 绝不静默放行：删除门 panic 时宁可报 IO 错误，也不让作用域内名字被删。
unsafe extern "C" fn proxy_x_delete(
    _vfs: *mut ffi::sqlite3_vfs,
    name: *const c_char,
    sync_dir: c_int,
) -> c_int {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        proxy_x_delete_inner(_vfs, name, sync_dir)
    })) {
        Ok(rc) => rc,
        Err(_) => {
            record_ffi_panic("xDelete", &cstr_or_empty(name), _vfs);
            ffi::SQLITE_IOERR_DELETE
        }
    }
}

// ===========================================================================
// 四、per-binding proof API（每个 proof 一个命名 VFS）
// ===========================================================================

/// 一次绑定（一次只读打开）独占的守门 proof token。
///
/// 它拥有一个独立命名的 VFS，基线/pin 放在该 VFS 的 `pAppData`；SQLite
/// 连接按名字打开，回调按传入的 `sqlite3_vfs*` 找到本 proof。因此 state
/// 与 history 可以同一进程内并存、互不覆盖。`release` 必须在连接确认
/// 关闭之后调用；未显式释放时字段析构也会注销 VFS。
pub(crate) struct GuardProof {
    handle: ProofVfsHandle,
}

impl GuardProof {
    /// 武装守门并持有本绑定的 main / 三伴随基线（`journal` 基线也必须给：
    /// 干净 rollback 形态为 `Absent`，出现即 fail-closed）。
    pub(crate) fn try_arm(
        main: PinnedFile,
        wal: SidecarBaseline,
        shm: SidecarBaseline,
        journal: SidecarBaseline,
    ) -> Result<Self, String> {
        let handle = register_dedicated_vfs()?;
        {
            let mut state = handle
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            state.armed = true;
            state.main = Some(main);
            state.wal = Some(wal);
            state.shm = Some(shm);
            state.journal = Some(journal);
            state.records.clear();
            state.access_stop = None;
            state.open_stop = None;
            state.access_stop_runs = 0;
            state.open_stop_runs = 0;
            state.main_verifies = 0;
            state.main_mismatches = 0;
            state.wal_verifies = 0;
            state.wal_mismatches = 0;
        }
        Ok(Self { handle })
    }

    /// 在本 proof 的基线约束下经本 proof 的命名代理 VFS 只读打开主库。
    pub(crate) fn open_readonly(&self, path: &Path) -> rusqlite::Result<Connection> {
        let name = self
            .handle
            .name
            .to_str()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        Connection::open_with_flags_and_vfs(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            name,
        )
    }

    /// 解除守门（必须在连接确认关闭之后调用）。
    pub(crate) fn release(self) {
        drop(self);
    }
}

/// 受控只读打开一个已存在的 SQLite 主库（契约探测用）。
///
/// 与 `bound.rs` 的 `prove_db` 同守门约束，但**不做**根归属 / 期望 FileId 核对
/// （调用方是普通形态的只读体检，不持有读者 `Expected`）：
/// * 主库用 `pin_existing`（`OPEN_EXISTING` + `FILE_FLAG_OPEN_REPARSE_POINT` +
///   无 `FILE_SHARE_DELETE`）钉住；
/// * 从**已 pin 句柄**读头定 journal 模式（16 字节魔数 + 18/19 版本字节）；
/// * rollback(1/1)：`-wal` / `-shm` / `-journal` 必须全部**已证缺席**；
/// * WAL(2/2)：`-shm` 必须存在且为普通文件（缺失即拒——只读打开会创建它），
///   `-wal` 存在则 pin、缺席则记 `Absent`（代理 VFS 会拒绝创建），`-journal` 必须缺席；
/// * 其余形态（未知头、伴随不可证）一律拒绝。
///
/// 返回 `(Connection, GuardProof)`：连接必须**先**关闭，再 drop proof
/// （proof 持有 pins 与本次命名代理 VFS 的基线）。
pub(crate) fn open_readonly_guarded_existing(
    main_path: &Path,
) -> Result<(Connection, GuardProof), String> {
    use std::io::{Read, Seek, SeekFrom};

    let main = pin_existing(main_path).map_err(|_| "pin_main".to_string())?;
    let mut header = [0u8; 100];
    {
        let mut file = &main.handle;
        file.seek(SeekFrom::Start(0))
            .map_err(|_| "seek_header".to_string())?;
        file.read_exact(&mut header)
            .map_err(|_| "read_header".to_string())?;
    }
    if &header[..16] != b"SQLite format 3\0" {
        return Err("not_sqlite".to_string());
    }
    let sidecar = |suffix: &str| {
        let mut name = main_path.as_os_str().to_os_string();
        name.push(suffix);
        PathBuf::from(name)
    };
    let is_regular_file = |pinned: &PinnedFile| {
        pinned
            .handle
            .metadata()
            .map(|metadata| metadata.is_file())
            .unwrap_or(false)
    };
    let (wal, shm) = match (header[18], header[19]) {
        (1, 1) => {
            for suffix in ["-wal", "-shm", "-journal"] {
                if probe_absence(&sidecar(suffix)) != AbsenceProbe::Absent {
                    return Err(format!("sidecar_present:{suffix}"));
                }
            }
            (SidecarBaseline::Absent, SidecarBaseline::Absent)
        }
        (2, 2) => {
            let shm_path = sidecar("-shm");
            // 缺 -shm 即拒：WAL 模式只读打开会创建共享内存伴随文件，绝不能让它写资料目录。
            if probe_absence(&shm_path) != AbsenceProbe::Present {
                return Err("shm_missing".to_string());
            }
            let shm = pin_existing(&shm_path).map_err(|_| "pin_shm".to_string())?;
            if !is_regular_file(&shm) {
                return Err("shm_not_file".to_string());
            }
            let wal_path = sidecar("-wal");
            let wal = match probe_absence(&wal_path) {
                AbsenceProbe::Absent => SidecarBaseline::Absent,
                AbsenceProbe::Present => {
                    let wal = pin_existing(&wal_path).map_err(|_| "pin_wal".to_string())?;
                    if !is_regular_file(&wal) {
                        return Err("wal_not_file".to_string());
                    }
                    SidecarBaseline::Present(wal)
                }
                AbsenceProbe::Unproven(code) => return Err(format!("wal_unproven:{code}")),
            };
            if probe_absence(&sidecar("-journal")) != AbsenceProbe::Absent {
                return Err("journal_present".to_string());
            }
            (wal, SidecarBaseline::Present(shm))
        }
        (write, read) => return Err(format!("unknown_journal_mode:{write}/{read}")),
    };
    let proof = GuardProof::try_arm(main, wal, shm, SidecarBaseline::Absent)?;
    match proof.open_readonly(main_path) {
        Ok(conn) => Ok((conn, proof)),
        Err(error) => {
            drop(proof);
            Err(format!("open_readonly:{error}"))
        }
    }
}

/// R5-0 探针与夹具（仅 lib 测试构建编译）。
#[cfg(test)]
mod probes;

#[cfg(test)]
mod dual_proof_tests {
    use super::*;
    use std::ffi::CString;

    fn database(path: &Path) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch("CREATE TABLE sample(value INTEGER); INSERT INTO sample VALUES (7);")
            .unwrap();
        conn.close().unwrap();
    }

    fn proof(path: &Path) -> GuardProof {
        GuardProof::try_arm(
            pin_existing(path).unwrap(),
            SidecarBaseline::Absent,
            SidecarBaseline::Absent,
            SidecarBaseline::Absent,
        )
        .unwrap()
    }

    fn delete_result(proof: &GuardProof, path: &Path) -> i32 {
        let name = CString::new(path.to_str().unwrap()).unwrap();
        unsafe { proxy_x_delete(proof.handle.vfs, name.as_ptr(), 0) }
    }

    fn access_result(proof: &GuardProof, path: &Path) -> i32 {
        let name = CString::new(path.to_str().unwrap()).unwrap();
        let mut exists = 0;
        unsafe {
            proxy_x_access(
                proof.handle.vfs,
                name.as_ptr(),
                ffi::SQLITE_ACCESS_EXISTS,
                &mut exists,
            )
        }
    }

    fn read_value(conn: &Connection) -> i64 {
        conn.query_row("SELECT value FROM sample", [], |row| row.get(0))
            .unwrap()
    }

    #[test]
    fn independent_proofs_survive_other_open_failure_and_release() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state.sqlite");
        let history = dir.path().join("thread_history.sqlite");
        database(&state);
        database(&history);

        let state_proof = proof(&state);
        let state_conn = state_proof.open_readonly(&state).unwrap();
        let history_proof = proof(&history);
        let history_conn = history_proof.open_readonly(&history).unwrap();
        assert_eq!(read_value(&state_conn), 7);
        assert_eq!(read_value(&history_conn), 7);
        // 测试 VFS 返回码，而非仅检查 Windows 文件 pin 阻止删除。
        assert_eq!(
            delete_result(&state_proof, &state),
            ffi::SQLITE_IOERR_DELETE
        );
        assert_eq!(
            delete_result(&history_proof, &history),
            ffi::SQLITE_IOERR_DELETE
        );

        // state 缺席基线后出现伴随文件，即使 history 已武装也必须拒绝。
        let state_journal = dir.path().join("state.sqlite-journal");
        std::fs::write(&state_journal, b"late sidecar").unwrap();
        assert_eq!(
            access_result(&state_proof, &state_journal),
            ffi::SQLITE_IOERR_ACCESS
        );
        std::fs::remove_file(&state_journal).unwrap();

        history_conn.close().unwrap();
        history_proof.release();
        assert_eq!(
            delete_result(&state_proof, &state),
            ffi::SQLITE_IOERR_DELETE
        );
        assert_eq!(read_value(&state_conn), 7);

        // 模拟 history 打开失败后的 proof 清理，不能影响已有 state。
        let failed_history = proof(&history);
        assert!(failed_history
            .open_readonly(&dir.path().join("missing.sqlite"))
            .is_err());
        failed_history.release();
        assert_eq!(
            delete_result(&state_proof, &state),
            ffi::SQLITE_IOERR_DELETE
        );

        // 反向关闭：state 释放后 history 仍受保护。
        let history_proof = proof(&history);
        let history_conn = history_proof.open_readonly(&history).unwrap();
        state_conn.close().unwrap();
        state_proof.release();
        assert_eq!(
            delete_result(&history_proof, &history),
            ffi::SQLITE_IOERR_DELETE
        );
        assert_eq!(read_value(&history_conn), 7);
        history_conn.close().unwrap();
        history_proof.release();
    }
}
