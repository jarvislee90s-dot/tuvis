//! 每条连接只服务一个调用。双方按内核 PID 取精确代际、映像并互验，
//! challenge 只用于防止串线，既不代替进程身份，也不代替用户授权。
use super::helper_command;
use sha2::{Digest, Sha256};
use std::{
    io::Read,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::timeout,
};
#[path = "input.rs"]
mod input;
#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod os;
#[cfg(windows)]
#[path = "windows.rs"]
mod os;
use input::Request;
pub(crate) use os::Listener;

const MAX_BYTES: usize = 64 * 1024;
const LIMIT: Duration = Duration::from_secs(65);
const HANDSHAKE: Duration = Duration::from_secs(3);
const HELPER: &str = "tuvis-agy-approval";

#[derive(PartialEq, Eq)]
pub(crate) struct Identity {
    pub pid: u32,
    pub born: u64,
    pub exe: PathBuf,
    parent: u32,
    #[cfg(target_os = "macos")]
    stamp: (u64, u64, i64, i64),
    #[cfg(windows)]
    stamp: os::Pin,
}
fn image(name: &str) -> Option<PathBuf> {
    let dir = std::env::current_exe()
        .ok()?
        .parent()?
        .canonicalize()
        .ok()?;
    Some(dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX)))
}
fn digest(data: &[u8]) -> String {
    use std::fmt::Write;
    Sha256::digest(data)
        .iter()
        .fold(String::with_capacity(64), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}
fn directory_key() -> Option<String> {
    let exe = image(HELPER)?;
    Some(digest(exe.to_str()?.as_bytes())[..24].to_owned())
}
fn sibling(pid: u32, name: &str) -> Option<Identity> {
    let actual = os::identify(pid)?;
    let expected = image(name)?;
    if actual.exe != expected || os::identify(pid)? != actual {
        return None;
    }
    Some(actual)
}
fn exact_shell(shell: &Identity, helper: &Path) -> Option<()> {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    if !os::shell(&shell.exe) {
        return None;
    }
    let pid = Pid::from_u32(shell.pid);
    let mut sys = System::new();
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        true,
        ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always),
    );
    let [argv0, flag, command] = sys.process(pid)?.cmd() else {
        return None;
    };
    let expected = helper_command(helper)?;
    #[cfg(target_os = "macos")]
    let valid =
        (argv0 == "/bin/sh" || argv0 == "sh") && flag == "-c" && command.to_str()? == expected;
    #[cfg(windows)]
    let valid = (argv0.eq_ignore_ascii_case("cmd.exe")
        || Path::new(argv0).canonicalize().ok()? == shell.exe)
        && flag.eq_ignore_ascii_case("/c")
        && (command.to_str()? == expected || command.to_str()? == expected.trim_matches('"'));
    valid.then_some(())
}
#[derive(PartialEq, Eq)]
struct Chain {
    helper: Identity,
    shell: Option<Identity>,
    source: Identity,
}
impl Chain {
    fn read(pid: u32) -> Option<Self> {
        let helper = sibling(pid, HELPER)?;
        let parent = os::identify(helper.parent)?;
        if parent.born >= helper.born {
            return None;
        }
        let (shell, source) = if os::shell(&parent.exe) {
            exact_shell(&parent, &helper.exe)?;
            let grand = os::identify(parent.parent)?;
            if grand.born >= parent.born {
                return None;
            }
            (Some(parent), grand)
        } else {
            (None, parent)
        };
        if source.exe.file_name()?
            != std::ffi::OsStr::new(&format!("agy{}", std::env::consts::EXE_SUFFIX))
            || !os::returns_to(helper.pid, source.pid)
            || os::identify(source.pid)? != source
            || os::identify(pid)? != helper
            || shell
                .as_ref()
                .is_some_and(|s| os::identify(s.pid).as_ref() != Some(s))
        {
            return None;
        }
        Some(Self {
            helper,
            shell,
            source,
        })
    }
}
#[derive(Clone, Copy)]
pub(crate) enum Decision {
    ApproveOnce,
    RejectOnce,
}
impl Decision {
    pub(crate) fn native(self) -> &'static str {
        match self {
            Self::ApproveOnce => "auto_approve",
            Self::RejectOnce => "deny",
        }
    }
    fn tag(self) -> u8 {
        match self {
            Self::ApproveOnce => 1,
            Self::RejectOnce => 2,
        }
    }
}
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Delivery {
    NotSent,
    Unknown,
    Forwarded,
}

