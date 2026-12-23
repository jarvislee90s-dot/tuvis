//! R5-0 探针用例与夹具（仅测试构建编译）。
//!
//! 本文件由 `windows_sqlite.rs` 的 `#[cfg(test)] mod probes;` 声明，只在
//! `cargo test`（lib 测试目标）下编译；生产候选构建不编译本文件。父模块
//! （`windows_sqlite`）提供生产守门原语（pin / 伴随基线 / 命名代理 VFS /
//! FFI panic 边界），本文件只提供夹具、确定性停点与 20 个 `r5_0_*` 探针。
//!
//! 纪律：所有夹具都在进程临时目录，不写 `~/.tuvis`；若某条断言失败，说明
//! P1-A 的前提不成立，必须按失败原文报告，不得放宽断言来「变绿」。
//!
//! 关键实证结论以 `println!` 输出，运行需 `--nocapture` 才能看到。

use super::*;
use std::sync::Arc;

/// 未 checkpoint 的哨兵（只出现在 WAL 帧里，主库里没有）。
const SENTINEL: &str = "NQ_R5_0_SENTINEL_UNCHECKPOINTED_7f3c1a";
const SENTINEL_2: &str = "NQ_R5_0_SENTINEL_LATE_WRITER_9b2e44";

fn sidecar_path(main: &Path, suffix: &str) -> PathBuf {
    let mut name = main.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// 探针用例串行锁：全局守门状态不能跨用例并行。
static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|error| error.into_inner())
}

/// 一次性 `xAccess` 停点：仅当该次 `xAccess` 的 kind 命中 `kind` 时在**委托前**运行。
///
/// kind 取值：`wal_present` / `wal_absent` / `shm_present` / `shm_absent` /
/// `journal_present` / `journal_absent` / `access_main`。
pub(crate) fn set_access_stop(kind: &'static str, hook: impl FnOnce() + Send + 'static) {
    guard().access_stop = Some((kind, Box::new(hook)));
}

/// 一次性 `xOpen` 停点：仅当该次 `xOpen` 的 kind 命中 `kind` 时在委托前运行。
pub(crate) fn set_open_stop(kind: &'static str, hook: impl FnOnce() + Send + 'static) {
    guard().open_stop = Some((kind, Box::new(hook)));
}

pub(crate) fn records() -> Vec<CallRecord> {
    guard().records.clone()
}

#[derive(Default, Debug, Clone, Copy)]
pub(crate) struct GuardCounters {
    pub access_stop_runs: u32,
    pub open_stop_runs: u32,
    pub main_verifies: u32,
    pub main_mismatches: u32,
    pub wal_verifies: u32,
    pub wal_mismatches: u32,
}

pub(crate) fn counters() -> GuardCounters {
    let state = guard();
    GuardCounters {
        access_stop_runs: state.access_stop_runs,
        open_stop_runs: state.open_stop_runs,
        main_verifies: state.main_verifies,
        main_mismatches: state.main_mismatches,
        wal_verifies: state.wal_verifies,
        wal_mismatches: state.wal_mismatches,
    }
}

/// 只读打开（`NO_MUTEX` 与生产 `monitor::sqlite` 同形）。
pub(crate) fn open_readonly(path: &Path) -> rusqlite::Result<Connection> {
    Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
}

// ===========================================================================
// 一、夹具
// ===========================================================================

/// 临时目录夹具（Drop 时尽力清理；测试里应让它先声明、后 drop）。
pub(crate) struct TempDir {
    pub path: PathBuf,
}

impl TempDir {
    pub(crate) fn new(tag: &str) -> TempDir {
        static COUNTER: Mutex<u32> = Mutex::new(0);
        let mut counter = COUNTER.lock().unwrap_or_else(|error| error.into_inner());
        *counter += 1;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|value| value.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "nq-r5-0-{tag}-{}-{}-{}",
            std::process::id(),
            *counter,
            stamp
        ));
        std::fs::create_dir_all(&path).expect("create temp dir");
        TempDir { path }
    }

    pub(crate) fn db(&self) -> PathBuf {
        self.path.join("state.db")
    }

    pub(crate) fn sidecar(&self, suffix: &str) -> PathBuf {
        sidecar_path(&self.db(), suffix)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// 在 `dir` 下建库：**先以 rollback 模式建表并提交**（主库自带 schema），
/// 再切 WAL 并在**保持存活的 writer 连接**上写入唯一的未 checkpoint 哨兵，
/// 返回该 writer。注意：哨兵必须在存活的这条连接上写，否则前一条连接关闭时
/// SQLite 会 checkpoint 并删除 `-wal`。
pub(crate) fn wal_db_with_live_writer(dir: &Path, sentinel: &str) -> Connection {
    let db = dir.join("state.db");
    {
        let setup = Connection::open(&db).expect("open setup");
        setup
            .execute_batch("CREATE TABLE t(x TEXT);")
            .expect("create table");
    }
    let writer = Connection::open(&db).expect("open writer");
    let mode: String = writer
        .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
        .expect("journal_mode");
    assert_eq!(mode.to_lowercase(), "wal", "fixture must be WAL mode");
    writer
        .execute("INSERT INTO t VALUES(?1)", [sentinel])
        .expect("insert sentinel");
    assert!(dir.join("state.db-wal").exists(), "fixture must keep -wal");
    writer
}

/// 建库并在关闭时**不做 checkpoint**：`-wal`/`-shm` 留在磁盘且没有活连接。
/// 用于「无 SQLite 句柄时的原生共享语义」与节点存活期探针。
pub(crate) fn wal_db_without_close_checkpoint(dir: &Path, sentinel: &str) {
    let db = dir.join("state.db");
    {
        let setup = Connection::open(&db).expect("open setup");
        setup
            .execute_batch("CREATE TABLE t(x TEXT);")
            .expect("create table");
    }
    let writer = Connection::open(&db).expect("open writer");
    let mode: String = writer
        .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
        .expect("journal_mode");
    assert_eq!(mode.to_lowercase(), "wal");
    writer
        .execute("INSERT INTO t VALUES(?1)", [sentinel])
        .expect("insert sentinel");
    writer
        .set_db_config(
            rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
            true,
        )
        .expect("no ckpt on close");
    writer.close().ok();
    assert!(
        dir.join("state.db-wal").exists(),
        "no-ckpt close must keep -wal"
    );
    assert!(
        dir.join("state.db-shm").exists(),
        "no-ckpt close must keep -shm"
    );
}

/// 建一个干净的 rollback 库（无 `-wal`/`-shm`/`-journal`），返回路径。
pub(crate) fn clean_rollback_db(dir: &Path, row: &str) -> PathBuf {
    let db = dir.join("state.db");
    let conn = Connection::open(&db).expect("open rollback");
    conn.execute_batch("CREATE TABLE t(x TEXT);")
        .expect("create");
    conn.execute("INSERT INTO t VALUES(?1)", [row])
        .expect("insert");
    let mode: String = conn
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .expect("mode");
    assert_eq!(mode.to_lowercase(), "delete", "fixture must be rollback");
    drop(conn);
    db
}

pub(crate) fn read_single_row(conn: &Connection) -> rusqlite::Result<String> {
    conn.query_row("SELECT x FROM t ORDER BY rowid LIMIT 1", [], |row| {
        row.get::<_, String>(0)
    })
}

pub(crate) fn count_rows(conn: &Connection) -> rusqlite::Result<i64> {
    conn.query_row("SELECT count(*) FROM t", [], |row| row.get::<_, i64>(0))
}

pub(crate) fn remove_if_exists(path: &Path) {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => panic!("remove {} failed: {error}", path.display()),
    }
}

/// 期望「替换/删除被 OS 拒绝」，并核错误码不是 NotFound。
fn expect_denied(path: &Path, op: &str) -> u32 {
    let result = if op == "remove" {
        std::fs::remove_file(path).map(|_| ())
    } else {
        let mut target = path.as_os_str().to_os_string();
        target.push(".moved");
        std::fs::rename(path, PathBuf::from(target))
    };
    let error = result.expect_err(&format!(
        "{op}({}) should be denied by an outstanding handle, but succeeded",
        path.display()
    ));
    let code = error.raw_os_error().unwrap_or(0) as u32;
    assert!(
        code == 32 /* ERROR_SHARING_VIOLATION */ || code == 5, /* ERROR_ACCESS_DENIED */
        "{op}({}) denied with unexpected code {code}: {error}",
        path.display()
    );
    code
}

