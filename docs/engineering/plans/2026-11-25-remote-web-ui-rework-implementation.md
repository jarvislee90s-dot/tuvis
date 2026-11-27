# 兔维斯远程 Web 整体 UI 改版实施计划

> **历史实施计划。** 以下保留首次 T00–T17 的拆分、文件范围、测试命令与验收约定，供复查和复跑。当前完成度与通过条件见[设计说明书 §13](../specs/2026-11-22-remote-web-workspace-ui-design.md#13-当前交付状态与剩余任务)，开工请用[续作与验收计划](2026-11-28-remote-web-ui-rework-follow-up.md)，不要按本表从头实施。原有的独立子代理验收、demo 对照和集中 review 纪律继续适用。

**目标。** 按定稿交付远程 Web 的视觉、六态布局、看板、设置、会话流转和跨工具交互，避免大分支同时改布局、适配器与数据语义。

**架构。** 保留现有远程页面、配对、HTTP、SSE 和适配链。工作区统一管理栏位和会话归属，主题、看板、控件与对话投影各自独立。适配器提供经核验的能力、目标和回执，共享 UI 只消费真实事实。对队列及折叠按来源分批验证，不在浏览器猜回合终态。

**技术栈。** React 19、TypeScript、Vite、Tailwind v4、Tauri、Rust、Vitest、Testing Library、项目既有 CI 与受控真机验收。

**规格与基线。** [整体 UI 设计说明书](../specs/2026-11-22-remote-web-workspace-ui-design.md) §1–§12 已定稿。以 [总纲 F1.3、D21、D23](../../MASTER-PLAN.md) 和 [项目约定](../../../AGENTS.md) 为权威。`c4d8bf9b` 是编写计划时的代码基线，制定时总纲修订、总规格、调研和 demo 尚未提交。启动执行前从已获授权的策略分支核对这些文件已包含在共同基线，切勿把干净 `main` 的旧 F1.3 或 Codex 合发规则当成当前规格。已有 [设计 demo](../../../demo/index.html) 是视觉参考，不是生产入口或能力证据。

## 执行约束与统一证据

- 首页为甲。甲是看板，乙是对话，丙是文件／子代理。有效组合只有甲、乙、丙、甲乙、乙丙、甲乙丙。自动缩窄按 `甲乙丙 → 乙丙 → 乙`，同宽度档保留手选，跨档才接管。`880px`、`1200px` 是原型校准起点，`320` CSS px 是单栏重排基准。
- 看板三种排序和两种密度独立。首次「按时间＋完整卡片」，手动置顶优先，保留按状态的原有排序选项。首批浅深视觉沿定稿，产品默认蓝紫，DIY 强调色的蓝／橙／石墨选择不在本批开放。手机设置首批只写本浏览器的日夜、字号和提示音。主机设置继续负责远程皮肤下发。
- D23 统一发送／终止主位。普通发送不打断，运行空框终止、运行非空排队。只在自然结束且可收普通消息后派一项，等其开启的回合结束再派下一项。插队按已验证 `steer` 或确认打断后只发所选项。未知不重发。现有批准、队列账本、配对、权限和工具边界保持不变。
- 各来源允许有能力差异。已支持与试验设想分开。回合、投影、目标身份不可靠，展示降级与原因，不伪造成功、不试发或错停其他会话。若无法满足 D23 或发现与总纲冲突，停在对应来源，给用户看脱敏事实与可选修法。本计划不授权修订总纲或关闭原生约束。
- 终端问答保持屏读权威源。操作回执、GET 初始化和中止后重拉保持原契约。没有可对位快照时不得用本地记忆冒充真值。终端注入／屏读探测满足项目触发条件时先用 `win-console-inject-probe` 取证。所有仿真夹具标明来源，真机用脱敏快照与影子配置，不写用户真实使用账本。
- 文案用 i18n 键，中文增改与英文对齐。运行时组件不引入 demo 的模拟目录、模拟主机、模拟回执与合成能力。不得新增生产演示路由。视觉和组件验收使用同一实际组件的本地样板。
- **任务红绿法。** 每个代码任务列有具体场景、输入与预期。以本计划标注的路径写对应测试，先跑定向命令确认是预期行为缺失导致红灯，再做最小修改。视觉差异用同一内容、尺寸和皮肤的前后截图，同时保留原有行为测试。记录不能运行的门禁及原因，不能用文档检查替代产品验收。
- **共用前端门禁。** 每支运行自身定向测试与 `pnpm check:i18n`（涉及文案时）。包含浏览器入口或生产样式时另跑 `pnpm build:mobile`。组合验收用 `pnpm check`、`pnpm test`、`pnpm build:mobile`。
- **共用 Rust 门禁。** 有 Rust 差异时先在根目录构建 `pnpm build:mobile`，再在 `src-tauri/` 运行 `cargo fmt --check`、`cargo check`、`cargo clippy -- -D warnings` 与所列定向测试。触及 Windows 注入或 Windows 条件代码时补 CI 同款 `cargo check --target x86_64-pc-windows-gnu --all-targets --features marker-helper` 和对应 clippy，并区分交叉编译和真机。全量回归采用 `.github/workflows/ci.yml` 的 `cargo test --features marker-helper -j 2`。
- **分支。** 实施默认在 `/Users/jarvis/Documents/tuvis` 基于已通过评审的依赖建立小功能分支，必要的隔离工作区只放在 `/Users/jarvis/Documents/` 下。新建不了前先处理工作区冲突，不强切有未保存改动的目录。共享 `App.tsx`、`SessionDetail.tsx`、`Board.tsx`、`mobile.css` 的写入错峰合并，优先在子模块内并行。每项可单独回退，禁止把尚无真实来源的演示能力混入可上线变更。

## 每个任务的子代理验收门禁

这条门禁适用于 T00–T17、T13-Z、T13-T 的每个独立验收批次。多版本、多工具分批开启时，逐批取证。不能只把 demo 对照留到最后一轮。

1. **固定对照输入。** T00 记录已确认 demo 的入口、文件 SHA-256 和复现方式，按浅深、场景、宽度、开合和选中状态做对照图。后续用同一场景、语言、皮肤、内容和设备宽度打开 `demo/index.html` 与实际产品或生产组件样板。使用模拟数据的样板可用于视觉对照，不充当真实工具能力、回执或端到端验证。在同轮对照前确认实际视口与容器档位一致。
2. **独立派发。** 实现者完成定向测试后，派未参与实现的只读子代理。可视差异交有视觉能力的 `ui-worker`，指令包含任务编号、定稿条款、demo 场景、当前实现入口、测试数据、操作步骤和目标截图。子代理自行核对两边，比较布局、表面、颜色、字号、间距、选中和禁用态、键盘与触屏的可达性，以及动作前后的反馈。并行的测试执行用 `test-runner`。不能直开浏览器时交同条件的截图和测试录屏，但不得以源码或截图替代本应执行的行为验证。
3. **无可视变化的任务也派子代理。** 基线、纯数据、队列服务或回合事实取证由独立子代理把相关界面状态与 demo、规格逐项核对，核验不会意外改变既有呈现。「无可比画面」须写出具体为何不可比及采用的行为证据。队列出站次数、回合身份、权限或屏读事实必须跑实际对应的验证，不能以视觉相似代替。
4. **固定整改方向。** 每个差异记录「场景／期望（demo 或规格）／实际／影响／证据」。实现者按已确认基准修当前实现，再由独立子代理用相同场景重新验收受影响项，附前后截图或回执，直至没有未修的设计偏差。总纲与定稿规格管行为和能力，已确认 demo 管可比的视觉。demo 未覆盖的状态按规格验收。若 demo 与规格冲突、不具备真机或视觉观察条件、或确需设计取舍，明确标未验或阻塞，带证据交审阅方裁决。不要修改 demo 将差异做成通过。
5. **交付每项结论。** 对每任务留对照子代理的结论、使用的基线与复现路径、发现差异、修改位置、复验结论和未验边界。未修差异或待裁决项不得勾通过。T17 另派独立子代理做跨任务的浅深、手机和桌面组合对照。每项验收通过后才进入依赖它的下游，独立项可并行准备。

| 任务范围 | 至少对照的 demo 场景 |
| --- | --- |
| T00、T01、T02 | 桌面和手机的浅深表面、导航与主要控件、对话排版与复制块 |
| T03、T04 | 看板的三种排序、完整／紧凑、置顶与切项目；不能从 demo 得到的组序持久化另验 |
| T05、T06、T07 | 桌面三栏、双栏与手机动线、切栏和设置返回、主机与浏览器作用域 |
| T08、T09、T10 | 宽窄会话选项、Sheet、确认新建、只读历史与恢复状态；未画出的场景按规格验 |
| T11、T12、T13-Z、T13-T、T14 | 组件样板的发送／终止互斥、单项与逐轮队列、问答纵排和逐题，分别附真实行为证据 |
| T15、T16、T17 | 「已工作」摘要和工具内层、操作卡仍可见；最终复查整体动线和组件状态 |

## 模块图与顺序

| 模块 | 既有入口 | 新模块责任与任务 |
| --- | --- | --- |
| 页面外观／正文 | `src/mobile/mobile.css`、`theme.ts`、`message-render.tsx` | T01 固定语义样式，T02 共用内容块，T17 样板与整体验收 |
| 看板 | `src/mobile/Board.tsx`、`board-logic.ts` | T03 纯视图投影，T04 置顶和组序偏好 |
| 布局、设置 | `src/mobile/App.tsx`、`SessionDetail.tsx`、`PreviewModeSwitcher.tsx`、`RemoteAppearanceSection.tsx` | T05 工作区状态与身份，T06 六态挂载，T07 双端设置和本地偏好 |
| 会话选项与流转 | `src/mobile/ModeBar.tsx`、`ZcodeControlPanel.tsx`、`CreateSessionSheet.tsx`、`ArchiveBoard.tsx`、`ArchiveDetail.tsx` | T08 会话参数面板，T09 新建，T10 历史／恢复 |
| 操控及对话 | `MessageComposer.tsx`、`QuestionCard.tsx`、`PendingRequestCard.tsx`、`message-fold.ts`、Rust 适配、投影与派发 | T11 公共发送／终止及队列视图，T12 Codex D23，T13 ZCode 与通用来源 D23 批次，T14 问答共用件，T15 真实回合事实，T16 两级折叠 |

建议合并路径为 `T00 → T01`。T02、T03、T05、T15 的证据工作可各自开始。看板按 `T03 → T04`，布局按 `T05 → T06 → T07`。T08、T09、T10 用已稳定的会话身份和面板入口。T11 的公共视图与 T12/T13 的宿主对齐均通过之后，才对对应工具启用新交互。T14 可逐问答来源小批迁移。`T15 → T16` 逐来源启用，最后 T17 组合验收。T13 和 T15 多来源只共享验收口径，各来源结果单列，不把全部适配器塞在同一分支。

T00 和 T17 主要是基线与集成验收，不要求各建一个生产分支。T01/T02 可分开验收后同批交付。T03/T04、T05/T06、T09/T10、T11/D23 数据语义保持独立。最先合并容易回退的视觉、排版、看板投影。跨来源身份和队列事实优先取证，可与视觉线并行，不拖住单纯的呈现改动。

凡要用样板证明行为，从现有测试或脱敏样本构建各任务输入，测试断言可观察结果。例如去重断言 `[outbound.map(item => item.body), pending.map(item => item.id)]`，A 第一次和重复终态都应得到 `[['B'], ['C']]`，B 确认真正结束后才得到 `[['B', 'C'], []]`。开合和选择器测试同时核对 UI 状态与出站调用，避免只验截图。定向命令须实际命中目标用例，零条通过不计为验收。

## 任务清单

### T00 · 建立已定稿和现状基线

**依赖／范围。** 无。只核查，不改运行代码。使用 `docs/MASTER-PLAN.md`、总规格、`demo/`、`AGENTS.md`、`.github/workflows/ci.yml`。产出记录能让后续任务引用准确提交、能力表和现状截图。

- [ ] 确认任务用的分支包含当前设计工件与总纲修订。记录 `git status --short --branch`、`git rev-parse HEAD` 和主机／工具版本，用同一模拟会话保留 `1440px`、`360px` 的浅深基线，以及旧输入、问答、归档入口的呈现。
- [ ] 运行 `pnpm test tests/mobile`、`pnpm check:i18n`、`pnpm build:mobile`。若有基线失败记录失败项与初步归属，后续不能将其标成新任务回归或笼统声称全绿。
- [ ] **验收。** 独立子代理核对总纲 F1.3 三种排序、D23 逐回合规则、规格十二章、生产入口和视觉基准。记录 demo 入口及 `shasum -a 256 demo/index.html demo/remote-ui.css demo/remote-ui.js demo/remote-ui-sheets.js` 的结果，建立同条件对照样张。已有红灯采用可复查命令记录，明确是否阻塞对应任务。

### T01 · 浅深表面、强调色与共享交互样式

**依赖／文件。** T00。改 `src/mobile/mobile.css`、`src/mobile/theme.ts`。保留桌面共享工具图标的既有调用契约，必要时在 `src/components/common/ToolIcon.tsx` 仅扩兼容变体。新增开发样例 `src/mobile/dev/SurfaceExamples.tsx`，由 T17 接入样板入口。测试 `tests/mobile/remoteThemeRoles.test.ts`（新增）。

- [ ] **红灯。** 校验新增语义角色至少能覆盖看板、对话、详情、浮层、描边和交互强调，断言 `daySkin/nightSkin` 选择和错误／待操作色不随交互强调混用。用静态渲染断言无额外生产皮肤入口。运行 `pnpm test tests/mobile/remoteThemeRoles.test.ts`，应因角色尚缺失败。
- [ ] 将旧皮肤映射到 CSS 语义变量，保持现有六皮肤和桌面下发入口。普通按钮为轻描边和浅底，选中页签有明确色底、实边及标记。消息正文不铺玻璃，顶栏、输入区、浮层有可回退的磨砂。品牌色和等待／终止／失败语义保持独立。
- [ ] **验收。** 定向测试通过。浅白蓝与深靛石墨用相同内容对照定稿，现有六皮肤各抽样验证表面关系，高对比和降低透明度时仍能识别操作。焦点可见，选中不只用颜色表达。没有向产品配置开放 DIY 强调色。

### T02 · 对话排版、计划和可复制内容块

**依赖／文件。** T01。改 `src/mobile/message-render.tsx`。新建 `src/mobile/CopyableTextBlock.tsx` 与 `tests/mobile/CopyableTextBlock.test.tsx`。输入为已有 Markdown 渲染分类与受支持的显式内容标记，不更改消息协议。可复用的块接收 `kind: 'code' | 'prompt' | 'plain'`、`text` 和可选标题，复制输入只用 `text`。

- [ ] **红灯。** 测试带空格、中文、首尾换行的提示词复制到剪贴板时逐字相同，例如 `expect(writeText).toHaveBeenCalledWith('第一步\n  第二步\n')`。断言失败有可见提示、普通段落不会转成代码，结构化计划保留正文。运行 `pnpm test tests/mobile/CopyableTextBlock.test.tsx`。
- [ ] 将显式代码／提示词交给共用块，采用既有 Markdown 安全链路。计划保持标题、步骤和可读布局。代码及表格只在其所在区域横向滚动。复制反馈就近显示，剪贴板不可用仍可选中原文。
- [ ] **验收。** 上述用例转绿。浅深和 `320px` 下正文不横向溢出，长表、代码局部可滚，附件与文件跳转行为保持正常，无不受信 HTML 注入。

### T03 · 看板的三种排序、两种密度与项目分组

**依赖／文件。** T00，视觉套 T01。改 `src/mobile/Board.tsx`、`src/mobile/board-logic.ts`，新增 `src/mobile/board-view.ts`、`tests/mobile/board-view.test.ts`。`BoardViewMode = { sort: 'time' | 'project' | 'status'; density: 'full' | 'compact' }`。本项交付独立排序和分组视图，T04 接置顶及手动组序。

- [ ] **红灯。** 以旧等待 A、新空闲 B、同目录跨工具 C、同名异目录 D 与无有效目录 E为输入。断言按时间 B 在 A 之前，按状态 A 在 B 前，C 同组、D 分开、E 未归类。时间戳无效在本排序范围末尾，同值稳定。定向 `pnpm test tests/mobile/board-view.test.ts`。
- [ ] 把原状态排序保留为一个投影分支。把工具过滤、模式切换与稳定身份分开。完整四行；项目紧凑一行具备工具、会话名、时间，其他紧凑项再显示项目。紧凑也保留等待和未读标记及操作。初次默认时间＋完整。
- [ ] **验收。** 六种视图任选，无错误归组、无重复、无筛选丢失。切换不改变会话的最近活动时间，不改变 SSE 或提醒接入，手机宽度能继续点击新建与历史。定向用例通过。

### T04 · 置顶、项目顺序和浏览器偏好

**依赖／文件。** T03。改 `src/mobile/Board.tsx`、`board-view.ts`。新增 `src/mobile/board-preferences.ts`、`tests/mobile/board-preferences.test.ts`。偏好记录当前排序、密度、稳定会话身份的置顶时间、主机内项目身份的手动顺序。通过当前配对范围隔离，稳定主机身份尚不可证时不得把两主机混存。

- [ ] **红灯。** 三模式分别验证已置顶会话只显示于置顶区，活动时间或状态变更不改变置顶位置，取消置顶后返回正常排序。筛选排除时不丢置顶记录，暂离线不误删。项目排序保存后，切筛选、引入新组及刷新仍保持原组间顺序。模拟存储不可用及不同配对主机。运行 `pnpm test tests/mobile/board-preferences.test.ts tests/mobile/board-view.test.ts`。
- [ ] 添加置顶区和整组拖拽，不能拖动时提供键盘可操作的移动命令。组内仍按时间。明确归档成功与暂时缺失的差异。仅写本地偏好，不改宿主数据。
- [ ] **验收。** 三种排序与两种密度均保持置顶去重；真实归档退出，临时离线回归后置顶恢复。长项目名在手机不挤出拖拽／移动入口。定向用例通过。

### T05 · 工作区选择、草稿与阅读状态的分离

**依赖／文件。** T00。改 `src/mobile/App.tsx`、`src/mobile/SessionDetail.tsx`，新增 `src/mobile/workspace-state.ts`、`tests/mobile/workspace-state.test.ts`。保持原有外观和面板切换，输出按主机＋工具＋会话身份关联的草稿、阅读锚点、筛选与预览目标；布局档位暂不迁移。

- [ ] **红灯。** 会话 A 有草稿、滚动锚点与文件 A。切 B 后不得显示 A 的文件或草稿，再回 A 恢复自己的内容。打开并关闭局部面板不重复订阅、不触发错会话读取。`pnpm test tests/mobile/workspace-state.test.ts` 应暴露共享或卸载导致的丢失。
- [ ] 把仅在某个展示宿主存在的状态抬升到会话级生命周期。保留贴底、读历史和过期对象退回本会话文件列表的语义。保留现有轮询和 SSE 所有权，不以挂载多个 `SessionDetail` 实现分栏。
- [ ] **验收。** 定向用例转绿，A/B 隔离、草稿与锚点恢复通过，现有只读和发送入口不变化。后续布局任务可以在同一个状态上切容器。

### T06 · 六种栏位、自动档位与移动返回

**依赖／文件。** T05、T01。改 `App.tsx` 对应完整路径 `src/mobile/App.tsx`、`src/mobile/SessionDetail.tsx`、`src/mobile/PreviewModeSwitcher.tsx`。新增 `src/mobile/workspace-layout.ts`、`tests/mobile/workspace-layout.test.tsx`。导出 `WorkspaceLayout = 'a' | 'b' | 'c' | 'ab' | 'bc' | 'abc'`，乙丙上下是该组合的呈现参数。提供纯函数 `resolveWidthTier(width, thresholds)` 和 `resolveAutoLayout(tier, hasSelection)`。

- [ ] **红灯。** 以原型阈值测试实际容器宽度 `879/880/1199/1200`，未选永远甲、已选默认乙／乙丙／甲乙丙。三栏容器手选甲乙，拖内部横线或改可见高度不接管，跨档才接管。全屏预览跨档保持，退出按原档或新档恢复。运行 `pnpm test tests/mobile/workspace-layout.test.tsx`。
- [ ] 单壳呈现六种组合，布局按钮统一可达，窄屏不可选组合给原因。让甲、乙、丙共用 T05 的状态，不在跨档中销毁草稿。乙隐藏时提供待批准／问答／阻断回到乙的入口。按规格验手机返回甲和文件返回乙。
- [ ] **验收。** 两侧临界值、同档、全屏及六态均转绿。手机、桌面窄窗、软键盘、双栏上下、PWA 独立窗口实测，记录最终可用宽度和原因。看板／草稿／预览仍按会话绑定。

### T07 · 独立远程设置与桌面皮肤归属

**依赖／文件。** T01、T05、T06。改 `src/mobile/App.tsx`、`theme.ts`、`sound.ts`、`SessionDetail.tsx`、`src/components/settings/RemoteAppearanceSection.tsx`。新增 `src/mobile/RemoteSettings.tsx`、`src/mobile/remote-preferences.ts`、`tests/mobile/RemoteSettings.test.tsx`。桌面可写配置继续走现有 `remote_ui_config`，浏览器本地偏好由当前配对范围隔离，字号仅影响对话和预览内容。

- [ ] **红灯。** 桌面初始昼夜两值与改动预览匹配。手机点日夜、字号和声音后，断言主机配置写调用次数为 0；设置离开后草稿、筛选、滚动与预览仍在。已有设置可读，断连显示最近收到或默认来源。运行 `pnpm test tests/mobile/RemoteSettings.test.tsx`。
- [ ] 在工作区统一入口添加独立设置层。把可写的本地三项与「桌面下发」只读摘要分组。桌面复用卡片、肤色样本和选中态，保留原有字段、预览及显式「保存并下发」，不改变接口。用同一字号值驱动设置和详情快捷控制。
- [ ] **验收。** 同一皮肤在两端预览关系一致，未保存的桌面预览不影响手机。保存被确认后才更新下发状态。换主机不串偏好。设置期间跨档按当前档恢复，全屏例外仍生效；三项本地偏好可复开恢复。定向用例通过，蓝橙石墨切换仍只在 demo／开发样板中。

### T08 · 会话选项、宽屏短标签与手机底部面板

**依赖／文件。** T01、T05、T06。改 `src/mobile/ModeBar.tsx`、`src/mobile/MessageComposer.tsx`、`src/mobile/ZcodeControlPanel.tsx`，新增 `src/mobile/SessionOptions.tsx`、`tests/mobile/SessionOptions.test.tsx`。按钮区使用统一的字段投影 `SessionOption { key: string; label: string; current: string | null; availability: 'editable' | 'readOnly' | 'unavailable' | 'unsupported'; choices: readonly { value: string; label: string }[]; reason?: string }`，选项只从已有能力提供者取得，各来源继续拥有写入和回读契约。T11 复用同一选项槽位。

- [ ] **红灯。** 用四类可用性建立 fixtures，断言只读字段无选择器、未支持项不占工具带。Codex 计划与权限分别可标记，ZCode 变更提供方后模型更新，换模型后强度保留或重新选择。模拟旧会话迟回、写入未知与权限扩大确认。 `pnpm test tests/mobile/SessionOptions.test.tsx`。
- [ ] 背靠现有能力实现宽屏按字段、窄屏单行摘要和底部 Sheet。底部固定「取消／应用」，软键盘不遮挡。权限变更与模型目录按原契约提交，支持单轴的工具不补第二轴，同名模式不冒充权限。通过现有回执或回读证实后更新正确会话的摘要。
- [ ] **验收。** `320px` 手机仍有附件、摘要、D23 主位，开合后焦点回触发点，草稿和队列不动。用 ZCode、Codex 接入分别验证独立／关联字段，不可改的模型或思考强度不出现伪按钮。仅改选项绝不发消息、入队或终止。定向用例通过。

### T09 · 看板「新建会话」的填写、核对与上板

**依赖／文件。** T05、T06，入口与 T03 协调。改 `src/mobile/CreateSessionSheet.tsx`、`src/mobile/Board.tsx`，扩展已有的 `tests/mobile/CreateSessionSheet.test.tsx`。沿用创建请求的 `tool/projectPath/firstMessage`、进度回执和受管工具清单。退出后看板状态仍由工作区持有。

- [ ] **红灯。** 测四家工具中未安装／未开放者不能提交，完整目录可核对，留空确认页显示 `hi`，返回编辑不丢表单。mock 依次给创建进度、已生成 `sessionId` 但还未上板、同名旧项、正确身份上板。前面三种均不跳，最后一种才切换。mock 停止跟踪时无取消主机请求。运行 `pnpm test tests/mobile/CreateSessionSheet.test.tsx`。
- [ ] 在现有组件形成「填写 → 核对 → 进度」三个状态。保持现有目录、授权、工具准入和双语文案。失败及未知保留可再用草稿和回查入口。桌面聚焦面板，手机单列 Sheet，窄屏不能遮挡确认。
- [ ] **验收。** 请求只写绑定目标主机，确认页与实际发送首句一致。连续两次同一动作不重复开窗。宿主完成但看板尚无匹配项不跳转。真机记录完整创建轨迹及一次目录／主机弹窗的可读错误。定向用例通过。

### T10 · 只读历史、恢复原会话与移回看板

**依赖／文件。** T05、T06，入口与 T03 协调。改 `src/mobile/ArchiveBoard.tsx`、`src/mobile/ArchiveDetail.tsx`、`src/mobile/resume-gate.ts`（只在需要复用现有结论时调整）。新增 `tests/mobile/ArchiveRecoveryUi.test.tsx`。不新增恢复协议，使用现有 `opening/failed` 及隐藏活会话能力。

- [ ] **红灯。** 列表只读查看使恢复请求数为 0；支持恢复时只请求确切工具、原目录和原会话身份，不发新首句；返回 `opening` 后仍显示只读历史，不伪造新会话。缺目录、无支持和信任提示阻断可识别。隐藏但仍活跃选「移回看板」，恢复请求数仍为 0。运行 `pnpm test tests/mobile/ArchiveRecoveryUi.test.tsx`。
- [ ] 实现宽屏列表和详情的独立区域，手机列表 → 详情 → 返回。保留既有历史范围及分页、履历内容与返回位置。恢复入口和移回看板分别命名。不要因能读归档就开放不支持的工具。
- [ ] **验收。** 至少一条可恢复、一条不可恢复、一条活跃隐藏记录各完成对应流程。真实主机响应未确认时不报成功，不写新会话，不覆盖原看板模式和归档阅读位置。定向用例通过。

### T11 · 共享的发送／终止主位与队列组件

**依赖／文件。** T01、T05，和 T08 对齐输入区槽位。改 `src/mobile/MessageComposer.tsx`、`ZcodeControlPanel.tsx`，新增 `src/mobile/ComposerPrimaryAction.tsx`、`src/mobile/QueuedMessageActions.tsx`、`tests/mobile/ComposerPrimaryAction.test.tsx`。`derivePrimaryAction({ running, hasDraft, canSend, canStop })` 的结果包含 `kind: 'send' | 'stop'`、`enabled`、必要说明。排队行使用稳定条目身份和宿主验证的回调。保留不满足 D23 的来源旧入口，待 T12/T13 各自核验后迁移。

- [ ] **红灯。** 真值表覆盖 `空闲＋空`（禁用发送）、`空闲＋草稿`（发送）、`运行＋空`（终止），`运行＋草稿`（发送到队列）。附件、空白和未定义能力按现有草稿可发送语义判定。断言每状态只一个主按钮。仅排队条目可见插队、撤回、取回编辑，编辑有旧草稿时不会静默覆盖。运行 `pnpm test tests/mobile/ComposerPrimaryAction.test.tsx tests/mobile/MessageComposer.test.tsx tests/mobile/ZcodeControlPanel.test.tsx`。
- [ ] 渲染共用主位和队列逐项动作，主位图标、标签、可访问名称和回调同步切换。用真实条目状态区分等待、送达、失败和未知。浏览器不负责擅自触发下一条，不改变终止、审批或回执边界。
- [ ] **验收。** 样板走通四态、运行状态突然变化、无法终止、不重复提交、编辑、撤回和插队入口。320 CSS px 下主位与会话选项均可操作。要求真实 D23 的验证未完成时仅交付共用组件及开发样板，不用 UI 文案宣称来源已支持。定向用例通过。

### T12 · Codex Desktop 按 D23 串行接力

**依赖／文件。** T00；产品启用依赖 T11。定点核对 `src-tauri/src/services/codex_control/router.rs`、`queue.rs`、`src-tauri/src/database/dao/codex_actions.rs` 和 `src-tauri/src/remote/codex_ipc.rs` 的领取、派发和回执边界。扩展 Rust 原有域内测试，新增 `tests/mobile/CodexD23Queue.test.tsx` 验证前端回执和单项操作。只变更 Codex Desktop 路径。当前 `router.rs` 自动派发会开启批次模式，DAO 存合发批次成员。普通消息插队与异步问答的 `steer` 用法分开验证，后者不能自动证明前者可用。

- [ ] **红灯。** 宿主 A 回合运行时排 B、C，普通发送期间无出站中断。A 自然结束且可收后恰好发送 B 的原正文一次。重复 A 终态、空闲快照、周期对账或重启时 C 仍待发。B 关联的新回合自然结束后才恰好派 C。断言出站次数和正文，不以按钮或列表行消失为判据。再加老版本已派合发批次、晚回执或未知账本样本，断言不拆批重发。`cargo test codex_control`，`pnpm test tests/mobile/CodexD23Queue.test.tsx`。
- [ ] 将新自动派发改为只领取一项，同时绑定终态和下一回合身份。保留旧批次历史事实与对账。只对仍待发项走撤回、取回、插队。原生 `steer` 有实证时优先；否则先证实所指回合已经按用户意图打断，才派所选项。主动终止、审批、答题、失败、断连和未知不构成自然接力。若现有原生 API 无法佐证这条因果关系，停止该来源启用并提交证据。
- [ ] **验收。** Codex 原生支持版本的真实发送回执、回合身份与账本三方一致，覆盖两条接力、回执未知、重启、目标切换、先领取与撤回竞争。没有新合发、错停、重复发送或隐式重试，旧账核对和历史可读。按共同 Rust 门禁通过，实际启用后前端定向行为测试通过。

### T13 · ZCode 与通用来源按 D23 分支收敛

**依赖。** T00；启用依赖 T11。T13-Z 和 T13-T 分别评审、合并及回退，不能用一个来源的结果为其他来源放行。共同的顺序向量使用 A 运行中入队 B、C → A 的可确认自然终态只放 B → 重复消息和重启不放 C → B 的新回合自然终态后才放 C。队列中同时存在本机与宿主状态时，应先写清每个动作由谁确认。

#### T13-Z · ZCode 工具路径

**文件。** `src-tauri/src/services/zcode_control/local_queue/service.rs`、`src-tauri/src/remote/zcode.rs`、`src/mobile/ZcodeControlPanel.tsx`、`src/mobile/ZcodeLocalQueuePanel.tsx` 和 `src/mobile/ZcodeQueuePanel.tsx`，复用 `tests/mobile/ZcodeLocalQueuePanel.test.tsx`、`tests/mobile/ZcodeControlFlow.test.tsx`、`tests/mobile/zcodeLocalQueueFlow.test.tsx`。Tuvis 本地待发与宿主输入队列有不同的数据和操作权属，沿用各自队列身份和能力。没有可靠映射时分开呈现，不在两处为同一条提供双重操作。若统一队列表现要求改变已有操作边界，先做回执证据对照，再请用户裁决。

- [ ] **红灯。** 覆盖共同的顺序向量，另加原生插队仅选择 B 且 C 保持顺序、`activeWorks` 有多个候选时无错停、队列项未待发时不可撤回或编辑。对本地确认与宿主回执迟到分别取证。运行 `cargo test zcode_control` 和 `pnpm test tests/mobile/ZcodeLocalQueuePanel.test.tsx tests/mobile/ZcodeControlFlow.test.tsx tests/mobile/zcodeLocalQueueFlow.test.tsx`。
- [ ] 对齐 ZCode 本地队列与宿主事件。已确认宿主动作实际支持才给可操作入口。原生插队不可用时，验终止和发送的目标及因果证据后才允许降级。失败和未知保持条目并可核对，绝不借下一次轮询自动重试。
- [ ] **验收。** ZCode 的脱敏实机记录可逐条比对预期和实际出站调用。未支持或冲突的形态有明确降级与人工裁决说明。共同门禁及定向测试通过。

#### T13-T · 通用终端及其他队列来源

**文件。** `src-tauri/src/inject/queue.rs`、`src-tauri/src/remote/api.rs` 和该来源既有适配器，前端 `src/mobile/MessageComposer.tsx`，测试扩展原队列测试及 `tests/mobile/MessageComposer.test.tsx`。基线已提供队首逐项领取和撤回，但同一终态能否跨多个唤起路径去重、通用终端能否安全地只终止当前回合，需要分别取证。每个已支持工具、平台和通道单列，不重定义读屏准则。

- [ ] **红灯。** 共同顺序向量叠加状态边沿、定时扫表、启动对账和迟到回执并发，验证同一自然终态不能再领取下一条；`ready` 或等待审批不是自然终态。另测只有发送能力、打断未验证、当前目标变化和仅浏览器离线。运行 `cargo test inject::queue`、`pnpm test tests/mobile/MessageComposer.test.tsx`。
- [ ] 有真实回合锚的来源使用逐回合派发；无法获得终态或有效终止锚的来源保留原有能力状态并按 D23 报告差距。日志／屏读证据触发项目探测纪律时先取活体样本。按共同 Rust 和 Windows 门禁校验受影响路径。
- [ ] **验收。** 至少对计划启用的来源出具自然结束、可接普通消息、单条出站和已收到的关联证据。无法证实则不声明合规、不扩大终止或发送能力，单列交用户裁决。定向测试通过。

### T14 · 问答卡共享骨架与过程状态

**依赖／文件。** T01、T05；不依赖 T12/T13。复用 `src/mobile/InteractiveCard.tsx`、`QuestionChoiceRow.tsx`。改 `src/mobile/QuestionCard.tsx`、`AsyncQuestionGroupCard.tsx`、`PendingRequestCard.tsx` 的呈现组合。新增 `src/mobile/QuestionNavigation.tsx`、`tests/mobile/QuestionNavigation.test.tsx`。皮肤、选项、进度与回执状态共享，各工具答题链路不移到展示组件。

- [ ] **红灯。** 整组默认纵排可查看全部题。宿主仅当前题可操作时逐题，导航不丢选择或自由文本。覆盖 radio、checkbox、Review、等待回执、失败、已答历史。保留 GET 初始化、动作回执纠偏、中止后重拉、不对位快照保守回退。运行 `pnpm test tests/mobile/QuestionNavigation.test.tsx tests/mobile/QuestionCard.test.tsx tests/mobile/AsyncQuestionGroupCard.test.tsx`。
- [ ] 逐来源迁移结构和样式，终端当前题由可对位屏读决定，协议题组由既有回执决定。符合条件的长题组再追加题目导航。只读历史不提供提交按钮。远程答题的旧行为和等待提示保持可观察。
- [ ] **验收。** 用一个终端逐题和一个协议整组，以同一骨架展示不同真实能力。验证窄屏和键盘焦点可达，手动切题、跳题失败和屏读纠偏在原语义下工作。没有由于共享样式导致的答错题、重复提交或丢答。定向用例通过。

### T15 · 取证并补齐可兼容的回合事实

**依赖／文件。** T00。先证据后代码，来源分别评审。Codex Desktop 核对 `src-tauri/src/services/codex_desktop_ipc/types.rs` 与其投影、`src/mobile/useCodexThread.ts`。ZCode 核对 `src-tauri/src/remote/content.rs` 和 ZCode 已有接入投影、`src/mobile/useZcodeControl.ts`。新建脱敏证据 `docs/engineering/evidence/remote-web-turn-grouping.md`，只有已有事实不够且经核实可提供时，才做一个兼容的来源投影分支。

- [ ] **事实验收。** ZCode、Codex 各列出能或不能可靠提供的字段：会话身份、回合稳定标识、活动归属、内容类别、真实终态、可选耗时。采样覆盖正常结束、终止、失败、等待用户、同一回合插话、子代理、历史页重排、实时重连。区分公开协议可供参考与兔维斯实际拿到的投影。通用消息按页重排的 `seq` 不可当稳定回合标识。
- [ ] **仅在需要时做兼容投影。** 已有源能证明事实但 Web 投影漏字段，新增可选事实并附旧客户端缺字段样本。红灯验证历史与实时对同一回合身份一致，未知不变成成功，分页重连不重复归组。按实际改动运行 `cargo test codex_desktop_ipc` 或 `cargo test remote::content`，各自的最小投影测试须通过。
- [ ] **验收。** 每个来源有可回溯样本、字段映射、版本范围、已知缺口和启用／不启用结论。没有任何已验证来源时仍能交付证据，T16 只做共享样板，产品继续逐条折叠，不能把模拟通过写成实际来源通过。

### T16 · 外层工作段和内层工具详情

**依赖／文件。** T02、T05、T06、T15；`src/mobile/SessionDetail.tsx` 装配在 T11/T14 的共享接入完成后合并。改 `src/mobile/message-fold.ts`、`SessionDetail.tsx`，新增 `src/mobile/TurnActivityGroup.tsx`、`tests/mobile/TurnActivityGroup.test.tsx`。按来源事实把稳定会话身份、回合标识和分段标识用作展开状态键。UI 不使用会话卡颜色猜回合。

- [ ] **红灯。** 用消息顺序 `[用户, 计划正文, 执行活动, 需审批, 最终正文]` 验审批与正文都在外层之外，外层可收纳对应活动，内层逐项可开。运行默认收起；完成后收起态保持收起，最终正文可读；手开不被刷新重置。模拟插话、子代理先结束、翻页、刷新重连和结果未知。运行 `pnpm test tests/mobile/TurnActivityGroup.test.tsx`。
- [ ] 由纯投影识别待显示的工作段并消费共用组件。批量开关只影响当前真实消息源和外层，内层状态保持。缺失时长省略，不用当前时间补已结束时长。无法可靠归属时原顺序、原逐条工具折叠继续使用。消息及操作卡仍按原方式处理。
- [ ] **验收。** 已验证来源的至少一个真实历史和实时样本一致。读历史时新增结果不抢滚动，不把等待或失败藏进折叠。逐工具详情、文件链接、复制、审批与问答原行为回归通过。对不覆盖的来源逐条列出原因，缺证不启用。

### T17 · 开发组件样板、整机组合验收和交接证据

**依赖／文件。** T01–T16 的已交付项，未获证据的来源按规定降级。新增本地开发样板 `src/mobile/dev/RemoteUiGallery.tsx`（只演示生产导出的组件，复用 T01 样例）及组合用例 `tests/mobile/RemoteUiReworkAcceptance.test.tsx`。若需开发入口，检查 `vite.config.mobile.ts` 与 `mobile.html` 的生产入口保持原样。总验收保存在 `docs/engineering/acceptance/remote-web-ui-rework.md`。发布资产同步留给正式发版流程。

- [ ] **组合用例。** 验配对后到甲，切看板及打开乙丙，打开设置再返回，保持名称、草稿与当前文件。用合法模型、只读、无能力三例查选项；打开历史只读无操作，新建只认正确上板身份。对问答、原生插队、插队降级、回合未知及无证据折叠逐项做最小烟雾。运行 `pnpm test tests/mobile/RemoteUiReworkAcceptance.test.tsx`。
- [ ] **浏览器／真机矩阵。** 同一固定会话比对浅深与昼夜皮肤，分别检查 `320px`、`360px`、`720px` 样板、平板、16:9 与 3:2 桌面、超宽、横屏软键盘、PWA 独立窗口、浏览器放大及减少透明度。核对触屏和键盘的焦点、切换、确认和退回。用现有开发环境复用真实组件，正式构建确认不包含仿真入口和夹具。
- [ ] **全量门禁。** `pnpm check && pnpm test && pnpm build:mobile`。有 Rust 项则执行共用 Rust 门禁和全量 `cargo test --features marker-helper -j 2`。对照中英文本、技术能力申报、残存旧入口和未支持设备。确认已有安全检查、配对吊销、SSE、发送／终止、文件访问和问答事实没有改变。
- [ ] **验收。** 独立子代理按总矩阵复验，逐任务核对 demo 差异及修复闭环。每个任务和每个已启用来源有通过证据、尺寸与版本。环境不可验证的项目清楚区分「未验」和「失败」，不当作通过。截图与回执留证须脱敏。按计划验收但不自行发版、提交、推送或部署。

## 规格覆盖与审阅交付

| 定稿章节 | 对应任务与证据 |
| --- | --- |
| §1 六态工作区、档位与返回 | T05、T06、T17。
| §2 看板三排序、两密度、置顶与组序 | T03、T04、T17。
| §3 视觉、内容排版与远程设置，§11 两端外观 | T01、T02、T07、T17。
| §4 对话两级折叠 | T15、T16、T17。
| §5 模块与数据边界，§6 验收，§7 拆分 | 本计划模块图、任务红绿和 T17；T00 固定授权的共同基线。
| §8 主位／队列／问答规范及组件样板 | T11、T12、T13-Z、T13-T、T14、T17。
| §9 会话选项与手机紧凑布局 | T08、T17。
| §10 新建和恢复历史 | T09、T10、T17。
| §12 已定范围、分歧及取证 | 本计划统一约束、T00、T15、T17。

**执行交接给原设计会话。** 交付目标分支和基线、实际 Git 状态及提交清单（如已获授权提交）、逐任务的改动／红绿测试／独立 demo 对照及复验链接、T17 总验收、未验来源与待裁决差异。由原设计会话据此集中进行设计与代码 review，执行结束不等同于 review 通过。

> **历史记录约定。** 本计划未按当前分支逐项更新复选框。当前完成度以设计说明书 §13 与各验收记录为准，剩余任务按[续作与验收计划](2026-11-28-remote-web-ui-rework-follow-up.md)执行。
