# 远程 Web／PWA UI 精修与终端交互能力补齐实现计划

> **执行方式**：本计划可直接交给零前情工程师或子代理团队按任务逐项执行（推荐 `subagent-driven-development`）。两批次采用差异化纪律：**批次 A（Tasks 1–4，纯前端 UI 精修）按轻量任务模式直接实现并跑既有测试防回归，重点靠 Task 5 的 `ui-worker` 三方视觉一致性核对把关，不强制先红后绿**；**批次 B（Tasks 6–11，后端与前后端协议交互）严格遵守 5 步 TDD 循环（红灯单测 → 确认失败 → 最小实现 → 绿灯验证 → 独立提交）**。本文为设计与执行计划文档，**不授权任何 Agent 未经用户确认擅自推送、合并或发布**。

**Goal**：完成 2026-12-06 实机目测验收拍板的两批交付——**批次 A（A1–A6：远程 Web／PWA 视觉一致性、极简文档风对话区与设置页精修，纯前端零后端改动）**与**批次 B（B1–B4：ZCode `4.1.2.11125` 协作模式恢复、Claude macOS Hook 直启 helper 与晚到对账清稿、macOS 只读 `screen_probe` 底座与三家模式/滞留恢复、OpenCode/Claude/Kimi 提问卡升级为整卷草稿＋后端带核验串行批量提交）**，并通过包含 `ui-worker` 三方视觉一致性核对在内的隔离第一签门禁，向用户交付可做真机第二签的冻结候选。

**Architecture**：
- **批次 A（纯前端）**：在 `src/mobile/` 既有 React 19 + Tailwind CSS v4 + `mobile.css` 语义 token 体系内演进，严格维持「界面大小（`html[data-ui-scale]`，`rem`）」与「内容字号倍率（`[data-font-scale]`，`--cb-font-scale`）」双轴独立、绝不叠乘；复用正式 `.md-body` 与 A4 样式原语供设置页实时预览共享，杜绝预览与工作区漂移。
- **批次 B（Rust 后端 + React 前端）**：
  - 能力与钩子层沿用既有 `zcode_control::capability` 精确白名单＋账本确认纪律及 `monitor::hooks` 跨平台 helper 派发；
  - 注入与屏读层新增 `src-tauri/src/inject/macos_console.rs`（`cfg(target_os = "macos")`），与既有 `windows_console.rs` 通过统一的 `RemoteState.screen_probe`（`ScreenProbeFn`）缝对接，向上透明供给 `mode.rs`、`confirm.rs`、`approve.rs`、`question.rs`；
  - 批量问答提交新增 `POST /m/api/v1/session-question/submit-batch`，在单会话互斥锁内运行带屏读核验的串行状态机（严禁固定延时盲发），前端 `QuestionCard.tsx` 负责本地整卷草稿与异常停住态呈现。

**Tech Stack**：Tauri 2、Rust（Tokio / Axum / Rusqlite）、React 19、TypeScript、Vite、Tailwind CSS v4、Vitest + Testing Library、Playwright（复用 `scripts/remote-web-isolated-smoke.mjs` 回环采集生产 `dist-mobile` 截图）。

**Spec & References**：
- 产品设计文稿：[2026-12-06-remote-web-ui-and-cli-interaction-polish.md](../specs/2026-12-06-remote-web-ui-and-cli-interaction-polish.md)
- 上轮隔离实现计划风格参考：[2026-12-05-remote-web-isolated-implementation.md](2026-12-05-remote-web-isolated-implementation.md)
- UI 参考文件 1（图 7 设置页线稿）：[2026-12-04-remote-settings-preview.html](../specs/2026-12-04-remote-settings-preview.html)
- UI 参考文件 2（本轮对比线稿）：[2026-12-06-remote-web-ui-polish-wireframe.html](../specs/2026-12-06-remote-web-ui-polish-wireframe.html)
- 项目最高宪法：[MASTER-PLAN.md](../../MASTER-PLAN.md)

---

## Global Constraints

所有执行本计划的工程师与子代理必须无条件遵守以下红线：

1. **项目宪法与核心裁决优先**：遵循 `docs/MASTER-PLAN.md`（含 **D20 按屏推进、严禁固定延时盲发**；**D22 文件访问与 20 MiB 权限边界**）及「卡面状态权威源：屏读为准（2026-10-03 裁决）」。未经用户在场明确同意，任何人不得修改 `docs/MASTER-PLAN.md`。
2. **基线与分支**：在 `/Users/jarvis/Documents/tuvis-worktree2`（分支 `feat/remote-web-ui-rework`，当前 HEAD `63c76164`）上实施。批次 A 严禁触碰任何 `src-tauri/` 后端代码或桌面端本机 UI（`src/pages/`、`src/components/`）。
3. **隔离环境与账本保护**：所有 Rust 集成测试、受控回环服务与烟雾脚本必须使用临时隔离目录（独立 `TUVIS_HOME` / `HOME`），**严禁触碰真实 `~/.tuvis/tuvis.db` 或真实工作会话**；执行依赖默认环境校验的命令时按需显式 `env -u TUVIS_HOME` 避免环境变量串扰。
4. **共享文件单写者纪律**：`src/mobile/mobile.css`、`src/mobile/SessionDetail.tsx`、`src-tauri/src/inject/confirm.rs`、`src-tauri/src/remote/api.rs`、`src/i18n/locales/{zh,en}.json` 同一时刻仅允许唯一在写者；跨任务修改必须严格按 Task 顺序串行交接，禁止并行写冲突。
5. **验收产物不入库、禁止越权提交远端**：
   - `ui-worker` 视觉验收采集的所有 PNG 截图与临时 JSON 报告必须输出到系统临时目录（如 `/tmp/tuvis-ui-audit-*`），**严禁 `git add` 或合入仓库**；
   - 未经用户明确指令，禁止执行 `git push`、合并主分支、打 tag 或发版；仅允许在隔离工作树内按 Task 步骤做本地功能 commit（或在用户要求不 commit 时跳过 Step 5）。
