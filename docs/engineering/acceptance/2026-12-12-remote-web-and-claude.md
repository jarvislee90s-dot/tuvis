# 远程 Web 与 Claude/macOS 验收记录

本文合并 12 份验收记录的重点与差异，按两条工作线组织：

- **A 段**（远程 Web UI）：对应 [UI 设计](../specs/2026-12-12-remote-web-ui-design.md)。
- **B 段**（Claude/macOS）：对应 [Claude 远程交互设计](../specs/2026-12-12-claude-macos-remote-interaction.md)。

**口径。** 记录的是「验了什么、结果如何、证据在哪」。逐轮返工过程、测试流水、agent 提示词不入本文。所有验证均在隔离环境（独立 `TUVIS_HOME` / `HOME`）完成，未访问真实 `~/.tuvis`。

## 状态图例

| 标记 | 含义 |
| --- | --- |
| ✅ | 已验通过，证据在册 |
| ⚠️ | 已验但有已知边界（边界写在备注） |
| ❌ | 验过未通过，问题已在设计里修正，但**未复验** |
| — | 本轮未验 |

> **重要前提**：以下全部结果是在 `7591b025` 之前的候选树上取得的。**合并到 main 后必须重新验证**——本轮只做文档整理与状态归档，不重新执行门禁。

---

# A 段 · 远程 Web UI

## A.1 覆盖矩阵

| 设计条目 | 状态 | 证据 | 备注 |
| --- | --- | --- | --- |
| §1.1 六组合布局 | ✅ | T00–T17 整机验收；`Ui2ScaleAndBoardSplit.test.tsx` 54 条 | 320/360/390 三档实测 |
| §1.2 自动档位与手选有效期 | ✅ | `workspace-layout.test.tsx` 40 条；跨档往返用例 | 880 / 1200 原型阈值 |
| §1.3 会话与阅读状态恢复 | ✅ | `workspace-state.test.ts` 44 条 | 滚动位置、草稿、阅读锚点 |
| §1.4 顶栏与输入区（A2 七按钮） | ⚠️ | 计算高度在 90/100/110/125% 下已测 | 语言按钮宽度自适应；触屏命中区未在真机复测 |
| §2.1 排列与密度 | ✅ | `board-view.ts` + `board-preferences.test.ts` 68 条 | 六种组合 |
| §2.2 置顶与项目组序 | ✅ | 同上 + `board-preferences-t08.test.ts` 25 条 | 迟到操作水位 |
| §2.3 显示字段与密度 | ✅ | `Ui2ScaleAndBoardSplit.test.tsx` | 完整卡片 86 px 起测 |
| §3.1 表面与色彩 | ✅ | C10/C11 视觉稿对照（人工验收已完成） | 六皮肤 × 昼夜 |
| §3.2 折叠行与字号（A4） | ⚠️ | `remoteThemeRoles.test.ts` 22 条；源码 `11px` 已清零 | 减少透明度组合未全测 |
| §3.3 设置与预览（A5/A6） | ✅ | `RemoteSettings.test.tsx` 31 条；`RemoteAppearanceS5.test.tsx` 17 条 | `--pg` 底色已修 |
| §4 两级折叠 | ⚠️ | `TurnActivityGroup.test.tsx` 33 条；`message-fold.test.ts` 30 条 | **按来源启用**：Codex Desktop / ZCode 有余量，其余六工具无稳定回合身份 |
| §5.1 前后端行为契约 | ✅ | `C04TargetIsolation` / `C04FirstSyncRace` / `C08*` / `C13*` 各套 | 主机身份门 |
| §5.2 状态表 | ✅ | `SessionOptions.test.tsx` 86 条（含 C08 写前重读、failed 投递确定度） | 7 类前置状态全覆盖 |
| §7 操控组件 | ✅ | `ComposerPrimaryAction.test.tsx` 32 条；`QuestionCardDraft.test.tsx` 52 条 | 主位真值表 |
| §8 会话选项 | ✅ | `SessionOptions.test.tsx`（R10 / C08 / terminal_input_required） | 320 px 输入区已测 |
| §9 新建与历史 | ✅ | `CreateSessionSheet.test.tsx`；`ArchiveDetail.test.tsx` | 精确上板身份才跳转 |
| §9.4 附件与文件边界 | ✅ | `attachments` 专项；20 MiB 上限对齐 | TIFF 与 MIME 空 |
| §10.1 远程皮肤归属 | ✅ | `RemoteAppearanceS5.test.tsx` 17 条 | 网页唯一编辑入口 |
| §10.2 字号/界面/浏览器缩放 | ⚠️ | 两轴不叠乘已验 | 浏览器 200% 与系统大字未真机复测 |
| R01 消息防重发 | ✅ | `inject_queue` 6 个专项测试 | 占位 CAS |
| R02 接力屏障 | ✅ | `inject_relay_barrier` 12 个测试 | 三 turn_id 字段 |
| R03 自然终态 | ✅ | `natural_terminal_evidence` 测试族 | 严格 `Completed` 判据 |
| R04 ZCode 未知队列 | ✅ | `zcode_control/local_queue` 测试 | 认领前拒绝 |
| R05 换主机 | ✅ | `pairHostSwitch.test.tsx` 16 条 | 配对代际 |
| R06 ZCode 草稿版本门 | ✅ | `ZcodeLocalQueueFlow`；`request_input_hash` 比对 | 过期清 draft |
| R07 附件与 Codex 核对 | ✅ | `C07PendingSend.test.tsx` 37 条 | `pendingSend` 精确匹配 |
| R08 新建任务身份 | ✅ | `CreateSessionSheet.test.tsx` | requestId 跨重启锚 |
| R09 跨标签页偏好 | ✅ | `board-preferences.test.ts` R09 分组；`board-preferences-idb.test.ts` 18 条 | 双事务串行化 |
| R10 会话选项并发 | ✅ | `SessionOptions.test.tsx` R10 分组 3 条 | 迟到 GET 不覆盖 |
| A1–A6 精修 | ✅ | 逐项通过线见设计稿 §6 末行 | 视觉对照为人工验收 |

