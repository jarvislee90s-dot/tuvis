//! Windows 逐操作写准入的**构建证据登记**（与 macOS 的
//! [`super::attribution_evidence`] 同构，但**独立成表**）。
//!
//! 为什么单列而不是复用 macOS 表：两个平台的归属证明机制不同。
//! * macOS 用 echo-challenge（探针会话回声）证明「这扇窗真的连着这个服务」，
//!   `attribution_evidence` 的登记组合锚定的是那套机制适用的构建四元组；
//! * Windows 用**内核 TCP 连接反向元组 + 服务 `/api/info` + 私有命名管道对端身份**
//!   证明归属（探测报告 §2.3/§2.4），根本不走 echo-challenge。把 Windows 塞进
//!   macOS 表会让「已登记」错误地代表一套实际没跑过的机制。
//!
//! 本模块回答的唯一问题：**当前 (Windows 构建 SHA, 服务构建 SHA, 启动形态) 组合
//! 是否已完成产品级归属取证？** 答案决定逐操作写准入能否从「机制可用」升级为
//! 「已证可用」。它**不是**平台门，也不替代运行时的窗口代际 / 桥确认 / 同连接终验：
//! 登记只说明「这套机制在该构建上被验证过」，每次写仍须重新核验实际目标。
//!
//! ## 登记纪律
//!
//! 登记 = 改本文件 + 证据文档，随评审入库；不落用户目录、运行时不可写。
//! 未登记的构建组合一律 fail-closed（返回 `false`），由调用方以受控码拒绝。
//!
//! ## 当前登记状态（2026-12-06 准入收口）
//!
//! 仅登记 **OpenCode v2.4.3** 的一条构建组合，且**只覆盖托管 A**
//! （`managed` + `registered`，用户按日常方式运行普通 `opencode`）：
//!
//! * `Send`（**仅 Queue 投递形态**；`Send` 操作 ID 本身覆盖 Queue 与 Steer 两种
//!   投递形态，但 Steer 不在本表，见下面的本地队列子准入）；
//! * `PermissionOnce` / `PermissionReject` / `PermissionAlways`（审批允许一次 /
//!   拒绝 / 永久允许；`always` 的契约与回读闭环由契约层与执行层另行核验）；
//! * `AnswerGroup`（整组答题）；
//! * `StopSession`（停止回合）；
//! * `SetAgent`（Build/Plan 模式切换）；
//! * `Retract`（上游 DELETE 撤回 inbox 条目）与 `PromoteInbox`（上游 PATCH 把
//!   inbox 条目改投为 steer）——两者各自独立操作 ID，不借用 `Send` 准入。
//!
//! **显式 B1（`explicit` + `registered` / `independent`）已退出生产准入。**
//! 用户不手工起 `--server`，本批不为未实测拓扑放行生产写；`LAUNCH_EXPLICIT`
//! 常量、`windows_target` 的 B1 识别逻辑与隔离测试全部保留，后续补实机证据后
//! 只需把条目加回本表，零代码返工。生产表对 B1 一律 fail-closed。
//!
//! ## 本地队列子准入（决策 5）
//!
//! `Send(DeliveryKind::Steer)`、`PrioritizeOutbox`、`RebindOutbox` 是 Windows
//! 本地队列形态，**刻意不进入** `NativeOperationId::ALL`（13 项线协议不变）。
//! 它们由独立的 [`local_queue_registry`] 登记、由独立的
//! [`local_queue_admitted`] 判定：
//!
//! * 只登记 `managed` + `registered`（与托管 A 同形态）；
//! * Queue `Send` 的主表登记**不会**外溢放行任何一个本地形态——两张表、两个
//!   判定函数，任何一侧的新增都必须单独改表；
//! * 本地形态不新增上游契约面（仍走同一 OpenAPI 契约摘要），但每次执行仍受
//!   窗口代际 / 桥确认 / 同连接终验约束。
//!
//! 该条目的双构建 SHA-256 与规范化契约摘要由**用户在本机实测取证后提供**，未由
//! 入库代理现场复测；Phase 2 五个操作依据**合成服务 2.0.22 + 测试准入缝**的隔离
//! 正反例登记（不是 v2.4.3 真机现场复测），P3 收口新增的四项（`PermissionAlways`
//! / `Retract` / `PromoteInbox` 与本地三形态）沿用同一 v2.4.3 双 SHA 与契约摘要，
//! 证据边界见
//! `docs/engineering/evidence/2026-12-05-opencode-v2.4.3-windows-send-admission.md`。
//!
//! 登记不等于 Windows 原生能力已整体验证：每次写仍须通过运行时窗口代际 / 桥确认 /
//! 同连接终验（见 [`admitted`]、[`local_queue_admitted`] 与 [`hub_decision`] 的
//! 边界说明）。

use super::types::NativeOperationId;

/// 启动形态取自窗口参数，与服务凭据来源分别判断。
/// 托管登记服务（非显式 `--server`）。
pub(crate) const LAUNCH_MANAGED: &str = "managed";
/// 启动形态词：用户显式 `--server` 连接的本机服务（argv + 进程环境凭据）。
///
/// 本批已退出生产准入登记，但识别逻辑与隔离测试保留。
pub(crate) const LAUNCH_EXPLICIT: &str = "explicit";

/// v2.4.3 TUI 与服务构建 SHA-256（取证拓扑中为同一 `opencode` 二进制）。
const V243_SHA256: &str = "fe1f4ea81aae4936aa0c0a8f83c921fe8284aedc50ab23e64c987e2c65b00f1a";
/// v2.4.3 规范化 OpenAPI 文档的 SHA-256。
const V243_CONTRACT_SHA256: &str =
    "3ae9fd566ced0f8c62ed6fd03778aea15be05b42124cccba630be0f184bc8359";

