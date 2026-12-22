# Antigravity P1 资源管理 Implementation Plan

> **For agentic workers:** 使用 `subagent-driven-development` 或 `executing-plans` 逐项执行。按仓库分工，主 Agent 实现，测试与审查由相应专项负责。勾选表示已取得该步证据。

**Goal:** 为 macOS 和 Windows 提供一个 Antigravity 资源入口，独立识别 App 与 CLI，管理共享和 CLI 专属 Skill、预设及全局 MCP，列出其他只读来源。

**Architecture:** 工具族使用 `antigravity`，形态和资源作用域分开。前端只提交资源 ID、作用域和期望版本，Rust 解析真实目标、检查所有权、执行部署并记录可恢复状态。保留 Tuvis 全局仓库与现有分配关系，Antigravity 原生入口不参与通用补链或真目录清扫。

**Tech Stack:** Tauri 2、Rust、rusqlite、sha2、serde_json、React 19、TypeScript、Vitest。

**Spec:** [接入总则 P1](../specs/2026-12-15-antigravity-integration.md) · [R01–R10 功能矩阵](../evidence/antigravity/功能证据矩阵.md) · [双端证据](../evidence/antigravity/2026-12-16-antigravity-p0b-双端证据摘录.md) · [#225](https://github.com/jarvislee90s-dot/tuvis/issues/225)

## Global Constraints

- 生效范围为 `shared` 和 `cliOnly`，每项受管技能同一时刻只选其中一个，切换范围要明确确认影响。`appOnly` 不可用。项目级、跨工具公共、兼容目录只读。禁用只撤选定部署，不能承诺消除所有来源。
- Windows 按分配、仓库内更新、显式同步、预设切换触发整包复制，启动和重扫只检查差异。Mac 同包实体通过，但默认写入策略未获裁决。**先开发跨平台公共引擎，Mac 在隔离根验收，正式 Skill 写入口默认关闭**。若确认复用复制，按任务 9 验收后开放；若坚持链接，另需整链实际调用证据。Mac 全局 MCP 与只读发现独立交付。
- 不改总规，不实现 P2 的进程出卡、状态行或 Hook 安装，不接用量和远控。扩展资源仅做有证据的发现。不要将资源支持误报为会话扫描或写入支持。
- 下文 Rust 路径均相对 `src-tauri/src/`，新增的函数为拟定接口。命令在仓库根执行。Rust 用临时目录、注入的测试主目录及内存 SQLite，不改进程全局 HOME。涉及整机验收先确认 App、CLI、日志、Hook、配置、测试账本全隔离。不要启动指向日常环境的开发实例。
- 每项先写下列断言，运行对应命令确认因目标行为缺失而失败，再实现并重跑。测试名含给定过滤串，成功必须实际执行非零用例。每项通过后单独检查 `git diff --check` 和拟提交范围。仅在获授权时按任务分提交，不批量加入原始探测材料。

## 文件与依赖

每条命令在现有 `tauri::generate_handler!` 注册。将新增资源 IPC 限在桌面，验证 `services/tool_settings.rs::ensure_tool_enabled`，禁用工具没有写入口。项目与源目录从后端已登记对象解析，IPC 不接受任意目标路径。所有新增错误复用现有错误映射和双语文案。

| 工作包 | 主责任                                 | 前置           |
| ------ | -------------------------------------- | -------------- |
| 1–2    | 工具注册、目标及来源识别、通用入口隔离 | 先 1 再 2      |
| 3–5    | 部署账本、整包切换、同步触发与显式导入 | 顺序执行       |
| 6      | 预设预览、应用、恢复                   | 5              |
| 7      | 全局 MCP 字段级修改                    | 2 后可独立推进 |
| 8–9    | 页面、双语、回归与真实宿主验收         | 6、7           |

### 任务 1　注册工具族并封住误写入口（R01–03）

改 `session/model.rs`、`adapter/mod.rs`、`linker/detector.rs`、`services/tool_settings.rs`、`commands/settings.rs`，新增 `adapter/antigravity.rs`。测试放在新模块与 `adapter/mod.rs` 现有测试中。

- [ ] 写 `agy_registration`，核对独立安装、同时安装、只留 `.gemini` 的 Gemini 用户、只有空目录四组夹具。增加下列注册断言。

```rust
let a = crate::adapter::adapter_by_id("antigravity").unwrap();
assert_eq!(a.agent_type().tool_id(), "antigravity");
assert_eq!(crate::adapter::TOOL_IDS.iter().filter(|id| **id == "antigravity").count(), 1);
assert!(crate::adapter::primary_skill_dir("antigravity").is_none());
assert!(!a.hook_supported());
```

- [ ] 运行 `cargo test --manifest-path src-tauri/Cargo.toml --lib agy_registration`，先确认注册缺失。
- [ ] 增加 `AgentType::Antigravity`、`tool_id()`、`TOOL_IDS` 和 `adapter_by_id`，让 `all_adapters()` 自然枚举。核对 `database/dao/agent_tool.rs::ensure_tool_rows_conn` 的旧库补行和 `adapter/wakeup_coverage.rs` 的按工具声明，P1 不授予终端唤起。按编译错误逐处补枚举分支，不加通配假装其他工具。适配器 `name()` 返回 `Antigravity`。P1 的 `find_processes` 返回空，`hook_supported` 为 false。安装识别独立核对真实 App 与 `agy` 可执行文件，不运行用户命令，不以公共配置目录存在推断已安装。
- [ ] 在 `commands/settings.rs::list_enabled_tools` 让 Antigravity 走独立资源面板。`skill_dirs()` 和 `mcp_config_path()` 暂不对通用写入路径暴露目标；显式提供专用资源能力。`src/types/session.ts`、`src/lib/agentBadge.tsx`、`src/mobile/board-logic.ts`、`src/lib/query/queries/tools.ts` 补齐需要的类型、映射和工具名。不要自动增加空会话筛选项。
- [ ] 重跑注册测试及 `cargo check --manifest-path src-tauri/Cargo.toml`，确认仅一个工具族，分别显示安装状态。运行 `pnpm exec vitest run tests/toolLabelParity.test.ts tests/settings/toolManagement.test.tsx`。

### 任务 2　发现、作用域与所有权边界（R01–06、R10）

新增 `services/resource/antigravity/mod.rs`、`discovery.rs`、`tests.rs`，从 `services/resource/mod.rs` 导出。改 `commands/resource.rs` 和 `lib.rs`。以下以 `ag/` 表示 `services/resource/antigravity/`。

- [ ] 写 `agy_discovery`，覆盖无目录、同名不同实体、同一实体两个入口、断链、项目 X/Y、未知来源。加入作用域与零写入断言。

```rust
let root = tempfile::tempdir().unwrap();
assert_eq!(Scope::Shared.dir(root.path()), root.path().join(".gemini/config/skills"));
assert_eq!(Scope::CliOnly.dir(root.path()), root.path().join(".gemini/antigravity-cli/skills"));
assert!(serde_json::from_str::<Scope>(r#""appOnly""#).is_err());
assert!(!root.path().join(".gemini").exists());
```

- [ ] 运行 `cargo test --manifest-path src-tauri/Cargo.toml --lib agy_discovery` 查红。
- [ ] 实现 `Scope`，派生 `Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize`，serde 使用 camelCase。只由后端构造目标。

```rust
impl Scope {
    fn dir(self, home: &std::path::Path) -> std::path::PathBuf {
        home.join(match self {
            Self::Shared => ".gemini/config/skills",
            Self::CliOnly => ".gemini/antigravity-cli/skills",
        })
    }
}
```

- [ ] 实现 `discover(home: &Path, project: Option<&Path>) -> Result<Vec<Source>, String>`。`Source` 序列化为 `{id, kind, name, origin, scope, managed, conflict, revision}`，`scope` 可空。稳定入口 ID 与真实实体分开；同实体合并来源，同名异实体保留并提示。不遍历用户全部项目，只读用户明确选择的项目。识别两处目标、`.agents/skills`、旧 `.gemini/skills`、项目及插件贡献；Rules、Agents、Hooks 只返回名称和来源，认证和脚本内容不回传。损坏项不导致整页消失。
- [ ] 增加 `list_antigravity_resources` IPC，返回 `sources`、`appInstalled`、`cliInstalled`、`skillWrite`、`mcpWrite`。禁用工具或无支持时以实际能力为准。回归启动 `sync_imported_skill_links_with`、重复清理、旧迁移及 `reconcile_item`：Antigravity 受管目录不应被补链或清扫。重跑测试，确认扫描前后目录树摘要不变。

### 任务 3　持久化部署归属与冲突判定（R07）

修改 `database/schema.rs`、`database/migration.rs`、`database/dao/mod.rs`，新增 `database/dao/antigravity.rs`、`ag/ownership.rs`。测试覆盖新库与既有库。

- [ ] 写 `agy_ownership`，验证数据库初始化两次保留记录，外部预置同名即使与源同内容也不自动接管。`recorded` 取上次成功部署摘要，`actual` 取当前目标摘要。

```rust
assert_eq!(classify(None, None), Ownership::Vacant);
assert_eq!(classify(None, Some("a")), Ownership::Conflict);
assert_eq!(classify(Some("a"), Some("b")), Ownership::Conflict);
assert_eq!(classify(Some("a"), None), Ownership::Missing);
assert_eq!(classify(Some("a"), Some("a")), Ownership::Owned);
```

- [ ] 运行 `cargo test --manifest-path src-tauri/Cargo.toml --lib agy_ownership` 查红。
- [ ] 新旧库共用幂等建表函数。保持原分配记录，新增物理部署及恢复日志，不能把一条工具启用记录当所有权。表结构按下列约束实现。

```sql
CREATE TABLE IF NOT EXISTS antigravity_deployments (
  extension_id TEXT PRIMARY KEY,
  scope TEXT NOT NULL CHECK(scope IN ('shared','cliOnly')),
  target_key TEXT NOT NULL UNIQUE,
  source_digest TEXT NOT NULL,
  deployed_digest TEXT NOT NULL,
  revision INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS antigravity_operations (
  op_id TEXT PRIMARY KEY, extension_id TEXT NOT NULL UNIQUE,
  phase TEXT NOT NULL, recovery_json TEXT NOT NULL
);
```

- [ ] `classify(recorded: Option<&str>, actual: Option<&str>) -> Ownership` 按断言实现，`Ownership` 派生 `Debug, PartialEq, Eq`。只在核实路径、类型、目标身份且无链接后比较摘要；缺失目标只报告漂移，不能重扫重建。DAO 接收 `&rusqlite::Connection`，复用或抽取 `database/dao/extension.rs` 同连接版分配写入，避免事务里二次获取全局锁。
- [ ] 重跑测试，验证目标唯一约束、升级旧用户无隐式部署、未提交操作可恢复。

### 任务 4　整包部署与失败恢复（R05、R07）

新增 `ag/package.rs`、`ag/deploy.rs`，测 `ag/tests.rs`。仅在测试根调用底层引擎，不接受来自前端的路径。

- [ ] 写 `agy_deploy`。除下例外，覆盖只改配套文件、包内链接、同名外改、锁定文件、目标换代、替换中断、提交前后启动恢复。

```rust
let t = tempfile::tempdir().unwrap();
let src = t.path().join("source");
std::fs::create_dir_all(src.join("references")).unwrap();
std::fs::write(src.join("SKILL.md"), "# Demo").unwrap();
let data = src.join("references/probe.txt");
std::fs::write(&data, "A1").unwrap();
let before = digest_package(&src).unwrap();
std::fs::write(data, "A2").unwrap();
assert_ne!(before, digest_package(&src).unwrap());
```

- [ ] 运行 `cargo test --manifest-path src-tauri/Cargo.toml --lib agy_deploy` 查红。
- [ ] `digest_package(root: &Path) -> Result<String, String>` 用现有 sha2，按规范相对路径排序，以类型、路径长度与字节、文件长度与内容、适用时执行位入摘要。拒绝缺 SKILL.md、链接、Windows 重解析点、特殊文件及目标大小写冲突。复制 scripts、references、assets 和其他普通资源，不执行包内代码。
- [ ] 采用可恢复的目录替换。以后台确定的规范目标串行化，检查父路径和每一层，拒绝非单一名称、绝对路径、目录跳转及保留设备名。先在同卷非扫描暂存区复制并对比源、暂存摘要。切换前重验目标版本，禁止把已存在的非空目录直接作为可覆盖 rename 目标。

```text
准备新包并验摘要 → 持久化 prepared（旧/新目标、摘要、备份与暂存代号）
旧受管目标移入备份 → 再验备份身份 → 新包无覆盖地移入目标
同一 SQLite 事务写部署、分配及 committed → 清理仍匹配的备份 → 删除日志
```

- [ ] 断点恢复以实际目录及摘要为准，覆盖 rename 后尚未更新 phase 的情况。未提交恢复旧版，已提交只清自有残余；目标已被替换时保留双方并报告。撤销同样先移备份再提交，禁止调用通用 `remove_link` 删除实体。重跑测试，验证每个断点二次恢复无额外变化。

### 任务 5　导入、分配、显式更新与撤销（R01–07）

改 `commands/resource.rs`、`services/skill/mod.rs`、`services/resource/mod.rs`、`lib.rs`，新增 `ag/actions.rs`；从 `commands/skill.rs::install_skill` 追踪仓库写入完成点。测试 `ag/tests.rs`。

- [ ] 写 `agy_actions`。定义以下命令输入，`Action` 用 serde 内部标签 `op`，字段和变体均 camelCase，拒绝未知字段。验证缺作用域、传路径、错误修订、绕过旧 IPC、Mac 未确认写入均拒绝。

```rust
assert!(serde_json::from_str::<Action>(r#"{"op":"assign","id":"x","revision":"v1"}"#).is_err());
assert!(serde_json::from_str::<Action>(r#"{"op":"assign","id":"x","revision":"v1","scope":"shared"}"#).is_ok());
assert!(serde_json::from_str::<Action>(r#"{"op":"sync","id":"x","revision":"v1","path":"/tmp"}"#).is_err());
```

- [ ] 运行 `cargo test --manifest-path src-tauri/Cargo.toml --lib agy_actions` 查红。
- [ ] 注册 `change_antigravity_skill(action: Action) -> Result<(), String>`。`import` 用发现 ID 复核原入口并仅导入仓库；`assign` 用仓库 ID、revision 和 scope；`sync`、`disable` 用已登记 ID 和 revision。revision 为非空不透明字符串，包含来源和部署版本信息；同一条目操作后回读。范围迁移同时锁旧新目标，失败恢复旧范围。Mac 检查在任何写入之前，通用 IPC 也必须拒绝绕行。
- [ ] `services/tool_settings.rs::disable_tool_cleanup` 对该工具单独按部署记录恢复，禁用或重新启用不能触发通用补链或移除未受管项。仓库安装覆盖、导入更新仅对已分配项触发一次同步，预设由任务 6 统一派发，同摘要跳过；仓库更新成功而目标冲突时明确显示尚未同步。启动和重扫仅报告漂移，单独恢复任务 4 未完成的自有事务。删除源前拦截仍有引用的条目。重跑测试并核对非目标工具的分配路径不变。

### 任务 6　预设的作用域与恢复（R07）

改 `services/preset/{mod,snapshot,stash,sweep}.rs`、`commands/preset.rs`，新增 `ag/preset.rs`，测 `ag/tests.rs`。沿用既有预设、基础快照及恢复日志，Antigravity 的部署由任务 4 执行。

- [ ] 写 `agy_preset`，覆盖同一部署两端可见、跨范围冲突、旧预设缺 scope、预设切换中断及恢复时出现用户同名目录。

```rust
assert_eq!(resolve_scope(None, Some(Scope::CliOnly)).unwrap(), Scope::CliOnly);
assert!(resolve_scope(None, None).is_err());
assert_eq!(resolve_scope(Some(Scope::Shared), None).unwrap(), Scope::Shared);
```

- [ ] 运行 `cargo test --manifest-path src-tauri/Cargo.toml --lib agy_preset` 查红。
- [ ] `resolve_scope(requested: Option<Scope>, current: Option<Scope>) -> Result<Scope,String>` 使用 `requested.or(current).ok_or_else(|| "scope_required".to_owned())`。保存预设时在任务 3 的建表入口补 `antigravity_preset_scopes(preset_id TEXT, extension_id TEXT, scope TEXT NOT NULL, PRIMARY KEY(preset_id, extension_id))`，预设复制同步复制映射，删除时同事务清理，按预设 ID 和资源 ID 持久化选择，缺省只继承既有部署，从未分配的旧条目要求先选范围。`preview_apply`、`apply_preset`、`restore_tool` 共用同一按目标去重的差异集，预览包含影响双端的共享项和无法独占的来源。
- [ ] 应用前固定计划与修订，快照记录原作用域、摘要、原包恢复引用和原生暂存归属。缺 scope、未授权 Mac、预览过期或存在冲突时零写入。按序执行，每项完成记录进度，失败按逆序恢复；共享资源只处理一次，不清理外部或项目来源。预设涉及 MCP 时仅管理明确接管项，使用任务 7 的保真操作，未接线前禁止应用含 MCP 的组合。重跑上述测试。

### 任务 7　全局 MCP 保真管理（R08–09）

改 `services/mcp/mod.rs`、`commands/mcp.rs`、`commands/resource.rs`、`lib.rs`，新增 `services/mcp/antigravity.rs` 与模块内测试。可与任务 3–5 并行，任务 6 的混合预设验收依赖本项。建议先完成本项再执行任务 6 的混合验收。

- [ ] 写 `agy_mcp`。使用 spec 的双服务样例，另验无文件、非法 JSON、错误根类型、BOM、项目同名、并发外改、OAuth 脱敏和写失败。

```rust
let mut cfg = serde_json::json!({"mcpServers":{"x":{"command":"demo","disabledTools":["write"],"future":42}}});
let original = cfg.clone();
set_enabled(&mut cfg, "x", false).unwrap();
assert_eq!(cfg["mcpServers"]["x"]["disabled"], true);
set_enabled(&mut cfg, "x", true).unwrap();
assert_eq!(cfg, original);
```

- [ ] 运行 `cargo test --manifest-path src-tauri/Cargo.toml --lib agy_mcp` 查红。
- [ ] 实现 `set_enabled(cfg: &mut serde_json::Value, name: &str, enabled: bool) -> Result<(), String>`，只对已有对象修改一个键。

```rust
let entry = cfg.get_mut("mcpServers").and_then(|m| m.get_mut(name))
    .and_then(serde_json::Value::as_object_mut).ok_or_else(|| "invalid_server".to_owned())?;
if enabled { entry.remove("disabled"); } else { entry.insert("disabled".into(), true.into()); }
Ok(())
```

- [ ] 注册 `change_antigravity_mcp`，只接收服务名、文件 revision、`create/edit/enable/disable/remove` 及必要的字段补丁。仅目标 `~/.gemini/config/mcp_config.json`。新建校验 stdio 或 HTTP，编辑只变显式提交字段，保留未知字段和未修改的环境、认证、工具限制。脱敏占位不可写回，不记录原始配置。禁止走整项重建、用删除代替禁用或串联第二次 CLI 写入。
- [ ] 加锁、重读对比文件摘要、同目录临时写无 BOM UTF-8、保留权限、条件替换并回读。拒绝损坏或并发变动的原文件，出错保留旧内容。回归任务 6 的混合预设及本项测试。连接与真实加载状态未证就保持未知。

### 任务 8　资源双视图、预设确认及双语（R01–10）

新增 `src/lib/api/antigravity.ts`、`src/components/resources/AntigravityResources.tsx`、`tests/antigravityResources.test.tsx`。改 `src/components/resources/{ResourceByToolView,ResourceByKindView,ImportDialog}.tsx`、`src/components/presets/{PresetEditDialog,ApplyConfirmDialog}.tsx`、`src/tauri-mock.ts`、`src/i18n/locales/{zh,en}.json`。两个视图共用同一后端返回值和刷新逻辑。

- [ ] 写 Vitest 用例，模拟仅 App、仅 CLI、双端、关闭写入及副本冲突。使用 Testing Library 测试下列组件契约，另断言取消无 IPC、共享确认一次、冲突刷新保留双方。

```tsx
const choose = vi.fn();
render(<ScopePicker canWrite={false} onChoose={choose} />);
expect(screen.getByRole("button", { name: "仅 CLI" })).toBeDisabled();
expect(screen.queryByRole("button", { name: "仅 App" })).toBeNull();
expect(choose).not.toHaveBeenCalled();
```

- [ ] `pnpm exec vitest run tests/antigravityResources.test.tsx` 查红，测试中固定中文 locale，并使用项目的 DOM 断言初始化。
- [ ] 导出 `ScopePicker`，props 为 `{ canWrite: boolean; onChoose: (scope: 'shared' | 'cliOnly') => void }`。显示“App 与 CLI 共享 / Shared by App and CLI”“仅 CLI / CLI only”，仅 App 不提供。共享变更先显示影响范围。IPC 使用任务 2、5、7 的命令名，复用项目 invoke 封装。旧通用工具开关不直接下发写请求。
- [ ] 区分未分配、已配置待重载、受管、已外改、其他来源仍生效、来源冲突及未确认连接。只读插件、规则、Agent 和 Hook 不显示启停；已有第三方状态行不修改。保存预设时带作用域，预览显示独占例外和需要选择范围的旧条目。同步浏览器 mock，禁用写入时用后端拒绝测试证明无法绕过。
- [ ] 重跑前端测试，执行 `pnpm check:i18n`、`pnpm build`，人工比对中英文值与操作含义。

### 任务 9　验收与独立上线

- [ ] 由测试执行者在隔离环境运行 `cargo test --manifest-path src-tauri/Cargo.toml --lib agy_`、`cargo test --manifest-path src-tauri/Cargo.toml --lib`、`pnpm test`、`pnpm check`，记录实际通过数和失败原因。静态检查不能替代真实宿主。
- [ ] 双端用 P0-B 的 A/B/N 夹具复测，A 只在相对资源中携带 A1，未选包 B 和原生 N 不变。由 Tuvis 实际分配、更新 A2、切换 CLI 专属、禁用、预设恢复、重启。App 与手开 CLI 分别记录实际调用、最早刷新时机和反例。Mac 写入未裁决时只验发现、拒绝写操作、全局 MCP 及隔离引擎，不勾选 Mac 正式分配。
- [ ] 验证无关工具、同名项目来源、手工联接、外部修改、源删除、强制中断后恢复、混合预设及非法 MCP 文件。按平台分别记录 UI、文件和账本的前后状态。未验连接不声称在线，未装 Gemini CLI 不宣称第三工具隔离。
- [ ] 更新 `docs/product/manual/{zh,en}/09-resources.md` 和 `10-presets.md`，说明作用域、冲突和恢复。将验收事实按 ID 回填矩阵，发布时按仓库纪律同步能力矩阵与双语资产。经授权后仅勾选 #225 实际完成项。保留缺口，禁止用夹具或本计划代替成品验收。
