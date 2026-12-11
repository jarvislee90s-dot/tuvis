# Claude/macOS 整卷回执 · 1B fix4 三任务交接（2026-12-11）

分支 `test/claude-question-1b`，HEAD `37c10814`。**未提交、未推送、未 reset/stash**。

## 零、本轮起点与指纹

- 起点基线已存 `/tmp/1b-fix4-baseline/`：`head.txt`、`status.txt`、`files/`（38 个
  修改/未跟踪文件，含 `src-tauri/src/inject/question/tests/` 下嵌套未跟踪测试）、
  `targets.sha256`（起点 SHA-256）。
- 起点 SHA-256（节选）：
  `dd348cc6…` question.rs / `567ed4f2…` server.rs / `916af84b…` api.rs /
  `8bf3a054…` QuestionCard.tsx / `47594aae…` api.ts / `9a039980…` 测试。
- 本轮结束 SHA-256 与增量规模见第五节。

## 一、任务 1：用可靠的终端结构确认已离开问卷

### 本轮改动（`src-tauri/src/inject/question.rs`）

| 改动 | 说明 |
| --- | --- |
| 删除 `claude_conversation_turn_after_panel` | 旧实现从**整帧**找任意 `●`/`✻`/`⏺` 起头的行——Review 重绘残行会被误判为离场 |
| 新增 `claude_composer_boundary` | 真实输入区边界：从尾向前找提示行，**且其后只剩 chrome**；空提示直接成立，**带草稿必须有状态行佐证** |
| 新增 `claude_composer_status_line` / `claude_rendered_turn_line` | composer 之后允许出现的 chrome 词表；回合行只在 composer **之后**才算证据 |
| 新增 `claude_review_structure_residual` | Review 残留结构：提交项 / 逐题答案摘要 / Review 副题锚——标题被刷掉仍判 `StillInQuestionnaire` |
| 签名扩为 `(screen, questions, answers)` | 残留结构需要按本次草稿对账 |
| 页签分支新增「页结构 → 后置 composer」顺序判据 | 历史题页 + 页脚之后出现真草稿 composer 时不再被历史页脚挡住 |
| `Left` 收紧为「真 composer 且其后只剩 chrome」 | 孤立符号 / 空帧 / 任意错误文本 / 单个 `> 文本` 一律 `Uncertain` |

### 红 → 绿（内核，14 条 `native_probe*` + 1 条真值表）

先跑真值表：`review_without_title` 在旧实现下得到 **Left**（应 StillInQuestionnaire）→ 红。
补全后：

```
cargo test --lib native_probe          → ok. 14 passed; 0 failed
cargo test --lib question_screen_state → ok.  1 passed; 0 failed
cargo test --lib inject::question      → ok. 325 passed; 0 failed; 7 ignored
```

新增/更新用例：

| 用例 | 断言 |
| --- | --- |
| `native_probe_rejects_titleless_review_residual` | 缺标题的 Review 残行 → `verify_timeout`，最终键**不增加** |
| `native_probe_rejects_historical_symbols_without_composer` | 只有历史 `●`/`✻`/`⏺`、无 composer → `verify_timeout` |
| `native_probe_accepts_draft_composer_after_historical_page` | 历史题页 + 页脚后的**真草稿 composer** → `submitted/verified` |
| `native_probe_rejects_half_painted_frame` | 半帧 → `verify_timeout` |
| `native_probe_rejects_fake_prompt_boundary` | 单个 `> 文本` 假边界 → `verify_timeout` |
| `native_probe_dropped_frames_never_report_success` | 掉帧至 8 拍上限 → `verify_timeout` |
| `native_probe_recovers_from_half_frame_to_verified_exit` | 半帧 → 窗口内额度错误帧（带 composer）→ 成功，且 `tail_reads >= 2` |
| `native_probe_accepts_quota_error_frame_without_idle_composer` | 无空 `❯`、只有带草稿 composer + 状态行 → 成功 |
| `question_screen_state_truth_table` | 三态真值表 + fix4 五组反例（Review 残行/残页脚/孤立符号/历史思考行/草稿 composer） |

**掉帧纪律**：只有 `None => continue`（不补发、不判退出），拍数上限 8 拍；无新鲜读回时不回传写前 Review。Kimi / OpenCode / 未启用原生分支的掉帧行为与原因码未改动（同一段代码是 `tool` 无关的读法，但它们的回执分支各自独立，本轮未触碰）。

### 端点回归（`src-tauri/src/remote/server.rs`）

正例参数化为 `run_batch_scan_native_case(drop_final_fact, other_target)`，三条用例：

