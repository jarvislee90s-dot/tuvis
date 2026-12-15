# 远程 Web 与 Claude/macOS 合入 main 的产品级裁决

**日期**：2026-12-12
**状态**：active
**背景**：`test/claude-question-1b` 分支（远程 Web UI 大改造 + Claude/macOS 远程交互修复线）准备合入 `main`。合并前对设计取向、通道归属、能力边界做出一批产品级裁决。这些裁决在冲突解决之前就已确定，**不随本次合并的具体冲突处理而变化**。

**来源**：用户在场逐项裁决（2026-12-11 至 12-12 会话）；冲突面调研见 GitHub Issue。

---

## D-001 队列所有权按工具分流

**背景**：分支与 main 对「谁拥有队列」给了不同答案。main 的 D23 是「四 CLI 原生优先、专测隔离与收官路由」，分支另一条 D23 是「远程主动作与队列统一（逐回合派发）」。两者都叫 D23，但讲的是同一问题的不同侧面。

**决定**：**按工具分流**，且这不是新原则——是现有实现。逐工具的实际通道归属由代码事实反推：

| 工具 | 形态 | 实际写通道 |
| --- | --- | --- |
| opencode | 任意 | 原生 `opencode_native`（已归原生）；未归原生时 legacy 兼容队列 |
| codex | App | 无头 `codex queue` → `exec resume` |
| codex | CLI | 终端注入 |
| claude | 任意 | 终端注入 + 写前身份守卫 |
| kimi | 任意 | 终端注入（排队制） |
| zcode | 任意 | 官方控制接口，永不回退终端 |
| dsh | 任意 | `dsh_control` 原生转发官方宿主 |
| workbuddy / openclaw | 任意 | 不可写 |

**依据**：`inject/routing.rs` 在三方（base / main / branch）**SHA 完全一致**（`e223c013…`，397 行）——路由原则这一层从未分叉。它按宿主形态判定、工具无关。真正的分叉在上一层：main 的 `session_send` 在 routing 之前就委派给原生 hub（`api.rs` 的 opencode / zcode / dsh 三处早退），分支这三处为 0。

`codex app` 与 `codex cli` **不能按 tool_id 区分**——`AgentType` 只有 8 个变体，没有 codex-app。分流靠 `ProcessForm::{Cli, App}` 这个运行时字段。

**后果**：合并时不新增、不删除任何工具的原生/终端归属。分支缺的是 main 的「Layer 1 原生委派早退层」，合并动作是把 main 的 Layer 1 接到分支的 Layer 2 前面。

---

## D-002 macOS 写路径以分支守卫骨架为基

**背景**：base 上并不存在 macOS 写前身份守卫——main 和分支各自独立发明了一套。

| | main | 分支 |
| --- | --- | --- |
| 入口 | `mac_inject_text_evidence(pid, text)` | `send_plain_claude_to_bound_host` → `send_after_claude_approval` |
| 写前身份校验 | **只按 TTY 匹配标签页**，无 lstart / 前台进程组 / 空输入区复读 | `terminal_do_script_if_idle` 全套守卫 |
| 写后证据 | `WriteEvidence` 三态 + 不确定即禁换通道 | `read_verify_send_core` + focus-ready 脚本族 |

**决定**：以**分支的守卫骨架为基**，把 main 的 `WriteEvidence` / `InjectError` 证据事实嫁接进去。

**依据**：分支的守卫链已真机验证过正例（`delivered`）与负例（`kill -STOP` → `stop_unverifiable`，零写、无自动重试）；main 那套完全没有等价验证。main 的增量价值（写后证据三态、不确定禁止换通道）是可嫁接的事实层，不依赖它那套无守卫的写口骨架。

**后果**：
- 若合并时取 main 的 `RealInjector` 而只搬守卫常量，`FOREGROUND_GUARD_AWK` 会变成死代码（最多一条 unused 警告），中文环境下照旧裸写——**文本存活不等于可达**。
- 同一 Terminal.app 写口不能并存两套身份判据，所以没有「两套按通道分流」这个选项。

---

## D-003 前端以分支框架与视觉体系为底，main 原生面板作功能模块移植

**背景**：分支对 `OpenCodeNativePanel` / `DshQuestionGroupCard` / `opencodeQuestionDraft` **零引用**——不是取代了这些面板，是它根本没有这些面板（分支从 base 起，未见过 0.6.8/0.6.9 的原生能力）。main 对 `mobile.css` 只 +8 行，分支是 419 → 1961 行的完整 token/控件体系。

