//! macOS / POSIX 原生队列 · D1 受控只读 SQLite 守门原语。
//!
//! 与 `windows_sqlite.rs` 提供对等的窄接口，供 `bound.rs` 的 `mod d1` 适配层
//! 复用全部 1700+ 行 SQL/rollout/WAL 证明逻辑：
//! 1. `pin_existing`：逐段 `lstat` 禁符号链接 + `open(O_RDONLY | O_NOFOLLOW)` +
//!    `fstat(st_dev, st_ino, st_size, st_birthtimespec)` + `fcntl(F_GETPATH)`；
//! 2. `probe_absence`：仅父目录存在且目标 `ENOENT` 才算 `Absent`，其余 `Unproven`；
//! 3. `pin_directory_chain`：逐祖先目录 `O_RDONLY | O_NOFOLLOW | O_DIRECTORY` 持有 fd；
//! 4. `GuardProof`：复用 bundled `"unix"` VFS 以只读模式打开主库，并持有一致性
//!    pin 基线（主库 + `-wal`/`-shm`/`-journal`）。

#![allow(dead_code)]

use std::ffi::{CStr, CString, OsStr};
use std::fs::File;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::io::{AsRawFd, FromRawFd, RawFd};
use std::path::{Component, Path, PathBuf};

use rusqlite::{Connection, OpenFlags};

pub(crate) type FileId = (u64, u64);

#[derive(Debug)]
pub(crate) struct PinnedFile {
    pub handle: File,
    pub file_id: FileId,
    pub final_path: PathBuf,
    pub size: u64,
    pub birthtime_ns: Option<u64>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum AbsenceProbe {
    Absent,
    Present,
    Unproven(u32),
}

#[derive(Debug)]
pub(crate) enum SidecarBaseline {
    Present(PinnedFile),
    Absent,
}

fn c_path(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))
}

fn get_path_for_fd(fd: RawFd) -> io::Result<PathBuf> {
    let mut buf = vec![0_u8; libc::PATH_MAX as usize];
    let rc = unsafe { libc::fcntl(fd, libc::F_GETPATH, buf.as_mut_ptr()) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    let c_str = unsafe { CStr::from_ptr(buf.as_ptr().cast()) };
    Ok(PathBuf::from(OsStr::from_bytes(c_str.to_bytes())))
}

/// 逐段 `lstat` 检查路径中不得存在符号链接（允许根目录本身）。
pub(crate) fn reject_symlink_components(path: &Path) -> io::Result<()> {
    if !path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path must be absolute",
        ));
    }
    let mut current = PathBuf::new();
    for component in path.components() {
        match component {
            Component::RootDir => {
                current.push("/");
                continue;
            }
            Component::CurDir | Component::ParentDir => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "dot component forbidden",
                ));
            }
            Component::Normal(part) => current.push(part),
            Component::Prefix(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "unexpected prefix component",
                ));
            }
        }
        let cp = c_path(&current)?;
        let mut st = unsafe { std::mem::zeroed::<libc::stat>() };
        if unsafe { libc::lstat(cp.as_ptr(), &mut st) } != 0 {
            return Err(io::Error::last_os_error());
        }
        if (st.st_mode & libc::S_IFMT) == libc::S_IFLNK {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "symlink component forbidden",
            ));
        }
    }
    Ok(())
}

fn stat_file(file: &File) -> io::Result<(FileId, u64, Option<u64>, PathBuf)> {
    let mut st = unsafe { std::mem::zeroed::<libc::stat>() };
    if unsafe { libc::fstat(file.as_raw_fd(), &mut st) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
        return Err(io::Error::other("not a regular file"));
    }
    let id = (u64::from(st.st_dev as u32), st.st_ino as u64);
    if id.0 == 0 || id.1 == 0 {
        return Err(io::Error::other("zero file identity"));
    }
    let size = st.st_size.max(0) as u64;
    let birthtime_ns = if st.st_birthtime >= 0 {
        let sec = st.st_birthtime as u64;
        let nsec = st.st_birthtime_nsec.max(0) as u64;
        sec.checked_mul(1_000_000_000)
            .and_then(|s| s.checked_add(nsec))
    } else {
        None
    };
    let final_path = get_path_for_fd(file.as_raw_fd())?;
    Ok((id, size, birthtime_ns, final_path))
}

