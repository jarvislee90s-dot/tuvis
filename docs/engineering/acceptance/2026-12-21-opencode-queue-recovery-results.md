# OpenCode 第二轮返工（G0–G7）— 连续发送、回合结束和待发恢复验收报告

2026-12-22 · **可复审，Windows 无注入 Release 候选已构建并实时核验 SHA-256（核心路径 G0–G5 及 `opencode_native_windows` 全绿；G7 独立验收存在 4 处格式/旧断言/夹具红项、部分旧 `first_send` 历史项未改、Mac 实机与现场 2.6.6 / H11–H14 待补）**

> 本文档对应执行入口 [2026-12-21-opencode-queue-recovery-rework.md](../plans/2026-12-21-opencode-queue-recovery-rework.md)。
> 全程遵守边界：**未**修改 `docs/MASTER-PLAN.md`、**未**触碰任何既有未提交用户文件、**未**读取或修改用户日常会话/配置/凭据/账本/待发队列、**未**启动或替换运行中的 `tuvis.exe`、**未**调用真实模型或执行真实审批、**未**运行 `bridge_unix.rs::live_tests` 或全量 `--ignored`、**未**推送或打 tag、**未**登记新的 Mac 构建。

---

## 1. 基线、候选与完整提交范围

| 项目 | 值 |
| --- | --- |
| 工作区 | `E:\LLMproject\Github\tuvis-worktree2` |
| 分支 | `main`（仅本地提交，未推送、未发布） |
| 上轮代码候选 | `8c89b2ee6b14d6c31812c0b37159e86eb7c440a1` |
| 上轮报告 / 本轮开工 HEAD | `1ae0a4b7` |
| **本轮冻结代码候选（`CANDIDATE_R3`）** | `eb62da2df1ca53a3e662184aaa17fde7908447d9` |
| 本轮结果报告提交 | 单独提交于 `eb62da2d` 之后，不改动源码或构建产物 |
| 独立复审结论 | G1–G2 `reviewer` **`APPROVED`**（0 Critical / 1 Important / 2 Minor，已于 G4 合入）；G3 `reviewer` **`APPROVED`**（0 Critical / 0 Important / 3 Minor）；G1–G5 `reviewer_senior` **`APPROVED`**（0 Critical / 1 既有 Mac `not(windows)` Important 跟踪项 / 2 Minor，其中 `type_complexity` 已于 G6 修复） |

### 本轮提交清单（`1ae0a4b7..eb62da2d`，共 8 个局部提交）

1. `99931713` — G0：`test(opencode): G0 add queue_r2_ S1-S4 reproduction tests`
2. `249422d6` — G1：`fix(opencode): G1 scope has_prior_row and distinguish fresh send from local backlog`
3. `2b9c392e` — G2：`fix(opencode): G2 recognize turn end without parentID and bind started turn cleanly`
4. `e736d7ac` — G3：`fix(opencode): G3 split idle immediate send from busy steer and verify three revisions`
5. `e31bda69` — G4/G5：`fix(opencode): G4 align first unrouted window cap revision, harden turn evidence, and add G5 set_agent diagnostics`
6. `b1ebd291` — G5/G4：`fix(opencode): G5 distinguish queue waiting reasons and verify rebind not_sent unlock`
7. `5d095ee8` — G6a：`fix(opencode): G6 fix clippy type_complexity and add Q/permission card tests`
8. `eb62da2d` — G6b：`test(opencode): G6 migrate and attribute legacy windows test assertions`

### 原样保留未触碰的用户文件

- **已修改（未暂存、未覆盖）**：`.agents/skills/cli-native-capability-probe/{SKILL.md,assets/report-template.md,evals/evals.json,references/instance-binding.md,references/operation-contracts.md}`、`docs/engineering/specs/2026-12-19-opencode-windows-per-op-admission-design.md`
- **未跟踪（未暂存、未清理）**：`.agents/skills/cli-native-capability-probe/{assets/dispatch-template.md,references/cross-platform.md}`、`docs/engineering/acceptance/2026-12-20-opencode-windows-macos-manual.md`、`docs/engineering/plans/2026-12-20-opencode-macos-compatibility-probe{,-r2}.md`、`docs/engineering/plans/2026-12-20-opencode-windows-macos-per-op-admission.md`、`docs/engineering/plans/2026-12-20-opencode-windows-macos-rework.md`、`docs/engineering/plans/2026-12-20-opencode-windows-per-op-admission.md`、`docs/engineering/plans/2026-12-21-opencode-queue-recovery-rework.md`、`docs/engineering/specs/2026-12-20-opencode-windows-macos-per-op-admission-design.md`

