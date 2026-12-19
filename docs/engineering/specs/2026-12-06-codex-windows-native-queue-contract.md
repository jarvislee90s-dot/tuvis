# Windows 官方 Codex App 原生队列 · 第一阶段（T1–T4）接口契约规格

- **文档状态**：定案规格（供 T1–T4 直接实施、写测试与审查；2026-12-06 随 T1 复审裁决最小修订）
- **日期**：2026-12-06
- **上位依据**：
  - `docs/MASTER-PLAN.md`（F2.2、F2.5、F2.8、D19、D22、D23）
  - `docs/engineering/plans/2026-12-06-codex-windows-native-queue-phase1.md`（T1–T4 行为要求）
  - `docs/engineering/evidence/codex-desktop-uia-windows/2026-12-06-native-queue-desktop-a-to-a.md`（官方包 `26.1201.5006.0` + 同包 CLI `0.174.0-alpha.17` 实机证据）
  - `docs/engineering/decisions/2026-12-06-native-queue-t1-review-disposition.md`（T1 复审裁决与边界收口）
- **基线范围**：Windows 默认关闭的独立隔离候选，经真实配对并获本机批准的单一手机设备，向已打开且测前确认空闲的单一获准原线程 A 发送纯文本，并通过同代只读正式历史读回用户消息与对应回复。不修改 `docs/MASTER-PLAN.md`，不迁移既有路由动作。

---

## 1. 目标与不变量

### 1.1 目标
在默认关闭的 Windows 独立隔离候选下，新增独立路由 `desktop_native_queue`，通过当前运行中官方 Codex App 同安装包内的绝对路径 CLI 执行单次 `queue --thread <A> --message <text>`，复用配对门禁、共享动作账本与同代只读正式历史，在手机端 `/m` 原 A 卡上诚实呈现「已入队等待 → 在原线程观察到消息 → 已读到对应回复且回合完成 / 未知 / 未发送」全过程。

### 1.2 硬不变量
1. **独立路由且不冒充 IPC/UIA/AX**：新通道在 Rust、SQLite 与 HTTP 上均标记为 `desktop_native_queue`，绝不伪报 `desktop_ipc=connected`，绝不复用 UIA journal/follower/A_ONLY/W4 或 `router.rs` 的 IPC FIFO 队列。
   - **依据**：计划总纲与 T1/T2；`src-tauri/src/services/codex_desktop_ipc/types.rs:221-256` 对 `DesktopAx`/`DesktopUia` 独立路由先例。
2. **同实例 IPC 优先且旧动作不改派**：已证且当前可用的同实例 `DesktopIpc` 发送能力不得被本候选抢占；已登记动作永久保持原 `route`，不因资格更新而改派或跨通道迁移。
   - **依据**：计划「范围与 TDD 纪律」第 1 条及 T1 RED；宪法 D23。
3. **写前冻结、至多一次投递、未知只读核对**：同一合法 `actionId` 在并发 POST、丢回执重放、进程崩溃与重启恢复下，底层 CLI `queue` 最多执行 **1 次**；越过写前冻结线性化点（`might_have_submitted = 1`）后绝不自动重试或跨通道重发，只允许只读核对原动作。
   - **依据**：计划 T2 RED 断言表与 GREEN；宪法 D23。
4. **入队不等于送达，观测不等于协议级归因**：CLI 退出码 0 且返回队列 ID 仅证明受理（`queued_waiting`），绝不展示送达/回复/回合完成；仅凭原线程 A 同代际完整水位后的精确新增记录升级到 `observed_in_thread` 与 `replied_completed`，不伪称协议级 `Delivered`。
   - **依据**：计划 T2 GREEN/REFACTOR；实机证据「可继承与不可外推」。
5. **正文与敏感信息不落日志、正文不进账本**：用户正文、真实线程 ID、完整命令行、票据明文与凭据均不落日志；`codex_actions.queued_text` 在本通道恒为 `NULL`，仅存原文精确 SHA-256 `payload_hash`。
   - **依据**：计划「范围与 TDD 纪律」末条与 T2 GREEN；`src-tauri/src/database/schema.rs:282` 账本最小化先例。
6. **严禁 PATH 与 shell**：CLI 路径必须从当前运行中官方 MSIX 包根解析为同包绝对路径并经可编码的包/CLI 组合核验，经 argv 数组直接 `spawn`，禁止 `PATH`、shell、`--resume`、`--remote` 或修改用户正文。
   - **依据**：计划 T1 GREEN 与 T2 GREEN；`src-tauri/src/inject/headless/codex.rs:369`、`runner.rs:868-895` argv 数组先例。
7. **候选完全隔离**：独立 Tauri identifier、数据根、端口、Cookie 名、批准设备文件、环境变量白名单、Cargo feature 与回环自检目标；默认关闭，release 构建编译期拒绝候选特性；不得与 UIA 候选混开或借用旧 T6W1/UIA 报告代签。
   - **依据**：计划 T4；`src-tauri/src/candidate_guard.rs` 与 `src-tauri/src/remote/gate.rs:228-234` 隔离先例。

---

## 2. 数据模型与状态机

### 2.1 路由枚举与既有账本触点清单
- **Rust 枚举**（`src-tauri/src/services/codex_desktop_ipc/types.rs:221`）：
  ```rust
  pub enum ControlRoute {
      DesktopIpc,
      HeadlessCompat,
      DesktopAx,
      DesktopUia,
      DesktopNativeQueue, // serde snake_case => "desktop_native_queue"
      None,
  }
  ```
- **`codex_actions.state` 保持既有 6 态不变**：严格沿用 `queued | reserved | accepted | rejected | unknown | cancelled`（不新增 `pending` 或 `delivered`）；`Delivery` 枚举维持 `not_sent | accepted | rejected | unknown_delivery` 四档，原生队列细分阶段落独立表 `codex_native_queue_actions.phase`。
  - **依据**：`src-tauri/src/services/codex_desktop_ipc/types.rs:209` 与 `src-tauri/src/remote/codex_uia_send.rs:62-66` 先例。
- **`ControlRoute` 加值后的隐藏触点显式裁决（避免新 route 被旧恢复/fence 误处理）**：

| 代码位置 | 原语义 | 本期裁决（改 / 保持） | 依据与影响 |
| --- | --- | --- | --- |
| `database/dao/codex_actions.rs:72,85` | `route_to_str` / `route_from_str` | **必须改**：新增 `DesktopNativeQueue <-> "desktop_native_queue"` | 持久读写基础 |
| `database/dao/codex_actions.rs:502-505` | `recover_reserved_conn` 重启恢复 `reserved -> unknown` 并保屏障 | **必须改**：`route IN ('desktop_ax', 'desktop_uia', 'desktop_native_queue')`，并同步将 `codex_native_queue_actions.phase = 'about_to_spawn'` 收敛为 `'unknown'`（`nq_interrupted_in_flight`） | 崩溃重启后自动保守屏障且零重发 |
| `database/dao/codex_actions.rs:3281-3291` | `claim_write_right_conn` 跨通道未决屏障互斥 | **必须改**：`ax.route IN ('desktop_ax', 'desktop_uia', 'desktop_native_queue')` | 防止 IPC/AX 在原生队列未决时抢占写权 |
| `database/dao/codex_actions.rs:1211-1255` | `finish_conn` 通用落账与 AX/UIA 清屏障分支 | **必须改（防御守卫）**：拒绝 `row.route == ControlRoute::DesktopNativeQueue` 走通用 `finish_conn`（返回 `InvalidQuery`）；本通道只走专用 CAS 结算函数 `settle_native_queue_*_conn` | 防止 `queued_waiting`/`observed_in_thread` 被误清 `compat_outstanding` |
| `services/codex_control/queue.rs:484-485` | `register_signed` 写前查 `has_uia_fence_conn` | **必须改**：并联检查 `has_native_queue_fence_conn` | 防止 IPC 新发送绕过本通道未决屏障 |
| `database/dao/codex_actions.rs:364` | `mark_stale_reserved_unknown_conn`（IPC 15s 超龄清扫） | **保持仅 `route = 'desktop_ipc'`** | 本通道有独立 10s CLI 超时与启动恢复，不被 IPC 清扫器误杀 |
| `database/dao/codex_actions.rs:3008` | `TURN_BINDING_PREDICATE`（IPC 内存 Turn 绑定重建） | **保持仅 `route = 'desktop_ipc'`** | 原生队列不进入 IPC Turn 绑定表 |
| `database/dao/codex_actions.rs:3786`、`router.rs:3161/:3442` | IPC 批合并 reserve 与审批/FIFO 派发 | **保持仅 `route = 'desktop_ipc'`** | 原生队列不进 IPC FIFO 或批合并 |
| `database/dao/codex_actions.rs:1407/1436/1490`、`schema.rs:434` | UIA 票据表与 W4 用途事务 | **保持仅 `route = 'desktop_uia'`** | 不改旧表 `CHECK` 约束，不混用 UIA/W4 票据 |

### 2.2 新增 SQLite 表（`schema.rs` DDL + `migration.rs:78` 幂等块）
- **票据方案裁决**：新增独立持久化表 `codex_native_queue_ticket`（不采用无状态 HMAC，也不修改 `codex_uia_action_ticket` 的 `CHECK (route = 'desktop_uia')`）。
  - **权衡与依据**：需要跨重启强制单次注册与过期封印（`disposition` 原子状态机）及 `host_generation` 冻结校验，无状态签名无法防过期后迟到写入或跨重启去重；独立表避免污染 UIA/W4 语义（参照 `schema.rs:434-443`、`codex_uia_scope.rs:69` 先例）。

