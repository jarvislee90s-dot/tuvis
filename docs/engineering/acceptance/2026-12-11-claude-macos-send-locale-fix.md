# Claude/macOS 普通消息零写 · 中文本地化 `lstart` 守卫修复交接（2026-12-11）

执行计划：`docs/engineering/plans/2026-12-11-claude-macos-send-locale-fix.md`

分支 `test/claude-question-1b`，HEAD `37c10814`。**未提交、未推送、未 reset/stash。**
只改普通消息发送前检查；未回退答题卡，未改普通 Hook / Type something / 选项编号 / 队列策略，
未改 `docs/MASTER-PLAN.md` 或错误码扫描器。

## 零、起点与指纹

起点基线 `/tmp/1b-locale-baseline/`：`head.txt`、`status.txt`、`files/`（6 个目标文件副本）、
`targets.sha256`、`incremental.diff`（本轮唯一增量）。

| 文件 | 起点 SHA-256 | 结束 SHA-256 | 增量 |
| --- | --- | --- | --- |
| `src-tauri/src/inject/engine.rs` | `d9442335…` | `cd15c0f4d720f2b9e307797df1cb7f379c9d0c77928d9a983bcae419cc6bc771` | +201 / −2 行 |
| `src-tauri/src/inject/macos_console.rs` | `5bbdadfe…` | 未改 | 0 |
| `src-tauri/src/remote/api.rs` | `c99109f8…` | 未改 | 0 |
| `src-tauri/src/remote/server.rs` | `0a3c05ca…` | 未改 | 0 |
| `src-tauri/src/inject/queue.rs` | `3578714f…` | 未改 | 0 |
| `src/mobile/QuestionCard.tsx` | `4ef71330…` | 未改 | 0 |

> `git diff --stat HEAD` 显示 `engine.rs` 896/237 是**候选树既有的未提交内容**，不是本轮增量。
> 本轮增量 = `/tmp/1b-locale-baseline/incremental.diff`（227 行 diff，新增 201 行、删除 2 行）。

## 一、根因（本机实测复现）

`/bin/ps -p <pid> -o tty= -o lstart= -o pgid= -o tpgid= -o stat=` 的 `lstart` 是**本地化**字段：

| 环境 | 输出形态 | 列数 |
| --- | --- | --- |
| `LC_ALL=C` | `ttys003 Fri Dec 11 16:38:30 2026 4608 4608 S+` | 9 |
| `LANG=zh_CN.UTF-8` | `ttys003 五 12月/11 16:38:30 2026 4608 4608 S+` | 8 |

旧守卫写死 `($2 " " … " " $6) == started`、`$7 == $8`、`$9 ~ /[+]/`：中文下把 `pgid` 拼进启动
时间、`tpgid` 当成 `stat`，永不输出 `bound` → 脚本在 `do script` 前返回 `focus mismatch`
→ 上层 `NotWritten` → `Held(stop_unverifiable)`，消息滞留队列。这正是计划第 1 节 15:22 现场。

`macos_console.rs::target_identity_collect` 早已从**右侧**解析（`tokens[1..len-3].join(" ")`），
所以外层绑定拿到的 `start` 是中文串，问题只在这一份终端写入脚本里的二次校验。

## 二、修法（`src-tauri/src/inject/engine.rs`）

1. 抽出常量 `FOREGROUND_GUARD_AWK`（`#[cfg(target_os = "macos")]`，与唯一调用者共用门控），
   由 `terminal_do_script_if_idle()` 内嵌进 `do shell script`。
2. 字段形态改**右侧固定后缀**：首列 TTY、`$(NF-2)`/`$(NF-1)`/`$NF` 为 `pgid`/`tpgid`/`stat`，
   `$2..$(NF-3)` 用单空格拼出本地化启动时间，与已绑定 `start` **逐字比较**。
3. 保留全部原有拒绝条件并显式化：
   - `NF < 8` → 拒绝（字段不足/截断）；
   - 启动时间须含 `:`（时刻）→ 拒绝「只有日期」的残缺字段；
   - `pgid`/`tpgid` 须匹配 `^[0-9]+$`（拒绝 `abc`）、相等、且 `> 0`；
   - `stat` 须以 `[A-Z]` 起头（拒绝 `++`）、含 `+`、不含 `T`/`Z`。
