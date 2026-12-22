# Antigravity P1 第三轮定向返工任务书

> 给同一工作目录的新执行 Agent：请直接完成本文件 G01–G09 的实现、测试、独立复审和交付报告。不要只回计划。实机操作由用户另行验收。本文件是修复要求，尚未执行。

## 一、接手范围

1. 读 `AGENTS.md`、`docs/MASTER-PLAN.md` 适用章节、[总则 P1](../specs/2026-12-15-antigravity-integration.md)、[执行计划 T1–T9](2026-12-16-antigravity-p1.md)、[矩阵 R01–R10](../evidence/antigravity/功能证据矩阵.md)、[第二轮报告](../acceptance/2026-12-17-antigravity-p1-rework-round2.md)和[人工手册](../acceptance/2026-12-16-antigravity-p1-manual-checklist.md)。第二轮报告的零问题结论未通过独立复审，尤其不能据其第 2 节认定 Manifest 已覆盖。
2. 预期工作区为 `<repo>`，分支 `docs/antigravity-integration-spec`，基线 `ffa43fcb`。以现场为准。先记录 `git status --short --untracked-files=all`、`git rev-parse HEAD`，将本次涉及文件的接手版本或摘要另存至任务临时目录，包含未跟踪文件。不能只看 git diff。不得切分支、覆盖他人改动、reset、clean、提交、推送、合并或操作 Issue。不得修改总规。
3. 仅修 P1。Windows 保持事件触发式受管复制，Mac 正式 Skill 写入保持关闭；Mac 全局 MCP 独立可用。Plugin 只读，含插件预设继续零写入拒绝。保留已修复的 F4 纯 Skill 预设与无关 MCP 解耦。不要将重扫改为重建或覆盖，不增加后台监视器。
4. 使用 `executing-plans`，按项目分工由主 Agent 修改实现，`test-engineer` 补回归测试。各项先在当前代码上取得失败证据，修复后重跑。若现场已修，用实际调用链和防回归用例说明。严禁改弱断言、吞错误、隐藏功能、扩大清理范围或靠重试掩盖故障。
5. 只用临时目录、内存或独立 SQLite 和合成配置。禁止启动真实 Tuvis、Antigravity、agy、访问日常配置及真实账本。并发断点用测试专用钩子或注入式文件操作，禁止靠 sleep 碰时序。需要跨重启时用临时库重新打开连接，恢复至少运行两次。复核文件内容、目录身份、分配与部署行、操作日志、备份清理五方面，不能只断言报错字符串。

**路径约定**　下文 `AG/` = `src-tauri/src/services/resource/antigravity/`，`MCP` = `src-tauri/src/services/mcp/antigravity.rs`，`DAO` = `src-tauri/src/database/dao/antigravity.rs`。行号按复审时工作树，优先按函数名定位。Rust 新测试名使用 `agy_r3_g01_` 至 `agy_r3_g09_` 对应前缀；前端沿用现有用例文件。只实现必要改动，公共逻辑抽取一次。

## 二、逐项修复

建议顺序 G01 → G02 → G03 → G04 → G05 → G06 → G07 → G08 → G09。G01/G02 保护文件归属，G03/G04 关闭仓库旁路，G05–G09 处理撤销、备份及产品显示。每项单独销账。

### G01 · 阻断 · F1 暂存目录身份被二次认领

**位置**　`AG/deploy.rs` 的 `deploy_skill_engine_inner` 813–877、`migrate_skill_engine_inner` 1100–1163、`commit_deployment_tx` 496–529，`DAO::set_operation_identity_conn` 351–360。

**复现**　普通部署或迁移已将暂存身份 A 写入计划和操作表，进入 `prepared` 或 `migrate_prepared`。将暂存目录移走并放入内容完全相同、目录身份不同的 B。当前放置前再次读身份并覆盖操作表，B 可被认领为受管目录，恢复时又与计划中的 A 不一致。

- [ ] 在首次身份持久化后、正式 rename 前增加确定性断点。保持 A 仍存在以避免 inode 重用，断言 A 与 B 摘要相同、身份不同。分别覆盖首次分配、原作用域更新、跨域迁移。
- [ ] 首次核验的 `plan.new_identity` 是本次操作的固定依据。首次保存计划和操作身份应保持一致。删除放置前重复签发身份的路径，改为比较实际身份、计划身份和持久化身份；同一操作存在不同值时拒绝继续。不要破坏下一次合法新操作的登记。
- [ ] 放置前、放置后、提交及恢复都沿用同一身份；缺失、冲突、不可读时保留现场和可重试日志，不认领或删除 B。旧目标已移走时，能安全恢复则恢复，否则明确指出备份和阻塞原因。
- [ ] 验收：B 不进入部署账本，不被撤销或恢复清理误删。正常更新和迁移仍成功。中断后连续恢复不扩大作用域、不生成第二份分配。

