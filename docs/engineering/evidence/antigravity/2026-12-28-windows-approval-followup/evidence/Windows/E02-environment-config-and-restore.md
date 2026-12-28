# E02 · 环境、构建、配置来源、隔离偏差与恢复

## 平台与终端

- 观察日期：2026-12-28（本地时区 UTC+8；证据内时间统一记为 UTC）。
- 系统：Windows 11 家庭版 中文版，10.0.26300 x64，NTFS。
- 终端宿主：Windows Terminal 1.25.3551.0 + Windows PowerShell 5.1.26100.10248。
- 交互形态：Google 登录的单会话 `agy` 交互 TUI；本次按用户指示继续使用真实日常账户/真实窗口，不新建隔离 OS 用户、不重新登录（本轮已通过原生提问卡再次明确授权，不沿用上批许可）。

## CLI 构建

- 版本：`agy 1.6.4`；路径别名 `%LOCALAPPDATA%\agy\bin\agy.exe`。
- 长度 335,365,632 字节；修改时间 2026-12-28 02:35:37（本地）。
- SHA-256：`A96005A611213C9136A0D54C3B842076C2EE93EE7FD40455E24BD84DA1203018`（与首批记录同值）。
- Authenticode 签名状态 `Valid`；签名者 `CN=Google LLC`。
- `agy --help` 列有 `--server`、`--no-server`、`--conversation`、`--prompt-interactive`、`--remote-control`、`--settings`、`server`、`agentview`、`remote-control` 等入口。

## 配置发现检查（只读元数据与摘要）

- 个人数据根：`%USERPROFILE%\.gemini\antigravity-cli`（存在）。
- `settings.json` 基线：336 字节，SHA-256 `f58ae4a12392a2096cdf88d7e25caf9d8bdb38afe18bf647d4aa15b5add045ac`；顶层仅有 `model`、`trustedWorkspaces`（7 项）；无 `permissions` 块。
- 全局配置目录 `%USERPROFILE%\.gemini\config`：
  - `hooks.json` 不存在。
  - 插件仅 `chrome-devtools-plugin` v1.14.0；清单键为 `author, description, displayName, keywords, license, logo, name, repository, version`，无 hooks 键；插件目录内无 `hooks.json`。
  - `rules` 目录不存在；`projects` 目录存在（未读取业务项目内容）。
  - `sidecars` 目录存在（未读取内容）。
- 个人规则文件 `%USERPROFILE%\.gemini\AGENTS.md`、`%USERPROFILE%\.gemini\GEMINI.md` 均不存在。
- 技能目录：`%USERPROFILE%\.agents\skills` 存在（只含技能，不含 hooks；未加载为改参处理器）；CLI 技能目录 `%USERPROFILE%\.gemini\antigravity-cli\skills`、`%USERPROFILE%\.gemini\skills` 不存在。
- 本批测试项目为全新空白目录 `<测试项目>`（仓库外独立目录），测试前只含 4 个合成小文本；项目无 `.agents`、`.agent`、`_agents`、`AGENTS.md`、`GEMINI.md`、`.git`、`.jj`、`.gemini`。
- 项目祖先链（`<测试项目>` → 上级 → 盘符根）均无 `.agents`/`.agent`/`_agents`/`AGENTS.md`/`GEMINI.md`/`.git`/`.jj`/`.gemini`；按官方配置发现规则，仓库外项目仅检查 workspace 目录，本机不存在祖先配置来源。
- 未使用 `--add-dir`；无额外加载目录。
- 当前模式与模型：Auto 模式，底部显示 `auto · Gemini Helium · low`（来自用户截图；观察器只记录 `modelName` 存在布尔，不记录模型值）。
- 首批使用的旧 `Test` 非空项目本批未读写、未修改；其 `.agents`、`hooks.json`、合成文件均不存在（清理后复核）。

## 服务与进程代际

