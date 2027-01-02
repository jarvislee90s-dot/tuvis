//! macOS `managed + registered` 最小逐窗绑定与纯文字发送链（WP-4 / M2b）。
//!
//! 职责边界：
//! - 严格复用既有共享核心（`opencode_observation`、`macos_process`、`macos_tcp_table`、
//!   `peer_target`、`discovery`、`bridge_unix::BridgeRuntime::confirm_session_for`、
//!   `managed_admission`、`contract::operation::evaluate_operation_contract`、
//!   `client::VerifiedHttpConnection`、`actions::NativeActionStore` 与 `pairing::device_valid_checked`），
//!   **绝不**复制第二份 `actions.rs` 或准入状态机，**绝不**注入测试准入结果。
//! - 仅服务 M2b 强制内部止损闸与 WP-6 统一接线复用；失败一律 fail-closed 拒写，不回退 H02。

use std::path::Path;
#[cfg(test)]
use std::time::Duration;

#[cfg(test)]
use serde_json::json;
use serde_json::Value;

#[cfg(test)]
use super::actions::{client_message_id_of, NativeActionStore, ReserveOutcome};
#[cfg(test)]
use super::bridge::BridgeRuntime;
use super::bridge::BridgeStatus;
#[cfg(test)]
use super::client::validate_path;
#[cfg(test)]
use super::client::{contract_sha256, NativeClient, VerifiedHttpConnection, MAX_RESPONSE_BYTES};
use super::contract::operation::evaluate_operation_contract;
use super::discovery::discover;
#[cfg(test)]
use super::discovery::{bind_session, verify_service_info};
#[cfg(test)]
use super::macos_process::process_executable_sha256;
use super::macos_process::{
    process_argv, process_creation, process_creation_us, ProcessFactPrecision,
};
use super::macos_tcp_table::established_service_peer;
use super::managed_admission::{
    macos_hub_decision, AdmissionEvidence, AdmissionOperation, ManagedHubFacts, LAUNCH_MANAGED,
};
#[cfg(test)]
use super::peer_target::{credential_source, launch_form, CredentialSource};
use super::peer_target::{
    resolve_attribution_track, AttributionTrack, AttributionTrackDecision, VerifiedPeer,
    LAUNCH_EXPLICIT,
};
#[cfg(test)]
use super::projection::segment;
use super::types::{
    codes, Compatibility, DiscoveryInput, NativeError, NativeOperationId, OperationAvailability,
    OperationDecision, PublicNativeView, ServiceDescriptor,
};
#[cfg(test)]
use super::types::{
    ActionState, ActionView, DeliveryKind, NativeActor, NativeCommand, NativeOperation,
    NativeTarget,
};
use crate::database::dao::opencode_actions::RevocationSnapshot;
#[cfg(test)]
use crate::database::dao::opencode_actions::ATTRIBUTION_TRACK_PHYSICAL_V2;
use crate::monitor::opencode_observation::{self, ResolvedObservation};
#[cfg(test)]
use crate::remote::pairing;
#[cfg(test)]
use crate::session::Session;

#[cfg(test)]
const READ_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(test)]
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
#[cfg(test)]
const BASIC_USER: &str = "opencode";

/// 从进程 `argv` 解析显式 `--server` 参数；出现 `--standalone`、畸形或重复参数一律拒写。
pub(super) fn parse_explicit_server_arg(
    argv: &[String],
) -> Result<Option<reqwest::Url>, NativeError> {
    if argv.is_empty() {
        return Err(unverified("process argv is empty"));
    }
    let mut args = argv.iter().skip(1);
    let mut server: Option<reqwest::Url> = None;
    while let Some(arg) = args.next() {
        if arg == "--" {
            break;
        }
        if arg == "--standalone" || arg.starts_with("--standalone=") {
            return Err(unverified("standalone launch form is not managed"));
        }
        let endpoint = if arg == "--server" {
            Some(
                args.next()
                    .map(String::as_str)
                    .ok_or_else(|| unverified("missing value for --server"))?,
            )
        } else {
            arg.strip_prefix("--server=")
        };
        if let Some(raw) = endpoint {
            if server.is_some() {
                return Err(unverified("duplicate --server argument"));
            }
            let parsed =
                reqwest::Url::parse(raw).map_err(|_| unverified("malformed --server URL"))?;
            server = Some(parsed);
        }
    }
    Ok(server)
}

/// 最小 macOS 已核验连接准备（仅单测使用；生产走共享逐窗 `prepare_windows_write`）。
#[cfg(test)]
pub(super) async fn prepare_macos_verified_connection(
    peer: VerifiedPeer,
) -> Result<VerifiedHttpConnection, NativeError> {
    VerifiedHttpConnection::connect(peer).await
}

/// M2b 请求上下文（仅单测使用）。
#[cfg(test)]
pub(super) struct MacosManagedSendContext<'a> {
    pub discovery_input: &'a DiscoveryInput,
    pub process_fact: &'a (dyn Fn(u32) -> Option<i64> + Sync),
    pub bridge: &'a BridgeRuntime,
    pub actions: &'a NativeActionStore,
    pub devices: &'a pairing::DeviceStore,
    pub tui_pid: u32,
    pub expected_tui_creation_us: u64,
    pub expected_service_creation_us: u64,
    pub expected_directory: &'a Path,
    pub session_id: &'a str,
}

fn unverified(message: &str) -> NativeError {
    NativeError::new(codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED, message)
}

/// 统一校验全部 OpenCode API 路径（关闭 WP-4 Review Important #2：防止路径穿越/查询注入）。
#[cfg(test)]
pub(super) fn validated_api_path(path: &str) -> Result<&str, NativeError> {
    validate_path(path)
}

/// 从 URL 解析回环 `SocketAddr`（供 `resolve_attribution_track` 与 `launch_form` 复用）。
fn url_socket_addr(url: &reqwest::Url) -> Option<std::net::SocketAddr> {
    let ip: std::net::IpAddr = url.host_str()?.trim_matches(['[', ']']).parse().ok()?;
    Some(std::net::SocketAddr::new(ip, url.port_or_known_default()?))
}

/// 7B 双轨互斥解析产物（供 `discover_for_session`、`/view` 与 `/actions` 共享同一判定）。
#[allow(dead_code)]
pub(crate) enum MacosTrackResolution {
    /// 真实观察窗口命中 `managed + registered`：唯一走物理归属链，失败绝不回退 H02。
    PhysicalV2 {
        tui_pid: u32,
        tui_creation_us: u64,
        tui_boot: String,
        tui_started_ms: i64,
        peer: VerifiedPeer,
        descriptor: Box<ServiceDescriptor>,
    },
    /// 明确 `--server` 且与物理连接端点一致：仅允许走 7B 过渡期 H02（不借物理链免登记放行）。
    H02Legacy,
    /// `argv` 不可读、形态歧义、端点不符、或未命中登记：只读拒写。
    ReadOnly(NativeError),
    /// 无真实观察窗口（如旧单测夹具使用合成 PID）：交由既有夹具/显式路径处理。
    NoObservation,
}

/// 同源整秒 `sysinfo` 进程启动毫秒数（与 `opencode_observation.rs` 同口径，严禁用微秒÷1000 替代）。
#[allow(dead_code)]
fn sysinfo_started_at_ms(pid: u32) -> Option<i64> {
    let spid = sysinfo::Pid::from_u32(pid);
    let mut sys = sysinfo::System::new();
    sys.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[spid]), true);
    let secs = i64::try_from(sys.process(spid)?.start_time()).ok()?;
    (secs > 0).then(|| secs * 1000)
}

/// 纯判定：用**同源整秒 `process_fact`** 交给 `opencode_observation::resolve_with`，
/// 同时独立核验微秒级 `obs.process_creation == creation_us_probe(pid)`（防 PID 复用）。
fn is_observed_window_unique_pure(
    observations: &std::collections::HashMap<u32, opencode_observation::WindowObservation>,
    claims: &std::collections::HashMap<u32, String>,
    now_ms: i64,
    tui_pid: u32,
    session_id: &str,
    process_fact: &dyn Fn(u32) -> Option<i64>,
    creation_us_probe: &dyn Fn(u32) -> Option<u64>,
) -> bool {
    let mut matching_pids = Vec::new();
    for (&pid, obs) in observations {
        let resolved = opencode_observation::resolve_with(
            Some(obs),
            now_ms,
            process_fact(pid),
            claims.get(&pid).map(String::as_str),
        );
        if matches!(
            resolved,
            ResolvedObservation::Opened {
                session_id: ref opened, ..
            } if opened == session_id
        ) {
            let micro_ok = obs
                .process_creation
                .is_some_and(|frozen| creation_us_probe(pid) == Some(frozen));
            if !micro_ok {
                // 目标窗或同名竞争窗微秒代际失配：保守视为不可信/不唯一。
                return false;
            }
            matching_pids.push(pid);
        }
    }
    matching_pids.len() == 1 && matching_pids[0] == tui_pid
}

/// 使用调用方提供的同源 `process_fact`（整秒×1000）核验唯一观察窗口（关闭 WP-4 Important #1 + WP-6 Critical 1）。
pub(crate) fn is_observed_window_unique_with_fact(
    tui_pid: u32,
    session_id: &str,
    process_fact: &dyn Fn(u32) -> Option<i64>,
) -> bool {
    let view = opencode_observation::consistent_view();
    let now_ms = chrono::Utc::now().timestamp_millis();
    is_observed_window_unique_pure(
        &view.observations,
        &view.claims,
        now_ms,
        tui_pid,
        session_id,
        process_fact,
        &process_creation,
    )
}

/// 核验指定 `tui_pid` 是否是当前唯一打开 `session_id` 的实时观察窗口（使用同源 `sysinfo` 秒级 `process_fact`）。
#[allow(dead_code)]
pub(crate) fn is_observed_window_unique(tui_pid: u32, session_id: &str) -> bool {
    is_observed_window_unique_with_fact(tui_pid, session_id, &sysinfo_started_at_ms)
}

/// 仅检查给定观察快照中的唯一性（供纯单元测试与无系统调用场景复用）。
#[cfg(test)]
fn is_observed_window_unique_from(
    tui_pid: u32,
    session_id: &str,
    entries: &[(u32, ResolvedObservation)],
) -> bool {
    let mut matched = Vec::new();
    for (pid, obs) in entries {
        if matches!(
            obs,
            ResolvedObservation::Opened {
                session_id: ref opened, ..
            } if opened == session_id
        ) {
            matched.push(*pid);
        }
    }
    matched.len() == 1 && matched[0] == tui_pid
}

