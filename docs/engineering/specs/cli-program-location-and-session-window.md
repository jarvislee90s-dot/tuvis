# 四个 CLI 的程序定位与会话窗口

本文收口 Claude Code、Codex CLI、Kimi Code、OpenCode 四家 CLI 的共用程序定位、新建会话窗口与历史会话恢复三条链路。项目原则以[项目总纲](../../MASTER-PLAN.md)的 D20–D23 为准；OpenCode 逐操作原生准入、同窗绑定与 macOS 基线见同目录[原生操控说明](opencode-native-control.md)，本文不复述逐操作矩阵，只记录三条链路共用的入口、窗口与版本边界。

文档性质：工程收口说明。本文不改总规、不改固定参数、不代签 D21 合规结论；文末单列的差异等待用户裁决。本文的代码事实按当前工作树核对，测试结论以"已有用例断言"与"本轮未运行"分开表述。

## 1. 范围与三条链路

| 链路           | 用户入口                                           | 实际通道                                                                                                         | 共用权威源                                      |
| -------------- | -------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------- | ----------------------------------------------- |
| 桌面检测与设置 | 设置页「工具管理」程序定位小节                     | Tauri `get_tool_program` / `set_tool_program`                                                                    | `linker::program_locator::resolve_tool_program` |
| 手机新建会话   | 移动看板「新建」浮层                               | `POST /m/api/v1/session-create`（Windows 与其余三家）；macOS OpenCode 走 `POST /m/api/v1/opencode/create-native` | 请求期冻结的绝对 launch entry + 固定 argv       |
| 双端历史恢复   | 手机归档页「在桌面端打开」、桌面卡「在电脑上打开」 | `POST /m/api/v1/session-open` 与桌面命令 `session_open`，同入 `inject::restore_pending` 状态机                   | 原会话 ID + 原目录 + 定位器解析的绝对入口       |

非目标与既有边界：

- 手机不传任意程序路径、任意参数或 shell 片段；新建工具白名单固定四家（`src-tauri/src/inject/create.rs:338`），目录仍受黑名单、纯 ASCII、本地卷约束。
- 新建与恢复是**本机起窗副作用**，不替代 OpenCode 的消息写通道；OpenCode 旧写退役与这两个入口互不授权（见 §3.5）。
- 本文不判定 D21 的合规性，只记录字面差异（见 §6）。

## 2. 程序定位：自动与显式共用一个入口

### 2.1 解析优先级（单一函数）

生产入口 `resolve_tool_program(tool)`（`src-tauri/src/linker/program_locator.rs:521`）每次调用都重新读取 DB 显式设置、Windows 有效 PATH 与已知安装位，不缓存、不 spawn 子进程，只做文件系统 stat。纯解析核心 `resolve_program(tool, input)`（同文件 `:117`）按以下顺序返回**唯一**结果：

1. **桌面显式选择**（DB 键 `cli_program.<tool>`，见 `setting_key` `:515`）：路径必须是绝对路径、存在、可执行，Windows 且须属安全可执行扩展名。OpenCode 另不接受 `.cmd/.bat` 作为起窗入口（npm 布局内真实 exe 存在时解析到该 exe，否则拒绝）。任何不合法都返回结构化错误，**不静默回落**自动搜索。
2. **OpenCode 专属历史顺位**（保持既有行为）：规范安装位 `~/.opencode/bin` → 环境变量 `OPENCODE_BINARY` → 有效 PATH → Windows npm 全局目录 → 已知安装位。规范安装位存在但不可执行按"安装面破损"结构化失败，同样不回落 PATH。
3. **其它三家**：有效 PATH 首个命中先于已知安装位（保持"PATH 优先"历史行为）。
4. Windows npm 全局目录 `%APPDATA%\npm` 即便未被 PATH 覆盖，也作为安装线索探测。
5. 已知安装位兜底：`~/.local/bin`、`~/.cargo/bin`、`~/.bun/bin`、`~/.<tool>/bin`；claude 追加 `~/.claude/local`；macOS 追加 `/opt/homebrew/bin`、`/usr/local/bin`；其它 Unix 追加 `/usr/local/bin`。

解析结果 `ResolvedProgram` 同时给出 `launch_entry`（交给终端/进程创建的实际入口，绝对路径）、`binary`（真实可执行体）、`source`（`explicitSetting` / `opencodeBinaryEnv` / `knownPath` / `path`）与 `wrapper`。起窗层只消费 `launch_entry`，终端 runner 不再按裸名二次搜索（模块文档 `:21`–`:27`）。

