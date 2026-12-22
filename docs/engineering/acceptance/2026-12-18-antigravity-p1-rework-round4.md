# Antigravity P1 第四轮定向返工执行报告（H01–H10）

- **日期**：2026-12-18
- **分支**：`docs/antigravity-integration-spec`（基线 `ffa43fcb`，保留全部未提交修改与未跟踪文件，未执行 `git commit` / `push` / `merge`）
- **依据任务书**：[2026-12-18-antigravity-p1-rework-round4.md](../../../docs/engineering/plans/2026-12-18-antigravity-p1-rework-round4.md)
- **人工验收手册**：[2026-12-16-antigravity-p1-manual-checklist.md](../../../docs/engineering/acceptance/2026-12-16-antigravity-p1-manual-checklist.md)

---

## 1. H01–H10 逐项销账

| 编号 | 事项 | 根因与核心改动 | 关键代码位置 | 回归测试 | 状态 |
| --- | --- | --- | --- | --- | --- |
| H01 | Skill 仓库目录安全替换（Suite / 非技能目录 / 嵌套保护） | 新增 `dir_contains_nested_skill` 与 `ensure_skill_repo_target_safe`，在 `ensure_skill_repo_mutation_ready` 中拦截替换套件根目录、包含嵌套 `SKILL.md` 的目录、非技能未受管目录、符号链接/文件、单技能祖先目录，以及含嵌套 Antigravity 引用（`deployments`/`disabled_deployments`/`base_deployments`/`operations`）的目录；同时放行合法嵌套单项更新（如 `suite/a`）。 | `src-tauri/src/services/resource/antigravity/actions.rs` | `agy_r4_h01_rejects_replacing_existing_suite_and_unmanaged_dir` | 已完成 |
| H02 | Skill 仓库包安装/更新事务化与原子替换 | 新增 `skill_repo_operations` 表与 DAO；创建共享服务 `repo_tx::install_skill_package` 与 `recover_repo_ops`（同卷 `.agm-stage-*` 暂存、交换前重验目标身份/摘要、保留旧包备份至 `StoreIndex` + `extensions` 提交成功、失败回滚旧包或保留外部内容、`sync_assigned_for_skill_ids` 仅在变化时同步）；接入 `install_skill`、`install_resource_from_manifest_with`、`import_native_resources`、`auto_import_extensions`。 | `src-tauri/src/database/dao/antigravity.rs`、`src-tauri/src/services/skill/repo_tx.rs`、`src-tauri/src/services/skill/mod.rs`、`src-tauri/src/commands/manifest.rs`、`src-tauri/src/commands/resource.rs`、`src-tauri/src/services/resource/mod.rs` | `agy_r4_h02_preserves_old_package_on_store_or_db_failure`、`agy_r4_h02_overwrite_false_missing_skill_md_and_recover_repo_ops_idempotent` | 已完成 |
| H03 | Manifest 卸载归属解析（`id != name`）与错误传播 | 新增 `resolve_uninstall_target_record`（按真实 SSOT `source_path` 或精确 `id`/`kind-name` 匹配，排除指向另一仓库目录的同名兜底，向上传播 DB 错误）与 `uninstall_resource_with`（先校验 `store::remove_entry_at` 再做破坏性删除，全程持有 `lock_skill_mutations()`，不吞 DB/IO/Store 错误）。 | `src-tauri/src/commands/manifest.rs`、`src-tauri/src/database/dao/{extension,tool_resident}.rs`、`src-tauri/src/database/mod.rs` | `agy_r4_h03_uninstall_resolves_manifest_id_vs_display_name_and_propagates_errors` | 已完成 |
| H04 | 部署/恢复目标三方身份一致校验 | 更新 `verify_target_identity` 与 `commit_deployment_tx`，在放置、提交与未提交恢复阶段强制校验三方身份一致：`plan.new_identity == antigravity_operation_identities == fs_identity(target)`，拒绝缺失或历史无身份记录盲目覆盖。 | `src-tauri/src/services/resource/antigravity/deploy.rs` | `agy_r4_h04_rejects_plan_op_disk_identity_mismatch_and_missing_or_legacy_id` | 已完成 |
| H05 | 清理残留结构化告警透传 | 新增 `DeployOutcome { digest, cleanup_warning }`、`deploy_skill_engine_expected_with_warning`、`redeploy_missing_engine_expected_with_warning`、`migrate_skill_engine_expected_with_warning`、`undeploy_skill*_with_warning`，移除静默吞错；将 `ANTIGRAVITY_PRESET_CLEANUP_RESIDUE` 透传至 `SyncReport.issues`（`state: "cleanup_residue"`）与 `ApplyResult.cleanup_warnings`，不阻塞已提交业务成功。 | `src-tauri/src/services/resource/antigravity/{deploy.rs,actions.rs,preset.rs}` | `agy_r4_h05_committed_cleanup_failure_surfaces_warning_in_sync_report` | 已完成 |
| H06 | 无部署记录时 `Disable` 返回修订过期 | `Action::Disable` 优先查询 `dao::get_deployment_conn`，无部署记录时直接返回 `ANTIGRAVITY_REVISION_STALE`，不再误报 `ANTIGRAVITY_REPO_SKILL_MISSING/UNREADABLE`。 | `src-tauri/src/services/resource/antigravity/actions.rs` | `agy_r4_h06_disable_without_deployment_returns_stale_or_missing_not_source_corrupt`、`agy_r3_g05_disable_missing_source_without_deployment_does_not_reread_or_panic` | 已完成 |
| H07 | 预设结果/冲突中多条 `ANTIGRAVITY_MCP_MANUAL_RECOVERY` 提取与展示 | 新增 `extractAllAntigravityMcpManualRecoveries`，在 `PresetList`（`confirmApply`、`doRestore` 的 `failures`/`conflicts`/`catch`）与 `AntigravityResources` 统一提取并汇总人工恢复信息。 | `src/lib/invokeError.ts`、`src/components/presets/PresetList.tsx`、`src/components/resources/AntigravityResources.tsx` | `tests/antigravityPresetIntegration.test.tsx`（`H07/H08` 用例） | 已完成 |
| H08 | 人工恢复跨组件持久化与写操作阻塞 | 新建 `antigravityRecovery.ts`（`useSyncExternalStore` + `sessionStorage`）与 `AntigravityManualRecoveryBanner.tsx`；在资源页与预设页同步展示双路径与恢复步骤，阻断 MCP 写入与 Antigravity MCP 相关预设切换（纯 Skill 预设不受阻），必须点击「已核对并重读配置」并成功重读 `listAntigravityMcp()` 后才解除。 | `src/lib/antigravityRecovery.ts`、`src/components/resources/AntigravityManualRecoveryBanner.tsx`、`src/components/resources/AntigravityResources.tsx`、`src/components/presets/PresetList.tsx`、`src/i18n/locales/{zh,en}.json` | `tests/antigravityResources.test.tsx`、`tests/antigravityPresetIntegration.test.tsx` | 已完成 |
| H09 | 预设应用 `removed` 统计与 `disabled` 分离 | 在 `ApplyResult` / `PresetApplyResult` 增加 `removed: Vec<String>`（`removed?: string[]`），`apply_preset_engine_inner` 将 `McpOp::Remove` 计入 `result.removed` 而非 `result.disabled`；前端 `PresetList` 在存在移除项时使用 `presets.applyResultWithRemoved` 单独提示移除数，并同步更新 `tauri-mock.ts`。 | `src-tauri/src/services/preset/mod.rs`、`src-tauri/src/commands/preset.rs`、`src-tauri/src/services/resource/antigravity/preset.rs`、`src/types/preset.ts`、`src/components/presets/PresetList.tsx`、`src/tauri-mock.ts`、`src/i18n/locales/{zh,en}.json` | `agy_r3_g09_preview_distinguishes_mcp_remove_disable_and_keep`、`agy_preset_m2_switch_exits_old_taken_over_mcp_items`、`tests/presetList.test.tsx` | 已完成 |
| H10 | 人工验收手册同步、独立审查与全量验证 | 修订 `W07`、`W20`、`W22`、`M15` 手册步骤（保持所有实机项 `☐` 未勾选），完成独立代码审查与全部 10 项命令回归及 Windows 交叉编译，并形成本验收报告。 | `docs/engineering/acceptance/2026-12-16-antigravity-p1-manual-checklist.md`、`docs/engineering/acceptance/2026-12-18-antigravity-p1-rework-round4.md` | 见第 2、3 节 | 已完成 |

