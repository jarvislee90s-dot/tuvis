# #239 Windows Codex 定向 Stop 实施计划

> 逐任务执行 `superpowers:subagent-driven-development`；每批先红后绿，换独立子代理审核，主负责人复验。设计审核通过才进入 T1，不能拿写代码的人自评代替审查。

**目标：** 普通 Windows Codex 原线程被卡住时，手机要么能定向停止、看清队列状态，要么清楚知道为什么不能停；绝不误停、重发或错误推进。
**架构：** 同一 Stop 路由决策 → 冻结目标 → 确定唯一一笔动作 → 只读正式核对。生产 Windows UIA 独立取证，未通过保留禁用。
**技术栈：** 既有 Rust/Tokio、SQLite、Windows UI Automation、React/TypeScript、Vitest；无新通用控制服务。
**设计：** [产品验收 W1–W5、选路和证据门](../specs/2026-12-31-windows-codex-stop.md)。基线 `8fe0650607373554583257efe9c1665e4332fcc8`。

## 约束与审查重点

- 只做 Windows App ordinary/native 的 Stop 能力；保持 Mac 的 AX 与 Continue、其他平台/工具及原文本发送通道。拒绝坐标/按键、通用自动化、越过授权、NQ 插队或强制解锁。混用一套控件样本不能同时证明 Mac 与 Windows。
- 固定最易漏的五种回归：① IPC 能力有旧记录、实际已不可用（T1）；② 同 HWND 换线程或同一线程换轮、provider 滞后（T2）；③ 按了之后读不到正式终态及后台自动解暂停（T3/T4）；④ 两设备双击、旧手机重放/切页/重启（T3–T5）；⑤ 真实版本/语言、锁屏、断网场景与自动化夹具不同（T6）。
- 一个分支、一个 PR；按实际结果分项写：已代码验证、已验证的用户流程（夹具/真机分别记）、受限/未验证。以下命令是验证入口，不是已通过记录。Rust 命令均在 `src-tauri/` 执行，js 命令在仓库根执行。新测试命名包含 `stop239`；运行测试务必检查实际选择数量大于 0。
- 每项必须留下：基线/输入、RED 失败断言、GREEN 结果、实际功能观察、范围外事项和逐项 Review 结论；未过先退回当前任务。已有代码满足的路径补入口测试，不另造系统。

### T1　同一入口呈现真实的 Stop 路由（W1、W3）

**改动范围：** `src-tauri/src/remote/{codex_stop_escape.rs,codex_ipc.rs,ordinary_dev_native_send.rs,api.rs}`，必要的状态投影调用者；`InterruptTurnReq`/既有 Stop GET 均复用。增加内部纯函数 `resolve_stop_route(scope, facts) -> StopRoute`；状态 DTO 和提交端分别基于一次冻结的服务端观察。Windows 候选未验证先返回具体原因。阶段 T1 只接只读/纯路由与冻结票 DTO：在 T3/T4 的共同 claim 接入前，不能打开新的生产写入口或绕过原 handler。保持其它平台原有逻辑。

- [ ] RED：表驱动和真实 handler 封装测试：Windows ordinary + fresh/allowed/target → IPC；仅 implemented/evidence、无目标、stale、wrong epoch 均不得冒充 IPC；明确撤销/不允许的策略不能级联到 UIA；无唯一 build 但 IPC 与正式同回合证据已证仍具备路线资格；注入“IPC 报错但可能写过”→ UIA 调用量 0。展示与写路径均用同表，其他操作保持隐藏。确认旧码 RED。
- [ ] GREEN：实现替换两处平台/503 特判所需的 **Windows** 选路判定（真实 POST 接线待 T4）；保留现有 Mac 分支边界，IPC 遇错误返回原导向，不跨通道。Windows 只在无有效 IPC 且绝非策略拒绝时查询窄通道。对只读状态/后台轮询不做写，不构造“Desktop 版本 — = 管道坏”诊断。
- [ ] 验证：`cargo test --features hook-listener,codex-ordinary-native --lib -- stop239`、`cargo test --test codex_ipc_remote -- interrupt`；RED 和 GREEN 的实际入口/断言一并记录。验收：夹具显示普通 native 队列发送与 IPC Stop 可以独立同时有效；未完成共同 claim 的中间提交不宣称可操作。
- [ ] 提交、独立核查「旧状态误报/IPC 一笔后错误再触发」；主负责人核验后进入 T2。

### T2　Windows 只读取证 + 有界的专用 Stop provider（W2、W3、W5）

