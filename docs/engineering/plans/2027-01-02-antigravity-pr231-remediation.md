# Antigravity PR #231 全量整改 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 将 #231 的实际合并候选对齐最新 main，在不削弱权限与原窗隔离的前提下修复全部已证代码缺口，并为每一项业务承诺提供可复核产品证据或明确的受限/待实机原因。

**Architecture:** 保留现有 Antigravity adapter、原窗资格/版本验证、控制 provider、正式记录解析、DAO 和移动端组件；以既有可信事实为唯一权威，分离只读资格、动作结果、草稿、资源释放、回合状态与逐项能力。不得为填满矩阵重建 SDK、复制其他工具的写路径或开放未经验证的操作。先保全本地 R7/R7.1、主线合并及实际差异，再从共同根因逐项整改；未具原生证据的功能保持诚实受限，单独列验收。

**Tech Stack:** Tauri 2、Rust、SQLite、React 19、TypeScript、Vitest、pnpm、GitHub Actions；macOS / Windows 实际普通宿主，两端分别验收。所有开发使用隔离临时测试库及无敏感合成资料。

**Spec:** `docs/MASTER-PLAN.md`（唯一最高权威，禁止修改）；`docs/engineering/specs/2026-12-15-antigravity-integration.md`；`docs/engineering/specs/2026-12-19-antigravity-remote-options.md`；`docs/engineering/plans/2026-12-22-antigravity-cli-pr-handoff.md` 与 Mac/Windows 附表；`docs/engineering/plans/2026-12-26-antigravity-p4-r6.md`；#225、#234；同提交的独立审计报告 `docs/engineering/evidence/antigravity/2027-01-02-pr231-independent-static-audit.md`（以下简称 Audit）。行号为 465bac0，不是修复后行号。

## 0. 基线与任务范围

- 审计 PR HEAD `465bac087b301a6750c10ef3208f6e6f4b5f3dcd`，实际产品代码 R6 `8b97a1f4`；审计时 main `2495f52ec031fe815a16dac593a411f970be824d`，共同祖先 `a0ceb08e692efd21d46c17cf92b20e8cc94103f5`。30 个逐文件文本冲突、79 个双方修改路径只是审计快照，不是当前合并结果。最终以新鲜 fetch 为准。
- R7/R7.1 `r71-8b97a1f4f462-7a02663087fc` 尚未入远端代码，描述的 130 已跟踪/146 未跟踪及 K01–04/T01–24、R01–20、两项自述 P0 不得直接认定已修。首先在本机找到实际源码、版本及交接材料。若不存在，记录差距，按 R6 真实可复现缺口执行；不编造候选，不对需要原有工作区的人做清除/重置。
- 150 条业务项目（147 非 H）：A57、B31、C31、D10、E0、F6、G12、H3。审计严格 38.8%、含 B 59.9%。41 C/D 是需求行，不是 41 个独立缺陷。X01–X12 横向独立计数，#234 阶段 3/4 独立后续不纳入本次假设已授权迁移。不得删除行、改分母、把 F/G/H 全写成 PASS。
- 本计划共 **20 个 Task（T00–T19）**，串行，每任务独立 review。T00/T18/T19 为集成/验收/交付 gate，不虚构 RED；其余编码项先 RED 后 GREEN；证据已表明相同修复存在时先按本任务验收重验，记录 VERIFIED/NO-CHANGE，不复制已有逻辑。T14–T17 是**证据先决与可交付限定**任务，不能凭本计划获得真实宿主写权限，缺可信官方支持一律 BLOCKED/F 并保持关闭。不得宣称不具备的功能已实现。
- 本轮只推进 PR #231 原分支、追加提交、不新建 PR、不合并、不打 tag、不发布。禁止更改其他 PR，禁止携带敏感真实日志、消息内容、账号 token、完整个人路径或测试数据库。原始静态报告作为不可改写的证据快照；补充新证据开新文件。

## Global Constraints

1. 遵循最新目标分支 AGENTS.md、原生能力探测/契约等专属技能、MASTER-PLAN 和已批准范围。遇冲突以最高依据为准，列明等待用户裁决项，不擅自改宪法或扩权。工作区遵循 AGENTS（Mac 在 /Users/jarvis/Documents/ 下，Windows 用本机确认的授权项目目录）。
2. 不替换、削弱任何已核验权限/配对/原窗身份/代际/唯一投递/正式回读门；不尝试绕过宿主限制。不得以模拟、影子、harness、debug、请求受理、HTTP 200、日志相似或卡消失冒充真实发行或执行成功；不得凭速度、时间或 PID 缺席强行释放未知动作。未授权的真实发信、审批、执行、附件上传、资源修改始终不执行，现场仅用户在测试会话中批准并操作。
3. 不新增通用注入/模拟操作/跨通道回退；不自动重投可能已提交的请求；不以任意同文、旧回执或窗口标题代替归属。不扩权限、不降测试门槛、不放宽预算，无须新增依赖。严禁真实账本迁移测试；采集域修改前停 dev 或使用影子 TUVIS_HOME，使用复制的脱敏/合成测试库。
4. 保留主线 v0.7.3 已合并的 #232/#243/#229/#230（尤其 OpenCode 原连接、手机书签、Codex 屏障、用量兼容）；不强推、不改历史、不移除用户的其他工作树。在分支合并前记录 dirty/untracked、备份候选与证据（不把秘密加入 Git）。任何无法确认的覆盖必须停下该项而非覆盖。
5. 产品文案 zh/en 同步；工具、平台、形态、动作和限制单独显示。技术验收不是功能/产品验收；自动化可标 PASS-AUTO；真实宿主必须给 PASS-NATIVE（精确 SHA/平台/工具版本/普通构建和实际观察）或 PENDING-NATIVE；条件限制写 BLOCKED-CONTRACT/F/H，失败写 FAIL，不在同一列混填。
6. 每一 task 新鲜子代理实现，独立 reviewer 核对规格和源码再核对测试/功能，review FAIL 返工再审；每 task 一个或少量独立提交。优先 GPT-6.2 Astra Ultra 或当前可用同等级；不能用 reviewer 自述替代证据。每任务保存 RED/GREEN 原始输出摘要、产品操作入口、预期/实测 UI、边界、提交 SHA。自动化不能证明实际环境的保留空格，由用户真机签。
7. 运行命令从仓库根目录（前端 `pnpm exec vitest run ...`）；Rust 统一 `cd src-tauri && cargo test --locked --lib -- <test-filter>`，若目标函数落集成套件，用现有真实入口及 `cargo test --locked --test <target> -- <filter>`。新增测试名（本计划以 `agy_remed_*` 唯一前缀）为明确目标；先定位现有断言或添加同名测试，不要求重写 fixture。确切接口以 T00 当前候选既存类型为准；签名在本计划仅对必要新增契约定义，示例断言为测试规格，不是可直接编译的假 fixture。无匹配测试、0 tests、跳过均不算 PASS。
8. 完成后不改 PR 为 ready，不合并，不发布；推送规范提交与证据，交独立全局审查者。仅有源码完成而现场未通过时如实交工程候选，不能签最终全功能。

## Review Focus（跨 Task 反例，均进入对应测试）

- T01/T02：未知结束、旧墓碑、丢响应、迟到确认、同文新修订、刷新/配对撤销不清错稿，不形成额外提交。
- T03/T04：原 App 退场但缓存未过期；无帧可信 CLI 正式记录；明确不可读 vs 短时网络故障；迟到请求不得恢复旧正文/文件。
- T05/T06：A/B 项目迟到结果、全局同名与插件/历史同时存在；同名异包、大小写敏感旧普通插件及历史链接，避免跨源误写/删除。
- T08/T09/T10：仍有新鲜静默证据 vs 不可核；第 17 个独有待办；迟到正式思考分项不改变总量、用量或费用；切账号失败不显旧时间。
- T11/T12/T14–T17：未创建/已退出/仍未知三状态，双设备、原位注销、同目录不同原窗，未确认操作不重放、未知不可强行解锁；无官方证据时按操作隐藏或诚实禁用。

## 文件/责任地图与依赖

| 责任 | 既有实现位置 | Tasks |
|---|---|---|
| 集成与候选差异 | Git、原始 docs、PR、main；审计报告 §3/§8 | T00 |
| 动作结果与草稿/正式回读 | `src/mobile/antigravity/{useAction,drafts,markers,Composer}.ts[x]`；`src-tauri/src/remote/antigravity_control/dispatch.rs`、`services/antigravity_control/receipt.rs` | T01–T02、T11–T12 |
| 会话只读 | `src-tauri/src/remote/antigravity.rs`、`src/mobile/AntigravityDetail.tsx` 与 API | T03–T04 |
| 资源与发现 | `src-tauri/src/services/resource/antigravity/`；`src/components/resources/AntigravityResources.tsx`；普通资源 manifest/skill | T05–T07 |
| 监控、用量及 D21 | `monitor/antigravity/`、`adapter/antigravity.rs`、`services/usage/`、`database/dao/antigravity_usage.rs`、`remote/antigravity_create.rs` | T08–T10、T13 |
| 操作资格与已有队列/材料、控制界面 | AGY 既有 control、outbox、uploads、pending；`src/mobile/antigravity/` | T14–T17（只在正式证据足够且获准时实施） |
| 回归与交付 | 原 CI、tests、产品手册、capability matrix、证据 | T18–T19 |

