# Antigravity P1 第三轮定向返工执行报告

- **执行日期**：2026-12-17
- **工作区与分支**：`<repo>`，分支 `docs/antigravity-integration-spec`，基线 `ffa43fcb`
- **任务书**：[2026-12-17-antigravity-p1-rework-round3.md](../plans/2026-12-17-antigravity-p1-rework-round3.md)
- **接手快照**：已保存接手时 `HEAD`、`git status --short --untracked-files=all` 及相关文件 SHA-256 摘要至临时目录（未提交、未推送、未合并、未修改 `docs/MASTER-PLAN.md`）。

---

## 1. G01–G09 逐项销账

| 编号 | 原问题映射 | 根因 | 生产入口与修复位置 | 新增回归用例 | 修前复现结果 | 修后结果 | 独立复审结论 | 剩余限制 |
|---|---|---|---|---|---|---|---|---|
| G01 | F1（阻断）暂存目录身份被二次认领 | `deploy_skill_engine_inner` 与 `migrate_skill_engine_inner` 在正式 `rename` 前重读 `fs_identity(&staging)` 并覆写 `antigravity_operation_identities`，导致同摘要不同身份的外部目录 B 被认领并部署 | `AG/deploy.rs`：`verify_staging_identity_before_place`（#313-344）、`deploy_skill_engine_inner`（#982）、`migrate_skill_engine_inner`（#1270） | `agy_r3_g01_first_deploy_rejects_swapped_same_digest_staging`、`agy_r3_g01_update_rejects_swapped_same_digest_staging_and_restores_old`、`agy_r3_g01_migrate_rejects_swapped_same_digest_staging_and_restores_old` | 3/3 失败（返回 `Ok(...)`，B 被置入目标并入账） | 3/3 通过（拒绝认领、B 保留、更新/迁移恢复旧目标、连续两次恢复不扩域） | 通过（0 遗留） | 无 |
| G02 | F1（高）隔离后删除前缺少内容复核 | `cleanup_verified_residue` 隔离移动后仅复核身份未复核内容摘要，且未持久化隔离记录，导致重入恢复时原槽位为空被误判清理成功 | `DAO`：`antigravity_residue_quarantine` 表及 CRUD（`dao/antigravity.rs`）；`AG/deploy.rs`：`verify_and_remove_quarantine`、`cleanup_verified_residue`（#414-560）及全部 9 处调用方 | `agy_r3_g02_inplace_modify_after_quarantine_preserves_same_id_dir_across_two_recoveries`、`agy_r3_g02_replaced_quarantine_dir_preserved_across_recoveries` | 2/2 失败（第 2 次恢复返回 `Ok(["...: undeploy committed; cleaned backup only"])` 并清掉日志） | 2/2 通过（原地修改同 ID 目录与替换目录在连续恢复后均保留且可定位，已提交撤销不复活旧技能） | 通过（0 遗留） | 无 |
| G03 | Manifest 安装绕过仓库更新及同步 | `install_resource_from_manifest` 无 `lock_skill_mutations`、未检未完成预设/启停批次、无 `ensure_repo_overwrite_allowed`、直接覆盖破坏旧包且不触发已分配同步 | `commands/manifest.rs`：`install_resource_from_manifest_with`、`stage_and_place_skill_dir`；`AG/actions.rs`：`canonical_skill_extension_id`、`ensure_skill_repo_mutation_ready`；`services/skill/mod.rs`；`src/lib/api/manifest.ts`、`ManifestInstallDialog.tsx` | `agy_r3_g03_manifest_update_syncs_assigned_and_blocks_preset_or_external_edit` | 失败（绕过预设/禁用快照保护，未触发同步且不遵守写门） | 通过（原子暂存替换、规范路径 ID、写门关闭不写宿主、允许写入端同步对应作用域、前端消费 `SyncReport` 并 `notifyAntigravityChanged`） | 初审报 Major #1 与 Minor #2；均已修复并复验通过 | Windows 实机同步行为待实机人工验收 |
| G04 | 卸载漏查禁用快照、预设基底以及读取失败 | `uninstall_resource` 仅按 `skill-<name>` 查活动部署且用 `.ok().flatten()` 吞错，漏查禁用快照、预设基底、未完成操作/预设/启停与 Manifest `id != name` | `commands/manifest.rs`：`uninstall_resource`、`check_uninstall_antigravity_guard`；`AG/actions.rs`：`check_antigravity_uninstall_references`（#1143-1233） | `agy_r3_g04_uninstall_checks_disabled_base_unfinished_manifest_id_and_db_errors` | 失败（禁用快照/基底/未完成引用及 DB 错误均被放行） | 通过（全引用面核验、强制不吞 DB 错误、`force=true` 不越权、全过程持 `lock_skill_mutations`） | 通过（0 遗留） | 无 |
| G05 | F2（中）源缺失且无部署记录时重复读取可能 panic | `Action::Disable` 在 `repo_source_state` 失败且 `rec` 为 `None` 时二次调用 `source_digest_of_repo(...).unwrap_err()`，若源在两次读取间恢复则 panic | `AG/actions.rs`：`Action::Disable`（#591-613） | `agy_r3_g05_disable_missing_source_without_deployment_does_not_reread_or_panic`（及重跑 `agy_actions_f2_*`） | 失败（触发 `unwrap_err()` panic） | 通过（单次读取完成分支，返回 `ANTIGRAVITY_REPO_SKILL_MISSING/UNREADABLE`，零 panic） | 通过（0 遗留） | 无 |
| G06 | F3（高）快照期间配置变化遗留 MCP 原始备份 | `apply_preset_engine_inner` 与 `ensure_base_mcp_snapshot` 先调 `snapshot_to_backup`/`snapshot_to_new_backup` 落盘后再比对摘要，不匹配时在白名单赋值前早退遗留 `mcp-original` | `MCP`：`snapshot_to_backup_checked`（`mcp/antigravity.rs:1137-1178`）；`AG/preset.rs`：`ensure_base_mcp_snapshot`、`apply_preset_engine_inner`（#2381-2449） | `agy_r3_g06_mcp_snapshot_changes_leave_no_backup_residue`（及重跑 `agy_preset_f3_*`、`agy_preset_f4_*`） | 失败（`run_dir` 遗留 `mcp-original`） | 通过（单次读取校验存在性与 SHA-256 匹配后才排他写备份，A→B / 无→有 / 有→无均零残留） | 通过（0 遗留） | 无 |
| G07 | F5（高）同页应用或恢复预设后 MCP 编辑锁不刷新 | `PresetList.tsx` 的 `doRestore` 与 `confirmApply` 仅失效 `ACTIVE_PRESETS_KEY`，未触发 `notifyAntigravityChanged()` | `src/components/presets/PresetList.tsx`（`doRestore`、`confirmApply`） | `tests/antigravityPresetIntegration.test.tsx`（2 用例） | 同页未通知 `AntigravityResources` 重拉 `list_antigravity_mcp` | 2/2 通过（应用 MCP 预设即时锁定、恢复默认即时解锁、纯 Skill 预设保持可编辑、仅预览/取消零多余刷新） | 通过（0 遗留） | 无 |
| G08 | F6（高）连续并发冲突信息被本地化覆盖 | `compensate_restore` 错误字符串经前端 `formatInvokeError` 被本地化为普通 stale/readback，且可沿普通 stale 流程误触发 rebase | `MCP`：`manual_recovery_error`、`compensate_restore`、`replace_existing_checked`；`src/lib/invokeError.ts`：`parseAntigravityMcpManualRecovery`；`AntigravityResources.tsx`；`locales/{zh,en}.json` | `agy_r3_g08_production_write_consecutive_conflict_returns_manual_recovery_code`、`tests/antigravityResources.test.tsx` 新增用例 | `write_config_with_hook` 返回 `ANTIGRAVITY_MCP_STALE_REVISION` 而非独立手工恢复码 | 通过（返回结构化 `ANTIGRAVITY_MCP_MANUAL_RECOVERY: target=... \| preserved=... \| reason=...`，不泄密，前端展示持久双路径提示且禁止 rebase 覆盖） | 通过（0 遗留） | 无 |
| G09 | F7（中）预览把删除 MCP 配置展示为停用 | `preview_apply_engine` 仅按 `m.exit` 输出 `"disable"` 并推入 `to_disable`，未区分 `McpOp::Remove` 与 `McpOp::Disable` | `AG/preset.rs`：`preview_apply_engine`（#1020-1048）；`ApplyConfirmDialog.tsx`；`locales/{zh,en}.json` | `agy_r3_g09_preview_distinguishes_mcp_remove_disable_and_keep`、`tests/applyConfirmDialog.test.tsx` 新增用例 | 失败（`Remove` 被标为 `disable` 且混入 `to_disable`） | 通过（`Remove` 标为 `[移除] → 移除配置` 且不入 `to_disable`，`Disable` 标为 `[停用] → 停用`，落盘行为一致） | 通过（0 遗留） | 无 |

