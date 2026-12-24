# OpenCode Windows 与 macOS 逐功能兼容及原生操控改造 — 执行与验收结果

2026-12-20 · **可复审，部分待验证（Windows 本地候选已构建，macOS 未实机执行，部分旧测试待补）**

> **[已撤回 / RETRACTED]** 本文第 5 节原提供的 Release 版 `$env:TUVIS_HOME` 隔离启动命令**已撤回**。经核对 `src-tauri/src/database/connection.rs`（第 7–47 行），`TUVIS_HOME` 仅在 `cfg!(debug_assertions)` 为真的 debug/test 构建中读取；Release 生产构建完全忽略 `TUVIS_HOME`，一律使用 `dirs::home_dir()` 真实用户目录。即使使用 debug/test 构建设置 `TUVIS_HOME`，也不能保证 OpenCode、插件、观察者与用量采集等外部状态完全隔离。如需隔离验证 Release 构建，必须使用独立测试系统账号、虚拟机或经核实的等价隔离环境，不得依赖 `TUVIS_HOME`。

> 本文档按[实施计划](../plans/2026-12-20-opencode-windows-macos-per-op-admission.md)第 3 节要求编写。[用户手测清单](2026-12-20-opencode-windows-macos-manual.md)保持空白，待用户并行手工测试。本文未修改 `docs/MASTER-PLAN.md`，未登记 v2.5.1 arm64，未运行 `bridge_unix.rs::live_tests` 或全量 `--ignored`。

---

## 1. 候选定位与变更范围

| 项目 | 值 |
| --- | --- |
| 工作区 | `E:\LLMproject\Github\tuvis-worktree2` |
| 分支 | `main` |
| 产品源码基线 | `ffa43fcb` |
| 开工基线提交（`BASE`） | `0da7bd9a5f70ef1712a5aa3bcdf029496f872f17` |
| 代码候选提交（`CANDIDATE`） | `1d30f3d9beac353283cd142374192bab44b41f47` |
| 统计差异 | `41 files changed, 8649 insertions(+), 705 deletions(-)` |
| 报告所在提交 | 单独提交（晚于 `CANDIDATE`，不改变代码产物） |
| 暂存/推送状态 | 仅本地提交，**未推送、未发布、未打 tag** |

### 可复制复核命令

```bash
git diff --stat 0da7bd9a5f70ef1712a5aa3bcdf029496f872f17..1d30f3d9beac353283cd142374192bab44b41f47
git diff 0da7bd9a5f70ef1712a5aa3bcdf029496f872f17..1d30f3d9beac353283cd142374192bab44b41f47 -- src-tauri src tests
```

### 本轮提交列表（按顺序）

1. `7cfb09d0` — `test(opencode): isolate Windows production admission fixtures`（T0）
2. `798dcbf5` — `feat(opencode): evaluate shared operation contracts independently`（T1）
3. `54010040` — `feat(opencode): separate live Windows admission from build history`（T2）
4. `dd6f07da` — `feat(opencode): separate macOS read eligibility from live window verification`（T2M）
5. `884c4913` — `feat(opencode): project shared operation states with platform evidence`（T3）
6. `a4f90602` — `fix(opencode): tighten partial read failure propagation and projection tests`（T3 复审修复）
7. `8f3739a3` — `fix(opencode): pin the observed capability revision through dispatch`（T4）
8. `eb9318d3` — `fix(opencode): complete revision pinning on macOS and existing tests`（T4 复审修复）
9. `e04a915d` — `fix(opencode): fix macOS revision compile errors and outbox fixture SQL`（T4 二次复审修复）
10. `a13abf69` — `fix(opencode): verify native effects against the original request`（T5）
11. `0fb835c1` — `fix(opencode): enforce persisted revocations and unpause pending guard`（T5 复审修复）
12. `fbde1755` — `fix(opencode): verify queue ownership and turn-by-turn dispatch`（T6）
13. `0e7a9320` — `fix(opencode): enforce turn-by-turn check inside claim transaction`（T6 复审修复）
14. `2dee7478` — `feat(mobile): render OpenCode actions from current operation decisions`（T7）
15. `2b6f50e5` — `fix(mobile): decouple session options pause and freeze queue revisions`（T7 复审修复）
16. `acd768c7` — `fix(mobile): move OpenCode attachment guidance to remote settings`（T8）
17. `41447fd8` — `test(opencode): verify macOS bridge layout and admission boundaries`（T8M）
18. `1d30f3d9` — `fix(opencode): resolve clippy warnings and pass capability revision in legacy p2 test helpers`（Pre-T9 清理）

