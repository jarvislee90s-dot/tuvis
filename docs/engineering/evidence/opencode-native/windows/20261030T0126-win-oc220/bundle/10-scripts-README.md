# 复现脚本说明

已复制 46 个脚本到 `scripts/`。它们是**独立脚本**，不依赖任何产品仓库。

复现前提与纪律（必须照做，否则会碰到共享二进制与用户服务）：

1. 用 `launch_ext.ps1` 起隔离实例：显式传 `-Root/-Proj/-LogDir/-Port`，脚本会设置 `XDG_CONFIG_HOME/XDG_DATA_HOME/XDG_STATE_HOME/XDG_CACHE_HOME/TEMP/TMP` 与 `OPENCODE_DISABLE_AUTOUPDATE=1`，并先跑 `opencode debug paths` 证明目录隔离、再 `opencode service set port` 改到空闲端口（只写隔离 config 目录）。
2. 认证串只在进程内从隔离 `<root>/xdg-state/opencode/service.json` 现读，**不打印、不进命令行、不复制原文**；`api.cjs`/`check_reg.cjs` 只输出长度或 sha256 前缀。
3. 只操作脚本自己新建的会话；收尾用 `cleanup5.ps1`（双重校验：命令行含 `serve --service` 且持有测试端口）再 `cleanup4_fs.cjs` 删测试根。
4. 不重跑已有充分实验（迟到打断、always 授权范围、游标协议、字段矩阵）。
5. 需要真实模型的实验（打断、queue 跨回合、mode 映射）不在本包脚本范围内重跑，证据见 `09-other-facts.json`。

主要脚本 → 主题对应：`ext6a/ext6b/ext8c/ext8d` 分页；`ext4/ext14/ext16/ext19/ext20` 附件；`ext12/ext13` 重启；`ext1/ext1b/ext2/ext2b/ext11` 表单与审批。
