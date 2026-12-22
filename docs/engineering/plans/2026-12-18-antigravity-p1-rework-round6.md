# Antigravity P1 第六轮修复任务书 · J01–J10

> 给同一工作目录的新执行 Agent。使用 `executing-plans`，按下列顺序直接完成实现、回归、独立复审及交付。每项均可单独验收。用户在 P1 工程全部通过后一次性实机验收。本文件只记录修复要求，尚未执行。

**目标**　解决第五轮独立复审发现的 5 项阻断和 5 项重要问题。保证中断后仓库、索引、账本及工具状态可核对，恢复锁覆盖所有 MCP 写入口，公共资源管理不破坏其他工具。

**架构**　Tauri 2、Rust、SQLite、React 19、TypeScript。沿用 `skill_repo_operations`、现有部署与预设日志、MCP 恢复表。每种操作共用一条生产编排，测试注入临时 home、数据库、工具路径和故障点。不要另建一套测试业务流程。

**先读**　`AGENTS.md`、`docs/MASTER-PLAN.md` 适用章节、[总则 P1](../specs/2026-12-15-antigravity-integration.md)、[功能矩阵 R01–R10](../evidence/antigravity/功能证据矩阵.md)、[原计划 T1–T9](2026-12-16-antigravity-p1.md)、[第五轮报告](../acceptance/2026-12-18-antigravity-p1-rework-round5.md)、[人工手册](../acceptance/2026-12-16-antigravity-p1-manual-checklist.md)。第五轮报告的完成状态已被独立复审部分推翻。以下场景来自静态核查，须取得真实测试证据。

## 接手与执行规则

- [ ] 在 `<repo>` 核对 `git rev-parse HEAD`、`git status --short --branch --untracked-files=all`。预期 `docs/antigravity-integration-spec`、`ffa43fcb`。为相关文件保存接手摘要，覆盖未跟踪文件。保护已有成果，禁止 reset、clean、切分支、提交、推送、改总规、操作 GitHub。总规若有冲突按项目规则停下报告。
- [ ] 按 **J01 → J02 → J06 → J07 → J04 → J03 → J08 → J05 → J09 → J10** 执行。编号对应复审问题，顺序按依赖排列。每项先派 `test-engineer` 写反例，主 Agent 改实现。修前、修后使用同一命令，记录用例名、执行数、失败断言和修后状态。若现场已修，给出反例通过证据。禁止删测试、弱化断言、吞错、隐藏功能或用零用例销账。
- [ ] 仅用临时目录、合成数据、可关闭重开的文件 SQLite、前端 mock。禁止启动真实宿主或触碰日常配置、凭据、真实账本。并发用屏障或通道，超时只作死锁保护。中断测试用隔离测试子进程在命中断点后退出，或在生产步骤之间直接停止且跳过补偿。**重开前证明日志和磁盘仍处于目标阶段**，重开后走生产恢复两次并比较结果。`repo_tx.rs:891–936` 的返回 Err 可能已触发同步补偿，保留为普通失败用例，不能代替崩溃测试。
- [ ] Windows 保持事件触发式受管复制，启动及普通重扫不重建宿主副本。macOS 正式 Skill 写入关闭，全局 MCP 独立可用。Antigravity Plugin 只读，其他工具原功能保留。不得扩展 P2–P4。保留 I01 单次加锁、旧 revision 拒绝、新旧部署身份保护、混合预设、纯 Skill 与无关 MCP 解耦。

以下 Rust 路径相对 `src-tauri/src/`。`AG/` 指 `services/resource/antigravity/`，`DAO` 指 `database/dao/antigravity.rs`。行号按第五轮交付，修改后按函数名定位。每项第一步写并运行反例，最后一步按下文命令复跑。代码片段为关键约束，按现有类型落地。

## 专项一 · 仓库与索引

### J01 · 阻断 · 单实例准入后才允许恢复

**入口**　`lib.rs:153–164,654–695`、`services/skill/repo_tx.rs:575–605`、`DAO:782–790`。当前启动先恢复和派发维护，随后才注册单实例插件。进程内 Mutex 无法阻止第二个进程回滚正在提交的包。