---

## 2. 独立代码审查结论与后续修复

独立只读代码审查（`research` 代理）对 G01–G09 全部修改文件及未跟踪文件进行了逐项审计，结果如下：
1. **Major（1 项，已修复）**：`node scripts/check-error-codes.mjs` 初检报 `ANTIGRAVITY_DATABASE_READ_FAIL` 缺中英双语键、裸 `{e}` 碰撞及 `commands/manifest.rs` 未迁移错误串棘轮上升（1→5）。已在 `locales/{zh,en}.json` 补齐 `errors.antigravityDatabaseReadFail`，在 `actions.rs`/`manifest.rs` 规范化错误前缀与文案，复跑门禁 `690 码 / 690 键（legacy 5）` 通过。
2. **Minor（1 项，已修复）**：`src-tauri/src/services/skill/mod.rs:60` 同步 ID 集合使用了 `format!("skill-{name}")` 而非归一化后的 `ext_id`。已改为 `ids.insert(ext_id)`。
3. 其余 G01–G09 逻辑、文件所有权、数据保护、锁顺序（`lock_skill_mutations -> DB.lock`）与跨工具回归均通过审查。

---

## 3. 人工验收手册修订情况

已更新 [2026-12-16-antigravity-p1-manual-checklist.md](2026-12-16-antigravity-p1-manual-checklist.md)：
- Windows 清单新增 **W22**：覆盖 Manifest（`id != name`）更新与作用域同步、存在禁用快照/预设基底时的卸载拒绝、同页预设应用/恢复后 MCP 锁即时刷新、MCP 移除与恢复禁用预览区分。
- macOS 清单新增 **M15**：覆盖 macOS 写门下 Manifest 不绕过写入、存在基底/未完成恢复时的卸载拒绝、同页 MCP 锁刷新与移除/停用预览区分。
- 所有新增人工项保持未勾选（`☐`），故障注入类场景明确归属自动化回归，恢复步骤维持「先恢复默认预设再清理资源」。

