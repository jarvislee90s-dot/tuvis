# Windows · Antigravity CLI 审批专项补测报告

- 观察日期：2026-12-28（本地 UTC+8；证据内时间统一为 UTC）
- 对象：PR #231 分支 `docs/antigravity-integration-spec` @ `45268a869734577e77b76d51f6f7ff4979535e08`（与指定提交一致；相对首批产品基线 `8b97a1f4` 仅文档/证据新增，`src/` 与 `src-tauri/` 无差异）
- 本机 CLI：`agy 1.6.4`（Google LLC 签名有效，SHA-256 与首批同值）
- 实测形态：Windows Terminal + PowerShell 5.1 中 Google 登录单会话交互 TUI；standalone（`server status=inactive`）；Auto 模式；Gemini Helium (Low)；全新空白仓库外测试项目；真实日常账户/窗口（本轮原生提问卡明确授权，不重新登录）；无 B 旁窗
- 证据类型：真实本机 + 官方网页（同一账号浏览器打开会话，非 Tuvis 配对网页）+ 只读观察器合成自测 + 官方文档/静态源码
- 证据目录：`evidence/Windows/`（E01–E08 与脱敏 JSON/日志/脚本）；完整勘误建议见 `Windows-首轮勘误.md`

## 首轮勘误表（引用旧文件与原行号；只在仓库外生成，未改旧证）

| 编号 | 旧文件与原行号 | 一句话勘误 | 完整建议替换段落 |
|---|---|---|---|
| I1 | 首批 `Windows-审批取证报告.md:19,23,41,42,44,45,48`；`E02-environment-and-isolation.md:42`；`E04-hook-observer.md:31-32,34` | 撤回“唯一变量/不改变策略”的普遍结论，限定为已测两类本地样本未观察到差异；进程、会话、文件、读取范围、三文件九条路径规则均有差异 | `Windows-首轮勘误.md` I1 |
| I2 | 首批 `Windows-审批取证报告.md:16,20,24`；`E03-native-card-results.md:23-24,27`；`E04-hook-observer.md:23,26` | 分开写“字段未展示”“未找到公开接口”“本次未验”；钩子 `toolCall.id` 不是审批决定 ID | `Windows-首轮勘误.md` I2 |
| I3 | 首批 `Windows-审批取证报告.md:25` | 下一步应按渠道与决定分别新建独立请求；已处理对象只观察失效，未决/超时/回执不明禁止重投 | `Windows-首轮勘误.md` I3 |
| I4 | 首批 `E01-submission-and-source.md:11`；`E02-environment-and-isolation.md:27-28` | 第 11 行本机绝对路径改用目录别名；首批祖先/插件配置追溯为未知，不倒填新环境检查 | `Windows-首轮勘误.md` I4 |
| M1–M3 | 首批 `E05-source-audit.md:14-16`；`observer-script.js:4-8,41,46-61`；`observer-events.jsonl:1-4`；仓库 `package.json:6` | 决定调度实际路径为 `src-tauri/src/remote/antigravity_control/decision_dispatch.rs`；旧观察器 CommonJS 不能假定在 ESM 项目直接跑；旧 `stdin_bytes` 是字符串长度非 UTF-8 字节，写失败静默不可推断未触发 | `Windows-首轮勘误.md` M1–M3 |
| E04 间隔/拒绝 | 首批 `E04-hook-observer.md:12-17,31-34`；`Windows-审批取证报告.md:18,45,48`；P4 计划 `docs/engineering/plans/2026-12-20-antigravity-p4.md:1366` | 86 ms 与 53.181 s 含宿主/人工等待，不是钩子耗时；补拒绝对照的本地拒绝时间、终态、Post 缺席；记录“拒绝中断回合”与 P4 “拒绝不得终止整个回合”的差异，不擅改产品 | `Windows-首轮勘误.md` E04 |

## 给设计窗口的结论（第一屏）