**改动范围：** `src-tauri/src/services/codex_desktop_stop/{mod.rs,windows_uia.rs}`（新 Windows 单操作模块）、本地 `src-tauri/tests/codex_stop239_windows_probe.rs`（新增 ignored/read-only 实机入口）。参照 `services/codex_question_skip/windows.rs` 的验证模式、`codex_desktop_window.rs` 的 loaded_thread 语义。不得连接 skip 写操作。

- [ ] RED：可注入观察源测试「0、1、多个、超限后暂见 1」；以错误官方包/登录代际/复用 PID/HWND、同窗换线程/同线程换轮、节点迟到、disabled/offscreen、错误 role、能 Invoke 的同名非目标、锁屏为反例，实际写入计数必须为 0。未评审 profile 即使完美候选也不许写。
- [ ] GREEN：`observe_stop(scope, deadline) -> Candidate | Denied(reason)`；`invoke_verified_once(frozen, fresh_permit, deadline) -> NotSent | MayHaveActed`。正确的 scope 来自服务端已绑定目标，而不是任意 pid/title。线程锚的来源及覆盖代际必须可说明；没有真实绑定时明确返回 unverified，不从“唯一窗口”伪造。探针与写接口从类型/入口隔开。用实际平台 API 做只读观察、固定大小 MTA worker 的过期保护，杜绝超时排队项迟发；用户请求/测试不能开启 production profile。
- [ ] 交付可运行且**无 Invoke** 的本地命令：`cargo test --target x86_64-pc-windows-msvc --test codex_stop239_windows_probe -- --ignored --nocapture`；探针完整采样只输出脱敏事实。G-live-read 优先；无 Windows 机器时跑可注入后端+Windows GNU 编译检查，标记探针“已编译，未在 Windows 运行”。若目前没有足够证据实现真实可写绑定，实机交接明确缺哪一个见证，不以伪造 profile 演示。
- [ ] 验证：`cargo test --features hook-listener,codex-ordinary-native --lib -- stop239`；`cargo check --target x86_64-pc-windows-gnu --all-targets --features marker-helper,codex-ordinary-native`。验收：两同名会话或换窗不会误停；不支持的 build 有原因，未验证不放行。
- [ ] 提交并独立审查控件绑定/安全边界、线程解绑、真正系统调用前的准入点及调用超时是否会晚发；主复验后进入 T3。

### T3　两通道共用持久单次账本和正式 reader 证明（W1、W2、W4、W5）

**改动范围：** `database/{schema,migration}.rs`、`database/dao/codex_windows_stop_attempt.rs`（新增）、`services/codex_control/queue.rs` 的窄访问/通用 resume 拒绝、`remote/codex_native_queue_reader/{protocol,reader_client,reader_host}.rs` 及 `remote/codex_native_queue_identity/bound.rs`。严格按 spec §5.1 的一张加法表；本任务产可独立审核的 DB/reader 能力，暂不启用新生产 POST。

- [ ] RED（迁移与 durable claim）：旧 schema fixture 人工 pause + interrupt_pending + 原生账本在升级前后语义不变；新表列/主键/CHECK/唯一性、二次 migrate 幂等；假同名表/破损 JSON/旧 reader fail closed。并发两 device、两 route、两个 token 竞争同 (stable hostId, threadId, turnId)；同一 host 重启/换 PID、HWND/route 不换持久键。已提交/accepted/uncertain/resumed 再 claim 0 次；开启两事务撞 pause/claim，写失败两表零半成品。不同线程分离。普通 resume 不得碰 windows_stop_review。
- [ ] GREEN：begin_windows_stop_attempt（冻结 route、原 proof 与专属 hold 同事务）、read_pending_attempt（独立于最早 pause）、update_attempt_if_revision、release_known_not_sent（仅真零写/无迟发）、resume_verified_attempt（精确 token+revision+terminal+dispatch_done CAS，保留 resumed 墓碑）；必用既有 queue gate/DeviceStore 与锁序，不持事务等原生 I/O。无 schema 资格不能写新通道。若 interrupt_pending 只清理名单遗漏/自动清理广义条件破坏本 hold，应补针对这些调用者之入口测试，不能改变原有其他 reason。
- [ ] RED（reader proof）：在临时合成正式 A scope 中放两轮/旧 aborted/错 scope/错文件身份/prefix 改写/尾行未完整/同回合新 pending/自然完成。未给 turn_id 的 AbortedMarker+BusyResult Idle 不证明中断；模拟 reader op/id/schema 失配、预算已耗尽，类型回 unknown。旧正式历史消息和 queue 读取契约保持回归。
- [ ] GREEN：按 spec §5.3 增加仅只读的 ReadStopProofA 请求/响应 DTO 与固定 3500ms 上限（取剩余预算更小），前置 anchor 与追加核对，核验完整 bound scope、原水位及精确 target/pending。支持的格式给明确事实，不支持的 schema/记录不猜测。一条正式的自然终态只产 OtherTerminal，不产 Interrupted。
- [ ] 验证：`cargo test --features hook-listener,codex-ordinary-native --lib -- stop239`；运行实际新 reader/迁移/复合键/旧队列测试，记录命令与数量；Windows GNU 两组合 check。验收：同轮跨 IPC/UIA 唯一尝试权、数据不丢失、原水位不重置、旧客户端不误清专属 hold。
- [ ] 提交并独立审查 schema 冲突/升级、事务崩溃边界、证据字段是否真来自源；主复验后进入 T4。

