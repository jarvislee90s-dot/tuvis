# OpenCode 双平台逐功能兼容返工（F0–F9）— 最终执行与验收报告

2026-12-21 · **可复审，部分待验证（Windows 无注入 Release 候选已构建并实测核对 SHA-256；macOS 真机、2.6.4 现场 OpenAPI、A17b 专项准入与用户手测待补）**

> 本文档汇总 [返工任务书](../plans/2026-12-20-opencode-windows-macos-rework.md) 的 **F0–F9** 全流程执行结果（合并 [F0–F6 交接文档](2026-12-20-opencode-windows-macos-rework-handoff-f0-f6.md) 与后续 F7–F9 实测与终审）。
> 本轮返工严格遵守边界：**未**修改 `docs/MASTER-PLAN.md`、**未**填写 [用户手测清单](2026-12-20-opencode-windows-macos-manual.md)、**未**登记 Mac v2.5.1（`attribution_evidence.rs` 仅保留 v2.2.5）、**未**放开 Windows 手工 `--server` 写权、**未**改动 `bridge_install.rs` 目录注册与 `index.js` 布局、**未**运行 `bridge_unix.rs::live_tests` 或全量 `--ignored`、**未**自动启动或替换用户运行中的程序、**未**推送或打标签。

---

## 1. 基线、候选与完整变更范围

| 项目 | 值 |
| --- | --- |
| 工作区 | `E:\LLMproject\Github\tuvis-worktree2` |
| 分支 | `main`（仅本地提交，未推送、未发布、未打 tag） |
| 原始基线（`BASE`） | `0da7bd9a5f70ef1712a5aa3bcdf029496f872f17` |
| 首轮代码候选（`CANDIDATE_R1`） | `1d30f3d9beac353283cd142374192bab44b41f47` |
| 首轮报告 / 返工开工基线 | `d93a8eef0ff663b8ceafde8b97806b32ceff08e1` |
| **最终冻结代码候选（`CANDIDATE_R2`）** | `8c89b2ee6b14d6c31812c0b37159e86eb7c440a1` |
| 返工差异统计（`d93a8eef..8c89b2ee`） | `57 files changed, 7034 insertions(+), 601 deletions(-)` |
| 总计差异统计（`0da7bd9a..8c89b2ee`） | `73 files changed, 15600 insertions(+), 1030 deletions(-)` |
| 最终报告提交 | 单独提交于 `8c89b2ee` 之后，不改动任何源码与构建产物 |
| 独立高级复审结论（`d93a8eef..8c89b2ee`） | `reviewer` **APPROVED**（0 Critical / 0 Important / 1 Minor：macOS `not(windows)`/`target_os = "macos"` 分支建议在 macOS CI 实机编译运行收口） |

### 返工提交清单（`d93a8eef..8c89b2ee`，共 18 个提交）

1. `0022ad5e` — F0：`docs(opencode): F0 retract invalid release TUVIS_HOME isolation command`
2. `38377f5f` — F1：`fix(opencode): F1 validate nullable delivery contracts`
3. `20afcf4a` — F2：`fix(opencode): F2 propagate full operation contracts and align UI states`
4. `a7505169` — F3：`fix(mobile): F3 freeze and forward object revisions for re-edit and queue steer`
5. `49576aa0` — F2 复审修复：`fix(mobile): F2 address spec review items and queue execute guard`
6. `d6abbf8e` — F3 复审修复：`fix(mobile): F3 track live windowIdentityRef and bump retract epoch on switch`
7. `4172f6a4` — F2 复审修复：`fix(opencode): F2 tighten operation decision fail-closed gating`
8. `edc5e7ba` — F4：`fix(opencode): F4 enforce frozen revisions across reserve, claim, and final write`
9. `48885a7e` — F5：`fix(opencode): F5 wire real turn evidence for sequential outbox relay`
10. `181977c1` — F4 复审修复：`fix(opencode): F4 close revision claim, route, contract digest, and macOS hash gaps`
11. `267b169f` — F5 复审修复：`fix(opencode): F5 preserve interrupted turn evidence and inspect all turn records`
12. `2e5c6428` — F6：`fix(opencode): F6 wire production revocations and non-blocking device store reads`
13. `659e9eb4` — F6 复审修复：`fix(opencode): F6 bind revocation digest and add end-to-end revocation test`
14. `132c65b1` — 交接文档：`docs(opencode): add F0-F6 rework handoff for F7-F9 continuation`
15. `e3893a8a` — F7：`fix(opencode): F7 align macOS preflight, gating, revocation, and diagnostics`
16. `2dfb360b` — F8c：`test(mobile): F8 migrate legacy OpenCode mobile mocks to operationDecisions`
17. `ad8bb57f` — F8a：`fix(opencode): F8 fix outbox first-row turn transition, window_only_create factory, attachments, and clippy/fmt`
18. `8c89b2ee` — F8b：`fix(opencode): F8 resolve Rust lib test failures and Windows scope/prune/env bugs`

