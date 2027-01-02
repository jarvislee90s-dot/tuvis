//! 双端（Windows / macOS）共享逐窗管道的极薄操作系统原语门面。
//!
//! 仅做平台原语转发，不含任何业务状态机或第二份策略实现：
//! - Windows 转发至 `windows_target` / `windows_admission` / `binding_key_windows`；
//! - macOS 转发至 `macos_tcp_table` / `macos_process` / `macos_send` / `managed_admission` / `binding_key_macos`。

use std::net::SocketAddr;
use std::sync::Arc;

use zeroize::Zeroizing;

use super::bridge::{BridgeRuntime, PeerBridgeStatus};
use super::types::{NativeError, NativeOperationId};
use crate::remote::pairing::DeviceStore;

pub(crate) use super::managed_admission::{
    platform_word, LocalQueueForm, ManagedHubDecision, ManagedHubFacts,
};
#[cfg(target_os = "macos")]
pub(crate) use super::managed_admission::{AdmissionEvidence, AdmissionOperation};
#[cfg(target_os = "macos")]
pub(crate) use super::peer_target::PeerRejectReason;
pub(crate) use super::peer_target::{
    credential_source, launch_form, CredentialSource, PeerSelectionOutcome, VerifiedPeer,
};
#[cfg(windows)]
pub(crate) use super::windows_admission::{
    WindowsAdmissionEvidence as AdmissionEvidence, WindowsAdmissionOperation as AdmissionOperation,
};

/// 将 TCP 物理归属拒绝原因映射为稳定的脱敏诊断词（供 C3 只读视图与 R2-WP4 S3 节点复用）。
#[cfg(target_os = "macos")]
pub(crate) fn peer_reject_reason_word(reason: PeerRejectReason) -> &'static str {
    match reason {
        PeerRejectReason::NoLoopbackConnection => "no_loopback_connection",
        PeerRejectReason::ScanIncomplete => "tcp_scan_incomplete",
        PeerRejectReason::UnresolvedLoopbackPeer => "unresolved_loopback_peer",
        PeerRejectReason::SharedFdAmbiguity => "shared_fd_ambiguity",
        PeerRejectReason::MultiOpenCodePeers => "multi_opencode_peers",
        PeerRejectReason::ProxyForwardsToOpenCode => "proxy_forwards_to_opencode",
        PeerRejectReason::NoOpenCodePeer => "no_opencode_peer",
        PeerRejectReason::GenerationDrifted => "window_generation_mismatch",
    }
}

/// 跨平台进程存活三态事实（读取失败绝不等同于进程死亡）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProcessAliveState {
    Alive,
    Absent,
    ReadFailure,
}

/// 仅用于已识别的 TUI 窗口。后台服务不依赖终端，不能套用这道门。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TerminalPresence {
    Live,
    Closed,
    Unknown,
}

/// 核验冻结的原生创建代际，平台读取失败不等于原窗已经关闭。
pub(crate) fn terminal_presence(pid: u32, creation: u64) -> TerminalPresence {
    let candidate = terminal_candidate(pid, creation);
    #[cfg(windows)]
    if candidate == TerminalPresence::Live
        && crate::monitor::opencode_observation::windows_observer_host(pid, creation).is_none()
    {
        return TerminalPresence::Unknown;
    }
    candidate
}

/// 仅供采集前后核对候选。Windows 的 tty 事实要到验收同一 /current 时才存在。
pub(crate) fn terminal_candidate(pid: u32, creation: u64) -> TerminalPresence {
    if pid == 0 || creation == 0 {
        return TerminalPresence::Unknown;
    }
    #[cfg(target_os = "macos")]
    {
        super::macos_process::terminal_presence(pid, creation)
    }
    #[cfg(windows)]
    {
        match super::windows_target::checked_process_creation(pid) {
            Ok(current) if current == creation => TerminalPresence::Live,
            Ok(_) | Err(ProcessAliveState::Absent) => TerminalPresence::Closed,
            Err(_) => TerminalPresence::Unknown,
        }
    }
}

