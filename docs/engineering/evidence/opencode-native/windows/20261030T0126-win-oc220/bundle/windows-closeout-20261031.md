# OpenCode Windows 原生接口 · 证据收口报告

- 收口日期：2026-10-31（UTC+8）。执行范围：**Windows 侧协议证据的整理、修正、导出与最小补证**。
- 需求依据（用户 2026-10-31 提供的两份文件，本机无兔维斯仓库可用）：
  - `C:\<USER>\Downloads\2026-10-29-OpenCode原生消息交互专项设计.md`（含 2026-10-31 审阅修订抬头）
  - `C:\<USER>\Downloads\2026-10-31-OpenCode首批与Windows联合审阅.md`
- 被整理的材料：同一 run 目录 `docs/engineering/evidence/opencode-native/windows/20261030T0126-win-oc220/` 下的**五轮**探测（第一 09:26、第二 10:45、第三 11:32、第四 12:49、第五 13:41，均 2026-10-30），加上**第六轮两项补证**（2026-10-31 11:56–12:01）。
- 本报告的边界：**不评价任何未见的兔维斯代码，不判断首批实现是否正确，不把上游接口行为写成产品功能已通过。** 源码契约回放、代码修复与合并判断归 Mac 侧。

---

## 0. 本轮实际做了什么

| 任务 | 状态 | 落点 |
| --- | --- | --- |
| 整理五轮材料 | 完成 | 本报告 §2 索引表 + `bundle/` |
| 修正旧段落中与后续补证矛盾的“未测/n=1”表述 | 完成 | 主报告 `windows-report.md` 就地标注 + §3 对照 |
| 导出最小脱敏证据包 | 完成 | `bundle/`（10 个条目 + 33 个脚本，1.2 MB，`00-MANIFEST.json` 带 sha256 与脱敏证明） |
| 对照设计报告事实差异 | 完成 | §4 三态清单、§5 版本/平台判定 |
| 最小补证（仅原材料不足项） | 完成 2 项 | 多附件上限口径、原生回包双形态（§6） |
| 不重跑已充分实验 | 遵守 | 迟到打断、always 范围、游标协议、字段矩阵、事件类型全部复用旧证据；**第六轮未消耗任何用户 Go 套餐回合**（补证只在自有隔离实例上跑，且取证不依赖模型回答——隔离实例无付费凭据，其免费模型回合会失败，不影响附件/形状结论） |
| 交接未完成项 | 完成 | **§9 交回 Mac 侧的执行清单**：契约离线回放（A1–A5）、四条疑版本差异复跑（B1–B4）、真实产品验收、需用户裁决项、协议级未做项（含“谁做、怎么判”） |

---

## 1. 环境与版本确认（2026-10-31 实测）

| 项 | 实测 | 取证方式 |
| --- | --- | --- |
| 实际版本 | **2.2.2**（与第二～五轮同版本） | `GET /api/info` → `version=2.2.2`、`pid=2188`、`capabilities.persistentPty=true` |
| 用户服务 | 在跑（`127.0.0.1:28894`，PID 2188）；**本轮未停止、未重启、未改其配置** | 只读 HTTP + `Get-NetTCPConnection` |
| 安装布局变化 | 登记仍在 `~/.config/opencode/service.json`（`port`/`password`）与 `~/.local/state/opencode/service.json`（`id`/`version`/`url`/`pid`/`password`）；另有 `~/.config/opencode/node_modules/@opencode-ai/*` | 只读 stat/read；未打印任何密码值（仅长度 43） |
| 探针隔离 | 新隔离根 `oc-probe-r6-20261031T0356`，端口 28936；`opencode debug paths` 逐项确认 `data/config/state/cache/tmp/db` 全在测试根内（`home` 仍是真实用户目录，同第一轮） | `logs/ext_launch.json` |
| 自动更新 | 全程 `OPENCODE_DISABLE_AUTOUPDATE=1`；未升级、未降级、未改用户更新策略 | 启动脚本参数 + 版本前后一致 |
| 用户 ACL | **未改**。（第五轮的 ACL 实验只在隔离根内的自有测试文件上加 Deny，测后 `icacls /reset` 复原并验证 `READABLE-AGAIN`） | `cleanup/cleanup5.json`、`logs/ext14_attach_limits.json` |
| 收尾 | 第六轮实例已终止（`taskkill /T` 仅作用于本轮 cmd 树；测试端口 28936 已释放）；`E:\LLMproject` 下**不再残留任何测试根**；用户服务仍在线 | `cleanup/cleanup6_process.json` |

> 关于审阅 §3-8「不自动采纳报告的产品建议」：本报告把这类条目一律降级为**待用户裁决项**，见 §4-B 末尾的“收回”说明。

---

## 2. 结论索引（每项 = 最终版本 / 样本数 / 准确证据文件）

图例：**版本** 全部为 Windows 10.0.26200 x64；R1–R6 为轮次。**样本** 是该结论的直接观测次数。

### 2.1 连接、发现与代际

