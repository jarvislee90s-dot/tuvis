# 远程 Web／PWA 复审返修与实测交接计划

> **供独立执行会话使用。** 按 `subagent-driven-development` 的分包、独立复审和返工方式执行。主 Agent 只编排、协调集成、固定候选及收口。实施、测试编写、代码复审、跑测和视觉对照由对应子 Agent 完成。本文不授权派发，也不授权提交或发布。

**目标**：在一次执行批次内消除已知可修缺口，交付同一候选上可启动、可配对、可按卡走完的用户实测入口。

**实现原则**：后端和来源适配器负责证明目标、写入边界及回执归属，前端根据证据呈现并保留未决操作。以共享生产组件统一交互，不用统一外观冒充统一能力。自动验收、装配冒烟、实际用户实测分别签收。

**技术栈**：Tauri 2、Rust、SQLite、React 19、TypeScript、Vite、Tailwind v4、Vitest、Testing Library。实际浏览器检查必须打开产品远程页，Gallery 用于对照组件，不代替产品页。

**权威与来源**：[项目总纲](../../MASTER-PLAN.md) · [整体设计](../specs/2026-11-22-remote-web-workspace-ui-design.md) · [前一版执行计划](2026-12-02-remote-web-reviewed-closeout.md) · [原 8C／10I／2 Minor 账本](../acceptance/2026-12-02-remote-web-closeout-handoff.md)。本文接续剩余项，沿用前一版未被替代的门禁、R01 和 D21/D22/D23 约定。交付报告和逐轮日志只作证据，不是设计裁决。

## 0. 全局边界与调度

- 唯一开发底座 A：`/Users/jarvis/Documents/tuvis-worktree2`，`feat/remote-web-ui-rework`，审查时 HEAD `ac624c2ff85bd323eef12a8070ecb823f8e9d31d`，tracked diff SHA-256 `31144d9124340995d7dbfc43c7687ed5064bcafd73e5c48b52b44a428107b484`，109 M／2 D／11 未跟踪。该指纹在本文新增之前记录。本文是随后新增的计划，不构成产品候选漂移。B 只留历史，不重做 A/B 合并，不切 main。开工同时保住已批准的三份文档、未跟踪生产源/测试及两张原截图。
- 总纲不得改。D22 不另加预览路径名单或授权层，D21 的创建目录约束独立。ZCode 首次写入保留 `/zcode/actions`、`/zcode/local-queue/enqueue`、现有公开请求形状与官方通道，不加首次写入路由、必填字段或替代通道。现有证据不能证明原目标，相关动作停在不可用或待核对，可信读取保留。写后 GET 不替首次写前证明。
- 不把「用户提交／首次写出／上游受理／原会话生效／回合终态」合并。可能已写只核对原目标、原动作，不重新 POST、不因页面重开或时间过去替换身份。明确零写才可按实际规则解除未决。不得把一般 idle、Stop、失败、审批、问题、断线当后继派发凭据。能力按工具、平台、启动形态和通道分别声明。
- 不改真实用户账本、不在真实用户工作会话试写。debug 用隔离 `HOME/TUVIS_HOME` 及来源测试账户/数据。Release 不读取 `TUVIS_HOME`，用专用账户或 VM。若诊断 Windows 注入／屏读不符，先按 `win-console-inject-probe` 取隔离真机证据，不按旧夹具猜判据。不触及用量域，若确有依赖先按项目账本纪律执行。
- 每包有实施者和独立 `code-reviewer`，`test-engineer` 写最接近生产入口的受控回归，`test-runner` 独立跑测。视觉验收用同内容、主题、宽度、交互态的真实页面与定稿对照。主 Agent 不兼实施和复验，不把架构师意见写成用户授权。子 Agent 停滞时换同职责执行者。一个共享文件同一时间只归一名实施者；尤其 `remote/api.rs`、`SessionDetail.tsx`、`ZcodeControlPanel.tsx`。不在集成树做临时变异、reset 或 stash 覆盖，变异验证用符合项目位置规则的隔离副本；不提交、不推送、不合并、不打标签、不发版。
- 每包记录生产入口、受控正负例、动作和回执次数、持久状态、执行命令和退出码、独立复审版本。缺外部设备时完成别的独立任务，并确切标示设备缺失。已知缺陷、能力未交付、实验室通过、真实待验四类分开。不得用 skip/todo/ignore、仅相同 ID、只测 helper 或对照构建填补必验条件。

