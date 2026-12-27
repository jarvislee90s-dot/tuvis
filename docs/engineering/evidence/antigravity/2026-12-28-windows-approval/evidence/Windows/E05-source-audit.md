# 当前 Tuvis 实现的功能缺口（源码静态审阅）

对象：提交 `8b97a1f4` 的 `source` 副本（已与 GitHub tree 核对，见 E01）。以下为静态代码事实，不等同于 Windows Tuvis 实机运行结果；本轮未构建/运行 Tuvis，也未用日常已安装 Tuvis 代签。

## 1. Windows 执行前测试入口与客户端接纳

- `src-tauri/tests/agy_r6_pretool.rs:1-3,122-123`：`main` 的主体只在 `cfg(all(debug_assertions, target_os = "macos"))` 下编译；其它平台（含 Windows）是空 `main()`。Windows 上运行该测试目标正常退出不能算作执行了 41/43 项场景。
- `src-tauri/src/remote/antigravity_control/mod.rs:220-235`：`pretool_client(headers)` 仅在 `cfg(all(feature = "agy-r6-harness", target_os = "macos"))` 且 `r6_harness::pretool::active()` 且存在唯一 `x-tuvis-pretool: read-file-v1` 时返回 true；非 macOS 恒为 false。
- 同文件 `:371-374`：`actions` 对 `d-pretool-*` 票据先检查 `!pretool_client(&headers)` 即返回 `STALE`；Windows 上带该前缀的请求被拒绝。
- 同文件 `:259-273,303-305`：`view` 也仅在 `pretool_client` 为真时调用 `rt.pretool.review` 并 `project_pretool`；Windows 不进入该投影。

## 2. 普通/生产构建无决定提供者，原生卡与题卡无可行路径

- `src-tauri/src/services/antigravity_control/decision_dispatch.rs:30-40`：`has_any_provider` 在 `cfg(test)` 使用测试 fixture；非测试生产实现恒 `false`。
- 同文件 `:172-174`：`enrich_view` 在无 provider 时直接 `return Ok(false)`，不附加 pending/mode 对象。
- 同文件 `:831-836`：动作入口无 provider 且非 `d-pretool-` 票时返回 `ActionError::ReadOnly`；`remote/antigravity_control/mod.rs:389-392` 映射为 HTTP 403 `{"error":"antigravity_read_only"}`。因此普通构建的手机 approve/reject 等决定类动作没有提供者。
- `src-tauri/src/services/antigravity_control/approval_contract.rs:329-332`：`Source::Hint` → `HintOnly`，`Source::NativeCard` → `NoNativeCardApi`。原生已弹卡缺决定契约，只能提示，不能提交。
- 同文件 `:176-198`：公开 PreToolUse 无独立 `NativeDecisionRef`，`Submission::forwarded` 的 `reference` 为 `None`；`:388-419` 的 `reconcile` 只有 `Forwarded`，`Confirmed` 需要不存在的原生引用。

## 3. 设置入口与构建特性门

- `src-tauri/src/services/antigravity_control/mod.rs:7-10`：`approval_pending`、`approval_setup` 模块仅在 `debug_assertions` 且 macOS/Windows 编译。
- `src-tauri/src/lib.rs:1259-1262`：`read_antigravity_approval`、`change_antigravity_approval` 命令仅在 `debug_assertions` 且 macOS/Windows 注册。
- `src/components/settings/AntigravityRemoteSettingsCard.tsx:662-667`：`AntigravityApprovalSetup` 仅在 `import.meta.env.DEV && status?.supported === true` 时渲染；普通打包隐藏。开发构建可见审批入口不代表普通 Windows 构建接入了网页审批。
- `src-tauri/src/services/antigravity_control/approval_setup.rs:250-266`：`read()` 返回 `build_allowed: true`（仅在可调用它的调试构建中生效）；`enable/confirm/clear` 会写 hooks.json 与数据库记录。本轮未调用这些命令，未在 Tuvis 设置中启用任何审批。
- `src-tauri/src/bin/tuvis-agy-approval.rs:3-4`：非调试构建 `compile_error!`，桥接辅助程序只允许调试构建；`Cargo.toml:26,30,153-167` 中 `agy-r6-harness`、`agy-approval-helper` 非默认特性，`agy_r6_pretool`/`tuvis-agy-approval` 需显式特性。

## 4. 现有只读提示面（非可操作卡）

- `src-tauri/src/monitor/antigravity/status.rs:224-252`：状态行 `tool_confirmation_pending == true`（或 reviewing+plan）可判为 `Waiting`，带 `status_reason="tool_confirmation_pending"`；`pending_object_id` 仅从转录步骤 `call_id` 或最近 `PreToolUse`/`PreInvocation` hook 的 `tool_call_id` 取，取不到为空。该信号只用于红灯/待办提示，不是审批对象或决定接口。
- `src/mobile/AntigravityDetail.tsx:1540-1549`：无 `control.pending` 时只显示 `preToolReason` 提示或只读待办文字；`PendingCard`（`:1578-1584`）仅在 `display?.pending` 存在时显示，普通构建不会生成该对象。
- `src/mobile/antigravity/api.ts:206-262`：`validPreTool` 要求 `d-pretool-` 绑定、`preToolFile`、剩余时间、allowed 仅含 approve/reject 等；Windows 普通路径无法满足。

## 5. R6 计划与证据矩阵中的审批审查/准入状态

- `docs/engineering/plans/2026-12-26-antigravity-p4-r6.md:32`：PA/PB/PC 仅作独立隔离开发，允许/拒绝经实际网页控件与合成等待；默认关闭；原卡缺决定契约、AP-04 无完整审查、AP-08 未做。
- 同文件 `:64`：AP-04 验证有记录、平台两次中止专项审查；不得补签、换名重试被拦专项或默认启用。
- 同文件 `:203,208,217`：AP-04 缺结论须独立保留，未覆盖前不进入真人审批；AP-08 需真实手机网页与独立测试身份逐平台验证，Windows 未测留空。
- 同文件 `:237,248`：执行前批准/拒绝验收栏未验；AP-08 需 PB/PC 工程验收与必要审查完成后才约。
- `docs/engineering/evidence/antigravity/功能证据矩阵.md:29`（AG-R6-X06）：隔离开发试验只有转交记录、无唯一正式决定引用，不能处理用户已弹原卡，AP-08 ☐；`:48`（AG-R6-11）Mac 合成辅助进程测试，Windows 命名管道待实机，转交不等于采纳；`:46`（AG-R6-09）工具参数可被后续处理器改写、配置来源含祖先与插件。

## 6. 结论

当前 Windows 普通 Tuvis 实现没有可用的原生审批卡决定路径，也没有 Windows 可运行的真实 PreToolUse 决定接收路径；最多只有状态行触发的只读“等待/待办”提示。源码中已存在的执行前转交能力仍限于 macOS 隔离开发特性，且 AP-04/AP-08 未闭合。没有同候选 Windows Tuvis 实机页面/手机端证据，不能把本批 agy 实测结果外推为 Tuvis 产品能力。