/// 只能由桌面端从本次核实的原窗/服务、受控文件和正式主回合记录重新取得。
pub(crate) struct Proof<'a> {
    pub pid: u32,
    pub born: u64,
    pub image: &'a Path,
    pub workspace: &'a Path,
    pub data_dir: &'a Path,
    pub file: &'a Path,
    pub root: &'a str,
    pub step: u64,
    pub id: &'a str,
    pub name: &'a str,
    pub arguments: &'a [u8],
}

pub(crate) struct Pending {
    stream: os::Server,
    chain: Chain,
    request: Request,
    connection: u64,
    opened_at: Instant,
    expires_at: Instant,
}
impl Listener {
    pub(crate) async fn accept(&mut self) -> Result<Pending, &'static str> {
        let stream = self.next().await.ok_or("approval_ipc_unavailable")?;
        timeout(HANDSHAKE, Pending::handshake(stream))
            .await
            .map_err(|_| "approval_handshake_timeout")?
    }
}
impl Pending {
    async fn handshake(mut stream: os::Server) -> Result<Self, &'static str> {
        let start = Instant::now();
        let me = sibling(std::process::id(), "tuvis").ok_or("approval_host_unknown")?;
        let pid = os::client_pid(&stream).ok_or("approval_peer_unknown")?;
        let chain = Chain::read(pid).ok_or("approval_source_unknown")?;
        let connection = rand::random::<u64>().max(1);
        let error = "approval_handshake_failed";
        for word in [connection, me.born, chain.helper.born] {
            stream.write_u64(word).await.map_err(|_| error)?;
        }
        if stream.read_u64().await.map_err(|_| error)? != connection {
            return Err(error);
        }
        let elapsed = Duration::from_millis(stream.read_u64().await.map_err(|_| error)?);
        if elapsed >= LIMIT {
            return Err("approval_expired");
        }
        let opened_at = start.checked_sub(elapsed).ok_or(error)?;
        let expires_at = opened_at + LIMIT;
        let n = stream.read_u32().await.map_err(|_| error)? as usize;
        if n == 0 || n > MAX_BYTES {
            return Err(error);
        }
        let mut buf = vec![0; n];
        stream.read_exact(&mut buf).await.map_err(|_| error)?;
        let request: Request =
            serde_json::from_slice(&buf).map_err(|_| "approval_input_unknown")?;
        request.validate().ok_or("approval_input_unknown")?;
        let pending = Self {
            stream,
            chain,
            request,
            connection,
            opened_at,
            expires_at,
        };
        if !pending.connected() {
            return Err("approval_disconnected");
        }
        Ok(pending)
    }
    pub(crate) fn helper(&self) -> &Identity {
        &self.chain.helper
    }
    pub(crate) fn source(&self) -> &Identity {
        &self.chain.source
    }
    pub(crate) fn request(&self) -> &Request {
        &self.request
    }
    pub(crate) fn connection(&self) -> u64 {
        self.connection
    }
    pub(crate) fn opened_at(&self) -> Instant {
        self.opened_at
    }
    pub(crate) fn expires_at(&self) -> Instant {
        self.expires_at
    }
    pub(crate) fn connected(&self) -> bool {
        let mut byte = [0];
        Instant::now() < self.expires_at
            && os::client_pid(&self.stream) == Some(self.helper().pid)
            && Chain::read(self.helper().pid).as_ref() == Some(&self.chain)
            && self
                .stream
                .try_read(&mut byte)
                .is_err_and(|e| e.kind() == std::io::ErrorKind::WouldBlock)
            && Instant::now() < self.expires_at
    }
    pub(crate) fn verify(&self, proof: &Proof<'_>) -> bool {
        let request = &self.request;
        let source = self.source();
        source.pid == proof.pid
            && source.born == proof.born
            && source.exe == proof.image
            && request.root == proof.root
            && request.workspace.as_os_str() == proof.workspace.as_os_str()
            && request.data_dir.as_os_str() == proof.data_dir.as_os_str()
            && Path::new(&request.args.path).as_os_str() == proof.file.as_os_str()
            && request.matches_call(proof.step, proof.id, proof.name, proof.arguments)
            && self.connected()
    }
    /// 消费连接本身。一旦开始写，有任何疑义只可核对原动作；收到回执也仅证明 stdout 已写。
    pub(crate) async fn deliver(mut self, proof: &Proof<'_>, choice: Decision) -> Delivery {
        if !self.verify(proof) {
            return Delivery::NotSent;
        }
        let mut frame = [0u8; 9];
        frame[..8].copy_from_slice(&self.connection.to_be_bytes());
        frame[8] = choice.tag();
        let remaining = self
            .expires_at
            .saturating_duration_since(Instant::now())
            .min(HANDSHAKE);
        if remaining.is_zero() {
            return Delivery::NotSent;
        }
        exchange(&mut self.stream, frame, remaining).await
    }
}
async fn exchange(
    stream: &mut (impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin),
    frame: [u8; 9],
    remaining: Duration,
) -> Delivery {
    let ack = timeout(remaining, async {
        stream.write_all(&frame).await.ok()?;
        let mut received = [0; 9];
        stream.read_exact(&mut received).await.ok()?;
        let mut expected = frame;
        expected[8] |= 0x80;
        (received == expected).then_some(())
    })
    .await;
    if matches!(ack, Ok(Some(()))) {
        Delivery::Forwarded
    } else {
        Delivery::Unknown
    }
}

