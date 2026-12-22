# Codex Desktop 原生操控收官实施计划（Task 9 收尾 / Task 10 macOS 原生队列 / Task 11 极窄 Stop 与逃生闭环）

- **日期**：2026-12-19
- **状态**：待用户审阅确认（确认后按 Batch 1–4 批量实施）
- **适用分支**：`feat/codex-desktop-macos-p1`（PR #212 收官）
- **上位依据与承继关系**：
  - 项目宪法：`docs/MASTER-PLAN.md`（不得未经用户明确同意修改）
  - 路线图规格：`docs/engineering/specs/2026-12-14-codex-desktop-native-control-roadmap.md`
  - 前置计划：`docs/engineering/plans/2026-12-14-codex-desktop-native-control-plan.md`（Task 1–9 主体已完成并合入当前分支，最新基线 `60d2ce7b`）
  - 关联 Issue：
    - `#226`（Task 9 收尾 + Task 10）
    - `#223 §二`（将「极窄 UI 辅助：Stop 终止回合 + 待决提问/计划卡只读展示 + 自然语言逃生闭环」提前编号为 **Task 11** 纳入本轮一并完成）
  - **明确不在本计划范围的项**：
    1. Release 正式版 `debug_assertions` 解除与随包内置指纹 `F`（留归 Issue `#223 §一`，合入 `main` 后发版前闭环）；
    2. `codex app-server` 托管模式与 `archive` / `unarchive` / `delete`（留归 Issue `#223 §三`）；
    3. Codex 子 Agent 详情正文补接（Issue `#226` 第 3 项，与本链路解耦，如用户需要可另作轻量独立 commit）。

---

## 1. 实机前置事实与全局红线

### 1.1 macOS 实机取证事实（2026-12-19 本机实测，实施必读）

1. **宿主安装包路径已变更为 `/Applications/ChatGPT.app`**（旧版可能是 `/Applications/Codex.app`），**严禁硬编码 `Codex.app` 目录名**。
2. **唯一权威官方身份**：
   - `CFBundleIdentifier` = `com.openai.codex`
   - 代码签名 `Authority = Developer ID Application: OpenAI OpCo, LLC (2DC432GLL2)`，`TeamIdentifier = 2DC432GLL2`
   - 实测版本：`26.1215.22330`（build `43690`），主进程 `/Applications/ChatGPT.app/Contents/MacOS/ChatGPT`。
3. **关键实机坑点（同包存在两处 `codex`）**：
   - `Contents/Resources/codex-cli/bin/codex` 是 **328B POSIX shell script**（绝对不能作为原生发送的直接 `spawn` 目标，违背无 shell 原则且无法做原生 Mach-O 身份核验）；
   - `Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex` 才是 **298MB 签名 Mach-O arm64 真二进制**（实测 `codex-cli 0.179.0-alpha.5.1`，`codex queue --help` 参数与 Windows 完全一致：`--thread <THREAD> --message <TEXT>`）。
4. **正式存储文件全在场**：
   - `~/.codex/queue_1.sqlite`
   - `~/.codex/thread_history_1.sqlite`
   - `~/.codex/state_5.sqlite`
   - `~/.codex/logs_2.sqlite`
   - `~/Library/Application Support/Codex/`

### 1.2 全局红线（所有 Batch 共同遵守）

1. **零 shell / 零 PATH**：同包 CLI 仅允许绝对路径 + argv 数组直接 `spawn`。
2. **至多一次投递与防重复（D23）**：写前冻结、单飞互斥；动作已可能提交、丢回执或结果未知时仅只读核对，绝不自动重试或跨通道重发。
3. **零自动回落（D23/D24）**：`desktop_native_queue` 评估失败/未知时诚实拒接，**绝不**自动回落 `desktop_ax`。
4. **Stop 极窄边界**：绝不触碰输入框、绝不点审批的 Allow/Approve 或提问的选项/Submit、绝不冒充批准或作答；点击仅算已触发，必须落盘核验 `<turn_aborted>` + `BusyState::Idle` 才算逃生成功。
5. **保持 `scripts/check-error-codes.mjs` 约束**：编译期 `compile_error!` 与内部错误码遵守仓库既有英文惯例，上屏文案走双语 i18n。
6. **Windows 既有行为零回归**：普通 Windows dev 启动链路与测试套件不得破坏。

---

## 2. 批量施工总览与依赖流水线（Batch 1 → Batch 4）