| # | 结论 | 版本 | 样本 | 证据 | 轮 |
| --- | --- | --- | --- | --- | --- |
| C1 | 默认裸启动 = TUI fork `opencode serve --service`，TUI 监督并自动重启 | 2.2.0/2.2.2 | 3 次冷启动 + 5 次重启 | `logs/session_probe.json`、`logs/restart_samples.json`、`logs/ext12_restart_persistence.json` | R1/R2/R5 |
| C2 | 登记双文件：state（id/version/url/pid/password）+ config（port/password）；密码**持久**不随代际重写 | 2.2.2 | 5 | 同上 + `results.json#service` | R1/R5 |
| C3 | **重启端口不变、id/PID 变、密码 hash 不变，旧凭据在新代际仍 200** | 2.2.2 | **5**（R2×3、R4×1、R5×1） | `logs/w3_restart.json`、`logs/restart_samples.json`、`logs/ext12_restart_persistence.json`、`logs/ext13_persistence.json` | R2/R4/R5 |
| C4 | Basic（用户名 `opencode`）；无/错用户名/错密码/Bearer 全 401；`WWW-Authenticate: Basic realm="Secure Area"` | 2.2.2 | 6 组 | `logs/http_auth.json`、`logs/ext5_misc.json` | R1/R4 |
| C5 | **`/openapi.json` 与 `/api/info` 也需认证** | 2.2.2 | 2 | `logs/ext5_misc.json`、`logs/ext9_serve_mode.json` | R4/R5 |
| C6 | 手动 `opencode serve` 与 `--standalone` **都不写登记文件**；`--server <url>` 只是客户端，不改登记、不 fork service | 2.2.2 | 各 1 | `logs/ext9_serve_mode.json`、`logs/ext8_server.json`、`logs/standalone_sa1.json` | R2/R4 |
| C7 | Windows 默认服务端口固定 28894；改端口写隔离 config 目录 | 2.2.2 | 2 | `results.json#service`、`logs/ext_launch.json` | R1/R6 |
| C8 | `service.json` 未设保护 DACL；默认继承允许其他本地/域 SID 读取（Mac 基线 0600） | 2.2.2 | 2 目录 | `logs/acl.json`、`logs/acl_classified.json` | R1 |

### 2.2 会话绑定与请求范围

| # | 结论 | 版本 | 样本 | 证据 | 轮 |
| --- | --- | --- | --- | --- | --- |
| S1 | 同目录多会话严格按 `sessionID` 隔离；对 B 的 `view` 不影响 A 的 pending | 2.2.2 | 2 会话/2 TUI | `logs/w2_same_dir.json` | R2 |
| S2 | 兔维斯卡片 id 与原生 `session_v2.id` 同源（**代码层事实，端到端未跑**） | — | 代码读取 | `results.json#round2.twoTui` | R2 |
| S3 | 无“桌面当前前台会话”的原生标识：`session.active` 只覆盖运行中；`POST .../view {idle}` → 204 但 `time.viewed=0` 且无客户端身份 | 2.2.2 | 3 | `logs/ext3_synthetic_inbox.json`、`logs/w2_same_dir.json` | R2/R4 |
| S4 | 全局列表不带 location 时默认 HOME（同窗 0 条 vs 显式 location 28 条）；`/api/agent`、`/api/model`、`/api/provider`、`/api/location`、`/api/permission/saved` 同型 | 2.2.2 | 7 端点 | `logs/ext1b_forms.json`、`logs/ext2_permission.json`、`logs/ext11_gaps.json`、`logs/ext5_misc.json` | R4/R5 |
| S5 | 裸 `location=` → 400 `Expected object`；必须 `location[directory]=`（deepObject） | 2.2.2 | 3 | `logs/deepobject_probe.json`、`logs/ext1_forms.json` | R1/R4 |
| S6 | 删除会话**不清**其 pending（全局仍计该条、reply 变 404 `SessionNotFoundError`）；**只有服务重启才清**，且从不落盘 | 2.2.2 | 2 | `logs/ext11_gaps.json`、`logs/ext13_persistence.json` | R5 |
| S7 | `GET /api/permission/saved` 不带 `projectID` 返回空数组（当时两个 project 各有一条规则） | 2.2.2 | 1（含对照组 3 条） | `logs/ext11_gaps.json` | R5 |

### 2.3 消息、分页与事件

| # | 结论 | 版本 | 样本 | 证据 | 轮 |
| --- | --- | --- | --- | --- | --- |
| M1 | 响应 `data.id` 与消息列表 id 逐字相等；**调用方自带 `msg_` id 三处同值**（响应/inbox/消息列表）；同正文两次 id 不同 | 2.2.2 | 4 | `logs/p0_full.json`、`logs/p0_follow.json` | R2 |
| M2 | 自带 id **幂等**：同 id 重交不同文本 → 200 返回原始记录、不覆盖、不报错（消费后仍如此） | 2.2.2 | 2 | `logs/ext4_attach_events.json`、`logs/ext3_synthetic_inbox.json` | R4 |
| M3 | **可用分页协议**：标量 `?cursor=<token>` 且不带 `order`；`limit` 上限 200（201→400）；终止条件只能是 `data.length===0`（空页仍返回 token） | 2.2.2 | **覆盖 20/20、260/260、52 页 limit=5** | `logs/ext6a_cursor.json`、`logs/ext8c_scalar_cursor.json`、`logs/ext8d_big_history.json` | R4 |
| M4 | 陷阱：`cursor[previous]/cursor[next]` deepObject 被**静默忽略**并返回默认页（不报错）；非法/不存在锚点也 200；`cursor`+`order` → 400 `InvalidCursorError`；`types=` 过滤不生效（消息列表端点） | 2.2.2 | 6 策略 + 4 组合 | `logs/ext6b_paging.json`、`logs/ext8c_scalar_cursor.json` | R4 |
| M5 | 翻页途中并发写入不丢不重（261/261） | 2.2.2 | 1 | `logs/ext8d_big_history.json` | R4 |
| M6 | 事件 `type` 在 JSON 负载内（**无 `event:` 行**）；心跳 `: heartbeat` ≈10s；无 `retry:` | 2.2.2 | 2 条流 | `logs/ext6_cursor_sse.json`、`logs/ext10_events.json` | R4/R5 |
| M7 | 实测 25 种事件类型（含 `permission.asked`/`permission.replied`/`form.cancelled`）；`permission.asked` 负载**不含 `source`**（工具关联需回读） | 2.2.2 | 2 条流 | `logs/ext10_events.json`、`logs/ext6_cursor_sse.json` | R4/R5 |
| M8 | `durable{aggregateID,seq,version}` **只挂在 `session.*`**；seq 每会话从 1 单调递增且跨连接连续；`Last-Event-ID` **不重放** | 2.2.2 | 2 | `logs/ext10_events.json` | R5 |
| M9 | `/api/event?types=<单值>` **真实生效**；重复传参 → 400；`?location[directory]=` **不收窄**（收到别的目录事件）；建流时有 `*.updated` 启动噪声 | 2.2.2 | 2 | `logs/ext11_gaps.json` | R5 |
| M10 | **回包双形态**：prompt 响应是 `payload{...files}`；`GET message`/`GET message/{id}` 读回是**顶层** `{text, files}`（无 payload）→ 只读 `payload.files` 的投影会报“0 附件”而实际传输 1.4 MB | 2.2.2 | 3 条读路径 | `logs/ext20_reply_shape.json` | R6 |

