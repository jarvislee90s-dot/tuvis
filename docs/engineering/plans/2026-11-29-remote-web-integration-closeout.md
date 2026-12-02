# 兔维斯远程 Web 集成收口执行计划

> **历史计划。** 本文保留当时的基线、任务与验收条件。A/B 已核对，开发底座已归入 `tuvis-worktree2`。当前按[12 月 2 日复审后执行单](2026-12-02-remote-web-reviewed-closeout.md)接续。

> **执行者约定。** 由独立执行 Agent 使用 `subagent-driven-development` 逐项实施，按项目约定分配独立审查和测试。最终验收回到原设计会话。本文件是续作入口，不等于合入或发布批准。
>
> **本次更新（2026-11-30）。** 用户接受对 `a25e44fd` 的复审建议。保留原 C00–C15 编号与仍有效的实现，按下方任务状态和新增通过条件定点续修。不把架构师的风险判断、执行者自查或上一轮报告的绿灯当作任务通过。

**目标。** 从集成候选定点修好已发现的行为缺陷，完成手机紧凑布局、共享问答卡、可操作区域、正文文档跳转与工具过程排版，经独立验收再决定能否合入。

**架构与技术栈。** 保留 Tauri/Rust/SQLite 后端与 React/TypeScript/Vite 远程页面。共享 React 组件负责呈现，宿主适配器负责真实身份、能力、回执和授权。文档链接只协调现有详情及授权读取，工具摘要和参数格式化只改变展示。测试沿用 Vitest、Testing Library、Rust 与隔离宿主。

**参考顺序。** [项目总纲](../../MASTER-PLAN.md)为最高依据，[整体设计](../specs/2026-11-22-remote-web-workspace-ui-design.md)给未变规则，[手机紧凑布局与集成修复说明](../specs/2026-11-29-remote-web-mobile-follow-up-design.md)给本轮产品裁决和缺陷，本计划给本轮实施顺序。[可点击 HTML](../specs/2026-11-29-remote-web-mobile-follow-up-preview.html)只作视觉与交互对照。[11 月 28 日续作计划](2026-11-28-remote-web-ui-rework-follow-up.md)保留 R/T 编号和历史验收，不按当时任务表重做。真实功能、路径授权、回执和出站不能用样稿替代。

## 开工基线与共同门禁

- 在 `feat/remote-web-ui-integration` 的 `a25e44fdf78e10656587addecd93f458d7572eed` 继续。该提交只新增[上一轮交接文档](../acceptance/2026-11-30-remote-web-integration-closeout-handoff.md)，实际代码等同 `4648c8249791626287de84b3ccd54e0d27128cda`。`75a5b15fb851226ea36d47b4f72ecc154a4b4269` 只用于追溯上一轮差异，不回退到该 SHA 重做。接手时用 `git status --short --branch`、`git rev-parse HEAD` 和 `git diff --name-status 75a5b15f..HEAD` 核对。
- 当前计划、修复与设计说明、HTML 三份文件须随交接带上，不能只发代码 SHA。若另有包含这三份文件的文档提交，核对生产代码等同续作基线。不要覆盖、强切或重置不属于这批的改动。
- 普通发送不打断。自动接力须是**实际前序回合自然结束且宿主可输入**，一次只发队首一条，等该项实际开启的回合完成。来源证据不足时不启用、不伪造身份。待审批、答题、失败、取消、主动停止、未知都不是放行证据。已确认未写、已写待确认和是否写出未知分开处理。屏读、配对、审批、文件根与手动动作边界服从总纲和项目约定。
- 每个修复先运行对应现有用例，新增缺陷反例并记录预期红灯，再最小改动、跑绿、重跑邻接正反例。已有正确的保留正例可基线即绿。拒绝路径断言实际 stop/send/文件读取/导航边界及持久状态，不只看 UI。不要删断言、替换成合成终态或改样稿来制造通过。
- Rust 定向命令在 `src-tauri/` 下运行，先在仓库根执行一次 `pnpm build:mobile` 准备产物。前端定向命令在仓库根运行。涉及文案补中英与 `pnpm check:i18n`，涉及平台编译和实机的门禁见 C15。
- 每项由未参与实现的 `code-reviewer` 独立审查，`test-runner` 复跑实际断言。代码在独立审查之后再改，需要对改后的差异及受影响任务重新审查、复验。架构师可评估范围和依赖，不能替代代码审查或批准缩减已裁决的任务。
- **本地可闭环的工作继续做。** 缺真实 ZCode／Codex 宿主，先用受控宿主、生产调用链和隔离账本验证。缺实体设备截图，先用 `pnpm dev:gallery` 打开 `src/mobile/dev/gallery.html`，以同一宽度、语言、色板、状态与样本对照真实组件和 HTML。Gallery 的夹具不能证明真实出站、权限或系统键盘。没有可比画面的任务仍按运行证据验。仅缺的宿主、系统或设备证据标「未验」，不是停止整项本地工作的理由。
- 记录任务状态、基线／结果 SHA、文件范围、红绿命令和独立结论。分别标「通过」「部分完成」「未做」「未验」或「待裁决」，明确是行为尚未实现还是现有实现缺环境证据。未经对应授权不提交、不推送、不合并、不打 tag、不发版、不改总纲。若发现必须偏离总纲，停止该项交用户裁决。

