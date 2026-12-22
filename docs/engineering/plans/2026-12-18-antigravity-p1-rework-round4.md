# Antigravity P1 第四轮修复任务书 · H01–H10

**执行指令**　请在现有工作树直接完成 H01–H10。每个问题独立复现、修复、验证，最后做一次全 P1 复审。中间不要让用户分批验收或在场操作。完成后回传报告，由原设计会话复审。只有 P1 在约定范围内全部修完、回归通过且独立复审没有阻断或重要问题，才交用户一次性人工验收。

## 接手与执行边界

- 先读 `AGENTS.md`、`docs/MASTER-PLAN.md` 适用章节、[总则 P1](../specs/2026-12-15-antigravity-integration.md)、[功能矩阵 R01–R10](../evidence/antigravity/功能证据矩阵.md)、[P1 原计划 T1–T9](2026-12-16-antigravity-p1.md)、[第三轮任务书](2026-12-17-antigravity-p1-rework-round3.md)、[第三轮执行报告](../acceptance/2026-12-17-antigravity-p1-rework-round3.md)和[人工手册](../acceptance/2026-12-16-antigravity-p1-manual-checklist.md)。第三轮报告是历史输入，不能以报告中的 9/9 代替本轮核验。
- 预期目录 `<repo>`、分支 `docs/antigravity-integration-spec`、HEAD `ffa43fcb`。以现场为准。记录 `git status --short --untracked-files=all` 与 HEAD，保存接手时相关文件的临时副本或摘要，尤其是未跟踪的实现和测试。不要重置、清仓、切分支、提交、推送、改总规或操作 GitHub。保留其他会话成果。
- 使用 `executing-plans`。按项目规则让 `test-engineer` 编写有针对性的回归，主 Agent 修改实现。每个 H 项先跑失败用例，再修复、同命令复跑。若已修复，给出当前生产链及反例测试结论。测试不要只调新写的辅助函数，至少沿实际入口跑到文件、数据库或 UI 结果。禁止用删测试、弱化断言、隐藏功能或吞错销账。
- 只用临时目录、合成包、隔离 SQLite、前端 mock。并发和断点用测试钩子确定性触发，不靠 sleep。需要重启恢复时重新打开临时库并连续恢复两次。不得触碰日常资源、配置、凭据、账本，也不启动真实宿主。实机由用户最终操作。
- 保持 Windows 事件触发式受管复制、Mac 正式 Skill 写入关闭、Mac 独立全局 MCP 可用。保留纯 Skill 预设与无关 MCP 解耦、预设期 MCP 锁、混合预设和作用域确认。Plugin 只读。不扩展 P2–P4，不为完成手册而打开 Mac 写入门。
- 下文 Rust 路径相对 `src-tauri/src/`，`AG/` 指 `services/resource/antigravity/`，`DAO` 指 `database/dao/antigravity.rs`。行号取自第三轮交付后的工作树，按函数名定位。建议 H01→H02→H03→H04→H05→H06→H07→H08→H09→H10。H07 与 H08 共用同一个恢复状态，避免两个互不相通的提示组件。

## H01 · 阻断 · 拒绝用单个 Manifest 技能替换已有套件

**对应 G03。** `commands/manifest.rs:42–87,117–129` 的 `stage_and_place_skill_dir`、`install_resource_from_manifest_with`，`AG/actions.rs:1083–1139,1236–1281`，`services/resource/mod.rs::scan_skill_dirs`。

**反例**　仓库存在 `skills/suite/a/SKILL.md` 与 `skills/suite/b/SKILL.md`，安装 `id=suite` 的单技能。仅查 `skill-suite` 不会命中 `skill-suite/a`，整体替换父目录会连带移除 a、b。

- [ ] 建立含两个不同子技能及唯一资源标记的套件，分别验证无部署、子项有部署、子项仅有禁用快照或预设基底。再测同名未接管的非技能目录、目录链接和普通单技能更新。
- [ ] **采用保守方案**：写入前识别目标类型和实际归属。已有套件、独立嵌套技能、非本次可更新的同名目录或无法确认的入口一律报冲突，不把整个父目录当单技能替换。检查放在所有写入口共用的后端预检，先于目录移动、索引和数据库写入。不得以增加强制覆盖开关绕过。保留正常的嵌套单项更新能力。
- [ ] 验收：拒绝时 a、b、未接管内容、索引、部署和快照均不变。合法更新 `suite/a` 不动 `suite/b`，同一已登记单技能的 Manifest 升级正常。

