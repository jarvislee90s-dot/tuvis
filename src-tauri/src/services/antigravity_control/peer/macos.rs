//! 只读、按需核实。结果只描述本次观察，不授予派发资格。
use super::{output, recheck_service, InspectionError, ServiceProbe, Status};
#[cfg(test)]
use super::{parse_status, status_command};
use super::{Peer, ProcessKey};
use crate::monitor::{
    antigravity::statusline::{live_view, ViewFrame},
    hook_listener::{default_events_dir, view},
};
use crate::services::antigravity_quota::VerifiedCli;
use std::{collections::BTreeSet, net::SocketAddr, os::unix::fs::MetadataExt, path::Path};
use tokio::process::Command;

// 每个 f 段独立，不能把上一条的状态或地址带进下一条。
fn connections(raw: &str, pid: u32) -> Option<BTreeSet<(SocketAddr, SocketAddr)>> {
    let mut lines = raw.lines();
    if lines.next()? != format!("p{pid}") || !raw.ends_with('\n') {
        return None;
    }
    let mut out = BTreeSet::new();
    let mut family = None;
    let mut tcp = false;
    let mut endpoints = None;
    let mut established = false;
    let mut fd = false;
    for line in lines.map(Some).chain([None]) {
        let (tag, value) = match line {
            Some(raw) => raw.split_at_checked(1)?,
            None => ("f", ""),
        };
        match tag {
            "f" => {
                if line.is_some() && value.parse::<u32>().is_err() {
                    return None;
                }
                if fd {
                    if !established || !tcp {
                        return None;
                    }
                    let (a, b): (SocketAddr, SocketAddr) = endpoints?;
                    if a.is_ipv4() != b.is_ipv4()
                        || family != Some(if a.is_ipv4() { "IPv4" } else { "IPv6" })
                        || a.port() == 0
                        || b.port() == 0
                        || a == b
                    {
                        return None;
                    }
                    if a.ip().is_loopback() && b.ip().is_loopback() {
                        out.insert((a, b));
                    }
                }
                if line.is_none() {
                    return fd.then_some(out);
                }
                fd = true;
                family = None;
                tcp = false;
                endpoints = None;
                established = false;
            }
            "t" if fd && family.is_none() => family = Some(value),
            "P" if fd && !tcp && value == "TCP" => tcp = true,
            "n" if fd && endpoints.is_none() => {
                let (a, b) = value.split_once("->")?;
                endpoints = Some((a.parse().ok()?, b.parse().ok()?));
            }
            "T" if fd && value.starts_with("ST=") => {
                if established || value != "ST=ESTABLISHED" {
                    return None;
                }
                established = true;
            }
            "T" if fd => (),
            _ => return None,
        }
    }
    None
}
fn paired(
    a: &str,
    b: &str,
    pid: u32,
    server: u32,
    addr: SocketAddr,
) -> Option<BTreeSet<SocketAddr>> {
    let reverse = connections(b, server)?;
    let mut ports = BTreeSet::new();
    for (local, remote) in connections(a, pid)? {
        if remote == addr {
            if !reverse.contains(&(remote, local)) {
                return None;
            }
            ports.insert(local);
        }
    }
    (pid != server && !ports.is_empty()).then_some(ports)
}

pub(super) fn workspace(pid: u32, path: &Path) -> Option<(u64, u64)> {
    if !path.is_absolute() {
        return None;
    }
    let meta = path.metadata().ok()?;
    let mut data: libc::proc_vnodepathinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of_val(&data) as i32;
    // SAFETY: 内核填充固定布局的 proc_vnodepathinfo，读取前校验返回长度。
    if unsafe {
        libc::proc_pidinfo(
            pid.try_into().ok()?,
            libc::PROC_PIDVNODEPATHINFO,
            0,
            (&mut data as *mut libc::proc_vnodepathinfo).cast(),
            size,
        )
    } != size
    {
        return None;
    }
    let stat = data.pvi_cdir.vip_vi.vi_stat;
    (meta.is_dir() && meta.dev() == u64::from(stat.vst_dev) && meta.ino() == stat.vst_ino)
        .then_some((meta.dev(), meta.ino()))
}