### 原样保留未触碰的用户文件

- **已修改（未暂存、未覆盖）**：`.agents/skills/cli-native-capability-probe/{SKILL.md,assets/report-template.md,evals/evals.json,references/instance-binding.md,references/operation-contracts.md}`、`docs/engineering/specs/2026-12-19-opencode-windows-per-op-admission-design.md`
- **未跟踪（未暂存、未清理）**：`.agents/skills/cli-native-capability-probe/{assets/dispatch-template.md,references/cross-platform.md}`、`docs/engineering/acceptance/2026-12-20-opencode-windows-macos-manual.md`、`docs/engineering/plans/2026-12-20-opencode-macos-compatibility-probe{,-r2}.md`、`docs/engineering/plans/2026-12-20-opencode-windows-macos-per-op-admission.md`、`docs/engineering/plans/2026-12-20-opencode-windows-macos-rework.md`、`docs/engineering/plans/2026-12-20-opencode-windows-per-op-admission.md`、`docs/engineering/specs/2026-12-20-opencode-windows-macos-per-op-admission-design.md`

---

## 2. F0–F9 与首轮失败逐项对照表

| 编号及原验收项 | 平台、构建和启动方式 | 原失败及证据 | 修复位置和提交 | 命令及实际收集、通过、失败、忽略数 | 探针、目标、旁观、重投次数 | 正式回读与结论 |
| --- | --- | --- | --- | --- | --- | --- |
| **F0**（基线与隔离） | Windows 11 · Debug/Release 构建区分 | 首轮报告第 5 节误写 Release `$env:TUVIS_HOME` 隔离启动命令（`D/connection.rs:7-47` 仅在 `cfg!(debug_assertions)` 读取 `TUVIS_HOME`）；返工开工时 `release/tuvis.exe` 缺失 | `docs/engineering/acceptance/2026-12-20-opencode-windows-macos-results.md`（`0022ad5e`） | `git diff --cached --check` exit 0；`reviewer` APPROVED | 0 / 0 / 0 / 0（零日常写） | **通过**；本文第 5 节严格延续 F0 隔离规范 |
| **F1**（A01、A02、A05） | Windows · 仓库真实样本（2.2.2、2.2.5）+ 隔离合成托管服务 | 新判定器要求顶层 `type=string`+`enum`，误拒真实可空 `$ref` 联合 `{"anyOf":[{"$ref":"..."},{"type":"null"}]}`；2.6.4 现场 OpenAPI 未直接取得 | `N/contract/operation.rs`、`N/contract.rs`、`I/opencode_native_windows_first_send.rs`（`38377f5f`） | `cargo test --locked --lib opencode_native::contract::`: **100/100**；`first_send rework_` (F1 4 项): **4/4**（F9 全套 `rework_` **10/10**）；`reviewer` APPROVED | 0 / 1 / 0 / 0（合法首发恰 1 条） | **通过（仓内真实样本 + 隔离产品路径）**；**2.6.4 现场 OpenAPI 标为待实测**，未伪造 `windows-openapi-2.6.4.json` |
| **F2**（A01、A03、A05、A10、A12） | Windows + 移动端前端 · 隔离投影与 Vitest | 仅传递 `.operations` 导致子能力（附件/插队/重绑）失真或固定 Unknown；前端文案未区分历史登记与契约不符；旧 UI 存在禁用/隐藏不一致 | `N/projection.rs`、`N/windows_projection.rs`、`N/actions.rs`、`M/OpenCodeNativePanel.tsx`、`M/OpenCodeNativeQueue.tsx`、`src/i18n/locales/{zh,en}.json`、`V/*.test.tsx`（`20afcf4a`、`49576aa0`、`4172f6a4`） | `pnpm check:i18n` **4640 键**；F2 核心 5 文件 Vitest **377/377**（复审补测 2 文件 **340/340**）；`projection::tests::rework_` **2/2** | 0 / 0 / 0 / 0（拒绝路径新增请求 0） | **通过（自动化）**；真机界面待用户手测 H01/H02/H09 |
| **F3**（A04、A10–A12） | 双端移动端前端 · Vitest | 重新编辑未传选中项 `objectRevision`；插队请求传空修订对象；`windowIdentity` 闭包自比与切换缺 epoch 递增 | `M/OpenCodeNativePanel.tsx`、`M/OpenCodeNativeQueue.tsx`、`V/OpenCodeNative{InboxReEdit,Queue,Panel}.test.tsx`（`a7505169`、`d6abbf8e`） | F3 5 文件 Vitest **381/381**（复审修复后 3 文件 **349/349**） | 取消 0 请求；确认仅作用于原行 1 次；漂移 0 写 | **通过（自动化）**；真机待手测 H06–H08 |
| **F4**（A04、A09–A11） | Windows（实测）+ macOS（源码静态复审） | `record_revisions_conn` 事后写入；`(None, None)` 修订跳过核验；`enqueue` 缺真实 `contract_sha256`；上传签发前未锁外复核修订；macOS 修订未纳入规范化 OpenAPI 摘要 | `D/dao/opencode_actions.rs`、`D/dao/opencode_outbox.rs`、`R/api.rs`、`R/opencode_native.rs`、`N/{actions,projection,windows_projection}.rs`（`edc5e7ba`、`181977c1`） | `opencode_actions::` **34/34**；`opencode_outbox::tests::rework_` **5/5**；`first_send per_op_` **16/16**；`first_send rework_f4_*` **2/2** | 漂移写前拦截：业务写 0、重投 0；稳定首发恰 1 次 | **Windows 通过（隔离测试）**；**macOS `compute_mac_capability_revision` 受阻（无 Mac 机器）** |
| **F5**（A09–A11、D24） | Windows · 隔离产品路径与 DAO 单测 | 无历史行默认 `no_previous_proven` 与硬编码 `auto_dispatchable`；`bind_started_turn_for_row_conn` 覆盖 `interrupted`；首行 `'no_previous_proven'` 无法迁移到真实终态（F8a 根因修复） | `D/dao/opencode_outbox.rs`、`N/{outbox,actions}.rs`、`I/opencode_native_windows_first_send.rs`（`48885a7e`、`267b169f`、`ad8bb57f`） | `opencode_outbox::tests::rework_` **6/6**；`phase3_fixup` **2/2**；`first_send rework_f5_*` **3/3**（含 `rework_f5_sequential_relay_waits_for_busy_confirmed_and_natural_end` 正式通过） | 暂停 0 派发；忙时恢复 0 派发；甲→乙→丙各 1 次；中断后乙 0 派发；忙时未暂停原生 1 次/本地 0 重投 | **通过（隔离测试）**；真机接力待手测 H06–H08 |
| **F6**（A02、A04、A05–A08、A15） | Windows · 隔离并发与重启测试 | `record_revocation_conn` 仅 `#[cfg(test)]` 生产未接通；GET/SSE 逐操作阻塞 `DeviceStore::with` 致首轮 `revoke` 2 项失败 | `D/dao/opencode_actions.rs`、`N/{actions,windows_projection}.rs`、`I/opencode_native_windows_first_send.rs`（`2e5c6428`、`659e9eb4`） | 5×2 竞争循环 **10/10**；全套 `opencode_native_windows_revoke` **16/16**；`revocation` 单测 **23/23**；`rework_f6_end_to_end_settle_persists_revocation_and_rejects_after_restart` **1/1** | 反例触发 1 次落库、重启后拒绝 0 写；瞬态错误 0 撤销 | **通过（Windows 隔离测试 + 独立高级复审 APPROVED）** |
| **F7**（A15–A17） | macOS（源码+测试，Windows 静态复核与跨平台单测） | `R/opencode_native.rs:3843-3859` 用 `cfg!(target_os="macos")` 推断 `h02_applicable`/`bridge_state`、用 `claim.owned` 推断 `observer_state`；`projection.rs` 残存旧 `evaluate_contract`；macOS 未打通持久撤销与桥冲突写门 | `R/opencode_native.rs`、`N/{projection,actions}.rs`、`I/opencode_native_remote.rs`（`e3893a8a`） | Windows 可运行面：`attribution_evidence` **7/7**、`binding_gate` **37/37**、`bridge_install::tests::` **19/19**；`reviewer` 逐行核对 `not(windows)`/`target_os="macos"` **APPROVED** | 设计/测试断言：未登记 GET/POST 探针 0、业务写 0、动作行 0、队列项 0；macOS 实机未执行（不能填 0） | **源码与测试完成并通过静态复审；macOS 实机与集成测试受阻（无 Mac 机器）**；v2.5.1 未登记 |
| **F8 — 编译错误**（A00、A14） | Windows · `opencode_native_windows_window_only_create` | 首轮编译失败：`window_only_create.rs:1228` 无法访问私有 `PublicNativeView.operation_decisions`；夹具缺 `hostId`/`expectedHostId` | `N/types.rs`（`#[cfg(feature="opencode-coordinator-tests")]` 受限工厂）、`I/opencode_native_windows_window_only_create.rs`（`ad8bb57f`） | `cargo test --locked --features opencode-coordinator-tests --test opencode_native_windows_window_only_create -- --test-threads=1`: **31 passed; 0 failed; 0 ignored**（exit 0） | 隔离合成协调器测试，无真实外部写 | **通过** |
| **F8 — 附件四项**（A05、A13） | Windows · `opencode_native_windows_first_send` | 首轮 `p2_attachment_*` 4 项失败（缺前序回合 `natural_end` 致第二条排队、跨窗未带 `windowIdentity` 读修订、11 文件未锁定 `OC_ATTACHMENT_REFUSED`） | `I/opencode_native_windows_first_send.rs`（`ad8bb57f`） | 定向 `p2_attachment_` 全套 **12/12 passed**（4 项全绿，第 11 文件严格命中 `OC_ATTACHMENT_REFUSED`）；F9 全套 170 项长跑中 `p2_attachment_eleven_files` 在第 11 次上传时偶发 409 `OC_BINDING_STALE`（19m 长跑负载下观察窗口抖动） | 超限/跨窗业务写 0；合法上传交付原字节恰 1 次 | **定向 12/12 通过；全套长跑偶发 1 项需原会话复核** |
| **F8 — 移动端 23 文件**（A12） | 移动端前端 · Vitest | 首轮 23 文件 / 82 用例失败（21 个旧 OpenCode mock 缺 `operationDecisions` + 2 个并行超时）；F8c 基线 25 文件 / 94 用例失败 | 25 个 `tests/mobile/OpenCode*.test.tsx` + `MessageComposer.test.tsx` + 4 文件 Prettier 格式化（`2dfb360b`），零生产逻辑放宽 | F9 串行 `pnpm exec vitest run tests/mobile`: **230/231 文件通过，4788/4793 用例通过（4 todo）**；**25 个 OpenCode 失败文件与 `SubagentDetail.test.tsx` 全部 100% 通过**；唯一失败为既有无关 Claude 书签用例 `SessionDetail.test.tsx:1702`（Windows jsdom 14.6s > 10s `waitFor`） | 不适用（前端单测） | **OpenCode 移动端全部通过**；1 项既有 Claude jsdom 超时如实单列 |
| **F8 — Rust 库单测**（A00、A14） | Windows · `--lib opencode_outbox` & `opencode_native` | 首轮 `opencode_outbox` 1 失败（POSIX `/a`），`opencode_native` 25 失败（F8b 基线共 28 失败 + 1 竞态），含 3 处真实生产 bug（UNC `\\` 绕过、空 `prune()` 误删、`PATH` 大小写） | `D/dao/opencode_outbox{,_target_tests}.rs`、`N/{client,outbox,projection,projection_route_race_tests,windows_bridge_tests,windows_projection}.rs`（`8c89b2ee`） | `opencode_outbox`: **63 passed / 0 failed / 0 ignored**；`opencode_native`: **770 passed / 0 failed / 25 ignored**；`--features opencode-coordinator-tests --lib opencode_native`: **770 passed / 0 failed / 25 ignored**（未删测、未新增 `#[ignore]`） | 不适用（库内隔离单测） | **通过（100% 归因修复并全绿）** |
| **F8/F9 — Windows 集成全套扩展面** | Windows · `opencode_native_windows` & `first_send` 全量 170 项 | 首轮未全量运行 `opencode_native_windows` 及 `first_send` 非 `per_op_`/非 `p2_` 用例 | 本轮聚焦 F0–F8 任务书范围，未擅自改写旧 `winclose_task_5a/7a` 历史用例 | `opencode_native_windows`: **18 passed / 2 failed**；`first_send` 全量：**141 passed / 29 failed**（其中 `per_op_` **16/16**、`rework_` **10/10**、31/32 `p2_` 通过；其余 28 项为旧 `winclose_task_5a` 缺新修订头、旧 `winclose_task_7a` 命中 D23 `OC_LEGACY_DISABLED` 及旧 `cold_worker` 缺 F5 回合终态） | 详见第 4 节分类 | **部分未全绿（历史旧套件适配债如实申报，新契约与返工核心全绿）** |
| **F9 — 独立复验与无注入候选**（A14、A18） | Windows x86_64 · Release 无注入构建 | 返工开工时 `src-tauri/target/release/tuvis.exe` 缺失 | 冻结代码提交 `8c89b2ee6b14d6c31812c0b37159e86eb7c440a1` | `pnpm tauri build --no-bundle` **exit 0**；实时核验 `tuvis.exe` 存在（73,788,928 字节）并重算 SHA-256；`reviewer` **APPROVED** | 0 / 0 / 0 / 0（未启动或替换用户应用） | **可复审，部分待验证（Windows 候选就绪，待用户手测；macOS 受阻）** |

