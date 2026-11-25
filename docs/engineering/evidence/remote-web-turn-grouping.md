# 远程 Web 回合分组事实取证（T15）

- 任务：远程 Web 改版 T15「取证并补齐可兼容的回合事实」。
- 代码基线：`445f0b89`（T14）之后的本地工作区；本文件不声称任何真机复测。
- **环境声明**：本机没有可操作的 ZCode / Codex Desktop 宿主。本文的「实机」均指
  **仓内已有的脱敏实机夹具**（探针此前采集），不是本次重新抓取；凡是必须由真机
  实时帧、真实终止/失败/插话/子代理样本才能确认的项，一律标 **未验**。
- 本文把「公开协议可供参考」与「兔维斯实际拿到的投影」分开写。公开协议字段
  不能直接当成兔维斯 Web DTO 的字段；反过来，Web DTO 没有的字段也不能从公开
  文档补出来。

## 0. 结论速览

| 来源                                                                   | 会话身份 | 回合稳定标识                              | 活动归属                  | 内容类别                                              | 真实终态                                                         | 可选耗时                                         | 外层折叠启用结论                                                |
| ---------------------------------------------------------------------- | -------- | ----------------------------------------- | ------------------------- | ----------------------------------------------------- | ---------------------------------------------------------------- | ------------------------------------------------ | --------------------------------------------------------------- |
| Codex Desktop（canonical 投影）                                        | 可       | 可（`turnId`）                            | 可（item 内联在 Turn 内） | **部分**（正文可；执行项内容/插话/计划/子代理不完整） | 源可证；T15 前 Web 投影漏字段，T15 以可选 `turnStatus` 补齐      | 源有字段；语义/覆盖未验，未投影                  | **不启用产品外层折叠**：身份与终态够；**内容覆盖不足**；见 §2.7 |
| ZCode（本地库正文）                                                    | 可       | **不可**（无回合 ID；`seq` 只是页内序号） | 只能按连续条目猜连续段    | 可（文本/思考/工具调用；无工具结果/计划）             | **不可**（尾部倒扫是启发式；官方终态在另一条链路且不可回连正文） | 无可靠来源（part 时间戳不可靠；model-io 非常驻） | **不启用**：缺回合身份、缺可回连终态；见 §3.6                   |
| 通用消息源（八工具统一 `SessionMessage`，含 Codex CLI / ZCode 正文页） | 会话可   | **无**                                    | 无                        | 有（按 kind）                                         | 无（`SessionMessage` 无终态）                                    | 仅 `ts`，非回合耗时                              | **不启用**；`seq` 不得当身份，见 §4                             |

一句话：**本轮没有任何来源同时满足「稳定回合身份 + 可靠终态 + 足够内容覆盖」**。
T16 应按计划只交付共享样板/组件与样例，产品继续沿用逐条（逐工具）折叠；等
Codex 执行项投影与真机采样补齐、或 ZCode 出现可回连的回合身份后，再逐来源开闸。

> 术语区分：**活动归属**只回答「消息/事件能否机械地归到某回合」（有稳定 `turnId`
> 即算，本文件对 Codex 判“可”）；**内容覆盖**回答「该回合的执行项、插话、计划、
> 子代理是否被投影并可见」（本文件判“部分/不足”）。前者可靠不等于后者完整，
> T16 不应把“内容覆盖不足”误读成“turnId 分组不可靠”。

---

## 1. 判定口径

### 1.1 六个事实问题

1. **会话身份稳定性**：同一会话在历史页、实时流、重连/重启后是否同一身份。
2. **回合稳定标识**：是否存在与消息顺序、分页窗口、重连无关的回合 ID。
3. **活动归属**：一条消息/工具事件能否**机械地**归到某个回合（例如消息带稳定
   `turnId`）。只判定归属，不判定该回合的执行项/插话内容是否被投影出来。
4. **内容类别/覆盖**：用户、助手、计划、工具调用、工具结果、子代理是否可区分，
   且是否真正进入 Web 投影可见（与“活动归属”分开：归属可、覆盖仍可能不足）。
5. **真实终态**：completed / failed / interrupted / cancelled / 等待用户 /
   未知，是否有来源事实而不是 UI 推断。
6. **可选耗时**：是否有可靠的回合开始/结束/时长，且完成后不再增长。

### 1.2 外层工作段折叠的门槛（spec §4 / §5）