### 2.4 发送、队列与运行控制

| # | 结论 | 版本 | 样本 | 证据 | 轮 |
| --- | --- | --- | --- | --- | --- |
| Q1 | prompt 受理 200；`delivery` 缺省 = `steer`；`text` 必填（纯附件 400），但 `""`/`" "` 可过 | 2.2.2 | 4 | `logs/ext4_attach_events.json`、`logs/prompt_probe.json` | R2/R4 |
| Q2 | queue 项忙时入 inbox、桌面计数同步；`DELETE` 未消费项 → 204 且从不入库；`DELETE` 未知/重复 id 均 204（**204 不是撤回证据**） | 2.2.2 | 4 | `logs/queue_probe.json`、`logs/p0_full.json`、`logs/ext3_synthetic_inbox.json` | R1/R2/R4 |
| Q3 | 已投递项：`DELETE` → 204 空操作（消息仍在）、`PATCH` → 409 `ConflictError` | 2.2.2 | 2 | `logs/ext14_attach_limits.json`、`logs/ext3_synthetic_inbox.json` | R4/R5 |
| Q4 | `PATCH .../inbox/{id} {delivery}` **204 且真实翻转**（queue↔steer）；非法值 400；未知 id 409 | 2.2.2 | 3 | `logs/ext3_synthetic_inbox.json` | R4 |
| Q5 | `session.synthetic` 空闲时**直接进消息列表并触发一次真实回合**（不是零成本注释）；`resume:true` 开回合并消费 inbox 中全部 steer、留下 queue | 2.2.2 | 2 | `logs/ext3_synthetic_inbox.json` | R4 |
| Q6 | **打断运行中的工具回合**：200 `{interrupted:true}`、`assistant finish:"error"`、`idle outcome:"interrupted"`、active 立空 | 2.2.2 | **3** | `logs/ext15_real_samples.json` | R5（R4 n=1 已被取代） |
| Q7 | **`interrupt?resume=true` 与不带 resume 无可观察差异**（12s 窗内无续跑）→ 不能对外称“暂停/恢复” | 2.2.2 | **3** | 同上 | R5 |
| Q8 | 打断**不清队列**，且被中断的回合**不会**自动消费 queue（15s 复查仍在 inbox）；自然结束的回合**会**自动消费（1.87s） | 2.2.2 | **3 + 3** | `logs/ext15_real_samples.json`、`logs/ext14_attach_limits.json`、`logs/ext17_handover_race.json` | R5 |
| Q9 | **迟到的打断会杀掉新回合**：turn 1 答完、turn 2 正在跑 `sleep 20` 时发打断 → turn 2 无产出、`idle:"interrupted"`，其 user 消息永久留在记录；`interrupt` **无任何回合/消息标识参数** | 2.2.2 | **3** | `logs/ext18_late_interrupt.json` | R5 |
| Q10 | 空闲时 `interrupt` 也返回 `{interrupted:true}`；`background` 空闲 → 204 空操作 → `interrupted` 布尔不可作受理/生效证据 | 2.2.2 | 2 | `logs/ext3_synthetic_inbox.json` | R4 |
| Q11 | `command` 端点字段是 `name`（不是 `command`）；`compact` 需要显式 `{}` | 2.2.2 | 2 | `logs/ext3_synthetic_inbox.json` | R4 |

### 2.5 审批、问答与模式

