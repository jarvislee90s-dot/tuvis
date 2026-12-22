# Windows 普通开发态 Codex 原生投递与读回修复 · 执行计划

**目标**　在 Windows debug 普通 `pnpm tauri:dev` 上，已配对远程端能从用户选定的 Codex App 原线程取得真实资格，只投递一条纯文本，并在同一远程页面读回对应回复。普通形态按能力准入。执行代理只做下列五项修复、隔离验证和 runner 启动验证。白名单取证由主会话派发并控制唯一一次入队，最终普通页面实发由主会话在用户在场时执行。

**依据**　只读 `docs/MASTER-PLAN.md` §0.2、F2.2、F2.5、F2.6、D22–D24、§5(c) 第 6 条。承接 `docs/engineering/plans/2026-12-10-codex-ordinary-dev-native-send.md`。结合 `docs/engineering/decisions/2026-12-09-codex-native-task4-5-dev-routing-design.md` 第 45、62、126 行，`docs/engineering/specs/2026-12-06-codex-windows-native-queue-contract.md`、`docs/engineering/specs/2026-12-10-codex-native-wal-freshness-vs-provenance.md` 和 `docs/engineering/evidence/codex-desktop-uia-windows/2026-12-06-native-queue-desktop-a-to-a.md`。

## 背景与已核实事实

基准为 `feat/codex-desktop-macos-p1`、`f196702a` 加现场工作树。逐文件读取未跟踪源码，不能靠 `git diff` 还原。行号对应修复前工作树。`R/` 指 `src-tauri/src/remote/`，`D/` 指 `src-tauri/src/database/dao/`，`I/` 指 `src-tauri/src/services/codex_desktop_ipc/`。下述实测来自主会话与测试执行角色，修订计划时只做静态核对。

### 2026-12-12 现场更新

- 主会话确认 dev 已停，当前无 `tuvis` 进程。执行前再确认没有新会话占用，不能沿用早先“仍有活 dev”的阻塞结论。
- 当天 00:45 更新到 `26.1209.2433.0`、CLI `0.177.0-alpha.2.1`，随后又更新到 `OpenAI.Codex_26.1209.2770.0_x64__2p2nqsd0c76g0`、CLI `0.177.1`，当前随包 `codex.exe` SHA-256 为 `c30054e1e11e6362f1f4f30ae50b0100cfc37fc5c5ff47a81ba541532fbbd8ef`。这些公开制品信息只标记样本。下次执行重新采集，不固化成通过条件。
- 过去一个月 `codex_ipc_probe` 已对 `26.1117.4957.0`、`26.1120.5083.0`、`26.1120.6357.0`、`26.1123.13983.0`、`26.1201.5006.0`、`26.1209.2433.0` 自动探测。IPC 的 `I/capability.rs:55–102,598–663` 用统一策略逐操作评估，证据优先级为 shipped、observed、contract、schema。`I/profile.rs:275–294` 有会话通道先例。原生队列借鉴自动重探与证据分层，不能直接继承 IPC 的成功或默认开放规则。
- 新 CLI 声明 `Usage: codex queue [OPTIONS] --thread <THREAD> --message <TEXT>`。`--resume` 原已禁用，`--remote`、`--profile`、`--strict-config` 等均不消费。`~/.codex/queue_1.sqlite` 有迁移 1 `queued items`、2 `queued thread revisions`，两表见任务三。表结构能做只读核验，不能单独证明消费成功。
- 使用专用 profile 的批准线程、原始 `data_root`，两次新版本真实数据均完成 ResolveApprovedA、VerifyBoundA、ReadBusyA(idle)、CaptureWatermarkA、ReadMessagesA，五步各 exit 0。连同旧样本，读侧已覆盖三个版本。当前专用形态的写资格仍受 `R/codex_app_text_orchestrator.rs:800–827` 和 `R/codex_native_queue_delivery.rs:821–855` 的旧门禁限制。专用可读、宿主能入队、普通远程链可投递分别验收。

### 2026-12-13 回归口径修订

- 主会话派 `test-runner` 于 12-13 01:40–02:12 在同一工作树、源码未变、同一包装器、串行 `-j 1` 下独立复跑。仅 `native-queue-reader-tests` 时，`codex_native_queue_delivery` 85 过，`codex_native_queue_admission` 152 过，`codex_native_queue` 总命中 313，按任务五原名跳过两条旧包测试后 311 过。`ordinary_features` 下 delivery 17 过 68 败，总组同样跳过两条后运行 311 条、220 过 91 败（总组运行内 admission 152 条 129 过 23 败，delivery 同为 17 过 68 败，其余模块 74 条全过），两组均 exit 101。普通组合下的 admission 组未单独复跑。
- `ordinary_features` 下 `ordinary_dev_native_send_` 113 过（已含真进程组 8 条）、`ordinary_dev_native_send_reader_process_tests` 8 过、`cli_cache_fixture_` 3 过、`codex_actions` 73 过、`windows_sqlite::probes` 20 过、`dual_proof_tests` 1 过，均 exit 0。与形态无关的 Node 两组各 24 过，`pnpm check:i18n` 4030 键通过。
- `windows-codex-ordinary-native-dev` 隐含 `windows-codex-dev-policy`。旧夹具 `R/codex_native_queue_delivery_tests.rs:126–161` 的 `Env::new` 仅装候选身份运行态与宿主事实。普通运行态缺失时，`R/codex_app_text_orchestrator.rs:208–213` 的 `detect_runtime` 返回 `DevEnvironmentOff`，`R/codex_app_text_route.rs:851,910` 随即以 409 `codex_windows_native_env_inactive` 拒绝。两个产品文件最后修改于 12-11，早于本轮修复。旧夹具缺普通运行态，不足以满足宪法 D24 的正向未装配豁免，故不回落。该拒绝符合预期，原计划误将只读特性下的基线套到普通特性命令上。
- 原 310 基线来自 12-10 仅带 `native-queue-reader-tests` 的 `.tmp-cargo-lock/t_nq3.log`。本次独立复跑前，锁目录中上述旧共享链在普通组合下仅见 12-12 13:44 的 `.tmp-cargo-lock/t3reg_delivery.log`，无通过记录。执行代理当时已看到 17 过 68 败，随后改用仅带 `native-queue-reader-tests` 的组合跑出 85 过，B3 报告只写了 85/85，未注明特性组合。

### 问题复核