fn current(frame: &ViewFrame, cwd: &Path, cli: &VerifiedCli) -> Option<(u64, u64)> {
    let actual = live_view(&default_events_dir(), frame.pid, view::seconds(frame.born))?;
    let p = view::process(frame.pid)?;
    // 身份字段必须一致；同一窗口的状态行普通刷新（order/ts）不使原窗失效。
    if !actual.same_window(frame)
        || actual.order < frame.order
        || p.born != frame.born
        || p.exe != cli.path
        || !cli.still_current()
    {
        return None;
    }
    workspace(frame.pid, cwd)
}

async fn sockets(pid: u32) -> Option<String> {
    #[cfg(all(feature = "agy-r6-harness", debug_assertions))]
    if let Some(raw) = crate::r6_harness::g1::socket_result(pid) {
        return raw;
    }
    let mut cmd = Command::new("/usr/sbin/lsof");
    cmd.args([
        "-nP",
        "-a",
        "-p",
        &pid.to_string(),
        "-iTCP",
        "-sTCP:ESTABLISHED",
        "-FptnPT",
    ]);
    output(cmd).await
}

#[derive(Clone, PartialEq, Eq)]
struct Observation {
    peer: Peer,
    dir: (u64, u64),
    order: u64,
    pairs: BTreeSet<SocketAddr>,
}
impl Observation {
    fn confirm(self, after: &Self) -> Option<Peer> {
        // 稳定身份一致且观察顺序未倒退即可确认；普通刷新不改变服务归属。
        let same_identity =
            self.peer == after.peer && self.dir == after.dir && self.pairs == after.pairs;
        (same_identity && after.order >= self.order && self.peer.accepts_order(self.order))
            .then_some(self.peer)
    }
}

// 路径相同仍可能是升级前的进程。限定 PID 和 txt，并让 lsof 按文件身份匹配。
pub(super) async fn mapped(pid: u32, cli: &VerifiedCli) -> Option<()> {
    let mut cmd = Command::new("/usr/sbin/lsof");
    cmd.args(["-nP", "-a", "-p", &pid.to_string(), "-d", "txt", "-Fpf"])
        .arg(&cli.path);
    let result = output(cmd).await?;
    let mut lines = result.lines();
    (lines.next()? == format!("p{pid}") && lines.any(|l| l == "ftxt")).then_some(())
}

async fn observe(
    frame: &ViewFrame,
    cwd: &Path,
    cli: &VerifiedCli,
    announcement: &Status,
) -> Option<Observation> {
    let dir = current(frame, cwd, cli)?;
    let service = view::process(announcement.pid)?;
    if service.pid == frame.pid || service.born != announcement.born {
        return None;
    }
    let service_image = VerifiedCli::pin(announcement.mapped_path.clone()).ok()?;
    if service_image.stamp != announcement.mapped_stamp {
        return None;
    }
    let (v, s) = tokio::join!(mapped(frame.pid, cli), mapped(service.pid, &service_image));
    v?;
    s?;
    let (a, b) = tokio::join!(sockets(frame.pid), sockets(service.pid));
    let pairs = match a {
        Some(raw)
            if connections(&raw, frame.pid)?
                .iter()
                .any(|(_, remote)| *remote == announcement.addr) =>
        {
            paired(&raw, &b?, frame.pid, service.pid, announcement.addr)?
        }
        result => {
            // 过滤后无记录与 lsof 失败都可能非零退出。完整 FD 复核不请求路径或文件名。
            if result.is_none() {
                confirm_no_tcp(frame.pid).await?;
            }
            if let Some(raw) = b {
                connections(&raw, service.pid)?;
            }
            if connections_at(announcement.addr)
                .await?
                .complete(service.pid)?
                .contains(&frame.pid)
            {
                return None;
            }
            BTreeSet::new()
        }
    };
    if view::process(service.pid)? != service
        || !service_image.still_current()
        || current(frame, cwd, cli)? != dir
    {
        return None;
    }
    Some(Observation {
        order: frame.order,
        peer: Peer {
            facts: Default::default(),
            binding: announcement.binding(cli)?,
            view: ProcessKey {
                pid: frame.pid,
                born: frame.born,
            },
            service: ProcessKey {
                pid: service.pid,
                born: service.born,
            },
            root: frame.frame.conversation_id.clone(),
            cwd: cwd.to_owned(),
        },
        dir,
        pairs,
    })
}

