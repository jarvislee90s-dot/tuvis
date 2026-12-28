# E05 · 源码静态核对（提交 45268a86）

对象为本批 HEAD `45268a869734577e77b76d51f6f7ff4979535e08`；与前批 `8b97a1f4` 相比 `src/`、`src-tauri/` 无差异。以下为静态代码事实，不是 Windows 实机运行结果；本批未构建或运行 Tuvis，也未使用日常 `~/.tuvis` 数据。

## 1. Windows 执行前测试入口仍为空/恒 false

- `src-tauri/tests/agy_r6_pretool.rs:122-123`：非 `debug_assertions + macOS` 平台为空 `main()`；Windows 运行该测试退出 0 不代表执行了 Mac 套件。
- `src-tauri/src/remote/antigravity_control/mod.rs:220-235`：`pretool_client(headers)` 仅在 `debug_assertions + macOS + agy-r6-harness` 下检查 `x-tuvis-pretool: read-file-v1`，其余平台/特性恒为 `false`。
- 同文件 `:371-374`：带 `d-pretool-` 前缀的请求在 `!pretool_client` 时直接 `STALE`（409）。
- 同文件 `:389-392`：`ActionError::ReadOnly` 映射为 403 `{"error":"antigravity_read_only"}`。

## 2. 普通/生产构建无决定提供者

- `src-tauri/src/remote/antigravity_control/decision_dispatch.rs:30-40`：`has_any_provider` 在 `cfg(test)` 使用测试 fixture；非测试实现恒返回 `false`。
- 同文件 `:163-174`：`enrich_view` 在无 provider 时直接返回 `Ok(false)`，不附加 pending/mode 对象。
- 同文件 `:831-836`：动作入口在无 provider 且非 `d-pretool-` 票时返回 `ActionError::ReadOnly`。因此普通 Windows 构建无原生卡/执行前决定提供者。

## 3. 原生已弹卡与执行前契约缺口

- `src-tauri/src/services/antigravity_control/approval_contract.rs:329-332`：`Source::Hint` → `HintOnly`；`Source::NativeCard` → `NoNativeCardApi`。
- 同文件 `:137-155`：`N3::from_verified_hook` 校验 `--server`/`--conversation` 帮助标记、`PreToolUse`、会话根、时间与连接；`Submission::forwarded`（`:191-198`）的 `reference` 固定为 `None`。
- 同文件 `:388-419`：`reconcile` 对 `Receipt::Forwarded` 仅返回 `Forwarded`；`Confirmed` 需要非空 `observed_ref` 与发送引用一致且不等于 `call.id`——公开 PreToolUse 没有该独立决定引用，故不能确认宿主采纳。

## 4. 设置入口与构建特性门

- `src-tauri/src/services/antigravity_control/approval_setup.rs:250-266`：`read()` 返回 `build_allowed: true`（仅调试构建可调用该模块）。
- `src/components/settings/AntigravityRemoteSettingsCard.tsx:662-667`：审批设置组件仅在 `import.meta.env.DEV && status?.supported === true` 时渲染；普通打包不显示。
- `src-tauri/src/bin/tuvis-agy-approval.rs:3-4`：非 `debug_assertions` 直接 `compile_error!`。
- `src-tauri/Cargo.toml:26-30,154-167`：`agy-r6-harness`、`agy-approval-helper` 为非默认特性；`agy_r6_pretool` 与 `tuvis-agy-approval` 需显式特性。

## 5. 只读提示面（非可操作卡）

- `src-tauri/src/monitor/antigravity/status.rs:224-252`：状态行 `tool_confirmation_pending == true`（或 reviewing+plan）可判 `Waiting`，`status_reason="tool_confirmation_pending"`；`pending_object_id` 仅来自转录步骤 `call_id` 或最近 `PreToolUse`/`PreInvocation` 的 `tool_call_id`，取不到为空；它是等待提示信号，不是审批对象或决定接口。
- 结合首批 E05 中移动端投影与 `validPreTool` 检查（`src/mobile/antigravity/api.ts` 等），普通 Windows 路径无法生成可操作审批卡。

## 6. 与首轮勘误的关系

- 首批 E05 第 14–16 行把 `decision_dispatch.rs` 路径写成 `src-tauri/src/services/antigravity_control/decision_dispatch.rs`，实际路径为 `src-tauri/src/remote/antigravity_control/decision_dispatch.rs`（本文件已按实际路径核对；见首轮勘误 M1）。
- 其余缺口结论未变：普通 Windows Tuvis 无原生审批卡定向/回读能力；Windows 执行前提供者/客户端未接通；AP-04/AP-08 未闭合；本批不将 agy 独立实测外推为 Tuvis 产品能力。

## 7. 本批可测范围

- 本机无受控 Windows 调试构建（仓库无 `src-tauri/target` 产物、无 tuvis 进程）；无独立配对设备；存在日常 `~/.tuvis` 数据但按任务书未触碰。因此 Tuvis 网页/手机可见性、等待提示、刷新与恢复本批均未验，仅做 agy 独立项与官方网页项。
