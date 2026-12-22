# Antigravity P1 第五轮定向返工执行报告（I01–I08）

- **日期**：2026-12-18
- **分支 / 基线**：`docs/antigravity-integration-spec`（`HEAD ffa43fcb`，保留既有未提交改动与未跟踪文件，未执行 `reset` / `clean` / 分支切换）
- **平台与安全基线**：macOS 正式 Skill 写入门保持关闭；Windows 维持事件触发式受管复制；Plugin 保持只读；未修改 `docs/MASTER-PLAN.md`；未接触真实用户配置与 Tuvis 账本；未提交/推送/操作 Issue。

---

## 一、I01–I08 逐项销账

| 编号 | 级别 | 主题 | 状态 | 关键修复位置与真实调用链 |
| --- | --- | --- | --- | --- |
| **I01** | 阻断 | 修复 `rescan_skills` 重入死锁与统一锁层级 | 已销账 | `src-tauri/src/commands/skill.rs`（`rescan_skills` / `rescan_skills_with`）、`src-tauri/src/services/resource/mod.rs`（`auto_import_extensions` 与 `auto_import_extensions_with_ctx_locked` 显式区分独立入口与已持锁内部入口，移除闭包内重入 `lock_skill_mutations()`） |
| **I02** | 阻断 | 仓库事务启动恢复入口 | 已销账 | `src-tauri/src/lib.rs`（在 `database::init()` 后、扫描/回填/自动导入/补链及后台维护前同步持锁执行 `run_startup_repo_recovery`，失败则跳过后续仓库维护并保留现场；与 Antigravity 原生部署检查 `startup_check()` 明确分离）；`commands/skill.rs` 与 `commands/resource.rs` 入口均补全 `recover_repo_ops` 阻断 |
| **I03** | 阻断 | 仓库事务完整覆盖索引、数据库与文件系统 | 已销账 | `src-tauri/src/database/dao/antigravity.rs`（`skill_repo_operations` 扩展 `home_path`, `ext_id`, `store_entry_id`, `store_prev_existed`, `store_prev_entry_json`, `committed`）；`src-tauri/src/services/manifest/store.rs`（条目级 `snapshot_entry_at` / `rollback_entry_at`，不覆盖外部变更）；`src-tauri/src/services/skill/repo_tx.rs`（`extensions` 与 `committed=1` 同一 SQLite 事务、落位前后身份摘要重验、已提交只收尾、未提交外部替换不销账、不吞阶段更新/备份清理/日志删除失败）；`services/resource/mod.rs`（`install_to_repo_tx` 消除事务外重复 `insert_extension`） |
| **I04** | 阻断 | 卸载目标唯一解析与归属校验 | 已销账 | `src-tauri/src/commands/manifest.rs`（`resolve_uninstall_target` 综合实际仓库路径、`mam.json`、Manifest ID、规范 `kind-name` 与 `StoreIndex` 归属核验；禁止 `demo` 孤儿目录认领独立 `skill-demo`、禁止同展示名冲突认领、禁止连带删除两套记录；`force=true` 不跳过归属与 Antigravity 引用保护） |
| **I05** | 重要 | 卸载原子性与失败恢复 | 已销账 | `src-tauri/src/commands/manifest.rs`（`uninstall_resource_core` / `uninstall_resource_prod` 单次解析目标，在破坏性操作前完成引用/内建/`.agents`/StoreIndex 快照/目录身份预检；目录同卷暂存并记入 `skill_repo_operations(phase="uninstall_moved")`；工具清理失败立即中止并回滚；StoreIndex 与 DB 删除同一 SQLite 事务提交，失败完整回滚）；`repo_tx.rs` 支持 `uninstall_moved` 启动恢复 |
| **I06** | 重要 | MCP 人工恢复跨应用完整重启持久化 | 已销账 | `src-tauri/src/database/dao/antigravity.rs`（`antigravity_mcp_manual_recoveries` 表，只存路径/原因/修订标签，不存正文/凭据）；`commands/antigravity.rs`（`list_antigravity_mcp`、`list_antigravity_mcp_manual_recoveries`、`confirm_antigravity_mcp_manual_recovery`、`migrate_legacy_antigravity_mcp_recoveries`、`ensure_mcp_change_allowed_conn` 写阻断）；`preset.rs`（`Err` 与 `Ok(result)` 中 `ANTIGRAVITY_MCP_MANUAL_RECOVERY:` 均落库）；`src/lib/antigravityRecovery.ts`（后端权威源 + `sessionStorage` 迁移） |
| **I07** | 重要 | 资源页与预设页 MCP 恢复锁一致性 | 已销账 | `src-tauri/src/services/resource/antigravity/preset.rs`（`ApplyPreview` 与 `RestorePreview` 返回 `touchesMcp` 与 `mcpManualRecoveryBlocked`；混合预设→纯 Skill 预设或有 MCP 基底时均受人工恢复锁阻断；无 MCP 基底纯 Skill 预设保持可用）；`src/components/presets/PresetList.tsx` 与 `src/components/resources/AntigravityResources.tsx`（共享后端状态与 `recoveryEpoch`，读取失败保守锁定，跨面板解除后旧编辑草稿标为需重新核对） |
| **I08** | 重要 | 清理残余结构化告警与可见可复制路径 | 已销账 | `src-tauri/src/services/resource/antigravity/deploy.rs`（`CleanupWarning` 结构化结构体含 `extensionId`, `operation`, `residuePath`, `reason`, `businessCommitted`）；`actions.rs`、`services/preset/mod.rs`、`preset.rs`、`commands/preset.rs` 全链路传播；`src/components/resources/AntigravityCleanupWarningsBanner.tsx`、`AntigravityResources.tsx`、`PresetList.tsx`、`zh.json` / `en.json`（完整展示含中文/空格的 `residuePath` 与复制按钮，不被 i18n 覆盖） |

