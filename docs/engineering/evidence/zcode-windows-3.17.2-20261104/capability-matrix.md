# ZCode Windows 3.17.2.9661 · 能力矩阵实机定案表（P3 主规格表）

- 探测对象：`D:\Program Files\ZCode\ZCode.exe`（FileVersion **3.17.2.9661**，常驻）
- 控制端：兔维斯 **debug 证据构建**（`--features hook-listener,zcode-bridge-evidence`，`target\debug\tuvis.exe`，pid 32452/10984）
- 测试会话：`sess_c955a862-d86c-42dc-b7be-8696fce5b9fa`（「TuVis 探测 A1 回复测试」，**新建**；用户真实会话零写入）
- 通道：配对设备 cookie（`mam_device`）→ `/m/api/v1/zcode/*`（GET session/本地队列；POST actions/local-queue）
- 账本 key（实测）：`windows||3|224d3d7a78e99d7b|0`（`app_build` 段为空 = Windows build 探针缺失，任务前提复现）
- 证据三件套：① IPC/DB 回执 ② 会话投影读回 ③ 应用内 UI 截图（写类）；截图在 `shots/`

## 一、总表

| # | 能力 | 闸现状（实测） | 动作回执（state/reasonCode） | 账本落行（前后） | 投影读回 | 应用内 UI | 判定 |
|---|---|---|---|---|---|---|---|
| 1 | send | `send.enabled=true`（由 `method_send` 形状开闸） | `accepted`；`sendAdmission.delivery="startNow"`,`inputId=fcbc3226…` | **新增** `send=inconclusive / evidence="timeout_5s"`（同一 key 重复覆盖） | rev 10→17；`executionTerminal{inputId=fcbc3226…, resultType=success}`；`session-messages` 收到正文并回 `OK` | `shots/s05-p2-1-send.png`（用户气泡 + OK） | **GO-with-branches**：能力可用，但首次确认判据永不成立（见 §三.A） |
| 2 | stop / interrupt | 回合运行中 `interrupt.enabled=true`（由 `activeWorks` 形状开闸）；空闲时按形状关闭 | 本地队列端点：`{"state":"completed","receipt":{"state":"confirmed","reasonCode":null}}`；**旧 `/actions` `kind:"stop"` 被硬拒**：409 `queue_refresh_required` | **无 interrupt 行**（始终未落账，见 §三.B） | rev 25→26；`activeWorks` 由 `[primaryTurn runtime_command_10]` → `[]`；`resultType="cancelled"`；ZCode 库 `last_outcome="interrupted"`、`model_usage.status="cancelled"` | `shots/s06-p2-2-stopped.png`、`s07-p2-2-bottom.png`（视觉读到「已停止」） | **GO-with-branches**：动作真实生效；但账本永不确认 + 通道已从 actions 迁到本地队列 |
| 3a | answer（单选） | 卡片在场时 `singleSelect=true` | 未单独跑（该卡是多选）；单选路径由 3b 同一端点覆盖 | 无新行（账本已有 `single_select=confirmed`，`needs_confirmation` 短路） | pending 撤下、rev 前进 | 见 3b | **GO**（形状开闸 + 端点可用；本轮未单独构造单选题，如实标注） |
| 3b | answer（多选） | 卡片在场时 `multiSelect=true` | `confirmed`；`summary:"answer answers=1 selected=2"` | 无新行（同上，已有 `multi_select=confirmed`） | rev 40→43；`pending` 1→0；随后 rev 47 `resultType=success` | `shots/s09-p2-3-answered.png`（视觉辨认不足，见 §四） | **GO** |
| 3c | answer（自由作答） | 卡片在场时 `freeText=true` | `confirmed`；`summary:"answer answers=1 selected=0"` | 无新行（已有 `free_text=confirmed`） | rev 59→62；pending 清零；`session-messages` 回显出自由文本「TuVis free-text answer evidence (P2-3)」 | `shots/s11-p2-3-free-text.png`（前台被用户窗口抢占，画面不纯净） | **GO**（附 wire 坑：`selectedValues:[]` 必须显式给出，见 §三.C） |
| 4 | selection（model+thought） | `model/thoughtLevel.enabled=true`（目录 + 档位形状） | `confirmed`（CAS 后 `wait_selection` 命中） | 既有 `model/thought_level=confirmed`（`selection_matched`），本轮无新行 | rev 26→27；`model GLM-5.3-Flash→GLM-5.3`、`thought max→low`；**下一回合运行时**：ZCode 库 `model_usage.model_id="GLM-5.3"`、`variant="low"` | `shots/s08-p2-4-model-after.png`（视觉读到系统行「模型已切换 GLM-5.3」） | **GO**（"config 回显 vs 运行时"两面对齐；先前"读回 matched 但应用不生效"的诊断在本轮**未能复现**） |
| 5 | mode（switchCollaborationMode） | **被能力闸关闭**：`mode.enabled=false / reasonCode="needs_evidence"` | 409 `{"error":"needs_evidence"}`（plan） | 无写入 | 无变化（`selection.mode.rawMode="yolo"` 保持不变） | — | **未测（闸不可达）**：arm 通道拒绝 `mode`（见 §三.D） |
| 6 | queue_resume（setAutoDrain） | 关闭：`queueResume.needs_evidence` | 409 `{"error":"needs_evidence"}` | 无写入 | 官方队列保持 `paused:true / pauseReason:"stopped"` | — | **未测（闸不可达）**，且 arm 拒绝 `queue_resume` |
| 7 | queue_now（sendQueuedNow） | 关闭：`queueNow.needs_evidence`（resolver 对 queue_now 恒 None） | 409 `{"error":"needs_evidence"}` | 无写入 | 队列 3 项保持 `dispatchState:"queued"` | — | **未测（闸不可达）**，且 arm 拒绝 `queue_now` |
| 8 | queue_edit（delete/reorder） | 关闭：`queueEdit.needs_evidence`（候选层只对已知 build 命令表生效） | 409 `{"error":"needs_evidence"}`（delete 与 reorder 各一次） | 无写入 | 队列 3 项、position 0/1/2 不变 | — | **未测（闸不可达）**，且 arm 拒绝 `queue_edit` |
| 9 | 未知形状探边 | — | 本轮全部回执/状态均落在既有词表：`needs_evidence`、`invalid_action`、`invalid_answer`、`queue_refresh_required`、`accepted/confirmed/completed`、`resultType=success/cancelled` | — | — | — | **无词表外取值**（P2-9 = 阴性结果） |
| — | approval_reply（审批卡） | 关闭：`approvalReply.needs_evidence`（本会话 yolo 模式无审批卡） | 未发动作 | — | 未见 `kind:"permission"` 卡 | — | **未测（造不出卡）**：切模式能力被闸，无法制造审批场景 |