## 当前状态、切分与依赖

| 工作线 | 状态与续作顺序 |
| --- | --- |
| 保留门 | **C00 保留，后续复验**。不重做 R01，不擅自启用证据不足的通用接力 |
| ZCode 队列 | **C01 重开，独立一批 → C02 未做，继续**。同一 ZCode 状态机串行。C01 本地生产链独立审查与通过后再集成 C02，真实宿主证据单列 |
| Codex 队列 | **C03 未做，继续**。不依赖 C01，可独立准备受控 writer 和隔离库；队列变更整合后全部重跑 C00 |
| 主机、创建和偏好 | **C04 重开 → C05／C06 重开**。保持已正确的稳定 hostId、旧会话排除与有锁合并实现，不重做整轮 |
| 会话状态 | **C07 未做，继续；C08 重开；C09 未做，继续**。可独立准备，有重叠会话所有者或文件时串行集成 |
| 呈现与预览 | **C10–C14 未做，继续**。C10 先提供主题原语。C11 保留 C04／C06 的主机偏好边界、C07 草稿和 C08 设置语义。C12 保留 C09 问答事实。C13 依赖 C04 身份，C14 依赖 C09 折叠稳定；重叠 `SessionDetail.tsx` 的改动串行集成 |
| 交付 | **C15 部分完成**。上一轮门禁和交接保留作历史，在新的最终候选补齐全量门禁、真实宿主、视觉矩阵以及最终 SHA 独立审查 |

## C00 · 固定基线，保留 R01 与通用接力门（R01–R03）

**位置。** `src-tauri/src/inject/queue.rs`、`src-tauri/src/database/dao/inject_queue.rs`、`src-tauri/src/adapter/scan_bus.rs`。保留认领 token 与屏障，不另建账本。登记本批不拟开放的通用来源。

- [ ] 保留上一轮的 57 项绿灯，不重写核心路径。新一批开工和 C01–C03 整合后分别跑 `cargo test --lib reserve_persist_failure_blocks_any_text_write`、`cargo test --lib restart_after_sent_persist_failure_does_not_resend`、`cargo test --lib r02_`、`cargo test --lib r03_`。
- [ ] **通过条件。** 认领失败时停止和正文写出均为 0；正文已写但结算失败并重建同一库后，该动作合计只写一次。A 完成、重复扫描与重启不能跳过 B 的归属直接派 C。没有生产回合证据的来源实际不自动出站，不能用测试正例宣称已开启。保留来源状态和手动入口。

## C01 · ZCode 官方队列不明时禁止插队副作用（R04）