6. **双签收闸门**：单测与静态检查绿灯 ≠ 视觉验收通过；隔离第一签绿灯 ≠ 可合并。批次 A 完成后必须过 `ui-worker` 三方视觉一致性核对；批次 B 完成后必须过全量门禁 + `code-reviewer` + `ui-worker` 最终复核，并交付真机第二签交接清单，待用户实机确认后方可合并。
7. **本轮明确不做 / 后置事项**：
   - **Codex CLI 多题整卷提交与异步问答**已明确后置至 [GitHub Issue #215](https://github.com/jarvislee90s-dot/tuvis/issues/215)，**严禁纳入本计划 B4 范围**；
   - macOS 远程新建会话、TIFF 内嵌解码、归档宿主文件预览、扩充 ZCode 未知版本首写协议继续维持暂缓边界；
   - 不修改桌面端 Tauri 本机设置与样式。

---

## UI 参考文件与裁决映射

本轮存在两份 HTML UI 参考线稿，**均含已采纳方案与未采纳对照方案**。实施工程师与 `ui-worker` 视觉审查子代理必须严格按以下边界执行，禁止误抄被否决方案或演示控件：

| 参考文件 | 必须参考（已拍板采纳，作为结构与视觉基准） | 明确不采用 / 禁止照搬（严禁落入生产代码） | 对应 Task |
| --- | --- | --- | --- |
| `docs/engineering/specs/2026-12-04-remote-settings-preview.html` | 1. 基本设置区「提示音 / 上传附件」的**左右滑动轨道式 Toggle Switch**（`.switch` 轨道 + 圆形滑块 + 开/关态背景与位移反馈）；<br>2. 外观选项按钮组 `.choice` 的**扁平（flat）选中态风格**（细描边 + 浅强调底，无厚重 `inset 0 -2px 0` 立体底线）；<br>3. 实时预览区三栏（看板 / 对话 / 文件预览）空间足横排、空间不足纵向堆叠的响应结构。 | 1. 评审专用「模拟窄屏」按钮（`#width-toggle`）；<br>2. 样板内的 `680px` 演示断点（生产沿用既有容器查询断点）；<br>3. 浏览器 `localStorage` 本地模拟保存机制（生产走既有宿主 `saveUiConfig`）；<br>4. 样板中的硬编码中文示例文案（生产必须走双语 i18n 键）。 | Task 4、Task 5、Task 12 |
| `docs/engineering/specs/2026-12-06-remote-web-ui-polish-wireframe.html` | 1. **待裁决 1 仅采用方案 B（轻色相 + 微结构）**：甲（看板）靛蓝轻色相 + **3 条**卡片列表结构；乙（对话）青绿轻色相 + **2 条**左右错开气泡结构；丙（详情）琥珀/橙轻色相 + **1 条**标题横杠＋正文行结构（`.scheme-b`）；<br>2. **待裁决 2 仅采用方案 A（极简文档风，借鉴 ZCode）**：无蓝框无嵌套的单层透明折叠行（`.fold-a-row` / `.fold-a-body`）、浅灰中性用户气泡（`.user-bbl-a`）、极浅行内 `code` 底色（`.code-new`）、统一正文与用户消息 `14px × R` + 思考/工具摘要与参数 `13px × R`、彻底消灭写死的 `11px`。 | 1. **禁止采用**待裁决 1 中的**缩略图方案 A**（纯灰中性 `.scheme-a`）；<br>2. **禁止采用**待裁决 2 中的**对话区方案 B**（轻胶囊边框 `.fold-b` + 淡蓝用户气泡 `.user-bbl-b`）；<br>3. **禁止采用**两处对比块中的「当前现状（问题对照）」栏样式；<br>4. 不照搬顶部评审切换条（`#themeSeg` / `#scaleSeg`）。 | Task 1、Task 3、Task 4、Task 5、Task 12 |

---

## File Structure Map

### 批次 A（纯前端，零后端改动）

| 文件路径（绝对路径前缀 `/Users/jarvis/Documents/tuvis-worktree2/`） | 变更类型 | 单一职责 | 所属 Task |
| --- | --- | --- | --- |
| `src/mobile/App.tsx` | 修改 | 改造 `LayoutThumbnail`（L120–137）为方案 B 轻色相＋微结构（甲 3 条 / 乙 2 条错开气泡 / 丙 1 条标题＋正文） | Task 1 |
| `src/mobile/Board.tsx` | 修改 | 统一顶栏右侧 7 个按钮（L2275–2374）视觉高度对齐左侧徽标 `1.75rem`，语言按钮横向自适应不加高，粗指针保 44×44 px 命中区 | Task 1 |
| `src/mobile/BoardSplitHandle.tsx` | 修改 | 统一样式类名与居中中性细线，移除常态蓝色抓手与到限蓝色横杠 | Task 2 |
| `src/mobile/SplitHandle.tsx` | 修改 | 与 `BoardSplitHandle` 共用统一居中中性细线样式与 hover/focus 反馈 | Task 2 |
| `src/mobile/workspace-layout.ts` | 修改 | 同步统一后的分隔条占位宽常量（`BOARD_SPLIT_HANDLE_WIDTH = DETAIL_SPLIT_HANDLE_WIDTH = 6`） | Task 2 |
| `src/mobile/TurnActivityGroup.tsx` | 修改 | 落地 A4 方案 A 极简文档风折叠行（去 `.fold-toggle` 蓝框与嵌套双框），次级阅读字号随 `R` 缩放 | Task 3 |
| `src/mobile/AnswerBubble.tsx` | 修改 | 用户消息气泡改用独立浅中性底色 token，正文对齐 `14px × R` | Task 3 |
| `src/mobile/message-render.tsx` | 修改 | 消除阅读区全部写死 `text-[11px]`（L977/1010/1026/1066/1087 等），改为随 `R` 缩放的元信息字号变量 | Task 3 |
| `src/mobile/SessionDetail.tsx` | 修改 | 阅读区元信息/思考/工具样式与 A4 统一，确保审批/问答/错误卡权重未降 | Task 3 |
| `src/mobile/RemoteSettings.tsx` | 修改 | A5 轨道 Toggle Switch（去 `aria-pressed`）+ 扁平 `ChoiceGroup`；A6 实时预览双品牌卡（Claude + ZCode）、A4 折叠行与气泡、`--pg` 底色 + `.md-body` 双语 Markdown | Task 4 |
| `src/mobile/mobile.css` | 修改 | 承载 A1 缩略图、A2 顶栏按钮、A3 统一分隔条（去甲栏冗余右边框与蓝横杠）、A4 极简折叠行/气泡/行内 code/字号 token、A5 轨道开关与扁平选项、A6 `.remote-preview-file > h3` 收窄与 `--pg` 底色 | Task 1–4 |
| `src/i18n/locales/zh.json`、`src/i18n/locales/en.json` | 修改 | 补齐 A6 双语 Markdown 预览样例键与必要无障碍文案，保持双语键集一致 | Task 4 |
| `scripts/remote-web-isolated-smoke.mjs` | 修改 | 扩展视觉验收截图采集模式（`--ui-audit`），输出生产 `dist-mobile` 全矩阵截图＋两份 HTML 线稿参照截图至临时目录 | Task 5 |

### 批次 B（后端 Rust + 前端 React/TS）

| 文件路径（绝对路径前缀 `/Users/jarvis/Documents/tuvis-worktree2/`） | 变更类型 | 单一职责 | 所属 Task |
| --- | --- | --- | --- |
| `src-tauri/src/services/zcode_control/capability/key.rs` | 修改 | 将 `MODE_INTERFACE_BUILD` 扩展为精确多版本切片 `MODE_INTERFACE_BUILDS`，纳入经取证的 `4.1.2.11125` | Task 6 |
| `src-tauri/src/services/zcode_control/capability/resolver.rs` | 修改 | 验证 `Capability::Mode` 命中多版本白名单后进候选＋账本确认，未知 build 仍严格返回 `needs_evidence` | Task 6 |
| `src/mobile/ZcodeControlPanel.tsx`、`src/mobile/SessionOptions.tsx`、`src/i18n/locales/{zh,en}.json` | 修改 | 前端针对 `needs_evidence` 提供独立双语提示文案，与「终端侧确认」分流 | Task 6 |
| `src-tauri/src/monitor/hooks.rs` | 修改 | `hook_command_spec_for_impl`（L285–316）对 `"claude"` 有 helper 即跨平台直启 helper、无 helper 回退 bash；更新回归锁测试 | Task 7 |
| `src-tauri/tauri.conf.json`、`scripts/release.sh`、`src-tauri/Cargo.toml` | 检查/修改 | 核查并补齐 macOS 正式构建产物随包分发 `tuvis-hook-listener` 并落盘 `~/.tuvis/bin/tuvis-hook-listener`（含 `+x`） | Task 7 |
| `src-tauri/src/inject/confirm.rs` | 修改 | 直发确认新增发送前用户消息基线（计数/锚点时间戳），维持 `Delivered` / `Submitted` / `Failed` 三态；在 `kimi`/`codex` 门控下激活 macOS 滞留补一次回车闭环 | Task 8、Task 10 |
| `src/mobile/MessageComposer.tsx`、`src/mobile/SessionDetail.tsx` | 修改 | 草稿提交版本化（`draftVersion` + 正文指纹）与晚到对账自动清稿，严格保护用户后续新输入不被清空 | Task 8 |
| `src-tauri/src/inject/macos_console.rs` | 新增 | `cfg(target_os = "macos")` 只读 `screen_probe` 底座：按 `tty → 宿主` 分发 Terminal.app / iTerm2 / tmux，带硬超时，无权限/异常严格返回 `None` | Task 9 |
| `src-tauri/src/inject/mod.rs`、`src-tauri/src/remote/mod.rs` | 修改 | 导出 `macos_console`，将 `RemoteState.screen_probe` 在 macOS 上接入 `macos_console::read_screen_lines_for_pid` | Task 9 |
| `src-tauri/src/inject/mode.rs`、`src-tauri/src/inject/approve.rs` | 修改 | 放宽 Kimi 底栏无冒号解析；补齐 Claude 底栏末 N 行结构化匹配（防正文干扰词）；接通 macOS 审批/模式回读核验 | Task 10 |
| `src-tauri/src/inject/question.rs`、`src-tauri/src/inject/question_screen_oc.rs` | 修改 | 实现带屏读核验的串行批量提交状态机（OpenCode / Claude Code / Kimi Code 三家专属规则、零重放多选 toggle、异常即停回报进度） | Task 11 |
| `src-tauri/src/remote/api.rs`、`src-tauri/src/remote/server.rs` | 修改 | 注册并实现 `POST /m/api/v1/session-question/submit-batch`（走配对鉴权、单会话互斥锁、锚点校验、无屏读返回 `unavailable`） | Task 11 |
| `src/mobile/QuestionCard.tsx`、`src/mobile/api.ts` | 修改 | 新增 `sessionQuestionSubmitBatch`；首批 3 家提问卡升级为本地整卷草稿＋单次批量提交，展示中途停住进度与无屏读只读降级 | Task 11 |

---

## 批次 A：前端 UI 界面与设置页精修（Tasks 1–5，轻量直接实现 + `ui-worker` 视觉验收）

> 本批次（Tasks 1–4）不要求 TDD 先写红测；直接按设计文稿与参考线稿实现，跑通既有相关测试确保无回归后提交，视觉质量与一致性统一由 Task 5 的 `ui-worker` 三方核对门禁把关。

### Task 1: A1 布局缩略图方案 B 与 A2 看板顶栏 7 按钮统一尺寸

**Files**:
- Modify: `/Users/jarvis/Documents/tuvis-worktree2/src/mobile/App.tsx` (L120–137 `LayoutThumbnail`)
- Modify: `/Users/jarvis/Documents/tuvis-worktree2/src/mobile/Board.tsx` (L2275–2375 顶栏右侧 7 按钮)
- Modify: `/Users/jarvis/Documents/tuvis-worktree2/src/mobile/mobile.css` (新增 `.layout-thumb*` 与 `.board-header-btn` 规范)

**Interfaces**:
- Consumes: `WorkspaceLayout` (`"a" | "b" | "c" | "ab" | "bc" | "abc"`), 既有 `data-testid="layout-thumbnail-${layout}"` / `data-testid="board-layout-thumbnail-${layout}"` / `data-panes` / `data-pane` 契约。
- Produces:
  - `LayoutThumbnail` 各栏内微结构：`data-pane="a"` 含 3 条卡片横条；`data-pane="b"` 含 2 条左右错开气泡；`data-pane="c"` 含 1 条标题横杠 + 正文行；
  - CSS 类 `.board-header-btn`（视觉高度严格 `1.75rem`，`min-width: 1.75rem`，语言按钮带 `.board-header-btn--wide` 允许横向扩展但 `height: 1.75rem` 不变；`@media (pointer: coarse)` 下用 `::after` 伪元素把命中区扩至 ≥ 44×44 px，不撑破桌面视觉高度）。

**Trade-off**：A2 粗指针命中区采用 `::after` 透明伪元素扩展而非直接拉大按钮视觉盒，避免在桌面窄甲栏或混合设备上顶栏高度溢出 `3rem` 导致按钮换行。

- [ ] **Step 1: 实现 A1 方案 B 缩略图与 A2 顶栏 7 按钮统一尺寸**

1. 在 `src/mobile/App.tsx` 改造 `LayoutThumbnail`：保持外层 `aria-hidden="true"`、`data-testid`、`data-panes`、`data-pane` 不变，按 `pane === "a" | "b" | "c"` 分别渲染 3 条卡片横条、2 条错开气泡、1 条标题横杠 + 2 条正文行，套用 `.layout-thumb-pane--a/b/c`（参照 `2026-12-06-remote-web-ui-polish-wireframe.html` `.scheme-b` 的靛蓝/青绿/琥珀轻色相，昼夜双态均可辨识）。
2. 在 `src/mobile/mobile.css` 新增 `.layout-thumb*` 昼夜双态样式与 `.board-header-btn`（`height: 1.75rem; min-width: 1.75rem; border-radius: 0.5rem; border: 1px solid var(--cb); background: var(--cbg);` + `:focus-visible` 焦点环 + `@media (pointer: coarse)` 下 `::after` 扩展命中区至 `max(44px, 2.75rem)`）及 `.board-header-btn--wide`（`width: auto; padding-inline: 0.375rem;`）。
3. 在 `src/mobile/Board.tsx`（L2275–2374）将 7 个顶栏按钮统一切换为 `.board-header-btn`（`language-toggle` 追加 `.board-header-btn--wide`），保持既有 `aria-label`、`aria-pressed`、`disabled` 与事件处理不变。

- [ ] **Step 2: 运行既有相关测试确保无回归**

```bash
pnpm test tests/mobile/RemoteUiReworkAcceptance.test.tsx tests/mobile/Board.test.tsx
```

预期通过：两文件既有全部用例全绿（如有依赖旧类名的旧断言按新规范同步调整）。

- [ ] **Step 3: 提交**

```bash
git add src/mobile/App.tsx src/mobile/Board.tsx src/mobile/mobile.css
git commit -m "feat(mobile): apply scheme-b layout thumbnails and unify board header button sizing"
```

---

### Task 2: A3 左右分栏线样式统一与移除蓝横杠

**Files**:
- Modify: `/Users/jarvis/Documents/tuvis-worktree2/src/mobile/workspace-layout.ts` (L55–58 分隔条占位宽常量)
- Modify: `/Users/jarvis/Documents/tuvis-worktree2/src/mobile/BoardSplitHandle.tsx` (L118–127 类名与样式)
- Modify: `/Users/jarvis/Documents/tuvis-worktree2/src/mobile/SplitHandle.tsx` (L196–220 类名与样式)
- Modify: `/Users/jarvis/Documents/tuvis-worktree2/src/mobile/mobile.css` (L1031–1093 移除甲栏冗余 `border-right`、移除常态蓝色抓手与到限蓝色横杠，新增共享 `.pane-split-handle` 居中中性细线)
- Test: `/Users/jarvis/Documents/tuvis-worktree2/tests/mobile/workspace-layout.test.ts`
- Test: `/Users/jarvis/Documents/tuvis-worktree2/tests/mobile/Ui2ScaleAndBoardSplit.test.tsx`

**Interfaces**:
- Consumes: `workspacePaneMetrics`, `layoutMinWidth`, `boardPaneWidthRange`, `BoardSplitHandleProps`, `SplitHandleProps`。
- Produces:
  - `BOARD_SPLIT_HANDLE_WIDTH = 6` 与 `DETAIL_SPLIT_HANDLE_WIDTH = 6`（均为 `0.375rem` / `w-1.5`）；
  - 共享 CSS 类 `.pane-split-handle`（`position: relative; background: transparent;` + `::after` 居中 `1px` 中性细线 `var(--stroke)`，`:hover` / `:focus-visible` 温和加深为 `var(--mut)`，无常态蓝条、无到限蓝横杠；`@media (pointer: coarse)` 用 `::before` 扩展左右命中区）。

**Trade-off**：两根分隔条统一为 `6px`（`0.375rem`）而非 `8px`，原因是三栏最低宽 `320 + 6 + 432 + 6 + 432 = 1196 ≤ 1200`、双栏 `432 + 6 + 432 = 870 ≤ 880`，可在不调大 `DEFAULT_LAYOUT_THRESHOLDS` 的前提下严格保持三档切换阈值稳定。

- [ ] **Step 1: 统一左右分栏线样式、移除蓝色横杠并同步度量常量**

1. 在 `src/mobile/workspace-layout.ts` 将 `BOARD_SPLIT_HANDLE_WIDTH` 统一为 `6`，更新注释并检查 `tests/mobile/workspace-layout.test.ts` 中写死 `8` 的旧期望值同步为 `6`。
2. 在 `src/mobile/mobile.css`：
   - 删除 `.workspace-grid[data-layout="ab"] > .workspace-pane-board, .workspace-grid[data-layout="abc"] > .workspace-pane-board` 的冗余 `border-right: 1px solid var(--stroke)`；
   - 删除 `.board-split-handle::after` 常态蓝色抓手与 `.board-split-handle[data-at-min="true"]::after, [data-at-max="true"]::after` 到限蓝色横杠规则；
   - 新增 `.pane-split-handle`（横向布局 `w-1.5`，居中 `1px` 中性细线 `::after`，hover/focus 时平滑提亮至 `2px` 中性强调色；`[data-range="none"]` 保持 `cursor: default` 与淡虚线；`@media (pointer: coarse)` 下 `::before` 扩展命中区）。
3. 在 `src/mobile/BoardSplitHandle.tsx` 与 `src/mobile/SplitHandle.tsx` 统一挂载 `pane-split-handle` 类，保留全部指针多指锁定、键盘方向键步进与 `aria-valuenow/min/max` 逻辑。

- [ ] **Step 2: 运行既有分栏与布局测试确保无回归**

```bash
pnpm test tests/mobile/workspace-layout.test.ts tests/mobile/Ui2ScaleAndBoardSplit.test.tsx
```

预期通过：分栏度量、限幅与拖拽回归测试全绿。

- [ ] **Step 3: 提交**

```bash
git add src/mobile/workspace-layout.ts src/mobile/BoardSplitHandle.tsx src/mobile/SplitHandle.tsx src/mobile/mobile.css tests/mobile/workspace-layout.test.ts
git commit -m "feat(mobile): unify board and detail split handles and remove blue limit bars"
```

---

### Task 3: A4 对话区极简文档风（方案 A）与统一阅读字号（消灭固定 11px）

**Files**:
- Modify: `/Users/jarvis/Documents/tuvis-worktree2/src/mobile/mobile.css` (新增 `--user-bubble-bg`、`--inline-code-bg`、阅读字号变量 `--read-body` / `--read-secondary` / `--read-meta`；改造 `.fold-toggle` 与 `.turn-activity-*` 为方案 A 单层透明行；更新 `.md-body code:not(pre code)`)
- Modify: `/Users/jarvis/Documents/tuvis-worktree2/src/mobile/TurnActivityGroup.tsx` (移除嵌套双框与蓝框，次级阅读字号挂 `--read-secondary`)
- Modify: `/Users/jarvis/Documents/tuvis-worktree2/src/mobile/AnswerBubble.tsx` (用户气泡改用 `bg-[var(--user-bubble-bg)]`，正文对齐 `--read-body`)
- Modify: `/Users/jarvis/Documents/tuvis-worktree2/src/mobile/message-render.tsx` (替换阅读区所有 `text-[11px]` 为 `text-[var(--read-meta)]` 或 `text-[var(--read-secondary)]`)
- Modify: `/Users/jarvis/Documents/tuvis-worktree2/src/mobile/SessionDetail.tsx` (确认思考/工具/代码块容器统一挂阅读作用域，审批/问答/错误卡权重不变)
- Test: `/Users/jarvis/Documents/tuvis-worktree2/tests/mobile/TurnActivityGroup.test.tsx`
- Test: `/Users/jarvis/Documents/tuvis-worktree2/tests/mobile/AnswerBubble.test.tsx`
- Test: `/Users/jarvis/Documents/tuvis-worktree2/tests/mobile/FontScaleContract.test.tsx`

**Interfaces**:
- Consumes: `[data-font-scale]`（`--cb-font-scale ∈ {0.5, 0.75, 1, 1.25}`）、`html[data-ui-scale]`（`--cb-ui-scale`）。
- Produces:
  - CSS 语义 token（白天与夜间皮肤独立定义）：
    - `--user-bubble-bg`（浅色如 `#eef1f7` 或各皮肤柔和混色；深色如 `rgba(255, 255, 255, 0.075)`）；
    - `--inline-code-bg`（浅色如 `rgba(15, 23, 42, 0.055)` + 细边 `var(--stroke-subtle)`；深色如 `rgba(255, 255, 255, 0.08)`）；
    - `[data-font-scale]` 内派生：`--read-body: calc(14px * var(--cb-font-scale, 1))`、`--read-secondary: calc(13px * var(--cb-font-scale, 1))`、`--read-meta: calc(12px * var(--cb-font-scale, 1))`；
  - CSS 类 `.fold-row-minimal`（透明单层折叠行，hover 柔和中性底 `var(--fold-hover)`，`:focus-visible` 保留 `var(--focus-ring)`，**零蓝框、零嵌套双框**）。

**Trade-off**：保持审批卡、问答卡与错误态继续使用各自的独立卡片边框与语义色，**仅对思考过程与工具调用折叠行应用方案 A 极简去框**，避免削弱高风险操作提示的视觉权重。

- [ ] **Step 1: 实现 A4 极简文档风对话区与统一阅读字号（消灭固定 11px）**

1. 在 `src/mobile/mobile.css`：
   - 在 `:root` 与 `.dark`（及各皮肤覆写）定义 `--user-bubble-bg`、`--inline-code-bg`、`--fold-hover`；
   - 在 `[data-font-scale]` 块内定义 `--read-body`、`--read-secondary`、`--read-meta`（严格基于 `px × var(--cb-font-scale, 1)`，不引用 `rem`）；
   - 新增 `.fold-row-minimal` 与 `.fold-body-minimal`（对齐 `2026-12-06-remote-web-ui-polish-wireframe.html` `.fold-a-row` / `.fold-a-body` 极简文档风，保留 `:focus-visible` 焦点环）；
   - 将 `.md-body code:not(pre code)` 背景由 `var(--cb)` 改为 `var(--inline-code-bg)` + `border: 1px solid var(--stroke-subtle)`。
2. 在 `src/mobile/TurnActivityGroup.tsx` 与 `src/mobile/SessionDetail.tsx` 将思考/工具折叠行切换为 `.fold-row-minimal` / `.fold-body-minimal`，去除外层多余嵌套边框，不改动审批/问答/错误卡的独立卡片样式。
3. 在 `src/mobile/AnswerBubble.tsx` 将用户气泡背景改为 `bg-[var(--user-bubble-bg)]`，正文使用 `text-[length:var(--read-body)]`。
4. 在 `src/mobile/message-render.tsx` 将全部阅读区 `text-[11px]`（代码块头、参数标签、计划标签等）替换为 `text-[length:var(--read-meta)]` 或 `text-[length:var(--read-secondary)]`。

- [ ] **Step 2: 运行既有对话渲染与字号测试确保无回归**

```bash
pnpm test tests/mobile/FontScaleContract.test.tsx tests/mobile/TurnActivityGroup.test.tsx tests/mobile/AnswerBubble.test.tsx tests/mobile/message-render.test.tsx tests/mobile/SessionDetail.test.tsx
```

预期通过：既有字号契约、折叠行、用户气泡与消息渲染单测全绿。

- [ ] **Step 3: 提交**

```bash
git add src/mobile/mobile.css src/mobile/TurnActivityGroup.tsx src/mobile/AnswerBubble.tsx src/mobile/message-render.tsx src/mobile/SessionDetail.tsx
git commit -m "feat(mobile): adopt minimalist doc-style chat folds and unified reading font tokens"
```

---

### Task 4: A5 设置页滑动开关与扁平选项 + A6 实时预览双卡与 Markdown 对齐

**Files**:
- Modify: `/Users/jarvis/Documents/tuvis-worktree2/src/mobile/RemoteSettings.tsx` (L55–171 `ChoiceGroup` & `LivePreview`；L291–347 两个开关)
- Modify: `/Users/jarvis/Documents/tuvis-worktree2/src/mobile/mobile.css` (新增 `.ui-switch` 轨道开关、`.ui-choice-flat` 扁平选项；修正 `.remote-preview-file` 底色为 `--pg`、收窄 `.remote-settings-preview-panes > article > h3`、对齐预览内折叠行与用户气泡至 A4 样式)
- Modify: `/Users/jarvis/Documents/tuvis-worktree2/src/i18n/locales/zh.json`
- Modify: `/Users/jarvis/Documents/tuvis-worktree2/src/i18n/locales/en.json`
- Test: `/Users/jarvis/Documents/tuvis-worktree2/tests/mobile/RemoteSettings.test.tsx`

**Interfaces**:
- Consumes: `TOOL_BRAND_COLORS` / `TOOL_BRAND_COLORS_DARK`（来自 `src/mobile/board-logic.ts`）、`renderMarkdown` 或 `ReactMarkdown + remarkGfm`（复用 `.md-body` 渲染双语静态 Markdown 样例）、`resolveRemoteTheme`。
- Produces:
  - `sound-pref-toggle` 与 `attachment-pref-toggle`：`role="switch"` + `aria-checked` + `.ui-switch`（**无 `aria-pressed` 属性**）；
  - `ChoiceGroup` 按钮使用 `.ui-choice-flat`（无 `inset 0 -2px 0` 立体底线阴影）；
  - `LivePreview`：看板区渲染 `data-testid="preview-card-claude"` 与 `data-testid="preview-card-zcode"` 两张静态卡片；对话区复用 `.fold-row-minimal` 与 `--user-bubble-bg`；文件区容器底色 `var(--pg)` 且内部 `.md-body` 渲染含 `h1`、`h2`、`h3`、`ul`/`ol`、`code` 的双语静态样例。

**Trade-off**：`ChoiceGroup` 使用独立的 `.ui-choice-flat` 类而非直接修改 `.ui-tab`，避免误伤远程工作区其他使用 `.ui-tab` 的真实页签控件。

- [ ] **Step 1: 实现 A5 滑动开关/扁平选项与 A6 实时预览对齐**

1. 在 `src/mobile/mobile.css`：
   - 参照 `2026-12-04-remote-settings-preview.html`（L65–70）新增 `.ui-switch`（轨道 + 圆形滑块 + `[aria-checked="true"]` 滑动与高亮 + `@media (prefers-reduced-motion: reduce)` 无过渡 + `@media (pointer: coarse)` 44px 命中扩展）与 `.ui-choice-flat`（扁平描边 + `[aria-pressed="true"]` 浅强调底，**绝无 `inset 0 -2px 0` 立体底线**）；
   - 将 `.remote-settings-preview-panes h3` 收窄为 `.remote-settings-preview-panes > article > h3`，避免污染 `.md-body h3`；
   - 将 `.remote-preview-file` 底色改为 `var(--pg)`（保持 `.remote-preview-board` 为 `var(--surface-board)`）；
   - 将 `.remote-preview-user` 与 `.remote-preview-tool` 对齐 A4 的 `--user-bubble-bg` 与 `.fold-row-minimal`。
2. 在 `src/mobile/RemoteSettings.tsx`：
   - 两个开关改为 `.ui-switch`，**删除 `aria-pressed`**，保留 `role="switch"`、`aria-checked` 与键盘切换；
   - `ChoiceGroup` 按钮切换为 `.ui-choice-flat`；
   - `LivePreview` 看板区渲染 Claude 与 ZCode 两张卡片，分别应用 `TOOL_BRAND_COLORS` / `TOOL_BRAND_COLORS_DARK` 与当前 `draft.accent`（`edge` / `top` / `tint` / `none`）；对话区使用 `.fold-row-minimal` + `--user-bubble-bg`；文件区用 `.md-body` 渲染双语静态 Markdown 样例（含 H1/H2/H3/列表/行内代码）。
3. 在 `src/i18n/locales/zh.json` 与 `src/i18n/locales/en.json` 同步补齐预览双语样例键，确保 `pnpm check:i18n` 通过。

- [ ] **Step 2: 运行既有设置页测试与 i18n 检查确保无回归**

```bash
pnpm test tests/mobile/RemoteSettings.test.tsx tests/mobile/RemoteAppearanceS5.test.tsx && pnpm check:i18n
```

预期通过：设置页回归与 i18n 键集一致性检查全绿。

- [ ] **Step 3: 提交**

```bash
git add src/mobile/RemoteSettings.tsx src/mobile/mobile.css src/i18n/locales/zh.json src/i18n/locales/en.json
git commit -m "feat(mobile): add toggle switches, flat choices, and aligned live preview in remote settings"
```

---

### Task 5: 批次 A 浏览器截图采集 + `ui-worker` 三方视觉一致性核对 + 批次 A 隔离门禁

**Files**:
- Modify: `/Users/jarvis/Documents/tuvis-worktree2/scripts/remote-web-isolated-smoke.mjs`（新增 `--ui-audit` 截图矩阵模式）
- Output (临时目录，**严禁入库**): `/tmp/tuvis-batch-a-ui-audit-<timestamp>/`

**硬性验收规定**：单测与 `pnpm check` 通过**不等于**批次 A 视觉验收通过。必须完成「生产渲染截图采集 → 参照线稿截图采集 → 派发 `ui-worker` 执行三方一致性核对 → 全部 PASS」闭环。

- [ ] **Step 1: 扩展受控回环脚本支持批次 A 全矩阵截图采集**

在 `scripts/remote-web-isolated-smoke.mjs` 中支持 `UI_AUDIT=1` 环境变量，在回环加载真实 `dist-mobile` 构建产物后自动采集以下生产截图（全部输出至 `OUT_DIR` 临时目录，不写入仓库）：
1. 宽屏三栏（1440×900）白天 + 夜间：验证 A2 顶栏 7 按钮齐高、A3 左右分栏线一致无蓝横杠；
2. 布局菜单展开态（白天 + 夜间）：验证 A1 方案 B（靛蓝 3 条 / 青绿 2 条错开气泡 / 琥珀 1 条标题＋正文）；
3. 对话区含思考过程 + 工具调用折叠/展开态 + 用户气泡 + 行内代码：分别在内容字号 `50%` / `100%` / `125%` × 界面大小 `100%` / `125%` 下截图，验证 A4 方案 A 与双轴独立不叠乘；
4. 设置页与实时预览区（宽屏 1280×900 与窄屏 390×844，白天 + 夜间，切换品牌点缀与中/英文）：验证 A5 轨道开关与扁平选项、A6 双卡与 `--pg` `.md-body` Markdown；
5. 同时用同一 Playwright 实例打开两份参考线稿（`file:///Users/jarvis/Documents/tuvis-worktree2/docs/engineering/specs/2026-12-04-remote-settings-preview.html` 与 `file:///Users/jarvis/Documents/tuvis-worktree2/docs/engineering/specs/2026-12-06-remote-web-ui-polish-wireframe.html`），截取对应参照视图（设置开关/扁平选项/预览 + 待裁决 1 方案 B + 待裁决 2 方案 A）放入 `OUT_DIR/reference/`。

- [ ] **Step 2: 运行批次 A 隔离构建、静态门禁、单测与截图采集**

```bash
pnpm check && pnpm test && pnpm build:mobile
OUT_DIR=/tmp/tuvis-batch-a-ui-audit UI_AUDIT=1 node scripts/remote-web-isolated-smoke.mjs
```

预期：`pnpm check`、`pnpm test`、`pnpm build:mobile` 与烟雾脚本全部退出码为 0，且 `/tmp/tuvis-batch-a-ui-audit/` 生成完整生产截图与参照截图。

- [ ] **Step 3: 派发带视觉能力的 `ui-worker` 执行三方一致性核对**

向 `ui-worker` 子代理提供自包含输入：
- 设计文稿路径：`/Users/jarvis/Documents/tuvis-worktree2/docs/engineering/specs/2026-12-06-remote-web-ui-and-cli-interaction-polish.md`（§1 批次 A）；
- 参照线稿截图目录：`/tmp/tuvis-batch-a-ui-audit/reference/`（并显式重申「UI 参考文件与裁决映射」中的采纳/排除边界）；
- 生产 `dist-mobile` 截图目录：`/tmp/tuvis-batch-a-ui-audit/`；
- 要求输出 **A1–A6 逐项 PASS / FAIL 三方一致性核对表**（设计文字表述 × HTML 参考线稿 × 生产渲染截图）。任何一项为 `FAIL` 即打回对应 Task 修复并重新采集核对，直至 6/6 全 `PASS`。

- [ ] **Step 4: 派发 `code-reviewer` 做批次 A 独立审查并确认仓库无截图残留**

```bash
git status -s
```

确认无任何 `.png` / 临时报告文件进入工作树。

- [ ] **Step 5: Commit（仅提交脚本扩展）**

```bash
git add scripts/remote-web-isolated-smoke.mjs
git commit -m "test(mobile): add ui-audit screenshot matrix to isolated smoke script"
```

---

## 批次 B：工具交互修复与 macOS 能力升级（Tasks 6–12）

### Task 6: B1 ZCode `4.1.2.11125` 协议取证、精确白名单扩展与前端 `needs_evidence` 文案分流

**Files**:
- Modify: `/Users/jarvis/Documents/tuvis-worktree2/src-tauri/src/services/zcode_control/capability/key.rs` (L19–25 与 `shipped_state`)
- Modify: `/Users/jarvis/Documents/tuvis-worktree2/src-tauri/src/services/zcode_control/capability/resolver.rs` (验证 L88–94 行为与单测)
- Modify: `/Users/jarvis/Documents/tuvis-worktree2/src/mobile/ZcodeControlPanel.tsx` / `/Users/jarvis/Documents/tuvis-worktree2/src/mobile/SessionOptions.tsx`
- Modify: `/Users/jarvis/Documents/tuvis-worktree2/src/i18n/locales/zh.json`、`src/i18n/locales/en.json`
- Test: `/Users/jarvis/Documents/tuvis-worktree2/tests/mobile/ZcodeModeControl.test.tsx`

**Interfaces**:
- Consumes: `CapabilityKey`（5 元组）、`Capability::Mode`、`CapabilityState::InterfaceMatched`、`codes::NEEDS_EVIDENCE`。
- Produces:
  - `const MODE_INTERFACE_BUILDS: &[&str] = &["3.17.2.9661", "4.1.2.11125"];`（**严格精确字符串匹配，禁止前缀/正则模糊匹配**）；
  - 前端 i18n 键 `mobile.zcode.needsEvidenceHint`（中文：「当前 ZCode 版本尚未收录该能力，等待版本核验」；英文：「This ZCode build has not been verified for this capability yet.」），与「请在终端确认」文案明确区分。

**Trade-off**：保持精确构建列表而非 `4.*` 前缀匹配，避免 ZCode 后续小版本无预告变更 `switchCollaborationMode` 协议时误放行写操作；代价仅是升级新 build 后需补一次取证登记。

- [ ] **Step 1: 协议取证前置检查 + Write the failing test**

先执行只读协议取证检查（若当前机器存在 `/Applications/ZCode.app`，核对 `Info.plist` 版本与 `switchCollaborationMode` 方法形状；隔离无装机环境则记录既有实证依据并仅放行已拍板版本 `4.1.2.11125`）。

在 `src-tauri/src/services/zcode_control/capability/key.rs` 与 `resolver.rs` 的 `#[cfg(test)]` 中新增 4 类用例，并在 `tests/mobile/ZcodeModeControl.test.tsx` 中新增 `needs_evidence` 文案分流断言：

```rust
// src-tauri/src/services/zcode_control/capability/key.rs #[cfg(test)]
#[test]
fn mode_interface_builds_exact_match_includes_4_1_2_11125_and_rejects_unknown() {
    let k_316 = CapabilityKey::new("macos", "3.16.2.8769", 3, "fp", 1);
    let k_317 = CapabilityKey::new("macos", "3.17.2.9661", 3, "fp", 1);
    let k_412 = CapabilityKey::new("macos", "4.1.2.11125", 3, "fp", 1);
    let k_unk = CapabilityKey::new("macos", "4.9.9.99999", 3, "fp", 1);

    assert_eq!(shipped_state(&k_316, Capability::Mode), Some(CapabilityState::InterfaceMatched));
    assert_eq!(shipped_state(&k_317, Capability::Mode), Some(CapabilityState::InterfaceMatched));
    assert_eq!(shipped_state(&k_412, Capability::Mode), Some(CapabilityState::InterfaceMatched));
    assert_eq!(shipped_state(&k_412, Capability::Send), None); // 不冒充全量 shipped
    assert_eq!(shipped_state(&k_unk, Capability::Mode), None);
}
```

```tsx
// tests/mobile/ZcodeModeControl.test.tsx
it("B1.2: reasonCode=needs_evidence 展示版本待核验提示，而非终端确认文案", () => {
  renderZcodeModeWithCapability({ enabled: false, reasonCode: "needs_evidence" });
  expect(screen.getByText(/尚未收录该能力|not been verified/i)).toBeInTheDocument();
  expect(screen.queryByText(/请在终端确认/)).not.toBeInTheDocument();
});
```

- [ ] **Step 2: Run test to verify it fails**

```bash
cd /Users/jarvis/Documents/tuvis-worktree2/src-tauri && cargo test services::zcode_control::capability
pnpm test tests/mobile/ZcodeModeControl.test.tsx
```

预期失败：`shipped_state(&k_412, Capability::Mode)` 返回 `None`；前端未针对 `needs_evidence` 分流展示版本待核验文案。

- [ ] **Step 3: Write minimal implementation**

1. 在 `src-tauri/src/services/zcode_control/capability/key.rs` 将 `MODE_INTERFACE_BUILD` 改为 `const MODE_INTERFACE_BUILDS: &[&str] = &["3.17.2.9661", "4.1.2.11125"];`，在 `shipped_state` 中对 `Capability::Mode` 使用 `MODE_INTERFACE_BUILDS.contains(&key.app_build.as_str())` 精确匹配（仍要求 `platform ∈ {"macos", "windows"}` 且 `protocol_version == KNOWN_PROTOCOL_VERSION`），返回 `Some(CapabilityState::InterfaceMatched)`。
2. 在 `src-tauri/src/services/zcode_control/capability/resolver.rs` 补充 `4.1.2.11125` 与未知 build `4.9.9.99999` 的 resolver 集成单测，确认 `4.1.2.11125` 在接口证据齐备时放行候选、首次切换写入账本，未知 build 仍短路返回 `closed(codes::NEEDS_EVIDENCE)`。
3. 在 `src/i18n/locales/zh.json`、`src/i18n/locales/en.json` 添加 `mobile.zcode.needsEvidenceHint`，并在 `src/mobile/ZcodeControlPanel.tsx` / `src/mobile/SessionOptions.tsx` 对 `reasonCode === "needs_evidence"` 单独分流渲染该提示。

- [ ] **Step 4: Run test to verify it passes**

```bash
cd /Users/jarvis/Documents/tuvis-worktree2/src-tauri && cargo test services::zcode_control::capability
pnpm test tests/mobile/ZcodeModeControl.test.tsx && pnpm check:i18n
```

预期通过：Rust 能力解析 4 类 build 用例与前端文案分流、i18n 检查全绿。

- [ ] **Step 5: Commit**

```bash
git add src-tauri/src/services/zcode_control/capability/key.rs src-tauri/src/services/zcode_control/capability/resolver.rs src/mobile/ZcodeControlPanel.tsx src/mobile/SessionOptions.tsx src/i18n/locales/zh.json src/i18n/locales/en.json tests/mobile/ZcodeModeControl.test.tsx
git commit -m "fix(zcode): add 4.1.2.11125 to exact mode whitelist and split needs_evidence copy"
```

---

### Task 7: B2 Claude macOS Hook 直启 helper 与发包分发核查

**Files**:
- Modify: `/Users/jarvis/Documents/tuvis-worktree2/src-tauri/src/monitor/hooks.rs` (L285–316 `hook_command_spec_for_impl` 及回归锁测试 `unix_semantics_keep_bash_form_without_windows_field`)
- Inspect / Modify: `/Users/jarvis/Documents/tuvis-worktree2/package.json` (`release:macos`), `/Users/jarvis/Documents/tuvis-worktree2/scripts/release.sh`, `/Users/jarvis/Documents/tuvis-worktree2/src-tauri/tauri.conf.json`

**Interfaces**:
- Consumes: `helper_command_for(&Path)`, `hook_command_for(&Path)`, `HOOK_LISTENER_HELPER_NAMES`。
- Produces:
  - `hook_command_spec_for_impl("claude", script_path, Some(h), false)` 返回 `HookCommandSpec { command: helper_command_for(h), command_windows: None, helper_path: Some(...) }`；
  - `hook_command_spec_for_impl("claude", script_path, None, false)` 仍回退 `bash_form`；
  - `hook_command_spec_for_impl("codex", script_path, Some(h), false)` 仍保持 `bash_form` 且 `command_windows: None`；
  - macOS 构建链路（`release:macos` / `tauri.conf.json`）确保 `--features hook-listener` 构建并随包分发 `tuvis-hook-listener`（含可执行权限）。

**Trade-off**：Claude 在 helper 缺席时继续回退 bash 而非拒绝注册，既彻底修复 macOS `AskUserQuestion` 结构化载荷丢失，又保留开发环境无 helper 时的最低状态上报兜底。

- [ ] **Step 1: Write the failing test**

在 `src-tauri/src/monitor/hooks.rs` 的测试模块更新/新增回归锁用例：

```rust
#[test]
fn claude_unix_uses_helper_when_present_and_falls_back_to_bash_when_absent() {
    let script = std::path::Path::new("/Users/u/.tuvis/hooks/status-hook.sh");
    let helper = std::path::Path::new("/Users/u/.tuvis/bin/tuvis-hook-listener");

    let with_helper = hook_command_spec_for_impl("claude", script, Some(helper), false);
    assert_eq!(with_helper.command, helper_command_for(helper));
    assert_eq!(with_helper.command_windows, None);
    assert!(with_helper.helper_path.is_some());

    let without_helper = hook_command_spec_for_impl("claude", script, None, false);
    assert_eq!(without_helper.command, hook_command_for(script));
    assert_eq!(without_helper.helper_path, None);

    // Codex unix 行为保持不变
    let codex_unix = hook_command_spec_for_impl("codex", script, Some(helper), false);
    assert_eq!(codex_unix.command, hook_command_for(script));
    assert_eq!(codex_unix.command_windows, None);
}
```

- [ ] **Step 2: Run test to verify it fails**

```bash
cd /Users/jarvis/Documents/tuvis-worktree2/src-tauri && cargo test monitor::hooks::tests::claude_unix_uses_helper
```

预期失败：`with_helper.command` 返回 `bash ...status-hook.sh` 而非 `tuvis-hook-listener`。

- [ ] **Step 3: Write minimal implementation**

1. 在 `src-tauri/src/monitor/hooks.rs`（L293–298）将 `("claude", true, Some(h))` 改为 `("claude", _, Some(h))`，更新函数文档注释与旧测试 `unix_semantics_keep_bash_form_without_windows_field`。
2. 核查 `package.json`（`release:macos` 需携带 `--features hook-listener` 或构建 `tuvis-hook-listener` sidecar）、`src-tauri/tauri.conf.json` 与 `scripts/release.sh`：若 macOS 正式包未把 `tuvis-hook-listener` 编入或拷入可执行目录，在此步补齐并在隔离 `TUVIS_HOME` 临时目录下验证 `install_hook_listener_helper` 能落盘可执行文件（`mode & 0o111 != 0`）。

- [ ] **Step 4: Run test to verify it passes**

```bash
cd /Users/jarvis/Documents/tuvis-worktree2/src-tauri && cargo test --features hook-listener monitor::hooks
```

预期通过：`monitor::hooks` 全部单测全绿，且 `cargo build --bin tuvis-hook-listener --features hook-listener` 成功产出可执行二进制。

- [ ] **Step 5: Commit**

```bash
git add src-tauri/src/monitor/hooks.rs package.json src-tauri/tauri.conf.json scripts/release.sh
git commit -m "fix(hooks): launch tuvis-hook-listener directly for claude on macos when present"
```

---

### Task 8: B2 发送确认基线增强与 `MessageComposer` 版本化晚到对账清稿

**Files**:
- Modify: `/Users/jarvis/Documents/tuvis-worktree2/src-tauri/src/inject/confirm.rs` (发送前用户消息基线结构体与 `stamp_hit_after_baseline` 纯核 + `await_direct_receipt` 接线)
- Modify: `/Users/jarvis/Documents/tuvis-worktree2/src/mobile/MessageComposer.tsx` (提交草稿版本 `draftVersion` / `submissionId` + 正文指纹 + 晚到对账监听)
- Modify: `/Users/jarvis/Documents/tuvis-worktree2/src/mobile/SessionDetail.tsx` (向 `MessageComposer` 透传最新已送达用户消息列表/尾戳摘要用于晚到对账)
- Test: `/Users/jarvis/Documents/tuvis-worktree2/tests/mobile/C08LateSendAck.test.tsx`
- Test: `/Users/jarvis/Documents/tuvis-worktree2/tests/mobile/MessageComposer.test.tsx`

**Interfaces**:
- Consumes: `stamp_of(&str)`, `MessagesPage`, `SendResult` (`status: "delivered" | "submitted" | "queued" | "failed"`).
- Produces:
  - Rust: `pub struct ConfirmBaseline { pub user_count: usize, pub last_user_stamp: Option<String>, pub captured_at_ms: i64 }` 与 `pub fn stamp_hit_after_baseline(pg: &MessagesPage, baseline: &ConfirmBaseline, stamp: &str) -> bool`（优先扫描基线之后新出现的 `role == "user"` 消息，扩大高产工具回合的用户侧窗口而不受最近 20 条工具输出挤出影响）；
  - Frontend: `MessageComposerProps` 新增可选 `recentUserMessages?: readonly { id?: string; seq?: number; content: string }[]`；组件内部维护 `pendingSubmittedRef`（含 `{ draftVersion: number; fingerprint: string }`），仅当 `currentDraftVersion === pending.draftVersion` 且正文指纹匹配时自动清稿并收敛横幅；若用户已继续编辑（`currentDraftVersion > pending.draftVersion`），**仅消退旧待核对横幅、绝对保留用户新输入**。

**Trade-off**：通过单调递增 `draftVersion` + 归一化指纹双重校验而非仅靠文本相等，防止用户删除后再输入相同短句时被晚到消息误清。

- [ ] **Step 1: Write the failing test**

在 `src-tauri/src/inject/confirm.rs` 追加高产回合基线命中单测，在 `tests/mobile/C08LateSendAck.test.tsx` 追加两条核心对账用例：

```rust
// src-tauri/src/inject/confirm.rs #[cfg(test)]
#[test]
fn baseline_hits_new_user_message_even_after_heavy_tool_burst() {
    let baseline = ConfirmBaseline { user_count: 1, last_user_stamp: Some("old msg".into()), captured_at_ms: 1000 };
    // 构造 1 条旧 user + 1 条新 user（带目标戳）+ 25 条 assistant/tool-result 紧随其后
    let mut msgs = vec![user_msg("old msg"), user_msg("please run tests [mobile Mac]")];
    for i in 0..25 {
        msgs.push(assistant_msg(&format!("tool output {i}")));
    }
    let page = MessagesPage { messages: msgs, ..Default::default() };
    assert!(stamp_hit_after_baseline(&page, &baseline, stamp_of("please run tests [mobile Mac]")));
}
```

```tsx
// tests/mobile/C08LateSendAck.test.tsx
it("B2.4a: Submitted 后对话流晚到匹配用户消息且用户未再编辑 → 自动清稿并收敛横幅", async () => {
  // 提交返回 { status: "submitted" } → 草稿保留 + 展示待核对提示
  // rerender 传入 recentUserMessages 包含该条正文 → 输入框清空、待核对横幅消退
});

it("B2.4b: Submitted 后用户已开始输入新内容，晚到对账只消退旧横幅、绝不清空新输入", async () => {
  // 提交 "first msg" 返回 { status: "submitted" }
  // 用户把输入框改为 "second draft"
  // rerender 传入 recentUserMessages 包含 "first msg" → 输入框仍为 "second draft"，旧横幅消退
});
```

- [ ] **Step 2: Run test to verify it fails**

```bash
cd /Users/jarvis/Documents/tuvis-worktree2/src-tauri && cargo test inject::confirm::tests::baseline_hits_new_user_message
pnpm test tests/mobile/C08LateSendAck.test.tsx
```

预期失败：`ConfirmBaseline` 尚未定义；`MessageComposer` 在 `Submitted` 后收到晚到用户消息不会自动清稿。

- [ ] **Step 3: Write minimal implementation**

1. 在 `src-tauri/src/inject/confirm.rs` 新增 `ConfirmBaseline` 与 `stamp_hit_after_baseline`（过滤 `role == "user"` 后仅检查基线之后新增条目，同时加大用户侧查询窗口防 20 条工具输出挤出），并在发送前捕获基线传给直发确认循环，维持 `Delivered` / `Submitted` / `Failed` 三态契约不变。
2. 在 `src/mobile/MessageComposer.tsx` 为草稿变化维护单调递增 `draftVersion`，提交返回 `submitted` 时记录 `{ draftVersion, fingerprint }`；监听 `recentUserMessages` 变化做晚到对账——命中后收敛横幅为已确认，**仅当 `draftVersion` 未递增且正文仍匹配指纹时才清空输入框**。
3. 在 `src/mobile/SessionDetail.tsx` 将当前会话对话流中最近用户消息列表稳定透传给 `MessageComposer`。

- [ ] **Step 4: Run test to verify it passes**

```bash
cd /Users/jarvis/Documents/tuvis-worktree2/src-tauri && cargo test inject::confirm
pnpm test tests/mobile/C08LateSendAck.test.tsx tests/mobile/MessageComposer.test.tsx
```

预期通过：Rust 确认基线单测与前端两条晚到对账核心用例全绿。

- [ ] **Step 5: Commit**

```bash
git add src-tauri/src/inject/confirm.rs src/mobile/MessageComposer.tsx src/mobile/SessionDetail.tsx tests/mobile/C08LateSendAck.test.tsx
git commit -m "feat(inject): add confirm baseline and versioned late-ack draft reconciliation"
```

---

### Task 9: B3 macOS 只读屏读 `screen_probe` 底座（Terminal.app / iTerm2 / tmux）

**Files**:
- Create: `/Users/jarvis/Documents/tuvis-worktree2/src-tauri/src/inject/macos_console.rs`
- Modify: `/Users/jarvis/Documents/tuvis-worktree2/src-tauri/src/inject/mod.rs` (声明 `#[cfg(target_os = "macos")] pub mod macos_console;`)
- Modify: `/Users/jarvis/Documents/tuvis-worktree2/src-tauri/src/remote/mod.rs` (L860–880 将 macOS 的 `ScreenProbeFn` 接入 `macos_console::read_screen_lines_for_pid`)
- Test: `src-tauri/src/inject/macos_console.rs` 内嵌 `#[cfg(test)]` 单元与宿主分发/降级测试

**Interfaces**:
- Consumes: `crate::window::normalize_tty`、`crate::window::tmux::list_panes_lines`、`crate::inject::engine::parse_panes_find`、`ScreenProbeFn = dyn Fn(&str, u32) -> Option<Vec<String>> + Send + Sync`。
- Produces:
  - `pub(crate) enum MacTerminalHost { Tmux { pane_id: String }, ITerm2 { tty: String }, TerminalApp { tty: String } }`；
  - `pub(crate) fn read_screen_lines_for_pid(pid: u32) -> Option<Vec<String>>`（解析 `pid → tty → MacTerminalHost`，依次尝试 tmux `capture-pane -p -t <pane>` → iTerm2 AppleScript 按 tty 匹配 `contents of s` → Terminal.app AppleScript 按 tty 匹配 `contents of t`）；
  - 所有外部子进程（`osascript` / `tmux`）设置硬超时（默认 `600ms`），超时立刻 kill 子进程并返回 `None`；无 Automation 权限、tty 无效、进程退出或脚本非零退出一律返回 `None`。

**Trade-off**：通过 `tty → 宿主` 精确分发（tmux / iTerm2 / Terminal.app）而非 AXUIElement 全局无障碍抓取，原因在于权限边界明确、延迟可控（实测 80–100 ms）且绝不误读非目标窗口；权限缺失严格返回 `None` 走现有 `Unavailable` 降级。

- [ ] **Step 1: Write the failing test**

在 `src-tauri/src/inject/macos_console.rs` 中先编写纯核解析与分发降级单测（使用可注入命令执行器 trait `CommandRunner` 隔离真实 `osascript`/`tmux`）：

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dispatch_prefers_tmux_pane_then_iterm_then_terminal_app() {
        let host = resolve_host_with_tmux_panes("/dev/ttys003", &["%12 /dev/ttys003".into()]);
        assert_eq!(host, MacTerminalHost::Tmux { pane_id: "%12".into() });
    }

    #[test]
    fn permission_denied_or_timeout_strictly_returns_none() {
        let runner = FakeRunner::err("Not authorized to send Apple events to Terminal.");
        assert_eq!(read_screen_with_runner(&runner, "/dev/ttys003", &[]), None);
        let timed_out = FakeRunner::timeout();
        assert_eq!(read_screen_with_runner(&timed_out, "/dev/ttys003", &[]), None);
    }

    #[test]
    fn invalid_or_missing_tty_returns_none_without_spawning() {
        let runner = FakeRunner::panic_if_called();
        assert_eq!(read_screen_with_runner(&runner, "??", &[]), None);
        assert_eq!(read_screen_with_runner(&runner, "", &[]), None);
    }
}
```

- [ ] **Step 2: Run test to verify it fails**

```bash
cd /Users/jarvis/Documents/tuvis-worktree2/src-tauri && cargo test inject::macos_console
```

预期失败：`macos_console` 模块尚未创建或函数未实现。

- [ ] **Step 3: Write minimal implementation**

1. 新建 `src-tauri/src/inject/macos_console.rs`：
   - 实现 `pid_to_tty(pid: u32) -> Option<String>`（复用 `ps -o tty= -p <pid>` + `/dev/` 归一，过滤 `??` 与空串）；
   - 实现带硬超时（`600ms`）的子进程执行器（子进程超时则 `child.kill()` + `wait()`，严禁僵尸进程与阻塞调用线程）；
   - 实现 `tmux capture-pane -p -t <pane_id>`、iTerm2 按 tty 匹配会话读 `contents`、Terminal.app 按 tty 匹配 tab 读 `contents`（均先检查进程在场，避免拉起未启动的终端应用）；
   - 任何错误/超时/空输出统一返回 `None`。
2. 在 `src-tauri/src/inject/mod.rs` 导出 `#[cfg(target_os = "macos")] pub mod macos_console;`。
3. 在 `src-tauri/src/remote/mod.rs`（L860–880）的 `ScreenProbeFn` 装配处补充 `#[cfg(target_os = "macos")]` 分支调用 `crate::inject::macos_console::read_screen_lines_for_pid(pid)`。