结构化错误码（前端与手机按码分诊）：

| 码                        | 语义                                                                   |
| ------------------------- | ---------------------------------------------------------------------- |
| `CLI_UNSUPPORTED`         | 工具不在四家白名单                                                     |
| `CLI_OVERRIDE_INVALID`    | 显式路径非绝对、含无法安全表示字符、扩展名不安全或 OpenCode 指向包装器 |
| `CLI_NOT_EXECUTABLE`      | 目标存在但不可执行（含 OpenCode 规范安装位破损）                       |
| `CLI_NOT_FOUND`           | 搜索面（显式/PATH/已知安装位）均未命中                                 |
| `CLI_SETTING_UNAVAILABLE` | 程序定位设置读/写失败（DB 错误，不等于"未设置"）                       |

显式选择的写法是"先解析、再落库"：`set_explicit_program`（`:569`）以显式来源跑同一解析器，成功后才把**解析后的 launch entry** 写入 DB。因此用户选中 OpenCode 的 npm `opencode.cmd` 时，落库的是真实 `opencode.exe`；非法路径不写脏值。

### 2.2 Windows 有效 PATH 与注册表

GUI 进程从资源管理器继承的 PATH 可能残缺（工具自身更新后只剩机器级 PATH、用户级丢失），只看进程环境会误判"未安装"。共用解析器复用 `linker::detector::effective_path()`（`src-tauri/src/linker/detector.rs:298`），Windows 侧合并三段（`effective_path_win` `:313`）：

1. 当前进程 `PATH`（运行时覆盖优先）；
2. `HKCU\Environment\Path`；
3. `HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Environment\Path`。

注册表值按 `REG_EXPAND_SZ` 语义展开 `%VAR%`（未定义变量与非标识符原样保留，`expand_env_chars` `:347`）；三段按 `;` 切分后**大小写不敏感去重、保留首次出现、丢空段**（`merge_path_segments_win` `:390`）。注册表读取失败只记 warn 并把该段按空处理，不阻断其余段。

PATH 扫描的两个安全约束：

- 空段与相对路径项在 **stat 之前**跳过（`path_dirs` `:414`），不读取进程当前目录，堵住"相对 PATH 项按 cwd 解析"的劫持面；
- 跳过 WindowsApps 应用执行别名目录（`is_windows_app_execution_alias_dir` `:485`；该目录下 0 字节 reparse point 无法真实执行）。

### 2.3 npm shim 与真实 EXE

Windows npm 全局安装的形态是 `%APPDATA%\npm\opencode.cmd` 加 `%APPDATA%\npm\node_modules\@opencode\cli\bin\opencode.exe`。两类入口规则不同：

- **OpenCode**：`.cmd` 只是安装线索，解析结果必须是真实 `.exe`。显式选中 `.cmd` 且 npm 布局内真实 exe 存在时解析到该 exe（`normalize_launch_entry` `:242`）；布局不存在或 exe 不可执行则 `CLI_OVERRIDE_INVALID`，绝不执行包装器。PATH 里孤立 `.cmd` 被跳过，继续找真实命中（`probe_dir_for_tool` `:292`）。
- **其它三家**：Windows 接受 `.exe/.cmd/.bat/.com` 作为 `launch_entry`，`.cmd/.bat` 同时把 `wrapper` 置真，`binary` 如实指向同一包装器，不伪称已解析到内部 node 进程。设置页对包装器显示说明文案。

### 2.4 显式路径：失效不回落、重检、恢复自动

- **失效不回落**：显式设置一旦存在且非法（被删、被换、缺执行位），解析与起窗都直接失败。回落会让用户指认面悄悄换成 PATH 上的任意二进制，属于定位漂移，明确禁止。DB 读取失败同样报 `CLI_SETTING_UNAVAILABLE`，不当作"未设置"。
- **重检**：每次解析都重新 stat 与读取设置，无进程级缓存；安装、迁移、清除设置在下次调用立即生效。设置页打开时只解析路径（`get_tool_program` `probeVersion=false`），点「刷新」才附带一次版本探测。
- **恢复自动**：设置页「清除（改为自动）」写入 `path = null`，删除 DB 键后重新走自动顺位。前端契约见 `src/components/settings/ToolProgramSection.tsx` 与 `src/lib/api/settings.ts`。

### 2.5 三条链路如何消费同一个绝对入口

