//! Windows UIA 诊断。独立探针不能取得候选宿主的写租约，禁止填稿和清稿。
use multi_agents_manager_lib::services::codex_desktop_uia_ab_structure::{
    analyze_ab_structure, summary_lines, AbOfflineReport,
};
use multi_agents_manager_lib::services::codex_desktop_uia_proof::{
    classify_content_tail, consistent_scope_root_origin, discover_markers_from_history,
    parse_raw_frame_bundle, preflight_target, profile_is_bare_empty, profile_rules_match,
    project_raw_frame, prove_target, validate_bundle_origin_and_profile_contract, ApprovedWindow,
    ClaimedHost, ContentFingerprint, ContentGapState, ContentRole, ContentTailObservation,
    ContentTailVerdict, CurrentAPreflightReport, ExpectedTarget, IndexRecord, NonBlankDigest,
    PreflightOutcome, ProofOutcome, RawAcceptanceMatrix, RawAlignmentVerdict, RawFrameBundle,
    RawFrameExpectation, RawFrameGeneration, RawHistoryIndex, RawHistoryMarkerDiscovery,
    RawProfileDeclaration, RawProfileMode, RawScopeRootOrigin, RawStructureFrame, RawUiVariant,
    ReadOnlyIndex, RoleEvidenceSource, TargetBinding, WindowSample,
};
use multi_agents_manager_lib::services::codex_desktop_uia_support::read_index;
use multi_agents_manager_lib::services::codex_desktop_uia_windows::real::{
    foreground_official_codex_host, ContentStructureProbe, WindowsUiaRealProvider,
};
use multi_agents_manager_lib::services::codex_desktop_uia_windows::{
    ForegroundCheck, SendControl, WindowObservation, WindowsUiaProvider,
};
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};

// 等待人手切回前台的时间不属于取证窗口。索引和 UIA 跨源不可原子读取，
// 短预算只约束证据跨度，不能替代前后索引一致性或生产帧判据。
const PROOF_BUDGET: Duration = Duration::from_secs(5);

// ---------------------------------------------------------------- P1-5 生产只读预检 envelope
//
// 与 `scripts/run-windows-uia-candidate.ps1` 的 v2 契约逐字绑定：
//   * schema / 唯一 stdout 前缀 / 严格字段集；
//   * 短有效窗口（≤15000ms）；
//   * 六布尔全真 + 实际包族/精确版本 + 宿主返回前重证（含同代前台）+
//     当次显式只读批准绑定才 exit 0。
// 本工具只读：不领票、不置前、不导航、不填稿、不 Invoke、不启动 Codex。
//
// 批准来源（P1-5 复审修复）：`--production-preflight` **不**读取通用的
// `TUVIS_CODEX_UIA_READ_PROBE` / `TUVIS_CODEX_UIA_THREADS` 继承值；只接受
// 调用方为本次进程显式写入的三个专用变量：
//   * `TUVIS_CODEX_UIA_APPROVAL_MODE=read-only`
//   * `TUVIS_CODEX_UIA_APPROVAL_CHALLENGE=<与 --challenge 相同>`
//   * `TUVIS_CODEX_UIA_APPROVAL_THREADS=<有序 A,B>`
// 通用探针变量若同时在场（哪怕值相同）一律拒绝，避免"继承即授权"。
const PRODUCTION_PREFLIGHT_SCHEMA: &str = "tuvis.codex_uia.production_preflight.v2";
const PRODUCTION_PREFLIGHT_LINE_PREFIX: &str = "PRODUCTION_PREFLIGHT_ENVELOPE_JSON: ";
const HOST_RECHECK_SCHEMA: &str = "tuvis.codex_uia.host_recheck.v2";
const HOST_RECHECK_LINE_PREFIX: &str = "HOST_RECHECK_JSON: ";
const APPROVAL_MODE_READ_ONLY: &str = "read-only";
const APPROVAL_ENV_MODE: &str = "TUVIS_CODEX_UIA_APPROVAL_MODE";
const APPROVAL_ENV_CHALLENGE: &str = "TUVIS_CODEX_UIA_APPROVAL_CHALLENGE";
const APPROVAL_ENV_THREADS: &str = "TUVIS_CODEX_UIA_APPROVAL_THREADS";
/// 继承的通用探针变量：出现即拒绝（不把父进程环境当授权）。
const INHERITED_PROBE_ENV: [&str; 3] = [
    "TUVIS_CODEX_UIA_READ_PROBE",
    "TUVIS_CODEX_UIA_THREADS",
    "TUVIS_CODEX_UIA_SEND",
];
/// envelope 有效窗口上限（脚本契约：`expiresAtUnixMs - issuedAtUnixMs <= 15000`）。
#[allow(dead_code)]
const PRODUCTION_PREFLIGHT_MAX_VALIDITY_MS: i64 = 15_000;
/// 本实现实际签发的有效窗口：短于上限，给派发点留一点消费余量。
const PRODUCTION_PREFLIGHT_VALIDITY_MS: i64 = 10_000;
const PRODUCTION_PREFLIGHT_CHALLENGE_HEX_LEN: usize = 32;
const PRODUCTION_PREFLIGHT_BUILD_HEX_LEN: usize = 32;
const PRODUCTION_PREFLIGHT_SHA256_HEX_LEN: usize = 64;

/// envelope 的**严格**字段集（顺序与脚本 `$script:ProductionPreflightEnvelopeKeys` 一致）。
/// 只允许这 35 个键：缺值、别名、多记录一律拒绝。
const PRODUCTION_PREFLIGHT_ENVELOPE_KEYS: [&str; 35] = [
    "schema",
    "targetAlias",
    "indexReadScope",
    "independentThreadBinding",
    "aBExclusive",
    "productionCurrentAExclusive",
    "proofSendable",
    "sendable",
    "foreground",
    "profileAvailable",
    "competitorScope",
    "blockingReasons",
    "proofRefusalCode",
    "competitorPossibleMatch",
    "competitorMissingIndependentHistory",
    "competitorOutOfScopeUnopened",
    "packageFamily",
    "packageVersion",
    "profileRuleDigest",
    "buildId",
    "sourceAggregate",
    "manifestSha256",
    "uiaSmokeSha256",
    "scopeBindingDigest",
    "approvalMode",
    "approvalBindingDigest",
    "challenge",
    "issuedAtUnixMs",
    "expiresAtUnixMs",
    "hostBindingDigest",
    "hostWindowGeneration",
    "hostRecheckDigest",
    "hostRecheckWindowGeneration",
    "hostRecheckForeground",
    "hostObservedAtUnixMs",
];

/// 派发点独立宿主复核的严格字段集（脚本 `$script:HostRecheckEnvelopeKeys`）。
const HOST_RECHECK_ENVELOPE_KEYS: [&str; 8] = [
    "schema",
    "approvalMode",
    "approvalBindingDigest",
    "hostBindingDigest",
    "hostWindowGeneration",
    "foreground",
    "observedAtUnixMs",
    "uiaSmokeSha256",
];

// 稳定失败码（stderr，小写）。`--production-preflight` 的可归因现场拒绝
// （envelope 仍写出）用脚本已文档化的同一组 `production_preflight_*` 码；
// 参数错误与"无法产出 envelope"的环境错误 exit 2，仅作诊断，不参与脚本
// 归因（脚本按 envelope 字段与退出码给出自己的 `PRODUCTION_PREFLIGHT_*`）。
const PREFLIGHT_CODE_ARGUMENTS_INVALID: &str = "production_preflight_arguments_invalid";
const PREFLIGHT_CODE_UNKNOWN_ARGUMENT: &str = "production_preflight_unknown_argument";
const PREFLIGHT_CODE_SCOPE_MISSING: &str = "production_preflight_scope_missing";
const PREFLIGHT_CODE_TARGET_MISSING: &str = "production_preflight_target_missing";
const PREFLIGHT_CODE_FAILED: &str = "production_preflight_failed";
const PREFLIGHT_CODE_FOREGROUND_TIMEOUT: &str = "production_preflight_foreground_timeout";
const PREFLIGHT_CODE_HOST_CHANGED: &str = "production_preflight_host_changed";
const PREFLIGHT_CODE_PROFILE_UNAVAILABLE: &str = "production_preflight_profile_unavailable";
const PREFLIGHT_CODE_UNVERIFIED_SCOPE: &str = "production_preflight_unverified_scope";
const PREFLIGHT_CODE_NOT_SENDABLE: &str = "production_preflight_not_sendable";
const PREFLIGHT_CODE_ENVELOPE_SERIALIZE_FAILED: &str =
    "production_preflight_envelope_serialize_failed";

fn main() -> std::process::ExitCode {
    let mode = std::env::args().nth(1);
    if matches!(mode.as_deref(), Some("--help" | "-h")) {
        println!(
            "用法: uia_smoke --prove-thread <wait秒> <thread-id> [contrast-thread-id]
      uia_smoke --prove-tail <wait秒> <thread-id>
      uia_smoke --content-structure <wait秒>   # 只读结构诊断，不落正文
      uia_smoke --replay-structure <json路径>  # 离线回放旧版 ContentTailObservation
      uia_smoke --capture-raw <wait秒> <输出json路径> --alias <safe> --seq <n>
                 --expect any|proven|rejected (--target <alias>|--no-target) [--profile <json>]
                 # 只读采集一帧原始结构；不接收 --expect-package：现场包族/精确
                 # 版本只按实际前台宿主记录，由 --assemble-raw / --verify-t6-w1
                 # 的 --expect-package 核对。规则未知时可省略 --profile 导出
                 # 空档案原始帧，离线定规则后再走 assemble / register。
      uia_smoke --replay-raw <json路径> [--accept] [--profile <json>]
                 [--expect-package <family:version>]  # 无 Codex/无 COM 的离线回放
      uia_smoke --verify-matrix <json路径> [--profile <json>]
                 [--expect-package <family:version>]  # 同一未改写文件的正式矩阵校验
      uia_smoke --verify-same-source <bundle> --profile <json>
                 --expect-package <family:version> [--report <json>]
                 # 同源正式证据校验：外部 profile 严格绑定整份文件字节；
                 # 四条帧双侧夹读 + 角色/历史对位，全部通过才 t6Ready
      uia_smoke --assemble-raw <输出json> --frame <单帧json> --frame <单帧json>
                 --frame <单帧json> --frame <单帧json> --profile <json>
                 --expect-package <family:version> [--matrix-id <safe-token>]
                 # 把四次单帧采集按物理顺序组装成同一份 RawFrameBundle；
                 # 单帧可来自空档案采集（内嵌规则清空），规则以外部 profile 为准；
                 # 四帧只读，输出必须是尚不存在的新文件；四帧 scope_root_origin
                 # 必须一致（mixed_ui_variant_in_bundle），外部档案 ui_variant
                 # 必须接受该来源（ui_variant_mismatch）
      uia_smoke --verify-t6-w1 <bundle> --profile <json>
                 --expect-package <family:version>
                 [--capture-tool-sha256 <64hex>] [--report <json>]
                 # T6-W1 限定准入：矩阵 + 角色 + 同代 A/B 记录级排他；
                 # 给出采集器哈希时按批准值核对，否则要求等于当前 exe；
                 # 同样校验四帧 origin 一致与档案 ui_variant 匹配，报告含 uiVariant
      uia_smoke --register-profile <bundle> --profile <json>
                 --expect-package <family:version> --json-out <path>
                 --rust-out <path> [--capture-tool-sha256 <64hex>] [--report <json>]
                 # 先跑 T6-W1 同一套检查，通过后写出严格 profile JSON 与 Rust
                 # 常量（含 ui_variant；输出均不得覆盖既有文件）；该 JSON 可独立
                 # 用于 --verify-t6-w1
      uia_smoke --profile-status   # 生产结构档案状态 JSON（不触桌面；含 ui_variant）
      uia_smoke --scroll-candidates <wait秒>
                 # 双 UI scope root 只读诊断：等官方 Codex 前台后按当前窗口
                 # 采集滚动事实/origin 判定，输出 SCROLL_CANDIDATES_JSON；
                 # 零置前/零导航/零填稿，不含正文/Name/线程 ID/路径
      uia_smoke --discover-markers <raw1.json> [<raw2.json> ...]
                 # 纯离线：从正式历史反查角色/装饰标记候选（无 Codex/无 COM）
      uia_smoke --preflight-current-a <wait秒>
                 # 只读「当前 A」发送前预检（零领票/零置前/零导航/零填稿/
                 # 零 Invoke）；只读本机批准范围与当前前台官方 Codex 窗口，
                 # 需要 TUVIS_CODEX_UIA_READ_PROBE=1 且 TUVIS_CODEX_UIA_THREADS
                 # 给出有序 A/B；报告的 sendable 另需官方 Codex 已在前台且
                 # 生产结构档案可用，否则 exit 1
      uia_smoke --production-preflight --challenge <32hex>
                 --expect-build <32hex> --expect-source <64hex>
                 --expect-manifest-sha256 <64hex> --expect-package <family:version>
                 --expect-scope <64hex> [--wait-secs <5..300>]
                 # 限定派发前的生产只读预检（零领票/零置前/零导航/零填稿/
                 # 零 Invoke/零账本写）。**批准只接受本次显式专用变量**
                 # TUVIS_CODEX_UIA_APPROVAL_MODE=read-only、
                 # TUVIS_CODEX_UIA_APPROVAL_CHALLENGE=<--challenge 同值>、
                 # TUVIS_CODEX_UIA_APPROVAL_THREADS=<有序 A,B>；继承的
                 # TUVIS_CODEX_UIA_READ_PROBE / _THREADS / _SEND 一律拒绝。
                 # stdout 恰好一条 PRODUCTION_PREFLIGHT_ENVELOPE_JSON: {{...}}
                 # （严格字段集，含 approvalMode/approvalBindingDigest 与
                 # hostRecheckForeground）；六布尔全真 + 实际包族/精确版本 +
                 # 宿主返回前重证（摘要/窗口代际一致且仍在前台）才 exit 0。
                 # 参数/环境错误 exit 2；现场拒绝 exit 1。失败码见 stderr
                 # production_preflight_*。只记录脱敏摘要，不含路径/正文/账号
      uia_smoke --host-recheck --challenge <32hex> --expect-scope <64hex>
                 # 派发点独立短只读宿主复核（零置前/零导航/零填稿/零 Invoke）：
                 # 只重取当前官方前台窗口凭据与前台判定，stdout 恰好一条
                 # HOST_RECHECK_JSON: {{...}}（schema/approvalMode/
                 # approvalBindingDigest/hostBindingDigest/hostWindowGeneration/
                 # foreground/observedAtUnixMs/uiaSmokeSha256）；批准变量与
                 # --production-preflight 相同且同样拒绝继承探针变量。
      uia_smoke --analyze-ab-structure <输入json> [--report <输出json>]
                                        # 四帧结构档案离线复算（无 Codex/无 COM）
prove-thread / prove-tail / content-structure / scroll-candidates / capture-raw / preflight-current-a 均不写桌面草稿；discover-markers 为纯离线。W4 写入验收必须由候选服务宿主协调，本工具不提供填稿或清稿。"
        );
        return std::process::ExitCode::SUCCESS;
    }
    // 离线回放必须**先于** provider/COM 初始化：无 Codex、无 UIA 初始化即可
    // 读取导出文件，原样运行生产投影、分类与线程对位。
    if matches!(mode.as_deref(), Some("--replay-raw")) {
        return replay_raw_structure();
    }
    // 旧版脱敏 ContentTailObservation 回放同样不触桌面。
    if matches!(mode.as_deref(), Some("--replay-structure")) {
        return replay_legacy_structure();
    }
    // 四帧结构档案离线复算：必须在 provider/COM 初始化之前处理。
    // 只读结构/计数/token 摘要，不读正文、不启动 Codex、不触桌面。
    if matches!(mode.as_deref(), Some("--analyze-ab-structure")) {
        return analyze_ab_structure_command();
    }
    // 历史反查标记发现：纯离线函数，必须在 provider/COM 初始化之前处理。
    // 只读正式历史与结构摘要，不启动 Codex、不触桌面、不写文件。
    if matches!(mode.as_deref(), Some("--discover-markers")) {
        return discover_markers_command();
    }
    // 同一文件的正式矩阵校验：只读原始 RawFrameBundle，不生成/改写任何帧文件；
    // 同样必须在 provider/COM 初始化之前处理。
    if matches!(mode.as_deref(), Some("--verify-matrix")) {
        return verify_matrix_command();
    }
    // 同源正式证据：离线读取新采集的 RawFrameBundle，用外部 profile 严格绑定
    // 整份文件字节，并现算角色/历史/夹读结论；同样不初始化 provider/COM。
    if matches!(mode.as_deref(), Some("--verify-same-source")) {
        return verify_same_source_command();
    }
    // T6-W1 限定准入与单帧组装/档案登记都是纯离线操作：不初始化 provider/COM，
    // 不读正文、不触桌面。
    if matches!(mode.as_deref(), Some("--assemble-raw")) {
        return assemble_raw_command();
    }
    if matches!(mode.as_deref(), Some("--verify-t6-w1")) {
        return verify_t6_w1_command();
    }
    if matches!(mode.as_deref(), Some("--register-profile")) {
        return register_profile_command();
    }
    if matches!(mode.as_deref(), Some("--profile-status")) {
        return profile_status_command();
    }
    if matches!(mode.as_deref(), Some("--prove-tail" | "--prove-thread")) {
        let Some(thread_id) = std::env::args().nth(3).filter(|id| !id.is_empty()) else {
            eprintln!("UIA_BLOCKED missing_thread_id");
            return std::process::ExitCode::FAILURE;
        };
        // 审批失败时不能创建 provider 或接触桌面。
        if !multi_agents_manager_lib::remote::codex_uia_scope::allows_target(&thread_id) {
            eprintln!("UIA_BLOCKED thread_not_approved");
            return std::process::ExitCode::FAILURE;
        }
        if let Some(contrast) = std::env::args().nth(4) {
            if mode.as_deref() != Some("--prove-thread")
                || contrast == thread_id
                || !multi_agents_manager_lib::remote::codex_uia_scope::allows_target(&contrast)
                || std::env::args().nth(5).is_some()
            {
                eprintln!("UIA_BLOCKED invalid_or_unapproved_contrast");
                return std::process::ExitCode::FAILURE;
            }
        }
    }
    if matches!(mode.as_deref(), Some("--fill-only" | "--clear-only")) {
        eprintln!("UIA_BLOCKED w4_requires_candidate_host");
        return std::process::ExitCode::FAILURE;
    }
    // 限定派发前的生产只读预检（P1-5）：参数校验先于任何 provider/COM 初始化；
    // 参数/环境错误 exit 2，现场拒绝 exit 1（能写出 envelope 时仍写出）。
    if mode.as_deref() == Some("--production-preflight") {
        let args = match parse_production_preflight_args() {
            Ok(args) => args,
            Err(code) => {
                eprintln!("{code}");
                eprintln!("usage: uia_smoke --production-preflight {PRODUCTION_PREFLIGHT_USAGE}");
                return std::process::ExitCode::from(2);
            }
        };
        let Ok(provider) = WindowsUiaRealProvider::new() else {
            eprintln!("{PREFLIGHT_CODE_FAILED}:provider_unavailable");
            return std::process::ExitCode::from(2);
        };
        return production_preflight_command(&provider, args);
    }
    // 派发点独立短只读宿主复核（P1-5 复审修复）：只重取前台窗口凭据与前台
    // 判定，批准变量校验与生产预检同源；不采样索引、不写 envelope 序列。
    if mode.as_deref() == Some("--host-recheck") {
        let args = match parse_host_recheck_args() {
            Ok(args) => args,
            Err(code) => {
                eprintln!("{code}");
                eprintln!("usage: uia_smoke --host-recheck {HOST_RECHECK_USAGE}");
                return std::process::ExitCode::from(2);
            }
        };
        let Ok(provider) = WindowsUiaRealProvider::new() else {
            eprintln!("{PREFLIGHT_CODE_FAILED}:provider_unavailable");
            return std::process::ExitCode::from(2);
        };
        return host_recheck_command(&provider, args);
    }
    let Ok(provider) = WindowsUiaRealProvider::new() else {
        eprintln!("UIA_BLOCKED provider_unavailable");
        return std::process::ExitCode::FAILURE;
    };
    // 只读「当前 A」生产预检：按有序 A/B 读取索引并采样当前窗口，零领票、
    // 零置前、零导航、零填稿、零 Invoke。必须在 provider 初始化之后分发。
    if mode.as_deref() == Some("--preflight-current-a") {
        return preflight_current_a_command(&provider);
    }
    // 诊断辅助：把唯一官方 Codex 主窗口按 F0 语义置前一次（最多一次
    // SetForegroundWindow + 回查），供后续只读探针立即采样。不深链、不填字、
    // 不提交、不切线程；已有前台时零调用。
    if mode.as_deref() == Some("--f0-once") {
        return match multi_agents_manager_lib::services::codex_desktop_uia_windows::real::f0_probe_once() {
            Ok(result) => {
                println!(
                    "F0_ONCE: alreadyForeground={} attempts={} waitedMs={} uiaNodes={} endForeground={}",
                    result.already_foreground,
                    result.attempts,
                    result.waited_ms,
                    result.uia_nodes,
                    result.end_foreground,
                );
                std::process::ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("F0_ONCE_BLOCKED {error:?}");
                std::process::ExitCode::FAILURE
            }
        };
    }
    // 只读后台树计数：诊断后台窗口为何 composer 不唯一（不含正文/身份值）。
    if mode.as_deref() == Some("--background-tree-facts") {
        match provider.probe_background_tree_facts() {
            Ok(facts) => println!(
                "BACKGROUND_TREE: nodes={} edits={} composer_edits={} send_buttons={} completed={}",
                facts.nodes, facts.edits, facts.composer_edits, facts.send_buttons, facts.completed,
            ),
            Err(error) => eprintln!("UIA_BLOCKED {error:?}"),
        }
        eprintln!("UIA_BLOCKED safe_thread_bound_fill_and_cleanup_unverified");
        return std::process::ExitCode::FAILURE;
    }
    // 只读后台采样：不要求前台，读 composer 草稿分类/附件/发送控件与
    // 审批/忙态/问答按钮计数；不写、不输出正文或身份原值。
    if mode.as_deref() == Some("--background-read-only") {
        match provider.probe_background_read_only() {
            Ok(probe) => println!(
                "BACKGROUND_READ_ONLY: document={} composer_len={} placeholder={} draft={:?} placeholder_name_matches_value={:?} attachment={:?} send={:?} busy={:?} approval={:?} question_buttons={}",
                probe.document_present,
                probe.value_len,
                probe.placeholder_layer as u8,
                probe.draft,
                probe.placeholder_name_matches_value,
                probe.attachment,
                probe.send_control,
                probe.busy,
                probe.approval,
                probe.question_buttons,
            ),
            Err(error) => eprintln!("UIA_BLOCKED {error:?}"),
        }
        eprintln!("UIA_BLOCKED safe_thread_bound_fill_and_cleanup_unverified");
        return std::process::ExitCode::FAILURE;
    }
    // 只读实例身份探针（后台窗口版）：不要求官方 Codex 在前台，仅读取当前
    // 桌面上官方 Codex 主窗口的 UIA 树。仅用于锁屏/前台受限诊断；不写。
    if mode.as_deref() == Some("--instance-identity-background") {
        match provider.probe_background_instance_identity(3) {
            Ok(probe) => println!(
                "INSTANCE_BACKGROUND: samples={} composer_runtime_backed={} composer_stable={} send_present={} send_runtime_backed={} send_stable={} busy={:?} pending={:?} attachment={:?}",
                probe.samples,
                probe.composer_runtime_backed,
                probe.composer_stable,
                probe.send_present,
                probe.send_runtime_backed,
                probe.send_stable,
                probe.busy,
                probe.pending,
                probe.attachment,
            ),
            Err(error) => eprintln!("UIA_BLOCKED {error:?}"),
        }
        eprintln!("UIA_BLOCKED safe_thread_bound_fill_and_cleanup_unverified");
        return std::process::ExitCode::FAILURE;
    }
    // 只读：composer 锚子树的 CSS 类名计数（诊断附件 chip；不含正文/文件名）。
    if mode.as_deref() == Some("--composer-classes") {
        let wait_secs = std::env::args()
            .nth(2)
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(180)
            .clamp(5, 300);
        let Some(_host) = wait_for_official_codex(std::time::Duration::from_secs(wait_secs)) else {
            eprintln!("UIA_BLOCKED codex_foreground_not_available_within_{wait_secs}s");
            return std::process::ExitCode::FAILURE;
        };
        match provider.probe_composer_classes() {
            Ok(classes) => {
                let text = classes
                    .iter()
                    .take(80)
                    .map(|(name, count)| format!("{name}={count}"))
                    .collect::<Vec<_>>()
                    .join("; ");
                println!("COMPOSER_CLASSES: {text}");
            }
            Err(error) => eprintln!("UIA_BLOCKED {error:?}"),
        }
        eprintln!("UIA_BLOCKED safe_thread_bound_fill_and_cleanup_unverified");
        return std::process::ExitCode::FAILURE;
    }
    // 只读前台状态信号探针（Task 5：busy / 待批准 / 附件）。等官方 Codex 回前台
    // 后统计按钮白名单与 composer 子节点，只输出布尔/计数，不输出按钮原文/正文。
    if mode.as_deref() == Some("--state-signals") {
        let wait_secs = std::env::args()
            .nth(2)
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(180)
            .clamp(5, 300);
        let Some(_host) = wait_for_official_codex(std::time::Duration::from_secs(wait_secs)) else {
            eprintln!("UIA_BLOCKED codex_foreground_not_available_within_{wait_secs}s");
            return std::process::ExitCode::FAILURE;
        };
        match provider.probe_foreground_signals() {
            Ok(s) => println!(
                "STATE_SIGNALS: nodes={} edits={} composer_edits={} placeholder_children={} other_children={} send={} stop={} approval={} question={} buttons={} unknown={} named_buttons={} skip_buttons={} send_named={} question_text_hits={} question_text_problem={} question_text_custom={} question_text_options={} short_buttons={} value_len={} placeholder={} document={}",
                s.nodes,
                s.edits,
                s.composer_edits,
                s.placeholder_children,
                s.other_children,
                s.send_present,
                s.stop_present,
                s.approval_present,
                s.question_present,
                s.buttons_total,
                s.buttons_unknown,
                s.named_buttons,
                s.skip_buttons,
                s.send_named,
                s.question_text_hits,
                s.question_text_problem,
                s.question_text_custom,
                s.question_text_options,
                s.short_button_names,
                s.value_len,
                s.placeholder_layer,
                s.document_present,
            ),
            Err(error) => eprintln!("UIA_BLOCKED {error:?}"),
        }
        eprintln!("UIA_BLOCKED safe_thread_bound_fill_and_cleanup_unverified");
        return std::process::ExitCode::FAILURE;
    }
    // 纯索引诊断（不接触桌面）：统计直读 rollout 的可见指纹量。
    if mode.as_deref() == Some("--index-facts") {
        let index = read_index();
        let records_with_messages = index
            .records
            .iter()
            .filter(|record| !record.formal_messages.is_empty())
            .count();
        let max_msgs = index
            .records
            .iter()
            .map(|record| record.formal_messages.len())
            .max()
            .unwrap_or(0);
        let suffix6_uauaua = index
            .records
            .iter()
            .filter(|record| {
                let messages = &record.formal_messages;
                messages.len() >= 6
                    && messages[messages.len() - 6..]
                        .iter()
                        .map(|fp| match fp.role {
                            ContentRole::User => 'U',
                            ContentRole::Assistant => 'A',
                        })
                        .collect::<String>()
                        == "UAUAUA"
            })
            .count();
        println!(
            "INDEX_FACTS: records={} complete={} reliable={} unreadable={} records_with_messages={} max_msgs={} suffix6_uauaua={}",
            index.records.len(),
            index.completeness.is_complete(),
            index.same_title_count_reliable,
            index.unreadable_same_title,
            records_with_messages,
            max_msgs,
            suffix6_uauaua,
        );
        return std::process::ExitCode::SUCCESS;
    }
    // 只读内容长度诊断（不输出正文）：定位 UIA 渲染文本与历史文本的长度差异。
    if mode.as_deref() == Some("--content-lengths") {
        let wait_secs = std::env::args()
            .nth(2)
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(30)
            .clamp(5, 300);
        let Some(_host) = wait_for_official_codex(std::time::Duration::from_secs(wait_secs)) else {
            eprintln!("UIA_BLOCKED codex_foreground_not_available_within_{wait_secs}s");
            return std::process::ExitCode::FAILURE;
        };
        let Some(host) = live_host_from_process() else {
            eprintln!("UIA_BLOCKED foreground_host_unavailable");
            return std::process::ExitCode::FAILURE;
        };
        let approved = ApprovedWindow {
            host,
            window_generation: 1,
        };
        match provider.probe_content_texts(&approved) {
            Ok(messages) => {
                let roles: String = messages
                    .iter()
                    .map(|(role, _)| match role {
                        ContentRole::User => 'U',
                        ContentRole::Assistant => 'A',
                    })
                    .collect();
                let lengths = messages
                    .iter()
                    .map(|(_, text)| {
                        multi_agents_manager_lib::services::codex_desktop_uia_proof::normalize_uia_visible_text(text)
                            .chars()
                            .count()
                            .to_string()
                    })
                    .collect::<Vec<_>>()
                    .join(",");
                println!(
                    "CONTENT_LENGTHS: msgs={} roles={} lengths={}",
                    messages.len(),
                    roles,
                    lengths
                );
            }
            Err(error) => eprintln!("UIA_BLOCKED {error:?}"),
        }
        eprintln!("UIA_BLOCKED safe_thread_bound_fill_and_cleanup_unverified");
        return std::process::ExitCode::FAILURE;
    }
    // 临时本地诊断：只输出最后一条归一化正文，不落盘。用于定位 UIA 与历史
    // 的逐字差异，诊断完即移除。
    // 一次性脱敏诊断落盘：只写角色、归一化长度与摘要，不落正文（架构裁决 C4）。
    if mode.as_deref() == Some("--dump-content") {
        let wait_secs = std::env::args()
            .nth(2)
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(30)
            .clamp(5, 300);
        let Some(_host) = wait_for_official_codex(std::time::Duration::from_secs(wait_secs)) else {
            eprintln!("UIA_BLOCKED codex_foreground_not_available_within_{wait_secs}s");
            return std::process::ExitCode::FAILURE;
        };
        let Some(host) = live_host_from_process() else {
            eprintln!("UIA_BLOCKED foreground_host_unavailable");
            return std::process::ExitCode::FAILURE;
        };
        let approved = ApprovedWindow {
            host,
            window_generation: 1,
        };
        match provider.probe_content_texts(&approved) {
            Ok(messages) => {
                let payload: Vec<serde_json::Value> = messages
                    .iter()
                    .map(|(role, text)| {
                        let normalized = multi_agents_manager_lib::services::codex_desktop_uia_proof::normalize_uia_visible_text(text);
                        serde_json::json!({
                            "role": match role {
                                ContentRole::User => "U",
                                ContentRole::Assistant => "A",
                            },
                            "normalizedLen": normalized.chars().count(),
                            "digest": multi_agents_manager_lib::services::codex_desktop_uia_proof::NonBlankDigest::of_uia_visible_text(text)
                                .map(|digest| digest.as_hex()),
                        })
                    })
                    .collect();
                let path = "target/uia-content-facts.json";
                match serde_json::to_string_pretty(&payload)
                    .ok()
                    .and_then(|json| std::fs::write(path, json).ok())
                {
                    Some(()) => println!("CONTENT_FACTS: msgs={} file={path}", messages.len()),
                    None => eprintln!("CONTENT_FACTS_FAILED write"),
                }
            }
            Err(error) => eprintln!("UIA_BLOCKED {error:?}"),
        }
        return std::process::ExitCode::FAILURE;
    }
    // 只读结构诊断：从同一活体 Document 提取节点层结构，跑生产同一分类器，
    // 输出类型/局部关系/顺序/计数/摘要，不落正文。完整线程证明未过也能用。
    if mode.as_deref() == Some("--content-structure") {
        let wait_secs = std::env::args()
            .nth(2)
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(30)
            .clamp(5, 300);
        let Some(_host) = wait_for_official_codex(std::time::Duration::from_secs(wait_secs)) else {
            eprintln!("UIA_BLOCKED codex_foreground_not_available_within_{wait_secs}s");
            return std::process::ExitCode::FAILURE;
        };
        let Some(host) = live_host_from_process() else {
            eprintln!("UIA_BLOCKED foreground_host_unavailable");
            return std::process::ExitCode::FAILURE;
        };
        let approved = ApprovedWindow {
            host,
            window_generation: 1,
        };
        match provider.probe_content_structure(&approved) {
            Ok(probe) => {
                println!(
                    "CONTENT_STRUCTURE: {}",
                    content_structure_line(&probe.observation, &probe.verdict)
                );
                if !probe.marker_candidates.is_empty() {
                    println!(
                        "MARKER_CANDIDATES: {}",
                        marker_candidates_line(&probe.marker_candidates)
                    );
                }
            }
            Err(error) => eprintln!("UIA_BLOCKED {error:?}"),
        }
        eprintln!("UIA_BLOCKED safe_thread_bound_fill_and_cleanup_unverified");
        return std::process::ExitCode::FAILURE;
    }
    // 双 UI scope root 只读诊断：等官方 Codex 前台后按当前窗口采样滚动事实，
    // 供档案 ui_variant 判定取证。零置前、零导航、零填稿、零 Invoke。
    if mode.as_deref() == Some("--scroll-candidates") {
        return scroll_candidates_command(&provider);
    }
    // 原始帧采集：在 profile 匹配、正文子树过滤和列表选择之前导出有界帧。
    // 只读；不要求线程证明通过；导出成功允许语义未知。
    if mode.as_deref() == Some("--capture-raw") {
        return capture_raw_structure(&provider);
    }
    // 结构样本离线回放已前移到 provider 初始化之前（见 main 开头）。
    if let Some(proof_mode @ ("--prove-tail" | "--prove-thread")) = mode.as_deref() {
        let wait_secs = std::env::args()
            .nth(2)
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(30)
            .clamp(5, 300);
        let thread_id = std::env::args().nth(3).expect("线程 ID 已在入口校验");
        let contrast = std::env::args().nth(4);
        let tag = if proof_mode == "--prove-tail" {
            "PROVE_TAIL"
        } else {
            "PROVE_THREAD"
        };
        let Some(waited_host) = wait_for_official_codex(Duration::from_secs(wait_secs)) else {
            eprintln!("UIA_BLOCKED codex_foreground_not_available_within_{wait_secs}s");
            return std::process::ExitCode::FAILURE;
        };
        let deadline = Instant::now() + PROOF_BUDGET;
        // 与生产发送相同：先独立定位官方唯一窗口，不用采样帧自证窗口代际。
        let approved = match provider.locate_host_window() {
            Ok(approved) if approved.host == waited_host => approved,
            _ => {
                eprintln!("{tag}: verified=false stage=window code=host_unavailable_or_changed");
                return std::process::ExitCode::FAILURE;
            }
        };
        let evidence = collect_proof(
            &approved,
            &thread_id,
            contrast.as_deref(),
            deadline,
            read_index,
            || {
                provider
                    .sample_window(&approved)
                    .map(|obs| obs.sample)
                    .map_err(|_| "sample_unavailable")
            },
        );
        let (frame, index, binding, contrast_code) = match evidence {
            Ok(evidence) => evidence,
            Err((stage, code)) => {
                // 完整证明失败时仍采集结构原因：只读、脱敏、不授权写入。
                match provider.probe_content_structure(&approved) {
                    Ok(ContentStructureProbe {
                        observation,
                        verdict,
                        ..
                    }) => println!(
                        "CONTENT_STRUCTURE: {}",
                        content_structure_line(&observation, &verdict)
                    ),
                    Err(error) => println!("CONTENT_STRUCTURE: unavailable={error:?}"),
                }
                eprintln!("{tag}: verified=false stage={stage} code={code}");
                return std::process::ExitCode::FAILURE;
            }
        };
        if !matches!(
            provider.foreground_check(&approved),
            Ok(ForegroundCheck::AlreadyForeground)
        ) || Instant::now() >= deadline
        {
            eprintln!(
                "{tag}: verified=false stage=freshness code=window_changed_or_budget_exhausted"
            );
            return std::process::ExitCode::FAILURE;
        }
        if proof_mode == "--prove-thread" {
            println!(
                "PROVE_THREAD: verified=true contrast={contrast_code} window_generation={}",
                frame.window_generation
            );
            return std::process::ExitCode::SUCCESS;
        }
        let observed = &frame.content_fingerprints;
        let observed_roles: String = observed
            .iter()
            .map(|fp| match fp.role {
                ContentRole::User => 'U',
                ContentRole::Assistant => 'A',
            })
            .collect();
        // 粗候选数和后缀长度只供诊断，不能替代完整生产判据或影响退出码。
        let candidates = count_tail_candidates(&index, observed);
        let role_candidates = index
            .records
            .iter()
            .filter(|record| role_suffix_matches(record, observed))
            .count();
        let best_exact = index
            .records
            .iter()
            .map(|record| longest_exact_suffix(record, observed))
            .max()
            .unwrap_or(0);
        println!(
            "PROVE_TAIL: verified=true window_generation={} content_msgs={} index_records={} observed_roles={} binding_seq={} tail_candidates={} role_suffix_candidates={} best_exact_suffix={}",
            frame.window_generation,
            observed.len(),
            index.records.len(),
            observed_roles,
            binding.observation_seq,
            candidates,
            role_candidates,
            best_exact,
        );
        return std::process::ExitCode::SUCCESS;
    }
    // 只读实例身份探针：终端命令会抢焦点，先等用户切回官方 Codex（默认 20s，
    // 可用第二个参数覆盖，便于人在场时给足切换时间），再连续采样。
    // 不输出任何 RuntimeId 原始值/正文/路径。
    if mode.as_deref() == Some("--instance-identity") {
        let wait_secs = std::env::args()
            .nth(2)
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(20)
            .clamp(5, 300);
        let Some(host) = wait_for_official_codex(std::time::Duration::from_secs(wait_secs)) else {
            eprintln!("UIA_BLOCKED codex_foreground_not_available_within_{wait_secs}s");
            return std::process::ExitCode::FAILURE;
        };
        let approved = ApprovedWindow {
            host,
            window_generation: 1,
        };
        match provider.probe_instance_identity(&approved, 3) {
            Ok(probe) => println!(
                "INSTANCE: samples={} composer_runtime_backed={} composer_stable={} send_present={} send_runtime_backed={} send_stable={} busy={:?} pending={:?} attachment={:?}",
                probe.samples,
                probe.composer_runtime_backed,
                probe.composer_stable,
                probe.send_present,
                probe.send_runtime_backed,
                probe.send_stable,
                probe.busy,
                probe.pending,
                probe.attachment,
            ),
            Err(error) => eprintln!("UIA_BLOCKED {error:?}"),
        }
        eprintln!("UIA_BLOCKED safe_thread_bound_fill_and_cleanup_unverified");
        return std::process::ExitCode::FAILURE;
    }
    // 只读采样入口：等待用户切回官方 Codex 后采一帧，输出空稿/附件/忙态/待处理
    // 与草稿分类字段；不做任何写入。
    if mode.as_deref() == Some("--read-only") {
        let wait_secs = std::env::args()
            .nth(2)
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(180)
            .clamp(5, 300);
        let Some(_) = wait_for_official_codex(std::time::Duration::from_secs(wait_secs)) else {
            eprintln!("UIA_BLOCKED codex_foreground_not_available_within_{wait_secs}s");
            return std::process::ExitCode::FAILURE;
        };
        let Some(host) = live_host_from_process() else {
            eprintln!("UIA_BLOCKED foreground_host_unavailable");
            return std::process::ExitCode::FAILURE;
        };
        let approved = ApprovedWindow {
            host,
            window_generation: 1,
        };
        match provider.sample_window(&approved) {
            Ok(observation) => report("READ_ONLY", &observation),
            Err(error) => eprintln!("UIA_BLOCKED {error:?}"),
        }
        eprintln!("UIA_BLOCKED safe_thread_bound_fill_and_cleanup_unverified");
        return std::process::ExitCode::FAILURE;
    }
    let Some(host) = live_host_from_process() else {
        eprintln!("UIA_BLOCKED foreground_host_unavailable");
        return std::process::ExitCode::FAILURE;
    };
    let approved = ApprovedWindow {
        host,
        window_generation: 1,
    };
    // 只输出精确相等与否，绝不输出 UIA 正文。无参数仍采普通只读基线。
    let expected = match mode.as_deref() {
        None => None,
        Some("--compare-placeholder") => Some("使用 ChatGPT Work"),
        Some("--compare-test-draft") => Some("UIA-DRAFT-TEST"),
        Some(_) => {
            eprintln!("UIA_BLOCKED invalid_read_only_probe_option");
            return std::process::ExitCode::FAILURE;
        }
    };
    let observed = match expected {
        Some(text) => provider.sample_window_expecting(&approved, text),
        None => provider.sample_window(&approved),
    };
    match observed {
        Ok(observation) => {
            report("READ_ONLY", &observation);
            if expected.is_some() {
                println!(
                    "expected_value_matches={}",
                    observation.composer.value_is_expected
                );
            }
        }
        Err(error) => eprintln!("UIA_BLOCKED {error:?}"),
    }
    eprintln!("UIA_BLOCKED safe_thread_bound_fill_and_cleanup_unverified");
    std::process::ExitCode::FAILURE
}