- [ ] **Step 4: Run test to verify it passes**

```bash
cd /Users/jarvis/Documents/tuvis-worktree2/src-tauri && cargo test inject::macos_console
```

预期通过：宿主分发、超时/拒权返回 `None`、无效 tty 零启动测试全部通过。

- [ ] **Step 5: Commit**

```bash
git add src-tauri/src/inject/macos_console.rs src-tauri/src/inject/mod.rs src-tauri/src/remote/mod.rs
git commit -m "feat(inject): add read-only macos screen_probe for terminal, iterm2, and tmux"
```

---

### Task 10: B3 三家模式回读修复、Kimi 滞留单补回车闭环与 macOS 审批/问答屏读接入

**Files**:
- Modify: `/Users/jarvis/Documents/tuvis-worktree2/src-tauri/src/inject/mode.rs` (放宽 Kimi 底栏无冒号解析；补齐 Claude 底栏末 N 行结构化匹配；在 macOS 开启三家模式回读)
- Modify: `/Users/jarvis/Documents/tuvis-worktree2/src-tauri/src/inject/confirm.rs` (在 `tool × os` 门控下仅对 `kimi` / `codex` 激活 macOS 滞留补一次回车闭环，明禁 `claude` / `opencode`)
- Modify: `/Users/jarvis/Documents/tuvis-worktree2/src-tauri/src/remote/api.rs` (解除此前仅 `#[cfg(windows)]` 才调 `read_screen_window` 的硬编码，统一走 `state.screen_probe` 缝覆盖审批/问答/模式)
- Test: `src-tauri/src/inject/mode.rs`、`src-tauri/src/inject/confirm.rs`、`src-tauri/src/remote/server.rs` 既有及新增单测

