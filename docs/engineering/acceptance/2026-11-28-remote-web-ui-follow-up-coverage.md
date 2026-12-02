# 远程 Web 第二阶段生产设计覆盖表

> 行动基线：`c5fe10533ede68c41e5e6b285e2d9854bcca8eee`；生产代码基点：`b4e144ebf25d0098ea882f2e81b37c872d0bc67c`。
> 本表按 Follow-up §13 建立。状态严格区分「未实现」「已实现未验」「失败」「按设计降级」「明确延期」「通过」「待裁决」。历史 T00–T17 / F01–F10 只用于定位，不作为当前 HEAD 的通过证据。
> 最终验证对象：**本文件所在的最终 HEAD**。完整 SHA、最终全量命令退出码、工作区状态与 bundle 校验见仓外 `/mnt/tos/workspace/final-results.md`；逐条原始日志在 `/mnt/tos/workspace/verification/2026-11-28/`。双门口径与真实宿主复跑步骤见 `2026-11-28-remote-web-ui-follow-up-acceptance.md`。

## 1. 定稿视觉基准

| 文件 | SHA-256 |
| --- | --- |
| `demo/index.html` | `b227750406fefe64ac62479ca8b512403c6e2d13fae91a03c5f1f9a10ab46b2f` |
| `demo/remote-ui.css` | `bb0dca004fc51b9c44563292e5a7950f5ba2b49a4ea8501c59849b865ddac9fd` |
| `demo/remote-ui.js` | `556818150064861d6c4c187d61346ffe2153660e048eb120e2a655bd701f9133` |
| `demo/remote-ui-sheets.js` | `6b0fab8908767281f6d99c4ad81e2e426f15d08a58fd9396f7fd529322207aaf` |

Demo 只作视觉对照，本轮不修改 demo，不新增生产样板路由，不把 Gallery、jsdom 或合成 API 的通过写成真实宿主通过。

## 2. 设计 §6、§4 与 §8 的生产覆盖

「最终证据」中的 `final-*` 文件均位于上述仓外日志目录；最终结论以其实际 `EXIT_CODE` 和 `final-results.md` 为准，不由本表预先宣告。

