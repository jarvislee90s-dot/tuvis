# OpenCode 双平台逐功能兼容返工 — F0–F6 交接文档（供 F7–F9 接续）

2026-12-20 · **F0–F6 已完成并本地提交；F7–F9 按用户指示交由其他 Agent 接续并统一汇总最终报告**

> 本文档按用户 2026-12-20T23:26 指令生成，供后续 Agent 直接从当前 `HEAD` 接续执行 [返工任务书](../plans/2026-12-20-opencode-windows-macos-rework.md) 的 **F7 → F8 → F9**，并在最终汇总生成 [返工结果报告](2026-12-20-opencode-windows-macos-rework-results.md)（本会话未创建该最终报告，避免提前占位）。
> 本会话**未**修改 `docs/MASTER-PLAN.md`、**未**填写 [用户手测清单](2026-12-20-opencode-windows-macos-manual.md)、**未**登记 Mac v2.5.1、**未**放开 Windows 手工 `--server` 写权、**未**运行 `bridge_unix.rs::live_tests` 或全量 `--ignored`、**未**推送或发布。

---

## 1. 仓库与基线锚点

| 项目 | 值 |
| --- | --- |
| 工作区 | `E:\LLMproject\Github\tuvis-worktree2` |
| 分支 | `main`（仅本地提交，未推送、未打 tag） |
| 原始基线（`BASE`） | `0da7bd9a5f70ef1712a5aa3bcdf029496f872f17` |
| 首轮代码候选（`CANDIDATE_R1`） | `1d30f3d9beac353283cd142374192bab44b41f47` |
| 首轮报告提交 / 本轮返工开工 `HEAD` | `d93a8eef0ff663b8ceafde8b97806b32ceff08e1` |
| **F6 完成代码 `HEAD`（交接代码基线）** | `659e9eb4`（本交接文档单独提交于其后，不改动代码） |
| 差异统计（`d93a8eef..659e9eb4`） | `25 files changed, 5475 insertions(+), 481 deletions(-)` |
| 产物磁盘现状（返工开工时） | `src-tauri/target/debug/tuvis.exe` 存在（`99341824` 字节，`2026/12/20 18:21:26`）；`src-tauri/target/release/tuvis.exe` **缺失**（待 F9 重新构建无注入 Release 产物并重算 SHA-256） |
| F7 提前派发清理 | 用户指示停止于 F6 后，已立即 `kill` 提前派发的 `F7 macOS Preflight Worker` 并还原其未提交的 3 个文件（`src-tauri/src/remote/opencode_native.rs`、`src-tauri/src/services/opencode_native/projection.rs`、`src-tauri/tests/opencode_native_remote.rs`），未混入任何 F7 代码 |

### F0–F6 本地提交清单（按时间顺序，均位于 `d93a8eef` 之后）

| 序号 | 提交 | 任务 | 说明 |
| --- | --- | --- | --- |
| 1 | `0022ad5e` | F0 | `docs(opencode): F0 retract invalid release TUVIS_HOME isolation command` |
| 2 | `38377f5f` | F1 | `fix(opencode): F1 validate nullable delivery contracts` |
| 3 | `20afcf4a` | F2 | `fix(opencode): F2 propagate full operation contracts and align UI states` |
| 4 | `a7505169` | F3 | `fix(mobile): F3 freeze and forward object revisions for re-edit and queue steer` |
| 5 | `49576aa0` | F2 复审修复 | `fix(mobile): F2 address spec review items and queue execute guard` |
| 6 | `d6abbf8e` | F3 复审修复 | `fix(mobile): F3 track live windowIdentityRef and bump retract epoch on switch` |
| 7 | `4172f6a4` | F2 复审修复 | `fix(opencode): F2 tighten operation decision fail-closed gating` |
| 8 | `edc5e7ba` | F4 | `fix(opencode): F4 enforce frozen revisions across reserve, claim, and final write` |
| 9 | `48885a7e` | F5 | `fix(opencode): F5 wire real turn evidence for sequential outbox relay` |
| 10 | `181977c1` | F4 复审修复 | `fix(opencode): F4 close revision claim, route, contract digest, and macOS hash gaps` |
| 11 | `267b169f` | F5 复审修复 | `fix(opencode): F5 preserve interrupted turn evidence and inspect all turn records` |
| 12 | `2e5c6428` | F6 | `fix(opencode): F6 wire production revocations and non-blocking device store reads` |
| 13 | `659e9eb4` | F6 复审修复 | `fix(opencode): F6 bind revocation digest and add end-to-end revocation test` |

