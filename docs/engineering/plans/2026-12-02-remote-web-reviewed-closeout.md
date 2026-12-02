# 远程 Web：以 A 为底座的复审后执行与验收单

**执行入口。** 在 `tuvis-worktree2` 的 `feat/remote-web-ui-rework` 续作。产品字节基线 `28296610`，其中 A 的六个保存提交围绕同一份被阻断的候选。B 的 `history/remote-web-ui-candidate` 指向 `7ce36b43`；与 A 的 `c4bcd9c1` 逐文件比对，生产代码和测试完全相同。B 的两份验收文档和计划版本已原样保存于 `7536cdc1`，其结果只对应当时 B。`hardening` 的在途文件保留原地。无需整枝合并、覆盖 A 文件、迁移 checkout 或切回 #214 的 main SHA。

**依据。** [整体设计 §5、§9、§11](../specs/2026-11-22-remote-web-workspace-ui-design.md)、[8 Critical / 10 Important / 2 Minor 原始交接](../acceptance/2026-12-02-remote-web-closeout-handoff.md)、[C00–C15 设计细节](../specs/2026-12-02-remote-web-closeout-remaining-design.md)、[项目总纲](../../MASTER-PLAN.md)。本文是复审后的执行入口，旧计划保存历史。下文的 C-1 至 C-8 是严重缺陷编号，I1 至 I10 是交接 §4 的 Important 顺序，C00–C15 是原任务编号。当前状态 **BLOCKED**。

**目标与职责。** Rust／SQLite 和工具适配器证明目标与写入事实；React 使用这些事实展示正文、待办、回执及会话选项。独立执行会话可用 `subagent-driven-development`。执行主 Agent 负责实现与集成，`test-engineer` 写反例和正例，`code-reviewer` 独立看生产入口，`test-runner` 独立运行。需要视觉判断时由具备视觉能力的人或 Agent 对照生产界面。最终回设计会话集中验收。提示词和逐轮日志不入库。

## 0. 开工与完成口径

- [ ] 记录实际 HEAD、未提交工作和依赖版本。保住已有实现、原稿、截图、未跟踪测试和历史文档；测试使用隔离 HOME／TUVIS_HOME、测试会话和账本。跨平台屏读判据有变动时先用项目 `win-console-inject-probe` 取真实证据。
- [ ] 每项按“生产入口 → 能复现旧行为的反例 → 修实现 → 正负例及相邻回归 → 独立复审”交付。反例至少标出目标、触发时序、实际写入次数、持久行及用户可见结果；只覆盖纯 helper 的断言不能代替在真实入口取数。
- [ ] 一项绿灯只登记对应范围。不能通过 `.skip`、`#[ignore]`、放宽超时、改用另一个实现的夹具或降低写入次数要求收口。已有错误断言应改正，并解释其与实际产品契约的差异。显示 8 个相同 ID 的写入仍是 8 次 POST。
- [ ] 用三种状态回报：**已验证**（含候选与范围）、**有实现待验证**（缺哪一门）、**仍失败**（复现、预期和实际）。需设备或产品裁决时仅挂起对应项，并完成独立工作。禁止替用户修改总纲或擅选 C05 成功归因策略。

## 1. 后端与副作用：六个可独立审查的交付

### 1.1 C04 原目标贯穿读取、写入和数据库（C-1、C-6、I6）

- [ ] 从 `src/mobile/api.ts` 附件 XHR、`codexIpcApi.ts` 线程 SSE、`useCodexThread.ts` 降级 GET 与分页，追至 `src-tauri/src/remote/{api,codex_ipc}.rs` 的读取、选取 cwd 与落盘位置。原会话打开时冻结可信 host、配对代际、tool、SID 和来源已有的实例标识；每个异步回写按同一目标结算。检查旧客户端／旧端点，身份未能验证时显示原因，不能自动退回会读写同名对象的路由。
- [ ] 通用发送、列表、投递队首从入口继续核对到 `database/dao/inject_queue.rs` 的实际查询与选取；同 SID 不同工具的行不得混列或错写。归档在 `database/dao/archive.rs` 按用户看到且仍匹配的记录版本／身份条件删除；核验和删除须同一原子操作，兼顾现存 SQLite 数据。
- [ ] 反例 A/B 同地址、同 SID、不同目录或正文，A 页仍开，B 的身份变化通知比文件上传、GET、SSE 或分页晚到。断言 B 目录零写、B 正文在 A 从未显示、A 的草稿保留。另造同主机两工具同 SID、交换枚举顺序；测混列和误投均为零。归档以生产注册 UPDATE 替换旧行后执行旧删除，影响零行，新行仍在；正确目标的读写和删除各成功一次。
- [ ] 复跑 `c04_guarded_session_messages`、`c04_legacy_host_guarded_routes`、`C04FirstSyncRace`、`C04ArchiveDeleteHostSafety`，补真实路由／DAO 反例。仅同工具插入两次触发主键冲突不能证明旧删除安全。ZCode 专用首次写入另有范围边界；若需新增专用首写字段，提交准确缺口及最小兼容方案，不用 guarded GET 证明首写安全。