| 编号 | 复核及执行含义 |
| --- | --- |
| P0-1 成立 | `R/ordinary_dev_native_send.rs:277–308,1150,1211,1289` 把规范父目录当原始根。`R/codex_native_queue_reader/windows_process.rs:89,163–187` 要求原文。`R/codex_native_queue_identity/windows_sqlite.rs:216–249` 逐组件按绝对性开目录，`bound.rs:464–486` 将失败映射为 InvalidRoots。Rust `std/path.rs:228–235` 中 VerbatimDisk 有隐式根，裸前缀会过绝对性门。主会话原参失败，换原始根后五步成功、正文 5 条。错误 5 的具体系统调用未跟踪。M1 同形风险另案。 |
| P0-2 成立 | `R/codex_native_queue.rs:69–79,703–761,1672–1680,2206–2277` 先拒包全名漂移，摘要不命中不执行声明探针。`D/codex_native_queue.rs:214–215` 逐字比较票据版本，delivery 第 992 行映射结果。旧包匹配不能替普通 `send_semantics_current` 提供语义证据。 |
| P0-3 成立 | `scripts/dev-preflight.mjs:416–421,435–446` 在替身与生产各硬编码一次，`src-tauri/Cargo.toml:108–113` 传递依赖触发 `R/mod.rs:129–141` 编译拒绝。旧非 Windows 参数只有 `hook-listener`。Mac 未实跑。 |
| P1-1 成立 | `R/api.rs:5812–5828` 无路由时先探宿主，`R/ordinary_dev_native_send.rs:584,617–625,1095–1099` 装配后拒非 App，宿主形参被遮蔽。`R/api.rs:3639–3674` 通用 Windows 筛选可能取同 ID 第一项。 |
| P1-2 成立 | `R/api.rs:2588–2614` 仅看工具，`R/ordinary_dev_native_send.rs:1197–1234,547–557` 令正文依赖空闲与水位。`R/server/ordinary_dev_native_send_tests.rs:1427–1529` 要求 App reader、拒绝显式绕道和失败不回退，未要求 CLI 改道或忙时拒读。 |
| P1-3 成立 | `R/codex_native_queue.rs:1305–1315` 只查 established，`R/codex_native_queue_delivery.rs:1857–1859` 提前结束。`R/ordinary_dev_native_send.rs:1287–1297` 仍要求空闲并丢掉 scope，delivery 第 1908–1915 行又传两个 None。受理后 `D/codex_native_queue.rs:444,511–512` 是 accepted 加 compat_outstanding，命中 `D/codex_actions.rs:1841`。第 1842 行 queued/reserved 是另一分支。重放测试第 1109–1117 行只证无新增证据时投影一致、零增发。 |
| P1-4 成立 | `scripts/dev-preflight.mjs:372–398,436–446` 的 runner 顺序注释冲突，overlay 为 null。`scripts/dev-preflight.test.mjs:117–136` 未断言非 Windows feature 和真实委托。先前 dev 仅设 jobs=1，走默认 target、完整调试信息，未获得串行锁。 |
| P2-1 成立 | `R/ordinary_dev_native_send.rs:730–758,1158` 成功与失败均欠偏好，拒绝恒 inactive，根错误折成历史不可用。`src/components/CodexDesktopDiagnostic.tsx:60–94` 依字段渲染。 |
| P2-2 成立 | router 夹具第 131–147、323–324、647–776、817–823 行注入宿主和临时根，比较时抹前缀。真进程文件第 109、153、171、195、252、325 行六例未穿透启动 Store 取根。缺跨形态、忙读和探测决策覆盖。 |
| P2-3 部分成立 | `R/codex_app_text_orchestrator.rs:198–205` 与 `R/codex_app_text_route.rs:949` 局部自比，前者第 474–481 行另有 Scoped 门，未证实错投。`R/api.rs:5737–5765,3646–3656` 非空 instanceId 只匹配 dsh，空白被忽略。普通 POST 第 839–845 行拒绝携带值。临发、诊断、启动、容量与 epoch 见任务四、五。 |

## 用户裁决记录

2026-12-10 已接受普通列表误选日常卡的后果、真实日用账本留下测试记录、Windows 普通 dev 默认编入文本写能力。显式专用仍独立。普通 `data_root` 为实际 Store 的原始父目录，日用时为 `~/.tuvis`，须与 `.codex` 互不等于、互不包含、不能经别名重合。前者参加作用域逐字核对、重解析检查与目录固定，后者定位 Codex 库。M1 独立 `TUVIS_HOME` 与日用目录互斥是候选额外要求。

### 已裁决（2026-12-12）

| 编号 | 执行口径 |
| --- | --- |
| R1 | 普通 `pnpm tauri:dev` 按批准清单逐能力开放。用户原话“就像之前的 IPC 通道一样，它是以能力为单位逐项开放，只要能力通过，对应的形态就通过”。版本号和二进制摘要不作普通授权键。 |
| R2 | 主会话可以派 `general-purpose` 做版本与能力取证。允许在用户开放的白名单范围发无害测试消息。本轮限定为下文一次原线程 A→A 取证。 |
| R3 | M1 候选钉值、共用生产代码和外部行为保持现状，verbatim 风险另案。专用 dev 继续使用旧准入路径。 |
| R4 | 所有构建串行，机器内存不足。普通 dev 也必须有真实串行委托证据。 |
| R5 | 两个因旧 Codex 包缺失失败的实装测试同名同因不阻塞，不能计通过。优先将缓存语义拆成版本无关夹具，保留旧包特征证据。 |
| R6 | 普通真实写入留到用户在场的端到端验收。仅 R2 白名单无害消息例外，修复执行代理没有实发任务。 |
| R7 | 按非 Windows 启动参数、读回、能力准入、对账与 GET 接管的顺序修复，其余收口与回归放在第五项。 |

## 红线

- 不改 `docs/MASTER-PLAN.md`。发现冲突停线报告。M1 与专用的 token、批准、端口、Cookie、根、钉值、签票、抢占、审计和读取范围不变。普通许可不登记 M1 全局单例。仅新增普通分支及隔离测试，不改共用生产函数来适配普通形态。
- 统一认证、设备有效与吊销复核、唯一 App 卡、实际 Store、同一官方实例与同包 CLI、原动作原票、共享写门、暂停和屏障均保留。只覆盖已加载且空闲的 Windows App 原线程纯文本。普通故障不生成 `ProvenAbsent`，不扩 IPC、UIA、按键、无头、附件或其它工具写权限。
- 保留 SQLite 主库头、FileId、最终路径、根归属、无重解析点、SHM 固定普通文件、journal 已证缺席。WAL/SHM 缺失仍按现有 reader 契约拒绝，不创建伴随文件，零长 WAL 在关闭前复核同对象。私有管道、逐字 scope、操作对位、预算和显式关闭不变。
- 同线程串行、双水位门、唯一写入边界与审计不变。已受理、可能提交、失回执或未知，只读核对，不重发、不换路、不洗成未发送、不擅清屏障或草稿。queue 回执只证受理。报告仅保留公开制品信息、脱敏阶段、枚举、计数、契约摘要与退出码，禁写真实线程、设备、队列标识、用户绝对路径、正文、票、密钥和原始探针输出。

## 执行纪律

1. 本文命令供后续执行阶段使用。当前现场已停 dev，复查无占用后可按计划串行实施。若 dev 重启，不改会触发热重建的源码、不竞争构建、不自行停用户进程。禁止 git 写操作、commit、push。执行代理禁止真实 HTTP 写、真实领票、CLI 入队和普通页面实发。测试仅用临时根、隔离 Store、合成消息与替身执行器。不触碰 `src-tauri/src/services/usage/**`，未来变更该域须先停 dev。
2. 每项先派 `test-engineer` 写行为级 RED 并验证目标，记录命令、命中、断言差异和退出码，再由执行主代理实现。零命中、编译错误、环境失败不能当 RED。GREEN 后派 `test-runner` 串行回归、`code-reviewer` 独立审查。不得削弱既有负例或用忽略测试换绿。
3. 仓根 Git Bash 执行。所有 Cargo 包括 Tauri 派生构建经 `bash /e/LLMproject/Github/tuvis-worktree3/.tmp-cargo-lock/run.sh <cargo 之后的全部参数>`。默认包装器固定 `src-tauri/target/win-native-queue-candidate`，关闭 debuginfo、增量构建。仅任务五的 dev 兼容备选允许同锁入口保留 Cargo 默认目录。禁止自设 target 目录、裸跑和并发 Cargo。OOM 等 60–120 秒后串行重试，仍失败停线。逐条运行后立即 `rc=$?`，报告原值，禁用管道尾码。
4. 以下定义只在当前 shell 生效，每次新 shell 先重建。`repair_cargo` 返回包装器原退出码。`--target` 选择平台，不设置目录。

```bash
repair_cargo() {
  local subcommand="$1" rc
  shift
  bash /e/LLMproject/Github/tuvis-worktree3/.tmp-cargo-lock/run.sh "$subcommand" --manifest-path src-tauri/Cargo.toml --locked --offline --target x86_64-pc-windows-msvc -j 1 "$@"
  rc=$?
  printf 'cargo exit=%s\n' "$rc"
  return "$rc"
}
ordinary_features=windows-codex-ordinary-native-dev,native-queue-reader-tests
normal_features=hook-listener,windows-codex-ordinary-native-dev
```