| 波次 | 可并行 | 合流条件 |
| --- | --- | --- |
| 基线 | T00；Windows 环境确认可同步 | 现有未提交内容可核对，冻结变更范围，明确 Windows 原生跑机条件 |
| 核心 | T01 目标/队列隔离、T02 最终写边界、T04 Codex、T05 浏览器槽、T07 创建账本、T08 偏好、T10/T11 视觉基础、T14 构建诊断 | 共享文件按签收顺序交接。T03 等 T02 的 writer 合同；T05 前端存储可先做，真实首次写联验等 T01/T02 |
| 接线 | T03、T06 Apply、T09 预览、T12 composer、T13 阅读 | T06/T09 依赖 T01 身份，T12 依赖 T05/T06，T13 与 T09 联验；边做边独审，发现问题退回对应包 |
| 冻结 | T15 完整门禁、独立复审、实测卡、候选启动与配对 | 同一冻结内容和产物。任何末改重新审查受影响路径并复跑对应最终门禁 |

## T00 · 固定候选、审查索引与证据

**入口**：Git 状态、上列四份文档、`.superpowers/sdd/2026-12-02-remote-web-reviewed-closeout/{FINAL-REPORT,e2e-acceptance-card}.md`。

- [ ] 对照 tracked diff、staged diff、删除项及每个未跟踪文件的 SHA-256，记录可复核的完整候选清单。修正报告中 `router.rs`、`codex_ipc_remote.rs` 两条陈旧哈希，不把它们记为没进 Rust 测试。产品文件、计划/报告、原截图、忽略产物分列。最终产物含未跟踪生产源码与测试，不能只从 HEAD 构建。
- [ ] 将 `tests/browser/appearance-save-error.{html,tsx}` 删除单列。检查来源及原夹具用途。无明确授权时不把未经确认的删除纳入验收候选，也不覆盖原工作树中的用户改动。若确要退役，给原有覆盖的替代入口和独立证据，另行处理。校对 I9 是部分工作区所有权，不是共享文件地址。
- [ ] 把旧报告中的 8C／10I／2 Minor、C00–C15、UI-1–4 逐项映射到本计划及原门禁。标清哪些测试只是以前的候选。保留已修的 bridge 资源释放、guarded `rejected/null`、R01 持久占位，不因返修倒退。候选中不含 `.vitest/json/output.json` 或临时变异内容。

## T01 · 原目标贯穿读写、通用调度与归档（C-1、C-6、I6）

**入口**：`src/mobile/{api,codexIpcApi}.ts`、`useCodexThread.ts`、`ZcodeControlPanel.tsx`，`src-tauri/src/remote/{api,codex_ipc,zcode}.rs`，`inject/queue.rs`，`database/dao/{inject_queue,inject_relay_barrier,archive}.rs`。

- [ ] 保住已加的附件 cwd、Codex GET/SSE/分页、队列 list/点名/队首的 host/tool 门。追到真实选取和副作用，使用冻结的配对目标、工具、SID 和来源已有实例证据。ZCode 两个现有首次入口复用既有可信绑定；无证不写，也不能靠随后查询补授资格。
- [ ] 通用队列接力屏障及迁移后的查、写、清理在同一工具目标下工作。旧行不能证明归属时保留阻断，不把隔壁工具的同 SID 用作授权。归档只删除用户确认的原记录版本，在同一条件删除中比对已确认版本，不把核验和删除拆开。
- [ ] 用受控应用回归验证同地址换主机和同 SID 跨工具的读写隔离，旧视图不显示错误正文、不落错误目录、不误结算。验证归档真实 UPDATE 的跨工具与同工具同目录换版本两类：替换前先断言旧身份正确，可删除的当前目标只删一行，旧确认为零行。修正 DAO 测试错误的旧工具夹具；保留有效的集成测试。
- [ ] 定向复跑 `c04_tool_scoped_targets`、`c04_guarded_session_messages`、`c04_legacy_host_guarded_routes`、`C04TargetIsolation`、`C04FirstSyncRace`、`C04ArchiveDeleteHostSafety`，记录相关通道真实读写计数，保住正常匹配路径。

