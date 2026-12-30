//! OpenCode 原生端到端连接诊断模型（S1–S8，受控脱敏枚举）。
//!
//! 本模块为桌面端 `[opencode_connectivity]` 日志与移动端「连接详情」折叠面板提供
//! 单一事实来源：
//! - `id`、`key`、`status`、`reason_code` 全部限定为编译期 `&'static str` 受控词；
//! - 绝不包含密码、令牌、nonce、真实路径、真实 PID、会话 ID 或消息正文/摘要。

use super::managed_admission::AdmissionEvidence;
use super::types::{
    codes, ActionState, ActionView, MacosAdmissionEvidence, NativeError, NativeOperationId,
    PublicNativeView,
};

/// 单个连接诊断阶段（S1–S8）。全部字段为受控静态字符串，从类型上杜绝敏感信息泄露。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectivityStage {
    pub id: &'static str,
    pub key: &'static str,
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<&'static str>,
}

impl ConnectivityStage {
    const fn new(
        id: &'static str,
        key: &'static str,
        status: &'static str,
        reason_code: Option<&'static str>,
    ) -> Self {
        Self {
            id,
            key,
            status,
            reason_code,
        }
    }

    /// 动作管道默认态（尚无近期动作结果）。
    pub const fn s8_idle() -> Self {
        Self::new("S8", "action_pipeline", "idle", None)
    }
}

/// 视图级连接诊断输入（仅引用内存事实，不执行 I/O、不透传原始文本）。
pub(crate) struct ConnectivityViewInput<'a> {
    pub view: &'a PublicNativeView,
    pub contract_fetch_failed: bool,
    pub route_reason_code: Option<&'a str>,
    pub admission_evidence: Option<&'a AdmissionEvidence>,
    pub macos_h02_evidence: Option<&'a MacosAdmissionEvidence>,
    /// 本机代理已安全豁免（确认未转发至 OpenCode）时置 `true`。
    pub proxy_exempted: bool,
    /// C3 读写分离降级时的原始受控失败 `(code, detail)`，仅用于映射受控 token。
    pub fallback_failure: Option<(&'a str, Option<&'a str>)>,
    pub last_s8: Option<ConnectivityStage>,
}

/// 将 S1 观察器原因文本映射为受控 token。
pub fn map_observer_reason(raw: Option<&str>) -> Option<&'static str> {
    let word = raw?.trim();
    match word {
        "observer_missing" | "unobserved" => Some("observer_missing"),
        "window_not_found" | "not_found" => Some("window_not_found"),
        "window_detached" | "detached" => Some("window_detached"),
        "window_reloaded" | "reloaded" => Some("window_reloaded"),
        "window_generation_mismatch" | "generation_mismatch" | codes::OC_GENERATION_MISMATCH => {
            Some("window_generation_mismatch")
        }
        _ => {
            let lower = word.to_ascii_lowercase();
            if lower.contains("reloaded") {
                Some("window_reloaded")
            } else if lower.contains("detached") {
                Some("window_detached")
            } else if lower.contains("generation") {
                Some("window_generation_mismatch")
            } else if lower.contains("not_found") || lower.contains("multiple observed") {
                Some("window_not_found")
            } else if lower.contains("observer") || lower.contains("unobserved") {
                Some("observer_missing")
            } else {
                None
            }
        }
    }
}

/// 将 S2 启动形态词映射为 `(status, reason_code)`。
pub fn map_launch_form(raw: Option<&str>) -> (&'static str, Option<&'static str>) {
    match raw.map(str::trim) {
        Some("managed") => ("ok", Some("managed")),
        Some("explicit") => ("ok", Some("explicit")),
        Some("standalone_unsupported") => ("fail", Some("standalone_unsupported")),
        Some("launch_form_ambiguous") => ("fail", Some("launch_form_ambiguous")),
        Some("argv_unreadable") | None => ("fail", Some("argv_unreadable")),
        Some(other) => {
            let lower = other.to_ascii_lowercase();
            if lower.contains("standalone") {
                ("fail", Some("standalone_unsupported"))
            } else if lower.contains("ambiguous") {
                ("fail", Some("launch_form_ambiguous"))
            } else {
                ("fail", Some("argv_unreadable"))
            }
        }
    }
}

/// 解析 `tcp_peer_rejected:<word>` 或 `PeerRejectReason` 受控词，严禁透传原文。
pub fn map_tcp_peer_reason(raw: Option<&str>) -> Option<&'static str> {
    let text = raw?.trim();
    let word = text
        .strip_prefix("tcp_peer_rejected:")
        .unwrap_or(text)
        .trim();
    match word {
        "peer_matched" => Some("peer_matched"),
        "peer_matched_with_proxy_exempt" => Some("peer_matched_with_proxy_exempt"),
        "proxy_forwards_to_opencode" => Some("proxy_forwards_to_opencode"),
        "multi_opencode_peers" => Some("multi_opencode_peers"),
        "unresolved_loopback_peer" | "shared_fd_ambiguity" => Some("unresolved_loopback_peer"),
        "tcp_scan_incomplete" => Some("tcp_scan_incomplete"),
        "no_loopback_connection" => Some("no_loopback_connection"),
        "no_opencode_peer" => Some("no_opencode_peer"),
        "generation_drifted" | "window_generation_mismatch" => Some("generation_drifted"),
        _ => None,
    }
}

/// 判断原因文本是否属于 S3/S6 等非桥阶段（严禁误归类为 S5 桥故障）。
fn is_non_bridge_reason(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.starts_with("tcp_peer_rejected:")
        || trimmed == codes::OC_BINDING_KEY_UNAVAILABLE
        || trimmed == codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED
}

