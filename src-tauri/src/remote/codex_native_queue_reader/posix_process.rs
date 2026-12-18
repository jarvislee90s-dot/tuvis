//! macOS / POSIX 进程宿主原语：稳固定位、私有管道、进程组隔离与监督。
//!
//! 只做传输：创建/回收子进程、读取管道字节、观察退出。业务读取全部在读者
//! 子进程内完成。本文件不写日志、不接触 Tuvis 数据库或监听。
//!
//! 与 `windows_process.rs` 对等提供 6 组原语：
//! 1. `StartupScope`（macOS 路径归一保留大小写与 `/`）；
//! 2. `PinnedExecutable` / `pin_executable`（`O_RDONLY | O_NOFOLLOW` + `fstat` + `F_GETPATH`）；
//! 3. `ProcessGuard`（`pre_exec` 调 `setpgid(0, 0)`，父端持 `pgid`，超时/Drop `kill(-pgid, SIGKILL)` + `waitpid`）；
//! 4. `spawn_reader_in_job`（私有 `pipe()` + 父端 `FD_CLOEXEC` + 子端 `dup2` 0/1/2 + `env_clear()` 白名单 + `proc_pidpath` 校验）；
//! 5. `ReaderProcess`（`response_fd`/`stderr_fd`、非阻塞 `waitpid(WNOHANG)`、`exit_code`、`terminate`、`close`）；
//! 6. 管道 I/O（`poll(POLLIN)` + `ioctl(FIONREAD)` + `EINTR`-safe `read`/`write`）。

use std::ffi::{CStr, CString, OsStr};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex};

use super::protocol::{
    is_lower_uuid, validate_posix_directory_path, ReaderError, ReaderErrorCode, ReaderStage,
    Roots, RESERVED_ARG,
};

const WAIT_SLICE_MS: u32 = 15;
const PROC_PIDPATHINFO_MAXSIZE: usize = 4096;

/// 父端注入的启动范围：唯一批准线程 A（36 字节小写 UUID）。
pub(crate) const APPROVED_THREAD_ENV: &str = "TUVIS_NQ_READER_V1_APPROVED_THREAD";
/// 父端注入的启动范围：隔离资料根（**原始**路径文本）。
pub(crate) const APPROVED_DATA_ROOT_ENV: &str = "TUVIS_NQ_READER_V1_APPROVED_DATA_ROOT";
/// 父端注入的启动范围：**原始**默认 `.codex` 根路径文本。
pub(crate) const APPROVED_CODEX_HOME_ENV: &str = "TUVIS_NQ_READER_V1_APPROVED_CODEX_HOME";

/// 平台原始句柄别名（macOS 为 `RawFd`）。
pub(crate) type NativeHandle = RawFd;

// ============================================================
// 1. StartupScope
// ============================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StartupScope {
    pub thread_id: String,
    pub data_root: String,
    pub codex_home: String,
}

impl StartupScope {
    pub fn new(thread_id: &str, data_root: &str, codex_home: &str) -> Option<Self> {
        if !is_lower_uuid(thread_id) {
            return None;
        }
        if !validate_posix_directory_path(data_root) || !validate_posix_directory_path(codex_home) {
            return None;
        }
        Some(Self {
            thread_id: thread_id.to_string(),
            data_root: data_root.to_string(),
            codex_home: codex_home.to_string(),
        })
    }

    fn env_entries(&self) -> Vec<(String, String)> {
        vec![
            (APPROVED_THREAD_ENV.to_string(), self.thread_id.clone()),
            (APPROVED_DATA_ROOT_ENV.to_string(), self.data_root.clone()),
            (
                APPROVED_CODEX_HOME_ENV.to_string(),
                self.codex_home.clone(),
            ),
        ]
    }
}

/// macOS 路径归一：保留大小写与 `/` 分隔符，只去尾 `/`（根目录 `/` 保留）。
pub(crate) fn normalize_scope_path_text(value: &str) -> String {
    let mut text = value.trim().to_string();
    while text.len() > 1 && text.ends_with('/') {
        text.pop();
    }
    text
}

/// 读者侧在首个文件打开前核对请求的 A/roots 与父端注入的启动范围一致。
pub(crate) fn check_startup_scope(
    scope: &StartupScope,
    request_thread_id: &str,
    request_roots: &Roots,
) -> Result<(), ReaderError> {
    if request_thread_id != scope.thread_id {
        return Err(ReaderError::new(
            ReaderErrorCode::InvalidThread,
            ReaderStage::Request,
        ));
    }
    let roots_match = |requested: &str, approved: &str| -> bool {
        requested == approved
            && normalize_scope_path_text(requested) == normalize_scope_path_text(approved)
    };
    if !roots_match(&request_roots.data_root, &scope.data_root)
        || !roots_match(&request_roots.codex_home, &scope.codex_home)
    {
        return Err(ReaderError::new(
            ReaderErrorCode::InvalidRoots,
            ReaderStage::Roots,
        ));
    }
    Ok(())
}

