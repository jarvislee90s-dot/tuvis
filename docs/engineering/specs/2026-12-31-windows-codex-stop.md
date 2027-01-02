# #239：Windows Codex 原线程的定向停止

目标：用户在手机看着原线程重连、旧消息还在本地排队时，能知道「能不能停、会停哪一轮、旧消息将怎样处理」。能证明目标才给可用按钮；不能证明时给可操作的说明，而不是让用户从版本号或“状态待核对”猜原因。

依据：[Issue #239](https://github.com/jarvislee90s-dot/tuvis/issues/239)、[现有 Mac 设计 §5](../plans/2026-12-19-codex-desktop-task9-10-11-plan.md)、[总纲](../../MASTER-PLAN.md)。基线 `8fe0650607373554583257efe9c1665e4332fcc8`。这是 **Stop 单操作**的候选设计，不是 Windows 已验证支持声明。

## 1. 为什么不是直接模拟 Mac 按键

- 现代码并非只缺一个按钮。ordinary/NQ 视图不挂全部 IPC 操作；状态接口按“实现过+有证据”判断 IPC，而写端还需要当前授权与目标。Windows Stop adapter 是空实现，interrupt handler 另有两处 macOS 限定。反过来，显示的版本为 `—` 仅说明没有取得唯一版本，不是 Named Pipe 断连证据。
- 正式回合一直 Busy 或存在在途原生动作，本地 FIFO 不派发是保护。监控时间超过 300 秒变 Idle 只影响显示；**不因超时解除屏障**。
- `74c410c8` 删除了未经 Windows 实机验证的 UIA Stop。方向可借鉴，不能直接恢复：UIA 的 `Invoke` 作用于控件而非带 expectedTurnId 的 API，窗口还在不等于原会话还在，按钮消失也不等于回合中止。选 **已证 IPC 优先、候选语义 Stop 次之**。不用坐标、截图、键盘、剪贴板、提权、窗口激活、切换前台线程或任意 UI 自动化；不做 Windows Continue、审批、答题、优先投递、强清屏障或发送通道切换。
- Mac 的 AX / Continue、原有三态显示和队列策略不因 Windows 产品缺口变更。Windows **不复用** Mac 的 `probe != Ready`、monitor/mtime 判停及成功后自动解暂停；旧 Mac 风险单列，不借这次改动宣称已验证或改变。新 Windows ordinary IPC 的“已受理”不冒称正式中断；为使两条 Stop 通道具有一致的队列安全边界，**Windows ordinary 的两条路径**均采用本次专属暂存保护，显式恢复后才派发。旧非 ordinary IPC、Mac IPC/AX/Continue 及其原有自动 settle 语义均不变。

## 2. 手机上的承诺（也是验收条件）

| 用户遇到的情况 | 应看到 / 能做什么 | 不得发生 |
| --- | --- | --- |
| W1：正在运行、同线程同回合的 IPC interrupt 实际可用，且写前正式 scope/watermark 可核实 | 普通原生发送视图也看得到「停止当前回合」；沿共用二步确认流，确认一次只发一笔 IPC | 不探测/点击 UIA，不启用同工具栏其余操作 |
| W2：断链但已验证的 Windows 原窗口能对位、有唯一 Stop | 可在手机确认一次，只尝试停止所见的那一轮；等待核实不重复发 | 不生成新会话、不换发送线路、不插队 |
| W3：不支持的桌面版本、锁屏、窗口或回合不明、权限不够 | 就近显示原因及下一步，如「无法确认当前桌面窗口，请在电脑核对该会话或手动停止」；本地队列仍可查看、编辑、撤回 | 不可点的 Stop 不伪装成可用；不要求开启不相关的文本兼容开关 |
| W4：有可核实的正式中断记录 | 区分「本轮已中断」与「停止请求已发，尚未确认」；Windows ordinary 的 IPC/UIA 两者都保留本地队列，只有核实后用户明确“恢复本地派发”才让既有调度器评估 FIFO | 零自动派发，零重发、零跨会话弹错；不能把对端已受理也说成本地已暂停 |
| W5：窗口切换、按错会话、设备撤销、回执迟到、重复点/两台手机同时点或原生界面不响应 | 明确未发/结果未确认/到电脑核对；可刷新读状态，不再按第二次；原有暂停、队列项、无关屏障原样保留；更换手机/通道/票据也不能再写一次 | 不影响另一线程、新一轮或别人的暂停；未确认不显示“安全恢复” |

## 3. 一条 Stop 决策链，不把通道选择交给前端

`resolve_stop_route(scope, facts) -> Ipc(frozen_target) | WindowsNarrow(frozen_target) | Unavailable(reason)`。输入是宿主已解析的 device 授权、本地 host/login、App/ordinary/NQ 装配状态、宿主写门和当前证据；不接受客户端自报的 pid、HWND、任意 selector。只读状态、ordinary send-info、轮询与 POST 共用判定契约；GET 至多做限时、限并发只读探测，可以短缓存；缓存、上次按对、跨会话迟到响应不能作为写权。优先顺序：

1. 撤销、停机、禁写、目标/代际变化一律拒绝。IPC 当前写许可 + fresh non-stale mirror + owner epoch + activeTurnId 精确一致优先走 IPC；正式 target/写前 reader 证据也必须可得。健康 IPC 无须 UIA/window/profile 验证，若读不到正式基线则说明“无法安全核对回合”，而非降级。不要从“接口实现/曾取证”“有版本号/没版本号”反推结果。
2. 只有 **提交前**确定没有可用 IPC 中断通道，才评估独立授权的 Windows 窄通道。不是绕开 IPC 的权限拒绝、target mismatch 或显式 Desktop 拒绝。每个 POST 选一次；必须在任一路的写边界之前，以 §5 的稳定键原子占位并冻结 route。不仅同一 HTTP 内禁止回退：同一宿主/线程/回合的 IPC 已提交或未知后，后续 UIA、另一设备、重启后的新票据均零新写，反向亦然。IPC 拒绝、错误和超时不按 HTTP 状态推断零写；仅 writer/provider **能证明未开始任何写**才能释放本次占位。
3. 沿用 `stopEscape`，加一个可选的 Windows ordinary 专属对象；GET /session-send-info、GET /codex/state（实际调用者的 projection）和 GET /codex/stop-escape 一致采用同一解析器，不用 GET 作派发、暂停或恢复。票据是服务端生成的有界、短效、绑定已认证设备+稳定宿主+session/thread/turn+route+相关代际的 opaque nonce（不作权限凭据，内存签发允许，零 DB/原生写；进程重启失效）。最长 15 秒；每次 POST 重新取得当前权限和精确目标。Windows ordinary 的 IPC **也要求票据**，旧手机缺票拒绝；旧非 ordinary IPC/Mac 接口不变。
4. Windows ordinary 唯一写入口仍为 POST /codex/turn/interrupt；增加可选字段 `expectedHostId` 与 `stopTargetToken`（Windows ordinary 下必填），`turnId` 此时也必填。响应的 `stopEscape.target?: { hostId, sessionId, turnId, channel, generationDigest, token, expiresAtMs }` 是只读展示/发起用户确认依据，`generationDigest` 含 route 相关进程/连接/窗口代际但不是持久键；手机不得编辑或替换这些字段。GET 返回 `stopAttempt`（§5）即已有专属 hold 时，available=false + `stop_attempt_exists`，优先引导核对，不发新票。POST 的实际选择必须与票中 route 一致；变化返回 409，零写，不静默改通道。所有旧调用方如 queue/prioritize、cancel-and-send 保持 ordinary 拒绝；全仓查验没有别的打断入口绕过 claim。
5. 前端共享确认控制器（SessionDetail 下唯一实例）必须真正执行两步：composer 主按钮、pending card、队列中的任何允许停止入口统一 `openStopConfirmation()`，冻结上述完整 target + 当前 view/设备代际，展示中断未完成工作及队列暂保留风险；`confirmStop()` 对比最新同宿主/session/turn/route/generation、票还有效且可用，再提交**冻结票据**；`cancelStopConfirmation()` 零请求。刷新仅签发新 token、其他身份不变时也不得偷换确认时票；原票过期重新打开确认。切 host/session、旧 view、路由变化关闭确认；GET 各生产者并发时按 view epoch 与请求序号丢弃迟到旧结果，不让 stale override 覆盖新明确不可用/已有尝试。POST 网络断开、5xx 不明、前台 30s 超时均不是未发证明，锁同目标停止入口，直到重新读取服务端确定的状态；失信令重载也须从持久尝试恢复。不得基于单个 GET 暂时没有记录就解除刚发出请求的未知闸（可能尚在网络/主机队列），在原票有效期内且未见收据时不得重开确认；票已在主机端过期且服务端事务后确认未占位（同宿主、原 target）才可认定旧请求不会晚准入，重新人工确认。过期检查和 claim 线性化，过期 HTTP 绝不能在迟到的异步路径建档。非 ordinary 原有非 Stop 操作不改。

## 4. Windows 写门与只读取证

- 不新增通用依赖/远端设置。沿用 `windows` crate、已有 verified package/process 链、MTA 与有界遍历模式；不共享“跳过问题”或提问/审批动作，不复用其历史包号替 Stop 背书。用相同 observer 支持**隔离 Windows 本地只读探针**，它没有 Invoke 入口。输出仅为构建、证据种类、截断匹配数、控件 role/经允许的语义名、脱敏身份等值关系、时序与原因；不收正文、草稿、截图、窗口原始标题、凭据或用户目录。
- 必须证实已配对授权的官方包身份、进程 PID + 创建代际、登录/交互桌面未锁、唯一 HWND + 宿主关系、窗口**实际加载**的原 thread 和该活动 turn；不可用窗口标题、会话名、唯一 Codex 进程、“设备只开了一个窗口”顶替 thread 见证。按已评审的原生标识/窗口锚点及正式回合同步信息绑定；拿不到即 `target_unverified`。同窗口 A → B、同线程 T → T′ 必须能使旧票据/旧控件失效。通用可以跨回合复用的 Stop 节点不是代际证明；若无法证明其不可跨目标重定向，即使有位于同 HWND 的 Stop 也不开写。
- 控件定位仅限已证作用域，Button + enabled + 可见 + 支持 Invoke，精确匹配**本版本/语言只读实机见证**的 Stop 名/ID；完整无歧义遍历成功且匹配数恰 1。深度上限 48、节点上限 12000；预算耗尽、provider 异常不等于“0 个/不存在”。在同 MTA worker 最后用同一元素完整标识与父链复核，绑定仍有效才调用一次。锁屏/换代/撤销/截止先发生则零写；Invoke 已经开始则只读核对。
- 采用隔离且限并发的 COM worker，不能在异步线程上无界等待。请求过期的排队工作不得晚起后 Invoke；若 COM 内已进入不可撤回的 Invoke，超时返回“不确定”并保留本目标未决账，不可假装取消、重试或重建无限 worker。实现须说明真正的系统调用边界与 Windows 无法提供跨进程原子 CAS 的残余限制；实机无法验证控件在切换后不会指向新目标时，生产不放行。
- **两道证据门**：G-live-read 按构建/语言、官方 App、原线程运行与切换采样，独立审查后才可在隔离测试构建对自建无害任务做一次有意 Stop；G-live-write 在正例及隔离反例通过后方可评审生产 profile。交付时没有 Windows 实机证据，默认 profile **空**，发布构建不可远程开启；不把测试 fixture、环境变量或手机参数做成放行后门。候选即使未激活也须交付 W1/W3 及可实际运行的只读采样命令，不因缺设备停写其余代码。若读不到可靠 thread/turn 标识，报告具体缺证、保持禁用，回到桌面手动 Stop 而非弱化认证。

## 5. 持久单次尝试、真实核对与队列恢复

### 5.1 最小所需数据与迁移

`codex_queue_pause` 只存 thread/token/turn/原因，不能证实跨进程同一目标，也不能保留原读水位及写状态。因此增加 **一张窄域表** `codex_windows_stop_attempt`（不是通用 UI 操作表；已有暂停表不改结构，历史行不改语义）。在现行 `database/schema.rs` + `migration.rs` 路径幂等追加、建表及形状验证失败只禁本次 Windows ordinary Stop（不可降级写）；不 drop/rename/重写用户表。最小逻辑形状：

| 列 | 约束/意义 |
|---|---|
| host_id, thread_id, turn_id | TEXT NOT NULL；三列联合主键。host_id = 服务端已验证的**持久宿主 identity**（复用 `confirmed_host_guard` 的真实值，不用 IPC 固定字符串 local、进程启动 UUID、设备 ID、窗口 ID 或票据）；session 必须与 thread 精确绑定。 |
| attempt_id, pause_token | TEXT NOT NULL UNIQUE；服务端随机生成，独立尝试身份与专属暂停令牌。 |
| route, phase, revision | route ∈ ipc/narrow_ui_stop；phase ∈ claimed/accepted/uncertain/interrupted/terminal_verified/resumed；revision INTEGER NOT NULL ≥1，条件更新加一。 |
| scope_json | NOT NULL，严格版本化 DTO：本地 session/thread 宿主及 route 对应写前代际（IPC 的 owner/connection；UIA 的官方进程、登录、窗口/元素；各自必填，不要求 IPC 通过 UIA），reader 完整 `Expected`（本地获准根、state/history/rollout FileId/路径、session_meta）；只存在本机私有 DB，不对手机/日志公开路径。 |
| pre_watermark_json | NOT NULL，原 `Watermark`（创建/文件身份、长度/完整边界、prefix digest），预核实的 turn 标识/开始序号/字节边界与实际 pending 分类；严格版本化、失败不降级。 |
| dispatcher_json, dispatch_done | NOT NULL，Tuvis 实际工作进程身份+启动代际、冻结写许可代际；dispatch_done INTEGER CHECK IN(0,1)，真值仅表示写调用不会再迟发，不表示动作成功。 |
| terminal_json | 可空；经核对的同一 target、边界、正式终态、无未配对 pending、proof kind，精确失败原因另以短 reason_code 表示。 |
| created_at, updated_at, reason_code | INTEGER 毫秒/短代码，审计与原因；无正文、凭据。 |

新增表应有清楚的状态枚举 CHECK 和唯一性检查，历史已恢复行保留为同目标禁止再次写的墓碑；不按 TTL 清掉不确定/墓碑。若将来需归档，另审不在此 PR。启动 schema 验证：不认得字段、旧 reader 协议/损坏证据不读成成功，保留 hold。旧客户端缺身份字段只可读旧投影，不可 Stop 或解除此域专属行；桌面版本回退不作为受支持的恢复手段。升级测试用旧真实 schema fixture+混合人工暂停及原生账本，证明无数据损失。

### 5.2 两条路径同一持久 claim，执行与重启

1. 冻结 target + 写前 scope/水位/回合/授权。对 Windows ordinary IPC **与** UIA 使用同一新窄编排 `begin_windows_stop_attempt(scope, route, original_proof) -> Claimed | Existing | Refused`；进入 writer/worker 前在既有 queue gate/DeviceStore 的事务中以稳定键原子插入 attempt（phase=claimed, dispatch_done=false）和 `codex_queue_pause` 专属行（pause_reason=`windows_stop_review`，自己的 token/原 turn），任一失败全部回滚零写。若同线程尚有专属 hold（即便是前一轮），新 Stop 暂不开放，明确引导核对；其他线程不受影响。已有同回合记录（包括 resumed 墓碑）零写查询。不得先走 legacy `stop_current_turn` 再补账：新 ordinary IPC 从 claim 后调用现有有界 `adapter.interrupt_turn_bounded(expectedTurnId)`，不再另建会被自动清除的 interrupt_pending；旧关联路径仍使用旧函数。
2. 一个 claim 只授予一次派发，实际写前以原目标、票据、权限、deadline 再核验；不持 DB 锁等待 COM/IPC。现有 writer 首次写出边界、UIA worker 进入 Invoke 边界均需遵循 claim 所有权并发控制。过期/撤销在真正开始前发生 → 零写；只有明确零写且 worker 已不可能晚发，才能 CAS 删除自己的 claim 和 hold、允许未来一次新确认。拒绝/丢回执/未知或受理均留账，不靠 HTTP 结果码解锁。两设备同时 claim、重启换进程/票、IPC→UIA 及反向均不能绕过去。重启时 claimed 与未完成写一概解释为“可能已提交”；只可核对原记录，不重启恢复派发且不重新 capture baseline。仅确认原 Tuvis 工作进程已退出（进程创建代际防复用），或该次工作线程已结束，且无可以晚起的 Invoke 后，才将 dispatch_done=true；COM 仍阻塞不可因 HTTP deadline 结束而置 true。IPC writer 已出队/入管道后的不明状态保留 uncertain，不能重复写。
3. `accepted` 仅 IPC 或 Invoke 已受理证据，不是中断。回执 `uncertain`=可能已写、未见正式终态；`not_sent`=已核实从未开始且不可能迟发；`interrupted`=相同 frozen target 已核实中断（不声称因果）。转移用 `WHERE attempt_id=? AND revision=? AND phase IN (...)`，写前/写后并发变化不覆盖。POST 本身可在 7s 内使用下文同一核对函数完成状态转换；GET/自动轮询**只读 DB/可用性**，不把读到的事实写入、不调用 Stop、resume、notify。实际 queuePaused 始终读取全部 pause 行，失败保守 true。
4. 专属 `windows_stop_review` 不进入 STOP_PAUSE_REASONS、interrupt_pending 清除、普通 settle/worker 或旧 priority 中的任何自动清除/恢复。普通 `queue/resume` 与 `clear_queue_pause` **明确拒绝该原因/相关 token**，不删除该行、关联优先保护或旧结果/屏障。仅 §5.4 的专属 CAS 恢复可以清本次 token。发布本线程 projection 可分离，但 claim/未决和核对成功本身不能触发接力；正式原生对账仍按现有身份/终态门做其自身动作，不在 Stop 内调用 `release_aborted_nq_barriers_conn` 批量清屏障。其他暂停（包括最早的一行）原样保留。

### 5.3 正式终态证据：不用“界面没按钮了”

调 `CaptureWatermarkA / ReadAppendEvidenceA / ReadBusyA`（隔离 reader、同 scope/Expected）；现 `AbortedMarker` **只有 record_end**，`BusyResult` **没有 turn_id**。增加最小只读目的型 `ReadStopProofA { expected, watermark, target_turn_id, pre_turn_anchor }`（协议严格校验，所有读接既有 reader 子进程监督/预算，不另建进程管理器）。前置 anchor 从同一正式源取得，含 turn_id、turn start ordinal/完整记录末位置、当前状态/pending。读者可在有实际 schema/事件证据时返回 `{ same_scope, prefix_verified, target_turn_id, terminal: Interrupted | OtherTerminal | None, terminal_end, current_turn_id, busy_state, pending: Clear | Present | Unknown, complete }`；字段不明、文件轮换等不能以默认值补齐。要用测试证明 turn_id 与 terminal 的归属（不是 UI 推断）。如现 reader 契约无法产某事实，返回 typed unknown，绝不签 confirmed。修改 strict 协议时父子端一起改、补长度/错误 op/id/旧 reader 拒绝测试；保留已有操作预算不放宽。

`interrupted` 必须在原水位之后取得能归属原 turn 的完整显式中断终态、同 scope 正式 Busy=Idle、无新轮、pending 明确 Clear。若原轮正式 completed/failed 或其他明确终态，且目标仍属原 scope、最新 formal Idle、无未配对 pending/新轮，最多标记 `terminal_verified`，显示“本轮已结束，停止是否生效未证实”，**不得冒称已中断**。后者支持用户到原电脑处理后的安全恢复。无法可靠归属、已换档/截断、前缀改写、旧 abort、部分尾行、monitor/mtime Idle、UIA 不可用或按钮消失、schema 读失败、未配对问题均保持原 phase/原因，不以桌面人工口头确认替代正式 Idle。旧轮终态但仍有新轮也不是立即可恢复。

### 5.4 手机可独立核对专属暂停，不受“最早暂停”遮蔽

既有 GET /codex/stop-escape、send-info 状态追加可选 `stopAttempt: { hostId, sessionId, turnId, attemptId, revision, channel, phase, dispatchDone, reasonCode, canReconcile, canResume }`，依据已认证的同宿主/会话，返回尚未恢复的专属尝试（每线程至多 1 条 active hold）；它独立于 queue_pause_view 最早行。成功派发响应也含该 DTO；重复请求返回同 attempt，不触发写。专属消息同时可见其他人工暂停、在途等阻塞。不要暴露 scope_json/路径/水位/其他设备个人信息。

- 新窄 POST `/codex/stop-attempt/reconcile`，请求 `{ expectedHostId, sessionId, turnId, attemptId, revision }`，同原授权/会话/真实宿主 guard + deny_unknown_fields。只核对记录持有的**原** proof（绝不新的水位），唯一副作用是本尝试有证据的 CAS 状态转换；不派发、清暂停、notify；读不到保留未决及原因。用户点击“核对停止结果”，可确认中断/自然终态/仍未知。
- 新窄 POST `/codex/stop-attempt/resume` 同 body、用户看到 `interrupted` 或 `terminal_verified` 的确切回合/证明后明确“恢复本地派发”，且 dispatch_done=true；服务端重新校原 scope 最新正式 Idle、Clear、无新轮，期望 revision 必须一致。起始条件异常/未知、worker 尚可能晚发、旧客户端/错票/ID/代际 → 409 零写。正式证明先在锁外取、提交门内检查同一证据/代际和原 token+revision；无法确认待判时期的变化则拒绝。事务只删自己的 `windows_stop_review` token，转 resumed 墓碑，其他人工 pause、priority、屏障、动作原封不动；commit 后才通知现有 FIFO 调度器重新评估，不直接派发。重复同 revision 的已提交响应可读回结果，不能删除后建行。
- `CodexQueuePanel.tsx` 专属卡片不依赖“最早暂停”字段，显式展示「等待核对」「已核实中断」/「本轮已结束，停止结果仍未证」和上述两个入口。已有人工暂停可单独恢复，未决专属 hold 会继续阻住；专属恢复后人工暂停仍可见。不能通过旧“继续发送”按钮清掉专属保护。仍未知时只给“到电脑核对/手动停止后再点核对”，没有“我看过了直接放行”。此路径不是远程强解锁，也不保证每个可能损坏的正式记录都能自动恢复。

### 5.5 预算与核对限制

后端共享一个请求截止（前台上限 30s，自动核验最多 7s 且不超剩余，已有 250ms 轮询间隔），reader 每次调用上限取现有单操作预算与剩余的较小值（需要明确实现剩余预算传递，不给每层 30s）；显式 reconcile 按同有界预算。追加 proof 的单次上限不超过既有 append 3500ms，不改原有 reader/CI/IPC 预算。只读采样/POST 错误不追随其他写路径。审计结构化状态与 attempt_id，不存正文。

## 6. 发布边界

云端模拟验证产品流程但不证明 Windows UIA 实际可达。原生验收、CI、合并、发布分别记录；本次只提交一个 PR，不自动关闭问题或合并发布。真实重连复现/真机未完成时不得宣称“已解决该用户机器上的卡死”。[#240](https://github.com/jarvislee90s-dot/tuvis/pull/240) 是公共 lint 修复，不能塞进本 PR。[实现任务和验收矩阵](../plans/2026-12-31-windows-codex-stop.md)。
