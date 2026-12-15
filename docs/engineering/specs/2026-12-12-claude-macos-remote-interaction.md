# Claude/macOS 远程交互：写入口、整卷答题与回执设计

本文是 Claude Code 在 macOS 上经兔维斯远程操控的**设计权威**，合并了 2026-12-06 UI 精修批次的批次 B（macOS 能力升级）与 1B 系列六次迭代（fix2–fix6、locale 守卫）的最终结论。

范围限定：Claude Code、macOS、Terminal.app／iTerm2／tmux 终端宿主。不改普通 Hook 通道语义，不改 Type type something，不改 Codex／OpenCode／Kimi 的既有路径。**Codex CLI 的整卷答题明确后置**。

本文回答「要什么、怎么判定」。验证过什么由 [验收记录](../acceptance/2026-12-12-remote-web-and-claude.md) 回答；探测事实由 [调研与证据](../evidence/2026-12-12-remote-web-and-claude-probes.md) 回答。

---

## 1. 为什么 Claude 需要专门的写入口

Claude Code 的 TUI 在 macOS 上有几个与其他工具不同的行为，直接决定了写入口必须专门设计：

| 行为 | 后果 |
| --- | --- |
| 审批对话框（`AskUserQuestion`）会盖住输入区 | 盲写正文会打在对话框上，或触发误操作 |
| 作答后 TUI 会重绘，`❯` 输入框需要重新出现才算可写 | 「发出去了」不等于「落进去了」 |
| 多题问卷有 Review 页与逐题阶段 | 一次性发完全部按键必然出错（toggle 非幂等） |
| 单选题选中后可能自动翻页，也可能留页需显式切题 | 不能假设 `N → N+1` |
| 终端内容是属性层高亮，字符级屏读看不到选中态 | 部分状态只能靠本地记忆 |

因此 Claude 的远程写路径必须满足三条：

1. **写前证明目标仍然是那个目标**——同一 pid、同一 TTY、同一启动时刻、同一前台进程组；
2. **写后证明落到了终端**——屏读复核，而不是假设；
3. **结果不可证明时保留未知**——不谎报送达，不自动重投。

---

## 2. 写前环境守卫（普通消息）

### 2.1 为什么需要

只按 TTY 匹配标签页不足以防漂移：标签页顺序会变、同一个 tty 会被复用、进程会被停止后接管。历史事故是「正文打进了错误会话」，在用户看来就是消息凭空消失或者出现在别的会话里。

### 2.2 守卫的判据

在 `do script` 紧邻的上一句执行（**不能移到锁外预检**，也不能跳过）：

```
/bin/ps -p <pid> -o tty= -o lstart= -o pgid= -o tpgid= -o stat= | /usr/bin/awk ...
```

`ps` 的输出形态**取决于 locale**：

| 环境 | 输出形态 | 列数 |
| --- | --- | --- |
| `LC_ALL=C` | `ttys003 Fri Dec 11 16:38:30 2026 4608 4608 S+` | 9 |
| `LANG=zh_CN.UTF-8` | `ttys003 五 12月/11 16:38:30 2026 4608 4608 S+` | 8 |

中文下 `lstart` 少一个字段。因此**必须从右侧取固定后缀**：

| 位置 | 含义 |
| --- | --- |
| `$1` | TTY |
| `$2` … `$(NF-3)` | 本地化的 `lstart`，用单空格拼回后与已绑定的启动时间**逐字比较** |
| `$(NF-2)` | `pgid` |
| `$(NF-1)` | `tpgid` |
| `$NF` | `stat` |

### 2.3 拒绝条件（全部为硬拒绝，不输出 `bound`）

| 条件 | 为什么 |
| --- | --- |
| `NF < 8` | 字段不足或输出被截断 |
| 启动时间不含 `:` | 只有日期没有时刻，是残缺字段 |
| TTY 不相等 | 目标换了标签页 |
| 启动时间不等于已绑定值 | 同一 tty 上是另一个进程 |
| `pgid` / `tpgid` 非纯数字、不相等、或 ≤ 0 | 不是前台进程组 |
| `stat` 不以大写状态字母起头 | 列错位（例如拿到 `++`） |
| `stat` 不含 `+` | 不是前台 |
| `stat` 含 `T` 或 `Z` | 进程被停止或已成僵尸 |
| **不是恰好一行记录** | 多行意味着管道被污染或目标已漂移；空输入也不算核实成功 |

契约是「核对**可信的** `ps` 输出」，而不是「任意串都能判否」。任一行不合形即整体否决。

### 2.4 不采用「只在一侧强制 `LC_ALL=C`」

