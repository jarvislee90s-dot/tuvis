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
pub(crate) use native::{established_clients, mapped, previous_path};
#[cfg(windows)]
pub(crate) use native::{independent_window, inspect, listener_owned};

#[cfg(windows)]
mod native {
    use super::super::{
        recheck_service, same_birth, InspectionError, Peer, ProcessKey, ServiceProbe, Status,
    };
    use super::{paired, tcp_table};
    use crate::monitor::hook_listener::cli_root::{workspace_id, DirectoryId};
    use crate::monitor::{
        antigravity::statusline::{live_view, ViewFrame},
        hook_listener::{default_events_dir, view},
    };
    use crate::services::antigravity_quota::VerifiedCli;
    use std::{net::SocketAddr, os::windows::io::OwnedHandle, path::Path};
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

    struct Pinned {
        handle: OwnedHandle,
        key: ProcessKey,
    }

    impl Pinned {
        fn open(pid: u32, cli: &VerifiedCli) -> Option<Self> {
            use std::os::windows::io::FromRawHandle;
            use windows::Win32::System::Threading::{
                OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_VM_READ,
            };
            // SAFETY: 只读主映像映射，句柄一直保留到两次观察与服务代际核实完毕。
            let handle = unsafe {
                let h = OpenProcess(
                    PROCESS_QUERY_INFORMATION | PROCESS_VM_READ | PROCESS_SYNCHRONIZE,
                    false,
                    pid,
                )
                .ok()?;
                OwnedHandle::from_raw_handle(h.0)
            };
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
            if !super::same_executable(cli.path.to_str()?, p.exe.to_str()?)
                || !mapped_main(self.key.pid, cli, &self.handle)
                || p.born != self.key.born
                || !cli.still_current()
            {
                return None;
            }
            let born = view::process_birth(&self.handle, self.key.pid)?;
            same_birth(p.pid, born, self.key.pid, self.key.born).then_some(())
        }
    }

    fn current(
        frame: &ViewFrame,
        cwd: &Path,
        cli: &VerifiedCli,
        window: &Pinned,
    ) -> Option<DirectoryId> {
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
        let actual = live_view(&default_events_dir(), frame.pid, view::seconds(frame.born))?;
        let actual_dir = sys.process(id)?.cwd()?;
        let workspace = workspace_id(cwd)?;
        if workspace_id(actual_dir)? != workspace
            || actual_dir.canonicalize().ok()? != cwd.canonicalize().ok()?
            || !actual.same_window(frame)
            || actual.order < frame.order
        {
            return None;
        }
        window.check(cli)?;
        Some(workspace)
    }

    pub(crate) async fn independent_window(
        frame: &ViewFrame,
        cwd: &Path,
        cli: &VerifiedCli,
    ) -> Option<()> {
        let window = Pinned::open(frame.pid, cli)?;
        let workspace = current(frame, cwd, cli, &window)?;
        for _ in 0..2 {
            if tcp_table::connections(tcp_table::Selection::Established)?
                .iter()
                .any(|r| r.pid == frame.pid)
                || current(frame, cwd, cli, &window)? != workspace
            {
                return None;
            }
        }
        Some(())
    }

    pub(crate) async fn inspect(
        frame: &ViewFrame,
        cwd: &Path,
        cli: &VerifiedCli,
        first: &Status,
    ) -> Result<(Peer, Option<u32>), InspectionError> {
        use InspectionError::{Service, Window};
        let window = Pinned::open(frame.pid, cli).ok_or(Window)?;
        let workspace = current(frame, cwd, cli, &window).ok_or(Window)?;
        let service_image = VerifiedCli::pin(first.mapped_path.clone())
            .map_err(|_| Service(ServiceProbe::Malformed))?;
        if service_image.stamp != first.mapped_stamp {
            return Err(Service(ServiceProbe::Malformed));
        }
        let service =
            Pinned::open(first.pid, &service_image).ok_or(Service(ServiceProbe::Malformed))?;
        if service.key.born != first.born {
            return Err(Service(ServiceProbe::Changed));
        }
        let observe = |announcement: &Status| {
            let rows = tcp_table::connections(tcp_table::Selection::Established)?;
            let pairs = if rows
                .iter()
                .any(|r| r.pid == frame.pid && r.remote == announcement.addr)
            {
                paired(&rows, frame.pid, announcement.pid, announcement.addr)?
            } else {
                // 同一表里任何单边记录都不能解释成“没有连接”。监听独立按原始状态读取。
                let mut all = super::super::owners::Connections::default();
                for row in tcp_table::connections(tcp_table::Selection::Listeners)? {
                    all.add(announcement.addr, row.pid, row.local, None)?;
                }
                for row in rows {
                    all.add(announcement.addr, row.pid, row.local, Some(row.remote))?;
                }
                all.complete(announcement.pid)?;
                std::collections::BTreeSet::new()
            };
            if current(frame, cwd, cli, &window)? != workspace || !announcement.config.is_current()
            {
                return None;
            }
            service.check(&service_image)?;
            Some(pairs)
        };
        let before = observe(first).ok_or(Window)?;
        let mut binding = first.binding(cli).ok_or(Window)?;
        binding.workspace_id = Some(workspace);
        let initial = Peer {
            facts: Default::default(),
            binding,
            view: window.key.clone(),
            service: service.key.clone(),
            root: frame.frame.conversation_id.clone(),
            cwd: cwd.to_owned(),
        };
        let peer = super::super::inspect_contract(initial, cli, &service_image, frame.order)
            .await
            .ok_or(Service(ServiceProbe::Malformed))?;
        let active_turns = recheck_service(cli, first).await?;
        if before != observe(first).ok_or(Window)? {
            return Err(Window);
        }
        if !super::super::still_observed(first) {
            return Err(Service(ServiceProbe::Changed));
        }
        if !peer.accepts_order(frame.order) {
            return Err(if before.is_empty() {
                Window
            } else {
                InspectionError::OldFrame
            });
        }
        if before.is_empty() {
            return Err(InspectionError::Disconnected);
        }
        Ok((peer, active_turns))
    }

