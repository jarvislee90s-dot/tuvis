# 远程 Web／PWA UI 精修与终端交互能力补齐设计

**适用范围**：本文记录远程 Web／PWA 及配对宿主在 2026-12-06 实机目测验收后拍板的两批迭代设计：**批次 A（前端 UI 界面与设置页精修）**与**批次 B（工具交互修复与 macOS 能力升级）**。本文不适用于桌面本机设置界面，也不是开工授权或逐任务执行计划。

## 0. 如何阅读本文和样板

| 标记 | 含义 | 如何验收 |
| --- | --- | --- |
| **必须照做** | 已确认的产品结构、可见行为、接口契约、状态或安全边界。除非再次裁决，不能为实现方便删掉或变更。 | 在生产入口看到对应行为，并核对正常、例外、降级和相邻状态。 |
| **样板示意** | 为说明结构、层级、配色倾向、字号比例或交互关系而使用的示例值、参考线稿（图 7 HTML 线稿）或静态样本。不能据此新增产品能力，也不要求逐像素复制。 | 对照示意所解释的结构与层次关系，不验示例文案、硬编码色值或演示控件是否照搬。 |
| **自由决定** | 达到既定通过线所用的实现手段。可以复用现有组件、调整 CSS token 命名、内部状态机或平台封装方式。 | 结果必须满足本文可见行为、可访问性及既有身份、鉴权与屏读权威源边界；不能用实现自由覆盖产品规则。 |

**依据和冲突**：先遵循 [项目总纲](../../MASTER-PLAN.md)（含 D20 按屏推进、D22 文件与权限边界）及「卡面状态权威源：屏读为准（2026-10-03 裁决）」。本文明确标为本轮修订的行为，以本文为本轮产品与工程口径；未列为变更的行为沿用 [2026-12-04 迭代设计](2026-12-04-remote-web-next-iteration.md) 与 [整体设计](2026-11-22-remote-web-workspace-ui-design.md)。若实现中发现与总纲冲突，停下向用户报告，不自行改总纲或悄悄缩水产品边界。

**本次裁决的替代范围**：

- **批次 A**：A1 细化前轮 W2 布局缩略图的视觉结构；A2 细化 W1 首页顶栏 7 按钮统一尺寸与触控目标；A3 统一甲｜乙与乙｜丙两根分隔条样式并移除常态/到限蓝色横杠；A4 收敛前轮 S3 内容字号与对话区视觉层级，彻底消除写死的固定 `11px`；A5 细化 S1/S2 的开关与选项组控件形态；A6 将 S4 设置页实时预览对齐正式工作区。
- **批次 B**：B1 扩展 ZCode `mode` 精确构建白名单纳入实机版本 `4.1.2.11125`（保留精确匹配与账本确认纪律）；B2 修订 macOS Claude Hook 策略，在 helper 存在时直启 helper（取代旧「非 Windows 一律 bash」回归锁），并补齐发送确认晚到对账清稿；B3 新增 macOS `screen_probe` 只读屏读底座，补齐此前 macOS 缺失的终端模式回读、滞留补回车与问答核验输入；B4 将 OpenCode／Claude Code／Kimi Code 终端提问卡由逐题即时发键升级为「远程整卷草稿 → 后端带核验串行提交」。

**状态和标签分开**：「已定」指本轮拍板要求，未必已完成实现；「待证」指仍需实机/版本协议核验的条目，不得跳过取证直接放行；「阻断」指受影响链路未过关前不得签收；「暂缓／后置」不计入本批交付，不等于撤回已有能力。下文 `A1–A6` 为批次 A（前端 UI 与设置页）需求编号，`B1–B4` 为批次 B（后端＋前端工具交互与 macOS 能力）需求编号，均为引用编号而非逐行编码顺序。

---

## 1. 批次 A：UI 界面与设置页精修（前端）

本批次不改动任何远程写通道、鉴权或后端协议，仅聚焦远程 Web／PWA 视觉一致性、阅读层级与设置页可用性。

### 1.1 布局切换、顶栏与分栏线（A1–A3）