### 保留未触碰的用户原有文件（未暂存、未提交、未覆盖）

- 已修改：`AGENTS` 无变更；`.agents/skills/cli-native-capability-probe/{SKILL.md,assets/report-template.md,evals/evals.json,references/instance-binding.md,references/operation-contracts.md}`、`docs/engineering/specs/2026-12-19-opencode-windows-per-op-admission-design.md`
- 未跟踪：`.agents/skills/cli-native-capability-probe/{assets/dispatch-template.md,references/cross-platform.md}`、`docs/engineering/acceptance/2026-12-20-opencode-windows-macos-manual.md`、`docs/engineering/plans/2026-12-20-opencode-macos-compatibility-probe{,-r2}.md`、`docs/engineering/plans/2026-12-20-opencode-windows-macos-per-op-admission.md`、`docs/engineering/plans/2026-12-20-opencode-windows-per-op-admission.md`、`docs/engineering/specs/2026-12-20-opencode-windows-macos-per-op-admission-design.md`

---

## 2. 任务表（T0–T9、T2M、T8M）

| 任务 | 实施状态 | 独立复核 | 提交 | 未闭合问题 / 备注 |
| --- | --- | --- | --- | --- |
| T0 | 完成 | `reviewer` APPROVED | `7cfb09d0` | `per_op_view_is_read_only` 1/1 通过；`per-op-full.json` 已创建；`openapi.contract.json` 保留未改 |
| T1 | 完成 | `reviewer` APPROVED | `798dcbf5` | 88/88 contract 测试通过（RED 84/85）；2 条 Minor 备注（`supports_attachments` 必填检查、`only_delivery_words` 空枚举） |
| T2 | 完成 | `reviewer` + `reviewer_senior` APPROVED | `54010040` | `windows_admission` 34/34、`per_op_` 4/4；2 条 Minor 备注（陈旧注释、`seal_windows_action` 可选 steer 加固） |
| T2M | 完成（源码+测试） | `reviewer` + `reviewer_senior` APPROVED | `dd6f07da` | Windows `cargo check` 通过、`attribution_evidence` 7/7、`binding_gate` 37/37；v2.5.1 未登记；macOS 集成测试未执行 |
| T3 | 完成 | `reviewer` APPROVED | `884c4913`, `a4f90602` | `per_op_` 6/6、`windows_pending_scope_` 3/3；`per_op_mac_projection_` 2 项已编写（macOS 未执行） |
| T4 | 完成 | `reviewer` + `reviewer_senior` APPROVED | `8f3739a3`, `eb9318d3`, `e04a915d` | 修正 `Snapshot::native_project_id`、重写 3 项 `per_op_mac_revision_*`、修复 `legacy_target_fixture` SQL；`per_op_` 10/10 |
| T5 | 完成 | `reviewer` + `reviewer_senior` APPROVED | `a13abf69`, `0fb835c1` | `opencode_native_revocations` 已接通 view/authority/final-claim；`actions` 138/138、`per_op_` 14/14；`record_revocation_conn` 当前为 `#[cfg(test)]`（见第 5 节复审重点 1） |
| T6 | 完成 | `reviewer` + `reviewer_senior` APPROVED | `fbde1755`, `0e7a9320` | 事务内重验 `previous_turn_state_in_transaction`、加强 `Send(Steer)` 联表校验、修复 `MIN(o.seq)`；`per_op_` 16/16、`phase3_fixup` 2/2 |
| T7 | 完成 | `reviewer` APPROVED | `2dee7478`, `2b6f50e5` | 8/8 测试文件 440/440 通过；空队列 `session-options-outbox-pause` 已与 `readAgents` 解耦；冻结修订不再回退 live 值 |
| T8 | 完成 | `reviewer` APPROVED | `acd768c7` | `OpenCodeNativePanel`/`RemoteSettings`/`MessageComposer` 通过、`check:i18n` 通过（4637 键）；附件问号已移除、限额已移至设置页 |
| T8M | 完成（源码+测试） | `reviewer` + `reviewer_senior` APPROVED | `41447fd8` | Windows `bridge_install::tests::` 19/19 通过；安装布局未改动；macOS 布局测试与桥测试未执行 |
| T9 | 完成（部分未全绿） | `reviewer_senior` APPROVED（全量差异） | `1d30f3d9` + 报告提交 | `pnpm tauri build --no-bundle`、`pnpm check`、`pnpm build:mobile`、`cargo fmt/check/clippy`、`per_op_` 16/16、`phase3_fixup` 2/2 通过；全量测试存在下文详述失败与 macOS 未执行项 |