```sql
-- 1) 原生队列单次动作票据（明文 token 绝不落库，仅存域分离 SHA-256）
CREATE TABLE IF NOT EXISTS codex_native_queue_ticket (
    action_id        TEXT PRIMARY KEY,
    digest           TEXT NOT NULL UNIQUE,
    device_id        TEXT NOT NULL,
    thread_id        TEXT NOT NULL,
    host_id          TEXT NOT NULL,
    host_generation  TEXT NOT NULL,
    package_version  TEXT NOT NULL,
    cli_version      TEXT NOT NULL,
    route            TEXT NOT NULL CHECK (route = 'desktop_native_queue'),
    expires_at       INTEGER NOT NULL,
    disposition      TEXT CHECK (disposition IN ('registered', 'expired'))
);

-- 2) 原生队列动作持久事实（与 codex_actions 一对一，三读取入口共用同一投影源）
CREATE TABLE IF NOT EXISTS codex_native_queue_actions (
    action_id                TEXT PRIMARY KEY REFERENCES codex_actions(action_id) ON DELETE CASCADE,
    ticket_digest            TEXT NOT NULL,
    host_generation          TEXT NOT NULL,
    package_version          TEXT NOT NULL,
    cli_version              TEXT NOT NULL,
    cli_path_digest          TEXT NOT NULL,
    rollout_path_digest      TEXT NOT NULL,
    watermark_json           TEXT NOT NULL,
    phase                    TEXT NOT NULL CHECK (phase IN (
                                'about_to_spawn',
                                'not_sent',
                                'queued_waiting',
                                'observed_in_thread',
                                'replied_completed',
                                'unknown'
                             )),
    might_have_submitted     INTEGER NOT NULL CHECK (might_have_submitted IN (0, 1)),
    cli_queue_id             TEXT,
    cli_exit_code            INTEGER,
    observed_user_record_end INTEGER,
    observed_turn_id         TEXT,
    replied_record_end       INTEGER,
    reason_code              TEXT,
    created_at               INTEGER NOT NULL,
    updated_at               INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_codex_nq_actions_phase
    ON codex_native_queue_actions(phase, updated_at);
```

- **摘要域（全小写 64 字符 SHA-256 hex）**：
  - 票据哈希：`ticket_digest(token) = SHA256("tuvis/native-queue-ticket/v1\0" || token)`
  - 正文哈希：`payload_hash(raw_text) = SHA256(raw_text.as_bytes())`（与 `codex_desktop_uia_support::exact_text_hash` 逐字节一致）
  - 配对分区：`pairing_scope(device_id) = SHA256("tuvis/native-queue-pairing-scope/v1\0" || device_id)`
  - 宿主代际：内部原始串 `"{package_full_name}:{pid}:{create_time_100ns}"`；对前端下发不透明摘要 `hostGenerationDigest = SHA256("tuvis/native-queue-host-gen/v1\0" || raw)`（不暴露 PID）。

### 2.3 动作阶段枚举与状态机

Rust 枚举 `NativeQueuePhase`（`#[serde(rename_all = "snake_case")]`）：

| `phase` | `codex_actions.state` | `compat_outstanding` | `might_have_submitted` | HTTP `status` | 语义与草稿约束 |
| --- | --- | --- | --- | --- | --- |
| `about_to_spawn` | `reserved` | `1` | `1` | 重启恢复后转 `unknown` | 写前事务已冻结水位与写权，正在执行单次 CLI；崩溃重启必收敛为 `unknown`，严禁再 `spawn` |
| `not_sent` | `rejected` | `0` | `0` | `desktop_native_queue_not_sent` | 终态。发前拒绝或 OS 明确证明子进程从未启动；保留草稿 |
| `queued_waiting` | `accepted` | `1` | `1` | `desktop_native_queue_queued` | 非终态。CLI exit 0 且解析到有效队列 ID；**仅表示已入队等待**，绝不显示送达/回复，保留草稿 |
| `observed_in_thread` | `accepted` | `1` | `1` | `desktop_native_queue_observed` | 非终态。A 同代际水位后恰新增 1 条精确匹配用户消息，对应回复或 `task_complete` 尚未齐备；可按草稿版本门清提交稿 |
| `replied_completed` | `accepted` | `0` | `1` | `desktop_native_queue_replied` | 终态。同回合正式助手回复与 `task_complete` 已证；自动释放跨通道屏障 |
| `unknown` | `unknown` | `1` | `1` | `desktop_native_queue_unknown` | 保守终态（禁止自动升级或重发）。超时/非零退/缺队列 ID/落账失败/重启中断/换代截短改写/多条用户消息/回合关系不清；不清草稿，只读核对 |

**合法单调状态转移**：
```
[写前拒绝/过期封印] ──────────────────────────► not_sent（零 CLI）
about_to_spawn ──(OS 证未启动)──────────────► not_sent
about_to_spawn ──(exit 0 + 有效 queue_id)───► queued_waiting
about_to_spawn ──(超时/非0/缺id/重启/异常)──► unknown
queued_waiting ──(只读核对: 恰1条精确用户)──► observed_in_thread
queued_waiting ──(只读核对: 用户+回复+完成同批)► replied_completed
queued_waiting ──(只读核对: 异常/换代/多义)──► unknown
observed_in_thread ──(只读核对: 同回合回复+完成)► replied_completed
observed_in_thread ──(只读核对: 异常/换代/多义)► unknown
```

### 2.4 只读正式历史升级判据（扩展 `codex_desktop_uia_support.rs` 纯核）

复用 `FormalWatermark`（`file_identity`, `file_created`, `session_meta_id`, `file_len`, `record_count`, `prefix_sha256`）与双句柄复读校验，新增 `read_formal_turn_append(baseline: &FormalWatermark) -> Result<FormalTurnAppend, FormalAppendError>`（以及夹具入口 `read_formal_turn_append_fixture(path, baseline)` 供测试复用同一解析核，不改旧函数签名）。

- **前置代际与前缀核验**：
  - 仅读取 `baseline.session_meta_id`（批准线程 A）对应的唯一 rollout 文件，零越界读其他线程。
  - `file_identity` 或 `file_created` 变化、`file_len < baseline.file_len`、路径二次复核不一致 → `GenerationChanged` → 转 `unknown`（`nq_rollout_generation_changed`）。
  - 前 `baseline.file_len` 字节的 `record_count != baseline.record_count`、`SHA256 != baseline.prefix_sha256`、首行 `session_meta.id != A` 或出现重复 `session_meta` → `PrefixMismatch` → 转 `unknown`（`nq_rollout_prefix_mismatch`）。
  - 末尾存在未以 `\n` 结尾的半行（`complete == false`）→ `IncompleteTail` → **维持当前阶段不变**（正在写入，下次只读核对再读）。
- **追加段（`baseline.file_len..end`）事件归类**：
  - `UserMessage { record_end, digest: Option<[u8; 32]> }`：`response_item` + `message` + `role="user"` 且不以 `CODEX_TURN_ABORTED_MARKER` 开头；仅纯文本计算精确 `exact_text_hash`，非纯文本/空文本 `digest = None`（仍计为一条用户消息）。
  - `AbortedMarker`：`role="user"` 且以 `CODEX_TURN_ABORTED_MARKER` 开头，或 `event_msg` `type ∈ {"turn_aborted","task_failed","task_interrupted"}`。
  - `FormalAssistantReply { record_end }`：`response_item` + `message` + `role="assistant"` 且 `payload.phase != Some("commentary")` 且提取正文 trim 非空。
  - `TurnStarted { record_end, turn_id: Option<String> }`：`event_msg` + `payload.type == "task_started"`。
  - `TurnComplete { record_end, turn_id: Option<String> }`：`event_msg` + `payload.type == "task_complete"`。
  - 缺失/未知 `role` 或损坏 JSON 行 → `MalformedRecord` → 转 `unknown`（`nq_rollout_malformed`）。
- **升级规则**：
  1. **旧同文 / 他线程同文 / 追加段无用户消息**：`users.len() == 0` 且无异常事件 → 若宿主代际未变，维持 `queued_waiting`；若尚未观察到消息且宿主已换代 → 转 `unknown`（`nq_host_generation_changed`）。CLI 退出或队列项消失永不单独证明消费。
  2. **多条同文 / 额外用户消息 / 非匹配用户消息**：`users.len() > 1` 或 `users.len() == 1 && users[0].digest != Some(payload_hash)` → 转 `unknown`（`nq_ambiguous_user_messages`），不清草稿。
  3. **升级为 `observed_in_thread`**：无 `AbortedMarker`、`users.len() == 1`、`users[0].digest == Some(payload_hash)`，且尚不满足第 4 条回复完成条件。记录 `observed_user_record_end`。
  4. **升级为 `replied_completed`**：满足第 3 条（记用户位置 `u_end`），且：
     - `baseline` 与 `u_end` 之间无 `FormalAssistantReply` 或 `TurnComplete`（否则 `nq_turn_relation_unclear` → `unknown`）；
     - 追加段 `TurnStarted` 总数为 0 或 1（`>= 2` → `nq_turn_relation_unclear` → `unknown`）；
     - `u_end` 之后至少 1 条 `FormalAssistantReply`（位于 `TurnComplete` 之前）；
     - `u_end` 之后恰好 1 个 `TurnComplete`，且其后无新的 `TurnStarted`/`UserMessage`/`AbortedMarker`；
     - 若 `TurnStarted.turn_id` 与 `TurnComplete.turn_id` 均非空，必须逐字相等（不等 → `nq_turn_relation_unclear` → `unknown`）；
     - `probe.check_thread_idle(A) != Some(true)`（若明确仍 `inProgress`，暂留 `observed_in_thread` 等下一轮只读核对）。
  5. **三入口一致投影**：首次 POST、同 ID 重放 POST、授权 GET `/m/api/v1/codex/action` 共用同一 `project_native_queue_action(conn, row, nq_row)`；后两者在 `phase ∈ {'queued_waiting','observed_in_thread'}` 时先执行单次只读核对并在事务内单调推进 `phase`，再投影返回。
  - **依据**：计划 T2 RED 第 5–6 行与 REFACTOR；`monitor/codex_parser.rs:211-214`、`codex_desktop_uia_support.rs:791-914`。

