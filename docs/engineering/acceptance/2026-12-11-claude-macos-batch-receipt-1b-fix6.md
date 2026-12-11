# Claude/macOS 整卷回执 · 1B fix6 三任务交接（2026-12-11）

分支 `test/claude-question-1b`，HEAD `37c10814`。**未提交、未推送、未 reset/stash。**
本轮只收三块；未扩普通 Hook，未做 Type something，未引入 1C。

## 零、起点与指纹

起点基线 `/tmp/1b-fix6-baseline/`：`head.txt`、`status.txt`、`files/`（41 个文件，
含嵌套未跟踪测试）、`targets.sha256`。

## 一、任务 1：最终确认只认当前终端目标的可靠证据

### 1a 终态证据绑定「当前活动回合」

**旧缺陷（复审指出）**：`claude_terminal_turn_evidence` 允许把最后一条 `●` 与**屏幕
其他位置**的历史 `quota`/`API Error` 拼成离场证据；且 `→` 摘要一律否决、不分历史/当前。

**修法**（`src-tauri/src/inject/question.rs`）：

| 改动 | 说明 |
| --- | --- |
| 新增 `pre_confirm` 基线入参 | 确认键发送前的帧快照，传入三态分类器 |
| 终态文案只认 `last_turn..` | 错误行必须落在**最后一个带 payload 的回合行及其之后**，不与历史拼接 |
| 终态行必须「新出现」 | 若确认前基线里已有同一行 → 历史文案，不算证据 |
| `→` 只在该回合内否决 | 历史 `→` 不再一律否掉新终态 |
| 新增短标题归属 | `claude_line_claims_current_volume` 增「**唯一匹配的题目 header**」判据（Review 只画 `● 短标题` 时也能认出本卷） |
| Review 在场按 composer 排序 | Review 全部位于 composer **之前** = 历史画面，不否决离场 |

### 1b scan 两个成功出口共用同一扇门

**旧缺陷**：旧屏成功分支先短路，不要求同帧目标一致、不要求可靠离场。

**修法**：`execute_batch_submit_inner` 新增 `final_target_ok` 参数（生产由
`batch_final_target` × `last_read_target` 推出），并把回执分支改为：

```
claude_scan_gate = claude && 原生探针已武装
                && 本次最终键 typed Dispatched
                && final_target_ok()
                && 三态判据（含 pre_confirm 基线）== Left

gate 成立 → submitted = 旧屏回执 || 严格原生回执
gate 不成立（scan 来源）→ submitted = false（保持 possibly/超时，不得用旧屏文案绕过）
非 scan 来源 → 保留既有旧屏口径（普通 Hook / opencode / kimi 行为不变）
```

### 红 → 绿

| 用例 | fix5 形状 | fix6 |
| --- | --- | --- |
| `batch_scan_endpoint_rejects_other_target_with_legacy_success_copy`（**错目标 + 旧成功文案**） | **FAILED**（误报 `submitted/verified`） | ok（`verify_timeout` + `possibly_delivered` + 宿主 `Possibly`） |
| `native_probe_rejects_stale_quota_with_new_half_frame` | — | ok |
| `native_probe_rejects_stale_prompt_with_current_short_title` | — | ok |
| `native_probe_accepts_historical_review_then_draft_composer`（反向正例） | — | ok |

Rust 定向：`native_probe` **20 passed**、`inject::question` **331 passed / 7 ignored**。

### 端点测试（按完整名运行，6 条全绿）