5. Rust lib 夹具为 `multi_agents_manager_lib`，本机位于包装器目标树 `x86_64-pc-windows-msvc/debug/build/tuvis/*/out/multi_agents_manager_lib-*.exe`。真进程测试先用同源码重建对应 `debug/tuvis.exe`，避免陈旧 PE。过滤重叠不得相加。下文历史基线来自 00:18/00:22 产物，未提供的数字不补猜。
6. `Files:` 仅列执行代理各任务允许改动范围，越界先停。取证报告归主会话单列，不由修复执行代理写入。计划、规格用中文，仅放 `docs/engineering/` 对应分类，不重建 `docs/superpowers/`，不入库逐轮流水。R1–R7 不重复请示。白名单线程确认只阻塞对应真实取证，不阻塞五项隔离工作。
7. 每条闸门必须写完整命令和特性组合，记录实际命中、跳过、通过、失败和原退出码，两种口径分别报告，不得只报通过的一组。旧共享链 `codex_native_queue_delivery`、`codex_native_queue`、`codex_native_queue_admission` 的回归与基线一律仅按 `native-queue-reader-tests` 核算。三组在 `ordinary_features` 下因旧夹具缺普通运行态产生的失败符合预期，只如实报告数字，不计红也不计绿。禁止为了让这三组在 `ordinary_features` 下变绿而修改旧夹具、放宽断言，或改 `detect_runtime`、`select_new_action`、`verify_original_route` 的产品判定。

## 文件结构

| 边界 | 职责与取舍 |
| --- | --- |
| `scripts/dev-preflight.mjs`、现有 runner 垫片 | 平台和进程参数共用一份，替身截获最终调用，减少测试与生产分叉。真实锁仍靠现场证明。 |
| `R/ordinary_dev_native_send.rs`、`R/api.rs` | 分存规范身份与原始根，区分唯一卡、只读绑定和写资格。多一次身份核对，保全隔离。 |
| `R/ordinary_dev_native_send/capability.rs`、`probe.rs`、`evidence.rs` | 普通专属的纯策略、只读采集、可信证据装载。复用公开只读原语，避免变更 M1。代价是单独维护普通契约规则。 |
| `R/codex_native_queue_delivery.rs`、`R/codex_ipc.rs` | 只接普通入口及其核对上下文，保留原执行器和账本 CAS。两个入口共享普通核对逻辑，防止结论漂移。 |
| `scripts/register-ordinary-queue-evidence.mjs`、`docs/engineering/evidence/codex-desktop-uia-windows/` | 本地离线登记与脱敏报告分离，避免 HTTP 赋权和日用账本迁移。证据文件需验证归属、完整性和撤销状态。 |
| `src/lib/api/remote.ts`、`src/components/CodexDesktopDiagnostic.tsx` | 分开展示运行形态、偏好与原因。保留稳定主码，细码只作诊断。 |

## Task 1 · 恢复非 Windows 普通启动参数

**目标**　消除 P0-3，不改 Rust 编译拒绝。保留 Windows 普通与显式专用分流。

**Files:** `scripts/dev-preflight.mjs`、`scripts/dev-preflight.test.mjs`。

- [ ] **Step 1 · RED**　拦截最终 `pnpm exec tauri dev` 参数，模拟 darwin、linux、win32，断言完整 feature 值与出现次数。当前非 Windows 多出 Windows 特性。断言非 Windows 不读专用 profile、不带 Windows overlay。Windows 无、好、坏 profile 均普通，显式缺失或失配非零且不转普通。恢复 mock，禁止真实 spawn。
- [ ] **Step 2 · GREEN**　`launchNormalDev` 在替身返回前构造唯一参数对象，win32 选 `hook-listener,windows-codex-ordinary-native-dev`，其余仅 `hook-listener`。生产与测试消费同一对象，保留 preflight、mobile 构建顺序和退出码。测试缝随真实 argv 更新，防止只修替身。
- [ ] **Step 3 · 验证**

```bash
node --test scripts/dev-preflight.test.mjs
```

**Expected**　旧 11 通过，新增矩阵命中且全绿，exit 0。Windows 仅验证参数。Mac 人工 `pnpm tauri:dev` 列待办，于 Mac 串行环境复核，不宣称跨平台编译已过。

**停线**　需放宽 `compile_error!`、改其它平台权限、替身启动真实构建或两套 argv 不一致。

## Task 2 · 修复原始资料根，收窄正文 reader

**目标**　解决 P0-1、P1-2 和 P2-2 的根覆盖缺口。普通 App 保留正式 reader，忙时可读。CLI、其它工具与已证不同形态走既有读源。

**Files:** `R/ordinary_dev_native_send.rs`、`R/api.rs`、`R/server/ordinary_dev_native_send_tests.rs`、`R/ordinary_dev_native_send_reader_process_tests.rs`。不改共用 `windows_sqlite.rs`。

- [ ] **Step 1 · RED**　用临时真实 `tuvis.db`、合成 `.codex` 和生产取根函数，从 `PRAGMA database_list.main` 进入启动装配。若全局 DB 无法隔离，先机械提取接受连接、可信开库路径和 home 的内部函数，生产直接委托，保持原错误再观察失败。验证 canonical 身份含 verbatim、scope 与请求逐字等于非前缀原始根，不能 trim 后比较。真实子进程走 ResolveApprovedA、VerifyBoundA、ReadBusyA、CaptureWatermarkA、ReadMessagesA，断言哨兵和来源对位。覆盖根等同、双向嵌套、重解析祖先、错主库、scope 被换、非法路径及并发双卡。无权限构造联接须报缺证。
- [ ] **Step 2 · RED**　真实 router 的 App 置 Busy/NoEvidence，有已证正文时成功且忙闲、水位调用均为零，写资格仍拒。CLI、其它工具和可独立证明的历史读源保持原响应与分页，普通 reader 零调用。混合同 ID、App 伪装历史、显式父端 SQLite 绕道、缺失来源或 reader 故障不能串卡取文。保留原 App 三项正负例。
- [ ] **Step 3 · GREEN**　运行态分存 `store_root_id` 与 `reader_data_root: PathBuf`。前者用于身份及 scope 摘要，后者从 `src-tauri/src/database/connection.rs:57–63` 同源的原始开库路径取父目录，与实际 main 文件对位。先核原始绝对盘符路径、全部祖先及文件无重解析、无上跳、无损转码，再核最终路径、对象身份、归属与两根不相交。SQLite 返回规范写法时须由可信开库原文反证同对象，不能裁前缀、重写大小写、临时根或 home 猜测。无法证明即拒绝。GET、正文、重启核对统一传原始根，scope、请求与 Expected 逐字一致。
- [ ] **Step 4 · GREEN**　提取只读绑定，产出 `{locator, expected, startup}`，只做 Resolve + VerifyBound。发送资格额外要求 Idle 和完整水位。正文直接 ReadMessagesA。依服务端快照与既有历史身份先判形，再选读源，不能由 `agent`、`history=1` 或来源参数单独定性。唯一普通 App 读失败原样拒绝，不二次探旧源。无活卡但能证明独立历史身份才走原契约，无法区分时拒绝。保留 M1/专用优先级、limit 和分页。额外判形换取忙时可读与内容隔离。
- [ ] **Step 5 · 验证**　RED、GREEN 各先构建当前普通 reader 宿主。

```bash
repair_cargo build --features "$normal_features" --bin tuvis
repair_cargo test --features "$ordinary_features" --lib ordinary_dev_native_send_ -- --test-threads=1
repair_cargo test --features "$ordinary_features" --lib ordinary_dev_native_send_reader_process_tests -- --test-threads=1
```