### G02 · 高 · F1 隔离后删除前缺少内容复核

**位置**　`AG/deploy.rs::cleanup_verified_residue` 382–437 及其部署、迁移、撤销和恢复调用方。

**复现**　首次摘要匹配后，原地修改目录内配套文件，目录 ID 不变。现有代码隔离后只复核身份，仍会递归删除。

- [ ] 在隔离移动后、最终删除前注入内容变更，另测目录替换、文件不可读、原路径被重新占用。测试必须证明至少一个样本目录 ID 未变而摘要已变。
- [ ] 在隔离位置重新核验受管路径、目录类型、原始身份和内容摘要。任何检查失败均不得删除或覆盖新的原路径。记录隔离位置与可恢复依据，防止下一次因原槽位为空就把冲突当作清理成功。可沿用恢复日志或独立残留记录；禁止扫描清空整个工作目录。
- [ ] 验收：外部独有内容在两次恢复后仍存在且能定位；已提交操作不得复活旧资源。正常匹配的残余仍可清理，清理失败与业务提交结果分开报告。

### G03 · 高 · Manifest 安装绕过仓库更新及同步

**位置**　`src-tauri/src/commands/manifest.rs::install_resource_from_manifest` 31–81、`src-tauri/src/services/skill/mod.rs::install_skill` 13–88、`src-tauri/src/commands/resource.rs::import_native_resources`、`AG/actions.rs::ensure_repo_overwrite_allowed` 与 `sync_assigned_for_skill_ids`、`src/lib/api/manifest.ts`、`src/components/resources/ManifestInstallDialog.tsx`、`ResourceByKindView.tsx`。

**复现**　仓库目录 `demo` 已分配，副本返回 A1。从 Manifest 安装同一 `id=demo` 的 A2，显示名故意与目录名不同。该入口直接递归复制，绕过正常写入锁、未完成批次检查与更新后同步，界面仅刷新仓库查询。

- [ ] 在可注入 home/连接的生产核心上跑真实 Manifest 安装流程，覆盖新装、更新、同内容、已有副本外改、未完成预设或启停批次、无法验证的快照备份。使用合法合成 Manifest 与带相对资源的技能包。
- [ ] 将 Skill 类 Manifest、普通安装和批量导入接到共同的变更保护。按后端实际仓库路径解析规范技能 ID，避免使用展示名或重复加 `skill-`。锁只获取一次，锁内使用传入连接，避免再次获取全局 DB 或非重入锁。所有保护在首次写文件、索引或数据库之前完成。保留 MCP/Plugin 既有行为。
- [ ] 需要覆盖同名源时先核对是否允许更新，保留未接管项；新包准备失败不能损坏旧包。成功后仅对这次实际变化、已分配且允许写入的技能触发一次同步。结构化返回同步成功、待同步及冲突，前端消费并刷新专属面板，不能只写日志。保持原 Manifest 元数据和索引契约。
- [ ] 验收：A1→A2 事件更新到正确作用域，另一技能和未选端不变；外改不覆盖，状态清晰；未完成批次及唯一恢复源受威胁时零写入。Mac 写入门关闭时不能借 Manifest 写入宿主。

### G04 · 高 · 卸载漏查禁用快照、预设基底以及读取失败

**位置**　`src-tauri/src/commands/manifest.rs::uninstall_resource` 189–218、`resolve_ssot_paths` 86–105、删除循环 306–350，`DAO` 的 `get_deployment_conn`、`list_disabled_deployments_conn`、`list_base_deployments_conn`，`AG/actions.rs::source_for_disabled` 与 `classify_enable_record`。

**复现**　分配仅 CLI 的 A，禁用工具后活动部署已撤销但仍有禁用快照；或切到不含 A 的预设，A 仍由基底引用。通用卸载只查询活动行，查询错误经 `.ok()` 当成无引用，可能删掉源和分配记录。恢复时可能重新出现用户已卸载的技能或缺失源。

- [ ] 同时测试活动部署、禁用快照、预设基底、未完成部署/预设/启停恢复引用和无引用六类情况。加入 `force=true`、Manifest `id != name`、数据库查询失败及卸载与分配并发的对照。
- [ ] 在任何常驻项、分配、文件或索引变更前，用与 G03 相同的互斥边界确定真正会删除的仓库目标，按实际目标及兼容 ID 查引用。引用存在时拒绝，并提示从哪个入口恢复或解除。无法核实则返回明确错误，不能吞掉数据库错误。`force` 仅保留原有共享入口确认语义，不能越过 Antigravity 引用保护。
- [ ] 验收：拒绝时整个文件树、分配表、快照和索引不变。恢复工具或预设后原技能和作用域仍在；正常撤销全部引用后可卸载。未启用 Antigravity 的其他工具保持原卸载行为。

