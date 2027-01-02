//! macOS 内核 TCP 连接枚举与 P0-1 完整性优先物理归属原语。
//!
//! 设计纪律：
//! - 依赖 `macos_libproc.c`（macOS SDK 官方头文件）读取 `PROC_PIDLISTFDS` / `PROC_PIDFDSOCKETINFO`。
//! - 严格遵循 P0-1：`tui_pid` 的**每一条**回环 `ESTABLISHED` 出向连接都必须唯一解析到存活对端；
//!   缓冲区截断、FD 查询异常、权限拒绝导致存在未解析出向、多对端歧义或采样前后微秒代际变化，
//!   一律 fail-closed 返回 `None`。
//! - `hint_pids` 仅用于优先加速探测，绝不作为过滤条件跳过未知对端。
//! - **扫描预算硬纪律**：严禁在 `src-tauri/src/monitor/` 或任何 3 秒空闲轮询循环中调用本模块。

#![cfg(target_os = "macos")]

use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;

use super::macos_process::{
    process_creation_status, process_executable_path, sha256_file_hex, ProcessCreationStatus,
    ProcessFactPrecision, TUVIS_STATUS_NO_SUCH_PROC, TUVIS_STATUS_OK, TUVIS_STATUS_PERMISSION,
};
use super::peer_target::{
    classify_proxy_outgoing, extract_outgoing_loopback, is_loopback_nonzero,
    is_loopback_reachable_listener, is_opencode_executable_name, matches_listen_endpoint,
    normalize_addr, select_established_peer, select_established_peer_with_proxy_exemption,
    Connection, Peer, PeerClass, PeerRejectReason, PeerSelectionOutcome, ProxyForwardCheck,
};

/// 与 `<sys/proc_info.h>` 的 `TSI_S_LISTEN` / `TSI_S_ESTABLISHED` 一致。
const TSI_S_LISTEN: u8 = 1;
const TSI_S_ESTABLISHED: u8 = 4;

/// 缓冲扩容与重试上限（每次翻倍，12 次足以从初始容量触达 `MAX_*_CAP`）。
const INITIAL_PID_CAP: usize = 1024;
const MAX_PID_CAP: usize = 65_536;
const INITIAL_SOCK_CAP: usize = 128;
const MAX_SOCK_CAP: usize = 65_536;
const RETRY_LIMIT: usize = 12;
/// 单个候选 PID 偶发 `Incomplete`（并发 FD 抖动）时的短退避重试上限。
const INCOMPLETE_RETRY_LIMIT: usize = 2;
const INCOMPLETE_RETRY_BACKOFF: Duration = Duration::from_millis(10);

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct TuvisTcpRow {
    family: u8,
    state: u8,
    local_port: u16,
    remote_port: u16,
    reserved: u16,
    local_addr: [u8; 16],
    remote_addr: [u8; 16],
}

extern "C" {
    fn tuvis_proc_list_all_pids(
        buf: *mut u32,
        cap: u32,
        out_count: *mut u32,
        out_truncated: *mut u32,
    ) -> i32;

    fn tuvis_proc_list_tcp_sockets(
        pid: u32,
        buf: *mut TuvisTcpRow,
        cap: u32,
        out_count: *mut u32,
        out_truncated: *mut u32,
        out_fd_errors: *mut u32,
    ) -> i32;
}

/// 复用跨平台共享 `peer_target::Connection`（LISTEN 行的 `remote.port() == 0`）。
pub(crate) type TcpConnectionRow = Connection;

/// 单次或全局 TCP 枚举快照（供完整性核验与单测使用）。
#[allow(dead_code)] // WP-2 抽离共享 peer_target.rs 时复用
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TcpTableSnapshot {
    pub rows: Vec<TcpConnectionRow>,
    pub complete: bool,
    pub fd_errors: usize,
}

enum PidSocketScan {
    Complete(Vec<TcpConnectionRow>),
    NoSuchProcess,
    PermissionDenied,
    Incomplete,
}

fn decode_row(pid: u32, raw: TuvisTcpRow) -> Option<TcpConnectionRow> {
    let local_ip = match raw.family {
        4 => IpAddr::V4(Ipv4Addr::new(
            raw.local_addr[0],
            raw.local_addr[1],
            raw.local_addr[2],
            raw.local_addr[3],
        )),
        6 => IpAddr::V6(Ipv6Addr::from(raw.local_addr)),
        _ => return None,
    };
    let remote_ip = match raw.family {
        4 => IpAddr::V4(Ipv4Addr::new(
            raw.remote_addr[0],
            raw.remote_addr[1],
            raw.remote_addr[2],
            raw.remote_addr[3],
        )),
        6 => IpAddr::V6(Ipv6Addr::from(raw.remote_addr)),
        _ => return None,
    };
    let local = normalize_addr(SocketAddr::new(local_ip, raw.local_port));
    let remote = match raw.state {
        TSI_S_LISTEN => {
            // 统一以 remote.port() == 0 表示 LISTEN 行，与 windows_target.rs 对齐。
            let unspec = match remote_ip {
                IpAddr::V4(_) => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
                IpAddr::V6(_) => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
            };
            SocketAddr::new(unspec, 0)
        }
        TSI_S_ESTABLISHED => normalize_addr(SocketAddr::new(remote_ip, raw.remote_port)),
        _ => return None,
    };
    Some(TcpConnectionRow { local, remote, pid })
}

/// 枚举单个进程的完整 TCP LISTEN/ESTABLISHED 集合（截断自动扩容重试，仍截断或 `fd_errors > 0` 则判不完整）。
fn scan_pid_tcp_sockets(pid: u32) -> PidSocketScan {
    let mut cap = INITIAL_SOCK_CAP;
    for _ in 0..RETRY_LIMIT {
        if cap > MAX_SOCK_CAP {
            return PidSocketScan::Incomplete;
        }
        let mut buf = vec![TuvisTcpRow::default(); cap];
        let mut out_count: u32 = 0;
        let mut out_truncated: u32 = 0;
        let mut out_fd_errors: u32 = 0;
        // SAFETY: `buf` 具有 `cap` 个可写元素，输出标量均有效且不越界。
        let status = unsafe {
            tuvis_proc_list_tcp_sockets(
                pid,
                buf.as_mut_ptr(),
                cap as u32,
                &mut out_count,
                &mut out_truncated,
                &mut out_fd_errors,
            )
        };
        match status {
            TUVIS_STATUS_NO_SUCH_PROC => return PidSocketScan::NoSuchProcess,
            TUVIS_STATUS_PERMISSION => return PidSocketScan::PermissionDenied,
            TUVIS_STATUS_OK => {
                if out_truncated != 0 {
                    if cap >= MAX_SOCK_CAP {
                        return PidSocketScan::Incomplete;
                    }
                    cap = cap.saturating_mul(2).min(MAX_SOCK_CAP);
                    continue;
                }
                if out_fd_errors != 0 {
                    return PidSocketScan::Incomplete;
                }
                let count = out_count as usize;
                if count > buf.len() {
                    return PidSocketScan::Incomplete;
                }
                let mut rows = Vec::with_capacity(count);
                for raw in &buf[..count] {
                    if let Some(row) = decode_row(pid, *raw) {
                        rows.push(row);
                    }
                }
                return PidSocketScan::Complete(rows);
            }
            _ => return PidSocketScan::Incomplete,
        }
    }
    PidSocketScan::Incomplete
}

