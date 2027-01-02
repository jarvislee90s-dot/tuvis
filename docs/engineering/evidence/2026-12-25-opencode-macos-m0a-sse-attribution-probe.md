# CLI 原生能力回报 · OpenCode / macOS / v2.6.6 / M0a SSE 事件归属可行性探测（No-Go）

> 本报告已完成脱敏：不含用户名、绝对用户路径、真实端口或地址、原始 PID、会话 ID、令牌、凭据、原始日志、数据库内容或用户业务文本。所有实例与对象均使用匿名代号：`M`（托管服务）、`A`/`B`（共享库双服务）、`W_bare`（日常裸命令窗口）、`W1`/`W2`（同会话双窗）、`WB`（接入 `B` 的对照窗）、`S`（空白合成会话）、`proj`（临时空项目目录）、`pxA`/`pxA2`/`pxB`（环回检视/断流代理实例）、`<PORT>`（回环端口占位）、`<ISOL>`（临时隔离根目录）、`<HOME>`（主目录占位）。
>
> **增补报告互链**：针对下文 §3 中「空隔离根卡在 `Starting background server...`」「无代理直连裸 `opencode` `18 s` 轮询 `estab_to_srv = 0`」与 §5 中「代理拓扑 `T = 5 s` 连接归零」三项观测现象的定向根因核验（360 帧无代理高频采样），见 [M0a-bis 裸命令无代理直连定向核验报告](2026-12-25-opencode-macos-m0a-bis-bare-direct-probe.md)。

## 1. 先给结论

