# 官方公开资料摘录（文档契约，非本机实测）

获取日期：2026-12-28；来源为官方站点 Markdown 页面，实际安装 CLI 为 1.6.4。文档不替代本机实测，以下仅作为契约对照。

## 1. 权限（https://antigravity.google/docs/permissions.md）

- 规则三列表：`permissions.allow` / `ask` / `deny`；优先级严格 `Deny > Ask > Allow`；CLI 规则存于 `~/.gemini/antigravity-cli/settings.json`（另有 Project/Shared 作用域由 `/permissions` 管理）。
- `read_file` 目标：`read_file(/path)`、`read_file(dir)`、`read_file(*)`；匹配绝对路径或相对于项目 workspace 根的路径；Windows 规范化会去除盘符并把 `\` 转 `/`。
- CLI `read_file` 默认回退行为：`Ask (Auto-allowed in workspace, and outside workspace in auto mode)`；即工作区普通读取在默认/auto 下可能自动放行，不能作为批准样本。
- 显式 `ask` 规则优先于默认和 `allow`，应暂停等待人工批准。
- 交互文件权限卡可扩展目标范围（非终端命令）；扩展 grant 在该 turn 内生效（文档说明）。
- `permissions.allow` 是直接批准；与 `PreToolUse` 返回 `allow`（仅透传）不同。

## 2. 钩子（https://antigravity.google/docs/hooks.md）

- 位置（CLI）：工作区 `.agents/hooks.json`；全局 `~/.gemini/config/hooks.json`；插件内 hooks；`/hooks` 查看。
- Schema：顶层命名 hook 定义，支持 `enabled`；`PreToolUse`/`PostToolUse` 为 `{matcher, hooks:[{type,command,timeout}]}` 数组；Windows 经 `cmd.exe` 运行；处理器默认 `timeout` 30 秒；相对 command 路径相对 hooks.json 所在目录 `.agents/`。
- PreToolUse 输入：公共字段 `conversationId`、`workspacePaths`、`transcriptPath`、`artifactDirectoryPath`、`modelName`、`lastUserInput`、`hookEventName`、`cwd`、`rootConversationId`，附加 `toolCall{id,name,args}`、`stepIdx`。文档无 `revision` 字段、无 `invocationNum`（后者在 PreInvocation/PostInvocation）。
- PreToolUse 输出 `decision`：
  - 省略或 `allow`：透传到后续 hook 与普通权限检查（不是自动批准）；
  - `auto_approve`：默认策略会提示时自动批准，但**遵守显式用户配置规则**；
  - `deny`：立即硬阻断；
  - 另有 `ask`、`force_ask`、`deny_unless_prior_grant`；
  - 可带 `reason`、`overwrite`（顶层浅合并进 `toolCall.args`，参数改动会在结果前加说明）、`permissionOverrides`。
- 执行失败：用户/工作区 hooks 在包括 PreToolUse 在内的所有事件上 fail-open（缺失/非可执行、非零退出、超时、非法 JSON、未识别 decision 均被记录并忽略，按无输出继续）；企业管理员必需的 PreToolUse fail-closed。
- PostToolUse 输入增加 `result`、可选 `error`；输出可 `overwriteResult`；默认返回 `{}` 不改输出。
- 文档未提供按调用回读“正式决定引用”的字段或接口。

## 3. CLI 参考与配置发现

- CLI 参考（https://antigravity.google/docs/cli/reference/）：`--server`/`--no-server`/`server`/`agentview`/`--hub`/`--hub-port`/`agentViewOnStart`/`sharedServer` 为 v1.6.0+；本机安装 1.6.4 已包含这些入口。`--remote-control`、`--prompt-interactive`、`--conversation`、`--settings` 存在。
- 配置发现（https://antigravity.google/docs/customization-discovery.md）：工作区 `.agents/` 与祖先至仓库根；个人 `~/.gemini/config/`；Windows `~` 即 `%USERPROFILE%`；插件可附带 hooks；文档说明规则/技能在每轮前重读，hooks 未声称自动重载（实测中钩子通过重启 agy 生效）。

## 4. 远程控制文档（未在本机实测）

- https://antigravity.google/docs/remote-control/ ：CLI 交互模式 `/remote-control [on/off]` 或启动 `--remote-control`；文档称工具确认（y/n）与交互澄清问题可从本地终端或远程 UI 任一侧回应；没有给出请求对象 ID/修订/正式决定引用的公开字段；远程网页不能改设置面板。
- https://antigravity.google/docs/learn/working-remotely/ ：称可从手机/浏览器处理审批步骤，需同一 Google 账号；本机未注册 daemon、未打开官方网页，未验。