## T02 · ZCode 桥覆盖与生产 writer 首次接纳（C-2、C-4、I10、生命周期 Minor）

**入口**：`src-tauri/src/services/zcode_control/{bridge,relay}.rs`，传输层生产 writer、bridge 测试与 `wire_e2e.rs`。

- [ ] 审清 `disconnect`、`begin_attempt`、bridge `invalidate` 的共同资格边界。登记在途与底层首次接纳是两件事。生产 writer 在可写后按原目标、回合和适用队列资格核对，首次接纳前的资格失效必须零写；接纳后 flush 失败只保留原动作未知，不报零写或重投。不得用计数等待或没有 `.await` 的说法代替真正的原子资格边界。
- [ ] 只有所属桥当前完整视图及其他范围的当前覆盖或可证互斥才能授予写资格。耗尽、外桥陈旧行和历史路径不相交都不是证明。保住健康来源只读与已证可用写入，保住 late ACK 拒绝、订阅回收和 TTL 释放。
- [ ] 让生产 writer 能在受控传输下验真正的首次接纳边界，不能只造一个与生产无关的慢 sink 或手增计数。独立复核所有换代入口，验证资格失效的动作零接纳、健康路径一次、接纳后未知只核对、Stop 后失去资格不继续 Send。`cargo test --lib services::zcode_control::bridge::`、`cargo test --lib wire_e2e`、`cargo test --test zcode_control_remote`；审查对旧断言与新边界的区分。

## T03 · D23 自动接力和通用占位回归（C-3、C00）

**入口**：`src-tauri/src/services/zcode_control/local_queue/{service,store}.rs`、`{hub,command,bridge}.rs`、`wire_e2e.rs`；通用 `inject/queue.rs` 与队列 DAO。

- [ ] 保留入队和前序同事务。区分已证无前序、已绑定原前序、未知。无可信快照、旧记录缺事实、重启或只见 idle 都不能提升为 `none`；正常的已证空闲入队仍可派。保留已修的 `unknown:unattributed_active` 不见 idle 放行。
- [ ] 自动派发接 T02 的生产最后写闸，携带对应前序、输入就绪及队列资格。只派 FIFO 一条，等待该条发起的回合结束。Stop、失败、取消、审批、问答、断线、另一个回合成功和旧快照一律不释放。需要人工处理时保留原队列项和如实状态。
- [ ] 在生产队列服务、SQLite 与 writer 合流层分别验证冷启动/重启无证零出站、原回合自然成功且可输入只出一条、第二条等实际上一条，最终资格失效零接纳。保留 R01 占位失败零正文、写后结算失败重启零重发，以及 R02/R03、Kimi 和其他来源的能力门。缺证来源只留待发，不把某个合成桥绿灯扩到四家。运行 `cargo test --lib c02_`、`cargo test --lib wire_e2e`、适用通用队列定向用例。

## T04 · Codex 同进程恢复与租约（I2、I3）

**入口**：`src-tauri/src/services/codex_desktop_ipc/{connection,adapter}.rs`、`services/codex_control/router.rs`、`remote/codex_ipc.rs`、`database/dao/codex_actions.rs`、`tests/{codex_ipc_remote.rs,support/c03_no_wake.rs}`。

- [ ] 保留所有可证首字节前退出封存、冻结文本/附件/签名、撤销同码、可能已写转未知和晚证据仅结算原租约。技术裁决已定，可用 router 虚拟时钟，不为此增加 adapter 异步缝。
- [ ] 零写证据已持久化、回队 UPDATE 单独失败后，同一 Hub 随 DB 恢复能够重新排队。只有原动作、原 owner 与持久事务证据都成立才清该旧占位；迟到结果不能清后继。若零写事实未持久化且已重启，继续保留未知和载荷，不自动重发。
- [ ] 在生产装配验证「原进程继续」和「重启」两个分支，确认 B 原载荷与位置、同一认领只写一次、C 不超车。不用只重建 hub 或虚拟时钟替代运行期恢复证据。复跑 `cargo test --test codex_ipc_remote` 和 Codex IPC/控制定向集。

## T05 · 跨页原子发送、部分绑定与原动作核对（C-5、I4、I9）