> 严格按顺序逐批施工，每一批门禁全部绿灯后才进入下一批。

| 批次 | 对应任务 | 核心交付 | 预期 Commit 拆分 | 阶段门禁 |
| --- | --- | --- | --- | --- |
| **Batch 1** | **Task 9 收尾** | `CodexActionView.route` 序列化、`queue_prioritize` 后端拒接 `DesktopNativeQueue`、前端 `ControlRoute` 对齐与 `armedRow` 防御 | 1 Commit | Rust `types` / `codex_ipc_remote` + Vitest 队列单测 + `tsc --noEmit` 全绿 |
| **Batch 2** | **Task 10 底层跨平台抽取** | Cargo feature 门控重构、`codex_native_queue_reader` POSIX 进程层、`codex_native_queue_identity` POSIX SQLite VFS、`ordinary_dev_native_send` 跨平台策略 + `codex_native_queue_macos.rs` | 3 Commits | macOS `cargo check` / `--lib` / `native_queue_reader_process` 全绿 + Windows 交叉/对照门禁不破 |
| **Batch 3** | **Task 10 macOS 接线与工具脚本** | `api.rs` / `codex_ipc.rs` / `lib.rs` / `remote/mod.rs` / `server.rs` 三级选路与启动装配、`dev-preflight.mjs` / `register-ordinary-queue-evidence.mjs` macOS 适配、macOS 真机取证与实发验收 | 2 Commits | Node 脚本单测 + macOS `pnpm tauri:dev` 白名单取证、纯文本/路径附件/忙时队列实发通过 |
| **Batch 4** | **Task 11 极窄 Stop 与逃生闭环** | 隔离 reader / SQLite 只读计划卡与待决提问卡投影 → 双端极窄 Stop 查找器与后端编排路由 → 前端只读卡片 + Stop 逃生闭环 UI + 双语文案 + 实机验收 | 3 Commits | Rust + Vitest + `pnpm check` + `pnpm check:i18n` + macOS 真机 Stop 逃生闭环通过 |

---

## 3. Task 9 收尾详细设计（Batch 1）

### 3.1 后端 `CodexActionView` 补齐 `route`
- `src-tauri/src/services/codex_desktop_ipc/types.rs:483-504`：
  - 在 `CodexActionView` 新增：
    ```rust
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<ControlRoute>,
    ```
    （`ControlRoute` 未 derive `Default`，使用 `Option<ControlRoute>` 保持旧 JSON 夹具反序列化兼容）。
  - 同步更新 `src-tauri/src/services/codex_desktop_ipc/types.rs:1523-1530` 单测 `wire_names_are_stable` 的字面量夹具。
- `src-tauri/src/services/codex_control/queue.rs:2764-2788`：
  - `view_of` 中填入 `route: Some(row.route)`（`ActionRow.route` 已在 `src-tauri/src/database/dao/codex_actions.rs:125,173-175` 就绪，无需改动表结构或 SQL）。
  - `list_queued`（`queue.rs:1804-1807`）使用结构体更新语法 `..view`，自动继承 `view_of` 产出的 `route`。
  - 既有 HTTP 入口（`codex_ipc.rs` 中的 `action_status`、`queue_view`、`queue_retract`、`queue_force_continue`、`queue_prioritize`）透传 `view_of` / `list_queued` 结果，自动生效。

### 3.2 后端纵深防御：`queue_prioritize` 显式拒接 `DesktopNativeQueue`
- `src-tauri/src/remote/codex_ipc.rs:7574-7599`：
  - 在 `queue_prioritize` 检查 `view.route == Some(ControlRoute::DesktopNativeQueue)` 时，显式返回 `409`（原因码 `prioritize_unsupported_for_native_queue`），防止绕过前端直接 `POST /codex/queue/prioritize` 触发 IPC 插队意图。

### 3.3 前端类型与二次确认纵深对齐
- `src/mobile/codexIpcApi.ts:33-34`：
  - `ControlRoute` 补全 `"desktop_ax" | "desktop_uia"`，与 Rust `types.rs:387-433` 严格一致（`CodexActionView.route?: ControlRoute` 已在 `:177-178` 声明）。
- `src/mobile/CodexQueuePanel.tsx:1338-1341`：
  - 二次确认条 `armedRow` 补充 `!isNativeQueueAction(a)` 防御，避免刷新带回 `route="desktop_native_queue"` 时残留优先确认条；
  - 保留 `SessionDetail.tsx:4121-4125` 的 `nativeQueueMode` 兜底与 `isNativeQueueAction(a)` 双重对齐。

