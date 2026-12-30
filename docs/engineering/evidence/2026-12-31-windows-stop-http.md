# #239 T4：同一个回合只停止一次

本文是 T5 手机端的接线说明。适用于 Windows 普通 Codex Desktop 原生队列实例；不改变手机给原会话发送文字的渠道。Mac 的专属 Stop/Continue 不是本协议。

## 手机能做什么

| 用户操作 | 请求与响应 |
| --- | --- |
| 打开原线程/刷新状态 | 读 `GET /m/api/v1/codex/stop-escape?sessionId=…`；thread、session-send-info 的调用方投影同口径。若当前有可证明的目标，`stopEscape.target` 含 `hostId/sessionId/turnId/channel/generationDigest/token/expiresAtMs`。最长 15 秒，仅供本设备在同一目标/同一通道确认。目标票不能从共享 SSE 取。 |
| 已确认后停止 | `POST /m/api/v1/codex/turn/interrupt`，JSON 为 `{sessionId,turnId,expectedHostId,stopTargetToken,frontBudgetMs?}`。四个身份/确认字段在 Windows ordinary 下必填，`frontBudgetMs` 可缩短，不能延长 30 秒限制。打开确认时冻结目标，不能用点击时的新票自动替换。 |
| 已有停止尝试 | 读端返回与 `stopEscape` 同层的 `stopAttempt`；专属暂停即使不是最早的暂停也能看见。这个尝试不是新的可按目标。不要再次提交中断。 |
| 核对结果 | `POST /m/api/v1/codex/stop-attempt/reconcile`，JSON：`{expectedHostId,sessionId,turnId,attemptId,revision}`。只按原正式数据水位核对，不能自动解暂停。 |
| 明确恢复本地派发 | `POST /m/api/v1/codex/stop-attempt/resume`，同上五个精确字段。需要已证终态、实际工人已结束，以及这次新的正式 Idle/Clear 证明和当前门内复核。不再有连续可证的实时目标时拒绝；不得提示用户强清。成功只清本次专属暂停，通知原调度器重评 FIFO，人工暂停/其他屏障仍有效。 |

`stopAttempt` 对手机只含 `hostId,sessionId,turnId,attemptId,revision,channel,phase,dispatchDone,reasonCode,canReconcile,canResume`。有该记录的成功操作也返回 `queuePaused`；它是当前线程所有暂停原因的合并状态，**不是**可自动重发或自动接力的开关。外部客户端不得承载 reader 路径、进程/控件选择器、私有水位或暂停令牌。

- `claimed` 或 `uncertain`：未核实，可能已经发送。查原目标，不走备选通道、不另起一轮。
- `accepted`：桌面 IPC 受理过一笔请求，**不等于**已经中断，也不自动放行队列。
- `interrupted`：相同原回合在正式记录里已中断；不推断是手机指令导致。
- `terminal_verified`：相同原回合已经结束，没有证据说是被 Stop 中断。
- `resumed`：只恢复了本次专属保护，同一目标保留禁止重发的记录。`not_sent` 只在首次写竞争被不可逆地取消、确认不会迟发时返回。HTTP 失败、断网、超时都不能推断“可以再点一次”。
- `canResume` 是记录是否有资格进行一次明确的恢复请求。若设备已撤销、当前连接/镜像/正式证据不再可核实，恢复仍会零写拒绝。设备间不共享票据，但同一宿主/线程/回合共用一条尝试记录。

## 边界与复验

1. 首次确认被接受后的 claim+专属 pause 同一事务提交；原 FIFO 的线程锁、历史 write claim、设备与宿主事实都参与检查。IPC、UIA、设备、新票及启动代际不能改变稳定键。实际第一帧/Invoke 前再查原 reader 水位、同轮仍 Busy、当前权限/期限及冻结的 route 身份。正式输出增加不是换回合，不能因此另建 baseline。
2. COM worker 不持数据库锁等 Windows 返回。只有同一 MTA 中完成了最终原件与身份复核、穿过一次调用承诺点才可立即 Invoke；跨进程窗口变化没有硬件级 CAS。正式发布的 UIA 版本/语言 profile **仍为空**；不得重新启用已删除的键盘、坐标或通用 UI 控制。真实桌面验证按 [只读验收卡](../acceptance/2026-12-31-windows-stop-readonly-probe.md)。
3. 恢复或核对不依赖短效 Stop 票，必须是当前有效设备，并精确核对持久宿主/会话/回合/尝试/revision。重启不产生新派发权；证不出旧工人已退出就保持原状态。普通恢复、优先发送、异步应答/组应答、旧 claim 均不能越过专属 hold。
4. 夹具与实测分开。源内 `windows_http_tests.rs` 使用 authenticated Axum Router、文件数据库、双设备、模拟 Desktop peer 和正式 reader 测试输入；它不代表实际手机、账户、Windows 原安装或 COM 的行为。验证命令与实际执行结果在本项交付中分别记录；没有原机证据不宣称当前重连现场获修复。