---

## 3. 接口契约（含 JSON 示例）

全部复用既有 `/m/api/v1/*` 端点，不新增写端点或实时控制面，全部响应带 `Cache-Control: no-store`。

### 3.1 Gate 路由白名单、Cookie 与本机批准（`remote/gate.rs`）
- **独立 Cookie 名**（`gate.rs:228 device_cookie_name()`）：
  - 原生队列候选开启 → `"mam_nq_candidate_device"`
  - UIA 候选开启 → `"mam_uia_candidate_device"`（不变）
  - 普通模式 → `"mam_device"`（不变）
- **独立候选路由白名单**（`windows_native_queue_route_allowed`，对齐 `gate.rs:373`）：
  - `GET`：`/sessions`、`/host`、`/ui-config`、`/channel`、`/events`、`/session-messages`、`/session-send-info`、`/pair/status`、`/codex/action`、`/codex/adapt-status`、`/codex/thread`、`/codex/thread/messages`、`/codex/thread/events`（其中 `/codex/thread*` 与 `/codex/adapt-status` 的 `session_id`/`sessionId` 必须等于批准线程 A，否则 403）。
  - `POST`：仅 `/pair/pin`（放行换 Cookie，仍校验隔离根）与 `/session-send`。其余写端点（文件上传、审批、控制、归档等）一律 403。
- **待批准态**：`GET /m/api/v1/pair/status` 返回 `200 {"paired":true,"approved":false,"hostId":"local","candidateMode":"desktop_native_queue"}`；未批准设备访问其他业务路由由 `gate` 返回 `403 {"error":"nq_device_pending_approval","hostId":"local"}`。
- **双开互斥请求层拦截（T1 必修，T4 启动守卫前置叠加）**：当原生队列候选与任一 UIA 候选开关/作用域配置同时存在（`dual_candidate_conflict() == true`）时，`gate` 最前置（早于 `/pair/pin`、鉴权与 `touch_device`）对全部 `/m/api/v1/*` 统一返回 `503 Service Unavailable` + `Cache-Control: no-store` + `{"error":"nq_candidate_conflict","reasonCode":"nq_candidate_conflict"}`（整库零写、零 CLI，绝不退回单候选或普通模式）；各业务 handler 同步做纵深拒绝。
  - **依据**：`remote/gate.rs:228,264,373,426` 与 `remote/api.rs:841-865` 先例；T1 复审裁决 §2.5。

### 3.2 `GET /m/api/v1/session-send-info?session_id=<A>`（复用，`remote/api.rs:4106`）
只读申报资格并在全部通过时签发单次票据；**绝不**执行 CLI `queue` 或操作桌面。

- **合格响应（`200 OK`）**：
  ```json
  {
    "injectable": true,
    "route": "desktop_native_queue",
    "channels": ["desktop_native_queue"],
    "visibility": "after_refresh",
    "textOnly": true,
    "attachmentUploadOnly": false,
    "attachmentUnavailableReasonCode": "nq_text_only",
    "actionId": "3d8c0f3a-9c44-4d1c-9e4d-1e0b8f0a2c11",
    "actionTicket": "8f2a9c4b1e7d6034a5c8b2e1947f0d36",
    "ticketExpiresInMs": 120000,
    "pairingScope": "a1b2c3d4e5f60718293a4b5c6d7e8f90112233445566778899aabbccddeeff00",
    "hostId": "local",
    "hostGenerationDigest": "f0e1d2c3b4a5968778695a4b3c2d1e0f00112233445566778899aabbccddeeff"
  }
  ```
- **候选开启但不合格（`200 OK`，不签票、零写库）**：
  ```json
  {
    "injectable": false,
    "route": "desktop_native_queue",
    "reasonCode": "nq_thread_busy",
    "reason": "当前线程有活动回合，第一阶段仅在空闲时允许原生队列发送",
    "textOnly": true,
    "attachmentUploadOnly": false,
    "attachmentUnavailableReasonCode": "nq_text_only",
    "pairingScope": "a1b2c3d4e5f60718293a4b5c6d7e8f90112233445566778899aabbccddeeff00",
    "hostId": "local"
  }
  ```
- 同实例 IPC 已证可用时返回既有 `desktop_ipc` 资格，不抢占；候选关闭时保持普通路径行为不变。

### 3.3 `POST /m/api/v1/session-send`（复用，`remote/api.rs:3183`）
处理顺序精确接入 `remote/api.rs:3183`：
1. trim 与非空/长度（`MAX_SEND_CHARS`）校验（`400 bad_request`）→ `device_identity`（`403 forbidden`）；
2. **Windows 原生队列候选围栏**（对齐 `:3203-3240`）：
   - 若 `dual_candidate_conflict()` 为真 → `503 {"error":"nq_candidate_conflict","reasonCode":"nq_candidate_conflict"}`；
   - 非批准线程或 `instanceId.is_some()` → `403 forbidden`；
   - `codexRoute` 不在 `{"desktop_native_queue","desktop_ipc"}` → `409 {"error":"codex_send_route_changed","reasonCode":"codex_send_route_changed"}`；
   - 无论 `desktop_native_queue` 或 `desktop_ipc`，携带 `queueOnly=true`、`bypassPausedQueue=true`、`<image path="`、`<file path="` 一律 → `409 codex_send_route_changed`；
   - `codexRoute == "desktop_ipc"` 但携带 `actionTicket` 或 `actionId` 存在于 `codex_native_queue_ticket` → `409 codex_send_route_changed`；
3. 同 ID 既有 `desktop_native_queue` 动作只读重放（T2 接入，早于会话扫描与写锁）；
4. 会话查找：
   - `codexRoute == "desktop_native_queue"` → `codex_native_queue::session_send_native_queue`（复用共享完整资格评估 + 真实 `candidate_ipc_send_admission`）；
   - `codexRoute == "desktop_ipc"` → NQ 专用 `resolve_native_queue_ipc_key(&st, &session)`（非 `Codex` / 非 `App` / 解析键非 `(local, A)` 一律 `409 {"error":"codex_candidate_thread_mismatch","reasonCode":"codex_candidate_thread_mismatch","route":"desktop_ipc"}`）→ `candidate_ipc_send_admission(&st, &key)`（未证可用返 `409 codex_send_route_changed`）→ 仅核准后将 `Some(key)` 传入 `session_send_via_hub`（绝不向通用 hub 透传 `None` 任其重解析或登记旧队列动作）。

- **请求体（camelCase，沿用 `SessionSendReq`）**：
  ```json
  {
    "sessionId": "0196a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b",
    "text": "请回复本轮校验词",
    "actionId": "3d8c0f3a-9c44-4d1c-9e4d-1e0b8f0a2c11",
    "codexRoute": "desktop_native_queue",
    "actionTicket": "8f2a9c4b1e7d6034a5c8b2e1947f0d36"
  }
  ```
- **200 响应体（已入队等待示例；重放与 GET 完全同形）**：
  ```json
  {
    "status": "desktop_native_queue_queued",
    "route": "desktop_native_queue",
    "actionId": "3d8c0f3a-9c44-4d1c-9e4d-1e0b8f0a2c11",
    "phase": "queued_waiting",
    "state": "accepted",
    "reasonCode": "nq_queued_waiting",
    "cliQueueId": "qmsg_01JXYZ",
    "mightHaveSubmitted": true,
    "draftMayBeKept": true,
    "needsDesktopConfirmation": false,
    "position": null,
    "receipt": {
      "actionId": "3d8c0f3a-9c44-4d1c-9e4d-1e0b8f0a2c11",
      "delivery": "accepted",
      "route": "desktop_native_queue",
      "turnId": null,
      "envelopeId": "qmsg_01JXYZ",
      "reasonCode": "nq_queued_waiting"
    }
  }
  ```
- **200 响应体（已读到对应回复且回合完成示例）**：
  ```json
  {
    "status": "desktop_native_queue_replied",
    "route": "desktop_native_queue",
    "actionId": "3d8c0f3a-9c44-4d1c-9e4d-1e0b8f0a2c11",
    "phase": "replied_completed",
    "state": "accepted",
    "reasonCode": "nq_replied_completed",
    "cliQueueId": "qmsg_01JXYZ",
    "mightHaveSubmitted": true,
    "draftMayBeKept": false,
    "needsDesktopConfirmation": false,
    "position": null,
    "receipt": {
      "actionId": "3d8c0f3a-9c44-4d1c-9e4d-1e0b8f0a2c11",
      "delivery": "accepted",
      "route": "desktop_native_queue",
      "turnId": "turn_42",
      "envelopeId": "qmsg_01JXYZ",
      "reasonCode": "nq_replied_completed"
    }
  }
  ```
