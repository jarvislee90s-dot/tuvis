# Windows Codex 原线程停止：最终验收记录（#239）

**代码候选：** `dfb51e3b99a183b539e28c391d9db6b86e100ae4`，tree `a03157c8c39242b6378e6c4b31410cfcd50320f5`；基线 `8fe0650607373554583257efe9c1665e4332fcc8`。本记录是后续纯文档提交，不改变被测代码。下列“通过”指明实际测试层，不等于 Windows 真机已验收。

**交给试用者的结论：** 手机不应该模拟 Mac 的按键。当前 Windows 普通原生会话可在已核实且有权限的 IPC 路线上确认一次 Stop；没有这条路线时，生产候选没有经验证的 Windows UIA profile，**不能承诺在重连卡住的桌面上远程终止**。应回原桌面核对或手动停止，不要反复点停止，也不要为此清队列。没有 G-live-write，本记录不建议关闭 #239、合并或发布。

## 用户实际能做什么

| 原始需求 | 验收操作与实际观察 | 结论 |
| --- | --- | --- |
| W1 手机停止所见的正在运行回合 | 在普通原生会话空输入框或待决卡打开确认；取消不会发请求。显式确认用冻结的目标仅发一笔；健康 IPC 模拟计数 **IPC 1、UIA 0**。正常文本仍走原队列发送，不随 Stop 切通道。 | **通过（React DOM、模拟桌面 + 真实 HTTP 路由/SQLite 分层验证）**；实际 Windows 已连接 IPC、手机实机未测。 |
| W2 IPC 不可用时，只停止原窗口 | 注入受支持且唯一、原会话/原回合对位的窗口时只调用模拟 UIA 一次（**IPC 0、UIA 1**）。缺少确切证据时不提供 UIA；不激活窗口、不使用模拟按键、坐标点击或通用操作。 | **受限**：窄通道已实现；生产 `PRODUCTION` 为空，真实窗口断线兜底不可用。真实 COM Invoke、官方版本和语言均未验证。 |
| W3 不可停止时，解释原因并保留队列 | 无版本资料、锁屏或目标不唯一、权限不足时不能靠手工开关/重试强行提交；手机就近说明去桌面核对。没有 Stop 时仍可操作已有队列的编辑/撤回；不开放插队和 Windows Continue。 | **通过（模拟界面与拒绝路径）**；报告版本为横线不是断链证据。真实锁屏、登录会话和原机提示未测。 |
| W4 已发、已终止、已恢复分别显示 | 接受请求不显示“已中断”。自然结束记“已结束，未证由 Stop 中断”；能核对原正式中断记录才显示已中断。独立 hold 下不能发队头；明确恢复且工人已退，只清自己的 hold。另有人工暂停时仍不发；解除人工暂停后 A 自然结算才轮到 B，各冻结一次。 | **通过（真实文件 SQLite 与合成证据）**；没有向真实 App 派发 A/B。新的活动观察已到 t2、正式记录仍在 t1 时恢复 409。若本次恢复在提交前被明确拒绝，须以完全匹配的拒绝回执区分它与“可能已恢复”；后续仍需新证据和主动恢复。模拟暂时缺扫描/stamp、正式证明在真正提交前逾期均得到该受限回执；错误身份、旧修订、worker 失联或泛化 409 不能这样解释。 |
| W5 快速点击、切换目标、断网、两部手机、旧回执不能再写 | 另一手机持另一条路线的旧票在首轮已可能写入时收到 409，没有第二次写。已证零写也不能用旧票点第二次。刷新或等待 30 秒本身不构成“可重发”；重启时沿用原证据水位；旧设备、错误回合及迟到结果不能解除别人的暂停。本机曾发出请求但未取得确定回执时，同一稳定目标即使改了路由/代际，只有服务端给出和本次请求完全匹配的旧票失效见证、且签出独立的新票，才重新开放**手动**确认；绝不自动重发。 | **通过（模拟并发、重启、时钟及 UI）**；真实 COM 挂住、真机跨网络/进程调度未测。 |

以上不是一次贯通真手机和 Windows 桌面的端到端成功。真实远程队列、个人 Codex 历史、用户凭据没有用于测试。“停止”的目标是原回合，不是结束整个桌面进程。Mac AX/Continue 沿用既有路径；模拟回归不是 Mac 真机回归。

| 当前候选的可用路径（需要满足条件） | 已实现但缺原机证据 | 不在此次范围 |
| --- | --- | --- |
| 普通原生文字发送照旧；已配对、原回合及正式证据均明确时给 IPC 停止；否则只读说明、核对或回桌面。 | 断线后从原窗口对位唯一 UIA Stop；原机上确认哪一轮真的停止、真实手机与桌面同时观察；实际 macOS 对照。 | 通用键鼠/截图、Windows Continue、优先插队、自动换发送通道、强制清除屏障、改原生配置、发版。 |

## 检查实际做到哪一层