| 条款与场景 | 来源 / 生产入口 | 开工现状与本轮动作 | 复跑方法 | 最终证据 |
| --- | --- | --- | --- | --- |
| §6 首页与布局控件：首屏甲；六组合同一入口；丙归属当前会话 | `src/mobile/App.tsx`、`SessionDetail.tsx`、`workspace-layout.ts` | 首轮生产工作区保留；最终构建逐组合操作，不用 Gallery 代替 | 320/360、平板、桌面 Chromium；检查 `data-layout`、可见 pane、会话与文件归属 | `final-ui-layout-matrix.log` |
| §6 尺寸与手动开合：断点两侧/临界值、双向跨档、同档手选保留、窄屏与超宽 | 同上 | 核对实际容器宽度，不按设备类型猜；880/1200 是原型校准点而非硬编码产品断点 | 879/880/1199/1200、320/360/768/1024/1440/2560；同档与跨档缩放 | `final-ui-layout-matrix.log`；真实设备未验 |
| §6 阅读与状态恢复：草稿、甲/乙滚动、文件/子代理、设置往返、全屏、隐藏乙待办 | `App.tsx`、`SessionDetail.tsx`、`workspace-state.ts`、预览组件 | R06/R07 按提交版本/批次清稿；设置与布局切换不得重挂丢现场 | A→B→A、六布局、设置往返、文件预览、待审批/问答入口；软键盘/PWA 另列未验 | `final-ui-layout-matrix.log`、`final-frontend-test.log` |
| §6 三排序 × 两密度：字段、稳定排序、筛选不串 | `Board.tsx`、`board-view.ts`、`board-logic.ts` | 保留六视图；R09 局部操作写入；选中态改用统一 selected/accent-edge 角色 | 同一批时间/项目/状态数据切六视图；检查字段、未读/等待、`data-selected` 与 `aria-current` | `final-ui-board-matrix.log`、`final-visual-important/run.log` |
| §6 项目与置顶：跨工具同目录、同名异目录、组序、置顶去重、隐藏组 | `Board.tsx`、`board-preferences.ts` | Web Locks 与无锁追加操作日志；`appliedOperationIds` 防止快照与日志双重应用，保留隐藏组顺序 | 单元并发/连续非幂等移组 + 同浏览器双标签置顶、密度、移组、筛选、主机隔离 | `final-frontend-test.log`、`final-ui-two-tabs.log` |
| §6 外观、复制与设置：既有皮肤、浅深层次、字号/声音/日夜、代码复制 | `mobile.css`、`theme.ts`、`message-render.tsx`、`RemoteSettings.tsx` | 保留皮肤；暖纸次要文字提高对比度；同 scope 镜像重读修复；DIY 强调色仍延期 | 360/1440 浅深生产截图、主题切换、复制反馈、断连与无配置来源；真实剪贴板设备未验 | `final-visual-important/run.log`、`final-frontend-test.log` |
| §4 / §6 折叠：运行、完成、插话、审批/问答、失败/中断、子代理、翻页/重连、时长 | Codex Desktop 投影、`SessionDetail.tsx`、`message-fold.ts`、`TurnActivityGroup.tsx` | 补齐 `commandExecution`、pending Turn/item 归属与生产双层折叠；正文在外，结构无效时旧文本降级，无可靠时长不展示 | 同源组件/接力测试 + 生产 Chromium 完成/运行/展开；真实 Desktop 的失败、中断、子代理、重连仍未验 | `final-ui-codex-fold.log`、`final-visual-important/run.log`、`final-frontend-test.log` |
| §4 ZCode 与通用来源降级 | `remote/content.rs`、`useZcodeControl.ts`、`SessionDetail.tsx` | **按设计降级**：正文缺稳定回合 ID / 可回连终态，不用 seq、PID、颜色或相邻工具段冒充回合 | 翻页/重连/未知终态负例；正文、审批与工具详情保持可见 | `final-frontend-test.log`；真实宿主未验 |
| §8.1–8.2 D23 主位：非运行发送、运行空稿终止、运行有稿入队 | `MessageComposer.tsx`、`ZcodeControlPanel.tsx`、`ComposerPrimaryAction.tsx`、后端队列 | 自动接力只消费真实前序成功、可输入与写前复核；不从按钮推断宿主结果 | 组件真值表 + 后端出站计数；真实宿主可用时核对实际接收 | `final-rust-test.log`、`final-frontend-test.log`；真实收发未验 |
| §8.2 队列逐项：插队、撤回、取回编辑、结果核对、顺序和就地回执 | 通用 / Codex / ZCode 生产队列组件及远端 API | 通用生产行接通；reserved/unknown 禁止普通 edit/retract/jump，仅只读核对；已有草稿先确认，执行时二次核验 | 点击所选 item，核对其他顺序、草稿版本、API/账本/出站次数；Gallery 不计 | `final-ui-queue.log`、`final-rust-test.log`、`final-frontend-test.log` |
| §8.2 问答：整组纵排、仅当前题逐题、长题组导航、提交/历史反馈 | `QuestionCard.tsx`、`AsyncQuestionGroupCard.tsx` | 保持屏读权威与协议回执，不扩大权限；等待卡首帧不透明淡入，操作状态可辨 | radio/checkbox/free text、导航答案保留、等待/失败/历史；真实宿主另列未验 | `final-frontend-test.log`、`final-visual-important/run.log` |
| §6 会话选项：可用性、窄屏摘要、Sheet 回焦、模型/强度、权限确认 | `ModeBar.tsx`、`SessionOptions.tsx`、`useZcodeControl.ts`、`ZcodeControlPanel.tsx` | 会话级共享写 owner、有序回读、同文案不同 operationId 各自刷新；单入口摘要，只读字段不升级 | 延迟 GET/写回执、第二写零请求、同文案两次成功、320 Sheet 与焦点；R10 106/106 定向证据复验 | `final-r10-frontend-rerun.log`、`final-frontend-test.log` |
| §6 新建：填写→核对→上板，首句/目录/工具、真实身份、焦点与回焦 | `CreateSessionSheet.tsx`、创建 API、`App.tsx` | 写前主机/工具核对；原请求跨重启跟踪；panic 后持久 unknown，不重发起窗/首句；模态焦点圈定 | 延迟/未知/明确拒绝/同号异请求、关闭重开；Tab/Shift+Tab/Escape/回焦 | `final-ui-create-focus.log`、`final-rust-test.log`、`final-frontend-test.log` |
| §6 历史恢复：只读查看、主机恢复原会话、活跃隐藏移回看板 | `ArchiveBoard.tsx`、`ArchiveDetail.tsx`、恢复 API | 写请求携带已确认 host/tool；查看零恢复，恢复不造新历史、不发首句 | 可恢复/不可恢复/活跃隐藏；A→B 同 origin 写前零副作用；真实恢复未验 | `final-frontend-test.log`、`final-rust-test.log` |
| §6 / §11 外观设置归属：桌面显式下发、浏览器本地写、断连来源、运行中更新 | `RemoteAppearanceSection.tsx`、`main.tsx`、`theme.ts`、`ui-config-sync.ts` | hostId 响应校验、按主机镜像、单飞/超时/隐藏页暂停；保存失败就地可见；同 scope 镜像可重读，无配置不冒充同步 | 桌面保存成功/失败、A→B 运行更新、复开、断连/未知配置、同址换主机与冷启动隔离 | `final-ui-live-config.log`、`final-frontend-test.log`、`64-appearance-save-browser-green.log` |
| §3.1 可切换蓝/橙/石墨 DIY 强调色 | Demo 对照；生产主题 | **明确延期**；不与看板品牌点缀或当前会话选中角色混用 | 检查生产无 DIY 切换入口，默认蓝紫和既有皮肤不变 | `final-ui-layout-matrix.log`、`final-visual-important/run.log` |

