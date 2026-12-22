# Antigravity P1 资源管理第二轮定向返工执行报告

- 日期：2026-12-17
- 分支：`docs/antigravity-integration-spec`（基于接手时工作树继续开发，未创建 commit / push / merge，未修改 `docs/MASTER-PLAN.md`）
- 平台：macOS arm64（隔离临时目录 / 内存 SQLite 自动化验证 + `x86_64-pc-windows-gnu` 交叉编译检查；真实宿主与 Windows 实机人工验收待用户执行）
- 配套人工验收手册：`docs/engineering/acceptance/2026-12-16-antigravity-p1-manual-checklist.md`（已同步修正恢复顺序）

---

## 1. F1–F7 逐项销账

| 编号 | 级别 | 问题摘要 | 状态 | 结论 |
| --- | --- | --- | --- | --- |
| F1 | 阻断 | 恢复与清理缺少完整目录身份核验 | 已修复 | 持久化 `old_identity`/`new_identity`/`target_identity`，移动、恢复与残余清理前后同时校验目录身份与摘要 |
| F2 | 重要 | 仓库源缺失时无法撤销受管副本 | 已修复 | `Action::Disable` 对齐列表回读 revision 规则，源缺失/不可读时允许安全撤销未外改且归属明确的受管目标 |
| F3 | 重要 | 混合预设失败可能遗留 MCP 原始配置备份 | 已修复 | `mcp-original` 备份路径与摘要在快照前持久化至 `run_start` 批次头，并在失败回滚与启动恢复中纳入白名单核实清理 |
| F4 | 重要 | 纯 Skill 预设恢复错误依赖 MCP 配置 | 已修复 | `analyze_restore`、`restore_state_revision` 与 `apply_plan_revision` 仅在存在 `base_mcp` / MCP 计划时读取 MCP 配置 |
| F5 | 重要 | 资源页 MCP 编辑可能阻断预设恢复 | 已修复 | 存在有效 `base_mcp` 时前后端同步锁定全局 MCP 编辑，明确提示先恢复默认；纯 Skill 预设不锁，恢复默认即解锁 |
| F6 | 重要 | MCP 并发补偿的第二次交换缺少核验 | 已修复 | `compensate_restore` 核验第二次换出内容与 `expected_old` 一致性，连续竞争立即停止盲目补偿并保留各版本 |
| F7 | 重要 | 预设确认未完整展示作用域变化 | 已修复 | 新增 `AntigravityScopeChange`（含新增/迁移/停用的当前范围、目标范围与受影响宿主）并在 `ApplyConfirmDialog` 渲染 |

---

## 2. 每项根因、实际修改与关键代码位置

### F1【阻断】恢复与清理缺少完整目录身份核验

- **根因**：`RecoveryPlan` 与 `UndeployPlan` 未持久化 `old_identity`/`new_identity`/`target_identity`，且 `cleanup_verified_residue` 与 `recover_migration_closing` / `recover_deploy_closing` / `recover_undeploy_plan` 仅核对内容摘要，无法识别同内容异 `fs_identity` 的外部替换目录；恢复未提交撤销时也未同步恢复 `antigravity_deployment_identities`。
- **实际修改**：
  - `RecoveryPlan` 新增 `old_identity`、`new_identity`；`UndeployPlan` 新增 `target_identity`（均带 `#[serde(default)]`）。
  - `deploy_skill_engine_inner`、`migrate_skill_engine_inner` 在 `prepared` / `migrate_prepared` 阶段持久化 `new_identity` 与 `old_identity`；`undeploy_skill_impl` 持久化 `target_identity`。
  - 新增 `verify_valid_identity`，更新 `cleanup_verified_residue` 同时校验目录 `fs_identity` 与摘要，并在重命名隔离后再次核验 `trash` 身份才执行删除。
  - `recover_migration_closing`、`recover_deploy_closing`、`recover_deploy_plan`（`preparing_stage`）、`recover_deploy_uncommitted`、`recover_undeploy_plan` 在恢复/移动/清理前后核实目录身份，并在事务内同步恢复 `antigravity_deployment_identities`。