绑定时的启动时间来自 `ps`（本地化），写前校验也走同一 `ps`，两侧同源可比。强制单侧会让中文绑定串与英文输出恒不等，反而恒定失败。

### 2.5 守卫的适用范围

守卫目前**只覆盖 Claude 的普通消息主路径**，判据是：

```
tool == "claude" && !auto_relay && !jump && requires_bound_target
```

另外收窄地覆盖一种组合：**显式插队在「已识别 `Aborted` 的非运行 Claude」上**复用同一守卫写入口——非运行本就不会触发 Esc 前置，但普通文本通道没有屏读守卫，可能在残留对话框或非空输入区上打字。

**Codex CLI、Kimi、OpenCode 的终端写路径不走这道守卫**，它们各自有自己的屏读判据。此事如实申报：不要把「守卫已就位」理解成「终端写路径整体都有身份校验」。

### 2.6 失败语义

守卫失败 = **确证零写**：

- 不发送正文；
- 队列项保留（`held_reason = stop_unverifiable`，`sent_at` 为空）；
- **不自动重试**。

---

## 3. 整卷答题（批次提交）

### 3.1 交互契约

| 编号 | 要求 | 通过线 |
| --- | --- | --- |
| 前端整卷草稿 | 用户可在远程页自由浏览全部题目、完成单选／多选／自由文本填写（**本地草稿状态，期间不向终端发键**），答完全部必填题后点击一次「提交」 | 切换题目、改选、输入自由文本均不触发后端发键请求；点击「提交」才发出唯一一次 `POST /session-question/submit-batch` |
| 端点契约 | 请求体含 `session_key`、`question_id` / `questionnaire_anchor`（问卷身份锚点，防提交到过期或已切换的问卷）、`answers`（按题序：单选索引、多选索引集、可选自由文本）。响应体含 `status`（`submitted` / `stopped` / `unavailable` / `rejected`）、`completed_count`、`total_count`、`stopped_at_index`、`reason_code`、`screen`（最新屏读快照） | 鉴权与既有 `/session-question/*` 一致；锚点不匹配直接 `rejected` 且零发键；成功与中途停住均返回结构化进度与最新屏读快照 |
| 提交中锁定 | 提交中按钮锁定防重入；返回部分完成或异常停住时，卡面展示「已执行到第 K 题 / 停住原因 / 当前终端状态」 | 允许用户到终端核对，**不自动一键重放整个问卷** |

### 3.2 后端串行执行状态机（严禁固定延时盲发）

在单会话互斥锁内按题串行驱动既有按键阶段机。每一步必须满足闭环：

1. **发键前校验**：屏读核验当前仍在同一份问卷且位于预期题目（身份对位）。
2. **发键后核验**：轮询屏读核验目标状态（目标题到达 / 多选勾选态翻转 / 自由文本已上屏——长文本给充裕的有界等待预算，不用固定短延时或死等）。
3. **终页提交核验**：全部题目完成后核验已到达 Confirm / Review 页，再执行最终提交并核验离页。
4. **异常即停**：任一步核验超时、题干失配或勾选态不符，**立即停住并回报已执行进度与当前屏读态**。**严禁盲目重放多选切勾**（toggle 非幂等）。

### 3.3 Claude 专属约束

| 约束 | 要求 |
| --- | --- |
| Hook 载荷完整 | 前置依赖 `tool_name="AskUserQuestion"` 与 `tool_input` 完整保留，否则只能收到裸审批标记、压住结构化问答 |
| 三种 TUI 行为严格区分 | 单选**自动翻页**、多选**留页**（需显式切题）、自由文本**行内编辑** |
| Review 页提交 | 全部题目完成后在 Review 页核验再提交 |

### 3.4 无屏读 Conservative 降级

宿主无可用屏读时（未授权 Automation、未知终端宿主、`screen_probe` 不可用）：

- 批量提交端点直接返回 `unavailable`，**零按键**；
- 前端明确降级为只读展示题目并提示「当前终端不支持屏读核验，请在终端中作答」；
- **不承诺自动整卷**。

### 3.5 最终确认只认当前终端目标的可靠证据

这是 1B 迭代的核心教训。旧缺陷有两类：

| 旧缺陷 | 后果 |
| --- | --- |
| 允许把最后一条回合行与**屏幕其他位置**的历史 `quota` / `API Error` 拼成离场证据 | 旧错误文案被当成本次离场 |
| 旧屏成功分支先短路，不要求同帧目标一致、不要求可靠离场 | 错目标 + 旧成功文案 → 误报 `submitted/verified` |

