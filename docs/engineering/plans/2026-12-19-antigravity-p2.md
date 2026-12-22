# Antigravity P2 会话、三色灯与通知 Implementation Plan

> **For agentic workers:** 使用 `subagent-driven-development` 或 `executing-plans` 逐项执行。按仓库分工，主 Agent 实现，测试与审查由相应专项负责。勾选表示已取得该步证据。

**Goal:** 为 macOS 和 Windows 上的 Antigravity 2.x Desktop App 与 `agy` CLI 提供统一的双端会话发现、分卡聚合、组合三色灯状态判定、去重通知提醒与信号健康度面板（S01–S11）。

**Architecture:** 工具族继续使用 `antigravity`，通过 `ProcessForm::App` 与 `ProcessForm::Cli` 分流两端宿主。复用 `tuvis-hook-listener` 零输出观察器与 `~/.gemini/config/hooks.json` 独立命名合并机制采集生命周期事件，CLI 手开会话叠加官方 `statusLine` 观察通道；后端按「有效未决对象 → 活跃执行 → 已证实空闲 → 未知」组合判态并严格落实会话扫描预算 L1–L3；前端在统一通知层加入基于 `pendingObjectId` 的同色新对象提醒去重，并在未知态抑制完成提醒。

**Tech Stack:** Tauri 2、Rust、rusqlite、serde_json、sysinfo、React 19、TypeScript、Vitest。

