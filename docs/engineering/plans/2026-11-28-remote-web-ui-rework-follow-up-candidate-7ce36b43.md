# 兔维斯远程 Web 改版续作与验收计划

> **执行者约定。** 由独立执行会话使用 `subagent-driven-development` 或 `executing-plans` 逐项执行。每项由未参与实现的代理独立验收与代码审查。本文是当前行动入口，[首次实施计划](2026-11-25-remote-web-ui-rework-implementation.md)只作历史参考，不重做 T00–T17。

**目标。** 保留已符合设计的首轮成果，完成 R01–R10 和两个专用接力单元，补齐定稿范围内尚未实现的生产 UI，并以同一最终提交完成 T17 双门验收。只修 Bug 或只交样板不算完成。

**架构。** 前后端统一目标身份、队列项、操作回执和回合的语义。通用终端、Codex Desktop、ZCode 使用各自可信的事实与账本适配同一规则，不从界面状态推断真实回合。前端把回执作用限定在原主机、原会话与原操作版本；偏好与控制面互不代写。

**技术栈。** Tauri 2、Rust、SQLite、React 19、TypeScript、Vite、Tailwind v4、Vitest 与 Testing Library。

**设计依据。** [总纲](../../MASTER-PLAN.md) F1.3、F2.2、D22、D23 为最高依据。[整体 UI 设计说明书](../specs/2026-11-22-remote-web-workspace-ui-design.md) §1–§12 管产品行为和视觉，§13 管当前完成度与范围，本计划管行动顺序与验收证据。[项目约定](../../../AGENTS.md)持续有效。

## 0. 行动基线与开工检查

- 本批沿用 `feat/remote-web-ui-rework`。**生产代码基线为 `b4e144ebf25d0098ea882f2e81b37c872d0bc67c`，行动基线为该分支上首次纳入本计划的文档提交。** 从交接给出的行动 SHA 开工，以 `git status --short --branch`、`git rev-parse HEAD` 和 `git diff --stat b4e144eb..HEAD` 核对。云端附件 HEAD 固定为 `c5fe10533ede68c41e5e6b285e2d9854bcca8eee`。唯一预期的工作区差异是本文更新，属于已提供的任务材料，不是产品改动，不要重置或算作你的实现。其他差异先核对来源，不覆盖。
- 设计产物基点 `75f7e15f`，F01–F10 验收基点 `afa2bf8b`。先读[整机验收](../acceptance/remote-web-ui-rework.md)、[集中修复验收](../acceptance/remote-web-ui-review-fixes.md)和[回合证据](../evidence/remote-web-turn-grouping.md)。历史绿灯仅作参考，任务定义与夹具不依赖本地忽略的 `.superpowers/`。
- 同分支只做定点续作，不重写或移动 `b4e144eb`。Codex Desktop、ZCode 专用接力是两个独立的验收单元，不塞进 R04。当前行动基线不意味着已通过或可发布。跨分支迁移、改动总纲、规则例外、对外推送、合并、打 tag 与发布均不在本计划的授权内，后续任务提交也以执行会话实际授权为准。

## 1. 执行顺序与共同门禁

| 次序 | 任务 | 模块边界与依赖 |
| --- | --- | --- |
| 1 | R01、R02、R03 | 先跑 R01 作为保留门禁。R02 负责归属，R03 负责该回合是否允许派发。共用队列状态机，串行集成后一起复验 R01–R03 |
| 2 | R04、R05 | R04 仅 ZCode 官方队列与插队。R05 先落服务端主机核对及前端代际隔离，R08、R09 消费确认后的主机边界 |
| 3 | R06、R07、R08、R09、R10 | R06 先确定条件清稿语义，R07 复用它。共享 `App.tsx`、`SessionDetail.tsx` 或同一控制流的变更按任务串行集成，独立取证可先行 |
| 独立验收单元 | Codex Desktop 与 ZCode 专用接力 | 分别核验与定点收口。可与不共享文件的任务独立准备，各自依赖 R02／R03 的事实定义。ZCode 自动派发与 R04 插队共用服务代码，串行集成 |
| 生产 UI | UI-A／B／C | 对照设计补齐生产接线，与稳定性改动协调集成，不重做已合格界面 |
| 最终 | T17 双门复验 | 用同一个最终 SHA 汇总分项和专用队列，分别走生产 UI 与前后端消息端到端 |

