# 环境、版本、权限基线与隔离偏差

## 平台与终端

- 观察日期：2026-12-28（本地）。
- 系统：Windows 11 家庭版 中文版，10.0.26300 x64，NTFS。
- 终端宿主：Windows Terminal + PowerShell 5.1。原窗别名 **A**；测试中因程序崩溃由用户重开过窗口/进程，按进程代际记为：
  - P1/S1：首个完成基线的 agy 进程/会话（约 02:45:02 启动）。
  - P2/S2：重开窗口后的 agy 进程/会话（约 02:51:22 启动，承载 C01b/C03+ 与 C03−）。
  - P3/S3：加入只读观察器后重启的 agy 进程/会话（约 02:59:24 启动，承载 C06 两例）。
- 未开启第二个合成旁窗 B；B 栏统一按任务书填“未验”。

## CLI 实际构建

- 用户先自行删除了原 1.5.31 的 `agy.exe`，随后授权代理执行官方安装脚本 `https://antigravity.google/cli/install.ps1`（已先下载审阅脚本内容）。
- 安装结果：`agy 1.6.4`，安装位置 `%LOCALAPPDATA%\agy\bin\agy.exe`；长度 335,365,632 字节；修改时间 2026-12-28 02:35:37。
- Authenticode：`Valid`；签名者 `CN=Google LLC, O=Google LLC, L=Mountain View, S=California, C=US, SERIALNUMBER=3582691, ...`。
- SHA-256：`A96005A611213C9136A0D54C3B842076C2EE93EE7FD40455E24BD84DA1203018`。
- SHA-512：`23a63ac81eac53b55b62f41638b684a38c80a961a875999e71a14279e6e338582264a270c1fa09871006522839c3af8dd1e22a980f14e6e6728c90fced14bb2c`，与官方 manifest (`.../manifests/windows_amd64.json`) 的 `version=1.6.4`、`sha512` 一致。
- 登录状态：`agy usage --json` 退出码 0，输出未出现登录/鉴权/错误关键字（未打印账号数据）；更新后原登录保留，未执行重新登录流程。
- `agy --help` 已含 `--server`、`--no-server`、`--conversation`、`--prompt-interactive`、`--remote-control`、`--settings`，以及 `server`、`agentview` 子命令；`--hub`/`--hub-port` 也存在。之前 1.5.31 缺失 1.6.0+ 共享服务入口的版本差在本轮已消除。

## 权限/配置基线（测试前，仅读元数据与脱敏摘要）

- 实际数据根：`%USERPROFILE%\.gemini\antigravity-cli`（存在）；`TUVIS_HOME` 未设置。
- `settings.json`（336 字节）：仅含键 `model`、`trustedWorkspaces`；**无** `permissions` 块；原始字节 SHA-256 `F58AE4A12392A2096CDF88D7E25CAF9D8BDB38AFE18BF647D4AA15B5ADD045AC`。
- 全局 `~/.gemini/config/hooks.json`：不存在；全局插件目录 1 项 `chrome-devtools-plugin` v1.14.0，仅 `plugin.json` 与 `skills/`，无 `hooks.json`。
- 测试项目根（用户指定的隔离项目 `Test` 目录）：无 `.agents/`、无 `.agents/hooks.json`、无 `AGENTS.md`、无 `GEMINI.md`；目录本身**非空**，包含用户既有文件（未读取其他文件）。
- 当前模式：TUI 底部显示 `auto · Gemini Helium · low`、提示栏 `Auto mode: edits & safe commands auto-approved (shift+tab to cycle)`；模型 `gemini-helium-low`。
- 服务：`agy server status` = `inactive`；`agy remote-control status` = `Daemon status: not registered`。
- Tuvis：本机未运行 Tuvis，未构建/未使用同候选 Windows Tuvis 构建；无已配对测试手机或 Tuvis 页面参与本轮。

## 隔离偏差（如实申报）

- 原任务书要求“独立 Windows 测试用户、空白测试项目、合成会话和本次配对的测试设备”；本机仅有日常用户配置，未找到独立 Windows 测试账户。
- 用户在看板/提问卡中**明确豁免**独立测试环境，指定使用其已有的隔离测试项目目录 `Test` 和已登录的 `agy` 环境；因此本轮不是独立 OS 测试用户、也不是空白项目，且沿用已有 Google 登录状态。
- 为控制影响：只在该项目顶层创建 5 个无敏感合成小文本（F-A…F-E），未读取项目内任何其他用户文件；未使用附件；未读取业务会话历史；未借用凭据文件内容；未触碰其他 Tuvis/AgY 进程。

## 临时配置变更与恢复

- 备份原 `settings.json` 原始字节（336 字节）。
- 阶段 1（C01b/C03±）：在 `settings.json` 的 `permissions.ask` 下加入仅针对 F-B/F-C/F-E 三个合成文件的精确 `read_file` 规则（相对路径、规范化绝对路径、带盘符绝对路径三种写法，共 9 条）；用户重启 agy 后生效。
- 阶段 2（C06）：在 `Test` 项目临时创建 `.agents/hooks.json`，注册单个只读观察器：
  - 仅匹配 `read_file`；事件 `PreToolUse` 与 `PostToolUse`；`timeout: 10`；命令 `node <测试方只读观察器脚本>`（提交副本见 `evidence/Windows/observer-script.js`）。
  - 观察器只读 stdin JSON、只追加脱敏白名单字段到 `evidence/Windows/observer-events.jsonl`，stdout 恒为空、不返回任何 `decision`/`overwrite`/`permissionOverrides`。
  - 启用前用独立合成样例经 `cmd.exe` 自测：退出 0，stdout 0 字节、stderr 0 字节，日志只含哈希/字段存在布尔。
- 恢复结果（用户退出 agy 后执行）：
  - `settings.json` 按备份字节恢复，恢复后 SHA-256 同为 `F58AE4A12392A2096CDF88D7E25CAF9D8BDB38AFE18BF647D4AA15B5ADD045AC`，长度 336 字节；`permissions` 块已消失。
  - `Test/.agents/hooks.json` 删除，`Test/.agents` 目录删除（该目录测试前不存在）；5 个合成探针全部删除；全局 `~/.gemini/config/hooks.json` 仍不存在。
  - 服务状态仍为 inactive / not registered；无 agy/tuvis 残留进程。
  - CLI 自身写入的测试会话记录（`brain/` 下 S1–S3 的 JSONL 转录、`cli.log` 等）保留在其数据根中，未删除；其中仅含本批合成提示与读取结果，无个人业务内容。
  - 原 `agy 1.5.31` 已被用户自行删除，本次安装的 `agy 1.6.4` 保留（用户明确要求安装最新 CLI）；未回退二进制。