**修法**：

| 改动 | 说明 |
| --- | --- |
| `pre_confirm` 基线入参 | 确认键发送前的帧快照，传入三态分类器 |
| 终态文案只认 `last_turn..` | 错误行必须落在**最后一个带 payload 的回合行及其之后**，不与历史拼接 |
| 终态行必须「新出现」 | 若确认前基线里已有同一行 → 历史文案，不算证据 |
| `→` 只在该回合内否决 | 历史 `→` 不再一律否掉新终态 |
| 短标题归属 | Review 只画 `● 短标题` 时也能认出本卷（唯一匹配的题目 header） |
| Review 在场按 composer 排序 | Review 全部位于 composer **之前** = 历史画面，不否决离场 |
| 单一门禁 | `claude_scan_gate = claude && 原生探针已武装 && 最终键 typed Dispatched && final_target_ok() && 三态判据 == Left`。gate 不成立（scan 来源）→ `submitted = false`，不得用旧屏文案绕过。非 scan 来源 → 保留既有旧屏口径 |

### 3.6 Hook 通道的原生绑定

Hook 通道的 mark 会话需要**写前**用同会话主转写做可独立验证的绑定：

- 条件：唯一未闭合调用 + 题面逐题全等 → `claude:tool_use:<id>`；
- 不满足时保持旧的 mark 只读语义（不武装探针、不放宽条件）；
- **未绑定成功的 mark 会话仍可能报 `verify_timeout`**——这是保守取舍，不是缺陷。

### 3.7 前端草稿令牌与晚到对账

| 机制 | 要求 |
| --- | --- |
| 草稿版本化 | 每次提交赋予单调递增的提交草稿版本及对应正文指纹 |
| 提交开始即捕获令牌 | `const submissionToken = activeTokenRef.current`，**不等锁返回** |
| 令牌生命周期 | 每次 effect setup 新建令牌，cleanup 只作废该次自己的令牌（`activeTokenRef` + `revokedTokensRef`），避免 StrictMode 的 `setup→cleanup→setup` 把仍在挂载的卡永久标成已卸载 |
| 准入复检 | 获锁后 + 登记 hold 前各查一次：令牌仍活跃 + 配对纪元 + 会话 + 锚 + `batchSupported` + `screenProbeAvailable` + `stale` + 宿主阻断 + 复查未决 |
| Submitted 时的处理 | 暂保草稿并展示中性待核对提示；随后若轮询/SSE 刷出匹配本次提交的已送达用户消息，**自动清掉本次提交草稿并收敛为已确认** |
| **核心不变式** | 若用户在此期间已编辑输入框（版本递增或内容变化），晚到对账**只能把旧提交状态收敛为已确认，绝不允许清空或覆盖用户后续新输入**；提交草稿版本递增时，按 version 或副动作切分，避免拼接清晰文案后丢弃后备草稿 |
| 复查调用的归属 | 父层复查在**递增 GET 代际之前**调 `isActiveCard()`；旧卡回执不抢占新卡代际 |
| 复查写状态 | 复查时接纳完整的可写状态：除两个宿主字段外，同时合并 `screenProbeAvailable` / `batchSupported` / `questionnaireAnchor`；若复查响应不可写则如实落到卡上（不拼旧可写状态） |
| 唯一准入结果 | `retryEligible` 增加 `!stale` 与 `info.screenProbeAvailable === true`；按钮 disabled、POST 守卫、「可安全重试」文案**三处共用同一判定** |

### 3.8 三态定义

| 状态 | 含义 | 判据 |
| --- | --- | --- |
| `Delivered` / `verified` | 已送达并确认 | 探针或屏读给出可靠离场证据 |
| `Submitted` / `possibly_delivered` | 已注入未确认 | 疑似注入且未证实失败（如屏读无滞留草稿、探针窗尽未证实失败） |
| `Failed` | 确定未发送 | 注入本身失败，或滞留补回车复查仍未中 |

**不能把「注入失败」和「可能已写、结果未知」混起来。** 后者必须保留为待核对，不得当作普通未发送项重投。

---

## 4. macOS 终端只读屏读底座（`screen_probe`）

### 4.1 定位

在 `src-tauri/src/inject/` 下提供与 `windows_console.rs` 语义对等的 `cfg(target_os = "macos")` 只读屏读底座，向 `mode.rs`、`confirm.rs`、`approve.rs`、`question.rs` 提供统一的平台无关屏读抽象。不破坏 Windows 现有实现。

### 4.2 宿主分发与降级红线