### 复核差异命令

```powershell
git log --oneline d93a8eef..659e9eb4
git diff --stat d93a8eef..659e9eb4
```

### 原样保留的用户文件（严禁重置、清理、覆盖或暂存提交）

- **已修改**：
  - `.agents/skills/cli-native-capability-probe/SKILL.md`
  - `.agents/skills/cli-native-capability-probe/assets/report-template.md`
  - `.agents/skills/cli-native-capability-probe/evals/evals.json`
  - `.agents/skills/cli-native-capability-probe/references/instance-binding.md`
  - `.agents/skills/cli-native-capability-probe/references/operation-contracts.md`
  - `docs/engineering/specs/2026-12-19-opencode-windows-per-op-admission-design.md`
- **未跟踪**：
  - `.agents/skills/cli-native-capability-probe/assets/dispatch-template.md`
  - `.agents/skills/cli-native-capability-probe/references/cross-platform.md`
  - `docs/engineering/acceptance/2026-12-20-opencode-windows-macos-manual.md`
  - `docs/engineering/plans/2026-12-20-opencode-macos-compatibility-probe-r2.md`
  - `docs/engineering/plans/2026-12-20-opencode-macos-compatibility-probe.md`
  - `docs/engineering/plans/2026-12-20-opencode-windows-macos-per-op-admission.md`
  - `docs/engineering/plans/2026-12-20-opencode-windows-macos-rework.md`
  - `docs/engineering/plans/2026-12-20-opencode-windows-per-op-admission.md`
  - `docs/engineering/specs/2026-12-20-opencode-windows-macos-per-op-admission-design.md`

---

## 2. F0–F6 逐项完成情况、实测计数与验收映射