规格要求接入方必须提供 **可稳定关联的回合身份 + 可靠终态 + 足够的内容覆盖证据**
（执行项/插话/计划/子代理真正可见）才能对相应来源启用外层折叠；缺证据时保留该
来源现有逐条渲染与逐工具折叠。
[规格 §4](../specs/2026-11-22-remote-web-workspace-ui-design.md#L125-L141) ·
[规格 §5](../specs/2026-11-22-remote-web-workspace-ui-design.md#L141-L151)

### 1.3 证据等级（本文统一使用）

| 标记                        | 含义                                                                    |
| --------------------------- | ----------------------------------------------------------------------- |
| **OBSERVED（仓内）**        | 仓内脱敏实机夹具，形态来自真实探针；本次未重新抓取、未连宿主            |
| **DERIVED（仓内）**         | 由 OBSERVED 夹具定向派生（删字段/改状态），用于负例                     |
| **CODE/STATIC（仓内文档）** | 对安装包/仓库源码的只读静态核对记录，不是运行时帧                       |
| **PUBLIC**                  | 上游公开仓库/文档；本机网络不可用，本文只引用仓内已记录的固定提交与行号 |
| **TUVIS-PROJECTION**        | 兔维斯当前实际读取/下发的字段（代码事实）                               |
| **未验**                    | 本机无宿主或仓内无样本，必须后续真机确认                                |

### 1.4 `seq` 不是回合标识

通用消息 `SessionMessage.seq` 是**返回数组内**的递增号；`finalize` 在尾部截取后
从 0 重排。翻页/加大 limit 会让同一条消息换 `seq`，因此不能用于回合身份或跨页
展开状态键。[SessionMessage](../../../src-tauri/src/remote/content.rs#L31-L50) ·
[finalize](../../../src-tauri/src/remote/content.rs#L361-L371) ·
[ZCode 尾窗重排测试](../../../src-tauri/src/remote/content.rs#L2705-L2726)
前端现有折叠状态正是按 `seq` 存的（`expandedOverride`），这也是外层折叠不能
沿用通用 `seq` 的原因。[SessionDetail 折叠键](../../../src/mobile/SessionDetail.tsx#L1131-L1135)

---

## 2. Codex Desktop（canonical `conversationState` 投影）

### 2.1 来源与版本范围

Codex Desktop 的真实读链不是公开 App Server 协议，而是 Desktop IPC 的
`thread-stream-state-changed` 快照/增量里的 `conversationState`，其中正文在
`turnHistory.history` 的 canonical 实体上。仓内金样由只读探针直连
`~/.codex/ipc/ipc.sock` 采集后脱敏。

| 版本/平台                | 证据                           | 覆盖内容                                                                                                                 |
| ------------------------ | ------------------------------ | ------------------------------------------------------------------------------------------------------------------------ |
| macOS `26.1013.40934`    | OBSERVED，`observed/README.md` | 完整 canonical 快照、`load-complete-history` 前后、start-turn                                                            |
| macOS `26.1013.31256`    | 仓内报告记录                   | 同构实体形态（旧报告）                                                                                                   |
| Windows `26.1013.4894.0` | OBSERVED                       | 10 Turn / 28 消息，含 `commandExecution` item、审批                                                                      |
| Windows `26.1016.6573.0` | OBSERVED/DERIVED               | 官方方法表、审批 decision 闭环                                                                                           |
| macOS `26.1021.31345`    | CODE/STATIC                    | `app.asar` 结构片段（F01—F08）                                                                                           |
| 生产 profile 登记        | `profile.rs` shipped 表        | `26.1013.3656.0`、`26.1013.4894.0`、`26.1016.6573.0`、`26.1013.31256`、`26.1013.40934`、`26.1016.51333`、`26.1016.61520` |

来源：[OBSERVED README](../../../src-tauri/tests/fixtures/codex-desktop-ipc/observed/README.md#L1-L20) ·
[Windows 6573](../../../src-tauri/tests/fixtures/codex-desktop-ipc/observed/README.md#L64-L93) ·
[shipped 表](../../../src-tauri/src/services/codex_desktop_ipc/profile.rs#L276-L289)

### 2.2 六个事实逐项

| 事实            | 来源字段/路径                                                                                                                             | 兔维斯读取（代码）                                                               | Web 投影（T15 前）                                                              | 结论                                                                                    |
| --------------- | ----------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------- | ------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------- |
| 1. 会话身份     | `ThreadKey{hostId,threadId}`；`threadId` 是 Desktop conversation id                                                                       | `types.rs`；镜像绑定 lease                                                       | `ThreadProjection.threadId`                                                     | **可**。金样重放快照后 id/顺序不变                                                      |
| 2. 回合稳定标识 | Turn 实体 `turnId` 字段（map key 不可解析，`tail:` 键尾 UUID 可与实体不同）                                                               | `HistoryView::turns()` 按 `entries[].value` → 实体 `turnId` 认领                 | `ProjectedMessage.turnId`                                                       | **可**。尾窗与历史页共用同一个完整 canonical 投影器；分页只切消息，不重编号             |
| 3. 活动归属     | 每个 Turn 的 `items[]` 内联对象                                                                                                           | `project_full_messages` 逐 Turn 遍历                                             | 每条消息带 `turnId`                                                             | **可（仅指机械归属）**。item 不跨 Turn 共享；同 turnId 多副本冲突时状态判定放弃（不猜） |
| 4. 内容类别     | item `type`：`userMessage` / `agentMessage` / `reasoning` / `error` / `commandExecution` / `imageGeneration` / `fileChange` / `imageView` | `kind` 保留原始 type；role 映射见右                                              | `role` + `kind` 原样下发；`commandExecution` 等未知项落 `[unsupported item: …]` | **部分（内容覆盖不足）**。用户/助手/错误可；执行项参数/结果、插话、计划、子代理不完整   |
| 5. 真实终态     | Turn 实体 `status`：`inProgress` / `completed` / `failed` / `interrupted` / `cancelled`                                                   | `HistoryView::turn_status`；`turn_is_terminal` 只认 completed/failed/interrupted | T15 前只有线程级 `runtimeStatus` 与 `activeTurnId`，**无逐回合状态**            | **源可证；T15 以可选 `turnStatus` 补齐**（见 §2.6）。未知/冲突为 Null，不映射成功       |
| 6. 可选耗时     | Turn 实体 `durationMs`、`turnStartedAtMs`、`finalAssistantStartedAtMs`、`firstTurnWorkItemStartedAtMs`、`agentMessageCompletedAtMsById`   | 目前仅作为“非正文元数据”列入 observation 忽略表                                  | 未投影                                                                          | **有源字段；语义/覆盖未验，暂不投影**。T16 可继续省略时长                               |

> 口径：第 3 行的“可”只表示**消息能机械归到回合**（`turnId` 稳定），不表示第 4 行
> 的执行项/插话/计划/子代理已经以可用形态显示。Codex 的 `turnId` 分组本身可靠；
> 外层折叠不启用的原因是**内容覆盖不足**，不是归属不可靠。

代码证据：

- `ThreadKey` / `ThreadProjection.threadId`：[types.rs](../../../src-tauri/src/services/codex_desktop_ipc/types.rs#L12-L17)、
  [ThreadProjection](../../../src-tauri/src/services/codex_desktop_ipc/types.rs#L513-L522)
- Turn 实体按 `turnId` 认领、`status` 读取：[history_view.rs](../../../src-tauri/src/services/codex_desktop_ipc/history_view.rs#L176-L200)、
  [TurnRef](../../../src-tauri/src/services/codex_desktop_ipc/history_view.rs#L309-L321)
- 同 turnId 多副本的状态歧义处理：[history_view.rs](../../../src-tauri/src/services/codex_desktop_ipc/history_view.rs#L202-L230)
- 单一完整投影器（尾窗/历史页共用）：[project_full_messages](../../../src-tauri/src/services/codex_desktop_ipc/mirror.rs#L2865-L2870)、
  [messages_page](../../../src-tauri/src/services/codex_desktop_ipc/mirror.rs#L2160-L2185)
- item 类别映射：[mirror.rs](../../../src-tauri/src/services/codex_desktop_ipc/mirror.rs#L2953-L2991)
- 终态门：[turn_is_terminal](../../../src-tauri/src/services/codex_desktop_ipc/mirror.rs#L1634-L1645)
- 线程级状态：[runtime_status](../../../src-tauri/src/services/codex_desktop_ipc/mirror.rs#L2751-L2782)
- 耗时字段的实机存在：[observation.rs](../../../src-tauri/src/services/codex_desktop_ipc/observation.rs#L958-L974)
- 金样里 `durationMs=112317`、`turnStartedAtMs=1792251473000`、`finalAssistantStartedAtMs=1792251585000`
  等值（OBSERVED 结构 / SYNTHETIC 值）：`canonical-after-load.sanitized.json`

### 2.3 采样覆盖（8 类场景）

| 场景                   | 证据状态                       | 说明                                                                                                                                                                                                                                                                                                                                                                                                              |
| ---------------------- | ------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 正常结束               | **仓内 OBSERVED**              | `canonical-before/after-load` 的 3 个 Turn 均为 `completed`；Windows 4894 快照同构；T15 新增金样测试断言逐消息 `turnStatus=completed` 且重放不丢                                                                                                                                                                                                                                                                  |
| 终止（stop/interrupt） | 仅代码/测试，**未验真机样本**  | `turn_is_terminal` 认 `interrupted`；镜像测试与打包产物静态证据存在；仓内无 OBSERVED interrupted 金样                                                                                                                                                                                                                                                                                                             |
| 失败                   | 仅代码路径，**未验真机样本**   | `runtime_status` 会把 `failed` Turn 计入 failed；仓内无 OBSERVED failed 金样                                                                                                                                                                                                                                                                                                                                      |
| 等待用户（审批/问答）  | **部分 OBSERVED**              | Windows 6573 有真实 command approval 闭环；但 pending 卡在 Web DTO 里**没有 turnId**，不能归到回合；Turn 也没有“waiting”状态值                                                                                                                                                                                                                                                                                    |
| 同一回合插话           | 代码已接入；**真机未验**       | 方法/字段已接入：`thread-follower-steer-turn` 在 profile 方法表（`profile.rs:120`），adapter 的 `AsyncAnswerRoute::ActiveSteer` 分支派发（`adapter.rs:7896-7955`）；`steeringUserMessage` 在答案关联路径被识别（`mirror.rs:1278`、`async_question.rs:435`）。真实缺口仅是**正文渲染**：`project_full_messages` 没有 steering 分支，落入 `other` 的 `[unsupported item: steeringUserMessage]`；队列 steer 行为未验 |
| 子代理                 | **未验**                       | 仓内 canonical 金样没有子代理 item；公开 App Server 有 collab 相关概念，但不能证明 Desktop canonical 形态                                                                                                                                                                                                                                                                                                         |
| 历史页重排             | 结构性验证，**真机未重启复核** | `messages_page` 复用同一完整投影器，游标是消息 id；T15 新增“尾窗与历史页身份/状态一致”和“状态迁移不让 token 失效”用例；现有分页测试覆盖不重复/不跳过                                                                                                                                                                                                                                                              |
| 实时重连               | 结构性验证，**真机未验**       | SSE snapshot/GET 都来自同一镜像；金样重放快照 id 稳定；`useCodexThread` 有 SSE→poll 降级与代际守卫；Desktop 重启恢复未实测（夹具 README 已申报）                                                                                                                                                                                                                                                                  |

插话证据：[f03-answer-route-static.json](../../../src-tauri/tests/fixtures/codex-desktop-ipc/observed/20261026-macos-followup/f03-answer-route-static.json#L1-L45)

### 2.4 公开协议 vs 兔维斯实际投影

| 面       | 公开协议/文档                                                                                                                            | 兔维斯实际                                                                                                                        |
| -------- | ---------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------- |
| 回合事件 | Codex App Server 文档有 `turn/started`、`turn/completed`、`item/*`，可区分完成/中止/失败                                                 | Desktop IPC 读的是 `conversationState.turnHistory`，不是这组事件；不能把 App Server 枚举当 Desktop canonical 字段证据             |
| 计划     | 公开协议有 `turn/plan/updated` 与 Plan 文本 item                                                                                         | Desktop canonical 金样未出现 plan item；`content.rs` 的 `<proposed_plan>` 升格只服务 Codex rollout（CLI）线路，不服务 Desktop IPC |
| 插话     | Desktop 打包产物有 `thread-follower-steer-turn` 方法，乐观条目带 `targetTurnId` / `targetTurnStartedAtMs`；该方法已在 profile 表并可派发 | 答案关联路径识别 `steeringUserMessage`；**正文投影**未渲染 steering item（落 `[unsupported item]`）；队列 steer 行为未验          |
| 版本     | 公开文档不绑定 Desktop build                                                                                                             | 仓内只对上述 build 有实机/静态证据；未知 build 走证据/探测，不猜                                                                  |

公开 App Server 记录：[调研 §1](../../engineering/evidence/2026-11-22-remote-web-ui-research.md#L53)
（本机无法重新拉取上游链接，行号引用以仓内记录为准）。

### 2.5 已知缺口（Codex Desktop）

1. **执行项内容没有真正投影**：`commandExecution` 只落成
   `[unsupported item: commandExecution]` 的系统文本，参数/输出/item 状态都不在
   Web DTO；`fileChange` / `imageView` / `imageGeneration` 只出附件卡片。
   [mirror.rs 类别映射](../../../src-tauri/src/services/codex_desktop_ipc/mirror.rs#L2953-L2991) ·
   [unsupported 分支](../../../src-tauri/src/services/codex_desktop_ipc/mirror.rs#L2986-L2989)
2. **插话 item 未渲染（不是完全不识别）**：`steeringUserMessage` 已在答案关联路径
   识别（`mirror.rs:1278`、`async_question.rs:435`），steer 方法也在 profile/派发链
   （`profile.rs:120`、`adapter.rs:7896-7955`）；但 `project_full_messages` 没有 steering
   渲染分支，正文仍落 `[unsupported item: steeringUserMessage]`。队列 steer 行为未验。
3. **计划/子代理未验**：canonical 层没有仓内样本；不能从公开协议补。
4. **等待用户卡不带回合归属**：`PendingView` 没有 `turnId`（虽然 pending 原始
   params 里有 `turnId`/`itemId`，投影没下发）。
5. **耗时未投影**：`durationMs` 等字段在源里出现，但语义（是否含等待、是否所有
   build 都有）未验；按规格“缺可靠时长省略”处理。
6. **`cancelled` 的终态门不一致**：正文补丁观察把 `cancelled` 当终态，镜像的
   `turn_is_terminal` 只认 completed/failed/interrupted；若消费 `turnStatus` 需要
   显式决定 `cancelled` 的展示，不可默认成功。
7. **采样缺口**：真实终止、失败、插话、子代理、Desktop 重启恢复均未验。

### 2.6 T15 兼容投影（实际改动）

**判定**：源已证明 Turn 实体有 `status`，而 T15 前的 Web 投影只下发
`turnId`；这是**已证明的投影缺口**。因此新增一个可选字段，不改 Desktop IPC
协议、不改任何写语义。

**字段**：`ProjectedMessage.turnStatus?: string`（Rust `turn_status: Option<String>`，
camelCase，`serde(default, skip_serializing_if = "Option::is_none")`）。

- 逐消息携带，而不是单独下发回合数组：尾窗和历史页都能直接按 `turnId` 分组，
  不需要额外的无界 Turn 列表，也不需要改分页协议。
- 只在回合状态**无歧义**时下发：同一 `turnId` 的多副本缺状态或状态冲突 → `None`；
  缺 `status` → `None`。[unambiguous_turn_statuses](../../../src-tauri/src/services/codex_desktop_ipc/mirror.rs#L2836-L2863)
- 原样标量：`completed` / `failed` / `interrupted` / `cancelled` / `inProgress`
  都原样透出；**不映射成成功/失败**。未知值原样，消费方必须白名单。
- **有界化**：与 `kind` / `turnId` 同一纪律，超长 `status` 在投影前经 `bounded_id`
  换成 `sha256:<hex>` 稳定摘要（常规短值原样），避免单个畸形状态被逐消息复制后
  击穿尾窗/历史页预算。16 MiB 畸形状态用例见
  `oversized_turn_status_is_bounded_before_tail_and_page_budgets`。
- **不进入内容指纹/历史页 token**：[fingerprint_message](../../../src-tauri/src/services/codex_desktop_ipc/mirror.rs#L2629-L2646)
  没有该字段。因此回合从 `inProgress` 转终态不会让已翻出的历史页失效。
- 旧载荷缺字段 → `None`；旧客户端结构体（不认识该字段）反序列化新载荷仍成功。
  **说明**：这两个方向只是 serde 向后兼容性证据，不构成产品行为或真机证据，也
  不参与启用结论。
- **T16 新鲜度警告**：正因为状态不进入历史 token，客户端缓存的更早历史页与
  retained 消息可能保留旧的 `turnStatus`（例如仍是 `inProgress`），直到被新页/
  尾窗覆盖。当前无消费者；T16 若读取，必须限定“当前尾窗中同 id 的最新值”或等价
  新鲜度规则，不得把缓存状态当实时终态。

**红灯/绿灯证据**：

- 红灯：先加集成用例
  `turn_status_is_projected_per_message_and_never_guessed`，在字段实现前运行
  `cargo test --test codex_desktop_ipc turn_status_is_projected_per_message_and_never_guessed`，
  失败于断言 `left: Null, right: String("completed")`（`tests/codex_desktop_ipc.rs`）。
- 绿灯：实现后同一用例通过；另加：
  - `turn_status_field_is_backward_compatible_in_both_directions`（旧载荷 → None；
    旧客户端忽略新字段；**仅 serde 兼容性证据，不计入产品验收**）；
  - `turn_identity_and_status_agree_between_tail_and_history_page`（尾窗/历史页
    同一消息的 `turnId`/`turnStatus` 一致；重复取页不重复）；
  - `turn_status_transition_does_not_invalidate_history_pages`（inProgress →
    completed，旧 token 仍能读同一页，同一消息读到新状态）；
  - `observed_golden_turn_status_is_projected_and_survives_reload`（真实金样
    3 个 completed Turn；load-complete-history 重放后不丢/不变）；
  - `oversized_turn_status_is_bounded_before_tail_and_page_budgets`（16 MiB 畸形
    状态有界为摘要；尾窗/历史页均落在各自 1 MiB 预算内）。
- 前端兼容：`tests/mobile/codexIpcApi.test.tsx` 新增 `turnStatus` 归一化用例；
  缺省/空串/脏类型不产生任何终态结论（`undefined`，不是 `null`，也不是成功）。

**未做**：没有产品 UI 使用该字段；没有改任何发送、终止、审批、队列或 SSE 契约。

### 2.7 启用结论（Codex Desktop）

- **身份/活动归属**：满足。`threadId` + `turnId` 稳定，尾窗/历史页/重放快照一致；
  每条消息都能机械归到回合。**这不表示执行项已经可见**。
- **终态**：源满足，T15 后 Web 投影也可见（原始状态；消费方白名单）。
- **内容覆盖**：**不足**。执行项（工具调用参数/结果）没有真正投影；插话 item
  没有渲染分支；计划、子代理未验；等待用户卡不归属回合。把这些条目折进外层会让
  用户看不到本来就不完整的内容，违反「无法可靠归属时保留原顺序/原逐工具折叠」。
  注意：问题不是 `turnId` 分组不可靠，而是**被分组的执行内容覆盖不足**。
- **结论**：Codex Desktop **本轮不启用产品外层折叠**。T16 可用 T15 的
  `turnId` + `turnStatus` 做共享组件和样例，但产品折叠仍按逐条/逐来源降级。
  若后续要启用，至少先补齐：执行项结构化投影、插话 item 正文渲染、等待卡回合
  归属，以及终止/失败/子代理/重启的真机样本。

---

## 3. ZCode

### 3.1 必须分开的三条链路

| 链路                 | 数据                                                                                             | 兔维斯接入                                                                            |
| -------------------- | ------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------- |
| A. 本地库正文        | `~/.zcode/cli/db/db.sqlite` 的 `session` / `message` / `part` 表（无文档私有格式）               | `remote/content.rs` 的 ZCode 读取器；手机对话正文走这里                               |
| B. 官方控制/事件投影 | 官方订阅帧（snapshot/deltas、`turnHeader` 等）                                                   | `services/zcode_control` → `SessionView`（pending/control/queue/`executionTerminal`） |
| C. 公开仓库协议      | `zai-org/ZCode` v3.18.2 固定提交 `fec9759` 的 `packages/shared/src/zcode-protocol-v4/rows.ts` 等 | 只作公开参考；本机未拉取上游，引用仓内调研记录                                        |

三条链路**没有共同回合身份**：A 的正文没有回合 ID；B 的 `turnHeader` 有可选
`sourceCommandId`，但与 A 的消息没有连接键；C 的 `workSegments` 是 v3.18.2 的
公开实现，未在本机已取证的 3.16.2.8769 上确认。

### 3.2 六个事实逐项（ZCode）

| 事实            | A 本地正文                                                                                                                                       | B 官方控制投影                                                                                                                                                                   | C 公开协议（参考）                           | 兔维斯 Web 可见                                         | 结论                                                      |
| --------------- | ------------------------------------------------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------- | ------------------------------------------------------- | --------------------------------------------------------- |
| 1. 会话身份     | `session.id`（`sess_` UUID / `session_` hex 两型）；子代理另有 `parent_id`                                                                       | `TargetKey{sessionId}` + 订阅代际                                                                                                                                                | —                                            | 会话卡片 id、`SessionView.sessionId`                    | **可**（会话级）                                          |
| 2. 回合稳定标识 | **无**。`message.id` 是库内私有 ID，不上 wire；`step-start`/`step-finish` 只是边界 part，现有读取器只认 `type`/`reason`，未见可回连业务的回合 ID | `turnHeader` 行有可选 `sourceCommandId`；`turn.started`/`turn.completed` 静态记录含 `inputId/resultType`                                                                         | v3.18.2 回合头/`workSegments` 有触发消息身份 | 正文 DTO 只有 `seq`（页内序号），无 `turnId`/消息 id    | **不可**：正文与官方终态不能回连                          |
| 3. 活动归属     | 只能按连续条目拼“连续段”；`step-finish` 懒落库、时间戳不可靠                                                                                     | `executionTerminal` 只属于“产生它的那一帧增量”                                                                                                                                   | 公开实现按触发消息身份细分段                 | 无                                                      | **只能猜**，不满足                                        |
| 4. 内容类别     | `user` / `assistant` / `thinking` / `tool-call`；**无 tool-result、无 plan**；工具结果不解析                                                     | pending/control/queue/selection 各自结构化                                                                                                                                       | 回合头/tool/mcp_tool 等展示树                | 通用 `SessionMessage.kind`                              | **部分**                                                  |
| 5. 真实终态     | 无权威终态。尾部倒扫（`step-finish`/正文/工具在途）是启发式，用于看板状态                                                                        | `turnHeader.state`：`completedSuccess`→success、`completedInterrupted`→cancelled、`failed`→failed；仅当一帧内恰好一个终态且 revision 前进才进 `executionTerminal`；snapshot 清空 | 回合头状态/`activeMs`                        | 正文页没有终态；控制页的 `executionTerminal` 是瞬时事实 | **不可用于正文分组**：重连/重进 GET 后为 None，且无回连键 |
| 6. 可选耗时     | part 时间戳不可靠；`cli/rollout/model-io-*.jsonl` 有 `durationMs` 但默认精简保留、非常驻数据源                                                   | `executionTerminal.revision` 只是版本，不是时长                                                                                                                                  | v3.18.2 回合头 `activeMs`/开始结束时间       | 无                                                      | **无可靠来源**（本机 3.16.2.8769 未验 `activeMs`）        |

代码证据：

- 本地库正文 DTO 只有 `seq`：[content.rs](../../../src-tauri/src/remote/content.rs#L31-L50)
- ZCode 正文投影只映射 user/assistant/thinking/tool-call；step-start/step-finish
  明确不产出条目：[content.rs](../../../src-tauri/src/remote/content.rs#L640-L690)
- `step-start`/`step-finish` 的看板含义（TurnStart/TurnEnd、`reason=tool-calls`）：
  [zcode_parser.rs](../../../src-tauri/src/monitor/zcode_parser.rs#L787-L845)
- 落库节律（懒 step-finish、子代理期间主会话零写入）：[zcode_parser.rs](../../../src-tauri/src/monitor/zcode_parser.rs#L10-L25)
- 官方 `turnHeader` 最小终态投影：[projection.rs](../../../src-tauri/src/services/zcode_control/projection.rs#L238-L290)
- `executionTerminal` 类型：[types.rs](../../../src-tauri/src/services/zcode_control/types.rs#L1367-L1379)
- snapshot 清除 `executionTerminal`：[projection.rs](../../../src-tauri/src/services/zcode_control/projection.rs#L322-L340)
- 正文 DTO 的 `seq` 重排测试：[content.rs](../../../src-tauri/src/remote/content.rs#L2705-L2726)
- `PendingView` 无 turnId/sourceCommandId：[types.rs](../../../src-tauri/src/services/zcode_control/types.rs#L882-L930)
- 已取证宿主/协议版本：`3.16.2.8769` / wire protocol `3`
  [types.rs](../../../src-tauri/src/services/zcode_control/types.rs#L1417-L1421)
- 静态 schema 证据（`turnHeader.sourceCommandId` 可选；不能假设每次输入都能关联）：
  [G0 静态取证](../../engineering/evidence/codex-desktop-ipc/2026-11-01-zcode-g0-static-evidence.md#L21-L22)
- 安装包静态记录（`turn.started` 含 `inputId/foregroundExecutionId`，
  `turn.completed` 含 `inputId/resultType`，但尚未完整投影）：
  [本地队列设计 §3.2](../../engineering/specs/2026-11-01-zcode-local-queue-and-controls-design.md#L83)
- 公开 v3.18.2 的 `workSegments`/`activeMs`/引导消息开启新工作段：
  [调研记录](../../engineering/evidence/2026-11-22-remote-web-ui-research.md#L37)

### 3.3 采样覆盖（ZCode，8 类场景）

| 场景         | 证据状态                                  | 说明                                                                                                                 |
| ------------ | ----------------------------------------- | -------------------------------------------------------------------------------------------------------------------- |
| 正常结束     | 仓内静态/测试，**真机未验**               | `turnHeader.state=completedSuccess` 有投影测试（合成帧）；本地库 `step-finish(reason=end_turn)` 有测试，但正文无终态 |
| 终止         | 静态/测试，**未验**                       | `completedInterrupted → cancelled` 映射代码存在；无真实终止订阅帧样本                                                |
| 失败         | 静态/测试，**未验**                       | `failed → failed` 映射代码存在；无真实失败帧样本                                                                     |
| 等待用户     | 控制投影有结构化 pending，**未验真机**    | `PendingView` 无回合归属；正文页不会标出“等待”                                                                       |
| 同一回合插话 | 仅公开 v3.18.2，**本机 3.16.2.8769 未验** | 公开实现用触发消息身份开 `workSegments`；本地库正文无对应 ID                                                         |
| 子代理       | 仓内文档/探针记录，**未验本次**           | 子代理是独立 `session`（`parent_id`），主会话在子代理期间零写入；主回合正文里没有子代理段                            |
| 历史页重排   | **已证（测试）**                          | `limit` 变化后 `seq` 从 0 重排；无稳定消息/回合 id                                                                   |
| 实时重连     | **代码已证**，真机未验                    | 控制投影 snapshot 清空 `executionTerminal`；正文 10s 轮询重拉，`seq` 随窗口变                                        |

### 3.4 公开协议 vs 兔维斯实际投影

- 公开协议（v3.18.2）：回合头含开始/结束时间、`activeMs`、可选
  `workSegments`；引导消息可开新工作段，正常结束补齐最后一段。
- 兔维斯已取证宿主（3.16.2.8769）：只静态看到 `turnHeader` 的
  `sourceCommandId` 可选；`workSegments`/`activeMs` **未在**该 build 的订阅帧
  中确认。
- 兔维斯 Web：`SessionView.execution_terminal` 只在一帧里出现一个
  `turnHeader` 终态时短暂携带；它不是历史账本，也不是正文条目的字段。

结论：**不能把公开 v3.18.2 的 `workSegments` 当成 ZCode 当前产品能力**。

### 3.5 已知缺口（ZCode）

1. 正文无 `turnId`、无 stable message id；`seq` 只是页内序号。
2. 官方终态与正文没有连接键：`sourceCommandId`/`inputId` 不进入本地正文投影，
   `message.id` 也不上 wire。
3. `executionTerminal` 不持久：snapshot/重连/GET 后清空，无法支撑历史回合标题。
4. 工具结果不投影；计划/子代理不在主回合正文内。
5. 等待用户卡片不带回合归属。
6. 本地库时间戳不可靠；`durationMs` 只在 model-io 精简日志里，不是稳定源。
7. 版本不一致：已取证宿主 3.16.2.8769 / wire 3，公开实现是 v3.18.2；
   `workSegments` 不能跨版本假定。

### 3.6 启用结论（ZCode）

**不启用**。缺的不是“再补一个可选字段”，而是**源头没有可回连的回合身份和
持久终态**：

- 正文只有页内 `seq`，翻页即变；
- 官方终态在另一条订阅链路，且只在单帧短暂出现；
- 没有 `sourceCommandId`/`inputId` ↔ 正文 message 的连接键；
- 等待/插话/子代理都没有回合归属。

T16 对 ZCode 继续沿用现有逐条折叠（`SessionMessage.kind` + `collapsed`）与现有
操作卡；不要用“连续工具调用段”冒充“回合”。

---

## 4. 通用消息源（八工具统一 `SessionMessage`）

- `SessionMessage` 字段只有 `seq/role/kind/content/ts/toolName/toolArgs/collapsed`，
  **没有消息 id、没有 turn id、没有终态**。[content.rs](../../../src-tauri/src/remote/content.rs#L31-L50)
- `seq` 由 `finalize` 在尾部截取后从 0 重排；前端折叠覆盖表按 `seq` 存。
  [finalize](../../../src-tauri/src/remote/content.rs#L361-L371) ·
  [前端折叠键](../../../src/mobile/SessionDetail.tsx#L1131-L1135)
- 现有 ZCode 测试明确断言 `limit=3` 时尾部三条的 `seq` 重排为 `0..2`。
  [content.rs](../../../src-tauri/src/remote/content.rs#L2705-L2726)
- Codex CLI / rollout 线路同理：`read_codex_thread_with` 产出的消息也没有 turn id；
  `<proposed_plan>` 升格只解决“计划正文”类别，不提供回合身份。
  [Codex APP 线路](../../../src-tauri/src/remote/content.rs#L1540-L1625)

**结论**：通用消息只能保持现有逐条折叠；不得用 `seq` 或“连续过程条目”当回合
身份，也不得据此显示“已工作”完成摘要。

---

## 5. T16 建议（按来源）

| 来源          | T16 可做                                                                    | T16 不可做                                                                              | 原因                                                     |
| ------------- | --------------------------------------------------------------------------- | --------------------------------------------------------------------------------------- | -------------------------------------------------------- |
| Codex Desktop | 共享组件与样例；用 `turnId` + `turnStatus` 做组件级测试；保留现有逐消息渲染 | 产品外层执行段折叠；把 `commandExecution` 占位文本折进“已工作”摘要；把等待/失败藏进折叠 | 执行项内容未投影；插话/计划/子代理未验；等待卡无回合归属 |
| ZCode         | 共享组件与样例；现有逐条折叠回归                                            | 任何按回合分组的 UI；用 `seq` 当键；用 `executionTerminal` 给历史消息补终态             | 无回合身份、无持久终态、无连接键                         |
| 其他通用来源  | 原样保留逐条折叠                                                            | 外层折叠                                                                                | 无 turn id / 终态                                        |

**总建议**：T16 按计划先交付 `TurnActivityGroup` 共享组件与测试样例，产品接入
保持逐工具折叠；在 T17 验收里逐来源登记“未启用原因”。如果后续要把 Codex 作为
首个启用来源，最小补齐顺序是：

1. 执行项结构化投影（至少 `commandExecution` 的参数/结果/状态，或明确产品只
   展示占位摘要的裁决）；
2. 插话 item 的正文渲染（`thread-follower-steer-turn` 方法、答案关联识别与派发
   已存在，缺的是 `project_full_messages` 的展示分支）；
3. 等待用户卡片的 `turnId` 归属；
4. 终止/失败/子代理/Desktop 重启的真机样本；
5. 再决定 `durationMs` 是否可靠到可以展示。

**T16 新鲜度注意**：`turnStatus` 被有意排除在历史页 token/内容指纹之外，因此
客户端缓存页与 retained 消息可能保留旧状态（例如 `inProgress`）直到被新页/尾窗
覆盖。当前没有消费者；T16 若读取，只能以“当前尾窗中同 id 的最新值/新鲜帧”为准，
不得把缓存值当实时终态，也不得据此伪造“已工作/已完成”。

---

## 6. 可回溯样本索引

### 6.1 Codex Desktop

| 样本                                       | 路径                                                                                                         | 用途                                                                                                    |
| ------------------------------------------ | ------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------- |
| canonical 金样（加载前）                   | `src-tauri/tests/fixtures/codex-desktop-ipc/observed/canonical-before-load.sanitized.json`                   | 3 Turn、11 item、全部 completed；T15 `turnStatus` 金样测试                                              |
| canonical 金样（load-complete-history 后） | `.../canonical-after-load.sanitized.json`                                                                    | 重放快照 id/顺序/状态稳定                                                                               |
| Windows 4894 快照                          | `.../windows-4894-snapshot.sanitized.json`                                                                   | 10 Turn、commandExecution、itemsPagination                                                              |
| Windows 6573 审批                          | `.../windows-6573-pending-command.sanitized.json`、`.../windows-6573-command-approval-accept.sanitized.json` | 等待用户/审批闭环（但 pending 无回合归属投影）                                                          |
| 插话静态证据                               | `.../observed/20261026-macos-followup/f03-answer-route-static.json`                                          | `steeringUserMessage`/`steered`、`targetTurnId`（该文件写于方法表接入前，当前 profile 已含 steer 方法） |
| 金样来源与缺口                             | `.../observed/README.md`                                                                                     | 版本、采集方式、未验项                                                                                  |

### 6.2 ZCode

| 样本               | 路径                                                                                                                      | 用途                                           |
| ------------------ | ------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------- |
| 本地库正文投影测试 | `src-tauri/src/remote/content.rs` 的 `zcode_maps_all_kinds_and_skips_bookkeeping`、`zcode_limit_takes_tail_in_file_order` | kind 映射、seq 重排                            |
| 落库节律/私有格式  | `src-tauri/src/monitor/zcode_parser.rs` 模块文档                                                                          | step-finish 懒落库、子代理零写入               |
| 控制终态投影测试   | `src-tauri/src/services/zcode_control/projection.rs` 的 `terminal_turn_row_projects_only_correlated_minimal_fact`         | `turnHeader` → `executionTerminal`             |
| 静态 schema 记录   | `docs/engineering/evidence/codex-desktop-ipc/2026-11-01-zcode-g0-static-evidence.md`                                      | `sourceCommandId` 可选、不能假设关联           |
| 安装包静态记录     | `docs/engineering/specs/2026-11-01-zcode-local-queue-and-controls-design.md:83`                                           | `turn.started`/`turn.completed` 的 ID/终态形状 |
| 公开 v3.18.2 记录  | `docs/engineering/evidence/2026-11-22-remote-web-ui-research.md:37`                                                       | `workSegments`/`activeMs`（仅公开参考）        |

### 6.3 通用消息

| 样本                  | 路径                                      | 用途                  |
| --------------------- | ----------------------------------------- | --------------------- |
| `SessionMessage` 契约 | `src-tauri/src/remote/content.rs:31-50`   | 无 turn id / 无终态   |
| `finalize` seq 重排   | `src-tauri/src/remote/content.rs:361-371` | seq 不可当身份        |
| 前端折叠键            | `src/mobile/SessionDetail.tsx:1131-1135`  | 现有外层状态按 seq 存 |

---

## 7. 本次验证记录

| 命令                                                                                                   | 结果                                               |
| ------------------------------------------------------------------------------------------------------ | -------------------------------------------------- |
| `cargo test --test codex_desktop_ipc turn_status_is_projected_per_message_and_never_guessed`（实现前） | **红灯**：`left: Null, right: String("completed")` |
| 同上（实现后）                                                                                         | 通过                                               |
| `cargo test --test codex_desktop_ipc`                                                                  | 108 passed                                         |
| `cargo test --lib codex_desktop_ipc`                                                                   | 559 passed, 2 ignored                              |
| `cargo test --lib remote::content`                                                                     | 59 passed                                          |
| `cargo test --test codex_ipc_remote --test codex_control_remote`                                       | 360 + 97 passed                                    |
| `cargo fmt --check`                                                                                    | 通过                                               |
| `cargo check`                                                                                          | 通过                                               |
| `cargo clippy -- -D warnings`                                                                          | 通过                                               |
| `pnpm vitest run tests/mobile/codexIpcApi.test.tsx`                                                    | 55 passed                                          |
| `pnpm build:mobile`                                                                                    | 通过                                               |
| `pnpm exec eslint src/mobile/codexIpcApi.ts tests/mobile/codexIpcApi.test.tsx`                         | 通过                                               |
| `pnpm exec prettier --check`（上述 TS 文件）                                                           | 通过                                               |

注：`cargo test --lib codex_desktop_ipc` 的 2 个 ignored 是既有用例，不是本次新增。

---

## 8. 未验清单（必须由真机/后续批次补）

1. Codex Desktop：真实**终止**（interrupted）、**失败**（failed）、**cancelled** 的
   canonical Turn 样本与 UI 终态展示。
2. Codex Desktop：同一回合**插话**（`steeringUserMessage`/`steered`）的真实帧与
   投影类别。
3. Codex Desktop：**子代理**在 canonical 回合内的形态（是否有 item/字段）。
4. Codex Desktop： Desktop **重启/断线重连**后 SSE/GET 的回合身份与状态一致性。
5. Codex Desktop：`durationMs` 在多个 build 的覆盖/语义（是否含等待、是否随活动
   回合增长）。
6. Codex Desktop：等待用户（审批/问答）卡片的 `turnId` 归属投影。
7. ZCode：3.16.2.8769 上是否存在 `workSegments`/`activeMs`；终态帧与本地正文的
   实际关联成功率。
8. ZCode：真实终止/失败/插话/子代理/重连样本。
9. 任何来源：本轮都没有重新连接真实宿主；以上「可」均指代码/仓内夹具层面，
   不等于真机验收通过。
