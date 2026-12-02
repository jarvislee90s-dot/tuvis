# 兔维斯远程 Web · 剩余修复设计与逐项执行单

> **复审后续作入口。** 下文保留集成候选在冻结前的任务和基线。当前开发使用 `tuvis-worktree2` 中的 A 保存点 `28296610` 及其后续文档提交，按[复审后的逐项执行与验收单](../plans/2026-12-02-remote-web-reviewed-closeout.md)开工。

> **执行入口。** 独立执行 Agent 使用 `subagent-driven-development`，保留 C00–C15 编号。本文件补充并更新 [11 月 29 日收口计划](../plans/2026-11-29-remote-web-integration-closeout.md)的当前状态、修复范围和通过条件。原计划中未被本文收紧的验收仍有效。不回退重做整轮，不重画已确认的 UI。最终验收回原设计会话。

**目标。** 保住已验证的实现，收口队列、主机归属、偏好与草稿的行为缺口，完成手机布局和组件验收，最后交付一份可复查的候选。一个过滤测试通过只证明该场景，不代表对应任务完成。

**架构与技术栈。** Rust／Tauri／SQLite 维护宿主、队列和回执事实。React／TypeScript 维护按主机及会话隔离的界面状态，不替宿主猜测。继续复用现有协议适配、账本、生产组件和测试基础设施。以 [总纲 D22、D23](../../MASTER-PLAN.md)、[整体设计](2026-11-22-remote-web-workspace-ui-design.md)、[手机续作设计](2026-11-29-remote-web-mobile-follow-up-design.md)为设计依据，[交互 HTML](2026-11-29-remote-web-mobile-follow-up-preview.html)仅作视觉与交互对照。[ZCode 官方桥接契约](../decisions/2026-10-24-zcode-official-bridge-contract.md)为协议事实参考，不把夹具假设当成官方能力。

## 1. 接手基线与分工

- 工作树 `/Users/jarvis/Documents/tuvis-remote-web-integration`，分支 `feat/remote-web-ui-integration`。截至本设计核对，HEAD 为 `a25e44fdf78e10656587addecd93f458d7572eed`，其上有 108 个已跟踪文件改动，另有未跟踪测试、证据及文档。该 SHA 不是最新实现候选。上轮已被判阻断的 `7aa2c203` 也不是续作点。
- 开工记录 `git status --short --branch`、`git rev-parse HEAD`、`git diff --cached --stat`、`git diff HEAD --binary | shasum -a 256` 和相关未跟踪文件。设计核对时已跟踪差异摘要为 `65d228b403997ec1d015b443429baa65e33d0f4c5eaa54d7d325071ccad4d69e`，不包含未跟踪文件，不能替代完整快照。交接时若已有合法后续改动，核实实际起点并保留，不 reset、强切或覆盖。只发 SHA 不会带过去当前未提交的实现与参考文件。
- C01 模块独立复跑 `cargo test --lib services::zcode_control::bridge::` 为 **167 通过／10 失败**。`bridge_final_binding_tests` 11 条包含于 24 条 deadline 用例，单独计数不能替代模块验收。`C03 no-wake`、偏好和附件等绿灯按上一轮报告保留为分项证据，不提升为当前任务验收结论。
- 写实现由主执行 Agent 负责。`test-engineer` 写可控时序的回归，`code-reviewer` 独立看实际接线，`test-runner` 独立复跑。视觉需要时按项目规则让有视觉能力的审查者对照 HTML 与真实组件 `pnpm dev:gallery`。测试使用隔离账本、受控宿主及回环服务。终端屏读诊断若触发项目纪律，先用 `win-console-inject-probe` 取相应证据，不改真实账本或靠手抄屏面证明真机。
- 只给有真实产品取舍或需要外部授权的项标「待裁决」。先记录影响与依赖，继续不依赖它的任务。确为前置而无法拆开时，派 `architect` 判断分割、已有契约及保守路径，意见不等于用户批准。遇总纲冲突报告并停该范围，不改 `docs/MASTER-PLAN.md`。若以目标模式运行，遵循当时生效的全局停止与轮次规则。

## 2. 任务地图