4. 契约收严为「**恰好一条可信记录**」：`BEGIN{count=0}` 计行、任一行不合形置 `bad`、
   只有 `ok && !bad && count == 1` 才在 `END` 打印 `bound`。空输入、多行污染
   （合法+非法、两条合法）均不输出。
5. **不动**：PID 查询、唯一标签/TTY、空输入区复读顺序、GUI 锁、`do script` 紧邻位置。
   守卫仍在 `do script` 上一行执行（`engine.rs` 中 `if (my verifyForeground()) is not "bound"
   then return "focus mismatch"` 与唯一正文 `do script` 相邻）；失败仍是零写 + 队列保留 + 不自动重试。

未采用「只在一侧强制 `LC_ALL=C`」：绑定串来自 `ps`（本地化），写前校验也走同一 `ps`，
两侧同源可比；强制单侧会让中文绑定串与英文输出恒不等。

## 三、红 → 绿（测试执行的是**生产生成的守卫**）

测试辅助 `run_production_foreground_guard[_raw]`：调用生产构造器 → 从生成脚本里抽出
`do shell script` 实参 → 还原 AppleScript 的 `\"`/`\\` → 只把管道左侧 `/bin/ps` 换成
`printf`/`false` → 经 `/bin/sh -c` 执行 `/usr/bin/awk` 及其程序（逐字节生产原样）。
**不在 Rust 里另写解析器，也不只断言字符串包含。**

| 用例 | 修复前 | 修复后 |
| --- | --- | --- |
| `terminal_foreground_guard_accepts_en_and_localized_start`（英文 9 列 + 中文 8 列 → 各输出且只输出 `bound`） | **FAILED**（中文行输出空） | ok |
| `terminal_foreground_guard_rejects_unbound_identities`（13 条：错 TTY / 启动时间不符 / 跨语言 / 非前台组 / 零组 / pgid 非数字 / tpgid 非数字 / 无 `+` / `T` / `Z` / `++` / 截断 / 缺时刻） | 部分空过（旧守卫本来就拒） | ok |
| `terminal_foreground_guard_requires_one_trusted_ps_row`（零字节 / 8 列但两侧缺时刻 / 合法+非法 / 两条合法 / 上游无输出） | 旧守卫对「两条合法」**会输出 bound** | ok |

修复前红证原文（`cargo test --lib terminal_foreground_guard`）：

```
running 2 tests
test ..._accepts_en_and_localized_start ... FAILED
  left: ""   right: "bound"        ← 中文 8 列行
test ..._rejects_unbound_identities ... ok
test result: FAILED. 1 passed; 1 failed
```

修复后：

```
running 3 tests
test ..._accepts_en_and_localized_start ... ok
test ..._rejects_unbound_identities ... ok
test ..._requires_one_trusted_ps_row ... ok
test result: ok. 3 passed; 0 failed
```

## 四、跨平台编译阻断（复审提出，已修并复验）

首版常量漏了 `#[cfg(target_os = "macos")]`，唯一引用者在 macOS 门控内 → Windows 目标
`-D warnings` 报 `constant FOREGROUND_GUARD_AWK is never used`（`ci.yml` 的 Windows/Linux
Clippy 均开 `-D warnings`）。修复后复验：

```
# 无门控（对照组）
rustc --target x86_64-pc-windows-gnu -D warnings → exit 1
  error: constant `FOREGROUND_GUARD_AWK` is never used
# 加门控（当前实现）
rustc --target x86_64-pc-windows-gnu -D warnings → exit 0
```

## 五、独立复审

两轮 `code-reviewer` 只读复审（未改代码、未提交、未发真实按键、未访问真实 `~/.tuvis`）：