---

## 2. S1–S4 与 G0–G7 总表

| 场景／任务 | 平台、构建、形态 | 基线复现及首个失败点 | 根因、修复位置和提交 | 测试名、命令、收集及失败数 | 目标写／旁观写／重投 | 回读结果及状态 |
| --- | --- | --- | --- | --- | --- | --- |
| **G0（S1–S4 复现）** | Windows 隔离合成托管服务 + 同会话账本 | `queue_r2_` 基线 1/5 通过、4 失败先红：S1 首条 `confirmed` 后再发阻塞为 `queued / OC_ACTION_CONFLICT`；S2 夹具残留 `pending_owner` 致 `409 OC_ACTION_STATE`；S3 忙时恢复补无 `parentID` 终态后仍 `prompt_posts=0`；S4 切 B 回 A 再发阻塞为 `queued / OC_ACTION_CONFLICT` | 新增不含 `parentID`/`parent_id`/`replyTo`/`turnID`/`turn_id` 的终态夹具与双窗切换用例（`src-tauri/tests/opencode_native_windows_first_send.rs`，`99931713`） | `queue_r2_`（G0 基线）：5 收集 / 1 通过 / 4 失败 | S1: 1/0/0；S3: 0/0/0；S4: 1/0/0 | **复现成功**；首次切模式 `precheck_failed` 与单路径 `OC_GENERATION_MISMATCH` 在 G0 未复现（见 G5 与第 4 节冷恢复排查） |
| **G1（全新发送 vs 自动接力）** | Windows 隔离产品路径 + `opencode_outbox` | 历史 `confirmed` 行且未按 `scope` 隔离的 `has_prior_row` 永久阻塞后续主动发送 | 入队与 claim 两处 `has_prior_row` 改为按 `scope` 隔离，仅将 `queued`/`dispatching`/`unconfirmed`/`acknowledged` 视为须保序屏障；claim 补充其他设备在途屏障（`N/actions.rs`，`249422d6`） | G7：`queue_r2_` **7/7**、`opencode_outbox` **63/63** | 连续发送各 1/0/0；停止后新发各 1/0/0 | **通过** |
| **G2（真实回合结束识别）** | Windows 隔离产品路径 + `opencode_outbox` | 无 `parentID` 时无法识别回合结束；`bind_started_turn_for_row_conn` 未替换前序回合占位态；`record_previous_turn_terminal_for_queued_row_conn` 未接通 | `turn_evidence_for_record` 显式关联优先、完整序列无 `parentID` 回退至下一 `user` 边界且中断/失败/缺页 fail-closed；接通 `record_previous_turn_terminal_for_queued_row_conn`；G4 加固 `bind_started_turn_for_row_conn` 与 `min_idle_created` 缺时间戳 fail-closed（`N/actions.rs`、`D/opencode_outbox.rs`，`2b9c392e`、`e31bda69`） | G7：`queue_r2_` **7/7**、`rework_` **10/10**、`turn_evidence_g2_tests` **2/2** | 忙时恢复：仅变空闲 0、缺页 0、原回合完整终态后甲→乙→丙各 1/0/0；中断/失败 0 | **通过（合成夹具）**；真实 OpenCode 2.6.6 返回结构待获准环境复验 |
| **G3（空闲直发 vs 忙时插队）** | Windows 后端 + 移动端前端 | `OpenCodeNativeQueue.tsx` 强制要求 `frozenObjRev` 致空闲点击静默 `return`；后端把控制动作的当前忙碌回合修订拿去比对队列行空 `frozen.object_revision` | 新增 `OutboxPrioritizeState { Idle, Busy }`；空闲直发走 `DeliveryKind::Queue`（不带 steer/interrupt、变忙拒写），忙时插队确认后走 `DeliveryKind::Steer`；三修订独立校验并在事务内重算比对 `outbox_row_revision`；`expected_state` 纳入 `payload_sha256`（`N/types.rs`、`R/opencode_native.rs`、`D/opencode_outbox.rs`、`N/actions.rs`、`M/OpenCodeNativeQueue.tsx`、`M/OpenCodeNativePanel.tsx`、`M/opencodeNativeApi.ts`、`src/i18n/locales/{zh,en}.json`，`e736d7ac`） | `prioritize` **3/3**；`OpenCodeNativeQueue.test.tsx` **51/51**；`OpenCodeNativePanel.test.tsx` **301/301**（含 G6） | 取消 0；空闲直发原行 1/无 steer/无中断；忙时插队原行 1；漂移拒绝 0 写 | **通过**；G7 中旧测试 `OpenCodeNativeUnresolvedIsolation.test.tsx` 因新置灰行为仍断言 `toBeNull()` 报 1 项失败（见第 3 节） |
| **G4（切窗、首条冻结修订与重绑锁）** | Windows 隔离产品路径 + 前端 + macOS 静态复核 | 全新未建路由窗口首条入队冻结 `route_version=None` 修订，与后续 `route_version=1` 视图漂移；需核实重绑 `not_sent / precheck_failed` 不留幽灵锁 | `WindowsVerifiedRouteSeed` 补同口径 `capability_revision_for_route`，仅 `route_created == true` 且修订未上报或等于 `None` 预期时升级冻结（`N/windows_projection.rs`、`N/actions.rs`，`e31bda69`）；补 `rebind_outbox` `not_sent / precheck_failed` 释放控制锁前端用例（`b1ebd291`） | `queue_r2_g4_first_unrouted_window_enqueue_then_idle_send` **1/1**；`queue_r2_s4_switch_session_and_rebind_not_sent` **1/1**；Vitest G4/S4 用例通过 | A 切 B 回 A 发新消息：A 1 / B 0 / 重投 0 | **Windows 通过**；**Mac 静态复核发现 `remote/opencode_native.rs:3832-3851` 在 `bridge_status().await` 后未重验原窗/服务/代次**（无 Mac 机器，单列跟踪） |
| **G5（首次切模式失败与诊断提示）** | Windows 隔离产品路径 + 移动端文案 | 现场首次切 Plan/Build `precheck_failed` 数秒后同模式成功 | 在 `SetAgent` 预检全部失败分支补脱敏 `log::warn!`（仅 `action_id`/`stage`/`code`/计数）；区分 `OC_ACTION_CONFLICT`、`waitingTurnEnd`、`OC_GENERATION_MISMATCH`、`OC_ROUTE_WINDOW_MISMATCH`、`paused` 等状态文案，中英文同步（`N/actions.rs`、`M/OpenCodeNativeQueue.tsx`、`src/i18n/locales/{zh,en}.json`，`e31bda69`、`b1ebd291`） | `queue_r2_g5_set_agent_precheck_matrix_no_queue_no_lock` **1/1**；`pnpm check:i18n` 通过（4648 键） | 预检失败零队列项、不锁住后续普通发送 | **首次同空闲态 `precheck_failed` 未复现**（已排除持续空闲合法 primary、忙态与非法智能体）；已保留脱敏阶段诊断待现场定位 |
| **G6（旧失败归因与 Q/Permission 卡）** | Windows + 移动端前端 | `actions.rs:11828` `clippy::type_complexity`；上轮 `opencode_native_windows` 2 项与 `first_send` 29 项（本轮基线 32 项） | 提取 `OutboxRowMeta` 清零 clippy；补真实形状 Questions 问答卡 + 独立 Permission 审批卡用例（`5d095ee8`）；更新 `opencode_native_windows` 2 项旧预期与 5 项 D23 `winclose_task_7a_*`（`eb62da2d`） | G7：`opencode_native_windows` **20/20**；移动端 6 核心文件 **401/401**；`clippy -- -D warnings` **0** | D23 旧通道零写；问答提交 `answer` 非 `decide`；权限提交 `decide` | **部分通过**（其余旧 `first_send` 失败见第 4 节逐项归因） |
| **G7（独立串行验收与 Release 构建）** | Windows x86_64 · Release 无注入 | 见第 3 节 4 处红项 | 冻结候选 `eb62da2d` 严格串行运行 19 项命令 | 详见第 3 节 | 未启动/替换运行中 `tuvis.exe` | **Release 候选已产出并核验 SHA-256**；存在 4 处格式/旧断言/夹具红项 |