fn expect_allowed_remove(path: &Path) {
    std::fs::remove_file(path).unwrap_or_else(|error| {
        panic!(
            "remove {} should succeed after pins dropped: {error}",
            path.display()
        )
    });
}

/// 复制一个文件（std 的只读打开带 SHARE_DELETE，可从活 writer 目录复制）。
pub(crate) fn copy_file(from: &Path, to: &Path) {
    std::fs::copy(from, to).unwrap_or_else(|error| {
        panic!(
            "copy {} -> {} failed: {error}",
            from.display(),
            to.display()
        )
    });
}

/// 停点用的「不进 FFI 的断言通道」：hook 在 VFS 回调里运行，绝不允许 panic。
type HookOutcome = Arc<Mutex<Option<Result<(), String>>>>;
fn hook_slot() -> HookOutcome {
    Arc::new(Mutex::new(None))
}

// ===========================================================================
// 二、探针用例
// ===========================================================================

/// 环境事实：锁定版 SQLite 版本、win32 VFS 存在、命名代理可注册且不取代默认 VFS。
#[test]
fn r5_0_p0_locked_sqlite_and_vfs_facts() {
    let _held = serial();
    let version = unsafe { CStr::from_ptr(ffi::sqlite3_libversion()) }
        .to_string_lossy()
        .into_owned();
    assert_eq!(
        version, "3.54.1",
        "probe must run against the locked SQLite"
    );
    assert_eq!(
        unsafe { ffi::sqlite3_libversion_number() },
        3_054_001,
        "SQLite version number must match 3.54.1"
    );
    let win32 = unsafe { ffi::sqlite3_vfs_find(c"win32".as_ptr()) };
    assert!(!win32.is_null(), "bundled Win32 VFS must be present");
    register_proxy_vfs().expect("named probe VFS must register");
    let proxy = unsafe { ffi::sqlite3_vfs_find(PROBE_VFS_NAME_C.as_ptr()) };
    assert!(!proxy.is_null(), "probe VFS must be findable by name");
    let default_vfs = unsafe { ffi::sqlite3_vfs_find(std::ptr::null()) };
    assert!(!default_vfs.is_null());
    assert_ne!(
        default_vfs, proxy,
        "registering the probe VFS must not replace the default VFS"
    );
}

/// A1/A3 直接依赖：pin 不阻碍活 writer；只读读得到未 checkpoint 哨兵；
/// pin 存活期间 rename/remove 被 OS 拒绝；先关 conn 再放 pins 后恢复删除。
#[test]
fn r5_0_p1_pins_block_replacement_reader_reads_uncheckpointed_sentinel() {
    let _held = serial();
    let dir = TempDir::new("pin");
    let db = dir.db();
    let writer = wal_db_with_live_writer(&dir.path, SENTINEL);
    let wal = dir.sidecar("-wal");
    let shm = dir.sidecar("-shm");
    assert!(wal.exists(), "-wal must exist while writer lives");
    assert!(shm.exists(), "-shm must exist while writer lives");
    let wal_len = std::fs::metadata(&wal).map(|meta| meta.len()).unwrap_or(0);
    assert!(wal_len > 0, "-wal must contain frames, len={wal_len}");

    // 控制组：没有人 pin 的普通文件可以被 rename / remove（证明夹具能识别「允许」）。
    let control = dir.path.join("control.bin");
    std::fs::write(&control, b"x").expect("control write");
    let mut moved = control.as_os_str().to_os_string();
    moved.push(".moved");
    std::fs::rename(&control, PathBuf::from(&moved)).expect("control rename must succeed");
    std::fs::remove_file(&moved).expect("control remove must succeed");

    let wal_pin = pin_existing(&wal).expect("pin -wal");
    let shm_pin = pin_existing(&shm).expect("pin -shm");
    assert!(same_path(&wal_pin.final_path, &wal));
    assert!(same_path(&shm_pin.final_path, &shm));
    assert_ne!(wal_pin.file_id, shm_pin.file_id);

    let reader = open_readonly(&db).expect("readonly open (lazy)");
    assert_eq!(
        read_single_row(&reader).expect("read sentinel from WAL"),
        SENTINEL,
        "read-only reader must see the uncheckpointed sentinel"
    );

    // pin 不阻碍活 writer：继续写入必须成功（无 FILE_SHARE_DELETE 不影响读写共享）。
    writer
        .execute("INSERT INTO t VALUES(?1)", [SENTINEL_2])
        .expect("live writer must not be blocked by the pin");
    assert_eq!(count_rows(&reader).expect("count after writer insert"), 2);

    // 只读连接自身还开着时，pin 之外 SQLite 也持有 WAL/SHM 句柄；两者叠加必被拒。
    let wal_code = expect_denied(&wal, "rename");
    let shm_code = expect_denied(&shm, "remove");
    assert!(wal_code == 32 || wal_code == 5);
    assert!(shm_code == 32 || shm_code == 5);

    // 先关 conn，再放 pins（顺序契约）。
    drop(reader);
    expect_denied(&wal, "rename");
    expect_denied(&shm, "remove");

    drop(wal_pin);
    drop(shm_pin);
    drop(writer);
    // writer drop 时 SQLite 可能已 checkpoint+删除 WAL；只要还能删/或已不存在都算恢复。
    if wal.exists() {
        expect_allowed_remove(&wal);
    }
    if shm.exists() {
        expect_allowed_remove(&shm);
    }
}

/// 基线反面：没有我们的 pin 时，只有 SQLite 自己的句柄在挡替换。
/// 这决定了「后置 stat」不可能成为边界证据（替换窗口只能在 open 之前）。
#[test]
fn r5_0_p2_reader_alone_holds_sidecar_handles() {
    let _held = serial();
    let dir = TempDir::new("native");
    // 无 checkpoint 关闭 writer：WAL/SHM 留在磁盘、且此刻没有任何活连接。
    wal_db_without_close_checkpoint(&dir.path, SENTINEL);
    let wal = dir.sidecar("-wal");
    let shm = dir.sidecar("-shm");
    assert!(wal.exists() && shm.exists());

    let reader = open_readonly(&dir.db()).expect("open reader");
    assert_eq!(read_single_row(&reader).expect("sentinel"), SENTINEL);
    // 只读 reader 自己就持有 WAL/SHM 句柄（无我们的 pin 也被拒）。
    expect_denied(&wal, "rename");
    expect_denied(&shm, "remove");
    drop(reader);
    // reader 关闭后（没有 writer）→ 名字可替换。
    let mut moved = wal.as_os_str().to_os_string();
    moved.push(".moved");
    std::fs::rename(&wal, PathBuf::from(&moved)).expect("rename after reader closed");
}

/// A2 基线：干净 rollback（双缺）只读打开不创建任何伴随文件。
#[test]
fn r5_0_p3a_clean_rollback_read_creates_no_sidecars() {
    let _held = serial();
    let dir = TempDir::new("rollback");
    let db = clean_rollback_db(&dir.path, "ORIGINAL");
    let wal = dir.sidecar("-wal");
    let shm = dir.sidecar("-shm");
    let journal = dir.sidecar("-journal");
    assert_eq!(probe_absence(&wal), AbsenceProbe::Absent);
    assert_eq!(probe_absence(&shm), AbsenceProbe::Absent);
    assert_eq!(probe_absence(&journal), AbsenceProbe::Absent);

    let reader = open_readonly(&db).expect("open reader");
    assert_eq!(count_rows(&reader).expect("query"), 1);
    assert_eq!(read_single_row(&reader).expect("row"), "ORIGINAL");
    drop(reader);

    assert_eq!(
        probe_absence(&wal),
        AbsenceProbe::Absent,
        "read must not create -wal"
    );
    assert_eq!(
        probe_absence(&shm),
        AbsenceProbe::Absent,
        "read must not create -shm"
    );
    assert_eq!(
        probe_absence(&journal),
        AbsenceProbe::Absent,
        "clean rollback read must not create -journal"
    );
}