**位置。** `src-tauri/src/services/zcode_control/{projection,command,bridge,relay,codec}.rs`、`local_queue/{service,store,types}.rs`、`src/mobile/ZcodeControlPanel.tsx` 和对应中英文案。保留现有的不完整投影闸和最终 writer 复核。`69f91dc1` 的拒帧登记从编码后的外层找内层信封 ID，生产路径无法据此回收结果；跨 bridge 全局序号欠账也不接受作为已知残留。本项独立交审，不顺带放开自动接力。

- [ ] **写前资格。** 用生产 Bridge／Relay、回环 WebSocket 和隔离库补用例。只有同一连接代际、同一目标、完整队列及处置一致才可继续。最终 stop 还要校验目标回合，最终 send 还要校验可输入及没有新未决交互。覆盖队列缺项、处置歧义、初检后及停止后漂移、队列未变但执行或交互状态变化。都断言真实 stop／send 帧数与原队列状态。
- [ ] **写出事实与结算。** 让 writer 的结果按同一桥、代际和请求身份回到原调用，不能从编码外层猜 ID，也不能把进了发送队列当作已经写出。确证零帧时按实际停止状态保留原队列项和必要屏障，结算本次 stop／send 预留，不白等远端 ACK。确证已写而 ACK 丢失，以及不能确认是否写出，要保留不同的事实和反馈，不落成普通未发送或自动重投。用同一动作 ID 重放校验不新增帧，页面提示与真实 stop／send 结果一致。
- [ ] **序号。** 普通 RPC、守卫 RPC、监听与退订按实际写入顺序共用逐 bridge、逐连接代际的提交规则，不跨桥或换代冲销。测试「守卫拒绝→普通帧→下一守卫帧」、两个 bridge 交错、换代和入队失败，断言已出站帧不因拒绝产生缺口、重复或倒退。明确零写不占号，写出未知时不在原连接上回收该号。独立验证真实宿主是否要求 `seq`／`messageSeq` 连续，不能用假对端代替，但不阻塞上述本地修复。
- [ ] 跑 `cargo test --lib c01_`、`cargo test --lib d23_jump`、`cargo test --lib services::zcode_control` 和 `cargo test --test zcode_control_remote`。有反馈变更再跑 `pnpm test tests/mobile/ZcodeControlPanel.test.tsx`、`pnpm check:i18n`。独立审查覆盖最后一笔生产接线和故障用例，不能止于 `53dbc391` 或只注入一个已结算枚举。
- [ ] **通过条件。** 停止前不满足条件零停零发，已停止后的漂移零发送并如实提示，明确零写留原队位，同动作不会重投，写出未知不冒充零写。正例最多停一次、只发所选一条、其余顺序不变。本地通过后仍单列真实宿主协议及实机行为的状态。

## C02 · ZCode 首次入队绑定宿主前序（T13-Z）

**位置。** `src-tauri/src/services/zcode_control/local_queue/{service,store,types}.rs` 及宿主投影。首次入队时在原账本持久捕获已经运行的宿主回合，缺证据保守阻塞。迁移旧空结果仍未知。

- [ ] C01 本地收口后，用受控宿主和同一隔离库补「宿主 A 先运行 → 首条 B 入队 → 重启 → 首帧 A 不在场且无终态」和 `failed/cancelled/unknown/success` 各路径。实际核对首次入队持久绑定和重启后的出站数，不能先入队再补跑 A 活动帧当正例。运行 `cargo test --lib services::zcode_control`、`cargo test --test zcode_control_remote` 并重跑 C01。真实 ZCode 宿主验证另列，不等待它才实现。
- [ ] **通过条件。** 未知、失败、取消或旧账空结果零自动出站，重启后 B 和原因保留。确证同一 A 成功且可输入时仅派 B 一次，等待 B 自己的回合；旧结果和宿主本地新回合不能替代 A。

## C03 · Codex Desktop 写前可输入、零帧留队与恢复（T12）

**位置。** `src-tauri/src/services/codex_control/{router,queue}.rs`、`src-tauri/src/services/codex_desktop_ipc/{connection,adapter}.rs`、`src-tauri/src/remote/codex_ipc.rs`。最终以同一份新鲜镜像核对实际前序、未决审批／答题、可输入和现有暂停。不要把首写权读取失败当用户撤销或未知投递。

