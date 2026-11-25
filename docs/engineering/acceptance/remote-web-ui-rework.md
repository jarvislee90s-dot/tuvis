# 远程 Web 工作区改版 · 整机验收记录（T00–T17）

> 验收对象：分支 `feat/remote-web-ui-rework`，基线 `75f7e15f`（设计基线），
> 本文所在提交为 T17 交付。执行环境：macOS 27.0.1 arm64、Node 26.x、pnpm 11.x、
> jsdom/Vitest 5、Playwright Chromium（本机开发浏览器）。**本机没有可操作的
> Windows / ZCode / Codex Desktop 宿主，也没有真实手机或 PWA 独立窗口**；本文
> 把「自动化/浏览器可验」与「必须真机」严格分开，未验项不写成通过。
>
> 关联文档：`docs/engineering/specs/2026-11-22-remote-web-workspace-ui-design.md`
> （spec §6 验收、§8.4/§8.5 样板）、`docs/engineering/evidence/remote-web-turn-grouping.md`
> （T15 回合事实取证）、`.superpowers/sdd/2026-11-25-remote-web-ui-rework-implementation/`
> （逐任务 brief / report / review diff / evidence，本地不入库）。
> 本任务未修改 `demo/`、`docs/MASTER-PLAN.md`、生产移动入口与发布资产。

## 1. 交付与环境

| 项 | 值 |
| --- | --- |
| 分支 | `feat/remote-web-ui-rework`（本地） |
| 设计基线 | `75f7e15f` |
| T17 前置 HEAD | `881306b8`（T16 修复轮 1） |
| T17 交付 | 本文件所在提交（本地；未 push / 未 merge / 未 tag / 未 release） |
| 生产移动入口 | `mobile.html` + `src/mobile/main.tsx` + `vite.config.mobile.ts`（未改） |
| 开发样板入口 | `src/mobile/dev/gallery.html` + `gallery-main.tsx` + `vite.config.gallery.ts`（仅本地） |
| 截图证据 | `.superpowers/sdd/2026-11-25-remote-web-ui-rework-implementation/evidence/t17-*.png` |

### 1.1 独立复验（协调会话派发，非执行者自验）

| 角色 | 结论 | 记录位置 |
| --- | --- | --- |
| 独立代码 reviewer | **Needs fixes**：验收/交接完整性（样板缺 §8.5 状态、独立复验未入档、状态口径与证据表述需纠正）；本轮 fix round 1 逐项修复 | SDD ledger `progress.md` + `task-17-report.md` §12 |
| 独立 ui-worker 视觉验收 | **PASS WITH UNVERIFIED**：无阻塞产品缺陷；未验项与截图差异见其回传记录 | 同上 |

> 上表是协调会话派发的独立复验结果，**不是执行者自评**。`PASS WITH UNVERIFIED`
> 仅表示无阻塞产品缺陷，不表示全设备矩阵通过；未验项仍按 §5.3 / §7 登记。

## 2. 逐任务矩阵（T00–T17）

> 状态口径：**通过** = 该任务交付范围内可在本环境验证的项目全部通过且有独立
> review/视觉结论；**部分未验** = 交付与 review 完成，但仍有依赖真机/真实宿主的
> 验收项未执行；**待裁决** = 存在必须由用户裁决的能力口径或 review 结论未回收。
> 「未验」不等于失败，也不等于通过。