/// A2 核心：WAL 主库 + 非空 `-wal`、`-shm` 缺失时，**只读连接会创建 `-shm`**，
/// 并且能从 WAL 读出哨兵。这正是 P1-A 必须守门的原因。
#[test]
fn r5_0_p3b_wal_main_missing_shm_is_created_by_readonly_open() {
    let _held = serial();
    let source = TempDir::new("wal-src");
    let writer = wal_db_with_live_writer(&source.path, SENTINEL);
    let target = TempDir::new("wal-noshm");
    let db = target.db();
    copy_file(&source.db(), &db);
    copy_file(&source.sidecar("-wal"), &target.sidecar("-wal"));
    assert!(!target.sidecar("-shm").exists());
    let wal_len_before = std::fs::metadata(target.sidecar("-wal"))
        .expect("wal meta")
        .len();
    assert!(wal_len_before > 0);

    let reader = open_readonly(&db).expect("open reader");
    let value = read_single_row(&reader).expect("read sentinel from rebuilt shm");
    let created_at_first_read = target.sidecar("-shm").exists();
    let shm_len = std::fs::metadata(target.sidecar("-shm"))
        .map(|meta| meta.len())
        .unwrap_or(0);
    drop(reader);

    assert_eq!(value, SENTINEL, "recovery from WAL without -shm must work");
    assert!(
        created_at_first_read,
        "read-only connection MUST have created the missing -shm via xShmMap/OPEN_ALWAYS"
    );
    let wal_len_after = std::fs::metadata(target.sidecar("-wal"))
        .expect("wal meta")
        .len();
    assert_eq!(
        wal_len_after, wal_len_before,
        "reader must not rewrite the WAL"
    );
    println!(
        "p3b: readonly open created -shm (len={shm_len}); wal len {wal_len_before} -> {wal_len_after}; \
         -shm exists after close = {}",
        target.sidecar("-shm").exists()
    );
    drop(writer);
}

/// **重要实证**：WAL 头（page1 read/write version == 2）+ 主库双缺时，
/// `pagerOpenWalIfPresent` 虽判 xAccess 缺席，但 `btreeInitPage` 读 page1 后发现
/// read version == 2，会再次走 `sqlite3PagerOpenWal → sqlite3WalOpen`，以
/// `READWRITE|CREATE|WAL` 打开 —— 只读连接因此**创建空的 `-wal`**，随后
/// `xShmMap` 又创建 `-shm`。所以「双缺」只有在主 header 是普通 rollback 时才是安全形态；
/// 仅按「两个名字缺席」放行是错的。
#[test]
fn r5_0_p3c_wal_header_main_only_readonly_creates_sidecars() {
    let _held = serial();
    let source = TempDir::new("wal-only-src");
    let writer = wal_db_with_live_writer(&source.path, SENTINEL);
    let target = TempDir::new("wal-main-only");
    let db = target.db();
    copy_file(&source.db(), &db);
    assert_eq!(probe_absence(&target.sidecar("-wal")), AbsenceProbe::Absent);
    assert_eq!(probe_absence(&target.sidecar("-shm")), AbsenceProbe::Absent);

    // 主库 page1 的 write/read version 都是 2（WAL）。
    let header = std::fs::read(&db).expect("read main header");
    assert_eq!(
        (header[18], header[19]),
        (2, 2),
        "fixture main must be WAL header"
    );

    let reader = open_readonly(&db).expect("open reader");
    let rows = count_rows(&reader).expect("schema must come from main db");
    let value = read_single_row(&reader);
    let wal_created = target.sidecar("-wal").exists();
    let shm_created = target.sidecar("-shm").exists();
    let wal_len = std::fs::metadata(target.sidecar("-wal"))
        .map(|meta| meta.len())
        .unwrap_or(u64::MAX);
    let shm_len = std::fs::metadata(target.sidecar("-shm"))
        .map(|meta| meta.len())
        .unwrap_or(u64::MAX);
    drop(reader);

    assert_eq!(
        rows, 0,
        "the WAL-only sentinel must not appear in the main db"
    );
    assert!(
        matches!(value, Err(rusqlite::Error::QueryReturnedNoRows)),
        "without -wal the uncheckpointed sentinel must NOT be visible; got {value:?}"
    );
    println!(
        "p3c: wal_header main-only read-only open created -wal={wal_created}(len={wal_len}) \
         -shm={shm_created}(len={shm_len})"
    );
    assert!(
        wal_created,
        "read-only open of a WAL-header main db MUST create a missing -wal \
         (btreeInitPage read-version==2 path), so 'both names absent' alone is not a safe shape"
    );
    assert!(
        shm_created,
        "the created -wal is followed by xShmMap creating -shm"
    );
    drop(writer);
}

/// A2 变体：`-shm` 在、`-wal` 缺（WAL 头主库）→ 同一 `btreeInitPage` 路径仍会创建
/// `-wal` 空文件；孤立的 `-shm` 会被复用（内容可被恢复流程改写），但不产生 WAL 帧。
#[test]
fn r5_0_p3d_shm_only_creates_wal_and_ignores_orphan_index() {
    let _held = serial();
    let source = TempDir::new("shm-src");
    let writer = wal_db_with_live_writer(&source.path, SENTINEL);
    let target = TempDir::new("shm-only");
    let db = target.db();
    copy_file(&source.db(), &db);
    copy_file(&source.sidecar("-shm"), &target.sidecar("-shm"));
    assert!(!target.sidecar("-wal").exists());

    let reader = open_readonly(&db).expect("open reader");
    let rows = count_rows(&reader).expect("read main");
    let value = read_single_row(&reader);
    let wal_created = target.sidecar("-wal").exists();
    drop(reader);

    assert_eq!(rows, 0, "orphan -shm must not make WAL frames readable");
    assert!(
        matches!(value, Err(rusqlite::Error::QueryReturnedNoRows)),
        "orphan -shm must not resurrect frames whose -wal is absent; got {value:?}"
    );
    println!("p3d: orphan -shm present, read-only open created -wal={wal_created}");
    assert!(
        wal_created,
        "WAL-header main db always re-opens WAL with CREATE, even when -wal is absent"
    );
    drop(writer);
}

/// `winAccess` 把零长度文件当不存在：0 字节 `-wal` 不会触发 WAL 打开，也不建 `-shm`。
#[test]
fn r5_0_p3e_zero_length_wal_is_treated_as_absent() {
    let _held = serial();
    let dir = TempDir::new("zero-wal");
    let db = clean_rollback_db(&dir.path, "ORIGINAL");
    std::fs::write(dir.sidecar("-wal"), b"").expect("create zero-length wal");
    assert_eq!(probe_absence(&dir.sidecar("-shm")), AbsenceProbe::Absent);

    let reader = open_readonly(&db).expect("open reader");
    let value = read_single_row(&reader).expect("read main");
    drop(reader);

    assert_eq!(value, "ORIGINAL");
    assert_eq!(
        std::fs::metadata(dir.sidecar("-wal"))
            .expect("wal meta")
            .len(),
        0,
        "zero-length wal must stay zero-length"
    );
    assert_eq!(
        probe_absence(&dir.sidecar("-shm")),
        AbsenceProbe::Absent,
        "zero-length wal must not cause SHM creation"
    );
}

/// 薄代理正例：经命名 VFS 打开同一 WAL 库并读到哨兵；WAL 的 `xOpen` 清掉 CREATE 后
/// 仍打开**原对象**；SHM 不出现在 `xOpen` 日志里（只在 `xShmMap` 内被底 VFS 打开）。
#[test]
fn r5_0_p4_proxy_reads_wal_sentinel_and_shm_bypasses_xopen() {
    let _held = serial();
    register_proxy_vfs().expect("register proxy");
    let dir = TempDir::new("proxy-ok");
    let db = dir.db();
    let writer = wal_db_with_live_writer(&dir.path, SENTINEL);
    let main_pin = pin_existing(&db).expect("pin main");
    let wal_pin = pin_existing(&dir.sidecar("-wal")).expect("pin wal");
    let shm_pin = pin_existing(&dir.sidecar("-shm")).expect("pin shm");
    assert_eq!(
        probe_absence(&dir.sidecar("-journal")),
        AbsenceProbe::Absent
    );
    arm_guard(
        main_pin,
        SidecarBaseline::Present(wal_pin),
        SidecarBaseline::Present(shm_pin),
        SidecarBaseline::Absent,
    );

    let conn = open_readonly_via_proxy(&db).expect("open via proxy");
    let after_open = records();
    let wal_during_open = after_open.iter().any(|record| record.kind == "wal");
    assert_eq!(
        read_single_row(&conn).expect("read sentinel through proxy"),
        SENTINEL
    );
    let all = records();
    for record in &all {
        println!("proxy record: {record}");
    }
    assert!(
        !wal_during_open,
        "sqlite3_open_v2 must be lazy (no WAL open before the first real read); \
         records after open={after_open:?}"
    );
    assert!(
        all.iter()
            .any(|record| record.kind == "main_db" && record.outcome == "ok_verified"),
        "main db open must be verified against the pinned handle; records={all:?}"
    );
    let wal_opens: Vec<_> = all
        .iter()
        .filter(|record| record.kind == "wal" && record.outcome != "delegating")
        .collect();
    assert_eq!(
        wal_opens.len(),
        1,
        "exactly one WAL xOpen result expected; records={all:?}"
    );
    assert_eq!(wal_opens[0].outcome, "ok_verified");
    assert_eq!(
        wal_opens[0].flags & ffi::SQLITE_OPEN_CREATE,
        0,
        "proxy must clear SQLITE_OPEN_CREATE for a pinned WAL"
    );
    assert!(
        !all.iter().any(|record| record.kind.contains("shm")),
        "SHM must never pass xOpen (it is opened inside xShmMap); records={all:?}"
    );
    let counters = counters();
    assert!(counters.wal_verifies >= 1);
    assert!(counters.main_verifies >= 1);
    assert_eq!(counters.main_mismatches + counters.wal_mismatches, 0);

    drop(conn);
    disarm_guard();
    drop(writer);
}