/// 将桥预检状态与受控原因映射为 S5 `(status, reason_code)`。
pub fn map_bridge_reason(
    bridge_state: &str,
    bridge_reason: Option<&str>,
) -> (&'static str, Option<&'static str>) {
    let filtered_reason = bridge_reason.filter(|r| !is_non_bridge_reason(r));
    match bridge_state.trim() {
        "confirmed" | "connected" => ("ok", Some("bridge_confirmed")),
        // S3/S6 降级未执行桥确认时保持 skipped，避免把前置故障误归因到 S5。
        "unknown" => ("skipped", None),
        "absent" => {
            if filtered_reason
                .map(|r| r.to_ascii_lowercase().contains("retired"))
                .unwrap_or(false)
            {
                ("fail", Some("bridge_incarnation_retired"))
            } else {
                ("fail", Some("bridge_not_started"))
            }
        }
        _ => {
            let reason = filtered_reason.unwrap_or_default().to_ascii_lowercase();
            if reason.contains("v1_upgrade_required") || reason.contains("bridge_v1") {
                ("fail", Some("bridge_v1_upgrade_required"))
            } else if reason.contains("retired") {
                ("fail", Some("bridge_incarnation_retired"))
            } else if reason.contains("peer_absent") {
                ("fail", Some("bridge_peer_absent"))
            } else if reason.contains("not_started") {
                ("fail", Some("bridge_not_started"))
            } else if reason.contains("session_not_confirmed")
                || reason.contains("session_rejected")
                || reason.contains("reply_mismatch")
                || reason.contains("reply_invalid")
                || reason.contains("session_directory_invalid")
                || reason.contains("directory_check_timeout")
                || reason.contains("runtime_mismatch")
                || reason.contains("conflict")
            {
                ("fail", Some("bridge_session_rejected"))
            } else {
                ("fail", Some("bridge_disconnected"))
            }
        }
    }
}

fn is_same_conn_message(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("same_conn")
        || lower.contains("same-conn")
        || lower.contains("same connection")
        || lower.contains("acceptor")
}

/// 认领已提交但未取得结算回执时，不得把存储故障描述为写前拒绝。
#[cfg(any(windows, target_os = "macos", test))]
pub(crate) fn s8_after_claim() -> ConnectivityStage {
    ConnectivityStage::new(
        "S8",
        "action_pipeline",
        "fail",
        Some("upstream_sent_unconfirmed"),
    )
}

/// 将 `/opencode/actions` 单次执行结果映射为 S8 阶段。
pub fn map_action_outcome_to_s8(result: Result<&ActionView, &NativeError>) -> ConnectivityStage {
    let (status, reason) = match result {
        Ok(view) => match view.state {
            ActionState::Queued => ("pending", Some("queued_busy")),
            ActionState::Dispatching => ("pending", Some("dispatching")),
            ActionState::Acknowledged => ("pending", Some("acknowledged")),
            ActionState::Unconfirmed => ("fail", Some("upstream_sent_unconfirmed")),
            ActionState::UnknownConfirmed => ("closed", Some("unknown_archived")),
            ActionState::Confirmed => ("ok", Some("confirmed")),
            // 只有这些稳定词由已提交的本地事务或正式回读产生。普通结案不推断归属。
            ActionState::Settled => match view.reason_code.as_deref() {
                Some("local_outbox_applied") => ("ok", Some("local_outbox_applied")),
                Some("agent_configured") => ("ok", Some("agent_configured")),
                Some("agent_switched") => ("ok", Some("agent_switched")),
                Some("interrupted") => ("ok", Some("interrupted")),
                _ => ("closed", Some("settled")),
            },
            ActionState::NotSent if view.reason_code.is_none() => ("pending", None),
            ActionState::NotSent => match view.reason_code.as_deref() {
                Some("d24_blocked") => ("fail", Some("d24_blocked")),
                Some("OC_ACTION_CONFLICT" | "claim_conflict") => ("fail", Some("claim_conflict")),
                _ => ("fail", Some("preflight_blocked")),
            },
            ActionState::NotAccepted => ("fail", Some("preflight_blocked")),
        },
        Err(err) => match err.code.as_str() {
            codes::OC_GATE_SEMANTICS_UNPROVEN if err.is_d24_blocked() => {
                ("fail", Some("d24_blocked"))
            }
            codes::OC_GATE_SEMANTICS_UNPROVEN => ("fail", Some("preflight_blocked")),
            "OC_ACTION_CONFLICT" => ("fail", Some("claim_conflict")),
            "OC_LISTENER_NOT_READY" => ("fail", Some("consumer_not_ready")),
            _ if is_same_conn_message(&err.message) => ("fail", Some("same_conn_verify_failed")),
            codes::OC_TRANSPORT_FAILED
            | codes::OC_TRANSPORT_TIMEOUT
            | codes::OC_RESPONSE_INVALID
            | codes::OC_RESPONSE_TOO_LARGE
            | codes::OC_DISPATCH_BUDGET_EXHAUSTED => ("fail", Some("upstream_sent_unconfirmed")),
            _ => ("fail", Some("preflight_blocked")),
        },
    };
    ConnectivityStage::new("S8", "action_pipeline", status, reason)
}

