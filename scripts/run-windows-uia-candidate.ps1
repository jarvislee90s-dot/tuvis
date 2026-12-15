<#
.SYNOPSIS
Build, inspect, or launch the dedicated Windows UIA candidate.

.DESCRIPTION
Windows UIA 候选（默认关闭）的启动器。三个互斥动作：

- -Build：在稳定复用的编译缓存 src-tauri/target/win-uia-candidate-cache 中构建
  候选（pnpm build:mobile、两个 helper、tauri debug 候选），构建成功后只把本次
  冻结的 tuvis.exe、tuvis-marker.exe、tuvis-hook-listener.exe 与 uia_smoke.exe
  复制到按 build ID 独立保存的成品目录（artifactRoot\<buildId>\），清单与
  T3 冻结工具路径始终指向该独立成品，不指向缓存；缓存不删除、不清理其它 buildId。
  生成带 build ID 的冻结清单 artifact.json（schema 3）。构建
  输入包含移动资源（dist-mobile、根 mobile.html、public-mobile/）、桌面 build 实际
  使用的 public/、Rust include_* / 构建脚本消费的非 .rs 文件、候选 Tauri 覆盖配置、
  基础配置与启动器本身；清单记录每个文件的 SHA-256、实际 features、构建配置
  （frontendDist/入口/公开目录/debug/locked/offline）以及稳定排序的
  (相对路径, SHA-256) 列表与聚合 SHA-256（source）。构建日志不打印进程命令行、
  PIN、Cookie、票据或批准文件内容。
- -CheckOnly：只读自检。读取 artifact.json，校验 exe/helper/dist-mobile/配置
  /特性/buildConfig/source 源码指纹，并单独核对 mobile.html、public-mobile/、
  public/、Rust 嵌入的非 .rs 输入；按 Rust 守卫同一规则校验候选根（绝对路径、
  无目录联接/符号链接、数据树无硬链接、归属标记、不与日用 .tuvis 重叠）、实例
  互斥与端口冲突；最后必须由临时测试进程在回环临时端口装配候选 router，逐字节
  核对实际返回的 /m、入口 JS 及必要资源与清单 SHA-256。只有该测试进程实际运行
  且通过才返回 0；静态哈希通过不算成功。source 任一文件增删改、路径越界（绝对
  路径/`..`/盘符）会在回环自检前以 ARTIFACT_SOURCE_MISMATCH /
  ARTIFACT_SOURCE_PATH_ESCAPE 拒绝。自检成功后把本次清单摘要、独立产物摘要、
  配置指纹与 T3 回放绑定结果写入独立校验记录（artifactRoot\checks\），清单本身
  不包含该记录（避免自哈希）。`-CheckOnly` 结果与 T6 就绪状态分别输出：工程
  自检通过不代表 T6 可预约；缺少/过期/失败的 T3 目标构建回放证据时
  T6_READY=NO 并给出 T6_REASON。证据由 scripts/write-t3-replay-evidence.ps1
  固定封装生成，绑定 manifest 外部摘要、独立产物摘要、本次构建固定路径的
  uia_smoke 工具（路径+SHA-256 且与 manifest.tools 记录一致）、四帧分析报告、
  结构化矩阵回放（同窗四帧 A/B/A/Rejected、A/B matched、同帧反目标拒绝、第四帧
  离底/缺口拒绝、四帧目标+旁路双侧夹读稳定）、浏览器/复审结果（必须声明
  buildId/sourceAggregate/manifestSha256，并绑定实际测试宿主 exe 的路径与
  SHA-256；servedAssets 必须逐项匹配清单 mobile 表的资源名与 SHA-256，且含
  mobile.html 与 assets/mobile-*.js）。旧四帧报告只负责滚动/差分结构回归，
  其 roleBasis/formalHistory 如实为 unproven；T6 所需的角色/同代正式历史结论
  只来自独立同源证据（`sameSource*`：外部 profile 绑定整份新采集 bundle 字节，
  冻结工具 --verify-same-source 现算 role/formalHistory=proven 且 t6Ready=true），
  缺失或未证时返回 `t3_same_source_evidence_missing` /
  `t3_role_evidence_unproven` / `t3_formal_history_unproven`。
  包族口径：矩阵声明/`--expect-package`/审计使用完整 Store family
  `OpenAI.Codex_2p2nqsd0c76g0`；旧四帧报告 `source.officialPackage` 仍校验
  `OpenAI.Codex`（两个口径不得混用或取“任一”）。固定测试命令（不可由参数或环境覆盖；窄集成测试
  目标位于 src-tauri/tests/candidate_loopback_selfcheck.rs，只装配
  candidate_selfcheck_app 的 /m + 静态 fallback，不编译 lib 单元测试目标）：
    cargo test --manifest-path src-tauri/Cargo.toml --locked --offline --target x86_64-pc-windows-msvc --features marker-helper,rust-embed/debug-embed,uia-w4-candidate,candidate-selfcheck --test candidate_loopback_selfcheck candidate_loopback_assets_match_manifest -- --exact --nocapture
  自检进程显式固定 CARGO_TARGET_DIR=src-tauri/target/win-uia-selftest、
  CARGO_BUILD_JOBS=1、CARGO_INCREMENTAL=0、CARGO_PROFILE_DEV_DEBUG=0 与
  CARGO_PROFILE_TEST_DEBUG=0（保留 debug assertions，不依赖父进程继承）；先以
  同一命令追加 `--no-run` 编译预检，再实际运行测试。编译失败记
  SELFCHECK_COMPILE_FAILED，OOM/进程未执行记 SELFCHECK_NOT_EXECUTED。
- -Start：冻结校验、T6 就绪（T3 目标构建回放证据）、本次清单的校验记录、候选根、
  两条本机批准原线程（T3 候选范围）、本机授权条件与实例/端口检查全部通过后，按
  「先配对、后本机批准」的生命周期派发一次候选 exe。PID 只代表「已派发」；派发后
  必须由**同一 PID**实际持有监听端口才记「监听就绪」，否则以
  CANDIDATE_LISTEN_NOT_READY 失败且不接管现有实例、不重发。回环入口只对本机
  有效，手机入口须用电脑局域网地址。若预检空闲但随后被其他进程占用，候选进程
  自身的监听预留先于 DB/扫描副作用失败，本脚本只报告冲突。启动进程的最后一步是
  独立函数 Start-CandidateProcess，测试可替换。不通过时零启动并给出第一个具体
  原因。`-Start` 仅供用户在 T6 使用。
- `-T6W1`（可与 -CheckOnly/-Start 组合，与 -Build 组合拒绝）：把限定「当前线程
  A→A」的 T6-W1 门作为独立就绪条件。它读取 schema 5 的 T3 证据中 `t6W1*` 绑定，
  并在本次构建的冻结工具上现跑 `--verify-t6-w1` 与 `--profile-status`（不信任
  证据里的布尔）：角色来源/同代正式历史必须 proven、formalHistoryExclusivity=
  a_b_exclusive（A/B 反目标排他，不是全局竞争项排除）、同摘要域、包身份匹配、
  competitorScope ∈ {excluded,unverified} 且未当作证明、同窗/夹读/离底控制成立，
  且冻结 exe 实际装配的 profile rule_digest 与现跑报告逐字相等。`-CheckOnly
  -T6W1` 仍先跑完整自检，再额外输出 `T6W1_OFFLINE_READY`/`T6W1_OFFLINE_REASON`
  与 `T6W1_PRODUCTION_READY=NOT_RUN`/`T6W1_PRODUCTION_REASON`（离线就绪与生产
  可发分开报告；`-CheckOnly` 绝不调用现场预检）；兼容别名 `T6W1_READY` 仍输出
  但语义固定为离线门，不能驱动派发或预约。`-Start -T6W1` 先过离线门，再在
  实例/端口检查之后、派发之前最后消费当次冻结 `uia_smoke` 的生产只读预检
  envelope（`--production-preflight`：唯一 stdout 行
  `PRODUCTION_PREFLIGHT_ENVELOPE_JSON: {...}`，携带 challenge/短有效窗口/
  buildId/sourceAggregate/manifestSha256/uiaSmokeSha256/scopeBindingDigest/
  approvalMode/approvalBindingDigest/profileRuleDigest/packageFamily/
  packageVersion/hostBindingDigest/hostRecheckDigest/hostRecheckForeground/
  hostWindowGeneration/hostRecheckWindowGeneration 与
  proofSendable/sendable/foreground/profileAvailable/aBExclusive/
  productionCurrentAExclusive 全真；失败码 `PRODUCTION_PREFLIGHT_*`）。
  批准只认启动器为子进程显式写入的三元组
  （`TUVIS_CODEX_UIA_APPROVAL_MODE=read-only`/`_CHALLENGE`/`_THREADS`），继承的
  `TUVIS_CODEX_UIA_READ_PROBE`/`_THREADS`/`_SEND` 一律剥离且被工具拒绝；范围
  摘要不再替代当次授权。envelope 通过后、真正启动候选之前，还要用同一冻结
  工具跑 `--host-recheck`（唯一 stdout 行 `HOST_RECHECK_JSON: {...}`）做独立
  短只读宿主复核：宿主摘要/窗口代际必须与 envelope 相同、前台为真、观测时间
  落在 envelope 有效窗口且距派发 ≤5s；任一不符零派发。工具内两份摘要相等
  不再足以放行。任务书 §2 P1-5 列出的字段名以本脚本常量
  `$script:ProductionPreflightEnvelopeKeys` / `$script:HostRecheckEnvelopeKeys`
  为唯一事实源；Rust 侧实现必须逐字遵守。T6-W1 报告
  必须携带 `scopeBindingDigest` 与工具实际消费字节哈希；启动器按实际子进程线程
  范围现算摘要，并与报告/证据逐字比对。独立 `--profile-status` 进程没有候选
  启动范围，`scope_binding` 允许为空，只以编译档案常量 `expected_scope_digest`
  与现算摘要比对；非空 `scope_binding` 仍必须一致。采集器与验证器解耦：
  `verifierToolSha256` 必须等于当前 manifest 冻结工具，`captureToolSha256`
  必须等于证据登记的批准采集工具摘要（`t6W1CaptureToolSha256`），并以
  `--capture-tool-sha256` 传给现跑验证。批准摘要还必须在证据里与
  `t6W1ApprovedCaptureToolSha256` 逐字相等（批准值不能由 bundle 自证）；
  缺批准字段或二者不等记 `t6w1_capture_tool_unapproved`。缺失、对调、替换
  或非规范摘要一律 NO。T6-W1 与完整 T6、W1/W2 结果各自记账，不互相提升。
- `-NativeQueuePhase1`（T4 冻结夹具，与 `-T6W1` 互斥）：切换到 Windows 官方
  Codex App 原生队列第一阶段候选的**完全独立**构建/自检/启动流程。identifier
  `com.jarvis.tuvis.windows-native-queue-candidate`、数据根
  `src-tauri/target/win-native-queue-artifacts/runtime`、端口 19430、Cookie
  `mam_nq_candidate_device`、批准设备文件
  `.tuvis/codex-native-queue-approved-device`、feature
  `marker-helper,rust-embed/debug-embed,native-queue-phase1-candidate`、回环自检
  `native_queue_candidate_loopback_assets_match_manifest` 与 check 记录
  `checks/nq-phase1-<buildId>.json` 均独立于 UIA 候选。`-Build` 使用独立
  Cargo 目标目录构建（不含 uia_smoke/uia-e2e），`-CheckOnly` 除静态清单/
  源码指纹/回环自检外还核对脚手架（NQ 守卫、E2E 宿主、feature/bin 登记），
  并在 `checks/nq-phase1-<buildId>.json` 记录 `NQ_PHASE1_READY=YES|NO`；
  **`NQ_PHASE1_READY=YES` 只是工程预检（静态清单 + 回环自检），不是 T4/T5 签收**；
  `-Start` 除 NQ 就绪、NQ 根与批准设备文件合规、端口/实例空闲外，还必须存在
  reviewer 独立写的 T4 签收记录 `records/nq-phase1-signoff-<buildId>.json`
  （schema `tuvis.nq.phase1-signoff.v1`）：三项 P1 逐项关闭结论、两项 P2 证据
  索引、旧指纹未复用声明、九项工程门禁证据索引、签署时间与自洽的
  `signoffFingerprint`。签收记录缺失 / 指纹漂移 / 超龄（默认 72 小时上限）时
  `-Start` 零进程派发并给出具体 reason；子进程
  环境只含白名单 `TUVIS_HOME`、`TUVIS_WINDOWS_NATIVE_QUEUE_CANDIDATE_PORT`、
  `TUVIS_CODEX_NATIVE_QUEUE_SEND=1` 与父进程提供的单条小写 UUID
  `TUVIS_CODEX_NATIVE_QUEUE_THREAD`。任何 `TUVIS_CODEX_UIA_*` 环境在场都拒绝
  启动（双候选互斥）。本模式**不得**用旧 `T6W1_READY`、UIA profile 或旧浏览器
  报告代签；`NQ_PHASE1_READY=NO` 时 `-Start` 零启动。未传本开关时上述 UIA
  行为逐字不变。

候选根固定在 src-tauri/target/win-uia-candidate/runtime（构建产物目录内）。
-Build 在成功构建后创建该根并写入归属标记 .tuvis-windows-uia-candidate-owner
（内容为 identifier，ASCII）；-CheckOnly 只读校验；-Start 在根不存在时创建，
已存在的根必须合规才复用。产品守卫仍会在启动时复核；本脚本不是鉴权或监听器。

T6 人工流程：先运行 -CheckOnly 并确认退出 0，再设置本机两条已批准原线程 ID
（TUVIS_CODEX_UIA_THREADS，两个互异小写 UUID，逗号分隔，不通过命令行参数
传递、不打印），然后运行 -Start。手机先通过 /m 完成 PIN 配对；本机随后在候选根
.tuvis\codex-uia-approved-device 写入该设备 ID（本机批准）。未批准前候选仅开放
配对与最小静态页。

本脚本不启动真实 Codex，不创建真实配对，不打开桌面；-Start 的使用由用户在
T6 单独授权。
#>
[CmdletBinding()]
param(
    [switch]$Build,
    [switch]$CheckOnly,
    [switch]$Start,
    [switch]$T6W1,
    [switch]$NativeQueuePhase1,
    [switch]$CodexNativeDev
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$script:Identifier = 'com.jarvis.tuvis.windows-uia-candidate'
$script:OwnerMarkerName = '.tuvis-windows-uia-candidate-owner'
$script:ApprovedDeviceFileName = 'codex-uia-approved-device'
$script:Port = 19420
$script:PortEnvName = 'TUVIS_WINDOWS_UIA_CANDIDATE_PORT'
$script:InstanceMutexName = 'Global\com.jarvis.tuvis.windows-uia-candidate-startup'
$script:Target = 'x86_64-pc-windows-msvc'
$script:RequiredFeatures = 'marker-helper,rust-embed/debug-embed,uia-w4-candidate'
$script:Schema = 3
$script:BinaryNames = @('tuvis.exe', 'tuvis-marker.exe', 'tuvis-hook-listener.exe')
# 原生队列第一阶段候选（T4）的独立模式开关。默认 false：下面这些「模式相关」
# 变量保持 UIA 语义；`-NativeQueuePhase1` 由 Enter-NativeQueueCandidateMode
# 整体覆盖，未传开关时任何 UIA 流程都不读取 NQ 值。
$script:NativeQueueMode = $false
$script:RequiredFeatureNames = @('marker-helper', 'uia-w4-candidate')
# ---------------------------------------------------------------- T4 独立签收记录
# 重要口径：`-CheckOnly` 写出的 checks/nq-phase1-<buildId>.json 只是**工程预检**
# （NQ_PHASE1_READY=YES 只表示静态/回环自检通过），**不是** T4/T5 签收。
# T4 签收是独立 reviewer（code-reviewer）对三项 P1 关闭、两项 P2 有证、旧指纹
# 未复用的独立结论，必须由 reviewer 另写一份 records/nq-phase1-signoff-<buildId>.json
# 并给出自洽的 signoffFingerprint；启动器只**校验**该记录，不生成也不代签。
$script:SignoffSchema = 'tuvis.nq.phase1-signoff.v1'
$script:SignoffDirName = 'records'
$script:SignoffSchemaPattern = '^tuvis\.nq\.phase1-signoff\.v1$'
# 签收有效期上限（小时）。理由：签收只对**当时那一份源码/产物指纹**成立；
# 上限用来兜住「指纹没变但审阅对象已过期」这一类漂移（例如同一份源码在更晚
# 的宿主/工具链上重跑）。取 72 小时：足够覆盖一次 T4 复核 + 用户安排 T5 的
# 等待窗口，又不至于让签收跨越一整个开发周期长期挂着。上限是可配置常量，
# 调整它必须连带更新 T5 操作单与本注释。
$script:SignoffMaxAgeHours = 72
# 三项 P1 的固定键（缺任一项都视为未覆盖，不得以自由文本代替）。
$script:SignoffP1Keys = @('P1-A', 'P1-B', 'P1-C')
# 两项 P2 的固定键（同上）。
$script:SignoffP2Keys = @('P2-1', 'P2-2')
# 已知必须被 T4 签收逐字声明作废的旧原生队列候选 buildId **前缀**（8 位小写
# hex）。这些候选的 P1 未关闭 / 已被后续重冻取代，任何情况下都不得用于 T5。
# 用前缀而非 32 位全串：部分旧候选的全 buildId 在本仓从未被完整记录，
# 只在 T5 操作单里以 `69477b15…` 形式出现；按前缀核对既不漏，也不臆造全串。
$script:RetiredNativeQueueBuildIdPrefixes = @(
    '0ea3cf8a',
    '69477b15',
    '96cbb317',
    'a6ea6437',
    '2d6eae88',
    '164d00e2'
)
# 九项工程门禁的固定标识（T4 命令块顺序）。签收记录的 gatesEvidence 必须
# 以这些键逐项登记退出码与命中数；键名与 scripts/run-native-queue-gates.ps1
# 的门禁 ID 逐字一致。
$script:NativeQueueGateIds = @(
    'cargo-lib-codex-native-queue',
    'cargo-lib-codex-actions',
    'cargo-test-codex-ipc-remote-uia',
    'vitest-mobile-native-queue',
    'pnpm-check-i18n',
    'pnpm-format-check',
    'pnpm-build-mobile',
    'cargo-fmt-check',
    'git-diff-check'
)
# 构建后复制到本次冻结成品目录的额外产物；原生队列候选不构建 uia_smoke。
$script:ExtraArtifactNames = @('uia_smoke.exe')
$script:SelfCheckTargetName = 'candidate_loopback_selfcheck'
$script:SelfCheckManifestEnvName = 'TUVIS_UIA_CANDIDATE_MANIFEST'
$script:SelfCheckTargetDirName = 'win-uia-selftest'
# 原生队列候选的环境变量名与批准线程来源（进入 NQ 模式后覆盖）。
$script:SendEnvName = 'TUVIS_CODEX_UIA_SEND'
$script:ThreadEnvName = 'TUVIS_CODEX_UIA_THREADS'
$script:MobileEntryName = 'mobile.html'
$script:MobilePublicDirName = 'public-mobile'
$script:DesktopPublicDirName = 'public'
# T3 目标构建（官方 Codex 包版本）：本轮真实在用 Store 包 26.1123.13983.0。
# 26.1120.6357.0 只保留作历史回归，不得再登记为目标版本。
$script:ExpectedTargetBuild = '26.1123.13983.0'
# 目标包名分两个口径：
# * ExpectedTargetPackage = 'OpenAI.Codex'：旧四帧报告 source.officialPackage 的写法，
#   只用于四帧档案校验；
# * ExpectedTargetPackageFamily = 'OpenAI.Codex_2p2nqsd0c76g0'：目标捕获/正式矩阵的
#   完整 Store family，用于矩阵声明、--expect-package 与矩阵审计（不得放宽为任一）。
$script:ExpectedTargetPackage = 'OpenAI.Codex'
$script:ExpectedTargetPackageFamily = 'OpenAI.Codex_2p2nqsd0c76g0'
# 本轮四帧脱敏记录的固定 SHA-256（外部绑定，不靠证据文件自证）。
$script:FourFrameSha256 = 'd81d07b0b9a7ab8a583fa21fb9b61b65c4c7bfb440110ee865872aa006ee1302'
$script:T3EvidenceSchema = 5
$script:RawFrameSchema = 'tuvis.uia.raw-frame'
$script:RawFrameVersion = 1
$script:FourFrameReportSchema = 'tuvis.readonly.ab-offline-analysis.v1'
$script:MatrixAuditSchema = 'tuvis.t3.matrix-audit.v1'
$script:SameSourceSchema = 'tuvis.uia.same-source-verification.v1'
# 限定 T6-W1（当前线程 A→A）验证报告 schema 与子进程 A-only 环境开关。
$script:T6W1Schema = 'tuvis.uia.t6-w1-verification.v1'
$script:T6W1AgentOnlyEnvName = 'TUVIS_CODEX_UIA_A_ONLY'
# 范围绑定摘要域：UTF-8 字节 domain + NUL + A + NUL + B 的 SHA-256 小写 hex。
# 任何 A/B 对调或线程替换都会改变摘要；日志/证据不输出线程 ID。
$script:T6W1ScopeBindingDomain = 'tuvis/uia-scope-binding/v1'
$script:T6W1ProfileRuleDigestPattern = '^[0-9a-f]{64}$'
$script:T6W1Sha256Pattern = '^[0-9a-f]{64}$'
$script:T6W1AllowedCompetitorScopes = @('excluded', 'unverified')
$script:ExpectedProvenTargets = @('A', 'B')
# T6 浏览器证据 v2：唯一 schema、六个唯一断言名与强类型字段表。契约文件
# scripts/windows-uia-browser-evidence.v2.json 是写入器/启动器/Playwright 的
# 共同输入；下面常量用于核对契约本身未被改名或放宽（别名一律拒绝）。
$script:BrowserEvidenceSchema = 'tuvis.t5.browser-result.v2'
$script:BrowserEvidenceContractVersion = 2
$script:BrowserEvidenceContractPath = Join-Path $PSScriptRoot 'windows-uia-browser-evidence.v2.json'
$script:BrowserEvidenceAssertionNames = @(
    'sse_snapshot_from_browser',
    'sse_a_transition_renders_same_card',
    'sse_wrong_form_zero_frames',
    'sse_out_of_scope_zero_frames',
    'browser_auto_polls_after_disconnect',
    'original_a_card_survives_fallback'
)
$script:BrowserEvidenceTopLevelKeys = @(
    'schema', 'contractVersion', 'timestamp', 'pageMarker', 'buildId',
    'sourceAggregate', 'manifestSha256', 'hostExe', 'testHostSha256',
    'servedAssets', 'servedAssetsSha256', 'scenarios', 'disconnect'
)
$script:BrowserEvidenceScenarioKeys = @(
    'scenario', 'status', 'url', 'buildId', 'sourceAggregate', 'manifestSha256',
    'hostExe', 'testHostSha256', 'servedAssets', 'servedAssetsSha256',
    'domAssertions', 'portRelease', 'driver'
)
$script:BrowserEvidenceScenarioDriverKeys = @('scenario', 'steps')
$script:BrowserEvidenceScenarioDriverStepKeys = @('name', 'ok', 'evidence')
$script:BrowserEvidenceScenarioDriverEvidenceKeys = @(
    'navigateCount', 'fillCount', 'submitCount', 'clearCount', 'ledgerStates', 'w4States'
)
$script:BrowserEvidenceScenarioDriverSteps = @{
    'w4' = @('w4_prepare', 'w4_mobile_post', 'w4_verify_refusal', 'w4_clear_once', 'w4_clear_second_refused')
    'w1' = @('send_route', 'send_fill_once', 'send_submit_once', 'send_navigate_zero')
    'w2' = @('send_route', 'send_navigate_once', 'send_fill_once', 'send_submit_once')
}
$script:BrowserEvidenceSecondFailureStatus = 503
$script:BrowserEvidenceDomAssertionKeys = @('name', 'ok')
$script:BrowserEvidencePortReleaseKeys = @('port', 'listeningAfterStop', 'conclusion')
$script:BrowserEvidenceDisconnectKeys = @(
    'status', 'eventsPath', 'pageMarker', 'buildId', 'sourceAggregate',
    'manifestSha256', 'testHostSha256', 'servedAssets', 'servedAssetsSha256',
    'cardKeys', 'portRelease', 'pageRequestLog', 'filterLayer', 'assertions'
)
$script:BrowserEvidenceCardKeysKeys = @('A', 'B')
$script:BrowserEvidencePageRequestEntryKeys = @('seq', 'method', 'path', 'status', 'origin')
$script:BrowserEvidenceFilterLayerKeys = @(
    'wrongFormAccepted', 'outOfScopeAccepted', 'sentinelDeliveredA', 'sentinelDeliveredB'
)
$script:BrowserEvidenceCheckpointKeys = @('name', 'visible', 'unique', 'sameCardInstance')
$script:BrowserEvidenceCheckpointNames = @(
    'beforeDisconnect', 'afterSseFailure1', 'afterSseFailure2',
    'afterFirstRestGet', 'afterRestUpdate'
)
$script:BrowserEvidenceFailureKeys = @('index', 'afterDisconnectMs', 'kind', 'pageEventSeq')
$script:BrowserEvidenceGetKeys = @('id', 'path', 'status', 'afterDisconnectMs', 'returnedA', 'pageRequestSeq')
$script:BrowserEvidenceEventsPath = '/m/api/v1/events'
$script:BrowserEvidenceSessionsPath = '/m/api/v1/sessions'
$script:BrowserEvidenceProbeInitiator = 'page'
$script:BrowserEvidenceRequestOrigin = 'page'
$script:BrowserEvidenceReconcileIntervalMs = 30000
$script:BrowserEvidenceWrongForm = 'cli'
$script:BrowserEvidencePageMarkerPattern = '^uia-browser-[0-9a-f]{16,64}$'
$script:BrowserEvidenceCardInstancePattern = '^[0-9a-f]{16,64}$'
$script:BrowserEvidenceSensitiveKeys = @(
    'cookie', 'cookies', 'set-cookie', 'pin', 'ticket', 'tickets',
    'originalticket', 'devicecookie', 'authorization'
)
$script:BrowserEvidenceContractCache = $null
# P1-5 生产只读预检 envelope（与 Rust uia_smoke 逐字绑定）：唯一 stdout 前缀、
# 严格字段集、短有效窗口、当次显式批准摘要与挑战绑定。批准**只**通过本脚本
# 为子进程显式写入的三个专用变量给出；通用探针变量不继承（见启动器守卫）。
$script:ProductionPreflightSchema = 'tuvis.codex_uia.production_preflight.v2'
$script:ProductionPreflightLinePrefix = 'PRODUCTION_PREFLIGHT_ENVELOPE_JSON: '
$script:ProductionPreflightMaxValidityMs = 15000
$script:ProductionPreflightChallengePattern = '^[0-9a-f]{32}$'
$script:ProductionPreflightTimeoutMs = 30000
$script:ProductionPreflightEnvelopeKeys = @(
    'schema', 'targetAlias', 'indexReadScope', 'independentThreadBinding',
    'aBExclusive', 'productionCurrentAExclusive', 'proofSendable', 'sendable',
    'foreground', 'profileAvailable', 'competitorScope', 'blockingReasons',
    'proofRefusalCode', 'competitorPossibleMatch',
    'competitorMissingIndependentHistory', 'competitorOutOfScopeUnopened',
    'packageFamily', 'packageVersion', 'profileRuleDigest', 'buildId',
    'sourceAggregate', 'manifestSha256', 'uiaSmokeSha256',
    'scopeBindingDigest', 'approvalMode', 'approvalBindingDigest',
    'challenge', 'issuedAtUnixMs', 'expiresAtUnixMs',
    'hostBindingDigest', 'hostWindowGeneration', 'hostRecheckDigest',
    'hostRecheckWindowGeneration', 'hostRecheckForeground', 'hostObservedAtUnixMs'
)
# 显式只读批准：只使用本脚本写入的子进程环境变量；父进程继承值一律拒绝。
$script:ApprovalModeReadOnly = 'read-only'
$script:ApprovalEnvMode = 'TUVIS_CODEX_UIA_APPROVAL_MODE'
$script:ApprovalEnvChallenge = 'TUVIS_CODEX_UIA_APPROVAL_CHALLENGE'
$script:ApprovalEnvThreads = 'TUVIS_CODEX_UIA_APPROVAL_THREADS'
$script:InheritedProbeEnvNames = @(
    'TUVIS_CODEX_UIA_READ_PROBE', 'TUVIS_CODEX_UIA_THREADS', 'TUVIS_CODEX_UIA_SEND'
)
# 派发点独立宿主复核（工具 `--host-recheck`）的输出契约。
$script:HostRecheckSchema = 'tuvis.codex_uia.host_recheck.v2'
$script:HostRecheckLinePrefix = 'HOST_RECHECK_JSON: '
$script:HostRecheckEnvelopeKeys = @(
    'schema', 'approvalMode', 'approvalBindingDigest', 'hostBindingDigest',
    'hostWindowGeneration', 'foreground', 'observedAtUnixMs', 'uiaSmokeSha256'
)
$script:HostRecheckTimeoutMs = 15000
# 派发点复核的最大允许时差：envelope 的 hostObservedAt 与派发点复核时间都必须在
# 这个窗口内，且不得晚于 envelope 到期时刻。
$script:HostRecheckMaxSkewMs = 5000
# 允许的矩阵拒绝码：明确非尾（对位层）或内容缺口；其余码（generation、
# competitor、ambiguous 等）不得冒充「第四帧离底/缺口」。
$script:AllowedRejectionCodes = @('raw_alignment_not_tail', 'content_not_tail', 'content_mid_gap')
$script:ContentGapCodes = @('content_not_tail', 'content_mid_gap')
$script:SelfCheckTestName = 'candidate_loopback_assets_match_manifest'
# 固定命令（-CheckOnly 与 runner 共用）。窄集成目标只装配 /m + 静态 fallback，
# 不再编译 --lib 单元测试目标（--exact 只过滤执行、不省编译内存）。
$script:SelfCheckCommandTail = ' -- --exact --nocapture'
$script:DefaultSelfCheckCommand = 'cargo test --manifest-path src-tauri/Cargo.toml --locked --offline --target ' + $script:Target + ' --features ' + $script:RequiredFeatures + ',candidate-selfcheck --test candidate_loopback_selfcheck ' + $script:SelfCheckTestName + $script:SelfCheckCommandTail
$script:ListenReadyTimeoutMs = 15000
$script:ListenReadyPollMs = 250

$script:ScriptDir = $PSScriptRoot
$script:RepoRoot = Split-Path -Parent $PSScriptRoot
$script:TauriRoot = Join-Path $script:RepoRoot 'src-tauri'
$script:ConfigPath = Join-Path $script:ScriptDir 'tauri.windows-uia-candidate.conf.json'
$script:BaseConfigPath = Join-Path $script:TauriRoot 'tauri.conf.json'
$script:MobileDir = Join-Path $script:RepoRoot 'dist-mobile'
$script:DesktopDir = Join-Path $script:RepoRoot 'dist'
$script:MobileHtmlPath = Join-Path $script:RepoRoot 'mobile.html'
$script:PublicMobileDir = Join-Path $script:RepoRoot 'public-mobile'
$script:PublicDir = Join-Path $script:RepoRoot 'public'
$script:ArtifactRoot = Join-Path $script:TauriRoot 'target\win-uia-candidate'
$script:ManifestPath = Join-Path $script:ArtifactRoot 'artifact.json'
$script:CheckRecordDir = Join-Path $script:ArtifactRoot 'checks'
$script:CandidateHome = Join-Path $script:ArtifactRoot 'runtime'
$script:SelfCheckSourcePath = Join-Path $script:TauriRoot 'tests\candidate_loopback_selfcheck.rs'
$script:LauncherPath = $PSCommandPath
$script:WorkspaceTauriCli = Join-Path $script:RepoRoot 'node_modules\.bin\tauri.cmd'
$script:LauncherExitCode = 1
$script:LastFailureCode = $null
# 当前流程正在校验的清单身份（由 Read-ArtifactManifest 之后的流程赋值；
# T6 就绪与校验记录都按它匹配，不继承旧结果）。
$script:CurrentBuildId = $null
$script:CurrentSourceAggregate = $null

# ---------------------------------------------------------------- 失败与通用工具

function Fail([string]$Code, [string]$Detail) {
    $exception = New-Object System.Exception($Detail)
    $exception.Data['TuvisFailureCode'] = $Code
    throw $exception
}

function Get-ThrownFailureCode($ErrorRecord) {
    if ($null -eq $ErrorRecord) { return $null }
    $exception = $ErrorRecord.Exception
    while ($null -ne $exception) {
        if ($null -ne $exception.Data -and $exception.Data.Contains('TuvisFailureCode')) {
            return [string]$exception.Data['TuvisFailureCode']
        }
        $exception = $exception.InnerException
    }
    return $null
}

function Write-FlowFailure([string]$Prefix, $ErrorRecord) {
    $code = Get-ThrownFailureCode $ErrorRecord
    if ([string]::IsNullOrWhiteSpace($code)) { $code = 'UNEXPECTED_ERROR' }
    $script:LastFailureCode = $code
    $detail = '未知错误'
    if ($null -ne $ErrorRecord -and $null -ne $ErrorRecord.Exception) {
        $detail = [string]$ErrorRecord.Exception.Message
    }
    Write-Output ($Prefix + '_FAILED=' + $code)
    Write-Output ($Prefix + '_DETAIL=' + $detail)
}

function Get-JsonField($Object, [string]$Name) {
    if ($null -eq $Object) { return $null }
    if ($Object -is [System.Collections.IDictionary]) {
        if (-not $Object.Contains($Name)) { return $null }
        # 逗号防止 PowerShell 把空数组/单元素数组摊平；调用方按原值接收。
        return ,$Object[$Name]
    }
    $property = $Object.PSObject.Properties[$Name]
    if ($null -eq $property) { return $null }
    # 逗号防止 PowerShell 把空数组/单元素数组摊平；调用方按原值接收。
    return ,$property.Value
}

function Get-NormalizedPath([string]$Path) {
    if ([string]::IsNullOrWhiteSpace($Path)) { return $Path }
    $full = [IO.Path]::GetFullPath($Path)
    while ($full.Length -gt 3 -and ($full.EndsWith('\') -or $full.EndsWith('/'))) {
        $full = $full.Substring(0, $full.Length - 1)
    }
    return $full
}

function Get-PathKey([string]$Path) {
    return (Get-NormalizedPath $Path).ToLowerInvariant()
}

# 与 Rust 守卫一致：拒绝路径里任何一层目录联接/符号链接。
function Assert-LocalPath([string]$Path) {
    $current = [IO.Path]::GetFullPath($Path)
    while (-not [string]::IsNullOrEmpty($current)) {
        $item = Get-Item -LiteralPath $current -Force -ErrorAction SilentlyContinue
        if ($null -ne $item -and (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0)) {
            Fail 'LOCAL_PATH_REPARSE' "路径含目录联接/符号链接: $current"
        }
        $parent = [IO.Path]::GetDirectoryName($current)
        if ([string]::IsNullOrEmpty($parent) -or $parent -eq $current) { break }
        $current = $parent
    }
}

function Get-Sha256([string]$Path, [string]$FailureCode = 'LOCAL_PATH_REPARSE') {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        Fail $FailureCode "文件不存在: $Path"
    }
    try {
        Assert-LocalPath $Path
    } catch {
        Fail $FailureCode "路径含目录联接/符号链接: $Path"
    }
    try {
        return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash
    } catch {
        Fail $FailureCode "无法计算 SHA-256: $Path"
    }
}

function Get-LocalFiles([string]$Directory, [string]$FailureCode = 'LOCAL_PATH_REPARSE') {
    Assert-LocalPath $Directory
    $results = New-Object System.Collections.ArrayList
    $stack = New-Object System.Collections.Stack
    $stack.Push($Directory)
    while ($stack.Count -gt 0) {
        $dir = [string]$stack.Pop()
        foreach ($item in @(Get-ChildItem -LiteralPath $dir -Force -ErrorAction Stop)) {
            if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
                Fail $FailureCode "目录含联接/符号链接: $($item.FullName)"
            }
            if ($item.PSIsContainer) {
                $stack.Push($item.FullName)
            } else {
                [void]$results.Add($item)
            }
        }
    }
    return $results.ToArray()
}

function Assert-HashMapsEqual($ExpectedObject, $ActualMap, [string]$FailureCode, [string]$Label) {
    if ($null -eq $ExpectedObject) {
        Fail $FailureCode "清单缺少 $Label"
    }
    # ExpectedObject 既可能是 ConvertFrom-Json 的 PSCustomObject（-CheckOnly），
    # 也可能是 -Build 内部刚算出的 OrderedDictionary；两者的键枚举方式不同。
    $expectedNames = @()
    if ($ExpectedObject -is [System.Collections.IDictionary]) {
        $expectedNames = @($ExpectedObject.Keys | ForEach-Object { [string]$_ })
    } else {
        $expectedNames = @($ExpectedObject.PSObject.Properties | ForEach-Object { [string]$_.Name })
    }
    $actualNames = @($ActualMap.Keys | ForEach-Object { [string]$_ })
    $expectedJoined = (($expectedNames | Sort-Object) -join "`n")
    $actualJoined = (($actualNames | Sort-Object) -join "`n")
    if ($expectedJoined -cne $actualJoined) {
        Fail $FailureCode "$Label 文件集合与清单不一致（资源漂移）"
    }
    foreach ($name in $actualNames) {
        if ($ExpectedObject -is [System.Collections.IDictionary]) {
            $expected = [string]$ExpectedObject[$name]
        } else {
            $expected = [string](Get-JsonField $ExpectedObject $name)
        }
        $actual = [string]$ActualMap[$name]
        if ($expected -cne $actual) {
            Fail $FailureCode "$Label 哈希漂移: $name"
        }
    }
}

# ---------------------------------------------------------------- 移动资源指纹

function Get-MobileHashes {
    if (-not (Test-Path -LiteralPath $script:MobileDir -PathType Container)) {
        Fail 'ARTIFACT_MOBILE_MISSING' "缺少 dist-mobile（先运行 pnpm build:mobile）: $($script:MobileDir)"
    }
    $hashes = [ordered]@{}
    $files = @(Get-LocalFiles $script:MobileDir 'ARTIFACT_MOBILE_MISSING' | Sort-Object FullName)
    foreach ($file in $files) {
        $key = $file.FullName.Substring($script:MobileDir.Length + 1).Replace('\', '/')
        if ($key -ne '.gitkeep') {
            $hashes[$key] = Get-Sha256 $file.FullName 'ARTIFACT_MOBILE_MISSING'
        }
    }
    if (-not $hashes.Contains('mobile.html')) {
        Fail 'ARTIFACT_MOBILE_MISSING' '缺少 dist-mobile/mobile.html'
    }
    $html = Get-Content -LiteralPath (Join-Path $script:MobileDir 'mobile.html') -Raw -Encoding UTF8
    $entries = [regex]::Matches($html, '<script\b[^>]*\bsrc=["'']/m/([^"'']+\.js)["'']')
    if ($entries.Count -eq 0) {
        Fail 'ARTIFACT_MOBILE_MISSING' 'mobile.html 未引用 /m 入口 JS'
    }
    foreach ($entry in $entries) {
        if (-not $hashes.Contains($entry.Groups[1].Value)) {
            Fail 'ARTIFACT_MOBILE_MISSING' "入口 JS 不存在: $($entry.Groups[1].Value)"
        }
    }
    return $hashes
}

# ---------------------------------------------------------------- 构建输入源码指纹

# 清单只记录仓库相对路径与 SHA-256，不写入用户绝对路径或凭据。
function Add-SourceFileToMap($Map, [string]$FullPath) {
    $root = $script:RepoRoot
    if (-not $FullPath.StartsWith($root + '\', [StringComparison]::OrdinalIgnoreCase)) {
        Fail 'ARTIFACT_SOURCE_MISMATCH' "构建输入不在仓库内: $($FullPath)"
    }
    $relative = $FullPath.Substring($root.Length + 1).Replace('\', '/')
    # 路径越界：相对路径必须不含绝对路径组件、`..` 或盘符；越界条目要么是调用方
    # 计算错误，要么是清单被篡改——一律在比较前拒绝。
    if ([IO.Path]::IsPathRooted($relative) -or $relative -match '(^|/)\.\.(/|$)' -or
        $relative -match '^[A-Za-z]:') {
        Fail 'ARTIFACT_SOURCE_PATH_ESCAPE' "构建输入相对路径越界: $relative"
    }
    $Map[$relative] = Get-Sha256 $FullPath 'ARTIFACT_SOURCE_MISMATCH'
}

# 子树指纹：目录内全部普通文件（`-Filter` 为空时含所有文件；`.gitkeep` 等占位
# 由调用方决定是否排除）。返回 相对路径 → SHA-256 的字典，供单测反例与
# mobile.html / public-mobile / public 覆盖断言使用。
function Get-TreeHashes([string]$Directory, [string]$FailureCode, [string[]]$ExcludeNames = @()) {
    if (-not (Test-Path -LiteralPath $Directory -PathType Container)) {
        Fail $FailureCode "缺少目录: $Directory"
    }
    $map = [ordered]@{}
    foreach ($file in @(Get-LocalFiles $Directory $FailureCode | Sort-Object FullName)) {
        if ($ExcludeNames -ccontains $file.Name) { continue }
        $key = $file.FullName.Substring($Directory.Length + 1).Replace('\', '/')
        $map[$key] = Get-Sha256 $file.FullName $FailureCode
    }
    return $map
}

function Get-SourceFingerprint {
    $map = @{}
    $requiredDirectories = @(
        # 桌面前端全部源码（pnpm build 的输入；mobile 子目录包含在内）。
        [pscustomobject]@{ Path = (Join-Path $script:RepoRoot 'src'); OnlyRs = $false },
        # Rust 源码与嵌入 exe 的非 .rs 输入（include_str!/include_bytes! 消费的
        # .mjs 等）。不只看 .rs：Linux 那两条 include_* 是真实编译输入。
        [pscustomobject]@{ Path = (Join-Path $script:RepoRoot 'src-tauri\src'); OnlyRs = $false },
        [pscustomobject]@{ Path = (Join-Path $script:RepoRoot 'src-tauri\capabilities'); OnlyRs = $false },
        [pscustomobject]@{ Path = (Join-Path $script:RepoRoot 'src-tauri\icons'); OnlyRs = $false },
        # 移动端第二入口实际构建输入：入口 HTML 与 public-mobile/ 目录（PWA 资产）。
        [pscustomobject]@{ Path = (Join-Path $script:RepoRoot 'public-mobile'); OnlyRs = $false },
        # 桌面 build 实际使用的 public/（pnpm build 由 vite 拷入 dist）。
        [pscustomobject]@{ Path = (Join-Path $script:RepoRoot 'public'); OnlyRs = $false }
    )
    foreach ($spec in $requiredDirectories) {
        if (-not (Test-Path -LiteralPath $spec.Path -PathType Container)) {
            Fail 'ARTIFACT_SOURCE_MISMATCH' "缺少构建输入目录: $($spec.Path)"
        }
        foreach ($file in @(Get-LocalFiles $spec.Path 'ARTIFACT_SOURCE_MISMATCH')) {
            # 只有 public-mobile/.gitkeep 是占位输入，不参与构建内容。
            if ($file.Name -eq '.gitkeep') { continue }
            Add-SourceFileToMap $map $file.FullName
        }
    }
    $requiredFiles = @(
        'src-tauri/Cargo.toml',
        'src-tauri/Cargo.lock',
        'src-tauri/build.rs',
        'src-tauri/tauri.conf.json',
        'index.html',
        'mobile.html',
        'package.json',
        'pnpm-lock.yaml',
        'pnpm-workspace.yaml',
        'tsconfig.json',
        'tsconfig.node.json',
        'vite.config.ts',
        'vite.config.mobile.ts',
        'src/i18n/locales/zh.json',
        'src/i18n/locales/en.json',
        'scripts/run-windows-uia-candidate.ps1',
        'scripts/tauri.windows-uia-candidate.conf.json',
        # T6 浏览器证据 v2 契约是启动器/写入器/Playwright 的共同输入；契约
        # 改名或放宽必须改变 source 聚合，旧清单不能继续签。
        'scripts/windows-uia-browser-evidence.v2.json'
    )
    # 原生队列候选的覆盖配置也是构建输入；只在 NQ 模式加入，未传开关时
    # UIA 清单的输入集合与既有构建逐字一致。
    if ($script:NativeQueueMode) {
        $requiredFiles += 'scripts/tauri.windows-native-queue-candidate.conf.json'
    }
    $optionalFiles = @(
        'src-tauri/tauri.windows-uia-candidate.conf.json',
        'src/components/settings/CodexUiaW4Panel.tsx',
        # Playwright 证据生成器是浏览器报告的实际生产者；存在即纳入 source。
        'scripts/test-windows-uia-browser-evidence.py',
        # Tauri 构建脚本消费的 Windows 安装器 Hook（bundle 关闭时不打包，但仍是
        # 同一配置树下的输入；存在即纳入指纹）。
        'src-tauri/windows/installer-hooks.nsh'
    )
    foreach ($relative in $requiredFiles) {
        $full = Join-Path $script:RepoRoot ($relative.Replace('/', '\'))
        if (-not (Test-Path -LiteralPath $full -PathType Leaf)) {
            Fail 'ARTIFACT_SOURCE_MISMATCH' "缺少构建输入文件: $relative"
        }
        Add-SourceFileToMap $map $full
    }
    foreach ($relative in $optionalFiles) {
        $full = Join-Path $script:RepoRoot ($relative.Replace('/', '\'))
        if (Test-Path -LiteralPath $full -PathType Leaf) {
            Add-SourceFileToMap $map $full
        }
    }
    # 稳定排序：路径不区分大小写的 ordinal 序，再逐项写入 (path, sha256)。
    $paths = [string[]]@($map.Keys)
    [Array]::Sort($paths, [System.StringComparer]::OrdinalIgnoreCase)
    $files = @()
    $canonicalLines = @()
    foreach ($relative in $paths) {
        $hash = [string]$map[$relative]
        $files += [pscustomobject]@{ path = $relative; sha256 = $hash }
        $canonicalLines += ($hash + '  ' + $relative)
    }
    $canonical = ($canonicalLines -join "`n")
    # 聚合规则（稳定、可复算）：按相对路径排序后，每行 "<sha256>  <relative>"，
    # 以 LF 连接，取 UTF-8 字节的 SHA-256。
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        $bytes = $sha.ComputeHash([System.Text.Encoding]::UTF8.GetBytes($canonical))
    } finally {
        $sha.Dispose()
    }
    $aggregate = (($bytes | ForEach-Object { $_.ToString('x2') }) -join '')
    return [pscustomobject]@{
        aggregate = $aggregate
        files = @($files)
    }
}

function Assert-SourceFingerprint($Manifest) {
    $expected = Get-JsonField $Manifest 'source'
    if ($null -eq $expected) {
        Fail 'ARTIFACT_SOURCE_MISMATCH' '清单缺少 source 构建输入指纹（schema 3）'
    }
    $expectedAggregate = [string](Get-JsonField $expected 'aggregate')
    $expectedFilesValue = Get-JsonField $expected 'files'
    if ($null -eq $expectedFilesValue) {
        Fail 'ARTIFACT_SOURCE_MISMATCH' '清单 source 缺少 files 列表'
    }
    # 清单侧路径同样先做越界校验：被篡改成绝对路径/`..` 的条目不得进入比较。
    foreach ($entry in @($expectedFilesValue)) {
        $path = [string](Get-JsonField $entry 'path')
        if ([IO.Path]::IsPathRooted($path) -or $path -match '(^|/)\.\.(/|$)' -or $path -match '^[A-Za-z]:') {
            Fail 'ARTIFACT_SOURCE_PATH_ESCAPE' "清单构建输入路径越界: $path"
        }
    }
    $actual = Get-SourceFingerprint
    $expectedFiles = @($expectedFilesValue)
    $actualFiles = @($actual.files)
    if ($expectedFiles.Count -ne $actualFiles.Count) {
        Fail 'ARTIFACT_SOURCE_MISMATCH' "构建输入文件数量漂移: 清单 $($expectedFiles.Count)，当前 $($actualFiles.Count)"
    }
    for ($index = 0; $index -lt $expectedFiles.Count; $index++) {
        $expectedPath = [string](Get-JsonField $expectedFiles[$index] 'path')
        $expectedHash = [string](Get-JsonField $expectedFiles[$index] 'sha256')
        $actualPath = [string]$actualFiles[$index].path
        $actualHash = [string]$actualFiles[$index].sha256
        if ($expectedPath -cne $actualPath) {
            Fail 'ARTIFACT_SOURCE_MISMATCH' "构建输入路径漂移: 清单 $expectedPath，当前 $actualPath"
        }
        if ($expectedHash -cne $actualHash) {
            Fail 'ARTIFACT_SOURCE_MISMATCH' "构建输入内容漂移: $expectedPath"
        }
    }
    if ($expectedAggregate -cne [string]$actual.aggregate) {
        Fail 'ARTIFACT_SOURCE_MISMATCH' '构建输入聚合哈希漂移'
    }
}

# 构建前后指纹必须一致：任何源码/配置在构建期间变动都拒绝发布清单。
function Assert-SourceFingerprintUnchanged($Before, $After) {
    if ($null -eq $Before -or $null -eq $After) {
        Fail 'BUILD_SOURCE_DRIFT' '构建前后源码指纹缺失'
    }
    if ($Before.aggregate -cne $After.aggregate) {
        Fail 'BUILD_SOURCE_DRIFT' '构建期间源码/配置输入发生变化；停写共享文件后重新构建'
    }
}

# ---------------------------------------------------------------- 清单与构建指纹

function Read-ArtifactManifest {
    if (-not (Test-Path -LiteralPath $script:ManifestPath -PathType Leaf)) {
        Fail 'ARTIFACT_MANIFEST_MISSING' "未找到候选清单 $($script:ManifestPath)；先运行 -Build"
    }
    try {
        $raw = Get-Content -LiteralPath $script:ManifestPath -Raw -Encoding UTF8 -ErrorAction Stop
        $manifest = $raw | ConvertFrom-Json
    } catch {
        Fail 'ARTIFACT_MANIFEST_INVALID' "候选清单无法解析: $($_.Exception.Message)"
    }
    if ($null -eq $manifest) {
        Fail 'ARTIFACT_MANIFEST_INVALID' '候选清单为空'
    }
    $schema = Get-JsonField $manifest 'schema'
    if ($null -eq $schema -or [string]$schema -ne [string]$script:Schema) {
        Fail 'ARTIFACT_SCHEMA_MISMATCH' "清单 schema 应为 $($script:Schema)，实际 $schema"
    }
    if ((Get-JsonField $manifest 'identifier') -cne $script:Identifier) {
        Fail 'ARTIFACT_SCHEMA_MISMATCH' '清单 identifier 与候选标识不符'
    }
    if ((Get-JsonField $manifest 'target') -cne $script:Target) {
        Fail 'ARTIFACT_SCHEMA_MISMATCH' '清单 target 与候选目标不符'
    }
    $port = Get-JsonField $manifest 'proposedPort'
    if ($null -eq $port -or [int]$port -ne $script:Port) {
        Fail 'ARTIFACT_SCHEMA_MISMATCH' "清单端口应为 $($script:Port)"
    }
    $buildId = [string](Get-JsonField $manifest 'buildId')
    if ($buildId -cnotmatch '^[0-9a-f]{32}$') {
        Fail 'ARTIFACT_SCHEMA_MISMATCH' '清单 buildId 不是 32 位小写十六进制'
    }
    return $manifest
}

# 构建配置指纹：记录本次构建实际使用的有效特性与配置形状，-CheckOnly/-Start
# 逐项比对。只存派生值（路径/布尔/特性串），不存绝对路径或凭据。
function Get-BuildConfigFingerprint {
    $config = $null
    try {
        $config = Get-Content -LiteralPath $script:ConfigPath -Raw -Encoding UTF8 -ErrorAction Stop | ConvertFrom-Json
    } catch {
        Fail 'ARTIFACT_CONFIG_MISMATCH' "候选配置无法解析: $($_.Exception.Message)"
    }
    $build = Get-JsonField $config 'build'
    return [ordered]@{
        features = $script:RequiredFeatures
        profile = 'debug'
        locked = $true
        offline = $true
        target = $script:Target
        frontendDist = [string](Get-JsonField $build 'frontendDist')
        beforeBuildCommand = [string](Get-JsonField $build 'beforeBuildCommand')
        mobileEntry = $script:MobileEntryName
        publicDir = $script:MobilePublicDirName
        desktopPublicDir = $script:DesktopPublicDirName
        proposedPort = $script:Port
        identifier = $script:Identifier
        subprocessEnvironment = Get-SubprocessEnvironmentFingerprint
    }
}

# P2 固定子进程环境指纹：UIA build、selfcheck、测试宿主共用同一组资源参数。
# 只记录派生值（不含绝对路径），-CheckOnly/-Start 按清单逐字核对。
function Get-SubprocessEnvironmentFingerprint {
    return (@(
            ('target=' + $script:Target),
            'locked=true',
            'offline=true',
            'jobs=1',
            'incremental=0',
            'profileDevDebug=0',
            'profileTestDebug=0',
            'profileDevDebugAssertions=true',
            'profileTestDebugAssertions=true'
        ) -join ';')
}

function Assert-BuildConfigFingerprint($Manifest) {
    $expected = Get-JsonField $Manifest 'buildConfig'
    if ($null -eq $expected) {
        Fail 'ARTIFACT_BUILD_CONFIG_MISMATCH' '清单缺少 buildConfig（schema 3）'
    }
    $actual = Get-BuildConfigFingerprint
    foreach ($name in @($actual.Keys)) {
        $expectedValue = Get-JsonField $expected $name
        if ($null -eq $expectedValue) {
            Fail 'ARTIFACT_BUILD_CONFIG_MISMATCH' "清单 buildConfig 缺少 $name"
        }
        if ([string]$expectedValue -cne [string]$actual[$name]) {
            Fail 'ARTIFACT_BUILD_CONFIG_MISMATCH' "buildConfig.$name 不符: 清单 $expectedValue，当前 $($actual[$name])"
        }
    }
    $expectedNames = @()
    if ($expected -is [System.Collections.IDictionary]) {
        $expectedNames = @($expected.Keys | ForEach-Object { [string]$_ })
    } else {
        $expectedNames = @($expected.PSObject.Properties | ForEach-Object { [string]$_.Name })
    }
    $extra = @($expectedNames | Where-Object { -not $actual.Contains($_) })
    if ($extra.Count -gt 0) {
        Fail 'ARTIFACT_BUILD_CONFIG_MISMATCH' "清单 buildConfig 含未知项: $($extra -join ',')"
    }
}

function Assert-FeatureFingerprint($Manifest) {
    $raw = Get-JsonField $Manifest 'features'
    if ($null -eq $raw -or [string]::IsNullOrWhiteSpace([string]$raw)) {
        Fail 'ARTIFACT_FEATURES_MISMATCH' '清单未记录实际 features'
    }
    $actual = @(([string]$raw).Split(',') | ForEach-Object { $_.Trim() } | Where-Object { $_ -ne '' })
    $expected = @($script:RequiredFeatures.Split(',') | ForEach-Object { $_.Trim() })
    if ($actual.Count -ne $expected.Count) {
        Fail 'ARTIFACT_FEATURES_MISMATCH' "清单 features 数量不符: $raw"
    }
    foreach ($feature in $expected) {
        if (-not ($actual -ccontains $feature)) {
            Fail 'ARTIFACT_FEATURES_MISMATCH' "清单缺少候选特性: $feature（$raw）"
        }
    }
    foreach ($feature in $actual) {
        if (-not ($expected -ccontains $feature)) {
            Fail 'ARTIFACT_FEATURES_MISMATCH' "清单含非预期特性: $feature（$raw）"
        }
    }
}

function Assert-FeatureDeclared {
    $cargoPath = Join-Path $script:TauriRoot 'Cargo.toml'
    if (-not (Test-Path -LiteralPath $cargoPath -PathType Leaf)) {
        Fail 'FEATURE_DEPENDENCY_MISSING' "缺少 Cargo.toml: $cargoPath"
    }
    # Cargo.toml 含中文注释且通常是无 BOM UTF-8；Windows PowerShell 5.1 默认按
    # ANSI 读会把某些 UTF-8 字节连同换行一起吞掉，导致特性行锚点失配。
    $text = Get-Content -LiteralPath $cargoPath -Raw -Encoding UTF8
    foreach ($name in $script:RequiredFeatureNames) {
        $pattern = '(?m)^\s*' + [regex]::Escape($name) + '\s*='
        if ($text -notmatch $pattern) {
            Fail 'FEATURE_DEPENDENCY_MISSING' "Cargo.toml 缺少特性 $name"
        }
    }
    if ($text -notmatch '(?m)^\s*rust-embed\s*=') {
        Fail 'FEATURE_DEPENDENCY_MISSING' 'Cargo.toml 缺少 rust-embed 依赖（rust-embed/debug-embed 特性依赖）'
    }
    if ($text -notmatch '(?m)^\s*tauri\s*=\s*\{[^\r\n]*\bprotocol-asset\b') {
        Fail 'FEATURE_DEPENDENCY_MISSING' 'Cargo.toml 共享 tauri 依赖缺少 protocol-asset 特性（候选 assetProtocol 编译门）'
    }
}

# 候选覆盖配置纯语义校验：不依赖清单哈希，-Build 在调用任何构建工具前也要跑。
function Assert-CandidateConfigSemantics {
    try {
        $config = Get-Content -LiteralPath $script:ConfigPath -Raw -Encoding UTF8 -ErrorAction Stop | ConvertFrom-Json
    } catch {
        Fail 'ARTIFACT_CONFIG_MISMATCH' "候选配置无法解析: $($_.Exception.Message)"
    }
    if ($null -eq $config) {
        Fail 'ARTIFACT_CONFIG_MISMATCH' '候选配置为空'
    }
    if ((Get-JsonField $config 'identifier') -cne $script:Identifier) {
        Fail 'ARTIFACT_CONFIG_MISMATCH' '候选配置 identifier 不符'
    }
    $build = Get-JsonField $config 'build'
    if ($null -eq $build) {
        Fail 'ARTIFACT_CONFIG_MISMATCH' '候选配置缺少 build'
    }
    if ($null -ne (Get-JsonField $build 'devUrl')) {
        Fail 'ARTIFACT_CONFIG_MISMATCH' '候选配置不得继承 devUrl'
    }
    if ($null -ne (Get-JsonField $build 'beforeDevCommand')) {
        Fail 'ARTIFACT_CONFIG_MISMATCH' '候选配置不得继承 beforeDevCommand'
    }
    if ((Get-JsonField $build 'frontendDist') -cne '../dist') {
        Fail 'ARTIFACT_CONFIG_MISMATCH' '候选配置 frontendDist 应为 ../dist'
    }
    if ((Get-JsonField $build 'beforeBuildCommand') -cne 'pnpm build') {
        Fail 'ARTIFACT_CONFIG_MISMATCH' '候选配置 beforeBuildCommand 应为 pnpm build'
    }
    $bundle = Get-JsonField $config 'bundle'
    if ((Get-JsonField $bundle 'active') -ne $false) {
        Fail 'ARTIFACT_CONFIG_MISMATCH' '候选配置必须 bundle.active=false'
    }
    if ((Get-JsonField $bundle 'createUpdaterArtifacts') -ne $false) {
        Fail 'ARTIFACT_CONFIG_MISMATCH' '候选配置必须 createUpdaterArtifacts=false'
    }
    $app = Get-JsonField $config 'app'
    $security = Get-JsonField $app 'security'
    $assetProtocol = Get-JsonField $security 'assetProtocol'
    if ($null -eq $assetProtocol) {
        Fail 'ARTIFACT_CONFIG_MISMATCH' '候选配置必须显式配置 assetProtocol'
    }
    # 严格类型：JSON 布尔 true，不接受字符串 "true"、数字 1 或省略后的默认 false。
    $enable = Get-JsonField $assetProtocol 'enable'
    if (-not ($enable -is [bool]) -or $enable -ne $true) {
        Fail 'ARTIFACT_CONFIG_MISMATCH' '候选配置 assetProtocol.enable 必须为显式布尔 true'
    }
    # 严格形状：字面空数组 []；对象 {"allow":[]}、字符串、缺失或非空数组全部拒绝。
    $scope = Get-JsonField $assetProtocol 'scope'
    if (-not ($scope -is [System.Array]) -or $scope.Count -ne 0) {
        Fail 'ARTIFACT_CONFIG_MISMATCH' '候选配置 assetProtocol.scope 必须为显式空数组'
    }
}

function Assert-CandidateConfiguration($Manifest) {
    $manifestConfiguration = Get-JsonField $Manifest 'configuration'
    if ($null -eq $manifestConfiguration) {
        Fail 'ARTIFACT_CONFIG_MISMATCH' '清单缺少 configuration'
    }
    $expectedOverlay = [string](Get-JsonField $manifestConfiguration 'overlay')
    $expectedBase = [string](Get-JsonField $manifestConfiguration 'base')
    $expectedLauncher = [string](Get-JsonField $manifestConfiguration 'launcher')
    $overlayHash = Get-Sha256 $script:ConfigPath 'ARTIFACT_CONFIG_MISMATCH'
    $baseHash = Get-Sha256 $script:BaseConfigPath 'ARTIFACT_CONFIG_MISMATCH'
    $launcherHash = Get-Sha256 $script:LauncherPath 'ARTIFACT_CONFIG_MISMATCH'
    if ($expectedOverlay -cne $overlayHash) {
        Fail 'ARTIFACT_CONFIG_MISMATCH' '候选覆盖配置指纹漂移'
    }
    if ($expectedBase -cne $baseHash) {
        Fail 'ARTIFACT_CONFIG_MISMATCH' '基础 tauri 配置指纹漂移'
    }
    if ($expectedLauncher -cne $launcherHash) {
        Fail 'ARTIFACT_CONFIG_MISMATCH' '启动器指纹漂移（修改启动器后必须重新 -Build）'
    }
    Assert-CandidateConfigSemantics
}

function Get-BinaryHashMap([string]$BuildId) {
    if ($BuildId -cnotmatch '^[0-9a-f]{32}$') {
        Fail 'ARTIFACT_SCHEMA_MISMATCH' '无效的 build ID'
    }
    $bin = Join-Path $script:ArtifactRoot "$BuildId\$script:Target\debug"
    $hashes = [ordered]@{}
    foreach ($name in $script:BinaryNames) {
        $path = Join-Path $bin $name
        if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
            Fail 'ARTIFACT_BINARY_MISSING' "缺少候选产物: $path"
        }
        $hashes[$name] = Get-Sha256 $path 'ARTIFACT_BINARY_MISSING'
    }
    return $hashes
}

function Test-ArtifactStatic {
    $manifest = Read-ArtifactManifest
    Assert-FeatureFingerprint $manifest
    Assert-FeatureDeclared
    Assert-BuildConfigFingerprint $manifest
    Assert-CandidateConfiguration $manifest
    $buildId = [string](Get-JsonField $manifest 'buildId')
    $expectedBinaries = Get-JsonField $manifest 'binaries'
    $actualBinaries = Get-BinaryHashMap $buildId
    Assert-HashMapsEqual $expectedBinaries $actualBinaries 'ARTIFACT_BINARY_MISMATCH' '候选可执行文件'
    $expectedMobile = Get-JsonField $manifest 'mobile'
    $actualMobile = Get-MobileHashes
    Assert-HashMapsEqual $expectedMobile $actualMobile 'ARTIFACT_MOBILE_MISMATCH' 'dist-mobile 资源'
    Assert-SourceFingerprint $manifest
    return $manifest
}

# ---------------------------------------------------------------- 候选根（Rust 规则只读镜像）

# Rust 侧 candidate_guard::windows_uia::{verify_windows_uia_root, verify_data_tree}
# 是 crate 私有且只在产品启动时执行。这里按同一规则做只读镜像：
#   * 本地磁盘绝对路径、无 ".."；
#   * 根与所有祖先都是普通目录（无目录联接/符号链接）；
#   * 归属标记是普通文件，内容等于 identifier（允许单个 \r\n 或 \n 结尾）；
#   * .tuvis 数据树无联接、文件硬链接数为 1；
#   * 不与日用主目录/日用 .tuvis 重叠。
# 权威复核仍是产品启动守卫与 -CheckOnly 的回环测试进程。

function Initialize-PathProbe {
    if ('TuvisLauncherPathProbe' -as [type]) { return }
    Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;
using Microsoft.Win32.SafeHandles;

public static class TuvisLauncherPathProbe
{
    [StructLayout(LayoutKind.Sequential)]
    private struct BY_HANDLE_FILE_INFORMATION
    {
        public uint FileAttributes;
        public System.Runtime.InteropServices.ComTypes.FILETIME CreationTime;
        public System.Runtime.InteropServices.ComTypes.FILETIME LastAccessTime;
        public System.Runtime.InteropServices.ComTypes.FILETIME LastWriteTime;
        public uint VolumeSerialNumber;
        public uint FileSizeHigh;
        public uint FileSizeLow;
        public uint NumberOfLinks;
        public uint FileIndexHigh;
        public uint FileIndexLow;
    }

    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    private static extern SafeFileHandle CreateFileW(
        string lpFileName, uint dwDesiredAccess, uint dwShareMode, IntPtr lpSecurityAttributes,
        uint dwCreationDisposition, uint dwFlagsAndAttributes, IntPtr hTemplateFile);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool GetFileInformationByHandle(SafeFileHandle hFile, out BY_HANDLE_FILE_INFORMATION lpFileInformation);

    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    private static extern uint GetFinalPathNameByHandleW(SafeFileHandle hFile, StringBuilder lpszFilePath, uint cchFilePath, uint dwFlags);

    private const uint FILE_READ_ATTRIBUTES = 0x80;
    private const uint FILE_SHARE_ALL = 0x7;
    private const uint OPEN_EXISTING = 3;
    private const uint FILE_FLAG_BACKUP_SEMANTICS = 0x02000000;
    private const uint FILE_FLAG_OPEN_REPARSE_POINT = 0x00200000;

    private static SafeFileHandle Open(string path, uint extraFlags)
    {
        SafeFileHandle handle = CreateFileW(path, FILE_READ_ATTRIBUTES, FILE_SHARE_ALL, IntPtr.Zero,
            OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS | extraFlags, IntPtr.Zero);
        if (handle.IsInvalid) { throw new Win32Exception(Marshal.GetLastWin32Error()); }
        return handle;
    }

    public static uint GetNumberOfLinks(string path)
    {
        using (SafeFileHandle handle = Open(path, FILE_FLAG_OPEN_REPARSE_POINT))
        {
            BY_HANDLE_FILE_INFORMATION info;
            if (!GetFileInformationByHandle(handle, out info)) { throw new Win32Exception(Marshal.GetLastWin32Error()); }
            return info.NumberOfLinks;
        }
    }

    public static string GetFinalPath(string path)
    {
        using (SafeFileHandle handle = Open(path, 0))
        {
            StringBuilder buffer = new StringBuilder(1024);
            uint length = GetFinalPathNameByHandleW(handle, buffer, (uint)buffer.Capacity, 0);
            if (length == 0) { throw new Win32Exception(Marshal.GetLastWin32Error()); }
            if (length >= buffer.Capacity)
            {
                buffer = new StringBuilder((int)length + 1);
                length = GetFinalPathNameByHandleW(handle, buffer, (uint)buffer.Capacity, 0);
                if (length == 0 || length >= buffer.Capacity) { throw new Win32Exception(Marshal.GetLastWin32Error()); }
            }
            string value = buffer.ToString();
            if (value.StartsWith(@"\\?\UNC\", StringComparison.OrdinalIgnoreCase)) { value = @"\\" + value.Substring(8); }
            else if (value.StartsWith(@"\\?\", StringComparison.Ordinal)) { value = value.Substring(4); }
            return value;
        }
    }
}
'@ | Out-Null
}

function Get-FileLinkCount([string]$Path) {
    Initialize-PathProbe
    return [TuvisLauncherPathProbe]::GetNumberOfLinks($Path)
}

function Get-FinalPath([string]$Path) {
    Initialize-PathProbe
    return [TuvisLauncherPathProbe]::GetFinalPath($Path)
}

function Get-DailyHomeDirectory {
    $profile = [Environment]::GetEnvironmentVariable('USERPROFILE', 'Process')
    if ([string]::IsNullOrWhiteSpace($profile)) {
        $profile = [Environment]::GetFolderPath('UserProfile')
    }
    if ([string]::IsNullOrWhiteSpace($profile)) { return $null }
    return (Get-NormalizedPath $profile)
}

function Assert-CandidateRootPathShape([string]$Root) {
    if ([string]::IsNullOrWhiteSpace($Root)) {
        Fail 'CANDIDATE_ROOT_INVALID' '候选根为空'
    }
    if (-not [IO.Path]::IsPathRooted($Root)) {
        Fail 'CANDIDATE_ROOT_INVALID' '候选根不是绝对路径'
    }
    if ($Root -notmatch '^[A-Za-z]:[\\/]') {
        Fail 'CANDIDATE_ROOT_INVALID' '候选根必须是本地磁盘绝对路径'
    }
    foreach ($segment in ($Root -split '[\\/]')) {
        if ($segment -eq '..') {
            Fail 'CANDIDATE_ROOT_INVALID' '候选根路径含 ".." 组件'
        }
    }
}

function Assert-OrdinaryAncestors([string]$Path) {
    $current = Get-NormalizedPath $Path
    while (-not [string]::IsNullOrEmpty($current)) {
        $item = Get-Item -LiteralPath $current -Force -ErrorAction SilentlyContinue
        if ($null -ne $item) {
            if (-not $item.PSIsContainer) {
                Fail 'CANDIDATE_ROOT_INVALID' "候选根路径组件不是目录: $current"
            }
            if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
                Fail 'CANDIDATE_ROOT_REPARSE' "候选根路径含目录联接/符号链接: $current"
            }
        }
        $parent = [IO.Path]::GetDirectoryName($current)
        if ([string]::IsNullOrEmpty($parent) -or $parent -eq $current) { break }
        $current = $parent
    }
}

function Assert-OwnerMarker([string]$Root) {
    $marker = Join-Path $Root $script:OwnerMarkerName
    if (-not (Test-Path -LiteralPath $marker -PathType Leaf)) {
        Fail 'CANDIDATE_ROOT_OWNER_MISSING' "缺少候选归属标记 $($script:OwnerMarkerName)"
    }
    $item = Get-Item -LiteralPath $marker -Force
    if ($item.PSIsContainer -or (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0)) {
        Fail 'CANDIDATE_ROOT_OWNER_INVALID' '候选归属标记不是普通文件'
    }
    try {
        if ((Get-FileLinkCount $marker) -ne 1) {
            Fail 'CANDIDATE_ROOT_OWNER_INVALID' '候选归属标记存在硬链接'
        }
    } catch {
        $code = Get-ThrownFailureCode $_
        if ($code -eq 'CANDIDATE_ROOT_OWNER_INVALID') { throw }
        Fail 'CANDIDATE_ROOT_OWNER_INVALID' "无法核对候选归属标记: $($_.Exception.Message)"
    }
    try {
        $raw = [IO.File]::ReadAllText($marker)
    } catch {
        Fail 'CANDIDATE_ROOT_OWNER_INVALID' '候选归属标记无法读取'
    }
    # Rust 读取上限为 identifier 长度 + 3，并只剥一个行尾。
    $limit = $script:Identifier.Length + 3
    if ($raw.Length -gt $limit) { $raw = $raw.Substring(0, $limit) }
    $value = $raw
    if ($value.EndsWith("`r`n")) {
        $value = $value.Substring(0, $value.Length - 2)
    } elseif ($value.EndsWith("`n")) {
        $value = $value.Substring(0, $value.Length - 1)
    }
    if ($value -cne $script:Identifier) {
        Fail 'CANDIDATE_ROOT_OWNER_INVALID' '候选归属标记内容与候选标识不符'
    }
}

function Assert-CandidateDataTree([string]$Root) {
    $data = Join-Path $Root '.tuvis'
    if (-not (Test-Path -LiteralPath $data)) { return }
    $dataItem = Get-Item -LiteralPath $data -Force
    if (-not $dataItem.PSIsContainer -or (($dataItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0)) {
        Fail 'CANDIDATE_ROOT_REPARSE' '候选 .tuvis 不是普通目录'
    }
    # 与 Rust verify_data_tree 的已知对象类型检查对齐：目录/文件身份不能被交换。
    $knownEntries = @(
        [pscustomobject]@{ Relative = 'logs'; IsDirectory = $true },
        [pscustomobject]@{ Relative = 'tuvis.db'; IsDirectory = $false },
        [pscustomobject]@{ Relative = 'tuvis.db-wal'; IsDirectory = $false },
        [pscustomobject]@{ Relative = 'tuvis.db-shm'; IsDirectory = $false },
        [pscustomobject]@{ Relative = 'tuvis.db-journal'; IsDirectory = $false },
        [pscustomobject]@{ Relative = 'codex-uia-approved-device'; IsDirectory = $false },
        [pscustomobject]@{ Relative = 'logs\mam.log'; IsDirectory = $false },
        [pscustomobject]@{ Relative = 'logs\mam.log.old'; IsDirectory = $false }
    )
    foreach ($known in $knownEntries) {
        $knownPath = Join-Path $data $known.Relative
        $knownItem = Get-Item -LiteralPath $knownPath -Force -ErrorAction SilentlyContinue
        if ($null -eq $knownItem) { continue }
        if (($knownItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
            Fail 'CANDIDATE_ROOT_REPARSE' "候选数据对象是联接/符号链接: $($knownItem.FullName)"
        }
        if ($knownItem.PSIsContainer -ne $known.IsDirectory) {
            Fail 'CANDIDATE_ROOT_INVALID' "候选数据对象类型不符: $($knownItem.FullName)"
        }
        if (-not $known.IsDirectory) {
            $knownLinks = $null
            try {
                $knownLinks = Get-FileLinkCount $knownPath
            } catch {
                Fail 'CANDIDATE_ROOT_INVALID' "无法核对数据文件链接数: $($knownItem.FullName)"
            }
            if ($knownLinks -ne 1) {
                Fail 'CANDIDATE_ROOT_HARDLINK' "候选数据文件存在硬链接: $($knownItem.FullName)"
            }
        }
    }
    $stack = New-Object System.Collections.Stack
    $stack.Push($data)
    while ($stack.Count -gt 0) {
        $dir = [string]$stack.Pop()
        foreach ($child in @(Get-ChildItem -LiteralPath $dir -Force -ErrorAction Stop)) {
            if (($child.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
                Fail 'CANDIDATE_ROOT_REPARSE' "候选数据树含联接/符号链接: $($child.FullName)"
            }
            if ($child.PSIsContainer) {
                $stack.Push($child.FullName)
            } elseif ($child -is [System.IO.FileInfo]) {
                $links = $null
                try {
                    $links = Get-FileLinkCount $child.FullName
                } catch {
                    Fail 'CANDIDATE_ROOT_INVALID' "无法核对数据文件链接数: $($child.FullName)"
                }
                if ($links -ne 1) {
                    Fail 'CANDIDATE_ROOT_HARDLINK' "候选数据文件存在硬链接: $($child.FullName)"
                }
            } else {
                Fail 'CANDIDATE_ROOT_REPARSE' "候选数据树含非普通对象: $($child.FullName)"
            }
        }
    }
}

# 位置与日用数据重叠检查（不要求候选根已存在；-Start 首次创建前也用它）。
function Assert-CandidateRootLocation {
    param(
        [Parameter(Mandatory)][string]$Root,
        [string]$DailyHome = ''
    )
    Assert-CandidateRootPathShape $Root
    if ([string]::IsNullOrWhiteSpace($DailyHome)) {
        $DailyHome = Get-DailyHomeDirectory
    }
    if ([string]::IsNullOrWhiteSpace($DailyHome)) {
        Fail 'CANDIDATE_ROOT_INVALID' '无法确定日用主目录（USERPROFILE），拒绝候选根'
    }
    $normalized = Get-NormalizedPath $Root
    $dailyKey = Get-PathKey $DailyHome
    $candidateKey = Get-PathKey $normalized
    if ($dailyKey -ceq $candidateKey -or $dailyKey.StartsWith($candidateKey + '\')) {
        Fail 'CANDIDATE_ROOT_OVERLAPS_DAILY' '候选根覆盖了日用主目录'
    }
    $dailyData = Join-Path $DailyHome '.tuvis'
    $dailyDataKeys = @(Get-PathKey $dailyData)
    $dailyDataItem = Get-Item -LiteralPath $dailyData -Force -ErrorAction SilentlyContinue
    if ($null -ne $dailyDataItem -and (($dailyDataItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0)) {
        try {
            $dailyDataKeys += Get-PathKey (Get-FinalPath $dailyData)
        } catch {
            # 解析失败仍用字面路径比较；不因日用链接解析失败而放行其他检查。
        }
    }
    foreach ($key in $dailyDataKeys) {
        if ($candidateKey -ceq $key -or $candidateKey.StartsWith($key + '\') -or $key.StartsWith($candidateKey + '\')) {
            Fail 'CANDIDATE_ROOT_OVERLAPS_DAILY' '候选根与日用 .tuvis 数据重叠'
        }
    }
}

function Assert-CandidateRoot {
    param(
        [Parameter(Mandatory)][string]$Root,
        [string]$DailyHome = ''
    )
    Assert-CandidateRootPathShape $Root
    $normalized = Get-NormalizedPath $Root
    # 原生队列候选额外拒绝 UIA 候选根形状（路径组件 / 归属标记 / 批准设备文件），
    # 两个候选不得共用数据根。UIA 流程不调用该函数。
    if ($script:NativeQueueMode) {
        Assert-NativeQueueRootIsolation $normalized
    }
    $rootItem = Get-Item -LiteralPath $normalized -Force -ErrorAction SilentlyContinue
    if ($null -eq $rootItem) {
        Fail 'CANDIDATE_ROOT_INVALID' "候选根不存在: $normalized；先运行 -Build 或 -Start 创建"
    }
    if (-not $rootItem.PSIsContainer) {
        Fail 'CANDIDATE_ROOT_INVALID' '候选根不是目录'
    }
    if (($rootItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
        Fail 'CANDIDATE_ROOT_REPARSE' '候选根是目录联接/符号链接'
    }
    Assert-OrdinaryAncestors (Split-Path -Parent $normalized)
    Assert-CandidateRootLocation -Root $normalized -DailyHome $DailyHome
    Assert-OwnerMarker $normalized
    Assert-CandidateDataTree $normalized
    return $normalized
}

function Initialize-CandidateRoot {
    $root = Get-NormalizedPath $script:CandidateHome
    Assert-CandidateRootPathShape $root
    if ($script:NativeQueueMode) {
        Assert-NativeQueueRootIsolation $root
    }
    $existed = Test-Path -LiteralPath $root
    if (-not $existed) {
        # 创建前先拒绝与日用数据重叠的位置，避免在日用目录里留下半成品。
        Assert-CandidateRootLocation -Root $root -DailyHome (Get-DailyHomeDirectory)
        Assert-OrdinaryAncestors (Split-Path -Parent $root)
        try {
            [void][IO.Directory]::CreateDirectory($root)
        } catch {
            Fail 'CANDIDATE_ROOT_INVALID' "无法创建候选根: $($_.Exception.Message)"
        }
        $marker = Join-Path $root $script:OwnerMarkerName
        try {
            [IO.File]::WriteAllText($marker, $script:Identifier, [System.Text.Encoding]::ASCII)
        } catch {
            Fail 'CANDIDATE_ROOT_INVALID' "无法写入候选归属标记: $($_.Exception.Message)"
        }
    }
    return (Assert-CandidateRoot -Root $root -DailyHome (Get-DailyHomeDirectory))
}

# P1-5 P2：生产预检通过之前的**只读**候选根归属/可创建性检查。
#
# 复审判据：离线门通过后就创建候选根并写归属标记，会在 sendable=false 时留下
# 已写的根。这里只做只读判定：根已存在 → 必须通过完整归属断言（不写任何东西）；
# 根不存在 → 只校验其规范路径形状/祖先/与日用数据不重叠、父目录可创建，
# 绝不 CreateDirectory、绝不写标记。真正的创建延迟到预检全部通过后。
function Assert-CandidateRootIsCreatableOrOwned {
    $root = Get-NormalizedPath $script:CandidateHome
    Assert-CandidateRootPathShape $root
    if ($script:NativeQueueMode) {
        Assert-NativeQueueRootIsolation $root
    }
    if (Test-Path -LiteralPath $root) {
        return (Assert-CandidateRoot -Root $root -DailyHome (Get-DailyHomeDirectory))
    }
    Assert-CandidateRootLocation -Root $root -DailyHome (Get-DailyHomeDirectory)
    Assert-OrdinaryAncestors (Split-Path -Parent $root)
    # 不创建目录：只检查最近的已存在祖先确实可写（可创建性），仍零写入。
    $probe = Split-Path -Parent $root
    while (-not [string]::IsNullOrEmpty($probe) -and -not (Test-Path -LiteralPath $probe)) {
        $probe = Split-Path -Parent $probe
    }
    if ([string]::IsNullOrEmpty($probe) -or -not (Test-Path -LiteralPath $probe -PathType Container)) {
        Fail 'CANDIDATE_ROOT_INVALID' '候选根的祖先目录不存在，无法创建'
    }
    Assert-LocalPath $probe
    return $root
}

function Assert-ApprovedDeviceState([string]$Root) {
    $path = Join-Path $Root (Join-Path '.tuvis' $script:ApprovedDeviceFileName)
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
        return 'pairing'
    }
    $item = Get-Item -LiteralPath $path -Force
    if ($item.PSIsContainer -or (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0)) {
        Fail 'APPROVED_DEVICE_INVALID' '本机批准设备文件不是普通文件'
    }
    try {
        if ((Get-FileLinkCount $path) -ne 1) {
            Fail 'APPROVED_DEVICE_INVALID' '本机批准设备文件存在硬链接'
        }
    } catch {
        $code = Get-ThrownFailureCode $_
        if ($code -eq 'APPROVED_DEVICE_INVALID') { throw }
        Fail 'APPROVED_DEVICE_INVALID' "无法核对本机批准设备文件: $($_.Exception.Message)"
    }
    $raw = [IO.File]::ReadAllText($path)
    if ($raw.Length -gt 256) {
        Fail 'APPROVED_DEVICE_INVALID' '本机批准设备文件过长'
    }
    $device = $raw.Trim()
    if ($device -cnotmatch '^[A-Za-z0-9-]{1,256}$') {
        Fail 'APPROVED_DEVICE_INVALID' '本机批准设备 ID 含非法字符'
    }
    # 不打印设备 ID。
    return 'approved'
}

# ---------------------------------------------------------------- 运行环境门禁

function Test-CandidateInstanceRunning {
    try {
        $mutex = [System.Threading.Mutex]::OpenExisting($script:InstanceMutexName)
        try {
            return $true
        } finally {
            $mutex.Dispose()
        }
    } catch [System.Threading.WaitHandleCannotBeOpenedException] {
        return $false
    } catch {
        # 无法打开按「可能存在实例」fail-closed。
        return $true
    }
}

function Get-PortOwnerProcessIds([int]$Port) {
    try {
        $connections = @(Get-NetTCPConnection -State Listen -LocalPort $Port -ErrorAction Stop)
        return @($connections | ForEach-Object { [int]$_.OwningProcess } | Sort-Object -Unique)
    } catch {
        $lines = @(netstat -ano -p tcp 2>$null)
        foreach ($line in $lines) {
            if ([string]$line -match ('^\s*TCP\s+\S+:' + $Port + '\s+\S+\s+LISTENING\s+(\d+)')) {
                return @([int]$Matches[1])
            }
        }
        return @()
    }
}

function Get-ApprovedThreadScope {
    $raw = [Environment]::GetEnvironmentVariable('TUVIS_CODEX_UIA_THREADS', 'Process')
    if ([string]::IsNullOrWhiteSpace($raw)) {
        Fail 'THREAD_SCOPE_MISSING' '未设置 TUVIS_CODEX_UIA_THREADS（两条已批准原线程，逗号分隔）'
    }
    $ids = @($raw.Split(',') | ForEach-Object { $_.Trim() })
    if ($ids.Count -ne 2) {
        Fail 'THREAD_SCOPE_INVALID' 'TUVIS_CODEX_UIA_THREADS 必须恰好包含两条线程 ID'
    }
    foreach ($id in $ids) {
        if ($id -cnotmatch '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$') {
            Fail 'THREAD_SCOPE_INVALID' '线程 ID 必须是小写 UUID（36 位十六进制/连字符）'
        }
    }
    if ($ids[0] -ceq $ids[1]) {
        Fail 'THREAD_SCOPE_INVALID' '两条批准原线程 ID 不能相同'
    }
    # 不打印线程 ID。
    return ($ids[0] + ',' + $ids[1])
}

function Get-UiaScopeBindingDigest([string]$ThreadScope) {
    # 线程范围绑定摘要（只输出摘要，不输出线程 ID）：
    #   SHA-256(UTF-8("tuvis/uia-scope-binding/v1" + NUL + A + NUL + B))
    # 恰好两条小写 UUID、逗号分隔；顺序敏感（A/B 对调即不同摘要）。
    $ids = @($ThreadScope.Split(',') | ForEach-Object { $_.Trim() })
    if ($ids.Count -ne 2 -or
        [string]::IsNullOrWhiteSpace($ids[0]) -or
        [string]::IsNullOrWhiteSpace($ids[1])) {
        Fail 'T6W1_SCOPE_INVALID' '线程范围必须恰好包含两条线程 ID'
    }
    foreach ($id in $ids) {
        if ($id -cnotmatch '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$') {
            Fail 'T6W1_SCOPE_INVALID' '线程 ID 必须是小写 UUID（36 位十六进制/连字符）'
        }
    }
    if ($ids[0] -ceq $ids[1]) {
        Fail 'T6W1_SCOPE_INVALID' '两条线程 ID 不能相同'
    }
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        $text = $script:T6W1ScopeBindingDomain + [char]0 + $ids[0] + [char]0 + $ids[1]
        $bytes = $sha.ComputeHash([System.Text.Encoding]::UTF8.GetBytes($text))
    } finally {
        $sha.Dispose()
    }
    return (($bytes | ForEach-Object { $_.ToString('x2') }) -join '')
}

function Test-T6W1CanonicalSha256([string]$Value) {
    # 只接受规范小写 64 位 hex；不做 trim/lower 后再比较的宽容处理。
    return ($Value -cmatch $script:T6W1Sha256Pattern)
}

function Get-CandidateExecutablePath($Manifest) {
    $buildId = [string](Get-JsonField $Manifest 'buildId')
    return (Join-Path $script:ArtifactRoot "$buildId\$script:Target\debug\tuvis.exe")
}

function Get-T3ToolFixedPath([string]$BuildId) {
    if ($BuildId -cnotmatch '^[0-9a-f]{32}$') {
        Fail 'ARTIFACT_SCHEMA_MISMATCH' '无效的 build ID'
    }
    return (Join-Path $script:ArtifactRoot "$BuildId\$script:Target\debug\uia_smoke.exe")
}

function Get-T3ToolRelativePath([string]$BuildId) {
    return ($BuildId + '/' + $script:Target + '/debug/uia_smoke.exe')
}

function Assert-T3ManifestTool($Manifest) {
    # 冻结工具只认本清单 buildId 对应的固定产物；任何任意路径的「回放工具」
    # 都不能作为证据来源。哈希同时与 manifest.tools 记录和实际文件核对。
    $buildId = [string](Get-JsonField $Manifest 'buildId')
    $toolPath = Get-T3ToolFixedPath $buildId
    $tools = Get-JsonField $Manifest 'tools'
    $entry = Get-JsonField $tools 'uia_smoke'
    if ($null -eq $entry) {
        Fail 'T3_TOOL_UNBOUND' 'manifest 缺少 tools.uia_smoke 冻结工具记录'
    }
    $recordedPath = [string](Get-JsonField $entry 'path')
    if ([string]::IsNullOrWhiteSpace($recordedPath)) {
        Fail 'T3_TOOL_UNBOUND' 'manifest.tools.uia_smoke 缺少 path'
    }
    $normalized = $recordedPath.Replace('\', '/').TrimStart('./')
    if ($normalized -cne (Get-T3ToolRelativePath $buildId)) {
        Fail 'T3_TOOL_PATH_MISMATCH' 'manifest.tools.uia_smoke.path 不是本次 build 的固定产物'
    }
    if (-not (Test-Path -LiteralPath $toolPath -PathType Leaf)) {
        Fail 'T3_TOOL_MISSING' "固定回放工具不存在: $toolPath"
    }
    $actual = Get-SafeFileSha256 $toolPath
    $recorded = ([string](Get-JsonField $entry 'sha256')).Trim().ToLowerInvariant()
    if ($recorded -cnotmatch '^[0-9a-f]{64}$') {
        Fail 'T3_TOOL_UNBOUND' 'manifest.tools.uia_smoke.sha256 不是 SHA-256'
    }
    if ($null -eq $actual -or $recorded -cne $actual) {
        Fail 'T3_TOOL_HASH_MISMATCH' '固定工具哈希与 manifest 记录不一致'
    }
    return [pscustomobject]@{ Path = $toolPath; Sha256 = $actual }
}

function Resolve-T3EvidencePath([string]$Path) {
    # 证据内的路径：绝对路径原样使用；相对路径相对仓库根解析。空/非法返回 null。
    if ([string]::IsNullOrWhiteSpace($Path)) { return $null }
    try {
        if ([IO.Path]::IsPathRooted($Path)) { return [IO.Path]::GetFullPath($Path) }
        return [IO.Path]::GetFullPath((Join-Path $script:RepoRoot $Path))
    } catch {
        return $null
    }
}

function Get-SafeFileSha256([string]$Path) {
    # 就绪检查只报告事实：文件不存在/不可读返回 null，由调用方给稳定 reason，
    # 不抛 Fail（避免把缺证据记成通用异常）。
    if ([string]::IsNullOrWhiteSpace($Path)) { return $null }
    try {
        if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { return $null }
        return ((Get-FileHash -LiteralPath $Path -Algorithm SHA256 -ErrorAction Stop).Hash).ToLowerInvariant()
    } catch {
        return $null
    }
}

function Get-BytesSha256([byte[]]$Bytes) {
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        $digest = $sha.ComputeHash($Bytes)
    } finally {
        $sha.Dispose()
    }
    return (($digest | ForEach-Object { $_.ToString('x2') }) -join '')
}

function Read-T3JsonFileSnapshot([string]$Path) {
    # 一次读取冻结字节、摘要与文本（剥 BOM）。门禁解析与复审浏览器字节绑定
    # 使用同一份快照，不在哈希后再按路径重读（避免两读之间被替换）。
    # 文件不存在/不可读返回 null，由调用方给稳定 reason。
    if ([string]::IsNullOrWhiteSpace($Path)) { return $null }
    try {
        if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { return $null }
        $bytes = [IO.File]::ReadAllBytes($Path)
    } catch {
        return $null
    }
    $text = [System.Text.Encoding]::UTF8.GetString($bytes)
    if ($text.Length -gt 0 -and [int]$text[0] -eq 0xFEFF) {
        $text = $text.Substring(1)
    }
    return [pscustomobject]@{
        Bytes = $bytes
        Text = $text
        Sha256 = (Get-BytesSha256 $bytes)
    }
}

function Get-NormalizedHash($Value) {
    if ($null -eq $Value) { return '' }
    return ([string]$Value).Trim().ToLowerInvariant()
}

function Get-TextSha256([string]$Text) {
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        $bytes = $sha.ComputeHash([System.Text.Encoding]::UTF8.GetBytes($Text))
    } finally {
        $sha.Dispose()
    }
    return (($bytes | ForEach-Object { $_.ToString('x2') }) -join '')
}

function Get-T3ScenarioId($Scenario) {
    foreach ($name in @('scenario', 'id', 'name')) {
        $value = [string](Get-JsonField $Scenario $name)
        if (-not [string]::IsNullOrWhiteSpace($value)) { return $value }
    }
    return ''
}

# 旧 v1 判据（Test-T3PassMarker/Test-T3AssertionListPassed/Test-T3ScenarioPassed/
# Test-T3PortReleaseFree）已删除：唯一判据是 Get-BrowserEvidenceV2Failure（见
# 下方 v2 契约段），旧四正布尔与任意 pass 标记不得再被任何路径重新引入。

function Test-T3BrowserResultAllPassed($Result) {
    # 与生成器 Assert-BrowserResultPassed 共用同一份版本化契约与强类型判据。
    # v1 四正布尔（sse_snapshot/emit_delivered/sse_transition/poll_sessions_after_disconnect）
    # 不再能通过；漏/重/别名/字符串布尔/新旧指纹混用/报告字节替换均由
    # Get-BrowserEvidenceV2Failure 逐项拒绝。
    $contract = Get-BrowserEvidenceContractCore
    if ($null -eq $contract) { return $false }
    return ($null -eq (Get-BrowserEvidenceV2Failure $Result $contract))
}

function Test-T3ReviewApproved($Result) {
    return (([string](Get-JsonField $Result 'verdict')).Trim().ToLowerInvariant() -eq 'approved')
}

function Test-T3ResultBuildBinding($Result, [string]$BuildId, [string]$SourceAggregate, [string]$ManifestHash) {
    # 浏览器/复审必须声明本次构建身份；缺字段、旧 buildId、不同 source/
    # manifest 指纹都不算本轮结果。
    $recordedBuild = [string](Get-JsonField $Result 'buildId')
    $recordedSource = [string](Get-JsonField $Result 'sourceAggregate')
    $recordedManifest = ([string](Get-JsonField $Result 'manifestSha256')).Trim().ToLowerInvariant()
    if ([string]::IsNullOrWhiteSpace($recordedBuild) -or
        [string]::IsNullOrWhiteSpace($recordedSource) -or
        [string]::IsNullOrWhiteSpace($recordedManifest)) {
        return $false
    }
    return ($recordedBuild -ceq $BuildId -and
        $recordedSource -ceq $SourceAggregate -and
        $recordedManifest -ceq $ManifestHash)
}

# ---------------------------------------------------------------- 测试宿主与伺服资源绑定

# 只接受 JSON 对象（ConvertFrom-Json 的 PSCustomObject 或内部 OrderedDictionary）；
# 数组、字符串、数字、布尔与 null 都不算 servedAssets 表。
function Test-T3AssetMap($Value) {
    if ($null -eq $Value) { return $false }
    return ($Value -is [System.Management.Automation.PSCustomObject] -or
        $Value -is [System.Collections.IDictionary])
}

function Get-T3AssetNames($Map) {
    if ($Map -is [System.Collections.IDictionary]) {
        return @($Map.Keys | ForEach-Object { [string]$_ })
    }
    return @($Map.PSObject.Properties | ForEach-Object { [string]$_.Name })
}

# ---------------------------------------------------------------- 浏览器证据 v2 强类型契约

# 只接受 JSON 对象键集合完全等于期望集合；多字段、少字段、旧别名（如
# hostSha256 / sse_snapshot）都不算同一契约。顺序由数组/断言位次单独核对。
function Get-JsonObjectKeyList($Value) {
    if ($Value -is [System.Collections.IDictionary]) {
        return @($Value.Keys | ForEach-Object { [string]$_ })
    }
    if ($Value -is [System.Management.Automation.PSCustomObject]) {
        return @($Value.PSObject.Properties | ForEach-Object { [string]$_.Name })
    }
    return $null
}

function Test-ExactJsonKeySet($Value, [string[]]$Expected) {
    $keys = Get-JsonObjectKeyList $Value
    if ($null -eq $keys) { return $false }
    if ($keys.Count -ne $Expected.Count) { return $false }
    foreach ($name in $Expected) {
        if (-not ($keys -ccontains $name)) { return $false }
    }
    return $true
}

function Test-JsonIntegerValue($Value, [long]$Minimum, [long]$Maximum) {
    if ($Value -is [bool] -or $null -eq $Value) { return $false }
    if ($Value -is [int] -or $Value -is [long] -or $Value -is [int16] -or $Value -is [byte]) {
        $number = [long]$Value
        return ($number -ge $Minimum -and $number -le $Maximum)
    }
    if ($Value -is [double] -or $Value -is [decimal]) {
        $number = [double]$Value
        return ($number -eq [Math]::Floor($number) -and $number -ge $Minimum -and $number -le $Maximum)
    }
    return $false
}

function Test-BrowserHashString($Value) {
    return ([string]$Value -cmatch '^[0-9a-f]{64}$')
}

function Test-BrowserNonEmptyString($Value) {
    return (-not [string]::IsNullOrWhiteSpace([string]$Value))
}

# 证据不得记录 Cookie/PIN/原票：逐层扫描对象属性名（servedAssets 的键是资源
# 文件名，但同样不允许出现这些精确名称）。值不扫描，避免把十六进制摘要误判。
function Test-BrowserEvidenceNoSensitiveKeys($Value, [string[]]$SensitiveNames, [int]$Depth = 0) {
    if ($Depth -gt 32 -or $null -eq $Value) { return $true }
    if ($Value -is [string] -or $Value -is [bool] -or $Value -is [int] -or $Value -is [long] -or
        $Value -is [double] -or $Value -is [decimal]) {
        return $true
    }
    if ($Value -is [System.Collections.IDictionary]) {
        foreach ($key in @($Value.Keys)) {
            $name = [string]$key
            if ($SensitiveNames -contains $name.ToLowerInvariant()) { return $false }
            if (-not (Test-BrowserEvidenceNoSensitiveKeys $Value[$key] $SensitiveNames ($Depth + 1))) {
                return $false
            }
        }
        return $true
    }
    if ($Value -is [System.Management.Automation.PSCustomObject]) {
        foreach ($property in @($Value.PSObject.Properties)) {
            if ($SensitiveNames -contains ([string]$property.Name).ToLowerInvariant()) { return $false }
            if (-not (Test-BrowserEvidenceNoSensitiveKeys $property.Value $SensitiveNames ($Depth + 1))) {
                return $false
            }
        }
        return $true
    }
    if ($Value -is [System.Collections.IEnumerable]) {
        foreach ($item in $Value) {
            if (-not (Test-BrowserEvidenceNoSensitiveKeys $item $SensitiveNames ($Depth + 1))) {
                return $false
            }
        }
    }
    return $true
}

# servedAssets 规范摘要：按资源名 ordinal 升序，每行 "<sha256>  <name>"，
# LF 连接（无尾随换行），UTF-8 SHA-256。Playwright 侧用同一算法生成。
function Get-T3AssetCanonicalDigest($Map) {
    if (-not (Test-T3AssetMap $Map)) { return '' }
    $names = [string[]]@(Get-T3AssetNames $Map)
    if ($names.Count -eq 0) { return '' }
    [Array]::Sort($names, [System.StringComparer]::Ordinal)
    $lines = @()
    foreach ($name in $names) {
        $hash = Get-NormalizedHash (Get-JsonField $Map $name)
        if ($hash -cnotmatch '^[0-9a-f]{64}$') { return '' }
        $lines += ($hash + '  ' + $name)
    }
    return (Get-TextSha256 ($lines -join "`n"))
}

function Get-BrowserEvidenceAssertionFieldNames([string]$Name) {
    switch ($Name) {
        'sse_snapshot_from_browser' {
            return @('name', 'ok', 'pageMarker', 'eventsPath', 'pageEventSeq', 'frameOrder',
                'aCardKey', 'bCardKey', 'aCardCount', 'snapshotSessionIds')
        }
        'sse_a_transition_renders_same_card' {
            return @('name', 'ok', 'emitStatus', 'emitDelivered', 'frameOrder', 'transitionSessionId',
                'aCardKey', 'aStateChanged')
        }
        'sse_wrong_form_zero_frames' {
            return @('name', 'ok', 'marker', 'injectionOrder', 'sameAKey', 'wrongForm',
                'filterLayerAccepted', 'markerFrameCount', 'sentinelOrder', 'sentinelSessionId',
                'sentinelVisible')
        }
        'sse_out_of_scope_zero_frames' {
            return @('name', 'ok', 'marker', 'injectionOrder', 'outOfScopeKey', 'filterLayerAccepted',
                'markerFrameCount', 'cCardCount', 'sentinelOrder', 'sentinelSessionId', 'sentinelVisible')
        }
        'browser_auto_polls_after_disconnect' {
            return @('name', 'ok', 'probeInitiator', 'eventsPath', 'disconnectedAtMs', 'failures',
                'gets', 'reconcileIntervalMs')
        }
        'original_a_card_survives_fallback' {
            return @('name', 'ok', 'aCardKey', 'cardInstanceToken', 'checkpoints', 'restUpdateMarker',
                'restUpdateResponseMarker', 'restUpdateResponseSeq')
        }
        default { return @() }
    }
}

function Test-StringArrayExactly([string[]]$Actual, [string[]]$Expected, [switch]$CaseSensitive) {
    if ($null -eq $Actual -or $Actual.Count -ne $Expected.Count) { return $false }
    for ($index = 0; $index -lt $Expected.Count; $index++) {
        if ($CaseSensitive) {
            if ($Actual[$index] -cne $Expected[$index]) { return $false }
        } elseif ($Actual[$index] -ne $Expected[$index]) {
            return $false
        }
    }
    return $true
}

# 读取并核对版本化契约文件本身：schema/版本/断言名/字段表必须与脚本内
# 常量逐字一致。契约被改名、放宽或插入别名时返回 null，任何证据都不能签。
# 注意：本函数与下方各校验函数是**唯一实现**；write-t3-replay-evidence.ps1
# 通过 Import-SharedBrowserEvidenceValidator 从本文件 AST 原样加载这些函数，
# 不允许复制出第二份判据。
function Get-BrowserEvidenceContractCore {
    if ($null -ne $script:BrowserEvidenceContractCache) { return $script:BrowserEvidenceContractCache }
    if (-not (Test-Path -LiteralPath $script:BrowserEvidenceContractPath -PathType Leaf)) { return $null }
    try {
        $contract = Get-Content -LiteralPath $script:BrowserEvidenceContractPath -Raw -Encoding UTF8 -ErrorAction Stop |
            ConvertFrom-Json
    } catch {
        return $null
    }
    if ($null -eq $contract -or $contract -is [array]) { return $null }
    if ([string](Get-JsonField $contract 'schema') -cne $script:BrowserEvidenceSchema) { return $null }
    if (-not (Test-JsonIntegerValue (Get-JsonField $contract 'contractVersion') 2 2)) { return $null }
    $arrayChecks = @(
        @('topLevelKeys', $script:BrowserEvidenceTopLevelKeys),
        @('scenarioKeys', $script:BrowserEvidenceScenarioKeys),
        @('scenarioDomAssertionKeys', $script:BrowserEvidenceDomAssertionKeys),
        @('portReleaseKeys', $script:BrowserEvidencePortReleaseKeys),
        @('disconnectKeys', $script:BrowserEvidenceDisconnectKeys),
        @('cardKeysKeys', $script:BrowserEvidenceCardKeysKeys),
        @('pageRequestEntryKeys', $script:BrowserEvidencePageRequestEntryKeys),
        @('filterLayerKeys', $script:BrowserEvidenceFilterLayerKeys),
        @('checkpointKeys', $script:BrowserEvidenceCheckpointKeys),
        @('checkpointNames', $script:BrowserEvidenceCheckpointNames),
        @('assertionNames', $script:BrowserEvidenceAssertionNames),
        @('failureKeys', $script:BrowserEvidenceFailureKeys),
        @('getKeys', $script:BrowserEvidenceGetKeys)
    )
    foreach ($check in $arrayChecks) {
        $rawKeys = Get-JsonField $contract $check[0]
        $actual = @($rawKeys | ForEach-Object { [string]$_ })
        if (-not (Test-StringArrayExactly $actual $check[1] -CaseSensitive)) { return $null }
    }
    $fields = Get-JsonField $contract 'assertionFields'
    if (-not (Test-T3AssetMap $fields)) { return $null }
    $fieldNames = @(Get-T3AssetNames $fields)
    if ($fieldNames.Count -ne $script:BrowserEvidenceAssertionNames.Count) { return $null }
    foreach ($name in $script:BrowserEvidenceAssertionNames) {
        if (-not ($fieldNames -ccontains $name)) { return $null }
        $rawFields = Get-JsonField $fields $name
        $actualFields = @($rawFields | ForEach-Object { [string]$_ })
        $expectedFields = Get-BrowserEvidenceAssertionFieldNames $name
        if (-not (Test-StringArrayExactly $actualFields $expectedFields -CaseSensitive)) { return $null }
    }
    $script:BrowserEvidenceContractCache = $contract
    return $contract
}

function Test-BrowserPortReleaseRecord($Value) {
    if (-not (Test-ExactJsonKeySet $Value $script:BrowserEvidencePortReleaseKeys)) { return $false }
    if (-not (Test-JsonIntegerValue (Get-JsonField $Value 'port') 1 65535)) { return $false }
    $listening = Get-JsonField $Value 'listeningAfterStop'
    if ($listening -isnot [bool] -or [bool]$listening) { return $false }
    return ([string](Get-JsonField $Value 'conclusion') -ceq 'free')
}

function Test-BrowserServedAssetsRecord($Value, [string]$Digest) {
    if (-not (Test-T3AssetMap $Value)) { return $false }
    $names = @(Get-T3AssetNames $Value)
    if ($names.Count -eq 0) { return $false }
    foreach ($name in $names) {
        if (-not (Test-BrowserHashString (Get-JsonField $Value $name))) { return $false }
    }
    $actual = Get-T3AssetCanonicalDigest $Value
    if ([string]::IsNullOrWhiteSpace($actual) -or $actual -cne (Get-NormalizedHash $Digest)) { return $false }
    return $true
}

function Test-BrowserAssertionEnvelope($Assertion, [string]$ExpectedName) {
    if (-not (Test-ExactJsonKeySet $Assertion (Get-BrowserEvidenceAssertionFieldNames $ExpectedName))) {
        return $false
    }
    if ([string](Get-JsonField $Assertion 'name') -cne $ExpectedName) { return $false }
    $ok = Get-JsonField $Assertion 'ok'
    return ($ok -is [bool] -and [bool]$ok)
}

# 页面请求日志索引：seq 必须从 1 连续；返回 seq → 条目哈希表。任何形状不符
# 返回 $null（由调用方给出具体失败原因）。
function Get-BrowserPageRequestIndex($Log) {
    if ($null -eq $Log) { return $null }
    $entries = @($Log)
    $index = @{}
    $expectedSeq = 1
    foreach ($entry in $entries) {
        if (-not (Test-ExactJsonKeySet $entry $script:BrowserEvidencePageRequestEntryKeys)) { return $null }
        $seq = [long](Get-JsonField $entry 'seq')
        if ($seq -ne $expectedSeq) { return $null }
        if ([string](Get-JsonField $entry 'method') -cne 'GET') { return $null }
        $path = [string](Get-JsonField $entry 'path')
        if ([string]::IsNullOrWhiteSpace($path) -or -not $path.StartsWith('/')) { return $null }
        if ([string](Get-JsonField $entry 'origin') -cne $script:BrowserEvidenceRequestOrigin) { return $null }
        if (-not (Test-JsonIntegerValue (Get-JsonField $entry 'status') 0 599)) { return $null }
        # Hashtable 键必须与查找时同一 CLR 类型（Int32），否则 Int64 查询
        # 找不到 Int32 键，会误报“页面请求未背书”。
        $index[[int]$expectedSeq] = [pscustomobject]@{
            Seq = [long]$seq
            Path = $path
            Status = [int](Get-JsonField $entry 'status')
        }
        $expectedSeq++
    }
    if ($index.Count -eq 0) { return $null }
    return $index
}

# 场景驱动结果：三场景 PASS 不能只凭端点可达，必须绑定该场景实际执行的
# W4 本机 prepare/mobile post/verify-refusal/clear（一次 + 二次拒绝）与
# W1/W2 的 route/fill/submit/navigate 计数。返回 $null 表示通过。
function Get-BrowserScenarioDriverFailure($Scenario, [string]$Id) {
    $driver = Get-JsonField $Scenario 'driver'
    if (-not (Test-ExactJsonKeySet $driver $script:BrowserEvidenceScenarioDriverKeys)) {
        return ('scenario driver keys do not match v2 contract: ' + $Id)
    }
    if ([string](Get-JsonField $driver 'scenario') -cne $Id) {
        return ('scenario driver scenario mismatch: ' + $Id)
    }
    $expectedSteps = @($script:BrowserEvidenceScenarioDriverSteps[$Id])
    if ($expectedSteps.Count -eq 0) { return ('scenario driver has no expected steps: ' + $Id) }
    # Get-JsonField 返回 ,$value；先落到变量再 @() 展开，避免二次包裹成单元素。
    $stepsRaw = Get-JsonField $driver 'steps'
    $steps = @($stepsRaw)
    if ($steps.Count -ne $expectedSteps.Count) {
        return ('scenario driver step count mismatch: ' + $Id)
    }
    for ($index = 0; $index -lt $steps.Count; $index++) {
        $step = $steps[$index]
        if (-not (Test-ExactJsonKeySet $step $script:BrowserEvidenceScenarioDriverStepKeys)) {
            return ('scenario driver step keys do not match v2 contract: ' + $Id)
        }
        if ([string](Get-JsonField $step 'name') -cne $expectedSteps[$index]) {
            return ('scenario driver step name/order mismatch: ' + $Id + '.' + $expectedSteps[$index])
        }
        $ok = Get-JsonField $step 'ok'
        if ($ok -isnot [bool] -or -not [bool]$ok) {
            return ('scenario driver step not boolean true: ' + $Id + '.' + $expectedSteps[$index])
        }
        $evidence = Get-JsonField $step 'evidence'
        if (-not (Test-ExactJsonKeySet $evidence $script:BrowserEvidenceScenarioDriverEvidenceKeys)) {
            return ('scenario driver evidence keys do not match v2 contract: ' + $Id + '.' + $expectedSteps[$index])
        }
        foreach ($name in @('navigateCount', 'fillCount', 'submitCount', 'clearCount')) {
            if (-not (Test-JsonIntegerValue (Get-JsonField $evidence $name) 0 1000)) {
                return ('scenario driver evidence count invalid: ' + $Id + '.' + $expectedSteps[$index] + '.' + $name)
            }
        }
        foreach ($name in @('ledgerStates', 'w4States')) {
            $valuesRaw = Get-JsonField $evidence $name
            $values = @($valuesRaw)
            foreach ($value in $values) {
                if (-not (Test-BrowserNonEmptyString $value)) {
                    return ('scenario driver evidence list invalid: ' + $Id + '.' + $expectedSteps[$index] + '.' + $name)
                }
            }
        }
    }
    # 场景级因果：计数必须与场景语义一致（不允许只把端点“可达”记成通过）。
    $lastEvidence = Get-JsonField $steps[$steps.Count - 1] 'evidence'
    $navigate = [int](Get-JsonField $lastEvidence 'navigateCount')
    $fill = [int](Get-JsonField $lastEvidence 'fillCount')
    $submit = [int](Get-JsonField $lastEvidence 'submitCount')
    $clear = [int](Get-JsonField $lastEvidence 'clearCount')
    $ledgerRaw = Get-JsonField $lastEvidence 'ledgerStates'
    $ledgerStates = @($ledgerRaw)
    $w4Raw = Get-JsonField $lastEvidence 'w4States'
    $w4States = @($w4Raw)
    if ($ledgerStates.Count -eq 0) { return ('scenario driver ledger evidence empty: ' + $Id) }
    switch ($Id) {
        'w4' {
            if ($clear -lt 1) { return 'w4 driver must record one clear' }
            if ($w4States.Count -eq 0) { return 'w4 driver must record w4 state sequence' }
            if (-not ($w4States -contains 'awaitingPost') -or -not ($w4States -contains 'authorized')) {
                return 'w4 driver must record awaitingPost then authorized states'
            }
        }
        'w1' {
            if ($navigate -ne 0) { return 'w1 driver must not navigate (A-only)' }
            if ($fill -lt 1 -or $submit -lt 1) { return 'w1 driver must fill and submit once' }
        }
        'w2' {
            if ($navigate -lt 1) { return 'w2 driver must navigate at least once' }
            if ($fill -lt 1 -or $submit -lt 1) { return 'w2 driver must fill and submit once' }
        }
    }
    return $null
}

# 返回 $null 表示通过；否则返回具体失败原因。
# 每个字段都按"数据核因果"读取，绝不只看 ok=true。页面请求日志、过滤层到达
# 与 A 卡连续性检查点互相交叉引用：独立字段凑齐也不能通过。
function Get-BrowserEvidenceV2Failure($Result, $Contract) {
    if ($null -eq $Contract) { return 'browser evidence contract missing or altered' }
    if (-not (Test-ExactJsonKeySet $Result $script:BrowserEvidenceTopLevelKeys)) {
        return 'browser top-level keys do not match v2 contract'
    }
    if ([string](Get-JsonField $Result 'schema') -cne $script:BrowserEvidenceSchema) {
        return 'browser schema is not tuvis.t5.browser-result.v2'
    }
    if (-not (Test-JsonIntegerValue (Get-JsonField $Result 'contractVersion') 2 2)) {
        return 'browser contractVersion is not 2'
    }
    if (-not (Test-BrowserNonEmptyString (Get-JsonField $Result 'timestamp'))) {
        return 'browser timestamp missing'
    }
    $pageMarker = [string](Get-JsonField $Result 'pageMarker')
    if ($pageMarker -cnotmatch $script:BrowserEvidencePageMarkerPattern) {
        return 'browser pageMarker is not canonical'
    }
    $buildId = [string](Get-JsonField $Result 'buildId')
    if ($buildId -cnotmatch '^[0-9a-f]{32}$') { return 'browser buildId is not canonical' }
    $sourceAggregate = Get-NormalizedHash (Get-JsonField $Result 'sourceAggregate')
    $manifestSha256 = Get-NormalizedHash (Get-JsonField $Result 'manifestSha256')
    $testHostSha256 = Get-NormalizedHash (Get-JsonField $Result 'testHostSha256')
    if (-not (Test-BrowserHashString $sourceAggregate) -or
        -not (Test-BrowserHashString $manifestSha256) -or
        -not (Test-BrowserHashString $testHostSha256)) {
        return 'browser build/source/manifest/testHost fingerprint is not canonical'
    }
    if (-not (Test-BrowserNonEmptyString (Get-JsonField $Result 'hostExe'))) {
        return 'browser hostExe missing'
    }
    if (-not (Test-BrowserEvidenceNoSensitiveKeys $Result $script:BrowserEvidenceSensitiveKeys)) {
        return 'browser evidence records a sensitive key (cookie/pin/ticket)'
    }
    $servedAssets = Get-JsonField $Result 'servedAssets'
    $servedAssetsSha256 = [string](Get-JsonField $Result 'servedAssetsSha256')
    if (-not (Test-BrowserServedAssetsRecord $servedAssets $servedAssetsSha256)) {
        return 'browser servedAssets map or canonical digest mismatch'
    }

    $scenariosValue = Get-JsonField $Result 'scenarios'
    if ($null -eq $scenariosValue) { return 'browser scenarios missing' }
    $scenarios = @($scenariosValue)
    if ($scenarios.Count -ne 3) { return 'browser scenarios must be exactly w4/w1/w2' }
    $requiredScenarios = @('w4', 'w1', 'w2')
    $seenScenarios = @{}
    foreach ($scenario in $scenarios) {
        if (-not (Test-ExactJsonKeySet $scenario $script:BrowserEvidenceScenarioKeys)) {
            return 'browser scenario keys do not match v2 contract'
        }
        $id = (Get-T3ScenarioId $scenario).ToLowerInvariant()
        if ([string]::IsNullOrWhiteSpace($id) -or -not ($requiredScenarios -ccontains $id)) {
            return 'browser scenario id is unknown'
        }
        if ($seenScenarios.ContainsKey($id)) { return 'browser scenario id duplicated' }
        $seenScenarios[$id] = $true
        if ([string](Get-JsonField $scenario 'status') -cne 'pass') { return ('browser scenario status not pass: ' + $id) }
        foreach ($name in @('buildId', 'sourceAggregate', 'manifestSha256', 'testHostSha256', 'servedAssetsSha256')) {
            $scenarioValue = Get-JsonField $scenario $name
            $topValue = Get-JsonField $Result $name
            if ($name -eq 'buildId') {
                if ([string]$scenarioValue -cne [string]$topValue) { return ('browser scenario buildId mismatch: ' + $id) }
            } else {
                if ((Get-NormalizedHash $scenarioValue) -cne (Get-NormalizedHash $topValue)) {
                    return ('browser scenario fingerprint mismatch: ' + $id + '.' + $name)
                }
            }
        }
        if (-not (Test-BrowserServedAssetsRecord (Get-JsonField $scenario 'servedAssets') ([string](Get-JsonField $scenario 'servedAssetsSha256')))) {
            return ('browser scenario servedAssets mismatch: ' + $id)
        }
        if (-not (Test-BrowserPortReleaseRecord (Get-JsonField $scenario 'portRelease'))) {
            return ('browser scenario port not released: ' + $id)
        }
        $driverFailure = Get-BrowserScenarioDriverFailure $scenario $id
        if ($null -ne $driverFailure) { return $driverFailure }
        $domAssertionsValue = Get-JsonField $scenario 'domAssertions'
        $domAssertions = @($domAssertionsValue)
        if ($domAssertions.Count -eq 0) { return ('browser scenario has no DOM assertions: ' + $id) }
        $seenDomNames = @{}
        foreach ($domAssertion in $domAssertions) {
            if (-not (Test-ExactJsonKeySet $domAssertion $script:BrowserEvidenceDomAssertionKeys)) {
                return ('browser DOM assertion keys invalid: ' + $id)
            }
            $domName = [string](Get-JsonField $domAssertion 'name')
            if ([string]::IsNullOrWhiteSpace($domName) -or $seenDomNames.ContainsKey($domName)) {
                return ('browser DOM assertion name missing/duplicated: ' + $id)
            }
            $seenDomNames[$domName] = $true
            $domOk = Get-JsonField $domAssertion 'ok'
            if ($domOk -isnot [bool] -or -not [bool]$domOk) {
                return ('browser DOM assertion not boolean true: ' + $id + '.' + $domName)
            }
        }
    }
    foreach ($id in $requiredScenarios) {
        if (-not $seenScenarios.ContainsKey($id)) { return ('browser scenario missing: ' + $id) }
    }

    $disconnect = Get-JsonField $Result 'disconnect'
    if (-not (Test-ExactJsonKeySet $disconnect $script:BrowserEvidenceDisconnectKeys)) {
        return 'disconnect keys do not match v2 contract'
    }
    if ([string](Get-JsonField $disconnect 'status') -cne 'pass') { return 'disconnect status not pass' }
    if ([string](Get-JsonField $disconnect 'eventsPath') -cne $script:BrowserEvidenceEventsPath) {
        return 'disconnect eventsPath is not /m/api/v1/events'
    }
    if ([string](Get-JsonField $disconnect 'pageMarker') -cne $pageMarker) {
        return 'disconnect pageMarker does not match top-level'
    }
    foreach ($name in @('buildId', 'sourceAggregate', 'manifestSha256', 'testHostSha256', 'servedAssetsSha256')) {
        $disconnectValue = Get-JsonField $disconnect $name
        $topValue = Get-JsonField $Result $name
        if ($name -eq 'buildId') {
            if ([string]$disconnectValue -cne [string]$topValue) { return ('disconnect fingerprint mixed at ' + $name) }
        } else {
            if ((Get-NormalizedHash $disconnectValue) -cne (Get-NormalizedHash $topValue)) {
                return ('disconnect fingerprint mixed at ' + $name)
            }
        }
    }
    if (-not (Test-BrowserServedAssetsRecord (Get-JsonField $disconnect 'servedAssets') ([string](Get-JsonField $disconnect 'servedAssetsSha256')))) {
        return 'disconnect servedAssets map or canonical digest mismatch'
    }
    $cardKeys = Get-JsonField $disconnect 'cardKeys'
    if (-not (Test-ExactJsonKeySet $cardKeys $script:BrowserEvidenceCardKeysKeys)) {
        return 'disconnect cardKeys keys do not match v2 contract'
    }
    $aKey = [string](Get-JsonField $cardKeys 'A')
    $bKey = [string](Get-JsonField $cardKeys 'B')
    if ([string]::IsNullOrWhiteSpace($aKey) -or [string]::IsNullOrWhiteSpace($bKey) -or $aKey -ceq $bKey) {
        return 'disconnect cardKeys A/B missing or equal'
    }
    if (-not (Test-BrowserPortReleaseRecord (Get-JsonField $disconnect 'portRelease'))) {
        return 'disconnect port not released'
    }

    # ---- 同一 Playwright Page 的请求/响应日志（reviewer：不得用代理侧计数代替） ----
    $pageLogValue = Get-JsonField $disconnect 'pageRequestLog'
    if ($null -eq $pageLogValue) { return 'disconnect pageRequestLog missing' }
    $pageLog = @($pageLogValue)
    if ($pageLog.Count -eq 0) { return 'disconnect pageRequestLog empty' }
    $pageIndex = Get-BrowserPageRequestIndex $pageLog
    if ($null -eq $pageIndex) { return 'disconnect pageRequestLog shape invalid (seq/method/path/status/origin)' }
    $eventsEntries = @($pageIndex.Values | Where-Object { $_.Path.split('?')[0] -eq $script:BrowserEvidenceEventsPath })
    $eventsOkEntries = @($eventsEntries | Where-Object { $_.Status -eq 200 })
    if ($eventsOkEntries.Count -ne 1) { return 'pageRequestLog must contain exactly one 200 GET /events' }
    $eventsSeq = [long]$eventsOkEntries[0].Seq

    # ---- 过滤层到达：两条负例必须真的进了测试广播/过滤层 ----
    $filterLayer = Get-JsonField $disconnect 'filterLayer'
    if (-not (Test-ExactJsonKeySet $filterLayer $script:BrowserEvidenceFilterLayerKeys)) {
        return 'disconnect filterLayer keys do not match v2 contract'
    }
    foreach ($name in @('wrongFormAccepted', 'outOfScopeAccepted')) {
        $value = Get-JsonField $filterLayer $name
        if ($value -isnot [bool] -or -not [bool]$value) {
            return ('filter layer did not accept negative frame: ' + $name)
        }
    }
    foreach ($name in @('sentinelDeliveredA', 'sentinelDeliveredB')) {
        if (-not (Test-JsonIntegerValue (Get-JsonField $filterLayer $name) 1 1000000)) {
            return ('filter layer sentinel delivery count invalid: ' + $name)
        }
    }

    $assertionsValue = Get-JsonField $disconnect 'assertions'
    $assertions = @($assertionsValue)
    if ($assertions.Count -ne $script:BrowserEvidenceAssertionNames.Count) {
        return 'disconnect assertions must be exactly six'
    }
    $seenAssertionNames = @{}
    for ($index = 0; $index -lt $assertions.Count; $index++) {
        $expectedName = $script:BrowserEvidenceAssertionNames[$index]
        $assertion = $assertions[$index]
        if (-not (Test-BrowserAssertionEnvelope $assertion $expectedName)) {
            return ('disconnect assertion envelope invalid at index ' + $index + ': ' + $expectedName)
        }
        if ($seenAssertionNames.ContainsKey($expectedName)) { return ('disconnect assertion duplicated: ' + $expectedName) }
        $seenAssertionNames[$expectedName] = $true
    }

    $snapshot = $assertions[0]
    $snapshotFramesValue = Get-JsonField $snapshot 'frameOrder'
    $snapshotFrames = @($snapshotFramesValue)
    if (-not (Test-StringArrayExactly $snapshotFrames @('snapshot') -CaseSensitive)) {
        return 'snapshot frameOrder must be exactly [snapshot]'
    }
    if ([string](Get-JsonField $snapshot 'pageMarker') -cne $pageMarker) { return 'snapshot pageMarker mismatch' }
    if ([string](Get-JsonField $snapshot 'eventsPath') -cne $script:BrowserEvidenceEventsPath) { return 'snapshot eventsPath mismatch' }
    # 快照帧必须来自页面实际观测到的同一条 /events 请求（页日志交叉引用）。
    if (-not (Test-JsonIntegerValue (Get-JsonField $snapshot 'pageEventSeq') 1 1000000) -or
        [long](Get-JsonField $snapshot 'pageEventSeq') -ne $eventsSeq) {
        return 'snapshot pageEventSeq does not resolve to the observed /events request'
    }
    if ([string](Get-JsonField $snapshot 'aCardKey') -cne $aKey -or [string](Get-JsonField $snapshot 'bCardKey') -cne $bKey) {
        return 'snapshot card keys mismatch'
    }
    if (-not (Test-JsonIntegerValue (Get-JsonField $snapshot 'aCardCount') 1 1)) { return 'snapshot A card must be unique' }
    $snapshotIdsValue = Get-JsonField $snapshot 'snapshotSessionIds'
    $snapshotIds = @($snapshotIdsValue)
    if ($snapshotIds.Count -lt 2 -or -not ($snapshotIds -ccontains $aKey) -or -not ($snapshotIds -ccontains $bKey)) {
        return 'snapshot session ids missing A/B'
    }
    $uniqueIds = @($snapshotIds | Sort-Object -Unique)
    if ($uniqueIds.Count -ne $snapshotIds.Count) { return 'snapshot session ids duplicated' }

    $transition = $assertions[1]
    if (-not (Test-JsonIntegerValue (Get-JsonField $transition 'emitStatus') 200 200)) { return 'transition emitStatus not 200' }
    if (-not (Test-JsonIntegerValue (Get-JsonField $transition 'emitDelivered') 1 1000000)) { return 'transition emitDelivered < 1' }
    $transitionFramesValue = Get-JsonField $transition 'frameOrder'
    $transitionFrames = @($transitionFramesValue)
    if (-not (Test-StringArrayExactly $transitionFrames @('transition') -CaseSensitive)) {
        return 'transition frameOrder must be exactly [transition]'
    }
    if ([string](Get-JsonField $transition 'transitionSessionId') -cne $aKey) { return 'transition session id is not A' }
    if ([string](Get-JsonField $transition 'aCardKey') -cne $aKey) { return 'transition A card key mismatch' }
    $stateChanged = Get-JsonField $transition 'aStateChanged'
    if ($stateChanged -isnot [bool] -or -not [bool]$stateChanged) { return 'transition did not change original A card' }

    $wrongForm = $assertions[2]
    if (-not (Test-BrowserNonEmptyString (Get-JsonField $wrongForm 'marker'))) { return 'wrong-form marker missing' }
    if ([string](Get-JsonField $wrongForm 'sameAKey') -cne $aKey) { return 'wrong-form marker is not on A' }
    if ([string](Get-JsonField $wrongForm 'wrongForm') -cne $script:BrowserEvidenceWrongForm) {
        return 'wrong-form value is not cli'
    }
    $wrongAccepted = Get-JsonField $wrongForm 'filterLayerAccepted'
    if ($wrongAccepted -isnot [bool] -or -not [bool]$wrongAccepted -or
        -not [bool](Get-JsonField $filterLayer 'wrongFormAccepted')) {
        return 'wrong-form frame never reached the test filter layer'
    }
    if (-not (Test-JsonIntegerValue (Get-JsonField $wrongForm 'markerFrameCount') 0 0)) {
        return 'wrong-form marker reached browser frames'
    }
    $wrongInjection = Get-JsonField $wrongForm 'injectionOrder'
    $wrongSentinelOrder = Get-JsonField $wrongForm 'sentinelOrder'
    if (-not (Test-JsonIntegerValue $wrongInjection 1 1000000) -or
        -not (Test-JsonIntegerValue $wrongSentinelOrder 1 1000000) -or
        [long]$wrongSentinelOrder -le [long]$wrongInjection) {
        return 'wrong-form injection/sentinel order invalid'
    }
    if ([string](Get-JsonField $wrongForm 'sentinelSessionId') -cne $bKey) { return 'wrong-form sentinel is not B' }
    $wrongSentinelVisible = Get-JsonField $wrongForm 'sentinelVisible'
    if ($wrongSentinelVisible -isnot [bool] -or -not [bool]$wrongSentinelVisible) {
        return 'wrong-form sentinel B not observed'
    }

    $outOfScope = $assertions[3]
    if (-not (Test-BrowserNonEmptyString (Get-JsonField $outOfScope 'marker'))) { return 'out-of-scope marker missing' }
    $outKey = [string](Get-JsonField $outOfScope 'outOfScopeKey')
    if ([string]::IsNullOrWhiteSpace($outKey) -or $outKey -ceq $aKey -or $outKey -ceq $bKey) {
        return 'out-of-scope key missing or equals A/B'
    }
    $outAccepted = Get-JsonField $outOfScope 'filterLayerAccepted'
    if ($outAccepted -isnot [bool] -or -not [bool]$outAccepted -or
        -not [bool](Get-JsonField $filterLayer 'outOfScopeAccepted')) {
        return 'out-of-scope frame never reached the test filter layer'
    }
    if (-not (Test-JsonIntegerValue (Get-JsonField $outOfScope 'markerFrameCount') 0 0)) {
        return 'out-of-scope marker reached browser frames'
    }
    if (-not (Test-JsonIntegerValue (Get-JsonField $outOfScope 'cCardCount') 0 0)) {
        return 'out-of-scope C card appeared'
    }
    $outInjection = Get-JsonField $outOfScope 'injectionOrder'
    $outSentinelOrder = Get-JsonField $outOfScope 'sentinelOrder'
    if (-not (Test-JsonIntegerValue $outInjection 1 1000000) -or
        -not (Test-JsonIntegerValue $outSentinelOrder 1 1000000) -or
        [long]$outSentinelOrder -le [long]$outInjection) {
        return 'out-of-scope injection/sentinel order invalid'
    }
    if ([string](Get-JsonField $outOfScope 'sentinelSessionId') -cne $bKey) { return 'out-of-scope sentinel is not B' }
    $outSentinelVisible = Get-JsonField $outOfScope 'sentinelVisible'
    if ($outSentinelVisible -isnot [bool] -or -not [bool]$outSentinelVisible) {
        return 'out-of-scope sentinel B not observed'
    }

    $polling = $assertions[4]
    if ([string](Get-JsonField $polling 'probeInitiator') -cne $script:BrowserEvidenceProbeInitiator) {
        return 'poll probeInitiator is not page (manual GET forbidden)'
    }
    if ([string](Get-JsonField $polling 'eventsPath') -cne $script:BrowserEvidenceEventsPath) {
        return 'poll eventsPath mismatch'
    }
    if (-not (Test-JsonIntegerValue (Get-JsonField $polling 'disconnectedAtMs') 0 9007199254740991)) {
        return 'poll disconnectedAtMs invalid'
    }
    if (-not (Test-JsonIntegerValue (Get-JsonField $polling 'reconcileIntervalMs') 30000 30000)) {
        return 'poll reconcileIntervalMs is not 30000'
    }
    $failuresValue = Get-JsonField $polling 'failures'
    $failures = @($failuresValue)
    if ($failures.Count -ne 2) { return 'poll must record exactly two consecutive SSE failures' }
    $lastFailureMs = -1
    # 第一次失败的 seq 允许等于初流 seq（0 基递增检查从 -1 开始）。
    $previousFailureSeq = -1
    for ($index = 0; $index -lt $failures.Count; $index++) {
        $failure = $failures[$index]
        if (-not (Test-ExactJsonKeySet $failure $script:BrowserEvidenceFailureKeys)) {
            return 'poll failure keys do not match v2 contract'
        }
        if (-not (Test-JsonIntegerValue (Get-JsonField $failure 'index') ($index + 1) ($index + 1))) {
            return 'poll failure index is not consecutive'
        }
        if ([string](Get-JsonField $failure 'kind') -cne 'error') { return 'poll failure kind is not error' }
        $after = Get-JsonField $failure 'afterDisconnectMs'
        if (-not (Test-JsonIntegerValue $after 0 9007199254740991)) { return 'poll failure time invalid' }
        if ([long]$after -le $lastFailureMs) { return 'poll failure times are not strictly increasing' }
        $lastFailureMs = [long]$after
        # 两次失败都必须由页面自己的请求事件背书，但语义不同（产品口径）：
        # * 第 1 次失败 = 断流掐断的是**初始 200 /events 流**本身 → 引用该流的
        #   seq（必为页面日志里唯一 200 /events 请求），时序由代理 state.failures
        #   提供（EventSource onerror 在 api.ts 计数）；
        # * 第 2 次失败 = 断流后第一次重连尝试 → 引用初流之后**第一条非 200**
        #   /events 请求（503/失败）。
        # 两者必须同 Page、页日志存在、序号严格递增。
        $failureSeq = Get-JsonField $failure 'pageEventSeq'
        if (-not (Test-JsonIntegerValue $failureSeq 1 1000000) -or -not $pageIndex.ContainsKey([int]$failureSeq)) {
            return 'poll failure pageEventSeq does not resolve to a page request'
        }
        $failureEntry = $pageIndex[[int]$failureSeq]
        if ($failureEntry.Path.split('?')[0] -ne $script:BrowserEvidenceEventsPath) {
            return 'poll failure pageEventSeq is not an /events request'
        }
        if ($index -eq 0) {
            if ([long]$failureSeq -ne $eventsSeq -or $failureEntry.Status -ne 200) {
                return 'first SSE failure must reference the initial 200 /events stream that was cut'
            }
        } else {
            if ($failureEntry.Status -eq 200) {
                return 'second SSE failure must reference a non-200 /events reconnect'
            }
            if ($failureEntry.Status -ne $script:BrowserEvidenceSecondFailureStatus) {
                return 'second SSE failure must be a 503 /events reconnect'
            }
            if ([long]$failureSeq -le $eventsSeq) {
                return 'second SSE failure pageEventSeq precedes the initial stream'
            }
            $firstNonOkAfterStream = $null
            foreach ($entry in @($pageIndex.Values | Sort-Object -Property Seq)) {
                if ($entry.Path.split('?')[0] -eq $script:BrowserEvidenceEventsPath -and
                    $entry.Status -ne 200 -and [long]$entry.Seq -gt $eventsSeq) {
                    $firstNonOkAfterStream = $entry
                    break
                }
            }
            if ($null -eq $firstNonOkAfterStream -or [long]$firstNonOkAfterStream.Seq -ne [long]$failureSeq) {
                return 'second SSE failure is not the first non-200 /events reconnect after the stream'
            }
        }
        if ([long]$failureSeq -le $previousFailureSeq) {
            return 'poll failure pageEventSeq is not strictly increasing'
        }
        $previousFailureSeq = [long]$failureSeq
    }
    $getsValue = Get-JsonField $polling 'gets'
    $gets = @($getsValue)
    if ($gets.Count -lt 2) { return 'poll must record at least two page GET /sessions' }
    $seenGetIds = @{}
    $getTimes = @()
    $getSeqs = @()
    $lastGetMs = -1
    for ($index = 0; $index -lt $gets.Count; $index++) {
        $get = $gets[$index]
        if (-not (Test-ExactJsonKeySet $get $script:BrowserEvidenceGetKeys)) {
            return 'poll GET keys do not match v2 contract'
        }
        $id = [string](Get-JsonField $get 'id')
        if ([string]::IsNullOrWhiteSpace($id) -or $seenGetIds.ContainsKey($id)) {
            return 'poll GET id missing or duplicated'
        }
        $seenGetIds[$id] = $true
        if ([string](Get-JsonField $get 'path') -cne $script:BrowserEvidenceSessionsPath) {
            return 'poll GET path is not /m/api/v1/sessions'
        }
        if (-not (Test-JsonIntegerValue (Get-JsonField $get 'status') 200 200)) { return 'poll GET status not 200' }
        $returnedA = Get-JsonField $get 'returnedA'
        if ($returnedA -isnot [bool] -or -not [bool]$returnedA) { return 'poll GET did not return A' }
        $after = Get-JsonField $get 'afterDisconnectMs'
        if (-not (Test-JsonIntegerValue $after 0 9007199254740991)) { return 'poll GET time invalid' }
        if ([long]$after -le $lastGetMs) { return 'poll GET times are not strictly increasing' }
        $lastGetMs = [long]$after
        $getTimes += [long]$after
        # GET 必须由页面自己的请求事件背书（而非代理计数）。
        $getSeq = Get-JsonField $get 'pageRequestSeq'
        if (-not (Test-JsonIntegerValue $getSeq 1 1000000) -or -not $pageIndex.ContainsKey([int]$getSeq)) {
            return 'poll GET pageRequestSeq does not resolve to a page request'
        }
        $getEntry = $pageIndex[[int]$getSeq]
        if ($getEntry.Path.split('?')[0] -ne $script:BrowserEvidenceSessionsPath -or $getEntry.Status -ne 200) {
            return 'poll GET pageRequestSeq is not a 200 /sessions request'
        }
        if ([long]$getSeq -le $eventsSeq) { return 'poll GET pageRequestSeq precedes the observed stream' }
        if ([long]$getSeq -le [long](Get-JsonField $failures[1] 'pageEventSeq')) {
            return 'poll GET pageRequestSeq does not follow the second SSE failure'
        }
        if ($getSeqs -contains [long]$getSeq) {
            return 'poll GET pageRequestSeq is duplicated (one response cannot count twice)'
        }
        if ($getSeqs.Count -gt 0 -and [long]$getSeq -le $getSeqs[$getSeqs.Count - 1]) {
            return 'poll GET pageRequestSeq is not strictly increasing'
        }
        $getSeqs += [long]$getSeq
    }
    if ($getTimes[0] -gt 10000) { return 'first auto poll is too late for degrade tick' }
    if ($getTimes[0] -lt $lastFailureMs) { return 'auto poll happened before second SSE failure' }
    if (($getTimes[1] - $getTimes[0]) -ge $script:BrowserEvidenceReconcileIntervalMs) {
        return 'two auto polls do not distinguish the 30s reconcile window'
    }

    # ---- 原 A 卡连续可见：五个检查点共用同一节点实例令牌 ----
    $original = $assertions[5]
    if ([string](Get-JsonField $original 'aCardKey') -cne $aKey) { return 'original card key mismatch' }
    $instanceToken = [string](Get-JsonField $original 'cardInstanceToken')
    if ($instanceToken -cnotmatch $script:BrowserEvidenceCardInstancePattern) {
        return 'original card instance token invalid'
    }
    $checkpointsValue = Get-JsonField $original 'checkpoints'
    $checkpoints = @($checkpointsValue)
    if ($checkpoints.Count -ne $script:BrowserEvidenceCheckpointNames.Count) {
        return 'original card must record exactly five continuity checkpoints'
    }
    for ($index = 0; $index -lt $checkpoints.Count; $index++) {
        $checkpoint = $checkpoints[$index]
        if (-not (Test-ExactJsonKeySet $checkpoint $script:BrowserEvidenceCheckpointKeys)) {
            return 'checkpoint keys do not match v2 contract'
        }
        if ([string](Get-JsonField $checkpoint 'name') -cne $script:BrowserEvidenceCheckpointNames[$index]) {
            return ('checkpoint name/order invalid at index ' + $index)
        }
        foreach ($name in @('visible', 'unique', 'sameCardInstance')) {
            $value = Get-JsonField $checkpoint $name
            if ($value -isnot [bool] -or -not [bool]$value) {
                return ('checkpoint not continuously true: ' + $script:BrowserEvidenceCheckpointNames[$index] + '.' + $name)
            }
        }
    }
    $restMarker = [string](Get-JsonField $original 'restUpdateMarker')
    $restResponseMarker = [string](Get-JsonField $original 'restUpdateResponseMarker')
    if ([string]::IsNullOrWhiteSpace($restMarker) -or
        [string]::IsNullOrWhiteSpace($restResponseMarker) -or $restMarker -cne $restResponseMarker) {
        return 'REST update marker does not match the response body (DOM text not proven from REST)'
    }
    $restSeq = Get-JsonField $original 'restUpdateResponseSeq'
    if (-not (Test-JsonIntegerValue $restSeq 1 1000000) -or -not ($getSeqs -contains [long]$restSeq)) {
        return 'REST update response seq is not one of the page sessions GETs'
    }
    return $null
}

function Resolve-T3RepoRelativePath([string]$Path) {
    # 相对路径按仓库根解析；绝对路径原样规范化。无法解析返回 null。
    if ([string]::IsNullOrWhiteSpace($Path)) { return $null }
    try {
        if ([IO.Path]::IsPathRooted($Path)) { return [IO.Path]::GetFullPath($Path) }
        return [IO.Path]::GetFullPath((Join-Path $script:RepoRoot $Path))
    } catch {
        return $null
    }
}

function Get-T3BrowserHostPath([string]$HostExe) {
    # 测试宿主 exe 必须落在 src-tauri/target/win-uia-test/ 下；这是浏览器 E2E
    # 专用测试宿主，不是候选 exe，也不接受页面自称的 buildId。
    $full = Resolve-T3RepoRelativePath $HostExe
    if ($null -eq $full) { return $null }
    $allowedRoot = Get-NormalizedPath (Join-Path $script:TauriRoot 'target\win-uia-test')
    $fullKey = Get-PathKey $full
    $allowedKey = Get-PathKey $allowedRoot
    if (-not $fullKey.StartsWith($allowedKey + '\', [StringComparison]::OrdinalIgnoreCase)) {
        return $null
    }
    return $full
}

function Test-T3BrowserHostBinding($Result, $Manifest) {
    # 浏览器结果必须绑定实际测试宿主 exe 与本次清单实际伺服资源：hostExe 位于
    # 测试宿主目录且文件存在，testHostSha256 等于该 exe 实际 SHA-256；
    # servedAssetsSha256 等于 servedAssets 的规范摘要；servedAssets 覆盖清单
    # mobile 表的每个资源名且哈希一致，并至少含 mobile.html 与一个
    # assets/mobile-*.js。页面自称的 buildId 不能代替这些绑定。
    $hostPath = Get-T3BrowserHostPath ([string](Get-JsonField $Result 'hostExe'))
    if ($null -eq $hostPath) { return $false }
    if (-not (Test-Path -LiteralPath $hostPath -PathType Leaf)) { return $false }
    try {
        Assert-LocalPath $hostPath
    } catch {
        return $false
    }
    $actualHostHash = Get-SafeFileSha256 $hostPath
    $recordedHostHash = Get-NormalizedHash (Get-JsonField $Result 'testHostSha256')
    if ($null -eq $actualHostHash -or [string]::IsNullOrWhiteSpace($recordedHostHash) -or
        $recordedHostHash -cne $actualHostHash) {
        return $false
    }
    $servedValue = Get-JsonField $Result 'servedAssets'
    if (-not (Test-T3AssetMap $servedValue)) { return $false }
    $servedDigest = Get-NormalizedHash (Get-JsonField $Result 'servedAssetsSha256')
    if ([string]::IsNullOrWhiteSpace($servedDigest) -or
        $servedDigest -cne (Get-T3AssetCanonicalDigest $servedValue)) {
        return $false
    }
    $mobile = Get-JsonField $Manifest 'mobile'
    if (-not (Test-T3AssetMap $mobile)) { return $false }
    $mobileNames = @(Get-T3AssetNames $mobile)
    if ($mobileNames.Count -eq 0) { return $false }
    foreach ($name in $mobileNames) {
        $expected = Get-NormalizedHash (Get-JsonField $mobile $name)
        $actual = Get-NormalizedHash (Get-JsonField $servedValue $name)
        if ([string]::IsNullOrWhiteSpace($expected) -or [string]::IsNullOrWhiteSpace($actual) -or
            $actual -cne $expected) {
            return $false
        }
    }
    $servedNames = @(Get-T3AssetNames $servedValue)
    if (-not ($servedNames -ccontains 'mobile.html')) { return $false }
    $jsEntries = @($servedNames | Where-Object { $_ -match '^assets/mobile-[^/]+\.js$' })
    if ($jsEntries.Count -lt 1) { return $false }
    return $true
}

function Test-T3ReviewHostBinding($Review, $Browser) {
    # 复审必须与浏览器结果声明同一测试宿主（testHostSha256 相同）与同一资源
    # 摘要（servedAssetsSha256 相同），且 servedAssets 与浏览器结果逐项相等
    # （同一资源集合、同一哈希）；不接受超集或子集。
    $reviewHost = Get-NormalizedHash (Get-JsonField $Review 'testHostSha256')
    $browserHost = Get-NormalizedHash (Get-JsonField $Browser 'testHostSha256')
    if ([string]::IsNullOrWhiteSpace($reviewHost) -or [string]::IsNullOrWhiteSpace($browserHost) -or
        $reviewHost -cne $browserHost) {
        return $false
    }
    $reviewServedDigest = Get-NormalizedHash (Get-JsonField $Review 'servedAssetsSha256')
    $browserServedDigest = Get-NormalizedHash (Get-JsonField $Browser 'servedAssetsSha256')
    if ([string]::IsNullOrWhiteSpace($reviewServedDigest) -or
        [string]::IsNullOrWhiteSpace($browserServedDigest) -or
        $reviewServedDigest -cne $browserServedDigest) {
        return $false
    }
    $reviewServed = Get-JsonField $Review 'servedAssets'
    $browserServed = Get-JsonField $Browser 'servedAssets'
    if (-not (Test-T3AssetMap $reviewServed) -or -not (Test-T3AssetMap $browserServed)) { return $false }
    $reviewNames = @(Get-T3AssetNames $reviewServed)
    $browserNames = @(Get-T3AssetNames $browserServed)
    $reviewJoined = (($reviewNames | Sort-Object) -join "`n")
    $browserJoined = (($browserNames | Sort-Object) -join "`n")
    if ($reviewJoined -cne $browserJoined) { return $false }
    foreach ($name in $browserNames) {
        $reviewHash = Get-NormalizedHash (Get-JsonField $reviewServed $name)
        $browserHash = Get-NormalizedHash (Get-JsonField $browserServed $name)
        if ([string]::IsNullOrWhiteSpace($reviewHash) -or $reviewHash -cne $browserHash) {
            return $false
        }
    }
    return $true
}

function Test-T3ReviewBrowserBinding($Review, [string]$BrowserResultSha256) {
    # 复审必须绑定本次实际解析的浏览器报告字节（browserResultSha256），防止
    # 同 buildId 换浏览器报告后复用旧复审。缺字段/非规范/不一致都不算绑定。
    $recorded = Get-NormalizedHash (Get-JsonField $Review 'browserResultSha256')
    $expected = Get-NormalizedHash $BrowserResultSha256
    if ([string]::IsNullOrWhiteSpace($recorded) -or [string]::IsNullOrWhiteSpace($expected)) {
        return $false
    }
    return ($recorded -ceq $expected)
}

function Invoke-T3ToolProcess([string]$Executable, [string[]]$Arguments) {
    # 只运行已通过路径/哈希校验的冻结工具；不打印命令行与输出原文。
    # 测试可替换本函数，但生产路径始终执行真实工具。
    $LASTEXITCODE = 0
    $previous = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $lines = @(& $Executable @Arguments 2>&1 | ForEach-Object { [string]$_ })
        $exitCode = $LASTEXITCODE
    } catch {
        return [pscustomobject]@{
            Started = $false
            ExitCode = -1
            Output = @([string]$_.Exception.Message)
        }
    } finally {
        $ErrorActionPreference = $previous
    }
    if ($null -eq $exitCode) {
        return [pscustomobject]@{ Started = $false; ExitCode = -1; Output = @('工具进程未提供退出码') }
    }
    return [pscustomobject]@{ Started = $true; ExitCode = [int]$exitCode; Output = @($lines) }
}

function ConvertFrom-T3KeyValueLine([string]$Line) {
    $map = @{}
    foreach ($token in @($Line -split '\s+')) {
        $index = $token.IndexOf('=')
        if ($index -gt 0) {
            $map[$token.Substring(0, $index)] = $token.Substring($index + 1)
        }
    }
    return $map
}

function Read-T3ReplayOutput($Lines) {
    $frames = @{}
    $frameOrder = New-Object System.Collections.Generic.List[string]
    $parsed = [ordered]@{
        ReplayParsed = $false
        FrameCount = 0
        MatrixFormal = ''
        MatrixId = ''
        MatrixProvenTargets = @()
        MatrixRejectedTargets = @()
        SameWindowBottom = ''
        Frames = $frames
        FrameOrder = $frameOrder
    }
    foreach ($rawLine in @($Lines)) {
        $line = [string]$rawLine
        if ($line -match '^RAW_REPLAY:\s+(.*)$') {
            $kv = ConvertFrom-T3KeyValueLine $Matches[1]
            $parsed.ReplayParsed = ([string]$kv['parsed'] -ceq 'true')
            if ($kv.ContainsKey('frames')) { $parsed.FrameCount = [int]$kv['frames'] }
        } elseif ($line -match '^RAW_FRAME:\s+(.*)$') {
            $kv = ConvertFrom-T3KeyValueLine $Matches[1]
            $alias = [string]$kv['alias']
            if ([string]::IsNullOrWhiteSpace($alias)) { continue }
            $frames[$alias] = [pscustomobject]@{
                Alias = $alias
                Seq = [int64]$kv['seq']
                Expectation = [string]$kv['expectation']
                Target = [string]$kv['target']
                Proven = ([string]$kv['proven'] -ceq 'true')
                Verdict = [string]$kv['verdict']
                ScrollAtEnd = [string]$kv['scroll_at_end']
                Alignment = ''
                Acceptance = ''
            }
            [void]$frameOrder.Add($alias)
        } elseif ($line -match '^RAW_ALIGNMENT:\s+(.*)$') {
            $kv = ConvertFrom-T3KeyValueLine $Matches[1]
            $alias = [string]$kv['alias']
            if ($frames.ContainsKey($alias)) {
                $frames[$alias].Alignment = [string]$kv['result']
            }
        } elseif ($line -match '^RAW_ACCEPTANCE:\s+(.*)$') {
            $kv = ConvertFrom-T3KeyValueLine $Matches[1]
            $alias = [string]$kv['alias']
            if ($frames.ContainsKey($alias)) {
                $frames[$alias].Acceptance = [string]$kv['verdict']
            }
        } elseif ($line -match '^RAW_MATRIX:\s+(.*)$') {
            $kv = ConvertFrom-T3KeyValueLine $Matches[1]
            $parsed.MatrixFormal = [string]$kv['formal']
            $parsed.MatrixId = [string]$kv['id']
            $proven = [string]$kv['proven_targets']
            $rejected = [string]$kv['rejected_targets']
            $parsed.MatrixProvenTargets = @($proven.Split(',') | Where-Object { $_ -ne '' })
            $parsed.MatrixRejectedTargets = @($rejected.Split(',') | Where-Object { $_ -ne '' })
        } elseif ($line -match '^RAW_STATUS:\s+(.*)$') {
            $kv = ConvertFrom-T3KeyValueLine $Matches[1]
            if ($kv.ContainsKey('same_window_bottom')) {
                $parsed.SameWindowBottom = [string]$kv['same_window_bottom']
            }
        }
    }
    return $parsed
}

function Assert-T3MatrixDeclaration($Bundle) {
    # 与 write-t3-replay-evidence.ps1 同一结构化判据：正式矩阵、A/B 不缩减、
    # 必须离底/缺口拒绝、无 Any 帧、前三帧同窗 A/B/A、第四帧拒绝。
    if ([string](Get-JsonField $Bundle 'schema') -cne $script:RawFrameSchema) {
        Fail 'T3_MATRIX_STRUCTURE_INVALID' '矩阵报告 schema 不是 tuvis.uia.raw-frame'
    }
    if ([int](Get-JsonField $Bundle 'version') -ne $script:RawFrameVersion) {
        Fail 'T3_MATRIX_STRUCTURE_INVALID' '矩阵报告 version 不符'
    }
    # Rust serde 输出 `"Captured"`（PascalCase）；旧样例/文字记录可能是
    # `"captured"`。按大小写不敏感比较，只有明确 captured 才签收。
    $exportStatus = ([string](Get-JsonField $Bundle 'export_status')).Trim().ToLowerInvariant()
    if ($exportStatus -cne 'captured') {
        Fail 'T3_MATRIX_STRUCTURE_INVALID' ("矩阵报告 export_status 必须是 captured（实际 " + [string](Get-JsonField $Bundle 'export_status') + "）")
    }
    $capture = Get-JsonField $Bundle 'capture'
    if ([string](Get-JsonField $capture 'package_family') -cne $script:ExpectedTargetPackageFamily -or
        [string](Get-JsonField $capture 'package_version') -cne $script:ExpectedTargetBuild) {
        Fail 'T3_MATRIX_STRUCTURE_INVALID' '矩阵报告采集包身份与目标版本不符（需完整 Store family）'
    }
    $matrix = Get-JsonField $Bundle 'matrix'
    if ($null -eq $matrix) {
        Fail 'T3_MATRIX_STRUCTURE_INVALID' '矩阵报告缺少正式 matrix 声明（单帧/旧样例不得签收）'
    }
    $matrixId = [string](Get-JsonField $matrix 'matrix_id')
    if ($matrixId -cnotmatch '^[A-Za-z0-9._-]{1,64}$') {
        Fail 'T3_MATRIX_STRUCTURE_INVALID' '矩阵 matrix_id 非法'
    }
    $provenTargetsValue = Get-JsonField $matrix 'required_proven_targets'
    $provenTargets = @($provenTargetsValue)
    if ($provenTargets.Count -ne 2 -or
        -not ($provenTargets -ccontains 'A') -or
        -not ($provenTargets -ccontains 'B')) {
        Fail 'T3_MATRIX_STRUCTURE_INVALID' '矩阵 required_proven_targets 必须恰好包含 A 与 B（不得缩减目标）'
    }
    if ((Get-JsonField $matrix 'require_off_bottom_or_gap_rejection') -ne $true) {
        Fail 'T3_MATRIX_STRUCTURE_INVALID' '矩阵必须显式要求离底/缺口拒绝（不得取消）'
    }
    $rejectedTargetsValue = Get-JsonField $matrix 'required_rejected_targets'
    $rejectedTargets = @($rejectedTargetsValue)
    $framesRawValue = Get-JsonField $Bundle 'frames'
    $framesRaw = @($framesRawValue)
    if ($framesRaw.Count -ne 4) {
        Fail 'T3_MATRIX_STRUCTURE_INVALID' '矩阵必须恰好 4 帧（少于四帧是缩减、多于四帧不允许替位）'
    }
    $frames = New-Object System.Collections.Generic.List[object]
    $seen = @{}
    foreach ($frame in $framesRaw) {
        $alias = [string](Get-JsonField $frame 'alias')
        $seq = [int64](Get-JsonField $frame 'seq')
        $expectation = [string](Get-JsonField $frame 'expectation')
        $target = [string](Get-JsonField $frame 'target_alias')
        if ([string]::IsNullOrWhiteSpace($alias) -or $seen.ContainsKey($alias)) {
            Fail 'T3_MATRIX_STRUCTURE_INVALID' '矩阵帧 alias 缺失或重复'
        }
        $seen[$alias] = $true
        if ($seq -le 0) {
            Fail 'T3_MATRIX_STRUCTURE_INVALID' '矩阵帧 seq 必须大于 0'
        }
        if ($expectation -cne 'Proven' -and $expectation -cne 'Rejected') {
            Fail 'T3_MATRIX_STRUCTURE_INVALID' '矩阵帧只能是 Proven/Rejected（Any 不得签收）'
        }
        if ([string]::IsNullOrWhiteSpace($target) -or $target -cnotmatch '^[A-Za-z0-9._-]{1,64}$') {
            Fail 'T3_MATRIX_STRUCTURE_INVALID' '矩阵帧 target_alias 非法'
        }
        $frames.Add([pscustomobject]@{
            Alias = $alias
            Seq = $seq
            Expectation = $expectation
            Target = $target
        })
    }
    $ordered = @($frames | Sort-Object -Property Seq)
    for ($i = 1; $i -lt $ordered.Count; $i++) {
        if ($ordered[$i].Seq -le $ordered[$i - 1].Seq) {
            Fail 'T3_MATRIX_STRUCTURE_INVALID' '矩阵帧 seq 必须严格递增'
        }
    }
    if ($ordered.Count -ne 4 -or
        $ordered[0].Expectation -cne 'Proven' -or $ordered[0].Target -cne 'A' -or
        $ordered[1].Expectation -cne 'Proven' -or $ordered[1].Target -cne 'B' -or
        $ordered[2].Expectation -cne 'Proven' -or $ordered[2].Target -cne 'A') {
        Fail 'T3_MATRIX_STRUCTURE_INVALID' '矩阵前三帧必须是同窗 A/B/A 正目标'
    }
    if ($ordered[3].Expectation -cne 'Rejected') {
        Fail 'T3_MATRIX_STRUCTURE_INVALID' '矩阵第四帧必须是离底/缺口拒绝帧'
    }
    $rejectedFrames = @($ordered | Where-Object { $_.Expectation -ceq 'Rejected' })
    if ($rejectedFrames.Count -ne 1) {
        Fail 'T3_MATRIX_STRUCTURE_INVALID' '矩阵必须恰好一个拒绝帧（第四帧），不允许第五帧替位'
    }
    $history = Get-JsonField $Bundle 'history'
    $recordsValue = Get-JsonField $history 'records'
    $records = @($recordsValue)
    foreach ($alias in $script:ExpectedProvenTargets) {
        $record = @($records | Where-Object { [string](Get-JsonField $_ 'alias') -ceq $alias })
        if ($record.Count -ne 1) {
            Fail 'T3_MATRIX_STRUCTURE_INVALID' ("矩阵历史缺少目标 " + $alias)
        }
        $generation = Get-JsonField $record[0] 'generation'
        $recordCount = Get-JsonField $generation 'record_count'
        $prefix = [string](Get-JsonField $generation 'prefix_digest')
        if ($null -eq $recordCount -or [int64]$recordCount -le 0 -or
            $prefix -cnotmatch '^[0-9a-f]{12}$') {
            Fail 'T3_MATRIX_STRUCTURE_INVALID' ("矩阵历史目标 " + $alias + " 缺代际摘要")
        }
    }
    return [pscustomobject]@{
        MatrixId = $matrixId
        ProvenTargets = @($provenTargets)
        RejectedTargets = @($rejectedTargets)
        Frames = @($ordered)
        HistoryRecords = @($records)
    }
}

function Get-T3FirstFrameForTarget($Declaration, [string]$Target) {
    $match = @($Declaration.Frames | Where-Object {
        $_.Expectation -ceq 'Proven' -and $_.Target -ceq $Target
    } | Select-Object -First 1)
    if ($match.Count -ne 1) {
        Fail 'T3_MATRIX_STRUCTURE_INVALID' ("矩阵缺少目标 " + $Target + " 的正帧")
    }
    return $match[0]
}

function Assert-T3MatrixReplayResult($Declaration, $Parsed) {
    if (-not $Parsed.ReplayParsed) {
        Fail 'T3_MATRIX_RESULT_INVALID' '矩阵回放未解析成功'
    }
    if ($Parsed.FrameCount -ne 4 -or @($Parsed.FrameOrder).Count -ne 4) {
        Fail 'T3_MATRIX_RESULT_INVALID' '矩阵回放必须恰好 4 帧'
    }
    if ($Parsed.MatrixFormal -cne 'true') {
        Fail 'T3_MATRIX_RESULT_INVALID' '矩阵回放不是 formal 矩阵（单帧不得签收）'
    }
    if ($Parsed.SameWindowBottom -cne 'proven') {
        Fail 'T3_MATRIX_RESULT_INVALID' '矩阵回放未证明同窗底部（A/B 必须同窗）'
    }
    $provenSet = @($Parsed.MatrixProvenTargets | Sort-Object)
    $declaredSet = @($Declaration.ProvenTargets | Sort-Object)
    if (($provenSet -join ',') -cne ($declaredSet -join ',')) {
        Fail 'T3_MATRIX_RESULT_INVALID' '回放矩阵的 proven targets 与声明不一致'
    }
    foreach ($frame in $Declaration.Frames) {
        if (-not $Parsed.Frames.ContainsKey($frame.Alias)) {
            Fail 'T3_MATRIX_RESULT_INVALID' ("回放输出缺少帧 " + $frame.Alias)
        }
        $actual = $Parsed.Frames[$frame.Alias]
        if ($actual.Expectation -cne $frame.Expectation -or $actual.Target -cne $frame.Target) {
            Fail 'T3_MATRIX_RESULT_INVALID' ("帧 " + $frame.Alias + " 的期望/目标与矩阵声明不符")
        }
        if ($frame.Expectation -ceq 'Proven') {
            if (-not $actual.Proven -or
                $actual.Alignment -cne 'raw_alignment_matched' -or
                $actual.Acceptance -cne 'proven' -or
                $actual.ScrollAtEnd -cne 'Some(true)') {
                Fail 'T3_MATRIX_RESULT_INVALID' ("正目标帧未 matched/proven: " + $frame.Alias)
            }
        } else {
            if ($actual.Acceptance -cne 'rejected') {
                Fail 'T3_MATRIX_RESULT_INVALID' ("拒绝帧未被拒绝: " + $frame.Alias)
            }
            # 真实工具的离底/缺口帧输出 alignment=unavailable，拒绝原因在
            # 内容 verdict（content_not_tail / content_mid_gap）；对齐码或内容
            # 缺口码任一在固定集合即可，其他拒绝（生成、竞争、歧义）仍不放行。
            $contentGapVerdict = ($script:ContentGapCodes -contains $actual.Verdict)
            if ($script:AllowedRejectionCodes -notcontains $actual.Alignment -and -not $contentGapVerdict) {
                Fail 'T3_MATRIX_RESULT_INVALID' ("拒绝码不在固定集合: " + $actual.Alignment + "/" + $actual.Verdict)
            }
        }
    }
    $ordered = @($Declaration.Frames | Sort-Object -Property Seq)
    $firstThree = @($ordered[0], $ordered[1], $ordered[2])
    $expectedTargets = @('A', 'B', 'A')
    for ($i = 0; $i -lt 3; $i++) {
        $actual = $Parsed.Frames[$firstThree[$i].Alias]
        if ($actual.Target -cne $expectedTargets[$i] -or
            -not $actual.Proven -or
            $actual.Alignment -cne 'raw_alignment_matched' -or
            $actual.Acceptance -cne 'proven') {
            Fail 'T3_MATRIX_RESULT_INVALID' '同窗 A/B/A 正目标未全部 matched'
        }
    }
    $offBottom = $null
    foreach ($frame in @($ordered | Select-Object -Skip 3)) {
        if ($frame.Expectation -cne 'Rejected') { continue }
        $actual = $Parsed.Frames[$frame.Alias]
        if ($actual.Acceptance -cne 'rejected') { continue }
        if ($script:AllowedRejectionCodes -notcontains $actual.Alignment -and
            $script:ContentGapCodes -notcontains $actual.Verdict) { continue }
        $explicitOffBottom = ($actual.ScrollAtEnd -ceq 'Some(false)')
        $contentGap = ($script:ContentGapCodes -contains $actual.Verdict) -or
            ($script:ContentGapCodes -contains $actual.Alignment)
        if ($explicitOffBottom -or $contentGap) {
            $offBottom = $actual
            break
        }
    }
    if ($null -eq $offBottom) {
        Fail 'T3_MATRIX_RESULT_INVALID' '第四帧没有明确离底/缺口拒绝'
    }
    foreach ($target in $Declaration.RejectedTargets) {
        $found = @($Declaration.Frames | Where-Object {
            $_.Expectation -ceq 'Rejected' -and $_.Target -ceq $target -and
            $Parsed.Frames.ContainsKey($_.Alias) -and
            $Parsed.Frames[$_.Alias].Acceptance -ceq 'rejected'
        })
        if ($found.Count -lt 1) {
            Fail 'T3_MATRIX_RESULT_INVALID' ("矩阵声明的拒绝目标未出现: " + $target)
        }
    }
    $summaryFrames = @()
    foreach ($frame in $ordered) {
        $actual = $Parsed.Frames[$frame.Alias]
        $summaryFrames += ,([ordered]@{
            alias = $frame.Alias
            seq = [int64]$frame.Seq
            expectation = $frame.Expectation
            target = $frame.Target
            proven = [bool]$actual.Proven
            alignment = $actual.Alignment
            acceptance = $actual.Acceptance
            scrollAtEnd = $actual.ScrollAtEnd
        })
    }
    return [pscustomobject]@{
        Frames = @($summaryFrames)
        SameWindowBottom = $Parsed.SameWindowBottom
        MatrixId = $Parsed.MatrixId
        ProvenTargets = @($Parsed.MatrixProvenTargets)
        RejectedTargets = @($Parsed.MatrixRejectedTargets)
        OffBottomFrame = $offBottom.Alias
        OffBottomAlignment = $offBottom.Alignment
        OffBottomScrollAtEnd = $offBottom.ScrollAtEnd
    }
}

function Read-T3VerifyMatrixReport($Lines) {
    # 冻结工具只输出一行结构化 JSON；这里只接受这一稳定前缀，不接受口头结论。
    foreach ($rawLine in @($Lines)) {
        $line = [string]$rawLine
        if ($line -match '^VERIFY_MATRIX_RESULT_JSON:\s+(\{.*\})\s*$') {
            try {
                $report = $Matches[1] | ConvertFrom-Json
            } catch {
                return $null
            }
            if ($null -eq $report -or $report -is [array]) { return $null }
            return $report
        }
    }
    return $null
}

function Assert-T3VerifyMatrixReport($Report, $Declaration, [int]$ExitCode) {
    # 同一份未改写文件上的正式矩阵校验结果：A/B 正目标 matched、同帧反目标
    # 拒绝、第四帧离底/缺口拒绝、同窗、夹读稳定。判据与生成器完全一致。
    if ([string](Get-JsonField $Report 'schema') -cne 'tuvis.uia.matrix-verify.v1') {
        Fail 'T3_MATRIX_VERIFY_FAILED' '同文件矩阵校验报告 schema 不符'
    }
    if ((Get-JsonField $Report 'formal') -ne $true) {
        Fail 'T3_MATRIX_VERIFY_FAILED' '同文件矩阵校验未声明正式矩阵'
    }
    if ([int](Get-JsonField $Report 'frameCount') -ne 4) {
        Fail 'T3_MATRIX_VERIFY_FAILED' '同文件矩阵校验必须恰好 4 帧'
    }
    if ([string](Get-JsonField $Report 'sameWindow') -cne 'proven') {
        Fail 'T3_MATRIX_RESULT_INVALID' '同文件矩阵校验未证明同窗底部'
    }
    if ([string](Get-JsonField $Report 'bracket') -cne 'stable') {
        Fail 'T3_MATRIX_BRACKET_UNVERIFIED' '同文件矩阵校验未证明夹读稳定（缺夹读或 pre/post 不稳）'
    }
    $positiveValue = Get-JsonField $Report 'positiveTargets'
    $positive = @($positiveValue)
    if (-not ($positive -ccontains 'A') -or -not ($positive -ccontains 'B')) {
        Fail 'T3_MATRIX_RESULT_INVALID' '同文件矩阵校验未给出 A/B 正目标 matched'
    }
    $reportFramesValue = Get-JsonField $Report 'frames'
    if ($null -eq $reportFramesValue) {
        Fail 'T3_MATRIX_VERIFY_FAILED' '同文件矩阵校验缺少 frames'
    }
    $reportFrames = @($reportFramesValue)
    foreach ($frame in $Declaration.Frames) {
        $match = @($reportFrames | Where-Object { [string](Get-JsonField $_ 'alias') -ceq $frame.Alias })
        if ($match.Count -ne 1) {
            Fail 'T3_MATRIX_VERIFY_FAILED' ("同文件矩阵校验缺少帧 " + $frame.Alias)
        }
        $entry = $match[0]
        if ([string](Get-JsonField $entry 'expectation') -cne $frame.Expectation -or
            [string](Get-JsonField $entry 'target') -cne $frame.Target) {
            Fail 'T3_MATRIX_VERIFY_FAILED' ("帧 " + $frame.Alias + " 的期望/目标与矩阵声明不符")
        }
        $sides = Get-JsonField $entry 'bracketSides'
        if ($null -eq $sides -or
            (Get-JsonField $sides 'targetStable') -ne $true -or
            (Get-JsonField $sides 'sideStable') -ne $true) {
            Fail 'T3_MATRIX_BRACKET_UNVERIFIED' ("帧 " + $frame.Alias + " 缺目标/旁路双侧稳定夹读")
        }
        if ($frame.Expectation -ceq 'Proven') {
            if ((Get-JsonField $entry 'proven') -ne $true -or
                [string](Get-JsonField $entry 'alignment') -cne 'raw_alignment_matched' -or
                [string](Get-JsonField $entry 'acceptance') -cne 'proven' -or
                [string](Get-JsonField $entry 'scrollAtEnd') -cne 'Some(true)') {
                Fail 'T3_MATRIX_RESULT_INVALID' ("正目标帧未 matched/proven: " + $frame.Alias)
            }
        } elseif ($frame.Expectation -ceq 'Rejected') {
            if ([string](Get-JsonField $entry 'acceptance') -cne 'rejected') {
                Fail 'T3_MATRIX_RESULT_INVALID' ("拒绝帧未被拒绝: " + $frame.Alias)
            }
            # 离底/缺口帧真实输出 alignment=unavailable + contentVerdict 缺口码；
            # 两者任一在固定集合即可，其他拒绝原因仍不放行。
            $contentGapVerdict = ($script:ContentGapCodes -contains [string](Get-JsonField $entry 'contentVerdict'))
            if ($script:AllowedRejectionCodes -notcontains [string](Get-JsonField $entry 'alignment') -and -not $contentGapVerdict) {
                Fail 'T3_MATRIX_RESULT_INVALID' ("拒绝码不在固定集合: " + [string](Get-JsonField $entry 'alignment') + "/" + [string](Get-JsonField $entry 'contentVerdict'))
            }
        }
    }
    $offBottom = Get-JsonField $Report 'offBottom'
    if ($null -eq $offBottom) {
        Fail 'T3_MATRIX_RESULT_INVALID' '同文件矩阵校验缺少第四帧离底/缺口拒绝'
    }
    $offAlias = [string](Get-JsonField $offBottom 'frame')
    $offFrames = @($Declaration.Frames | Where-Object { $_.Alias -ceq $offAlias -and $_.Expectation -ceq 'Rejected' })
    if ($offFrames.Count -ne 1) {
        Fail 'T3_MATRIX_RESULT_INVALID' '离底/缺口帧不是矩阵声明的拒绝帧'
    }
    $offEntry = @($reportFrames | Where-Object { [string](Get-JsonField $_ 'alias') -ceq $offAlias })
    if ($offEntry.Count -ne 1 -or [string](Get-JsonField $offEntry[0] 'acceptance') -cne 'rejected') {
        Fail 'T3_MATRIX_RESULT_INVALID' '离底/缺口帧未被拒绝'
    }
    $explicitOffBottom = ([string](Get-JsonField $offBottom 'scrollAtEnd') -ceq 'Some(false)')
    $contentGap = ((Get-JsonField $offBottom 'contentGap') -eq $true)
    $offAlignmentAllowed = ($script:AllowedRejectionCodes -contains [string](Get-JsonField $offBottom 'alignment'))
    if (-not $explicitOffBottom -and -not $contentGap) {
        Fail 'T3_MATRIX_RESULT_INVALID' '第四帧没有明确离底/缺口拒绝'
    }
    foreach ($target in $Declaration.RejectedTargets) {
        $found = @($reportFrames | Where-Object {
            [string](Get-JsonField $_ 'expectation') -ceq 'Rejected' -and
            [string](Get-JsonField $_ 'target') -ceq $target -and
            [string](Get-JsonField $_ 'acceptance') -ceq 'rejected'
        })
        if ($found.Count -lt 1) {
            Fail 'T3_MATRIX_RESULT_INVALID' ("矩阵声明的拒绝目标未出现: " + $target)
        }
    }
    $antiValue = Get-JsonField $Report 'antiTargets'
    if ($null -eq $antiValue) {
        Fail 'T3_ANTI_TARGET_FAILED' '同文件矩阵校验缺少反目标结果'
    }
    $antiReports = @($antiValue)
    if ($antiReports.Count -ne 2) {
        Fail 'T3_ANTI_TARGET_FAILED' '同文件反目标结果必须恰好覆盖 A/B'
    }
    $antiChecks = @()
    foreach ($target in $script:ExpectedProvenTargets) {
        $antiTarget = if ($target -ceq 'A') { 'B' } else { 'A' }
        $match = @($antiReports | Where-Object {
            [string](Get-JsonField $_ 'frameTarget') -ceq $target -and
            [string](Get-JsonField $_ 'antiTarget') -ceq $antiTarget
        })
        if ($match.Count -ne 1) {
            Fail 'T3_ANTI_TARGET_FAILED' ("同文件反目标结果缺失: " + $target)
        }
        $entry = $match[0]
        if ((Get-JsonField $entry 'proven') -ne $true -or
            [string](Get-JsonField $entry 'alignment') -cne 'raw_alignment_not_tail' -or
            [string](Get-JsonField $entry 'acceptance') -cne 'rejected' -or
            [string](Get-JsonField $entry 'scrollAtEnd') -cne 'Some(true)') {
            Fail 'T3_ANTI_TARGET_FAILED' '同帧反目标未被结构性拒绝（要求 content proven + not_tail）'
        }
        $antiChecks += ,([ordered]@{
            frameAlias = [string](Get-JsonField $entry 'frame')
            frameTarget = $target
            antiTarget = $antiTarget
            expectation = 'Rejected'
            proven = $true
            alignment = 'raw_alignment_not_tail'
            acceptance = 'rejected'
            scrollAtEnd = 'Some(true)'
        })
    }
    if ($ExitCode -ne 0) {
        Fail 'T3_MATRIX_VERIFY_FAILED' ("同文件矩阵校验退出码 " + $ExitCode)
    }
    return [pscustomobject]@{
        AntiChecks = @($antiChecks)
        Report = $Report
    }
}

function Invoke-T3VerifyMatrix([string]$ToolPath, [string]$MatrixPath, [string]$ProfilePath, $Declaration) {
    # 对**同一份未改写输入**运行冻结工具的只读正式矩阵校验。脚本只解析工具
    # 现算的结构化结果，不生成单帧副本、不改 target_alias、不清空夹读。
    $arguments = @('--verify-matrix', $MatrixPath)
    if (-not [string]::IsNullOrWhiteSpace($ProfilePath)) {
        $arguments += @('--profile', $ProfilePath)
    }
    $arguments += @('--expect-package', ($script:ExpectedTargetPackageFamily + ':' + $script:ExpectedTargetBuild))
    $run = Invoke-T3ToolProcess $ToolPath $arguments
    if (-not $run.Started) {
        Fail 'T3_MATRIX_VERIFY_FAILED' '同文件矩阵校验进程未启动'
    }
    $report = Read-T3VerifyMatrixReport $run.Output
    if ($null -eq $report) {
        Fail 'T3_MATRIX_VERIFY_FAILED' ("同文件矩阵校验无结构化结果（退出码 " + $run.ExitCode + "）")
    }
    $verified = Assert-T3VerifyMatrixReport $report $Declaration ([int]$run.ExitCode)
    return [pscustomobject]@{
        AntiChecks = @($verified.AntiChecks)
        Output = @($run.Output)
    }
}

function Get-T3MatrixAuditRecord {
    param(
        [Parameter(Mandatory)][string]$ToolPath,
        [Parameter(Mandatory)][string]$ToolSha256,
        [Parameter(Mandatory)][string]$MatrixPath,
        [string]$ProfilePath,
        [Parameter(Mandatory)][string]$BuildId,
        [Parameter(Mandatory)][string]$SourceAggregate,
        [Parameter(Mandatory)][string]$ManifestHash
    )
    $bundle = Get-Content -LiteralPath $MatrixPath -Raw -Encoding UTF8 -ErrorAction Stop | ConvertFrom-Json
    if ($null -eq $bundle -or $bundle -is [array]) {
        Fail 'T3_MATRIX_STRUCTURE_INVALID' '矩阵报告顶层必须是对象'
    }
    $declaration = Assert-T3MatrixDeclaration $bundle
    $arguments = @('--replay-raw', $MatrixPath, '--accept')
    if (-not [string]::IsNullOrWhiteSpace($ProfilePath)) {
        $arguments += @('--profile', $ProfilePath)
    }
    $arguments += @('--expect-package', ($script:ExpectedTargetPackageFamily + ':' + $script:ExpectedTargetBuild))
    $run = Invoke-T3ToolProcess $ToolPath $arguments
    if (-not $run.Started -or $run.ExitCode -ne 0) {
        Fail 'T3_MATRIX_REPLAY_FAILED' ("矩阵回放退出码 " + $run.ExitCode)
    }
    $parsed = Read-T3ReplayOutput $run.Output
    $plan = Assert-T3MatrixReplayResult $declaration $parsed
    # 反目标/同窗/夹读：对同一份未改写矩阵文件运行正式校验（不再复制单帧改写，
    # 避免丢夹读与严格 profile 的 sample_digest 失配）。
    $verify = Invoke-T3VerifyMatrix $ToolPath $MatrixPath $ProfilePath $declaration
    $antiChecks = @($verify.AntiChecks)
    $antiOutputs = @('=== verify-matrix ===') + @($verify.Output)
    $matrixHash = Get-SafeFileSha256 $MatrixPath
    $audit = [ordered]@{
        schema = $script:MatrixAuditSchema
        targetBuild = $script:ExpectedTargetBuild
        targetPackage = $script:ExpectedTargetPackageFamily
        buildId = $BuildId
        sourceAggregate = $SourceAggregate
        manifestSha256 = $ManifestHash
        toolSha256 = $ToolSha256
        matrixReportSha256 = $matrixHash
        matrixId = $declaration.MatrixId
        requiredProvenTargets = @($script:ExpectedProvenTargets)
        requiredRejectedTargets = @($declaration.RejectedTargets)
        requireOffBottomOrGap = $true
        frameCount = @($declaration.Frames).Count
        frames = @($plan.Frames)
        sameWindowBottom = 'proven'
        offBottomFrame = $plan.OffBottomFrame
        antiTargetMode = 'verify-matrix-same-file'
        antiTargetChecks = @($antiChecks)
    }
    return [pscustomobject]@{
        Audit = $audit
        MainOutput = @($run.Output)
        AntiOutput = @($antiOutputs)
    }
}

function Assert-FourFrameReport($Report) {
    if ([string](Get-JsonField $Report 'reportSchema') -cne $script:FourFrameReportSchema) {
        Fail 'T3_FOUR_FRAME_REPORT_INVALID' '四帧离线报告 reportSchema 不符'
    }
    if (([string](Get-JsonField $Report 'inputSha256')).Trim().ToLowerInvariant() -cne $script:FourFrameSha256) {
        Fail 'T3_FOUR_FRAME_REPORT_MISMATCH' '四帧离线报告 inputSha256 与本轮固定常量不符'
    }
    if ((Get-JsonField $Report 'structuralRegressionPassed') -ne $true) {
        Fail 'T3_FOUR_FRAME_REPORT_NOT_PASSED' '四帧离线报告 structuralRegressionPassed 不是 true'
    }
    $t6Ready = Get-JsonField $Report 't6Ready'
    if ($t6Ready -isnot [bool]) {
        Fail 'T3_FOUR_FRAME_REPORT_INVALID' '四帧离线报告缺少布尔 t6Ready'
    }
    $source = Get-JsonField $Report 'source'
    if ([string](Get-JsonField $source 'officialPackage') -cne $script:ExpectedTargetPackage) {
        Fail 'T3_FOUR_FRAME_REPORT_TARGET_MISMATCH' '四帧报告包名与目标包不符'
    }
    if ([string](Get-JsonField $source 'version') -cne $script:ExpectedTargetBuild) {
        Fail 'T3_FOUR_FRAME_REPORT_TARGET_MISMATCH' '四帧报告版本与目标版本不符'
    }
    $roleStatus = ([string](Get-JsonField (Get-JsonField $Report 'roleBasis') 'status')).Trim().ToLowerInvariant()
    $historyStatus = ([string](Get-JsonField (Get-JsonField $Report 'formalHistory') 'status')).Trim().ToLowerInvariant()
    foreach ($status in @($roleStatus, $historyStatus)) {
        if ($status -cne 'proven' -and $status -cne 'unproven') {
            Fail 'T3_FOUR_FRAME_REPORT_INVALID' '四帧报告 roleBasis/formalHistory 状态必须是 proven/unproven'
        }
    }
    if ($t6Ready -eq $true -and ($roleStatus -cne 'proven' -or $historyStatus -cne 'proven')) {
        Fail 'T3_FOUR_FRAME_REPORT_CLAIMS_T6' '角色/历史未证时四帧报告不得声称 t6Ready=true'
    }
    return [pscustomobject]@{
        RoleStatus = $roleStatus
        HistoryStatus = $historyStatus
        T6Ready = [bool]$t6Ready
    }
}

function Get-T3AnalysisRecord([string]$ToolPath, [string]$FourFramePath) {
    $temp = Join-Path ([IO.Path]::GetTempPath()) ('tuvis-t3-analyze-' + [Guid]::NewGuid().ToString('N') + '.json')
    try {
        $run = Invoke-T3ToolProcess $ToolPath @('--analyze-ab-structure', $FourFramePath, '--report', $temp)
        if (-not $run.Started -or $run.ExitCode -ne 0) {
            Fail 'T3_ANALYZE_FAILED' ("离线结构回放退出码 " + $run.ExitCode)
        }
        if (-not (Test-Path -LiteralPath $temp -PathType Leaf)) {
            Fail 'T3_ANALYZE_REPORT_MISSING' '离线结构回放未生成报告'
        }
        $raw = Get-Content -LiteralPath $temp -Raw -Encoding UTF8 -ErrorAction Stop
        $report = $raw | ConvertFrom-Json
        if ($null -eq $report -or $report -is [array]) {
            Fail 'T3_ANALYZE_REPORT_INVALID' '离线结构回放报告顶层必须是对象'
        }
        $status = Assert-FourFrameReport $report
        return [pscustomobject]@{ Status = $status; ReportText = $raw }
    } finally {
        if (Test-Path -LiteralPath $temp) {
            Remove-Item -LiteralPath $temp -Force -ErrorAction SilentlyContinue
        }
    }
}

function Read-T3SameSourceReport($Lines) {
    # 冻结工具只输出一行结构化 JSON；这里只接受这一稳定前缀。
    foreach ($rawLine in @($Lines)) {
        $line = [string]$rawLine
        if ($line -match '^SAME_SOURCE_RESULT_JSON:\s+(\{.*\})\s*$') {
            try {
                $report = $Matches[1] | ConvertFrom-Json
            } catch {
                return $null
            }
            if ($null -eq $report -or $report -is [array]) { return $null }
            return $report
        }
    }
    return $null
}

function Assert-T3SameSourceReport($Report, [int]$ExitCode) {
    # 同源证据报告判据：schema/proven/t6Ready/四帧 A/B/A/Rejected/同窗/包身份。
    if ([string](Get-JsonField $Report 'schema') -cne $script:SameSourceSchema) {
        Fail 'T3_SAME_SOURCE_REPORT_INVALID' '同源证据报告 schema 不符'
    }
    $roleStatus = ([string](Get-JsonField (Get-JsonField $Report 'roleBasis') 'status')).Trim().ToLowerInvariant()
    $historyStatus = ([string](Get-JsonField (Get-JsonField $Report 'formalHistory') 'status')).Trim().ToLowerInvariant()
    if ($roleStatus -cne 'proven') {
        $roleReasonsValue = Get-JsonField (Get-JsonField $Report 'roleBasis') 'reasons'
        $roleReasons = @($roleReasonsValue) -join ','
        Fail 'T3_SAME_SOURCE_ROLE_UNPROVEN' ('同源证据 roleBasis 不是 proven: ' + $roleReasons)
    }
    if ($historyStatus -cne 'proven') {
        $historyReasonsValue = Get-JsonField (Get-JsonField $Report 'formalHistory') 'reasons'
        $historyReasons = @($historyReasonsValue) -join ','
        Fail 'T3_SAME_SOURCE_HISTORY_UNPROVEN' ('同源证据 formalHistory 不是 proven: ' + $historyReasons)
    }
    if ((Get-JsonField $Report 't6Ready') -ne $true) {
        Fail 'T3_SAME_SOURCE_NOT_T6_READY' '同源证据 t6Ready 不是 true'
    }
    if ([int](Get-JsonField $Report 'frameCount') -ne 4) {
        Fail 'T3_SAME_SOURCE_REPORT_INVALID' '同源证据必须恰好 4 帧'
    }
    if ([string](Get-JsonField $Report 'targetBuild') -cne $script:ExpectedTargetBuild) {
        Fail 'T3_SAME_SOURCE_REPORT_INVALID' '同源证据目标版本不符'
    }
    if ([string](Get-JsonField $Report 'targetPackage') -cne $script:ExpectedTargetPackageFamily) {
        Fail 'T3_SAME_SOURCE_REPORT_INVALID' '同源证据目标包族不符（需完整 Store family）'
    }
    if ([string](Get-JsonField $Report 'sameWindow') -cne 'proven') {
        Fail 'T3_SAME_SOURCE_REPORT_INVALID' '同源证据未证明四帧同窗'
    }
    $framesValue = Get-JsonField $Report 'frames'
    $frames = @($framesValue)
    if ($frames.Count -ne 4) {
        Fail 'T3_SAME_SOURCE_REPORT_INVALID' '同源证据 frames 必须恰好 4 条'
    }
    $expectedTargets = @('A', 'B', 'A')
    for ($i = 0; $i -lt 3; $i++) {
        $frame = $frames[$i]
        if ([string](Get-JsonField $frame 'target') -cne $expectedTargets[$i] -or
            [string](Get-JsonField $frame 'roleSource') -cne 'structural_control' -or
            [string](Get-JsonField $frame 'alignment') -cne 'raw_alignment_matched') {
            Fail 'T3_SAME_SOURCE_REPORT_INVALID' ('同源证据第 ' + ($i + 1) + ' 帧不是 A/B/A matched 正目标')
        }
    }
    $fourth = $frames[3]
    # 第四帧是离底控制帧：不要求角色来源/角色序列，只要求未被 matched 且
    # 明确离底（scrollAtEnd=Some(false)）或内容缺口。
    $fourthScrollAtEnd = [string](Get-JsonField $fourth 'scrollAtEnd')
    $fourthContentGap = $script:ContentGapCodes -contains [string](Get-JsonField $fourth 'contentVerdict')
    if ([string](Get-JsonField $fourth 'alignment') -ceq 'raw_alignment_matched' -or
        ($fourthScrollAtEnd -cne 'Some(false)' -and -not $fourthContentGap)) {
        Fail 'T3_SAME_SOURCE_REPORT_INVALID' '同源证据第四帧未被证明为离底/内容缺口拒绝'
    }
    if ($ExitCode -ne 0) {
        Fail 'T3_SAME_SOURCE_VERIFY_FAILED' ("同源证据校验退出码 " + $ExitCode)
    }
    return [pscustomobject]@{
        RoleStatus = 'proven'
        HistoryStatus = 'proven'
        T6Ready = $true
    }
}

function Get-T3SameSourceRecord([string]$ToolPath, [string]$EvidencePath, [string]$ProfilePath) {
    # 门禁必须用同一冻结工具现跑，不信任证据里的布尔值或旧报告。
    $temp = Join-Path ([IO.Path]::GetTempPath()) ('tuvis-t3-same-source-' + [Guid]::NewGuid().ToString('N') + '.json')
    try {
        $arguments = @(
            '--verify-same-source', $EvidencePath,
            '--profile', $ProfilePath,
            '--expect-package', ($script:ExpectedTargetPackageFamily + ':' + $script:ExpectedTargetBuild),
            '--report', $temp
        )
        $run = Invoke-T3ToolProcess $ToolPath $arguments
        if (-not $run.Started) {
            Fail 'T3_SAME_SOURCE_VERIFY_FAILED' '同源证据校验进程未启动'
        }
        $report = Read-T3SameSourceReport $run.Output
        if ($null -eq $report -and (Test-Path -LiteralPath $temp -PathType Leaf)) {
            try {
                $report = Get-Content -LiteralPath $temp -Raw -Encoding UTF8 -ErrorAction Stop | ConvertFrom-Json
            } catch {
                $report = $null
            }
        }
        if ($null -eq $report -or $report -is [array]) {
            Fail 'T3_SAME_SOURCE_REPORT_INVALID' ("同源证据校验无结构化报告（退出码 " + $run.ExitCode + "）")
        }
        $status = Assert-T3SameSourceReport $report ([int]$run.ExitCode)
        return [pscustomobject]@{
            Status = $status
            Report = $report
        }
    } finally {
        if (Test-Path -LiteralPath $temp) {
            Remove-Item -LiteralPath $temp -Force -ErrorAction SilentlyContinue
        }
    }
}

function Get-T3GateReason([string]$Code, [string]$Default) {
    switch ($Code) {
        'T3_TOOL_UNBOUND' { return 't3_tool_unbound' }
        'T3_TOOL_PATH_MISMATCH' { return 't3_tool_path_mismatch' }
        'T3_TOOL_MISSING' { return 't3_tool_missing' }
        'T3_TOOL_HASH_MISMATCH' { return 't3_tool_hash_mismatch' }
        'T3_MATRIX_STRUCTURE_INVALID' { return 't3_matrix_structure_mismatch' }
        'T3_MATRIX_RESULT_INVALID' { return 't3_matrix_structure_mismatch' }
        'T3_MATRIX_REPLAY_FAILED' { return 't3_matrix_replay_failed' }
        'T3_MATRIX_VERIFY_FAILED' { return 't3_matrix_verify_failed' }
        'T3_MATRIX_BRACKET_UNVERIFIED' { return 't3_matrix_bracket_unverified' }
        'T3_ANTI_TARGET_FAILED' { return 't3_matrix_anti_target_mismatch' }
        'T3_ANALYZE_FAILED' { return 't3_analysis_tool_failed' }
        'T3_ANALYZE_REPORT_MISSING' { return 't3_analysis_report_mismatch' }
        'T3_ANALYZE_REPORT_INVALID' { return 't3_analysis_report_mismatch' }
        'T3_FOUR_FRAME_REPORT_INVALID' { return 't3_analysis_report_mismatch' }
        'T3_FOUR_FRAME_REPORT_MISMATCH' { return 't3_analysis_report_mismatch' }
        'T3_FOUR_FRAME_REPORT_NOT_PASSED' { return 't3_analysis_report_mismatch' }
        'T3_FOUR_FRAME_REPORT_TARGET_MISMATCH' { return 't3_analysis_report_mismatch' }
        'T3_FOUR_FRAME_REPORT_CLAIMS_T6' { return 't3_analysis_report_mismatch' }
        'T3_SAME_SOURCE_REPORT_INVALID' { return 't3_same_source_analysis_mismatch' }
        'T3_SAME_SOURCE_ROLE_UNPROVEN' { return 't3_role_evidence_unproven' }
        'T3_SAME_SOURCE_HISTORY_UNPROVEN' { return 't3_formal_history_unproven' }
        'T3_SAME_SOURCE_NOT_T6_READY' { return 't3_same_source_verify_failed' }
        'T3_SAME_SOURCE_VERIFY_FAILED' { return 't3_same_source_verify_failed' }
        'T3_SAME_SOURCE_EXIT_MISSING' { return 't3_same_source_verify_failed' }
        default { return $Default }
    }
}

function Get-T6Readiness {
    # T3 目标构建回放证据：独立于本清单、由固定封装 write-t3-replay-evidence.ps1
    # 生成的 JSON，必须显式登记目标构建、目标包、source 聚合摘要、build ID、
    # manifest 外部摘要、独立产物摘要、冻结工具指纹与各报告 SHA-256。
    #
    # 冻结工具只认本次 buildId 对应的固定产物，且哈希必须与 manifest.tools 记录
    # 和实际文件一致；证据里的任意路径工具不会被接受。
    # 角色/历史/T6 结论由本门禁重新运行同一冻结工具对四帧档案现算，不信任证据
    # 里的布尔值；矩阵结果也重新解析工具输出（同窗 A/B/A、A/B matched、同帧
    # 反目标拒绝、第四帧明确离底/缺口拒绝）。
    #
    # 证据文件本身不在 manifest 内：manifestSha256 是对 manifest 文件的外部绑定，
    # 不存在「清单包含自己的摘要」的自哈希循环。
    $evidencePath = Join-Path $script:ArtifactRoot 't3-replay-evidence.json'
    $result = [ordered]@{
        ready = $false
        reason = 't3_replay_evidence_missing'
        evidence = $evidencePath
    }
    if (-not (Test-Path -LiteralPath $evidencePath -PathType Leaf)) {
        return $result
    }
    try {
        $evidence = Get-Content -LiteralPath $evidencePath -Raw -Encoding UTF8 -ErrorAction Stop | ConvertFrom-Json
    } catch {
        $result.reason = 't3_replay_evidence_invalid'
        return $result
    }
    if ($null -eq $evidence -or $evidence -is [array]) {
        $result.reason = 't3_replay_evidence_invalid'
        return $result
    }

    if ([string](Get-JsonField $evidence 'schema') -cne [string]$script:T3EvidenceSchema) {
        $result.reason = 't3_schema_mismatch'
        return $result
    }
    if ((Get-JsonField $evidence 'replay_verified') -ne $true) {
        $result.reason = 't3_replay_not_verified'
        return $result
    }
    if ((Get-JsonField $evidence 'structuralReplayVerified') -ne $true) {
        $result.reason = 't3_structural_replay_not_verified'
        return $result
    }
    if ([string](Get-JsonField $evidence 'targetBuild') -cne $script:ExpectedTargetBuild) {
        $result.reason = 't3_target_build_mismatch'
        return $result
    }
    if ([string](Get-JsonField $evidence 'targetPackage') -cne $script:ExpectedTargetPackageFamily) {
        $result.reason = 't3_target_package_mismatch'
        return $result
    }

    try {
        $manifest = Read-ArtifactManifest
    } catch {
        $result.reason = 't3_manifest_unavailable'
        return $result
    }
    $manifestBuildId = [string](Get-JsonField $manifest 'buildId')
    $manifestSourceAggregate = [string](Get-JsonField (Get-JsonField $manifest 'source') 'aggregate')
    $sourceAggregate = [string](Get-JsonField $evidence 'sourceAggregate')
    if ($sourceAggregate -cne $manifestSourceAggregate) {
        $result.reason = 't3_source_aggregate_mismatch'
        return $result
    }
    if (-not [string]::IsNullOrWhiteSpace([string]$script:CurrentSourceAggregate) -and
        $sourceAggregate -cne [string]$script:CurrentSourceAggregate) {
        $result.reason = 't3_source_aggregate_mismatch'
        return $result
    }
    $buildId = [string](Get-JsonField $evidence 'buildId')
    if ($buildId -cne $manifestBuildId) {
        $result.reason = 't3_build_id_mismatch'
        return $result
    }
    if (-not [string]::IsNullOrWhiteSpace([string]$script:CurrentBuildId) -and
        $buildId -cne [string]$script:CurrentBuildId) {
        $result.reason = 't3_build_id_mismatch'
        return $result
    }

    $manifestHash = Get-SafeFileSha256 $script:ManifestPath
    if ($null -eq $manifestHash) {
        $result.reason = 't3_manifest_unavailable'
        return $result
    }
    if ((Get-NormalizedHash (Get-JsonField $evidence 'manifestSha256')) -cne $manifestHash) {
        $result.reason = 't3_manifest_hash_mismatch'
        return $result
    }
    $artifactDigest = Get-ArtifactDigest $manifest
    if ((Get-NormalizedHash (Get-JsonField $evidence 'artifactDigest')) -cne $artifactDigest) {
        $result.reason = 't3_artifact_digest_mismatch'
        return $result
    }

    # 冻结工具：路径必须是本次 build 的固定产物，哈希必须同时等于证据、
    # manifest.tools 记录与实际文件。
    try {
        $tool = Assert-T3ManifestTool $manifest
    } catch {
        $result.reason = Get-T3GateReason (Get-ThrownFailureCode $_) 't3_tool_hash_mismatch'
        return $result
    }
    $recordedToolPath = Resolve-T3EvidencePath ([string](Get-JsonField $evidence 'replayToolPath'))
    if ($null -eq $recordedToolPath -or
        -not [string]::Equals($recordedToolPath, $tool.Path, [StringComparison]::OrdinalIgnoreCase)) {
        $result.reason = 't3_tool_path_mismatch'
        return $result
    }
    $recordedToolHash = Get-NormalizedHash (Get-JsonField $evidence 'replayToolSha256')
    if ([string]::IsNullOrWhiteSpace($recordedToolHash) -or $recordedToolHash -cne $tool.Sha256) {
        $result.reason = 't3_tool_hash_mismatch'
        return $result
    }
    $analysisToolPath = Resolve-T3EvidencePath ([string](Get-JsonField $evidence 'analysisToolPath'))
    $analysisToolHash = Get-NormalizedHash (Get-JsonField $evidence 'analysisToolSha256')
    if ($null -eq $analysisToolPath -or
        -not [string]::Equals($analysisToolPath, $tool.Path, [StringComparison]::OrdinalIgnoreCase) -or
        [string]::IsNullOrWhiteSpace($analysisToolHash) -or $analysisToolHash -cne $tool.Sha256) {
        $result.reason = 't3_tool_hash_mismatch'
        return $result
    }

    $fourFramePath = Resolve-T3EvidencePath ([string](Get-JsonField $evidence 'fourFramePath'))
    $fourFrameHash = Get-SafeFileSha256 $fourFramePath
    $recordedFourFrameHash = Get-NormalizedHash (Get-JsonField $evidence 'fourFrameSha256')
    if ([string]::IsNullOrWhiteSpace($recordedFourFrameHash) -or $null -eq $fourFrameHash -or
        $recordedFourFrameHash -cne $fourFrameHash -or $fourFrameHash -cne $script:FourFrameSha256) {
        $result.reason = 't3_four_frame_mismatch'
        return $result
    }

    # 角色/历史：证据记录的分析报告必须存在且哈希一致；门禁再用冻结工具现算
    # 一次，任何手填的 proven 结论都会与现算结果不符。
    $analysisPath = Resolve-T3EvidencePath ([string](Get-JsonField $evidence 'analysisReportPath'))
    $analysisHash = Get-SafeFileSha256 $analysisPath
    $recordedAnalysisHash = Get-NormalizedHash (Get-JsonField $evidence 'analysisReportSha256')
    if ([string]::IsNullOrWhiteSpace($recordedAnalysisHash) -or $null -eq $analysisHash -or
        $recordedAnalysisHash -cne $analysisHash) {
        $result.reason = 't3_analysis_report_mismatch'
        return $result
    }
    try {
        $persistedReport = Get-Content -LiteralPath $analysisPath -Raw -Encoding UTF8 -ErrorAction Stop | ConvertFrom-Json
        if ($null -eq $persistedReport -or $persistedReport -is [array]) {
            throw 'analysis report is not an object'
        }
        $persistedStatus = Assert-FourFrameReport $persistedReport
    } catch {
        $result.reason = Get-T3GateReason (Get-ThrownFailureCode $_) 't3_analysis_report_mismatch'
        return $result
    }
    try {
        $freshAnalysis = Get-T3AnalysisRecord $tool.Path $fourFramePath
    } catch {
        $result.reason = Get-T3GateReason (Get-ThrownFailureCode $_) 't3_analysis_report_mismatch'
        return $result
    }
    $freshStatus = $freshAnalysis.Status
    if ($freshStatus.RoleStatus -cne $persistedStatus.RoleStatus -or
        $freshStatus.HistoryStatus -cne $persistedStatus.HistoryStatus -or
        $freshStatus.T6Ready -ne $persistedStatus.T6Ready) {
        $result.reason = 't3_analysis_report_mismatch'
        return $result
    }
    # 旧四帧报告只负责滚动/差分结构回归：roleBasis/formalHistory/t6Ready 只做
    # 诚实值比对（生成器按现算写入），不再因 unproven 提前失败；T6 的角色/
    # 正式历史结论必须由独立同源证据证明。
    $evidenceRole = ([string](Get-JsonField $evidence 'roleEvidence')).Trim().ToLowerInvariant()
    $evidenceHistory = ([string](Get-JsonField $evidence 'formalHistoryExclusivity')).Trim().ToLowerInvariant()
    $evidenceT6Ready = Get-JsonField $evidence 'fourFrameT6Ready'
    if ($evidenceRole -cne $freshStatus.RoleStatus) {
        $result.reason = 't3_role_evidence_mismatch'
        return $result
    }
    if ($evidenceHistory -cne $freshStatus.HistoryStatus) {
        $result.reason = 't3_formal_history_mismatch'
        return $result
    }
    if ($evidenceT6Ready -isnot [bool] -or $evidenceT6Ready -ne $freshStatus.T6Ready) {
        $result.reason = 't3_four_frame_t6_ready_mismatch'
        return $result
    }

    # 同源正式证据：必须是本构建？证据文件本身没有 buildId 字段时由生成器在
    # 证据里绑定，这里核对绑定字段；角色/历史只认冻结工具对同源 bundle 现算的
    # 结构化报告。
    if ([string]::IsNullOrWhiteSpace([string](Get-JsonField $evidence 'sameSourceEvidencePath'))) {
        $result.reason = 't3_same_source_evidence_missing'
        return $result
    }
    $sameSourceEvidencePath = Resolve-T3EvidencePath ([string](Get-JsonField $evidence 'sameSourceEvidencePath'))
    $sameSourceEvidenceHash = Get-SafeFileSha256 $sameSourceEvidencePath
    $recordedSameEvidenceHash = Get-NormalizedHash (Get-JsonField $evidence 'sameSourceEvidenceSha256')
    if ($null -eq $sameSourceEvidenceHash -or [string]::IsNullOrWhiteSpace($recordedSameEvidenceHash)) {
        $result.reason = 't3_same_source_evidence_missing'
        return $result
    }
    if ($recordedSameEvidenceHash -cne $sameSourceEvidenceHash) {
        $result.reason = 't3_same_source_evidence_mismatch'
        return $result
    }
    if ([string](Get-JsonField $evidence 'sameSourceBuildId') -cne $buildId -or
        [string](Get-JsonField $evidence 'sameSourceSourceAggregate') -cne $sourceAggregate -or
        (Get-NormalizedHash (Get-JsonField $evidence 'sameSourceManifestSha256')) -cne $manifestHash) {
        $result.reason = 't3_same_source_evidence_mismatch'
        return $result
    }
    $sameSourceProfilePath = Resolve-T3EvidencePath ([string](Get-JsonField $evidence 'sameSourceProfilePath'))
    $sameSourceProfileHash = Get-SafeFileSha256 $sameSourceProfilePath
    $recordedSameProfileHash = Get-NormalizedHash (Get-JsonField $evidence 'sameSourceProfileSha256')
    if ($null -eq $sameSourceProfileHash -or [string]::IsNullOrWhiteSpace($recordedSameProfileHash)) {
        $result.reason = 't3_same_source_evidence_missing'
        return $result
    }
    if ($recordedSameProfileHash -cne $sameSourceProfileHash) {
        $result.reason = 't3_same_source_evidence_mismatch'
        return $result
    }
    $sameSourceAnalysisPath = Resolve-T3EvidencePath ([string](Get-JsonField $evidence 'sameSourceAnalysisPath'))
    $sameSourceAnalysisHash = Get-SafeFileSha256 $sameSourceAnalysisPath
    $recordedSameAnalysisHash = Get-NormalizedHash (Get-JsonField $evidence 'sameSourceAnalysisSha256')
    if ($null -eq $sameSourceAnalysisHash -or [string]::IsNullOrWhiteSpace($recordedSameAnalysisHash)) {
        $result.reason = 't3_same_source_analysis_mismatch'
        return $result
    }
    if ($recordedSameAnalysisHash -cne $sameSourceAnalysisHash) {
        $result.reason = 't3_same_source_analysis_mismatch'
        return $result
    }
    try {
        $persistedSame = Get-Content -LiteralPath $sameSourceAnalysisPath -Raw -Encoding UTF8 -ErrorAction Stop | ConvertFrom-Json
        if ($null -eq $persistedSame -or $persistedSame -is [array]) {
            throw 'same-source report is not an object'
        }
        $persistedSameStatus = Assert-T3SameSourceReport $persistedSame 0
    } catch {
        $result.reason = Get-T3GateReason (Get-ThrownFailureCode $_) 't3_same_source_analysis_mismatch'
        return $result
    }
    try {
        $freshSame = Get-T3SameSourceRecord $tool.Path $sameSourceEvidencePath $sameSourceProfilePath
    } catch {
        $result.reason = Get-T3GateReason (Get-ThrownFailureCode $_) 't3_same_source_verify_failed'
        return $result
    }
    $freshSameStatus = $freshSame.Status
    if ($freshSameStatus.RoleStatus -cne $persistedSameStatus.RoleStatus -or
        $freshSameStatus.HistoryStatus -cne $persistedSameStatus.HistoryStatus -or
        $freshSameStatus.T6Ready -ne $persistedSameStatus.T6Ready) {
        $result.reason = 't3_same_source_analysis_mismatch'
        return $result
    }
    if ([string](Get-JsonField $evidence 'sameSourceRole') -cne $freshSameStatus.RoleStatus) {
        $result.reason = 't3_role_evidence_mismatch'
        return $result
    }
    if ([string](Get-JsonField $evidence 'sameSourceFormalHistory') -cne $freshSameStatus.HistoryStatus) {
        $result.reason = 't3_formal_history_mismatch'
        return $result
    }
    $evidenceSameT6 = Get-JsonField $evidence 'sameSourceT6Ready'
    if ($evidenceSameT6 -isnot [bool] -or $evidenceSameT6 -ne $freshSameStatus.T6Ready) {
        $result.reason = 't3_same_source_t6_ready_mismatch'
        return $result
    }
    if ($freshSameStatus.RoleStatus -cne 'proven') {
        $result.reason = 't3_role_evidence_unproven'
        return $result
    }
    if ($freshSameStatus.HistoryStatus -cne 'proven') {
        $result.reason = 't3_formal_history_unproven'
        return $result
    }

    # 矩阵报告与冻结工具生成的矩阵审计：文件哈希、构建身份、结构化结果
    # （同窗 A/B/A、A/B matched、同帧反目标拒绝、第四帧离地/缺口拒绝）全部核对。
    $matrixPath = Resolve-T3EvidencePath ([string](Get-JsonField $evidence 'matrixReportPath'))
    $matrixHash = Get-SafeFileSha256 $matrixPath
    $recordedMatrixHash = Get-NormalizedHash (Get-JsonField $evidence 'matrixReportSha256')
    if ([string]::IsNullOrWhiteSpace($recordedMatrixHash) -or $null -eq $matrixHash -or
        $recordedMatrixHash -cne $matrixHash) {
        $result.reason = 't3_matrix_mismatch'
        return $result
    }
    # 先校验矩阵文件自身的结构化声明（目标缩减、取消离底、Any/单帧）；
    # 这些不能被审计文件或调用方手填覆盖。
    try {
        $matrixBundle = Get-Content -LiteralPath $matrixPath -Raw -Encoding UTF8 -ErrorAction Stop | ConvertFrom-Json
        if ($null -eq $matrixBundle -or $matrixBundle -is [array]) {
            throw 'matrix report is not an object'
        }
        [void](Assert-T3MatrixDeclaration $matrixBundle)
    } catch {
        $result.reason = Get-T3GateReason (Get-ThrownFailureCode $_) 't3_matrix_structure_mismatch'
        return $result
    }
    $profilePath = $null
    if (-not [string]::IsNullOrWhiteSpace([string](Get-JsonField $evidence 'matrixProfilePath'))) {
        $profilePath = Resolve-T3EvidencePath ([string](Get-JsonField $evidence 'matrixProfilePath'))
        $profileHash = Get-SafeFileSha256 $profilePath
        $recordedProfileHash = Get-NormalizedHash (Get-JsonField $evidence 'matrixProfileSha256')
        if ([string]::IsNullOrWhiteSpace($recordedProfileHash) -or $null -eq $profileHash -or
            $recordedProfileHash -cne $profileHash) {
            $result.reason = 't3_matrix_mismatch'
            return $result
        }
    }
    $auditPath = Resolve-T3EvidencePath ([string](Get-JsonField $evidence 'matrixAuditPath'))
    $auditHash = Get-SafeFileSha256 $auditPath
    $recordedAuditHash = Get-NormalizedHash (Get-JsonField $evidence 'matrixAuditSha256')
    if ([string]::IsNullOrWhiteSpace($recordedAuditHash) -or $null -eq $auditHash -or
        $recordedAuditHash -cne $auditHash) {
        $result.reason = 't3_matrix_audit_mismatch'
        return $result
    }
    try {
        $audit = Get-Content -LiteralPath $auditPath -Raw -Encoding UTF8 -ErrorAction Stop | ConvertFrom-Json
    } catch {
        $result.reason = 't3_matrix_audit_mismatch'
        return $result
    }
    if ($null -eq $audit -or $audit -is [array] -or
        [string](Get-JsonField $audit 'schema') -cne $script:MatrixAuditSchema -or
        [string](Get-JsonField $audit 'buildId') -cne $buildId -or
        [string](Get-JsonField $audit 'sourceAggregate') -cne $sourceAggregate -or
        (Get-NormalizedHash (Get-JsonField $audit 'manifestSha256')) -cne $manifestHash -or
        (Get-NormalizedHash (Get-JsonField $audit 'toolSha256')) -cne $tool.Sha256 -or
        (Get-NormalizedHash (Get-JsonField $audit 'matrixReportSha256')) -cne $matrixHash) {
        $result.reason = 't3_matrix_audit_mismatch'
        return $result
    }
    try {
        $freshAudit = Get-T3MatrixAuditRecord -ToolPath $tool.Path -ToolSha256 $tool.Sha256 `
            -MatrixPath $matrixPath -ProfilePath $profilePath -BuildId $buildId `
            -SourceAggregate $sourceAggregate -ManifestHash $manifestHash
    } catch {
        $result.reason = Get-T3GateReason (Get-ThrownFailureCode $_) 't3_matrix_structure_mismatch'
        return $result
    }
    $canonical = ConvertTo-Json -InputObject $freshAudit.Audit -Depth 12 -Compress
    $canonicalHash = Get-TextSha256 $canonical
    $recordedCanonicalHash = Get-NormalizedHash (Get-JsonField $evidence 'matrixAuditCanonicalSha256')
    if ([string]::IsNullOrWhiteSpace($recordedCanonicalHash) -or $canonicalHash -cne $recordedCanonicalHash) {
        $result.reason = 't3_matrix_structure_mismatch'
        return $result
    }
    $auditCanonical = ConvertTo-Json -InputObject $audit -Depth 12 -Compress
    if ((Get-TextSha256 $auditCanonical) -cne $canonicalHash) {
        $result.reason = 't3_matrix_audit_mismatch'
        return $result
    }
    $logPath = Resolve-T3EvidencePath ([string](Get-JsonField $evidence 'matrixReplayLogPath'))
    $logHash = Get-SafeFileSha256 $logPath
    $recordedLogHash = Get-NormalizedHash (Get-JsonField $evidence 'matrixReplayLogSha256')
    if ([string]::IsNullOrWhiteSpace($recordedLogHash) -or $null -eq $logHash -or
        $recordedLogHash -cne $logHash) {
        $result.reason = 't3_matrix_mismatch'
        return $result
    }

    # 浏览器结果：文件存在/哈希一致，且必须声明本次 buildId/source/manifest。
    # 一次读取冻结字节、摘要与 JSON：复审的 browserResultSha256 绑定实际解析
    # 的那份浏览器报告字节，不在哈希后按路径重读。
    $browserPath = Resolve-T3EvidencePath ([string](Get-JsonField $evidence 'browserResultPath'))
    $browserSnapshot = Read-T3JsonFileSnapshot $browserPath
    $browserHash = $(if ($null -ne $browserSnapshot) { $browserSnapshot.Sha256 } else { $null })
    $recordedBrowserHash = Get-NormalizedHash (Get-JsonField $evidence 'browserResultSha256')
    if ([string]::IsNullOrWhiteSpace($recordedBrowserHash) -or $null -eq $browserHash) {
        $result.reason = 't3_browser_missing'
        return $result
    }
    if ($recordedBrowserHash -cne $browserHash) {
        $result.reason = 't3_browser_hash_mismatch'
        return $result
    }
    try {
        $browserResult = $browserSnapshot.Text | ConvertFrom-Json
    } catch {
        $result.reason = 't3_browser_not_passed'
        return $result
    }
    if (-not (Test-T3ResultBuildBinding $browserResult $buildId $sourceAggregate $manifestHash)) {
        $result.reason = 't3_browser_binding_mismatch'
        return $result
    }
    # 浏览器结果还必须绑定实际测试宿主 exe 与本次清单实际伺服资源；页面自称的
    # buildId/摘要不能代替宿主与资源绑定。旧 schema（v1 四正布尔）在进入
    # 宿主绑定前就按「当前证据未通过」拒绝，避免把旧件误报成宿主未绑定。
    if ([string](Get-JsonField $browserResult 'schema') -cne $script:BrowserEvidenceSchema) {
        $result.reason = 't3_browser_not_passed'
        return $result
    }
    if (-not (Test-T3BrowserHostBinding $browserResult $manifest)) {
        $result.reason = 't3_browser_host_unbound'
        return $result
    }
    if (-not (Test-T3BrowserResultAllPassed $browserResult)) {
        $result.reason = 't3_browser_not_passed'
        return $result
    }

    # 独立复审结果：文件存在/哈希一致、构建绑定一致、verdict=approved。
    $reviewPath = Resolve-T3EvidencePath ([string](Get-JsonField $evidence 'reviewResultPath'))
    $reviewHash = Get-SafeFileSha256 $reviewPath
    $recordedReviewHash = Get-NormalizedHash (Get-JsonField $evidence 'reviewResultSha256')
    if ([string]::IsNullOrWhiteSpace($recordedReviewHash) -or $null -eq $reviewHash) {
        $result.reason = 't3_review_missing'
        return $result
    }
    if ($recordedReviewHash -cne $reviewHash) {
        $result.reason = 't3_review_hash_mismatch'
        return $result
    }
    try {
        $reviewResult = Get-Content -LiteralPath $reviewPath -Raw -Encoding UTF8 -ErrorAction Stop | ConvertFrom-Json
    } catch {
        $result.reason = 't3_review_not_approved'
        return $result
    }
    if (-not (Test-T3ResultBuildBinding $reviewResult $buildId $sourceAggregate $manifestHash)) {
        $result.reason = 't3_review_binding_mismatch'
        return $result
    }
    if (-not (Test-T3ReviewApproved $reviewResult)) {
        $result.reason = 't3_review_not_approved'
        return $result
    }
    # 复审必须声明与浏览器结果相同的测试宿主与逐项相等的 servedAssets；不接受
    # 只给 verdict 的复审、复用旧构建宿主或超集/子集资源表。
    if (-not (Test-T3ReviewHostBinding $reviewResult $browserResult)) {
        $result.reason = 't3_review_host_unbound'
        return $result
    }
    # 复审还必须绑定本次实际读取的浏览器报告字节，不能沿用同 buildId 的旧审。
    if (-not (Test-T3ReviewBrowserBinding $reviewResult $browserHash)) {
        $result.reason = 't3_review_browser_mismatch'
        return $result
    }

    $result.ready = $true
    $result.reason = 'ok'
    return $result
}

function Get-T6W1GateReason([string]$Code, [string]$Default) {
    switch ($Code) {
        'T3_T6W1_ROLE_UNPROVEN' { return 't6w1_role_unproven' }
        'T3_T6W1_HISTORY_UNPROVEN' { return 't6w1_history_unproven' }
        'T3_T6W1_HISTORY_EXCLUSIVITY_UNPROVEN' { return 't6w1_history_unproven' }
        'T3_T6W1_COMPETITOR_UNKNOWN' { return 't6w1_competitor_unknown' }
        'T3_T6W1_COMPETITOR_AS_PROOF' { return 't6w1_competitor_unknown' }
        'T3_T6W1_PACKAGE_MISMATCH' { return 't6w1_package_mismatch' }
        'T3_T6W1_EVIDENCE_MISSING' { return 't6w1_evidence_missing' }
        'T3_T6W1_PROFILE_MISSING' { return 't6w1_evidence_missing' }
        'T3_T6W1_SCOPE_BINDING_MISMATCH' { return 't6w1_scope_binding_mismatch' }
        'T3_T6W1_TOOL_INPUT_MISMATCH' { return 't6w1_tool_input_mismatch' }
        'T3_T6W1_CAPTURE_TOOL_UNAPPROVED' { return 't6w1_capture_tool_unapproved' }
        'T3_T6W1_PROFILE_DIGEST_MISMATCH' { return 't6w1_profile_digest_mismatch' }
        default { return $Default }
    }
}

function Assert-T6W1Report($Report, [int]$ExitCode, $StdoutLines) {
    # 限定 T6-W1 报告的现算校验。判据与生成器 write-t3-replay-evidence.ps1 的
    # Assert-T3T6W1Report 完全一致：角色/历史必须 proven，同摘要域，包身份匹配，
    # 竞争项只允许 excluded/unverified 且不得当作证明，同窗/夹读/离底控制成立，
    # profile 规则摘要 64 位 hex、replayVersion=1。失败码统一 T3_T6W1_*，由
    # Get-T6W1Readiness 映射成 t6w1_* reason。
    if ([string](Get-JsonField $Report 'schema') -cne $script:T6W1Schema) {
        Fail 'T3_T6W1_REPORT_INVALID' 'T6-W1 报告 schema 不符'
    }
    $role = ([string](Get-JsonField $Report 'roleSource')).Trim().ToLowerInvariant()
    if ($role -cne 'proven') {
        Fail 'T3_T6W1_ROLE_UNPROVEN' 'T6-W1 报告 roleSource 不是 proven'
    }
    $history = ([string](Get-JsonField $Report 'formalHistory')).Trim().ToLowerInvariant()
    if ($history -cne 'proven') {
        Fail 'T3_T6W1_HISTORY_UNPROVEN' 'T6-W1 报告 formalHistory 不是 proven'
    }
    # A/B 反目标排他必须独立显式证明；competitorScope 只描述范围外线程，
    # 不能用 excluded 冒充 A/B 排他。
    $exclusivity = ([string](Get-JsonField $Report 'formalHistoryExclusivity')).Trim().ToLowerInvariant()
    if ($exclusivity -cne 'a_b_exclusive') {
        Fail 'T3_T6W1_HISTORY_EXCLUSIVITY_UNPROVEN' 'T6-W1 报告 formalHistoryExclusivity 不是 a_b_exclusive'
    }
    if ((Get-JsonField $Report 'sameDigestDomain') -ne $true) {
        Fail 'T3_T6W1_REPORT_INVALID' 'T6-W1 报告 sameDigestDomain 不是 true'
    }
    $packageFamily = [string](Get-JsonField $Report 'packageFamily')
    $packageVersion = [string](Get-JsonField $Report 'packageVersion')
    if ($packageFamily -cne $script:ExpectedTargetPackageFamily -or
        $packageVersion -cne $script:ExpectedTargetBuild) {
        Fail 'T3_T6W1_PACKAGE_MISMATCH' 'T6-W1 报告包身份与目标版本/完整 Store family 不符'
    }
    $scope = ([string](Get-JsonField $Report 'competitorScope')).Trim().ToLowerInvariant()
    if ($script:T6W1AllowedCompetitorScopes -notcontains $scope) {
        Fail 'T3_T6W1_COMPETITOR_UNKNOWN' 'T6-W1 报告 competitorScope 不是 excluded/unverified'
    }
    if ((Get-JsonField $Report 'competitorUsedAsProof') -ne $false) {
        Fail 'T3_T6W1_COMPETITOR_AS_PROOF' 'T6-W1 报告把未排除竞争项当作证明'
    }
    if ([string](Get-JsonField $Report 'sameWindow') -cne 'proven') {
        Fail 'T3_T6W1_REPORT_INVALID' 'T6-W1 报告未证明同窗'
    }
    if ([string](Get-JsonField $Report 'bracket') -cne 'stable') {
        Fail 'T3_T6W1_REPORT_INVALID' 'T6-W1 报告未证明夹读稳定'
    }
    $offBottom = Get-JsonField $Report 'offBottom'
    if ($null -eq $offBottom -or
        -not ($offBottom -is [System.Management.Automation.PSCustomObject] -or
            $offBottom -is [System.Collections.IDictionary])) {
        Fail 'T3_T6W1_REPORT_INVALID' 'T6-W1 报告缺少离底控制结果（offBottom）'
    }
    $digest = [string](Get-JsonField $Report 'profileRuleDigest')
    if ($digest -cnotmatch $script:T6W1ProfileRuleDigestPattern) {
        Fail 'T3_T6W1_PROFILE_DIGEST_MISMATCH' 'T6-W1 报告 profileRuleDigest 不是规范小写 64 位十六进制'
    }
    # 工具实际消费的字节/工具身份也必须在报告里；缺失或非规范一律拒绝。
    $scopeBindingDigest = [string](Get-JsonField $Report 'scopeBindingDigest')
    if ($scopeBindingDigest -cnotmatch $script:T6W1Sha256Pattern) {
        Fail 'T3_T6W1_SCOPE_BINDING_MISMATCH' 'T6-W1 报告 scopeBindingDigest 不是规范小写 64 位十六进制'
    }
    $bundleSha256 = [string](Get-JsonField $Report 'bundleSha256')
    if ($bundleSha256 -cnotmatch $script:T6W1Sha256Pattern) {
        Fail 'T3_T6W1_TOOL_INPUT_MISMATCH' 'T6-W1 报告 bundleSha256 不是规范小写 64 位十六进制'
    }
    $profileSha256 = [string](Get-JsonField $Report 'profileSha256')
    if ($profileSha256 -cnotmatch $script:T6W1Sha256Pattern) {
        Fail 'T3_T6W1_TOOL_INPUT_MISMATCH' 'T6-W1 报告 profileSha256 不是规范小写 64 位十六进制'
    }
    $captureToolSha256 = [string](Get-JsonField $Report 'captureToolSha256')
    if ($captureToolSha256 -cnotmatch $script:T6W1Sha256Pattern) {
        Fail 'T3_T6W1_TOOL_INPUT_MISMATCH' 'T6-W1 报告 captureToolSha256 不是规范小写 64 位十六进制'
    }
    # 采集器与验证器解耦：报告必须同时给出运行本次验证的 exe 摘要，采集
    # 工具摘要只允许等于证据登记的批准采集批次（下方由调用方逐项比对）。
    $verifierToolSha256 = [string](Get-JsonField $Report 'verifierToolSha256')
    if ($verifierToolSha256 -cnotmatch $script:T6W1Sha256Pattern) {
        Fail 'T3_T6W1_TOOL_INPUT_MISMATCH' 'T6-W1 报告 verifierToolSha256 不是规范小写 64 位十六进制'
    }
    $profileSampleDigest = [string](Get-JsonField $Report 'profileSampleDigest')
    if ([string]::IsNullOrWhiteSpace($profileSampleDigest)) {
        Fail 'T3_T6W1_TOOL_INPUT_MISMATCH' 'T6-W1 报告 profileSampleDigest 为空'
    }
    $replayVersion = Get-JsonField $Report 'replayVersion'
    if ($null -eq $replayVersion -or [int]$replayVersion -ne 1) {
        Fail 'T3_T6W1_REPORT_INVALID' 'T6-W1 报告 replayVersion 不是 1'
    }
    $ready = Get-JsonField $Report 't6W1Ready'
    if ($ready -isnot [bool] -or -not [bool]$ready) {
        Fail 'T3_T6W1_NOT_READY' 'T6-W1 报告 t6W1Ready 不是 true'
    }
    $failuresValue = Get-JsonField $Report 'failures'
    if ($null -ne $failuresValue -and @($failuresValue).Count -gt 0) {
        Fail 'T3_T6W1_NOT_READY' 'T6-W1 报告仍含失败项'
    }
    foreach ($rawLine in @($StdoutLines)) {
        if ([string]$rawLine -match '^\s*T6_W1_RESULT=FAIL\s*$') {
            Fail 'T3_T6W1_NOT_READY' 'T6-W1 工具 stdout 报告 FAIL'
        }
    }
    if ($ExitCode -ne 0) {
        Fail 'T3_T6W1_VERIFY_FAILED' ("T6-W1 验证退出码 " + $ExitCode)
    }
    return [pscustomobject]@{
        Role = $role
        FormalHistory = $history
        CompetitorScope = $scope
        CompetitorUsedAsProof = $false
        ProfileRuleDigest = $digest
        ScopeBindingDigest = $scopeBindingDigest
        BundleSha256 = $bundleSha256
        ProfileSha256 = $profileSha256
        ProfileSampleDigest = $profileSampleDigest
        CaptureToolSha256 = $captureToolSha256
        VerifierToolSha256 = $verifierToolSha256
        PackageVersion = $packageVersion
        SameWindow = 'proven'
        Bracket = 'stable'
    }
}

function Get-T6W1Record([string]$ToolPath, [string]$EvidencePath, [string]$ProfilePath, [string]$CaptureToolSha256) {
    # 在本次构建的冻结工具上现跑 --verify-t6-w1；报告文件是权威来源，stdout 仅
    # 辅助（显式 FAIL 拒绝）。不运行任意路径工具，调用方先过 manifest 工具校验。
    # 采集器与验证器解耦：--capture-tool-sha256 传证据登记的批准采集工具摘要，
    # 工具用它校验 bundle.capture.tool_sha256，而不是要求等于当前验证 exe。
    $temp = Join-Path ([IO.Path]::GetTempPath()) ('tuvis-t6w1-' + [Guid]::NewGuid().ToString('N') + '.json')
    try {
        $arguments = @(
            '--verify-t6-w1', $EvidencePath,
            '--profile', $ProfilePath,
            '--expect-package', ($script:ExpectedTargetPackageFamily + ':' + $script:ExpectedTargetBuild),
            '--report', $temp,
            '--capture-tool-sha256', $CaptureToolSha256
        )
        $run = Invoke-T3ToolProcess $ToolPath $arguments
        if (-not $run.Started) {
            Fail 'T3_T6W1_VERIFY_FAILED' 'T6-W1 验证工具未启动'
        }
        $report = $null
        if (Test-Path -LiteralPath $temp -PathType Leaf) {
            try {
                $report = Get-Content -LiteralPath $temp -Raw -Encoding UTF8 -ErrorAction Stop | ConvertFrom-Json
            } catch {
                $report = $null
            }
        }
        if ($null -eq $report -or $report -is [array]) {
            Fail 'T3_T6W1_REPORT_INVALID' ("T6-W1 验证无结构化报告（退出码 " + $run.ExitCode + "）")
        }
        $status = Assert-T6W1Report $report ([int]$run.ExitCode) $run.Output
        return [pscustomobject]@{
            Status = $status
            Report = $report
        }
    } finally {
        if (Test-Path -LiteralPath $temp) {
            Remove-Item -LiteralPath $temp -Force -ErrorAction SilentlyContinue
        }
    }
}

function Get-T6W1ProfileStatus([string]$ToolPath) {
    # 冻结 exe 实际装配的 profile 身份：available/package_build/rule_digest 等。
    # 工具未启动、非零退出或无结构化行都返回 null，由调用方报 profile_unavailable。
    $run = Invoke-T3ToolProcess $ToolPath @('--profile-status')
    if (-not $run.Started -or [int]$run.ExitCode -ne 0) {
        return $null
    }
    foreach ($rawLine in @($run.Output)) {
        $line = [string]$rawLine
        if ($line -match '^PROFILE_STATUS_JSON:\s+(\{.*\})\s*$') {
            try {
                $status = $Matches[1] | ConvertFrom-Json
            } catch {
                return $null
            }
            if ($null -eq $status -or $status -is [array]) { return $null }
            return $status
        }
    }
    return $null
}

# ---------------------------------------------------------------- P1-5 生产只读预检 envelope
#
# 与 Rust `uia_smoke` 的接口（后续 Rust P1-5 实现必须逐字遵守）：
#   uia_smoke.exe --production-preflight --challenge <32hex>
#     --expect-build <32hex> --expect-source <64hex>
#     --expect-manifest-sha256 <64hex> --expect-package <family:version>
#     --expect-scope <64hex> [--wait-secs <5..300>]
# stdout 必须恰好一行：
#   PRODUCTION_PREFLIGHT_ENVELOPE_JSON: { ...严格字段集... }
# 退出码：envelope 的 sendable 全真且写出行时 0；否则 1；参数/环境错误 2。
#
# 批准（复审修复）：工具**不**读继承的 TUVIS_CODEX_UIA_READ_PROBE /
# TUVIS_CODEX_UIA_THREADS / TUVIS_CODEX_UIA_SEND。启动器必须在子进程环境中
# 显式写入三元组（并先剥离继承探针变量）：
#   TUVIS_CODEX_UIA_APPROVAL_MODE=read-only
#   TUVIS_CODEX_UIA_APPROVAL_CHALLENGE=<本次 challenge>
#   TUVIS_CODEX_UIA_APPROVAL_THREADS=<有序 A,B>
# 工具据此计算 approvalBindingDigest 并写进 envelope；脚本用同一算法独立复算。
#
# 派发点独立复核（复审修复）：envelope 返回后、真正 Start-CandidateProcess 之前，
# 启动器再用同一冻结工具跑 `--host-recheck --challenge <同值> --expect-scope <同值>`，
# 只重取宿主窗口凭据与前台判定（stdout 唯一 HOST_RECHECK_JSON 行），要求宿主
# 摘要/窗口代际与 envelope 一致、前台为真、观测时间落在 envelope 有效窗口内且
# 距派发不超过 HostRecheckMaxSkewMs。工具内两份摘要相等不再足以放行。

function New-ProductionPreflightChallenge {
    $bytes = New-Object byte[] 16
    $rng = [System.Security.Cryptography.RandomNumberGenerator]::Create()
    try {
        $rng.GetBytes($bytes)
    } finally {
        $rng.Dispose()
    }
    return (($bytes | ForEach-Object { $_.ToString('x2') }) -join '')
}

function Get-UiaApprovalBindingDigest([string]$Challenge, [string]$ThreadScope) {
    # 与 Rust `approval_binding_digest` 逐字同算法：
    #   SHA-256(UTF-8("tuvis/uia-approval/v1" + NUL + challenge + NUL + A + NUL + B))
    $ids = @($ThreadScope.Split(',') | ForEach-Object { $_.Trim() })
    if ($ids.Count -ne 2 -or
        [string]::IsNullOrWhiteSpace($ids[0]) -or [string]::IsNullOrWhiteSpace($ids[1]) -or
        $Challenge -cnotmatch $script:ProductionPreflightChallengePattern) {
        Fail 'PRODUCTION_PREFLIGHT_APPROVAL_INVALID' '批准摘要输入非法'
    }
    $text = 'tuvis/uia-approval/v1' + [char]0 + $Challenge + [char]0 + $ids[0] + [char]0 + $ids[1]
    return (Get-TextSha256 $text)
}

function Get-ProductionPreflightArguments([string]$Challenge, [string]$BuildId, [string]$SourceAggregate,
    [string]$ManifestSha256, [string]$ScopeBindingDigest) {
    return @(
        '--production-preflight',
        '--challenge', $Challenge,
        '--expect-build', $BuildId,
        '--expect-source', $SourceAggregate,
        '--expect-manifest-sha256', $ManifestSha256,
        '--expect-package', ($script:ExpectedTargetPackageFamily + ':' + $script:ExpectedTargetBuild),
        '--expect-scope', $ScopeBindingDigest,
        '--wait-secs', '5'
    )
}

function Get-ProductionToolEnvironment([string]$Challenge, [string]$ThreadScope) {
    # 显式只读批准：调用方每次调用重新给出，不缓存、不继承。三个变量都只在
    # 本次子进程环境中存在；New-ProductionToolProcess 会先剥离任何继承的
    # TUVIS_CODEX_UIA_* 探针/发送变量。
    if ($Challenge -cnotmatch $script:ProductionPreflightChallengePattern) {
        Fail 'PRODUCTION_PREFLIGHT_APPROVAL_INVALID' 'challenge 非规范小写 32 hex'
    }
    $ids = @($ThreadScope.Split(',') | ForEach-Object { $_.Trim() })
    if ($ids.Count -ne 2 -or $ids[0] -ceq $ids[1]) {
        Fail 'PRODUCTION_PREFLIGHT_APPROVAL_INVALID' '批准 A/B 必须恰好两条互异线程'
    }
    return [ordered]@{
        $script:ApprovalEnvMode      = $script:ApprovalModeReadOnly
        $script:ApprovalEnvChallenge = $Challenge
        $script:ApprovalEnvThreads   = $ThreadScope
    }
}

function New-ProductionToolProcessStartInfo([string]$Executable, [string[]]$Arguments,
    [System.Collections.IDictionary]$ApprovalEnvironment) {
    # 只读工具子进程：显式环境 = 父进程环境去掉所有探针/发送变量 + 本次批准三元组。
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $Executable
    foreach ($argument in @($Arguments)) {
        if ([string]$argument -match '[\s"]') {
            Fail 'PRODUCTION_PREFLIGHT_ARGUMENT_INVALID' '生产预检参数不允许空白/引号'
        }
    }
    $psi.Arguments = (@($Arguments) -join ' ')
    $psi.WorkingDirectory = $script:RepoRoot
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.CreateNoWindow = $true
    foreach ($name in @($script:InheritedProbeEnvNames)) {
        [void]$psi.EnvironmentVariables.Remove($name)
    }
    # 覆盖任何同名继承值：只写本次显式三元组。
    foreach ($name in @($script:ApprovalEnvMode, $script:ApprovalEnvChallenge, $script:ApprovalEnvThreads)) {
        [void]$psi.EnvironmentVariables.Remove($name)
    }
    foreach ($name in @($ApprovalEnvironment.Keys)) {
        $psi.EnvironmentVariables[[string]$name] = [string]$ApprovalEnvironment[$name]
    }
    return $psi
}

# 独立函数便于测试替换；生产路径始终启动冻结工具并把超时当作零派发原因。
# 子进程环境**只**含本次显式批准三元组，继承的探针/发送变量在构造时移除。
function Invoke-ProductionPreflightProcess([string]$Executable, [string[]]$Arguments,
    [System.Collections.IDictionary]$ApprovalEnvironment,
    [int]$TimeoutMs = $script:ProductionPreflightTimeoutMs) {
    if ($null -eq $ApprovalEnvironment -or @($ApprovalEnvironment.Keys).Count -eq 0) {
        Fail 'PRODUCTION_PREFLIGHT_APPROVAL_INVALID' '生产预检必须显式给出本次只读批准'
    }
    $psi = New-ProductionToolProcessStartInfo -Executable $Executable -Arguments $Arguments `
        -ApprovalEnvironment $ApprovalEnvironment
    $process = New-Object System.Diagnostics.Process
    $process.StartInfo = $psi
    try {
        [void]$process.Start()
    } catch {
        return [pscustomobject]@{
            Started = $false
            TimedOut = $false
            ExitCode = -1
            Output = @()
            Error = @([string]$_.Exception.Message)
        }
    }
    $stdoutTask = $process.StandardOutput.ReadToEndAsync()
    $stderrTask = $process.StandardError.ReadToEndAsync()
    $exited = $process.WaitForExit($TimeoutMs)
    if (-not $exited) {
        try { $process.Kill() } catch { }
        [void]$process.WaitForExit(5000)
        return [pscustomobject]@{
            Started = $true
            TimedOut = $true
            ExitCode = -1
            Output = @()
            Error = @('production tool timeout')
        }
    }
    $stdout = [string]$stdoutTask.Result
    $stderr = [string]$stderrTask.Result
    $output = @()
    if (-not [string]::IsNullOrEmpty($stdout)) {
        $output = @($stdout -split "`r?`n" | Where-Object { $_ -ne '' })
    }
    $errorLines = @()
    if (-not [string]::IsNullOrEmpty($stderr)) {
        $errorLines = @($stderr -split "`r?`n" | Where-Object { $_ -ne '' })
    }
    return [pscustomobject]@{
        Started = $true
        TimedOut = $false
        ExitCode = [int]$process.ExitCode
        Output = @($output)
        Error = @($errorLines)
    }
}

function Read-ToolSingleJsonLine($Output, [string]$Prefix, [string]$MissingCode, [string]$MultipleCode,
    [string]$InvalidCode = '') {
    if ([string]::IsNullOrWhiteSpace($InvalidCode)) { $InvalidCode = $MissingCode }
    $lines = @($Output | ForEach-Object { [string]$_ })
    $matched = @($lines | Where-Object {
            $_.StartsWith($Prefix, [StringComparison]::Ordinal)
        })
    if ($matched.Count -eq 0) {
        Fail $MissingCode '工具 stdout 没有唯一 JSON 行'
    }
    if ($matched.Count -gt 1) {
        Fail $MultipleCode '工具 stdout 出现多条 JSON 行（多记录拒绝）'
    }
    $json = $matched[0].Substring($Prefix.Length).Trim()
    if ([string]::IsNullOrWhiteSpace($json)) {
        Fail $InvalidCode '工具 JSON 行为空'
    }
    try {
        $value = $json | ConvertFrom-Json
    } catch {
        Fail $InvalidCode '工具 JSON 行不是合法 JSON'
    }
    if ($null -eq $value -or $value -is [array]) {
        Fail $InvalidCode '工具 JSON 行顶层必须是对象'
    }
    return $value
}

function Read-ProductionPreflightEnvelope($Output) {
    return Read-ToolSingleJsonLine $Output $script:ProductionPreflightLinePrefix `
        'PRODUCTION_PREFLIGHT_ENVELOPE_MISSING' 'PRODUCTION_PREFLIGHT_MULTIPLE_ENVELOPES' `
        'PRODUCTION_PREFLIGHT_ENVELOPE_INVALID'
}

function Read-HostRecheckEnvelope($Output) {
    return Read-ToolSingleJsonLine $Output $script:HostRecheckLinePrefix `
        'PRODUCTION_PREFLIGHT_HOST_RECHECK_INVALID' 'PRODUCTION_PREFLIGHT_MULTIPLE_HOST_RECHECKS'
}

function Assert-ProductionPreflightEnvelope($Envelope, $Expected, [long]$NowUnixMs) {
    if (-not (Test-ExactJsonKeySet $Envelope $script:ProductionPreflightEnvelopeKeys)) {
        Fail 'PRODUCTION_PREFLIGHT_ENVELOPE_INVALID' '生产预检 envelope 字段集与 v2 契约不符（缺值/别名/多记录均拒绝）'
    }
    if ([string](Get-JsonField $Envelope 'schema') -cne $script:ProductionPreflightSchema) {
        Fail 'PRODUCTION_PREFLIGHT_ENVELOPE_INVALID' '生产预检 envelope schema 不符'
    }
    if ([string](Get-JsonField $Envelope 'targetAlias') -cne 'A' -or
        [string](Get-JsonField $Envelope 'indexReadScope') -cne 'all_opened_complete' -or
        [string](Get-JsonField $Envelope 'independentThreadBinding') -cne 'none_observed') {
        Fail 'PRODUCTION_PREFLIGHT_ENVELOPE_INVALID' '生产预检 envelope 目标/索引/身份字段不符'
    }
    if ([string](Get-JsonField $Envelope 'buildId') -cne [string]$Expected.BuildId -or
        (Get-NormalizedHash (Get-JsonField $Envelope 'sourceAggregate')) -cne [string]$Expected.SourceAggregate -or
        (Get-NormalizedHash (Get-JsonField $Envelope 'manifestSha256')) -cne [string]$Expected.ManifestSha256) {
        Fail 'PRODUCTION_PREFLIGHT_IDENTITY_MISMATCH' '生产预检 envelope 不是当次 buildId/source/manifest'
    }
    if ((Get-NormalizedHash (Get-JsonField $Envelope 'uiaSmokeSha256')) -cne [string]$Expected.ToolSha256) {
        Fail 'PRODUCTION_PREFLIGHT_TOOL_IDENTITY_MISMATCH' '生产预检 envelope 工具摘要不是当次冻结 uia_smoke'
    }
    if ([string](Get-JsonField $Envelope 'challenge') -cne [string]$Expected.Challenge -or
        [string](Get-JsonField $Envelope 'challenge') -cnotmatch $script:ProductionPreflightChallengePattern) {
        Fail 'PRODUCTION_PREFLIGHT_CHALLENGE_MISMATCH' '生产预检 envelope 挑战与本次派发不一致'
    }
    # 当次显式只读批准：模式与摘要都必须匹配启动器独立复算值。
    if ([string](Get-JsonField $Envelope 'approvalMode') -cne $script:ApprovalModeReadOnly) {
        Fail 'PRODUCTION_PREFLIGHT_APPROVAL_INVALID' '生产预检 envelope approvalMode 不是 read-only'
    }
    $approvalDigest = (Get-NormalizedHash (Get-JsonField $Envelope 'approvalBindingDigest'))
    if ($approvalDigest -cne [string]$Expected.ApprovalBindingDigest) {
        Fail 'PRODUCTION_PREFLIGHT_APPROVAL_MISMATCH' '生产预检 envelope 批准摘要与本次显式 A/B/challenge 不符'
    }
    $issued = Get-JsonField $Envelope 'issuedAtUnixMs'
    $expires = Get-JsonField $Envelope 'expiresAtUnixMs'
    $observed = Get-JsonField $Envelope 'hostObservedAtUnixMs'
    if (-not (Test-JsonIntegerValue $issued 0 9007199254740991) -or
        -not (Test-JsonIntegerValue $expires 0 9007199254740991) -or
        -not (Test-JsonIntegerValue $observed 0 9007199254740991)) {
        Fail 'PRODUCTION_PREFLIGHT_ENVELOPE_INVALID' '生产预检 envelope 时间字段不是整数'
    }
    if ([long]$expires -le [long]$issued -or
        ([long]$expires - [long]$issued) -gt $script:ProductionPreflightMaxValidityMs) {
        Fail 'PRODUCTION_PREFLIGHT_ENVELOPE_INVALID' '生产预检 envelope 有效窗口非法或过长'
    }
    if ([long]$observed -lt [long]$issued -or [long]$observed -gt [long]$expires) {
        Fail 'PRODUCTION_PREFLIGHT_ENVELOPE_INVALID' '生产预检 envelope 观察时间不在有效窗口内'
    }
    if ($NowUnixMs -lt ([long]$issued - 5000) -or $NowUnixMs -gt [long]$expires) {
        Fail 'PRODUCTION_PREFLIGHT_STALE' '生产预检 envelope 陈旧/超时（不消费过期可发状态）'
    }
    $scope = [string](Get-JsonField $Envelope 'scopeBindingDigest')
    if ($scope -cnotmatch $script:T6W1Sha256Pattern -or $scope -cne [string]$Expected.ScopeBindingDigest) {
        Fail 'PRODUCTION_PREFLIGHT_SCOPE_MISMATCH' '生产预检 envelope A/B 范围摘要与本次批准不一致'
    }
    $profileDigest = [string](Get-JsonField $Envelope 'profileRuleDigest')
    if ($profileDigest -cnotmatch $script:T6W1ProfileRuleDigestPattern -or
        $profileDigest -cne [string]$Expected.ProfileRuleDigest) {
        Fail 'PRODUCTION_PREFLIGHT_PROFILE_MISMATCH' '生产预检 envelope 装配 profile 摘要与冻结 exe 不符'
    }
    if ([string](Get-JsonField $Envelope 'packageFamily') -cne [string]$Expected.PackageFamily -or
        [string](Get-JsonField $Envelope 'packageVersion') -cne [string]$Expected.PackageVersion) {
        Fail 'PRODUCTION_PREFLIGHT_PACKAGE_MISMATCH' '生产预检 envelope 实际包族/版本与目标不符'
    }
    $hostDigest = Get-NormalizedHash (Get-JsonField $Envelope 'hostBindingDigest')
    $hostRecheck = Get-NormalizedHash (Get-JsonField $Envelope 'hostRecheckDigest')
    if (-not (Test-BrowserHashString $hostDigest) -or -not (Test-BrowserHashString $hostRecheck) -or
        $hostDigest -cne $hostRecheck -or
        -not (Test-JsonIntegerValue (Get-JsonField $Envelope 'hostWindowGeneration') 1 9007199254740991) -or
        -not (Test-JsonIntegerValue (Get-JsonField $Envelope 'hostRecheckWindowGeneration') 1 9007199254740991) -or
        [long](Get-JsonField $Envelope 'hostWindowGeneration') -ne [long](Get-JsonField $Envelope 'hostRecheckWindowGeneration')) {
        Fail 'PRODUCTION_PREFLIGHT_HOST_CHANGED' '生产预检返回前宿主窗口代际或绑定摘要发生变化'
    }
    # 工具内重取窗口后必须仍在前台（只比摘要相等不够）。
    $recheckForeground = Get-JsonField $Envelope 'hostRecheckForeground'
    if ($recheckForeground -isnot [bool] -or -not [bool]$recheckForeground) {
        Fail 'PRODUCTION_PREFLIGHT_NOT_FOREGROUND' '生产预检重取窗口后已不在前台'
    }
    $competitorScope = [string](Get-JsonField $Envelope 'competitorScope')
    if ($competitorScope -cne 'excluded') {
        Fail 'PRODUCTION_PREFLIGHT_SCOPE_UNVERIFIED' '生产预检竞争范围不是 excluded（unverified/unknown 不算证明）'
    }
    if (-not (Test-JsonIntegerValue (Get-JsonField $Envelope 'competitorPossibleMatch') 0 0) -or
        -not (Test-JsonIntegerValue (Get-JsonField $Envelope 'competitorMissingIndependentHistory') 0 0)) {
        Fail 'PRODUCTION_PREFLIGHT_BLOCKED' '生产预检仍存在可能匹配或缺失独立历史的竞争项'
    }
    if ($null -eq (Get-JsonField $Envelope 'competitorOutOfScopeUnopened') -or
        -not (Test-JsonIntegerValue (Get-JsonField $Envelope 'competitorOutOfScopeUnopened') 0 9007199254740991)) {
        Fail 'PRODUCTION_PREFLIGHT_ENVELOPE_INVALID' '生产预检缺少范围外未打开计数'
    }
    $blockingValue = Get-JsonField $Envelope 'blockingReasons'
    $blocking = @($blockingValue)
    if ($blocking.Count -ne 0) {
        Fail 'PRODUCTION_PREFLIGHT_BLOCKED' '生产预检仍报告阻断原因'
    }
    if ($null -ne (Get-JsonField $Envelope 'proofRefusalCode')) {
        Fail 'PRODUCTION_PREFLIGHT_BLOCKED' '生产预检仍带 proofRefusalCode'
    }
    foreach ($name in @('aBExclusive', 'productionCurrentAExclusive', 'proofSendable', 'sendable',
                        'foreground', 'profileAvailable')) {
        $value = Get-JsonField $Envelope $name
        if ($value -isnot [bool]) {
            Fail 'PRODUCTION_PREFLIGHT_ENVELOPE_INVALID' ("生产预检 " + $name + " 不是布尔")
        }
        if (-not [bool]$value) {
            switch ($name) {
                'foreground' { Fail 'PRODUCTION_PREFLIGHT_NOT_FOREGROUND' '生产预检前台条件不成立' }
                'profileAvailable' { Fail 'PRODUCTION_PREFLIGHT_PROFILE_UNAVAILABLE' '生产预检结构档案不可用' }
                'aBExclusive' { Fail 'PRODUCTION_PREFLIGHT_NOT_EXCLUSIVE' '生产预检 A/B 不排他' }
                'productionCurrentAExclusive' { Fail 'PRODUCTION_PREFLIGHT_NOT_EXCLUSIVE' '生产预检当前 A 不排他' }
                default { Fail 'PRODUCTION_PREFLIGHT_NOT_SENDABLE' ("生产预检 " + $name + "=false，零派发") }
            }
        }
    }
    return [pscustomobject]@{
        Challenge = [string](Get-JsonField $Envelope 'challenge')
        ApprovalBindingDigest = $approvalDigest
        HostBindingDigest = $hostDigest
        HostWindowGeneration = [long](Get-JsonField $Envelope 'hostWindowGeneration')
        HostObservedAtUnixMs = [long]$observed
        PackageFamily = [string](Get-JsonField $Envelope 'packageFamily')
        PackageVersion = [string](Get-JsonField $Envelope 'packageVersion')
        ProfileRuleDigest = $profileDigest
        ScopeBindingDigest = $scope
        IssuedAtUnixMs = [long]$issued
        ExpiresAtUnixMs = [long]$expires
    }
}

function Assert-HostRecheckEnvelope($Envelope, $Expected, [long]$NowUnixMs) {
    # 派发点独立复核：宿主摘要/代际必须与 envelope 相同，前台为真，观测时间
    # 落在 envelope 有效窗口内且距现在足够近（不超过 HostRecheckMaxSkewMs）。
    if (-not (Test-ExactJsonKeySet $Envelope $script:HostRecheckEnvelopeKeys)) {
        Fail 'PRODUCTION_PREFLIGHT_HOST_RECHECK_INVALID' '派发点宿主复核字段集不符（缺值/别名均拒绝）'
    }
    if ([string](Get-JsonField $Envelope 'schema') -cne $script:HostRecheckSchema) {
        Fail 'PRODUCTION_PREFLIGHT_HOST_RECHECK_INVALID' '派发点宿主复核 schema 不符'
    }
    if ([string](Get-JsonField $Envelope 'approvalMode') -cne $script:ApprovalModeReadOnly -or
        (Get-NormalizedHash (Get-JsonField $Envelope 'approvalBindingDigest')) -cne [string]$Expected.ApprovalBindingDigest) {
        Fail 'PRODUCTION_PREFLIGHT_APPROVAL_MISMATCH' '派发点宿主复核批准摘要与当次预检不符'
    }
    if ((Get-NormalizedHash (Get-JsonField $Envelope 'uiaSmokeSha256')) -cne [string]$Expected.ToolSha256) {
        Fail 'PRODUCTION_PREFLIGHT_TOOL_IDENTITY_MISMATCH' '派发点宿主复核工具摘要不是当次冻结 uia_smoke'
    }
    $hostDigest = Get-NormalizedHash (Get-JsonField $Envelope 'hostBindingDigest')
    $hostGeneration = Get-JsonField $Envelope 'hostWindowGeneration'
    if (-not (Test-BrowserHashString $hostDigest) -or
        -not (Test-JsonIntegerValue $hostGeneration 1 9007199254740991) -or
        $hostDigest -cne [string]$Expected.HostBindingDigest -or
        [long]$hostGeneration -ne [long]$Expected.HostWindowGeneration) {
        Fail 'PRODUCTION_PREFLIGHT_HOST_CHANGED' '派发点复核宿主摘要/窗口代际与预检不符'
    }
    $foreground = Get-JsonField $Envelope 'foreground'
    if ($foreground -isnot [bool] -or -not [bool]$foreground) {
        Fail 'PRODUCTION_PREFLIGHT_NOT_FOREGROUND' '派发点复核时官方 Codex 已不在前台'
    }
    $observed = Get-JsonField $Envelope 'observedAtUnixMs'
    if (-not (Test-JsonIntegerValue $observed 0 9007199254740991)) {
        Fail 'PRODUCTION_PREFLIGHT_HOST_RECHECK_INVALID' '派发点复核观测时间不是整数'
    }
    # 观测必须在 envelope 签发之后、到期之前，且距现在不超过允许时差。
    if ([long]$observed -lt [long]$Expected.HostObservedAtUnixMs -or
        [long]$observed -gt [long]$Expected.ExpiresAtUnixMs) {
        Fail 'PRODUCTION_PREFLIGHT_STALE' '派发点复核观测时间不在当次 envelope 有效窗口内'
    }
    if ($NowUnixMs -gt [long]$Expected.ExpiresAtUnixMs) {
        Fail 'PRODUCTION_PREFLIGHT_STALE' '派发点复核时 envelope 已过期'
    }
    if ([Math]::Abs($NowUnixMs - [long]$observed) -gt $script:HostRecheckMaxSkewMs) {
        Fail 'PRODUCTION_PREFLIGHT_STALE' '派发点复核观测时间距现在过久'
    }
    return [pscustomobject]@{
        HostBindingDigest = $hostDigest
        HostWindowGeneration = [long]$hostGeneration
        ObservedAtUnixMs = [long]$observed
    }
}

function Invoke-ProductionPreflightGate($Manifest, [string]$ThreadScope) {
    # 派发前预检：冻结工具 + 当次 profile-status + 当次 challenge + 显式批准。
    $tool = Assert-T3ManifestTool $Manifest
    $toolActual = Get-SafeFileSha256 $tool.Path
    if ($null -eq $toolActual -or $toolActual -cne $tool.Sha256) {
        Fail 'PRODUCTION_PREFLIGHT_TOOL_IDENTITY_MISMATCH' '冻结 uia_smoke 实际摘要与清单不符'
    }
    $manifestHash = Get-SafeFileSha256 $script:ManifestPath
    if ($null -eq $manifestHash) {
        Fail 'PRODUCTION_PREFLIGHT_IDENTITY_MISMATCH' '无法读取当次 manifest 摘要'
    }
    $buildId = [string](Get-JsonField $Manifest 'buildId')
    $sourceAggregate = [string](Get-JsonField (Get-JsonField $Manifest 'source') 'aggregate')
    $scopeDigest = Get-UiaScopeBindingDigest $ThreadScope
    $profileStatus = Get-T6W1ProfileStatus $tool.Path
    if ($null -eq $profileStatus -or (Get-JsonField $profileStatus 'available') -ne $true) {
        Fail 'PRODUCTION_PREFLIGHT_PROFILE_UNAVAILABLE' '冻结 exe 的生产结构档案不可用'
    }
    if ([string](Get-JsonField $profileStatus 'package_family') -cne $script:ExpectedTargetPackageFamily -or
        [string](Get-JsonField $profileStatus 'package_build') -cne $script:ExpectedTargetBuild) {
        Fail 'PRODUCTION_PREFLIGHT_PACKAGE_MISMATCH' '冻结 exe 装配档案的实际包族/版本与目标不符'
    }
    $profileDigest = [string](Get-JsonField $profileStatus 'rule_digest')
    if ($profileDigest -cnotmatch $script:T6W1ProfileRuleDigestPattern) {
        Fail 'PRODUCTION_PREFLIGHT_PROFILE_MISMATCH' '冻结 exe 装配档案 rule_digest 非规范'
    }
    $expectedScope = [string](Get-JsonField $profileStatus 'expected_scope_digest')
    $profileScope = [string](Get-JsonField $profileStatus 'scope_binding')
    if ($expectedScope -cnotmatch $script:T6W1Sha256Pattern -or $expectedScope -cne $scopeDigest -or
        (-not [string]::IsNullOrEmpty($profileScope) -and $profileScope -cne $scopeDigest)) {
        Fail 'PRODUCTION_PREFLIGHT_SCOPE_MISMATCH' '冻结 exe 装配档案范围与本次批准 A/B 不一致'
    }
    $challenge = New-ProductionPreflightChallenge
    $approvalDigest = Get-UiaApprovalBindingDigest $challenge $ThreadScope
    $approvalEnvironment = Get-ProductionToolEnvironment $challenge $ThreadScope
    $arguments = Get-ProductionPreflightArguments $challenge $buildId $sourceAggregate $manifestHash $scopeDigest
    $run = Invoke-ProductionPreflightProcess -Executable $tool.Path -Arguments $arguments `
        -ApprovalEnvironment $approvalEnvironment
    if (-not $run.Started) {
        Fail 'PRODUCTION_PREFLIGHT_NOT_EXECUTED' '生产预检工具未启动'
    }
    if ($run.TimedOut) {
        Fail 'PRODUCTION_PREFLIGHT_TIMEOUT' '生产预检超时（零派发）'
    }
    $expected = [pscustomobject]@{
        BuildId = $buildId
        SourceAggregate = $sourceAggregate
        ManifestSha256 = $manifestHash
        ToolSha256 = $tool.Sha256
        Challenge = $challenge
        ApprovalBindingDigest = $approvalDigest
        ScopeBindingDigest = $scopeDigest
        ProfileRuleDigest = $profileDigest
        PackageFamily = $script:ExpectedTargetPackageFamily
        PackageVersion = $script:ExpectedTargetBuild
    }
    $envelope = Read-ProductionPreflightEnvelope $run.Output
    if ([int]$run.ExitCode -ne 0) {
        # 工具可能在失败时也写出诊断 envelope；先按 envelope 判据归因，再报非零。
        $null = Assert-ProductionPreflightEnvelope $envelope $expected ([DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds())
        Fail 'PRODUCTION_PREFLIGHT_EXIT_NONZERO' ("生产预检退出码 " + $run.ExitCode)
    }
    $record = Assert-ProductionPreflightEnvelope $envelope $expected ([DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds())
    $record | Add-Member -NotePropertyName 'ToolPath' -NotePropertyValue $tool.Path -Force
    $record | Add-Member -NotePropertyName 'ToolSha256' -NotePropertyValue $tool.Sha256 -Force
    return $record
}

function Invoke-DispatchBoundaryHostRecheck($Preflight) {
    # 派发点独立短只读复核：与预检同一冻结工具、同一 challenge/范围、同一
    # 显式批准；只重取宿主凭据与前台判定。任何不符零派发。
    if ($null -eq $Preflight) {
        Fail 'PRODUCTION_PREFLIGHT_HOST_RECHECK_MISSING' '缺少生产预检记录'
    }
    $nowUnixMs = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
    if ($nowUnixMs -gt [long]$Preflight.ExpiresAtUnixMs) {
        Fail 'PRODUCTION_PREFLIGHT_STALE' '派发前 envelope 已过期'
    }
    $threadScope = [Environment]::GetEnvironmentVariable('TUVIS_CODEX_UIA_THREADS', 'Process')
    if ([string]::IsNullOrWhiteSpace($threadScope)) {
        Fail 'PRODUCTION_PREFLIGHT_APPROVAL_INVALID' '派发点复核缺少本次批准 A/B'
    }
    $approvedScope = Get-UiaScopeBindingDigest $threadScope
    if ($approvedScope -cne [string]$Preflight.ScopeBindingDigest) {
        Fail 'PRODUCTION_PREFLIGHT_SCOPE_MISMATCH' '派发点复核范围与预检不一致'
    }
    $approvalDigest = Get-UiaApprovalBindingDigest $Preflight.Challenge $threadScope
    if ($approvalDigest -cne [string]$Preflight.ApprovalBindingDigest) {
        Fail 'PRODUCTION_PREFLIGHT_APPROVAL_MISMATCH' '派发点复核批准摘要与预检不一致'
    }
    $approvalEnvironment = Get-ProductionToolEnvironment $Preflight.Challenge $threadScope
    $arguments = @(
        '--host-recheck',
        '--challenge', [string]$Preflight.Challenge,
        '--expect-scope', [string]$Preflight.ScopeBindingDigest
    )
    $run = Invoke-ProductionPreflightProcess -Executable ([string]$Preflight.ToolPath) `
        -Arguments $arguments -ApprovalEnvironment $approvalEnvironment `
        -TimeoutMs $script:HostRecheckTimeoutMs
    if (-not $run.Started) {
        Fail 'PRODUCTION_PREFLIGHT_HOST_RECHECK_NOT_EXECUTED' '派发点宿主复核工具未启动'
    }
    if ($run.TimedOut) {
        Fail 'PRODUCTION_PREFLIGHT_HOST_RECHECK_TIMEOUT' '派发点宿主复核超时（零派发）'
    }
    $envelope = Read-HostRecheckEnvelope $run.Output
    if ([int]$run.ExitCode -ne 0) {
        $null = Assert-HostRecheckEnvelope $envelope ([pscustomobject]@{
                ApprovalBindingDigest = $Preflight.ApprovalBindingDigest
                ToolSha256 = $Preflight.ToolSha256
                HostBindingDigest = $Preflight.HostBindingDigest
                HostWindowGeneration = $Preflight.HostWindowGeneration
                HostObservedAtUnixMs = $Preflight.HostObservedAtUnixMs
                ExpiresAtUnixMs = $Preflight.ExpiresAtUnixMs
            }) ([DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds())
        Fail 'PRODUCTION_PREFLIGHT_HOST_RECHECK_EXIT_NONZERO' ("派发点宿主复核退出码 " + $run.ExitCode)
    }
    return (Assert-HostRecheckEnvelope $envelope ([pscustomobject]@{
            ApprovalBindingDigest = $Preflight.ApprovalBindingDigest
            ToolSha256 = $Preflight.ToolSha256
            HostBindingDigest = $Preflight.HostBindingDigest
            HostWindowGeneration = $Preflight.HostWindowGeneration
            HostObservedAtUnixMs = $Preflight.HostObservedAtUnixMs
            ExpiresAtUnixMs = $Preflight.ExpiresAtUnixMs
        }) ([DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()))
}


function Get-T6W1Readiness {
    param([string]$ThreadScope = '')
    # 限定 T6-W1 门：读取 schema 5 证据的 t6W1* 绑定，然后在冻结工具上现跑
    # --verify-t6-w1 与 --profile-status，不信任证据里的布尔。浏览器/复审的
    # 构建、宿主 exe 与 servedAssets 绑定沿用完整门的同一套函数。
    $evidencePath = Join-Path $script:ArtifactRoot 't3-replay-evidence.json'
    $result = [ordered]@{
        ready = $false
        reason = 't6w1_evidence_missing'
        evidence = $evidencePath
    }
    if (-not (Test-Path -LiteralPath $evidencePath -PathType Leaf)) {
        return $result
    }
    try {
        $evidence = Get-Content -LiteralPath $evidencePath -Raw -Encoding UTF8 -ErrorAction Stop | ConvertFrom-Json
    } catch {
        $result.reason = 't6w1_binding_mismatch'
        return $result
    }
    if ($null -eq $evidence -or $evidence -is [array]) {
        $result.reason = 't6w1_binding_mismatch'
        return $result
    }
    $schema = Get-JsonField $evidence 'schema'
    $schemaNumber = 0
    try {
        $schemaNumber = [int]$schema
    } catch {
        $schemaNumber = 0
    }
    if ($schemaNumber -lt 5) {
        # schema 4 及更早证据没有 T6-W1 字段：如实报「T6-W1 证据缺失」。
        return $result
    }
    if ($schemaNumber -ne [int]$script:T3EvidenceSchema) {
        $result.reason = 't6w1_binding_mismatch'
        return $result
    }

    try {
        $manifest = Read-ArtifactManifest
    } catch {
        $result.reason = 't6w1_binding_mismatch'
        return $result
    }
    $manifestBuildId = [string](Get-JsonField $manifest 'buildId')
    $manifestSourceAggregate = [string](Get-JsonField (Get-JsonField $manifest 'source') 'aggregate')
    $manifestHash = Get-SafeFileSha256 $script:ManifestPath
    if ($null -eq $manifestHash) {
        $result.reason = 't6w1_binding_mismatch'
        return $result
    }
    # 证据整体绑定与完整门一致：buildId/sourceAggregate/manifestSha256。
    if ([string](Get-JsonField $evidence 'buildId') -cne $manifestBuildId) {
        $result.reason = 't6w1_binding_mismatch'
        return $result
    }
    if (-not [string]::IsNullOrWhiteSpace([string]$script:CurrentBuildId) -and
        [string](Get-JsonField $evidence 'buildId') -cne [string]$script:CurrentBuildId) {
        $result.reason = 't6w1_binding_mismatch'
        return $result
    }
    if ([string](Get-JsonField $evidence 'sourceAggregate') -cne $manifestSourceAggregate) {
        $result.reason = 't6w1_binding_mismatch'
        return $result
    }
    if (-not [string]::IsNullOrWhiteSpace([string]$script:CurrentSourceAggregate) -and
        [string](Get-JsonField $evidence 'sourceAggregate') -cne [string]$script:CurrentSourceAggregate) {
        $result.reason = 't6w1_binding_mismatch'
        return $result
    }
    if ((Get-NormalizedHash (Get-JsonField $evidence 'manifestSha256')) -cne $manifestHash) {
        $result.reason = 't6w1_binding_mismatch'
        return $result
    }
    # T6-W1 证据缺失优先于绑定错误：没有提供 T6-W1 证据文件时如实报
    # t6w1_evidence_missing，不能误报成绑定不符。
    $t6W1EvidencePath = Resolve-T3EvidencePath ([string](Get-JsonField $evidence 't6W1EvidencePath'))
    if ($null -eq $t6W1EvidencePath -or -not (Test-Path -LiteralPath $t6W1EvidencePath -PathType Leaf)) {
        return $result
    }
    # T6-W1 外部绑定：本次构建、同一 source 聚合与 manifest 摘要。
    if ([string](Get-JsonField $evidence 't6W1BuildId') -cne $manifestBuildId -or
        [string](Get-JsonField $evidence 't6W1SourceAggregate') -cne $manifestSourceAggregate -or
        (Get-NormalizedHash (Get-JsonField $evidence 't6W1ManifestSha256')) -cne $manifestHash) {
        $result.reason = 't6w1_binding_mismatch'
        return $result
    }

    # T6-W1 证据、外部 profile 与持久化报告：路径与哈希必须与证据记录一致。
    $t6W1EvidenceHash = Get-SafeFileSha256 $t6W1EvidencePath
    $recordedT6W1EvidenceHash = Get-NormalizedHash (Get-JsonField $evidence 't6W1EvidenceSha256')
    if ($null -eq $t6W1EvidenceHash) {
        return $result
    }
    if ([string]::IsNullOrWhiteSpace($recordedT6W1EvidenceHash) -or
        $recordedT6W1EvidenceHash -cne $t6W1EvidenceHash) {
        $result.reason = 't6w1_binding_mismatch'
        return $result
    }
    $t6W1ProfilePath = Resolve-T3EvidencePath ([string](Get-JsonField $evidence 't6W1ProfilePath'))
    if ($null -eq $t6W1ProfilePath -or -not (Test-Path -LiteralPath $t6W1ProfilePath -PathType Leaf)) {
        return $result
    }
    $t6W1ProfileHash = Get-SafeFileSha256 $t6W1ProfilePath
    $recordedT6W1ProfileHash = Get-NormalizedHash (Get-JsonField $evidence 't6W1ProfileSha256')
    if ($null -eq $t6W1ProfileHash) {
        return $result
    }
    if ([string]::IsNullOrWhiteSpace($recordedT6W1ProfileHash) -or
        $recordedT6W1ProfileHash -cne $t6W1ProfileHash) {
        $result.reason = 't6w1_binding_mismatch'
        return $result
    }
    $t6W1ReportPath = Resolve-T3EvidencePath ([string](Get-JsonField $evidence 't6W1ReportPath'))
    $t6W1ReportHash = Get-SafeFileSha256 $t6W1ReportPath
    $recordedT6W1ReportHash = Get-NormalizedHash (Get-JsonField $evidence 't6W1ReportSha256')
    if ($null -eq $t6W1ReportHash -or [string]::IsNullOrWhiteSpace($recordedT6W1ReportHash)) {
        $result.reason = 't6w1_binding_mismatch'
        return $result
    }
    if ($recordedT6W1ReportHash -cne $t6W1ReportHash) {
        $result.reason = 't6w1_binding_mismatch'
        return $result
    }

    # 冻结工具路径/哈希必须等于 manifest.tools 记录；证据里的工具绑定与完整门
    # 同一口径（replayTool/analysisTool 都必须指向本次 build 的固定产物）。
    try {
        $tool = Assert-T3ManifestTool $manifest
    } catch {
        $result.reason = 't6w1_binding_mismatch'
        return $result
    }
    $recordedToolPath = Resolve-T3EvidencePath ([string](Get-JsonField $evidence 'replayToolPath'))
    $recordedToolHash = Get-NormalizedHash (Get-JsonField $evidence 'replayToolSha256')
    $analysisToolPath = Resolve-T3EvidencePath ([string](Get-JsonField $evidence 'analysisToolPath'))
    $analysisToolHash = Get-NormalizedHash (Get-JsonField $evidence 'analysisToolSha256')
    if ($null -eq $recordedToolPath -or
        -not [string]::Equals($recordedToolPath, $tool.Path, [StringComparison]::OrdinalIgnoreCase) -or
        [string]::IsNullOrWhiteSpace($recordedToolHash) -or $recordedToolHash -cne $tool.Sha256 -or
        $null -eq $analysisToolPath -or
        -not [string]::Equals($analysisToolPath, $tool.Path, [StringComparison]::OrdinalIgnoreCase) -or
        [string]::IsNullOrWhiteSpace($analysisToolHash) -or $analysisToolHash -cne $tool.Sha256) {
        $result.reason = 't6w1_binding_mismatch'
        return $result
    }
    # 采集器与验证器解耦：证据同时登记“批准采集工具”与“本次验证工具”。
    # 验证工具必须等于当前 manifest 冻结工具；采集工具必须等于证据登记的
    # 批准采集工具摘要，并作为批准值传给 --verify-t6-w1 与报告逐字比对
    # （不要求等于验证器）。批准字段缺失/非规范/与采集摘要不等一律
    # t6w1_capture_tool_unapproved：批准值不能由 bundle 自证。
    $recordedVerifierToolHash = [string](Get-JsonField $evidence 't6W1VerifierToolSha256')
    $recordedCaptureToolHash = [string](Get-JsonField $evidence 't6W1CaptureToolSha256')
    if ($recordedVerifierToolHash -cnotmatch $script:T6W1Sha256Pattern -or
        $recordedVerifierToolHash -cne $tool.Sha256 -or
        $recordedCaptureToolHash -cnotmatch $script:T6W1Sha256Pattern) {
        $result.reason = 't6w1_tool_input_mismatch'
        return $result
    }
    $recordedApprovedCaptureToolHash = [string](Get-JsonField $evidence 't6W1ApprovedCaptureToolSha256')
    if ($recordedApprovedCaptureToolHash -cnotmatch $script:T6W1Sha256Pattern -or
        $recordedApprovedCaptureToolHash -cne $recordedCaptureToolHash) {
        $result.reason = 't6w1_capture_tool_unapproved'
        return $result
    }

    # 浏览器/复审绑定沿用完整门同一套校验（本次 buildId/source/manifest、
    # 实际测试宿主 exe 哈希、servedAssets 与复审逐项一致）。浏览器报告一次
    # 读取冻结字节与摘要，复审判据绑定实际解析的同一份字节。
    $browserPath = Resolve-T3EvidencePath ([string](Get-JsonField $evidence 'browserResultPath'))
    $browserSnapshot = Read-T3JsonFileSnapshot $browserPath
    $browserHash = $(if ($null -ne $browserSnapshot) { $browserSnapshot.Sha256 } else { $null })
    $recordedBrowserHash = Get-NormalizedHash (Get-JsonField $evidence 'browserResultSha256')
    if ($null -eq $browserHash -or [string]::IsNullOrWhiteSpace($recordedBrowserHash) -or
        $recordedBrowserHash -cne $browserHash) {
        $result.reason = 't6w1_binding_mismatch'
        return $result
    }
    try {
        $browserResult = $browserSnapshot.Text | ConvertFrom-Json
    } catch {
        $result.reason = 't6w1_binding_mismatch'
        return $result
    }
    if (-not (Test-T3ResultBuildBinding $browserResult $manifestBuildId $manifestSourceAggregate $manifestHash) -or
        -not (Test-T3BrowserResultAllPassed $browserResult) -or
        -not (Test-T3BrowserHostBinding $browserResult $manifest)) {
        $result.reason = 't6w1_binding_mismatch'
        return $result
    }
    $reviewPath = Resolve-T3EvidencePath ([string](Get-JsonField $evidence 'reviewResultPath'))
    $reviewHash = Get-SafeFileSha256 $reviewPath
    $recordedReviewHash = Get-NormalizedHash (Get-JsonField $evidence 'reviewResultSha256')
    if ($null -eq $reviewHash -or [string]::IsNullOrWhiteSpace($recordedReviewHash) -or
        $recordedReviewHash -cne $reviewHash) {
        $result.reason = 't6w1_binding_mismatch'
        return $result
    }
    try {
        $reviewResult = Get-Content -LiteralPath $reviewPath -Raw -Encoding UTF8 -ErrorAction Stop | ConvertFrom-Json
    } catch {
        $result.reason = 't6w1_binding_mismatch'
        return $result
    }
    if (-not (Test-T3ResultBuildBinding $reviewResult $manifestBuildId $manifestSourceAggregate $manifestHash) -or
        -not (Test-T3ReviewApproved $reviewResult) -or
        -not (Test-T3ReviewHostBinding $reviewResult $browserResult) -or
        -not (Test-T3ReviewBrowserBinding $reviewResult $browserHash)) {
        $result.reason = 't6w1_binding_mismatch'
        return $result
    }

    # 线程范围绑定：从启动器实际将传给子进程的 TUVIS_CODEX_UIA_THREADS 现算，
    # 不接受报告/证据自证。缺失/非法范围一律按绑定不符处理，不输出线程 ID。
    if ([string]::IsNullOrWhiteSpace($ThreadScope)) {
        try {
            $ThreadScope = Get-ApprovedThreadScope
        } catch {
            $result.reason = 't6w1_scope_binding_mismatch'
            return $result
        }
    }
    try {
        $expectedScopeDigest = Get-UiaScopeBindingDigest $ThreadScope
    } catch {
        $result.reason = 't6w1_scope_binding_mismatch'
        return $result
    }

    # 现跑：不信任证据里的 t6W1Ready/role/history 布尔，工具现算报告是权威源。
    try {
        $fresh = Get-T6W1Record $tool.Path $t6W1EvidencePath $t6W1ProfilePath $recordedCaptureToolHash
    } catch {
        $result.reason = Get-T6W1GateReason (Get-ThrownFailureCode $_) 't6w1_not_ready'
        return $result
    }
    $freshStatus = $fresh.Status
    # 范围绑定：证据记录、现跑报告与启动器实际范围摘要必须逐字相等；任一
    # 缺失/非规范/对调/替换都按绑定不符处理。
    $recordedScopeDigest = [string](Get-JsonField $evidence 't6W1ScopeBindingDigest')
    if ($recordedScopeDigest -cnotmatch $script:T6W1Sha256Pattern -or
        $recordedScopeDigest -cne $expectedScopeDigest -or
        $freshStatus.ScopeBindingDigest -cne $expectedScopeDigest) {
        $result.reason = 't6w1_scope_binding_mismatch'
        return $result
    }
    # 工具实际消费字节：报告哈希必须同时等于证据记录与启动器预哈希，而不是
    # 只验文件哈希后按路径重跑。
    $recordedBundleHash = [string](Get-JsonField $evidence 't6W1BundleSha256')
    if ($recordedBundleHash -cnotmatch $script:T6W1Sha256Pattern -or
        $recordedBundleHash -cne $t6W1EvidenceHash -or
        $freshStatus.BundleSha256 -cne $t6W1EvidenceHash) {
        $result.reason = 't6w1_tool_input_mismatch'
        return $result
    }
    $recordedProfileHashRaw = [string](Get-JsonField $evidence 't6W1ProfileSha256')
    if ($recordedProfileHashRaw -cnotmatch $script:T6W1Sha256Pattern -or
        $recordedProfileHashRaw -cne $t6W1ProfileHash -or
        $freshStatus.ProfileSha256 -cne $t6W1ProfileHash) {
        $result.reason = 't6w1_tool_input_mismatch'
        return $result
    }
    # 采集器与验证器解耦：报告 verifierToolSha256 必须等于当前冻结工具，
    # captureToolSha256 必须等于证据登记的批准采集批次（可不同于验证器）。
    if ($freshStatus.VerifierToolSha256 -cne $tool.Sha256 -or
        $freshStatus.CaptureToolSha256 -cne $recordedCaptureToolHash) {
        $result.reason = 't6w1_tool_input_mismatch'
        return $result
    }
    $recordedProfileSampleDigest = [string](Get-JsonField $evidence 't6W1ProfileSampleDigest')
    if ([string]::IsNullOrWhiteSpace($recordedProfileSampleDigest) -or
        $recordedProfileSampleDigest -cne $freshStatus.ProfileSampleDigest) {
        $result.reason = 't6w1_tool_input_mismatch'
        return $result
    }
    # 证据里的已证字段必须与现算结果逐项一致（防止手填 proven 或换证据）。
    $evidenceT6W1Ready = Get-JsonField $evidence 't6W1Ready'
    if ($evidenceT6W1Ready -isnot [bool] -or -not [bool]$evidenceT6W1Ready) {
        $result.reason = 't6w1_not_ready'
        return $result
    }
    if (([string](Get-JsonField $evidence 't6W1Role')).Trim().ToLowerInvariant() -cne $freshStatus.Role) {
        $result.reason = 't6w1_binding_mismatch'
        return $result
    }
    if (([string](Get-JsonField $evidence 't6W1FormalHistory')).Trim().ToLowerInvariant() -cne $freshStatus.FormalHistory) {
        $result.reason = 't6w1_binding_mismatch'
        return $result
    }
    if (([string](Get-JsonField $evidence 't6W1CompetitorScope')).Trim().ToLowerInvariant() -cne $freshStatus.CompetitorScope) {
        $result.reason = 't6w1_binding_mismatch'
        return $result
    }
    if ((Get-JsonField $evidence 't6W1CompetitorUsedAsProof') -ne $freshStatus.CompetitorUsedAsProof) {
        $result.reason = 't6w1_binding_mismatch'
        return $result
    }
    $recordedRuleDigest = [string](Get-JsonField $evidence 't6W1ProfileRuleDigest')
    if ($recordedRuleDigest -cnotmatch $script:T6W1ProfileRuleDigestPattern -or
        $recordedRuleDigest -cne $freshStatus.ProfileRuleDigest) {
        $result.reason = 't6w1_binding_mismatch'
        return $result
    }
    if ([string](Get-JsonField $evidence 't6W1PackageVersion') -cne $freshStatus.PackageVersion) {
        $result.reason = 't6w1_binding_mismatch'
        return $result
    }
    if ([string](Get-JsonField $evidence 't6W1SameWindow') -cne $freshStatus.SameWindow -or
        [string](Get-JsonField $evidence 't6W1Bracket') -cne $freshStatus.Bracket) {
        $result.reason = 't6w1_binding_mismatch'
        return $result
    }

    # 冻结 exe 实际装配的 profile：available、目标包构建版本，且 rule_digest 与
    # 现跑报告的 profileRuleDigest 逐字相等（证明装配规则与回放一致）。
    $profileStatus = Get-T6W1ProfileStatus $tool.Path
    if ($null -eq $profileStatus -or (Get-JsonField $profileStatus 'available') -ne $true) {
        $result.reason = 't6w1_profile_unavailable'
        return $result
    }
    if ([string](Get-JsonField $profileStatus 'package_build') -cne $script:ExpectedTargetBuild) {
        $result.reason = 't6w1_package_mismatch'
        return $result
    }
    $profileDigest = [string](Get-JsonField $profileStatus 'rule_digest')
    if ($profileDigest -cnotmatch $script:T6W1ProfileRuleDigestPattern -or
        $profileDigest -cne $freshStatus.ProfileRuleDigest) {
        $result.reason = 't6w1_profile_digest_mismatch'
        return $result
    }
    # 样本摘要两侧逐字相等；空值不能自证。
    $profileSampleDigest = [string](Get-JsonField $profileStatus 'sample_digest')
    if ([string]::IsNullOrWhiteSpace($profileSampleDigest) -or
        $profileSampleDigest -cne $freshStatus.ProfileSampleDigest -or
        $profileSampleDigest -cne $recordedProfileSampleDigest) {
        $result.reason = 't6w1_tool_input_mismatch'
        return $result
    }
    # 独立 --profile-status 进程没有候选启动范围：scope_binding 允许为空，
    # 编译档案常量 expected_scope_digest 必须与启动器实际子进程范围逐字相等；
    # scope_binding 非空时也必须一致（空值不以“不可用”冒充不符）。
    $profileScopeBinding = [string](Get-JsonField $profileStatus 'scope_binding')
    $profileExpectedScope = [string](Get-JsonField $profileStatus 'expected_scope_digest')
    if ($profileExpectedScope -cnotmatch $script:T6W1Sha256Pattern -or
        $profileExpectedScope -cne $expectedScopeDigest) {
        $result.reason = 't6w1_scope_binding_mismatch'
        return $result
    }
    if (-not [string]::IsNullOrEmpty($profileScopeBinding) -and
        ($profileScopeBinding -cnotmatch $script:T6W1Sha256Pattern -or
            $profileScopeBinding -cne $expectedScopeDigest)) {
        $result.reason = 't6w1_scope_binding_mismatch'
        return $result
    }

    $result.ready = $true
    $result.reason = 'ok'
    return $result
}

function Write-CheckRecord {
    # 校验记录单独存放（artifactRoot\checks\<buildId>.json），清单本身不含该
    # 记录，避免清单自哈希循环。
    param(
        [Parameter(Mandatory)]$Manifest,
        [Parameter(Mandatory)][string]$Result,
        [Parameter(Mandatory)][string]$SourceAggregate,
        [Parameter(Mandatory)][string]$ArtifactDigest,
        [string]$T6Ready = 'NO',
        [string]$T6Reason = ''
    )
    $buildId = [string](Get-JsonField $Manifest 'buildId')
    if ($buildId -cnotmatch '^[0-9a-f]{32}$') {
        Fail 'CHECK_RECORD_INVALID' '校验记录缺少有效 build ID'
    }
    # 独立产物摘要：本次 -CheckOnly 实际观测到的 exe/helper/dist-mobile/配置
    # 指纹再算一次聚合（与 source 分离，避免「清单哈希 = 清单内容」自证）。
    $manifestHash = Get-Sha256 $script:ManifestPath 'CHECK_RECORD_INVALID'
    $record = [ordered]@{
        schema = 1
        buildId = $buildId
        result = $Result
        sourceAggregate = $SourceAggregate
        manifestSha256 = $manifestHash
        artifactDigest = $ArtifactDigest
        features = $script:RequiredFeatures
        target = $script:Target
        identifier = $script:Identifier
        t6Ready = $T6Ready
        t6Reason = $T6Reason
        # P2：记录本次自检与构建实际固定的子进程环境（派生值，不含绝对路径）。
        subprocessEnvironment = [ordered]@{
            fingerprint = Get-SubprocessEnvironmentFingerprint
            selfCheckTargetDir = ('src-tauri/target/' + $script:SelfCheckTargetDirName)
            selfCheckBuildDir = ('src-tauri/target/' + $script:SelfCheckTargetDirName + '-build')
            buildTargetDir = 'src-tauri/target/win-uia-candidate-cache'
            buildBuildDir = 'src-tauri/target/win-uia-candidate-cache/build'
            testHostTargetDir = 'src-tauri/target/win-uia-test'
            testHostBuildDir = 'src-tauri/target/win-uia-test-build'
            jobs = '1'
            incremental = '0'
            profileDevDebug = '0'
            profileTestDebug = '0'
            profileDevDebugAssertions = 'true'
            profileTestDebugAssertions = 'true'
        }
        checkedAt = (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ')
    }
    [IO.Directory]::CreateDirectory($script:CheckRecordDir) | Out-Null
    $path = Join-Path $script:CheckRecordDir ($buildId + '.json')
    $json = ConvertTo-Json -InputObject $record -Depth 6
    [IO.File]::WriteAllText($path, $json, [System.Text.UTF8Encoding]::new($false))
    return $path
}

function Get-ArtifactDigest($Manifest) {
    # 独立产物摘要：按固定顺序覆盖 exe/helper、dist-mobile 与配置指纹。
    $lines = @()
    $buildId = [string](Get-JsonField $Manifest 'buildId')
    $binaryMap = Get-JsonField $Manifest 'binaries'
    foreach ($name in $script:BinaryNames) {
        $lines += ('bin:' + $name + ':' + [string](Get-JsonField $binaryMap $name))
    }
    $mobileMap = Get-JsonField $Manifest 'mobile'
    $mobileNames = @()
    if ($mobileMap -is [System.Collections.IDictionary]) {
        $mobileNames = @($mobileMap.Keys | ForEach-Object { [string]$_ } | Sort-Object)
    } else {
        $mobileNames = @($mobileMap.PSObject.Properties | ForEach-Object { [string]$_.Name } | Sort-Object)
    }
    foreach ($name in $mobileNames) {
        $lines += ('asset:' + $name + ':' + [string](Get-JsonField $mobileMap $name))
    }
    $config = Get-JsonField $Manifest 'configuration'
    $lines += ('config:overlay:' + [string](Get-JsonField $config 'overlay'))
    $lines += ('config:base:' + [string](Get-JsonField $config 'base'))
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        $bytes = $sha.ComputeHash([System.Text.Encoding]::UTF8.GetBytes(($lines -join "`n")))
    } finally {
        $sha.Dispose()
    }
    return (($bytes | ForEach-Object { $_.ToString('x2') }) -join '')
}

function Assert-VersionReadiness {
    # 端口/实例就绪的最后一步：只报告事实，不「接管」或结束其它进程。
    param(
        [Parameter(Mandatory)][string]$CandidateHome,
        [Parameter(Mandatory)][int]$CandidatePid,
        [Parameter(Mandatory)][int]$Port
    )
    $deadline = [DateTime]::UtcNow.AddMilliseconds($script:ListenReadyTimeoutMs)
    while ([DateTime]::UtcNow -lt $deadline) {
        $ownerPids = @(Get-PortOwnerProcessIds $Port)
        if ($ownerPids -contains $CandidatePid) {
            return [pscustomobject]@{ Ready = $true; OwnerPids = $ownerPids; Detail = 'same-pid-listening' }
        }
        if ($ownerPids.Count -gt 0) {
            # 别的进程占着端口：不接管、不重发，立即失败。
            return [pscustomobject]@{ Ready = $false; OwnerPids = $ownerPids; Detail = 'foreign-owner' }
        }
        Start-Sleep -Milliseconds $script:ListenReadyPollMs
    }
    return [pscustomobject]@{ Ready = $false; OwnerPids = @(); Detail = 'timeout' }
}

# ---------------------------------------------------------------- 回环自检进程


# 自检子进程的固定环境：父进程若已设置同名变量，这里必须覆盖为固定值，
# 不依赖调用方 shell 的继承。CARGO_PROFILE_*_DEBUG=0 只去调试信息（降低峰值
# 内存），不关闭 debug assertions；CARGO_TARGET_DIR 固定在工作区内的稳定专用
# 目录，跨多次 -CheckOnly 复用同一份编译缓存。
function Get-FixedCargoEnvironment([string]$TargetDir, [string]$BuildDir) {
    # 所有 cargo/测试宿主子进程共用：显式覆盖冲突父环境，调用方负责恢复。
    # debug assertions 保持 true（只去调试信息，不关断言）。
    return [ordered]@{
        'CARGO_TARGET_DIR'                     = $TargetDir
        'CARGO_BUILD_BUILD_DIR'                = $BuildDir
        'CARGO_BUILD_JOBS'                     = '1'
        'CARGO_INCREMENTAL'                    = '0'
        'CARGO_PROFILE_DEV_DEBUG'              = '0'
        'CARGO_PROFILE_TEST_DEBUG'             = '0'
        'CARGO_PROFILE_DEV_DEBUG_ASSERTIONS'   = 'true'
        'CARGO_PROFILE_TEST_DEBUG_ASSERTIONS'  = 'true'
    }
}

function Get-SelfCheckEnvironment {
    return Get-FixedCargoEnvironment `
        (Join-Path $script:TauriRoot ('target\' + $script:SelfCheckTargetDirName)) `
        (Join-Path $script:TauriRoot ('target\' + $script:SelfCheckTargetDirName + '-build'))
}

# 同指纹浏览器测试宿主（uia_candidate_e2e）的构建环境：与 UIA build/selfcheck
# 共用同一组固定资源参数，但使用独立的 target/build 目录，不混用缓存。
function Get-TestHostBuildEnvironment {
    return Get-FixedCargoEnvironment `
        (Join-Path $script:TauriRoot 'target\win-uia-test') `
        (Join-Path $script:TauriRoot 'target\win-uia-test-build')
}

# 只从固定默认命令派生；本脚本不提供参数/环境覆盖命令的入口。
# `--no-run` 必须插在 `--` 之前（其后参数属于测试二进制）；直接追加到整条
# 命令末尾会被 test harness 当成未知参数。
function Get-SelfCheckCommand([switch]$NoRun) {
    $command = $script:DefaultSelfCheckCommand
    if ($command.Contains('"')) {
        Fail 'SELFCHECK_COMMAND_INVALID' '自检命令不能包含双引号'
    }
    if ($NoRun) {
        $tail = $script:SelfCheckCommandTail
        if (-not $command.EndsWith($tail, [StringComparison]::Ordinal)) {
            Fail 'SELFCHECK_COMMAND_INVALID' "自检命令缺少固定测试参数结尾 $tail"
        }
        $command = $command.Substring(0, $command.Length - $tail.Length) + ' --no-run' + $tail
    }
    return $command
}

# 独立函数便于测试替换；实际实现用 cmd.exe 执行约定的 cargo test 命令。
# 子进程移除候选相关环境，避免宿主 shell 的候选开关污染测试进程；同时通过
# TUVIS_UIA_CANDIDATE_MANIFEST 提供清单绝对路径，并显式覆盖 CARGO_* 资源参数。
function Invoke-SelfCheckProcess {
    param(
        [Parameter(Mandatory)][string]$ManifestPath,
        [switch]$NoRun
    )
    $Command = Get-SelfCheckCommand -NoRun:$NoRun
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = 'cmd.exe'
    $psi.Arguments = '/d /s /c "' + $Command + '"'
    $psi.WorkingDirectory = $script:RepoRoot
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.CreateNoWindow = $true
    foreach ($name in @('TUVIS_HOME', 'TUVIS_WINDOWS_UIA_CANDIDATE_PORT', 'TUVIS_CODEX_UIA_SEND',
                        'TUVIS_CODEX_UIA_THREADS', 'TUVIS_CANDIDATE_ROOT', 'TUVIS_CANDIDATE_RUN_ID',
                        'TUVIS_CANDIDATE_APP', 'TUVIS_CODEX_UIA_F0_PROBE', 'TUVIS_CODEX_UIA_A_ONLY',
                        'TUVIS_WINDOWS_NATIVE_QUEUE_CANDIDATE_PORT', 'TUVIS_CODEX_NATIVE_QUEUE_SEND',
                        'TUVIS_CODEX_NATIVE_QUEUE_THREAD')) {
        [void]$psi.EnvironmentVariables.Remove($name)
    }
    $environment = Get-SelfCheckEnvironment
    foreach ($name in $environment.Keys) {
        $psi.EnvironmentVariables[[string]$name] = [string]$environment[$name]
    }
    $psi.EnvironmentVariables[$script:SelfCheckManifestEnvName] = $ManifestPath
    $process = New-Object System.Diagnostics.Process
    $process.StartInfo = $psi
    try {
        [void]$process.Start()
    } catch {
        Fail 'SELFCHECK_UNAVAILABLE' "无法启动自检进程: $($_.Exception.Message)"
    }
    $stdoutTask = $process.StandardOutput.ReadToEndAsync()
    $stderrTask = $process.StandardError.ReadToEndAsync()
    [void]$process.WaitForExit()
    $stdout = [string]$stdoutTask.Result
    $stderr = [string]$stderrTask.Result
    $lines = @()
    if (-not [string]::IsNullOrEmpty($stdout)) {
        $lines += @($stdout -split "`r?`n" | Where-Object { $_ -ne '' })
    }
    if (-not [string]::IsNullOrEmpty($stderr)) {
        $lines += @($stderr -split "`r?`n" | Where-Object { $_ -ne '' })
    }
    return [pscustomobject]@{ ExitCode = [int]$process.ExitCode; Output = $lines }
}

# 失败分类：OOM 表示「未执行」，不能记成断言失败；缺测试目标与 cargo 不可用
# 各自有明确失败码；其余编译阶段失败记 SELFCHECK_COMPILE_FAILED。
function Assert-SelfCheckExit([int]$ExitCode, $Output, [string]$Phase) {
    $text = (@($Output) -join "`n")
    if ($ExitCode -eq 0) { return }
    if ($text -match '(?i)out of memory|memory allocation of|failed to allocate|内存不足|(?<![a-z])oom(?![a-z])') {
        Fail 'SELFCHECK_NOT_EXECUTED' "自检未执行（$Phase）：进程内存不足/未完成，退出码 $ExitCode"
    }
    if ($text -match 'no test target named|could not find.*candidate_loopback_selfcheck') {
        Fail 'SELFCHECK_TEST_MISSING' 'candidate_loopback_selfcheck 测试目标不存在'
    }
    if ($text -match 'is not recognized as an internal or external command|cannot find the path') {
        Fail 'SELFCHECK_UNAVAILABLE' '自检命令不可用（cargo 或 cmd 不在 PATH）'
    }
    $firstError = @($Output | Where-Object { [string]$_ -match '(?i)error' })
    $detail = '未返回错误行'
    if ($firstError.Count -gt 0) { $detail = [string]$firstError[0] }
    if ($Phase -eq 'compile') {
        Fail 'SELFCHECK_COMPILE_FAILED' "自检编译预检退出码 ${ExitCode}: $detail"
    }
    if ($text -match '(?i)could not compile|cannot find crate') {
        Fail 'SELFCHECK_COMPILE_FAILED' "自检命令退出码 ${ExitCode}: $detail"
    }
    Fail 'SELFCHECK_COMMAND_FAILED' "自检命令退出码 ${ExitCode}: $detail"
}

function Invoke-LoopbackSelfCheck {
    param(
        [Parameter(Mandatory)]$Manifest
    )
    # 固定命令，不接受参数/环境覆盖：公开的覆盖入口会让任意成功进程冒充回环核对。
    $command = $script:DefaultSelfCheckCommand
    $compileCommand = Get-SelfCheckCommand -NoRun
    # 自检是独立集成测试目标：测试函数必须真实存在于
    # tests/candidate_loopback_selfcheck.rs，否则 `cargo test --test ... <name>
    # --exact` 会 0 passed 退出 0，不能当成功。
    if (-not (Test-Path -LiteralPath $script:SelfCheckSourcePath -PathType Leaf)) {
        Fail 'SELFCHECK_TEST_MISSING' "缺少自检源码 $($script:SelfCheckSourcePath)；-CheckOnly 不能以静态哈希通过"
    }
    $source = Get-Content -LiteralPath $script:SelfCheckSourcePath -Raw -Encoding UTF8
    $testPattern = '\bfn\s+' + [regex]::Escape($script:SelfCheckTestName) + '\b'
    if ($source -notmatch $testPattern) {
        Fail 'SELFCHECK_TEST_MISSING' "candidate_loopback_selfcheck.rs 中缺少 fn $($script:SelfCheckTestName)"
    }
    Write-Output "CHECK_SELFCHECK_COMMAND=$command"
    Write-Output "CHECK_SELFCHECK_COMPILE_COMMAND=$compileCommand"
    # 先编译预检（--no-run），再实际运行；OOM/编译失败不得冒充断言失败或沿用旧成绩。
    $compile = Invoke-SelfCheckProcess -ManifestPath $script:ManifestPath -NoRun
    foreach ($line in @($compile.Output)) {
        Write-Output ([string]$line)
    }
    Write-Output "CHECK_SELFCHECK_COMPILE_EXIT=$($compile.ExitCode)"
    Assert-SelfCheckExit -ExitCode ([int]$compile.ExitCode) -Output @($compile.Output) -Phase 'compile'
    $result = Invoke-SelfCheckProcess -ManifestPath $script:ManifestPath
    foreach ($line in @($result.Output)) {
        Write-Output ([string]$line)
    }
    Write-Output "CHECK_SELFCHECK_EXIT=$($result.ExitCode)"
    $text = (@($result.Output) -join "`n")
    Assert-SelfCheckExit -ExitCode ([int]$result.ExitCode) -Output @($result.Output) -Phase 'test'
    if ($text -notmatch [regex]::Escape($script:SelfCheckTestName)) {
        Fail 'SELFCHECK_NOT_EXECUTED' "输出中未出现测试名 $($script:SelfCheckTestName)"
    }
    if ($text -notmatch '(?m)^test result: ok\. 1 passed; 0 failed') {
        Fail 'SELFCHECK_NOT_EXECUTED' '自检没有实际执行 1 个测试（0 passed 不能视为成功）'
    }
}

# ---------------------------------------------------------------- 最后一步：派发候选进程

# 构造候选进程启动信息。独立函数让测试替身能看到最终完整子进程环境（含继承
# 项与显式移除），但不需要真正启动进程。
function New-CandidateProcessStartInfo {
    param(
        [Parameter(Mandatory)][string]$ExecutablePath,
        [string[]]$Arguments = @(),
        [Parameter(Mandatory)][System.Collections.IDictionary]$EnvironmentVariables,
        [Parameter(Mandatory)][string]$WorkingDirectory
    )
    if ($Arguments.Count -gt 0) {
        Fail 'LAUNCH_ARGUMENTS_FORBIDDEN' 'Windows UIA 候选禁止命令行参数'
    }
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $ExecutablePath
    $psi.Arguments = ''
    $psi.WorkingDirectory = $WorkingDirectory
    $psi.UseShellExecute = $false
    # 默认路径显式移除父进程可能继承的 A-only 开关（父进程设了也不能继承）；
    # 删除发生在应用覆盖表之前，只有 -T6W1 通过覆盖表重新设为精确 "1"。
    [void]$psi.EnvironmentVariables.Remove($script:T6W1AgentOnlyEnvName)
    # 其余候选开关（UIA / 原生队列 / 旧 Mac 协议）同样先移除再应用覆盖表：
    # UIA 覆盖表会重新写入精确值，NQ 覆盖表同理，两套候选的开关不会互相继承。
    foreach ($name in @(
                        'TUVIS_CODEX_UIA_SEND', 'TUVIS_CODEX_UIA_THREADS',
                        'TUVIS_WINDOWS_UIA_CANDIDATE_PORT',
                        'TUVIS_CODEX_NATIVE_QUEUE_SEND', 'TUVIS_CODEX_NATIVE_QUEUE_THREAD',
                        'TUVIS_WINDOWS_NATIVE_QUEUE_CANDIDATE_PORT')) {
        if (-not [string]::IsNullOrEmpty($name)) {
            [void]$psi.EnvironmentVariables.Remove($name)
        }
    }
    foreach ($name in $EnvironmentVariables.Keys) {
        $psi.EnvironmentVariables[[string]$name] = [string]$EnvironmentVariables[$name]
    }
    foreach ($name in @('TUVIS_CANDIDATE_ROOT', 'TUVIS_CODEX_UIA_F0_PROBE')) {
        [void]$psi.EnvironmentVariables.Remove($name)
    }
    return $psi
}

# 测试脚本替换本函数即可断言「零启动 / 只启动一次 / 参数与最终子进程环境」。
# 测试替身可以调用 New-CandidateProcessStartInfo 读取最终环境而不真正启动。
# 产品守卫拒绝任何命令行参数，因此这里不传参数。
function Start-CandidateProcess {
    param(
        [Parameter(Mandatory)][string]$ExecutablePath,
        [string[]]$Arguments = @(),
        [Parameter(Mandatory)][System.Collections.IDictionary]$EnvironmentVariables,
        [Parameter(Mandatory)][string]$WorkingDirectory
    )
    $psi = New-CandidateProcessStartInfo -ExecutablePath $ExecutablePath -Arguments $Arguments `
        -EnvironmentVariables $EnvironmentVariables -WorkingDirectory $WorkingDirectory
    try {
        $process = [System.Diagnostics.Process]::Start($psi)
    } catch {
        Fail 'LAUNCH_FAILED' "无法启动候选进程: $($_.Exception.Message)"
    }
    if ($null -eq $process) {
        Fail 'LAUNCH_FAILED' '无法启动候选进程'
    }
    return [int]$process.Id
}

# ---------------------------------------------------------------- 原生队列第一阶段候选（T4）

# 进入 NQ 模式：整体覆盖模式相关常量。只在 -NativeQueuePhase1 时调用；未传开关
# 时不调用，UIA 行为零变化。启动器一次执行只服务一个模式，函数重复调用幂等。
function Enter-NativeQueueCandidateMode {
    $script:NativeQueueMode = $true
    # 契约 §7.1：identity / 数据根 / 端口 / Cookie / 批准文件 / feature 全部独立。
    $script:Identifier = 'com.jarvis.tuvis.windows-native-queue-candidate'
    $script:OwnerMarkerName = '.tuvis-windows-native-queue-candidate-owner'
    $script:ApprovedDeviceFileName = 'codex-native-queue-approved-device'
    $script:Port = 19430
    $script:PortEnvName = 'TUVIS_WINDOWS_NATIVE_QUEUE_CANDIDATE_PORT'
    $script:InstanceMutexName = 'Global\com.jarvis.tuvis.windows-native-queue-candidate-startup'
    $script:RequiredFeatures = 'marker-helper,rust-embed/debug-embed,native-queue-phase1-candidate'
    $script:RequiredFeatureNames = @('marker-helper', 'native-queue-phase1-candidate')
    # schema 4：NQ 清单带 candidateMode，且不与 UIA schema 3 清单互通。
    $script:Schema = 4
    $script:ConfigPath = Join-Path $script:ScriptDir 'tauri.windows-native-queue-candidate.conf.json'
    $script:ArtifactRoot = Join-Path $script:TauriRoot 'target\win-native-queue-artifacts'
    $script:ManifestPath = Join-Path $script:ArtifactRoot 'artifact.json'
    $script:CheckRecordDir = Join-Path $script:ArtifactRoot 'checks'
    # T4 签收记录独立于 -CheckOnly 预检记录：预检写 checks/，签收写 records/。
    $script:SignoffRecordDir = Join-Path $script:ArtifactRoot $script:SignoffDirName
    $script:CandidateHome = Join-Path $script:ArtifactRoot 'runtime'
    # 原生队列候选不构建/冻结 uia_smoke 与 UIA 回放工具。
    $script:ExtraArtifactNames = @()
    $script:SelfCheckTestName = 'native_queue_candidate_loopback_assets_match_manifest'
    $script:SelfCheckTargetName = 'candidate_loopback_selfcheck'
    $script:SelfCheckManifestEnvName = 'TUVIS_NQ_CANDIDATE_MANIFEST'
    $script:SelfCheckTargetDirName = 'win-native-queue-selftest'
    $script:SelfCheckSourcePath = Join-Path $script:TauriRoot 'tests\candidate_loopback_selfcheck.rs'
    $script:SendEnvName = 'TUVIS_CODEX_NATIVE_QUEUE_SEND'
    $script:ThreadEnvName = 'TUVIS_CODEX_NATIVE_QUEUE_THREAD'
    $script:DefaultSelfCheckCommand = 'cargo test --manifest-path src-tauri/Cargo.toml --locked --offline --target ' +
        $script:Target + ' --features ' + $script:RequiredFeatures +
        ',candidate-selfcheck --test candidate_loopback_selfcheck ' +
        $script:SelfCheckTestName + $script:SelfCheckCommandTail
}

# NQ 根与 UIA 候选根/标记/批准文件互斥（契约 §7.1「不得与 UIA 候选混开」）。
function Assert-NativeQueueRootIsolation([string]$Root) {
    foreach ($segment in ($Root -split '[\\/]')) {
        if ($segment -ieq 'win-uia-candidate') {
            Fail 'CANDIDATE_ROOT_OVERLAPS_UIA' '原生队列候选根不得位于 UIA 候选目录（win-uia-candidate）内'
        }
    }
    if (Test-Path -LiteralPath (Join-Path $Root '.tuvis-windows-uia-candidate-owner')) {
        Fail 'CANDIDATE_ROOT_OVERLAPS_UIA' '原生队列候选根含 UIA 候选归属标记'
    }
    if (Test-Path -LiteralPath (Join-Path $Root '.tuvis\codex-uia-approved-device')) {
        Fail 'CANDIDATE_ROOT_OVERLAPS_UIA' '原生队列候选数据树含 UIA 批准设备文件'
    }
}

# Cargo.toml 特性/回调宿主/bin 静态登记。NQ 候选特性串必须显式排除 UIA 与
# e2e 宿主，防止把测试宿主或旧 UIA 能力编进候选。
function Assert-NativeQueueFeatureDeclared {
    $cargoPath = Join-Path $script:TauriRoot 'Cargo.toml'
    if (-not (Test-Path -LiteralPath $cargoPath -PathType Leaf)) {
        Fail 'NQ_FEATURES_MISSING' "缺少 Cargo.toml: $cargoPath"
    }
    $text = Get-Content -LiteralPath $cargoPath -Raw -Encoding UTF8
    foreach ($name in @('marker-helper', 'native-queue-phase1-candidate', 'native-queue-e2e')) {
        $pattern = '(?m)^\s*' + [regex]::Escape($name) + '\s*='
        if ($text -notmatch $pattern) {
            Fail 'NQ_FEATURES_MISSING' "Cargo.toml 缺少特性 $name"
        }
    }
    if ($text -notmatch '(?m)^\s*rust-embed\s*=') {
        Fail 'NQ_FEATURES_MISSING' 'Cargo.toml 缺少 rust-embed 依赖（rust-embed/debug-embed 特性依赖）'
    }
    if ($text -notmatch '(?m)^\s*tauri\s*=\s*\{[^\r\n]*\bprotocol-asset\b') {
        Fail 'NQ_FEATURES_MISSING' 'Cargo.toml 共享 tauri 依赖缺少 protocol-asset 特性（候选 assetProtocol 编译门）'
    }
    if ($text -notmatch [regex]::Escape('name = "native_queue_candidate_e2e"') -or
        $text -notmatch [regex]::Escape('src/bin/native_queue_candidate_e2e.rs') -or
        $text -notmatch [regex]::Escape('required-features = ["native-queue-e2e"]')) {
        Fail 'NQ_E2E_HOST_UNREGISTERED' 'Cargo.toml 未把 native_queue_candidate_e2e 登记为 native-queue-e2e 门控 bin'
    }
    $features = @($script:RequiredFeatures.Split(',') | ForEach-Object { $_.Trim() })
    foreach ($forbidden in @('uia-w4-candidate', 'uia-smoke', 'native-queue-e2e')) {
        if ($features -ccontains $forbidden) {
            Fail 'NQ_FEATURES_CONFLICT' "原生队列候选特性不得包含 $forbidden（候选/发行不得带 UIA 或 e2e 宿主）"
        }
    }
}

# 脚手架文件静态核对：E2E 宿主、守卫入口与 release 编译门必须真实存在。
# 缺任何一项都是 CHECK 失败，不进入回环自检。
function Assert-NativeQueueScaffoldFiles {
    $e2eBin = Join-Path $script:TauriRoot 'src\bin\native_queue_candidate_e2e.rs'
    if (-not (Test-Path -LiteralPath $e2eBin -PathType Leaf)) {
        Fail 'NQ_E2E_HOST_MISSING' "缺少原生队列回环测试宿主 $e2eBin"
    }
    $e2eSource = Get-Content -LiteralPath $e2eBin -Raw -Encoding UTF8
    $e2eHost = Join-Path $script:TauriRoot 'src\remote\native_queue_e2e_host.rs'
    if (Test-Path -LiteralPath $e2eHost -PathType Leaf) {
        $e2eSource += Get-Content -LiteralPath $e2eHost -Raw -Encoding UTF8
    }
    if ($e2eSource -notmatch [regex]::Escape('ensure_isolated_native_queue_e2e_root')) {
        Fail 'NQ_E2E_HOST_MISSING' '回环测试宿主未接入隔离根校验（ensure_isolated_native_queue_e2e_root）'
    }
    $guardPath = Join-Path $script:TauriRoot 'src\candidate_guard.rs'
    if (-not (Test-Path -LiteralPath $guardPath -PathType Leaf)) {
        Fail 'NQ_GUARD_MISSING' "缺少候选守卫 $guardPath"
    }
    $guard = Get-Content -LiteralPath $guardPath -Raw -Encoding UTF8
    foreach ($needle in @(
        'WINDOWS_NATIVE_QUEUE_IDENTIFIER',
        'verify_windows_native_queue_startup',
        'windows_native_queue_candidate_conflict',
        'native-queue-phase1-candidate 仅允许 debug')) {
        if ($guard -notmatch [regex]::Escape($needle)) {
            Fail 'NQ_GUARD_MISSING' "candidate_guard.rs 缺少 $needle"
        }
    }
    # Rust 常量、启动器与 Tauri 覆盖配置必须逐字同一 identifier。
    if ($guard -notmatch 'WINDOWS_NATIVE_QUEUE_IDENTIFIER\s*:\s*&str\s*=\s*"([^"]+)"') {
        Fail 'NQ_GUARD_MISSING' 'candidate_guard.rs 未声明 WINDOWS_NATIVE_QUEUE_IDENTIFIER 字面值'
    }
    if ($Matches[1] -cne $script:Identifier) {
        Fail 'NQ_IDENTIFIER_MISMATCH' "Rust 常量 $($Matches[1]) 与启动器/配置 identifier $($script:Identifier) 不符"
    }
}

# NQ 就绪（T4 脚手架口径）：脚手架完整、候选可启动的最后一项是守卫已接到真实
# 入口（lib.rs 监听前）。未接线时 READY=NO——静态自检通过不等于可启动，也不得
# 用 T6W1/UIA 结论代签。
function Get-NativeQueuePhase1Readiness {
    $libPath = Join-Path $script:TauriRoot 'src\lib.rs'
    if (-not (Test-Path -LiteralPath $libPath -PathType Leaf)) {
        return [pscustomobject]@{ ready = $false; reason = 'nq_startup_guard_not_wired' }
    }
    $lib = Get-Content -LiteralPath $libPath -Raw -Encoding UTF8
    if ($lib -notmatch 'candidate_guard::verify_windows_native_queue_startup\s*\(') {
        return [pscustomobject]@{ ready = $false; reason = 'nq_startup_guard_not_wired' }
    }
    # 守卫只证明隔离启动条件；候选还必须真实消费预留监听并挂载 /m。
    # 缺任何一条都不能把 NQ_PHASE1_READY 报成 YES（终审 P0：曾只查守卫）。
    if ($lib -notmatch 'serve_windows_native_queue_candidate_listener\s*\(' -or
        $lib -notmatch 'windows_native_queue_candidate_listening_port\s*\(') {
        return [pscustomobject]@{ ready = $false; reason = 'nq_listener_not_served' }
    }
    if ($lib -notmatch 'candidate_isolated_root') {
        return [pscustomobject]@{ ready = $false; reason = 'nq_log_root_not_isolated' }
    }
    if ($lib -notmatch 'if !isolated_candidate') {
        return [pscustomobject]@{ ready = $false; reason = 'nq_startup_side_effects_not_gated' }
    }
    return [pscustomobject]@{ ready = $true; reason = 'ok' }
}

# NQ 单线程批准：父进程提供单条小写 UUID，不打印、不逗号分隔。
function Get-NativeQueueApprovedThread {
    $raw = [Environment]::GetEnvironmentVariable($script:ThreadEnvName, 'Process')
    if ([string]::IsNullOrWhiteSpace($raw)) {
        Fail 'NQ_THREAD_MISSING' '未设置 TUVIS_CODEX_NATIVE_QUEUE_THREAD（单条已批准原线程，小写 UUID）'
    }
    if ($raw -cnotmatch '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$') {
        Fail 'NQ_THREAD_INVALID' 'TUVIS_CODEX_NATIVE_QUEUE_THREAD 必须是单条小写 UUID（不接受大写、逗号或多条）'
    }
    return $raw
}

# NQ 清单身份：schema 4 之外还必须有 candidateMode，且不得带 UIA 回放工具记录。
function Assert-NativeQueueManifestIdentity($Manifest) {
    if ((Get-JsonField $Manifest 'candidateMode') -cne 'native_queue_phase1') {
        Fail 'ARTIFACT_SCHEMA_MISMATCH' '清单不是原生队列 phase1 候选（candidateMode 缺失或不符）'
    }
    if ($null -ne (Get-JsonField $Manifest 'tools')) {
        Fail 'ARTIFACT_SCHEMA_MISMATCH' '原生队列候选清单不得携带 UIA 回放工具记录（tools）'
    }
}

# NQ 校验记录：checks/nq-phase1-<buildId>.json，schema tuvis.nq.phase1-check.v1。
function Write-NativeQueueCheckRecord {
    param(
        [Parameter(Mandatory)]$Manifest,
        [Parameter(Mandatory)][string]$Result,
        [Parameter(Mandatory)][string]$SourceAggregate,
        [Parameter(Mandatory)][string]$ArtifactDigest,
        [string]$Phase1Ready = 'NO',
        [string]$Phase1Reason = ''
    )
    $buildId = [string](Get-JsonField $Manifest 'buildId')
    if ($buildId -cnotmatch '^[0-9a-f]{32}$') {
        Fail 'CHECK_RECORD_INVALID' '校验记录缺少有效 build ID'
    }
    $manifestHash = Get-Sha256 $script:ManifestPath 'CHECK_RECORD_INVALID'
    $record = [ordered]@{
        schema = 'tuvis.nq.phase1-check.v1'
        candidateMode = 'native_queue_phase1'
        buildId = $buildId
        result = $Result
        sourceAggregate = $SourceAggregate
        manifestSha256 = $manifestHash
        artifactDigest = $ArtifactDigest
        features = $script:RequiredFeatures
        target = $script:Target
        identifier = $script:Identifier
        nqPhase1Ready = $Phase1Ready
        nqPhase1Reason = $Phase1Reason
        checkedAt = (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ')
    }
    [IO.Directory]::CreateDirectory($script:CheckRecordDir) | Out-Null
    $path = Join-Path $script:CheckRecordDir ('nq-phase1-' + $buildId + '.json')
    $json = ConvertTo-Json -InputObject $record -Depth 6
    [IO.File]::WriteAllText($path, $json, [System.Text.UTF8Encoding]::new($false))
    return $path
}

# -Start 前的 NQ 校验记录核对：旧 build/UIA 记录不得继承；READY=NO 也不得启动。
function Assert-NativeQueueCheckRecord($Manifest) {
    $buildId = [string](Get-JsonField $Manifest 'buildId')
    if ($buildId -cnotmatch '^[0-9a-f]{32}$') {
        Fail 'CHECK_RECORD_MISSING' '清单 build ID 无效'
    }
    $path = Join-Path $script:CheckRecordDir ('nq-phase1-' + $buildId + '.json')
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
        Fail 'CHECK_RECORD_MISSING' "缺少本次清单的 NQ 校验记录（先运行 -NativeQueuePhase1 -CheckOnly）: $buildId"
    }
    try {
        $record = Get-Content -LiteralPath $path -Raw -Encoding UTF8 -ErrorAction Stop | ConvertFrom-Json
    } catch {
        Fail 'CHECK_RECORD_INVALID' 'NQ 校验记录无法解析'
    }
    if ((Get-JsonField $record 'schema') -cne 'tuvis.nq.phase1-check.v1') {
        Fail 'CHECK_RECORD_INVALID' 'NQ 校验记录 schema 不符'
    }
    if ((Get-JsonField $record 'candidateMode') -cne 'native_queue_phase1') {
        Fail 'CHECK_RECORD_INVALID' 'NQ 校验记录 candidateMode 不符'
    }
    if ((Get-JsonField $record 'result') -cne 'PASS') {
        Fail 'CHECK_RECORD_INVALID' 'NQ 校验记录不是 PASS'
    }
    if ([string](Get-JsonField $record 'buildId') -cne $buildId) {
        Fail 'CHECK_RECORD_INVALID' 'NQ 校验记录 build ID 与清单不符'
    }
    if ([string](Get-JsonField $record 'identifier') -cne $script:Identifier) {
        Fail 'CHECK_RECORD_INVALID' 'NQ 校验记录 identifier 不符'
    }
    if ([string](Get-JsonField $record 'features') -cne $script:RequiredFeatures) {
        Fail 'CHECK_RECORD_INVALID' 'NQ 校验记录 features 不符'
    }
    $manifestHash = Get-Sha256 $script:ManifestPath 'CHECK_RECORD_INVALID'
    if ([string](Get-JsonField $record 'manifestSha256') -cne $manifestHash) {
        Fail 'CHECK_RECORD_INVALID' '清单在 NQ 自检后发生变化；重新运行 -CheckOnly'
    }
    if ([string](Get-JsonField $record 'sourceAggregate') -cne (Get-SourceFingerprint).aggregate) {
        Fail 'CHECK_RECORD_INVALID' '构建输入在 NQ 自检后发生变化；重新运行 -CheckOnly'
    }
    if ([string](Get-JsonField $record 'artifactDigest') -cne (Get-ArtifactDigest $Manifest)) {
        Fail 'CHECK_RECORD_INVALID' '候选产物在 NQ 自检后发生变化；重新运行 -CheckOnly'
    }
    if ([string](Get-JsonField $record 'nqPhase1Ready') -cne 'YES') {
        $reason = [string](Get-JsonField $record 'nqPhase1Reason')
        Fail 'NQ_PHASE1_NOT_READY' "NQ 校验记录 NQ_PHASE1_READY=$([string](Get-JsonField $record 'nqPhase1Ready'))（$reason）；零启动"
    }
}

# ---------------------------------------------------------------- T4 独立签收记录

# 签收记录的落盘路径（按 buildId 唯一）。文件名固定，避免"同名不同指纹"。
function Get-NativeQueueSignoffRecordPath([string]$BuildId) {
    if ($BuildId -cnotmatch '^[0-9a-f]{32}$') {
        Fail 'SIGNOFF_RECORD_INVALID' '无效的 build ID'
    }
    return (Join-Path $script:SignoffRecordDir ('nq-phase1-signoff-' + $BuildId + '.json'))
}

# 签收指纹：把签收记录里的关键字段按固定顺序拼成规范行，再取 SHA-256。
# 目的：事后改字段（改 buildId / 改 reviewer / 改 P1 结论 / 改时间）而不改摘要
# 会被发现。规范化规则与 E2E 证据同风格：每行 "<key>:<value>"，LF 连接，
# UTF-8 字节的 SHA-256，小写 hex。
function Get-NativeQueueSignoffFingerprint($Record) {
    $p1 = Get-JsonField $Record 'p1Conclusions'
    $p2 = Get-JsonField $Record 'p2Evidence'
    $old = Get-JsonField $Record 'oldFingerprintNotReused'
    $gates = Get-JsonField $Record 'gatesEvidence'
    $lines = @()
    $lines += ('schema:' + [string](Get-JsonField $Record 'schema'))
    $lines += ('buildId:' + [string](Get-JsonField $Record 'buildId'))
    $lines += ('sourceAggregate:' + [string](Get-JsonField $Record 'sourceAggregate'))
    $lines += ('manifestSha256:' + [string](Get-JsonField $Record 'manifestSha256'))
    $lines += ('artifactDigest:' + [string](Get-JsonField $Record 'artifactDigest'))
    $lines += ('reviewer:' + [string](Get-JsonField $Record 'reviewer'))
    $lines += ('signedAt:' + [string](Get-JsonField $Record 'signedAt'))
    foreach ($key in $script:SignoffP1Keys) {
        $lines += ('p1.' + $key + ':' + [string](Get-JsonField $p1 $key))
    }
    foreach ($key in $script:SignoffP2Keys) {
        $lines += ('p2.' + $key + ':' + [string](Get-JsonField $p2 $key))
    }
    # oldFingerprintNotReused 是对象：布尔标志 + 被声明作废的旧 buildId 列表。
    $oldFlag = [string](Get-JsonField $old 'declared')
    $oldList = Get-JsonField $old 'retiredBuildIds'
    $oldIds = @()
    if ($null -ne $oldList) {
        $oldIds = @($oldList | ForEach-Object { [string]$_ } | Sort-Object)
    }
    $lines += ('oldFingerprintNotReused.declared:' + $oldFlag)
    foreach ($id in $oldIds) {
        $lines += ('oldFingerprintNotReused.retired:' + $id)
    }
    # gatesEvidence 是九项门禁的索引：每项一行 "<gateId>:<exitCode>:<hitCount>"。
    $gateIds = @(Get-JsonFieldNames $gates | Sort-Object)
    foreach ($gateId in $gateIds) {
        $entry = Get-JsonField $gates $gateId
        $lines += ('gate.' + $gateId + ':' + [string](Get-JsonField $entry 'exitCode') +
            ':' + [string](Get-JsonField $entry 'hitCount'))
    }
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        $bytes = $sha.ComputeHash([System.Text.Encoding]::UTF8.GetBytes(($lines -join "`n")))
    } finally {
        $sha.Dispose()
    }
    return (($bytes | ForEach-Object { $_.ToString('x2') }) -join '')
}

# 取对象的键名集合（同时兼容 IDictionary 与 PSCustomObject 两种解析结果）。
function Get-JsonFieldNames($Object) {
    if ($null -eq $Object) { return @() }
    if ($Object -is [System.Collections.IDictionary]) {
        return @($Object.Keys | ForEach-Object { [string]$_ })
    }
    return @($Object.PSObject.Properties | ForEach-Object { [string]$_.Name })
}

# -Start 前的 T4 签收硬校验（位置：在 -CheckOnly 预检记录校验之后、
# Start-CandidateProcess 之前）。缺失 / 过期 / 指纹漂移一律零进程派发。
#
# 「过期」有两个维度，缺一不可：
#   ① 指纹漂移：签收记录的 buildId / sourceAggregate / artifactDigest /
#      manifestSha256 任一与当前清单现算值不符 → 签收针对的是别的产物。
#   ② 时间维度：signedAt 距今超过 $script:SignoffMaxAgeHours 上限 → 签收过期。
#      （指纹一致的签收也可能在签署很久之后仍被复用，故必须有独立的时间上限。）
function Assert-NativeQueueSignoffRecord($Manifest) {
    $buildId = [string](Get-JsonField $Manifest 'buildId')
    $path = Get-NativeQueueSignoffRecordPath $buildId
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
        Fail 'SIGNOFF_RECORD_MISSING' "缺少本次清单的 T4 独立签收记录（T4 未签收，零启动）: $path"
    }
    try {
        $record = Get-Content -LiteralPath $path -Raw -Encoding UTF8 -ErrorAction Stop | ConvertFrom-Json
    } catch {
        Fail 'SIGNOFF_RECORD_INVALID' 'T4 签收记录无法解析'
    }
    if ($null -eq $record) {
        Fail 'SIGNOFF_RECORD_INVALID' 'T4 签收记录为空'
    }
    $schema = [string](Get-JsonField $record 'schema')
    if ($schema -cnotmatch $script:SignoffSchemaPattern) {
        Fail 'SIGNOFF_RECORD_INVALID' "T4 签收记录 schema 不符（期望 $($script:SignoffSchema)）"
    }
    if ([string](Get-JsonField $record 'buildId') -cne $buildId) {
        Fail 'SIGNOFF_RECORD_STALE' 'T4 签收记录的 build ID 与当前清单不符（签收针对的是别的候选）'
    }
    if ([string](Get-JsonField $record 'candidateMode') -cne 'native_queue_phase1') {
        Fail 'SIGNOFF_RECORD_INVALID' 'T4 签收记录 candidateMode 不符'
    }
    # reviewer 必须是独立复审角色；代理/自检不得冒充 reviewer。
    $reviewer = [string](Get-JsonField $record 'reviewer')
    if ([string]::IsNullOrWhiteSpace($reviewer)) {
        Fail 'SIGNOFF_RECORD_INVALID' 'T4 签收记录缺少 reviewer'
    }
    # 三项 P1 必须逐项有结论，且结论必须是"已关闭"这一肯定表述；
    # 未关闭 / 待确认 / 空结论一律不得放行。
    $p1 = Get-JsonField $record 'p1Conclusions'
    if ($null -eq $p1) {
        Fail 'SIGNOFF_RECORD_INVALID' 'T4 签收记录缺少 p1Conclusions'
    }
    $p1Names = @(Get-JsonFieldNames $p1)
    foreach ($key in $script:SignoffP1Keys) {
        if ($p1Names -cnotcontains $key) {
            Fail 'SIGNOFF_RECORD_INVALID' "T4 签收记录缺少 P1 结论: $key"
        }
        $conclusion = [string](Get-JsonField $p1 $key)
        if ([string]::IsNullOrWhiteSpace($conclusion)) {
            Fail 'SIGNOFF_RECORD_INVALID' "T4 签收记录的 P1 结论为空: $key"
        }
        if ($conclusion -cnotmatch '(?i)\b(closed|关闭)\b') {
            Fail 'SIGNOFF_RECORD_INVALID' "T4 签收记录的 P1 未关闭: $key"
        }
    }
    # 两项 P2 必须逐项有证据索引（证据路径/引用非空即可，具体内容由 reviewer 负责）。
    $p2 = Get-JsonField $record 'p2Evidence'
    if ($null -eq $p2) {
        Fail 'SIGNOFF_RECORD_INVALID' 'T4 签收记录缺少 p2Evidence'
    }
    $p2Names = @(Get-JsonFieldNames $p2)
    foreach ($key in $script:SignoffP2Keys) {
        if ($p2Names -cnotcontains $key) {
            Fail 'SIGNOFF_RECORD_INVALID' "T4 签收记录缺少 P2 证据索引: $key"
        }
        $reference = [string](Get-JsonField $p2 $key)
        if ([string]::IsNullOrWhiteSpace($reference)) {
            Fail 'SIGNOFF_RECORD_INVALID' "T4 签收记录的 P2 证据索引为空: $key"
        }
    }
    # 旧指纹未复用声明：布尔必须为真，且必须逐字列出被作废的旧 buildId。
    # 已知必须声明作废的旧候选（全部不得用于 T5）。
    $old = Get-JsonField $record 'oldFingerprintNotReused'
    if ($null -eq $old) {
        Fail 'SIGNOFF_RECORD_INVALID' 'T4 签收记录缺少 oldFingerprintNotReused 声明'
    }
    $declared = Get-JsonField $old 'declared'
    if ($declared -isnot [bool] -or -not $declared) {
        Fail 'SIGNOFF_RECORD_INVALID' 'T4 签收记录未声明旧指纹未复用'
    }
    $retired = Get-JsonField $old 'retiredBuildIds'
    if ($null -eq $retired) {
        Fail 'SIGNOFF_RECORD_INVALID' 'T4 签收记录缺少被作废的旧 buildId 列表'
    }
    $retiredIds = @($retired | ForEach-Object { [string]$_ })
    foreach ($prefix in $script:RetiredNativeQueueBuildIdPrefixes) {
        $hit = $false
        foreach ($id in $retiredIds) {
            if ($id.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)) {
                $hit = $true
                break
            }
        }
        if (-not $hit) {
            Fail 'SIGNOFF_RECORD_INVALID' "T4 签收记录未声明作废旧候选: $prefix…"
        }
    }
    # 九项工程门禁证据索引：九项必须逐项存在，且每项退出码为 0。
    $gates = Get-JsonField $record 'gatesEvidence'
    if ($null -eq $gates) {
        Fail 'SIGNOFF_RECORD_INVALID' 'T4 签收记录缺少 gatesEvidence（九项工程门禁证据索引）'
    }
    $gateNames = @(Get-JsonFieldNames $gates)
    foreach ($gateId in $script:NativeQueueGateIds) {
        if ($gateNames -cnotcontains $gateId) {
            Fail 'SIGNOFF_RECORD_INVALID' "T4 签收记录缺少门禁证据: $gateId"
        }
        $entry = Get-JsonField $gates $gateId
        if ($null -eq $entry) {
            Fail 'SIGNOFF_RECORD_INVALID' "T4 签收记录的门禁证据为空: $gateId"
        }
        $exitCode = Get-JsonField $entry 'exitCode'
        if ($null -eq $exitCode -or [int]$exitCode -ne 0) {
            Fail 'SIGNOFF_RECORD_INVALID' "T4 签收记录的门禁未通过: $gateId（exitCode=$exitCode）"
        }
        $hitCount = Get-JsonField $entry 'hitCount'
        if ($null -eq $hitCount -or [int]$hitCount -lt 1) {
            Fail 'SIGNOFF_RECORD_INVALID' "T4 签收记录的门禁命中数为 0: $gateId"
        }
    }
    # 指纹漂移维度（①）：四项身份字段逐项比对当前清单现算值。
    $manifestHash = Get-Sha256 $script:ManifestPath 'SIGNOFF_RECORD_INVALID'
    if ([string](Get-JsonField $record 'manifestSha256') -cne $manifestHash) {
        Fail 'SIGNOFF_RECORD_STALE' '清单在 T4 签收后发生变化（manifestSha256 不符）；需重新签收'
    }
    if ([string](Get-JsonField $record 'sourceAggregate') -cne (Get-SourceFingerprint).aggregate) {
        Fail 'SIGNOFF_RECORD_STALE' '构建输入在 T4 签收后发生变化（sourceAggregate 不符）；需重新签收'
    }
    if ([string](Get-JsonField $record 'artifactDigest') -cne (Get-ArtifactDigest $Manifest)) {
        Fail 'SIGNOFF_RECORD_STALE' '候选产物在 T4 签收后发生变化（artifactDigest 不符）；需重新签收'
    }
    # 时间维度（②）：signedAt 必须可解析且在上限之内。
    $signedAtText = [string](Get-JsonField $record 'signedAt')
    $signedAt = [DateTime]::MinValue
    $parsed = [DateTime]::TryParse(
        $signedAtText,
        [Globalization.CultureInfo]::InvariantCulture,
        [Globalization.DateTimeStyles]::AdjustToUniversal -bor
            [Globalization.DateTimeStyles]::AssumeUniversal,
        [ref]$signedAt)
    if (-not $parsed) {
        Fail 'SIGNOFF_RECORD_INVALID' 'T4 签收记录的 signedAt 无法解析'
    }
    $signedAt = $signedAt.ToUniversalTime()
    $age = [DateTime]::UtcNow - $signedAt
    if ($age.TotalHours -gt $script:SignoffMaxAgeHours) {
        Fail 'SIGNOFF_RECORD_EXPIRED' ("T4 签收记录已过期（签署于 {0}，距今 {1:F1} 小时，上限 {2} 小时）；零启动" -f `
                $signedAtText, $age.TotalHours, $script:SignoffMaxAgeHours)
    }
    # 未来时间戳不接受（时钟回拨/笔误都不能当成"刚刚签收"）。
    if ($age.TotalHours -lt -1) {
        Fail 'SIGNOFF_RECORD_INVALID' 'T4 签收记录的 signedAt 晚于当前时间'
    }
    # 签收自洽性：重算 signoffFingerprint 必须与记录里的逐字相等，
    # 防止事后改字段而不改摘要。
    $expected = Get-NativeQueueSignoffFingerprint $record
    if ([string](Get-JsonField $record 'signoffFingerprint') -cne $expected) {
        Fail 'SIGNOFF_RECORD_INVALID' 'T4 签收记录的 signoffFingerprint 与内容不符（记录被事后改动）'
    }
    return $record
}

# 父进程候选环境互斥：NQ 启动时任何 UIA 开关/端口变量在场都拒绝。
function Assert-NoDualCandidateEnvironment {
    $variables = [Environment]::GetEnvironmentVariables('Process')
    foreach ($name in @($variables.Keys)) {
        $text = [string]$name
        if ($text.StartsWith('TUVIS_CODEX_UIA_', [StringComparison]::Ordinal) -or
            $text -ceq 'TUVIS_WINDOWS_UIA_CANDIDATE_PORT') {
            Fail 'DUAL_CANDIDATE_ENV_CONFLICT' "父进程含 UIA 候选环境 $text；原生队列候选拒绝与 UIA 双开"
        }
    }
}

function Invoke-NativeQueueBuildFlow {
    $script:LauncherExitCode = 1
    $previous = @{}
    $buildLease = $null
    try {
        Assert-NativeQueueFeatureDeclared
        Assert-NativeQueueScaffoldFiles
        # 构建工具任何调用之前先做候选配置纯语义校验（不依赖旧清单哈希）。
        Assert-CandidateConfigSemantics
        $sourceBefore = Get-SourceFingerprint
        $leasePath = Join-Path $script:ArtifactRoot 'build.lock'
        Assert-LocalPath $leasePath
        [IO.Directory]::CreateDirectory($script:ArtifactRoot) | Out-Null
        try {
            $buildLease = [IO.File]::Open($leasePath, [IO.FileMode]::OpenOrCreate,
                [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
        } catch [IO.IOException] {
            Fail 'BUILD_LOCKED' '无法取得本 checkout 的原生队列构建锁（可能已有构建在运行）'
        }
        $watchers = @()
        try {
            $watchers = @(Get-CimInstance Win32_Process | Where-Object { Test-CheckoutWatcher $_ $script:RepoRoot })
        } catch {
            Fail 'BUILD_PROCESS_SCAN_FAILED' '无法扫描开发监视进程'
        }
        if ($watchers.Count -gt 0) {
            Fail 'BUILD_WATCHER_RUNNING' '检测到指向本 checkout 的开发监视进程；先停止再构建'
        }
        foreach ($path in @($script:MobileDir, $script:DesktopDir, (Join-Path $script:RepoRoot 'node_modules'),
                            $script:ArtifactRoot, $script:ManifestPath, (Join-Path $script:TauriRoot 'gen\schemas'))) {
            Assert-LocalPath $path
        }
        foreach ($dir in @($script:MobileDir, $script:DesktopDir, (Join-Path $script:TauriRoot 'gen\schemas'))) {
            if (Test-Path -LiteralPath $dir) { Get-LocalFiles $dir | Out-Null }
        }
        if (-not (Test-Path -LiteralPath $script:WorkspaceTauriCli -PathType Leaf)) {
            Fail 'BUILD_TOOL_MISSING' '缺少 workspace Tauri CLI（node_modules/.bin/tauri.cmd）'
        }
        $pnpmCommand = Get-Command pnpm.cmd -CommandType Application -ErrorAction SilentlyContinue
        if ($null -eq $pnpmCommand) {
            Fail 'BUILD_TOOL_MISSING' 'pnpm.cmd 不在 PATH'
        }
        $cargoCommand = Get-Command cargo.exe -CommandType Application -ErrorAction SilentlyContinue
        if ($null -eq $cargoCommand) {
            Fail 'BUILD_TOOL_MISSING' 'cargo.exe 不在 PATH'
        }
        $buildId = [Guid]::NewGuid().ToString('N')
        # 契约 §7.1 专用 Cargo 目标目录；成品目录仍按 buildId 独立冻结。
        $cacheTarget = Join-Path $script:TauriRoot 'target\win-native-queue-candidate'
        $buildTarget = Join-Path $script:ArtifactRoot $buildId
        try {
            [IO.Directory]::CreateDirectory($cacheTarget) | Out-Null
        } catch {
            Fail 'BUILD_CACHE_UNAVAILABLE' "无法创建原生队列编译缓存目录: $($_.Exception.Message)"
        }
        Assert-LocalPath $cacheTarget
        $buildEnvironment = @{
            CARGO_TARGET_DIR = $cacheTarget
            CARGO_BUILD_BUILD_DIR = (Join-Path $cacheTarget 'build')
            CARGO_BUILD_JOBS = '1'
            CARGO_INCREMENTAL = '0'
            CARGO_PROFILE_DEV_DEBUG = '0'
            CARGO_PROFILE_TEST_DEBUG = '0'
            TAURI_CONFIG = $null
        }
        Push-Location -LiteralPath $script:RepoRoot
        try {
            foreach ($name in $buildEnvironment.Keys) {
                $previous[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
                [Environment]::SetEnvironmentVariable($name, $buildEnvironment[$name], 'Process')
            }
            Write-Output 'BUILD_STEP=mobile'
            & $pnpmCommand.Source build:mobile
            if ($LASTEXITCODE -ne 0) {
                Fail 'BUILD_MOBILE_FAILED' "pnpm build:mobile 退出 $LASTEXITCODE"
            }
            $mobileHashes = Get-MobileHashes
            Write-Output 'BUILD_STEP=helpers'
            & $cargoCommand.Source build --locked --offline --manifest-path (Join-Path $script:TauriRoot 'Cargo.toml') `
                --target $script:Target -j 1 --features $script:RequiredFeatures `
                --bin tuvis-marker --bin tuvis-hook-listener
            if ($LASTEXITCODE -ne 0) {
                Fail 'BUILD_HELPERS_FAILED' "helper 构建退出 $LASTEXITCODE"
            }
            Write-Output 'BUILD_STEP=candidate'
            & $pnpmCommand.Source exec tauri build --debug --no-bundle --config $script:ConfigPath `
                --target $script:Target --features $script:RequiredFeatures -- --locked --offline
            if ($LASTEXITCODE -ne 0) {
                Fail 'BUILD_CANDIDATE_FAILED' "原生队列候选构建退出 $LASTEXITCODE"
            }
            Assert-HashMapsEqual $mobileHashes (Get-MobileHashes) 'BUILD_MOBILE_DRIFT' '编译期间 dist-mobile'
            $sourceAfter = Get-SourceFingerprint
            Assert-SourceFingerprintUnchanged $sourceBefore $sourceAfter
            [void](Copy-FrozenBuildProducts $cacheTarget $buildTarget)
            $root = Initialize-CandidateRoot
            $manifest = [ordered]@{
                schema = $script:Schema
                candidateMode = 'native_queue_phase1'
                identifier = $script:Identifier
                target = $script:Target
                proposedPort = $script:Port
                buildId = $buildId
                features = $script:RequiredFeatures
                buildConfig = Get-BuildConfigFingerprint
                configuration = [ordered]@{
                    overlay = Get-Sha256 $script:ConfigPath 'ARTIFACT_CONFIG_MISMATCH'
                    base = Get-Sha256 $script:BaseConfigPath 'ARTIFACT_CONFIG_MISMATCH'
                    launcher = Get-Sha256 $script:LauncherPath 'ARTIFACT_CONFIG_MISMATCH'
                }
                binaries = Get-BinaryHashMap $buildId
                mobile = $mobileHashes
                source = $sourceAfter
            }
            $stagedManifest = Join-Path $buildTarget 'artifact.json'
            $json = ConvertTo-Json -InputObject $manifest -Depth 8
            [IO.File]::WriteAllText($stagedManifest, $json, [System.Text.UTF8Encoding]::new($false))
            if (Test-Path -LiteralPath $script:ManifestPath) {
                $backupManifest = Join-Path $buildTarget 'previous-artifact.json'
                [IO.File]::Replace($stagedManifest, $script:ManifestPath, $backupManifest)
            } else {
                [IO.File]::Move($stagedManifest, $script:ManifestPath)
            }
            Write-ArtifactSummary $manifest $root
            Write-Output 'BUILD_RESULT=PASS'
            $script:LauncherExitCode = 0
        } finally {
            Pop-Location
        }
    } catch {
        Write-FlowFailure 'BUILD' $_
    } finally {
        foreach ($name in $previous.Keys) {
            [Environment]::SetEnvironmentVariable($name, $previous[$name], 'Process')
        }
        if ($null -ne $buildLease) { $buildLease.Dispose() }
    }
}

function Invoke-NativeQueueCheckOnlyFlow {
    $script:LauncherExitCode = 1
    try {
        Write-Output 'CHECK_STEP=artifact-manifest'
        $manifest = Read-ArtifactManifest
        Assert-NativeQueueManifestIdentity $manifest
        $script:CurrentBuildId = [string](Get-JsonField $manifest 'buildId')
        Write-Output "CHECK_ARTIFACT_MANIFEST=PASS buildId=$($script:CurrentBuildId)"
        Write-Output 'CHECK_STEP=features'
        Assert-FeatureFingerprint $manifest
        Assert-NativeQueueFeatureDeclared
        Write-Output "CHECK_FEATURES=PASS features=$($script:RequiredFeatures)"
        Write-Output 'CHECK_STEP=build-config'
        Assert-BuildConfigFingerprint $manifest
        Write-Output 'CHECK_BUILD_CONFIG=PASS'
        Write-Output 'CHECK_STEP=configuration'
        Assert-CandidateConfiguration $manifest
        Write-Output 'CHECK_CONFIGURATION=PASS'
        Write-Output 'CHECK_STEP=binaries'
        $expectedBinaries = Get-JsonField $manifest 'binaries'
        $actualBinaries = Get-BinaryHashMap $script:CurrentBuildId
        Assert-HashMapsEqual $expectedBinaries $actualBinaries 'ARTIFACT_BINARY_MISMATCH' '原生队列候选可执行文件'
        Write-Output 'CHECK_BINARIES=PASS'
        Write-Output 'CHECK_STEP=mobile'
        $expectedMobile = Get-JsonField $manifest 'mobile'
        $actualMobile = Get-MobileHashes
        Assert-HashMapsEqual $expectedMobile $actualMobile 'ARTIFACT_MOBILE_MISMATCH' 'dist-mobile 资源'
        Write-Output 'CHECK_MOBILE=PASS'
        Write-Output 'CHECK_STEP=build-inputs'
        $actualSource = Get-SourceFingerprint
        Assert-RequiredBuildInputsCovered $actualSource
        Write-Output 'CHECK_BUILD_INPUTS=PASS'
        Write-Output 'CHECK_STEP=source'
        Assert-SourceFingerprint $manifest
        $sourceAggregate = [string]$actualSource.aggregate
        $script:CurrentSourceAggregate = $sourceAggregate
        Write-Output "CHECK_SOURCE=PASS aggregate=$sourceAggregate"
        Write-Output 'CHECK_STEP=scaffold'
        Assert-NativeQueueScaffoldFiles
        Write-Output 'CHECK_SCAFFOLD=PASS'
        Write-Output 'CHECK_STEP=candidate-root'
        $root = Assert-CandidateRoot -Root $script:CandidateHome -DailyHome (Get-DailyHomeDirectory)
        Write-Output "CHECK_CANDIDATE_ROOT=PASS root=$root"
        Write-Output 'CHECK_STEP=instance'
        if (Test-CandidateInstanceRunning) {
            Fail 'CANDIDATE_INSTANCE_RUNNING' '已有原生队列候选实例持有启动互斥体'
        }
        Write-Output 'CHECK_INSTANCE=PASS'
        Write-Output 'CHECK_STEP=port'
        $ownerPids = @(Get-PortOwnerProcessIds $script:Port)
        if ($ownerPids.Count -gt 0) {
            Fail 'CANDIDATE_PORT_OCCUPIED' "端口 $($script:Port) 已被 PID $($ownerPids -join ',') 占用"
        }
        Write-Output 'CHECK_PORT=PASS'
        Write-Output 'CHECK_STEP=loopback-selfcheck'
        Invoke-LoopbackSelfCheck -Manifest $manifest
        Write-Output 'CHECK_LOOPBACK_SELFCHECK=PASS'
        Write-Output 'CHECK_STEP=nq-phase1-readiness'
        # 与工程自检分开报告：自检 PASS 不代表守卫已接线/可启动。
        $phase1 = Get-NativeQueuePhase1Readiness
        $artifactDigest = Get-ArtifactDigest $manifest
        $recordPath = Write-NativeQueueCheckRecord -Manifest $manifest -Result 'PASS' `
            -SourceAggregate $sourceAggregate -ArtifactDigest $artifactDigest `
            -Phase1Ready ($(if ($phase1.ready) { 'YES' } else { 'NO' })) -Phase1Reason $phase1.reason
        Write-Output "NQ_CHECK_RECORD=$recordPath"
        Write-Output "CHECK_ARTIFACT_DIGEST=$artifactDigest"
        Write-Output 'CHECK_RESULT=PASS'
        Write-Output 'CHECKONLY_RESULT=PASS'
        Write-Output "NQ_CANDIDATE_IDENTIFIER=$($script:Identifier)"
        Write-Output "NQ_CANDIDATE_FEATURES=$($script:RequiredFeatures)"
        Write-Output "NQ_CANDIDATE_HOME=$root"
        Write-Output "NQ_CANDIDATE_PORT=$($script:Port)"
        Write-Output "NQ_PHASE1_READY=$(if ($phase1.ready) { 'YES' } else { 'NO' })"
        Write-Output "NQ_PHASE1_REASON=$($phase1.reason)"
        # 明确口径：预检 ≠ 签收。READY=YES 只说明静态清单 + 回环自检通过，
        # 启动仍需 reviewer 独立写的 T4 签收记录。
        Write-Output 'NQ_PHASE1_READY_SCOPE=precheck-only-not-t4-signoff'
        Write-Output "NQ_SIGNOFF_RECORD_EXPECTED=$(Get-NativeQueueSignoffRecordPath $script:CurrentBuildId)"
        $script:LauncherExitCode = 0
    } catch {
        Write-FlowFailure 'CHECK' $_
        Write-Output 'CHECKONLY_RESULT=FAIL'
        Write-Output 'NQ_PHASE1_READY=NO'
        Write-Output ('NQ_PHASE1_REASON=' + $(if ([string]::IsNullOrWhiteSpace($script:LastFailureCode)) { 'checkonly_failed' } else { $script:LastFailureCode }))
    }
}

# =============================================================================
# M2 Task 5 · Windows Codex Native Dev 专用启动（`-CodexNativeDev`）
# =============================================================================
#
# **与 M1（`-NativeQueuePhase1`）完全隔离**：本节不调用 `Invoke-NativeQueueStartFlow`、
# 不读 M1 的 T4 签收记录、不复用 M1 的 T4 签收文件作为 M2 批准、不改/跳过 M1 签收。
# 两侧只共用「通用工具函数」（路径/哈希/进程派发/失败码），不共用任何**候选语义**：
# identifier、数据根、端口、Cookie、批准文件、feature、构建产物目录全部独立。
#
# 契约（设计 §5「显式入口先行」）：
# * 专用配置 `scripts/tauri.windows-codex-native-dev.conf.json`；
# * identifier `com.jarvis.tuvis.windows-codex-native-dev`；
# * **独立 CARGO_TARGET_DIR**（不共用 M1 frozen 产物，也不借普通 Tauri devUrl）；
# * 先生成 mobile 资产，再 `tauri build --debug --no-bundle --config <专用配置>
#   --features windows-codex-native-dev`，由 Rust 守卫校验后启动**同一 PE**；
# * **明确没有桌面 HMR**（受控桌面/mobile 静态快照）；
# * 子进程环境**显式剔除**日用/其它候选覆盖、隧道与探测启动参数；
# * 报错只报**步骤与 reason**，不泄漏批准 ID、Cookie、票据或正文；
# * 缺 profile、缺参数、未批准、错根或 reader 未通过均**非零退出**；
# * **端口冲突不杀、不接管、不换端口**。
# 专用 dev 的**运行态标志**：与 param `$CodexNativeDev` 不同名。
# 曾用 `$script:CodexNativeDev = $false`，它与同名 param 冲突——加载到这里
# 就把参数值覆盖成 false，导致 `-CodexNativeDev` 永远被当成未请求（2026-12-10 实测）。
$script:CodexNativeDevActive = $false
$script:DevIdentifier = 'com.jarvis.tuvis.windows-codex-native-dev'
$script:DevConfigPath = Join-Path $script:ScriptDir 'tauri.windows-codex-native-dev.conf.json'
$script:DevFeature = 'windows-codex-native-dev'
$script:DevTarget = 'x86_64-pc-windows-msvc'
$script:DevArtifactRoot = Join-Path $script:TauriRoot 'target\win-codex-native-dev-artifacts'
$script:DevRuntimeRootName = 'CodexNativeDev'
$script:DevFixedPort = 19431

# 进入专用 dev 模式：只覆盖本节自己的常量，**不触碰** M1/UIA 的模式变量。
function Enter-CodexNativeDevMode {
    $script:CodexNativeDevActive = $true
}

# 专用 profile 的固定路径：`%LOCALAPPDATA%\Tuvis\CodexNativeDev\profile.json`。
# 只从 `%LOCALAPPDATA%` 派生——不跟随当前目录、不读仓库、不从环境开关获取。
function Get-CodexNativeDevProfilePath {
    $base = [Environment]::GetEnvironmentVariable('LOCALAPPDATA', 'Process')
    if ([string]::IsNullOrEmpty($base)) {
        Fail 'DEV_PROFILE_NO_LOCALAPPDATA' '缺少 %LOCALAPPDATA%，无法定位专用 profile'
    }
    return Join-Path (Join-Path (Join-Path $base 'Tuvis') 'CodexNativeDev') 'profile.json'
}

# 专用运行根：`%LOCALAPPDATA%\Tuvis\CodexNativeDev\runtime`。
function Get-CodexNativeDevRuntimeRoot {
    $base = [Environment]::GetEnvironmentVariable('LOCALAPPDATA', 'Process')
    if ([string]::IsNullOrEmpty($base)) {
        Fail 'DEV_PROFILE_NO_LOCALAPPDATA' '缺少 %LOCALAPPDATA%，无法定位专用运行根'
    }
    return Join-Path (Join-Path (Join-Path $base 'Tuvis') 'CodexNativeDev') 'runtime'
}

# profile 存在性**只读**判定：真不存在 vs 存在（含不可读）。
# 「存在但不可读」是**已声明的失败**，绝不折成「没有 profile」。
function Test-CodexNativeDevProfilePresent {
    $path = Get-CodexNativeDevProfilePath
    if (-not (Test-Path -LiteralPath $path)) {
        return $false
    }
    return $true
}

# 专用 dev 端口占用检查：**不杀、不接管、不换端口**（只报告占用者 PID）。
function Assert-CodexNativeDevPortFree {
    $ownerPids = @(Get-PortOwnerProcessIds $script:DevFixedPort)
    if ($ownerPids.Count -gt 0) {
        Fail 'DEV_PORT_OCCUPIED' "端口 $($script:DevFixedPort) 已被占用；专用 dev 不杀进程、不接管、不换端口"
    }
}

# 父进程环境洁净度：任何日用/其它候选覆盖、隧道与探测启动参数在场都拒绝。
# 专用 dev 是**独占形态**——不得继承任何别的候选开关或探测参数。
function Assert-CodexNativeDevInheritedEnvironmentClean {
    $variables = [Environment]::GetEnvironmentVariables('Process')
    foreach ($name in @($variables.Keys)) {
        $text = [string]$name
        if (-not $text.StartsWith('TUVIS_', [StringComparison]::Ordinal)) {
            continue
        }
        # 其它候选的开关/端口/作用域、隧道与探测参数、旧 Mac 协议根：全部拒绝继承。
        if ($text.StartsWith('TUVIS_CODEX_UIA_', [StringComparison]::Ordinal) -or
            $text -ceq 'TUVIS_WINDOWS_UIA_CANDIDATE_PORT' -or
            $text -ceq 'TUVIS_CODEX_NATIVE_QUEUE_SEND' -or
            $text -ceq 'TUVIS_CODEX_NATIVE_QUEUE_THREAD' -or
            $text -ceq 'TUVIS_WINDOWS_NATIVE_QUEUE_CANDIDATE_PORT' -or
            $text -ceq 'TUVIS_CANDIDATE_ROOT' -or
            $text -ceq 'TUVIS_CANDIDATE_RUN_ID' -or
            $text -ceq 'TUVIS_CANDIDATE_APP' -or
            $text -ceq 'TUVIS_CODEX_UIA_F0_PROBE' -or
            $text -ceq 'TUVIS_DSH_STATE_DIR' -or
            $text -ceq 'TUVIS_DEBUG_PROBE' -or
            $text -ceq 'TUVIS_NQ_E2E_PORT' -or
            $text -ceq 'TUVIS_UIA_E2E_PORT') {
            Fail 'DEV_INHERITED_ENV_CONFLICT' "父进程含其它形态的启动参数 $text；专用 dev 拒绝继承"
        }
    }
}

# 专用 dev 的子进程环境构造：只保留白名单，**显式剔除**其它候选/隧道/探测参数。
# 与 M1 的 `New-CandidateProcessStartInfo` **分开**——本函数不共享 M1 的覆盖表语义。
function New-CodexNativeDevProcessStartInfo {
    param(
        [Parameter(Mandatory)][string]$ExecutablePath,
        [Parameter(Mandatory)][System.Collections.IDictionary]$EnvironmentVariables,
        [Parameter(Mandatory)][string]$WorkingDirectory
    )
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $ExecutablePath
    $psi.Arguments = ''
    $psi.WorkingDirectory = $WorkingDirectory
    $psi.UseShellExecute = $false
    # 显式剔除：日用/其它候选覆盖、隧道与探测启动参数（**逐个列出**，不靠前缀猜测）。
    foreach ($name in @(
            'TUVIS_CODEX_UIA_SEND', 'TUVIS_CODEX_UIA_THREADS', 'TUVIS_CODEX_UIA_A_ONLY',
            'TUVIS_CODEX_UIA_F0_PROBE', 'TUVIS_CODEX_UIA_READ_PROBE',
            'TUVIS_CODEX_UIA_APPROVAL_MODE', 'TUVIS_CODEX_UIA_APPROVAL_CHALLENGE',
            'TUVIS_CODEX_UIA_APPROVAL_THREADS',
            'TUVIS_WINDOWS_UIA_CANDIDATE_PORT',
            'TUVIS_CODEX_NATIVE_QUEUE_SEND', 'TUVIS_CODEX_NATIVE_QUEUE_THREAD',
            'TUVIS_WINDOWS_NATIVE_QUEUE_CANDIDATE_PORT',
            'TUVIS_CANDIDATE_ROOT', 'TUVIS_CANDIDATE_RUN_ID', 'TUVIS_CANDIDATE_APP',
            'TUVIS_CANDIDATE_READ_ROOT', 'TUVIS_CANDIDATE_READ_PROJECTS',
            'TUVIS_CANDIDATE_READ_SESSIONS',
            'TUVIS_DSH_STATE_DIR', 'TUVIS_DEBUG_PROBE',
            'TUVIS_NQ_E2E_PORT', 'TUVIS_UIA_E2E_PORT', 'TUVIS_UIA_CANDIDATE_MANIFEST',
            'TUVIS_NQ_CANDIDATE_MANIFEST')) {
        [void]$psi.EnvironmentVariables.Remove($name)
    }
    foreach ($name in $EnvironmentVariables.Keys) {
        $psi.EnvironmentVariables[[string]$name] = [string]$EnvironmentVariables[$name]
    }
    return $psi
}

# 专用 dev 的 Cargo 目标目录：**独立**于 M1 frozen 产物与普通 dev 缓存。
function Get-CodexNativeDevCargoTargetDir {
    return Join-Path $script:DevArtifactRoot 'cargo-target'
}

# 专用 dev 的唯一启动流程：构建 → 守卫校验 → 启动同一 PE。
#
# **不实跑 `-Start`** 的前提下，本函数只提供可被测试替身替换的**步骤序列**：
# 每一步都以 `Write-Output 'STEP=...'` 标注，只报**步骤与 reason**。
function Invoke-CodexNativeDevFlow {
    $script:LauncherExitCode = 1
    try {
        Write-Output 'DEV_STEP=profile'
        if (-not (Test-CodexNativeDevProfilePresent)) {
            # 显式入口缺 profile = **已请求启动但没有配置** ⇒ 非零退出。
            Fail 'DEV_PROFILE_ABSENT' '缺少专用 profile（显式入口要求 profile 已存在且 enabled）'
        }
        Write-Output 'DEV_PROFILE=PRESENT'
        Write-Output 'DEV_STEP=inherited-environment'
        Assert-CodexNativeDevInheritedEnvironmentClean
        Write-Output 'DEV_INHERITED_ENVIRONMENT=PASS'
        Write-Output 'DEV_STEP=mobile-assets'
        # 先生成 mobile 资产：专用形态是**静态快照**（没有桌面 HMR），
        # `/m` 移动端页来自这里的嵌入产物，不借普通 Tauri devUrl。
        Invoke-CodexNativeDevMobileBuild
        Write-Output 'DEV_MOBILE_ASSETS=PASS'
        Write-Output 'DEV_STEP=build'
        $exe = Invoke-CodexNativeDevBuild
        Write-Output 'DEV_BUILD=PASS'
        Write-Output 'DEV_STEP=port'
        # 端口冲突不杀、不接管、不换端口。
        Assert-CodexNativeDevPortFree
        Write-Output 'DEV_PORT=PASS'
        Write-Output 'DEV_STEP=dispatch'
        $runtimeRoot = Get-CodexNativeDevRuntimeRoot
        $launchEnvironment = [ordered]@{
            # 专用形态只带**专用根**这一个启动参数；Cookie 名与 A 由 profile 决定，
            # 不经环境变量传递（profile 是唯一来源）。
            TUVIS_HOME = $runtimeRoot
        }
        $launchPid = Start-CodexNativeDevProcess -ExecutablePath $exe -EnvironmentVariables $launchEnvironment `
            -WorkingDirectory $script:RepoRoot
        Write-Output "DEV_DISPATCHED_PID=$launchPid"
        Write-Output 'DEV_DISPATCH_STATE=dispatched'
        Write-Output "DEV_CANDIDATE_HOME=$runtimeRoot"
        Write-Output "DEV_CANDIDATE_PORT=$($script:DevFixedPort)"
        Write-Output 'DEV_RESULT=DISPATCHED'
        $script:LauncherExitCode = 0
    } catch {
        Write-FlowFailure 'DEV' $_
    }
}

# 生成 mobile 资产（专用形态的静态快照来源）。
function Invoke-CodexNativeDevMobileBuild {
    Push-Location $script:RepoRoot
    try {
        & pnpm build:mobile
        if ($LASTEXITCODE -ne 0) {
            Fail 'DEV_MOBILE_BUILD_FAILED' "pnpm build:mobile 失败（exitCode=$LASTEXITCODE）"
        }
    } finally {
        Pop-Location
    }
}

# 构建专用 dev PE（同一 PE 稍后被守卫校验后启动）。
function Invoke-CodexNativeDevBuild {
    $targetDir = Get-CodexNativeDevCargoTargetDir
    [IO.Directory]::CreateDirectory($targetDir) | Out-Null
    $env:CARGO_TARGET_DIR = $targetDir
    Push-Location $script:RepoRoot
    try {
        # 构建输出必须走 host 流，不能落进函数返回值——否则调用方拿到的
        # `$exe` 会变成「构建日志 + 路径」的数组，后续 `-ExecutablePath`
        # 参数转换失败（2026-12-10 实测：`无法处理对参数 ExecutablePath 的参数转换`）。
        & pnpm exec tauri build --debug --no-bundle --config $script:DevConfigPath --features $script:DevFeature |
            ForEach-Object { Write-Host $_ }
        if ($LASTEXITCODE -ne 0) {
            Fail 'DEV_BUILD_FAILED' "专用 dev 构建失败（exitCode=$LASTEXITCODE）"
        }
    } finally {
        Pop-Location
        Remove-Item Env:CARGO_TARGET_DIR -ErrorAction SilentlyContinue
    }
    # `tauri build` 的产物布局取决于是否传 `--target`：
    #   * 带 triple → `<cargo-target>/<triple>/debug/tuvis.exe`
    #   * 不带（本脚本就是这样）→ `<cargo-target>/debug/tuvis.exe`
    # 曾只按带 triple 的布局找，构建成功后仍报 `DEV_BINARY_MISSING`
    # （2026-12-10 实测：12 分钟编译成功，产物在无 triple 那一层）。
    $exeWithTriple = Join-Path (Join-Path (Join-Path $targetDir $script:DevTarget) 'debug') 'tuvis.exe'
    $exeNoTriple = Join-Path (Join-Path $targetDir 'debug') 'tuvis.exe'
    if (Test-Path -LiteralPath $exeWithTriple -PathType Leaf) {
        $exe = $exeWithTriple
    } elseif (Test-Path -LiteralPath $exeNoTriple -PathType Leaf) {
        $exe = $exeNoTriple
    } else {
        Fail 'DEV_BINARY_MISSING' ("专用 dev 产物不存在（试过 " + $exeWithTriple + " 与 " + $exeNoTriple + "）")
    }
    return $exe
}

# 启动专用 dev 进程（与 M1 的 `Start-CandidateProcess` **分开**：不同环境语义）。
function Start-CodexNativeDevProcess {
    param(
        [Parameter(Mandatory)][string]$ExecutablePath,
        [Parameter(Mandatory)][System.Collections.IDictionary]$EnvironmentVariables,
        [Parameter(Mandatory)][string]$WorkingDirectory
    )
    $psi = New-CodexNativeDevProcessStartInfo -ExecutablePath $ExecutablePath `
        -EnvironmentVariables $EnvironmentVariables -WorkingDirectory $WorkingDirectory
    try {
        $process = [System.Diagnostics.Process]::Start($psi)
    } catch {
        Fail 'DEV_LAUNCH_FAILED' "无法启动专用 dev 进程: $($_.Exception.Message)"
    }
    if ($null -eq $process) {
        Fail 'DEV_LAUNCH_FAILED' '无法启动专用 dev 进程'
    }
    return [int]$process.Id
}

function Invoke-NativeQueueStartFlow {
    $script:LauncherExitCode = 1
    try {
        Write-Output 'START_STEP=frozen-artifact'
        $manifest = Test-ArtifactStatic
        Assert-NativeQueueManifestIdentity $manifest
        Assert-NativeQueueFeatureDeclared
        Assert-NativeQueueScaffoldFiles
        $script:CurrentBuildId = [string](Get-JsonField $manifest 'buildId')
        $script:CurrentSourceAggregate = [string](Get-JsonField (Get-JsonField $manifest 'source') 'aggregate')
        Write-Output 'START_FROZEN_ARTIFACT=PASS'
        Write-Output 'START_STEP=candidate-root'
        $root = Initialize-CandidateRoot
        Write-Output "START_CANDIDATE_ROOT=PASS root=$root"
        Write-Output 'START_STEP=approved-device-state'
        $deviceState = Assert-ApprovedDeviceState $root
        Write-Output "START_APPROVED_DEVICE_STATE=$deviceState"
        Write-Output 'START_STEP=nq-thread'
        $thread = Get-NativeQueueApprovedThread
        Write-Output 'START_NQ_THREAD=PASS count=1'
        Write-Output 'START_STEP=inherited-environment'
        $legacyRoot = [Environment]::GetEnvironmentVariable('TUVIS_CANDIDATE_ROOT', 'Process')
        if (-not [string]::IsNullOrEmpty($legacyRoot)) {
            Fail 'LEGACY_CANDIDATE_ROOT_INHERITED' '当前环境含 TUVIS_CANDIDATE_ROOT（旧 Mac 协议），拒绝启动'
        }
        $f0Probe = [Environment]::GetEnvironmentVariable('TUVIS_CODEX_UIA_F0_PROBE', 'Process')
        if (-not [string]::IsNullOrEmpty($f0Probe)) {
            Fail 'F0_PROBE_INHERITED' '当前环境含 TUVIS_CODEX_UIA_F0_PROBE，拒绝启动'
        }
        Assert-NoDualCandidateEnvironment
        Write-Output 'START_INHERITED_ENVIRONMENT=PASS'
        Write-Output 'START_STEP=nq-phase1-readiness'
        $phase1 = Get-NativeQueuePhase1Readiness
        Write-Output "START_NQ_PHASE1_READY=$(if ($phase1.ready) { 'YES' } else { 'NO' })"
        Write-Output "START_NQ_PHASE1_REASON=$($phase1.reason)"
        if (-not $phase1.ready) {
            Fail 'NQ_PHASE1_NOT_READY' "原生队列 phase1 未就绪（$($phase1.reason)）；零启动"
        }
        Write-Output 'START_STEP=check-record'
        Assert-NativeQueueCheckRecord $manifest
        Write-Output 'START_CHECK_RECORD=PASS'
        Write-Output 'START_STEP=instance'
        if (Test-CandidateInstanceRunning) {
            Fail 'CANDIDATE_INSTANCE_RUNNING' '已有原生队列候选实例持有启动互斥体'
        }
        Write-Output 'START_INSTANCE=PASS'
        Write-Output 'START_STEP=port'
        $ownerPids = @(Get-PortOwnerProcessIds $script:Port)
        if ($ownerPids.Count -gt 0) {
            Fail 'CANDIDATE_PORT_OCCUPIED' "端口 $($script:Port) 已被 PID $($ownerPids -join ',') 占用"
        }
        Write-Output 'START_PORT=PASS'
        Write-Output 'START_PORT_PREFLIGHT=idle-at-preflight'
        # 预检记录只是工程自检产物（NQ_PHASE1_READY=YES 只是预检，不是 T4 签收）。
        # 真正的 T4 签收是 reviewer 独立写的 records/nq-phase1-signoff-<buildId>.json；
        # 缺失 / 指纹漂移 / 超龄一律零进程派发。本校验位于端口/实例检查之后、
        # Start-CandidateProcess 之前——「创建进程前拒绝」时序仍然成立。
        Write-Output 'START_STEP=signoff-record'
        $signoff = Assert-NativeQueueSignoffRecord $manifest
        Write-Output 'START_SIGNOFF_RECORD=PASS'
        Write-Output "START_SIGNOFF_REVIEWER=$([string](Get-JsonField $signoff 'reviewer'))"
        Write-Output "START_SIGNOFF_SIGNED_AT=$([string](Get-JsonField $signoff 'signedAt'))"
        $exe = Get-CandidateExecutablePath $manifest
        if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) {
            Fail 'ARTIFACT_BINARY_MISSING' "原生队列候选 exe 不存在: $exe"
        }
        # 子进程环境只允许契约 §7.1 白名单四项；A-only/旧根/F0 与 UIA 开关已由
        # New-CandidateProcessStartInfo 统一移除。
        $launchEnvironment = [ordered]@{
            TUVIS_HOME = $root
            $script:PortEnvName = [string]$script:Port
            $script:SendEnvName = '1'
            $script:ThreadEnvName = $thread
        }
        $launchPid = Start-CandidateProcess -ExecutablePath $exe -Arguments @() `
            -EnvironmentVariables $launchEnvironment -WorkingDirectory $script:RepoRoot
        Write-Output "START_DISPATCHED_PID=$launchPid"
        Write-Output 'START_DISPATCH_STATE=dispatched'
        Write-Output "START_CANDIDATE_HOME=$root"
        Write-Output "START_CANDIDATE_PORT=$($script:Port)"
        Write-Output "START_PAIRING_URL=http://127.0.0.1:$($script:Port)/m"
        Write-Output 'START_HOST_ONLY_URL=127.0.0.1 仅本机可用；手机用电脑局域网地址（同一端口）'
        Write-Output 'START_LIFECYCLE=手机先完成 PIN 配对；再在候选根 .tuvis\codex-native-queue-approved-device 写入该设备 ID（本机批准）；未批准前仅配对与最小静态页可用。'
        Write-Output 'START_STEP=listen-ready'
        $ready = Assert-VersionReadiness -CandidateHome $root -CandidatePid $launchPid -Port $script:Port
        if (-not $ready.Ready) {
            Write-Output 'START_LISTEN_READY=NO'
            Write-Output "START_LISTEN_DETAIL=$($ready.Detail)"
            if ($ready.OwnerPids.Count -gt 0) {
                Write-Output ("START_PORT_OWNER_PIDS=" + ($ready.OwnerPids -join ','))
            }
            Fail 'CANDIDATE_LISTEN_NOT_READY' '原生队列候选进程未在时限内以同一 PID 持有监听端口；不接管现有实例，不重发'
        }
        Write-Output 'START_LISTEN_READY=YES'
        Write-Output "START_LISTEN_PID=$launchPid"
        Write-Output 'START_RESULT=PASS'
        $script:LauncherExitCode = 0
    } catch {
        Write-FlowFailure 'START' $_
    }
}

# ---------------------------------------------------------------- 三个动作

function Write-ArtifactSummary($Manifest, [string]$Root) {
    Write-Output "ARTIFACT_MANIFEST=$($script:ManifestPath)"
    Write-Output "BUILD_ID=$([string](Get-JsonField $Manifest 'buildId'))"
    Write-Output "CANDIDATE_IDENTIFIER=$($script:Identifier)"
    if ($script:NativeQueueMode) {
        Write-Output 'CANDIDATE_MODE=native_queue_phase1'
    }
    Write-Output "CANDIDATE_FEATURES=$($script:RequiredFeatures)"
    Write-Output "PROPOSED_PORT=$($script:Port)"
    Write-Output "CANDIDATE_HOME=$Root"
    $bin = Join-Path $script:ArtifactRoot ("$([string](Get-JsonField $Manifest 'buildId'))\$script:Target\debug")
    $binaryMap = Get-JsonField $Manifest 'binaries'
    foreach ($name in $script:BinaryNames) {
        Write-Output "BIN=$bin\$name SHA256=$([string](Get-JsonField $binaryMap $name))"
    }
    $toolEntry = Get-JsonField (Get-JsonField $Manifest 'tools') 'uia_smoke'
    if ($null -ne $toolEntry) {
        Write-Output "REPLAY_TOOL=$([string](Get-JsonField $toolEntry 'path')) SHA256=$([string](Get-JsonField $toolEntry 'sha256'))"
    }
    $mobileMap = Get-JsonField $Manifest 'mobile'
    $assetNames = @()
    if ($mobileMap -is [System.Collections.IDictionary]) {
        $assetNames = @($mobileMap.Keys | ForEach-Object { [string]$_ })
    } else {
        $assetNames = @($mobileMap.PSObject.Properties | ForEach-Object { [string]$_.Name })
    }
    foreach ($assetName in $assetNames) {
        if ($assetName -eq 'mobile.html' -or $assetName.EndsWith('.js')) {
            $url = '/m/' + $assetName
            if ($assetName -eq 'mobile.html') { $url = '/m' }
            Write-Output "BUILD_ASSET=$url SHA256=$([string](Get-JsonField $mobileMap $assetName))"
        }
    }
    $sourceInfo = Get-JsonField $Manifest 'source'
    if ($null -ne $sourceInfo) {
        $sourceFiles = @(Get-JsonField $sourceInfo 'files')
        Write-Output "SOURCE_FILES=$($sourceFiles.Count)"
        Write-Output "SOURCE_AGGREGATE=$([string](Get-JsonField $sourceInfo 'aggregate'))"
    }
}

function Test-CheckoutWatcher($Process, [string]$Checkout) {
    try {
        $name = [string]$Process.Name
        if ($name -notmatch '^(node|bun|deno|cargo-watch|watchexec|bacon|cargo|tauri|cmd)([.-]|$)') {
            return $false
        }
        $commandLine = [string]$Process.CommandLine
        if ($commandLine -notmatch '(?:[\\/]vite[\\/]|\btauri:dev\b|\btauri dev\b|cargo[- ]watch|\bwatchexec\b|\bbacon\b)') {
            return $false
        }
        $checkoutPath = [regex]::Escape($Checkout.Replace('/', '\').TrimEnd('\'))
        return ($commandLine.Replace('/', '\') -match ('(?<![A-Za-z0-9_.-])' + $checkoutPath + '(?=$|[\\"'']'))
    } catch {
        return $false
    }
}

function Copy-FrozenBuildProducts([string]$CacheTarget, [string]$BuildTarget) {
    # 编译缓存稳定复用；本次冻结成品只把清单实际引用的四个 exe 复制到独立
    # buildId 目录。清单、Get-T3ToolFixedPath 与 -CheckOnly 都只看独立成品，
    # 不引用缓存；其它 buildId 的成品与缓存目录本身都不清理。
    $cacheBin = Join-Path $CacheTarget (Join-Path $script:Target 'debug')
    $artifactBin = Join-Path $BuildTarget (Join-Path $script:Target 'debug')
    try {
        [IO.Directory]::CreateDirectory($artifactBin) | Out-Null
    } catch {
        Fail 'BUILD_PRODUCT_COPY_FAILED' "无法创建本次成品目录: $($_.Exception.Message)"
    }
    $names = @($script:BinaryNames) + @($script:ExtraArtifactNames)
    $copied = [ordered]@{}
    foreach ($name in $names) {
        $source = Join-Path $cacheBin $name
        if (-not (Test-Path -LiteralPath $source -PathType Leaf)) {
            Fail 'BUILD_PRODUCT_MISSING' "编译缓存缺少构建产物: $name"
        }
        $destination = Join-Path $artifactBin $name
        try {
            Copy-Item -LiteralPath $source -Destination $destination -Force -ErrorAction Stop
        } catch {
            Fail 'BUILD_PRODUCT_COPY_FAILED' "复制构建产物失败: $name"
        }
        $hash = Get-Sha256 $destination 'BUILD_PRODUCT_COPY_FAILED'
        if ([string]::IsNullOrWhiteSpace($hash)) {
            Fail 'BUILD_PRODUCT_COPY_FAILED' "复制后哈希为空: $name"
        }
        $copied[$name] = $hash
    }
    return $copied
}

function Invoke-BuildFlow {
    $script:LauncherExitCode = 1
    $previous = @{}
    $buildLease = $null
    try {
        Assert-FeatureDeclared
        # 构建工具任何调用之前先做候选配置纯语义校验（不依赖旧清单哈希）。
        Assert-CandidateConfigSemantics
        # 构建前先冻结源码/配置输入；构建后再算一次，期间任何改动都拒绝出清单。
        $sourceBefore = Get-SourceFingerprint
        # 只允许同一物理 checkout 的一个构建；锁文件留在原处。
        $leasePath = Join-Path $script:ArtifactRoot 'build.lock'
        Assert-LocalPath $leasePath
        [IO.Directory]::CreateDirectory($script:ArtifactRoot) | Out-Null
        try {
            $buildLease = [IO.File]::Open($leasePath, [IO.FileMode]::OpenOrCreate,
                [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
        } catch [IO.IOException] {
            Fail 'BUILD_LOCKED' '无法取得本 checkout 的构建锁（可能已有构建在运行）'
        }
        # CIM 没有工作目录；只拦截命令行能证明指向本 checkout 的 watcher，且不打印命令行。
        $watchers = @()
        try {
            $watchers = @(Get-CimInstance Win32_Process | Where-Object { Test-CheckoutWatcher $_ $script:RepoRoot })
        } catch {
            Fail 'BUILD_PROCESS_SCAN_FAILED' '无法扫描开发监视进程'
        }
        if ($watchers.Count -gt 0) {
            Fail 'BUILD_WATCHER_RUNNING' '检测到指向本 checkout 的开发监视进程；先停止再构建'
        }
        foreach ($path in @($script:MobileDir, $script:DesktopDir, (Join-Path $script:RepoRoot 'node_modules'),
                            $script:ArtifactRoot, $script:ManifestPath, (Join-Path $script:TauriRoot 'gen\schemas'))) {
            Assert-LocalPath $path
        }
        foreach ($dir in @($script:MobileDir, $script:DesktopDir, (Join-Path $script:TauriRoot 'gen\schemas'))) {
            if (Test-Path -LiteralPath $dir) { Get-LocalFiles $dir | Out-Null }
        }
        if (-not (Test-Path -LiteralPath $script:WorkspaceTauriCli -PathType Leaf)) {
            Fail 'BUILD_TOOL_MISSING' '缺少 workspace Tauri CLI（node_modules/.bin/tauri.cmd）'
        }
        $pnpmCommand = Get-Command pnpm.cmd -CommandType Application -ErrorAction SilentlyContinue
        if ($null -eq $pnpmCommand) {
            Fail 'BUILD_TOOL_MISSING' 'pnpm.cmd 不在 PATH'
        }
        $cargoCommand = Get-Command cargo.exe -CommandType Application -ErrorAction SilentlyContinue
        if ($null -eq $cargoCommand) {
            Fail 'BUILD_TOOL_MISSING' 'cargo.exe 不在 PATH'
        }
        $buildId = [Guid]::NewGuid().ToString('N')
        # 编译缓存跨 buildId 稳定复用；冻结成品仍按 buildId 独立保存（下方复制）。
        # 两个目录用途不同：cacheTarget 只供 cargo/tauri 复用编译，artifact 目录
        # 才是清单与 T3 冻结工具实际引用的本次成品。
        $cacheTarget = Join-Path $script:TauriRoot 'target\win-uia-candidate-cache'
        $buildTarget = Join-Path $script:ArtifactRoot $buildId
        try {
            [IO.Directory]::CreateDirectory($cacheTarget) | Out-Null
        } catch {
            Fail 'BUILD_CACHE_UNAVAILABLE' "无法创建编译缓存目录: $($_.Exception.Message)"
        }
        Assert-LocalPath $cacheTarget
        # P2：与 selfcheck/测试宿主共用的固定资源环境；覆盖父进程冲突值，
        # finally 恢复（$previous）。
        $buildEnvironment = Get-FixedCargoEnvironment $cacheTarget (Join-Path $cacheTarget 'build')
        $buildEnvironment['TAURI_CONFIG'] = $null
        Push-Location -LiteralPath $script:RepoRoot
        try {
            foreach ($name in $buildEnvironment.Keys) {
                $previous[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
                [Environment]::SetEnvironmentVariable($name, $buildEnvironment[$name], 'Process')
            }
            Write-Output 'BUILD_STEP=mobile'
            & $pnpmCommand.Source build:mobile
            if ($LASTEXITCODE -ne 0) {
                Fail 'BUILD_MOBILE_FAILED' "pnpm build:mobile 退出 $LASTEXITCODE"
            }
            $mobileHashes = Get-MobileHashes
            Write-Output 'BUILD_STEP=helpers'
            & $cargoCommand.Source build --locked --offline --manifest-path (Join-Path $script:TauriRoot 'Cargo.toml') `
                --target $script:Target -j 1 --features $script:RequiredFeatures `
                --bin tuvis-marker --bin tuvis-hook-listener --bin uia_smoke
            if ($LASTEXITCODE -ne 0) {
                Fail 'BUILD_HELPERS_FAILED' "helper/回放工具构建退出 $LASTEXITCODE"
            }
            Write-Output 'BUILD_STEP=candidate'
            & $pnpmCommand.Source exec tauri build --debug --no-bundle --config $script:ConfigPath `
                --target $script:Target --features $script:RequiredFeatures -- --locked --offline
            if ($LASTEXITCODE -ne 0) {
                Fail 'BUILD_CANDIDATE_FAILED' "候选构建退出 $LASTEXITCODE"
            }
            Assert-HashMapsEqual $mobileHashes (Get-MobileHashes) 'BUILD_MOBILE_DRIFT' '编译期间 dist-mobile'
            $sourceAfter = Get-SourceFingerprint
            Assert-SourceFingerprintUnchanged $sourceBefore $sourceAfter
            # 冻结成品：从稳定缓存复制到本次 buildId 目录；清单与 T3 工具路径
            # 继续指向独立成品，不指向缓存。
            [void](Copy-FrozenBuildProducts $cacheTarget $buildTarget)
            $root = Initialize-CandidateRoot
            # 冻结回放/分析工具：必须是本次 build 的产物，并被写进清单的工具记录。
            $replayToolPath = Get-T3ToolFixedPath $buildId
            if (-not (Test-Path -LiteralPath $replayToolPath -PathType Leaf)) {
                Fail 'BUILD_REPLAY_TOOL_MISSING' "本次构建缺少 uia_smoke 工具: $replayToolPath"
            }
            $replayToolHash = Get-Sha256 $replayToolPath 'BUILD_REPLAY_TOOL_MISSING'
            $manifest = [ordered]@{
                schema = $script:Schema
                identifier = $script:Identifier
                target = $script:Target
                proposedPort = $script:Port
                buildId = $buildId
                features = $script:RequiredFeatures
                buildConfig = Get-BuildConfigFingerprint
                configuration = [ordered]@{
                    overlay = Get-Sha256 $script:ConfigPath 'ARTIFACT_CONFIG_MISMATCH'
                    base = Get-Sha256 $script:BaseConfigPath 'ARTIFACT_CONFIG_MISMATCH'
                    launcher = Get-Sha256 $script:LauncherPath 'ARTIFACT_CONFIG_MISMATCH'
                }
                tools = [ordered]@{
                    uia_smoke = [ordered]@{
                        path = Get-T3ToolRelativePath $buildId
                        sha256 = $replayToolHash
                        target = $script:Target
                    }
                }
                binaries = Get-BinaryHashMap $buildId
                mobile = $mobileHashes
                source = $sourceAfter
            }
            $stagedManifest = Join-Path $buildTarget 'artifact.json'
            $json = ConvertTo-Json -InputObject $manifest -Depth 8
            [IO.File]::WriteAllText($stagedManifest, $json, [System.Text.UTF8Encoding]::new($false))
            if (Test-Path -LiteralPath $script:ManifestPath) {
                $backupManifest = Join-Path $buildTarget 'previous-artifact.json'
                [IO.File]::Replace($stagedManifest, $script:ManifestPath, $backupManifest)
            } else {
                [IO.File]::Move($stagedManifest, $script:ManifestPath)
            }
            Write-ArtifactSummary $manifest $root
            Write-Output 'BUILD_RESULT=PASS'
            $script:LauncherExitCode = 0
        } finally {
            Pop-Location
        }
    } catch {
        Write-FlowFailure 'BUILD' $_
    } finally {
        foreach ($name in $previous.Keys) {
            [Environment]::SetEnvironmentVariable($name, $previous[$name], 'Process')
        }
        if ($null -ne $buildLease) { $buildLease.Dispose() }
    }
}

function Invoke-CheckOnlyFlow {
    param([switch]$T6W1)
    $script:LauncherExitCode = 1
    try {
        Write-Output 'CHECK_STEP=artifact-manifest'
        $manifest = Read-ArtifactManifest
        $script:CurrentBuildId = [string](Get-JsonField $manifest 'buildId')
        Write-Output "CHECK_ARTIFACT_MANIFEST=PASS buildId=$($script:CurrentBuildId)"
        Write-Output 'CHECK_STEP=features'
        Assert-FeatureFingerprint $manifest
        Assert-FeatureDeclared
        Write-Output "CHECK_FEATURES=PASS features=$($script:RequiredFeatures)"
        Write-Output 'CHECK_STEP=build-config'
        Assert-BuildConfigFingerprint $manifest
        Write-Output 'CHECK_BUILD_CONFIG=PASS'
        Write-Output 'CHECK_STEP=configuration'
        Assert-CandidateConfiguration $manifest
        Write-Output 'CHECK_CONFIGURATION=PASS'
        Write-Output 'CHECK_STEP=binaries'
        $expectedBinaries = Get-JsonField $manifest 'binaries'
        $actualBinaries = Get-BinaryHashMap $script:CurrentBuildId
        Assert-HashMapsEqual $expectedBinaries $actualBinaries 'ARTIFACT_BINARY_MISMATCH' '候选可执行文件'
        Write-Output 'CHECK_BINARIES=PASS'
        Write-Output 'CHECK_STEP=mobile'
        $expectedMobile = Get-JsonField $manifest 'mobile'
        $actualMobile = Get-MobileHashes
        Assert-HashMapsEqual $expectedMobile $actualMobile 'ARTIFACT_MOBILE_MISMATCH' 'dist-mobile 资源'
        Write-Output 'CHECK_MOBILE=PASS'
        # 移动端/桌面端构建输入：入口 HTML、public-mobile/、public/ 与 Rust 嵌入的
        # 非 .rs 文件必须在清单里逐项出现（缺失/新增/错值都由 source 比较发现）。
        Write-Output 'CHECK_STEP=build-inputs'
        $actualSource = Get-SourceFingerprint
        Assert-RequiredBuildInputsCovered $actualSource
        Write-Output 'CHECK_BUILD_INPUTS=PASS'
        Write-Output 'CHECK_STEP=source'
        Assert-SourceFingerprint $manifest
        $sourceAggregate = [string]$actualSource.aggregate
        $script:CurrentSourceAggregate = $sourceAggregate
        Write-Output "CHECK_SOURCE=PASS aggregate=$sourceAggregate"
        Write-Output 'CHECK_STEP=candidate-root'
        $root = Assert-CandidateRoot -Root $script:CandidateHome -DailyHome (Get-DailyHomeDirectory)
        Write-Output "CHECK_CANDIDATE_ROOT=PASS root=$root"
        Write-Output 'CHECK_STEP=instance'
        if (Test-CandidateInstanceRunning) {
            Fail 'CANDIDATE_INSTANCE_RUNNING' '已有候选实例持有启动互斥体'
        }
        Write-Output 'CHECK_INSTANCE=PASS'
        Write-Output 'CHECK_STEP=port'
        $ownerPids = @(Get-PortOwnerProcessIds $script:Port)
        if ($ownerPids.Count -gt 0) {
            Fail 'CANDIDATE_PORT_OCCUPIED' "端口 $($script:Port) 已被 PID $($ownerPids -join ',') 占用"
        }
        Write-Output 'CHECK_PORT=PASS'
        Write-Output 'CHECK_STEP=loopback-selfcheck'
        Invoke-LoopbackSelfCheck -Manifest $manifest
        Write-Output 'CHECK_LOOPBACK_SELFCHECK=PASS'
        # T6 就绪与工程自检分离：工程自检 PASS 不代表可预约 T6。
        Write-Output 'CHECK_STEP=t6-readiness'
        $t6 = Get-T6Readiness
        $artifactDigest = Get-ArtifactDigest $manifest
        $recordPath = Write-CheckRecord -Manifest $manifest -Result 'PASS' `
            -SourceAggregate $sourceAggregate -ArtifactDigest $artifactDigest `
            -T6Ready ($(if ($t6.ready) { 'YES' } else { 'NO' })) -T6Reason $t6.reason
        Write-Output "CHECK_RECORD=$recordPath"
        Write-Output "CHECK_ARTIFACT_DIGEST=$artifactDigest"
        Write-Output "CHECK_RESULT=PASS"
        Write-Output "CHECKONLY_RESULT=PASS"
        Write-Output "T6_READY=$(if ($t6.ready) { 'YES' } else { 'NO' })"
        Write-Output "T6_REASON=$($t6.reason)"
        Write-Output "T6_EVIDENCE=$($t6.evidence)"
        if ($t6.ready) {
            Write-Output 'T6_TARGET_BUILD='+ $script:ExpectedTargetBuild
        }
        # 限定 T6-W1 门与完整 T6 门分开报告：完整门结果不变，T6-W1 只作附加
        # 记账；自检成功不代表 T6-W1 可预约。
        if ($T6W1) {
            Write-Output 'CHECK_STEP=t6w1-readiness'
            # 限定门只作附加报告：意外异常也如实记 NO，不把工程自检改写为失败。
            try {
                $t6w1Gate = Get-T6W1Readiness
            } catch {
                $t6w1Gate = [pscustomobject]@{
                    ready = $false
                    reason = 't6w1_not_ready'
                    evidence = (Join-Path $script:ArtifactRoot 't3-replay-evidence.json')
                }
            }
            # 离线就绪与生产可发分开报告：-CheckOnly 不调用现场预检，也不得
            # 把离线 T6-W1 结果当成可预约/可派发。
            Write-Output "T6W1_OFFLINE_READY=$(if ($t6w1Gate.ready) { 'YES' } else { 'NO' })"
            Write-Output "T6W1_OFFLINE_REASON=$($t6w1Gate.reason)"
            Write-Output 'T6W1_PRODUCTION_READY=NOT_RUN'
            Write-Output 'T6W1_PRODUCTION_REASON=checkonly_does_not_run_production_preflight'
            # 兼容别名：T6W1_READY 仅表示离线门，不能驱动派发或预约。
            Write-Output "T6W1_READY=$(if ($t6w1Gate.ready) { 'YES' } else { 'NO' })"
            Write-Output 'T6W1_READY_SEMANTICS=offline-compat-alias'
            Write-Output "T6W1_REASON=$($t6w1Gate.reason)"
            Write-Output "T6W1_EVIDENCE=$($t6w1Gate.evidence)"
        }
        $script:LauncherExitCode = 0
    } catch {
        Write-FlowFailure 'CHECK' $_
        Write-Output "CHECKONLY_RESULT=FAIL"
        Write-Output 'T6_READY=NO'
        Write-Output ("T6_REASON=" + $(if ([string]::IsNullOrWhiteSpace($script:LastFailureCode)) { 'checkonly_failed' } else { $script:LastFailureCode }))
        if ($T6W1) {
            $failureReason = $(if ([string]::IsNullOrWhiteSpace($script:LastFailureCode)) { 'checkonly_failed' } else { $script:LastFailureCode })
            Write-Output 'T6W1_OFFLINE_READY=NO'
            Write-Output ("T6W1_OFFLINE_REASON=" + $failureReason)
            Write-Output 'T6W1_PRODUCTION_READY=NOT_RUN'
            Write-Output 'T6W1_PRODUCTION_REASON=checkonly_does_not_run_production_preflight'
            Write-Output 'T6W1_READY=NO'
            Write-Output 'T6W1_READY_SEMANTICS=offline-compat-alias'
            Write-Output ("T6W1_REASON=" + $failureReason)
        }
    }
}

# 实际构建输入覆盖断言：这些路径/类别必须在 source 指纹里出现。
# 新增真实输入（如新的 include_* 非 .rs 文件）而清单未覆盖时，-CheckOnly 失败。
function Assert-RequiredBuildInputsCovered($SourceFingerprint) {
    $paths = @($SourceFingerprint.files | ForEach-Object { [string]$_.path })
    foreach ($required in @(
        'mobile.html',
        'public-mobile/icon-mobile.png',
        'public-mobile/manifest.json',
        'vite.config.mobile.ts',
        'vite.config.ts'
    )) {
        if (-not ($paths -ccontains $required)) {
            Fail 'ARTIFACT_SOURCE_MISMATCH' "构建输入未覆盖: $required"
        }
    }
    # 实际使用的 public/ 非空且至少有资源被收录。
    if (-not ($paths | Where-Object { $_.StartsWith('public/') })) {
        Fail 'ARTIFACT_SOURCE_MISMATCH' '构建输入未覆盖 public/ 实际资源'
    }
    # Rust 非 .rs 嵌入输入：src-tauri/src 下任何非 .rs 文件都必须进清单。
    if (-not ($paths | Where-Object {
                $_.StartsWith('src-tauri/src/') -and -not $_.EndsWith('.rs', [StringComparison]::OrdinalIgnoreCase)
            })) {
        Fail 'ARTIFACT_SOURCE_MISMATCH' '构建输入未覆盖 Rust include_* 非 .rs 文件'
    }
}

function Invoke-StartFlow {
    param([switch]$T6W1)
    $script:LauncherExitCode = 1
    try {
        Write-Output 'START_STEP=frozen-artifact'
        $manifest = Test-ArtifactStatic
        $script:CurrentBuildId = [string](Get-JsonField $manifest 'buildId')
        $script:CurrentSourceAggregate = [string](Get-JsonField (Get-JsonField $manifest 'source') 'aggregate')
        Write-Output 'START_FROZEN_ARTIFACT=PASS'
        # 线程范围与继承环境先于候选根初始化：限定门缺证据/范围错误时不得先
        # 创建候选运行根，更不能产生任何配对/账本副作用。
        Write-Output 'START_STEP=t3-thread-scope'
        $threadScope = Get-ApprovedThreadScope
        Write-Output 'START_THREAD_SCOPE=PASS count=2'
        Write-Output 'START_STEP=inherited-environment'
        $legacyRoot = [Environment]::GetEnvironmentVariable('TUVIS_CANDIDATE_ROOT', 'Process')
        if (-not [string]::IsNullOrEmpty($legacyRoot)) {
            Fail 'LEGACY_CANDIDATE_ROOT_INHERITED' '当前环境含 TUVIS_CANDIDATE_ROOT（旧 Mac 协议），拒绝启动'
        }
        $f0Probe = [Environment]::GetEnvironmentVariable('TUVIS_CODEX_UIA_F0_PROBE', 'Process')
        if (-not [string]::IsNullOrEmpty($f0Probe)) {
            Fail 'F0_PROBE_INHERITED' '当前环境含 TUVIS_CODEX_UIA_F0_PROBE，拒绝启动'
        }
        Write-Output 'START_INHERITED_ENVIRONMENT=PASS'
        if ($T6W1) {
            Write-Output 'START_STEP=t6w1-readiness'
            # 限定 T6-W1 离线门先于候选根初始化；它只证明离线证据链，不代表
            # 生产可发。生产只读预检在实例/端口之后、派发之前最后执行。
            try {
                $t6w1Gate = Get-T6W1Readiness -ThreadScope $threadScope
            } catch {
                $t6w1Gate = [pscustomobject]@{ ready = $false; reason = 't6w1_not_ready' }
            }
            Write-Output "START_T6W1_OFFLINE_READY=$(if ($t6w1Gate.ready) { 'YES' } else { 'NO' })"
            Write-Output "START_T6W1_OFFLINE_REASON=$($t6w1Gate.reason)"
            # 兼容别名：旧消费者可继续读，但语义明确限定为离线。
            Write-Output "START_T6W1_READY=$(if ($t6w1Gate.ready) { 'YES' } else { 'NO' })"
            Write-Output 'START_T6W1_READY_SEMANTICS=offline-compat-alias'
            Write-Output "START_T6W1_REASON=$($t6w1Gate.reason)"
            if (-not $t6w1Gate.ready) {
                Fail 'T6W1_NOT_READY' "T6-W1 离线门未就绪（$($t6w1Gate.reason)）；零启动"
            }
        }
        Write-Output 'START_STEP=candidate-root'
        if ($T6W1) {
            # P1-5 P2：限定路径先只读判定根归属/可创建性；真正创建与写归属
            # 标记延迟到生产预检通过之后，避免 sendable=false 时留下新根。
            $root = Assert-CandidateRootIsCreatableOrOwned
            Write-Output "START_CANDIDATE_ROOT=READONLY-OK root=$root"
        } else {
            $root = Initialize-CandidateRoot
            Write-Output "START_CANDIDATE_ROOT=PASS root=$root"
        }
        Write-Output 'START_STEP=approved-device-state'
        $deviceState = Assert-ApprovedDeviceState $root
        Write-Output "START_APPROVED_DEVICE_STATE=$deviceState"
        if (-not $T6W1) {
            Write-Output 'START_STEP=t6-readiness'
            # T6 开场门：缺 T3 目标构建证据或本次清单没有合格校验记录时零启动。
            $t6 = Get-T6Readiness
            Write-Output "START_T6_READY=$(if ($t6.ready) { 'YES' } else { 'NO' })"
            if (-not $t6.ready) {
                Fail 'T6_NOT_READY' "T6 未就绪（$($t6.reason)）；-CheckOnly 成功或已配 A/B 都不能提升写能力"
            }
        }
        Write-Output 'START_STEP=check-record'
        Assert-CurrentCheckRecord $manifest
        Write-Output 'START_CHECK_RECORD=PASS'
        Write-Output 'START_STEP=instance'
        if (Test-CandidateInstanceRunning) {
            Fail 'CANDIDATE_INSTANCE_RUNNING' '已有候选实例持有启动互斥体'
        }
        Write-Output 'START_INSTANCE=PASS'
        Write-Output 'START_STEP=port'
        $ownerPids = @(Get-PortOwnerProcessIds $script:Port)
        if ($ownerPids.Count -gt 0) {
            Fail 'CANDIDATE_PORT_OCCUPIED' "端口 $($script:Port) 已被 PID $($ownerPids -join ',') 占用"
        }
        Write-Output 'START_PORT=PASS'
        # 先查空闲与随后被占的窗口：预检之后正式启动由候选进程自身先取监听句柄，
        # 再做 DB/扫描副作用；本脚本不重试、不接管，冲突时只报告。
        Write-Output 'START_PORT_PREFLIGHT=idle-at-preflight'
        # P1-5：限定派发的最后一道门——当次冻结 uia_smoke 的生产只读预检。
        # 只消费本次 stdout 唯一 envelope；失败/超时/陈旧/宿主漂移均零派发。
        $productionPreflight = $null
        if ($T6W1) {
            Write-Output 'START_STEP=production-preflight'
            $productionPreflight = Invoke-ProductionPreflightGate -Manifest $manifest -ThreadScope $threadScope
            Write-Output 'START_PRODUCTION_PREFLIGHT=PASS'
            Write-Output "START_PRODUCTION_PREFLIGHT_HOST_WINDOW_GENERATION=$($productionPreflight.HostWindowGeneration)"
            Write-Output "START_PRODUCTION_PREFLIGHT_PACKAGE=$($productionPreflight.PackageFamily):$($productionPreflight.PackageVersion)"
        }
        $exe = Get-CandidateExecutablePath $manifest
        if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) {
            Fail 'ARTIFACT_BINARY_MISSING' "候选 exe 不存在: $exe"
        }
        # P1-5 复审修复：预检 envelope 只是"预检时刻"的事实。真正派发前再用同一
        # 冻结工具做一次独立短只读宿主复核（前台/宿主摘要/窗口代际/到期），
        # 工具内两份摘要相等不再足以放行。
        if ($T6W1) {
            Write-Output 'START_STEP=dispatch-host-recheck'
            $hostRecheck = Invoke-DispatchBoundaryHostRecheck $productionPreflight
            Write-Output 'START_DISPATCH_HOST_RECHECK=PASS'
            Write-Output "START_DISPATCH_HOST_WINDOW_GENERATION=$($hostRecheck.HostWindowGeneration)"
            # 预检与派发点复核全部通过后才创建候选根并写归属标记；此前零写入。
            $root = Initialize-CandidateRoot
            Write-Output "START_CANDIDATE_ROOT=PASS root=$root"
            # 创建后重新核对批准设备状态（根可能是新建的：pairing）。
            $deviceState = Assert-ApprovedDeviceState $root
            Write-Output "START_APPROVED_DEVICE_STATE=$deviceState"
        }
        $launchEnvironment = [ordered]@{
            TUVIS_HOME = $root
            $script:PortEnvName = [string]$script:Port
            TUVIS_CODEX_UIA_SEND = '1'
            TUVIS_CODEX_UIA_THREADS = $threadScope
        }
        # 仅限定 T6-W1 模式把候选收紧为当前线程 A-only；默认路径不变。
        if ($T6W1) {
            $launchEnvironment[$script:T6W1AgentOnlyEnvName] = '1'
        }
        $launchPid = Start-CandidateProcess -ExecutablePath $exe -Arguments @() `
            -EnvironmentVariables $launchEnvironment -WorkingDirectory $script:RepoRoot
        Write-Output "START_DISPATCHED_PID=$launchPid"
        Write-Output 'START_DISPATCH_STATE=dispatched'
        Write-Output "START_CANDIDATE_HOME=$root"
        Write-Output "START_CANDIDATE_PORT=$($script:Port)"
        Write-Output "START_PAIRING_URL=http://127.0.0.1:$($script:Port)/m"
        Write-Output 'START_HOST_ONLY_URL=127.0.0.1 仅本机可用；手机用电脑局域网地址（同一端口）'
        Write-Output 'START_LIFECYCLE=手机先完成 PIN 配对；再在候选根 .tuvis\codex-uia-approved-device 写入该设备 ID（本机批准）；未批准前仅配对与最小静态页可用。'
        # PID 只代表已派发；同一 PID 实际持有端口才记监听就绪。
        Write-Output 'START_STEP=listen-ready'
        $ready = Assert-VersionReadiness -CandidateHome $root -CandidatePid $launchPid -Port $script:Port
        if (-not $ready.Ready) {
            Write-Output 'START_LISTEN_READY=NO'
            Write-Output "START_LISTEN_DETAIL=$($ready.Detail)"
            if ($ready.OwnerPids.Count -gt 0) {
                Write-Output ("START_PORT_OWNER_PIDS=" + ($ready.OwnerPids -join ','))
            }
            Fail 'CANDIDATE_LISTEN_NOT_READY' '候选进程未在时限内以同一 PID 持有监听端口；不接管现有实例，不重发'
        }
        Write-Output 'START_LISTEN_READY=YES'
        Write-Output "START_LISTEN_PID=$launchPid"
        Write-Output 'START_RESULT=PASS'
        $script:LauncherExitCode = 0
    } catch {
        Write-FlowFailure 'START' $_
    }
}

# 本次清单必须有 -CheckOnly 写下的成功校验记录；旧 build 的记录不继承。
function Assert-CurrentCheckRecord($Manifest) {
    $buildId = [string](Get-JsonField $Manifest 'buildId')
    if ($buildId -cnotmatch '^[0-9a-f]{32}$') {
        Fail 'CHECK_RECORD_MISSING' '清单 build ID 无效'
    }
    $path = Join-Path $script:CheckRecordDir ($buildId + '.json')
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
        Fail 'CHECK_RECORD_MISSING' "缺少本次清单的校验记录（先运行 -CheckOnly）: $buildId"
    }
    try {
        $record = Get-Content -LiteralPath $path -Raw -Encoding UTF8 -ErrorAction Stop | ConvertFrom-Json
    } catch {
        Fail 'CHECK_RECORD_INVALID' '校验记录无法解析'
    }
    if ((Get-JsonField $record 'result') -cne 'PASS') {
        Fail 'CHECK_RECORD_INVALID' '校验记录不是 PASS'
    }
    if ([string](Get-JsonField $record 'buildId') -cne $buildId) {
        Fail 'CHECK_RECORD_INVALID' '校验记录 build ID 与清单不符'
    }
    $manifestHash = Get-Sha256 $script:ManifestPath 'CHECK_RECORD_INVALID'
    if ([string](Get-JsonField $record 'manifestSha256') -cne $manifestHash) {
        Fail 'CHECK_RECORD_INVALID' '清单在自检后发生变化；重新运行 -CheckOnly'
    }
    if ([string](Get-JsonField $record 'sourceAggregate') -cne (Get-SourceFingerprint).aggregate) {
        Fail 'CHECK_RECORD_INVALID' '构建输入在自检后发生变化；重新运行 -CheckOnly'
    }
    if ([string](Get-JsonField $record 'artifactDigest') -cne (Get-ArtifactDigest $Manifest)) {
        Fail 'CHECK_RECORD_INVALID' '候选产物在自检后发生变化；重新运行 -CheckOnly'
    }
}

# ---------------------------------------------------------------- 入口

function Test-WindowsHost {
    return ([Environment]::OSVersion.Platform -eq [PlatformID]::Win32NT)
}

function Invoke-LauncherMain {
    param(
        [switch]$Build,
        [switch]$CheckOnly,
        [switch]$Start,
        [switch]$T6W1,
        [switch]$NativeQueuePhase1,
        [switch]$CodexNativeDev
    )
    $script:LauncherExitCode = 1
    $script:LastFailureCode = $null
    # M2 Task 5：专用 dev 是**独立形态**——它不与 `-Build`/`-CheckOnly`/`-Start`
    # 组合（自己就是「构建 + 守卫校验 + 启动同一 PE」的完整流程），也不与 M1/UIA
    # 任何模式组合。
    if ($CodexNativeDev) {
        if ($Build -or $CheckOnly -or $Start) {
            Write-Output 'USAGE: run-windows-uia-candidate.ps1 -CodexNativeDev'
            $script:LauncherExitCode = 2
            return
        }
        if ($NativeQueuePhase1 -or $T6W1) {
            Write-Output 'USAGE: -CodexNativeDev 与 -NativeQueuePhase1/-T6W1 互斥（专用 dev 不消费 M1/UIA 证据）'
            $script:LauncherExitCode = 2
            return
        }
        if (-not (Test-WindowsHost)) {
            Write-Output 'LAUNCHER_FAILED=UNSUPPORTED_PLATFORM'
            Write-Output 'LAUNCHER_DETAIL=Windows Codex Native Dev 专用启动仅支持 Windows'
            $script:LauncherExitCode = 2
            return
        }
        Enter-CodexNativeDevMode
        Invoke-CodexNativeDevFlow
        return
    }
    $selected = 0
    if ($Build) { $selected++ }
    if ($CheckOnly) { $selected++ }
    if ($Start) { $selected++ }
    if ($selected -ne 1) {
        if ($NativeQueuePhase1) {
            Write-Output 'USAGE: run-windows-uia-candidate.ps1 -NativeQueuePhase1 -Build | -CheckOnly | -Start'
        } else {
            Write-Output 'USAGE: run-windows-uia-candidate.ps1 -Build | -CheckOnly | -Start'
        }
        $script:LauncherExitCode = 2
        return
    }
    # 原生队列候选与 UIA T6-W1 门互斥：两套候选不得互相代签。
    if ($NativeQueuePhase1 -and $T6W1) {
        Write-Output 'USAGE: -NativeQueuePhase1 与 -T6W1 互斥（原生队列候选不消费 T6-W1/UIA 报告）'
        $script:LauncherExitCode = 2
        return
    }
    # -Build 不产出 T6-W1 就绪结论，拒绝组合以免把构建成功误读为限定门放行。
    if ($Build -and $T6W1) {
        Write-Output 'USAGE: -T6W1 只能与 -CheckOnly 或 -Start 组合（-Build 不产出 T6-W1 门）'
        $script:LauncherExitCode = 2
        return
    }
    if (-not (Test-WindowsHost)) {
        Write-Output 'LAUNCHER_FAILED=UNSUPPORTED_PLATFORM'
        if ($NativeQueuePhase1) {
            Write-Output 'LAUNCHER_DETAIL=Windows 原生队列候选启动器仅支持 Windows'
        } else {
            Write-Output 'LAUNCHER_DETAIL=Windows UIA 候选启动器仅支持 Windows'
        }
        $script:LauncherExitCode = 2
        return
    }
    if ($NativeQueuePhase1) {
        Enter-NativeQueueCandidateMode
        if ($Build) {
            Invoke-NativeQueueBuildFlow
        } elseif ($CheckOnly) {
            Invoke-NativeQueueCheckOnlyFlow
        } else {
            Invoke-NativeQueueStartFlow
        }
        return
    }
    if ($Build) {
        Invoke-BuildFlow
    } elseif ($CheckOnly) {
        Invoke-CheckOnlyFlow -T6W1:$T6W1
    } else {
        Invoke-StartFlow -T6W1:$T6W1
    }
}

# dot-source 只加载函数（启动器测试脚本用）；直接执行才进入主流程。
if ($MyInvocation.InvocationName -ne '.') {
    Invoke-LauncherMain -Build:$Build -CheckOnly:$CheckOnly -Start:$Start -T6W1:$T6W1 `
        -NativeQueuePhase1:$NativeQueuePhase1 -CodexNativeDev:$CodexNativeDev |
        ForEach-Object { Write-Output $_ }
    exit $script:LauncherExitCode
}