**Interfaces**:
- Consumes: `RemoteState.screen_probe`、`parse_mode_from_screen`、`triage_screen_recovery`。
- Produces:
  - `parse_kimi_mode_footer(lines: &[String]) -> Option<MamMode>`：兼容带冒号与无冒号实机底栏（如 `plan ... thinking`）；
  - `parse_claude_mode_footer(lines: &[String]) -> Option<MamMode>`：**仅扫描末 6 行底栏状态区域且带结构化边界特征**（如 `plan mode on` / `accept edits on` / `bypass permissions on` + 状态栏分隔/快捷键提示），正文出现 `plan mode` / `auto` 绝不误匹配；
  - `pub(crate) fn allows_stranded_enter_recovery(tool_id: &str) -> bool`：仅对 `"kimi" | "codex"` 返回 `true`，对 `"claude" | "opencode"` 及未知工具恒返回 `false`。

**Trade-off**：Claude 模式回读严格限定在末 N 行状态栏结构而非整屏正则，宁可在极端截断下返回 `None`（「请人工核对」）也绝不因对话正文提及 `plan mode` 产生假阳性抖动。

- [ ] **Step 1: Write the failing test**

在 `src-tauri/src/inject/mode.rs` 与 `src-tauri/src/inject/confirm.rs` 新增测试：