/// 基于 `200 OK` 视图（含可写态与 C3 只读降级态）生成完整 8 阶段诊断。
pub(crate) fn build_stages_from_view(input: &ConnectivityViewInput<'_>) -> Vec<ConnectivityStage> {
    let view = input.view;
    let fallback_code = input.fallback_failure.map(|(code, _)| code);
    let fallback_detail = input.fallback_failure.and_then(|(_, detail)| detail);
    let fallback_tcp_reason = map_tcp_peer_reason(fallback_detail);

    // S1：窗口观察器。
    let s1 = if let Some(h02) = input.macos_h02_evidence {
        match h02.observer_state.as_str() {
            "observed" | "observed_no_boot" | "verified" | "ready" => {
                ConnectivityStage::new("S1", "observer", "ok", None)
            }
            "reloaded" => ConnectivityStage::new("S1", "observer", "fail", Some("window_reloaded")),
            "unobserved" => {
                ConnectivityStage::new("S1", "observer", "fail", Some("window_not_found"))
            }
            other => ConnectivityStage::new(
                "S1",
                "observer",
                "fail",
                map_observer_reason(Some(other)).or(Some("observer_missing")),
            ),
        }
    } else if let Some(ev) = input.admission_evidence {
        if fallback_tcp_reason.is_some() || ev.ownership == "verified" {
            ConnectivityStage::new("S1", "observer", "ok", None)
        } else if let Some(obs_reason) = map_observer_reason(fallback_detail)
            .or_else(|| map_observer_reason(input.route_reason_code))
        {
            ConnectivityStage::new("S1", "observer", "fail", Some(obs_reason))
        } else if fallback_code == Some(codes::OC_BINDING_KEY_UNAVAILABLE) {
            ConnectivityStage::new("S1", "observer", "ok", None)
        } else {
            ConnectivityStage::new("S1", "observer", "fail", Some("window_not_found"))
        }
    } else {
        ConnectivityStage::new("S1", "observer", "ok", None)
    };

    // S2：启动形态。
    let s2 = if s1.status == "fail" {
        ConnectivityStage::new("S2", "launch_form", "skipped", None)
    } else if let Some(ev) = input.admission_evidence {
        if ev.launch_form.is_some() {
            let (status, reason) = map_launch_form(ev.launch_form.as_deref());
            ConnectivityStage::new("S2", "launch_form", status, reason)
        } else if fallback_tcp_reason.is_some() {
            // 已进入 S3 TCP 校验失败，说明启动形态前置已通过（不凭空猜测 managed/explicit）。
            ConnectivityStage::new("S2", "launch_form", "ok", None)
        } else if let Some(detail) = fallback_detail {
            let lower = detail.to_ascii_lowercase();
            if lower.contains("standalone") {
                ConnectivityStage::new("S2", "launch_form", "fail", Some("standalone_unsupported"))
            } else if lower.contains("ambiguous") {
                ConnectivityStage::new("S2", "launch_form", "fail", Some("launch_form_ambiguous"))
            } else {
                ConnectivityStage::new("S2", "launch_form", "fail", Some("argv_unreadable"))
            }
        } else {
            ConnectivityStage::new("S2", "launch_form", "fail", Some("argv_unreadable"))
        }
    } else if input.macos_h02_evidence.is_none() {
        ConnectivityStage::new("S2", "launch_form", "skipped", None)
    } else if view.binding_required && !view.desktop_bound {
        ConnectivityStage::new("S2", "launch_form", "fail", Some("argv_unreadable"))
    } else if view.desktop_bound {
        ConnectivityStage::new("S2", "launch_form", "ok", Some("explicit"))
    } else {
        ConnectivityStage::new("S2", "launch_form", "ok", Some("managed"))
    };

    let peer_ok_reason = if input.proxy_exempted {
        "peer_matched_with_proxy_exempt"
    } else {
        "peer_matched"
    };

    // S3：回环 TCP 对端归属。
    let s3 = if s1.status == "fail" || s2.status == "fail" {
        ConnectivityStage::new("S3", "tcp_peer", "skipped", None)
    } else if let Some(reason) = fallback_tcp_reason {
        ConnectivityStage::new("S3", "tcp_peer", "fail", Some(reason))
    } else if fallback_code == Some(codes::OC_BINDING_KEY_UNAVAILABLE) {
        ConnectivityStage::new("S3", "tcp_peer", "ok", Some(peer_ok_reason))
    } else if fallback_code == Some(codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED) {
        let lower = fallback_detail.unwrap_or_default().to_ascii_lowercase();
        let reason = if lower.contains("generation") {
            "generation_drifted"
        } else if lower.contains("multi") {
            "multi_opencode_peers"
        } else {
            "no_opencode_peer"
        };
        ConnectivityStage::new("S3", "tcp_peer", "fail", Some(reason))
    } else if let Some(ev) = input.admission_evidence {
        if ev.ownership == "verified" {
            ConnectivityStage::new("S3", "tcp_peer", "ok", Some(peer_ok_reason))
        } else {
            let reason = map_tcp_peer_reason(ev.bridge_reason.as_deref())
                .or_else(|| map_tcp_peer_reason(input.route_reason_code))
                .unwrap_or("no_opencode_peer");
            ConnectivityStage::new("S3", "tcp_peer", "fail", Some(reason))
        }
    } else {
        ConnectivityStage::new("S3", "tcp_peer", "ok", Some(peer_ok_reason))
    };

    // S4：服务发现。拿到 200 OK 视图说明服务存活并响应。
    let s4 = if view.service_id.is_none()
        && view.service_url.is_none()
        && view.messages_unavailable.is_some()
    {
        ConnectivityStage::new("S4", "service_discovery", "fail", Some("service_dead"))
    } else {
        ConnectivityStage::new("S4", "service_discovery", "ok", None)
    };

    // S5：服务桥（Windows/macOS 物理链路均如实反映，前置未跑完则为 skipped；
    // C3 降级未执行桥确认，不把 fallback 写入的 S3/S6 诊断文本喂给 S5 分类）。
    let s5 = if let Some(ev) = input.admission_evidence {
        let bridge_reason = if input.fallback_failure.is_some() {
            None
        } else {
            ev.bridge_reason.as_deref()
        };
        let (status, reason) = map_bridge_reason(&ev.bridge, bridge_reason);
        ConnectivityStage::new("S5", "service_bridge", status, reason)
    } else if let Some(h02) = input.macos_h02_evidence {
        let (status, reason) = map_bridge_reason(&h02.bridge_state, h02.reason_code.as_deref());
        ConnectivityStage::new("S5", "service_bridge", status, reason)
    } else {
        ConnectivityStage::new("S5", "service_bridge", "skipped", None)
    };

    // S6：绑定密钥与 OpenAPI 契约。
    let key_unavailable = input.route_reason_code == Some(codes::OC_BINDING_KEY_UNAVAILABLE)
        || fallback_code == Some(codes::OC_BINDING_KEY_UNAVAILABLE)
        || view
            .capabilities
            .values()
            .any(|cap| cap.reason_code.as_deref() == Some(codes::OC_BINDING_KEY_UNAVAILABLE));
    let identity_revoked = input.route_reason_code == Some("identity_revoked")
        || view
            .capabilities
            .values()
            .any(|cap| cap.reason_code.as_deref() == Some("identity_revoked"));
    let contract_missing = input.route_reason_code == Some(codes::OC_CONTRACT_MISSING)
        || view
            .capabilities
            .get(&NativeOperationId::Send)
            .is_some_and(|cap| cap.reason_code.as_deref() == Some(codes::OC_CONTRACT_MISSING));

    let s6 = if key_unavailable {
        ConnectivityStage::new(
            "S6",
            "key_and_contract",
            "fail",
            Some(codes::OC_BINDING_KEY_UNAVAILABLE),
        )
    } else if identity_revoked {
        ConnectivityStage::new("S6", "key_and_contract", "fail", Some("identity_revoked"))
    } else if input.contract_fetch_failed
        || input
            .admission_evidence
            .is_some_and(|ev| ev.contract_sha256.is_empty())
    {
        ConnectivityStage::new(
            "S6",
            "key_and_contract",
            "fail",
            Some("contract_fetch_failed"),
        )
    } else if contract_missing {
        ConnectivityStage::new(
            "S6",
            "key_and_contract",
            "fail",
            Some(codes::OC_CONTRACT_MISSING),
        )
    } else if input.admission_evidence.is_none() && input.macos_h02_evidence.is_none() {
        ConnectivityStage::new("S6", "key_and_contract", "skipped", None)
    } else {
        ConnectivityStage::new("S6", "key_and_contract", "ok", Some("ready"))
    };

    // S7：远端视图投影（不对 Windows 施加不存在的 SSE 强制要求）。
    let s7 = if view.messages_unavailable.is_some() {
        ConnectivityStage::new("S7", "remote_view_sse", "fail", Some("view_rejected"))
    } else if !view.complete || view.partial_reason.is_some() {
        ConnectivityStage::new("S7", "remote_view_sse", "ok", Some("messages_partial"))
    } else {
        ConnectivityStage::new("S7", "remote_view_sse", "ok", Some("view_synced"))
    };

    // S8：最近一次写动作管道状态。
    let s8 = input.last_s8.unwrap_or_else(ConnectivityStage::s8_idle);

    vec![s1, s2, s3, s4, s5, s6, s7, s8]
}