/// 失败类别（与 `windows_process::SpawnFailure` 对齐）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SpawnFailure {
    Executable,
    ExecutableIdentityDrift,
    Pipe,
    AttributeList,
    Environment,
    CreateProcess,
    JobCreate,
    JobAssign,
    ImageIdentity,
    WriteRequest,
    Resume,
}

// ============================================================
// 2. PinnedExecutable / pin_executable
// ============================================================

pub(crate) struct PinnedExecutable {
    pub(crate) path: PathBuf,
    pub(crate) identity: (u32, u64),
    #[allow(dead_code)]
    file: std::fs::File,
}

impl PinnedExecutable {
    #[allow(dead_code)]
    pub(crate) fn file_id(&self) -> (u32, u64) {
        self.identity
    }
}

/// 通过 `open(O_RDONLY | O_NOFOLLOW)` + `fstat(st_dev, st_ino)` + `fcntl(F_GETPATH)`
/// 固定并校验可执行文件，拒绝符号链接与目录。
pub(crate) fn pin_executable(path: &Path) -> Result<PinnedExecutable, SpawnFailure> {
    let c_path = CString::new(path.as_os_str().as_bytes()).map_err(|_| SpawnFailure::Executable)?;
    let fd = unsafe { libc::open(c_path.as_ptr(), libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(SpawnFailure::Executable);
    }
    let file = unsafe { std::fs::File::from_raw_fd(fd) };

    let mut stat = unsafe { std::mem::zeroed::<libc::stat>() };
    if unsafe { libc::fstat(file.as_raw_fd(), &mut stat) } != 0 {
        return Err(SpawnFailure::Executable);
    }
    if (stat.st_mode & libc::S_IFMT) != libc::S_IFREG {
        return Err(SpawnFailure::ExecutableIdentityDrift);
    }
    let identity = (stat.st_dev as u32, stat.st_ino as u64);
    if identity.0 == 0 || identity.1 == 0 {
        return Err(SpawnFailure::Executable);
    }
    let final_path = get_path_for_fd(file.as_raw_fd())?;
    let expected = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if normalize_scope_path_text(&final_path.to_string_lossy())
        != normalize_scope_path_text(&expected.to_string_lossy())
    {
        return Err(SpawnFailure::ExecutableIdentityDrift);
    }
    Ok(PinnedExecutable {
        path: final_path,
        identity,
        file,
    })
}

fn get_path_for_fd(fd: RawFd) -> Result<PathBuf, SpawnFailure> {
    let mut buf = vec![0_u8; libc::PATH_MAX as usize];
    let rc = unsafe { libc::fcntl(fd, libc::F_GETPATH, buf.as_mut_ptr()) };
    if rc != 0 {
        return Err(SpawnFailure::Executable);
    }
    let c_str = unsafe { CStr::from_ptr(buf.as_ptr().cast()) };
    Ok(PathBuf::from(OsStr::from_bytes(c_str.to_bytes())))
}

// ============================================================
// 3. ProcessGuard（对等 Job Object）
// ============================================================

/// 进程组守卫：与 `windows_process::OwnedHandle`（Job 语义）对等。
///
/// 子进程在 `pre_exec` 调 `setpgid(0, 0)` 成为新进程组组长，`pgid == pid`。
/// `terminate_job` / `Drop` 发 `kill(-pgid, SIGKILL)` 并做非阻塞回收尝试。
pub(crate) struct ProcessGuard {
    pgid: AtomicI32,
}

pub(crate) type OwnedHandle = ProcessGuard;

impl ProcessGuard {
    pub(crate) fn new() -> Self {
        Self {
            pgid: AtomicI32::new(0),
        }
    }

    pub(crate) fn set_pgid(&self, pid: libc::pid_t) {
        self.pgid.store(pid, Ordering::SeqCst);
    }

    pub(crate) fn clear(&self) {
        self.pgid.store(0, Ordering::SeqCst);
    }

    pub(crate) fn terminate(&self) {
        let pgid = self.pgid.load(Ordering::SeqCst);
        if pgid > 0 {
            unsafe {
                let _ = libc::kill(-pgid, libc::SIGKILL);
            }
        }
    }
}

impl Drop for ProcessGuard {
    fn drop(&mut self) {
        let pgid = self.pgid.load(Ordering::SeqCst);
        if pgid > 0 {
            unsafe {
                let _ = libc::kill(-pgid, libc::SIGKILL);
                let mut status = 0_i32;
                let _ = libc::waitpid(pgid, &mut status, libc::WNOHANG);
            }
        }
    }
}

pub(crate) fn create_job() -> Result<OwnedHandle, SpawnFailure> {
    Ok(ProcessGuard::new())
}

pub(crate) fn terminate_job(job: &OwnedHandle) {
    job.terminate();
}

// ============================================================
// 4. 私有管道与子进程启动
// ============================================================

#[derive(Debug, Clone, Copy)]
pub(crate) struct TestPipeSetup {
    pub(crate) ready_resume: bool,
    pub(crate) forbid_handle: Option<u64>,
}

fn make_pipe_cloexec() -> Result<(OwnedFd, OwnedFd), SpawnFailure> {
    let mut fds = [0_i32; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(SpawnFailure::Pipe);
    }
    for fd in fds {
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } != 0 {
            unsafe {
                libc::close(fds[0]);
                libc::close(fds[1]);
            }
            return Err(SpawnFailure::Pipe);
        }
    }
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

fn verify_child_image(pid: libc::pid_t, expected: &PinnedExecutable) -> Result<(), SpawnFailure> {
    extern "C" {
        fn proc_pidpath(pid: libc::c_int, buffer: *mut libc::c_void, buffersize: u32)
            -> libc::c_int;
    }
    let mut buf = vec![0_u8; PROC_PIDPATHINFO_MAXSIZE];
    let n = unsafe { proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if n <= 0 {
        return Err(SpawnFailure::ImageIdentity);
    }
    let slice = &buf[..n as usize];
    let actual_path = Path::new(OsStr::from_bytes(slice));
    let actual_pinned = pin_executable(actual_path).map_err(|_| SpawnFailure::ImageIdentity)?;
    if actual_pinned.identity != expected.identity {
        return Err(SpawnFailure::ImageIdentity);
    }
    Ok(())
}

/// 创建并启动读者子进程；返回时请求帧已写入且请求写端已关闭（让子进程读到 EOF）。
pub(crate) fn spawn_reader_in_job(
    executable: &PinnedExecutable,
    job: Arc<OwnedHandle>,
    scope: &str,
    startup: Option<&StartupScope>,
    request_frame: &[u8],
    pipe_setup: Option<TestPipeSetup>,
) -> Result<ReaderProcess, SpawnFailure> {
    let (req_read, req_write) = make_pipe_cloexec()?;
    let (resp_read, resp_write) = make_pipe_cloexec()?;
    let (err_read, err_write) = make_pipe_cloexec()?;

    let (ready_pair, resume_pair) = if pipe_setup.is_some_and(|setup| setup.ready_resume) {
        (Some(make_pipe_cloexec()?), Some(make_pipe_cloexec()?))
    } else {
        (None, None)
    };

    let req_read_fd = req_read.as_raw_fd();
    let resp_write_fd = resp_write.as_raw_fd();
    let err_write_fd = err_write.as_raw_fd();

    let mut cmd = Command::new(&executable.path);
    cmd.arg(RESERVED_ARG)
        .env_clear()
        .env(super::protocol::SCOPE_ENV, scope)
        .stdin(Stdio::from(req_read))
        .stdout(Stdio::from(resp_write))
        .stderr(Stdio::from(err_write));

    if let Some(startup) = startup {
        for (k, v) in startup.env_entries() {
            cmd.env(k, v);
        }
    }

    if let Some(setup) = pipe_setup {
        if let Some(fd) = setup.forbid_handle {
            cmd.env("TUVIS_NQ_READER_V1_FORBID_HANDLE", fd.to_string());
        }
    }

    let mut ready_write_for_child: Option<RawFd> = None;
    let mut resume_read_for_child: Option<RawFd> = None;
    if let (Some((_, ready_w)), Some((resume_r, _))) = (&ready_pair, &resume_pair) {
        ready_write_for_child = Some(ready_w.as_raw_fd());
        resume_read_for_child = Some(resume_r.as_raw_fd());
        // 测试构建用环境变量告知子进程继承的 fd 号（实际 dup 到固定 fd）
        cmd.env("TUVIS_NQ_READER_V1_READY_FD", ready_w.as_raw_fd().to_string());
        cmd.env("TUVIS_NQ_READER_V1_RESUME_FD", resume_r.as_raw_fd().to_string());
    }

    unsafe {
        cmd.pre_exec(move || {
            // 新进程组，便于父端 kill(-pgid, SIGKILL) 整组回收。
            if libc::setpgid(0, 0) != 0 {
                return Err(io::Error::last_os_error());
            }
            // 清除测试管道写/读端的 FD_CLOEXEC（若启用），使子进程可继承。
            if let Some(fd) = ready_write_for_child {
                let flags = libc::fcntl(fd, libc::F_GETFD);
                if flags >= 0 {
                    let _ = libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC);
                }
            }
            if let Some(fd) = resume_read_for_child {
                let flags = libc::fcntl(fd, libc::F_GETFD);
                if flags >= 0 {
                    let _ = libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC);
                }
            }
            // 保证 std fd 上没有 FD_CLOEXEC
            for fd in [req_read_fd, resp_write_fd, err_write_fd] {
                let flags = libc::fcntl(fd, libc::F_GETFD);
                if flags >= 0 && (flags & libc::FD_CLOEXEC) != 0 {
                    let _ = libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC);
                }
            }
            Ok(())
        });
    }

    let child = cmd.spawn().map_err(|_| SpawnFailure::CreateProcess)?;
    let pid = child.id() as libc::pid_t;
    job.set_pgid(pid);

    // 子端写入句柄已在 spawn 时转移/复制，父端立即关闭测试管道对端。
    let (ready_read, resume_write) = match (ready_pair, resume_pair) {
        (Some((r_read, r_write)), Some((res_read, res_write))) => {
            drop(r_write);
            drop(res_read);
            (Some(r_read), Some(res_write))
        }
        _ => (None, None),
    };

    // 校验子进程实际映像身份。
    if let Err(err) = verify_child_image(pid, executable) {
        job.terminate();
        let mut status = 0_i32;
        unsafe {
            let _ = libc::waitpid(pid, &mut status, 0);
        }
        job.clear();
        return Err(err);
    }

    // 写完整请求帧并关闭写端，使子进程随后能立即读到 EOF。
    if write_all_fd(req_write.as_raw_fd(), request_frame).is_err() {
        job.terminate();
        let mut status = 0_i32;
        unsafe {
            let _ = libc::waitpid(pid, &mut status, 0);
        }
        job.clear();
        return Err(SpawnFailure::WriteRequest);
    }
    drop(req_write);

    Ok(ReaderProcess {
        pid,
        job,
        response: resp_read,
        stderr: err_read,
        ready: ready_read,
        resume: resume_write,
        exit_status: Mutex::new(None),
    })
}

