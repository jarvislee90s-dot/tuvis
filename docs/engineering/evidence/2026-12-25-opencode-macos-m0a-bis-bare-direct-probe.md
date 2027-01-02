# CLI 原生能力回报（增补）· OpenCode / macOS / v2.6.6 / M0a-bis 裸命令无代理直连定向核验

> 本报告为 [M0a SSE 事件归属可行性探测报告](2026-12-25-opencode-macos-m0a-sse-attribution-probe.md) 的定向增补，已完成严格脱敏：不含用户名、绝对用户路径、真实端口或 IP 地址、原始 PID、会话 ID、UUID、令牌、凭据、原始日志、数据库内容或用户业务文本。所有实例与对象均使用匿名代号：`W_bare`（日常裸命令窗口）、`W_sess`（无 `--server` 附着空白合成会话的托管窗口）、`M_auto`（裸 `opencode` 自动拉起的 `serve --service` 子进程）、`S`（空白合成会话）、`proj`（临时空项目目录）、`<ISOL>`（临时隔离根目录）、`<HOME>`（主目录占位）、`<PORT>`（回环端口占位）、`<EXT>`（外部非回环地址占位）。

## 1. 先给结论

- **「直连裸 `opencode` 上 `libproc` 物理归属链是否稳定无闪断？」—— 是（360/360 帧 100.00% 唯一命中，零归零、零歧义、零未解析）。**
  - 累计 **180 秒 / 360 帧**（每 `0.5 s` 一帧）的完全无代理直连高频采样中：
    - `home` 页第 1 个 60 s（120 帧）：`estab_to_srv > 0` = **120/120（100.00%）**，归零 `0` 次，最长连续归零 `0 ms`（`0–58.5 s` 稳持 `15` 条，约 `59 s` 自然回收至 `3` 条）；
    - `home` 页第 2 个 60 s（120 帧，衰减后稳态）：`estab_to_srv > 0` = **120/120（100.00%）**，归零 `0` 次，最长连续归零 `0 ms`（`2` 条 → `52 s` 后稳持最后 `1` 条长连接）；
    - `session` 页 60 s（120 帧）：`estab_to_srv > 0` = **120/120（100.00%）**，归零 `0` 次，最长连续归零 `0 ms`（全程 `18/18/18` 条，零跳变）。
- **两处历史怪现象根因已全部查明**：
  1. **M0a 快速复测 `18 s` 轮询采到 `estab_to_srv = 0`**：**不是**外层 wrapper/启动进程与 TUI 进程分离，**也不是**走了 IPv6/UDS。实证裸 `opencode` 在 `home` 页仅有 `2` 个进程（观察器登记 PID 即持有全部 `15` 条纯 IPv4 `127.0.0.1` 回环连接的真实 TUI 进程 `W_bare`，以及由它拉起的 `M_auto`），`lsof` 与 `libproc` 1:1 精确全等；此前脚本采样到 `0` 系未优先绑定观察器登记 PID、且匹配方向与 `serve` 监听端反向（`M_auto` 仅有 `lport == <PORT>` 而无 `rport == <PORT>`）导致错选或失配。
  2. **M0a 代理拓扑下空载 `T = 5 s` 连接归零**：**不是** OpenCode 在直连托管服务下的周期断零行为，而是 **M0a Python 代理连接池/短超时管理假象**。完全无代理直连下，空闲 HTTP keep-alive 连接约在 `~59 s` 才自然衰减，且衰减后仍稳持 `1` 条长连接不断零，**无任何 `5 s` 周期掉零**。
- **B3 子实验（空隔离根卡在 `"Starting background server..."`）根因**：
  - **与宿主已有 `serve --service` 端口冲突无关**。隔离日志、stdout、stderr 与 `service status` 均零提及宿主端口；无端口配置时，裸 `opencode` 连续拉起 `2` 个无任何 TCP/Unix 套接字的 `serve --service` 子进程，且 `service.json` 未生成、`opencode service status` 为 `stopped`。直接运行无端口 `opencode serve --service` 在 `4 s` 内无输出也未报错退出，证实根因为纯隔离缺省未配置服务端口。

## 2. 基线与执行边界