**Expected**　原普通组 36 通过，真进程 6 在模块过滤内，新增全部命中且 exit 0。真进程须证明原文到达子进程，替身成功不代签。现场 5 条只作对照，不写死临时库条数。

**停线**　根证明失败、需改共用 pin、吞掉原始重解析链、放宽 App 读源、真实库被测试访问、M1/专用差异或 PE 身份不明。

## Task 3 · 普通形态按能力清单开放准入

**目标**　解决 P0-2 和 P2-2 宿主盲区。普通形态由单一策略逐项判定。升级自动刷新只读证据，契约相同且语义证据有效时自动复用。新契约只关闭受影响的能力，已登记动作保留原路只读核对。

**Files:** `docs/engineering/specs/2026-12-06-codex-windows-native-queue-contract.md`（仅追加普通补遗）、`R/ordinary_dev_native_send.rs`、`R/ordinary_dev_native_send/capability.rs`（新增）、`R/ordinary_dev_native_send/probe.rs`（新增）、`R/ordinary_dev_native_send/evidence.rs`（新增）、`R/codex_native_queue_delivery.rs`（仅普通分支）、`R/server/ordinary_dev_native_send_tests.rs`、`R/codex_native_queue_delivery_tests.rs`、`scripts/register-ordinary-queue-evidence.mjs`、`scripts/register-ordinary-queue-evidence.test.mjs`（后两项新增）。`R/codex_native_queue.rs`、专用编排、IPC 策略与 DAO 只读。

### 能力清单与证据档位

| 普通能力 | 证据与判定 | 失败影响 |
| --- | --- | --- |
| `official_host_cli` | 唯一真实 Windows Codex App，单句柄核存活、创建代际、官方签名与包族 `OpenAI.Codex_2p2nqsd0c76g0`，从本次包全名查实际安装根，固定同包 `app/resources/codex.exe` 的最终路径和文件身份，排除重解析与替换 | 禁止执行不可信 CLI，独立 reader 能力仍按原来源判定 |
| `queue_argv` | 同包绝对路径，分别限时 3 秒读取 `--version` 与 `queue --help`。解析唯一 queue usage、两个必需值参数的类型、用途和必填性，不靠 contains。只允许已消费的 argv 形状 | 缺失、歧义或必填项变化限制新写入 |
| `queue_storage` | 认可 `.codex` 下只读检查 `queue_1.sqlite` 的已成功迁移与两张表结构，持有对象身份并复核一致快照 | 变化或不可证限制新写入，不能影响独立正文 |
| `formal_records` | 隔离 reader 能按白名单识别 `threads.source`、`session_meta.originator`、正式 state/history/rollout、用户记录、回合、回复及完成结构。当前卡另验来源及对象 | 只限制依赖该读契约的读写操作，不拿缓存替代当前卡绑定 |
| `idle_watermark` | 当前原线程已加载、typed Idle、完整冻结水位、无并行发稿及未决、写门和设置有效，POST 重新证明 | 运行条件按动作计算，Busy/NoEvidence 禁新写，正文不受忙闲门影响 |
| `enqueue_loaded_idle_text` | 高风险。上述写依赖齐备，另须同一契约指纹有有效的真实受理与原线程消费证据 | 未取证、失效或撤销只拒新写，不回落旧通道，不自动试发 |

证据分四档，按依赖合取。① 随代码交付的规则规定允许的操作、形态和解析边界。② 当前只读观测证明身份以及 argv、存储、正式记录契约。③ 本地已审核的真实语义证据证明受理与消费。④ 当次运行事实证明当前卡、空闲、授权、水位与写门。前两档不能替代第三档，任何静态档都不能替代第四档。参照 `I/capability.rs:204–230,287–301,776–802`、`I/probe/mod.rs:42–79`、`I/probe/fingerprint.rs:34–77` 和 `R/codex_evidence.rs:20–55,93,339` 的读者、缓存、代际和记录接口；不复用 IPC 的授权行、优先级或 build 默认放行。

### 指纹、复用与失效

- **探测缓存键**　当前包全名、宿主代际、CLI FileId/长度/mtime、制品摘要、规则代际以及相关库对象和 schema 变化信号。此键只决定何时重探。普通运行态启动、宿主出现或换代、文件替换、数据库契约变化以及首次需要能力时自动刷新。后台阻塞池单飞、有界超时、失败退避，下次请求可触发补探。重探期间旧结果不得授权新写，过期任务按代际丢弃。无已绑定 App 时只探公共项，首次合法卡请求自动补正式记录核验，不扫描无关历史。
- **语义复用键**　`Windows / Codex Desktop App / 同包 CLI queue / 已加载空闲原线程纯文本 / 契约规则代际 / F`。`F = SHA-256` 对带固定域名和格式号的规范 UTF-8 JSON 求摘要，字段名排序、数组按语义定序、无多余空白，拒绝重复键与未知格式。输入仅为以下三项规范化契约。分项摘要也保留，便于解释差异。取证端与运行端共用黄金向量。版本、制品 SHA、安装位置、文件身份、线程、正文、水位、时间和行数均不进入 F。
  1. argv 取 `queue` 子命令、精确参数 `--thread <THREAD>`、`--message <TEXT>` 的必填性、值类型和说明对应的语义。规范化换行与空白，忽略帮助排版和未消费的可选参数，新增必需参数或含义不清拒绝。发送始终只传四个参数及子命令，禁止 `--resume`、`--remote`、`--profile`、`--strict-config` 和配置覆盖。
  2. 存储取 `_sqlx_migrations` 成功迁移的有序版本、说明、可用校验值及两表规范化 DDL，保留表名、列序、类型、空值、默认、主键与约束。现场 `queued_items(id, thread_id, payload_json, queue_order, created_at_ms, updated_at_ms)`、`queued_thread_revisions(revision, thread_id)`。仅查迁移与 schema 元数据，不读 payload 和其它线程。采用只读、禁创建伴随文件、校验 WAL 视图一致性的隔离探测；不以 immutable 忽略活 WAL。无法安全打开时标记不可证。
  3. 正式记录取 reader 消费的 state/history 列、rollout 事件形状、来源与 originator 白名单分类、用户记录和同回合完成规则的规范描述及解析规则版本。通过已绑定 reader 的类型化结果验证，不散列真实消息或整库。旧样本缺少必要事实时留为未证，不凭解析成功一个操作推断全部能力。若现有 reader 无法给出某项，先限制对应操作，不修改 M1 共用 reader，不在父端重开正式库。
- **复用**　当前只读契约通过、F 相同、语义证据适用于同一操作和形态、未撤销且无反证时，自动复用。不因版本、摘要变化要求用户更新批准表。A→A 探测证明的是同一 Windows 官方 App 的同包 CLI 操作，普通形态可消费此宿主操作证据。不得继承专用设备、线程批准、路由或远程端验收结论。
- **失效**　任一分项改变先重探；已知且支持的新 F 缺有效记录则待取证，不支持的结构须先补规则。证据损坏、撤销、明确受理格式或消费语义反证均限制对应写能力。未知回执只按原动作核对，不登记成功、不自动重探写入。旧版本历史报告缺三项同期指纹时不得追认。升级前已签发的票仍绑定原宿主、原版本和对象，POST 发现换代拒绝该票；新资格可自动沿用同 F 证据。保留 `D/codex_native_queue.rs:214–215` 的票据一致性防线。

### 登记与对外契约

选择本机证据文件加离线登记脚本。可在 dev 未运行时登记，无需新增 HTTP 接口或迁移真实账本。代价是维护受控文件权限、原子替换、撤销与格式演进。