---

## 二、修复前失败证据与修复后回归结果

### 1. 失败证据（修复前复现）
- **I01 死锁复现**：运行 `cargo test --manifest-path src-tauri/Cargo.toml --lib agy_r5_i01_rescan_skills_import_and_link_does_not_deadlock` 时，测试线程因 `rescan_skills_with` 持有 `lock_skill_mutations()` 后进入 `install_to_repo` 闭包再次获取同一 `Mutex` 而在 2s 超时窗口触发 panic：`rescan_skills_with deadlocked on lock_skill_mutations(): Timeout`。
- **I04 冲突认领复现**：首轮运行 `agy_r5_i04_two_same_display_name_different_dirs_rejected` 与 `agy_r5_i04_ambiguous_match_zero_writes` 暴露回退分支过滤掉 `points_to_other_repo_dir` 后使 `matched` 为空、未报错直接返回 `Ok`，已修复为发现同名多条记录即刻返回 `ANTIGRAVITY_DEPLOY_CONFLICT`。
- **I06 前端持久化迁移复现**：将 `antigravityRecovery.ts` 从 `sessionStorage` 切换至后端 SQLite 权威源后，原仅模拟前端内存的 2 项测试因未持久化后端列表失败，同步补齐后端 mock 并新增跨重启与跨面板联动测试后通过。