### 1.2 C01 ZCode 当前索引覆盖和最终写入（C-2、C-4、I10、生命周期 Minor）

- [ ] 在 `services/zcode_control/bridge.rs` 核对所属桥的当代完整视图中确有完整地址，检查所有可能冲突范围均有当代覆盖或官方可证的互斥关系。保留健康来源的只读行；外桥旧行、历史路径无交集、耗尽桥的空列表均不能授予写权。释放锁后重新取桥时复核代际，reset 返回可处理失效；回收订阅守卫与 TTL 任务（含正常释放、重订阅、管理器销毁）。
- [ ] 在真实 `relay.rs` writer 的背压／ready／首次接纳帧边界接可控 sink：最终资格与首次接纳不得被换代穿过。等待可写后重查代际、原回合和队列资格；若已可能写出，保留未知并核对原动作。验证序号与实际写帧相符，不能先消耗序号再宣称零写。审查时指出换代与首次接纳的共同同步点；两个调用之间无 `.await` 单独并不能排除另一线程换代。区分尚未被底层接纳和已接纳、flush 失败两种结果。
- [ ] 所属桥删目标、外桥仍报旧行；耗尽桥出现健康桥同 ID 的重复项；索引 reset 恰在两次加锁之间；writer 最后检查后被背压，此时换代再放开。对适用场景断言旧 Stop/Send 各零帧、无 panic、迟到 ACK 不安装旧订阅。健康匹配仍各写一次；先写 Stop 后变代则零后续 Send。反复订阅及销毁应可释放实例和定时任务。
- [ ] 复跑完整 `cargo test --lib services::zcode_control::bridge::`（默认并行）及 `wire_e2e` 和 `zcode_control_remote`；原 `c01_split_sink_readiness_probe` 自建 socket 的结果仅作对照。新反例必须能通过撤掉生产最终同步保护变红。

### 1.3 C02 ZCode 队列只释放实际前序的后继（C-3）

- [ ] 保留 `local_queue/{service,store}.rs` 已有的“入队＋前序”同事务。区分**可证无前序**、**已绑定前序**、**有活动但无法归因／无可信观测**。修正 `flush_one → release_unattributed_idle`、启动扫描和直接 claim 等实际入口；结果未知持续保留，不能只因 idle、空活动列表、旁路 flush 或重启解除。重放同一请求不得改写前序。
- [ ] 先让宿主 A 运行再首次排 B、C，停掉 worker，重开同库。只给 idle、无关 X 的成功、旧快照、A 失败／取消／审批／断链，断言 B/C 零帧且顺序不动。A 可归因自然成功且输入就绪才派 B 一次，重复成功不再派，C 等 B 的自然成功；原本可证无前序的空闲入队照常可派。
- [ ] 修正 `wire_e2e.rs` 中 `local_queue_uses_frozen_wire_once_and_waits_after_ack` 的合成宿主：旧夹具用 `running=None` 即期待 B 出站。拆为未知零帧与真实匹配成功的一帧两例。沿生产同源队列服务、SQLite 和 writer 计数，保留既有 `c02_` 的失败／取消／回滚／重启正负例；不以改证据字符串代替行为。

### 1.4 C03 Codex 零写、未知与原正文恢复（I2、I3）

- [ ] 逐个枚举 `codex_desktop_ipc/connection.rs` 的早退：deadline、owner 失效、首写权读取失败、已取消、已开始写。所有可证首字节前退出先封存 `NotSent`；可能已写留未知。`codex_control/router.rs` 有界等待，超时后的真实证据只能结算原动作，不能永久悬挂或落到后来的 lease。
- [ ] `database/dao/codex_actions.rs` 在 reserve、零写回队、写库失败和重启中保住已冻结文本、附件／签名事实及原 FIFO 位置；仅成功的持久事务可释放屏障。缺失原文和 owner 时保守冻结，不能把 UI 现存草稿补到旧动作。若数据库恢复前进程已退出且零写证据只存在内存，则重启保留冻结载荷和未知屏障；须有可核对的持久证据才能自动恢复待发。另测数据库恢复时原进程仍在，先持久化零写和原队位，再重启。
- [ ] 反例 B 超时后 writer 证实零写，再让回队 UPDATE 单独失败，恢复 DB 并重启；原 B 文本及位置可恢复，C 全程不能超车。注入可能部分写时不自动重发。用 `tests/support/c03_no_wake.rs` 与 `tests/codex_ipc_remote.rs` 的生产装配验证，保留现有不唤醒宿主、显式恢复及晚回执用例。