---

## 2. 独立代码审查与二次修正

由只读 `research` 代理（`Independent Code Reviewer`）对 H01–H10 全部改动及跨模块影响进行独立审查，共发现 **0 Blocker、1 Major、5 Minor**，已全部修复并纳入最终全量回归：

1. **【Major】`auto_import_extensions` / `rescan_skills` 仍调用非事务性 `linker::install_to_repo`**
   - **修复**：在 `src-tauri/src/services/resource/mod.rs` 的 `auto_import_extensions` 中改用 `lock_skill_mutations()` + `repo_tx::install_skill_package`（`sync_if_changed: false`），消除覆盖前先 `remove_dir_all` 的破坏窗口。
2. **【Minor】`repo_tx::install_skill_package` 在 `~/.tuvis/store/index.json` 原本不存在时回滚未删除新建文件，且预读失败未触发 `recover_repo_ops`**
   - **修复**：在 `src-tauri/src/services/skill/repo_tx.rs` 记录 `store_index_existed`，预读失败时立即 `recover_repo_ops(conn)`，提交失败时若原本不存在则删除新建的 `index.json`。
3. **【Minor】`uninstall_resource` 工具清理遗漏 `record.id != ext_id` 的分配，且 `tool_residents` 过早删除**
   - **修复**：在 `src-tauri/src/commands/manifest.rs` 将工具分配过滤条件扩展为 `a.extension_id == ext_id || record.as_ref().is_some_and(|r| a.extension_id == r.id)`，并将 `delete_tool_residents_for_on` 后移至 `uninstall_resource_with` 内 `store::remove_entry_at` 与文件删除成功之后执行。