### 2. 新增专项回归测试结果（全部通过）
- **I01（5/5）**：`agy_r5_i01_rescan_skills_import_and_link_does_not_deadlock`、`agy_r5_i01_rescan_skills_empty_repo`、`agy_r5_i01_rescan_skills_multiple_skills_consecutive`、`agy_r5_i01_rescan_and_install_concurrent`、`agy_r5_i01_rescan_and_tool_toggle_concurrent`。
- **I02（5/5）**：`agy_r5_i02_startup_recovers_old_moved_without_reinstall`、`agy_r5_i02_startup_recovers_new_placed_without_reinstall`、`agy_r5_i02_resource_ops_blocked_while_repo_recovery_pending_conflict`、`agy_r5_i02_startup_recovery_idempotent_across_restarts`、`agy_r5_i02_startup_recovery_preserves_state_on_external_conflict`。
- **I03（10/10）**：`agy_r5_i03_break_after_prepared`、`agy_r5_i03_break_after_old_moved`、`agy_r5_i03_break_after_new_placed`、`agy_r5_i03_break_after_store_index`、`agy_r5_i03_break_before_db_commit`、`agy_r5_i03_break_after_db_commit_before_cleanup`、`agy_r5_i03_fail_when_original_store_index_missing`、`agy_r5_i03_store_index_external_modification_preserved_on_rollback`、`agy_r5_i03_same_digest_different_identity_replacement_preserved`、`agy_r5_i03_recovery_idempotent_twice_and_sync_failure_preserves_repo`。
- **I04（8/8）**：`agy_r5_i04_unregistered_demo_does_not_claim_manifest_skill_demo`、`agy_r5_i04_two_same_display_name_different_dirs_rejected`、`agy_r5_i04_manifest_id_differs_from_name_only_deletes_manifest`、`agy_r5_i04_orphan_repo_dir_uninstalled_without_touching_others`、`agy_r5_i04_external_source_path_differs_from_repo_path_allowed_when_unique`、`agy_r5_i04_disabled_snapshot_and_preset_base_protected_even_with_force`、`agy_r5_i04_ambiguous_match_zero_writes`、`agy_r5_i04_valid_uninstall_leaves_other_resources_untouched`。
- **I05（7/7）**：`agy_r5_i05_tool_cleanup_failure_rolls_back_ssot_and_db`、`agy_r5_i05_corrupt_store_index_fails_before_destructive_ops`、`agy_r5_i05_multi_tool_partial_failure_aborts_and_restores`、`agy_r5_i05_interrupted_uninstall_recovers_on_restart`、`agy_r5_i05_reinstall_same_resource_after_uninstall_succeeds`、`agy_r5_i05_db_commit_failure_rolls_back_store_index_and_restores_dir`、`agy_r5_i05_file_move_failure_aborts_before_db_or_store_changes`。
- **I06（2/2 Rust + 前端联动）**：`agy_r5_i06_manual_recovery_persists_across_db_reopen_and_blocks_writes`、`agy_r5_i06_confirm_reread_failure_and_new_conflict_keep_locked_then_unlock`；`tests/antigravityResources.test.tsx` 中 `H08/I06` 测试。
- **I07（1/1 Rust 综合 + 前端联动）**：`agy_r5_i07_mixed_to_skill_only_blocked_by_manual_recovery_while_pure_skill_allowed`；`tests/antigravityPresetIntegration.test.tsx` 中 `H07/H08/I07` 与 `I07` 测试。
- **I08（1/1 Rust + 前端渲染）**：`agy_r5_i08_structured_cleanup_warning_preserves_chinese_and_space_paths`；`tests/antigravityResources.test.tsx` 中 `I08` 中文/空格多条告警展示测试。

---

## 三、独立代码审查与后续修复

由 `code-reviewer` 子代理对真实生产调用链进行只读核查，结论如下：
- **Blocker**：0 项
- **Major**：2 项（均已修复）
  1. `apply_preset_engine_expected` / `restore_preset_engine_expected` 在返回 `Ok(result)` 且 `failures`/`conflicts` 包含 `ANTIGRAVITY_MCP_MANUAL_RECOVERY:` 时未落库 SQLite → 已补充扫描落库逻辑。
  2. `apply_preset_engine_inner` / `restore_preset_engine_inner` 清理残余时仅写纯文本 `cleanup_warnings`，未填充 `cleanup_warning_details` → 已补充结构化 `CleanupWarning` 构造与传播。