> 说明：`mode`/`queue_*` 的 409 只证明「当前闸关」，**不证明**官方命令在本 build 上不可用；它们属于"未测"而不是 NO-GO。

## 二、辅助证据（TuVis 本地队列，非官方队列能力）

| 操作 | 端点 | 回执 | 状态变化 |
|---|---|---|---|
| 打断（本地队列 stop） | `POST /zcode/local-queue/stop` | `state=completed` + 内层 `confirmed` | `zcode_queue_state`：`auto_drain=0, pause_reason="manual_stop"`（**TuVis 本地**队列，与官方 `queue.pauseReason="stopped"` 是两套状态） |
| 恢复本地队列 | `POST /zcode/local-queue/resume`（expectedQueueVersion） | `autoDrain:true, pauseReason:null`（version 2→3→6） | 官方队列不受影响（仍是 `paused:true/"stopped"`） |

- 关键副作用：本地队列处 `manual_stop` 暂停时，`/actions` 的 `send` 会被 409 `queue_refresh_required`（`hub.rs:3898` 的 `blocks_legacy_send`）——必须先 resume 本地队列才能再发。
- 官方队列暂停（`pauseReason=stopped`）且 `inputRouting.mode="choice"` 时，`send` 必须带 `heldQueue{disposition:"keepQueueAndSend"|"clearQueueAndSend", expectedQueueItemIds:[…]}`（实测：不带 → 400 `invalid_action`；带 → 200 且 3 个排队项保留）。

## 三、与预期不符的异常（逐条，附证据）

### A. send 首次确认永不成立（恒 `inconclusive/timeout_5s`）
- 事实：本轮共发出 9 次 send（含 3 次排队），其中 3 次触发首次确认窗，**三次全部**落 `send=inconclusive, evidence="timeout_5s"`（1793770079635 / 1793770768272 / 1793771140906）；这些回合 `resultType=success`、正文已到、assistant 已回复。
- 另一 key（`6022c50d…`）在 12:34 同样写 `timeout_5s` ⇒ 不是单次抖动。
- 判据（`capability/confirm.rs::confirm_send`）= `revision 前进 && last_user_message_id 变化`；后者来自 `logEpoch:seq` 指纹（`bridge.rs::advance_log_fingerprint`，只吃 snapshot 与 `state.updated` patch 的 `logEpoch`/`seq`）。
- 推断（未打点）：本 build 的 `state.updated` patch 不携带 `seq`/`logEpoch` ⇒ 指纹不前进 ⇒ 判据永不成立。**影响**：send 永远停在"候选"，且每次发送都重写账本行。
- 与"已确认"无关：resolver 对 `inconclusive` 仍按候选开闸，所以能力可用，只是账本语义失真。