## H02 · 阻断 · 统一普通安装、Manifest 与导入的安全替换

**对应 G03。** `services/skill/mod.rs:13–68`、`linker/mod.rs::install_to_repo` 213–263、`commands/manifest.rs:42–176`、`commands/resource.rs::import_native_resources`、`services/resource/mod.rs::auto_import_extensions`、`commands/skill.rs::rescan_skills`。

**反例**　普通 `overwrite=true` 先删除旧目录再复制，新包读取失败会丢旧版。Manifest 路径虽然先暂存，却在索引和数据库写入前删除旧备份。批量导入仍走通用复制，失败可能留下半包。

- [ ] 写同一组带 A1/A2 标记的入口测试：覆盖安装时复制中断、同盘切换失败、旧包移走后中断、索引写失败、数据库写失败、首次导入半途失败。新包缺少声明入口或资源不可读时不能破坏现有版本。
- [ ] 把准备、校验和替换移到共享仓库服务，避免 linker 依赖命令层。保留原有路径限制、未完成事务门禁与旧工具行为。按实际目标取得互斥锁一次，锁内复用连接。暂存区与目标同卷且不被资源扫描识别，排他创建；槽位被占用时禁止先清空。源包准备完整、目标复核未变后才能切换。
- [ ] 旧包、扩展记录和 Manifest 索引的恢复依据保留到仓库变更提交成功。分步移动不能当作一次原子事务，需覆盖中断恢复。失败时只恢复仍能证明归属的内容，外部写入保留并报冲突。提交后只有本次变化且已分配的技能触发一次同步。副本冲突允许“仓库已更新，目标未同步”，必须有可见回执。重扫不自动重建缺失的宿主副本。
- [ ] 验收：任一提交前失败可恢复 A1，首次失败无半包；重复恢复幂等。正常升级得到完整 A2，旧版独有文件不混入，未选包及其他工具不受影响。保留 `overwrite=false` 拒绝同名与 Mac 宿主零写入。

## H03 · 高 · 修正卸载的真实身份解析及数据库失败行为

**对应 G04。** `commands/resource.rs::list_ssot_resources` 490–528、`commands/manifest.rs::uninstall_resource` 317–485、`database/dao/extension.rs:197–202`、`services/manifest/store.rs::remove_entry_at`、`src/components/resources/ResourceKindDialog.tsx`。

**反例**　Manifest `id=demo`、`name=Demo Display Name`，资源页传入目录名 `demo`，当前按展示名找不到记录，目录已删却留下 `demo` 数据库行和索引。`list_extensions()` 把读取错误变成空表。

- [ ] 通过实际卸载核心复现上述名称差异；再建一个显示名恰好为 `demo` 的无关条目，确认不会误删。模拟扩展表查询失败、引用表查询失败、文件删除失败和索引更新失败。
- [ ] 在同一锁内用可返回错误的 `list_extensions_on` 或定向查询确定唯一对象。以实际仓库路径、登记来源和 Manifest 原始 ID 为依据，区分部署键 `skill-demo` 与 Manifest ID `demo`。预检和执行复用同一目标，不得碰巧按另一个条目的显示名删除。多义或查询失败时在任何写入前拒绝。
- [ ] 活动部署、禁用快照、预设基底、未完成操作/预设/启停引用保护必须保留，`force=true` 也不可绕过。文件、数据库、索引清理失败不能一律返回卸载成功；保留重试依据，不能误删同名其他资源。
- [ ] 验收：无引用时卸载后 UI 刷新和重启均无幽灵条目；有引用和读取错误时零写入。普通非 Manifest Skill、MCP、Plugin 原卸载路径回归通过。

## H04 · 高 · 固定部署身份贯穿放置、提交与恢复

**对应 G01。** `AG/deploy.rs::verify_staging_identity_before_place`、`verify_target_identity`、`commit_deployment_tx`、迁移和普通未提交恢复，`DAO::set_operation_identity_conn`。

**边界**　第三轮已经修复放置前重新认领。这里补验的是计划、操作表和磁盘三方不一致时的行为，不预设这种状态必然由正常流程产生。