/// 原始帧采集命令：只读、有界、脱敏落盘。
///
/// 参数：`--capture-raw <wait秒> <输出json路径> --alias <safe> --seq <n>
/// --expect any|proven|rejected (--target <safe> | --no-target) [--profile <json>]`。
///
/// `--alias` / `--seq` / `--expect` 与 target 绑定（显式别名或显式不绑定）均为
/// 必填；不再有默认 alias A / 固定 seq 1。导出物只含别名、摘要与代际，不含
/// 窗口标题、任意 Name/ARIA 全串、RuntimeId 原值、真实线程 ID、用户路径或 PID。
///
/// 本命令**不接受** `--expect-package`：现场包族/精确版本只按实际前台宿主
/// 记录（读不到即拒绝采集），精确包身份由 `--assemble-raw` / `--verify-t6-w1`
/// 的 `--expect-package` 核对。`--profile` 可省略（或给空档案）：空档案只导出
/// 原始帧与结构候选诊断，规则可离线确定后再组装/登记。输出必须是尚不存在的
/// 新文件，绝不覆盖既有证据。
#[derive(Debug)]
struct RawCaptureArgs {
    wait_secs: u64,
    output: String,
    frame_alias: String,
    seq: u64,
    expectation: RawFrameExpectation,
    target_alias: Option<String>,
    profile_path: Option<String>,
}

fn parse_raw_capture_args() -> Result<RawCaptureArgs, &'static str> {
    use multi_agents_manager_lib::services::codex_desktop_uia_proof::is_safe_frame_alias;
    let wait_secs = std::env::args()
        .nth(2)
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(30)
        .clamp(5, 300);
    let output = std::env::args()
        .nth(3)
        .filter(|path| !path.is_empty())
        .ok_or("missing_raw_capture_output_path")?;
    let mut frame_alias: Option<String> = None;
    let mut seq: Option<u64> = None;
    let mut expectation: Option<RawFrameExpectation> = None;
    let mut target_alias: Option<Option<String>> = None;
    let mut profile_path: Option<String> = None;
    let mut index = 4;
    while let Some(flag) = std::env::args().nth(index) {
        index += 1;
        match flag.as_str() {
            "--alias" => {
                let Some(alias) = std::env::args().nth(index) else {
                    return Err("missing_raw_capture_alias");
                };
                if !is_safe_frame_alias(&alias) {
                    return Err("invalid_raw_capture_alias");
                }
                frame_alias = Some(alias);
                index += 1;
            }
            "--seq" => {
                let Some(value) = std::env::args().nth(index) else {
                    return Err("missing_raw_capture_seq");
                };
                let Ok(seq_value) = value.parse::<u64>() else {
                    return Err("invalid_raw_capture_seq");
                };
                if seq_value == 0 {
                    return Err("invalid_raw_capture_seq");
                }
                seq = Some(seq_value);
                index += 1;
            }
            "--expect" => {
                expectation = Some(match std::env::args().nth(index).as_deref() {
                    Some("any") => RawFrameExpectation::Any,
                    Some("proven") => RawFrameExpectation::Proven,
                    Some("rejected") => RawFrameExpectation::Rejected,
                    _ => return Err("invalid_raw_capture_expectation"),
                });
                index += 1;
            }
            "--target" => {
                let Some(alias) = std::env::args().nth(index) else {
                    return Err("missing_raw_capture_target");
                };
                if !is_safe_frame_alias(&alias) {
                    return Err("invalid_raw_capture_target");
                }
                target_alias = Some(Some(alias));
                index += 1;
            }
            "--no-target" => {
                target_alias = Some(None);
            }
            "--profile" => {
                let Some(path) = std::env::args().nth(index).filter(|path| !path.is_empty()) else {
                    return Err("missing_raw_capture_profile_path");
                };
                profile_path = Some(path);
                index += 1;
            }
            _ => return Err("invalid_raw_capture_option"),
        }
    }
    let frame_alias = frame_alias.ok_or("missing_raw_capture_alias")?;
    let seq = seq.ok_or("missing_raw_capture_seq")?;
    let expectation = expectation.ok_or("missing_raw_capture_expectation")?;
    let target_alias = target_alias.ok_or("missing_raw_capture_target")?;
    Ok(RawCaptureArgs {
        wait_secs,
        output,
        frame_alias,
        seq,
        expectation,
        target_alias,
        profile_path,
    })
}

fn capture_raw_structure(provider: &WindowsUiaRealProvider) -> std::process::ExitCode {
    let args = match parse_raw_capture_args() {
        Ok(args) => args,
        Err(code) => {
            eprintln!("UIA_BLOCKED {code}");
            return std::process::ExitCode::FAILURE;
        }
    };
    // 输出是原始证据：先拒绝既有路径，任何采集/桌面动作之前就失败。
    if output_already_exists(&args.output) {
        eprintln!("RAW_CAPTURE_FAILED reason=output_exists");
        return std::process::ExitCode::FAILURE;
    }
    // 只读工具使用独立的**本机**批准范围：不依赖候选进程 `STARTUP_SCOPE`，
    // 也不需要手机票据。`TUVIS_CODEX_UIA_READ_PROBE=1` + `TUVIS_CODEX_UIA_THREADS`
    // 两条既有测试线程共同构成批准；未配时拒绝运行（离线回放仍可用）。
    //
    // 这份名单同时也是索引读取的**打开白名单**：未批准行的 rollout 从不打开。
    let scope = match multi_agents_manager_lib::remote::codex_uia_scope::local_read_scope() {
        multi_agents_manager_lib::remote::codex_uia_scope::UiaScopePolicy::Active(scope) => scope,
        _ => {
            eprintln!("UIA_BLOCKED local_read_scope_missing");
            return std::process::ExitCode::FAILURE;
        }
    };
    let approved_threads = scope.threads.to_vec();
    let aliases: Vec<(String, String)> = vec![
        ("A".to_string(), approved_threads[0].clone()),
        ("B".to_string(), approved_threads[1].clone()),
    ];
    let Some(_host) = wait_for_official_codex(std::time::Duration::from_secs(args.wait_secs))
    else {
        eprintln!(
            "UIA_BLOCKED codex_foreground_not_available_within_{}s",
            args.wait_secs
        );
        return std::process::ExitCode::FAILURE;
    };
    // 使用真实枚举到的已验证窗口（含真实窗口代际），不能再用占位 `1`。
    // `capture_raw_structure_frame` 会再核对前台 HWND 的宿主与窗口代际一致。
    let approved = match provider.locate_host_window() {
        Ok(approved) => approved,
        Err(_) => {
            eprintln!("UIA_BLOCKED foreground_host_unavailable");
            return std::process::ExitCode::FAILURE;
        }
    };
    let host_pid = approved.host.pid;
    // 精确包身份先读；读不到不采集、不猜邻近版本。
    let capture_identity = match raw_capture_identity(host_pid, &scope.threads) {
        Ok(identity) => identity,
        Err(code) => {
            eprintln!("RAW_CAPTURE_FAILED reason={code}");
            return std::process::ExitCode::FAILURE;
        }
    };
    // 可选规则档案：先校验包族/版本绑定，再开始采集。
    let profile = match args.profile_path.as_deref() {
        Some(path) => {
            let raw_profile = match std::fs::read_to_string(path) {
                Ok(raw) => raw,
                Err(_) => {
                    eprintln!("RAW_CAPTURE_FAILED reason=raw_capture_profile_read_failed");
                    return std::process::ExitCode::FAILURE;
                }
            };
            let profile =
                match multi_agents_manager_lib::services::codex_desktop_uia_proof::parse_profile_declaration(
                    &raw_profile,
                ) {
                    Ok(profile) => profile,
                    Err(refusal) => {
                        eprintln!("RAW_CAPTURE_FAILED reason={}", refusal.code());
                        return std::process::ExitCode::FAILURE;
                    }
                };
            if let Err(refusal) =
                multi_agents_manager_lib::services::codex_desktop_uia_proof::bind_profile_to_capture(
                    &capture_identity,
                    &profile,
                    false,
                    None,
                )
            {
                eprintln!("RAW_CAPTURE_FAILED reason={}", refusal.code());
                return std::process::ExitCode::FAILURE;
            }
            profile
        }
        None => multi_agents_manager_lib::services::codex_desktop_uia_proof::RawProfileDeclaration::empty(),
    };

    // 正式历史夹读：采集前后各读一次索引/水位。两次读取都只打开批准 A/B 的
    // rollout；范围外候选只读索引元数据并在历史完整度里如实计数。
    let pre_history = read_raw_history_source(&approved_threads);
    let capture = match provider.capture_raw_structure_frame(&approved, args.seq) {
        Ok(capture) => capture,
        Err(error) => {
            eprintln!("RAW_CAPTURE_FAILED: reason={error:?}");
            eprintln!("UIA_BLOCKED safe_thread_bound_fill_and_cleanup_unverified");
            return std::process::ExitCode::FAILURE;
        }
    };
    let post_history = read_raw_history_source(&approved_threads);
    let (history, target_generation, history_diagnostics) = build_capture_history(
        &pre_history,
        &post_history,
        &aliases,
        args.target_alias.as_deref(),
    );

    let export_status = capture.status;
    let mut frame = capture.frame;
    frame.alias = args.frame_alias.clone();
    frame.seq = args.seq;
    frame.expectation = args.expectation;
    frame.target_alias = args.target_alias.clone();
    frame.formal_generation = target_generation;
    // 帧采集时刻与采集身份同源：绑定范围/工具的同一份身份也必须带时间，
    // 组装与复验才能证明四帧属于同一采集窗口。
    frame.captured_at_unix_ms = Some(capture_identity.exported_at_unix_ms);
    let mut bundle_diagnostics = history_diagnostics;
    if args.expectation == RawFrameExpectation::Any {
        // any 只供诊断，不能用于签收；回放也按非正式帧处理。
        bundle_diagnostics.push("capture_expectation_any_not_for_signoff".into());
        println!("RAW_CAPTURE_SIGNOFF: any_not_for_signoff");
    }
    let bundle = RawFrameBundle {
        schema: multi_agents_manager_lib::services::codex_desktop_uia_proof::RAW_FRAME_SCHEMA
            .to_string(),
        version: multi_agents_manager_lib::services::codex_desktop_uia_proof::RAW_FRAME_VERSION,
        export_status,
        capture: capture_identity,
        profile,
        frames: vec![frame],
        history,
        matrix: None,
        diagnostics: bundle_diagnostics,
    };
    let payload = match serde_json::to_string_pretty(&bundle) {
        Ok(payload) => payload,
        Err(_) => {
            eprintln!("RAW_CAPTURE_FAILED reason=serialize");
            return std::process::ExitCode::FAILURE;
        }
    };
    match write_new_output(&args.output, &payload) {
        Ok(()) => {
            let (observation, diagnostics) = project_raw_frame(&bundle.frames[0], &bundle.profile);
            let verdict = classify_content_tail(&observation);
            println!(
                "RAW_CAPTURE: status={} alias={} seq={} expectation={:?} target={} nodes={} verdict={} reasons={} file={}",
                bundle.export_status.code(),
                bundle.frames[0].alias,
                bundle.frames[0].seq,
                bundle.frames[0].expectation,
                bundle.frames[0].target_alias.as_deref().unwrap_or("unbound"),
                bundle.frames[0].nodes.len(),
                verdict.code(),
                diagnostics.reasons.join(","),
                args.output,
            );
            if !diagnostics.marker_candidates.is_empty() {
                println!(
                    "MARKER_CANDIDATES: {}",
                    marker_candidates_line(&diagnostics.marker_candidates)
                );
            }
            std::process::ExitCode::SUCCESS
        }
        Err(_) => {
            eprintln!("RAW_CAPTURE_FAILED reason=write");
            std::process::ExitCode::FAILURE
        }
    }
}

/// `--preflight-current-a <wait秒>`：当前 A 的**只读**发送前预检。
///
/// 复用生产预检函数 `preflight_current_a_readonly`：只按有序 A/B 读取索引
/// （范围外 rollout 零打开）并采样当前窗口，**零领票、零置前、零导航、零填稿、
/// 零 Invoke、零账本写入**。
///
/// 报告的 `sendable` 由本工具再叠加两项现场条件：官方 Codex 已在前台
/// （`foreground_check` 只读查询）与生产结构档案可用（`structure_profile_status`）。
/// `sendable=false` 时 exit 1，`true` 时 exit 0。输出只有脱敏计数与稳定码，
/// 不含线程 ID/标题/路径/正文。
fn preflight_current_a_command(provider: &WindowsUiaRealProvider) -> std::process::ExitCode {
    use multi_agents_manager_lib::remote::codex_uia_scope::{local_read_scope, UiaScopePolicy};
    use multi_agents_manager_lib::remote::codex_uia_send::preflight_current_a_readonly;
    use multi_agents_manager_lib::services::codex_desktop_uia_proof::CurrentThreadIdentityEvidence;
    use multi_agents_manager_lib::services::codex_desktop_uia_support::read_index_scoped;
    use multi_agents_manager_lib::services::codex_desktop_uia_windows::real::structure_profile_status;

    let wait_secs = std::env::args()
        .nth(2)
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(180)
        .clamp(5, 300);
    // 批准范围必须是恰好两条**有序** A/B；缺失/非法一律拒绝（不退回普通读取）。
    let scope = match local_read_scope() {
        UiaScopePolicy::Active(scope) => scope,
        _ => {
            eprintln!("UIA_BLOCKED local_read_scope_missing");
            return std::process::ExitCode::FAILURE;
        }
    };
    // 终端命令会抢焦点：有界等待用户切回官方 Codex（只读，不注入输入）。
    let Some(_host) = wait_for_official_codex(std::time::Duration::from_secs(wait_secs)) else {
        eprintln!("UIA_BLOCKED codex_foreground_not_available_within_{wait_secs}s");
        return std::process::ExitCode::FAILURE;
    };
    // 真实枚举到的已验证窗口（含真实窗口代际）：不置前、不导航。
    let approved = match provider.locate_host_window() {
        Ok(approved) => approved,
        Err(_) => {
            eprintln!("UIA_BLOCKED foreground_host_unavailable");
            return std::process::ExitCode::FAILURE;
        }
    };
    // 期望目标只从 scoped 索引取有序 A（`scope.threads[0]`）的记录；标题/cwd
    // 只转哈希，不输出原值。找不到就不猜、不继续。
    let scoped = read_index_scoped(&scope.threads);
    let expected = match scoped
        .index
        .records
        .iter()
        .find(|record| record.thread_id.as_str() == scope.threads[0].as_str())
        .and_then(expected_for_record)
    {
        Some(expected) => expected,
        None => {
            eprintln!("UIA_BLOCKED preflight_target_record_missing");
            return std::process::ExitCode::FAILURE;
        }
    };
    // 生产预检：证明层报告（不含前台/档案/空稿等现场条件）。
    let report = match preflight_current_a_readonly(
        provider,
        &approved,
        &expected,
        &scope.threads,
        CurrentThreadIdentityEvidence::NoneObserved,
    ) {
        Ok(report) => report,
        Err(error) => {
            eprintln!("UIA_BLOCKED preflight_failed:{error:?}");
            return std::process::ExitCode::FAILURE;
        }
    };
    // 现场条件由本工具现算，绝不从旧报告/本地记忆推断：
    // * `foreground`：批准窗口是否就是前台（只读查询，零置前）；
    // * `profileAvailable`：生产结构档案是否可用于当前包。
    let foreground = provider
        .foreground_check(&approved)
        .map(|check| check == ForegroundCheck::AlreadyForeground)
        .unwrap_or(false);
    let profile_available = structure_profile_status().available;
    let proof_sendable = report.sendable;
    let mut value = match serde_json::to_value(&report) {
        Ok(value) => value,
        Err(_) => {
            eprintln!("UIA_BLOCKED preflight_report_serialize_failed");
            return std::process::ExitCode::FAILURE;
        }
    };
    // 报告自带的 `sendable` 只是证明层结论；`proofSendable` 保留该值，顶层
    // `sendable` 覆盖成三条件同时成立的现场结论（任一不成立即 false）。
    let sendable = proof_sendable && foreground && profile_available;
    value["proofSendable"] = serde_json::Value::Bool(proof_sendable);
    value["foreground"] = serde_json::Value::Bool(foreground);
    value["profileAvailable"] = serde_json::Value::Bool(profile_available);
    value["sendable"] = serde_json::Value::Bool(sendable);
    match serde_json::to_string(&value) {
        Ok(json) => println!("CURRENT_A_PREFLIGHT_JSON: {json}"),
        Err(_) => {
            eprintln!("UIA_BLOCKED preflight_report_serialize_failed");
            return std::process::ExitCode::FAILURE;
        }
    }
    if sendable {
        std::process::ExitCode::SUCCESS
    } else {
        std::process::ExitCode::FAILURE
    }
}

// ---------------------------------------------------------------- P1-5 生产只读预检
//
// `--production-preflight --challenge <32hex> --expect-build <32hex>
//  --expect-source <64hex> --expect-manifest-sha256 <64hex>
//  --expect-package <family:version> --expect-scope <64hex> --wait-secs <5..300>`
//
// 与 `scripts/run-windows-uia-candidate.ps1` 的 v2 契约逐字绑定：stdout 恰好
// 一条 envelope，字段集严格等于 `$script:ProductionPreflightEnvelopeKeys`；
// 六布尔全真、实际包族/精确版本匹配、宿主返回前重证一致才 exit 0。
// 本工具只读：零领票、零置前、零导航、零填稿、零 Invoke、零账本写。
//
// 失败码约定（stderr，小写）：
//   * 参数/环境错误 → exit 2，码见 `PREFLIGHT_CODE_ARGUMENTS_INVALID` /
//     `_UNKNOWN_ARGUMENT` / `_SCOPE_MISSING` / `_TARGET_MISSING` / `_FAILED` /
//     `_FOREGROUND_TIMEOUT`（脚本按 `PRODUCTION_PREFLIGHT_*` 自行归因，
//     不解析这些细节）；
//   * 现场拒绝且能写出 envelope → exit 1，envelope 内六布尔/计数字段如实
//     反映拒绝原因，脚本按字段给出精确 `PRODUCTION_PREFLIGHT_*` 码。
const PRODUCTION_PREFLIGHT_USAGE: &str = "--challenge <32hex> --expect-build <32hex> --expect-source <64hex> --expect-manifest-sha256 <64hex> --expect-package <family:version> --expect-scope <64hex> [--wait-secs <5..300>]";
/// `--production-preflight` 的已校验参数。
///
/// 只保存脱敏摘要与包身份；challenge/expect-* 只参与绑定校验与回显，不写日志。
#[derive(Debug, Clone, PartialEq, Eq)]
struct ProductionPreflightArgs {
    challenge: String,
    expect_build: String,
    expect_source: String,
    expect_manifest_sha256: String,
    expect_package_family: String,
    expect_package_version: String,
    expect_scope: String,
    wait_secs: u64,
}

/// 解析 `--production-preflight` 的选项；任何缺值/重复/未知/形状不符都返回
/// 稳定失败码（调用方 exit 2，不碰桌面）。
fn parse_production_preflight_args() -> Result<ProductionPreflightArgs, &'static str> {
    parse_production_preflight_args_from(std::env::args().skip(2).collect())
}

/// 纯函数内核：便于无环境变异的合成测试。
fn parse_production_preflight_args_from(
    raw: Vec<String>,
) -> Result<ProductionPreflightArgs, &'static str> {
    let mut values: std::collections::HashMap<&'static str, String> =
        std::collections::HashMap::new();
    let allowed = [
        "--challenge",
        "--expect-build",
        "--expect-source",
        "--expect-manifest-sha256",
        "--expect-package",
        "--expect-scope",
        "--wait-secs",
    ];
    let mut index = 0usize;
    while index < raw.len() {
        let flag = raw[index].as_str();
        let Some(canonical) = allowed.iter().copied().find(|name| *name == flag) else {
            return Err(PREFLIGHT_CODE_UNKNOWN_ARGUMENT);
        };
        let Some(value) = raw.get(index + 1) else {
            return Err(PREFLIGHT_CODE_ARGUMENTS_INVALID);
        };
        if value.starts_with("--") || value.is_empty() {
            return Err(PREFLIGHT_CODE_ARGUMENTS_INVALID);
        }
        if values.insert(canonical, value.clone()).is_some() {
            return Err(PREFLIGHT_CODE_ARGUMENTS_INVALID);
        }
        index += 2;
    }
    let mut take = |name: &'static str| -> Result<String, &'static str> {
        values.remove(name).ok_or(PREFLIGHT_CODE_ARGUMENTS_INVALID)
    };
    let challenge = take("--challenge")?;
    if !is_canonical_hex(&challenge, PRODUCTION_PREFLIGHT_CHALLENGE_HEX_LEN) {
        return Err(PREFLIGHT_CODE_ARGUMENTS_INVALID);
    }
    let expect_build = take("--expect-build")?;
    if !is_canonical_hex(&expect_build, PRODUCTION_PREFLIGHT_BUILD_HEX_LEN) {
        return Err(PREFLIGHT_CODE_ARGUMENTS_INVALID);
    }
    let expect_source = take("--expect-source")?;
    let expect_manifest_sha256 = take("--expect-manifest-sha256")?;
    let expect_scope = take("--expect-scope")?;
    for digest in [&expect_source, &expect_manifest_sha256, &expect_scope] {
        if !is_canonical_hex(digest, PRODUCTION_PREFLIGHT_SHA256_HEX_LEN) {
            return Err(PREFLIGHT_CODE_ARGUMENTS_INVALID);
        }
    }
    let expect_package = take("--expect-package")?;
    let (family, version) = expect_package
        .split_once(':')
        .ok_or(PREFLIGHT_CODE_ARGUMENTS_INVALID)?;
    if !is_safe_package_family_token(family) || !is_safe_package_version_token(version) {
        return Err(PREFLIGHT_CODE_ARGUMENTS_INVALID);
    }
    // `--wait-secs` 可省略（默认 5 秒），给出时必须落在 5..=300。
    let wait_secs = match values.remove("--wait-secs") {
        Some(raw) => raw
            .parse::<u64>()
            .ok()
            .filter(|secs| (5..=300).contains(secs))
            .ok_or(PREFLIGHT_CODE_ARGUMENTS_INVALID)?,
        None => 5,
    };
    if !values.is_empty() {
        return Err(PREFLIGHT_CODE_ARGUMENTS_INVALID);
    }
    Ok(ProductionPreflightArgs {
        challenge,
        expect_build,
        expect_source,
        expect_manifest_sha256,
        expect_package_family: family.to_string(),
        expect_package_version: version.to_string(),
        expect_scope,
        wait_secs,
    })
}

/// 规范小写 hex（严格长度；不 trim、不折叠大小写）。
fn is_canonical_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

/// 包族 token：ASCII 字母/数字/点/下划线/连字符，非空且不含路径分隔符。
fn is_safe_package_family_token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

/// 精确版本：3–4 段纯数字（与 `is_safe_package_version` 同形，但不依赖库内
/// 私有常量，便于 envelope 解析自校验）。
fn is_safe_package_version_token(value: &str) -> bool {
    let parts: Vec<&str> = value.split('.').collect();
    (3..=4).contains(&parts.len())
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
}

/// 本机批准摘要：sha256("tuvis/uia-approval/v1" NUL challenge NUL A NUL B)。
///
/// 同一函数用于 envelope、派发点 host-recheck 与脚本侧独立算法；摘要只绑定
/// 本次 challenge 与有序 A/B，不含线程 ID 原文。
fn approval_binding_digest(challenge: &str, threads: &[String; 2]) -> String {
    let mut hash = Sha256::new();
    hash.update(b"tuvis/uia-approval/v1\0");
    hash.update(challenge.as_bytes());
    hash.update(b"\0");
    hash.update(threads[0].as_bytes());
    hash.update(b"\0");
    hash.update(threads[1].as_bytes());
    hash.finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// 校验"本次显式只读批准"专用变量：三个变量必须逐字给出，且不能与继承的
/// 通用探针变量并存。返回 (challenge, 有序 A/B)。
///
/// 这里**不**读 `TUVIS_CODEX_UIA_READ_PROBE` / `TUVIS_CODEX_UIA_THREADS`：
/// 继承环境不是授权；只认调用方为本次进程显式写入的批准三元组。
fn explicit_read_approval() -> Result<(String, [String; 2]), &'static str> {
    for name in INHERITED_PROBE_ENV {
        if std::env::var_os(name).is_some() {
            return Err(PREFLIGHT_CODE_SCOPE_MISSING);
        }
    }
    let mode = std::env::var(APPROVAL_ENV_MODE).map_err(|_| PREFLIGHT_CODE_SCOPE_MISSING)?;
    if mode != APPROVAL_MODE_READ_ONLY {
        return Err(PREFLIGHT_CODE_SCOPE_MISSING);
    }
    let challenge =
        std::env::var(APPROVAL_ENV_CHALLENGE).map_err(|_| PREFLIGHT_CODE_SCOPE_MISSING)?;
    if !is_canonical_hex(&challenge, PRODUCTION_PREFLIGHT_CHALLENGE_HEX_LEN) {
        return Err(PREFLIGHT_CODE_ARGUMENTS_INVALID);
    }
    let raw_threads =
        std::env::var(APPROVAL_ENV_THREADS).map_err(|_| PREFLIGHT_CODE_SCOPE_MISSING)?;
    let ids: Vec<String> = raw_threads.split(',').map(str::to_string).collect();
    if ids.len() != 2 {
        return Err(PREFLIGHT_CODE_SCOPE_MISSING);
    }
    let canonical = |id: &str| {
        id.len() == 36
            && id.bytes().enumerate().all(|(index, byte)| {
                if matches!(index, 8 | 13 | 18 | 23) {
                    byte == b'-'
                } else {
                    byte.is_ascii_digit() || matches!(byte, b'a'..=b'f')
                }
            })
    };
    if !canonical(&ids[0]) || !canonical(&ids[1]) || ids[0] == ids[1] {
        return Err(PREFLIGHT_CODE_SCOPE_MISSING);
    }
    let threads = [ids[0].clone(), ids[1].clone()];
    Ok((challenge, threads))
}

/// 派发点独立短只读宿主复核参数（`--host-recheck`）。
///
/// 解析阶段已把 challenge 与有序 A/B 收进 approvalBindingDigest；这里只保留
/// 需要回显的绑定摘要（不再留存线程原文）。
#[derive(Debug, Clone, PartialEq, Eq)]
struct HostRecheckArgs {
    approval_binding_digest: String,
}

const HOST_RECHECK_USAGE: &str =
    "--challenge <32hex> --expect-scope <64hex> [--wait-secs <5..300>]";

/// 解析 `--host-recheck` 参数并绑定显式批准。任何继承探针变量都会拒绝。
fn parse_host_recheck_args() -> Result<HostRecheckArgs, &'static str> {
    let raw: Vec<String> = std::env::args().skip(2).collect();
    let allowed = ["--challenge", "--expect-scope", "--wait-secs"];
    let mut values: std::collections::HashMap<&'static str, String> =
        std::collections::HashMap::new();
    let mut index = 0usize;
    while index < raw.len() {
        let flag = raw[index].as_str();
        let Some(canonical) = allowed.iter().copied().find(|name| *name == flag) else {
            return Err(PREFLIGHT_CODE_UNKNOWN_ARGUMENT);
        };
        let Some(value) = raw.get(index + 1) else {
            return Err(PREFLIGHT_CODE_ARGUMENTS_INVALID);
        };
        if value.starts_with("--") || value.is_empty() {
            return Err(PREFLIGHT_CODE_ARGUMENTS_INVALID);
        }
        if values.insert(canonical, value.clone()).is_some() {
            return Err(PREFLIGHT_CODE_ARGUMENTS_INVALID);
        }
        index += 2;
    }
    let challenge = values
        .remove("--challenge")
        .ok_or(PREFLIGHT_CODE_ARGUMENTS_INVALID)?;
    if !is_canonical_hex(&challenge, PRODUCTION_PREFLIGHT_CHALLENGE_HEX_LEN) {
        return Err(PREFLIGHT_CODE_ARGUMENTS_INVALID);
    }
    let expect_scope = values
        .remove("--expect-scope")
        .ok_or(PREFLIGHT_CODE_ARGUMENTS_INVALID)?;
    if !is_canonical_hex(&expect_scope, PRODUCTION_PREFLIGHT_SHA256_HEX_LEN) {
        return Err(PREFLIGHT_CODE_ARGUMENTS_INVALID);
    }
    if let Some(raw_wait) = values.remove("--wait-secs") {
        raw_wait
            .parse::<u64>()
            .ok()
            .filter(|secs| (5..=300).contains(secs))
            .ok_or(PREFLIGHT_CODE_ARGUMENTS_INVALID)?;
    }
    if !values.is_empty() {
        return Err(PREFLIGHT_CODE_ARGUMENTS_INVALID);
    }
    let (approved_challenge, threads) = explicit_read_approval()?;
    if approved_challenge != challenge {
        return Err(PREFLIGHT_CODE_ARGUMENTS_INVALID);
    }
    let scope =
        multi_agents_manager_lib::services::codex_desktop_uia_proof::scope_binding_digest(&threads);
    if scope != expect_scope {
        return Err(PREFLIGHT_CODE_ARGUMENTS_INVALID);
    }
    let digest = approval_binding_digest(&challenge, &threads);
    Ok(HostRecheckArgs {
        approval_binding_digest: digest,
    })
}