- 主会话审阅取证代理返回的脱敏报告及规范化 JSON。报告位置见下节。仅本地操作者在主会话调用 `node scripts/register-ordinary-queue-evidence.mjs --report <脱敏证据JSON> --verify-only`，审查通过再以同一输入调用 `--register`。脚本校验格式、操作、三项规范内容及摘要、唯一尝试、同代际、退出码、回执、精确新增、回复、完成和归零事实。拒绝任何不完整、冲突或失败记录。不能从版本号、Markdown 结论或手写布尔开关生成批准。
- 固定写入当前 Windows 用户 `%LOCALAPPDATA%\Tuvis\CodexOrdinaryNativeDev\evidence-v1.json`，由可信本地入口创建，校验所有者、ACL、普通文件、无重解析、大小和格式，互斥更新、同目录临时文件原子替换。按操作与 F 保存可撤销记录、规则代际、报告摘要、取证时间及诊断元数据。只允许本地 `--revoke` 撤销，旧报告不得覆盖撤销。运行端只读校验并在资格和临发时复核证据代际，损坏、缺失、撤销一律限制。信任边界为本机用户，文件摘要用于完整性检查，不能抵御同权限恶意篡改。
- 无 HTTP、WebView、远程请求字段、环境路径或普通动作自动写准入记录的路径。只读重探不写语义批准。证据登记和运行态使用相同规则，测试注入仅能访问临时根，生产脚本不接受任意目标路径。仓库报告不作为应用自动信任源。
- 保留普通资格 `reasonCode=nq_package_cli_unverified` 与可选 `diagnosticCode`。至少覆盖 `package_family_mismatch`、`cli_outside_package`、`argv_contract_missing`、`queue_storage_changed`、`formal_records_changed`、`write_evidence_pending`，另区分身份/签名异常、探测中、探测不可用、证据损坏或撤销。给出首个实际失败项与受影响操作，未执行项不报失败。契约改变时显示变更分项及写能力待取证。已有宿主缺失、歧义、根、忙闲和水位的独立拒绝码保留。版本漂移本身不产生拒绝。

### 步骤

- [ ] **Step 1 · RED**　先从包身份、CLI 输出、SQLite 元数据和 reader 端口注入合成事实，走真实普通策略、缓存与 router，禁止直接注入最终合格结果。验证版本与摘要均变、F 不变时重探后可用；同版本 F 改变时限制；只有 help 无证据时零票；存储变化不阻断正文；未核实包不 spawn；同名伪参数、输出歧义、换代迟到、缺字段、撤销、伪造 HTTP 授权、跨操作证据、并发冷启动、临发漂移与旧票失效。独立测试本地登记的规范化黄金向量、ACL/路径、负例、原子替换及撤销。对照 M1/专用旧组合仍通过，新组合仍拒绝。
- [ ] **Step 2 · 规格补遗**　执行代理只在 `docs/engineering/specs/2026-12-06-codex-windows-native-queue-contract.md` 追加“2026-12-12 普通 Windows debug 能力准入补遗”。明确 §4.1.3 第 362–366 行和 §10.1 第 600–603 行的精确版本白名单继续约束 M1，专用仍沿用原路径，普通按 R1 和宪法第 359 行使用上表。写清指纹、重探、可信登记、撤销、拒绝细码与原票冻结，保留 §5.1 argv 禁令、语义证明和隔离。原条文不改。交 `code-reviewer` 对照 R1–R7 和宪法审查。
- [ ] **Step 3 · GREEN**　建立普通 `evaluate_one` 等价单入口。只复用 `R/codex_native_queue.rs` 已公开且无旧钉值前置的只读原语。不得调用先按旧包早退的采集链再期待普通策略修正。单独实现普通采集、自动刷新和 `EvidenceReader`。普通 `send_semantics_current` 只由有效语义记录和本次契约计算。`R/codex_native_queue.rs:69–79`、`verified_cli` 及专用 `pin_matches` 不动。
- [ ] **Step 4 · GREEN**　普通 GET、offer、普通 POST、delivery 普通分支及临发复核使用同一能力结论。offer 携带 F、探测代际、登记代际、当前宿主和 CLI 对象证据。冻结传本次实际版本，不伪造旧值。只读核对不依赖新发送能力。先实现隔离夹具，真实证据未到时交付明确的待取证状态，继续任务四、五。未登记证据不得宣称普通写能力已通过。
- [ ] **Step 5 · 验证**　新增组名称带 `ordinary_dev_native_send_capability_`，真实取证不在测试命令中。

```bash
node --test scripts/register-ordinary-queue-evidence.test.mjs
repair_cargo test --features "$ordinary_features" --lib ordinary_dev_native_send_capability_ -- --test-threads=1
repair_cargo test --features native-queue-reader-tests --lib codex_native_queue_delivery -- --test-threads=1
```

**Expected**　新增组非零命中且 exit 0，普通能力组按 `ordinary_features` 核算，新增单列。仅 `native-queue-reader-tests` 下 `codex_native_queue_delivery` 85 过。任务五按同一只读特性组合核算 `codex_native_queue_admission` 152 过、`codex_native_queue` 总命中 313，按名跳过两条旧包测试后 311 过，旧包两例按 R5 单列。两次升级样本只作回归输入，不成为批准键。

**停线**　需改变 M1/专用生产逻辑、由 HTTP 登记证据、接受未核实 CLI、以版本或 help 单独放行、读探针写入 Codex 资料、需越权访问真实线程或在测试里真实入队。缺现场证据只封锁对应真实写，不阻塞隔离开发。

## Task 4 · 打通原动作对账，限定资格 GET 接管范围

**目标**　修 P1-3、P1-1，补 P2-3 同卡对位、实例参数和 POST 空闲复核。

**Files:** `R/api.rs`、`R/ordinary_dev_native_send.rs`、`R/codex_native_queue_delivery.rs`、`R/codex_ipc.rs`、`R/server/ordinary_dev_native_send_tests.rs`、`R/codex_native_queue_delivery_tests.rs`。共用文件仅调整普通入口，不改 M1 对账核和专用编排。

- [ ] **Step 1 · RED**　合成真实 router 签票后由替身执行一次，分别用动作状态 GET 和同票 POST 推进。清空 offer、模拟重启且不装 M1，给出同代际、真实水位后增量。证明 Busy 可观察不结案，随后 Idle 加同回合完整回复才结案，屏障解除后下一次 GET 可签票，执行总数仍 1。补 NoEvidence、超时、换代、错摘要/设备/卡、前缀漂移、额外用户记录、终态、about_to_spawn 和无新证据重放。直接给内部函数传 Idle 不算整链。
- [ ] **Step 2 · RED**　其它工具、Codex CLI、dsh 合法 instanceId 的无路由 GET 对照普通未装配时的状态码和业务字段，普通探测/reader/签票零调用。再测同 ID 双 App、App 与 CLI 混排两种顺序、缺失卡、伪显式路由、空白及非空 instanceId。GET 后变 Busy、NoEvidence、证据失效或绑定漂移再 POST，断言零执行、无错误终态。保留同票单飞测试。
- [ ] **Step 3 · GREEN**　`R/codex_ipc.rs:4888–4916` 与 delivery 第 1217 行的普通分支共用一个普通核对函数。先校设备、目标、原路由、kind、原票摘要和阶段，再取宿主身份。依已证 Store 和原动作恢复只读绑定，与冻结水位、对象和锚点核对。用同一 `Expected + StartupScope` 取一次 typed ReadBusyA，再传入 ReadAppendEvidenceA。禁止以 M1 单例、旧 offer 或重捕水位替代。不可证不推进，Busy 可认领，Idle 仍须正式追加证据。复用既有 CAS、失败与 unknown 规则，不手动清屏障。避免持写事务或跨 await 持锁做进程 I/O，采用有界阻塞执行，必要时读快照后再复核提交。
- [ ] **Step 4 · GREEN**　无路由资格只在普通运行态且服务端唯一 Codex App 上执行。同一快照先识别冲突再取卡，不能依赖通用 first。非目标原样通过原策略，候选、专用、dsh 保留优先级。普通 App 任何 instanceId 均不获票。删 GET 重复同步 `probe_host_generation` 和被遮蔽形参，真实采集仅在阻塞池执行一次。POST 第 913 行探测也移出 async 热路径，保留代际比较。普通显式请求在普通入口用独立绑定核验或明确拒绝，不能让 `session.id` 自比授权，不开放第二套签票或 IPC。收窄入口以免改动专用及通用解析。
- [ ] **Step 5 · GREEN**　普通新 POST 在单飞锁内、重放检查后，以原票绑定重新取 typed Idle，再捕获冻结水位。临发复核在门 2 前有界完成，重核同包 CLI 对象、契约和证据代际、空闲及取消状态，冻结后的失败按现有语义收敛，零 CLI。`R/codex_native_queue_delivery.rs:1400–1419` 门 2 通过后到执行器只允许内存判定。保留写门、吊销、暂停、审计、双水位与唯一执行器。多一次 reader 带来延迟，不延长既有预算。
- [ ] **Step 6 · 验证**