- [ ] 在隔离库构造计划身份 A、操作行 B、目标实际 B、内容摘要相同的冲突夹具。覆盖提交前和重启恢复前，另测缺身份、旧格式和三者一致。保留第三轮首次部署、更新、迁移测试。
- [ ] 将首次持久化的预期身份贯穿到提交和恢复。不得只因为操作表和磁盘一致就认领目标。操作记录必须与本次动作、阶段匹配；不要用当前磁盘值回填缺失身份。身份不一致时保留目标、备份和日志，禁止搬动或清除外部替换项。
- [ ] 验收：冲突夹具连续恢复两次，B 保持原位，不新增受管登记；合法提交及后续正常新操作仍可更新自身记录。若现有约束已证明不可达，提交生产链依据和拒绝该夹具的测试，不做重复重构。

## H05 · 高 · 已提交但清理失败时给出可操作的告警

**对应 G02。** `AG/deploy.rs:1023–1028,1314–1319,2260`、`cleanup_committed_plan`、`cleanup_verified_residue`、`AG/actions.rs::SyncReport` 和上层预设、IPC、资源面板。

- [ ] 普通部署、迁移、撤销分别在提交后让隔离清理失败。覆盖隔离目录同身份内容改变、无法读取、删除被占用。核对业务已经提交、残余仍在、日志仍可定位。
- [ ] 移除静默丢弃错误的分支。沿用既有告警结构传递“操作已生效，清理未完成”、资源名、可定位的隔离位置及原因。直接分配、同步、预设和重启恢复均可见；不能回报业务失败诱发重复部署，也不能只写后端日志。
- [ ] 验收：前端展示一次清晰告警，保留不可确认的内容与恢复依据，重试只清理已核实的自有残余。正常提交不误报，失败后重启不复活已撤销资源。

## H06 · 中 · 已撤销的旧请求返回正确错误

**对应 G05。** `AG/actions.rs::Action::Disable` 591–613、`agy_r3_g05_disable_missing_source_without_deployment_does_not_reread_or_panic`。

- [ ] 部署记录不存在时，分别测试源存在、缺失、不可读和读取期间恢复。原来的 panic 已消除，保留该回归，只修正错误语义。
- [ ] 优先返回已有的未分配或过期错误，不将已过期操作误报为仓库源损坏。已有部署但源缺失时仍使用账本依据，核实 revision、目标身份和摘要后允许安全撤销。
- [ ] 验收：旧请求零写入、无二次读取、无 panic、错误码准确；已重新部署的新一代不被旧请求撤销。同步调整旧用例的错误码断言，保留现场不变断言。

## H07 · 高 · MCP 人工恢复期间禁止继续普通写入

**对应 G08。** `src/components/resources/AntigravityResources.tsx::runMcp/saveMcpEdit/rebaseMcpEdit` 481–550、608、820、1054–1096，`src/lib/invokeError.ts`、`src-tauri/src/commands/antigravity.rs`。

**反例**　出现 `ANTIGRAVITY_MCP_MANUAL_RECOVERY` 后面板刷新了 revision，但 `canMcpWrite` 和保存处理器未检查恢复状态。再次提交或另一操作成功可能抹掉提示。

- [ ] 编写真实组件交互测试。分别从新增、编辑、启停、删除进入人工恢复，再点保存、普通重新核对、其他服务写入、切换视图和刷新，计数写 IPC。
- [ ] 把未处理的人工恢复与普通 stale 分开。保留草稿、正式位置、留存位置和原因。刷新数据、关闭提示、切视图、无关操作成功均不能当成已处理。所有相关写按钮与处理器共用同一判断。涉及同一 MCP 文件的预设动作也不能绕行；纯 Skill 操作不受影响。
- [ ] 提供明确的人工核对完成动作，先重新读取正式状态，旧编辑必须基于新版本重新确认；读取失败仍保留提示。不得自动选择版本、强制覆盖、删除留存文件或依靠隐藏按钮冒充修复。重启如何恢复未处理提示应有明确测试与说明。
- [ ] 验收：人工核对前重复提交零写 IPC；核对后基于新 revision 操作成功。普通 stale 的保留草稿和重新核对流程不变，预设基底锁仍独立生效。

## H08 · 高 · 预设应用与恢复共用 MCP 人工恢复提示

**对应 G08。** `src/components/presets/PresetList.tsx::doRestore/confirmApply`、`src/lib/invokeError.ts::parseAntigravityMcpManualRecovery`、`src/components/resources/ExtensionList.tsx`、`tests/antigravityPresetIntegration.test.tsx`。

