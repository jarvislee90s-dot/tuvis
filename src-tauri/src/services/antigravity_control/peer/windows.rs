//! Windows 只读候选。仅核对公告明确声明的本机 TCP 服务，不推断其他传输。
use std::{collections::BTreeSet, net::SocketAddr};

// 与 OpenCode 共用 Win32 表读取器，不复用其准入规则。
#[path = "../../opencode_native/windows_tcp_table.rs"]
mod tcp_table;

#[derive(Clone, Copy)]
struct Connection {
    local: SocketAddr,
    remote: SocketAddr,
    pid: u32,
}

fn paired(
    rows: &[Connection],
    pid: u32,
    server: u32,
    addr: SocketAddr,
) -> Option<BTreeSet<SocketAddr>> {
    if pid == 0 || server == 0 || pid == server || !addr.ip().is_loopback() || addr.port() == 0 {
        return None;
    }
    // 读取器已按原始状态剔除 LISTEN，仍拒绝不完整的端点。
    let mut clients = BTreeSet::new();
    let mut accepted = BTreeSet::new();
    for row in rows {
        if row.remote == addr && row.pid == pid {
            if !row.local.ip().is_loopback()
                || row.local.port() == 0
                || row.local == addr
                || row.local.is_ipv4() != addr.is_ipv4()
            {
                return None;
            }
            clients.insert(row.local);
        }
        if row.local == addr && row.remote.port() != 0 {
            if row.pid != server {
                return None;
            }
            accepted.insert(row.remote);
        }
    }
    if clients.is_empty()
        || !clients.is_subset(&accepted)
        || rows
            .iter()
            .any(|r| r.remote == addr && clients.contains(&r.local) && r.pid != pid)
    {
        return None;
    }
    Some(clients)
}

#[cfg(windows)]
pub(crate) use native::resolve;

#[cfg(windows)]
mod native {
    use super::super::{same_birth, status, Peer, ProcessKey, Status};
    use super::{paired, tcp_table};
    use crate::monitor::{
        antigravity::statusline::{live_view, ViewFrame},
        hook_listener::{default_events_dir, view},
    };
    use crate::services::antigravity_quota::{cli_version, signed_program, VerifiedCli};
    use std::{os::windows::io::OwnedHandle, path::Path, time::Duration};
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

    struct Pinned {
        handle: OwnedHandle,
        key: ProcessKey,
    }

    impl Pinned {
        fn open(pid: u32, cli: &VerifiedCli) -> Option<Self> {
            let handle = view::pin_process(pid)?;
            let p = view::process(pid)?;
            let pin = Self {
                handle,
                key: ProcessKey { pid, born: p.born },
            };
            pin.check(cli)?;
            Some(pin)
        }

        fn check(&self, cli: &VerifiedCli) -> Option<()> {
            let p = view::process(self.key.pid)?;
            if p.exe.canonicalize().ok()? != cli.path
                || p.born != self.key.born
                || !cli.still_current()
            {
                return None;
            }
            let born = view::process_birth(&self.handle, self.key.pid)?;
            same_birth(p.pid, born, self.key.pid, self.key.born).then_some(())
        }
    }