## T4 验证矩阵（实现交接，不替代原机验收）

| 场景 | 实际证据与结论 |
| --- | --- |
| 手机取票、确认、另一个设备在写入中再确认 | Linux 上实际运行了从本次源码抽取的 Axum 鉴权、路由、HTTP handler、账本和 SQLite 表；Windows 原生 transport 和正式 reader 的输入使用夹具。原基线在同场景读不到可确认的 Stop 目标（RED）；新实现两个通道顺序通过。在首个模拟写入后、首条响应未结束前从另一设备改走另一通道，累计写入分别为 IPC/UIA **1/0、0/1**；过期、错误设备和零预算不能写。两请求竞争到同一个不可重入短锁时也可能 **0 次**，不暗中重试；只有拿新票明确确认才开始新的已证零写尝试。 |
| 已经过一次写入，连接断开、重新打开数据库；用户到电脑结束了原轮 | 同一 HTTP 夹具用文件库重新打开并核对：用原始 scope/水位，不重新 capture；GET 不修改数据库；自然结束最高为 `terminal_verified`，新一轮、过期 revision 和通用恢复不能清掉暂停。正确显式恢复通知一次，重复读取不再通知，已有人工暂停仍存在。 |
| 旧入口、真实队列与 FIFO | 抽取原生产 SQLite DAO/事务运行 **32/32**；旧写 claim 与 Stop claim 相互排斥。另一个实际 freeze/settle/eligibility 测试 **1/1**：既有人工暂停 + 专属暂停下队头不能冻结；原轮正式终态和用户专属恢复后人工暂停仍在；解除人工暂停后，A、B 各冻结一次，A 未正式结束 B 不派发。使用合成队列、回执和终态，不是向真实桌面发送两条消息。 |
| 实际 IPC 写入点、窄 UIA 与正式证明 | 生产首帧 `poll_write` 边界的独立测试由 8/9（旧源码）到 **9/9**；窄 UIA 授权/一次性边界 **14/14**；票据/路线 **6/6**；真实协议/reader 相关 **22/22**；另有已撤销设备导致事务回滚的守卫用例通过。正式历史增加、初始水位前缀不变可以继续；换原件/换轮、不明 pending 不能以新 baseline 替代。 |
| 编译与未验证项 | Windows GNU 生产库与两个仓内端点集成测试目标分别 cross-check。云端整库 `lib test` 编译曾被 SIGKILL，不记为全量通过；实际 Windows 原安装、COM Invoke、手机点击、macOS 遗留路径原机均未执行。T5 的前端确认/原因呈现、T6 真机清单和独立审查另记。 |

复验入口（仓根进入 `src-tauri`）：Windows 开发机执行
`cargo test --features hook-listener,codex-ordinary-native --lib -- stop239`，
`cargo test --features hook-listener,codex-ordinary-native --test codex_ipc_remote --test codex_control_remote -- stop239 --test-threads=1`。
不支持在 Linux 模拟机上把这些真 Windows 路径当作已经执行。若 HTTP 核对/派发的前台预算先耗尽，响应的 `queuePaused: true, queuePauseKnown: false` 是保守值而不是一次新读到的事实；手机须读回原尝试，不能把超时当作重发许可。


## 独立复审后的补验

- **旧版无票 POST**：普通 Windows 运行态的快照若已降级，即使剩下的唯一同 ID 行写着 CLI，也不能证明没有原生 App。拒绝发生在旧 interrupt handler 前，不写任何帧、业务动作或旧暂停。修复前降级 CLI/无结果两例漏过；同一生产扫描分支修正后四种输入均按预期。
- **哪种权限管恢复**：恢复的是本地派发，不是授予 IPC 文本 Send 权限。正式原轮已结束、实际 worker 已退、真实应用的同一 owner、待处理为空、连接与写生命周期仍是原代时，不因该桌面版本不支持 IPC 发文本而拒绝恢复；后续发送仍受正常发送规则。停机先开始：零恢复提交；提交先进入生命周期门：停机等 SQL 事务结束。隔离门测试由 **1/4** 到 **4/4**，另有实跑 HTTP 夹具证明文本门关闭时其他人工暂停仍保留。若同一真实 frame 明确为 idle，历史失败导致汇总标签为 failed 本身不阻塞；活动轮、未知状态和 systemError 仍拒绝。补例由 4/5 到 5/5。
- **同一确认不能再打一次**：真事务占位前原子消费这次确认，并同时注销已经签给任一设备的同宿主/线程/回合确认。专属暂停解除、已证零写或提交回滚都不复活旧票。只有已配对持票设备可读回其对应尝试；新票需要重新作出明确确认。GET 同一数据库临界区内完成最后一次检查与签票，封住迟到签票。
- **换连接也算换目标证据**：UIA 控件本身相同并不能代替没有 IPC 操作通道的证据。GET、实际 claim 和同一 worker 的 Invoke 前都对比冻结的连接状态/epoch、owner、写许可、策略、活动回合和中断授权；同目标换代即零 Invoke。真实 handler + SQLite 与模拟提供方：旧门受理 1 次，本轮为 0；清理已证零写后，旧确认仍拒绝，新的明确确认才允许 1 次。
- **时间边界**：用可指定的瞬时时钟测试 front=30s、核对最多 7s、轮询最多 250ms；前台只剩 100ms 时不叠加整段读取/轮询窗口。源码测试 `stop239_verification_polls_share_one_clock_window` **1/1 通过**。