---

## 3. 验收表（A00–A18，A17a / A17b 分列）

| 编号 | 平台、构建及形态 | 用例与命令或手测编号 | 预期与实际 | 探针写 / 目标业务写 / 旁观业务写 / 重投 | 状态、证据位置与缺口 |
| --- | --- | --- | --- | --- | --- |
| A00 | Windows 隔离合成夹具 | `per_op_view_is_read_only` | 预期 1/1 通过且 0 写；实际 1/1 通过 | 0 / 0 / 0 / 0 | **通过**（`7cfb09d0`） |
| A00 | macOS 隔离基线 | `opencode_native_remote -- --list` | 预期列出 3 项基线用例；Windows 零收集（`#![cfg(target_os = "macos")]`），源码确认 3 项均存在 | 未知 / 未知 / 未知 / 未知 | **受阻（无 macOS 机器）** |
| A01 | 双端共用契约层 | `opencode_native::contract::` | 预期缺 `steer` 不阻普通发送、独立判断各操作；实际 RED 84/85 → GREEN 88/88 | 不适用 | **通过**（`798dcbf5`） |
| A02 | Windows 普通托管 / 外接 | `windows_admission`、`per_op_` | 预期未登记兼容托管可放行、外接/缺指纹/缺桥拒写；实际 `windows_admission` 34/34、`per_op_` 4/4 | 0 / 0 / 0 / 0（读视图） | **通过（隔离测试）**（`54010040`）；真机待用户手测 H01 |
| A03 | Windows 局部读失败隔离 | `per_op_`、`windows_pending_scope_` | 预期 5 读源单点故障不丢整页、缺表单提交不阻发送；实际 `per_op_` 6/6、`windows_pending_scope_` 3/3 | 0 / 0 / 0 / 0 | **通过（隔离测试）**（`884c4913`, `a4f90602`） |
| A03 | macOS 视图投影 | `per_op_mac_projection_*` | 预期预检不宣称实时 ACK、未登记保留读拒写；源码已写并过静态审查 | 未知 / 未知 / 未知 / 未知 | **未执行（无 macOS 机器）** |
| A04 | Windows 修订锁定 | `per_op_object_revision_*`、`opencode_native_windows_revoke` | 预期旧/缺/重复修订 0 写、已有动作只读回读；`per_op_` 16/16 通过；T9 `revoke` 14 通过 / 2 失败 | 0 / 0 / 0 / 0（拒绝路径） | **部分通过**（`revoke` 2 项在 T9 失败，见第 4 节） |
| A04 | macOS 修订锁定 | `per_op_mac_revision_*` | 预期探针前拒绝旧/缺/重复修订；源码已写并过静态复审 | 未知 / 未知 / 未知 / 未知 | **未执行（无 macOS 机器）** |
| A05–A08 | Windows 原生效果与撤销 | `per_op_`、`actions`、`p2_` | `actions` 138/138、`per_op_` 14/14；`p2_` 28 通过 / 4 失败（附件队列化/代际变更/测试夹具证据改写） | 详见各测试 | **部分通过**（`p2_` 4 项待查；真机待手测 H03–H05） |
| A05–A08 | macOS 原生效果 | `per_op_mac_effect_*`、`opencode_attachment_binding_regression` | 源码已写 | 未知 / 未知 / 未知 / 未知 | **未执行（无 macOS 机器）** |
| A09–A11 | Windows 逐回合队列与插队 | `opencode_outbox`、`per_op_queue_*`、`phase3_fixup` | `per_op_` 16/16、`phase3_fixup` 2/2；`opencode_outbox` 56 通过 / 1 失败（Windows POSIX 路径 `/a`） | 0（拒绝路径） | **部分通过**（真机待手测 H06–H08） |
| A09–A11 | macOS 逐回合队列 | `per_op_mac_queue_*` | 源码已写 | 未知 / 未知 / 未知 / 未知 | **未执行（无 macOS 机器）** |
| A12 | 双端手机 UI 逐项渲染 | T7 8 个 Vitest 文件、`OpenCodeNativeAttachmentIsolation` | T7 440/440、`AttachmentIsolation` 9/9 通过；全量 `vitest run tests/mobile` 出现 21 个旧 OpenCode 测试 mock 缺 `operationDecisions` + 2 个并行编译超时 | 不适用 | **部分通过**（待补旧测试 mock；待手测 H01/H02/H09） |
| A13 | 手机输入区与设置页限额 | `OpenCodeNativePanel`、`RemoteSettings`、`MessageComposer`、`check:i18n` | 问号与展开提示已移除，设置页新增 `5 MiB / 20 MiB / 10`，`check:i18n` 4637 键通过 | 不适用 | **通过（自动化）**（待手测 H02） |
| A14 | 双端独立回归与候选构建 | T9 全套命令与 `pnpm tauri build --no-bundle` | Windows 发布候选构建成功（SHA-256 见第 5 节）；存在 5 项测试命令非 0 退出码 | 不适用 | **部分通过 / 未全绿**（详见第 4 节） |
| A15 | macOS 只读与 H02 终验分离 | `per_op_mac_*`、`attribution_evidence`、`binding_gate` | Windows 上 `attribution_evidence` 7/7、`binding_gate` 37/37；macOS 集成测试 9 项已编写未执行 | 0（只读设计约束） | **受阻（无 macOS 机器）** |
| A16 | macOS 桥安装布局与边界 | `per_op_mac_installer_registers_a_directory_with_index_js`、`bridge_install::tests::` | Windows 上 `bridge_install::tests::` 19/19；安装布局未改动；macOS 实测未执行 | 不适用 | **受阻（macOS 布局/桥/握手未执行）** |
| A17a | macOS 未知组合只读边界 | `attribution_evidence.rs` 检查 | 仅保留 v2.2.5 `H02_ANCHOR_SHA256`，**未登记 v2.5.1 arm64**，未运行 `live_tests` | 0 / 0 / 0 / 0（静态契约） | **通过（静态边界）**；macOS 实机待验 |
| A17b | macOS v2.5.1 arm64 新增登记 | 独立专项复验（四阶段） | 未完成目标窗口实收无关事件、产品路径无注入验证与工程审批，**本轮不登记** | 未知 / 未知 / 未知 / 未知 | **待专项复验（不宣称已支持）** |
| A18 | 交付与可复审性 | 本文档 + `1d30f3d9` + `tuvis.exe` | 基线/候选/变更范围/产物指纹/未执行命令/复审重点齐全 | 不适用 | **通过（可复审，部分待验证）** |