/// 生成 8 阶段框架（指定失败阶段索引 `0..=6`，上游标记 `ok`/`skipped`，下游 `skipped`）。
fn build_failed_chain(
    failed_idx: usize,
    reason_code: &'static str,
    assume_upstream_ok: bool,
    s8: ConnectivityStage,
) -> Vec<ConnectivityStage> {
    const DEFS: [(&str, &str); 7] = [
        ("S1", "observer"),
        ("S2", "launch_form"),
        ("S3", "tcp_peer"),
        ("S4", "service_discovery"),
        ("S5", "service_bridge"),
        ("S6", "key_and_contract"),
        ("S7", "remote_view_sse"),
    ];
    let mut stages = Vec::with_capacity(8);
    for (idx, (id, key)) in DEFS.iter().enumerate() {
        let stage = if idx < failed_idx {
            ConnectivityStage::new(
                id,
                key,
                if assume_upstream_ok { "ok" } else { "skipped" },
                None,
            )
        } else if idx == failed_idx {
            ConnectivityStage::new(id, key, "fail", Some(reason_code))
        } else {
            ConnectivityStage::new(id, key, "skipped", None)
        };
        stages.push(stage);
    }
    stages.push(s8);
    stages
}

/// 为 `/opencode/view` 的 `4xx`/`5xx` 错误构建 S1–S8 诊断（严禁泄露原始 `code`/`detail`）。
pub fn build_stages_for_error(
    code: &str,
    detail: Option<&str>,
    last_s8: Option<ConnectivityStage>,
) -> Vec<ConnectivityStage> {
    let s8 = last_s8.unwrap_or_else(ConnectivityStage::s8_idle);
    let lower = detail.unwrap_or_default().to_ascii_lowercase();

    // S3 TCP peer 拒绝特征优先精准定位。
    if let Some(reason) = map_tcp_peer_reason(detail) {
        return build_failed_chain(2, reason, true, s8);
    }

    match code {
        codes::OC_WINDOW_SELECTION_REQUIRED => {
            build_failed_chain(0, "window_selection_required", false, s8)
        }
        "OC_PLATFORM_UNVERIFIED" => build_failed_chain(0, "observer_missing", false, s8),
        codes::OC_DESKTOP_BINDING_REQUIRED => {
            let reason = if lower.contains("standalone") {
                "standalone_unsupported"
            } else if lower.contains("ambiguous") {
                "launch_form_ambiguous"
            } else {
                "argv_unreadable"
            };
            build_failed_chain(1, reason, true, s8)
        }
        codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED => {
            if lower.contains("multiple observed") || lower.contains("window_not_found") {
                build_failed_chain(0, "window_not_found", false, s8)
            } else if lower.contains("reloaded") {
                build_failed_chain(0, "window_reloaded", false, s8)
            } else if lower.contains("detached") {
                build_failed_chain(0, "window_detached", false, s8)
            } else if lower.contains("standalone") {
                build_failed_chain(1, "standalone_unsupported", true, s8)
            } else if lower.contains("ambiguous") {
                build_failed_chain(1, "launch_form_ambiguous", true, s8)
            } else if lower.contains("argv") {
                build_failed_chain(1, "argv_unreadable", true, s8)
            } else if lower.contains("generation") {
                build_failed_chain(2, "generation_drifted", true, s8)
            } else {
                build_failed_chain(2, "no_opencode_peer", true, s8)
            }
        }
        codes::OC_SERVICE_NOT_REGISTERED | codes::OC_SERVICE_REGISTRATION_INVALID => {
            build_failed_chain(3, "service_not_registered", false, s8)
        }
        codes::OC_ENDPOINT_NOT_LOOPBACK | codes::OC_ENDPOINT_INVALID => {
            build_failed_chain(3, "endpoint_not_loopback", false, s8)
        }
        codes::OC_VERSION_MISMATCH
        | codes::OC_GENERATION_MISMATCH
        | codes::OC_RUNTIME_UNVERIFIED
        | codes::OC_SESSION_MISMATCH
        | codes::OC_DIRECTORY_MISMATCH
        | codes::OC_DIRECTORY_UNRESOLVED => {
            if lower.contains("tui") || lower.contains("window") {
                build_failed_chain(0, "window_generation_mismatch", false, s8)
            } else {
                build_failed_chain(3, "info_mismatch", false, s8)
            }
        }
        codes::OC_TRANSPORT_FAILED | codes::OC_TRANSPORT_TIMEOUT | codes::OC_HTTP_STATUS => {
            build_failed_chain(3, "service_dead", false, s8)
        }
        "OC_LISTENER_NOT_READY" => build_stages_for_action_ok(ConnectivityStage::new(
            "S8",
            "action_pipeline",
            "fail",
            Some("consumer_not_ready"),
        )),
        "bridge_v1_upgrade_required" => {
            build_failed_chain(4, "bridge_v1_upgrade_required", true, s8)
        }
        "bridge_incarnation_retired" => {
            build_failed_chain(4, "bridge_incarnation_retired", true, s8)
        }
        "bridge_session_rejected" => build_failed_chain(4, "bridge_session_rejected", true, s8),
        "bridge_disconnected" => build_failed_chain(4, "bridge_disconnected", true, s8),
        codes::OC_BINDING_KEY_UNAVAILABLE => {
            let mut stages = build_failed_chain(5, codes::OC_BINDING_KEY_UNAVAILABLE, true, s8);
            // S6 错误时若未验证桥，保持 S5 为 skipped 而非误报 ok。
            stages[4] = ConnectivityStage::new("S5", "service_bridge", "skipped", None);
            stages
        }
        codes::OC_CONTRACT_MISSING | codes::OC_CONTRACT_ID_UNSUPPORTED => {
            let mut stages = build_failed_chain(5, codes::OC_CONTRACT_MISSING, true, s8);
            stages[4] = ConnectivityStage::new("S5", "service_bridge", "skipped", None);
            stages
        }
        codes::OC_UNAUTHORIZED | "identity_revoked" => {
            let mut stages = build_failed_chain(5, "identity_revoked", true, s8);
            stages[4] = ConnectivityStage::new("S5", "service_bridge", "skipped", None);
            stages
        }
        _ => build_failed_chain(6, "view_rejected", false, s8),
    }
}