```bash
repair_cargo build --features "$normal_features" --bin tuvis
repair_cargo test --features "$ordinary_features" --lib ordinary_dev_native_send_ -- --test-threads=1
repair_cargo test --features native-queue-reader-tests --lib codex_native_queue_delivery -- --test-threads=1
repair_cargo test --features "$ordinary_features" --lib codex_actions -- --test-threads=1
repair_cargo test --features "$ordinary_features" --lib codex_app_text_route -- --test-threads=1
```

**Expected**　`ordinary_features` 下 `ordinary_dev_native_send_` 当前 113 过（已含真进程组 8 条）、`codex_actions` 73 过，路由组按实际命中报告。仅 `native-queue-reader-tests` 下 `codex_native_queue_delivery` 85 过。以上均要求 exit 0。`queued_waiting → observed_in_thread → replied_completed` 逐步推进，首次观察与结案分开核对，证据不足时未决仍拒新票。

**停线**　需伪造空闲、放宽原动作身份、重置水位、绕过屏障、改 M1 语义或引入重复执行。其它工具业务响应变化也停。

## Task 5 · 收口投影、启动、缓存测试与串行 runner，回归交接

**目标**　解决 P1-4、P2-1、P2-2 余项和 P2-3 的可验证缺口。先完成隔离回归，最后单独实跑启动门禁。

**Files:** `src-tauri/src/lib.rs`、`R/server.rs`、`R/ordinary_dev_native_send.rs`、`R/server/ordinary_dev_native_send_tests.rs`、`R/codex_native_queue.rs`（仅 `#[cfg(test)]` 夹具及测试缝）、`scripts/dev-preflight.mjs`、`scripts/dev-preflight.test.mjs`、`scripts/tauri-cargo-runner.cmd`、`scripts/tauri-cargo-runner.sh`、`src/lib/api/remote.ts`、`src/components/CodexDesktopDiagnostic.tsx`、`src/i18n/locales/zh.json`、`src/i18n/locales/en.json`、`tests/mobile/CodexWindowsTextDevFlow.test.tsx`。仅方案一实测确认 target 重定向不兼容时，备选允许调整本机 `.tmp-cargo-lock/run.sh` 的 dev 专用入口，保留其它调用行为，不入库。

- [ ] **Step 1 · RED**　router 与 DOM 联测成功、忙、暂停、根失败、历史缺证、能力待取证、设置读取失败、许可失败和恢复失败。已装配不报专用未启用，已读偏好不报不可读，未知细码保守兜底。用屏障而非 sleep 在读设置、签票后、插簿前推进 epoch，旧 offer 永远不可用。两设备合计 8 项，第 9 项拒绝且不挤活票。启动测试使用临时连接。
- [ ] **Step 2 · RED**　缓存测试在无安装包环境复现对真实旧包的依赖，另加可执行的行为断言。用临时文件与仅测试可用的摘要、版本、声明探针窄注入，验证冷填充两条声明各一次、热命中零次、同路径身份戳变化重核验、摘要不命中零 spawn 且两个标志均 false。通过真实缓存读写分支观测次数，不能另抄一份缓存算法。Node 拦截最终 argv，解析实际生成的 overlay，替身验证 `run`、features、含空格路径、`--` 后参数、cwd、退出码、清理、锁不可用拒绝和非 Windows 不注入。RED 不启动真实 Cargo。
- [ ] **Step 3 · GREEN**　普通投影统一 `ordinary_native`，保留 `presentation` 表达可发送性，偏好来自本次已证快照，缺证不补默认值。区分根、来源、水位、设置、恢复和任务三细码。普通入口只记录有限枚举，禁止新增原始错误输出。共用 `R/codex_native_queue_identity.rs:1780` 的 stderr 属 R3 冻结范围，另案处理，报告不得转贴原始日志。同步 TS 联合及中英文案。`src-tauri/src/lib.rs:771–783` 普通装配移至日志可用、Store 可核且 listener 前，处理安装结果，保留候选前置守卫。`R/server.rs:3020–3044` 仅普通运行态进入普通恢复门，新监听先置未就绪，成功才开，失败明确拒因。无定时重试，避免重复恢复写入。
- [ ] **Step 4 · GREEN**　`R/ordinary_dev_native_send.rs:79–80,132–142,625,679–703` 评估前固定 epoch，校验读设置时未变，offer 保存同一 epoch。同锁复核运行代际、epoch、容量并插入，设置成功推进 epoch 和撤销旧 offer 与发布互斥。统一锁序，不持簿锁跨 DB/reader/await。失败不返回可用票，已登记核对不依赖簿。保留实例全局 8 项，修正按设备注释。复查引用后清理 `device_is_approved`、`approved_roots`、`offer_locator` 和两项废弃普通版本常量，保留 `device_is_approved_in`。
- [ ] **Step 5 · GREEN，缓存语义与环境证据分开**　`R/codex_native_queue.rs:2206–2277,2672–2878` 只允许测试构建替换依赖，测试结束重置缓存及注入状态。可在 `#[cfg(test)]` 模块内用同名测试适配器委托原缓存入口，窄缝仅替换摘要/版本判定输入与探针输出，生产第 1677 行调用与钉值逐字不动。若做不到在测试构建复用真实缓存分支，报告缺口，不改共用生产代码或用复制算法代签。两条原实装测试保留原名和原钉值，发现新包不能满足旧 SHA 断言。隔离组与实装组分别运行，后者不能隐去。
- [ ] **Step 6 · GREEN，runner 方案一**　Windows 普通入口启用 `writeRunnerOverlay()`，`-c` 传临时配置，现有 `.cmd → .sh → .tmp-cargo-lock/run.sh` 委托同一锁。Tauri CLI 2.12.4 的 runner 支持 `{cmd,args,cwd}`，按 `<cmd> run <args…> <flags…>` 核对最终 argv。现有 `cmd.exe` 加 `args=[/c,垫片]` 可能变成 `cmd.exe run /c …`。先以替身验证，调整入口使垫片实际收到首参 `run`，不得仅改 null 就宣称成功。清理互相矛盾的注释，动态定位 Git Bash 与工作区，保留参数、退出码和 Ctrl+C，不走 WSL、不重复补 manifest、不改正式 app 配置。禁止裸跑兜底。检查 Tauri 派生的 Cargo 是否均受串行约束。
- [ ] **Step 7 · 串行回归**　先普通，再旧过滤，最后启动 dev。两个 `--skip` 仅用于拆组，紧接着按原名单独实跑，报告两组总账与实际重叠。新夹具测试名带 `cli_cache_fixture_`。

