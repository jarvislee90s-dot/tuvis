# OpenCode 第二轮返工任务书 · 连续发送、回合结束和待发恢复

> **执行主会话**　原实施 Agent 在现有工作区继续，主会话可使用持续模式。按 `superpowers:subagent-driven-development` 或 `superpowers:executing-plans` 执行 G0–G7。逐项复现、最小修改、回归和复审。只有主会话调度子代理。

**目标**　同一会话连续发送、切模式后发送、明确停止后主动发新消息、切换窗口再回来发送均能可靠工作。修复本地待发停滞及“立即发送”点击无响应。保护已有消息，不让旧点击误停新回合，不重复派发。

**架构**　区分用户主动新发、后台逐条接力、用户明确选择已有未发项三种意图。两端共用回合证据与队列规则，平台分别证明目标身份。界面状态、后端预检、事务认领及实际派发对同一个意图作一致判断。

**技术栈**　Tauri 2、Rust、SQLite、React、TypeScript、Vitest、原生路由隔离测试。

---

## 1. 起点和现象

从现有工作区继续。第一轮返工候选 `8c89b2ee6b14d6c31812c0b37159e86eb7c440a1`，报告 `1ae0a4b7`。记录实际开工 HEAD、已有修改及未跟踪文件。依据[项目总规 D23/D24](../../MASTER-PLAN.md)、[双平台设计](../specs/2026-12-20-opencode-windows-macos-per-op-admission-design.md)、[原计划](2026-12-20-opencode-windows-macos-per-op-admission.md)、[上轮返工要求](2026-12-20-opencode-windows-macos-rework.md)和[上轮结果](../acceptance/2026-12-20-opencode-windows-macos-rework-results.md)。本任务书是针对上轮未闭合项的增量要求。

### 已有现场证据

2026-12-21 Windows 用户自测。OpenCode 安装包为 2.6.6，Tuvis 现场运行 Debug。上一轮交付的 Release 与此次现场构建不同。截图中的桥已确认，窗口归属已验证，接收方就绪，发送契约及放行均为是。以下仅列脱敏动作元数据，无需访问用户数据库或索取原始会话。

| 编号 | 用户操作及实际记录 | 结论边界 |
| --- | --- | --- |
| S1 图 1 | 11:25:22 发送已确认。11:25:39 切 Plan 预检失败，11:25:43 同一目标模式成功，11:25:47 新消息留在本地。11:26:14 撤回，11:26:18 后该队列处于暂停状态 | 首次卡住早于手动暂停。不能从先后顺序推断切模式导致封禁。手动暂停后必须保留用户意图 |
| S2 图 2、3 | 问答可提交，用户报告审批也可用。图 3 及对应动作是 Questions 表单，文字模拟了审批 | 保留问答正例。原生权限审批须用实际 permission 决定路径另测，不得用表单效果代签 |
| S3 图 4、5 | 11:31:19 停止成功。11:31:26 新发已确认，11:31:37 回答成功。11:32:14 再下一条待发，后续记录 `OC_GENERATION_MISMATCH`。空闲时点“立即发送”无效 | 不要把故障简化为“停止后第一条必失败”。代次错误是最后记录的原因，未确定发生在哪次核验，不能直接推断服务重启 |
| S4 图 6 | 11:28:32 切 Build 预检失败，11:28:36 同一模式成功，11:28:51 发送已确认。切到另一会话再回来，11:34:38 新发待发，原因为 `OC_ACTION_CONFLICT`。11:34:57 重绑 `not_sent / precheck_failed`，界面出现未确认控制动作 | 区分队列接力阻塞、重绑未派发和前端仍持有的核对记录。不能直接判定原服务断线 |

三组待发行都没有取得业务派发权，同一作用域内都存在一条先前的 `confirmed` 发送。该旧行已记录起跑标识，值等于原消息 ID，但终态仍为 `no_previous_proven`。按现有判定它作为后继行的前序时会被读成 `Unknown`，阻止接力。界面显示 `idle:succeeded` 与此可以同时出现。**已经查到共同阻塞条件，尚不能断言它解释了每一次代次变化或模式预检失败。**

