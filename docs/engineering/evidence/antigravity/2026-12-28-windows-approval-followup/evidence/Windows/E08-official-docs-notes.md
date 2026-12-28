# E08 · 官方文档契约核对（文档，非本机实测）

核对日期 2026-12-28；对照本机 `agy 1.6.4`，仅作为契约说明，实测结论见 E03/E04/E06。

## 权限规则

- 规则三列表 `permissions.allow` / `ask` / `deny`，优先级 `Deny > Ask > Allow`；规则格式 `action(target)`，例如 `read_file(/path)`；`read_file` 目标支持绝对路径或工作区相对路径，目录目标递归。
- Windows 路径在规则评估前规范化：去除盘符并把反斜杠转为正斜杠；CLI 规则位于 `~/.gemini/antigravity-cli/settings.json`。
- 默认 `read_file` 在工作区内由 Auto 模式自动放行；显式 `ask` 优先于默认与 `allow`，暂停等待人工批准。
- 交互卡可扩展目标范围，但本批只按单文件精确规则操作，未扩展范围。

## 钩子

- 位置：工作区 `.agents/hooks.json`、全局 `~/.gemini/config/hooks.json`、插件内 hooks；CLI 不加载 `settings.json` 里的 hooks。
- `hooks.json` 顶层为命名定义；`PreToolUse`/`PostToolUse` 为 `{matcher, hooks:[{type,command,timeout}]}` 数组；Windows 经 `cmd.exe` 执行；默认 timeout 30 s（本批显式设 10 s）。相对命令路径相对 `.agents/` 解析（本批实际配置使用绝对路径以避免歧义）。
- PreToolUse 输入公共字段 + `toolCall{id,name,args}`、`stepIdx`；PostToolUse 另含 `result` 与可选 `error`。文档未给出 `revision`、审批决定 ID 或按调用回读正式决定引用的字段/接口。
- 输出 `decision` 省略或 `allow` 为继续原权限检查（不是批准）；`auto_approve` 遵守显式用户规则；`deny` 硬阻断；`overwrite` 可浅合并改写 `toolCall.args`。
- 用户/工作区 hooks 执行失败（缺失、非零退出、超时、非法 JSON、未知 decision）按 fail-open 记录并忽略；企业必需 PreToolUse fail-closed。
- 文档**未说明**用户拒绝是否触发 PostToolUse；本批实测 Q7/Q9 拒绝均未观察到 PostToolUse，Q8 允许后触发 PostToolUse。

## 配置发现

- 工作区 `.agents/` 与 `AGENTS.md`/`GEMINI.md`；仓库内向上扫描至仓库根（含 `.git`/`.jj`）；仓库外项目仅检查工作区目录本身。
- 个人范围：`~/.gemini/config/`、`~/.gemini/AGENTS.md`、`~/.gemini/GEMINI.md`；CLI 另读若干技能目录（本批均无 hooks）。
- 插件可附带 hooks；本机唯一插件清单无 hooks 键且无 hooks.json。

## 远程控制（官方网页）

- 交互会话 `/remote-control on` 创建该会话的反向隧道并打印/提供可访问链接；随会话退出或 `/remote-control off` 销毁；另有 `agy remote-control start/stop` 常驻守护进程模式（本批未用）。
- 官方网页需同一 Google 账号登录；文档称终端或远程 UI 任一侧可回应工具确认与交互问题，远程 UI 不能改设置；文档未提供请求对象 ID/修订/正式决定引用字段。