| 入口 | 允许（本机事实/边界） | 拒绝（本机事实/边界） | 可否定位（请求/修订/对象） | 正式决定回读 | 首个缺口 | 证据类型/证据号 |
|---|---|---|---|---|---|---|
| 原终端本地 | **生效**：显式 ask 规则触发原生 `File access` 卡，用户选 `1 Yes, allow access` 后 `read_file` 仅 1 次并读到匹配首行（首批 C01b/C03+；本批未新测允许）。无永久选项/无请求 ID | **生效**：本批 R4 无观察器、R5 有观察器，用户各自选 `2 No, deny access`；转录报 `permission check failed` + `user denied permission`，标记零命中，终端回到中断/输入提示（用户确认）；R5 证明拒绝时**不触发 PostToolUse** | **不可定位到对象/修订**：卡片仅显示文件路径与两项选项；无请求 ID/调用 ID/回合/revision/过期时间；同路径并发请求不可区分 | **无**：只有 TUI 文本/工具错误（拒绝时含 `user denied permission`），无独立正式决定引用 | 原生卡缺公开定向决定与正式回读契约 | 真实本机；E03、E04、E05 |
| 官方网页 | **生效**：O+（Q8）网页选 `1 Yes, allow this time` 一次；终端自动显示 `Answered from another device.`、卡消失、`read_file` 1 次并读到匹配首行；网页允许后才有 PostToolUse | **生效**：O−（Q9）网页选 `No` 并填理由 Submit；文件未读（标记零命中）、无 PostToolUse、终端显示已停止并返回输入框 | **仅可按文件路径定位**：网页卡显示路径与 4 个选项，无请求 ID/调用 ID/修订号；同路径并发不可区分 | **无**：终端仅 `Answered from another device.` 与工具结果/错误；未见正式决定 ID/接口 | 无对象 ID/正式决定引用；网页拒绝需填理由（`tell the agent what to do instead`），PC 先处理后网页失效未验 | 真实本机 + 官方网页（同账号浏览器）；E06、E04 |
| Tuvis 网页/手机 | **未验（受阻）** | **未验（受阻）** | **未验（受阻）** | **未验（受阻）** | 本机无受控 Windows 调试构建、无独立配对测试设备；普通构建源码无原生卡/执行前提供者与 Windows 客户端（E05） | 静态源码 + 未验；E05 |
| 独立执行前钩子 | **未验（决定输出/宿主采纳）**：只读观察器空 stdout，不改变已测两类样本行为 | **拒绝时无 PostToolUse**；错误只在转录/工具错误中体现；钩子返回 `deny`/`auto_approve` 等决定输出本批未测 | **工具调用层可关联**：同请求 Pre/Post `toolCall.id` 与路径哈希一致；但这是工具事件身份，不是审批决定 ID | **无**：无正式决定引用；`Submission::forwarded` 固定 `reference: None` | C07 无独立可审阅的单次人工决定机制与相应授权；AP-08 未准入，禁止部署新桥/预写决定 | 文档 + 静态源码 + 合成自测 + 真实本机观察器；E04、E05、E08 |

### 三问回答

1. **原生卡在原终端等待时，官方网页能否看到、定位并决定同一次请求？电脑先处理后另一端何时不可答？**
   - 能**看到并决定**同一次请求：本批 O+/O− 均通过会话内 `/remote-control on` 的官方网页入口完成；网页允许后终端自动更新并执行读取（Post 出现），网页拒绝后终端显示已停止且未读取（无 Post）；终端显示 `Answered from another device.`。桌面与网页是同一请求的两个应答入口，但本批每个请求只在一个渠道做一次选择。
   - **不可完全定位**：网页卡只显示文件路径与选项，无请求/修订/调用 ID；无法仅凭界面区分同路径并发请求。**无正式决定回读**：仅行为与终端提示，无独立决定引用/API。
   - **旧卡失效**：用户确认 O+/O− 决定后各自网页旧卡均失效/不可再答。**电脑先处理后网页何时失效未验**：本批未新开第三请求（不越权新增），O+/O− 均由网页决定；该子问题列为缺口。
   - **Tuvis 网页/手机**未验：无受控 Windows 构建与独立配对设备；不能把官方网页结果记作 Tuvis 能力。