**Spec & Evidence:** [接入总则 P2](../specs/2026-12-15-antigravity-integration.md#p2-会话与三色灯) · [S01–S11 功能矩阵](../evidence/antigravity/功能证据矩阵.md#p2-会话三色灯和通知) · [P0-B 双端证据摘录](../evidence/antigravity/2026-12-16-antigravity-p0b-双端证据摘录.md#b0713-状态) · [#225](https://github.com/jarvislee90s-dot/tuvis/issues/225)

---

## Global Constraints（硬约束与已知边界）

- **范围隔离**：仅交付 P2（进程发现、会话解析、双端分卡、三色灯组合判定、通知提醒与信号健康度），**不实现** P3 用量分账/TPS/额度与 P4 远程只读正文/写控制；不修改 `docs/MASTER-PLAN.md`。
- **扫描预算契约（AGENTS.md 强制要求）**：
  - **L1（零进程零解析）**：`processes.is_empty()` 早退；无活宿主时不扫描会话目录、不读摘要库、不批量上板历史卡；
  - **L2（`SessionFileScan` 内容缓存）**：文件解析拆分为「纯内容摘要（进缓存）+ 时间衰减/TTL（每轮现算）」；
  - **L3（24h 窗口预过滤）**：先 `stat` 文件 `mtime`，超窗且无缓存命中且无活进程回退需求时直接跳过，禁止“先全量解析、后按窗口丢弃”。
- **只观察不干预（S04）**：Hook 必须经 `tuvis-hook-listener` 写入 `~/.tuvis/events/`，**exit 0 且零 stdout / 零 stderr**，不返回任何权限决定。**默认不注册 `PreToolUse`（H3）**，直到同一权限模式下补齐“允许 / 自然确认 / 拒绝”三组正反例对照后才能单独放行。
- **已知平台/形态边界（禁止猜状态）**：
  - **App 计划待审与正常完成同形（S08 / M-B10）**：Mac App 待审 Proceed 时 `Stop` 亦为 `fullyIdle=true` / 摘要 `IDLE/0`，与正常完成不可区分；无法排除待审时标记 `status_uncertain = true`（或保留未知），**禁止发完成提醒**。
  - **Windows TUI 子任务并发（S09 / W-B13）**：主会话 `idle` 时若存在 `running` 子任务，保持主卡运行（黄灯）；缺失 `task_count` 不补零。
  - **CLI 过渡窗（S08）**：两端 CLI `Stop` 后可能延迟约 0.3–0.5 秒才进入 `reviewing` + `cycle_mode=plan`，先进入短暂待核对态而非固定硬超时，待核对窗内不立即报绿完成。
  - **不覆盖用户 `statusLine`（S11）**：仅在用户未配置自定义状态行、或已验证 `stack_with_default=true` 安全共存时启用；Mac 会剥离未知私有键，不得用自定义键标所有权；Windows 路径含空格/引号/中文的失败样本必须纳入安装自检。

---

## 模块落点与数据流

| 模块 | 职责 | 关键约束 |
| --- | --- | --- |
| `src-tauri/src/adapter/antigravity.rs` | App & CLI 独立进程发现、形态分流（`ProcessForm::App` / `ProcessForm::Cli`）、宿主代际提取、排除 Helper/更新器/短命管理命令 | `hook_supported()` 在 P2 启用；不把单 `lock` 文件或历史数据目录当活宿主 |
| `src-tauri/src/monitor/antigravity/` | 拆分为 `mod.rs`、`discovery.rs`（双根摘要库 `~/.gemini/antigravity/` 与 `~/.gemini/antigravity-cli/`）、`statusline.rs`（CLI 状态行读取）、`status.rs`（组合判态） | 同一逻辑会话按 `(form, generation, root_conversation_id)` 建卡；子任务归主卡 |
| `src-tauri/src/monitor/hook_listener.rs` & `hooks.rs` | 解析 Antigravity Hook JSON（`conversationId` / `rootConversationId` / `transcriptPath` / `terminationReason` / `fullyIdle` / `continuationActive` / `invocationNum` / `toolCall.id`），合并卸载 `~/.gemini/config/hooks.json` | 独立命名处理器防重复（避免 8→16 成倍事件）；卸载只删自有且内容匹配的处理器 |
| `src-tauri/src/session/model.rs` & `src/types/session.ts` | 新增可选字段 `pending_object_id`、`status_uncertain`、`status_reason`（serde camelCase、`skip_serializing_if`） | 向后兼容现有 8 工具载荷 |
| `src/hooks/useNotification.ts` | 接入 `pendingObjectId` 变化判断与 `statusUncertain` 抑制完成通知 | 红灯同 ID 5s 去重、同红灯不同 ID 各响一次；聚焦不清除待办；未知态零成功提醒 |
| `src/components/settings/SignalHealthSection.tsx` & `src/lib/agentBadge.tsx` | 展示 Antigravity Hook + CLI `statusLine` 健康状态及一键安装/卸载；卡片显式标明 `App` / `CLI` 形态 | 状态行不覆盖已有第三方配置 |

---

## 8 个 TDD 工作包

| 工作包 | 主责任 | 前置 |
| --- | --- | --- |
| 1 | 双端进程发现、宿主代际与扫描预算 L1–L3（S01、S02） | P1 完成 |
| 2 | Hook 观察器与 `~/.gemini/config/hooks.json` 幂等安装（S03、S04） | 1 |
| 3 | CLI `statusLine` 观察通道与安全共存（S11） | 1 |
| 4 | 双根摘要库、父子聚合与崩溃恢复（S01、S02、S09） | 1、2 |
| 5 | 组合三色灯判态引擎与 P0-B 反例回放（S05–S09） | 2、3、4 |
| 6 | 通知对象去重、未知态抑制与前端卡片集成（S10 / P2.3） | 5 |
| 7 | 设置页信号健康度接入与自检（S03、S11） | 2、3 |
| 8 | 双平台隔离真机验收与矩阵回填 | 6、7 |

---

### 任务 1　双端进程发现、宿主代际与扫描预算（S01、S02）

改 `src-tauri/src/adapter/antigravity.rs`、`src-tauri/src/adapter/mod.rs`。

- [ ] 写 `agy_p2_process_discovery`，使用合成进程快照覆盖：macOS/Windows 的 App 主进程、Helper/Renderer/Updater 子进程过滤、手开 `agy` TUI 进程、短命管理命令（`agy usage` / `agy plugin`）过滤、双端同目录并行识别为两张不同 `form` 进程。
- [ ] 运行 `cargo test --manifest-path src-tauri/Cargo.toml --lib agy_p2_process_discovery` 查红。
- [ ] 实现 `AntigravityAdapter::find_processes(&self, system: &System)`：
  - App 与 CLI 分别判定 `ProcessForm::App` / `ProcessForm::Cli`，提取进程 PID 与启动时间戳作为实例代际锚点；
  - 仅在有活宿主时继续会话解析（L1）；空进程直接返回 `Vec::new()`。
- [ ] 在 `adapter::session_scan_contract_tests` 纳入 `antigravity` 契约校验（空进程零文件解析 + `SessionFileScan` L2 复用 + 24h stat 预过滤 L3）。
- [ ] 重跑 `cargo test --manifest-path src-tauri/Cargo.toml --lib agy_p2_process_discovery` 与 `session_scan_contract_tests` 验证通过。

---

### 任务 2　Hook 观察器与 `hooks.json` 幂等管理（S03、S04）

改 `src-tauri/src/monitor/hook_listener.rs`、`src-tauri/src/monitor/hooks.rs`。

- [ ] 写 `agy_p2_hooks`，覆盖：
  - 首次合并写入 `~/.gemini/config/hooks.json` 仅注册 `SessionStart`、`PreInvocation`、`PostInvocation`、`Stop`（及可选 `PostToolUse`，**绝不注册 `PreToolUse`**）；
  - 重复调用安装函数不产生重复条目（防 8→16 成倍事件），保留用户原有及插件处理器；
  - 卸载仅移除本次安装的独立命名处理器且校验命令路径归属 `~/.tuvis/bin/tuvis-hook-listener`；
  - `tuvis-hook-listener` 解析 Antigravity payload 写入事件文件，保持 **exit 0 + 空 stdout + 空 stderr**。
- [ ] 运行 `cargo test --manifest-path src-tauri/Cargo.toml --lib agy_p2_hooks` 查红。
- [ ] 实现 `hooks.rs` 中 Antigravity Hook 注册/检测/卸载与 `hook_listener.rs` 字段抽取（`conversationId`、`rootConversationId`、`transcriptPath`、`terminationReason`、`fullyIdle`、`continuationActive`、`invocationNum`、`toolCall.id`、`stepIdx`、`executionNum`），不记录提示词、参数或结果正文。
- [ ] 重跑测试及 `tuvis-hook-listener` 零输出回归用例确认通过。

---

### 任务 3　CLI `statusLine` 观察通道与安全共存（S11）

新增 `src-tauri/src/monitor/antigravity/statusline.rs`，改 `src-tauri/src/monitor/hooks.rs`。

- [ ] 写 `agy_p2_statusline`，覆盖：
  - 无用户自定义状态行时启用并验证 `stack_with_default=true` 共存；
  - 存在用户自定义状态行时不覆盖用户原有配置，降级为只用 Hook + 摘要库；
  - 忽略启动空 `conversation_id` 帧；
  - 缺失 `task_count` 不补零；
  - Windows 路径含空格/引号/中文时自检拒绝不安全命令形态，防止注册后执行失败；
  - 长时间无新帧不作为进程退出依据。
- [ ] 运行 `cargo test --manifest-path src-tauri/Cargo.toml --lib agy_p2_statusline` 查红。
- [ ] 实现状态行观察器与 `~/.tuvis/events/ag-statusline-<session>.json` 原子写盘（复用 30s TTL 目录，带代际时间戳与防覆盖保护）。不依赖会被 Mac 宿主剥离的未知私有配置键。
- [ ] 重跑 `agy_p2_statusline` 验证通过。

---

### 任务 4　双根摘要库、父子聚合与崩溃恢复（S01、S02、S09）

新增 `src-tauri/src/monitor/antigravity/{mod.rs,discovery.rs}`。

- [ ] 写 `agy_p2_session_recovery`，覆盖：
  - `~/.gemini/antigravity/` 与 `~/.gemini/antigravity-cli/` 跨库出现相同 16 个历史会话时，按活宿主形态与代际关联，不批量上板历史条目、不把双端同目录合并成一张卡；
  - 子任务通过 `rootConversationId` 归并到主卡，`active_subagent_count` 如实反映子任务数；缺根 ID 的旧版本不按目录或时间猜父级；
  - 强杀宿主后缺失 `Stop`、摘要库仍残留 `idle` 时，进程退出立即撤下活动卡，且不产生完成通知。
- [ ] 运行 `cargo test --manifest-path src-tauri/Cargo.toml --lib agy_p2_session_recovery` 查红。
- [ ] 实现双根目录摘要读取（只读 SQLite / 轻量 transcript 头 + 24h stat 预过滤 + `SessionFileScan` L2 缓存），关联活宿主进程与同代 Hook/状态行事件。
- [ ] 重跑 `agy_p2_session_recovery` 验证通过。

---

### 任务 5　组合三色灯判态引擎与 P0-B 反例回放（S05–S09）

新增 `src-tauri/src/monitor/antigravity/status.rs`。

- [ ] 写 `agy_p2_status_replay`，逐条回放 P0-B 实证场景与反例：
  1. `SessionStart` → `PreInvocation` → `PostInvocation`（仅结束一次模型调用，保持黄灯不转绿）；
  2. 长静默工具（8–12s 无新事件、无未决对象）保持黄灯，静默超时只触发复查不直接判红/绿；
  3. Windows TUI 自然确认：`tool_use` + `tool_confirmation_pending=true` → 红灯，解除后恢复黄/绿；
  4. Mac/Win TUI `tool_use` 但无确认标志（含提问 266s）不凭单一 `tool_use` 猜问答类型，保留活动黄灯或保守提示；
  5. 两端 TUI 计划审核：`Stop` 后约 0.3–0.5s 出现 `reviewing` + `cycle_mode=plan` → 先进入待核对过渡态，命中 `reviewing` 判红，旧产物在场但普通完成时判绿；
  6. Windows TUI 主 `idle` + 子 `running`（`Stop(false)` → 子 `Stop(true)` → 主 `Stop(true)`）→ 子忙期间主卡保持黄灯，子主均停才转绿；
  7. App 计划待审与正常结束同形（`IDLE/0` + `fullyIdle=true`）→ 标记 `status_uncertain = true`，禁止发确定性完成状态；
  8. 强退后迟到旧 `Stop` / 跨代旧 Hook 重放 → 按实例代际与回合丢弃，不复活退出的卡、不覆盖新回合。
- [ ] 运行 `cargo test --manifest-path src-tauri/Cargo.toml --lib agy_p2_status_replay` 查红。
- [ ] 实现纯函数组合判态引擎（`有效未决对象 → 活跃执行 → 已证实空闲 → 未知`），输出 `(SessionStatus, pending_object_id, status_uncertain, status_reason)`，全程不依赖用量账本（关闭用量采集时仍正常判态）。
- [ ] 重跑 `agy_p2_status_replay` 验证全场景 0 误红、0 误绿。

---

### 任务 6　通知对象去重与前端看板集成（S10 / P2.3）

改 `src-tauri/src/session/model.rs`、`src/types/session.ts`、`src/hooks/useNotification.ts`、`src/lib/agentBadge.tsx`、`src/components/sessions/SessionCard.tsx`。

- [ ] 写 Vitest 用例 `tests/notification/antigravityNotify.test.tsx`，覆盖 P2.3 全部 6 组回放场景：
  1. 同一 `pendingObjectId` 重复上报、用户聚焦桌面窗口后未答 → 红灯仅提醒一次，聚焦不清除待办；
  2. A 审批解决后立即出现不同 `pendingObjectId` 的 B（灯色仍红未变）→ B 必须重新提醒一次；
  3. 长编译零 Token 无未决对象 → 黄灯，审批提醒 0 次；
  4. 主待答、子任务停止 → 保持主卡红灯，不触发主卡完成通知；
  5. `Stop` 后自动续跑再正式空闲 → 续跑期零完成通知，稳定 3s 转绿后按节流规则至多提醒一次；
  6. `statusUncertain = true`（如 Mac App 无法排除计划待审）→ 禁止触发完成声音/系统通知。
- [ ] 运行 `pnpm exec vitest run tests/notification/antigravityNotify.test.tsx` 查红。
- [ ] 扩展 `Session` / `SessionCard` 与 `useNotification.ts`（保留原有 3s 绿灯稳定窗、5s 同对象去重、60s 同方向节流与涉红豁免）。
- [ ] 重跑前端通知与会话卡回归测试，执行 `pnpm check`。

---

### 任务 7　设置页信号健康度接入（S03、S11）

改 `src-tauri/src/commands/settings.rs`、`src/components/settings/SignalHealthSection.tsx`、`src/i18n/locales/{zh,en}.json`。

- [ ] 写 Rust 测试 `agy_p2_signal_health` 与 Vitest 测试 `tests/settings/SignalHealthSection.test.tsx`（含 Antigravity 项），验证 Hook 与 CLI statusLine 健康状态分项显示、缺失/损坏/非托管第三方配置如实区分且不强行覆盖。
- [ ] 接入 `hook_signal_health` 与安装/修复命令。
- [ ] 重跑 Rust 与前端测试，执行 `pnpm check:i18n`。

---

### 任务 8　双平台隔离真机验收与矩阵回填

- [ ] 执行全量回归：`cargo test --manifest-path src-tauri/Cargo.toml --lib`、`pnpm test`、`pnpm check`、`cargo check --manifest-path src-tauri/Cargo.toml --lib --target x86_64-pc-windows-gnu --features marker-helper`。
- [ ] 在隔离测试根对 macOS 与 Windows 分别执行真机实测（App 2.x + 手开 `agy` TUI + 真实子任务 + 计划审核 + 连续审批 + 强杀重启），记录状态跃迁延迟、误红/漏红/误绿计数。
- [ ] 按实测事实更新 `docs/engineering/evidence/antigravity/功能证据矩阵.md`（S01–S11）；若在特定权限模式下补齐了 `PreToolUse`（H3）三组正反例对照或 Mac CLI 自然审批样本，另行提交扩权评审记录后再放开对应项；经授权后勾选 `#225` P2 完成项。
