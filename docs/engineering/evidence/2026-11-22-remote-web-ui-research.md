# 兔维斯远程 Web 界面与信息层级调研

调研日期 2026-11-22。兔维斯基线为 GitHub `main` 的 `c4d8bf9b478dd16ec528230b3fd54cad3eed26ff`，项目版本为 `0.6.7`。范围是兔维斯原生远程 Web 工作区，包含手机、平板和电脑浏览器访问。截图、公开文档、源码分别提供界面观测、产品口径和对应版本的实现证据。下文的交互规则用于讨论，待需求确认后进入 spec。

## 1. 截图、竞品和现有实现

### 本轮已确认的需求

| 主题 | 已确认行为 |
| --- | --- |
| 回复完成 | 执行过程已收起时保持收起。最终回复直接显示，上方有一条可展开的「已工作」摘要，点开后再按工具逐条查看细节 |
| 远程入口 | 每次正常开启远程端，首页默认只显示甲，即整个会话看板。选中会话后进入会话工作区 |
| 分栏入口 | 所有分栏按钮放在同一处显眼的控件组。支持甲、乙、丙、甲乙、乙丙、甲乙丙六种组合。丙始终依托当前会话，可以独立显示，也可以和乙一起显示。单栏视图里也能找到同一组按钮 |
| 自动分栏 | 进入已选会话的工作区后，没有手动调整时按可用宽度自动选择栏位。从三栏缩窄时，按「甲乙丙 → 乙丙 → 乙」退让。先收会话看板，再收文件或子代理，当前对话保留。`21:9` 到 `6:19` 描述的是使用场景，具体阈值待验证 |
| 手动布局的有效期 | 同一次远程页面打开期间，外层可用宽度仍处于同一个自动档位时，保留手动布局。外层可用宽度跨过自动分栏阈值时，由新档位的自动布局接管。手动开合栏位不改变宽度所在档位 |
| 独立设置 | 首批以现有功能为主，收纳声音开关、文字大小、白天／夜间模式。新建会话与历史会话继续放在看板顶部 |
| 会话看板 | 顶部可切「按时间／按项目」。项目模式可拖动整个项目组排序。设独立的会话置顶区，优先于两种常规排列 |

### 初始五张附件

| 附件 | 可直接观察 | 对兔维斯的参考价值 |
| --- | --- | --- |
| 图 1 · ZCode 远程控制 | 左侧任务列表、中间对话、右侧 Markdown 文件。中间从长用户消息到最终回复之间有一条「已工作 27 分 53 秒」。输入区上方另有进度、文件变更和子代理摘要 | 用同色系表面区分任务列表、对话区、预览。把过程摘要放进时间线，把当前进度放在输入区附近。截图记录的是一帧，运行中默认态和结束瞬间的变化需要独立证据 |
| 图 2 · Codex 桌面端 | 暗色三栏，列表选中态与背景有明度差。对话中有标作「纯文本」的等宽块和复制操作，右侧是 Markdown 文件预览 | 将正文、可复制文本与阅读中的文件分别按阅读目的排版。深色模式也可以用相近的明度区分层级 |
| 图 3 · ZCode 设置 | 整个工作区切换成设置视图，左侧有「返回工作区」和分类，右侧是当前设置页 | 把设置作为独立导航层。在小屏可沿用单页返回，在宽屏可在设置层内部拆成分类和内容 |
| 图 4 · 兔维斯远程对话 | 对话和文件并排，能看到「过程展开」、预览布局切换、操作卡相关入口、发送限制与断连提示 | 已有对话和详情分栏入口。研究首先核对当前过程分组，再决定怎样演进。等待用户操作、失败与断连提示具有独立可见性需求 |
| 图 5 · 兔维斯远程看板 | `v0.6.4` 的单列会话卡，顶部有新建、历史、声音、主题和语言入口。卡片已有工具图标、左侧色条和状态标记 | 手机保留易扫读的看板。桌面窄侧栏可以采用更紧凑的会话行，沿用工具识别、项目名和状态 |

追加的两张 ZCode 看板图中，时间视图有「今天／昨天」段落，项目视图在项目组上方有单独「已置顶」区。截图可以确认这两种呈现。当前讨论已确认兔维斯的切换入口和置顶优先级，是否也按日分段、是否展示没有会话的项目仍可单独决定。

### ZCode 的公开实现

