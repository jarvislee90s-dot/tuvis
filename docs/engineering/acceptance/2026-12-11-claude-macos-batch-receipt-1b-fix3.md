# Claude/macOS 整卷回执 · 1B fix3 三任务交接（2026-12-11）

分支 `test/claude-question-1b`，HEAD `37c10814`。**未提交、未推送、未 reset/stash**。
基线 = 本轮开始前的 1B fix2 未提交工作树；已把 HEAD、`git status` 与全部 36 个
修改/未跟踪文件内容存到 `/tmp/1b-fix3-baseline/`（含相关未跟踪测试文件）。

> 说明：`/tmp` 是会话内临时目录，不作为交付物；本轮改动可用
> `grep -n "1B fix3"` 与下方「本轮差异」逐项定位。

## 零、任务 1 的 17:51 措辞更正

- **已证实**：同一原生调用成功写入 `tool_result` 后，网页 2/2 仍返回
  `verify_timeout`。
- **更正为假设**：「当时确定卡在空 ❯ composer 前置」——当时**没有采到问卷来源与
  最终屏面**，额度错误也不一定是唯一触发条件。
- 因此本轮按「三态退出判据 + 有界只读核对」实现，而不是只把空 `❯` 从条件里删掉。

## 一、任务 1：半绘制问卷不得被判成已离开

### 本轮差异（`src-tauri/src/inject/question.rs`）

| 改动 | 说明 |
| --- | --- |
| 新增 `ClaudeQuestionScreenState` 三态 | `StillInQuestionnaire` / `Uncertain` / `Left` |
| 新增 `claude_question_screen_state` | 复用既有活动面板（`batch_question_snapshot`/`batch_review_present`）与输入区判据（`claude_idle_composer_index`）；半帧（只有页签、页脚未画）= `Uncertain` |
| 新增 `claude_conversation_turn_after_panel` | 面板边界之后出现已渲染回合（`●`/`✻`/`⏺`）才算 `Left`；单个 `> 文本` 不算 |
| 采信分支 | 由「`!still_visible`」改为「`state == Left`」 |
| 回执轮询 | `refresh!` 改为本段专用读法：掉帧保留上一帧、不判退出、不补发，继续拍到 8 拍上限 |
| 删除旧 `claude_questionnaire_still_visible` | 被三态替换（无残留调用） |

### 红 → 绿证据

先按 fix2 语义还原后运行，4 条新用例全部**红**：

| 用例 | fix2 下结果 |
| --- | --- |
| `native_probe_rejects_half_painted_frame` | FAILED（半帧被当作已离开） |
| `native_probe_rejects_fake_prompt_boundary` | FAILED（假 `>` 边界放行） |
| `native_probe_dropped_frames_never_report_success` | FAILED（`screen_unavailable`，非 `verify_timeout`） |
| `native_probe_recovers_from_half_frame_to_verified_exit` | FAILED（半帧那一拍直接放行，`tail_reads` 断言不成立） |

修复后：

```
cargo test --lib native_probe                → ok. 11 passed; 0 failed
cargo test --lib question_screen_state       → ok.  1 passed; 0 failed
cargo test --lib inject::question            → ok. 322 passed; 0 failed; 7 ignored
```

### 真实 scan 装配端点测试

`src-tauri/src/remote/server.rs`：
`batch_scan_native_receipt_verifies_attempt_without_screen_receipt`（macOS）

装配链全部走生产函数：隔离 HOME 写 `.claude/sessions/<pid>.json`（`waiting`，时间戳
与**真实进程启动时间**对位）+ 项目转写（只有 `AskUserQuestion` 调用、尚无结果）→
`recover_claude_batch_question` 真实 scan 通道签发 `claude:tool_use:` 锚 →
`FakeInjector::bound()` + 屏脚本驱动真实发送层（最终动作上报 typed `Dispatched`）→
屏面到达额度错误帧的同时把成功 `tool_result` 追加进转写 → 断言
`status=submitted`、`deliveryStatus=verified`、宿主 attempt=`Verified`。

为让该用例成立，修了一处**测试装配缺口**：`AdvancingInjector` 未转发
`requires_bound_target()`（默认 false 导致 scan 原生补证不武装）。这是测试桩转发，
不改生产语义。