执行顺序严格 T00→T01→…→T19。独立 blocked 任务如 T14–17，只在保守关闭、未触及其他 task 公共契约的前提下进入后续可收口项，最终必须显式列为未完成。不因外部阻塞吞掉独立 bug 修复。T18 必须在最终集成候选后完成，而非沿用旧绿 CI。

## 测试记录约定

在 `docs/engineering/evidence/antigravity/2027-01-02-pr231-remediation-results.md` 新建台账，逐 Task 记录：基线/实施 SHA、RED 命令及失败断言、GREEN 命令与通过数、独立 review 结论和证据、产品用例入口/操作/可见结果、AUTO/NATIVE/BLOCKED、未覆盖项、是否新增手工验收，及下一任务是否获准继续。每阶段 commit 后更新台账。在测试描述中的 `assert` / `expect` 是精准断言，按现有 harness 的实际变量名落地；不得只断言 mock 被调用、仅检查源代码字符串或截图存在。

### Task T00: 冻结本机候选并对齐主线（集成 gate）

**需求覆盖：** Audit §1、§3、§5.0、X11/X12、R7/R7.1 全部待集成项目

**Files:** AGENTS.md、docs/MASTER-PLAN.md（仅读）；当前工作区与 origin/main；新增 evidence 台账

**Interfaces:** 输入：远端 PR 最新 SHA、本地 R7/R7.1 文件及实际 main；输出：G0 真实合并候选 SHA + R7 差异范围/缺失清单 + 150 行映射初版。

- [ ] **Step 1 建立证据基线/验收清单** — 不编造 RED。先在本机只读记录 R7 候选是否存在、dirty/untracked、lineage、原报告中 K01–04/T01–24、R01–20 与两项自述 P0 的逐项现状。用 `git status --short`、`git rev-parse HEAD`、`git diff --stat`、`git ls-files --others --exclude-standard` 强制区分已提交与未跟踪；保护用户工作。
- [ ] **Step 2 运行并记录实际结果** — Run: `git fetch origin main`；`gh pr view 231 --json headRefName,headRefOid,baseRefName,mergeable,isDraft`；`git merge-base HEAD origin/main`；`git diff --check`；合并后 `git merge-base --is-ancestor origin/main HEAD` (exit 0) 与 `git status --short`。。期望获得基线或验收真实结果，不虚构失败。
- [ ] **Step 3 按证据执行门禁** — 从干净、受控工作位置获取原 PR 分支。若 R7/R7.1 在原工作树，先由本机保存明确可审查快照/有边界的提交，逐项核对与 PR 远端文档再以不覆盖方式集成；若不存在先记录。合并最新 origin/main，而非重放旧 R6。逐路径核对报告列出的 30 冲突与所有 79 重叠（按新基线重算），重点 server/API/pairing/usage/SessionDetail/i18n 与 main 的 #243。禁止全量 ours/theirs、reset --hard、clean、force push。
- [ ] **Step 4 技术门禁** — 重新运行 Step 2 命令及受影响原套件，预期无新增失败、无新增 skip。提交图含最新 main 及远端 PR 文档；无未合并路径、无脏工作树、无漏文件；baseline quick check 和现有 AGY targeted suites 实际结果记录；对 R7 purported fixes 有源码和负例证据而非陈述。
- [ ] **Step 5 功能/产品验收** — 原分支的旧功能入口与 v0.7.3 现有工具仍可打开；基线候选可由第二个人检出，明确哪些 R7 工作已集成/未找到；不能把不在远端的代码当交付。 定位实际入口、运行产品级自动化；涉及真实设备/原生权限的标 PENDING-NATIVE 或 BLOCKED，并说明需要用户进行何种安全测试，禁止代签。
- [ ] **Step 6 独立 Review、返工、提交** — reviewer 按该任务原需求、当前候选 diff、Step 1–5 证据逐项给 PASS/NEEDS FIXES/BLOCKED；失败退回修复与重验。核对 `git diff --check`、`git status --short` 后只添加本任务文件与证据，`git commit -m "fix(agy): T00 integration gate"`（纯文档/无代码用 docs/test/chore 前缀，已完成不造空提交）。G0 必须由独立 reviewer 签署 exact SHA；若尚有不可安全解决的冲突，暂停该阶段，不启动其它编码。

### Task T01: 动作核对与草稿清除语义（P1）

**需求覆盖：** P4b 文本 S12/S13/S14/S20；Audit §2.1，第二轮旧墓碑

**Files:** src/mobile/antigravity/useAction.ts, drafts.ts, markers.ts；tests/mobile/AntigravityComposer.test.tsx, antigravityUseActionR4.test.tsx

**Interfaces:** 保留 useDraft 的现有 owner/actionId/revision 关联；拆分明确交付的 confirmed(actionId: string) 与无交付确认的中性结束；后者不可调用 confirmed。既有后端 unknown 不改称 delivered。

- [ ] **Step 1 编写失败测试（RED）** — agy_remed_end_check_keeps_draft：unknown+manualNotObserved 和历史 notSent+manualNotObserved，从 POST 及丢响应后的 GET 分别进入，expect(原文).toBe(原提交全文)，expect(原附件列表).toEqual(提交前列表)，expect(写入次数).toBe(1)；已编辑新版保持，肯定送达只清原提交修订。
- [ ] **Step 2 运行并记录实际结果** — Run: `pnpm exec vitest run tests/mobile/AntigravityComposer.test.tsx tests/mobile/antigravityUseActionR4.test.tsx -t agy_remed`（新增或明确重命名相应真实入口测试）；随后同两文件全跑。。未修版本应在上述精确业务断言失败，而非编译/环境失败；若 G0 已修，追加对应反例并证明现代码通过，记录 VERIFIED/NO-CHANGE。
- [ ] **Step 3 最小实现** — 只调整动作结算到 UI 的分类：未观察到仅关闭核对状态并保留原文材料；送达回执才清相符的原修订，旧回执不可波及新稿；为旧测试错误预期作有理由的修正。
- [ ] **Step 4 运行 GREEN 及技术验收** — 重新运行 Step 2 命令及受影响原套件，预期无新增失败、无新增 skip。分别模拟肯定、否定、unknown、旧墓碑、404 未登记、GET 迟到和换卡；检查单次原请求，保留现有权限约束；真实 Composer route 中断言文本和按钮。
- [ ] **Step 5 功能/产品验收** — 手机发送后网络断开→核对→选择未观察到，原材料可以继续编辑、没有自动再发；明确送达时原稿清理，输入下一条时不会被旧回执清掉。 定位实际入口、运行产品级自动化；涉及真实设备/原生权限的标 PENDING-NATIVE 或 BLOCKED，并说明需要用户进行何种安全测试，禁止代签。
- [ ] **Step 6 独立 Review、返工、提交** — reviewer 按该任务原需求、当前候选 diff、Step 1–5 证据逐项给 PASS/NEEDS FIXES/BLOCKED；失败退回修复与重验。核对 `git diff --check`、`git status --short` 后只添加本任务文件与证据，`git commit -m "fix(agy): T01 remediation and acceptance"`（纯文档/无代码用 docs/test/chore 前缀，已完成不造空提交）。

### Task T02: 真实整页刷新保稿与隐私生命周期（P2）

**需求覆盖：** P4b S15/S16/R6 T08/T12，X02/X04

**Files:** src/mobile/antigravity/drafts.ts, markers.ts, Composer.tsx, useAction.ts；src/mobile/App.tsx；tests/mobile/AntigravityRecovery.test.tsx, AntigravityComposer.test.tsx；tests/browser/antigravity-workspace.tsx

**Interfaces:** 输入为 T01 的原 owner、revision 与 pairing epoch；输出仅为本机合规的原稿恢复与核对状态，不持久化附件内容/凭据/真实绝对路径。沿用现有 pairing epoch 信号和最小生命周期；隐私策略若不允许文本持久化则明确限制与用户可见提示，不能宣称完整恢复。