```bash
node --test scripts/dev-preflight.test.mjs scripts/register-ordinary-queue-evidence.test.mjs
pnpm check:i18n
pnpm exec vitest run tests/mobile/CodexWindowsTextDevFlow.test.tsx tests/mobile/CodexNativeQueueFlow.test.tsx tests/mobile/CodexSendFlow.test.tsx tests/settings/CodexWindowsTextSettings.test.tsx
repair_cargo check --features "$normal_features"
repair_cargo build --features "$normal_features" --bin tuvis
repair_cargo test --features "$ordinary_features" --lib ordinary_dev_native_send_ -- --test-threads=1
repair_cargo test --features "$ordinary_features" --lib ordinary_dev_native_send_reader_process_tests -- --test-threads=1
repair_cargo test --features "$ordinary_features" --lib cli_cache_fixture_ -- --test-threads=1
repair_cargo test --features "$ordinary_features" --lib codex_actions -- --test-threads=1
repair_cargo test --features "$ordinary_features" --lib windows_sqlite::probes -- --test-threads=1
repair_cargo test --features "$ordinary_features" --lib dual_proof_tests -- --test-threads=1
repair_cargo test --features native-queue-reader-tests --lib codex_native_queue -- --test-threads=1 --skip cli_cache_cold_then_hot_on_real_install_root --skip cli_cache_identity_stamp_mismatch_revalidates
repair_cargo test --features native-queue-reader-tests --lib cli_cache_cold_then_hot_on_real_install_root -- --test-threads=1
repair_cargo test --features native-queue-reader-tests --lib cli_cache_identity_stamp_mismatch_revalidates -- --test-threads=1
repair_cargo test --features native-queue-reader-tests --lib codex_native_queue_delivery -- --test-threads=1
repair_cargo test --features native-queue-reader-tests --lib codex_native_queue_admission -- --test-threads=1
repair_cargo test --features native-queue-reader-tests --test native_queue_reader_process -- --test-threads=1
```

**Expected**　与形态无关的 Node 两组各 24 过，`pnpm check:i18n` 4030 键通过。`ordinary_features` 下 `ordinary_dev_native_send_` 113 过（已含 `ordinary_dev_native_send_reader_process_tests` 8 条，单独复跑 8 过，不相加）、`cli_cache_fixture_` 3 过、`codex_actions` 73 过、`windows_sqlite::probes` 20 过、`dual_proof_tests` 1 过。仅 `native-queue-reader-tests` 下 `codex_native_queue_delivery` 85 过、`codex_native_queue_admission` 152 过、`codex_native_queue` 总命中 313，按名跳过两条旧包测试后 311 过，重叠过滤结果不相加。旧 reader 集成 37 是前序交接值，重新实跑。现场 Vitest 四文件 149 过，未附文件名，上列为推荐组合，核对原清单后同口径复跑。常规命令要求非零命中、exit 0。`cli_cache_cold_then_hot_on_real_install_root` 与 `cli_cache_identity_stamp_mismatch_revalidates` 各命中 1，旧包在场应过。仅 `R/codex_native_queue.rs:2672,2752` 对应“未找到旧官方包安装根”的同名同因失败按 R5 记录实际非零退出码、环境缺证、不阻塞、不计通过。断言漂移、零命中、其它异常不豁免。

- [ ] **Step 8 · 唯一的 dev 启动实跑门**　其它构建全部结束后，执行代理独占本次启动窗口，确认没有用户 dev 和并行 Cargo。只验证启动与退出，不接触真实投递。运行下列普通入口。

```bash
pnpm tauri:dev
```

**Expected**　同一次启动同时观察 `[cargo-lock] acquired … running: cargo run …`、正确普通 feature 和窗口正常。核对实际 PE 路径。无显式 target 三元组时预计 `src-tauri/target/win-native-queue-candidate/debug/tuvis.exe`，与测试三元组目录分开。确认 debuginfo 与增量关闭，窗口存活期间锁持续持有，不再启动其它 Cargo，避免等待 30 分钟后 exit 97。正常关闭本次自启窗口或受控 Ctrl+C 后核对退出码、子进程结束、临时 overlay 清理、`held` 锁释放，无残留，记录实际退出方式。不能以 jobs=1、测试替身或仅存在垫片代签。

**备选与停线**　先修参数顺序或垫片问题。只有实测确认 target 重定向造成启动失败时，才切换 dev 专用同锁模式，保留默认 target、只加串行锁，普通测试和直接 Cargo 仍走原包装器。复跑同一锁、窗口及清理门，记录代价。未获锁、窗口失败、Ctrl+C 残留、需裸跑、其它新增回归、竞态或恢复失败可签票均停线。不要强删在用锁。旧包两例同因缺证按 R5 继续。

## 主会话执行的取证步骤（派发 general-purpose agent）

**范围与顺序**　这是独立的宿主写能力取证，不属于五项修复执行任务。主会话负责唯一写入决定，指定一名 `general-purpose` 代理准备只读事实、核对和脱敏产物，主会话是唯一实际调用入队命令的一方，代理不得另发。R2 已允许白名单无害消息，待下文唯一确认完成后执行。可在任务一前或与任务一、二、三、四、五的隔离开发并行做只读取证，避免占用同一 PE 或与构建抢资源。实发时独占 A，不与 runner 实跑、普通端到端或任何其它发稿并行。先采集须留全三项同期规范化事实，任务三规则落定后才能登记。材料不全不得从升级后现场倒推，也不自动补发。隔离测试不等待取证，普通真实资格验收依赖有效登记。

**输入与参考**　主会话提供当前宿主样本、专用 profile 所在位置、用户已确认的 A 和本轮一次性探测标记。只读参考 `docs/engineering/plans/codex-native-queue-a-probe.md`、`docs/engineering/evidence/codex-desktop-uia-windows/2026-12-06-native-queue-desktop-a-to-a.md`、`docs/engineering/specs/2026-12-10-codex-native-wal-freshness-vs-provenance.md:124–168` 与 `docs/engineering/acceptance/2026-12-06-native-queue-t5-operator-sheet.md:76–84,184–199`。旧样本约 219 ms 受理、T+9s 出现用户记录只作背景，不是固定时限。