/// 平台词（编译期事实；登记条目按字面匹配，避免把 macOS 证据误用到 Windows）。
pub(crate) fn platform_word() -> &'static str {
    if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    }
}

/// 一条 Windows 归属/写语义证据（探测报告 §7.1 的机制结论 + 产品桥正例）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WindowsAdmissionEntry {
    /// 锚定 TUI 构建 SHA-256（小写 hex，64 位）。
    pub tui_sha256: &'static str,
    /// 服务构建 SHA-256（小写 hex；通常与 TUI 同二进制）。
    pub service_sha256: &'static str,
    /// 取证平台（固定 `windows`）。
    pub platform: &'static str,
    /// 已证的启动形态、服务拓扑与操作，不允许跨证据组合。
    pub launch_operations: &'static [(&'static str, &'static str, NativeOperationId)],
    /// 已核验 OpenAPI 文档规范化 JSON 的 SHA-256。
    pub contract_evidence: &'static str,
    /// 证据文档指针（仓库相对路径）。
    pub evidence: &'static str,
    /// 取证日期（ISO 8601）。
    pub evidence_date: &'static str,
}

/// 已登记的 Windows 证据表（**唯一登记处**）。
///
/// 当前仅一条：OpenCode v2.4.3 托管 A（`managed` + `registered`）的九个操作。
/// 显式 B1（`explicit`）**没有任何条目**——生产调用一律 fail-closed；B1 识别与
/// 隔离测试保留在 [`super::windows_target`] 与本文件测试中。
pub(crate) fn registry() -> &'static [WindowsAdmissionEntry] {
    &[WindowsAdmissionEntry {
        tui_sha256: V243_SHA256,
        // 取证拓扑中服务与 TUI 为同一 `opencode` 二进制，两维共用此值。
        service_sha256: V243_SHA256,
        platform: "windows",
        launch_operations: &[
            // 托管 A：默认托管服务（登记服务）。Queue 投递的 Send 与 Phase 2 六项
            // 之外的审批 always、上游 Retract/PromoteInbox 均逐项登记。
            (LAUNCH_MANAGED, "registered", NativeOperationId::Send),
            (
                LAUNCH_MANAGED,
                "registered",
                NativeOperationId::PermissionOnce,
            ),
            (
                LAUNCH_MANAGED,
                "registered",
                NativeOperationId::PermissionReject,
            ),
            (
                LAUNCH_MANAGED,
                "registered",
                NativeOperationId::PermissionAlways,
            ),
            (LAUNCH_MANAGED, "registered", NativeOperationId::AnswerGroup),
            (LAUNCH_MANAGED, "registered", NativeOperationId::StopSession),
            (LAUNCH_MANAGED, "registered", NativeOperationId::SetAgent),
            (LAUNCH_MANAGED, "registered", NativeOperationId::Retract),
            (
                LAUNCH_MANAGED,
                "registered",
                NativeOperationId::PromoteInbox,
            ),
        ],
        contract_evidence: V243_CONTRACT_SHA256,
        evidence: "docs/engineering/evidence/2026-12-05-opencode-v2.4.3-windows-send-admission.md",
        evidence_date: "2026-12-05",
    }]
}

/// 本地队列形态（Queue `Send` 之外的 Windows 本地控制族）。
///
/// **刻意不进入** `NativeOperationId::ALL`：13 项线协议与前后端 JSON 能力键集
/// 保持不变；这些形态只在 Windows 准入层与执行层做独立子准入。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum WindowsLocalQueueForm {
    /// 忙时插队：`Send` + `DeliveryKind::Steer`。
    Steer,
    /// 队列项优先派发（不改变上游投递形态）。
    Prioritize,
    /// 队列项重绑到用户显式确认的新目标。
    Rebind,
}

impl WindowsLocalQueueForm {
    /// 全部本地形态（稳定顺序；测试穷举用）。
    #[cfg(test)]
    const ALL: [Self; 3] = [Self::Steer, Self::Prioritize, Self::Rebind];
}

/// 一条本地队列子准入证据（与主表同维度的构建/形态匹配；操作维度换成队列形态）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WindowsLocalQueueEntry {
    /// 锚定 TUI 构建 SHA-256（与主表同源）。
    pub tui_sha256: &'static str,
    /// 服务构建 SHA-256（通常与 TUI 同二进制）。
    pub service_sha256: &'static str,
    /// 取证平台（固定 `windows`）。
    pub platform: &'static str,
    /// 已证的启动形态、服务拓扑与本地形态。
    pub launch_forms: &'static [(&'static str, &'static str, WindowsLocalQueueForm)],
    /// 已核验 OpenAPI 文档规范化 JSON 的 SHA-256（与主表同源）。
    pub contract_evidence: &'static str,
}

/// 本地队列子准入登记表（独立于 [`registry`]；证据边界同主表证据文档）。
///
/// 仅 `managed` + `registered` 登记三种形态；显式 B1 无任何条目，Queue `Send`
/// 的主表条目也不会外溢到这里。
fn local_queue_registry() -> &'static [WindowsLocalQueueEntry] {
    &[WindowsLocalQueueEntry {
        tui_sha256: V243_SHA256,
        service_sha256: V243_SHA256,
        platform: "windows",
        launch_forms: &[
            (LAUNCH_MANAGED, "registered", WindowsLocalQueueForm::Steer),
            (
                LAUNCH_MANAGED,
                "registered",
                WindowsLocalQueueForm::Prioritize,
            ),
            (LAUNCH_MANAGED, "registered", WindowsLocalQueueForm::Rebind),
        ],
        contract_evidence: V243_CONTRACT_SHA256,
    }]
}

