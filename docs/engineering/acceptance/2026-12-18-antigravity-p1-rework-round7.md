# Antigravity P1 第七轮定向返工执行报告

- **日期**：2026-12-18
- **分支 / 基线**：`docs/antigravity-integration-spec`（基于第六轮审查后工作树）
- **状态**：第七轮全部问题 **K01–K09（5 阻断 / 4 重要）** 及 3 项测试失真问题已完成“反例测试先行 → 独立审测 → 分组修复 → 独立复审 → 全量回归”闭环，交付原设计会话复审；仍不提前宣布 P1 最终收官，等待原设计会话复审与用户统一实机人工验收。

---

## 一、执行方式与测试先审门禁

本轮严格执行复审建议的三分组推进与测试先审流程：

1. **第 0 阶段（修改生产代码前）**：编写 `agy_r7_k01_` 至 `agy_r7_k08_` 反例测试并在未改生产代码上运行确认复现失败（7 项 Rust 反例均 FAIL、1 项 Vitest 反例 FAIL），同时去掉 `agy_r6_j03_` 测试闭包手工代劳的 unlink/DB 更新逻辑。
2. **独立审测把关**：派发 `code-reviewer` 在修改生产代码前先审核第 0 阶段测试，发现并立即修正了 `agy_r7_k03_`（Layer 2 路径多 `/skills/`）、`agy_r7_k05_`（备份路径不在 `deploy::work_root` 下且需连续并发外改钩子）、`agy_r7_k06_`（缺磁盘链接与真实 `enable_skill_for_tool_on` 调用）、`agy_r7_k07_`（只读目录应设在 `.tuvis`）和 `agy_r7_k08_`（核对 Banner 实际渲染字段）5 处测试前提问题。
3. **三分组实现与回归**：
   - 第一组：文件所有权与删除安全（K01、K02、K03、K07）
   - 第二组：仓库及工具身份一致性（K04、K06、J01）
   - 第三组：MCP 恢复统一入口（K05、K08、K09）

---

## 二、K01–K09 逐项销账与生产调用链