- **M0a 判定：`No-Go`（触发止损红线）**：
  - 依据[macOS 平台适配](../specs/opencode-native-control.md#macos-平台适配)与 H02 §2 禁止信号清单（写通道心跳、`server.connected`、RPC 接触型新鲜度、自写自捕的 nonce、登记/`/api/info`/`LISTEN` 单项、共享库内容标记、`re-setup`），**当前 `opencode v2.6.6`（macOS `arm64`，SHA-256 `6cf372013e95085a93ebfad70addd126c32fa7c4792d3c933021fb38f158756f`）不存在可独立证明「原窗口当前有效 SSE 事件连接仍绑定至目标服务」且不违反 H02 禁令的运行时只读证据**。
  - **四层证据面穷举结果一致否定**：TUI 插件 `ctx` 与全局对象、服务端插件 `ctx`、OpenAPI `/openapi.json` 端点、macOS 内核 `libproc`（`PROC_PIDFDSOCKETINFO` / `socket_fdinfo`）均无法在不读取进程内存、不做深度包检测、不依赖 H02 禁止信号的前提下区分活跃 `/api/event` SSE 长连与残留 HTTP keep-alive 连接。
  - **核心反例已实证复现**：在仅切断 `/api/event` SSE 流且保持服务存活的场景中，断连后 `T+0.8s` 时 `sse=0` 而 `http=19, libproc_estab=19`，纯 `TCP ESTABLISHED` 被 19 条残留 HTTP keep-alive 误导（`TCP_FOOLED = True`，错误接受 `1/1`），同时 `ctx.data.listen` 增量事件为空（`[]`），合规候选拦截计数 = `0`。
- **止损执行与现状**：
  - 按 v4.1 §2.1(b) 止损红线：**不启动 M0b 生产免登记切换实现，当前保持 macOS `v2.6.6` 只读**；本轮未修改 `docs/MASTER-PLAN.md` 与 `attribution_evidence.rs`。
- **双端口径实况申报**：
  - 基于 M0a-1 只读源码审计，**Windows 现行生产同样没有独立的「TUI → 服务 SSE 事件归属」证据**（`opencode_tui_route.mjs` 在 `win32` 禁用 echo-challenge 且不订阅事件；`windows_projection.rs` 的 `read_events` 为 Tuvis → 服务的自身刷新泵，而非 TUI → 服务）。
- **供用户裁决的两个选项**：
  - **选项 A（严格维持 v4.1 §2.1(b) 红线）**：保持 macOS 只读，等待上游 OpenCode 提供可只读查询的 SSE 订阅身份/连接代际接口后再重开 M0a。
  - **选项 B（显式对标 Windows 口径，需用户书面拍板改规）**：若用户接受与 Windows 同等的「纯物理 TCP 反向元组完整性 + 进程微秒代际 + `KERN_PROCARGS2` + 服务桥 v2 + 同连接 `verify_acceptor`（并明确接受极端断连瞬间 ~数秒内残留 HTTP 套接字的残余边界）」，由用户书面修订设计后另行放行 M0b。

## 2. 基线和执行边界

| 项目 | 本轮事实 |
| --- | --- |
| 平台、架构、分支与代码提交 | macOS `27.0.1`（`arm64`）；分支 `feat/opencode-native-queue-recovery`，基线提交 `36b9b61d`（保留 Step 1 与 M-1 未提交改动，未修改 `docs/MASTER-PLAN.md` 与 `attribution_evidence.rs`） |
| 被测对象 | `opencode v2.6.6`（macOS `arm64`，SHA-256 `6cf372013e95085a93ebfad70addd126c32fa7c4792d3c933021fb38f158756f`） |
| 实验范围与目标层级 | **N0–N2 可行性探测（M0a）**：覆盖日常裸命令 `opencode` 启动观察、四层只读 SSE 证据面穷举审计、5 类核心场景正反例实验，以及 Windows vs macOS 只读源码对照审计。**未执行** M0b 实现、N4/N5 业务写验证或真实产品联调 |
| 隔离措施 | 全部探测运行在临时隔离根 `<ISOL>` 内，`env -i` 覆写 `HOME`、`XDG_CONFIG_HOME`、`XDG_STATE_HOME`、`XDG_CACHE_HOME`、`XDG_DATA_HOME`、`TMPDIR`；启动前执行 `opencode debug paths` 逐行核验全部路径位于 `<ISOL>` 内。配置固定 `autoupdate: false`、`share: "disabled"`、`model: "none/disabled-model"`；仅回环监听，Python 客户端显式 `ProxyHandler({})` 禁用系统代理 |
| 副作用与清理 | 零模型调用、零业务写、零触碰真实配置与已有宿主进程；结束后全部隔离目录删除，基线 `opencode` 进程数前后一致（泄露 = `0`） |
| 证据来源 | 独立 C `libproc` 探针（调用系统 `PROC_PIDFDSOCKETINFO` / `socket_fdinfo` 等接口）+ Python 环回检视/断流代理 + `tmux` 启动隔离 `opencode` + 插件探测脚本 + `/openapi.json` 筛选审计 + 仓内 Rust/JS 源码只读审计 |
| 观测边界 | 四层证据面穷举完整；5 类断流场景中代理注入采用显式 `--server` 形态以在不改系统网络栈的前提下选择性拦截 `/api/event`。未验证内核级 `pf` / socket 级针对直连托管服务的单流注入；亦未排查无代理直连裸 `opencode` 18 s 轮询中 `estab_to_srv=0` 的根因（见 §3） |

- **前置工程发现（隔离 `service.json` 双处拆分）**：隔离启动 `opencode serve --service` 时，`service.json` 分两处落盘：
  - 配置目录 `<ISOL>/config/opencode/service.json`：含 `['hostname', 'port']`；
  - 状态目录 `<ISOL>/state/opencode/service.json`：含 `['id', 'password', 'pid', 'url', 'version']`。
  - 后续若设计读取隔离/托管服务配置，须区分配置目录（地址/端口声明）与状态目录（运行态实例 ID、PID、URL、版本与口令）。

## 3. 日常裸命令 `opencode` 启动实测事实

为补齐上一轮 [N2 报告](2026-12-25-opencode-macos-v2.6.6-libproc-and-bridge-probe.md) 中「未覆盖日常裸命令 `opencode` 启动（无预启 `serve --service`、无 `--session`）」的观测盲区，本轮执行了两组隔离对照子实验：

| 子实验 | 预置条件 | 启动方式 | 观测到的关键事实 |
| --- | --- | --- | --- |
| **子实验 A**（空隔离根） | 全新空隔离根 `<ISOL>`，未配置服务端口，默认回环端口空闲未被占用 | `tmux` + `env -i` 直接运行裸 `opencode`（`W_bare`） | 画面长期停留在 `"Starting background server..."`（`15 s` 内无 TUI/服务插件加载、无观察器注册、无 `service.json` 生成），并拉起 `2` 个无 TCP 套接字的 `opencode serve --service` 子进程 |
| **子实验 B**（仅预置端口） | 仅预置隔离 `service set hostname/port`（指向 `<PORT>`），不预启服务、不传 `--session` | `tmux` + `env -i` 直接运行裸 `opencode`（`W_bare`） | **`T=1s`**：自动拉起 `1` 个 `opencode serve --service` 子进程（进程数增 `2`），TUI 插件与观察器即完成加载并登记 `{"keys": ["at", "route"], "route_type": "home"}`，状态目录 `service.json` 就绪；<br>**`T=2s`**：服务侧插件完成加载（即裸 `opencode` 首页启动即触发了项目目录的服务插件加载，与此前预启 `serve --service` 仅 `POST /api/session` 时的惰性未加载不同）；<br>**TCP 连接形态（`lsof` 摘要）**：裸 TUI 进程 `listen=1, estab=15`；自动拉起的 `serve --service` 子进程 `listen=1, estab=17` |

- **未决说明（观测局限，非推断）**：在无代理直连裸 `opencode` 的一次快速复测（`18 s` 轮询）中，`find_bare_pid` 按预期端口采样到的 `estab_to_srv` 为 `0`（采样窗口内未命中目标端口套接字）。该现象的具体原因（例如窗口进程匹配时机、实际端口选择或短窗回收）尚未排查定位，在此如实标注为观测局限，不作归因推断。

## 4. 独立只读 SSE 运行时证据面穷举审计（四层）

围绕「能否在不违反 H02 §2 禁令的前提下，只读证明原窗口当前存在绑定至目标服务的有效 SSE 连接」，逐层穷举四个候选证据面：

| 层级 | 审计对象 | 实测枚举 / 结构事实 | H02 §2 合规与可辨识性判定 |
| --- | --- | --- | --- |
| **第 1 层 · TUI 插件 `ctx` 与全局对象** | TUI 插件回调上下文 `ctx` 及其子对象、`ctx.data.listen` 事件信封 | - `ctx` 全部 **13 个顶层键**：`options`, `location`, `app`, `renderer`, `client`, `data`, `attention`, `theme`, `themeMode`, `markdown`, `keymap`, `storage`, `ui`。<br>- **不存在** `ctx.server`、`ctx.event`、`ctx.state`、`ctx.sync`、`ctx.connection`、`ctx.api`；`server_url_present = false`。<br>- `ctx.client.event` 仅含 `["subscribe"]`；`ctx.client.server` 仅含 `["info", "pair", "connect"]`；`ctx.data` 仅含 `["on", "listen", "session", "project", "shell", "job", "location"]`，均无活跃 SSE 订阅状态、目标实例 ID 或连接代际。<br>- 实测 `ctx.data.listen` 回调收到 `15` 条事件、`13` 种唯一形状：仅 `{name, details}` 信封，含 `server.connected`（`details: ["data","id","type"]`）与域更新事件（`integration.updated`, `provider.updated`, `model.updated`, `agent.updated`, `command.updated`, `skill.updated`, `artifact.updated`, `websearch.updated`, `reference.updated`, `plugin.updated`）；**断连时零事件（`evs = []`）** | **不可用 / 违反禁令**：`server.connected` 属 H02 §2 明确禁止的放行信号；`*.updated` 属域内容变更而非连接存活性证明，且断开 SSE 期间完全静默，无负向断连信号 |
| **第 2 层 · 服务端插件 `ctx`** | 服务端插件回调上下文 `ctx` | - `ctx` 全部 **26 个顶层键**：`app`, `location`, `options`, `agent`, `aisdk`, `command`, `credential`, `event`, `experimental`, `generate`, `model`, `provider`, `integration`, `mcp`, `permission`, `plugin`, `reference`, `rpc`, `skill`, `storage`, `tool`, `vcs`, `websearch`, `worktree`, `session`, `shell`。<br>- `ctx.event` 仅含 `["subscribe"]`，无 `server` / `client` / `connection` 对象，无法只读枚举活跃 SSE 订阅者及其远端套接字/窗口身份 | **不可用**：服务端插件不暴露订阅者表、连接句柄或对端身份 |
| **第 3 层 · OpenAPI `/openapi.json` 端点** | 筛选全部含 `event` / `sse` / `stream` / `subscri` / `client` / `conn` / `socket` / `health` / `status` / `info` / `debug` / `tui` / `sync` 的路径，并直连 `/api/event` | - 命中的关键只读路径仅见：`/api/event`、`/api/info`、`/api/debug/location`、`/api/debug/heap-dump`、`/api/vcs/status`。<br>- **不存在**任何活跃 SSE 订阅者或客户端连接诊断端点。<br>- 直连 `/api/event` 确认 `content-type: text/event-stream`，原始帧结构仅见 `server.connected`（键 `['data','id','type']`）与 SSE 注释保活帧（`: ...`，不透传给插件） | **不可用**：无订阅者/连接诊断 API；`/api/event` 自身仅提供 `server.connected`（禁令项）与不透传插件的注释保活帧，且新开直连读的是「Tuvis → 服务」而非「原窗 TUI → 服务」 |
| **第 4 层 · OS 内核 `libproc`** | `PROC_PIDFDSOCKETINFO` / `socket_fdinfo` 对比真实 `/api/event` SSE 套接字与普通 HTTP keep-alive 套接字 | - SSE 套接字：`(rcv_cc=0, snd_cc=0, tcpsi_flags=1140982756, soi_options=8)`<br>- HTTP keep-alive 套接字：`(rcv_cc=0, snd_cc=0, tcpsi_flags=1140982756, soi_options=8)`（抽样前 `5` 条全等） | **不可用**：内核套接字元信息**完全比特级一致**，OS 层无法在不做深度包检测或进程内存读取（严禁）的前提下区分 SSE 长连与空闲 HTTP keep-alive |

**四层审计小结**：在当前 `opencode v2.6.6` 上，无论是插件层（TUI / 服务端）、HTTP 协议管理面（OpenAPI）还是 OS 内核套接字层（`libproc`），均**不存在合规且独立的只读 SSE 事件归属证据**。

## 5. 五类核心场景实测矩阵与正反例计数

实验拓扑：独立 C `libproc` 探针 + Python 环回检视/断流代理 + 显式 `--server` 接入 `pxA` / `pxA2` / `pxB`（均指向 `<PORT>` 占位）+ 共享数据库双服务 `A` / `B`（验证 `B` 读 `S` 返回 HTTP 200）。

| 场景 | 操作与采样时刻 | 代理流计数与 `libproc` 观测 | 插件事件 `ctx.data.listen` | 判定与计数 |
| --- | --- | --- | --- | --- |
| **场景 1 · 空闲长连接（20 s）** | `INIT` | `sse=1, http=16, libproc_estab=17`，路径 `/api/event` | — | 空载下存在连接池周期回收与重连，代理每次均可见新 SSE 流（前两帧为初始数据与短保活帧，`chunks` 复位至 `2`）；窗口并非单一永恒不变的 TCP 元组 |
| | `T=5s` | `sse=0, http=0, estab=0` | `new_evs=[]` | 回收瞬间全部归零 |
| | `T=10s` | `sse=1, chunks=[2], bytes=[523], http=20, estab=21` | `new_evs=[('listen', None)]` | 重连后恢复 |
| | `T=15s` | `sse=1, chunks=[2], bytes=[523], http=22, estab=23` | `new_evs=[('listen', None)]` | 周期重连后仍为 2 帧 |
| | `T=20s` | `sse=1, chunks=[2], bytes=[522], http=19, estab=20` | `new_evs=[('listen', None)]` | 同上 |
| **场景 2 · 断连残留 HTTP 反例（核心反例）** | 断前基线 | `sse=1, http=19, estab=20` | — | 基线正常 |
| | 仅切断 `/api/event`（`sever_sse killed=1`，后续重连返回 HTTP 503，记录 `BLOCKED_SSE` `4` 次）→ `T+0.8s` | **`sse=0, http=19, libproc_estab=19`** | **`[]`**（无任何增量事件） | **`TCP_FOOLED = True`**：纯 `TCP ESTABLISHED` 在断连初期**错误接受 = `1/1`**（被 19 条残留 HTTP keep-alive 误导）；**候选独立 SSE 证据有效拦截 = `0`**（无合规候选） |
| | 持续 503 阻断 → `T+4.3s` | `sse=0, http=2, estab=0` | `[]` | `TCP_FOOLED = False`：数秒后随连接衰减方才归零，断连初期存在不可消除的窗口期误判 |
| **场景 3 · 断开后重连** | 解除拦截后 `0.76 s` | `sse=1, cport_changed=True, http=24, estab=23` | 仅收到 `1` 次事件（`server.connected`） | 客户端自动换端口重建 `/api/event`；唯一可见通知 `server.connected` 属 H02 禁止放行信号 |
| **场景 4 · 同会话双窗（`W1`/`W2` 同开 `S`）** | 断前基线 | `W1(sse=1, http=23, estab=23)`；`W2(sse=1, http=15, estab=16)` | — | 两窗各自独立连接 |
| | 仅切断 `W1` SSE `1.5 s` 后 | `W1(sse=0, http=0, estab=0)`；`W2(sse=1, http=15, estab=16)` | — | 双窗物理隔离正确，**跨窗污染 = `0`**（`W2` 零受影响） |
| **场景 5 · 旧服务 `A` 存活对照组（`A`/`B` 共享库）** | `A` 保持存活且 `W1` 在 `A` 上断流；`WB` 独立接入 `B` | `W1_sse=0, W1_http=3`；`WB_sse=1, WB_http=15`；`libproc` 核对：`W1 -> pxA = 0, W1 -> pxB = 0`；`WB -> pxB = 16, WB -> pxA = 0` | — | 物理连接严格隔离，**跨服务错误接受 = `0`** |

- **核心计数汇总**：
  - 纯 `TCP ESTABLISHED` 在断连残留 HTTP 反例（`T+0.8s`）中**错误接受 = `1/1`**；
  - 符合 H02 §2 禁令的候选独立 SSE 证据**有效拦截 = `0`**（无合规候选）；
  - 双窗隔离：跨窗污染 = `0`，健康对照窗 `W2` **错误拒绝 = `0`**；
  - 共享库旧服务存活对照：跨服务错误接受 = `0`，健康对照窗 `WB` **错误拒绝 = `0`**。
- **跨源采样差异注记**：代理连接追踪与 `libproc` 采样之间存在少量非原子时差计数差（如场景 2 `T+4.3s` `http=2` vs `estab=0`、场景 3 `http=24` vs `estab=23`、场景 5 `W1_http=3` vs `W1->pxA=0`），反映两套独立采集通道在连接快速收放瞬间的时间差，不影响上述定性判定。
- **观测边界声明**：上述 5 类场景的代理注入使用了显式 `--server` 形态，以便在不修改系统网络栈的前提下选择性拦截 `/api/event`；未验证内核级 `pf` / socket 级针对直连托管服务的单流注入，亦未验证无代理直连裸 `opencode` 在 `18 s` 轮询下 `estab_to_srv=0` 的根因（见 §3）。

## 6. Windows vs macOS 双端判据对照与 M1a 保护护栏

基于 M0a-1 只读源码审计，双端实际核查链与共性隐患对照如下：

### 6.1 Windows 现行生产并无独立 TUI SSE 事件归属证据

- [`opencode_tui_route.mjs:19-20,73-75,175-180,199-210`](../../../src-tauri/src/monitor/opencode_tui_route.mjs#L19-L210)：第 `19-20` 行明确注释不订阅事件流；第 `73-75` 行（`nativeEchoSupported`）在 `win32` 禁用 echo-challenge；第 `175-180` 行（`ackTimer`）与第 `199-210` 行（`/current`）仅服务于路由上报确认，不构成事件连接归属证明；
- [`windows_projection.rs:6560`](../../../src-tauri/src/services/opencode_native/windows_projection.rs#L6560)：其中的 `read_events` 是 **Tuvis → 服务** 自身的事件刷新泵，不是 **TUI → 服务** 的事件连接归属证明。

### 6.2 Windows 实际 8 项核查链（源码实读基准）

| 序号 | 核查环节 | 源码依据 | 关键机制 |
| --- | --- | --- | --- |
| 1 | 物理 TCP 反向元组选窗 | [`windows_target.rs:18-47,54-57`](../../../src-tauri/src/services/opencode_native/windows_target.rs#L18-L57)、[`windows_tcp_table.rs:13-105`](../../../src-tauri/src/services/opencode_native/windows_tcp_table.rs#L13-L105) | `GetExtendedTcpTable` |
| 2 | 进程代际时间戳 | [`windows_target.rs:138-168`](../../../src-tauri/src/services/opencode_native/windows_target.rs#L138-L168) | `process_creation` 读取原始 `100 ns` `FILETIME` |
| 3 | 唯一选窗、观察注册与逐操作准入 | [`windows_projection.rs:37-58,3438-3492,6247-6434`](../../../src-tauri/src/services/opencode_native/windows_projection.rs#L37-L6434) | 逐窗绑定与每次操作准入复核 |
| 4 | 启动参数形态判定 | [`projection.rs:801-847`](../../../src-tauri/src/services/opencode_native/projection.rs#L801-L847) | `argv` 解析区分启动形态 |
| 5 | 服务桥权限与握手 | [`bridge_windows.rs:161-268`](../../../src-tauri/src/services/opencode_native/bridge_windows.rs#L161-L268)（`EndpointRecord` / `claim_endpoint` 端点归属）、[`415-420,426,781,832-850`](../../../src-tauri/src/services/opencode_native/bridge_windows.rs#L415-L850)（handshake v1/v2 与内存退役表）、[`1143-1207`](../../../src-tauri/src/services/opencode_native/bridge_windows.rs#L1143-L1207)（`verify_pipe_peer`：`TokenSessionId` / `AuthenticationId`）；命名管道 DACL 位于 `dsh_control/windows_security.rs` 与 `dsh_control/local_ipc/winpipe.rs` | 端点归属、命名管道 DACL、令牌会话/认证 ID 核验、handshake v1/v2、内存退役表 |
| 6 | 同连接接收方终验 | [`client.rs:1402-1473`](../../../src-tauri/src/services/opencode_native/client.rs#L1402-L1473) | `WindowsHttpConnection::verify_acceptor` |
| 7 | 实时契约与历史登记诊断 | [`windows_admission.rs:113-220,344-456`](../../../src-tauri/src/services/opencode_native/windows_admission.rs#L113-L456) | 实时契约判定，历史登记表仅作诊断 |
| 8 | 持久撤销表 | 仓内撤销表持久化层 | 防止已撤销身份复用 |

### 6.3 双端共性隐患（审计新确认）

1. **缺失反向记录误判唯一对端**：[`windows_target.rs:18-47`](../../../src-tauri/src/services/opencode_native/windows_target.rs#L18-L47) 的选窗逻辑在部分出向连接缺失反向记录时，仍可能将剩余唯一匹配对端误判为无歧义；
2. **协议 v1 兼容与退役表仅存内存**：[`bridge_windows.rs:415-416,419-420,781`](../../../src-tauri/src/services/opencode_native/bridge_windows.rs#L415-L781)（`protocol: u8` 缺省 `legacy_protocol() -> 1` 与 `!matches!(hello.protocol, 1 | 2)`）仍接受 `protocol: 1`，且 `retired_incarnations`（[`426,832-850`](../../../src-tauri/src/services/opencode_native/bridge_windows.rs#L426-L850)）仅驻留内存（重启即失）。

### 6.4 M1a 保护护栏

- **禁止**把 macOS SSE 证据硬编码为 Windows 强制准入门禁（必须建模为正交 / 按平台政策注入维度）；
- **保留** Windows 原始 `FILETIME` 精度、`verify_acceptor` 同连接终验、命名管道 DACL 与 `same_session_directory` 精确比较；
- 修复 `select_established_peer` 的反向记录完整性检查前，**必须**在 Windows 实机验证日常 `opencode` 无误杀。

## 7. 止损边界与待用户裁决事项

| 选项 | 政策口径 | macOS 现状与后续动作 | 明确接受的边界 / 前提 |
| --- | --- | --- | --- |
| **选项 A（当前默认止损）** | 严格维持 v4.1 §2.1(b) 硬红线与 H02 §2 禁令 | 保持 macOS `v2.6.6` 只读，不启动 M0b 生产免登记切换；等待上游提供可只读查询的 SSE 订阅身份/代际接口后再重开 M0a | 零降低安全红线；期间 macOS `v2.6.6` 写操作持续封闭 |
| **选项 B（需用户书面拍板改规）** | 显式对标 Windows 现行生产判据口径 | 仅在用户书面修订设计后另行放行 M0b，落地「纯物理 TCP 反向元组完整性 + 进程微秒代际 + `KERN_PROCARGS2` + 服务桥 v2 + 同连接 `verify_acceptor`」 | 必须明确书面接受极端断连瞬间 ~数秒内残留 HTTP keep-alive 套接字带来的残余误判边界（见 §5 场景 2：`T+0.8s` 残留 `19` 条、`T+4.3s` 衰减归零） |