/// 薄代理反例，三个证据：
/// 1. 基线判缺席、文件已在 → `xAccess` 就 fail-closed（`late_sidecar_denied`），零 WAL `xOpen`；
/// 2. 直接对代理 `xOpen` 发一次未 pin 的 WAL 请求 → 零委托（纵深门，正常 SQLite 流程到不了）；
/// 3. pin 的路径对、`FileId` 错 → 实际打开后核验失配、立刻关闭并拒绝。
#[test]
fn r5_0_p5_proxy_rejects_unpinned_or_wrong_identity_wal() {
    let _held = serial();
    register_proxy_vfs().expect("register proxy");

    // ---- 子例一：基线 Absent，但文件已存在 → xAccess 拒绝 ----
    {
        let dir = TempDir::new("proxy-late");
        let db = dir.db();
        let writer = wal_db_with_live_writer(&dir.path, SENTINEL);
        arm_guard(
            pin_existing(&db).expect("pin main"),
            // 故意谎报缺席：证明「未证明的 WAL」绝不会被放行。
            SidecarBaseline::Absent,
            SidecarBaseline::Present(pin_existing(&dir.sidecar("-shm")).expect("pin shm")),
            SidecarBaseline::Absent,
        );
        let conn = open_readonly_via_proxy(&db).expect("open is lazy");
        let error = read_single_row(&conn).expect_err("unpinned WAL must fail closed");
        println!("unpinned wal read error: {error:?}");
        let all = records();
        assert!(
            all.iter()
                .any(|record| record.op == "xAccess"
                    && record.outcome.contains("late_sidecar_denied")),
            "late WAL must be denied in xAccess; records={all:?}"
        );
        assert!(
            !all.iter()
                .any(|record| record.op == "xOpen" && record.kind == "wal"),
            "no WAL xOpen may be delegated when xAccess denied; records={all:?}"
        );
        drop(conn);
        disarm_guard();
        drop(writer);
    }

    // ---- 子例二：直接调用代理 xOpen（纵深门），期望零委托 ----
    {
        let dir = TempDir::new("proxy-direct");
        let db = dir.db();
        let writer = wal_db_with_live_writer(&dir.path, SENTINEL);
        arm_guard(
            pin_existing(&db).expect("pin main"),
            SidecarBaseline::Absent,
            SidecarBaseline::Present(pin_existing(&dir.sidecar("-shm")).expect("pin shm")),
            SidecarBaseline::Absent,
        );
        let rc = direct_proxy_xopen(
            &dir.sidecar("-wal"),
            ffi::SQLITE_OPEN_READWRITE | ffi::SQLITE_OPEN_CREATE | ffi::SQLITE_OPEN_WAL,
        );
        assert_eq!(rc, ffi::SQLITE_CANTOPEN);
        let all = records();
        assert!(
            all.iter().any(|record| record.op == "xOpen"
                && record.kind == "wal"
                && record.outcome == "denied_unpinned_wal"),
            "direct unpinned WAL xOpen must be denied before delegation; records={all:?}"
        );
        assert_eq!(counters().wal_verifies, 0);
        disarm_guard();
        drop(writer);
    }

    // ---- 子例三：路径对、FileId 错 → post-open 核验失配 ----
    {
        let dir = TempDir::new("proxy-forged");
        let db = dir.db();
        let writer = wal_db_with_live_writer(&dir.path, SENTINEL);
        let mut forged = pin_existing(&dir.sidecar("-wal")).expect("pin wal");
        forged.file_id = (forged.file_id.0, forged.file_id.1 ^ 0xFFFF);
        arm_guard(
            pin_existing(&db).expect("pin main"),
            SidecarBaseline::Present(forged),
            SidecarBaseline::Present(pin_existing(&dir.sidecar("-shm")).expect("pin shm")),
            SidecarBaseline::Absent,
        );
        let conn = open_readonly_via_proxy(&db).expect("open is lazy");
        let error = read_single_row(&conn).expect_err("FileId mismatch must fail closed");
        println!("forged wal read error: {error:?}");
        let all = records();
        assert!(
            all.iter()
                .any(|record| record.kind == "wal" && record.outcome == "post_verify_mismatch"),
            "forged WAL must be opened then rejected by handle identity; records={all:?}"
        );
        assert_eq!(counters().wal_mismatches, 1);
        assert_eq!(counters().wal_verifies, 0);
        drop(conn);
        disarm_guard();
        drop(writer);
    }
    // ---- 子例四：直接 xOpen 的失败必须满足 `pMethods == NULL` 后置条件 ----
    {
        let dir = TempDir::new("proxy-postcond");
        let db = dir.db();
        let writer = wal_db_with_live_writer(&dir.path, SENTINEL);
        let mut forged = pin_existing(&dir.sidecar("-wal")).expect("pin wal");
        forged.file_id = (forged.file_id.0, forged.file_id.1 ^ 0xAAAA);
        arm_guard(
            pin_existing(&db).expect("pin main"),
            SidecarBaseline::Present(forged),
            SidecarBaseline::Present(pin_existing(&dir.sidecar("-shm")).expect("pin shm")),
            SidecarBaseline::Absent,
        );
        let (rc, methods_null) = direct_proxy_xopen_checked(
            &dir.sidecar("-wal"),
            ffi::SQLITE_OPEN_READWRITE | ffi::SQLITE_OPEN_CREATE | ffi::SQLITE_OPEN_WAL,
        );
        assert_eq!(rc, ffi::SQLITE_CANTOPEN);
        assert!(
            methods_null,
            "failed xOpen MUST leave pMethods NULL (sqlite3OsOpen postcondition)"
        );
        disarm_guard();
        drop(writer);
    }
}

/// 直接调用探针 VFS 的 `xOpen`（不经过 SQLite 连接），用于验证「纵深门」的零委托。
fn direct_proxy_xopen(path: &Path, flags: i32) -> i32 {
    direct_proxy_xopen_checked(path, flags).0
}

/// 同 [`direct_proxy_xopen`]，额外返回失败后 `pMethods == NULL` 是否成立。
fn direct_proxy_xopen_checked(path: &Path, flags: i32) -> (i32, bool) {
    let proxy = unsafe { ffi::sqlite3_vfs_find(PROBE_VFS_NAME_C.as_ptr()) };
    assert!(!proxy.is_null(), "probe vfs must be registered");
    let vfs = unsafe { &*proxy };
    let size = (vfs.szOsFile as usize).max(std::mem::size_of::<ffi::sqlite3_file>());
    let mut buffer = vec![0u64; size.div_ceil(8) + 1];
    let name = std::ffi::CString::new(path.to_string_lossy().as_bytes()).expect("cstring path");
    let mut out_flags = 0;
    let rc = unsafe {
        (vfs.xOpen.expect("proxy xOpen"))(
            proxy,
            name.as_ptr(),
            buffer.as_mut_ptr().cast(),
            flags,
            &mut out_flags,
        )
    };
    let methods_null = unsafe {
        (*(buffer.as_ptr() as *const ffi::sqlite3_file))
            .pMethods
            .is_null()
    };
    (rc, methods_null)
}