- [ ] `agy_r6_j01_` 在 A 的 `new_placed` 暂停，用同一临时库的独立连接模拟 B 二次启动被拒。记录 B 的恢复、回填、扫描、导入、补链调用数及 A 的日志、目录身份。另测提交前日志被移除或阶段被改变。
- [ ] 将恢复及后续维护放到已获得主实例资格的启动回调，核实 Tauri 插件真正完成准入的时点。主实例同步恢复完才放行相关 IPC 和维护。恢复失败时只读诊断可用，所有涉及冲突对象的更改均拒绝。若使用跨进程锁，写入方和恢复方必须参加同一互斥。
- [ ] 安装和卸载提交均在原 SQLite 事务中执行条件更新，绑定操作 ID、预期阶段和未提交状态。`UPDATE skill_repo_operations SET committed=1, phase='committed' WHERE op_id=?1 AND phase=?2 AND committed=0` 必须影响恰好一行，否则回滚扩展变更并报告冲突。阶段推进不可用 upsert 复活已丢失的操作。
- [ ] 验收 B 零维护、零写入，A 正常提交 A2。日志缺失或错阶段不得报成功。另测 A 真正退出后新主实例能恢复，复跑 `agy_r5_i01_`、`agy_r5_i02_`。交代自动化覆盖的准入边界，插件实机行为单列。

### J02 · 阻断 · StoreIndex 写入中断不能破坏整份索引

**入口**　`services/manifest/store.rs::add_entry_at / rollback_entry_at / remove_entry_at`，尤其 85、132、151、171 附近。直接写正式文件会先截断。`linker/mod.rs:267` 的固定 `.tmp` 不能直接满足排他创建要求。

- [ ] `agy_r6_j02_` 用 A、B 两条记录，分别在新增、升级、卸载、回滚时注入临时文件半写、同步失败、替换失败、替换后进程退出。另测原文件缺失、损坏、槽位占用、写入期间另一条目变化。
- [ ] 三个入口共用读改写流程，锁覆盖读取至替换。以同目录唯一临时文件 `OpenOptions::new().write(true).create_new(true)` 写完整字节并 `sync_all`，确认正式版本仍符合预期后按平台原子替换，按平台支持同步父目录。保护原权限，禁止先删正式文件或异常时按空索引重建。冲突时保留外改，不清理其他操作的临时文件。
- [ ] 验收替换前中断正式字节保持原样，替换后中断得到完整可解析新版，重启按提交标记恢复。B 及无关字段保留。保留原卸载 `installed=false` 契约。证明 Windows 已有文件替换路径可编译，实机结果另列。

### J06 · 重要 · 回滚只撤销自己的变更，缺失不能销账

**入口**　`services/skill/repo_tx.rs::recover_repo_ops` 219–391、`services/manifest/store.rs:89–152`、`DAO::SkillRepoOpRecord`、`database/schema.rs`。当前所有未提交操作无条件回写旧条目，且部分 `symlink_metadata(...).is_ok()` 将读取失败当缺失。

- [ ] `agy_r6_j06_` 在 `prepared` 尚未写索引、写索引后未提交两个阶段分别外改同 ID。再测外改其他 ID、首次安装原本无条目、`old_moved` 后目标与备份均缺失、读取失败、备份被不同类型对象替换。
- [ ] 写入前在现有日志保存该条目旧态和本次预期新态，区分文件不存在、条目不存在、条目存在。恢复先验证整个现场再动手。判定规则如下，比较实际持久化的条目内容，不能仅比较 ID。

```text
当前 == 旧态          → 索引不动
当前 == 本次预期新态  → 仅恢复该条目，保留其他条目
其余或无法核实        → 保留现场及日志，报告冲突
```

- [ ] 文件探测只把 `ErrorKind::NotFound` 视为不存在。覆盖更新或卸载时原件和备份均缺失，保留 staging 和日志。仅当原件身份及摘要匹配旧态且备份已无时，才可认定目录已恢复。已提交清理也必须匹配预期类型、身份及摘要，禁止目录被替换成文件后直接 `remove_file`。旧库增量迁移，缺证据的旧日志保守保留。
- [ ] 验收连续两次启动不会覆盖外改、误删暂存包或提前销账。无冲突时提交前恢复 A1，提交后保持 A2；文件、索引、扩展行、日志和备份五者分别断言。

## 专项二 · 公共卸载

### J07 · 重要 · 按资源种类绑定实体，修复其他工具回归

**入口**　`commands/resource.rs:487–715` → `src/components/resources/ResourceKindDialog.tsx:563,756` → `commands/manifest.rs:56–115,123–141,275–417,515–550,689–698`。另查 `services/skill/mod.rs:173–222`、`services/plugin/mod.rs:279–287`、`AG/deploy.rs:743–750`。先固定卸载对象，供 J04、J03 全程复用。

- [ ] `agy_r6_j07_` 分别从安装或真实登记开始，按 UI 传入的名称走卸载。每行至少一条正常和一条冲突断言。