---

## 3. G7 冻结候选（`eb62da2d`）独立串行验证记录

环境变量：`$env:CARGO_INCREMENTAL="0"; $env:CARGO_PROFILE_TEST_DEBUG="0"`。

| # | 命令 | 退出码 | 耗时 | 收集 / 通过 / 失败 / 忽略 | 摘要 / 首个错误 |
| --- | --- | --- | --- | --- | --- |
| 1 | `git status --short --branch` | 0 | - | - | `## main...origin/main [ahead 47]`；仅既有 `.agents/`、`docs/engineering/` 文件 |
| 2 | `git rev-parse HEAD` | 0 | - | - | `eb62da2df1ca53a3e662184aaa17fde7908447d9` |
| 3 | `git diff --check` | 0 | - | - | 干净 |
| 4 | `pnpm check` | **1** | 20.16s | - | `check:capabilities` 通过；失败于 `prettier --check`：`src/mobile/OpenCodeNativeQueue.tsx`、`tests/mobile/OpenCodeNativeQueue.test.tsx` |
| 5 | `pnpm build:mobile` | 0 | 20.21s | - | Vite 构建成功（`dist-mobile/`） |
| 6 | `pnpm exec vitest run tests/mobile` | **1** | 184.73s | 231 文件（230 pass / 1 fail）；4805 用例（4800 pass / **1 fail** / 4 todo） | 唯一失败：`tests/mobile/OpenCodeNativeUnresolvedIsolation.test.tsx > 同页未决动作隔离 > 发送结果未知时 prioritize 不渲染 UI 入口，但 API 能力隔离仍保留`（G3 改为渲染 disabled 按钮带未知原因 `title`，旧测试仍断言 `toBeNull()`）。原 Claude 书签用例 `SessionDetail.test.tsx:1702` 本次全量跑通过（单跑 138/139） |
| 7 | `cargo fmt --manifest-path src-tauri/Cargo.toml --all -- --check` | **1** | 12.04s | - | 格式差异：`src-tauri/src/services/opencode_native/actions.rs`、`src-tauri/tests/opencode_native_windows_first_send.rs` |
| 8 | `cargo check --manifest-path src-tauri/Cargo.toml --locked --lib` | 0 | 50.21s | - | 通过 |
| 9 | `cargo clippy --manifest-path src-tauri/Cargo.toml --locked --lib -- -D warnings` | 0 | 50.24s | - | **0 warnings / 0 errors** |
| 10a | `cargo test --locked --lib opencode_native -- --test-threads=1` | **101** | 200.33s | 编译中断 | Windows 并行编译 `rustc-LLVM ERROR: out of memory` |
| 10b | 同上（追加 `--jobs 1`） | 0 | 333.90s | **797 / 772 / 0 / 25** | 6992 filtered；1 既有 `dead_code` warning（`record_revisions_conn`） |
| 11 | `cargo test --locked --jobs 1 --lib opencode_outbox -- --test-threads=1` | 0 | 4.04s | **63 / 63 / 0 / 0** | 7726 filtered |
| 12 | `cargo test --locked --jobs 1 --features opencode-coordinator-tests --lib opencode_native -- --test-threads=1` | 0 | 482.52s | **797 / 772 / 0 / 25** | 6992 filtered |
| 13 | `cargo test --locked --jobs 1 --features opencode-coordinator-tests --test opencode_native_windows_first_send queue_r2_ -- --test-threads=1` | 0 | 205.10s | **7 / 7 / 0 / 0** | 170 filtered |
| 14 | `cargo test --locked --jobs 1 --features opencode-coordinator-tests --test opencode_native_windows_first_send rework_ -- --test-threads=1` | 0 | 57.55s | **10 / 10 / 0 / 0** | 167 filtered |
| 15 | `cargo test --locked --jobs 1 --features opencode-coordinator-tests --test opencode_native_windows_first_send p2_attachment_ -- --test-threads=1` | **101** | 52.22s | **12 / 10 / 2 / 0** | 165 filtered；2 项失败为 `p2_attachment_only_send_delivers_uploaded_bytes` 与 `p2_attachment_same_name_distinct_bytes_and_text_are_delivered_once`（夹具发前未设 busy，返回 `confirmed` 而断言旧预期 `queued`）。`p2_attachment_eleven_files_are_rejected_without_session_write` 本次**通过** |
| 16a | `cargo test --locked --jobs 1 --features opencode-coordinator-tests --test opencode_native_windows_revoke -- --test-threads=1` | 0 | 37.99s | **16 / 16 / 0 / 0** | 全绿 |
| 16b | `cargo test --locked --jobs 1 --features opencode-coordinator-tests --test opencode_native_windows_phase3_fixup -- --test-threads=1` | 0 | 4.03s | **2 / 2 / 0 / 0** | 全绿 |
| 16c | `cargo test --locked --jobs 1 --features opencode-coordinator-tests --test opencode_native_windows_window_only_create -- --test-threads=1` | 0 | 7.56s | **31 / 31 / 0 / 0** | 全绿 |
| 16d | `cargo test --locked --jobs 1 --features opencode-coordinator-tests --test opencode_native_windows -- --test-threads=1` | 0 | 37.77s | **20 / 20 / 0 / 0** | **全绿**（原 2 项均已转绿） |
| 17 | `pnpm tauri build --no-bundle` | 0 | 5474.34s | - | 成功产出无注入 `tuvis.exe`（1 既有 `unused import: PublishOutcome` warning） |
| 18 | `Get-Item -LiteralPath src-tauri/target/release/tuvis.exe` | 0 | - | - | `Length`: `73832960`；`LastWriteTime`: `2026/12/22 2:30:28` |
| 19 | `Get-FileHash -LiteralPath src-tauri/target/release/tuvis.exe -Algorithm SHA256` | 0 | - | - | `C9E03B3EC4AA4B4D02F23FBAD7474710AB42CA59E0194EC288BAD8990BC09868` |