### 3.4 Batch 1 验收测试
- Rust：
  - `cargo test --manifest-path src-tauri/Cargo.toml --lib codex_desktop_ipc::types::tests::wire_names_are_stable`
  - `cargo test --manifest-path src-tauri/Cargo.toml --test codex_ipc_remote`（新增/补测 `queue_view` 返回 `route` 及 `queue_prioritize` 拒接 `DesktopNativeQueue`）
- 前端：
  - `pnpm exec vitest run tests/mobile/CodexQueuePanel.test.tsx tests/mobile/CodexNativeQueueFlow.test.tsx tests/mobile/codexIpcApi.test.tsx`
  - `pnpm exec tsc --noEmit`

---

## 4. Task 10 详细设计——macOS 统一接入 `codex queue` 主通道（Batch 2 & Batch 3）

### 4.1 编译特性门控重构（Batch 2）
- `src-tauri/Cargo.toml:94-101`：
  - 新增跨平台普通 dev 原生内核特性：
    - `codex-native-queue-core = []`
    - `codex-ordinary-native-dev = ["codex-native-queue-core"]`
  - 保留现有 Windows 特性作为向后兼容超集，确保 Windows 既有脚本与测试命令零破坏：
    - `windows-codex-native-core = ["windows-codex-dev-policy", "codex-native-queue-core"]`
    - `windows-codex-ordinary-native-dev = ["windows-codex-native-core", "codex-ordinary-native-dev"]`
  - 专用 M2 路由特性 `windows-codex-dev-policy` / `windows-codex-dev-scope` / `windows-codex-native-dev` 维持 Windows debug only 约束不变。
- `src-tauri/src/remote/mod.rs:45-142`：
  - 将 `codex_native_queue` / `codex_native_queue_identity` / `codex_native_queue_delivery` / `codex_native_queue_reader` / `ordinary_dev_native_send` 的门控收敛为跨平台谓词：`all(any(windows, target_os = "macos"), debug_assertions, any(..., feature = "codex-native-queue-core", feature = "codex-ordinary-native-dev", ...))`。
  - 为 `codex-native-queue-core` 与 `codex-ordinary-native-dev` 增加 `#[cfg(all(feature = "...", not(all(any(windows, target_os = "macos"), debug_assertions))))] compile_error!(...)`（英文诊断，守住 Issue `#223 §一` Release 关口纪律）。
  - `windows_codex_dev_runtime`（`remote/mod.rs:222-223`）保持 Windows-only。
- `src-tauri/src/main.rs:9-49`：
  - 首分支 `--tuvis-nq-reader-v1` 分派与反向 fail-closed 门同步扩展到 `any(windows, target_os = "macos")` + `debug_assertions` + `codex-native-queue-core` / `codex-ordinary-native-dev`。

### 4.2 隔离读者 `codex_native_queue_reader` 跨平台 POSIX 传输层（Batch 2）
- `src-tauri/src/remote/codex_native_queue_reader/protocol.rs`：
  - 保留 4 字节小端长度 + UTF-8 JSON 单帧线协议与 7 个固定操作；
  - 将 `:314-317` (`Roots::validate`)、`:387-389` (`Expected::validate`) 改为按平台切换 `validate_platform_directory_path` / `validate_platform_file_path`（Windows 保持现行盘符校验；macOS 校验 POSIX 绝对路径：以 `/` 开头、禁止 NUL/控制字符/空段/`..`/`.`）；
  - `FileId { volume: u32, index: u64 }` 双端共用（macOS 填 `st_dev as u32`、`st_ino as u64`）。