---

## 4. 接手以来本轮实际改动文件

- **后端（Rust）**：
  - `src-tauri/src/database/dao/antigravity.rs`
  - `src-tauri/src/database/dao/extension.rs`
  - `src-tauri/src/database/mod.rs`
  - `src-tauri/src/services/manifest/store.rs`
  - `src-tauri/src/services/skill/mod.rs`
  - `src-tauri/src/services/mcp/antigravity.rs`
  - `src-tauri/src/services/resource/antigravity/deploy.rs`
  - `src-tauri/src/services/resource/antigravity/actions.rs`
  - `src-tauri/src/services/resource/antigravity/preset.rs`
  - `src-tauri/src/commands/manifest.rs`
- **前端（TypeScript / React / i18n）**：
  - `src/lib/api/manifest.ts`
  - `src/lib/invokeError.ts`
  - `src/components/resources/ManifestInstallDialog.tsx`
  - `src/components/resources/AntigravityResources.tsx`
  - `src/components/presets/PresetList.tsx`
  - `src/components/presets/ApplyConfirmDialog.tsx`
  - `src/i18n/locales/zh.json`
  - `src/i18n/locales/en.json`
- **测试与文档**：
  - `tests/antigravityPresetIntegration.test.tsx`（新增未跟踪）
  - `tests/antigravityResources.test.tsx`
  - `tests/applyConfirmDialog.test.tsx`
  - `docs/engineering/acceptance/2026-12-16-antigravity-p1-manual-checklist.md`
  - `docs/engineering/acceptance/2026-12-17-antigravity-p1-rework-round3.md`（本报告，新增未跟踪）

---

## 5. 全量回归与交叉编译结果

所有验证均在最终代码修改后执行并实测通过：

| 命令 | 结果 | 详情 / 警告 |
|---|---|---|
| `cargo test --manifest-path src-tauri/Cargo.toml --lib agy_` | **通过** | **204 passed, 0 failed**（含本轮新增 11 项 `agy_r3_*`） |
| `cargo test --manifest-path src-tauri/Cargo.toml --lib` | **通过** | **8035 passed, 0 failed, 47 ignored** |
| `cargo check --manifest-path src-tauri/Cargo.toml` | **通过** | 0 errors, 0 warnings |
| `cargo clippy --manifest-path src-tauri/Cargo.toml` | **通过** | 0 errors, 21 warnings（均为既有/非本轮新增） |
| `cargo check --manifest-path src-tauri/Cargo.toml --lib --target x86_64-pc-windows-gnu --features marker-helper` | **通过** | 0 errors, 3 warnings（均为既有） |
| `pnpm test` | **通过** | **414 files passed (414)**；**6667 passed, 5 skipped, 4 todo (6676)** |
| `pnpm check` | **通过** | `check:capabilities`、`format:check`、`lint`（0 errors, 20 warnings）、`check:i18n`、`check-error-codes`、`tsc && vite build` 全通过 |
| `pnpm check:i18n` | **通过** | 4806 keys aligned |
| `node scripts/check-error-codes.mjs` | **通过** | 690 codes / 690 keys（legacy 5） |
| `git diff --check` | **通过** | 无空白/冲突标记 |

**未执行项说明**：
- **Windows 实机运行与 macOS/Windows UI 人工验收**：`x86_64-pc-windows-gnu` 交叉编译通过但不能代替 Windows 实机运行；真实 Antigravity App / `agy` CLI 宿主与界面交互由用户依据人工验收手册执行，本轮未操作真实宿主配置或 Tuvis 账本。