- **D23。** 普通发送不打断。非运行发送、运行空稿终止当前回合、运行有稿排队。插队、撤回、编辑只针对尚未派发的项。插队优先走已验证的原生 `steer`，后备路径须确认目标回合停止后只发所选项。自动接力必须有实际前序回合自然结束且可接收普通消息的证据，一次只派一项，等该项自己的回合结束再继续。
- **身份与回执。** 绑定主机、工具／宿主／接入通道、会话、队列项、动作、回合。允许工具的原生标识和取得方式不同，不用 PID、颜色、时间邻近、扫描序号或本地显示状态冒充回合身份。能证实未写出才是「未发送」；已证实写出但尚未确认是「已发送，等待确认」；是否写出也未知则「结果待核对」，不得普通重投。旧账或样本中缺失的事实仍是未知。
- **按来源开启。** 每个已启用来源要有同源、可复查的归属、自然终态和可输入证据。缺证据保留待发项和既有已验证手动操作，自动接力暂不开通且列出原因。Kimi 同规则，不因本批缺证据永久排除。问答仍以终端屏读为状态权威，保留交互后快照、GET 纠偏与原有降级。符合项目触发条件时用 `win-console-inject-probe` 先取活体证据。
- **每项独立闭环。** 除 R01 保留门与 T17 组合复验外，先用下文场景写能断言实际错误的测试并跑红，再做最小修复、跑绿及邻接回归。生产路径用账本、真实出站边界的计数与载荷、回执所有者验证，静态截图与直接注入自造终态不算生产链证据。已修正例基线即绿时记为保行为用例，不伪造红灯。
- **验收与 review。** 每任务完成定向验证后派未参与实现的 `code-reviewer` 和 `test-runner`，前者对照设计条款、生产入口与边界，后者独立复跑命令。可视任务另派有视觉能力的验收者，用[定稿 demo](../../../demo/index.html)与产品或生产组件样板，在相同场景、视口、语言、主题、数据与状态下比对。无可比画面说明原因，仍核对不改变现有界面和真实行为。发现差异修实现并复验，不为制造一致改 demo。证据外的产品规则变化、能力扩张或总纲冲突上报裁决。
- **共用命令。** 前端在根目录运行 `pnpm test` 的任务过滤路径，涉及文案加 `pnpm check:i18n` 并逐值对齐中英文，涉及入口或界面另跑 `pnpm build:mobile`。Rust 先构建远程产物，再在 `src-tauri/` 跑 `cargo fmt --check`、`cargo check`、`cargo clippy -- -D warnings` 和定向用例。涉及 Windows 路径补 CI 对应交叉 `cargo check`／`cargo clippy`，目标为 `x86_64-pc-windows-gnu`，使用 `--all-targets --features marker-helper`，Clippy 加 `-- -D warnings`。交叉检查不代替 Windows 真机。
- **边界与停止。** 实机取证用隔离测试会话、脱敏数据，保留原配对、审批、权限边界，不动使用量账本。不因某任务受阻扩修其他来源或产品面。若当前执行已进入目标模式，按全局规则合计最多 10 轮，不能按任务或子代理重置；需要用户授权或物理操作、连续两轮未改变失败原因时，按规则停并交回最小用户动作。

## 2. R01 · 保留防重发，作为复验门

**入口。** `src-tauri/src/inject/queue.rs` 的 `reserve_dispatch_item` 与已有占位／落账故障测试，`src-tauri/src/database/dao/inject_queue.rs` 的持久认领，`src-tauri/src/remote/server.rs` 的队列 HTTP 测点。保留当前账本、认领 token 与结算路径，不新增另一套占位。

- [ ] 在行动基线跑 `cargo test --lib reserve_persist_failure_blocks_any_text_write`、`cargo test --lib restart_after_sent_persist_failure_does_not_resend` 和 `cargo test --lib r02_jump_on_sent_persist_failure_returns_unavailable`，记录基线。R02／R03 整合后重跑，动作状态呈现变更涉及 R01 时再复跑。
- [ ] 核对占位写失败时正文与停止动作均零出站；写成功而结算失败后，在同一持久库上重建、重复核对与自动触发，同一队列项正文只出站一次。断言真实预留状态和出站次数，不只看列表。
- [ ] 核对确认写出和不确定是否写出的两种反馈均不回普通未发送重投，检查不同队列项的预留不受误清。若组合改动引入回归，回到造成回归的任务修复，不把 R01 改成重做任务。