/// 确定性停点与空窗真实性：
///
/// 子例一（基线缺防线）：干净 rollback 基线后、首次读前把同源 WAL 放到位，
/// 默认 VFS 会**消费这个晚到 WAL** 并读出哨兵 —— 这就是 R5-1 要 RED 的窗口。
/// 子例二（pinned）：同一窗口内 rename `-wal` 被 OS 拒绝；`xAccess` 先于 `xOpen`。
#[test]
fn r5_0_p6_access_to_open_window_is_real_and_pin_closes_it() {
    let _held = serial();
    register_proxy_vfs().expect("register proxy");

    // ---- 子例一：默认 VFS 消费晚到 WAL（基线缺防线） ----
    {
        let source = TempDir::new("stop-src");
        let writer = wal_db_with_live_writer(&source.path, SENTINEL);
        let target = TempDir::new("stop-open");
        let db = target.db();
        // 基线：只有主库（checkpoint 过、rollback 可读），两个伴随名都缺席。
        copy_file(&source.db(), &db);
        assert_eq!(probe_absence(&target.sidecar("-wal")), AbsenceProbe::Absent);
        assert_eq!(probe_absence(&target.sidecar("-shm")), AbsenceProbe::Absent);
        // 基线后、首次读前：把同源（同一主库内容）的 WAL 放到位。
        copy_file(&source.sidecar("-wal"), &target.sidecar("-wal"));
        let reader = open_readonly(&db).expect("open reader");
        let value = read_single_row(&reader).expect("late WAL must be consumed by default vfs");
        println!("late-wal baseline read: {value}");
        assert_eq!(
            value, SENTINEL,
            "without the guard a late WAL IS consumed — this is the window R5-1 must RED"
        );
        drop(reader);
        drop(writer);
    }

    // ---- 子例二：pinned 情形，`xAccess`→`xOpen` 窗口内替换必被拒 ----
    {
        let dir = TempDir::new("stop-pinned");
        let db = dir.db();
        let writer = wal_db_with_live_writer(&dir.path, SENTINEL);
        let wal = dir.sidecar("-wal");
        let outcome = hook_slot();
        arm_guard(
            pin_existing(&db).expect("pin main"),
            SidecarBaseline::Present(pin_existing(&wal).expect("pin wal")),
            SidecarBaseline::Present(pin_existing(&dir.sidecar("-shm")).expect("pin shm")),
            SidecarBaseline::Absent,
        );
        let hook_outcome = Arc::clone(&outcome);
        let wal_for_hook = wal.clone();
        set_access_stop("wal_present", move || {
            let mut moved = wal_for_hook.as_os_str().to_os_string();
            moved.push(".moved");
            let denied = std::fs::rename(&wal_for_hook, PathBuf::from(moved)).is_err();
            *hook_outcome
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = Some(if denied {
                Ok(())
            } else {
                Err("rename was allowed inside the xAccess→xOpen window".to_string())
            });
        });
        let conn = open_readonly_via_proxy(&db).expect("open via proxy");
        assert_eq!(read_single_row(&conn).expect("read sentinel"), SENTINEL);
        assert_eq!(
            counters().access_stop_runs,
            1,
            "access stop must run exactly once"
        );
        assert_eq!(
            *outcome.lock().unwrap_or_else(|error| error.into_inner()),
            Some(Ok(())),
            "pinned WAL must not be replaceable inside the xAccess→xOpen window"
        );
        let all = records();
        println!("stop records: {all:?}");
        let wal_access_index = all
            .iter()
            .position(|record| record.op == "xAccess" && record.kind == "wal_present")
            .expect("WAL access must be recorded");
        let wal_open_index = all
            .iter()
            .position(|record| record.op == "xOpen" && record.kind == "wal")
            .expect("WAL open must be recorded");
        assert!(
            wal_access_index < wal_open_index,
            "xAccess must precede xOpen; records={all:?}"
        );
        drop(conn);
        disarm_guard();
        drop(writer);
    }
}

/// 缺席基线 + 晚到：`xAccess` 委托前停点创建 WAL，守门必须在 `xAccess` 就失败，
/// 零 `xOpen(wal)`、零业务查询、零 SHM 创建。第二个子例覆盖 rollback `-journal` 晚到。
#[test]
fn r5_0_p7_late_sidecar_after_absent_baseline_fails_closed() {
    let _held = serial();
    register_proxy_vfs().expect("register proxy");

    // ---- 晚到 WAL ----
    {
        let dir = TempDir::new("late-wal");
        let db = clean_rollback_db(&dir.path, "ORIGINAL");
        let wal = dir.sidecar("-wal");
        let shm = dir.sidecar("-shm");
        assert_eq!(probe_absence(&wal), AbsenceProbe::Absent);
        let outcome = hook_slot();
        arm_guard(
            pin_existing(&db).expect("pin main"),
            SidecarBaseline::Absent,
            SidecarBaseline::Absent,
            SidecarBaseline::Absent,
        );
        let hook_outcome = Arc::clone(&outcome);
        let wal_for_hook = wal.clone();
        set_access_stop("wal_absent", move || {
            let result = std::fs::write(&wal_for_hook, vec![0u8; 32])
                .map_err(|error| format!("late wal write failed: {error}"));
            *hook_outcome
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = Some(result);
        });

        let conn = open_readonly_via_proxy(&db).expect("open is lazy");
        let error = read_single_row(&conn).expect_err("late WAL must fail closed");
        println!("late wal error: {error:?}");
        assert_eq!(
            *outcome.lock().unwrap_or_else(|error| error.into_inner()),
            Some(Ok(())),
            "hook must have created the late WAL"
        );
        assert_eq!(counters().access_stop_runs, 1);
        let all = records();
        assert!(
            all.iter().any(|record| {
                record.op == "xAccess" && record.outcome.contains("late_sidecar_denied")
            }),
            "late WAL must be denied inside xAccess; records={all:?}"
        );
        assert!(
            !all.iter()
                .any(|record| record.op == "xOpen" && record.kind == "wal"),
            "no WAL xOpen may be delegated after a late-arrival denial; records={all:?}"
        );
        assert_eq!(
            probe_absence(&shm),
            AbsenceProbe::Absent,
            "denied read must not create SHM"
        );
        drop(conn);
        disarm_guard();
    }

    // ---- 晚到 rollback journal ----
    {
        let dir = TempDir::new("late-journal");
        let db = clean_rollback_db(&dir.path, "ORIGINAL");
        let journal = dir.sidecar("-journal");
        assert_eq!(probe_absence(&journal), AbsenceProbe::Absent);
        let outcome = hook_slot();
        arm_guard(
            pin_existing(&db).expect("pin main"),
            SidecarBaseline::Absent,
            SidecarBaseline::Absent,
            SidecarBaseline::Absent,
        );
        let hook_outcome = Arc::clone(&outcome);
        let journal_for_hook = journal.clone();
        set_access_stop("journal_absent", move || {
            let result = std::fs::write(&journal_for_hook, vec![0u8; 64])
                .map_err(|error| format!("late journal write failed: {error}"));
            *hook_outcome
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = Some(result);
        });
        let conn = open_readonly_via_proxy(&db).expect("open is lazy");
        let error = read_single_row(&conn).expect_err("late journal must fail closed");
        println!("late journal error: {error:?}");
        assert_eq!(
            *outcome.lock().unwrap_or_else(|error| error.into_inner()),
            Some(Ok(()))
        );
        let all = records();
        assert!(
            all.iter().any(|record| {
                record.op == "xAccess"
                    && record.kind == "journal_absent"
                    && record.outcome.contains("late_sidecar_denied")
            }),
            "late journal must be denied inside xAccess; records={all:?}"
        );
        drop(conn);
        disarm_guard();
    }
}