```rust
// src-tauri/src/inject/mode.rs #[cfg(test)]
#[test]
fn kimi_footer_accepts_colonless_plan_thinking_bar() {
    let lines = vec!["some output".into(), "plan  kimi-k2  thinking".into()];
    assert_eq!(parse_mode_from_screen("kimi", &lines), Some(MamMode::Plan));
}

#[test]
fn claude_mode_ignores_body_mentions_and_matches_footer_only() {
    let polluted_body = vec![
        "User asked: please switch to plan mode or auto".into(),
        "Assistant: discussing plan mode on in prose".into(),
        "".into(),
        "────────────────────────".into(),
        "> ".into(),
        "? for shortcuts".into(),
    ];
    assert_eq!(parse_mode_from_screen("claude", &polluted_body), Some(MamMode::Default));

    let plan_footer = vec![
        "normal reply".into(),
        "────────────────────────".into(),
        "> ".into(),
        "⏸ plan mode on (shift+tab to cycle)".into(),
    ];
    assert_eq!(parse_mode_from_screen("claude", &plan_footer), Some(MamMode::Plan));
}

// src-tauri/src/inject/confirm.rs #[cfg(test)]
#[test]
fn stranded_enter_recovery_gate_only_allows_kimi_and_codex() {
    assert!(allows_stranded_enter_recovery("kimi"));
    assert!(allows_stranded_enter_recovery("codex"));
    assert!(!allows_stranded_enter_recovery("claude"));
    assert!(!allows_stranded_enter_recovery("opencode"));
}
```