**入口**：`src/mobile/{workspace-state.ts,SessionDetail.tsx,MessageComposer.tsx,ZcodeControlPanel.tsx}` 及 C07 三套恢复回归。

- [ ] 直发和入队共用同一个持久原子槽。认领、比较原属主的结算、后继替换由跨页面事务保障，例如使用 IndexedDB 单事务，而不是探测 IndexedDB 后在 localStorage 读再写。按已证目标保存原动作、草稿版与附件批次。无持久能力时零 POST；时间过去、页面重开、页内计数变化不能替换未决动作。已有待核对原 ID 只能读核对。不要把正文放进不必要的长期浏览器槽。
- [ ] 完整外部绑定读写同一所有者；standalone 读写同一个本地所有者；部分外部绑定必须能证明原未决状态及写入主权，否则相关操作保留只读，不能架空原槽。外部非空附件无清理权限时保留不可写，不动旧批次。保留 `rejected/null` 解锁、一次 GET 失败后的同 ID 只读再查，以及只清原草稿版和批次。
- [ ] 用两真实同源页面过直发/排队竞争、ACK 丢失后的重开/刷新、存储失败。**计实际 POST 总数**，同 ID 第二次也算失败；刷新及核对阶段新增 POST 为零。补四条相关 `todo` 对原 ID 查询 404/409 的防御性覆盖，不用模拟共享 store 代替浏览器。PWA 若与标签分离存储，按真实形态记录，并证明服务端约束或明确不可用边界，不能假定共享。
- [ ] 独立调度定向复跑 `C07ZcodeCrossTabSend`、`C07ZcodePendingOwnership`、`ZcodeSendBoundaryIsolation`、`C07ZcodeGuardedOriginalId`、`SessionDetailWorkspaceDegraded`、`SessionDetailWorkspaceAttachmentRegression`。

## T06 · 会话配置 Apply 的原目标、全程所有权和逐项回读（C08／I5）

**入口**：前端 `api.ts`、`SessionOptions.tsx`、`session-option-operations.ts`、`useZcodeControl.ts`、`ZcodeControlPanel.tsx`；后端 `remote/api.rs` 的终端配置读写。

- [ ] 和 T01 共用冻结身份语义核对第一次、步间、最后一次读取及每次写入，不能按裸 SID 找目标。原会话无法验证则零写。整次 Apply 只取一个 owner，不让单次 ready GET 提前清整个所有权。原属主失效时终止后续 POST。
- [ ] 权威回读逐字段比较实际生效值。终端记忆值保留为「上次状态」而不是本次写入证明；已独立验证字段在末次 GET 断网后仍保留，其余待核对。ZCode 回复与 Sheet 不能对同一字段同时称「已生效」和「待核对」。休眠、旧值返回、换目标或权限不足不能假确认。
- [ ] 用受控来源核对同 SID 不同工具/切宿主、首字段确认后末读断网、非空错值、队列或申请状态未知。验证失效不再写、核对零 POST，确认字段不丢。复跑 `C08ApplySettlement`、`C08TerminalRecheckOwnership`、`C08SelectionPostRegression` 及对应终端配置测试。

## T07 · 创建账本、证据不足与真实能力（C-7、C-8）

**入口**：`src-tauri/src/remote/{api,server}.rs`、`inject/{create,create_discover,resume}.rs`、`database/dao/settings.rs`、`src/mobile/CreateSessionSheet.tsx`、`tests/create_e2e.rs`。