| 用例 | 关键断言 |
| --- | --- |
| `..._verifies_attempt_without_screen_receipt` | **真正无 `❯`/`>`**、无旧成功文案；**显式断言 `tail_reads >= 1`（读到退出帧）与 `appended == true`（追加原生成功结果）**；确认键 **1 次**、之后 **0 键**；`submitted/verified`；宿主 `Verified` |
| `..._rejects_missing_final_fact_despite_prior_keys` | 1 次键、0 额外键；`verify_timeout`；`possibly_delivered`；宿主 `Possibly` |
| `..._rejects_exit_frame_from_other_target` | 同上 + `reasonCode=verify_timeout` |
| `..._rejects_stale_quota_plus_new_half_frame` | 旧额度 + 新半帧 → `possibly_delivered`/`Possibly` |
| `..._rejects_stale_prompt_with_current_short_title` | 旧提示 + 本卷短标题 → 同上 |
| `..._rejects_other_target_with_legacy_success_copy` | 错目标 + 旧成功文案 → 同上（fix5 下会误报成功） |

> 发键仍是 `FakeInjector` 测试桩（经真实注入接口与 sender 路径）→ **端点自动化**，
> 不是物理终端或真实网页验收。

## 二、任务 2：旧 attempt 结算 vs 当前卡片权限

**旧缺陷**：`liveIdentityRef` 在 StrictMode 的 `setup→cleanup→setup` 下可能把仍在挂载
的卡永久标成已卸载；等锁后只比对闭包旧变量。

**修法**（`src/mobile/QuestionCard.tsx`）：

| 改动 | 说明 |
| --- | --- |
| 令牌模型 | `activeTokenRef` + `revokedTokensRef`：**每次 effect setup 新建令牌**，cleanup 只作废该次自己的令牌 |
| 提交开始即捕获 | `const submissionToken = activeTokenRef.current`（不等锁返回） |
| `admissionStillValid()` | 获锁后 + 登记 hold 前各查一次：令牌仍活跃 + 配对纪元 + 会话 + 锚 + `batchSupported` + `screenProbeAvailable` + **`stale`** + **宿主阻断**（`submissionPending` / `claimability ∈ {blocked, anchor_settled}`）+ **复查未决**（`hostRecheckPending` 经 ref 镜像实时读取） |
| 复查调用归属 | 父层 `recheckAfterDefiniteUnsent` 在**递增 GET 代际之前**调 `isActiveCard()`；旧卡回执不抢占新卡代际 |

### 红 → 绿 / 新覆盖

| 用例 | 结果 |
| --- | --- |
| **`<StrictMode>` 正常首投恰好 1 POST** | ok（新增） |
| 等锁期间卸载 → 零新 hold、零 POST | ok |
| 等锁期间切 B → 零新 hold、零 POST | ok |
| 等锁期间**变 stale/不可写** → 零新 hold、零 POST | ok（新增） |
| 等锁期间**宿主变阻断**（`claimability=blocked`）→ 零新 hold、零 POST | ok（新增；去掉该检查即转红，已证 load-bearing） |
| A 已发、B 的 GET 在途、A 零写回执先到 → A 不发复查，B 的具体锚与题面落地 | ok（新增；**延迟 A 的 POST 至 B 落地之后**才送达回执，断言迟到回执**不增加任何 GET**、B 的 `B 卷第一题的具体题面` 落地、A/B 两锚均无 hold）。移除归属守卫即转红（GET 2→3），已证 load-bearing |

## 三、任务 3：复查更新完整可写状态，提示服从同一判定

**修法**：

| 改动 | 说明 |
| --- | --- |
| 复查接纳完整可写状态 | 除两个宿主字段外，同时合并 `screenProbeAvailable` / `batchSupported` / `questionnaireAnchor`；若复查响应不可写则如实落到卡上（不拼旧可写状态） |
| 唯一准入结果 | `retryEligible` 增加 `!stale` 与 `info.screenProbeAvailable === true`；按钮 disabled、POST 守卫、「可安全重试」文案**三处共用**它 |
| 文案改由 `retryEligible` 驱动 | 此前「可安全重试」用独立条件，复查未决/失败时仍可能误显示 |

### 红 → 绿