---

## 3. 原计划 A00–A18 验收映射（证据分级）

| 编号 | 平台与证据层级 | 状态与实测依据 |
| --- | --- | --- |
| **A00** | Windows 隔离合成夹具 / macOS 隔离基线 | Windows **通过**（`per_op_view_is_read_only` 1/1、`window_only_create` 31/31）；macOS **受阻（无 Mac 机器）** |
| **A01** | 双端共用契约层（仓内真实样本 2.2.2/2.2.5） | **通过**（`contract::` 100/100，可空 `$ref` 联合、有界防环、`oneOf` 唯一命中、`response_delivery_safe`）；**2.6.4 现场 OpenAPI 待实测** |
| **A02** | Windows 普通托管 / 外接（隔离产品路径） | **通过（隔离）**（`windows_admission`、`per_op_*` 16/16、`rework_nullable_delivery_registered_a_sends_once`）；真机待手测 **H01** |
| **A03** | 双端局部读失败与视图投影 | Windows **通过**（`per_op_partial_read_source_failure_isolates_unrelated_sections`、`projection::tests::rework_*` 2/2）；macOS **未执行（无 Mac 机器）** |
| **A04** | 双端修订锁定与撤销竞争 | Windows **通过**（`per_op_object_revision_*`、`rework_f4_*` 2/2、`opencode_native_windows_revoke` 16/16 + 5×2 循环 10/10）；macOS **未执行（无 Mac 机器）** |
| **A05–A08** | 双端原生效果、反例撤销与重启保持 | Windows **通过（隔离）**（`rework_f6_end_to_end_settle_persists_revocation_and_rejects_after_restart` 1/1、生产撤销接入 `settle`/`settle_prioritized`）；真机待手测 **H03–H05**；macOS 撤销闭环已补齐源码但 **未执行** |
| **A09–A11** | 双端逐回合队列、插队与本地暂停（D24） | Windows **通过（隔离）**（`opencode_outbox` 63/63、`phase3_fixup` 2/2、`rework_f5_*` 3/3 全部通过，含首行 `'no_previous_proven'` 迁移生产修复）；真机待手测 **H06–H08**；macOS **未执行** |
| **A12** | 手机 UI 逐项三态与对象修订冻结 | **通过（OpenCode 全部 Vitest）**（F2/F3/F8c 修复全部 25 个失败文件，零默认允许兜底）；真机待手测 **H01/H02/H09** |
| **A13** | 输入区与设置页附件限额（5 MiB / 20 MiB / 10） | **通过（自动化）**（`check:i18n` 4640 键、定向 `p2_attachment_` 12/12 含 `OC_ATTACHMENT_REFUSED`）；真机待手测 **H02** |
| **A14** | 双端独立回归与无注入候选构建 | Windows 候选构建 **通过**（`tuvis.exe` SHA-256 见第 5 节），Rust 库单测/clippy/fmt/revoke/phase3/window_only_create 全绿；存在历史旧套件失败与 1 项既有 Claude jsdom 超时（详见第 4 节）；macOS **受阻** |
| **A15** | macOS 只读预检、H02 终验与 Unix 桥旁证边界 | **源码与静态审查通过（`e3893a8a`）**；macOS 实机 **受阻（无 Mac 机器）** |
| **A16** | macOS 桥安装布局与边界 | Windows `bridge_install::tests::` **19/19 通过**，目录注册与 `index.js` 布局未改动；macOS 实机 **受阻** |
| **A17a** | macOS 未知组合只读边界 | **通过（静态边界 + 强化的未登记测试断言）**；仅保留 v2.2.5，未登记 v2.5.1；macOS 实机待验 |
| **A17b** | macOS v2.5.1 arm64 新增登记 | **待专项复验（本轮未登记，不宣称已支持）** |
| **A18** | 交付、隔离规范与可复审性 | **通过**（本文档 + `8c89b2ee` + 实时 SHA-256 + 满足 F0 的安全手测指引） |