| 编号及原验收项 | 改动核心与提交 | 独立审查结论 | 实测命令与精确计数（均为 `--locked`） | 已知 remarks / 遗留 |
| --- | --- | --- | --- | --- |
| **F0**（基线与隔离说明） | `0022ad5e`：在 [首轮报告](2026-12-20-opencode-windows-macos-results.md) 顶部与第 5 节醒目撤回 Release `$env:TUVIS_HOME` 启动命令（对照 `src-tauri/src/database/connection.rs:7-47`，`TUVIS_HOME` 仅在 `cfg!(debug_assertions)` 生效），保留全部历史数据并标注返工开工时 `release/tuvis.exe` 缺失 | `reviewer` **APPROVED**；`git show --stat 0022ad5e` 确认仅改 1 文件 | `git diff --cached --check` exit 0 | 无；F9 最终报告须延续 F0 隔离规范（Release 需专用账号/VM/等效隔离） |
| **F1**（A01、A02、A05） | `38377f5f`：在 `contract/operation.rs` 实现有界 `$ref` / 可空联合解析器（`MAX_SCHEMA_DEPTH=16`、`MAX_SCHEMA_NODES=128`、环检测、拒悬空/非本地 `$ref`/并列约束/`allOf`/`not`/`if`/`then`/`else`、`oneOf` 唯一命中、`null` 不证任何值），`response_delivery_safe` 覆盖全部分支，`contract.rs::evaluate_contract` 复用 `supports_delivery`/`response_delivery_safe`，`Send` 诊断给出稳定结构原因 | `reviewer` **APPROVED**（2 条非阻塞 Minor：`response_delivery_words_safe_resolved` 无 enum/const 的非空字符串支、非 delivery 处仍用单跳 `contract::resolve`） | RED：`contract::` 88/89（`rework_real_prompt_accepts_nullable_delivery` 失败）；GREEN：`opencode_native::contract::` **100/100**（exit 0）；`first_send rework_` **4/4**（exit 0） | **2.6.4 现场 OpenAPI 待实测**（本机 `opencode.ps1` v2.6.4 无离线导出命令，无安全隔离配置契约，未伪造 `windows-openapi-2.6.4.json`） |
| **F2**（A01、A03、A05、A10、A12） | `20afcf4a` + `49576aa0` + `4172f6a4`：保留完整 `OperationContract`（`contract_attachments`、`contract_steer`、`LocalQueueAdmission`），Windows 不再把本地优先/重绑固定为 Unknown；`build_operation_decisions` 严格 fail-closed（`OC_CONTRACT_ID_UNSUPPORTED`→`Unsupported`，`None` 原因→`Unknown`，`binding_required` 清零 `PromoteInbox`，Windows `send_decision`/`local_queue_admission` 为 `None`→`Unknown`，`permission_always` 受 `permission_rules_known` 约束）；前端统一三态隐藏/置灰、保留草稿与附件移除；`zh.json`/`en.json` 标明“历史登记”、按 `routeReasonCode` 分流、移除固定永久授权关闭文案；`execute()` 复检 `operationState` | `reviewer` + `reviewer_senior` 复审发现项均已修复提交（`49576aa0`、`4172f6a4`） | `pnpm check:i18n` **4640 键**（exit 0）；5 文件 Vitest **377/377**（`OpenCodeNativePanel` 299、`GatePresentation` 33、`Queue` 33、`OwnershipPresentation` 7、`MacAdmission` 5，后补测 `49576aa0` 复跑 2 文件 **340/340**）；`projection::tests::rework_` **2/2**（exit 0）；`cargo check --locked --lib` exit 0 | 无遗留阻断；全量 `tests/mobile` 其余旧 mock 迁移归 F8 |
| **F3**（A04、A10–A12） | `a7505169` + `d6abbf8e`：`OpenCodeNativePanel.tsx` 重新编辑冻结 `item.id`/`text`/`objectRevision`/目标/草稿版本并传入 `performInboxRetract`，仅正式 `settled + inbox_cancelled` 回填；新增 `windowIdentityRef` 与 `windowIdentity` 变化时同步递增 `retractEpochRef`，`awaitRetractOutcome` 加 `isStale` 提前退出；`OpenCodeNativeQueue.tsx` 为 `prioritize_outbox` 在弹窗前冻结并按 `opencodeNativeApi.ts` 原序发送 `x-opencode-capability-revision`/`x-opencode-object-revision`/`x-opencode-outbox-row-revision`，缺修订拒发，弹窗期间切窗/切回合/改行中止；`outbox-rebind`/`outbox-reedit` 补齐 `latestItem` 漂移检查 | `reviewer` **APPROVED**；`reviewer_senior` 关键发现（`windowIdentity` 闭包自比与缺 epoch 递增）已在 `d6abbf8e` 修复 | F3 5 文件 **381/381**（exit 0）；`d6abbf8e` 复跑 3 文件 **349/349**（`Queue` 41、`InboxReEdit` 9、`Panel` 299，exit 0） | 无遗留阻断 |
| **F4**（A04、A09–A11） | `edc5e7ba` + `181977c1`：新增 `reserve_scoped_with_revisions_in_transaction` 将修订原子写入 `INSERT`（不覆盖旧/NULL 行），移除事后 `record_revisions_conn` 生产调用并加 `#[cfg(test)]`；`claim_scoped_prioritized_checked_in_transaction` 对 `(None, None)` 修订失败封闭、校验 `device_valid_checked`、复核 `windows_action_scope` 与 `opencode_windows_window_routes` 活动路由；`PrioritizeOutbox` 传回双修订；`enqueue` 持久化真实 `contract_sha256`；`remote/api.rs` 上传签发前锁外复核 `capability_revision`；macOS `compute_mac_capability_revision` 改为返回 `Option<String>`（缺二进制摘要或契约摘要失败封闭，长度前缀编码 `window_binding`，纳入规范化 OpenAPI 摘要） | `reviewer` + `reviewer_senior` 收敛项均已在 `181977c1` 修复 | `opencode_actions::` **34/34**；`opencode_outbox::tests::rework_` **5/5**；`first_send per_op_` **16/16**；`cargo check --locked --lib` exit 0（macOS `compute_mac_capability_revision` 未在 Mac 机器编译运行） | Mac 端 `compute_mac_capability_revision` 需在 macOS 主机编译与运行 `opencode_native_remote` 复验 |
| **F5**（A09–A11、D24） | `48885a7e` + `267b169f`：移除无历史行默认 `no_previous_proven`；`previous_turn_state_in_transaction` 补齐 `"confirmed"` 分支且无 `natural_end` 保持 `Unknown`；`bind_started_turn_for_row_conn` 不再覆盖已有 `'interrupted'`/`'natural_end'` 且要求 `started_turn_id IS NULL OR started_turn_id = ?7`；`turn_evidence_for_record` 检视全部匹配 assistant 记录（任一中断即返回 `interrupted`）；移除仅靠 `time.idle >= time.busy` 推断 `natural_end`；`flush_outbox_scoped` 与 `dispatch` 在锁外 `observe_live_turn` 后传入真实状态给 `auto_dispatchable`；`windows_outbox_worker_scopes` 在 prepare 前检查 `claim_open`、按真 `MIN(o.seq)` 排除永久受阻队首并增加 `2s->4s->8s` 退避 | `reviewer` **APPROVED**；`reviewer_senior` 发现项（Critical 覆盖 `interrupted`、Important `.find()`/`time.idle` 推断/1Hz 轮询、Minor）均已在 `267b169f` 修复 | `opencode_outbox::tests::rework_` **6/6**（exit 0）；`opencode_native_windows_phase3_fixup` **2/2**（exit 0）；`first_send rework_` **8/9**（`rework_f5_busy_unpaused_native_queue_accepts_once` 与 `rework_f5_interrupted_turn_blocks_successor` 通过） | **1 项待 F8 排查**：`rework_f5_sequential_relay_waits_for_busy_confirmed_and_natural_end` 在 B 段报 `OC_GENERATION_MISMATCH`（`native source changed during projection` / `native TCP acceptor did not match the verified generation`），**未**削弱断言 |
| **F6**（A02、A04、A05–A08、A15） | `2e5c6428` + `659e9eb4`：新增 `RevocationSnapshot` / `lookup_revocations_batch_conn` / `try_lookup_revocations_batch`（`try_with` 非阻塞、同批一致）与 `RevocationBatchState`；GET 传 `reject_busy=device.is_some()` 遇忙立即返回 `OC_READ_BUSY` 不推进修订；SSE 传 `false` 不阻塞且 fail-closed；`check_windows_revocation` 缺摘要返回 `Err`；解除 `record_revocation_conn` / `NativeActionStore::record_revocation` 的 `#[cfg(test)]`；新增 `proven_reply_counterexample`（仅 2xx 明确矛盾且限定无歧义 `messageID`/`inboxID` 或实体形态，不误杀包装对象/超时/空列表/非 2xx）；`settle` 与 `settle_prioritized` 统一接入；`record_verified_windows_revocation` 绑定派发 `dispatched_contract_sha256`（不一致或缺失拒写 `Operation` 级撤销）；新增端到端 `rework_f6_end_to_end_settle_persists_revocation_and_rejects_after_restart`（无直接 SQL INSERT） | `reviewer_senior`（`659e9eb4`）**APPROVED**（0 Critical / 0 Important；2 条非阻塞 Minor：`record_verified_windows_revocation` 可改用 `binding.source.client` 读 OpenAPI、端到端测试拒写断言可进一步锁定具体错误码） | **5×2 竞争循环 10/10**（`windows_established_sse_device_store_contention_closes_stream_then_reconnect_sees_newest_revision` 5/5、`windows_view_after_window_permit_held_returns_busy_without_waiting_device_store` 5/5，每次收集 1 项）；全套 `opencode_native_windows_revoke` **16/16**（exit 0）；`revocation` 单测 **23/23**（exit 0）；`rework_proven_reply_counterexample` **1/1**（exit 0）；`rework_f6_end_to_end_settle_persists_revocation_and_rejects_after_restart` **1/1**（exit 0）；`cargo check --locked --lib` exit 0 | `#[cfg(not(windows))]` 的 `record_verified_revocation` 目前为 no-op，待后续 Agent 在 **F7** 对接 macOS 撤销键与验证 |