## A.2 一处诚实的说明：测试量与过度开发

分支新增 1155 个测试用例（main 现有 4044，合并后 4561，放大 28%）。

**绝大多数是合理的**：抽查 `SessionOptions.test.tsx` 的 14 个 describe 分组，测的是竞态、时序、不确定态、身份漂移——正是这个产品历史上出过事故的面（队列重复派发、整卷回执丢账、中文环境零写）。

**有一处偏了**：`board-preferences` 功能有**三个测试文件、111 条用例**（`board-preferences.test.ts` 68 + `-t08.test.ts` 25 + `-idb.test.ts` 18），其中包含 `C06 协议：冲突顺序与全序重放`、`C06 独立写者受控停点交错` 这类「在测自己发明的合并协议」的分组。一个「看板偏好存哪、怎么同步」的功能做成了分布式系统。

**处置：记为技术债，本轮不动。** 删测试的收益是代码库小一点，代价是重新暴露已修过的竞态。而 `board-preferences` 的跨页合并**是真的在用**（`Board.tsx` 依赖它），删掉会留下无人守护的复杂协议——比保留更危险。

## A.3 自动化测试清单（供合并后复跑）

| 套件 | 用例数 | 命令 |
| --- | --- | --- |
| `QuestionCardDraft.test.tsx` | 52 | `pnpm exec vitest run tests/mobile/QuestionCardDraft.test.tsx` |
| `SessionOptions.test.tsx` | 86 | 同上替换文件名 |
| `board-preferences.test.ts` | 68 | 同上 |
| `Ui2ScaleAndBoardSplit.test.tsx` | 54 | 同上 |
| `workspace-state.test.ts` | 44 | 同上 |
| `ComposerPrimaryAction.test.tsx` | 32 | 同上 |
| `TurnActivityGroup.test.tsx` | 33 | 同上 |
| `C08TerminalRecheckOwnership.test.tsx` | 50 | 同上 |
| `C07PendingSend.test.tsx` | 37 | 同上 |
| `RemoteSettings.test.tsx` | 31 | 同上 |
| `message-fold.test.ts` | 30 | 同上 |
| `board-preferences-t08.test.ts` | 25 | 同上 |
| `C08LateSendAck.test.tsx` | 23 | 同上 |
| `remoteThemeRoles.test.ts` | 22 | 同上 |
| `board-preferences-idb.test.ts` | 18 | 同上 |
| `CopyableTextBlock.test.tsx` | 18 | 同上 |
| `RemoteAppearanceS5.test.tsx` | 17 | 同上 |
| `QuestionDeliveryHold.test.ts` | 17 | 同上 |
| `pairHostSwitch.test.tsx` | 16 | 同上 |
| 其余 ~70 个文件 | 约 500 | `pnpm test` |

---

