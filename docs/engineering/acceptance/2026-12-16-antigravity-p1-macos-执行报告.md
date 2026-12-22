# Antigravity P1 资源管理执行报告（macOS 实施轮）

- 日期：2026-12-16
- 分支：`docs/antigravity-integration-spec`
- 当前 HEAD：`ffa43fcb`（未提交本次改动）
- 工作区：`<repo>`
- 任务计划：`docs/engineering/plans/2026-12-16-antigravity-p1.md`
- 规格：`docs/engineering/specs/2026-12-15-antigravity-integration.md`
- 证据矩阵：`docs/engineering/evidence/antigravity/功能证据矩阵.md`
- 平台：macOS 27.0.1 arm64

> 结论口径：本报告严格区分「代码已实现」「自动化测试已通过」「本机真实宿主已验收」与「未验证」。本轮只完成代码实现、自动化测试与静态/隔离引擎验证；没有启动真实 Antigravity App 或 `agy` 进行 P1 资源页真机验收。macOS 正式 Skill 写入按已定方向保持关闭。

## 1. T1–T9 逐项完成情况

| 任务 | 状态 | 具体完成情况 |
| --- | --- | --- |
| T1 注册 Antigravity 工具族并封住通用误写入口 | 已完成（代码 + 自动化测试） | 新增 `adapter/antigravity.rs`，注册 `AgentType::Antigravity` / `TOOL_IDS` / `adapter_by_id`，`name()` 为 `Antigravity`；App 与 CLI 安装状态独立识别；`find_processes` 返回空、`hook_supported=false`、`primary_skill_dir` / `skill_dirs` / `mcp_config_path` / `plugin_dirs` 不暴露通用写入目标；`wakeup_coverage` 按未覆盖登记。通用 resource / mcp / plugin / skill / uninstall/manifest 写入口对 `antigravity` 拒绝，绕过路径返回 `ANTIGRAVITY_DEDICATED_IPC`。前后端工具映射/图标/i18n 已补齐（不自动加入看板空筛选清单）。 |
| T2 发现、作用域与所有权边界 | 已完成（代码 + 自动化测试） | 新增 `services/resource/antigravity/discovery.rs`、`mod.rs`：`Scope::{Shared,CliOnly}`，serde camelCase 且拒绝 `appOnly`；只读扫描共享、CLI 专属、`.agents/skills`、旧 `.gemini/skills`、兼容 MCP 线索、插件、rules、agents、hooks 与用户显式选择项目 `.agents`；同实体合并来源，同名异实体保留并标冲突；断链不导致整页失败；扫描不创建 `.gemini` 或写盘。发现结果对规则/Agent/Hook 清空 path 只返回来源与名称，Skill/MCP 保留稳定 ID/路径/状态。 |
| T3 持久化部署归属与冲突判定 | 已完成（代码 + 自动化测试） | `schema.rs` 新增幂等表 `antigravity_deployments`、`antigravity_operations`、`antigravity_preset_scopes`；`database/dao/antigravity.rs` 实现部署/操作/预设作用域 CRUD；`ownership::classify` 按 `(Vacant, Conflict, Owned, Missing)` 规则测试通过；目标校验拒绝链接与大小写冲突。 |
| T4 整包部署与失败恢复 | 已完成（代码 + 隔离测试，未做真实宿主） | `package.rs` 实现整包摘要（规范相对路径、类型、路径/文件长度、内容、执行位）及无链接/重解析点/特殊文件/大小写冲突拒绝；`deploy.rs` 实现受管复制、备份切换、目标外改保留、恢复日志、未提交回滚、已提交清残余；`undeploy_skill` 有独立恢复日志；迁移前先核对新作用域占用，拒绝覆盖外部同名目录，并新增对应测试；目录代名改为无冒号稳定 `fs_token`（兼容 Windows）。 |
| T5 导入、分配、显式更新与撤销 | 部分完成（代码 + 隔离测试） | `actions.rs` 实现 `Action::{Import,Assign,Sync,Disable}`、serde 拒绝未知字段/路径/缺 scope、revision 校验、仓库导入、作用域部署/迁移、显式同步、撤销；通用同步入口跳过 Antigravity，仓库更新入口调用已分配项同步；工具开关与专用写入门已接入。剩余未完成：项目请愿只通过显式 `projectPath` 读取而非后端登记项目对象解析；预设混合 MCP/Plugin 组合未接线且明确拒绝；仓库更新仅对已分配项触发，失败以告警而非页面结构化回执。 |
| T6 预设的作用域与恢复 | 部分完成（代码 + 自动化测试） | 实现 `resolve_scope(requested, current)` 及 `agy_preset` 断言；预设保存/更新接口增加 `antigravityScopes` 并落表（同事务写入由独立步骤完成），查询回填作用域；前端编辑弹窗支持唯一 `ScopePicker`、缺 scope 禁止保存、提交 `antigravityScopes`，确认弹窗展示范围；应用预览输出 `antigravityScopes`；恢复默认按基底快照差集撤销、保存基底快照并有恰好存在的部署清理。剩余缺口：专用路径未完整复用原预设的逆序恢复/逐项进度日志；混合 MCP/Plugin 组合未接线；导入弹窗未覆盖所有可部署来源；旧预设缺 scope 时仅前端选择，后端未在统一预设保存入口校验空映射。 |
| T7 全局 MCP 保真管理 | 部分完成（代码 + 自动化测试） | `services/mcp/antigravity.rs` 实现 `config_path`、`set_enabled`（禁用 `disabled:true`、启用仅移除键）、保真 `EditPatch` / `McpOp`、创建/编辑/启用/禁用/删除、BOM/根类型/非法 JSON/非对象段拒绝、外部 revision 校验、同目录临时文件无 BOM 写、文件锁、回读、脱敏递归视图；`change_antigravity_mcp` 注册并受工具启用门保护；前端 MCP 列表/新增/启停/删除已接通。未完成/未验证：前端没有字段级编辑入口；HTTP OAuth 真实连接、宿主重启加载与项目/插件同名覆盖未在真实宿主验收；返回对象仍可能含非敏感 URL 等原始字段（仅敏感键脱敏）；写后替换无旧文件可恢复副本（按 CAS + 拒绝写入实现，未做备份墓碑）。 |
| T8 资源双视图、预设确认及双语 | 部分完成（代码 + 自动化测试） | 新增 `AntigravityResources.tsx`、`lib/api/antigravity.ts`、`types/antigravity.ts`；双视图（按工具/按资源）均挂载 Antigravity 独立面板，共用后端返回值与刷新；`ScopePicker` 仅提供共享 / 仅 CLI、关闭写入禁用、不提供仅 App；显示 App/CLI 独立安装、来源冲突、受管、外部修改、待同步、只读来源、MCP 状态；编辑弹窗与确认弹窗双语键补齐；设置页显示 App/CLI 独立安装状态；`tests/antigravityResources.test.tsx` 7 项、预设弹窗 2 项扩展通过；`zh/en` i18n 键对齐 4721 键通过。未完成：共享分配前无独立二次确认弹窗（按钮直发 IPC，仅预设确认弹窗展示作用域）；MCP 编辑、项目选择器、其他来源 MCP 展示仍需补；真实 App/CLI 宿主验收未做。 |
| T9 验收与独立上线 | 部分完成 | 已执行专项与全量自动化检查、独立代码审查、修复阻断项并回归。未执行真实 App/CLI 双端实际调用/重启/预设恢复验收；Windows 未运行；Gemini CLI 未安装；未勾选 #225、未提交 Git、未操作 GitHub Issue。 |