**恢复时还要回答“桌面最后结束的是哪一轮？”** 正式 reader 的原轮终态与 Idle 可能滞后于桌面；“界面没有活跃轮”本身不能区分 t1 结束和 t2 也已结束。专属恢复须另外在同一被确认的 owner/连接/修订上读到桌面最后一个可明确归属的终态恰为 t1。若最新为 t2、无法识别 t1、结构歧义或取证超出有界范围，都保留原暂停，零调度通知。该终态 ID 在镜像更新时准备好，不在 SQLite 提交门内扫描历史。精确门夹具旧代码 5/6、新代码 6/6；桌面上发生了另一轮而正式 reader 仍报原轮时，不能再借旧证明恢复。

## T5 补充：请求未抵达宿主与页面重载

- `stopEscape.target.readReference` 是独立的、不可用于 POST 的 64 字符小写十六进制摘要（域分隔 SHA-256 的 128 位随机写票摘要，加上针对设备/宿主/会话/线程/回合及该前缀的分段长度编码、域分隔 128 位作用域摘要）；页面可将原 host/session/turn 和该摘要存到本页 sessionStorage，**不得保存 Stop 写票**。`GET /codex/stop-escape` 可带一次 `X-Tuvis-Previous-Stop-Target` 请求头（只传该摘要，非 URL 或 SSE）。只有返回新鲜可确认的目标、新票且在同一个 DeviceStore→票据缓存临界区证明没有专属占位和原轮保留记录、原摘要不能再用于本次调用方/当前精确目标的派发时，才额外返回顶层 `previousStopTargetNoLongerAdmissible`，值为此次请求提供的旧摘要。
- 该证明不是“历史上肯定没有发出 Stop”的凭据。缓存查找前先验证作用域摘要；其他设备/宿主/会话/线程/轮的原摘要即使被淘汰仍不能产生证明。若同作用域缓存已淘汰旧摘要，不推断其以前是否曾签发。手机必须将同一调用方的原 host/session/turn/摘要与新返回值核对；不得跨宿主或回合复用。存在持久尝试则只返回尝试和暂停事实；已失效的路由、未认证、读取竞争或无法签发新票等情形均不出具证明。不能因空 GET、客户端时间或 HTTP 断开推断可重发。保留旧摘要不产生任何写权限；新票仍需要用户重新点击确认。
- 生产字段缺失时同一实际 Axum/SQLite 提取测试 RED（`GET must advertise a non-authorizing read reference`）；补充后 **20/20**（包括旧回归和新两种模拟通道顺序）：活票、他设备/宿主、错误摘要、未认证均不出具证明；使用 Instant 过期和淘汰两阶段读回，未写业务表，原迟到 POST 为 409、零模拟派发；明确使用新票后唯一派发；持久 claim 已在写入中，即使旧摘要早已过期也不出具证明。纯票据测试另覆盖 wall-time 向前跳动不造成过期、向后跳动不影响 Instant 过期、已消费且已证零写后原票不可重入。原生 Windows/手机真实执行不在该提取夹具证明范围内。
- 作用域补验（独立审查 R2）：即使旧缓存已淘汰也不允许他设备/宿主/会话/线程/原轮的原摘要作为证据。原实现两个测试失败（跨设备真实 GET 和纯票据作用域）；加入作用域标签后同一提取套件恢复 20/20。摘要不是写权限或历史签发证明，不新增鉴权密钥，也无需持久化 Stop 写票。

## T6/W4：明确未提交的恢复请求