- `src-tauri/src/remote/codex_native_queue_reader/mod.rs` + 新增 `posix_process.rs`：
  - 抽统一 `process` 模块，Windows 委托 `windows_process.rs`，macOS 由 `posix_process.rs` 提供等价的 6 组原语：
    1. `StartupScope`（macOS 路径规范化保留大小写与 `/`）；
    2. `PinnedExecutable` / `pin_executable`（`open(O_RDONLY | O_NOFOLLOW)` + `fstat(st_dev, st_ino)` + `fcntl(F_GETPATH)`）；
    3. `ProcessGuard`（替代 Job Object：子进程 `pre_exec` 调 `setpgid(0, 0)`，父端持 `pgid`，超时/`Drop` 统一 `kill(-pgid, SIGKILL)` + `waitpid` 收尸）；
    4. `spawn_reader_in_guard`（`pipe()` + 父端 `FD_CLOEXEC` + 子端 `dup2` 至 0/1/2 + `env_clear()` 极简白名单环境 + `proc_pidpath` 核对子进程映像）；
    5. `ReaderProcess`（`response_fd`、`stderr_fd`、非阻塞 `waitpid(WNOHANG)` 超时轮询、`exit_code`、`terminate`、`close`）；
    6. 管道读写原语（`poll(POLLIN)` + `ioctl(FIONREAD)` + 处理 `EINTR` 的 `read`/`write`）。
- `src-tauri/src/remote/codex_native_queue_reader/reader_host.rs`：
  - 将 `private_scope_ok`、stdin/stdout 管道读写拆出 Windows/POSIX 两个实现（macOS 用 `libc::fstat(0/1)` 校验 `S_ISFIFO(st_mode)`，直接对 fd 0/1 读写单帧并严格检测 EOF）。
- `src-tauri/src/remote/codex_native_queue_reader/reader_client.rs`：
  - 改为引用 `super::process::*`，主体逻辑（并发槽、预算、迟到撤销）保持跨平台零改动。

### 4.3 身份绑定与受控只读 SQLite（Batch 2）
- 新增 `src-tauri/src/remote/codex_native_queue_identity/posix_sqlite.rs`：
  - 提供与 `windows_sqlite.rs` 等价的受控只读打开与 pin 原语（逐段 `lstat` 拒绝 symlink、`open(O_RDONLY | O_NOFOLLOW)`、`fstat(st_dev, st_ino, st_size, st_birthtimespec)`、`fcntl(F_GETPATH)`、代理 bundled `unix` VFS 只读打开主库与 WAL/SHM 校验），通过 `bound.rs` 的 `mod d1` 适配层无缝对接。
- `bound.rs` 其余 1700+ 行（7 操作 SQL 查询、rollout 解析、静止 WAL 证明、水位/追加证据）直接跨平台复用。
- `src-tauri/src/remote/codex_native_queue_delivery.rs`：
  - 全文件零 Win32 API 直接调用，将 `#[cfg(windows)]` 放宽至 `#[cfg(any(windows, target_os = "macos"))]`，全量复用单飞、幂等、写前冻结、只读对账与启动恢复状态机。

### 4.4 跨平台能力评估与证据文件（Batch 2）
- `src-tauri/src/remote/ordinary_dev_native_send/capability.rs`：
  - 保持 `canonical_json` / `contract_fingerprint` / `evaluate_one` 与 Windows 黄金向量 100% 一致；
  - 泛化官方宿主标识字段：Windows 校 `OpenAI.Codex_2p2nqsd0c76g0`（Appx），macOS 校 `CFBundleIdentifier == "com.openai.codex"` + `TeamIdentifier == "2DC432GLL2"`（不按 `Codex.app` / `ChatGPT.app` 文件名硬编码）。
- `src-tauri/src/remote/ordinary_dev_native_send/evidence.rs`：
  - Windows 保持 `REQUIRED_SCOPE = "windows/codex-desktop-app/same-package-cli-queue/loaded-idle-original-thread/text"` 与 `%LOCALAPPDATA%\Tuvis\CodexOrdinaryNativeDev\evidence-v1.json`；
  - macOS 使用 `REQUIRED_SCOPE = "macos/codex-desktop-app/same-package-cli-queue/loaded-idle-original-thread/text"` 与固定路径 `~/Library/Application Support/Tuvis/CodexOrdinaryNativeDev/evidence-v1.json`；
  - macOS 安全读文件：逐段无 symlink、`O_RDONLY | O_NOFOLLOW`、`fstat` 核 `st_uid == geteuid()` 且 `(st_mode & 0o022) == 0`。
- `src-tauri/src/remote/ordinary_dev_native_send.rs`：
  - 将文件句柄身份验证（`:509-677`）与附件路径重解析检查（`:703-720, 1147-1154`）抽为平台原语（macOS 用 `O_NOFOLLOW` + `fstat` + `F_GETPATH` + `symlink_metadata` 逐段防逃逸）。