**决定**：

1. **UI 与框架以分支为底**。包括 workspace 布局、看板排序与置顶、视觉体系、会话选项、问答卡、发送主位。
2. **main 的原生面板作为功能模块移植进来**，按分支的视觉体系重贴样式。
3. 分支的 workspace 布局作**可选呈现层**挂入，不替换 main 的详情渲染骨架。

**依据**：
- 分支 `SessionDetail` 自己内建了降级路径（不传 workspace props 时走内部 fallback store），说明双模本来就是它的设计形态，「作可选层」不是硬掰。
- main 原生面板的 306 处 `className` 中绝大多数是框架无关的 Tailwind 原子类，在分支体系里原样有效。真正的摩擦只有 **38 处硬编码颜色**（amber / emerald）。
- 原生面板用到的 7 个 CSS 变量中，`--btnp` / `--cb` / `--cbg` / `--mut` / `--tx` 两侧都有定义；`--bd` / `--cd` **两侧都没定义**——这是 main 自身已有的缺陷（base 就如此），不是合并引入的。

**后果**：合并后前端是「两轴并存」——分支的主机身份轴（`hostId` / `pairingEpoch`）与 main 的窗口代际轴（`version` / `bootId` / `windowCreation`）。`Board` 的快照接受谓词、`SessionDetail` 的容器、`MessageComposer` 的路由早退都要按两轴改。分支的 `MessageComposer` 完全没有 `nativeRoute` 这个概念，需要补。

---

## D-004 写前守卫保持 Claude-only

**背景**：分支的 `macos_ordinary_claude_needs_target` 判据是 `tool == "claude" && !auto_relay && !jump && requires_bound_target`。非 Claude 工具走无守卫的 `terminal_do_script`。

**决定**：**不扩**。守卫保持 Claude-only。Codex CLI / Kimi / OpenCode 的终端写路径不走这道守卫，各自按自己的屏读判据。

**依据**：合并轮的验收标准应是「合并前后行为等价」。守卫扩面是独立改动，需要各自补红测 + 真机证据（守卫依赖 `macos_console` 屏读，Codex/Kimi 的空输入区判据不同，不是换个 tool_id 就行）。混进合并会让「合并是否引入回归」这个问题永远答不清。

**后果**：如实申报——不要把「守卫已就位」理解成「终端写路径整体都有身份校验」。

---

## D-005 桌面只管本机外观，远程皮肤在网页编辑

**背景**：base 的桌面「远程端外观」卡是编辑 + 保存并下发的完整控件（564 行）。

**决定**：

1. **网页／PWA 是远程皮肤唯一可编辑入口**（日夜底色、字体、圆角、品牌点缀）。在实际工作区预览，按可信配对主机隔离。
2. 桌面「远程端外观」卡降为**指引卡**：保留卡片标题、「网页是唯一编辑入口」的说明和跳转指引，不再渲染皮肤编辑控件，不再调用 `get_setting` / `set_setting`。
3. 旧的 settings KV（`remote_ui_config`）只作为网页首次初始化的可信初值，由 `/m/api/v1/ui-config` 只读下发。
4. 桌面本机主题仍由「外观与皮肤」块（`pages/settings.tsx`）管理，与本卡无关。

**依据**：UI 设计稿 §11.1 已定稿「网页是远程皮肤唯一可编辑入口」。网页端编辑链完整（`RemoteSettings.tsx` + `/m/api/v1/ui-config` 的 GET/PUT），桌面侧降级有替代入口，不会砍掉能力。

**后果**：`settingsTypography.test.ts` 保留 `main` 的逐文件标题映射 `headingsByFile`，仅将 `RemoteAppearanceSection.tsx` 的期望值由 `5` 调为 `1`。

---

## D-006 `inject_queue` 白名单必须覆盖 schema 全部列

**背景**：main 在 `migration.rs` 加了一道列白名单：`pragma_table_xinfo` 里任何不在名单中的列 → `Err(InvalidQuery)` → 该错误不归因于 OpenCode → `DB_INIT_FATAL` → `std::process::exit(3)`，**不降级继续**。

分支给同一张表加了 4 列（`held_reason` / `dispatch_reserved_at` / `dispatch_token` / `recovery_reason`），**一个都不在白名单里**。

**决定**：

1. 白名单必须扩到覆盖 `inject_queue` 的**全部列**。
2. **必须补一条防回归测试**：白名单必须覆盖 schema 定义的全部列。