| 编号 | 必须照做 | 样板示意 | 自由决定 |
| --- | --- | --- | --- |
| **A1 布局切换缩略图** | 采用已拍板的**方案 B（轻色相 + 微结构）**替代现有纯色矩形块（`src/mobile/App.tsx` `LayoutThumbnail`）：甲（看板）用靛蓝轻色相 + **3 条**卡片列表结构；乙（对话）用青绿轻色相 + **2 条**左右错开对话气泡结构；丙（详情）用琥珀／橙轻色相 + **1 条**标题横杠＋正文行结构，三者形成直观的「3 条 / 2 条 / 1 条横杠」相对层次与色相区分。保持现有 6 种组合（仅看板、仅对话、仅详情、看板＋对话、对话＋详情、三栏）及从左到右的甲→乙→丙顺序不变。 | 轻色相的明暗透明度与内部线条粗细需在浅色与深色主题下均可辨识；不锁定具体 RGB 色值。 | 可用内联 SVG 或纯 CSS 布局块实现，保持 `aria-hidden="true"` 与既有 `data-testid` / `data-panes` / `data-pane` 测试钩子不回归。 |
| **A2 看板页头 7 按钮统一尺寸** | 首页顶栏右侧 7 个按钮（`+` 新建、归档、布局切换、声音、明暗、语言、设置，`src/mobile/Board.tsx`）统一使用同一套顶栏按钮规范：视觉高度严格对齐左侧 Tuvis 徽标 `1.75rem`（标准根字号下 28×28 px），统一圆角、描边与键盘焦点态。语言按钮允许按文字宽度横向加宽，但**不得加高**。粗指针设备（触屏）统一保障 `44×44 px` 点击命中目标（可用伪元素或命中区扩展，不撑破桌面视觉高度）。 | 7 按钮在单行内水平中线对齐，不因图标字号、内边距或按钮文字行高产生锯齿状错位。 | 可抽取共享顶栏按钮样式类或基础组件；内部图标尺寸可微调以在 `1.75rem` 盒内居中，不改变按钮既有功能、禁用态与 `aria-label`。 |
| **A3 左右分栏线样式统一** | 甲｜乙（`src/mobile/BoardSplitHandle.tsx`）与乙｜丙（`src/mobile/SplitHandle.tsx`）统一为相同的居中中性细线与一致的 hover / focus / 拖动反馈。**移除常态蓝色抓手与到限蓝色横杠**，消除甲栏冗余右边框（避免与分隔线并排形成双线）。若统一两根分隔条的布局占位宽度，须同步更新 `src/mobile/workspace-layout.ts` 中的分栏度量常数，确保宽屏档位判定与限幅计算一致。 | 平时保持克制的中性细线，悬停或键盘聚焦时给出清晰的视觉强调但不喧宾夺主；到达拖拽上限/下限时不再亮起突兀的蓝色横杠。 | 居中细线实现方式与粗指针 `::before` 命中扩展方案自由决定；保留既有鼠标、触屏多指锁定与键盘方向键步进交互及 `aria-valuenow/min/max`。 |

**A1–A3 可观察的通过线**：

- **A1**：打开布局菜单，6 个选项右侧缩略图均按甲（靛蓝＋3 条）/ 乙（青绿＋2 条错开气泡）/ 丙（琥珀＋1 条标题与正文行）呈现，顺序严格左到右，昼夜模式均清晰可辨；无新增或缺失组合。
- **A2**：在 90% / 100% / 110% / 125% 界面倍率下测量首页顶栏 7 按钮的计算高度，均与左侧 Tuvis 徽标高度一致（误差 ≤ 1 px）；语言按钮在中文/英文切换时高度不变；触屏模拟下 7 按钮命中区均 ≥ 44×44 px。
- **A3**：在三栏布局下目测甲｜乙与乙｜丙两条分隔线粗细、颜色、hover 态与键盘焦点态完全一致；甲栏右侧无双线；拖到最小/最大宽时无蓝色横杠出现；`workspace-layout.ts` 单元测试全绿。

### 1.2 对话区极简文档风与统一阅读字号（A4）

| 编号 | 必须照做 | 可观察的通过线 |
| --- | --- | --- |
| **A4.1 极简折叠行** | 采用已拍板的**方案 A（极简文档风，借鉴 ZCode）**：思考过程与工具调用折叠行去掉 `.fold-toggle` 的重蓝框（`--control-edge`）与嵌套双框，改为「展开箭头 + 轻量摘要」的单层透明折叠行。悬停给微浅中性底色，键盘聚焦保留清晰焦点环。**禁止淡化审批卡、问答卡、错误态或待人工核对提示的视觉权重**。 | 对话流中连续出现多条思考/工具折叠行时，界面无蓝框堆叠与嵌套双框；展开与收起动作、全展/全收按钮联动与既有拷贝能力保持完整；审批/问答/错误卡视觉层级明显高于普通过程行。 |
| **A4.2 用户气泡与行内代码底色** | 用户消息气泡改用独立浅中性底色 token（取代 `bg-[var(--btnp)]/15` 导致的偏深灰）；正文行内 `code` 改用独立极浅灰底色 token（取代复用边框基色 `--cb` 导致的深灰）。两枚 token 均须在白天与夜间皮肤下独立调优，保证正文对比度可读。 | 浅色模式下用户消息气泡呈柔和浅中性底，不显脏灰；行内代码底色轻盈柔和且与正文文字有清晰对比；深色模式下同样层次分明、不刺眼、不融进背景。 |
| **A4.3 统一阅读字号与消灭固定 `11px`** | 保持「界面大小（`rem`）」与「内容字号倍率（`R ∈ {0.5, 0.75, 1, 1.25}`）」两条缩放轴**完全独立、绝不叠乘**。阅读区内正文、用户消息、代码块统一使用主阅读字号基线 `14px × R`；思考过程、工具摘要、参数与结果统一使用次级阅读字号（如 `13px × R`）。**彻底消灭写死的固定 `11px`**：代码块头部语言/操作条、工具参数标签、计划标签等阅读区元信息全部改为随 `R` 缩放的元信息字号变量。顶栏与外围操作控件仍只随界面大小缩放，不受 `R` 影响。 | 在四档内容字号（50% / 75% / 100% / 125%）下，正文、用户气泡、代码块字号严格同基线同步缩放；思考/工具摘要/参数/结果同步缩放；源码与计算样式中阅读区内不再出现写死的 `11px`；切换界面大小时阅读区内容字号不被二次叠乘。 |

### 1.3 设置页控件形态与实时预览对齐（A5–A6）