pub(super) async fn inspect(
    frame: &ViewFrame,
    cwd: &Path,
    cli: &VerifiedCli,
    first: &Status,
) -> Result<(Peer, Option<u32>), InspectionError> {
    use InspectionError::{Service, Window};
    let before = observe(frame, cwd, cli, first).await.ok_or(Window)?;
    let image = VerifiedCli::pin(first.mapped_path.clone())
        .map_err(|_| Service(ServiceProbe::Malformed))?;
    if image.stamp != first.mapped_stamp {
        return Err(Service(ServiceProbe::Malformed));
    }
    let candidate = super::inspect_contract(before.peer.clone(), cli, &image, frame.order)
        .await
        .ok_or(Service(ServiceProbe::Malformed))?;
    let active_turns = recheck_service(cli, first).await?;
    let after = observe(frame, cwd, cli, first).await.ok_or(Window)?;
    if !candidate.accepts_order(frame.order) {
        return Err(if before.pairs == after.pairs && !before.pairs.is_empty() {
            InspectionError::OldFrame
        } else {
            Window
        });
    }
    let mut result = before.confirm(&after).ok_or(Window)?;
    result.facts = candidate.facts;
    if !super::still_observed(first) {
        return Err(Service(ServiceProbe::Changed));
    }
    if after.pairs.is_empty() {
        return Err(InspectionError::Disconnected);
    }
    Ok((result, active_turns))
}

/// 独立核实 LISTEN。持有已建立的连接不代表仍在本端口接受新客户端。
pub(super) async fn listener_owned(pid: u32, addr: SocketAddr) -> Option<()> {
    let mut cmd = Command::new("/usr/sbin/lsof");
    cmd.args([
        "-nP",
        "-a",
        "-p",
        &pid.to_string(),
        "-iTCP",
        "-sTCP:LISTEN",
        "-FpfnT",
    ]);
    let raw = output(cmd).await?;
    let mut lines = raw.lines();
    if lines.next()? != format!("p{pid}") {
        return None;
    }
    let mut endpoint = false;
    let mut listening = false;
    for line in lines.chain(["f"]) {
        if line.starts_with('f') {
            if endpoint && listening {
                return Some(());
            }
            endpoint = false;
            listening = false;
        } else if let Some(name) = line.strip_prefix('n') {
            endpoint = name.parse::<SocketAddr>().ok() == Some(addr);
        } else if line == "TST=LISTEN" {
            listening = true;
        }
    }
    None
}

// ---- R5 Task 02：健康检查所需的只读平台证据 ----

/// 升级后 Darwin 可能仍向 proc_pidpath 报告原安装路径。候选仅限同目录的
/// 更新备份，逐个以 lsof 内核文件身份核实，随后还须独立验签。
pub(super) async fn previous_path(
    pid: u32,
    exe: &Path,
    cli: &VerifiedCli,
) -> Option<std::path::PathBuf> {
    let mut cmd = Command::new("/usr/sbin/lsof");
    cmd.args(["-nP", "-a", "-p", &pid.to_string(), "-d", "txt", "-Fpfn"]);
    let result = output(cmd).await?;
    let mut lines = result.lines();
    if lines.next()? != format!("p{pid}") {
        return None;
    }
    let mut names = lines
        .filter_map(|line| line.strip_prefix('n'))
        .map(Path::new)
        .filter(|path| crate::services::antigravity_quota::previous_candidate(&cli.path, path));
    let name = names.next()?;
    if names.next().is_some() || (exe != name && exe != cli.path) {
        return None;
    }
    Some(name.to_owned())
}

