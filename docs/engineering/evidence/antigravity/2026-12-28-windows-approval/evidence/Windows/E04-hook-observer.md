# PreToolUse 只读观察器实测（C05/C06）

## 观察器与依据

- 临时项目级钩子：`Test/.agents/hooks.json`（测试后删除）。只注册一个 hook 定义，事件 `PreToolUse`、`PostToolUse`，`matcher: "read_file"`，`timeout: 10` 秒，命令 `node <测试方只读观察器脚本>`（提交副本见 `observer-script.js`）。
- 观察器只读 stdin JSON；只向本地文件追加白名单/哈希字段；stdout 恒为空；不返回 `decision`、`overwrite`、`permissionOverrides` 或任何会改变原策略的字段；任何解析/写入异常也静默退出 0。
- 启用前自测（经 `cmd.exe` 执行，与宿主执行路径一致）：输入合成 PreToolUse JSON，退出码 0，stdout 0 字节、stderr 0 字节，日志含哈希与字段存在布尔。
- 实测日志：`observer-events.jsonl`（4 条：2 个请求 × Pre+Post）。日志不含路径原文、文件内容、用户名、请求头或原始 ID。

## 事件摘要

| 样本 | 条件 | 事件 | 相对时间（UTC） | tool | tool_id hash | arg_path hash | stepIdx | conversation hash | result_present | error_present |
|---|---|---|---|---|---|---|---|---|---|---|
| C06-a（F-D） | 只读观察器在场；无单项 ask 规则（自动放行） | PreToolUse | 18:59:39.094Z | read_file | `e8141733472697f3` | `5bf85920b57052ea` | 2 | `b4b72c13705fdfe0` | null | null |
| C06-a（F-D） | 同上 | PostToolUse | 18:59:39.180Z | read_file | `e8141733472697f3` | `5bf85920b57052ea` | 2 | `b4b72c13705fdfe0` | true | false |
| C06-b（F-E） | 只读观察器在场；单项 ask 规则；用户选 1 | PreToolUse | 19:00:41.713Z | read_file | `1438fdfe07162ed7` | `6dfc28409dbe9ba9` | 6 | `b4b72c13705fdfe0` | null | null |
| C06-b（F-E） | 同上 | PostToolUse | 19:01:34.894Z | read_file | `1438fdfe07162ed7` | `6dfc28409dbe9ba9` | 6 | `b4b72c13705fdfe0` | true | false |

## 实际字段与关联性（1.6.4 Windows）

- 四个事件均含：`artifactDirectoryPath`、`conversationId`、`cwd`、`hookEventName`、`lastUserInput`、`modelName`、`rootConversationId`、`stepIdx`、`toolCall`、`transcriptPath`、`workspacePaths`。
- `PostToolUse` 另含 `error`、`result`；`result_present=true`、`error_present=false` 仅在工具完成（用户允许或自动放行后）出现。
- `toolCall` 键固定为 `args`、`id`、`name`；`toolCall.id` 在 Pre 和 Post 均存在，同一请求两次事件的哈希一致（`e814…` / `1438…`），可作跨阶段调用关联；**这不是官方审批决定引用**，只是工具调用 ID。
- 两次样本 `args` 仅含 `Path`，参数值未落日志；`toolCall.args` 与 `Path` 的路径哈希在 Pre/Post 一致。
- `rootConversationId` 在 Pre 与 Post 均存在且等于 `conversationId`；文档示例的 PreToolUse 输入未列出该字段，实际 1.6.4 Windows 输出包含它。
- 未出现 `revision` 字段，未出现 `invocationNum`，未出现任何正式决定编号/审批对象 ID；`stepIdx` 为整数（样本 2 与 6），仅能作为轨迹步索引参考。
- 所有事件中未观察到 hook 输出物（stdout 为空）；观察器没有下发任何决定。

## 与无钩子基线的比较（C06）

- **自动放行对照**：无钩子样本（C01a，S1/P1）无卡、1 次 `read_file`、首行匹配；有只读观察器样本（C06-a，S3/P3）无卡、1 次 `read_file`、首行匹配；Pre 与 Post 相隔约 86 ms。原自动放行行为未被观察器改变。
- **显式 ask 对照**：无钩子样本（C01b，S2/P2）出现原生卡，用户选 1 后读取 1 次并匹配；有只读观察器样本（C06-b，S3/P3）同样出现原生卡（截图见 `card-FB-pending-redacted.png` 同型界面，C06-b 的卡也在 Pre 事件之后被观察到），用户选 1 后 Post 才出现（Pre→Post 约 53.18 s，包含人工等待），读取 1 次并匹配。只读观察器未改变原询问/允许策略。
- **拒绝/无 Post 未单独在钩子在场下复测**：C03− 的无钩子拒绝样本已证拒绝生效；带钩子的拒绝样本未做，避免额外操作；且任务书明确“不能因没有 Post 就认定拒绝”。
- **本可证与不可证**：可证 PreToolUse 在 Win 1.6.4 的 `read_file` 上触发、字段可读、Pre/Post 可按 `toolCall.id` 对应、空 stdout 观察器不改变自动放行/询问行为；不可证钩子返回 `auto_approve`/`deny` 时宿主是否采纳、正式决定引用、超时/失败 fail-open 的实机效果（本轮禁止测试程序输出决定，且 AP-08 未准入）。

## 契约与源码对照（详见 E05/E06）

- 官方文档：PreToolUse 输入有 `toolCall.id/name/args`、`stepIdx`，无 `revision`；输出 `allow` 是继续原检查（pass-through），`auto_approve` 可跳过默认提示但遵守显式用户规则，`deny` 直接阻断；`overwrite` 可浅合并改写 `toolCall.args`；用户/工作区钩子执行失败 fail-open，企业必需 PreToolUse fail-closed；Windows 钩子经 `cmd.exe` 运行；处理器默认超时 30 秒（本测试显式设 10 秒）。
- 源码 `approval_contract.rs:137-151` 的 `N3::from_verified_hook` 要求 `--server`/`--conversation` 帮助标记与 `PreToolUse`；安装的 1.6.4 帮助已含这两个标记。其 `Submission::forwarded` 仍固定 `reference: None`（`approval_contract.rs:176-198`），`reconcile` 只有 `Forwarded` 或需不存在原生引用的 `Confirmed`（`:388-419`）。因此当前公开契约不足以证明宿主采纳了钩子决定。
- `approval_bridge/protocol.rs:25-27` 的辅助程序上限 65 秒，输出仅为 `auto_approve`/`deny` 两种 JSON（`:366-374`）；Windows 命名管道实机未测（既有 AG-R6-11 仅 Mac 合成证据）。