| 编号 | 必须照做 | 样板示意 | 自由决定 |
| --- | --- | --- | --- |
| **A5 滑动开关与扁平选项按钮** | 对齐图 7 HTML 线稿方向：①「提示音」与「上传附件」从 `.ui-button` + 勾号改为左右滑动的轨道式 Toggle Switch，保留 `role="switch"`、`aria-checked`、键盘 Space/Enter 切换与粗指针触控目标，**删除冗余的 `aria-pressed`**；关闭「上传附件」仍只控制新入口显隐与拦截，不移除已选附件、不改后端权限边界。② 设置页 `ChoiceGroup` 改为扁平变体，**去掉 `.ui-tab` 选中态的 `inset 0 -2px 0 var(--accent)` 立体底线**，保留细描边、柔和浅蓝选中底与键盘焦点环。 | 轨道开关有清晰的开/关位移动画或瞬时位移（尊重 `prefers-reduced-motion`）与色差区分；扁平选项按钮组在浅色与深色下均可一眼区分当前选中项。 | 轨道尺寸、圆球偏移与过渡时长自由决定；`ChoiceGroup` 扁平变体可作为组件 prop 或设置页专用修饰类实现，不影响其他页面的 Tab 语义控件。 |
| **A6 设置页实时预览对齐正式工作区** | ① **看板预览**：展示至少 **2 张静态卡片（Claude + ZCode）**，分别套用各自真实的昼夜品牌配色与「品牌点缀」规则，使切换品牌点缀与明暗模式时差异立即可见。② **对话预览**：复用 A4 落定后的极简透明折叠行与浅灰用户气泡样式，不再使用旧蓝框或旧深灰气泡。③ **文件预览**：修正容器底色为 `--pg`（取代错用的看板底色 `--surface-board`），并复用正式 `.md-body` 渲染包含 H1、H2、无序/有序列表与行内代码的双语（跟随当前界面语言）静态 Markdown 样例；同时收窄 `.remote-preview-file > h3` 等标题选择器，避免污染 Markdown 正文内的 H3 样式。 | 预览区三块仍遵循前轮 S4「空间足横向并排、不足按看板→对话→文件纵向堆叠」布局；静态卡片文案与 Markdown 示例文案仅作示意。 | 预览数据使用静态常量，不挂载真实轮询或写操作；允许抽取只读样式原语与正式工作区共享，确保后续改样式不漂移。 |

**A5–A6 可观察的通过线**：

- **A5**：DOM 检查确认「提示音」「上传附件」均有 `role="switch"` 与正确的 `aria-checked`，不存在 `aria-pressed`；键盘 Tab 聚焦后按 Space/Enter 可翻转；设置页所有 `ChoiceGroup` 选中项计算样式不含 `inset 0 -2px 0` 立体底线阴影。
- **A6**：设置页实时预览内同时出现 Claude 与 ZCode 两张卡片，切换「品牌点缀」与昼夜模式时两卡配色按各自品牌规则实时联动；对话预览与正式对话区折叠行/用户气泡视觉一致；文件预览底色等于 `--pg`，Markdown H1/H2/H3、列表与行内代码渲染样式与正式文件预览一致，且切换中/英文时样例文案同步切换。

---

## 2. 批次 B：工具交互修复与 macOS 能力升级（后端 + 前端）

本批次触及配对宿主后端（Rust）与远程前端（React/TS），严格遵守「屏读为准」「不猜不假报」「禁固定延时盲发」三条工程红线。

### 2.1 B1 · ZCode 协作模式恢复（回归修复）

**实证依据**：本机实测 `/Applications/ZCode.app/Contents/Info.plist` 版本为 `4.1.2.11125`，未命中 `src-tauri/src/services/zcode_control/capability/key.rs` 现有精确白名单（`3.16.2.8769` 全量 shipped / `3.17.2.9661` mode-only 接口候选）；同时 `src-tauri/src/services/zcode_control/capability/resolver.rs:89-94` 对 `Capability::Mode` 专门短路——`shipped.is_none()` 时直接返回 `closed(codes::NEEDS_EVIDENCE)`，导致协作模式入口被封死。

| 编号 | 必须照做 | 可观察的通过线 |
| --- | --- | --- |
| **B1.1 协议取证与精确白名单扩展** | 先复核 ZCode `4.1.2.11125` 宿主侧 `switchCollaborationMode` 协议与方法形状证据；确认后按仓内 `3.17.2.9661`（`MODE_INTERFACE_BUILD`）先例，将 `capability/key.rs` 的 mode-only 精确构建白名单扩展为多版本列表并纳入 `4.1.2.11125`。**严禁将白名单改为版本前缀或模糊范围匹配**；保留首次真实切换经账本（`CapabilityLedger`）确认的既有纪律，不把新 build 直接冒充成全量 shipped 确认。 | 在 `4.1.2.11125` 的 macOS ZCode 会话中，`Capability::Mode` 解析结果不再因白名单缺失直接短路为 `needs_evidence`，而是进入接口候选并在首次成功切换后记入对应 5 元组 key 的账本；未知 build（如伪造 `4.9.9.99999`）仍严格返回 `needs_evidence`。 |
| **B1.2 前端 `needs_evidence` 文案分流** | 前端针对 ZCode 能力关闭原因码 `needs_evidence` 提供独立提示文案（如「当前 ZCode 版本尚未收录该能力，等待版本核验」），与「当前状态需在终端侧确认/操作」明确区分，避免用户误以为是终端弹框阻塞或权限未开。 | 当 `mode` 或其他能力返回 `needs_evidence` 时，界面显示的提示明确指向版本待核验而非「请在终端确认」；中英双语 `zh.json` / `en.json` 同步补齐。 |

### 2.2 B2 · Claude macOS Hook 启用 helper + 发送确认晚到对账清稿