| 任务 | 交付提交 / 范围 | 门禁与证据 | 独立 review / 视觉 | 修复与复验 | 状态 |
| --- | --- | --- | --- | --- | --- |
| T00 基线 | `75f7e15f` | 移动套件 82 文件 / 1687 例；i18n 3231 键；`build:mobile` 542ms；demo 四个 SHA-256 已记录；360/1440 浅深基线截图 | 无需 review | — | 通过 |
| T01 语义表面 | `31a02a7e` → `a59d6c32`（`75f7e15f..a59d6c32`） | 定向 21/21；移动 83 文件 / 1708 例；i18n 3260；build/format/lint 绿 | 代码 review：先 Needs fixes（lpure/npure 参考色、测试强度）→ 修复后 scoped re-review 全部 ADDRESSED；视觉：先 NEEDS FIX → 修复后 PASS | `lpure`/`npure` 对齐 demo 皮肤表；补 `@supports` 回退、mix 方向、high-contrast、coarse 44px 测试 | 部分未验（lmist/ndeep 仅 T17 样板截图目视，无独立逐色复核；减少透明度未验） |
| T02 复制块 | `0c504d3c` → `1f2c7f95`（`a59d6c32..1f2c7f95`） | 定向 17/17；移动 84 文件 / 1719 例；i18n 3270；build/format/lint 绿；320 长 URL 与代码块内滚动实测 | review：Important（高亮被丢弃）修复；视觉：浅/深 320 均 PASS | 恢复 highlight；`.md-body` 长 token 换行；表格焦点环；复制状态 2s 复位；唯一可访问名称 | 部分未验（`.hljs` 基类视觉对照为遗留 minor，T17 未专项复核） |
| T03 看板排序/密度/项目组 | `d34cc9b5` → `d9e0e55f`（`1f2c7f95..d9e0e55f`） | 定向 110；移动 85 文件 / 1750 例；i18n/build/format/lint 绿 | review：Needs fixes（同名项目组路径、紧凑行键盘可达）→ ADDRESSED；视觉：NEEDS FIX（真实 360 复核）→ PASS | 同名组显示完整路径；主行改真实 button；紧凑状态点/未读标记；关闭目标 32/44px | 通过 |
| T04 置顶/项目序/偏好 | `d6354918` → `6f0ad311`（`d9e0e55f..6f0ad311`） | 19 偏好 + 6 Board 用例；浏览器实测置顶/筛选/项目移动持久化与刷新恢复 | 视觉 PASS；review 七项 ADDRESSED（指针捕获/取消、按主机指纹分槽、coarse 右内边距、晚到 host 合并等） | `6f0ad311` 加固拖拽生命周期与偏好隔离 | 通过（同名/同平台主机共用指纹、重命名主机不迁移为既有残留） |
| T05 工作区状态 | `82dc3f9c` → `34d49c15`（`6f0ad311..34d49c15`） | 移动 88 文件 / 1798 例；A→B→A 草稿/滚动/预览恢复、B 活跃期零 A 请求实测 | review：Important（文件表失败冒充空表、直达链接误判失效）→ ADDRESSED；scoped re-review 无新增 Critical/Important | `34d49c15` 增加 `degraded` 与来源判定；预览校验用例 | 通过 |
| T06 六种布局 | `80eb1be2` → `a220e5e8`（`34d49c15..a220e5e8`） | 布局 24/24；定向 139/214；移动 89 文件 / 1836 例；1440 六组合与 360 跨档实测 | 视觉：NEEDS FIX（窄看板头、菜单透出）→ 修复后 PASS；scoped re-review 全部 ADDRESSED | 紧凑看板头、可聚焦菜单、隐藏乙的注意力入口、1199/1200 边界测量 | 部分未验（真实 320 下的甲乙/甲乙丙、最低可用宽度未验） |
| T07 远程设置 | `08a02363` → `6169be2b`（`a220e5e8..6169be2b`） | 360 浅深 + 1440 设置实测；焦点/inert/返回实测 | 视觉 PASS；review 六项 ADDRESSED（403 保留镜像、焦点管理、legacy owner、响应式 ui-config） | `6169be2b` 修复镜像被 403 清空与模态焦点 | 通过 |
| T08 会话选项 | `f1bdb956` → `ca8e71b7` → `0efc844c`（`6169be2b..0efc844c`） | 定向 206；移动 91 文件 / 1870 例；1440/360 工具带与 Sheet；CDP coarse 44px | 视觉：NEEDS FIX（宽屏原因仅 title、命中区偏小）→ PASS；code review 两轮：unknown 回执/伪当前值/可用性重算/Sheet 草稿回退 → ADDRESSED | 可见原因、coarse 44px、刷新期间禁 Apply 并重播未触碰字段 | 部分未验（ZCode 槽 `refreshing` 未透传为已知残留；320 真机触屏未验） |
| T09 新建会话 | `66940bd9` → `e71daf99`（`0efc844c..e71daf99`） | 新建/看板 121；移动 91 文件 / 1901 例；360 表单/核对、1440 居中核对截图 | 视觉：NEEDS FIX（工作区顶栏遮 Sheet）→ 修复；code review 五 findings ADDRESSED | Sheet z-[70]、未知结果先回看板、toolBlocked 核对门、origin 收紧 | 部分未验（真实 Windows 主机创建轨迹未执行；进度态仅 mock；模态焦点未 trap） |
| T10 历史/恢复 | `530c1512`（`e71daf99..530c1512`） | 定向 34；移动 92 文件 / 1916 例；360 详情 + 1440 宽屏视觉 | 视觉 PASS；code review Approved（无 Important） | 遗留 minor：恢复 accepted 态不跨记录保持、host 非 404 原样错误、no_session 仍可点 | 部分未验（真实主机恢复/信任提示未执行） |
| T11 主位/队列组件 | `97ceb783` → `53e809f4`（`530c1512..53e809f4`） | 定向 214；移动 93 文件 / 1950 例；i18n 3429；CDP coarse 320/360 44px | 视觉 PASS（生产主位 + 样板四态/队列行）；code review Approved | 补 320 证据、consumer、报告缺口 | 部分未验（队列逐项动作仍为展示组件、未接入生产入口；真实触屏未验） |
| T12 Codex D23 | `8ab3f237` → `d7f0d682` → `35319f6a` → `27442fc4` → `ed6574c9`（`53e809f4..ed6574c9`） | Rust 95 集成 + 15 lib + 全量 5068；前端 CodexD23Queue；review 修复后 scoped re-review APPROVED | 无视觉面；review：unknown 后继续派发风险 → 修复为 barriered-head 停等 | 单条 reserve、停而不跳、用户强制继续清除、跨线程保持、legacy batch 可读 | 部分未验（真实 Codex 宿主回合身份/终态/原生 steer/重启/强制继续未验） |
| T13-Z ZCode D23 | `115d4b95` → `5e7cf7fc`（`8ab3f237..5e7cf7fc`） | `cargo zcode_control` 894、全量 6240、前端 31；jump preflight 与服务端镜像 | review 六项 ADDRESSED；真实 ZCode 宿主 terminal/steer 未验 | 前置校验 send/control/primaryTurn/pending，安全默认，删死键 | 待裁决（`failed`/`cancelled` 的 `result_type` 展示口径需用户决定；双队列同一项未证） |
| T13-T 终端门/新来源 | `0ccb3d12`（`5e7cf7fc..0ccb3d12`） | Rust 6251 passed / 0 failed / 48 ignored；`inject::queue` 44；前端 105 | review Approved，无 Important | 三态 TerminalGate、事件/扫描/启动对账共用、显式发送/跳转旁路 | 部分未验（真实宿主 terminal/stop、macOS 对话框探测、显式停止与自然结束在 Waiting 上不可区分、真实进程重启门记忆、显式路径对话框缺口） |
| T14 问答骨架/导航 | `98463816` → `a66e7cda`（`ed6574c9..a66e7cda`，含 T13 穿插提交） | 定向 126 + 64；移动 95 文件 / 1990 例；视觉 Q1/Q2 PASS；全量 skin/320 矩阵留 T17 | code review 全部 findings ADDRESSED；视觉 Q1/Q2 PASS | 题号/进度恢复、紧凑进度本地化、Paging 提示、Pending 前进门、静态提示 role、坏载荷回退 | 部分未验（完整六皮肤/320 的真实题卡矩阵未执行；T17 仅覆盖共享骨架样板） |
| T15 回合事实 | `8567e2f2` → `13428bf8`（`a66e7cda..13428bf8`） | 证据文档 `remote-web-turn-grouping.md`；Rust `codex_desktop_ipc` 108 / lib 559 passed + 2 ignored（修复轮）/ content 59 / remote 360+97；前端 55；fmt/check/clippy 绿；`build:mobile`/i18n 绿 | review：Needs fixes（steering 证据表述、turnStatus 预算、计数/术语/行号）→ 修复后 scoped re-review 全部 ADDRESSED | 可选 `turnStatus`（仅无歧义、逐消息、不进指纹/token、双向兼容）；16 KiB 摘要预算 | 部分未验（无真实宿主；终止/失败/插话/子代理/重启样本全缺；**结论：本轮没有来源同时满足稳定回合身份 + 可靠终态 + 足够内容归属**） |
| T16 外层折叠组件 | `4983e787` → `881306b8`（`13428bf8..c8360d7f`） | 初始 25 T16 / 132 focused / 移动 97 文件 2015 例；修复轮增加状态新鲜度与时长归属用例 | 修复轮 `881306b8`（终态以最新消息为准、时长只在最后段显示一次）+ `c8360d7f` 注释对齐；scoped re-review APPROVED（ledger：Task 16 complete, review clean） | 状态新鲜度权威、时长去重、计数复数文案、稳定状态键 | 部分未验（产品外层折叠按 T15 结论保持关闭；无真实来源/时长样本） |
| T17 整机验收 | T17 代码 `1e4cb6d6` + 状态校正 `a00e7619` + fix round 1 `617025a2`（本文件随 bookkeeping 提交落盘） | 定向组合 12/12；全量 `pnpm check` / `pnpm test` 264 文件 3632 passed / 5 skipped / `pnpm build:mobile` / `check:i18n` 3472 键；Rust fmt/check/clippy 绿，全量 `cargo test --features marker-helper -j 2` 55 个测试目标 6257 passed / 0 failed / 48 ignored（exit 0）；grep 证明 `dist-mobile` 无 gallery 专属符号与额外入口（T01 `mobile.devSample.*` 文案仍随全量 locale 打包，属预期） | **协调会话派发的独立复验**：code review = Needs fixes（本 fix round 修复验收/交接完整性）；ui-worker 视觉 = PASS WITH UNVERIFIED（无阻塞产品缺陷）；非自验，见 §1.1 | 见 §3/§4；fix round 1 补齐 §8.5 状态、独立复验记录、状态/计数/截图口径 | 部分未验（真机/宿主/PWA/减少透明度/完整设备矩阵见 §5） |