/// 一次预检采样的原始现场事实（合成测试可注入；生产由真实 provider 现算）。
///
/// 只含脱敏摘要/布尔/计数；不含路径、正文、账号、线程 ID 原文。
#[derive(Debug, Clone, PartialEq, Eq)]
struct ProductionPreflightSnapshot {
    /// 证明层报告（`CurrentAPreflightReport`；字段全部脱敏）。
    report: CurrentAPreflightReport,
    /// 实际前台官方宿主包族/精确版本（读不到为 None）。
    package_family: Option<String>,
    package_version: Option<String>,
    /// 批准窗口是否就是前台（只读查询）。
    foreground: bool,
    /// 生产结构档案是否可用（`structure_profile_status().available`）。
    profile_available: bool,
    /// 实际装配档案的包族/精确版本/规则摘要（来自 `structure_profile_status`）。
    profile_package_family: String,
    profile_package_version: String,
    profile_rule_digest: String,
    /// 宿主绑定摘要（sha256 of pid/启动代际/登录会话/窗口代际）。
    host_binding_digest: String,
    host_window_generation: u64,
    /// 宿主返回前重证结果（同一窗口再取一次；前台也已重核）。
    host_recheck_digest: String,
    host_recheck_window_generation: u64,
    /// 重取窗口后是否仍在前台（只读判定）。
    host_recheck_foreground: bool,
    /// 本次显式只读批准摘要（challenge + 有序 A/B）。
    approval_binding_digest: String,
    /// 两次采样时间（Unix ms）。
    issued_at_unix_ms: i64,
    host_observed_at_unix_ms: i64,
}

impl ProductionPreflightSnapshot {
    /// 六布尔定义（顺序即 envelope 与脚本校验顺序无关，仅作可读）：
    /// `aBExclusive` / `productionCurrentAExclusive` / `proofSendable` /
    /// `sendable` / `foreground` / `profileAvailable`。
    fn booleans(&self) -> [(&'static str, bool); 6] {
        [
            ("aBExclusive", self.report.a_b_exclusive),
            (
                "productionCurrentAExclusive",
                self.report.production_current_a_exclusive,
            ),
            ("proofSendable", self.report.sendable),
            (
                "sendable",
                self.report.sendable && self.foreground && self.profile_available,
            ),
            ("foreground", self.foreground),
            ("profileAvailable", self.profile_available),
        ]
    }

    /// 现场拒绝码（全真返回 None）；用于 exit 码与 stderr 归因。
    fn refusal_code(&self) -> Option<&'static str> {
        if self.host_binding_digest != self.host_recheck_digest
            || self.host_window_generation != self.host_recheck_window_generation
        {
            return Some(PREFLIGHT_CODE_HOST_CHANGED);
        }
        // 重取窗口后必须**仍在前台**：摘要一致但用户已切走同样拒绝。
        if !self.host_recheck_foreground {
            return Some(PREFLIGHT_CODE_FOREGROUND_TIMEOUT);
        }
        if self.package_family.is_none() || self.package_version.is_none() {
            return Some(PREFLIGHT_CODE_FAILED);
        }
        if !self.foreground {
            return Some(PREFLIGHT_CODE_FOREGROUND_TIMEOUT);
        }
        if !self.profile_available {
            return Some(PREFLIGHT_CODE_PROFILE_UNAVAILABLE);
        }
        if self.report.competitor_scope != "excluded" {
            return Some(PREFLIGHT_CODE_UNVERIFIED_SCOPE);
        }
        for (_, value) in self.booleans() {
            if !value {
                return Some(PREFLIGHT_CODE_NOT_SENDABLE);
            }
        }
        None
    }
}

/// 组装严格字段 envelope（顺序与脚本常量一致）。
///
/// `packageFamily`/`packageVersion` 取**实际采样**值（不是期望值）；实际读到
/// 但为空时按空串写出（脚本据此判包不符），不填期望值冒充通过。
fn production_preflight_envelope(
    args: &ProductionPreflightArgs,
    snapshot: &ProductionPreflightSnapshot,
    tool_sha256: &str,
    issued_at_unix_ms: i64,
    expires_at_unix_ms: i64,
) -> serde_json::Value {
    let package_family = snapshot.package_family.clone().unwrap_or_default();
    let package_version = snapshot.package_version.clone().unwrap_or_default();
    serde_json::json!({
        "schema": PRODUCTION_PREFLIGHT_SCHEMA,
        "targetAlias": snapshot.report.target_alias,
        "indexReadScope": snapshot.report.index_read_scope,
        "independentThreadBinding": snapshot.report.independent_thread_binding,
        "aBExclusive": snapshot.report.a_b_exclusive,
        "productionCurrentAExclusive": snapshot.report.production_current_a_exclusive,
        "proofSendable": snapshot.report.sendable,
        "sendable": snapshot.report.sendable && snapshot.foreground && snapshot.profile_available,
        "foreground": snapshot.foreground,
        "profileAvailable": snapshot.profile_available,
        "competitorScope": snapshot.report.competitor_scope,
        "blockingReasons": snapshot.report.blocking_reasons,
        "proofRefusalCode": snapshot.report.proof_refusal_code,
        "competitorPossibleMatch": snapshot.report.competitors.possible_match,
        "competitorMissingIndependentHistory": snapshot.report.competitors.missing_independent_history,
        "competitorOutOfScopeUnopened": snapshot.report.competitors.missing_breakdown.out_of_scope_unopened,
        "packageFamily": package_family,
        "packageVersion": package_version,
        "profileRuleDigest": snapshot.profile_rule_digest,
        "buildId": args.expect_build,
        "sourceAggregate": args.expect_source,
        "manifestSha256": args.expect_manifest_sha256,
        "uiaSmokeSha256": tool_sha256,
        "scopeBindingDigest": args.expect_scope,
        "approvalMode": APPROVAL_MODE_READ_ONLY,
        "approvalBindingDigest": snapshot.approval_binding_digest,
        "challenge": args.challenge,
        "issuedAtUnixMs": issued_at_unix_ms,
        "expiresAtUnixMs": expires_at_unix_ms,
        "hostBindingDigest": snapshot.host_binding_digest,
        "hostWindowGeneration": snapshot.host_window_generation,
        "hostRecheckDigest": snapshot.host_recheck_digest,
        "hostRecheckWindowGeneration": snapshot.host_recheck_window_generation,
        "hostRecheckForeground": snapshot.host_recheck_foreground,
        "hostObservedAtUnixMs": snapshot.host_observed_at_unix_ms,
    })
}

/// 严格 envelope 字段集校验（与脚本 `Test-ExactJsonKeySet` 同判据；合成测试
/// 与正式写出共用）。
fn envelope_keys_match_strict(value: &serde_json::Value) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    object.len() == PRODUCTION_PREFLIGHT_ENVELOPE_KEYS.len()
        && PRODUCTION_PREFLIGHT_ENVELOPE_KEYS
            .iter()
            .all(|key| object.contains_key(*key))
}

/// 宿主绑定摘要：sha256(pid|启动代际|登录会话|窗口代际)，只保留摘要。
fn host_binding_digest(approved: &ApprovedWindow) -> String {
    let raw = format!(
        "{}|{}|{}|{}",
        approved.host.pid,
        approved.host.launch_generation,
        approved.host.login_session,
        approved.window_generation
    );
    Sha256::digest(raw.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// 生产只读预检命令主体：参数已校验、provider 已初始化。
///
/// 顺序遵循"只读 + 零副作用"：批准范围 → 有界等前台 → 真实现场采样
/// （证明层 + 前台 + 档案 + 实际包）→ 宿主返回前重证 → 写 envelope。
/// 失败时 stdout 恰好一条 envelope（字段如实反映），stderr 带失败码；
/// exit 0 仅六布尔全真且包/版本/宿主重证全部匹配。
fn production_preflight_command(
    provider: &WindowsUiaRealProvider,
    args: ProductionPreflightArgs,
) -> std::process::ExitCode {
    use multi_agents_manager_lib::remote::codex_uia_send::preflight_current_a_readonly;
    use multi_agents_manager_lib::services::codex_desktop_uia_proof::{
        is_safe_sha256_hex, scope_binding_digest, CurrentThreadIdentityEvidence,
    };
    use multi_agents_manager_lib::services::codex_desktop_uia_support::read_index_scoped;
    use multi_agents_manager_lib::services::codex_desktop_uia_windows::real::structure_profile_status;

    // ① 本机只读批准必须是**本次显式**给出的三元组（模式/挑战/有序 A/B）；
    // 继承的通用探针变量一律拒绝，范围摘要不能替代"当次授权"。
    let (approved_challenge, threads) = match explicit_read_approval() {
        Ok(value) => value,
        Err(code) => {
            eprintln!("{code}");
            return std::process::ExitCode::from(2);
        }
    };
    if approved_challenge != args.challenge {
        eprintln!("{PREFLIGHT_CODE_ARGUMENTS_INVALID}:approval_challenge_mismatch");
        return std::process::ExitCode::from(2);
    }
    let actual_scope = scope_binding_digest(&threads);
    if !is_safe_sha256_hex(&actual_scope) {
        eprintln!("{PREFLIGHT_CODE_SCOPE_MISSING}");
        return std::process::ExitCode::from(2);
    }
    if actual_scope != args.expect_scope {
        // 范围不符：脚本给 PRODUCTION_PREFLIGHT_SCOPE_MISMATCH；这里不写出
        // envelope，直接退出 2，避免旧/错范围被消费。
        eprintln!("{PREFLIGHT_CODE_ARGUMENTS_INVALID}:scope_mismatch");
        return std::process::ExitCode::from(2);
    }
    let approval_digest = approval_binding_digest(&args.challenge, &threads);

    // ② 有界等官方 Codex 回前台（只读；不置前、不导航）。
    let Some(_host) = wait_for_official_codex(Duration::from_secs(args.wait_secs)) else {
        eprintln!("{PREFLIGHT_CODE_FOREGROUND_TIMEOUT}");
        return std::process::ExitCode::from(2);
    };

    // ③ 真实现场：窗口凭据 + scoped 索引 + 证明层预检。
    let approved = match provider.locate_host_window() {
        Ok(approved) => approved,
        Err(_) => {
            eprintln!("{PREFLIGHT_CODE_FAILED}:host_window_unavailable");
            return std::process::ExitCode::from(2);
        }
    };
    let scoped = read_index_scoped(&threads);
    let expected = match scoped
        .index
        .records
        .iter()
        .find(|record| record.thread_id.as_str() == threads[0].as_str())
        .and_then(expected_for_record)
    {
        Some(expected) => expected,
        None => {
            eprintln!("{PREFLIGHT_CODE_TARGET_MISSING}");
            return std::process::ExitCode::from(2);
        }
    };
    let report = match preflight_current_a_readonly(
        provider,
        &approved,
        &expected,
        &threads,
        CurrentThreadIdentityEvidence::NoneObserved,
    ) {
        Ok(report) => report,
        Err(error) => {
            eprintln!("{PREFLIGHT_CODE_FAILED}:{error:?}");
            return std::process::ExitCode::from(2);
        }
    };

    // ④ 现场条件：前台 + 生产档案可用 + **实际**前台宿主包族/精确版本。
    let foreground = provider
        .foreground_check(&approved)
        .map(|check| check == ForegroundCheck::AlreadyForeground)
        .unwrap_or(false);
    let profile = structure_profile_status();
    // 实际宿主包身份只从真实进程读取；读不到保持 None（envelope 写出空串，
    // 由脚本判包不符；绝不填期望值）。
    let (package_family, package_version) =
        multi_agents_manager_lib::services::codex_desktop_uia_windows::real::host_package_identity(
            approved.host.pid,
        );
    let snapshot = ProductionPreflightSnapshot {
        report,
        package_family,
        package_version,
        foreground,
        profile_available: profile.available,
        profile_package_family: profile.package_family,
        profile_package_version: profile.package_build,
        profile_rule_digest: profile.rule_digest,
        host_binding_digest: host_binding_digest(&approved),
        host_window_generation: approved.window_generation,
        host_recheck_digest: String::new(),
        host_recheck_window_generation: 0,
        host_recheck_foreground: false,
        approval_binding_digest: approval_digest.clone(),
        issued_at_unix_ms: 0,
        host_observed_at_unix_ms: 0,
    };

    // ⑤ 返回前从同一现场再取一次宿主凭据，并**对重取的窗口重新核前台**：
    // 只比两份摘要相等不够——重取到的窗口可能已不在前台（用户切走）。
    let recheck = provider.locate_host_window().ok();
    let host_recheck_digest = recheck
        .as_ref()
        .map(host_binding_digest)
        // 重证失败：写出空串（脚本判 HOST_CHANGED；不伪造一致）。
        .unwrap_or_default();
    let host_recheck_window_generation = recheck.as_ref().map(|w| w.window_generation).unwrap_or(0);
    let host_recheck_foreground = match recheck.as_ref() {
        Some(window) if foreground => {
            let same_host = host_binding_digest(window) == snapshot.host_binding_digest;
            let still_foreground = provider
                .foreground_check(window)
                .map(|check| check == ForegroundCheck::AlreadyForeground)
                .unwrap_or(false);
            same_host && still_foreground
        }
        _ => false,
    };
    let host_observed_at_unix_ms = now_unix_ms();
    // envelope 的签发时间取"重证完成之后"：脚本要求 issuedAt <= observed <=
    // expiresAt，且 expiresAt - issuedAt <= 15000ms。若把 issued 取在采样前，
    // 一次慢重证就能让 observed 越过窗口；这里统一以重证时刻为签发时刻，
    // 有效窗口仍是固定的短窗口（10000ms）。
    let issued_at_unix_ms = host_observed_at_unix_ms;
    let snapshot = ProductionPreflightSnapshot {
        host_recheck_digest,
        host_recheck_window_generation,
        host_recheck_foreground,
        issued_at_unix_ms,
        host_observed_at_unix_ms,
        ..snapshot
    };

    // ⑥ 工具身份与 envelope 有效窗口。
    let tool_sha256 =
        multi_agents_manager_lib::services::codex_desktop_uia_proof::current_exe_sha256()
            .filter(|digest| is_safe_sha256_hex(digest))
            .unwrap_or_default();
    let expires_at_unix_ms = issued_at_unix_ms + PRODUCTION_PREFLIGHT_VALIDITY_MS;
    debug_assert!(expires_at_unix_ms - issued_at_unix_ms <= PRODUCTION_PREFLIGHT_MAX_VALIDITY_MS);
    debug_assert!(snapshot.host_observed_at_unix_ms <= expires_at_unix_ms);
    let envelope = production_preflight_envelope(
        &args,
        &snapshot,
        &tool_sha256,
        snapshot.issued_at_unix_ms,
        expires_at_unix_ms,
    );
    // 严格字段集自校验：写出前不允许出现别名/缺值/多余字段。
    if !envelope_keys_match_strict(&envelope) {
        eprintln!("{PREFLIGHT_CODE_ENVELOPE_SERIALIZE_FAILED}:key_set");
        return std::process::ExitCode::from(2);
    }
    let json = match serde_json::to_string(&envelope) {
        Ok(json) => json,
        Err(_) => {
            eprintln!("{PREFLIGHT_CODE_ENVELOPE_SERIALIZE_FAILED}");
            return std::process::ExitCode::from(2);
        }
    };
    // stdout 恰好一行 envelope（前缀与脚本 `$script:ProductionPreflightLinePrefix` 一致）。
    println!("{PRODUCTION_PREFLIGHT_LINE_PREFIX}{json}");

    if let Some(code) = snapshot.refusal_code() {
        eprintln!("{code}");
        return std::process::ExitCode::FAILURE;
    }
    // 六布尔全真之外的独立绑定核对（实际采样的包/版本必须匹配期望与装配档案）。
    let package_matches = snapshot.package_family.as_deref()
        == Some(args.expect_package_family.as_str())
        && snapshot.package_version.as_deref() == Some(args.expect_package_version.as_str());
    let profile_matches = snapshot.profile_package_family == args.expect_package_family
        && snapshot.profile_package_version == args.expect_package_version;
    if !package_matches || !profile_matches {
        eprintln!("{PREFLIGHT_CODE_FAILED}:package_or_profile_mismatch");
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}

/// 当前 Unix 毫秒（系统时钟早于 epoch 时返回 0，不 panic）。
fn now_unix_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or(0)
}

/// 派发点独立短只读宿主复核（`--host-recheck`）。
///
/// 只做两件事：重取当前官方前台窗口凭据、再核一次前台；不读索引、不采样
/// 证明层、不写任何文件。stdout 恰好一条 `HOST_RECHECK_JSON: {{...}}`，
/// 字段集严格等于 `HOST_RECHECK_ENVELOPE_KEYS`；前台不成立或宿主缺失 exit 1。
///
/// 批准来源同 `--production-preflight`：只认本次显式三元组，继承探针变量拒绝。
/// 参数解析已把 challenge 与有序 A/B 绑定成 approvalBindingDigest；本函数
/// 只回显该摘要与现取宿主事实。
fn host_recheck_command(
    provider: &WindowsUiaRealProvider,
    args: HostRecheckArgs,
) -> std::process::ExitCode {
    use multi_agents_manager_lib::services::codex_desktop_uia_proof::is_safe_sha256_hex;

    let approved = match provider.locate_host_window() {
        Ok(approved) => approved,
        Err(_) => {
            eprintln!("{PREFLIGHT_CODE_FAILED}:host_window_unavailable");
            return std::process::ExitCode::FAILURE;
        }
    };
    let foreground = provider
        .foreground_check(&approved)
        .map(|check| check == ForegroundCheck::AlreadyForeground)
        .unwrap_or(false);
    let observed_at_unix_ms = now_unix_ms();
    let tool_sha256 =
        multi_agents_manager_lib::services::codex_desktop_uia_proof::current_exe_sha256()
            .filter(|digest| is_safe_sha256_hex(digest))
            .unwrap_or_default();
    let envelope = serde_json::json!({
        "schema": HOST_RECHECK_SCHEMA,
        "approvalMode": APPROVAL_MODE_READ_ONLY,
        "approvalBindingDigest": args.approval_binding_digest,
        "hostBindingDigest": host_binding_digest(&approved),
        "hostWindowGeneration": approved.window_generation,
        "foreground": foreground,
        "observedAtUnixMs": observed_at_unix_ms,
        "uiaSmokeSha256": tool_sha256,
    });
    let keys_match = envelope
        .as_object()
        .map(|object| {
            object.len() == HOST_RECHECK_ENVELOPE_KEYS.len()
                && HOST_RECHECK_ENVELOPE_KEYS
                    .iter()
                    .all(|key| object.contains_key(*key))
        })
        .unwrap_or(false);
    if !keys_match {
        eprintln!("{PREFLIGHT_CODE_ENVELOPE_SERIALIZE_FAILED}:key_set");
        return std::process::ExitCode::FAILURE;
    }
    let json = match serde_json::to_string(&envelope) {
        Ok(json) => json,
        Err(_) => {
            eprintln!("{PREFLIGHT_CODE_ENVELOPE_SERIALIZE_FAILED}");
            return std::process::ExitCode::FAILURE;
        }
    };
    println!("{HOST_RECHECK_LINE_PREFIX}{json}");
    if foreground {
        std::process::ExitCode::SUCCESS
    } else {
        eprintln!("{PREFLIGHT_CODE_FOREGROUND_TIMEOUT}");
        std::process::ExitCode::FAILURE
    }
}

/// 双 UI scope root 只读诊断（`--scroll-candidates <wait秒>`）。
///
/// 等官方 Codex 回到前台后，用 `locate_host_window` 取当前窗口凭据（零置前、
/// 零导航、零填稿），再按生产同一门禁采样滚动候选与阶段判定。输出只含结构
/// token/层级/滚动事实/origin/decision，不含线程 ID/正文/Name/路径。
///
/// 成功采样 exit 0（纯诊断结论在 JSON 里）；前台不可用、窗口换代或采样失败
/// exit 1。不写桌面、不写文件。
fn scroll_candidates_command(provider: &WindowsUiaRealProvider) -> std::process::ExitCode {
    let wait_secs = std::env::args()
        .nth(2)
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(30)
        .clamp(5, 300);
    let Some(waited_host) = wait_for_official_codex(std::time::Duration::from_secs(wait_secs))
    else {
        eprintln!("UIA_BLOCKED codex_foreground_not_available_within_{wait_secs}s");
        return std::process::ExitCode::FAILURE;
    };
    // 只定位当前前台官方窗口；等待期间换了进程就拒绝采样。窗口实例代际由
    // probe 内部按这份窗口凭据核对，换代同样失败。
    let approved = match provider.locate_host_window() {
        Ok(approved) if approved.host == waited_host => approved,
        Ok(_) => {
            eprintln!("UIA_BLOCKED host_changed_after_wait");
            return std::process::ExitCode::FAILURE;
        }
        Err(error) => {
            eprintln!("UIA_BLOCKED {error:?}");
            return std::process::ExitCode::FAILURE;
        }
    };
    match provider.probe_scroll_candidates(&approved) {
        Ok(probe) => match serde_json::to_string(&probe) {
            Ok(json) => {
                println!("SCROLL_CANDIDATES_JSON: {json}");
                std::process::ExitCode::SUCCESS
            }
            Err(_) => {
                eprintln!("SCROLL_CANDIDATES_FAILED: reason=serialize_failed");
                std::process::ExitCode::FAILURE
            }
        },
        Err(error) => {
            eprintln!("UIA_BLOCKED {error:?}");
            std::process::ExitCode::FAILURE
        }
    }
}

/// 采集身份：包族与精确版本只从实际前台进程读取；读不到就拒绝采集
/// （不得填 `None` 或猜邻近版本）。
///
/// 同时写入两项冻结自证：有序 A/B 的范围摘要（只保存不可逆摘要）与当前 exe
/// 全字节 sha256（工具身份）。任一项拿不到就拒绝采集——缺自证的帧不能进入
/// 四帧组装/签收链。
fn raw_capture_identity(
    pid: u32,
    scope_threads: &[String; 2],
) -> Result<
    multi_agents_manager_lib::services::codex_desktop_uia_proof::RawCaptureIdentity,
    &'static str,
> {
    use multi_agents_manager_lib::services::codex_desktop_uia_proof::{
        current_exe_sha256, is_safe_sha256_hex, scope_binding_digest, RawCaptureIdentity,
    };
    let (package_family, package_version) =
        multi_agents_manager_lib::services::codex_desktop_uia_windows::real::host_package_identity(
            pid,
        );
    let package_family = package_family
        .filter(|family| {
            multi_agents_manager_lib::services::codex_desktop_uia_proof::is_safe_structural_token(
                family,
            )
        })
        .ok_or("raw_capture_package_identity_unavailable")?;
    let package_version = package_version
        .filter(|version| {
            multi_agents_manager_lib::services::codex_desktop_uia_proof::is_safe_package_version(
                version,
            )
        })
        .ok_or("raw_capture_package_identity_unavailable")?;
    let scope_binding = scope_binding_digest(scope_threads);
    if !is_safe_sha256_hex(&scope_binding) {
        return Err("raw_capture_scope_binding_unavailable");
    }
    let tool_sha256 = current_exe_sha256()
        .filter(|digest| is_safe_sha256_hex(digest))
        .ok_or("raw_capture_tool_hash_unavailable")?;
    Ok(RawCaptureIdentity {
        package_family: Some(package_family),
        package_version: Some(package_version),
        tool: "uia_smoke/raw-capture".to_string(),
        scope_binding: Some(scope_binding),
        tool_sha256: Some(tool_sha256),
        exported_at_unix_ms: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis() as i64)
            .unwrap_or(0),
    })
}

/// 采集正式历史源：按本机批准名单读取；未批准 rollout 零打开。
fn read_raw_history_source(
    approved_thread_ids: &[String],
) -> multi_agents_manager_lib::services::codex_desktop_uia_support::ScopedIndexRead {
    multi_agents_manager_lib::services::codex_desktop_uia_support::read_index_scoped(
        approved_thread_ids,
    )
}

/// 采集正式历史（脱敏、按本机别名）并构造目标帧的夹读代际。
///
/// pre/post 是围绕 UIA 采集的两次独立索引读取；两次都只打开批准 A/B 的
/// rollout。post 提供导出消息与记录水位；范围外候选按 pre/post 并集计入
/// `unverified_competitor_count`，不能被当作已排除。夹读必须同时覆盖目标侧
/// 与旁路侧：任一侧缺失或不稳（含换代）都会让回放正式路径拒绝。
fn build_capture_history(
    pre: &multi_agents_manager_lib::services::codex_desktop_uia_support::ScopedIndexRead,
    post: &multi_agents_manager_lib::services::codex_desktop_uia_support::ScopedIndexRead,
    aliases: &[(String, String)],
    target_alias: Option<&str>,
) -> (
    multi_agents_manager_lib::services::codex_desktop_uia_proof::RawHistoryIndex,
    Option<multi_agents_manager_lib::services::codex_desktop_uia_proof::RawFrameGeneration>,
    Vec<String>,
) {
    use multi_agents_manager_lib::services::codex_desktop_uia_proof::{
        RawFrameGeneration, RawFrameSideGeneration,
    };
    use multi_agents_manager_lib::services::codex_desktop_uia_support::{
        raw_generation_bracket_pair, raw_history_index, scoped_unverified_competitors,
        BothSidesBracketVerdict,
    };
    let mut history = raw_history_index(
        &post.index,
        &post.lineage,
        aliases,
        scoped_unverified_competitors(pre, post),
    );
    let mut diagnostics: Vec<String> = Vec::new();
    // pre/post 是两次独立读取：只要 pre 索引或血缘不完整，就无法断言"采集
    // 期间没有未核实候选"。即使 post 完整，也不能报 `Some(0)`，必须按未知
    // （`None`）上报。
    if !pre.index.completeness.is_complete() || !pre.lineage.is_complete_for(&pre.index) {
        history.unverified_competitor_count = None;
        diagnostics.push("history_pre_index_incomplete".into());
    }
    if aliases.len() != 2 {
        diagnostics.push("history_scope_missing".into());
    }
    let Some(target_alias) = target_alias else {
        return (history, None, diagnostics);
    };
    let Some((_, thread_id)) = aliases.iter().find(|(alias, _)| alias == target_alias) else {
        diagnostics.push("target_alias_unmapped".into());
        return (history, None, diagnostics);
    };
    let Some((_, side_thread_id)) = aliases.iter().find(|(alias, _)| alias != target_alias) else {
        diagnostics.push("bracket_side_missing".into());
        return (history, None, diagnostics);
    };
    let Some(record) = history
        .records
        .iter()
        .find(|record| record.alias == target_alias)
    else {
        diagnostics.push("target_history_missing".into());
        return (history, None, diagnostics);
    };
    let Some(prefix_digest) = record.generation.prefix_digest.clone() else {
        diagnostics.push("target_history_watermark_missing".into());
        return (history, None, diagnostics);
    };
    // A/B 两侧各自 pre/post：目标侧决定帧代际，旁路侧失败则不能给出可签收代际。
    let bracket_verdict =
        raw_generation_bracket_pair(&pre.lineage, &post.lineage, thread_id, side_thread_id);
    diagnostics.push(bracket_verdict.code().to_string());
    let bracket = match &bracket_verdict {
        // 目标侧不稳时保留真水位，让回放报 `raw_alignment_bracket_unstable`。
        BothSidesBracketVerdict::Stable(pair) | BothSidesBracketVerdict::TargetUnstable(pair) => {
            Some(pair.target.clone())
        }
        // 旁路缺失/不稳：目标侧单独稳定也不足以签收，不能导出正式夹读。
        BothSidesBracketVerdict::TargetMissing
        | BothSidesBracketVerdict::SideMissing { .. }
        | BothSidesBracketVerdict::SideUnstable(_) => None,
    };
    // 旁路侧代际：只有双侧都稳定才写；缺旁路历史记录同样不能签收。
    let side_alias = aliases
        .iter()
        .find(|(_, id)| id == side_thread_id)
        .map(|(alias, _)| alias.clone());
    let side_record = side_alias
        .as_deref()
        .and_then(|alias| history.records.iter().find(|record| record.alias == alias));
    let side = match (&bracket_verdict, side_record) {
        (BothSidesBracketVerdict::Stable(pair), Some(record)) => record
            .generation
            .prefix_digest
            .as_ref()
            .map(|prefix_digest| RawFrameSideGeneration {
                record_count: record.generation.record_count,
                prefix_digest: prefix_digest.clone(),
                bracket: pair.side.clone(),
            }),
        _ => None,
    };
    if side.is_none() {
        diagnostics.push("bracket_side_generation_unavailable".into());
    }
    let generation = Some(RawFrameGeneration {
        record_count: record.generation.record_count,
        prefix_digest,
        bracket,
        side,
    });
    (history, generation, diagnostics)
}

/// 离线回放：读版本化原始帧文件，跑生产同一投影、分类与线程对位。
///
/// 无 Codex、无 UIA/COM 初始化即可运行。参数：
/// `--replay-raw <json> [--accept] [--profile <json>] [--expect-package <family:version>]`。
///
/// 原始帧文件只读；外部规则文件（同 `RawProfileDeclaration` schema）与帧内
/// 档案必须一致。输出源文件/帧规范 JSON 摘要、四类独立状态与验收矩阵结论。
#[derive(Debug)]
struct RawReplayArgs {
    path: String,
    accept: bool,
    profile_path: Option<String>,
    expect_package: Option<(String, String)>,
}

fn parse_raw_replay_args() -> Result<RawReplayArgs, &'static str> {
    use multi_agents_manager_lib::services::codex_desktop_uia_proof::{
        is_safe_package_version, is_safe_structural_token,
    };
    let path = std::env::args()
        .nth(2)
        .filter(|path| !path.is_empty())
        .ok_or("missing_raw_frame_path")?;
    let mut accept = false;
    let mut profile_path = None;
    let mut expect_package = None;
    let mut index = 3;
    while let Some(flag) = std::env::args().nth(index) {
        index += 1;
        match flag.as_str() {
            "--accept" => accept = true,
            "--profile" => {
                let Some(value) = std::env::args()
                    .nth(index)
                    .filter(|value| !value.is_empty())
                else {
                    return Err("missing_raw_replay_profile_path");
                };
                profile_path = Some(value);
                index += 1;
            }
            "--expect-package" => {
                let Some(value) = std::env::args().nth(index) else {
                    return Err("missing_raw_replay_expect_package");
                };
                let Some((family, version)) = value.split_once(':') else {
                    return Err("invalid_raw_replay_expect_package");
                };
                if !is_safe_structural_token(family) || !is_safe_package_version(version) {
                    return Err("invalid_raw_replay_expect_package");
                }
                expect_package = Some((family.to_string(), version.to_string()));
                index += 1;
            }
            _ => return Err("invalid_raw_replay_option"),
        }
    }
    Ok(RawReplayArgs {
        path,
        accept,
        profile_path,
        expect_package,
    })
}

#[derive(Debug)]
struct FrameRunResult {
    target_alias: Option<String>,
    expectation: RawFrameExpectation,
    matched: bool,
    /// 是否走了正式（夹读 + 索引完整度）对齐路径。
    formal: bool,
    /// 本帧是否在底部证明（proven + scroll_at_end true + 枚举完整）。
    bottom: bool,
    /// 拒绝是否来自明确离底/缺口（而不是缺历史/解析失败）。
    off_bottom_or_gap: bool,
    host_pid: u32,
    window_generation: u64,
}