- [ ] 不依赖 C01，可独立用受控 writer、镜像与隔离数据库，沿现有实际写前回调覆盖等写时收到审批、镜像失去实际前序或不可读、首写权 DB 失败、同一中断显式恢复。以实际是否进入写入口和账本状态作判据。跑 `cargo test --lib services::codex_control`、`cargo test --lib services::codex_desktop_ipc`、`cargo test --test codex_control_remote`。真实 Desktop 宿主行为随 C15 另验，不等待它才实现。
- [ ] **通过条件。** 不满足写前条件时零帧，能证明零写的 B 保留原动作和队位而 C 不越队，无法结算时保留阻塞。恢复只针对已核对暂停及其回合，同一迟到结果不重新暂停，也不误清未解屏障。成功正例只派一项，显式发送和既有接管不变。

## C04 · 同地址换主机，快照和动作同证据（R05）

**位置。** `src/mobile/{App,Board}.tsx`、`src/mobile/{api,pairing-epoch}.ts`、`src-tauri/src/remote/{api,server}.rs`。保留只认稳定 `hostId`、`null` 不回退到名称／平台的做法，以及现有新建／恢复后端校验。给 C05、C06、C13 同一份已确认主机的证据。

- [ ] **读取与作用域。** 让 SSE 快照、相关事件和 REST 列表带可信主机身份，在消费前与配对确认对齐，再一并切换会话视图、已选对象和偏好槽位。身份不明或切换未完成的数据不驱动写入。不要等下轮 `/host` 轮询来补救已经接纳的数据。
- [ ] **确认与副作用。** 新建、恢复及本轮已纳入校验的通用发送／插队，请求身份取自动作建立或用户确认时冻结的主机，不在真正发请求时从可变缓存重新推断。后端在起窗、发消息或插队副作用前拒绝缺失或不匹配身份。不给「缺字段」自动授予旧客户端兼容例外。确有旧客户端受影响时，列明可识别范围、入口及影响交裁决，不自行放行或扩改无关端点。
- [ ] 用非空 A／B 会话夹具验证有效凭据不变但底层换机，B 的 SSE／列表先于 `/host`，A 的确认或真实成功回执迟到，以及同机重连。通用 `queueJump` 补实际请求字段和拒绝断言，缺字段不只断言状态码，须断言零副作用。跑 `pnpm test tests/mobile/App.test.tsx tests/mobile/Board.test.tsx tests/mobile/pairHostSwitch.test.tsx tests/mobile/CreateSessionSheet.test.tsx tests/mobile/ArchiveDetail.test.tsx`，另跑 `remote::server` 对应请求测试。
- [ ] **通过条件。** A 的旧动作不在 B 执行，旧回执不更新 B，B 的会话不进入 A 的可写作用域或写 A 偏好槽。正常重新确认 B 后能用，同机重连不丢原有无关状态。

## C05 · 新建归属、目录与后台面板（R08）

**位置。** `src-tauri/src/remote/{api,server}.rs`、`src-tauri/src/inject/create_discover.rs`、`src/mobile/{CreateSessionSheet,Board}.tsx` 与原创建状态账本。按 C04 的目标主机和原 request ID，保留旧会话排除与多候选拒绝，但不把两者当作已证明归属。

- [ ] **归属与结算。** 区分完整空基线、读取失败和不完整基线。后两者不能当作没有旧会话。只有能验证「这次启动的实例 → 实际宿主会话」才认定物化成功。相同首句、同目录、更新较新和唯一候选只作线索，不作绑定。新增故障用例验证持久成功后才发布 `done`，落账失败保留原请求待核对，不先跳转。
- [ ] **目录和面板。** 分开持久化、回传原提交目录和宿主规范化实际目录。前者用于核对原请求，已证实的后者与会话身份用于上板。后台跟踪不持有隐层弹窗的键盘、焦点或自动导航权。关闭释放这些权力，回执只更新原请求，重新打开仍能核对原结果。
- [ ] 补基线读取失败、同目录旧 A 或另一新会话的同首句先出现、已证实实例正例、落账失败、关闭期间 `done`、请求号复用与重开、原路径和规范目录不同的正例。跑 `pnpm test tests/mobile/CreateSessionSheet.test.tsx tests/mobile/create-api.test.ts tests/mobile/Board.test.tsx`、`cargo test --lib create_discover`，并在 `remote::server` 复验请求持久化。双路径契约先用假规范化器验证，Windows 合法 junction 的真实解析和 CLI 归属另列实机证据。
- [ ] **通过条件。** 未证实不写 `done`，不因一次碰巧出现的唯一候选导航。正确归属且已落账才允许进入对应新会话。关闭后 Tab／Escape 不被截获、晚回执不切走当前会话，保留查原请求且不重启、不重送首句。已知拒绝保持原反馈。

