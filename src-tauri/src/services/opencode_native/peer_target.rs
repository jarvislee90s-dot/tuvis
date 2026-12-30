//! 双端（macOS / Windows）共享的本机 TCP 物理归属核心。
//!
//! 仅承载纯数据结构与纯判定算法，不含任何 OS 系统调用：
//! - `macos_tcp_table.rs` 与 `windows_target.rs` 各自采集完整连接表后统一调用本模块；
//! - 严格执行 P0-1 完整性优先不变量（同步修复 Windows B2）：`tui_pid` 的**每一条**
//!   回环 `ESTABLISHED` 出向连接都必须匹配到唯一可信反向对端，任一出向缺失反向记录、
//!   同四元组被多个存活 PID 共享、或存在多个不同 `(endpoint, pid)` 对端时一律返回 `None`。

#![cfg_attr(not(any(windows, target_os = "macos", test)), allow(dead_code))]

use std::net::{IpAddr, SocketAddr};

/// 启动形态词：日常裸命令托管连接（无显式 `--server`）。
pub(crate) const LAUNCH_MANAGED: &str = "managed";
/// 启动形态词：用户显式 `--server` 连接的本机服务。
pub(crate) const LAUNCH_EXPLICIT: &str = "explicit";

/// 单条 TCP 连接快照（`LISTEN` 行的约定为 `remote.port() == 0`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Connection {
    pub(crate) local: SocketAddr,
    pub(crate) remote: SocketAddr,
    pub(crate) pid: u32,
}

/// 经反向四元组唯一确认的本机服务对端。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Peer {
    pub(crate) endpoint: SocketAddr,
    pub(crate) pid: u32,
}

/// 代理安全豁免路径的结构化拒绝原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PeerRejectReason {
    NoLoopbackConnection,
    ScanIncomplete,
    UnresolvedLoopbackPeer,
    SharedFdAmbiguity,
    MultiOpenCodePeers,
    ProxyForwardsToOpenCode,
    NoOpenCodePeer,
    GenerationDrifted,
}

/// 带诊断原因与代理豁免标记的对端选择结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PeerSelectionOutcome {
    Unique { peer: Peer, proxy_exempted: bool },
    Rejected(PeerRejectReason),
}

/// 平台侧对单个回环对端身份的分类结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PeerClass {
    OpenCodeCandidate,
    NonOpenCodeThirdParty,
    Unreadable,
}

/// 平台侧对第三方代理是否转发至本机 OpenCode 监听端口的核查结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProxyForwardCheck {
    NoForwardToOpenCode,
    ForwardsToOpenCode,
    ScanIncomplete,
}

/// 绑定了进程创建代际的已核验对端。
///
/// - macOS：`creation` 为微秒级 `PROC_PIDTBSDINFO` 启动时间；
/// - Windows：`creation` 为原始 100 ns `FILETIME`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VerifiedPeer {
    pub(crate) address: SocketAddr,
    pub(crate) pid: u32,
    pub(crate) creation: u64,
}

/// 凭据来源分类（与启动形态分开判定，避免显式连向登记端口时误混轨）。
#[cfg_attr(not(any(windows, test)), allow(dead_code))] // WP-4/WP-6 接入 macOS 7B 双轨互斥分流
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CredentialSource {
    Registered,
    Explicit,
}

/// 7B 双轨互斥归属轨道（与 SQLite 独立可空列 `attribution_track` 取值严格一一对应）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AttributionTrack {
    /// 新物理归属链（`libproc`/TCP 反向元组 + 桥 v2 + 同连接终验）；失败绝不回退 H02。
    PhysicalV2,
    /// 过渡期历史显式 `--server` H02 路径（不得借用物理链免登记放行）。
    H02Legacy,
}

#[cfg_attr(not(test), allow(dead_code))]
impl AttributionTrack {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::PhysicalV2 => {
                crate::database::dao::opencode_actions::ATTRIBUTION_TRACK_PHYSICAL_V2
            }
            Self::H02Legacy => crate::database::dao::opencode_actions::ATTRIBUTION_TRACK_H02_LEGACY,
        }
    }

    pub(crate) fn parse(raw: &str) -> Option<Self> {
        match raw {
            crate::database::dao::opencode_actions::ATTRIBUTION_TRACK_PHYSICAL_V2 => {
                Some(Self::PhysicalV2)
            }
            crate::database::dao::opencode_actions::ATTRIBUTION_TRACK_H02_LEGACY => {
                Some(Self::H02Legacy)
            }
            _ => None,
        }
    }
}

/// 7B 双轨互斥纯决策结果。
#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AttributionTrackDecision {
    Track(AttributionTrack),
    ReadOnly(&'static str),
}