fn replay_raw_structure() -> std::process::ExitCode {
    use multi_agents_manager_lib::services::codex_desktop_uia_proof::{
        align_raw_history, align_raw_history_formal, bind_profile_to_capture,
        check_generation_bracket, check_history_index_completeness, profile_is_declared,
        sha256_hex, RawAcceptanceMatrix, RawAlignmentVerdict, RawHistoryIndexCompleteness,
    };
    let args = match parse_raw_replay_args() {
        Ok(args) => args,
        Err(code) => {
            eprintln!("UIA_BLOCKED {code}");
            return std::process::ExitCode::FAILURE;
        }
    };
    let raw = match std::fs::read_to_string(&args.path) {
        Ok(raw) => raw,
        Err(_) => {
            eprintln!("RAW_REPLAY: parsed=false reason=read_failed");
            return std::process::ExitCode::FAILURE;
        }
    };
    // 源文件摘要与帧规范 JSON 摘要只用于外部记录绑定，不修改原始帧。
    let source_sha256 = sha256_hex(raw.as_bytes());
    println!(
        "RAW_REPLAY_DIGEST: source_sha256={} bytes={}",
        source_sha256,
        raw.len()
    );
    let bundle = match parse_raw_frame_bundle(&raw) {
        Ok(bundle) => bundle,
        Err(refusal) => {
            eprintln!(
                "RAW_REPLAY: parsed=false reason={} detail={}",
                refusal.code(),
                refusal.detail()
            );
            return std::process::ExitCode::FAILURE;
        }
    };
    println!(
        "RAW_REPLAY: parsed=true schema={} version={} frames={} export_status={} history_records={} matrix={}",
        bundle.schema,
        bundle.version,
        bundle.frames.len(),
        bundle.export_status.code(),
        bundle.history.records.len(),
        if bundle.matrix.is_some() { "declared" } else { "none" },
    );
    if !bundle.diagnostics.is_empty() {
        println!("RAW_REPLAY_DIAGNOSTICS: {}", bundle.diagnostics.join(","));
    }

    // 外部待验证规则文件：与帧内档案同 schema；两者都非空时必须一致。
    let external_profile = match args.profile_path.as_deref() {
        Some(path) => {
            let raw_profile = match std::fs::read_to_string(path) {
                Ok(raw) => raw,
                Err(_) => {
                    eprintln!("RAW_REPLAY_BINDING: ok=false code=raw_frame_profile_read_failed");
                    return std::process::ExitCode::FAILURE;
                }
            };
            match multi_agents_manager_lib::services::codex_desktop_uia_proof::parse_profile_declaration(
                &raw_profile,
            ) {
                Ok(profile) => Some(profile),
                Err(refusal) => {
                    eprintln!(
                        "RAW_REPLAY_BINDING: ok=false code={} detail={}",
                        refusal.code(),
                        refusal.detail()
                    );
                    return std::process::ExitCode::FAILURE;
                }
            }
        }
        None => None,
    };
    let effective_profile = match external_profile.as_ref() {
        Some(external) => {
            if profile_is_declared(&bundle.profile)
                && !profile_rules_match(&bundle.profile, external)
            {
                eprintln!("RAW_REPLAY_BINDING: ok=false code=raw_frame_profile_mismatch");
                return std::process::ExitCode::FAILURE;
            }
            (*external).clone()
        }
        None => bundle.profile.clone(),
    };
    // 源文件摘要的严格绑定只对外部待验证档案启用：内嵌档案声明该域会自指
    // （摘要覆盖包含摘要自身的文件），旧样例也按 legacy 诊断处理。
    let strict_profile = external_profile.is_some();
    if let Err(refusal) = bind_profile_to_capture(
        &bundle.capture,
        &effective_profile,
        strict_profile,
        Some(raw.as_str()),
    ) {
        eprintln!(
            "RAW_REPLAY_BINDING: ok=false code={} detail={}",
            refusal.code(),
            refusal.detail()
        );
        return std::process::ExitCode::FAILURE;
    }
    println!(
        "RAW_PROFILE_BINDING: status=ok profile={} strict={} rule_digest={} sample_digest_domain={}",
        effective_profile.profile_id.as_deref().unwrap_or("none"),
        strict_profile,
        if effective_profile.rule_digest.is_some() {
            "present"
        } else {
            "legacy_absent"
        },
        effective_profile
            .sample_digest_domain
            .as_deref()
            .unwrap_or("legacy_absent"),
    );

    // 精确版本绑定：--expect-package 必须逐字匹配采集版本（26.1120 ≠ 26.1123）。
    if let Some((family, version)) = args.expect_package.as_ref() {
        let (Some(capture_family), Some(capture_version)) = (
            bundle.capture.package_family.as_deref(),
            bundle.capture.package_version.as_deref(),
        ) else {
            eprintln!("RAW_REPLAY_BINDING: ok=false code=raw_frame_capture_package_unrecorded");
            return std::process::ExitCode::FAILURE;
        };
        if !capture_family.eq_ignore_ascii_case(family) || capture_version != version {
            eprintln!("RAW_REPLAY_BINDING: ok=false code=raw_frame_package_mismatch");
            return std::process::ExitCode::FAILURE;
        }
        println!(
            "RAW_PACKAGE_BINDING: status=ok expected={family}:{version} recorded={capture_family}:{capture_version}"
        );
    } else if args.accept
        && (bundle.capture.package_family.is_none() || bundle.capture.package_version.is_none())
    {
        eprintln!("RAW_REPLAY_BINDING: ok=false code=raw_frame_capture_package_unrecorded");
        return std::process::ExitCode::FAILURE;
    }

    let formal_bundle = bundle.matrix.is_some() || bundle.frames.len() >= 2;
    // `--capture-raw` 产出的真实帧一律走正式路径：即使双侧夹读失败导致
    // `bracket = None`，也不能退回 legacy 对齐把"缺证"当"可签收"。
    let captured_by_raw_capture = bundle.capture.tool == "uia_smoke/raw-capture";
    let mut failures: Vec<String> = Vec::new();
    let mut results: Vec<FrameRunResult> = Vec::new();
    for frame in &bundle.frames {
        let canonical = match serde_json::to_vec(frame) {
            Ok(canonical) => canonical,
            Err(_) => {
                eprintln!("RAW_REPLAY: parsed=false reason=frame_serialize_failed");
                return std::process::ExitCode::FAILURE;
            }
        };
        println!(
            "RAW_FRAME_DIGEST: alias={} canonical_sha256={}",
            frame.alias,
            sha256_hex(&canonical)
        );
        let (observation, diagnostics) = project_raw_frame(frame, &effective_profile);
        let verdict = classify_content_tail(&observation);
        let proven = verdict.proven_fingerprints().is_some();
        let formal = formal_bundle
            || (captured_by_raw_capture && frame.target_alias.is_some())
            || frame
                .formal_generation
                .as_ref()
                .is_some_and(|generation| generation.bracket.is_some());
        let alignment = if let Some(fingerprints) = verdict.proven_fingerprints() {
            Some(if formal {
                align_raw_history_formal(
                    fingerprints,
                    &bundle.history,
                    frame.target_alias.as_deref(),
                    frame.formal_generation.as_ref(),
                )
            } else {
                align_raw_history(
                    fingerprints,
                    &bundle.history,
                    frame.target_alias.as_deref(),
                    frame.formal_generation.as_ref(),
                )
            })
        } else {
            None
        };
        let matched = matches!(alignment, Some(RawAlignmentVerdict::Matched { .. }));
        let accepted = matched;
        println!(
            "RAW_FRAME: alias={} seq={} expectation={:?} target={} formal={} verdict={} proven={} direct_children={} containers={} reasons={} scroll_at_end={:?}",
            frame.alias,
            frame.seq,
            frame.expectation,
            frame.target_alias.as_deref().unwrap_or("unbound"),
            formal,
            verdict.code(),
            proven,
            diagnostics.direct_children,
            observation.containers.len(),
            diagnostics.reasons.join(","),
            observation.boundary.scroll_at_end,
        );
        if !diagnostics.marker_candidates.is_empty() {
            println!(
                "RAW_FRAME_MARKERS: {}",
                marker_candidates_line(&diagnostics.marker_candidates)
            );
        }
        if diagnostics.scope_root_id.is_some() || !diagnostics.scroll_candidates.is_empty() {
            let candidates: Vec<String> = diagnostics
                .scroll_candidates
                .iter()
                .map(|candidate| {
                    format!(
                        "{}:root={}:in_list={}:{}{}",
                        candidate.node_id,
                        candidate.is_scope_root,
                        candidate.in_list_subtree,
                        candidate.read_status.code(),
                        candidate
                            .vertical_percent
                            .map(|percent| format!(":{percent:.3}"))
                            .unwrap_or_default(),
                    )
                })
                .collect();
            println!(
                "RAW_FRAME_SCROLL: alias={} scope_root={} candidates={} frame_diagnostics={}",
                frame.alias,
                diagnostics.scope_root_id.as_deref().unwrap_or("-"),
                candidates.join(","),
                diagnostics.frame_diagnostics.join(","),
            );
        }
        let alignment_code = alignment.as_ref().map(RawAlignmentVerdict::code);
        println!(
            "RAW_ALIGNMENT: alias={} result={}",
            frame.alias,
            alignment_code.unwrap_or("unavailable")
        );
        println!(
            "RAW_ACCEPTANCE: alias={} verdict={}",
            frame.alias,
            if accepted { "proven" } else { "rejected" }
        );
        if frame.expectation == RawFrameExpectation::Any {
            failures.push(format!(
                "{}: expectation=any is not sign-off eligible",
                frame.alias
            ));
        } else if frame.expectation == RawFrameExpectation::Proven && !matched {
            failures.push(format!(
                "{}: expected proven alignment, got {}",
                frame.alias,
                alignment_code.unwrap_or("content_not_proven")
            ));
        } else if frame.expectation == RawFrameExpectation::Rejected && accepted {
            failures.push(format!(
                "{}: expected rejection, got proven alignment",
                frame.alias
            ));
        }
        let bottom = proven
            && observation.boundary.scroll_at_end == Some(true)
            && observation.enumeration_complete
            && observation.list_children_complete;
        let off_bottom_or_gap = matches!(
            verdict,
            ContentTailVerdict::NotTail | ContentTailVerdict::MidGap
        ) || matches!(alignment, Some(RawAlignmentVerdict::NotTail))
            || observation.boundary.scroll_at_end == Some(false);
        results.push(FrameRunResult {
            target_alias: frame.target_alias.clone(),
            expectation: frame.expectation,
            matched,
            formal,
            bottom,
            off_bottom_or_gap,
            host_pid: observation.host_pid,
            window_generation: observation.window_generation,
        });
    }

    // 正式矩阵：多帧或显式声明时，A/B 目标必须 proven+Matched，且至少一帧
    // 由离底/明确缺口拒绝；Any 帧和“缺 B 却匹配 A”一律失败。
    let matrix = bundle.matrix.clone().or_else(|| {
        formal_bundle.then(|| RawAcceptanceMatrix {
            matrix_id: Some("default-ab-a".into()),
            required_proven_targets: vec!["A".into(), "B".into()],
            // “A 反目标/第四帧离底或明确缺口”取其一：默认只要求存在一帧
            // 明确离底/缺口拒绝；若矩阵显式列出反目标，再逐项强制。
            required_rejected_targets: Vec::new(),
            require_off_bottom_or_gap_rejection: true,
        })
    });
    if args.accept {
        let formal_signoff = matrix.is_some() || formal_bundle;
        if formal_signoff {
            // 正式矩阵/真实采集帧必须严格四帧、物理顺序递增、四帧同窗，
            // 且**每一帧**（含第 4 帧离底）都逐帧证明目标 + 旁路双侧夹读。
            // 不能靠 any() 找任意拒绝帧，也不能让第五帧替位。
            if bundle.frames.len() != 4 {
                failures.push(format!(
                    "matrix_frames_exactly_four_required:{}",
                    bundle.frames.len()
                ));
            }
            for pair in bundle.frames.windows(2) {
                if pair[1].seq <= pair[0].seq {
                    failures.push("matrix_frame_seq_not_increasing".into());
                    break;
                }
            }
            let mut expected_targets = ["A", "B", "A"].into_iter();
            for frame in bundle.frames.iter().take(3) {
                let expectation_ok = frame.expectation == RawFrameExpectation::Proven
                    && frame.target_alias.as_deref() == expected_targets.next();
                if !expectation_ok {
                    failures.push(format!("matrix_first_frames_not_aba:{}", frame.alias));
                }
            }
            if bundle.frames.get(3).is_some_and(|frame| {
                frame.expectation != RawFrameExpectation::Rejected || frame.target_alias.is_none()
            }) {
                failures.push("matrix_fourth_frame_not_rejected".into());
            }
            let same_window = results.len() == 4
                && results
                    .iter()
                    .all(|r| r.host_pid != 0 && r.window_generation != 0)
                && results.windows(2).all(|pair| {
                    pair[0].host_pid == pair[1].host_pid
                        && pair[0].window_generation == pair[1].window_generation
                });
            if !same_window {
                failures.push("same_window_bottom_unproven".into());
            }
        }
        for frame in &bundle.frames {
            // 正式帧必须逐帧证明目标 + 旁路两侧的 pre/post 夹读都稳定；
            // 包级诊断 `bracket_sides_verified` 不能替代逐帧核对。
            let (target_stable, side_stable) =
                frame_bracket_sides(frame.formal_generation.as_ref());
            if !target_stable || !side_stable {
                failures.push(format!("formal_bracket_sides_unverified:{}", frame.alias));
                continue;
            }
            if let Err(verdict) = check_generation_bracket(
                frame.formal_generation.as_ref(),
                &bundle.history,
                frame.target_alias.as_deref(),
            ) {
                failures.push(format!(
                    "{}: formal bracket sides unverified ({})",
                    frame.alias,
                    verdict.code()
                ));
            }
        }
        if let Some(matrix) = matrix.as_ref() {
            for target in &matrix.required_proven_targets {
                if !results.iter().any(|result| {
                    result.target_alias.as_deref() == Some(target.as_str())
                        && result.expectation == RawFrameExpectation::Proven
                        && result.matched
                }) {
                    failures.push(format!("matrix_missing_proven_target:{target}"));
                }
            }
            for target in &matrix.required_rejected_targets {
                if !results.iter().any(|result| {
                    result.target_alias.as_deref() == Some(target.as_str())
                        && result.expectation == RawFrameExpectation::Rejected
                        && !result.matched
                        && result.off_bottom_or_gap
                }) {
                    failures.push(format!("matrix_missing_rejected_target:{target}"));
                }
            }
            if matrix.require_off_bottom_or_gap_rejection
                && !results.iter().any(|result| {
                    result.expectation == RawFrameExpectation::Rejected
                        && !result.matched
                        && result.off_bottom_or_gap
                })
            {
                failures.push("matrix_missing_off_bottom_or_gap_rejection".into());
            }
            println!(
                "RAW_MATRIX: formal=true id={} proven_targets={} rejected_targets={}",
                matrix.matrix_id.as_deref().unwrap_or("unnamed"),
                matrix.required_proven_targets.join(","),
                matrix.required_rejected_targets.join(","),
            );
        } else {
            // 单帧旧样例：允许回放，但明确不是正式矩阵，不得据此签收。
            println!("RAW_MATRIX: formal=false signoff_eligible=false");
        }
    }

    // 四类独立状态（稳定码）。
    let bottom_frames: Vec<&FrameRunResult> =
        results.iter().filter(|result| result.bottom).collect();
    let distinct_bottom_targets: std::collections::BTreeSet<&str> = bottom_frames
        .iter()
        .filter_map(|result| result.target_alias.as_deref())
        .collect();
    let same_window = bottom_frames.first().is_some_and(|first| {
        (first.host_pid != 0 || first.window_generation != 0)
            && bottom_frames.iter().all(|result| {
                result.host_pid == first.host_pid
                    && result.window_generation == first.window_generation
            })
    });
    let same_window_bottom =
        bottom_frames.len() >= 2 && distinct_bottom_targets.len() >= 2 && same_window;
    println!(
        "RAW_STATUS: same_window_bottom={} role_evidence=unproven",
        if same_window_bottom {
            "proven"
        } else {
            "unproven"
        }
    );
    let history_complete = check_history_index_completeness(&bundle.history).is_ok()
        && bundle.history.index_completeness == RawHistoryIndexCompleteness::Complete;
    let formal_history_exclusivity =
        history_complete && results.iter().any(|result| result.formal && result.matched);
    println!(
        "RAW_STATUS: formal_history_exclusivity={}",
        if formal_history_exclusivity {
            "proven"
        } else {
            "unproven"
        }
    );
    let running_version_match =
        if bundle.capture.package_family.is_some() && bundle.capture.package_version.is_some() {
            "archive_recorded_only"
        } else {
            "unrecorded"
        };
    println!(
        "RAW_STATUS: running_version_match={running_version_match} running_version_post_write=deferred_to_post_write_boundary"
    );

    if args.accept && !failures.is_empty() {
        for failure in failures {
            eprintln!("RAW_ACCEPT_FAILED: {failure}");
        }
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}

/// `--verify-matrix <json> [--profile <json>] [--expect-package <family:version>]`
#[derive(Debug)]
struct VerifyMatrixArgs {
    path: String,
    profile_path: Option<String>,
    expect_package: Option<(String, String)>,
}

fn parse_verify_matrix_args() -> Result<VerifyMatrixArgs, &'static str> {
    use multi_agents_manager_lib::services::codex_desktop_uia_proof::{
        is_safe_package_version, is_safe_structural_token,
    };
    let path = std::env::args()
        .nth(2)
        .filter(|path| !path.is_empty())
        .ok_or("missing_verify_matrix_path")?;
    let mut profile_path = None;
    let mut expect_package = None;
    let mut index = 3;
    while let Some(flag) = std::env::args().nth(index) {
        index += 1;
        match flag.as_str() {
            "--profile" => {
                let Some(value) = std::env::args()
                    .nth(index)
                    .filter(|value| !value.is_empty())
                else {
                    return Err("missing_verify_matrix_profile_path");
                };
                profile_path = Some(value);
                index += 1;
            }
            "--expect-package" => {
                let Some(value) = std::env::args().nth(index) else {
                    return Err("missing_verify_matrix_expect_package");
                };
                let Some((family, version)) = value.split_once(':') else {
                    return Err("invalid_verify_matrix_expect_package");
                };
                if !is_safe_structural_token(family) || !is_safe_package_version(version) {
                    return Err("invalid_verify_matrix_expect_package");
                }
                expect_package = Some((family.to_string(), version.to_string()));
                index += 1;
            }
            _ => return Err("invalid_verify_matrix_option"),
        }
    }
    Ok(VerifyMatrixArgs {
        path,
        profile_path,
        expect_package,
    })
}

/// 单帧目标/旁路两侧的夹读稳定性（仅报告用；正式签收仍走
/// `check_generation_bracket` 的历史域核对）。
fn frame_bracket_sides(
    generation: Option<
        &multi_agents_manager_lib::services::codex_desktop_uia_proof::RawFrameGeneration,
    >,
) -> (bool, bool) {
    use multi_agents_manager_lib::services::codex_desktop_uia_proof::{
        bracket_side_stable, derived_prefix_digest_from_sha256_hex,
    };
    let Some(generation) = generation else {
        return (false, false);
    };
    let target_stable = generation.bracket.as_ref().is_some_and(|bracket| {
        bracket_side_stable(Some(bracket))
            && derived_prefix_digest_from_sha256_hex(&bracket.pre.prefix_sha256).as_deref()
                == Some(generation.prefix_digest.as_str())
    });
    let side_stable = generation.side.as_ref().is_some_and(|side| {
        bracket_side_stable(Some(&side.bracket))
            && derived_prefix_digest_from_sha256_hex(&side.bracket.pre.prefix_sha256).as_deref()
                == Some(side.prefix_digest.as_str())
    });
    (target_stable, side_stable)
}

/// 正式 bundle 的变体门禁：四帧来源必须一致，且外部/生效档案必须接受该来源。
///
/// `--verify-matrix` / `--verify-same-source` 与 T6-W1 共用同一判据；旧证据
/// （四帧全 `None`）保持兼容。任一项不满足即拒绝，不按单帧投影放行。
fn check_bundle_ui_variant(
    bundle: &multi_agents_manager_lib::services::codex_desktop_uia_proof::RawFrameBundle,
    profile: &multi_agents_manager_lib::services::codex_desktop_uia_proof::RawProfileDeclaration,
) -> Result<Option<RawScopeRootOrigin>, &'static str> {
    let origin =
        consistent_scope_root_origin(bundle.frames.iter().map(|frame| frame.scope_root_origin))?;
    if !profile.matches_scope_origin(origin) {
        return Err("ui_variant_mismatch");
    }
    Ok(origin)
}

/// 证据严格度。
///
/// * `FullFormal`：`--verify-matrix` / `--verify-same-source` 的正式口径，
///   要求全局未读竞争项为零（`unverified_competitor_count == Some(0)`）。
/// * `RecordsExclusive`：`--verify-t6-w1` / `--register-profile` 的限定口径。
///   只要求批准 A/B 记录级排他（夹读 + 记录完整度 + 尾部排他），范围外线程
///   另行按 `unverified` 如实报告（`competitorUsedAsProof=false`），不从单帧
///   判定里把它当作已排除，也不因"存在未读范围外线程"单独判死。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Strictness {
    FullFormal,
    RecordsExclusive,
}

/// 按严格度选择正式尾部对位。两条路径共用同一套夹读/索引/尾部排他实现，
/// 唯一差别是 `RecordsExclusive` 跳过"全局未读竞争项必须为零"这一条。
fn align_for_matrix(
    fingerprints: &[ContentFingerprint],
    history: &RawHistoryIndex,
    target_alias: Option<&str>,
    frame_generation: Option<&RawFrameGeneration>,
    strictness: Strictness,
) -> RawAlignmentVerdict {
    use multi_agents_manager_lib::services::codex_desktop_uia_proof::{
        align_raw_history, align_raw_history_formal, check_generation_bracket,
        check_history_records_complete,
    };
    match strictness {
        Strictness::FullFormal => {
            align_raw_history_formal(fingerprints, history, target_alias, frame_generation)
        }
        Strictness::RecordsExclusive => {
            if let Err(verdict) = check_generation_bracket(frame_generation, history, target_alias)
            {
                return verdict;
            }
            if let Err(verdict) = check_history_records_complete(history) {
                return verdict;
            }
            align_raw_history(fingerprints, history, target_alias, frame_generation)
        }
    }
}

#[derive(Debug)]
struct MatrixFrameOutcome {
    alias: String,
    seq: u64,
    expectation: RawFrameExpectation,
    target: Option<String>,
    content_verdict: &'static str,
    proven: bool,
    matched: bool,
    alignment: String,
    scroll_at_end: String,
    host_pid: u32,
    window_generation: u64,
    enumeration_complete: bool,
    list_children_complete: bool,
    bracket_stable: bool,
    target_bracket_stable: bool,
    side_bracket_stable: bool,
    off_bottom_or_gap: bool,
    fingerprints: Option<Vec<ContentFingerprint>>,
}

/// `--verify-matrix` 与 `--verify-t6-w1` 共用的矩阵核心结论。
///
/// 不打印、不读写文件，只把矩阵声明与四帧现算结果整理成可报告的形状；
/// 两个入口只在严格度与附加检查上不同，矩阵判定逻辑只有这一份。
#[derive(Debug)]
struct MatrixCoreResult {
    matrix_id: String,
    positive_targets: Vec<String>,
    same_window_bottom: bool,
    bracket_summary: &'static str,
    off_bottom: Option<serde_json::Value>,
    frames: Vec<serde_json::Value>,
    anti_targets: Vec<serde_json::Value>,
    failures: Vec<String>,
}

/// 正式矩阵核心：确切四帧 A/B/A + 唯一拒绝帧 + 同窗 + 双侧夹读 + 反目标拒绝。
fn evaluate_acceptance_matrix(
    bundle: &RawFrameBundle,
    profile: &RawProfileDeclaration,
    matrix: &RawAcceptanceMatrix,
    strictness: Strictness,
) -> MatrixCoreResult {
    use multi_agents_manager_lib::services::codex_desktop_uia_proof::{
        align_raw_history, check_generation_bracket, is_safe_digest_hex,
    };
    let mut failures: Vec<String> = Vec::new();
    // 正式矩阵声明：A/B 不缩减、必须要求离底/缺口、matrix_id 形状。
    let mut required_proven = matrix.required_proven_targets.clone();
    required_proven.sort();
    if required_proven != vec!["A".to_string(), "B".to_string()] {
        failures.push("matrix_proven_targets_invalid".into());
    }
    if !matrix.require_off_bottom_or_gap_rejection {
        failures.push("matrix_off_bottom_not_required".into());
    }
    let matrix_id = matrix.matrix_id.as_deref().unwrap_or("unnamed");
    if matrix_id.is_empty()
        || matrix_id.len() > 64
        || !matrix_id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
    {
        failures.push("matrix_id_invalid".into());
    }
    // 正式矩阵必须是**确切四帧**：少于四帧是缩减，多于四帧不允许用第五帧
    // 替位/补证。seq 必须在文件物理顺序上严格递增（不排序掩盖乱序）。
    if bundle.frames.len() != 4 {
        failures.push(if bundle.frames.len() < 4 {
            "matrix_frames_incomplete".into()
        } else {
            "matrix_extra_frames_forbidden".into()
        });
    }
    if bundle.frames.iter().any(|frame| frame.seq == 0) {
        failures.push("matrix_frame_seq_zero".into());
    }
    for pair in bundle.frames.windows(2) {
        if pair[1].seq <= pair[0].seq {
            failures.push("matrix_frame_seq_not_increasing".into());
            break;
        }
    }
    let mut outcomes: Vec<MatrixFrameOutcome> = Vec::new();
    for frame in &bundle.frames {
        let (observation, _diagnostics) = project_raw_frame(frame, profile);
        let verdict = classify_content_tail(&observation);
        let proven = verdict.proven_fingerprints().is_some();
        let mut alignment_code = "unavailable".to_string();
        let mut matched = false;
        if let Some(fingerprints) = verdict.proven_fingerprints() {
            let alignment = align_for_matrix(
                fingerprints,
                &bundle.history,
                frame.target_alias.as_deref(),
                frame.formal_generation.as_ref(),
                strictness,
            );
            matched = matches!(&alignment, RawAlignmentVerdict::Matched { .. });
            alignment_code = alignment.code().to_string();
        }
        let scroll_at_end = format!("{:?}", observation.boundary.scroll_at_end);
        let targeted =
            frame.expectation != RawFrameExpectation::Any && frame.target_alias.is_some();
        let (target_bracket_stable, side_bracket_stable) =
            frame_bracket_sides(frame.formal_generation.as_ref());
        let bracket_stable = if targeted {
            check_generation_bracket(
                frame.formal_generation.as_ref(),
                &bundle.history,
                frame.target_alias.as_deref(),
            )
            .is_ok()
        } else {
            false
        };
        if !targeted {
            failures.push(format!("bracket_target_missing:{}", frame.alias));
        } else if !bracket_stable {
            failures.push(format!("bracket_unverified:{}", frame.alias));
        }
        if !target_bracket_stable || !side_bracket_stable {
            failures.push(format!("formal_bracket_sides_unverified:{}", frame.alias));
        }
        match frame.expectation {
            RawFrameExpectation::Any => {
                failures.push(format!("frame_any_not_signoff:{}", frame.alias));
            }
            RawFrameExpectation::Proven => {
                if !matched {
                    failures.push(format!(
                        "proven_not_matched:{}:{alignment_code}",
                        frame.alias
                    ));
                }
                if scroll_at_end != "Some(true)" {
                    failures.push(format!("proven_not_at_bottom:{}", frame.alias));
                }
            }
            RawFrameExpectation::Rejected => {
                if matched {
                    failures.push(format!("rejected_but_matched:{}", frame.alias));
                }
            }
        }
        let off_bottom_or_gap = matches!(
            &verdict,
            ContentTailVerdict::NotTail | ContentTailVerdict::MidGap
        ) || alignment_code == "raw_alignment_not_tail"
            || observation.boundary.scroll_at_end == Some(false);
        outcomes.push(MatrixFrameOutcome {
            alias: frame.alias.clone(),
            seq: frame.seq,
            expectation: frame.expectation,
            target: frame.target_alias.clone(),
            content_verdict: verdict.code(),
            proven,
            matched,
            alignment: alignment_code,
            scroll_at_end,
            host_pid: observation.host_pid,
            window_generation: observation.window_generation,
            enumeration_complete: observation.enumeration_complete,
            list_children_complete: observation.list_children_complete,
            bracket_stable,
            target_bracket_stable,
            side_bracket_stable,
            off_bottom_or_gap,
            fingerprints: verdict.proven_fingerprints().map(|items| items.to_vec()),
        });
    }

    // 四帧别名必须互不相同：矩阵与报告都按物理下标取结果，重复别名会让
    // 后一帧借用前一帧的结论（解析层已拒绝重复别名，这里再兜底）。
    let mut frame_aliases: std::collections::BTreeSet<&str> = Default::default();
    if bundle
        .frames
        .iter()
        .any(|frame| !frame_aliases.insert(frame.alias.as_str()))
    {
        failures.push("matrix_frame_aliases_not_unique".into());
    }

    // 前三帧必须是 A/B/A 正目标且全部 matched；第四帧必须是**唯一**的拒绝帧。
    // 严格按**物理下标**取结果（`outcomes` 与 `bundle.frames` 同序）：
    // 第 3 物理帧不得借用第 1 帧的同名结论。
    let mut positive_targets: Vec<String> = Vec::new();
    if outcomes.len() >= 3 {
        let expected = ["A", "B", "A"];
        let first_three_ok = outcomes.iter().take(3).enumerate().all(|(index, outcome)| {
            outcome.expectation == RawFrameExpectation::Proven
                && outcome.target.as_deref() == Some(expected[index])
                && outcome.matched
                && outcome.alignment == "raw_alignment_matched"
        });
        if first_three_ok {
            positive_targets.push("A".into());
            positive_targets.push("B".into());
        } else {
            failures.push("matrix_first_frames_not_aba".into());
        }
    } else {
        failures.push("matrix_first_frames_not_aba".into());
    }
    let rejected_count = outcomes
        .iter()
        .filter(|outcome| outcome.expectation == RawFrameExpectation::Rejected)
        .count();
    if outcomes.len() == 4
        && (outcomes[3].expectation != RawFrameExpectation::Rejected || rejected_count != 1)
    {
        // 第四帧必须是唯一拒绝帧；第五帧替位在帧数检查里已拒绝。
        failures.push("matrix_fourth_frame_not_rejected".into());
    }
    for target in &matrix.required_proven_targets {
        if !outcomes.iter().any(|outcome| {
            outcome.expectation == RawFrameExpectation::Proven
                && outcome.target.as_deref() == Some(target.as_str())
                && outcome.matched
        }) {
            failures.push(format!("matrix_missing_proven_target:{target}"));
        }
    }

    // 确切四帧必须全部同窗：host_pid 与 window_generation 都非零且四帧完全
    // 一致（含第四帧离底/缺口拒绝帧）。
    let same_window = outcomes.len() == 4
        && outcomes
            .iter()
            .all(|outcome| outcome.host_pid != 0 && outcome.window_generation != 0)
        && outcomes.windows(2).all(|pair| {
            pair[0].host_pid == pair[1].host_pid
                && pair[0].window_generation == pair[1].window_generation
        });
    let positive_at_bottom = outcomes.iter().take(3).all(|outcome| {
        outcome.proven
            && outcome.scroll_at_end == "Some(true)"
            && outcome.enumeration_complete
            && outcome.list_children_complete
    });
    let same_window_bottom = same_window && positive_at_bottom;
    if !same_window_bottom {
        failures.push("same_window_bottom_unproven".into());
    }

    // 夹读稳定：四帧都必须逐帧证明目标 + 旁路两侧（不再接受包级诊断 token）。
    let frames_bracket_stable = outcomes.len() == 4
        && outcomes.iter().all(|outcome| {
            outcome.bracket_stable && outcome.target_bracket_stable && outcome.side_bracket_stable
        });
    let bracket_summary = if frames_bracket_stable {
        "stable"
    } else {
        "unverified"
    };

    // 第四帧（确切第四物理帧）必须明确离底或内容缺口拒绝。真实工具对离底/缺口
    // 帧输出 `alignment=unavailable` + `content_verdict=content_not_tail/mid_gap`
    // （或 scroll_at_end=false），所以这里按内容 verdict 与滚动事实判定，
    // 不要求对齐码存在；其他拒绝原因不满足。按物理下标取第 4 帧，不按别名回查。
    let off_bottom: Option<&MatrixFrameOutcome> = outcomes.get(3).filter(|outcome| {
        outcome.expectation == RawFrameExpectation::Rejected
            && !outcome.matched
            && (outcome.scroll_at_end == "Some(false)"
                || matches!(
                    outcome.content_verdict,
                    "content_not_tail" | "content_mid_gap"
                ))
    });
    if off_bottom.is_none() {
        failures.push("matrix_missing_off_bottom_or_gap_rejection".into());
    }
    for target in &matrix.required_rejected_targets {
        if !outcomes.iter().any(|outcome| {
            outcome.expectation == RawFrameExpectation::Rejected
                && outcome.target.as_deref() == Some(target.as_str())
                && !outcome.matched
                && outcome.off_bottom_or_gap
        }) {
            failures.push(format!("matrix_missing_rejected_target:{target}"));
        }
    }

    // 同帧反目标：不改写文件，直接用本帧内容指纹按反目标别名/反目标代际对位。
    // `outcomes` 与文件物理顺序同序，取每个正目标在物理顺序上的第一帧。
    let mut anti_targets: Vec<serde_json::Value> = Vec::new();
    for target in ["A", "B"] {
        let Some(frame_outcome) = outcomes.iter().find(|outcome| {
            outcome.expectation == RawFrameExpectation::Proven
                && outcome.target.as_deref() == Some(target)
        }) else {
            failures.push(format!("anti_frame_missing:{target}"));
            continue;
        };
        let anti_target = if target == "A" { "B" } else { "A" };
        let Some(record) = bundle
            .history
            .records
            .iter()
            .find(|record| record.alias == anti_target)
        else {
            failures.push(format!("anti_history_missing:{anti_target}"));
            continue;
        };
        let prefix = record.generation.prefix_digest.as_deref();
        if !record.complete
            || !record.generation.generation_verified
            || record.generation.record_count == 0
            || !record.generation.record_boundary
            || prefix.is_none_or(|digest| !is_safe_digest_hex(digest))
        {
            failures.push(format!("anti_history_unverified:{anti_target}"));
            continue;
        }
        let Some(fingerprints) = frame_outcome.fingerprints.as_deref() else {
            failures.push(format!("anti_frame_not_proven:{}", frame_outcome.alias));
            continue;
        };
        let generation = RawFrameGeneration {
            record_count: record.generation.record_count,
            prefix_digest: prefix.unwrap_or_default().to_string(),
            bracket: None,
            side: None,
        };
        let alignment = align_raw_history(
            fingerprints,
            &bundle.history,
            Some(anti_target),
            Some(&generation),
        );
        let alignment_code = alignment.code().to_string();
        let anti_matched = matches!(&alignment, RawAlignmentVerdict::Matched { .. });
        if !matches!(&alignment, RawAlignmentVerdict::NotTail) {
            failures.push(format!(
                "anti_target_not_rejected:{}:{alignment_code}",
                frame_outcome.alias
            ));
        }
        if frame_outcome.scroll_at_end != "Some(true)" {
            failures.push(format!("anti_frame_not_at_bottom:{}", frame_outcome.alias));
        }
        anti_targets.push(serde_json::json!({
            "frame": frame_outcome.alias,
            "frameTarget": target,
            "antiTarget": anti_target,
            "proven": frame_outcome.proven,
            "alignment": alignment_code,
            "acceptance": if anti_matched { "proven" } else { "rejected" },
            "scrollAtEnd": frame_outcome.scroll_at_end,
        }));
    }

    let frame_reports: Vec<serde_json::Value> = outcomes
        .iter()
        .map(|outcome| {
            serde_json::json!({
                "alias": outcome.alias,
                "seq": outcome.seq,
                "expectation": match outcome.expectation {
                    RawFrameExpectation::Proven => "Proven",
                    RawFrameExpectation::Rejected => "Rejected",
                    RawFrameExpectation::Any => "Any",
                },
                "target": outcome.target,
                "proven": outcome.proven,
                "alignment": outcome.alignment,
                "acceptance": if outcome.matched { "proven" } else { "rejected" },
                "scrollAtEnd": outcome.scroll_at_end,
                "contentVerdict": outcome.content_verdict,
                "bracketStable": outcome.bracket_stable,
                "bracketSides": {
                    "targetStable": outcome.target_bracket_stable,
                    "sideStable": outcome.side_bracket_stable,
                },
                "offBottomOrGap": outcome.off_bottom_or_gap,
            })
        })
        .collect();
    let off_bottom_report = off_bottom.map(|outcome| {
        serde_json::json!({
            "frame": outcome.alias,
            "alignment": outcome.alignment,
            "scrollAtEnd": outcome.scroll_at_end,
            "contentGap": matches!(outcome.content_verdict, "content_not_tail" | "content_mid_gap"),
        })
    });
    MatrixCoreResult {
        matrix_id: matrix
            .matrix_id
            .clone()
            .unwrap_or_else(|| "unnamed".to_string()),
        positive_targets,
        same_window_bottom,
        bracket_summary,
        off_bottom: off_bottom_report,
        frames: frame_reports,
        anti_targets,
        failures,
    }
}

