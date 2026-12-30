//! 双端（macOS / Windows）共享的托管目标准入判定核心。
//!
//! 仅维护一套实时事实门与结论构造（不复制第二份状态机、不硬编码不存在的 SSE 门禁，
//! 也不将 Windows v2.4.3 历史登记表强加给 macOS）：
//! - Windows 由 `windows_admission.rs` 委托调用 [`hub_decision_with`] 并叠加历史诊断位；
//! - macOS 通过 [`macos_hub_decision`] / [`macos_hub_decision_local`] 复用同一事实门，
//!   且 `admission_recorded` 恒为 `false`。

use super::types::NativeOperationId;

/// 同会话多窗不能据“已选中”推定上游效果只落到原窗。
pub(super) fn shared_window_scope() -> super::NativeError {
    super::NativeError::new(
        super::types::codes::OC_WINDOW_SCOPE_SHARED,
        "multiple windows may share this OpenCode session",
    )
}

/// 托管登记服务启动形态词（与 [`super::peer_target::LAUNCH_MANAGED`] 同源）。
#[cfg_attr(not(any(windows, test)), allow(dead_code))] // WP-4/WP-6 接入 macOS 托管准入
pub(crate) const LAUNCH_MANAGED: &str = super::peer_target::LAUNCH_MANAGED;
/// 显式 `--server` 启动形态词（与 [`super::peer_target::LAUNCH_EXPLICIT`] 同源）。
#[cfg_attr(not(any(windows, test)), allow(dead_code))] // WP-4/WP-6 接入 macOS 托管准入
pub(crate) const LAUNCH_EXPLICIT: &str = super::peer_target::LAUNCH_EXPLICIT;

/// 平台词（编译期事实；确保跨平台证据不会误用）。
#[cfg_attr(not(any(windows, test)), allow(dead_code))] // WP-4/WP-6 接入 macOS 托管准入
pub(crate) fn platform_word() -> &'static str {
    if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    }
}

/// 本地队列控制形态（刻意不进入 `NativeOperationId::ALL`，13 项线协议不变）。
#[cfg_attr(not(any(windows, test)), allow(dead_code))] // WP-4/WP-6 接入 macOS 托管准入
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum LocalQueueForm {
    /// 忙时插队：`Send` + `DeliveryKind::Steer`。
    Steer,
    /// 队列项优先派发（不改变上游投递形态）。
    Prioritize,
    /// 队列项重绑到用户显式确认的新目标。
    Rebind,
}

#[cfg(test)]
impl LocalQueueForm {
    /// 全部本地形态（稳定顺序；测试穷举用）。
    pub(crate) const ALL: [Self; 3] = [Self::Steer, Self::Prioritize, Self::Rebind];
}

/// 统一托管 Hub 判定的**已证事实**输入（纯值，不做任何 I/O）。
#[cfg_attr(not(any(windows, test)), allow(dead_code))] // WP-4/WP-6 接入 macOS 托管准入
pub(crate) struct ManagedHubFacts<'a> {
    /// 明确选中的窗口 pid 与创建代际（其它窗不能代签）。
    pub window_pid: u32,
    pub window_creation: u64,
    /// 选中身份在当前观察中恰好出现一次。上游效果隔离由写作用域单独验证。
    pub selected_window_unique: bool,
    /// 已证实际接收服务的 pid 与创建代际。
    pub service_pid: u32,
    pub service_creation: u64,
    /// 取证读取前后是否仍能证明「双方创建代际未变」。
    pub service_creation_matches: bool,
    /// 窗口 argv 得出的启动形态（`managed` / `explicit`）；`None` = argv 不可证。
    pub launch_form: Option<&'a str>,
    /// 服务拓扑（`registered` / `independent`）。
    pub service_topology: &'a str,
    pub tui_sha256: Option<&'a str>,
    pub service_sha256: Option<&'a str>,
    pub contract_sha256: Option<&'a str>,
    /// 本代消费者 ready；只随结论带出，不参与授权。
    pub generation_ready: bool,
}

/// 统一托管 Hub 判定结论。
#[cfg_attr(not(any(windows, test)), allow(dead_code))] // WP-4/WP-6 接入 macOS 托管准入
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ManagedHubDecision {
    /// 实时受控目标与操作位：平台匹配 + `managed` + `registered` + 唯一选窗 +
    /// 双方创建代际匹配 + 完整双构建与契约摘要 + 支持的托管写操作/本地形态。
    pub admitted: bool,
    /// 历史诊断位：历史构建证据表是否登记过该组合（macOS 恒为 `false`）。
    pub admission_recorded: bool,
    pub selected_window_unique: bool,
    pub service_creation_matches: bool,
    pub launch_form: Option<String>,
    pub service_topology: String,
    pub tui_sha256: Option<String>,
    pub service_sha256: Option<String>,
    pub contract_sha256: Option<String>,
    /// 只读事实：本代 outbox 消费者是否 ready（不参与 `admitted`）。
    pub generation_ready: bool,
}