/// A3/A4：SQLite 自己的 WAL/SHM 句柄与 `winShmNode` 存活期；同 key 多连接；不同库互不串。
#[test]
fn r5_0_p8_shm_node_lifetime_and_multi_connection() {
    let _held = serial();
    register_proxy_vfs().expect("register proxy");
    let dir = TempDir::new("shm-node");
    let db = dir.db();

    // 让 writer 关闭时不 checkpoint，把 WAL/SHM 留在磁盘上且没有活连接。
    wal_db_without_close_checkpoint(&dir.path, SENTINEL);
    let wal = dir.sidecar("-wal");
    let shm = dir.sidecar("-shm");
    assert!(wal.exists(), "no-ckpt-on-close must keep -wal");
    assert!(shm.exists(), "no-ckpt-on-close must keep -shm");

    // 连接 A 打开 → 建立 winShmNode（持有 hSharedShm，无 SHARE_DELETE）。
    let conn_a = open_readonly(&db).expect("open a");
    assert_eq!(read_single_row(&conn_a).expect("read a"), SENTINEL);
    let conn_b = open_readonly(&db).expect("open b");
    assert_eq!(read_single_row(&conn_b).expect("read b"), SENTINEL);
    expect_denied(&shm, "rename");
    drop(conn_b);
    // A 仍在：节点仍持有 hSharedShm。
    expect_denied(&shm, "rename");
    drop(conn_a);
    // 最后一个连接关闭 → winShmPurge 释放节点与句柄 → 名字可替换。
    let mut shm_moved = shm.as_os_str().to_os_string();
    shm_moved.push(".moved");
    std::fs::rename(&shm, PathBuf::from(&shm_moved))
        .expect("after last connection closes, -shm name must be replaceable");
    std::fs::rename(PathBuf::from(shm_moved), &shm).expect("restore shm name");

    // 我们的 pin 叠加在 native 之上：pin 存在 → 即使没有 SQLite 连接也不能替换。
    let shm_pin = pin_existing(&shm).expect("pin shm");
    expect_denied(&shm, "rename");
    let conn_c = open_readonly(&db).expect("open c");
    assert_eq!(read_single_row(&conn_c).expect("read c"), SENTINEL);
    // 反方向验证「conn 先于 pins 关闭」是必要条件：先放 pin、conn 还开着，
    // 名字仍被 SQLite 自己的句柄钉住，替换依然失败。
    drop(shm_pin);
    expect_denied(&shm, "rename");
    drop(conn_c);
    expect_allowed_remove(&shm);

    // 不同数据库并行：各自哨兵独立可读。
    let dir2 = TempDir::new("shm-node-2");
    let writer2 = wal_db_with_live_writer(&dir2.path, SENTINEL_2);
    let conn1 = open_readonly(&db).expect("open db1");
    let conn2 = open_readonly(&dir2.db()).expect("open db2");
    assert_eq!(read_single_row(&conn2).expect("read db2"), SENTINEL_2);
    drop((conn1, conn2, writer2));
}

/// 目录 pin：无 `FILE_SHARE_DELETE` 的目录句柄阻止该目录（及其祖先）被重命名。
#[test]
fn r5_0_p9_directory_pin_blocks_parent_rename() {
    let _held = serial();
    let outer = TempDir::new("dir-pin");
    let inner = outer.path.join("data");
    std::fs::create_dir_all(&inner).expect("create inner");
    std::fs::write(inner.join("state.db"), b"x").expect("write");

    let pins = pin_directory_chain(&inner).expect("pin directory chain");
    let renamed = outer.path.join("data-moved");
    let result = std::fs::rename(&inner, &renamed);
    let error = result.expect_err("pinned directory chain must block rename");
    let code = error.raw_os_error().unwrap_or(0) as u32;
    assert!(
        code == 32 || code == 5 || code == 33,
        "directory rename denied with unexpected code {code}: {error}"
    );
    drop(pins);
    std::fs::rename(&inner, &renamed).expect("rename must succeed after directory pins drop");
    assert!(renamed.join("state.db").exists());
}

/// 守门下的两种「可读形态」判定（架构 §2 第 2 条）：
/// 1. 干净 rollback + 三伴随名全缺 → 读了主库、成功、零创建；
/// 2. WAL 头主库 + 双缺 → 必须在代理 `xOpen`（`btreeInitPage` 的 CREATE 请求）被拒，
///    读失败、且**零文件创建**。
#[test]
fn r5_0_p11_guard_shapes_clean_rollback_vs_wal_header_double_absent() {
    let _held = serial();
    register_proxy_vfs().expect("register proxy");

    // ---- 子例一：干净 rollback 正例 ----
    {
        let dir = TempDir::new("guard-rollback");
        let db = clean_rollback_db(&dir.path, "ORIGINAL");
        arm_guard(
            pin_existing(&db).expect("pin main"),
            SidecarBaseline::Absent,
            SidecarBaseline::Absent,
            SidecarBaseline::Absent,
        );
        let conn = open_readonly_via_proxy(&db).expect("open guard");
        assert_eq!(read_single_row(&conn).expect("read main"), "ORIGINAL");
        assert_eq!(count_rows(&conn).expect("count"), 1);
        drop(conn);
        let all = records();
        println!("guard rollback records: {all:?}");
        assert!(
            !all.iter()
                .any(|record| record.op == "xOpen" && record.kind != "main_db"),
            "clean rollback read must only open the main db; records={all:?}"
        );
        assert_eq!(probe_absence(&dir.sidecar("-wal")), AbsenceProbe::Absent);
        assert_eq!(probe_absence(&dir.sidecar("-shm")), AbsenceProbe::Absent);
        assert_eq!(
            probe_absence(&dir.sidecar("-journal")),
            AbsenceProbe::Absent
        );
        disarm_guard();
    }

    // ---- 子例二：WAL 头 + 双缺 → fail-closed 且零创建 ----
    {
        let source = TempDir::new("guard-walhdr-src");
        let writer = wal_db_with_live_writer(&source.path, SENTINEL);
        let dir = TempDir::new("guard-walhdr");
        let db = dir.db();
        copy_file(&source.db(), &db);
        assert_eq!(probe_absence(&dir.sidecar("-wal")), AbsenceProbe::Absent);
        assert_eq!(probe_absence(&dir.sidecar("-shm")), AbsenceProbe::Absent);
        arm_guard(
            pin_existing(&db).expect("pin main"),
            SidecarBaseline::Absent,
            SidecarBaseline::Absent,
            SidecarBaseline::Absent,
        );
        let conn = open_readonly_via_proxy(&db).expect("open is lazy");
        let error =
            count_rows(&conn).expect_err("WAL-header main with double-absent must fail closed");
        println!("guard wal-header double-absent error: {error:?}");
        drop(conn);
        let all = records();
        assert!(
            all.iter().any(|record| record.op == "xOpen"
                && record.kind == "wal"
                && record.outcome.starts_with("denied")),
            "btreeInitPage WAL re-open must be denied before delegation; records={all:?}"
        );
        assert_eq!(
            probe_absence(&dir.sidecar("-wal")),
            AbsenceProbe::Absent,
            "denied CREATE-open must not leave a -wal file"
        );
        assert_eq!(
            probe_absence(&dir.sidecar("-shm")),
            AbsenceProbe::Absent,
            "denied read must not create -shm"
        );
        disarm_guard();
        drop(writer);
    }
}

/// 守门 `xDelete` 的纵深门：直接对代理发 `xDelete`，必须零委托且文件仍在。
#[test]
fn r5_0_p12_guard_delete_gate_denies_in_scope_names() {
    let _held = serial();
    register_proxy_vfs().expect("register proxy");
    let dir = TempDir::new("guard-delete");
    let db = dir.db();
    let writer = wal_db_with_live_writer(&dir.path, SENTINEL);
    let wal = dir.sidecar("-wal");
    arm_guard(
        pin_existing(&db).expect("pin main"),
        SidecarBaseline::Present(pin_existing(&wal).expect("pin wal")),
        SidecarBaseline::Present(pin_existing(&dir.sidecar("-shm")).expect("pin shm")),
        SidecarBaseline::Absent,
    );
    let rc = direct_proxy_xdelete(&wal);
    assert_eq!(rc, ffi::SQLITE_IOERR_DELETE);
    assert!(wal.exists(), "guarded xDelete must not remove the WAL");
    let all = records();
    assert!(
        all.iter().any(|record| record.op == "xDelete"
            && record.kind == "scope"
            && record.outcome == "denied_guard_delete"),
        "direct xDelete must be denied; records={all:?}"
    );
    disarm_guard();
    drop(writer);
}

/// 直接调用探针 VFS 的 `xDelete`（不经过 SQLite），用于验证删除门零委托。
fn direct_proxy_xdelete(path: &Path) -> i32 {
    let proxy = unsafe { ffi::sqlite3_vfs_find(PROBE_VFS_NAME_C.as_ptr()) };
    assert!(!proxy.is_null(), "probe vfs must be registered");
    let vfs = unsafe { &*proxy };
    let name = std::ffi::CString::new(path.to_string_lossy().as_bytes()).expect("cstring path");
    unsafe { (vfs.xDelete.expect("proxy xDelete"))(proxy, name.as_ptr(), 0) }
}