    pub(crate) async fn listener_owned(pid: u32, addr: SocketAddr) -> Option<()> {
        let rows = tcp_table::connections(tcp_table::Selection::Listeners)?;
        let mut matches = rows.iter().filter(|r| r.local == addr);
        (matches.next()?.pid == pid && matches.next().is_none()).then_some(())
    }

    // ---- R5 Task 02：健康检查所需的只读平台证据 ----

    fn mapped_main(pid: u32, cli: &VerifiedCli, process: &OwnedHandle) -> bool {
        use std::os::windows::io::FromRawHandle;
        use windows::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Module32FirstW, MODULEENTRY32W, TH32CS_SNAPMODULE,
        };
        let mut module = MODULEENTRY32W {
            dwSize: std::mem::size_of::<MODULEENTRY32W>() as u32,
            ..Default::default()
        };
        // SAFETY: 快照由 OwnedHandle 独占，主映像条目写入完整结构。
        unsafe {
            let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPMODULE, pid) else {
                return false;
            };
            let _owner = OwnedHandle::from_raw_handle(snapshot.0);
            if Module32FirstW(snapshot, &mut module).is_err() || module.th32ProcessID != pid {
                return false;
            }
        }
        let Some(end) = module.szExePath.iter().position(|c| *c == 0) else {
            return false;
        };
        let Ok(path) = String::from_utf16(&module.szExePath[..end]) else {
            return false;
        };
        cli.path
            .to_str()
            .is_some_and(|expected| super::same_executable(expected, &path))
            && cli.matches_mapping(process, module.modBaseAddr.cast())
    }

    pub(crate) async fn previous_path(
        _: u32,
        exe: &Path,
        cli: &VerifiedCli,
    ) -> Option<std::path::PathBuf> {
        let path = cli.path.with_file_name(exe.file_name()?);
        (crate::services::antigravity_quota::previous_candidate(&cli.path, &path)
            && super::same_executable(path.to_str()?, exe.to_str()?))
        .then_some(path)
    }

    pub(crate) async fn mapped(pid: u32, cli: &VerifiedCli) -> Option<()> {
        Pinned::open(pid, cli).map(|_| ())
    }

    pub(crate) async fn established_clients(
        service_pid: u32,
        addr: SocketAddr,
        exclude: Option<u32>,
    ) -> Option<u32> {
        let rows = tcp_table::connections(tcp_table::Selection::Established)?;
        let own = match exclude {
            Some(pid) => paired(&rows, pid, service_pid, addr)?,
            None => Default::default(),
        };
        u32::try_from(
            rows.iter()
                .filter(|r| {
                    r.pid == service_pid
                        && r.local == addr
                        && r.remote.port() != 0
                        && !own.contains(&r.remote)
                })
                .count(),
        )
        .ok()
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

#[test]
fn agy_r6_t05_listener_selection_is_separate() {
    use tcp_table::Selection::*;
    for (established, listen) in [(true, false), (false, true), (false, false)] {
        assert_eq!(Established.accepts(established, listen), established);
        assert_eq!(
            WithListeners.accepts(established, listen),
            established || listen
        );
        assert_eq!(Listeners.accepts(established, listen), listen);
    }
}

#[cfg(windows)]
pub(super) async fn connections_at(addr: SocketAddr) -> Option<super::owners::Connections> {
    let mut all = super::owners::Connections::default();
    // Win32 的监听行 remote 字段无定义，按原始状态分别取表，不能从远端端口猜。
    for row in tcp_table::connections(tcp_table::Selection::Listeners)? {
        all.add(addr, row.pid, row.local, None)?;
    }
    for row in tcp_table::connections(tcp_table::Selection::Established)? {
        all.add(addr, row.pid, row.local, Some(row.remote))?;
    }
    Some(all)
}