- [ ] **Step 1 编写失败测试（RED）** — agy_remed_reload_preserves_same_scope：真实新 JS 文档重新建构（不是同组件 remount）后仍有未登记原稿/动作标记；expect(自动提交).toBe(0)；切换 host/device/pairing/window 后 expect(旧稿).toBeEmpty；已过期附件显示重选，不恢复二进制。
- [ ] **Step 2 运行并记录实际结果** — Run: `pnpm exec vitest run tests/mobile/AntigravityRecovery.test.tsx tests/mobile/AntigravityComposer.test.tsx -t agy_remed`；现有 browser workspace 演示/测试入口做真正 reload，记录 URL 与操作计数。。未修版本应在上述精确业务断言失败，而非编译/环境失败；若 G0 已修，追加对应反例并证明现代码通过，记录 VERIFIED/NO-CHANGE。
- [ ] **Step 3 最小实现** — 保留原 Map 快路径，按批准的本机存储策略提供最小 scoped 恢复；与 markers 的动作核对隔离；存储失败不暗示已保存，退出/撤权清理，恢复不得触发提交。
- [ ] **Step 4 运行 GREEN 及技术验收** — 重新运行 Step 2 命令及受影响原套件，预期无新增失败、无新增 skip。含旧格式、容量上限、存储不可用、配对换代、跨窗口、刷新前后编辑版本，read-only 测试使用临时浏览器 profile。
- [ ] **Step 5 功能/产品验收** — 手机重载、应用重新挂载、切回同一原会话能找回允许保留的未发稿，附件过期有说明；重配对和不同会话不能看到原稿；无自动重发。 定位实际入口、运行产品级自动化；涉及真实设备/原生权限的标 PENDING-NATIVE 或 BLOCKED，并说明需要用户进行何种安全测试，禁止代签。
- [ ] **Step 6 独立 Review、返工、提交** — reviewer 按该任务原需求、当前候选 diff、Step 1–5 证据逐项给 PASS/NEEDS FIXES/BLOCKED；失败退回修复与重验。核对 `git diff --check`、`git status --short` 后只添加本任务文件与证据，`git commit -m "fix(agy): T02 remediation and acceptance"`（纯文档/无代码用 docs/test/chore 前缀，已完成不造空提交）。

### Task T03: 后端正文/文件统一只读资格（P1）

**需求覆盖：** P4a-02/03/07/08/09/10/12/14/15，X01

**Files:** src-tauri/src/remote/antigravity.rs（can_read_live、resolve、page/preview）、remote/antigravity/tests_r4_wp2.rs、remote/server/tests/antigravity_readonly.rs

**Interfaces:** 使用现有页/预览绑定与 RecordAssessment，区分活实例、verified_record、归档和主机级官方交接，统一只读判定；产品写资格完全不受此变更影响。

- [ ] **Step 1 编写失败测试（RED）** — agy_remed_read_consistent：App 活帧缓存内已退出→正文/文件不可读；CLI 无窗帧而确有同源 verified_record→合法列出的受支持文件可读；证据失效或目标改变→拒绝；官方 App 主机链接在原窗退出仍可用，绝不授予读/写。
- [ ] **Step 2 运行并记录实际结果** — Run: `cd src-tauri && cargo test --locked --lib -- agy_remed_read_consistent`；`cargo test --locked --lib -- antigravity_readonly`；现有 redirect/归档 suite 一并回归。。未修版本应在上述精确业务断言失败，而非编译/环境失败；若 G0 已修，追加对应反例并证明现代码通过，记录 VERIFIED/NO-CHANGE。
- [ ] **Step 3 最小实现** — 把 App live 核验和主机级跳转分开；page 与 preview 消费同一现有只读契约（不放宽文件具体身份和设备授权）；读前/后拒绝失效。禁止借读权限开启控制。
- [ ] **Step 4 运行 GREEN 及技术验收** — 重新运行 Step 2 命令及受影响原套件，预期无新增失败、无新增 skip。真实路由 fixture 核验 200 正文/授权文件、失权时有效拒绝以及旧记录/归档保留合规；增加路径/句柄身份变化与并发撤权回归。
- [ ] **Step 5 功能/产品验收** — 同一条合法正文里的可预览文件可以打开；App 已关闭不会继续显示为活会话；官方网页交接正常，旧 CLI 不虚构官方深链。 定位实际入口、运行产品级自动化；涉及真实设备/原生权限的标 PENDING-NATIVE 或 BLOCKED，并说明需要用户进行何种安全测试，禁止代签。
- [ ] **Step 6 独立 Review、返工、提交** — reviewer 按该任务原需求、当前候选 diff、Step 1–5 证据逐项给 PASS/NEEDS FIXES/BLOCKED；失败退回修复与重验。核对 `git diff --check`、`git status --short` 后只添加本任务文件与证据，`git commit -m "fix(agy): T03 remediation and acceptance"`（纯文档/无代码用 docs/test/chore 前缀，已完成不造空提交）。

### Task T04: 前端明确不可读时统一清理（P1）

**需求覆盖：** P4a-11、P4a-05/06；X02

**Files:** src/mobile/AntigravityDetail.tsx, api.ts, antigravity/Files.tsx；tests/mobile/AntigravityDetail.test.tsx, antigravityDetailR4.test.tsx

**Interfaces:** 输入为 T03 只读结果及现有 HTTP/业务 reason；输出为空正文、文件、复制/预览与当前请求失效；网络临时失败分支不当正式否决。

- [ ] **Step 1 编写失败测试（RED）** — agy_remed_unreadable_clears_all：先加载旧正文+文件+预览，后文件调用 HTTP 200 且 read!==true 或 reason!=recorded→expect(旧正文/复制/预览/文件).not.toBeVisible；旧迟到页不能恢复；临时 503 可保留经确认正文但标 stale；HTTP 403/409 保持原强清理。
- [ ] **Step 2 运行并记录实际结果** — Run: `pnpm exec vitest run tests/mobile/AntigravityDetail.test.tsx tests/mobile/antigravityDetailR4.test.tsx -t agy_remed`；两文件全跑。。未修版本应在上述精确业务断言失败，而非编译/环境失败；若 G0 已修，追加对应反例并证明现代码通过，记录 VERIFIED/NO-CHANGE。
- [ ] **Step 3 最小实现** — 把明确不可读统一到现有清理通道，保持同会话新权威读取恢复、归档/官方交接自身状态独立。增量完整步/轮询如原生不支持流式就明确文案，不伪造流；保持既有分页上限。
- [ ] **Step 4 运行 GREEN 及技术验收** — 重新运行 Step 2 命令及受影响原套件，预期无新增失败、无新增 skip。以 route mock 驱动真实页面、验证旧请求不能更新 DOM，分页/最新完整步恢复正常；不将网络错误当撤权。
- [ ] **Step 5 功能/产品验收** — 用户点开文件后若当前会话已不可读，正文和预览同步消失；稍后重新获得合法读取可恢复；临时断网状态有明确说明。 定位实际入口、运行产品级自动化；涉及真实设备/原生权限的标 PENDING-NATIVE 或 BLOCKED，并说明需要用户进行何种安全测试，禁止代签。
- [ ] **Step 6 独立 Review、返工、提交** — reviewer 按该任务原需求、当前候选 diff、Step 1–5 证据逐项给 PASS/NEEDS FIXES/BLOCKED；失败退回修复与重验。核对 `git diff --check`、`git status --short` 后只添加本任务文件与证据，`git commit -m "fix(agy): T04 remediation and acceptance"`（纯文档/无代码用 docs/test/chore 前缀，已完成不造空提交）。

### Task T05: 项目/插件/历史 MCP 可见性（P1）

**需求覆盖：** P1 项目/插件/历史 MCP、插件贡献、X05；Audit §8 Finding 1

**Files:** src/components/resources/AntigravityResources.tsx、ResourceByToolView.tsx、ResourceKindDialog.tsx；src-tauri/src/services/resource/antigravity/discovery.rs；tests/antigravityResources.test.tsx

**Interfaces:** 使用已有 byKind.mcps/Source DTO、全局 mcp.servers、projectId 及请求序号，产出非全局只读列表；全局写 API 不变化。

- [ ] **Step 1 编写失败测试（RED）** — agy_remed_mcp_sources_visible：全局、项目 A 与 B、插件、历史均有同名 svc，expect(每个来源 badge 和 conflict).toBeVisible；外部行无编辑/删除/启停；A 请求迟到不覆盖 B，损坏条目有状态。
- [ ] **Step 2 运行并记录实际结果** — Run: `pnpm exec vitest run tests/antigravityResources.test.tsx -t agy_remed_mcp_sources_visible`；完整资源与预设测试。。未修版本应在上述精确业务断言失败，而非编译/环境失败；若 G0 已修，追加对应反例并证明现代码通过，记录 VERIFIED/NO-CHANGE。
- [ ] **Step 3 最小实现** — 渲染已有非全局 byKind.mcps，不复制全局表单；外部弹窗/类型入口和 compact-card 计数使用同一来源数据；真实连接状态未知时明确未知。
- [ ] **Step 4 运行 GREEN 及技术验收** — 重新运行 Step 2 命令及受影响原套件，预期无新增失败、无新增 skip。由资源正常入口选择项目，验证请求参数与可见行；对全局修改的调用仅全局文件发生；外部来源 fixture 前后内容相同。
- [ ] **Step 5 功能/产品验收** — 用户能从资源页看清每个 MCP 来源、重名和损坏，理解删全局不代表其他来源消失，项目切换不卡回旧数据。 定位实际入口、运行产品级自动化；涉及真实设备/原生权限的标 PENDING-NATIVE 或 BLOCKED，并说明需要用户进行何种安全测试，禁止代签。
- [ ] **Step 6 独立 Review、返工、提交** — reviewer 按该任务原需求、当前候选 diff、Step 1–5 证据逐项给 PASS/NEEDS FIXES/BLOCKED；失败退回修复与重验。核对 `git diff --check`、`git status --short` 后只添加本任务文件与证据，`git commit -m "fix(agy): T05 remediation and acceptance"`（纯文档/无代码用 docs/test/chore 前缀，已完成不造空提交）。

