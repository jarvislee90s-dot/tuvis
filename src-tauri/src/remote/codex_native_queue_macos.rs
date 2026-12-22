//! macOS 官方 Codex App 宿主探测与原生 CLI 执行器。
//!
//! 关键事实（真机取证，禁止违背）：
//! - 官方宿主可能位于 `/Applications/ChatGPT.app`（旧版 `/Applications/Codex.app`），
//!   **禁止硬编码** `.app` 路径名；权威身份 = `CFBundleIdentifier == "com.openai.codex"`
//!   + `TeamIdentifier == "2DC432GLL2"`（`OpenAI OpCo, LLC`）。
//! - 同包陷阱：`Contents/Resources/codex-cli/bin/codex` 是 328B POSIX shell 脚本，
//!   **显式拒绝**作为原生 spawn 目标；真正的原生 Mach-O 位于
//!   `Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex`。
//! - 零 shell、零 PATH：仅绝对路径 + argv 数组直接 `spawn`，新进程组 + 10s 硬截止回收。

#![allow(dead_code)]

use std::collections::HashMap;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::services::codex_desktop_ipc::transport::unix as ipc_unix;

/// macOS 官方宿主 TeamIdentifier（Apple Developer ID）。
pub const OFFICIAL_TEAM_IDENTIFIER: &str = "2DC432GLL2";
/// macOS 官方宿主签名组织。
pub const OFFICIAL_AUTHORITY_SUBSTR: &str =
    "Developer ID Application: OpenAI OpCo, LLC (2DC432GLL2)";
/// macOS 官方宿主 CFBundleIdentifier。
pub const OFFICIAL_BUNDLE_ID: &str = "com.openai.codex";
/// 原生 CLI `queue` 命令硬截止（10s）。
pub const MACOS_CLI_TIMEOUT_MS: u64 = 10_000;
/// `codesign` 只读探测硬截止（3s）。
const CODESIGN_TIMEOUT_MS: u64 = 3_000;

/// Mach-O 魔数（32/64 位及 Fat Universal 二进制）。
const MACHO_MAGICS: [[u8; 4]; 4] = [
    [0xCF, 0xFA, 0xED, 0xFE], // MH_MAGIC_64 (LE) = 0xFEEDFACF
    [0xFE, 0xED, 0xFA, 0xCF], // MH_CIGAM_64 (BE)
    [0xCA, 0xFE, 0xBA, 0xBE], // FAT_MAGIC (BE)   = 0xCAFEBABE
    [0xBE, 0xBA, 0xFE, 0xCA], // FAT_CIGAM (LE)   = 0xBEBAFECA
];

/// macOS 同包原生 CLI 的文件身份戳。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MacosCliStamp {
    pub dev: u64,
    pub ino: u64,
    pub size: u64,
    pub mtime_nsec: i64,
}

/// 已通过官方签名与 Mach-O 核验的同包 CLI。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VerifiedMacosCli {
    pub bundle: PathBuf,
    pub path: PathBuf,
    pub stamp: MacosCliStamp,
}