---

## 3. F7–F9 接续交接清单（未在本会话执行）

接手 Agent 请直接基于当前 `HEAD`（`659e9eb4` 加上本交接文档提交）按 [返工任务书](../plans/2026-12-20-opencode-windows-macos-rework.md) 继续执行：

### F7 — 让 Mac 预检、真实门控和诊断一致（A15–A17）
- **起点文件**：
  - `src-tauri/src/remote/opencode_native.rs:3823-3861`：移除 `cfg!(target_os = "macos")` 推断 H02 适用、平台名表示桥状态、路由认领推断观察器在线的逻辑；改为从 `projection.rs` 只读核对窗口/boot/作用域/代次/双构建组合（无同目标 H02 证据时标 `unexecuted`）。
  - `src-tauri/src/services/opencode_native/projection.rs:5480, 6892`：核对与 F1 共用同一套 `evaluate_operation_contract` 规则。
  - `src-tauri/tests/opencode_native_remote.rs::per_op_mac_projection_unregistered_preserves_reads_and_blocks_writes`：补齐任务书要求的全部断言、所有远程写项、拒绝码及已登记普通托管/显式形态覆盖。
  - 顺带评估 F6 留下的 `#[cfg(not(windows))] record_verified_revocation` no-op 是否在 F7 接入 macOS 撤销键（或明示记录在结果报告中）。