### Task T06: Skill 真实识别、元数据、冲突与禁用说明（P2）

**需求覆盖：** P1 Skill 发现/同名/skills.json/禁用/Plugin 贡献，Audit §8 次级1–5中的资源部分

**Files:** src-tauri/src/services/resource/antigravity/{discovery,mod,actions}.rs；src/components/resources/AntigravityResources.tsx, AntigravityMatrixScopeDialog.tsx；tests/antigravityResources.test.tsx

**Interfaces:** 保持现有 Source/受管整包 digest；正常 Skill 必须有有效 SKILL.md；同名不作为实体身份，未知/损坏为独立诊断；清单只读。

- [ ] **Step 1 编写失败测试（RED）** — agy_remed_skill_inventory：普通空目录非正常 Skill，真实 SKILL.md 描述可见；同名同包为已入库，同名异包显示冲突、不自动覆盖；全局/项目清单不同、撤销受管分配后外部实际仍在，UI 提示其他来源可能生效。
- [ ] **Step 2 运行并记录实际结果** — Run: `cd src-tauri && cargo test --locked --lib -- agy_remed_skill_inventory`；`pnpm exec vitest run tests/antigravityResources.test.tsx -t agy_remed`。。未修版本应在上述精确业务断言失败，而非编译/环境失败；若 G0 已修，追加对应反例并证明现代码通过，记录 VERIFIED/NO-CHANGE。
- [ ] **Step 3 最小实现** — 保留现有身份与包校验；只读解析已允许的清单信息，真实生效未知不得猜优先级；仓库项合并后重新区分冲突；显示描述/原因和撤销提示。
- [ ] **Step 4 运行 GREEN 及技术验收** — 重新运行 Step 2 命令及受影响原套件，预期无新增失败、无新增 skip。合成目录和 SKILL.md、同名双来源、断链仅诊断、路径隔离；受管 copy/hash 回滚继续绿色。
- [ ] **Step 5 功能/产品验收** — 资源页不把空目录当 Skill，不把同名不同包误标已导入；可以看到 description 和外部来源提示，解除分配不声称彻底禁用。 定位实际入口、运行产品级自动化；涉及真实设备/原生权限的标 PENDING-NATIVE 或 BLOCKED，并说明需要用户进行何种安全测试，禁止代签。
- [ ] **Step 6 独立 Review、返工、提交** — reviewer 按该任务原需求、当前候选 diff、Step 1–5 证据逐项给 PASS/NEEDS FIXES/BLOCKED；失败退回修复与重验。核对 `git diff --check`、`git status --short` 后只添加本任务文件与证据，`git commit -m "fix(agy): T06 remediation and acceptance"`（纯文档/无代码用 docs/test/chore 前缀，已完成不造空提交）。

### Task T07: 独占预设例外与普通插件卸载兼容（P2）

**需求覆盖：** P1 独占预设、X05/X06/X07、Audit R1/R2

**Files:** src-tauri/src/services/resource/antigravity/{preset,package}.rs；commands/manifest.rs；services/skill/repo_tx.rs；src/components/presets/{PresetPreviewDialog,ApplyConfirmDialog}.tsx；tests/antigravityPresetIntegration.test.tsx

**Interfaces:** 保留既有受管变更/事务；只读例外列表表示未管理的来源；普通资源安装与卸载契约需对称，未知来源仍不可随意删除，现有保护不降。

- [ ] **Step 1 编写失败测试（RED）** — agy_remed_preset_exceptions_and_resource_exit：预览列出项目/插件/兼容等不可控来源，确认后内容不变；普通新包能卸载，既有大小写差异包与历史链接安全退场或明确可执行恢复，链接目标/其他工具不变；中断回滚；大包并发看板/设置得到实际延迟数据。
- [ ] **Step 2 运行并记录实际结果** — Run: `cd src-tauri && cargo test --locked --lib -- agy_remed_preset_exceptions_and_resource_exit`；`pnpm exec vitest run tests/antigravityPresetIntegration.test.tsx -t agy_remed`，再完整资源回归。。未修版本应在上述精确业务断言失败，而非编译/环境失败；若 G0 已修，追加对应反例并证明现代码通过，记录 VERIFIED/NO-CHANGE。
- [ ] **Step 3 最小实现** — 只在现有范围中增加预览例外；区分受管整包与普通安全卸载，不跟随外部链接，不改变其他工具的数据。先测共享锁的 I/O 延迟，若实测超过既有预算才按事务边界缩短锁占用；无事实不大改。
- [ ] **Step 4 运行 GREEN 及技术验收** — 重新运行 Step 2 命令及受影响原套件，预期无新增失败、无新增 skip。case-sensitive 卷 fixture 对照大小写不敏感卷，真实文件系统失败/回滚；预设中所有不可控文件哈希不变，DB 数据守恒，记录并发延迟及原预算。
- [ ] **Step 5 功能/产品验收** — 用户确认独占预设前看见仍可能存在的来源；一般插件可正常移除，异常项给出明确保留原因与处理指引，其他插件与看板不受扰。 定位实际入口、运行产品级自动化；涉及真实设备/原生权限的标 PENDING-NATIVE 或 BLOCKED，并说明需要用户进行何种安全测试，禁止代签。
- [ ] **Step 6 独立 Review、返工、提交** — reviewer 按该任务原需求、当前候选 diff、Step 1–5 证据逐项给 PASS/NEEDS FIXES/BLOCKED；失败退回修复与重验。核对 `git diff --check`、`git status --short` 后只添加本任务文件与证据，`git commit -m "fix(agy): T07 remediation and acceptance"`（纯文档/无代码用 docs/test/chore 前缀，已完成不造空提交）。

### Task T08: P0 两端版本与状态真实呈现（P2）

**需求覆盖：** P0 8 项、P1 真实资源生效 G/B；Audit 次级1

**Files:** src-tauri/src/adapter/antigravity.rs, commands/settings.rs；src/pages/settings.tsx、src/components/resources/AntigravityResources.tsx；tests/settings/antigravityRemoteSettings.test.tsx

**Interfaces:** 现有 App/CLI installed bool 扩充各自可读版本或 unknown reason，复用既有安全检测；不从版本推出写资格，不执行未核验二进制。

- [ ] **Step 1 编写失败测试（RED）** — agy_remed_install_versions：两端不同版本分别展示；单端、无版本、旧 Gemini/IDE 共存，各自只读状态真实；安装状态不改变能力/授权。
- [ ] **Step 2 运行并记录实际结果** — Run: `cd src-tauri && cargo test --locked --lib -- agy_remed_install_versions`；`pnpm exec vitest run tests/settings/antigravityRemoteSettings.test.tsx -t agy_remed`。。未修版本应在上述精确业务断言失败，而非编译/环境失败；若 G0 已修，追加对应反例并证明现代码通过，记录 VERIFIED/NO-CHANGE。
- [ ] **Step 3 最小实现** — DTO 与 settings/resource UI 同源传播版本与缺失原因；一端失败不隐藏另一端。添加双平台现场清单，不自动设置真实宿主。
- [ ] **Step 4 运行 GREEN 及技术验收** — 重新运行 Step 2 命令及受影响原套件，预期无新增失败、无新增 skip。四组安装状态 + 可信版本来源与无证拒绝测试；现有工具检测回归；真实安装共存另列 PENDING-NATIVE。
- [ ] **Step 5 功能/产品验收** — 设置页可一眼看到实际双端版本、安装及未知原因；不会把检测到工具误称为可控制，Gemini/旧 IDE 不污染。 定位实际入口、运行产品级自动化；涉及真实设备/原生权限的标 PENDING-NATIVE 或 BLOCKED，并说明需要用户进行何种安全测试，禁止代签。
- [ ] **Step 6 独立 Review、返工、提交** — reviewer 按该任务原需求、当前候选 diff、Step 1–5 证据逐项给 PASS/NEEDS FIXES/BLOCKED；失败退回修复与重验。核对 `git diff --check`、`git status --short` 后只添加本任务文件与证据，`git commit -m "fix(agy): T08 remediation and acceptance"`（纯文档/无代码用 docs/test/chore 前缀，已完成不造空提交）。

### Task T09: 会话状态未知、子待办有界公平及通知（P2）

**需求覆盖：** P2 S05/S15/S19/S20，其他 S01–S20 回归

**Files:** src-tauri/src/monitor/antigravity/{status,current,discovery}.rs；src-tauri/src/adapter/antigravity.rs；src/components/sessions/SessionCard.tsx, src/hooks/useNotification.ts；tests/notification/antigravityNotify.test.tsx

**Interfaces:** 沿用 StatusEvalInput/EvaluatedStatus 与已有每卡 16/每库步数上限；复查未获证 ≠ 明确空，状态未知不报绿或新红；已知待办优先且跨轮有界覆盖。