/// 子进程有界输出。
#[derive(Debug, Clone)]
pub(crate) struct BoundedProcessOutput {
    pub status_code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub timed_out: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MacosCliError {
    NotOfficialBundle,
    SignatureInvalid,
    CliMissingOrRejected,
    SymlinkEscape,
    IdentityDrift,
    SpawnFailed(String),
    TimedOut,
}

/// 检查文件头部 4 字节是否为 Mach-O（拒绝 shell 脚本 / 文本包装器）。
pub(crate) fn is_macho_file(path: &Path) -> bool {
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut magic = [0_u8; 4];
    if file.read_exact(&mut magic).is_err() {
        return false;
    }
    MACHO_MAGICS.iter().any(|m| m == &magic)
}

/// 逐段检查 `path` 相对 `bundle` 无符号链接逃逸，且位于同一 `.app` 包内。
fn verify_no_symlink_escape_within_bundle(bundle: &Path, path: &Path) -> Result<(), MacosCliError> {
    let rel = path
        .strip_prefix(bundle)
        .map_err(|_| MacosCliError::SymlinkEscape)?;
    let mut current = bundle.to_path_buf();
    for component in rel.components() {
        current.push(component);
        let meta = std::fs::symlink_metadata(&current).map_err(|_| MacosCliError::SymlinkEscape)?;
        if meta.file_type().is_symlink() {
            return Err(MacosCliError::SymlinkEscape);
        }
    }
    Ok(())
}

/// 捕获普通文件的 `(st_dev, st_ino, st_size, st_mtime_nsec)` 身份戳（禁符号链接）。
pub(crate) fn capture_cli_stamp(path: &Path) -> Result<MacosCliStamp, MacosCliError> {
    use std::ffi::CString;
    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| MacosCliError::CliMissingOrRejected)?;
    let fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(MacosCliError::SymlinkEscape);
    }
    let mut st = unsafe { std::mem::zeroed::<libc::stat>() };
    let rc = unsafe { libc::fstat(fd, &mut st) };
    unsafe { libc::close(fd) };
    if rc != 0 || (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
        return Err(MacosCliError::CliMissingOrRejected);
    }
    Ok(MacosCliStamp {
        dev: st.st_dev as u64,
        ino: st.st_ino as u64,
        size: st.st_size.max(0) as u64,
        mtime_nsec: (st.st_mtime as i64)
            .saturating_mul(1_000_000_000)
            .saturating_add(st.st_mtime_nsec as i64),
    })
}

/// 专用 macOS 原生 CLI 定位器：
/// - 优先级 1：`<bundle>/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex`（签名的 Mach-O）；
/// - 兜底（仅当优先级 1 缺失 且 目标具有 Mach-O 魔数）：`<bundle>/Contents/Resources/codex`；
/// - **显式拒绝** `<bundle>/Contents/Resources/codex-cli/bin/codex`（328B POSIX shell 脚本）。
pub(crate) fn macos_native_cli_in_bundle(bundle: &Path) -> Result<PathBuf, MacosCliError> {
    let primary = bundle
        .join("Contents")
        .join("Resources")
        .join("codex-cli")
        .join("CodexCLI.app")
        .join("Contents")
        .join("MacOS")
        .join("codex");
    if let Ok(meta) = std::fs::symlink_metadata(&primary) {
        if meta.file_type().is_symlink() {
            return Err(MacosCliError::SymlinkEscape);
        }
        verify_no_symlink_escape_within_bundle(bundle, &primary)?;
        if meta.is_file() && is_macho_file(&primary) {
            return Ok(primary);
        }
        return Err(MacosCliError::CliMissingOrRejected);
    }

    // 兜底：仅当 primary 不存在时考虑 Contents/Resources/codex，且必须是 Mach-O。
    let fallback = bundle.join("Contents").join("Resources").join("codex");
    if let Ok(meta) = std::fs::symlink_metadata(&fallback) {
        if meta.file_type().is_symlink() {
            return Err(MacosCliError::SymlinkEscape);
        }
        verify_no_symlink_escape_within_bundle(bundle, &fallback)?;
        if meta.is_file() && is_macho_file(&fallback) {
            return Ok(fallback);
        }
    }

    // 注意：Contents/Resources/codex-cli/bin/codex 是 POSIX shell 脚本，永远不接受。
    Err(MacosCliError::CliMissingOrRejected)
}

/// 缓存 codesign 核验结论，避免热路径反复 spawn `/usr/bin/codesign`。
fn codesign_cache() -> &'static Mutex<HashMap<(PathBuf, i64), bool>> {
    static CACHE: OnceLock<Mutex<HashMap<(PathBuf, i64), bool>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 只读调用 `/usr/bin/codesign -dv --verbose=2 <bundle>` 验证 `TeamIdentifier=2DC432GLL2`