| 夹具                                                               | 修改要求及通过标准                                                                                                                                                       |
| ------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| 普通 Plugin 目录仅有 `mam.json` 和插件载荷                         | 将通用目录摘要与 Skill 入口检查拆开。Plugin 可卸载，Skill 继续要求 `SKILL.md`。链接、未知目录、套件父目录不得被递归误删。                                                |
| Manifest MCP `mcp/demo/`、普通 `mcp/demo.json`、两者同名并存       | 将 Manifest 目录纳入解析。按登记路径、Manifest ID、索引确定唯一实体。移除 `mcp_extra_dir` 猜路径递归删除。无法区分时零写入，能区分时只处理已核实对象。                   |
| Manifest Skill `id=demo`、展示名不同、普通工具按 `skill-demo` 分配 | 区分实体 ID 和工具分配键，按真实路径和登记归属取分配。另建独立 Manifest `id=skill-demo`，不能连带删除，归属不明就拒绝。                                                  |
| Windows 普通 Skill 分配给 AG 后撤销，再从仓库卸载                  | 用隔离引擎生成真实 `enabled=0` 记录。无任何有效引用后允许卸载并清理已证明归属的失效行，不再调通用 AG 停用。活动、禁用快照、预设基底、未完成事务仍拒绝，含 `force=true`。 |
| Claude/Codex 常驻 Skill、普通常驻 Plugin、停用后被用户放回实体目录 | 保留手动停用守卫。生命周期结束的卸载按基线级联清常驻，失败恢复原标记。历史禁用行不能授权删除实体目录，非自有链接与用户文件原样保留。                                     |

- [ ] 统一返回已验证的 `ResolvedUninstallTarget`，包含种类、唯一路径、实体 ID、索引 ID、已核实分配及常驻范围。解析失败不能 `unwrap_or_default()` 当无登记。`force` 只确认共享链接影响。验证引用后才允许进入 J04。J03 完成后再跑本表全套生产路径。

### J04 · 阻断 · 卸载先写日志，重启可重复恢复

**入口**　`commands/manifest.rs:541–586,660–718`、`services/skill/repo_tx.rs:224–305`、`DAO`。目前 `rename` 在持久化日志之前，崩溃后找不到原件。

- [ ] `agy_r6_j04_` 使用 J07 的普通文件、Skill 和 Plugin 目录。断在写日志前、写后未移动、移动后未推进阶段、已迁回未销账、提交后未清理。单测日志写失败、恢复重命名失败、原位置重占、备份同摘要不同身份、双缺失。
- [ ] 复用 `skill_repo_operations`，先持久化 `uninstall_prepared`，包含原位置、唯一备份位置、类型、身份、摘要、索引恢复依据和 J03 工具恢复关联。复核后同卷无覆盖移动，验证备份再条件推进 `uninstall_moved`。数据库删除与提交标记同事务。原文件与目录均须可验证，不能以空摘要放行文件删除。
- [ ] 恢复根据实际现场判断，不能仅凭阶段猜测。未提交且原件完好、备份无，确认未移动或已还原。仅备份完好时安全迁回。两者都有、均无、身份冲突、读取错误一律保留并报告。已提交只清自有备份，不复活资源，不触碰新占位。清理失败保留路径及日志，回执明确业务已提交。
- [ ] 验收每个断点重开两次结果一致，不靠扫描并删除 `.agm-*` 猜测归属。日志写失败时原件仍在。恢复中再次中断也可继续。

### J03 · 阻断 · 生产卸载与测试共用一条可补偿流程

**入口**　`commands/manifest.rs::uninstall_resource / uninstall_resource_prod / uninstall_resource_core` 433–718、724–826，反例测试 1840–1865。`std::ptr::eq(db, &*DB)` 分叉导致真实工具已被清理，内部测试却只运行无副作用回调。

- [ ] `agy_r6_j03_` 构造两个普通工具，首个确实断开临时链接并改变分配状态，第二个失败。另测 MCP 配置变更、索引损坏、工具目标或 Layer 3 清理失败、索引提交失败、数据库失败、首工具完成后进程退出。记录每一步触发次数，不能只数数据库行数。
- [ ] 移除按全局 DB 指针分叉和生产空回调。IPC 与隔离测试调用同一编排，仅注入路径、连接与工具 I/O。变更锁只取一次，持 DB 锁时禁止调用内部重新取 DB 的函数。全程使用 J07 的唯一解析结果，写前校验快照未过期，不在后半程按名称重新选目标。