- [ ] **Step 2: Run test to verify it fails**

```bash
cd /Users/jarvis/Documents/tuvis-worktree2/src-tauri && cargo test inject::mode::tests::kimi_footer_accepts inject::mode::tests::claude_mode_ignores inject::confirm::tests::stranded_enter_recovery_gate
```

预期失败：Kimi 无冒号底栏未命中；Claude 模式未实现底栏限定解析；`allows_stranded_enter_recovery` 尚未定义。

- [ ] **Step 3: Write minimal implementation**

1. 在 `src-tauri/src/inject/mode.rs` 放宽 Kimi 底栏无冒号匹配、新增 Claude 末 6 行结构化底栏解析（拒绝正文污染），并移除 macOS 跳过模式回读的平台屏蔽。
2. 在 `src-tauri/src/inject/confirm.rs` 新增 `allows_stranded_enter_recovery` 门控函数；在直发超时后的屏读回查分支中，macOS 与 Windows 统一经 `screen_probe` 检查 16 字符尾探针，仅当 `allows_stranded_enter_recovery(tool)` 为真且确认滞留时补发一次 `Enter` 并复查 3 秒；对 `claude`/`opencode` 或 `screen_probe` 返回 `None` 时绝不补发 Enter。
3. 在 `src-tauri/src/remote/api.rs`（检查 L10155、L11230–11410 等直调 `windows_console::read_screen_window` 处）统一改为经 `state.screen_probe`（或 `read_screen_lines_platform`）调用，使 macOS 审批/问答 GET 初始化纠偏与动作后核对自动生效。

