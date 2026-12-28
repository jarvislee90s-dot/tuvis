# E07 · 清理、恢复与残留清点

## 恢复动作与结果

- 2026-12-28T03:38:13.464Z 恢复 `settings.json` 基线原始字节：
  - 恢复前 715 字节，SHA-256 `12f7558d89e3a5108cca28fe3bcfc3cb8779ee97a5819f297343ddc0df3d390e`，仅含 `permissions.ask`（4 条本批规则）与 `trustedWorkspaces`（仅新增本批测试项目 1 项）相对基线变化，`model` 与其他键未变。
  - 恢复后 336 字节，SHA-256 `f58ae4a12392a2096cdf88d7e25caf9d8bdb38afe18bf647d4aa15b5add045ac`，与测试前基线逐字节一致；`permissions` 消失，信任数回到 7。
- 删除整个 `<测试项目>`（测试前为全新空白目录），其中清理：
  - 4 个合成文本：`r4-deny.txt`、`r5-deny.txt`、`o-plus.txt`、`o-minus.txt`
  - `.agents/hooks.json`、`.agents/observer.cjs`
  - `observer-events.jsonl`
  - 删除后该目录不存在。
- 用户已执行 `/remote-control off` 并退出 agy；无 agy/Tuvis 残留进程；`agy server status` = `inactive`；`agy remote-control status` = `Daemon status: not registered`。
- 全局 `%USERPROFILE%\.gemini\config\hooks.json` 仍不存在；未安装全局钩子。
- 旧 `Test` 目录未触碰：复核无 `.agents`、无 `hooks.json`、无本批 4 个合成文本。
- 本批未创建/修改 Tuvis 数据目录 `~/.tuvis`；未构建 Tuvis；仓库工作区未写入本批文件（见 E01）。
- 只读时间线 watcher 进程已停止（观察结束）。

## 残留（已知且保留）

- CLI 自身写入的数据根中新增本批 2 个会话目录（别名 S4/R4、S5/R5+O++O−）及相关内部索引/历史文件；仅含本批合成提示、工具事件与合成首行，无个人业务内容；按首批处理方式未删除 CLI 内部会话数据。
- 日常 `settings.json` 已恢复基线；无带盘符测试规则残留。
- 无后台守护进程、无计划任务、无常驻服务新增。

## 清理后复核

- 进程：无 `agy.exe`、无 `tuvis.exe`、无观察器 node 残留（watcher 已停止）。
- 服务：`server=inactive`；`remote-control=not registered`。
- 配置：`settings.json` 字节数与 SHA-256 同基线；全局 hooks 不存在。
- 项目：`<测试项目>` 已删除；`Test` 目录无本批新增项。
- 仓库：HEAD `45268a86…`；无本批写入、无提交/推送。