| 链路     | 消费方式                                                                                                                                                                                                                                                                |
| -------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 桌面检测 | `detect_all_tools` 与 `get_tool_settings` 对四家调用同一解析器，`program` 与 `program_error` 分列；`installed` 徽标 = 安装证据 ∨ 已解析入口，"有安装证据"与"可起窗"分开申报（`src-tauri/src/linker/detector.rs:19`、`src-tauri/src/services/tool_settings.rs:53`）。    |
| 手机新建 | 请求期在 `session_create` 中调用 `hub.program_resolver` 冻结绝对入口，随 `CreateRun` 一路带到起窗（`src-tauri/src/remote/api.rs:15642`）；手机 host 载荷只下发 `installedTools` 的 id 摘要，不发路径或版本（`src-tauri/src/remote/mod.rs:4981`）。                      |
| 双端恢复 | 桌面 `commands/session.rs::session_open` 与远程 `remote/api.rs::session_open` 同入 `inject::restore_pending`；恢复预备对非 OpenCode 工具把命令表首 token 替换为定位器给出的绝对入口（`src-tauri/src/inject/resume.rs:2375`），OpenCode 走"定位器 + 版本门"（`:1370`）。 |

新建工具门的"能否起窗"只认 `is_tool_launchable`（解析成功即真，`program_locator.rs:553`），不与旧 PATH 布尔做并集。并集会让旧探测放行后执行器再按裸名二次搜索，正是本次收口的漂移面。四家解析失败一律受控拒绝（`tool_unavailable`）；非四家不进入新建白名单。

### 2.6 版本显示与隐私边界

- **版本探测独立且有界**：`probe_version`（`program_locator.rs:613`）执行一次 `--version`，进程等待预算 3 秒、读取阶段总 deadline 1 秒、上限 64 KiB，Windows 用 `PeekNamedPipe` 非阻塞读，Unix 置 `O_NONBLOCK`。启动失败、超时、非零退出、输出不可解析一律返回 `None`。
- **未知就是未知**：前端把 `None` 显示为「未知（探测失败或超时，不影响已定位入口）」，不得据此宣称版本错配或未安装。新建只要求可解析出绝对入口，不在请求期断言版本；OpenCode 恢复链的版本门见 §4.3。
- **隐私边界**：桌面设置页可见本机绝对入口；手机只收 `installedTools` 的 id 摘要。`session-create` 的 `CLI_OVERRIDE_INVALID` 只回机器码与固定通用提示，不回传含本机路径的 `error.message`（细节仅进服务端日志，`api.rs:15652`）；`session-open` 对 locator 与版本门的错误做同类脱敏（`locator_error_public_message`，`api.rs:13124`）。

## 3. 共用窗口新建流程

### 3.1 固定工具、固定目录、固定参数

新建入口不接受任意 CLI 参数。请求体只有 `tool`、`projectPath`、可选 `firstMessage` 与 `requestId`（OpenCode 旧链窗口创建必填）。固定参数由后端命令表给出：

- 命令表 `CREATE_COMMAND_TABLE`（`src-tauri/src/inject/resume.rs:247`）只对 OpenCode 特化为 `opencode --standalone`，其余三家即裸工具名；
- 起窗入口由请求期冻结的绝对路径替代命令表的首 token，固定参数作为独立 token 分体传入（`build_create_spawn_spec_pinned` `:294`；Windows `/k` 载荷同样分体，含空格路径只包住路径本身）；
- **首句绝不进命令行**：命令行对所有本机进程可见，也会绕过输入法与编辑语义。

目录校验与落点：

1. 入参 trim 后须在 10k 字符内（与常规发送同一 `MAX_SEND_CHARS` 标尺，`api.rs:2652`）；
2. `create_path::validate` 检查非空、绝对、纯 ASCII、非黑名单、本地卷；
3. `create_dir_all` 后，Windows 再 `canonicalize` 取真值并跑一遍完整校验链，8.3 短名、尾点段、junction/符号链接的变形落点在起窗前被拒；校验通过的 canonical 串贯穿 spawn cwd、进程匹配与审计（`revalidate_canonical_dir`，`api.rs` 同段）。

### 3.2 请求冻结、仅本次新窗、提交一次