### 4.5 macOS 官方宿主探测与原生 CLI 执行器（Batch 2）
- 导出 `src-tauri/src/services/codex_desktop_ipc/probe/desktop_contract.rs:191` 的 `pub(crate) fn cli_path_in_bundle` 供契约探测复用。
- 新增 `src-tauri/src/remote/codex_native_queue_macos.rs`：
  1. 复用 `services/codex_desktop_ipc/transport/unix.rs` 官方 bundle 识别原则（从存活进程可执行路径反推最外层 `.app`，读 `Info.plist` 校验 `CFBundleIdentifier == "com.openai.codex"`）；
  2. 只读调用 `/usr/bin/codesign -dv --verbose=2 <bundle>` 验证签名归属 `TeamIdentifier=2DC432GLL2`（`OpenAI OpCo, LLC`）且无篡改（结果进单飞缓存，避免热路径重复调用）；非官方宿主零 `spawn`；
  3. **专用原生 CLI 解析 `macos_native_cli_in_bundle(bundle)`（按实机事实修正）**：
     - 第一优先：`<bundle>/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex`（真实签名 Mach-O）；
     - 备选（仅当第一优先不存在且目标为 Mach-O 魔数 `0xFEEDFACF` / `0xCAFEBABE` 时）：`<bundle>/Contents/Resources/codex`；
     - **显式拒绝**执行 `Contents/Resources/codex-cli/bin/codex`（328B POSIX shell script）；
  4. 校验 CLI 路径无 symlink 逃逸、归属同一官方 bundle、取 `(st_dev, st_ino, st_size, st_mtime_nsec)` 身份戳贯穿到执行边界；
  5. 复用从 `codex_native_queue::host_probe_kernel` 抽出的跨平台有界子进程执行引擎（`run_bounded_streams` + 10s 单截止超时 + 进程组强杀回收），以纯 argv 数组 `spawn`：`codex queue --thread <id> --message <text>`（无 shell、无 PATH、零焦点、零 AX 权限要求）。

### 4.6 macOS 三优先级选路与启动装配（Batch 3）
- 启动与生命周期装配点：
  - `src-tauri/src/lib.rs:708-730`（`startup_install_if_eligible`）
  - `src-tauri/src/remote/mod.rs:771-786, 3470-3490, 4249-4257`（settings epoch + flush loop 启停）
  - `src-tauri/src/remote/server.rs:4256-4269`（`run_ordinary_dev_recovery`）
  - `src-tauri/src/remote/codex_ipc.rs:3778-3791, 4828-5284, 6269-6284`（thread key / action status / edit 附件校验）
- `src-tauri/src/remote/api.rs`（`GET /session-send-info` 与 `POST /session-send`）macOS 选路真值表（**严禁与 Windows 现有顺序混淆**）：
  1. **优先级 1：`desktop_ipc`** —— 当 `desktop_ipc` 连接有效（非 stale）且 `effective_operations.send` 获 `allowed && evidence != None` 且静态门通过时，优先走 `desktop_ipc`；
  2. **优先级 2（主力）：`desktop_native_queue`** —— 当 `desktop_ipc` 不可用/未验证，且 `ordinary_dev_native_send::assembled()` 为真时，走 `send_info_ordinary` / `session_send_ordinary`；**若评估拒绝（未取证/宿主异常/证据缺失），直接返回诚实拒绝，零自动回落 `desktop_ax`**；
  3. **优先级 3（应急备选，默认关闭）：`desktop_ax`** —— 仅当显式开启 `TUVIS_CODEX_AX_SEND=1` **且**（未装配原生队列 或 显式关闭原生队列/请求 `codexRoute=desktop_ax`）时才可选中，与 `desktop_native_queue` 严格互斥、零自动回落；
  4. 既有已登记动作（`row.route`）严守原通道，互不换路。

### 4.7 工具脚本与 macOS 真机证据闭环（Batch 3）
- `scripts/dev-preflight.mjs:447-465`：`normalDevLaunchPlan` 为 `darwin` 注入 `--features hook-listener,codex-ordinary-native-dev`；同步更新 `scripts/dev-preflight.test.mjs`。
- `scripts/register-ordinary-queue-evidence.mjs`：
  - 按 `process.platform` 自动选择 scope（`macos/...` vs `windows/...`）与固定落盘路径（`~/Library/Application Support/Tuvis/CodexOrdinaryNativeDev/evidence-v1.json`）；
  - macOS 设置父目录 `0o700`、文件 `0o600` 并逐段检验无 symlink；
  - 同步更新 `scripts/register-ordinary-queue-evidence.test.mjs`。