/// 与 `Developer ID Application: OpenAI OpCo, LLC (2DC432GLL2)`。
pub(crate) fn verify_official_bundle_signature(bundle: &Path) -> Result<(), MacosCliError> {
    if !ipc_unix::is_official_codex_bundle(bundle) {
        return Err(MacosCliError::NotOfficialBundle);
    }
    let mtime_key = std::fs::metadata(bundle)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let cache_key = (bundle.to_path_buf(), mtime_key);
    if let Some(cached) = codesign_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&cache_key)
        .copied()
    {
        return if cached {
            Ok(())
        } else {
            Err(MacosCliError::SignatureInvalid)
        };
    }

    let args = [
        "-dv",
        "--verbose=2",
        bundle.to_str().ok_or(MacosCliError::NotOfficialBundle)?,
    ];
    let output = run_bounded_streams(
        Path::new("/usr/bin/codesign"),
        &args,
        Duration::from_millis(CODESIGN_TIMEOUT_MS),
        256 * 1024,
    )
    .map_err(|e| MacosCliError::SpawnFailed(e.to_string()))?;

    let text = String::from_utf8_lossy(&output.stderr);
    let ok = !output.timed_out
        && output.status_code == Some(0)
        && text
            .lines()
            .any(|line| line.trim() == format!("TeamIdentifier={OFFICIAL_TEAM_IDENTIFIER}"))
        && text
            .lines()
            .any(|line| line.contains(OFFICIAL_AUTHORITY_SUBSTR));

    codesign_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(cache_key, ok);

    if ok {
        Ok(())
    } else {
        Err(MacosCliError::SignatureInvalid)
    }
}

/// 探测运行中官方宿主并返回已核验的原生 CLI（若运行宿主不可见，回退已安装的官方包列表）。
pub(crate) fn probe_verified_macos_cli() -> Result<VerifiedMacosCli, MacosCliError> {
    let candidates = ipc_unix::official_codex_bundles();
    for bundle in candidates {
        if verify_official_bundle_signature(&bundle).is_err() {
            continue;
        }
        if let Ok(cli_path) = macos_native_cli_in_bundle(&bundle) {
            if let Ok(stamp) = capture_cli_stamp(&cli_path) {
                return Ok(VerifiedMacosCli {
                    bundle,
                    path: cli_path,
                    stamp,
                });
            }
        }
    }
    Err(MacosCliError::CliMissingOrRejected)
}

/// 根据活体进程可执行文件路径定位并核验官方 `.app` 包与原生 CLI。
pub(crate) fn verified_cli_for_process_exe(
    exe_path: &str,
) -> Result<VerifiedMacosCli, MacosCliError> {
    let bundle = ipc_unix::app_bundle_prefix(exe_path).ok_or(MacosCliError::NotOfficialBundle)?;
    verify_official_bundle_signature(&bundle)?;
    let path = macos_native_cli_in_bundle(&bundle)?;
    let stamp = capture_cli_stamp(&path)?;
    Ok(VerifiedMacosCli {
        bundle,
        path,
        stamp,
    })
}