- **冻结绝对入口**：`session_create` 在请求期解析并冻结 `launch_entry`，其后所有阶段（起窗、定位、注入、审计）都用这一份结论；执行器不再按裸名搜索，也不在起窗时重新选择登记或回落自托管。
- **仅本次新窗**：Windows OpenCode 走"受控直起 + 可信定位"（`anchor_new_tui`，`api.rs:15919`）：`hub.launcher` 用冻结入口与固定 argv 拉起独占控制台 TUI，返回本次根进程的 pid 与系统创建代际；`hub.locator` 只从"根本身 ∪ 经父链可证的后代"里找唯一镜像命中者。同目录既有同名 TUI 天然不在候选面。轮询预算 25 轮 × 1.2 秒（约 30 秒），`Pending` 有界继续等，`Ambiguous`/`RootGone` 直接失败且零按键零文本。
- **其它三家**沿用既有路径：`build_create_spawn_spec_pinned` 起窗后由 `find_tui_pid`（30 秒预算）按工具名与目录锚定。
- **首句前检查观察器**：Windows OpenCode 只对本次同代新窗已确认在首页的情况发首句。窗口已起但观察不到首页时不发送，保留窗口供桌面检查，不自动重开。
- **提交一次**：任务在主机侧由全局单飞占位，存在任一非终态任务时新请求回 409（终态任务不占额度）。OpenCode 旧链窗口创建另有按 `(device, requestId)` 的意图去重：内存任务簿按目录 + 实际首句原文摘要比对，同 ID 同摘要幂等返回原 taskId，同 ID 异目录/异正文以 409 或 400 收口（集成用例接受两者，但都不得第二次起窗或第二次发送）；持久层 `opencode_native_directory_intents` 以 `window:<requestId>` 键保留意图摘要，内存任务簿丢失（应用重启）后同 ID 只能得到 `opencode_window_delivery_unknown`，不会重新起窗（`src-tauri/src/remote/server.rs:1079`、`src-tauri/src/database/dao/opencode_creates.rs:194`）。
- 手机端按目录持久保存 requestId（`CreateSessionSheet.tsx` 的 `tuvis.opencode.terminalCreatePending` 映射）：A 目录提交结果未知后切去 B 再回 A，仍复用 A 的 ID；存储不可用（隐私模式/配额满）时**零 POST**、保留表单并如实报错，避免重开后无法核对而在用户再点一次时起第二个窗。

### 3.3 首句、默认 hi 与成功判据

首句规则四家同口径：显式非空首句 trim 后原样透传；留空或纯空白时服务端使用默认探针 `hi`（`CREATE_DEFAULT_FIRST_MESSAGE`，`api.rs:15513`；四家空回车不物化，探针是物化必要条件）。手机端留空时省略 `firstMessage` 键，由服务端取默认值；首句超过 10k 字符在端点与手机预检两处都拒绝。

首句只由管线注入一次（`compose_injection_flagged` 产物；开启设备签名时带移动端签名，默认关闭），任务进入 `done` 必须同时满足：

1. 物化候选是本会话存储中真实存在的 SID；
2. Windows OpenCode tracked 路径还要：本次已核验窗口 pid 的原生 `Opened` 观察**正面确认该 SID**（`opened_probe(...) == Some(true)`，含精确进程代际）；
3. 回读证据显示该 SID 创建时刻不早于本次起窗根锚；
4. 派发边界之后首个 user 正文（去掉移动端签名、去尾空白）与本次 `composed` 整体相等。

其它工具沿用"发现候选 + confirm 戳命中"的既有语义。任何一条不满足都不得落 `done`；同目录历史会话即使戳相同（例如旧 `hi`）也不得认成功。手机端对"`done` 但无真实 SID"的 OpenCode 任务按不可核对失败展示，不渲染成功、不导航。

### 3.4 Windows OpenCode 与 macOS OpenCode 的分流

| 平台/工具          | 入口                                      | 生命周期                                                                                                                                                                                                                             |
| ------------------ | ----------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| macOS OpenCode     | `POST /m/api/v1/opencode/create-native`   | 原生创建：在已核验的登记服务上用 `/api/session` 创建固定相关键的会话 ID，再按原服务代际起窗、原生交付首句；`status` / `recover` / `preview` 三链路按持久创建账本核对。逐操作细节见同目录[原生操控说明](opencode-native-control.md)。 |
| Windows OpenCode   | `POST /m/api/v1/session-create`（窗口型） | 共用创建状态机：受控直起、可信定位、严格 PID 注入、`Opened` 观察、回读证据；不接 Windows 原生创建或原生首句。                                                                                                                        |
| 其它三家（两平台） | `POST /m/api/v1/session-create`           | 共用创建状态机，既有 `resume_spawner + pid_finder + confirm 戳` 路径不变。                                                                                                                                                           |