/// 对偶发 `Incomplete` 执行最多 2 次短退避重试，仍不完整则 fail-closed 返回 `Incomplete`。
fn scan_pid_tcp_sockets_with_retry(pid: u32) -> PidSocketScan {
    for attempt in 0..=INCOMPLETE_RETRY_LIMIT {
        let result = scan_pid_tcp_sockets(pid);
        if !matches!(result, PidSocketScan::Incomplete) || attempt == INCOMPLETE_RETRY_LIMIT {
            return result;
        }
        std::thread::sleep(INCOMPLETE_RETRY_BACKOFF);
    }
    PidSocketScan::Incomplete
}

/// 枚举系统全部 PID（截断扩容重试，仍截断直接返回 `None`）。
fn list_all_pids_complete() -> Option<Vec<u32>> {
    let mut est_count: u32 = 0;
    let mut est_truncated: u32 = 0;
    // SAFETY: 空缓冲探测模式仅写出 `est_count` 与 `est_truncated`。
    let est_status = unsafe {
        tuvis_proc_list_all_pids(std::ptr::null_mut(), 0, &mut est_count, &mut est_truncated)
    };
    let mut cap = if est_status == TUVIS_STATUS_OK && est_count > 0 {
        (est_count as usize)
            .saturating_add(128)
            .max(INITIAL_PID_CAP)
    } else {
        INITIAL_PID_CAP
    };

    for _ in 0..RETRY_LIMIT {
        if cap > MAX_PID_CAP {
            return None;
        }
        let mut buf = vec![0u32; cap];
        let mut out_count: u32 = 0;
        let mut out_truncated: u32 = 0;
        // SAFETY: `buf` 具有 `cap` 个可写元素，输出标量均有效。
        let status = unsafe {
            tuvis_proc_list_all_pids(
                buf.as_mut_ptr(),
                cap as u32,
                &mut out_count,
                &mut out_truncated,
            )
        };
        if status != TUVIS_STATUS_OK {
            return None;
        }
        if out_truncated != 0 {
            if cap >= MAX_PID_CAP {
                return None;
            }
            cap = cap.saturating_mul(2).min(MAX_PID_CAP);
            continue;
        }
        let count = out_count as usize;
        if count > buf.len() {
            return None;
        }
        buf.truncate(count);
        return Some(buf);
    }
    None
}

/// 纯函数：委托双端共享 `peer_target::select_established_peer`，并保留 `complete` 截断守卫。
///
/// 要求：
/// 1. `complete` 必须为 `true`；
/// 2. `tui_pid` 至少存在一条回环 `ESTABLISHED` 出向连接（排除自身 `LISTEN` 入站）；
/// 3. **每一条**出向连接都必须在 `rows` 中匹配到唯一存活对端 `(endpoint, pid)`（`pid != 0 && pid != tui_pid`）；
/// 4. 若任一出向连接缺失反向记录、单条出向存在多对端、或不同出向指向不同 `(endpoint, pid)`，一律返回 `None`。
pub(crate) fn select_complete_peer(
    tui_pid: u32,
    rows: &[TcpConnectionRow],
    complete: bool,
) -> Option<(SocketAddr, u32)> {
    if !complete {
        return None;
    }
    let peer: Peer = select_established_peer(tui_pid, rows)?;
    Some((peer.endpoint, peer.pid))
}

/// 纯函数：验证采样前后双代际一致性并执行完整性优先选择（便于纯逻辑单测覆盖换代竞态）。
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn select_complete_peer_with_generations(
    tui_pid: u32,
    tui_before: ProcessFactPrecision,
    tui_after: ProcessFactPrecision,
    peer_before: ProcessFactPrecision,
    peer_after: ProcessFactPrecision,
    rows: &[TcpConnectionRow],
    complete: bool,
) -> Option<(SocketAddr, u32)> {
    let ProcessFactPrecision::Alive(tui_c) = tui_before else {
        return None;
    };
    if tui_after != ProcessFactPrecision::Alive(tui_c) {
        return None;
    }
    let peer = select_complete_peer(tui_pid, rows, complete)?;
    let ProcessFactPrecision::Alive(peer_c) = peer_before else {
        return None;
    };
    if peer_after != ProcessFactPrecision::Alive(peer_c) {
        return None;
    }
    Some(peer)
}

/// 核验单个候选 PID 的创建代际与 TCP 套接字并汇总至 `all_rows` / `listen_rows`。
///
/// 区分跨 UID 权限拒绝 / 进程退出与非预期 `ReadFailure`：仅当确证 `NoSuchProcess` 或
/// `PermissionDenied` 时跳过；`Incomplete` 或非预期 `ReadFailure` 一律 fail-closed 返回 `false`。
fn scan_candidate_pid_rows(
    pid: u32,
    scanned: &mut HashSet<u32>,
    all_rows: &mut Vec<TcpConnectionRow>,
    listen_rows: &mut Vec<(u32, SocketAddr)>,
    peer_creations: &mut HashMap<u32, u64>,
) -> bool {
    if pid == 0 || !scanned.insert(pid) {
        return true;
    }
    let before = match process_creation_status(pid) {
        ProcessCreationStatus::Alive(c) => c,
        ProcessCreationStatus::NoSuchProcess | ProcessCreationStatus::PermissionDenied => {
            return true;
        }
        ProcessCreationStatus::ReadFailure => {
            // 与 socket 扫描交叉核对：仅在确证进程退出或跨 UID 权限拒绝时跳过。
            return matches!(
                scan_pid_tcp_sockets_with_retry(pid),
                PidSocketScan::NoSuchProcess | PidSocketScan::PermissionDenied
            );
        }
    };
    let rows = match scan_pid_tcp_sockets_with_retry(pid) {
        PidSocketScan::Complete(rows) => rows,
        PidSocketScan::NoSuchProcess | PidSocketScan::PermissionDenied => return true,
        PidSocketScan::Incomplete => return false,
    };
    if let Some(&prev) = peer_creations.get(&pid) {
        if prev != before {
            return false;
        }
    } else {
        peer_creations.insert(pid, before);
    }
    for row in &rows {
        if row.remote.port() == 0 && is_loopback_reachable_listener(row.local) {
            listen_rows.push((pid, normalize_addr(row.local)));
        }
    }
    all_rows.extend(rows);
    true
}