- [ ] 对照生产结果，分别注入 IPC 抛错、`failures` 数组、`conflicts` 数组以及带资源名前缀的嵌套恢复错误。保留同批其他普通错误。测试中文、英文以及包含空格、中文的路径。
- [ ] 应用、切换、恢复默认均提取专用恢复信息，交给 H07 同一状态源。用持久可见的双语提示显示正式位置、留存版本位置、核对步骤和复制按钮。多个版本位置均保留，不得让后一个错误覆盖前一个。不要仅输出短暂 toast、原始 JSON、敏感配置或凭据。
- [ ] 验收：同页挂载预设和资源面板，错误返回后两边状态一致。刷新、切页、关闭确认弹窗不使恢复信息消失。成功应用或恢复时原有 G07 锁刷新仍通过。未发生并发冲突的普通错误保留原有提示。

## H09 · 中 · 预设执行结果区分 MCP 移除和停用

**对应 G09。** `AG/preset.rs:2779–2783`、`services/preset/mod.rs::ApplyResult`、`src/types/preset.ts`、`src/components/presets/PresetList.tsx`、`src/tauri-mock.ts`、`src/i18n/locales/{zh,en}.json`。

- [ ] 沿用 G09 的 A/B/C 夹具。A 原本不存在，预设创建；B 原本禁用，预设启用；C 原本已启用。切换到不含三者的预设。核对预览、执行结果、实际文件、成功提示四层。
- [ ] 后端依据已执行的 `McpOp` 分类，不能用 `m.exit` 统一计停用。用独立移除列表或等价字段返回，兼容旧工具和旧 mock 缺字段。前端和双语提示区分移除、停用、保持；失败回滚不发成功统计。
- [ ] 验收：A 删除且只计移除 1，B 保留并恢复禁用且只计停用 1，C 原样且不计变更。原有 Skill 的停用与作用域迁移统计不倒退，普通工具不出现错误数字。

## H10 · 全 P1 复审与一次性交付

- [ ] 对照 T1–T9、R01–R10 和本轮 H01–H09 做交叉检查。前几轮已通过的能力只做必要回归。独立审查要覆盖未跟踪实现、真正的 IPC 调用方和 UI 展示，不能只审新增测试或复述报告。按项目要求并行派发 `code-reviewer` 与 `test-runner`，修复审查发现，针对性复跑后再次复审。
- [ ] Rust 新增用例名用 `agy_r4_h01_` 等对应前缀，前端测试标题含 H 编号。每项检查实际运行数量，过滤零例不算通过。从仓库根执行以下命令，按最终文件状态记录实际计数、警告、失败及未执行原因。

```bash
cargo test --manifest-path src-tauri/Cargo.toml --lib agy_
cargo test --manifest-path src-tauri/Cargo.toml --lib
cargo check --manifest-path src-tauri/Cargo.toml
cargo clippy --manifest-path src-tauri/Cargo.toml
cargo check --manifest-path src-tauri/Cargo.toml --lib --target x86_64-pc-windows-gnu --features marker-helper
pnpm test
pnpm check
pnpm check:i18n
node scripts/check-error-codes.mjs
git diff --check
```

- [ ] 复核[人工手册](../acceptance/2026-12-16-antigravity-p1-manual-checklist.md)的 W01–W22、M01–M15。补充安全可操作的套件保护、普通更新、Manifest 名称不同的卸载、预设统计。修正 W07 迁移应说明 App 失去共享项，W20 双端实际调用须先恢复共享分配；M15 只有确实存在 Skill 恢复引用时才要求拒绝卸载，无夹具标未执行。故障注入仅由自动化完成。用户只需一份按顺序可走通的手册，人工勾选全部留空，保留先恢复默认预设再清理的顺序。涉及用户可见变化同步中英手册。
- [ ] 输出 `docs/engineering/acceptance/2026-12-18-antigravity-p1-rework-round4.md`。每行写明 H 编号、根因、生产入口和行号、失败用例名、修复前后结果、独立复审证据与遗留。列接手以来的实际文件差异、回归结果、人工范围及 Mac 写入门。任务达到自动化和代码门槛时只标“具备一次性人工验收条件”，未达到则列出未闭环编号，继续处理授权范围内可修的问题。
- [ ] 最终只回报告路径、H01–H10 完成与未闭环项、测试摘要和真实阻塞。**先交原设计会话独立复审，不在中途要求用户验收，不代用户勾选实机项，不提前宣布 P1 收官。**