/// 准入判定（纯函数；fail-closed）。
///
/// 任一维度取不到或未登记 → `false`。SHA 大小写敏感：解析器契约 = 小写 hex，
/// 非小写一律视为未登记（不做规范化，避免把拼写差异当成同一构建）。
pub(crate) fn admitted(
    platform: &str,
    launch_form: &str,
    service_topology: &str,
    tui_sha256: &str,
    service_sha256: &str,
    contract_evidence: &str,
    operation: NativeOperationId,
) -> bool {
    let facts = MatchFacts {
        build: BuildFacts {
            platform,
            launch_form,
            service_topology,
            tui_sha256,
            service_sha256,
            contract_evidence,
        },
        operation,
    };
    registry().iter().any(|entry| match_entry(entry, &facts))
}

/// 本地队列子准入判定（与 [`admitted`] 同口径：平台 / 启动形态 / 服务拓扑 /
/// 双构建 SHA-256 / 规范化契约摘要全部匹配；纯函数、fail-closed）。
///
/// 它与主表判定**互不影响**：Queue `Send` 已登记不代表本函数对任一本地形态为
/// 真，反之亦然。
pub(crate) fn local_queue_admitted(
    platform: &str,
    launch_form: &str,
    service_topology: &str,
    tui_sha256: &str,
    service_sha256: &str,
    contract_evidence: &str,
    form: WindowsLocalQueueForm,
) -> bool {
    let facts = BuildFacts {
        platform,
        launch_form,
        service_topology,
        tui_sha256,
        service_sha256,
        contract_evidence,
    };
    local_queue_registry()
        .iter()
        .any(|entry| match_local_entry(entry, &facts, form))
}

/// 与登记条目同维度的构建事实（不含具体操作/本地形态；纯值，不做任何 I/O）。
struct BuildFacts<'a> {
    platform: &'a str,
    launch_form: &'a str,
    service_topology: &'a str,
    tui_sha256: &'a str,
    service_sha256: &'a str,
    contract_evidence: &'a str,
}

/// 逐操作匹配的输入事实（构建事实 + 具体操作）。
struct MatchFacts<'a> {
    build: BuildFacts<'a>,
    operation: NativeOperationId,
}

/// 主表与本地表共用的构建维度匹配（非空前置 + 平台 / 双 SHA / 契约摘要全等）。
fn build_matches(
    entry_platform: &str,
    entry_tui_sha256: &str,
    entry_service_sha256: &str,
    entry_contract_evidence: &str,
    facts: &BuildFacts<'_>,
) -> bool {
    !facts.tui_sha256.is_empty()
        && !facts.service_sha256.is_empty()
        && !facts.contract_evidence.is_empty()
        && entry_platform == facts.platform
        && entry_tui_sha256 == facts.tui_sha256
        && entry_service_sha256 == facts.service_sha256
        && entry_contract_evidence == facts.contract_evidence
}

fn match_entry(entry: &WindowsAdmissionEntry, facts: &MatchFacts<'_>) -> bool {
    build_matches(
        entry.platform,
        entry.tui_sha256,
        entry.service_sha256,
        entry.contract_evidence,
        &facts.build,
    ) && entry.launch_operations.contains(&(
        facts.build.launch_form,
        facts.build.service_topology,
        facts.operation,
    ))
}

fn match_local_entry(
    entry: &WindowsLocalQueueEntry,
    facts: &BuildFacts<'_>,
    form: WindowsLocalQueueForm,
) -> bool {
    build_matches(
        entry.platform,
        entry.tui_sha256,
        entry.service_sha256,
        entry.contract_evidence,
        facts,
    ) && entry
        .launch_forms
        .contains(&(facts.launch_form, facts.service_topology, form))
}

/// 统一 Windows Hub 判定的**已证事实**输入（纯值，不做任何 I/O）。
///
/// 调用方（`windows_projection`）必须在明确选中的原窗与实际接收连接上取得这些
/// 事实：窗口/服务创建代际、argv 得出的启动形态、服务拓扑、双构建完整 SHA-256
/// 与规范化契约摘要。`generation_ready` 只是本代 outbox 消费者状态，**不能**作为
/// 授权来源；它既不参与 `admitted` 的成立，也不能把未登记的构建组合变成已登记。
pub(crate) struct WindowsHubFacts<'a> {
    /// 明确选中的窗口 pid 与创建代际（同 SID 的其它窗不能代签）。
    pub window_pid: u32,
    pub window_creation: u64,
    /// 该会话当前唯一窗口是否就是上面的窗口；false = 缺选择/多窗，一律拒绝。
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