- **关键代码位置**：
  - `src-tauri/src/services/resource/antigravity/deploy.rs`：`RecoveryPlan`、`UndeployPlan`、`verify_valid_identity`、`cleanup_verified_residue`、`deploy_skill_engine_inner`、`migrate_skill_engine_inner`、`cleanup_committed_plan`、`recover_migration_closing`、`recover_deploy_closing`、`recover_deploy_plan`、`recover_undeploy_plan`、`undeploy_skill_impl`。

### F2【重要】仓库源缺失时无法撤销受管副本

- **根因**：`Action::Disable` 强制调用 `source_digest_of_repo(home, name)`，仓库源缺失或不可读时直接返回 `ANTIGRAVITY_REPO_SKILL_MISSING`，无法进入 `undeploy_skill`；而列表回读 `list_repo_sources` 在源缺失/不可读且有部署记录时使用的是 `rec.source_digest`。
- **实际修改**：
  - `Action::Disable` 改为优先读取 `repo_source_state(home, name)`，若缺失或不可读且存在 `dao::get_deployment_conn(conn, id)` 记录，则回退使用 `rec.source_digest` 计算 revision（与 `list_repo_sources` 完全一致）；随后仍通过 `deploy::undeploy_skill` 严格校验 `persisted_deployment_identity` 与 `deployed_digest`，不放宽任何外改保护。
  - 核对 `src/components/resources/AntigravityResources.tsx`（L975–1000）：前端已允许 `sourceMissing` / `sourceUnreadable` 时点击撤销，并在 `externalModified` 时隐藏撤销入口。
- **关键代码位置**：
  - `src-tauri/src/services/resource/antigravity/actions.rs`：`Action::Disable`、`list_repo_sources`。

### F3【重要】混合预设失败可能遗留 MCP 原始配置备份

- **根因**：`apply_preset_engine_inner` 在 `setup_res` 创建 `run_dir/mcp-original` 后仅保存在局部变量中，未持久化到 `run_start` 批次头；若 Skill 阶段失败或进程在进入 MCP 步骤前退出，`cleanup_failed_apply` 的 `collect_steps_allowed(&applied, &run_dir)` 与启动恢复 `recover_unfinished_preset_engine` 均不知晓该备份，导致 `cleanup_batch_run_dir` 将其判定为未追踪残余并保留。
- **实际修改**：
  - 在 `setup_res` 调用 `ag_mcp::snapshot_to_backup` 前，将 `mcp_original_backup`、`mcp_original_existed`、`mcp_original_sha` 写入 `run_start` 行的 `detail_json`。
  - 在 `apply_preset_engine_inner` 失败调用 `cleanup_failed_apply` 时，将 `(mcp_original_backup, mcp_original_sha)` 并入 `allowed` 列表；启动恢复通过 `rows`（含 `run_start`）自动经 `collect_details_allowed` 核实 sha256 后清理。
- **关键代码位置**：
  - `src-tauri/src/services/resource/antigravity/preset.rs`：`apply_preset_engine_inner`、`recover_unfinished_preset_engine`、`collect_detail_allowed`。

### F4【重要】纯 Skill 预设恢复错误依赖 MCP 配置

- **根因**：`analyze_restore` 无条件调用 `ag_mcp::read_revision_result(&mcp_path)?`，`restore_state_revision` 与 `apply_plan_revision` 也无条件读取 `mcp_config.json`，导致纯 Skill 预设在 `mcp_config.json` 异常（非普通文件/不可读）时预览与恢复失败。
- **实际修改**：
  - `analyze_restore` 仅在 `base_mcp.is_some()` 时读取 `mcp_config.json`。
  - `restore_state_revision` 仅在 `base_mcp.is_some()` 时计算 `mcp_rev`；`apply_plan_revision` 仅在 `!plan.mcp.is_empty()` 时读取 `current_mcp_rev`。