---

## 4. 上轮旧失败逐项归因清单（`opencode_native_windows` 2 项 + `first_send` G6 基线 32 项）

### A. `opencode_native_windows`（G6 修复后 G7 复跑 **20/20 通过**）

| 测试名 | 旧期望 | 实际首个错误 | 归属 | 处理与复跑 |
| --- | --- | --- | --- | --- |
| `windows_native_action_is_refused_before_dispatch_or_ledger_write` | 409 `OC_PLATFORM_UNVERIFIED` | 400 `OC_ACTION_INVALID`（`intent_of` 先于扫描与落库拒绝） | 旧预期 | 更新为 400 并保留零扫描、5 表零写断言；G7 **通过** |
| `live::live_same_sid_view_without_window_selector_refuses_instead_of_picking_one` | `service_b` 增量为 0 | 409 `OC_RUNTIME_UNVERIFIED` 已命中，`service_b` 仅收到 1 次异步展示预拉 `GET /api/info` | 旧预期／异步预拉 | 允许发现探针 `GET /api/info`，严禁业务读/写并保留 409；G7 **通过** |
| `live::windows_readonly_same_sid_four_content_kinds_stay_with_their_own_services`（G6 复跑偶发） | 读 A 期间 B 零请求 | `/sessions` 异步预拉竞态 | 偶发竞态 | G7 **通过**（未放宽） |