## C06 · 看板偏好按操作合并（R09）

**位置。** `src/mobile/board-preferences.ts`、`src/mobile/Board.tsx`。使用 C04 的确认主机域，保留有锁串行合并和隐藏组规则。局域网明文 HTTP 没有 Web Locks，不能以固定最近 32 条替代安全压缩或事务。已有有锁和未过滤字段不重做。

- [ ] **保存契约。** 明确唯一的持久提交点。通过原子事务或能证明旧写者不会覆盖新检查点的合并方案，保留并发独立操作和旧版日志。只有已提交、不会丢失的操作才能裁剪，快照中的已应用 ID 和日志都要有界。追加成功但快照合并失败不能假称已回滚，也不能把未持久操作称为已保存。失败提示与当前主机／配对代际绑定。
- [ ] 用可控存储交错模拟两份旧快照、超过原窗口、旧／新格式 ID 混合、另一页先合并、追加后读取失败、快照不可写及换机后迟到的失败。断言两页结果、刷新复读、快照与日志增长上界，补 `Board` 横幅级测试。跑 `pnpm test tests/mobile/board-preferences.test.ts tests/mobile/Board.test.tsx`，并在同源双标签分别实测有锁及无锁的近同时保存。特定浏览器真实配额的边界可单列未验，不省略本地可控失败。
- [ ] **通过条件。** 甲置顶、乙改密度最终都留存，不因压缩、旧 ID 或慢写者静默丢失。筛走的组顺序保留，各主机偏好与失败提示独立，当前主机确实不可保存时用户看得到。

## C07 · 未决发送与附件归原工作区及动作（R06／R07）

**位置。** `src/mobile/{workspace-state.ts,MessageComposer.tsx,CodexSendRecovery.tsx,ZcodeControlPanel.tsx}`。沿用原提交版本条件清稿。未决动作与附件批次不能只在组件存活期间存在。

- [ ] 复用已有的按版本清稿、按附件 ID 清批次。把目前只在组件内的 Codex 未决核对身份改由会话工作区持有，本地用卸载／重挂的夹具验证。跑 `pnpm test tests/mobile/MessageComposer.test.tsx tests/mobile/SessionDetailCodex.test.tsx tests/mobile/ZcodeControlAttachments.test.tsx tests/mobile/workspace-state.test.ts`，覆盖切会话重挂、自动／手动核对、提交后改回同文案、追加及在途附件。
- [ ] **通过条件。** 不明时切回仍只核对同 ID，不释放原稿普通重投。送达只清原版本和实际提交批次，新稿、后来和在途附件不动。同文不同版本不误清。

## C08 · 会话选项写入与回读归同一操作（R10）

**位置。** `src/mobile/{session-option-operations.ts,useZcodeControl.ts,SessionOptions.tsx,ModeBar.tsx,ZcodeControlPanel.tsx}`。上一轮的 GET 只进了通用终端切档，不能代替真实 ZCode `kind: "selection"` 写入口的权威回读。保留现有共享在途写门，不用官方队列的可用性判断设置是否确认。

