# Claude/macOS 整卷答题回执 · 1B fix2 交接（2026-12-10）

分支 `test/claude-question-1b`，HEAD `37c10814`。**未提交、未推送**。

## 一、这次修了什么（三句话）

1. **原来在哪个判断前错过了回执**：1B 候选的原生回执出口把「严格原生成功回执」
   与「Claude 已空闲（屏上有空 `❯` composer）」用 `&&` 串在同一个条件里
   （`claude_idle_composer_index(&screen).is_some()`）。
   **已证实**：同一原生调用成功写入 `tool_result` 后，网页 2/2 仍判 `verify_timeout`。
   **假设（未被证据确认）**：17:51 那次卡住的原因是「空 ❯ 前置不成立」——当时
   没有采到问卷来源与最终屏面，不能断言命中该分支；额度错误也不一定是唯一触发。
2. **新逻辑凭什么确认是「本次提交」**：四条件同时成立才采信（写在
   `src-tauri/src/inject/question.rs` 的 `execute_batch_submit_inner`）：
   - 写前已绑定同一 SID 的准确原生调用 ID 且当时待答（1B 原有
     `claude_recovered_instance_matches`，未改）；
   - 本次**最终确认键**经 per-action seam 明确 `Dispatched`（1B 原有，未改；
     不用累计账本/前几题完成数）；
   - 回读帧来自最终发键的同一终端目标（1B 原有 `native_final_target_ok`，未改），
     且**没有仍在本卷/Review 的明确证据**（本轮新增
     `claude_questionnaire_still_visible` 否决判据）；
   - 截止时间内该调用唯一、成功的新原生回执且答案逐题一致（1B 原有
     `claude_native_receipt_match`，未改）。
   四条件成立即 `submitted / verified`，**不再要求 Claude 后续回复成功或空 `❯`**。
3. **哪些条件仍会阻止成功或重试**：错 ID / 错会话 / 答案不符 / 旧或重复结果 /
   错终端目标 / 最终键投递未知 / 回执超时 → 不采信；屏上仍有题屏、Review 或题屏
   结构锚（页签+页脚）→ 否决；屏读丢失、解析失败、任意错误文本 → 不构成任何一面
   证据。前端：任何可能已写事实都禁用提交，只有「本次确证零写 + 身份未变 +
   无旧阻断」才允许显式重试。

## 二、本轮新增改动（与继承的 1B 候选分开）

继承的 1B 候选（会话开始前就在工作树里，~5.2k 行）**未被我改写**。本轮只在下列
位置新增/编辑：

| 文件 | 本轮改动 |
| --- | --- |
| `src-tauri/src/inject/question.rs` | ① 新增 `claude_questionnaire_still_visible`（否决判据）；② `execute_batch_submit_inner` 采信分支由「要求空 `❯`」改为「无仍在本卷证据」；③ 新增 7 条定向测试（含 17:51 反例） |
| `src-tauri/src/remote/server.rs` | 在既有 `session_question_batch_submits_real_claude_multiselect` 补 `deliveryStatus=verified` 与宿主 attempt 结算为 `verified` 断言 |
| `src-tauri/src/inject/question/tests/question_historical_scoring_tests.rs` | 新增 2 条 Hook 来源覆盖面锁定测试（**申报未验收**，见第五节） |
| `src/mobile/QuestionCard.tsx` | 分开「本次可能已写」与「上一笔待核对」；新增显式重试准入 `retryBlocked`；新增 `ownAttemptId` 归属 |
| `src/mobile/questionDeliveryHold.ts` | 新增 `isDeliveryHeldExcluding`（排除本次 attempt） |
| `src/mobile/api.ts` | `QuestionInfoView.submissionPending` 类型（后端已有该字段，前端此前未消费） |
| `src/i18n/locales/{zh,en}.json` | 新增 1 键 `batchLegacyHoldPending` |
| `tests/mobile/QuestionCardDraft.test.tsx` | 新增 6 条：旧 hold / 宿主 pending / 本次 possibly / 重试准入 / 零写+旧阻断 / 零 POST 与单次 POST |

## 三、测试命令、退出码、通过数

| 命令 | 结果 | 范围 |
| --- | --- | --- |
| `env -u TUVIS_HOME cargo test --lib native_probe` | **exit 0**，7 passed | 定向 |
| `env -u TUVIS_HOME cargo test --lib still_visible_veto_predicate_truth_table` | exit 0，1 passed | 定向 |
| `env -u TUVIS_HOME cargo test --lib native_receipt_without_scan_source_never_submits` | exit 0，1 passed | 定向 |
| `cargo test --lib hook_mark_instance_ids / hook_payload_carries_no_native_tool_use_id` | exit 0，各 1 passed | 定向 |
| `cargo test --lib claude_native_reply` / `claude_closed_calls` | exit 0，4 + 3 passed | 定向（继承的严格矩阵） |
| `cargo test --lib session_question_batch_submits_real_claude_multiselect` | exit 0，1 passed | 定向（含 attempt 结算断言） |
| `cargo fmt --all --check` | exit 0 | 全量格式 |
| `cargo clippy --lib` | exit 0（无 error / 无 unused / 无 never-used） | 全量 |
| `pnpm vitest run`（全量，第一次） | exit 0，**5117 passed / 5 skipped** | 全量前端 |
| `pnpm vitest run`（3 个改动测试文件） | exit 0，205 passed | 定向前端 |
| `pnpm vitest run`（全量，改后复跑） | 5114 passed / 3 failed / 5 skipped；3 条均属 `SessionDetail.test.tsx`，单独跑 **133/133 全过** → 并发偶发，与本题无关 | 全量前端 |
| `pnpm exec tsc --noEmit` | exit 0 | 全量类型 |
| `pnpm lint` | 0 errors（35 个既有 warning） | 全量 |
| `pnpm check:i18n` | exit 0（3723 键对齐） | 全量 |