| # | 结论 | 版本 | 样本 | 证据 | 轮 |
| --- | --- | --- | --- | --- | --- |
| P1 | **`POST /api/session/{id}/permission` 可直接创建 pending**（需会话规则命中 ask），2ms，无需模型回合 | 2.2.2 | 12+ | `logs/ext2_permission.json`、`logs/ext11_gaps.json` | R4 |
| P2 | 真实工具审批闭环：`once` 204 → 工具真的执行并返回内容；`reject` 204 → 工具 `aborted: The user declined this tool call`、无输出 | 2.2.2 | 1+1 | `logs/go_real_permission.json` | R3 |
| P3 | **权限 action 名是 `shell`，不是 `bash`**；设 `bash:ask` 时 shell 工具无审批直接执行 | 2.2.2 | 1+1 | `logs/go_real_permission.json`、`logs/go_real_tool.json` | R3 |
| P4 | **`always` 保存的是 `save[]` 的模式串**（不是 `resources[0]`），作用域为 project；`cat *` 一旦允许，不相干的 `cat OTHER.txt` 也 `effect:"allow"`（glob 命中） | 2.2.2 | 1 真实 + 3 构造 | `logs/ext7_real_turn.json`、`logs/ext2b_permission.json` | R4/R5 |
| P5 | `always` **跨服务重启保留**（存于 `opencode.db`/`-wal`）；`once`/`reject` 不写持久规则；`PATCH`/`DELETE /api/permission/saved/{id}` 可改可撤销 | 2.2.2 | 1（重启对照）+4 | `logs/ext13_persistence.json`、`logs/ext2_permission.json` | R4/R5 |
| P6 | 二次 reply 同一审批 → **404 `PermissionNotFoundError`**（form 是 409）；“已定案/不存在/会话已删”共用 404 → 必须回读归因 | 2.2.2 | 3 | `logs/ext2b_permission.json`、`logs/ext11_gaps.json` | R4/R5 |
| P7 | 三端并发审批（once/always/reject 混发）→ `[204,404,404]`，**输掉的 `always` 不落持久规则** | 2.2.2 | 1 | `logs/ext11_gaps.json` | R5 |
| P8 | 表单全部 6 种字段类型 + `required/hidden/when/format/minLength/maxLength/pattern/options/custom/minItems/maxItems` 服务端强制；**违规一律 400 且 state 仍 pending（无部分生效）** | 2.2.2 | **62 例** | `logs/ext1_forms.json`、`logs/ext1b_forms.json` | R4 |
| P9 | 关键细则：`date-time` 不校验；`"Infinity"` 被拒（schema 允许）；`default` 不回填；`options:[]`+required = **不可定案表单**；`external` 用布尔 `true` 作答；`when` 必须引用更早字段（前向/自引用创建即 400）、多条件 AND、`neq` 在缺省时 fail-closed；定案后 `DELETE` → 409 | 2.2.2 | 同上 | 同上 | R4 |
| P10 | 三端并发 form → 恰好 1×204 + 2×409，答案不混；cancel 与 reply 竞速 → 先到者定案、后者 409 | 2.2.2 | 1+1 | `logs/ext11_gaps.json` | R5 |
| P11 | 真实 agent 生成的 `frm_` 字段是 `string(+options)` + `multiselect(+options)` 且**不带 `required`** | 2.2.2 | 1 | `logs/ext15_real_samples.json`（round 1 E） | R5 |
| P12 | **agent 自带 `permissions` 规则集就是“权限档”实体**；会话规则覆盖 agent 规则、更具体 resource 覆盖 `*`；**未被覆盖的 action（含未知/拼错名）默认 allow** | 2.2.2 | 7 规则组 | `logs/ext7_real_turn.json`、`logs/ext2b_permission.json` | R4/R5 |
| P13 | `POST .../agent`、`POST .../model` 对**不存在的值也返回 204** 并真的写入；随后回合 `idle outcome:"failed"`；`fork` 同样不校验 | 2.2.2 | 2 + 1 | `logs/ext5_misc.json`、`logs/ext7_real_turn.json` | R4/R5 |
| P14 | `idle.outcome` 有 **succeeded / interrupted / failed** 三值；失败原因可直接取 `session.execution.failed.error.type` | 2.2.2 | 3 类 | `logs/ext7_real_turn.json`、`logs/ext15_real_samples.json` | R4/R5 |
| P15 | Windows 附件：**上限 = 每文件 20,971,520 B**（16 MiB OK / 24 MiB 400），**无请求级总量上限**（10×2 MiB=20 MiB 通过）；混入超限文件则整请求 400 且**不产生消息**；同文件两次不去重；50 个文件可 | 2.2.2 | 5 组 | `logs/ext14_attach_limits.json`、`logs/ext19_multi_attach.json` | R5/R6 |
| P16 | 附件回包体积：`data:` 与 `file://` 同受 20 MiB 限制；base64 ≈ 原始 ×1.33；**含 16 MiB 附件的单条消息会让一次分页读回 22.4 MB** | 2.2.2 | 3 组 | `logs/ext19_multi_attach.json`、`logs/ext14_attach_limits.json` | R5/R6 |
| P17 | 附件 URI：`file://` 三变体 + 中文/空格（编码与否）可；`data:<mime>;base64`（含 image/png）可；**目录 URI 被当文本读入并内联目录清单**；不存在与 ACL 拒绝返回同一句 `Unable to read attachment`；https/UNC/裸路径被拒；图像额外做解码校验 | 2.2.2 | 15 + 9 | `logs/ext4_attach_events.json`、`logs/ext16_attach_types.json`、`logs/ext14_attach_limits.json` | R4/R5 |

### 2.6 契约与路径

