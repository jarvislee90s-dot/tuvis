# #239 T3：Windows ordinary Stop 的一次性尝试与正式证据

**适用范围：** 同一已确认宿主、原 Codex Desktop 普通线程的 Stop；不新增手机端点、不改变其他平台/其他写工具，也不证明某个真实 Windows 构建支持操作。T1/T2 路由和默认禁用的 UIA profile 不变。

## T4 接线边界

1. GET 用 `ActionStore::read_pending_windows_stop`（不依赖最早 pause）或 `read_windows_stop`，不走迁移、建档、settle 或 notify。稳定键是本库 `remote.host_id` + thread + turn；sessionId 必须与 threadId 相等。本地私有 `Frozen`、原始路径、JSON、pause token 及进程身份不可直接作为响应或日志。
2. POST 在 reader 锁外从服务端为本动作准入的线程和两个根构造 `StartupScope`，pre 以 `ReaderCall::with_startup`、post 以 `read_fresh_stop_proof` 的必填 scope 参数绑定每一次读（不从请求帧反推授权，不使用全局 scope）；用同一获准 `Expected` 调 `ProcessReaderClient::capture_fresh_stop_proof`；取返回的不可反序列化的新鲜证明，构造 `Frozen`（同一 target、route 写前见证、Expected、原 pre、水位、真实派发者）。用 `Dispatcher::for_current` 冻结 Tuvis 自己的 PID、真实 FILETIME、bootId 和写代际，并非桌面 App 的 PID。写前身份来自服务端准入链，不采信手机参数。
3. `begin_windows_stop_attempt(frozen, fresh_pre, commit_gate)` 在 stop-facts 门 → UIA 写许可门 → DeviceStore → SQLite IMMEDIATE 事务下工作。最终 gate 只做最后的内存/短锁核验，**持门调用传入的 commit**、返回其结果；不得重新获取外层同一锁、等 IPC/COM、调用其他 store。需冻结实际有效授权、目标、代际、票据和 deadline；pre/post 证明内部都固定一次绝对单调期限 `min(调用方原 deadline, 读开始+3500ms)`，监督读取和实际 SQLite 写事务共用；等 stop/写权/DeviceStore/SQLite 锁或最终事实门期间不续期，实际 commit 调用前严格核对仍未到点。不得以 reader 返回或入门时重新计算 3500ms，也不能传原始 DTO 绕过 pre 证明。证据过期或 gate 不能覆盖 commit 则拒绝。试图不 commit 就报告成功不会产生许可。只有 `Begin::Claimed` 返回内存不可复制的权利；Existing（包括 resumed 墓碑）零写。丢失该权利不能从数据库恢复或改路重发。
4. claim 必须先 `into_worker()`，未派发即取消也保留此唯一 worker 凭证以便刷新 revision 重试 CAS（不可逆零写状态）。复用其 `boundary()`，**在 IPC 真实首次写帧/界面真实 Invoke 前**再核权限、目标、代际、deadline 并 `try_enter`。将返回的 guard 持有至实际调用已结束、不会晚发，不能仅覆盖 HTTP future 或向队列投递命令。此处是 T4 必须实现和验证的接点；目前不连接实际 writer。调用超时只能记 `MayHaveActed`；声明 Accepted 要求这次边界确已进入过。跨过的/尚未结束的边界不能铸造“明确零写”。取消若在首次写前胜出，可用 `cancel_before_write` 出具与该 attempt 绑定的凭证；`release_windows_stop_not_sent` 对 claimed/uncertain 仅清自己的精确 claim + hold；若核对同时先证实原回合终态，使用已赢得真实零写取消的 worker + 当前 revision，原子记 dispatch_done，但保留终态与专属 hold，不允许新尝试。T4 要读最新记录后生成回执，不能误报本轮可重试。事务失败全回滚。
5. 工作结束后 `completed()` 才能铸造完成凭证。重启后的 claimed/accepted/uncertain 保守解释为“可能已派发”；**不重新取 pre 基线**。原进程的真实句柄已终止、PID 已换创建代际或完整进程枚举确证旧 PID 不在，才可用 `prove_dispatcher_exited`。无法确认、原进程还活着且没有 worker 完成证据，一律保留 hold；结束凭证本身不表示对端已停止。
6. 仅 POST 核对：从刚读出的不可变 `Attempt`（字段用 reference()/phase()/dispatch_done()/frozen()/reason_code() 访问）取得 `stop_read_request(StopReadPurpose::ObserveTerminal)`，交 `read_fresh_stop_proof(request, startup, cancel, deadline)`；它只能用原 expected/pre，读前已绑定目标/attemptId/revision/hold token/用途。显式剩余预算，单次至多 3500 ms。`record_windows_stop_terminal` 按值消费新鲜 reader 证明，实际 commit 时再次核对证明内原始绝对单调期限（即使 sample age 仍小于 3500ms，已超过调用方剩余预算也回滚）。完整原前缀、同一回合与正式 SQL/rollout、明确终态、当前 Idle、pending Clear、没有新轮均成立；读取前后同一已绑定 SQLite 的唯一线程索引（来源/归档/rollout 路径）与真实 FileId 须一致。同名 VIEW、表/线程/回合大小写或空格别名、非 BINARY 精确标识等不支持的 history 证据不允许用旧 state 兜底；已知问答必须在同一尚未结束回合内匹配实际问题 ID 与完整回答，缺失或迟到输出不清 pending。仅已识别的工具形状（函数调用须唯一键 JSON 对象及已知参数，custom 调用须已知工具与其独立非空文本输入）才认可其普通完成；未知工具/参数/问答族不能猜成普通工具。真实版本若出现新工具形状将保守不具备证明资格，G-live-read 需查明真实契约，不能为了验收伪造 Clear。以上条件满足，才能记 interrupted 或 terminal_verified。后者**不代表 Stop 生效**；未知、歧义、截断、换文件只留未核实，不发、不中继。
7. 只有明确的恢复 POST 才调用 `resume_verified_windows_stop`，仅在记录已核实终态且 dispatch_done 后可生成 `stop_read_request(StopReadPurpose::Resume)` 并立即另调一次实际 reader，消费新证明；之前的观察证明、并发预取的旧 revision、替换 hold、过预算均无法放行。重复旧恢复 POST 如匹配已恢复墓碑，只读回旧结果，不能再次发/删。持最终 gate 核对原 scope/写代际/当前 pending 等事实；缺少共同代际/快照连续性时不得调用 commit。若任一方仍可能晚写则不恢复。只删本尝试的专属 token，其他人工暂停、优先保护、兼容屏障、原生账本保持。commit 后才可通知既有调度器重新评估（T4），不能主动派发。revision 竞态返回 stale，前端只刷新，不自动重发 Stop。