/// 7B 双轨互斥入口解析：先核真实观察窗口、`KERN_PROCARGS2` 与 `libproc` 物理对端，再分流。
pub(crate) fn resolve_macos_window_track(
    input: &DiscoveryInput,
    read_service_registration: &dyn Fn(&Path) -> Result<Vec<u8>, NativeError>,
    process_fact: &dyn Fn(u32) -> Option<i64>,
    session_id: &str,
    hint_pid: Option<u32>,
) -> MacosTrackResolution {
    let view = opencode_observation::consistent_view();
    if view.unstable {
        return MacosTrackResolution::ReadOnly(unverified(
            "OpenCode window observations changed during verification",
        ));
    }
    let now_ms = chrono::Utc::now().timestamp_millis();
    // 筛选实时打开了目标 session 的全部观察窗口；无真实观察则保持旧单测夹具兼容。
    let mut opened_windows = Vec::new();
    for (&pid, obs) in &view.observations {
        let resolved = opencode_observation::resolve_with(
            Some(obs),
            now_ms,
            process_fact(pid),
            view.claims.get(&pid).map(String::as_str),
        );
        if matches!(
            resolved,
            ResolvedObservation::Opened {
                session_id: ref opened, ..
            } if opened == session_id
        ) {
            opened_windows.push((pid, obs.clone()));
        }
    }
    if opened_windows.is_empty() {
        return MacosTrackResolution::NoObservation;
    }
    if opened_windows.len() > 1 {
        return MacosTrackResolution::ReadOnly(super::managed_admission::shared_window_scope());
    }
    let (tui_pid, obs) = opened_windows.remove(0);
    if hint_pid.is_some_and(|pid| pid != tui_pid) {
        return MacosTrackResolution::ReadOnly(unverified(
            "the selected window no longer observes this session",
        ));
    }
    let Some(tui_creation_us) = obs.process_creation else {
        return MacosTrackResolution::ReadOnly(unverified(
            "missing frozen microsecond creation in observation",
        ));
    };
    if process_creation(tui_pid) != Some(tui_creation_us) {
        return MacosTrackResolution::ReadOnly(NativeError::new(
            codes::OC_GENERATION_MISMATCH,
            "tui window microsecond creation mismatch",
        ));
    }
    // 1. 严格读取 KERN_PROCARGS2，不可读/畸形一律只读拒写，绝不猜 managed。
    let argv = match process_argv(tui_pid) {
        Ok(argv) => argv,
        Err(_) => {
            return MacosTrackResolution::ReadOnly(unverified(
                "failed to read tui argv via KERN_PROCARGS2",
            ));
        }
    };
    let explicit_url = match parse_explicit_server_arg(&argv) {
        Ok(url) => url,
        Err(err) => return MacosTrackResolution::ReadOnly(err),
    };
    let explicit_addr = explicit_url.as_ref().and_then(url_socket_addr);
    if explicit_url.is_some() && explicit_addr.is_none() {
        return MacosTrackResolution::ReadOnly(unverified("explicit --server address unresolved"));
    }
    let form_known = if explicit_url.is_some() {
        Some(LAUNCH_EXPLICIT)
    } else {
        Some(LAUNCH_MANAGED)
    };
    // 2. 读取已登记服务信息（不存在 = None；其他读取错误直接 ReadOnly）。
    let registered_desc = match discover(input, read_service_registration, process_fact) {
        Ok(desc) => Some(desc),
        Err(err) if err.code == codes::OC_SERVICE_NOT_REGISTERED => None,
        Err(err) => return MacosTrackResolution::ReadOnly(err),
    };
    let registered_peer = registered_desc
        .as_ref()
        .and_then(|d| url_socket_addr(&d.endpoint).map(|addr| (addr, d.runtime.pid)));
    let candidates: Vec<u32> = registered_desc
        .as_ref()
        .map(|d| vec![d.runtime.pid])
        .unwrap_or_default();
    let actual_peer = established_service_peer(tui_pid, &candidates);
    // 3. 7B 纯决策：explicit 仅在端点与物理连接一致时交由既有 H02 路径再核验登记表。
    match resolve_attribution_track(
        form_known,
        actual_peer,
        registered_peer,
        explicit_addr,
        form_known == Some(LAUNCH_EXPLICIT),
    ) {
        AttributionTrackDecision::Track(AttributionTrack::PhysicalV2) => {
            let (Some(descriptor), Some((actual_addr, actual_pid))) =
                (registered_desc, actual_peer)
            else {
                return MacosTrackResolution::ReadOnly(unverified(
                    "physical peer missing after track resolution",
                ));
            };
            let ProcessFactPrecision::Alive(srv_creation) = process_creation_us(actual_pid) else {
                return MacosTrackResolution::ReadOnly(NativeError::new(
                    codes::OC_GENERATION_MISMATCH,
                    "service microsecond creation unavailable",
                ));
            };
            MacosTrackResolution::PhysicalV2 {
                tui_pid,
                tui_creation_us,
                tui_boot: obs.boot_id,
                tui_started_ms: obs.started_at_ms,
                peer: VerifiedPeer {
                    address: actual_addr,
                    pid: actual_pid,
                    creation: srv_creation,
                },
                descriptor: Box::new(descriptor),
            }
        }
        AttributionTrackDecision::Track(AttributionTrack::H02Legacy) => {
            MacosTrackResolution::H02Legacy
        }
        AttributionTrackDecision::ReadOnly(reason) => {
            MacosTrackResolution::ReadOnly(unverified(reason))
        }
    }
}

#[cfg(test)]
fn build_get_request(
    descriptor: &ServiceDescriptor,
    path: &str,
) -> Result<reqwest::Request, NativeError> {
    let safe_path = validated_api_path(path)?;
    let mut url = descriptor.endpoint.clone();
    url.set_path(safe_path);
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| NativeError::new(codes::OC_TRANSPORT_FAILED, "build http request failed"))?
        .get(url)
        .basic_auth(BASIC_USER, Some(&descriptor.password))
        .header(reqwest::header::ACCEPT, "application/json")
        .build()
        .map_err(|_| NativeError::new(codes::OC_ENDPOINT_INVALID, "invalid request"))
}

#[cfg(test)]
fn build_post_request(
    descriptor: &ServiceDescriptor,
    path: &str,
    body: &Value,
) -> Result<reqwest::Request, NativeError> {
    let safe_path = validated_api_path(path)?;
    let mut url = descriptor.endpoint.clone();
    url.set_path(safe_path);
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| NativeError::new(codes::OC_TRANSPORT_FAILED, "build http request failed"))?
        .post(url)
        .basic_auth(BASIC_USER, Some(&descriptor.password))
        .header(reqwest::header::ACCEPT, "application/json")
        .json(body)
        .build()
        .map_err(|_| NativeError::new(codes::OC_ENDPOINT_INVALID, "invalid request"))
}

/// 构建统一 macOS `physical_v2` 的只读取证摘要，并同步更新视图能力位/决策表（严格执行 D24 与撤销表）。
///
/// 本函数不伪造历史 SHA 登记（`admission_recorded` 恒 `false`），也不回退 H02。
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_macos_physical_admission_evidence(
    view: &mut PublicNativeView,
    facts: &ManagedHubFacts<'_>,
    bridge_status: Option<&BridgeStatus>,
    target_runtime: Option<&super::types::RuntimeKey>,
    revocations: Option<&RevocationSnapshot>,
    declined_reason: Option<&str>,
    contract_doc: Option<&Value>,
    raw_capabilities: Option<&super::types::Capabilities>,
    raw_attachments: Option<bool>,
) -> AdmissionEvidence {
    let (bridge_word, bridge_reason, bridge_ok) = match bridge_status {
        None => ("absent", None, false),
        Some(status) if status.v1_upgrade_required => (
            "failed",
            Some("bridge_v1_upgrade_required".to_owned()),
            false,
        ),
        // 聚合错误可能含本地路径或底层 I/O 文本，不能作为远程原因码。
        Some(status) if !status.attested => (
            "failed",
            Some(
                if status.live_peer_count == 0 {
                    "bridge_peer_absent"
                } else {
                    "bridge_unverified"
                }
                .to_owned(),
            ),
            false,
        ),
        Some(status) => match (&status.runtime, target_runtime) {
            (Some(bridge_rt), Some(tgt_rt)) if bridge_rt == tgt_rt => ("confirmed", None, true),
            (Some(_), Some(_)) => ("failed", Some("bridge_runtime_mismatch".to_owned()), false),
            _ => ("failed", Some("bridge_unverified".to_owned()), false),
        },
    };
    let tracked = super::managed_admission::tracked_managed_target(facts, "macos");
    let ownership_word = if tracked { "verified" } else { "unverified" };
    let identity_revoked = revocations.and_then(|s| s.identity.as_ref());
    let op_contract = contract_doc.map(evaluate_operation_contract);

    let mut operations = Vec::with_capacity(NativeOperationId::ALL.len());
    for op in NativeOperationId::ALL {
        let is_read = matches!(
            op,
            NativeOperationId::ReadMessages
                | NativeOperationId::ReadAgents
                | NativeOperationId::ReadInbox
                | NativeOperationId::ReadPending
        );
        // 契约支持优先级：实时 contract_doc -> 原始 source.capabilities -> view.capabilities；
        // 避免锁定/未认领视图已压低的 allowed=false 误报为 OC_CONTRACT_MISSING。
        let contract_supported = op_contract
            .as_ref()
            .and_then(|c| c.operations.get(&op))
            .map(|cap| cap.allowed)
            .or_else(|| raw_capabilities.and_then(|caps| caps.get(&op).map(|c| c.allowed)))
            .unwrap_or_else(|| view.capabilities.get(&op).is_some_and(|c| c.allowed));
        let d24_blocked =
            op == NativeOperationId::PromoteInbox && !super::NATIVE_STEER_SEMANTICS_PROVEN;
        let op_revoked = revocations.and_then(|s| s.hit_for(op.as_str()));
        let (allowed, reason_code) = if d24_blocked {
            (false, Some(codes::OC_GATE_SEMANTICS_UNPROVEN.to_owned()))
        } else if !contract_supported {
            (false, Some(codes::OC_CONTRACT_MISSING.to_owned()))
        } else if is_read {
            (true, None)
        } else if let Some(hit) = identity_revoked.or(op_revoked) {
            (false, Some(hit.reason_code.clone()))
        } else if !bridge_ok {
            (
                false,
                Some(
                    declined_reason
                        .map(str::to_owned)
                        .unwrap_or_else(|| codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED.to_owned()),
                ),
            )
        } else if let Some(declined) = declined_reason {
            (false, Some(declined.to_owned()))
        } else {
            let decision = macos_hub_decision(facts, op);
            if decision.admitted {
                (true, None)
            } else {
                (
                    false,
                    Some(codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED.to_owned()),
                )
            }
        };

        view.capabilities.insert(
            op,
            OperationAvailability {
                allowed,
                evidence: if d24_blocked {
                    "d24_steer_semantics_unproven".to_owned()
                } else if is_read {
                    "physical_v2_read".to_owned()
                } else {
                    "physical_v2_managed".to_owned()
                },
                reason_code: reason_code.clone(),
            },
        );
        view.operation_decisions.insert(
            op.as_str().to_owned(),
            OperationDecision {
                compatibility: if d24_blocked || !contract_supported {
                    Compatibility::Unsupported
                } else {
                    Compatibility::Supported
                },
                allowed,
                reason_code,
            },
        );
        operations.push(AdmissionOperation {
            operation: op.as_str().to_owned(),
            contract_supported,
            // macOS 物理归属免版本登记，绝不伪造历史 SHA 登记位。
            admission_recorded: false,
            allowed,
        });
    }

    // D24：steer 与非空闲 prioritize_outbox 恒隐藏拒写；附件与 rebind_outbox 跟随 send。
    let send_decision = view
        .operation_decisions
        .get(NativeOperationId::Send.as_str())
        .cloned();
    let send_allowed = send_decision.as_ref().is_some_and(|d| d.allowed);
    let send_reason = send_decision.and_then(|d| d.reason_code);
    let attachments_contract = op_contract
        .as_ref()
        .map(|c| c.attachments)
        .or(raw_attachments)
        .unwrap_or_else(|| {
            view.operation_decisions
                .get("attachments")
                .is_none_or(|d| d.compatibility != Compatibility::Unsupported)
        });
    view.operation_decisions.insert(
        "attachments".to_owned(),
        OperationDecision {
            compatibility: if attachments_contract {
                Compatibility::Supported
            } else {
                Compatibility::Unsupported
            },
            allowed: send_allowed && attachments_contract,
            reason_code: if !attachments_contract {
                Some(codes::OC_CONTRACT_MISSING.to_owned())
            } else {
                send_reason.clone()
            },
        },
    );
    view.operation_decisions.insert(
        "rebind_outbox".to_owned(),
        OperationDecision {
            compatibility: Compatibility::Supported,
            allowed: send_allowed,
            reason_code: send_reason,
        },
    );
    for d24_key in ["steer", "prioritize_outbox"] {
        view.operation_decisions.insert(
            d24_key.to_owned(),
            OperationDecision {
                compatibility: Compatibility::Unsupported,
                allowed: false,
                reason_code: Some(codes::OC_GATE_SEMANTICS_UNPROVEN.to_owned()),
            },
        );
    }

    AdmissionEvidence {
        version: 1,
        shared_session: None,
        launch_form: facts.launch_form.map(str::to_owned),
        service_topology: facts.service_topology.to_owned(),
        tui_sha256: facts.tui_sha256.map(str::to_owned),
        service_sha256: facts.service_sha256.map(str::to_owned),
        contract_sha256: facts.contract_sha256.unwrap_or_default().to_owned(),
        operations,
        bridge: bridge_word.to_owned(),
        bridge_reason,
        ownership: ownership_word.to_owned(),
        generation_ready: facts.generation_ready,
    }
}