```text
解析一次 → 引用、常驻、共享确认、索引、工具现场全部预检
→ J04 持久化恢复依据 → 安全暂存 → 逐工具执行并记录进度
→ J02 条目变更 → 数据库及提交标记同事务 → 核验清理
```

- [ ] 首次副作用前记录可逆信息，涵盖工具链接指向、相关层级、分配 enabled/link_status、常驻及配置条目。工具需读原包时提前准备必要数据。敏感备份仅用受限本地文件，日志不存配置正文。失败逆序补偿，外部已变时保留并指出未恢复项和重试依据。中断在工具已改但进度未记时也能按前后态核对。检查 `services/skill/mod.rs:215–222`，断链失败必须传播，已不存在可按幂等处理。
- [ ] 验收预检失败零工具写入。第二工具失败后首工具文件、链接指向、配置、分配字段和常驻标记逐项恢复，仓库与索引一致。若确认不了归属则保留冲突，不能回报已恢复。正常成功重启无悬空链接或幽灵登记。复跑 J04、J07、`agy_r5_i04_` 和 `agy_r5_i05_`。

## 专项三 · MCP 恢复与告警

### J08 · 重要 · 人工恢复记录可靠落库及旧数据迁移

**入口**　`commands/antigravity.rs:142–161,267–272`、`DAO:592–600,659`、`services/mcp/antigravity.rs::manual_recovery_error`、`AG/preset.rs:3026–3033,3799–3806`、`src/lib/antigravityRecovery.ts:89–110`、`src/lib/api/antigravity.ts:77–80`。

- [ ] `agy_r6_j08_` 测普通写入、预设返回 Err、Ok 中多条 failures/conflicts、SQLite 写失败和路径 `测试 目录;A`。用真实 serde 反序列化旧格式 `{"target":"正式文件","preserved":"留存文件","reason":"first_swap_failed"}`，前端测试同步覆盖迁移失败与重试。
- [ ] 从冲突产生处传结构化对象，复用同一落库函数。路径不按分号截断。检查写入结果和条数，禁止 `let _ =`。写库失败时明确告警并阻止后续写入，确保重启仍能从耐久依据重建锁。可在可能产生冲突的交换前先持久化待核对意图，写不成则零交换，正常完成只清对应意图。禁止将配置、凭据、原始异常正文写入恢复表。
- [ ] 旧记录用专用输入类型或 serde 默认值，后端生成键和时间。批量迁移可重复，核实全部保存后才移除旧数据。失败时面板保留记录和阻断，空列表不能清掉待迁移项。同步 `src/tauri-mock.ts` 和类型。
- [ ] 验收打断写入后重开 SQLite，清空浏览器态，后端仍阻止同文件写入，所有留存路径可查。无冲突操作不产生永久锁。

### J05 · 阻断 · 自动恢复也必须遵守 MCP 人工恢复锁

**入口**　`AG/actions.rs:3824–3828` → `AG/preset.rs::recover_unfinished_preset_engine` 2073–2115 → `rollback_applied` 1896–1922。应用 2300、恢复默认 3869 也先恢复旧批次，再检查人工锁。

- [ ] `agy_r6_j05_` 建未完成 MCP 步骤、匹配写后摘要的正式文件、原始备份与未确认恢复记录。分别从启动扫描、实际可达的重扫、应用、恢复默认进入。对照无锁、纯 Skill 无 MCP 基底、已有 MCP 基底切纯 Skill、读取恢复表失败。
- [ ] 在恢复引擎处理第一个副作用前，根据未完成步骤及基底判断是否会写 MCP。命中同文件人工锁或无法读取锁时，保留整个相关批次、备份和日志，不执行部分回滚。核对所有 `restore_from_snapshot_if_current` 和预设文件写入点。自动恢复产生的新冲突也走 J08 落库。无关纯 Skill 路径不得读取损坏的 MCP 文件。
- [ ] 验收锁定时正式文件逐字节一致，写入计数为零，不把步骤标成已回滚。解除后仍核验原始及当前摘要，仅在归属成立时恢复一次。外部另改继续保留。不得以关闭全部启动恢复通过测试。

### J09 · 重要 · 两个确认入口绑定同一版本和同一批记录

**入口**　`src/components/presets/PresetList.tsx:141–189`、`src/components/resources/AntigravityResources.tsx`、`src/lib/antigravityRecovery.ts:119`、`commands/antigravity.rs:166–204`。预设页未传 revision，后端允许跳过版本检查且清锁早于查询基底。