---

## 4. F9 冻结候选（`8c89b2ee`）串行实测记录

以下全部 Windows 命令在冻结代码提交 **`8c89b2ee6b14d6c31812c0b37159e86eb7c440a1`** 上**严格串行**执行（Rust 与全量 Vitest 不并发；Rust 测试设置 `CARGO_PROFILE_TEST_DEBUG=0`、`CARGO_INCREMENTAL=0`）：

| # | 命令 | 退出码 | 精确计数 / 输出摘要 |
| --- | --- | --- | --- |
| 1 | `git rev-parse HEAD` | `0` | `8c89b2ee6b14d6c31812c0b37159e86eb7c440a1` |
| 2 | `git diff --check` | `0` | 干净（无空白/冲突标记错误） |
| 3 | `pnpm check` | `0` | `check:capabilities` 通过、`format:check` 通过、`lint` 0 errors / 21 既有 warnings、`check:i18n` **4640 键**通过、`check-error-codes` **612 码**通过、`tsc && vite build` 成功（9.47s） |
| 4 | `pnpm build:mobile` | `0` | `tsc && vite build --config vite.config.mobile.ts` 成功（7.62s） |
| 5 | `pnpm exec vitest run tests/mobile` | `1` | 文件：**230 passed / 1 failed (231)**；用例：**4788 passed / 1 failed / 4 todo (4793)**（437.62s）。全部 OpenCode 测试与 `SubagentDetail.test.tsx` 通过；唯一失败为既有无关的 Claude 会话书签测试 `SessionDetail.test.tsx > 扩窗到顶（MAX_LIMIT）仍未命中 → miss 横幅`（单跑亦 14.67s > 10s `waitFor` 超时） |
| 6 | `cargo fmt --manifest-path src-tauri/Cargo.toml --all -- --check` | `0` | 干净 |
| 7 | `cargo check --manifest-path src-tauri/Cargo.toml --locked --lib` | `0` | 通过（2m 10s） |
| 8 | `cargo clippy --manifest-path src-tauri/Cargo.toml --locked --lib -- -D warnings` | `0` | **0 warnings / 0 errors**（2.46s） |
| 9 | `cargo test --manifest-path src-tauri/Cargo.toml --locked --lib opencode_native -- --test-threads=1` | `0` | **770 passed; 0 failed; 25 ignored**（795 collected，156s） |
| 10 | `cargo test --manifest-path src-tauri/Cargo.toml --locked --lib opencode_outbox -- --test-threads=1` | `0` | **63 passed; 0 failed; 0 ignored**（63 collected） |
| 11 | `cargo test --manifest-path src-tauri/Cargo.toml --locked --features opencode-coordinator-tests --lib opencode_native -- --test-threads=1` | `0` | **770 passed; 0 failed; 25 ignored**（795 collected，156.68s） |
| 12a | `cargo test --locked --features opencode-coordinator-tests --test opencode_native_windows -- --test-threads=1` | `101` | **18 passed; 2 failed; 0 ignored**（81.65s）：`windows_native_action_is_refused_before_dispatch_or_ledger_write`（旧用例预期 `OC_PLATFORM_UNVERIFIED` 409，现入口已放开命中 `OC_ACTION_INVALID` 400）、`live_same_sid_view_without_window_selector_refuses_instead_of_picking_one`（`service_b` 收到 1 次 `GET /api/info` 探针） |
| 12b | `cargo test --locked --features opencode-coordinator-tests --test opencode_native_windows_revoke -- --test-threads=1` | `0` | **16 passed; 0 failed; 0 ignored**（86.16s） |
| 12c | `cargo test --locked --features opencode-coordinator-tests --test opencode_native_windows_phase3_fixup -- --test-threads=1` | `0` | **2 passed; 0 failed; 0 ignored**（0.48s） |
| 12d | `cargo test --locked --features opencode-coordinator-tests --test opencode_native_windows_window_only_create -- --test-threads=1` | `0` | **31 passed; 0 failed; 0 ignored** |
| 12e | `cargo test --locked --features opencode-coordinator-tests --test opencode_native_windows_first_send -- --test-threads=1` | `101` | **141 passed; 29 failed; 0 ignored**（1181.60s）：全部 **`per_op_*` 16/16**、全部 **`rework_*` 10/10**、**31/32 `p2_*`** 通过。失败归类：(1) 9 项旧 `winclose_task_5a_*` + 3 项旧用例缺新修订头报 409 `OC_BINDING_STALE`；(2) 10 项旧 `winclose_task_7a_*` 走旧终端注入命中 D23 `OC_LEGACY_DISABLED`；(3) 6 项旧 `windows_cold_worker_*`/`windows_outbox_worker_*` 缺 F5 回合终态/采集续期；(4) `p2_attachment_eleven_files_are_rejected_without_session_write` 在 20 分钟全套长跑中 11 次上传偶发 409 `OC_BINDING_STALE`（同提交定向 `p2_attachment_` 为 **12/12 通过**） |
| 13 | `pnpm tauri build --no-bundle` | `0` | 构建成功（hook-helper 10m 29s + 主程序 14m 27s，仅既有 1 条 `unused_imports` warning：`binding_key_windows.rs:137`） |

