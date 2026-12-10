# 探测脚本套件（M6R 验证版 + opencode 实测迭代）

来源：兔维斯 M6R 探测（2026-09-18，经独立评审逐行核验）+ opencode 实测（2026-09-19）新增三件与 WT 定位修复。PowerShell 5.1 环境。

## 运行前核对（先读）

本目录是已留档的历史实验脚本，不是可直接指向用户窗口的通用入口。先按 `../SKILL.md` 分流。只读屏失败走只读样本，不运行启动、注入或解冻脚本。

1. **显式隔离根。** 记录本次获准的项目目录、测试配置及会话根、日志输出目录和 run-id。历史 `$env:USERPROFILE\mam-probe-m6r\` 即使存在，也不能代表本次已隔离。先审核要使用的脚本，确认或在隔离副本中显式重定向其输入、会话扫描、证据输出和依赖文件，不留任何指向日常用户根的默认值。无法确定就不运行。
2. **显式目标身份。** 启动探测会话后记录本次创建的 PID、创建时间、窗口与实际 CLI 的映射。每次附加、发送、截取目标屏或清场前复核，PID 单值或标题不足以证明归属。目标不明确就停止，不扩大搜索或处置范围。
3. **只读正式对账。** `verify-stamp.ps1` 的硬编码 `$roots` 和 `verify-oc.py` 的默认用户库仅为历史实验示例，不得直接运行。只读取本次生成的合成记录或其隔离快照。Windows 的生产 SQLite 只读口径另见 M6R/M9R D3 结论，不由历史探针决定。

`launch-session.ps1` 的旧工具列表不构成产品支持清单。WT 快照差分只帮助找候选，不能单独确认目标身份。下面的参数是脚本历史接口，不是已内置强制隔离或身份验证的承诺。

## 脚本清单

| 脚本 | 用途 | 关键参数 |
|---|---|---|
| `ConIn.ps1` | FFI 基座（dot-source，不直接跑）：附加/CONIN$/写记录/读模式/读占用/复位 | Send-Records、Get-Mode、Get-Occ、Send-Keys 等（读源码顶部注释） |
| `launch-session.ps1` | 起探测会话（conhost/wt × 四家 CLI），记 PID 台账（WT 分支快照差分定位 v2） | -HostKind -Cli -ProjDir |
| `check-sessions.ps1` | 列当前探测会话进程 | — |
| `t0-env.ps1` | 环境基线记录（OS/PS/WT/CLI 版本） | — |
| `probe-mode.ps1` | **P1 定族**：采目标输入模式标志 | -TargetPid -Label |
| `probe-e5.ps1` | **P3 长度阶梯**：80/50ms/150ms 参数化注入 + 会话 stamp | -TargetPid -Stamp -Length -Block -PaceMs -SubmitDelayMs |
| `probe-key2.ps1` | **P4/P5 单键**：VK/字符/方向键/BP 各形态对照 | -TargetPid -Vk/-Char/-VtName（down/up/left/right/esc/enter/bpOn/bpOff） |
| `probe-type.ps1` | 打字/退格清理/busy 探针 | -TargetPid -Text -Backspace -DownOnly |
| `probe-oc-paced.ps1` | **背压节流注入**（慢消费者用：每块后轮询占用率回落再续） | -TargetPid -Stamp -Length -DrainTo |
| `observe-occ.ps1` | 缓冲占用率曲线（后台采样） | -TargetPid -Seconds -Tag |
| `probe-postmsg.ps1` | **冻结解冻**：向宿主窗口 PostMessage 真键盘消息 | -Hwnd -Vk |
| `enum-windows.ps1` | 枚举窗口找宿主 hwnd（Win11 26200 conhost 窗口归 cmd 进程） | — |
| `probe-shot-win.ps1` | PrintWindow 按窗口截图（锁屏可用） | -ProcId -Name |
| `probe-shot-wintitle.ps1` | 按窗口标题截图（**WT 标签页**用——窗口归属 WindowsTerminal 进程，按 PID 抓不到目标标签） | -Title -Name |
| `verify-stamp.ps1` | 会话文件 stamp 命中对账（JSONL 家族，写入确认根基） | -Stamp -Cli |
| `verify-oc.py` | SQLite 存储对账参考实现（opencode：拷贝 db+wal+shm 副本查副本） | -Stamp |

## 通用纪律（与 SKILL.md 八条铁律一致）

- 日志追加式带 run-id 命名，永不覆盖；
- 写入必记 BOOL/实写数/错误码（仅 ok=false 时读 err）；
- ok=true 且实写<分片长 → 从偏移续写；
- 只清本次探针创建且 PID 与创建时间仍一致的进程，不按进程名或窗口标题批量终止。探测进程不滞留附加态（ConIn 自带 FreeConsole 复位）；
- 生产只检测和报告冻结，不自动调用 `probe-postmsg.ps1`。解冻不证明回车未提交，丢回执或未知状态不补发；
- PowerShell 5.1：ESC 用 `[char]27`；严禁经命令行传 `\r` 转义（脚本已内置 -VtName enter / -EnterVK 类开关）。