/// 同一批反向元组按连接建索引，每窗只看自己的出向及对应反向行。
/// 本证据仅覆盖已实测的直连托管服务，不把单窗的代理豁免扩展到共享操作。
fn shared_direct_rows(
    pids: &[u32],
    rows: &[TcpConnectionRow],
    service: (SocketAddr, u32),
) -> Option<bool> {
    let mut by_pid: HashMap<u32, Vec<TcpConnectionRow>> = HashMap::new();
    let mut reverse: HashMap<_, Vec<TcpConnectionRow>> = HashMap::new();
    for row in rows {
        by_pid.entry(row.pid).or_default().push(*row);
        if row.remote.port() != 0 {
            reverse
                .entry((normalize_addr(row.remote), normalize_addr(row.local)))
                .or_default()
                .push(*row);
        }
    }
    // 未解不能当作换端证据。即使有一窗未解，也保留其它成员已证实的冲突。
    let mut result = (pids.len() > 1).then_some(true);
    for &pid in pids {
        let actual = (|| {
            let own = by_pid.get(&pid)?;
            let mut related = own.clone();
            for flow in extract_outgoing_loopback(pid, own) {
                related.extend_from_slice(reverse.get(&flow)?);
            }
            select_complete_peer(pid, &related, true)
        })();
        match actual {
            Some(other) if other != service => return Some(false),
            None => result = None,
            _ => {}
        }
    }
    result
}

/// 一个详情只增加一次系统扫描，成员数不改变全表扫描次数。调用方在锁外执行。
pub(crate) fn shared_direct_peer(
    members: &[crate::monitor::opencode_observation::WindowsOpened],
    peer: super::platform_target::VerifiedPeer,
) -> Option<bool> {
    let pids: Vec<_> = members.iter().map(|member| member.pid).collect();
    let all = list_all_pids_complete()?;
    let mut rows = Vec::new();
    let mut listeners = Vec::new();
    let mut scanned = HashSet::new();
    let mut creations = HashMap::new();
    for pid in pids.iter().copied().chain([peer.pid]).chain(all) {
        if !scan_candidate_pid_rows(pid, &mut scanned, &mut rows, &mut listeners, &mut creations) {
            return None;
        }
    }
    let same = |pid, creation| {
        creations.get(&pid) == Some(&creation)
            && process_creation_status(pid) == ProcessCreationStatus::Alive(creation)
    };
    if !members.iter().all(|m| same(m.pid, m.process_creation)) || !same(peer.pid, peer.creation) {
        return None;
    }
    shared_direct_rows(&pids, &rows, (peer.address, peer.pid))
}