pub(super) async fn established_clients(
    service_pid: u32,
    addr: SocketAddr,
    exclude: Option<u32>,
) -> Option<u32> {
    // 同一 lsof 快照中必须看到目标监听。只有监听、无已建立连接才是已知零。
    let mut cmd = Command::new("/usr/sbin/lsof");
    cmd.args([
        "-nP",
        "-a",
        "-p",
        &service_pid.to_string(),
        "-iTCP",
        "-sTCP:LISTEN,ESTABLISHED",
        "-FpfnT",
    ]);
    let raw = output(cmd).await?;
    let mut lines = raw.lines();
    if lines.next()? != format!("p{service_pid}") {
        return None;
    }
    let mut listening = false;
    let mut clients = BTreeSet::new();
    let mut name = None;
    let mut state = None;
    let mut fd = false;
    for line in lines.chain(["f"]) {
        if line.starts_with('f') {
            if fd {
                let endpoint: &str = name.take()?;
                match state.take()? {
                    "LISTEN" => listening |= endpoint.parse::<SocketAddr>().ok() == Some(addr),
                    "ESTABLISHED" => {
                        let (local, remote) = endpoint.split_once("->")?;
                        if local.parse::<SocketAddr>().ok() == Some(addr) {
                            clients.insert(remote.parse::<SocketAddr>().ok()?);
                        }
                    }
                    _ => return None,
                }
            }
            fd = true;
        } else if let Some(n) = line.strip_prefix('n') {
            if name.replace(n).is_some() {
                return None;
            }
        } else if let Some(st) = line.strip_prefix("TST=") {
            if state.replace(st).is_some() {
                return None;
            }
        }
    }
    if !listening {
        return None;
    }
    if let Some(pid) = exclude {
        let own = connections(&sockets(pid).await?, pid)?;
        for (local, remote) in own {
            if remote == addr && !clients.remove(&local) {
                return None;
            }
        }
    }
    u32::try_from(clients.len()).ok()
}

async fn confirm_no_tcp(pid: u32) -> Option<()> {
    let mut cmd = Command::new("/usr/sbin/lsof");
    cmd.args(["-nP", "-a", "-p", &pid.to_string(), "-FpftPT"]);
    no_established_tcp(&output(cmd).await?, pid)
}

pub(super) async fn independent_window(
    frame: &ViewFrame,
    cwd: &Path,
    cli: &VerifiedCli,
) -> Option<()> {
    let dir = current(frame, cwd, cli)?;
    for _ in 0..2 {
        mapped(frame.pid, cli).await?;
        confirm_no_tcp(frame.pid).await?;
        if current(frame, cwd, cli)? != dir {
            return None;
        }
    }
    Some(())
}

