# Antigravity P1 第一轮返工执行报告

- 日期：2026-12-16
- 分支：`docs/antigravity-integration-spec`
- 当前 HEAD：`ffa43fcb`（本轮未创建 commit）
- 工作区：`<repo>`
- 任务依据：用户第一轮返工任务书 R1–R6；`docs/engineering/plans/2026-12-16-antigravity-p1.md`、`docs/engineering/specs/2026-12-15-antigravity-integration.md`、功能证据矩阵、P0-B 双端证据摘录、上一轮执行报告
- 平台：macOS 27.0.1 arm64（本轮只做隔离自动化验证，未启动真实 Antigravity App/CLI 做人工验收）
- 配套人工验收手册：`docs/engineering/acceptance/2026-12-16-antigravity-p1-manual-checklist.md`

> 口径声明：本报告严格区分「代码已实现」「自动化测试通过」「独立审查」与「用户人工实机验收」。自动化测试全部使用临时目录、内存 SQLite、注入 home/conn/测试写失败钩子；未读取或修改日常 Antigravity 配置、真实 Tuvis 账本、真实会话或凭据。macOS 正式 Skill 写入开关保持关闭；Windows 受管复制未在本机运行。

## 1. R1–R6 完成情况

| 返工项 | 状态 | 完成情况 |
| --- | --- | --- |
| R1 受管副本数据保护与异常恢复 | 已完成（代码 + 自动化回归） | 部署/迁移/撤销全部先持久化操作日志再动目录；记录新旧作用域、目标、源/目标摘要、备份、阶段与 revision；摘要读取失败/链接/未知归属保留现场；staging/backup 清理前核实 work_root 归属与摘要；撤销在同一事务删除部署、更新分配并提交操作状态；区分未提交/已提交恢复；恢复失败保留日志与现场可重试；重复恢复幂等。新增迁移日志、恢复全断点测试。 |
| R2 预设事务与工具启停一致性 | 已完成（代码 + 自动化回归） | 新增 `antigravity_base_deployments`（原作用域/目标/摘要/恢复备份）、`antigravity_preset_progress`（持久化步骤进度）、`antigravity_disabled_deployments`（工具禁用独立快照）；预设保存主体/条目/作用域同一 SQLite 事务且非法 scope 先拒绝；应用前统一预检，执行中每步记录进度，失败按逆序恢复；基底恢复重新部署缺失技能并还原原作用域，恢复未完成不销毁快照；工具禁用/启用按独立快照恢复原作用域，不硬编码 Shared；预览与执行复用同一差异计划。 |
| R3 部署状态回读与自动同步闭环 | 已完成（代码 + 自动化回归） | `deployment_state` 按源当前摘要、上次部署记录、目标实际摘要回读 `external_modified` / `pending_sync` / `deploy_missing` / `conflict` / `reload_required`；启动线程接入 `startup_check`（未完成事务恢复与差异报告）；资源刷新接入实际状态检查且普通重扫不重建；仓库更新触发同步并返回结构化 `SyncReport`（`install_skill`、`import_native_resources`、专用 import/sync 全链路）；项目目录改为后端登记 `antigravity_projects` 对象 + 前端目录选择登记，列表只接受 `projectId`。 |
| R4 MCP 配置保真与混合预设 | 已完成（代码 + 自动化回归） | MCP 写入前保留原始备份；Unix 使用原子交换（macOS `renamex_np(RENAME_SWAP)` / Linux `renameat2(RENAME_EXCHANGE)`）并在交换后核对被替换旧内容摘要，并发外部修改交换回去零覆盖；新建用原子不覆盖创建；只读/非法 JSON/BOM/根类型错误/读取错误不当空文件；回读失败仅在当前仍属本次写入时恢复原文件，否则保留外部现场与备份；只返回最小脱敏 DTO（不含 oauth/未知字段/env 真实值）；字段级编辑与占位拒绝；完成 Skill + MCP 混合预设预检、应用、持久化进度及统一逆序回滚/恢复；插件及未支持类型继续预检拒绝零写入。 |
| R5 前端资源操作与交互闭环 | 已完成（代码 + 自动化测试；视觉/交互待人工验收） | 共享分配二次确认弹窗，跨作用域迁移展示当前/目标作用域与影响宿主，取消零写入，操作中禁用重复点击；外部修改只提示并给「重新检查」，无强制覆盖入口；展示外改/待同步/双方冲突/部署缺失/需重载；MCP 新增、字段级编辑、启停、删除完整链路，区分已配置/已启用/连接未知，冲突保留草稿并刷新修订号提示重新核对；预设编辑/预览/应用/恢复均展示实际作用域（含恢复确认弹窗）；项目来源提供登记/选择入口；通用资源表过滤 Antigravity 列、专属面板去除同名受管目标重复行；中英文案同步。 |
| R6 全量回归、独立复审及交付 | 已完成（自动化回归通过、独立审查无阻断项；人工实机验收待用户执行） | 9 条 R6 命令全部通过：Antigravity 专项 182 passed，Rust 全量 8013 passed / 0 failed / 47 ignored，前端 413 文件 / 6661 passed / 0 failed；`cargo check` 0 warning / 0 error，`cargo clippy` 22 warning / 0 error，`pnpm check` 全通过，i18n 4785 键对齐，错误码 687/687，`git diff --check` 干净。最终独立审查结论为**无阻断项**（Blocker 0 / Major 0 / 2 Minor 非阻断）；完整执行与审查记录见 §4–§5。人工实机验收仍待用户按手册执行。 |