---

## 5. 无注入 Release 候选产物与安全隔离手测说明（严格满足 F0）

### 实时产物核验（2026-12-21）

- **构建提交**：`8c89b2ee6b14d6c31812c0b37159e86eb7c440a1`（默认无测试特性，`opencode-coordinator-tests` 由 `mod.rs:7-8` 硬编译门禁止进入 Release）
- **产物路径**：`E:\LLMproject\Github\tuvis-worktree2\src-tauri\target\release\tuvis.exe`
- **文件大小**：`73788928` 字节
- **最后修改时间**：`2026/12/21 5:22:03`
- **SHA-256**：`DF0A898C3921A06DFBF3BCF0FD3EF22AF0F589005E3444A1A788B95F3C2276E1`

### 满足 F0 规范的手测启动说明（严禁对 Release 使用 `$env:TUVIS_HOME`）

> **重要警告（F0 红线）**：`src-tauri/src/database/connection.rs:7-47` 中 `TUVIS_HOME` **仅在 `cfg!(debug_assertions)` 的 Debug/Test 构建生效**。Release 生产构建 `tuvis.exe` **完全忽略 `TUVIS_HOME`**，一律读写当前 Windows 账户的真实 `dirs::home_dir()`（`%USERPROFILE%\.tuvis`），且不会自动隔离 OpenCode、插件、观察者与用量采集。

