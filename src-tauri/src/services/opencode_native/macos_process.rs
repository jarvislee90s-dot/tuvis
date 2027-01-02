//! macOS 进程物理身份原语：微秒级创建时间、可执行镜像 SHA-256 与 `KERN_PROCARGS2` 参数读取。
//!
//! 仅封装操作系统事实采集，不含业务状态机；任何读取失败、权限拒绝、截断或畸形数据
//! 一律 fail-closed 返回明确错误态，绝不猜测为 `managed`。

#![cfg(target_os = "macos")]

use std::ffi::{CStr, OsStr};
use std::fs::File;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use super::platform_target::TerminalPresence;

/// 与 `macos_libproc.c` 约定的状态码。
pub(super) const TUVIS_STATUS_OK: i32 = 0;
pub(super) const TUVIS_STATUS_NO_SUCH_PROC: i32 = 1;
pub(super) const TUVIS_STATUS_PERMISSION: i32 = 2;
pub(super) const TUVIS_STATUS_TRUNCATED: i32 = 3;
#[allow(dead_code)]
pub(super) const TUVIS_STATUS_READ_FAILURE: i32 = 4;
#[allow(dead_code)]
pub(super) const TUVIS_STATUS_INVALID_ARG: i32 = 5;

/// `PROC_PIDPATHINFO_MAXSIZE`（4 * MAXPATHLEN）。
const EXEC_PATH_BUF_LEN: usize = 4096;
/// `KERN_PROCARGS2` 初始缓冲、上限与重试次数（每次翻倍，12 次可触达 `ARGV_MAX_CAP`）。
const ARGV_INITIAL_CAP: usize = 64 * 1024;
const ARGV_MAX_CAP: usize = 4 * 1024 * 1024;
const ARGV_RETRY_LIMIT: usize = 12;
/// 防止畸形 `argc` 导致异常循环或内存放大。
const MAX_ARGC: usize = 65_536;
/// 计算镜像 SHA-256 时的流式分块大小。
const HASH_CHUNK_BYTES: usize = 64 * 1024;

extern "C" {
    fn tuvis_proc_terminal_facts(pid: u32, facts: *mut TerminalFacts) -> i32;
    fn tuvis_proc_creation_us(pid: u32, out_creation_us: *mut u64) -> i32;
    fn tuvis_proc_executable_path(pid: u32, buf: *mut libc::c_char, buf_len: u32) -> i32;
    fn tuvis_proc_argv_raw(pid: u32, buf: *mut u8, cap: u32, out_len: *mut u32) -> i32;
}

/// 同源同精度（微秒级 `PROC_PIDTBSDINFO`）三态进程存活与代际事实。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProcessFactPrecision {
    /// 进程存活（非 `SZOMB`），载荷为微秒级启动时间戳。
    Alive(u64),
    /// 确证进程不存在或已为僵尸态（`SZOMB`）。
    NoSuchProcess,
    /// 权限拒绝、异常截断或其他读取失败；调用方必须保守保留或拒写。
    ReadFailure,
}

/// 细分 `PROC_PIDTBSDINFO` 读取结果，供 TCP 扫描区分跨 UID 权限拒绝与异常读失败。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProcessCreationStatus {
    Alive(u64),
    NoSuchProcess,
    PermissionDenied,
    ReadFailure,
}

/// 读取进程命令行参数的错误分类。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ArgvReadError {
    NoSuchProcess,
    PermissionDenied,
    Malformed,
    Unavailable,
}

/// 读取指定进程的微秒级创建代际（四态，显式区分 `EPERM`/`EACCES`）。
pub(crate) fn process_creation_status(pid: u32) -> ProcessCreationStatus {
    let mut creation_us: u64 = 0;
    // SAFETY: `creation_us` 为有效的可写标量地址，C 函数不保留指针。
    let status = unsafe { tuvis_proc_creation_us(pid, &mut creation_us) };
    match status {
        TUVIS_STATUS_OK if creation_us != 0 => ProcessCreationStatus::Alive(creation_us),
        TUVIS_STATUS_NO_SUCH_PROC => ProcessCreationStatus::NoSuchProcess,
        TUVIS_STATUS_PERMISSION => ProcessCreationStatus::PermissionDenied,
        _ => ProcessCreationStatus::ReadFailure,
    }
}