结果：`ok. 1 passed`。

## 二、任务 2：宿主仍阻断时文案和按钮不能误放重试

### 本轮差异（`src/mobile/QuestionCard.tsx` + i18n）

- 新增 `hostBlockedByReceipt = result?.reasonCode === "submission_pending"`：
  **本次 POST** 给出的阻断事实，不被首投前的旧 GET（null/无字段）覆盖。
- `possiblyDelivered` 与 `retryEligible` 都纳入该事实；按钮 disabled、文案分支、
  `submit()` 守卫共用同一判据。
- 新增中性文案键 `mobile.question.batchHostClaimPending`（中英同步，不写死「上一笔」）。
- 新增测试 id `question-host-claim-pending`。
- `submission_pending` 时仍**不结算本次 hold**（既有行为保留），他人 hold 不受影响。

### 红 → 绿证据

| 用例 | 修复前 | 修复后 |
| --- | --- | --- |
| GET 无阻断 + POST 零写但 `submission_pending` → 不显示可重试、勾选也不启用、POST=1 | **红** | 绿 |
| `submission_pending` 不清他人 hold | 绿（保持） | 绿 |
| GET `pending=unknown` 不放开重试 | 绿（保持） | 绿 |
| 本地存储读失败不放开重试 | 绿（保持） | 绿 |

## 三、任务 3：确证零写后旧 GET 快照不能永久锁草稿

### 本轮差异（`src/mobile/QuestionCard.tsx`）

- 父组件新增 `recheckAfterDefiniteUnsent(anchor, onResult)`：
  `requestGeneration` 代际保护 + 会话/锚身份校验；**只读、不自动发送**。
- 子组件新增 `freshHostBlocked`：复查结论优先于旧 GET（两个方向都替换旧快照）；
  身份已变或读失败 → 维持保守（不放开）。
- 收到整次确证零写回执后触发一次复查。
- POST 前（等待跨标签锁之后）重核**配对纪元**与**当前问卷锚**；不匹配则零 POST。

### 红 → 绿证据

| 用例 | 修复前 | 修复后 |
| --- | --- | --- |
| POST 在途 GET 见本次 pending → 零写 → 复查无阻断：草稿保留、不自动 POST、点击后 1→2 | **红** | 绿 |
| 复查仍有旧锚阻断 → 保持锁定、不显示可重试 | **红** | 绿 |
| 复查期间切锚：晚到旧响应不得覆盖 | 绿 | 绿 |

## 四、全量门禁（退出码与通过数）

| 命令 | 结果 |
| --- | --- |
| `env -u TUVIS_HOME cargo fmt --all --check` | exit 0 |
| `env -u TUVIS_HOME cargo clippy --lib` | exit 0（无 error / unused / never-used） |
| `env -u TUVIS_HOME cargo test --lib native_probe` | 11 passed |
| `env -u TUVIS_HOME cargo test --lib question_screen_state` | 1 passed |
| `env -u TUVIS_HOME cargo test --lib batch_scan_native_receipt` | 1 passed |
| `env -u TUVIS_HOME cargo test --lib inject::question` | 322 passed / 7 ignored |
| `env -u TUVIS_HOME cargo test --lib remote::server::tests::session_question_batch -- --test-threads=1` | 15 passed |
| `env -u TUVIS_HOME pnpm vitest run`（全量） | **5124 passed / 5 skipped / 0 failed** |
| `env -u TUVIS_HOME pnpm exec tsc --noEmit` | exit 0 |
| `env -u TUVIS_HOME pnpm check:i18n` | exit 0（3724 键对齐） |
| `env -u TUVIS_HOME cargo test --lib`（全量） | 6274 passed / 34 failed / 40 ignored（失败均为既有，见「已知既有失败」3） |
| `env -u TUVIS_HOME pnpm lint` | 0 errors / 35 warnings（仅剩 `ApproveCard.tsx` 1 条既有 React Compiler error，见下） |

### 已知既有失败（非本轮引入，单独列出）

1. **`src/mobile/ApproveCard.tsx:169` React Compiler "Compilation Skipped"**：
   该文件在 `git diff HEAD` 中有 10 行**继承的 1B 候选**改动，不是本轮所改；
   按「只做这三个任务」未修。
