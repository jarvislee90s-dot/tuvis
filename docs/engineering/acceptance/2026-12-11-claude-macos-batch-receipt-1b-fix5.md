# Claude/macOS 整卷回执 · 1B fix5 三块交接（2026-12-11）

分支 `test/claude-question-1b`，HEAD `37c10814`。**未提交、未推送、未 reset/stash。**
本轮只收三块：1) 回执误判 2) 卸载后旧提交 3) 重试状态统一。未扩普通 Hook，未做 Type something。

## 零、起点与指纹

起点基线 `/tmp/1b-fix5-baseline/`：`head.txt`、`status.txt`、`files/`（40 个修改/
未跟踪文件，含嵌套未跟踪测试）、`targets.sha256`。

## 一、第一块：最终回执的两条相反误判

### 1a 没有输入框的额度错误帧仍会超时 → 已修

**旧缺陷**：fix4 的 `Left` 只认 `claude_composer_boundary`；找不到 `❯`/`>` 时判
`Uncertain`，即使已落盘的原生成功回执成立也不采信。

**修法**（`src-tauri/src/inject/question.rs`）：

| 新增 | 作用 |
| --- | --- |
| `claude_line_claims_current_volume` | 判定一条 `●`/`•` 行是否属于当前问卷（题干归一化命中 / 副题锚） |
| `claude_terminal_turn_evidence` | 「可独立证明退出」的终态帧：**最后一个**带 payload 的回合行 + 其后无本卷内容 + 帧内无 `→` 摘要 + **含可识别终态语义**（API Error / rate limit / credit balance / interrupted / overloaded 等） |
| `Left` 判据 | 改为「真 composer **或** 可核验终态」，且终态帧不得夹带残留页脚 |

**夹具已恢复原意**：`native_probe_accepts_quota_error_frame_without_idle_composer`
现在使用**没有任何输入提示行**的帧（前置断言锁定「无 `❯`/`>`」+「无旧回执锚」）。

### 1b 旧输入提示仍可能盖过半绘制 Review → 已修

**旧缺陷**：旧空 `❯` 之后只剩当前卷 `● 题干` 时，`●` 被当作 composer 下方装饰，
Review 残留检查又认不出单条题干 → 判 `Left`。

**修法**：composer 之后的行若**能归属本卷**（`claude_line_claims_current_volume`）
→ 直接 `StillInQuestionnaire`（顺序判据）。同时把 Review 残留的扫描范围限定为
**composer 之后**（composer 之前的是历史画面）。

**并补反向正例**：`native_probe_accepts_draft_composer_over_prior_review` —— 历史
Review 残行 + 分隔线 + 真草稿 composer（`❯ 继续分析` + `? for shortcuts`）→ 成功。

### 红 → 绿

先还原成 fix4 语义后运行：

| 用例 | fix4 下 | fix5 后 |
| --- | --- | --- |
| `native_probe_accepts_quota_error_frame_without_idle_composer`（无提示帧） | **FAILED** | ok |
| `native_probe_rejects_payload_turn_claiming_current_volume`（旧提示 + 本卷 `● 题干`） | **FAILED** | ok |
| `native_probe_rejects_isolated_symbol_frames`（孤立 `●`/`✻`/`⏺`） | — | ok |
| `native_probe_rejects_historical_symbols_without_composer`（历史正文） | — | ok |
| `native_probe_accepts_draft_composer_over_prior_review`（反向正例） | — | ok |

```
cargo test --lib native_probe          → ok. 17 passed; 0 failed
cargo test --lib question_screen_state → ok.  1 passed
cargo test --lib inject::question      → ok. 328 passed; 0 failed; 7 ignored
```

## 二、第二块：卡片卸载后旧提交仍可能发出（前端阻断项）

**旧缺陷**：`liveIdentityRef` 在卸载时从未作废。A 等跨页锁期间离开详情页或被 B 卡
替换后，锁返回的旧回调仍能用 A 的身份登记 hold 并发 A 的 POST。

**修法**（`src/mobile/QuestionCard.tsx`）：