/// 为 `/opencode/actions` 成功响应构建日志用 S1–S8（未在写请求重测的前置保持 `skipped`）。
pub fn build_stages_for_action_ok(s8: ConnectivityStage) -> Vec<ConnectivityStage> {
    vec![
        ConnectivityStage::new("S1", "observer", "skipped", None),
        ConnectivityStage::new("S2", "launch_form", "skipped", None),
        ConnectivityStage::new("S3", "tcp_peer", "skipped", None),
        ConnectivityStage::new("S4", "service_discovery", "skipped", None),
        ConnectivityStage::new("S5", "service_bridge", "skipped", None),
        ConnectivityStage::new("S6", "key_and_contract", "skipped", None),
        ConnectivityStage::new("S7", "remote_view_sse", "skipped", None),
        s8,
    ]
}

/// 为 `/opencode/actions` 的 `4xx`/`5xx` 错误构建 S1–S8（明确的前置错误同步标出对应阶段）。
pub fn build_stages_for_action_error(
    code: &str,
    detail: Option<&str>,
    s8: ConnectivityStage,
) -> Vec<ConnectivityStage> {
    let mut stages = build_stages_for_action_ok(s8);
    match code {
        codes::OC_BINDING_KEY_UNAVAILABLE => {
            stages[5] = ConnectivityStage::new(
                "S6",
                "key_and_contract",
                "fail",
                Some(codes::OC_BINDING_KEY_UNAVAILABLE),
            );
        }
        codes::OC_CONTRACT_MISSING | codes::OC_CONTRACT_ID_UNSUPPORTED => {
            stages[5] = ConnectivityStage::new(
                "S6",
                "key_and_contract",
                "fail",
                Some(codes::OC_CONTRACT_MISSING),
            );
        }
        codes::OC_UNAUTHORIZED | "identity_revoked" => {
            stages[5] =
                ConnectivityStage::new("S6", "key_and_contract", "fail", Some("identity_revoked"));
        }
        codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED => {
            if let Some(reason) = map_tcp_peer_reason(detail) {
                stages[2] = ConnectivityStage::new("S3", "tcp_peer", "fail", Some(reason));
            }
        }
        _ => {}
    }
    stages
}

/// 格式化受控日志摘要：`S1:ok(none),S2:ok(managed),...`。
pub fn format_connectivity_summary(stages: &[ConnectivityStage]) -> String {
    stages
        .iter()
        .map(|s| format!("{}:{}({})", s.id, s.status, s.reason_code.unwrap_or("none")))
        .collect::<Vec<_>>()
        .join(",")
}

fn sanitize_op(op: &str) -> &'static str {
    match op {
        "view" => "view",
        "action" => "action",
        _ => "unknown",
    }
}

fn sanitize_track(track: &str) -> &'static str {
    match track {
        "physical_v2" => "physical_v2",
        "h02_legacy" => "h02_legacy",
        "windowed" => "windowed",
        "classic" => "classic",
        _ => "unknown",
    }
}

#[cfg(all(test, target_os = "macos"))]
tokio::task_local! {
    pub(super) static ACTION_LOGS: std::cell::RefCell<Vec<(String, String)>>;
}