| 用例 | 结果 |
| --- | --- |
| `batch_scan_native_receipt_verifies_attempt_without_screen_receipt` | `ok`：**最终确认键恰好 1 次**（精确计数 `== "1"`，不再 `any(enter \|\| 1)`）、`submitted/verified`、attempt=`Verified` |
| `batch_scan_endpoint_rejects_missing_final_fact_despite_prior_keys` | `ok`：最终键缺 typed fact → `stopped/verify_timeout`，attempt 非 verified |
| `batch_scan_endpoint_rejects_exit_frame_from_other_target` | `ok`：退出帧来自另一合成目标（启动时间不同）→ 非 `submitted`，attempt 非 verified |

`cargo test --lib batch_scan → ok. 3 passed`。

**如实申报**：发键仍是 `FakeInjector` 测试桩（经真实注入接口 + 真实 sender 路径），
属**端点自动化**；不是 `RealInjector` 实机派发，也不是浏览器验收。

## 二、任务 2：宿主可认领事实与本次投递事实分开

### 本轮改动

| 文件 | 改动 |
| --- | --- |
| `database/dao/question_attempt.rs` | 新增 `AttemptClaimability{Claimable,Blocked,AnchorSettled,Unknown}` 与只读 `attempt_claimability()`（与 `claim_attempt` 契约同源：会话级阻断优先 → 本锚终态 → 可认领）；新增 1 条 DAO 测试 |
| `remote/api.rs` | GET 载荷新增 `claimability` 字段（`claimable`/`blocked`/`anchor_settled`/`unknown`/null）；只读、不领锁、不重发、不改账本 |
| `mobile/api.ts` | `QuestionInfoView.claimability` 类型 + 契约注释 |
| `mobile/QuestionCard.tsx` | `attemptFact`（按 attempt 保存 status/deliveryStatus/reasonCode）；新 attempt 开始即置 `unknown`；catch 也置 `unknown`；`retryEligible` 要求 `hostClaimable`（**仅 claimable**，缺省/unknown 不算） |

### 红 → 绿（3 条，先红后绿）

| 用例 | 修复前 | 修复后 |
| --- | --- | --- |
| GET 看似干净但 `claimability=anchor_settled`：不得可重试、点击不增 POST | 红（按钮启用） | 绿（禁用，POST=0） |
| GET 干净且 `claimability` 缺省（旧后端）：不得据此放行 | 红（显示「确定未写」） | 绿（禁用 + 中性「无法确认」文案） |
| 第一次零写 → 显式重试 → 第二次丢回执：不允许第三次、不显示可安全重试 | 红 | 绿（POST 停在 2，第二次 hold 保留） |

新增中性文案 `mobile.question.batchHostClaimUnverified`（中英同步）。

## 三、任务 3：统一 GET 与复查顺序，锁后以当前卡片为准

### 本轮改动（`src/mobile/QuestionCard.tsx`）

| 改动 | 说明 |
| --- | --- |
| 删除局部 `freshHostBlocked` 布尔 | 不再让一次复查**永久**盖住后续 GET |
| 新增 `hostState = useMemo(...)` | 普通 GET 与复查共用一份宿主事实（从 `info` 派生，随配对/会话/锚/代际更新） |
| 复查结果 `setInfo(prev => ({...prev, ...pickHostFacts(v2)}))` | 复查落地后写回统一来源；后续同锚 GET 可继续更新 |
| 新增 `hostRecheckPending` | 复查在途/失败期间**不放行**（不回退旧干净快照）；只有成功落地才解除 |
| 新增 `liveIdentityRef`（`useEffect` 更新） | 等锁结束后按**当前活跃卡片**核对：配对纪元 + 会话 + 锚 + `batchSupported` + `screenProbeAvailable`；登记 hold 前再守一次 |
| 旧闭包比较 → 活身份比较 | A 等锁期间切到 B 时，A 不再登记 hold、不再发旧 POST |

### 红 → 绿（2 条已证红，另 1 条 A/B 用例为新覆盖）

去掉复查写回统一来源后：

| 用例 | 修复前 | 修复后 |
| --- | --- | --- |
| POST 在途 GET 见本次 pending → 零写 → 复查无阻断：草稿保留、不自动 POST、点击后 1→2 | 红 | 绿（POST 1→2） |
| 确证零写后复查仍有旧锚阻断：保持锁定、不显示可重试 | 红 | 绿 |
| A 等锁期间切到 B：A 不登记新 hold、不发 POST、迟到回执不使 B 的 GET 失效 | 新覆盖 | 绿（断言含 `isDeliveryHeld(A)=false`、B 卡仍渲染、A 的 pending 不写入 B） |

## 四、门禁结果