#[cfg(test)]
fn verify_observation_window(
    tui_pid: u32,
    expected_tui_creation_us: u64,
    session_id: &str,
    process_fact: &dyn Fn(u32) -> Option<i64>,
) -> Result<(String, i64), NativeError> {
    let view = opencode_observation::consistent_view();
    let obs = view
        .observations
        .get(&tui_pid)
        .ok_or_else(|| unverified("missing window observation"))?;
    let frozen_creation = obs
        .process_creation
        .ok_or_else(|| unverified("missing frozen microsecond creation in observation"))?;
    if frozen_creation != expected_tui_creation_us
        || process_creation(tui_pid) != Some(expected_tui_creation_us)
    {
        return Err(NativeError::new(
            codes::OC_GENERATION_MISMATCH,
            "tui window microsecond creation mismatch",
        ));
    }
    let resolved = opencode_observation::resolve_with(
        Some(obs),
        chrono::Utc::now().timestamp_millis(),
        process_fact(tui_pid),
        view.claims.get(&tui_pid).map(String::as_str),
    );
    match resolved {
        ResolvedObservation::Opened {
            session_id: opened, ..
        } if opened == session_id => Ok((obs.boot_id.clone(), obs.started_at_ms)),
        _ => Err(unverified(
            "window observation does not match opened session",
        )),
    }
}

#[cfg(test)]
fn message_readback_matches(body: &Value, client_message_id: &str, expected_text: &str) -> bool {
    let Some(items) = body.get("data").and_then(Value::as_array) else {
        return false;
    };
    items.iter().any(|item| {
        if item.get("id").and_then(Value::as_str) != Some(client_message_id) {
            return false;
        }
        // 兼容 OpenCode 2.x 用户消息的 `content` 分片数组或直接 `text` 字段。
        if item.get("text").and_then(Value::as_str) == Some(expected_text) {
            return true;
        }
        if let Some(parts) = item.get("content").and_then(Value::as_array) {
            let joined: String = parts
                .iter()
                .filter(|part| part.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|part| part.get("text").and_then(Value::as_str))
                .collect();
            return joined == expected_text;
        }
        if let Some(parts) = item.get("parts").and_then(Value::as_array) {
            let joined: String = parts
                .iter()
                .filter(|part| part.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|part| part.get("text").and_then(Value::as_str))
                .collect();
            return joined == expected_text;
        }
        false
    })
}