### B. `opencode_native_windows_first_send`（G6 基线 177 收集 / 145 通过 / 32 失败）

| 归类 | 数量 | 用例与关键根因（含专项排查证据） | 状态 |
| --- | --- | --- | --- |
| **D23 NativeOnly 旧 `winclose_task_7a_*`** | 5 | `b_triggers_head_a`、`missing_original_target`、`restart_frozen_head`、`opencode_without_id`、`named_same_sid`（期望旧注入成功或旧错码，现命中 `409 OC_LEGACY_DISABLED`） | **已迁移并复跑 5/5 通过**（`eb62da2d`） |
| **其余旧 `winclose_task_7a_*`** | 5 | `jump_uses_target_queue_row_tool_policy`、`no_id_settle_failure_reopen_never_resends`、`claude_send_bypasses_opencode_arbitration`（`delivered` vs `submitted`）、`claude_settle_failure_reopen_never_resends`、`retract_reserved_cancels_and_replay_is_unknown` | 未改，待后续批次按 D23 拆分/核对 |
| **冷恢复 `OC_GENERATION_MISMATCH`** | 5 | `windows_cold_worker_{concurrent_view_occupies_slot_before_dispatch_reuses_it, read_then_lost_slot_re_reads_with_winner_without_retagging, reuses_existing_source_slot_for_unpublished_target}`、`windows_outbox_worker_cold_cache_dispatches_frozen_target_once`、`windows_settlement_boundary_blocks_generation_switch_between_verify_and_write`。**专项追踪到 `windows_projection.rs:4630` 调用 `windows_subscription_current(&binding)` 返回 `false` 并折叠为 `source_changed()`**；`windows_subscription_state`（5134–5177 行）将 `Invalid` 与锁忙 `Busy`（`try_lock()` 失败）均折叠成 `false` | **关键线索已定位**（未盲改生产代码，建议下一批先区分 `Busy`/`Invalid` 与冷快照 `revision` 条件） |
| **Worker `queued / reasonCode=null`** | 2 | `windows_isolation_worker_started_after_product_resume_consumes_frozen_send_once`、`windows_outbox_worker_dispatches_paused_queue_once_through_product_route`。**精确根因：`SendService` 默认 `session_activity: None` 缺 `time` 字段 → `observe_session_turn` 返回 `Unknown` → `auto_dispatchable` 返回 `false` → `actions.rs:3717` 静默返回不写原因** | 夹具缺 F5 空闲回合证据（已定位，未改） |
| **非属主存在性测试（`windows_existing_action_replay_survives_closed_admission_without_new_claim`）** | 1 | `409 vs 400`。**精确根因：测试构造 `missing_body` 时只替换 `actionId` 未同步替换 `operation.clientMessageId`**，致 `intent_of` 先返回 400；另记录 `remote/opencode_native.rs:4325-4342` 中 `enforce_action_revisions` 与 `windows_action_owned_by_other` 的顺序边界（若非属主持有效修订头猜 ID 仍可能区分 400 vs 后续状态） | 已定位，建议下批修测试并评估非属主统一码 |
| **旧夹具缺修订头（`OC_BINDING_STALE`）** | 11 | 9 项 `winclose_task_5a_*` + `windows_preclaim_disconnect_rejects_without_native_write` + `windows_retract_delivered_item_reports_settled_without_cancel_claim` | 未改，待按真实修订头补齐 |
| **`p2_attachment_*` 夹具时序** | 3（G7 剩 2） | `p2_attachment_only_send_delivers_uploaded_bytes`、`p2_attachment_same_name_distinct_bytes_and_text_are_delivered_once`（发前未设 busy，G1 放行返回 `confirmed` 而旧断言期望 `queued`）；`p2_attachment_eleven_files_are_rejected_without_session_write` 在 G6 基线偶发 409，**G7 定向 12/12 中已通过** | G7 为 10/12 通过（2 项旧预期未改） |