- [ ] **写前。** 由同一会话／操作所有者获取可信生效组合，在实际 ZCode `selection` POST 前只合并本次编辑字段。读取失败或用户编辑的目标字段已发生冲突时不发旧组合，提示待核对。通用终端的读失败也不能拿旧值冒充权威，分步 Apply 不继续发送缺乏新鲜前提的后续写。用测试断言实际 `kind: "selection"` 载荷，不用终端权限路由替代。
- [ ] **写后。** 会话级所有者持有写后核对，直到按原动作 ID 收口。组件切走再挂载只订阅可信结果，旧 GET 不落地为新提交基线。同文案的两次成功各有且只有一次有效回读，不能以「有两个不同 ID」代替验证回读次数。设置和官方队列分开，后者未知不降格前者已确认的回执。
- [ ] 跑 `pnpm test tests/mobile/ModeBar.test.tsx tests/mobile/SessionOptions.test.tsx tests/mobile/ZcodeModeControl.test.tsx tests/mobile/ZcodeControlPanel.test.tsx tests/mobile/zcodeControlHook.test.tsx`，控制 M0→M1 后只改强度、重挂旧 GET、迟到回执、权威读失败、两个相同成功提示、队列未知时间序列。
- [ ] **通过条件。** 旧入口在途或新写仍缺可信组合时，第二次不发送旧组合。晚来的 M0 不覆盖已确认 M1，也不随只改强度写回。每个成功动作只有一次有效回读，队列未知时设置仍可如实确认且队列动作门不放宽。

## C09 · 待处理卡、屏读纠偏和折叠定位（设计 §3、§5）

**位置。** `src/mobile/{SessionDetail,QuestionCard,TurnActivityGroup}.tsx` 与 `message-fold.ts`。完整待处理事实与唯一表单挂载点分开；校验快照对位再修改本地。C14 复用这里的过程行为，不改它。

- [ ] 先用本地状态和 DOM 夹具修行为，不等视觉环境。跑 `pnpm test tests/mobile/QuestionCard.test.tsx tests/mobile/SessionDetailCodex.test.tsx tests/mobile/TurnActivityGroup.test.tsx tests/mobile/message-fold.test.ts`。覆盖贴底、读历史、折叠及切栏时待审批／题卡到达；无快照、异题与确证空答案；目标折叠时先展开再定位。终端屏读的真实输入另外验证。
- [ ] **通过条件。** 画面常有进入待处理项的入口，仅一份可执行表单，过程快捷键不隐藏审批、问题和最终回复。无快照、异题不擦答案，只有确证该题真实为空才清。定位先揭示所属过程再滚动到实际目标。涉及终端取证遵从项目的 Windows 探测技能。

## C10 · 输入与可点击区域的主题语义（设计 §6）

**位置。** `src/mobile/mobile.css` 与现有主题／共享组件，`src/mobile/{MessageComposer,ZcodeControlPanel,SessionOptions,QuestionChoiceRow}.tsx`。先把阅读底、输入面、交互面、选中面分开，再让 C11／C12 消费。不能靠某个工具的特设白色覆盖。

- [ ] 启动 `pnpm dev:gallery`，用真实组件样板固定同份浅深数据，检查未聚焦、聚焦、禁用、选中、错误，包含输入框、附件入口、选项摘要、问答选择和自由文本。跑 `pnpm test tests/mobile/MessageComposer.test.tsx tests/mobile/SessionOptions.test.tsx tests/mobile/QuestionCard.test.tsx`。本地视觉与交互先验，设备级焦点、软键盘和 PWA 状态由 C15 补证。
- [ ] **通过条件。** 未聚焦也看得出输入边界，浅色白底、深色对比实底，不用鼠标悬停才显边。边界与相邻底面至少 `3:1`，普通文字至少 `4.5:1`。焦点有环不跳版，`320／360／390 CSS px` 或软键盘时不裁边。短链和过程行不被改成厚重卡片。

## C11 · 看板、对话顶栏与 Composer 单入口（设计 §1、§2）

**位置。** `src/mobile/{App,Board,SessionDetail,RemoteSettings,MessageComposer,ZcodeControlPanel,SessionOptions,ComposerPrimaryAction}.tsx` 及浏览器偏好代码。共享组件优先，旧入口在等价接管后移除。不新增宿主设置能力。