## 3. R02 · 持久屏障绑定实际回合

**入口。** `src-tauri/src/inject/queue.rs`、`src-tauri/src/database/dao/inject_relay_barrier.rs`、`src-tauri/src/remote/watcher.rs`、`src-tauri/src/adapter/scan_bus.rs`。仅在屏障确实需要新增持久事实时改 `src-tauri/src/database/{schema,migration}.rs`，同时覆盖历史行。R03 消费本任务验证的前序归属，不另建易失状态作权威。

- [ ] 加回归序列：A 结束放行 B，B 刚写出且还未观察到开始时重启；重复 A 完成、首帧空闲、扫表并发均不能派 C。再加 B 已运行时重启，首帧即 B；测试不先人为喂一个 `Idle → Processing` 边沿。
- [ ] 在来源确能将 B 的动作绑定到实际回合时，把能够跨重启校验的归属写入既有持久屏障，或从同源权威事实重建后再写入。让首帧有可核对身份时也能推进；旧库缺身份、来源未知、匹配多义时保守保持阻塞。进程、扫描世代只用于归属校验，不作为回合键。
- [ ] 加反例：B 取消后，同 PID 的宿主人工回合 X 开始并正常结束，C 仍留队。再覆盖通道、会话、PID 或台账归属变化、重复完成和并发领取。可证实的 B 正常结束并满足 R03 时，C 原正文出站恰好一次，不跳队、不合发。
- [ ] 跑 `cargo test --lib r02_`，核对同库重启前后正确关联的账本与出站记录。旧夹具仅靠 PID 或合成终态放行时，按真实归属改夹具与期望，保留负例，不能删断言换绿灯。无可比画面则查等待中的队首及现有手动入口。

## 4. R03 · 通用终端只在可证实的自然结束后接力

**入口。** `src-tauri/src/inject/queue.rs`、`src-tauri/src/remote/watcher.rs` 与 `src-tauri/src/monitor/` 的对应来源解析。以 R02 的归属绑定为前提，保留已有降级快照、`TurnTermination` 与来源保护，不改监控颜色，也不重做专用队列。

- [ ] 按来源列出工具版本、宿主通道、真实开始／结束事件、回合绑定、结果、可输入依据。用生产解析、扫描／事件或新快照、持久屏障和实际派发入口串起来。样本无法可靠绑定时只做不派发的证据，不替该来源补一个虚假的正例。
- [ ] 补同源负例：审批、答题、主动停止、失败、取消、断连、观察降级、无法确认可输入或归属未知。覆盖旧完成与新回合交错、合成 `Idle`、重复终止与周期扫表。全部零自动出站，队首保留。人工停止与异步问答保持当前已验证能力。
- [ ] 定点修复入口和写前复核，让事件触发与扫表消费同一归属口径。本轮自然结束、已确认可收原样正文时只派一个 FIFO 队首。源头缺证据时维持禁用，不用更旧成功、颜色或固定等待补足当前证据。Kimi 只在具体通道补齐证据后才另行验开启。
- [ ] 跑 `cargo test --lib r03_` 和 `cargo test --lib natural_terminal_evidence`，每个拟启用来源额外复验正反两条真实生产路径。联合重跑 R01、R02，提供出站次数、回合标识、账本和保留队首的结果。仅 fixture 接力通过不得标记来源可发布启用。

## 5. R04 · ZCode 插队在官方队列不明时不得先停

**入口。** `src-tauri/src/services/zcode_control/local_queue/{service,host,types}.rs` 的所选项插队检查，`src-tauri/src/remote/zcode.rs` 的动作入口，`src-tauri/tests/zcode_control_remote.rs`。自动接力留给独立单元。

- [ ] 通过受控宿主把队列响应设成两次 `known=false`、已知转未知、缺所需处置、目标主机／回合／选中项漂移。断言服务的实际 stop、send 调用均为零，剩余项不被改序，未知不等于空。
- [ ] 在已验证停／发路径紧贴副作用验证绑定目标和官方队列事实。保留已验证原生入口；确需停止的已知一致正例最多停止一次，停稳且复核一致只发选中项一次。停止后条件变化则零发送，不声称插队成功。
- [ ] 跑 `cargo test --lib d23_jump`、`cargo test --test zcode_control_remote`，核对确认弹层、禁用与失败反馈及其他队列项原顺序。纯后端差异以 stop／send 计数和处置记录为准。