- **关键代码位置**：
  - `src-tauri/src/services/resource/antigravity/preset.rs`：`analyze_restore`、`restore_state_revision`、`apply_plan_revision`。

### F5【重要】资源页 MCP 编辑可能阻断预设恢复

- **根因**：含 MCP 的预设生效后若允许资源页直接修改全局 MCP，后续预设切换或恢复会把兔维斯自己的修改判为外部修改冲突。
- **实际修改**：
  - 后端：`preset::has_active_mcp_base_conn(conn)` 检查 `antigravity_base_mcp`；`commands/antigravity.rs` 的 `list_antigravity_mcp` 返回 `lockedByPreset`，`change_antigravity_mcp` 通过 `ensure_mcp_change_allowed_conn` 在存在有效 MCP 基底时返回 `ANTIGRAVITY_MCP_PRESET_LOCKED` 拒绝写入；纯 Skill 预设（无 `base_mcp`）不锁定，恢复默认后自动解锁。
  - 前端：`AntigravityMcpFile` 增加 `lockedByPreset?: boolean`；`AntigravityResources.tsx` 在 `loadMcp` 保留 `lockedByPreset`、将 `canMcpWrite` 约束为 `!!data.mcpWrite && !mcpPresetLocked`，并在 MCP 区展示明确提示文案；同步更新 `src/tauri-mock.ts` 与 `zh.json` / `en.json`（含 `errors.antigravityMcpPresetLocked`）。
- **关键代码位置**：
  - `src-tauri/src/services/resource/antigravity/preset.rs`、`src-tauri/src/commands/antigravity.rs`
  - `src/types/antigravity.ts`、`src/components/resources/AntigravityResources.tsx`、`src/tauri-mock.ts`、`src/i18n/locales/{zh,en}.json`

### F6【重要】MCP 并发补偿的第二次交换缺少核验

- **根因**：`compensate_restore` 第一次交换发现被换出内容不是本次写入（出现外部更新）后，执行第二次交换把 `restore_slot` 换回 `path`，但未校验第二次换出到 `preserved_old` 的内容是否等于原先放回的 `old_slot`；若期间发生连续外部修改（`v3`），会把 `v3` 换入 `preserved_old`、将 `path` 回退到较旧版本并错误报告“concurrent external content restored to target”。
- **实际修改**：
  - 在 `compensate_restore` 开始前读取 `expected_old`；第一次交换后严格校验 `restore_slot`（缺失/不可读即停止并保留现场）；第二次交换后校验 `preserved_old` 是否等于 `expected_old`，不匹配时立即停止盲目补偿、保留全部版本并明确报告连续外部竞争冲突与各文件路径。
- **关键代码位置**：
  - `src-tauri/src/services/mcp/antigravity.rs`：`compensate_restore`。

### F7【重要】预设确认未完整展示作用域变化

- **根因**：`ApplyPreview` 仅提供扁平的 `antigravityScopes`（`extensionId -> targetScope`），缺少新增/迁移/停用的当前范围、目标范围与受影响宿主（App/CLI），无法在应用确认弹窗直观反映“共享转仅 CLI”“仅 CLI 转共享”“共享项从预设移除”等影响。
- **实际修改**：
  - 后端：`ApplyPreview` 新增 `antigravity_scope_changes: Vec<AntigravityScopeChange>`（`extensionId`, `kind`, `action`, `currentScope`, `targetScope`, `affectedHosts`）；`preview_apply_engine` 填充 skill `deploy`/`migrate`/`disable` 及 mcp `enable`/`disable` 明细，并与实际执行计划及 `previewRevision` 共享同一 `load_preset_plan`。
  - 前端：`ApplyPreview` / `AntigravityScopeChange` 类型、`ApplyConfirmDialog.tsx` 渲染变更动作、当前范围 → 目标范围及受影响宿主（保留对旧 `antigravityScopes` 字段的兼容兜底），同步更新 `zh.json` / `en.json`。
- **关键代码位置**：
  - `src-tauri/src/services/preset/mod.rs`、`src-tauri/src/services/resource/antigravity/preset.rs`
  - `src/types/preset.ts`、`src/components/presets/ApplyConfirmDialog.tsx`、`src/i18n/locales/{zh,en}.json`