- **200 响应体（未知状态示例）**：
  ```json
  {
    "status": "desktop_native_queue_unknown",
    "route": "desktop_native_queue",
    "actionId": "3d8c0f3a-9c44-4d1c-9e4d-1e0b8f0a2c11",
    "phase": "unknown",
    "state": "unknown",
    "reasonCode": "nq_cli_timeout",
    "cliQueueId": null,
    "mightHaveSubmitted": true,
    "draftMayBeKept": true,
    "needsDesktopConfirmation": true,
    "position": null,
    "receipt": {
      "actionId": "3d8c0f3a-9c44-4d1c-9e4d-1e0b8f0a2c11",
      "delivery": "unknown_delivery",
      "route": "desktop_native_queue",
      "turnId": null,
      "envelopeId": null,
      "reasonCode": "nq_cli_timeout"
    }
  }
  ```

### 3.4 `GET /m/api/v1/codex/action`（复用，`remote/codex_ipc.rs:4459`，新增 `nq_thread_id`）
- **T1 必修通用查询收口**：
  - 未带 `nq_thread_id` 查询 `route='desktop_native_queue'` 行，在所有模式下一律 `404 no_action`（与 `codex_ipc.rs:4672` 对 UIA 隔离同构）；
  - NQ 候选开启时，携带 `uia_thread_id` 一律 `404 no_action`；通用按 `action_id` 查询仅允许返回本设备在批准线程 A 上的 `route='desktop_ipc'` 行，其余（他线程、非 IPC、不存在）一律同形 `404 no_action`（零写、不泄露存在性）。
- **T2 归属：按 ID 核对**：`GET /m/api/v1/codex/action?action_id=<id>&nq_thread_id=<A>[&action_ticket=<token>]`
  - 校验批准线程范围 → 核对 `codex_actions` 存在且 `device_id == caller`、`thread_id == A`、`kind == 'send'`、`route == 'desktop_native_queue'` → 任一不符一律返回同形 `404 {"error":"no_action"}`（零写、不泄露存在性、不建墓碑）。
  - 若动作行不存在但携带了属于本设备/本线程且已过期的原票：在单次 `IMMEDIATE` 事务内仅置原票 `disposition = 'expired'` 并返回 `200 desktop_native_queue_not_sent`（`reasonCode: "nq_ticket_expired"`）；错票/错设备/错线程零写返回 `404 no_action`。
  - 若行存在且 `phase ∈ {'queued_waiting','observed_in_thread'}`：先执行单次只读 rollout 核对并单调持久化推进，再由 `project_native_queue_action` 返回与 §3.3 同形 JSON。
- **T2 归属：未决动作发现**：`GET /m/api/v1/codex/action?nq_thread_id=<A>`（无 `action_id`），仅返回本设备在 A 上 `route='desktop_native_queue' AND compat_outstanding=1 AND barrier_force_released_at IS NULL` 的最新动作（先做单次只读核对），无则 `404 no_action`。

### 3.5 `GET /m/api/v1/session-messages`（复用）
保持现有参数与返回结构不变，候选作用域下仅放行批准线程 A，作为原 A 卡 DOM 展示正式用户消息与助手回复的唯一正文来源。NQ 候选开启时（T1 必修）拒绝 `instanceId` 与 `codex_saved_source=thread_history`（`403`），并强制按 `app_form=true` 路径读取，绝不因快照缺失或同 ID CLI 歧义回落读取 CLI 正文。

---

## 4. 资格事实集合、包/CLI 可编码判据与拒绝码表

### 4.1 「官方宿主与同包 CLI 组合已验」的可编码判据（零虚称未实现校验）
全仓当前**没有** PE `WinVerifyTrust` / Authenticode 实现（仅有 Windows Appx API 包身份校验与文件 SHA-256 钉定先例：`codex_desktop_uia_windows.rs:2025,2484-2553`、`transport/windows.rs:105`、`probe/desktop_contract.rs:191`、`codex_question_skip/windows.rs:103-105`）。本规格不声称未实现的签名校验，采用仓内已有原语构成完整可编码闭环：

1. **官方运行宿主唯一性与 MSIX 系统包身份**：
   - 在**单次**进程枚举快照内扫描全部 `ChatGPT.exe` 进程，沿快照父链（上限 8 跳、要求祖先启动时间 `<=` 子进程以防 PID 复用）排除 Electron/Chromium 子进程，显式区分 `0` 个（`nq_official_host_missing`）与多包根/多主进程歧义（显式 `host_ambiguous=true` → `nq_official_host_ambiguous`）；
   - 对唯一宿主 PID 仅调用 **1 次** `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)`，在**同一 `HANDLE`** 上依次调 `QueryFullProcessImageNameW`、`GetPackageFamilyName`（逐字匹配 `"OpenAI.Codex_2p2nqsd0c76g0"`）、`GetPackageFullName`（命中白名单 `"OpenAI.Codex_26.1201.5006.0_x64__2p2nqsd0c76g0"`）、`GetProcessTimes`（冻结 `HostGeneration = "{package_full_name}:{pid}:{create_time_100ns}"`），并确认 `WaitForSingleObject(handle, 0) == WAIT_TIMEOUT`（仍存活）；
   - 调 `GetPackagePathByFullName` 取得受系统托管的 `install_root`（`WindowsApps` 只读包目录），对宿主映像与 `install_root\app\ChatGPT.exe` 各自以 `FILE_FLAG_OPEN_REPARSE_POINT` 打开只读句柄，校验均无重解析点且 `GetFileInformationByHandle` 的 `(dwVolumeSerialNumber, nFileIndexHigh, nFileIndexLow)` 逐字相等（替代纯字符串路径比较）。
2. **同包绝对路径 CLI 与文件内容钉定**：
   - 沿用 `desktop_contract.rs:191 cli_path_in_bundle` 的新版布局，严格锁定 `install_root.join("app").join("resources").join("codex.exe")`（**不回退 `PATH`**）；
   - 对 `install_root`、`install_root\app`、`install_root\app\resources`、`install_root\app\resources\codex.exe` 共 4 段逐段 `symlink_metadata`，全部要求 `FILE_ATTRIBUTE_REPARSE_POINT == 0`（前三段为目录、末段为常规文件），并经打开句柄的 `GetFinalPathNameByHandleW` 核验最终路径位于 `install_root` 内；
   - **SHA-256 钉定（参照 `codex_question_skip/windows.rs:105 PINNED_ASAR_SHA256`）**：核对同包 `codex.exe` 文件字节 SHA-256 命中已实测版本表中的 `PINNED_NATIVE_QUEUE_CLI_SHA256`（按 `(package_full_name, file_identity, len, mtime)` 缓存）；不符即拒 `nq_cli_digest_mismatch`。冷计算窗口以 `.share_mode(FILE_SHARE_READ)`（禁写禁删）打开文件并保持句柄至两条声明探针 `spawn` 完成；缓存命中窗口及 T2 投递期不跨请求长持句柄，作为「官方 `WindowsApps` 只读 ACL + 每次复核 `(vol, index, len, mtime)` + 钉定 SHA-256 + 默认关闭」下的正式接受残余（详见裁决文档 §2.1）。
3. **版本与 `queue --help` 声明检查（按安装代际缓存）**：
   - 以 `(package_full_name, cli_file_identity, cli_len, cli_mtime)` 为缓存键，直接 argv 数组执行同包绝对路径 `codex.exe --version`（强制 `exit_code == 0` 且输出含 `"0.174.0-alpha.17"`）与 `codex.exe queue --help`（复用 `inject/headless/gate.rs:44 probe_argv`，强制 `exit_code == 0` 且输出含 `--thread` 与 `--message`）；
   - 两条探针均必须双管道（stdout + stderr，单路 64 KiB 上限）完整收到 EOF 且无 IO 错，进程等待与双管道收流共享**单一** 3s 硬截止（超时即 `kill + wait` 判失败，不叠加额外收流宽限）；
   - 生产宿主/CLI 探测必须在 `tokio::task::spawn_blocking` 中执行（禁止阻塞 tokio async worker）；仅在 `latest_turn_running(A) == Some(false)` 时读取完整 rollout，忙态/未知直接短路跳过；
   - **硬约束**：`queue --help` 仅为声明检查，任何不在 `(package_full_name, cli_version, cli_sha256)` 已实测白名单中的新版本，即使 `--help` 通过也必拒 `nq_package_cli_unverified`。

### 4.2 共享资格评估表（GET 与 POST 共用 `evaluate_native_queue_admission`）