/// `--verify-same-source` 与 `--verify-t6-w1` 共用的角色/正式历史核对。
///
/// 调用方先完成帧结构/包身份/外部档案绑定检查，本函数只追加角色与历史原因：
/// * 历史索引完整度、批准别名在场、记录水位；
/// * 前三帧消息容器必须是 `StructuralControl` 角色来源；
/// * A1/A3 角色序列逐项一致，且每个正帧角色序列等于目标历史 roles 尾部；
/// * 正帧尾部对位、第四帧离底/缺口拒绝、夹读水位；
/// * 四帧同窗。
fn evaluate_role_history(
    bundle: &RawFrameBundle,
    profile: &RawProfileDeclaration,
    strictness: Strictness,
    role_reasons: &mut Vec<String>,
    history_reasons: &mut Vec<String>,
) -> (Vec<serde_json::Value>, bool) {
    use multi_agents_manager_lib::services::codex_desktop_uia_proof::{
        check_generation_bracket, check_history_index_completeness, check_history_records_complete,
        ContentRole, ListChildKind, MessageContainerObservation, RawExportStatus,
        RawHistoryIndexCompleteness, RoleEvidenceSource,
    };
    // 正式证据只能来自真实生产采集器；合成 fixture 不得升格为 T6 证据。
    if bundle.export_status != RawExportStatus::Captured {
        push_unique(
            history_reasons,
            "same_source_export_status_not_captured".into(),
        );
    }
    if bundle.capture.tool != "uia_smoke/raw-capture" || bundle.capture.exported_at_unix_ms <= 0 {
        push_unique(
            role_reasons,
            "same_source_capture_identity_untrusted".into(),
        );
        push_unique(
            history_reasons,
            "same_source_capture_identity_untrusted".into(),
        );
    }
    // ---------- 历史/夹读完整度 ----------
    if bundle.history.index_completeness != RawHistoryIndexCompleteness::Complete {
        push_unique(
            history_reasons,
            "same_source_history_index_incomplete".into(),
        );
    }
    if strictness == Strictness::FullFormal && bundle.history.unverified_competitor_count != Some(0)
    {
        push_unique(
            history_reasons,
            "same_source_history_unverified_competitors".into(),
        );
    }
    for alias in ["A", "B"] {
        if !bundle
            .history
            .expected_aliases
            .iter()
            .any(|expected| expected == alias)
        {
            push_unique(
                history_reasons,
                format!("same_source_history_alias_missing:{alias}"),
            );
        }
    }
    let completeness = match strictness {
        Strictness::FullFormal => check_history_index_completeness(&bundle.history),
        Strictness::RecordsExclusive => check_history_records_complete(&bundle.history),
    };
    if let Err(verdict) = completeness {
        push_unique(
            history_reasons,
            format!("same_source_history_completeness:{}", verdict.code()),
        );
    }

    // ---------- 逐帧投影/角色/对位/夹读 ----------
    let mut frames: Vec<serde_json::Value> = Vec::new();
    let mut windows: Vec<(u32, u64)> = Vec::new();
    let mut positive_role_sequences: Vec<(usize, String, Option<String>, Vec<ContentRole>)> =
        Vec::new();
    for (index, frame) in bundle.frames.iter().enumerate() {
        let (observation, _diagnostics) = project_raw_frame(frame, profile);
        let verdict = classify_content_tail(&observation);
        windows.push((observation.host_pid, observation.window_generation));

        // 角色证明只对前三帧正目标执行；第四帧是离底控制帧，只要求它被
        // 离底/缺口拒绝且双侧夹读稳定，不要求可比较的角色来源/序列。
        if index < 3
            && observation
                .containers
                .iter()
                .any(|container| container.role_source == RoleEvidenceSource::TextAnchorOnly)
        {
            push_unique(role_reasons, format!("{}:role_from_text", frame.alias));
        }
        let message_containers: Vec<&MessageContainerObservation> = observation
            .containers
            .iter()
            .filter(|container| container.kind == ListChildKind::Message)
            .collect();
        if index < 3 && message_containers.is_empty() {
            push_unique(
                role_reasons,
                format!("{}:no_message_containers", frame.alias),
            );
        }
        let role_source = if observation.containers.is_empty() {
            "missing"
        } else if observation
            .containers
            .iter()
            .any(|container| container.role_source == RoleEvidenceSource::TextAnchorOnly)
        {
            "text_anchor_only"
        } else if message_containers.is_empty() {
            "missing"
        } else if message_containers.iter().any(|container| {
            container.role.is_none()
                || container.role_source != RoleEvidenceSource::StructuralControl
        }) {
            "unavailable"
        } else if message_containers
            .iter()
            .all(|container| container.role_source == RoleEvidenceSource::StructuralControl)
        {
            "structural_control"
        } else {
            "mixed"
        };
        if index < 3 && role_source != "structural_control" {
            push_unique(
                role_reasons,
                format!("{}:role_source_{role_source}", frame.alias),
            );
        }

        if let Err(verdict) = check_generation_bracket(
            frame.formal_generation.as_ref(),
            &bundle.history,
            frame.target_alias.as_deref(),
        ) {
            push_unique(
                history_reasons,
                format!("{}:bracket:{}", frame.alias, verdict.code()),
            );
        }

        let mut alignment_code = "unavailable".to_string();
        let mut proven_roles: Option<Vec<ContentRole>> = None;
        if let Some(fingerprints) = verdict.proven_fingerprints() {
            proven_roles = Some(fingerprints.iter().map(|fp| fp.role).collect());
            let alignment = align_for_matrix(
                fingerprints,
                &bundle.history,
                frame.target_alias.as_deref(),
                frame.formal_generation.as_ref(),
                strictness,
            );
            alignment_code = alignment.code().to_string();
            if index < 3 {
                if !matches!(alignment, RawAlignmentVerdict::Matched { .. }) {
                    push_unique(
                        history_reasons,
                        format!("{}:alignment_{alignment_code}", frame.alias),
                    );
                }
            } else if matches!(alignment, RawAlignmentVerdict::Matched { .. }) {
                // 第四帧必须被拒绝；matched 说明它并不是"离底/缺口"帧。
                push_unique(
                    history_reasons,
                    format!("{}:unexpected_matched", frame.alias),
                );
            }
        } else if index < 3 {
            push_unique(
                history_reasons,
                format!("{}:content_not_proven:{}", frame.alias, verdict.code()),
            );
        }

        if index < 3 {
            if observation.boundary.scroll_at_end != Some(true) {
                push_unique(history_reasons, format!("{}:not_at_bottom", frame.alias));
            }
        } else if index == 3 {
            // 第四帧只要求明确离底/内容缺口：真实离底帧可能内容仍判 tail，
            // 此时以 `scroll_at_end=Some(false)` 为准；NotTail/MidGap 是另一条
            // 可接受路径。结构未识别/枚举不完整/伪角色/节点复用等仍不能冒充。
            let off_bottom_or_gap = observation.boundary.scroll_at_end == Some(false)
                || matches!(
                    verdict,
                    ContentTailVerdict::NotTail | ContentTailVerdict::MidGap
                );
            if !off_bottom_or_gap {
                push_unique(
                    history_reasons,
                    format!("{}:not_off_bottom_or_gap:{}", frame.alias, verdict.code()),
                );
            }
        }

        if index < 3 && proven_roles.is_none() {
            push_unique(
                role_reasons,
                format!("{}:role_sequence_unavailable", frame.alias),
            );
        }

        if let Some(roles) = proven_roles.as_ref() {
            if index < 3 {
                positive_role_sequences.push((
                    index,
                    frame.alias.clone(),
                    frame.target_alias.clone(),
                    roles.clone(),
                ));
            }
        }
        frames.push(serde_json::json!({
            "alias": frame.alias,
            "seq": frame.seq,
            "target": frame.target_alias,
            "roleSource": role_source,
            "alignment": alignment_code,
            "contentVerdict": verdict.code(),
            "scrollAtEnd": format!("{:?}", observation.boundary.scroll_at_end),
        }));
    }

    // ---------- 角色稳定性（不要求 A 与 B 序列不同） ----------
    let first_roles = positive_role_sequences
        .iter()
        .find(|(index, _, _, _)| *index == 0)
        .map(|(_, _, _, roles)| roles);
    let third_roles = positive_role_sequences
        .iter()
        .find(|(index, _, _, _)| *index == 2)
        .map(|(_, _, _, roles)| roles);
    match (first_roles, third_roles) {
        (Some(first), Some(third)) => {
            if first != third {
                push_unique(
                    role_reasons,
                    "same_source_role_sequence_a1_a3_mismatch".into(),
                );
            }
        }
        _ => {
            // A1/A3 任一没有可比较的已证角色序列：不能声称角色稳定。
            push_unique(
                role_reasons,
                "same_source_role_sequence_a1_a3_unavailable".into(),
            );
        }
    }
    for (_, frame_alias, target_alias, roles) in &positive_role_sequences {
        // 历史记录按目标别名（A/B）索引；帧别名（f1/f2…）只用于本帧诊断，
        // 不能拿去查历史。缺目标别名时按“历史不可用”拒绝，不能猜记录。
        let Some(target_alias) = target_alias.as_deref() else {
            push_unique(
                role_reasons,
                format!("{frame_alias}:role_target_alias_missing"),
            );
            continue;
        };
        let Some(record) = bundle
            .history
            .records
            .iter()
            .find(|record| record.alias == target_alias)
        else {
            push_unique(
                role_reasons,
                format!("{frame_alias}:{target_alias}:role_history_missing"),
            );
            continue;
        };
        let history_roles: Vec<ContentRole> =
            record.messages.iter().map(|message| message.role).collect();
        if !history_roles.ends_with(roles) {
            push_unique(
                role_reasons,
                format!("{frame_alias}:{target_alias}:role_sequence_history_mismatch"),
            );
        }
    }

    // ---------- 四帧同窗 ----------
    let same_window = windows.len() == 4
        && windows
            .iter()
            .all(|(host_pid, window_generation)| *host_pid != 0 && *window_generation != 0)
        && windows
            .windows(2)
            .all(|pair| pair[0].0 == pair[1].0 && pair[0].1 == pair[1].1);
    if !same_window {
        push_unique(history_reasons, "same_source_same_window_unproven".into());
    }
    (frames, same_window)
}

/// 把外部"仅规则"档案规范化为已登记档。
///
/// * `bind_source = Some(raw)`：绑定这份 bundle 的原始字节
///   （`sample_digest=sha256_prefix12(bytes)`、域 `source_file_sha256_prefix12`）；
/// * `bind_source = None`：内嵌档案不写样本摘要（避免输出文件自指，最终由
///   严格外部档案绑定输出字节）。
///
/// 规则字段（断点/角色/边界/装饰标记）保持声明顺序与取值不变；包族/精确版本
/// 取自实际采集身份；`rule_digest` 每次现算，不信任调用方旧值。
fn normalize_profile(
    external: &RawProfileDeclaration,
    capture: &multi_agents_manager_lib::services::codex_desktop_uia_proof::RawCaptureIdentity,
    frame_origin: Option<RawScopeRootOrigin>,
    bind_source: Option<&str>,
) -> RawProfileDeclaration {
    use multi_agents_manager_lib::services::codex_desktop_uia_proof::{
        profile_is_declared, sha256_prefix12_of_bytes, RAW_FRAME_VERSION,
        RAW_SAMPLE_DIGEST_DOMAIN_SOURCE_FILE,
    };
    let mut profile = external.clone();
    // 双 UI 变体（`ui_variant`）随外部档案原样保留：它参与 `compute_rule_digest`，
    // 不能在这里重算/覆盖，也不因规范化登记而丢失。
    profile.mode = if external.mode == RawProfileMode::Registered || profile_is_declared(external) {
        RawProfileMode::Registered
    } else {
        RawProfileMode::Empty
    };
    // 登记产物锁定四帧一致的来源；外部已显式声明则以外部为准（冲突由调用方
    // 在 normalize 之前拒绝，绝不能被这里静默覆盖）。
    if profile.expected_scope_origin.is_none() {
        profile.expected_scope_origin = frame_origin;
    }
    profile.package_family = capture.package_family.clone();
    profile.package_build = capture.package_version.clone();
    // 采集范围绑定：登记产物（json-out/Rust 常量）因此自描述，不依赖外部
    // 档案是否恰好写了同一值。该字段不参与 rule_digest。
    profile.expected_scope_digest = capture.scope_binding.clone();
    profile.build_registered = true;
    profile.replay_version = RAW_FRAME_VERSION;
    profile.rule_digest = Some(profile.compute_rule_digest());
    match bind_source {
        Some(raw) => {
            profile.sample_digest = Some(sha256_prefix12_of_bytes(raw.as_bytes()));
            profile.sample_digest_domain = Some(RAW_SAMPLE_DIGEST_DOMAIN_SOURCE_FILE.to_string());
        }
        None => {
            profile.sample_digest = None;
            profile.sample_digest_domain = None;
        }
    }
    profile
}

/// 同一文件的正式矩阵校验：原始 `RawFrameBundle` **只读**，不生成/改写任何帧。
///
/// 与 `--replay-raw --accept` 的区别：反目标与同窗/离底判断都在**同一份原始
/// 文件**上现算，不把单帧复制后改别名（那会丢掉真实夹读、并让严格 profile 的
/// `sample_digest` 与源文件不符）。检查项：
/// * 外部 profile 严格绑定（含 `sample_digest` 源文件域）与精确包身份；
/// * 确切四帧、seq 严格递增：A/B/A 正目标 + 第四帧唯一 Rejected；
/// * 正目标 A/B/A content proven + formal matched；
/// * 同帧内容按反目标别名对位必须 `raw_alignment_not_tail`（content proven）；
/// * 第四帧必须明确离底（`scroll_at_end=false`）或内容缺口拒绝；
/// * 四帧同窗（host_pid/window_generation 非零且完全一致）；
/// * 每帧（含第四帧）目标 + 旁路双侧夹读 pre/post 稳定。
///
/// 输出单行 JSON（`VERIFY_MATRIX_RESULT_JSON: {...}`）供固定封装解析；
/// 任一检查失败退出 1，且不写任何文件。
fn verify_matrix_command() -> std::process::ExitCode {
    use multi_agents_manager_lib::services::codex_desktop_uia_proof::{
        bind_profile_to_capture, parse_profile_declaration, profile_is_declared, sha256_hex,
        RawExportStatus,
    };

    let args = match parse_verify_matrix_args() {
        Ok(args) => args,
        Err(code) => {
            eprintln!("UIA_BLOCKED {code}");
            return std::process::ExitCode::FAILURE;
        }
    };
    let raw = match std::fs::read_to_string(&args.path) {
        Ok(raw) => raw,
        Err(_) => {
            println!("VERIFY_MATRIX: parsed=false reason=read_failed");
            return std::process::ExitCode::FAILURE;
        }
    };
    let source_sha256 = sha256_hex(raw.as_bytes());
    println!(
        "VERIFY_MATRIX_DIGEST: source_sha256={} bytes={}",
        source_sha256,
        raw.len()
    );
    let bundle = match parse_raw_frame_bundle(&raw) {
        Ok(bundle) => bundle,
        Err(refusal) => {
            eprintln!(
                "VERIFY_MATRIX: parsed=false reason={} detail={}",
                refusal.code(),
                refusal.detail()
            );
            return std::process::ExitCode::FAILURE;
        }
    };
    println!(
        "VERIFY_MATRIX: parsed=true schema={} version={} frames={} export_status={} history_records={} matrix={}",
        bundle.schema,
        bundle.version,
        bundle.frames.len(),
        bundle.export_status.code(),
        bundle.history.records.len(),
        if bundle.matrix.is_some() { "declared" } else { "none" },
    );
    // 只有完整采集帧才允许进入正式矩阵校验；结构未知/采集失败只能作诊断。
    if bundle.export_status != RawExportStatus::Captured {
        eprintln!(
            "VERIFY_MATRIX_FAILED: reason=export_status_not_captured status={}",
            bundle.export_status.code()
        );
        return std::process::ExitCode::FAILURE;
    }

    // 外部待验证规则文件：与帧内档案同 schema；两者都非空时必须一致。
    let external_profile = match args.profile_path.as_deref() {
        Some(path) => {
            let raw_profile = match std::fs::read_to_string(path) {
                Ok(value) => value,
                Err(_) => {
                    eprintln!("VERIFY_MATRIX_BINDING: ok=false code=raw_frame_profile_read_failed");
                    return std::process::ExitCode::FAILURE;
                }
            };
            match parse_profile_declaration(&raw_profile) {
                Ok(profile) => Some(profile),
                Err(refusal) => {
                    eprintln!(
                        "VERIFY_MATRIX_BINDING: ok=false code={} detail={}",
                        refusal.code(),
                        refusal.detail()
                    );
                    return std::process::ExitCode::FAILURE;
                }
            }
        }
        None => None,
    };
    let effective_profile = match external_profile.as_ref() {
        Some(external) => {
            if profile_is_declared(&bundle.profile)
                && !profile_rules_match(&bundle.profile, external)
            {
                eprintln!("VERIFY_MATRIX_BINDING: ok=false code=raw_frame_profile_mismatch");
                return std::process::ExitCode::FAILURE;
            }
            (*external).clone()
        }
        None => bundle.profile.clone(),
    };
    // 严格档的 sample_digest 必须针对**这份原始文件**计算：不做任何改写。
    let strict_profile = external_profile.is_some();
    if let Err(refusal) = bind_profile_to_capture(
        &bundle.capture,
        &effective_profile,
        strict_profile,
        Some(raw.as_str()),
    ) {
        eprintln!(
            "VERIFY_MATRIX_BINDING: ok=false code={} detail={}",
            refusal.code(),
            refusal.detail()
        );
        return std::process::ExitCode::FAILURE;
    }
    println!(
        "VERIFY_MATRIX_PROFILE_BINDING: status=ok profile={} strict={}",
        effective_profile.profile_id.as_deref().unwrap_or("none"),
        strict_profile,
    );
    // 正式入口同样绑定四帧 UI 变体：混合来源或档案变体不匹配一律拒绝。
    if let Err(errors) =
        validate_bundle_origin_and_profile_contract(&bundle, external_profile.as_ref(), false, true)
    {
        for code in errors {
            eprintln!("VERIFY_MATRIX_FAILED: reason={code}");
        }
        return std::process::ExitCode::FAILURE;
    }
    if let Some((family, version)) = args.expect_package.as_ref() {
        let (Some(capture_family), Some(capture_version)) = (
            bundle.capture.package_family.as_deref(),
            bundle.capture.package_version.as_deref(),
        ) else {
            eprintln!("VERIFY_MATRIX_BINDING: ok=false code=raw_frame_capture_package_unrecorded");
            return std::process::ExitCode::FAILURE;
        };
        if !capture_family.eq_ignore_ascii_case(family) || capture_version != version {
            eprintln!("VERIFY_MATRIX_BINDING: ok=false code=raw_frame_package_mismatch");
            return std::process::ExitCode::FAILURE;
        }
        println!(
            "VERIFY_MATRIX_PACKAGE_BINDING: status=ok expected={family}:{version} recorded={capture_family}:{capture_version}"
        );
    }

    let Some(matrix) = bundle.matrix.as_ref() else {
        eprintln!("VERIFY_MATRIX_FAILED: reason=matrix_missing");
        return std::process::ExitCode::FAILURE;
    };
    let core =
        evaluate_acceptance_matrix(&bundle, &effective_profile, matrix, Strictness::FullFormal);
    let report = serde_json::json!({
        "schema": "tuvis.uia.matrix-verify.v1",
        "formal": true,
        "matrixId": core.matrix_id,
        "frameCount": bundle.frames.len(),
        "provenTargets": matrix.required_proven_targets.clone(),
        "rejectedTargets": matrix.required_rejected_targets.clone(),
        "positiveTargets": core.positive_targets,
        "sameWindow": if core.same_window_bottom { "proven" } else { "unproven" },
        "bracket": core.bracket_summary,
        "offBottom": core.off_bottom,
        "frames": core.frames,
        "antiTargets": core.anti_targets,
    });
    match serde_json::to_string(&report) {
        Ok(json) => println!("VERIFY_MATRIX_RESULT_JSON: {json}"),
        Err(_) => {
            eprintln!("VERIFY_MATRIX_FAILED: reason=serialize");
            return std::process::ExitCode::FAILURE;
        }
    }
    if core.failures.is_empty() {
        println!("VERIFY_MATRIX_RESULT=PASS");
        std::process::ExitCode::SUCCESS
    } else {
        for failure in &core.failures {
            eprintln!("VERIFY_MATRIX_FAILED: {failure}");
        }
        std::process::ExitCode::FAILURE
    }
}

/// `--verify-same-source <bundle> --profile <json> --expect-package <family:version> [--report <json>]`
#[derive(Debug)]
struct VerifySameSourceArgs {
    path: String,
    profile_path: String,
    expect_package: (String, String),
    report_path: Option<String>,
}

fn parse_verify_same_source_args() -> Result<VerifySameSourceArgs, &'static str> {
    use multi_agents_manager_lib::services::codex_desktop_uia_proof::{
        is_safe_package_version, is_safe_structural_token,
    };
    let path = std::env::args()
        .nth(2)
        .filter(|path| !path.is_empty())
        .ok_or("missing_verify_same_source_path")?;
    let mut profile_path: Option<String> = None;
    let mut expect_package: Option<(String, String)> = None;
    let mut report_path: Option<String> = None;
    let mut index = 3;
    while let Some(flag) = std::env::args().nth(index) {
        index += 1;
        match flag.as_str() {
            "--profile" => {
                let Some(value) = std::env::args()
                    .nth(index)
                    .filter(|value| !value.is_empty())
                else {
                    return Err("missing_verify_same_source_profile_path");
                };
                profile_path = Some(value);
                index += 1;
            }
            "--expect-package" => {
                let Some(value) = std::env::args().nth(index) else {
                    return Err("missing_verify_same_source_expect_package");
                };
                let Some((family, version)) = value.split_once(':') else {
                    return Err("invalid_verify_same_source_expect_package");
                };
                if !is_safe_structural_token(family) || !is_safe_package_version(version) {
                    return Err("invalid_verify_same_source_expect_package");
                }
                expect_package = Some((family.to_string(), version.to_string()));
                index += 1;
            }
            "--report" => {
                let Some(value) = std::env::args()
                    .nth(index)
                    .filter(|value| !value.is_empty())
                else {
                    return Err("missing_verify_same_source_report_path");
                };
                report_path = Some(value);
                index += 1;
            }
            _ => return Err("invalid_verify_same_source_option"),
        }
    }
    // 外部 profile 是硬要求：不允许只信 bundle 内嵌档案（内嵌摘要会自指，
    // 也无法证明"这份文件是本次构建采集的"）。
    let Some(profile_path) = profile_path else {
        return Err("missing_verify_same_source_profile_path");
    };
    let Some(expect_package) = expect_package else {
        return Err("missing_verify_same_source_expect_package");
    };
    Ok(VerifySameSourceArgs {
        path,
        profile_path,
        expect_package,
        report_path,
    })
}

fn push_unique(reasons: &mut Vec<String>, reason: String) {
    if !reasons.iter().any(|existing| existing == &reason) {
        reasons.push(reason);
    }
}

fn emit_same_source_report(report: &serde_json::Value, report_path: Option<&str>) -> bool {
    let Ok(json) = serde_json::to_string(report) else {
        eprintln!("SAME_SOURCE_REPORT: written=false reason=serialize");
        return false;
    };
    println!("SAME_SOURCE_RESULT_JSON: {json}");
    if let Some(path) = report_path {
        let pretty = serde_json::to_string_pretty(report).unwrap_or_else(|_| json.clone());
        match std::fs::write(path, pretty) {
            Ok(()) => println!("SAME_SOURCE_REPORT: written=true path={path}"),
            Err(_) => {
                eprintln!("SAME_SOURCE_REPORT: written=false reason=write");
                return false;
            }
        }
    }
    true
}

fn same_source_early_failure(reason: &str, report_path: Option<&str>) -> std::process::ExitCode {
    // 失败也要输出结构化报告：生成器/门禁只从报告取原因，不解析自由文本。
    let report = serde_json::json!({
        "schema": "tuvis.uia.same-source-verification.v1",
        "roleBasis": { "status": "unproven", "reasons": [reason] },
        "formalHistory": { "status": "unproven", "reasons": [reason] },
        "t6Ready": false,
        "frameCount": 0,
        "targetBuild": "",
        "targetPackage": "",
        "sameWindow": "unproven",
        "frames": [],
    });
    let _ = emit_same_source_report(&report, report_path);
    std::process::ExitCode::FAILURE
}

/// 同源正式证据校验：**必须**由外部 profile 严格绑定整份 bundle 字节。
///
/// 检查项：
/// * 确切四帧、seq 在文件物理顺序上严格递增、前三帧 A/B/A 正目标、第四帧
///   唯一 Rejected；
/// * 外部 profile 可用、role_markers 全部位于 `list_child`、`rule_digest`
///   重算一致；`sample_digest_domain=source_file_sha256_prefix12` 且
///   `sample_digest=sha256_prefix12(bundle 原始字节)`；bundle 内嵌档案的规则
///   字段必须与外部逐项一致（样本摘要字段不比较，避免自指）；
/// * 每帧目标 + 旁路双侧 pre/post 夹读稳定、历史记录代际一致；
/// * 正目标帧 content proven + 正式历史尾部对位 matched；第四帧只要求唯一
///   Rejected、未 matched、明确离底（`scroll_at_end=Some(false)`）或内容缺口、
///   双侧夹读稳定（不要求角色来源/角色序列）；
/// * A1/A3 角色序列一致，且每个正帧角色序列等于目标历史记录尾部 roles；
/// * 四帧同窗（host_pid/window_generation 非零且完全一致）。
///
/// 失败时退出码非零，但仍打印 `SAME_SOURCE_RESULT_JSON` 并（可选）写报告。
fn verify_same_source_command() -> std::process::ExitCode {
    use multi_agents_manager_lib::services::codex_desktop_uia_proof::{
        bind_profile_to_capture, parse_profile_declaration, sha256_hex, RawExportStatus,
        RAW_MARKER_LAYER_LIST_CHILD,
    };

    let args = match parse_verify_same_source_args() {
        Ok(args) => args,
        Err(code) => {
            eprintln!("UIA_BLOCKED {code}");
            return std::process::ExitCode::FAILURE;
        }
    };
    let report_path = args.report_path.as_deref();
    let raw = match std::fs::read_to_string(&args.path) {
        Ok(raw) => raw,
        Err(_) => return same_source_early_failure("same_source_read_failed", report_path),
    };
    let source_sha256 = sha256_hex(raw.as_bytes());
    println!(
        "SAME_SOURCE_DIGEST: source_sha256={source_sha256} bytes={}",
        raw.len()
    );
    let bundle = match parse_raw_frame_bundle(&raw) {
        Ok(bundle) => bundle,
        Err(refusal) => {
            eprintln!(
                "SAME_SOURCE: parsed=false reason={} detail={}",
                refusal.code(),
                refusal.detail()
            );
            return same_source_early_failure("same_source_parse_failed", report_path);
        }
    };
    println!(
        "SAME_SOURCE: parsed=true frames={} export_status={} history_records={}",
        bundle.frames.len(),
        bundle.export_status.code(),
        bundle.history.records.len(),
    );

    let mut role_reasons: Vec<String> = Vec::new();
    let mut history_reasons: Vec<String> = Vec::new();
    let capture_family = bundle.capture.package_family.clone().unwrap_or_default();
    let capture_version = bundle.capture.package_version.clone().unwrap_or_default();

    // 四帧 UI 变体来源必须一致；混合来源不是同一份采集证据。
    if let Err(code) =
        consistent_scope_root_origin(bundle.frames.iter().map(|frame| frame.scope_root_origin))
    {
        push_unique(&mut role_reasons, code.into());
        push_unique(&mut history_reasons, code.into());
    }

    // ---------- 帧结构：确切四帧 A/B/A/Rejected ----------
    let frame_count = bundle.frames.len();
    if frame_count != 4 {
        push_unique(
            &mut role_reasons,
            format!("same_source_frame_count:{frame_count}"),
        );
        push_unique(
            &mut history_reasons,
            format!("same_source_frame_count:{frame_count}"),
        );
    }
    if bundle.frames.iter().any(|frame| frame.seq == 0) {
        push_unique(&mut role_reasons, "same_source_frame_seq_zero".into());
        push_unique(&mut history_reasons, "same_source_frame_seq_zero".into());
    }
    for pair in bundle.frames.windows(2) {
        if pair[1].seq <= pair[0].seq {
            push_unique(
                &mut role_reasons,
                "same_source_frame_seq_not_increasing".into(),
            );
            push_unique(
                &mut history_reasons,
                "same_source_frame_seq_not_increasing".into(),
            );
            break;
        }
    }
    let expected_positive = ["A", "B", "A"];
    for index in 0..3 {
        let Some(frame) = bundle.frames.get(index) else {
            break;
        };
        if frame.expectation != RawFrameExpectation::Proven
            || frame.target_alias.as_deref() != Some(expected_positive[index])
        {
            push_unique(&mut role_reasons, "same_source_frame_order_invalid".into());
            push_unique(
                &mut history_reasons,
                "same_source_frame_order_invalid".into(),
            );
            break;
        }
    }
    if let Some(fourth) = bundle.frames.get(3) {
        let rejected_count = bundle
            .frames
            .iter()
            .filter(|frame| frame.expectation == RawFrameExpectation::Rejected)
            .count();
        if fourth.expectation != RawFrameExpectation::Rejected || rejected_count != 1 {
            push_unique(
                &mut role_reasons,
                "same_source_fourth_frame_not_rejected".into(),
            );
            push_unique(
                &mut history_reasons,
                "same_source_fourth_frame_not_rejected".into(),
            );
        }
    } else {
        push_unique(&mut role_reasons, "same_source_fourth_frame_missing".into());
        push_unique(
            &mut history_reasons,
            "same_source_fourth_frame_missing".into(),
        );
    }
    if bundle.export_status != RawExportStatus::Captured {
        push_unique(
            &mut history_reasons,
            "same_source_export_status_not_captured".into(),
        );
    }
    if capture_family != args.expect_package.0 || capture_version != args.expect_package.1 {
        // 包族/版本必须逐字一致（Store family 全名 + 精确版本），不放宽为"任一都行"。
        push_unique(&mut role_reasons, "same_source_package_mismatch".into());
        push_unique(&mut history_reasons, "same_source_package_mismatch".into());
    }
    // 正式同源证据只能来自真实生产采集器；合成 fixture（明确标记
    // `fixture/...`、导出时间 0）不得升格为 T6 证据。
    if bundle.capture.tool != "uia_smoke/raw-capture" || bundle.capture.exported_at_unix_ms <= 0 {
        push_unique(
            &mut role_reasons,
            "same_source_capture_identity_untrusted".into(),
        );
        push_unique(
            &mut history_reasons,
            "same_source_capture_identity_untrusted".into(),
        );
    }

    // ---------- 外部 profile：严格绑定整份文件字节 ----------
    let mut profile_valid = false;
    let mut effective_profile = bundle.profile.clone();
    match std::fs::read_to_string(&args.profile_path) {
        Ok(raw_profile) => match parse_profile_declaration(&raw_profile) {
            Ok(profile) => {
                profile_valid = true;
                if !profile.is_usable() {
                    push_unique(&mut role_reasons, "same_source_profile_not_usable".into());
                    profile_valid = false;
                }
                if profile.role_markers.is_empty()
                    || !profile
                        .role_markers
                        .iter()
                        .all(|marker| marker.layer.as_deref() == Some(RAW_MARKER_LAYER_LIST_CHILD))
                {
                    push_unique(
                        &mut role_reasons,
                        "same_source_role_markers_not_list_child".into(),
                    );
                    profile_valid = false;
                }
                if !profile.rule_digest.as_deref().is_some_and(|digest| {
                    multi_agents_manager_lib::services::codex_desktop_uia_proof::is_safe_sha256_hex(
                        digest,
                    ) && profile.rule_digest_matches()
                }) {
                    push_unique(&mut role_reasons, "same_source_rule_digest_mismatch".into());
                    profile_valid = false;
                }
                if let Err(refusal) =
                    bind_profile_to_capture(&bundle.capture, &profile, true, Some(raw.as_str()))
                {
                    push_unique(
                        &mut role_reasons,
                        format!("same_source_profile_binding:{}", refusal.code()),
                    );
                    profile_valid = false;
                }
                // 内嵌档案与外部档案的规则一致性由下方统一契约校验
                // （`embedded_profile_mismatch`），不再保留手写副本。
                effective_profile = profile;
            }
            Err(refusal) => {
                push_unique(
                    &mut role_reasons,
                    format!("same_source_profile_invalid:{}", refusal.code()),
                );
            }
        },
        Err(_) => {
            push_unique(&mut role_reasons, "same_source_profile_read_failed".into());
        }
    }
    if let Err(errors) =
        validate_bundle_origin_and_profile_contract(&bundle, Some(&effective_profile), true, true)
    {
        for code in errors {
            push_unique(&mut role_reasons, code.into());
            push_unique(&mut history_reasons, code.into());
        }
        profile_valid = false;
    }
    if !profile_valid {
        push_unique(
            &mut role_reasons,
            "same_source_external_profile_not_verified".into(),
        );
    }

    let (frames, same_window) = evaluate_role_history(
        &bundle,
        &effective_profile,
        Strictness::FullFormal,
        &mut role_reasons,
        &mut history_reasons,
    );

    let role_ok = role_reasons.is_empty();
    let history_ok = history_reasons.is_empty();
    let t6_ready = role_ok && history_ok;
    let report = serde_json::json!({
        "schema": "tuvis.uia.same-source-verification.v1",
        "roleBasis": {
            "status": if role_ok { "proven" } else { "unproven" },
            "reasons": role_reasons,
        },
        "formalHistory": {
            "status": if history_ok { "proven" } else { "unproven" },
            "reasons": history_reasons,
        },
        "t6Ready": t6_ready,
        "frameCount": frames.len(),
        "targetBuild": capture_version,
        "targetPackage": capture_family,
        "sameWindow": if same_window { "proven" } else { "unproven" },
        "frames": frames,
    });
    let printed = emit_same_source_report(&report, report_path);
    if t6_ready && printed {
        std::process::ExitCode::SUCCESS
    } else {
        eprintln!(
            "SAME_SOURCE_FAILED: role={} history={}",
            if role_ok { "proven" } else { "unproven" },
            if history_ok { "proven" } else { "unproven" }
        );
        std::process::ExitCode::FAILURE
    }
}

// ============================================================
// T6-W1 单帧组装 / 限定准入 / 生产档案登记
// ============================================================

/// 四帧采集的时间跨度上限：超出即视为不是同一采集窗口。
const ASSEMBLE_CAPTURE_WINDOW_MS: i64 = 30 * 60 * 1000;
/// T6-W1 默认矩阵标识（当前线程 A→A，B 只用既存历史做反目标）。
const DEFAULT_T6_W1_MATRIX_ID: &str = "t6-w1-a-b-a";

/// `--assemble-raw <out.json> --frame <single.json> ×4 --profile <json> --expect-package <family:version>`
#[derive(Debug)]
struct AssembleRawArgs {
    out_path: String,
    frame_paths: Vec<String>,
    profile_path: String,
    expect_package: (String, String),
    matrix_id: String,
}

fn parse_assemble_raw_args() -> Result<AssembleRawArgs, &'static str> {
    use multi_agents_manager_lib::services::codex_desktop_uia_proof::{
        is_safe_package_version, is_safe_structural_token,
    };
    let out_path = std::env::args()
        .nth(2)
        .filter(|path| !path.is_empty())
        .ok_or("missing_assemble_raw_output_path")?;
    let mut frame_paths: Vec<String> = Vec::new();
    let mut profile_path: Option<String> = None;
    let mut expect_package: Option<(String, String)> = None;
    let mut matrix_id = DEFAULT_T6_W1_MATRIX_ID.to_string();
    let mut index = 3;
    while let Some(flag) = std::env::args().nth(index) {
        index += 1;
        match flag.as_str() {
            "--frame" => {
                let Some(value) = std::env::args()
                    .nth(index)
                    .filter(|value| !value.is_empty())
                else {
                    return Err("missing_assemble_raw_frame_path");
                };
                frame_paths.push(value);
                if frame_paths.len() > 4 {
                    // 早停：多于四帧不是"补证"，直接按帧数拒绝。
                    return Err("assemble_frame_count");
                }
                index += 1;
            }
            "--profile" => {
                let Some(value) = std::env::args()
                    .nth(index)
                    .filter(|value| !value.is_empty())
                else {
                    return Err("missing_assemble_raw_profile_path");
                };
                profile_path = Some(value);
                index += 1;
            }
            "--expect-package" => {
                let Some(value) = std::env::args().nth(index) else {
                    return Err("missing_assemble_raw_expect_package");
                };
                let Some((family, version)) = value.split_once(':') else {
                    return Err("invalid_assemble_raw_expect_package");
                };
                if !is_safe_structural_token(family) || !is_safe_package_version(version) {
                    return Err("invalid_assemble_raw_expect_package");
                }
                expect_package = Some((family.to_string(), version.to_string()));
                index += 1;
            }
            "--matrix-id" => {
                let Some(value) = std::env::args()
                    .nth(index)
                    .filter(|value| !value.is_empty())
                else {
                    return Err("missing_assemble_raw_matrix_id");
                };
                if !is_safe_structural_token(&value) {
                    return Err("invalid_assemble_matrix_id");
                }
                matrix_id = value;
                index += 1;
            }
            _ => return Err("invalid_assemble_raw_option"),
        }
    }
    if frame_paths.len() != 4 {
        return Err("assemble_frame_count");
    }
    let Some(profile_path) = profile_path else {
        return Err("missing_assemble_raw_profile_path");
    };
    let Some(expect_package) = expect_package else {
        return Err("missing_assemble_raw_expect_package");
    };
    Ok(AssembleRawArgs {
        out_path,
        frame_paths,
        profile_path,
        expect_package,
        matrix_id,
    })
}