**实证依据**：`src-tauri/src/monitor/hooks.rs:285-316` 的 `hook_command_spec_for_impl` 此前仅在 `windows_semantics == true` 时为 Claude 启用 helper，macOS 走了 bash 脚本回退路径，导致 `tool_name="AskUserQuestion"` 与 `tool_input` 结构化载荷在事件通道中丢失，进而被裸审批标记压住。同时，直发确认依赖易被挤出的最近 20 条无基线快照，叠加前端缺少晚到对账，导致消息实际已送达终端却在输入框残留草稿。

| 编号 | 必须照做 | 可观察的通过线 |
| --- | --- | --- |
| **B2.1 macOS Claude Hook 直启 helper** | 修改 `src-tauri/src/monitor/hooks.rs` 中 `hook_command_spec_for_impl`：对 `"claude"`，**不再以 `windows_semantics == true` 为前提**——只要 `~/.tuvis/bin/tuvis-hook-listener` helper 路径存在（`Some(h)`），macOS 与 Windows 均直启 helper；仅当 helper 缺席（`None`）时回退为 bash 脚本形态。同步更新既有回归锁测试 `unix_semantics_keep_bash_form_without_windows_field`（将 Claude + helper 存在拆为直启 helper 断言，保留 Claude + 无 helper 回退 bash 与 Codex unix 行为不变的断言）。 | 在已安装 helper 的 macOS 环境下注册 Claude Hook，生成的配置命令指向 `tuvis-hook-listener`；Claude 发起 `AskUserQuestion` 时，事件载荷完整保留 `tool_name="AskUserQuestion"` 与 `tool_input`，远程端准确呈现问答卡而非裸审批卡；删除/隐藏 helper 后重新注册仍安全回退 bash。 |
| **B2.2 macOS helper 随包分发核查** | 本轮工程实现与发包检查清单须显式核对 macOS 正式构建产物（`tauri.conf.json` / 打包脚本）是否随包分发 `tuvis-hook-listener` 并落盘至 `~/.tuvis/bin/tuvis-hook-listener`（含可执行权限）；若构建链路缺失，须作为批次 B 的阻断项补齐，不得仅靠开发者本机手工编译文件蒙混过关。 | 发包产物检查或隔离启动验证中，空 `TUVIS_HOME` 首次初始化即可检出可执行 helper 并成功写入 Claude Hook 配置。 |
| **B2.3 后端发送确认窗口与基线改进** | 改进 `src-tauri/src/inject/confirm.rs` 的直发确认判定：建立发送前基线（如发送前已有用户消息计数/锚点时间戳或尾部游标，不再仅靠易被高产回合挤出的最近 20 条无基线快照），结合原有去签名尾戳（`stamp_of`）命中新出现的用户消息。清晰维持三态区分：**已送达（Delivered）** / **已注入未确认（Submitted，如屏读无滞留草稿或探针窗尽未证实失败）** / **确定未发送（Failed，如注入本身失败或滞留补回车复查仍未中）**。 | 高产工具调用回合后立即发送普通消息，不会因最近 20 条被工具输出挤出而误判未确认；真实写入失败返回明确失败态，已入终端缓冲但会话文件延迟落盘返回 `Submitted` 而非谎报失败。 |
| **B2.4 前端草稿版本化与晚到对账清稿** | `src/mobile/MessageComposer.tsx` 为每次提交赋予单调递增的提交草稿版本（`draftVersion` / `submissionId`）及对应正文指纹。当提交返回「已注入未确认（Submitted）」时，暂保草稿并展示中性待核对提示；随后若 `SessionDetail` 轮询/SSE 对话流刷出匹配本次提交的已送达用户消息，**自动清掉本次提交草稿并将状态收敛为已确认**。**核心保护不变式**：若用户在此期间已编辑输入框（当前草稿版本已递增或内容已变化），晚到对账**只能将旧提交状态收敛为已确认，绝不允许清空或覆盖用户后续新输入内容**。 | 复现「后端返回 Submitted、2–5 秒后对话流刷出该条用户消息」场景：① 用户未再输入时，输入框自动清空、待核对横幅消退；② 用户已键入新文字时，新文字原样保留，仅旧提交横幅消退。 |

### 2.3 B3 · macOS 终端只读屏读 `screen_probe` 底座（一石三鸟）

**设计定位**：在 `src-tauri/src/inject/` 下补齐与 `windows_console.rs` 语义对等的 `cfg(target_os = "macos")` 只读屏读底座，向 `mode.rs`、`confirm.rs`、`approve.rs`、`question.rs` 提供统一的平台无关屏读抽象，不破坏 Windows 现有实现。