| 用例 | 修复前 | 修复后 |
| --- | --- | --- |
| 零写后复查 `claimable` 但读屏失败 | **红**（显示「可安全重试」） | ok（切只读卡，无提交按钮，无重试文案） |
| 复查失败 + 旧缓存仍可写 | **红**（显示「可安全重试」） | ok（保持锁定） |
| 第二次 POST 真正 reject + GET 返回 pending | **红**（显示「本次未写入」） | ok（提示仍待核对，第三次不发出，POST 停 2） |
| 确证零写后复查仍有旧锚阻断 | 红（夹具 claimability 矛盾） | ok（夹具改为 `blocked`，与 pending 同源） |

## 四、门禁

| 命令 | 结果 |
| --- | --- |
| `cargo fmt --all --check` | exit 0 |
| `cargo clippy --lib` | 0 errors |
| `cargo test --lib native_probe` | 20 passed |
| `cargo test --lib question_screen_state` | 1 passed |
| `cargo test --lib attempt_claimability` | 1 passed |
| `cargo test --lib inject::question` | 331 passed / 7 ignored |
| `cargo test --lib batch_scan` | **6 passed** |
| 上述 6 条端点（完整名） | 各 1 passed |
| `pnpm exec tsc --noEmit` | exit 0 |
| `pnpm check:i18n` | 3725 键对齐 |
| `pnpm lint` | 1 error（`ApproveCard.tsx:169`，继承候选改动，非本轮） |
| `pnpm vitest run`（全量，隔离 HOME/TUVIS_HOME） | **5139 passed / 5 skipped / 0 failed** |
| `QuestionCardDraft.test.tsx` | 72 passed |

## 五、未跑 / 未交付（如实申报）

- **Rust 全量未跑**（只跑上表定向）。**不声称任何既有失败清单。**
- **`pnpm build:mobile` 已执行**：exit 0，产物 `dist-mobile/assets/mobile-BumwhZ7G.js`
  / `mobile-CjgIWZG.css`。
- **`pnpm tauri:dev` 已启动并完成产物核验**：9420 起来后 `GET /m` 返回 200，且其
  引用的 `assets/mobile-BumwhZ7G.js` / `mobile-CjgIWZG.css` 与 `pnpm build:mobile`
  产物**逐字一致**——远程 `/m` 确认加载新卡片。核验后已停止该实例（未留驻用户端口）。
- **真实网页验收已执行两轮**：①2026-12-11 12:54 首轮**未通过**（Hook 来源未覆盖，
  详见第八节）；②同日修复后复测**通过**——详见第九节。
- **普通 Hook 原生回执仍未覆盖**。
- 未对真实 `~/.tuvis` 做任何 ls/stat/find/test/resolve/读取。

## 六、本轮增量（相对 fix6 起点）与结束指纹

| 文件 | 变更行 | 结束 SHA-256 |
| --- | --- | --- |
| `src-tauri/src/inject/question.rs` | 218 | `d851865a50f887f2a3472001157d7e5eb9254903337e723bb5729c78ba738945` |
| `src-tauri/src/remote/server.rs` | 129 | `0a3c05ca88ffd755d9df8b85adcf50a0f904538dacdb98ea10940eef9fb44caa` |
| `src/mobile/QuestionCard.tsx` | 170 | `4ef71330cd1f501419011818597b2e3f4c14bc3f45456eb1d10bc404c1f89413` |
| `tests/mobile/QuestionCardDraft.test.tsx` | 430 | `7c86bbd43b8f1e99f0d9f052d9c01d54f488d9326c1925491d319894131b39e4` |
| `src-tauri/src/remote/api.rs` | 0（未改） | `c99109f80f03c8349a51acd5fff1f98023a0aff217b2a206ff7e35c57cb444c5` |
| `src-tauri/src/database/dao/question_attempt.rs` | 0（未改） | `5f5fe62f23aad44548cab5766a899b2462c9f8397d234c959b6cd87acc5e057d` |
| `src/mobile/api.ts` | 0（未改） | `e48d812f6d85fa04ecdccf74c5f865eaba9cf24008645069aa5ebcd85e1069ff` |