## 2. 实际修改文件与关键实现

### 新增文件

- `src-tauri/src/adapter/antigravity.rs`：工具族适配器、App/CLI 独立安装识别（可注入 home/PATH 纯测试核）。
- `src-tauri/src/commands/antigravity.rs`：专用 IPC：`list_antigravity_resources`、`change_antigravity_skill`、`list_antigravity_mcp`、`change_antigravity_mcp`、`check_antigravity_deployments`、`list_antigravity_preset_scopes`。
- `src-tauri/src/database/dao/antigravity.rs`：部署、操作恢复日志、预设作用域 DAO。
- `src-tauri/src/services/resource/antigravity/mod.rs`：`Scope`、稳定 ID/文件安全 `fs_token`、文件摘要、来源类型、写入门、列表组装。
- `src-tauri/src/services/resource/antigravity/discovery.rs`：只读多来源发现、实体合并、冲突标记、路径安全。
- `src-tauri/src/services/resource/antigravity/ownership.rs`：所有权分类与目标链接校验。
- `src-tauri/src/services/resource/antigravity/package.rs`：整包摘要、安全复制、大小写/链接/特殊文件拒绝。
- `src-tauri/src/services/resource/antigravity/deploy.rs`：受管复制、备份切换、断点恢复、撤销日志、目标外改保留。
- `src-tauri/src/services/resource/antigravity/actions.rs`：导入/分配/同步/撤销、revision、作用域迁移回滚、仓库更新同步、工具禁用重建。
- `src-tauri/src/services/resource/antigravity/preset.rs`：预设作用域解析/持久化、预览、应用、基底快照差集恢复。
- `src-tauri/src/services/mcp/antigravity.rs`：全局 MCP 保真文件管理、脱敏读取、文件锁、原子写与回读。
- `src/components/resources/AntigravityResources.tsx`：独立资源面板与 `ScopePicker`。
- `src/lib/api/antigravity.ts`、`src/types/antigravity.ts`：前后端 API 与类型。
- `tests/antigravityResources.test.tsx`：Antigravity 前端资源视图与作用域选择器测试。