### T4　写入口、跨通道终态和专属恢复的端点闭环（W1–W5）

**改动范围：** `remote/{codex_stop_escape,codex_ipc,ordinary_dev_native_send,api,server}.rs`、T3 store 调用；共用 `POST /codex/turn/interrupt` 与新增 `POST /codex/stop-attempt/{reconcile,resume}`（都挂现有 authenticated gated nest，校 expectedHostId/session/turn/attemptId/revision，拒绝未知字段）。

- [ ] RED：真实临时 SQLite + 模拟 IPC/UIA+正式 reader + authenticated HTTP handler。验收 IPC→timeout→下一请求换 UIA，UIA→unknown→下一请求 IPC，换设备/进程重启同目标均为总计 1 次实际写，已拒绝但不能证明零写也不放第二次。错票/旧手机/确认后换 route/预算归零/原票过期与占位竞态均零；同时请求他线程不受影响。查其它 interrupt 入口（prioritize/cancel 等），ordinary 分支不能绕过。持久账本/hold 事务失败 0 次；启动时 claimed/worker 未结束只能核对。真实 GET 路由、后台重复 GET、settle/worker 零新增写/释放。
- [x] GREEN：Windows ordinary 的两条 route 都从 begin_windows_stop_attempt 获得唯一尝试；IPC 用现有 interrupt_turn_bounded（原非 ordinary handler 不变），UIA 用 T2 provider；两条均持久保留专属暂停，IPC Accepted 仅受理。统一 30s deadline 与 7s 证据核验窗，发布 stopEscape.target、stopAttempt；新的写路径始终核对 auth/route/target/claim；任何错误不按 503 自动回退。工人在真实写前再次检查过期/撤销；超时后可能晚动作的旧 worker 不能标 dispatch_done。
- [ ] RED→GREEN 第二组产品链：预放 A/B、本地人工暂停及无关未知屏障，在曾最早 pause 为人工时仍能独立读专属 attempt；自然结束只标 terminal_verified，7s 超时留 unknown；后续显式 reconcile（同原 proof）可核对，但 GET/自动刷新不写；手动恢复只有正确 host/session/turn/attemptId/revision+新正式 Idle/pending Clear+dispatch_done 成功；错/缺 identity、原轮换档/新轮、普通 resume、重复旧请求、并发确认与恢复、晚回执不能清错/清未知。仅删专属 token、不动 linked priority/兼容屏障；无其他阻塞的正例恢复后 FIFO A/B 各一次。人工在电脑停好后允许“终态已证而中断未证”路径，不能一键强清 unknown。
- [ ] 验证：`cargo test --features hook-listener,codex-ordinary-native --lib -- stop239`、`cargo test --test codex_ipc_remote -- --test-threads=1`；真实 reader/队列/原 IPC+Mac 非回归。虚拟时钟覆盖 30s/7s/250ms，零固定长 sleep；验证各 reader 取剩余预算，不叠加窗口。审查 queuePaused 真实全部行，审计短代码/attempt_id，确认前后都不自动偷发。
- [ ] 提交、独立审查跨通道零重投、POST issuer 及原始 proof 重启续核对、持久未知的恢复闭环；主负责人验收后进入 T5。

实现交接：见 [T4 端点、矩阵与未验证项](../evidence/2026-12-31-windows-stop-http.md)。勾选仅指编排已接通；模拟与本机结果、未跑的整库测试、独立评审、手机/原机产品验收不得互相代替。

### T5　手机同一按钮、可读原因、可区分的回执（W1–W5）

**改动范围：** `src/mobile/{SessionDetail.tsx,useCodexTurnControl.ts,codexIpcApi.ts,MessageComposer.tsx,CodexQueuePanel.tsx}`、相应类型及 `src/i18n/locales/{zh,en}.json`；不用单独的 Windows 工具栏。