| 改动 | 说明 |
| --- | --- |
| `liveIdentityRef` 改为**可变身份对象**（in-place 更新，不在渲染期写） | 卸载 effect 置 `mounted=false` |
| 新增 `identityStillCurrent()`（**获锁后**、**登记 hold 前**各查一次） | 判据：`cur === myIdentity`（同一对象未被换）+ `mounted` + 配对纪元 + 会话 + 锚 + `batchSupported` + `screenProbeAvailable` |
| 旧回执 | 仍只按自己的 `attemptId` 结算自己捕获的 hold；不更新当前卡状态、不发起复查、不递增 B 的 GET 代际 |

**验收用真延迟锁**（安装 `navigator.locks` 桩，`grant()` 前不授予）：

| 用例 | 还原 fix4 身份判据时 | fix5 |
| --- | --- | --- |
| A 等锁期间**卸载** → 不登记 hold、不发 POST | **FAILED** | ok（POST=0，`isDeliveryHeld=false`） |
| A 等锁期间**切到 B** → A 不登记 hold、不发 POST，B 的 GET 正常落地 | **FAILED** | ok |

> 旧 A/B 测试确实只挂起了**已发出的 POST**，没有挂起锁；本轮新增用例延迟的是**锁**。

## 三、第三块：重试状态统一到一份新鲜证据

### 3a 后端两项宿主字段同一数据库快照 → 已修

`src-tauri/src/remote/api.rs`：`submissionPending` 与 `claimability` 现在在**同一次**
`store.with` 内取得（此前分两次查库，可能在同一 GET 拼出 `pending=null` +
`claimable=false` 之类的矛盾组合）。

### 3b 前端复查与可见回执统一 → 已修

| 问题 | 修法 |
| --- | --- |
| 普通 GET 已返回 `claimable`，但只有原复查能清 `hostRecheckPending` → 按钮永久锁住 | 普通 GET 落地（`acceptQuestion`）即 `setHostRecheckPending(false)` |
| 第二次请求丢回执时仍显示上一次「确定未写入/可安全重试」 | 新增 `visibleResult`：`attemptFact.status === "unknown"` 时整份回执（stopped/rejected）不渲染 |
| 复查回调的 memoization 争议 | 改为普通箭头函数（只在事件处理器内调用） |

**红 → 绿**：

| 用例 | 还原后 | fix5 |
| --- | --- | --- |
| 复查挂起 + 同锚 GET 返 `claimable` → 按钮解锁（POST 仍为 1，不自动重试） | **FAILED** | ok |
| 第二次丢回执 → 不显示上一次「确定未写入」 | **FAILED** | ok |

## 四、端点测试（按三个完整名运行）

```
cargo test --lib remote::server::tests::batch_scan_native_receipt_verifies_attempt_without_screen_receipt
  → ok. 1 passed
cargo test --lib remote::server::tests::batch_scan_endpoint_rejects_missing_final_fact_despite_prior_keys
  → ok. 1 passed
cargo test --lib remote::server::tests::batch_scan_endpoint_rejects_exit_frame_from_other_target
  → ok. 1 passed
```

断言已按复审口径加强：

- 正例：最终确认键**恰好 1 次**；**最终确认之后零额外发键**（`keys_after_confirm == 0`）；
  `submitted / verified`；宿主 attempt `Verified`。
- 负例 1（最终键缺 fact）：`keys_after_confirm == 0`；`stopped`；`reasonCode=verify_timeout`；
  **`deliveryStatus=possibly_delivered`**；宿主 attempt **`Possibly`**。
- 负例 2（退出帧来自另一目标）：同上断言（`possibly_delivered` + `Possibly` + 零额外发键）。

> 实机声明：发键仍是 `FakeInjector` 测试桩，经真实注入接口与真实 sender 路径。
> 这属于**端点自动化**，不是 `RealInjector` 实机派发，也不是浏览器验收。

## 五、门禁

| 命令 | 结果 |
| --- | --- |
| `cargo fmt --all --check` | exit 0 |
| `cargo clippy --lib` | 0 errors |
| `cargo test --lib native_probe` | 17 passed |
| `cargo test --lib question_screen_state` | 1 passed |
| `cargo test --lib attempt_claimability` | 1 passed |
| `cargo test --lib inject::question` | 328 passed / 7 ignored |
| 上列三条 scan 端点（完整名） | 各 1 passed |
| `pnpm exec tsc --noEmit` | exit 0 |
| `pnpm check:i18n` | 3725 键对齐 |
| `pnpm lint` | 1 error（`ApproveCard.tsx:169`，继承候选改动，非本轮） |
| `pnpm vitest run`（全量，隔离 HOME） | **5132 passed / 5 skipped / 0 failed**（334 文件全过） |