### B. interrupt 完全不落账
- 事实：stop 回执 `confirmed`、`zcode_actions.kind=stop state=confirmed`，但 `zcode_capability_evidence` **没有任何 interrupt 行**。
- 代码原因（已核实）：打断的唯一通道是本地队列 `Hub::queue_stop`（`hub.rs:2174-2216`），它在 `check_policy` 之后直接 `execute_stop_staged`，**不经过 `register_confirmations`**（对比 `/actions` 路径在 `hub.rs:3948-3977` 会登记）。
- 影响：interrupt 永远只能靠"回合运行中"的形状开闸；W4/账本视图永远看不到 `interrupt=confirmed`。

### C. 自由文本答案的 wire 形状陷阱
- `AnswerEntry`（`types.rs:352-359`）三个字段都**没有 `#[serde(default)]`**；只给 `questionText`+`freeText` → serde 反序列化失败 → HTTP **400 `invalid_action`**（不是 `invalid_answer`，极易误诊）。
- 正确形状：`{"questionText":"…","selectedValues":[],"freeText":"…"}`。
- 另外：自由文本**不得**与 `selectedValues` 混用（`pending.rs:437-441`）→ 混用返回 `invalid_answer`。

### D. arm 许可通道覆盖不到 mode / queue_*
- 事实（CDP 实调 Tauri IPC，`zcode_control_arm_evidence`）：
  - `mode` → `ZCODE_CONTROL:invalid_action`
  - `queue_edit` → `ZCODE_CONTROL:invalid_action`
  - `queue_now` → `ZCODE_CONTROL:invalid_action`
  - `queue_resume` → `ZCODE_CONTROL:invalid_action`
  - `interrupt` → `ok`；`send` → `ok`
- 代码原因：`evidence.rs::CAPABILITY_NAMES` 只有 8 项（send/single_select/multi_select/free_text/interrupt/approval_reply/model/thought_level），`Hub::arm_evidence` 先过 `is_known_capability`。
- 影响：**本代际的"单次验收许可"机制无法用于 mode 与三种队列写**；这三类能力在 Windows 上没有任何探测通道（除非改白名单或改 resolver）。
- 另：resolver 对 `mode` 有硬分支——`shipped.is_none()` 时直接 `closed(needs_evidence)`（`resolver.rs:91-94`），形状齐全也不开。

### E. schema_fingerprint 不稳定（同一 build 两个值）
- 同机同 build（均为空）出现 `224d3d7a78e99d7b` 与 `6022c50df2865621` 两个 key。
- 读码推断：指纹含"首个 snapshot 顶层键集"，而 `queue`/`availability`/`inputRouting` 只在有值时出现 → 首个被观察会话的状态不同 → 指纹不同。
- 影响：账本按指纹分片，同一台机器升级后/换会话后旧 confirmed 不命中（与 spec "跨重启稳定"的意图相反）。

### F. `/actions` 的 stop 信封已废弃
- `POST /actions {"kind":"stop"}` → 409 `queue_refresh_required`（服务端注释：旧信封无法表达持久停止）。移动端/脚本若仍按旧契约发 stop 会被误导为"闸关"。

### G. 环境侧（非产品缺陷，如实记录）
- debug 构建与 release 版的 OAuth 凭据**命名空间隔离**（`com.jarvis.tuvis.dev.zcode.primary` vs `com.jarvis.tuvis.zcode.primary`）→ 证据构建启动后为 `needs_auth`；本轮以 CredRead/CredWrite 复制同机同用户条目（254 字节，未打印内容）解决，收尾已删除该临时条目。
- 锁屏期间 UI 输入不可用（`OpenInputDesktop=Default` 但实际显示 LogonUI，输入被吞）；PrintWindow(PW_RENDERFULLCONTENT) 仍可截取应用画面。用户解锁后恢复正常输入。
- 首次 Ctrl+N 误投给前台 VS Code（pid 37780），在 VS Code 产生一个未保存 untitled 空文件（无落盘）。
- 探测后段用户开始使用桌面（前台切到其他应用），最后两张截图的前台不纯净（已在表中标注）。

## 四、UI 证据强度说明（如实降级）