---

## 5. 无注入新 Release 候选产物与安全隔离说明

- **对应冻结代码提交**：`eb62da2df1ca53a3e662184aaa17fde7908447d9`（无测试/注入特性）
- **产物路径**：`E:\LLMproject\Github\tuvis-worktree2\src-tauri\target\release\tuvis.exe`
- **字节数**：`73832960`
- **最后修改时间**：`2026/12/22 2:30:28`
- **SHA-256**：`C9E03B3EC4AA4B4D02F23FBAD7474710AB42CA59E0194EC288BAD8990BC09868`

> **Release 隔离红线**：`src-tauri/src/database/connection.rs` 仅在 `cfg!(debug_assertions)` 读取 `TUVIS_HOME`。**Release 生产构建 `tuvis.exe` 完全忽略 `TUVIS_HOME`**，一律读写当前账户真实 `%USERPROFILE%\.tuvis`。
>
> **真正有效的隔离方式**：在**独立 Windows 测试系统账号**或**虚拟机**中复制并运行该 `tuvis.exe`（先用 `Get-FileHash -Algorithm SHA256` 校验哈希），配合新建测试项目与独立 OpenCode 窗口验收；不得在日常账号直接启动 Release 冒充隔离。

---

## 6. Mac 证据缺口（受阻：无 macOS 机器）

本机为 Windows，以下项目**未执行**且未登记任何新 Mac 构建：
- 同候选 `eb62da2d` 的 macOS 编译、T9 套件（`opencode_native_remote`、`opencode_pin_readonly`、`opencode_attachment_binding_regression`）与 `bridge::unix::tests::`。
- 静态复核发现的既有 Important 跟踪项：`src-tauri/src/remote/opencode_native.rs:3832-3851` 在 `view_and_claim_bound(...).await` 之后异步执行 `bridge_status().await`，随后调用 `apply_mac_admission_and_evidence` / `compute_mac_capability_revision` 未重验原窗/服务/作用域/视图代次一致性，建议 Mac 专项跟进。

---

## 7. 交付后待用户手测项（H11–H14，当前未要求立即补测）

| 编号 | 用户操作 | 预期 |
| --- | --- | --- |
| H11 | 新测试会话连续问三轮，每轮等回复完成，中间切一次可用模式 | 每轮都能送达，切模式结果准确，不遗留本地待发 |
| H12 | 停止一个无害回合，等明确结束，再主动连续发两次，每次等待正常结束 | 两条新消息分别送达一次，旧消息不重发 |
| H13 | 在 A 正常完成后转到 B，再回 A 发送 | A 收到一次，B 不收，不要求重新绑定 |
| H14 | 忙时暂停本地派发并暂存消息，恢复后等原回合自然结束。另有可处理的空闲待发项时单独检查立即发送 | 恢复后正确接力。空闲立即发送可执行或有明确的不可用原因，不能无响应，不得重复交付 |