- [ ] **Step 1 编写失败测试（RED）** — agy_remed_status_uncertain_and_child17：新鲜工作证据长静默仍运行；旧证据+复查失败显示 unknown、不得发完成通知；前16无待办、第17仅DB有待办，在有界多轮最终发现；重新复查为空才恢复，连续不同红对象分别提示。
- [ ] **Step 2 运行并记录实际结果** — Run: `cd src-tauri && cargo test --locked --lib -- agy_remed_status_uncertain_and_child17`；`pnpm exec vitest run tests/notification/antigravityNotify.test.tsx`。。未修版本应在上述精确业务断言失败，而非编译/环境失败；若 G0 已修，追加对应反例并证明现代码通过，记录 VERIFIED/NO-CHANGE。
- [ ] **Step 3 最小实现** — 区分可靠新鲜、肯定无待办、未知三档；调整现有子扫描遍历公平性，保留预算不无限扫描；父子状态、老代际和通知去重继续使用原契约。
- [ ] **Step 4 运行 GREEN 及技术验收** — 重新运行 Step 2 命令及受影响原套件，预期无新增失败、无新增 skip。fixture 记录每轮实际 I/O 数量、有界覆盖、无误绿和重复通知；24h边界、重启恢复、子停止不结束父、statusline/Hook 共存回归。
- [ ] **Step 5 功能/产品验收** — 用户不再把不可核实的旧黄误认为确定运行；较后子任务独有待办可被发现并红灯；真实完成通知与旧窗口区分。真宿主误红漏红、延迟另验。 定位实际入口、运行产品级自动化；涉及真实设备/原生权限的标 PENDING-NATIVE 或 BLOCKED，并说明需要用户进行何种安全测试，禁止代签。
- [ ] **Step 6 独立 Review、返工、提交** — reviewer 按该任务原需求、当前候选 diff、Step 1–5 证据逐项给 PASS/NEEDS FIXES/BLOCKED；失败退回修复与重验。核对 `git diff --check`、`git status --short` 后只添加本任务文件与证据，`git commit -m "fix(agy): T09 remediation and acceptance"`（纯文档/无代码用 docs/test/chore 前缀，已完成不造空提交）。

### Task T10: 迟到计量分项及 CLI 额度时间（P2）

**需求覆盖：** P3 U08/U21、U01–U23 守恒/限制回归

**Files:** src-tauri/src/monitor/antigravity/transcript.rs，database/dao/antigravity_usage.rs，services/usage/collectors/antigravity.rs；src/components/usage/AntigravityQuota.tsx；tests/usage/antigravity-quota.test.tsx

**Interfaces:** 沿用 IdentifiedCall/claim 与正式稳定身份；只补原记录缺失的可信 thinking/response 分项，已知冲突不覆盖；额度 success snapshot 与时间同生命周期。

- [ ] **Step 1 编写失败测试（RED）** — agy_remed_late_parts_no_rebill：同一稳定调用 first thinking=None,response=None，后有可信分项，assert(明细补全); assert(四桶、请求数、费用、日期、端维度与补前完全相等)；反向重放、冲突值不覆盖。agy_remed_quota_error_time：先成功再切账号失败，无旧余额或误导“已更新”，再次成功日期属于新快照。
- [ ] **Step 2 运行并记录实际结果** — Run: `cd src-tauri && cargo test --locked --lib -- agy_remed_late_parts_no_rebill`；`pnpm exec vitest run tests/usage/antigravity-quota.test.tsx -t agy_remed_quota_error_time`。。未修版本应在上述精确业务断言失败，而非编译/环境失败；若 G0 已修，追加对应反例并证明现代码通过，记录 VERIFIED/NO-CHANGE。
- [ ] **Step 3 最小实现** — 在原事务的同一身份路径补空分项，不改变四桶和聚合、不重算费率；时间随额度快照原子清理/成功更新。无可信实时流式字段继续留空。历史扫描性能风险先量化而非截断历史，归属先收集官方真值不自行猜。
- [ ] **Step 4 运行 GREEN 及技术验收** — 重新运行 Step 2 命令及受影响原套件，预期无新增失败、无新增 skip。新库/旧游标/重采/双端副本/冲突/未归属/原账本总量逐项对照；额度账户失败与首次失败，不读取其他账号、保留手动查询；不得使用真实账本。
- [ ] **Step 5 功能/产品验收** — 用户看到可解释的输出分项、总计和费用不重复；额度刷新失败不会把上次账户的时间当本次结果。真账号/1.5.22+ 手动官方数据现场独立验证，可信新版本可作补充，不改用户 statusline。 定位实际入口、运行产品级自动化；涉及真实设备/原生权限的标 PENDING-NATIVE 或 BLOCKED，并说明需要用户进行何种安全测试，禁止代签。
- [ ] **Step 6 独立 Review、返工、提交** — reviewer 按该任务原需求、当前候选 diff、Step 1–5 证据逐项给 PASS/NEEDS FIXES/BLOCKED；失败退回修复与重验。核对 `git diff --check`、`git status --short` 后只添加本任务文件与证据，`git commit -m "fix(agy): T10 remediation and acceptance"`（纯文档/无代码用 docs/test/chore 前缀，已完成不造空提交）。

### Task T11: 发送确认与连续交互的权威证据（P1）

**需求覆盖：** P4b S01–S12/S17–S21、#234 阶段1/2、未推送 R7 两项自述风险

**Files:** src-tauri/src/remote/antigravity_control/dispatch.rs、services/antigravity_control/receipt.rs；src/mobile/antigravity/useAction.ts；tests/mobile/antigravityUseActionR4.test.tsx；现有 agy_r6_flow 集成 fixture

**Interfaces:** 复用已存在的动作登记、原有正式确认和 T01 草稿语义；区分未送出/受理/可证送达/生效/未知，绝不把同文观察、普通 HTTP 200 或 fixture 判为交付。真实开放须另行审核（T14）。

- [ ] **Step 1 编写失败测试（RED）** — agy_remed_no_false_receipt：同目录 A/B、同文由用户本地输入、多次相同文、旧回合/迟到回执及两个设备竞态，模拟正式证据不能归属时 assert(仍 unknown/observed), assert(无清稿/无重投)；可证的原动作才确认且只影响其修订。
- [ ] **Step 2 运行并记录实际结果** — Run: `cd src-tauri && cargo test --locked --lib -- agy_remed_no_false_receipt`；`pnpm exec vitest run tests/mobile/antigravityUseActionR4.test.tsx tests/mobile/AntigravityComposer.test.tsx`；已登记原生 fixture 仅在隔离条件执行。。未修版本应在上述精确业务断言失败，而非编译/环境失败；若 G0 已修，追加对应反例并证明现代码通过，记录 VERIFIED/NO-CHANGE。
- [ ] **Step 3 最小实现** — 先比对真实 R7 的原动作核对状态，尽量保留其已证明修复；只有现有可信原生契约能建立同一动作归属时，才在现有权威回读链完成状态推进；缺证据仍保留 unknown 并建议用户检查原窗。不新增通用注入或另一路写。
- [ ] **Step 4 运行 GREEN 及技术验收** — 重新运行 Step 2 命令及受影响原套件，预期无新增失败、无新增 skip。生产 handler + DAO 的单次、重复提交、拒绝、丢响应/回读反例覆盖；确认与清稿独立；双端测试记录区分 fixture/真实。
- [ ] **Step 5 功能/产品验收** — 一次合法操作收到明确可归属结果时才显示已送达；连续两轮能区分不同动作，若原生证据不足则界面如实不确认且稿件可保留，不声称正式版已接通。 定位实际入口、运行产品级自动化；涉及真实设备/原生权限的标 PENDING-NATIVE 或 BLOCKED，并说明需要用户进行何种安全测试，禁止代签。
- [ ] **Step 6 独立 Review、返工、提交** — reviewer 按该任务原需求、当前候选 diff、Step 1–5 证据逐项给 PASS/NEEDS FIXES/BLOCKED；失败退回修复与重验。核对 `git diff --check`、`git status --short` 后只添加本任务文件与证据，`git commit -m "fix(agy): T11 remediation and acceptance"`（纯文档/无代码用 docs/test/chore 前缀，已完成不造空提交）。

### Task T12: 双失联恢复、资源占用与旧库唯一性（P1/P2）

**需求覆盖：** P4b S16/S19、Audit §2.7、X08

**Files:** src-tauri/src/database/dao/antigravity_control.rs, antigravity_control/client.rs；services/antigravity_control/transport/supervisor/observe.rs；database/schema.rs；remote/antigravity_control/dispatch.rs

**Interfaces:** 沿用现有唯一派发/hold/终态合同；三类：有证未创建、有证已退出、仍不确定；最后一类绝不强释。仅为有可信事实的恢复复用现有路径；对重复 schema 写仅按版本事务校正，保留唯一性约束。