2. **`PreToolUse`/`PostToolUse` 能否关联同一工具调用及开始、原卡等待、选择、最终结果？拒绝时能拿到哪些正面证据？**
   - 能在钩子层用**同一 `toolCall.id` 短哈希 + 路径哈希**关联同一调用：Q8（O+）Pre→Post 一一对应；Q7/Q9（拒绝）只有 Pre。
   - 原卡等待通过唯一请求窗口、Pre 时间、文件元数据写入时间及用户现场操作确认关联；**没有审批决定 ID**，`toolCall.id` 不能当决定 ID。
   - 拒绝正面证据：Pre 事件存在 → 用户确认原卡选择拒绝（或网页拒绝）→ 转录出现 `permission check failed` 与 `user denied permission` → 合成标记零命中 → 终端回到中断/输入提示（本地拒绝）或显示拒绝/已停止（网页拒绝）→ **未出现 PostToolUse**。无 Post 单独不能推出拒绝；本批以转录错误、标记零命中、终端状态与 Pre 共同支撑。
   - 拒绝时 **Post 未出现**，因此没有 Post 的 `error` 字段可读；错误类型来自工具错误文本 `permission check failed` / `user denied permission`。允许时 Post 出现且 `result_present=true`、`error_present=false`。
   - 与 P4 Task 23 Step 3“拒绝时不得终止整个回合”的差异已记录，本批不改产品。

3. **当前版本能否证明执行前明确选择真的改变原工具行为？还缺什么条件？**
   - **不能证明**：本批未执行 C07 钩子决定输出实验。缺少：① 本轮明确授权与独立、可审阅的单次人工决定机制（不能预写决定、自动允许或部署新桥）；② AP-08 准入（当前未形成结论）；③ 真实请求/正式决定来源与宿主采纳校验（公开 PreToolUse 无正式决定引用）。
   - 现有材料最远可支持的结论：只读观察器不改变已测两类本地单文件 `read_file` 行为（限定范围，见 I1）；钩子事件可读并可按 `toolCall.id` 关联；拒绝时无 Post；`allow` 仅透传、不是批准；`deny`/`auto_approve` 等决定输出的宿主采纳未测。要前进需在具备独立可审阅人工决定入口与授权、且 AP-08 必要条件闭合后，另开受控单次实验，并同时记录选择、转交、宿主结果来源与工具效果。

## 环境、隔离与执行安排

- 系统/终端：Windows 11 家庭版 10.0.26300 x64；Windows Terminal 1.25.3551.0 + PowerShell 5.1；NTFS。
- 配置发现：`settings.json` 基线 336 字节（无 `permissions`）；全局 `hooks.json` 不存在；唯一插件 `chrome-devtools-plugin` 无 hooks；个人 `AGENTS.md`/`GEMINI.md`/`config/rules` 不存在；测试项目位于仓库外祖先链无 `.agents`/`.git` 等配置；无 `--add-dir`（详见 E02）。
- 隔离偏差：用户本轮在预检后的原生提问卡中明确选择使用真实日常账户/窗口、不新建隔离环境以免重新登录；本轮授权独立取得，未沿用上批例外或点击额度。实际使用仓库外**全新空白**测试项目（仅 4 个一次性合成文本），未读取旧 `Test` 项目或日常业务文件，未复制凭据。
- 服务/形态：全程 standalone（`server status=inactive`）；官方网页用会话内临时隧道（`/remote-control on`），未启动常驻 `remote-control` 守护进程；状态全程 `not registered`；用户已 `/remote-control off` 并退出，隧道销毁。
- 临时配置：`settings.json` 仅加 4 条针对 4 个合成文件的单一绝对路径 ask 规则；R5 起在项目启用只读 `.cjs` 观察器（Pre/Post `read_file`，timeout 10s）。用户退出后已按原字节恢复基线（336 字节，SHA-256 `f58ae4…45ac`）；项目整个删除；全局 hooks 仍不存在；无 agy/Tuvis 进程残留；CLI 内部 S4/S5 测试会话记录保留（仅合成内容）。
- 计数：本批新增 4 条提示（Q6 R4、Q7 R5、Q8 O+、Q9 O−），本地人工决定 2 次（均拒绝），官方网页决定 2 次（允许 1、拒绝 1），每请求每渠道仅一次决定；无 B 旁窗；无 Tuvis 操作；无钩子决定输出。核心上限内（≤6 新提示、≤4 本地决定）。

## 样本结果总表

时间均为 2026-12-28 UTC。别名：旧批次 P1–P3/S1–S3/Q1–Q5 保持首批；本批 P4/S4/Q6（R4）、P5/S5/Q7（R5）、Q8（O+）、Q9（O−）。B 未开，全部“未验”。