// ============================================================
// 5. ReaderProcess
// ============================================================

pub(crate) struct ReaderProcess {
    pid: libc::pid_t,
    job: Arc<OwnedHandle>,
    response: OwnedFd,
    stderr: OwnedFd,
    #[allow(dead_code)]
    ready: Option<OwnedFd>,
    #[allow(dead_code)]
    resume: Option<OwnedFd>,
    exit_status: Mutex<Option<i32>>,
}

impl ReaderProcess {
    pub(crate) fn response_handle(&self) -> RawFd {
        self.response.as_raw_fd()
    }

    pub(crate) fn stderr_handle(&self) -> RawFd {
        self.stderr.as_raw_fd()
    }

    #[allow(dead_code)]
    pub(crate) fn ready_handle(&self) -> Option<RawFd> {
        self.ready.as_ref().map(AsRawFd::as_raw_fd)
    }

    #[allow(dead_code)]
    pub(crate) fn resume_handle(&self) -> Option<RawFd> {
        self.resume.as_ref().map(AsRawFd::as_raw_fd)
    }

    /// 非阻塞/有界等待子进程退出。
    pub(crate) fn wait(&self, milliseconds: u32) -> io::Result<bool> {
        if self.exit_status.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
            return Ok(true);
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(u64::from(milliseconds));
        loop {
            let mut status = 0_i32;
            let rc = unsafe { libc::waitpid(self.pid, &mut status, libc::WNOHANG) };
            if rc == self.pid {
                *self.exit_status.lock().unwrap_or_else(|e| e.into_inner()) = Some(status);
                self.job.clear();
                return Ok(true);
            }
            if rc < 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return Err(err);
            }
            if std::time::Instant::now() >= deadline {
                return Ok(false);
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    pub(crate) fn exit_code(&self) -> io::Result<u32> {
        let guard = self.exit_status.lock().unwrap_or_else(|e| e.into_inner());
        let Some(status) = *guard else {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "reader process has not exited yet",
            ));
        };
        if libc::WIFEXITED(status) {
            Ok(libc::WEXITSTATUS(status) as u32)
        } else if libc::WIFSIGNALED(status) {
            Ok(128 + libc::WTERMSIG(status) as u32)
        } else {
            Ok(1)
        }
    }