## 6. R05 · 同地址换主机仍绑定已确认目标

**入口。** 前端 `src/mobile/{App.tsx,api.ts,pairing-epoch.ts,CreateSessionSheet.tsx,ArchiveDetail.tsx}`，后端 `src-tauri/src/remote/{api,server}.rs` 的主机信息和新建／打开原会话入口。本任务提供已验证的主机身份给 R08、R09；地址、客户端代际与凭据本身不能代替真实目标主机核对。

- [ ] 测试在同一 origin 显示 A 的新建或历史打开确认，随后实际服务换成 B 且 B 凭据有效，不经过 403。旧确认仍可见时触发一次，包含延迟回执。分别断言 B 的启动／恢复与首句写入计数全为零、旧回执不写 B 界面、偏好不串。
- [ ] 让新建与打开的写请求携带核对时绑定的目标，由后端在副作用前对可信主机身份校验。前端发现换绑清理旧操作／回执，复用正常重新配对流程。旧请求不能经自动刷新或重试重定向到 B。正例同主机请求正常，明确重新核对 B 后的新请求可用。
- [ ] 跑 `pnpm test tests/mobile/App.test.tsx tests/mobile/CreateSessionSheet.test.tsx tests/mobile/ArchiveDetail.test.tsx tests/mobile/create-api.test.ts`，在 `remote::server` 增加并跑 `cargo test --lib r05_` 为前缀的宿主写入用例。独立 review 核对后端实际拦在副作用前，不仅看前端弹层关闭。

## 7. R06 · ZCode 发送只条件清理提交时的草稿版本

**入口。** `src/mobile/{ZcodeControlPanel.tsx,SessionDetail.tsx,App.tsx,workspace-state.ts}`。沿用现有 `clearDraftIfVersion(key: string, submittedVersion: number): boolean` 和相应草稿写入口。不按文本相等，不在单个组件内存放无法跨重挂的清稿权威。

- [ ] 在发送与入队各加延迟回执用例：提交文本 A 后改 B 再改回 A，迟到成功不得清新版本。原版本未修改则成功清一次。失败、未确认、会话 A/B 切换与卸载重挂不得误清当前草稿。
- [ ] 提交时捕获实际工作区与草稿版本，成功回执走原工作区条件清稿；确保重复或旧代际回执不会碰新状态。供 R07 按同一语义处理附件及 Codex 的原动作上下文。
- [ ] 跑 `pnpm test tests/mobile/ZcodeControlPanel.test.tsx tests/mobile/ZcodeControlFlow.test.tsx tests/mobile/ZcodeSessionIntegration.test.tsx tests/mobile/workspace-state.test.ts`，对照 demo 的 Composer 与队列反馈，宽窄都维持一个 D23 主位。

## 8. R07 · 只清提交批次附件与 Codex 已核对的旧稿

**入口。** `src/mobile/{ZcodeControlPanel.tsx,MessageComposer.tsx,SessionDetail.tsx,CodexSendRecovery.tsx,workspace-state.ts}`，使用 R06 的版本约束和现有动作／附件身份。

- [ ] 发送时 A 附件已提交，随后新增 B 或 B 仍上传。A 的成功只清该动作实际携带的 A，保留 B 及其上传状态。覆盖失败、会话切换、删除后重新添加同名文件。按附件身份和提交批次断言，不按名称或全清。
- [ ] 对 Codex 未知回执分别加自动查账、手动核对两条路径。核对已送达只消解原未知动作，原草稿未变时通过原提交版本清它。若用户已有新草稿，只解除原动作的未知提示，不清新稿，也不把已经送达的旧提交重新暴露为发送候选。拒发或仍未知保持相应反馈，不自动重试。
- [ ] 跑 `pnpm test tests/mobile/ZcodeControlAttachments.test.tsx tests/mobile/MessageComposer.test.tsx tests/mobile/SessionDetailCodex.test.tsx tests/mobile/CodexD23Queue.test.tsx`。独立复验原附件生命周期、结果核对与重复回执不触发额外发送。

## 9. R08 · 新建请求跨重启追踪原任务