| 轮次 | 结论 | 内容 |
| --- | --- | --- |
| 第 1 轮 | **阻断** | Blocker：常量缺 macOS 门控（Windows `-D warnings` 失败）。Minor：守卫不是「任意异常都拒绝」；测试有两处覆盖空档（「空输入」实为空行、「日期无时刻」只有 7 列）。OK-verified：守卫仍在 GUI 锁内紧邻 `do script`、失败路径零写、中英字段判定与 locale 一致、测试确实执行生产守卫 |
| 第 2 轮 | **可合入** | 无 Blocker / 无 Important。Blocker 已独立复验解除（同形片段：有门控 exit 0，内存去掉门控 exit 1）。Minor 两条均属测试样本精度：①「8 列缺时刻」样本实际只有 7 列 → **已补** `Fri Dec 11 2026`（4 段、NF=8）与中文同形样本，真正走到冒号判据；②上游失败注释与形状不符 → **已改**为 `printf ''` + `false`（真实 `ps -p <不存在 pid>` 是 exit 1、两流皆空）。复核者另确认 `S+`/`Ss+`/`SN+`/`R+`/`D+` 等真实 stat 形态未被新增首字母检查误伤 |

复核发现的**残留契约边界（非本轮范围，如实申报）**：守卫核对的仍是「管道里来的单行输出」，
不校验 `/bin/ps` 自身的退出码；`stat=X+`、`S!+`、`S++` 这类**非真实 ps 形态**的合成串仍会
通过形态判据。正常单 PID 的 `/bin/ps` 不会产出这些形态，且此行为与修复前同源（旧守卫也只
做形态匹配），本轮未扩写能力。若要收紧到「上游失败一律零写」，需在管道里显式取 `ps` 退出
状态（如 `set -o pipefail` 或临时文件两段式），属于另一次改动。

## 六、门禁

| 命令 | 结果 |
| --- | --- |
| `cargo fmt --all --check` | exit 0 |
| `cargo clippy --lib`（`env -u TUVIS_HOME`） | **0 error** |
| `cargo test --lib terminal_foreground_guard` | **3 passed** |
| `cargo test --lib inject::engine` | **64 passed** / 0 failed |
| `cargo test --lib inject::macos_console` | **54 passed** / 0 failed |
| `cargo test --lib batch_scan`（整卷回执回归） | **6 passed** |
| `cargo test --lib native_probe` | **20 passed** |
| `cargo test --lib inject::queue` | **162 passed / 13 failed**——已证**与本轮无关**：把 `engine.rs` 换回基线副本（SHA 回到 `d9442335…`）复跑，**同样 13 条失败**，失败点均走 `FakeInjector` 不经过 Terminal 守卫，是候选树既有问题 |
| `pnpm exec vitest run tests/mobile/QuestionCardDraft.test.tsx` | **72 passed** |
| `pnpm build:mobile` | exit 0，产物 `dist-mobile/assets/mobile-BumwhZ7G.js` |

## 七、真机验收（全新隔离数据 + 专用会话）

环境（全部隔离，未触碰用户正常 dev / 真实 `~/.tuvis`）：

- 专用 Claude 会话 `b331858b-8be7-443a-ba41-9def54c57977`，Terminal.app `/dev/ttys003`，
  目录 `/tmp/tuvis-locale-claude`，`--settings` 指向隔离 hook helper（未改全局
  `~/.claude/settings.json`）。
- 隔离 Tuvis：`TUVIS_HOME=/tmp/tuvis-locale-data`（实际数据落 `/tmp/tuvis-locale-data/.tuvis/`）；
  临时配对 PIN 只写进该临时库；dev 实例用 `pnpm tauri:dev` 起在 9420，验收后已停。

### 正例（计划第 4 节第 3 行）

先在终端问 `hi`，Claude 回答完毕、屏幕回到空 `❯` 输入框（计划要求的起点）。随后**从网页端**
发送一条全新测试消息（`session-send`，非 queueOnly）：