- **Minor**：2 项（1 项已修复，1 项记录为预期降级）
  1. `lib.rs` 后台维护调用 `backfill_registry()` 与 `sync_imported_skill_links()` 外层补加 `lock_skill_mutations()`（已修复，与 `auto_import_extensions` 分段持锁无重入）。
  2. `uninstall_resource_prod` 多工具清理部分失败时中止并保留 SSOT/DB（非破坏性降级，可安全重试）。

---

## 四、全量回归与交叉编译结果

| 检查命令 | 结果 |
| --- | --- |
| `cargo test --manifest-path src-tauri/Cargo.toml --lib agy_` | `250 passed; 0 failed; 0 ignored` |
| `cargo test --manifest-path src-tauri/Cargo.toml --lib` | `8081 passed; 0 failed; 47 ignored` |
| `cargo check --manifest-path src-tauri/Cargo.toml` | 通过（0 errors） |
| `cargo clippy --manifest-path src-tauri/Cargo.toml` | 通过（0 errors） |
| `cargo check --manifest-path src-tauri/Cargo.toml --lib --target x86_64-pc-windows-gnu --features marker-helper` | 通过（0 errors） |
| `pnpm test` | `Test Files 414 passed (414)`，`6672 passed \| 5 skipped \| 4 todo` |
| `pnpm check` | 通过（0 errors） |
| `pnpm check:i18n` | 通过（`4820` 键对齐） |
| `node scripts/check-error-codes.mjs` | 通过（`695` 码对齐） |
| `git diff --check` | 通过（无空白/冲突标记错误） |

---

## 五、本轮修改及新增文件范围

- **Rust 后端**：
  - `src-tauri/src/commands/skill.rs`
  - `src-tauri/src/commands/resource.rs`
  - `src-tauri/src/commands/manifest.rs`
  - `src-tauri/src/commands/antigravity.rs`
  - `src-tauri/src/commands/preset.rs`
  - `src-tauri/src/services/resource/mod.rs`
  - `src-tauri/src/services/skill/repo_tx.rs`
  - `src-tauri/src/services/manifest/store.rs`
  - `src-tauri/src/services/preset/mod.rs`
  - `src-tauri/src/services/resource/antigravity/deploy.rs`
  - `src-tauri/src/services/resource/antigravity/actions.rs`
  - `src-tauri/src/services/resource/antigravity/preset.rs`
  - `src-tauri/src/database/dao/antigravity.rs`
  - `src-tauri/src/lib.rs`
- **前端与测试**：
  - `src/lib/invokeError.ts`
  - `src/lib/antigravityRecovery.ts`
  - `src/lib/api/antigravity.ts`
  - `src/types/antigravity.ts`
  - `src/types/preset.ts`
  - `src/tauri-mock.ts`
  - `src/components/resources/AntigravityCleanupWarningsBanner.tsx`（新增）
  - `src/components/resources/AntigravityResources.tsx`
  - `src/components/presets/PresetList.tsx`
  - `src/i18n/locales/zh.json`、`src/i18n/locales/en.json`
  - `tests/antigravityResources.test.tsx`、`tests/antigravityPresetIntegration.test.tsx`
- **文档**：
  - `docs/engineering/acceptance/2026-12-16-antigravity-p1-manual-checklist.md`（新增 M16–M19，全部保持未勾选 `☐`）
  - `docs/engineering/acceptance/2026-12-18-antigravity-p1-rework-round5.md`（本报告）

---

## 六、剩余限制与待裁决事项

1. **macOS 正式 Skill 写入门**：仍按当前策略保持关闭，实机 Skill 写入验证需待用户裁决开放或隔离测试构建后统一开展。
2. **人工实机验收**：按用户指示，全部自动化开发/回归/复审已完成，人工验收清单（`W01–W22`、`M01–M19`，均保持未勾选）留待原设计会话复审通过后由用户本人一次性执行。