| 顺序 | 资格检查项 | 生产只读来源 | 测试缝（`#[cfg(test)]` / `native-queue-e2e`） | 失败拒绝码 |
| --- | --- | --- | --- | --- |
| 1 | 候选开关、互斥与单线程作用域 | Windows debug + `TUVIS_CODEX_NATIVE_QUEUE_SEND=1` + 无 UIA 双开冲突 + `TUVIS_CODEX_NATIVE_QUEUE_THREAD=<单小写UUID>` | 进程环境锁 + 纯值构造器 | `nq_candidate_disabled` / `nq_candidate_conflict` (503) / `nq_scope_invalid` |
| 2 | 隔离数据根 | T1：独立 `TUVIS_HOME` 校验（无重解析点、不与日用根及 UIA 标记/批准文件重叠、批准文件经 `PRAGMA database_list` 绑定实际打开库）；T4 启动守卫追加 NQ 归属标记、全数据树递归扫描与不可变冻结 | 临时目录夹具 + 临时磁盘 SQLite | `nq_data_root_not_isolated` |
| 3 | Codex 资料根无非法覆盖 | `CODEX_HOME` 仅允许未设置或无重解析点且规范化精确等于 `%USERPROFILE%\.codex` | 显式环境夹具 | `nq_codex_home_override_forbidden` |
| 4 | 设备有效且获本机批准 | `pairing::device_valid` + `<root>/.tuvis/codex-native-queue-approved-device`（绑定当前库根） | 临时磁盘 SQLite + 批准文件 | `nq_device_pending_approval` (gate 403) / `nq_device_not_approved` |
| 5 | 线程白名单与 App 形态 | `session.agent_type == Codex && session.form == App && session.id == A`（早于宿主探测） | 合成 `Session` 列表 | `nq_thread_not_approved` / `nq_not_app_session` |
| 6 | 同实例 IPC 不得抢占 | `resolve_native_queue_ipc_key` + `candidate_ipc_send_admission(&st, &key)`（GET 与 POST 真实消费） | `FakeDispatch` / Mock IPC adapter projection | IPC 已证可用走 `desktop_ipc`；新鲜 busy/pending 报 `nq_ipc_preempted` |
| 7 | 官方宿主与同包 CLI | §4.1 单次枚举 + 单句柄 Appx 包身份 + 文件身份核验 + 同包 `codex.exe` 路径 | `NativeQueueHostProbe::probe_host()` | `nq_official_host_missing` / `nq_official_host_ambiguous` / `nq_cli_not_in_package` |
| 8 | 包/CLI 组合、摘要与声明 | §4.1 `PINNED_NATIVE_QUEUE_CLI_SHA256` + 白名单 `(26.1201.5006.0, 0.174.0-alpha.17)` + 严格 `exit 0` 缓存探针 | `NativeQueueHostProbe::probe_host()` | `nq_cli_digest_mismatch` / `nq_package_cli_unverified` / `nq_cli_queue_unsupported` |
| 9 | 线程空闲证明 | `codex_desktop_uia_support::latest_turn_running(A)` 必须为 `Some(false)`（不通过时跳过步骤 11） | `NativeQueueHostProbe::check_thread_idle()` | `nq_thread_busy` (`Some(true)`) / `nq_thread_idle_unproven` (`None`) |
| 10 | 跨通道未决屏障 | `codex_actions` 上 A 无 `compat_outstanding=1 AND barrier_force_released_at IS NULL` 且无 `state IN ('queued','reserved')` 行 | 临时磁盘 SQLite | `nq_action_unresolved` |
| 11 | 正式历史可读且完整 | `read_exact_formal_snapshot(A)` 存在、`complete==true`、`session_meta_id==A` | `NativeQueueHostProbe::read_formal_snapshot()` | `nq_formal_history_unavailable` |
| 12 | POST 专属：票据、代际与版本复核 | 单次 `IMMEDIATE` 事务读票/过期封印（区分 `registered` 与待用票，封印失败返 `503 nq_ticket_store_unavailable`）；复核 `host_generation`、`package_version`、`cli_version` 与实时逐字一致 | 可控时钟 + 合成宿主代际/版本 | `nq_ticket_invalid` / `nq_ticket_expired` / `nq_ticket_store_unavailable` (503) / `nq_host_generation_changed` / `nq_package_cli_unverified` |

- **依据**：计划 T1 RED/GREEN/REFACTOR；`remote/codex_uia_send.rs:2280-2308` 与 `remote/codex_ipc.rs:3434` 先例；T1 复审裁决 §2.1–§2.4。

---

## 5. 一次投递与恢复时序

### 5.1 CLI 调用契约（复用 `inject/headless/codex.rs` 形状，禁 PATH）
- **argv 数组（不经 shell，复用 `inject/headless/codex.rs:369` 形状与 `runner.rs:868-895` 直接 spawn）**：
  ```rust
  Command::new(&verified_cli_abs_path)
      .args(["queue", "--thread", thread_id, "--message", raw_text])
      .stdin(Stdio::null())
      .stdout(Stdio::piped())
      .stderr(Stdio::piped())
      .creation_flags(CREATE_NO_WINDOW) // 0x0800_0000
  ```
  - 严禁 `--resume`、`--remote`、`-c`、`-C`；严禁添加 `[mobile 花名]` 或测试标记改变用户正文。
- **队列回执解析**：直接复用 `inject::headless::codex::queued_message_id`（stdout/stderr 两路匹配 `Queued message <id>`，首非空 ASCII token，长度 `1..=128`）。
- **超时**：`NATIVE_QUEUE_CLI_TIMEOUT_MS = 10_000`（实测 ~219 ms）；超时后 `kill + wait`，记 `phase = 'unknown'`, `reason_code = "nq_cli_timeout"`，绝不重试。
- **日志脱敏**：stdout/stderr 原文、用户正文、真实线程 ID、完整 argv 与票据明文严禁写日志；仅记 `action_id` 摘要、退出码、耗时、`has_queue_id`。

### 5.2 线性化时序（单线程锁 + SQLite IMMEDIATE 事务）

```
POST /m/api/v1/session-send (codexRoute="desktop_native_queue", actionId, actionTicket, text)
  │
  ├─[1] 入口静态校验（空文/超长/批准线程/无附件标记/无 instanceId/无 queueOnly）──失败──► 400/403/409 (0 CLI)
  │
  ├─[2] 既有动作快速只读查重（按 actionId）：
  │     ├─ 存在且设备/线程/路由/ticket_digest/payload_hash 全匹配 ──► 单次只读核对并投影返回 (0 CLI)
  │     ├─ 存在但 payload_hash 不同 ──► 409 action_payload_conflict (0 CLI)
  │     └─ 存在但设备/线程/路由不符 ──► 403/404 零泄露拒绝 (0 CLI，不建墓碑)
  │
  ├─[3] 获取线程 A 进程内单飞写锁 (tokio::sync::Mutex)
  │     └─ 锁内复查步骤 [2]（并发双 POST 的后到者直接命中既有行，0 CLI）
  │
  ├─[4] 写前实时探测（不持 SQLite 事务）：
  │     └─ 探测官方宿主/CLI/SHA-256/版本、IPC 未抢占、check_thread_idle(A)==Some(false)、捕获完整 FormalWatermark
  │
  ├─[5] 写前冻结 SQLite IMMEDIATE 事务（线性化点，任一失败回滚 → 0 CLI）：
  │     ├─ 复核设备仍有效且仍获本机批准（早于提交的撤权 → 0 CLI）
  │     ├─ 复核 codex_native_queue_ticket 未过期、未消费、归属与 host_generation 一致
  │     │  └─ 仅过期且归属匹配：置 disposition='expired' 并提交，返回 200 not_sent (nq_ticket_expired)
  │     ├─ 复核 codex_actions 无未决屏障/活跃动作；复核 formal_watermark_stamp 未漂移
  │     ├─ 原子占领 codex_write_revoke (claim_write_right_conn)；失败/已撤销即回滚 (0 CLI)
  │     ├─ 更新 ticket.disposition = 'registered'
  │     ├─ 插入 codex_actions (state='reserved', route='desktop_native_queue', compat_outstanding=1, queued_text=NULL)
  │     └─ 插入 codex_native_queue_actions (phase='about_to_spawn', might_have_submitted=1, watermark_json, ...)
  │     ─── COMMIT（此后任何崩溃/断流均视为可能已提交，永不再 spawn）───
  │
  ├─[6] 执行唯一一次 CLI：executor.exec_queue(cli_path, A, raw_text, timeout=10s)
  │     （测试缝在此真实调用边界 AtomicUsize +1）
  │
  └─[7] 结案 SQLite IMMEDIATE 事务（CAS WHERE phase = 'about_to_spawn'）：
        ├─ SpawnNotStarted(code) ──► phase='not_sent', might_have_submitted=0, state='rejected', compat_outstanding=0
        ├─ Exited(0, Some(qid))  ──► phase='queued_waiting', cli_queue_id=qid, state='accepted', compat_outstanding=1
        ├─ 其余(超时/非0/缺id)   ──► phase='unknown', state='unknown', compat_outstanding=1
        └─ 结案事务自身失败      ──► 返回 200 unknown (nq_ledger_commit_failed)；磁盘留 about_to_spawn → 后续投影恒 unknown
```

### 5.3 重启恢复与撤销竞态
- **启动恢复**：`recover_reserved_conn`（§2.1）在开放 HTTP 监听前将所有 `phase = 'about_to_spawn'` 收敛为 `phase = 'unknown'`, `reason_code = 'nq_interrupted_in_flight'`, `codex_actions.state = 'unknown'`, `compat_outstanding = 1`；**严禁重新 `spawn` 任何 `might_have_submitted = 1` 的动作**。
- **撤销/锁冲突**：早于步骤 [5] 提交 → 0 次 CLI 调用，返回 `not_sent`；晚于步骤 [5] 提交 → 不承诺撤销上游，只允许后续只读核对原动作。
- **依据**：计划 T2 RED 第 3、4、7 行及 REFACTOR。

---

## 6. 前端阶段映射与边界判据（T3）

### 6.1 TypeScript 类型扩展
- `src/mobile/codexIpcApi.ts`：
  - `ControlRoute` 新增 `"desktop_native_queue"`。
  - `CodexActionView` 新增可选字段：`phase?: "about_to_spawn" | "not_sent" | "queued_waiting" | "observed_in_thread" | "replied_completed" | "unknown"`、`cliQueueId?: string | null`、`mightHaveSubmitted?: boolean`、`draftMayBeKept?: boolean`、`needsDesktopConfirmation?: boolean`。
  - `fetchCodexAction` 扩展参数支持 `nqThreadId?: string`（查询键 `nq_thread_id`）与 `actionTicket?: string`（复用 `action_ticket`）。