- [ ] **Step 1 编写失败测试（RED）** — agy_remed_hold_recovery：确定未创建/确定退出与监督者加客户端双失联三种，assert(未知保留占用且不能新增动作); assert(有证终态才收尾); 迁移前后 unique index 保留；两进程启库、故障重开不失记录/约束。
- [ ] **Step 2 运行并记录实际结果** — Run: `cd src-tauri && cargo test --locked --lib -- agy_remed_hold_recovery`；`cargo test --locked --lib -- antigravity_control`。。未修版本应在上述精确业务断言失败，而非编译/环境失败；若 G0 已修，追加对应反例并证明现代码通过，记录 VERIFIED/NO-CHANGE。
- [ ] **Step 3 最小实现** — 复核 R7 实际持久见证与 R6 已有 notSent 分支，只修未覆盖情况；真实证据不可获时给清晰可恢复诊断，不用超时、PID 缺席、手动清 DB 解锁。变更迁移前先测试固定旧库，避免每次不必要写索引。
- [ ] **Step 4 运行 GREEN 及技术验收** — 重新运行 Step 2 命令及受影响原套件，预期无新增失败、无新增 skip。独立合成 SQLite 旧/新库，记录并发、断点、唯一约束、无意外回收/写；原主机之外其他工具仍可用。
- [ ] **Step 5 功能/产品验收** — 用户能分辨未发、已结束和无法确认；能确认安全终态时新请求可以重新开始，仍未知时提示具体限制且不会跨窗/自动再次发送。 定位实际入口、运行产品级自动化；涉及真实设备/原生权限的标 PENDING-NATIVE 或 BLOCKED，并说明需要用户进行何种安全测试，禁止代签。
- [ ] **Step 6 独立 Review、返工、提交** — reviewer 按该任务原需求、当前候选 diff、Step 1–5 证据逐项给 PASS/NEEDS FIXES/BLOCKED；失败退回修复与重验。核对 `git diff --check`、`git status --short` 后只添加本任务文件与证据，`git commit -m "fix(agy): T12 remediation and acceptance"`（纯文档/无代码用 docs/test/chore 前缀，已完成不造空提交）。

### Task T13: D21 新建首句与正式记录同一语义（P2）

**需求覆盖：** D21-01–11（D21-09 C；D21-10/11 G）、P4a-04

**Files:** src-tauri/src/remote/antigravity_create.rs（first_user_matches）；monitor/antigravity/transcript.rs（project_user_input）；src/mobile/CreateSessionSheet.tsx；tests/mobile/CreateSessionSheet.test.tsx 及 antigravity_create.rs 内现有 D21 tests

**Interfaces:** 复用 `project_user_input(row: &Value) -> UserProjection` 作为正式用户输入判定来源；保留新实例、目录、标记和新根的独立判断；不猜测拼接。

- [ ] **Step 1 编写失败测试（RED）** — agy_remed_create_first_projection：纯文本、官方 USER_EXPLICIT 包装、用户手写相似标签、多个块/非用户、重复旧记录；assert(只有可信完整首句且其他原有条件满足才确认)，assert(歧义不重开)。
- [ ] **Step 2 运行并记录实际结果** — Run: `cd src-tauri && cargo test --locked --lib -- agy_remed_create_first_projection`；`cargo test --locked --lib -- antigravity_create`；仓库根目录 `pnpm exec vitest run tests/mobile/CreateSessionSheet.test.tsx`。。未修版本应在上述精确业务断言失败，而非编译/环境失败；若 G0 已修，追加对应反例并证明现代码通过，记录 VERIFIED/NO-CHANGE。
- [ ] **Step 3 最小实现** — 将新建首句比较与既有正式投影一致化，保持原 OS 入口、安全目录/版本/session 约束和幂等。不可证首句或超时显示待核对。
- [ ] **Step 4 运行 GREEN 及技术验收** — 重新运行 Step 2 命令及受影响原套件，预期无新增失败、无新增 skip。fixture 覆盖空首句、新旧结果、重放、两端编译，无新增重复开窗；正常原生开始仍由真实测试验证。
- [ ] **Step 5 功能/产品验收** — 手机新建 CLI 后展示正确首句及新会话；有歧义时明确等待核验，不因重试额外创建；Windows/Mac 正常形态独立确认。 定位实际入口、运行产品级自动化；涉及真实设备/原生权限的标 PENDING-NATIVE 或 BLOCKED，并说明需要用户进行何种安全测试，禁止代签。
- [ ] **Step 6 独立 Review、返工、提交** — reviewer 按该任务原需求、当前候选 diff、Step 1–5 证据逐项给 PASS/NEEDS FIXES/BLOCKED；失败退回修复与重验。核对 `git diff --check`、`git status --short` 后只添加本任务文件与证据，`git commit -m "fix(agy): T13 remediation and acceptance"`（纯文档/无代码用 docs/test/chore 前缀，已完成不造空提交）。

### Task T14: 普通 CLI 文本能力资格与现场基准（受证据约束）

**需求覆盖：** P4b S01–S21 B/C/G/F；P4a-14

**Files:** src-tauri/src/remote/antigravity_control/{dispatch,mod}.rs；commands/antigravity.rs；services/antigravity_cli_setup.rs；src/components/settings/AntigravityRemoteSettingsCard.tsx；tests/settings/antigravityRemoteSettings.test.tsx

**Interfaces:** 输入为 T11/T12 的已验证状态及既有逐平台 capability；输出为正常构建与实际原生契约一致的 UI 状态。debug/harness/普通 release 分开，有证据未获授权仍不得启用。

- [ ] **Step 1 编写失败测试（RED）** — agy_remed_cli_capability_truth：无官方可靠能力、未授权、原窗歧义、旧版本/换代/失联、普通 Release 与 fixture 逐一显示准确只读原因；在已授权且真实契约核定的形态才可声明 supported。
- [ ] **Step 2 运行并记录实际结果** — Run: `cd src-tauri && cargo test --locked --lib -- agy_remed_cli_capability_truth`；`pnpm exec vitest run tests/settings/antigravityRemoteSettings.test.tsx tests/mobile/AntigravityComposer.test.tsx`。。未修版本应在上述精确业务断言失败，而非编译/环境失败；若 G0 已修，追加对应反例并证明现代码通过，记录 VERIFIED/NO-CHANGE。
- [ ] **Step 3 最小实现** — 优先完成可证且不扩权的能力报告和现有链路核验。不能依据本计划降低 release 门禁；若官方合同/独立真机批准尚缺，停止启用相关路径，记录为 BLOCKED-CONTRACT/PENDING-NATIVE，交给用户。
- [ ] **Step 4 运行 GREEN 及技术验收** — 重新运行 Step 2 命令及受影响原套件，预期无新增失败、无新增 skip。生产路径、fixture 和 release 的能力矩阵分别验证，不把 shadow 放入生产。负例零远端副作用；双平台仅经批准的用户测试。
- [ ] **Step 5 功能/产品验收** — 用户正常打开同一目录两会话时可清楚区分可用/不可用和理由；获准的真实试验仅在专用测试会话核验一次输入、旁窗无变化、随后下一轮。未经用户签收不得称 Release 可发。 定位实际入口、运行产品级自动化；涉及真实设备/原生权限的标 PENDING-NATIVE 或 BLOCKED，并说明需要用户进行何种安全测试，禁止代签。
- [ ] **Step 6 独立 Review、返工、提交** — reviewer 按该任务原需求、当前候选 diff、Step 1–5 证据逐项给 PASS/NEEDS FIXES/BLOCKED；失败退回修复与重验。核对 `git diff --check`、`git status --short` 后只添加本任务文件与证据，`git commit -m "fix(agy): T14 remediation and acceptance"`（纯文档/无代码用 docs/test/chore 前缀，已完成不造空提交）。

### Task T15: 队列/附件功能的生产资格与现有 UI 完整性（受证据约束）

**需求覆盖：** P4b-Q1–Q5、T1/T2（7 项 C）

**Files:** src-tauri/src/remote/antigravity_control/{outbox,uploads,dispatch}.rs；src/mobile/antigravity/{Outbox,Composer,Files}.tsx；tests/mobile/AntigravityOutbox.test.tsx, AntigravityAttachments.test.tsx

**Interfaces:** 沿用既有队列/附件的作用域与已有 UI、真实 provider 的逐项能力状态；T11/T12/T14 前置；不得以 hardcode queue_proven/attach_proven 补生产资格。

- [ ] **Step 1 编写失败测试（RED）** — agy_remed_queue_attachment_truth：实际资格缺失，队列/附件不提供虚假的成功操作；已有受支持情况下可完整查看/取回文本、暂停与撤回；错误设备、失效材料、未知回合都不得提交或自动重放。
- [ ] **Step 2 运行并记录实际结果** — Run: `pnpm exec vitest run tests/mobile/AntigravityOutbox.test.tsx tests/mobile/AntigravityAttachments.test.tsx -t agy_remed`；`cd src-tauri && cargo test --locked --lib -- agy_remed_queue_attachment_truth`。。未修版本应在上述精确业务断言失败，而非编译/环境失败；若 G0 已修，追加对应反例并证明现代码通过，记录 VERIFIED/NO-CHANGE。
- [ ] **Step 3 最小实现** — 不重做现有 Outbox/附件 DAO。先核对真实原生合同是否支持对应功能，证据及批准缺一则维持关闭、保留用户本地未发材料，统一 UI 文案；任何具体生产通路扩展以独立正式设计/官方证据和权限审查为前提，非此文档授权。
- [ ] **Step 4 运行 GREEN 及技术验收** — 重新运行 Step 2 命令及受影响原套件，预期无新增失败、无新增 skip。现有测试入口覆盖两条队列、暂停/取回、失权/重复/断线零自动重放，附件资料隔离与失败保稿；若缺真实契约，七项分别标 C/BLOCKED，不以模拟补全。
- [ ] **Step 5 功能/产品验收** — 可用时用户能看到有序待发、暂停、恢复、完整编辑及撤回，文字+图片/文件/纯附件分别可核对；不支持时明确为什么并保留本地输入。真实行为须经测试会话人工验收；缺证据不勾成功。 定位实际入口、运行产品级自动化；涉及真实设备/原生权限的标 PENDING-NATIVE 或 BLOCKED，并说明需要用户进行何种安全测试，禁止代签。
- [ ] **Step 6 独立 Review、返工、提交** — reviewer 按该任务原需求、当前候选 diff、Step 1–5 证据逐项给 PASS/NEEDS FIXES/BLOCKED；失败退回修复与重验。核对 `git diff --check`、`git status --short` 后只添加本任务文件与证据，`git commit -m "fix(agy): T15 remediation and acceptance"`（纯文档/无代码用 docs/test/chore 前缀，已完成不造空提交）。