---

## 4. T9 实际测试命令、结果与缺口（`CANDIDATE = 1d30f3d9`）

由独立 `verifier` 在冻结候选 `1d30f3d9beac353283cd142374192bab44b41f47` 上执行（未改动源码、未运行 `live_tests` 或 `--ignored`）：

| # | 命令 | 退出码 | 结果 / 精确计数 |
| --- | --- | --- | --- |
| 1 | `git rev-parse HEAD` | 0 | `1d30f3d9beac353283cd142374192bab44b41f47` |
| 2 | `git diff --check` | 0 | 干净 |
| 3 | `git diff --stat 0da7bd9a..1d30f3d9` | 0 | `41 files changed, 8649 insertions(+), 705 deletions(-)` |
| 4 | `pnpm check` | 0 | 通过（capabilities、format:check、lint 0 error / 21 既有 warning、check:i18n、check-error-codes、build） |
| 5 | `pnpm build:mobile` | 0 | 通过 |
| 6 | `pnpm exec vitest run tests/mobile` | **1** | 文件：208 通过 / **23 失败**（231）；用例：4690 通过 / **82 失败** / 4 todo（4776），490.69s |
| 7 | `cargo fmt --manifest-path src-tauri/Cargo.toml --all -- --check` | 0 | 干净 |
| 8 | `cargo check --manifest-path src-tauri/Cargo.toml --locked --lib` | 0 | 通过（16.92s） |
| 9 | `cargo clippy --manifest-path src-tauri/Cargo.toml --locked --lib -- -D warnings` | 0 | 通过（0 warning / 0 error，0.62s） |
| 10 | `cargo test --manifest-path src-tauri/Cargo.toml --locked --lib opencode_native -- --test-threads=1` | **101** | 729 通过 / **25 失败** / 25 忽略（779） |
| 11 | `cargo test --manifest-path src-tauri/Cargo.toml --locked --lib opencode_outbox -- --test-threads=1` | **101** | 56 通过 / **1 失败** / 0 忽略（57） |
| 12 | `cargo test --manifest-path src-tauri/Cargo.toml --locked --features opencode-coordinator-tests --test opencode_native_windows_first_send per_op_ -- --test-threads=1` | 0 | **16 通过** / 0 失败 / 0 忽略（144 filtered out） |
| 13 | `cargo test --manifest-path src-tauri/Cargo.toml --locked --features opencode-coordinator-tests --test opencode_native_windows_revoke -- --test-threads=1` | **101** | 14 通过 / **2 失败** / 0 忽略（16） |
| 14 | `cargo test --manifest-path src-tauri/Cargo.toml --locked --features opencode-coordinator-tests --test opencode_native_windows_phase3_fixup -- --test-threads=1` | 0 | **2 通过** / 0 失败 / 0 忽略（2） |
| 15 | `cargo test --manifest-path src-tauri/Cargo.toml --locked --features opencode-coordinator-tests --test opencode_native_windows_window_only_create -- --test-threads=1` | **101** | **编译错误**：`tests\opencode_native_windows_window_only_create.rs:1228:5` 结构体字面量缺少私有字段 `operation_decisions` |
| 16 | `pnpm tauri build --no-bundle` | 0 | 构建成功（45m 40s，1 条 `unused_imports` warning：`binding_key_windows.rs:137`） |

