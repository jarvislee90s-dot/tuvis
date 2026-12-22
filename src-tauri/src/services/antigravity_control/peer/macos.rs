//! 只读、按需核实。结果只描述本次观察，不授予派发资格。
use super::{output, status, Status};
#[cfg(test)]
use super::{parse_status, status_command};
use super::{Peer, ProcessKey};
use crate::monitor::{
    antigravity::statusline::{live_view, ViewFrame},
    hook_listener::{default_events_dir, view},
};
use crate::services::antigravity_quota::{cli_version, signed_program, VerifiedCli};
use std::{
    collections::BTreeSet, net::SocketAddr, os::unix::fs::MetadataExt, path::Path, time::Duration,
};
use tokio::process::Command;

// 每个 f 段独立，不能把上一条的状态或地址带进下一条。
fn connections(raw: &str, pid: u32) -> Option<BTreeSet<(SocketAddr, SocketAddr)>> {
    let mut lines = raw.lines();
    if lines.next()? != format!("p{pid}") {
        return None;
    }
    let mut out = BTreeSet::new();
    let mut family = None;
    let mut tcp = false;
    let mut endpoints = None;
    let mut established = false;
    let mut fd = false;
    for line in lines.chain(["f"]) {
        let (tag, value) = line.split_at_checked(1)?;
        match tag {
            "f" => {
                if fd && established && tcp {
                    let (a, b): (SocketAddr, SocketAddr) = endpoints?;
                    if a.is_ipv4() == b.is_ipv4()
                        && family == Some(if a.is_ipv4() { "IPv4" } else { "IPv6" })
                        && a.ip().is_loopback()
                        && b.ip().is_loopback()
                        && a.port() != 0
                        && b.port() != 0
                        && a != b
                    {
                        out.insert((a, b));
                    }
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
    Some(out)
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

fn workspace(pid: u32, path: &Path) -> Option<(u64, u64)> {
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
    if &actual != frame
        || p.born != frame.born
        || p.exe.canonicalize().ok()? != cli.path
        || !cli.still_current()
    {
        return None;
    }
    workspace(frame.pid, cwd)
}

async fn sockets(pid: u32) -> Option<String> {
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
        (&self == after && self.peer.accepts_order(self.order)).then_some(self.peer)
    }
}

// 路径相同仍可能是升级前的进程。限定 PID 和 txt，并让 lsof 按文件身份匹配。
async fn mapped(pid: u32, cli: &VerifiedCli) -> Option<()> {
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
    if service.pid == frame.pid || service.exe.canonicalize().ok()? != cli.path {
        return None;
    }
    let (v, s) = tokio::join!(mapped(frame.pid, cli), mapped(service.pid, cli));
    v?;
    s?;
    let (a, b) = tokio::join!(sockets(frame.pid), sockets(service.pid));
    let pairs = paired(&a?, &b?, frame.pid, service.pid, announcement.addr)?;
    if view::process(service.pid)? != service || current(frame, cwd, cli)? != dir {
        return None;
    }
    Some(Observation {
        order: frame.order,
        peer: Peer {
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

async fn resolve_with_status(
    frame: &ViewFrame,
    cwd: &Path,
    cli: &VerifiedCli,
    first: Status,
    again: impl std::future::Future<Output = Option<Status>>,
) -> Option<Peer> {
    let before = observe(frame, cwd, cli, &first).await?;
    if again.await? != first {
        return None;
    }
    let after = observe(frame, cwd, cli, &first).await?;
    before.confirm(&after)
}

pub(crate) async fn resolve(frame: &ViewFrame, cwd: &Path) -> Result<Peer, &'static str> {
    // 请求时只知道窗口，尚无服务代际。即使窗口帧相同，重叠请求也可能跨过
    // 服务重启，故只容许一个核验在途，明确返回忙态，不共享或缓存结果。
    static BUSY: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = BUSY.try_lock().map_err(|_| "peer_busy")?;
    tokio::time::timeout(Duration::from_secs(8), async {
        let cli = signed_program().await.ok()?;
        let dir = current(frame, cwd, &cli)?;
        let version = cli_version(&cli.path).await.ok()?;
        let first = status(&cli, &version).await?;
        if current(frame, cwd, &cli)? != dir {
            return None;
        }
        resolve_with_status(frame, cwd, &cli, first, status(&cli, &version)).await
    })
    .await
    .ok()
    .flatten()
    .ok_or("peer_unverified")
}
#[cfg(test)]
mod tests {
    use super::*;
    const STATUS:&str="Status: running\nPID: 40\nAddress: http://127.0.0.1:4400\nMode: local\nVersion: 1.6.1\nBinary ID: ignored\nExecutable: /test/agy\nLog: ignored\nAuth: ignored\nActive turns: 0\n";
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
    for change in 0..8 {
        let mut b = a.clone();
        match change {
            0 => b.peer.view.pid += 1,
            1 => b.peer.view.born += 1,
            2 => b.peer.service.pid += 1,
            3 => b.peer.service.born += 1,
            4 => b.order += 1,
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
    let cmd = status_command(Path::new("/test/agy")).unwrap();
    let cmd = cmd.as_std();
    assert_eq!(cmd.get_args().collect::<Vec<_>>(), ["server", "status"]);
    for key in [
        "ANTIGRAVITY_APP_DATA_DIR",
        "ANTIGRAVITY_GEMINI_DIR",
        "GEMINI_HOME",
    ] {
        assert!(
            cmd.get_envs()
                .any(|(name, value)| name == key && value.is_none()),
            "{key}"
        );
    }
}