**依据**：这个缺陷能潜伏至今，是因为没有任何测试在全新数据库上跑一遍合并后的 `migrate()`。已用 sqlite3 实测两段序列：全新安装第一次启动即 `exit(3)`；0.6.9 升级后第二次启动 `exit(3)`。成本是一个用例，收益是把「静默 exit(3)」变成「CI 红」。

**后果**：这是合并的**阻断项**——不修则合并树启动即死。

---

## D-007 分支 D23 改号为 D24

**背景**：两条 D23 撞号。

| | 时间 | 内容 |
| --- | --- | --- |
| main | 2026-11-24 01:39（`645dab35`） | 四 CLI 原生优先、专测隔离与收官路由 |
| 分支 | 2026-11-25 19:19（`75f7e15f`） | 远程主动作与队列统一（逐回合派发、主按钮语义） |

**决定**：**分支那条改号为 D24**，更新分支文档、代码注释及自动接力生产日志中的有效引用，保留历史测试标识符。main 的 D23 编号不动。

**依据**：main 的 D23 已进入 `AGENTS.md` 和随库分发的 `.agents/skills/cli-native-capability-probe/SKILL.md`——**已发布指令面**，改动面大。分支的逐回合派发引用属于内部资产，改号成本可控且不触碰已发布面。D24 两侧均未被占用。

**后果**：D-001 的按工具分流与该改号不冲突——两条决策讲的是不同层面（D23 讲通道选择原则，D24 讲终端注入侧的派发纪律）。

---

## D-008 远程 API 主路由强制核验主机与工具

**决定**：关键写操作和文件读取的主路由必须先核验 `expected_host_id` 与 `agent_type`。缺失、空白、不匹配或无法核验时拒绝请求，禁止猜测目标。

**后果**：通过后仍须核验适用的窗口代际与 DSH 实例，再处理幂等回放或执行操作。本条不改原生面板专用端点。

---

## D-009 远程文件预览统一为 20 MiB

**决定**：文本和图片的单文件预览上限均为 20 MiB（`20 * 1024 * 1024`，即 20,971,520 字节），与附件上传上限一致。

**后果**：本条更新 2026-11-12 D22 当批沿用的预览容量，目录准入与上传容量不变。恰达上限允许预览，超限拒绝。大文本分段呈现，保留安全读盘、计划文件只读校验和既有上传限制。

---

## D-010 Codex 排队面板默认展开

**决定**：面板首次挂载时默认展开，每条排队消息单独一行，多条全部显示，用户可手动折叠。

**后果**：展开状态不改变只读保护、草稿覆盖确认或按令牌恢复的条件。

---

## D-011 历史工作区查看、恢复与删除

**决定**：所有工具的归档都可留在历史工作区查看。仅终端类允许恢复，恢复后仍停留在历史工作区。App 类只读，不提供恢复。

**后果**：归档管理支持按工具批量删除。单条删除须区分工具、会话与实例，按所见版本进行乐观锁校验，版本不符不得误删。

---

## D-012 Claude 输入行残留时挂起队首

**决定**：写前发现输入行残留且确认正文未写入时，队首进入 `Held`（`input_line_residue`），保留原记录并阻塞后继，不直接标为失败。

**后果**：清除残留后由用户手动重试，或撤回该项。不得自动重发，可能已写出的未知结果仍按原动作核对。

---

## 附：本次合并的操作性判断（不进本台账）

以下属于**本次合并的施工判断**，随分支持久性无关，记录在 GitHub PR 评论中，不进 `decisions/`：

- 合并机制用 merge 而非 rebase（333 提交 × 73 冲突文件被触及 1037 次）
- 范围裁剪（24 份旧文档 / 40 张截图 / 5 个验收脚本的处置）
- 冲突解决的具体落点与取舍

本台账只记录会长期影响产品行为与验收口径的结论。

---

## 状态

| 条目 | 状态 |
| --- | --- |
| D-001 队列所有权按工具分流 | active |
| D-002 macOS 写路径以分支骨架为基 | active |
| D-003 前端以分支为底、原生面板作模块移植 | active |
| D-004 守卫保持 Claude-only | active |
| D-005 桌面只管本机外观 | active |
| D-006 白名单须覆盖全部列 + 防回归测试 | active |
| D-007 分支 D23 改号 D24 | active |
| D-008 远程 API 主路由强制核验主机与工具 | active |
| D-009 远程文件预览统一为 20 MiB | active |
| D-010 Codex 排队面板默认展开 | active |
| D-011 历史工作区查看、恢复与删除 | active |
| D-012 Claude 输入行残留时挂起队首 | active |
