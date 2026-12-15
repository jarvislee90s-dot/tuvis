# ZCode Windows 3.17.2.9661 · wire 投影形状取证（P1）

- 探测会话：`sess_c955a862-d86c-42dc-b7be-8696fce5b9fa`（title「TuVis 探测 A1 回复测试」，新建，非用户真实会话）
- 采集方式：debug 证据构建（`zcode-bridge-evidence`）→ Hub 单实例 → `GET /m/api/v1/zcode/session?sessionId=…` 逐帧轮询 + `GET /m/api/v1/session-messages` 会话正文回读 + ZCode 自身库只读对照
- 边界：**TuVis 投影只暴露"已解析/已白名单"的字段**；本文件区分「投影里逐字出现的值」与「只能由投影映射结果推断的原始词」（后者不冒充为观测）
- 轨迹文件：`session-view-pending-answer.json`、`p22-stop-trace.json`、`p1-queue-and-gate-trace.json`

## 一、会话投影字段形状（本机实测）

```jsonc
{
  "sessionId": "sess_c955a862-…",        // 字符串，原样
  "generation": 0,                        // u64；Hub 代际（本进程从 0 起）
  "revision": 10,                         // u64；每次状态更新前进（见 §五 单调性）
  "ready": true,                          // bool；快照已落且无缺口
  "pending": [],                          // 数组；一张卡一个元素（形状见 §四）
  "control": { "activeWorks": [] },       // 对象；activeWorks 元素见 §三
  "selection": {
    "provider": "account:bigmodel-individual-coding-plan",
    "model": "GLM-5.3-Flash",
    "thought": "max",                     // 可能为 null（未宣告）
    "models": [ {"modelId":"GLM-5.3","thoughtLevels":["low","high","max"]}, … ],
    "providers": [ {"providerId","label","models":[…],"available":bool,"availabilityKnown":bool}, … ],
    "mode": { "rawMode": "yolo", "planEnabled": false, "effectiveMode": "yolo" }
  },
  "capabilities": { "send": {"enabled":true,"reasonCode":null}, … 共 12 项 … },
  "queue": {
    "known": true,
    "paused": false, "pauseReason": null,
    "items": [],
    "availability": {"known":true,"queueEditAllowed":true,"sendQueuedNowAllowed":false}
  },
  "inputRouting": { "mode": "startNow", "reasonCode": null },
  "executionTerminal": {"inputId":"fcbc3226-…","resultType":"success","revision":17}  // 可能缺席
}
```

字段出现性（逐项核对「在/不在、类型」）：

| 字段 | 是否出现 | 类型 | 备注 |
|---|---|---|---|
| `schema_fingerprint` | **不在投影里** | — | 仅落在能力账本 key（见 §二）；投影 DTO 无此字段 |
| `config.model` / `config.thought` | 投影为 `selection.model` / `selection.thought` | string / string\|null | 本机 `thought="max"`→切档后 `"low"` |
| `config.mode` / `planEnabled` | 投影为 `selection.mode.{rawMode,planEnabled,effectiveMode}` | string / bool / string | 本机 `rawMode="yolo"`、`planEnabled=false`、`effectiveMode="yolo"` |
| `control.activeWorks` | 在 | 数组 | 空闲 `[]`；回合运行中 1 元素（§三） |
| `queue` | 在 | 对象 | **首次出现即知 `known=true`**（不是空队列歧义） |
| `queue.items[].inputId` | 在 | string | 形如 `queue_<uuid>`（宿主原值，含 `queue_` 前缀） |
| `queue.items[].position` | 在 | number | 0 基，本机 0/1/2 |
| `queue.items[].kind` | 在 | string | 本机只观测 `sendText`（白名单另有 sendGoalCommand/compact） |
| `queue.items[].dispatchState` | 在 | string | 本机只观测 `queued`（白名单另 admitted/reserved/promoting/drained） |
| `queue.items[].hasAttachments` | 在 | bool | 本机 false |
| `queue.autoDrain` | **不在投影里**（映射为 `paused` 的取反） | — | 投影 `paused:false` ⇔ `autoDrain:true` |
| `queue.pauseReason` | 在 | string\|null | 本机观测 `null` 与 `"stopped"`（白名单 stopped/manual/error） |
| `state.availability` | 投影为 `queue.availability` | 对象 | 见 §六 的三组取值 |
| `inputRouting` | 在 | 对象 | `mode` 逐字透传：本机观测 `startNow` / `enqueue` / `choice` |
| `executionTerminal` | 时在时不在 | 对象 | 回合终结后出现；下一回合首帧清空 |

## 二、schema 指纹（实际观测 + 异常）

- 本进程实际落账 key：`windows||3|224d3d7a78e99d7b|0`（`build` 段为空 = Windows 探针缺失，与任务前提一致）。
- **异常（与设计预期不符）**：同一台 Windows、同一 build（均为空）、同一协议 3，库内存在**两个不同指纹**：
  - `224d3d7a78e99d7b`（本轮多次写入，含 12:23 与 13:4x 的动作确认）
  - `6022c50df2865621`（12:34 一轮会话写入）