/// 输出桌面端 `[opencode_connectivity]` 结构化脱敏日志（存在 `fail` 用 `warn!`，全绿用 `debug!`）。
pub fn log_connectivity_stages(op: &str, track: &str, stages: &[ConnectivityStage]) {
    let op = sanitize_op(op);
    let track = sanitize_track(track);
    let failed = stages
        .iter()
        .find(|s| s.status == "fail")
        .map_or("none", |s| s.id);
    let summary = format_connectivity_summary(stages);
    #[cfg(all(test, target_os = "macos"))]
    if op == "action" {
        let _ = ACTION_LOGS.try_with(|events| {
            events
                .borrow_mut()
                .push((track.to_owned(), summary.clone()))
        });
    }
    if failed != "none" {
        log::warn!(
            "[opencode_connectivity] op={op} track={track} failed_stage={failed} stages={summary}"
        );
    } else {
        log::debug!(
            "[opencode_connectivity] op={op} track={track} failed_stage=none stages={summary}"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::opencode_native::managed_admission::AdmissionOperation;
    use crate::services::opencode_native::types::OperationAvailability;

    fn sample_view(complete: bool) -> PublicNativeView {
        PublicNativeView {
            message_ids: Default::default(),
            session_id: "ses_secret_987654".into(),
            model: None,
            service_id: Some("svc_secret_123".into()),
            service_pid: Some(42424),
            service_url: Some("http://127.0.0.1:59999".into()),
            directory: Some("/Users/alice/private-project".into()),
            binding_required: false,
            desktop_bound: false,
            binding_token: "tok_super_secret_nonce".into(),
            revision: 7,
            complete,
            partial_reason: (!complete).then(|| "budget".into()),
            capabilities: Default::default(),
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
            inbox: Vec::new(),
            runtime_state: "idle".into(),
            permission_rules: Vec::new(),
            permission_rules_known: true,
            files: Default::default(),
            tool_call_ids: Default::default(),
            capability_revision: None,
            initial_mode_only: None,
            previous_dispatch_revision: None,
            previous_dispatch_reason: None,
            object_revision: None,
            question_answers: Default::default(),
        }
    }

    fn sample_evidence(
        launch_form: Option<&str>,
        bridge: &str,
        bridge_reason: Option<&str>,
        ownership: &str,
        contract_sha256: &str,
    ) -> AdmissionEvidence {
        AdmissionEvidence {
            version: 1,
            shared_session: None,
            launch_form: launch_form.map(str::to_owned),
            service_topology: "registered".into(),
            tui_sha256: None,
            service_sha256: None,
            contract_sha256: contract_sha256.into(),
            operations: vec![AdmissionOperation {
                operation: "send".into(),
                contract_supported: true,
                admission_recorded: false,
                allowed: ownership == "verified" && bridge == "confirmed",
            }],
            bridge: bridge.into(),
            bridge_reason: bridge_reason.map(str::to_owned),
            ownership: ownership.into(),
            generation_ready: true,
        }
    }

    fn assert_no_sensitive_data(rendered: &str) {
        for forbidden in [
            "ses_secret_987654",
            "svc_secret_123",
            "42424",
            "59999",
            "/Users/alice/private-project",
            "tok_super_secret_nonce",
            "hunter2",
            "nonce_xyz",
            "private prompt text",
        ] {
            assert!(
                !rendered.contains(forbidden),
                "leaked sensitive token `{forbidden}` in: {rendered}"
            );
        }
    }

    #[test]
    fn r3_diagnostics_fix1_missing_contract_does_not_imply_explicit_or_ready() {
        let mut view = sample_view(true);
        view.desktop_bound = true;
        let stages = build_stages_from_view(&ConnectivityViewInput {
            contract_fetch_failed: false,
            view: &view,
            route_reason_code: Some(codes::OC_CONTRACT_MISSING),
            admission_evidence: None,
            macos_h02_evidence: None,
            proxy_exempted: false,
            fallback_failure: None,
            last_s8: None,
        });
        assert_eq!(stages[1].status, "skipped");
        assert_eq!(stages[5].status, "fail");
        assert_eq!(stages[6].status, "ok");
    }

    #[test]
    fn r3_diagnostics_fix2_settled_effects() {
        for reason in [
            "local_outbox_applied",
            "agent_switched",
            "agent_configured",
            "interrupted",
        ] {
            let action = ActionView {
                action_id: "a".into(),
                state: ActionState::Settled,
                reason_code: Some(reason.into()),
                native_id: None,
                runtime_dead: None,
            };
            let stage = map_action_outcome_to_s8(Ok(&action));
            assert_eq!((stage.status, stage.reason_code), ("ok", Some(reason)));
        }
    }

    #[test]
    fn r3_diagnostics_fix2_archived_unknown_is_not_pending_verification() {
        let action = ActionView {
            action_id: "a".into(),
            state: ActionState::UnknownConfirmed,
            reason_code: None,
            native_id: None,
            runtime_dead: None,
        };
        let stage = map_action_outcome_to_s8(Ok(&action));
        assert_eq!(
            (stage.status, stage.reason_code),
            ("closed", Some("unknown_archived"))
        );
    }

    #[test]
    fn r3_diagnostics_fix1_action_results_are_distinct() {
        let stage = |state| {
            map_action_outcome_to_s8(Ok(&ActionView {
                action_id: "act-test".into(),
                state,
                reason_code: None,
                native_id: None,
                runtime_dead: None,
            }))
        };
        assert_ne!(stage(ActionState::Settled).status, "ok");
        assert_ne!(
            stage(ActionState::Acknowledged),
            stage(ActionState::Dispatching)
        );
    }

    #[test]
    fn r3_diagnostics_missing_consumer_does_not_claim_the_bridge_stopped() {
        let err = NativeError::new("OC_LISTENER_NOT_READY", "private prompt text");
        let s8 = map_action_outcome_to_s8(Err(&err));
        let stages = build_stages_for_action_error(&err.code, Some(&err.message), s8);
        assert_eq!(stages[4].status, "skipped");
        assert_eq!(stages[7].reason_code, Some("consumer_not_ready"));
        assert_no_sensitive_data(&format_connectivity_summary(&stages));
    }

    #[test]
    fn r3_diagnostics_argv_does_not_prove_observer() {
        let view = sample_view(true);
        let evidence = sample_evidence(Some("managed"), "absent", None, "unverified", "");
        let stages = build_stages_from_view(&ConnectivityViewInput {
            contract_fetch_failed: false,
            view: &view,
            route_reason_code: None,
            admission_evidence: Some(&evidence),
            macos_h02_evidence: None,
            proxy_exempted: false,
            fallback_failure: None,
            last_s8: None,
        });
        assert_eq!(stages[0].status, "fail");
        assert_eq!(stages[4].reason_code, Some("bridge_not_started"));
        assert_eq!(stages[7], ConnectivityStage::s8_idle());
        assert_eq!(
            map_bridge_reason("failed", Some("bridge_peer_absent")),
            ("fail", Some("bridge_peer_absent"))
        );
        assert_eq!(
            map_bridge_reason("failed", Some("bridge_v1_upgrade_required")),
            ("fail", Some("bridge_v1_upgrade_required"))
        );
    }

    #[test]
    fn writable_view_with_and_without_proxy_exempt_is_all_green() {
        let view = sample_view(true);
        let evidence = sample_evidence(Some("managed"), "confirmed", None, "verified", "abc123");

        let direct = build_stages_from_view(&ConnectivityViewInput {
            contract_fetch_failed: false,
            view: &view,
            route_reason_code: None,
            admission_evidence: Some(&evidence),
            macos_h02_evidence: None,
            proxy_exempted: false,
            fallback_failure: None,
            last_s8: None,
        });
        assert_eq!(direct.len(), 8);
        assert_eq!(
            direct[0],
            ConnectivityStage::new("S1", "observer", "ok", None)
        );
        assert_eq!(
            direct[1],
            ConnectivityStage::new("S2", "launch_form", "ok", Some("managed"))
        );
        assert_eq!(
            direct[2],
            ConnectivityStage::new("S3", "tcp_peer", "ok", Some("peer_matched"))
        );
        assert_eq!(
            direct[3],
            ConnectivityStage::new("S4", "service_discovery", "ok", None)
        );
        assert_eq!(
            direct[4],
            ConnectivityStage::new("S5", "service_bridge", "ok", Some("bridge_confirmed"))
        );
        assert_eq!(
            direct[5],
            ConnectivityStage::new("S6", "key_and_contract", "ok", Some("ready"))
        );
        assert_eq!(
            direct[6],
            ConnectivityStage::new("S7", "remote_view_sse", "ok", Some("view_synced"))
        );
        assert_eq!(direct[7], ConnectivityStage::s8_idle());

        let proxied = build_stages_from_view(&ConnectivityViewInput {
            contract_fetch_failed: false,
            view: &view,
            route_reason_code: None,
            admission_evidence: Some(&evidence),
            macos_h02_evidence: None,
            proxy_exempted: true,
            fallback_failure: None,
            last_s8: None,
        });
        assert_eq!(
            proxied[2],
            ConnectivityStage::new(
                "S3",
                "tcp_peer",
                "ok",
                Some("peer_matched_with_proxy_exempt")
            )
        );

        let json = serde_json::to_string(&proxied).unwrap();
        assert_no_sensitive_data(&json);
        let summary = format_connectivity_summary(&proxied);
        assert_no_sensitive_data(&summary);
        assert!(summary.contains("S3:ok(peer_matched_with_proxy_exempt)"));
    }

    #[test]
    fn readonly_degradation_reports_s3_proxy_fail_while_s4_and_s7_stay_ok() {
        let view = sample_view(true);
        let evidence = sample_evidence(
            Some("managed"),
            "unknown",
            Some("tcp_peer_rejected:proxy_forwards_to_opencode"),
            "unverified",
            "abc123",
        );
        let stages = build_stages_from_view(&ConnectivityViewInput {
            contract_fetch_failed: false,
            view: &view,
            route_reason_code: Some(codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED),
            admission_evidence: Some(&evidence),
            macos_h02_evidence: None,
            proxy_exempted: false,
            fallback_failure: Some((
                codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED,
                Some("tcp_peer_rejected:proxy_forwards_to_opencode"),
            )),
            last_s8: None,
        });
        assert_eq!(stages[0].status, "ok");
        assert_eq!(stages[1].status, "ok");
        assert_eq!(stages[2].status, "fail");
        assert_eq!(stages[2].reason_code, Some("proxy_forwards_to_opencode"));
        assert_eq!(stages[3].status, "ok");
        // 未跑桥确认时保持 skipped（Minor #4）。
        assert_eq!(stages[4].status, "skipped");
        assert_eq!(stages[5].status, "ok");
        assert_eq!(stages[6].status, "ok");
        assert_eq!(stages[6].reason_code, Some("view_synced"));
    }

    #[test]
    fn readonly_degradation_reports_s5_bridge_fail_and_partial_s7() {
        let view = sample_view(false);
        let evidence = sample_evidence(Some("managed"), "absent", None, "verified", "abc123");
        let stages = build_stages_from_view(&ConnectivityViewInput {
            contract_fetch_failed: false,
            view: &view,
            route_reason_code: None,
            admission_evidence: Some(&evidence),
            macos_h02_evidence: None,
            proxy_exempted: false,
            fallback_failure: None,
            last_s8: None,
        });
        assert_eq!(stages[2].status, "ok");
        assert_eq!(stages[3].status, "ok");
        assert_eq!(stages[4].status, "fail");
        assert_eq!(stages[4].reason_code, Some("bridge_not_started"));
        assert_eq!(stages[6].status, "ok");
        assert_eq!(stages[6].reason_code, Some("messages_partial"));
    }

    #[test]
    fn readonly_degradation_reports_s6_key_unavailable_preserving_s3_proxy_exempt() {
        let mut view = sample_view(true);
        view.capabilities.insert(
            NativeOperationId::Send,
            OperationAvailability {
                allowed: false,
                evidence: "test".into(),
                reason_code: Some(codes::OC_BINDING_KEY_UNAVAILABLE.into()),
            },
        );
        let evidence = sample_evidence(Some("managed"), "unknown", None, "verified", "abc123");
        let stages = build_stages_from_view(&ConnectivityViewInput {
            contract_fetch_failed: false,
            view: &view,
            route_reason_code: Some(codes::OC_BINDING_KEY_UNAVAILABLE),
            admission_evidence: Some(&evidence),
            macos_h02_evidence: None,
            proxy_exempted: true,
            fallback_failure: Some((codes::OC_BINDING_KEY_UNAVAILABLE, None)),
            last_s8: None,
        });
        assert_eq!(
            stages[2].reason_code,
            Some("peer_matched_with_proxy_exempt")
        );
        assert_eq!(stages[4].status, "skipped");
        assert_eq!(stages[5].status, "fail");
        assert_eq!(
            stages[5].reason_code,
            Some(codes::OC_BINDING_KEY_UNAVAILABLE)
        );
    }

    #[test]
    fn bridge_reason_mapper_covers_all_controlled_tokens() {
        assert_eq!(
            map_bridge_reason("confirmed", None),
            ("ok", Some("bridge_confirmed"))
        );
        assert_eq!(
            map_bridge_reason("absent", None),
            ("fail", Some("bridge_not_started"))
        );
        assert_eq!(
            map_bridge_reason("absent", Some("bridge_incarnation_retired")),
            ("fail", Some("bridge_incarnation_retired"))
        );
        assert_eq!(
            map_bridge_reason("failed", Some("bridge_v1_upgrade_required")),
            ("fail", Some("bridge_v1_upgrade_required"))
        );
        assert_eq!(
            map_bridge_reason("failed", Some("bridge_incarnation_retired")),
            ("fail", Some("bridge_incarnation_retired"))
        );
        assert_eq!(
            map_bridge_reason("failed", Some("session_not_confirmed")),
            ("fail", Some("bridge_session_rejected"))
        );
        assert_eq!(
            map_bridge_reason(
                "failed",
                Some("password=hunter2 /Users/alice/private-project")
            ),
            ("fail", Some("bridge_disconnected"))
        );
        // S3/S6 诊断文本不得误分类到 S5 桥故障（即使包含 retired / session_rejected 关键词）。
        assert_eq!(
            map_bridge_reason("absent", Some("tcp_peer_rejected:retired_peer")),
            ("fail", Some("bridge_not_started"))
        );
        assert_eq!(
            map_bridge_reason("failed", Some("tcp_peer_rejected:session_rejected_retired")),
            ("fail", Some("bridge_disconnected"))
        );
        assert_eq!(
            map_bridge_reason("absent", Some(codes::OC_BINDING_KEY_UNAVAILABLE)),
            ("fail", Some("bridge_not_started"))
        );
        assert_eq!(
            map_bridge_reason("absent", Some(codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED)),
            ("fail", Some("bridge_not_started"))
        );
        // C3 降级传入含 "retired" 的 S3 错误文本时，S5 不得误报 bridge_incarnation_retired。
        let view = sample_view(true);
        let evidence = sample_evidence(
            Some("managed"),
            "absent",
            Some("retired window generation mismatch"),
            "unverified",
            "abc123",
        );
        let stages = build_stages_from_view(&ConnectivityViewInput {
            contract_fetch_failed: false,
            view: &view,
            route_reason_code: Some(codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED),
            admission_evidence: Some(&evidence),
            macos_h02_evidence: None,
            proxy_exempted: false,
            fallback_failure: Some((
                codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED,
                Some("retired window generation mismatch"),
            )),
            last_s8: None,
        });
        assert_eq!(stages[4].status, "fail");
        assert_eq!(stages[4].reason_code, Some("bridge_not_started"));
    }

    #[test]
    fn error_stages_redact_arbitrary_details_and_mark_downstream_skipped() {
        let stages = build_stages_for_error(
            codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED,
            Some("tcp_peer_rejected:multi_opencode_peers"),
            None,
        );
        assert_eq!(stages[0].status, "ok");
        assert_eq!(stages[1].status, "ok");
        assert_eq!(stages[2].status, "fail");
        assert_eq!(stages[2].reason_code, Some("multi_opencode_peers"));
        assert!(stages[3..7].iter().all(|s| s.status == "skipped"));
        assert_eq!(stages[7], ConnectivityStage::s8_idle());

        let leak_probe = build_stages_for_error(
            "secret_code_hunter2",
            Some("password=hunter2 nonce_xyz /Users/alice/private-project 42424 ses_secret_987654 private prompt text"),
            None,
        );
        assert_eq!(leak_probe[6].status, "fail");
        assert_eq!(leak_probe[6].reason_code, Some("view_rejected"));
        let json = serde_json::to_string(&leak_probe).unwrap();
        assert_no_sensitive_data(&json);
        let summary = format_connectivity_summary(&leak_probe);
        assert_no_sensitive_data(&summary);
    }

    #[test]
    fn r3_s8_reservation_is_not_a_rejection() {
        let view = ActionView {
            action_id: "act_pending".into(),
            state: ActionState::NotSent,
            reason_code: None,
            native_id: None,
            runtime_dead: None,
        };
        let stage = map_action_outcome_to_s8(Ok(&view));
        assert_eq!(stage.status, "pending");
        assert_ne!(stage.reason_code, Some("preflight_blocked"));
    }

    #[test]
    fn s8_not_sent_requires_explicit_d24_reason() {
        for (reason, expected) in [
            ("d24_blocked", "d24_blocked"),
            (codes::OC_GATE_SEMANTICS_UNPROVEN, "preflight_blocked"),
        ] {
            let view = ActionView {
                action_id: "act_s8".into(),
                state: ActionState::NotSent,
                reason_code: Some(reason.into()),
                native_id: None,
                runtime_dead: None,
            };
            assert_eq!(
                map_action_outcome_to_s8(Ok(&view)).reason_code,
                Some(expected)
            );
        }
    }

    #[test]
    fn action_outcome_mapper_covers_all_s8_transitions() {
        let err_d24 = NativeError::d24_blocked();
        let generic = crate::services::opencode_native::attribution_evidence::unproven_error();
        assert_eq!(err_d24, generic);
        assert_eq!(format!("{err_d24:?}"), format!("{generic:?}"));
        assert_eq!(
            serde_json::to_value(&err_d24).unwrap(),
            serde_json::json!({"code":generic.code,"message":generic.message})
        );
        assert_eq!(
            map_action_outcome_to_s8(Err(&err_d24.clone())).reason_code,
            Some("d24_blocked")
        );
        assert_eq!(
            map_action_outcome_to_s8(Err(&generic)).reason_code,
            Some("preflight_blocked")
        );
        let misleading = NativeError::new(codes::OC_GATE_SEMANTICS_UNPROVEN, "d24 same_conn");
        assert_eq!(
            map_action_outcome_to_s8(Err(&misleading)),
            ConnectivityStage::new("S8", "action_pipeline", "fail", Some("preflight_blocked"))
        );
        let err_own = NativeError::new(codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED, "unverified");
        assert_eq!(
            map_action_outcome_to_s8(Err(&err_own)),
            ConnectivityStage::new("S8", "action_pipeline", "fail", Some("preflight_blocked"))
        );
        let err_key = NativeError::new(codes::OC_BINDING_KEY_UNAVAILABLE, "key missing");
        assert_eq!(
            map_action_outcome_to_s8(Err(&err_key)),
            ConnectivityStage::new("S8", "action_pipeline", "fail", Some("preflight_blocked"))
        );
        let err_same_conn = NativeError::new(
            codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED,
            "same_conn acceptor drift detected",
        );
        assert_eq!(
            map_action_outcome_to_s8(Err(&err_same_conn)),
            ConnectivityStage::new(
                "S8",
                "action_pipeline",
                "fail",
                Some("same_conn_verify_failed")
            )
        );
        let err_conflict = NativeError::new("OC_ACTION_CONFLICT", "conflict");
        assert_eq!(
            map_action_outcome_to_s8(Err(&err_conflict)),
            ConnectivityStage::new("S8", "action_pipeline", "fail", Some("claim_conflict"))
        );

        let view_for = |state: ActionState| ActionView {
            action_id: "act_1".into(),
            state,
            reason_code: None,
            native_id: None,
            runtime_dead: None,
        };
        assert_eq!(
            map_action_outcome_to_s8(Ok(&view_for(ActionState::Queued))),
            ConnectivityStage::new("S8", "action_pipeline", "pending", Some("queued_busy"))
        );
        assert_eq!(
            map_action_outcome_to_s8(Ok(&view_for(ActionState::Unconfirmed))),
            ConnectivityStage::new(
                "S8",
                "action_pipeline",
                "fail",
                Some("upstream_sent_unconfirmed")
            )
        );
        assert_eq!(
            map_action_outcome_to_s8(Ok(&view_for(ActionState::Confirmed))),
            ConnectivityStage::new("S8", "action_pipeline", "ok", Some("confirmed"))
        );
        assert_eq!(
            map_action_outcome_to_s8(Ok(&view_for(ActionState::Settled))),
            ConnectivityStage::new("S8", "action_pipeline", "closed", Some("settled"))
        );
    }

    #[test]
    fn tcp_peer_mapper_handles_prefix_and_rejects_unknown_text() {
        assert_eq!(
            map_tcp_peer_reason(Some("tcp_peer_rejected:proxy_forwards_to_opencode")),
            Some("proxy_forwards_to_opencode")
        );
        assert_eq!(
            map_tcp_peer_reason(Some("tcp_peer_rejected:window_generation_mismatch")),
            Some("generation_drifted")
        );
        assert_eq!(
            map_tcp_peer_reason(Some("shared_fd_ambiguity")),
            Some("unresolved_loopback_peer")
        );
        assert_eq!(
            map_tcp_peer_reason(Some("tcp_peer_rejected:hunter2_secret")),
            None
        );
    }
}