/// 有界子进程执行器：直接 `spawn` 绝对路径 + argv 数组（无 shell、无 PATH），
/// 子进程新进程组（`setpgid(0, 0)`），超时 `kill(-pgid, SIGKILL)` + `waitpid`。
pub(crate) fn run_bounded_streams(
    exe: &Path,
    args: &[&str],
    timeout: Duration,
    max_stream_bytes: usize,
) -> std::io::Result<BoundedProcessOutput> {
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    unsafe {
        cmd.pre_exec(|| {
            if libc::setpgid(0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn()?;
    let pid = child.id() as libc::pid_t;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stdout_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = stdout_pipe {
            let mut tmp = [0_u8; 8192];
            while buf.len() < max_stream_bytes {
                match r.read(&mut tmp) {
                    Ok(0) => break,
                    Ok(n) => {
                        let take = n.min(max_stream_bytes - buf.len());
                        buf.extend_from_slice(&tmp[..take]);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        }
        buf
    });
    let stderr_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = stderr_pipe {
            let mut tmp = [0_u8; 8192];
            while buf.len() < max_stream_bytes {
                match r.read(&mut tmp) {
                    Ok(0) => break,
                    Ok(n) => {
                        let take = n.min(max_stream_bytes - buf.len());
                        buf.extend_from_slice(&tmp[..take]);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        }
        buf
    });

    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    let status_code = loop {
        match child.try_wait()? {
            Some(status) => break status.code(),
            None if Instant::now() >= deadline => {
                timed_out = true;
                unsafe {
                    let _ = libc::kill(-pid, libc::SIGKILL);
                }
                let _ = child.wait();
                break None;
            }
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    };

    let stdout = stdout_handle.join().unwrap_or_default();
    let stderr = stderr_handle.join().unwrap_or_default();

    Ok(BoundedProcessOutput {
        status_code,
        stdout,
        stderr,
        timed_out,
    })
}

/// 唯一真实执行边界：复核 `stamp` 未漂移后直接 `spawn`：
/// `<verified_cli> queue --thread <thread_id> --message <message>`。
pub(crate) fn run_macos_cli_queue(
    verified: &VerifiedMacosCli,
    thread_id: &str,
    message: &str,
) -> Result<BoundedProcessOutput, MacosCliError> {
    let current_stamp = capture_cli_stamp(&verified.path)?;
    if current_stamp != verified.stamp {
        return Err(MacosCliError::IdentityDrift);
    }
    let output = run_bounded_streams(
        &verified.path,
        &["queue", "--thread", thread_id, "--message", message],
        Duration::from_millis(MACOS_CLI_TIMEOUT_MS),
        256 * 1024,
    )
    .map_err(|e| MacosCliError::SpawnFailed(e.to_string()))?;
    if output.timed_out {
        return Err(MacosCliError::TimedOut);
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_macho_stub(path: &Path) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        // Minimal 64-bit little-endian Mach-O header magic (0xFEEDFACF) + padding.
        let mut bytes = vec![0_u8; 64];
        bytes[..4].copy_from_slice(&[0xCF, 0xFA, 0xED, 0xFE]);
        std::fs::write(path, bytes).unwrap();
    }

    fn write_shell_script(path: &Path) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, b"#!/bin/sh\necho wrapper\n").unwrap();
    }

    #[test]
    fn rejects_shell_script_bin_codex_trap() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("ChatGPT.app");
        let trap = bundle.join("Contents/Resources/codex-cli/bin/codex");
        write_shell_script(&trap);
        assert_eq!(
            macos_native_cli_in_bundle(&bundle),
            Err(MacosCliError::CliMissingOrRejected)
        );
    }

    #[test]
    fn accepts_macho_in_codex_cli_app_bundle() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("ChatGPT.app");
        // Both trap and real binary exist; real binary must win.
        write_shell_script(&bundle.join("Contents/Resources/codex-cli/bin/codex"));
        let real = bundle.join("Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex");
        write_macho_stub(&real);
        assert_eq!(macos_native_cli_in_bundle(&bundle).unwrap(), real);
    }

    #[test]
    fn fallback_resources_codex_requires_macho_magic() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("ChatGPT.app");
        let fallback = bundle.join("Contents/Resources/codex");
        write_shell_script(&fallback);
        assert_eq!(
            macos_native_cli_in_bundle(&bundle),
            Err(MacosCliError::CliMissingOrRejected)
        );
        write_macho_stub(&fallback);
        assert_eq!(macos_native_cli_in_bundle(&bundle).unwrap(), fallback);
    }

    #[test]
    fn real_host_bundle_selects_macho_not_shell_wrapper() {
        let bundle = Path::new("/Applications/ChatGPT.app");
        if !bundle.exists() {
            return;
        }
        let selected = macos_native_cli_in_bundle(bundle).expect("ChatGPT.app native CLI");
        let selected_str = selected.to_string_lossy();
        assert!(
            selected_str.ends_with("CodexCLI.app/Contents/MacOS/codex"),
            "unexpected CLI path: {selected_str}"
        );
        assert!(
            !selected_str.contains("/bin/codex"),
            "must never select shell wrapper bin/codex: {selected_str}"
        );
        assert!(is_macho_file(&selected));
    }
}