## 3. 组合用例（`tests/mobile/RemoteUiReworkAcceptance.test.tsx`）

命令：`pnpm test tests/mobile/RemoteUiReworkAcceptance.test.tsx`
结果：**12/12 通过**（jsdom，2026-11-26）。

| 用例 | 断言的可观察状态/请求 |
| --- | --- |
| 配对 → 甲 → 档位默认 | 已配对首屏 `workspace-grid data-layout=a`；1440 选会话后 `data-layout=abc`、乙/丙同时可见 |
| 甲/乙/丙手选 | 依次点布局控件后 `data-layout` = `a`/`b`/`c`，对应 pane 的 `hidden` 属性与之一致 |
| 设置往返 | 打开设置后 `workspace-shell[inert]` 且 `session-detail` 仍挂载；关闭后同一 `proj-验收 · 整机验收会话`、草稿 `T17 验收草稿`、`preview-shell data-open=file`、具体文件路径 `/tmp/proj-t17/a.txt`（`/file?path=` 请求可核）与 `abc` 布局全部保留；设置开关不增加 `/session-messages` 请求 |
| 会话选项三例 | 可编辑字段有 `session-option-select-mode`；只读字段只有值说明、无选择器；unsupported 字段在工具带与 Sheet 中均不渲染任何控件；打开面板不触发 `onApply` |
| 历史只读 | 归档详情只渲染历史消息 + 恢复入口；查看期间请求列表中没有 `/session-open` |
| 新建身份 | done 未上板不跳；同名旧 id 不跳；精确 `claude + sess-new-t17` 出现才 `onOpenSession` 一次并 `onClose` |
| 问答骨架 | 单选 `data-marker=radio`、多选 `data-marker=checkbox`、`aria-pressed`、progressbar `aria-valuenow=2`、逐题/跳题回调、只读导航零按钮、状态位 `role=status`；零 fetch |
| 原生插队 | `steer="native"` 点击即回调一次，无确认块 |
| 插队降级 | `steer="interrupt"` 点击只出 `data-confirm-action=steer`，不回调；确认后才回调一次；`unsupported` 入口禁用 |
| 回合未知 | 缺 `turnId` 的消息零 `[data-turn-id]` 外层段，过程条目保留逐工具折叠并可展开 |
| 无证据不折叠 | 有 `turnId` 但窗口首条不是 `user` → 不产生外层段，即使 `turnStatus=completed` 也不显示「已工作」 |
| 样板文案双语 | `GALLERY_COPY.zh` / `GALLERY_COPY.en` 键集完全一致且无空值 |
| 样板 §8.5 状态 | 发送在途主位（`发送中…`）、原生插队、逐回合接力（sent+pending 队列）；问答自由作答输入/发送、Review/确认三键、失败/未知/成功状态位均可见；零 fetch |
| 样板区块/隔离 | 表面区块为 dev 样例（只复用生产 CSS）；其余区块为生产组件/样例；样板零 fetch；`main.tsx`/`App.tsx`/`mobile.html`/`vite.config.mobile.ts` 均不含样板引用 |