**入口。** `src-tauri/src/inject/{create,create_discover}.rs`，`src-tauri/src/remote/{api,server}.rs`，`src/mobile/{CreateSessionSheet.tsx,App.tsx,api.ts}`。使用 R05 已核对的目标主机身份；任务号不能单独作为请求或上板身份。

- [ ] 模拟受理过程中响应迟到、旧任务查询无结果、关闭重开 Sheet、宿主重启复用任务号。保留原主机和原提交的核对上下文，不跳到同号的新任务、不重建、不再发送首句。隔离 A/B，断言同主机任务也必须与原请求、工具和实际会话匹配才跳转。
- [ ] 用现有流程把「明确拒绝」和「受理未确认」拆开。跟踪状态放在能跨 Sheet 生命周期的正确所有者，启动和回查绑定同一原请求，服务端受理及查询不能因重启复用数字号错误承接。保留已有明确失败反馈、手动核对和正常成功路径。
- [ ] 跑 `pnpm test tests/mobile/CreateSessionSheet.test.tsx tests/mobile/create-api.test.ts tests/mobile/App.test.tsx`，增加并跑 `cargo test --lib r08_` 为前缀的真实接口／任务账本用例。确认弹层与等待反馈对照 demo，首句出站和实际跳转用运行证据。

## 10. R09 · 跨标签页偏好按操作更新

**入口。** `src/mobile/{board-preferences.ts,Board.tsx,App.tsx}` 与 `tests/mobile/board-preferences.test.ts`，沿用 R05 主机作用域和已有主机信息晚到防串保护。

- [ ] 同主机两个页面先加载同一份偏好，甲置顶会话而乙只改密度；两边刷新均保留置顶和新密度。交换操作顺序并覆盖跨页移组、筛选隐藏项、不同主机身份和晚到主机切换。
- [ ] 把写入限制为本次排序／密度字段、置顶项或组序操作，合并当前主机记录再持久化。另测两个页面近同时提交不同字段，不能用过时全量状态覆盖或把筛选后的可见列表当完整组序。所选方案须实际保留独立操作，不把异步 `storage` 通知当写入互斥。
- [ ] 跑 `pnpm test tests/mobile/board-preferences.test.ts tests/mobile/App.test.tsx tests/mobile/RemoteUiReworkAcceptance.test.tsx`，再用同浏览器的双标签页复验。保留时间＋完整默认、三排序／两密度独立、置顶区去重和按主机与实际目录分组。

## 11. R10 · 会话选项共享写入门与有序回读

**入口。** `src/mobile/{ModeBar.tsx,SessionOptions.tsx,SessionDetail.tsx,useZcodeControl.ts,ZcodeControlPanel.tsx}`。保留既有单入口视觉结果，在同一会话及对应写通道的实际所有者协调，不把各挂载组件的按钮状态当锁。

- [ ] 构造旧入口写未返回、新入口已显示的切换，第二写请求必须为零。构造老 GET 晚于新写确认返回，不能覆盖新值或成为下一次错误提交基线。相同反馈文案的两次成功，各只触发对应的一次有效刷新。闭合再打开、跨会话切换不传递旧状态。
- [ ] 让共享控制流按会话和操作身份持有写入中状态，确认和回读按实际请求顺序或宿主可信版本接纳。旧回读丢弃，失败不虚报成功，不把只读／不支持字段升级为可操作。更改选项不发消息、入队或终止。
- [ ] 跑 `pnpm test tests/mobile/ModeBar.test.tsx tests/mobile/SessionOptions.test.tsx tests/mobile/ZcodeModeControl.test.tsx tests/mobile/zcodeControlHook.test.tsx`。复验桌面字段布局、320 CSS px 摘要和 Sheet、回焦，核对权限／模式／模型各自边界。

## 12. 两个专用接力单元 · 保留现状为基线，不视为验收完成

两个单元分别交记录和 review，不取代通用 R02／R03，也不阻塞无依赖的 R05–R10 准备。两者均须区分「终止可结算」和「自然结束可自动派下一项」。缺少可靠绑定或可输入证据的来源保持不自动派发，仍按 §8.2 报告，不为得到绿灯默认未知为成功。

### 12.1 Codex Desktop（对应历史 T12）

**入口。** `src-tauri/src/services/codex_control/{router,queue}.rs`、`src-tauri/src/services/codex_desktop_ipc/{adapter,mirror}.rs`、`src-tauri/src/remote/codex_ipc.rs`、`src-tauri/tests/codex_control_remote.rs`。