### 失败项分类与说明

1. **旧测试 mock / 夹具适配债（可独立修复）**：
   - `vitest run tests/mobile` 中的 21 个既有 `tests/mobile/OpenCode*.test.tsx` 文件失败（`OpenCodeAcknowledgedSendWindowIsolation`、`OpenCodeAcknowledgedStorageTransfer`、`OpenCodeActionPostTimeout`、`OpenCodeConcurrentVerifyBindingRegression`、`OpenCodeConfirmedAttachmentIsolation`、`OpenCodeConfirmUnknown`、`OpenCodeConfirmUnknownRaceRegression`、`OpenCodeLegacySendAnchorWindow`、`OpenCodeNativeDecisionAnchor`、`OpenCodeNativeInboxReEdit`、`OpenCodeNativeNoticePresentation`、`OpenCodeNativeReturnToBinding`、`OpenCodeNativeVerifyFeedback`、`OpenCodeNonSendAnchorPersistenceIsolation`、`OpenCodeRemountManualVerifyIsolation`、`OpenCodeRouteVersionRecoveryIsolation`、`OpenCodeSendRemountWindowIsolation`、`OpenCodeStaleSendReceiptDraftIsolation`、`OpenCodeStopBudgetAlignment`、`OpenCodeUnclaimedSendRegression`、`OpenCodeVerifyAfterConfirmRegression`）：mock `view` 缺少 T7 引入的 `operationDecisions` 字段。另 2 个（`SessionDetail.test.tsx`、`SubagentDetail.test.tsx`）在并行编译 Rust 时超时。
   - `opencode_native_windows_window_only_create.rs:1228:5`：`PublicNativeView` 增加私有字段 `operation_decisions` 后，该测试文件内的结构体字面量需改用构造器或公开字段。
   - `opencode_native_windows_first_send` 的 `p2_` 剩余 4 项（T9 前 Pre-Polish 阶段记录，28/32 通过）：`p2_attachment_only_send_delivers_uploaded_bytes`、`p2_attachment_same_name_distinct_bytes_and_text_are_delivered_once`（第二条因 T6 逐回合队列化未直派）、`p2_attachment_same_session_other_window_cannot_consume_object`（中途改写测试证据致 `capabilityRevision` 变化）、`p2_attachment_eleven_files_are_rejected_without_session_write`（11 文件循环报 `OC_GENERATION_MISMATCH`）。