pub(crate) fn run_helper() {
    let start = Instant::now();
    // stdin 不以 EOF 结尾、堵塞的 stdout、系统查询卡住也不能把原宿主拖过内部截止。
    let (send, recv) = std::sync::mpsc::sync_channel(1);
    let _ = std::thread::Builder::new().spawn(move || {
        let _ = helper(start);
        let _ = send.send(());
    });
    let _ = recv.recv_timeout(LIMIT.saturating_sub(start.elapsed()));
}
fn helper(start: Instant) -> Option<()> {
    if std::env::args_os().len() != 1 || !os::pipe_input() {
        return None;
    }
    let mut bytes = Vec::new();
    std::io::stdin()
        .take((MAX_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > MAX_BYTES {
        return None;
    }
    let request = Request::parse(&bytes)?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()?;
    rt.block_on(async {
        let left = LIMIT.saturating_sub(start.elapsed());
        let (mut stream, chain, desktop, connection) =
            timeout(left.min(HANDSHAKE), connect(start, request))
                .await
                .ok()??;
        let mut frame = [0; 9];
        timeout(
            LIMIT.saturating_sub(start.elapsed()),
            stream.read_exact(&mut frame),
        )
        .await
        .ok()?
        .ok()?;
        if frame[..8] != connection.to_be_bytes()
            || os::server_pid(&stream)? != desktop.pid
            || sibling(desktop.pid, "tuvis")? != desktop
            || Chain::read(std::process::id())? != chain
            || start.elapsed() >= LIMIT
        {
            return None;
        }
        let output: &[u8] = match frame[8] {
            1 => br#"{"decision":"auto_approve"}"#,
            2 => br#"{"decision":"deny"}"#,
            _ => return None,
        };
        // 确认与决定使用不同的帧类型，原样回显不构成转交。
        os::write_output(output)?;
        frame[8] |= 0x80;
        stream.write_all(&frame).await.ok()?;
        Some(())
    })
}
async fn connect(start: Instant, request: Request) -> Option<(os::Client, Chain, Identity, u64)> {
    let chain = Chain::read(std::process::id())?;
    let mut stream = os::connect().await?;
    let desktop = sibling(os::server_pid(&stream)?, "tuvis")?;
    let connection = stream.read_u64().await.ok()?;
    if connection == 0
        || stream.read_u64().await.ok()? != desktop.born
        || stream.read_u64().await.ok()? != chain.helper.born
        || sibling(os::server_pid(&stream)?, "tuvis")? != desktop
        || start.elapsed() >= LIMIT
    {
        return None;
    }
    // 原始 stdin、提示正文、模型名不进入 IPC。
    let bytes = serde_json::to_vec(&request).ok()?;
    if bytes.len() > MAX_BYTES {
        return None;
    }
    stream.write_u64(connection).await.ok()?;
    stream
        .write_u64(start.elapsed().as_millis() as u64 + 1)
        .await
        .ok()?;
    stream.write_u32(bytes.len() as u32).await.ok()?;
    stream.write_all(&bytes).await.ok()?;
    Some((stream, chain, desktop, connection))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn agy_r6_ap04_reflection_and_lost_ack() {
        for reply in [None, Some(1), Some(2), Some(0x81)] {
            let (mut client, mut server) = tokio::io::duplex(16);
            let mut frame = [9; 9];
            frame[8] = 1;
            let (result, ()) = tokio::join!(
                exchange(&mut server, frame, Duration::from_secs(1)),
                async move {
                    let mut got = [0; 9];
                    client.read_exact(&mut got).await.unwrap();
                    assert!(got == frame);
                    if let Some(tag) = reply {
                        got[8] = tag;
                        client.write_all(&got).await.unwrap();
                    }
                }
            );
            assert_eq!(
                result,
                if reply == Some(0x81) {
                    Delivery::Forwarded
                } else {
                    Delivery::Unknown
                }
            );
        }
    }
}