| 证据 | 实际结果及边界 |
| --- | --- |
| 整库 Windows 构建边界 | Linux、Rust 1.101.0，Windows GNU，直接在候选工作树运行：`cargo check --locked --offline -j1 --target x86_64-pc-windows-gnu --features hook-listener,codex-ordinary-native --lib --test codex_ipc_remote --test codex_control_remote --test codex_stop239_windows_probe`，**exit 0**，包含真实生产库及 3 个集成目标，未删减 crate。它是类型/编译检查，不是 Windows 执行、MSVC 打包或桌面验收。生产与测试目标在文首组合提交重新编译（1 分 18 秒）；`--lib` 指生产库，不是执行整库 `cfg(test)`。 |
| 入口到数据的复验 | 在最终源码重新生成、编译并运行的独立夹具：认证后经 Axum handler 与文件 SQLite **20/20**，实际派发器为模拟 IPC/UIA；队列/DAO 与真实事务 **33/33**；从候选源码独立编译窄写闸测试 **14/14**（含卡住、超时后不迟发、目标不唯一、属性读取不完整）；阶段只读观察夹具另复跑 **13/13**，与 14 项重叠，不累计。原正式 reader/SQL/协议阶段 **22/22**，并非云端启动正式 Windows 子进程的结果。 |
| 可见操作与移动端 | 前端提交 `71b141d9`：10 套 Vitest **465 通过、1 项既有 todo**；其中包括实际渲染手机页面、确认/撤销、两设备和迟到回执。全仓 `pnpm check` **exit 0**（能力矩阵、Prettier、ESLint 0 错误/32 既有警告、4867 个中英键、634 个结构化错误码、TypeScript/Vite）；`pnpm build:mobile` **exit 0**。最终后端修订未改变任何前端源码、测试或依赖/配置。结果不是来自真实手机或系统 WebView。 |
| 格式、主线门禁 | `git diff --check 8fe06506...HEAD` 与 `cargo fmt --all -- --check` 均 exit 0。两个标准 Windows GNU Clippy 门禁均使用原 `--all-targets … -- -D warnings`，没有关闭 lint：在中间候选 `7de2aaa0` 上，`marker-helper` exit 101，共 14 条，13 条为同一 `main` 的既有公共 lint、1 条为未修改的 `opencode_native/actions.rs:9011`；`marker-helper,codex-ordinary-native` 的 clippy-driver 被 SIGKILL，exit 101，不能据此判断有没有新 lint。未把独立 [#240](https://github.com/jarvislee90s-dot/tuvis/pull/240) 的修复合入本候选；被生产 lint 遮挡的全目标不得称通过。 |
| 全量及发布 | 既往未裁剪整库 Rust 单测在本机曾被 SIGKILL，不将其列作绿灯。单 PR 的 Actions 跑在推送之后，请核对最终 head 的原始门禁而不是先前分支或基线修复 PR 的状态。不以单测数、交叉编译或 Mac 可按替 Windows 签字。 |

预期环境和重跑方法：仓库根 `pnpm check`、`pnpm build:mobile`，手机点击用例入口见[移动端验收](2026-12-31-windows-stop-mobile.md)。Windows 开发机在 `src-tauri` 中另跑：

```powershell
cargo test --locked --features hook-listener,codex-ordinary-native --lib -- stop239
cargo test --locked --features hook-listener,codex-ordinary-native --test codex_ipc_remote --test codex_control_remote -- stop239 --test-threads=1
cargo test --locked --features native-queue-reader-tests --test native_queue_reader_process -- stop239 --test-threads=1
```

## Windows 11 真机验收卡（均未代测）

1. **先只读，不动窗口。** 用测试账号自建无敏感内容的 A、同名 B；记录候选 SHA、官方 Codex 构建/语言、系统版本和会话状态。在 `src-tauri` 执行 `cargo test --target x86_64-pc-windows-msvc --test codex_stop239_windows_probe -- --ignored --nocapture`。按[只读取证卡](../acceptance/2026-12-31-windows-stop-readonly-probe.md)测 A 运行、A→B、A/T1→A/T2、锁屏、退出及重开。留存脱敏计数及是否能证明“原件、已加载原线程、活动原回合、唯一控件”；不要提交原消息、标题、ID、凭据或用户路径。
2. **证据不足即停。** 另人检查以上样本；只看到唯一窗口、名字或一段按钮 ID，未证活动轮绑定或控件可重用，则 G-live-read 不通过。继续保持零生产 profile，不试写，不用坐标/键盘兜底。
3. **仅在原窗口身份绑定审查通过、获授权的隔离候选上试 UIA。** 手机打开确认→取消，原桌面 A 继续运行、B 原样；再在 A 上确认一次，记录 A 的正式结果、实际调用计数和 B 结果。快速再按、第二手机、切回合、失联或工人挂起都不能另写。请求受理或按钮消失不是 G-live-write 通过。只有独立复核并重验专门代码修改后才可考虑纳入生产 profile。
4. **健康 IPC 对照与队列。** 无需新增 UIA profile；在合成测试会话 A 排 A1、A2，保留人工暂停。手机确认一次：记录 IPC 调用 1、UIA 0、桌面是否中断；只核对/刷新不恢复，只有明确恢复专属暂停并处理原人工暂停后才允许 A1、A2 依次各一次。另测自然结束、旧回执、换轮、手机重进和拒绝态；在独立 Mac 上对照原 Stop/Continue。不让用户在真实工作或真实队列里运行试验。

设计与边界：[产品要求 W1–W5](../specs/2026-12-31-windows-codex-stop.md) · [任务书 T1–T6](../plans/2026-12-31-windows-codex-stop.md) · [数据与正式核对](2026-12-31-windows-stop-durable-proof.md) · [HTTP 交接](2026-12-31-windows-stop-http.md)。