- [ ] `agy_r6_j09_` 与 `tests/antigravityPresetIntegration.test.tsx` 同时挂载两个面板。显示 A 后外改成 B 再确认，另测新增一条冲突、同键更新、缺少版本或键、基底查询失败、晚到旧响应、重读失败。
- [ ] 两页复用确认逻辑，提交用户核对时看到的 revision 和完整恢复记录版本集合。不得在点击时静默换成最新版本。后端拒绝省略或空校验参数，按现有文件不存在契约明确表示缺失。读正式配置、核对记录集合与版本、查预设基底全部成功后，事务内只删除已核对记录并校验行数。新冲突不能被旧窗口清除。
- [ ] 验收失败保留锁和草稿，显示变化并要求重新核对。预设页成功确认后资源页保留旧草稿但标记过期，重新核对后才可保存。预设基底锁继续独立生效。确认本身不替用户选版本、不写配置、不删留存文件。

### J10 · 重要 · 预设撤销和恢复默认保留结构化告警

**入口**　`AG/deploy.rs:2282–2296,2512–2532`、`AG/preset.rs:2546–2554,3989–3995`、`AG/actions.rs`、`services/preset/mod.rs`、`commands/preset.rs`、`src/components/resources/AntigravityCleanupWarningsBanner.tsx`、`PresetList.tsx`、`AntigravityResources.tsx`。

- [ ] `agy_r6_j10_` 从预设切换停用、恢复默认撤销两条生产入口触发业务已提交后清理失败。覆盖目标存在和原本缺失分支，只有实际有残余才报。另测迁移、直接撤销、重启仍有残余、多条不同路径及正常无告警。
- [ ] 复用已有返回详情的撤销实现，保留严格存在与缺失前态约束。两条路径完整传递 `cleanup_warning_details`，禁止 `.map(|_| ())` 丢弃结果或从翻译文本反解路径。核对预设整体回滚时的最终状态，不能把已撤回的步骤显示为业务成功。
- [ ] 在 `tests/antigravityResources.test.tsx`、`tests/antigravityPresetIntegration.test.tsx` 验证 IPC 到界面。每条包含 `extensionId`、`operation`、真实 `residuePath`、脱敏 `reason`、`businessCommitted`。中英显示一致，复制中文、空格、分号路径逐字匹配。重复刷新不重复报同一项，不诱导重新执行已提交动作。

## 回归与交付

- [ ] 每个 J 项先运行对应 Rust 过滤器。示例为 J01，其余替换为对应的 `agy_r6_j02_` 至 `agy_r6_j10_`。前端标题含 J 编号。修前要得到行为失败，修后所有对应项非零且通过。

```bash
cargo test --manifest-path src-tauri/Cargo.toml --lib agy_r6_j01_
pnpm exec vitest run tests/antigravityMockContract.test.ts tests/antigravityPresetIntegration.test.tsx tests/antigravityResources.test.tsx tests/applyConfirmDialog.test.tsx tests/presetEditDialog.test.tsx tests/presetList.test.tsx
```

- [ ] 最终并行派发 `code-reviewer` 分审三个专项，`test-runner` 跑全量。审查覆盖未跟踪文件、真实入口、其他工具、前端与测试分支差异。重点核查 H04 部署计划和操作阶段不一致时不得盲回滚，H06 撤销后重建不复用旧令牌，I01 重扫不重入。发现问题后修复并按最终状态复跑、复审。不能由普通 research 代理代签。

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

- [ ] 修订[人工手册](../acceptance/2026-12-16-antigravity-p1-manual-checklist.md)。M18 只在隔离夹具可用时观察，去掉 macOS 纯 Skill 可应用的误导。M19 的真实 Skill 清理告警移至 Windows 有条件项，Mac 只读展示须有预置夹具。故障注入、数据库操作与崩溃制造由自动化承担。补入正常撤销后卸载及普通 Plugin 回归。先恢复默认预设再清理，所有实机项保持未勾选。用户行为变化同步 `docs/product/manual/{zh,en}/09-resources.md`、`10-presets.md`。
- [ ] 输出本地交接报告 `docs/engineering/acceptance/2026-12-18-antigravity-p1-rework-round6.md`，不提交。逐项列 J 编号、生产入口和行号、修前失败、修后结果、实际副作用和重启证据、复审意见与剩余限制。附实际改动文件、命令计数、告警、未执行项。分别说明普通 Err、真正中断、交叉编译与实机证据。不得将无法回滚的部分清理自行裁定为可接受降级。
- [ ] 最终仅回报告路径、通过和未闭环编号、回归摘要及真实阻塞。交原设计会话独立复审。不得在中途安排用户验收，不代勾实机项，不提前宣布 P1 收官。