| # | 结论 | 版本 | 样本 | 证据 | 轮 |
| --- | --- | --- | --- | --- | --- |
| K1 | OpenAPI 3.1.0 “opencode HttpApi 0.0.1”：2.2.0 与 2.2.2 路径数 **134**（Mac 2.0.22 报告 116） | 2.2.0/2.2.2 | 2 份原文 | `openapi.json`、`openapi_2.2.2.json` | R1/R4 |
| K2 | 静态 schema 与运行期不一致两处：附件 `Prompt.FileAttachment`（要 data/mime/source，运行期只收 `{uri}`/`data:`）；`Form.Value` 允许 `"Infinity"` 字符串但 number 字段运行期拒 | 2.2.2 | 2 | `contract_subset.json`、`logs/ext4_attach_events.json`、`logs/ext1_forms.json` | R4 |
| K3 | 路径语义：`E:/…`、尾 `\` 归一；**小写盘符 → `/api/session` 命中但 `/api/form`、`/api/model` 404**（同一非法路径不同端点结果不同）；相对路径/小写盘符 POST → **HTTP 500 空 body（非 JSON）** | 2.2.2 | 5 变体 | `logs/ext5_misc.json`、`logs/ext6_cursor_sse.json` | R4/R5 |
| K4 | Windows shell 工具实际执行 `/usr/bin/bash`（Git Bash）；但 `GET /api/config/shell` 只列 powershell/cmd（`acceptable:true`）→ 不能用该端点推断工具用哪个 shell | 2.2.2 | 2 | `logs/w5_probe.json`、`logs/ext5_misc.json` | R1/R4 |

---

## 3. 与旧段落的矛盾修正（审阅 §3 末段要求）

主报告 `windows-report.md` 里这些句子已被后续补证推翻或推进；共 **19 处**已在原处就地追加 `【已被第 N 轮取代…】` 标注（脚本：`probes/annotate_stale.cjs`，逐条锚点匹配、0 条遗漏），并保留原文不删（探测记录不覆盖原始证据）。下表列出主要对应关系。

| 旧表述（位置） | 现状 | 取代证据 |
| --- | --- | --- |
| “真实回合类结论本轮只取 n=1”（页头、§5.8 通道说明、§5.8.7 标题） | **已由 R5 提升为 n=3**（打断、resume、queue 跨打断）与 n=3（迟到打断杀新回合） | `logs/ext15_real_samples.json`、`logs/ext18_late_interrupt.json` |
| “Windows 2.2.2 未测这组 form 必答规则”（§5.5-2） | 已测，逐项与 Mac 任务 0 一致，并扩到 6 种字段类型 62 例 | `logs/ext1_forms.json`、`logs/ext1b_forms.json` |
| “Windows 的 prompt `files[].uri` 未测”（§5.5-5） | 已测（URI 形态、上限、`data:` 通道、目录、ACL） | `logs/ext4_attach_events.json`、`logs/ext14_attach_limits.json`、`logs/ext19_multi_attach.json` |
| “Windows 未测调用方自带 id 与三处同值”（§5.5-6） | 已测且证明幂等重放 | `logs/p0_full.json`、`logs/ext4_attach_events.json` |
| “Windows 未测 SSE 重连/不重放/断流补齐”（§5.5-7） | 已测：不重放、seq 跨连接连续、游标可补齐 | `logs/ext10_events.json`、`logs/ext8c/ext8d` |
| “Windows 本轮未测 interrupt/agent 切换”（§5.5-13） | 已测（n=3） | `logs/ext15_real_samples.json`、`logs/ext7_real_turn.json` |
| “仍只覆盖 string；number/boolean/multiselect/external、format/minLength 未测”（§5.6 末） | 已全测 | `logs/ext1_forms.json` |
| “4/12 MiB 均 200，**未见上限**；真实上限（>12 MiB）未测”（§7 行 37、§5.8.4） | 上限已定：**每文件 20,971,520 B，无请求级上限** | `logs/ext14_attach_limits.json`、`logs/ext19_multi_attach.json` |
| “`types=` 过滤效果未证明；`location=` 是否收窄未证”（§5.8.6 表、§7 行 38） | 已证：`types=` 单值生效/多值 400；`location=` **不收窄** | `logs/ext11_gaps.json` |
| “重启后 always 规则是否保留未测”（§7 行 31） | 已证保留（`opencode.db`） | `logs/ext13_persistence.json` |
| “`--server` 未测”（§7 行 8/22/39） | 已测：不改登记、不 fork service；手动 `serve` 不写登记 | `logs/ext8_server.json`、`logs/ext9_serve_mode.json` |
| “真实工具触发未验证”（§6.5） | R3 已用真实 shell 工具闭环 once/reject | `logs/go_real_permission.json` |
| “§8.3 第 1 条：真实回合竞态只有 n=1” | 已由 R5 完成，§8.3 已改写 | 同 Q6–Q9 |

---

## 4. 对照设计的事实差异（三态清单）

对齐设计章节号。A = 设计假设成立；B = 需要修正设计假设；C = 尚未确认。

### A. 设计假设成立（有 Windows 实测支持）

1. **§3.1** 产品连接用户已有服务、凭据只本机适配器使用、不下发手机 → 成立（认证矩阵 C4；登记文件结构 C2）。
2. **§3.1** “端口相同不代表服务未重启”、代际要用 id/PID/进程事实判定 → **成立且被加强**（C3：端口相同、id/PID 变、密码不变 → 只有 id/PID 可靠）。
3. **§3.1** 401 触发只读重新发现、不自动重放已发写 → 成立；补充：Windows 上重启**不换密码**，所以 401 更可能意味着“服务已换/URL 变了”，不是“密码轮换了”。
4. **§3.2** 目录相同不足以绑定会话；不能拿 viewed/running 猜会话；无前台指针 → **成立**（S1、S3）。
5. **§3.3** 全局列表必须显式 location，且空列表不等于无阻塞 → **成立并被扩展**：同一陷阱存在于 `/api/permission/saved`（必须 `projectID`，S7）与 `/api/agent`、`/api/model`、`/api/provider`、`/api/location`（S4）。
6. **§5.1** “required 是服务端强制的、空串不是合法跳过、hidden 不豁免、when 不适用可省略” → **逐项成立**（P8/P9）。
7. **§5.2** “第一次 reply 就可能结束整表；不能逐题 reply 当草稿” → 成立（form 终态表 P8–P10）。
8. **§5.3** “409 = 该请求已定案，请核对实际结果，不是可重试、不必然他端获胜” → **成立**；补充：审批侧是 404 而非 409（P6），归因规则同样“回读优先”。
9. **§6** “写后断响应但消息已入库”“不能把传输异常当成未发送” → 成立；补充正向证据：调用方自带 `msg_` id **幂等**，同 id 重放不会二次写入（M2）。
10. **§6** “queue 与 steer 分开；停止回合不等于清空 inbox；不自动删除残留” → **成立且量化**（Q8：打断后 queue 不消费也不自动开回合；自然收尾才会）。
11. **§6** “未找到队列暂停/恢复；background 只改前后台” → 成立（Q7、Q10）。
12. **§6** “SSE 无重放游标 → 事件提示 + 原生补读” → 成立（M8 不重放），并给出可实现判停/协议（M3）。
13. **§7.1** “OpenCode 的 uri 由桌面服务读取并内联；预上传不等于提交” → 成立（P17），并补一条硬要求：**目录 URI 会被读**（P17）。
14. **§7.2** “PATCH permissions 的 deny 证明规则写入有效，不等于映射权限档” → **成立**，并给出为什么不能映射：agent 规则集才是权限档实体、未覆盖 action 默认 allow（P12）。
15. **§7.2 / §8** “只读可见与写入可用分别判定” → 成立并被 P13 强化（写入 204 不校验值）。
16. **§8** “能力识别以实际消费字段/类型/决定词/语义规则为依据，不能把无关字段变化升级为全工具不兼容” → 成立（K1/K2：我们按端点逐一消费验证，不按整份 schema 哈希下结论）。
17. **§9.1** 任务 0 的 form/消息/location/撤回/SSE/附件六条结论，Windows 2.2.2 复现一致（P8/P9、M1、S4、Q2/Q3、M6–M8、P17）。

### B. 需要修正的设计假设

1. **§3.1 「服务重启已实证出现……新密码」** → 该不变量在 Windows 2.2.2 不成立（C3，5 样本，含旧密码仍 200）。设计应写成“**凭据可能轮换也可能不变，一律按代际事实重连并现读凭据**”，不得把“密码变了”当作重启检测器。
2. **§3.3 / §1 表「--server 未测」** → 已测（C6）：`--server` 只是客户端；手动 `serve` 与 `--standalone` **都不写登记文件**。支持边界应明确为“**自动发现只对默认后台 service 成立**”。
3. **§3.3 空列表语义** → 需补一条：`/api/permission/saved` 与全局 pending 一样默认 HOME（S4/S7），且**删除会话不会清掉它的 pending**（S6）→ “待处理数量”不能取全局计数直显。
4. **§4 M2「兼容顶层 text 与 payload.text 两种 user 消息」** → 不止 text：**读回的 user 消息是顶层 `{text, files}`，而写响应是 `payload{...files}`**（M10）。契约与预算都必须按双形态处理，否则附件会被解析成 0。
5. **§4 M5「补回合结束与下一回合开始竞态，再决定原生替换范围」** → 竞态已补证：**不存在可安全插入的回合边界**（queue 项在同一条执行链内被接续消费，两轮之间只有一个 idle），且 `interrupt` 无回合标识 → **迟到打断会杀掉刚开始的下一条**（Q9，n=3）。设计应把 M5 的“精确操作目标回合”登记为**上游能力缺口**，而不是靠“读后再打”消除竞态。
   - 同时**收回**我上一版报告里的措辞：不应把它写成“共同契约必须改为会话级停止”。按审阅 §3-6，正确表述是：**首批维持不开放**，是否接受“会话级停止”语义由用户决定。
6. **§6「queue 等待后续执行」** → 需要限定“后续执行”只在**自然收尾的执行链**里发生；被打断的执行链不会续跑队列（Q8）。
7. **§7.1 附件链路「服务端读本地 uri」** → 不完整：`data:<mime>;base64` 同样可用（P17），手机附件**不必先落桌面盘**；同时上限是**每文件 20,971,520 B、无请求级总量上限**（P15/P16）。预算假设需重写：一次带大附件的分页读回可达 ~22 MB（P16），因此“整页固定字节上限”与“20 MiB 上传范围”不可并存。
8. **§8 附件与 schema 关系** → 新增第二条运行期/静态不一致（`Form.Value` 的 `"Infinity"`），K2 应从“附件一处偏差”改为“至少两处，消费端必须以运行期为准”。
9. **§9.1「消息强关联可用自带 msg_ id」** → 补一条它同时是**幂等键**（M2）：同 id 重放不会双写，但 200 也不证明新内容写入。可用于安全重试，不可用于“覆盖”。
10. **§9 P1「steer 残留消费归属」** → 已定：steer 残留由**下一次执行开始**消费（Q5），queue 残留由**同一执行链的自然收尾**消费（Q8）；两者都不是“下一次用户发送”。
11. **M9/权限档（§7.2）** → 需要加一条硬事实：**未被规则覆盖的 action（含拼错或未知名）默认 allow**（P12）+ **`shell` ≠ `bash`**（P3）。任何“收紧权限”的映射都必须枚举真实 action 名。
12. **§1 Windows 行** → “未测”可改为“**协议层已收口（本报告 §2），平台实现与产品验收未做**”。
13. **收回的第二处建议**：上一版把“Windows 应显式收紧 `service.json` DACL”写成产品要求。按审阅 §3-8，那**不是探测本身赋予的授权**；本报告仅登记事实（C8：默认继承允许其他 SID 读取），是否收紧由用户决定。

### C. 尚未确认（不能当作已证，也不当作失败）

1. **真实手机 + 隧道链路**的全部分段耗时与收敛行为（本机全部 127.0.0.1 直连）。
2. **兔维斯产品端到端**：卡片↔原生会话映射的真实运行、桌面切走前台的真实表现、审批/答题双端真实互看。本轮无仓库/无产品运行，**未评价任何实现**。
3. **Mac 侧对照**：本报告多条“新事实”疑为 **2.0.22 → 2.2.2 版本差异**（见 §5），需 Mac 用当前版本复跑才能定性；缺 Mac 机器可读 `results.json`/schema 片段。
4. **旧连接跨代际混流**：新代际建立后，**同一进程内仍在飞的旧响应**会不会混进新代际投影——只证了“旧凭据仍可用/新代际 pending 为空”，未证“迟到响应归属”。
5. `always` 的 **glob 语法边界**（`**`、`?`、大小写敏感性）与跨 project 覆盖顺序。
6. 20 MiB / 20,971,520 B 上限是否**可配置**（`opencode.json` 或 `PATCH /api/experimental/config`）——本轮未改任何配置。
7. `application/octet-stream` 类附件（zip/utf16/无扩展名，P17 嗅探结果）在**各模型**上的可接受性——协议层能送，不等于模型能吃。
8. ≥4 端同时竞答、以及桌面与手机**同时消费/撤回同一 queue 项**。
9. 真实 agent 是否会生成 `external` / `options:[]` / `format` 等字段形态（P11 只见到 `string+multiselect`，样本 1）。
10. 版本升级后 `opencode.db` 内 saved 规则的兼容性（只测了同版本重启）。
11. `capabilities.persistentPty` 与 `/api/experimental/session/{id}/terminal*` 的完整能力面（本轮只确认可调用、返回空，且**读不到用户 TUI 屏幕**）。

---

## 5. 版本差异 vs 平台差异（审阅 §3-7 要求的分开归因）

Mac 基线 **2.0.22**，Windows 实测 **2.2.0 / 2.2.2**。下列条目的归因立场：

| 事实 | 归因 | 依据强度 |
| --- | --- | --- |
| Basic 认证、用户名 `opencode`、登记双文件结构、service 代际键（id/PID）、同目录会话隔离、全局列表 HOME 缺省、`location[directory]` deepObject、form 6 类字段与全部约束、409/404 语义、`once/reject/always` 语义、`save` 模式授权、事件不重放、游标标量协议、`--standalone` 无凭据 | **跨平台共同** | 强（Mac 报告 + Windows 双证） |
| 重启**不**换密码 | **未定（疑版本）** | 中：Windows 5 样本不变，Mac 1 样本变；无同版本对照 |
| 134 vs 116 条路径、`idle.outcome:failed`、`when` 前向引用拒绝、`session.move`、`session.view` 参数、`synthetic` 触发回合、事件 `types=` 生效、queue 同链消费、`durable.seq` 只挂 `session.*`、`PATCH inbox` 可用 | **疑版本差异**（2.0.22 → 2.2.2） | 弱-中：Windows 侧证据充分，但缺 Mac 当前版本复跑；**不得当作平台差异写进契约** |
| 盘符大小写产生分裂身份、`file://` 在 fs/location 端点不可用、尾分隔符、HTTP 500 空 body、shell 工具实为 Git Bash、`/api/config/shell` 不含 bash、默认端口 28894、`service.json` 未设保护 DACL | **已证平台差异** | 强：这些是 Windows 独有形态，Mac 无法复现 |
| `service.json` 的 ACL/权限模型（0600 vs 继承 DACL）、进程与端点归属检查方式（lsof vs `Get-NetTCPConnection`） | **平台差异（实现层）** | 强 |