/// 7B 双轨互斥唯一纯决策函数（先定窗口 `argv` 启动形态与实际物理对端，再唯一分流）。
///
/// 规则（对应 v4.2 §2.6）：
/// 1. `launch_form_known` 为 `None`（`argv` 不可读或形态歧义）→ `ReadOnly`；
/// 2. `managed`：不得出现显式 `--server` 参数，且物理回环对端必须唯一命中已登记服务
///    → 唯一走 `PhysicalV2`（任一步失败拒写，**绝不回退 `H02Legacy`**）；
/// 3. `explicit`：必须存在 `--server` 且与实际物理连接端点一致，若同端口命中登记服务则 PID
///    也必须一致；仅在 `h02_registered == true` 时走过渡期 `H02Legacy`（不借用 `PhysicalV2`）。
#[cfg(any(target_os = "macos", test))]
pub(crate) fn resolve_attribution_track(
    launch_form_known: Option<&str>,
    actual_peer: Option<(SocketAddr, u32)>,
    registered_peer: Option<(SocketAddr, u32)>,
    explicit_endpoint: Option<SocketAddr>,
    h02_registered: bool,
) -> AttributionTrackDecision {
    let Some(form) = launch_form_known else {
        return AttributionTrackDecision::ReadOnly("argv_unreadable_or_ambiguous");
    };
    match form {
        LAUNCH_MANAGED => {
            if explicit_endpoint.is_some() {
                return AttributionTrackDecision::ReadOnly("launch_form_ambiguous");
            }
            let (Some(actual), Some(registered)) = (actual_peer, registered_peer) else {
                return AttributionTrackDecision::ReadOnly("physical_peer_unverified");
            };
            let actual_norm = (normalize_addr(actual.0), actual.1);
            let reg_norm = (normalize_addr(registered.0), registered.1);
            if actual_norm == reg_norm && actual.1 != 0 {
                AttributionTrackDecision::Track(AttributionTrack::PhysicalV2)
            } else {
                AttributionTrackDecision::ReadOnly("registered_peer_mismatch")
            }
        }
        LAUNCH_EXPLICIT => {
            let (Some(explicit), Some(actual)) = (explicit_endpoint, actual_peer) else {
                return AttributionTrackDecision::ReadOnly("explicit_endpoint_unverified");
            };
            let explicit_norm = normalize_addr(explicit);
            let actual_addr = normalize_addr(actual.0);
            if explicit_norm != actual_addr || actual.1 == 0 {
                return AttributionTrackDecision::ReadOnly("explicit_endpoint_mismatch");
            }
            if let Some(registered) = registered_peer {
                if normalize_addr(registered.0) == actual_addr && registered.1 != actual.1 {
                    return AttributionTrackDecision::ReadOnly("registered_pid_mismatch");
                }
            }
            if h02_registered {
                AttributionTrackDecision::Track(AttributionTrack::H02Legacy)
            } else {
                AttributionTrackDecision::ReadOnly("explicit_h02_not_registered")
            }
        }
        _ => AttributionTrackDecision::ReadOnly("launch_form_ambiguous"),
    }
}

/// 将 `::ffff:a.b.c.d` 规范为 IPv4，保证 IPv4 与 dual-stack 回环地址可等值比对。
pub(crate) fn normalize_addr(addr: SocketAddr) -> SocketAddr {
    match addr.ip() {
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                SocketAddr::new(IpAddr::V4(v4), addr.port())
            } else {
                addr
            }
        }
        IpAddr::V4(_) => addr,
    }
}

/// 非零端口且（规范化后）属于回环地址。
pub(crate) fn is_loopback_nonzero(addr: SocketAddr) -> bool {
    addr.port() != 0 && normalize_addr(addr).ip().is_loopback()
}

/// 从完整 TCP 行集合中提取 `tui_pid` 的全部回环 `ESTABLISHED` 出向连接。
///
/// 排除 `tui_pid` 自身 `LISTEN` 端口（含 `0.0.0.0` / `::` dual-stack 通配监听）上的入站连接。
pub(crate) fn extract_outgoing_loopback(
    tui_pid: u32,
    rows: &[Connection],
) -> Vec<(SocketAddr, SocketAddr)> {
    if tui_pid == 0 {
        return Vec::new();
    }
    let listeners: Vec<SocketAddr> = rows
        .iter()
        .filter(|row| row.pid == tui_pid && row.remote.port() == 0)
        .map(|row| normalize_addr(row.local))
        .collect();

    rows.iter()
        .filter(|row| row.pid == tui_pid && row.remote.port() != 0)
        .filter_map(|row| {
            let local = normalize_addr(row.local);
            let remote = normalize_addr(row.remote);
            if !is_loopback_nonzero(local) || !is_loopback_nonzero(remote) {
                return None;
            }
            let is_inbound = listeners.iter().any(|listen| {
                listen.port() == local.port()
                    && (listen.ip() == local.ip() || listen.ip().is_unspecified())
            });
            (!is_inbound).then_some((local, remote))
        })
        .collect()
}

/// P0-1 完整性优先对端选择算法（双端唯一实现，同步修复 B2）。
///
/// 规则：
/// 1. 筛选 `tui_pid` 全部回环 `ESTABLISHED` 出向连接（排除自身 `LISTEN` 入站）；
/// 2. 出向集合为空 → `None`；
/// 3. **逐条完整性校验**：每一条出向连接都必须在 `rows` 中匹配到至少 1 条反向入向记录
///    （`pid != 0 && pid != tui_pid && remote.port() != 0 && local == outgoing.remote && remote == outgoing.local`）；
///    若任一条出向匹配到 0 条反向记录 → 立即 `None`；
/// 4. 同四元组被多个不同 PID 共享，或全部出向收敛到多个不同 `Peer` → 立即 `None`；
/// 5. 全部出向连接均已唯一解释且指向同一个 `Peer` → `Some(peer)`。
#[cfg(any(target_os = "macos", test))]
pub(crate) fn select_established_peer(tui_pid: u32, rows: &[Connection]) -> Option<Peer> {
    let outgoing = extract_outgoing_loopback(tui_pid, rows);
    if outgoing.is_empty() {
        return None;
    }

    let mut selected: Option<Peer> = None;
    for (local, remote) in outgoing {
        let mut matched_for_flow: Option<Peer> = None;
        for row in rows {
            if row.pid == 0 || row.pid == tui_pid || row.remote.port() == 0 {
                continue;
            }
            let rev_local = normalize_addr(row.local);
            let rev_remote = normalize_addr(row.remote);
            if rev_local == remote && rev_remote == local {
                let candidate = Peer {
                    endpoint: rev_local,
                    pid: row.pid,
                };
                if matched_for_flow.is_some_and(|previous| previous != candidate) {
                    return None;
                }
                matched_for_flow = Some(candidate);
            }
        }
        // P0-1 / B2 核心不变量：缺失反向记录立即 fail-closed，绝不放行其他候选。
        let peer = matched_for_flow?;
        if selected.is_some_and(|previous| previous != peer) {
            return None;
        }
        selected = Some(peer);
    }
    selected
}