- **硬约束**：**严禁登记 Mac v2.5.1**（`attribution_evidence.rs` 仅保留 v2.2.5）；不改 `bridge_install.rs` 目录注册与 `index.js` 布局；Unix 桥仅作旁证；不运行 `bridge_unix.rs::live_tests` 或全量 `--ignored`。

### F8 — 清理首轮失败，补齐端到端对照（A00、A05、A12–A16）
- **必须处理项**：
  1. **编译错误**：`src-tauri/tests/opencode_native_windows_window_only_create.rs:1228`（私有字段 `operation_decisions`）——提供受限测试构造入口/工厂，不随意公开生产内部字段。
  2. **附件 4 项**：`src-tauri/tests/opencode_native_windows_first_send.rs` 中 `p2_attachment_only_send_delivers_uploaded_bytes`、`p2_attachment_same_name_distinct_bytes_and_text_are_delivered_once`、`p2_attachment_same_session_other_window_cannot_consume_object`、`p2_attachment_eleven_files_are_rejected_without_session_write`（第 11 个附件必须命中数量上限而非 `OC_GENERATION_MISMATCH`）。
  3. **F5 遗留 1 项**：排查并修复 `rework_f5_sequential_relay_waits_for_busy_confirmed_and_natural_end` 在 B 段的 `OC_GENERATION_MISMATCH`（`native source changed during projection` / `native TCP acceptor did not match the verified generation`）。
  4. **移动端全量**：首轮报告列出的 23 个失败文件（82 个失败用例；`F2`/`F3` 已先修通其中核心 5 个文件，其余旧 mock 需按真实 `operationDecisions` + 修订迁移，并单独验证此前超时的 `SessionDetail.test.tsx`/`SubagentDetail.test.tsx`）。
  5. **Rust 库既有失败**：逐项归因 `opencode_outbox`（首轮 1 项 POSIX `/a` 路径）与 `opencode_native`（首轮 25 项），禁止删测、批量 ignore 或削弱生产约束。