## 2. 上一轮 B1–B5 阻断问题逐项复核

> 按上一轮执行报告 §5 所列阻断/关键项归并复核（B1–B5 为上一轮阻断问题归并口径）：

| 编号 | 上一轮阻断问题 | 本轮处理与复核证据 |
| --- | --- | --- |
| B1 | 跨作用域迁移先移动旧目录而无持久化日志，失败/中断易丢现场，迁移同名新目标曾误删外部目录 | 迁移改走 `migrate_skill_engine`：预检新目标占用、先写 `migrate_prepared` 日志再移动旧目录；恢复支持旧目录移走后/删旧记录后/新目录落位未提交/外部替换/摘要失败；外部同名目标零覆盖保留；`agy_deploy_r1_*` 与 migration 测试通过 |
| B2 | 部署/撤销清理范围过大、过早删除恢复日志、恢复非幂等、撤销提交与账本事务不一致 | 所有清理仅在 work_root 且摘要匹配时执行；提交事务包含部署记录、分配、操作阶段；撤销事务包含删除部署、更新分配、提交阶段；外改/未知/读取失败保留日志与现场；重复恢复幂等测试通过 |
| B3 | Windows 目录名含冒号等非法字符，路径安全/平台兼容不足 | `fs_token` 生成无冒号安全片段用于所有 op/staging/backup；目标组件拒绝保留设备名/链接/非法路径；`agy_deploy_rejects_bad_names_and_links`、`fs_token_has_no_colon_or_invalid` 通过（Windows 实机仍待验收） |
| B4 | 预设嵌套 DB 全局锁死锁、基底快照缺完整部署信息、逆序恢复/作用域恢复不完整、混合预设缺失 | 新增连接版预设读取/写入、基底快照/工具禁用 DAO 并在持有连接内完成事务；完整基底部署记录 + 备份；持久化进度；失败逆序恢复 Skill/MCP；恢复原作用域与缺失技能；混合 MCP 预设应用/回滚/恢复测试通过 |
| B5 | MCP revision 竞争/读取错误当不存在/回读失败无恢复/脱敏与原文件恢复不足；状态字段恒 false、项目路径任意、前端无确认与 MCP 编辑 | 原子交换 + 备份 + 回读恢复 + 最小 DTO；状态回读修复；项目登记对象；前端确认/MCP 编辑/预设作用域/恢复确认测试通过；见 R1–R5 测试清单 |

## 3. 新增和修改文件

### 3.1 新增主要文件