| 编号 | 必须照做 | 可观察的通过线 |
| --- | --- | --- |
| **B3.1 宿主分发与权限降级** | 新增 macOS 只读屏读模块（如 `src-tauri/src/inject/macos_console.rs` 或在 `inject/` 内统一导出 `screen_probe` 抽象），按目标会话的 `tty → 宿主` 精确分发：① **Terminal.app**：通过 AppleScript `get contents of selected tab` 读取目标 tty 对应标签内容（实测延迟约 80–100 ms，须设单次调用硬超时防止挂死，且限定匹配 tty 不误读其他窗口）；② **iTerm2**：通过 AppleScript `get contents of current session`（按 tty 匹配会话）；③ **tmux**：通过 `tmux capture-pane -p -t <pane>` 读取。**严格降级红线**：无 Automation 权限、tty 无法映射、进程已退出、AppleScript 超时或返回异常时，一律返回 `None` 走现有 `Unavailable` 降级——**绝不可把屏读失败伪装成「无滞留」「Default 档」或「已切档」**。 | 在 Terminal.app / iTerm2 / tmux 三种宿主下均能读回真实终端文本行；拒绝 macOS Automation 权限或传入无效 tty 时，调用在有界超时内返回 `None`，不阻塞主线程、不谎报成功。 |
| **B3.2 解锁能力 ①：三家模式回读与写后核验** | 在 macOS 接通 `screen_probe` 后，对 OpenCode、Kimi Code、Claude Code 开启模式回读与写后核验（`src-tauri/src/inject/mode.rs`）：<br>- **OpenCode**：复用现有 `Build / Plan` 底栏解析；<br>- **Kimi Code**：放宽底栏解析规则，兼容实机无冒号形态（如 `plan ... thinking` 底栏）；<br>- **Claude Code**：补充底栏短标签结构化匹配，**严格限定在底栏区域匹配（如末 N 行状态栏结构），严禁整屏裸搜 `auto` / `plan mode` 等易被正文污染的词**。 | macOS 实机下，三家工具在远程端可准确回显当前模式档位，点击切档后经屏读核验更新显示；正文对话里故意出现 `plan mode` / `auto` 字样不会触发 Claude 误判；屏读不可用时仍如实显示「请人工核对」。 |
| **B3.3 解锁能力 ②：Kimi（macOS）滞留自动补回车闭环** | 在 `tool × os` 门控下（**严格限定仅 `kimi` 与 `codex`**）激活 `src-tauri/src/inject/confirm.rs` 既有滞留恢复闭环：直发超时未在会话文件命中 → `screen_probe` 用 16 字符尾探针判定文本是否滞留在输入行 → 仅当确认滞留时**补按一次 `enter`** → 复查 3 秒。**双禁令**：① 绝不盲目重发整条正文；② 绝不对 `claude` 或 `opencode` 触发补回车（防止误触菜单/多提交）。 | macOS Kimi 复现正文滞留输入行未提交时，后端仅补发一次 Enter 并在 3 秒复查命中后收敛为已送达；对 `claude` / `opencode` 即使超时也绝不发出额外 Enter；无屏读权限时不盲补 Enter。 |
| **B3.4 解锁能力 ③：macOS 审批与问答屏读核验** | 将 macOS `screen_probe` 接入既有审批与问答屏读回执通道（GET 初始化纠偏 + 交互动作后延迟核对），遵循「卡面状态权威源：屏读为准」。 | macOS 环境下刷新页面或终端手动操作后重进，问答/审批卡能依据真实屏读对位或降级，不再恒定返回 `screen: null`。 |

### 2.4 B4 · 终端提问卡升级为「远程整卷草稿 → 后端带核验串行提交」（首批 3 家）

**首批范围**：**OpenCode、Claude Code、Kimi Code**（Codex CLI 明确后置，见 §6）。

#### 2.4.1 交互与接口契约

| 编号 | 必须照做 | 可观察的通过线 |
| --- | --- | --- |
| **B4.1 前端整卷草稿交互** | `src/mobile/QuestionCard.tsx` 对首批 3 家统一升级为 ZCode 式的**远程整卷草稿填写**：用户可在远程页自由浏览全部题目、完成单选／多选／自由文本填写（本地草稿状态，期间不向终端发键），答完全部必填题后点击一次「提交」，发起批量提交请求。提交中按钮锁定防重入；若返回部分完成或异常停住，卡面明确展示「已执行到第 K 题 / 停住原因 / 当前终端状态」，允许用户到终端核对，**不自动一键重放整个问卷**。 | 在 OpenCode / Claude Code / Kimi Code 多题问卷中，切换题目、改选单选/多选、输入自由文本均不触发后端发键请求；点击一次「提交」才发出唯一一次 `POST /session-question/submit-batch`。 |
| **B4.2 新增批量提交端点契约** | 后端新增 `POST /session-question/submit-batch`（走既有远程配对鉴权与会话路由），请求体至少包含：`session_key`（目标会话标识）、`question_id` / `questionnaire_anchor`（问卷身份锚点，防提交到过期或已切换的问卷）、`answers`（按题序排列的作答列表：单选索引、多选索引集、可选自由文本）。响应体至少包含：`status`（`submitted` / `stopped` / `unavailable` / `rejected`）、`completed_count`、`total_count`、`stopped_at_index`、`reason_code`、`screen`（停住或完成时的最新屏读快照）。 | 端点鉴权与既有 `/session-question/*` 一致；问卷锚点不匹配直接 `rejected` 且零发键；成功与中途停住均返回结构化进度与最新屏读快照。 |

#### 2.4.2 后端串行执行与三家专属约束