| 宿主 | 读法 |
| --- | --- |
| Terminal.app | AppleScript `get contents of selected tab`，按 tty 匹配标签内容（实测 80–100 ms，须设单次调用硬超时） |
| iTerm2 | AppleScript `get contents of current session`，按 tty 匹配 |
| tmux | `tmux capture-pane -p -t <pane>` |

**降级红线**：无 Automation 权限、tty 无法映射、进程已退出、AppleScript 超时或返回异常 → 一律返回 `None` 走现有 `Unavailable` 降级。**绝不可把屏读失败伪装成「无滞留」「Default 档」或「已切档」。**

### 4.3 解锁的能力

| 能力 | 范围 | 约束 |
| --- | --- | --- |
| 模式回读与写后核验 | OpenCode / Kimi Code / Claude Code | Claude 补充底栏短标签结构化匹配，**严格限定在底栏区域（末 N 行状态栏结构），严禁整屏裸搜 `auto` / `plan mode` 等易被正文污染的词** |
| Kimi（macOS）滞留自动补回车 | **严格限定仅 `kimi` 与 `codex`** | 直发超时未在会话文件命中 → 屏读用 16 字符尾探针判定文本是否滞留在输入行 → 仅当确认滞留时补按一次 `enter` → 复查 3 秒。**双禁令：绝不盲目重发整条正文；绝不对 `claude` 或 `opencode` 触发补回车** |
| 审批与问答屏读核验 | macOS 全终端 | 接入既有审批与问答屏读回执通道（GET 初始化纠偏 + 交互动作后延迟核对） |

---

## 5. Hook 通道与 helper 分发

### 5.1 macOS Claude Hook 直启 helper

旧行为：`hook_command_spec_for_impl` 仅在 `windows_semantics == true` 时为 Claude 启用 helper，macOS 走 bash 脚本回退路径，导致 `tool_name="AskUserQuestion"` 与 `tool_input` 结构化载荷在事件通道中丢失，进而被裸审批标记压住。

**定案**：对 `"claude"` 不再以 `windows_semantics == true` 为前提——只要 `~/.tuvis/bin/tuvis-hook-listener` helper 路径存在，macOS 与 Windows 均直启 helper；仅当 helper 缺席时回退 bash 脚本形态。

| 通过线 | 检查 |
| --- | --- |
| 已安装 helper 的 macOS | 注册的 Claude Hook 命令指向 `tuvis-hook-listener` |
| 发起 `AskUserQuestion` | 事件载荷完整保留 `tool_name` 与 `tool_input`，远程端准确呈现问答卡而非裸审批卡 |
| 删除/隐藏 helper 后重新注册 | 安全回退 bash |

### 5.2 helper 随包分发是硬依赖

`scripts/prepare-hook-helper.mjs` 在 `src-tauri/tauri.conf.json` 的 `beforeBuildCommand` 里被调用，负责把 `tuvis-hook-listener` 打进 macOS 正式包。**删掉这个脚本，打包会漏 helper，Hook 通道静默退化。**

发包检查清单须显式核对 macOS 正式构建产物是否随包分发 helper 并落盘至 `~/.tuvis/bin/tuvis-hook-listener`（含可执行权限）。不得仅靠开发者本机手工编译文件蒙混过关。

---

## 6. 发送确认与回执（普通消息）

### 6.1 发送前基线

旧缺陷：直发确认依赖易被挤出的「最近 20 条」无基线快照。高产工具调用回合后立即发送普通消息，会因最近 20 条被工具输出挤出而误判未确认。

**定案**：建立发送前基线（发送前已有用户消息计数／锚点时间戳／尾部游标），结合去签名尾戳（`stamp_of`）命中新出现的用户消息。

### 6.2 三态维持

| 状态 | 触发 |
| --- | --- |
| 已送达（Delivered） | 基线 + 尾戳命中新出现的用户消息 |
| 已注入未确认（Submitted） | 屏读无滞留草稿，或探针窗尽未证实失败 |
| 确定未发送（Failed） | 注入本身失败，或滞留补回车复查仍未中 |

### 6.3 与队列的接口

守卫失败 → `NotWritten` → 上层归为 `Held(stop_unverifiable)`。这是多个共享原因码之一，**`stop_unverifiable` 不等于「正在运行」**，不能从它反推单一原因。

---

## 7. 需求条目与当前状态

截至 `7591b025` 的实现状态。状态分三档：**已实现**（代码在册、有测试；合并后须重验）、**部分实现**（主体在册、有已知缺口）、**未实现**。

### 7.1 已实现