### 修改文件（关键）

- Rust：`adapter/mod.rs`、`adapter/wakeup_coverage.rs`、`session/model.rs`、`database/schema.rs`、`database/dao/{mod,archive,preset,base_snapshot}.rs`、`commands/{mod,resource,mcp,preset,settings,skill,plugin,manifest}.rs`、`services/{mod,preset/mod,skill/mod,plugin/mod,resource/mod,tool_settings,mcp/mod}.rs`、`lib.rs`。
- 前端：`components/resources/{ResourceByToolView,ResourceByKindView,ImportDialog}.tsx`、`components/presets/{PresetEditDialog,ApplyConfirmDialog,PresetList}.tsx`、`pages/settings.tsx`、`lib/agentBadge.tsx`、`lib/api/preset.ts`、`lib/query/queries/tools.ts`、`mobile/board-logic.ts`、`components/icons/BrandIcons.tsx`、`types/{session,extension,preset}.ts`、`tauri-mock.ts`、`i18n/locales/{zh,en}.json`。
- 测试：`tests/{antigravityResources,presetEditDialog,applyConfirmDialog,presetList}.test.tsx`、`tests/mobile/board-logic.test.ts`。
- 文档：`docs/product/manual/{zh,en}/{09-resources,10-presets}.md` 增补 Antigravity 资源、作用域、受管复制、MCP 与预设限制说明；新增本报告。
- 说明：工作区原有的其他未跟踪探测/历史文件未纳入本次改动；`AGENTS.md` 及两个旧 probe SKILL 文件的既有修改不是本轮新增内容。

## 3. R01–R10 功能点实现与验收结果