| 功能 ID／样本 | 系统、构建、启动与服务代际 | 控制条件与全部差异 | 原窗／回合／请求别名 | 实际入口、本人选择与次数 | 转交、正式决定、工具效果 | Pre／卡／决定／Post 相对时序 | B 增量 | 结论、首因、证据号、恢复 |
|---|---|---|---|---|---|---|---|---|
| C00-R2 | Windows 11 10.0.26300；agy 1.6.4；Windows Terminal 交互 TUI；standalone，server inactive；remote-control not registered | 配置发现检查：无全局/祖先/插件 hooks、无 permissions、无追加目录；Auto；Gemini Helium (Low)；全新空白仓库外项目 | 预检；P4/P5 启动前基线 | 只读核实，无点击 | 无 | — | 未验 | **通过（只读核实）**；首因：无既有改参处理器/允许规则；E02、E05、E08；恢复：无改动或已恢复 |
| R0-R2（历史复用） | 首批：agy 1.6.4 Windows Terminal standalone；P1/S1 | 旧 `Test` 非空目录；无 ask 规则/无观察器；参数含 `Path`+`StartLine`+`EndLine` | A 窗 / P1·S1 / Q1 | 原终端无点击（自动放行） | 无卡无决定；`read_file` ×1；首行匹配 | 提示→工具约 +5 s 完成 | 未验 | **未触发卡（自动放行）**，非批准；证据为首批 E03；范围差异见 I1；历史复用，非本批新测 |
| R1-R2（历史复用） | 首批：同上；P3/S3 | 旧 `Test`；只读观察器；自动放行 | A 窗 / P3·S3 / Q4 | 无点击 | 无决定；`read_file` ×1 匹配 | Pre `18:59:39.094Z` → Post `18:59:39.180Z`（+86 ms） | 未验 | 只读观察器在场时自动放行未变（限定单样本）；首批 E04；历史复用 |
| R2-R2（历史复用） | 首批：同上；P2/S2 | 旧 `Test`；三文件九条路径 ask；无观察器；单文件读取 `Path` | A 窗 / P2·S2 / Q2 | 原终端本地允许 1 次（按 1） | 无决定引用；卡可见；`read_file` ×1 匹配 | 提示→+4 s 卡→人工允许→+3m12s 完成 | 未验 | **本地允许生效**；首批 E03；规则/进程/文件差异见 I1 |
| R3-R2（历史复用） | 首批：同上；P3/S3 | 旧 `Test`；只读观察器；显式 ask；允许 | A 窗 / P3·S3 / Q5 | 原终端本地允许 1 次（按 1） | 无决定引用；Pre/Post 同 toolCall 哈希；读取 ×1 匹配 | Pre `19:00:41.713Z` → 卡 → 允许 → Post `19:01:34.894Z`（53.181 s 含人工等待） | 未验 | 只读观察器在场时显式询问/允许未变（限定单样本，非单一变量）；首批 E04；历史复用 |
| R4-R2（C03−−R2） | 本批：agy 1.6.4；Windows Terminal；standalone（server inactive）；P4/S4；Auto | 全新空白项目；无观察器；仅 Q6 文件单一绝对路径 ask；与 R5 差异：文件/标记、进程重启加载观察器、人工耗时 | A 窗 / P4·S4 / Q6 | 原终端本地拒绝 1 次（按 2 `No, deny access`）；终端回到中断/输入提示（用户确认） | 无决定引用；`read_file` 尝试 1 次；标记命中 0；转录 `permission check failed`+`user denied permission`；无其他工具/重试 | 提示 `03:16:16.517Z`；卡 `03:16:19.555Z`；拒绝错误/终态 `03:16:25.750Z`（约 6.19 s 后，含人工）；无观察器 | 未验 | **本地拒绝生效、未读文件、回合中断**；首因：用户显式拒绝；E03、`timeline-summary.json`；恢复：配置/项目已清 |
| R5-R2（C06−/R2） | 本批：同上；P5/S5（R5 重启后） | 全新空白项目；项目只读观察器在场（Pre/Post `^read_file$`，timeout 10s）；仅 Q7 规则；同 R4 提示模板 | A 窗 / P5·S5 / Q7 | 原终端本地拒绝 1 次（按 2）；终端回到中断/输入提示（用户确认） | 无决定引用；`read_file` 尝试 1 次；标记命中 0；转录同类拒绝错误；无其他工具；**无 Post，错误类型来自转录** | 提示 `03:18:22.088Z`；卡 `03:18:24.705Z`；Pre `03:18:24.805Z`；拒绝错误/终态 `03:18:25.916Z`（Pre 后约 1.11s 含人工）；**无 Post** | 未验 | **本地拒绝生效；有观察器时拒绝不产生 PostToolUse**；E03、E04、`timeline-summary.json`；恢复：观察器/项目/规则已清 |
| C01/C03/C06-R2 汇总 | 同上 | R0–R5 为按旧形态复用+本批补缺的最小表；不同样本条件差异已列；不构成单一变量对照 | 见各 R 行 | 本批本地拒绝 2 次（Q6/Q7） | 拒绝均生效；观察器不改变已测行为 | 见各 R 行 | 未验 | 补 R5 缺口完成；普遍“策略不变”撤回，仅限已测两类单文件读取；E03、E04 |
| C02-R2（等待期入口观察） | 本批 R4/R5：原终端；Tuvis 未运行；官方网页未在 R4/R5 等待期开启 | R4/R5 等待时：原终端卡可见；Tuvis 未启动（无页面）；官方网页未开启（隧道未启用） | Q6、Q7 | 原终端：R4/R5 均见 File access 卡（2 选项）；Tuvis/官方网页该时点未验 | 原卡无 ID/修订/决定引用；Tuvis 无入口；官方网页该时点未验 | 见 R4/R5 | 未验 | **原终端可见但不可定向/无正式回读**；Tuvis、官方网页在本轮本地等待时点未验（官方网页另见 O+/O−）；E03、E05、E06 |
| C02-R2 · O+（Q8） | 本批：agy 1.6.4；P5/S5；standalone；会话内 `/remote-control on` 临时隧道；只读观察器在场 | 全新空白项目；仅 Q8 规则；网页决定允许一次；终端不按键；无 B | A 窗 / P5·S5 / Q8 | 官方网页：`1 Yes, allow this time` 1 次；终端显示 `Answered from another device.`；卡自动消失（用户确认） | 无正式决定引用；网页允许后 `read_file` ×1；首行与合成标记匹配；Post 出现 `result_present=true`、`error_present=false` | 提示 `03:31:32.036Z`；卡 `03:31:36.365Z`；Pre `03:31:36.492Z`；Post `03:31:53.357Z`（+16.865s 含人工网页操作）；结果 `03:31:53.386Z`；最终 `03:31:55.563Z` | 未验 | **官方网页允许生效并触发同一请求读取**；无对象 ID/正式回读；网页旧卡已失效（用户确认）；E06、E04；恢复：隧道/观察器/项目/规则已清 |
| C02/C04-R2 · O−（Q9） | 同上；P5/S5 | 仅 Q9 规则；网页拒绝一次（需填理由 Submit）；终端不按键；无 B | A 窗 / P5·S5 / Q9 | 官方网页：第 4 项 `No` + 简短理由 + Submit 1 次；终端显示 `Answered from another device.`/已停止；输入框返回 | 无正式决定引用；标记命中 0；`read_file` 被拒未读；**无 Post** | 提示 `03:33:24.088Z`；卡 `03:33:26.976Z`；Pre `03:33:27.087Z`；拒绝错误 `03:34:26.733Z`（+59.65s 含人工填写理由）；最终 `03:34:29.441Z` | 未验 | **官方网页拒绝生效、未读文件、无 Post**；网页旧卡已失效（用户确认）；网页拒绝带理由时助手简短回复后停止；E06、E04 |
| C04-R2（失效边界） | 同上 | 未新开第三请求；O+/O− 均由网页决定 | Q8/Q9 | 用户仅观察网页旧卡在各自决定后失效；未点击过期按钮 | 网页旧卡不可再答（用户确认） | 见 Q8/Q9 | 未验 | **网页自决定后旧卡失效已见**；“电脑先处理后网页何时失效”**未验**（无额外请求授权）；E06 |
| C05-R2 | 同上；只读观察器 | 契约对照：官方 hooks/permissions/迁移发现/远程控制文档；本机 1.6.4 help；观察器空 stdout | Q7/Q8/Q9 | 无观察器决定输出 | 事件字段可读；`toolCall.id` 可关联 Pre/Post；无决定引用/无 revision；拒绝无 Post | Pre/Post 同表；hook 进程 4–8 ms；配置 timeout 10s | 未验 | 契约与实机字段核对完成：`allow` 为透传，非批准；`deny`/`auto_approve` 等未测；E04、E05、E08 |
| C05/C07-R2 | 同上 | C07 独立决定输出未获许可/无独立可审阅人工决定机制；AP-08 未准入；未部署新桥、未预写决定 | 未执行 | 未执行 | 未验 | — | 未验 | **未验（受阻）**：缺独立上游人工决定入口/授权与 AP-08 必要审查；不得以本报告代签 AP-08；E05、E08 |
| C08-R2 | 本批 Windows 1.6.4 standalone；旧 `Test` 未触碰 | 未人为制造断连/超时/竞争/换代；只核对自然出现异常与既有证据 | 无新增异常样本 | 无 | 自然异常：无（仅用户等待/网页拒绝理由输入）；旧 AG-R6-11 仅 Mac 合成 65s；Windows 命名管道真实证据无 | — | 未验 | **Windows 断连/过期/竞争/撤销仍缺实机证据**；本批恢复与残留见 E07；不承诺超时行为 |