- [ ] 看板合并品牌／按钮行，对话一行分栏、批量折叠、`⋯`。接默认开启、按配对主机隔离的浏览器附件偏好，挪原说明，去问号。仅支持时展示 `＋`，关闭也拦新增粘贴／拖放，不动原附件批次。跑 `pnpm test tests/mobile/RemoteUiReworkAcceptance.test.tsx tests/mobile/Board.test.tsx tests/mobile/MessageComposer.test.tsx tests/mobile/ZcodeControlPanel.test.tsx tests/mobile/SessionOptions.test.tsx`。
- [ ] **通过条件。** `320／360／390 CSS px` 无横向溢出，新建／历史／齿轮直达，两排筛选同高且完整卡保留字段。分栏和过程是两个直达快捷键，`⋯` 只装低频项。输入底 `＋／摘要／发送或停止` 同行无重复；空闲空稿零出站、空闲有稿发送、运行空稿仅停止当前回合、运行有稿仅入队，不靠样稿证明动作。保留六态及可用空间门槛、旋转、附件生命周期和草稿。

## C12 · 同题同卡与长题 Sheet（设计 §3）

**位置。** `src/mobile/{InteractiveCard,QuestionChoiceRow,QuestionNavigation,QuestionCard,ZcodePendingCard}.tsx`、`src/mobile/dev/RemoteUiGallery.tsx`。把现有适配流程接同一批真实 React 导出，不统一协议字段或伪造工具能力。

- [ ] 跑 `pnpm test tests/mobile/QuestionCard.test.tsx tests/mobile/AsyncQuestionCard.test.tsx tests/mobile/ZcodePendingCard.test.tsx tests/mobile/RemoteUiReworkAcceptance.test.tsx`。用同题在 OpenCode、ZCode 场景复验单选、多选、自由字、只读和回执失败，长题限高、回焦、关后再开。
- [ ] **通过条件。** 同题同状态同皮肤使用相同卡头、选项、底部布局与反馈。短题可直接作答，不显示无意义页码；长题可发现，题身滚动而底部动作不遮焦点。支持整组才提供整组，只能逐题时遵从来源回执，取消不提交不丢答案。不能引入第二可执行表单。

## C13 · 正文蓝色下划线与授权文件预览（设计 §7）

**位置。** `src/mobile/{message-render.tsx,artifact-links.ts,SessionDetail.tsx,FilePanel.tsx,FilePreview.tsx,ArchiveDetail.tsx}`，后端既有文件端点在 `src-tauri/src/remote/{api,files}.rs`。冻结基线中 `linkifyMarkdownSegments`／`remarkFileLinks` 明确跳过已有 Markdown `link`／`linkReference`，但裸路径能进入 `SessionDetail.openFile`。本轮修的是有标题的本地文档链接接到同一路径，并与「定位最近引用」共用目标识别。消费 C04 的发起主机／会话，不把宿主绝对路径直接当移动端导航地址。

- [ ] 普通实时与原生 Codex 各补一条「链接标题不等于文件路径」。通过现有 `/session-files` 发现线索并复用 `GET /m/api/v1/file` 的 D22 权限。文件表不作授权名单，不新增项目目录限制。明确相对基准与是否能对应当前会话，锚点不传作文件路径；补中文／空格、相对与绝对文件、同名不同目录、缺失／拒绝／歧义、普通外链与页内锚点、请求中换会话或主机。未点击时不因渲染链接主动读取。纯归档会话如果现有端点没有会话上下文，诚实显示不可预览，不扩大纯历史读取契约。
- [ ] 跑 `pnpm test tests/mobile/message-render.test.tsx tests/mobile/SessionDetailArtifacts.test.tsx tests/mobile/SessionDetail.test.tsx tests/mobile/FilePanel.test.tsx tests/mobile/FilePreview.test.tsx tests/mobile/ArchiveDetail.test.tsx`，若改后端补既有文件端点测试。以配对浏览器点击和授权读取日志验：打开的是宿主原文件，不是移动端本地 URL 或同名另一个文件。
- [ ] **通过条件。** 蓝色＋下划线常驻，不以加粗代替；键盘可达。手机开丙单栏，桌面可用时复用并排预览，返回保留消息位置、草稿和原折叠态。不可定位时如实提示而非假跳转；缺失或未授权不读，外链仍走既有策略，归档不触发会话恢复。

