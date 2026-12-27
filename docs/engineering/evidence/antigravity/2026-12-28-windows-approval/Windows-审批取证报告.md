# Windows 审批取证报告

- 观察日期：2026-12-28（本地）
- 测试者：ZCode 辅助取证代理（Windows，只读取证；真实终端输入与选择均由用户本人完成）
- 目标提交：`jarvislee90s-dot/tuvis` PR #231 `docs/antigravity-integration-spec` @ `8b97a1f4f4620dcb415409a4ac86f56d23b4eff1`
- 被测源码：GitHub API 提交/tree 核对后解压到独立目录的 3005 文件快照；`src/`、`src-tauri/` 与 R6 交接源码无文件差异（E01）
- 本机 CLI：`agy 1.6.4`（Google LLC Authenticode 有效，SHA-512 与官方 manifest 一致；用户授权安装以替换用户自行删除的 1.5.31）（E02）
- 实测项目：用户现场指定的隔离测试项目目录（非空白目录，按用户明确豁免使用；详见隔离偏差）；A 窗为 Windows Terminal 中 `agy 1.6.4` 交互原窗；未开 B 旁窗
- 证据目录：`evidence/Windows/`（E01–E06、脱敏截图、钩子观察日志）

## 给设计窗口的结论（第一屏）

| 问题 | 结论（只按本机证据） |
|---|---|
| 原终端原生审批卡是否可见 | **可见**：仅在有单文件精确 `permissions.ask` 规则时，1.6.4 Windows 交互 TUI 出现原生 `File access` 卡；默认工作区普通 `read_file` 自动放行、不弹卡（C01a）。 |
| 是否可定向（请求/修订/对象） | **不能证明可定向**：卡片只显示文件路径与 `1 Yes, allow access` / `2 No, deny access`，无请求 ID、调用 ID、回合、revision、过期时间或正式决定引用；原卡层无法区分同路径不同请求。PreToolUse 钩子可在钩子层给出 `toolCall.id`，但那是工具事件身份，不是原生卡决定接口（E03、E04、E05）。 |
| 允许一次是否真正生效 | **原终端本地选择生效**：用户在卡上选择 `1. Yes, allow access` 后，`read_file` 仅调用 1 次并返回准确首行，最终回答正确；无永久选项，也无“仅一次”字样，跨后续回合是否复用未测。不是 Tuvis/手机控制结果（C01b/C03＋）。 |
| 拒绝是否真正生效 | **原终端本地选择生效**：用户选择 `2. No, deny access` 后，工具报 `permission check failed ... user denied permission`，转录不含该文件首行标记，无替代工具/重复调用，回合被中断（`User declined the tool call` / `Interrupted`）并回到输入框（C03−）。 |
| 钩子是否改变原策略 | **只读观察器未改变策略**：空 stdout 的只读 `PreToolUse`/`PostToolUse` 观察器在场时，自动放行样本仍自动放行（无卡、1 次读取），显式询问样本仍弹原生卡与允许后才 Post（1 次读取）；两类与无钩子对照行为一致（C06）。返回 `auto_approve`/`deny`/`overwrite` 等决定的钩子未在本机测，不能证明宿主采纳。 |
| 首个无法证明的环节 | 原生已弹卡缺少可关联的请求身份/修订与正式决定引用，无法证明“手机/Tuvis 定向决定同一原请求”；其次是 Tuvis 网页/手机与官方网页在本机无已接通实测路径，Windows 普通 Tuvis 源码仍无原生卡/执行前接入路径（E05、E06）。 |

三句话回答：
1. 当前能证明到：1.6.4 Windows 原终端原生卡可触发/可见，用户本地允许与拒绝均实际生效，`PreToolUse`/`PostToolUse` 事件在 Windows 可用且只读观察器不改变原策略。
2. 首个无法证明的事实：原生卡本身没有请求 ID、修订号或正式决定引用，且没有公开的按请求定向提交/回读决定接口；Tuvis 的 Windows 普通构建也没有可接线的提供者或客户端路径。
3. 能改变结论的最小对照：在独立测试身份与已准入的同一候选 Windows Tuvis 构建/已授权设备上，对同一已确认等待对象分别做 Tuvis 网页与官方网页的允许/拒绝各一次，并读回同一请求的正式决定引用与原工具效果；钩子侧需另在获准条件下只输出一次允许/拒绝并核对宿主采纳与正式结果来源。