### 交回原设计会话重点复审项
1. G7 4 处格式/旧断言/夹具红项（`prettier` 2 文件、`cargo fmt` 2 文件、`OpenCodeNativeUnresolvedIsolation.test.tsx` 1 项、`p2_attachment_` 2 项旧预期）。
2. `windows_projection.rs:4630` 中 `windows_subscription_current` 将 `Busy`/`Invalid` 一并折叠为 `OC_GENERATION_MISMATCH` 的行为，是否与现场 S3 有关。
3. 现场 2.6.6 首次切模式 `precheck_failed` 尚未复现（已备脱敏阶段诊断日志）。
4. 非属主 `enforce_action_revisions` 与 `windows_action_owned_by_other` 顺序边界及 macOS 异步桥后代次重验缺口。


---

## 十、第三轮返工追加记录（R1–R9，冻结代码候选 `4ab3bbdf`）

- **冻结代码候选**：`4ab3bbdf797d906950eb09e5e9f2bac1260b97b6`（`fix(opencode): R1-R8 round-3 queue recovery rework and test fixes`，13 个文件，未触碰既有未提交用户资料，未推送、未打 tag）。
- **新增无注入 Release 产物**（`cargo build --release --locked`，无测试/mock feature）：
  - 路径：`E:\LLMproject\Github\tuvis-worktree2\src-tauri\target\release\tuvis.exe`
  - 大小：`62724608` bytes
  - 构建时间：`2026/12/22 09:53:32`
  - SHA-256：`17D7295DB35FF82860CDA3233D85D311EC90E30F6CF96979B4164BA1F002CB3E`
  - **隔离提示**：Release 构建忽略 `TUVIS_HOME`，正式手测必须在独立 Windows 测试账号或虚拟机中进行。

### R1–R8 修复摘要

| 编号 | 级别 | 修复位置 | 验证证据 |
| --- | --- | --- | --- |
| R1 | P0-1 | `src-tauri/src/database/dao/opencode_outbox.rs`（`previous_turn_state_in_transaction`）、`src-tauri/src/services/opencode_native/actions.rs`（入队 `Busy` 记录 `previous_turn_id`+`active`、`record_outbox_turn_evidence` 去互斥） | `opencode_outbox` **64/64**（含 `r1_prior_natural_end_row_never_overrides_current_rows_own_previous_turn`） |
| R2 | P0-2 | `src-tauri/src/services/opencode_native/actions.rs`（`assistant_links_match_expected`、统一 `evaluate_segment_terminal` 与 `turn_evidence_for_record`） | `turn_evidence_g2_tests` **3/3**（含 `r2_parent_id_respects_idle_failed_incomplete_pages_and_matching_previous_turn`） |
| R3 | P0-3 | `src-tauri/src/services/opencode_native/actions.rs`（`Plan::Send.planned_busy`、`latest_message_turn_id` 对齐 `projection::busy_turn_id`、`StopSession`/`PrioritizeOutbox` 实时 `object_revision` 核对及 POST 前 `stop_round_state` 复查） | 编译、clippy 通过；`per_op_object_revision_rejects_local_prioritize_when_row_or_turn_changes` 通过 |
| R4 | P0-4 | `src-tauri/src/services/opencode_native/actions.rs`（独立硬门禁 `has_unresolved_target_barrier` 阻断跨设备/同目标未决动作、`direct_native_queue` 要求 `live_state_known` 排除 `Unknown`/`None`） | `queue_r2_s1`、`per_op_*`、`rework_*` 通过 |
| R5 | P1-1 | `src-tauri/src/services/opencode_native/windows_projection.rs`（`windows_dispatch_snapshot` 区分 `Busy -> read_busy()` 与 `Invalid -> source_changed()`；`windows_queued_send_snapshot` 新增 `frozen_contract_sha256` 核对，并保留冷恢复 `windows_read_frozen_send` 语义） | 全部 **6 个**冷恢复用例（`windows_cold_worker_*` 与 `windows_outbox_worker_cold_cache_dispatches_frozen_target_once`）在 `task-551` 转绿 |
| R6 | P1-2 | `src-tauri/src/services/opencode_native/actions.rs`（新增 `prioritize_request_key`，区分 `\|idle`/`\|busy`；补齐 Windows 逐窗核对 `rebind_outbox` 与 `prioritize_outbox` 分支，更新通用核对与 line 4779 跨代回读不误报 `steered_interrupt`）；`opencode_native_windows_first_send.rs` 补强 `queue_r2_s4` 失效 token 重绑失败 6 项安全断言 | `queue_r2_s4` 在 `task-551` 通过 |
| R7 | P1-3 / P1-4 | `actions.rs`（后台 worker 写回真实等待原因 `paused`/`OC_ACTION_CONFLICT`/`OC_BINDING_STALE`/`waiting_previous_turn_end`/`previous_turn_unconfirmed`/`turn_end_unconfirmed`）；`OpenCodeNativeQueue.tsx`（置灰按钮可见原因 `<span>` + `aria-describedby`、`OC_READ_BUSY -> readBusy`）；`OpenCodeNativePanel.tsx`（Stop 与审批 `disabledDecisions` 临时受阻置灰不隐藏）；`zh.json`/`en.json` 同步（4650 键）；补强 `queue_r2_g5` 查询 `/m/api/v1/opencode/agents` 断言 `current == "agent-b"` | `pnpm check:i18n`（4650 键）、`pnpm lint`（0 errors）、`pnpm build:mobile`、`OpenCodeNativeQueue.test.tsx`（51/51）、`OpenCodeNativeUnresolvedIsolation.test.tsx`（20/20）、`OpenCodeNativePanel.test.tsx` 定向、及 `queue_r2_g5` 通过 |
| R8 | P1-5 | `src-tauri/src/remote/opencode_native.rs`（`bridge_status().await` 后代次重验 + 平台无关 helper `macos_view_consistent_after_await`）；`src-tauri/src/services/opencode_native/projection.rs`（`current_mac_view_binding`） | `r8_macos_view_consistent_after_await_detects_any_drift` **1/1** 通过；**维持无 Mac 真机证据、不登记新 Mac 构建** |