| 任务 | 当前判定 | 下一轮要交付什么 |
| --- | --- | --- |
| C00 | 保留 | R01 防重发和通用接力保留门，不重写 |
| C01 | 部分完成，阻断 | 修索引完整性、缺口恢复和订阅回收，完整 bridge 与生产写链通过 |
| C02 | 首入队事务未完成 | 队列项与前序证据同时落库，无 worker 重启不误发 |
| C03 | 部分完成，阻断 | Codex 零帧可收口、尾轮不伪空、最终单快照复核 |
| C04 | 部分完成 | 原范围内详情和插队对账同主机，对旧载荷保守。专用首写扩围单列 |
| C05 | 安全部分续做，产品选择未决 | 原请求可核对，不猜归属、不自动再发。无证据时的正式产品策略待用户定 |
| C06 | 部分完成 | 修无锁覆盖和晚追加丢操作，保存结果可解释 |
| C07 | 部分完成 | 原 ID 按真实终态结算，退役旧入队 ID，附件租约不串 |
| C08 | 有实现，未结案 | 整次 Apply 同一所有者，单次有效回读，超时可核对 |
| C09 | 有实现，未结案 | 书签／文件定位揭示实际正文，待处理和屏读保留正确 |
| C10 | 有实现，证据须更新 | 在当前边框与表面重跑对比度和浅深样板 |
| C11 | 有实现，待组合复验 | 紧凑顶栏、附件入口、主动作和回焦按原设计验证 |
| C12 | 有实现，待交互复验 | 同题同卡，长题仅一表单，关闭、焦点和动作区闭环 |
| C13 | 有实现，依赖身份线 | 链接、文件、锚点和反向定位同一地址语义，主机不串 |
| C14 | 有实现，依赖折叠线 | 单行摘要、格式化视图和原文复制不回归 |
| C15 | 未完成 | 同一最终候选上的门禁、独立复审与未验账本 |

**集成顺序。** C01 与 C03 独立，C01 本地通过再集成 C02，但 C02 的事务设计和隔离测试可先准备。C04 的确认身份供 C05、C06、C13 消费，不挡它们用固定身份先写局部反例。C07、C08、C09、C10 可先做，有共享文件或所有者状态时串行落地。C11 保留 C04／C06／C07／C08 的行为，C12 保留 C09 的事实并用 C10 主题，C14 在 C09 后联验。最后在整合了已验改动的工作树跑 C15，不把 C01 或 C05 变成全局等待点。

## 3. 本批共同设计约束

| 边界 | 要保住的事实 |
| --- | --- |
| 目标身份 | 已确认主机、配对代际、工具、会话、必要的工作区或执行代际共同限定动作。异步完成不得在返回时换目标，身份未知与确证不匹配均不能取得可写状态。 |
| 最终写入 | 初检不是授权凭据。真正写出时，目标和当前事实仍须一致。普通发送不打断。自动派发只认实际前序自然成功且可输入，且一次一个 FIFO，不能借旧完成或合成状态放行。 |
| 写入结果 | 确证零写、确证已写待确认和写出未知分开。确证零写按任务规则保持原项、顺序和必要屏障。未知只核对原 ID，不当作普通未发送自动重投。 |
| 页面及持久状态 | 表单卸载不丢原动作的结算所有权，也不让旧回执清新数据。一次真实持久提交对应一次可核对结果。界面承载、留队、设置回读各自有证据，不能互推。 |
| 证据 | 行为测试经过真实生产入口和相应持久记录，使用受控输入。绿色断言要能在撤掉相应修复时变红。浅深和尺寸用真实组件对照。真宿主、Windows／PWA 和触屏缺证据单列，不阻塞可独立完成的本地任务。 |

## 4. 队列线

### C00 · 保留防重发基线

**位置。** `src-tauri/src/inject/queue.rs`、`src-tauri/src/database/dao/inject_queue.rs`、`src-tauri/src/adapter/scan_bus.rs`。不另建账本，不为启用通用队列虚构回合事实。

- [ ] 接手时及 C01–C03 集成后各跑 `cargo test --lib reserve_persist_failure_blocks_any_text_write`、`cargo test --lib restart_after_sent_persist_failure_does_not_resend`、`cargo test --lib r02_` 和 `cargo test --lib r03_`，分别记录结果。
- [ ] **通过条件。** 认领失败时零停止和正文出站，写出后落账失败且重启不重发。缺真实前序回合证据的通用来源仍不开自动接力。C00 不替代专用队列负例。

### C01 · ZCode 索引、订阅与最终写入

**位置。** `src-tauri/src/services/zcode_control/{bridge,relay,projection,command,wire_e2e}.rs` 与 `bridge_*_tests.rs`，连接本地队列及已有反馈。先保留游标、重订阅隔离、逐桥序号及最终绑定守卫，修同一事实在分支间的口径，避免再加全局补丁。