// 必须完整看到该进程的数字 FD。TCP 缺状态、未知网络类型与截断均不算零。
fn no_established_tcp(raw: &str, pid: u32) -> Option<()> {
    let mut lines = raw.lines();
    if lines.next()? != format!("p{pid}") || !raw.ends_with('\n') {
        return None;
    }
    let mut fd = None;
    let mut kind = None;
    let mut protocol = None;
    let mut state = None;
    let mut numeric = false;
    for line in lines.chain(["f"]) {
        let (tag, value) = line.split_at_checked(1)?;
        match tag {
            "f" => {
                if fd.is_some() {
                    match (kind?, protocol, state) {
                        (
                            "IPv4" | "IPv6",
                            Some("TCP"),
                            Some(
                                "LISTEN" | "CLOSED" | "TIME_WAIT" | "CLOSE_WAIT" | "FIN_WAIT_1"
                                | "FIN_WAIT_2" | "LAST_ACK" | "CLOSING",
                            ),
                        ) => (),
                        ("IPv4" | "IPv6", Some("UDP"), None) => (),
                        (
                            "REG" | "DIR" | "CHR" | "PIPE" | "FIFO" | "unix" | "KQUEUE" | "PSXSEM"
                            | "PSXSHM" | "systm" | "kqueue" | "NPOLICY",
                            None,
                            None,
                        ) => (),
                        _ => return None,
                    }
                }
                numeric |= value.parse::<u32>().is_ok();
                fd = Some(value);
                kind = None;
                protocol = None;
                state = None;
            }
            "t" if fd.is_some() && kind.is_none() && !value.is_empty() => kind = Some(value),
            "P" if fd.is_some() && protocol.is_none() => protocol = Some(value),
            "T" if fd.is_some() && value.starts_with("ST=") && state.is_none() => {
                state = Some(&value[3..])
            }
            "T" if fd.is_some() && value.starts_with("QR=") => (),
            "T" if fd.is_some() && value.starts_with("QS=") => (),
            _ => return None,
        }
    }
    numeric.then_some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    const STATUS:&str="Status: running\nPID: 40\nAddress: http://127.0.0.1:4400\nMode: local\nVersion: 1.6.1\nBinary ID: ignored\nExecutable: /test/agy\nLog: ignored\nAuth: ok\nActive turns: 0\n";
    #[test]
    fn agy_r6_t05_10_fd_and_half_connections() {
        let fd = "p12\nfcwd\ntDIR\nf1\ntPIPE\nf2\ntIPv4\nPTCP\nTST=LISTEN\n";
        assert!(no_established_tcp(fd, 12).is_some());
        for bad in [
            fd.replace("p12", "p13"),
            fd.replace("LISTEN", "ESTABLISHED"),
            fd.replace("TST=LISTEN\n", ""),
            fd.replace("PTCP\n", ""),
            fd.replace("tIPv4", "tunknown"),
            fd.replace("tPIPE", "tunknown"),
            fd.trim_end().to_string(),
            "p12\nfcwd\ntDIR\n".into(),
        ] {
            assert!(no_established_tcp(&bad, 12).is_none());
        }
        let addr: SocketAddr = "127.0.0.1:4100".parse().unwrap();
        let client: SocketAddr = "127.0.0.1:4200".parse().unwrap();
        for (outgoing, incoming) in [(true, false), (false, true), (true, true), (false, false)] {
            let mut all = super::super::owners::Connections::default();
            all.add(addr, 9, addr, None).unwrap();
            if outgoing {
                all.add(addr, 12, client, Some(addr)).unwrap();
            }
            if incoming {
                all.add(addr, 9, addr, Some(client)).unwrap();
            }
            assert_eq!(
                all.complete(9).map(|owners| owners.contains(&12)),
                (outgoing == incoming).then_some(outgoing)
            );
        }
    }

    #[test]
    fn agy_p4_t05_status() {
        assert!(parse_status(
            STATUS,
            Path::new("/test/agy"),
            &semver::Version::new(1, 6, 1)
        )
        .is_some());
        for bad in [
            "Status: inactive".into(),
            STATUS.replace("local", "remote"),
            STATUS.replace("127.0.0.1", "192.0.2.1"),
            STATUS.replace("1.6.1", "1.5.32"),
            STATUS.replace("/test/", "/other/"),
            format!("{STATUS}PID: 41\n"),
        ] {
            assert!(
                parse_status(&bad, Path::new("/test/agy"), &semver::Version::new(1, 6, 1))
                    .is_none()
            );
        }
    }
    #[test]
    fn agy_p4_t05_reverse() {
        let v="p12\nf4\ntIPv4\nPTCP\nn127.0.0.1:52001->127.0.0.1:4400\nTST=ESTABLISHED\nTQR=0\nTQS=0\n";
        let s = "p40\nf5\ntIPv4\nPTCP\nn127.0.0.1:4400->127.0.0.1:52001\nTST=ESTABLISHED\n";
        let addr = "127.0.0.1:4400".parse().unwrap();
        let check = |a: &str, b: &str| paired(a, b, 12, 40, addr);
        assert!(check(v, s).is_some());
        let more = |text: &str| {
            format!(
                "{text}{}",
                text.split_once('\n')
                    .unwrap()
                    .1
                    .replace("52001", "52002")
                    .replace("f4", "f6")
                    .replace("f5", "f7")
            )
        };
        assert_eq!(check(&more(v), &more(s)).unwrap().len(), 2);
        assert!(check(&more(v), s).is_none());
        let ipv6 = |text: &str| text.replace("127.0.0.1", "[::1]").replace("IPv4", "IPv6");
        assert!(paired(&ipv6(v), &ipv6(s), 12, 40, "[::1]:4400".parse().unwrap()).is_some());
        for bad in [
            s.replace("52001", "52002"),
            s.replace("p40", "p41"),
            s.replace("IPv4", "IPv6"),
            s.replace("ESTABLISHED", "LISTEN"),
            s.replace("127.0.0.1", "127.0.0.2"),
            String::new(),
        ] {
            assert!(check(v, &bad).is_none());
        }
        assert!(check(&v.replace("p12", "p13"), s).is_none());
    }
}