- `src/mobile/api.ts`：
  - `SendInfo.route` 新增 `"desktop_native_queue"`；`SendInfo` 新增可选 `hostGenerationDigest?: string`。
  - `SendResult` 新增判别变体：
    ```ts
    | {
        status:
          | "desktop_native_queue_queued"
          | "desktop_native_queue_observed"
          | "desktop_native_queue_replied"
          | "desktop_native_queue_not_sent"
          | "desktop_native_queue_unknown";
        route: "desktop_native_queue";
        actionId: string;
        phase:
          | "not_sent"
          | "queued_waiting"
          | "observed_in_thread"
          | "replied_completed"
          | "unknown";
        state: ActionState;
        reasonCode?: string | null;
        cliQueueId?: string | null;
        mightHaveSubmitted: boolean;
        draftMayBeKept: boolean;
        needsDesktopConfirmation: boolean;
        receipt: ActionReceipt | null;
      }
    ```

### 6.2 手机端阶段展示与行为矩阵

| 服务端 `status` (`phase`) | 页面展示文案口径（i18n） | 草稿清理规则 | 只读轮询与正式历史刷新 | 允许操作 |
| --- | --- | --- | --- | --- |
| `desktop_native_queue_queued` (`queued_waiting`) | **已入队，等待 Codex App 消费**（绝不出现送达/回复/完成） | **不清理**（防止后续换代/未知丢稿） | 有界只读轮询 `GET /codex/action`（步长 2s，上限 180s） | 仅「手动刷新状态」；禁重发 |
| `desktop_native_queue_observed` (`observed_in_thread`) | **已在原线程观察到你的消息，等待回复** | 仅当 `draftVersion === submittedDraftVersion` 且同动作/同卡/同配对宿主时清提交稿；已改新稿**绝不清** | 立即调 1 次 `fetchSessionMessages` 刷新 A 原卡 DOM；继续有界轮询 | 仅「手动刷新状态」；禁重发 |
| `desktop_native_queue_replied` (`replied_completed`) | **已读到对应正式回复，回合完成** | 同上（严格受草稿版本门保护） | 立即调 1 次 `fetchSessionMessages` 确保正式用户消息与助手回复在原 A 卡 DOM 可见；停轮询并释放恢复锚 | 刷新 `send-info` 领新票后可发下一条 |
| `desktop_native_queue_unknown` (`unknown`) | **发送结果未知，请在桌面端核对**（带 `reasonCode`） | **绝不清理** | 停自动轮询；提供「只读核对状态」（仅 GET，零 POST） | **严禁自动重试或普通重发** |
| `desktop_native_queue_not_sent` (`not_sent`) | **未发送（未触达队列）**（带 `reasonCode`） | **绝不清理** | 停轮询并清除本动作锚 | 刷新 `send-info` 领新票后可手动再发 |

### 6.3 断链、换卡、重配、迟到响应与能力裁切判据
1. **IPC 断链不误禁**：`MessageComposer.tsx` 将 `isNativeQueueRoute(sendInfo)` 加入 `directWriteRoute`（跳过 `codexDisconnected` 拦截与失效判定）；`SessionDetail.tsx` 与 `CodexAdaptSheet.tsx` 不显示「IPC 已连接」，不展示审批/问答/模型/权限/停止回合/队列插队控件。
2. **纯文本禁上传**：`sendInfo.textOnly === true` 复用 `MessageComposer.tsx:3145-3161` 禁用选文件、拖拽与粘贴图片上传，断言 0 次上传请求。
3. **一次点击恰一次 POST**：点击前持久化本地恢复锚（按 `(pairingScope, hostId, hostGenerationDigest, threadId)` 键控，存 `actionId`/`actionTicket`/`submittedDraftVersion`），点击即锁 `sending`；网络断流/超时转入未知恢复态，仅走 `GET /codex/action` 只读核对，绝不自动二次 POST。
4. **单调序与迟到响应**：阶段单调序 `not_sent(0) < queued_waiting(1) < observed_in_thread(2) < replied_completed(3)`，`unknown` 为保守终态；同一 `actionId` 的旧阶段迟到响应直接丢弃；已结算动作的迟到响应不得覆盖新动作或清掉新草稿。
5. **换卡 / 重配 / 刷新**：换卡立即 `abort()` 轮询并递增 `targetGenerationRef`，零串卡；刷新挂载后按 `nq_thread_id=A` 只读恢复；正式消息与回复一律取自 `fetchSessionMessages` 渲染的原 A 卡 DOM，不造本地乐观气泡，不以旧 IPC 投影充数。
- **依据**：计划 T3 RED/GREEN；`MessageComposer.tsx:1863,1904-1936,3145-3161` 先例。

---

## 7. 候选隔离规格（T4 `-NativeQueuePhase1`）

### 7.1 独立身份与配置清单（与既有 UIA 候选完全隔离）
在 `scripts/run-windows-uia-candidate.ps1` 中新增互斥开关 `-NativeQueuePhase1`（不改动未传该开关时的任何 UIA 逻辑与测试），配套独立配置 `scripts/tauri.windows-native-queue-candidate.conf.json`：

| 隔离项 | 固定值 |
| --- | --- |
| Tauri 覆盖配置 | `scripts/tauri.windows-native-queue-candidate.conf.json` |
| Bundle Identifier / Rust 常量 | `com.jarvis.tuvis.windows-native-queue-candidate` (`WINDOWS_NATIVE_QUEUE_IDENTIFIER`) |
| 专用 Cargo 目标目录 | `src-tauri/target/win-native-queue-candidate` |
| 专用冻结成品目录 | `src-tauri/target/win-native-queue-artifacts/<buildId>/` |
| 专用运行数据根 (`TUVIS_HOME`) | `src-tauri/target/win-native-queue-artifacts/runtime` |
| 归属标记文件 | `.tuvis-windows-native-queue-candidate-owner`（ASCII 内容 = 新 identifier） |
| 本机批准设备文件 | `<runtime>/.tuvis/codex-native-queue-approved-device` |
| 设备 Cookie 名 | `mam_nq_candidate_device` |
| 固定端口与环境变量 | `19430` / `TUVIS_WINDOWS_NATIVE_QUEUE_CANDIDATE_PORT`（拒 `0`, `9420`, `19420`） |
| 单实例互斥体 | `Global\com.jarvis.tuvis.windows-native-queue-candidate-startup` |
| 候选环境变量白名单（扩展 `candidate_guard.rs`） | `TUVIS_HOME`、`TUVIS_WINDOWS_NATIVE_QUEUE_CANDIDATE_PORT`、`TUVIS_CODEX_NATIVE_QUEUE_SEND=1`、`TUVIS_CODEX_NATIVE_QUEUE_THREAD=<单小写UUID>` |
| 候选 Cargo Features | `marker-helper,rust-embed/debug-embed,native-queue-phase1-candidate`（**不含** `uia-w4-candidate`/`uia-smoke`/`native-queue-e2e`） |
| 回环自检测试名 | `native_queue_candidate_loopback_assets_match_manifest`（`--features ...,candidate-selfcheck --test candidate_loopback_selfcheck`） |
| 独立 E2E 回环测试宿主 | `native_queue_candidate_e2e`（`--features native-queue-e2e`，仅回环，严禁入候选/发行构建） |
| 自检结论记录 | `checks/nq-phase1-<buildId>.json`（schema `tuvis.nq.phase1-check.v1`），输出 `NQ_PHASE1_READY=YES\|NO` 与 `NQ_PHASE1_REASON` |

### 7.2 启动守卫与放行纪律
- **编译期门禁**：`#[cfg(all(not(debug_assertions), feature = "native-queue-phase1-candidate"))] compile_error!(...)`。
- **进程最前置守卫**：`candidate_guard::verify_windows_native_queue_startup` 在任何日志、建库、扫描或监听前运行，校验 debug、identifier、端口与预留 `TcpListener`、互斥体、数据根非重解析点且不与日用 `~/.tuvis` 及 UIA 候选根重叠、归属标记匹配、且**未同时设置**任何 `TUVIS_CODEX_UIA_*` 环境变量（防双候选冲突）。
- **严禁代签**：`-CheckOnly` 与 T4 签收严格拒绝 `T6W1_READY`、旧 UIA 四帧/同源 profile 或旧分支浏览器报告；回环自检必须实际命中 `1 passed`（跳过或 `0 passed` 视为失败）。
- **依据**：计划 T4；`candidate_guard.rs:4-6,270-405` 与 `scripts/run-windows-uia-candidate.ps1:100-160` 先例。

---

## 8. 文件级计划、测试缝映射与 T1–T3 可验证通过条件