手机端在提交前先读 `GET /m/api/v1/opencode/policy`（`fetchOpenCodePolicy`）：macOS 且 `native_only` + `createRoute=opencode_native` 才走原生创建；Windows 且 `createRoute=legacy` 才走共享窗口创建；两者都不是时直接给出可解释拒绝（`OC_LEGACY_DISABLED` 文案），**不在原生失败后改走旧创建**。Windows 的 `createRoute=legacy` 是共享窗口新建的兼容字段，覆盖本次起窗和首句，不授权对已开会话的旧消息写。`policy=native_only` 不阻断这条创建路径。

管线失败语义：

- 屏读步距 2 秒、键间隔 1.5 秒、物化 15 轮 × 2 秒（30 秒）；失败终态带中文现场，**窗口保留供查看，不自动清场**；
- OpenCode 新窗出现任何未核验的确认/选项对话框时，管线记 `dialog_present` 并**零键零文本**失败，不代按；
- 未识别屏失败把末次屏读文本快照落 `~/.tuvis/create-evidence/`，路径进 detail 与审计；
- 管线**不自动补发、不自动重开**：失败后手机回表单，用户可改目录/首句重试；同目录结果未知时用原 requestId 核对或等待，不允许悄悄另发。只有主机证明进程从未启动，才释放对应待核对 ID，后续由用户触发新请求。

### 3.5 新建与恢复独立于 OpenCode 写开关

OpenCode 已开会话的旧消息写通道（发送、排队、审批、答题、切档等）已由策略层退役。`read_policy` 返回 `NativeOnly`，`acquire_legacy` 对 OpenCode 返回 `OC_LEGACY_DISABLED`；逐会话还有原生归属屏障（`native_owned` / `OC_ROUTE_CHANGED`）作为纵深防御。两者都只约束已开会话的旧写入口，无需开启旧写即可进入以下窗口路径：

- `POST /session-create`（Windows 窗口型）：只对本次核验的新窗起窗并提交首句一次；
- `POST /session-open` 与桌面 `session_open`：只按原 ID/目录开原 TUI，不写业务消息。

旧会话的写控制与窗口生命周期分开：窗口被关闭、归档或换服务代际，不会自动改变写准入；反过来，旧的写开关状态（含历史 `legacy_compatible` 配置值）也不会放行或阻断新建与恢复。创建与恢复据此可在旧写关闭的情况下继续工作，不构成对旧写的重新授权。

macOS 上 `session-create` 对 OpenCode 返回 `OC_LEGACY_DISABLED`，原因是平台路由（macOS 走原生创建），不是旧写开关；两者文案同码但语义不同，排障时应区分。

## 4. 历史恢复

### 4.1 只开原工具、原目录、原 SID，零新建、零首句

恢复命令表是纯函数（`RESUME_TABLE`，`src-tauri/src/inject/resume.rs:123`），只收录已实测取证的工具与参数：

| 工具     | 恢复命令模板              | 查证依据                                                             |
| -------- | ------------------------- | -------------------------------------------------------------------- |
| claude   | `claude --resume {id}`    | claude 2.1.251 `--help` 实测                                         |
| codex    | `codex resume {id}`       | codex-cli 0.154.0；默认按 cwd 过滤候选，spawn cwd 落在项目目录即满足 |
| kimi     | `kimi --session {id}`     | kimi 2.0.0 `--help` 实测                                             |
| opencode | `opencode --session {id}` | 1.18.31 实测；2.2.5 隔离环境实跑载入已关会话                         |

未入表工具返回 `no_resume_command`，无目录返回 `no_cwd`，两者都在出手前拦截（前端按钮禁用或回执 404），spawner 零出手。会话 ID 一律取自本机会话快照或归档登记行，不回显远端请求原文；`cmd /k` 的元字符解析面不接触远端输入。

恢复过程不创建新会话、不重放任何正文：管线只构造起窗命令并观察窗口，没有首句注入步骤；回归用例 `hd_restore_zero_message_injection_single_dispatch_accounting` 锁定"零消息注入、单次派发"的计数。

### 4.2 恰一窗与待确认态

OpenCode 恢复进入 `inject::restore_pending` 状态机（`src-tauri/src/inject/restore_pending.rs`），其余工具保持"出手成功即回执"的既有语义。关键约束：