2. **Windows 环境下既有/环境相关失败**：
   - `--lib opencode_outbox`（1 项）：`database::dao::opencode_outbox::target_tests::target_view_reads_only_the_selected_directory`（POSIX 路径 `/a` 在 Windows 上不满足 `is_absolute()`）。
   - `--lib opencode_native`（25 项）：22 项为 `projection::tests` / `route_race_tests` 中依赖 macOS 语义的用例（在 Windows 下返回 `OC_GATE_SEMANTICS_UNPROVEN` 等），以及 `client::tests::windows_scope_accepts_drive_rooted_location_and_keeps_legacy_root`、`outbox::listener_gate_tests::superseded_listener_token_stops_outbox_task`、`windows_projection::display_cache_tests::complete_window_identity_isolated_and_pruned_by_fresh_observation`。
3. **需重点排查的竞态/回归**：
   - `opencode_native_windows_revoke`（2 项，T4 时 16/16 通过、T9 时 14/16 通过）：`windows_established_sse_device_store_contention_closes_stream_then_reconnect_sees_newest_revision`、`windows_view_after_window_permit_held_returns_busy_without_waiting_device_store`。

### 未执行的 macOS 命令（需在 macOS 同提交 `1d30f3d9` 上执行）

```sh
git rev-parse HEAD
pnpm install --frozen-lockfile
pnpm check
pnpm exec vitest run tests/mobile
pnpm build:mobile
pnpm tauri build --no-bundle
cd src-tauri
cargo fmt --all -- --check
cargo check --locked --lib
cargo clippy --locked --lib -- -D warnings
cargo test --locked --lib opencode_native -- --test-threads=1
cargo test --locked --lib opencode_outbox -- --test-threads=1
cargo test --locked --lib opencode_native::bridge_install::tests::per_op_mac_installer_registers_a_directory_with_index_js -- --test-threads=1
cargo test --locked --lib opencode_native::bridge::unix::tests:: -- --test-threads=1
cargo test --locked --lib opencode_native::bridge_install::tests:: -- --test-threads=1
cargo test --locked --features opencode-coordinator-tests --lib opencode_native -- --test-threads=4
cargo test --locked --features opencode-coordinator-tests --lib close_does_not_kill_opencode
cargo test --locked --features opencode-coordinator-tests --test opencode_native_remote --test opencode_pin_readonly --test opencode_attachment_binding_regression
cargo test --locked --features opencode-coordinator-tests --test opencode_native_remote per_op_mac_ -- --test-threads=1
```

---

## 5. 交用户手测与原会话复审重点

### Windows 手测候选产物