- [ ] 保留唯一插入、三态读取和 UPDATE-only。不加为正常链未证实有必要的版本 CAS；不可读不写，缺行时 panic 兜底与归属落账也不再试 UPDATE。坏记录、坏库或部分扫描不能被当成完整空集合。GET 纯只读，不替创建推进。若原记录不可读，界面保住原 ID 和已知阶段，不把用户带去新 ID 再试。
- [ ] 开窗、已绑定本次窗口、首键/首句实际写出、SID 物化是不同证据。没有本次启动绑定就零处置键和正文；已知阶段可见，未知主文案用「待核对」，提供只读核对或返回看板，不挂普通重试。归属与持久 `done` 都成立才跳转，关面板后不抢导航。修正误导性日志，把确定零写和未知分开。
- [ ] 保留现有四家 CLI、首句原文、D21 和授权边界。Windows 按工具及已验证 launch 形态验证 marker 继承与首键/正文计数，不能把 sysinfo 探测或注入夹具当实机正例。非 Windows 启动限制按基线能力正确呈现。查清现有生产通道是否已有可验证的 SID 归属，能在现行契约内证明才交正例。不加首句令牌、通用强制 Hook、替代启动通道或猜测条件。若生产仍恒 `None`，**安全降级可闭合，自动完成记未交付**，不能自行当作总纲能力已撤或审批通过。
- [ ] 修测试/验收卡里的确定成功与安全降级分支。无生产 SID 来源时不再给人工验收一张硬等 `done` 的通过卡。验同 ID 并发、账本损坏和基线不完整时不起第二窗不重发，正确有证时仅一次。运行 `cargo test --lib c05_`、`cargo test --test create_e2e` 及创建前端回归。

## T08 · 看板偏好事务、迁移和体积（C06／I1）

**入口**：`src/mobile/board-preferences.ts`、`tests/mobile/board-preferences.test.ts`。

- [ ] 区分「本次读取时临时重放」和「已写进权威检查点」。让发布、覆盖范围确认与裁剪共享事务，或给出等价且可验证的无丢失证明。双扫描一致本身不等于发布与裁剪原子。迟到旧操作只应用一次，不得盖过之后保存的新偏好。保住隐藏组、置顶顺序、旧格式迁移和无 Web Locks 降级；存储失败不假装已存。
- [ ] 在真正权威发布前的停点等待另一页发布并实际删除其原日志，再继续。断言两个停点确实命中。复跑旧红例之外，补迟到旧操作与新密度、同源两页/刷新、迁移无损、容量失败及长周期压缩。统计全部协议键、完整 checkpoint、兼容里程碑及字节，不能漏数或用第 999 轮但未裁剪的夹具证明竞态。运行 `board-preferences.test.ts` 和真实双页受控回归。

## T09 · 预览恢复与反向定位（C13／I7、I8）

**入口**：`remote/api.rs` 文件路由，`src/mobile/{FilePreview.tsx,artifact-links.ts,message-render.tsx,SessionDetail.tsx}`。

- [ ] 区分缺可验证 host、已证换 host、正常缺文件/无权限。缺证可重新确认，不能直接永久禁用。复核发生在原预览拥有者，迟到结果不能污染下一主机缓存。保住 D22 的现有鉴权和只读能力，不新增路径政策。
- [ ] 点击与反查共用完整路径/片段及当前目标。缓存按 host 和适用代际隔离。通用与原生详情都能定位到未列在树中的合规文件、揭开实际折叠消息并保留片段。返回保住同一会话、阅读位置、草稿与预览状态。
- [ ] 运行 `C13PreviewRecovery`、`C13ArtifactAddress`、`C13MissingJumpNode` 并验实际产品链接、Back 和迟到响应。JSDOM 不替代手机系统 Back。

## T10 · 本页皮肤与桌面边界（UI-1）

**入口**：`src/mobile/{theme.ts,remote-preferences.ts,ui-config-sync.ts,RemoteSettings.tsx}`、桌面 `RemoteAppearanceSection.tsx`、`UI1LocalSkin.test.tsx`。

- [ ] 保住网页唯一编辑入口和桌面仅编辑本机外观。同站点同可信配对主机下，两页各改不同皮肤项，未编辑页不变，两页各自刷新恢复各自显式选择。浏览器页存储不得把另一页的整份覆盖层写掉。可信同主机旧 GET 只用于初值，晚到不覆盖本页；新主机不继承旧页显式选择，写失败如实提示预览有效但未存。不加宿主写请求。
- [ ] 真浏览器两页和正常/失败存储各一轮，验证浅深主题与回设置/会话保留草稿。验收只针对皮肤隔离，不阻断看板偏好同步和发送防重。

## T11 · 缩放、六组布局、分隔条及入口（UI-2）

**入口**：`App.tsx`、`Board.tsx`、`workspace-layout.ts`、`BoardSplitHandle.tsx`、`SplitHandle.tsx`、`mobile.css`、`remote-preferences.ts`。