#[test]
fn agy_p4_t05_same_sid_windows_and_restart() {
    let a = Observation {
        peer: Peer {
            facts: Default::default(),
            binding: crate::services::antigravity_control::peer::PeerBinding::fixture(),
            view: ProcessKey { pid: 10, born: 1 },
            service: ProcessKey { pid: 40, born: 2 },
            root: "same".into(),
            cwd: "/test".into(),
        },
        dir: (1, 2),
        order: 30,
        pairs: BTreeSet::from(["127.0.0.1:52001".parse().unwrap()]),
    };
    assert!(a.clone().confirm(&a).is_some());
    let mut reconnected = a.clone();
    reconnected.peer.service.born = 31;
    assert!(reconnected.clone().confirm(&reconnected).is_none());
    reconnected.order = 31;
    assert!(reconnected.clone().confirm(&reconnected).is_none());
    reconnected.order = 32;
    assert!(reconnected.clone().confirm(&reconnected).is_some());
    // 普通状态行刷新（order 前进）保持同一服务归属；倒退的 order 为迟到旧帧，拒绝。
    let mut refreshed = a.clone();
    refreshed.order += 1;
    assert!(a.clone().confirm(&refreshed).is_some());
    for change in 0..8 {
        let mut b = a.clone();
        match change {
            0 => b.peer.view.pid += 1,
            1 => b.peer.view.born += 1,
            2 => b.peer.service.pid += 1,
            3 => b.peer.service.born += 1,
            4 => b.order -= 1,
            5 => b.dir.1 += 1,
            6 => b.peer.root = "other".into(),
            _ => b.pairs = BTreeSet::from(["127.0.0.1:52002".parse().unwrap()]),
        }
        assert!(a.clone().confirm(&b).is_none());
    }
}

#[test]
fn agy_p4_t05_version_contract() {
    let raw="Status: running\nPID: 40\nAddress: http://127.0.0.1:4400\nMode: local\nVersion: 1.7.0\nExecutable: /test/agy\n";
    let matches = |text: &str, minor| {
        parse_status(
            text,
            Path::new("/test/agy"),
            &semver::Version::new(1, minor, 0),
        )
        .is_some()
    };
    assert!(matches(raw, 7));
    assert!(!matches(raw, 6));
    assert!(!matches(&raw.replace("Address:", "Endpoint:"), 7));
}

#[test]
fn agy_p4_t05_default_status_root() {
    let cmd = status_command(
        Path::new("/test/agy"),
        &super::ConfigRoot::current().unwrap(),
    )
    .unwrap();
    let cmd = cmd.as_std();
    assert_eq!(cmd.get_args().collect::<Vec<_>>(), ["server", "status"]);
    for key in [
        "ANTIGRAVITY_APP_DATA_DIR",
        "ANTIGRAVITY_GEMINI_DIR",
        "GEMINI_HOME",
    ] {
        assert!(
            cmd.get_envs()
                .any(|(name, value)| name == key && value == std::env::var_os(key).as_deref()),
            "{key}"
        );
    }
}

/// 同一次按端口限定的快照必须看见监听端和每条已建立连接的两侧。
pub(super) async fn connections_at(addr: SocketAddr) -> Option<super::owners::Connections> {
    let mut cmd = Command::new("/usr/sbin/lsof");
    cmd.args([
        "-nP",
        &format!("-iTCP:{}", addr.port()),
        "-sTCP:LISTEN,ESTABLISHED",
        "-FpfnT",
    ]);
    let raw = output(cmd).await?;
    let mut all = super::owners::Connections::default();
    let mut pid = None;
    let mut name = None;
    let mut state = None;
    let mut fd = false;
    for line in raw.lines().chain(["f"]) {
        if line.starts_with(['p', 'f']) {
            if fd {
                let endpoint: &str = name.take()?;
                let (local, remote) = match state.take()? {
                    "LISTEN" => (endpoint.parse().ok()?, None),
                    "ESTABLISHED" => {
                        let (local, remote) = endpoint.split_once("->")?;
                        (local.parse().ok()?, Some(remote.parse().ok()?))
                    }
                    _ => return None,
                };
                all.add(addr, pid?, local, remote)?;
            }
            if let Some(id) = line.strip_prefix('p') {
                pid = Some(id.parse().ok()?);
                fd = false;
            } else {
                fd = true;
            }
        } else if let Some(n) = line.strip_prefix('n') {
            if !fd || name.replace(n).is_some() {
                return None;
            }
        } else if let Some(st) = line.strip_prefix("TST=") {
            if !fd || state.replace(st).is_some() {
                return None;
            }
        } else if !line.starts_with('T') {
            return None;
        }
    }
    Some(all)
}