### 实施纪律

- 读取 `AGENTS.md` 和 `.agents/skills/cli-native-capability-probe/SKILL.md`。不得修改总规，遵守项目授权及原生专测边界。保留现有全部用户改动，不覆盖拉取、重置、清库、整库暂存或改动真实队列。不得提交执行提示词、日常日志或真实用户内容。只提交本项代码、测试和最终脱敏结果，不推送、不发布。
- 先运行失败用例再改，复跑同一场景。不要把跨会话换夹具、只测失败分支、人工改库、增大休眠或默认放行当作修复。每项独立本地提交并记录 ID。仅主会话按用户约定分派，先说明角色、核对配置。`worker` 实施，`reviewer` 复核，`reviewer_senior` 核对 G1–G5 的权限、事务、并发和整体，`verifier` 独立验收。实施与复审分离，子代理不得转派或使用持续模式。
- 使用隔离合成数据和受控测试服务。禁止接管或改写当前用户测试会话、日常配置或账本，不调用真实模型，不执行真实审批，不运行 `bridge_unix.rs::live_tests` 或全量 `--ignored`。Release 忽略 `TUVIS_HOME`，用户实测须在独立账号、虚拟机或等效隔离环境。没有 Mac 时仍完成共用代码、Mac 接线和测试，实机运行另列。
- 下文 `N/` 指 `src-tauri/src/services/opencode_native/`，`D/` 指 `src-tauri/src/database/dao/`，`R/` 指 `src-tauri/src/remote/`，`I/` 指 `src-tauri/tests/`，`M/` 指 `src/mobile/`，`V/` 指 `tests/mobile/`。行号以 `8c89b2ee` 为准。

## 2. 修复任务及验收

### G0　先重现现场，避免合成样本掩盖问题

- [ ] 在 `I/opencode_native_windows_first_send.rs` 用 `production_case(Case::RegisteredA)`、`post_at_view`、`wait_view`、`product_outbox` 建立 S1–S4 用例。统一用 `queue_r2_` 前缀。每个场景从第一条成功到故障触发、恢复都用同一套服务、窗口和账本。切窗用两个真实隔离目标交替选择，不替换原测试根。
- [ ] 对照 `seed_f5_assistant_reply`（14428–14454 行）。原夹具总是写 `parentID`。另建不含 `parentID`、`parent_id`、`replyTo`、`turnID` 和 `turn_id` 的样本，保留原有带字段对照。以正式用户消息后实际顺序出现的助手记录、工具过程及独立 `idle.outcome` 记录为基础。以下为**合成结构示例**，不得称为已采集的 2.6.6 回报。

```rust
fn queue_r2_terminal_records(outcome: &str) -> Vec<serde_json::Value> {
    vec![
        serde_json::json!({
            "id": "msg_r2_assistant", "type": "assistant",
            "time": {"created": 105, "completed": 115},
            "content": [{"type": "text", "text": "ok"}], "finish": "stop"
        }),
        serde_json::json!({
            "id": "msg_r2_idle", "type": "idle",
            "time": {"created": 116}, "outcome": outcome
        }),
    ]
}
```

- [ ] 每次测试使用唯一消息标识和与场景一致的时间顺序。给同一消息序列插入模式切换、无关记录、第二个用户回合、缺页、旧终态、失败和中断，验证不会串用。用受控屏障或可观测状态等待，不能只让固定 sleep 到期。
- [ ] 若已有获准的独立 2.6.6 测试环境，补实际接口与记录结构对照，保留字段和顺序，不取日常历史。若没有，标为现场待复验，继续以下任务。

**验收**　至少复现旧候选的“首条成功、后续待发”“空闲立即发送无请求”“忙时暂存后无法接力”。每个失败写明首个拒绝点、最终保存原因及计数。若某现场异常无法复现，列出已排除条件和缺少的最小证据，不能把假设改写成事实。

### G1　区分全新发送与自动接力（P0）