| ID · 用户能力 | 代码实现 | 自动化/隔离验证 | 本机真实 App/CLI 验证 | 当前结论 |
| --- | --- | --- | --- | --- |
| R01 共享 Skill | 已实现 `Scope::Shared` → `~/.gemini/config/skills`；整包复制、摘要/归属/revision；`list_resources` 展示共享来源 | `agy_discovery` 作用域/空目录无写入、`agy_actions` serde/迁移、`agy_deploy` 复制更新通过 | 未执行；macOS 正式写入关闭 | 部分（代码+测试；未验收） |
| R02 仅 CLI | 已实现 `Scope::CliOnly` → `~/.gemini/antigravity-cli/skills`，独立于共享 | 作用域目录断言、迁移新目标占用拒绝通过 | 未执行 | 部分 |
| R03 仅 App | 不提供 `appOnly`；serde 转 `Scope` 拒绝；UI 不渲染“仅 App” | `agy_discovery_scope_dirs_and_no_app_only`、`ScopePicker` 测试通过 | 不适用（明确禁用） | 已按禁用要求实现 |
| R04 同名与真实来源 | discovery 按规范实体合并、同名异实体并列 conflict；调用框架/清单只读线索 | 发现合并/冲突/同名异实体测试通过 | 真实 App/CLI 实际命中未测 | 部分 |
| R05 目录链接激活 | Antigravity 不沿用 multilink；macOS 写入关闭；Windows 使用受管复制引擎；不把链接作为分发路径 | 复制/摘要/排查测试通过；macOS 写入门测试通过 | 未执行 Windows/真实 App/CLI；真实 Mac 写入门保持关闭 | 部分（链接路径未开放） |
| R06 清单选配 | 只读列出 `skills.json` 兼容来源/来源标签，扫描不写清单，不自动改 manifest | discovery 无写盘测试通过；不含自动清单改写代码 | 未读真实清单验证 | 部分（只读发现） |
| R07 受管复制与预设恢复 | 部署表/归属分类/外部占用保留/备份恢复/撤销日志/预设作用域与基底快照差异恢复已实现；失败有一项关键场景显式拒绝 | 36 个 `agy_` Rust 测试通过（含迁移外部占用、恢复、撤销、预设作用域）；`agy_preset` 全部通过 | 未做真机；macOS 正式 Skill 写入保持关闭；Windows 未运行 | 部分（macOS 写入未放行） |
| R08 MCP 配置增删改启停 | 全局 `mcp_config.json` 保真 `disabled` 启停、创建/编辑/删除、revision/CAS、BOM/损坏拒绝、递归脱敏、原子写回读 | `agy_mcp` 7 项测试通过；新增/启停/禁用/删除/外部修改/占位拒绝/嵌套 oauth 脱敏均通过 | 真实 Antigravity MCP 加载/重启未测 | 部分（文件契约已验证） |
| R09 MCP 项目覆盖、连接与刷新 | 发现列出项目/插件来源与原配置只读；全局编辑不跨文件覆盖同名；不声明连接；一次读取快照保证 revision 与内容同源 | discovery/read_snapshot 与 MCP 测试通过 | 未在真实宿主验证项目同名、连接与热加载 | 未完成真实宿主验收 |
| R10 插件、规则、自定义 Agent | discovery 只读列出来源；规则/Agent/Hook/插件贡献只读标来源；不提供启停编辑 | discovery 测试通过；UI 只读区展示测试通过 | 未对真实插件/规则/Agent 做文件生命周期验证 | 部分（只读发现） |

## 4. 测试命令、通过数量、失败与真实环境验证

### 4.1 已通过

| 命令 | 结果 |
| --- | --- |
| `cargo test --manifest-path src-tauri/Cargo.toml --lib agy_` | **36 passed / 0 failed**（隔离根/内存 SQLite/引擎测试） |
| `cargo test --manifest-path src-tauri/Cargo.toml --lib` | **7866 passed / 0 failed / 47 ignored**（全量 Rust lib，耗时约 292s） |
| `pnpm test` / `pnpm exec vitest run` | **412 files passed / 6645 tests passed / 0 failed / 5 skipped / 4 todo** |
| 项目检查 `pnpm check` | 通过：capabilities 同步、Prettier、ESLint、i18n、error-code、`tsc` + Vite build |
| `pnpm run check:i18n` | 通过：4719 键对齐（后续新增 scope 状态键后复核为 4721 键） |
| `node scripts/check-error-codes.mjs` | 通过：681 码 / 681 errors 键 |
| `pnpm exec tsc --noEmit` | 通过（0 错误） |
| `cargo check --manifest-path src-tauri/Cargo.toml` | 通过（仅既有未使用警告，无编译错误） |
| 定向前端测试（`antigravityResources`、`presetEditDialog`、`applyConfirmDialog`、`presetList`、`resourceByToolView`、`resourceByKindView`、`healthCheckCard`、`toolManagement`、`toolLabelParity`、`toolFilterChips`、`agentBadge`、`toolIcon`、`displayChineseScan`） | 13 文件 / 71 tests 通过；最终三文件复跑 20 tests 通过 |

历史失败与修复记录：