恢复按钮可能遇到正式原轮已终态且 worker 已结束，但当前桌面镜像暂时不可核实、正式 reader 此刻不再提供原轮证明，或提交门失效的情况。以前都只有普通 409，手机无法判断已提交还是未提交，无法安全地再次显式恢复。现在仅对**确认本次未进入提交、无迟到恢复 worker，且已用有效设备在 DeviceStore 重读精确原 host/session/turn/attempt/revision、终态且 worker 完成及完整专属 hold**的拒绝，返回 HTTP 409，`ok:false,error:"stop_target_unverified",resumeDelivery:"not_applied",hostId,sessionId,turnId,attemptId,revision`。未提交包括尚未启动恢复事务，或已 join 的恢复 worker 在 COMMIT 闭包调用前失败、SQL 已回滚。它只证明该请求未提交持久恢复，不保证此刻已具备恢复条件；不授权重试、也不代表任何原生写结果。若提交闭包已进入后失败、等待超时/连接断开/worker join 失败、设备或宿主/原记录无法确认，仍按原通用不确定结果，不回显此凭据。

客户端必须收到与自己原请求一一匹配的 409 凭据，再读回同 host/session/turn/attempt/revision 的当前确证终态且仍有专属保护，才能由用户重新明确点恢复。全程零自动重试/重发；重试仍执行完整正式证明、live clear 和提交门检查。若另一设备已完成恢复，应读回实际新 revision 而不是凭旧错误再恢复。

入口回归：生产 handler + SQLite 提取夹具在旧代码上的同原轮临时正式证明拒绝没有 `resumeDelivery`（RED）；新代码两个模拟派发顺序均验证正式证明或 live terminal 不匹配时显式零提交凭据、旧 revision/其他 host/无鉴权无凭据、提交门拒绝时原事务回滚保留两种 pause、join 失败不产生凭据；恢复原轮实时证据后只由新一次用户明确请求成功，专属暂停删除、人工暂停依旧、通知恰好一次，原轮 tombstone 保留。真实 Windows 夹具亦加入同原轮回退恢复及通知断言；原机仍待验收。

### 恢复入口与真实 COMMIT 的完整早退审计（全局复审补验）

| 实际恢复路径 | 已知未提交凭据资格 |
| --- | --- |
| JSON/设备身份错误、确认的宿主不一致、清晰的非唯一/非 App 身份、不支持的路由 | 无凭据。不得以 DB 行代替已经判定不匹配的真实身份。 |
| 开始 worker 前只读设备/host 查询暂失败、降级扫描、暂时未装配/能力不可用、运行代际 stamp 缺失、初始状态读取未能得到有效记录、live clear 暂不可证 | 当前 handler 尚未启动任何恢复 worker。仅在原剩余 deadline 内，二次在同 DeviceStore 临界区确认有效设备、相同宿主、原精确 revision、终态+done+专属 hold 才发凭据。实际错 host/已撤销/错误或不存在的原行/已被其他设备恢复则仍无凭据。核对端点不变。 |
| 已 join 的恢复 worker 初次精确读取/正式证明/事务内 proof 校验失败、最终 gate 不通过，包括独立 3500ms 证据 deadline 在 7s HTTP 窗口内先过期 | 真实 COMMIT 从未进入，且已回滚/worker 已退出；同一二次 read 证明明确未提交。原条件与 deadline 不降低。 |
| COMMIT 已实际进入、等待超时/handler 取消后 worker 可能存活、worker join/panic 不明、已经恢复但回执读取不明 | 无凭据，读原持久状态；不由普通 409/202 或客户端时钟推断未提交。已提交的精确重复读仍幂等、无再次通知。 |

不再用“外层提交闭包被调用”作为进入标识。标识被置位的唯一真实提交处是 DAO 紧邻 `tx.commit()`，之后才可能有提交结果不确定；ActionStore/adapter/证据期限 wrapper 内仍可明确拒绝。专属恢复的判断仍必须等到 joined worker 返回，任何超时/脱离/异常均不把标记的缺失当成证明。

回归闭环：同一实际 HTTP+文件 SQLite 提取夹具原版三条结果为 `[false,false,false]`（降级扫描、恢复就绪门暂关/stamp None、formal proof 在实际提交前先过期）；修订后 **20/20**，两个模拟派发顺序均在同 revision 返回精确 `not_applied`，鲜活 CLI 身份不匹配/错误 host/旧 revision 及 reader-worker join 不明没有凭据；期限不放宽、原专属和人工 hold 都保持。只有用户在真相重新可证时的独立明确恢复请求才能提交，通知恰好一次，人工 pause 保留。原生 peer HTTP 测试加入三种相同用户流程，DAO 测试单独核验 callback 已进入而实际 COMMIT 标记仍 false、下一次新鲜证明提交标记 true。提取夹具实跑不是 Windows 原机验收。