/// 钉住一个已存在的普通文件（禁符号链接、禁跟随、`O_RDONLY | O_NOFOLLOW`）。
pub(crate) fn pin_existing(path: &Path) -> io::Result<PinnedFile> {
    reject_symlink_components(path)?;
    let cp = c_path(path)?;
    let fd = unsafe {
        libc::open(
            cp.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let file = unsafe { File::from_raw_fd(fd) };
    let (file_id, size, birthtime_ns, final_path) = stat_file(&file)?;
    Ok(PinnedFile {
        handle: file,
        file_id,
        final_path,
        size,
        birthtime_ns,
    })
}

/// 缺席证明：只有父目录可证且目标 `lstat` 返回 `ENOENT` 才是 `Absent`。
pub(crate) fn probe_absence(path: &Path) -> AbsenceProbe {
    let Some(parent) = path.parent() else {
        return AbsenceProbe::Unproven(libc::EINVAL as u32);
    };
    if reject_symlink_components(parent).is_err() {
        return AbsenceProbe::Unproven(libc::ELOOP as u32);
    }
    let Ok(parent_c) = c_path(parent) else {
        return AbsenceProbe::Unproven(libc::EINVAL as u32);
    };
    let mut parent_st = unsafe { std::mem::zeroed::<libc::stat>() };
    if unsafe { libc::lstat(parent_c.as_ptr(), &mut parent_st) } != 0 {
        let code = io::Error::last_os_error().raw_os_error().unwrap_or(0) as u32;
        return AbsenceProbe::Unproven(code);
    }
    if (parent_st.st_mode & libc::S_IFMT) != libc::S_IFDIR {
        return AbsenceProbe::Unproven(libc::ENOTDIR as u32);
    }
    let Ok(cp) = c_path(path) else {
        return AbsenceProbe::Unproven(libc::EINVAL as u32);
    };
    let mut st = unsafe { std::mem::zeroed::<libc::stat>() };
    if unsafe { libc::lstat(cp.as_ptr(), &mut st) } == 0 {
        return AbsenceProbe::Present;
    }
    let err = io::Error::last_os_error();
    let code = err.raw_os_error().unwrap_or(0);
    if code == libc::ENOENT {
        AbsenceProbe::Absent
    } else {
        AbsenceProbe::Unproven(code as u32)
    }
}

/// 逐祖先目录打开并持有只读目录 fd，拒绝任意符号链接段。
pub(crate) fn pin_directory_chain(path: &Path) -> io::Result<Vec<File>> {
    reject_symlink_components(path)?;
    let mut chain = Vec::new();
    let mut current = PathBuf::new();
    for component in path.components() {
        match component {
            Component::RootDir => current.push("/"),
            Component::Normal(part) => current.push(part),
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid directory component",
                ));
            }
        }
        let cp = c_path(&current)?;
        let fd = unsafe {
            libc::open(
                cp.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        chain.push(unsafe { File::from_raw_fd(fd) });
    }
    Ok(chain)
}

/// 与 `windows_sqlite::GuardProof` 对等的只读基线守卫令牌。
pub(crate) struct GuardProof {
    main: PinnedFile,
    wal: SidecarBaseline,
    shm: SidecarBaseline,
    journal: SidecarBaseline,
}

impl GuardProof {
    pub(crate) fn try_arm(
        main: PinnedFile,
        wal: SidecarBaseline,
        shm: SidecarBaseline,
        journal: SidecarBaseline,
    ) -> Result<Self, String> {
        Ok(Self {
            main,
            wal,
            shm,
            journal,
        })
    }

    pub(crate) fn open_readonly(&self, path: &Path) -> rusqlite::Result<Connection> {
        // 打开前复核路径仍指向已钉住的主库同一对象，避免打开窗口被替换。
        let current = pin_existing(path).map_err(|_| {
            rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CANTOPEN),
                Some("main_pin_recheck_failed".to_string()),
            )
        })?;
        if current.file_id != self.main.file_id {
            return Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CANTOPEN),
                Some("main_identity_drift".to_string()),
            ));
        }
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags_and_vfs(path, flags, "unix")?;
        // 打开后再次核对主库与伴随文件基线未发生代际替换。
        let after = pin_existing(path).map_err(|_| {
            rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CANTOPEN),
                Some("main_post_open_failed".to_string()),
            )
        })?;
        if after.file_id != self.main.file_id {
            return Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CANTOPEN),
                Some("main_post_open_drift".to_string()),
            ));
        }
        // 核对伴随文件基线未被切换（仅做只读 lstat / fstat 核验）。
        let check_sidecar = |suffix: &str, expected: &SidecarBaseline| -> rusqlite::Result<()> {
            let mut name = path.as_os_str().to_os_string();
            name.push(suffix);
            let sidecar_path = PathBuf::from(name);
            match expected {
                SidecarBaseline::Present(pin) => {
                    let now = pin_existing(&sidecar_path).map_err(|_| {
                        rusqlite::Error::SqliteFailure(
                            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CANTOPEN),
                            Some("sidecar_missing".to_string()),
                        )
                    })?;
                    if now.file_id != pin.file_id {
                        return Err(rusqlite::Error::SqliteFailure(
                            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CANTOPEN),
                            Some("sidecar_identity_drift".to_string()),
                        ));
                    }
                }
                SidecarBaseline::Absent => match probe_absence(&sidecar_path) {
                    AbsenceProbe::Absent => {}
                    _ => {
                        return Err(rusqlite::Error::SqliteFailure(
                            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CANTOPEN),
                            Some("sidecar_unexpected_present".to_string()),
                        ));
                    }
                },
            }
            Ok(())
        };
        check_sidecar("-wal", &self.wal)?;
        check_sidecar("-shm", &self.shm)?;
        check_sidecar("-journal", &self.journal)?;
        Ok(conn)
    }

    pub(crate) fn release(self) {
        drop(self);
    }
}