- 初次前端测试因缺少 `fake-indexeddb` 依赖无法启动：通过 `pnpm install --frozen-lockfile` 补齐依赖后通过。
- 初次 `AntigravityResources` 组件对 `mcp.servers` 空值崩溃：已修复可选链并补健壮默认状态，专项通过。
- `displayChineseScan.test.ts` 曾检出 `PresetEditDialog` 硬编码中文 `Antigravity 作用域`：已迁移到 `resources.antigravity.scopeSection` 双语键并通过。
- `agy_mcp_redacts_nested_oauth_fields` 初始断言与实现形式不一致：实现改为递归脱敏后测试通过。
- 全量测试早前一轮出现 1 项 `presetList` 测试与另一无关 `SessionDetailCodex` 波动；随后 `pnpm test` 全量复跑 **412 files / 6645 tests 全绿**；`presetList.test.tsx` 单独复跑稳定通过，按既有记录为时序波动，不改成产品缺陷。

### 4.2 真实环境验证（未完成）

- **未启动真实 Antigravity App 或 `agy` TUI 做 P1 资源页验收**：未验证真实共享/仅 CLI 目录被 App/CLI 实际加载、重启/热加载时序、`/skills reload` 结果、真实项目/插件来源展示或真实 MCP 连接。
- **未验证 Windows**：受管复制引擎只在 macOS 临时目录与内存 SQLite 上测试；Windows 路径大小写、实际 `.cmd`/可执行布局与真实宿主未运行。
- **未验证 Gemini CLI 共存**（本机未安装，不宣称第三工具隔离）。
- **macOS 正式 Skill 写入保持关闭**：`skill_write_enabled()` 在 macOS 返回 `false`；正式入口在写入前拒绝。隔离测试通过专用引擎与内存库验证复制/恢复逻辑，不构成 macOS 正式分配的验收。
- **测试隔离声明**：本轮全部自动化测试使用 `tempfile` 临时根、内存 SQLite 或 Vitest/jsdom mock；未读取或改写日常 Antigravity 配置、真实 `~/.tuvis` 数据库、用户会话或凭据。未在真实日常资源目录执行任何分配/删除/预设恢复。

## 5. 代码审查发现与修复情况

已派发独立 `code-reviewer` 与 `test-runner`：

### 已修复的关键项

1. **迁移同名新作用域误删外部目录（Critical）**：迁移先检查新范围目标是否已存在/为链接，存在时零写入拒绝；回滚只清理摘要可证明属于本次源包的目录，并报告恢复失败保留备份。新增 `agy_actions_migration_preserves_external_same_name_in_new_scope` 通过。
2. **Windows 目录名带冒号（Critical）**：引入 `fs_token` 生成文件系统安全名（去冒号、仅 ASCII 字母数字/下划线/连字符）用于 `agop`、迁移备份、撤销 op 等；新增 `fs_token_has_no_colon_or_invalid`。
3. **预设嵌套获取 DB 全局锁死锁（Critical）**：新增 `base_snapshot` 连接版快照 DAO，预设应用/恢复在同连接完成并避免持锁调用再次加锁的 API。
4. **部署清理范围过大/提前删恢复日志（Critical）**：部署成功仅清摘要匹配的备份并清理自身 staging/backup 空目录，不删除共享父根；提交阶段写入 `committed`，恢复按摘要核验；操作日志在清理后删除；`undeploy_skill` 增加独立恢复日志和摘要校验。
5. **恢复期间回滚与外部目标**：恢复只在目标摘要匹配时移动/清理，外部替换保留双方；已提交只清理自有残余；部署摘要错误时改将目标退回 staging 后恢复旧版。
6. **专用写入/恢复未统一受工具启用门（Important）**：`change_antigravity_skill`、`change_antigravity_mcp` 加 `ensure_tool_enabled("antigravity")`；`check_antigravity_deployments` 在工具禁用或 macOS 写入门关闭时不执行恢复写入，改为报告待处理日志。
7. **MCP 读取 revision 与内容不同源/读取错误被当缺失（Important）**：新增 `read_snapshot` 从同一份字节生成解析、脱敏视图和 revision；`read_revision_result` 区分 NotFound 与其他 IO 错误；写入使用固定锁文件路径且保留敏感字段递归脱敏；`list_antigravity_mcp` 改用快照返回值。
8. **预设作用域回填/传递缺口（Important）**：DAO 的 `get_preset`/`list_presets` 回填 `antigravity_scopes`；前端新建/编辑弹窗选择 scope 并提交 `antigravityScopes`，缺 scope 禁用保存；仅 Antigravity 选中项才发送，不影响普通预设参数；确认弹窗展示作用域。
9. **项目路径与导入校核**：`register_project_sources` 记录用户显式提供项目路径对应的发现 ID/来源；`import` 可复核缓存项目入口，仍禁止前端提交任意目标路径。
10. **预设恢复粒度**：应用前捕获基底快照（已部署项），按差集停用非预设项；失败时逆序撤销本次新应用项，不回滚其他基底；恢复只按快照差集删除新增部署，不无差别撤销所有既有部署；销毁快照；修复预设作用域查询回填。