/// 判断可执行文件路径的文件名是否为 `opencode` 或 `opencode.exe`（跨平台兼容 `/` 与 `\`）。
///
/// 在大小写不敏感文件系统（Windows NTFS / macOS APFS）上采用 ASCII 忽略大小写比较，
/// 确保 `OPENCODE` 等变体保守归入 `OpenCodeCandidate`（fail-closed，不会被误豁免为代理）。
pub(crate) fn is_opencode_executable_name(path: &str) -> bool {
    let trimmed = path.trim_end_matches(['/', '\\']);
    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    base.eq_ignore_ascii_case("opencode") || base.eq_ignore_ascii_case("opencode.exe")
}

/// 判断监听地址是否可从本机回环访问（回环地址或 `0.0.0.0` / `::` 通配监听且端口非零）。
pub(crate) fn is_loopback_reachable_listener(addr: SocketAddr) -> bool {
    let norm = normalize_addr(addr);
    norm.port() != 0 && (norm.ip().is_loopback() || norm.ip().is_unspecified())
}

/// 判断目标地址是否命中任一监听地址（兼容 `0.0.0.0` / `::` 通配监听端口及 IPv4-mapped IPv6）。
pub(crate) fn matches_listen_endpoint(target: SocketAddr, listeners: &[SocketAddr]) -> bool {
    let target = normalize_addr(target);
    listeners.iter().any(|listen| {
        let listen = normalize_addr(*listen);
        listen.port() == target.port()
            && (listen.ip() == target.ip() || listen.ip().is_unspecified())
    })
}

/// 核查代理进程的回环出向连接集合（严格 fail-closed 优先级：`OpenCode` > `Unverified` > 未知端点 > `VerifiedNonOpenCode`）。
pub(crate) fn classify_proxy_outgoing(
    proxy_outgoing: &[(SocketAddr, SocketAddr)],
    opencode_listeners: &[SocketAddr],
    unverified_listeners: &[SocketAddr],
    verified_non_opencode_listeners: &[SocketAddr],
) -> ProxyForwardCheck {
    for &(_local, remote) in proxy_outgoing {
        if matches_listen_endpoint(remote, opencode_listeners) {
            return ProxyForwardCheck::ForwardsToOpenCode;
        }
        if matches_listen_endpoint(remote, unverified_listeners) {
            return ProxyForwardCheck::ScanIncomplete;
        }
        if !matches_listen_endpoint(remote, verified_non_opencode_listeners) {
            return ProxyForwardCheck::ScanIncomplete;
        }
    }
    ProxyForwardCheck::NoForwardToOpenCode
}

/// 带本机代理安全豁免的完整性优先对端选择算法（双端唯一实现）。
///
/// 规则：
/// 1. 提取 `tui_pid` 的全部回环 `ESTABLISHED` 出向连接（排除自身 `LISTEN` 入站）；为空返回 `NoLoopbackConnection`；
/// 2. 逐条核验反向入向记录：0 匹配返回 `UnresolvedLoopbackPeer`，同四元组多 `(endpoint, pid)` 返回 `SharedFdAmbiguity`；
/// 3. 对去重后的唯一对端列表逐个调用 `classify_peer`：
///    - `Unreadable` → 立即 `Rejected(UnresolvedLoopbackPeer)`；
///    - `OpenCodeCandidate` → 纳入候选；
///    - `NonOpenCodeThirdParty` → 调用 `check_proxy_forwarding(peer.pid)`，仅 `NoForwardToOpenCode` 才允许豁免并置 `proxy_exempted = true`；
/// 4. 恰有 1 个 OpenCode 候选返回 `Unique`，0 个返回 `NoOpenCodePeer`，≥ 2 个返回 `MultiOpenCodePeers`。
pub(crate) fn select_established_peer_with_proxy_exemption(
    tui_pid: u32,
    rows: &[Connection],
    mut classify_peer: impl FnMut(Peer) -> PeerClass,
    mut check_proxy_forwarding: impl FnMut(u32) -> ProxyForwardCheck,
) -> PeerSelectionOutcome {
    let outgoing = extract_outgoing_loopback(tui_pid, rows);
    if outgoing.is_empty() {
        return PeerSelectionOutcome::Rejected(PeerRejectReason::NoLoopbackConnection);
    }

    let mut unique_peers: Vec<Peer> = Vec::new();
    for (local, remote) in outgoing {
        let mut matched_for_flow: Option<Peer> = None;
        for row in rows {
            if row.pid == 0 || row.pid == tui_pid || row.remote.port() == 0 {
                continue;
            }
            let rev_local = normalize_addr(row.local);
            let rev_remote = normalize_addr(row.remote);
            if rev_local == remote && rev_remote == local {
                let candidate = Peer {
                    endpoint: rev_local,
                    pid: row.pid,
                };
                if matched_for_flow.is_some_and(|previous| previous != candidate) {
                    return PeerSelectionOutcome::Rejected(PeerRejectReason::SharedFdAmbiguity);
                }
                matched_for_flow = Some(candidate);
            }
        }
        let Some(peer) = matched_for_flow else {
            return PeerSelectionOutcome::Rejected(PeerRejectReason::UnresolvedLoopbackPeer);
        };
        let norm_peer = Peer {
            endpoint: normalize_addr(peer.endpoint),
            pid: peer.pid,
        };
        if !unique_peers.contains(&norm_peer) {
            unique_peers.push(norm_peer);
        }
    }

    let mut opencode_candidates: Vec<Peer> = Vec::new();
    let mut proxy_exempted = false;
    for peer in unique_peers {
        match classify_peer(peer) {
            PeerClass::Unreadable => {
                return PeerSelectionOutcome::Rejected(PeerRejectReason::UnresolvedLoopbackPeer);
            }
            PeerClass::OpenCodeCandidate => {
                opencode_candidates.push(peer);
            }
            PeerClass::NonOpenCodeThirdParty => match check_proxy_forwarding(peer.pid) {
                ProxyForwardCheck::ForwardsToOpenCode => {
                    return PeerSelectionOutcome::Rejected(
                        PeerRejectReason::ProxyForwardsToOpenCode,
                    );
                }
                ProxyForwardCheck::ScanIncomplete => {
                    return PeerSelectionOutcome::Rejected(PeerRejectReason::ScanIncomplete);
                }
                ProxyForwardCheck::NoForwardToOpenCode => {
                    proxy_exempted = true;
                }
            },
        }
    }

    match opencode_candidates.len() {
        1 => PeerSelectionOutcome::Unique {
            peer: opencode_candidates[0],
            proxy_exempted,
        },
        0 => PeerSelectionOutcome::Rejected(PeerRejectReason::NoOpenCodePeer),
        _ => PeerSelectionOutcome::Rejected(PeerRejectReason::MultiOpenCodePeers),
    }
}