**定位**　`N/actions.rs:5899–5949、7101–7180`，`N/outbox.rs:899–914`，`D/opencode_outbox.rs:861–934`。

- [ ] 追踪 `direct_native_queue`、两处 `has_prior_row` 和实际行状态。不要把“历史上出现过任何一条 outbox 行”视作“当前仍有需要等待的本地队列”。按同设备权限、同会话、同作用域、同路由与代次检查真正拥有派发权的行和在途屏障。查证所有者时不能忽略同目标其他设备已认领或未决动作。
- [ ] 在派发前明确区分以下意图。以稳定事务事实判定，不能只根据 `current.state == NotSent` 猜用户意图。保留真实阻塞待办、设备、身份、目标、修订、重复动作及单会话串行检查。

| 意图 | 唯一合法结果 |
| --- | --- |
| 用户确认新的普通消息，未暂停，无真实本地积压或未决屏障 | 空闲按普通路径发一次，忙时只交已验证的原生队列一次。历史已完成记录不永久锁住新动作 |
| 用户手动停止后原回合已结束，再明确输入一条新消息 | 允许在当前目标和实际前置条件满足时提交一次。中断本身不得释放旧本地队列或重放被中断的消息 |
| 已暂停或存在须保序的本地未发行 | 新意图按已确认规则留在本地，不绕过队首。已有待发或结果未知时不能凭新点击隐式确认旧项 |
| 后台唤醒、重连、重启、从其他会话返回 | 仅按 G2 的正式证据推进本地队列。界面重挂载本身不产生提交 |
| 审批／待答阻塞、状态无法核实、目标失效 | 阻止依赖它的新派发，保护草稿和原行。不以前端缓存的空闲提示代替后端核对 |

**验收**　同一原窗连续三轮“发送 → 正常完成 → 再发送”，原会话每个动作正式记录各 1 条，旁观和重投均 0。再跑“停止 → 手动继续 → 回答 → 正常完成 → 再次发送”，两个新动作均各 1 条，旧动作无重投。另一窗有同目录或同 SID 的历史记录不能影响本窗。保留有真实积压时的 FIFO 和未决屏障。

### G2　让队列识别真实的回合结束（P0）

**定位**　`N/projection.rs:1244–1257、8977–9135`，`N/actions.rs:3645–3695、11259–11536`，`D/opencode_outbox.rs:638–933`。

- [ ] 区分“入队时的前序回合”“该行自己启动的回合”“这个回合的终态”。`no_previous_proven` 只说明入队前没有前序，不能充当该行执行后的自然结束。`confirmed` 只说明消息已交付。补齐旧行迁移、状态更新及重启恢复，无法归因的旧行保留待核对，不批量重置。
- [ ] 原生提供可靠关联时优先用它。缺少父消息 ID 时，核对同一目标和代次内的正式用户消息 ID、消息序列或游标、回合边界和终态。只有能证明所选动作和结束事件一一对应时才记 `natural_end`。单独看到最新 `idle:succeeded`、助手片段完成、时间戳变化或同文回显均不够。多个可能归属、期间新用户消息、记录缺页、顺序不确定、状态冲突时保持未知。中断或失败不能被助手的 `completed` 误判为自然成功。
- [ ] 接通忙时暂存首行的终态处理。核对 `previous_turn_id` 和真实原回合，使用 `record_previous_turn_terminal_for_queued_row_conn` 或等价条件更新。不能只更新“更早的本地行”，原回合可以来自桌面。仅在原目标、原行、原代次仍匹配时更新。后继行沿用 `bind_started_turn_for_row_conn` 及终态持久化，不能覆盖已证中断。
- [ ] 锁外回读正式证据，锁内重验队首、作用域、当前暂停状态、修订和认领权。重启、重复结束事件、两个消费者竞争时仍只派一次。按 D24，只有确证自然结束且当前可接收才自动接力。无法核实时提供可理解的等待原因与用户可执行的安全操作。