/// 帧内的目标/旁路记录数是否与历史记录逐项对得上。
///
/// 只核对**记录数**（含夹读 pre/post）；夹读形状/域由正式校验再核。
fn frame_generation_counts_match(frame: &RawStructureFrame, history: &RawHistoryIndex) -> bool {
    let Some(target) = frame.target_alias.as_deref() else {
        return false;
    };
    if !history.expected_aliases.iter().any(|alias| alias == target) {
        return false;
    }
    let Some(generation) = frame.formal_generation.as_ref() else {
        return false;
    };
    let (Some(bracket), Some(side)) = (generation.bracket.as_ref(), generation.side.as_ref())
    else {
        return false;
    };
    let Some(target_record) = history.records.iter().find(|record| record.alias == target) else {
        return false;
    };
    if target_record.generation.record_count != generation.record_count
        || bracket.pre.record_count != generation.record_count
        || bracket.post.record_count != generation.record_count
    {
        return false;
    }
    let Some(side_alias) = history
        .expected_aliases
        .iter()
        .find(|alias| alias.as_str() != target)
    else {
        return false;
    };
    let Some(side_record) = history
        .records
        .iter()
        .find(|record| &record.alias == side_alias)
    else {
        return false;
    };
    side_record.generation.record_count == side.record_count
        && side.bracket.pre.record_count == side.record_count
        && side.bracket.post.record_count == side.record_count
}

/// 从原始 JSON 预读采集身份（包族/精确版本）。
///
/// `parse_raw_frame_bundle` 会同时做内嵌档案的包身份绑定；若单帧的
/// `capture.package_version` 被改成另一个**合法**旧版，整份解析会先报
/// `raw_frame_package_mismatch`。组装阶段必须把这类"合法但非本次目标"的
/// 包身份差异报成 `assemble_package_mismatch`，所以先做一次只读预读。
fn capture_package_probe(raw: &str) -> Option<(Option<String>, Option<String>)> {
    let value: serde_json::Value = serde_json::from_str(raw).ok()?;
    let capture = value.get("capture")?;
    let family = capture
        .get("package_family")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    let version = capture
        .get("package_version")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    Some((family, version))
}

/// 把四次单帧采集按物理顺序组装成一份可复核的 `RawFrameBundle`。
///
/// 只读输入、只写输出文件；不重算/改写任何帧内容、摘要、alias 或 seq。
/// 内嵌档案使用外部档案的规则字段，但清空样本摘要（避免对输出文件自指）；
/// 输出字节的严格绑定留给 `--verify-t6-w1` 的外部档案。
fn assemble_raw_command() -> std::process::ExitCode {
    use multi_agents_manager_lib::services::codex_desktop_uia_proof::{
        is_safe_sha256_hex, parse_profile_declaration, sha256_prefix12_of_bytes,
        RawCaptureIdentity, RawExportStatus, RawHistoryIndexCompleteness, RAW_FRAME_SCHEMA,
        RAW_FRAME_VERSION,
    };

    fn fail(code: &str) -> std::process::ExitCode {
        eprintln!("ASSEMBLE_RAW_FAILED: reason={code}");
        std::process::ExitCode::FAILURE
    }

    let args = match parse_assemble_raw_args() {
        Ok(args) => args,
        Err(code) => return fail(code),
    };
    // 四帧与外部规则档案是只读原始证据：输出不得与任何输入同路径，也不得
    // 覆盖既有文件。组装只产生新的 bundle 文件。
    if args
        .frame_paths
        .iter()
        .chain(std::iter::once(&args.profile_path))
        .any(|input| same_output_path(&args.out_path, input))
    {
        return fail("assemble_output_path_aliases_input");
    }
    if output_already_exists(&args.out_path) {
        return fail("assemble_output_exists");
    }
    // 外部档案只要求规则字段（可带旧 sample_digest，也可没有）；内嵌时清空。
    let external_profile = match std::fs::read_to_string(&args.profile_path) {
        Ok(raw) => match parse_profile_declaration(&raw) {
            Ok(profile) => profile,
            Err(refusal) if refusal.code() == "raw_frame_rule_digest_mismatch" => {
                return fail("profile_rule_digest_mismatch")
            }
            Err(_) => return fail("assemble_profile_invalid"),
        },
        Err(_) => return fail("assemble_profile_read_failed"),
    };
    // 外部档案的显式声明不得被 normalize 静默覆盖：包身份、规则摘要、回放
    // 版本先于任何产物写入核对；范围摘要在四帧采集身份读齐后核对。
    if external_profile
        .package_family
        .as_deref()
        .is_some_and(|family| !family.eq_ignore_ascii_case(&args.expect_package.0))
    {
        return fail("profile_package_mismatch");
    }
    if external_profile
        .package_build
        .as_deref()
        .is_some_and(|build| build != args.expect_package.1)
    {
        return fail("profile_package_mismatch");
    }
    if external_profile
        .rule_digest
        .as_deref()
        .is_some_and(|digest| {
            !multi_agents_manager_lib::services::codex_desktop_uia_proof::is_safe_sha256_hex(digest)
                || digest != external_profile.compute_rule_digest()
        })
    {
        return fail("profile_rule_digest_mismatch");
    }
    if external_profile.replay_version != 0
        && external_profile.replay_version
            != multi_agents_manager_lib::services::codex_desktop_uia_proof::RAW_FRAME_VERSION
    {
        return fail("profile_replay_version_mismatch");
    }

    let mut bundles: Vec<RawFrameBundle> = Vec::with_capacity(4);
    for path in &args.frame_paths {
        let raw = match std::fs::read_to_string(path) {
            Ok(raw) => raw,
            Err(_) => return fail("assemble_frame_read_failed"),
        };
        // 包身份先于完整解析核对：合法但非本次目标的版本差异必须报
        // `assemble_package_mismatch`，不能落到解析/档案绑定失败码上。
        let Some((family, version)) = capture_package_probe(&raw) else {
            return fail("assemble_frame_parse_failed");
        };
        let (Some(family), Some(version)) = (family, version) else {
            return fail("assemble_package_unrecorded");
        };
        if !family.eq_ignore_ascii_case(&args.expect_package.0) || version != args.expect_package.1
        {
            return fail("assemble_package_mismatch");
        }
        let bundle = match parse_raw_frame_bundle(&raw) {
            Ok(bundle) => bundle,
            Err(_) => return fail("assemble_frame_parse_failed"),
        };
        if bundle.export_status != RawExportStatus::Captured {
            return fail("assemble_frame_not_captured");
        }
        if bundle.frames.len() != 1 {
            return fail("assemble_frame_not_single");
        }
        if bundle.capture.tool != "uia_smoke/raw-capture" || bundle.capture.exported_at_unix_ms <= 0
        {
            return fail("assemble_capture_identity_untrusted");
        }
        // 每帧必须自证有序 A/B 范围与采集工具身份（完整 sha256 形状）。
        let Some(scope_binding) = bundle.capture.scope_binding.as_deref() else {
            return fail("assemble_scope_binding_missing");
        };
        if !is_safe_sha256_hex(scope_binding) {
            return fail("assemble_scope_binding_invalid");
        }
        let Some(tool_sha256) = bundle.capture.tool_sha256.as_deref() else {
            return fail("assemble_tool_sha256_missing");
        };
        if !is_safe_sha256_hex(tool_sha256) {
            return fail("assemble_tool_sha256_invalid");
        }
        bundles.push(bundle);
    }

    // ---------- 双 UI 变体 ----------
    // 四帧必须来自同一布局：`scope_root_origin` 全部一致（都 None 或同一 Some）。
    // 混用不是"补证"，而是四份不同变体的帧拼在一起，直接拒绝且不写输出。
    let scope_root_origin = match consistent_scope_root_origin(
        bundles
            .iter()
            .map(|bundle| bundle.frames[0].scope_root_origin),
    ) {
        Ok(origin) => origin,
        Err(code) => return fail(code),
    };
    // 外部档案声明的变体必须接受该来源：Codex 只接受兄弟 LCA；ChatGpt/旧档案
    // 只接受 None 或 composer 祖先。不匹配时这份档案不能用于这组帧。
    if !external_profile.matches_scope_origin(scope_root_origin) {
        return fail("ui_variant_mismatch");
    }

    // 四帧必须来自同一有序 A/B 范围与同一冻结工具；否则不是同一份采集证据。
    let scope_binding = bundles[0].capture.scope_binding.clone();
    let tool_sha256 = bundles[0].capture.tool_sha256.clone();
    for bundle in &bundles[1..] {
        if bundle.capture.scope_binding != scope_binding {
            return fail("assemble_scope_binding_mismatch");
        }
        if bundle.capture.tool_sha256 != tool_sha256 {
            return fail("assemble_tool_sha256_mismatch");
        }
    }
    if let (Some(declared), Some(actual)) = (
        external_profile.expected_scope_digest.as_deref(),
        scope_binding.as_deref(),
    ) {
        if declared != actual {
            return fail("profile_scope_binding_mismatch");
        }
    }

    // 源档案准入：四份裸空采集档允许用外部规则覆盖；任一已声明源档案则
    // 必须四份都已声明、与外部规则逐项一致，显式包/范围声明不得冲突。
    let bare_empty: Vec<bool> = bundles
        .iter()
        .map(|bundle| profile_is_bare_empty(&bundle.profile))
        .collect();
    if !bare_empty.iter().all(|empty| *empty) {
        if bare_empty.iter().any(|empty| *empty) {
            return fail("assemble_source_profile_conflict");
        }
        for bundle in &bundles {
            let embedded = &bundle.profile;
            let rules_equal = embedded.role_markers == external_profile.role_markers
                && embedded.break_rules == external_profile.break_rules
                && embedded.break_markers == external_profile.break_markers
                && embedded.decoration_markers == external_profile.decoration_markers
                && embedded.ui_variant == external_profile.ui_variant
                && embedded.expected_scope_origin == external_profile.expected_scope_origin
                && embedded.compute_rule_digest() == external_profile.compute_rule_digest();
            if !rules_equal {
                return fail("assemble_external_profile_conflict");
            }
            if let (Some(embedded_family), Some(external_family)) = (
                embedded.package_family.as_deref(),
                external_profile.package_family.as_deref(),
            ) {
                if !embedded_family.eq_ignore_ascii_case(external_family) {
                    return fail("assemble_source_profile_conflict");
                }
            }
            if let (Some(embedded_build), Some(external_build)) = (
                embedded.package_build.as_deref(),
                external_profile.package_build.as_deref(),
            ) {
                if embedded_build != external_build {
                    return fail("assemble_source_profile_conflict");
                }
            }
            if embedded.replay_version != 0
                && embedded.replay_version
                    != multi_agents_manager_lib::services::codex_desktop_uia_proof::RAW_FRAME_VERSION
            {
                return fail("assemble_source_profile_conflict");
            }
            if let (Some(embedded_scope), Some(external_scope)) = (
                embedded.expected_scope_digest.as_deref(),
                external_profile.expected_scope_digest.as_deref(),
            ) {
                if embedded_scope != external_scope {
                    return fail("assemble_source_profile_conflict");
                }
            }
            // 源档案显式声明的范围摘要也不得与它自己的采集身份冲突。
            if let (Some(embedded_scope), Some(actual_scope)) = (
                embedded.expected_scope_digest.as_deref(),
                bundle.capture.scope_binding.as_deref(),
            ) {
                if embedded_scope != actual_scope {
                    return fail("assemble_source_profile_conflict");
                }
            }
        }
    } else {
        // 裸空采集档案允许携带包身份，但必须与自身 capture 一致；规则/变体/
        // 来源/摘要仍必须全空（由 profile_is_bare_empty 保证）。
        for bundle in &bundles {
            let embedded = &bundle.profile;
            if let (Some(family), Some(actual)) = (
                embedded.package_family.as_deref(),
                bundle.capture.package_family.as_deref(),
            ) {
                if !family.eq_ignore_ascii_case(actual) {
                    return fail("assemble_source_profile_conflict");
                }
            }
            if let (Some(build), Some(actual)) = (
                embedded.package_build.as_deref(),
                bundle.capture.package_version.as_deref(),
            ) {
                if build != actual {
                    return fail("assemble_source_profile_conflict");
                }
            }
        }
    }
    // 四份内嵌档案彼此一致（裸空档案天然相同；已声明档案由上面的外部比对覆盖）。
    let first_profile = bundles[0].profile.clone();
    for bundle in &bundles[1..] {
        if !profile_rules_match(&first_profile, &bundle.profile) {
            return fail("assemble_profile_mismatch");
        }
    }
    // 顺序即物理 seq 顺序：必须严格递增。
    for pair in bundles.windows(2) {
        if pair[1].frames[0].seq <= pair[0].frames[0].seq {
            return fail("assemble_seq_not_increasing");
        }
    }
    // 投影后 host_pid/window_generation 无零且四帧一致。
    let mut window: Option<(u32, u64)> = None;
    for bundle in &bundles {
        let (observation, _) = project_raw_frame(&bundle.frames[0], &external_profile);
        if observation.host_pid == 0 || observation.window_generation == 0 {
            return fail("assemble_window_unverified");
        }
        let current = (observation.host_pid, observation.window_generation);
        match window {
            Some(expected) if expected != current => return fail("assemble_window_unverified"),
            None => window = Some(current),
            _ => {}
        }
    }
    let window = window.expect("四帧循环已保证 window 被赋值");
    // 采集时间：四帧必须逐帧记录、按物理顺序非递减、且落在同一 30 分钟窗口。
    let mut times: Vec<i64> = Vec::with_capacity(bundles.len());
    for bundle in &bundles {
        let Some(captured_at) = bundle.frames[0].captured_at_unix_ms else {
            return fail("assemble_capture_time_missing");
        };
        if captured_at <= 0 {
            return fail("assemble_capture_time_missing");
        }
        times.push(captured_at);
    }
    for pair in times.windows(2) {
        if pair[1] < pair[0] {
            return fail("assemble_capture_time_out_of_order");
        }
    }
    let capture_time_span_ms =
        times.iter().max().copied().unwrap_or(0) - times.iter().min().copied().unwrap_or(0);
    if capture_time_span_ms > ASSEMBLE_CAPTURE_WINDOW_MS {
        return fail("assemble_capture_window_too_wide");
    }
    // 采集身份自身的导出时间只用于诊断排序，保持原有取最大值口径。
    let exported_at_unix_ms = bundles
        .iter()
        .map(|bundle| bundle.capture.exported_at_unix_ms)
        .max()
        .unwrap_or(0);
    // 四帧历史必须完全一致；A/B 别名与索引完整度必须齐备。
    let history = bundles[0].history.clone();
    for bundle in &bundles[1..] {
        if bundle.history != history {
            return fail("assemble_history_mismatch");
        }
    }
    if history.expected_aliases != vec!["A".to_string(), "B".to_string()]
        || history.index_completeness != RawHistoryIndexCompleteness::Complete
    {
        return fail("assemble_history_incomplete");
    }
    // 每帧必须有目标别名 + 目标/旁路代际，且记录数与历史对得上。
    for bundle in &bundles {
        let frame = &bundle.frames[0];
        if frame.target_alias.is_none() {
            return fail("assemble_frame_target_missing");
        }
        let has_generation = frame
            .formal_generation
            .as_ref()
            .is_some_and(|generation| generation.bracket.is_some() && generation.side.is_some());
        if !has_generation {
            return fail("assemble_generation_missing");
        }
        if !frame_generation_counts_match(frame, &history) {
            return fail("assemble_frame_record_count_mismatch");
        }
    }

    let capture = RawCaptureIdentity {
        package_family: bundles[0].capture.package_family.clone(),
        package_version: bundles[0].capture.package_version.clone(),
        tool: "uia_smoke/raw-capture".to_string(),
        scope_binding,
        tool_sha256,
        exported_at_unix_ms,
    };
    // 内嵌档案：规则字段与外部一致，但样本摘要留空（输出文件摘要最终由
    // `--verify-t6-w1` 的严格外部档案绑定）。
    let profile = normalize_profile(&external_profile, &capture, scope_root_origin, None);
    let frames: Vec<RawStructureFrame> = bundles
        .iter()
        .map(|bundle| bundle.frames[0].clone())
        .collect();
    let bundle_out = RawFrameBundle {
        schema: RAW_FRAME_SCHEMA.to_string(),
        version: RAW_FRAME_VERSION,
        export_status: RawExportStatus::Captured,
        capture,
        profile,
        frames,
        history,
        matrix: Some(RawAcceptanceMatrix {
            matrix_id: Some(args.matrix_id.clone()),
            required_proven_targets: vec!["A".to_string(), "B".to_string()],
            required_rejected_targets: vec!["A".to_string()],
            require_off_bottom_or_gap_rejection: true,
        }),
        diagnostics: vec![
            "assembled_from_single_frame_captures".to_string(),
            format!("assemble_capture_time_span_ms={capture_time_span_ms}"),
        ],
    };
    let payload = match serde_json::to_string_pretty(&bundle_out) {
        Ok(payload) => payload,
        Err(_) => return fail("assemble_serialize_failed"),
    };
    if write_new_output(&args.out_path, &payload).is_err() {
        return fail("assemble_write_failed");
    }
    let host_pid_digest = sha256_prefix12_of_bytes(format!("{}|{}", window.0, window.1).as_bytes());
    let result = serde_json::json!({
        "frameCount": bundle_out.frames.len(),
        "seqs": bundle_out.frames.iter().map(|frame| frame.seq).collect::<Vec<_>>(),
        "hostPidDigest": host_pid_digest,
        "packageFamily": bundle_out.capture.package_family,
        "packageVersion": bundle_out.capture.package_version,
        "profileRuleDigest": bundle_out.profile.rule_digest,
        "captureTimeSpanMs": capture_time_span_ms,
    });
    let result_json = match serde_json::to_string(&result) {
        Ok(json) => json,
        Err(_) => return fail("assemble_serialize_failed"),
    };
    println!("ASSEMBLE_RAW_RESULT=PASS");
    println!("ASSEMBLE_RAW_RESULT_JSON: {result_json}");
    std::process::ExitCode::SUCCESS
}

/// `--verify-t6-w1 <bundle> --profile <json> --expect-package <family:version>
///  [--capture-tool-sha256 <64hex>] [--report <json>]`
#[derive(Debug)]
struct VerifyT6W1Args {
    path: String,
    profile_path: String,
    expect_package: (String, String),
    /// 采集时冻结的工具哈希。给出时 bundle 必须绑定该值，而不再要求等于
    /// 当前验证器 exe（profile 常量编入后同一 exe 字节必然改变）。
    capture_tool_sha256: Option<String>,
    report_path: Option<String>,
}

fn parse_verify_t6_w1_args() -> Result<VerifyT6W1Args, &'static str> {
    use multi_agents_manager_lib::services::codex_desktop_uia_proof::{
        is_safe_package_version, is_safe_sha256_hex, is_safe_structural_token,
    };
    let path = std::env::args()
        .nth(2)
        .filter(|path| !path.is_empty())
        .ok_or("missing_verify_t6_w1_path")?;
    let mut profile_path: Option<String> = None;
    let mut expect_package: Option<(String, String)> = None;
    let mut capture_tool_sha256: Option<String> = None;
    let mut report_path: Option<String> = None;
    let mut index = 3;
    while let Some(flag) = std::env::args().nth(index) {
        index += 1;
        match flag.as_str() {
            "--profile" => {
                let Some(value) = std::env::args()
                    .nth(index)
                    .filter(|value| !value.is_empty())
                else {
                    return Err("missing_verify_t6_w1_profile_path");
                };
                profile_path = Some(value);
                index += 1;
            }
            "--expect-package" => {
                let Some(value) = std::env::args().nth(index) else {
                    return Err("missing_verify_t6_w1_expect_package");
                };
                let Some((family, version)) = value.split_once(':') else {
                    return Err("invalid_verify_t6_w1_expect_package");
                };
                if !is_safe_structural_token(family) || !is_safe_package_version(version) {
                    return Err("invalid_verify_t6_w1_expect_package");
                }
                expect_package = Some((family.to_string(), version.to_string()));
                index += 1;
            }
            "--capture-tool-sha256" => {
                let Some(value) = std::env::args()
                    .nth(index)
                    .filter(|value| !value.is_empty())
                else {
                    return Err("missing_verify_t6_w1_capture_tool_sha256");
                };
                if !is_safe_sha256_hex(&value) {
                    return Err("invalid_verify_t6_w1_capture_tool_sha256");
                }
                capture_tool_sha256 = Some(value);
                index += 1;
            }
            "--report" => {
                let Some(value) = std::env::args()
                    .nth(index)
                    .filter(|value| !value.is_empty())
                else {
                    return Err("missing_verify_t6_w1_report_path");
                };
                report_path = Some(value);
                index += 1;
            }
            _ => return Err("invalid_verify_t6_w1_option"),
        }
    }
    let Some(profile_path) = profile_path else {
        return Err("missing_verify_t6_w1_profile_path");
    };
    let Some(expect_package) = expect_package else {
        return Err("missing_verify_t6_w1_expect_package");
    };
    Ok(VerifyT6W1Args {
        path,
        profile_path,
        expect_package,
        capture_tool_sha256,
        report_path,
    })
}

/// 外部档案来源：`--verify-t6-w1` 读文件；`--register-profile` 传调用方**已
/// 读入并解析**的规范化内存档 + 同一份外部档案原始字节（不再按路径重读）。
enum T6W1ProfileSource<'a> {
    File(&'a str),
    Parsed {
        profile: &'a RawProfileDeclaration,
        source: &'a str,
    },
}

struct T6W1Outcome {
    report: serde_json::Value,
    ready: bool,
    failures: Vec<String>,
}

fn t6_w1_report_template(failures: &[String]) -> serde_json::Value {
    serde_json::json!({
        "schema": "tuvis.uia.t6-w1-verification.v1",
        "t6W1Ready": false,
        "roleSource": "unproven",
        "formalHistory": "unproven",
        "formalHistoryExclusivity": "unproven",
        "sameDigestDomain": false,
        "competitorScope": "unknown",
        "competitorCount": serde_json::Value::Null,
        "competitorUsedAsProof": false,
        "usedAsProof": false,
        // 生产口径字段：离线证据/早期失败都不构成发送许可。
        "productionCurrentAExclusive": false,
        "sendable": false,
        "productionNote": "offline_matrix_does_not_authorize_send",
        "aIdentityBasis": "content_and_role_alignment",
        "sameWindow": "unproven",
        "bracket": "unverified",
        "offBottom": serde_json::Value::Null,
        "packageFamily": "",
        "packageVersion": "",
        // 早期失败（读文件/解析失败）没有可报告的身份/时间事实：保持同一
        // schema，用空值如实表示未知。
        "scopeBindingDigest": "",
        "captureToolSha256": "",
        "verifierToolSha256": "",
        "bundleSha256": "",
        "profileSha256": "",
        "profileSampleDigest": "",
        "captureSpanMs": serde_json::Value::Null,
        "frameTimesPresent": 0,
        "profileRuleDigest": "",
        "replayVersion": 0,
        // 双 UI 变体声明（"chat_gpt"/"codex"/null）；早期失败无档案可报告。
        "uiVariant": serde_json::Value::Null,
        "frames": [],
        "failures": failures,
    })
}

fn t6_w1_failure_outcome(failure: &str) -> T6W1Outcome {
    let failures = vec![failure.to_string()];
    let mut report = t6_w1_report_template(&failures);
    // 验证器身份与 bundle 无关，早期失败也必须如实报告（读不到才留空）。
    report["verifierToolSha256"] =
        multi_agents_manager_lib::services::codex_desktop_uia_proof::current_exe_sha256()
            .unwrap_or_default()
            .into();
    T6W1Outcome {
        report,
        ready: false,
        failures,
    }
}

/// T6-W1 限定准入的唯一实现（`--verify-t6-w1` 与 `--register-profile` 共用）。
///
/// 与 `--verify-matrix` 共用矩阵核心（`evaluate_acceptance_matrix`），与
/// `--verify-same-source` 共用角色/历史核心（`evaluate_role_history`）；本函数
/// 只追加外部档案严格绑定、包身份与竞争项诚实口径：
/// * `unverified_competitor_count == Some(0)` → `excluded`；
/// * `Some(n>0)` → `unverified` + `competitorCount=n`，不单独失败，报告恒记
///   `competitorUsedAsProof=false`（未读线程不得写成已排除）；
/// * `None` → `unknown`，必须失败（索引完整度不足）。
///
/// `formalHistoryExclusivity` 只回答 **A/B 反目标排他**：矩阵零失败（含同帧
/// 反目标拒绝）且 `history_ok`（A/B 记录完整、夹读稳定、尾部对齐 matched，
/// 角色序列随同摘要域对位）时为 `a_b_exclusive`；与范围外未读竞争项无关。
///
/// `raw` 是 bundle 的**原始字节**（调用方只读一次；本函数不再按路径重读）。
///
/// `approved_capture_tool_sha256`：调用方显式批准采集时冻结的工具哈希。
/// 给出时只要求 bundle 绑定该值（验证器可以是另一构建）；未给出时沿用
/// 「同构建采集」便利，要求 bundle 绑定**当前 exe** 的哈希。
fn run_t6_w1_checks(
    raw: &str,
    profile_source: T6W1ProfileSource<'_>,
    expect_package: &(String, String),
    approved_capture_tool_sha256: Option<&str>,
) -> T6W1Outcome {
    use multi_agents_manager_lib::services::codex_desktop_uia_proof::{
        bind_profile_to_capture, check_generation_bracket, current_exe_sha256, is_safe_sha256_hex,
        parse_profile_declaration, sha256_hex, sha256_prefix12_of_bytes, RawExportStatus,
        RawProfileDeclaration, RAW_FRAME_VERSION, RAW_MARKER_LAYER_LIST_CHILD,
        RAW_SAMPLE_DIGEST_DOMAIN_SOURCE_FILE,
    };

    let source_sha256 = sha256_hex(raw.as_bytes());
    // 验证器身份独立报告：批准采集器哈希后，采集工具与验证器允许不是同一构建。
    let verifier_tool_sha256 = current_exe_sha256().unwrap_or_default();
    println!(
        "T6_W1_DIGEST: source_sha256={source_sha256} bytes={}",
        raw.len()
    );
    let bundle = match parse_raw_frame_bundle(raw) {
        Ok(bundle) => bundle,
        Err(refusal) => {
            return t6_w1_failure_outcome(&format!("bundle_parse_failed:{}", refusal.code()))
        }
    };
    let source_sha256_prefix = sha256_prefix12_of_bytes(raw.as_bytes());
    let mut failures: Vec<String> = Vec::new();

    // ---------- 采集身份与包族/精确版本 ----------
    if bundle.export_status != RawExportStatus::Captured {
        failures.push("export_status_not_captured".into());
    }
    if bundle.capture.tool != "uia_smoke/raw-capture" || bundle.capture.exported_at_unix_ms <= 0 {
        failures.push("capture_identity_untrusted".into());
    }
    // 采集范围与工具身份：范围只接受完整 sha256 形状；工具身份默认要求与
    // 当前（冻结）exe 全字节摘要逐字相等，证明是同一工具产出/复验。
    // `--capture-tool-sha256` 显式批准采集时冻结的工具哈希后，验证器可以是
    // 另一构建（profile 常量编入会改变同一 exe 的字节），但仍必须与批准值
    // 逐字相等；绝不因"批准过"就跳过哈希核对。
    let scope_binding = bundle.capture.scope_binding.clone().unwrap_or_default();
    if !is_safe_sha256_hex(&scope_binding) {
        failures.push("capture_scope_binding_invalid".into());
    }
    let capture_tool_sha256 = bundle.capture.tool_sha256.clone().unwrap_or_default();
    if !is_safe_sha256_hex(&capture_tool_sha256) {
        failures.push("capture_tool_hash_invalid".into());
    } else if let Some(approved) = approved_capture_tool_sha256 {
        if !is_safe_sha256_hex(approved) {
            failures.push("capture_tool_approved_hash_invalid".into());
        } else if capture_tool_sha256 != approved {
            failures.push("capture_tool_hash_mismatch".into());
        }
    } else if verifier_tool_sha256.is_empty() {
        failures.push("capture_tool_hash_unavailable".into());
    } else if verifier_tool_sha256 != capture_tool_sha256 {
        failures.push("capture_tool_hash_mismatch".into());
    }
    // 四帧采集时间：必须逐帧记录、物理顺序非递减、跨度不超过同一采集窗口。
    let frame_times: Vec<Option<i64>> = bundle
        .frames
        .iter()
        .map(|frame| frame.captured_at_unix_ms.filter(|value| *value > 0))
        .collect();
    let frame_times_present = frame_times.iter().filter(|time| time.is_some()).count();
    let mut capture_span_ms: Option<i64> = None;
    if !frame_times.is_empty() && frame_times_present == frame_times.len() {
        let times: Vec<i64> = frame_times.iter().filter_map(|time| *time).collect();
        if times.windows(2).any(|pair| pair[1] < pair[0]) {
            failures.push("capture_time_out_of_order".into());
        }
        let span =
            times.iter().max().copied().unwrap_or(0) - times.iter().min().copied().unwrap_or(0);
        capture_span_ms = Some(span);
        if span > ASSEMBLE_CAPTURE_WINDOW_MS {
            failures.push("capture_window_too_wide".into());
        }
    } else {
        failures.push("capture_time_missing".into());
    }
    // 第四帧（确切物理第四帧）必须是 A 反目标拒绝，且它的目标 bracket 仍
    // 可核验：不依赖矩阵输入文件里可被削弱的 rejected 列表。
    match bundle.frames.get(3) {
        Some(fourth) => {
            if fourth.target_alias.as_deref() != Some("A")
                || fourth.expectation != RawFrameExpectation::Rejected
            {
                failures.push("fourth_frame_not_a_rejection".into());
            }
            if check_generation_bracket(
                fourth.formal_generation.as_ref(),
                &bundle.history,
                Some("A"),
            )
            .is_err()
            {
                failures.push("fourth_frame_bracket_unverified".into());
            }
        }
        None => failures.push("fourth_frame_missing".into()),
    }
    // 矩阵声明不能被输入文件削弱：A/B 正目标、唯一 A 反目标、离底/缺口
    // 必须全部保留。
    if let Some(matrix) = bundle.matrix.as_ref() {
        let mut required_proven = matrix.required_proven_targets.clone();
        required_proven.sort();
        if required_proven != vec!["A".to_string(), "B".to_string()] {
            failures.push("t6_w1_matrix_proven_targets_weakened".into());
        }
        if matrix.required_rejected_targets != vec!["A".to_string()] {
            failures.push("t6_w1_matrix_rejected_targets_weakened".into());
        }
        if !matrix.require_off_bottom_or_gap_rejection {
            failures.push("t6_w1_matrix_off_bottom_not_required".into());
        }
    }
    let capture_family = bundle.capture.package_family.clone().unwrap_or_default();
    let capture_version = bundle.capture.package_version.clone().unwrap_or_default();
    if capture_family.is_empty() || capture_version.is_empty() {
        failures.push("package_unrecorded".into());
    } else if !capture_family.eq_ignore_ascii_case(&expect_package.0)
        || capture_version != expect_package.1
    {
        failures.push("package_mismatch".into());
    }

    // ---------- 外部档案：严格绑定这份 bundle 的实际字节 ----------
    let mut profile = RawProfileDeclaration::empty();
    let mut profile_loaded = false;
    let mut profile_sha256 = String::new();
    match profile_source {
        T6W1ProfileSource::File(path) => match std::fs::read_to_string(path) {
            Ok(raw_profile) => {
                profile_sha256 = sha256_hex(raw_profile.as_bytes());
                match parse_profile_declaration(&raw_profile) {
                    Ok(parsed) => {
                        profile = parsed;
                        profile_loaded = true;
                    }
                    Err(refusal) => {
                        failures.push(format!("profile_invalid:{}", refusal.code()));
                    }
                }
            }
            Err(_) => failures.push("profile_read_failed".into()),
        },
        T6W1ProfileSource::Parsed {
            profile: parsed,
            source,
        } => {
            profile_sha256 = sha256_hex(source.as_bytes());
            profile = parsed.clone();
            profile_loaded = true;
        }
    }
    let mut same_digest_domain = false;
    let mut profile_rule_digest = String::new();
    let mut replay_version = 0u32;
    if profile_loaded {
        profile_rule_digest = profile.rule_digest.clone().unwrap_or_default();
        replay_version = profile.replay_version;
        // 外部档案若声明了采集范围，必须与 bundle 的采集身份逐字相等；
        // `normalize_profile` 只负责写入，冲突声明仍必须在这里失败。
        if profile
            .expected_scope_digest
            .as_deref()
            .is_some_and(|expected| expected != scope_binding.as_str())
        {
            failures.push("profile_scope_binding_mismatch".into());
        }
        // 统一契约：四帧来源一致、档案接受该来源、Codex 必须锁定具体拓扑、
        // 内嵌档案与外部档案规则等价、显式包/范围/摘要声明与采集身份一致。
        match validate_bundle_origin_and_profile_contract(&bundle, Some(&profile), true, true) {
            Ok(_) => {}
            Err(errors) => {
                for error in errors {
                    push_unique(&mut failures, error.into());
                }
            }
        }
        if !profile.is_usable() {
            failures.push("profile_not_usable".into());
        }
        if profile.role_markers.is_empty()
            || !profile
                .role_markers
                .iter()
                .all(|marker| marker.layer.as_deref() == Some(RAW_MARKER_LAYER_LIST_CHILD))
        {
            failures.push("profile_role_markers_not_list_child".into());
        }
        // 边界/装饰标记也必须显式登记在列表直接子节点层：缺 layer 会让登记
        // 摘要与生成常量不一致，直接失败（不接受"未写=默认"）。
        if !profile
            .break_markers
            .iter()
            .all(|marker| marker.layer.as_deref() == Some(RAW_MARKER_LAYER_LIST_CHILD))
        {
            failures.push("profile_break_markers_not_list_child".into());
        }
        if !profile
            .decoration_markers
            .iter()
            .all(|marker| marker.layer.as_deref() == Some(RAW_MARKER_LAYER_LIST_CHILD))
        {
            failures.push("profile_decoration_markers_not_list_child".into());
        }
        if !profile
            .rule_digest
            .as_deref()
            .is_some_and(|digest| is_safe_sha256_hex(digest) && profile.rule_digest_matches())
        {
            failures.push("profile_rule_digest_mismatch".into());
        }
        if !profile.build_registered {
            failures.push("profile_build_not_registered".into());
        }
        if profile.replay_version != RAW_FRAME_VERSION {
            failures.push("profile_replay_version_mismatch".into());
        }
        same_digest_domain = profile.sample_digest_domain.as_deref()
            == Some(RAW_SAMPLE_DIGEST_DOMAIN_SOURCE_FILE)
            && profile.sample_digest.as_deref() == Some(source_sha256_prefix.as_str());
        if !same_digest_domain {
            failures.push("profile_sample_digest_unbound".into());
        }
        if let Err(refusal) = bind_profile_to_capture(&bundle.capture, &profile, true, Some(raw)) {
            failures.push(format!("profile_binding:{}", refusal.code()));
        }
        // 内嵌档案只比规则字段：样本摘要绑定的是整份文件字节，内嵌若也相等会自指。
        if !profile_rules_match(&bundle.profile, &profile) {
            failures.push("embedded_profile_mismatch".into());
        }
    }
    let effective_profile = if profile_loaded {
        profile.clone()
    } else {
        bundle.profile.clone()
    };
    // 只有实际装载并绑定成功的外部档案才有可报告的样本摘要。
    let profile_sample_digest = if profile_loaded {
        profile.sample_digest.clone().unwrap_or_default()
    } else {
        String::new()
    };

    // ---------- 矩阵核心（与 --verify-matrix 同一实现） ----------
    // 走到这里 failures 只含采集身份/包身份/外部档案绑定问题：它们不成立时，
    // 角色/历史即使"能投影出来"也不能写成已证。
    let evidence_ok = failures.is_empty();
    let matrix_core = bundle.matrix.as_ref().map(|matrix| {
        evaluate_acceptance_matrix(
            &bundle,
            &effective_profile,
            matrix,
            Strictness::RecordsExclusive,
        )
    });
    if matrix_core.is_none() {
        failures.push("matrix_missing".into());
    }

    // ---------- 角色/历史核心（与 --verify-same-source 同一实现） ----------
    let mut role_reasons: Vec<String> = Vec::new();
    let mut history_reasons: Vec<String> = Vec::new();
    let (role_frames, _role_same_window) = evaluate_role_history(
        &bundle,
        &effective_profile,
        Strictness::RecordsExclusive,
        &mut role_reasons,
        &mut history_reasons,
    );

    // ---------- 竞争项诚实口径 ----------
    let (competitor_scope, competitor_count) = match bundle.history.unverified_competitor_count {
        Some(0) => ("excluded", Some(0u64)),
        Some(count) => ("unverified", Some(count)),
        None => ("unknown", None),
    };
    if competitor_scope == "unknown" {
        failures.push("competitor_scope_unknown".into());
    }

    let mut all_failures = failures;
    if let Some(core) = matrix_core.as_ref() {
        for failure in &core.failures {
            push_unique(&mut all_failures, failure.clone());
        }
    }
    for failure in role_reasons.iter().chain(history_reasons.iter()) {
        push_unique(&mut all_failures, failure.clone());
    }

    let role_ok = role_reasons.is_empty() && evidence_ok;
    let history_ok = history_reasons.is_empty() && evidence_ok;
    // 这里能证明的只是 **A/B 反目标排他**：矩阵失败项已包含"同帧按反目标
    // 别名对位必须 not_tail"的检查，history_ok 包含 A/B 记录完整/夹读/尾部
    // 对齐（对齐按 role+正文摘要序列，角色序列对位同时成立）。范围外未读
    // 线程与这条判定无关，只能由 competitorScope 独立如实报告，不能拿来
    // 冒充"全局已排除"。
    let matrix_ok = matrix_core
        .as_ref()
        .is_some_and(|core| core.failures.is_empty());
    let exclusivity = if matrix_ok && history_ok {
        "a_b_exclusive"
    } else {
        "unproven"
    };
    let same_window = matrix_core
        .as_ref()
        .is_some_and(|core| core.same_window_bottom);
    let bracket = matrix_core
        .as_ref()
        .map(|core| core.bracket_summary)
        .unwrap_or("unverified");
    let off_bottom = matrix_core
        .as_ref()
        .and_then(|core| core.off_bottom.clone());
    // 矩阵帧报告补上角色来源（同一文件顺序，两者都按 bundle.frames 顺序产出）。
    let frames: Vec<serde_json::Value> = match matrix_core.as_ref() {
        Some(core) => core
            .frames
            .iter()
            .zip(role_frames.iter())
            .map(|(matrix_frame, role_frame)| {
                let mut merged = matrix_frame.clone();
                if let Some(role_source) = role_frame.get("roleSource") {
                    merged["roleSource"] = role_source.clone();
                }
                merged
            })
            .collect(),
        None => role_frames.clone(),
    };
    let matrix_id = matrix_core
        .as_ref()
        .map(|core| core.matrix_id.clone())
        .unwrap_or_else(|| "unnamed".to_string());
    let positive_targets = matrix_core
        .as_ref()
        .map(|core| core.positive_targets.clone())
        .unwrap_or_default();
    let anti_targets = matrix_core
        .as_ref()
        .map(|core| core.anti_targets.clone())
        .unwrap_or_default();
    let ready = all_failures.is_empty();
    // ---------- 生产口径（离线证据的边界） ----------
    // 离线四帧能证明的是「采集当时 A/B 结构与角色/历史成立、且采集声明了
    // 竞争范围」。`productionCurrentAExclusive` 只在整份 T6-W1 检查通过
    // **且**竞争范围完全排除时为 true：`a_b_exclusive` 本身不是生产口径，
    // `unverified`/`unknown` 一律 false（范围外未读线程不能被离线矩阵洗白）。
    //
    // `sendable` 恒为 false：离线 bundle 没有与当前窗口同一时刻的活索引、
    // 前台、生产结构档案与空稿证据，不能授权发送；真正放行只由
    // `--preflight-current-a` 现场计算。`productionNote` 明示这一点。
    let production_current_a_exclusive = ready && competitor_scope == "excluded";
    let sendable = false;
    let report = serde_json::json!({
        "schema": "tuvis.uia.t6-w1-verification.v1",
        "t6W1Ready": ready,
        "roleSource": if role_ok { "proven" } else { "unproven" },
        "formalHistory": if history_ok { "proven" } else { "unproven" },
        "formalHistoryExclusivity": exclusivity,
        "sameDigestDomain": same_digest_domain,
        "competitorScope": competitor_scope,
        "competitorCount": competitor_count,
        "competitorUsedAsProof": false,
        "usedAsProof": false,
        "productionCurrentAExclusive": production_current_a_exclusive,
        "sendable": sendable,
        "productionNote": "offline_matrix_does_not_authorize_send",
        "aIdentityBasis": "content_and_role_alignment",
        "sameWindow": if same_window { "proven" } else { "unproven" },
        "bracket": bracket,
        "offBottom": off_bottom,
        "matrixId": matrix_id,
        "positiveTargets": positive_targets,
        "antiTargets": anti_targets,
        "packageFamily": capture_family,
        "packageVersion": capture_version,
        "scopeBindingDigest": scope_binding,
        "captureToolSha256": capture_tool_sha256,
        "verifierToolSha256": verifier_tool_sha256,
        "bundleSha256": source_sha256,
        "profileSha256": profile_sha256,
        "profileSampleDigest": profile_sample_digest,
        // 四帧时间跨度（毫秒）；时间不齐时为 null。`frameTimesPresent` 是
        // 带有效 captured_at 的帧数（0..=frames.len()）。
        "captureSpanMs": capture_span_ms,
        "frameTimesPresent": frame_times_present,
        "profileRuleDigest": profile_rule_digest,
        "replayVersion": replay_version,
        // 生效档案声明的双 UI 变体；旧档案/未装载时为 null。
        "uiVariant": effective_profile.ui_variant.map(|variant| variant.code()),
        "frames": frames,
        "failures": all_failures.clone(),
    });
    T6W1Outcome {
        report,
        ready,
        failures: all_failures,
    }
}