### 1.5 C05 创建幂等、首键前绑定、写后归因（C-7、C-8）

- [ ] `remote/api.rs` 的 `load_create_request` 和创建基线读取区分缺行、查库错误、坏 JSON、部分扫描；`database/dao/settings.rs` 可复用带错误的读取。原 ID 首次插入要求唯一，冲突按原记录回读；禁止错误当缺行后覆盖重建。状态 GET 无启动／推进副作用，`done` 只在真实归属及持久终态成功后返回。
- [ ] `inject/create.rs`、`inject/create_discover.rs`、`remote/server.rs`：从本次 launch 获取足以标识实际窗口或进程的依据，在第一枚处置键和首句**之前**核实归属。目录相同、最新 PID、同名、相同首句都不充分。只剩一个新 PID 也可能是外部启动的进程；必须有与本次 launch 可验证的关联。未能证明时不注入，保留已起窗的事实、原请求和人工核对状态。首写后确认真正物化的会话 ID 是另一项证据；生产 `launch_attribution=None` 限制必须如实呈现。
- [ ] 已结束记录损坏且数据库可写、同 ID 并发 POST／重试、基线 DB 损坏或部分扫描：不得因错误起第二个窗口或重发首句。另一外部窗口同工具同目录并发且更晚就绪，断言它零处置键、零正文。正确可证启动一次、首句一次；失去最终归属则保留原请求，关闭面板后不抢导航。验证 Windows 合法路径别名、零写／部分写；macOS 测试不代替 Windows。
- [ ] 用户没有批准改首句加标记、任意选择 Hook-only 或将一种人工归因策略作为产品默认。若来源仍无法自动确认，列出这个具体阶段的缺口；先完成安全读取、去重和选错窗口零写。专项 `create_discover`、`c05_`、`create_e2e` 及创建前端回归都保留。

### 1.6 C07 跨标签／刷新所有权与回执（C-5、I4、I9）

- [ ] 在 `workspace-state.ts` 与 `MessageComposer`／`ZcodeControlPanel` 两个写入口共用跨标签持久原子认领。直发和入队竞争同一目标的未决槽；首次 POST 前落原动作 ID、目标、草稿版本与附件批次。旧标签的本地代际数不能作为跨重启唯一身份；对齐可信配对身份和重新核验过程。持久层不可用时说明原因并保留草稿。后端仍按既有原 ID 去重。
- [ ] 一次未命中或网络失败后，允许手动／重连只读复核；能证明原动作被拒绝（含明确 `rejected/null`）时解锁并保留草稿；`send_failed` 按可证的写入边界分类。受理和送达分别呈现。迟到回执只清原版本和批次；权威未决仍锁住。`SessionDetail` 的完整、部分和 standalone 绑定分别验证，禁止读取外部状态却在 fallback 中假结算。
- [ ] 恢复 `C07ZcodeCrossTabSend`、`SessionDetailWorkspaceDegraded`、`SessionDetailWorkspaceAttachmentRegression` 的适用断言。两页同时按、首 ACK 丢失、刷新、旧页恢复、直发和入队竞争：从第一次提交到核对结束**写入 POST 总数一直等于 1**，同 ID 重复 POST 也算失败。恢复存储失败则零 POST。第一次 GET 未命中、第二次权威拒绝，草稿完整且按钮可用；无查询能力保持未知。用两真实同源标签和浏览器测试；安装 PWA 若存储实际隔离，单列该形态与服务端保护的范围。

## 2. 其余实质修复，与 UI 并行