**验收**　扩展 `rework_f5_sequential_relay_waits_for_busy_confirmed_and_natural_end` 的第一段。在同一个忙碌原回合下暂停、排甲乙丙、恢复，此时投递 0。只有时间变空闲仍为 0。补充对应原回合的完整自然结束证据后甲恰发 1 次，甲已确认但尚未结束时乙为 0。直到甲、乙分别自然结束才依次发乙、丙。中断、失败、缺页各跑一组，后继自动派发 0。加入重启和重复事件，最终不多发、不漏发。

### G3　空闲“立即发送”与运行中插队分流（P0）

**定位**　`M/OpenCodeNativeQueue.tsx:750–819`，`M/OpenCodeNativePanel.tsx:1952–1969`，`M/opencodeNativeApi.ts`，`R/opencode_native.rs:274–356`，`N/actions.rs:7191–7215、7976–8011`，`D/opencode_outbox.rs:1490–1571`。

- [ ] 当前入口要求 `frozenObjRev` 非空，但空闲时本来就没有忙碌回合修订。不要简单删除校验。后端分别声明空闲时选中未发项可直接交付、运行中可插队及临时限制。按用户看到的操作种类冻结意图。可新增明确的空闲派发动作，或在既有控制动作中加入可验证的预期状态，两端的请求和执行分支必须一致。
- [ ] **空闲**且可发送时，核对原行、能力、作用域、所有者、当前确实空闲及未决屏障，只投所选本地未发项，沿用其原消息 ID 和冻结载荷，走普通投递，无 interrupt、无 steer。不得因为触发的是旧行而自动投递其他项。若已切到忙态，拒绝旧点击并刷新，不能自行改为打断。
- [ ] **运行中**仅对已证路径开放，确认可能打断后，冻结原忙碌回合和所选原行。优先原生 steer，不预停。无可验证路径时隐藏，不以先停止、再投递作未经核验的兜底。原生 inbox 改投仍是原行 PATCH，禁止搬回本地重投。
- [ ] **已暂停、状态未知、缺少必需依据**时遵循原设计。保持暂停语义，不暗中恢复。已支持但暂不可执行时置灰并说明原因，不支持或不适用则隐藏。不得出现可点击却静默 return 的入口。
- [ ] 三种修订各自比较。能力修订校验原目标及契约，回合修订校验当前动作观察到的回合，本地行修订校验原队列项。将 `outbox_row_revision` 从请求一路传入认领事务，在事务中按同一生成规则重算行修订。不能把插队控制动作的当前回合修订与原发送行通常为空的 `frozen.object_revision` 比较。正常选择新回合中的旧待发项时，原行和当前回合需各自有效。
- [ ] 改写 `I/opencode_native_windows_first_send.rs:13615–13664` 的测试，先经正常路径生成一条真实可操作的待发项并证明正例成功，再分别改变行或回合。保留原“不存在的行”反例。新增 `V/OpenCodeNativeQueue.test.tsx` 用例，检查用户点击后是否真实发出正确请求以及所用修订头。

**验收**　空闲可用时点 1 次，原消息正式交付 1 次，中断为 0，其他项不抢发。忙时取消为 0，确认后只投原行 1 次。仅行变化、仅回合变化、空闲变忙、重复点击及后台竞争分别验证，错误投递和额外打断均为 0。原窗口、附件身份及权限保护不减弱。

### G4　切换会话、冻结目标及待核对动作（P0）

**定位**　`N/windows_projection.rs:3834–3892、4163 起`，`N/projection.rs:2305–2386、8394–8411、10000–10009`，`N/actions.rs:3581–3648、7333–7375、7916–7929、8188–8199`，`D/opencode_outbox.rs:938、1410–1420`，`M/OpenCodeNativeQueue.tsx:335–482、673–700`。