智谱官方仓库 `zai-org/ZCode` 以 Apache-2.0 公开了 CLI、共享界面、桌面端与 Web 端的代码。以下折叠判断固定在 `v3.18.2` 的公开同步提交 `fec9759`。云端中继服务和站点部署未见于该仓库，附件也没有可核对的构建号。图 1 的工作段机制有直接源码证据，三栏和底部三个并列状态摘要属于附件观察，公开版本中只找到对应的界面分件。 [官方仓库](https://github.com/zai-org/ZCode) · [v3.18.2 发布页](https://github.com/zai-org/ZCode/releases/tag/v3.18.2) · [远控架构](https://github.com/zai-org/ZCode/blob/fec975905a2abd4c07e35c40d51fa097a2258ec9/docs/web-remote-control/web-remote-control-architecture.md)

| 环节 | v3.18.2 的实现 |
| --- | --- |
| 找边界 | 协议回合头含开始／结束时间、`activeMs`、可选 `workSegments`。CLI 收到已接纳的引导消息可开启新工作段，用触发消息身份关联。正常结束时补齐最后一个未结束的工作段。一个回合因此可有多个执行段。 [协议字段](https://github.com/zai-org/ZCode/blob/fec975905a2abd4c07e35c40d51fa097a2258ec9/packages/shared/src/zcode-protocol-v4/rows.ts#L57-L116) · [投影逻辑](https://github.com/zai-org/ZCode/blob/fec975905a2abd4c07e35c40d51fa097a2258ec9/apps/zcode-cli/packages/bootstrap/src/zcode-protocol-v4/product-projection.ts#L6123-L6157) |
| 挑内容 | 每个工作段的最后正文和轮尾边界项留在折叠外。更早的部分可包含工具、子代理、思考和较早助手正文，固定展示的插件 UI 行留在外面。该实现会收起部分中途正文，单靠类型无法证明早期规划或正常交流永远留在外面。 [分段与过滤](https://github.com/zai-org/ZCode/blob/fec975905a2abd4c07e35c40d51fa097a2258ec9/packages/ui/src/v4/conversationTurnWorkSegments.ts#L156-L250) |
| 更新展开态 | 回合运行中外层过程保持展开，当前计时放在底部。成功终态且有最终正文时，默认收成「已工作 N 分 N 秒」或「已处理」。中断、失败等情况可默认展开。有活动时长优先用它，已结束的历史时长不会随当前时间增长。 [回合渲染](https://github.com/zai-org/ZCode/blob/fec975905a2abd4c07e35c40d51fa097a2258ec9/packages/ui/src/v4/ConversationTurnGroup.tsx#L675-L745) · [异常展开](https://github.com/zai-org/ZCode/blob/fec975905a2abd4c07e35c40d51fa097a2258ec9/packages/ui/src/v4/conversationTurnRenderUnits.ts#L195-L203) · [时长计算](https://github.com/zai-org/ZCode/blob/fec975905a2abd4c07e35c40d51fa097a2258ec9/packages/ui/src/v4/conversationTurnWorkSegments.ts#L52-L67) |
| 做两层入口 | 外层按执行段收纳历史，内层对连续的工具或思考摘要再分组。运行中插话的桌面 E2E 检查了多段、相邻引导合并及冷恢复顺序。这里核对了测试源码，附件远程端的具体构建与真机行为仍待复验。 [组内摘要](https://github.com/zai-org/ZCode/blob/fec975905a2abd4c07e35c40d51fa097a2258ec9/packages/ui/src/ToolCallBlocks/ToolSummaryRow.tsx#L261-L387) · [执行段 E2E](https://github.com/zai-org/ZCode/blob/fec975905a2abd4c07e35c40d51fa097a2258ec9/packages/desktop/test/e2e/conversation-session/execution/conversation-session-running-guide-steer.test.ts#L222-L369) |
| 小屏与设置 | 手机远控外壳在任务首页和对话之间切换，宽窄屏复用任务侧栏组件。右侧 Preview Pane 能预览工作区文件或链接，手机端可用覆盖层承载。图 3 的「返回工作区」是设置页明确的返回动作。 [手机外壳](https://github.com/zai-org/ZCode/blob/fec975905a2abd4c07e35c40d51fa097a2258ec9/packages/ui/src/WebRemoteControlMobileShell.tsx#L59-L105) · [宽屏任务列表](https://github.com/zai-org/ZCode/blob/fec975905a2abd4c07e35c40d51fa097a2258ec9/docs/web-remote-control/wide-screen-task-list.md) · [右侧预览](https://github.com/zai-org/ZCode/blob/fec975905a2abd4c07e35c40d51fa097a2258ec9/docs/ui/preview-pane.md) · [设置返回](https://github.com/zai-org/ZCode/blob/fec975905a2abd4c07e35c40d51fa097a2258ec9/packages/ui/src/SettingsPage.tsx#L1520-L1560) |

**桌面自动缩窄。** `WorkspaceShellLayout` 监听窗口 `resize`，等 `300ms` 再测量对话栏实际宽度。对话栏不足 `480px` 时先收丙，等布局重算后复测，对话栏仍不足 `360px` 时才收甲。因此三栏都开时，收缩顺序是甲乙丙 → 甲乙 → 乙。阈值作用于对话栏，不是窗口宽度或宽高比。代码刻意避开对话容器的尺寸监听，避免用户刚手动打开侧栏又被自动关掉。此处理器没有放宽后的反向自动打开逻辑。左侧栏的拖拽宽度另存浏览器，远控手机外壳使用独立的 `max-width: 767px` 门槛。 [阈值](https://github.com/zai-org/ZCode/blob/fec975905a2abd4c07e35c40d51fa097a2258ec9/packages/ui/src/app-shell/WorkspaceShellLayout.tsx#L139-L160) · [桌面窗口缩放](https://github.com/zai-org/ZCode/blob/fec975905a2abd4c07e35c40d51fa097a2258ec9/packages/ui/src/app-shell/WorkspaceShellLayout.tsx#L896-L970) · [侧栏宽度与保存](https://github.com/zai-org/ZCode/blob/fec975905a2abd4c07e35c40d51fa097a2258ec9/packages/ui/src/app-shell/WorkspaceShellLayout.tsx#L194-L251) · [手机视口监听](https://github.com/zai-org/ZCode/blob/fec975905a2abd4c07e35c40d51fa097a2258ec9/packages/ui/src/app-shell/WorkspaceShellLayout.tsx#L1173-L1197)

**任务看板。** 「按项目」使用全局置顶区，项目组内保有运行优先。「最近更新」把未归档的会话（含已置顶）一起按 `updatedAt`、`createdAt`、`taskId` 稳定倒序，日期标题只是显示分组。项目组拖拽把临时位移和提交后的组序分开，组序、视图与折叠偏好在浏览器保存，已提交的会话置顶状态来自 Host 任务树。兔维斯已确认置顶区优先于两种常规排序，这一点按兔维斯的要求处理。 [排序与拖拽规则](https://github.com/zai-org/ZCode/blob/fec975905a2abd4c07e35c40d51fa097a2258ec9/packages/ui/src/project-sidebar/CONTRACT.md#L59-L77) · [置顶状态归属](https://github.com/zai-org/ZCode/blob/fec975905a2abd4c07e35c40d51fa097a2258ec9/packages/ui/src/project-sidebar/CONTRACT.md#L43-L45) · [浏览器偏好](https://github.com/zai-org/ZCode/blob/fec975905a2abd4c07e35c40d51fa097a2258ec9/packages/ui/src/project-sidebar/useProjectSidebarPreferences.ts#L14-L63) · [项目排序调用](https://github.com/zai-org/ZCode/blob/fec975905a2abd4c07e35c40d51fa097a2258ec9/packages/ui/src/project-sidebar/ProjectSections.tsx#L53-L57)

旧的 ZCode 同步基线 `3c5b2276` 也有过程折叠，运行中标题和展开逻辑与 v3.18.2 有差异。另复核到旧固定提交含 `NOTICE.md`，与兔维斯早期接入记录的文件结论不同。若后续移植代码，按实际取用提交的许可证与声明评估。 [旧版折叠](https://github.com/zai-org/ZCode/blob/3c5b227649371507ddc4eb46ac5133afe6db1cab/packages/ui/src/v4/ConversationTurnGroup.tsx#L634-L876) · [旧提交 NOTICE](https://github.com/zai-org/ZCode/blob/3c5b227649371507ddc4eb46ac5133afe6db1cab/NOTICE.md) · [兔维斯历史记录](../decisions/2026-10-24-zcode-official-bridge-contract.md)

### Codex 与 Claude Code 桌面端

- **Codex 桌面端。** 官方外观设置可调整基础主题、强调色、背景、前景、UI 字体和代码字体，还可分享自定义主题。快捷键文档列出侧栏开关和全视图、分屏、隐藏标签布局切换，文件预览文档说明可在聊天旁看文件。图 2 的纯文本块、复制按钮和暗色层次可直接从附件观察。桌面前端源码未见于公开仓库，公开文档也没有给桌面分栏断点。 [外观设置](https://learn.chatgpt.com/docs/reference/settings#appearance) · [布局命令](https://learn.chatgpt.com/docs/reference/commands) · [文件预览](https://learn.chatgpt.com/docs/artifacts-viewer) · [开源组件](https://learn.chatgpt.com/docs/open-source)
- **Claude Code 桌面端。** 官方说明会话详情栏在聊天区足够宽时出现，计划、文件、任务和子代理可开成面板，面板可拖动重排、调整宽度。Normal 与 Thinking 视图将工具调用收成摘要，Verbose 展开个别动作。设置从 `Settings > Code` 进入。改色有官方 mods 机制，常规桌面设置的字体选项与具体宽度断点在查阅的文档中未说明。 [桌面端文档](https://code.claude.com/docs/en/desktop) · [桌面改色](https://code.claude.com/docs/en/plugins/mods/interface#change-the-colors-of-the-desktop-app)
- **Codex 的公开数据模型。** App Server 分别发送 `turn/started`、`turn/completed` 和 `item/*`，可区分完成、中止与失败。`turn/plan/updated` 的分步进度清单与 Plan 模式的 `plan` 文本 item 是两套载荷。兔维斯可以分别考虑摘要里的任务数与正文中的可复制计划。这里的证据只覆盖公开协议与实现测试。 [App Server 事件](https://learn.chatgpt.com/docs/app-server#turn-events) · [固定版本的计划类型](https://github.com/openai/codex/blob/357fe240c91563c1e6c9690bb27a2e609282d615/codex-rs/app-server-protocol/src/protocol/v2/turn.rs#L643-L665) · [固定版本的计划正文测试](https://github.com/openai/codex/blob/357fe240c91563c1e6c9690bb27a2e609282d615/codex-rs/app-server/tests/suite/v2/plan_item.rs)

### Happy、HAPI 和 DSH 的跨设备策略

| 产品与固定基线 | 栏位和导航条件 | 文件、子代理与设置 |
| --- | --- | --- |
| Happy Coder · 原生端 `42d90b4c` | iOS 同时检查至少 `768 pt`、regular width 和能显示首页，形成会话侧栏＋主区。Android 从 `840 dp` expanded 宽度类开始并排。两端都将宽度作为分栏依据，键盘缩短可用高度时可保持侧栏。iOS 的导航映射将手机的单栈转成侧栏和主区，并保留当前页。 [iOS 分栏](https://github.com/slopus/happy/blob/42d90b4c786b3bcff6111b363ff8fe3fbc42b4f2/packages/happy-ios/Sources/HappyLayout/Tablet/SplitRules.swift) · [Android 宽度类](https://github.com/slopus/happy/blob/42d90b4c786b3bcff6111b363ff8fe3fbc42b4f2/packages/happy-android/app/src/main/kotlin/com/slopus/happy/ui/layout/WindowLayout.kt#L64-L94) | iOS 从会话详情行进入改动和文件页。Android 消息流内有子代理任务行及「Worked」工作段折叠标题。当前公开客户端实现参考原生目录，仓库旧 Expo 布局文档只作历史参考。 [会话入口](https://github.com/slopus/happy/blob/42d90b4c786b3bcff6111b363ff8fe3fbc42b4f2/packages/happy-ios/Sources/HappyUI/Screens/SessionInfoScreen.swift#L569-L574) · [Android 子代理卡](https://github.com/slopus/happy/blob/42d90b4c786b3bcff6111b363ff8fe3fbc42b4f2/packages/happy-android/app/src/main/kotlin/com/slopus/happy/ui/chat/TaskToolViews.kt#L61-L90) · [工作段标题](https://github.com/slopus/happy/blob/42d90b4c786b3bcff6111b363ff8fe3fbc42b4f2/packages/happy-android/app/src/main/kotlin/com/slopus/happy/ui/chat/AgentWorkGroupHeader.kt#L45-L110) |
| HAPI · Web `201042a6` | `920` CSS px 起列表与对话并排，窄屏跟随当前路由显示列表或对话。侧栏宽度独立保存，渲染时为对话预留至少 `420` CSS px 和分隔条。可用 `?sidebar=hidden` 进入独立对话视图。 [断点](https://github.com/tiann/hapi/blob/201042a67a9086d75b2efd3bb9bcd6ee0758f633/web/tailwind.config.ts#L5-L14) · [消息路由](https://github.com/tiann/hapi/blob/201042a67a9086d75b2efd3bb9bcd6ee0758f633/web/src/router.tsx#L304) · [侧栏宽度](https://github.com/tiann/hapi/blob/201042a67a9086d75b2efd3bb9bcd6ee0758f633/web/src/index.css#L600-L608) · [侧栏导航](https://github.com/tiann/hapi/blob/201042a67a9086d75b2efd3bb9bcd6ee0758f633/web/src/lib/sessionNavigation.ts#L10-L24) | 文件树、单文件和终端走会话下路由，子代理消息可并成一张任务卡。设置层窄屏是返回和单列，宽屏自身分导航与内容。PWA 使用 standalone、屏幕安全区和提示式更新。 [设置布局](https://github.com/tiann/hapi/blob/201042a67a9086d75b2efd3bb9bcd6ee0758f633/web/src/routes/settings/layout.tsx#L31-L47) · [工具分组](https://github.com/tiann/hapi/blob/201042a67a9086d75b2efd3bb9bcd6ee0758f633/web/src/components/ToolCard/ToolGroupCard.tsx) · [PWA 配置](https://github.com/tiann/hapi/blob/201042a67a9086d75b2efd3bb9bcd6ee0758f633/web/vite.config.ts#L110-L132) |
| DSH 官方 WebUI · `d98f5d68` | `ResizeObserver` 测应用框架自身，三栏计算为中间对话保留 `400px`，收窄时先压缩或移除右栏轨道。左栏在 `1024px` 以下可折成图标轨，`768px` 以下变抽屉。右栏窄时可全屏覆盖，手动模式偏好与自动全屏条件分开。 [三栏宽度](https://github.com/deepseek-ai/deepseek-harness/blob/d98f5d68519215da48f3002da2cb9c9d2068d81d/packages/client/ui-layout/src/client/columns.ts) · [容器测量](https://github.com/deepseek-ai/deepseek-harness/blob/d98f5d68519215da48f3002da2cb9c9d2068d81d/packages/client/ui-layout/src/client/AppFrame.tsx#L143-L157) · [右栏全屏](https://github.com/deepseek-ai/deepseek-harness/blob/d98f5d68519215da48f3002da2cb9c9d2068d81d/packages/client/ui-sidebar-right/src/client/shell/SidebarRight.tsx#L404-L411) | 文件与子代理是右栏不同内容，右栏视图有会话归属。设置从左栏槽位进入。官方 Web 有 standalone manifest，核对的外壳未见 `viewport-fit=cover`。 [文件面板](https://github.com/deepseek-ai/deepseek-harness/blob/d98f5d68519215da48f3002da2cb9c9d2068d81d/packages/client/ui-sidebar-files/src/client/definition.tsx#L15-L30) · [子代理视图](https://github.com/deepseek-ai/deepseek-harness/blob/d98f5d68519215da48f3002da2cb9c9d2068d81d/packages/client/ui-subagent/src/client/sidebar-chat/index.tsx) · [Web 入口](https://github.com/deepseek-ai/deepseek-harness/blob/d98f5d68519215da48f3002da2cb9c9d2068d81d/apps/web/index.html) |
| DSH 历史手机远控适配层 · `e71905ec` | 竖屏、粗指针与小于 `1100px` 三个条件共同触发触屏适配，也可显式切回桌面样式。它叠加触区、安全区与底部操作面板样式。该包 README 已标记弃用。 [移动适配](https://github.com/zhu1090093659/dsh-web/blob/e71905ece50619865388c1fc7d651e8f61ee9f17/packages/dsh-remote-web-ui/src/client/mobile-adapt.ts#L104-L110) · [上游状态](https://github.com/zhu1090093659/dsh-web/blob/e71905ece50619865388c1fc7d651e8f61ee9f17/packages/dsh-remote-web-ui/README.md) | 这份适配层可参考触屏密度和安全区处理。分栏宽度与右栏生命周期以官方 WebUI 为代码参照。 |

这几种实现可组合成三个设计原则。会话选中对象可以独立于布局切换。用户拖拽的宽度偏好可以独立于当前窗口实际渲染宽度。详情内容可在窄屏切换到独立全屏并保留归属。各家的具体断点与客户端、主区最小宽度和控件密度有关，兔维斯需要按自己的输入区、审批卡和文件过滤控件校验。

### 兔维斯当前实现

| 观察面 | `c4d8bf9b` 的代码证据 |
| --- | --- |
| 进入与返回 | 看板与会话按 `App` 内的选中状态切换。看板隐藏时保持挂载，返回可保留列表位置；文件、子代理是会话内部的预览状态。工作区目前最多同时渲染对话与预览两栏。 [App 导航](../../../src/mobile/App.tsx#L29-L99) · [详情预览状态](../../../src/mobile/SessionDetail.tsx#L150-L175) |
| 现有自适应 | `(min-aspect-ratio: 6/5)` 命中即横屏，进会话默认对话＋文件列表。竖屏默认纯对话，主动开预览时 `768px` 起走左右分屏，窄屏全屏。另有上下分屏和关闭。方向变化会重置预览布局，当前全屏态豁免。 [方向判据](../../../src/mobile/viewport.ts#L15-L29) · [预览选择](../../../src/mobile/SessionDetail.tsx#L1311-L1346) · [方向变化](../../../src/mobile/SessionDetail.tsx#L1584-L1600) |
| 当前外观入口 | 看板有声音、日夜、语言入口，详情有缩放与过程开关。浏览器保存本地日夜偏好并有桌面外观镜像；皮肤、字体、圆角、品牌点缀来自桌面下发。预览开合、分屏比例和当前文件选择是页面状态。 [看板](../../../src/mobile/Board.tsx#L711-L767) · [远程端主题](../../../src/mobile/theme.ts#L68-L148) · [桌面外观配置](../../../src/components/settings/RemoteAppearanceSection.tsx#L163-L185) |
| 通用消息折叠 | `thinking`、`tool-call`、`tool-result` 各自可折叠。书签条的「过程展开／折叠」批量改变逐条状态。会话 `idle` 或 `finished` 时进入总结模式，仅最后一条普通助手回复默认展开，用户消息和计划卡保持展开。现有规则未给每个回合单独设置外层。 [过程类型](../../../src/mobile/message-fold.ts#L9-L11) · [逐条折叠](../../../src/mobile/SessionDetail.tsx#L1268-L1308) · [批量开关](../../../src/mobile/SessionDetail.tsx#L1771-L1865) |
| 通用消息身份 | 身份为返回页内的 `seq`，通用消息没有 `turnId`。加载更早时扩展尾窗，后端会重排 `seq`，按旧 `seq` 存的手动展开状态可能指向另一条消息。外层分组如果要在翻页中稳定，其状态键需要另有稳定依据。 [消息字段](../../../src-tauri/src/remote/content.rs#L31-L50) · [尾窗截取](../../../src-tauri/src/remote/content.rs#L361-L371) |
| Codex 桌面投影 | 投影消息有稳定 `id` 与可选 `turnId`，当前时间线按顺序逐条呈现。投影启用时通用时间线隐藏，书签条过程按钮仍从通用消息计算。若此时后台也取到了可折叠通用消息，源码显示按钮可能出现但不改变当前投影视图，仍需真机确认。 [投影字段](../../../src-tauri/src/services/codex_desktop_ipc/types.rs#L767-L794) · [投影与通用显示门](../../../src/mobile/SessionDetail.tsx#L2317-L2520) · [过程按钮来源](../../../src/mobile/SessionDetail.tsx#L1844-L1865) |
| 实时更新与特殊内容 | 通用详情按可见性轮询，Codex 投影单走 SSE 与 GET 降级。审批和问答主要在单独操作区，已存在独立挂载门。通用消息没有统一的错误类别或 Todo 列表，Codex 投影有错误消息类别；设计需要区分工具失败、请求错误、整体阻断和真实子任务。 [通用轮询](../../../src/mobile/SessionDetail.tsx#L1192-L1224) · [Codex 投影更新](../../../src/mobile/useCodexThread.ts#L322-L423) · [操作卡](../../../src/mobile/SessionDetail.tsx#L1940-L1961) · [Codex 错误投影](../../../src-tauri/src/services/codex_desktop_ipc/mirror.rs#L2938-L2946) |

## 2. 跨设备工作区的候选规则

甲是会话看板，乙是当前对话，丙是文件或子代理详情。甲始终承担切会话职责，丙始终有明确的归属会话。设置层记住打开前的工作区位置，返回时按当时可用空间恢复。

已有裁决规定按宽高比判方向，竖屏默认对话，横屏默认对话加文件列表，手动布局不跨尺寸变化持久化，全屏阅读可保持。当前方向监听在横竖分类改变时重设布局，留在同一分类的尺寸变化不触发这项重置。既有规格还记录了窄横屏两栏拥挤、部分重排会重置滚动和草稿等边界。新增按可用宽度选择栏数、记住布局或恢复草稿的规则时，需要逐项说明与既有默认的关系。上下分屏现有入口也需要决定是否继续保留。 [横竖屏布局需求与历史裁决](../specs/2026-10-27-mobile-orientation-default-layout-requirements.md#1-统一原则用户裁决)

项目总需求把远程客户端定位为 PWA，使用 REST 与 SSE，桌面 Tauri 大操作台另有阶段安排。本轮布局研究围绕可在电脑上使用的同一套远程 Web。 [项目总需求说明书](../../MASTER-PLAN.md)

| 组合 | 典型用途 | 需要定的行为 |
| --- | --- | --- |
| 甲 | 正常开启远程端时的默认首页，手机从看板进入会话，桌面也可只扫运行状态 | 已选会话后手动切回甲的恢复规则 |
| 乙 | 手机深读与答题，桌面对话专注 | 能从哪里恢复甲或丙，如何保留草稿与滚动位置 |
| 丙 | 手机上读长文件或看子代理，宽屏预览专注 | 返回源会话，保留所选对象和各自的滚动锚点 |
| 甲 + 乙 | 宽度适中时切任务并聊天 | 选中会话在列表的定位与可见状态 |
| 乙 + 丙 | 阅读对话与对应的文件或子代理 | 文件与子代理的选择、关闭和重新打开 |
| 甲 + 乙 + 丙 | 足够宽的电脑窗口内切任务、读对话、看产物 | 丙尚无查看意图时是否自动出现，以及何时恢复此前主动隐藏的栏 |

建议以**工作区容器的可用宽度**决定同时能放下几栏，再用当前主视图与用户显式操作决定放哪几栏。判断可以是「可用宽度 ≥ 当前组合各栏可读最小宽度之和 + 分隔条与边距」，断点在原型看过后再定。容器内组件也可按本栏宽度调整密度。竖屏退出预览时恢复对话。手机横屏即使宽度可放两栏，也要检查软键盘展开后的输入区和操作卡。键盘可能只缩小可见视口，栏数和底部输入区可使用不同的尺寸信号。宽而矮的窗口、浏览器放大、分屏和 PWA 单独窗口都要考虑实时尺寸变化。 [MDN 容器查询](https://developer.mozilla.org/en-US/docs/Web/CSS/Guides/Containment/Container_queries) · [MDN VisualViewport](https://developer.mozilla.org/en-US/docs/Web/API/VisualViewport#description)

已选会话并处于自动三栏时，缩窄的优先级确定为 **甲乙丙 → 乙丙 → 乙**。甲乙等其他组合通过同一组分栏按钮手动选择。窄屏仍有独立的会话看板入口，主动打开文件或子代理也可进入现有的深读视图。

启动远程首页先显示甲，选定会话后再按可用宽度映射。工作区需要分别知道外层窗口给了多宽、自动组合是什么，以及用户此刻实际打开了哪些栏。同一次打开期间，只要外层尺寸条件没变，就保留用户选的组合。切换会话、收到新消息、打开文件或拖动内部的分栏线都可能改变内容或单栏宽度，这些动作本身不触发恢复默认。外层窗口尺寸变化才重新检查自动组合。比如 1600×900 和 800×450 同为 16:9，但可容纳的栏数不同，适合用实际可用的 CSS 宽度做容量判断。

自动档位是工作区可用宽度所落入的区间。实际显示的栏数独立于这个区间。只在可用宽度从一个区间进入另一个区间时应用新档位的默认组合。以下数字用于解释边界，正式阈值待用兔维斯的对话、操作卡与预览内容验证。

| 示例工作区宽度 | 自动档位 | 已选会话时的默认组合 |
| --- | --- | --- |
| `≥ 1200` CSS px | 三栏档 | 甲乙丙 |
| `880 ≤ 宽度 < 1200` CSS px | 双栏档 | 乙丙 |
| `< 880` CSS px | 单栏档 | 乙 |

例如，宽 `1400px` 时手动关丙，屏上只显示甲乙，自动档位仍是三栏。往宽处拉仍在最高档，甲乙继续保留。往窄处拉，`1200px` 仍保留甲乙，到 `1199px` 才进入双栏档，自动变为乙丙。此后拉回 `1200px` 又跨回三栏档，自动变为甲乙丙。档位切换与显示内容恢复分属两条规则，拉宽后丙恢复文件列表还是上次选中的详情仍待确认。

**分栏控件候选。** 工作区顶栏集中呈现分栏控件，每种布局都能从这里切换，任一单栏里也能找到。支持 `甲`、`乙`、`丙`、`甲乙`、`乙丙`、`甲乙丙`。丙单独显示时仍属于当前会话。可采用一个当前组合按钮加六种布局图示，使组合切换一步完成。若用三个栏位开关，需要为关乙、开甲等动作提供明确反馈，防止产生甲丙或零栏。刚进入还没选会话时先显示甲，对话和详情需等会话选定。较窄的屏幕继续用同一个入口切换到可用的单栏布局。

讨论使用 `320` CSS px 作为窄屏重排基准，再覆盖常见手机竖屏、手机横屏含软键盘、平板两种方向、桌面分屏、16:9 与 3:2 长窗、超宽窗口、浏览器放大及 PWA standalone。对话文字和功能入口应随窗口重排，代码、长表、文件预览可在内容块内独立横向滚动。触摸区域需要独立于图标的视觉大小。重点走查批复卡、输入草稿、浏览器返回、选中文件、设置往返和缩放后焦点。 [WCAG 重排](https://www.w3.org/WAI/WCAG22/Understanding/reflow.html) · [WCAG 指针目标尺寸](https://www.w3.org/WAI/WCAG22/Understanding/target-size-minimum.html)

## 3. 视觉、文本与设置的研究建议

| 内容或入口 | 候选表现 |
| --- | --- |
| 看板、对话、详情 | 用现有主题的近色表面和细边界区分三者。浅色可用略深侧栏与浅正文，暗色可给选中状态和预览不同明度。把加强阴影或轻质感用在浮层、拖拽反馈和少数重点位置 |
| 工具图标和动作 | 工具身份可用可辨色标或轻立体图标，重复出现的复制、返回、展开用一致线性图标。运行、等待操作、错误同时保留文字或形状信号 |
| DIY 强调色 | 可以先提供一组预设色，如蓝、橙、紫、绿，用于链接、主要按钮、焦点环和选中态。主题负责背景和明度，状态色独立表达含义。自定义色是否接收任意值、在浅暗主题是否分别保存，以及在哪些设备间同步，留作产品决策 |
| 正常对话 | 用正文字体和清晰行高，普通交流、规划说明与最终交付连续可读。正文里有 Markdown、表格和代码时沿用各自语义 |
| 计划、提示词、代码、日志 | 有明确类型的计划可用正文排版、标题或步骤状态。可复制提示词与代码可以用各自内容块、明确复制范围和复制反馈。原始日志用等宽与局部滚动。仅凭「像计划」或文本很长给正文改类容易误判 |
| 设置 | 以齿轮进入独立设置视图。首批收纳声音开关、文字大小、日夜模式。新建会话与历史会话保留在甲的顶部。语言和过程开关继续按当前入口作为讨论基线，强调色保留为视觉方向，开放档位与持久化方式待确认。讨论设置层的返回和恢复规则 |

既有远程外观使用 `accent` 表示看板卡片的品牌点缀形态，例如左色檐、顶部线、淡底或只留图标。新增的用户强调色应以独立设置处理，避免覆盖既有的品牌点缀。六套白天／夜间皮肤、字体档位和圆角由桌面设置保存后下发。远程设置新增本地覆盖时，需要明确默认来自哪里，以及「恢复默认」回到哪一层。 [远程端外观规格](../specs/2026-10-05-remote-ui-redesign-design.md#5-外观设置参考稿-04) · [工具配色台账](../architecture/design/tool-color-ledger.md)

强调色要在每种主题中检查实际前景与背景的搭配。普通文本的 WCAG AA 对比度要求为 4.5:1，大文本为 3:1。展开操作使用可聚焦按钮并提供展开态，键盘可以在外层过程与内层工具之间逐层操作。 [WCAG 文字对比度](https://www.w3.org/WAI/WCAG22/Understanding/contrast-minimum.html) · [WAI 展开收起交互](https://www.w3.org/WAI/ARIA/apg/patterns/disclosure/)

文字大小可从现有详情页字号档位起步。当前通过会话详情组件状态控制，主要覆盖消息与文件预览内容。把它放入设置页时，建议先定它是远程端默认字号，还是全界面缩放，并明确原详情工具条是否保留快捷入口。 [现有字号档位](../../../src/mobile/SessionDetail.tsx#L177-L182) · [当前详情控件](../../../src/mobile/SessionDetail.tsx#L2760-L2774)

## 4. 会话看板的排序与置顶

当前看板先按工具过滤，再执行会话排序。排序的实际顺序为「等待操作 → 运行 → 空闲或完成」，每个状态组内按最近活动时间 `lastActivityAt` 降序。会话载荷已经提供 `agentType`、`id`、`projectName` 和 `projectPath`。这些字段可用于组内显示、按项目分组和当前主机上的会话识别。 [看板过滤和排序](../../../src/mobile/Board.tsx#L627) · [当前排序优先级](../../../src/mobile/board-logic.ts#L87-L109) · [会话字段](../../../src/types/session.ts#L11-L38)

| 要定的细节 | 建议讨论基线 |
| --- | --- |
| 时间与提醒 | 「按时间」采用最近活动次序更符合标签语义。等待操作仍需可发现，例如保留状态与通知，由用户确认是否继续把等待项强制排在未置顶会话之前 |
| 项目归属 | 优先按来源主机与完整项目路径区分，项目名用于展示。同名目录分开，同一路径的多工具会话可归在一起，worktree 默认随其实际路径分组。是否把多个 worktree 聚成同一仓库组是另一项产品选择 |
| 拖动项目 | 保存的是项目组顺序，后台新消息只更新组内会话，不覆盖手动组序。触屏和键盘可用显式移动动作补上拖拽，保持同一条排序结果 |
| 会话置顶 | 置顶会话优先于两种常规排序。建议置顶会话在当前看板只出现一次，取消置顶后回到对应项目和时间位置。置顶是否跨设备、工具筛选是否同时作用于置顶区，以及会话归档后的行为待确认 |

## 5. 回合折叠的候选产品规则

外层是某一回应中的执行过程，内层保留每个工具调用的详情开关。正常结束时，已收起的外层继续收起，「已工作」摘要和最终回复直接可见。运行中的默认展开态、异常结束、手动展开后的状态需要分别定义。外层收纳执行活动，正文保留自然顺序，结构化进度可以在摘要显示。一个回应中多次穿插正常交流时，可以切成多个有边界的执行段。单个过程可显示仍在运行、已结束、已中断等已知状态，耗时和计数仅在有可靠来源时显示。

| 信息 | 候选默认可见性 |
| --- | --- |
| 用户消息、正常交流、规划说明、交付回复 | 展开为正文。结构化计划可以独立成块，后续对话仍可引用 |
| 例行工具调用及输出、低优先级的执行日志 | 满足分组条件时放进执行段。点开外层先看到工具行，再点开内层查看参数与结果 |
| 当前进度、子任务总数、相关文件 | 可在执行段摘要或现有进度入口呈现。计数必须指明对象，例如「4 次工具调用」或「3 个子任务」 |
| 等待答题、权限批准、阻断性故障、断连、发送失败 | 保持可发现、可操作。执行段折叠状态可以独立保留 |
| 无明确边界或类型的历史消息 | 维持可读顺序，以已有表现为基础。翻历史、追加和重连时不应把正文变化当成另一个回合 |

接入路径可以分三个层级。**复用已经可靠的数据**适合先比较现有交互差距。**有结构化信号时增强**适合在接入方已经给出 run/turn、生命周期与消息关系时使用，其他来源走原有降级。**全工具统一语义**要验证各接入日志或协议能提供同等的可靠证据，并处理历史分页、重连、插话、取消和并发子代理。仅凭文本内容、消息间隔或工具数量判定回合完结，容易误收正常交流。已有子代理规格也记录了同一子任务多次回报的情况，主会话和子代理各自的完成信号需要分清。 [移动端子代理运行规格](../specs/2026-10-08-mobile-subagent-chips-design.md)

具体到兔维斯，通用时间线可先评估围绕连续过程类型呈现一个更紧凑的摘要，仅承诺覆盖当前连续段。若要把它叫作「本轮执行」并随结果自动变化，需要核对稳定消息身份、事件归属和终态。Codex 桌面投影已有可选 `turnId`，仍需确认目标执行活动是否以可消费的类型投影出来，以及指定的完成信号能否跨历史和实时源关联。若后续增加字段，旧数据缺少这些字段时应保留可操作的原有消息行为。

公开 ACP 协议展示了一种可核验的边界。`session/prompt` 发起本轮，同一请求用 `stopReason` 结束。计划、正文片段、工具调用、工具更新分别通过 `session/update` 发出，权限请求另走 `session/request_permission`。这里能区分本轮完成、取消和权限等待，是否能分出一段正文的交流意图仍取决于具体信号和展示规则。 [ACP 回合与事件](https://agentclientprotocol.com/protocol/prompt-turn)

这项讨论的验证样例至少覆盖「开场规划 → 执行 → 最终回复」「执行中穿插正常沟通」「执行中等待答题或批准」「子代理先完成但主会话继续」「人工展开后来了新消息」「用户在看历史时后台完成」「阅读位置跨历史分页或重连」。纸面规则需要能解释每个样例的可见条目、外层展开状态和用户阅读位置。

## 6. 本轮工作边界

| 工作面 | 初步涉及范围 | 进入 spec 前需要的结论 |
| --- | --- | --- |
| 主题与内容排版 | 远程端主题变量、品牌图标、文本和预览渲染。强调色如使用浏览器偏好，前端即可完成主要工作 | 现有皮肤和用户强调色如何叠加，哪些正文块要有独立复制入口 |
| 工作区与设置 | 远程端路由、布局与局部状态。桌面设置下发与远程本地偏好存在继承关系 | 丙的首开和恢复、上下分屏和全屏阅读的关系、设置返回和滚动恢复、按设备还是按配对保存 |
| 看板 | 现有会话的排序和分组，增加项目整组重排与会话置顶 | 时间模式里等待会话的顺序、项目归属、项目与置顶偏好的保存范围 |
| 对话层级 | 已有工具分组及可操作卡片的前端呈现。若要求跨工具稳定标识回合及完成事件，再核对后端投影和缺失字段 | 进行中和异常终态的可见性、是否显示时长或子任务、适配器首批覆盖与降级 |

## 7. 写 spec 前待确认的建议默认

| 项 | 建议默认 |
| --- | --- |
| 1. 工作区与详情恢复 | 在甲选会话后进入适合当前宽度的工作区。丙首次显示该会话的文件列表，用户可切到子代理。工作区内同档切会话保留手选组合，预览始终切到当前会话；同一会话因缩窄隐藏丙、再拉宽时恢复原文件或子代理。主动全屏读文件沿用现有旋转保护。现有上下分屏可作为乙丙的一种摆法，入口并入同一个布局控件 |
| 2. 看板时间模式 | 首次默认按时间。置顶区下面严格按最近活动时间倒序，等待操作以状态和现有通知提示。保持现有工具筛选，首批沿用连续列表 |
| 3. 项目、拖拽与置顶 | 按主机和实际项目路径分组，不同 worktree 分开。路径缺失归未归类。项目组内按最近活动排；项目拖动改变组序，实时活动不覆盖手动组序。两种视图共用置顶区，置顶区按置顶时间倒序，卡片只显示一次，工具筛选同时作用于置顶区。归档后会话退出当前看板置顶区 |
| 4. 首批设置与视觉 | 声音、字号、日夜使用现有能力。字号沿用对话与预览的内容字号，设置提供共享默认；现有详情快捷控制可共用它。工作区与设置往返恢复会话、草稿、滚动和预览。语言维持原入口。首批做近色表面层次、彩色或轻立体工具图标，以及可复制正文块；DIY 强调色作为后续设置项。设置偏好、看板视图、项目组序和置顶存在当前浏览器，按已配对主机隔离；分栏手选只维持本次打开 |
| 5. 执行过程运行态 | 运行中将可确认为执行活动的内容默认收起，露出状态摘要，保留开场规划、正常交流和需要操作的卡片。手动打开后保留用户当前展开状态，最终回复出现时不跳动阅读位置。异常和阻断原因直接可见。成功完成按已确认规则显示「已工作」和外置正文，可靠时显示时长 |
| 6. 执行过程首批覆盖 | 先核实 ZCode、Codex 等来源能否提供可用的回合身份、终态和内容归属。只有通过核验的来源启用外层折叠。证据不足的会话保留现有逐工具折叠和正文顺序，审批与问答的权威源沿用现有接入 |

正式宽度阈值、按钮的图标与密度、各接入方的实际事件和测试数据由原型与源码、实机验收确定。按宽度状态、导航恢复、置顶与排序冲突、运行与失败的可见性分别写可验收的要求。