1. **白名单对位**　只读 `%LOCALAPPDATA%\Tuvis\CodexNativeDev\profile.json`，核 `enabled:true`、批准线程、隔离 `runtime\.tuvis\tuvis.db` 与 `runtime\.tuvis\codex-native-dev-approved-device` 的设备一致、未吊销。只用 profile 中的真实 A，显示名仅供用户辨认。用户已知情、已打开该卡并保持空闲。不能猜线程、换卡、切窗口、改配置、改草稿或另起 App Server。专用 dev 此时仍受旧钉值限制，不改其准入。直接 CLI 会在 Codex 原线程留下真实消息，不会生成 Tuvis 远程票或隔离账本动作。
2. **只读身份及声明**　单句柄核对唯一官方宿主、代际、签名、包族、安装根、CLI 最终路径与文件身份。记录当次公开版本和制品 SHA-256。对已证同包绝对路径以 argv 数组只读执行 `--version`、`queue --help` 各一次，各限 3 秒，记录真实退出码与规范化 argv。禁用 PATH 替代和 shell 字符串。出现版本再次变化时，重新完成全套只读阶段。
3. **只读存储与正式来源**　按任务三提取成功迁移和两表结构，记录三项规范内容及分项摘要。使用 `python -I docs/engineering/evidence/codex-desktop-uia-windows/check-native-queue-thread.py <A>` 的等价参数数组，A 仅在本机内存传入，禁打印实际命令行。要求 exit 0 且 `PREFLIGHT_OK`，核工作目录、来源、未归档、首行 `session_meta.id` 与 A 完全对位。再以已批准原始根和同一 reader scope 运行 ResolveApprovedA、VerifyBoundA、ReadBusyA、CaptureWatermarkA、ReadMessagesA，逐步记录退出码与来源，五步均须成功。只读本人授权记录，不采无关消息。单个脚本通过不能代替完整 reader 证据。
4. **锁定唯一尝试**　核 A 真实已加载、typed Idle、无在途回合、无未决动作、无其它端或本机并行发稿，用户知道将收到一条无害测试消息。临发再次核同宿主、同包对象、线程空闲、完整记录水位、前缀与基线。固定一次性标记和只要求回显该标记的短文本，不要求工具调用、文件操作或外部访问。主会话在本轮本地取证记录中先持久标记 `attempt_started`，确保中断或交接后不会发第二次。任一条件不成立，零投递，报告首个拒绝层。
5. **一次真实入队**　仅主会话使用同包绝对路径直接 spawn，参数数组严格为 `["queue", "--thread", A, "--message", 本轮无害短文本]`，恰一次。禁止 `--resume`、`--remote`、`--profile`、配置覆盖、重试、IPC、桌面操作或切至其它线程。记录真实退出码和耗时。exit 0 且按现有解析器在 stdout/stderr 识别唯一合法 `Queued message <id>` 才记受理，报告仅保留是否命中，不留 ID。未进程调用为零尝试，已标记但调用边界不明按未知处理。
6. **有限只读核对**　以原同代际水位检查完整追加段，建议每 2 秒核一次、最多 120 秒，先核唯一精确用户消息，再核同一新回合有正式助手回复和 `task_complete`，无中止、额外用户消息、前缀重写或跨线程，最后在途归零。确认宿主、CLI 对象和契约前后一致，桌面可见性单列。只有受理与消费同时成立才可登记。超时、失回执、换代、截短、多义、异常或缺证均保留原记录，停止写入，只读核对，不自动重发、不清队列、不切通道。无害消息也遵守一次边界。
7. **产物与登记**　取证代理将最终脱敏材料交主会话，落在 `docs/engineering/evidence/codex-desktop-uia-windows/YYYY-MM-DD-ordinary-queue-a-to-a-<批次>.md` 及同名 `.json`，批次使用无身份含义的序号。Markdown 写范围、时间、首次拒绝层、路由、结论和限制。JSON 包含 `schemaVersion`、`operation`、`scope`、`ruleVersion`、`observedAt`、`diagnostics`、`contracts.{argv,storage,formal}`、分项摘要与 F、各步退出码、`attemptCount`、`receiptMatched`、`sameGeneration`、`exactUserCount`、`sameTurnReply`、`taskComplete`、`inflightAfter`、`verdict`。不得保存标识、正文、个人路径、凭据、原始输出或真实水位内容。失败和未知只作事实报告。主会话审阅后按任务三先 `--verify-only` 后 `--register`，重算 F 并复查当前观测是否仍适用。若任务三尚未交付，材料先留待登记。仅报告落盘不会自动授权。

## 验收标准 / 测试要点

| 面向 | 完成判据 |
| --- | --- |
| 启动 | Windows 普通、显式专用、非 Windows 参数矩阵全过，Rust 禁编门不变。普通实跑同时证串行锁、正确 PE、正常窗口、退出清锁。Mac 待实跑单列。 |
| 读取 | 原始 Store 取根穿透真实 reader，唯一 App 正式来源 `thread_history`，忙时可读，跨卡和绕道拒绝。其它形态不被接管。 |
| 能力 | 跨版本同 F 自动重探复用，同版本变 F 只限关联能力，未证新写零执行。诊断能区分六类细因。无 HTTP 登记，旧票换代失效，M1 与专用不变。 |
| 资格与投递 | 普通唯一 App 经偏好、设备、官方链、能力、Idle、水位与未决门取得真票。GET 只签票，零动作零执行。新 POST 同票最多一次，错误与重放零增发。 |
| 对账 | 两个生产入口含重启均能以原票、原动作与同一绑定推进，完成才解除对应屏障。证据不足不重投、不虚报完成。 |
| 发布与诊断 | 设置变动不能复活旧票，容量守约。启动/恢复拒绝不冒充未启用或空历史。中英对齐。旧包两例单列，缺环境不计通过也不阻塞。 |

### 用户在场、由主会话执行的收尾步骤

1. 承接前序第六项。复核版本无关准入记录和隔离回归，确认无并行构建。主会话通过已验串行入口启动普通 `pnpm tauri:dev`，核包装器锁、窗口和同一实例读前读后持续就绪。确认配对设备、目标卡已加载空闲、无并行发稿。正式 reader 绑定与已知非空正文和桌面对位，远程无路由 GET 获真票，账本无新增动作，零投递。专用 A 的取证不能代签普通页面目标。
2. 承接前序第七项。用户在场知情后，由主会话在指定普通卡以同票发送一条纯文本。核唯一用户新增、对应回复与完成、桌面和远程页面一致、屏障收敛。后续仅查资格，不发第二条。未知只读核对。执行代理不得代发。白名单取证与本次普通验收分别计数、分别报告。

## 边界与已知限制

- M1 verbatim 风险及共用裸 stderr 另案。未来修 pin 需按 Prefix 与 RootDir 等到盘根完整，保留盘根与全部祖先。本轮不改变候选原拒绝结果。
- D23 要求逐操作核验。普通 App 保留正式 reader，来源不可证仍拒绝。缺活卡且无法判别形态的历史可能受限。忙读只保证可读取已提交记录，不保证流式半条回复可见。
- 静态契约相同不能排除所有上游内部变化。出现确切相反语义时限制该写能力，由可信本地入口撤销对应证据，不能通过升级版本号解除。未加载线程唤醒、忙时排队、附件、审批及跨平台均不在本次证据范围。
- 同一操作未提供上游原子检查与投递保证，现场仍须无并行发稿。恢复失败不自动重试，全局容量不承诺设备公平。runner 持锁整个 dev 生命周期，此时暂停其它 Cargo。只读重探开销通过单飞与缓存约束。
- 现场未完成的白名单语义取证、本机登记、普通端到端和 Mac 实跑分别列待验。修复与隔离回归可以先交付。旧包两例按 R5 独立报告。

## 用户已确认的事项（2026-12-12）

原待确认仅一项，已由用户当场确认：白名单取证目标就是专用 dev profile 中批准的“设计FCN收益案例图解”，允许向其发送无害测试消息。专用 dev profile 不改动。取证时请在 Codex App 中打开该线程，保持已加载、空闲且无并行发稿。显示名只供辨认，执行时仍用 profile 和正式记录逐字对位。

真实入队仍只由主会话在用户在场时执行，且排在 Task 3 交付之后；执行代理没有任何实发任务，不受本节影响。

## 交给主会话 review 的检查清单

- [ ] 列实际文件含未跟踪项、对应 P 编号、RED 失败断言、GREEN 与回归完整命令、feature、真实退出码、命中/通过/失败/忽略和基线差异。两条旧包实装同名同因缺证单列，不计绿、不阻塞。
- [ ] 提供启动 argv、runner 委托、真实加锁、实际 PE、窗口与退出清锁证据，说明是否使用备选。Mac 未实跑单列。
- [ ] 给 Store 原文和规范身份脱敏对位、根负例、真实子进程、忙读和 CLI/其它工具零接管证据。
- [ ] 提交规格补遗审查结论，证明 M1 共用钉值、生产代码、专用路径与宪法未动。附自动重探、跨版本同 F、同版本异 F、登记/撤销、HTTP 不可写、漂移细码、旧票失效及缓存夹具结果。
- [ ] 给同卡同票、epoch 竞态、临发、单执行、重启两个对账入口、阶段及屏障变化，说明未知零重发。
- [ ] 给设置、恢复、投影、脱敏、中英验证及独立审查结论。区分隔离通过、实装缺证、取证报告、登记状态、实际端到端结果和未测项，不贴敏感数据。
