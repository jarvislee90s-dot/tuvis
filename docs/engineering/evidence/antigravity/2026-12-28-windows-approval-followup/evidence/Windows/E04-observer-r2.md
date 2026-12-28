# E04 · 只读观察器（本批 R2 副本）与实机钩子事件

## 配置与实现

- 仅在 R4 完成、用户明确授权后安装于 `<测试项目>/.agents/`：
  - `hooks.json`（脱敏副本见 `hooks-config-sanitized.json`）：命名定义 `r2-readonly-observer`，`enabled: true`；事件 `PreToolUse` 与 `PostToolUse`；matcher `^read_file$`；每个事件一个 handler：`type: command`、`command: node <测试项目>/.agents/observer.cjs`（Windows 宿主经 `cmd.exe` 执行）、`timeout: 10` 秒。
  - `observer.cjs`（副本见 `observer.cjs`）：明确 CommonJS（`.cjs`），只读 stdin JSON；仅向项目根 `observer-events.jsonl` 追加脱敏白名单字段；stdout 恒为空、stderr 无输出、退出 0；不输出 `decision`/`overwrite`/`permissionOverrides` 或任何策略字段。
- 与首批观察器脚本的修正（对应首轮勘误 M1–M3）：
  - 使用 `.cjs` 扩展名，不依赖 ESM 项目的默认模块解析；旧脚本为 CommonJS `require` 写法（旧 `observer-script.js:4-8`），在 `"type": "module"` 仓库内直接执行会有模块歧义。
  - 以原始 Buffer 读取 stdin：`stdin_bytes` 记录 UTF-8 实际字节数，新增 `stdin_chars` 记录 JS 字符串长度；旧脚本 `stdin_bytes: raw.length`（旧脚本 `:41`）只计入 UTF-16 码元，并非字节。
  - `error` 只记录长度与类别标签（`user_denied_permission` / `permission_check_failed` / `interrupted` / `other_error`），不记录错误原文。
  - 日志写入失败时尝试追加独立标记文件 `observer-events.jsonl.write-error`；无日志不能单独推断“未触发”。
  - 不记录路径原文、参数值、文件内容、`lastUserInput` 原文、会话 ID/调用 ID 原文、模型值或账号信息；仅保留短哈希、键名、存在布尔与时间。

## 合成自测（安装前，在独立临时目录，经 `cmd.exe` 执行）

详见 `observer-selftest-summary.json`：

- 3 个合成输入（含中文 `lastUserInput` 的 PreToolUse、带拒绝错误文本的 PostToolUse、非法 JSON）：均退出 0，stdout 0 字节，stderr 0 字节，零决定输出。
- 中文样例输入：实际 UTF-8 字节 480，JS 字符串长度 450；日志分别记录 `stdin_bytes=480`、`stdin_chars=450`，验证字节计数正确。
- Post 错误样例：`result_present=false`，`error_present=true`，`error_categories=["user_denied_permission","permission_check_failed"]`，不记录错误原文。
- 非法 JSON：记录 `parse_error=true`，不泄漏输入原文。
- 写失败测试：日志目标指向已存在目录导致 append 失败时，退出仍 0、stdout/stderr 均为 0，独立 `.write-error` 标记成功创建。
- 泄漏检查：日志不含合成正文/原始 ID/路径原文；全部通过。

## 实机事件（4 条，完整脱敏日志见 `observer-events.jsonl`）

| 请求 | 事件 | observed_at (UTC) | stepIdx | tool_id_hash | arg_path_hash | args_keys | result_present | error_present | stdin_bytes / chars | hook_process_ms |
|---|---|---|---|---|---|---|---|---|---|---|
| Q7（R5，本地拒绝） | PreToolUse | 03:18:24.805Z | 2 | `d07bbbe487c2f802` | `8e184b7ae11f9390` | `["Path"]` | null | null | 903 / 805 | 4 |
| Q8（O+，网页允许） | PreToolUse | 03:31:36.492Z | 5 | `a2073118b7abe423` | `7e2fdbe0fa6e6f75` | `["Path"]` | null | null | 1098 / 888 | 5 |
| Q8（O+，网页允许） | PostToolUse | 03:31:53.357Z | 5 | `a2073118b7abe423` | `7e2fdbe0fa6e6f75` | `["Path"]` | true | false（长度 0，类别空） | 1167 / 957 | 8 |
| Q9（O−，网页拒绝） | PreToolUse | 03:33:27.087Z | 9 | `38e8884e1d7483e2` | `08f40cdd14829897` | `["Path"]` | null | null | 1111 / 895 | 4 |

- 共同字段（Pre/Post 均含）：`artifactDirectoryPath`、`conversationId`、`cwd`、`hookEventName`、`lastUserInput`、`modelName`、`rootConversationId`、`stepIdx`、`toolCall`、`transcriptPath`、`workspacePaths`。
- PostToolUse 另含 `error`、`result`；`error_present=false` 且长度为 0 表示成功结果（Q8）。
- `toolCall` 键固定为 `args`、`id`、`name`；`args` 键均仅 `["Path"]`；同请求 Pre/Post 的 `toolCall.id` 哈希与路径哈希一致（Q8）。
- `rootConversationId` 在全部事件均存在且等于 `conversationId`；Q7/Q8/Q9 的 conversation 哈希同为 `7a880154a5c1b625`（同一 S5 会话），但 `toolCall.id` 哈希分别不同，属于三次独立请求。
- 未出现 `revision`、`invocationNum`、审批决定编号或正式决定引用字段。
- `stdin_bytes` 与 `stdin_chars` 差异来自中文提示与工具参数文本，符合 UTF-8 多字节预期；旧脚本会把 805/888/957/895 写作 `stdin_bytes`，本批已修正为实际字节 903/1098/1167/1111。
- 钩子进程耗时 4–8 ms（脚本自身记录，不含宿主进程启动开销）；配置超时 10 s，实际未接近超时。
- 拒绝样本（Q7 本地拒绝、Q9 网页拒绝）均**只观察到 PreToolUse，未观察到 PostToolUse**；等待数秒及后续窗口内无迟到 Post。无 Post 时无法读取 `error` 字段，拒绝错误类型改由会话转录核对（见 E03、E06）。
- 日志写入失败标记未出现；日志总 4 条，符合三次请求（Q7 1 条、Q8 2 条、Q9 1 条）的预期条数。

## C05/C07 边界

- 本观察器只读、空 stdout；官方钩子文档中省略 decision/返回 `allow` 只表示继续原权限检查，不等于批准；`deny`/`auto_approve` 等决定输出本批未测（见报告 C07）。
- 钩子执行失败在用户/工作区级按文档 fail-open；本批未人为制造宿主侧失败；写失败标记测试只用于验证观察器自身可检测性。
- 无正式决定引用字段；`toolCall.id` 只是工具调用身份，不能冒充审批决定 ID。