- [ ] 复现 W1 → W2 → W1，分别测试服务和进程保持、原窗口退出、同 PID 换 boot、同端口换服务、原客户端仍存活。记录原窗口、服务、路由和契约各自是否真的变化。避免将普通面板卸载、订阅重连或缓存暂缺等同永久换代。若身份确实变动，保留旧项待核对，不自动绑定到新目标。
- [ ] 核实 `windows_read_frozen_send`、`windows_queued_send_snapshot`、后台恢复和最终 claim。对比入队时冻结的目标、scope、路由版本、实际契约摘要和附件凭据，不能只读取当前契约。短期页面标识变化和真实目标漂移分别处理。冷恢复缺必要证据或已发生契约漂移时禁止直接续派。
- [ ] 不能只与最近发布的页面缓存比较。停止、改投、撤回、重绑和插队在用户看到的原对象与派发时的正式对象之间建立同一条可追溯证据。尤其核对 `busy_turn_id` 的最后消息 ID 与 `session_busy_stamp` 的回合语义。避免旧页面仍显示 A、后端首次忙态读取已是 B 时直接停止 B。写前已能观察到变化则零业务写。上游不提供原子条件时保留写后核对及剩余风险说明。
- [ ] 按 S4 复现重绑失败。区分“确定尚未发出且已终结的控制动作”“真正结果未知且需核对”“仍有正文的待发项”。后端查账证实 `not_sent` 后仅释放对应控制锁，原行及草稿不变，不把控制动作当成第二条可发送的消息。真实未知时保留只读核对，核对成功后恢复操作。不得统一清除锚点、批量重发或抹掉旧记录。
- [ ] 复核 Mac 取原视图后等待 Unix 桥、再读取当前快照生成诊断和修订的顺序。异步等待后原窗口、服务、作用域和视图代次须仍匹配。保持已有 H02、未登记组合停写及桥仅作旁证的边界。

**验收**　A 正常结束 → 打开 B → 返回 A → 明确发新消息，A 正式新增 1 条，B 为 0。仅来回切换不产生自动重放。未刷新页面发生回合替换时旧点击不能作用于新回合。重绑失败不产生幽灵待发项，不让无关队列永久置灰。真正换代与证据不完整时仍拒绝。原行和已完成消息都保留可核对性。

### G5　查清首次切换模式失败与错误提示（P1）

**定位**　`N/actions.rs:7931–7973、9066–9099、11752–11813`，`N/windows_projection.rs:1398、3834–3892`，`R/opencode_native.rs`，`M/OpenCodeNativePanel.tsx:3808–3900`，`M/OpenCodeNativeQueue.tsx:969–977`，`src/i18n/locales/zh.json` 和 `src/i18n/locales/en.json`。

- [ ] 分别覆盖刚结束回复、答题后、持续空闲、有真实阻塞待办、刷新竞争、不可见或失效的智能体。复现首次切 Plan 或 Build 预检失败、同一模式稍后成功的时序。核对会话活动时间、主智能体列表与作用域、设备权限、原窗版本、claim 冲突和真实请求是否发出。单个 `precheck_failed` 不能反推出具体环节。
- [ ] 保留原有终态兼容性，另记录可定位的失败阶段与稳定原因码。区分初次阻塞、派发前拒绝、后台最近一次复核和已恢复的错误。不要把旧错误一直展示成当前阻塞原因。诊断只用匿名动作代号、状态、相对时间、修订是否一致和计数，严禁输出正文、答案、凭据、原始路径、私有地址或可重放令牌。
- [ ] 为 `OC_ACTION_CONFLICT` 区分等待前一回合、另一个动作正在处理等情况。为 `OC_GENERATION_MISMATCH` 区分核对阶段和实际变化的维度。只有确实在等原实例时才提示“等待连接”。明确显示“消息已送达但回合结束尚未确认”“本地已暂停”“上次操作结果待核对”等真实状态。按钮文案体现当前可执行动作。暂时受阻的停止和审批决定应置灰，能力不支持或对象不适用时才隐藏。中英文同步。
- [ ] 模式预检明确未发时，保留用户选择和可重试入口。模式切换未决时只核对原动作。不得自动切换或代发。若存在真实的发送阻塞条件，按条件解释，不能让已终结的模式失败持续锁住普通发送。

**验收**　两种模式都跑首次成功和首次失败后再次成功的测试。模式失败不得新增发送队列项，下一次合法发送恰交付一次。切模式已成功时手机显示真实模式。用例必须能区分 S1、S3、S4 的不同阻塞原因。不能复现首次失败时，交付能在下次识别失败阶段的脱敏诊断，报告仍标未复现，不能宣称现场根因已确认。