---

## 5. Task 11 详细设计——极窄 Stop 终止回合 + 待决卡片只读展示 + 自然语言逃生闭环（Batch 4）

### 5.1 子层 11-A：隔离读者与 SQLite 消息流的待决卡片只读展示
- **后端改动**（`src-tauri/src/remote/codex_native_queue_identity/bound.rs`、`codex_native_queue_reader/protocol.rs`、`remote/content.rs`）：
  1. `agentMessage` 正文复用 `content.rs::split_proposed_plan`（`:768-779`）将 `<proposed_plan>…</proposed_plan>` 升格为 `kind = "plan"` 消息卡；
  2. `thread_items` 中 `item_type == "plan"` 不再跳过，提取正文输出 `kind = "plan"` 卡片（前端 `src/mobile/message-render.tsx:1026-1060` 已有现成渲染器）；
  3. 隔离读者 `ReadMessagesA` 扩展只读可选字段 `pending_cards: Vec<PendingCardSnapshot>`（`protocol.rs` 默认空向后兼容）：复用 `monitor/codex_parser.rs` 的 `USER_INPUT_TOOL_NAMES` + `arguments_have_questions_shape` + `call_id` 未配对判据（`:58-146, 239-271`），从 rollout 尾部只读扫描当前未配对的待决 `request_user_input`（提问卡）、待决计划确认提示或命令审批等待提示；
  4. 明确标注 `source: "rollout_readonly"` 与 `kind: "question" | "plan" | "approval_notice"`，透出题干、选项列表、是否允许自由输入；**不包含任何提交/批准动作按钮或写回接口**。
- **前端改动**（新增 `src/mobile/CodexReadonlyPendingCard.tsx`，接入 `src/mobile/SessionDetail.tsx`）：
  - 当处于 `codex_app` 形态、无有效 IPC `pending` / `asyncQuestions`、且存在 `rollout_readonly` 待决卡片时展示只读卡片；
  - 明确提示「当前为只读展示（原生队列不支持直接点击选项/审批）」，并提供「停止当前回合，改用自然语言回复」逃生按钮；
  - 若 `kind === "approval_notice"`，额外显式红/橙字警示：「停止仅代表终止/拒绝当前操作，绝不会批准执行命令」。

### 5.2 子层 11-B：双端极窄 UI 辅助——仅定位唯一 Stop 按钮（零输入框、零盲点）
- **新增模块**：`src-tauri/src/services/codex_desktop_stop/`（`mod.rs`、`macos_ax.rs`、`windows_uia.rs`）。
- **公共契约与铁律**：
  1. **定位对象**：**仅**查找当前绑定官方宿主窗口内的「停止当前回合（Stop）」按钮；
  2. **物理隔离**：**严禁**引用/调用输入框查询、剪贴板、`AXValue` 写入、`SendInput`、审批 Allow/Approve 或提问 Submit 等任何原语；
  3. **语义白名单**（禁止坐标、禁止深层脆弱 DOM 路径）：
     - 仅认按钮角色（macOS `AXButton && AXEnabled == true`；Windows `UIA_ButtonControlTypeId && IsEnabled == true` 且支持 `UIA_InvokePatternId`）；
     - 仅认稳定多语种语义标签（精确/规范化匹配 `AXDescription` / `AXTitle` / UIA `Name` / `AutomationId` 含 `"Stop"` / `"Stop generating"` / `"Stop response"` / `"停止"` / `"停止生成"` / `"停止响应"` / `"中断"`；**实际语义名须先在 macOS/Windows 真机做只读属性采样归档后锁死**）；
     - **唯一性硬门**：匹配数 `== 1` 才返回 `StopButtonCandidate::Ready`；`0` 个返回 `NotFound`、`>= 2` 返回 `Ambiguous`，前端一律灰显禁用，绝不盲点；
  4. **平台实现**：
     - **macOS (`macos_ax.rs`)**：复用 `services/codex_desktop_ax_bindings.rs`（`is_process_trusted`、`AxApplication::new(pid)`、有界遍历 `depth <= 48`、`AxElements` + `cf_equal` 防环、`AxElementGuard` + 单次 `AXPress`）；先核官方 `com.openai.codex` 主进程 PID，无 AX 权限返回 `ax_permission_required`（只禁用 Stop，**不影响 `codex queue` 发消息**）；
     - **Windows (`windows_uia.rs`)**：**零新增第三方依赖**，直接复用 `Cargo.toml:284-288` 现有 `windows 0.62` 的 `Win32_UI_Accessibility` 特征及 `services/codex_question_skip/windows.rs` 已验证的 MTA COM（`ComApartment::init_mta`）、`walk_step_with` Raw vtable 步进、`window_element`（`IsWindow` + PID + `GetProcessTimes` FILETIME 代际 + `GetPackageFullName` 官方包校验）与 `UIA_InvokePatternId::Invoke()` 单次触发；
  5. **窗口/线程对位安全阀**：若官方宿主存在多个未区分窗口或无法将目标窗口与目标线程对位，报 `ambiguous_window`，拒绝盲停。