# B 段 · Claude / macOS

## B.1 覆盖矩阵

| 设计条目 | 状态 | 证据 | 备注 |
| --- | --- | --- | --- |
| §2 写前环境守卫（中英双形态） | ✅ | `terminal_foreground_guard` 3 个测试（中英正例各输出且只输出 `bound`；13 条拒绝；单条可信记录契约） | 修前红：中文 8 列输出空 |
| §2.3 拒绝条件全套 | ✅ | 同一测试族：错 TTY／启动时间不符／跨语言／非前台组／零组／pgid 非数字／tpgid 非数字／无 `+`／`T`／`Z`／`++`／截断／缺时刻 | 13 条全部无输出 |
| §2.5 守卫只覆盖 Claude | ⚠️ | 代码事实：`macos_ordinary_claude_needs_target` 判 `tool == "claude"` | 已知边界，扩面是独立改动 |
| §2.6 失败零写与不重试 | ✅ | 真机负例：`kill -STOP` → `stop_unverifiable`，`sent_at` 空，`kill -CONT` 后仍 held | 无自动重试 |
| §3.1 前端整卷草稿 | ✅ | `QuestionCardDraft.test.tsx` 52 条 | 编辑期间零 POST |
| §3.1 批量提交端点 | ✅ | `batch_scan` 6 条端点用例 | 锚点不匹配直接 rejected |
| §3.2 串行状态机 | ✅ | `inject::question` 331 passed / 7 ignored | 四步闭环 |
| §3.3 Claude 专属约束 | ⚠️ | 单选自动翻页 / 多选留页 / 自由文本三类分别验 | Kimi 与 OpenCode 的变体各自另验 |
| §3.4 无屏读降级 | ✅ | 端点用例覆盖 `unavailable` + 前端只读 | 零按键 |
| §3.5 最终确认只认可靠证据 | ✅ | `native_probe` 20 passed；6 条端点用例（含错目标 + 旧成功文案） | 修前误报 `submitted/verified` |
| §3.6 Hook 通道原生绑定 | ✅ | 真机复测：mark 实例 id 与原生 `tool_use_id` 形态不同仍绑定成功 | 唯一未闭合调用 + 题面全等 |
| §3.7 前端草稿令牌 | ✅ | StrictMode 恰好 1 POST；等锁期间卸载/切 B/变 stale/宿主阻断均零 POST | 6 条 load-bearing 用例 |
| §3.7 晚到对账 | ✅ | submitted 后匹配消息到达 → 清本次草稿；用户已输入 → 不清 | 核心不变式已验 |
| §4 macOS 屏读底座 | ✅ | `inject::macos_console` 54 passed | 三宿主分发 |
| §4.2 降级红线 | ✅ | 无权限/无效 tty 在有界超时内返回 `None` | 不谎报成功 |
| §4.3 模式回读 | ✅ | 三种工具：OpenCode / Kimi / Claude | Claude 限底栏匹配 |
| §4.3 Kimi 补回车 | ✅ | 仅 `kimi` / `codex`；对 `claude` / `opencode` 绝不补 | 双禁令 |
| §5.1 Hook 直启 helper | ✅ | helper 在册即直启；缺席回退 bash | 回归锁已改 |
| §5.2 helper 随包分发 | ✅ | `prepare-hook-helper.mjs` 在 `beforeBuildCommand` | 删脚本会漏 helper |
| §6 发送前基线与三态 | ✅ | `confirm.rs` 1548 行；三态分类 | 不依赖最近 20 条 |

## B.2 真机验收（隔离环境）

### 正例（整卷答题，Hook mark + 原生绑定）

| 证据 | 内容 |
| --- | --- |
| 网页回执（唯一一次 POST） | `status=submitted`、`deliveryStatus=verified`、`completedCount=2/2` |
| 宿主账本 | `fix7-1796965555 ┃ verified` |
| Claude 原生 | 同一调用 `chatcmpl-tool-…`、`is_error≠true`、`answers={color: Red, fruits: "Apple, Banana"}` |
| 终端屏面 | `⏺ Answered Claude's questions:` + 两题答案一致 + 空 `❯` |
| 草稿阶段 | 提交前 `question_submit_attempts` 为 0；GET 后仍为 0；最终表中恰好 1 行 |

绑定细节：mark 实例 id（随机 UUID）与原生 `tool_use_id`（`chatcmpl-tool-…`）形态不同，仍成功绑定——这证明绑定不依赖形态一致。