4. **【Minor】`Action::Sync` 在 `deploy_missing` 分支丢弃 `cleanup_warning`**
   - **修复**：在 `deploy.rs` 暴露 `redeploy_missing_engine_expected_with_warning`，并在 `actions.rs` 改为 `.map(|o| o.cleanup_warning)` 透传。
5. **【Minor】`PresetList` 已打开的确认弹窗未二次拦截受阻的 Antigravity MCP 切换**
   - **修复**：在 `src/components/presets/PresetList.tsx` 的 `doRestore` 与 `confirmApply` 入口补充阻断检查。
6. **【Minor】Windows 目标下未使用的变量/死代码编译告警**
   - **修复**：清理 `package.rs`（`_meta`）、`commands/manifest.rs`（`#[cfg(test)] fn resolve_ssot_paths`）与 `services/mcp/antigravity.rs`（`#[allow(dead_code)]` on stub `atomic_exchange`）的告警。

---

## 3. 全量回归与 Windows 交叉编译结果（最终改动后实测）

| 验证命令 | 实测结果 |
| --- | --- |
| `cargo test --manifest-path src-tauri/Cargo.toml --lib agy_` | **通过**：211 passed; 0 failed; 0 ignored（7878 filtered out） |
| `cargo test --manifest-path src-tauri/Cargo.toml --lib` | **通过**：8042 passed; 0 failed; 47 ignored |
| `cargo check --manifest-path src-tauri/Cargo.toml` | **通过**：0 errors |
| `cargo clippy --manifest-path src-tauri/Cargo.toml` | **通过**：0 errors |
| `cargo check --manifest-path src-tauri/Cargo.toml --lib --target x86_64-pc-windows-gnu --features marker-helper` | **通过**：0 errors |
| `pnpm test` | **通过**：414 files passed (414)；6670 passed \| 5 skipped \| 4 todo (6679) |
| `pnpm check`（含 `check:capabilities` / `format:check` / `lint` / `check:i18n` / `check-error-codes.mjs` / `pnpm build`） | **通过**：0 errors（eslint 20 warnings 均位于既有非 P1 文件） |
| `pnpm check:i18n` | **通过**：4810 键中英对齐 |
| `node scripts/check-error-codes.mjs` | **通过**：690 码 / `errors` 段 690 键 |
| `git diff --check` | **通过**：无空白/冲突标记问题 |

---

## 4. 人工验收手册修订与剩余实机范围

- 已更新 [2026-12-16-antigravity-p1-manual-checklist.md](../../../docs/engineering/acceptance/2026-12-16-antigravity-p1-manual-checklist.md)：
  - **W07**：明确「仅 CLI」迁移确认需提示「App 将失去该共享项访问权限」且共享目录撤销。
  - **W20**：补充前置说明，若 W07 将测试技能 A 迁至「仅 CLI」，需先恢复为「App 与 CLI 共享」再执行双端调用验收。
  - **W22 / M15**：同步 Manifest `id != name` 更新/卸载（含引用存在时拒绝、清理引用后正常卸载、macOS 纯 MCP 预设不误拦普通卸载）、同页 MCP 锁刷新以及切换预设时确认弹窗与结果 toast 单独统计 `移除 X 项` 的核对项。
- **剩余待用户实机执行项**：手册中 Windows `W01–W22` 与 macOS `M01–M15`（均保持 `☐` 未勾选），以及真机隔离测试根目录、真实 Antigravity Desktop App / CLI 宿主加载与界面交互验收由用户本人统一执行；本轮未修改 `docs/MASTER-PLAN.md`，未操作用户真实数据，亦未执行任何 git 提交或远端操作。