### Task T16: App 简短回复/忙态与官方交接（范围 gate）

**需求覆盖：** P4b-A1/A2/A4、P4a-12–15；A3 不重计

**Files:** src/mobile/antigravity/AppComposer.tsx；src/mobile/AntigravityDetail.tsx；src-tauri/src/services/antigravity_control/app.rs、remote/antigravity_control/dispatch.rs；tests/mobile/AntigravityDetail.test.tsx, AntigravityComposer.test.tsx

**Interfaces:** App 当前只读及已批准的官方网页入口独立；production_app_port()==None 不伪装成已有写，实现额外入口须官方可证与独立用户批准。

- [ ] **Step 1 编写失败测试（RED）** — agy_remed_app_readonly_truth：App 无正式 provider 时不出现可执行假输入框，已有本地草稿不作为已送达；官方交接使用已核定主机，非会话深链；App 退场不会越权读/写。
- [ ] **Step 2 运行并记录实际结果** — Run: `pnpm exec vitest run tests/mobile/AntigravityDetail.test.tsx tests/mobile/AntigravityComposer.test.tsx -t agy_remed`；`cd src-tauri && cargo test --locked --lib -- agy_remed_app_readonly_truth`。。未修版本应在上述精确业务断言失败，而非编译/环境失败；若 G0 已修，追加对应反例并证明现代码通过，记录 VERIFIED/NO-CHANGE。
- [ ] **Step 3 最小实现** — 守住当前 R6 只读 App 语义，补清楚业务状态和官方交接；如果未来官方支持短回，需要另行确认原生合同与相应授权，不设计任意替代方式。A4 保持 H。
- [ ] **Step 4 运行 GREEN 及技术验收** — 重新运行 Step 2 命令及受影响原套件，预期无新增失败、无新增 skip。只读/交接负例及当前真实页面切换；无提交、无偷偷设置账号；当前待开放功能的状态明确记录。
- [ ] **Step 5 功能/产品验收** — App 用户能看消息/历史（符合 T03）、手点官方入口，知道当前何种回复不支持；不以灰色假功能或实验宣称交付。 定位实际入口、运行产品级自动化；涉及真实设备/原生权限的标 PENDING-NATIVE 或 BLOCKED，并说明需要用户进行何种安全测试，禁止代签。
- [ ] **Step 6 独立 Review、返工、提交** — reviewer 按该任务原需求、当前候选 diff、Step 1–5 证据逐项给 PASS/NEEDS FIXES/BLOCKED；失败退回修复与重验。核对 `git diff --check`、`git status --short` 后只添加本任务文件与证据，`git commit -m "fix(agy): T16 remediation and acceptance"`（纯文档/无代码用 docs/test/chore 前缀，已完成不造空提交）。

### Task T17: P4c 审批/问答/模式/计划/停止/引导能力审查（范围 gate）

**需求覆盖：** P4c-D1–D13 全部逐项；#234 阶段3/4 H；Audit §2.9

**Files:** src-tauri/src/remote/antigravity_control/{decision_dispatch,pending,pretool}.rs、dispatch/{turn_stop,steer}.rs；src/mobile/antigravity/{PendingCard,ModePicker,StopTurn,PreviousDecisions}.tsx；tests/mobile/AntigravityPending.test.tsx；tests/settings/antigravityApprovalSetup.test.tsx

**Interfaces:** 沿用现有只读展示、逐对象身份、版本及操作资格，正式原生已弹卡、执行前实验、App、不同平台不可混同。每种动作独立披露能力与原因，无真实授权不实施真实决定。

- [ ] **Step 1 编写失败测试（RED）** — agy_remed_pending_capability_truth：仅观察/实验/harness 无生产执行资格，原桌面处理/换代旧卡失效，迟到旧回执不可使新卡误呈现；不同设备、同一对象的状态不应互相污染；支持/不支持的独立操作如实显示。
- [ ] **Step 2 运行并记录实际结果** — Run: `pnpm exec vitest run tests/mobile/AntigravityPending.test.tsx tests/settings/antigravityApprovalSetup.test.tsx -t agy_remed`；`cd src-tauri && cargo test --locked --lib -- agy_remed_pending_capability_truth`。。未修版本应在上述精确业务断言失败，而非编译/环境失败；若 G0 已修，追加对应反例并证明现代码通过，记录 VERIFIED/NO-CHANGE。
- [ ] **Step 3 最小实现** — 复核操作分项和已存在只读提示/实验隔离；完善失效与原因展示。没有可靠官方通道时明确 F/D/BLOCKED；不能为完成率将实验操作、终端按键或另一工具通道当作正式替代。若未来确有官方支持并获独立明确批准，再制定单独正式接入设计。
- [ ] **Step 4 运行 GREEN 及技术验收** — 重新运行 Step 2 命令及受影响原套件，预期无新增失败、无新增 skip。D1–D13 每项给证据与正常构建下可用状态；只读/失效反例全绿，零未授权执行；H 不迁移其他工具。
- [ ] **Step 5 功能/产品验收** — 用户只见与原宿主实际能力一致的提示，已解决旧卡不滞留；可用性按审批、问答、计划模式、计划版本、停止和引导分别签，不支持不会假装有按钮。缺真实通道保留为未完成/受限，不算全部实现。 定位实际入口、运行产品级自动化；涉及真实设备/原生权限的标 PENDING-NATIVE 或 BLOCKED，并说明需要用户进行何种安全测试，禁止代签。
- [ ] **Step 6 独立 Review、返工、提交** — reviewer 按该任务原需求、当前候选 diff、Step 1–5 证据逐项给 PASS/NEEDS FIXES/BLOCKED；失败退回修复与重验。核对 `git diff --check`、`git status --short` 后只添加本任务文件与证据，`git commit -m "fix(agy): T17 remediation and acceptance"`（纯文档/无代码用 docs/test/chore 前缀，已完成不造空提交）。

### Task T18: 全量回归、权限与双端真机验收矩阵（验收 gate）

**需求覆盖：** 全部 150 行 + X01–X12；#234 阶段1/2，既有工具回归；H 独立

**Files:** docs/engineering/evidence/antigravity/2027-01-02-pr231-remediation-results.md；原 CI 与 `.github/workflows/ci.yml`（仅核对）；tests/mobile、tests/settings、src-tauri/tests

**Interfaces:** 输入 G0 和 T01–17 精确任务提交、新 main 合并候选；输出 G18 测试与产品矩阵，按平台/构建/形态分列。

- [ ] **Step 1 建立证据基线/验收清单** — 本任务不是新代码，先登记原本应失败的反例和每个任务 RED 凭据；复测 R6/R7 基线缺陷，不编造 RED。最终任何新回归都返到责任 task，补真实入口先红后绿，再重跑受影响全量。
- [ ] **Step 2 运行并记录实际结果** — Run: 根目录 `pnpm check`、`pnpm test`、`pnpm build:mobile`；src-tauri `cargo fmt --all -- --check`、`cargo test --locked`，再按当前 main CI 同特性/目标执行 Rust 全量、Clippy -D warnings、对应 macOS 与 Windows native suites、DSH web、fixture 与 Release 检查；GitHub exact head CI。。期望获得基线或验收真实结果，不虚构失败。
- [ ] **Step 3 按证据执行门禁** — 从最新 main 重验全部旧工具（Codex CLI/App/Claude/Kimi/OpenCode/DSH/ZCode/WorkBuddy/OpenClaw）原有支持能力。核对多窗、授权生命周期、数据升级、双语，以及原始所有需求条目。Mac/Windows 真实产品验证要求使用用户批准的独立测试环境/假数据，云模拟仅 AUTO；用户手动验收留清单。
- [ ] **Step 4 技术门禁** — 重新运行 Step 2 命令及受影响原套件，预期无新增失败、无新增 skip。CI 必须同一候选 100% required checks 绿，无增加 skip/ignore、无削弱断言或预算。真实缺设备、环境失败与产品失败不同；可技术通过但不能真机签。对旧 DB/大型资源锁/计量性能风险给实测数据与原预算对照。
- [ ] **Step 5 功能/产品验收** — 逐场景：安装和资源生效；App/CLI 分卡、状态灯、通知；用量/价格/额度与同端原生数据；正文/预览/新建；普通 CLI 多轮/刷新/草稿/队列/附件按实际资格；App 官方交接；各控制操作按获准能力。双端每项明确 PASS-NATIVE/PENDING-NATIVE/BLOCKED。旧工具不能回归成只读或串窗，测试不替代用户手动验收。 定位实际入口、运行产品级自动化；涉及真实设备/原生权限的标 PENDING-NATIVE 或 BLOCKED，并说明需要用户进行何种安全测试，禁止代签。
- [ ] **Step 6 独立 Review、返工、提交** — reviewer 按该任务原需求、当前候选 diff、Step 1–5 证据逐项给 PASS/NEEDS FIXES/BLOCKED；失败退回修复与重验。核对 `git diff --check`、`git status --short` 后只添加本任务文件与证据，`git commit -m "fix(agy): T18 integration gate"`（纯文档/无代码用 docs/test/chore 前缀，已完成不造空提交）。独立全局 reviewer 比对当前 main 完整变更、检查全部矩阵项，包含状态机并发、权限、数据、UI、多端、文档。失败返工。