/// 采样 `tui_pid` 的唯一回环 TCP 服务对端（含本机代理安全豁免与结构化拒绝原因）。
pub(crate) fn established_service_peer_detailed(
    tui_pid: u32,
    registered_peer: Option<(SocketAddr, u32)>,
    explicit_endpoint: Option<SocketAddr>,
) -> PeerSelectionOutcome {
    #[cfg(windows)]
    {
        super::windows_target::established_service_peer_detailed(
            tui_pid,
            registered_peer,
            explicit_endpoint,
        )
    }
    #[cfg(target_os = "macos")]
    {
        let hint_buf: [u32; 1];
        let hints: &[u32] = match registered_peer {
            Some((_, pid)) if pid != 0 => {
                hint_buf = [pid];
                &hint_buf
            }
            _ => &[],
        };
        super::macos_tcp_table::established_service_peer_detailed(
            tui_pid,
            hints,
            registered_peer,
            explicit_endpoint,
        )
    }
}

/// 核验已建立回环连接 `(local -> remote)` 的唯一服务端 acceptor PID。
pub(crate) fn established_acceptor(local: SocketAddr, remote: SocketAddr) -> Option<u32> {
    #[cfg(windows)]
    {
        super::windows_target::established_acceptor(local, remote)
    }
    #[cfg(target_os = "macos")]
    {
        super::macos_tcp_table::established_acceptor(local, remote)
    }
}

/// 读取进程原始创建代际（Windows：100ns `FILETIME`；macOS：微秒 `PROC_PIDTBSDINFO`）。
pub(crate) fn process_creation(pid: u32) -> Option<u64> {
    #[cfg(windows)]
    {
        super::windows_target::process_creation(pid)
    }
    #[cfg(target_os = "macos")]
    {
        super::macos_process::process_creation(pid)
    }
}

/// 将平台原始创建代际转换为 Unix 毫秒时间戳。
///
/// - Windows：`FILETIME`（100ns，自 1601-01-01 起）→ `(creation / 10_000).checked_sub(11_644_473_600_000)`；
/// - macOS：微秒（自 1970-01-01 起）→ `Some(creation / 1_000)`。
pub(crate) fn process_creation_to_unix_ms(creation: u64) -> Option<u64> {
    #[cfg(windows)]
    {
        (creation / 10_000).checked_sub(11_644_473_600_000)
    }
    #[cfg(target_os = "macos")]
    {
        Some(creation / 1_000)
    }
}

/// 读取进程可执行镜像小写 64 位 SHA-256。
#[allow(dead_code)]
pub(crate) fn process_executable_sha256(pid: u32) -> Option<String> {
    #[cfg(windows)]
    {
        super::windows_target::process_executable_sha256(pid)
    }
    #[cfg(target_os = "macos")]
    {
        super::macos_process::process_executable_sha256(pid)
    }
}

/// 读取指定窗口进程 `argv` 中显式 `--server` 端点；`--standalone` 或畸形参数 fail-closed 拒写。
pub(crate) fn explicit_endpoint(pid: u32) -> Result<Option<reqwest::Url>, NativeError> {
    #[cfg(windows)]
    {
        use std::path::Path;
        use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

        let unverified = || {
            NativeError::new(
                super::types::codes::OC_RUNTIME_UNVERIFIED,
                "the OpenCode window's local service connection could not be verified",
            )
        };
        let mut system = System::new();
        let spid = Pid::from_u32(pid);
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[spid]),
            true,
            ProcessRefreshKind::nothing()
                .with_cmd(UpdateKind::Always)
                .with_exe(UpdateKind::Always),
        );
        let process = system.process(spid).ok_or_else(unverified)?;
        let executable = process
            .exe()
            .and_then(Path::file_stem)
            .and_then(|stem| stem.to_str());
        if !executable.is_some_and(|stem| stem.eq_ignore_ascii_case("opencode"))
            || process.cmd().is_empty()
        {
            return Err(unverified());
        }
        let mut args = process.cmd().iter().skip(1).map(|arg| arg.to_str());
        let mut server = None;
        while let Some(arg) = args.next() {
            let arg = arg.ok_or_else(unverified)?;
            if arg == "--" {
                break;
            }
            if arg == "--standalone" || arg.starts_with("--standalone=") {
                return Err(unverified());
            }
            let endpoint = if arg == "--server" {
                Some(args.next().flatten().ok_or_else(unverified)?)
            } else {
                arg.strip_prefix("--server=")
            };
            if let Some(endpoint) = endpoint {
                if server.is_some() {
                    return Err(unverified());
                }
                server = Some(reqwest::Url::parse(endpoint).map_err(|_| unverified())?);
            }
        }
        Ok(server)
    }
    #[cfg(target_os = "macos")]
    {
        let argv = super::macos_process::process_argv(pid).map_err(|_| {
            NativeError::new(
                super::types::codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED,
                "failed to read tui argv via KERN_PROCARGS2",
            )
        })?;
        super::macos_send::parse_explicit_server_arg(&argv)
    }
}

