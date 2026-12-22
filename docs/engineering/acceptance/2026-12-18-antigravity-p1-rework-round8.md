# Antigravity P1 第八轮定向返工执行报告

- **日期**：2026-12-18
- **分支 / 基线**：`docs/antigravity-integration-spec`（基于第七轮复审后工作树）
- **状态**：第八轮全部问题 **L01–L06（4 阻断 / 2 重要）** 及独立审查发现的 1 项遗漏（Major）与 2 项边角不一致（Minor）均已修复并经独立复核通过（**0 Blocker / 0 Major / 0 Minor**），交回原设计会话最终复审；不提前宣布 P1 最终收官，等待原设计会话复审通过后由用户统一实机人工验收。

---

## 一、L01–L06 逐项销账与全生产调用方清单

| 编号 | 级别 | 根因与全部生产调用方 | 本轮修复与关键代码位置 | 回归测试 |
|---|---|---|---|---|
| **L01** | 🔴 阻断 | `remove_managed_link_only` 与 `snapshot_symlink_if_present` 仅判断 `link_marker_is_present(target)`（即 `is_symlink()`），未核验符号链接指向是否归属 `~/.tuvis`，导致用户替换为指向私人目录的自定义链接时仍被删除。 | `src-tauri/src/services/skill/repo_tx.rs`：`verify_tuvis_managed_symlink` 校验链接本体及 `normalize_link_target` 指向必须归属 `~/.tuvis`；`prepare_tool_undo_entry`（Layer 2 / Layer 3 / 工具目录 / file 插件）与 `remove_managed_link_only`（`execute_tool_cleanup_step` 解链前复核）全部统一接入。 | `agy_r8_l01_uninstall_preserves_custom_symlink_pointing_outside_tuvis`（修前 FAIL → 修后 PASS） |
| **L02** | 🔴 阻断 | `compensate_tool_recovery_plan` 未核验备份文件本身完整性与存在性：备份被篡改时直接覆盖正式配置；`orig_existed=true` 且备份缺失时跳过文件恢复却仍将 DB 置回 `enabled=true` 并清除日志。 | `src-tauri/src/services/skill/repo_tx.rs`：`compensate_tool_recovery_plan` 在 `cb.orig_existed=true` 时严格校验备份存在、非符号链接普通文件身份与 `digest_single_file(bak_path) == orig_digest`；缺失或损坏立即置 `config_ok = false` 跳过 DB 恢复并返回 `ANTIGRAVITY_DEPLOY_CONFLICT` 保留现场与日志。 | `agy_r8_l02_uninstall_recovery_rejects_tampered_or_missing_config_backup`（修前 FAIL → 修后 PASS） |
| **L03** | 🔴 阻断 | `uninstall_resource_core` 在暂存备份校验失败分支先 `let _ = std::fs::rename(&backup, orig);` 忽略失败后仍调用 `delete_skill_repo_op_conn` 销账。 | `src-tauri/src/commands/manifest.rs`：暂存校验失败、`phase` 推进失败及 `tool_recovery_json` 持久化失败三处回滚分支均统一校验 `restored_ok`（`orig` 原无占用 + `rename` 成功 + `matches_verified_path_auto` 通过）后才允许 `delete_skill_repo_op_conn`。 | `agy_r8_l03_staged_backup_verify_fail_retains_op_log_when_rename_back_fails`（修前 FAIL → 修后 PASS） |
| **L04** | 🔴 阻断 | `apply_preset_engine_inner`、`restore_preset_engine_inner`、`rollback_applied` 在捕获 `ANTIGRAVITY_MCP_MANUAL_RECOVERY:` 时吞掉 `record_manual_recovery_from_error_conn` 失败，且落库失败时仍可能对前序已生效 MCP 步执行自动回滚。 | `src-tauri/src/services/resource/antigravity/preset.rs`：新增 `rollback_applied_with_mode(..., skip_mcp)`；`apply_preset_engine_inner` 与 `restore_preset_engine_inner` 命中人工恢复冲突时直接置 `skip_mcp=true` 并把 `Ok(0)`/`Err` 落库错误记入 `conflicts`；`rollback_applied_with_mode` 落库失败同样记入 `conflicts`。 | `agy_r8_l04_mcp_persist_failure_stops_rollback_of_earlier_mcp_steps`（修前 FAIL → 修后 PASS） |
| **L05** | 🟠 重要 | `resolve_skill_entity_id_on` 仅覆盖 `services/skill` 启用/停用，资源页列表/停用、重复清理、启动回填/补链、普通工具预设启停/拍快照/恢复默认及子 Agent 分配仍硬编码 `skill-{name}` 或剥离前缀。 | 全生产入口统一实体 ID 解析：<br>1. `src-tauri/src/services/skill/mod.rs`：`resolve_skill_entity_id_from_exts`、`resolve_skill_entity_id_on`、`enable_skill_for_tool_on`、`disable_skill_for_tool_on`、`is_skill_in_tool_range_on`、`assign_skill_to_subagent_on`<br>2. `src-tauri/src/commands/resource.rs`：`list_ssot_resources_on`（并修复 `sub_agent_id.is_none()` 过滤）、`disable_skill_for_tool_cmd_on`、`cleanup_duplicate_skills`<br>3. `src-tauri/src/services/resource/mod.rs`：`relink_assignments_on`、`backfill_skills_on`<br>4. `src-tauri/src/services/preset/mod.rs` & `snapshot.rs`：`toggle_ext_on`、`scan_tool_state`、`restore_tool_with_revision` | `agy_r8_l05_manifest_demo_unified_across_resource_disable_backfill_relink_and_preset`（PASS） |
| **L06** | 🟠 重要 | (1) `execute_action_prod` 直接调用 `execute_action_engine_locked`，绕过 `execute_action_engine` 的 `record_cleanup_warnings_conn`；(2) 前端关闭告警传空参数导致清空整张告警表。 | `src-tauri/src/services/resource/antigravity/actions.rs`：将 `record_cleanup_warnings_conn` 下沉至 `execute_action_engine_locked`（覆盖 `execute_action_prod` 与 `execute_action_engine`）；`src/lib/antigravityRecovery.ts`、`PresetList.tsx`、`AntigravityResources.tsx` 按 `cleanupWarningKey` 精确传递 `keys` 调用 `dismissAntigravityCleanupWarnings(keys)`。 | Rust `agy_r8_l06_execute_action_engine_locked_persists_cleanup_warnings` + Vitest `agy_r8_l06_dismiss_sends_exact_warning_keys_instead_of_clearing_all`（修前 FAIL → 修后 PASS） |