**设计。** 「桥曾报告过行」只可诊断，不是跳过判据。生产判定区分 **确认覆盖、部分可读、覆盖未知**。以当前连接代际、权威工作区列表和新鲜快照为准。只有可证明相关索引覆盖、同一个目标唯一、绑定仍有效，才可在缓存绑定、新绑定或最终 writer 放行。合法完整空集与缺桥、尚未经快照、隔离、耗尽不同。若健康视图证明与故障范围不相交或提供等价完整覆盖，可独立恢复。若协议范围未证，不拿历史数据推定。健康部分可保留读面，不将其投影误用作可写完整视图。先记录实际生产所用索引范围，不写死「每桥必定只报告本工作区」或「每桥必定覆盖全窗口」。

| 子任务 | 实现与验收 |
| --- | --- |
| **C01a · 收敛覆盖判定** | 把 `rows_ready`／`confirmed_row`／`load_tasks`、缓存和新绑定、会话 ACK 提交和 writer 的可写资格收敛到同一证据。缺桥、耗尽、缺快照及目标潜在重复不放行。旧行被清空不等于从来没有目标。补缺桥、已有缓存、重复目标的负例，再补可证明范围互不影响时的健康桥正例。按真实 bridge ID 和代际区分 A/B，夹具不能用相同的任务行反查成同一桥。 |
| **C01b · 缺口重索引** | 收到当前有效订阅的完整新快照时，以同覆盖范围替换旧视图，旧行没再出现可确认为删除，不能留下永久隔离项。旧代际、部分快照或其他桥的旧视图不能确认恢复。控制「无新快照、只恢复一部分、相关范围覆盖充分」三个阶段，不允许夹具自动发新快照模糊红灯来源。 |
| **C01c · ACK 安装与耗尽回收** | ACK 仅证实订阅被受理，不能替代匹配的快照。仅当前连接、桥、订阅类型、请求 attempt 的 ACK 能安装。保留 manager 串行化。测试先给在途的第一请求 ACK 再验下一入口的序列化与复用，底层替代 attempt 单独测。超时或取消后的迟到 controller ACK 按正确类型回收，不能误退活订阅。耗尽的同代桥零新增订阅，迟到 ACK 不恢复 ready。全部桥耗尽且无权威覆盖返回 `NOT_READY`，不同时要求伪装成功空列表。换代后按新快照恢复。 |
| **C01d · 整链收口** | HTTP → 本地队列 → Bridge → Relay → 受控宿主，保留零写回传、同桥顺序与新代际隔离。覆盖目标回合或队列在写前变动、ACK 丢失、终态背压、普通／守卫混排及断链。确证零写及时返回，写出未知不回收序号、不重发。完整正例最多停一次，只送所选项，其余顺序不变。 |

- [ ] 对账原 10 条失败。索引范围：`c01_bind_cached_session_with_exhausted_other_workspace_is_not_ready`、`c01_bind_current_duplicate_session_with_exhausted_workspace_is_not_ready`、`c01_load_tasks_does_not_accept_index_after_workspace_open_failure`。缺口恢复：`controller_gap_reindexes_before_binding`、`enum_bridge_gap_keeps_other_workspace_rows`、`rejected_multi_workspace_indexes_recover_only_after_all_clean_snapshots`。订阅安装：`c01_bind_current_concurrent_controller_subscribe_is_serialized`、`c01_bind_and_bind_current_controller_subscribe_is_serialized`、`concurrent_controller_subscriptions_on_same_bridge_do_not_leak`。耗尽：`c01_retired_id_capacity_exhaustion_rejects_further_subscriptions`。
- [ ] 每条记录实际原因、修产品还是修夹具，涉及的生产不变量与写帧断言。串行可用于定位，不能用串行通过替代默认并行门禁。`test-engineer` 修夹具时要保留「只一个有效订阅安装」「旧 ACK 不激活」「未知时零动作写出」的真实断言。
- [ ] **通过条件。** `cargo test --lib services::zcode_control::bridge::` 全部通过，保留并用邻接负例复验 `cargo test --lib c01_`、`cargo test --lib d23_jump`、`cargo test --lib services::zcode_control`、`cargo test --test zcode_control_remote`。出站和队列原位由生产链证实，不只单测判定函数。真实宿主覆盖范围与 `seq`／`messageSeq` 约束单独取证，不以本地假对端宣称已实机证实。