fn verify_t6_w1_command() -> std::process::ExitCode {
    let args = match parse_verify_t6_w1_args() {
        Ok(args) => args,
        Err(code) => {
            eprintln!("UIA_BLOCKED {code}");
            return std::process::ExitCode::FAILURE;
        }
    };
    // 报告也是产物：不得与任何输入（bundle/profile）同路径，也不覆盖既有文件。
    if let Some(report) = args.report_path.as_deref() {
        if same_output_path(report, &args.path) || same_output_path(report, &args.profile_path) {
            eprintln!("UIA_BLOCKED report_path_aliases_input");
            return std::process::ExitCode::FAILURE;
        }
    }
    let outcome = match std::fs::read_to_string(&args.path) {
        Ok(raw) => run_t6_w1_checks(
            &raw,
            T6W1ProfileSource::File(&args.profile_path),
            &args.expect_package,
            args.capture_tool_sha256.as_deref(),
        ),
        Err(_) => t6_w1_failure_outcome("bundle_read_failed"),
    };
    match serde_json::to_string(&outcome.report) {
        Ok(json) => println!("T6_W1_RESULT_JSON: {json}"),
        Err(_) => {
            eprintln!("T6_W1_RESULT=FAIL");
            eprintln!("T6_W1_FAILED: report_serialize_failed");
            return std::process::ExitCode::FAILURE;
        }
    }
    let mut report_written = true;
    if let Some(path) = args.report_path.as_deref() {
        let pretty = serde_json::to_string_pretty(&outcome.report).unwrap_or_default();
        match write_new_output(path, &pretty) {
            Ok(()) => println!("T6_W1_REPORT: written=true path={path}"),
            Err(_) => {
                eprintln!("T6_W1_REPORT: written=false reason=write");
                report_written = false;
            }
        }
    }
    if outcome.ready && report_written {
        println!("T6_W1_RESULT=PASS");
        std::process::ExitCode::SUCCESS
    } else {
        println!("T6_W1_RESULT=FAIL");
        for failure in &outcome.failures {
            eprintln!("T6_W1_FAILED: {failure}");
        }
        if !report_written && outcome.failures.is_empty() {
            eprintln!("T6_W1_FAILED: report_write_failed");
        }
        std::process::ExitCode::FAILURE
    }
}

/// `--register-profile <bundle> --profile <json> --expect-package <family:version>
///  --json-out <path> --rust-out <path> [--capture-tool-sha256 <64hex>]
///  [--report <json>]`
#[derive(Debug)]
struct RegisterProfileArgs {
    path: String,
    profile_path: String,
    expect_package: (String, String),
    json_out: String,
    rust_out: String,
    /// 采集时冻结的工具哈希；语义与 `--verify-t6-w1` 相同。
    capture_tool_sha256: Option<String>,
    report_path: Option<String>,
}

fn parse_register_profile_args() -> Result<RegisterProfileArgs, &'static str> {
    use multi_agents_manager_lib::services::codex_desktop_uia_proof::{
        is_safe_package_version, is_safe_sha256_hex, is_safe_structural_token,
    };
    let path = std::env::args()
        .nth(2)
        .filter(|path| !path.is_empty())
        .ok_or("missing_register_profile_bundle_path")?;
    let mut profile_path: Option<String> = None;
    let mut expect_package: Option<(String, String)> = None;
    let mut json_out: Option<String> = None;
    let mut rust_out: Option<String> = None;
    let mut capture_tool_sha256: Option<String> = None;
    let mut report_path: Option<String> = None;
    let mut index = 3;
    while let Some(flag) = std::env::args().nth(index) {
        index += 1;
        match flag.as_str() {
            "--profile" => {
                let Some(value) = std::env::args()
                    .nth(index)
                    .filter(|value| !value.is_empty())
                else {
                    return Err("missing_register_profile_profile_path");
                };
                profile_path = Some(value);
                index += 1;
            }
            "--expect-package" => {
                let Some(value) = std::env::args().nth(index) else {
                    return Err("missing_register_profile_expect_package");
                };
                let Some((family, version)) = value.split_once(':') else {
                    return Err("invalid_register_profile_expect_package");
                };
                if !is_safe_structural_token(family) || !is_safe_package_version(version) {
                    return Err("invalid_register_profile_expect_package");
                }
                expect_package = Some((family.to_string(), version.to_string()));
                index += 1;
            }
            "--json-out" => {
                let Some(value) = std::env::args()
                    .nth(index)
                    .filter(|value| !value.is_empty())
                else {
                    return Err("missing_register_profile_json_out");
                };
                json_out = Some(value);
                index += 1;
            }
            "--rust-out" => {
                let Some(value) = std::env::args()
                    .nth(index)
                    .filter(|value| !value.is_empty())
                else {
                    return Err("missing_register_profile_rust_out");
                };
                rust_out = Some(value);
                index += 1;
            }
            "--capture-tool-sha256" => {
                let Some(value) = std::env::args()
                    .nth(index)
                    .filter(|value| !value.is_empty())
                else {
                    return Err("missing_register_profile_capture_tool_sha256");
                };
                if !is_safe_sha256_hex(&value) {
                    return Err("invalid_register_profile_capture_tool_sha256");
                }
                capture_tool_sha256 = Some(value);
                index += 1;
            }
            "--report" => {
                let Some(value) = std::env::args()
                    .nth(index)
                    .filter(|value| !value.is_empty())
                else {
                    return Err("missing_register_profile_report_path");
                };
                report_path = Some(value);
                index += 1;
            }
            _ => return Err("invalid_register_profile_option"),
        }
    }
    let Some(profile_path) = profile_path else {
        return Err("missing_register_profile_profile_path");
    };
    let Some(expect_package) = expect_package else {
        return Err("missing_register_profile_expect_package");
    };
    let Some(json_out) = json_out else {
        return Err("missing_register_profile_json_out");
    };
    let Some(rust_out) = rust_out else {
        return Err("missing_register_profile_rust_out");
    };
    Ok(RegisterProfileArgs {
        path,
        profile_path,
        expect_package,
        json_out,
        rust_out,
        capture_tool_sha256,
        report_path,
    })
}

fn marker_attribute_variant(
    attribute: multi_agents_manager_lib::services::codex_desktop_uia_proof::RawMarkerAttribute,
) -> &'static str {
    use multi_agents_manager_lib::services::codex_desktop_uia_proof::RawMarkerAttribute;
    match attribute {
        RawMarkerAttribute::AutomationId => "AutomationId",
        RawMarkerAttribute::ClassToken => "ClassToken",
    }
}

fn content_role_variant(role: ContentRole) -> &'static str {
    match role {
        ContentRole::User => "User",
        ContentRole::Assistant => "Assistant",
    }
}

fn container_kind_variant(
    kind: multi_agents_manager_lib::services::codex_desktop_uia_proof::MessageContainerKind,
) -> &'static str {
    use multi_agents_manager_lib::services::codex_desktop_uia_proof::MessageContainerKind;
    match kind {
        MessageContainerKind::QuestionCard => "QuestionCard",
        MessageContainerKind::ApprovalCard => "ApprovalCard",
        MessageContainerKind::Tool => "Tool",
    }
}

/// 生成可直接粘贴进 `codex_desktop_uia_windows.rs` 的已登记档案常量文本。
///
/// 标记/角色/边界类型一律用 `crate::services::codex_desktop_uia_proof::...`
/// 全限定路径；`StructureReaderProfile` / `StructuralMarker` 由目标 `real`
/// 模块自身在作用域内提供。`expected_scope_digest` 绑定采集时的有序 A/B 范围。
fn render_structure_profile_rust(
    profile: &RawProfileDeclaration,
    expected_scope_digest: &str,
) -> String {
    let mut out = String::new();
    out.push_str("// 由 uia_smoke --register-profile 生成：sample_digest 绑定 bundle 原始字节的\n");
    out.push_str(&format!(
        "// sha256_prefix12（域 {}）；rule_digest={} 为规则字段现算摘要。\n",
        multi_agents_manager_lib::services::codex_desktop_uia_proof::RAW_SAMPLE_DIGEST_DOMAIN_SOURCE_FILE,
        profile.rule_digest.as_deref().unwrap_or(""),
    ));
    out.push_str(&format!(
        "// expected_scope_digest={expected_scope_digest} 绑定采集时的有序 A/B 范围。\n"
    ));
    out.push_str("// 粘贴到 codex_desktop_uia_windows.rs 的 real 模块；本工具不自动改源码。\n");
    out.push_str("pub(crate) const TARGET_STRUCTURE_PROFILE: StructureReaderProfile = StructureReaderProfile {\n");
    out.push_str(&format!(
        "    package_family: {:?},\n",
        profile.package_family.as_deref().unwrap_or("")
    ));
    out.push_str(&format!(
        "    package_build: {:?},\n",
        profile.package_build.as_deref().unwrap_or("")
    ));
    out.push_str(&format!(
        "    expected_scope_digest: {expected_scope_digest:?},\n"
    ));
    out.push_str(&format!(
        "    build_registered: {},\n",
        profile.build_registered
    ));
    out.push_str("    role_markers: &[\n");
    for marker in &profile.role_markers {
        out.push_str(&format!(
            "        StructuralMarker {{ attribute: crate::services::codex_desktop_uia_proof::RawMarkerAttribute::{}, token: {:?}, role: Some(crate::services::codex_desktop_uia_proof::ContentRole::{}), kind: None, layer: {:?} }},\n",
            marker_attribute_variant(marker.attribute),
            marker.token,
            content_role_variant(marker.role),
            marker.layer.as_deref().unwrap_or("list_child"),
        ));
    }
    out.push_str("    ],\n");
    out.push_str("    break_markers: &[\n");
    for marker in &profile.break_markers {
        out.push_str(&format!(
            "        StructuralMarker {{ attribute: crate::services::codex_desktop_uia_proof::RawMarkerAttribute::{}, token: {:?}, role: None, kind: Some(crate::services::codex_desktop_uia_proof::MessageContainerKind::{}), layer: {:?} }},\n",
            marker_attribute_variant(marker.attribute),
            marker.token,
            container_kind_variant(marker.kind),
            marker.layer.as_deref().unwrap_or("list_child"),
        ));
    }
    out.push_str("    ],\n");
    out.push_str("    decoration_markers: &[\n");
    for marker in &profile.decoration_markers {
        out.push_str(&format!(
            "        StructuralMarker {{ attribute: crate::services::codex_desktop_uia_proof::RawMarkerAttribute::{}, token: {:?}, role: None, kind: None, layer: {:?} }},\n",
            marker_attribute_variant(marker.attribute),
            marker.token,
            marker.layer.as_deref().unwrap_or("list_child"),
        ));
    }
    out.push_str("    ],\n");
    out.push_str("    break_rules: &[\n");
    for rule in &profile.break_rules {
        out.push_str(&format!("        {:?},\n", rule));
    }
    out.push_str("    ],\n");
    out.push_str(&format!(
        "    sample_digest: {:?},\n",
        profile.sample_digest.as_deref().unwrap_or("")
    ));
    out.push_str("    replay_sample_verified: true,\n");
    out.push_str(&format!(
        "    replay_version: {},\n",
        profile.replay_version
    ));
    // 双 UI 变体：粘回 `StructureReaderProfile` 后必须仍可编译，且与档案
    // 声明逐字一致（规则摘要已含 variant，不在这里重算）。
    let ui_variant = match profile.ui_variant {
        Some(RawUiVariant::ChatGpt) => {
            "Some(crate::services::codex_desktop_uia_proof::RawUiVariant::ChatGpt)"
        }
        Some(RawUiVariant::Codex) => {
            "Some(crate::services::codex_desktop_uia_proof::RawUiVariant::Codex)"
        }
        None => "None",
    };
    out.push_str(&format!("    ui_variant: {ui_variant},\n"));
    // 登记后锁定的拓扑来源：Codex 必须为 Some；旧档案保持 None。
    let expected_scope_origin = match profile.expected_scope_origin {
        Some(RawScopeRootOrigin::ComposerAncestor) => {
            "Some(crate::services::codex_desktop_uia_proof::RawScopeRootOrigin::ComposerAncestor)"
        }
        Some(RawScopeRootOrigin::ComposerSiblingLca) => {
            "Some(crate::services::codex_desktop_uia_proof::RawScopeRootOrigin::ComposerSiblingLca)"
        }
        None => "None",
    };
    out.push_str(&format!(
        "    expected_scope_origin: {expected_scope_origin},\n"
    ));
    out.push_str("};\n");
    out
}

/// 输出路径的规范化键：父目录 canonicalize + 文件名。
///
/// 输出文件通常尚不存在，不能 canonicalize 整个路径；父目录规范化后按
/// 「目录 + 文件名」比较即可识别同路径别名。
fn output_path_key(path: &str) -> Option<(std::path::PathBuf, String)> {
    let path = std::path::Path::new(path);
    let file_name = path.file_name()?.to_string_lossy().into_owned();
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => std::path::Path::new("."),
    };
    let parent = std::fs::canonicalize(parent).ok()?;
    Some((parent, file_name))
}

/// 两个路径是否指向同一输出目标（Windows 文件名大小写不敏感）。
fn same_output_path(left: &str, right: &str) -> bool {
    match (output_path_key(left), output_path_key(right)) {
        (Some((left_dir, left_name)), Some((right_dir, right_name))) => {
            left_dir == right_dir
                && if cfg!(windows) {
                    left_name.eq_ignore_ascii_case(&right_name)
                } else {
                    left_name == right_name
                }
        }
        // 父目录无法规范化时退回原始字符串比较（至少拦住显式同串）。
        _ => left == right,
    }
}

/// 写一份新产物：目标已存在即失败，绝不截断/覆盖既有文件。
///
/// `create_new(true)` 在 Windows 与 Unix 上都表现为「已存在即失败」，
/// 且失败发生在任何写入之前，原文件保持逐字节不变。
fn write_new_output(path: &str, contents: &str) -> std::io::Result<()> {
    use std::io::Write;
    // 先写同目录临时文件，完整落盘后再以不覆盖方式发布：写入中途失败不会留下
    // 半成品正式产物。Windows `rename` 对已存在目标会失败（预检之外再兜一层）。
    let target = std::path::Path::new(path);
    let parent = target.parent().unwrap_or_else(|| std::path::Path::new("."));
    let name = target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "out".into());
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_nanos())
        .unwrap_or(0);
    let temp = parent.join(format!(".{name}.tuvis-tmp-{}-{stamp}", std::process::id()));
    let mut created = false;
    let result = (|| -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        created = true;
        file.write_all(contents.as_bytes())?;
        file.sync_all()?;
        // 硬链接在目标已存在时失败（Windows/Unix 同语义），既原子发布又保持
        // “绝不覆盖既有产物”；随后删掉临时名，正式文件保留同一 inode/内容。
        std::fs::hard_link(&temp, target)?;
        let _ = std::fs::remove_file(&temp);
        Ok(())
    })();
    if result.is_err() && created {
        // 只回收本次成功创建的临时文件；create_new 冲突不能误删别人的路径。
        let _ = std::fs::remove_file(&temp);
    }
    result
}

/// 输出目标是否已存在（含悬空链接；只 stat 不打开）。
fn output_already_exists(path: &str) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

fn register_profile_command() -> std::process::ExitCode {
    use multi_agents_manager_lib::services::codex_desktop_uia_proof::{
        parse_profile_declaration, sha256_hex,
    };

    fn fail(reason: &str, failure: &str) -> std::process::ExitCode {
        eprintln!("REGISTER_PROFILE_FAILED: reason={reason}");
        eprintln!("REGISTER_PROFILE_FAILURE: {failure}");
        std::process::ExitCode::FAILURE
    }

    let args = match parse_register_profile_args() {
        Ok(args) => args,
        Err(code) => return fail("invalid_args", code),
    };
    // 输出（json-out / rust-out / report）不得与 bundle/profile 输入同路径，
    // 也不得彼此同路径：登记只写新产物，不覆盖任何输入或既有产物。
    let mut outputs = vec![args.json_out.as_str(), args.rust_out.as_str()];
    if let Some(report) = args.report_path.as_deref() {
        outputs.push(report);
    }
    for (index, output) in outputs.iter().enumerate() {
        if same_output_path(output, &args.path) || same_output_path(output, &args.profile_path) {
            return fail("invalid_args", "output_path_aliases_input");
        }
        if outputs[..index]
            .iter()
            .any(|previous| same_output_path(output, previous))
        {
            return fail("invalid_args", "output_paths_equal");
        }
        // 预先拒绝既有目标：失败时任何原文件都不被触碰。
        if output_already_exists(output) {
            return fail("output_exists", "output_already_exists");
        }
    }
    // 先读 bundle 取得实际采集身份与原始字节；"仅规则"档案随后规范化为
    // 绑定这份字节的已登记档，调用方不必预计算 sample_digest。
    // 这份 `raw` 同时用于 sample_digest 绑定、T6-W1 检查与产物生成，验证时
    // 不再按路径重读，避免"检查的字节"与"登记的字节"不是同一份。
    let raw = match std::fs::read_to_string(&args.path) {
        Ok(raw) => raw,
        Err(_) => return fail("t6_w1_not_ready", "bundle_read_failed"),
    };
    let bundle = match parse_raw_frame_bundle(&raw) {
        Ok(bundle) => bundle,
        Err(refusal) => {
            return fail(
                "t6_w1_not_ready",
                &format!("bundle_parse_failed:{}", refusal.code()),
            )
        }
    };
    let external_raw = match std::fs::read_to_string(&args.profile_path) {
        Ok(raw) => raw,
        Err(_) => return fail("t6_w1_not_ready", "profile_read_failed"),
    };
    let external = match parse_profile_declaration(&external_raw) {
        Ok(profile) => profile,
        Err(refusal) if refusal.code() == "raw_frame_rule_digest_mismatch" => {
            return fail("t6_w1_not_ready", "profile_rule_digest_mismatch")
        }
        Err(refusal) => {
            return fail(
                "t6_w1_not_ready",
                &format!("profile_invalid:{}", refusal.code()),
            )
        }
    };
    if bundle.capture.package_family.is_none() || bundle.capture.package_version.is_none() {
        return fail("t6_w1_not_ready", "package_unrecorded");
    }
    // 外部档案显式声明采集范围时，先于 normalize 核对：normalize 会写入
    // bundle 身份，不能借此静默覆盖冲突声明。
    let capture_scope_binding = bundle.capture.scope_binding.clone().unwrap_or_default();
    if external
        .expected_scope_digest
        .as_deref()
        .is_some_and(|expected| expected != capture_scope_binding)
    {
        return fail("t6_w1_not_ready", "profile_scope_binding_mismatch");
    }
    // 外部显式包身份/回放版本/规则摘要不得被 normalize 静默覆盖；必须在写产物前
    // 用原始声明核对。
    if external
        .package_family
        .as_deref()
        .zip(bundle.capture.package_family.as_deref())
        .is_some_and(|(declared, actual)| !declared.eq_ignore_ascii_case(actual))
    {
        return fail("t6_w1_not_ready", "profile_package_mismatch");
    }
    if external
        .package_build
        .as_deref()
        .zip(bundle.capture.package_version.as_deref())
        .is_some_and(|(declared, actual)| declared != actual)
    {
        return fail("t6_w1_not_ready", "profile_package_mismatch");
    }
    if external.replay_version != 0
        && external.replay_version
            != multi_agents_manager_lib::services::codex_desktop_uia_proof::RAW_FRAME_VERSION
    {
        return fail("t6_w1_not_ready", "profile_replay_version_mismatch");
    }
    if external.rule_digest.as_deref().is_some_and(|digest| {
        !multi_agents_manager_lib::services::codex_desktop_uia_proof::is_safe_sha256_hex(digest)
            || digest != external.compute_rule_digest()
    }) {
        return fail("t6_w1_not_ready", "profile_rule_digest_mismatch");
    }
    let bundle_origin = match consistent_scope_root_origin(
        bundle.frames.iter().map(|frame| frame.scope_root_origin),
    ) {
        Ok(origin) => origin,
        Err(code) => return fail("t6_w1_not_ready", code),
    };
    let strict_profile = normalize_profile(
        &external,
        &bundle.capture,
        bundle_origin,
        Some(raw.as_str()),
    );
    // 与 --verify-t6-w1 完全相同的检查（同一函数，同一份 raw 字节与档案源）。
    let outcome = run_t6_w1_checks(
        &raw,
        T6W1ProfileSource::Parsed {
            profile: &strict_profile,
            source: &external_raw,
        },
        &args.expect_package,
        args.capture_tool_sha256.as_deref(),
    );
    if !outcome.ready {
        let first = outcome
            .failures
            .first()
            .map(String::as_str)
            .unwrap_or("t6_w1_not_ready");
        return fail("t6_w1_not_ready", first);
    }
    let profile_json = match serde_json::to_string_pretty(&strict_profile) {
        Ok(json) => json,
        Err(_) => return fail("serialize_failed", "profile_serialize_failed"),
    };
    // 所有产物都用 create_new：预检之后仍不接受覆盖（防竞态与别名绕过）；
    // 后续写入失败时回收本次已写出的新文件，原文件始终不变。
    if write_new_output(&args.json_out, &profile_json).is_err() {
        return fail("write_failed", "json_out_write_failed");
    }
    let rust_text = render_structure_profile_rust(
        &strict_profile,
        bundle.capture.scope_binding.as_deref().unwrap_or(""),
    );
    if write_new_output(&args.rust_out, &rust_text).is_err() {
        let _ = std::fs::remove_file(&args.json_out);
        return fail("write_failed", "rust_out_write_failed");
    }
    if let Some(path) = args.report_path.as_deref() {
        let pretty = serde_json::to_string_pretty(&outcome.report).unwrap_or_default();
        match write_new_output(path, &pretty) {
            Ok(()) => println!("REGISTER_PROFILE_REPORT: written=true path={path}"),
            Err(_) => eprintln!("REGISTER_PROFILE_REPORT: written=false reason=write"),
        }
    }
    println!("REGISTER_PROFILE_RESULT=PASS");
    println!(
        "PROFILE_RULE_DIGEST={}",
        strict_profile.rule_digest.as_deref().unwrap_or("")
    );
    println!(
        "PROFILE_JSON_SHA256={}",
        sha256_hex(profile_json.as_bytes())
    );
    println!("RUST_OUT_SHA256={}", sha256_hex(rust_text.as_bytes()));
    std::process::ExitCode::SUCCESS
}

/// 生产结构档案状态：只读、不初始化 provider/COM；`available=false` 也 exit 0
/// （写资格由调用方判，本命令只报告事实）。
fn profile_status_command() -> std::process::ExitCode {
    let status =
        multi_agents_manager_lib::services::codex_desktop_uia_windows::real::structure_profile_status();
    let report = serde_json::json!({
        "available": status.available,
        "package_family": status.package_family,
        "package_build": status.package_build,
        // 登记档绑定的采集范围 vs 当前进程解析出的范围（均为 64 hex 或空）。
        "scope_binding": status.scope_binding,
        "expected_scope_digest": status.expected_scope_digest,
        "rule_digest": status.rule_digest,
        "replay_version": status.replay_version,
        "sample_digest": status.sample_digest,
        "role_marker_count": status.role_marker_count,
        "break_rule_count": status.break_rule_count,
        // 双 UI 变体声明：`"chat_gpt"` / `"codex"` / null（未登记或旧档案）。
        "ui_variant": status.ui_variant.map(|variant| variant.code()),
        // 登记后锁定的拓扑来源：`"composer_ancestor"` / `"composer_sibling_lca"` / null。
        "expected_scope_origin": status
            .expected_scope_origin
            .map(|origin| origin.code()),
    });
    match serde_json::to_string(&report) {
        Ok(json) => {
            println!("PROFILE_STATUS_JSON: {json}");
            std::process::ExitCode::SUCCESS
        }
        Err(_) => {
            eprintln!("PROFILE_STATUS_JSON: serialize_failed");
            std::process::ExitCode::FAILURE
        }
    }
}

/// 旧版脱敏 `ContentTailObservation` 回放：不触桌面、不读真实历史。
fn replay_legacy_structure() -> std::process::ExitCode {
    let Some(path) = std::env::args().nth(2).filter(|path| !path.is_empty()) else {
        eprintln!("UIA_BLOCKED missing_structure_sample_path");
        return std::process::ExitCode::FAILURE;
    };
    match std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<ContentTailObservation>(&raw).ok())
    {
        Some(observation) => {
            let verdict = classify_content_tail(&observation);
            println!(
                "STRUCTURE_REPLAY: {}",
                content_structure_line(&observation, &verdict)
            );
            std::process::ExitCode::SUCCESS
        }
        None => {
            eprintln!("UIA_BLOCKED invalid_structure_sample");
            std::process::ExitCode::FAILURE
        }
    }
}

/// 四帧结构档案离线复算。完全不初始化 provider/COM，不触桌面、不读正文。
///
/// 退出码：
/// * `0` = 四帧底边回归（同窗、时间递增、滚动 100/100/100/<100、正文计数
///   48/64/48/58、A1==A3 有序、A1!=B、交集 42/0、第 4 帧因离底拒绝）通过；
///   即使角色/历史不足也返回 0，报告里 `t6Ready=false` 并列出最小缺证。
/// * `1` = 读取/解析/结构复算失败，或上述回归不成立。
fn analyze_ab_structure_command() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(2).collect();
    let (input, report_path) = match args.as_slice() {
        [input] if !input.is_empty() && !input.starts_with("--") => (input.clone(), None),
        [input, flag, report]
            if !input.is_empty()
                && !input.starts_with("--")
                && flag.as_str() == "--report"
                && !report.is_empty() =>
        {
            (input.clone(), Some(report.clone()))
        }
        _ => {
            eprintln!("UIA_BLOCKED invalid_analyze_ab_structure_args");
            return std::process::ExitCode::FAILURE;
        }
    };
    let bytes = match std::fs::read(&input) {
        Ok(bytes) => bytes,
        Err(_) => {
            eprintln!("AB_ANALYSIS: parsed=false reason=read_failed");
            return std::process::ExitCode::FAILURE;
        }
    };
    let input_bytes = bytes.len();
    // sha2 0.11 的 digest 返回 hybrid-array，不实现 LowerHex；显式编码为小写 hex。
    let input_sha256 = Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let raw = match String::from_utf8(bytes) {
        Ok(raw) => raw,
        Err(_) => {
            eprintln!("AB_ANALYSIS: parsed=false code=parse_failed detail=utf8_invalid");
            return std::process::ExitCode::FAILURE;
        }
    };
    let analysis = match analyze_ab_structure(&raw) {
        Ok(analysis) => analysis,
        Err(refusal) => {
            eprintln!(
                "AB_ANALYSIS: parsed=false code={} detail={}",
                refusal.code(),
                refusal.detail()
            );
            return std::process::ExitCode::FAILURE;
        }
    };
    println!("AB_ANALYSIS: parsed=true sha256={input_sha256} bytes={input_bytes}");
    for line in summary_lines(&analysis) {
        println!("{line}");
    }
    let passed = analysis.structural_regression_passed;
    let report = AbOfflineReport::new(input, input_sha256, input_bytes, analysis);
    if let Some(path) = report_path {
        let json = match serde_json::to_string_pretty(&report) {
            Ok(json) => json,
            Err(_) => {
                eprintln!("AB_REPORT: written=false reason=serialize_failed");
                return std::process::ExitCode::FAILURE;
            }
        };
        if std::fs::write(&path, json).is_err() {
            eprintln!("AB_REPORT: written=false reason=write_failed");
            return std::process::ExitCode::FAILURE;
        }
        println!("AB_REPORT: written=true path={path}");
    }
    if passed {
        std::process::ExitCode::SUCCESS
    } else {
        eprintln!("AB_ANALYSIS: structural_regression_passed=false");
        std::process::ExitCode::FAILURE
    }
}

/// `--discover-markers <raw1.json> [<raw2.json> ...]`：位置参数，至少一份。
fn parse_discover_markers_args() -> Result<Vec<String>, &'static str> {
    let mut paths: Vec<String> = Vec::new();
    let mut index = 2;
    while let Some(value) = std::env::args().nth(index) {
        index += 1;
        if value.is_empty() {
            return Err("missing_discover_markers_path");
        }
        if value.starts_with("--") {
            return Err("invalid_discover_markers_option");
        }
        paths.push(value);
    }
    if paths.is_empty() {
        return Err("missing_discover_markers_path");
    }
    Ok(paths)
}