---

## 二、独立代码审查与自动化回归结果

### 1. 独立代码审查（`code-reviewer`）
- **首轮复审**：确认 L01–L04、L06 通过，抓出 L05 在 `preset/snapshot.rs`、`preset/mod.rs`、`skill/mod.rs`（`is_skill_in_tool_range` / `assign_skill_to_subagent`）的 Major 遗漏及 2 项 Minor（`cleanup_duplicate_skills` 与 `set_skill_repo_op_tool_recovery_conn` 回滚复核）。
- **二次复核**：上述 1 Major + 2 Minor 全部关闭，终审结论 **0 Blocker / 0 Major / 0 Minor**。

### 2. 自动化回归（全部在最终代码态执行）

| 验证命令 | 实际结果 |
|---|---|
| `cargo test --manifest-path src-tauri/Cargo.toml --lib agy_r8_` | ✅ `6 passed; 0 failed; 0 ignored` |
| `cargo test --manifest-path src-tauri/Cargo.toml --lib agy_` | ✅ `298 passed; 0 failed; 0 ignored` |
| `cargo clippy --manifest-path src-tauri/Cargo.toml` | ✅ 退出码 0（0 errors） |
| `cargo check --manifest-path src-tauri/Cargo.toml --lib --target x86_64-pc-windows-gnu --features marker-helper` | ✅ 退出码 0 |
| `pnpm check`（含 `check:capabilities`、`format:check`、`lint`、`check:i18n` 4839 键、`check-error-codes` 714 码、`tsc && vite build`） | ✅ 退出码 0 |
| `pnpm exec vitest run tests/antigravityMockContract.test.ts tests/antigravityPresetIntegration.test.tsx tests/antigravityResources.test.tsx tests/applyConfirmDialog.test.tsx tests/presetEditDialog.test.tsx tests/presetList.test.tsx` | ✅ `6/6` 文件通过，`67/67` 用例通过 |
| `git diff --check` | ✅ 退出码 0 |

---

## 三、剩余限制与后续事项

1. **实机与界面人工验收**：待原设计会话复审通过后，由用户按 [2026-12-16-antigravity-p1-manual-checklist.md](../../../docs/engineering/acceptance/2026-12-16-antigravity-p1-manual-checklist.md) 统一在 macOS/Windows 实机执行（全部 `☐` 保持未勾选）。
2. **基线与门禁约束**：macOS 正式 Skill 写入开关保持关闭；Windows 维持事件触发式受管复制；Plugin 保持只读接入；未扩展至 P2–P4，未修改 `docs/MASTER-PLAN.md`，未执行 git commit/push。
