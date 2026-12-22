//! macOS 的 Terminal 只启动同一 Tuvis 程序的单次交接入口。
//! 目录、首句和 agy 路径都经本地管道传递，不进入 AppleScript 或 shell 文本。
use super::{command, generation, Failure, Job};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::{
    fs::DirBuilderExt,
    net::{UnixListener, UnixStream},
    process::CommandExt,
};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const HANDOFF: &str = "--tuvis-agy-terminal";
const SCRIPT: &str = r#"on run args
set selfPath to item 1 of args
set ticket to item 2 of args
tell application "Terminal"
    do script ("exec " & quoted form of selfPath & " --tuvis-agy-terminal " & quoted form of ticket)
end tell
end run"#;

fn directory(ticket: &str) -> Option<PathBuf> {
    (ticket.len() == 32 && ticket.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| Path::new("/tmp").join(format!("tuvis-agy-{ticket}")))
}
struct Endpoint(PathBuf);
impl Drop for Endpoint {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.0.join("s"));
        let _ = std::fs::remove_dir(&self.0);
    }
}

fn peer(stream: &UnixStream) -> Option<u32> {
    let mut pid: libc::pid_t = 0;
    let mut size = std::mem::size_of_val(&pid) as libc::socklen_t;
    let mut uid = 0;
    let mut gid = 0;
    // SAFETY: 连接在调用期间保持开启，所有输出参数均指向匹配类型的本地变量。
    let ok = unsafe {
        libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) == 0
            && uid == libc::geteuid()
            && libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_LOCAL,
                libc::LOCAL_PEERPID,
                (&mut pid as *mut libc::pid_t).cast(),
                &mut size,
            ) == 0
    };
    if !ok || pid <= 0 || size as usize != std::mem::size_of_val(&pid) {
        return None;
    }
    let pid = pid as u32;
    generation(pid, &std::env::current_exe().ok()?.canonicalize().ok()?)?;
    Some(pid)
}

pub(super) fn launch(job: &Job, permit: impl Fn() -> bool) -> Result<u32, Failure> {
    let ticket = format!("{:032x}", rand::random::<u128>());
    let base = directory(&ticket).ok_or(Failure::Invalid)?;
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&base)
        .map_err(|_| Failure::NoLaunch)?;
    let _lease = Endpoint(base.clone());
    let listener = UnixListener::bind(base.join("s")).map_err(|_| Failure::NoLaunch)?;
    listener
        .set_nonblocking(true)
        .map_err(|_| Failure::NoLaunch)?;
    let exe = std::env::current_exe().map_err(|_| Failure::NoLaunch)?;
    let mut apple = Command::new("/usr/bin/osascript")
        .args(["-e", SCRIPT, "--"])
        .arg(exe)
        .arg(ticket)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| Failure::NoLaunch)?;
    let deadline = Instant::now() + Duration::from_secs(30);
    let result = loop {
        if Instant::now() >= deadline {
            break Err(Failure::NoLaunch);
        }
        match listener.accept() {
            Ok((mut stream, _)) => {
                let Some(pid) = peer(&stream) else { continue };
                if !permit() {
                    break Err(Failure::Invalid);
                }
                let Ok(bytes) = serde_json::to_vec(job) else {
                    break Err(Failure::Invalid);
                };
                if stream
                    .set_write_timeout(Some(Duration::from_secs(3)))
                    .is_err()
                {
                    break Err(Failure::NoLaunch);
                }
                if stream.write_all(&bytes).is_err() {
                    break Err(Failure::Unconfirmed);
                }
                break Ok(pid);
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if apple
                    .try_wait()
                    .ok()
                    .flatten()
                    .is_some_and(|s| !s.success())
                {
                    break Err(Failure::NoLaunch);
                }
                std::thread::sleep(Duration::from_millis(75))
            }
            Err(_) => break Err(Failure::NoLaunch),
        }
    };
    if apple.try_wait().ok().flatten().is_none() {
        let _ = apple.kill();
    }
    let _ = apple.wait();
    result
}

fn handoff(ticket: &str) -> Option<()> {
    let stream = UnixStream::connect(directory(ticket)?.join("s")).ok()?;
    peer(&stream)?;
    stream
        .set_read_timeout(Some(Duration::from_secs(12)))
        .ok()?;
    let mut bytes = Vec::new();
    stream.take(256 * 1024).read_to_end(&mut bytes).ok()?;
    let job: Job = serde_json::from_slice(&bytes).ok()?;
    let path = crate::services::antigravity_quota::installed_path().ok()?;
    if path != job.entry {
        return None;
    }
    let program = crate::services::antigravity_quota::VerifiedCli::pin(path).ok()?;
    if program.stamp != job.stamp || !job.directory.still_current() || !program.still_current() {
        return None;
    }
    // exec 保持交接进程 PID。命令参数不由 shell 展开，登录和目录信任都由用户处理。
    let _ = command(&job).exec();
    None
}

pub fn run_terminal_child() -> bool {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new(HANDOFF)) {
        return false;
    }
    if let Some(ticket) = args.next() {
        if args.next().is_none() {
            let _ = ticket.to_str().and_then(handoff);
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn agy_d21_terminal_only_accepts_an_opaque_ticket_and_local_peer() {
        assert!(directory("../takeover").is_none());
        assert!(directory(&"x".repeat(32)).is_none());
        assert!(directory(&"8".repeat(32)).is_some());
        assert!(!SCRIPT.contains("prompt"));
        let (left, right) = UnixStream::pair().unwrap();
        assert_eq!(peer(&left), Some(std::process::id()));
        assert_eq!(peer(&right), Some(std::process::id()));
    }
}