- **出手前原子占位**：三核对（目录可解析、登记端点回环、登记进程身份可读）通过后、spawner 出手前，按会话取得唯一恢复权；桌面与远程并发同一会话恰一窗，败者转复查观察，零第二次出手。
- **请求唯一标识**：占位携带 `request_token`，核销、释放、状态推进都按 token 比对，迟到结果只归自己的请求。
- **状态三分**：准备中（观察器不得核销）/ 已交付 / 待观察；核销只接受非准备中形态。
- **起窗前窗口基线**：出手前一次观察快照，核销要求确认窗口不属于基线，旧窗口不能提前核销新恢复。
- **观察五要素**：窗口 + 会话（命令行含目标 SID 特征）、目录（进程 cwd 归一等于目标目录）、服务与代际（登记发现全链 + 代际锚全等）、serve 连接就绪（候选 pid 持有到目标端点的 ESTABLISHED 连接）。任一要素读不到按 fail-closed 不确认。
- **重复请求零出手**：待确认未核销时重复恢复幂等返回 `pending + OC_RESTORE_PENDING`；显式放弃清占位，但交付仍在执行时放弃暂缓（`RestoreFlow::AbandonDeferred`），避免"放弃后原请求仍交付、新请求又取得占位"的两窗。
- **交付未知不二窗**：osascript 超时/等待失败、或已交付但效果回查未命中，一律按交付未知收口，不转备用终端；只有 spawn 明确失败（请求未达终端）才允许降级次选。
- **创建账本交叉检查**：目标 SID 若仍在 OpenCode 创建账本 `opencode_native_creates` 中，恢复入口直接返回 `OC_RESTORE_PENDING`（409），要求先核对原创建记录；窗口交付闭包在发送前再查一次，堵住"创建结果未知却另开一窗恢复"。

### 4.3 版本边界：定位到 2.4.3 不代表历史恢复放行

两套版本结论要分开读：

- **Windows 写准入**：`windows_admission` 只登记 OpenCode **v2.4.3** 托管 A（`managed/registered`）九项操作，证据见 [v2.4.3 写准入取证](../evidence/2026-12-05-opencode-v2.4.3-windows-send-admission.md)。这是消息写通道的准入，不覆盖新建、打开或历史恢复。
- **恢复版本门**：OpenCode 恢复链在生产装配中先用共用定位器解析二进制，再执行 `--version` 有界探测并与登记版本 `OPENCODE_ANCHORED_VERSION = "2.2.5"` 严格比对（`resume.rs:349`、`verify_opencode_resume_version` `:1393`）。不相等返回 `OPENCODE_VERSION_MISMATCH`；探测失败返回 `OPENCODE_VERSION_PROBE_FAILED`；二进制缺失/不可执行另有结构化码。全部 fail-closed，spawner 零出手，不因"能跑"或"版本更新"放行。

因此，在本机定位到 Windows OpenCode 2.4.3（甚至版本显示正常）**不代表**历史恢复可用：恢复仍要求版本探测结果为 2.2.5。当前没有 2.4.3 的恢复语义证据；`--session` 语法也只在 1.18.31 与 2.2.5 有实测记录。升级恢复锚点必须同时满足三件事：改锚定常量、在 `attribution_evidence` 登记复验、完成同款隔离语法复验（`resume.rs:344`）。macOS 原生创建后的"打开已创建会话"同样走这条定位器 + 2.2.5 版本门（`prepare_created_opencode_terminal` `:1404`），不因创建成功而跳过。

### 4.4 双端消费与 macOS 原生通道

- **Windows**：wt 优先（`where wt` 首行完整路径，进程级缓存），spawn 失败降级 conhost 一次（`CREATE_NEW_CONSOLE`）；cwd 由 `current_dir` 继承。`/k` 载荷首 token 若非路径形态，先由共用定位器钉成绝对入口（`pin_launch_entry` `:1575`），失败即结构化 Err、零出手；元字符载荷经 `cmd_payload_raw` 逐 token 引号，含 `%` 或引号则明确拒绝；子进程环境设 `NoDefaultCurrentDirectoryInExePath=1`，压掉 cmd 的当前目录优先解析面。
- **macOS**：Terminal.app 优先（`do script` + 独立聚焦段），iTerm2 次选；osascript 等待执行并捕获 stderr/退出码，TCC `-1743` 转自动化授权指引；出手后 3 秒 × 500 毫秒效果回查。非 OpenCode 工具回查实际绝对入口、可执行文件名与原固定参数/SID，也保留原命令表特征识别 npm 包装器转发。命中任一已知形态即可核对，同一任务交付未知时仍不补开另一窗。OpenCode 的脚本载荷带 shell 单引号，效果特征用 argv 直拼无引号形态。
- **macOS OpenCode 远程恢复的额外原生校验**：远程端点对 macOS OpenCode 不走登记猜测，而是 `validate_existing` 目标目录 → `discover_create_service` → 原生 `/api/info` 与 `/api/session/{sid}` 读回 → `bind_session` 绑定 → 目录等值且未变化 → `open_verified_opencode`（创建代际核验 + `Opened` 观察）（`src-tauri/src/remote/api.rs:12852`）。桌面命令没有这条原生绑定分支，走通用预备链（登记发现/自托管 + 2.2.5 门）；两端共用同一 pending 状态机，但 macOS OpenCode 的远程入口多一层原生身份核验，报告中应如实标注通道差异。