    fn current(frame: &ViewFrame, cwd: &Path, cli: &VerifiedCli, window: &Pinned) -> Option<()> {
        if !same_birth(window.key.pid, window.key.born, frame.pid, frame.born)
            || !cwd.is_absolute()
            || !cwd.is_dir()
        {
            return None;
        }
        let mut sys = System::new();
        let id = Pid::from_u32(frame.pid);
        sys.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[id]),
            true,
            ProcessRefreshKind::nothing().with_cwd(UpdateKind::Always),
        );
        if sys.process(id)?.cwd()?.canonicalize().ok()? != cwd.canonicalize().ok()?
            || &live_view(&default_events_dir(), frame.pid, view::seconds(frame.born))? != frame
        {
            return None;
        }
        window.check(cli)
    }

    async fn inspect(frame: &ViewFrame, cwd: &Path) -> Option<Peer> {
        let cli = signed_program().await.ok()?;
        let window = Pinned::open(frame.pid, &cli)?;
        current(frame, cwd, &cli, &window)?;
        let version = cli_version(&cli.path).await.ok()?;
        let first = status(&cli, &version).await?;
        let service = Pinned::open(first.pid, &cli)?;
        let observe = |announcement: &Status| {
            let pairs = paired(
                &tcp_table::connections(tcp_table::Selection::Established)?,
                frame.pid,
                announcement.pid,
                announcement.addr,
            )?;
            current(frame, cwd, &cli, &window)?;
            service.check(&cli)?;
            Some(pairs)
        };
        let before = observe(&first)?;
        let second = status(&cli, &version).await?;
        if first != second || before != observe(&second)? {
            return None;
        }
        let peer = Peer {
            view: window.key,
            service: service.key,
            root: frame.frame.conversation_id.clone(),
            cwd: cwd.to_owned(),
        };
        peer.accepts_order(frame.order).then_some(peer)
    }

    pub(crate) async fn resolve(frame: &ViewFrame, cwd: &Path) -> Result<Peer, &'static str> {
        static BUSY: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let _guard = BUSY.try_lock().map_err(|_| "peer_busy")?;
        tokio::time::timeout(Duration::from_secs(8), inspect(frame, cwd))
            .await
            .ok()
            .flatten()
            .ok_or("peer_unverified")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn row(pid: u32, local: u16, remote: u16) -> Connection {
        Connection {
            pid,
            local: ([127, 0, 0, 1], local).into(),
            remote: ([127, 0, 0, 1], remote).into(),
        }
    }

    #[test]
    fn agy_p4_t06_two_tabs_and_terminal() {
        let addr = row(40, 4100, 0).local;
        let rows = [
            row(11, 101, 4100),
            row(40, 4100, 101),
            row(12, 102, 4100),
            row(40, 4100, 102),
            row(11, 103, 4100),
            row(40, 4100, 103),
            row(40, 4100, 0),
        ];
        assert_eq!(
            paired(&rows, 11, 40, addr),
            Some([rows[0].local, rows[4].local].into())
        );
        assert_eq!(paired(&rows, 12, 40, addr), Some([rows[2].local].into()));
        assert!(paired(&rows, 1, 40, addr).is_none());
        assert!(paired(&rows, 11, 11, addr).is_none());
        assert!(paired(&rows, 11, 41, addr).is_none());
    }

    #[test]
    fn agy_p4_t06_reject_missing_conflicting_or_wrong_family() {
        let client = row(11, 101, 4100);
        let server = row(40, 4100, 101);
        let check = |rows: &[Connection]| paired(rows, 11, 40, server.local);
        assert!(check(&[client, row(40, 4100, 0)]).is_none());
        assert!(check(&[client, row(40, 4100, 102)]).is_none());
        assert!(check(&[client, server, row(41, 4100, 101)]).is_none());
        assert!(check(&[client, server, row(12, 101, 4100)]).is_none());
        let v6 = "[::1]:101".parse().unwrap();
        assert!(check(&[
            Connection {
                local: v6,
                ..client
            },
            Connection {
                remote: v6,
                ..server
            }
        ])
        .is_none());
        assert!(check(&[client, server, row(11, 102, 4100)]).is_none());
    }
}

// 默认安装路径经 canonicalize 带扩展前缀，官方公告可能用普通盘符。
// 仅比较本地文本，不打开公告给出的路径，也不折叠大小写或父目录。
pub(super) fn same_executable(expected: &str, announced: &str) -> bool {
    if expected == announced {
        return true;
    }
    let Some(dos) = expected.strip_prefix(r"\\?\") else {
        return false;
    };
    let bytes = dos.as_bytes();
    bytes.first().is_some_and(u8::is_ascii_alphabetic)
        && bytes.get(1..3) == Some(b":\\")
        && dos.replace('/', "\\") == announced
}

#[cfg(test)]
#[test]
fn agy_p4_t06_executable() {
    let pinned = r"\\?\C:\local\agy/bin/agy.exe";
    assert!(same_executable(pinned, r"C:\local\agy\bin\agy.exe"));
    assert!(!same_executable(pinned, r"D:\local\agy\bin\agy.exe"));
    assert!(!same_executable(pinned, r"C:\local\agy\bin\..\bin\agy.exe"));
    assert!(!same_executable(pinned, r"\\host\share\agy.exe"));
}

#[test]
fn agy_p4_t06_listen_residue() {
    assert!(tcp_table::Selection::WithListeners.accepts(false, true));
    assert!(!tcp_table::Selection::WithListeners.accepts(false, false));
    let a = Connection {
        pid: 11,
        local: ([127, 0, 0, 1], 101).into(),
        remote: ([127, 0, 0, 1], 4100).into(),
    };
    let b = Connection {
        pid: 40,
        local: a.remote,
        remote: a.local,
    };
    for (outgoing, incoming) in [(true, false), (false, true), (false, false), (true, true)] {
        let rows: Vec<_> = [(outgoing, a), (incoming, b)]
            .into_iter()
            .filter(|(established, _)| {
                tcp_table::Selection::Established.accepts(*established, !*established)
            })
            .map(|(_, row)| row)
            .collect();
        assert_eq!(
            paired(&rows, 11, 40, a.remote).is_some(),
            outgoing && incoming
        );
    }
}