| 编号 | 必须照做 | 可观察的通过线 |
| --- | --- | --- |
| **B4.3 带核验串行状态机（严禁固定延时盲发）** | 后端在单会话互斥锁内按题串行驱动既有按键阶段机，严格遵循总纲 D20：**严禁固定延时盲发整套按键**。每一步必须满足闭环：① **发键前校验**：通过 `screen_probe` 核验当前仍在同一份问卷且位于预期题目（身份对位）；② **发键后核验**：发键后轮询 `screen_probe` 核验目标状态（目标题到达 / 多选勾选态翻转 / 自由文本已上屏——长文本给予充裕的有界等待预算而非固定短延时或死等）；③ **终页提交核验**：全部题目完成后核验已到达 Confirm / Review 页再执行最终提交并核验离页；④ **异常即停**：任一步核验超时、题干失配或勾选态不符，**立即停住并回报已执行进度与当前屏读态，严禁盲目重放多选切勾（toggle 非幂等）**。 | 注入脚本化测试验证：当某一步模拟屏读卡住或题干不匹配时，执行器立即中止后续发键，不向终端发送剩余题目或最终回车，返回准确的 `stopped_at_index` 与 `reason_code`；多选勾选步绝不因超时而重试同一 toggle 键。 |
| **B4.4 OpenCode 专属约束** | ① 修正单选留页判定（区分单选选中后是否自动翻页或留页需切题）；② 按目标页身份验收 Tab 切题（不盲数 Tab 次数）；③ 自由文本长内容须经屏读核验上屏后再离开当前题；④ 全部完成后在 Confirm 页核验并提交。 | OpenCode 多题（含单选＋多选＋长自由文本）整卷一次提交后，终端各题作答与草稿一致并成功离开 Confirm 页。 |
| **B4.5 Claude Code 专属约束** | ① 前置依赖 B2.1（Hook `tool_name="AskUserQuestion"` 与 `tool_input` 完整）及单选当前题屏读核验修复；② 严格区分**单选自动翻页**、**多选留页**（需显式切题）与**自由文本行内编辑**三种 TUI 行为；③ 全部题目完成后在 Review 页核验并提交。 | Claude Code 多题混合问卷（单选＋多选＋自由文本）整卷提交后，单选不因多发一次切题而跳过下题，多选勾选准确，最终在 Review 页提交成功。 |
| **B4.6 Kimi Code 专属约束** | ① 多题单选**不可假设 `N → N+1`**（实机可能跳过已答题或按自身规则跳转），每步必须根据屏读真实落点定位当前题再决定下一步；② 多题自由文本严格保持既有**「不代发确认键」安全约束**（或按实机核验边界在写完自由文本后交由用户确认/走明确安全收口），不得越界盲敲确认键导致提前交卷。 | Kimi Code 多题问卷中，即使终端跳题也能按实际落点继续对位或安全停住；多题自由文本不触发违规代发确认键。 |
| **B4.7 无屏读保守降级** | 当宿主无可用屏读时（例如 macOS 未授权 Automation、未知终端宿主或 `screen_probe` 不可用），**禁止提供自动整卷提交**：`POST /session-question/submit-batch` 直接拒绝返回 `unavailable`，前端 `QuestionCard.tsx` 明确降级为只读展示题目并提示「当前终端不支持屏读核验，请在终端中作答」，不承诺自动整卷。 | 关闭 macOS Automation 权限后打开任一 3 家终端问答卡，前端显示只读提示且提交按钮不可用；直接调用批量提交端点返回 `unavailable` 且零按键注入。 |

---

## 3. 文件级影响清单与模块边界

以下清单界定两个批次预期触达的文件与模块边界，供后续实现与 `test-engineer` 拆解任务（实现时可在不突破模块边界的前提下微调内部辅助模块）：

### 批次 A（纯前端，零后端改动）

| 涉及文件（相对仓库根） | 职责与改动要点 | 对应条目 |
| --- | --- | --- |
| `src/mobile/App.tsx` | 改造 `LayoutThumbnail` 为方案 B（甲 3 条靛蓝 / 乙 2 条青绿错开气泡 / 丙 1 条琥珀标题+正文），保留 6 组合与顺序 | A1 |
| `src/mobile/Board.tsx` | 统一首页顶栏右侧 7 按钮尺寸规范至 `1.75rem`，语言按钮横向自适应不加高，粗指针保障 44×44 px 命中区 | A2 |
| `src/mobile/BoardSplitHandle.tsx`、`src/mobile/SplitHandle.tsx`、`src/mobile/workspace-layout.ts` | 统一两根分隔条居中细线与 hover/focus 反馈，移除常态/到限蓝色横杠与甲栏冗余右边框；同步分栏度量常数 | A3 |
| `src/mobile/mobile.css`、`src/mobile/TurnActivityGroup.tsx`、`src/mobile/AnswerBubble.tsx`、`src/mobile/message-render.tsx`、`src/mobile/SessionDetail.tsx` | 落地极简文档风折叠行、独立用户气泡浅中性底色 token、独立行内 `code` 极浅灰底色 token；收敛阅读字号规则并消除阅读区固定 `11px` | A4 |
| `src/mobile/RemoteSettings.tsx`、`src/mobile/mobile.css` | 「提示音」「上传附件」改轨道 Toggle Switch（去 `aria-pressed`）；`ChoiceGroup` 改扁平变体（去立体底线）；实时预览对齐（双品牌卡片、A4 对话样式、`--pg` + `.md-body` 双语 Markdown、收窄 `.remote-preview-file > h3`） | A5、A6 |
| `src/i18n/locales/zh.json`、`src/i18n/locales/en.json` | 补齐/同步预览双语 Markdown 样例与必要无障碍文案，过 `pnpm check:i18n` | A6 |

### 批次 B（后端 Rust + 前端交互）