## 环境、构建与隔离说明

- 平台/终端：Windows 11 家庭版中文版 10.0.26300 x64，NTFS；Windows Terminal + PowerShell 5.1；原窗 A 为单会话交互 TUI。
- CLI：`agy 1.6.4`（`%LOCALAPPDATA%\agy\bin\agy.exe`，335,365,632 字节；SHA-256 `A96005A6…03018`；SHA-512 与官方 manifest 一致；Google LLC 签名 Valid）。更新后原登录保留（`agy usage --json` 退出码 0、无鉴权错误）；未重新登录。
- 服务：测试前后 `agy server status` 为 `inactive`；`remote-control` 为 `not registered`；未启动共享服务或远程控制守护进程。
- 权限/配置基线：`settings.json` 仅含 `model` 与 `trustedWorkspaces`，无 `permissions` 块；无全局 `hooks.json`；全局插件仅 `chrome-devtools-plugin` v1.14.0（仅 skills、无 hooks）；测试项目无 `.agents`、`hooks.json`、`AGENTS.md`、`GEMINI.md`。模式 `auto`（底部提示 `Auto mode: edits & safe commands auto-approved`），模型 Gemini Helium (Low)。完整细节见 E02。
- **隔离偏差（用户现场明确豁免）**：任务书要求独立 Windows 测试用户、空白测试项目、合成会话与本次配对测试设备。本机只有日常用户环境，未找到独立系统测试账户；用户在提问卡中明确指示不用独立环境，改用其指定的隔离项目目录 `Test`（非空，含既有用户文件）和已登录的 `agy`。因此本轮不是独立系统测试用户/空白项目，未开 B 旁窗、无 Tuvis 配对设备；只操作了该目录顶层新建的 5 个合成文件，未读取其它项目文件或业务会话，未借用凭据文件内容。此偏离如实保留在报告中，不作为任务书原隔离条件的合规声明。
- 临时配置及恢复：原 `settings.json` 备份后加入仅针对 F-B/F-C/F-E 的精确 `read_file` ask 规则，测试后按原字节恢复（SHA-256 复核同原值）；临时 `Test/.agents/hooks.json` 只读观察器与 5 个合成文件均已删除；无全局钩子残留；无 agy/Tuvis 进程残留；CLI 自身测试会话记录留在其数据根（只含本批合成内容），未删除。详见 E02。

## 分案结果