/// 采样 `tui_pid` 的唯一 OpenCode 服务对端（含本机代理安全豁免、结构化拒绝原因与双微秒代际复核）。
///
/// - `hint_pids` 仅用于优先扫描加速，**绝不跳过全量 PID 扫描**，确保共享/fork FD 歧义与代理转发 100% 检出；
/// - `registered_peer` / `explicit_endpoint` 仅参与候选身份与监听端口识别，不绕过反向四元组完整性校验。
pub(crate) fn established_service_peer_detailed(
    tui_pid: u32,
    hint_pids: &[u32],
    registered_peer: Option<(SocketAddr, u32)>,
    explicit_endpoint: Option<SocketAddr>,
) -> PeerSelectionOutcome {
    let tui_creation_before = match process_creation_status(tui_pid) {
        ProcessCreationStatus::Alive(c) => c,
        ProcessCreationStatus::NoSuchProcess => {
            return PeerSelectionOutcome::Rejected(PeerRejectReason::GenerationDrifted);
        }
        ProcessCreationStatus::PermissionDenied | ProcessCreationStatus::ReadFailure => {
            return PeerSelectionOutcome::Rejected(PeerRejectReason::ScanIncomplete);
        }
    };

    let tui_rows = match scan_pid_tcp_sockets_with_retry(tui_pid) {
        PidSocketScan::Complete(rows) => rows,
        PidSocketScan::NoSuchProcess => {
            return PeerSelectionOutcome::Rejected(PeerRejectReason::GenerationDrifted);
        }
        PidSocketScan::PermissionDenied | PidSocketScan::Incomplete => {
            return PeerSelectionOutcome::Rejected(PeerRejectReason::ScanIncomplete);
        }
    };
    if extract_outgoing_loopback(tui_pid, &tui_rows).is_empty() {
        return PeerSelectionOutcome::Rejected(PeerRejectReason::NoLoopbackConnection);
    }

    let mut all_rows: Vec<TcpConnectionRow> = Vec::with_capacity(tui_rows.len());
    let mut listen_rows: Vec<(u32, SocketAddr)> = Vec::new();
    for row in &tui_rows {
        if row.remote.port() == 0 && is_loopback_reachable_listener(row.local) {
            listen_rows.push((tui_pid, normalize_addr(row.local)));
        }
    }
    all_rows.extend(tui_rows);

    let mut peer_creations: HashMap<u32, u64> = HashMap::new();
    peer_creations.insert(tui_pid, tui_creation_before);
    let mut scanned = HashSet::new();
    scanned.insert(tui_pid);

    // 1. 优先探测 hint_pids（仅作加速，不作过滤）。
    for &hint in hint_pids {
        if !scan_candidate_pid_rows(
            hint,
            &mut scanned,
            &mut all_rows,
            &mut listen_rows,
            &mut peer_creations,
        ) {
            return PeerSelectionOutcome::Rejected(PeerRejectReason::ScanIncomplete);
        }
    }

    // 2. 始终枚举系统全部 PID 完成全量核验（已扫 PID 由 `scanned` 去重跳过）。
    let Some(all_pids) = list_all_pids_complete() else {
        return PeerSelectionOutcome::Rejected(PeerRejectReason::ScanIncomplete);
    };
    for pid in all_pids {
        if !scan_candidate_pid_rows(
            pid,
            &mut scanned,
            &mut all_rows,
            &mut listen_rows,
            &mut peer_creations,
        ) {
            return PeerSelectionOutcome::Rejected(PeerRejectReason::ScanIncomplete);
        }
    }

    // 3. 惰性计算 TUI 路径、文件大小、SHA-256 与三态监听端口集合（confirmed OpenCode / unverified / verified non-OpenCode）。
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum ListenerClass {
        OpenCode,
        Unverified,
        VerifiedNonOpenCode,
    }

    struct ClassifiedListeners {
        opencode: Vec<SocketAddr>,
        unverified: Vec<SocketAddr>,
        verified_non_opencode: Vec<SocketAddr>,
    }

    let reg_norm = registered_peer.map(|(addr, pid)| (normalize_addr(addr), pid));
    let exp_norm = explicit_endpoint.map(normalize_addr);
    let tui_exec_path: OnceCell<Option<PathBuf>> = OnceCell::new();
    let tui_exec_len: OnceCell<Option<u64>> = OnceCell::new();
    let tui_sha: OnceCell<Option<String>> = OnceCell::new();
    let listener_sets: OnceCell<ClassifiedListeners> = OnceCell::new();

    let get_tui_path = || {
        tui_exec_path
            .get_or_init(|| process_executable_path(tui_pid))
            .as_ref()
    };
    let get_tui_len = || {
        *tui_exec_len.get_or_init(|| {
            get_tui_path()
                .and_then(|path| std::fs::metadata(path).ok())
                .filter(|meta| meta.is_file())
                .map(|meta| meta.len())
        })
    };
    let get_tui_sha = || {
        tui_sha
            .get_or_init(|| get_tui_path().and_then(|path| sha256_file_hex(path)))
            .as_deref()
    };
    let classify_listener = |listener_pid: u32, listen_addr: SocketAddr| -> ListenerClass {
        if reg_norm.is_some_and(|(reg_addr, reg_pid)| {
            reg_pid == listener_pid || matches_listen_endpoint(reg_addr, &[listen_addr])
        }) {
            return ListenerClass::OpenCode;
        }
        if exp_norm.is_some_and(|exp_addr| matches_listen_endpoint(exp_addr, &[listen_addr])) {
            return ListenerClass::OpenCode;
        }
        let Some(path) = process_executable_path(listener_pid) else {
            return ListenerClass::Unverified;
        };
        if is_opencode_executable_name(&path.to_string_lossy()) || get_tui_path() == Some(&path) {
            return ListenerClass::OpenCode;
        }
        let Some(expected_len) = get_tui_len() else {
            return ListenerClass::Unverified;
        };
        let Ok(meta) = std::fs::metadata(&path) else {
            return ListenerClass::Unverified;
        };
        if !meta.is_file() {
            return ListenerClass::Unverified;
        }
        if meta.len() != expected_len {
            return ListenerClass::VerifiedNonOpenCode;
        }
        match (sha256_file_hex(&path), get_tui_sha()) {
            (Some(listener_sha), Some(expected_sha)) => {
                if listener_sha == expected_sha {
                    ListenerClass::OpenCode
                } else {
                    ListenerClass::VerifiedNonOpenCode
                }
            }
            _ => ListenerClass::Unverified,
        }
    };
    let get_listener_sets = || {
        listener_sets.get_or_init(|| {
            let mut opencode: Vec<SocketAddr> = Vec::new();
            let mut unverified: Vec<SocketAddr> = Vec::new();
            let mut verified_non_opencode: Vec<SocketAddr> = Vec::new();
            if let Some((reg_addr, _)) = reg_norm {
                opencode.push(reg_addr);
            }
            if let Some(exp_addr) = exp_norm {
                opencode.push(exp_addr);
            }
            for &(listener_pid, listen_addr) in &listen_rows {
                match classify_listener(listener_pid, listen_addr) {
                    ListenerClass::OpenCode => opencode.push(listen_addr),
                    ListenerClass::Unverified => unverified.push(listen_addr),
                    ListenerClass::VerifiedNonOpenCode => verified_non_opencode.push(listen_addr),
                }
            }
            ClassifiedListeners {
                opencode,
                unverified,
                verified_non_opencode,
            }
        })
    };
    // 针对扫描窗内新启动或原先未命中的代理目标端点，按全量 PID 复扫核验其真实监听属主。
    let reverify_unknown_target = |remote: SocketAddr| -> ProxyForwardCheck {
        let Some(pids) = list_all_pids_complete() else {
            return ProxyForwardCheck::ScanIncomplete;
        };
        let mut matched_verified_non_oc = false;
        let mut saw_unverified = false;
        for pid in pids {
            if pid == 0 {
                continue;
            }
            let rows = match scan_pid_tcp_sockets_with_retry(pid) {
                PidSocketScan::Complete(rows) => rows,
                PidSocketScan::NoSuchProcess | PidSocketScan::PermissionDenied => continue,
                PidSocketScan::Incomplete => return ProxyForwardCheck::ScanIncomplete,
            };
            for row in rows {
                if row.remote.port() != 0 || !is_loopback_reachable_listener(row.local) {
                    continue;
                }
                let listen_addr = normalize_addr(row.local);
                if !matches_listen_endpoint(remote, &[listen_addr]) {
                    continue;
                }
                match classify_listener(pid, listen_addr) {
                    ListenerClass::OpenCode => return ProxyForwardCheck::ForwardsToOpenCode,
                    ListenerClass::Unverified => saw_unverified = true,
                    ListenerClass::VerifiedNonOpenCode => matched_verified_non_oc = true,
                }
            }
        }
        if saw_unverified || !matched_verified_non_oc {
            ProxyForwardCheck::ScanIncomplete
        } else {
            ProxyForwardCheck::NoForwardToOpenCode
        }
    };

    let outcome = select_established_peer_with_proxy_exemption(
        tui_pid,
        &all_rows,
        |peer| {
            let peer_addr = normalize_addr(peer.endpoint);
            let Some(peer_path) = process_executable_path(peer.pid) else {
                return PeerClass::Unreadable;
            };
            if is_opencode_executable_name(&peer_path.to_string_lossy()) {
                return PeerClass::OpenCodeCandidate;
            }
            if reg_norm
                .is_some_and(|(reg_addr, reg_pid)| reg_pid == peer.pid || reg_addr == peer_addr)
            {
                return PeerClass::OpenCodeCandidate;
            }
            if exp_norm.is_some_and(|exp_addr| exp_addr == peer_addr) {
                return PeerClass::OpenCodeCandidate;
            }
            let Ok(peer_meta) = std::fs::metadata(&peer_path) else {
                return PeerClass::Unreadable;
            };
            if !peer_meta.is_file() {
                return PeerClass::Unreadable;
            }
            let Some(expected_len) = get_tui_len() else {
                return PeerClass::Unreadable;
            };
            // 文件大小不等即不可能是同一二进制副本（与 classify_listener 同构），
            // 避免在存在第三方本机代理时重复对大型 opencode 二进制计算全量 SHA-256。
            if peer_meta.len() != expected_len {
                return PeerClass::NonOpenCodeThirdParty;
            }
            let Some(peer_sha) = sha256_file_hex(&peer_path) else {
                return PeerClass::Unreadable;
            };
            let Some(expected_sha) = get_tui_sha() else {
                return PeerClass::Unreadable;
            };
            if peer_sha == expected_sha {
                PeerClass::OpenCodeCandidate
            } else {
                PeerClass::NonOpenCodeThirdParty
            }
        },
        |proxy_pid| {
            if let Some(&before) = peer_creations.get(&proxy_pid) {
                if process_creation_status(proxy_pid) != ProcessCreationStatus::Alive(before) {
                    return ProxyForwardCheck::ScanIncomplete;
                }
            }
            let proxy_rows = match scan_pid_tcp_sockets_with_retry(proxy_pid) {
                PidSocketScan::Complete(rows) => rows,
                PidSocketScan::NoSuchProcess
                | PidSocketScan::PermissionDenied
                | PidSocketScan::Incomplete => return ProxyForwardCheck::ScanIncomplete,
            };
            let proxy_outgoing = extract_outgoing_loopback(proxy_pid, &proxy_rows);
            let sets = get_listener_sets();
            match classify_proxy_outgoing(
                &proxy_outgoing,
                &sets.opencode,
                &sets.unverified,
                &sets.verified_non_opencode,
            ) {
                ProxyForwardCheck::NoForwardToOpenCode => ProxyForwardCheck::NoForwardToOpenCode,
                ProxyForwardCheck::ForwardsToOpenCode => ProxyForwardCheck::ForwardsToOpenCode,
                ProxyForwardCheck::ScanIncomplete => {
                    let mut result = ProxyForwardCheck::NoForwardToOpenCode;
                    for &(_local, remote) in &proxy_outgoing {
                        if matches_listen_endpoint(remote, &sets.opencode) {
                            return ProxyForwardCheck::ForwardsToOpenCode;
                        }
                        if matches_listen_endpoint(remote, &sets.unverified) {
                            return ProxyForwardCheck::ScanIncomplete;
                        }
                        if !matches_listen_endpoint(remote, &sets.verified_non_opencode) {
                            match reverify_unknown_target(remote) {
                                ProxyForwardCheck::ForwardsToOpenCode => {
                                    return ProxyForwardCheck::ForwardsToOpenCode;
                                }
                                ProxyForwardCheck::ScanIncomplete => {
                                    result = ProxyForwardCheck::ScanIncomplete;
                                }
                                ProxyForwardCheck::NoForwardToOpenCode => {}
                            }
                        }
                    }
                    result
                }
            }
        },
    );

    let PeerSelectionOutcome::Unique {
        peer,
        proxy_exempted,
    } = outcome
    else {
        return outcome;
    };

    // 4. 采样后双复核：tui_pid 与唯一候选 peer.pid 的微秒级创建代际必须前后一致且仍存活。
    let Some(&peer_before) = peer_creations.get(&peer.pid) else {
        return PeerSelectionOutcome::Rejected(PeerRejectReason::GenerationDrifted);
    };
    if process_creation_status(tui_pid) != ProcessCreationStatus::Alive(tui_creation_before) {
        return PeerSelectionOutcome::Rejected(PeerRejectReason::GenerationDrifted);
    }
    if process_creation_status(peer.pid) != ProcessCreationStatus::Alive(peer_before) {
        return PeerSelectionOutcome::Rejected(PeerRejectReason::GenerationDrifted);
    }
    PeerSelectionOutcome::Unique {
        peer,
        proxy_exempted,
    }
}