/// 启动形态由窗口参数决定，与凭据是否取自登记服务无关。
#[cfg_attr(not(any(windows, test)), allow(dead_code))] // WP-4/WP-6 接入 macOS 启动形态判定
pub(crate) fn launch_form(
    actual: SocketAddr,
    explicit: Option<SocketAddr>,
) -> Option<&'static str> {
    let actual = normalize_addr(actual);
    match explicit {
        Some(endpoint) if normalize_addr(endpoint) == actual => Some(LAUNCH_EXPLICIT),
        Some(_) => None,
        None => Some(LAUNCH_MANAGED),
    }
}

/// 判定服务凭据来源（显式端点不符或登记端口发生 PID 换代一律拒绝）。
#[cfg_attr(not(any(windows, test)), allow(dead_code))] // WP-4/WP-6 接入 macOS 7B 双轨互斥分流
pub(crate) fn credential_source(
    actual: (SocketAddr, u32),
    registered: Option<(SocketAddr, u32)>,
    explicit: Option<SocketAddr>,
) -> Option<CredentialSource> {
    let actual_addr = normalize_addr(actual.0);
    let actual_norm = (actual_addr, actual.1);
    if explicit.is_some_and(|endpoint| normalize_addr(endpoint) != actual_addr) {
        return None;
    }
    match registered.map(|(addr, pid)| (normalize_addr(addr), pid)) {
        Some(identity) if identity == actual_norm => Some(CredentialSource::Registered),
        // 登记端口相同但 PID 不符不是独立服务，而是未验证的换代。
        Some((endpoint, _)) if endpoint == actual_addr => None,
        _ if explicit.is_some() => Some(CredentialSource::Explicit),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    const TUI_PID: u32 = 10_100;
    const SERVICE_A_PID: u32 = 20_100;
    const SERVICE_B_PID: u32 = 20_200;
    const TUI_PORT_1: u16 = 41_100;
    const TUI_PORT_2: u16 = 41_101;
    const SERVICE_A_PORT: u16 = 3_100;
    const SERVICE_B_PORT: u16 = 3_200;

    fn v4(port: u16) -> SocketAddr {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)
    }

    fn v6(port: u16) -> SocketAddr {
        SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), port)
    }

    fn v4_mapped(port: u16) -> SocketAddr {
        SocketAddr::new(IpAddr::V6(Ipv4Addr::LOCALHOST.to_ipv6_mapped()), port)
    }

    fn listen_v4_any(pid: u32, port: u16) -> Connection {
        Connection {
            pid,
            local: SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port),
            remote: SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
        }
    }

    fn listen_v6_any(pid: u32, port: u16) -> Connection {
        Connection {
            pid,
            local: SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), port),
            remote: SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0),
        }
    }

    fn conn(pid: u32, local: SocketAddr, remote: SocketAddr) -> Connection {
        Connection { pid, local, remote }
    }

    #[test]
    fn peer_target_selects_single_service_ipv4_ipv6_and_mapped() {
        let rows_v4 = [
            conn(TUI_PID, v4(TUI_PORT_1), v4(SERVICE_A_PORT)),
            conn(SERVICE_A_PID, v4(SERVICE_A_PORT), v4(TUI_PORT_1)),
            listen_v4_any(SERVICE_A_PID, SERVICE_A_PORT),
        ];
        assert_eq!(
            select_established_peer(TUI_PID, &rows_v4),
            Some(Peer {
                endpoint: v4(SERVICE_A_PORT),
                pid: SERVICE_A_PID,
            })
        );

        let rows_v6 = [
            conn(TUI_PID, v6(TUI_PORT_1), v6(SERVICE_A_PORT)),
            conn(SERVICE_A_PID, v6(SERVICE_A_PORT), v6(TUI_PORT_1)),
            listen_v6_any(SERVICE_A_PID, SERVICE_A_PORT),
        ];
        assert_eq!(
            select_established_peer(TUI_PID, &rows_v6),
            Some(Peer {
                endpoint: v6(SERVICE_A_PORT),
                pid: SERVICE_A_PID,
            })
        );

        let rows_mapped = [
            conn(TUI_PID, v4_mapped(TUI_PORT_1), v4_mapped(SERVICE_A_PORT)),
            conn(SERVICE_A_PID, v4(SERVICE_A_PORT), v4(TUI_PORT_1)),
        ];
        assert_eq!(
            select_established_peer(TUI_PID, &rows_mapped),
            Some(Peer {
                endpoint: v4(SERVICE_A_PORT),
                pid: SERVICE_A_PID,
            })
        );
    }

    #[test]
    fn peer_target_excludes_own_listen_inbound_for_dual_stack() {
        let observer_port = 52_100;
        let rows_v4_any = [
            conn(TUI_PID, v4(TUI_PORT_1), v4(SERVICE_A_PORT)),
            conn(SERVICE_A_PID, v4(SERVICE_A_PORT), v4(TUI_PORT_1)),
            listen_v4_any(TUI_PID, observer_port),
            conn(TUI_PID, v4(observer_port), v4(53_100)),
            conn(99_001, v4(53_100), v4(observer_port)),
        ];
        assert_eq!(
            select_established_peer(TUI_PID, &rows_v4_any),
            Some(Peer {
                endpoint: v4(SERVICE_A_PORT),
                pid: SERVICE_A_PID,
            })
        );

        let rows_v6_any = [
            conn(TUI_PID, v4(TUI_PORT_1), v4(SERVICE_A_PORT)),
            conn(SERVICE_A_PID, v4(SERVICE_A_PORT), v4(TUI_PORT_1)),
            listen_v6_any(TUI_PID, observer_port),
            conn(TUI_PID, v4(observer_port), v4(53_100)),
            conn(99_001, v4(53_100), v4(observer_port)),
        ];
        assert_eq!(
            select_established_peer(TUI_PID, &rows_v6_any),
            Some(Peer {
                endpoint: v4(SERVICE_A_PORT),
                pid: SERVICE_A_PID,
            })
        );
    }

    #[test]
    fn peer_target_rejects_two_services_complete() {
        let rows = [
            conn(TUI_PID, v4(TUI_PORT_1), v4(SERVICE_A_PORT)),
            conn(SERVICE_A_PID, v4(SERVICE_A_PORT), v4(TUI_PORT_1)),
            conn(TUI_PID, v4(TUI_PORT_2), v4(SERVICE_B_PORT)),
            conn(SERVICE_B_PID, v4(SERVICE_B_PORT), v4(TUI_PORT_2)),
        ];
        assert_eq!(select_established_peer(TUI_PID, &rows), None);
    }

    #[test]
    fn peer_target_b2_rejects_when_second_service_reverse_row_is_missing() {
        // B2 核心回归：W 同时连 A 和 B，但 B 的反向入向记录缺失时绝不误放行 A。
        let rows = [
            conn(TUI_PID, v4(TUI_PORT_1), v4(SERVICE_A_PORT)),
            conn(SERVICE_A_PID, v4(SERVICE_A_PORT), v4(TUI_PORT_1)),
            conn(TUI_PID, v4(TUI_PORT_2), v4(SERVICE_B_PORT)),
        ];
        assert_eq!(select_established_peer(TUI_PID, &rows), None);

        // 即使缺失反向记录的连接排在前面也同样返回 None。
        let reversed_order = [
            conn(TUI_PID, v4(TUI_PORT_2), v4(SERVICE_B_PORT)),
            conn(TUI_PID, v4(TUI_PORT_1), v4(SERVICE_A_PORT)),
            conn(SERVICE_A_PID, v4(SERVICE_A_PORT), v4(TUI_PORT_1)),
        ];
        assert_eq!(select_established_peer(TUI_PID, &reversed_order), None);
    }

    #[test]
    fn peer_target_rejects_shared_four_tuple_with_two_live_pids() {
        let rows = [
            conn(TUI_PID, v4(TUI_PORT_1), v4(SERVICE_A_PORT)),
            conn(SERVICE_A_PID, v4(SERVICE_A_PORT), v4(TUI_PORT_1)),
            conn(SERVICE_B_PID, v4(SERVICE_A_PORT), v4(TUI_PORT_1)),
        ];
        assert_eq!(select_established_peer(TUI_PID, &rows), None);
    }

    #[test]
    fn peer_target_rejects_empty_listen_only_pid_zero_and_self_loop() {
        assert_eq!(select_established_peer(TUI_PID, &[]), None);
        assert_eq!(
            select_established_peer(
                0,
                &[
                    conn(0, v4(TUI_PORT_1), v4(SERVICE_A_PORT)),
                    conn(SERVICE_A_PID, v4(SERVICE_A_PORT), v4(TUI_PORT_1)),
                ]
            ),
            None
        );
        assert_eq!(
            select_established_peer(
                TUI_PID,
                &[
                    listen_v4_any(TUI_PID, TUI_PORT_1),
                    listen_v4_any(SERVICE_A_PID, SERVICE_A_PORT),
                ]
            ),
            None
        );
        // 反向 PID 为 0 或等于 tui_pid 时均不计入有效对端。
        assert_eq!(
            select_established_peer(
                TUI_PID,
                &[
                    conn(TUI_PID, v4(TUI_PORT_1), v4(SERVICE_A_PORT)),
                    conn(0, v4(SERVICE_A_PORT), v4(TUI_PORT_1)),
                ]
            ),
            None
        );
        assert_eq!(
            select_established_peer(
                TUI_PID,
                &[
                    conn(TUI_PID, v4(TUI_PORT_1), v4(SERVICE_A_PORT)),
                    conn(TUI_PID, v4(SERVICE_A_PORT), v4(TUI_PORT_1)),
                ]
            ),
            None
        );
    }

    #[test]
    fn peer_target_launch_form_and_credential_source_cover_all_branches() {
        let a = (v4(SERVICE_A_PORT), SERVICE_A_PID);
        let b = (v4(SERVICE_B_PORT), SERVICE_B_PID);

        // launch_form：无显式参数 → managed；显式一致（含 mapped IPv4）→ explicit；不一致 → None。
        assert_eq!(launch_form(a.0, None), Some(LAUNCH_MANAGED));
        assert_eq!(launch_form(a.0, Some(a.0)), Some(LAUNCH_EXPLICIT));
        assert_eq!(
            launch_form(a.0, Some(v4_mapped(SERVICE_A_PORT))),
            Some(LAUNCH_EXPLICIT)
        );
        assert_eq!(launch_form(a.0, Some(b.0)), None);

        // credential_source：覆盖 Registered / Explicit / 端点不符 / 登记端口换代。
        assert_eq!(
            credential_source(a, Some(a), None),
            Some(CredentialSource::Registered)
        );
        assert_eq!(
            credential_source(a, Some(a), Some(a.0)),
            Some(CredentialSource::Registered)
        );
        assert_eq!(
            credential_source(a, Some((v4_mapped(SERVICE_A_PORT), SERVICE_A_PID)), None),
            Some(CredentialSource::Registered)
        );
        assert_eq!(
            credential_source(b, Some(a), Some(b.0)),
            Some(CredentialSource::Explicit)
        );
        assert_eq!(
            credential_source(b, None, Some(b.0)),
            Some(CredentialSource::Explicit)
        );
        // 显式参数与实际连接不符 → None。
        assert_eq!(credential_source(a, Some(a), Some(b.0)), None);
        // 实际连接到未登记服务且无显式参数 → None。
        assert_eq!(credential_source(b, Some(a), None), None);
        // 登记端口相同但 PID 换代 → None（无论是否带 explicit）。
        assert_eq!(credential_source((a.0, SERVICE_B_PID), Some(a), None), None);
        assert_eq!(
            credential_source((a.0, SERVICE_B_PID), Some(a), Some(a.0)),
            None
        );
    }

    #[test]
    fn peer_target_b12_resolve_attribution_track_enforces_7b_mutual_exclusion() {
        let a = (v4(SERVICE_A_PORT), SERVICE_A_PID);
        let b = (v4(SERVICE_B_PORT), SERVICE_B_PID);

        // 1. managed + registered 唯一命中 → PhysicalV2（无视 h02_registered）。
        assert_eq!(
            resolve_attribution_track(Some(LAUNCH_MANAGED), Some(a), Some(a), None, false),
            AttributionTrackDecision::Track(AttributionTrack::PhysicalV2)
        );
        assert_eq!(
            resolve_attribution_track(Some(LAUNCH_MANAGED), Some(a), Some(a), None, true),
            AttributionTrackDecision::Track(AttributionTrack::PhysicalV2)
        );
        // 2. managed 物理对端缺失/不符 → 只读拒写，绝不回退 H02Legacy（即使 h02_registered=true）。
        assert!(matches!(
            resolve_attribution_track(Some(LAUNCH_MANAGED), None, Some(a), None, true),
            AttributionTrackDecision::ReadOnly("physical_peer_unverified")
        ));
        assert!(matches!(
            resolve_attribution_track(Some(LAUNCH_MANAGED), Some(b), Some(a), None, true),
            AttributionTrackDecision::ReadOnly("registered_peer_mismatch")
        ));
        // 3. managed 却携带 explicit_endpoint → 形态歧义拒写。
        assert!(matches!(
            resolve_attribution_track(Some(LAUNCH_MANAGED), Some(a), Some(a), Some(a.0), true),
            AttributionTrackDecision::ReadOnly("launch_form_ambiguous")
        ));
        // 4. explicit 连向已登记端口且 H02 已登记 → 只能走 H02Legacy（绝不借用 PhysicalV2）。
        assert_eq!(
            resolve_attribution_track(Some(LAUNCH_EXPLICIT), Some(a), Some(a), Some(a.0), true),
            AttributionTrackDecision::Track(AttributionTrack::H02Legacy)
        );
        // 5. explicit 连向已登记端口但未登记 H02 → 只读（不得借物理链免登记放行）。
        assert!(matches!(
            resolve_attribution_track(Some(LAUNCH_EXPLICIT), Some(a), Some(a), Some(a.0), false),
            AttributionTrackDecision::ReadOnly("explicit_h02_not_registered")
        ));
        // 6. explicit 端点与物理连接不符 / 登记端口 PID 换代 → 只读。
        assert!(matches!(
            resolve_attribution_track(Some(LAUNCH_EXPLICIT), Some(b), Some(a), Some(a.0), true),
            AttributionTrackDecision::ReadOnly("explicit_endpoint_mismatch")
        ));
        assert!(matches!(
            resolve_attribution_track(
                Some(LAUNCH_EXPLICIT),
                Some((a.0, SERVICE_B_PID)),
                Some(a),
                Some(a.0),
                true,
            ),
            AttributionTrackDecision::ReadOnly("registered_pid_mismatch")
        ));
        // 7. argv 不可读或未知形态词 → 只读。
        assert!(matches!(
            resolve_attribution_track(None, Some(a), Some(a), None, true),
            AttributionTrackDecision::ReadOnly("argv_unreadable_or_ambiguous")
        ));
        assert!(matches!(
            resolve_attribution_track(Some("standalone"), Some(a), Some(a), None, true),
            AttributionTrackDecision::ReadOnly("launch_form_ambiguous")
        ));
        assert_eq!(
            AttributionTrack::parse("physical_v2"),
            Some(AttributionTrack::PhysicalV2)
        );
        assert_eq!(
            AttributionTrack::parse("h02_legacy"),
            Some(AttributionTrack::H02Legacy)
        );
        assert_eq!(AttributionTrack::parse("other"), None);
        assert_eq!(AttributionTrack::PhysicalV2.as_str(), "physical_v2");
        assert_eq!(AttributionTrack::H02Legacy.as_str(), "h02_legacy");
    }

    #[test]
    fn peer_target_is_opencode_executable_name_cross_platform() {
        assert!(is_opencode_executable_name("/opt/homebrew/bin/opencode"));
        assert!(is_opencode_executable_name("/usr/local/bin/OpenCode"));
        assert!(is_opencode_executable_name(
            r"C:\Users\demo\bin\opencode.exe"
        ));
        assert!(is_opencode_executable_name(
            r"C:\Users\demo\bin\OPENCODE.EXE"
        ));
        assert!(is_opencode_executable_name("opencode"));
        assert!(is_opencode_executable_name("opencode.exe"));
        assert!(!is_opencode_executable_name(
            "/Applications/Aurora Slim.app/Contents/MacOS/Aurora Slim"
        ));
        assert!(!is_opencode_executable_name(r"C:\bin\opencode-helper.exe"));
        assert!(!is_opencode_executable_name(""));
        assert!(!is_opencode_executable_name("/"));
    }

    #[test]
    fn peer_target_proxy_exemption_covers_all_four_mandatory_cases() {
        let proxy_pid = 30_001;
        let proxy_port = 29_290;
        let root_pid = 40_001;
        let root_port = 55_555;

        // 1. TUI -> OpenCode(A) + AuroraProxy（不转发至 OpenCode）→ 唯一命中 A 且标记 proxy_exempted=true。
        let rows_with_proxy = [
            conn(TUI_PID, v4(TUI_PORT_1), v4(SERVICE_A_PORT)),
            conn(SERVICE_A_PID, v4(SERVICE_A_PORT), v4(TUI_PORT_1)),
            conn(TUI_PID, v4(TUI_PORT_2), v4(proxy_port)),
            conn(proxy_pid, v4(proxy_port), v4(TUI_PORT_2)),
        ];
        assert_eq!(
            select_established_peer_with_proxy_exemption(
                TUI_PID,
                &rows_with_proxy,
                |peer| {
                    if peer.pid == SERVICE_A_PID {
                        PeerClass::OpenCodeCandidate
                    } else {
                        PeerClass::NonOpenCodeThirdParty
                    }
                },
                |pid| {
                    assert_eq!(pid, proxy_pid);
                    ProxyForwardCheck::NoForwardToOpenCode
                },
            ),
            PeerSelectionOutcome::Unique {
                peer: Peer {
                    endpoint: v4(SERVICE_A_PORT),
                    pid: SERVICE_A_PID,
                },
                proxy_exempted: true,
            }
        );

        // 2. TUI -> OpenCode(A) + ReverseProxy（转发至 OpenCode B）→ ProxyForwardsToOpenCode。
        assert_eq!(
            select_established_peer_with_proxy_exemption(
                TUI_PID,
                &rows_with_proxy,
                |peer| {
                    if peer.pid == SERVICE_A_PID {
                        PeerClass::OpenCodeCandidate
                    } else {
                        PeerClass::NonOpenCodeThirdParty
                    }
                },
                |_| ProxyForwardCheck::ForwardsToOpenCode,
            ),
            PeerSelectionOutcome::Rejected(PeerRejectReason::ProxyForwardsToOpenCode)
        );

        // 2b. 代理自身扫描不完整 → ScanIncomplete。
        assert_eq!(
            select_established_peer_with_proxy_exemption(
                TUI_PID,
                &rows_with_proxy,
                |peer| {
                    if peer.pid == SERVICE_A_PID {
                        PeerClass::OpenCodeCandidate
                    } else {
                        PeerClass::NonOpenCodeThirdParty
                    }
                },
                |_| ProxyForwardCheck::ScanIncomplete,
            ),
            PeerSelectionOutcome::Rejected(PeerRejectReason::ScanIncomplete)
        );

        // 3. TUI -> OpenCode(A) + UnreadableRootPeer → UnresolvedLoopbackPeer。
        let rows_with_root = [
            conn(TUI_PID, v4(TUI_PORT_1), v4(SERVICE_A_PORT)),
            conn(SERVICE_A_PID, v4(SERVICE_A_PORT), v4(TUI_PORT_1)),
            conn(TUI_PID, v4(TUI_PORT_2), v4(root_port)),
            conn(root_pid, v4(root_port), v4(TUI_PORT_2)),
        ];
        assert_eq!(
            select_established_peer_with_proxy_exemption(
                TUI_PID,
                &rows_with_root,
                |peer| {
                    if peer.pid == SERVICE_A_PID {
                        PeerClass::OpenCodeCandidate
                    } else {
                        PeerClass::Unreadable
                    }
                },
                |_| panic!("Unreadable 对端不得误入代理豁免检查"),
            ),
            PeerSelectionOutcome::Rejected(PeerRejectReason::UnresolvedLoopbackPeer)
        );

        // 4a. TUI -> OpenCode(A) + OpenCode(B)（反向记录完整）→ MultiOpenCodePeers。
        let rows_two_oc = [
            conn(TUI_PID, v4(TUI_PORT_1), v4(SERVICE_A_PORT)),
            conn(SERVICE_A_PID, v4(SERVICE_A_PORT), v4(TUI_PORT_1)),
            conn(TUI_PID, v4(TUI_PORT_2), v4(SERVICE_B_PORT)),
            conn(SERVICE_B_PID, v4(SERVICE_B_PORT), v4(TUI_PORT_2)),
        ];
        assert_eq!(
            select_established_peer_with_proxy_exemption(
                TUI_PID,
                &rows_two_oc,
                |_| PeerClass::OpenCodeCandidate,
                |_| panic!("OpenCode 候选不得走代理检查"),
            ),
            PeerSelectionOutcome::Rejected(PeerRejectReason::MultiOpenCodePeers)
        );

        // 4b. TUI -> OpenCode(A) + OpenCode(B)（B 缺失反向记录）→ UnresolvedLoopbackPeer。
        let rows_two_oc_missing = [
            conn(TUI_PID, v4(TUI_PORT_1), v4(SERVICE_A_PORT)),
            conn(SERVICE_A_PID, v4(SERVICE_A_PORT), v4(TUI_PORT_1)),
            conn(TUI_PID, v4(TUI_PORT_2), v4(SERVICE_B_PORT)),
        ];
        assert_eq!(
            select_established_peer_with_proxy_exemption(
                TUI_PID,
                &rows_two_oc_missing,
                |_| PeerClass::OpenCodeCandidate,
                |_| ProxyForwardCheck::NoForwardToOpenCode,
            ),
            PeerSelectionOutcome::Rejected(PeerRejectReason::UnresolvedLoopbackPeer)
        );

        // 5. 附加覆盖：无回环连接、共享 FD 歧义、仅代理无 OpenCode。
        assert_eq!(
            select_established_peer_with_proxy_exemption(
                TUI_PID,
                &[],
                |_| PeerClass::OpenCodeCandidate,
                |_| ProxyForwardCheck::NoForwardToOpenCode,
            ),
            PeerSelectionOutcome::Rejected(PeerRejectReason::NoLoopbackConnection)
        );
        let rows_shared_fd = [
            conn(TUI_PID, v4(TUI_PORT_1), v4(SERVICE_A_PORT)),
            conn(SERVICE_A_PID, v4(SERVICE_A_PORT), v4(TUI_PORT_1)),
            conn(SERVICE_B_PID, v4(SERVICE_A_PORT), v4(TUI_PORT_1)),
        ];
        assert_eq!(
            select_established_peer_with_proxy_exemption(
                TUI_PID,
                &rows_shared_fd,
                |_| PeerClass::OpenCodeCandidate,
                |_| ProxyForwardCheck::NoForwardToOpenCode,
            ),
            PeerSelectionOutcome::Rejected(PeerRejectReason::SharedFdAmbiguity)
        );
        let rows_only_proxy = [
            conn(TUI_PID, v4(TUI_PORT_2), v4(proxy_port)),
            conn(proxy_pid, v4(proxy_port), v4(TUI_PORT_2)),
        ];
        assert_eq!(
            select_established_peer_with_proxy_exemption(
                TUI_PID,
                &rows_only_proxy,
                |_| PeerClass::NonOpenCodeThirdParty,
                |_| ProxyForwardCheck::NoForwardToOpenCode,
            ),
            PeerSelectionOutcome::Rejected(PeerRejectReason::NoOpenCodePeer)
        );

        // 6. matches_listen_endpoint 兼容通配监听与 IPv4-mapped。
        assert!(matches_listen_endpoint(
            v4(SERVICE_A_PORT),
            &[listen_v4_any(SERVICE_A_PID, SERVICE_A_PORT).local]
        ));
        assert!(matches_listen_endpoint(
            v4_mapped(SERVICE_A_PORT),
            &[listen_v6_any(SERVICE_A_PID, SERVICE_A_PORT).local]
        ));
        assert!(!matches_listen_endpoint(
            v4(SERVICE_B_PORT),
            &[v4(SERVICE_A_PORT)]
        ));
    }

    #[test]
    fn peer_target_classify_proxy_outgoing_fails_closed_on_unverified_and_unknown_listeners() {
        let oc_port = 3_100;
        let unverified_port = 3_200;
        let helper_port = 3_300;
        let unknown_port = 3_400;

        let oc = [listen_v4_any(SERVICE_A_PID, oc_port).local];
        let unverified = [v4(unverified_port)];
        let helper = [v4(helper_port)];

        // 无出向连接 → 安全豁免。
        assert_eq!(
            classify_proxy_outgoing(&[], &oc, &unverified, &helper),
            ProxyForwardCheck::NoForwardToOpenCode
        );
        // 仅连向已核验非 OpenCode helper（存在无关 unverified 监听不影响）→ 安全豁免。
        assert_eq!(
            classify_proxy_outgoing(&[(v4(50_001), v4(helper_port))], &oc, &unverified, &helper),
            ProxyForwardCheck::NoForwardToOpenCode
        );
        // 连向 unverified 监听（镜像不可读/元数据或 SHA 失败）→ ScanIncomplete。
        assert_eq!(
            classify_proxy_outgoing(
                &[(v4(50_002), v4(unverified_port))],
                &oc,
                &unverified,
                &helper
            ),
            ProxyForwardCheck::ScanIncomplete
        );
        // 连向不在任何列表中的未知端点（扫描窗内新启动或被跳过进程）→ ScanIncomplete。
        assert_eq!(
            classify_proxy_outgoing(&[(v4(50_003), v4(unknown_port))], &oc, &unverified, &helper),
            ProxyForwardCheck::ScanIncomplete
        );
        // 同端口若同时命中 OpenCode 与其他集合，OpenCode 优先级最高 → ForwardsToOpenCode。
        assert_eq!(
            classify_proxy_outgoing(
                &[(v4(50_004), v4(oc_port))],
                &oc,
                &[v4(oc_port)],
                &[v4(oc_port)]
            ),
            ProxyForwardCheck::ForwardsToOpenCode
        );
    }
}