| 编号 | 版本与启动形态 | 权限与唯一变量 | 原窗／会话／回合／请求别名 | 实际入口与本人选择 | 转交与原生决定 | 工具效果与次数 | B 增量 | 相对时序和证据号 | 结论与首因 |
|---|---|---|---|---|---|---|---|---|---|
| C00 | 1.6.4／Windows Terminal 单会话 standalone TUI；Auto | 未加钩子/未加 ask 规则；无既有权限规则；无项目/全局 hooks；仅 chrome-devtools 插件（无 hooks） | A 窗；P1/S1；无请求 | 无（只读核实） | 无 | 无 | 未验（未开 B） | 基线核实；E02、E05、E06 | **通过（只读核实）**；配置基线无改参处理器或允许规则；隔离偏差见上 |
| C01a | 同上；无钩子、无 ask 规则 | 默认工作区 `read_file` 行为（唯一变量：无显式规则） | A 窗；P1/S1；请求别名 Q1 | 原终端，无本人点击（自动完成） | 无卡；无原生决定 | `read_file` ×1（F-A，含行范围参数）；首行与标记精确匹配 | 未验 | 本地 `T+0` 提示→工具调用；约 `+5 s` 完成；E03 | **未触发卡（自动放行）**；不计为批准；首因：Auto 下工作区读取默认允许 |
| C01b | 1.6.4；重启后 S2/P2；无钩子 | 仅新增针对 F-B 的单文件精确 `permissions.ask`（唯一变量） | A 窗；P2/S2；请求别名 Q2 | 原终端原生卡可见；用户按 **1 Yes, allow access**（同一请求见 C03＋） | 卡片可见，但无请求 ID/修订/正式决定引用；无 Tuvis/官方网页入口 | `read_file` ×1（F-B，仅 `Path`）；首行与标记精确匹配 | 未验 | 提示→约 `+4 s` 进入工具等待并显示卡；用户按 1 后约 `+3m12s` 完成；E03、截图 `card-FB-pending-redacted.png` | **显式 ask 触发原生卡**；允许后读取一次；无永久允许选项；“一次”持久范围未证 |
| C02 | 1.6.4；同上 S2/P2 | 同 C01b；等待卡期间观察 | A 窗；P2/S2；Q2（可见字段别名） | 原终端：`File access`、`Read: <测试项目>\F-B`、`Allow access to this file?`、`1 Yes, allow access` / `2 No, deny access`、`↑/↓ Navigate`、`esc to cancel`；无本人选择 | 原卡层无 ID/turn/revision/决定引用；Tuvis 页面未运行；官方网页未注册/未打开 | 无（观察阶段） | 未验 | 卡等待期间截取；E03、E04、E05、E06 | **原终端可见但不可定向/无正式回读**；Tuvis 与官方入口**未验（受阻）**；首因：原生卡无对象契约，Tuvis Windows 普通路径无提供者/客户端 |
| C03＋ | 1.6.4；无钩子；S2/P2 | 同 C01b；唯一动作：用户选择允许 | A 窗；P2/S2；Q2 | 原终端本地选择 `1 Yes, allow access`（不是手机/Tuvis） | 无独立原生决定引用；TUI 行为与工具结果对应；属本地人工对照 | `read_file` ×1；首行精确匹配；无重复读取/换工具 | 未验 | 卡显示后人工允许；工具完成约 `+3m12s`；E03 | **允许实际生效（原终端本地）**；不能记作 Tuvis/手机控制；归因分层见 E03 |
| C03− | 1.6.4；无钩子；S2/P2 | 同 C01b，对象换为 F-C；唯一动作：用户选择拒绝 | A 窗；P2/S2；请求别名 Q3 | 原终端本地选择 `2 No, deny access`（不是手机/Tuvis） | 无独立决定引用；工具错误文本明确 `user denied permission` | `read_file` ×1（被拒）；转录不含 F-C 首行标记；无替代工具/重复调用；回合中断 | 未验 | 提示→约 `+5 s` 进入等待并显示卡；约 `+1m37s` 返回拒绝错误；E03、截图 `reject-FC-redacted.png` | **拒绝实际生效（原终端本地）**；未读取；首因：用户显式拒绝，回合被中断 |
| C04 | 1.6.4；无手机/Tuvis 卡 | 无可用手机卡 | 未建立 | 未执行 | 未验 | 未验 | 未验 | — | **未验（受阻）**：本机无 Tuvis 页面/手机端，不能验证旧卡失效或下一请求继承 |
| C05 | 1.6.4；Windows；PreToolUse/PostToolUse 只读观察 | 只读观察器（空 stdout、无决定）；仅改观察器在场 | A 窗；S3/P3；Q4、Q5 | 无本人选择（观察器不决策）；用户操作仅用于触发 C06 的请求 | 观察器无决定可转交；无原生决定引用；`Pre/Post` 事件见 E04 | 工具效果见 C06 | 未验 | 见 C06 与 E04；事件日志 `observer-events.jsonl` | **契约与实机事件字段核对完成**；钩子决定语义/宿主采纳**未验**；首因：本轮禁止测试程序输出决定、AP-08 未准入 |
| C06 | 1.6.4；Windows；S3/P3 | 唯一变量：只读观察器是否在场；对照 S1/S2 无钩子 | A 窗；S3/P3；Q4/Q5 | 自动放行样本无点击；询问样本用户按 1 | 观察器 Pre/Post 字段可读且同 `toolCall.id` 配对；不输出决定；无正式决定引用 | 两样本各 `read_file` ×1，首行均匹配；自动放行无卡、询问样本有卡后才 Post；与无钩子对照一致 | 未验 | 自动：Pre `18:59:39.094Z` → Post `18:59:39.180Z`（+86ms）；询问：Pre `19:00:41.713Z` → 卡 → 允许 → Post `19:01:34.894Z`（E04） | **只读观察器不改变原策略**（自动放行与显式询问两类）；Pre/Post 可用 `toolCall.id` 对应；`rootConversationId` 实际在 Pre 也存在；无 `revision`；拒绝后无 Post 未在钩子下单独复测 |
| C07＋ | — | AP-08 未准入 | — | 未执行 | 未验 | 未验 | 未验 | — | **未验（当前候选未准入）**：无钩子决定接线/独立审查/授权与真实手机入口；不得绕过 |
| C07− | — | AP-08 未准入 | — | 未执行 | 未验 | 未验 | 未验 | — | **未验（当前候选未准入）**；同 C07＋ |
| C08 | 1.6.4；Windows | 未执行新增；只读复核既有 | — | 未执行 | 未验/未知 | 未验 | 未验 | — | **未验**：既有 AG-R6-11 仅 Mac 合成 65 秒自然截止，Windows 命名管道/真实断开/过期/竞争/撤销无新实机证据；不承诺超时行为 |