### F9 — 独立复验、无注入产物与最终汇总报告（A14、A18）
- 先由 `reviewer_senior` 复审 `d93a8eef..HEAD`（及 `0da7bd9a..HEAD`）全量变更。
- 在同一冻结最终代码提交上**严格串行**执行任务书 F9 全部 Windows 命令（绝不并发运行 Rust 与全量 Vitest），并执行 `pnpm tauri build --no-bundle`，对 `src-tauri/target/release/tuvis.exe` 重新核实存在性与 SHA-256。
- **汇总最终报告**：新建 `docs/engineering/acceptance/2026-12-20-opencode-windows-macos-rework-results.md`，合并本文档的 F0–F6 结果与后续 F7–F9 结果，按任务书 F9 表头覆盖 F0–F9、A00–A18、首轮失败逐项对照表、最终提交范围、无注入候选路径与实时 SHA-256、满足 F0 规范的安全隔离手测说明（**严禁写 Release `$env:TUVIS_HOME`**）、macOS 未执行命令清单与原会话重点复审位置。

---

## 4. 环境提示与常见坑（实测经验）

1. **Windows Rust 测试编译 OOM**：默认 `debuginfo=2` 下并行/增量构建偶尔触发 `rustc-LLVM ERROR: out of memory`。运行大型单测/集成测试前设置：
   ```powershell
   $env:CARGO_PROFILE_TEST_DEBUG = "0"
   $env:CARGO_INCREMENTAL = "0"
   ```
2. **后台构建目录锁**：F5 阶段曾观察到工作区内有外部 `cargo run --no-default-features --features hook-listener` 进程短暂占用 build 锁（请勿擅自强杀用户进程）。
3. **Git 提交身份**：仓内与全局未配置 `user.name`/`user.email`，本地提交时按命令级传入：
   ```powershell
   git -c user.name="Tuvis Automation" -c user.email="automation@local.invalid" commit -m "..."
   ```
4. **Release 隔离红线**：`src-tauri/src/database/connection.rs:7-47` 中 `TUVIS_HOME` 仅在 `cfg!(debug_assertions)` 生效；Release 忽略 `TUVIS_HOME` 直接读真实 `dirs::home_dir()`。手测说明不得引导用户用 `$env:TUVIS_HOME` 启动 Release `tuvis.exe`。
5. **非阻塞 Minor 备忘（供 F9 终审参考）**：
   - F1：`operation.rs` 中 `response_delivery_words_safe_resolved` 对无 enum/const 的非空字符串支返回 `true`；部分非 delivery 校验仍用单跳 `contract::resolve`。
   - F6：`windows_projection.rs:3509-3517` 可改用 `binding.source.client` 复读 OpenAPI；`rework_f6_end_to_end_settle_persists_revocation_and_rejects_after_restart` 拒写断言可进一步锁定 `OC_CONTRACT_ID_UNSUPPORTED`；`settle`/`settle_prioritized` 存在少量 `dead_code` 既有告警（约 7 条）。
   - Mac 端：`opencode_native_remote`、`opencode_pin_readonly`、`opencode_attachment_binding_regression`、`bridge::unix::tests::`、`per_op_mac_*` 在本 Windows 主机均**未执行（受阻：无 macOS 机器）**。