## 4. 开发组件样板与生产隔离

### 4.1 样板内容（`src/mobile/dev/RemoteUiGallery.tsx`）

- **表面与主题角色**：直接渲染 `SurfaceExamples`（T01），只消费生产 `mobile.css` 的
  `surface-*` / `frosted-*` / `message-body` / `ui-*` 类。
- **发送/终止主位与队列**：直接渲染 `ComposerSamples`（T11），四态主位 + 待发/送达/
  失败/未知队列行；点击只更新样板日志。
- **发送在途、原生插队与逐回合接力**：`ComposerPrimaryAction` 的 `sendBusy`（发送中…）、
  `QueuedMessageActions` 的 `steer="native"`（直达无确认）与「上一回合自然结束 → 队首
  一条接力」的 sent+pending 队列样例（`running=false`，自然结束后没有当前回合可插队，
  插队入口禁用）；全部静态回调，不派发、不请求。
- **问答卡骨架与导航**：用生产 `InteractiveCard` / `QuestionChoiceRow` /
  `QuestionNavigation` / `QuestionProgress` / `QuestionStatus` 组合静态夹具；单选
  圆形、多选方形、题号进度、宿主逐题、长题组跳题、已答历史只读、等待/历史状态位；
  追加**自由作答输入 + 发送**、**Review/确认（提交/返回/取消）**、**失败**、**未知**、
  **已提交成功**五个静态状态；这些新状态是组合样例（复用生产组件与 CSS 类），
  不是生产 `QuestionCard` 的内部实现，真实提交链路以生产卡为准；不接答题、提交
  或屏读链路。