/// 统一判定结论。`admitted` 是基于实时归属与完整构建摘要的兼容位（不再要求历史
/// 登记匹配）；`admission_recorded` 仅表示历史构建证据表是否登记过该组合（诊断用）。
/// `generation_ready` 只是消费者状态，不能据此认定任何一次业务写已获授权。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WindowsHubDecision {
    /// 实时受控目标与操作位：Windows + `managed` + `registered` + 唯一选窗 +
    /// 双方创建代际匹配 + 完整双构建与契约摘要 + 支持的托管写操作/本地形态。
    pub admitted: bool,
    /// 历史诊断位：历史构建证据表是否登记过该 `(平台, 形态, 拓扑, 双 SHA, 契约, 操作)`。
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
fn complete_digest(s: Option<&str>) -> bool {
    s.is_some_and(|s| {
        s.len() == 64
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// 实时受控托管目标检查：取消历史构建摘要匹配，但严格保留平台、启动形态、
/// 登记拓扑、唯一选窗、进程创建代际与三份完整 SHA-256 摘要完整性。
fn tracked_managed_target(f: &WindowsHubFacts<'_>) -> bool {
    platform_word() == "windows"
        && f.launch_form == Some(LAUNCH_MANAGED)
        && f.service_topology == "registered"
        && f.selected_window_unique
        && f.window_pid != 0
        && f.window_creation != 0
        && f.service_pid != 0
        && f.service_creation != 0
        && f.service_creation_matches
        && complete_digest(f.tui_sha256)
        && complete_digest(f.service_sha256)
        && complete_digest(f.contract_sha256)
}

/// 托管 A 主表支持的 9 个写操作；读操作与未识别操作一律不从写准入放行。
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

/// 统一 Windows Hub 判定（纯函数；fail-closed）。
///
/// 缺选择、同 SID 多窗、双方创建代际不可证、argv 形态不可证、任一 SHA/契约缺失
/// 或格式非法、或非 `managed + registered` → `admitted = false`。历史登记表只写入
/// 诊断字段 `admission_recorded`，不再阻断兼容的新构建。它**不是**一次业务写的
/// 最终授权：调用方仍须完成契约逐操作判定、实际连接归属复核、桥确认、claim 与
/// 同连接终验。
pub(crate) fn hub_decision(
    facts: &WindowsHubFacts<'_>,
    operation: NativeOperationId,
) -> WindowsHubDecision {
    hub_decision_with(
        facts,
        is_managed_write_operation(operation),
        |launch_form, topology, tui, service, contract| {
            admitted(
                platform_word(),
                launch_form,
                topology,
                tui,
                service,
                contract,
                operation,
            )
        },
    )
}

/// 统一 Windows Hub 的**本地队列形态**判定（与 [`hub_decision`] 共用同一套
/// 实时事实门；历史本地登记表仅作为诊断字段 `admission_recorded` 输出）。
///
/// 具体形态的契约支持（如 `Steer` 需要 `contract.steer`）仍由调用方结合
/// `evaluate_operation_contract` 逐项核验。
pub(crate) fn hub_decision_local(
    facts: &WindowsHubFacts<'_>,
    form: WindowsLocalQueueForm,
) -> WindowsHubDecision {
    let supported_form = matches!(
        form,
        WindowsLocalQueueForm::Steer
            | WindowsLocalQueueForm::Prioritize
            | WindowsLocalQueueForm::Rebind
    );
    hub_decision_with(
        facts,
        supported_form,
        |launch_form, topology, tui, service, contract| {
            local_queue_admitted(
                platform_word(),
                launch_form,
                topology,
                tui,
                service,
                contract,
                form,
            )
        },
    )
}

/// [`hub_decision`] 与 [`hub_decision_local`] 共用的唯一事实门与结论构造。
fn hub_decision_with(
    facts: &WindowsHubFacts<'_>,
    live_operation_supported: bool,
    evaluate_recorded: impl FnOnce(&str, &str, &str, &str, &str) -> bool,
) -> WindowsHubDecision {
    let launch_form = facts.launch_form.map(str::to_owned);
    let service_topology = facts.service_topology.to_owned();
    let tui_sha256 = facts.tui_sha256.map(str::to_owned);
    let service_sha256 = facts.service_sha256.map(str::to_owned);
    let contract_sha256 = facts.contract_sha256.map(str::to_owned);
    let tracked = tracked_managed_target(facts);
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
    WindowsHubDecision {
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

/// `/view` 的 Windows 只读取证摘要。**不是写授权**：它只描述本端已取得的启动
/// 形态、服务拓扑、TUI/服务构建完整 SHA-256、规范化契约摘要、逐操作支持与
/// 桥/归属预检状态。地址、路径、PID、口令、令牌一律不出现。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WindowsAdmissionEvidence {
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
    pub operations: Vec<WindowsAdmissionOperation>,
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

/// 单个操作的只读事实：契约是否声明可用、该构建组合是否已登记、视图是否放行。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WindowsAdmissionOperation {
    /// 稳定操作词（与 `NativeOperationId::as_str` 同源）。
    pub operation: String,
    /// 规范化契约是否声明本端实际消费的路径/形状。
    pub contract_supported: bool,
    /// 该构建组合 + 形态 + 拓扑 + 操作是否已登记产品级证据（读操作恒 false，
    /// 因为读不依赖写准入）。
    pub admission_recorded: bool,
    /// 视图能力是否放行 = 契约声明 ∧（读操作或已登记）。仍不是业务写授权。
    pub allowed: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    const TUI_SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const SERVICE_SHA: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const CONTRACT: &str = "contract-send-v1";

    // 仅供纯匹配测试使用，不进入正式 registry。
    fn send_entry() -> WindowsAdmissionEntry {
        WindowsAdmissionEntry {
            tui_sha256: TUI_SHA,
            service_sha256: SERVICE_SHA,
            platform: "windows",
            launch_operations: &[(LAUNCH_MANAGED, REGISTERED_SERVICE, NativeOperationId::Send)],
            evidence: "test/evidence",
            evidence_date: "2026-01-01",
            contract_evidence: CONTRACT,
        }
    }

    // 测试约定的拓扑词；只构造内存夹具，不代表正式证据登记。
    const REGISTERED_SERVICE: &str = "registered";
    const INDEPENDENT_SERVICE: &str = "independent";

    fn build_facts<'a>(
        platform: &'a str,
        launch_form: &'a str,
        service_topology: &'a str,
        tui_sha256: &'a str,
        service_sha256: &'a str,
        contract_evidence: &'a str,
    ) -> BuildFacts<'a> {
        BuildFacts {
            platform,
            launch_form,
            service_topology,
            tui_sha256,
            service_sha256,
            contract_evidence,
        }
    }

    fn facts<'a>(
        platform: &'a str,
        launch_form: &'a str,
        service_topology: &'a str,
        tui_sha256: &'a str,
        service_sha256: &'a str,
        contract_evidence: &'a str,
        operation: NativeOperationId,
    ) -> MatchFacts<'a> {
        MatchFacts {
            build: build_facts(
                platform,
                launch_form,
                service_topology,
                tui_sha256,
                service_sha256,
                contract_evidence,
            ),
            operation,
        }
    }

    fn explicit_entry(
        pairs: &'static [(&'static str, &'static str, NativeOperationId)],
    ) -> WindowsAdmissionEntry {
        WindowsAdmissionEntry {
            launch_operations: pairs,
            ..send_entry()
        }
    }

    fn matches_explicit_topology(entry: &WindowsAdmissionEntry, topology: &str) -> bool {
        match_entry(
            entry,
            &facts(
                "windows",
                LAUNCH_EXPLICIT,
                topology,
                TUI_SHA,
                SERVICE_SHA,
                CONTRACT,
                NativeOperationId::Send,
            ),
        )
    }

    #[test]
    fn explicit_registered_service_accepts_its_own_evidence() {
        assert!(matches_explicit_topology(
            &explicit_entry(&[(LAUNCH_EXPLICIT, REGISTERED_SERVICE, NativeOperationId::Send)]),
            REGISTERED_SERVICE
        ));
    }

    #[test]
    fn explicit_registered_service_evidence_rejects_independent_service() {
        assert!(!matches_explicit_topology(
            &explicit_entry(&[(LAUNCH_EXPLICIT, REGISTERED_SERVICE, NativeOperationId::Send)]),
            INDEPENDENT_SERVICE
        ));
    }

    #[test]
    fn explicit_independent_service_accepts_its_own_evidence() {
        assert!(matches_explicit_topology(
            &explicit_entry(&[(
                LAUNCH_EXPLICIT,
                INDEPENDENT_SERVICE,
                NativeOperationId::Send
            )]),
            INDEPENDENT_SERVICE
        ));
    }

    #[test]
    fn explicit_independent_service_evidence_rejects_registered_service() {
        assert!(!matches_explicit_topology(
            &explicit_entry(&[(
                LAUNCH_EXPLICIT,
                INDEPENDENT_SERVICE,
                NativeOperationId::Send
            )]),
            REGISTERED_SERVICE
        ));
    }

    // 假设证据仅覆盖 managed/registered 与 explicit/independent 两个配对。
    // 夹具只存在于测试中，不向正式 registry 登记任何证据。
    fn paired_evidence_entry() -> WindowsAdmissionEntry {
        WindowsAdmissionEntry {
            launch_operations: &[
                (LAUNCH_MANAGED, REGISTERED_SERVICE, NativeOperationId::Send),
                (
                    LAUNCH_EXPLICIT,
                    INDEPENDENT_SERVICE,
                    NativeOperationId::Send,
                ),
            ],
            ..send_entry()
        }
    }

    fn matches_paired_evidence(launch_form: &str, topology: &str) -> bool {
        match_entry(
            &paired_evidence_entry(),
            &facts(
                "windows",
                launch_form,
                topology,
                TUI_SHA,
                SERVICE_SHA,
                CONTRACT,
                NativeOperationId::Send,
            ),
        )
    }

    #[test]
    fn paired_evidence_accepts_managed_registered() {
        assert!(matches_paired_evidence(LAUNCH_MANAGED, REGISTERED_SERVICE));
    }

    #[test]
    fn paired_evidence_accepts_explicit_independent() {
        assert!(matches_paired_evidence(
            LAUNCH_EXPLICIT,
            INDEPENDENT_SERVICE
        ));
    }

    #[test]
    fn paired_evidence_rejects_unverified_managed_independent() {
        assert!(!matches_paired_evidence(
            LAUNCH_MANAGED,
            INDEPENDENT_SERVICE
        ));
    }

    #[test]
    fn paired_evidence_rejects_unverified_explicit_registered() {
        assert!(!matches_paired_evidence(
            LAUNCH_EXPLICIT,
            REGISTERED_SERVICE
        ));
    }

    // A 与 B1 分别只验证各自的操作，不能互相借用操作证据。
    fn operation_evidence_entry() -> WindowsAdmissionEntry {
        WindowsAdmissionEntry {
            launch_operations: &[
                (LAUNCH_MANAGED, REGISTERED_SERVICE, NativeOperationId::Send),
                (
                    LAUNCH_EXPLICIT,
                    INDEPENDENT_SERVICE,
                    NativeOperationId::PermissionOnce,
                ),
            ],
            ..send_entry()
        }
    }

    fn matches_operation_evidence(
        launch: &str,
        topology: &str,
        operation: NativeOperationId,
    ) -> bool {
        match_entry(
            &operation_evidence_entry(),
            &facts(
                "windows",
                launch,
                topology,
                TUI_SHA,
                SERVICE_SHA,
                CONTRACT,
                operation,
            ),
        )
    }

    #[test]
    fn operation_evidence_accepts_a_send() {
        assert!(matches_operation_evidence(
            LAUNCH_MANAGED,
            REGISTERED_SERVICE,
            NativeOperationId::Send
        ));
    }

    #[test]
    fn operation_evidence_accepts_b1_permission_once() {
        assert!(matches_operation_evidence(
            LAUNCH_EXPLICIT,
            INDEPENDENT_SERVICE,
            NativeOperationId::PermissionOnce
        ));
    }

    #[test]
    fn operation_evidence_rejects_a_permission_once() {
        assert!(!matches_operation_evidence(
            LAUNCH_MANAGED,
            REGISTERED_SERVICE,
            NativeOperationId::PermissionOnce
        ));
    }

    #[test]
    fn operation_evidence_rejects_b1_send() {
        assert!(!matches_operation_evidence(
            LAUNCH_EXPLICIT,
            INDEPENDENT_SERVICE,
            NativeOperationId::Send
        ));
    }

    #[test]
    fn no_explicit_server_remains_managed() {
        let actual = "127.0.0.1:4096".parse().unwrap();
        assert_eq!(
            super::super::windows_target::windows_launch_form(actual, None),
            Some(LAUNCH_MANAGED)
        );
    }

    /// B1 识别逻辑保留：显式 `--server` 指向实际服务仍被识别为 `explicit`。
    #[test]
    fn explicit_server_argument_is_still_recognized() {
        let actual = "127.0.0.1:4096".parse().unwrap();
        assert_eq!(
            super::super::windows_target::windows_launch_form(actual, Some(actual)),
            Some(LAUNCH_EXPLICIT)
        );
        let other = "127.0.0.1:5000".parse().unwrap();
        assert_eq!(
            super::super::windows_target::windows_launch_form(actual, Some(other)),
            None
        );
    }

    #[test]
    fn matching_send_evidence_is_accepted() {
        assert!(match_entry(
            &send_entry(),
            &facts(
                "windows",
                LAUNCH_MANAGED,
                REGISTERED_SERVICE,
                TUI_SHA,
                SERVICE_SHA,
                CONTRACT,
                NativeOperationId::Send,
            )
        ));
    }

    #[test]
    fn mismatched_platform_is_rejected() {
        assert!(!match_entry(
            &send_entry(),
            &facts(
                "macos",
                LAUNCH_MANAGED,
                REGISTERED_SERVICE,
                TUI_SHA,
                SERVICE_SHA,
                CONTRACT,
                NativeOperationId::Send,
            )
        ));
    }

    #[test]
    fn mismatched_launch_form_is_rejected() {
        assert!(!match_entry(
            &send_entry(),
            &facts(
                "windows",
                LAUNCH_EXPLICIT,
                REGISTERED_SERVICE,
                TUI_SHA,
                SERVICE_SHA,
                CONTRACT,
                NativeOperationId::Send,
            )
        ));
    }

    #[test]
    fn mismatched_tui_sha_is_rejected() {
        assert!(!match_entry(
            &send_entry(),
            &facts(
                "windows",
                LAUNCH_MANAGED,
                REGISTERED_SERVICE,
                SERVICE_SHA,
                SERVICE_SHA,
                CONTRACT,
                NativeOperationId::Send,
            )
        ));
    }

    #[test]
    fn mismatched_service_sha_is_rejected() {
        assert!(!match_entry(
            &send_entry(),
            &facts(
                "windows",
                LAUNCH_MANAGED,
                REGISTERED_SERVICE,
                TUI_SHA,
                TUI_SHA,
                CONTRACT,
                NativeOperationId::Send,
            )
        ));
    }

    #[test]
    fn mismatched_contract_evidence_is_rejected() {
        assert!(!match_entry(
            &send_entry(),
            &facts(
                "windows",
                LAUNCH_MANAGED,
                REGISTERED_SERVICE,
                TUI_SHA,
                SERVICE_SHA,
                "contract-other",
                NativeOperationId::Send,
            )
        ));
    }

    #[test]
    fn send_evidence_does_not_authorize_permission_once() {
        assert!(!match_entry(
            &send_entry(),
            &facts(
                "windows",
                LAUNCH_MANAGED,
                REGISTERED_SERVICE,
                TUI_SHA,
                SERVICE_SHA,
                CONTRACT,
                NativeOperationId::PermissionOnce,
            )
        ));
    }

    #[test]
    fn send_evidence_does_not_authorize_permission_reject() {
        assert!(!match_entry(
            &send_entry(),
            &facts(
                "windows",
                LAUNCH_MANAGED,
                REGISTERED_SERVICE,
                TUI_SHA,
                SERVICE_SHA,
                CONTRACT,
                NativeOperationId::PermissionReject,
            )
        ));
    }

    /// 生产登记表只含托管 A 的九项写操作，零 `LAUNCH_EXPLICIT` 条目。
    #[test]
    fn production_registry_registers_only_managed_a() {
        let entries = registry();
        assert_eq!(entries.len(), 1);
        let entry = &entries[0];
        assert_eq!(entry.platform, "windows");
        assert_eq!(entry.tui_sha256, V243_SHA256);
        assert_eq!(entry.service_sha256, V243_SHA256);
        assert_eq!(entry.contract_evidence, V243_CONTRACT_SHA256);
        assert_eq!(entry.evidence_date, "2026-12-05");
        assert_eq!(entry.launch_operations.len(), 9);
        for (launch_form, topology, _) in entry.launch_operations {
            assert_eq!(*launch_form, LAUNCH_MANAGED);
            assert_eq!(*topology, REGISTERED_SERVICE);
        }
        for operation in managed_a_operations() {
            assert!(entry.launch_operations.contains(&(
                LAUNCH_MANAGED,
                REGISTERED_SERVICE,
                operation
            )));
        }
    }

    /// 托管 A 的九个写操作在 v2.4.3 双 SHA + 契约摘要下逐一准入；四个只读操作
    /// 不占用写准入（读不依赖本表）。
    #[test]
    fn managed_a_v243_admits_only_the_nine_write_operations() {
        for operation in NativeOperationId::ALL {
            assert_eq!(
                admitted(
                    platform_word(),
                    LAUNCH_MANAGED,
                    REGISTERED_SERVICE,
                    V243_SHA256,
                    V243_SHA256,
                    V243_CONTRACT_SHA256,
                    operation,
                ),
                managed_a_operations().contains(&operation),
                "{operation:?}"
            );
        }
    }

    /// B1 在生产表上**两层 fail-closed**：任何拓扑、任何操作都不准入。
    #[test]
    fn explicit_b1_is_fail_closed_in_production_registry() {
        for topology in [REGISTERED_SERVICE, INDEPENDENT_SERVICE] {
            for operation in NativeOperationId::ALL {
                assert!(
                    !admitted(
                        platform_word(),
                        LAUNCH_EXPLICIT,
                        topology,
                        V243_SHA256,
                        V243_SHA256,
                        V243_CONTRACT_SHA256,
                        operation,
                    ),
                    "{topology}/{operation:?}"
                );
            }
        }
    }

    /// 空 SHA 一律拒绝：不能把「取不到构建」当成「已登记」。
    #[test]
    fn empty_sha_is_never_admitted() {
        assert!(!admitted(
            "windows",
            LAUNCH_MANAGED,
            REGISTERED_SERVICE,
            "",
            "abc",
            CONTRACT,
            NativeOperationId::Send
        ));
        assert!(!admitted(
            "windows",
            LAUNCH_MANAGED,
            REGISTERED_SERVICE,
            "abc",
            "",
            CONTRACT,
            NativeOperationId::Send
        ));
        assert!(!admitted(
            "windows",
            LAUNCH_MANAGED,
            REGISTERED_SERVICE,
            "",
            "",
            CONTRACT,
            NativeOperationId::Send
        ));
    }

    /// 任意未登记组合（含 macOS 锚定 SHA）都不放行。
    #[test]
    fn unregistered_combinations_are_rejected() {
        let sha = super::super::attribution_evidence::H02_ANCHOR_SHA256;
        assert!(!admitted(
            "windows",
            LAUNCH_MANAGED,
            REGISTERED_SERVICE,
            sha,
            sha,
            CONTRACT,
            NativeOperationId::Send
        ));
        assert!(!admitted(
            "macos",
            LAUNCH_MANAGED,
            REGISTERED_SERVICE,
            sha,
            sha,
            CONTRACT,
            NativeOperationId::Send
        ));
    }

    /// 本地队列三形态在托管 A v2.4.3 下分别准入；B1、错拓扑、空 SHA、错契约
    /// 一律拒绝。
    #[test]
    fn local_queue_registry_registers_three_forms_for_managed_a() {
        for form in WindowsLocalQueueForm::ALL {
            assert!(local_queue_admitted(
                platform_word(),
                LAUNCH_MANAGED,
                REGISTERED_SERVICE,
                V243_SHA256,
                V243_SHA256,
                V243_CONTRACT_SHA256,
                form,
            ));
            for topology in [REGISTERED_SERVICE, INDEPENDENT_SERVICE] {
                assert!(!local_queue_admitted(
                    platform_word(),
                    LAUNCH_EXPLICIT,
                    topology,
                    V243_SHA256,
                    V243_SHA256,
                    V243_CONTRACT_SHA256,
                    form,
                ));
            }
            assert!(!local_queue_admitted(
                platform_word(),
                LAUNCH_MANAGED,
                INDEPENDENT_SERVICE,
                V243_SHA256,
                V243_SHA256,
                V243_CONTRACT_SHA256,
                form,
            ));
            assert!(!local_queue_admitted(
                platform_word(),
                LAUNCH_MANAGED,
                REGISTERED_SERVICE,
                "",
                V243_SHA256,
                V243_CONTRACT_SHA256,
                form,
            ));
            assert!(!local_queue_admitted(
                platform_word(),
                LAUNCH_MANAGED,
                REGISTERED_SERVICE,
                V243_SHA256,
                V243_SHA256,
                "contract-other",
                form,
            ));
        }
    }

    /// Queue `Send` 的主表登记不会外溢放行本地形态：只登记 Send 的主表条目 +
    /// 空的本地表 → 三种形态全为 false。
    #[test]
    fn queue_send_registration_does_not_admit_local_queue_forms() {
        assert!(match_entry(
            &send_entry(),
            &facts(
                "windows",
                LAUNCH_MANAGED,
                REGISTERED_SERVICE,
                TUI_SHA,
                SERVICE_SHA,
                CONTRACT,
                NativeOperationId::Send,
            )
        ));
        let no_local_forms = local_queue_entry(&[]);
        let build = build_facts(
            "windows",
            LAUNCH_MANAGED,
            REGISTERED_SERVICE,
            TUI_SHA,
            SERVICE_SHA,
            CONTRACT,
        );
        for form in WindowsLocalQueueForm::ALL {
            assert!(!match_local_entry(&no_local_forms, &build, form));
        }
    }

    /// 本地三形态各自独立：只登记 Steer 时，Prioritize / Rebind 仍被拒绝。
    #[test]
    fn local_queue_forms_are_independent() {
        let steer_only = local_queue_entry(&[(
            LAUNCH_MANAGED,
            REGISTERED_SERVICE,
            WindowsLocalQueueForm::Steer,
        )]);
        let build = build_facts(
            "windows",
            LAUNCH_MANAGED,
            REGISTERED_SERVICE,
            TUI_SHA,
            SERVICE_SHA,
            CONTRACT,
        );
        assert!(match_local_entry(
            &steer_only,
            &build,
            WindowsLocalQueueForm::Steer
        ));
        assert!(!match_local_entry(
            &steer_only,
            &build,
            WindowsLocalQueueForm::Prioritize
        ));
        assert!(!match_local_entry(
            &steer_only,
            &build,
            WindowsLocalQueueForm::Rebind
        ));
    }

    /// 平台词在本机编译目标上必须自洽。
    #[test]
    fn platform_word_matches_compile_target() {
        #[cfg(windows)]
        assert_eq!(platform_word(), "windows");
        #[cfg(target_os = "macos")]
        assert_eq!(platform_word(), "macos");
    }

    /// 生产 `managed + registered` 实时允许四类未登记但完整摘要的输入组合，
    /// 同时 `admission_recorded` 如实保持 `false`。
    #[test]
    fn hub_decision_allows_unregistered_managed_with_complete_digests_but_keeps_history_false() {
        let other_tui = "1".repeat(64);
        let other_svc = "2".repeat(64);
        let other_contract = "3".repeat(64);
        let cases = [
            (other_tui.as_str(), V243_SHA256, V243_CONTRACT_SHA256),
            (V243_SHA256, other_svc.as_str(), V243_CONTRACT_SHA256),
            (other_tui.as_str(), other_svc.as_str(), V243_CONTRACT_SHA256),
            (V243_SHA256, V243_SHA256, other_contract.as_str()),
        ];
        for (tui, svc, contract) in cases {
            let f = WindowsHubFacts {
                window_pid: 100,
                window_creation: 1,
                selected_window_unique: true,
                service_pid: 200,
                service_creation: 2,
                service_creation_matches: true,
                launch_form: Some(LAUNCH_MANAGED),
                service_topology: REGISTERED_SERVICE,
                tui_sha256: Some(tui),
                service_sha256: Some(svc),
                contract_sha256: Some(contract),
                generation_ready: false,
            };
            for op in managed_a_operations() {
                let d = hub_decision(&f, op);
                assert_eq!(d.admitted, platform_word() == "windows", "{op:?}");
                assert!(!d.admission_recorded, "{op:?}");
            }
            for form in WindowsLocalQueueForm::ALL {
                let d = hub_decision_local(&f, form);
                assert_eq!(d.admitted, platform_word() == "windows", "{form:?}");
                assert!(!d.admission_recorded, "{form:?}");
            }
        }
    }

    /// 显式 `--server`、独立拓扑、缺失/非法摘要、多窗/代际漂移在实时判定上仍全部拒绝。
    #[test]
    fn hub_decision_rejects_explicit_independent_missing_digest_or_drifted_target() {
        let base = WindowsHubFacts {
            window_pid: 100,
            window_creation: 1,
            selected_window_unique: true,
            service_pid: 200,
            service_creation: 2,
            service_creation_matches: true,
            launch_form: Some(LAUNCH_MANAGED),
            service_topology: REGISTERED_SERVICE,
            tui_sha256: Some(V243_SHA256),
            service_sha256: Some(V243_SHA256),
            contract_sha256: Some(V243_CONTRACT_SHA256),
            generation_ready: true,
        };
        let upper = "A".repeat(64);
        let short = "a".repeat(63);
        let variants = [
            WindowsHubFacts {
                launch_form: Some(LAUNCH_EXPLICIT),
                ..base
            },
            WindowsHubFacts {
                launch_form: Some(LAUNCH_EXPLICIT),
                service_topology: INDEPENDENT_SERVICE,
                ..base
            },
            WindowsHubFacts {
                service_topology: INDEPENDENT_SERVICE,
                ..base
            },
            WindowsHubFacts {
                launch_form: None,
                ..base
            },
            WindowsHubFacts {
                selected_window_unique: false,
                ..base
            },
            WindowsHubFacts {
                service_creation_matches: false,
                ..base
            },
            WindowsHubFacts {
                window_creation: 0,
                ..base
            },
            WindowsHubFacts {
                service_creation: 0,
                ..base
            },
            WindowsHubFacts {
                tui_sha256: None,
                ..base
            },
            WindowsHubFacts {
                service_sha256: Some(upper.as_str()),
                ..base
            },
            WindowsHubFacts {
                contract_sha256: Some(short.as_str()),
                ..base
            },
        ];
        for f in variants {
            assert!(!hub_decision(&f, NativeOperationId::Send).admitted);
            assert!(!hub_decision_local(&f, WindowsLocalQueueForm::Steer).admitted);
        }
    }

    /// 托管 A 生产登记的九个写操作（顺序稳定，供穷举）。
    fn managed_a_operations() -> [NativeOperationId; 9] {
        [
            NativeOperationId::Send,
            NativeOperationId::PermissionOnce,
            NativeOperationId::PermissionReject,
            NativeOperationId::PermissionAlways,
            NativeOperationId::AnswerGroup,
            NativeOperationId::StopSession,
            NativeOperationId::SetAgent,
            NativeOperationId::Retract,
            NativeOperationId::PromoteInbox,
        ]
    }

    fn local_queue_entry(
        pairs: &'static [(&'static str, &'static str, WindowsLocalQueueForm)],
    ) -> WindowsLocalQueueEntry {
        WindowsLocalQueueEntry {
            tui_sha256: TUI_SHA,
            service_sha256: SERVICE_SHA,
            platform: "windows",
            launch_forms: pairs,
            contract_evidence: CONTRACT,
        }
    }
}