/// 平台安装级绑定密钥加载/初始化转发（正式构建直连系统凭据库）。
#[allow(dead_code)]
pub(crate) fn load_or_create_binding_key(
    store: &DeviceStore,
) -> Result<Arc<Zeroizing<[u8; 32]>>, NativeError> {
    #[cfg(all(windows, not(debug_assertions)))]
    {
        super::binding_key_windows::load_or_create(store)
            .map_err(|_| super::attribution_evidence::unproven_error())
    }
    #[cfg(all(windows, debug_assertions))]
    {
        let _ = store;
        Ok(Arc::new(Zeroizing::new([0x42u8; 32])))
    }
    #[cfg(target_os = "macos")]
    {
        super::binding_key_macos::load_or_create(store)
    }
}

/// 按目标 `(pid, creation)` 核验桥连接状态，不能借另一在线服务的握手。
pub(crate) fn bridge_peer_status(bridge: &BridgeRuntime, peer: VerifiedPeer) -> PeerBridgeStatus {
    bridge.peer_status(peer)
}

/// 发起按目标 `(pid, creation)` 绑定的桥会话确认并返回可复核 pin。
pub(in crate::services::opencode_native) async fn bridge_confirm_session_for_pin(
    bridge: &BridgeRuntime,
    peer: VerifiedPeer,
    session_id: &str,
    directory: &std::path::Path,
) -> Result<super::bridge::WindowsBridgeConfirmation, super::bridge::BridgeConfirmError> {
    #[cfg(windows)]
    {
        bridge
            .confirm_session_for(peer, session_id, directory)
            .await
    }
    #[cfg(target_os = "macos")]
    {
        bridge
            .confirm_session_for_pin(peer, session_id, directory)
            .await
    }
}

/// 跨平台三态进程存活探针（权限拒绝/读失败保守映射为 `ReadFailure`，绝不误报死亡）。
pub(crate) fn process_alive_state(pid: u32) -> ProcessAliveState {
    #[cfg(windows)]
    {
        match super::windows_target::checked_process_creation(pid) {
            Ok(_) => ProcessAliveState::Alive,
            Err(state) => state,
        }
    }
    #[cfg(target_os = "macos")]
    {
        use super::macos_process::{process_creation_us, ProcessFactPrecision};
        match process_creation_us(pid) {
            ProcessFactPrecision::Alive(_) => ProcessAliveState::Alive,
            ProcessFactPrecision::NoSuchProcess => ProcessAliveState::Absent,
            ProcessFactPrecision::ReadFailure => ProcessAliveState::ReadFailure,
        }
    }
}

/// 统一托管 Hub 判定（Windows 叠加历史登记诊断位；macOS 走共享实时门，`admission_recorded` 恒 `false`）。
pub(crate) fn hub_decision(
    facts: &ManagedHubFacts<'_>,
    operation: NativeOperationId,
) -> ManagedHubDecision {
    #[cfg(windows)]
    {
        super::windows_admission::hub_decision(facts, operation)
    }
    #[cfg(target_os = "macos")]
    {
        super::managed_admission::macos_hub_decision(facts, operation)
    }
}

/// 统一托管 Hub 本地队列形态判定。
pub(crate) fn hub_decision_local(
    facts: &ManagedHubFacts<'_>,
    form: LocalQueueForm,
) -> ManagedHubDecision {
    #[cfg(windows)]
    {
        super::windows_admission::hub_decision_local(facts, form)
    }
    #[cfg(target_os = "macos")]
    {
        super::managed_admission::macos_hub_decision_local(facts, form)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_creation_to_unix_ms_matches_platform_unit() {
        #[cfg(target_os = "macos")]
        {
            assert_eq!(
                process_creation_to_unix_ms(1_700_000_000_123_456),
                Some(1_700_000_000_123)
            );
            assert_eq!(process_creation_to_unix_ms(0), Some(0));
        }
        #[cfg(windows)]
        {
            assert_eq!(
                process_creation_to_unix_ms(116_444_736_000_000_000),
                Some(0)
            );
            assert_eq!(process_creation_to_unix_ms(1_000), None);
        }
    }
}