- [ ] 保留初始甲、选会话后的横向六组合和同档手选。自动缩窄仍为甲乙丙→乙丙→乙。取消乙丙上下及重复全屏阅读，「仅详情」保留旋转/返回保护。以甲乙丙各自最低可用宽和实际分隔条测量共同限幅，不能只保乙丙合计。实际可用空间不足就自动降档，不能靠固定档位和固定 8px 抵消百分比变化。甲右缘支持指针/触屏和键盘，保住两端可用性与返回锚点。看板保持时间/项目/状态与完整/紧凑独立，默认时间＋完整，置顶优先，非置顶按最近活动严格倒序，项目按主机及真实全路径分组。
- [ ] 正文仍为小／较小／标准／大，保留旧 50/75/100/125% 效果。界面独立百分比，默认 100%，工程起测 90/100/110/125%，不重复乘阅读字号。检查控件的固定 px 是否妨碍按档增长。保留浏览器和系统原生缩放，不用 DPR 推算。
- [ ] 用生产页面实测 320/360/390 CSS px、桌面断点两侧、浏览器 100/125/200%、界面最大档退回标准，记录甲乙丙实际宽及控件尺寸。指针、触屏和键盘都要验；仅按 `End` 或读 CSS 变量不算。手机旋转/软键盘列真机项。

## T12 · 顶栏、唯一配置摘要与输入状态（UI-3）

**入口**：`Board.tsx`、`App.tsx`、`SessionDetail.tsx`、`MessageComposer.tsx`、`ZcodeControlPanel.tsx`、`SessionOptions.tsx`、共享组件及 i18n。

- [ ] 看板新建/历史同排同规格，窄屏可用有名图标；分栏和齿轮独立。会话顶栏依次为分栏、过程展收、当前正文来源的只读刷新、设置，字号归设置。Codex 原生正文必须走自身刷新路径，不刷新不可见的替代列表冒充。刷新、展收、核对、不改配置只打开 Sheet，新增 POST 为零。
- [ ] 两个生产 composer 底部保持附件、唯一可点有效配置摘要、发送／停止。移除 ZCode 重复旧控件和宽屏多个入口，按真实字段能力在同一个 Sheet 呈现可编辑/只读/未知，不能一项不可用就失去全部设置。附件设置默认开，解释在开关旁，关闭只阻止新选择/粘贴/拖放。
- [ ] textarea 上方复用同一结构化区域：来源确有官方入口才展示；没有内容不占行；未知写入/当前阻断优先，按原请求去重，其他用「另有 N 项」，长文可换行或展开有界面板，诊断按需。保住审批/问答入口、只挂一份可操作表单；显示权威回执而不是把上游受理当送达。
- [ ] 真实产品页在 ZCode/通用/Codex 原生的相同主题、宽度及内容验证健康、断控仍可读、桌面先处置、未知加多诊断、长模型名、窄屏大字。修正要求旧入口的测试。Gallery 只作对照，最终产品页截图或尺寸证据绑定本候选。

## T13 · 正文、历史、折叠与原文复制（UI-4／C09/C12/C14）

**入口**：`SessionDetail.tsx`、`ArchiveDetail.tsx`、`message-render.tsx`、共享阅读/工具卡，和 T09 共用的地址。

- [ ] 让普通/原生/历史共用阅读规则。用户短消息四圆角，助手长正文与最终答复平铺，工具及过程可展开且四圆角。最终正文、活动审批/问答和无法归属的正文不被误折叠。外层分组只用可信回合及内容关系，其他逐工具折叠。
- [ ] 折叠工具一行真实摘要；展开有效 JSON 两空格缩进局部换行，复制原字节内容。历史使用共享阅读字号和 Markdown 规则，保留已存在的复制能力。内链蓝色下划线，接已授权的宿主预览与反向定位。可点区、输入边界和强调色在浅深两态都看得见。
- [ ] 用普通对话、原生和历史三个真实入口验长表、代码、最终正文、问答单表单、阅读位置、复制和文件回来。按已定样板调整实现，不改定稿迁就产品。

## T14 · Windows 原生构建、GNU 差异及运行证据（C15）