### G05 · 中 · F2 源缺失且无部署记录时重复读取可能 panic

**位置**　`AG/actions.rs::Action::Disable` 589–602，`repo_source_state`、`source_digest_of_repo`、`list_repo_sources`。

**复现**　旧页面发出撤销请求，部署记录已经消失。第一次读源失败，第二次读之前源恢复，现有 `unwrap_err()` 会对成功结果解包并触发 panic。

- [ ] 以单次读取结果完成分支，缺部署时返回已定义的未分配或过期错误。消除为构造错误而二次访问文件系统及强制解包的行为。
- [ ] 用可计数的读取替身或抽出纯判定函数覆盖首次失败、后续恢复的条件，核对不再二次取源。复跑第二轮 `agy_actions_f2_` 用例，保证有部署而源缺失仍能按列表 revision 安全撤销，目标被外改时仍拒绝。
- [ ] 验收：旧请求不 panic、不改文件或账本、不误撤销新部署。

### G06 · 高 · F3 快照期间发生配置变化仍会遗留 MCP 原始备份

**位置**　`AG/preset.rs::apply_preset_engine_inner` 2377–2449、`MCP::snapshot_to_backup` 1082–1099、`snapshot_to_new_backup` 及启动恢复清理。

**复现**　最后一次预检后、备份读取前，外部把 A 改成 B，或原本文件不存在但此时被创建。当前逻辑先写 `mcp-original`，再比较摘要，失败早于局部清理清单赋值，留下未登记的完整配置。

- [ ] 在快照读取前确定性注入 A→B、无→有、有→无；生成普通合成字段，不用真实密钥。检查整个批次目录和基底文件，不只检查返回错误。
- [ ] 让快照函数接收预期存在性和摘要，读取一次并核对这批实际字节，匹配后才将同一份字节排他写入目标。禁止检查后重新打开源复制。预期不存在且确实不存在时不生成备份。不得通过放宽清理白名单删除未知内容。
- [ ] 保留第二轮提前登记 `run_start` 的修复，核对初始化失败、Skill 步骤失败、崩溃重启三条路径。已写入且有可信记录的本批备份应清理，未验证归属的外部备份必须保留并报告。纯 Skill 路径不能读取无关 MCP 配置。
- [ ] 验收：变动时拒绝应用，外部最新文件逐字节不变，运行目录内没有本批误建的 `mcp-original`。复跑 `agy_preset_f3_` 与 `agy_preset_f4_`。

### G07 · 高 · F5 同页应用或恢复预设后，MCP 编辑锁不刷新

**位置**　`src/components/presets/PresetList.tsx::doRestore/confirmApply` 121–201、`src/components/resources/ExtensionList.tsx` 77–80、`AntigravityResources.tsx` 406–415、`src/lib/api/antigravity.ts::notifyAntigravityChanged`。

**复现**　同一页面同时挂载资源面板与预设列表。应用含 MCP 预设只失效 `ACTIVE_PRESETS_KEY`，资源面板保留旧 `lockedByPreset`。恢复默认后可能继续禁用。

- [ ] 在 `tests/presetList.test.tsx`、`tests/antigravityResources.test.tsx` 或新增 `tests/antigravityPresetIntegration.test.tsx` 挂载真实两个组件，mock IPC 的实际状态变化，不只断言事件被调用。
- [ ] 复用现有变更通知或统一查询失效，在 Antigravity 应用、切换、恢复请求结束后回读正式状态。覆盖成功、返回 conflicts/failures、异常及过期预览。不要依赖重新挂载或用户刷新，不根据按钮意图乐观解锁。仅预览或取消不发写请求，避免循环刷新。保留后端 `ANTIGRAVITY_MCP_PRESET_LOCKED` 门禁。
- [ ] 验收：同页未锁→应用含 MCP 预设→新增、编辑、启停、删除均受限→恢复默认→可编辑。保存中的草稿不丢，旧异步响应不能逆转锁。纯 Skill 且无 MCP 基底时始终可编辑。其他工具不触发无关刷新。

### G08 · 高 · F6 连续并发冲突信息被本地化覆盖

**位置**　`MCP::compensate_restore` 812–865、调用处 925–958、`src/components/resources/AntigravityResources.tsx` 522–546、`src/lib/invokeError.ts` 47–53、`src/i18n/locales/{zh,en}.json`、`tests/antigravityResources.test.tsx`。