/// 读取指定进程的微秒级创建代际（三态）。
pub(crate) fn process_creation_us(pid: u32) -> ProcessFactPrecision {
    match process_creation_status(pid) {
        ProcessCreationStatus::Alive(us) => ProcessFactPrecision::Alive(us),
        ProcessCreationStatus::NoSuchProcess => ProcessFactPrecision::NoSuchProcess,
        ProcessCreationStatus::PermissionDenied | ProcessCreationStatus::ReadFailure => {
            ProcessFactPrecision::ReadFailure
        }
    }
}

/// 仅当进程确证存活时返回微秒级创建时间。
#[cfg_attr(not(test), allow(dead_code))] // WP-2/WP-4 接入共享核心与观察器时消费
pub(crate) fn process_creation(pid: u32) -> Option<u64> {
    match process_creation_us(pid) {
        ProcessFactPrecision::Alive(us) => Some(us),
        ProcessFactPrecision::NoSuchProcess | ProcessFactPrecision::ReadFailure => None,
    }
}

/// 与 SDK 薄封装的 TuvisTerminalFacts 对齐。控制标志、设备号与标准 fd 独立取证。
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct TerminalFacts {
    creation_us: u64,
    parent_pid: u32,
    ctty: u8,
    controlt: u8,
    has_device: u8,
    matching_fds: u8,
    revoked_fds: u8,
    matching_master: u8,
}

fn classify_terminal(status: i32, facts: TerminalFacts, creation: u64) -> TerminalPresence {
    use TerminalPresence::*;
    match status {
        TUVIS_STATUS_NO_SUCH_PROC => Closed,
        TUVIS_STATUS_OK if facts.creation_us != creation => Closed,
        TUVIS_STATUS_OK => {
            // 不依赖前台进程组或祖父 PID。tmux / screen 分离客户端后仍可持有完整 PTY。
            if facts.parent_pid > 1
                && facts.ctty == 1
                && facts.controlt == 1
                && facts.has_device == 1
                && facts.matching_fds == 3
                && facts.matching_master == 1
            {
                Live
            } else if facts.parent_pid == 1
                && facts.ctty == 0
                && facts.has_device == 0
                && facts.revoked_fds == 3
            {
                // 普通 shell 退出且 PTY 被撤销时 CONTROLT 仍可能为真。
                Closed
            } else {
                Unknown
            }
        }
        _ => Unknown,
    }
}