- [ ] RED：Vitest 从 ordinary 页面的实际 render/confirm 开始，覆盖 verified IPC + 普通发送、candidate Windows Stop、未验证/不明目标/拒绝等原因、授权票/turn 在打开确认至点击期间变旧、客户端 30s 超时+迟到回执、切会话、连点两次；composer/pending card/队列若可停均先 open（零请求）、cancel 零请求、confirm 在当前 route/host/session/turn/代际相同后才消费冻结票据一次。测试未确认直按、两个入口同帧打开、旧 GET 晚于新不可用、旧票晚 HTTP claim、切会话、旧设备、超时/网络断开与 GET 暂无记录，不得诱发新请求。已有专属尝试独立于最早人工 pause，unknown 无恢复、verified 可精确定向恢复；后者调用新窄 resume，不走普通按钮。原本暂停/修改/撤回可用，native 行不新增插队；Mac Continue 及非 Codex 会话不受影响。
- [ ] GREEN：让既有 controller 同时消费 ordinary 的有效 IPC 与窄能力，未合格时说明原因与去桌面操作的下一步，新增共享 openStopConfirmation/confirmStop/cancelStopConfirmation，所有 ordinary Windows Stop 消费同一 controller；其余 legacy 交互不改。各状态生产者共享 view epoch 与请求序号；过期票/route 变化关确认、未知锁不能因一次空旧 GET 解锁；卡住时手动刷新只读。回显「已发停止请求」「已核实中断」「可能已发、请核对」与真正队列暂停状态，专属 QueuePanel 卡片提供窄 reconcile 与 resume 两个明确操作（见 spec §5.4），保留旧人工恢复逻辑，不替用户自动恢复。
- [ ] 验证：`pnpm exec vitest run tests/mobile/useCodexTurnControl.test.tsx tests/mobile/SessionDetailCodex.test.tsx tests/mobile/CodexQueuePanel.test.tsx` + 新增入口测试；`pnpm exec tsc --noEmit`、`pnpm check:i18n`。审阅人按 W1–W5 点击夹具、查 HTTP 次数、检查小屏布局及双语 copy；不把 jsdom 当 Windows 设备。
- [ ] 提交并独立审查前后端是否共用同一事实，尤其预检过期/切页/旧客户端；主负责人验收后进入 T6。

### T6　整体验收、真机关口、单 PR 交付

- [ ] 在独立临时目录、合成账号/数据中运行端到端入口：能 IPC 则用 IPC 一次且 UIA 0；UIA 能力注入正例且 IPC 0；默认未验证生产 profile 零 UIA 写；断网/COM 卡死、两路互换与多设备永不追加写、拒绝、重启原水位核对、队列 A/B、无关屏障、切目标/旧票反例；对照 W1–W5 逐项记下前后可见状态及计数。不要触碰真实队列/消息。
- [ ] 精确候选 SHA：`git diff --check <base>...HEAD`、`pnpm check`、移动端覆盖、`cargo fmt --all -- --check`、相关 Rust 回归、原 Windows Clippy 两组合（`--all-targets --features marker-helper`、`--all-targets --features marker-helper,codex-ordinary-native`，均 `--target x86_64-pc-windows-gnu -- -D warnings`）。记录实际结果/CI run/环境及阻塞。#240 的 13 个公共 lint 只与同基线输出比较；可独立临时树叠加验证但不得混进本 PR，更不能签成候选 CI 绿。
- [ ] **Windows 11 原生验收卡**（每行记录 commit/宿主包与语言/输入/观察/计数/通过或受限；仅自建无害试验会话）。① 仅运行 T2 的只读探针：在 A 运行、B 同名、A→B、A/T1→A/T2、锁屏/退出/重开时分别采样，核对 thread/turn 与目标绑定；② 独立审查样本，缺任何证据即停在只读；③ 仅对通过身份审查的隔离候选，手机按一次，桌面可视 A 到底是否真的停、只计 1 次，B 无变化；重连不保证可中断，卡在 COM 必须退 uncertain；④ 两条 FIFO + 明确恢复、重复确认与旧票不影响新轮、手工暂停仍有效；⑤ 健康 IPC 对照、macOS 原 Stop/Continue 非回归。没有交互式原机/可复现版本，逐条记“未测”，不捏造 pass。必要时审查纳入新 profile 后在**同一 PR**重跑原生正反例；不可直接通过运行时开关启用。
- [ ] 收官：独立全量审查随后根负责人统一审 diff、重跑关键产品用例；作一张「能用 / 有实现但缺实机证据 / 不在本次范围」三列清单。提交 **1** 个 PR，关联 #239：

  - 写清 exact SHA、测试命令和实际计数、CI 独立状态、Windows 样本/缺口和可复制的真机操作。
  - 无 G-live-write 则候选未验收、不自动关闭 #239、不合并/发布。不让“交叉编译成功”“Mac 可按”替 Windows 设备签字。