### C02 · ZCode 首入队与宿主前序同事务

**前置与位置。** C01 本地独立通过后再集成，受控账本用例可先准备。`src-tauri/src/services/zcode_control/local_queue/{service,store,types}.rs`、`src-tauri/src/remote/zcode.rs`，需要迁移时复用既有 SQLite schema／migration。当前 `service::enqueue` 先写队列、再 `notify`，后续 worker 写前序不能覆盖入队后立即重启。

- [ ] 在生产 HTTP 入队路径取目标的当前权威投影，区分可证的实际前序、可证的无前序与未知。与队列项和版本在**同一个 SQLite 事务**提交，缺可信归属时明确持久阻塞。用现有执行／回合 ID 与已证实的会话、宿主身份和代际关系，不能单靠空闲色或 PID。旧账缺字段按未知迁移，不用默认值当作成功。不在数据库事务里等待宿主网络。同请求重放返回原项，不能替换已持久化的前序。
- [ ] 用生产入队处理器和隔离库确认 A 先运行才收 B，入队返回后**不执行 worker、不补喂 A**，重开同库，首帧空闲但 A 无终态。断言 B 和阻塞原因持久，零自动出站。补落库故障不留下半条、A 失败／取消、无关成功、旧账未知，以及同一 A 成功且可输入的正例。
- [ ] **通过条件。** 一次只派 B，C 等 B 自己的真实回合。重启不丢前序、不误派、不重派。跑 `cargo test --lib services::zcode_control`、`cargo test --test zcode_control_remote`，重跑 C01 和 C00。真实 ZCode 宿主表现单列 C15。

### C03 · Codex 单快照、零帧收尾和恢复

**位置。** `src-tauri/src/services/codex_desktop_ipc/{history_view,adapter,connection,types}.rs`、`src-tauri/src/services/codex_control/{router,queue}.rs`、`src-tauri/src/remote/codex_ipc.rs`、`src-tauri/tests/codex_ipc_remote.rs`。保留已做的 no-wake 约束。

- [ ] **尾轮事实。** 最终 writer 从同一份当前权威镜像取实际尾轮、结果、运行状态、待审批／待答。用三态明确「确证空历史」「确定尾轮及终态」「尾部不可证」。引用链空但实体表有回合、快照过期或读失败归不可证，不 `.flatten()` 成空历史。裁决与原目标和暂停事实核对，不能借两次读各取有利结果。确证空历史不凭空变成自动接力所需的自然完成证据。
- [ ] **写入边界。** 所有确定从未写入的 writer 退出都为本帧结算 `NotSent`，包括首写权数据库读／CAS 错误、断链时清空未开始帧。标明实际原因，不把 DB 错误冒充用户撤销。如果已经可能写出，保持不可重投的记录，不能单因超时就回队。为零帧等待与租约提供明确的有限收尾，不能留下 `wait_sealed(None)` 无生产通知的路径。确认零帧且账本可写时，B 以原身份原顺序回队。账本不可用时保留屏障，恢复后只结算原动作，C 不越队。恢复只消解同一回合、同一原因的暂停，不被同一个旧结果重复挂起。
- [ ] **通过条件。** 用实际 writer 停点在首写权处注入 DB 失败、队列断链和同 ID 结果变化，分别断言零 `start-turn`、不永久 `Reserved`、无侧面唤醒及后续可核对。另测不可证的引用／实体冲突、原回合恢复不重暂停及成功只派一条。跑 `cargo test --lib services::codex_control`、`cargo test --lib services::codex_desktop_ipc`、`cargo test --test codex_ipc_remote c03_no_wake`、`cargo test --test codex_control_remote`，并补跑受影响的 `codex_ipc_remote` 邻接用例。

## 5. 主机、创建、偏好与会话状态线

### C04 · 同地址换主机下的详情与对账

**位置。** `src/mobile/{App,Board,SessionDetail,MessageComposer}.tsx`、`src/mobile/{api,pairing-epoch}.ts` 与 `src-tauri/src/remote/{api,server}.rs`。保留看板快照身份隔离与原受保护写入口，不退回名称／平台或缺身份兜底。