pub(super) fn terminal_presence(pid: u32, creation: u64) -> TerminalPresence {
    let mut facts = TerminalFacts::default();
    // SAFETY: facts 是与 C 结构同布局的独占输出，指针仅在本次调用有效。
    let status = unsafe { tuvis_proc_terminal_facts(pid, &mut facts) };
    #[cfg(all(test, target_os = "macos"))]
    if status == TUVIS_STATUS_OK
        && facts.creation_us == creation
        && facts.ctty == 1
        && facts.has_device == 1
        && facts.matching_fds == 3
        && facts.matching_master == 0
    {
        crate::monitor::opencode_observation::scope_counts::MASTER_MISSING
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    classify_terminal(status, facts, creation)
}

/// 读取指定进程的真实可执行文件绝对路径。
pub(crate) fn process_executable_path(pid: u32) -> Option<PathBuf> {
    let mut buf = vec![0u8; EXEC_PATH_BUF_LEN];
    // SAFETY: `buf` 长度固定为 `EXEC_PATH_BUF_LEN`，C 函数保证成功时 NUL 结尾。
    let status = unsafe {
        tuvis_proc_executable_path(
            pid,
            buf.as_mut_ptr().cast::<libc::c_char>(),
            buf.len() as u32,
        )
    };
    if status != TUVIS_STATUS_OK {
        return None;
    }
    let cstr = CStr::from_bytes_until_nul(&buf).ok()?;
    let bytes = cstr.to_bytes();
    if bytes.is_empty() {
        return None;
    }
    let path = PathBuf::from(OsStr::from_bytes(bytes));
    path.is_absolute().then_some(path)
}

/// 流式计算普通文件的 SHA-256（小写 64 位十六进制）。
pub(crate) fn sha256_file_hex(path: &Path) -> Option<String> {
    use std::os::unix::fs::OpenOptionsExt;
    // 目录、管道等都不授信；若打开前被换成 FIFO，也不能挂住交付线程。
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    hash_open_file(path, &file, &file)
}

fn hash_open_file(path: &Path, file: &File, mut reader: impl Read) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let identity = |m: std::fs::Metadata| {
        m.is_file().then(|| {
            (
                m.dev(),
                m.ino(),
                m.len(),
                m.mtime(),
                m.mtime_nsec(),
                m.ctime(),
                m.ctime_nsec(),
            )
        })
    };
    let metadata = file.metadata().ok()?;
    let expected = metadata.len();
    let before = identity(metadata)?;
    if identity(path.metadata().ok()?)? != before {
        return None;
    }
    let mut hasher = ring::digest::Context::new(&ring::digest::SHA256);
    let mut chunk = [0u8; HASH_CHUNK_BYTES];
    let mut total = 0u64;
    loop {
        let n = reader.read(&mut chunk).ok()?;
        if n == 0 {
            break;
        }
        total = total.checked_add(n as u64)?;
        if total > expected {
            return None;
        }
        hasher.update(&chunk[..n]);
    }
    if total != expected
        || identity(file.metadata().ok()?)? != before
        || identity(path.metadata().ok()?)? != before
    {
        return None;
    }
    let digest = hasher.finish();
    let mut hex = String::with_capacity(digest.as_ref().len() * 2);
    for byte in digest.as_ref() {
        use std::fmt::Write as _;
        write!(&mut hex, "{byte:02x}").ok()?;
    }
    Some(hex)
}

/// 读取指定进程的真实可执行文件路径并计算小写 64 位 SHA-256。
#[cfg_attr(not(test), allow(dead_code))] // WP-2/WP-4 接入物理归属核验时消费
pub(crate) fn process_executable_sha256(pid: u32) -> Option<String> {
    let path = process_executable_path(pid)?;
    sha256_file_hex(&path)
}

/// 通过 `sysctl([CTL_KERN, KERN_PROCARGS2, pid])` 严格读取并解析进程 `argv`。
#[cfg_attr(not(test), allow(dead_code))] // WP-2/WP-6 接入启动形态互斥分流时消费
pub(crate) fn process_argv(pid: u32) -> Result<Vec<String>, ArgvReadError> {
    let mut cap = ARGV_INITIAL_CAP;
    // 先探测一次所需大小；若返回有效值且在上限内则直接分配足够容量。
    let mut probed_len: u32 = 0;
    // SAFETY: 空缓冲探测模式仅写出 `probed_len`。
    let probe_status =
        unsafe { tuvis_proc_argv_raw(pid, std::ptr::null_mut(), 0, &mut probed_len) };
    match probe_status {
        TUVIS_STATUS_OK if probed_len > 0 => {
            let needed = (probed_len as usize).saturating_add(4096);
            if needed > ARGV_MAX_CAP {
                return Err(ArgvReadError::Unavailable);
            }
            cap = needed.max(ARGV_INITIAL_CAP);
        }
        TUVIS_STATUS_NO_SUCH_PROC => return Err(ArgvReadError::NoSuchProcess),
        TUVIS_STATUS_PERMISSION => return Err(ArgvReadError::PermissionDenied),
        _ => {}
    }

    for _ in 0..ARGV_RETRY_LIMIT {
        if cap > ARGV_MAX_CAP {
            return Err(ArgvReadError::Unavailable);
        }
        let mut buf = vec![0u8; cap];
        let mut out_len: u32 = 0;
        // SAFETY: `buf` 具有 `cap` 字节可写容量，`out_len` 有效且不越界。
        let status =
            unsafe { tuvis_proc_argv_raw(pid, buf.as_mut_ptr(), cap as u32, &mut out_len) };
        match status {
            TUVIS_STATUS_OK => {
                let len = out_len as usize;
                if len > buf.len() {
                    return Err(ArgvReadError::Malformed);
                }
                return parse_kern_procargs2(&buf[..len]);
            }
            TUVIS_STATUS_TRUNCATED => {
                if cap >= ARGV_MAX_CAP {
                    return Err(ArgvReadError::Unavailable);
                }
                cap = cap.saturating_mul(2).min(ARGV_MAX_CAP);
            }
            TUVIS_STATUS_NO_SUCH_PROC => return Err(ArgvReadError::NoSuchProcess),
            TUVIS_STATUS_PERMISSION => return Err(ArgvReadError::PermissionDenied),
            _ => return Err(ArgvReadError::Unavailable),
        }
    }
    Err(ArgvReadError::Unavailable)
}