**入口**：`.github/workflows/{ci,release}.yml`、`scripts/ci-backend-local.sh`、`src-tauri/{Cargo.toml,tauri.conf.json}`。只在候选变更确有需要且范围获准时改构建配置，不直接改全平台 crate-type 或触发发布。

- [ ] 将 GNU check、clippy、原配置实际链接、去 `cdylib` 对照实验、原生 NSIS 包和真实启动六项分开。旧 GNU ordinal 失败已知，不能签通过；无 `cdylib` 的对照 exe 不能交付。在候选上优先走 `.github/workflows/release.yml` 对应的原生目标、`marker-helper` 和 NSIS 构建，记录 target、工具链、命令和产物 SHA；不触发 tag 发布。目标仍承诺 GNU 时，独立解决并在支持范围内增加真实链接检查，不能以 OOM 或 check 绿消掉。
- [ ] 先验证原生链是否真的失败，再根据证据选最小方案。原生可用时不因 GNU 对照全局删库类型。若改配置才能闭合，检查 macOS、Rust 库/测试与打包消费者。将最终使用的原生构建／打包门禁纳入非发布流程，是否增加 GNU 链接由明确的支持范围决定；不能以 CI 作业声称全平台均已安装可用。
- [ ] 专用 Windows 账户/VM 验包安装、启动、远程页可达和配对。R3 用手工预建的已审核终端测试会话，不依赖远程新建。具备真机时再记录屏读回执、工具、启动形态与通道。无环境则明确「原生包／启动未验证」，不把启动交给用户盲查。macOS 也要同候选产品启动、窗口、远程入口、配对和任务结束的证据，旧 `REAL_EXIT=0` 只算历史烟测。

## T15 · 冻结候选、最终门禁与用户交接

- [ ] 锁定同一候选内容、依赖和构建产物。运行 `git diff --check`；`pnpm check`、`pnpm test`、`pnpm build:mobile`；在 `src-tauri/` 执行 `cargo fmt --check`、`cargo check`、`cargo clippy --all-targets --features marker-helper -- -D warnings`、`cargo test --features marker-helper -j 2`。T01–T14 的定向集和真实浏览器/PWA 证据独立附结果。标出每条失败、跳过、待办、忽略、未运行及原因。不要用旧候选输出或降参数证明最终门禁。运行前后做完整清单校验，末次修改后的 reviewer 回执与实际版本对应。
- [ ] 至少记录 R1 真实 ZCode 官方桥，R3 已审核 Windows 终端，M1 实际逐动作能力，M2 桌面先操作/旧回执晚到/丢 ACK，条件性 R2 macOS OpenCode，同地址换宿主，真实双页与 PWA、软键盘和系统 Back。每条记录功能、工具、平台、启动形态、读通道、写通道、确认来源。用户需要验证的是真机体验或设备差异，不是替执行修产品缺陷。R2 不满足原版接入/设备条件时明记未运行，不阻断其他已交付目标。
- [ ] 给同一版本的实测卡，含包或命令、配对、专用测试账户/会话、操作、预期、取证方法、失败判断和回退。写操作次数用浏览器网络或可信通道证据，SQLite 行数不能替代 POST 数。新建成功与待核对分轨，明确当前哪条可验。Windows release 不提示用户仅设 `TUVIS_HOME`；不得把真实用户会话视为测试会话。
- [ ] 最终只给三个判定中的一个。**可进入实测**：已知产品缺陷和定稿偏差清零，所有强制自动门禁绿，最终独立复审闭合，纳入本批目标的启动/配对/包具备可复用证据，剩下确实是卡上定义的物理操作。**部分路径可验**：只列明确可验的范围和未交付或未验证项目，例如原生启动或新建成功仍无证。**未就绪**：仍有错目标、重复发送、错误接力、已知门禁失败或交付入口不可用。`可进入实测` 不等于 `E2E 已通过`，后者只在真实路径证据齐全后声明。
- [ ] 汇报结构：候选与产物指纹；T00–T15 完成矩阵（含原 8C/10I/2 Minor），每项生产入口、测试、独立复审、实机结果；全部门禁；按设备/技术/产品裁决分开的剩余项；验收卡；偏差和裁决依据。真需要新产品能力或改变权限/范围时先完成独立任务，再列出最小裁决和被卡依赖，不重复发起已经定案的安全默认投票。