### 5.3 子层 11-C：后端 Stop 编排、落盘核验与前端自然语言逃生闭环
- **后端编排**（新增 `src-tauri/src/remote/codex_stop_escape.rs`，挂入 `remote/codex_ipc.rs::interrupt_turn` 及状态投影）：
  - `GET /session-send-info` / `GET /codex/state` 新增只读字段：
    `stopEscape: { available, channel: "desktop_ipc" | "narrow_ui_stop" | "none", reasonCode, requiresAxPermission }`；
  - `POST /m/api/v1/codex/turn/interrupt` 统一路由：
    1. **选路优先级**：`desktop_ipc`（`effective_operations.interrupt` 有效时仍优先走原 `stop_current_turn`）→ `narrow_ui_stop`（仅当处于 `desktop_native_queue` 主通道、目标线程正式状态为忙或存在待决卡片、且极窄 Stop 查找器返回唯一按钮时启用）；
    2. **触发前**：同 `codex_ipc.rs:6967-6998` 先落 `set_queue_pauses(key, "interrupt_pending", &pause_token, ...)`，防止回合一停本地队列自动抢发旧消息；同时采集写前正式 rollout 水位（`FormalWatermark`）；
    3. **单次触发**：调用 `macos_ax::press_stop_once` / `windows_uia::invoke_stop_once`；无论返回成功还是疑似超时/报错，**严禁自动重试**；
    4. **落盘只读核验**（有界窗口 6–8s 内按间隔只读轮询隔离 reader `ReadAppendEvidenceA` + `ReadBusyA`）：
       - 观察到 `AppendEvent::AbortedMarker`（`<turn_aborted>` / `turn_aborted` / `task_interrupted`）**且** `BusyState::Idle`（同时 rollout 无未配对 `request_user_input`）→ 判 `interrupted`（逃生成功，保留暂停让用户主动发自然语言或手动恢复，不自动偷发旧排队消息）；
       - 触发前明确未点到/按钮消失/窗口失配 → 撤回 `pause_token`，返 `no_active_turn` 或 `refused`；
       - 点击已发起但核验窗内未见到正式 `<turn_aborted>` + `Idle` → 返 `uncertain`（劝阻重复点击，由用户只读刷新确认或桌面处理），且**不擅自清空 `compat_outstanding` 屏障**。
- **前端逃生闭环**：
  - `src/mobile/useCodexTurnControl.ts:151-163`：扩展 `canStop` 判定，除 IPC `interrupt.allowed` 外，亦接受 `stopEscape.available && stopEscape.channel === "narrow_ui_stop"`（保留 `stoppingRef` 互斥、30s 预算与 `uncertain` 劝阻文案）；
  - `src/mobile/MessageComposer.tsx` & `src/mobile/SessionDetail.tsx`：
    - 忙时或被待决卡片卡住时露出「停止当前回合」按钮；找不到唯一 Stop 按钮或无 AX 权限时诚实灰显并展示原因（如「未定位到唯一停止按钮」或「需辅助功能权限以启用停止按钮，不影响发消息」）；
    - 收到 `interrupted` 回执后展示引导横幅：「已停止当前回合，请在下方用自然语言输入你的选择或修改意见继续发送」，并保持本地待发队列暂停态以防旧消息误发；
  - `src/i18n/locales/zh.json` & `src/i18n/locales/en.json`：双语文案同步补齐并逐键核对。

---

## 6. 风险台账与针对性缓解措施