- [ ] 详情正文轮询、文件表发现和通用插队后续读取绑定**打开时或确认时冻结的**主机、配对代际、工具和会话。复用已存在的受保护消息读取，文件表和队列回查采用同样归属条件。拒绝错主机／会话的数据进入原工作区，`host_changed` 或过期响应不能走普通对账或重试。写、派生 GET 与提交结果同属原请求，不在响应时用新主机重新组装。
- [ ] **通过条件。** 非空 A、B 同地址且旧凭据仍有效，两端有同 `sessionId` 和队列项 ID。让 B 先到而 `/host` 未决，A 详情不显示 B 的正文、文件表或队列，旧确认无错目标写入，迟到的 A 回执不触发 B 后续读取或状态更新。同机重连不清无关草稿与偏好。跑 `pnpm test tests/mobile/pairHostSwitch.test.tsx tests/mobile/C04FirstSyncRace.test.tsx tests/mobile/Board.test.tsx tests/mobile/SessionDetail.test.tsx tests/mobile/MessageComposer.test.tsx`、`cargo test --test c04_guarded_session_messages`，并复验原通用发送／插队、新建、恢复的主机闸。
- [ ] **不自行扩围。** 原任务明确纳入通用发送与插队。ZCode 专用 `/zcode/actions`、`/zcode/local-queue/enqueue` 的首次写入主机围栏另列，保留对产品风险、旧端兼容及契约选择的报告。C07 的原 ID 只读核对不是这两条首写的证据。未获批准不扩大该专项协议，不以此推迟原 C04。

### C05 · 新建会话：请求可核对，归属不猜