/// `readonly_shm=1` 只改 `isReadonly` 标志，不把 `winHandleOpen` 变成 `OPEN_EXISTING`：
/// 缺失的 `-shm` 仍会被创建（或被拒绝），但绝不会「安全地只读打开原对象」。
#[test]
fn r5_0_p13_readonly_shm_still_uses_open_always() {
    let _held = serial();
    let source = TempDir::new("roshm-src");
    let writer = wal_db_with_live_writer(&source.path, SENTINEL);
    let target = TempDir::new("roshm");
    let db = target.db();
    copy_file(&source.db(), &db);
    copy_file(&source.sidecar("-wal"), &target.sidecar("-wal"));
    assert_eq!(probe_absence(&target.sidecar("-shm")), AbsenceProbe::Absent);

    let uri = format!(
        "file:{}?readonly_shm=1",
        db.to_string_lossy().replace('\\', "/")
    );
    let opened = Connection::open_with_flags(
        &uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    );
    let result = match opened {
        Ok(conn) => {
            let read = read_single_row(&conn).map(|value| value == SENTINEL);
            (read, target.sidecar("-shm").exists(), None)
        }
        Err(error) => (Err(error), target.sidecar("-shm").exists(), Some(())),
    };
    println!(
        "readonly_shm=1: read={:?} shm_created={} open_failed={}",
        result.0.is_ok(),
        result.1,
        result.2.is_some()
    );
    // 无论成功或失败，都不能出现「SHM 缺席 + 明确只读语义」的假安全：
    // 只要读取成功，SHM 必然已被创建。
    if result.0.is_ok() {
        assert!(
            result.1,
            "readonly_shm=1 read succeeded, so the missing -shm must have been created by OPEN_ALWAYS"
        );
    }
    // 说明性断言：`readonly_shm` 没有改变创建语义（台账结论见最终报告）。
    assert!(
        result.1 || result.0.is_err(),
        "if -shm was neither created nor the read failed, the source semantics would be different"
    );
    drop(writer);
}

/// `winShmNodeList` 是**进程级、按 SQLite 路径文本**（`sqlite3StrICmp("<zPath>-shm")`）
/// 匹配的全局缓存：注册不同的 VFS 名**不是**隔离证据。
///
/// 可观测证据：A 经命名 VFS 以 `readonly_shm=1` 首次建节点（`isReadonly=1`、
/// 映射为只读），随后 B 经**默认 VFS** 以读写方式打开同一路径并写入 —— 若节点被
/// 跨 VFS 复用，`winShmMap` 末尾 `if(isReadonly) rc=SQLITE_READONLY` 会让 B 的写
/// 失败为 `SQLITE_READONLY`。这同时是 R5-2 必须避免把只读/只映射语义泄漏给其它连接的理由。
#[test]
fn r5_0_p14_shm_node_cache_is_shared_across_vfs_names() {
    let _held = serial();
    register_proxy_vfs().expect("register proxy");
    let dir = TempDir::new("shm-cache");
    wal_db_without_close_checkpoint(&dir.path, SENTINEL);
    let db = dir.db();
    let wal = dir.sidecar("-wal");
    let shm = dir.sidecar("-shm");
    arm_guard(
        pin_existing(&db).expect("pin main"),
        SidecarBaseline::Present(pin_existing(&wal).expect("pin wal")),
        SidecarBaseline::Present(pin_existing(&shm).expect("pin shm")),
        SidecarBaseline::Absent,
    );
    let uri = format!(
        "file:{}?readonly_shm=1",
        db.to_string_lossy().replace('\\', "/")
    );
    let conn_a = Connection::open_with_flags_and_vfs(
        &uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        PROBE_VFS_NAME,
    )
    .expect("open a via proxy");
    assert_eq!(
        read_single_row(&conn_a).expect("a must read via readonly shm mapping"),
        SENTINEL
    );

    // B：默认 VFS、读写连接。不同 VFS 名，但路径文本相同 → 同一个 winShmNode key。
    let conn_b = Connection::open(&db).expect("open b via default vfs");
    let wrote = conn_b.execute("INSERT INTO t VALUES('from-default-vfs')", []);
    println!("cross-vfs writer on readonly_shm node: {wrote:?}");
    let error = wrote.expect_err(
        "a writer reusing a readonly_shm winShmNode must fail with SQLITE_READONLY; \
         success would mean the node was NOT shared across VFS names",
    );
    let extended = match &error {
        rusqlite::Error::SqliteFailure(failure, _) => failure.extended_code,
        other => panic!("unexpected error: {other:?}"),
    };
    assert_eq!(
        extended,
        ffi::SQLITE_READONLY,
        "expected SQLITE_READONLY from the shared readonly node; got {error:?}"
    );
    drop(conn_b);
    drop(conn_a);
    disarm_guard();
}