1. **校验候选文件完整性**（不启动应用）：
   ```powershell
   Get-FileHash -LiteralPath E:\LLMproject\Github\tuvis-worktree2\src-tauri\target\release\tuvis.exe -Algorithm SHA256
   ```
   确认输出哈希为 `DF0A898C3921A06DFBF3BCF0FD3EF22AF0F589005E3444A1A788B95F3C2276E1`。
2. **安全隔离方式（二选一）**：
   - **推荐（Release 真机手测）**：在**独立 Windows 测试系统账号**或**虚拟机**中复制并运行 `tuvis.exe`，使用新建的隔离测试项目目录与新开的托管 OpenCode 窗口执行 [用户手测清单](2026-12-20-opencode-windows-macos-manual.md)（优先 **H01、H03、H06、H07、H08**），避免影响日常账号的 `~/.tuvis/tuvis.db`、真实会话与权限。
   - **备选（若需在当前账号验证隔离目录）**：仅使用 Debug 构建并配合独立目录，且须同步隔离 OpenCode 配置、观察目录与临时测试项目；**不得**将 Debug 观察结论记作 Release 产物已测。
3. **本 Agent 未自动启动 `tuvis.exe`，未替换用户运行中的程序，未勾选手测清单。**

---

## 6. 未执行的 macOS 命令清单（受阻：无 macOS 机器）