| 任务 | 生产入口和修法 | 完成线 |
| --- | --- | --- |
| C06 看板偏好（I1） | `board-preferences.ts`：发布检查点、确认覆盖范围、裁剪原日志必须共享原子边界或给出等价无丢失证明。可用 IndexedDB 单事务；迁移旧操作和隐藏组，给去重元数据可证的界限。 | [ ] 真实交错「A 复核后暂停→B 发布剪日志→A 恢复」保住 B 移组；双页刷新、迟到追加、隐藏组、存储满、无 Web Locks、跨多轮压缩均成立。保留 `board-preferences.test.ts` 的红例，不回退到无界日志。 |
| C08 整个 Apply 的结算（I5） | `SessionOptions.tsx`、`session-option-operations.ts`、`ZcodeControlPanel.tsx`。同一操作拥有整次 Apply，逐字段比较原目标、代际、提交值和有效回执。独立已验证字段保住证据；中间状态失效时停止后续 POST。 | [ ] 最后 GET 断网、非空却返回旧模型／错模式、切会话、排队状态未知：已确认字段照实保留，未证实项保持待核对，旧事实不进下次写；单纯核对新增 POST 为零。 |
| C13 预览恢复及反向定位（I7、I8） | `remote/api.rs`、`FilePreview.tsx` 对齐可识别的身份错误；`artifact-links.ts`、`message-render.tsx`、`SessionDetail.tsx` 的点击及反查共用含路径／片段的同一地址表示，接入通用详情。 | [ ] 原服务器 400/403/409 按事实区分，换主机后能重新确认，正常 404 保持缺文件；打开已授权但未在列表的文档，再定位回折叠的真实消息。手机 Back 保原阅读位置。遵守 D22。 |
| C09–C12、C14 生产界面 | 按整体设计 §1、§5、§9、§11 接 `App`、`Board`、两种 composer、`RemoteSettings` 和共享组件。网页唯一编辑皮肤是必做。用真实生产入口消除重复下拉，直达操作、一个摘要、来源官方入口和提示区域各司其职。 | [ ] 同主题同输入在 ZCode／通用来源用同一组件；无能力、未知、拒绝各自有显示。验证分栏拖动、长模型名、问答单表单、折叠正文、原文复制、窄屏与软件键盘。整体 UI 比例档、状态详情具体层级及气泡外观等建议先做对照，不擅自列为批准交付。 |
| C00、余下 Minor | 复跑 R01、R02/R03、Kimi 等分来源的接力门；本地过期 `.vitest/json/output.json` 排除候选；bridge 守卫／TTL 的 Minor 已归 1.2。 | [ ] 预留失败零出站；持久结算失败重启不重发；证据不足来源仍只读或留队；仓库无本机测试缓存。 |

## 3. 合流顺序、命令与签收

1. 1.1 和 1.2/1.3、1.4 可并行设计反例。1.2 与 1.3 的生产写闸在同一链上串行集成；1.5 依赖可信目标但可先修查库，1.6 与 C06 可共享持久化技术，各有事务和验收。共享 `remote/api.rs`、`SessionDetail.tsx`、`ZcodeControlPanel.tsx` 的修改由主执行 Agent 顺序合入。UI 用只读夹具先校准；真实写入须等行为修复到位。
2. 在项目根运行 `pnpm exec vitest run tests/mobile/board-preferences.test.ts tests/mobile/C07ZcodeCrossTabSend.test.tsx tests/mobile/C08TerminalRecheckOwnership.test.tsx tests/mobile/C04FirstSyncRace.test.tsx`；每项另带上表对应回归。Rust 在 `src-tauri/` 运行 `cargo test --lib services::zcode_control::bridge::`、`cargo test --lib wire_e2e`、`cargo test --lib c02_`、`cargo test --test codex_ipc_remote`、`cargo test --test c04_guarded_session_messages`、`cargo test --test create_e2e`。这些是必要选取；库用例、生产路由和实机分别归档。
3. 最后一笔产品／夹具修复后固定候选，执行 `pnpm check && pnpm test && pnpm build:mobile`；Rust 执行 `cargo fmt --check`、`cargo check`、`cargo clippy --all-targets --features marker-helper -- -D warnings`、`cargo test --features marker-helper -j 2`。Windows 做目标 check、clippy、实际链接、打包、启动；追查已有 `export ordinal too large: 335328`，不可用交叉检查或改 crate-type 掩盖打包问题。记录退出码、失败、skip/todo/ignored、候选 SHA 和最后修改是否在复审内。最后一改之后受影响门禁重跑，最终结论对应同一树。
4. [#214](https://github.com/jarvislee90s-dot/tuvis/issues/214) 的 R1 真实 ZCode 官方桥：原会话读→文字提交一次→已有回执／会话回读→最终正文一次，控制断后正文可读。R3 已审核 Windows 终端：注明工具、启动形态、实际读写通道及屏读判据。R2 macOS OpenCode 原生有可用实机及主线已接入的路径才跑，缺则写未运行。M1 用固定夹具验证逐动作有效能力；M2 覆盖桌面先操作／旧事件迟到／丢回执。另验同 URL 两宿主、手机两标签／PWA、键盘与系统 Back。每条记录功能、工具、平台、启动形态、读通道、写通道、确认来源。未经授权不在真实用户会话发测试文字。
5. 交付表每项写：编号、生产入口与改动文件、旧反例／新正例、独立测试命令和结果、实际计数及持久状态、真实路径、仍未验证的范围。触发产品决策时给选项及影响；设备缺失、待决策、技术缺陷分别报告。C15、#214 的整体验收仍以各自必过门全部满足为准。