- 代码事实（`bridge.rs::SchemaShape`）：指纹 = `hello 顶层键集 + 首个 snapshot 顶层键集 + snapshot.config 键集` 的 FNV-1a。`observe_snapshot` 在**每条会话的首个快照**处锁定 —— 而 snapshot 顶层键集随会话状态变化（`queue` / `availability` / `inputRouting` 只在有值时出现）。
  ⇒ 指纹取决于「本代际第一个被观察的会话恰好带哪些状态键」，**不是** build 常量。跨进程/跨会话可漂移 → 账本按指纹分片（这是本轮最值得实现侧关注的结构性问题）。
- 结论口径：本文件只报「观测到两个指纹」这一事实；漂移根因是读码推断（未做打点验证）。

## 三、control.activeWorks 起止行为

| 时刻 | 值（逐字） |
|---|---|
| 空闲（rev 24） | `[]` |
| 回合运行中（rev 25） | `[{"sourceCommandId":"51bda6bb-22d7-4d4c-8cf3-81af6b711cc8","kind":"primaryTurn","foregroundExecutionId":"runtime_command_13"}]` |
| 打断后（rev 26/53） | `[]` |
| 问答卡在等（rev 40） | `[{"sourceCommandId":"8ae23369-…","kind":"primaryTurn","foregroundExecutionId":"runtime_command_12"}]` |

- `foregroundExecutionId` 形如 `runtime_command_<n>`（宿主自增，非 UUID）。
- `sourceCommandId` = 触发该回合的发送 inputId（与 `sendAdmission.inputId` 相等）。
- 打断动作的 `expectedExecutionId` 必须取此处的 `foregroundExecutionId`（本地队列 stop 端点用）。

## 四、pending 卡形状（问答卡）

```json
{
  "interactionId": "perm_ed613ee4-1b3e-4093-8cf0-28091b893947",
  "kind": "userInput",
  "anchorRowId": 22,
  "toolCallId": "call_2a3db2c4c3a54584a4bf9cc1",
  "createdAt": 1793770795196,
  "summary": "Tool AskUserQuestion requires user interaction",
  "toolName": "AskUserQuestion",
  "schemaInteraction": null,
  "sensitive": false,
  "autoResolution": false,
  "autoResolutionState": null,
  "questions": [
    {
      "header": "代码风格",
      "questionText": "你偏好的代码风格有哪些？（可多选）",
      "options": [
        {"value":"描述性命名+注释详尽","label":"…","description":"…","preview":null},
        …共 4 项…
      ],
      "multiSelect": true,
      "freeTextAllowed": true
    }
  ],
  "options": [],
  "detail": null,
  "answerable": true,
  "planApproval": false,
  "detailTruncated": false
}
```

- 卡片出现那一帧：`revision 35 → 40`（一次性 +5），`capabilities.singleSelect/multiSelect/freeText` 同时翻 `enabled:true`（= 形状闸打开，**不需要** arm 许可）。
- 第二张自由文本卡：`multiSelect:false`、`freeTextAllowed:true`、`options` 仍有 2 项（宿主允许"选项或自由文本"）；投影上 `multiSelect.enabled=false`、`singleSelect/freeText=true` —— 能力位是**按卡题型逐项推导**的，不是全开。
- 答案回执：多选（2 值）→ `state:"confirmed"`、`summary:"answer answers=1 selected=2"`；自由文本 → `state:"confirmed"`、`summary:"answer answers=1 selected=0"`。

## 五、一个完整回合的投影轨迹（含打断）

以 P2-2 的那一轮为例（`p22-stop-trace.json`）：

| t(ms) | revision | ready | pending | activeWorks | executionTerminal | inputRouting.mode | queue.paused |
|---|---|---|---|---|---|---|---|
| 1793770074211（send 前） | 24 | true | 0 | [] | `f27afee6/success`（上一轮残留） | startNow | false |
| 1793770074803 | 24 | true | 0 | [] | `f27afee6/success` | startNow | false |
| 1793770075313 | 25 | true | 0 | `[primaryTurn runtime_command_10]` | 缺席 | **enqueue** | false |
| stop 后 1793770082464 | 26 | true | 0 | [] | `0bd7ea7f/cancelled` | startNow | false |

- **revision 严格递增**：本轮全部观测无回退（24→25→26；另有 10→17、26→27、27→34、35→40、40→43→47、51→53、59→62）。
- **executionTerminal.resultType** 实际取值：`success`（回合正常完成）、`cancelled`（被打断）。第三档 `failed` 本轮**未观测到**。
- `turnHeader.state` 的**原始词**（`completedSuccess` / `completedInterrupted` / `failed`）来自 `projection.rs` 的解析分支——本层只拿到映射后的 `resultType`，**没有**直接观测原始字符串（不冒充）；映射语义与投影一致。
- 打断的旁证（应用侧，非 TuVis 投影）：
  - ZCode 自身库 `session.last_outcome = "interrupted"`（打断后立即读）；
  - `model_usage.status = "cancelled"`、`completed_at` 与打断时刻吻合；
  - 被打断的那条用户消息后面**没有** assistant 正文（`session-messages` 到 [9] user 为止）。