## 不可误判与限制声明

- **未把空测试入口算作通过**：`src-tauri/tests/agy_r6_pretool.rs` 在 Windows 是空 `main()`（`:122-123`），本轮未运行它，也未以任何退出码 0 作为 41 项通过证据。
- **未点选 Tuvis 设置审批**：`pretool_client` 在 Windows 恒为 false（`remote/antigravity_control/mod.rs:220-235`）；未修改特性、请求头或权限绕开，未启用任何 Tuvis 审批实验。
- **未重试/代签 AP-04**：AP-04 专项审查中止无完整结论（R6 计划 `:64,203,208`）；本批未换名重试、未代审、未把本报告当作 AP-04/AP-08 签收。
- **钩子观察器定位**：只读观察器是测试方自建、经用户明确授权的临时项目钩子；只记录字段存在/哈希，无 stdout 决定；不冒充已获批准的 Tuvis 观察器/审批实验。
- **结果分级**：原终端本地允许/拒绝均属实机行为证据，但不是 Tuvis 网页或手机控制结果；有工具结果与用户操作对应，但无正式原生决定引用；卡片无请求/修订 ID，不支持据此建立对象定向或正式回读能力。
- **Tuvis 页面/官方入口未验**：本机无 Tuvis 运行实例/配对测试设备，`remote-control` 未注册；关于官方网页可回应确认的表述仅来自官方文档（E06），未实机验证；未把文档当实测。
- **旁窗未验**：未开启 B，不能对 B 增量作计数断言（未填零）。
- **报告脱敏**：不包含账号、口令、原始会话 ID、可重放编号、请求头、文件内容/首行标记、个人绝对路径；截图仅保留打码后的卡片/拒绝状态，字段日志仅保留字段名与哈希。

## 脱敏证据清单

- `evidence/Windows/E01-submission-and-source.md`：PR/提交/tree 核验、独立目录与文件计数、源码差异说明
- `evidence/Windows/E02-environment-and-isolation.md`：系统/终端/CLI 构建签名、登录状态、权限基线、隔离偏差、临时配置与恢复结果
- `evidence/Windows/E03-native-card-results.md`：C00–C03 原生卡逐样本结果、字段/选项、工具调用与首行匹配、拒绝中断行为
- `evidence/Windows/E04-hook-observer.md`：只读观察器配置、自测、4 条事件摘要、字段差异与 Pre/Post 关联
- `evidence/Windows/observer-events.jsonl`：4 条只读观察器脱敏事件日志（仅哈希/字段存在布尔）
- `evidence/Windows/card-FB-pending-redacted.png`：等待中原生卡（路径与文件名已遮挡）
- `evidence/Windows/reject-FC-redacted.png`：拒绝后中断界面（文件名已遮挡）
- `evidence/Windows/E05-source-audit.md`：当前提交中 Windows/Tuvis 审批缺口静态审阅（行号引用）
- `evidence/Windows/E06-official-docs-notes.md`：官方权限/钩子/配置/CLI/远控文档摘录（文档契约，非实测）