### 红→绿验证（逐条）

- **后端 17:51 形态反例**：临时把采信条件还原成旧的「必须空 `❯`」，用例
  `native_probe_accepts_quota_error_frame_without_idle_composer`
  **失败**（`reason=Some("verify_timeout")`——与 17:51 网页回执同形）；恢复后通过。
  夹具前置断言锁定了「无空 composer、无旧屏成功回执锚」。**这只证明该分支会给
  出同样的失败回执，不证明 17:51 确实走的是这一支。**
- **前端**：临时把 `legacyHold` 还原成合并语义（`persistedHold`），
  2 条新用例失败（「宿主 pending 提示」与「本次 possibly 时不显示旧 hold」）；
  恢复后 49/49 通过。

## 四、Rust 全量的既有失败（不是本轮引入）

| 环境 | 结果 |
| --- | --- |
| 干净 HEAD `37c10814`（`git stash` 全部改动后） | **4 failed** / 6234 passed |
| 候选工作树（继承 1B + 本轮） | **32 failed** / 6271 passed |

额外 28 条失败的共同根因：**继承的 1B 候选**在 `src-tauri/src/inject/queue.rs`
把 macOS 普通 Claude 正文发送改为强制绑定 TerminalApp 宿主
（`bound_claude_send` → 无宿主即 `Held(stop_unverifiable)`）；测试夹具
`FakeInjector` 的 `requires_bound_target()` 为 false 且 `screen_probe` 返回空，
于是 `session-send` / `inject::queue` 相关用例全部落入该分支。

**已确证非本轮引入**：只还原我那一处生产改动（`question.rs` 采信分支）后重跑
`remote::server::tests::send_delivers_when_input_ready`，仍然失败，回执同为
`{"status":"unavailable","reason":"stop_unverifiable"}`。

基线 4 条失败：`approval_final_locked_screen_drift_sends_no_keys`、
`task10_approval_changed_dialog_under_lock_sends_no_keys`、
`session_question_batch_kimi_multiselect_converges_and_submits`、
`session_question_batch_kimi_toggle_failure_never_replays`。

## 五、三面状态（分别申报）

| 面 | 状态 |
| --- | --- |
| **最终回执修复**（scan 原生来源） | **仅自动化验证**。定向 7 条 + attempt 结算断言全绿；真实网页未跑（见第六节）。 |
| **投递提示和重试** | **仅自动化验证**。前端 6 条新用例 + 全量 5117 全绿；真实网页未跑。 |
| **普通 Hook 来源** | **未交付 / 未验收**。Hook(mark) 实例 id 是 DAO 随机 UUID，载荷不带 `tool_use_id`（两条测试锁定该代码事实）；本轮**没有**按题干/时间猜配。Hook 来源仍只在旧屏成功回执成立时 verified，否则 `verify_timeout`。 |

`Type something` 未实现；macOS 整卷自由文字能力继续关闭（未改动
`macos_claude_batch_draft_supported` 的关闭面）。

## 六、真实网页验收：未跑（阻塞）

未跑，具体阻塞：

1. 9420 端口被用户正常 dev 实例占用（`caffeinate -ims` 包装的进程），按指令
   **不得擅自重启**；需要另建隔离 `HOME`/`TUVIS_HOME` + 独立端口的实例。
2. 真实网页验收要求一份**全新的专用 Claude/macOS Terminal.app 两题问卷**
   （一单选一多选）。当前唯一在跑的 Claude 是 `ttys002` 上的 PID 72104，属于
   用户正在使用的会话，**不使用用户正常会话**。
3. 开启新 Terminal.app 标签 + 在 Claude 里触发 `AskUserQuestion` 需要用户物理
   操作或在用户明确授权下新建专用会话。

因此 17:51 反例用**自动化夹具**锁定（同形帧：无空 composer、无旧回执锚、
严格原生探针为真 → 必须 `submitted/verified`），真实送达闭环**未验证**，
两者不互相替代。

## 七、给 reviewer 的材料清单

- `git status --short` / `git diff --stat`：见第二节表格与仓库现状（30 个文件、
  +6078/−700，其中绝大多数是继承的 1B 候选）。
- 本轮新增 diff：按第二节文件清单逐项定位；`question.rs` 的本轮 hunk 均带
  `【1B fix2】` 注释前缀（`grep -n "1B fix2"` 可全量列出）。
- 未贴任何密码、Cookie、API key、原始请求头或用户答案正文；所有夹具题面均为
  合成文本。