| 项目 | 本轮事实 |
| --- | --- |
| 平台、架构与构建 | macOS `27.0.1`（`arm64`）；`opencode v2.6.6`（SHA-256 `6cf372013e95085a93ebfad70addd126c32fa7c4792d3c933021fb38f158756f`） |
| 隔离与无代理纪律 | 全部实验在临时隔离根 `<ISOL>` 内执行，`env -i` 覆写 `HOME`、`XDG_CONFIG_HOME`、`XDG_STATE_HOME`、`XDG_CACHE_HOME`、`XDG_DATA_HOME`、`TMPDIR`、`NO_PROXY=127.0.0.1,localhost`；启动前通过 `opencode debug paths`（解析 `realpath`）核验全部路径位于 `<ISOL>` 内。配置固定 `autoupdate: false`、`share: "disabled"`、`model: "none/disabled-model"`。**全程不经过任何 Python 代理**，创建空白会话直连 `service.json` 且禁用系统代理（`ProxyHandler({})`） |
| 探针与副作用边界 | 独立 C `libproc` 探针（`<libproc.h>` + `<sys/proc_info.h>` + `<sys/sysctl.h>`，零警告编译，零 `ps`，仅作只读对照时执行 `lsof -nP -a -p`）；零生产代码改动、零模型调用、零业务写、零触碰宿主配置或进程。结束后全量清理临时目录与隔离 `tmux`，宿主 `opencode` 进程数回归基线（泄露 = `0`） |

## 3. 实验 B1 · 裸命令 `opencode` 完整进程树、地址族与反向元组核验

在 `<ISOL>` 内仅预置隔离 `service set hostname/port`（不预启服务、不传 `--server`、不传 `--session`），通过 `tmux` + `env -i` 启动裸命令 `opencode`（配置目录与状态目录的 `service.json` 端口一致，状态 URL 为 IPv4 回环 `127.0.0.1:<PORT>`）。

### 3.1 完整进程树与 `lsof` / `libproc` 同步对照（`home` 稳定态）

| 角色代号 | `ppid` 归属 | `pid == 观察器登记` | `pid == service.json` | `argv` 摘要 | `libproc`（IPv4/IPv6/UDS） | `lsof` 对照 | 反向元组匹配 `M_auto` |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `W_bare` | `tmux` | **是** | 否 | `<HOME>/.opencode/bin/opencode` | IPv4: `listen=1, estab=15`；IPv6: `0`；UDS: `1` | TCP `listen=1, estab=15`（纯 IPv4）；UDS `1` | `rport == <PORT>`: **`15/15`**；`lport == <PORT>`: `0` |
| `M_auto` | `W_bare` | 否 | **是** | `<HOME>/.opencode/bin/opencode serve --service` | IPv4: `listen=1, estab=17`；IPv6: `0`；UDS: `2` | TCP `listen=1, estab=17`（纯 IPv4）；UDS `2` | `lport == <PORT>`: **`15`**（含 1 条非回环出向 `<EXT>`，不影响回环元组） |

### 3.2 三个根因问题逐一回答

1. **是否存在外层 wrapper 与真实 TUI 进程分离？** — **否**。整个 `<ISOL>` 仅存在 `2` 个进程（`W_bare` 与其拉起的 `M_auto`），观察器登记文件 `~/.tuvis/opencode-tui/<pid>.json` 的 `pid` 就是持有全部 `15` 条回环出向 TCP 连接的真实 TUI 进程；此前 `18 s` 快速复测采到 `estab_to_srv = 0` 系采样脚本未优先绑定观察器登记 PID 所致。
2. **连接地址族、端口与双向反向元组情况如何？** — **100% 纯 IPv4 `127.0.0.1`**（IPv6 监听与已建连均为 `0`），端口与配置及状态目录 `service.json` 完全一致；`W_bare` 的全部回环出向 `ESTABLISHED`（`home` `15` 条 / `session` `18` 条）均在 `M_auto` 上存在精确反向元组，零未解析出向连接，零歧义对端。
3. **`home` 与 `session` 两页 `libproc` 反向元组命中与正反例计数**：

| 页面与启动方式 | 观察器 `route.type` | `loopback_estab` | `matched_srv` | `unresolved` | `ambiguous` | `selected_eq_srv` | 正确接受 / 错误接受 / 错误拒绝 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `home`（裸 `opencode`） | `home` | `15` | `15` | `0` | `false` | **`true`** | `1/1` / `0` / `0` |
| `session`（无 `--server` 附着同一 `M_auto` 打开空白 `S`） | `session` | `18` | `18` | `0` | `false` | **`true`** | `1/1` / `0` / `0` |

> 说明：在尝试用通用快捷键从 `W_bare` 首页自动切换进新建空白会话未果后，`session` 页数据采用「保持同一 `M_auto` 存活、不传 `--server` 启动 `opencode --session <S>`」的纯托管形态补测（观察器起止均确认 `route.type == "session"`，且 `srv_pid` 全程同一实例）。

## 4. 实验 B2 · 无代理直连高频采样统计（60 s × 3，共 360 帧 @ 0.5 s）

按 P0-1 完整性优先算法（全量出向回环 `ESTABLISHED` 必须全部解析、零截断、唯一命中对端 PID）每 `0.5 s` 采样一次：