以下全部命令须在 macOS 主机检出完全相同的冻结代码提交 **`8c89b2ee6b14d6c31812c0b37159e86eb7c440a1`** 后串行执行（切勿用 Windows 零收集或历史探测替代）：

```sh
git rev-parse HEAD   # 确认 = 8c89b2ee6b14d6c31812c0b37159e86eb7c440a1
pnpm install --frozen-lockfile
pnpm check
pnpm build:mobile
pnpm exec vitest run tests/mobile
pnpm tauri build --no-bundle

cd src-tauri
cargo fmt --all -- --check
cargo check --locked --lib
cargo clippy --locked --lib -- -D warnings
cargo test --locked --lib opencode_native -- --test-threads=1
cargo test --locked --lib opencode_outbox -- --test-threads=1
cargo test --locked --features opencode-coordinator-tests --test opencode_native_remote per_op_mac_ -- --test-threads=1
cargo test --locked --features opencode-coordinator-tests --test opencode_pin_readonly --test opencode_attachment_binding_regression -- --test-threads=1
cargo test --locked --lib opencode_native::bridge::unix::tests:: -- --test-threads=1
```

> 禁止运行 `bridge_unix.rs::live_tests` 或全量 `--ignored`。

---

## 7. 原会话重点复审位置与剩余缺口