---

## 6. 第六轮补证（本轮新增的两项，均无模型消耗）

| 实验 | 结果 | 证据 |
| --- | --- | --- |
| **多附件预算口径**（审阅 §2“附件”边界） | 上限是**每文件** 20,971,520 B；10×2 MiB（合计 20 MiB）与 2×8 MiB 都 200，**没有请求级总量上限**；混入一个 24 MiB → 整请求 400 且**不产生消息**（无部分生效）；同一文件挂两次**不去重**（各存一份 base64）；50 个 1 KiB 文件通过；含 16 MiB 附件的会话一次 `limit=50` 读回 **22,370,421 B** | `logs/ext19_multi_attach.json`（隔离实例 28936，2.2.2，样本 n=5 组） |
| **原生回包形状** | 写响应 `{id, sessionID, time, type, payload{text, files[]}, delivery}`；列表与单条读回 `{id, time, text, files[], type}`——**没有 payload**；单文件 1 MiB + 2 KiB 时读回 1,402,618 B（附件确实在顶层）。空白正文 + 一个附件是合法最小载体（200） | `logs/ext20_reply_shape.json`（n=3 条读路径） |

两项都在**本轮自有隔离实例**（端口 28936，`OPENCODE_DISABLE_AUTOUPDATE=1`，`debug paths` 已证明目录隔离，写实验前完成核对）上执行；只操作自建会话，测后删除会话、终止本轮 cmd 树、删除测试根。**未停止、未重启用户服务，未改用户配置/ACL/更新策略，未消耗任何真实模型回合。**