| 编号 | 级别 | 根因与真实调用链 | 本轮修复与关键代码位置 | 回归测试 |
|---|---|---|---|---|
| **K01** | 🔴 阻断 | `prepare_tool_undo_entry` 中的 `snapshot_symlink_if_present` 对非 symlink 实体目录返回 `Ok(None)`，随后 `execute_tool_cleanup_step` 调用 `linker::remove_link` 对普通目录执行 `remove_dir_all`，导致 `enabled=true` 时用户自行放回的工具目录被删。 | `src-tauri/src/services/skill/repo_tx.rs`：`snapshot_symlink_if_present` 改用 `linker::link_marker_is_present` 校验并在非受管链接时拒绝；新增 `remove_managed_link_only` 守卫 `execute_tool_cleanup_step` 中的 Skill 工具目录清理。 | `agy_r7_k01_uninstall_preserves_externally_replaced_real_dir_when_enabled`（修前 FAIL → 修后 PASS） |
| **K02** | 🔴 阻断 | `compensate_tool_recovery_plan` 在 `!entry.completed` 分支只要发现当前配置不等于 `orig_digest`/`orig_identity`，就无条件用旧备份覆盖当前配置，未证明当前配置来自本次操作。 | `src-tauri/src/services/skill/repo_tx.rs`：`compensate_tool_recovery_plan` 仅在配置仍等于原始快照（直接清理备份）或严格匹配 `post_digest`/`post_identity` 时才执行恢复，否则保留外部现场与备份并报 `ANTIGRAVITY_DEPLOY_CONFLICT`。 | `agy_r7_k02_uninstall_crash_recovery_preserves_external_config_edit`（修前 FAIL → 修后 PASS） |
| **K03** | 🔴 阻断 | 仓库原件缺失（`primary_path == None`）时 `staged` 为 `None`，`uninstall_resource_core` 不写 `skill_repo_operations` 日志；若后续阶段崩溃或部分回滚失败，重启无恢复依据。 | `src-tauri/src/commands/manifest.rs` & `src-tauri/src/services/skill/repo_tx.rs`：即使 `primary_path == None`，只要涉及工具清理、`StoreIndex` 或 DB 删除仍写入 `uninstall_moved` 事务日志与 `tool_recovery_json`；`recover_repo_ops` 区分无原件分支（`backup_path` 与 `old_digest`/`old_identity` 均为空）与缺失备份异常。 | `agy_r7_k03_uninstall_with_missing_repo_source_logs_and_recovers_on_failure`（修前 FAIL → 修后 PASS） |
| **K04** | 🔴 阻断 | (1) `install_skill_package` / `uninstall_resource_core` 拍摄 `StoreIndex` 快照后，写回时使用未校验快照的 `add_entry_at` / `remove_entry_at`，可能覆盖同 ID 外部修改；(2) 非 Skill Manifest 安装未检查启动恢复错误门禁 `REPO_STARTUP_RECOVERY_ERROR` 且未先调用 `recover_repo_ops`。 | `src-tauri/src/services/manifest/store.rs` 新增 `add_entry_verified_at` / `remove_entry_verified_at`；`repo_tx.rs` 与 `commands/manifest.rs` 接入快照校验；`lib.rs` 新增 `check_repo_startup_recovery_ready`；`install_resource_from_manifest` / `install_resource_from_manifest_with` / `uninstall_resource` / `uninstall_resource_prod` 均接入启动门禁，非 Skill 分支补齐 `recover_repo_ops(conn)?`。 | `agy_r7_k04_store_index_same_id_external_change_preserved`、`agy_r7_k04_non_skill_install_blocked_by_startup_recovery_error`（均 PASS） |
| **K05** | 🔴 阻断 | 预设写入 `Err` 时仍把失败 MCP 步压入 `applied` 并进入 `rollback_applied`，外层返回前才持久化人工恢复记录；`restore_preset_engine_inner` 与启动恢复 `recover_unfinished_preset_engine` 触发新人工恢复冲突时亦缺少即刻持久化与防重入覆盖保护。 | `src-tauri/src/services/resource/antigravity/preset.rs`：`rollback_applied` 在回滚 MCP 前检查 `list_mcp_manual_recoveries_conn` 锁并在捕获 `ANTIGRAVITY_MCP_MANUAL_RECOVERY:` 时立即落库；`apply_preset_engine_inner` 与 `restore_preset_engine_inner` 遇到人工恢复冲突时立即持久化且不再将该步压入自动回滚面。 | `agy_r7_k05_preset_mcp_conflict_persists_before_rollback_and_startup_recovery`（修前 FAIL → 修后 PASS） |
| **K06** | 🟠 重要 | `services/skill/mod.rs` 启用/停用技能硬编码 `format!("skill-{}", skill_name)`，与 Manifest 实体 ID（如 `demo`）及独立 Manifest `skill-demo` 发生分配键错配与碰撞。 | `src-tauri/src/services/skill/mod.rs` 新增 `resolve_skill_entity_id_on`、`enable_skill_for_tool_on`、`disable_skill_for_tool_on` 统一按真实仓库路径 / Manifest ID 绑定实体 ID；`commands/manifest.rs` `resolve_uninstall_target` 仅在 `kind-name` 不归属其他独立扩展时才纳入兼容清理列表。 | `agy_r7_k06_manifest_demo_enable_and_uninstall_use_unified_entity_id`（修前 FAIL → 修后 PASS） |
| **K07** | 🟠 重要 | `uninstall_resource_core` Stage 4 在 `cleanup_tool_recovery_backups` 失败后仅打日志，只要暂存备份清理成功仍会调用 `delete_skill_repo_op_conn` 删除事务日志。 | `src-tauri/src/commands/manifest.rs`：Stage 4 仅在 `tool_bak_ok && staged_bak_ok` 均为 `true` 时删除 `skill_repo_operations` 日志，否则保留 `committed = 1` 日志供重启恢复继续清理。 | `agy_r7_k07_uninstall_retains_op_log_when_config_backup_cleanup_fails`（修前 FAIL → 修后 PASS） |
| **K08** | 🟠 重要 | 前端 `confirmAndClearAntigravityMcpRecoveries` 直接读取模块全局 `state.items`，若确认前后台异步刷新了恢复列表，可能提交用户未在 UI 核对过的新增记录键。 | `src/components/resources/AntigravityManualRecoveryBanner.tsx`、`src/lib/antigravityRecovery.ts`、`src/components/presets/PresetList.tsx`、`src/components/resources/AntigravityResources.tsx`：确认回调直接透传 Banner 当次渲染的 `recoveries` 快照作为 `reviewedItems`，只提交用户实际核对的记录集合。 | `agy_r7_k08_confirm_uses_reviewed_snapshot_keys_not_live_global_store`（修前 FAIL → 修后 PASS） |
| **K09** | 🟠 重要 | 结构化 `CleanupWarning` 仅保存在前端组件局部 `useState` 中，应用完整退出重启后全部丢失。 | `src-tauri/src/database/dao/antigravity.rs` 新增 `antigravity_cleanup_warnings` 表及 `record_cleanup_warnings_conn` / `list_cleanup_warnings_conn` / `dismiss_cleanup_warnings_conn`；`actions.rs` 与 `preset.rs` 自动持久化告警；`commands/antigravity.rs` 与 `lib.rs` 暴露查询/关闭 IPC；前端挂载读取并持久化关闭。 | Rust `agy_r7_k09_cleanup_warnings_persist_across_restart` + Vitest `agy_r7_k09_persisted_cleanup_warnings_reload_on_mount_and_dismiss`（均 PASS） |