| 涉及文件（相对仓库根） | 职责与改动要点 | 对应条目 |
| --- | --- | --- |
| `src-tauri/src/services/zcode_control/capability/key.rs`、`resolver.rs` | 扩展 mode-only 精确构建白名单纳入 `4.1.2.11125`（先补协议证据），保持未知 build 保守返回 `needs_evidence` | B1 |
| `src/mobile/ZcodeControlPanel.tsx`（及对应提示组件）、`src/i18n/locales/{zh,en}.json` | `needs_evidence` 提示文案与「终端侧确认」分流，双语同步 | B1 |
| `src-tauri/src/monitor/hooks.rs`（及发包配置核查） | `hook_command_spec_for_impl` 对 Claude 有 helper 时跨平台直启 helper、无 helper 回退 bash；更新回归锁测试；核查 macOS helper 随包分发 | B2 |
| `src-tauri/src/inject/confirm.rs`、`src/mobile/MessageComposer.tsx`、`src/mobile/SessionDetail.tsx` | 后端发送确认加基线与三态区分；前端草稿版本化 + 晚到对账自动清稿（不误清后续新输入） | B2 |
| `src-tauri/src/inject/macos_console.rs`（新增）、`src-tauri/src/inject/mod.rs`、`mode.rs`、`confirm.rs`、`approve.rs` | 新增 macOS 只读 `screen_probe`（Terminal.app / iTerm2 / tmux）；放宽 Kimi 底栏解析、补 Claude 底栏限定匹配；`kimi`/`codex` 门控下激活 macOS 滞留补回车闭环 | B3 |
| `src-tauri/src/inject/question.rs`、`question_screen_oc.rs`、`src-tauri/src/remote/api.rs`（及路由层） | 实现 `POST /session-question/submit-batch` 与带屏读核验的串行提交状态机（OpenCode / Claude Code / Kimi Code 三家专属规则与无屏读降级） | B4 |
| `src/mobile/QuestionCard.tsx`、`src/mobile/api.ts` | 首批 3 家提问卡升级为整卷草稿填写＋单次批量提交，展示中途停住进度与无屏读只读降级提示 | B4 |

---

## 4. 关键设计权衡与风险清单

### 4.1 设计权衡（Trade-off）

| 决策点 | 选择方案 | 放弃方案 | 权衡理由 |
| --- | --- | --- | --- |
| **A4 折叠行与字号体系** | 单层透明折叠行 + 独立 `R` 倍率（主 14px / 次 13px，去固定 `11px`） | 保留蓝框或给元信息硬编码小字号 | 蓝框在密集工具调用下造成严重视觉噪音；固定 `11px` 在大字号档（125%）下破坏阅读一致性，且需严守界面倍率与内容字号不叠乘。 |
| **B1 ZCode 白名单策略** | 扩展 mode-only 精确构建白名单（纳入 `4.1.2.11125`）+ 账本首次确认 | 按主版本前缀（如 `4.*`）模糊放行 | ZCode 桌面端协议随版本演进存在无预告变更风险，精确构建 + 账本确认是总纲与既有 `capability` 设计的安全防线，代价仅为大版本升级后补一次取证登记。 |
| **B2 Claude macOS Hook** | helper 存在直启 helper，缺失回退 bash | 强依赖 helper 缺失直接不注册 | 既彻底修复 `AskUserQuestion` 载荷丢失，又保留开发环境或异常缺包时的最低限度状态上报兜底，零回归。 |
| **B3 macOS 屏读实现** | 按 `tty → 宿主` 分发（Terminal.app / iTerm2 / tmux），失败返回 `None` | 通过无障碍树（AXUIElement）全局抓取或默认成功 | AppleScript / `tmux capture-pane` 针对目标 tty 语义清晰、延迟可控（80–100 ms）且权限边界明确；失败严格降级 `Unavailable` 避免假阳性误操作。 |
| **B4 串行批量提交容错** | 任一步屏读核验失败即刻停住并回报进度，禁止重放 | 失败后自动从头重试或固定延时盲发 | 多选 toggle 与单选自动翻页均非幂等，盲目重试会翻转已勾选状态或误交卷；即停＋回报真实屏态是唯一安全策略。 |

### 4.2 风险清单

1. **macOS Automation 权限弹窗与阻塞风险（B3/B4）**：首次调用 AppleScript 读取 Terminal.app / iTerm2 时系统可能弹出授权框或拒绝。**缓解**：所有 AppleScript 调用须在后台阻塞池执行并设硬超时，失败立即返回 `None` 走降级，绝不卡死 HTTP/IPC 线程。
2. **macOS 正式包遗漏 `tuvis-hook-listener`（B2）**：开发机本地可能已有二进制导致测试通过，但正式安装包漏打。**缓解**：在批次 B 隔离签收中强制检查空环境打包产物与安装脚本。
3. **Claude 底栏模式正则误匹配（B3）**：若匹配范围过宽，对话正文中的 `plan mode` / `auto` 会导致模式抖动。**缓解**：限定仅解析终端底部状态栏行且带结构化边界特征，补齐含干扰正文的单测夹具。
4. **Kimi / OpenCode 实机 TUI 细节漂移（B4）**：不同终端宽窄或版本下，长文本折行、跳题顺序或 Review 页提示可能存在细微差异。**缓解**：所有解析器纯核与状态机驱动均通过脚本化屏读序列覆盖正常、跳题、折行、超时停住四类场景，并在二次签收中完成三家实机逐项验证。
5. **前端晚到对账误清用户新输入（B2）**：轮询刷出旧消息瞬间若用户已开始输入下一条，极易丢字。**缓解**：以不可变提交版本/指纹比对，对账成功前先核对当前输入框内容与版本未变更，否则仅消退状态横幅、不动输入框。

---

## 5. 分批验证、测试要点与两次签收口径

为降低回归半径，本轮按 **批次 A → 批次 B** 分批实施、分批验证，并执行「隔离签收 + 真机端到端签收」两次签收纪律。