/// 执行完整的 macOS `managed + registered` 最小逐窗预检与纯文字发送闭环（仅单测保留，Minor #6）。
#[cfg(test)]
pub(super) async fn macos_managed_preflight_and_send(
    ctx: &MacosManagedSendContext<'_>,
    actor: &NativeActor,
    action_id: &str,
    text: &str,
) -> Result<ActionView, NativeError> {
    if text.trim().is_empty() {
        return Err(NativeError::new(
            codes::OC_SEND_EMPTY,
            "send text must not be empty",
        ));
    }

    // 1. 窗口观察 + 微秒代际冻结校验。
    let (tui_boot, tui_started_ms) = verify_observation_window(
        ctx.tui_pid,
        ctx.expected_tui_creation_us,
        ctx.session_id,
        ctx.process_fact,
    )?;

    // 2. KERN_PROCARGS2 读取 argv 确认无显式 --server / --standalone。
    let argv = process_argv(ctx.tui_pid)
        .map_err(|_| unverified("failed to read tui argv via KERN_PROCARGS2"))?;
    let explicit_arg = parse_explicit_server_arg(&argv)?;

    // 3. 发现已登记后台服务（service.json）与 P0-1 完整性优先 TCP 反向元组核验。
    let descriptor = discover(
        ctx.discovery_input,
        &|path| {
            std::fs::read(path).map_err(|_| {
                NativeError::new(
                    codes::OC_SERVICE_NOT_REGISTERED,
                    "opencode background service is not registered",
                )
            })
        },
        ctx.process_fact,
    )?;
    let reg_port = descriptor
        .endpoint
        .port_or_known_default()
        .ok_or_else(|| NativeError::new(codes::OC_ENDPOINT_INVALID, "missing service port"))?;
    let reg_host = descriptor
        .endpoint
        .host_str()
        .ok_or_else(|| NativeError::new(codes::OC_ENDPOINT_INVALID, "missing service host"))?;
    let reg_ip: std::net::IpAddr = reg_host
        .trim_matches(['[', ']'])
        .parse()
        .map_err(|_| NativeError::new(codes::OC_ENDPOINT_INVALID, "invalid service host ip"))?;
    let reg_addr = std::net::SocketAddr::new(reg_ip, reg_port);

    let (actual_endpoint, actual_srv_pid) =
        established_service_peer(ctx.tui_pid, &[descriptor.runtime.pid])
            .ok_or_else(|| unverified("tcp loopback reverse tuple did not uniquely resolve"))?;
    let form = launch_form(
        actual_endpoint,
        explicit_arg.as_ref().and_then(|url| {
            let ip: std::net::IpAddr = url.host_str()?.trim_matches(['[', ']']).parse().ok()?;
            Some(std::net::SocketAddr::new(ip, url.port_or_known_default()?))
        }),
    )
    .ok_or_else(|| unverified("launch form could not be verified"))?;
    if form != LAUNCH_MANAGED {
        return Err(unverified("only managed launch form may use physical_v2"));
    }
    if credential_source(
        (actual_endpoint, actual_srv_pid),
        Some((reg_addr, descriptor.runtime.pid)),
        None,
    ) != Some(CredentialSource::Registered)
    {
        return Err(unverified("credential source is not registered service"));
    }
    let srv_creation = match process_creation_us(actual_srv_pid) {
        ProcessFactPrecision::Alive(us) => us,
        ProcessFactPrecision::NoSuchProcess | ProcessFactPrecision::ReadFailure => {
            return Err(NativeError::new(
                codes::OC_GENERATION_MISMATCH,
                "service microsecond creation unavailable",
            ));
        }
    };
    if srv_creation != ctx.expected_service_creation_us {
        return Err(NativeError::new(
            codes::OC_GENERATION_MISMATCH,
            "service microsecond creation changed",
        ));
    }
    let peer = VerifiedPeer {
        address: actual_endpoint,
        pid: actual_srv_pid,
        creation: srv_creation,
    };

    // 4. 先建连并封存 VerifiedHttpConnection（同连接 verify_acceptor），并在同一连接读 /api/info、/openapi.json、/api/session/{sid}。
    let mut connection = prepare_macos_verified_connection(peer).await?;
    let (info_status, info_bytes) = connection
        .exchange_checked(
            build_get_request(&descriptor, "/api/info")?,
            READ_TIMEOUT,
            MAX_RESPONSE_BYTES,
            || Ok(()),
        )
        .await?;
    if !(200..300).contains(&info_status) {
        return Err(NativeError::new(codes::OC_HTTP_STATUS, "/api/info failed"));
    }
    let info: Value = serde_json::from_slice(&info_bytes)
        .map_err(|_| NativeError::new(codes::OC_RESPONSE_INVALID, "invalid /api/info json"))?;
    verify_service_info(&info, &descriptor)?;

    let (oa_status, oa_bytes) = connection
        .exchange_checked(
            build_get_request(&descriptor, "/openapi.json")?,
            READ_TIMEOUT,
            MAX_RESPONSE_BYTES,
            || Ok(()),
        )
        .await?;
    if !(200..300).contains(&oa_status) {
        return Err(NativeError::new(
            codes::OC_HTTP_STATUS,
            "/openapi.json failed",
        ));
    }
    let contract: Value = serde_json::from_slice(&oa_bytes)
        .map_err(|_| NativeError::new(codes::OC_RESPONSE_INVALID, "invalid openapi json"))?;
    let contract_digest = contract_sha256(&contract);

    let session_seg = segment(ctx.session_id)?;
    let session_path = format!("/api/session/{session_seg}");
    let (ses_status, ses_bytes) = connection
        .exchange_checked(
            build_get_request(&descriptor, &session_path)?,
            READ_TIMEOUT,
            MAX_RESPONSE_BYTES,
            || Ok(()),
        )
        .await?;
    if !(200..300).contains(&ses_status) {
        return Err(NativeError::new(
            codes::OC_HTTP_STATUS,
            "/api/session/{id} failed",
        ));
    }
    let native_session: Value = serde_json::from_slice(&ses_bytes)
        .map_err(|_| NativeError::new(codes::OC_RESPONSE_INVALID, "invalid session json"))?;
    let expected_dir = ctx
        .expected_directory
        .canonicalize()
        .map_err(|_| NativeError::new(codes::OC_DIRECTORY_UNRESOLVED, "expected dir invalid"))?;
    let session_card = Session {
        turn_termination: crate::session::TurnTermination::Unknown,
        dsh_instance_id: None,
        dsh_subagent: None,
        id: ctx.session_id.to_owned(),
        agent_type: crate::session::AgentType::OpenCode,
        project_name: "m2b".to_owned(),
        project_path: expected_dir.to_string_lossy().into_owned(),
        title: None,
        git_branch: None,
        github_url: None,
        status: crate::session::SessionStatus::Waiting,
        last_message: None,
        last_message_role: None,
        last_message_subagent_report: false,
        flap_from_subagent_activity: false,
        last_activity_at: String::new(),
        pid: ctx.tui_pid,
        cpu_usage: 0.0,
        active_subagent_count: 0,
        form: crate::session::ProcessForm::Cli,
        jump_supported: false,
        unread: false,
        unread_turned_green_at_ms: None,
    };
    let target: NativeTarget = bind_session(&session_card, &descriptor, &info, &native_session)?;

    // 5. 计算双进程镜像 SHA-256 并经真实桥 v2（含持久退役表核查）确认会话与目录归属。
    let tui_sha = process_executable_sha256(ctx.tui_pid)
        .ok_or_else(|| unverified("tui executable sha256 unavailable"))?;
    let srv_sha = process_executable_sha256(actual_srv_pid)
        .ok_or_else(|| unverified("service executable sha256 unavailable"))?;
    if ctx
        .actions
        .lookup_revocation(
            "macos",
            LAUNCH_MANAGED,
            &tui_sha,
            &srv_sha,
            &contract_digest,
            NativeOperationId::Send.as_str(),
        )?
        .is_some()
    {
        return Err(unverified(
            "identity or operation is revoked in persistent ledger",
        ));
    }
    let confirmed = ctx
        .bridge
        .confirm_session_for(peer, &target.session_id, &target.directory)
        .await?;
    if confirmed.runtime != target.runtime || confirmed.location != target.directory {
        return Err(unverified("bridge confirmation mismatch"));
    }

    // 6. 实时 OpenAPI 逐操作契约与共享核心 macOS 准入判定（零历史登记表伪造）。
    let target_seg = segment(&target.session_id)?;
    let prompt_path = format!("/api/session/{target_seg}/prompt");
    let op_contract = evaluate_operation_contract(&contract);
    if !op_contract
        .operations
        .get(&NativeOperationId::Send)
        .is_some_and(|cap| cap.allowed)
        || !NativeClient::contract_declares(&contract, "POST", &prompt_path)
    {
        return Err(NativeError::new(
            codes::OC_CONTRACT_MISSING,
            "send contract is not satisfied",
        ));
    }
    let facts = ManagedHubFacts {
        window_pid: ctx.tui_pid,
        window_creation: ctx.expected_tui_creation_us,
        selected_window_unique: is_observed_window_unique_with_fact(
            ctx.tui_pid,
            &target.session_id,
            ctx.process_fact,
        ),
        service_pid: peer.pid,
        service_creation: peer.creation,
        service_creation_matches: process_creation(peer.pid) == Some(peer.creation)
            && process_creation(ctx.tui_pid) == Some(ctx.expected_tui_creation_us),
        launch_form: Some(form),
        service_topology: "registered",
        tui_sha256: Some(&tui_sha),
        service_sha256: Some(&srv_sha),
        contract_sha256: Some(&contract_digest),
        generation_ready: false,
    };
    let decision = macos_hub_decision(&facts, NativeOperationId::Send);
    if !decision.admitted || decision.admission_recorded {
        return Err(unverified("managed admission rejected send"));
    }
    if !connection.is_open() {
        return Err(NativeError::new(
            codes::OC_TRANSPORT_FAILED,
            "sealed connection closed before reserve",
        ));
    }

    // 7. 进入隔离 SQLite 账本事务校验设备有效、执行 reserve（幂等重放直接返回既有视图）。
    let client_message_id = client_message_id_of(action_id);
    let command = NativeCommand {
        action_id: action_id.to_owned(),
        session_id: target.session_id.clone(),
        binding_token: format!("physical_v2:{tui_boot}:{tui_started_ms}:{}", peer.creation),
        operation: NativeOperation::Send(super::types::SendPayload {
            text: text.to_owned(),
            attachment_paths: Vec::new(),
            delivery: DeliveryKind::Queue,
            client_message_id: client_message_id.clone(),
        }),
    };
    let device_ok = ctx.devices.with(|conn| {
        pairing::device_valid_checked(
            conn,
            &actor.device_id,
            chrono::Utc::now().timestamp_millis(),
        )
    });
    if !matches!(device_ok, Ok(true)) {
        return Err(NativeError::new(
            codes::OC_UNAUTHORIZED,
            "device is not valid",
        ));
    }
    match ctx.actions.reserve(&actor.device_id, &target, &command)? {
        ReserveOutcome::Existing(view) => return Ok(view),
        ReserveOutcome::Conflict => {
            return Err(NativeError::new(
                super::actions::action_codes::CONFLICT,
                "native action conflicts with existing record",
            ));
        }
        ReserveOutcome::New => {}
    }

    // 8. 再次核对设备未撤权，再取得唯一 claim 派发权。
    let device_ok_claim = ctx.devices.with(|conn| {
        pairing::device_valid_checked(
            conn,
            &actor.device_id,
            chrono::Utc::now().timestamp_millis(),
        )
    });
    if !matches!(device_ok_claim, Ok(true)) {
        if let Err(finish_err) = ctx.actions.finish(
            action_id,
            ActionState::NotSent,
            None,
            Some("device_revoked"),
        ) {
            log::error!(
                "m2b finish(NotSent/device_revoked) 落账失败: {}",
                finish_err.code
            );
        }
        return Err(NativeError::new(
            codes::OC_UNAUTHORIZED,
            "device revoked before claim",
        ));
    }
    if !ctx
        .actions
        .claim_with_track(action_id, ATTRIBUTION_TRACK_PHYSICAL_V2)?
    {
        return Err(NativeError::new(
            super::actions::action_codes::STATE,
            "native action could not be claimed",
        ));
    }

    // 9. 在同一封存连接上发包前终验（设备 + 窗口微秒代际 + TCP 物理归属 + verify_acceptor）并写出唯一一次 POST。
    let payload = json!({
        "id": client_message_id,
        "text": text,
        "delivery": "queue",
    });
    let sealed_peer = connection.peer();
    let post_req = build_post_request(&descriptor, &prompt_path, &payload)?;
    let send_result = connection
        .exchange_checked(post_req, WRITE_TIMEOUT, MAX_RESPONSE_BYTES, || {
            let valid = ctx.devices.with(|conn| {
                pairing::device_valid_checked(
                    conn,
                    &actor.device_id,
                    chrono::Utc::now().timestamp_millis(),
                )
            });
            if !matches!(valid, Ok(true)) {
                return Err(NativeError::new(
                    codes::OC_UNAUTHORIZED,
                    "device revoked at send boundary",
                ));
            }
            verify_observation_window(
                ctx.tui_pid,
                ctx.expected_tui_creation_us,
                &target.session_id,
                ctx.process_fact,
            )?;
            if established_service_peer(ctx.tui_pid, &[peer.pid])
                != Some((sealed_peer.address, sealed_peer.pid))
            {
                return Err(unverified("physical tcp ownership drifted before send"));
            }
            if process_creation(peer.pid) != Some(peer.creation) {
                return Err(NativeError::new(
                    codes::OC_GENERATION_MISMATCH,
                    "service generation drifted before send",
                ));
            }
            Ok(())
        })
        .await;

    let (post_status, _post_bytes) = match send_result {
        Ok(reply) => reply,
        Err(error) => {
            // 已 claim 后遇异常不得推断未发或重投，统一收敛为 unconfirmed。
            if let Err(finish_err) = ctx.actions.finish(
                action_id,
                ActionState::Unconfirmed,
                None,
                Some("send_outcome_unknown"),
            ) {
                log::error!("m2b finish(Unconfirmed) 落账失败: {}", finish_err.code);
            }
            return Err(error);
        }
    };
    if !(200..300).contains(&post_status) {
        if let Err(finish_err) = ctx.actions.finish(
            action_id,
            ActionState::Unconfirmed,
            None,
            Some("unexpected_post_status"),
        ) {
            log::error!(
                "m2b finish(Unconfirmed/status) 落账失败: {}",
                finish_err.code
            );
        }
        return Err(NativeError::new(
            codes::OC_HTTP_STATUS,
            "prompt POST returned non-2xx",
        ));
    }

    // 10. 写后按原 clientMessageId 只读回读 /api/session/{sid}/message 确认正式落盘，落 confirmed。
    let message_path = format!("/api/session/{target_seg}/message");
    let readback = connection
        .exchange_checked(
            build_get_request(&descriptor, &message_path)?,
            READ_TIMEOUT,
            MAX_RESPONSE_BYTES,
            || Ok(()),
        )
        .await;
    let confirmed_ok = match readback {
        Ok((status, bytes)) if (200..300).contains(&status) => {
            serde_json::from_slice::<Value>(&bytes)
                .ok()
                .is_some_and(|json| message_readback_matches(&json, &client_message_id, text))
        }
        _ => false,
    };
    if confirmed_ok {
        ctx.actions.finish(
            action_id,
            ActionState::Confirmed,
            Some(&client_message_id),
            None,
        )?;
        ctx.actions.read(&actor.device_id, action_id)
    } else {
        ctx.actions.finish(
            action_id,
            ActionState::Unconfirmed,
            None,
            Some("readback_unconfirmed"),
        )?;
        Err(NativeError::new(
            codes::OC_RESPONSE_INVALID,
            "message readback could not confirm client message id",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_parse_explicit_server_arg_covers_managed_explicit_and_rejects_bad_forms() {
        let managed = vec!["opencode".to_owned()];
        assert_eq!(parse_explicit_server_arg(&managed).unwrap(), None);

        let managed_with_dashdash = vec![
            "opencode".to_owned(),
            "--".to_owned(),
            "--server".to_owned(),
            "http://127.0.0.1:4096".to_owned(),
        ];
        assert_eq!(
            parse_explicit_server_arg(&managed_with_dashdash).unwrap(),
            None
        );

        let explicit = vec![
            "opencode".to_owned(),
            "--server".to_owned(),
            "http://127.0.0.1:4096".to_owned(),
        ];
        assert_eq!(
            parse_explicit_server_arg(&explicit)
                .unwrap()
                .unwrap()
                .as_str(),
            "http://127.0.0.1:4096/"
        );

        let explicit_eq = vec![
            "opencode".to_owned(),
            "--server=http://127.0.0.1:4097".to_owned(),
        ];
        assert_eq!(
            parse_explicit_server_arg(&explicit_eq)
                .unwrap()
                .unwrap()
                .as_str(),
            "http://127.0.0.1:4097/"
        );

        for bad in [
            vec![],
            vec!["opencode".to_owned(), "--standalone".to_owned()],
            vec!["opencode".to_owned(), "--standalone=true".to_owned()],
            vec!["opencode".to_owned(), "--server".to_owned()],
            vec!["opencode".to_owned(), "--server=not-a-url".to_owned()],
            vec![
                "opencode".to_owned(),
                "--server".to_owned(),
                "http://127.0.0.1:1".to_owned(),
                "--server=http://127.0.0.1:2".to_owned(),
            ],
        ] {
            assert!(
                parse_explicit_server_arg(&bad).is_err(),
                "非法或非托管 argv 必须拒绝: {bad:?}"
            );
        }
    }

    #[test]
    fn macos_message_readback_matches_supported_shapes() {
        let content_shape = json!({
            "data": [{
                "id": "msg_act1",
                "type": "user",
                "content": [{ "type": "text", "text": "hello m2b" }]
            }]
        });
        assert!(message_readback_matches(
            &content_shape,
            "msg_act1",
            "hello m2b"
        ));
        assert!(!message_readback_matches(
            &content_shape,
            "msg_act2",
            "hello m2b"
        ));
        assert!(!message_readback_matches(
            &content_shape,
            "msg_act1",
            "other"
        ));

        let parts_shape = json!({
            "data": [{
                "id": "msg_act3",
                "parts": [{ "type": "text", "text": "hi " }, { "type": "text", "text": "world" }]
            }]
        });
        assert!(message_readback_matches(
            &parts_shape,
            "msg_act3",
            "hi world"
        ));

        let text_shape = json!({
            "data": [{ "id": "msg_act4", "text": "plain" }]
        });
        assert!(message_readback_matches(&text_shape, "msg_act4", "plain"));
    }

    #[test]
    fn macos_wp4_review_fixes_window_uniqueness_and_validate_path() {
        let open_s1 = ResolvedObservation::Opened {
            session_id: "ses-1".to_owned(),
            directory: None,
        };
        let open_s2 = ResolvedObservation::Opened {
            session_id: "ses-2".to_owned(),
            directory: None,
        };
        assert!(is_observed_window_unique_from(
            10,
            "ses-1",
            &[(10, open_s1.clone()), (20, open_s2.clone())]
        ));
        assert!(!is_observed_window_unique_from(
            10,
            "ses-1",
            &[(10, open_s1.clone()), (20, open_s1.clone())]
        ));
        assert!(!is_observed_window_unique_from(
            99,
            "ses-1",
            &[(10, open_s1.clone())]
        ));
        assert!(!is_observed_window_unique_from(10, "ses-1", &[]));

        assert!(validated_api_path("/api/session/ses_1/prompt").is_ok());
        assert!(validated_api_path("/api/permission/saved").is_ok());
        for bad in [
            "api/session/1",
            "//evil.com/api",
            "/api/session/../admin",
            "/api/session/1?x=2",
            "/api/session/1#frag",
            "/api/session/1\\2",
            "/api/session/1 2",
        ] {
            assert!(validated_api_path(bad).is_err(), "必须拒绝非法路径: {bad}");
        }
    }

    #[test]
    fn macos_is_observed_window_unique_handles_subsecond_microsecond_creation_and_drift() {
        let sec: i64 = 1_735_000_000;
        let started_at_ms = sec * 1_000;
        let exact_us = (sec as u64) * 1_000_000 + 123_456;
        let now_ms = started_at_ms + 500;
        let mut observations = std::collections::HashMap::new();
        observations.insert(
            100u32,
            opencode_observation::WindowObservation {
                pid: 100,
                boot_id: "boot-1".to_owned(),
                started_at_ms,
                observed_at_ms: now_ms,
                process_creation: Some(exact_us),
                route: ResolvedObservation::Opened {
                    session_id: "ses-1".to_owned(),
                    directory: None,
                },
            },
        );
        let claims = std::collections::HashMap::new();
        // 同源整秒 process_fact（sec * 1000）+ 非零亚秒微秒余数（+123_456）必须返回 true。
        assert!(is_observed_window_unique_pure(
            &observations,
            &claims,
            now_ms,
            100,
            "ses-1",
            &|pid| (pid == 100).then_some(started_at_ms),
            &|pid| (pid == 100).then_some(exact_us),
        ));
        // 微秒代际漂移 +1 必须返回 false（防 PID 复用）。
        assert!(!is_observed_window_unique_pure(
            &observations,
            &claims,
            now_ms,
            100,
            "ses-1",
            &|pid| (pid == 100).then_some(started_at_ms),
            &|pid| (pid == 100).then_some(exact_us + 1),
        ));
        // 第二窗打开同一 session_id 必须返回 false。
        observations.insert(
            200u32,
            opencode_observation::WindowObservation {
                pid: 200,
                boot_id: "boot-2".to_owned(),
                started_at_ms,
                observed_at_ms: now_ms,
                process_creation: Some(exact_us),
                route: ResolvedObservation::Opened {
                    session_id: "ses-1".to_owned(),
                    directory: None,
                },
            },
        );
        assert!(!is_observed_window_unique_pure(
            &observations,
            &claims,
            now_ms,
            100,
            "ses-1",
            &|_| Some(started_at_ms),
            &|_| Some(exact_us),
        ));
    }

    #[test]
    fn macos_physical_admission_evidence_enforces_d24_bridge_v2_and_revocations() {
        let sha_a = "a".repeat(64);
        let sha_b = "b".repeat(64);
        let sha_c = "c".repeat(64);
        let runtime = super::super::types::RuntimeKey {
            service_id: "svc-1".to_owned(),
            pid: 200,
            started_at_ms: 2_000,
        };
        let facts = ManagedHubFacts {
            window_pid: 100,
            window_creation: 1_000_000,
            selected_window_unique: true,
            service_pid: 200,
            service_creation: 2_000_000,
            service_creation_matches: true,
            launch_form: Some(LAUNCH_MANAGED),
            service_topology: "registered",
            tui_sha256: Some(&sha_a),
            service_sha256: Some(&sha_b),
            contract_sha256: Some(&sha_c),
            generation_ready: false,
        };
        let bridge_v2 = BridgeStatus {
            attested: true,
            runtime: Some(runtime.clone()),
            incarnation: Some("inc-1".to_owned()),
            location: Some("/proj".to_owned()),
            peer_pid: Some(200),
            live_peer_count: 1,
            v1_upgrade_required: false,
            last_error: None,
        };
        let mut view = PublicNativeView {
            message_ids: Default::default(),
            session_id: "ses-1".to_owned(),
            model: None,
            service_id: Some("svc-1".to_owned()),
            service_pid: Some(200),
            service_url: None,
            directory: Some("/proj".to_owned()),
            binding_required: false,
            desktop_bound: false,
            binding_token: "tok".to_owned(),
            revision: 1,
            complete: true,
            partial_reason: None,
            capabilities: NativeOperationId::ALL
                .into_iter()
                .map(|op| {
                    (
                        op,
                        OperationAvailability {
                            allowed: true,
                            evidence: "contract".to_owned(),
                            reason_code: None,
                        },
                    )
                })
                .collect(),
            read_capabilities: Default::default(),
            messages: Vec::new(),
            pending: Vec::new(),
            pending_unavailable: None,
            forms_unavailable: None,
            permissions_unavailable: None,
            messages_unavailable: None,
            inbox_unavailable: None,
            agents_unavailable: None,
            operation_decisions: Default::default(),
            capability_revision: None,
            initial_mode_only: None,
            previous_dispatch_revision: None,
            previous_dispatch_reason: None,
            object_revision: None,
            inbox: Vec::new(),
            runtime_state: "idle".to_owned(),
            permission_rules: Vec::new(),
            permission_rules_known: false,
            files: Default::default(),
            tool_call_ids: Default::default(),
            question_answers: Default::default(),
        };

        // 正常桥 v2：放行允许的写操作，admission_recorded 恒 false，D24 强制关闭 promote_inbox/steer/prioritize_outbox。
        let ev = build_macos_physical_admission_evidence(
            &mut view,
            &facts,
            Some(&bridge_v2),
            Some(&runtime),
            None,
            None,
            None,
            None,
            Some(true),
        );
        assert_eq!(ev.bridge, "confirmed");
        assert_eq!(ev.ownership, "verified");
        assert!(ev.operations.iter().all(|o| !o.admission_recorded));
        assert!(view.capabilities[&NativeOperationId::Send].allowed);
        assert!(view.capabilities[&NativeOperationId::PermissionAlways].allowed);
        assert!(view.capabilities[&NativeOperationId::Retract].allowed);
        assert!(!view.capabilities[&NativeOperationId::PromoteInbox].allowed);
        assert_eq!(
            view.capabilities[&NativeOperationId::PromoteInbox]
                .reason_code
                .as_deref(),
            Some(codes::OC_GATE_SEMANTICS_UNPROVEN)
        );
        assert!(!view.operation_decisions["steer"].allowed);
        assert!(!view.operation_decisions["prioritize_outbox"].allowed);
        assert!(view.operation_decisions["rebind_outbox"].allowed);

        // 即使旧聚合状态携带原始错误，也只输出受控的目标握手状态。
        let waiting = BridgeStatus {
            attested: false,
            live_peer_count: 0,
            last_error: Some("/Users/private/secret".to_owned()),
            ..bridge_v2.clone()
        };
        let ev_waiting = build_macos_physical_admission_evidence(
            &mut view.clone(),
            &facts,
            Some(&waiting),
            Some(&runtime),
            None,
            None,
            None,
            None,
            Some(true),
        );
        assert_eq!(
            ev_waiting.bridge_reason.as_deref(),
            Some("bridge_peer_absent")
        );

        // 旧桥 v1：全部写操作拒绝且显式上报 bridge_v1_upgrade_required。
        let bridge_v1 = BridgeStatus {
            attested: false,
            v1_upgrade_required: true,
            ..bridge_v2.clone()
        };
        let ev_v1 = build_macos_physical_admission_evidence(
            &mut view,
            &facts,
            Some(&bridge_v1),
            Some(&runtime),
            None,
            None,
            None,
            None,
            Some(true),
        );
        assert_eq!(ev_v1.bridge, "failed");
        assert_eq!(
            ev_v1.bridge_reason.as_deref(),
            Some("bridge_v1_upgrade_required")
        );
        assert!(!view.capabilities[&NativeOperationId::Send].allowed);
        assert!(view.capabilities[&NativeOperationId::ReadMessages].allowed);

        // Bug P1 回归：view.capabilities 中 Send.allowed 已被锁定/未认领压低为 false，
        // 但原始 raw_capabilities 中 Send.allowed = true 时，仍须标 contract_supported = true
        // 并透出真实 declined_reason，绝不误报为 OC_CONTRACT_MISSING。
        let raw_caps = NativeOperationId::ALL
            .into_iter()
            .map(|op| {
                (
                    op,
                    OperationAvailability {
                        allowed: true,
                        evidence: "openapi".to_owned(),
                        reason_code: None,
                    },
                )
            })
            .collect();
        view.capabilities.insert(
            NativeOperationId::Send,
            OperationAvailability {
                allowed: false,
                evidence: "locked".to_owned(),
                reason_code: Some(codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED.to_owned()),
            },
        );
        let ev_locked = build_macos_physical_admission_evidence(
            &mut view,
            &facts,
            Some(&bridge_v2),
            Some(&runtime),
            None,
            Some(codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED),
            None,
            Some(&raw_caps),
            Some(false),
        );
        assert_eq!(
            view.operation_decisions["attachments"].compatibility,
            Compatibility::Unsupported,
            "raw_attachments=false 时不得将 attachments 投影覆盖为 Supported"
        );
        assert!(!view.operation_decisions["attachments"].allowed);
        assert_eq!(
            view.operation_decisions["attachments"]
                .reason_code
                .as_deref(),
            Some(codes::OC_CONTRACT_MISSING)
        );
        let send_op = ev_locked
            .operations
            .iter()
            .find(|o| o.operation == NativeOperationId::Send.as_str())
            .expect("send op in evidence");
        assert!(
            send_op.contract_supported,
            "raw_capabilities 放行时 contract_supported 必须为 true"
        );
        assert!(!send_op.allowed);
        assert_eq!(
            view.capabilities[&NativeOperationId::Send]
                .reason_code
                .as_deref(),
            Some(codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED)
        );
    }

    /// 隔离真机 M2b 强制内部止损闸：
    /// 零测试准入注入（不使用 `set_windows_operation_evidence_for_tests` / 不改 `attribution_evidence` /
    /// 不绕过 `BridgeRuntime::start_with_retired_store`、设备鉴权、SQLite 账本或 `VerifiedHttpConnection::verify_acceptor`），
    /// 在 `/tmp/oc_m2b_*` 隔离根下裸启动真实 `opencode v2.6.6` 并核验 4 项硬指标：
    /// 1. 正向纯文字发送 1 条：`data_len` `0 -> 1`（`id == "msg_<actionId>"`、正文匹配），账本 `confirmed`；
    /// 2. 同 `actionId` 重放幂等：返回既有 `confirmed`，`data_len` 仍为 `1`；
    /// 3. 断桥反例：停掉 `BridgeRuntime` 后新 `actionId` 被拒，`data_len` 仍为 `1`；
    /// 4. 错窗/换代反例：篡改 `peer.creation` / `tui_creation` / `directory` 后新 `actionId` 被拒，`data_len` 仍为 `1`。
    ///
    /// 运行方式（仅显式 `--exact` 运行，切勿运行仓库其他 `--ignored`）：
    /// `cargo test --manifest-path src-tauri/Cargo.toml --lib opencode_native::macos_send::tests::live_isolated_bare_opencode_m2b_text_send_loop -- --ignored --exact --nocapture --test-threads=1`
    #[tokio::test]
    #[ignore = "live isolated opencode v2.6.6 M2b probe"]
    async fn live_isolated_bare_opencode_m2b_text_send_loop() {
        use crate::services::opencode_native::bridge::BridgePaths;
        use crate::services::opencode_native::bridge_core::RetiredIncarnationStore;
        use crate::services::opencode_native::bridge_install::BridgeInstall;
        use std::os::unix::fs::PermissionsExt;
        use std::path::PathBuf;
        use std::process::{Command, Stdio};
        use std::sync::Arc;
        use std::time::Instant;

        const TUI_OBSERVER_SRC: &str = include_str!("../../monitor/opencode_tui_route.mjs");

        struct CleanupGuard {
            root: PathBuf,
            tmux_label: String,
            service_pid: Option<u32>,
            tui_pid: Option<u32>,
        }

        impl Drop for CleanupGuard {
            fn drop(&mut self) {
                let _ = Command::new("tmux")
                    .args(["-L", &self.tmux_label, "kill-server"])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
                if let Some(pid) = self.tui_pid {
                    let _ = Command::new("kill")
                        .args(["-TERM", &pid.to_string()])
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status();
                }
                if let Some(pid) = self.service_pid {
                    let _ = Command::new("kill")
                        .args(["-TERM", &pid.to_string()])
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status();
                    // 等待隔离服务退出避免残留孤儿进程。
                    let wait_deadline = Instant::now() + Duration::from_secs(5);
                    while Instant::now() < wait_deadline {
                        if process_creation(pid).is_none() {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
                if let Some(pid) = self.tui_pid {
                    opencode_observation::remove_observation_for_pid_for_tests(pid);
                }
                let _ = std::fs::remove_dir_all(&self.root);
            }
        }

        fn env_base(root: &Path, bridge_config: &Path) -> Vec<(String, String)> {
            vec![
                (
                    "HOME".into(),
                    root.join("home").to_string_lossy().into_owned(),
                ),
                (
                    "PATH".into(),
                    "/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin:/Users/jarvis/.opencode/bin"
                        .into(),
                ),
                ("TERM".into(), "xterm-256color".into()),
                ("LANG".into(), "C.UTF-8".into()),
                (
                    "XDG_DATA_HOME".into(),
                    root.join("data").to_string_lossy().into_owned(),
                ),
                (
                    "XDG_CONFIG_HOME".into(),
                    root.join("config").to_string_lossy().into_owned(),
                ),
                (
                    "XDG_STATE_HOME".into(),
                    root.join("state").to_string_lossy().into_owned(),
                ),
                (
                    "XDG_CACHE_HOME".into(),
                    root.join("cache").to_string_lossy().into_owned(),
                ),
                (
                    "TMPDIR".into(),
                    root.join("tmp").to_string_lossy().into_owned(),
                ),
                ("NO_PROXY".into(), "127.0.0.1,localhost".into()),
                ("no_proxy".into(), "127.0.0.1,localhost".into()),
                ("OPENCODE_DISABLE_AUTOUPDATE".into(), "1".into()),
                (
                    "TUVIS_OPENCODE_BRIDGE_CONFIG".into(),
                    bridge_config.to_string_lossy().into_owned(),
                ),
            ]
        }

        fn run_env_i(
            bin: &Path,
            cwd: &Path,
            envs: &[(String, String)],
            args: &[&str],
        ) -> std::process::Output {
            let mut cmd = Command::new("/usr/bin/env");
            cmd.arg("-i");
            for (k, v) in envs {
                cmd.arg(format!("{k}={v}"));
            }
            cmd.arg(bin)
                .args(args)
                .current_dir(cwd)
                .output()
                .expect("exec env -i opencode")
        }

        fn process_start_ms_sysinfo(pid: u32) -> Option<i64> {
            let spid = sysinfo::Pid::from_u32(pid);
            let mut sys = sysinfo::System::new();
            sys.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[spid]), true);
            let secs = i64::try_from(sys.process(spid)?.start_time()).ok()?;
            (secs > 0).then(|| secs * 1000)
        }

        let opencode_bin = PathBuf::from("/Users/jarvis/.opencode/bin/opencode");
        assert!(opencode_bin.is_file(), "缺少本机 opencode 二进制");

        let rand_id: u64 = rand::random();
        let label = format!("oc_m2b_{rand_id:08x}");
        let root = PathBuf::from(format!("/tmp/{label}"));
        for sub in [
            "home",
            "data",
            "config/opencode",
            "state",
            "cache",
            "tmp",
            "project",
            "other_project",
            "bridge",
        ] {
            std::fs::create_dir_all(root.join(sub)).expect("创建隔离目录");
        }
        let _ = std::fs::set_permissions(root.join("tmp"), std::fs::Permissions::from_mode(0o700));
        let root_real = root.canonicalize().expect("root realpath");
        let project = root_real.join("project");
        let other_project = root_real.join("other_project");

        let mut guard = CleanupGuard {
            root: root_real.clone(),
            tmux_label: label.clone(),
            service_pid: None,
            tui_pid: None,
        };

        // 1. 先写入安全禁用模型/自动更新/分享的隔离 opencode.json，并用真实 BridgeInstall 安装 v2 桥插件。
        let config_path = root_real.join("config/opencode/opencode.json");
        std::fs::write(
            &config_path,
            serde_json::to_vec_pretty(&json!({
                "autoupdate": false,
                "share": "disabled",
                "model": "none/disabled-model"
            }))
            .unwrap(),
        )
        .expect("写入隔离 opencode.json");
        let bridge_paths = BridgePaths::in_dir(root_real.join("bridge"));
        let installer = BridgeInstall::new(bridge_paths.clone(), config_path.clone());
        let install_status = installer.install().expect("BridgeInstall 写入 v2 插件");
        assert!(
            install_status.is_current(),
            "桥插件必须为 Current: {install_status:?}"
        );

        // 安装真实只读路由观察器到隔离配置目录（不碰 ~/.config/opencode）。
        let observer_dir = root_real.join("config/opencode/plugins/tuvis-route-observer");
        std::fs::create_dir_all(&observer_dir).expect("创建观察器目录");
        std::fs::write(observer_dir.join("tui.mjs"), TUI_OBSERVER_SRC).expect("写入观察器");

        // 2. 用 env -i + `opencode debug paths` 全路径 realpath 核验 100% 落在隔离根下。
        let envs = env_base(&root_real, &bridge_paths.config);
        let debug_out = run_env_i(&opencode_bin, &project, &envs, &["debug", "paths"]);
        assert!(
            debug_out.status.success(),
            "opencode debug paths 失败: {}",
            String::from_utf8_lossy(&debug_out.stderr)
        );
        let debug_text = String::from_utf8_lossy(&debug_out.stdout);
        let mut checked_paths = 0usize;
        for line in debug_text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let raw_path = trimmed
                .split_once(char::is_whitespace)
                .map(|(_, rest)| rest.trim())
                .unwrap_or(trimmed);
            if raw_path.starts_with('/') {
                let candidate = Path::new(raw_path);
                let resolved = candidate
                    .canonicalize()
                    .unwrap_or_else(|_| candidate.to_path_buf());
                assert!(
                    resolved.starts_with(&root_real),
                    "隔离路径越界！line={line:?} resolved={} root={}",
                    resolved.display(),
                    root_real.display()
                );
                checked_paths += 1;
            }
        }
        assert!(checked_paths >= 3, "debug paths 核验行数过少: {debug_text}");
        println!(
            "M2B_DEBUG_PATHS_OK checked={checked_paths} root={}",
            root_real.display()
        );

        // 3. 预置隔离端口（先绑再放，无冲突），准备隔离 SQLite（真实 schema + migration + 设备表）和真实 BridgeRuntime。
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").expect("分配空闲回环端口");
            l.local_addr().unwrap().port()
        };
        let set_host = run_env_i(
            &opencode_bin,
            &project,
            &envs,
            &["service", "set", "hostname", "127.0.0.1"],
        );
        assert!(
            set_host.status.success(),
            "set hostname failed: {}",
            String::from_utf8_lossy(&set_host.stderr)
        );
        let set_port = run_env_i(
            &opencode_bin,
            &project,
            &envs,
            &["service", "set", "port", &port.to_string()],
        );
        assert!(
            set_port.status.success(),
            "set port failed: {}",
            String::from_utf8_lossy(&set_port.stderr)
        );

        let devices = pairing::DeviceStore::memory();
        devices
            .with(|conn| {
                pairing::persist_device(
                    conn,
                    &pairing::NewDevice {
                        id: "dev-m2b".into(),
                        name: "m2b-isolated".into(),
                        ua: "ua-m2b".into(),
                        origin_ip: "127.0.0.1#m2b".into(),
                        via: "lan".into(),
                        paired_at: chrono::Utc::now().timestamp_millis(),
                    },
                )
            })
            .expect("种入隔离设备");
        let actions = NativeActionStore::new(devices.clone());
        let input = DiscoveryInput {
            state_file: root_real.join("state/opencode/service.json"),
            home: root_real.join("home"),
        };
        let fact_fn: Arc<dyn Fn(u32) -> Option<i64> + Send + Sync> =
            Arc::new(process_start_ms_sysinfo);
        let bridge = BridgeRuntime::start_with_retired_store(
            bridge_paths.clone(),
            input.clone(),
            Arc::clone(&fact_fn),
            RetiredIncarnationStore::from_device_store(devices.clone()),
        )
        .await
        .expect("启动真实 Unix BridgeRuntime");

        // 4. 在隔离 tmux 中直接裸启动 `opencode`（不预启 `serve --service`、不传 `--server`、不传 `--session`）。
        let mut launch_cmd = format!("cd '{}' && exec /usr/bin/env -i", project.display());
        for (k, v) in &envs {
            launch_cmd.push(' ');
            launch_cmd.push_str(&format!("{k}='{v}'"));
        }
        launch_cmd.push_str(&format!(" '{}'", opencode_bin.display()));
        let tmux_start = Command::new("tmux")
            .args([
                "-L",
                &label,
                "new-session",
                "-d",
                "-x",
                "120",
                "-y",
                "40",
                "-s",
                "tui",
                &launch_cmd,
            ])
            .status()
            .expect("启动隔离 tmux 裸 opencode");
        assert!(tmux_start.success(), "tmux new-session failed");

        // 等待观察器登记文件与隔离后台 service.json 自动就绪。
        let start_wait = Instant::now();
        let tui_reg_dir = opencode_observation::registration_dir_for(&input.home);
        let mut descriptor_opt = None;
        let mut tui_pid_opt = None;
        while start_wait.elapsed() < Duration::from_secs(30) {
            if descriptor_opt.is_none() {
                if let Ok(d) = discover(
                    &input,
                    &|p| std::fs::read(p).map_err(|_| unverified("missing")),
                    &*fact_fn,
                ) {
                    guard.service_pid = Some(d.runtime.pid);
                    descriptor_opt = Some(d);
                }
            }
            if tui_pid_opt.is_none() {
                if let Ok(entries) = std::fs::read_dir(&tui_reg_dir) {
                    for entry in entries.flatten() {
                        let p = entry.path();
                        if p.extension().and_then(|e| e.to_str()) == Some("json") {
                            if let Ok(bytes) = std::fs::read(&p) {
                                if let Some(reg) = opencode_observation::parse_registration(&bytes)
                                {
                                    guard.tui_pid = Some(reg.pid);
                                    tui_pid_opt = Some(reg.pid);
                                    break;
                                }
                            }
                        }
                    }
                }
            }
            if descriptor_opt.is_some() && tui_pid_opt.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let descriptor = descriptor_opt.unwrap_or_else(|| {
            let pane = Command::new("tmux")
                .args(["-L", &label, "capture-pane", "-p", "-t", "tui"])
                .output()
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                .unwrap_or_default();
            panic!("裸 opencode 未生成 service.json\n--- tmux ---\n{pane}");
        });
        let tui_pid = tui_pid_opt.unwrap_or_else(|| {
            let pane = Command::new("tmux")
                .args(["-L", &label, "capture-pane", "-p", "-t", "tui"])
                .output()
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                .unwrap_or_default();
            panic!("观察器未生成登记文件\n--- tmux ---\n{pane}");
        });
        let tui_creation = process_creation(tui_pid).expect("读取裸 opencode TUI 微秒代际");
        let srv_creation = process_creation(descriptor.runtime.pid).expect("读取隔离服务微秒代际");

        // 5. 创建空白合成会话（零模型调用），并用 `tmux` 切入该会话直至观察器上报 Opened(session_id)。
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let created = http
            .post(format!(
                "{}/api/session",
                descriptor.endpoint.as_str().trim_end_matches('/')
            ))
            .basic_auth(BASIC_USER, Some(&descriptor.password))
            .json(&json!({
                "title": "m2b-blank-synthetic",
                "location": { "directory": project },
            }))
            .send()
            .await
            .expect("创建空白合成会话");
        assert!(
            created.status().is_success(),
            "POST /api/session failed: {}",
            created.status()
        );
        let created_json: Value = created.json().await.expect("解析会话 JSON");
        let session_id = created_json["data"]["id"]
            .as_str()
            .or_else(|| created_json["id"].as_str())
            .expect("提取合成 session_id")
            .to_owned();
        println!(
            "M2B_SESSION_CREATED sid={session_id} tui_pid={tui_pid} srv_pid={}",
            descriptor.runtime.pid
        );

        // 等待真实 v2 桥完成握手（attested=true, v1_upgrade_required=false）。
        let bridge_wait = Instant::now();
        let mut bridge_status = bridge.status().await;
        while !bridge_status.attested && bridge_wait.elapsed() < Duration::from_secs(20) {
            tokio::time::sleep(Duration::from_millis(200)).await;
            bridge_status = bridge.status().await;
        }
        if !bridge_status.attested {
            let log_tail =
                std::fs::read_to_string(root_real.join("data/opencode/log/opencode.log"))
                    .unwrap_or_default();
            panic!("真实 v2 桥未就绪: {bridge_status:?}\n--- log ---\n{log_tail}");
        }
        assert!(
            !bridge_status.v1_upgrade_required,
            "运行中桥必须是 v2 而非 v1: {bridge_status:?}"
        );
        println!(
            "M2B_BRIDGE_V2_OK peers={} attested={}",
            bridge_status.live_peer_count, bridge_status.attested
        );

        // 在裸 opencode TUI 中通过命令面板打开 sessions 列表并选择刚建的空白合成会话。
        let open_wait = Instant::now();
        let mut opened = false;
        // 尝试 Ctrl+X + l（OpenCode 切换会话快捷键）或输入 /sessions 回车。
        let _ = Command::new("tmux")
            .args(["-L", &label, "send-keys", "-t", "tui", "/sessions", "Enter"])
            .status();
        tokio::time::sleep(Duration::from_millis(800)).await;
        let _ = Command::new("tmux")
            .args(["-L", &label, "send-keys", "-t", "tui", "Enter"])
            .status();
        let mut retried_ctrl_x = false;
        while open_wait.elapsed() < Duration::from_secs(25) {
            opencode_observation::collect_once_in_for_tests(&input.home).await;
            if let Some(obs) = opencode_observation::observation_for_pid_for_tests(tui_pid) {
                if matches!(obs.route, ResolvedObservation::Opened { session_id: ref opened_sid, .. } if opened_sid == &session_id)
                {
                    assert_eq!(obs.process_creation, Some(tui_creation));
                    opened = true;
                    break;
                }
            }
            if !retried_ctrl_x && open_wait.elapsed() > Duration::from_secs(4) {
                retried_ctrl_x = true;
                let _ = Command::new("tmux")
                    .args(["-L", &label, "send-keys", "-t", "tui", "C-x", "l"])
                    .status();
                tokio::time::sleep(Duration::from_millis(600)).await;
                let _ = Command::new("tmux")
                    .args(["-L", &label, "send-keys", "-t", "tui", "Enter"])
                    .status();
            }
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
        if !opened {
            let pane = Command::new("tmux")
                .args(["-L", &label, "capture-pane", "-p", "-t", "tui"])
                .output()
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                .unwrap_or_default();
            let obs_now = opencode_observation::observation_for_pid_for_tests(tui_pid);
            panic!("TUI 未切入空白合成会话 {session_id}; obs={obs_now:?}\n--- tmux ---\n{pane}");
        }

        fn summarize_messages(body: &Value) -> (usize, usize, Vec<String>) {
            let Some(items) = body.get("data").and_then(Value::as_array) else {
                return (0, 0, Vec::new());
            };
            let mut user_count = 0usize;
            let mut summary = Vec::with_capacity(items.len());
            for item in items {
                let id = item.get("id").and_then(Value::as_str).unwrap_or("?");
                let kind = item
                    .get("type")
                    .or_else(|| item.get("role"))
                    .and_then(Value::as_str)
                    .unwrap_or("?");
                if kind == "user" {
                    user_count += 1;
                }
                summary.push(format!("{id}:{kind}"));
            }
            (items.len(), user_count, summary)
        }

        // 辅助：读取 OpenCode 正式消息记录计数。
        let fetch_message_count = |url: reqwest::Url, pw: String, sid: String| {
            let client = http.clone();
            async move {
                let resp = client
                    .get(format!(
                        "{}/api/session/{sid}/message",
                        url.as_str().trim_end_matches('/')
                    ))
                    .basic_auth(BASIC_USER, Some(&pw))
                    .send()
                    .await
                    .expect("读取消息列表");
                assert!(
                    resp.status().is_success(),
                    "GET /message status={}",
                    resp.status()
                );
                let body: Value = resp.json().await.expect("解析 /message JSON");
                let (len, user_count, summary) = summarize_messages(&body);
                (len, user_count, summary, body)
            }
        };

        let (before_len, before_users, _, _) = fetch_message_count(
            descriptor.endpoint.clone(),
            descriptor.password.clone(),
            session_id.clone(),
        )
        .await;
        assert_eq!(before_len, 0, "合成空白会话初始消息数必须为 0");
        assert_eq!(before_users, 0);
        println!("M2B_BEFORE_COUNT data_len={before_len} user_count={before_users}");

        let actor = NativeActor {
            device_id: "dev-m2b".into(),
            device_name: "m2b-isolated".into(),
            signature_enabled: false,
        };
        let ctx = MacosManagedSendContext {
            discovery_input: &input,
            process_fact: &*fact_fn,
            bridge: &bridge,
            actions: &actions,
            devices: &devices,
            tui_pid,
            expected_tui_creation_us: tui_creation,
            expected_service_creation_us: srv_creation,
            expected_directory: &project,
            session_id: &session_id,
        };

        // 硬指标 1：正向纯文字发送 1 条（data_len 0 -> 1，user_count 0 -> 1，账本 confirmed）。
        let act1 = format!("act_m2b_pos_{rand_id:08x}");
        let msg1 = client_message_id_of(&act1);
        let text1 = "M2B_ISOLATED_PURE_TEXT_CHECK";
        let view1 = macos_managed_preflight_and_send(&ctx, &actor, &act1, text1)
            .await
            .expect("M2b 正向纯文字发送必须成功");
        assert_eq!(view1.state, ActionState::Confirmed);
        assert_eq!(view1.native_id.as_deref(), Some(msg1.as_str()));
        let (after1_len, after1_users, summary1, body1) = fetch_message_count(
            descriptor.endpoint.clone(),
            descriptor.password.clone(),
            session_id.clone(),
        )
        .await;
        assert_eq!(
            after1_users, 1,
            "正向发送后 user 消息数必须恰为 1; summary={summary1:?}"
        );
        assert!(message_readback_matches(&body1, &msg1, text1));
        assert_eq!(
            body1["data"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|item| item.get("id").and_then(Value::as_str) == Some(msg1.as_str()))
                .count(),
            1,
            "clientMessageId 必须恰出现 1 次"
        );
        println!(
            "M2B_METRIC1_POSITIVE_OK data_len={before_len}->{after1_len} user_count={before_users}->{after1_users} state={:?} native_id={:?} summary={summary1:?}",
            view1.state, view1.native_id
        );

        // 等待 OpenCode 对第一条 user 消息的异步回合（如 none/disabled-model 的本地报错占位符与 idle 帧）
        // 完全落定后再冻结重放与反例基线；同时打印非 user 条目的角色与错误摘要以确证零模型调用。
        let settle_start = Instant::now();
        let mut last_snapshot = summary1.clone();
        let mut stable_since = Instant::now();
        let (pre_replay_len, pre_replay_users, pre_replay_summary) = loop {
            tokio::time::sleep(Duration::from_millis(300)).await;
            let (cur_len, cur_users, cur_summary, cur_body) = fetch_message_count(
                descriptor.endpoint.clone(),
                descriptor.password.clone(),
                session_id.clone(),
            )
            .await;
            if cur_summary != last_snapshot {
                last_snapshot = cur_summary.clone();
                stable_since = Instant::now();
            }
            let saw_idle = cur_summary.iter().any(|entry| entry.ends_with(":idle"));
            if (saw_idle && stable_since.elapsed() >= Duration::from_millis(1000))
                || settle_start.elapsed() >= Duration::from_secs(20)
            {
                let non_user_notes: Vec<String> = cur_body["data"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|item| {
                        item.get("type")
                            .or_else(|| item.get("role"))
                            .and_then(Value::as_str)
                            != Some("user")
                    })
                    .map(|item| {
                        let id = item.get("id").and_then(Value::as_str).unwrap_or("?");
                        let kind = item
                            .get("type")
                            .or_else(|| item.get("role"))
                            .and_then(Value::as_str)
                            .unwrap_or("?");
                        let err = item
                            .get("error")
                            .map(|e| e.to_string())
                            .unwrap_or_else(|| "none".to_owned());
                        format!("{id}:{kind}(err={err})")
                    })
                    .collect();
                println!(
                    "M2B_PRE_REPLAY data_len={cur_len} user_count={cur_users} summary={cur_summary:?} non_user={non_user_notes:?} elapsed_ms={}",
                    settle_start.elapsed().as_millis()
                );
                break (cur_len, cur_users, cur_summary);
            }
        };
        assert_eq!(
            pre_replay_users, 1,
            "等待异步状态落定后 user 消息数必须仍为 1; summary={pre_replay_summary:?}"
        );

        // 硬指标 2：同 actionId 重放幂等（返回既有 confirmed，user_count 仍为 1，data_len 零变化）。
        let replay = macos_managed_preflight_and_send(&ctx, &actor, &act1, text1)
            .await
            .expect("同 actionId 重放必须返回既有 confirmed");
        assert_eq!(replay.state, ActionState::Confirmed);
        assert_eq!(replay.native_id, view1.native_id);
        let (after2_len, after2_users, summary2, body2) = fetch_message_count(
            descriptor.endpoint.clone(),
            descriptor.password.clone(),
            session_id.clone(),
        )
        .await;
        assert_eq!(
            after2_users, 1,
            "同 actionId 重放后 user 消息数必须仍为 1; summary={summary2:?}"
        );
        assert_eq!(
            after2_len, pre_replay_len,
            "同 actionId 重放期间 data_len 必须零增量; pre={pre_replay_summary:?} post={summary2:?}"
        );
        assert_eq!(
            body2["data"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|item| item.get("id").and_then(Value::as_str) == Some(msg1.as_str()))
                .count(),
            1,
            "重放后 clientMessageId 仍必须恰出现 1 次"
        );
        println!(
            "M2B_METRIC2_IDEMPOTENT_OK data_len={pre_replay_len}->{after2_len} user_count={after2_users} state={:?} summary={summary2:?}",
            replay.state
        );

        // 硬指标 4（先于断桥执行，验证桥仍在场时错窗/换代反例被物理与代际门精准拦截）。
        let act_bad_srv = format!("act_m2b_bad_srv_{rand_id:08x}");
        let bad_srv_ctx = MacosManagedSendContext {
            expected_service_creation_us: srv_creation + 1,
            ..MacosManagedSendContext {
                discovery_input: &input,
                process_fact: &*fact_fn,
                bridge: &bridge,
                actions: &actions,
                devices: &devices,
                tui_pid,
                expected_tui_creation_us: tui_creation,
                expected_service_creation_us: srv_creation,
                expected_directory: &project,
                session_id: &session_id,
            }
        };
        let err_srv =
            macos_managed_preflight_and_send(&bad_srv_ctx, &actor, &act_bad_srv, "SHOULD_NOT_SEND")
                .await
                .expect_err("篡改 peer.creation 必须被拒绝");

        let act_bad_tui = format!("act_m2b_bad_tui_{rand_id:08x}");
        let bad_tui_ctx = MacosManagedSendContext {
            expected_tui_creation_us: tui_creation + 1,
            ..MacosManagedSendContext {
                discovery_input: &input,
                process_fact: &*fact_fn,
                bridge: &bridge,
                actions: &actions,
                devices: &devices,
                tui_pid,
                expected_tui_creation_us: tui_creation,
                expected_service_creation_us: srv_creation,
                expected_directory: &project,
                session_id: &session_id,
            }
        };
        let err_tui =
            macos_managed_preflight_and_send(&bad_tui_ctx, &actor, &act_bad_tui, "SHOULD_NOT_SEND")
                .await
                .expect_err("篡改 tui_creation 必须被拒绝");

        let act_bad_dir = format!("act_m2b_bad_dir_{rand_id:08x}");
        let bad_dir_ctx = MacosManagedSendContext {
            expected_directory: &other_project,
            ..MacosManagedSendContext {
                discovery_input: &input,
                process_fact: &*fact_fn,
                bridge: &bridge,
                actions: &actions,
                devices: &devices,
                tui_pid,
                expected_tui_creation_us: tui_creation,
                expected_service_creation_us: srv_creation,
                expected_directory: &project,
                session_id: &session_id,
            }
        };
        let err_dir =
            macos_managed_preflight_and_send(&bad_dir_ctx, &actor, &act_bad_dir, "SHOULD_NOT_SEND")
                .await
                .expect_err("篡改 directory 必须被拒绝");

        let (after4_len, after4_users, summary4, _) = fetch_message_count(
            descriptor.endpoint.clone(),
            descriptor.password.clone(),
            session_id.clone(),
        )
        .await;
        assert_eq!(after4_users, 1, "错窗/换代反例后 user 消息数必须仍为 1");
        assert_eq!(
            after4_len, after2_len,
            "错窗/换代反例后 data_len 必须零增量"
        );
        for rejected in [&act_bad_srv, &act_bad_tui, &act_bad_dir] {
            let rejected_mid = client_message_id_of(rejected);
            assert!(
                !summary4.iter().any(|s| s.starts_with(&rejected_mid)),
                "被拒消息不得落盘: {rejected_mid}"
            );
        }
        println!(
            "M2B_METRIC4_MISMATCH_OK data_len={after2_len}->{after4_len} user_count={after4_users} bad_srv={} bad_tui={} bad_dir={}",
            err_srv.code, err_tui.code, err_dir.code
        );

        // 硬指标 3：停掉 BridgeRuntime 后发起新 actionId 发送 → 被拒绝，user_count 仍为 1，data_len 零增量。
        let act_no_bridge = format!("act_m2b_no_bridge_{rand_id:08x}");
        bridge.shutdown().await;
        let err_bridge =
            macos_managed_preflight_and_send(&ctx, &actor, &act_no_bridge, "SHOULD_NOT_SEND")
                .await
                .expect_err("断桥后必须被拒绝");
        let (after3_len, after3_users, summary3, _) = fetch_message_count(
            descriptor.endpoint.clone(),
            descriptor.password.clone(),
            session_id.clone(),
        )
        .await;
        assert_eq!(after3_users, 1, "断桥反例后 user 消息数必须仍为 1");
        assert_eq!(after3_len, after4_len, "断桥反例后 data_len 必须零增量");
        assert!(
            !summary3
                .iter()
                .any(|s| s.starts_with(&client_message_id_of(&act_no_bridge))),
            "断桥被拒消息不得落盘"
        );
        let ledger_rows: Vec<(String, String)> = devices.with(|conn| {
            let mut stmt = conn
                .prepare("SELECT action_id, state FROM opencode_native_actions ORDER BY action_id")
                .expect("prepare ledger audit");
            stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .expect("query ledger audit")
                .map(|r| r.expect("row"))
                .collect()
        });
        assert_eq!(
            ledger_rows,
            vec![(act1.clone(), "confirmed".to_owned())],
            "隔离账本必须仅保留正向 confirmed 的 1 行"
        );
        println!(
            "M2B_METRIC3_DISCONNECTED_BRIDGE_OK data_len={after4_len}->{after3_len} user_count={after3_users} err={} ledger_rows={ledger_rows:?}",
            err_bridge.code
        );
    }
}
