# OpenCode Windows 原生消息交互前置探测报告

- run-id：`20261030T0126-win-oc220`
- 探测时间：第一轮 2026-10-30 09:26–09:41；第二轮 10:45–11:20；第三轮（OpenCode Go 真实回合）11:32–11:45；第四轮（扩展项）12:49–13:26；**第五轮（缺口补证 + 真实回合 n=3）13:41–14:10**（UTC+8）
- 探测对象：Windows 本机 `@opencode/cli`（初始 2.2.0，W3 重启窗口被自动更新为 2.2.2；第二/三/四轮固定 2.2.2 并 `OPENCODE_DISABLE_AUTOUPDATE=1`）
- 性质：**只探测、只取证、只记录差异**。未修改产品代码、MASTER-PLAN、AGENTS.md、Mac 计划或 GitHub issue；未实施 Windows 产品代码；未宣称 G1 或双平台产品验收通过。
- 结论口径：严格区分「OS/官方机制可行」与「当前产品已实现」；未测项一律标未测，不以推断补齐。真实回合类结论本轮只取 **n=1**，已在 §8.3/§9-C 标注为“形态已证、稳定性未证”。 **【已被第五轮取代：打断/`resume`/queue 跨打断已补到 n=3，另有 n=3 的迟到打断；统一索引见 `windows-closeout-20261031.md` §2.4 Q6–Q9。】**
- 修订：2026-10-30 收到四份 Mac 补充文档后，修订 §0.2、§2.2、§2.3、§5.1、新增 §5.5、§7、§8、§9；第三轮新增 §5.7；**第四轮新增 §5.8（扩展项全量实测）、§8.5，并把差异表从 25 行扩到 42 行、更正 §7 行 20/24 与第一轮的两处附件结论**。第四轮除“在自己临时会话上写入并逐一删除”外，未执行任何服务控制。

---

## 如何阅读本交付（审阅入口）

**本文件是本轮唯一的探测报告**；五轮补测（第一轮 P0/P1、第二轮定向补证、第三轮 OpenCode Go 真实回合、第四轮扩展项、第五轮剩余缺口）的结论全部已并入本文对应小节，**没有第二份报告需要同步阅读**。

| 资产 | 作用 | 是否必读 |
| --- | --- | --- |
| `windows-report.md`（本文） | 结论与差异的唯一叙述入口 | **必读** |
| `results.json` | 同一结论的结构化事实（状态码/字段/样本数/清理记录），供程序比对 | 建议 |
| §7 差异表（42 行） | Mac 事实 ↔ Windows 实测 ↔ 对执行中 Mac 计划的影响 | **审阅重点** |
| §9 A/B/C | 可沿用 / 必须改共同设计 / 仍未验证的三分类 | **审阅重点** |
| `logs/*.json` | 每条结论的原始请求与响应（已脱敏） | 需查证时 |
| `probes/*` | 可复现脚本；`cleanup/` 为清理与脱敏记录 | 复现时 |
| `openapi.json` / `openapi_2.2.2.json` / `contract_subset.json` | 契约原文与首批子集 | 需查证时 |

- 仓库根目录另有一份 `windows-followup-report.md`，那是 **DSH Desktop 远控接入**任务（`codex/dsh-desktop-remote`）的报告，与本 OpenCode 探测**无关**，不属于本交付，请勿合并阅读。
- 本文所有结论仅覆盖 **Windows + OpenCode 2.2.0/2.2.2 + 默认后台 service**；不构成 Windows 全链验收，不构成 G1 或双平台产品验收通过。真实回合类结论已逐条标注样本数（n=1 或 n=3）。
- **2026-10-31 收口补充**：本报告的整理、修正索引、三态清单与归因判定已收进 **[windows-closeout-20261031.md](windows-closeout-20261031.md)**；交回审阅用的**最小脱敏证据包**在 **[bundle/](bundle/00-MANIFEST.json)**（分页请求/响应/终止、附件 URI 与回包形状体积、重启身份/凭据/pending 保留、form-permission 的 sessionID/location/终态、复现脚本）。文中旧句若与后续补证冲突，均已在原处加 **【已被第 N 轮取代】** 标注，原始记录不删。

---

## 0. 交付与上下文（含补充文档核对）

### 0.1 仓库基线

| 项 | 实测 |
| --- | --- |
| 工作区 | `E:\LLMproject\Github\tuvis-worktree3` |
| 分支 / HEAD | `main` / `db29c77ef838cffd8ef9666b7bd28efc5412e5e6` |
| remote | **未配置**（`git remote -v` 为空） |
| `git status` | 仅未跟踪的探测产物与上一轮 DSH 报告；无已跟踪文件改动 |

### 0.2 需求列出的上下文文件

| 文件 | 状态 |
| --- | --- |
| `AGENTS.md` | 存在，已读 |
| `docs/MASTER-PLAN.md` | 存在，已读 |
| `docs/engineering/specs/2026-10-29-CLI整组答题与双端一致性顶层设计.md` | 用户 2026-10-30 补充于 `C:\Users\%USER%\Downloads\补充文档`，已读 |
| `docs/engineering/specs/2026-10-29-OpenCode原生消息交互专项设计.md` | 同上，已读 |
| `docs/engineering/plans/2026-10-29-OpenCode-macOS原生交互首批实施计划.md` | 同上，已读 |
| `docs/engineering/evidence/opencode-native/2026-10-29-OpenCode-macOS原生交互探测.md` | 同上，已读 |
| Mac `results.json` / `schema` 机器片段 | **仍未收到**；只有报告文字和任务 0 回填结论，不能做完整字段级 diff |
| `.agents/skills/win-console-inject-probe/SKILL.md` | 存在，已读 |

- 未尝试 fetch（本工作区无 remote，且本轮不访问 GitHub）；issue #188 未拉取。
- **补充后的边界**：四份文档补齐了 Mac 2.0.22 的设计、计划、报告与任务 0 结论，本报告已据此修订；但 Mac 的机器可读 `results.json`/schema 片段仍未提供，且 Mac 基线是 2.0.22、Windows 实测是 2.2.0→2.2.2，因此“逐字段等价”仍不能下结论，相关项保留 C。修订点集中在 §2.2、§2.3、§5.1、新增 §5.5、§7、§8、§9。

---

## 1. W0：环境与隔离

### 1.1 环境事实

| 项 | 实测值 |
| --- | --- |
| Windows build | `10.0.26200.9711`（Build 26200） |
| 架构 | `AMD64` |
| PowerShell | `5.1.26100.9711` Desktop |
| 终端宿主 | 测试 TUI 用 `conhost + cmd.exe /k opencode` 启动；代理 shell 为 Git Bash（`TERM=xterm-256color`，`WT_SESSION` 为空） |
| Node / pnpm | `v26.8.1` / `11.13.0` |
| 安装来源 | npm global `@opencode/cli@2.2.0`（同机还装有旧包 `opencode-ai@1.18.34`） |
| shim | `%USERPROFILE%\AppData\Roaming\npm\opencode.cmd` |
| 真实可执行文件 | `%USERPROFILE%\AppData\Roaming\npm\node_modules\@opencode\cli\bin\opencode.exe` |
| 初始 version | `opencode v2.2.0`（09:26 记录，exe 253,303,688 bytes，mtime 2026-10-29 11:11:42） |
| 更新后 version | `opencode v2.2.2`（exe 254,943,112 bytes，mtime 2026-10-30 09:36:24；**非本轮主动升级**，见 §5.2） |

### 1.2 默认目录（`opencode debug paths`）

| 类别 | 默认路径 |
| --- | --- |
| home | `%USERPROFILE%` |
| data | `%USERPROFILE%\.local\share\opencode` |
| cache | `%USERPROFILE%\.cache\opencode` |
| config | `%USERPROFILE%\.config\opencode` |
| state | `%USERPROFILE%\.local\state\opencode` |
| tmp | `%TEMP%\opencode` |
| bin / log / repos / db | cache\bin、data\log、data\repos、data\opencode.db |

### 1.3 隔离参数实测

| 参数 | 结论 | 证据 |
| --- | --- | --- |
| `OPENCODE_TEST_HOME` | **只改 home**，data/config/state/cache/tmp/db 仍指向真实用户目录；**不足以隔离** | `logs/` 下 `debug paths` 输出；见 `results.json.isolation` |
| `XDG_CONFIG_HOME` / `XDG_DATA_HOME` / `XDG_STATE_HOME` / `XDG_CACHE_HOME` | 四个都生效，data/cache/config/state/bin/log/repos/db 全部落到测试根 | `logs/launch_tui.json`、`logs/service_shape.txt` |
| `TEMP` / `TMP` | 生效，tmp 落到 `E:\LLMproject\oc-probe-20261030T0126\tmp\opencode` | `opencode debug paths` |
| 残余泄漏 | `HOME` 仍是真实用户目录；测试 server 启动时 watcher 读取了 `%USERPROFILE%\.claude\skills`、`%USERPROFILE%\.agents\skills`（只读）；**可执行文件与自动更新器共享，XDG 不能隔离** | `xdg-data/opencode/log/opencode.log`（本轮证据副本已脱敏） |

隔离结论：**只有「XDG 四变量 + TEMP/TMP」组合能证明目录隔离**；`OPENCODE_TEST_HOME` 不能单独作为隔离依据；二进制/更新器仍是全局共享面。

---

## 2. W1：服务发现、认证与文件权限

### 2.1 Windows 默认启动方式（实测）

普通启动 TUI（`cmd.exe /k opencode`，工作目录 `E:\...\测试 项目\proj-a`）后：

```
cmd.exe 13544
└─ opencode.exe 9836              (CLI/TUI 主进程，无参数)
   └─ opencode.exe 23396          (serve --service，监听 127.0.0.1:28931)
```

- Windows 默认**确实使用后台 managed service**：CLI/TUI 自动拉起 `opencode serve --service` 子进程。
- TUI 是 service 的父进程与监督者；`service stop` 后 TUI 会自动重启 service（见 §5.1）。
- service 不是跨 TUI 的独立常驻守护进程；TUI 退出/重启会带来 service 代际变化。

### 2.2 `service.json` 的实际位置与字段

| 文件 | 字段 | 说明 |
| --- | --- | --- |
| `xdg-config\opencode\service.json` | `port`、`password` | **配置层**；密码持久化，重启不轮换（见 §5.1） |
| `xdg-state\opencode\service.json` | `id`（UUID）、`version`、`url`、`pid`、`password` | **运行登记层**；PID 与 `serve --service` 进程一致 |

- 状态目录字段可靠：`id`、`version`、`url`、`pid`、`password` 均与运行态对得上。
- Mac 报告同样区分 **state 运行登记**（`$XDG_STATE_HOME/opencode/service.json`）与 **config**（`service set port` 写入 `$XDG_CONFIG_HOME/opencode/service.json`）；Windows 两份都存在，因此“Mac 只有一份”不是事实。差异在：Mac state 文件报告为 0600；Windows state/config 未设保护 DACL（§2.6）。Mac config 是否也持久化 password，报告文字未说明；Windows config 明确含 `password`。
- 未打印原始 `service.json`；证据只保留字段形状与哈希（`logs/service_shape.txt`）。

### 2.3 端点、进程、服务身份对账

| 对账项 | 实测 |
| --- | --- |
| 登记 PID | state `service.json.pid` = 23396 |
| 进程 | `opencode.exe 23396`，命令行 `serve --service`，父进程 9836 |
| 监听 | `127.0.0.1:28931`，OwningProcess=23396 |
| `/api/info` | 200，`version=2.2.0`，`pid=23396`，`urls=["http://127.0.0.1:28931"]`，`hostname=%HOSTNAME%` |
| `/api/info.pid` | **404**；但这**不是 Mac 契约差异**：Mac 探测报告 §2.1 同样使用 `GET /api/info` 的 `pid` 字段，未使用 `/api/info.pid`。需求正文里的“/api/info.pid”是简写/路径误读。Windows 与 Mac 在这一点一致。 |
| 服务身份 | state `id` 前缀 9ec36abf（完整 UUID 未外传） |
| 启动时间 | `/api/info` **没有**启动时间字段；只能从进程 `CreationDate` 与 state 文件 mtime 侧证 |

### 2.4 认证矩阵（实测）

| 请求 | 状态 | 响应特征 |
| --- | --- | --- |
| 无 Authorization | 401 | `WWW-Authenticate: Basic realm="Secure Area"`，body `{"_tag":"UnauthorizedError","message":"Authentication required"}` |
| 错误密码 | 401 | 同上 |
| 用户名不是 `opencode`、密码正确 | 401 | 同上 |
| `Authorization: Bearer <password>` | 401 | 同上（不接受 Bearer） |
| Basic `opencode:<password>` | 200 | `/api/info` 正常返回 |

结论：Windows 同样是 **HTTP Basic + 固定用户名 `opencode`**；凭据只在本机进程内读取，未打印、未写入命令行、未提交原始 service.json。

### 2.5 端口与冲突

- 默认端口 **固定 28894**，不是动态端口。
- 未改端口时，隔离实例启动报错（原文）：
  `Managed service port 28894 on 127.0.0.1 is already in use by another process. Configure another port with 'opencode service set port <port>' and start the service again.`
- 通过 `opencode service set port 28931` 在**隔离 config** 下改端口；写入文件为 `xdg-config\opencode\service.json`，`debug paths` 证明 config 在测试根内。
- 端口冲突会明确失败，不会静默换端口；服务不会因为冲突自动使用随机端口。

### 2.6 服务登记文件 ACL（只读元数据）

| 路径 | Owner | DACL 保护 | 其他主体可读 | 关键 ACE |
| --- | --- | --- | --- | --- |
| 测试 `xdg-state\opencode\service.json` | 当前用户 | 否 | **是** | 继承 `Authenticated Users: Modify`、`Users: ReadAndExecute` |
| 测试 `xdg-config\opencode\service.json` | 当前用户 | 否 | **是** | 同上 |
| 默认 `%USERPROFILE%\.local\state\opencode\service.json` | 当前用户 | 否 | **是**（两个非当前用户/非当前用户组的本地域 SID 有 ReadAndExecute） | SYSTEM/<USER>istrators FullControl；当前用户 FullControl |
| 默认 `%USERPROFILE%\.local\share\opencode` | 当前用户 | 否 | **是** | 同两个 SID ReadAndExecute |
| 默认 `%USERPROFILE%\.config\opencode` | 当前用户 | 否 | 否 | 当前用户/SYSTEM/<USER>istrators |
| `%USERPROFILE%` | SYSTEM | 是 | 是（Everyone 仅本层 ReadAndExecute，不继承） | — |

- **OpenCode 没有给 `service.json` 设置保护 DACL**；权限完全继承自所在目录。
- 测试根在 E:，继承了 `Authenticated Users: Modify`，因此测试实例的 service 密码可被其他已认证本地用户读取/修改；这是“选错数据目录”的风险。
- 默认用户目录下也已存在两个“其他本地/域 SID”可读；**本地其他主体能否读取凭据 = 是（至少只读）**。未打印 SID/账户名，需主 Agent 决定是否进一步确认账户类型。
- 这项是**环境 ACL 事实**，不是“OpenCode 主动向其他用户授权”；但产品若要在 Windows 上保证凭据保密，需要显式收紧 DACL（本轮未改）。

---

## 3. W2：原会话绑定与路径语义

### 3.1 会话与 location 的默认行为

- `GET /api/location`（无参数）返回 `C:\Users\<user>`（**HOME**），**不是** TUI 启动目录 `E:\...\测试 项目\proj-a`。
- `GET /api/session`（无参数）返回空；传 `directory` 后才返回项目会话。
- `GET /api/form`、`GET /api/permission/request`（无参数）同样返回 HOME 且 `data:[]`，即使 proj-a / proj-b 中存在 pending。
- 结论：**Windows 同样存在“缺省 location=HOME，导致项目 pending 查询为空”的问题**，且比 Mac 更广（session/form/permission/fs 都受影响）。

### 3.2 `location` 参数编码

- `/api/location`、`/api/form`、`/api/permission/request`、`/api/fs/*` 的 `location` 是 OpenAPI `style: deepObject, explode: true`，正确写法：
  `location%5Bdirectory%5D=<urlencoded path>`。
- 直接写 `location=<path>` 全部 400。消费端必须按 deepObject 编码，不能当普通字符串参数。

### 3.3 路径变体（同一物理目录）

以 `E:\LLMproject\oc-probe-20261030T0126\测试 项目\proj-a` 为基准：

| 变体 | `/api/session?directory=` 命中数 | `/api/location` 结果 | 结论 |
| --- | --- | --- | --- |
| 精确反斜杠 | 1 | projectID `892fab…` | 基线 |
| 正斜杠 `E:/...` | 1 | 同 projectID | 会被规范化为反斜杠 |
| 盘符小写 `e:\...` | **0** | **不同 projectID `ee3e7d…`** | **大小写不归一，同一目录产生两个项目身份** |
| 尾部多一个 `\` | **0** | 规范化后同 projectID | session.list 不做尾分隔符归一 |
| `file:///E:/...` | **500** | 被当字面路径 `file:\E:\...`，project canonical 变成 `C:\Users\<user>\file:\E:\...` | **不支持 file URI** |
| 无参数 | 0 | HOME | 缺省 HOME |

- 另有 `fs.read`：相对路径、绝对反斜杠、绝对正斜杠、盘符小写均 200；`file:///` 404；无 location 的相对路径 404（默认 HOME）。
- **消费端必须发送服务返回的 canonical 绝对路径**；不能把 Windows 路径当大小写不敏感，也不能自行拼 `file:///`。

### 3.4 双会话同目录绑定（核心）

在 `proj-a` 同目录创建 A2、B2 两个会话：

- `GET /api/session/{A2}/form` 只返回 A2 的 form；B2 的只返回 B2 的。
- `POST /api/session/{B2}/view {idle:0}` → 204（模拟另一客户端查看 B2），A2 的 pending form 不受影响。
- `GET /api/session/active` 全程返回 `{"data":{}}`；**没有桌面前台指针**。
- `GET /api/session?directory=<proj-a>` 三次取样均返回 5 条（稳定）。
- 结论：Windows 上**会话级 API 严格按 sessionID 作用域**；在同目录双会话、另一会话被 view 的情况下，操作仍命中显式选择的 sessionID。未使用 viewed/active/相同 cwd/最新会话猜目标。没有发现需要“屏读选目标”的证据；但也没有桌面前台指针可登记。

### 3.5 两 location 的 pending 作用域

| 查询 | proj-a pending | proj-b pending | 结果 |
| --- | --- | --- | --- |
| `GET /api/session/{A}/form` | 1 | 0 | 会话级正确 |
| `GET /api/session/{B}/form` | 0 | 1 | 会话级正确 |
| `GET /api/form?location[directory]=proj-a` | 1 | 0 | location 级正确 |
| `GET /api/form?location[directory]=proj-b` | 0 | 1 | location 级正确 |
| `GET /api/form`（无参数） | 0（HOME） | 0（HOME） | **错误地返回空** |
| permission 同理 | pending 时 session/location 可见，全局为空 | 同 | **错误地返回空** |

---

## 4. W3：重启、凭据轮换与旧连接

> **重要：本节只有 1 个重启样本，且被自动更新污染。** 原因见 §5.2：重启窗口触发了共享二进制自动更新，并伴随用户原有服务代际更替；为避免再次影响用户服务，**没有按“三次取样”继续重启**。主 Agent review 前不应再重复 service 控制。

### 4.1 before / after（隔离实例）

| 项 | before | after | 变化 |
| --- | --- | --- | --- |
| version | 2.2.0 | **2.2.2** | 是（自动更新） |
| service id 前缀 | `9ec36abf` | `6eeb0d84` | 是 |
| PID | 23396 | 46852 | 是 |
| port | 28931 | 28931 | 否 |
| state password hash | `8b38d83fc4289d61` | `8b38d83fc4289d61` | **否** |
| config password hash | 同上 | 同上 | **否** |
| 旧密码请求 | — | **200** | 旧凭据仍有效 |
| 错误密码 | — | 401 | 正常拒绝 |
| TUI 9836 | 存活 | 存活 | 否 |
| service 重启方式 | — | TUI 自动拉起新 service | — |

**结论：Windows 2.2.x 重启不轮换密码**；`config/service.json` 中持久化的 password 被新 service 复用。Mac 2.0.22 的“重启后密码轮换”不能直接写成 Windows 事实，至少在 2.2.x 是相反的。由于版本从 2.2.0 变为 2.2.2，这个“相反”可能包含版本差异，不能断言是平台差异；需要固定版本复验。

### 4.2 数据持久性