- [ ] 增加实际前序未知但镜像有更旧成功、镜像不可用或被锁、并发暂停发生于领取前后等负例。修复 `latest_terminal_turn` 结果应用与写前复核，使任何一例都不能拿更旧完成派队首，实际 `start_turn` 零调用，原项仍在队列。锁或错误返回本身不能放行。
- [ ] 人工恢复必须针对已核对的同一暂停事实，重复到来的同一非成功结果不重新挂这次暂停，也不清掉未解屏障或更新的暂停。写前拒发应保留该队首和顺序，不把未写出的项结算为 `Rejected`。失败／中断可结算前序但不自动接力，已确认前序成功的正例只发一项。
- [ ] 跑 `cargo test --lib services::codex_control`、`cargo test --lib services::codex_desktop_ipc`、`cargo test --lib remote::codex_ipc`、`cargo test --test codex_control_remote`，用真实镜像路径、队列与暂停账本、出站计数复验。已验证的显式发送、接管、恢复与旧批次账本不回归。

### 12.2 ZCode 本地队列（对应历史 T13-Z 自动派发）

**入口。** `src-tauri/src/services/zcode_control/local_queue/{service,store,types}.rs`、`src-tauri/src/services/zcode_control/projection.rs`、`src-tauri/src/database/{schema,migration}.rs`。

- [ ] 用含旧 `_queueTerminal=true`、缺 `result_type` 的历史库做迁移、重启两次和自动领取。旧行保持未知且零出站，不仅断言存在新列。再以宿主本地回合作为实际阻塞队首的回合，覆盖失败、取消、未知，不能因它不是本地队列写入就自动放行。
- [ ] 把已验证的实际宿主前序和终态作为自动领取依据。失败／取消／未知可核对或暂停、不能自动派；同一前序成功并可收输入才恰好派一项。重启保留原因和顺序；现有显式恢复、重试、新发送和 R04 插队检查不被绕开或破坏。
- [ ] 跑 `cargo test --lib services::zcode_control`、`cargo test --lib r03r7_`、`cargo test --test zcode_control_remote`。核对迁移幂等、宿主投影、持久暂停、留队与真实发送计数。不以模拟远程界面证明宿主本地回合已绑定。

## 13. 生产 UI 补齐（UI-A／B／C）

开工先按设计 §6 各条和 §4、§8 的关键生产行为做覆盖表。对照实际入口与历史证据，每条记录设计条款、场景和来源、生产入口、现状、差距、复跑方法、最终 SHA 与证据。区分未实现、已实现未验、失败、按设计降级、明确延期、通过和待裁决。定稿内仍未实现的项目要补齐，不能把实现缺口归为未验。

| 实现项 | 交付与通过条件 |
| --- | --- |
| UI-A · 对话两级折叠 | 按设计 §4，优先核验 ZCode 与 Codex。分别证明来源的稳定回合身份、可靠终态和明确内容归属，达标后接入生产对话。运行、完成、插话、审批／问答、失败／中断、子代理、历史翻页和重连应保持顺序、正文可见与适用的开合状态。可靠时长有证据才展示。证据不足保留逐工具折叠，并验证降级。仅 Gallery、仅组件测试或仅有自动接力取证不算生产启用。 |
| UI-B · 生产队列逐项操作 | 按设计 §8.2 从生产队列行验证插队、撤回、取回编辑、结果核对。按来源补齐已具备能力但未接线的操作，明确不可用的原因，不扩大权限或模拟为成功。核对选中项身份、其余顺序、草稿保护、就地回执更新及实际出站次数。复用组件与否不单独计分，最终行为须符合统一契约。 |
| UI-C · 全规格 UI 收口 | 逐条闭合设计 §6。覆盖六种布局、断点两侧和临界值、草稿与阅读锚点、三排序×两密度、项目与置顶、设置所有权、复制、问答、会话选项、新建和历史恢复。核查历史遗留的新建弹层焦点约束与关闭回焦、ZCode 选项刷新反馈，仍有偏差就修。保留现有主题并对照浅深与尺寸矩阵，可切换的蓝／橙／石墨 DIY 强调色仍延期。 |