/// 打印历史反查报告的可读摘要（不含正文/摘要/线程 ID/Name）。
fn discover_markers_summary(report: &RawHistoryMarkerDiscovery) {
    let skipped = report
        .frames
        .iter()
        .filter(|frame| frame.skip_reason.is_some())
        .count();
    println!(
        "DISCOVER_MARKERS: frames={} skipped={} role_candidates={} decoration_candidates={} diagnostic_candidates={} tokens={}",
        report.frames.len(),
        skipped,
        report.role_candidates.len(),
        report.decoration_candidates.len(),
        report.diagnostic_candidates.len(),
        report.tokens.len(),
    );
    for frame in &report.frames {
        println!(
            "DISCOVER_MARKERS_FRAME: alias={} target={} list={} direct={} user={} assistant={} ambiguous={} unmatched={} no_body={} skip={}",
            frame.frame_alias,
            frame.target_alias.as_deref().unwrap_or("-"),
            frame.list_container_id.as_deref().unwrap_or("-"),
            frame.direct_children,
            frame.user_children,
            frame.assistant_children,
            frame.ambiguous_digest_children,
            frame.unmatched_body_children,
            frame.no_body_children,
            frame.skip_reason.as_deref().unwrap_or("-"),
        );
    }
    for candidate in &report.role_candidates {
        let role = match candidate.provisional_role {
            ContentRole::User => "user",
            ContentRole::Assistant => "assistant",
        };
        println!(
            "DISCOVER_MARKERS_ROLE: role={role} attribute={} token={:?} hits={} layer={} diagnostic_only={} frames={}",
            candidate.attribute.code(),
            candidate.token,
            candidate.hits,
            candidate.layer,
            candidate.diagnostic_only,
            candidate.frames.join(","),
        );
    }
    for candidate in &report.decoration_candidates {
        println!(
            "DISCOVER_MARKERS_DECORATION: attribute={} token={:?} observations={} frames={}",
            candidate.attribute.code(),
            candidate.token,
            candidate.observations,
            candidate.frames.join(","),
        );
    }
    for candidate in &report.diagnostic_candidates {
        let role = match candidate.provisional_role {
            ContentRole::User => "user",
            ContentRole::Assistant => "assistant",
        };
        println!(
            "DISCOVER_MARKERS_DIAGNOSTIC: role={role} attribute={} token={:?} hits={} layer={} frames={}",
            candidate.attribute.code(),
            candidate.token,
            candidate.hits,
            candidate.layer,
            candidate.frames.join(","),
        );
    }
    if !report.diagnostics.is_empty() {
        println!(
            "DISCOVER_MARKERS_DIAGNOSTICS: {}",
            report.diagnostics.join(",")
        );
    }
}

/// 纯离线历史反查：逐个解析 `RawFrameBundle`，调用
/// [`discover_markers_from_history`] 输出机器可读 JSON 与可读摘要。
///
/// 不初始化 provider/COM、不启动 Codex、不读正文、不写文件。任一输入读取或
/// 解析失败即 exit 1（部分输入静默跳过会掩盖路径/版本错误）。
fn discover_markers_command() -> std::process::ExitCode {
    let paths = match parse_discover_markers_args() {
        Ok(paths) => paths,
        Err(code) => {
            eprintln!("UIA_BLOCKED {code}");
            return std::process::ExitCode::FAILURE;
        }
    };
    let mut bundles: Vec<RawFrameBundle> = Vec::with_capacity(paths.len());
    for (index, path) in paths.iter().enumerate() {
        let input = index + 1;
        let raw = match std::fs::read_to_string(path) {
            Ok(raw) => raw,
            Err(_) => {
                eprintln!("DISCOVER_MARKERS_FAILED: reason=read_failed input={input}");
                return std::process::ExitCode::FAILURE;
            }
        };
        match parse_raw_frame_bundle(&raw) {
            Ok(bundle) => bundles.push(bundle),
            Err(refusal) => {
                eprintln!(
                    "DISCOVER_MARKERS_FAILED: reason=parse_failed code={} input={input}",
                    refusal.code()
                );
                return std::process::ExitCode::FAILURE;
            }
        }
    }
    let report = discover_markers_from_history(&bundles);
    match serde_json::to_string(&report) {
        Ok(json) => println!("DISCOVER_MARKERS_JSON: {json}"),
        Err(_) => {
            eprintln!("DISCOVER_MARKERS_FAILED: reason=serialize_failed");
            return std::process::ExitCode::FAILURE;
        }
    }
    discover_markers_summary(&report);
    std::process::ExitCode::SUCCESS
}

/// 结构标记候选的单行脱敏格式（属性/来源/token/次数/角色）。
fn marker_candidates_line(
    candidates: &[multi_agents_manager_lib::services::codex_desktop_uia_proof::RawMarkerCandidate],
) -> String {
    candidates
        .iter()
        .map(|candidate| {
            format!(
                "{}:{}:{}:{}x{}:{}conflicts={}",
                candidate.code(),
                candidate.attribute.code(),
                candidate.token,
                candidate.occurrences,
                candidate.message_children,
                match candidate.provisional_role {
                    ContentRole::User => "U",
                    ContentRole::Assistant => "A",
                },
                candidate.conflicts,
            )
        })
        .collect::<Vec<_>>()
        .join(";")
}

type ProofEvidence = (WindowSample, ReadOnlyIndex, TargetBinding, &'static str);
type ProofFailure = (&'static str, &'static str);

fn collect_proof(
    approved: &ApprovedWindow,
    thread_id: &str,
    contrast_id: Option<&str>,
    deadline: Instant,
    mut read: impl FnMut() -> ReadOnlyIndex,
    sample: impl FnOnce() -> Result<WindowSample, &'static str>,
) -> Result<ProofEvidence, ProofFailure> {
    let check_budget = || {
        (Instant::now() < deadline)
            .then_some(())
            .ok_or(("freshness", "proof_budget_exhausted"))
    };
    let mut read_snapshot = || {
        let mut index = read();
        // SQLite 查询无 ORDER BY，行序变化本身不是证据变化。
        index
            .records
            .sort_unstable_by(|a, b| a.thread_id.cmp(&b.thread_id));
        index
    };
    let preflight = |id: &str, index: &ReadOnlyIndex, stage| {
        if !index.completeness.is_complete() || !index.same_title_count_reliable {
            return Err((stage, "index_unavailable_or_incomplete"));
        }
        let expected = index
            .records
            .iter()
            .find(|r| r.thread_id == id)
            .and_then(expected_for_record)
            .ok_or((stage, "expected_target_unavailable"))?;
        match preflight_target(&expected, index) {
            PreflightOutcome::Ready(_) => Ok(expected),
            PreflightOutcome::Refused(reason) => Err((stage, reason.code())),
        }
    };

    check_budget()?;
    let before = read_snapshot();
    let expected = preflight(thread_id, &before, "preflight")?;
    let contrast = contrast_id
        .map(|id| preflight(id, &before, "contrast_preflight"))
        .transpose()?;
    check_budget()?;
    let frame = sample().map_err(|code| ("window", code))?;
    check_budget()?;
    let after = read_snapshot();
    check_budget()?;
    // 前台等待之外仍可能在 SQLite/rollout 读取与 UIA 采样之间产生分叉。
    // 前后不一致就丢弃整组证据，不能拿同一帧配某一边的索引继续证明。
    if before != after {
        return Err(("freshness", "index_changed_during_proof"));
    }
    let binding = match prove_target(&expected, approved, &frame, &after) {
        ProofOutcome::Verified(binding) => binding,
        ProofOutcome::Refused(reason) => return Err(("prove", reason.code())),
    };
    let contrast_code = match contrast {
        Some(contrast) => match prove_target(&contrast, approved, &frame, &after) {
            ProofOutcome::Refused(reason) => reason.code(),
            ProofOutcome::Verified(_) => return Err(("contrast", "unexpected_verified")),
        },
        None => "not_requested",
    };
    check_budget()?;
    Ok((frame, after, binding, contrast_code))
}

fn report(tag: &str, obs: &WindowObservation) {
    println!(
        "{tag}: rows={} unknown={} content_msgs={} composer(len={} placeholder={} draft={:?} placeholder_name_matches_value={:?} attachment={:?}) send={:?} busy={:?} pending={:?}",
        obs.sample.rows.len(),
        obs.sample.counts.structural_unknown,
        obs.sample.content_fingerprints.len(),
        obs.composer.value_len,
        obs.composer.placeholder_layer as u8,
        obs.composer.draft,
        obs.composer.placeholder_name_matches_value,
        obs.composer.has_attachment,
        obs.send_control,
        obs.busy,
        obs.pending_request,
    );
    if obs.send_control == SendControl::UniqueEnabled {
        println!("  (send control present and enabled)");
    }
}

/// 结构诊断的单行脱敏格式：类型、关系、顺序、计数、摘要；不含正文。
fn content_structure_line(
    observation: &ContentTailObservation,
    verdict: &ContentTailVerdict,
) -> String {
    let roles: String = observation
        .containers
        .iter()
        .map(|container| match container.role {
            Some(ContentRole::User) => 'U',
            Some(ContentRole::Assistant) => 'A',
            None => '?',
        })
        .collect();
    let role_sources: String = observation
        .containers
        .iter()
        .map(|container| match container.role_source {
            RoleEvidenceSource::StructuralControl => 'S',
            RoleEvidenceSource::TextAnchorOnly => 'T',
            RoleEvidenceSource::Unavailable => '?',
        })
        .collect();
    let kinds: String = observation
        .containers
        .iter()
        .map(|container| container.kind.code().chars().next().unwrap_or('?'))
        .collect();
    let order_ok = observation
        .containers
        .windows(2)
        .all(|pair| pair[0].order < pair[1].order);
    let offscreen = observation
        .containers
        .iter()
        .filter(|container| container.offscreen)
        .count();
    let parents_ok = observation
        .containers
        .iter()
        .filter(|container| {
            container.parent_id.as_deref() == observation.list_container_id.as_deref()
        })
        .count();
    let digests = observation
        .containers
        .iter()
        .map(|container| {
            container
                .body_digest_hex
                .as_deref()
                .map(|hex| hex[..8.min(hex.len())].to_string())
                .unwrap_or_else(|| "-".to_string())
        })
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "verdict={} document={} list={} containers={} parents_ok={}/{} roles={} sources={} kinds={} order_ok={} offscreen={} boundary_last={} scroll_at_end={:?} gap={} digests={}",
        verdict.code(),
        observation.document_recognized,
        observation.list_container_id.is_some(),
        observation.containers.len(),
        parents_ok,
        observation.containers.len(),
        roles,
        role_sources,
        kinds,
        order_ok,
        offscreen,
        observation.boundary.last_container_is_last_child,
        observation.boundary.scroll_at_end,
        match observation.gap {
            ContentGapState::Clean => "clean",
            ContentGapState::Incomplete => "incomplete",
            ContentGapState::Virtualized => "virtualized",
            ContentGapState::BrokenOrder => "broken_order",
            ContentGapState::Unclassified => "unclassified",
        },
        digests,
    )
}

/// 当前内容指纹是否唯一匹配某个完整、未归档 rollout 的正式尾段。
///
/// 只比较角色+正文摘要的顺序，不读标题、不读线程 ID、不输出正文。
fn count_tail_candidates(index: &ReadOnlyIndex, observed: &[ContentFingerprint]) -> usize {
    if observed.len() < 4 {
        return 0;
    }
    index
        .records
        .iter()
        .filter(|record| {
            record.rollout_complete
                && !record.archived
                && record.formal_messages.len() >= observed.len()
                && &record.formal_messages[record.formal_messages.len() - observed.len()..]
                    == observed
        })
        .count()
}

/// 从索引记录构造生产判据使用的期望目标；标题/项目只取哈希，不输出原文。
fn expected_for_record(record: &IndexRecord) -> Option<ExpectedTarget> {
    let label = std::path::Path::new(&record.cwd)
        .file_name()
        .and_then(|s| s.to_str())?;
    Some(ExpectedTarget {
        thread_id: record.thread_id.clone(),
        workspace_key: record.cwd.clone(),
        title_hash: record.title_hash,
        project_label_hash: NonBlankDigest::of_text(label)?,
    })
}

/// 只比较角色顺序的后缀（诊断用；不输出正文）。
fn role_suffix_matches(record: &IndexRecord, observed: &[ContentFingerprint]) -> bool {
    record.formal_messages.len() >= observed.len()
        && record.formal_messages[record.formal_messages.len() - observed.len()..]
            .iter()
            .zip(observed)
            .all(|(formal, seen)| formal.role == seen.role)
}

/// 从末尾起连续“角色+正文摘要”都相同的长度（诊断用）。
fn longest_exact_suffix(record: &IndexRecord, observed: &[ContentFingerprint]) -> usize {
    record
        .formal_messages
        .iter()
        .rev()
        .zip(observed.iter().rev())
        .take_while(|(formal, seen)| formal == seen)
        .count()
}

/// 终端命令会抢焦点：有界等待用户切回官方 Codex（只读，不注入任何输入）。
fn wait_for_official_codex(timeout: std::time::Duration) -> Option<ClaimedHost> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if let Some(host) = foreground_official_codex_host() {
            return Some(host);
        }
        if std::time::Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
}

fn live_host_from_process() -> Option<ClaimedHost> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    let fg: HWND = unsafe { GetForegroundWindow() };
    if fg.0.is_null() {
        return None;
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(fg, Some(&mut pid)) };
    if pid == 0 {
        return None;
    }
    Some(ClaimedHost {
        pid,
        launch_generation: process_launch_epoch(pid)?,
        login_session: process_session(pid)?,
    })
}

fn process_launch_epoch(pid: u32) -> Option<u64> {
    use windows::Win32::Foundation::{CloseHandle, FILETIME};
    use windows::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut c = FILETIME::default();
    let mut e = FILETIME::default();
    let mut k = FILETIME::default();
    let mut u = FILETIME::default();
    let ok = unsafe { GetProcessTimes(handle, &mut c, &mut e, &mut k, &mut u) }.is_ok();
    let _ = unsafe { CloseHandle(handle) };
    if !ok {
        return None;
    }
    let ticks = ((c.dwHighDateTime as u64) << 32) | c.dwLowDateTime as u64;
    if ticks == 0 {
        return None;
    }
    Some(ticks / 10_000_000 - 11_644_473_600)
}

fn process_session(pid: u32) -> Option<u64> {
    use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    let mut out = 0u32;
    if unsafe { ProcessIdToSessionId(pid, &mut out) }.is_err() || out == 0 {
        return None;
    }
    Some(out as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use multi_agents_manager_lib::services::codex_desktop_uia_proof::{
        EnumerationCounts, IndexScanCompleteness, MessageDigest, ObservedRow, SampleProvenance,
    };
    use std::cell::{Cell, RefCell};

    const TARGET: &str = "01a17628-1111-7def-8123-000000000001";
    const FORK: &str = "01a17628-2222-7def-8123-000000000002";

    fn fixture() -> (ApprovedWindow, WindowSample, ReadOnlyIndex) {
        let approved = ApprovedWindow {
            host: ClaimedHost {
                pid: 42,
                launch_generation: 123,
                login_session: 7,
            },
            window_generation: 9,
        };
        let title = NonBlankDigest::of_text("目标线程").unwrap();
        let project = NonBlankDigest::of_text("project").unwrap();
        let cwd = r"C:	est\project".to_string();
        let messages = [
            (ContentRole::User, "问题一"),
            (ContentRole::Assistant, "答案一"),
            (ContentRole::User, "问题二"),
            (ContentRole::Assistant, "答案二"),
        ]
        .into_iter()
        .map(|(role, text)| ContentFingerprint::of_message(role, text).unwrap())
        .collect::<Vec<_>>();
        let frame = WindowSample {
            host: approved.host.clone(),
            window_generation: approved.window_generation,
            window_count: 1,
            window_title_hash: MessageDigest::of_text("Codex"),
            provenance: SampleProvenance {
                observation_seq: 1,
                content_observation_seq: 1,
                navigated_at_seq: None,
                dispatch_token: None,
            },
            rows: vec![ObservedRow {
                label_hash: title,
                readable: true,
                workspace_key: cwd.clone(),
                project_label_hash: Some(project),
                project_group: project.as_hex(),
                node_id: "row".to_string(),
            }],
            counts: EnumerationCounts {
                nodes_visited: 10,
                ax_calls: 20,
                rows_enumerated: 1,
                structural_unknown: 0,
                budget_hit: false,
                read_failed: false,
                title_recheck_stable: true,
            },
            content_fingerprints: messages.clone(),
        };
        let index = ReadOnlyIndex {
            records: vec![IndexRecord {
                thread_id: TARGET.to_string(),
                title_hash: title,
                cwd,
                archived: false,
                rollout_complete: true,
                rollout_read_state:
                    multi_agents_manager_lib::services::codex_desktop_uia_proof::RolloutReadState::OpenedComplete,
                session_meta_id: Some(TARGET.to_string()),
                formal_messages: messages,
            }],
            completeness: IndexScanCompleteness {
                traversal_complete: true,
                query_failed: false,
                prefiltered: false,
            },
            unreadable_same_title: 0,
            same_title_count_reliable: true,
            competitor_scope:
                multi_agents_manager_lib::services::codex_desktop_uia_proof::CompetitorReadScope::AllOpenedComplete,
        };
        (approved, frame, index)
    }

    #[test]
    fn proof_refuses_fork_added_during_window_sample() {
        let (approved, frame, index) = fixture();
        let mut fork = index.records[0].clone();
        fork.thread_id = FORK.to_string();
        fork.session_meta_id = Some(FORK.to_string());
        fork.title_hash = NonBlankDigest::of_text("不同标题的分叉").unwrap();
        let state = RefCell::new(index);
        let events = RefCell::new(Vec::new());
        let result = collect_proof(
            &approved,
            TARGET,
            None,
            Instant::now() + PROOF_BUDGET,
            || {
                events.borrow_mut().push("index");
                state.borrow().clone()
            },
            || {
                events.borrow_mut().push("frame");
                state.borrow_mut().records.push(fork);
                Ok(frame)
            },
        );
        assert_eq!(*events.borrow(), ["index", "frame", "index"]);
        assert!(matches!(
            result,
            Err(("freshness", "index_changed_during_proof"))
        ));
    }

    #[test]
    fn proof_requires_production_provenance_even_with_stable_index() {
        let (approved, mut frame, index) = fixture();
        let reads = Cell::new(0);
        let read = || {
            reads.set(reads.get() + 1);
            index.clone()
        };
        assert!(collect_proof(
            &approved,
            TARGET,
            None,
            Instant::now() + PROOF_BUDGET,
            read,
            || Ok(frame.clone())
        )
        .is_ok());
        assert_eq!(reads.get(), 2);
        frame.provenance.content_observation_seq = 0;
        assert!(matches!(
            collect_proof(
                &approved,
                TARGET,
                None,
                Instant::now() + PROOF_BUDGET,
                read,
                || Ok(frame)
            ),
            Err(("prove", _))
        ));
    }

    // ==== P1-5 生产只读预检 envelope / 参数 / 失败码（合成输入，零现场） ====
    //
    // 只断言纯数据形状与归因：不初始化 provider/COM、不读真实 `~/.codex`、
    // 不启动 Codex。现场入口由脚本替身与后续实机批次验证。

    const CHALLENGE: &str = "0123456789abcdef0123456789abcdef";
    const BUILD_ID: &str = "fedcba9876543210fedcba9876543210";
    const SHA_A: &str = "aa00000000000000000000000000000000000000000000000000000000000001";
    const SHA_B: &str = "bb00000000000000000000000000000000000000000000000000000000000002";
    const SHA_C: &str = "cc00000000000000000000000000000000000000000000000000000000000003";
    const SHA_D: &str = "dd00000000000000000000000000000000000000000000000000000000000004";
    const SCOPE: &str = "ee00000000000000000000000000000000000000000000000000000000000005";
    const FAMILY: &str = "OpenAI.Codex_2p2nqsd0c76g0";
    const VERSION: &str = "26.1123.13983.0";

    fn preflight_args() -> ProductionPreflightArgs {
        ProductionPreflightArgs {
            challenge: CHALLENGE.to_string(),
            expect_build: BUILD_ID.to_string(),
            expect_source: SHA_A.to_string(),
            expect_manifest_sha256: SHA_B.to_string(),
            expect_package_family: FAMILY.to_string(),
            expect_package_version: VERSION.to_string(),
            expect_scope: SCOPE.to_string(),
            wait_secs: 5,
        }
    }

    fn preflight_args_argv() -> Vec<String> {
        vec![
            "--challenge".into(),
            CHALLENGE.into(),
            "--expect-build".into(),
            BUILD_ID.into(),
            "--expect-source".into(),
            SHA_A.into(),
            "--expect-manifest-sha256".into(),
            SHA_B.into(),
            "--expect-package".into(),
            format!("{FAMILY}:{VERSION}"),
            "--expect-scope".into(),
            SCOPE.into(),
        ]
    }

    /// 合成现场快照：六布尔/计数/包身份都可单独破坏，用于 envelope 归因测试。
    fn snapshot() -> ProductionPreflightSnapshot {
        use multi_agents_manager_lib::services::codex_desktop_uia_proof::{
            CompetitorAuditSummary, CompetitorMissingBreakdown,
        };
        let mut reasons: Vec<&'static str> = Vec::new();
        let report = CurrentAPreflightReport {
            schema: "tuvis.codex_uia.current_a_preflight.v1",
            target_alias: "A",
            index_read_scope: "all_opened_complete",
            independent_thread_binding: "none_observed",
            a_b_exclusive: true,
            production_current_a_exclusive: true,
            sendable: true,
            competitor_scope: "excluded",
            competitors: CompetitorAuditSummary {
                competitor_scope: "excluded",
                total_non_target: 1,
                excluded: 1,
                possible_match: 0,
                missing_independent_history: 0,
                missing_breakdown: CompetitorMissingBreakdown {
                    out_of_scope_unopened: 0,
                    unreadable_or_incomplete_rollout: 0,
                    empty_rollout_path: 0,
                    index_truncated_or_failed: false,
                },
            },
            blocking_reasons: std::mem::take(&mut reasons),
            proof_refusal_code: None,
        };
        ProductionPreflightSnapshot {
            report,
            package_family: Some(FAMILY.to_string()),
            package_version: Some(VERSION.to_string()),
            foreground: true,
            profile_available: true,
            profile_package_family: FAMILY.to_string(),
            profile_package_version: VERSION.to_string(),
            profile_rule_digest: SHA_C.to_string(),
            host_binding_digest: SHA_D.to_string(),
            host_window_generation: 7,
            host_recheck_digest: SHA_D.to_string(),
            host_recheck_window_generation: 7,
            host_recheck_foreground: true,
            approval_binding_digest: SHA_A.to_string(),
            issued_at_unix_ms: 1_760_000_000_000,
            host_observed_at_unix_ms: 1_760_000_000_500,
        }
    }

    #[test]
    fn production_preflight_args_accepts_exact_contract_vector() {
        let args = parse_production_preflight_args_from(preflight_args_argv()).unwrap();
        assert_eq!(args, preflight_args());
        // `--wait-secs` 可省略（默认 5），也可显式给出边界 5/300。
        let mut argv = preflight_args_argv();
        argv.extend(["--wait-secs".into(), "300".into()]);
        assert_eq!(
            parse_production_preflight_args_from(argv)
                .unwrap()
                .wait_secs,
            300
        );
    }

    #[test]
    fn production_preflight_args_reject_unknown_duplicate_and_out_of_range() {
        // 未知参数 → 专门码（不与"缺值"混同）。
        let mut argv = preflight_args_argv();
        argv.extend(["--expect-comment".into(), "x".into()]);
        assert_eq!(
            parse_production_preflight_args_from(argv),
            Err(PREFLIGHT_CODE_UNKNOWN_ARGUMENT)
        );
        // 重复参数。
        let mut argv = preflight_args_argv();
        argv.extend(["--challenge".into(), CHALLENGE.into()]);
        assert_eq!(
            parse_production_preflight_args_from(argv),
            Err(PREFLIGHT_CODE_ARGUMENTS_INVALID)
        );
        // 缺参数。
        let mut argv = preflight_args_argv();
        argv.truncate(2);
        assert_eq!(
            parse_production_preflight_args_from(argv),
            Err(PREFLIGHT_CODE_ARGUMENTS_INVALID)
        );
        // 边界外 wait，以及脏形状（大写 hex、长度不对、包缺冒号、版本非数字）。
        for (flag, value) in [
            ("--wait-secs", "4"),
            ("--wait-secs", "301"),
            ("--challenge", "0123456789ABCDEF0123456789abcdef"),
            ("--challenge", "0123456789abcdef"),
            ("--expect-source", "aa00"),
            ("--expect-package", FAMILY),
            ("--expect-package", "OpenAI.Codex:26.1123"),
            ("--expect-package", "OpenAI.Codex:26.1123.13983.0.1.2"),
        ] {
            let mut argv = preflight_args_argv();
            // 覆盖同名参数（先去掉旧的再追加）。
            if let Some(pos) = argv.iter().position(|item| item == flag) {
                argv.drain(pos..pos + 2);
            }
            argv.push(flag.into());
            argv.push(value.into());
            assert_eq!(
                parse_production_preflight_args_from(argv),
                Err(PREFLIGHT_CODE_ARGUMENTS_INVALID),
                "{flag}={value}"
            );
        }
    }

    /// envelope 必须与脚本 `$script:ProductionPreflightEnvelopeKeys` 逐字同集：
    /// 35 键、无别名、无缺值、无多记录。这里同时固定"未泄露路径/正文/账号"
    /// 的键面（envelope 只允许摘要、布尔、计数与包身份）。
    #[test]
    fn production_preflight_envelope_has_exact_strict_key_set() {
        let envelope = production_preflight_envelope(
            &preflight_args(),
            &snapshot(),
            SHA_A,
            1_760_000_000_000,
            1_760_000_010_000,
        );
        assert!(envelope_keys_match_strict(&envelope), "字段集必须严格相等");
        let object = envelope.as_object().unwrap();
        assert_eq!(object.len(), 35);
        // 逐名核对（顺序与常量一致，脚本只判集合，这里仍固定顺序便于审阅）。
        let keys: Vec<&str> = object.keys().map(String::as_str).collect();
        assert_eq!(keys, PRODUCTION_PREFLIGHT_ENVELOPE_KEYS);
        // 敏感键面零出现（脱敏纪律的机检兜底）。
        for forbidden in [
            "path",
            "cwd",
            "workspace",
            "title",
            "content",
            "cookie",
            "pin",
            "ticket",
            "device",
            "account",
        ] {
            assert!(
                !keys
                    .iter()
                    .any(|key| key.to_ascii_lowercase().contains(forbidden)),
                "envelope 不得含敏感键 {forbidden}"
            );
        }
        // 别名拒绝：多一个字段或换一个名字都不是契约 envelope。
        let mut aliased = envelope.clone();
        aliased["hostRecheckSha256"] = serde_json::json!(SHA_D);
        assert!(!envelope_keys_match_strict(&aliased));
        let mut missing = envelope.clone();
        missing.as_object_mut().unwrap().remove("foreground");
        assert!(!envelope_keys_match_strict(&missing));
    }

    #[test]
    fn production_preflight_envelope_values_echo_challenge_and_bindings() {
        let envelope = production_preflight_envelope(
            &preflight_args(),
            &snapshot(),
            SHA_A,
            1_760_000_000_000,
            1_760_000_010_000,
        );
        assert_eq!(envelope["schema"], PRODUCTION_PREFLIGHT_SCHEMA);
        assert_eq!(envelope["targetAlias"], "A");
        assert_eq!(envelope["indexReadScope"], "all_opened_complete");
        assert_eq!(envelope["independentThreadBinding"], "none_observed");
        assert_eq!(envelope["challenge"], CHALLENGE, "挑战必须原样回显");
        assert_eq!(envelope["buildId"], BUILD_ID);
        assert_eq!(envelope["sourceAggregate"], SHA_A);
        assert_eq!(envelope["manifestSha256"], SHA_B);
        assert_eq!(envelope["uiaSmokeSha256"], SHA_A);
        assert_eq!(envelope["scopeBindingDigest"], SCOPE);
        assert_eq!(envelope["packageFamily"], FAMILY, "包族取实际采样值");
        assert_eq!(envelope["packageVersion"], VERSION, "版本取实际采样值");
        assert_eq!(envelope["profileRuleDigest"], SHA_C);
        assert_eq!(envelope["competitorScope"], "excluded");
        assert_eq!(envelope["competitorPossibleMatch"], 0u64);
        assert_eq!(envelope["competitorMissingIndependentHistory"], 0u64);
        assert_eq!(envelope["competitorOutOfScopeUnopened"], 0u64);
        assert!(envelope["blockingReasons"].as_array().unwrap().is_empty());
        assert!(envelope["proofRefusalCode"].is_null());
        // 有效窗口：严格为正且不超过脚本上限 15000ms。
        let issued = envelope["issuedAtUnixMs"].as_i64().unwrap();
        let expires = envelope["expiresAtUnixMs"].as_i64().unwrap();
        let observed = envelope["hostObservedAtUnixMs"].as_i64().unwrap();
        assert!(expires > issued);
        assert!(expires - issued <= PRODUCTION_PREFLIGHT_MAX_VALIDITY_MS);
        assert!((issued..=expires).contains(&observed));
        // 六布尔必须是 JSON 布尔（不是字符串 "true"）。
        for name in [
            "aBExclusive",
            "productionCurrentAExclusive",
            "proofSendable",
            "sendable",
            "foreground",
            "profileAvailable",
        ] {
            assert!(
                envelope[name].is_boolean(),
                "{name} 必须是布尔，实际 {}",
                envelope[name]
            );
            assert_eq!(envelope[name], true, "{name} 全真向量");
        }
        // 宿主两次重证摘要/代际一致（未变化），且重取后仍在前台。
        assert_eq!(envelope["hostBindingDigest"], SHA_D);
        assert_eq!(envelope["hostRecheckDigest"], SHA_D);
        assert_eq!(envelope["hostWindowGeneration"], 7u64);
        assert_eq!(envelope["hostRecheckWindowGeneration"], 7u64);
        assert_eq!(envelope["hostRecheckForeground"], true);
        // 当次显式批准绑定：模式必须是 read-only，摘要与 challenge/A-B 绑定。
        assert_eq!(envelope["approvalMode"], APPROVAL_MODE_READ_ONLY);
        assert_eq!(envelope["approvalBindingDigest"], SHA_A);
    }

    /// 六布尔全真、包与宿主重证都匹配时无拒绝码（exit 0 的唯一条件）。
    #[test]
    fn production_preflight_snapshot_full_truth_has_no_refusal() {
        assert_eq!(snapshot().refusal_code(), None);
    }

    /// 每个失败面都必须落到稳定的 `production_preflight_*` 码；envelope 内
    /// 对应布尔/字段如实反映拒绝（不做"先拒后真"）。
    #[test]
    fn production_preflight_refusal_codes_follow_evidence() {
        // 宿主在返回前换代：摘要不同 → host_changed。
        let mut changed = snapshot();
        changed.host_recheck_digest = SHA_A.to_string();
        assert_eq!(changed.refusal_code(), Some(PREFLIGHT_CODE_HOST_CHANGED));
        // 只换代际（摘要相同）也算变化。
        let mut generation_changed = snapshot();
        generation_changed.host_recheck_window_generation = 8;
        assert_eq!(
            generation_changed.refusal_code(),
            Some(PREFLIGHT_CODE_HOST_CHANGED)
        );
        // 重证失败（空摘要）同样不得放行。
        let mut recheck_failed = snapshot();
        recheck_failed.host_recheck_digest = String::new();
        assert_eq!(
            recheck_failed.refusal_code(),
            Some(PREFLIGHT_CODE_HOST_CHANGED)
        );
        // 重取窗口摘要一致但已不在前台（用户切走）：不得放行。
        let mut recheck_background = snapshot();
        recheck_background.host_recheck_foreground = false;
        assert_eq!(
            recheck_background.refusal_code(),
            Some(PREFLIGHT_CODE_FOREGROUND_TIMEOUT)
        );
        // 包身份读不到：不伪造，直接 failed。
        let mut no_package = snapshot();
        no_package.package_family = None;
        assert_eq!(no_package.refusal_code(), Some(PREFLIGHT_CODE_FAILED));
        // 前台不成立。
        let mut background = snapshot();
        background.foreground = false;
        assert_eq!(
            background.refusal_code(),
            Some(PREFLIGHT_CODE_FOREGROUND_TIMEOUT)
        );
        // 档案不可用。
        let mut no_profile = snapshot();
        no_profile.profile_available = false;
        assert_eq!(
            no_profile.refusal_code(),
            Some(PREFLIGHT_CODE_PROFILE_UNAVAILABLE)
        );
        // 竞争范围 unverified / unknown 都不能当证明。
        for scope in ["unverified", "unknown"] {
            let mut unverified = snapshot();
            unverified.report.competitor_scope = scope;
            unverified.report.production_current_a_exclusive = false;
            unverified.report.sendable = false;
            assert_eq!(
                unverified.refusal_code(),
                Some(PREFLIGHT_CODE_UNVERIFIED_SCOPE),
                "{scope}"
            );
        }
        // 六布尔任一项 false（在范围/前台/档案都成立的前提下）→ not_sendable。
        let mut a_b_not_exclusive = snapshot();
        a_b_not_exclusive.report.a_b_exclusive = false;
        assert_eq!(
            a_b_not_exclusive.refusal_code(),
            Some(PREFLIGHT_CODE_NOT_SENDABLE)
        );
        let mut proof_false = snapshot();
        proof_false.report.sendable = false;
        assert_eq!(
            proof_false.refusal_code(),
            Some(PREFLIGHT_CODE_NOT_SENDABLE)
        );
    }

    /// envelope 取自快照而非期望值：实际包读不到时写空串（脚本判包不符），
    /// 不足以让 `sendable` 变真。
    #[test]
    fn production_preflight_envelope_never_backfills_expected_package() {
        let mut snap = snapshot();
        snap.package_family = None;
        snap.package_version = None;
        let envelope = production_preflight_envelope(
            &preflight_args(),
            &snap,
            SHA_A,
            1_760_000_000_000,
            1_760_000_010_000,
        );
        assert_eq!(envelope["packageFamily"], "");
        assert_eq!(envelope["packageVersion"], "");
        assert_ne!(
            envelope["packageFamily"], FAMILY,
            "实际读不到时必须为空，不得回填期望包族"
        );
    }

    #[test]
    fn host_binding_digest_is_stable_and_domain_separated() {
        let first = ApprovedWindow {
            host: ClaimedHost {
                pid: 42,
                launch_generation: 123,
                login_session: 7,
            },
            window_generation: 9,
        };
        let second = first.clone();
        assert_eq!(host_binding_digest(&first), host_binding_digest(&second));
        assert!(is_canonical_hex(&host_binding_digest(&first), 64));
        // 任一分量变化都必须改变摘要（不退化成长度或前缀）。
        for mutate in [0usize, 1, 2, 3] {
            let mut changed = first.clone();
            match mutate {
                0 => changed.host.pid += 1,
                1 => changed.host.launch_generation += 1,
                2 => changed.host.login_session += 1,
                _ => changed.window_generation += 1,
            }
            assert_ne!(host_binding_digest(&first), host_binding_digest(&changed));
        }
    }
}