显式连接形态（opencode 登记在场）用 `--server <回环端点>` 连接已有 serve，不自托管；密码不经命令文本、osascript 参数、argv、日志或回执，改由 0600 受控 env 文件在交付时刻落盘、载荷 `source` 后即删（`EnvSecret`，`resume.rs:417`）。端点非回环、登记 pid 已死、目标目录不可解析均在出手前 404，不写审计。

### 4.5 共用看板、监听与归档配套

看板 GET 和 SSE 共享一次扫描的快照及版本。迟到的跃迁不得覆盖更新的卡片；同 SID 的扫描行升级到逐窗行要求 PID 和无损创建代际一致。旧窗离线时保留原选择等用户重选，不用同 PID 的新进程补位。归档和打开请求携带工具类型，同 SID 的不同工具不会互相覆盖或误恢复。

远程监听按代际登记 SSE，停止只回收该代的订阅与连接。配对存储暂不可读不等于用户已撤权，接口区分明确的拒绝和暂时不可用。Codex 和 ZCode 的 SSE 只接入共用监听生命周期，不因此改自己的消息或会话协议。

## 5. 测试与实机缺口

下表列出自动化验收契约。执行结果以对应提交的测试报告为准，夹具通过不代替实际 GUI/TUI 起窗或恢复验收。标注的用例数按测试属性宏计，含 `cfg(windows)` / `cfg(target_os = "macos")` / feature 门控的条目不保证在每个平台都实例化。

### 5.1 定位

| 用例                                                 | 断言要点                                                                                                                                                                                                                                                                                                                             |
| ---------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `tests/program_locator_contract.rs`（20 例）         | 显式优先；相对/缺失显式不回落；不可表示字符拒绝；`.txt` 不作入口；PATH 顺序与空段；相对 PATH 项不查 cwd；opencode 规范位 > env > PATH；env 缺失诚实失败；破损规范位不回落；env 不被其它工具消费；npm `.cmd` 解析真实 exe；孤立 `.cmd` 跳过；其它工具包装器接受且标记；WindowsApps 跳过；白名单与新建四家一致；版本解析只收数字 token |
| `program_locator.rs` 单测（11 例）                   | 显式覆盖 PATH；相对/缺失/怪字符拒绝；opencode 规范位与环境顺位；`.cmd` 包装器规则；版本前缀剥离                                                                                                                                                                                                                                      |
| `tests/settings/toolProgramSection.test.tsx`（8 例） | 挂载只解析不探测版本；刷新才探测；`version=null` 显示未知；包装器说明；选文件写绝对路径；取消零写；清除恢复自动；显式失效显示错误且不假称可启动                                                                                                                                                                                      |

### 5.2 新建

| 用例                                                                                                          | 断言要点                                                                                                                                                                                                                                                                                                      |
| ------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `tests/opencode_native_windows_window_only_create.rs`（13 例，`cfg(windows)` + `opencode-coordinator-tests`） | 默认 `hi` 恰一次并拿到真实会话；显式首句恰一次；同目录旧会话同 `hi` 不确认；观察缺失/外来 SID 不确认；回读证据不足不确认；Pending 后 Found 恰一次；Pending 有界且零发送；重复 requestId 不起第二窗不发第二次；绝不指向既有 TUI；Ambiguous 零写；RootGone 零发送失败；物化超时有界且单次发送；同 ID 异载荷冲突 |
| `remote/server.rs` create 族测试                                                                              | 非 ASCII 路径 400 与 trim 契约；junction 指向黑名单拒绝；黑名单带定位详情；首句超长 400；白名单/启用/可解析三道门；全局单飞与终态后可重建；status 404 与 done 快照；审计 ok/failed；候选目录聚合                                                                                                              |
| `CreateSessionSheet.test.tsx`（49 例）                                                                        | 留空省略 `firstMessage`；Windows 策略下走共享入口；`done` 无 SID 不假成功不导航；按目录复用 requestId；存储写失败零 POST；连续点击只发一次；进度轮询；错误分诊；终态跳转                                                                                                                                      |

### 5.3 恢复