1. **2.6.4 现场 OpenAPI 实测（F1 剩余项）**：本机 `opencode.ps1` v2.6.4 无离线导出命令且未在无隔离契约下访问日常配置，未伪造 `windows-openapi-2.6.4.json`；需用户在隔离手测（H01）时确认 2.6.4 真实托管窗口文字发送已恢复，并在获准隔离环境下采集脱敏 2.6.4 OpenAPI 归档。
2. **macOS `#[cfg(not(windows))]` / `#![cfg(target_os = "macos")]` 实机编译与执行（F4/F7）**：重点关注 `projection.rs::apply_mac_admission_and_evidence`、`projection.rs::check_macos_snapshot_revocation`、`projection.rs::check_macos_bridge_conflict`、`projection.rs::record_verified_macos_revocation`、`actions.rs:6516-6559` 及 `tests/opencode_native_remote.rs` 在 macOS 主机的实际编译与测试通过率。
3. **Windows 既有旧集成用例适配债（F9 实测暴露）**：`opencode_native_windows`（2 项）与 `opencode_native_windows_first_send`（28 项旧 `winclose_task_5a/7a` / `cold_worker` / 旧修订头用例 + 1 项长跑偶发 `p2_attachment_eleven_files`）已在第 4 节逐类披露，供原会话评估是否在后续批次统一迁移旧 `winclose_task_*` 夹具。
4. **既有无关 Claude 移动端慢测**：`tests/mobile/SessionDetail.test.tsx:1702`（`扩窗到顶（MAX_LIMIT）仍未命中 → miss 横幅`）在 Windows jsdom 耗时 ~14.6s 超过其 10s `waitFor` 上限，与 OpenCode 改动无关，未擅自修改其超时阈值。
5. **macOS v2.5.1（A17b）**：继续保持未登记，需独立四阶段归属取证与工程审批后方可开放。