- `src-tauri/src/services/resource/antigravity/deploy.rs`：操作日志、部署/迁移/撤销事务、幂等恢复。
- `src-tauri/src/services/resource/antigravity/actions.rs`：动作、状态矩阵、结构化 `SyncReport`、工具启停快照、启动/扫描报告、仓库来源状态。
- `src-tauri/src/services/resource/antigravity/preset.rs`：事务化基底/进度、混合预设、预检、逆序回滚、原作用域恢复、MCP 原文件恢复。
- `src-tauri/src/services/resource/antigravity/mod.rs`、`discovery.rs`、`ownership.rs`、`package.rs`：作用域/发现/状态字段/接受重复清理与受管复制。
- `src-tauri/src/services/mcp/antigravity.rs`：备份、原子交换/CAS、最小 DTO、字段编辑、只读/损坏保护、回读恢复与快照恢复 helper。
- `src-tauri/src/database/dao/antigravity.rs`：部署、操作日志、预设作用域、禁用快照、基底部署、预设进度、基底 MCP、项目登记 DAO。
- `src-tauri/src/commands/antigravity.rs`：专用 IPC、项目登记/列举、返回结构化同步报告、部署扫描。
- `src/components/resources/AntigravityResources.tsx`：独立资源面板、`ScopePicker`、确认/迁移弹窗、MCP 编辑/冲突草稿、项目选择、状态徽标。
- `src/lib/api/antigravity.ts`、`src/types/antigravity.ts`：前后端 API 与类型。
- `tests/antigravityResources.test.tsx`：R5 前端交互回归。
- `docs/engineering/acceptance/2026-12-16-antigravity-p1-rework.md`（本报告）。
- `docs/engineering/acceptance/2026-12-16-antigravity-p1-manual-checklist.md`（人工验收手册）。

### 3.2 本轮关键修改文件

- Rust：`database/schema.rs`（新表）、`database/dao/{preset.rs,mod.rs}`（事务化预设读写与连接版）、`commands/{preset.rs,skill.rs,resource.rs,antigravity.rs}`、`services/{skill/mod.rs,tool_settings.rs,resource/mod.rs}`、`lib.rs`（启动检查）。
- 前端：`PresetList.tsx`（恢复作用域确认）、`PresetPreviewDialog.tsx`（预览作用域）、`ResourceKindDialog.tsx`（过滤 Antigravity 通用列）、`ResourceByToolView.tsx`（项目参数）、`types/extension.ts`、`src/tauri-mock.ts`、`src/i18n/locales/{zh,en}.json`、`tests/antigravityResources.test.tsx`、`tests/presetList.test.tsx`。
- 手册：`docs/product/manual/{zh,en}/{09-resources,10-presets}.md` 同步返工后能力（混合 MCP 预设、MCP 最小 DTO/备份、项目登记、恢复确认、状态与结构化同步；删除“混合 MCP 未接线”等不实描述）。

## 4. 新增回归测试与实际自动化结果

### 4.1 新增/调整的关键回归覆盖

- R1（`deploy.rs`）：`agy_deploy_r1_after_old_dir_moved_restores_old_scope_and_ledger`、`agy_deploy_r1_after_old_record_deleted_restores_file_and_ledger`、`agy_deploy_r1_new_placed_uncommitted_restores_old_and_cleans_new`、`agy_deploy_r1_external_replacement_preserved_and_log_kept`、`agy_deploy_r1_unreadable_target_no_destructive_cleanup`、`agy_deploy_r1_undeploy_committed_before_cleanup_no_resurrection`、`agy_deploy_r1_recovery_is_idempotent`、`agy_deploy_migration_persists_log_before_move_and_commits_scope`。
- R2（`preset.rs`）：非法 scope 三表不变、应用 A→B 再恢复、仅 CLI→共享再恢复仅 CLI、A/B/C+MCP 中途失败逆序全回滚、SKILL 成功 MCP 失败回滚、无预设工具禁用/启用恢复原作用域、恢复期间外改保留现场与基底快照、基底缺失技能恢复、插件预设零写入、混合 MCP 恢复原文件。
- R3（`actions.rs`/`commands/antigravity.rs`/DAO）：状态矩阵与缺失目标、普通重扫不重建、仓库更新触发同步及结构化冲突、启动扫描实际恢复未完成操作、项目参数拒绝任意路径、项目登记 roundtrip。
- R4（`services/mcp/antigravity.rs`）：并发交换前后外部编辑保护、只读文件拒绝、回读失败恢复、字段编辑保真与最小 DTO、坏 JSON/BOM/根类型、原子创建/启停/删除。
- R5（`antigravityResources.test.tsx`/`presetList.test.tsx`）：确认/取消零 IPC、重复点击、迁移作用域确认、外改仅提示+重新检查、MCP 编辑字段/冲突保留草稿、项目对象选择、操作后刷新、恢复默认作用域确认、双视图通用列去重。