### 8.1 文件级变更计划
| 阶段 | 文件路径 | 职责边界 |
| --- | --- | --- |
| T1/T2 | `src-tauri/src/services/codex_desktop_ipc/types.rs` | `ControlRoute::DesktopNativeQueue` |
| T1/T2 | `src-tauri/src/database/schema.rs`、`src-tauri/src/database/migration.rs` | 新增 `codex_native_queue_ticket`、`codex_native_queue_actions` DDL 及幂等迁移 |
| T1/T2 | `src-tauri/src/database/dao/codex_actions.rs` | §2.1 触点修改（`:72/:85/:502/:1211/:3281`）、`has_native_queue_fence_conn`、票据与原生队列动作 DAO |
| T2 | `src-tauri/src/services/codex_control/queue.rs` | `:484` `register_signed` 纳入 `has_native_queue_fence_conn` |
| T2 | `src-tauri/src/services/codex_desktop_uia_support.rs` | 新增 `read_formal_turn_append` 与夹具入口 `read_formal_turn_append_fixture` |
| T1/T2 | `src-tauri/src/remote/codex_native_queue.rs`（新增） | 候选作用域、§4.1 宿主/包/CLI 校验、资格评估、票据签发、单次投递编排、只读核对投影、测试缝及 `codex_native_queue_admission`/`codex_native_queue_delivery` 测试组 |
| T1/T2 | `src-tauri/src/remote/{mod,gate,api,codex_ipc,server}.rs` | 注册模块、独立 Cookie/gate 白名单/待批准 403、`send-info`/`session-send`/`codex/action` 接线、启动恢复 |
| T3 | `src/mobile/{api,codexIpcApi}.ts` | `SendInfo.route`、`ControlRoute`、`SendResult`、`CodexActionView`、`fetchCodexAction` |
| T3 | `src/mobile/{MessageComposer,SessionDetail,CodexAdaptSheet}.tsx`、`src/i18n/locales/{zh,en}.json` | 四阶段 UI、有界只读轮询、草稿版本门、纯文本禁上传、IPC 断链不误禁、双语同步 |
| T3 | `tests/mobile/CodexNativeQueueFlow.test.tsx`（新增） | T3 可控顺序 DOM 测试 |
| T4 | `src-tauri/src/candidate_guard.rs`、`src-tauri/src/lib.rs`、`src-tauri/Cargo.toml` | 新 identifier、env 白名单、feature、启动守卫、`native_queue_candidate_e2e` bin |
| T4 | `src-tauri/src/bin/native_queue_candidate_e2e.rs`（新增）、`src-tauri/tests/candidate_loopback_selfcheck.rs` | 回环 E2E 宿主与新回环资产自检测试 |
| T4 | `scripts/tauri.windows-native-queue-candidate.conf.json`（新增）、`scripts/run-windows-uia-candidate.ps1` | `-NativeQueuePhase1` 独立构建/自检/启动模式 |

### 8.2 T1/T2 测试缝与夹具映射（零真实副作用）
参照 `src-tauri/src/remote/codex_uia_chain_tests.rs`、`src-tauri/tests/codex_control_remote.rs`、`src-tauri/tests/codex_ipc_remote.rs`：
- **T1 夹具（`codex_native_queue_admission`）**：真实 Axum `gate` + `api_router` + 临时磁盘文件 SQLite + 真实 `POST /pair/pin` 响应解析出的 `mam_nq_candidate_device` Cookie + 临时隔离根批准文件 + `FakeDispatch`/mock IPC projection（验证 IPC 不被抢占）+ `ScriptedNativeQueueHostProbe` + `RecordingNativeQueueCliExecutor`（进程 `PATH` 置空、底层调用计数断言为 `0`）。**严禁夹具手造票据，正例票据必须从真实 `GET /session-send-info` 返回体提取。**
- **T2 夹具（`codex_native_queue_delivery`）**：在 T1 真实链路基础上，使用可关闭重开的临时磁盘 SQLite（验证跨重启恢复）、可控时钟 `now_source`、真实临时磁盘 rollout 文件（走 `read_formal_turn_append_fixture` 同一生产解析核，不 mock 解析结论）、以及 `ScriptedNativeQueueCliExecutor`（在唯一 `exec_queue` 边界 `AtomicUsize + 1`，可注入 exit 0 + 队列 ID / 超时 / 非零退出 / 缺队列 ID / OS 未启动 / 写前撤权与结案 DB 失败故障点）。

### 8.3 可验证通过条件（供 `test-engineer` / `test-runner`）

- **零写口径（T1/T2/T4 通用）**：凡被 `gate` 拦截的请求（双开 `503`、未配对/错设备/待批准 `403`、越界路由 `403`）须满足**整库零写**（含 `remote_devices.last_seen_at` 不变）；已配对且已获本机批准的设备过闸后被业务 handler 拒绝时，`gate` 刷新该设备自身 `remote_devices.last_seen_at` 为唯一认证层基础设施例外，业务域四表（`codex_actions`/`codex_native_queue_actions`/`codex_native_queue_ticket`/`codex_write_revoke`）必须严格零写且 `cli_exec_count == 0`（合法过期封印仅允许置原票 `disposition='expired'`）。

**T1（`codex_native_queue_admission`）**：
1. 正例：获准设备经真实 `send-info` 取得绑定 A 的 `actionId`/`actionTicket`/`hostGenerationDigest`，声明 `route="desktop_native_queue"`、`textOnly=true`，`cli_exec_count == 0`。
2. 负例零写零越界：候选关、配置非法、双开冲突（`503 nq_candidate_conflict`）、待本机批准（403 `nq_device_pending_approval`）、错设备、错/未隔离数据根（含 UIA 标记/批准文件、重解析点或打开库与 `TUVIS_HOME` 失配）、非法 `CODEX_HOME`（非未设置且非 `%USERPROFILE%\.codex`）、非 App 或同 ID CLI 卡、错线程 B、宿主缺失/歧义/换代、CLI 不在官方包/SHA-256 不符/包与 CLI 组合未验、`queue --help` 缓存不能放行未验新组合、线程忙或空闲未证、未决屏障（含 `queued`/`reserved`）在场 → 全部无写资格、`cli_exec_count == 0`、无非 A 线程读取、读面（`/codex/action`、`session-messages`）零越界与零 CLI 回落。
3. 优先级与入口守卫：已证可用同实例 `DesktopIpc`（消费真实 adapter 投影）不被抢占；NQ 下 `desktop_ipc` 写入口经 `resolve_native_queue_ipc_key` 与 `candidate_ipc_send_admission` 守卫并传递核准键；已登记旧路由动作不被资格更新改派；不伪报 `desktop_ipc=connected`；POST 复核全量资格与票据版本、原子过期封印区分 `registered` 且不吞 DB 错误。

**T2（`codex_native_queue_delivery`）**：
1. 合法原票首次 POST 且 CLI 返回 exit 0 + 队列 ID、历史未变：`cli_exec_count == 1`，返回 `desktop_native_queue_queued`（非送达），SQLite 核对 `route='desktop_native_queue'`、完整 `watermark_json`、`cli_queue_id`、`compat_outstanding=1`。
2. 发前拒绝、错/过期票、正文变更、批准撤销或持久登记失败：`cli_exec_count == 0`；错设备/错线程的 POST/GET 零写且不创建原动作墓碑、不泄露存在性。
3. 同 ID 并发双 POST、首响应丢失后重放、关闭重开 SQLite 重启核对：`cli_exec_count <= 1`；错载荷同 ID 返回 `409 action_payload_conflict`；重启后 `about_to_spawn` 收敛为 `unknown` 且绝不重新 `spawn`。
4. 超时、非零退出、缺队列 ID、结案 DB 失败：`cli_exec_count == 1`，落 `unknown`，恢复只读、不跨通道重发；仅 OS 证明未启动才落 `not_sent`。
5. 同代际追加 1 条精确用户消息（回复较晚 / 同批到达 / 回合未结）：先 `desktop_native_queue_observed`，仅在同回合正式助手回复与 `task_complete` 齐备后升级 `desktop_native_queue_replied` 并清 `compat_outstanding=0`；全只读核对 0 次新增投递。
6. 旧同文、他线程同文、同回合关系不清、多条同文/额外用户消息、`turn_aborted`、rollout 换代/截短/前缀改写：不升级确认、不清草稿，落或保持 `unknown`；三入口（首 POST、同 ID 重放、授权 GET）投影逐字段一致。
7. 写前撤权/锁冲突：早于步骤 [5] 提交 → `0` 次 CLI；提交后 → 仅只读核对原动作，不承诺撤销上游。
8. 跨通道互不误伤：验证 `mark_stale_reserved_unknown_conn`、`TURN_BINDING_PREDICATE`、IPC 批合并均不触碰 `desktop_native_queue` 行，且 `claim_write_right_conn` / `register_signed` 尊重本通道未决屏障。

**T3（`tests/mobile/CodexNativeQueueFlow.test.tsx` + 既有 6 组移动端回归）**：
1. 从候选 `send-info` 夹具领原票后点击发送，网络 `POST /session-send` 恰 1 次且带原票与 `codexRoute="desktop_native_queue"`。
2. 阶段递进 DOM：`queued_waiting` 无送达/回复且保留草稿 → `observed_in_thread` 显示已观察并拉取正式历史 → `replied_completed` 在原 A 卡 DOM 渲染来自 `GET /session-messages` 的正式用户消息与助手回复（排除旧同文、旧 IPC 投影与本地乐观气泡）。
3. 换卡/重配/宿主换代/刷新/终态后迟到响应/发送后编辑新稿/未知恢复：旧动作不串卡、不清新稿、零额外 POST。
4. IPC 断链时不误禁、不显示 IPC 已连接；选文件/粘贴图片零上传；审批/问答/模型/权限/停止控件不出现。

---

## 9. 明确不做的范围（第一阶段）

- 不默认开启或放行 release 构建；不替代 `desktop_ipc` 或 macOS `desktop_ax`；不启用 UIA 或无头自动兜底。
- 不支持多设备批准、多测试线程或手机端自选非批准线程。
- 不支持附件/图片上传、审批、问答、切模型/权限、停止回合、忙时排队承诺、未打开线程唤醒、窗口置前或导航。
- 不宣称 CLI 退出码 0、队列项消失或无上游归因的观测为协议级 `Delivered`。
- 不修改 `docs/MASTER-PLAN.md`，不迁移既有 `desktop_uia`/`desktop_ipc`/`desktop_ax` 历史动作。

---

## 10. 风险清单与待确认项