- **外层执行段**：直接渲染 `TurnActivitySamples`（T16），页面带「合成样例，非真实来源」
  徽标；不宣称任何来源已启用外层折叠。
- **六种工作区布局不在样板重画**：甲/乙/丙、甲乙、乙丙、甲乙丙以生产应用为唯一参考。
- 样板顶部只提供本地对照开关：白天/夜间、六套生产皮肤、中文/English；皮肤按钮只写
  `documentElement.dataset.skin` 与 `dark` 类，不新增第七套皮肤、不写工作区偏好。
- 样板文案放在 dev-only `src/mobile/dev/gallery-copy.ts`（中英各一份），不写进全局
  locale，避免生产 bundle 出现 gallery 字符串。

### 4.2 开发入口与生产隔离

| 文件 | 作用 | 是否进入生产 |
| --- | --- | --- |
| `src/mobile/dev/RemoteUiGallery.tsx` | 样板总入口 | 否 |
| `src/mobile/dev/gallery-copy.ts` | 样板中英文案 | 否 |
| `src/mobile/dev/gallery-main.tsx` | 样板浏览器挂载（应用主题、渲染 gallery） | 否 |
| `src/mobile/dev/gallery.html` | 样板 HTML 入口 | 否 |
| `vite.config.gallery.ts` | 样板专用 Vite 配置（`dist-gallery/`，`publicDir:false`） | 否 |
| `package.json` `dev:gallery` | 本地启动样板 | 否 |

生产入口 `mobile.html` / `src/mobile/main.tsx` / `vite.config.mobile.ts` 未改。
`pnpm build:mobile` 后 `dist-mobile` 的验证：