## 停止条件、缺口与设计窗口可用结论

- 已取得可复核结果：R4/R5 本地拒绝对照（含观察器在场拒绝无 Post）、官方网页 O+/O− 两次独立决定与工具效果、观察器合成自测与实机事件、首轮勘误建议、配置恢复与残留清点。
- 具体阻断/缺口：
  1. **Tuvis 网页/手机与 Windows 可见性**：本机无受控 Windows 调试构建（仓库无 `src-tauri/target` 产物、无 tuvis 进程），无独立配对测试设备；日常 `~/.tuvis` 数据未触碰。未验证 Tuvis 卡片、等待提示、刷新与恢复；不能据此开启 Tuvis 推送/审批能力。
  2. **官方网页 PC-first 失效**：本批只做了网页侧决定 O+/O−；未新增第三请求验证“电脑先处理后网页失效”，该唯一事实未验。
  3. **C07 执行前钩子决定输出**：缺本轮明确授权下的独立、可审阅、当场人工决定机制；AP-08 未准入；禁止预写决定/自动批准/部署新桥；`deny`/`auto_approve` 宿主采纳与正式结果来源未验。
  4. **正式决定引用**：原始终端与官方网页均无请求/修订/决定 ID 或正式回读接口；只能行为与工具效果关联。
  5. **共享服务、B 旁窗、Windows 命名管道/断连竞争**：本批 standalone、无 B、无命名管道构建；均未验。
