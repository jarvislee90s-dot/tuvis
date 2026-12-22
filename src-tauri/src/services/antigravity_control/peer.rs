#[cfg(target_os = "macos")]
mod macos;

#[cfg(any(windows, test))]
mod windows;
#[cfg(windows)]
pub(crate) use windows::resolve;
#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) async fn resolve(
    _: &crate::monitor::antigravity::statusline::ViewFrame,
    _: &std::path::Path,
) -> Result<Peer, &'static str> {
    Err("peer_unverified")
}

#[cfg(any(windows, target_os = "macos"))]
use crate::services::antigravity_quota::VerifiedCli;
use std::path::PathBuf;
#[cfg(any(windows, target_os = "macos"))]
use std::{net::SocketAddr, path::Path, process::Stdio};
#[cfg(any(windows, target_os = "macos"))]
use tokio::{io::AsyncReadExt, process::Command};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProcessKey {
    pub pid: u32,
    pub born: u64,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Peer {
    pub view: ProcessKey,
    pub service: ProcessKey,
    pub root: String,
    pub cwd: PathBuf,
}

#[cfg(target_os = "macos")]
pub(crate) use macos::resolve;

impl Peer {
    /// 状态行发布进程的创建时间必须晚于当前服务。按平台原始精度比较，
    /// 重连后即使 TCP 稳定也不能沿用旧服务期间的会话帧。
    pub(crate) fn accepts_order(&self, order: u64) -> bool {
        self.service.born != 0 && order > self.service.born
    }
}

#[cfg(test)]
#[test]
fn agy_p4_t06_filetime() {
    assert!(!same_birth(77, 1_000_000_001, 77, 1_000_000_002));
    assert!(!same_birth(77, 5, 78, 5));
    assert!(same_birth(77, 5, 77, 5));
    assert!(!same_birth(0, 5, 0, 5));
    assert!(!same_birth(77, 0, 77, 0));
}

#[cfg(any(windows, target_os = "macos"))]
#[derive(PartialEq, Eq)]
struct Status {
    pid: u32,
    addr: SocketAddr,
}

#[cfg(any(windows, target_os = "macos"))]
fn parse_status(raw: &str, path: &Path, version: &semver::Version) -> Option<Status> {
    let mut fields = std::collections::HashMap::new();
    for line in raw.lines().map(str::trim).filter(|s| !s.is_empty()) {
        let (key, val) = line.split_once(':')?;
        if fields.insert(key, val.trim()).is_some() {
            return None;
        }
    }
    let get = |k| fields.get(k).copied();
    // 即使公告另含 HTTP 地址，也不能用它覆盖冲突的传输声明。
    if fields
        .iter()
        .any(|(key, value)| key.eq_ignore_ascii_case("transport") && *value != "tcp")
    {
        return None;
    }
    let exe = get("Executable")?;
    #[cfg(windows)]
    let matches = windows::same_executable(path.to_str()?, exe);
    #[cfg(not(windows))]
    let matches = exe == path.to_str()?;
    let pid = get("PID")?.parse::<u32>().ok()?;
    let addr = get("Address")?
        .strip_prefix("http://")?
        .parse::<SocketAddr>()
        .ok()?;
    (pid > 0
        && addr.ip().is_loopback()
        && addr.port() != 0
        && get("Status")? == "running"
        && get("Mode")? == "local"
        && semver::Version::parse(get("Version")?).ok()?.eq(version)
        && matches)
        .then_some(Status { pid, addr })
}

#[cfg(any(windows, target_os = "macos"))]
async fn output(mut cmd: Command) -> Option<String> {
    let mut child = cmd
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut buf = String::new();
    let mut pipe = child.stdout.take()?.take(65537);
    pipe.read_to_string(&mut buf).await.ok()?;
    if buf.len() > 65536 || !child.wait().await.ok()?.success() {
        return None;
    }
    Some(buf)
}

#[cfg(any(windows, target_os = "macos"))]
fn status_command(path: &Path) -> Option<Command> {
    let mut cmd = Command::new(path);
    #[cfg(windows)]
    cmd.creation_flags(0x08000000);
    cmd.current_dir(path.parent()?)
        .args(["server", "status"])
        .env_remove("ANTIGRAVITY_APP_DATA_DIR")
        .env_remove("ANTIGRAVITY_GEMINI_DIR")
        .env_remove("GEMINI_HOME");
    Some(cmd)
}

#[cfg(any(windows, target_os = "macos"))]
async fn status(cli: &VerifiedCli, version: &semver::Version) -> Option<Status> {
    if !cli.still_current() {
        return None;
    }
    let cmd = status_command(&cli.path)?;
    parse_status(&output(cmd).await?, &cli.path, version)
}

#[cfg(any(windows, test))]
fn same_birth(pid: u32, born: u64, other_pid: u32, other_born: u64) -> bool {
    pid != 0 && born != 0 && pid == other_pid && born == other_born
}

#[cfg(all(test, any(windows, target_os = "macos")))]
#[test]
fn agy_p4_t06_transport() {
    let raw="Status: running\nPID: 40\nAddress: http://127.0.0.1:4100\nMode: local\nVersion: 2.0.0\nExecutable: /test/agy\n";
    let check =
        |text: &str| parse_status(text, Path::new("/test/agy"), &semver::Version::new(2, 0, 0));
    assert!(check(raw).is_some());
    assert!(check(&raw.replace("http://", "pipe://")).is_none());
    assert!(check(&format!("{raw}Transport: pipe\n")).is_none());
    assert!(check(&raw.replace("127.0.0.1", "192.0.2.1")).is_none());
}