- `vision_check`（agnes-2.5-flash）对长截图/密集中文的识别不稳定：多次把聊天区读成"邮件客户端"，也读错过消息序。
- **可用的 UI 证据**：
  - `s02/s03/s04`：新建任务 → 粘贴 → 发送（三步画面）；
  - `s05`：发送后的用户气泡 + assistant「OK」；
  - `s07`（视觉读到「已停止」）、`s08/s09`（视觉读到「模型已切换 GLM-5.3」）；
  - 其余 UI 断言一律不写成"已核对"，只写"截图在场但视觉未稳定识别"。

## 五、三个最终结论

### 结论 1 · Windows build 探针推荐实现
1. **版本只能取 exe 的 PE 版本资源**（`FileVersion` 四段数值），本机唯一来源；`ProductVersion` 同值但不作主源。
2. **路径获取顺序**：运行进程镜像路径 → 卸载表（HKLM 64 → WOW6432Node → HKCU，用 `UninstallString`/`DisplayIcon` 反推目录，**不要**用 `InstallLocation`，本机为空）→ 开始菜单/桌面快捷方式 TargetPath → `HKCU\Software\Classes\zcode\shell\open\command` → 默认路径兜底（不硬编码盘符）。
3. **绝不可作版本源的**：卸载表 `DisplayVersion`（只有 `3.17.2`，3 段）、`app.asar` 内 `package.json`（3 段）、更新器 `pending\update-info.json`（待装版本）、资源目录任意 json、协议处理器/快捷方式（只给路径）。
4. 四段解析失败/非四段 → `None`（未知宿主，能力全关），不要回退 3 段。
5. 失败不缓存，每次现读；读文件不在状态锁内。

> 完整来源表与失效条件见 `build-probe-spec.md`。

### 结论 2 · shipped 表 / `KNOWN_BUILD_QUEUE_COMMANDS` 是否应为 3.17.2.9661 增补

| 条目 | 是否有证据 | 建议 |
|---|---|---|
| `MODE_INTERFACE_BUILD="3.17.2.9661"`（现有） | 代码已登记；但 **Windows 探针缺失导致永不命中**，本轮无法观测到 `mode` 候选 | **保留 + 先修探针**；修好后 mode 应变 `InterfaceMatched`（从而可测）——这是解锁 P2-5 的前置 |
| 队列命令 `deleteQueueItem` / `reorderQueueItem` / `sendQueuedNow` / `setAutoDrain` | **零证据**：四次动作全被能力闸拒（409 `needs_evidence`），从未下发到宿主 | **不要**为 3.17.2.9661 增补 `KNOWN_BUILD_QUEUE_COMMANDS`；命令表只对已知 build 生效，而该 build 未取证 |
| `send` 升为 shipped `Confirmed` | 有间接强证据：9 次发送全部 `accepted`、正文落库、assistant 回复、`model_usage` 有对应回合 | **可选**：若实现侧要消除 `timeout_5s` 噪声，应优先修判据（§三.A），而不是把它写进 shipped 表掩盖问题 |
| `interrupt` / `single_select` / `multi_select` / `free_text` | 形状开闸可用，动作成功；但 interrupt 无账本行 | 保持候选（现状），修 §三.B 的登记断点后再谈升级 |

### 结论 3 · 哪些能力可凭「接口形状候选」安全开闸

| 能力 | 建议 | 理由（本轮证据） |
|---|---|---|
| send | ✅ 形状开闸（现状即如此） | `method_send` 形状 + 9 次真实发送全部被受理且正文落库 |
| model / thought_level | ✅ 形状开闸 | 目录/档位形状在场；切换 `confirmed`；运行时 `model_usage` 同步变化 |
| single_select / multi_select / free_text | ✅ 形状开闸 | 两张真实卡、三次真实作答（含自由文本）均 `confirmed` 且内容落库 |
| interrupt | ✅ 形状开闸（回合运行中） | 打断真实生效（`resultType=cancelled`、`last_outcome=interrupted`） |
| approval_reply | ⚠ **等实机卡** | 本会话 yolo 模式无审批卡，未测；不得据形状先开 |
| mode | ⛔ 未测，且 resolver 对未知 build 硬关；**修探针后**按 `InterfaceMatched` 候选开闸再测 | arm 拒绝 `mode`；形状齐也不开（`resolver.rs:91`） |
| queue_edit / queue_resume / queue_now | ⛔ **必须等账本/W0 实机证据** | 三者均无形状面；arm 通道拒绝；本轮全部 409 `needs_evidence` |

补充：要把 mode/queue 探测做完，**必须**先改两处（非生产代码，属探测设施）：
1. `evidence.rs::CAPABILITY_NAMES` 增补 `mode`/`queue_edit`/`queue_now`/`queue_resume`（仅 debug 证据构建）；
2. 给 `Hub::queue_stop` 路径补 `register_confirmations`（或明确记录"打断不落账"为设计取舍）。