/// 采样 `tui_pid` 的唯一回环 TCP 服务对端（委托 `established_service_peer_detailed`）。
#[cfg_attr(not(test), allow(dead_code))] // WP-2/WP-4 接入共享归属判定时消费
pub(crate) fn established_service_peer(
    tui_pid: u32,
    hint_pids: &[u32],
) -> Option<(SocketAddr, u32)> {
    match established_service_peer_detailed(tui_pid, hint_pids, None, None) {
        PeerSelectionOutcome::Unique { peer, .. } => Some((peer.endpoint, peer.pid)),
        PeerSelectionOutcome::Rejected(_) => None,
    }
}

/// 核验已建立回环连接 `(local -> remote)` 的唯一对端（服务端 acceptor）PID。
///
/// 供 `VerifiedHttpConnection::verify_acceptor` 调用；要求唯一存活对端且无歧义，
/// 系统全量 PID 枚举截断、未匹配、多对端歧义或对端采样前后换代一律返回 `None`。
pub(crate) fn established_acceptor(local: SocketAddr, remote: SocketAddr) -> Option<u32> {
    let local = normalize_addr(local);
    let remote = normalize_addr(remote);
    if !is_loopback_nonzero(local) || !is_loopback_nonzero(remote) {
        return None;
    }

    let all_pids = list_all_pids_complete()?;
    let mut found: Option<(u32, u64)> = None;

    for pid in all_pids {
        if pid == 0 {
            continue;
        }
        let before = match process_creation_status(pid) {
            ProcessCreationStatus::Alive(c) => c,
            ProcessCreationStatus::NoSuchProcess | ProcessCreationStatus::PermissionDenied => {
                continue;
            }
            ProcessCreationStatus::ReadFailure => match scan_pid_tcp_sockets_with_retry(pid) {
                PidSocketScan::NoSuchProcess | PidSocketScan::PermissionDenied => continue,
                PidSocketScan::Incomplete | PidSocketScan::Complete(_) => return None,
            },
        };
        let rows = match scan_pid_tcp_sockets_with_retry(pid) {
            PidSocketScan::Complete(rows) => rows,
            // 进程退出或跨 UID/系统进程权限拒绝跳过；Incomplete（重试后仍截断/FD 错误）一律 fail-closed。
            PidSocketScan::NoSuchProcess | PidSocketScan::PermissionDenied => continue,
            PidSocketScan::Incomplete => return None,
        };
        let matched = rows.iter().any(|row| {
            row.remote.port() != 0
                && normalize_addr(row.local) == remote
                && normalize_addr(row.remote) == local
        });
        if matched {
            if let Some((prev_pid, _)) = found {
                if prev_pid != pid {
                    return None;
                }
            } else {
                found = Some((pid, before));
            }
        }
    }

    let (acceptor_pid, creation_before) = found?;
    (process_creation_status(acceptor_pid) == ProcessCreationStatus::Alive(creation_before))
        .then_some(acceptor_pid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{TcpListener, TcpStream};
    use std::time::Instant;

    const TUI_PID: u32 = 10_001;
    const SERVICE_A_PID: u32 = 20_001;
    const SERVICE_B_PID: u32 = 20_002;
    const TUI_PORT_1: u16 = 41_001;
    const TUI_PORT_2: u16 = 41_002;
    const SERVICE_A_PORT: u16 = 3_001;
    const SERVICE_B_PORT: u16 = 3_002;

    fn v4(port: u16) -> SocketAddr {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)
    }

    fn v4_mapped(port: u16) -> SocketAddr {
        let mapped = Ipv4Addr::LOCALHOST.to_ipv6_mapped();
        SocketAddr::new(IpAddr::V6(mapped), port)
    }

    fn listen_v4(pid: u32, port: u16) -> TcpConnectionRow {
        TcpConnectionRow {
            pid,
            local: SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port),
            remote: SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
        }
    }

    fn listen_v6_any(pid: u32, port: u16) -> TcpConnectionRow {
        TcpConnectionRow {
            pid,
            local: SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), port),
            remote: SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0),
        }
    }

    fn conn(pid: u32, local: SocketAddr, remote: SocketAddr) -> TcpConnectionRow {
        TcpConnectionRow { pid, local, remote }
    }

    #[test]
    fn r3_shared_session_requires_unique_reverse_for_every_member() {
        let a = v4(SERVICE_A_PORT);
        let first = v4(TUI_PORT_1);
        let second = v4(TUI_PORT_2);
        let mut rows = vec![
            conn(TUI_PID, first, a),
            conn(SERVICE_A_PID, a, first),
            conn(TUI_PID + 1, second, a),
        ];
        let verified = |rows: &[_]| {
            shared_direct_rows(&[TUI_PID, TUI_PID + 1], rows, (a, SERVICE_A_PID)) == Some(true)
        };
        assert!(!verified(&rows));
        rows.push(conn(SERVICE_A_PID, a, second));
        assert!(verified(&rows));
        rows.push(conn(SERVICE_B_PID, a, second));
        assert!(!verified(&rows));
        rows.pop();
        rows.push(conn(TUI_PID + 1, v4(44003), v4(SERVICE_B_PORT)));
        assert!(!verified(&rows));
        rows.push(conn(SERVICE_B_PID, v4(SERVICE_B_PORT), v4(44003)));
        assert!(!verified(&rows));
    }

    #[test]
    fn macos_select_complete_peer_hits_single_service_and_normalizes_v4_mapped() {
        let rows = [
            conn(TUI_PID, v4_mapped(TUI_PORT_1), v4_mapped(SERVICE_A_PORT)),
            conn(SERVICE_A_PID, v4(SERVICE_A_PORT), v4(TUI_PORT_1)),
            listen_v4(SERVICE_A_PID, SERVICE_A_PORT),
        ];
        assert_eq!(
            select_complete_peer(TUI_PID, &rows, true),
            Some((v4(SERVICE_A_PORT), SERVICE_A_PID))
        );
    }

    #[test]
    fn macos_select_complete_peer_excludes_own_listener_inbound() {
        let observer_port = 52_000;
        let rows = [
            conn(TUI_PID, v4(TUI_PORT_1), v4(SERVICE_A_PORT)),
            conn(SERVICE_A_PID, v4(SERVICE_A_PORT), v4(TUI_PORT_1)),
            listen_v4(SERVICE_A_PID, SERVICE_A_PORT),
            listen_v6_any(TUI_PID, observer_port),
            conn(TUI_PID, v4(observer_port), v4(53_000)),
            conn(99_999, v4(53_000), v4(observer_port)),
        ];
        assert_eq!(
            select_complete_peer(TUI_PID, &rows, true),
            Some((v4(SERVICE_A_PORT), SERVICE_A_PID))
        );
    }

    #[test]
    fn macos_select_complete_peer_rejects_two_services_complete() {
        let rows = [
            conn(TUI_PID, v4(TUI_PORT_1), v4(SERVICE_A_PORT)),
            conn(SERVICE_A_PID, v4(SERVICE_A_PORT), v4(TUI_PORT_1)),
            conn(TUI_PID, v4(TUI_PORT_2), v4(SERVICE_B_PORT)),
            conn(SERVICE_B_PID, v4(SERVICE_B_PORT), v4(TUI_PORT_2)),
        ];
        assert_eq!(select_complete_peer(TUI_PID, &rows, true), None);
    }

    #[test]
    fn macos_select_complete_peer_rejects_when_service_b_reverse_row_is_missing() {
        // P0-1 核心回归（B2）：W 连 A+B 但 B 反向缺失时必须返回 None，绝不误放行 A。
        let rows = [
            conn(TUI_PID, v4(TUI_PORT_1), v4(SERVICE_A_PORT)),
            conn(SERVICE_A_PID, v4(SERVICE_A_PORT), v4(TUI_PORT_1)),
            conn(TUI_PID, v4(TUI_PORT_2), v4(SERVICE_B_PORT)),
        ];
        assert_eq!(select_complete_peer(TUI_PID, &rows, true), None);
    }

    #[test]
    fn macos_select_complete_peer_rejects_truncated_snapshot() {
        let rows = [
            conn(TUI_PID, v4(TUI_PORT_1), v4(SERVICE_A_PORT)),
            conn(SERVICE_A_PID, v4(SERVICE_A_PORT), v4(TUI_PORT_1)),
        ];
        assert_eq!(select_complete_peer(TUI_PID, &rows, false), None);
    }

    #[test]
    fn macos_select_complete_peer_rejects_generation_change_and_non_alive() {
        let rows = [
            conn(TUI_PID, v4(TUI_PORT_1), v4(SERVICE_A_PORT)),
            conn(SERVICE_A_PID, v4(SERVICE_A_PORT), v4(TUI_PORT_1)),
        ];
        let a1 = ProcessFactPrecision::Alive(1_000_000);
        let a2 = ProcessFactPrecision::Alive(1_000_001);
        assert_eq!(
            select_complete_peer_with_generations(TUI_PID, a1, a1, a1, a1, &rows, true),
            Some((v4(SERVICE_A_PORT), SERVICE_A_PID))
        );
        // TUI 换代
        assert_eq!(
            select_complete_peer_with_generations(TUI_PID, a1, a2, a1, a1, &rows, true),
            None
        );
        // 对端换代
        assert_eq!(
            select_complete_peer_with_generations(TUI_PID, a1, a1, a1, a2, &rows, true),
            None
        );
        // 任一侧死亡或读失败
        assert_eq!(
            select_complete_peer_with_generations(
                TUI_PID,
                a1,
                a1,
                a1,
                ProcessFactPrecision::NoSuchProcess,
                &rows,
                true
            ),
            None
        );
        assert_eq!(
            select_complete_peer_with_generations(
                TUI_PID,
                ProcessFactPrecision::ReadFailure,
                a1,
                a1,
                a1,
                &rows,
                true
            ),
            None
        );
    }

    #[test]
    fn macos_established_acceptor_finds_real_dual_loopback_listeners() {
        let listener_a = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind listener A");
        let addr_a = listener_a.local_addr().expect("addr A");
        let listener_b = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind listener B");
        let addr_b = listener_b.local_addr().expect("addr B");

        let client_a = TcpStream::connect(addr_a).expect("connect A");
        let (_server_a, client_a_addr) = listener_a.accept().expect("accept A");
        let client_b = TcpStream::connect(addr_b).expect("connect B");
        let (_server_b, client_b_addr) = listener_b.accept().expect("accept B");

        let my_pid = std::process::id();
        assert_eq!(client_a.local_addr().unwrap(), client_a_addr);
        assert_eq!(client_b.local_addr().unwrap(), client_b_addr);

        assert_eq!(established_acceptor(client_a_addr, addr_a), Some(my_pid));
        assert_eq!(established_acceptor(client_b_addr, addr_b), Some(my_pid));
        // 同进程自连不构成独立服务对端。
        assert_eq!(established_service_peer(my_pid, &[]), None);
        // 不存在的回环四元组返回 None。
        assert_eq!(established_acceptor(client_a_addr, addr_b), None);
    }

    #[test]
    fn macos_established_service_peer_benchmark_under_live_process_count() {
        let all_pids = list_all_pids_complete().expect("枚举系统全量 PID");
        assert!(!all_pids.is_empty());
        let my_pid = std::process::id();
        // 使用真实双回环连接触发完整扫描路径（含全量 PID 枚举）。
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind bench listener");
        let addr = listener.local_addr().expect("bench addr");
        let _client = TcpStream::connect(addr).expect("connect bench");
        let (_server, _peer_addr) = listener.accept().expect("accept bench");

        let mut samples_ms = Vec::with_capacity(20);
        for _ in 0..20 {
            let start = Instant::now();
            assert_eq!(established_service_peer(my_pid, &[]), None);
            samples_ms.push(start.elapsed().as_secs_f64() * 1000.0);
        }
        samples_ms.sort_by(|a, b| a.total_cmp(b));
        let p50 = samples_ms[samples_ms.len() / 2];
        let p95 = samples_ms[(samples_ms.len() * 95 / 100).min(samples_ms.len() - 1)];
        let max = *samples_ms.last().unwrap();
        println!(
            "macos_established_service_peer bench: pids={}, runs={}, p50={:.2}ms, p95={:.2}ms, max={:.2}ms",
            all_pids.len(),
            samples_ms.len(),
            p50,
            p95,
            max
        );
        assert!(p95 < 3000.0, "全量扫描 p95={p95:.2}ms 超出 3000ms 预算");
    }

    #[test]
    fn macos_established_service_peer_hits_real_child_listener() {
        use std::io::{BufRead, BufReader, Read};
        use std::process::{Child, Command, Stdio};

        struct ChildGuard(Child);
        impl Drop for ChildGuard {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        // 被扫描的 TUI 必须独占一个进程。libtest 四线程共用 PID；并行测试的
        // 自连套接字会被完整性检查正确地判为“缺少另一 PID 的反向行”。
        const ISOLATED: &str = "TUVIS_TEST_MACOS_SINGLE_TCP_CLIENT";
        if std::env::var_os(ISOLATED).is_none() {
            // 主进程保留真实自连作干扰；子进程仍必须同时通过正、反向与耗时断言。
            let noise = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let _noise_client = TcpStream::connect(noise.local_addr().unwrap()).unwrap();
            let _noise_server = noise.accept().unwrap();
            let current = std::thread::current();
            let test_name = current.name().expect("libtest name");
            let output = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", test_name, "--nocapture", "--test-threads=1"])
                .env(ISOLATED, "1")
                .output()
                .expect("run isolated loopback client test");
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success()
                    && stdout.contains("macos_established_service_peer positive-hit bench:"),
                "isolated client did not pass: {}\n{stdout}\n{}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
            print!("{stdout}");
            return;
        }

        // 独立子进程绑定回环端口并保持单条已建立连接，验证正向命中及全扫耗时。
        let script = r#"
import socket, sys
s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
s.bind(("127.0.0.1", 0))
s.listen(1)
print(s.getsockname()[1], flush=True)
conn, _ = s.accept()
conn.sendall(b"R")
sys.stdin.read()
conn.close()
s.close()
"#;
        let mut child = ChildGuard(
            Command::new("/usr/bin/python3")
                .args(["-c", script])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn python3 loopback listener"),
        );
        let child_pid = child.0.id();
        let stdout = child.0.stdout.take().expect("child stdout");
        let mut line = String::new();
        BufReader::new(stdout)
            .read_line(&mut line)
            .expect("read child port");
        let port: u16 = line.trim().parse().expect("parse child port");
        let child_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);

        let mut client = TcpStream::connect(child_addr).expect("connect child listener");
        let mut ready = [0u8; 1];
        client.read_exact(&mut ready).expect("wait child accept");
        assert_eq!(&ready, b"R");
        let client_addr = client.local_addr().expect("client local addr");
        let my_pid = std::process::id();

        assert_eq!(
            established_service_peer_detailed(
                my_pid,
                &[child_pid],
                Some((child_addr, child_pid)),
                None,
            ),
            PeerSelectionOutcome::Unique {
                peer: Peer {
                    endpoint: child_addr,
                    pid: child_pid,
                },
                proxy_exempted: false,
            }
        );
        assert_eq!(
            established_service_peer_detailed(my_pid, &[], Some((child_addr, child_pid)), None),
            PeerSelectionOutcome::Unique {
                peer: Peer {
                    endpoint: child_addr,
                    pid: child_pid,
                },
                proxy_exempted: false,
            }
        );
        // 未登记且非 opencode 的 python3 子进程必须 fail-closed（NoOpenCodePeer）。
        assert_eq!(established_service_peer(my_pid, &[]), None);
        assert_eq!(
            established_service_peer_detailed(my_pid, &[], None, None),
            PeerSelectionOutcome::Rejected(PeerRejectReason::NoOpenCodePeer)
        );
        assert_eq!(
            established_acceptor(client_addr, child_addr),
            Some(child_pid)
        );

        let all_pids = list_all_pids_complete().expect("枚举系统全量 PID");
        let mut samples_ms = Vec::with_capacity(20);
        for _ in 0..20 {
            let start = Instant::now();
            assert_eq!(
                established_service_peer_detailed(
                    my_pid,
                    &[child_pid],
                    Some((child_addr, child_pid)),
                    None,
                ),
                PeerSelectionOutcome::Unique {
                    peer: Peer {
                        endpoint: child_addr,
                        pid: child_pid,
                    },
                    proxy_exempted: false,
                }
            );
            samples_ms.push(start.elapsed().as_secs_f64() * 1000.0);
        }
        samples_ms.sort_by(|a, b| a.total_cmp(b));
        let p50 = samples_ms[samples_ms.len() / 2];
        let p95 = samples_ms[(samples_ms.len() * 95 / 100).min(samples_ms.len() - 1)];
        let max = *samples_ms.last().unwrap();
        println!(
            "macos_established_service_peer positive-hit bench: pids={}, runs={}, p50={:.2}ms, p95={:.2}ms, max={:.2}ms",
            all_pids.len(),
            samples_ms.len(),
            p50,
            p95,
            max
        );
        assert!(
            p95 < 3000.0,
            "全量扫描正向命中 p95={p95:.2}ms 超出 3000ms 预算"
        );
    }

    #[test]
    fn macos_libproc_list_tcp_sockets_distinguishes_permission_and_missing_pid() {
        let mut buf = vec![TuvisTcpRow::default(); 8];
        let mut out_count = 0u32;
        let mut out_truncated = 0u32;
        let mut out_fd_errors = 0u32;
        // SAFETY: 有效缓冲与标量输出地址。
        let status_pid1 = unsafe {
            tuvis_proc_list_tcp_sockets(
                1,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut out_count,
                &mut out_truncated,
                &mut out_fd_errors,
            )
        };
        assert_eq!(
            status_pid1, TUVIS_STATUS_PERMISSION,
            "pid=1 必须返回 TUVIS_STATUS_PERMISSION 而非 TUVIS_STATUS_OK（C1 回归）"
        );

        let status_missing = unsafe {
            tuvis_proc_list_tcp_sockets(
                u32::MAX,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut out_count,
                &mut out_truncated,
                &mut out_fd_errors,
            )
        };
        assert_eq!(
            status_missing, TUVIS_STATUS_NO_SUCH_PROC,
            "u32::MAX 必须返回 TUVIS_STATUS_NO_SUCH_PROC"
        );
    }

    #[test]
    fn macos_proxy_exemption_live_sockets_clean_and_forwarding() {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::process::{Child, Command, Stdio};

        struct ChildGuard(Child);
        impl Drop for ChildGuard {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        // 与正向监听用例隔离一致：本测试需要 TUI 的全部出向连接，
        // 不能在 libtest 共享 PID 的情况下把无关测试连接误计为代理转发。
        const ISOLATED: &str = "TUVIS_TEST_MACOS_PROXY_TCP_CLIENT";
        if std::env::var_os(ISOLATED).is_none() {
            let noise = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let _noise_client = TcpStream::connect(noise.local_addr().unwrap()).unwrap();
            let _noise_server = noise.accept().unwrap();
            let current = std::thread::current();
            let test_name = current.name().expect("libtest name");
            let output = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", test_name, "--nocapture", "--test-threads=1"])
                .env(ISOLATED, "1")
                .output()
                .expect("run isolated proxy client test");
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success()
                    && stdout.contains("macos proxy exemption: both live socket scenarios passed"),
                "isolated proxy client did not pass: {}\n{stdout}\n{}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        fn spawn_listener() -> (ChildGuard, u32, SocketAddr) {
            let script = r#"
import socket, sys
s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
s.bind(("127.0.0.1", 0))
s.listen(4)
print(s.getsockname()[1], flush=True)
conns = []
while True:
    conn, _ = s.accept()
    conn.sendall(b"R")
    conns.append(conn)
"#;
            let mut child = ChildGuard(
                Command::new("/usr/bin/python3")
                    .args(["-c", script])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .spawn()
                    .expect("spawn python3 listener"),
            );
            let pid = child.0.id();
            let stdout = child.0.stdout.take().expect("listener stdout");
            let mut line = String::new();
            BufReader::new(stdout)
                .read_line(&mut line)
                .expect("read listener port");
            let port: u16 = line.trim().parse().expect("parse listener port");
            (
                child,
                pid,
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
            )
        }

        fn spawn_forwarder(target_port: u16) -> (ChildGuard, u32, SocketAddr) {
            let script = r#"
import socket, sys
target_port = int(sys.argv[1])
s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
s.bind(("127.0.0.1", 0))
s.listen(2)
print(s.getsockname()[1], flush=True)
upstream = socket.create_connection(("127.0.0.1", target_port))
upstream.recv(1)
conn, _ = s.accept()
conn.sendall(b"F")
sys.stdin.read()
"#;
            let mut child = ChildGuard(
                Command::new("/usr/bin/python3")
                    .args(["-c", script, &target_port.to_string()])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .spawn()
                    .expect("spawn python3 forwarder"),
            );
            let pid = child.0.id();
            let stdout = child.0.stdout.take().expect("forwarder stdout");
            let mut line = String::new();
            BufReader::new(stdout)
                .read_line(&mut line)
                .expect("read forwarder port");
            let port: u16 = line.trim().parse().expect("parse forwarder port");
            (
                child,
                pid,
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
            )
        }

        let my_pid = std::process::id();
        let (_svc_a, svc_a_pid, svc_a_addr) = spawn_listener();
        let (_proxy_clean, _proxy_clean_pid, proxy_clean_addr) = spawn_listener();
        let (_svc_b, _svc_b_pid, svc_b_addr) = spawn_listener();
        let (_proxy_fwd, _proxy_fwd_pid, proxy_fwd_addr) = spawn_forwarder(svc_b_addr.port());

        let mut client_a = TcpStream::connect(svc_a_addr).expect("connect svc_a");
        let mut ready = [0u8; 1];
        client_a.read_exact(&mut ready).expect("svc_a ready");
        let mut client_proxy_clean =
            TcpStream::connect(proxy_clean_addr).expect("connect clean proxy");
        client_proxy_clean
            .read_exact(&mut ready)
            .expect("clean proxy ready");

        // 场景 1：TUI -> OpenCode(A) + 无转发代理 → 唯一命中 A 且 proxy_exempted=true。
        assert_eq!(
            established_service_peer_detailed(
                my_pid,
                &[svc_a_pid],
                Some((svc_a_addr, svc_a_pid)),
                None,
            ),
            PeerSelectionOutcome::Unique {
                peer: Peer {
                    endpoint: svc_a_addr,
                    pid: svc_a_pid,
                },
                proxy_exempted: true,
            }
        );

        // 场景 2：切换到转发至 OpenCode(B) 的反代 → 必须 fail-closed 返回 ProxyForwardsToOpenCode。
        drop(client_proxy_clean);
        let mut client_proxy_fwd =
            TcpStream::connect(proxy_fwd_addr).expect("connect forwarding proxy");
        client_proxy_fwd
            .read_exact(&mut ready)
            .expect("forwarding proxy ready");
        let _ = client_a.flush();
        assert_eq!(
            established_service_peer_detailed(
                my_pid,
                &[svc_a_pid],
                Some((svc_a_addr, svc_a_pid)),
                Some(svc_b_addr),
            ),
            PeerSelectionOutcome::Rejected(PeerRejectReason::ProxyForwardsToOpenCode)
        );
        println!("macos proxy exemption: both live socket scenarios passed");
    }

    #[test]
    fn macos_proxy_forwarding_fails_closed_for_unverified_and_midscan_targets() {
        let outgoing = [(v4(50_010), v4(SERVICE_B_PORT))];
        // 目标命中 unverified 监听（如不可读/不可哈希进程）→ 必须返回 ScanIncomplete。
        assert_eq!(
            classify_proxy_outgoing(&outgoing, &[v4(SERVICE_A_PORT)], &[v4(SERVICE_B_PORT)], &[]),
            ProxyForwardCheck::ScanIncomplete
        );
        // 无关 unverified 监听未被代理连接，仅连向已核验非 OpenCode → 放行。
        assert_eq!(
            classify_proxy_outgoing(
                &[(v4(50_011), v4(49_000))],
                &[v4(SERVICE_A_PORT)],
                &[v4(SERVICE_B_PORT)],
                &[v4(49_000)],
            ),
            ProxyForwardCheck::NoForwardToOpenCode
        );
        // 目标在任何已知监听集合中均缺失（扫描窗内新启动或权限跳过）→ ScanIncomplete。
        assert_eq!(
            classify_proxy_outgoing(&outgoing, &[v4(SERVICE_A_PORT)], &[], &[v4(49_000)]),
            ProxyForwardCheck::ScanIncomplete
        );
    }
}