## C14 · 单行工具摘要与结构化参数（设计 §8）

**位置。** `src/mobile/{message-render.tsx,message-fold.ts,TurnActivityGroup.tsx,SessionDetail.tsx,ArchiveDetail.tsx,CopyableTextBlock.tsx}`。提取共用的工具摘要及详情投影。普通、原生 Codex、降级和只读历史都用同一份呈现，工具事实与原始字符串不变。

- [ ] 锁定样例：`Skill` 的 `skill=frontend-design` →「技能 frontend-design」，有 `description` 的 `Agent` →「子 Agent · Architect　复核设计与修复的边界」。未知工具优先已允许显示的有意义文字，缺证据仅动作名。不要把整段命令、原始参数或未公开内容带入收起摘要。
- [ ] 已有 `toolArgs` 按原参数渲染，归档单测提供分开的 `content` 和 `toolArgs`。合法且尺寸合适的 JSON 两空格缩进，长值局部换行，「复制原文」直接用已授权可显示的原串。普通文本、非法／超长／截断 JSON 如实降级，已有 Markdown 计划卡不改。原生 Codex 部分项只有摘要，保持原有结构化命令详情、限长与脱敏。缺通用参数时不从输出猜，不为拉齐 UI 新开原始投影契约。跑 `pnpm test tests/mobile/message-render.test.tsx tests/mobile/message-fold.test.ts tests/mobile/SessionDetail.test.tsx tests/mobile/TurnActivityGroup.test.tsx tests/mobile/ArchiveDetail.test.tsx`。
- [ ] **通过条件。** `320 CSS px` 下收起只占一行，摘要截断且角色仍能读，展开参数不撑宽会话。复制与已授权可显示的原始文本逐字相同，不复制格式器插入的换行。C09 的揭示定位、未决项可达性、已有开合和降级证据继续通过。

## C15 · 组合回归、真机与审阅交接（T17）

- [ ] 锁定实际最终 SHA。根目录跑 `pnpm check && pnpm test && pnpm build:mobile`；在 `src-tauri/` 跑 `cargo fmt --check`、`cargo check`、`cargo clippy -- -D warnings`、`cargo test --features marker-helper -j 2`。上一轮的 Rust `--lib` 全绿不代替带 `marker-helper` 的全量测试。触及 Windows 的按 `.github/workflows/ci.yml` 跑 `x86_64-pc-windows-gnu --all-targets --features marker-helper` 的 check／Clippy，交叉通过不算真机。
- [ ] 按 C00–C14 回跑必要定向证据。受控宿主加隔离账本，核对 ZCode 停止前后漂移、零写回执、桥序号与首入队，Codex 写前等待与零帧留队，实际回合接力、同地址换主机、新建归属、两标签近同时保存、真实文件预览及实际输入。真实宿主的回合、出站与回执另取证。Windows 屏读、合法目录别名、手机 PWA、软键盘或宿主证据缺失时，注明具体哪条未验，不替本地已完成的验证降级，也不标最终通过。
- [ ] 对照浅深及 `320／360／390 CSS px`、桌面分栏、竖横屏、触屏与键盘焦点，逐项检查近邻状态。分别保存 HTML 与真实组件的本地对照、实机截图和行为证据。样稿差异必须修真实实现或交裁决，不改样稿制造通过。没有证明外层折叠条件的来源，继续逐工具呈现。
- [ ] 派未参与实现的 reviewer 对最终代码 SHA 做完整复审。若最后一笔变更未被审查，补齐差异和受影响任务，不能沿用较早 SHA 的结论。回交原设计会话每项状态、起止 SHA、变更、回归命令与可复查证据、独立审查、各来源开关与实机缺口。**只有真实实现和相关证据都满足，才标该项通过。** 执行者交付不等于最终验收。