| 属性 | 值 |
| --- | --- |
| 绝对路径 | `E:\LLMproject\Github\tuvis-worktree2\src-tauri\target\release\tuvis.exe` |
| 平台 / 架构 | Windows `x86_64-pc-windows-msvc` |
| 构建特性 | 无测试特性（`pnpm tauri build --no-bundle`，非 `opencode-coordinator-tests`） |
| 大小 | `73668608` 字节 |
| 生成时间 | `2026-12-20T12:17:43.6276488+08:00` |
| SHA-256 | `F064D8E36CBAA004936CC72F18957383749795C51CC2DBA6FD469CB5F7F55D59` |

> 注：以上为 `CANDIDATE = 1d30f3d9` 历史 Release 产物记录。返工开始时复核磁盘现状：`src-tauri/target/release/tuvis.exe` 已不存在；当前存在 `src-tauri/target/debug/tuvis.exe`（`99341824` 字节，`LastWriteTime` `2026/12/20 18:21:26`）。

### 隔离启动与回退方式

- **重要更正（已撤回原命令）**：原此处提供的 Release 版 `$env:TUVIS_HOME` PowerShell 隔离启动命令已**完全撤回并移除**。`src-tauri/src/database/connection.rs`（第 7–47 行）明确规定 `TUVIS_HOME` 仅在 `cfg!(debug_assertions)` 为真的 debug/test 构建中生效；Release 生产构建会直接忽略 `TUVIS_HOME` 并使用 `dirs::home_dir()` 对应的真实用户目录，误按原命令启动会直接读写日常 `~/.tuvis` 数据。即使在 debug/test 构建中设置 `TUVIS_HOME`，OpenCode、插件、观察者及采集等状态也不保证完全隔离。
- **正确隔离方式**：隔离验证 Release 构建必须使用**独立测试系统账号、虚拟机或经核实的等价隔离环境**（不要为测试修改生产数据目录策略）。
- 打开该隔离实例配对的远程页面，对照[用户手测清单](2026-12-20-opencode-windows-macos-manual.md)逐项记录（Windows 普通托管预期 H01–H10 适用；手工 `--server` 预期仅可读不可写）。
- **回到原有应用**：退出并结束隔离测试环境中的 `tuvis.exe` 进程，切回日常账号或重新打开原本安装的 Tuvis 即可。
- **macOS 复测**：目前无可用 macOS 构建产物；待在 macOS 检出 `1d30f3d9` 并执行第 4 节 macOS 命令与 `pnpm tauri build --no-bundle` 后，再按 `shasum -a 256 src-tauri/target/release/tuvis` 对照手测。

### 建议原设计会话重点复审的 3 个位置

1. **`opencode_native_revocations` 写入端门控与三处读端失败封闭**（`src-tauri/src/database/dao/opencode_actions.rs:1380`、`src-tauri/src/services/opencode_native/actions.rs:560`、`windows_projection.rs:3436`）：当前 `record_revocation_conn` / `NativeActionStore::record_revocation` 为 `#[cfg(test)]`，读端已在 view / authority_seed / final_claim 生效。请确认「自动写入撤销」是否留待下一批次，以及缺失摘要时 `check_windows_revocation` 返回 `Ok(None)`（由 `windows_hub_decision` 兜底拒绝）是否符合设计预期。
2. **直接 `Send(Steer)` 拒绝对齐与事务内 `previous_turn_state_in_transaction` 重验**（`src-tauri/src/services/opencode_native/actions.rs:2511-2547`、`6829-6860`）：复核所有直接 `Send(DeliveryKind::Steer)` 入口在无匹配 `opencode_outbox` + `opencode_native_actions` 行时均在 reserve/claim 前被拒，以及 T9 中 `opencode_native_windows_revoke` 2 项失败的根因。
3. **Windows `tracked_managed_target` 取消固定构建摘要匹配后的边界**（`src-tauri/src/services/opencode_native/windows_admission.rs:391-404`）：确认取消 `V243_SHA256` / `V243_CONTRACT_SHA256` 相等匹配后，所有生产调用方均不会将 `admission_recorded` 误读为写权限，且 `opencode_native_windows_first_send` 的 4 项 `p2_` 失败与 21 个旧移动端测试的 `operationDecisions` mock 缺失将在合入前收口。