### G6　把旧失败归因到具体断言，保留保护（A14）

- [ ] 对照上轮结果第 4 节，为 `opencode_native_windows` 的 2 项和 `opencode_native_windows_first_send` 的 29 项分别建立用例清单。列出失败名、期望、实际首个错误、归属到实现／旧预期／夹具／环境的证据、处理提交与复跑结果。没有上次完整日志时记录这次成功复现的数量和差异，不虚构逐项对应。
- [ ] 旧平台门用例改为当前有效的输入和拒绝路径。7a 中明确期望 OpenCode 旧注入成功的断言与现行 NativeOnly 冲突，改验旧通道零写，同时保留其他工具及实际队列仲裁覆盖。禁止为测试重开旧通道。
- [ ] 区分 `post_action`、`post_action_app`、`post_at_view`。旧点击、离线、重启测试不得在 POST 前偷偷刷新视图或补最新令牌。纯本地暂停检查原修订，撤回检查原行，插队同时检查行和回合。5a 与冷恢复失败应先核实 G1–G4，不能全部算旧夹具。第 11 个附件须命中数量上限。若仍偶发先报绑定失效，查清修订何时失效，不能只用定向通过结案。
- [ ] 移动端回归至少覆盖 `V/OpenCodeNativePanel.test.tsx`、`V/OpenCodeNativeQueue.test.tsx`、`V/OpenCodeNativeInboxReEdit.test.tsx`、`V/OpenCodeNativeQueueControlIsolation.test.tsx`、`V/OpenCodeNativeAttachmentIsolation.test.tsx`、`V/OpenCodeMacAdmission.test.tsx`。单独复跑 `V/SessionDetail.test.tsx` 的既有书签超时，再跑全量。保留实际未通过的项目。补一条真实形状的问答卡用例和一条独立 permission 卡用例，不能用一种代替另一种。

**验收**　旧用例的每个变更都能解释保护目标是否仍在。禁止删测、扩大超时掩盖竞态、跳过关键平台、全局 mock 放行或把零收集算通过。两个 Windows 套件全量分别给出结果，尚有失败不能标为全绿。

### G7　独立验证、重建与回交

每组按适用任务先红后绿，Windows 从仓库根运行。先做定向测试，再在冻结候选上串行进行全量验证。计划里的命令不代表已经运行。

```powershell
git status --short --branch
git rev-parse HEAD
git diff --check
cargo test --manifest-path src-tauri/Cargo.toml --locked --features opencode-coordinator-tests --test opencode_native_windows_first_send queue_r2_ -- --test-threads=1
cargo test --manifest-path src-tauri/Cargo.toml --locked --features opencode-coordinator-tests --test opencode_native_windows_first_send rework_ -- --test-threads=1
cargo test --manifest-path src-tauri/Cargo.toml --locked --features opencode-coordinator-tests --test opencode_native_windows_first_send p2_attachment_ -- --test-threads=1
pnpm exec vitest run tests/mobile/OpenCodeNativePanel.test.tsx tests/mobile/OpenCodeNativeQueue.test.tsx tests/mobile/OpenCodeNativeInboxReEdit.test.tsx tests/mobile/OpenCodeNativeQueueControlIsolation.test.tsx tests/mobile/OpenCodeNativeAttachmentIsolation.test.tsx tests/mobile/OpenCodeMacAdmission.test.tsx
pnpm exec vitest run tests/mobile/SessionDetail.test.tsx
pnpm check
pnpm build:mobile
pnpm exec vitest run tests/mobile
cargo fmt --manifest-path src-tauri/Cargo.toml --all -- --check
cargo check --manifest-path src-tauri/Cargo.toml --locked --lib
cargo clippy --manifest-path src-tauri/Cargo.toml --locked --lib -- -D warnings
cargo test --manifest-path src-tauri/Cargo.toml --locked --lib opencode_native -- --test-threads=1
cargo test --manifest-path src-tauri/Cargo.toml --locked --lib opencode_outbox -- --test-threads=1
cargo test --manifest-path src-tauri/Cargo.toml --locked --features opencode-coordinator-tests --lib opencode_native -- --test-threads=1
cargo test --manifest-path src-tauri/Cargo.toml --locked --features opencode-coordinator-tests --test opencode_native_windows --test opencode_native_windows_first_send --test opencode_native_windows_revoke --test opencode_native_windows_phase3_fixup --test opencode_native_windows_window_only_create -- --test-threads=1
pnpm tauri build --no-bundle
Get-Item -LiteralPath src-tauri/target/release/tuvis.exe | Select-Object FullName,Length,LastWriteTime
Get-FileHash -LiteralPath src-tauri/target/release/tuvis.exe -Algorithm SHA256
```