| 用例                               | 断言要点                                                                                                                                                                      |
| ---------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `resume.rs`（62 例）               | 命令表与未入表拦截；Windows wt/conhost 构造；macOS 脚本与聚焦分离；交付未知分类；受控 env 文件生命周期；版本门活桩；OpenCode 显式/自托管载荷                                  |
| `restore_pending.rs`（33 例）      | 并发恰一窗；未核销复请求零出手；创建账本拒绝；迟到观察；基线排除；显式放弃与暂缓；零消息注入单次派发                                                                          |
| `remote/server.rs` session-open 族 | PIN 门禁 403；`no_cwd`/`no_resume_command` 404；G2 前缀哨兵 404 且不写审计；OpenCode 未核验不起窗；信任提醒与 casing 复用；pending 拒绝/复查核销/放弃/出手失败/macOS TCC 指引 |
| `tests/opencode_native_remote.rs`  | macOS 原生创建/恢复回执、占位意图、预览与恢复路径（macOS 测试环境）                                                                                                           |

### 5.4 实机缺口（如实申报）

- **Windows 历史恢复 2.4.3 无证据**：当前恢复门固定 2.2.5，未安排也不应把 2.4.3 的写准入当作恢复放行。Windows OpenCode 新建/恢复的 2.4.3 实机结论不在本文范围。
- **Windows 共享新建集成用例是脚本化夹具**：起窗、定位、观察、回读全部经注入缝，不启动真实窗口；真实四家矩阵 `tests/create_e2e.rs` 为 `#[ignore]` 实机测试，本轮未运行。
- **macOS 实机未在本轮复验**：原生创建/恢复用例需 macOS 测试环境；osascript 开窗、TCC 授权、效果回查仍归 Mac 回传清单。
- **OpenCode 恢复端点用例带环境前置**：无规范安装位或版本不是 2.2.5 时会打印"跳过"，跳过不等于通过。
- **版本未知语义**：探测失败只表示未知，不表示不兼容；设置页与回执都不得据此下负面结论。

## 6. 待裁决：D21 裸命令与固定 `--standalone`

**上位原文。** `docs/MASTER-PLAN.md:227`（D21）写「边界=四家固定 CLI 裸命令、无任意参数」。**实现事实。** `CREATE_COMMAND_TABLE` 对 OpenCode 使用 `opencode --standalone`（HEAD 提交 `050f7b76`，2026-10-06 引入；HEAD 文件第 228 行，当前工作树第 247 行）；生产主链与 Windows 受控直起都按该表取固定 token（`--standalone` 为唯一的非裸命令特化）。

**差异性质。** 这不是本次分支新增，也不是手机可传参数：

- 手机请求体没有参数位，`--standalone` 由服务端命令表固定给出，属白名单内的静态 token；
- 该参数有实证理由：OpenCode 2.x 默认是"前台 TUI + 独立后台服务"，默认端口被常驻服务占用时裸命令会停在 `Starting background server...` 重试环，`--standalone` 用私有 server 保证 TTY 内出 TUI；resume 侧不受影响，仍用裸 `--session`（`resume.rs:233`–`:247`、`:2742` 用例）。
- 与 D21 字面的"裸命令"存在直接差异：固定参数是"无任意参数"之外的第二层特化，D21 现有措辞未覆盖。

**本文不做处置。** 不修改 `docs/MASTER-PLAN.md`、不移除 `--standalone`、不把该差异标记为合规已决，也不据此推断其它工具可以加参数。可选路径留用户裁决：

1. 保留现状，并由用户在 D21 或专门裁决中明确"服务端固定参数、手机不可传参"的解释；
2. 修订 D21 措辞以覆盖固定参数；
3. 以实机证据评估退役该参数，并补端口竞争下的替代方案。

在裁决前，代码维持现状；本文只作为待裁决项记录，不代签合规。

## 7. 引用关系

- 同目录 [OpenCode 原生操控](opencode-native-control.md)：macOS 基线与 Windows 逐操作对齐、同窗绑定、实际通道与验收边界；本文件不复制其逐操作矩阵。
- [项目总纲](../../MASTER-PLAN.md)：D20–D23；其中 D21 见 `:227`。
- [OpenCode v2.4.3 Windows 写准入取证](../evidence/2026-12-05-opencode-v2.4.3-windows-send-admission.md)：写通道证据，不覆盖恢复。
- [OpenCode 远程写入原生化收口与复查标准](2026-11-23-OpenCode远程写入原生化收口与复查标准.md)：写通道与历史恢复的分工基线。