### Task T19: 文档、审计闭环与同 PR 交付（交付 gate）

**需求覆盖：** Audit 全量 150+12 统计，原 #225/#234 与用户要求

**Files:** docs/engineering/evidence/antigravity/2027-01-02-pr231-remediation-results.md、docs/capabilities.json、README.md、README.zh-CN.md、docs/product/manual/{zh,en}/ 对应章节；PR #231 正文

**Interfaces:** 输入 G18；输出精确候选 SHA、逐 Task commit/Review/RED-GREEN、150 行对照、12 项横向、待验收及限制、真人清单。

- [ ] **Step 1 建立证据基线/验收清单** — 非代码门禁：以 Audit 行为 oracle，先找出能力表与实际 provider/构建/用户路径不符、漏译、无证 PASS、未覆盖条目；如发现需编码退回原 task。
- [ ] **Step 2 运行并记录实际结果** — Run: `pnpm check:capabilities`、`pnpm check:i18n`、`git diff --check`、`git status --short`、`git log --oneline origin/main..HEAD`；复查 `gh pr view 231 --json headRefOid,isDraft,mergeable,statusCheckRollup`；报告与 plan 原文件仍在。。期望获得基线或验收真实结果，不虚构失败。
- [ ] **Step 3 按证据执行门禁** — 同一 PR 原分支追加每任务 commit 与新证据；不改静态审计原报告；能力矩阵只填真实可用状态，中英逐条核对。PR 正文按模块列修复、剩余受限、测试、真机待签与 exact SHA。推送常规 fast-forward，冲突先调查最新远端，不强推。
- [ ] **Step 4 技术门禁** — 重新运行 Step 2 命令及受影响原套件，预期无新增失败、无新增 skip。逐文件定位每条需求证据、独立 reviewer 最终 verdict；对没有新实现的行标 VERIFIED/BLOCKED/PENDING；完整分母保留。实际查看 PR HEAD 与提交列表、CI 关联，不产生新 PR。
- [ ] **Step 5 功能/产品验收** — 用户本机拉取同 PR 后可复现验证，能看到已实现/待验证/受限/仍失败；所有承诺有归属任务和明确下一步。本次不合并、不发版，不把工程候选叫正式全功能。 定位实际入口、运行产品级自动化；涉及真实设备/原生权限的标 PENDING-NATIVE 或 BLOCKED，并说明需要用户进行何种安全测试，禁止代签。
- [ ] **Step 6 独立 Review、返工、提交** — reviewer 按该任务原需求、当前候选 diff、Step 1–5 证据逐项给 PASS/NEEDS FIXES/BLOCKED；失败退回修复与重验。核对 `git diff --check`、`git status --short` 后只添加本任务文件与证据，`git commit -m "fix(agy): T19 integration gate"`（纯文档/无代码用 docs/test/chore 前缀，已完成不造空提交）。交还原独立审查者，等待新一轮全局 Review 与用户实际验收。

## 150 项覆盖对照（按 Audit 原表行号，不增加分母）

执行者须从报告逐行转记 ID/原条目（P0/P1 无显式 ID 用审计报告中的精确功能文本），不得只用下表的聚合来代替逐项。提示：P2 的 S01–S20 与 P4b 的 S01–S21 属不同模块；编号不得混用。报告列明的 C/D 均有处理者，B/G 有条件验证或实机台账，F/H 保留明确范围。

| 原表（报告行号） | 主 Task / 复核 Task | 闭环方式 |
|---|---|---|
| P0 128–135 | T08/T18 | 版本缺口；真实安装、共存、通道诊断 |
| P1 136–164 | T05–07/T08/T18 | 全来源 UI、元数据、冲突、预设、兼容、真实生效；仅 App F、扩展写 H |
| P2 S01–20 (219–238) | T09/T18 | 状态未知和子待办；原全部灯/通知/恢复 |
| P3 U01–23 (249–271) | T10/T18 | U08/U21 修复；账本守恒；U03/U23 真实来源；U16 F |
| P4a-01–15 (306–320) | T03–04/T16/T18 | 活体、文件、业务失权、增量边界、只读交接 |
| D21-01–11 (324–334) | T13/T18 | 首句共享语义和双端独立验证 |
| P4b 文本 S01–21 (386–406) | T01–02/T11–12/T14/T18 | 原动作、清稿、保稿、恢复、条件资格；旧窗/真正全发行独立 |
| P4b-Q1–Q5、T1–T2、A1/A2/A4 (441–450) | T15/T16/T18 | 七项普通通道缺口，短回/忙态及 H；非模拟交付 |
| P4c-D1–13 (451–463) | T17/T18 | 逐项官方证据/操作状态，D/F/H 单列 |
| X01–X12 (489–505) | T00/T03/T07/T12/T18/T19 | 公共入口、事务、旧工具、性能及部署信息 |
| #234 阶段1/2 | T00–02/T11–12/T18 | 可信结果、保稿、既有 R7；仅 AGY 当前范围 |
| #234 阶段3/4 | T18/T19 | 独立后续（H）；正常旧工具回归不是迁移 |

## 最终用户现场清单（不得代理代签）

在 G18 后由实现者为同一候选提供测试手册和可复制的只读、测试环境准备说明。所有真实操作需用户在授权测试设备/测试会话中自行确认；不得向真实工作会话发测试数据。每一行至少记录平台、程序版本、构建类型、原窗口数、预期结果、实测结果、时间与本地脱敏证据引用；不上传真实消息或凭据。Mac 和 Windows 各一列。未满足前置条件的填“受限”，未操作填“待实机”。

1. P0 双端安装版本、独立/共享形态和旧工具共存。
2. P1 全局/项目/插件/历史 Skill、MCP、多来源冲突、预设、外部修改恢复与普通资源退出。
3. P2 父子状态、长静默、晚到 pending、原端已处理、重启与通知。
4. P3 相同稳定调用按四桶和分项，重复/跨根/重采守恒；速度未知不伪造，CLI 手动 quota 同账号/失败/重置时间对照。
5. P4a CLI 合法正文和可预览文件，App 真实退出、归档/只读、官方交接，明确不可读与普通断网区别。
6. D21 两端新建、首句（含包装和空首句）、不自动重复开窗，旧会话不误接。
7. P4b 合格形态下用户测试普通单轮、下一轮、同文、A/B 原窗口、未知/丢回执、整页刷新/换稿、重启恢复；未证的真实动作不做。排队、暂停、恢复、撤回、编辑、附件三类按 T15 是否具官方资格分别签。
8. P4c 原端提示、卡失效；仅在正式获证和独立授权时对相应动作单独验收，仍缺合规接口标 F/D/BLOCKED，App 当前只读。
9. 旧工具逐项能力，不受 AGY 新入口影响；确认配对撤销、旧库/真实部署、手机书签、OpenCode、Codex 现有用户操作。
10. 产品体验整体验收：正常入口直接达到所支持的功能，无假按钮、错误清稿、误导已运行或已送达；不因一次失败引导用户反复提交；中文英文说明与实际能力一致。

## 完成判定

- **工程候选**：T00–13 的确定代码缺口复核解决或有经审查的阻塞证据，T14–17 按真实官方契约/审批如实受限，T18–19 对同一 SHA 完成技术、产品自动验收与独立 Review。
- **最终产品完成**：按初始功能清单逐条签，所有本期已批准必须交付的项达到真实用户入口、实际行为、完整回环；B/G 未签则不能当完工；D/F 按官方限制由用户明确裁决是否延期，本计划不默认批准延期。H 保持后续；失败/限制不改变原统计分母。
- **合并与发布**：本计划未授权；最终独立审查和用户真机决策之后另行决定。

## 执行交接

先阅读本文件与同提交静态报告，按 T00–T19 串行推进，逐 task 技术、功能、产品验收与独立 review；遇阻塞冻结相关 task、记录未完成原因后处理独立任务，禁止开放未经授权的真实动作。最终提交同一 PR #231 的实际修复、证据与统一总结，交回原审查者复核，不主动合并或发布。