### 仍未完全处理/保留的审查意见

- 前端共享分配仍为按钮直发 IPC（无独立二次确认和取消流程）；确认弹窗仅覆盖预设应用场景。
- MCP 前端缺少字段级编辑入口（后端 `Edit` 已实现并测试）；MCP 返回视图会暴露非敏感 URL/未知字段（仅敏感键递归脱敏），与“最小字段 DTO”存在差距。
- Antigravity 预设应用仍要求分离作用域保存 API，尚未把作用域映射与预设主体写入合并成单一 SQLite 事务；混合 MCP/Plugin 预设明确拒绝，不自动执行。
- 仓库更新触发同步目前为安装/导入后遍历已分配项并仅日志告警冲突；前端无结构化“已更新未同步”回执，只通过发现结果 `pending_sync` 展示。
- 预设基底恢复对本次差集停用项的重新部署没有完整恢复旧 scope 日志，属于部分实现（已用快照保护非新增部署不被误删，但复杂中途失败仍需人工核对）。
- `antigravity` 旧通用 `list_tool_resources`/`list_ssot_resources`/预设统一列表仍可能产生通用区域展示；已禁止其通用写入与清理，前端独立面板已接管主要显示。
- 安装检测测试未在真实 App/CLI 安装状态组合下运行；应用路径探测依赖系统固定安装位置，未做平台全量目录矩阵。

## 6. 与原 Spec / 执行计划的偏差及原因

1. **macOS Skill 写入保持关闭**：按 Spec「macOS 修订」和用户已确认方向，不开放正式分配/同步/撤销与含 Skill 预设写入；仅开放只读发现与全局 MCP 文件管理。本机隔离测试直接调用底层引擎验证复制/恢复，不代表正式入口开放。
2. **Scope 与来源字段**：实现采用 `Scope::{Shared, CliOnly}`，未提供 `appOnly`；来源类型扩展为 skill/mcp/plugin/rule/agent/hook。计划允许对只读项仅发现，未实现规则/Agent/Hook 的写操作。
3. **预设作用域持久化**：新增独立 `antigravity_preset_scopes` 表并在创建/更新命令分步写入；未采用计划建议在预设主体同一事务内完整编排（存在部分写入风险，已在第 5 节列为未完成项）。
4. **MCP 编辑**：后端实现 `create/edit/enable/disable/remove` 与字段补丁合并；前端仅实现新增/启停/删除，缺少编辑界面，故 R08 只能标注部分。
5. **项目来源**：当前实现支持通过专用 `list_antigravity_resources(args.projectPath)` 显式选择单个项目读取并缓存入口；尚未接入后端“已登记项目对象”选择器，未遍历全部项目。
6. **预设混合 MCP/Plugin**：计划提到任务 6 依赖任务 7 混合预设，但本轮为保持安全边界与可验证性，应用前直接拒绝混合项并零写入，留待后续统一事务接线。
7. **前端确认流程**：确认弹窗展示预设的 Antigravity 作用域；独立资源面板的共享/仅 CLI 按钮直接调用 `change_antigravity_skill`，未做二次确认弹窗，需后续补交互。
8. **工具族数量**：`TOOL_IDS` 由 8 增至 9，`AgentType` 与前端 `AgentType`/移动标签/图标/颜色表同步新增 `antigravity`；未将 Antigravity 加入看板筛选 chips（避免无会话时空筛选入口），9 值穷尽测试同步更新。