- 文件清单只有 `mobile.html` + 单个 `assets/mobile-*.js` + 单个 CSS + 既有 PWA 图标/
  manifest；没有第二个 HTML 或 gallery chunk。
- `grep -ro` 统计：**gallery 专属**符号/文案 `RemoteUiGallery` 0、`remote-ui-gallery` 0、
  `gallery-lang` 0、`devGallery` 0、`gallery-skin` 0、`gallery-surfaces` 0。
  `dist-mobile` 仍包含 T01/T11/T16 已交付的 `mobile.devSample.*` 文案键（全量 locale
  打包的既有机制，**属预期**，不是 gallery 入口或组件）。
- 桌面 `pnpm build` 的 `dist/` 同样 0 命中 gallery 专属符号/文案。

## 5. 浏览器 / 尺寸矩阵（实际执行）

环境：Playwright Chromium；样板来自 `dist-gallery` 静态服务（`127.0.0.1:4176`），
生产应用来自 `dist-mobile` + 本地合成 API 服务（`127.0.0.1:4177`，只读端点、合成
host/会话/消息/文件）。截图均为脱敏合成数据，不来自真实宿主。

### 5.1 样板矩阵

| 视口（CSS px） | 浅色 | 深色 | 备注 |
| --- | --- | --- | --- |
| 320 × 900 | `t17-gallery-320-light.png` | `t17-gallery-320-dark.png` | 单栏重排基准；全页截图实际 320×5561（隐藏滚动条，无横向溢出） |
| 360 × 900 | `t17-gallery-360-light.png` | `t17-gallery-360-dark.png` | 手机常用宽度；fix round 1 重拍为真实全页 360×5365 |
| 720 × 900 | `t17-gallery-720-light.png` | `t17-gallery-720-dark.png` | 组件可用宽度；问答卡单列；全页 720×4905 |
| 1440 × 900 | `t17-gallery-1440-light.png` | `t17-gallery-1440-dark.png` | 桌面；问答卡双列；全页 1440×3923 |

> fix round 1 补拍说明：此前 `t17-gallery-360-light.png` 曾被一次控制器截图覆盖为
> 1503×907；本轮全部主矩阵截图均在隐藏滚动条后重拍，宽度与视口 CSS px 精确一致，
> 并包含新增的 §8.5 状态。

六套皮肤（360 宽，逐皮肤切换后截图）：
`t17-skin-360-lpaper.png`、`t17-skin-360-lpure.png`、`t17-skin-360-lmist.png`、
`t17-skin-360-npaper.png`、`t17-skin-360-npure.png`、`t17-skin-360-ndeep.png`。
`lpure` 呈白底/淡蓝/蓝紫强调，`npure` 呈冷石墨/靛灰；其余四套仅目视，未做逐色值
或独立视觉复核。

### 5.2 生产应用矩阵（合成 API）

| 视口（CSS px） | 状态 | 观察 | 截图 |
| --- | --- | --- | --- |
| 1440 × 900 | 首页甲（浅） | `仅看板`；两卡按时间排序；Codex 等待/未读、Claude 运行中 | `t17-prod-1440-light-board.png` |
| 1440 × 900 | 选会话后甲乙丙（浅） | 生产布局控件显示「看板＋对话＋详情」；文件面板默认展开 | `t17-prod-1440-light-abc.png` |
| 1440 × 900 | 甲乙丙（深） | 默认 `npaper` 暖棕纸感整体；正文/看板/详情分层可读 | `t17-prod-1440-dark-abc.png` |
| 360 × 800 | 首页甲（浅） | 单栏看板，头部新建/历史可达 | `t17-prod-360-light-board.png` |
| 360 × 800 | 选会话后乙（浅） | 跨档自动落入乙；输入区主位发送（空稿禁用） | `t17-prod-360-light-b.png` |
| 360 × 800 | 首页甲（深） | 深色看板与状态色可辨 | `t17-prod-360-dark-board.png` |
| 360 × 800 | 乙（深） | 深色正文/思考/工具折叠与主位可读 | `t17-prod-360-dark-b.png` |
| 320 × 800 | 首页甲（浅） | 单栏基准；`scrollWidth=320`，无横向溢出 | `t17-prod-320-light-board.png` |
| 320 × 800 | 乙（浅） | `data-layout=b`、`data-tier=1`；无横向溢出 | `t17-prod-320-light-b.png` |
| 1024 × 768 | 选会话后乙丙（浅） | 跨入双栏档，`data-layout=bc`、`data-tier=2` | `t17-prod-1024x768-light-bc.png` |
| 1440 × 960 | 甲乙丙（浅） | `abc`/`tier=3`；3:2 近似桌面 | `t17-prod-1440x960-light-abc.png` |
| 1920 × 1080 | 甲乙丙（浅） | `abc`/`tier=3`；16:9 桌面 | `t17-prod-1920x1080-light-abc.png` |
| 2560 × 1080 | 甲乙丙（浅） | `abc`/`tier=3`；超宽；无横向溢出 | `t17-prod-2560x1080-light-abc.png` |