1. **同包 `codex.exe` 精确 SHA-256（已在本机只读算定）**：针对已实测官方包 `OpenAI.Codex_26.1201.5006.0_x64__2p2nqsd0c76g0\app\resources\codex.exe`，2026-12-06 只读计算结果为 `c1ef067ded4f73a84d01bef762949b2003e0d69a12d08397b362b343c199d20a`（文件 377,861,936 字节），作为 `PINNED_NATIVE_QUEUE_CLI_SHA256` 常量（对齐 `codex_question_skip/windows.rs:105 PINNED_ASAR_SHA256`）；若未来升级 Codex 包版本，需另行实机核验后扩充白名单表。
2. **无运行时 PE Authenticode 验签的边界申报**：本阶段采用「受 Windows Store 托管的 `GetPackageFamilyName` + `GetPackageFullName` + `GetPackagePathByFullName` 官方安装根 + 同包 `codex.exe` 文件 SHA-256 钉定」防替换，暂不手写未验 `WinVerifyTrust` FFI，避免在 `--locked --offline` 下引入额外安全边界风险；后续若要放开任意未钉定小版本，再单独立项引入并实测 PE 签名校验。
3. **本机无并行发稿前提**：在缺乏上游协议级 `actionId -> turnId` 映射前，真机 T5 仍需用户确认 A 已加载、空闲且无本机并发发稿；一旦追加段出现额外用户消息即保守落 `unknown`。

---

## 11. 2026-12-12 普通 Windows debug 能力准入补遗

本节只**追加**普通 Windows debug（`pnpm tauri:dev`）形态的准入口径，**不改动**前文
任何条文。前文 §4.1.3（第 362–366 行精确版本白名单）与 §10.1（第 600–603 行钉定
SHA-256）继续**逐字约束 M1 候选**；显式专用 dev 仍沿用原准入路径（计划 R3）。

### 11.1 授权键：按能力逐项开放（R1）

普通形态的授权**不以**版本号或制品摘要为键。依据宪法 D22–D24 与用户裁决 R1
（「就像之前的 IPC 通道一样，它是以能力为单位逐项开放，只要能力通过，对应的形态
就通过」），普通形态使用下表六项能力；每项只在其证据齐备时放行，失败只关闭受影响
能力。

| 普通能力 | 证据与判定 | 失败影响 |
| --- | --- | --- |
| `official_host_cli` | 唯一真实 Windows Codex App，单句柄核存活、创建代际、Appx 包族（须逐字等于 `OpenAI.Codex_2p2nqsd0c76g0`）与安装根文件身份；从本次包全名查实际安装根，受控打开同包 `app/resources/codex.exe` 并从**同一持有句柄**取身份戳与流式摘要，排除重解析与替换。本项**不做** PE 代码签名（`WinVerifyTrust`）校验，字段名如实表达为「存活且 Appx 已核验」，不得虚称已验签 | 禁止执行不可信 CLI，独立 reader 能力仍按原来源判定 |
| `queue_argv` | 同包绝对路径，分别限时 3 秒读取 `--version` 与 `queue --help`。解析唯一 queue usage、两个必需值参数的类型、用途和必填性，不靠 `contains`。只允许已消费的 argv 形状 | 缺失、歧义或必填项变化限制新写入 |
| `queue_storage` | 认可 `.codex` 下只读检查 `queue_1.sqlite` 的已成功迁移与两张表结构，持有对象身份并复核一致快照 | 变化或不可证限制新写入，不能影响独立正文 |
| `formal_records` | 隔离 reader 能按白名单识别 `threads.source`、`session_meta.originator`、正式 state/history/rollout、用户记录、回合、回复及完成结构。当前卡另验来源及对象 | 只限制依赖该读契约的读写操作，不拿缓存替代当前卡绑定 |
| `idle_watermark` | 当前原线程已加载、typed Idle、完整冻结水位、无并行发稿及未决、写门和设置有效，POST 重新证明 | 运行条件按动作计算，Busy/NoEvidence 禁新写，正文不受忙闲门影响 |
| `enqueue_loaded_idle_text` | 高风险。上述写依赖齐备，另须同一契约指纹有有效的真实受理与原线程消费证据 | 未取证、失效或撤销只拒新写，不回落旧通道，不自动试发 |

**2026-12-13 返工注记（采集与执行边界）**　上表的宿主与 CLI 事实由普通形态的
**单趟采集**给出：每次请求先做廉价前置（进程快照 → 单句柄核宿主 → 包族 → 安装根 →
文件身份 → 受控打开 CLI 取身份戳），零 CLI 执行、零摘要；只有安装代际（包全名 + CLI
身份戳 + 规则代际）变化时才进入冷探针，`--version` 与 `queue --help` 各执行一次，
摘要只从持有句柄流式读取并在同句柄上复核身份戳，执行前再复核宿主未换。冷探针由
单飞锁串行、等待有界，失败后退避，迟到结果按代际丢弃；热命中下三项均为零次重复。
能力门批准的 CLI 对象（路径 + 身份戳 + 摘要）随快照冻结并贯穿到唯一执行边界：
冻结前复核不一致拒绝原票，冻结后复核不一致按未知收敛，两种情况都零执行。
存储契约按 `queue_1.sqlite` 的对象身份戳缓存，对象缺席即未证。

### 11.2 四档证据（按依赖合取）

1. **规则**：随代码交付的允许操作、形态与解析边界（`capability::CONTRACT_RULE_VERSION`）；
2. **观测**：本次只读观测证明的身份以及 argv、存储、正式记录契约；
3. **语义**：本地已审核的真实受理与消费证据（本地证据文件，见 11.4）；
4. **运行态**：当次运行事实证明当前卡、空闲、授权、水位与写门。

前两档**不能**替代第三档；任何静态档都不能替代第四档。缺哪一档只拒对应操作，
诊断给出首个实际失败项，未执行项不报失败。

### 11.3 指纹、自动重探与失效

- **探测缓存键**：当前包全名、宿主代际、CLI FileId/长度/mtime、制品摘要、规则代际
  以及相关库对象和 schema 变化信号。该键只决定**何时重探**，不参与授权。
  普通运行态启动、宿主出现或换代、文件替换、数据库契约变化以及首次需要能力时
  自动刷新；后台阻塞池单飞、有界超时、失败退避，重探期间旧结果不得授权新写，
  过期任务按代际丢弃。
- **语义复用键** `F = SHA-256("tuvis-ordinary-queue-contract/v1:" + 规范 JSON)`：
  输入只有三项规范化契约 `{argv, formal, storage}`（键排序、无空白、只许整数）。
  字段名排序、数组按语义定序，拒绝重复键与未知格式。分项摘要
  `argv_contract_hash` / `storage_contract_hash` / `formal_contract_hash` 为
  `SHA-256(规范 JSON 本体)`（**无**领域串）。取证端与运行端共用黄金向量
  （`70f8ef…4789`）。**版本、制品 SHA、安装位置、文件身份、线程、正文、水位、
  时间与行数均不进入 F。**
- **复用**：当前只读契约通过、F 相同、语义证据适用于同一操作和形态、未撤销且无
  反证时自动复用；**不因版本或摘要变化要求用户更新批准表**。A→A 探测证明的是
  同一 Windows 官方 App 的同包 CLI 操作，普通形态可消费此宿主操作证据；
  **不得**继承专用设备、线程批准、路由或远程端验收结论（R3）。
- **失效**：任一分项改变先重探；已知且支持的新 F 缺有效记录则待取证，不支持的结构
  须先补规则。证据损坏、撤销、明确受理格式或消费语义反证均限制对应写能力。
  未知回执只按原动作核对，不登记成功、不自动重探写入。升级前已签发的票仍绑定原
  宿主、原版本和对象，POST 发现换代拒绝该票；新资格可自动沿用同 F 证据。

### 11.4 可信登记、撤销与拒绝细码

- 选择**本机证据文件 + 离线登记脚本**（`scripts/register-ordinary-queue-evidence.mjs`）：
  可在 dev 未运行时登记，**无 HTTP 接口**、无 WebView/远程字段/环境路径写入通道，
  不迁移真实账本。
- 写入位置固定为 `%LOCALAPPDATA%\Tuvis\CodexOrdinaryNativeDev\evidence-v1.json`；
  只由可信本地入口创建，同目录临时文件 + rename **原子替换**，登记前校验格式、
  操作、三项契约与摘要、唯一尝试、同代际、退出码、回执、精确新增、回复、完成与
  归零事实，**拒绝任何不完整、冲突或失败记录**；不能从版本号、Markdown 结论或
  手写布尔开关生成批准。
- 只允许本地 `--revoke` 撤销，**旧报告不得覆盖撤销**。运行端只读校验，并在资格与
  临发时复核证据代际；损坏、缺失、撤销一律限制写能力。
- 信任边界为本机用户：文件摘要用于完整性检查，**不能**抵御同权限恶意篡改。
- 拒绝码：普通形态**保留**既有主码 `nq_package_cli_unverified`（不新增主码），
  写能力待取证只以诊断细码 `write_evidence_pending` 区分；其余诊断细码为
  `package_family_mismatch`、
  `cli_outside_package`、`argv_contract_missing`、`queue_storage_changed`、
  `formal_records_changed`、`write_evidence_pending`，另区分身份/签名异常、
  探测中（`probe_in_flight`）、探测不可用（`probe_unavailable`）、
  证据损坏（`evidence_corrupted`）与撤销（`evidence_revoked`）。
  **版本漂移本身不产生拒绝。**

### 11.5 与 M1 的不变项

`codex_native_queue.rs` 的 `PINNED_*` 钉值、`verified_cli`、`pin_matches`、
§4.1.3 与 §10.1 的精确白名单，以及专用 dev 的全部准入、票、抢占、审批与审计
**逐字不变**。普通形态只新增自己的策略模块
（`ordinary_dev_native_send/{capability,probe,evidence}.rs`），**不**调用先按旧包
早退的采集链再期待普通策略修正；普通许可不登记 M1 全局单例。