| 风险点 | 潜在后果 | 强制缓解措施 |
| --- | --- | --- |
| `ChatGPT.app` vs `Codex.app` 命名漂移 | 找不到运行中的新版官方宿主 | 统一以 `CFBundleIdentifier == com.openai.codex` + `TeamIdentifier == 2DC432GLL2` 识别，不按 `.app` 文件名硬编码 |
| `codex-cli/bin/codex` 328B shell script 陷阱 | 误 spawn shell 脚本，违反无 shell 原则且身份验签失效 | 原生队列专用 `macos_native_cli_in_bundle` 只认 Mach-O `CodexCLI.app/Contents/MacOS/codex` 并校验 Mach-O 魔数 |
| `#[cfg(windows)]` 解绑导致 Windows 回归或 Release 误放行 | Windows 编译/测试失败或 Release 编译门失守 | 保留旧 Windows feature 别名与 `not(debug_assertions)` `compile_error!`，双端均跑 `cargo check` / `cargo test` |
| POSIX 隔离 reader 僵尸进程 / fd 泄漏 | 长期运行泄漏 fd 或残留子进程 | 父端 `FD_CLOEXEC` + 子进程 `setpgid(0, 0)` + 超时 `kill(-pgid, SIGKILL)` + `waitpid` 收尸 |
| macOS SQLite 只读 VFS 误写 WAL/SHM | 触发 Codex 库锁竞争或污染 | 严格 `SQLITE_OPEN_READONLY` + 静止 WAL 证明（遵守 `2026-12-10-codex-native-wal-freshness-vs-provenance.md`） |
| 极窄 Stop 按钮多语种/多窗口误停 | 错停其他会话或误触无关按钮 | 先真机只读采样 AX/UIA 属性再锁白名单；`count != 1` 或多窗口未对位一律灰显禁用 |
| Stop 误冒充审批批准或触发旧队列偷发 | 未经同意放行高危命令或误发过期队列 | 触发前先设 `interrupt_pending` 队列暂停、UI 显式审批警示、后端物理隔离永不点 Allow/Approve |

---

## 7. 分批验收门禁与实机检查清单

### 7.1 自动化检查命令
- **Rust（macOS）**：
  - `cargo check --manifest-path src-tauri/Cargo.toml --features hook-listener,codex-ordinary-native-dev`
  - `cargo test --manifest-path src-tauri/Cargo.toml --features hook-listener,codex-ordinary-native-dev --lib`
  - `cargo test --manifest-path src-tauri/Cargo.toml --features native-queue-reader-tests --test native_queue_reader_process -- --test-threads=1`
  - `cargo test --manifest-path src-tauri/Cargo.toml --test codex_ipc_remote`
- **Rust（Windows 回归）**：
  - `cargo check --manifest-path src-tauri/Cargo.toml --features hook-listener,windows-codex-ordinary-native-dev` + 阶段 A/B 既有串行回归
- **前端与脚本**：
  - `pnpm check:i18n`
  - `pnpm exec tsc --noEmit`
  - `pnpm exec eslint src/mobile/...`
  - `pnpm build`
  - `pnpm exec vitest run tests/mobile/CodexQueuePanel.test.tsx tests/mobile/CodexNativeQueueFlow.test.tsx tests/mobile/CodexWindowsTextDevFlow.test.tsx tests/mobile/SessionDetailCodex.test.tsx tests/mobile/MessageComposer.test.tsx tests/mobile/SessionDetail.test.tsx tests/mobile/codexIpcApi.test.tsx`
  - `node --test scripts/dev-preflight.test.mjs scripts/register-ordinary-queue-evidence.test.mjs`

### 7.2 macOS 真机 `pnpm tauri:dev` 端到端实测清单
1. 白名单取证 + `scripts/register-ordinary-queue-evidence.mjs` 生成 `~/Library/Application Support/Tuvis/CodexOrdinaryNativeDev/evidence-v1.json`；
2. 纯文本发送 + 隔离 reader 正式历史读回（左右气泡 `kind="user"/"assistant"` 清晰区分）；
3. 路径型附件上传落盘 `<cwd>/.tuvis-attachments/<session_id>/`（`.git/info/exclude` 生效）并随 `codex queue` 成功发送；
4. 线程忙时自动进入 Tuvis 本地队列（编辑 / 撤回 / 暂停 / 恢复 `Idle` 后 FIFO 自动派发，且无插队按钮）；
5. 发起长回合或触发提问卡/计划卡 → 远程展示只读卡片 → 点击极窄 Stop → 落盘核验 `<turn_aborted>` + `Idle` → 手机端输入自然语言经 `codex queue` 继续推进成功。