## 七、实际 POST / 发键计数（自动化观测）

| 场景 | POST | 最终确认键 | 确认后额外键 |
| --- | --- | --- | --- |
| scan 正例（无提示帧） | 1 | **1** | **0** |
| 最终键缺 fact | 1 | 1 | **0**（宿主 `Possibly`） |
| 错目标帧 | 1 | 1 | **0**（宿主 `Possibly`） |
| 错目标 + 旧成功文案 | 1 | 1 | **0**（宿主 `Possibly`） |
| 旧额度 + 新半帧 | 1 | 1 | **0**（宿主 `Possibly`） |
| 旧提示 + 本卷短标题 | 1 | 1 | **0**（宿主 `Possibly`） |
| StrictMode 首投 | **1** | 1 | — |
| 等锁卸载/切 B/变 stale | **0** | 0 | 0 |
| 复查可写性失败 | 1（不自动重试） | — | — |
| 第二次 reject | 2（第三次被阻） | — | — |

任务 3 三条用例均补 **hold 归属断言**：可写性失败后 `isDeliveryHeld=false`（本次零写已按
attempt 结算）；复查失败后 `false`（无残留阻断）；第二次丢回执后 **`true`**（该 attempt
的 hold 必须保留，不得自行解除）。

未贴任何配对密码、Cookie、API key 或用户答案正文；夹具题面均为合成文本。

**交回后等待独立复审；不自行算作已验收。**

## 八、真实专用卷验收结果（未通过，如实记录）

### 环境

- 专用 Claude 会话 `5bfba30f-fe14-45f5-ae6e-514726dd8ab2`（Terminal.app，目录
  `/tmp/tuvis-fix6-dedicated`，`--dangerously-skip-permissions`）。
- 隔离 Tuvis 数据：`TUVIS_HOME=/tmp/tuvis-fix6-acc-data`；独立 hook helper
  （同目录 `bin/tuvis-hook-listener`），由 `--settings` 指向，未改用户全局配置。
- `pnpm build:mobile` → exit 0；`/m` 引用的 `mobile-BumwhZ7G.js` 与产物逐字一致。

### 三方证据

| 证据 | 内容 |
| --- | --- |
| 网页回执（唯一一次 POST） | `status=stopped`、`completedCount=2`、`reasonCode=verify_timeout`、`deliveryStatus=possibly_delivered` |
| 宿主账本 | `accept-1796964865 → possibly`（阻断） |
| Claude 原生转写 | 同一调用 `tool_use_id=chatcmpl-tool-b9d0ea2582f3a61f`，成功 `tool_result`，`answers` = `{color: Red, fruits: "Apple, Banana"}` |
| 终端屏面 | `⏺ Answered Claude's questions:` + 两题答案逐字一致 + 空 `❯` composer |

**草稿阶段零 POST**（`question_submit_attempts` 计数 0 → GET 后仍 0）与
**只发一次 POST** 两条成立；**答案实际已送达且与网页确认页逐项一致**。

### 未通过点与定位

回执未确认（`verify_timeout/possibly_delivered`），而终端与原生都证明已送达。

根因方向（**尚未修复，留给下一轮**）：

1. 本次 GET 的 `source = "mark"`（普通 Hook 通道），不是 `scan`。
2. `native_armed` 硬要求 `source == "scan"`，因此本轮新增的「共用门禁 + 严格原生
   回执」**完全没有在这条路径上生效**——这正是 objective 声明「普通 Hook 原生回执
   仍未覆盖、不算本轮验收」的那一面。
3. 旧屏回执分支依赖 `User answered Claude's questions:` 锚；
   本机该模型（`Hy4 flash · OpenCode Go` 路由）实际输出的是
   `⏺ Answered Claude's questions:`，锚不匹配 → 旧屏分支也不成立。