### 额外检查（Manifest 安装、资源卸载、普通仓库更新）

- 已核查 `src-tauri/src/commands/manifest.rs`、`src-tauri/src/commands/skill.rs`、`src-tauri/src/commands/resource.rs`、`src-tauri/src/services/skill/mod.rs`、`src-tauri/src/services/resource/mod.rs`：
  - `antigravity` 仍被通用导入/补链/删除/子 Agent 分配接口拒绝（`reject_generic_antigravity`）。
  - `uninstall_resource` 对仍在 `antigravity_deployments` 中的技能直接拒绝卸载（`ANTIGRAVITY_UNINSTALL_REFERENCED`）。
  - 仓库更新与重扫通过 `lock_skill_mutations()` 互斥并受未完成预设/启停批次门控保护，不会绕过 Antigravity 受管部署与恢复保护。

---

## 3. 新增回归测试与修复前后结果

| 回归项 | 新增测试 | 修复前（红） | 修复后（绿） |
| --- | --- | --- | --- |
| F1 | `agy_deploy_f1_undeploy_committed_preserves_same_digest_replaced_backup`、`agy_deploy_f1_undeploy_uncommitted_rejects_same_digest_external_target`、`agy_deploy_f1_closing_rejects_same_digest_external_target` | 误删同摘要异身份 backup；closing 误认同摘要外部 target | 均返回 `Conflict` 并保留现场与日志 |
| F2 | `agy_actions_f2_disable_allows_missing_repo_source_with_list_revision`、`agy_actions_f2_disable_missing_source_still_protects_external_edit` | 报 `ANTIGRAVITY_REPO_SKILL_MISSING` 拒绝撤销 | 源缺失安全撤销通过；外改仍被 `Conflict` 拦截 |
| F3 | `agy_preset_f3_mixed_skill_failure_cleans_mcp_original_backup`、`agy_preset_f3_startup_recovery_cleans_mcp_original_backup` | Skill 失败后报 `untracked content preserved` 并残留 `mcp-original` | 备份核实清理干净，无残余、无冲突 |
| F4 | `agy_preset_f4_pure_skill_restore_ignores_corrupted_mcp_file` | 报 `ANTIGRAVITY_MCP_UNSAFE_PATH` 阻断预览与恢复 | 纯 Skill 预览与恢复正常完成，不动异常 MCP 路径 |
| F5 | Rust: `agy_f5_mcp_change_locked_only_when_mcp_base_active`；前端：`tests/antigravityResources.test.tsx` (`disables global MCP writes and shows hint when lockedByPreset is true`) | —（新增约束） | 含 MCP 预设锁定、纯 Skill 不锁、恢复后解锁；前端按钮禁用且提示准确 |
| F6 | `agy_mcp_f6_consecutive_external_mods_stop_blind_compensation_and_preserve_versions` | 错报 `concurrent external content restored to target` 且丢弃/移走较新外部版本 | 停止盲目补偿，明确报告连续竞争冲突并保留全部版本 |
| F7 | Rust: `agy_preset_f7_preview_includes_scope_changes_and_affected_hosts`；前端：`tests/applyConfirmDialog.test.tsx` (`Antigravity 完整展示新增、迁移（共享↔仅 CLI）及共享停用的范围变化与受影响宿主`) | —（新增明细） | 完整展示新增、共享↔仅 CLI 迁移、共享停用及 App/CLI 宿主影响，并绑定 `previewRevision` |

---

## 4. 独立代码审查结论

- 独立只读 `code-reviewer` 对 F1–F7 及额外检查项完成全量审阅，聚焦文件所有权、目录身份、数据保护、恢复幂等、SQLite 事务、并发竞争、前后端契约及跨工具回归影响。
- 审查结论：**0 Blocker / 0 Major / 0 Minor**。

---

## 5. 全量回归与 Windows 交叉编译结果