| 数据 | 重启后 | 证据 |
| --- | --- | --- |
| 会话列表 | 6 → 6，保留 | `logs/w3_restart.json` |
| 会话消息（含 tool 调用与文件内容） | 保留，可重新读取 | `logs/post_restart_persistence.txt` |
| pending form | **404 / 列表空** | 同上 |
| answered form | **404 / 列表空** | 同上 |
| cancelled form | **404 / 列表空** | 同上 |
| pending permission | **404 / 列表空** | `logs/w3_restart.json` |

**结论：Windows 的 form 与 permission 都是运行时状态，跨 service 代际不持久；连已答/已取消的 form 也不保留。** 这对“重启后恢复待答请求/确认卡”的共同设计是硬约束。

### 4.3 旧连接是否可能混入新代际

- 本轮**没有在重启窗口保持一条长连接 SSE**，因此“旧连接结果混入新服务代际”标 **C（未验证）**。
- 已验证的是：TUI 存活并自动拉起新 service；新 service 的 `/api/info`/认证/会话读取均正常。
- 旧密码仍 200，说明不能把“401”简单解释为凭据轮换；Windows 这里根本没有轮换。

---

## 5. W4：与 Mac 实际消费契约对照

### 5.1 OpenAPI 基础

| 项 | 2.2.0（初始） | 2.2.2（自动更新后） |
| --- | --- | --- |
| OpenAPI | 3.1.0 | 3.1.0 |
| title / apiVersion | `opencode HttpApi` / `0.0.1` | 同 |
| paths / operations | 130 / 156 | 134 / 162 |
| SHA256 | `b1f2a83ae35e8d00dd9dd366bda0b3785459e465432f8c887570ac3acb87aaf9` | `36123de659d9cc9419f36dce2ba23ac8224aeeb0cf8941861a774177fb90612f` |

- 2.2.2 新增 18 条（persistent-pty、schedule 等），operationId 重命名 12 条；首批 11 个目标操作中**只有 `/api/event` 变化**（事件类型枚举扩展），其余 10 个操作 JSON 完全一致。
- **完整 schema 哈希不同只说明内容不同**；对首批消费字段，`/api/info`、`/api/location`、`/api/session`、`prompt`、`inbox`、`form`、`permission`、`/api/form`、`/api/permission/request`、`/api/fs/read/*` 在 2.2.0→2.2.2 未变。`/api/event` 的枚举扩展要求消费端不要硬编码事件类型全集。
- **无法与 macOS 2.0.22 做同版本逐字段比较**：四份 Mac 文档已补充（报告文字给出 116 路径、schema 前缀 `540fdf56…`、任务 0 结论），但 Mac 的机器 `results.json`/schema 片段仍未提供。目标路径/字段在报告层面能对上；完整字段级 diff 仍不能下结论，保持 C。

### 5.2 首批接口路径与消费字段（Windows 2.2.2）

| 能力 | 路径 | 关键请求字段 | 关键响应/语义 |
| --- | --- | --- | --- |
| 服务信息 | `GET /api/info` | — | `version,pid,hostname,urls,paths.tmp,capabilities.persistentPty`；无启动时间 |
| location 解析 | `GET /api/location?location[directory]=` | deepObject | `directory, project{id,directory,canonical}`；无参数=HOME |
| 会话列表 | `GET /api/session?directory=&limit=&order=&cursor=` | directory 精确匹配 | `{data:[Session.Info],cursor}`；盘符大小写/尾斜杠不归一 |
| 会话详情 | `GET /api/session/{id}` | — | `Session.Info{id,projectID,cost,tokens,time,location,permissions,...}` |
| 消息分页 | `GET /api/session/{id}/message?limit=&order=&cursor=&type=` | — | `{data:[Session.Message.Info],cursor:{previous,next}}` |
| 发消息 | `POST /api/session/{id}/prompt` | `text` 必填；`files/agents/skills/metadata/delivery{steer|queue}/resume` | 200 `{data:Session.Inbox.User}`；409 ConflictError |
| inbox 查看 | `GET /api/session/{id}/inbox` | — | `{data:[Session.Inbox.Info]}` |
| inbox 撤回 | `DELETE /api/session/{id}/inbox/{inboxID}` | — | 204；未消费项不进入消息记录；重复 DELETE 仍 204 |
| inbox 改投递 | `PATCH /api/session/{id}/inbox/{inboxID}` | `delivery` 必填 | 204；409 ConflictError |
| 权限求值/创建 | `POST /api/session/{id}/permission` | `action,resources` 必填；`id,save,metadata,source{type:tool,messageID,id},agent` | 200 `{data:{id,effect:allow|deny|ask}}`；只有 effect=ask 才出现 pending |
| 权限列表/详情 | `GET /api/session/{id}/permission[/{requestID}]` | — | `data:[Permission.Request]` / `data:Permission.Request` |
| 权限答复 | `POST /api/session/{id}/permission/{requestID}/reply` | `decision` 必填：`once|always|reject` | 204；待答列表清空；已解决后 GET 404 |
| 全局权限 | `GET /api/permission/request?location[directory]=` | deepObject | `{location,data}`；无参数=HOME |
| form 创建 | `POST /api/session/{id}/form` | `Form.CreatePayload{title,fields}` | 200 `{data:Form.Info}`；409 ConflictError |
| form 列表/详情 | `GET /api/session/{id}/form[/{formID}]` | — | `data:[Form.Info]` / `data:Form.Detail{state}` |
| form 答复 | `POST /api/session/{id}/form/{formID}/reply` | `{answer:{...}}` | 204；state=answered；重复 409 FormAlreadySettledError |
| form 取消 | `DELETE /api/session/{id}/form/{formID}?message=` | — | 204；state=cancelled；重复 409 FormAlreadySettledError |
| 全局 form | `GET /api/form?location[directory]=` | deepObject | `{location,data}`；无参数=HOME |
| 事件流 | `GET /api/event` | `types` 可选 | `text/event-stream`；`: heartbeat`；事件 JSON 为 `{id,created,type,location?,data,durable?}` |
| 文件读取 | `GET /api/fs/read/*?location[directory]=` | deepObject | 200 octet-stream；ETag/Last-Modified/Range；file URI 不支持 |

### 5.3 Form / Permission 的关键语义

- `Form.State` 三态：`pending`、`answered{answer}`、`cancelled{message?}`。
- `Form.Fields` 至少 1 项，字段类型 `string|number|integer|boolean|multiselect|external`；本轮用 `string + options` 验证。
- `Permission.Reply`：`once|always|reject`；本轮只验证 once/reject，**没有验证 always**（避免写权限规则）。
- `permission.create` 是“先求值，需要时才挂起”；空规则集下 read/edit/write/bash/external_directory 全部 `allow`，不会产生 pending。要产生 `ask`，需要会话级 `permissions:[{action,resource,effect:"ask"}]`。
- 在测试会话上设 `edit:*:ask` 后：create 返回 `ask`；session/location 列表可见；once 204 → 列表空、GET 404；reject 204 → 列表空；再次 reply 404。
- `FormAlreadySettledError` 只能说明“本端看到该 form 已终态”，不能归因另一端；本轮重复 reply 得到 409，但未做“另一端先答、本端丢响应”的对照，因此**不推断事务原子性**。
- `Permission.Request` 的 `source` 只在 `type:"tool"` 时要求 `messageID/id`；本轮 synthetic tool 请求使用了自建 `messageID/id`，不是模型真实工具调用。

### 5.4 事件流实测

- `GET /api/event` 200 `text/event-stream`，有 `: heartbeat`。
- 120 秒窗口捕获 53 个事件，覆盖 proj-a（非 HOME）与 proj-b：
  `server.connected, session.created, session.inbox.enqueued/delivered/cancelled, session.execution.started/succeeded/failed, session.step.started/ended/failed, session.tool.input.started/ended, session.tool.called/progress/success, session.reasoning.*, session.usage.updated, form.created/replied/cancelled, shell.created, session.shell.started/ended, shell.exited, project.updated`。
- 事件含 `durable:{aggregateID,seq,version}`；消费端可用 `id` 去重/续传（未验证 Last-Event-ID 语义，标未测） **【已验证（第五轮）：`Last-Event-ID` 不重放，但 `durable.seq` 跨连接连续，可用于缺口检测 —— `logs/ext10_events.json`。】**。
- 事件流不是“只发 HOME”；项目 location 的事件正常出现。

### 5.5 与 Mac 2.0.22 文档对照后的修订（2026-10-30 补充）

四份补充文档补齐后，以下口径必须修正或补注；未重新跑 Windows 写操作，只做文档对照与报告修订。

1. **版本/规模**：Mac 基线 2.0.22 / macOS 27.0.1 arm64，OpenAPI **116 条路径**，schema 指纹 `540fdf56…d241`，state `service.json` 0600，默认端口 **49374**；Windows 2.2.0 为 130 路径/156 操作，2.2.2 为 134/162，默认端口 **28894**，state/config ACL 未保护。2.2.2 新增 persistent-pty/schedule；首批 11 个目标操作中仅 `/api/event` 变化。
2. **Form 必答规则（Mac 任务 0，当前契约）**：Mac 2.0.22 实测 `required:true` 缺答 → **400 `FormInvalidAnswerError`，整表保持 pending**；`hidden:true` 不豁免；`when` 不适用却提交 → 400 `Form field is not active`；未指定/`required:false` 缺答 → **204，`state.answer` 只含实际提交的键**；required 空串 → 400；未知 key/类型不符 → 400；任一 400 后无部分生效。**Windows 2.2.2 未测这组规则** **【已测并扩展：第四轮 62 例覆盖 6 种字段类型与全部约束，逐项匹配 —— `logs/ext1_forms.json`、`logs/ext1b_forms.json`。】**。本报告 §6.4 的 form 用的是“无 required 的 string 字段并作答”，不能拿来推断 Windows 的必答/可跳过/隐藏/条件行为；这是 P0 补测项。
3. **部分作答/原子性口径**：Mac 原始报告的“只发 q0 → 204”只适用于**没有 `required:true`** 的字段；任务 0 已修正为“required 缺答 400、可选缺答 204”。因此不能写“Windows/原生接受部分作答”，也不能由 204/409 推断事务非原子。本轮 Windows 的 409 只证明“本端看到已定案”，不涉及原子性。
4. **`POST /api/session` 的 location**：Mac 2.0.22 报告 §4.3/§8 明确说“schema 没有 location 参数，指定目录新建会话未找到原生入口”；**Windows 2.2.0/2.2.2 的 `session.create` 请求体包含 `location:{directory}`**，本轮用它在 proj-a/proj-b 创建了 A/B/A2/B2，`session.get` 返回的 `location.directory` 与目标一致。这是 Windows 的正向能力差异：不要把 Mac 的“无 location”限制套到 Windows，也不要反推 Mac 支持。
5. **附件 URI**：Mac 任务 0 证明 prompt 的 `files[].uri` **必须是 `file://` 绝对 URI**；裸本机路径 → 400 `Invalid attachment URI`；服务端读入并内联 `data/mime/source.uri`。Windows 的 `/api/fs/read/*` 对 `file://` 返回 404、`/api/location` 把 `file://` 当字面路径 —— 这是**文件读取/location 端点**，不是 prompt 附件通道。**Windows 的 prompt `files[].uri` 未测** **【已测：URI 形态、`data:` 通道、每文件 20,971,520 B 上限、目录与 ACL 场景 —— `logs/ext4_attach_events.json`、`logs/ext14_attach_limits.json`、`logs/ext19_multi_attach.json`。】**；不能把“fs.read 不支持 file URI”扩大成“附件不支持 file://”（后者反而可能是 Mac 的要求）。
6. **消息强关联**：Mac 任务 0 证明 prompt 响应的 `data.id` 与消息列表 id 逐字相等；调用方自带 `msg_...` id 时响应/inbox/消息三处同值；`metadata` 只在 inbox payload，投递后的消息记录没有；同正文两次发送 id 不同。**Windows 未测调用方自带 id 与三处同值** **【已测：三处同值成立，且同 id 重放幂等（不覆盖、不报错）—— `logs/p0_full.json`、`logs/ext4_attach_events.json`。】**；本轮只看到响应 id 与消息记录存在。Mac 计划用 `client_message_id` 做 Confirmed 的唯一确定性依据；Windows 需补测后再沿用。
7. **SSE 重连/补读**：Mac 任务 0 证明断流期间完成的回合重连后**不重放**，只收到 `server.connected`；`limit/order/cursor` 可补齐，`cursor` 与 `order` 同传 400 `InvalidCursorError`。Windows 只做了 120 秒在线捕获（53 事件），**未测重连/不重放/断流补齐** **【已测：不重放 + 标量 cursor 可补齐（20/20、260/260）+ 并发写入不丢 —— `logs/ext10_events.json`、`logs/ext8c_scalar_cursor.json`、`logs/ext8d_big_history.json`。】**。
8. **两个 TUI 同目录**：Mac 任务 0 用两个 TUI 得到两个独立 `ses_`，共享同一 service 代际（id/pid 不变），卡片 id 与 `session_v2.id` 逐字相等；桌面切走后写指定 session 不串。Windows 只测了**同目录两个 API 会话 + view(B2)**，没有启动两个 TUI 进程共享一个 service；这一格仍是 P0。
9. **密码轮换**：Mac 2.0.22 报告 §5 明确“新 PID、同端口、新 service id、新密码；旧密码 401、新密码 200”。Windows 2.2.2 实测“新 PID/id、同端口、**同密码**；旧密码 200”。这是目前最强的平台/版本差异；但 Windows 版本同时从 2.2.0 变 2.2.2，仍需固定 2.2.2 再取样，不能仅凭一样本断言“所有 Windows 版本都不轮换”。
10. **service.json ACL**：Mac state 文件报告 0600；Windows 未设保护 DACL，默认用户目录已有其他本地/域 SID 可读，测试 E: 根还继承 `Authenticated Users:Modify`。Mac 的 0600 假设不能直接移植到 Windows。
11. **端口策略**：Mac 默认 49374、Windows 28894，都是固定端口。Mac 专项设计明确“固定端口碰撞是隔离环境问题，不推导产品应另开服务或改用户端口；产品连接用户已有服务，不自动 service set/start/restart”。本报告 §9-B 的“多实例必须显式配置隔离端口”只适用于**探针/隔离**，不应被读成产品应接管用户端口。
12. **M1 前台指针**：两端一致——没有原生“桌面当前打开会话”标识；`active` 只覆盖运行中，`viewed` 无客户端身份。Windows `session.active` 为空、session-ID 作用域成立；可以不新增屏读选目标，但不能宣称能从接口推导桌面前台。
13. **M5/M9 与真实工具审批**：Mac 已闭环 interrupt、agent 切换、permission 真实工具 once/reject；Windows 本轮未测 interrupt/agent 切换 **【已测：interrupt 与 agent 切换均已在第四/五轮完成（n=3）—— `logs/ext15_real_samples.json`、`logs/ext7_real_turn.json`。】**，permission once/reject 是用 `edit:*:ask` 构造的 native 请求，**不是真实工具触发**。这几项在 Windows 上仍为 C。
14. **schema 对照**：Mac 116 路径 vs Windows 130/134，目标路径/字段在报告层面能对上，但 Mac 的机器可读 `results.json`/schema 片段仍未提供，不能做完整字段级 diff；保持 C。

### 5.6 第二轮 P0 补充实测（2026-10-30，Windows 2.2.2，独立端口 28932）

环境：`E:\LLMproject\oc-probe-20261030T1045\测试 项目\proj-a`（中文+空格），`OPENCODE_DISABLE_AUTOUPDATE=1`；日志 `update check skipped reason=disabled version=2.2.2`，二进制未变。第一 TUI 41392 → service 18500→13320→49012→20236（3 次重启）；第二 TUI 7364 后加入。证据：`logs/p0_full.json`、`logs/p0_follow.json`、`logs/pagination_fixed.json`、`logs/restart_samples.json`、`logs/real_tool_attempt.json`。

#### 5.6.1 Form required/when/hidden/混合（与 Mac 任务 0 对照）

| 用例 | 请求 | 结果 | 终态 |
| --- | --- | --- | --- |
| required 缺答 | `{}` | **400** `FormInvalidAnswerError: Missing required form field: q0` | `pending`；补 `{q0:"x"}` → 204 |
| optional 缺答 | `{}` | **204** | `answered`，`answer:{}` |
| required + optional | `{q0:"x"}` | **204** | `answer:{q0:"x"}`（可选省略） |
| hidden+required 缺答 | `{}` | **400** `Missing required form field: q2` | hidden **不豁免**；补 `{q2:"x"}` → 204 |
| when 不适用、省略 | `{q0:"no"}`（q1 仅 q0=yes 时必答） | **204** | `answer:{q0:"no"}` |
| when 适用、缺答 | `{q0:"yes"}` | **400** `Missing required form field: q1` | `pending`；补 `{q0:"yes",q1:"x"}` → 204 |
| when 不适用、却提交 | `{q0:"no",q1:"x"}` | **400** `Form field is not active: q1` | `pending`；cancel 204 |
| required 空串 | `{q0:""}` | **400** `Missing required form field: q0` | 空串不是合法跳过；补 `{q0:"x"}` → 204 |
| 未知 key | `{q0:"x",qx:"y"}` | **400** `Unknown form field: qx` | `pending`；补合法 → 204 |
| 类型不符 | `{q0:123}` | **400** `Expected string for form field: q0` | `pending`；补合法 → 204 |
| 混合合法+非法 | `{q0:"x",q1:123}` | **400** `Expected string for form field: q1` | `pending`，**无部分生效**；补 `{q0:"x",q1:"y"}` → 204 |

结论：Windows 2.2.2 **逐项匹配 Mac 任务 0 的 form 规则**。原先“Windows required 未测”的 C 项可以关闭；§9-B 的“先验后用”改为“已验证，可直接复用同一 required/when/hidden/空串/类型规则”。仍只覆盖 string；number/boolean/multiselect/external、format/minLength 未测。 **【已被第四轮取代：6 种字段类型与 format/minLength/maxLength/pattern/minItems/maxItems/custom/default 全部实测 —— `logs/ext1_forms.json`；收口索引见 `windows-closeout-20261031.md` §2.5 P8/P9。】**

#### 5.6.2 消息强关联、metadata、同文两次

| 用例 | 实测 |
| --- | --- |
| steer 自带 id | `POST prompt {id:"msg_p0_..._steer"}` → 200；消息列表 id 与响应 id **逐字相等**；inbox 空（已投递） |
| queue 自带 id | 响应 id = inbox id；`DELETE` 204；取消项**不入消息列表** |
| 同正文两次 | `same_a`/`same_b` 两个不同 id 均 200，最终都在消息列表；正文相同但 id 不同 |
| metadata | Windows 消息记录**保留** `metadata:{probe:"p0",kind:"steer"}`；这与 Mac 任务 0“投递后消息记录没有 metadata”**相反**。仍应以 id 为强关联，不能依赖 metadata |
| 调用方 id 形态 | `msg_...` 被接受；未验证其他形态/冲突 |

#### 5.6.3 分页、SSE、附件

- **分页**：5 个 shell 消息，`limit=2&order=asc` 首页 2 条；仅用 `cursor` 翻页得到 5 条、去重 5；末页 cursor null；`cursor + order` → **400 `InvalidCursorError: Cursor cannot be combined with order`**。与 Mac 任务 0 一致。
- **SSE**：断流期间创建 form；重连只收到 `server.connected`，**没有重放 `form.created`**；在线对照能收到 `form.created`。与 Mac 任务 0 一致。
- **附件**：运行时实际接受 `files:[{uri:"file:///..."}]`（含空格原样/`%20` 均可）→ 200，服务端内联 `data/mime/source`；裸 Windows 路径、正斜杠路径 → **400 `Unsupported attachment URI`**。OpenAPI 的 `Prompt.FileAttachment`（`data/mime/source`）形状反而 **400 `Missing key at ["files"][0]["uri"]`**——**OpenAPI 与运行时形状不一致**，必须按运行时 `{uri}` 实现。与 Mac 任务 0 的 `files[].uri` 结论一致。
- **synthetic**：`session.synthetic` 200 返回 inbox 项，但 `GET /message` 为空（synthetic 先入 inbox，未成为消息记录）；因此分页测试改用 shell 消息。这个语义需在消费端区分 inbox/message。

#### 5.6.4 两个 TUI、重启、standalone、M5/M9、真实工具