    pub(crate) fn terminate(&self) {
        self.job.terminate();
    }

    pub(crate) fn close(self) {
        drop(self);
    }
}

impl Drop for ReaderProcess {
    fn drop(&mut self) {
        let exited = self.exit_status.lock().unwrap_or_else(|e| e.into_inner()).is_some();
        if !exited {
            self.job.terminate();
            let mut status = 0_i32;
            loop {
                let rc = unsafe { libc::waitpid(self.pid, &mut status, 0) };
                if rc == self.pid || rc < 0 {
                    break;
                }
            }
            self.job.clear();
        }
    }
}

// ============================================================
// 6. 管道 I/O（poll(POLLIN) + ioctl(FIONREAD) + EINTR-safe read/write）
// ============================================================

pub(crate) fn write_all_fd(fd: RawFd, bytes: &[u8]) -> io::Result<()> {
    let mut offset = 0_usize;
    while offset < bytes.len() {
        let n = unsafe {
            libc::write(
                fd,
                bytes[offset..].as_ptr().cast(),
                bytes.len() - offset,
            )
        };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(err);
        }
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "reader request pipe closed",
            ));
        }
        offset += n as usize;
    }
    Ok(())
}

pub(crate) fn available_bytes(fd: RawFd) -> io::Result<u32> {
    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    let rc = unsafe { libc::poll(&mut pfd, 1, 0) };
    if rc < 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EINTR) {
            return Ok(0);
        }
        return Err(err);
    }
    if rc == 0 || (pfd.revents & libc::POLLIN) == 0 {
        return Ok(0);
    }
    let mut available: libc::c_int = 0;
    if unsafe { libc::ioctl(fd, libc::FIONREAD, &mut available) } != 0 {
        return Ok(0);
    }
    Ok(available.max(0) as u32)
}