### 5.3 本轮未验设备/条件（不得当作通过）

- **真实 Windows 宿主**：新建会话轨迹、审批/问答屏读、恢复原会话、终端聚焦；
- **真实 ZCode / Codex Desktop 宿主**：回合身份/终态/原生 steer/终止/重启/插话/
  子代理/强制继续（T12/T13/T15/T16 的未验清单）；
- **真实触屏与物理键盘**：焦点顺序、长按/滑动、软键盘抬起、横屏打字；无真机；
- **PWA 独立窗口**（standalone）、浏览器缩放、系统级减少透明度；
- **完整六皮肤 × 生产应用 × 320/360/720/桌面 × 浅深的交叉矩阵**：本轮只做了
  样板六皮肤 360 + 生产应用默认 lpaper/npaper 的尺寸矩阵，未做 6×N×2 全交叉；
- **高对比/强制颜色**、`prefers-reduced-transparency`：CSS 有回退分支，但本机
  Playwright 未提供该媒体特性模拟，未做运行时验证；
- **平板分屏/方向切换**、超宽 + 横屏软键盘组合；
- **真实网络/SSE 断线重连**：仅合成只读 API 与既有自动化覆盖。

## 6. 门禁记录（T17 实际执行）

| 命令 | 结果 |
| --- | --- |
| `pnpm test tests/mobile/RemoteUiReworkAcceptance.test.tsx`（实现前） | RED：`Failed to resolve import "@/mobile/dev/RemoteUiGallery"` |
| 同上（实现后） | **12 passed** |
| `pnpm check` | 通过：capabilities 一致；Prettier 全绿；ESLint 0 error / 7 既有 warning；i18n 3472 键；错误码 364 码 / 365 键 / legacy 5；`tsc && vite build` 绿 |
| `pnpm test` | **264 文件 / 3632 passed / 5 skipped**（35.37s） |
| `pnpm build:mobile` | 通过（单个 `mobile-*.js`；仅有既有 >500kB chunk 提示） |
| `pnpm check:i18n` | 通过（3472 键对齐） |
| `grep -ro "RemoteUiGallery\|devGallery\|gallery-*" dist-mobile` | gallery 专属符号/文案 0 命中；无第二入口；`mobile.devSample.*` 仍存在（预期，全量 locale） |
| `cargo fmt --check` | 通过 |
| `cargo check` | 通过 |
| `cargo clippy -- -D warnings` | 通过 |
| `cargo test --features marker-helper -j 2` | 通过：55 个测试目标 / **6257 passed / 0 failed / 48 ignored**，exit 0（第二次全量运行）。第一次全量在 `adapter::scan_bus::tests::mutation_timeout_requests_followup_action_scan` 出现 1 次时序失败（5088 passed / 1 failed）；该用例单独重跑通过（0.53s），第二次全量全绿。按「非本任务代码、非稳定失败」记录，不据此宣称该用例无时序风险。 |
| `pnpm exec vite build --config vite.config.gallery.ts` | 通过（`dist-gallery` 仅样板 HTML + 单 JS + 单 CSS；`publicDir:false`） |