- **两个 TUI**：第一 TUI 41392 + service 20236；第二 TUI 7364 启动后 service.json 仍为同一 `id 47708d0c / pid 20236 / port 28932`，即**共享同一 service 代际**，与 Mac 任务 0 一致。Windows 解析器 `src-tauri/src/monitor/opencode_parser.rs` 从 `session_v2.id` 取值并赋给 `Session.id`（`session_table()` 为 `session_v2`，`:281` 查询、`:410` 赋值），与 Mac 的卡片 id 映射同源；**未启动兔维斯做端到端卡片对账**。
- **重启 3 次**（仅杀本实例 service PID，TUI 自动拉起；未用 `service stop/restart`）：
  | 样本 | id | PID | 端口 | password hash | 旧密码 |
  | --- | --- | --- | --- | --- | --- |
  | 1 | 5611ab04→4e65f166 | 18500→13320 | 28932 | `fa854686…` 不变 | 200 |
  | 2 | 4e65f166→5cd1b85f | 13320→49012 | 28932 | 不变 | —（hash 相同） |
  | 3 | 5cd1b85f→47708d0c | 49012→20236 | 28932 | 不变 | —（hash 相同） |
  - 结论：**Windows 2.2.2 固定版本确认不轮换密码**；id/PID 变、端口不变、TUI 自动重启。旧密码在样本 1 明确 200；后两样本 password hash 与样本 1 相同。
- **standalone**：`opencode --standalone` 启动 TUI 32380 + 私有 `serve --stdio --port 0`（7264，随机端口 19071）；**不写 state `service.json`**；`/api/info` 无认证 **401**；外部无凭据来源。与 Mac 报告一致。
- **M9/M5**：`GET /api/agent?location[directory]=...` 200（build 等）；`POST /api/session/{id}/agent {agent:"build"}` 204，session.agent=build。`POST /interrupt` 空闲 → `{interrupted:false}`；prompt 后立即 interrupt → `{interrupted:true}`（只能说明能中断一次，未做旧回合结束/新回合开始的竞态）。
- **真实工具审批/完整回答（free 模型）**：用 `deepseek-v4.1-flash-free`（bash:ask）尝试，prompt 200 后仍 `provider.free-limit` 429（retryAfter≈77,221,000，约 21.4h）；`big-pickle` 同样 429。此项后由用户 OpenCode Go 补齐，见 §5.7。

### 5.7 OpenCode Go 真实回合（2026-10-30，用户已打开 TUI）

用户重新打开 OpenCode（TUI 15476 / service 41996 / `127.0.0.1:28894` / 2.2.2）并授权使用 OpenCode Go 套餐。所有测试在独立项目 `E:\LLMproject\oc-probe-go-20261030\proj` + 新建会话中完成；未使用用户当前会话，测试会话结束后 `DELETE` 204。模型：`deepseek-v4.1-flash` / provider `opencode-go` / variant `max`。证据：`logs/go_real_tool.json`、`logs/go_real_permission.json`。

| 用例 | 会话 | 实测 |
| --- | --- | --- |
| 完整工具回合（规则写成 `bash:ask`） | `ses_e751e7fd2fferFT39HkP0GCE7n` | prompt 200；模型调用 `shell` 工具 `cat probe-file.txt`；tool content=`GO-PROBE-MARKER-…\r\nsecond line`，exit 0；最终 assistant 文本为 marker+second line；outcome=succeeded；tokens input 12,642 / output 56；**没有 pending 权限**（action 名不匹配） |
| 真实 once | `ses_e75170d3dffeVA4xrg9UjLAHl5` | 规则 `shell:ask`；pending `{action:"shell", resources:["cat probe-file.txt"], save:["cat *"], source:{type:"tool",messageID,id}}`；reply once **204**；工具执行 exit 0，content 为 marker+second line；最终 assistant 文本 marker+second line；outcome=succeeded；tokens input 10,790 / output 59 |
| 真实 reject | `ses_e7516f552ffekWU3Ocw8yqKGx3` | 规则 `shell:ask`；pending 同上；reply reject **204**；工具状态 `error/aborted: The user declined this tool call`；assistant `finish:error` / `Step interrupted`；**未执行工具、无 marker 输出** |

关键结论：

- **真实问答、真实工具调用、真实 once/reject 全部闭环**；`once` 后工具实际执行，`reject` 后工具被拒绝且无输出。
- **权限 action 名是 `shell`，不是 `bash`**。同一会话设 `bash:ask` 时，shell 工具**没有审批、直接执行**——这是安全相关差异：规则 action 名写错会静默放行。Mac 计划若按工具名映射权限，应显式确认 `shell`（以及 read/edit 等其他 action）。
- OpenCode Go 的响应 `cost:0`（套餐订阅），tokens 仍记录；未出现 free-limit。测试会话已删除；测试项目目录随后清理。
- `save:["cat *"]` 表示该请求可选的持久允许范围；本轮只 reply once/reject，**没有** `always`/saved 写入。

### 5.8 第四轮扩展项实测（2026-10-30，Windows 2.2.2，用户授权后补测）

本轮把 §8.3 中标为“扩展项”的功能全部跑完。取证分两条通道：

- **无模型通道**：新建隔离实例（根 `E:\LLMproject\oc-probe-ext-20261030T0449`，端口 28933，`OPENCODE_DISABLE_AUTOUPDATE=1`）。`opencode debug paths` 逐项确认 `data/config/state/cache/tmp/db` 全在测试根内（`home` 仍是真实用户目录，同 §1.3）。**发现 `POST /api/session/{id}/permission` 可以直接创建 pending 审批**（前提：会话规则命中 `ask`），于是 always/saved、规则评估、form 矩阵都不再需要模型回合，样本量可以给足。
- **真实回合通道**：用户自己的 Go 服务（TUI 15476 / service 41996 / `127.0.0.1:28894`），新建 6 个临时会话 + 独立项目目录，测试完逐个 `DELETE`（全部 204），持久规则删除后 `/api/permission/saved` 回到空数组，与测试前一致。**真实回合类结论样本数 n=1**（成本高，已如实标注，不作为验收通过依据）。 **【第四轮为 n=1；第五轮已把同类结论补到 n=3 并新增迟到打断 n=3，见 §5.9.6/§5.9.8。】**
- 证据：`logs/ext1_forms.json`、`logs/ext1b_forms.json`、`logs/ext2_permission.json`、`logs/ext2b_permission.json`、`logs/ext3_synthetic_inbox.json`、`logs/ext4_attach_events.json`、`logs/ext5_misc.json`、`logs/ext6_cursor_sse.json`、`logs/ext6a_cursor.json`、`logs/ext6b_paging.json`、`logs/ext8b_paging_log.json`、`logs/ext8c_scalar_cursor.json`、`logs/ext8d_big_history.json`、`logs/ext10_events.json`、`logs/ext7_real_turn.json`、`logs/ext8_server.json`、`logs/ext9_serve_mode.json`、`logs/ext7_preflight.txt`。

#### 5.8.1 表单字段类型全矩阵（62 个用例，无模型）

Mac 任务 0 只覆盖 `string`；本轮把 6 种字段类型和全部约束跑通。**所有违规都是 400 `FormInvalidAnswerError` 且 `state` 保持 `pending`（无部分生效）**，修正后整组重交 204。

| 约束 | 违规返回的 message 原文 | 合规 |
| --- | --- | --- |
| `format:email/uri/date` | `Expected email/URI/date for form field: q0` | 204 |
| **`format:date-time`** | **不校验**：`2026-01-01` 直接 204 | — |
| `minLength/maxLength` | `Form field is too short / too long: q0` | 204 |
| `pattern` | `Form field does not match pattern: q0` | 204 |
| `options` + `custom:false` | `Invalid option for form field: q0`（**自由文本和“提交 label 而非 value”都被拒**） | 提交 value 204 |
| `options` + `custom:true` | 选项外自由文本 → **204** | — |
| `number` 给字符串 / `integer` 给小数 / `boolean` 给 `"true"` | `Expected number / Expected integer / Expected boolean for form field: q0` | 204 |
| `number.minimum/maximum` | `Form field is too small / too large: q0` | 204 |
| `number` 提交 `"Infinity"` | `Expected number for form field: q0`（**schema 的 Form.Value 允许 `"Infinity"`，运行期拒绝**） | — |
| `multiselect` 空数组且 `required` | `Missing required form field: q0` | — |
| `multiselect` 超 `maxItems` / 非选项值 / 给字符串 | `Too many selections / Invalid option / Expected string array for form field: q0` | 数组内全部为选项 → 204 |
| `required:true` 缺字段 | `Missing required form field: q0` | 204 |
| 未知 key | `Unknown form field`（第二轮已证） | — |
| 答案值 `null` | `InvalidRequestError`（schema 层，第二轮已证） | — |

其它对设计有直接影响的实测：

- **`external` 字段可以作答，但只能是布尔 `true`**：`{q0:true}` → 204；`{q0:"true"}`、`{q0:["ack"]}` → 400 `External form field must be acknowledged: q0`；`{q0:{acknowledged:true}}` → 400 `Expected Form.Value at ["answer"]["q0"]`。`external` 的 `url` **不校验**（`not a url` 也能创建）。与必答题同组时 `{q1:"x",q0:true}` → 204。→ 手机侧把 external 渲染成“我已查看外部内容”确认框即可闭环，不必降级整组只读。
- **`default` 只是显示值，绝不回填**：`required:false` + `default:"hello"` 省略作答 → `state.answer = {}`；`required:true` + `default:false` 省略 → 400 `Missing required`。→ 桌面显示默认值而手机省略提交时，模型收到的是“无答案”。
- **`when` 必须引用更早的字段**：引用后续字段或自身 → 创建时 400 `Form field condition must reference an earlier field: q1 -> q2`。→ 适用集可按字段顺序**确定性自顶向下求值**，这是 Mac 计划“when 未覆盖就整组 Unsupported”可以放宽的前提。
- **多条件 `when` 是 AND**，且值比较**大小写敏感**、按原生类型比较（`number 7`、`boolean true` 都能命中）。
- **`op:"neq"` 在 gate 字段缺省时判“不成立”**（fail-closed）：gate 未答 → 依赖字段不适用；此时提交该字段 → 400 `Form field is not active`。
- **`options:[]` + `required:true` 是不可完成表单**：任何值都 400 `Invalid option`，`[]` 又 400 `Missing required`，永远 settled 不了。→ 适配层必须有“不可作答表单”的只读降级分支。
- `hidden:true` + `required:true` 不豁免必答（与 Mac 一致）；`hidden` 且 `when` 不适用时可省略 → 204。
- 重复 `key` → 创建 400 `Duplicate form field key`；**空串 key 可用**（`{"":"v"}` 204）→ 不能假设 key 非空。
- 30 个必答题一次提交 204；2 万字符答案 204；含 `\n`、`\r\n`、emoji 的答案**原样入库**（Windows 未把 CRLF 归一）。
- 提交体里 `answer` 之外的多余字段被**忽略**（204）；把 `answer` 写成 `answers` → 400 `Missing key at ["answer"]`。
- **已定案后 `DELETE` form → 409 `FormAlreadySettledError`**：取消只在 pending 期间有效（第二轮只测了 pending 期 cancel）。
- 全局 `GET /api/form` 不带 location → 0 条；带 `location[directory]` → 28 条；会话级 → 3 条（§3.5 的 HOME 缺省在 2.2.2 复现）。

#### 5.8.2 `always` 与持久规则：完整生命周期，且**覆盖面大于当次命令**

| 步骤 | 实测 |
| --- | --- |
| 创建 pending（无模型） | `POST .../permission {action:"shell",resources:["cat ext-probe-marker.txt"],save:["cat ext-probe-marker.txt"]}` → 200 `{id:"per_…",effect:"ask"}`，耗时 2ms |
| reply `always` | **204**；pending 列表清空 |
| saved 列表 | `GET /api/permission/saved?projectID=<id>` → `{id:"psv_…",projectID,action:"shell",resource:"cat ext-probe-marker.txt",time:{created,updated}}` |
| 之后同命令 | `POST .../permission` → **`effect:"allow"`，不产生 pending**（持久规则真的自动放行） |
| `PATCH /api/permission/saved/{id}` | 200，`resource` 改为新值、`time.updated` 变化、`id` 保持 |
| `DELETE /api/permission/saved/{id}` | **204**；列表回到空；再 create → 回到 `effect:"ask"` → **always 可完整回滚** |
| `once` / `reject` | 均 204，**都不写持久规则**（saved 仍空），下一条同命令仍 ask |
| 落盘位置 | 测试根内**没有**任何 `*permission*` 文件；规则在 `opencode.db` 内 |
| **真实回合的 always** | 真实 shell 工具 pending：`resources:["cat go-probe-always.txt"]` 但 **`save:["cat *"]`**；reply always → saved `resource:"cat *"`；随后 `cat OTHER.txt`（完全不相干的命令）→ **`effect:"allow"`**；`cat EXACT-A.txt` 在 save=`cat GLOB-B *` 时仍 ask |
| 保存的是哪一条 | **保存 `save[]` 的模式，不是 `resources[0]`**（`resources:["cat EXACT-A.txt"], save:["cat GLOB-B *"]` → saved 是 `cat GLOB-B *`） |
| 清理 | saved 规则删除后 `/api/permission/saved` 与测试前一致（空），临时会话全部 DELETE 204 |

安全含义（本轮最重要的一条）：**手机上“总是允许”显示的必须是 `save` 的模式串，而不是当次命令**，否则用户以为批准了一条 `cat`，实际放行整个 `cat *` 前缀族（glob 匹配，`cat GLOB-B *` 命中 `cat GLOB-B hello.txt`）。这给 Mac 计划“首批只放 once/reject”的决定提供了硬证据；若要放 `always`，UI 必须原样展示模式并说明作用域是**整个 project**（`projectID` 级，不是会话级）。

规则评估的实测优先级（同一会话切 agent、不改会话规则）：

| 规则集 | `shell:cat x.txt` | `edit:a/file.ts` | `read:.env` | 未知 action `totally-unknown` |
| --- | --- | --- | --- | --- |
| agent=`build`（默认 `*:allow` + `read *.env:ask`）+ 会话 `shell:*:ask` | ask | **allow** | ask | **allow** |
| agent=`plan` + 同一会话规则 | ask | **deny** | ask | — |
| `shell:*:ask` + `cat ok.txt:allow` | allow（更具体 resource 覆盖 `*`） | — | — | — |
| `shell:*:allow` / `shell:*:deny` | allow / **deny** | — | — | — |
| 只有 `shell:*:ask` | ask | allow | allow | allow |

- **会话规则覆盖 agent 规则；agent 内更具体的 resource 覆盖 `*`；未被任何规则覆盖的 action（包括拼错/未知 action 名）一律 allow**。→ 想用一条规则“收紧权限”会留下大片默认放行的洞；`bash` vs `shell` 的名字错误（§5.7）就是这条规律的实例。
- **审批的“已定案”与“不存在”共用 404**：同一 requestID 二次 reply → `404 PermissionNotFoundError`，而 form 是 `409 FormAlreadySettledError`。→ 手机不能把 404 直接解释成“桌面已答”，必须回读 pending/会话事实。
- 非法决定词 → 400 `Expected Permission.Reply at ["decision"]`；缺 `decision` → 400 `Missing key`；多余字段忽略（204）。
- 未知会话 → 404 `SessionNotFoundError`；未知消息 → 404 `MessageNotFoundError`（`GET .../message/{messageID}` 可用，能定向核验自带 id 是否入库）。
- **未判定**：删除一个带 pending 的会话后，该 pending 是否从全局列表消失。本轮删除返回 204、该会话 pending 读 404，但同窗全局列表仍返回 2 条（属于同目录另一个**仍存在**的会话），因此不能据此宣称“残留”或“已清理”，需一次专门对照。

#### 5.8.3 `synthetic`、inbox `PATCH`、move/view 与运行控制

| 项 | 实测 |
| --- | --- |
| `POST .../synthetic`（空闲） | 200 返回完整消息记录 `type:"synthetic"`，**`delivery` 缺省就是 `steer`**；并且**会触发一个真实回合**（消息列表随后出现 assistant/idle）→ 它不是“零成本注释”，不能拿来当免模型的草稿写入 |
| synthetic 自带 `id` | 逐字回显；**同 id 再次提交不同文本 → 200，返回原始记录、不覆盖、不报错**（`GET .../message/{id}` 读回的仍是第一次文本）→ id 幂等，重放安全，但 200 不代表第二次内容写入 |
| synthetic 边界 | `text:""` → 200（空内容入库）；缺 `text` → 400；未知会话 → 404 |
| `resume:true` | 触发执行：`session.active` 变 running；该回合**消费了 inbox 中全部 `steer` 项，只留下 `queue` 项** → 未消费 steer 的归宿是“下一回合开头被消费” |
| `PATCH .../inbox/{id} {delivery}` | **204 且 delivery 真实改变**（queue→steer），Mac 的未闭环项在 2.2.2 可用；非法值 → 400 `Expected Session.Inbox.Delivery`；未知 id → **409 ConflictError `Pending input cannot change to queue`**（与 `DELETE` 未知 id 返回 204 的幂等语义不一致） |
| `DELETE .../inbox/{id}` | 未知 id 204、重复 204（第二轮已证），本轮再次复现 |
| `POST .../move {directory}` | **204 且 `location.directory` 真实改变**；目录不存在 → 400 `Directory does not exist` → 这是“把会话挪到指定目录”的原生入口（Mac 报告说 `POST /api/session` 没有 location，2.2.2 已有，且 move 也可用） |
| `POST .../view {idle:0}` | 204，但 `time.viewed` 变成 `0`，且没有任何客户端身份字段 → **仍无法判定“桌面当前打开哪个会话”**（与 §3.4 一致） |
| `POST .../background`（空闲） | 204 空操作 |
| `POST .../interrupt`（空闲） | **200 `{interrupted:true}`** —— 空闲、没有任何回合时也返回 true；`interrupt?resume=true` 空闲时返回 `{interrupted:false}` → **`interrupted` 字段不能作为“确实打断了回合”的证据** |
| `POST .../command` | 400 `Missing key at ["name"]` → 字段名是 `name`，不是 `command`（OpenAPI 片段需据此更正） |
| `POST .../compact` | 空 body → 400 `Expected object`（需要显式 `{}`） |
| `GET /api/experimental/session/{id}/terminal/read?lines=30` | 200 `{"data":null}`；`GET .../terminal` → `{"data":[]}` → OpenCode 暴露了“读它自己控制的 pty”的端点，但**读不到用户 TUI 屏幕**，不能替代屏读 |
| `GET .../context`、`.../diff`、`.../log` | 均 200（`log` 仍是 86 字节、非 JSON 负载，内容不可用） |

#### 5.8.4 附件边界：两处修正第一轮结论

| 用例 | 结果 |
| --- | --- |
| `file:///E:/…/x.png`（合法 PNG，75 B） | **200**，内联 `data`(base64)、`mime:"image/png"`、`source:{type:"uri",uri}` → 图像附件走 `file` URI 成立 |
| `file://E:/…`（两斜杠）、`file://localhost/E:/…` | 同样可读（本轮对同一文件三种写法都能读到内容后才报解码错，说明三种形式都通过解析） |
| 非法/损坏 PNG | 400 `Image could not be decoded: <uri>` → 图像会被服务端解码校验；文本类不校验 |
| 中文 + 空格文件名 | percent 编码与**未编码**都 200 |
| 文件不存在 | 400 `Unable to read attachment: <uri>` |
| UNC（`file:///%5C%5C127.0.0.1%5C…`） | 400 `Invalid file URI` |
| `https://…` | 400 `Unsupported attachment URI` |
| **目录当附件** | **200**，服务端把**目录清单当文本读入**（内联 base64 解码后就是该目录的文件名列表）→ 客户端必须自己 stat 确认是文件，否则等于把目录结构喂给模型 |
| **`data:text/plain;base64,…`** | **200**，`source:{type:"inline"}`，data 原样入库 |
| **`data:image/png;base64,…`** | **200**，`mime:"image/png"`、`source:{type:"inline"}` |
| 4 MiB / 12 MiB 文本 | 200，全量 base64 内联（213ms / 503ms），**未见大小上限**；代价是该消息此后每次读取都带这份 base64 |
| `files:[]` | 200（空数组无害） |
| 缺 `text` 只给 files | 400 `Missing key at ["text"]` → 纯附件消息发不出去，文本必填 |
| `text:""` / `text:"   "` | 200 → 服务端不要求非空正文（兔维斯自己的“至少正文或附件”校验仍然必要） |
| 缺省 `delivery` | 200，按 `steer` 处理 |

**修正**：第一轮 §6.6 与“结论 B”里写的“附件只有服务端读 uri、客户端不能上送二进制”在 2.2.2 **不成立**——`data:` URI（含 image/png）直接被接受并内联。手机端附件因此**不需要先落到桌面文件系统**；这会影响 Mac 计划任务 7 里“附件必须 canonicalize 到 `<cwd>/.tuvis-attachments/…`”的约束设计（`file://` 路径通道仍受控，`data:` 通道则是另一条，二者需要分别定策）。同时新增一条硬要求：**`file://` 通道必须拒绝目录**。