/// 摘要必须是完整的 64 位小写 hex SHA-256。
#[cfg_attr(not(any(windows, test)), allow(dead_code))] // WP-4/WP-6 接入 macOS 托管准入
pub(crate) fn complete_digest(s: Option<&str>) -> bool {
    s.is_some_and(|s| {
        s.len() == 64
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// 实时受控托管目标检查（双端唯一实现，不强加 SSE 门禁）。
#[cfg_attr(not(any(windows, test)), allow(dead_code))] // WP-4/WP-6 接入 macOS 托管准入
pub(crate) fn tracked_managed_target(facts: &ManagedHubFacts<'_>, expected_platform: &str) -> bool {
    platform_word() == expected_platform
        && facts.launch_form == Some(LAUNCH_MANAGED)
        && facts.service_topology == "registered"
        && facts.selected_window_unique
        && facts.window_pid != 0
        && facts.window_creation != 0
        && facts.service_pid != 0
        && facts.service_creation != 0
        && facts.service_creation_matches
        && complete_digest(facts.tui_sha256)
        && complete_digest(facts.service_sha256)
        && complete_digest(facts.contract_sha256)
}

/// 托管 A 主表支持的 9 个写操作；读操作与未识别操作一律不从写准入放行。
#[cfg_attr(not(any(windows, test)), allow(dead_code))] // WP-4/WP-6 接入 macOS 托管准入
pub(crate) fn is_managed_write_operation(operation: NativeOperationId) -> bool {
    matches!(
        operation,
        NativeOperationId::Send
            | NativeOperationId::PermissionOnce
            | NativeOperationId::PermissionReject
            | NativeOperationId::PermissionAlways
            | NativeOperationId::AnswerGroup
            | NativeOperationId::StopSession
            | NativeOperationId::SetAgent
            | NativeOperationId::Retract
            | NativeOperationId::PromoteInbox
    )
}

/// 托管 A 本地队列形态检查（独立于 `NativeOperationId::ALL`）。
#[cfg_attr(not(any(windows, test)), allow(dead_code))] // WP-4/WP-6 接入 macOS 托管准入
pub(crate) fn is_supported_local_queue_form(form: LocalQueueForm) -> bool {
    matches!(
        form,
        LocalQueueForm::Steer | LocalQueueForm::Prioritize | LocalQueueForm::Rebind
    )
}

/// 双端共用的唯一事实门与结论构造。
#[cfg_attr(not(any(windows, test)), allow(dead_code))] // WP-4/WP-6 接入 macOS 托管准入
pub(crate) fn hub_decision_with(
    facts: &ManagedHubFacts<'_>,
    expected_platform: &str,
    live_operation_supported: bool,
    evaluate_recorded: impl FnOnce(&str, &str, &str, &str, &str) -> bool,
) -> ManagedHubDecision {
    let launch_form = facts.launch_form.map(str::to_owned);
    let service_topology = facts.service_topology.to_owned();
    let tui_sha256 = facts.tui_sha256.map(str::to_owned);
    let service_sha256 = facts.service_sha256.map(str::to_owned);
    let contract_sha256 = facts.contract_sha256.map(str::to_owned);
    let tracked = tracked_managed_target(facts, expected_platform);
    let admission_recorded = tracked
        && match (
            facts.launch_form,
            facts.tui_sha256,
            facts.service_sha256,
            facts.contract_sha256,
        ) {
            (Some(launch_form), Some(tui_sha256), Some(service_sha256), Some(contract_sha256)) => {
                evaluate_recorded(
                    launch_form,
                    facts.service_topology,
                    tui_sha256,
                    service_sha256,
                    contract_sha256,
                )
            }
            _ => false,
        };
    let admitted = tracked && live_operation_supported;
    ManagedHubDecision {
        admitted,
        admission_recorded,
        selected_window_unique: facts.selected_window_unique,
        service_creation_matches: facts.service_creation_matches,
        launch_form,
        service_topology,
        tui_sha256,
        service_sha256,
        contract_sha256,
        generation_ready: facts.generation_ready,
    }
}

/// macOS 托管目标实时准入判定（不借用或伪造 Windows v2.4.3 历史登记表，`admission_recorded` 恒 `false`）。
#[cfg_attr(not(test), allow(dead_code))] // WP-4/WP-6 接入 macOS 托管准入
pub(crate) fn macos_hub_decision(
    facts: &ManagedHubFacts<'_>,
    operation: NativeOperationId,
) -> ManagedHubDecision {
    hub_decision_with(
        facts,
        "macos",
        is_managed_write_operation(operation),
        |_, _, _, _, _| false,
    )
}

/// macOS 托管目标本地队列形态实时判定（`admission_recorded` 恒 `false`）。
#[cfg_attr(not(test), allow(dead_code))] // WP-4/WP-6 接入 macOS 托管准入
pub(crate) fn macos_hub_decision_local(
    facts: &ManagedHubFacts<'_>,
    form: LocalQueueForm,
) -> ManagedHubDecision {
    hub_decision_with(
        facts,
        "macos",
        is_supported_local_queue_form(form),
        |_, _, _, _, _| false,
    )
}

/// `/view` 的只读取证摘要（序列化 JSON 字段与原 `WindowsAdmissionEvidence` 逐字全等）。
/// **不是写授权**：不含地址、路径、PID、口令或令牌。
#[cfg_attr(not(any(windows, test)), allow(dead_code))] // WP-6 接入 macOS 统一诊断摘要
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AdmissionEvidence {
    /// 已核实同一上游会话，供界面提示影响范围，不用于授权。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shared_session: Option<bool>,
    /// 摘要结构版本（读取方可据此忽略未知字段，不表示能力承诺）。
    pub version: u8,
    /// 启动形态词：`managed` / `explicit`；argv 不可证 = null。
    pub launch_form: Option<String>,
    /// 服务拓扑词：`registered` / `independent`。
    pub service_topology: String,
    /// TUI 构建完整 SHA-256（小写 hex）；取不到 = null。
    pub tui_sha256: Option<String>,
    /// 实际接收服务构建完整 SHA-256；取不到 = null。
    pub service_sha256: Option<String>,
    /// 规范化 OpenAPI 文档的 SHA-256；摘要产生前必须已读取契约。
    pub contract_sha256: String,
    /// 逐操作事实（契约声明与准入登记），**不是**实际业务写授权。
    pub operations: Vec<AdmissionOperation>,
    /// 桥归属只读预检：`confirmed` / `absent` / `failed`。
    pub bridge: String,
    /// 桥归属预检失败原因码（仅 `bridge == "failed"` 时出现）。只描述失败类别，
    /// 不含路径、PID、令牌或会话内容；成功/缺席时不序列化。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bridge_reason: Option<String>,
    /// 连接归属只读预检：`verified` / `unverified`（只描述连接与代际互证，
    /// 不表示写准入已成立）。
    pub ownership: String,
    /// 摘要生成时本代 outbox 消费者是否 ready；只是消费者状态，不能授权。
    pub generation_ready: bool,
}

/// 单个操作的只读事实（序列化 JSON 字段与原 `WindowsAdmissionOperation` 逐字全等）。
#[cfg_attr(not(any(windows, test)), allow(dead_code))] // WP-6 接入 macOS 统一诊断摘要
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AdmissionOperation {
    /// 稳定操作词（与 `NativeOperationId::as_str` 同源）。
    pub operation: String,
    /// 规范化契约是否声明本端实际消费的路径/形状。
    pub contract_supported: bool,
    /// 该构建组合 + 形态 + 拓扑 + 操作是否已登记产品级证据（读操作与 macOS 恒 false）。
    pub admission_recorded: bool,
    /// 视图能力是否放行 = 契约声明 ∧（读操作或已登记）。仍不是业务写授权。
    pub allowed: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const SHA_C: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";

    fn valid_facts() -> ManagedHubFacts<'static> {
        ManagedHubFacts {
            window_pid: 100,
            window_creation: 1_000_000,
            selected_window_unique: true,
            service_pid: 200,
            service_creation: 2_000_000,
            service_creation_matches: true,
            launch_form: Some(LAUNCH_MANAGED),
            service_topology: "registered",
            tui_sha256: Some(SHA_A),
            service_sha256: Some(SHA_B),
            contract_sha256: Some(SHA_C),
            generation_ready: false,
        }
    }

    #[test]
    fn managed_admission_tracks_current_platform_and_rejects_wrong_platform() {
        let facts = valid_facts();
        let current = platform_word();
        let other = if current == "macos" {
            "windows"
        } else {
            "macos"
        };
        assert!(tracked_managed_target(&facts, current));
        assert!(!tracked_managed_target(&facts, other));
        assert!(!tracked_managed_target(&facts, "linux_unknown"));
    }

    #[test]
    fn managed_admission_macos_decisions_follow_platform_and_never_fabricate_history() {
        let facts = valid_facts();
        let expect_admitted = platform_word() == "macos";
        for op in NativeOperationId::ALL {
            let decision = macos_hub_decision(&facts, op);
            assert_eq!(
                decision.admitted,
                expect_admitted && is_managed_write_operation(op),
                "{op:?}"
            );
            assert!(!decision.admission_recorded, "{op:?}");
        }
        for form in LocalQueueForm::ALL {
            let decision = macos_hub_decision_local(&facts, form);
            assert_eq!(decision.admitted, expect_admitted, "{form:?}");
            assert!(!decision.admission_recorded, "{form:?}");
        }
    }

    #[test]
    fn managed_admission_hub_decision_with_preserves_windows_history_hook() {
        let facts = valid_facts();
        let recorded = hub_decision_with(
            &facts,
            platform_word(),
            is_managed_write_operation(NativeOperationId::Send),
            |launch, topo, tui, svc, contract| {
                launch == LAUNCH_MANAGED
                    && topo == "registered"
                    && tui == SHA_A
                    && svc == SHA_B
                    && contract == SHA_C
            },
        );
        assert!(recorded.admitted);
        assert!(recorded.admission_recorded);

        // 读操作不放行写准入；即使历史回调返回 true，非目标平台仍全拒。
        let read_op = hub_decision_with(
            &facts,
            platform_word(),
            is_managed_write_operation(NativeOperationId::ReadMessages),
            |_, _, _, _, _| true,
        );
        assert!(!read_op.admitted);
        assert!(read_op.admission_recorded);

        let wrong_platform = hub_decision_with(&facts, "other_os", true, |_, _, _, _, _| true);
        assert!(!wrong_platform.admitted);
        assert!(!wrong_platform.admission_recorded);
    }

    #[test]
    fn managed_admission_rejects_invalid_launch_topology_digests_windows_and_generations() {
        let upper = "A".repeat(64);
        let short = "a".repeat(63);
        let non_hex = format!("{}g", "a".repeat(63));
        let base = valid_facts();
        let invalid_cases = [
            ManagedHubFacts {
                launch_form: Some(LAUNCH_EXPLICIT),
                ..base
            },
            ManagedHubFacts {
                launch_form: None,
                ..base
            },
            ManagedHubFacts {
                service_topology: "independent",
                ..base
            },
            ManagedHubFacts {
                selected_window_unique: false,
                ..base
            },
            ManagedHubFacts {
                service_creation_matches: false,
                ..base
            },
            ManagedHubFacts {
                window_pid: 0,
                ..base
            },
            ManagedHubFacts {
                window_creation: 0,
                ..base
            },
            ManagedHubFacts {
                service_pid: 0,
                ..base
            },
            ManagedHubFacts {
                service_creation: 0,
                ..base
            },
            ManagedHubFacts {
                tui_sha256: None,
                ..base
            },
            ManagedHubFacts {
                service_sha256: Some(upper.as_str()),
                ..base
            },
            ManagedHubFacts {
                contract_sha256: Some(short.as_str()),
                ..base
            },
            ManagedHubFacts {
                tui_sha256: Some(non_hex.as_str()),
                ..base
            },
        ];
        for facts in invalid_cases {
            assert!(!tracked_managed_target(&facts, platform_word()));
            assert!(!macos_hub_decision(&facts, NativeOperationId::Send).admitted);
            assert!(!macos_hub_decision_local(&facts, LocalQueueForm::Steer).admitted);
        }
    }

    #[test]
    fn managed_admission_evidence_serializes_exact_camel_case_contract() {
        let evidence = AdmissionEvidence {
            version: 1,
            shared_session: None,
            launch_form: Some(LAUNCH_MANAGED.to_owned()),
            service_topology: "registered".to_owned(),
            tui_sha256: Some(SHA_A.to_owned()),
            service_sha256: Some(SHA_B.to_owned()),
            contract_sha256: SHA_C.to_owned(),
            operations: vec![AdmissionOperation {
                operation: "send".to_owned(),
                contract_supported: true,
                admission_recorded: false,
                allowed: true,
            }],
            bridge: "confirmed".to_owned(),
            bridge_reason: None,
            ownership: "verified".to_owned(),
            generation_ready: false,
        };
        let value = serde_json::to_value(&evidence).expect("serialize AdmissionEvidence");
        let obj = value.as_object().expect("json object");
        assert!(obj.get("bridgeReason").is_none());
        let expected_keys = [
            "version",
            "launchForm",
            "serviceTopology",
            "tuiSha256",
            "serviceSha256",
            "contractSha256",
            "operations",
            "bridge",
            "ownership",
            "generationReady",
        ];
        assert_eq!(obj.len(), expected_keys.len());
        for key in expected_keys {
            assert!(obj.contains_key(key), "missing key: {key}");
        }
        let op = value["operations"][0].as_object().expect("op object");
        assert_eq!(op.len(), 4);
        assert_eq!(op["operation"], "send");
        assert_eq!(op["contractSupported"], true);
        assert_eq!(op["admissionRecorded"], false);
        assert_eq!(op["allowed"], true);
    }
}
