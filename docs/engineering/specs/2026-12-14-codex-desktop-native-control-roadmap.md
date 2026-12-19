# Codex Desktop App 原生操控路线图与分支核心规格

- **文档状态**：定案规格（本分支 `feat/codex-desktop-macos-p1` 核心法案；后续开发与审查以此为准）
- **日期**：2026-12-14
- **上位依据**：[项目宪法 `docs/MASTER-PLAN.md`](../../MASTER-PLAN.md)（§0.2、F2.2、F2.5、F2.6、D22–D24、§5(c) 第 6 条）
- **承继与关联**：
  - 上游基线：PR #212（`feat(codex): macOS Desktop 原会话纯文本热修候选`，[macOS AX 留档规格](codex-desktop-macos-text-hotfix.md)）
  - 后续演进跟踪：GitHub Issue [#223](https://github.com/jarvislee90s-dot/tuvis/issues/223)（独立于 `#188` 四 CLI TUI 轨道）

---

## 1. 定位与总体通道策略

本规格专用于**向已经打开的官方 Codex Desktop App 原会话发送消息与读回回复**（Mac 与 Windows 双端统一）。在 2026 年 11 月中旬新版 Codex Desktop 收紧外部 IPC 管道后，本分支正式裁定以下通道优先级与弃用结论：

| 优先级 | 通道 | 适用平台 | 角色与规则 |
| --- | --- | --- | --- |
| 1（若可用） | `desktop_ipc` | macOS / Windows | 同实例、同线程且逐操作证据有效时仍优先，不抢占；未证或断链不假报连接 |
| 2（双端主力） | **`desktop_native_queue`**（同包 `codex queue --thread <id> --message <text>`） | **macOS + Windows 统一** | **本分支核心主通道**。零焦点干扰、无需系统辅助功能权限、按能力指纹 `F` 跨小版本自动复用 |
| 3（仅 Mac 应急） | `desktop_ax`（PR #212 留档） | 仅 macOS | 降级为**默认关闭**的应急备选；绝不因原生队列未知/故障自动回落（遵守 D23/D24） |
| **已废弃** | Windows UIA 发消息（`desktop_uia`） | Windows | **正式废弃**。因 Electron 前端高频更新导致控件树脆弱，不再作为 Windows 发消息路线 |

**共守红线（不可放宽）**：
1. 写前冻结、同线程单飞、至多一次投递；已可能提交、丢回执或结果未知时**只读核对，绝不自动重试或跨通道重发**（D23）。
2. `codex queue` 退出码 0 + 队列 ID 只证明「已入队受理（`queued_waiting`）」，不冒充送达或完成；仅凭隔离 reader 读取的同代际正式记录推进到 `observed_in_thread` → `replied_completed`。
3. 严禁 PATH 查找与 shell 拼接；必须使用当前运行中官方 Codex App 同安装包内的绝对路径 CLI，按 argv 数组直接 `spawn`。

---

## 2. 本分支必做三大核心能力（范围 (1)）

### 2.1 纯文本发送与正式历史读回
- **发送**：通过同包 `codex queue --thread <id> --message <text>` 投递纯文本；按能力清单（`official_host_cli` / `queue_argv` / `queue_storage` / `formal_records` / `idle_watermark` / `enqueue_loaded_idle_text`）逐项准入，版本号与制品 SHA-256 不作普通授权键。
- **读回**：通过隔离 reader 子进程读取正式历史（`thread_history_*.sqlite` + rollout，遵守 [静止 WAL 来源证明规格](2026-12-10-codex-native-wal-freshness-vs-provenance.md)）。
- **消息角色契约（强制）**：隔离 reader 产出的 `SessionMessage` 必须严格遵循 `remote/content.rs` 契约——`userMessage` 产出 `role="user", kind="user"`，`agentMessage` 产出 `role="assistant", kind="assistant"`（禁止输出 `kind="text"` 导致前端无法区分用户与助手气泡）。

### 2.2 路径型附件发送
- **存储复用**：直接复用 Tuvis 既有机制（`src-tauri/src/remote/attachments.rs`），上传文件落盘至 `<会话工作目录>/.tuvis-attachments/<session_id>/`，并自动维护 `.git/info/exclude` 避免污染用户 Git 状态。该目录天然位于 Codex 工作区沙箱可读范围内。
- **投递形态**：解除 `desktop_native_queue` 的 `textOnly` 围栏与 `<image path="...">` / `<file path="...">` 拦截，将本地路径引用随纯文本一起经 `codex queue` 投递；UI 如实标注「以本地路径引用发送（非 App 原生图片块）」。

### 2.3 忙时 Tuvis 本地队列（支持撤回、重编辑与暂停）
- **所有权裁决**：由于外部 `codex queue` CLI 无 `cancel / edit / list` 子命令且禁止外部直接改写 Codex 的 `queue_1.sqlite`，忙时发消息**不直接写入 `queue_1.sqlite`**，而是**留在 Tuvis 本地队列**（严格遵守宪法 F2.2 单一所有者纪律）。
- **远程端能力**：线程忙碌时，远程页面展示待发队列控件，支持**撤回、重新编辑、暂停派发**（不做插队/Steer）。
- **自动派发**：监听/轮询到目标线程恢复 typed `Idle`、无跨通道未决屏障且未暂停时，按 FIFO 取出队首，走同一套「冻结水位 → 单次 `codex queue` → 只读对账」链路派发；一经 claim 不可撤回、不可回投。

---

## 3. 两阶段施工与合并 `main` 节奏

为控制与 `main` 大规模前后端改造的合并冲突，本分支严格分两阶段推进：

### 阶段 A：收口 Windows 普通开发态纯文本 → 冻结基线 → 合入 `main`
1. **修完 Windows 普通 dev 遗留缺陷**：
   - 修复 [bound.rs](../../../src-tauri/src/remote/codex_native_queue_identity/bound.rs) `userMessage`/`agentMessage` 的 `kind` 字段（`"user"` / `"assistant"`）；
   - 按 [修复执行计划](../plans/2026-12-12-codex-ordinary-dev-native-send-repair.md) 完成身份链单趟采集与生产缓存、已批准 CLI 对象贯穿执行边界、证据文件多 `F`/单条撤销与安全边界、存储探测加固与契约形状对齐、对账单次绑定与 `NoEvidence` 禁结案、过期票全链路、摘要域前缀、Epoch 原子化、启动/恢复门与诊断投影收口。
2. **真机闭环验收**：
   - 全量串行隔离回归通过 + `pnpm tauri:dev` 启动加锁/清锁实跑通过；
   - 主会话执行唯一一次白名单取证（“设计FCN收益案例图解”）并通过 `scripts/register-ordinary-queue-evidence.mjs` 完成 `--verify-only` 与 `--register`；
   - 用户在场完成普通页面实发一条纯文本并读回验证（确认左右气泡正确区分、回复完整呈现）。
3. **清理与合入 `main`**：
   - 清理工作区临时目录（`.tmp-*` / `.rebuild` / `src-tauri/src-tauri`），按职责分批 `git commit` 冻结干净基线；
   - `git fetch` 并 `merge main` 进本分支，解冲突后复跑全量回归。

### 阶段 B：在最新干净基线上补齐 (1) 全部目标
1. **阶段 B-1（路径型附件）**：放开 `desktop_native_queue` 路径型附件上传与引用投递，补齐前后端回归测试。
2. **阶段 B-2（忙时 Tuvis 本地队列）**：打通忙时入本地队、远程撤回/重编辑/暂停控件、空闲自动 `codex queue` 派发与重启恢复测试。
3. **阶段 B-3（macOS 统一接入 `codex queue`）**：复用跨平台能力准入与对账核，适配 macOS 同包 `codex` 路径与身份核验；保留 `desktop_ipc` 优先、降级 `desktop_ax` 为默认关闭应急备选；完成 macOS 真机 `pnpm tauri:dev` 实发验收。

### 发版前必做关口（详见 Issue [#223](https://github.com/jarvislee90s-dot/tuvis/issues/223)）
- 当前 `codex queue` 与隔离 reader 代码仍锁定在 `debug_assertions` 且依赖离线登记脚本。双端 `pnpm tauri:dev` 验证通过并合回 `main` 后、打包正式版（`pnpm tauri build`）前，必须完成 Release 编译门迁出与随包内置已验证契约指纹 `F` 策略。

---

## 4. 外部 CLI 能力盘点定案（基于活体 `codex-cli 0.177.4`）

| CLI 子命令 | 实测能力 | 路线图处置 |
| --- | --- | --- |
| `codex queue --thread <THREAD> --message <TEXT>` | 向指定会话入队纯文本（支持 `--resume` 尝试唤醒本地 daemon）；**无** `list / cancel / edit / steer` | **本分支主通道**（`--resume` 留待未加载线程唤醒另评） |
| `codex archive / unarchive / delete --force <UUID>` | 归档、恢复、删除本地会话 | 归入 Issue [#223](https://github.com/jarvislee90s-dot/tuvis/issues/223) 后续评估 |
| `codex app-server`（`daemon / proxy / generate-ts / generate-json-schema`） | 双向 JSON-RPC（`stdio://` / `ws://` / `unix://`）全控协议 | 归入 Issue [#223](https://github.com/jarvislee90s-dot/tuvis/issues/223) 远期托管会话模式 |
| `codex remote-control`（`start / stop / pair`） | 官方实验性远程控制 daemon | 归入 Issue [#223](https://github.com/jarvislee90s-dot/tuvis/issues/223) 持续跟踪 |

---

## 5. 明确不在本分支范围的后续项（全部归入 Issue [#223](https://github.com/jarvislee90s-dot/tuvis/issues/223)）

1. **Release 正式版构建放行**：解除正式 `codex queue` 与隔离 reader 的 `debug_assertions` 限制 + 随包内置契约指纹 `F`。
2. **极窄 UI 辅助（下个分支）**：仅盯唯一 Stop 按钮（ARIA 语义定位，找不到即禁用不盲点），配合隔离 reader 展示待决提问卡（`request_user_input`）与 `plan`，实现「打断卡片 → 回到 Idle → 自然语言回复继续」逃生闭环（命令审批卡打断仅构成拒绝/改道，不冒充批准）。
3. **远期全控模式（调研存档）**：`codex app-server` 托管会话模式（借鉴 T3-code / HAPI，与「已打开官方 App 轻量队列」并存），覆盖流式输出、审批、问答、Steer、切模型/权限；及 `codex archive / unarchive / delete` 会话管理。

---

## 6. 本分支有效文档索引（后续 Agent 只读以下文档）

| 文档 | 职责 |
| --- | --- |
| **本文档**（`2026-12-14-codex-desktop-native-control-roadmap.md`） | 本分支最高路线图与总规格（核心法案） |
| [Codex Desktop macOS 原会话纯文本热修](codex-desktop-macos-text-hotfix.md) & [验收记录](../acceptance/codex-desktop-macos-text-hotfix.md) | PR #212 macOS `desktop_ax` 应急备选留档 |
| [Windows 官方 Codex App 原生队列接口契约](2026-12-06-codex-windows-native-queue-contract.md) | 底层数据表、状态机、HTTP 投影与 §11 普通能力准入明细 |
| [零长 WAL 来源与新鲜度规格](2026-12-10-codex-native-wal-freshness-vs-provenance.md) | 隔离 reader 静止 WAL 证明与读后复核契约 |
| [Windows 普通开发态修复执行计划](../plans/2026-12-12-codex-ordinary-dev-native-send-repair.md) | 阶段 A 当前返工与实发验收操作手册 |
| [原生队列 A→A 实机正证据](../evidence/codex-desktop-uia-windows/2026-12-06-native-queue-desktop-a-to-a.md) | `codex queue` 首次原线程 A→A 实机证据基线 |