/// 路径**文本形态**决定 `winShmNode` key（`sqlite3StrICmp("<zPath>-shm")`，无 FileId）。
/// 因此给守门连接选一个与其它进程内路径不同的文本形态，可强制建一个**只属于自己的新节点**：
/// 该节点由我们的 `xOpen` 在已 pin 的名字上 `OPEN_ALWAYS` 创建，SHM 来源可证。
///
/// 实证：A 用 plain `C:\...`（`readonly_shm=1`）建节点；B 用 verbatim `\\?\C:\...`
/// （同一文件、不同文本）读写打开并成功写入 —— 说明两者 key 不同、节点不串。
/// 反向对照（同文本）见 `r5_0_p14`：同一个 key 时 B 会被 READONLY 打回。
#[test]
fn r5_0_p15_distinct_path_text_yields_fresh_shm_node() {
    let _held = serial();
    let dir = TempDir::new("shm-text");
    wal_db_without_close_checkpoint(&dir.path, SENTINEL);
    let canonical = std::fs::canonicalize(dir.db()).expect("canonicalize");
    let verbatim = canonical.to_string_lossy().into_owned();
    assert!(
        verbatim.starts_with(r"\\?\"),
        "GetFinalPathName-derived path must be verbatim: {verbatim}"
    );
    let plain = verbatim
        .strip_prefix(r"\\?\")
        .unwrap_or(&verbatim)
        .to_string();
    assert_ne!(plain, verbatim);

    // A：plain 文本 + readonly_shm=1 → 在 plain key 上建 isReadonly=1 的节点。
    let uri_a = format!("file:{}?readonly_shm=1", plain.replace('\\', "/"));
    let conn_a = Connection::open_with_flags(
        &uri_a,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .expect("open plain-path reader");
    assert_eq!(
        read_single_row(&conn_a).expect("plain reader reads sentinel"),
        SENTINEL
    );

    // B：verbatim 文本 + 读写 → 不同 key，应是全新节点，写成功。
    let conn_b = Connection::open(&verbatim).expect("open verbatim-path writer");
    let wrote = conn_b.execute("INSERT INTO t VALUES('verbatim-writer')", []);
    println!("distinct-text writer result: {wrote:?}");
    wrote.expect(
        "a different path text must produce a separate winShmNode (no readonly inheritance)",
    );
    drop(conn_b);
    drop(conn_a);
}

/// 关闭阶段：连接 drop 时底层不删除/不改写伴随文件；守门 `xDelete` 对作用域内名字零委托。
#[test]
fn r5_0_p10_close_does_not_delete_sidecars() {
    let _held = serial();
    register_proxy_vfs().expect("register proxy");
    let dir = TempDir::new("close");
    let db = dir.db();
    let writer = wal_db_with_live_writer(&dir.path, SENTINEL);
    let wal = dir.sidecar("-wal");
    let shm = dir.sidecar("-shm");
    let wal_len = std::fs::metadata(&wal).expect("meta").len();
    arm_guard(
        pin_existing(&db).expect("pin main"),
        SidecarBaseline::Present(pin_existing(&wal).expect("pin wal")),
        SidecarBaseline::Present(pin_existing(&shm).expect("pin shm")),
        SidecarBaseline::Absent,
    );
    let conn = open_readonly_via_proxy(&db).expect("open");
    assert_eq!(read_single_row(&conn).expect("read"), SENTINEL);
    drop(conn);
    let all = records();
    let deletes: Vec<_> = all.iter().filter(|record| record.op == "xDelete").collect();
    println!("delete records: {deletes:?}");
    assert!(
        deletes
            .iter()
            .all(|record| record.kind != "scope" || record.outcome == "denied_guard_delete"),
        "guard must never delegate delete for in-scope names; records={all:?}"
    );
    assert_eq!(std::fs::metadata(&wal).expect("wal meta").len(), wal_len);
    assert!(shm.exists());
    disarm_guard();
    drop(writer);
}

// ===========================================================================
// R5_1_HANDOFF —— R5-1 可直接使用的夹具/停点/接口清单
// ===========================================================================
//
// 夹具（本文件已实现且自测）：
// - `wal_db_with_live_writer(dir, sentinel)`：rollback 建表 + 切 WAL + 唯一未 checkpoint
//   哨兵 + 活 writer；`-wal` 非空、`-shm` 存在。A1/A3 主夹具。
// - `wal_db_without_close_checkpoint(dir, sentinel)`：关 writer 但不 checkpoint，留
//   `-wal`/`-shm` 且无活连接。A3「活 writer 之外的合法共享」与节点存活期夹具。
// - `clean_rollback_db(dir, row)`：干净 rollback（三伴随名全缺）。A2 基线。
// - `TempDir` / `copy_file` / `probe_absence` / `pin_existing` / `pin_directory_chain`。
//
// 确定性停点：
// - `set_access_stop(kind, hook)`：`xAccess` **委托底 VFS 之前**运行，一次性。
//   A2 用它模拟「基线后、真实 xOpen/xShmMap 前」的空窗（晚到 WAL / SHM / journal）。
// - `set_open_stop(kind, hook)`：`xOpen` **委托底 VFS 之前**运行，一次性。
// - A1 的 after_sidecar_baseline / after_sqlite_open_before_first_read 生产侧位置：
//   前者 = `BoundSqliteConn::open` 里 pin 完成基线之后、`open_readonly_with_timeout` 之前
//   （与既有 `run_test_after_history_pinned_hook` 同点；本批已在父文件加好钩子机制，
//   调用点留给 R5-2 在基线代码落位）；后者 = 同一函数里 `open_readonly_with_timeout`
//   返回 Ok 之后、任何 schema 探测之前（本批已加执行点）。
//   实证：sqlite3_open_v2 是惰性的（p4 断言 open 阶段零 WAL xOpen），因此后一个停点
//   确实早于 pager 的 `xAccess(WAL)`/`xOpen(WAL)`/`xShmMap`。
//
// 接口建议（BoundSqliteFiles 最小字段）：
// - `main: PinnedFile`
// - `wal: Present(PinnedFile) | Absent`、`shm: ...`、`journal: ...`（每次读重建）
// - `parent_dir_pins: Vec<File>`（canonical 目录链，无 SHARE_DELETE）
// - 生命周期：`conn` 字段声明在 pins 之前（Rust 按声明顺序 drop）；`disarm` 在 conn drop
//   之后；不允许跨 await / 跨 exec / 持入运行态。
// - 需要打开的 Win32 权限：文件 = `GENERIC_READ` + `SHARE_READ|SHARE_WRITE`（无 DELETE）+
//   `FILE_FLAG_OPEN_REPARSE_POINT`；目录 = `FILE_GENERIC_READ`/`GENERIC_READ` +
//   `FILE_FLAG_BACKUP_SEMANTICS` + 同共享模式。
// - 「实际 open 对象」核验：代理 `xOpen` 委托后用
//   `id->pMethods->xFileControl(id, SQLITE_FCNTL_WIN32_GET_HANDLE, &h)` 取真实句柄，
//   再比 `FileId` + `GetFinalPathNameByHandleW`。**失败返回前必须把 `pMethods` 置 NULL**
//   （`sqlite3OsOpen` 的 `assert(rc==SQLITE_OK || pFile->pMethods==0)` 与
//   `sqlite3OsClose` 的判据；`winClose` 自己不清）。p5 子例四直接验证该后置条件。
// - SHM 不由 `xOpen` 打开：`winOpenSharedMemory` 里 `winHandleOpen` 使用 `OPEN_ALWAYS`
//   （`GENERIC_READ|GENERIC_WRITE`，`readonly_shm=1` 时退化为 `GENERIC_READ` 但仍
//   `OPEN_ALWAYS`；p13 实测 `readonly_shm=1` 仍创建了缺失的 `-shm`），`readonly_shm`
//   只影响 `isReadonly` 标志与 `xShmMap` 末尾 `SQLITE_READONLY`；代理无法在 `xOpen`
//   里看到它，也无法读到 `winShmNode.hSharedShm` 的 FileId（无公开 API）。
//
// SHM 来源证明的**关键实测与风险**（R5-2 必读）：
// ① key 是 `sqlite3StrICmp(<zPath>-shm)`（大小写不敏感、纯路径文本、无 FileId）；
//    `sqlite3FileSuffix3` 在本依赖下是 no-op（未定义 `SQLITE_ENABLE_8_3_NAMES`），
//    伴随名就是 `<main>-wal/-shm/-journal`。
// ② 节点存活期间持有 `hSharedShm`（无 SHARE_DELETE）→ 该名字无法被替换，因此
//    「名字当前对象」==「节点缓存对象」；节点在最后一个连接关闭时被 `winShmPurge`
//    释放，之后名字才可替换（p8 实测）。
// ③ **key 不是守门入口独占**：`monitor::codex_thread_parser` 每 3 秒用默认 VFS 打开
//    同一 `state_5.sqlite` / `thread_history_1.sqlite`，且 `resolve` 已 canonicalize
//    成 `\\?\C:\...` 文本，与句柄最终路径同形 → 正常运行时大概率**已存在**同 key 的
//    `winShmNode`。p14 实测跨 VFS 复用（A 经命名 VFS 用 `readonly_shm=1` 建节点后，
//    B 经默认 VFS 写入得到 `SQLITE_READONLY`）。
// ④ 因此「只依赖 ② 的不变量」仍有一个残余角落：若节点是**经由重解析点**创建的
//    （`winHandleOpen` 会跟随重解析点，hSharedShm 落在目标 T 上），随后该重解析点名字
//    被替换成普通文件 S（节点句柄在 T 上，不阻止替换 S），我们 pin 到的就是 S 而 SQLite
//    仍映射 T —— 无法用公开 API 比对。父目录 pin（p9）挡不住这一条。
// ⑤ **推荐缓解（p15 已实证）**：给守门连接选一个与其它进程内路径**不同的文本形态**
//    （例如其它路径用 `\\?\C:\...` 时改用 plain `C:\...`，或反之），`winShmNode` key
//    随之不同 → 必然新建一个只属于本次读的节点；该节点由我们的 `xOpen` 在已 pin 的
//    名字上 `OPEN_ALWAYS` 创建，SHM 对象来源可证。主库同一性仍由 post-open `FileId`
//    核验，不因路径文本变化而减弱。需在 R5-2 里对候选真实路径（可能超过 MAX_PATH）
//    选定具体形态并复验。
// ⑥ 若复审不接受 ⑤（或真实路径无法构造合法且不同的文本形态），则必须改用
//    **隔离读者**（独立短命进程，`winShmNodeList` 从空开始且只被本入口使用），本探针
//    不能提供该证明。此为 P1-A 唯一未闭合点，其余（pin/拒绝/停点/删除门）均已实证。
//
// 其他实证：
// - 「双缺」不等于安全形态：WAL 头主库（page1 read/write version==2）在只读连接首次
//   读 page1 时，`btreeInitPage` 会再走 `sqlite3PagerOpenWal` → `sqlite3WalOpen`
//   （`READWRITE|CREATE|WAL`），**创建空 `-wal` 并随后创建 `-shm`**（p3c/p3d）。
//   因此放行条件必须是「主 header 为普通 rollback」或「已验双 companion」；代理对
//   Absent 基线的 WAL `xOpen` 一律拒绝（p11 子例二：fail-closed 且零创建）。
// - 零长度 `-wal` 被 `winAccess(SQLITE_ACCESS_EXISTS)` 当作「不存在」（p3e）；已 pin
//   的 WAL 变成零长度是合法 checkpoint 形态，xAccess 报 absent 时不得冒充存在。
// - 只读读连接关闭时不会尝试删除伴随文件（p10：零 `xDelete`）；`-shm` 缺失时只读读会
//   创建它（p3b），因此守卫必须基于 pin 而不是事后 stat。