| 条目 | 需求 | 实现位置 |
| --- | --- | --- |
| 写前环境守卫 | 中文 8 列与英文 9 列都只输出 `bound`；错 TTY／启动时间不符／非前台组／无 `+`／`T` 或 `Z`／零或非法组／截断或空输出一律不输出 | `engine.rs` 的 `FOREGROUND_GUARD_AWK`，右锚定解析 + 单条可信记录契约 |
| 整卷草稿交互 | 编辑期间零发键；一次提交只发一笔 POST | `QuestionCard.tsx` + `questionDeliveryHold.ts` |
| 批量提交端点 | 锚点不匹配直接 `rejected` 且零发键；成功与停住都返回结构与屏读快照 | `/session-question/submit-batch`（含 `/resolve`） |
| 串行状态机 | 发键前核验、发键后核验、终页提交核验、异常即停 | `question.rs` + `macos_console.rs` |
| 三态分类与门禁 | 最终确认只认当前终端目标的可靠证据；错目标 + 旧成功文案不再误报 | `question.rs` 的 `pre_confirm` 基线 + `claude_scan_gate` |
| 前端草稿令牌 | StrictMode 下恰好 1 POST；等锁期间卸载/切 B/变 stale/宿主阻断时零 POST | `QuestionCard.tsx` 的 `activeTokenRef` / `revokedTokensRef` |
| 晚到对账 | submitted 后匹配消息到达时清本次草稿；用户已输入新内容时不清 | `MessageComposer.tsx` 的 `pendingSend` |
| macOS 屏读底座 | 三宿主（Terminal.app / iTerm2 / tmux）真实文本行；失败在超时内返回 `None` | `macos_console.rs`（2714 行） |
| 三种模式回读 | OpenCode / Kimi / Claude 的模式档位可回显与写后核验；正文出现 `plan mode` / `auto` 不误判 | `mode.rs`（2121 行） |
| Kimi 滞留补回车 | 仅 `kimi` / `codex`；确认滞留才补一次 Enter；对 `claude` / `opencode` 绝不补 | `confirm.rs`（1548 行） |
| macOS Hook 直启 helper | helper 在册即直启；缺席回退 bash | `monitor/hooks.rs` |
| helper 随包分发 | 打包链路存在且被 `beforeBuildCommand` 调用 | `scripts/prepare-hook-helper.mjs` + `tauri.conf.json` |
| 发送前基线 | 不再依赖易被挤出的最近 20 条 | `confirm.rs` 的 `ConfirmBaseline` |

### 7.2 部分实现（已知边界）

| 边界 | 说明 | 处理原则 |
| --- | --- | --- |
| 守卫只覆盖 Claude | Codex CLI / Kimi / OpenCode 的终端写路径不走这道守卫 | 它们各有自己的屏读判据。扩面是独立改动，须各自补红测 + 真机，不在本轮做 |
| 普通 Hook 原生回执 | Claude 的普通（非整卷）Hook 通道原生回执仍未覆盖 | 如实申报；不影响普通消息主路径（走写前守卫 + 屏读） |
| mark 未绑定时的保守取舍 | 绑定要求「唯一未闭合调用 + 题面逐题全等」；不满足时不武装探针 | 未绑定成功的 mark 会话可能报 `verify_timeout`，是保守取舍 |
| 单选高亮 | 终端屏读对单选题选中项无字符级标记（属性层） | 该面仍为本地记忆，已知边界 |
| `ps` 退出码 | 守卫核对的是管道里的单行输出，不校验 `/bin/ps` 自身退出码 | 正常单 PID 的 `ps` 不会产出异常形态；收紧需在管道里显式取退出状态 |

### 7.3 未实现

| 条目 | 为什么未做 |
| --- | --- |
| Codex CLI 整卷答题 | 明确后置（设计已定，实现未做） |
| 守卫扩到 Codex CLI / Kimi | 独立改动，需各自补红测与真机证据 |
| `ps` 退出码纳入守卫 | 需 `set -o pipefail` 或临时文件两段式，属另一次改动 |

---

## 8. 与总纲的关系

| 原则 | 在本设计中的落点 |
| --- | --- |
| 原目标和逐动作能力决定读写资格 | §2 写前守卫；§3.4 无屏读降级；§4.2 降级红线 |
| 意图、写出、受理、原会话效果、回合终态各有依据 | §3.8 三态；§6.2 发送三态；§6.3 `stop_unverifiable` 不等于运行 |
| 结论限定到实际工具、平台、启动形态、读写通道和确认来源 | §7.2 全部边界；§2.5 守卫只覆盖 Claude |
| 终端交互的动态轮询 | §3.2 四步闭环；§4.3 补回车的双禁令 |