| 采样窗口 | 总帧数 | `estab_to_srv > 0` 命中率 | 归零次数 | 最长连续归零 | `estab_to_srv` min / median / max | `unresolved` 帧 | `ambiguous` 帧 | `trunc` 帧 | `selected_eq_srv` 命中率 | IPv4 / IPv6 最大匹配 | UDS 计数范围 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| **`home` 第 1 分钟**（0–60 s） | `120` | **`120/120`（100.00%）** | **`0`** | **`0 ms`** | `3 / 15.0 / 15` | `0` | `0` | `0` | **`120/120`（100.00%）** | `15 / 0` | `1–1` |
| **`home` 第 2 分钟**（60–120 s，稳态衰减） | `120` | **`120/120`（100.00%）** | **`0`** | **`0 ms`** | `1 / 2.0 / 2` | `0` | `0` | `0` | **`120/120`（100.00%）** | `2 / 0` | `1–1` |
| **`session` 页**（60 s） | `120` | **`120/120`（100.00%）** | **`0`** | **`0 ms`** | `18 / 18.0 / 18` | `0` | `0` | `0` | **`120/120`（100.00%）** | `18 / 0` | `0–0` |

### 4.1 衰减时序与 M0a 代理拓扑对照归因

- **实测连接数跳变节点（无代理直连 `home` 连续 120 s）**：
  - 第 1 分钟：`0 s` → `15` 条，持续稳持至 `58.5 s`，仅在 `59.0 s` 出现一次回落至 `3` 条；
  - 第 2 分钟：`0 s` → `2` 条，持续稳持至 `51.5 s`，仅在 `52.0 s` 出现一次回落至 `1` 条（并持续至采样结束）；
  - `session` 页：`0 s`–`60 s` 全程 `18` 条，**零跳变**。
- **与 M0a 代理拓扑 `T = 5 s` 归零的对照归因**：
  - M0a 报告场景 1 在 Python 代理下观察到 `T = 5 s` 瞬间 `sse=0, http=0, estab=0`；
  - 本轮完全无代理直连在 `home`（第 1、2 分钟）与 `session` 页共 `360` 帧内**零归零、无任何 `5 s` 周期掉零**。
  - **归因结论**：`T = 5 s` 归零系 **M0a 代理拓扑（Python 代理短超时/连接回收）造成的实验假象**，不代表 `opencode v2.6.6` 直连托管服务存在 5 秒断连闪断。

## 5. 实验 B3 · 未配置端口的空隔离根卡在 `"Starting background server..."`

在不触碰宿主机任何已有进程的前提下，先只读获取宿主 `serve --service` 监听端口个数（`1` 个，仅作内部比对、不落盘），再在全新空隔离根 `<ISOL>`（未执行 `opencode service set`）启动裸 `opencode` 并等待 `10 s` 观察：

| 观测维度 | 实测结果 |
| --- | --- |
| TUI 画面 | 停留于 `"Starting background server..."` |
| 关联进程形态 | 共 `3` 个进程：`1` 个裸 `opencode` + `2` 个 `opencode serve --service` 子进程 |
| 套接字汇总 | 全部 `3` 个进程均 `tcp_listen = 0, tcp_estab = 0, unix = 0` |
| 观察器与 `service.json` | 观察器登记 `0` 个；配置与状态目录均**未生成** `service.json` |
| `opencode service status` | 退出码 `0`，输出 `stopped` |
| 隔离日志关键行为 | 记录 `background service starting reason=missing`，随后间隔 `5 s` 启动了第 2 次 `serve --service` |
| 直接运行无端口 `opencode serve --service`（`4 s`） | `stdout` 为空、`stderr` 为空、未报错退出（持续挂起） |
| 全部文本（日志/stdout/stderr/画面）是否提及宿主端口 | **`false`**（零命中） |

- **根因结论**：**并非宿主机端口冲突所致**，而是纯隔离空根在缺省未配置 `service.json` 端口时，`opencode serve --service` 本身未进入监听绑定（也无报错输出），触发裸 `opencode` 持续等待后台服务就绪。

## 6. 对后续裁决的事实意义

- **消除物理层稳定性顾虑**：无代理直连下，无论是日常裸 `opencode` 首页（含 1 分钟空闲衰减期）还是 `session` 页，`libproc` 反向元组 + P0-1 完整性优先判据均达到 **360/360 帧（100.00%）唯一命中、零归零、零歧义、零未解析**，且观察器登记 PID 精确等于持连 TUI 进程 PID。
- **不改变 M0a SSE 归属 `No-Go` 事实**：本增补只澄清了 M0a 报告中的两处观测局限（`18 s` 轮询误采 `0` 与代理 `T = 5 s` 假性归零）及 B3 空隔离根启动原因；M0a 关于「`opencode v2.6.6` 不存在合规且独立的只读 SSE 事件连接归属证据、切断 SSE 初期残留 HTTP keep-alive 仍会误导纯 TCP 判据」的核心结论不变，选项 A / B 仍待用户最终拍板。