- 测试前、R4 后、R5 后、O+/O- 后及清理后，`agy server status` 均为 `inactive`。
- `agy remote-control status` 全程为 `Daemon status: not registered`（含用户执行 `/remote-control on` 期间；使用的是会话内临时隧道，不是常驻守护进程）。
- 未执行 `agy remote-control start`，未安装计划任务/系统服务，未做持久设备注册；用户执行 `/remote-control off` 并退出会话后隧道销毁。
- 无 Tuvis 进程运行；未启动共享服务。
- 进程/会话别名（延续首批 P1–P3/S1–S3 编号，避免冲突）：
  - `P4/S4`：R4 进程/会话，约 2026-12-28T03:16:00Z 启动；承载 Q6（R4）。
  - `P5/S5`：R5 重启后的进程/会话，约 2026-12-28T03:18:13Z 启动；承载 Q7（R5）、Q8（O+）、Q9（O−）；三个请求在同一会话内顺序执行，工具调用彼此独立。
- 旁窗 B：未开启；B 增量全部记“未验”，不填零。

## 隔离偏差（本轮授权与范围）

- 任务书要求独立测试身份与新建空项目；用户在本轮预检后的原生提问卡中明确选择使用真实日常账户/窗口、不新建隔离环境，以避免重新登录。本轮授权独立取得，未沿用上批例外或点击额度。
- 本轮实际使用：日常 Windows 用户与已登录 `agy` 账户 + 仓库外全新空白测试项目 `<测试项目>`。
- 为控制影响：项目内仅创建 4 个一次性无敏感合成文本（R4/R5/O+/O−各一，各含随机首行标记）；只向 `read_file` 发起约定的单文件读取；未读取 `Test` 项目或日常业务会话内容；未复制凭据；未触碰 `~/.tuvis` 日常数据。
- 用户在当前 agy 窗口执行了 R4/R5 的本地选择与 O+/O− 的官方网页选择；执行方只读观察、核对脱敏日志与文件元数据，未代点、未改写决定。

## 临时配置变更与恢复

详细哈希与计数见 `settings-restore-summary.json`。

1. 变更前备份 `settings.json` 原始字节（336 字节，SHA-256 `f58ae4…45ac`）。
2. 2026-12-28T03:15:16.775Z 写入 `permissions.ask`：仅对 4 个合成文件各加一条带盘符绝对路径、正斜杠写法规则（未叠加多种路径写法）。写入后 665 字节。
3. 用户重启启动 P4 并接受新项目信任提示；`agy` 将本项目加入 `trustedWorkspaces`（7→8），并保留 4 条 ask 规则；此时 715 字节。
4. 2026-12-28T03:17:52.833Z（R4 完成后）在 `<测试项目>/.agents/` 放入只读观察器 `observer.cjs` 与 `hooks.json`（PreToolUse/PostToolUse，matcher `^read_file$`，timeout 10，命令经 `cmd.exe` 调用 `node <测试项目>/.agents/observer.cjs`）；未写入全局 hooks。
5. 恢复前比对：仅 `permissions` 与 `trustedWorkspaces` 两个键相对基线变化；`model` 未变；`trustedWorkspaces` 仅新增测试项目 1 项、无移除；其他键逐项相等。判定可安全恢复。
6. 2026-12-28T03:38:13.464Z 按基线原始字节恢复 `settings.json`：336 字节，SHA-256 回到 `f58ae4…45ac`，`permissions` 消失，信任数回到 7。
7. `<测试项目>` 整个删除（含 4 个合成文本、`.agents/observer.cjs`、`.agents/hooks.json`、`observer-events.jsonl`）；全局 `hooks.json` 仍不存在；无 agy/Tuvis 残留进程；`server` 仍 `inactive`，`remote-control` 仍 `not registered`。
8. CLI 自身写入的测试会话记录（brain 下本批新增的 S4/S5 两个会话目录及相关内部文件）保留在 CLI 数据根中，未删除；其内容仅含本批合成提示、工具事件与合成首行，无个人业务内容。
9. 未修改 `docs/MASTER-PLAN.md`、产品代码、用量采集、GitHub、分支历史或其他用户配置。