### 正例（普通消息 + 中文 locale 守卫）

| 证据 | 内容 |
| --- | --- |
| 网页回执 | `{"status":"delivered","pairingHint":false,"releaseWarning":null}` |
| 队列行 | `inject_queue` 第 1 行 `sent_at` 已写，`held_reason` / `failed_reason` 皆空 |
| 终端屏面 | `❯ 请只回复：本机中文环境写前守卫验证成功` → `⏺ …` → 空 `❯` |
| Claude 原生转写 | 38 条记录，user 文本记录恰好 2 条（`hi` + 测试消息），**新消息出现 1 次** |
| 答题 attempts | `question_submit_attempts` 计数 0 |
| Esc | 0（Terminal.app 分支不经过 Esc 白名单） |
| 实测绑定进程 | `ttys003 Fri Dec 11 16:38:30 2026 4608 4608 S+`（英文 9 列形态） |

### 负例（写前拒绝）

| 证据 | 内容 |
| --- | --- |
| 构造 | `kill -STOP` 使 `stat=T`、`tpgid` 变为 4247（≠ `pgid`） |
| 网页回执 | `{"status":"unavailable","itemId":2,"position":1,"reason":"stop_unverifiable"}` |
| 队列行 | `held_reason=stop_unverifiable`，`sent_at` **为空** |
| 自动重试 | `kill -CONT` 恢复后等待，仍 held、`sent_at` 仍空 → **无自动重试** |

## B.3 门禁（`7591b025` 候选树）

| 命令 | 结果 |
| --- | --- |
| `cargo fmt --all --check` | exit 0 |
| `cargo clippy --lib` | 0 errors |
| `cargo test --lib terminal_foreground_guard` | 3 passed |
| `cargo test --lib inject::engine` | 64 passed |
| `cargo test --lib inject::macos_console` | 54 passed |
| `cargo test --lib native_probe` | 20 passed |
| `cargo test --lib inject::question` | 331 passed / 7 ignored |
| `cargo test --lib batch_scan` | 6 passed |
| `pnpm exec vitest run`（隔离环境） | 5139 passed / 5 skipped / 0 failed |
| `pnpm exec tsc --noEmit` | exit 0 |
| `pnpm check:i18n` | 3725 键对齐 |
| `pnpm build:mobile` | exit 0 |

**`cargo test --lib inject::queue`：162 passed / 13 failed**——已用基线副本 A/B 证明与本次改动无关（把 `engine.rs` 换回基线 SHA 后同样 13 条失败，失败点均走 `FakeInjector`，不经过 Terminal 守卫）。这是候选树的既有问题，未逐条追根因。

## B.4 未验 / 已知边界（如实申报）

| 项 | 说明 |
| --- | --- |
| Rust 全量测试 | 只跑上表定向套件，**不声称任何既有失败清单** |
| 普通 Hook 原生回执 | Claude 的普通（非整卷）Hook 通道原生回执未覆盖 |
| mark 绑定失败时 | 不武装探针、不放宽条件；未绑定的 mark 会话可能报 `verify_timeout`，是保守取舍 |
| 单选高亮 | 属性层，字符屏读不可见，该面仍为本地记忆 |
| `ps` 退出码 | 守卫生成的安全检查项不检查它的退出码；正常单 PID 路径不受影响 |
| 守卫未覆盖的工具 | Codex CLI / Kimi / OpenCode 的终端写路径不走这道守卫 |
| 中文 8 列形态 | 由守卫单测 + 本机 `ps` 实测共同覆盖；真机验收那一条是英文 9 列形态 |
| Codex CLI 整卷答题 | 明确后置，未做 |
| 原始 13:40 旧插队 | 未复现，不给该次定因 |

## B.5 合并后必须重跑的最小集

| 套件 | 为什么必须重跑 |
| --- | --- |
| `terminal_foreground_guard` | 守卫和 main 的 `WriteEvidence` 要嫁接，容易在嫁接里丢判据 |
| `native_probe` + `batch_scan` | 最终确认门禁依赖共享的端点路径 |
| `inject::engine` / `inject::macos_console` | 两套 macOS 写路径要合并，冲突最集中 |
| `inject::question` | 331 条是整卷答题的主覆盖 |
| `QuestionCardDraft` + `SessionOptions`（前端） | 整卷提交与草稿令牌 |
| **全新库的 `migrate()`** | 白名单必须覆盖 `inject_queue` 全部列，否则启动 `exit(3)` |