### 4.2 实际命令结果

以下为最终冻结工作区上的完整回归结果（隔离临时目录/内存 SQLite；未设置 `TUVIS_HOME`；未触碰真实 Antigravity/Tuvis 日常数据）：

| # | 命令 | 退出码 | 结果 | 说明 |
| --- | --- | --- | --- | --- |
| 1 | `cargo test --manifest-path src-tauri/Cargo.toml --lib agy_` | 0 | 182 passed / 0 failed / 0 ignored | Antigravity P1 专项（部署/迁移/恢复、预设、MCP、工具启停、动作/状态、前端相邻契约） |
| 2 | `cargo test --manifest-path src-tauri/Cargo.toml --lib` | 0 | 8013 passed / 0 failed / 47 ignored | 全量 Rust 单测；历史并行 flake（dsh_control 升级复位、scan_bus deadline）本轮未复现 |
| 3 | `cargo check --manifest-path src-tauri/Cargo.toml` | 0 | 0 error / 0 warning | 编译检查干净 |
| 4 | `cargo clippy --manifest-path src-tauri/Cargo.toml` | 0 | 0 error / 22 warnings | 项目标准 clippy（未使用 `--all-targets`，规避仓库既有未跟踪示例文件导致的无关编译失败）；warning 均为复杂类型/参数数量/风格类 |
| 5 | `pnpm test` | 0 | 413 files passed；6661 passed / 0 failed / 5 skipped / 4 todo | 含新增 `tests/antigravityMockContract.test.ts` |
| 6 | `pnpm check` | 0 | 通过 | format + lint + i18n + error codes + build 全过（仅 Vite chunk 大小提示） |
| 7 | `pnpm run check:i18n` | 0 | 通过（4785 键对齐） | — |
| 8 | `node scripts/check-error-codes.mjs` | 0 | 通过（687 码 / 687 errors 键，legacy 5） | — |
| 9 | `git diff --check` | 0 | 通过（无输出） | — |

补充：R6 期间曾出现两处非本轮改动导致的并行时序波动（Rust dsh 控制状态机用例、ApplyConfirmDialog 异步等待），已分别以隔离复跑与改为异步等待断言稳定；最终全量 9/9 通过。

## 5. 独立代码审查历史与修复结论

本轮返工由独立 code-reviewer 多轮只读审查，逐轮修复后重跑专项与全量回归。各轮阻断/重要/次要问题均已闭环，主要修复脉络如下：

1. **受管副本数据保护与异常恢复（R1）**：迁移/部署/撤销前持久化操作日志，staging 目标身份与部署账本同事务持久化；缺失前态专用撤销与提交前复核、必须存在前态约束、备份身份前后校验；部署、迁移、更新、普通撤销、工具禁用/启用回滚及恢复路径统一核对持久身份（`v2:unix`/`v2:win` 卷+文件 ID；身份缺失/旧格式/读取失败保守拒绝）；首次基底快照/运行目录清理按记录路径与摘要核实，未跟踪及摘要不符现场保留并报告。
2. **预设事务与工具启停（R2）**：预览修订绑定应用/恢复确认并覆盖待停用目标前态、MCP 修订与未完成批次；持久化步骤进度与逆序回滚；全 NoOp MCP 不残留运行备份；基底 MCP 备份唯一槽位原子不覆盖创建；预设切换退出旧接管 MCP 项并转移所有权；启用动作身份覆盖 `prepared`/`applied` 续办与最终提交检查；禁用回滚区分本批次重建项与未触碰项；清理残留以独立告警返回。
3. **状态回读、同步与前端（R3/R5）**：事件同步仅处理本次变更技能，重扫纯检查；双方冲突优先分类；同摘要身份替换与身份不可核验均 fail-closed 报告冲突且阻止同步假成功；项目刷新与部署检查使用独立序号，检查恢复后回读最新全局 MCP；迁移确认双向展示 App/CLI 影响；外改/冲突/缺失目标关闭分配与迁移入口；MCP 字段编辑保真、草稿冲突保留与过期重确认；中英文文档/文案/mock 契约同步。
4. **MCP 与混合预设（R4）**：原子交换/备份/回读补偿、只读/损坏拒绝、最小脱敏 DTO、字段保真与删改语义、混合预设预检/统一回滚/恢复。