#### 5.8.5 消息分页与游标：可用协议定稿

第二轮把 `cursor` 记成“cursor-only 可翻页”，本轮把参数形态彻底钉清：

| 形态 | 结果 |
| --- | --- |
| `?limit=200&order=asc` | 200；返回 `{data, cursor{previous,next}}`，token 是 base64 的 `{"id":<锚点消息 id>,"order":"asc","direction":"next"}` |
| **`?limit=N&cursor=<token>`（标量，且**不**带 `order`）** | **可用**。20 条历史 limit=3 走 7 页覆盖 20/20；**260 条历史 limit=200 两页覆盖 260/260**；limit=5 走 52 页 260/260 |
| `?cursor=<token>&order=asc` 同时给 | **400 `InvalidCursorError: Cursor cannot be combined with order`**（与 Mac 2.0.22 一致） |
| `?cursor[previous]=` / `?cursor[next]=`（deepObject） | **被静默忽略**：每次都返回同一默认页（`first/last` 三条完全不变），且**不报错** → 实现时最容易踩的坑；本轮前两次走查就是被这个假成功误导 |
| `?cursor=<不存在的锚点>` | **200**，返回最近一页而不是错误（非法游标不报错） |
| `?cursor=<previous token>` 从首页回退 | 200 但 `data` 为空（首页之前没有消息） |
| 终止条件 | `data.length === 0`；**不能靠“cursor 消失”判停**（空页仍带 token） |
| `limit` 边界 | 1–200；`201/500/1000` → 400 `Expected a value less than or equal to 200`；`0/-1` → 400；`1.5` → 400 `Expected an integer` |
| `order` | 只有小写 `asc`/`desc`；`ASC`/`bogus` → 400 |
| `types=user` 等类型过滤 | **参数被接受但完全不过滤**（返回全部类型混合）→ 客户端必须自己过滤 |
| 翻页途中并发写入 | 新消息被后续页取到（261/261），不丢不重 |

→ 对 Mac 计划任务 4「断线后以 `GET .../message?cursor=` 重读补齐」：**方案在 2.2.2 可行**，但必须（1）用标量 `cursor`、（2）不带 `order`、（3）以空页判停、（4）单页上限按 200 预算、（5）绝不使用 `cursor[...]` deepObject 形态（它会假成功）。

#### 5.8.6 事件流（SSE）实测：类型清单与缺口检测

`/api/event` 的事件把 `type` 放在 JSON 负载里（`data: {"id","created","type","location"?,"durable"?,"data"}`），**没有 `event:` 行**；注释行 `: heartbeat` 约 10s 一次；没有 `retry:` 指令。

本轮实测到的类型：`server.connected`、`form.created`、`form.replied`、**`permission.asked`**、**`permission.replied`**、`session.inbox.enqueued`、`session.inbox.delivered`、`session.execution.started`、`session.execution.interrupted`、`session.execution.failed`、`session.step.started`、`session.step.failed`、`session.renamed`、`session.agent.selected`、`session.instructions.updated`。

| 事实 | 证据 | 对设计的影响 |
| --- | --- | --- |
| 审批**有**专属事件 | `permission.asked{data:{id,sessionID,action,resources,save}}`、`permission.replied{data:{sessionID,requestID,reply}}` | 手机可被动感知新审批；但事件里**没有 `source`/`messageID`**，工具关联仍要回读 pending |
| `durable{aggregateID,seq,version}` **只挂在 `session.*` 事件上** | 新会话 seq 从 1 单调递增到 14；`form.*`/`permission.*`/`server.connected` 的 `durable` 为 null | **缺口检测只能对 `session.*` 做**；form/permission 仍需轮询/回读兜底 |
| `Last-Event-ID` **不重放** | 带真实历史 id 重连，只收到重连之后的新事件；漏掉的不会补发（与 Mac 一致） | 事件只做提示，历史一律走 `message` 分页 |
| seq **跨连接连续** | 重连后同一 aggregate 的 seq 继续增长（9→14） | 客户端记住 last seq 就能判定“我漏了几条”，从而触发只读重建 |
| 部分事件**没有 `location`** | `session.execution.*`、`session.renamed`、`session.agent.selected` 只有 `data.sessionID` | 归属必须按 `sessionID` 键，不能按 location 键 |
| `types=session.inbox.delivered`（单值） | 200，流正常建立；`types=a&types=b`（重复）→ 400 | 过滤效果未证明（观察窗内只有 `server.connected`）→ 不要依赖服务端过滤 **【已被第五轮取代：单值 `types=` 真实生效，重复传参 400 —— `logs/ext11_gaps.json`。】** |
| `?location[directory]=…` | 200，流建立；作用域是否收窄**未证** | 需专门对照测试作用域是否收窄 | **【第五轮已证：不收窄，会收到其它目录事件 —— `logs/ext11_gaps.json`】** |
| `session.execution.failed{error:{type:"provider.free-limit",…}}` | 隔离实例上多次出现 | 失败原因可从事件直接取，无需解析消息 |

#### 5.8.7 M5 运行控制与 M9 模式（真实回合，样本 n=1）#### 5.8.7 M5 运行控制与 M9 模式（真实回合，第四轮 n=1 → **第五轮已补 n=3，见 §5.9.6/§5.9.8**）

| 场景 | 实测 |
| --- | --- |
| 打断正在跑的 `sleep 20` shell 工具 | `POST .../interrupt` → **200 `{interrupted:true}` / 14ms**；`session.active` 立刻为空；消息记录 `assistant{finish:"error"}`（工具调用未落内容）+ `idle{outcome:"interrupted"}`；inbox 空 |
| 打断时队列里有 queue 项 | 打断返回 `{interrupted:true}`；**被排队的第二条 12 秒后仍留在 inbox，没有自动开新回合**，消息列表只有第一条 user + `idle interrupted` → **打断不清队列、也不续跑队列** |
| `interrupt?resume=true` | 200 `{interrupted:true}`，终态与不带 resume **完全一样**（`assistant finish:"error"` + `idle outcome:"interrupted"`，之后没有续跑）→ **未观察到 resume 的“继续”语义**，不能宣称可用 |
| 回合刚结束的打断竞态 | 发短 prompt 后每 ~150ms 连续打断：第 1 次（86ms）`{interrupted:true}`，其后 3 次 `{interrupted:false}`；终态 `idle outcome:"interrupted"`、**没有 ALPHA 回答**；下一次发送正常 → 该次观察里打断只作用于当前回合，没有“误杀下一回合” |
| 工作模式（agent）映射 | `GET /api/agent` 每个 agent 自带 `permissions` 规则集（`build` 7 条、`plan` 9 条、`explore` 18 条，subagent `general` 禁 `question/subagent/browser`，`build` 的 `read:*.env` 是 ask）→ **agent 规则集就是“权限档”的实体**；切 build↔plan 后 `edit` 效果 allow↔deny 翻转（§5.8.2 表），会话规则始终覆盖 agent 规则 |
| agent/model 写入**不校验** | `POST .../agent {agent:"no-such-agent-xyz"}` → **204**；`POST .../model {id:"definitely-not-a-model",providerID:"opencode-go"}` → **204**，随后 prompt 200 但回合 `idle outcome:"failed"`、记录里留着 `model-switched` → **204 只表示写入被接受，不表示可用**；切换前必须对照 `GET /api/model`、`GET /api/agent` 的白名单 |
| 终态取值 | 观测到 `idle.outcome` 有 **succeeded / interrupted / failed** 三种（Mac 只记了前两种）；另有 `agent-switched`/`model-switched` 正式消息 → 投影需按三种终态分支，`failed` 配 `session.execution.failed` 的 error.type 使用 |
| hidden agent | `compaction/title/summary` 是 `mode:"primary"` 但 `hidden:true`，**同样可被 API 切换**；subagent `general` 也能切 → 手机侧的模式候选要自己过滤 hidden，不能指望服务端 |

#### 5.8.8 启动形态补测：`--server` 与手动 `serve`

| 形态 | 实测 | 对“能否被外部接入”的结论 |
| --- | --- | --- |
| `opencode --server http://127.0.0.1:28933`（TUI pid 39316，父 cmd 28568） | **不再 fork `serve --service`**；**不修改 state/config 的 `service.json`**（`stateChanged:false`，id/pid 不变）；进程存活 14s 无异常 | 它只是“指向某个已有服务的客户端”。接入路径仍取决于**那个服务自己**是否可发现；`--server` 本身不制造新的凭据面 |
| 手动 `opencode serve --port 28934 --hostname 127.0.0.1`（独立进程，pid 21832） | 监听正常；用 `OPENCODE_SERVER_PASSWORD`（进程环境变量，36 位随机，**未打印、未落盘**）作 Basic 密码 → `/api/info` **200**；无认证 401；错密码 401；**`/openapi.json` 也要认证（401）**；**不写 state/config 的 `service.json`**；只 `taskkill` 自己启动的 PID，端口释放，28933 托管服务不受影响 | **手动 serve 形态没有任何登记文件**，外部只能靠用户手交 URL+密码 → 与 `--standalone` 同类，属于“无自动发现通道”；首批方案（默认后台 service）不覆盖 |
| `--standalone`（第二轮已测） | 私有 `serve --stdio --port 0`，不写 service.json | 同上，只能屏读 |

补充：2.2.2 的托管 service 上 **`/openapi.json` 与 `/api/info` 均需认证**（无认证 401）。第一轮归档的 openapi 是带认证取的，结论不变，但报告 §5.1 的“可匿名读契约”不能写。

#### 5.8.9 其它本轮新增事实

- `GET /api/info` 现在返回 **`hostname`**（已脱敏为 `<HOST>`）和 **`capabilities:{persistentPty:true}`**；`paths.tmp` 暴露隔离临时目录。→ 代际核对可用的字段是 `pid`/`version`/`urls`；`hostname` 属于不应下发给手机的隐私字段。
- `GET /api/config` 只返回**配置目录列表**（不是设置值），`GET /api/config/shell` 只列 `powershell`（`C:\Windows\System32\WindowsPowerShell\v1.0\powershell.EXE`，大小写混排）与 `cmd`，两项 `acceptable:true`；**没有 bash**，而 shell 工具实际用 `/usr/bin/bash`（§5.7）→ 不能用该端点推断“工具会用哪个 shell”。
- `GET /api/agent`、`/api/provider`、`/api/model`、`/api/model/default`、`/api/location` **不带 location 时全部默认 `C:\Users\<USER>`**（HOME），与 §3.5 同型；`/api/model` 返回 70 个模型、`/api/session` 上限内可分页。
- `POST /api/session` 的 location 变体：`E:/...`、尾 `\` 都归一（同 projectID、同目录）；**盘符小写 `e:\...` 与相对路径 `project` → 500（空 body，非 JSON）**；`location[directory]` 查询里盘符小写 → `/api/session` 命中 4 条但 `/api/form`、`/api/model` → **404**。**同一“错误”路径在不同端点给出不同结果**，比第二轮的记录更严重也更不一致；结论仍是“必须使用服务端返回的 canonical 路径，且要处理空 body 的 500”。
- `PATCH /api/session` 可改 `title`（204 并读回）、可改 `permissions`（204，且 deny 真的阻止工具）；`PATCH {time:{archived}}` 204 后会话**仍出现在列表里**（未被隐藏）。
- `POST /api/session/{id}/fork {}` → 200，新会话带 `fork:{sessionID, boundary:{type:"through",messageID}}` 并复制切换类消息；它继承了会话上那个“不存在的模型”，说明 fork 也不校验。
- `GET /api/project` 返回 `{id, canonical, time:{created,updated,active}, sandboxes}`——`canonical` 才是项目身份依据。
- OpenAPI 路径数：2.2.2 **134** 条（2.2.0 与本轮 `openapi_2.2.2.json` 一致口径；Mac 2.0.22 为 116 条）。

---

### 5.9 第五轮：剩余缺口定向补证（2026-10-30 13:41–，隔离实例 28935 + 用户 Go 服务）

执行方式：新开一个隔离实例（根 `E:\LLMproject\oc-probe-r5-20261030T0543`，端口 28935，`OPENCODE_DISABLE_AUTOUPDATE=1`，`debug paths` 逐项确认隔离）做全部无需模型的补证；真实回合补样在用户 Go 服务上做。证据：`logs/ext11_gaps.json`、`logs/ext12_restart_persistence.json`、`logs/ext13_persistence.json`、`logs/ext14_attach_limits.json`、`logs/ext15_real_samples.json`。

#### 5.9.1 `always` 与「孤儿 pending」的重启语义（决定性）

受控流程：新建会话 → native create 一条 pending → reply `always` → saved 出现规则；同时在另一会话建一条 pending 后 `DELETE` 该会话（制造孤儿）→ 只杀**本轮自己的** service PID（双重校验：命令行为 `serve --service` 且持有 28935）→ TUI 监督进程自动拉起新代际。

| 观测点 | 重启前 | 重启后（新 id / 新 PID / 同端口） |
| --- | --- | --- |
| 代际身份 | `id c422e98f… pid 23752` | `id 73272d5a… pid 27924`，端口仍 28935 |
| 密码 | hash12 `874705c6fb9b` | **hash12 不变**，旧密码在新代际仍 **200** |
| `always` 规则 | `psv_18b59f83…`（projectID 321807542b…） | **仍在**，且对同资源 create 直接 `effect:"allow"` |
| 规则的落盘位置 | 只在 `xdg-data/opencode/opencode.db-wal` | 同时出现在 `opencode.db` 与 `opencode.db-wal`（WAL 已 checkpoint） |
| 孤儿 pending（会话已删） | 全局列表 1 条 | **0 条** |
| 孤儿 pending 是否在任何文件里 | 否 | 否 → **纯内存** |
| 孤儿能否被回复 | — | reply → **404 SessionNotFoundError**（既不可定案也不会自己消失） |

**结论（这条修正并补全第四轮的两可记录）**：

1. **`always` 是真持久**，落在会话库 SQLite（`opencode.db`），**重启后仍生效**；`DELETE /api/permission/saved/{id}` 才能撤销（本轮清理后 `saved=[]`）。
2. **删除会话不会清掉它的 pending**；**只有服务重启才清**。因此手机若用全局 `/api/permission/request` 展示待审批，会出现「指向已删除会话、无法回复、直到下次服务重启才消失」的**僵尸审批项** → 适配层必须：按 `sessionID` 过滤到已绑定会话；对读不到的会话直接丢弃其 pending；不能把全局列表条数当"待处理数量"直显。
3. Windows 凭据不轮换的样本累计 **5 次**（第二轮 3 次 + 第三轮 1 次 + 本轮 1 次，均 hash 不变、旧密码可用）。

#### 5.9.2 `GET /api/permission/saved` 的作用域（补全第四轮未定项）

| 请求 | 结果 |
| --- | --- |
| 不带 `projectID` | **200 `{data:[]}`**（此时项目 A、B 各有一条规则！） |
| `?projectID=<A>` | 1 条（`cat r5-saved-A.txt`） |
| `?projectID=<B>` | 1 条（`cat r5-saved-B.txt`） |
| `?projectID=<不存在的 id>` | 200 空数组（不报 404） |

→ **saved 列表不聚合、默认落 HOME**，与 form/permission/model/agent/location 完全同型：不传 `projectID` 会把"确实有持久规则"误读成"没有规则"。这条对 M6/M9 的"当前是否已被持久放行"展示是硬约束。

#### 5.9.3 `/api/event` 的 `types=` 与 `location=`

- **`types=form.created`（单值）真实生效**：同一动作窗口内，未过滤订阅收到 24 条、涵盖 12+ 种类型；带过滤的订阅只收到 `server.connected` + `form.created`。
- **`types` 不能重复传**（`types=a&types=b` → 400），逗号形式此前也 400 → 只支持单值订阅，多类型需开多条流或不过滤。
- **`location[directory]=project` 不收窄**：仍收到 `projectB` 的 `form.created` 与 `form.cancelled` → 事件流是全实例的，归属必须在客户端按 `data.sessionID` / 事件自带 `location` 过滤。
- 建流瞬间会收到一批配置扫描事件（`integration.updated`/`provider.updated`/`model.updated`/`agent.updated`/`command.updated`/`skill.updated`/`websearch.updated`/`reference.updated`/`plugin.updated` 各 2 次）→ 消费端要能忽略这段启动噪声。
- 本轮新记录到的类型：`form.cancelled`（以及上面那批 `*.updated`）。

#### 5.9.4 三端并发与「取消 vs 作答」竞速

| 场景 | 结果 |
| --- | --- |
| 同一 form 三客户端同时 reply | 状态码 **`[204, 409, 409]`**（5/8/9ms），最终 `state.answer = {q0:"CLIENT-1"}`，**无混答** → Mac 的两端竞答结论在 Windows 扩到三端成立 |
| 同一 pending 三客户端同时 reply（`once`/`always`/`reject` 混发） | 状态码 **`[204, 404, 404]`**；pending 归零；**saved 没有新增规则** → 赢家是那发 `once` 的请求，**输掉的 `always` 不会留下持久授权** |
| 归因 | 响应码本身**不能告诉你谁赢**（204 只表示"你这次被接受"）→ 必须回读 pending/saved 才能定案 |
| cancel 与 reply 竞速 | reply **204** 先定案，DELETE 得 **409 `FormAlreadySettledError`** → 已定案后连"取消"也被拒（第四轮只证了 reply 的重复提交） |

#### 5.9.5 附件上限、ACL 拒绝、已投递项的 PATCH/DELETE

| 项 | 实测 |
| --- | --- |
| **附件大小上限** | **精确 20,971,520 B（20 MiB）**：8 MiB → 200（591ms）；16 MiB → 200（2,195ms）；24 MiB / 48 MiB → **400 `Attachment exceeds the 20971520 byte limit: <uri>`**（10ms 内返回，先查大小再读） |
| `data:` 内联同样受限 | 8 MiB → 200；24 MiB → **400 `…limit: inline attachment`** → 修正第四轮"未见大小上限"的表述 |
| **响应体积** | prompt 响应会把内联 base64 **整个返回**：16 MiB 文本 → 单条响应 **22,369,990 B**（≈1.33×）；该 base64 常驻消息记录 → 兔维斯的读预算/内存预算必须按此设计（Mac 计划的 4 MiB 响应上限会被任何 >3 MiB 附件击穿） |
| **ACL 拒绝读取** | 对测试文件加 `Deny (R)` 后（PowerShell 直读已 `UnauthorizedAccessException`）→ prompt **400 `Unable to read attachment`**，与"文件不存在"**同一句错误**，客户端无法区分原因 |
| ACL 复原 | `icacls /remove:d` **不足以复原**（`/inheritance:r` 已移除继承 Allow，文件变成无任何权限）→ 必须 `icacls /reset`；本轮已 `/reset` 并确认 `READABLE-AGAIN`、DACL 回到继承默认 |
| **已投递 inbox 项 PATCH** | **409 `Pending input cannot change to steer: msg_…`**（不是 204） |
| **已投递 inbox 项 DELETE** | **204**，但 `GET .../message/{id}` 仍是 200 且文本在消息记录里 → **撤回对已投递项"看起来成功、实际什么都没发生"**；未知 id 也是 204（第四轮）——204 永远不能作为撤回证据，必须回读 inbox + message |
| 队列项投递耗时 | `queue` 项在同会话被消费耗时 1.87s（`deliveredAfterMs`），期间 `GET .../inbox` 可见 |

#### 5.9.6 真实回合补样：n=1 → **n=3**（`logs/ext15_real_samples.json`）

三个场景各跑 3 轮（模型 `deepseek-v4.1-flash`/`opencode-go`/`max`，每轮独立会话，用完即删）：

| 场景 | 三轮结果 | 是否一致 |
| --- | --- | --- |
| A 打断正在跑 `sleep 18` 的 shell 工具 | 3/3 → `200 {interrupted:true}`；`session.active` 立刻为空（`activeLater` 也为 false）；消息 `assistant finish:"error"` + `idle outcome:"interrupted"`；inbox 空 | **完全一致** |
| B `interrupt?resume=true` | 3/3 → `200 {interrupted:true}`；**12 秒后仍不 active（没有任何自动续跑）**；终态与 A 相同（`idle:"interrupted"`）。随后再发一条 prompt：第 1、2 轮在 9s 观察窗内还没出终态，第 3 轮出现 `interrupted` + `succeeded` → 新回合正常执行 | **一致：`resume=true` 与不带 resume 无可观察差异** |
| C queue 项跨打断 | 3/3 → 打断返回 `{interrupted:true}`；**queue 项在打断后立即、15 秒后都仍在 inbox**；`activeAfter15s=false`；消息里只有第一条 user，`idle:"interrupted"` | **完全一致：打断既不清队列，也不会让队列自己开新回合** |
| D 回合交接瞬间连发打断 | 3/3 → 每轮连发 30 次 `interrupt`，最后一个回合同时观察到 `interrupted:false`×多次；**T2（queue 项）始终未被投递**（`t2Delivered:false`），`inboxFinal` 仍是那条 queue；终态只有一个 `idle:"interrupted"` | **一致**，但**没有构造出真正的"旧回合结束→新回合开始"窗口**，原因见下 |
| E 真实 agent 的原生 `frm_` | 第 1 轮成功：真实模型调用原生 question 工具，产生 **1 个表单**，字段类型是 **`string`(带 options) + `multiselect`(带 options)**，`required` 字段未出现（与 Mac 2.0.22 的 question 样本同型） | 单轮观察 |

由 D 组得到的关键机制结论（也解释了第四轮 C 组的现象）：

- **回合被 `interrupt` 终止后，queue 项不会被自动消费**；而**自然结束的回合会自动消费 queue 项**（第五轮附件实验里，`queue` 项在 turn 1 结束后 **1.87s** 内完成投递并可从 `GET .../message/{id}` 读到）。
- 因此"旧回合刚结束、下一回合已开始"的危险窗口**只在自然收尾时出现**；一旦用户先打断，队列就停在原地等待下一次人为触发。
- 这同时说明：**D 组没能证伪"打断误伤下一回合"**，因为在该场景里下一回合根本没有开始。真正的交接竞态需要单独构造 → 见 §5.9.8。

#### 5.9.7 附件的二进制保真与 MIME 判定（`logs/ext16_attach_types.json`）

| 夹具 | MIME（服务端嗅探） | 字节是否逐字还原 |
| --- | --- | --- |
| 空 zip（仅 EOCD，28 B） | `application/octet-stream` | **是** |
| 最小 PDF | `application/pdf` | **是** |
| 最小 GIF | `image/gif` | **是** |
| UTF-16LE 文本（带 BOM） | `application/octet-stream` | **是** |
| CRLF 文本 | `text/plain` | **是** |
| 4 KiB 随机二进制 | `application/octet-stream` | **是** |
| 空文件 | `text/plain` | **是**（`data` 字段缺失） |
| 无扩展名的 4 KiB 二进制 | `application/octet-stream` | **是** |
| 结构不完整的 JPG | — | **400 `Image could not be decoded`** |

- **非图像二进制走 base64 无损**（8/8 逐字还原，含 zip/pdf/utf16/无扩展名）→ 手机端上传的字节可以原样交给服务端。
- **MIME 由服务端内容嗅探，不按扩展名**：`.zip` 被判成 `application/octet-stream`、UTF-16 文本被判成 `application/octet-stream`；`GET` 回来的 `mime` 与手机声明无关。
- **只有图像类会被解码校验**：损坏图像直接 400，而非图像不校验内容 → 手机相册/相机导出的图片若被截断，会在这里明确失败（不能当"已发送"）。
- 对兔维斯的直接含义：附件白名单不能按扩展名信任，需按嗅探后的 `mime` 二次判定；`application/octet-stream` 是否值得发给只吃 text/image 的模型，属于产品决定。

#### 5.9.8 交接竞态：迟到的打断**确实会杀掉新回合**（n=3，`logs/ext17_handover_race.json`、`logs/ext18_late_interrupt.json`）

先纠正一个直觉模型。ext17 想抓"旧回合结束 → 新回合开始"的空档，结果**没抓到空档**，而这本身就是结论：

- 会话记录只有 **1 个 `idle`**（`outcome:"succeeded"`），顺序是 `user(ONE)` → `assistant[stop]{ONE}` → `user(shell…)` → `assistant[tool-calls]` → `assistant[stop]{HANDOVER-OUTPUT…}` → `idle:succeeded`。
- 也就是说 **queue 项是在同一条执行链里被接着消费的，两轮之间没有 idle 边界**；`session.active` 不会在这中间落回 false。3/3 轮一致。
- 推论：不存在"旧回合已结束、下一回合尚未开始"的可安全插入窗口；从外部看，一个"回合"实际上是**一条可连续吞掉多条排队输入的长执行**。

ext18 因此改成按记录驱动：等 turn 1 的回答出现（此时 turn 2 已经在跑 `sleep 20`），再发打断。三轮结果完全一致：

| 观测 | R1 | R2 | R3 |
| --- | --- | --- | --- |
| turn 1 回答出现时刻 | 4,260ms | 2,580ms | 2,754ms |
| queue 项此时已在消息记录里（`GET .../message/{queuedId}`） | 200 | 200 | 200 |
| 打断前 `session.active` | true | true | true |
| 打断返回 | `{interrupted:true}` @6,285ms | 同 @4,589ms | 同 @4,805ms |
| **turn 2 是否产出回答** | **否** | **否** | **否** |
| 记录终态 | `assistant[error]{}` + `idle:"interrupted"` | 同 | 同 |

**结论（M5 的硬边界，样本 n=3）**：

1. **用户的"停掉刚才那条"意图无法被保证作用于它想停的那条**——`POST /api/session/{id}/interrupt` **没有任何回合/消息标识参数**（只有 `sessionID` 与 `resume`），它作用于"该会话当前正在跑的那条执行"。迟到的打断会杀掉已经开始的**下一条**（本轮实测：turn 1 正常完成，turn 2 被中断且**没有产出**）。
2. 被杀掉的 turn 2 的 **user 消息永久留在会话记录里**（`isQueuedTurn:true` 那条），后面跟一条空的 `assistant[error]` 和 `idle:"interrupted"` → 手机上会看到"我排的那条消息发出去了但没有任何回答"，这是真实状态，不是显示缺陷。
3. 因此产品侧必须：把打断按钮语义写成**"停止当前执行（可能是刚排队进来的那一条）"**，且在发出打断前**重新读取当前执行到哪条**（用消息记录里最后一条 user 判断），并把"打断可能落错目标"如实呈现；不能承诺"只停你选的那条"。
4. 这条同时解释 §5.9.6 C 组：自然收尾 → queue 被同链消费；被 interrupt 终止 → 链断，queue 留在 inbox 等下一次人为触发。

---

## 6. W5：最小功能烟测

### 6.1 接收原会话内容

- 会话 D 的 user/assistant/tool 消息在重启后仍可读取；消息分页 `{data,cursor}` 正常。
- 真实回合中，模型调用 `shell` 工具 `cat probe-file.txt`，tool message 记录：
  `content.text = "WIN-FS-MARKER-…\nsecond line\n"`，`metadata.exit=0`，`finish=tool-calls`。
- 这证明“接收/读取原会话内容”和“工具调用结果回读”在协议层可行。

### 6.2 发一条带唯一标识的普通消息

- `POST /api/session/{id}/prompt {text:"WIN-PROBE-PROMPT-…",delivery:"steer"}` → 200，返回 `Session.Inbox.User`。
- 消息记录出现 `type:"user"` 的原文；随后 assistant 工具调用与 tool 结果入库。
- **未完成**：assistant 的最终文本回答在下一步被 `provider.free-limit` 429 截断；`retryAfterMs≈81,627,000`（约 22.7 小时）。第二个 free 模型/第二轮 BLOCKER 同样 429。
- **不能宣称“完整真实问答闭环”**；只能写“prompt 受理、工具调用成功、最终答复未完成”。

### 6.3 queue 与未消费撤回

- steer 先发 → 执行中；queue 再发 → 200，返回 inbox item。
- `GET /inbox` 可见该 queue 项；`DELETE /inbox/{id}` → 204；再查 inbox 空。
- 消息记录只有 steer 项，**被取消的 queue 文本没有进入消息记录**。
- 重复 DELETE 同一 id → 204（幂等）。
- 结论：原生 queue 与“未消费撤回”在 Windows 2.2.x 成立；但“撤回后另一端是否已经看到草稿”未验证（不入消息记录不等于终端 UI 一定未显示）。

### 6.4 form 提交与终态

- 创建 A/B 两个 location 的 form；session 级、location 级均正确隔离；全局无参数查询返回 HOME 空。
- A2 reply `{pick:"x"}` → 204；GET state `answered{answer:{pick:"x"}}`；重复 reply → 409。
- B2 cancel `message` → 204；GET state `cancelled{message}`；重复操作→409。
- 同一目录两个会话 A2/B2 的 form 互不串扰；`view(B2)` 后 A2 仍独立。
- 重启后所有 form（pending/answered/cancelled）均 404。

### 6.5 权限 once/reject

- 空规则集：read/edit/write/bash/external_directory 全部 `allow`；不产生 pending。
- 测试会话设 `edit:*:ask` 后：create → `ask`；session/location pending 可见；once 204；列表空；GET 404；reject 204；列表空。
- **真实工具触发未验证**- **真实工具触发未验证**（第四轮记录）：模型真实 `shell` 工具调用成功，但**没有**产生 pending；`session.shell` 也不产生（即使设了 `bash:*:ask`）。说明工具执行使用的 action 名/权限通道不是这两个 API 的 `action` 字符串，或者 shell 工具走了自动放行路径；需要后续用真实工具名/权限事件定位。
- 本轮没有 `always`，没有修改全局权限规则，没有扩大权限。

### 6.6 测试文件 URI 的原生读取与显示

- `fs.read` 相对/绝对/正斜杠/小写盘符均 200，内容为 marker；`file:///` 404；无 location 的相对路径 404（HOME）。
- 真实模型通过 `shell` 工具 `cat` 读取测试文件成功；这是“原生读取并显示”的协议证据。
- 但 **`file://` URI 不是受支持的文件读取形式**；消费端应使用 canonical Windows 绝对路径 + deepObject location。