### 第三轮真实测试结果与仍保留的诚实声明

- **前端检查（`task-387` / `task-369`）**：`pnpm format`、`pnpm check:i18n`（4650 键）、`pnpm lint`（0 errors，21 warnings）、`pnpm build:mobile` 均 exit 0；`OpenCodeNativeQueue.test.tsx` 51/51、`OpenCodeNativeUnresolvedIsolation.test.tsx` 20/20、`OpenCodeNativePanel.test.tsx` 371/372（失败 1 项为旧 `not.toBeInTheDocument()` 已改为置灰可见断言并单独复测通过）。
- **Rust 静态与单测（`task-486` / `task-493`）**：`cargo fmt --all` 与 `cargo clippy --locked --lib -- -D warnings` 均 exit 0；`opencode_outbox` **64/64**、`turn_evidence_g2_tests` **3/3**、`r8_macos_view_consistent_after_await_detects_any_drift` **1/1**。
- **`opencode_native_windows_first_send`（`--features opencode-coordinator-tests`）**：
  - 全量基线运行 `task-500`（`SendService` 默认 `session_activity: None` 修改前）：111 passed / 66 failed（根因：R4 新增 `live_state_known` 拦截了未设活动时间的测试夹具）。
  - 夹具修复后定向运行 `task-551`（51 项：`queue_r2_`、`p2_attachment_`、`windows_outbox_worker_cold_cache`、`windows_cold_worker_`、`per_op_`、`rework_`）：**46/51 通过**（6 个冷恢复用例、全部 `per_op_*`、全部 `rework_*`、`queue_r2_s4` 均通过）。
  - 最后 4 项修复后复测：`task-575` 中 `queue_r2_s1` 通过；`task-594` 中 `p2_attachment_only_send_delivers_uploaded_bytes`、`p2_attachment_same_name_distinct_bytes_and_text_are_delivered_once`、`queue_r2_g5_set_agent_precheck_matrix_no_queue_no_lock` **3/3 通过**。
- **尚未重跑/未闭合项（如实声明）**：
  - 在最终提交 `4ab3bbdf` 上尚未重新执行 `opencode_native_windows_first_send` **全量 177 项**复跑（含其余未逐项迁移的旧 `winclose_task_5a_*` / 7a / 非属主用例）。
  - 现场首次 `SetAgent` 预检失败仍维持**未复现、原因未确定**，已保留脱敏诊断日志待实机复测采集。
  - macOS 真机证据仍为空白，不登记新 Mac 构建。
