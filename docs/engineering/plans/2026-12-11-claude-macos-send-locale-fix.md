# Claude/macOS 普通消息零写 · 根因与实施交接

状态：已定位，可派实施。代码尚未修改，修后真机尚未验证。

## 1. 现状与实机证据

- 工作树 `/Users/jarvis/Documents/tuvis-worktree`，分支 `test/claude-question-1b`，HEAD `37c10814`。实际候选包含已有未提交、未跟踪内容，不是干净 HEAD。用户已确认纯选项答题卡可用，本任务只修普通消息的发送前检查，不回退答题卡。
- 最初现场（2026-12-11 13:40–13:50）中，截图对应的 Claude 会话已在 13:41:49 记下 `end_turn`，显示空输入框，但待发消息没出现在该会话的原生转写。该次旧插队无分支级日志，不能断言它命中了和本次普通发送相同的分支。`stop_unverifiable` 在多条路径共用，不等于「正在运行」。
- 15:22:46–47 CST，独立回环 `19476` 的诊断实例中，专用 Claude 会话 `c92f8d48` 的一条普通网页发送（`item_id=1`）实机复现：`send_decision status=Idle termination=Completed queue_only=false input_ready_file=true` → `flush_entry jump=false` → `bound_target_pass ready=true screen_some=true target_some=true host_terminal_app=true` → `text_write_failed fact=NotWritten` → `held:stop_unverifiable`。它走了直发路径，消息在写前拒绝后才留在队列。没有把本次归咎于回合误识别、Esc 或问答卡。
- 用同一专用 Claude 进程，按实际 AppleScript `do shell script` 环境做了无键对照。中文 `ps` 的启动时间是 `五 12月/11 15:21:17 2026`，整行 8 列；`C` 环境是 `Fri Dec 11 15:21:17 2026`，整行 9 列，两者都是有效前台进程组。现有守卫在中文环境退出码 0 但没有输出 `bound`；只改列提取规则、保留同一 PID/TTY/启动时间/前台校验后返回 `bound`。两次对照均未发键。

上述是普通发送问题的已证实机制，不用它解释所有 `stop_unverifiable`，也不替 13:40 的旧插队定因。专用测试消息已留在队列，不重发。

## 2. 根因与要改的位置

调用关系：`remote/api.rs::session_send` → `inject/queue.rs::try_flush_with_warning` → `inject/engine.rs::send_plain_claude_to_bound_host` → Terminal.app 使用 `send_after_claude_approval` → `terminal_do_script_if_idle` 的同脚本写前守卫。

`src-tauri/src/inject/engine.rs:540` 的 `terminal_do_script_if_idle()` 构造 `/bin/ps -p … -o tty= -o lstart= -o pgid= -o tpgid= -o stat=` 并用 awk 核对。当前写死 `$2 … $6` 是启动时间、`$7/$8` 是两个进程组、`$9` 是状态。中文 `lstart` 少一个字段，进程组被拼进启动时间，状态列也错位。守卫不输出 `bound`，脚本在 `do script` 之前返回 `focus mismatch`，上层依法归为 `NotWritten`，队列保留该消息。

对照 `src-tauri/src/inject/macos_console.rs:1064` 的 `target_identity_collect()`。外层 Rust 绑定已经兼容本地化 `lstart`，问题在终端写入脚本的第二次校验。**主修复在 `engine.rs`，不改正常回合判断、队列认领、Held 语义或 macOS Esc 白名单。**

## 3. 实施步骤

1. 确认当前分支和未提交改动，保存相关文件的实施前指纹或增量快照。只改正常工作树里的实现与对应测试。临时诊断实例的 `[DIAG]` 改动留在独立副本，不并入产品。
2. 先补红测。用**生产实际生成并执行的 awk 守卫**配合合成 `ps` 行，或无发键的同等测试入口，复现中文当前守卫失败。不要只在 Rust 测试中重新发明一份解析器、也不要只断言字符串包含 `NF`。英文原形应继续通过。
3. 把脚本改成从右侧取固定后缀。首列是 TTY，`$(NF-2)`、`$(NF-1)`、`$NF` 分别为 `pgid`、`tpgid`、`stat`；第 2 列到 `NF-3` 用单空格拼出本地化启动时间，与已绑定的启动时间逐字比较。字段数不足、空结果或异常结果一律不输出 `bound`。复用 `target_identity_collect()` 的基本字段形态、时间证据和正进程组约束。不要只在一侧强制 `LC_ALL=C`，否则会拿英文时间去比较已绑定的中文时间。
4. 保留原有 PID 查询、唯一标签/TTY、空输入区复读、启动时间、正且相等的前台进程组、`+` 以及异常状态拒绝。保留检查在 `do script` 紧邻之前，不能移到可能漂移的锁外预检，也不能跳过最终检查。失败仍确认为零写、保留队列且不自动重发。
5. 运行定向回归后，交独立 reviewer 核对生产脚本、拒绝条件和没有扩写入能力。修复前后的测试必须使用同一基线口径，报告命令、退出码和计数，不以 grep 或只读探针冒充实际送达。

## 4. 验收

| 场景 | 必须观察到 |
| --- | --- |
| 中文 8 列、英文 9 列，实际输出拼出的 start 与绑定相同 | 两条都输出且只输出 `bound` |
| 错 TTY、启动时间不符、非前台进程组、无 `+`、`T`/`Z`、零或非法进程组、截断或空输出 | 停在写前，没有 `bound`，不发送正文 |
| 修后专用新 Claude 会话，答完 `hi` 后有空输入框，从网页明确发送一条全新测试消息 | 仅一笔普通发送请求，没有 Esc，普通发送不误报「等待回合停止」。Claude 同一会话原生记录出现这条用户输入一次。若网页只能确认已提交而不是送达，按现有回执语义如实展示，不抬高状态 |
| 写前拒绝的负例 | 新测试消息明确未写，队列仍保留，无自动重试。不要拿原来那条 `请只回复 pong` 反复测 |
| 回归 | 普通消息修复不改变纯选项问答的网页草稿、单次整卷提交及 Claude 原生回执。原始插队未复现就明确留未验证，不引入 Esc 扩权 |

真机只用全新的隔离数据和专用会话。若仍失败，直接沿本次发送的阶段检查：初次快照、绑定读屏、锁内复读、脚本身份、写入事实。不要从 `stop_unverifiable` 反推某一个原因，也不要重复原提交。

## 5. 执行约束与交回

- 严禁访问真实 `~/.tuvis`，包括目录项、存在性和文件元数据，也不得以副作用核验为由检查。Rust 用 `env -u TUVIS_HOME` 加隔离 `HOME`，前端/实机用独立临时数据；构建、测试期间不并发改同一候选。不要擅自重启正在使用的 dev。
- 不改 `docs/MASTER-PLAN.md` 或错误码扫描器。不提交、不推送、不合并、不发布。不改普通 Hook、Type something、问卷选项或队列策略来绕过本问题。
- 交回相对本轮起点的增量 diff、两语言正例及拒绝反例的红绿输出、独立复审状态和修后真机证据。若真机未跑，说明阻塞。不要贴原始终端屏、凭据、Cookie 或用户正文。