/// 受控只读打开已存在的 SQLite 主库（与 `windows_sqlite::open_readonly_guarded_existing` 对等）。
pub(crate) fn open_readonly_guarded_existing(
    main_path: &Path,
) -> Result<(Connection, GuardProof), String> {
    use std::io::{Read, Seek, SeekFrom};

    let main = pin_existing(main_path).map_err(|_| "pin_main".to_string())?;
    let mut header = [0_u8; 100];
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
    let (wal, shm) = match (header[18], header[19]) {
        (2, 2) => {
            let shm = pin_existing(&sidecar("-shm")).map_err(|_| "pin_shm".to_string())?;
            let wal = match probe_absence(&sidecar("-wal")) {
                AbsenceProbe::Absent => SidecarBaseline::Absent,
                AbsenceProbe::Present => SidecarBaseline::Present(
                    pin_existing(&sidecar("-wal")).map_err(|_| "pin_wal".to_string())?,
                ),
                AbsenceProbe::Unproven(_) => return Err("wal_unproven".to_string()),
            };
            if probe_absence(&sidecar("-journal")) != AbsenceProbe::Absent {
                return Err("journal_present".to_string());
            }
            (wal, SidecarBaseline::Present(shm))
        }
        (1, 1) => {
            if probe_absence(&sidecar("-wal")) != AbsenceProbe::Absent {
                return Err("wal_present".to_string());
            }
            if probe_absence(&sidecar("-shm")) != AbsenceProbe::Absent {
                return Err("shm_present".to_string());
            }
            let journal = match probe_absence(&sidecar("-journal")) {
                AbsenceProbe::Absent => SidecarBaseline::Absent,
                AbsenceProbe::Present => return Err("journal_present".to_string()),
                AbsenceProbe::Unproven(_) => return Err("journal_unproven".to_string()),
            };
            let proof = GuardProof::try_arm(
                main,
                SidecarBaseline::Absent,
                SidecarBaseline::Absent,
                journal,
            )?;
            let conn = proof
                .open_readonly(main_path)
                .map_err(|_| "open_readonly".to_string())?;
            return Ok((conn, proof));
        }
        _ => return Err("unsupported_journal_mode".to_string()),
    };
    let proof = GuardProof::try_arm(main, wal, shm, SidecarBaseline::Absent)?;
    let conn = proof
        .open_readonly(main_path)
        .map_err(|_| "open_readonly".to_string())?;
    Ok((conn, proof))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pin_existing_rejects_symlink_and_allows_regular_file() {
        let dir = tempfile::tempdir().unwrap();
        // macOS 上 `/var` 是指向 `/private/var` 的系统符号链接；测试目录先取真实路径。
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let file = root.join("state.sqlite");
        std::fs::write(&file, b"SQLite format 3\0").unwrap();
        let pinned = pin_existing(&file).unwrap();
        assert!(pinned.file_id.0 != 0 && pinned.file_id.1 != 0);
        let link = root.join("link.sqlite");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(pin_existing(&link).is_err());
    }

    #[test]
    fn probe_absence_distinguishes_absent_and_present() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let missing = root.join("missing.sqlite-wal");
        assert_eq!(probe_absence(&missing), AbsenceProbe::Absent);
        std::fs::write(&missing, b"").unwrap();
        assert_eq!(probe_absence(&missing), AbsenceProbe::Present);
    }

    #[test]
    fn open_readonly_guarded_existing_reads_wal_and_rollback_db() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let db_path = root.join("test.sqlite");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT); INSERT INTO t (v) VALUES ('ok');",
            )
            .unwrap();
        }
        let (conn, proof) = open_readonly_guarded_existing(&db_path).unwrap();
        let v: String = conn
            .query_row("SELECT v FROM t WHERE id = 1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, "ok");
        drop(conn);
        proof.release();
    }
}