**结论**：本轮三个任务在 scan 来源上已按验收标准实现并有红→绿证据，但**真实用户
最常走的 Hook 来源仍无法确认已经送达的提交**。这是本轮真实网页验收的核心未通过项。
下一轮若要收口，需要把「同目标 + 可靠离场 + 严格原生回执」的门禁扩展到 Hook 来源
（即给 mark 路径补可独立验证的原生调用关联），或补充该锚形态的旧屏判据。

### 未做

- 未重提 17:51 旧卷；未访问真实 `~/.tuvis` 数据（仅使用隔离目录）。用户全局
  `~/.claude/settings.json` 未被修改（用 `--settings` 覆盖）。
- 测试用专用 Claude 进程与 dev 实例均已停止；未改动用户正常 dev。

## 九、真实专用卷验收（第二轮，通过）

### 修复（针对第八节定位的两个原因）

| 修复 | 位置 |
| --- | --- |
| 账本追加 2.1.332 实机锚 `answered claude`（`⏺ Answered Claude's questions:`） | `anchor_ledger.rs` |
| `probe_answered_receipt` / `batch_receipt_count` 改为匹配账本**全部候选**（不再只比 `first()`） | `question.rs` |
| 新增 `claude_native_binding_for_mark`：Hook 通道在**写前**用同会话主转写做可独立验证绑定（唯一未闭合调用 + 题面逐题全等 → `claude:tool_use:<id>`） | `claude_pending.rs` + `content.rs` |
| `native_armed` 扩展：`source == "scan"` **或** mark 绑定成功；探针/门禁统一使用 `native_instance_id` | `question.rs` |

### 环境

- 专用 Claude 会话 `60ff93fc-4e10-4afe-b557-80761c88598d`（Terminal.app，
  `/tmp/tuvis-fix7-dedicated`，`--settings` 指向隔离 helper，未改全局配置）。
- 隔离 Tuvis：`TUVIS_HOME=/tmp/tuvis-fix7-data`；`pnpm build:mobile` exit 0。
- mark 实例 id = `bdad4a28-f499-4b95-a855-47077ca0210a`（随机 UUID）；
  原生 `tool_use_id` = `chatcmpl-tool-bc0c9aff8754716d` —— 两者形态不同，绑定生效。

### 三方对账（全部一致）

| 证据 | 内容 |
| --- | --- |
| 网页回执（唯一一次 POST） | `status=submitted`、`deliveryStatus=verified`、`completedCount=2/2` |
| 宿主账本 | `fix7-1796965555 │ verified` |
| Claude 原生 | 同一调用 `chatcmpl-tool-bc0c9aff…`、`is_error≠true`、`answers={color: Red, fruits: "Apple, Banana"}` |
| 终端屏面 | `⏺ Answered Claude's questions:` + 两题答案一致 + 空 `❯` |

- **草稿阶段零 POST**：提交前 `question_submit_attempts` 为 0，GET 后仍为 0；
  最终表中**恰好 1 行**（单次 POST）。
- 答案与网页确认页逐项一致（单选取 Red=index0、多选取 Apple+Banana=[0,1]）。

### 边界申报

- 该轮验证的是 **Hook(mark) + 原生绑定** 路径（真实用户最常见）；scan 路径由既有
  端点用例覆盖，两者共用同一门禁。
- 绑定要求「唯一未闭合调用 + 题面逐题全等」；不满足时保持旧的 mark 只读语义
  （不武装探针、不放宽条件）——即**未绑定成功的 mark 会话仍可能报 verify_timeout**，
  这是保守取舍，不是已修复路径。
- 未重提 17:51 旧卷；未访问真实 `~/.tuvis` 数据；未修改用户全局 `~/.claude/settings.json`。
- 测试用 Claude 进程与 dev 实例均已停止。