### 最终独立签署审查记录

- 最终结论：**无阻断项（Blocker 0 / Major 0 / Minor 2）**，代码审查层面可合入；R1–R6 代码与自动化证据通过本轮复审。
- 已复核的收尾项：`undeploy_skill_require_present` 合并为单次前态判定（消除存在性两次判断之间的降级窗口）；身份不可核验状态与报告说明独立分类；`cargo check` dead_code warning 消除；测试覆盖与实际行为一致。
- 保留的 2 项非阻断 Minor（不改变拒绝覆盖与数据保护行为，留待后续清理）：
  1. 目标摘要读取失败（非目录/链接/读取错误）时的冲突报告仍沿用双方变化措辞；状态仍为冲突且拒绝写入。
  2. 交付文档统计随最终复跑同步（本报告已完成同步）。
- 审查确认：`docs/MASTER-PLAN.md` 未改动；macOS 正式 Skill 写入门保持关闭；未发现删除测试或降低断言；人工实机验收未执行且不能由自动化替代。

## 6. 未完成事项、跨平台待验与需用户确认

### 6.1 未完成（明确未做实机验收）

- 真实 Antigravity App / `agy` CLI 端到端人工验收（资源页面、真实调用/重载/重启、真实 MCP 连接、预设恢复）未执行——见人工验收手册 W01–W21 / M01–M14，全部待用户执行并保持未勾选。
- Windows 未在本机运行；事件触发式受管复制、Windows 目录/权限/原子替换/独立安装识别仅通过代码与隔离测试验证，未做 Windows 实机验证。
- Gemini CLI 共存未验证（本机未安装，不宣称第三工具隔离）。
- macOS 正式 Skill 写入仍按现有裁决关闭；M14 需用户另行裁决开放写入后再做实机验收。
- 真实宿主插件规则/Agent/Hook 生命周期、MCP 真实连接与热加载未做端到端验证。

### 6.2 需用户确认/裁决

1. macOS Skill 写入策略是否确定为受管复制并开放正式入口（当前保持关闭）。
2. 是否安排 Windows 实机验收与 macOS M14 隔离真实宿主验收（需用户在场登录/开窗操作）。
3. 是否存在需要补充的产品级人工接管/恢复入口（当前外改/冲突仅保留现场、安全提示与重新检查，不提供强制覆盖）。

## 7. Git 与文档状态

- 当前分支：`docs/antigravity-integration-spec`
- 当前 HEAD：`ffa43fcb`；本轮未提交、未推送、未合并主分支、未修改 `docs/MASTER-PLAN.md`、未操作 GitHub Issue。
- Git 工作区统计：`git diff --shortstat` 为 58 files changed, 2482 insertions(+), 147 deletions(-)；另有本轮新增 Antigravity 实现/测试/证据与交付文档为未跟踪文件（未纳入提交）。`docs/MASTER-PLAN.md` 无改动，未创建 commit、未 push、未合并 main、未操作 GitHub Issue。
- 本次最终全量回归期间工作区无业务代码并发修改（仅手册文档更新，已复核不受测试影响）。
- 配套人工验收手册：`docs/engineering/acceptance/2026-12-16-antigravity-p1-manual-checklist.md`（全部项目未勾选，交由用户人工验收）。