2. **Kimi 批量用例并发偶发失败**：`session_question_batch_kimi_*` 在并行跑时
   偶发红、`--test-threads=1` 全绿，与更早的 `SessionDetail` 并发偶发同类。
3. **Rust 全量 34 条失败（本轮实测）**：`cargo test --lib` =
   **6274 passed / 34 failed / 40 ignored**。全部落在 `inject::queue::tests::*`
   与 `remote::server::tests::send_*` / `approval_*` / `slash_message_*` /
   `session_question_batch_kimi_*` / `session_question_batch_opencode_*`。
   根因：继承候选在 `inject/queue.rs` 给 macOS 普通 Claude 发送加了绑定宿主守卫，
   测试夹具（`FakeInjector` 无宿主 + 空 `screen_probe`）统一落入
   `Held(stop_unverifiable)`。
   **本轮无关已复核**：只还原本轮的「掉帧容忍」改动后重跑
   `send_delivers_when_input_ready`，仍失败且回执同为
   `{"status":"unavailable","reason":"stop_unverifiable"}`。本轮未触碰 `queue.rs`。

## 五、文件指纹（sha256，本轮结束时）

```
dd348cc6e4f7bccfbb3be39f23e871420f9a7b1939605f0ba8e4b2040da665d1  src-tauri/src/inject/question.rs
567ed4f2010b8ba78f2b9d0fe97cfe344bc01f1f58722dbae9969b71e9ff8086  src-tauri/src/remote/server.rs
8bf3a05432bccf982e75cb8eae32e59381482d37cb6045cc079310873106da3f  src/mobile/QuestionCard.tsx
9a0399804a0cabf784606b76ab655a2a46575eeb20e25e78a9936fd61716322d  tests/mobile/QuestionCardDraft.test.tsx
3325808bb61f61988c9c9f373efbf32fb380daf418c5ca7677438a9e313429fc  src/i18n/locales/zh.json
8f11a5fdc728882d80e6fd9d7b0fa03fa53c5730d45cbc59c634325adf035453  src/i18n/locales/en.json
```

本轮**未改动**：`src/mobile/questionDeliveryHold.ts`（`7c9a2fa0…`）、
`src/mobile/api.ts`（`47594aae…`）——与基线一致。

## 六、真实验收状态

**真实网页验收未跑。** 具体阻塞：

1. 9420 端口被用户正常 dev 实例占用（`caffeinate -ims` 包装），按指令不擅自重启；
   需另建隔离 `HOME`/`TUVIS_HOME` + 独立端口实例。
2. 要求一份**全新专用 Claude/macOS Terminal.app 两题问卷**（一单选一多选）。
   当前运行中的 Claude（`ttys002`）属于用户正在使用的会话，不使用用户正常会话。
3. 开启新 Terminal.app 标签并在 Claude 内触发 `AskUserQuestion` 需用户物理操作。

因此：17:51 形态由自动化夹具锁定；**任务 1 的真实发送链**由真实 scan 装配端点测试
覆盖（隔离 HOME + 真实注入接线 + 真实发送层），但这**不算**真实网页验收。

## 七、交付状态分项

| 项 | 状态 |
| --- | --- |
| 任务 1 三态判据 + 掉帧容忍 | 仅自动化验证（内核 11 条 + 真值表 1 条 + 全模块 322 条） |
| 任务 1 真实 scan 装配（Dispatched → 原生回执 → attempt=verified） | 自动化验证（端点级，隔离 HOME，真实注入接线） |
| 任务 2 统一准入 | 仅自动化验证（4 条定向 + 前端全量 5124） |
| 任务 3 代际复查 + 锁内重核 | 仅自动化验证（3 条定向 + 前端全量 5124） |
| 普通 Hook 来源 | **未交付**（mark 实例为 DAO 随机 UUID、载荷无 `tool_use_id`，不猜配） |
| 真实网页验收 | **未跑**（阻塞见第六节） |
| Type something / 选项编号 / 自由文字能力 | 未改动 |

未贴任何配对密码、Cookie、API key 或答案正文；全部夹具题面为合成文本。