| # | 命令 | 退出码 | 结果 |
| --- | --- | --- | --- |
| 1 | `cargo test --manifest-path src-tauri/Cargo.toml --lib agy_` | 0 | **193 passed / 0 failed / 0 ignored** |
| 2 | `cargo test --manifest-path src-tauri/Cargo.toml --lib` | 0 | **8024 passed / 0 failed / 47 ignored** |
| 3 | `cargo check --manifest-path src-tauri/Cargo.toml` | 0 | **0 error / 0 warning** |
| 4 | `cargo clippy --manifest-path src-tauri/Cargo.toml` | 0 | **0 error / 22 warnings**（均为既有风格/复杂度提示） |
| 5 | `cargo check --manifest-path src-tauri/Cargo.toml --lib --target x86_64-pc-windows-gnu --features marker-helper` | 0 | **0 error**（3 warnings 为非 Windows 路径既有提示） |
| 6 | `pnpm test` | 0 | **413 files passed；6663 passed / 0 failed / 5 skipped / 4 todo**（首次与 `cargo test` 并发时 `tailscaleWizard.test.tsx` 出现 1 次时序波动，无并发重跑全绿） |
| 7 | `pnpm check` | 0 | **通过**（`check:capabilities` + `format:check` + `lint` + `check:i18n` + `check-error-codes` + `tsc && vite build`） |
| 8 | `pnpm check:i18n` | 0 | **通过**（4795 键中英对齐） |
| 9 | `node scripts/check-error-codes.mjs` | 0 | **通过**（688 码 / errors 段 688 键，legacy 5） |
| 10 | `git diff --check` | 0 | **通过**（无输出） |

---

## 6. 仍未解决的问题及剩余风险

- **真实宿主与跨平台实机验收未执行**：本轮所有验证均在 macOS 隔离临时目录 / 内存 SQLite 环境下完成，未启动真实 Antigravity App / `agy` CLI，未在真实 Windows 宿主运行（Windows 仅通过 `x86_64-pc-windows-gnu` 交叉编译检查）。
- **既有开关与范围边界保持不变**：macOS 正式 Skill 写入开关保持关闭；未扩展至 P2/P3/P4；Windows 继续采用事件触发式受管复制。

---

## 7. 人工验收手册修订情况

- 已更新 `docs/engineering/acceptance/2026-12-16-antigravity-p1-manual-checklist.md` 第 `0.2` 节、`Windows 恢复步骤` 与 `macOS 恢复步骤`：
  - 统一调整为**先恢复默认预设**（核对基底技能/作用域与全局 MCP 配置还原后再删除测试预设），**再撤销测试技能、删除测试 MCP 与清理临时测试资源**，避免提前删除配置触发外改保护。

---

## 8. 相对于接手时工作树的实际改动范围

本轮第二轮返工仅修改了以下文件（未修改 `docs/MASTER-PLAN.md`，未创建 commit / push / merge）：

- **Rust 后端**：
  - `src-tauri/src/services/resource/antigravity/deploy.rs`
  - `src-tauri/src/services/resource/antigravity/actions.rs`
  - `src-tauri/src/services/resource/antigravity/preset.rs`
  - `src-tauri/src/services/mcp/antigravity.rs`
  - `src-tauri/src/services/preset/mod.rs`
  - `src-tauri/src/commands/antigravity.rs`
- **前端 / 类型 / Mock / 国际化 / 测试**：
  - `src/types/antigravity.ts`
  - `src/types/preset.ts`
  - `src/tauri-mock.ts`
  - `src/components/resources/AntigravityResources.tsx`
  - `src/components/presets/ApplyConfirmDialog.tsx`
  - `src/i18n/locales/zh.json`
  - `src/i18n/locales/en.json`
  - `tests/antigravityResources.test.tsx`
  - `tests/applyConfirmDialog.test.tsx`
- **文档**：
  - `docs/engineering/acceptance/2026-12-16-antigravity-p1-manual-checklist.md`
  - `docs/engineering/acceptance/2026-12-17-antigravity-p1-rework-round2.md`（本报告）