按规格降级时记录来源的具体限制和复验结果。定稿 demo 只做视觉对照，不为消除差异而修改。生产不得引入样板路由或夹具，不扩大权限。

## 14. T17 · 同一最终提交的双门验收与交回

| 门 | 复验方式 | 不通过的例子 |
| --- | --- | --- |
| 生产 UI E2E | 使用最终 SHA 的生产构建走真实浏览器交互，对照同主题、视口、数据与状态的定稿 demo。覆盖 320／360 CSS px、平板、桌面及断点，真实设备补横屏软键盘、物理键盘、PWA、缩放和适用的可访问性情形。记录浏览器、尺寸、皮肤、设备、场景与证据。 | 主场景只能在 Gallery 重现、缺生产接线、正文被错误折叠、状态或焦点丢失。模拟或无真机的部分只记实际覆盖。 |
| 前后端消息 E2E | 在隔离的真实宿主会话，按工具／版本／通道走直接发送、运行中入队、A→B→C 每回合只派一条、插队／撤回／取回编辑，以及审批、失败、取消、重启、断线、迟到或重复回执。对账 UI 动作、后端请求、宿主实际接收、账本与回执、UI 回显。确认应发只发一次、不该发零出站、可能已写出不重发、不误清新版草稿。 | 错宿主、错会话、错回合、重复发送、把未知报成功、按截图推断宿主已收。真实宿主不可用时，交出夹具覆盖及本机复跑步骤，真机证据保留给考官。 |

- [ ] **分项对账。** 复跑 R01 与全组合 R02–R10，分别确认两个专用单元。将 UI-A／B／C 和设计覆盖表一并对账。每项列设计条款、基线／验证 SHA、实际文件、红灯与绿灯命令／结果、出站或持久证据、独立 review 和复验结论。记录各工具／版本／宿主通道下实际启用、明确禁用或未验。发现必须偏离 D23 或有误操作风险时，带具体证据交用户裁决，不以本计划批准例外。
- [ ] **产品回归与视觉。** 以 demo 文件 SHA 固定参考，按[设计 §6](../specs/2026-11-22-remote-web-workspace-ui-design.md#6-验收清单)和[历史 T17](2026-11-25-remote-web-ui-rework-implementation.md#t17--开发组件样板整机组合验收和交接证据)核对。覆盖初始甲、六种合法布局与跨档切换、三排序／两密度、设置往返、草稿与阅读位置、创建和历史、问答与 D23 真实交互。实机矩阵覆盖各既有皮肤、320／360 CSS px、平板、桌面、横屏和软键盘、PWA、放大与键盘焦点。`880px`／`1200px` 是原型校准点，不把它当产品常量。确认生产构建不带仿真入口和夹具。
- [ ] **生产接线。** 用真实宿主核对共享队列操作、配对吊销、SSE、已支持的插队／停止及回执闭环。工作段外层折叠另按设计 §4 证明稳定回合、终态和内容归属；未达门槛继续使用逐工具呈现，不以接力证明或 Gallery 截图宣称已开启生产双层折叠。
- [ ] **全量。** 根目录分别跑 `pnpm check`、`pnpm test`、`pnpm build:mobile`，单项失败不跳过其余命令。Rust 在 `src-tauri/` 跑 `cargo fmt --check`、`cargo check`、`cargo clippy -- -D warnings`、`cargo test --features marker-helper -j 2` 与适用的交叉检查。既往 `session_open_endpoint_*` 间歇红灯按实际结果复现并归因，分清夹具、环境和产品失败，不弱化断言，也不以排除红灯的运行代替全量通过。
- [ ] **最终独立 review。** 由未参与实现的代理看实际差异，对照设计与本计划，复跑关键用例和 demo／实机矩阵。最终结论分别标「通过」「失败」「未验」或「等待用户裁决」。交还目标分支、起止 SHA、工作区状态、已授权的提交清单以及仍未闭合的风险。证据保留在既有验收／证据路径，逐轮执行流水和交接提示词不入库。集中 review 与发布决策留给原设计会话和用户。

**交付清单。** 生产代码、测试、设计覆盖表、同一最终 SHA 的双门验收记录、已验证的 bundle。保留原始退出码、失败和受限证据，同环境区分基线红灯、环境限制与新回归。不把零匹配、样板或模拟当实测。真实设备或宿主不可用时，交出能做的验证与考官本机复跑步骤，不宣称通过。