- [ ] **Step 4: Run test to verify it passes**

```bash
cd /Users/jarvis/Documents/tuvis-worktree2/src-tauri && cargo test inject::mode inject::confirm inject::approve
```

预期通过：三家模式解析正反例、滞留补回车门控与审批屏读用例全部通过。

- [ ] **Step 5: Commit**

```bash
git add src-tauri/src/inject/mode.rs src-tauri/src/inject/confirm.rs src-tauri/src/remote/api.rs
git commit -m "feat(inject): enable macos mode readback, kimi stranded-enter recovery, and screen_probe wiring"
```

---

### Task 11: B4 `POST /session-question/submit-batch` 后端串行核验状态机与前端 `QuestionCard` 整卷草稿改造

**Files**:
- Modify: `/Users/jarvis/Documents/tuvis-worktree2/src-tauri/src/inject/question.rs` (新增批量提交请求/响应模型与带屏读核验的串行状态机 `execute_batch_submit`)
- Modify: `/Users/jarvis/Documents/tuvis-worktree2/src-tauri/src/inject/question_screen_oc.rs` (OpenCode 单选留页判定与按目标页身份验收 Tab 切题)
- Modify: `/Users/jarvis/Documents/tuvis-worktree2/src-tauri/src/remote/api.rs` & `/Users/jarvis/Documents/tuvis-worktree2/src-tauri/src/remote/server.rs` (注册 `POST /m/api/v1/session-question/submit-batch`，鉴权、单会话互斥锁、无屏读返回 `unavailable`、锚点校验拒绝)
- Modify: `/Users/jarvis/Documents/tuvis-worktree2/src/mobile/api.ts` (新增 `sessionQuestionSubmitBatch` 与类型定义)
- Modify: `/Users/jarvis/Documents/tuvis-worktree2/src/mobile/QuestionCard.tsx` (OpenCode / Claude Code / Kimi Code 升级为整卷本地草稿＋单次批量提交，展示停住进度与无屏读只读降级)
- Modify: `/Users/jarvis/Documents/tuvis-worktree2/src/i18n/locales/zh.json`、`src/i18n/locales/en.json`
- Test: `src-tauri/src/inject/question.rs`、`src-tauri/src/remote/server.rs`、`/Users/jarvis/Documents/tuvis-worktree2/tests/mobile/QuestionCard.test.tsx`、`/Users/jarvis/Documents/tuvis-worktree2/tests/mobile/QuestionCardDraft.test.tsx`

**Interfaces**:
- **新增 HTTP 端点**：`POST /m/api/v1/session-question/submit-batch`（同既有 `/session-question/answer` 配对鉴权）
  - **Request JSON**（camelCase）：
    ```json
    {
      "sessionKey": "claude:sess_1",
      "questionId": "q_anchor_hash",
      "questionnaireAnchor": "q_anchor_hash",
      "answers": [
        { "questionIndex": 0, "selectedIndex": 1, "selectedIndices": [], "freeText": null },
        { "questionIndex": 1, "selectedIndex": null, "selectedIndices": [0, 2], "freeText": "custom note" }
      ]
    }
    ```
  - **Response JSON**（camelCase）：
    ```json
    {
      "status": "submitted | stopped | unavailable | rejected",
      "completedCount": 2,
      "totalCount": 3,
      "stoppedAtIndex": 2,
      "reasonCode": "anchor_mismatch | screen_probe_unavailable | verify_timeout | toggle_unverified | kimi_manual_confirm_required | null",
      "screen": { "heading": "...", "checked": [0, 2], "freeText": "..." }
    }
    ```
- **三家专属硬约束**：
  - **OpenCode**：区分单选自动翻页 vs 留页；按目标题身份验收 Tab 切题；长自由文本屏读确认上屏后再离题；终页 Confirm 核验提交；
  - **Claude Code**：单选自动翻页不补切题；多选留页显式切题；自由文本行内编辑核验；终页 Review 核验提交；
  - **Kimi Code**：多题单选不假设 `N → N+1`（按屏读实际落点定位）；多题自由文本严守**不代发确认键**约束（写完自由文本后返回安全停住态交由用户确认）；
  - **Codex CLI**：显式排除在本端点之外（返回 `rejected` / `unsupported_tool`，见 Issue #215）；
  - **通用安全红线**：任一步屏读核验失败即刻停住并回报进度，**严禁重放多选 toggle**；无可用屏读时直接返回 `unavailable` 且零发键。

**Trade-off**：批量提交在单会话互斥锁内同步串行推进而非前端逐题发请求，彻底消除移动弱网下跨题乱序、重复提交与半途断网丢上下文问题；代价是后端单次 HTTP 请求耗时与题目数成正比，故客户端必须放宽该请求超时并锁定提交按钮防重入。

- [ ] **Step 1: Write the failing test**

在 `src-tauri/src/inject/question.rs` 与 `src-tauri/src/remote/server.rs` 编写脚本化屏读序列驱动的 Rust 单测，并在 `tests/mobile/QuestionCardDraft.test.tsx` 编写前端整卷草稿与降级单测：

```rust
// src-tauri/src/inject/question.rs #[cfg(test)]
#[test]
fn batch_submit_stops_immediately_without_replaying_multiselect_toggle() {
    // 脚本化屏读：题 0 多选发送 toggle 后屏读仍未翻转
    let mut keys_sent: Vec<String> = Vec::new();
    let res = execute_batch_submit_with_scripted_screen("claude", /* ... */ &mut keys_sent);
    assert_eq!(res.status, BatchSubmitStatus::Stopped);
    assert_eq!(res.stopped_at_index, Some(0));
    assert_eq!(res.reason_code.as_deref(), Some("toggle_unverified"));
    // 绝不重试 toggle，也绝不继续发送后续题或最终回车
    assert_eq!(keys_sent.iter().filter(|k| k.as_str() == "space").count(), 1);
}

#[test]
fn batch_submit_kimi_freetext_never_sends_confirm_enter() {
    let mut keys_sent: Vec<String> = Vec::new();
    let res = execute_batch_submit_with_scripted_screen("kimi", /* multi-q with freetext */ &mut keys_sent);
    assert!(!keys_sent.contains(&"confirm_enter".to_string()));
    assert_eq!(res.reason_code.as_deref(), Some("kimi_manual_confirm_required"));
}

#[test]
fn batch_submit_returns_unavailable_with_zero_keys_when_screen_probe_none() {
    let mut keys_sent: Vec<String> = Vec::new();
    let res = execute_batch_submit_with_no_screen("opencode", /* ... */ &mut keys_sent);
    assert_eq!(res.status, BatchSubmitStatus::Unavailable);
    assert!(keys_sent.is_empty());
}
```