## 7. 未完成事项、跨平台待验项与需用户裁决

### 未完成事项

- 真实 Antigravity App 2.41.1 与 `agy` 1.5.31 对 Tuvis P1 资源管理的端到端实机验收（列表来源、分配、更新、撤销、重启/加载、MCP 连接/重载）。
- Windows 实机受管复制路径验收（路径大小写/保留名/权限/进程原子替换）。
- Gemini CLI 共存验证（本机未安装）。
- 前端 MCP 字段级编辑入口、共享分配确认/取消流程、项目选择器、其他来源 MCP 展示。
- 预设主体与 `antigravityScopes` 单事务写入；失败逆序恢复完整进度日志；跨作用域迁移的完整人工确认 UI。
- MCP 配置损坏/并发/只读/中断下的真实宿主文件系统反例（当前仅内存/临时文件单测）。
- 矩阵回填 #225：本轮未操作 GitHub Issue，未勾选任何条目。

### 跨平台待验项

- Windows：真实 `agy` 与 App 独立安装识别、受管整包复制到共享/仅 CLI、路径含空格/中文、目标占用/外改/中断恢复、MCP 无 BOM UTF-8 写与并发锁。
- macOS：是否开放 Skill 写入待用户裁决；若开放，需在隔离真实 App/CLI 环境复验受管复制与作用域切换；若坚持符号链接，需按 Spec 另行完成整链实际调用证据（P0-B 已显示多跳链接读取失败）。
- 两平台项目/插件同名 MCP、宿主重启加载、规则/Agent/Hook 生命周期均未验证。

### 需要用户裁决

1. **macOS Skill 默认分发策略**：P0-B 已证多层符号链接实际读相对资源失败；建议复用 Windows 受管复制，但用户尚未裁决。目前按任务书保持 macOS 正式 Skill 写入关闭。
2. **预设混合 MCP/Plugin 组合**：是否要求在 P1 末补齐与全局 MCP 事务联动后再开放，还是继续零写入拒绝并作为后续增量。
3. **外部同名/外改的呈现与人工处置入口**：当前保留现场、标记冲突并拒绝覆盖，是否需要专用人工“接管/恢复备份”流程。
4. **是否允许在隔离根对真实 App/CLI 进行 P1 双端实际调用与重启验收**（需另行安排登录、打开窗口、操作宿主）。

## 8. 当前分支、Git diff 统计与已有提交记录

- 当前分支：`docs/antigravity-integration-spec`
- 当前 HEAD：`ffa43fcb`（Merge pull request #221）
- 本次未创建 commit；未推送；未修改 `docs/MASTER-PLAN.md`；未操作 GitHub Issue。
- 已跟踪文件 diff（不含本次新增未跟踪源文件）：**53 files changed, 1067 insertions(+), 81 deletions(-)**。
- 新增未跟踪实现文件（共 15 个主要文件，约 5169 行，含测试）：适配器、专用 commands/dao/mcp/resource-antigravity 模块、前端组件/API/types 与 `tests/antigravityResources.test.tsx`。
- 工作区还包含任务前已存在的其他未跟踪探测/验收文档与本轮新增验收报告；这些不是本轮实现代码。

## 9. 最终验证摘要

- **代码已实现**：T1–T8 均有对应 Rust/前端实现；T9 仅完成自动化检查与审查修复，未完成真机验收。
- **自动化测试已通过**：Rust `agy_` 36/36、Rust 全量 lib 7866 passed（47 ignored）、前端全量 412 files / 6645 passed、`pnpm check` 通过、i18n 4721 键、错误码 681/681、tsc/cargo check 通过。
- **真实环境验证**：未执行 P1 真实 App/CLI 端到端验收；macOS Skill 写入按裁决保持关闭；Windows 未运行；Gemini CLI 未验证。
- **当前可交付范围**：隔离代码与测试、双视图界面、资源发现、全局 MCP 文件管理、macOS 写入门及跨平台受管复制核心引擎；上线前必须完成上述跨平台/真实宿主验收和用户裁决，不应将自动化测试通过等同于 P1 产品验收通过。