> fix round 1 重跑（2026-11-26）：`pnpm test tests/mobile/RemoteUiReworkAcceptance.test.tsx` 12 passed；
> `pnpm check` exit 0；`pnpm test` 264 文件 / 3632 passed / 5 skipped；`pnpm build:mobile`
> exit 0 且 `dist-mobile` gallery 专属符号/文案 0 命中（`devSample` 文案 2 处为预期）；
> `pnpm check:i18n` 3472 键；gallery build exit 0。截图重拍尺寸见 §5.1。

> T17 自身没有 Rust 差异；Rust 门禁覆盖的是本分支 T12/T13/T15 已交付的 Rust 代码
> 与并发落地的 T15 修复 `13428bf8`。全量 Rust 结果以本任务报告 `task-17-report.md`
> 记录的终端输出为准；若该次全量运行出现与本任务无关的既有 ignored/环境项，按报告
> 如实列出，不折算为 T17 代码通过。

## 7. 残存问题与待裁决（摘自 ledger 与各任务报告）

1. **T13-Z `result_type` 口径待用户裁决**：ZCode `failed` / `cancelled` 在终态展示与
   队列接力中的语义未由用户拍板；不得默认成功。双队列同一项未证。
2. **T12 真实 Codex 宿主未验**：回合身份、终态、原生 steer、进程重启、用户强制继续；
   只有仓内夹具/集成测试证据。
3. **T13-T 真实宿主未验**：terminal/stop；macOS 对话框探测；显式停止与自然结束在
   Waiting 状态上不可区分；真实进程重启后的门记忆丢失；显式路径对话框缺口。
4. **T15 结论（产品闸门）**：本轮没有任何来源同时满足「稳定回合身份 + 可靠终态 +
   足够内容归属」。Codex Desktop 的执行项内容未真正投影、插话/计划/子代理未验、
   等待卡无回合归属；ZCode 正文无 `turnId`、终态在另一条链路且无回连键；通用消息
   只有页内 `seq`。**T16 产品外层折叠保持关闭**，`SessionDetail` 继续逐条/逐工具
   折叠；T16 组件只被测试与 dev 样板消费。
5. **T16 已知边界**：回合起点判定依赖可见窗口首条 `user`（窗口从插话开始会误判）；
   终态严格性可能让部分历史窗口失去「已工作」；未知身份的内层开合仍按 `seq` 存；
   组件内存态在布局卸载后丢失；没有真实时长来源。T16 review 已 clean
   （`8567e2f2..c8360d7f`）；产品外层折叠按 T15 结论保持关闭。
6. **T09/T10 真机项**：Windows 新建轨迹、真实主机恢复/信任提示；T09 模态焦点未 trap。
7. **T08/T11 残留**：ZCode 槽 `refreshing` 未透传；队列逐项动作未接入生产入口；
   真实触屏 44px 只在 CDP 模拟下验证。
8. **T14 视觉覆盖**：真实题卡（终端问答/Codex 题组）未做六皮肤 × 320/360/720 全矩阵；
   T17 仅覆盖共享骨架样板；live-region 细节为已知 minor。
9. **T01/T02 遗留 minor**：`lmist`/`ndeep` 未独立视觉复核；`.hljs` 基类视觉对照未专项
   复核；`mobile.html` 的 `theme-color` 仍为纸感底色（T01 已申报）。

## 8. 交接摘要

- 分支 `feat/remote-web-ui-rework` 本地可评审；基线 `75f7e15f`，T17 前置 `881306b8`。
- T00–T17 逐任务提交、门禁、独立 review/视觉与修复闭环见 §2；T17 组合用例与浏览器
  矩阵见 §3–§5；未验项见 §5.3 与 §7。
- **本环境可验部分通过，但整机验收不是发版通过**：真实 Windows/ZCode/Codex 宿主、
  真实触屏/键盘、PWA、减少透明度、六皮肤全交叉矩阵仍需真机/原设计会话复核。
- 本任务未 push / merge / tag / release；未修改 `demo/`、`docs/MASTER-PLAN.md`、
  生产移动入口或发布资产。发布资产（CHANGELOG / release notes / README /
  capabilities）同步留给正式发版流程。
- 原设计会话应据此集中进行设计与代码 review；执行结束不等同于 review 通过。