## 3. 来源启用边界

| 来源 / 通道 | 自动接力 | 外层折叠 | 手动队列操作 | 真实宿主状态 |
| --- | --- | --- | --- | --- |
| 通用终端（按具体工具/版本/通道分别定论） | **生产当前按设计禁用**：非 test 构建没有接力观察，状态机夹具正例不等于来源已启用；Kimi 同样禁用 | 无稳定 `turnId` / 终态，逐工具降级 | 仅已验证 API 与回执；平台注入测试保留 Windows/macOS 门 | 本 Linux 环境无 Windows/macOS 受控宿主，真实收发未验 |
| Codex Desktop | 以前序实际 Turn、成功终态和可输入为准；更旧成功/锁错误不得放行 | 生产投影已接线；缺稳定身份或结构无效时降级，不从 UI 状态推断 | 待发项撤回/取回/插队；已写出或未知不重投 | 仓内金样与受控 duplex IPC 可重放；本环境无 Desktop 宿主，真实收发未验 |
| ZCode 本地队列 / 官方队列 | 宿主本地前序成功才可接力；失败/取消/未知留队 | 正文与控制链缺连接键，保持逐工具 | 官方队列 unknown 时 stop/send 均为零；本地待发项按真实回执操作 | 本环境无 ZCode 宿主，真实收发未验 |

## 4. 验收结论口径

- **生产 UI E2E**：只接受最终 HEAD 的 `dist-mobile` 在真实浏览器中操作生产入口的结果。合成 API 用于可重复的纯 UI 场景，不证明宿主接收、落账或权限。
- **前后端消息 E2E**：必须对账 UI 动作、后端请求、宿主实际接收、持久账本和回执。本环境没有真实宿主，对应真机门保持「未验」；只交生产同源夹具、出站边界和本机复跑步骤。
- 全量前端/Rust 门禁逐项运行，单项失败不跳过其他项。保留原始退出码；基线红灯、环境限制、间歇失败和本轮回归分别记录。完整最终结果以 `/mnt/tos/workspace/final-results.md` 与原始日志为准。