| 命令 | 结果 |
| --- | --- |
| `env -u TUVIS_HOME cargo fmt --all --check` | exit 0 |
| `env -u TUVIS_HOME cargo clippy --lib` | exit 0（无 error / unused / never-used） |
| `cargo test --lib native_probe` | 14 passed |
| `cargo test --lib question_screen_state` | 1 passed |
| `cargo test --lib batch_scan` | 3 passed |
| `cargo test --lib attempt_claimability` | 1 passed |
| `cargo test --lib inject::question`（全模块） | 325 passed / 7 ignored |
| `HOME=/tmp/… TUVIS_HOME unset pnpm vitest run`（全量） | **5128 passed / 5 skipped / 0 failed** |
| `pnpm exec tsc --noEmit` | exit 0 |
| `pnpm check:i18n` | 3725 键对齐 |
| `pnpm lint` | 1 error / 35 warnings |

### 未跑与未交付范围（如实申报）

- **Rust 全量本轮未跑**（只跑了上表定向套件）。**不声称「34 项全是既有」**：本轮
  有 34 项不合格的报告来自中间版本且未逐项同基线对照；本轮未做全量，故不给出全量结论。
- `pnpm lint` 的 1 条 error 在 `src/mobile/ApproveCard.tsx:169`（React Compiler
  "Compilation Skipped"），该文件在 `git diff HEAD` 中有 **10 行继承候选改动**，
  非本轮所改；按「只做这三个任务」未修。
- **真实网页验收未跑**：9420 被用户正常 dev 占用（不擅自启停）；需全新专用
  Terminal.app 两题卷；草案阶段零 POST 零发键、末次单击一次、网页已提交 +
  宿主 verified + Claude 同调用原生答案一致的三方对齐**未执行**。
- **普通 Hook 原生回执仍未覆盖**（mark 实例为 DAO 随机 UUID、载荷无 `tool_use_id`），
  不计入本轮验收。
- 未改选项编号、未做 Type something、未合入 1C 全局 Hook 换代/解锁。

## 五、本轮增量（相对本轮起点）与结束指纹

| 文件 | 相对起点变更行数 | 结束 SHA-256 |
| --- | --- | --- |
| `src-tauri/src/inject/question.rs` | 333 | `833a03c8e7ee90e48430c193098c933462eb11126f495623ccb844177649acae` |
| `src-tauri/src/remote/server.rs` | 172 | `f8ac73f707217dc480a8e101118985932b083a85985bc3a4e9184e8e572a72f6` |
| `src-tauri/src/remote/api.rs` | 19 | `d068f25c398b15c3136fa1fb0ed4214f8cdd67d27c9a0d5e4e66dff0e18292ca` |
| `src-tauri/src/database/dao/question_attempt.rs` | 96 | `5f5fe62f23aad44548cab5766a899b2462c9f8397d234c959b6cd87acc5e057d` |
| `src/mobile/QuestionCard.tsx` | 195 | `a7dd3a0d59e2a35fe98f3caf41721c6434bb56cf853375019921ed991d5967cf` |
| `src/mobile/api.ts` | 11 | `e48d812f6d85fa04ecdccf74c5f865eaba9cf24008645069aa5ebcd85e1069ff` |
| `tests/mobile/QuestionCardDraft.test.tsx` | 215 | `00d39ca98db8249e6033be293d9ef531dfee2b938535c5e8531af763f0074c21` |
| `src/i18n/locales/zh.json` | 3 | `34583922deee2ea5b254d8228812b5da38937412ee28ab9a5cc05244c0304b37` |
| `src/i18n/locales/en.json` | 3 | `4a61e9aa958b9a367e6c2156942af41654afec11c30ade17d0c82a857bb2b980` |

本轮改动均带 `【1B fix4】` 注释前缀（`grep -n "1B fix4"` 可定位）。

## 六、实际 POST / 发键计数（自动化观测）

| 场景 | POST 次数 | 最终确认键次数 |
| --- | --- | --- |
| 正例（scan 端点） | —（端点内一次提交） | **1**（精确断言） |
| 最终键缺 fact 反例 | — | 1（发出但无 fact → 不采信） |
| 错目标反例 | — | 1（发出但目标不符 → 不采信） |
| `anchor_settled` | 0 | 0 |
| claimability 缺省 | 1（首投）→ 之后禁用 | 0 |
| 第一次零写→重试→第二次丢回执 | 1 → 2 → 停 | — |
| A/B 切锚 | 1 | — |

未贴任何配对密码、Cookie、API key 或用户答案正文；所有夹具题面为合成文本。

**交回后等待独立复审，不自行算作已验收。**