/// 解析 XNU `KERN_PROCARGS2` 原始字节：`i32 argc` -> `exec_path\0` -> NUL 填充 -> `argc` 个 NUL 结尾参数。
///
/// 严格忽略 `argv[argc - 1]` 之后的环境变量段；任何越界、缺项或非 UTF-8 均返回 `Err(Malformed)`。
pub(crate) fn parse_kern_procargs2(raw: &[u8]) -> Result<Vec<String>, ArgvReadError> {
    if raw.len() < 4 {
        return Err(ArgvReadError::Malformed);
    }
    let argc = i32::from_ne_bytes([raw[0], raw[1], raw[2], raw[3]]);
    if argc <= 0 {
        return Err(ArgvReadError::Malformed);
    }
    let argc = argc as usize;
    if argc > MAX_ARGC {
        return Err(ArgvReadError::Malformed);
    }

    let mut pos = 4;
    // 跳过 exec_path 及其终止 NUL；空 exec_path 视为畸形。
    let exec_nul = raw[pos..]
        .iter()
        .position(|&b| b == 0)
        .ok_or(ArgvReadError::Malformed)?;
    if exec_nul == 0 {
        return Err(ArgvReadError::Malformed);
    }
    pos += exec_nul + 1;

    // 跳过 exec_path 与 argv[0] 之间的对齐 NUL 填充。
    // 注：XNU 固有限制下，若 argv[0] == ""，在 argc == 1（无后续 env 段）时跳过填充后
    // 到达末尾返回 Malformed；在 argc >= 2 时会与对齐 NUL 不可区分（常规 opencode 不触发）。
    while pos < raw.len() && raw[pos] == 0 {
        pos += 1;
    }
    if pos >= raw.len() {
        return Err(ArgvReadError::Malformed);
    }

    let mut args = Vec::with_capacity(argc.min(64));
    for _ in 0..argc {
        if pos >= raw.len() {
            return Err(ArgvReadError::Malformed);
        }
        let rel_end = raw[pos..]
            .iter()
            .position(|&b| b == 0)
            .ok_or(ArgvReadError::Malformed)?;
        let arg =
            std::str::from_utf8(&raw[pos..pos + rel_end]).map_err(|_| ArgvReadError::Malformed)?;
        args.push(arg.to_owned());
        pos += rel_end + 1;
    }
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    /// PTY 会话首进程可以在 master 关闭后仍保留有效从端。父宿主中另一个
    /// PTY 的 master 不能为它代签，脱离前台但仍持有本窗 master 时则可确认。
    #[test]
    fn r3_terminal_presence_leader_requires_own_master_even_when_ctty_survives() {
        assert_master_lifecycle("leader");
    }

    #[test]
    fn r3_terminal_presence_shell_surviving_hup_cannot_authorize_child() {
        assert_master_lifecycle("surviving-shell");
    }

    #[test]
    fn r3_terminal_presence_unrelated_host_file_churn_preserves_master() {
        assert_master_lifecycle("file-churn");
    }

    // 在独立测试程序中只拒绝首进程的 BSDINFO，宿主、从端和 sysctl 都读真实 PTY。
    fn compile_permission_probe(dir: &std::path::Path) -> std::path::PathBuf {
        let source = dir.join("probe.c");
        let probe = dir.join("probe");
        std::fs::write(
            &source,
            r#"
#include <libproc.h>
#include <errno.h>
#include <unistd.h>
#include <stdlib.h>
static pid_t denied;
static int injected;
static int probe_info(int pid, int flavor, uint64_t arg, void *buf, int size) {
    if (pid == denied && flavor == PROC_PIDTBSDINFO) {
        injected++;
        errno = EPERM;
        return 0;
    }
    return proc_pidinfo(pid, flavor, arg, buf, size);
}
#define proc_pidinfo probe_info
#include "macos_libproc.c"
int main(int argc, char **argv) {
    if (argc != 3) return 2;
    pid_t pid = atoi(argv[1]);
    denied = getsid(pid);
    struct proc_bsdinfo child;
    uint64_t start;
    if (denied <= 1 || denied == pid ||
        read_bsdinfo(pid, &child, &start) != TUVIS_STATUS_OK) return 3;
    int found = session_holds_master(pid, start, child.e_tdev);
    return injected != 1 || found != atoi(argv[2]);
}
"#,
        )
        .unwrap();
        assert!(Command::new("cc")
            .arg("-I")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/src/services/opencode_native"
            ))
            .arg(source)
            .arg("-o")
            .arg(&probe)
            .status()
            .unwrap()
            .success());
        probe
    }

    fn assert_master_lifecycle(kind: &str) {
        use std::io::{BufRead, BufReader, Write};
        let temp = tempfile::tempdir().unwrap();
        let probe = (kind == "surviving-shell").then(|| compile_permission_probe(temp.path()));
        let mut host = Command::new("python3")
            .args([
                "-I",
                "-u",
                "-c",
                r#"
import os, pty, signal, sys
r, w = os.pipe()
gate, release = os.pipe()
pid, master = pty.fork()
if pid == 0:
    os.close(r)
    os.close(release)
    signal.signal(signal.SIGHUP, lambda *_: os.write(w, b'h'))
    signal.alarm(15)
    if sys.argv[1] == 'surviving-shell':
        sub = os.fork()
        if sub != 0:
            os.close(gate)
            os.waitpid(sub, 0)
            os._exit(0)
        signal.signal(signal.SIGHUP, signal.SIG_IGN)
        signal.alarm(15)
    os.write(w, (str(os.getpid()) + '\n').encode())
    os.read(gate, 1)
    os._exit(0)
os.close(w)
os.close(gate)
spare, slave = os.openpty()
stream = os.fdopen(r, 'rb')
print(stream.readline().decode().strip())
if sys.argv[1] == 'file-churn':
    import tempfile, threading
    stop = threading.Event()
    with tempfile.NamedTemporaryFile() as empty:
        def churn():
            count = 0
            while not stop.is_set():
                with open(empty.name, 'rb') as f:
                    assert f.read(1) == b''
                count += 1
                if count == 100:
                    print('active')
        sys.stdin.readline()
        worker = threading.Thread(target=churn, daemon=True)
        worker.start()
        sys.stdin.readline()
        stop.set()
        worker.join(2)
        assert not worker.is_alive()
    print('idle')
sys.stdin.readline()
os.close(master)
assert stream.read(1) == b'h'
print('hup')
sys.stdin.readline()
os.close(release)
assert os.waitpid(pid, 0)[1] == 0
"#,
            ])
            .arg(kind)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(host.stdout.take().unwrap()).lines();
        let pid = lines.next().unwrap().unwrap().parse().unwrap();
        let creation = process_creation(pid).unwrap();
        let check_permission = |expected: &str| {
            if let Some(path) = &probe {
                assert!(Command::new(path)
                    .arg(pid.to_string())
                    .arg(expected)
                    .status()
                    .unwrap()
                    .success());
            }
        };
        let attached = terminal_presence(pid, creation);
        check_permission("1");
        let mut missed = 0;
        if kind == "file-churn" {
            writeln!(host.stdin.as_mut().unwrap()).unwrap();
            assert_eq!(lines.next().unwrap().unwrap(), "active");
            missed = (0..6000)
                .filter(|_| terminal_presence(pid, creation) != TerminalPresence::Live)
                .count();
            writeln!(host.stdin.as_mut().unwrap()).unwrap();
            assert_eq!(lines.next().unwrap().unwrap(), "idle");
            assert_eq!(terminal_presence(pid, creation), TerminalPresence::Live);
        }
        writeln!(host.stdin.as_mut().unwrap()).unwrap();
        assert_eq!(lines.next().unwrap().unwrap(), "hup");
        let detached = terminal_presence(pid, creation);
        check_permission("0");
        drop(host.stdin.take());
        assert!(host.wait().unwrap().success());
        assert_eq!(attached, TerminalPresence::Live);
        assert_eq!(detached, TerminalPresence::Unknown);
        assert_eq!(missed, 0, "unrelated host file churn lost the PTY master");
    }

    #[test]
    fn r3_terminal_presence_host_pty_redirection_and_permission_matrix() {
        use TerminalPresence::*;
        let pty = TerminalFacts {
            creation_us: 123,
            parent_pid: 45,
            ctty: 1,
            controlt: 1,
            has_device: 1,
            matching_fds: 3,
            revoked_fds: 0,
            matching_master: 1,
        };
        let revoked = TerminalFacts {
            parent_pid: 1,
            ctty: 0,
            has_device: 0,
            matching_fds: 0,
            revoked_fds: 3,
            matching_master: 0,
            ..pty
        };
        let presence = |facts| classify_terminal(TUVIS_STATUS_OK, facts, 123);
        // 复用器隐藏于祖父进程或托管 pane，判定只用有效 PTY，不猜前台或宿主名。
        assert_eq!(presence(pty), Live);
        assert_eq!(
            presence(TerminalFacts {
                matching_master: 0,
                ..pty
            }),
            Unknown
        );
        // IDE 管道式控制台没有已核验 PTY，不能仅凭父进程活着判活或判死。
        assert_eq!(
            presence(TerminalFacts {
                parent_pid: 45,
                creation_us: 123,
                ..Default::default()
            }),
            Unknown
        );
        assert_eq!(presence(revoked), Closed);
        assert_eq!(
            presence(TerminalFacts {
                parent_pid: 1,
                ..pty
            }),
            Unknown
        );
        assert_eq!(
            presence(TerminalFacts {
                matching_fds: 2,
                ..pty
            }),
            Unknown
        );
        assert_eq!(
            presence(TerminalFacts {
                parent_pid: 45,
                ..revoked
            }),
            Unknown
        );
        assert_eq!(
            presence(TerminalFacts {
                revoked_fds: 0,
                ..revoked
            }),
            Unknown
        );
        assert_eq!(
            presence(TerminalFacts {
                creation_us: 124,
                ..pty
            }),
            Closed
        );
        assert_eq!(
            classify_terminal(TUVIS_STATUS_PERMISSION, revoked, 123),
            Unknown
        );
        assert_eq!(
            classify_terminal(TUVIS_STATUS_READ_FAILURE, pty, 123),
            Unknown
        );
        assert_eq!(
            classify_terminal(TUVIS_STATUS_NO_SUCH_PROC, pty, 123),
            Closed
        );
    }

    fn build_procargs2(argc: i32, exec_path: &[u8], pad: usize, entries: &[&[u8]]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&argc.to_ne_bytes());
        out.extend_from_slice(exec_path);
        out.push(0);
        out.extend(std::iter::repeat_n(0u8, pad));
        for entry in entries {
            out.extend_from_slice(entry);
            out.push(0);
        }
        out
    }

    #[test]
    fn macos_process_creation_us_is_stable_for_self() {
        let pid = std::process::id();
        let first = process_creation_us(pid);
        let second = process_creation_us(pid);
        match (first, second) {
            (ProcessFactPrecision::Alive(a), ProcessFactPrecision::Alive(b)) => {
                assert!(a > 0);
                assert_eq!(a, b);
                assert_eq!(process_creation(pid), Some(a));
            }
            other => panic!("当前进程应返回稳定的 Alive 微秒代际，实得: {other:?}"),
        }
    }

    #[test]
    fn macos_process_creation_us_rejects_pid_zero_and_missing_pid() {
        assert_eq!(process_creation_us(0), ProcessFactPrecision::NoSuchProcess);
        assert_eq!(process_creation(0), None);
        // 使用 u32::MAX / i32::MAX 验证不存在 PID 的分类。
        assert_eq!(
            process_creation_us(u32::MAX),
            ProcessFactPrecision::NoSuchProcess
        );
        assert_eq!(process_creation(u32::MAX), None);
        assert_eq!(
            process_creation_us(i32::MAX as u32),
            ProcessFactPrecision::NoSuchProcess
        );
        assert_eq!(process_creation(i32::MAX as u32), None);
    }

    #[test]
    fn macos_process_creation_us_treats_zombie_as_no_such_process() {
        let mut child = Command::new("/usr/bin/true")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn /usr/bin/true");
        let child_pid = child.id();

        // 等待子进程退出但先不调用 wait()，使其保持 SZOMB 僵尸态。
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        let mut observed_zombie = false;
        while std::time::Instant::now() < deadline {
            if process_creation_us(child_pid) == ProcessFactPrecision::NoSuchProcess {
                observed_zombie = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        // 先断言僵尸态被判为 NoSuchProcess，再回收子进程防止泄漏。
        let _ = child.wait();
        assert!(observed_zombie, "僵尸态子进程必须被视为 NoSuchProcess");
    }

    #[test]
    fn r3_image_digest_full_stream_matches_reference() {
        use sha2::{Digest, Sha256};
        let reference = |bytes: &[u8]| {
            Sha256::digest(bytes)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        };
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("image");
        assert!(sha256_file_hex(&path).is_none());
        assert!(sha256_file_hex(temp.path()).is_none());
        for len in [
            0,
            1,
            55,
            56,
            63,
            64,
            65,
            HASH_CHUNK_BYTES - 1,
            HASH_CHUNK_BYTES,
            HASH_CHUNK_BYTES + 1,
            3 * HASH_CHUNK_BYTES + 39,
        ] {
            let mut data = vec![0xa5u8; len];
            std::fs::write(&path, &data).unwrap();
            let first = sha256_file_hex(&path).unwrap();
            assert_eq!(first, reference(&data));
            if let Some(last) = data.last_mut() {
                *last ^= 1;
                std::fs::write(&path, &data).unwrap();
                let changed = sha256_file_hex(&path).unwrap();
                assert_ne!(changed, first);
                assert_eq!(changed, reference(&data));
            }
        }
    }

    #[test]
    fn r3_image_digest_rejects_short_read_and_io_error() {
        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("fixture"))
            }
        }
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("image");
        std::fs::write(&path, b"original").unwrap();
        let file = File::open(&path).unwrap();
        assert!(hash_open_file(&path, &file, Broken).is_none());
        assert!(
            hash_open_file(&path, &file, (&file).take(3)).is_none(),
            "short read accepted"
        );
    }

    #[test]
    fn r3_image_digest_rejects_replacement_and_same_size_change() {
        struct Changing<'a> {
            file: &'a File,
            change: Option<Box<dyn FnOnce() + 'a>>,
        }
        impl Read for Changing<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let n = self.file.read(buf)?;
                if let Some(change) = self.change.take() {
                    change();
                }
                Ok(n)
            }
        }
        for replace in [true, false] {
            let temp = tempfile::tempdir().unwrap();
            let path = temp.path().join("image");
            std::fs::write(&path, b"original").unwrap();
            let file = File::open(&path).unwrap();
            let change = || {
                if replace {
                    let other = temp.path().join("other");
                    std::fs::write(&other, b"original").unwrap();
                    std::fs::rename(other, &path).unwrap();
                } else {
                    std::thread::sleep(std::time::Duration::from_millis(3));
                    std::fs::write(&path, b"modified").unwrap();
                }
            };
            assert!(
                hash_open_file(
                    &path,
                    &file,
                    Changing {
                        file: &file,
                        change: Some(Box::new(change))
                    }
                )
                .is_none(),
                "changed image accepted"
            );
        }
    }

    #[test]
    fn macos_process_executable_sha256_is_64_lowercase_hex() {
        let hash = process_executable_sha256(std::process::id()).expect("当前测试进程 SHA-256");
        assert_eq!(hash.len(), 64);
        assert!(hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
        assert_eq!(
            process_executable_sha256(std::process::id()).as_deref(),
            Some(hash.as_str())
        );
        assert_eq!(process_executable_sha256(0), None);
    }

    #[test]
    fn macos_parse_kern_procargs2_managed_explicit_and_env_ignored() {
        let managed = build_procargs2(
            2,
            b"/opt/homebrew/bin/opencode",
            5,
            &[
                b"opencode",
                b"--model",
                b"IGNORED_ENV=--server=http://127.0.0.1:9999",
            ],
        );
        assert_eq!(
            parse_kern_procargs2(&managed),
            Ok(vec!["opencode".to_owned(), "--model".to_owned()])
        );

        let explicit = build_procargs2(
            3,
            b"/opt/homebrew/bin/opencode",
            3,
            &[
                b"opencode",
                b"--server",
                b"http://127.0.0.1:4096",
                b"PATH=/bin",
            ],
        );
        assert_eq!(
            parse_kern_procargs2(&explicit),
            Ok(vec![
                "opencode".to_owned(),
                "--server".to_owned(),
                "http://127.0.0.1:4096".to_owned()
            ])
        );

        let with_empty_middle = build_procargs2(
            4,
            b"/opt/homebrew/bin/opencode",
            2,
            &[b"opencode", b"", b"--server", b"http://127.0.0.1:4096"],
        );
        assert_eq!(
            parse_kern_procargs2(&with_empty_middle),
            Ok(vec![
                "opencode".to_owned(),
                String::new(),
                "--server".to_owned(),
                "http://127.0.0.1:4096".to_owned()
            ])
        );
    }

    #[test]
    fn macos_parse_kern_procargs2_rejects_malformed_inputs() {
        assert_eq!(parse_kern_procargs2(&[]), Err(ArgvReadError::Malformed));
        assert_eq!(
            parse_kern_procargs2(&[1, 2, 3]),
            Err(ArgvReadError::Malformed)
        );
        // argc == 0 或负数或超大
        assert_eq!(
            parse_kern_procargs2(&0i32.to_ne_bytes()),
            Err(ArgvReadError::Malformed)
        );
        assert_eq!(
            parse_kern_procargs2(&(-1i32).to_ne_bytes()),
            Err(ArgvReadError::Malformed)
        );
        assert_eq!(
            parse_kern_procargs2(&(MAX_ARGC as i32 + 1).to_ne_bytes()),
            Err(ArgvReadError::Malformed)
        );
        // exec_path 无 NUL 或为空
        let mut no_nul = 1i32.to_ne_bytes().to_vec();
        no_nul.extend_from_slice(b"/bin/opencode");
        assert_eq!(parse_kern_procargs2(&no_nul), Err(ArgvReadError::Malformed));
        let empty_exec = build_procargs2(1, b"", 0, &[b"opencode"]);
        assert_eq!(
            parse_kern_procargs2(&empty_exec),
            Err(ArgvReadError::Malformed)
        );
        // padding 后无参数
        let only_pad = build_procargs2(1, b"/bin/opencode", 4, &[]);
        assert_eq!(
            parse_kern_procargs2(&only_pad),
            Err(ArgvReadError::Malformed)
        );
        // 截断（缺参数）
        let truncated_count = build_procargs2(3, b"/bin/opencode", 1, &[b"opencode", b"--server"]);
        assert_eq!(
            parse_kern_procargs2(&truncated_count),
            Err(ArgvReadError::Malformed)
        );
        // 最后一个参数缺 NUL 结尾
        let mut unterminated = 1i32.to_ne_bytes().to_vec();
        unterminated.extend_from_slice(b"/bin/opencode\0\0opencode");
        assert_eq!(
            parse_kern_procargs2(&unterminated),
            Err(ArgvReadError::Malformed)
        );
        // 非法 UTF-8
        let invalid_utf8 = build_procargs2(1, b"/bin/opencode", 1, &[&[0xff, 0xfe]]);
        assert_eq!(
            parse_kern_procargs2(&invalid_utf8),
            Err(ArgvReadError::Malformed)
        );
    }

    #[test]
    fn macos_process_argv_matches_current_process() {
        let parsed = process_argv(std::process::id()).expect("读取自身 KERN_PROCARGS2");
        let expected: Vec<String> = std::env::args().collect();
        assert_eq!(parsed, expected);
        assert_eq!(process_argv(0), Err(ArgvReadError::NoSuchProcess));
    }
}