| 证据 | 内容 |
| --- | --- |
| 网页回执 | `{"status":"delivered","pairingHint":false,"releaseWarning":null}` |
| 队列行 | `inject_queue` 第 1 行 `sent_at=1796978541957`，`held_reason`/`failed_reason` **皆空** |
| 终端屏面 | `❯ 请只回复：本机中文环境写前守卫验证成功` → `⏺ 本机中文环境写前守卫验证成功`，之后空 `❯` |
| Claude 原生转写 | `~/.claude/projects/-private-tmp-tuvis-locale-claude/b331858b-….jsonl`：38 条记录，**user 文本记录恰好 2 条** = `hi` + 本次测试消息（**新消息出现 1 次**） |
| 答题 attempts | `question_submit_attempts` 计数 **0**（本轮只发普通消息，未触发整卷提交） |

- **仅一笔普通发送请求**；全程**无 Esc**（`send_plain_claude_to_bound_host` 的 Terminal.app 分支
  不经过 Esc 白名单）；**没有误报「等待回合停止」**（回执是 `delivered`，不是 `stop_unverifiable`）。
- 实测绑定进程 `ps`：`ttys003 Fri Dec 11 16:38:30 2026 4608 4608 S+` —— **英文 9 列**形态。
  中文 8 列形态由第三节的守卫测试与第二节的本机 `ps` 实测共同覆盖（`zh_CN` 下 8 列）。
- 网页回执语义按现状展示「已提交/已送达」，未抬高状态。

### 负例（计划第 4 节第 4 行）

用**本轮专用**的 Claude 进程做真实写前拒绝（不做夹具）：`kill -STOP` 使其 `stat=T`、
`tpgid` 变为 4247（不再等于 `pgid`），然后从网页发送**另一条全新**消息（未复用 `pong` 那条）：

| 证据 | 内容 |
| --- | --- |
| 网页回执 | `{"status":"unavailable","itemId":2,"position":1,"reason":"stop_unverifiable"}` |
| 队列行 2 | `held_reason=stop_unverifiable`，`sent_at` **为空**（确证未写） |
| 自动重试 | `kill -CONT` 恢复后等待，第 2 行仍 `held`、`sent_at` 仍为空 → **无自动重试** |

### 回归（计划第 4 节第 5 行）

- 问答卡：`QuestionCardDraft.test.tsx` 72 条全绿（网页草稿、单次整卷提交路径未变）。
- 整卷回执：`batch_scan` 6 条端点、`native_probe` 20 条全绿。
- **原始 13:40 旧插队未复现，明确留未验证**；未引入任何 Esc 扩权。

### 清理

- 专用 Claude 进程（4608）已终止；隔离 dev 实例已停；`9420`/`1420` 均无监听；未动用户正常 dev。
- 未对真实 `~/.tuvis` 做任何 ls/stat/find/读取；未重发原先那条 `请只回复 pong`。
- 未贴原始终端屏全文、配对密码、Cookie、API key 或用户正文（本文只引用合成测试消息文本）。

## 八、实际计数

| 场景 | 普通发送请求 | 最终确认键 | Esc | 队列结果 |
| --- | --- | --- | --- | --- |
| 真机正例（空 `❯` 后网页发送） | **1** | 不适用（普通正文用 `do script` 一次写入） | **0** | `sent_at` 已落 |
| 真机负例（进程 `T`/非前台组） | 1 | 0（守卫拒绝） | 0 | `held_reason=stop_unverifiable`，未写，无自动重试 |
| 守卫单测（中英正例） | — | — | — | 中/英各输出且只输出 `bound` |
| 守卫单测（拒绝面） | — | — | — | 13 + 5 条全部无输出 |

## 九、未交付 / 未跑（如实申报）

- **`/bin/ps` 退出码未纳入守卫**（见第五节残留边界）；正常 `ps` 路径不受影响。
- **Rust 全量未跑**：只跑上表定向套件。**不声称任何既有失败清单**；`inject::queue` 的 13 条
  已用基线副本对照证明与本次改动无关，但未逐条追根因。
- **原始 13:40 旧插队未复现**，不给该次定因（计划第 1 节已声明）。
- 普通 Hook / Type something / 选项编号 / 队列策略 / `docs/MASTER-PLAN.md` / 错误码扫描器均未动。
- 未提交、未推送、未合并、未发布。

**交回后等待独立复审；不自行算作已验收。**