## 六、官方 queue 对象（两条消息排队 + 暂停的完整取值）

排队方式：回合运行中连续发送 3 条（`sendAdmission.delivery="queue"`），随后本地队列打断。

| 阶段 | queue 投影（逐字） |
|---|---|
| 运行中、已排 3 条 | `{"known":true,"paused":false,"pauseReason":null,"items":[{"inputId":"queue_22053de2-…","position":0,"kind":"sendText","dispatchState":"queued","hasAttachments":false},{"inputId":"queue_d7bd6101-…","position":1,…},{"inputId":"queue_774428bb-…","position":2,…}],"availability":{"known":true,"queueEditAllowed":true,"sendQueuedNowAllowed":true}}`，`inputRouting.mode="enqueue"` |
| 打断后 | `paused:true`、`pauseReason:"stopped"`、items 仍 3 条（不丢）、`availability.sendQueuedNowAllowed:false`、`inputRouting.mode="choice"` |
| 空闲、队列空 | `paused:false`、items `[]`、`availability.sendQueuedNowAllowed:false`、`inputRouting.mode="startNow"` |

- `availability.queueEditAllowed` 本机始终 `true`；`sendQueuedNowAllowed` 在「有排队项且回合运行中」为 `true`，其余 `false` —— 与 `projection.rs` 的「allowed 必须恰好 true」白名单一致。
- `queue.items[].inputId` 与 `sendAdmission.inputId` 的关系：清单元数据是 `queue_<uuid>`，`sendAdmission.inputId` 是裸 `<uuid>`（同一 uuid）。**按 inputId 跨面匹配时不能直接字符串相等**（这一条是实现侧易踩点）。
- 打断后 `inputRouting.mode="choice"` 且队列非空 ⇒ 下一次 `send` **必须**带 `heldQueue{disposition, expectedQueueItemIds}`，否则 400 `invalid_action`（本轮实测）。

## 七、与 `projection.rs` 解析器的期望对照

| 解析器期望（代码） | 本机实测形状 | 结论 |
|---|---|---|
| snapshot 顶层含 `revision` / `config` / `queue` / `availability` / `inputRouting` / `pendingInteractions` / `control` | 投影里可见对应字段；`queue.known=true` 说明 snapshot 带 `state.queue`；`availability.known=true` 说明状态根带 `availability` | ✅ 一致 |
| `config` 扁平 `{provider, model, thought, thoughtLevels}`（无 `config.models`） | 投影 `selection.models` 只有当前 provider 的 2 个模型（GLM-5.3 / GLM-5.3-Flash），`providers` 另由目录读取补齐 | ✅ 一致（models 来自 getView 目录，不是 snapshot 的 config.models） |
| `queue.items[].order.queuePosition → position` | `position` 0/1/2 递增 | ✅ 一致 |
| `queue.autoDrain=false → paused=true` | 打断后 `paused:true` + `pauseReason:"stopped"` | ✅ 一致 |
| `pauseReason` 白名单 `stopped\|manual\|error` | 只观测 `stopped`；`manual`/`error` 未观测 | ⚠ 未覆盖（不判不符） |
| `kind` 白名单 `sendText\|sendGoalCommand\|compact` | 只观测 `sendText` | ⚠ 未覆盖 |
| `dispatch.state` 白名单 `admitted\|queued\|reserved\|promoting\|drained` | 只观测 `queued` | ⚠ 未覆盖 |
| `turnHeader.state` 三值映射 | 只观测映射后的 `success` / `cancelled`；原始词未直接观测 | ⚠ 原始词未取证 |
| `schema_fingerprint` = 稳定骨架哈希（跨会话/跨重启应一致） | 同机同 build 出现 **两个**指纹（224d… / 6022…） | ❌ **不符**（见 §二） |
| `send` 首次确认判据：`logEpoch:seq` 指纹变化 | 账本恒 `inconclusive(timeout_5s)`（5 次发送，两个 key 都如此） | ❌ **不符**（推断：本 build 的 `state.updated` patch 不推进 `logEpoch:seq`，或事件泵读不到该半对） |

## 八、其它逐字取值（未预期但合法）

- `inputRouting.mode`：`startNow`（空闲）/ `enqueue`（回合运行中）/ `choice`（暂停且有排队项）。三者都是宿主原值透传；`projection.rs` 只在发送合同处判 `choice`。
- 动作错误码实际取值（本轮全部命中）：`needs_evidence`（能力闸）、`invalid_action`（参数/白名单）、`invalid_answer`（答案形状）、`queue_refresh_required`（旧 stop 信封 / 本地队列暂停期的 legacy send）。
- **未观测到**词表外的 `reasonCode`/`state`（P2-9 结论：本轮无越界词）。