---

## 三、第六轮指出的 3 项失真测试处置

1. **`lib.rs` 次实例测试（J01）**：抽取生产准入门禁 `dispatch_startup_if_primary(is_primary, ...)` 并在 `run()` `.setup()` 中调用；`agy_r6_j01_secondary_instance_denied_leaves_primary_in_progress_op_untouched` 去掉字符串条件跳过分支，直接执行 `dispatch_startup_if_primary(false, ...)` 验证次实例零恢复、零维护副作用（同时如实说明：单实例准入前既有基线的 `database::init()` 与 Hook 注册仍先于插件准入执行，本次不扩大为 P1 阻断）。
2. **`manifest.rs` 中断恢复测试（J03）**：`agy_r6_j03_crash_after_first_tool_before_commit_recovers_on_restart_and_removes_global_db_fork` 已删除测试闭包内对 `claude` 的手工断链与 DB 更新，完全由生产 `execute_tool_cleanup_step` 执行并在 `codex` 步 panic 后通过 `recover_repo_ops` 完整恢复。
3. **`manifest.rs` Manifest ID 测试（J07 / K06）**：`agy_r7_k06_manifest_demo_enable_and_uninstall_use_unified_entity_id` 改为调用真实生产入口 `services::skill::enable_skill_for_tool_on` 分别启用 `demo` 与 `skill-demo`，端到端验证实体 ID 隔离。

---

## 四、独立审查与全量回归结果

### 1. 独立代码审查（`code-reviewer`）
- 第 0 阶段审测：指出 K03/K05/K06/K07/K08 测试细节，已全部修正后才进入实现。
- 终审复核：覆盖第一、二、三组生产调用链与测试，结论 **0 Blocker / 0 Major**。

### 2. 全量验证结果（均在最终代码态执行）

| 验证命令 | 实际结果 |
|---|---|
| `cargo test --manifest-path src-tauri/Cargo.toml --lib agy_r7_` | ✅ `9 passed; 0 failed; 0 ignored` |
| `cargo test --manifest-path src-tauri/Cargo.toml --lib agy_` | ✅ `292 passed; 0 failed; 0 ignored` |
| `cargo test --manifest-path src-tauri/Cargo.toml --lib` | ✅ `8123 passed; 0 failed; 47 ignored` |
| `cargo clippy --manifest-path src-tauri/Cargo.toml` | ✅ 退出码 0（0 errors，仅既有风格警告） |
| `cargo check --manifest-path src-tauri/Cargo.toml --lib --target x86_64-pc-windows-gnu --features marker-helper` | ✅ 退出码 0 |
| `pnpm test` | ✅ `414/414` 文件通过，`6678 passed \| 5 skipped \| 4 todo` |
| `pnpm check` | ✅ 退出码 0（`check:capabilities`、`format:check`、`lint`、`check:i18n`、`check-error-codes`、`tsc && vite build`） |
| `pnpm check:i18n` | ✅ `4838` 键对齐通过 |
| `node scripts/check-error-codes.mjs` | ✅ `713` 码 / `713` 键对账通过 |
| `git diff --check` | ✅ 退出码 0 |

---

## 五、剩余限制与后续事项

1. **实机与界面人工验收**：按 `docs/engineering/acceptance/2026-12-16-antigravity-p1-manual-checklist.md`（全部 `☐` 保持未勾选），需等待原设计会话最终复审通过后，由用户统一在 macOS/Windows 实机执行。
2. **既有基线边界**：`lib.rs` 中 `database::init()` 与 `monitor::hooks::register_all_hooks()` 位于 `tauri_plugin_single_instance::init` 之前的既有基线行为保持不变（已单独记录，不改变结论边界）。
3. **平台与范围门禁**：macOS 正式 Skill 写入开关保持关闭；Windows 维持事件触发式受管复制；Plugin 保持只读接入；未扩展至 P2–P4，未修改 `docs/MASTER-PLAN.md`，未执行 git commit/push。