```tsx
// tests/mobile/QuestionCardDraft.test.tsx
it("B4.1: OpenCode/Claude/Kimi 多题草稿切换、勾选与输入期间零后端发键，点击提交仅发一次 submit-batch", async () => {
  // 渲染 2 题问卷（单选 + 多选），切题、点选、填自由文本 → 断言 fetch 调用次数为 0
  // 点击「提交」→ 断言仅发 1 次 POST /m/api/v1/session-question/submit-batch
});

it("B4.7: 无屏读能力时降级只读展示并禁用提交按钮，提示在终端作答", () => {
  // mock GET /session-question 返回 screenProbeAvailable: false
  // 断言提交按钮禁用且展示「当前终端不支持屏读核验，请在终端中作答」
});
```

- [ ] **Step 2: Run test to verify it fails**

```bash
cd /Users/jarvis/Documents/tuvis-worktree2/src-tauri && cargo test inject::question::tests::batch_submit
pnpm test tests/mobile/QuestionCardDraft.test.tsx
```

预期失败：`execute_batch_submit*` 与 `/session-question/submit-batch` 尚未实现；前端 `QuestionCard` 仍在点选单选/多选时立即发 POST。

- [ ] **Step 3: Write minimal implementation**

1. 在 `src-tauri/src/inject/question.rs` 与 `question_screen_oc.rs` 实现 `BatchSubmitRequest` / `BatchSubmitResponse` / `execute_batch_submit` 串行核验状态机：
   - 发键前核验问卷锚点与当前题身份；
   - 按 `opencode` / `claude` / `kimi` 三家专属规则执行单选/多选/长文本有界屏读核验与切题；
   - 任一步核验超时或失配立即中止，返回 `stopped`、`completed_count`、`stopped_at_index`、`reason_code` 与最新 `screen` 快照（绝不重放 toggle）；
   - `screen_probe` 返回 `None` 直接返回 `unavailable` 且零发键。
2. 在 `src-tauri/src/remote/api.rs` 与 `server.rs` 注册 `POST /m/api/v1/session-question/submit-batch`，走配对鉴权与单会话互斥锁；在 `GET /m/api/v1/session-question` 响应中补充 `questionnaireAnchor` 与 `screenProbeAvailable` 布尔标志供前端判定是否只读降级。
3. 在 `src/mobile/api.ts` 新增 `sessionQuestionSubmitBatch` 与对应 TS 类型。
4. 在 `src/mobile/QuestionCard.tsx` 为 `opencode` / `claude` / `kimi` 实现本地整卷草稿态（浏览、单选、多选、自由文本全本地零发键）、提交中锁定防重入、中途停住进度与屏读态展示、以及 `screenProbeAvailable === false` 时只读降级提示；在 `src/i18n/locales/{zh,en}.json` 同步补齐双语文案。

- [ ] **Step 4: Run test to verify it passes**

```bash
cd /Users/jarvis/Documents/tuvis-worktree2/src-tauri && cargo test inject::question remote::server
pnpm test tests/mobile/QuestionCard.test.tsx tests/mobile/QuestionCardDraft.test.tsx tests/mobile/QuestionNavigation.test.tsx && pnpm check:i18n
```

预期通过：后端三家脚本化屏读驱动（正常、跳题、折行、超时停住、无屏读降级、锚点失配）与前端草稿/单次提交/只读降级单测全绿。

- [ ] **Step 5: Commit**

```bash
git add src-tauri/src/inject/question.rs src-tauri/src/inject/question_screen_oc.rs src-tauri/src/remote/api.rs src-tauri/src/remote/server.rs src/mobile/api.ts src/mobile/QuestionCard.tsx src/i18n/locales/zh.json src/i18n/locales/en.json tests/mobile/QuestionCardDraft.test.tsx
git commit -m "feat(question): add verified serial submit-batch endpoint and full-draft question card"
```

---

### Task 12: 全量隔离门禁、`code-reviewer` 复审、`ui-worker` 最终视觉复核与真机第二签交接清单

**Files**:
- Verify only（不修改生产逻辑，除非门禁或审查发现回归需回炉修复）
- Output (临时目录，**严禁入库**): `/tmp/tuvis-final-ui-audit/`

- [ ] **Step 1: 运行批次 A + B 全量隔离门禁（含隔离 `TUVIS_HOME` 保护）**

```bash
pnpm check
pnpm test
pnpm build:mobile
cd /Users/jarvis/Documents/tuvis-worktree2/src-tauri && env -u TUVIS_HOME cargo test --features hook-listener && env -u TUVIS_HOME cargo clippy --all-targets --features hook-listener -- -D warnings
```

预期全部退出码为 0，零 warning、零失败用例、零触碰 `~/.tuvis/tuvis.db`。

- [ ] **Step 2: 采集最终生产 `dist-mobile` 截图并派发 `ui-worker` 做最终三方视觉复核**

```bash
OUT_DIR=/tmp/tuvis-final-ui-audit UI_AUDIT=1 node scripts/remote-web-isolated-smoke.mjs
```

派发带视觉能力的 `ui-worker` 子代理，对照「设计文稿 × 两份 HTML 线稿（仅采纳项）× 最终生产截图」输出最终 **A1–A6 逐项 PASS/FAIL 核对表**（必须 6/6 全 PASS，且额外核对批次 B 引入的 `needs_evidence` 提示与 `QuestionCard` 整卷草稿/停住进度条无视觉遮挡或溢出）。

- [ ] **Step 3: 派发 `code-reviewer` 与 `test-runner` 做独立终审与全量回归**

- `code-reviewer` 重点审查：
  - 批次 A 是否零触碰桌面端 UI、零残余固定 `11px`、零混入被否决线稿方案；
  - 批次 B 是否严守精确白名单（无前缀匹配）、macOS 屏读硬超时与 `None` 降级、Kimi/Codex 补回车门控（`claude`/`opencode` 禁补）、批量提交零重放多选 toggle、Kimi 自由文本不代发确认键、Codex CLI（Issue #215）未被误纳入。
- `test-runner` 在最终冻结候选上独立跑全量前后端回归并汇报结果。

- [ ] **Step 4: 清理临时产物并核对工作树纯净**

```bash
git status -s
```

确认无任何 `.png`、临时报告、调试日志进入仓库。

- [ ] **Step 5: 输出「真机第二签交接清单」交付用户**

汇总以下内容交由用户在真实 macOS 宿主与手机/浏览器上做第二签（**用户确认第二签通过前严禁合并主分支或推送**）：
1. 冻结候选 commit SHA 与 `dist-mobile` 产物 SHA-256 指纹；
2. 隔离第一签结果摘要（全量门禁、`code-reviewer` 结论、`ui-worker` A1–A6 三方核对表）；
3. **真机第二签逐项验证清单**（按「工具 × 平台 × 终端宿主 × 读写通道」记录「已验 / 降级已验 / 未运行」）：
   - 批次 A：A1–A6 真机手机/桌面昼夜与缩放目测；
   - B1：真实 ZCode `4.1.2.11125` 协作模式显示与首次切换落账；
   - B2：macOS Claude `AskUserQuestion` 成卡（非裸审批卡）＋ 晚到对账清稿（未编辑自动清空 / 已编辑保留新输入）；
   - B3：Terminal.app / iTerm2 / tmux 下三家模式回读、Kimi 滞留单补回车、关闭 Automation 权限后安全降级；
   - B4：OpenCode / Claude Code / Kimi Code 多题整卷一次提交、中途异常停住回报进度、无屏读只读降级；
   - 明确声明：Codex CLI 多题整卷提交与异步问答已后置至 [GitHub Issue #215](https://github.com/jarvislee90s-dot/tuvis/issues/215)，不计入本轮签收范围。

---

## 验收标准与风险清单

### 验收标准总览（什么算做完）

| 维度 | 通过线（全部满足方可签收） |
| --- | --- |
| **静态与构建门禁** | `pnpm check`（含 `check:capabilities`、`format:check`、`lint`、`check:i18n`、`check-error-codes`、`build`）、`pnpm build:mobile`、`cargo clippy --all-targets --features hook-listener -- -D warnings` 全绿。 |
| **自动化测试** | `pnpm test` 全绿；`cargo test --features hook-listener` 全绿；覆盖 A1–A6 与 B1–B4 全部测试要点（详见设计文稿 §5.1）。 |
| **三方视觉一致性（`ui-worker`）** | `ui-worker` 对生产 `dist-mobile` 真实浏览器截图 × 设计文稿 × 两份 HTML 线稿（仅采纳项）完成核对，A1–A6 6/6 全 `PASS`，且零截图入库。 |
| **安全与降级红线** | 无 Automation 权限或无效 tty 时 `screen_probe` 有界超时返回 `None`、`submit-batch` 返回 `unavailable` 且零发键；批量提交中途失配立即停住且零重放多选 toggle；Kimi 自由文本不代发确认键；晚到对账绝不清空用户新输入；Codex CLI（#215）未误入 B4。 |
| **真机第二签** | 用户在真实 macOS + 终端宿主 + ZCode `4.1.2.11125` + 三家 CLI + 手机端完成逐项核对并签收通过后，方可进入合并流程。 |

### 风险清单与缓解措施

1. **macOS Automation 权限弹窗阻塞（B3/B4）**：所有 `osascript` / `tmux` 调用放在阻塞池并配 `600ms` 硬超时＋强制 kill，失败返回 `None` 降级，绝不卡死 Axum 路由。
2. **macOS 正式包漏打 `tuvis-hook-listener`（B2）**：Task 7 强制核查 `release:macos` / `tauri.conf.json` / `scripts/release.sh` 并以空 `TUVIS_HOME` 校验落盘与 `+x` 权限。
3. **Claude 底栏模式正则被对话正文污染（B3）**：限定末 6 行结构化状态栏匹配，并以含 `plan mode` / `auto` 的正文干扰夹具做防回归锁定。
4. **视觉实现误抄未采纳线稿方案（A1/A4/A5）**：计划顶部设独立「UI 参考文件与裁决映射」表明确排除边界，并由带视觉能力的 `ui-worker` 在 Task 5 与 Task 12 两度执行三方一致性核对。
5. **前端晚到对账误清用户新输入（B2）**：Task 8 用不可变单调 `draftVersion` + 正文指纹双锁，并由 `C08LateSendAck.test.tsx` 两条正反用例强制锁定。