**位置。** `src-tauri/src/remote/{api,server}.rs`、`src-tauri/src/inject/create_discover.rs`、`src/mobile/{CreateSessionSheet,Board}.tsx`。当前生产 `launch_attribution` 未提供可信会话 ID，注入测试返回 ID 不等于生产已支持。[新建原设计](2026-09-27-remote-session-create-design.md)和[整体设计 §10.2](2026-11-22-remote-web-workspace-ui-design.md#102-新建会话)仍有效。

- [ ] **先完成不依赖产品选择的部分。** 同一主机、原 request ID 只追原请求，对已发首句保留已知事实，不能将「没有可证会话 ID」当作确定未启动或引导普通重试。不以同目录、相同首句、唯一候选或测试注入数据写 `done`。只有真实启动实例能绑定宿主会话且已持久化才允许成功导航。原提交路径与宿主规范路径分开，关闭 Sheet 不截键、不抢导航，晚回执只结算原请求。只读核对不重新起窗或发送首句。
- [ ] **本地通过条件。** 无归属、读取失败、不同新会话碰到同首句和落账失败都不跳转、不重投。可信绑定正例才完成。关 Sheet 后移到他处，晚到 `done` 不带走用户，重开按原请求查看。暂存本地验证而非放开自动归属。跑 `pnpm test tests/mobile/CreateSessionSheet.test.tsx tests/mobile/create-api.test.ts tests/mobile/Board.test.tsx`、`cargo test --lib create_discover`、`cargo test --lib c05_` 及相关创建持久化用例。Windows 路径合同先夹具，真实路径与 CLI 结果另验。
- [ ] **C05 待裁决的产品分支。** A 是在首句加短令牌，会改变用户刚核对的正文，不能自行实施或宣称四家实机都可完成。B 是仅为有可靠 Hook／宿主证据的工具开放自动归属，按已验证来源覆盖。C 是无可信归属时显示实际提交阶段和「待核对」，允许返回看板手动查看，不自动跳、不重启、不重送。**推荐 C，自动归属后续按证据逐来源启用，该推荐不是批准。** 未批准前保守保留原跟踪、做好用例，不发布新默认流程，也不把 C05 勾为最终通过。只暂停这个产品分支。

### C06 · 无锁偏好提交与压缩

**位置。** `src/mobile/{board-preferences.ts,Board.tsx}` 与现有存储层。保留按操作合并、有锁路径和主机隔离。明文局域网没有 Web Locks 的路径必须真实可用，不能以两次顺序点击替代并发。

- [ ] **提交与压缩。** 唯一持久提交点区分「未提交」「已提交、派生视图待同步」「已提交且可见」。推荐使用跨页事务把提交、检查点更新和裁剪置于同一权威。沿用不可变检查点等方案也可以，但要证明慢写者不会覆盖新基线。若保持日志作为提交点，追加成功后读快照失败不能谎报操作未保存，更不能假回滚。只标记确实折叠进检查点的 ID。时间、ID 排序或新版本号不是提交顺序的证据。旧格式日志要能复读迁移，压缩后日志和去重元数据都有界。
- [ ] **通过条件。** 用独立写者和受控停点覆盖两条反例：A 复核完暂停，B 提交并压缩，A 不得覆盖 B。A 先生成 ID，B 先提交水位，A 晚落盘仍恰好应用一次。再验旧格式、追加成功后读失败、检查点损坏、存储不可写、隐藏项目组、换机后迟到提示和刷新复读。跑 `pnpm test tests/mobile/board-preferences.test.ts tests/mobile/Board.test.tsx`，另用本机同源有锁／无锁双标签近同时保存验收。没有设备级或浏览器容量边界证据时，只记相应场景未验。不能把 `44/44` 作为上述交错的证据。

### C07 · 原 ID 结算与附件租约

**位置。** `src/mobile/{workspace-state.ts,ZcodeControlPanel.tsx,MessageComposer.tsx,attachments.ts}`，保留 `src/lib/api/zcodeControl.ts` 与后端已有受保护只读契约。沿用已实现的原 ID 核对、草稿版本门和按提交批次清理。

- [ ] **原动作结算。** POST 和原 ID GET 统一对工作区、配对代际、会话／工具、动作 ID 做条件结算。明确拒绝或 `send_failed` 且有零写依据时解锁，保留原稿。真正未知仍只读核对，不发新 POST。查询确认入队时只清原版本及原批次，并退役匹配的 `lastEnqueueRef`，同文同附件的新显式提交应拿新 ID。迟到的旧 ID 不清除或覆盖重挂后的新动作。保留 Codex `codex_queued`、确定拒绝及人工继续的旧回归。
- [ ] **附件租约。** 取回并替换草稿时，仅撤销被替换条目的该次上传并释放租约。迟到回调必须同时命中原工作区、条目和活动上传尝试才能改状态。旧 `no_cwd`、旧 XHR 或旧提交回执不改变新附件入口，不清后加或另一会话批次。卸载与主动移除的 UI 语义仍分别处理。
- [ ] **通过条件。** 异常响应只查询原 ID，确认拒绝后保留草稿可显式再次操作。确认入队后下一次同文确实新增一条，且跨标签和迟到回执不重复。替换后旧上传迟到不禁用新入口，回调不跨工作区，清理只作用于原批次。至少跑 `pnpm test tests/mobile/C07ZcodeGuardedOriginalId.test.tsx tests/mobile/C07ZcodeReceiptEdgeCases.test.tsx tests/mobile/C07PendingSend.test.tsx tests/mobile/C07AttachmentUploadLateXhr.test.tsx tests/mobile/ZcodeControlAttachments.test.tsx tests/mobile/workspace-state.test.ts` 和对应 `zcode_control_remote` 守卫用例。

### C08 · 会话选项一轮 Apply 的所有权

**位置。** `src/mobile/{session-option-operations.ts,useZcodeControl.ts,SessionOptions.tsx,ModeBar.tsx,ZcodeControlPanel.tsx}`。基于当前实现验缺口，已有正例保留。不可拿终端 GET 或队列是否已知替代 ZCode 生效组合证据。

- [ ] 一次 Apply 以会话、配对代际与操作 ID 持有写入／回读所有权。提交前只把本次编辑合并到最新生效值，前提失效不把旧值写回。需多步时不互相挡自己的锁，明确拒绝、配对失效或结果未知后不继续后续写。每项实际成功有一次有效关联回读。旧 GET 不能结算新动作。超时进入可手动核对的状态，不只释放写锁或让 Sheet 无限 `applying`。
- [ ] **通过条件。** 验同时改模型与模式、第一步失败零后续 POST、卸载重挂、写前读失败、超时后可再核对、同文案的两次成功各有一次有效回读。直接断言 `kind: "selection"` 和 `kind: "mode"`，不能用 GET 总数下界替代按动作关联。队列未知不降格可信设置回执。跑 `pnpm test tests/mobile/C08SelectionPostRegression.test.tsx tests/mobile/C08TerminalRecheckOwnership.test.tsx tests/mobile/SessionOptions.test.tsx tests/mobile/zcodeControlHook.test.tsx tests/mobile/ModeBar.test.tsx`。

## 6. 详情和 UI 线

### C09 · 实际正文揭示与待处理状态

**位置。** `src/mobile/{SessionDetail,TurnActivityGroup,QuestionCard}.tsx`、`message-fold.ts`。保留已修的文件／step 接线回归，补普通会话书签定位。

- [ ] 普通及 Codex 的书签／文件定位统一按目标身份查实际正文节点。`[data-seq]` 壳存在并不代表正文挂载，先揭示所需折叠、等当前目标的内容落地再滚动。迟到目标在切会话后不抢位置，超时或确实找不到时不报成功。
- [ ] **通过条件。** 普通折叠消息的壳已存在时，点书签仍能展开正文再滚到真实目标。Codex 的逐工具与外层段都保留。同一未决题／审批只有一份表单，读历史或切栏仍能直达。无快照、异题不擦输入，只有同题可信明确空值才清。跑 `pnpm test tests/mobile/SessionDetail.test.tsx tests/mobile/SessionDetailReveal.test.tsx tests/mobile/SessionDetailCodex.test.tsx tests/mobile/QuestionCardDraft.test.tsx tests/mobile/QuestionCard.test.tsx tests/mobile/TurnActivityGroup.test.tsx`。真实终端屏读另验，不因本任务改来源语义。

### C10 · 共享交互表面证据更新

**位置。** `src/mobile/mobile.css`、`QuestionChoiceRow.tsx`、`skin-swatches.ts` 和生产组件 Gallery。优先验当前代码，不为生成截图另改主题。

- [ ] 跑 `pnpm test tests/mobile/MessageComposer.test.tsx tests/mobile/SessionOptions.test.tsx tests/mobile/QuestionCard.test.tsx`，用 `pnpm dev:gallery` 获取真实组件的 `320／360／390 CSS px` 对照。浅深和原计划规定的皮肤矩阵用实际变量、合成后的色值及截图核对，不复用边框变更前的证据。软键盘、触屏与 PWA 放 C15。
- [ ] **通过条件。** 输入区未聚焦也有独立表面。必要控件边界与相邻底面至少 `3:1`，普通文字至少 `4.5:1`，焦点／未选／已选／禁用／错误可区分。焦点环不会裁切或推挤布局，正文和轻量工具行不被加厚。

### C11 · 紧凑布局和输入主位

**位置。** `src/mobile/{App,Board,SessionDetail,RemoteSettings,MessageComposer,ZcodeControlPanel,SessionOptions}.tsx`。看板齿轮回焦已有普通测试，不按旧 `it.fails` 再重写。

- [ ] **通过条件。** 实际产品在窄屏显示一行看板顶栏、保留四类完整卡信息，详情的分栏和展开／折叠是两个直达键，低频项进 `⋯`。输入框下 `＋／实际设置摘要／发送或停止` 同行，旧问号移除，只有一个选项入口。按主机隔离的附件开关默认开，关闭只挡新增选择／拖放／粘贴，不清原附件或在途项。空闲空稿零帧、空闲可发、运行空稿只停当前回合、运行有稿只入队。不凭按钮标题断言行为。布局／设置关闭恢复焦点、位置和稿件。跑 `pnpm test tests/mobile/C11CompactLayout.test.tsx tests/mobile/RemoteUiReworkAcceptance.test.tsx tests/mobile/RemoteSettings.test.tsx tests/mobile/Board.test.tsx tests/mobile/MessageComposer.test.tsx tests/mobile/ZcodeControlPanel.test.tsx`，并做本地对照、保留六种布局及窄屏回归。

### C12 · 同题同卡与长题控制面

**位置。** `src/mobile/{InteractiveCard,QuestionChoiceRow,QuestionNavigation,QuestionCard,ZcodePendingCard,ZcodeControlPanel}.tsx` 及 Gallery。复用产品组件，保留各工具真实能力、终端屏读或协议回执，不把样稿当能力声明。

- [ ] **通过条件。** 同题同皮肤、同视口的 OpenCode／ZCode UI 共用同一组卡面原语。短题不打印重复元信息。长题只有一个可执行表单，Sheet 内有可达关闭入口，题身滚、动作区留底，打开移焦、关后回焦、答案不丢。待答消失则退出固定层。验证短横屏与软键盘不能盖住动作，真实设备证据另列。跑 `pnpm test tests/mobile/QuestionCard.test.tsx tests/mobile/AsyncQuestionCard.test.tsx tests/mobile/ZcodePendingCard.test.tsx tests/mobile/ZcodeControlPanel.test.tsx`，用生产组件做同题对照。不能因统一构图擅自把逐题改成整组提交。

### C13 · 文件链接的实际目标和安全预览

**位置。** `src/mobile/{message-render.tsx,artifact-links.ts,SessionDetail.tsx,FilePreview.tsx,useArtifactJump.ts,useArtifactImages.ts}`、`src-tauri/src/remote/{api,files}.rs`。C04 确认主机和读面身份后组合验。

- [ ] **通过条件。** 正文蓝色加常驻下划线。普通及 Codex 生产正文里有标题的 Markdown 链接，用同一解析结果做点击预览和「定位最近引用」。保留文件路径与定位片段的分工，路径进已授权的 `/file`，片段按实际能力定位或如实提示，不能猜。覆盖同名、大小写不一致、中文空格、Windows 盘符／UNC、外链与页内片段，旧页面缺身份时提供可理解的刷新恢复，不放松 D22 或新增文件根白名单。主机／工具改变则旧预览、列表、排队图片、回执不能落到新会话。手机回退恢复原对话和焦点，不把宿主绝对路径交给手机浏览器。跑 `pnpm test tests/mobile/C13DocumentLinks.test.tsx tests/mobile/C13LinkEdgeCases.test.tsx tests/mobile/C13MissingJumpNode.test.tsx tests/mobile/C13UncTitleBoundary.test.tsx tests/mobile/SessionDetailArtifacts.test.tsx tests/mobile/FilePreview.test.tsx tests/mobile/message-render.test.tsx`，并复验既有文件端点的身份拒绝和只读正例。历史会话不为预览而启动宿主。

### C14 · 工具摘要与原参数保真

**位置。** `src/mobile/{message-fold.ts,message-render.tsx,TurnActivityGroup.tsx,ArchiveDetail.tsx,CopyableTextBlock.tsx}`。保留已接上的按授权字段展示和 C09 揭示定位。

- [ ] **通过条件。** 收起只有一行，技能名、子 Agent 描述取已有授权字段，不泄露额外参数。展开合法参数分行缩进，长值折行，缺参数或截断如实降级，不补造或影响 Markdown 计划卡。实时与归档都逐字比较剪贴板和源 `toolArgs`，不同于格式化结果。仅有摘要的原生投影不扩字段面。普通和 Codex 折叠状态不影响定位到实际正文。跑 `pnpm test tests/mobile/C14ToolSummary.test.tsx tests/mobile/C14ToolArgsSafety.test.tsx tests/mobile/ArchiveDetail.test.tsx tests/mobile/TurnActivityGroup.test.tsx tests/mobile/message-fold.test.ts` 并核对 320 CSS px 无横向溢出。

## 7. C15 · 验收、冻结和交接

- [ ] **候选一致。** 冻结所有拟交付代码、测试和所引用的设计版本。没有对应授权不自行提交、推送、合并、打 tag 或发布。尚无候选 SHA 时可对同一已核对工作树做本地门禁，但不得标最终通过。按授权冻结后再做最终独立审查。最后一笔代码变动也要重验受影响范围。
- [ ] **全量门禁。** 根目录 `pnpm check && pnpm test && pnpm build:mobile`，涉及中英文案核对实际文本及键。`src-tauri/` 执行 `cargo fmt --check`、`cargo check`、`cargo clippy -- -D warnings`、`cargo test --features marker-helper -j 2`，按 CI 加适用的 `x86_64-pc-windows-gnu --all-targets --features marker-helper` 编译／Clippy。完整 bridge 模块必须按默认并行通过。此前 Rust `session_open` 并行偶发保留证据并诊断归因，不用单例通过、缩小 suite 或重跑洗绿代替。现有红灯必须报告原断言与归因，不降级门禁。
- [ ] **行为证据。** 在同一候选重跑 C00–C14 受影响面。回环和隔离账本记录实际目标、帧、结算与队位，前端记录真实请求、用户反馈与晚回执落地。真实 ZCode／Codex Desktop 宿主、Windows 实际目录与屏读、移动 PWA／触屏／软键盘及配对文件预览分别列出通过或未验，不以交叉编译、浏览器样板或注入枚举替代。用同宽度、同皮肤与同数据对照真实组件与 HTML，不改样稿来换绿灯。
- [ ] **最终 review 与单次交接。** 按 C00–C15 逐项交代保留、已实现待复验、本地通过实机未验、未做、待裁决或完整通过的事实。每项给起止版本、改动位置、定向及全量命令结果、独立审查结论、待补最小动作。另列计划偏差（原要求／实际／原因／影响）与裁决过程（触发／依赖／架构师意见／谁批准／当前结果）。若 C05 或专用首写扩围仍未决定，标明只暂停的范围和可选项，不据此延后不相关任务，也不把建议当成批准。