---

## 7. 交付物

| 路径 | 内容 |
| --- | --- |
| `windows-closeout-20261031.md` | 本报告（收口 + 三态清单 + 归因 + 修正索引） |
| `bundle/00-MANIFEST.json` | 包清单：每项作用、sha256、排除项、脱敏证明 |
| `bundle/01-results.json` | results.json（五轮结构化事实） |
| `bundle/02-openapi-2.2.0.json` / `03-openapi-2.2.2.json` | 实际 OpenAPI 原文 |
| `bundle/04-schema-subset.json` | 首批 24 操作 / 65 schema 子集 + 2.2.2 相对 2.0.22 的新增 schema 原文 |
| `bundle/05-pagination.json` | 分页的**请求 / 响应 / token 解码 / 终止条件 / 边界与陷阱** |
| `bundle/06-attachments.json` | 附件 **URI 形态、原生回包形状、体积与上限口径、MIME 嗅探** |
| `bundle/07-restart.json` | 重启前后**身份、凭据是否变化、pending/表单/saved 是否保留**（5 样本） |
| `bundle/08-form-permission.json` | form/permission 的 **sessionID、location、终态、错误码语义、并发结果** |
| `bundle/09-other-facts.json` | 隔离、认证、事件流、队列、shell action、路径语义、运行控制观测 |
| `bundle/scripts/` + `bundle/10-scripts-README.md` | 33 个独立复现脚本与复现纪律（不依赖任何产品仓库） |

不包含：任何 `service.json` 原文、密码或 Authorization 头、用户真实会话标题/目录、附件 base64 内容（只留长度与键路径）。校验：`probes/verify_round4.cjs` 对 `bundle/` 的结果是 **10 个 JSON 全部可解析、0 用户名 / 0 主机名 / 0 密码字段**。

---

## 8. 给主 Agent / Mac 侧的接口（不含裁决）

1. §4-B 的 13 条是**事实性修正**，其中 2 条（M5 语义、ACL 收紧）我已按审阅 §3-8 收回原先带产品倾向的措辞，只保留“事实 + 待用户裁决”。
2. **未完成且应由 Mac 跑的项已集中到 §9**（含每项的动作、判定标准与归属理由）；§4-C 只保留事实性的“尚未确认”清单，勿在两处重复维护。
3. 源码契约回放、P1 缺陷修复、合并判断不在本轮范围，也不在本报告结论内。本报告不构成 Windows 全链验收，不构成 G1 或双平台产品验收通过。

---

## 9. 交回 Mac 侧的执行清单（本轮未完成部分的归属建议）

定位说明：下列每一项**都不是“Windows 侧失败”**，而是①Windows 无法单独定案，或②按本轮目标明确不属于探测范围（源码回放、产品验收、合并判断）。审阅 §5 的顺序成立：**先修 P1 缺陷，再谈真实 Mac 验收**；本节只提供“要跑什么、怎么判”的可执行清单。

### 9.1 P0-A 契约离线回放（只有 Mac 有 batch1 代码，必须由 Mac 做）

用本包 `bundle/05~08` 的夹具回放 `codex/opencode-native-batch1` 的发现/投影/动作/答题解析。优先这四条，因为它们在 Windows 侧已有确定行为、能直接判代码对错：