### 5.1 测试要点（供 `test-engineer` 设计测试）

- **批次 A（前端单元 + DOM/样式断言 + 视觉回归）**：
  - `LayoutThumbnail`：6 组合 × `data-panes` 顺序 × 甲 3 条 / 乙 2 条 / 丙 1 条结构节点断言。
  - `Board` 顶栏 7 按钮：同一高度规范、语言切换不增高、粗指针触控区样式、无障碍名称与键盘焦点。
  - `BoardSplitHandle` / `SplitHandle` / `workspace-layout.ts`：统一占位宽后的三档阈值与限幅单测；DOM/样式无常态蓝色抓手与到限蓝色横杠。
  - 对话区阅读与字号：`TurnActivityGroup` 折叠行无 `.fold-toggle` 蓝框与嵌套双框；审批/问答/错误卡权重未降；四档内容字号（50/75/100/125%）与界面大小（90/100/110/125%）独立不叠乘；阅读区零固定 `11px`。
  - `RemoteSettings`：两开关 `role="switch"` + `aria-checked` 且无 `aria-pressed`；`ChoiceGroup` 无立体底线；实时预览含 Claude + ZCode 双卡、A4 折叠行与气泡、文件区 `--pg` 底色及 `.md-body` H1/H2/H3/列表/行内代码渲染；`pnpm check:i18n` 与 `pnpm check` 全绿。
- **批次 B（Rust 单元/集成 + 前端单测 + 协议/屏读夹具）**：
  - B1：`capability/key.rs` 与 `resolver.rs` 覆盖 `3.16.2.8769` / `3.17.2.9661` / `4.1.2.11125` / 未知 build 四类用例；前端 `needs_evidence` 与终端确认文案区分单测。
  - B2：`hooks.rs` 覆盖 macOS Claude 有 helper（直启）/ 无 helper（回退 bash）/ Codex unix 不变；`confirm.rs` 覆盖高产回合基线命中与三态分诊；`MessageComposer.tsx` 覆盖晚到对账自动清稿（未再编辑）与保护新输入（已编辑不清空）两条核心用例。
  - B3：macOS `screen_probe` 宿主分发与失败返回 `None` 降级单测；`mode.rs` 覆盖 Kimi 无冒号底栏、Claude 底栏限定匹配（含正文干扰词反例）；`confirm.rs` 覆盖 `kimi`/`codex` 补一次回车与 `claude`/`opencode` 禁补回车门控。
  - B4：`POST /session-question/submit-batch` 协议鉴权、锚点失配拒绝、无屏读返回 `unavailable`；脚本化屏读序列驱动 OpenCode / Claude Code / Kimi Code 三家完整通过与中途失配即停（零重放多选 toggle、Kimi 不代发确认键）；`QuestionCard.tsx` 草稿态零发键、单次提交、中途停住进度展示与只读降级。

### 5.2 两次签收口径

1. **第一次：隔离签收（分批执行）**：
   - 批次 A 完成后先做一次前端隔离签收：`pnpm check`、`pnpm check:i18n`、前端测试全绿、桌面/手机窄宽屏及昼夜主题截图核对，并由 `code-reviewer` 审查。
   - 批次 B 完成后做后端＋前后端联调隔离签收：`cargo test`、`cargo clippy`、`pnpm check`、新增协议与状态机测试全绿、发包 helper 检查通过、并由 `code-reviewer` 审查。
   - 隔离验证禁止触碰真实用户账本（`~/.tuvis/tuvis.db`）或真实工作会话。
2. **第二次：真机端到端签收（用户实机验证）**：
   - 在同一候选版本上，由用户在真实 macOS 宿主、真实终端（Terminal.app / iTerm2 / tmux）、真实 ZCode `4.1.2.11125`、Claude Code、OpenCode、Kimi Code 与手机／浏览器端逐项核对：
     - 批次 A 六项视觉与设置页实时预览；
     - B1 ZCode 协作模式恢复与真实切档；
     - B2 Claude `AskUserQuestion` 正确成卡与晚到对账清稿；
     - B3 macOS 三家模式回读、Kimi 滞留补回车与无权限安全降级；
     - B4 OpenCode / Claude Code / Kimi Code 整卷问答一次提交与异常停住行为。
   - 按「工具 × 平台 × 终端宿主 × 读写通道」记录签收结论，明确区分「已验」「降级已验」「未运行」。
   - **仅通过第一次隔离签收不得合并**；须待用户确认端到端签收通过后，方可进入合并与后续流程。本文不授权任何 Agent 自行提交、合并、推送或发布。

---

## 6. 本轮明确不做 / 后置事项

- **Codex CLI 多题整卷提交与异步问答（后置）**：因 Codex CLI 无独立 Review 页（末题提交即交卷）、多选与多题 notes 门禁尚未开放，且 `request_user_input_async` 当前为只读投影，结构差异明显，不纳入 B4 首批范围。该事项已单独建单跟踪：[GitHub Issue #215](https://github.com/jarvislee90s-dot/tuvis/issues/215)。
- **前轮已明确暂缓的边界继续保持**：macOS 远程新建会话、TIFF 内嵌解码、归档宿主文件预览、扩充 ZCode 未知版本首写协议等仍沿用 [2026-12-04 迭代设计](2026-12-04-remote-web-next-iteration.md) 口径，不借本轮精修顺手夹带。
- **桌面端本机 UI**：批次 A 所有视觉与控件改动仅作用于远程 Web／PWA，不修改 Tauri 桌面主窗口本机设置与样式。