说明：中间一次全量曾出现 `tests/settings/remoteSection.test.tsx > 状态四态映射` 单条
失败；该文件单独跑 **74/74 全过**，且最终全量全绿 → 并发偶发（与既有 `SessionDetail`
同类），与本轮改动无关。

## 六、未跑 / 未交付（如实申报）

- **Rust 全量本轮未跑**（只跑上表定向）。**不声称任何既有失败清单**——上一轮的 34 项
  来自中间版本且未逐项同基线对照，本轮未做全量，故不给全量结论。
- **真实网页验收未跑**：9420 被用户正常 dev 占用（不擅自启停）；需全新专用
  Terminal.app 两题卷；「草稿阶段零 POST 零发键 → 末次单击一次 → 网页已提交 + 宿主
  verified + Claude 同调用原生答案一致」三方对齐**未执行**。
- **普通 Hook 原生回执仍未覆盖**，不计入本轮验收。
- 未改选项编号、未做 Type something、未合入 1C 全局 Hook 换代/解锁。
- 未对真实 `~/.tuvis` 做任何 ls/stat/find/test/resolve/读取。

## 七、本轮增量（相对本轮起点）与结束指纹

| 文件 | 变更行 | 结束 SHA-256 |
| --- | --- | --- |
| `src-tauri/src/inject/question.rs` | 255 | `7bbb2346472519977ed7bb9fd89dccadc4bc3c7949c3f4351c1a4f2fa0a199d9` |
| `src-tauri/src/remote/server.rs` | 51 | `f25be2b5211466b964bb233592723ea67925e2ced60dc55a22382ead6ad535b2` |
| `src-tauri/src/remote/api.rs` | 55 | `c99109f80f03c8349a51acd5fff1f98023a0aff217b2a206ff7e35c57cb444c5` |
| `src/mobile/QuestionCard.tsx` | 94 | `3874644a3dad4f69517fe315e013fcd623b5df4f0d9f81a23048e968f905fb91` |
| `tests/mobile/QuestionCardDraft.test.tsx` | 238 | `32601b4ef280fd20b4da8af1df2fdf346feec6a3b32550ca780655a45c15f03f` |
| `src-tauri/src/database/dao/question_attempt.rs` | 0（本轮未改） | `5f5fe62f23aad44548cab5766a899b2462c9f8397d234c959b6cd87acc5e057d` |
| `src/mobile/api.ts` | 0（本轮未改） | `e48d812f6d85fa04ecdccf74c5f865eaba9cf24008645069aa5ebcd85e1069ff` |
| `src/i18n/locales/zh.json` | 0（本轮未改） | `34583922deee2ea5b254d8228812b5da38937412ee28ab9a5cc05244c0304b37` |
| `src/i18n/locales/en.json` | 0（本轮未改） | `4a61e9aa958b9a367e6c2156942af41654afec11c30ade17d0c82a857bb2b980` |

本轮改动带 `【1B fix5】` 注释前缀（`grep -n "1B fix5"` 定位）。

## 八、实际 POST / 发键计数

| 场景 | POST | 最终确认键 | 确认后额外发键 |
| --- | --- | --- | --- |
| scan 正例 | 1（端点内） | **1** | **0** |
| 负例：最终键缺 fact | 1 | 1 | **0**（宿主 `Possibly`） |
| 负例：错目标 | 1 | 1 | **0**（宿主 `Possibly`） |
| A 等锁期间卸载 | **0** | 0 | 0 |
| A 等锁期间切 B | **0** | 0 | 0 |
| 复查挂起 + 同锚 GET claimable | 1（不自动重试） | — | — |
| 第二次丢回执 | 2（第三次被阻） | — | — |

未贴任何配对密码、Cookie、API key 或用户答案正文；夹具题面均为合成文本。

**交回后等待独立复审；不自行算作已验收。**