- [ ] 在首条失败时记录原因，独立套件继续跑。若合并的 Cargo 命令因前一个套件失败提前停止，后续目标逐个单跑。报告重新编译时使用的提交、构建特性、产物实际路径、字节数、SHA-256、时间及依赖。核对产物确实来自本次构建，不启动或替换日常程序。
- [ ] Mac 同一候选按原双平台计划 T9 运行，覆盖 `I/opencode_native_remote.rs`、`I/opencode_pin_readonly.rs`、`I/opencode_attachment_binding_regression.rs`。Mac 保留 H02 已审核范围及 Unix 桥旁证。不得登记新的构建来换取成功。Windows 不改变手工外接拒写、命名管道、设备授权或实例归属。
- [ ] 新建 `docs/engineering/acceptance/2026-12-21-opencode-queue-recovery-results.md`，保留既有报告和用户手测表。按下表填每个场景、每组修复和上轮失败的对应结果。记录开工基线、代码候选、报告提交及完整变更范围。每个未闭合项明确写出已证事实、仍缺的证据、最小后续核对条件。

| 场景／任务 | 平台、构建、形态 | 基线复现及首个失败点 | 根因、修复位置和提交 | 测试名、命令、收集及失败数 | 目标写／旁观写／重投 | 回读结果及状态 |
| --- | --- | --- | --- | --- | --- | --- |
| 每项单列 | 各平台分别记录 | 复现、未复现或受阻 | 推断与已证区分 | 零收集单列 | 未执行不能填 0 | 通过、失败、受阻、未执行或待用户手测 |

**本轮交付条件**　候选可定位、S1–S4 有同会话回归、G0–G7 每项有结果，连续发送、空闲立即发送、忙时恢复和切回原窗四条核心路径分别提供真实入口的隔离证据。若真实版本、Mac 或用户手测未覆盖，标明适用范围。不能把“已经添加测试”当作通过，不能用旧版成功截图给新候选签收。能修复的问题继续修，剩余只有外部条件时交回原会话复审，不等待用户再做实验。

## 3. 新候选交付后才做的用户验收

当前不需要用户补测。由执行者先完成隔离复现和自动化，提供可辨认的新候选及正确隔离说明。用户届时优先验证以下四条，可参照[原手测清单](../acceptance/2026-12-20-opencode-windows-macos-manual.md)。不要求用户尝试制造故障、重复点击未知动作或清除原队列。

| 编号 | 用户操作 | 预期 |
| --- | --- | --- |
| H11 | 新测试会话连续问三轮，每轮等回复完成，中间切一次可用模式 | 每轮都能送达，切模式结果准确，不遗留本地待发 |
| H12 | 停止一个无害回合，等明确结束，再主动连续发两次，每次等待正常结束 | 两条新消息分别送达一次，旧消息不重发 |
| H13 | 在 A 正常完成后转到 B，再回 A 发送 | A 收到一次，B 不收，不要求重新绑定 |
| H14 | 忙时暂停本地派发并暂存消息，恢复后等原回合自然结束。另有可处理的空闲待发项时单独检查立即发送 | 恢复后正确接力。空闲立即发送可执行或有明确的不可用原因，不能无响应，不得重复交付 |