| # | 夹具 | 要验证的代码假设 | 判定标准 |
| --- | --- | --- | --- |
| A1 | `bundle/08-form-permission.json#fieldContract.rulesSummary` | “必答集 = `required:true` ∧ `when` 适用”；合法跳过＝**省略键** | 代码若把空串当跳过、或把全部 `required:true` 一律当必答（忽略 `when`），即缺陷：服务端对前者回 400 `Missing required form field`，对后者回 400 `Form field is not active` |
| A2 | `bundle/05-pagination.json#termination` | 分页终止条件 | 只以“cursor 缺失”判完整是缺陷：**空页仍返回 cursor**；必须 `data.length===0` 判停 + 无进展保护（`cursor[...]` deepObject 会被静默忽略并反复返回同一页，正是“假完整”来源） |
| A3 | `bundle/06-attachments.json#nativeReplyShape` | user 消息形状 | 只读 `payload.files` 是缺陷：读回是**顶层 `{text, files}` 且无 payload**；会表现为“附件数 0 / 体积却 1.4 MB” |
| A4 | `bundle/07-restart.json#identity` | 代际判定 | 任何“密码变化＝服务重启”的逻辑是缺陷：Windows 5 样本密码不变；只能用 service id / PID / 启动事实 |
| A5 | `bundle/08-form-permission.json#permissionTerminalStates.rules` | 已定案的错误码 | 把审批的 404 直接翻译成“桌面已答”是缺陷：审批二次 reply 与“请求不存在/会话已删”**同为 404**，必须回读归因 |

### 9.2 P0-B 四条“疑版本差异”必须在 Mac 当前版本复跑（跑完前不得写入共同契约）

Windows 侧证据只到 2.2.2，Mac 基线是 2.0.22；下面四条**归因未定**，谁先复跑谁定案：

| 待定性 | Windows 2.2.2 已证 | Mac 要做的动作 | 结果如何解释 |
| --- | --- | --- | --- |
| B1 重启是否换凭据 | 5 样本：端口/id 除 id·PID 外，**密码 hash 不变**，旧密码在新代际仍 200 | 固定版本隔离实例重启 3 次，比较密码 sha256 前缀（不落原文） | 也变了→Mac 原结论保留、设计写“可能变可能不变”；不变→设计 §3.1 必须改为“按代际事实重连”，且不得用“密码变了”当重启探测器 |
| B2 是否存在 `idle:failed` | 有（配 `session.execution.failed.error.type`） | 触发一次必然失败的回合（错模型或超上下文） | 无→终态枚举需按版本分支；有→共同补第三终态与失败原因取法 |
| B3 `when` 是否拒绝前向引用 | 创建即 400 `must reference an earlier field` | 原生 `POST .../form` 造一个引用后续字段的表单 | 400→适用集可顺序确定性求值（可放宽“见 when 即只读”）；接受→必须保留“不猜”降级分支 |
| B4 queue 是否同链消费 | 自然收尾自动消费（1.87s），打断后不消费 | 一条短 prompt + 一条 `delivery:queue`，数 `idle` 个数 | 只有 1 个 idle→同一条执行链（M5 无安全插入窗口）；2 个 idle→存在回合边界，**会改变 M5 结论** |

### 9.3 P0-C 真实 Mac 产品验收（审阅 §5 要求，且 Windows 侧根本没有产品代码）

发现/绑定 → 收发 → 附件 → 队列 → 审批与整组问答 → 换代际 → 丢回执核对，全程真实 service + 真实手机 + 真实隧道。含两项 Windows 只能到协议层的：卡片 `session_v2.id` ↔ 原生 id 的**端到端**对账、桌面切走前台后手机仍操作所选会话。验收前不得把 §2 的任何一条当作产品已交付。

### 9.4 P1-D 需要上游能力或需要用户裁决（探测不赋予授权）

1. **M5 回合级打断**：需要 OpenCode 提供按 turn/message 定位的停止接口（现状只有 `sessionID` + `resume`）。**不得由我们把总需求改写成“会话级停止”当作已满足**；是否接受不同语义由用户决定。
2. **是否放开 `always`、扩题型、放权限写入**：审阅 §3-8 已明确不属于本报告可自动采纳的范围。
3. **Windows 凭据 ACL / 更新器 pin / 默认端口策略**：属产品与用户环境决定；本轮只登记事实（默认继承允许其他本地/域 SID 读取 `service.json`），且**未修改任何用户 ACL 或更新策略**。
4. **20 MiB 上限可否配置**：需要动配置面，获批后再测。

### 9.5 P1-E 协议级但本轮未做的项（标注哪边能做）

| 项 | 建议由谁做 | 本轮为何没做 |
| --- | --- | --- |
| `always` 的 glob 语法边界（`**`、`?`、大小写、跨 project 覆盖顺序） | **两侧皆可，且无需模型**（native create → reply always → `GET saved` → `PATCH/DELETE` 复原） | 收口轮只补“材料确有缺口”的两项，其余登记进清单 |
| ≥4 端同时竞答、queue 跨端同时消费/撤回 | 两侧皆可（无需模型可测 form/审批；queue 需真实回合） | 三端形态已稳定，边际价值低 |
| `octet-stream`/`data:` 附件在各模型上的可接受性 | Mac（自带模型凭据即可） | 不消耗用户付费套餐回合 |
| 真实 agent 会否生成 `external` / `options:[]` 的 `frm_` | **Mac 更合适**（Mac 曾真实复现 question 工具；Windows 侧仅成功 1 次且形态不含） | 需真实模型回合，属“可少量但要花额度”的一档 |
| 在飞旧响应跨代际混流 | Mac（结论要落到代码归属，协议侧只能证“旧凭据仍可用”） | 需要产品层判定才有意义 |
| 手机/隧道分段耗时 | 必须真机（Mac 或联合验收环境） | 本机无手机链路 |
| `/api/experimental/session/{id}/terminal*` 与 `capabilities.persistentPty` 能力面 | Windows 后续可做（与屏读兜底相关） | 本批不依赖屏读，审阅也未列为首批范围 |
| saved 规则在**版本升级**后是否兼容 | 需批准升级动作后才做 | 纪律禁止升级/降级 |

### 9.6 回填要求

上述任一项在 Mac 侧跑完后，请把结果**回填进本报告 §2 索引表**（新增列：Mac 版本 / 样本数 / 证据文件），并同步修订 §4 的归因；凡 Windows 与 Mac 结论不一致的条目，一律在 §5 标为“版本差异待定性”而不是直接改写对方结论。