## 产品验收与范围

- 手持不同设备、票据、IPC/UIA 路由、进程换代，同一原目标至多一个 claim；前一轮有专属 hold 时，同线程新一轮不越过它，其他线程仍独立。SQLite fixture 用实际文件、独立连接、重开连接，不读取用户数据库。
- 先生成的手工暂停可单独恢复。旧“继续发送”或后台 settle 不得删除专属暂停、关联优先项与上轮结果。已核实终态与 worker 仍可晚发并存时也不能恢复。
- 迁移前人工暂停、interrupt_pending 和原生账本须逐项保留。历史表、同名畸形 schema、约束缺失、损坏证据均不得被重写或解释为放行。墓碑不按时间清理。
- 合成正式 reader 输入/严格协议/事务验收与 Windows 编译是技术证据，**不代签桌面 App 版本契约、真实原窗口、手机网络、Windows 专项或产品发布验收**。没有可信原回合/可识别待答或可靠 SQL schema 就不提供该次 Stop/恢复；不猜测“页面已不忙”。最终 W1–W5 的手机交互、真实首次写与 FIFO 唤醒另在 T4/T5/T6 核对。

### 可复跑的验证入口

- 在 Windows 安装工作树中：`cd src-tauri`；`cargo test --locked --features hook-listener,codex-ordinary-native --lib -- stop239`。使用数据库旧版提交 `9a828a4d` 的三张真实表定义夹具，按生产的 init → migrate 两次升级；验证队列与原生账本原值，不使用私人资料。
- 隔离进程：`cargo test --locked --features native-queue-reader-tests --test native_queue_reader_process -- stop239 --test-threads=1`。须执行测试本身才算进程级验收；跨平台 `cargo check` 不是运行证据。这也不替代用户 Windows 原窗口的人机试验。
- T4 须验证旧 priority/async-answer 或 grant 不能绕过此专属 hold，不把旧入口能处理某类普通暂停误当成能解除本次保护。专属原因**不**加入旧 settle 的 STOP_PAUSE_REASONS。