### 6.7 shell 语义

- `session.shell` 使用 `/usr/bin/bash`（Git Bash），不是 cmd/PowerShell：
  - `pwd` → `/e/LLMproject/oc-probe-20261030T0126/测试 项目/proj-a`
  - `cat probe-file.txt` → exit 0，内容正确
  - `type probe-file.txt` → exit 1，`/usr/bin/bash: line 1: type: probe-file.txt: not found`
- 这是 Windows 专属平台分支：命令语法、路径形式、引号与 `type` 等内建行为均与 macOS 不同。

---

## 7. Mac / Windows 差异表（逐项）

> “Mac 事实”来自用户 2026-10-30 补充的四份文档（设计/计划/报告/任务 0 回填），不是本轮实测；“Windows 实测”均带证据文件。跨版本比较受 2.0.22 vs 2.2.0/2.2.2 影响。

| # | Mac 事实 | Windows 实测 | 是否影响共同接口/平台分支 | 对执行中的 Mac 首批计划影响 | 还需什么后续验收 |
| --- | --- | --- | --- | --- | --- |
| 1 | 裸启动 TUI 使用后台 service | 同样使用 `opencode serve --service` 子进程；TUI 监督并自动重启 | 共同接口一致；平台分支在 supervisor/进程树 | 无 | 固定版本复验 TUI 退出/重启/崩溃恢复 |
| 2 | state `service.json` 含身份、地址、PID、凭据（报告 0600）；config 用于 `service set port` | state 有 `id/version/url/pid/password`；config 另有 `port/password`；**密码持久化**；state/config **未设保护 DACL** | 平台分支：两份文件的字段/生命周期/ACL；Mac 0600 不可直接移植 | **有**：不能假设密码轮换；Windows 必须显式收紧 ACL | 固定版本 3 次重启；确认 config/state 契约与 Windows DACL |
| 3 | Basic，用户名 `opencode` | 一致；无/错/错用户/Bearer 均 401，正确 200 | 共同接口一致 | 无 | 无 |
| 4 | 登记 PID、`/api/info` 的 `pid`、进程关系可对上 | 登记 PID/进程/端口/`/api/info` 的 `pid` 一致；`/api/info.pid` 404，但 Mac 报告也未使用该路径 | **不是差异**：两端都用 `/api/info` 的 `pid`；需求正文的“/api/info.pid”是简写/误读 | 无 | 无 |
| 5 | 重启后端口可不变，身份/PID/密码轮换 | **3 次固定 2.2.2 取样**：端口不变、id/PID 变、**密码 hash 不变**（样本 1 旧密码仍 200）；TUI 41392 每次自动拉起新 service | **共同契约必须改**：密码轮换不是跨平台不变量 | **有**：Windows 凭据缓存/重认证需按“密码可能不变”设计；service id/PID 才是代际键 | 与 Mac 2.0.22 对照区分版本/平台；其他版本仍需复验 |
| 6 | 未指定 location 的全局 pending 默认 HOME，可能错误返回空 | **确认**：`/api/location`、`/api/session`、`/api/form`、`/api/permission/request`、`/api/fs/*` 均默认 HOME 并漏掉项目状态 | **共同契约必须改**：所有项目查询必须显式 location | **有**：Mac 消费端必须逐请求带 location，不能依赖全局查询 | Mac 侧同场景复验；补 location 规范的负例 |
| 7 | 真实工具 once/reject、真实问答、queue/steer 已验证；任务 0 已证 required 规则 | **全部补齐**：form required 矩阵与 Mac 一致；OpenCode Go 真实回合完成 shell 工具调用 + 最终文本；`shell:ask` 真实 once 204 工具执行、reject 204 工具 aborted；queue 撤回/事件流成立 | 共同接口一致；**权限 action 名必须用 `shell`（不是 `bash`）** | **有**：Mac 计划可复用 once/reject 与 form 规则；授权规则按工具名映射时需确认 `shell` | 其他字段类型、M5 竞态、M9 权限模式映射 |
| 8 | `--standalone` 未发现外部可用凭据；`--server` 未验证 | **standalone 已测**：TUI 32380 + `serve --stdio --port 0`（随机 19071），**不写 service.json**，`/api/info` 无认证 401；`--server` 未测 | 平台行为与 Mac 一致；`--server` 仍未知 | 无（首批不依赖） | `--server` 单独验证；standalone 的 URL 发现仍无凭据 |
| 9 | （未给出 Windows 路径规则） | 盘符小写 → 不同 projectID；尾斜杠 → 0 命中；file URI → 500/404；正斜杠 → 归一 | **共同契约必须改**：路径 canonicalization 是平台分支 | **有**：Mac 路径规范不能直接套 Windows；消费端需保存服务返回的 canonical 路径 | Windows 3 次取样 + Mac 对应变体；确认 canonical 规则 |
| 10 | （未给出 Windows 服务端口） | 默认固定 28894；改端口写 config service.json；冲突明确失败 | 平台分支：端口/配置文件位置 | 有：Windows 测试需先改隔离端口 | 多实例/端口占用矩阵 |
| 11 | （未给出 Windows shell） | shell 工具是 `/usr/bin/bash`（Git Bash），不是 cmd/PowerShell | **平台分支**：命令/路径/引号语义不同 | **有**：共同 prompt/tool 适配层需分支 | 真实工具命令矩阵（cat/type/pwd/引号/中文/空格） |
| 12 | （未给出 Windows ACL） | `service.json` 未设保护 DACL；默认用户目录有两个其他 SID 可读；测试 E: 根 `Authenticated Users:Modify` | **共同契约需补安全要求** | **有**：Windows 凭据保密不能只靠默认继承 | 默认安装路径 ACL 复核；建议显式 DACL |
| 13 | （未给出 Windows 更新器） | 第一轮**自动更新** 2.2.0→2.2.2，替换共享 exe；用户原有服务代际重启（PID 1348→17648/31812）；第二轮 `OPENCODE_DISABLE_AUTOUPDATE=1` **日志确认 update check skipped**，2.2.2 未再变化 | **共同设计必须改**：探测/产品需固定版本并禁用自动更新；XDG 不隔离二进制/更新器 | **有**：Windows 侧版本漂移会污染对照；必须 pin/disable | 已实测禁用开关可阻止检查；仍需产品侧版本固定策略 |
| 14 | （未给出 form 持久性） | form（pending/answered/cancelled）与 permission 重启即丢；session/message 保留 | **共同契约必须改**：不能把 form/permission 当持久状态 | **有**：重启恢复/确认卡重放策略需重设计 | 持久化边界确认；是否需要外部账本 |
| 15 | （未给出 Windows 事件流） | `/api/event` SSE 正常，含 heartbeat，覆盖项目 location；2.2.2 事件枚举扩展 | 共同接口一致；版本敏感 | 有：不要硬编码事件类型全集 | 断线重连/Last-Event-ID/旧代际混流 |
| 16 | Mac 2.0.22 的 `POST /api/session` **无 location**，指定目录建会话未找到入口 | Windows 2.2.0/2.2.2 的 `session.create` **接受 `location:{directory}`**；本轮在 proj-a/proj-b 成功创建并回读一致 | **平台/版本分支（Windows 正向）**：不要把 Mac 限制套到 Windows，也不要反推 Mac 支持 | 不影响 Mac 计划；Windows 可少一个 workaround，但需确认 2.2.0/2.2.2 一致 | 固定 2.2.2 复验；核对 Mac 2.0.22 原始 schema |
| 17 | Mac 任务 0：required:true 缺答 400/pending、hidden 不豁免、when 不适用提交 400、可选缺答 204、空串 required 400、未知 key/类型 400 | **Windows 2.2.2 逐项一致**（§5.6.1）：required 缺答 400/pending、optional 204/answer{}、hidden 不豁免、when 不适用省略 204、when 适用缺答 400、when 不适用提交 400、空串 400、未知 key/类型 400、混合 400 无部分生效 | **共同校验契约可复用**：Windows 与 Mac 同一套 required/when/hidden 规则 | **无**（可沿用 Mac 的 `validate_answers` 规则；仍限 string） | 补 number/boolean/multiselect/external、format/minLength/pattern |
| 18 | Mac 任务 0：prompt `files[].uri` 必须 `file://` 绝对 URI；裸本机路径 400；服务端内联 data/mime | **Windows 一致**：`{uri:file:///...}`（含空格）200 并内联 data/mime；裸 Windows 路径/正斜杠路径 400 `Unsupported attachment URI`；OpenAPI 的 data/mime/source 形状反而 400 `Missing key files[0].uri` | **共同运行时契约**：按 `{uri}` 实现，不要按 OpenAPI `Prompt.FileAttachment` 生成附件体 | **有**：Mac 计划用 `{uri}` 是对的；Windows 客户端不能按 OpenAPI schema 拼 data/mime/source | 补二进制/大小上限/权限拒绝 |
| 19 | Mac 任务 0：prompt 响应 id == 消息列表 id；自带 `msg_...` 三处同值；metadata 只在 inbox；同正文 id 不同 | **Windows 强关联成立**：steer 响应 id = 消息列表 id；queue 响应 id = inbox id；同正文两次两个 id 均入库；**metadata 在 Windows 消息记录中仍保留**（与 Mac 不同） | **共同发送确认契约**：id 强关联可复用；metadata 跨平台不可依赖 | **有**：Mac 计划用 `client_message_id` 是对的；不要用 metadata 做 Confirmed；Windows 需容忍 metadata 存在 | 补其他 id 形态、跨会话 id 冲突、PATCH inbox |
| 20 | Mac 任务 0：SSE 重连不重放已完成回合；`limit/order/cursor` 可补齐；cursor+order 400 | **Windows 一致**：断流期间创建 form，重连只 `server.connected` 不重放；在线对照收到 `form.created`；**第四轮定稿游标协议**：标量 `cursor=<token>` 且不带 `order` 才生效（260 条历史 limit=200 两页覆盖 260/260；翻页途中并发写入不丢不重），`cursor[previous]=` / `cursor[next]=`（deepObject） 被**静默忽略并假成功**，非法游标也返回 200，终止条件只能是空页，`limit` 上限 200，`types` 过滤不生效 | **共同恢复契约可复用（形态已澄清）** | **有**：Mac 计划任务 3/4 的“cursor 重读补齐”按标量形态实现；`cursor[...]` 与 `types=` 都要写负例 | 已完成：Last-Event-ID（不重放）、超大历史（260 条）、并发写入 | 
| 21 | Mac 任务 0：两个 TUI 同目录 → 两个 `ses_`、共享同一 service 代际；卡片 id 与 `session_v2.id` 逐字相等；桌面切走不串 | **Windows 共享 service 成立**：第二 TUI 7364 加入后 service 仍 `id 47708d0c / pid 20236 / 28932`；Windows `opencode_parser.rs` 从 `session_v2.id` 取值赋给 `Session.id`（`:281`/`:410`），与 Mac 同源；**未跑兔维斯端到端卡片对账** | **共同映射契约基本可复用**；卡片端到端仍需验证 | 无（代码层同源；端到端未跑） | 跑兔维斯卡片↔原生 id 对账、桌面切走不串的真实端到端 |
| 22 | Mac `--standalone` 无 service.json、无外部凭据 | **Windows 一致**：TUI 32380 + `serve --stdio --port 0`（随机 19071），无 state `service.json`，`/api/info` 无认证 401 | 平台行为一致 | 无 | `--server` 仍未测 |`--server` 已于第四轮测毕（不 fork、不改登记） |
| 23 | Mac 运行时附件用 `files[].uri` | **Windows 运行时也只收 `{uri}`**；OpenAPI `Prompt.FileAttachment`（data/mime/source）与运行时不一致 | **共同接口文档/生成器需修正**：不能按 OpenAPI 附件 schema 生成客户端 | **有**：Mac/Windows 都应按 `{uri}`；若 Mac 代码生成器用了 OpenAPI，需复核 | 修正 OpenAPI 消费/文档；补附件类型 |
| 24 | Mac 运行时 `session.synthetic` 语义未列为首批 | **第四轮更正第二轮记录**：空闲时 `synthetic` **直接进消息列表**（`type:"synthetic"`，缺省 `delivery:"steer"`）**并触发一个真实回合**（随后出现 assistant/idle）；忙时/queue 形态才留在 inbox。自带 `id` 逐字回显，**同 id 重交不同文本返回原始记录、不覆盖、不报错**（消费后仍如此） | 消费端需区分 inbox 与 message；synthetic **不是零成本注释** | **有**：Mac 若打算用 synthetic 写“本地上下文”，要知道它会花一次模型回合；幂等重放则安全 | 已覆盖 `resume:true`：会开新回合并消费 inbox 中的 steer 项，保留 queue 项 |
| 25 | Mac 审批样本 action=`read`（读工具）；工具名到动作名的映射未在 Mac 报告展开 | **Windows shell 工具 action=`shell`**；同一会话设 `bash:ask` 时 shell 工具**无审批直接执行**；`shell:ask` 才出现 pending，资源为 `["cat probe-file.txt"]`，save 为 `["cat *"]` | **平台/工具分支**：权限规则必须按真实 action 名；写错会静默放行 | **有**：Mac 计划若配置授权/测试规则，需按工具名确认 action；不能把 bash/read 混用 | 其他工具（read/edit/write）的 action 名与 save 语义 |
| 26 | Mac 计划：合法跳过＝省略键；必答＝`required:true ∧ when 适用`；`when` 未覆盖就整组 Unsupported | **Windows 2.2.2 全部复现并补全**：6 种字段类型 + `format/minLength/maxLength/pattern/minItems/maxItems/custom/default/options` 逐条实测，违规一律 400 且保持 pending（无部分生效）；`date-time` **不校验**；`"Infinity"` 数值被运行期拒绝（schema 允许）；`options:[]` + required 是**永远无法定案的表单**；`default` **不回填** answer | **共同契约可收口**：`FieldKind` 的 `Unsupported` 集合可显著缩小（number/integer/boolean/multiselect 都能安全支持） | **有**：Mac 任务 1/6 的字段类型分支可直接实现；`external` 需单独的“布尔确认”形态；`options:[]` 要有只读降级分支 | 真实 agent 生成的自定义字段形态（本轮均为原生 create 构造） |
| 27 | Mac：`external` 字段视为 Unsupported、整组只读 | **可以作答**：`{q0:true}` → 204；字符串/数组/对象 → 400 `External form field must be acknowledged` / `Expected Form.Value`；`url` 不校验 | 共同接口：外部题＝确认框，不必整组降级 | **有**：Mac“number/boolean/external 暂记 Unsupported”可放宽为“external→布尔确认；number/integer/boolean→原生类型校验” | 真实 agent 是否会生成 external 题 |
| 28 | Mac：`when` 条件求值未覆盖时不猜 | **`when` 必须引用更早字段**（引用后续/自身 → 创建 400 `Form field condition must reference an earlier field`）→ 可按顺序确定性求值；多条件＝**AND**、大小写敏感、按原生类型比较；`op:"neq"` 在 gate 缺省时判**不成立**（fail-closed）；`hidden` 不豁免必答 | 共同接口：适用集算法可定稿 | **有**：Mac 任务 6 可实现完整适用集求值，不再需要“见 when 就只读” | Mac 2.0.22 是否同样拒绝前向引用（疑版本差异） |
| 29 | Mac：审批 `always` 与 `/api/permission/saved` 未测；“本轮不批准扩大权限” | **完整生命周期已证且可回滚**：always 204 → saved 出现 `psv_*` → 之后同命令 `effect:"allow"` 不产生 pending → `PATCH`/`DELETE saved` 204 → 回到 ask。**但 saved 记的是 `save[]` 的模式串**：真实 shell 请求 `resources:["cat go-probe-always.txt"]` + `save:["cat *"]` → 授权后**任意 `cat *` 命令**（含 `cat OTHER.txt`）直接放行 | **共同契约必须写清**：`always` 是 project 级模式授权，覆盖面大于当次请求 | **有**：为 Mac“首批只放 once/reject”提供硬证据；若后续放 `always`，UI 必须展示 `save` 模式并说明范围 | 真实工具产生的 `save` 形态样本；并发 always |
| 30 | Mac：审批“已被他端定案”未定语义（form 是 409） | **审批二次 reply → 404 `PermissionNotFoundError`**（与 form 的 409 不同）；未知 requestID 也是 404 → “已定案/不存在/会话已删”共用一个码 | **共同契约必须改**：404 不能直接解释成“桌面已答”，必须回读后归因 | **有**：Mac 计划的 409 分支需按工具区分；审批需要“回读判定”而非状态码直判 | 两端真正同时 reply 的竞态（Mac 只测了 form 并发） |
| 31 | Mac：`/api/permission/saved` 的落盘位置与持久性未测 | 测试根内**无独立权限文件**，规则在 `opencode.db` 内；`once`/`reject` **都不写**持久规则 | 共同点：只有 always 会持久化 | 无（首批不放 always） | 重启后规则是否保留（未与 always 组合取样）已证跨重启保留（第五轮受控对照，`logs/ext13_persistence.json`） |
| 32 | Mac：权限模式映射（`ask/按需/永不询问`）未证明 | **agent 自带 `permissions` 规则集就是权限档实体**：`build` 7 条（`*:allow` + `read *.env:ask` + `browser:deny`）、`plan` 9 条（`edit`→**deny**）、`explore` 18 条、subagent `general` 禁 `question/subagent`；**会话规则覆盖 agent 规则；agent 内更具体 resource 覆盖 `*`；未被覆盖的 action（含未知 action 名）一律 allow** | **共同契约需分两轴**：工作模式（agent 规则集）与会话规则覆盖，不能合成一个“权限档”标量 | **有**：Mac“不映射权限档”的决定正确；且证明“只设一条规则”会留下默认放行洞 | 兔维斯现有“询问/按需/永不询问”到 agent 规则集的逐条对照（属范围决定） |
| 33 | Mac：`interrupt` 有一次成功证据；竞态/`resume`/是否清队列未证 | **第五轮补到 n=3 且三轮完全一致**：打断正在跑的工具 → 200 `{interrupted:true}`、`assistant finish:"error"`、`idle outcome:"interrupted"`、active 立刻清空；**queue 项被打断后仍在 inbox（15s 复查未消失），且不会自己开新回合**；`interrupt?resume=true` 与不带 resume **无可观察差异**（12s 窗内无续跑）；空闲时也返回 `{interrupted:true}` → 该字段不是证据。**机制补充**：自然结束的回合**会**自动消费 queue 项（实测 1.87s），被 interrupt 终止的回合**不会** → “旧回合结束→新回合开始”的窗口只存在于自然收尾路径（专门竞态见 §5.9.8） | **共同契约必须改**：控制类操作以 `idle.outcome` + 消息记录为证据，不看 `interrupted` 布尔值；打断后队列状态需如实展示 | **有**：Mac“不承诺精确打断”正确；`resume` 不能写成“暂停/恢复”；文案不能说“停止后队列自动继续” | 交接竞态的定向取样（§5.9.8）；跨端同时消费 queue 的竞态 |
| 34 | Mac：`PATCH .../inbox/{id}` 未闭环；DELETE 幂等已证 | **PATCH 204 且 delivery 真实翻转**（queue↔steer）；非法值 400 `Expected Session.Inbox.Delivery`；**未知 id PATCH → 409 ConflictError，而未知 id DELETE → 204**（幂等语义不一致） | 共同接口：改投递可用；错误码需按端点分支 | **有**：Mac“Steer 只读不放写”可放宽为“queue↔steer 可写，但需按 404/409/204 分支” | 已投递项的 PATCH 行为 |
| 35 | Mac：未记 `session.move`；认为“指定目录新建会话”无原生入口 | 2.2.2 `POST /api/session` **接受 `location.directory`**；`POST .../move {directory}` → **204 且 location 真实改变**；目录不存在 → 400 `Directory does not exist` | 共同接口：目录绑定有原生入口与迁移通道 | **有**：Mac“POST /api/session 没有 location”在 2.2.2 已不成立，跨版本口径需统一 | Mac 2.0.22 是否有 `move`（疑版本差异） |
| 36 | Mac：无“桌面当前打开哪个会话”的原生标识 | **仍无**：`POST .../view {idle:0}` → 204 但 `time.viewed` 变成 `0`、无客户端身份；`session.active` 只覆盖运行中；`/api/experimental/session/{id}/terminal/read` → `{"data":null}`、`.../terminal` → `[]`（只读它自己控制的 pty，读不到用户 TUI 屏幕） | 共同契约不变 | 无（与 Mac 一致：M1 消歧仍需用户显式选择或屏读） | `capabilities.persistentPty` 相关端点完整形态（本期不用） |
| 37 | Mac：附件只有服务端读 `file://` uri；上限/二进制/权限拒绝未测 | **两处更正**：① **`data:<mime>;base64,…` 直接可用**（含 `image/png`，`source:{type:"inline"}`）→ 手机附件不必先落桌面盘；② 合法 PNG 走 `file://` 也 200（前一轮失败是我的夹具非法）；③ **目录 URI 被当文本读入并内联目录清单（200）** → 必须客户端拒绝非文件；④ 4 MiB/12 MiB 文本均 200 全量内联，**未见上限**④ 4 MiB/12 MiB 文本均 200 全量内联（**上限已在第五/六轮定位：每文件 20,971,520 B，无请求级总量上限**）；⑤ 不存在→400 `Unable to read attachment`；UNC→400 `Invalid file URI`；https→400 `Unsupported attachment URI`；非法 PNG→400 `Image could not be decoded`；⑥ `text` 必填（纯附件 400），但 `""`/`"   "` 可过 | **共同契约必须改**：附件有 `file://` 与 `data:` 两条通道；`file://` 通道要做 isFile 校验；内联 base64 会让单条消息读取体积暴涨，需计入读预算 | **有**：Mac 任务 7 的 canonicalize 约束只适用 `file://` 通道；`data:` 通道需另行定策（是否允许、上限、4 MiB 读预算） | 真实上限（>12 MiB）、Windows 读权限被拒场景、兔维斯 `session_attachment` 落盘 ↔ 两通道端到端衔接上限与 ACL 已证（20,971,520 B/文件；ACL 拒绝与文件不存在同错）；**仅剩**兔维斯 `session_attachment` 落盘 ↔ 两通道端到端衔接（产品侧，未做） |
| 38 | Mac：`/api/event` 类型清单只有片段，无缺口检测机制 | 事件 `type` 在 JSON 负载内（**无 `event:` 行**），心跳 `: heartbeat`（≈10s），无 `retry:`；实测 15 个类型（含 `permission.asked/replied`）；**`durable{aggregateID,seq,version}` 只挂在 `session.*`**，`form.*`/`permission.*`/`server.connected` 没有 seq；seq 每会话从 1 单调递增且**跨连接连续**；`Last-Event-ID` **不重放**；`types=` 单值可建流（过滤未证）、重复参数 400；`session.execution.*` 等**没有 `location`** | **共同契约需补**：缺口检测只能对 `session.*` 用 seq；form/permission 必须轮询/回读；事件归属按 `data.sessionID` 键 | **有**：Mac 任务 4 的“SSE 提示 + 分页兜底”成立，但需按“哪些类型有 seq”分支，且不能按 location 归属 | Mac 2.0.22 的事件类型与 `durable` 形态对照（疑版本差异） |
| 39 | Mac：`--server` 未测；`--standalone` 无凭据 |`--server` 未测（→ 第四轮已测）；`--standalone` 无凭据 | **`--server <url>` 不 fork `serve --service`、不写 service.json、不改服务身份**（只是客户端）；**手动 `opencode serve --port …` 监听正常、用 `OPENCODE_SERVER_PASSWORD` 环境变量作 Basic 密码（200），但完全不写任何登记文件**，且 **`/openapi.json` 也要认证** | **共同契约需补边界申报**：自动发现只对“默认后台 service”成立；`serve`/`--standalone` 需用户手交 URL+密码 | 无（首批不做）；影响“支持边界”文案 | 若将来支持手交 URL：重定向/代理策略与凭据输入 UI |
| 40 | Mac：`agent`/`model` 写入未测 | **`POST .../agent`、`POST .../model` 对不存在的值也返回 204**（写坏后 prompt 仍 200，但回合 `idle outcome:"failed"`，`model-switched` 记录留着非法值）；`fork` 同样不校验并继承非法模型；hidden agent（`compaction/title/summary`）与 subagent 都可被切换 | **共同契约必须改**：控制类写 204 ≠ 可用；需用 `GET /api/agent`、`GET /api/model` 白名单预校验并读回复核 | **有**：Mac 任务 1 的能力判定要把“可写”与“值有效”分开；M9 候选值需过滤 hidden | `variants` 与 `session.model.variant` 的实际生效（本轮只见 `variant:"default"`） |
| 41 | Mac：`idle.outcome` 记为 `succeeded`/`interrupted` | **新增第三种终态 `failed`**（配 `session.execution.failed{error:{type:"provider.free-limit",…}}`）；另有 `agent-switched`/`model-switched`/`session.renamed` 等正式消息与事件 | **共同契约必须补**：终态枚举至少 3 值，失败原因可从事件直接取 | **有**：Mac 投影若只映射两种 outcome 会把 `failed` 误判 | Mac 2.0.22 是否也有 `failed`（待确认） |
| 42 | Mac：路径语义只记“realpath 归一” | Windows 更乱：`POST /api/session` 的相对路径 `project` 与**小写盘符 `e:\…` → HTTP 500 且空 body（非 JSON）**；尾 `\`、正斜杠在 create 与 `location[directory]` 查询都归一；但小写盘符下 `/api/session` 命中 4 条而 `/api/form`、`/api/model` → **404**——同一非法路径在不同端点结果不同 | **共同契约必须改**：客户端必须消费服务端返回的 canonical 路径；HTTP 层要能处理“500 空 body”，不能假设永远是 JSON 错误体 | **有**：Mac 任务 3 的超时/错误分类需加“非 JSON 响应”分支 | Mac 对应的大小写/软链接变体（Mac 报告已标未测） |
| 43 | Mac 总需求 M5：要求“精确操作目标回合；不因按键含义变化影响新回合”，并把“旧回合结束/新回合开始竞态”列为 P0 待证 | **该目标在 OpenCode 原生接口上不可达成（n=3）**：`interrupt` 只有 `sessionID`（+`resume`），**没有任何回合/消息标识**；queue 项在同一条执行链内被接续消费（两轮之间**没有 idle 边界**，实测记录里只有 1 个 idle），所以不存在可安全插入的空档；等 turn 1 回答后再打断 → **turn 2 被杀、无产出**，且 turn 2 的 user 消息永久留在记录里（后跟空 `assistant[error]` + `idle:"interrupted"`） | **共同契约必须改**：M5 不能承诺“只停你选的那条”；打断前必须重读“当前执行到哪条”，打断后必须如实显示“排队的这条已发出但无回答” | **有**：Mac 计划的 M5 相关文案与验收标准需按“会话级停止”而非“回合级停止”改写；这是本轮唯一直接推翻既有需求目标的实测 | 若要“回合级”控制，需要 OpenCode 侧新增按 turn/message 定位的接口（属上游能力，不在本探测范围） |

---

## 8. 代码阻断 / 环境阻断 / 未测项

### 8.1 代码/交付阻断

- 无“Windows 产品代码”可评（本轮不实施产品代码）。
- 四份 Mac 设计/计划/报告已由用户补充并已读；仍缺 Mac 的机器可读 `results.json`/schema 片段，且 Mac 基线 2.0.22 与 Windows 2.2.0/2.2.2 不同，因此**完整字段级 diff 仍不能下结论**；只能按报告文字逐一对照。
- issue #188 未拉取（无 remote、无网络访问）。

### 8.2 环境阻断

1. **free 模型限额**：`big-pickle` 与 `deepseek-v4.1-flash-free` 均 `provider.free-limit` HTTP 429（retryAfter≈21.4h）；free 模型仍受限。**真实回合已由用户 OpenCode Go 套餐补齐（§5.7）**，不再列为阻塞。
2. **用户授权 OpenCode Go**：用户在 2026-10-30 重新打开 TUI 并明确授权使用套餐；测试只新建独立会话、使用测试项目，未复制凭据、未读取用户当前会话；测试会话已 `DELETE` 204。**当前无凭据阻塞**。
3. **自动更新/共享二进制**：第一轮 W3 重启窗口将 2.2.0 更新为 2.2.2，并伴随用户原有服务代际更替；第二轮设置 `OPENCODE_DISABLE_AUTOUPDATE=1` 后日志确认 `update check skipped`，2.2.2 未再变化。第一轮副作用仍是既成事实。
4. **无屏面证据**：本轮结论全部来自进程/文件/HTTP/SSE，没有屏读结论；不伪造屏形。OpenCode Go 回合也没有用屏读，全部以消息/tool/permission 记录为准。

### 8.3 未测项（第四轮后更新）

第四轮已把这些原列为“未测”的项做完，从未测清单移出：表单字段类型全矩阵与 `format/minLength/pattern/minItems/maxItems/custom/default`、`always` + `/api/permission/saved`（含 PATCH/DELETE 回滚）、`--server` 与手动 `serve` 形态、`PATCH .../inbox/{id}` 改投递、`session.synthetic` 的 `resume`、超大历史与并发写入的分页、SSE 类型清单与 `Last-Event-ID`、附件的二进制/大小/目录/`data:` 形态、M5 打断与队列跨打断、M9 agent↔权限规则映射、`session.move`、`agent`/`model` 写入校验性。

**仍未测**：

1. **真实回合竞态只有 n=1**：打断竞态、`resume` 续跑、queue 跨打断都只有单次样本；按纪律不能当作验收通过，需 ≥3 次取样。1. ~~真实回合竞态只有 n=1~~ → **第五轮已补到 n=3（三轮一致），并新增迟到打断 n=3**；仍不构成产品验收。
2. **三端/多客户端同时竞答**（审批与 form 都只测过两端）；“请求结束 ≠ 本端答案获胜”的更复杂取消竞速。
3. **删除带 pending 的会话后该 pending 的归宿**：本轮全局列表在同窗仍返回 2 条，但那 2 条属于另一个仍存在的会话，因此**既不能判“残留”也不能判“已清理”**，需一次专门对照。
4. **`GET /api/permission/saved` 不带 `projectID` 是否聚合全部项目**：清理后取到空数组，样本不足以判定。
5. **always 之后重启是否保留规则**：未与重启组合取样（且本轮纪律不重启用户服务）。
6. **`/api/event` 的 `types=`/`location[directory]=` 是否真的收窄推送**：都能建流，过滤效果未证。
7. **`options:[]` 这类不可定案表单、`external` 题在真实 agent 生成的 `frm_` 中是否出现**：本轮全部用原生 `POST .../form` 构造；真实模型（free-limit）仍未复现原生 question 工具。
8. **附件真实上限**（>12 MiB）、Windows 读权限被拒（ACL 拒绝）下的错误形态、以及 `data:` 通道在兔维斯既有 `session_attachment` 落盘链路上的产品取舍。
9. **兔维斯卡片 ↔ 原生 session id 端到端对账**、桌面切走前台的真实端到端：Windows 侧只有代码层 `session_v2.id` 同源证据 + 两 TUI 共享 service。
10. **真实手机/隧道链路分段耗时**：本轮全部 127.0.0.1 直连，没有任何远程时延证据，不能用于体验承诺。
11. **屏读**：本轮不依赖屏读，也没有屏读证据；`/api/experimental/.../terminal/read` 只读它自己控制的 pty。
12. **macOS 2.0.22 与 Windows 2.2.x 的逐字段 schema 对照**：Mac 机器可读 `results.json`/schema 片段仍未提供（§8.1）。
13. `model.variant` 的实际生效（只见 `variant:"default"`）、`compaction`、`revert/*`、`instructions/entries`、`environment`、`session/generate`、`skill`、`voice` 等端点（均不属首批范围）。

**第五轮又把这些项做完**（详见 §5.9）：`always` 的重启后持久性与落盘位置、`saved` 不带 `projectID` 的作用域、孤儿 pending 与会话删除/重启的对照、`/api/event` 的 `types=`（真实生效）与 `location=`（不收窄）、三端并发 form 与审批（含输掉的 always 不留规则）、cancel↔reply 竞速、附件 20 MiB 精确上限与 `data:` 同限、ACL 拒绝读取、已投递 inbox 项的 PATCH 409/DELETE 204、二进制 MIME 保真、真实回合从 n=1 提到 n=3、以及交接竞态的决定性证据（§5.9.8：打断会杀新回合）。

**仍未测**（截至第五轮结束）：

1. **兔维斯卡片 ↔ 原生会话的端到端对账**：需要真正运行产品，会写真实 `~/.tuvis/tuvis.db`；按 AGENTS.md 采集域纪律必须先把 `TUVIS_HOME` 指到影子目录再做。**属需要用户批准的动作，本轮未执行**。
2. **真实手机/隧道链路分段耗时**：本轮全部 127.0.0.1 直连，不能用于远程体验承诺。
3. `always` 的 glob 语法边界（`**`、`?`、大小写敏感性）与跨 project 的规则覆盖顺序。
4. 20 MiB 上限是否可通过 `opencode.json` / `PATCH /api/experimental/config` 调整（本轮未改配置）。
5. `application/octet-stream` 类附件在各 Go 模型上的可接受性（协议层能送 ≠ 模型能吃）。
6. 多端（桌面 + 手机）同时消费/撤回同一 queue 项的竞态。
7. `opencode.db` 里的 saved 规则在**版本升级**后的兼容性（本轮只测同版本重启）。
8. **三端以上**（≥4 客户端）同时竞答、以及真正同毫秒的取消竞速（本轮三端已做，形态稳定）。
9. macOS 2.0.22 与 Windows 2.2.x 的逐字段契约对照：本轮新增的差异（134 vs 116 路径、`idle failed` 终态、`when` 前向引用拒绝、`session.move`、`synthetic` 会开回合、事件 `types=` 生效、queue 同链消费）**疑为版本差异而非平台差异**，缺 Mac 机器可读 `results.json`/schema 片段无法定案。
10. 屏读相关：`/api/experimental/session/{id}/terminal*` 与 `capabilities.persistentPty` 的完整能力面（本期不依赖屏读，未深挖）。

---

## 9. 结论（A/B/C）

### A. 可以沿用 Mac 方案，仅需平台实现

- HTTP Basic（`opencode` 用户名）与 `/api/info` 基本形状；两端一致。
- 状态目录运行登记 + `id/url/pid/password` 字段思路；两端都是 state+config 两类文件（ACL 不同）。
- 会话列表/详情/消息分页；prompt；inbox queue 与未消费撤回；与 Mac 报告 M2/M3/M4 的主体路径一致。
- form 创建/查询/答复/取消与三态；permission 求值/列表/详情/once/reject；**required/when/hidden/空串/未知 key/类型/混合规则与 Mac 任务 0 逐项一致（string 范围内）**。
- SSE 事件流（含 heartbeat、非 HOME location、工具/步骤/执行事件）；**断流重连不重放、游标分页（标量 `cursor` + 空页判停 + limit≤200）与 cursor+order 400 与 Mac 一致**。
- `fs.read` 的相对/绝对路径读取（Windows 用 canonical 绝对路径）。
- **prompt 附件运行时以 `{uri}` 为主形态**（`file://` 三斜杠变体与 `data:` 内联都可），OpenAPI 的 `Prompt.FileAttachment`（data/mime/source）仍被运行期拒绝；**裸 Windows 路径 400**（第四轮补：合法 PNG、4/12 MiB 文本、`data:image/png` 均 200）。
- **表单读取/整组提交可推广到全部字段类型**：`string/number/integer/boolean/multiselect/external` 与 `required/hidden/when/format/minLength/maxLength/pattern/options/custom/minItems/maxItems` 都有确定的服务端校验与错误 message；违规 400 且保持 pending（**无部分生效**），修正后整组重交 204；30 题一次提交、2 万字符、`\r\n`/emoji 原样入库。
- **inbox 项的 delivery 可用 `PATCH` 真实翻转**（queue↔steer），`DELETE` 幂等（未知/重复都 204）；`steer` 未消费项会被下一回合开头消费，`queue` 项需要回合才消费。
- **消息强关联**：steer 响应 id = 消息列表 id；queue 响应 id = inbox id；同正文两次两个不同 id 均入库（第四轮补：`GET .../message/{id}` 可直接核验自带 id 是否入库）。
- **`session.synthetic` 与 `prompt` 的调用方自带 `msg_` id 幂等**：同 id 重交不同文本返回原始记录、不覆盖、不报错（消费后仍如此）→ “写后丢响应可以安全重放同 id”在协议层有依据（产品仍按纪律只读核对，不自动重发）。
- **只读取证审批的新方法**：`POST /api/session/{id}/permission` 在会话规则命中 `ask` 时直接创建 pending（2ms，无需模型回合），`GET .../permission`/`{requestID}` 可读，reply 的 once/always/reject 与 saved 规则可完整验证与回滚 → Mac/Windows 的审批回归都能摆脱“必须烧一次模型”的约束。
- **`session.move` 提供目录迁移原生入口**；`GET .../message/{messageID}` 可定向核验单条消息（未知 404 `MessageNotFoundError`）；`GET /api/project` 暴露 `canonical`，是路径身份的权威来源。
- 会话级作用域：同目录双会话、另一会话 view 后仍命中显式 sessionID；**第二 TUI 加入后共享同一 service id/pid/port**。
- **`--standalone` 与 Mac 一致**：无 state service.json、私有 `serve --stdio --port 0` 随机端口、无认证 401。
- **OpenCode Go 真实回合**：`deepseek-v4.1-flash` 调用 shell 工具读取测试文件并返回完整文本；`shell:ask` 真实 once 204 后工具执行、reject 204 后工具 `aborted: The user declined this tool call`；真实 once/reject 闭环成立。

### B. 必须改变共同设计或契约（有实测证据）

1. **location 必须逐请求显式传递**；无参数默认 HOME，会漏掉项目 pending/session/fs。
2. **路径必须用服务返回的 canonical 绝对路径**；盘符小写会产生不同 projectID；尾斜杠不匹配；`/api/fs/read/*` 与 `/api/location` 不接受 file URI。**prompt 附件是另一条路径**：运行时接受 `file:///`（含空格），裸 Windows/正斜杠路径 400；不要把 fs.read 的结论套到附件。
3. **不要假设重启轮换密码**：Windows 2.2.2 **3 次固定版本重启**均为 id/PID 变、端口不变、password hash 不变（旧密码 200）；不能把 Mac 2.0.22 的轮换当跨平台不变量。Windows 的 service 代际键应是 id/PID，不是密码变化。
4. **不要假设 form/permission 持久**：重启后 pending/answered/cancelled form 与 pending permission 全部丢失；session/message 保留。
5. **Windows 默认端口固定 28894**，改端口写 config `service.json`；这是**探针隔离**要求。按 Mac 专项设计，产品连接用户已有服务，不自动 service set/start/restart；不要把它写成产品应改用户端口。
6. **Windows shell 是 Git Bash**，不是 cmd/PowerShell；命令/路径/引号需平台分支。
7. **凭据 ACL**：OpenCode 未设置保护 DACL；默认用户目录已有其他本地/域 SID 可读；自定义数据目录（如 E: 测试根）可能继承 `Authenticated Users:Modify`。Windows 产品需显式收紧；Mac 的 0600 假设不可移植。
8. **版本/更新器不是隔离面**：XDG 只隔离目录，不隔离共享 exe/自动更新器；第一轮 2.2.0→2.2.2 自动更新并伴随用户服务代际重启；第二轮 `OPENCODE_DISABLE_AUTOUPDATE=1` 已实测可跳过检查。Windows 探测/产品必须 pin 版本并禁用自动更新。
9. **`POST /api/session` 的 location 是平台/版本分支**：Mac 2.0.22 报告无 location；Windows 2.2.x 接受 `location:{directory}`。不要把 Mac 的“指定目录新建会话不可用”当作跨平台结论，也不要反推 Mac 支持。
10. **OpenAPI 附件 schema 与运行时不一致**：OpenAPI `Prompt.FileAttachment` 要 `data/mime/source`，Windows 运行时实际只收 `{uri}`（`data/mime/source` 返回 `Missing key files[0].uri`）。共同客户端/生成器必须按运行时 `{uri}`，不能按 OpenAPI schema 生成附件体；Mac 任务 0 的 `{uri}` 结论是对的。
11. **metadata 跨平台不一致**：Mac 任务 0 说投递后消息记录没有 metadata；Windows 2.2.2 消息记录**保留** metadata。Confirmed 必须用原生 message id，不能依赖 metadata；消费端需容忍两端 metadata 差异。
12. **权限 action 名必须按真实工具名**：Windows shell 工具的 action 是 **`shell`**，不是 `bash`；设 `bash:ask` 时 shell 工具**没有审批、直接执行**，设 `shell:ask` 才出现 pending。资源形状为 `resources:["cat probe-file.txt"]`、`save:["cat *"]`。Mac 计划/产品若按工具名配置授权规则，必须确认 `shell`（以及 read/edit/write 等）而不要用猜测名；写错会静默放行。
13. **`always` 的授权范围是 `save[]` 的模式串，且作用域是整个 project**（`psv_*.projectID`），不是本次请求的 resource，也不是会话级：真实回合中请求 `cat go-probe-always.txt`（`save:["cat *"]`）被 always 后，`cat OTHER.txt` 直接 `effect:"allow"`。→ 共同设计若放 `always`，UI 必须显示模式串本身并说明“该项目内所有匹配命令”；`once/reject` 都不写持久规则（已证）。规则可用 `PATCH`/`DELETE /api/permission/saved/{id}` 完整回滚。
14. **“已定案”的错误码两端不同**：form 是 `409 FormAlreadySettledError`，审批二次 reply 是 `404 PermissionNotFoundError`（与“请求不存在/会话已删”同码）。→ 适配层要按端点分支，审批必须“回读后归因”，不能把 404 直译成“桌面已答”。
15. **`interrupted` 布尔不是证据**：空闲、无任何回合时也返回 `{interrupted:true}`；`interrupt?resume=true` 与不带 resume 的终态一致（未观察到续跑）。→ 运行控制的判定一律以 `idle.outcome` + 消息记录为准。
16. **回合终态至少三值**：`idle.outcome ∈ {succeeded, interrupted, **failed**}`，`failed` 配 `session.execution.failed{error:{type,…}}`。Mac 只记了前两种 → 投影需要补失败分支并可直接从事件取原因。
17. **游标分页只认标量形态**：`?cursor=<base64 token>`（token 内容 `{id,order,direction}`）且**不能同时传 `order`**；`cursor[previous]`/`cursor[next]` deepObject 被**静默忽略**并返回默认页（不报错）；非法/不存在锚点也返回 200；只能以 `data.length===0` 判停；`limit` 硬上限 200；`types=` 过滤不生效。→ Mac 计划任务 3/4 的实现细节要按此定稿并写负例测试。
18. **附件有两条通道，且 `file://` 通道不校验是否为文件**：`data:<mime>;base64,…`（含 `image/png`）被直接接受并内联（`source.type:"inline"`），`file://` 指向**目录**时返回 200 并把**目录清单**当文本内联。→ 共同契约需（a）新增 `data:` 通道的产品决定（手机端是否允许、体积上限）；（b）`file://` 通道强制 isFile 校验；（c）把内联 base64 计入单条消息读取体积预算（12 MiB 文本→约 16 MiB base64 常驻消息记录）。
19. **`agent`/`model` 写入不校验值**：非法 agent/模型名都返回 204 并真的写进会话，随后回合 `outcome:"failed"`；`fork` 同样不校验并继承非法值；hidden agent 也可切换。→ “可写”与“值有效”必须分成两个能力位；候选值要按 `GET /api/agent`、`GET /api/model` 白名单过滤。
20. **agent 规则集就是权限档实体**（`build` 7 条 / `plan` 9 条 / `explore` 18 条 / subagent 更严），且**未被规则覆盖的 action（含未知名）默认 allow**；会话规则覆盖 agent 规则、更具体 resource 覆盖 `*`。→ 共同设计不能把“权限档”建模成单值标量，也不能假设设一条规则就能收紧（写错 action 名＝全放行）。
21. **`when` 只能引用更早字段 ⇒ 适用集可顺序确定性求值**（前向/自引用在创建阶段就 400）；多条件 AND、大小写敏感、`neq` 在 gate 缺省时 fail-closed；`default` 不回填；`options:[]`+required 是不可定案表单；`external` 用布尔 `true` 作答。→ Mac 计划里“遇 `when`/`external`/number/boolean 一律 Unsupported”的降级面可以显著收窄，但必须新增“不可定案表单”的只读分支与“default 不回填”的展示口径。
22. **事件缺口检测只对 `session.*` 可用**：`durable{aggregateID,seq,version}` 只挂在 `session.*` 上，`form.*`/`permission.*`/`server.connected` 没有 seq；`Last-Event-ID` 不重放但 seq 跨连接连续；部分事件没有 `location`（要按 `data.sessionID` 归属）。→ 接收链需“有 seq 的类型做缺口检测 + 无 seq 的类型靠回读/轮询”两套。
23. **自动发现只适用于默认后台 service**：手动 `opencode serve` 完全不写登记文件（凭据只在启动它的环境变量里），`--standalone` 同样不写，`--server <url>` 只是客户端不改登记；且 2.2.2 上 `/openapi.json` 需要认证。→ “支持边界”文案要明确写成“默认启动形态”，其余形态需要用户手交 URL+密码（属另外的范围决定）。
24. **Windows 会返回 HTTP 500 且 body 为空（非 JSON）**：`POST /api/session` 传相对路径或小写盘符即触发。→ 传输层必须能处理“无 JSON 错误体”的响应，不能假设错误永远是 `{_tag,message}`；Mac 侧也建议加同一分支（版本/平台待确认）。
25. **M5“精确打断”在 OpenCode 原生接口上不可达成（n=3 决定性）**：`interrupt` 只有 `sessionID`（+`resume`），**没有任何回合/消息标识**，它作用于“该会话当前正在跑的那条执行”。queue 项在同一条执行链内被接续消费（两轮之间**没有 idle 边界**，记录里只有 1 个 idle），因此不存在“旧回合已结束、新回合尚未开始”的可插入安全空档。实测“等 turn 1 答完再发打断”→ **turn 2 被杀且无产出**，其 user 消息永久留在记录里（后跟空 `assistant[error]` + `idle:"interrupted"`）。→ 共同契约必须把打断定义为**会话级停止**：文案写“停止当前执行（可能是刚排队进来的那一条）”，发打断前重读“当前执行到哪条”，打断后如实显示“排队的这条已发出但没有回答”。总需求 M5 的“精确操作目标回合、不误操作新回合”在现有接口下**无法满足**。
26. **打断与队列的关系（n=3 一致）**：回合被 `interrupt` 终止后 queue 项不会被自动消费，也不会自己开新回合；自然结束的回合会自动消费 queue 项（实测 1.87s）。`interrupt?resume=true` 与不带 resume 无可观察差异（12s 窗内无续跑）→ 不能对用户承诺“暂停/恢复”。
27. **附件上限精确 20,971,520 B（20 MiB）**，`file://` 与 `data:` 两条通道同限；prompt 响应会把内联 base64 整个回传（16 MiB → 22.4 MB）并常驻消息记录 → 固定读预算必须按“附件字节 ×1.33”计价。MIME 由服务端内容嗅探、**不按扩展名**（`.zip`→`application/octet-stream`）；非图像字节流 base64 逐字无损；只有图像做解码校验（损坏图像 400）。ACL 拒绝读取与文件不存在返回同一句 400。
28. **真实 agent 的原生 question 表单不带 `required`**（实测 `string(+options)` + `multiselect(+options)`，与 Mac 2.0.22 同型）→ “整组必答”只能由兔维斯前端强制，服务端不会替用户把关。
29. **孤儿 pending**：删除会话不会清掉它的 pending（reply 变 404 SessionNotFoundError、全局列表继续计它），只有服务重启才清掉，且它从不落盘；`GET /api/permission/saved` 不带 `projectID` 返回空数组（不聚合）→ 全局待处理数量不能直显，必须按已绑定 sessionID 过滤。
30. **`always` 跨重启仍生效**（存于 `opencode.db`），撤销只能靠 `DELETE /api/permission/saved/{id}`；三端并发下**输掉的 `always` 不会留下持久规则**（实测 `[204,404,404]` 且 saved 无新增）。

### C. 尚未验证，不能判断

- **M5 interrupt 的旧回合结束/新回合开始竞态**：仅得 idle `false` 与 prompt 后立即 `true`，不是完整竞态。
- **M9 权限模式映射**：agent 切换 204 已验证；现有“询问/按需/永不询问”档到会话规则集的语义映射未测。
- **兔维斯卡片 ↔ 原生 session id 的端到端对账与桌面切走真实端到端**：Windows 只做代码层 `session_v2.id` 映射 + 两 TUI 共享 service；第四轮又补了“指定 session 写入不串”“`view` 不产生前台指针”，但**没有跑过兔维斯进程**。
- **真实回合类结论样本数 n=1**（打断竞态、`resume` 语义、queue 跨打断、always 真实回合）：形态已证实，**稳定性未证**。
- **三端/多客户端同时竞答**，以及“删除带 pending 的会话后 pending 的归宿”（本轮证据两可，见 §8.3.3）。
- `always` 规则的**重启后持久性**、`GET /api/permission/saved` 不带 projectID 的聚合语义。
- 真实 agent 生成的 `frm_` 是否会出现 `external`/`options:[]` 这类形态（本轮全部用原生 create 构造；free 模型仍受 free-limit 限制）。
- 附件**真实上限**（>12 MiB）与 Windows ACL 拒绝读取的错误形态。
- `/api/event` 的 `types=`/`location[directory]=` 是否真的收窄推送（能建流，未证过滤）。
- 旧 SSE/HTTP 连接跨服务代际的混流（第四轮补证：`Last-Event-ID` 不重放、超大历史可分页、翻页并发不丢）。
- macOS 2.0.22 与 Windows 2.2.x 的完整契约等价性（Mac 机器 `results.json`/schema 片段仍未提供；本轮多处差异疑为版本差异而非平台差异）。
- 屏读/视觉选目标行为（本轮不依赖屏读，也没有屏读证据）。
- 真实手机/隧道链路分段耗时（本轮全部 127.0.0.1 直连）。
- 自动更新与用户服务重启的精确因果链（自动更新器 vs service stop）。

### 8.4 第二轮补测执行结果与剩余项

> 第二轮已按“只杀本实例 service PID、TUI 自动重启”的方式完成 3 次重启，**未调用 `service stop/restart`**；设置 `OPENCODE_DISABLE_AUTOUPDATE=1` 后日志确认 `update check skipped`。以下 P0 已在 2.2.2 上完成，不再列为待测。

| 状态 | 项目 | 结果 |
| --- | --- | --- |
| 已完成 | Form required/when/hidden/空串/未知 key/类型/混合 | **与 Mac 任务 0 逐项一致**（§5.6.1） |
| 已完成 | 调用方 `msg_` id 强关联 | steer 响应=消息 id；queue 响应=inbox id；同文两次不同 id；**Windows 消息记录保留 metadata** |
| 已完成 | 两 TUI 同目录共享 service | 第二 TUI 7364 加入后 service id/pid 不变；代码层卡片 id=`session_v2.id`；端到端卡片对账未跑 |
| 已完成 | 3 次固定 2.2.2 重启 | id/PID 变、端口不变、**password hash 不变**、旧密码 200；TUI 自动重启 |
| 已完成 | prompt 附件 URI | `{uri:file:///...}` 200；裸/正斜杠路径 400；OpenAPI data/mime/source 400；与 Mac `{uri}` 一致 |
| 已完成 | SSE 重连/分页 | 重连不重放；cursor-only 5 条去重；cursor+order 400 |
| 已完成 | `--standalone` | 无 service.json、私有 stdio 随机端口、无认证 401 |
| 已完成 | M9 agent / M5 单次 interrupt | agent 切换 204；idle interrupt false；prompt 后立即 interrupt true（非完整竞态） |
| 已完成 | OpenCode Go 真实工具/完整回答 | `deepseek-v4.1-flash` 调用 shell；once 204 工具执行并返回 marker；reject 204 工具 `aborted`；最终文本完整；action=`shell` |
| 剩余 | M5 旧回合/新回合竞态；M9 权限模式映射 | **第四轮已完成**（§5.8.7） |
| 剩余 | `--server`；always/saved；queue busy/steer 残留 | **第四轮已完成**（§5.8.8 / §5.8.2 / §5.8.7） |
| 剩余 | 其他 form 字段类型/附件二进制/卡片端到端/Mac 机器 schema diff | 字段类型与附件已在第四轮完成（§5.8.1/§5.8.4）；**卡片端到端与 Mac 机器 schema 仍缺** |

### 8.5 第四轮扩展项执行结果（2026-10-30）

用户要求“剩余扩展项也测一下”，本轮把可扩展项全部跑完。执行方式与结果：

| 通道 | 环境 | 覆盖 |
| --- | --- | --- |
| **无模型隔离实例** | 新根 `oc-probe-ext-20261030T0449`，端口 28933，`OPENCODE_DISABLE_AUTOUPDATE=1`，`debug paths` 逐项确认隔离 | 表单矩阵 62 例、审批 always/saved/PATCH/DELETE + 规则评估、synthetic/inbox PATCH/move/view/command/compact、附件 15 变体、分页游标 4 组协议 + 260 条超大历史、SSE 15 类型 + seq/重放、agent/model/config/project/location 只读面、路径变体、认证矩阵、`--server` 与手动 `serve` |
| **用户 Go 服务（真实回合）** | TUI 15476 / service 41996 / `127.0.0.1:28894`，独立测试项目 + 6 个临时会话（**n=1**） | always 真实授权与覆盖面、打断真实工具回合、queue 跨打断、`interrupt?resume=`、结束竞态连续打断、agent↔权限规则映射、非法 model 的真实失败形态 |

关键产出（详见 §5.8 与 §7 行 26–42）：

1. **`always` 保存的是 `save[]` 模式串**，真实 shell 请求 `cat <file>` + `save:["cat *"]` → 授权后任意 `cat *` 直接放行（安全性最高的一条）。
2. **`POST /api/session/{id}/permission` 可直接创建 pending**（需会话规则命中 ask）→ 审批/权限规则可在**不消耗模型回合**的条件下取证，这是本轮方法论层面最大的收益。
3. **审批二次 reply 是 404 而不是 409**；`interrupted:true` 在空闲时也返回 → 控制与审批的成功判定都必须回读。
4. **游标分页的正确形态是标量 `cursor=<token>` 且不带 `order`**；deepObject `cursor[...]` 被静默忽略并返回默认页（假成功）。260 条历史两页覆盖全量。
5. **`data:` URI 附件（含 image/png）可直接上送**，修正第一轮“只有服务端读 uri”的结论；同时 **目录 URI 会被当文本内联**，`file://` 通道必须做 isFile 校验。
6. **agent 自带权限规则集就是权限档实体**；会话规则覆盖 agent 规则；未被覆盖的 action（含未知名）默认 allow。
7. **`agent`/`model` 写入不校验值**（非法值也 204，回合以 `idle.outcome:"failed"` 失败）→ 新增第三终态 `failed`。
8. 手动 `serve` 与 `--standalone` 同样**不写登记文件**；`--server` 只是客户端不改登记；托管 service 的 `/openapi.json` 也需认证。

**本报告不构成 Windows 全链验收，也不构成 G1 或双平台产品验收通过。**

---

## 10. 副作用、清理与复核

### 10.1 必须上报的副作用（优先主 Agent review）

- 用户原有 OpenCode 服务在 2026-10-30 09:36:48（UTC+8）前后由 PID 1348（2026-10-29 11:13 启动）变为 TUI 17648 / service 31812，端口仍 28894，版本 2.2.2；本轮**没有主动执行用户服务 stop**，但时间线与共享 exe 自动更新/隔离服务重启重叠。
- **第一轮现场复核（2026-10-30 10:41 UTC+8）**：用户服务 `31812` 仍在 `127.0.0.1:28894` 监听（2.2.2）；其父 TUI `17648` 已退出，当时是**孤儿 service**。
- **第二轮清理后复核（2026-10-30 11:20 UTC+8）**：系统曾无 `opencode.exe` 进程，`28894/28932/19071` 均无监听；用户 `31812` 也在清理窗口退出。第二轮清理只对测试 cmd `44168` / `33228` 树执行 `taskkill /T`，**没有直接指定 31812**；但无法证明 31812 为何退出（可能与其父 TUI 早已退出/作业对象有关）。
- **用户重新打开后（2026-10-30 11:32 UTC+8）**：TUI `15476` / service `41996` / `127.0.0.1:28894` / 2.2.2 正常运行；OpenCode Go 真实回合就是在这个服务上完成的。测试会话已删除，未使用用户当前会话；用户 TUI/service 保持运行，未再杀。
- **第四轮（扩展项）复核**：全程**没有**对用户服务执行 `service stop/start/restart`，只在自己的临时会话上写；`cleanup/cleanup4.json` 记录用户 state `service.json` 的 `mtime=2026-10-30T03:32:50Z`（= 用户 11:32 重开时刻，本轮未改）、`url=127.0.0.1:28894`、`pid=41996`、密码长度 43 不变；`Get-NetTCPConnection` 确认 28894 仍由 41996 监听，`Get-Process opencode` 仍是 15476/41996 两个进程。
- **第四轮唯一的用户服务写入**：在用户服务上创建 6 个临时会话（独立项目目录）并逐一 `DELETE` 204；一次真实 `always` 写入 `psv_*` 持久规则，随后 `DELETE` 204，`/api/permission/saved?projectID=` 回到空数组（与测试前 `saved-before=[]` 一致）。用户自己的会话、配置、模型/agent 选择未被改动。
- **第四轮测试进程清理**：`taskkill /T` 只作用于本轮的 cmd `43956`（隔离 TUI）与 `28568`（`--server` TUI）；隔离 service `23244`（28933）在父进程被杀后**成为孤儿并继续监听**，经“命令行为 `serve --service` 且持有 28933”双重校验后单独 `taskkill /PID 23244 /F`，端口释放。手动 `serve`（pid 21832，端口 28934）也只杀自己启动的 PID。记录：`cleanup/cleanup4_process.json`、`cleanup/cleanup4b_process.json`。
- 共享 exe 于 09:36:24 从 2.2.0（253,303,688B）变为 2.2.2（254,943,112B）；不是本轮主动 upgrade。第二轮 `OPENCODE_DISABLE_AUTOUPDATE=1` 日志确认 `update check skipped`，2.2.2 未再变化；**第四轮全程带该变量，版本保持 2.2.2**（`/api/info.version` 复核）。
- 已停止一切 service 控制，未回滚、未降级、未再启动用户服务。
- 建议主 Agent 先确认用户服务现状与版本策略，再安排 Windows 侧后续；不要在未 pin 版本的环境继续 service stop/restart 探测。

### 10.2 清理结果

- 清理记录：`cleanup/cleanup.json`、`cleanup/cleanup.txt`。
- 已只终止**本轮隔离 TUI 树**（cmd 13544 → opencode 9836 → service 46852），`taskkill /PID 13544 /T /F` 成功；28931 无监听、无测试进程。
- 测试根 `E:\LLMproject\oc-probe-20261030T0126` 已删除（`exists=false`）。
- 第一轮清理时用户 28894 仍在（OwningProcess 31812，TUI 17648）；清理**没有**直接停止它。随后 31812 退出，用户于 11:32 重新打开为 TUI 15476 / service 41996 / 28894；当前正常运行，OpenCode Go 测试即使用该服务。
- 当前环境无 `XDG_*` / `OPENCODE_TEST_HOME` / `OPENCODE_SERVER_PASSWORD` 残留；未 `setx`，所有变量均为进程级。
- 证据脱敏扫描 73 个文件，修改 19 个：密码 0 处、用户名 52 处、主机名 10 处、SID 0 处；复查无用户名/主机名残留。
- 仓库 HEAD 未变，无已跟踪改动；仅 `?? docs/engineering/` 与上一轮 `?? windows-followup-report.md`。
- 未修改用户配置、未删除用户会话、未改防火墙、未安装/升级插件、未写 GitHub；但**未能阻止第一轮共享二进制自动更新**，见 §10.1。
- **第二轮**：测试根 `E:\LLMproject\oc-probe-20261030T1045` 和 `...-sa` 已删除；测试 TUI 树 44168/33228 已终止；`28932/19071` 无监听；用户 28894/31812 也在清理窗口退出（未直接指定；需用户重开 OpenCode）。记录：`cleanup/cleanup2.json`、`cleanup/cleanup2.txt`。
- 第二轮脱敏：97 个文件复扫，密码 0、用户名 0、主机名 0、SID 0；删除了一次误把密码写入摘要的 `logs/sanitize_round2.json`（已不存留）。
- **OpenCode Go 测试**：独立项目 `E:\LLMproject\oc-probe-go-20261030\proj`；三个测试会话均 `DELETE` 204；测试文件已删除；第四轮该根已随 `cleanup4.json` 一并删除成功。
- **第四轮（扩展项）**：
  - 隔离根 `E:\LLMproject\oc-probe-ext-20261030T0449` 与 Go 根 `E:\LLMproject\oc-probe-go-20261030` **已删除**（`removed=true`，无残留错误）。
  - 真实回合根 `E:\LLMproject\oc-probe-ext7-20261030` 内容已清空，但**空目录本身 `EBUSY`**（运行中的用户服务仍持有该 location 句柄）；`cleanup/cleanup4.json` 记 `removed=false, remaining=[]`。用户关闭/重启 TUI 后可删，**不影响任何产品状态**。
  - 本轮在用户服务上创建的 6 个临时会话全部 `DELETE` 204；真实 `always` 产生的 `psv_*` 规则已 `DELETE` 204，saved 列表回到测试前的空状态；测试用文件 `go-probe-always.txt` 已删除。
  - 环境未泄漏：本轮所有 `XDG_*`/`TEMP`/`OPENCODE_SERVER_PASSWORD` 都是**进程级**注入，无 `setx`；手动 `serve` 的随机密码只存在于该进程环境变量（仅记录长度 36，未打印、未落盘），进程已终止。
  - **第四轮脱敏**：`logs/sanitize_round4.json` —— 161 个文件扫描，替换用户名 47→0 处、主机名 4→0 处、**密码 0 处**（两个服务密码在任何证据文件中都不存在）。
  - **第四轮编码修复**：PowerShell `Tee-Object` 写出的 UTF-16LE 工件（11 个）曾无法被 JSON 工具读取；`probes/normalize_encoding.cjs` 统一转成 UTF-8（该脚本首版误吞每个文件第一个字符，`probes/repair_round4.cjs` 已按“仅在能解析成功时补回缺失的起始括号”修复），最终 `probes/verify_round4.cjs` 结果：**56 个 JSON 全部可解析、0 密码、0 用户名、0 主机名**。
  - 仓库状态：HEAD 未变、无已跟踪改动；新增仅 `docs/engineering/`（本轮交付）与上一轮遗留的 `?? windows-followup-report.md`。
- **第五轮（缺口补证 + 真实回合 n=3）**：
  - 隔离根 `E:\LLMproject\oc-probe-r5-20261030T0543`（端口 28935）已**完整删除**（`removed=true`，无残留错误）。
  - 真实回合根 `E:\LLMproject\oc-probe-r5-real-20261030` 内容清空，但空目录被运行中的用户服务句柄锁住（`EBUSY`）；第四轮的 `oc-probe-ext7-20261030` 同样如此。**两者都是空目录、不含任何数据**，用户下次关闭/重启 OpenCode 后即可删除。
  - 进程终态：`taskkill /T` 只作用于本轮 cmd `25676` 树（连带 48220 与 service 27924），28935 已释放；用户 TUI `15476` / service `41996` / 28894 **全程未被停止**，state `service.json` 的 `mtime` 仍是用户 11:32 重开时刻 `03:32:50Z`，密码长度与值未变。
  - 用户服务写入：第五轮在用户服务上新建 13 个真实回合会话（ext15 13 + ext17 3 + ext18 3，含清理轮），**全部 `DELETE`**；未创建任何持久规则（ext15 的三端并发里输掉的 `always` 未落规则，已核对 saved 为空）；测试文件 `r5-slow.txt`/`r5-handover.txt`/`r5-late.txt` 已删除。
  - ACL 实验只在隔离根内的自有测试文件上加 `Deny`，测后 `icacls /reset` 复原并验证 `READABLE-AGAIN`；**未触碰用户目录的 ACL**。
  - 脱敏与可读性复扫：`logs/sanitize_round5.json`（189 文件，密码 0 处、主机名 2→0 处、用户名 0 处）；本轮 PowerShell UTF-16 工件已统一为 UTF-8；`probes/verify_round4.cjs` 最终结果 **68 个 JSON 全部可解析、0 密码、0 用户名、0 主机名**。

### 10.3 证据索引（本目录）

- `results.json`：结构化事实、状态码、字段、结论。
- `openapi.json` / `openapi_2.2.2.json`：2.2.0/2.2.2 原始 OpenAPI。
- `contract_subset.json`：首批 24 个操作 + 65 个 schema 的子集。
- `new_contracts.txt` / `new_contracts2.txt`：2.2.2 相对 Mac 2.0.22 新增/改动的 schema 与操作原文（`Form.When`、`Form.StringField`、`Prompt.FileAttachment`、`Prompt.FileSource`、`Session.Synthetic`、`session.synthetic`、`session.interrupt`、`session.agent`、`Permission.Rule`），是 `contract_subset.json` 的补充；放在根目录属历史原因。
- `logs/`：环境、认证矩阵、路径变体、form/permission、queue、事件流、真实回合、重启、ACL、OpenAPI diff。
- `probes/`：可复现脚本（Node CJS + PowerShell）。
- `logs/events_prompt.json`：53 个事件的原始 SSE 数据（已脱敏）。
- `logs/acl_classified.json`：按 SID 分类的 ACL（未打印账户名/SID）。
- `logs/p0_full.json`：form 矩阵、msg id、synthetic、附件形状、agent/interrupt、SSE。
- `logs/p0_follow.json`：同文两次/metadata、shell 分页、附件 URI、SSE 汇总。
- `logs/restart_samples.json`：3 次固定 2.2.2 重启样本。
- **第四轮扩展项证据**：
  - `logs/ext1_forms.json`（62 例表单矩阵的前 49 例）、`logs/ext1b_forms.cjs` 对应的 `logs/ext1b_forms.json`（外部题 ack 形状、`when` 语义、混合生效、信封/重复 key/删除已定案等 13 例）。
  - `logs/ext2_permission.json`（always/saved/PATCH/DELETE 生命周期、全局作用域对照）、`logs/ext2b_permission.json`（once/reject 不持久、`save` vs `resources`、glob 覆盖、规则评估、404/400 形态）。
  - `logs/ext3_synthetic_inbox.json`（synthetic 幂等与 `resume`、inbox PATCH/DELETE、`move`/`view`、background/interrupt 空闲语义、command/compact 字段名、terminal/read）。
  - `logs/ext4_attach_events.cjs` 产出的 `logs/ext4_attach_events.json`（15 个附件 URI 变体、4/12 MiB、prompt 幂等与 id 重放）、`logs/ext6_cursor_sse.json`（合法/非法 PNG、`data:` 通道、SSE 15 类型与 `durable`、路径变体、认证矩阵）。
  - `logs/ext6a_cursor.json`、`logs/ext6b_paging.json`、`logs/ext8c_scalar_cursor.json`、`logs/ext8d_big_history.json`：游标 token 结构、6 种翻页策略对照、标量游标 20/20 与 260/260 覆盖、并发写入 261/261、`limit/order/types` 边界。
  - `logs/ext8b_paging_log.json`：`limit≤200`、deepObject 被忽略的对照、`experimental/.../log` 与 `terminal` 端点形态。
  - `logs/ext10_events.json`：`permission.asked/replied` 事件、seq 单调与跨连接连续、`Last-Event-ID` 不重放、`types=`/location 参数。
  - `logs/ext7_real_turn.json` + `logs/ext7_preflight.txt`：用户 Go 服务上的真实回合（always 覆盖面、打断、queue 跨打断、`resume`、结束竞态、agent↔权限规则、非法模型失败形态）。
  - `logs/ext8_server.json`（`--server` 不改登记/不 fork service）、`logs/ext9_serve_mode.json`（手动 `serve`：监听、env 密码认证、不写登记、`/openapi.json` 需认证）。
  - `cleanup/cleanup4*.json`、`logs/sanitize_round4.json`：第四轮清理与脱敏/校验记录。
  - `probes/ext*.cjs`、`probes/launch_ext.ps1`、`probes/start_server.ps1`、`probes/ext9_serve_mode.ps1`、`probes/cleanup4*.ps1/cjs`、`probes/sanitize_round4.cjs`、`probes/normalize_encoding.cjs`、`probes/repair_round4.cjs`、`probes/verify_round4.cjs`：可复现脚本（PowerShell 为 ASCII 输出，避免中文参数乱码）。
- **第五轮缺口补证证据**（详见 §5.9）：
  - `logs/ext11_gaps.json`：孤儿 pending 与会话删除对照、`saved` 作用域（带/不带/未知 `projectID`）、`/api/event` 的 `types=` 与 `location=` 过滤、三端并发 form 与审批、cancel↔reply 竞速。
  - `logs/ext12_restart_persistence.json`：第一次重启取样（代际更替、密码 hash 不变、旧密码在新代际仍 200）。
  - `logs/ext13_persistence.json`：受控持久性对照（`always` 规则存活 + 落盘文件名 `opencode.db`/`.db-wal`；孤儿 pending 不存活且从不落盘；清理后 saved/pending 均为空）。
  - `logs/ext14_attach_limits.json`：8/16/24/48 MiB 阶梯、`data:` 内联上限、ACL 拒绝读取与复原、已投递 inbox 项 PATCH/DELETE。
  - `logs/ext15_real_samples.json`：真实回合 n=3 的打断、`interrupt?resume=true`、queue 跨打断、回合交接竞态、真实 agent question 表单尝试。
  - `probes/ext11_gaps.cjs` … `probes/ext15_real_samples.cjs`、`probes/add_round5_results.cjs`：第五轮可复现脚本。
  - `logs/ext17_handover_race.json`：queue 项在**同一条执行链**内被消费（两轮之间无 idle 边界，3/3 轮只有 1 个 idle）→ 不存在可安全插入的空档。
  - `logs/ext18_late_interrupt.json`：**迟到的打断杀掉新回合**的决定性证据（3/3 一致：turn 1 已答完、turn 2 正在跑 `sleep 20` 时发打断 → turn 2 无产出、`idle:"interrupted"`，其 user 消息永久留在记录里）。
  - `logs/ext16_attach_types.json`：9 种附件夹具的 MIME 嗅探与 base64 字节保真（8/8 非图像逐字还原，损坏 JPG 被解码校验拒绝）。
  - `cleanup/cleanup5.json`、`cleanup/cleanup5_process.json`、`logs/sanitize_round5.json`：第五轮清理、进程终态与脱敏复扫。
- `logs/real_tool_attempt.json`：deepseek-free 真实工具尝试（free-limit 429）。
- `logs/go_real_tool.json`：OpenCode Go 真实工具调用 + 完整回答（无审批规则匹配）。
- `logs/go_real_permission.json`：`shell:ask` 真实 once/reject（once 工具执行、reject aborted）。
- `logs/standalone_sa1.json`、`logs/tui_two-tui.json`、`logs/tui_restart-*.json`：standalone/两 TUI/重启 TUI 记录（PowerShell 写出的 UTF-16 文件）。
- `cleanup/cleanup.json`、`cleanup/cleanup2.json`、`cleanup/cleanup3.json`：三轮清理与用户服务状态。

### 10.4 复现注意事项

- PowerShell 5 读取无 BOM UTF-8 脚本会按 GBK 解码；本轮所有 `.ps1` 均带 BOM。
- Git Bash 会把 `/api/...` 参数当路径转换；本轮 Node 客户端内部补 `/`，或用 `MSYS_NO_PATHCONV=1`。
- 不要把 `OPENCODE_TEST_HOME` 当隔离；用 XDG 四变量 + TEMP/TMP，并用 `opencode debug paths` 验证。
- 不要在共享安装上重复 service stop/restart；先 pin 版本、禁用自动更新、确认用户服务不受影响。