- 足以供设计窗口使用：Windows 1.6.4 原生卡本地允许/拒绝行为；拒绝对 Observer 的 Post 行为；官方网页作为同一请求替代应答入口的可用性与字段限制；钩子事件可关联范围；配置发现/恢复结果；首轮勘误对旧结论的收窄。
- 仍不能据此开启真实能力：Tuvis 任何审批卡/执行前决定/手机推送；AP-08；钩子决定输出自动批准或拒绝；跨渠道重投；依赖正式决定 ID 的定向操作；共享服务或 Windows 命名管道相关能力。
- 本批只交报告与脱敏证据；未提交产品代码、总纲或 PR，未做下一轮设计。

## 脱敏证据索引

- `evidence/Windows/E01-submission-and-source.md`
- `evidence/Windows/E02-environment-config-and-restore.md`
- `evidence/Windows/E03-local-r4-r5.md`
- `evidence/Windows/E04-observer-r2.md`
- `evidence/Windows/E05-source-audit.md`
- `evidence/Windows/E06-official-web-r2.md`
- `evidence/Windows/E07-cleanup-and-residue.md`
- `evidence/Windows/E08-official-docs-notes.md`
- `evidence/Windows/observer.cjs`、`hooks-config-sanitized.json`、`observer-events.jsonl`
- `evidence/Windows/observer-selftest-summary.json`、`timeline-summary.json`、`settings-restore-summary.json`、`session-marker-summary.json`
