# Antigravity P1 第六轮定向返工执行报告（J01–J10）

- **日期**：2026-12-18
- **分支 / 基线**：`docs/antigravity-integration-spec`（`HEAD` `ffa43fcbf79783d726272b50f4099b62bebc4646`）
- **依据任务书**：[2026-12-18-antigravity-p1-rework-round6.md](../../../docs/engineering/plans/2026-12-18-antigravity-p1-rework-round6.md)
- **执行顺序**：`J01 → J02 → J06 → J07 → J04 → J03 → J08 → J05 → J09 → J10`

> [!IMPORTANT]
> 本报告仅陈述本轮实测观察与代码审查事实；macOS 正式 Skill 写入保持关闭，所有实机人工验收项保持未勾选，最终收官需交回原设计会话独立复审后决定。

---

## 一、J01–J10 逐项销账（含修前失败证据、生产入口与修后结果）

### J01 · 阻断 · 单实例准入后才允许恢复

- **生产入口**：
  - [lib.rs](../../../src-tauri/src/lib.rs#L157-L170)（`tauri_plugin_single_instance::init` 之后进入 `.setup()`）
  - [lib.rs](../../../src-tauri/src/lib.rs#L653-L700)（`run_startup_repo_recovery` 与 `run_startup_background_maintenance`）
  - [antigravity.rs](../../../src-tauri/src/database/dao/antigravity.rs#L790-L830)（`advance_skill_repo_op_phase_conn`、`mark_skill_repo_op_committed_conn`）
- **修前失败证据**：`cargo test --manifest-path src-tauri/Cargo.toml --lib agy_r6_j01_` → `0 passed; 3 failed`（次实例在单实例准入前即可触达恢复逻辑；阶段推进使用非条件 `upsert`）。
- **核心修复**：
  1. 将 `run_startup_repo_recovery(&database::connection::DB)` 及后台维护线程派发移入 `.setup()`（单实例准入之后），并在恢复失败时门控跳过后续扫描/回填/自动导入/补链。
  2. 新增 `advance_skill_repo_op_phase_conn` 与条件化 `mark_skill_repo_op_committed_conn`（`WHERE op_id=?1 AND phase=?2 AND committed=0`，校验 `affected == 1`）。
- **修后结果**：`agy_r6_j01_` `3 passed; 0 failed`（`agy_r5_i01_` `5 passed`，`agy_r5_i02_` `5 passed`）。
- **副作用与重启证据**：次实例退出零磁盘/DB 副作用；阶段 CAS 失败不写库。

### J02 · 阻断 · StoreIndex 写入中断不能破坏整份索引

- **生产入口**：[store.rs](../../../src-tauri/src/services/manifest/store.rs#L57-L215)（`mutate_store_index_at`、`atomic_replace_store_file`）
- **修前失败证据**：`agy_r6_j02_` → `5 passed; 1 failed`（固定 `.index.json.tmp` 覆盖与缺失 `create_new`/权限保留/替换前基线比对）。
- **核心修复**：统一 `add_entry_at` / `remove_entry_at` / `rollback_entry_at` 至受 `store_lock()` 保护的 `mutate_store_index_at`；使用 `create_new(true)` 唯一临时文件 `.index.json.tmp.<pid>.<seq>.<nanos>`、`sync_all()`、权限继承、替换前字节比对（冲突报 `STORE_INDEX_CONFLICT` 且不删其他操作临时文件）、Windows `ReplaceFileW` 与 Unix `rename` + 父目录 `sync_all()`；通过 `StoreHookPoint` 注入断点。
- **修后结果**：`agy_r6_j02_` `7 passed; 0 failed`；Windows GNU 交叉编译通过。

### J06 · 重要 · 回滚只撤销自己的变更，缺失不能销账

- **生产入口**：
  - [store.rs](../../../src-tauri/src/services/manifest/store.rs#L304-L360)（`rollback_entry_verified_at`）
  - [repo_tx.rs](../../../src-tauri/src/services/skill/repo_tx.rs#L371-L606)（`recover_repo_ops`）
  - [antigravity.rs](../../../src-tauri/src/database/dao/antigravity.rs#L756-L803)（`store_new_entry_json` 字段与冲突重置）
- **修前失败证据**：`agy_r6_j06_` → `1 passed; 4 failed`（回滚未绑定 `store_new_entry_json`、双缺失误销账、已提交残余类型未校验）。
- **核心修复**：持久化 `store_new_entry_json`；`rollback_entry_verified_at` 仅在「当前 == 旧态（NoOp）」或「当前 == 预期新态（恢复旧条目并保留其他条目）」时操作，外部改写报 `STORE_INDEX_CONFLICT`；`path_exists_strict` 仅将 `NotFound` 视为缺失，双缺失拒绝销账；已提交分支校验目录/文件类型、身份与摘要后再清理。
- **修后结果**：`agy_r6_j06_` `5 passed; 0 failed`（`agy_r5_i03_` `10 passed`）。

### J07 · 重要 · 按资源种类绑定实体，修复其他工具回归

- **生产入口**：
  - [manifest.rs](../../../src-tauri/src/commands/manifest.rs#L275-L420)（`resolve_uninstall_target`、`ResolvedUninstallTarget`）
  - [package.rs](../../../src-tauri/src/services/resource/antigravity/package.rs#L95-L233)（`digest_directory_tree`、`digest_single_file`）
- **修前失败证据**：`agy_r6_j07_` → `1 passed; 4 failed`（Plugin 无 `SKILL.md` 报错、`mcp/<name>` 目录与 `.json` 未歧义区分、已撤销 `antigravity` `enabled=0` 误调通用清理报错 `ANTIGRAVITY_DEDICATED_IPC`、符号链接随从）。
- **核心修复**：`resolve_uninstall_target` 为 `mcp` 纳入目录候选并拒绝符号链接；按 `kind == "skill"` 路由目录摘要校验（Plugin/MCP 目录使用 `digest_directory_tree` 不强求 `SKILL.md`，Skill 仍强制要求 `SKILL.md`）；仅清理 `a.enabled == true` 的工具分配（优先 `sub_agent_id IS NULL`）。
- **修后结果**：`agy_r6_j07_` `5 passed; 0 failed`（`agy_r5_i04_`、`agy_r5_i05_` 全部通过）。

### J04 · 阻断 · 卸载先写日志，重启可重复恢复

- **生产入口**：
  - [manifest.rs](../../../src-tauri/src/commands/manifest.rs#L560-L710)（`uninstall_prepared -> rename -> verify -> uninstall_moved`）
  - [repo_tx.rs](../../../src-tauri/src/services/skill/repo_tx.rs#L198-L480)（`snapshot_verified_path`、`matches_verified_path_auto`、`remove_verified_path_auto`、`recover_repo_ops`）
  - [deploy.rs](../../../src-tauri/src/services/resource/antigravity/deploy.rs#L261-L268)（`path_fs_identity`）
- **修前失败证据**：`agy_r6_j04_` → `1 passed; 2 failed`（`rename` 先于写日志；`recover_repo_ops` 未覆盖 `uninstall_prepared` 阶段）。
- **核心修复**：普通文件与目录均先拍摄 SHA-256 摘要 + `path_fs_identity`；先持久化 `uninstall_prepared` 再无覆盖重命名并验证后推进 `uninstall_moved`；恢复阶段对 `uninstall_prepared` / `uninstall_moved` 按真实磁盘现场判定（双在/双缺失/身份冲突/读取失败均保留现场并报错），已提交仅清理自有备份且不触碰原位新占位。
- **修后结果**：`agy_r6_j04_` `3 passed; 0 failed`。

### J03 · 阻断 · 生产卸载与测试共用一条可补偿流程

- **生产入口**：
  - [manifest.rs](../../../src-tauri/src/commands/manifest.rs#L440-L895)（`uninstall_resource` → `uninstall_resource_prod` → `uninstall_resource_core`）
  - [repo_tx.rs](../../../src-tauri/src/services/skill/repo_tx.rs#L896-L1395)（`UninstallToolRecoveryPlan`、`prepare_tool_undo_entry`、`execute_tool_cleanup_step`、`compensate_tool_recovery_plan`）
  - [mod.rs](../../../src-tauri/src/linker/mod.rs#L132-L180)、[layer2.rs](../../../src-tauri/src/linker/layer2.rs#L45-L60)、[layer3.rs](../../../src-tauri/src/linker/layer3.rs#L76-L130)、[mod.rs (skill)](../../../src-tauri/src/services/skill/mod.rs#L215-L222)、[mod.rs (mcp)](../../../src-tauri/src/services/mcp/mod.rs#L43-L78)、[mod.rs (plugin)](../../../src-tauri/src/services/plugin/mod.rs#L92-L263)、[extension.rs](../../../src-tauri/src/database/dao/extension.rs#L290-L315)、[tool_resident.rs](../../../src-tauri/src/database/dao/tool_resident.rs#L11-L40)
- **修前失败证据**：`agy_r6_j03_` → `0 passed; 3 failed`（`std::ptr::eq(db, &*DB)` 分叉走空回调放行只读错误、无工具补偿与重启恢复、`let _ = remove_link` 吞错）。
- **核心修复**：彻底移除 `std::ptr::eq(db, &*DB)` 分叉与生产空回调；统一单次锁获取与 `home` 注入；预检记录各工具链接指向（Layer 2 / Layer 3 / 工具目录）、受限 `0o600` 本地配置备份（不存正文入库）、`assignments` 与 `tool_residents` 状态并持久化到 `skill_repo_operations.tool_recovery_json`；任意步骤失败或崩溃重启后先还原原件再逆序补偿各工具，外部配置已改时保留现场与重试依据；`remove_link` 与 `cleanup_layer3_on_tool_disable` 仅对 `NotFound` 幂等、真实 IO 错误向上传播。
- **修后结果**：`agy_r6_j03_` `3 passed; 0 failed`（含复跑 `agy_r6_j04_` 3/3、`agy_r6_j06_` 5/5、`agy_r6_j07_` 5/5、`agy_r5_i04_`、`agy_r5_i05_` 7/7）。

### J08 · 重要 · 人工恢复记录可靠落库及旧数据迁移

- **生产入口**：
  - [antigravity.rs (dao)](../../../src-tauri/src/database/dao/antigravity.rs#L596-L708)（`McpManualRecoveryRecord`、`parse_manual_recovery_errors`）
  - [antigravity.rs (commands)](../../../src-tauri/src/commands/antigravity.rs#L141-L171,L339-L390)（`migrate_legacy_antigravity_mcp_recoveries`、`change_antigravity_mcp_with`）
  - [preset.rs](../../../src-tauri/src/services/resource/antigravity/preset.rs#L3045-L3075,L3840-L3870)
  - [antigravityRecovery.ts](../../../src/lib/antigravityRecovery.ts#L75-L124)
- **修前失败证据**：Rust `agy_r6_j08_` `0 passed; 3 failed`（分号路径截断、触发器阻断恢复表写入仍完成交换、旧 JSON 缺 `recoveryKey` 反序列化报错）；前端 `agy_r6_j08_` `1 failed`（空列表清除了待迁移 `sessionStorage`）。
- **核心修复**：`parse_manual_recovery_errors` 按下一前缀分片保留路径中的 `;`；`McpManualRecoveryRecord` 为 `recovery_key`/`created_at`/`revision_tag` 增加 `#[serde(default)]` 并由迁移事务补全；`change_antigravity_mcp_with` 交换前先写 `pending_write_intent`，写不成则零交换，无冲突成功后精准删除该意图，冲突持久化失败保留待核对锁并置错前置码；前端迁移按去重集数量核对且保留 `legacy` 直至后端确认保存。
- **修后结果**：Rust `agy_r6_j08_` `3 passed; 0 failed`；前端 `agy_r6_j08_` `1 passed; 0 failed`。

### J05 · 阻断 · 自动恢复也必须遵守 MCP 人工恢复锁

- **生产入口**：[preset.rs](../../../src-tauri/src/services/resource/antigravity/preset.rs#L2095-L2140)（`recover_unfinished_preset_engine`）
- **修前失败证据**：`agy_r6_j05_` → `0 passed; 2 failed`（启动/重扫与切预设恢复未检查人工恢复锁即回滚，锁表不可读时未 fail-closed）。
- **核心修复**：在 `recover_unfinished_preset_engine` 处理任何 `rollback_applied` 副作用前，根据 `AppliedKind::Mcp` 与 `run_start` 的 `mcp_base_created`/`mcp_base_backup` 判定 `touches_mcp`，命中同文件人工锁或读取锁表失败直接阻断并保留整批进度与备份；纯 Skill 无关批次不读取损坏的 MCP 文件。
- **修后结果**：`agy_r6_j05_` `2 passed; 0 failed`。

### J09 · 重要 · 两个确认入口绑定同一版本和同一批记录

- **生产入口**：
  - [antigravity.rs (commands)](../../../src-tauri/src/commands/antigravity.rs#L173-L271)（`confirm_antigravity_mcp_manual_recovery_with`）
  - [antigravityRecovery.ts](../../../src/lib/antigravityRecovery.ts#L125-L150)
  - [PresetList.tsx](../../../src/components/presets/PresetList.tsx#L140-L212)
  - [AntigravityResources.tsx](../../../src/components/resources/AntigravityResources.tsx#L529-L550)
- **修前失败证据**：Rust `agy_r6_j09_` `0 passed; 1 failed`（省略 `expectedRevision` 被放行）；前端 `agy_r6_j09_` `1 failed`（`PresetList.tsx` 未传 `expectedRevision`）。
- **核心修复**：后端强制校验非空 `expected_revision` 与带 `revision_tag`/`created_at` 版本标记的完整 `expected_keys`、检查正式文件存在性与版本一致、先查预设基底再在事务内逐键删除并校验受影响行数；`PresetList` 与 `AntigravityResources` 复用 `confirmAndClearAntigravityMcpRecoveries(revision)`，加入请求序号防晚到旧响应覆盖，确认失败后刷新当前 MCP 修订号，任一面板确认后 `recoveryEpoch` 递增使资源页未保存草稿标为过期。
- **修后结果**：Rust `agy_r6_j09_` `1 passed; 0 failed`；前端 `agy_r6_j09_` `1 passed; 0 failed`。

### J10 · 重要 · 预设撤销和恢复默认保留结构化告警

- **生产入口**：
  - [deploy.rs](../../../src-tauri/src/services/resource/antigravity/deploy.rs#L2260-L2557)（`undeploy_skill_*_detail`）
  - [preset.rs](../../../src-tauri/src/services/resource/antigravity/preset.rs#L2565-L2590,L2900-L2985,L4052-L4220,L4404-L4505)
  - [PresetList.tsx](../../../src/components/presets/PresetList.tsx#L220-L225,L311-L320) & [AntigravityResources.tsx](../../../src/components/resources/AntigravityResources.tsx#L484-L487)
- **修前失败证据**：Rust `agy_r6_j10_` `0 passed; 1 failed`（预设停用与恢复默认丢弃 `CleanupWarning` 详情）；前端 `agy_r6_j10_` `1 failed`（重复刷新产生重复告警）。
- **核心修复**：`undeploy_skill_impl` 完整返回 `(Option<String>, Option<CleanupWarning>)`；预设切换停用、恢复默认撤销与恢复重部署均收集并传递 `cleanup_warning_details`；整批回滚时将已撤回步骤降级为 `business_committed = false`；前端共享 `mergeCleanupWarnings` 去重且 `confirmApply` 在失败/回滚返回分支前保留告警展示。
- **修后结果**：Rust `agy_r6_j10_` `1 passed; 0 failed`；前端 `agy_r6_j10_` `2 passed; 0 failed`。

---

## 二、独立代码审查与复审结论

并行派发 3 组只读 `code-reviewer`（分别覆盖专项一/二/三及 H04/H06/I01），**0 Blocker**：
1. 专项一（J01/J02/J06 + H04/H06/I01）：发现 1 Major（`commands/manifest.rs` 阶段 3 同步回滚未走 `rollback_entry_verified_at`）及 4 Minor（含 `upsert_skill_repo_op_conn` 重置 `tool_recovery_json`）。
2. 专项二（J07/J04/J03）：发现 3 Major（阶段 3 回滚同上、预检 7/`tool_recovery_json` 失败未清理 `.uninst-cfg-bak-*`、阶段 4 已提交后清理失败直接报 `Err`）及 3 Minor（工具级分配排序优先、阶段 1 持久化失败不吞错、Skill 强校验 `SKILL.md` 属刻意约束保留）。
3. 专项三（J08/J05/J09/J10）：发现 2 Major（`PresetList.tsx` `confirmApply` 失败分支提前 `return` 丢弃 `cleanupWarningDetails`、两面板确认失败未刷新 MCP revision）及 3 Minor（`PresetList` 去重、`restore_deploy` 透传清理告警、前端迁移去重比对）。

上述全部 Major 及相关 Minor（含 `agy_r5_i06_` 适配 J09 版本化键契约与错误码双语对账）均已完成修复，**复审确认全部 5 组修复已闭环，无新增 Blocker 或 Major 问题**。

---

## 三、全量回归与检查结果（最终代码状态实跑）

| 检查命令 | 退出码 | 结果摘要 | 告警 / 说明 |
|---|---|---|---|
| `cargo test --manifest-path src-tauri/Cargo.toml --lib agy_r6_` | `0` | `33 passed; 0 failed; 0 ignored` | 18 编译告警（17 测试 `dead_code` + 1 macOS `__eh_frame`） |
| `cargo test --manifest-path src-tauri/Cargo.toml --lib agy_` | `0` | `283 passed; 0 failed; 0 ignored` | 同上（已包含 `agy_r5_i01_`~`i08_` 与 `agy_r6_j01_`~`j10_`） |
| `cargo test --manifest-path src-tauri/Cargo.toml --lib` | `0` | `8114 passed; 0 failed; 47 ignored` | 47 项 `#[ignore]` 均为既有外网/活体/平台项，无新增跳过 |
| `cargo check --manifest-path src-tauri/Cargo.toml` | `0` | 编译通过 | 无 warning、无 error |
| `cargo clippy --manifest-path src-tauri/Cargo.toml` | `0` | 检查通过 | 28 条既有风格/复杂度 clippy warning，无 error |
| `cargo check --manifest-path src-tauri/Cargo.toml --lib --target x86_64-pc-windows-gnu --features marker-helper` | `0` | Windows GNU 交叉编译通过 | 无 warning、无 error |
| `pnpm exec vitest run tests/antigravityMockContract.test.ts tests/antigravityPresetIntegration.test.tsx tests/antigravityResources.test.tsx tests/applyConfirmDialog.test.tsx tests/presetEditDialog.test.tsx tests/presetList.test.tsx` | `0` | `6 files, 64 passed; 0 failed` | `vitest.config.ts` `__dirname` 提示及 `agy_r6_j08_` 3 条 React `act(...)` 警告 |
| `pnpm test`（前一轮全量基线；最后一次仅针对 Antigravity 6 套件重跑） | `1` | `413 passed, 1 failed`（`6675 passed, 1 failed, 5 skipped, 4 todo`） | 唯一失败为既有无关文件 `tests/settings/tailscaleWizard.test.tsx:299`；最后修订仅涉及 `PresetList`/`AntigravityResources`/`antigravityRecovery` 且 6 套件 64/64 全过 |
| `pnpm check` | `0` | `check:capabilities`、`format:check`、`lint`、`check:i18n`、`check-error-codes`、`tsc && vite build` 全过 | 20 条既有 `react-hooks/exhaustive-deps` eslint warning，0 error |
| `pnpm check:i18n` | `0` | `4835` 键中英完全对齐 | — |
| `node scripts/check-error-codes.mjs` | `0` | `710 码 / errors 段 710 键` 对账通过 | — |
| `git diff --check` | `0` | 无空白或冲突标记 | — |

---

## 四、四类证据与未执行项边界

- **普通 Err**：各预检拒收（缺失版本/键、空摘要、外部占坑、锁表不可读、符号链接拒绝）均验证零写入且状态不变。
- **真正中断**：通过可关闭重开的临时 SQLite 文件 + `panic!/catch_unwind` / `StoreHookPoint` / `RepoTxHookPoint` 断点，覆盖 `uninstall_prepared` / `uninstall_moved` / 工具清理中段 / StoreIndex 写后 / DB 提交前 / 预设未完成 MCP 批次的跨重启恢复。
- **Windows 交叉编译**：`x86_64-pc-windows-gnu --features marker-helper` 编译通过（含 `ReplaceFileW`、Windows 身份校验与 `Antigravity` 受管复制路径）；Windows 实机运行未在本机执行。
- **实机人工验收**：[2026-12-16-antigravity-p1-manual-checklist.md](../../../docs/engineering/acceptance/2026-12-16-antigravity-p1-manual-checklist.md) 已同步修订（M17 补齐撤销后卸载与 Plugin 回归，M18 限定隔离夹具可用时观察，M19 区分 Windows 有条件项与 Mac 只读夹具展示，全部实机项保持 `☐` 未勾选）；[09-resources.md](../../../docs/product/manual/zh/09-resources.md) 与 [10-presets.md](../../../docs/product/manual/zh/10-presets.md) 中英文同步更新。

---

## 五、本轮关键改动文件范围

- **Rust 后端**：`src-tauri/src/lib.rs`、`src-tauri/src/commands/{antigravity.rs,manifest.rs}`、`src-tauri/src/database/{mod.rs,dao/{antigravity.rs,extension.rs,tool_resident.rs}}`、`src-tauri/src/linker/{mod.rs,layer2.rs,layer3.rs}`、`src-tauri/src/services/manifest/store.rs`、`src-tauri/src/services/mcp/{mod.rs,antigravity.rs}`、`src-tauri/src/services/plugin/mod.rs`、`src-tauri/src/services/skill/{mod.rs,repo_tx.rs}`、`src-tauri/src/services/resource/antigravity/{deploy.rs,package.rs,preset.rs}`
- **前端与国际化**：`src/lib/antigravityRecovery.ts`、`src/components/presets/PresetList.tsx`、`src/components/resources/AntigravityResources.tsx`、`src/i18n/locales/{zh.json,en.json}`、`tests/{antigravityResources.test.tsx,antigravityPresetIntegration.test.tsx}`
- **文档与手册**：`docs/engineering/acceptance/{2026-12-16-antigravity-p1-manual-checklist.md,2026-12-18-antigravity-p1-rework-round6.md}`、`docs/product/manual/{zh,en}/{09-resources.md,10-presets.md}`

---

## 六、剩余限制

1. macOS 正式 Skill 写入开关仍保持关闭（待用户裁决后方可实机验收 M14）。
2. `REPO_STARTUP_RECOVERY_ERROR` 仅记录日志尚未新增状态查询命令；Windows 下只读 `store/index.json` 替换失败的临时文件清理与实机行为需在 Windows 环境实测验证。
3. `tests/settings/tailscaleWizard.test.tsx:299` 存在 1 项与本任务无关的既有前端失败。