**复现**　连续外改时最新版本保存在独立槽位，正式路径可能保留较早版本。后端返回包含路径的 stale/readback 错误，前端格式化为普通“拒绝覆盖”或“回读失败”，用户看不到哪个文件需要恢复。

- [ ] 扩展 `agy_mcp_f6_`，从生产写入调用方跑到 IPC 错误，不仅调用内部函数。增加前端中英文展示用例，覆盖连续竞争、普通过期、回读失败和路径含空格/中文。
- [ ] 为需要人工恢复的冲突提供独立错误码和可解析的结构化字段，至少区分正式位置、留存版本位置、处理建议。调用方不可再用普通码前缀遮盖。保留第二轮停止盲目交换、保全各版本的逻辑。不要将 MCP 内容、认证信息或未过滤的原始错误整体显示。
- [ ] 在新增、编辑、启停、删除及预设相关错误入口检查传播。专用冲突显示持久提示和可复制的恢复位置，不允许沿普通过期流程直接刷新 revision 再提交。普通 stale 仍可保留草稿并重新核对。错误码和文案中英对齐。
- [ ] 验收：用户能看出“正式文件未必是最新版本”，并定位保留的版本；UI 不误报已恢复，不额外写入。`node scripts/check-error-codes.mjs` 和 `pnpm check:i18n` 通过。

### G09 · 中 · F7 预览把删除 MCP 配置展示为停用

**位置**　`AG/preset.rs` 753–785、1011–1029，`src-tauri/src/services/preset/mod.rs`，`src/types/preset.ts::AntigravityScopeChange`，`src/components/presets/ApplyConfirmDialog.tsx` 116–149，`src/tauri-mock.ts`、中英文案和 `tests/applyConfirmDialog.test.tsx`。

**复现**　预设引入原来不存在的 MCP 服务 A，启用原来禁用的服务 B，切换到均不含二者的预设。执行对 A 为 Remove、对 B 为 Disable，确认弹窗却显示相同的“停用”。

- [ ] 用同一混合样本测后端预览和真实落盘，另测原本已启用的服务 C。前端消费同样数据，断言不同名称旁的动作文案，不只核对非空数组。
- [ ] 以实际 `McpOp` 生成动作，区分移除预设创建的配置、恢复禁用、保留原状态。新增和启用也应与真实操作一致。弹窗不得仅按空目标范围推断“停用”；检查通用汇总不要再把删除重复列作停用。保留已有 Skill 新增、停用、双向迁移的当前/目标范围与宿主影响。同步类型、Mock 和双语。
- [ ] 验收：A 明示移除并实际消失；B 明示恢复禁用、原字段保留；C 不误报删除。确认仍绑定原预览 revision，过期零写入，取消零业务写入。复跑 `agy_preset_f7_` 和确认弹窗测试。

## 三、验收与交付

- [ ] 分项从仓库根执行 `cargo test --manifest-path src-tauri/Cargo.toml --lib agy_r3_g01_`，按当前任务替换过滤串。每次确认实际执行非零用例。前端用 `pnpm exec vitest run` 加相应测试文件；补测 G07–09 时确保运行新增文件。保存每项修复前的失败原因和修复后结果，不把编译失败或过滤零项当作行为复现。
- [ ] 代码完成后并行派发 `code-reviewer` 与 `test-runner`。审查必须覆盖未跟踪文件，拿本任务书逐项找真实调用链和反例，检查生产入口、恢复路径、旧 IPC 与前端展示。发现问题修复后重跑相关回归并复审。不得只引用上轮报告。全量验证命令如下。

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

- [ ] 更新[人工手册](../acceptance/2026-12-16-antigravity-p1-manual-checklist.md)，补入 Manifest 更新与快照期间卸载拒绝、同页 MCP 锁刷新、MCP 移除与停用预览区别。故障注入仅归自动化。人工项全部不勾选，先恢复预设再清理资源。涉及用户行为变化时同步中英手册。不要覆盖历史返工报告。
- [ ] 输出 `docs/engineering/acceptance/2026-12-17-antigravity-p1-rework-round3.md`。逐行列 G01–G09、原问题映射、根因、生产入口与修复行号、失败用例名、修前/修后结果、独立复审结论、剩余限制。另列接手以来改动文件、实际命令与计数、警告、未执行项。Windows 交叉编译不能代替 Windows 运行。实机由用户验收，不等待用户操作。
- [ ] 最终只回报告路径、完成与未闭环编号、回归摘要和需要用户裁决的事项。执行者不得代替原设计会话宣布最终验收通过。