pub(crate) fn read_available(fd: RawFd, max: usize) -> io::Result<Vec<u8>> {
    if max == 0 {
        return Ok(Vec::new());
    }
    let available = available_bytes(fd)? as usize;
    if available == 0 {
        return Ok(Vec::new());
    }
    let to_read = available.min(max);
    let mut buf = vec![0_u8; to_read];
    loop {
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), to_read) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(err);
        }
        buf.truncate(n as usize);
        return Ok(buf);
    }
}

pub(crate) struct PipeDrain {
    pub(crate) bytes: Vec<u8>,
    pub(crate) total_bytes: u64,
    pub(crate) eof: bool,
}

pub(crate) fn read_to_eof(fd: RawFd, max: usize) -> io::Result<PipeDrain> {
    let mut collected = Vec::new();
    let mut total = 0_u64;
    let mut buffer = vec![0_u8; 64 * 1024];
    loop {
        let n = unsafe { libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len()) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(err);
        }
        if n == 0 {
            return Ok(PipeDrain {
                bytes: collected,
                total_bytes: total,
                eof: true,
            });
        }
        let got = n as usize;
        total += got as u64;
        let remaining = max.saturating_sub(collected.len());
        if remaining > 0 {
            let take = got.min(remaining);
            collected.extend_from_slice(&buffer[..take]);
        }
    }
}

#[cfg(feature = "native-queue-reader-tests")]
pub(crate) fn write_all_handle(fd: RawFd, bytes: &[u8]) -> io::Result<()> {
    write_all_fd(fd, bytes)
}

pub(crate) fn wait_slice_millis() -> u32 {
    WAIT_SLICE_MS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_scope_validates_and_preserves_case() {
        let id = "01234567-89ab-cdef-0123-456789abcdef";
        let scope = StartupScope::new(id, "/Users/Alice/Data", "/Users/Alice/.codex/").unwrap();
        assert_eq!(normalize_scope_path_text("/Users/Alice/.codex/"), "/Users/Alice/.codex");
        assert_eq!(normalize_scope_path_text("/"), "/");
        assert_ne!(
            normalize_scope_path_text("/Users/Alice/.codex"),
            normalize_scope_path_text("/Users/alice/.codex")
        );
        assert!(StartupScope::new(id, "relative", "/Users/Alice/.codex").is_none());
        let roots = Roots {
            data_root: "/Users/Alice/Data".to_string(),
            codex_home: "/Users/Alice/.codex/".to_string(),
        };
        assert!(check_startup_scope(&scope, id, &roots).is_ok());
    }

    #[test]
    fn pin_executable_rejects_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        std::fs::write(&real, b"#!/bin/sh\n").unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(pin_executable(&real).is_ok());
        assert!(pin_executable(&link).is_err());
    }
}
