# 远程 Web 第二阶段双门验收记录

> 行动基线：`c5fe10533ede68c41e5e6b285e2d9854bcca8eee`。附件更新单独保存为任务材料提交 `b6028f18`，不计入产品实现。
> 最终验证对象：**本文件所在的最终 HEAD**。完整 SHA、提交清单、工作区状态、bundle 大小/校验及最终全量退出码见仓外 `/mnt/tos/workspace/final-results.md`。覆盖表见 `2026-11-28-remote-web-ui-follow-up-coverage.md`。
> 本记录不把历史绿灯、Gallery、jsdom、合成 API 或静态截图换算为真实宿主通过。真实设备与宿主不可用时，对应结论保持「未验」。

## 1. 环境与证据边界

| 项 | 实际环境 |
| --- | --- |
| OS | Ubuntu 22.04.5 LTS x86_64，平台卷 `/mnt/tos` |
| 初始工具链 | Node `v22.22.3`；初始无 pnpm / rustc / cargo / rustup |
| 本轮工具链 | pnpm `12.23.0`；Rust/Cargo `1.100.1`；rustfmt `1.11.0`；clippy `0.1.100` |
| 浏览器 | Chromium `146.0.7680.31`，Playwright Core 驱动真实浏览器 |
| 补充测试运行时 | Node `v24.16.0`（项目 engines 允许）；用于规避 Node 22 + 平台卷冷启动下 Vitest worker 60s 启动门 |
| Windows 交叉目标 | `x86_64-pc-windows-gnu`；交叉 check/clippy 不替代 Windows 真机 |
| 真实设备 | 无手机、平板、物理键盘、PWA 独立窗口、横屏软键盘或系统减少透明度环境 |
| 真实宿主 | 无可操作的 Windows / ZCode / Codex Desktop。仅发现 Codex CLI，不能替代 Desktop IPC 验收 |
| 原始日志 | `/mnt/tos/workspace/verification/2026-11-28/`；逐轮代理流水不入库 |
| 浏览器脚本 | `/mnt/tos/workspace/verification/browser/`；生产 UI 使用 `dist-mobile`，明确标注的合成 API 只用于可重复 UI 场景 |

Node 22 第一次直接初始化 jsdom 实测约 98 秒，最小 fork/jsdom 在 60 秒启动门失败；VM pool 可执行真实断言，Node 24 最小 fork/jsdom 通过。冷启动、worker 超时、Cargo 并发半成品和依赖下载中断均单独留痕，不计为产品断言红绿。

root 自带 `cap_dac_override` 会使 0000 权限仍可读，导致五个权限测试前提失败。最终 Rust 全量移除 `cap_dac_override,cap_dac_read_search` 后执行，**不排除任何测试**；同一测试二进制的 `unreadable` 组为 24/24（`backend-unreadable-capdrop.log`）。

## 2. 基线红灯与可复用实现

### 2.1 可复核的基线红灯

| 项 | 基线可观察失败 | 原始证据 |
| --- | --- | --- |
| R05 同地址换主机 | 新主机代际与恢复请求目标断言 2 失败，另 106 通过；`expectedHostId` 与工具身份缺失 | `frontend-r05-red-vm.log` |
| R02 屏障绑定实际回合 | 重启首帧 B 归属与同 PID 人工 X 反例共 3 个断言失败 | `backend-r02-r03-red.log` |
| R06 ZCode 草稿版本门 | send/enqueue 的 A→B→A 误清与卸载后原版本未清，4 个断言失败 | `frontend-r06-red-vm.log` |
| R09 跨标签页偏好 | 同一 Chromium 两页：甲置顶、乙 compact；刷新后 pinned 区为 0，存储 `pinned:{}`，compact 保留 | `68-baseline-r09-two-tabs-red-fixed-script.log` |
| UI-B reserved / unknown | 两行 edit/retract 均未禁用，recheck 入口为 0 | `69-baseline-ui-b-queue-red.log` |
| UI-B 草稿保护 | 已有草稿点取回：确认框 0、撤回请求 1、草稿被队列正文覆盖 | 同上 |
| UI-C 新建焦点 | 初始焦点在弹层外；Tab 进入后台控件；Escape 不关闭；关闭无回焦 | `70-baseline-ui-c-create-focus-red.log` |
| UI-C 运行中外观 | 服务器 A→B 后 6.5 秒仍为 A，`/ui-config` 仅请求 1 次 | `39-ui-c-live-config-red.log` |
| UI-C 主机镜像 | pending 读旧全局镜像、A 写全局 key、B 保留 A，3 个断言失败 | `46-ui-c-scope-red-minimal-runner.log` |
| UI-C 桌面保存反馈 | 保存失败后无就地错误元素 | `48-ui-c-save-error-red-minimal-react.log` |
| Codex Desktop 专用接力 | 6 个新场景失败：跳过未知、镜像锁/错误、领取前后暂停、写前拒发留队、暂停恢复归属 | `codex-relay-red-retry.log` |
| ZCode R04 / 接力 | unknown 实际 stop=1/send=1；旧库两次重启出站 `[B,B]`，宿主本地 failed/cancelled/unknown 错发 B | `zcode-r04-relay-r04-red.log`、`zcode-r04-relay-relay-red.log` |

早期 Vitest / Cargo 环境失败不当作产品红灯，保留在原日志中。完整预验还暴露了旧队列测试共享 `PROCESS_BOOT`、F01 同源回合证据、RemoteSettings 同 scope 镜像、R08 panic 与 R09 日志重放问题；对应修复和复跑均保留，不以定向绿灯掩盖全量红灯。

### 2.2 基线生产 UI 可直接复用的行为

以下均操作基线 `dist-mobile` 的真实生产入口，不是 Gallery。会话与 API 为明确标注的合成 UI 数据，不证明真实宿主：

| 场景 | 结果 | 原始证据 |
| --- | --- | --- |
| 自动档位与断点 | 320/360→乙，879→乙，880→乙丙，1199→乙丙，1200/1440/2560→甲乙丙；各视口无横向溢出 | `65-baseline-production-layout-matrix.log` |
| 六组合、同档/跨档 | 六组合同一入口可达；手动甲乙同档保持；跨档乙丙，再放宽甲乙丙 | 同上 |
| 草稿、文件与设置往返 | 设置页 inert 保留工作区；返回后草稿、文件预览与布局保持 | 同上 |
| 三排序 × 两密度 | 六种生产视图均可操作，时间/状态排序次序正确 | `66-baseline-production-board-matrix.log` |
| 项目与置顶（单页） | 同名异目录分组、组序刷新恢复、六视图置顶去重 | 同上 |

这些结果支持「不重做首轮合格 UI」，不替代最终 HEAD 复跑。

## 3. R01–R10 与两个专用接力结果

状态「定向通过」只指下列生产代码/受控边界；最终 HEAD 的组合结果统一见 §5 与 `final-results.md`。所有真实宿主收发仍为未验。

| 项 | 实际生产改动与验证证据 | 状态 |
| --- | --- | --- |
| R01 防重发保留门 | `inject/queue.rs` 保留既有预留/账本；`backend-r01-final.log` 两条各 1/1，第三条 Linux 注入平台项 1 ignored。不同项预留与可能已写出不得普通重投的断言保留 | 定向通过；平台注入未验 |
| R02 屏障绑定实际回合 | `inject/queue.rs`、`inject_relay_barrier.rs`、`scan_bus.rs`、`watcher.rs`：真实 turn/channel/dispatch 关联，fresh evaluate、写前二次复核、token/CAS；第二次复核零出站瞬时失败只清本次未提交占位，恢复后同一前序 FIFO 只派一项（r03_second_ 3/3）；`backend-r02-final-formatted.log` 40/40、4 ignored；旧事件、同 PID 人工回合与首帧 B 反例保留 | 定向通过；真实终端未验 |
| R03 通用终端自然终态 | `backend-r03-final.log` r03_ 10/10；`backend-r03-final-formatted.log` r03r 55/55、natural evidence 1/1；D23 21/21、F01 9/9。屏读 None、不可写、审批、失败/取消/未知均不自动派；无真实 turnId 来源及 Kimi 禁用 | 定向通过；**生产当前按设计禁用**，真实终端未验 |
| R04 ZCode 官方队列不明不得先停 | `zcode-r04-relay-original-r04.log` 7/7、remote 37/37；连续 unknown stop/send=0，已知转未知 stop=1/send=0，已知一致 stop=1 且仅所选项 send=1 | 定向通过；真实官方队列未验 |
| R05 已确认目标主机 | 稳定安装 hostId、expectedHostId/工具身份与写前副作用 fail-closed；前端 108/108，`r05_` 4/4；旧 open/create 测试迁移到显式身份契约，生产 guard 未放宽 | 定向通过 |
| R06 ZCode 草稿版本门 | 共享工作区版本捕获与条件清稿；send/enqueue 的 A→B→A 与卸载重挂 4/4（`frontend-r06-green-vm.log`），邻接由最终全量复验 | 定向通过 |
| R07 附件批次与 Codex 核对 | 提交 ID 冻结附件批次；自动/手动 delivered 只结算原 owner，新草稿保留且不重新开放旧发送；`frontend-r07-main-green-final.log` 5/5、附件 1/1、empty-send successor 1/1；UI-B 177/177 | 定向通过 |
| R08 原创建请求跨重启跟踪 | 原 requestId+host+tool+path+session 原子认领；数字 taskId 不能单独上板；panic 后内存及持久记录均 `uncertain=true`，原请求重放不再次 spawn。`r08_` 4/4、create 32/32、前端 96/96 | 定向通过 |
| R09 跨标签页按操作更新 | Web Locks 与无锁追加日志；快照 `appliedOperationIds` 只跳过已合并项，连续非幂等移组恰好一次。Board+偏好 111/111，双页 pinned/compact 保留 | 定向通过 |
| R10 选项共享写门与有序回读 | 会话/通道 operation owner、revision 回读、operationId 去重；`final-r10-frontend-rerun.log` 4 文件 106/106。ModeBar 忙态等待真实 finally，不再用固定微任务次数误判 | 定向通过 |
| Codex Desktop 专用接力 | 接力 7/7、Desktop 集成 112/112、真实 duplex IPC 正负例 2/2；最新未知 Turn、锁/错误、领取前后暂停、写前拒发留队均保留零 `start_turn` 负例。恢复绑定持久 `pause_token`：迟到 P1 不得清 P2，409 时零 settle/零出站，缺身份且仍有暂停 fail-closed；定向 9/9 + 1/1，前端邻接 168/168 | 定向通过；Desktop 宿主未验 |
| ZCode 本地队列专用接力 | `zcode-r04-relay-original-unit.log` 18/18、local queue 203/203、remote 37/37；旧库两次重启 send=0，failed/cancelled/unknown 留队，成功正例仅 B send=1。控制组曾 931/932，hub 时序单例复跑通过，原始失败保留 | 定向通过；ZCode 宿主未验 |

补充全量预验：默认并行 `backend-full-lib-final.log` 为 5262 passed / 6 failed / 81 ignored；其中五个是上述 root 权限前提，另一个是 `queue_held` 在路由阶段返回 `not_injectable / platform`。基线 `inject/routing.rs` 与当前一致，FakeInjector 位于路由之后，无法绕过 Linux 平台拒绝。原 HTTP 用例与相邻注入用例一样补齐 Windows/macOS 平台门，FIRST 状态断言移到 itemId 前，全部 held/unknown、撤回和出站断言保留；另新增 Linux 可执行的真实 jump/双持久失败/forced-held/列表/sweep/reconcile/retract 用例，同过滤器为 **1 passed、1 ignored**，三条既有核心防重发用例也各 1/1。Linux 不把 ignored 写成通过。最终全量重新执行，不沿用这条预验作为最终结论。

## 4. UI-A／B／C 结果

### UI-A 对话两级折叠

Codex Desktop 已接入生产 `SessionDetail`：UI 141/141 与生产构建通过。完成回合默认收起、最终正文在外、外层/内层可展开，`commandExecution` 只渲染结构化卡，旧文本仅在结构无效时降级；pending 按提交安全的一次性 timeline/dock 分配，不重复、不从 dock 跳回 timeline。无可靠 duration 不展示。ZCode 与通用来源继续按证据逐工具降级。

真实 Desktop 的运行、失败、取消、中断、插话、子代理、历史翻页、重启与 duration 语义仍未验；接力、金样和合成 UI 不替代这些场景。

### UI-B 生产队列逐项操作

通用生产队列为 177/177；`ui-b-production-queue-green-rerun.log` 证明 reserved/unknown 普通动作禁用且提供只读核对，取消取回零撤回，确认只处理所选项，剩余顺序 `[2,3]`，核对无新增写请求。取回在途锁正文和附件，轮询后的保护态会使命中前的确认失效。Codex / ZCode 专用行保留各自目标版本与能力边界。

### UI-C 全规格收口

- 外观 scope/hostId、有序刷新、失败来源、单飞、超时/abort、隐藏页生命周期与保存反馈均有定向测试；真实 Chromium 保存失败、草稿保留和重试通过。
- 新建弹层生产验证初始聚焦、16 次 Tab 圈定、Escape 关闭与 `create-open` 回焦；Shift+Tab 与状态恢复由组件/全量测试复验。
- 运行中配置按正确 hostId 自动从 A 更新到 B，皮肤/字体/圆角同步；普通断连保留最近镜像但标为 mirror，无配置回默认，不冒充已同步。
- 独立视觉发现的三个 Important 已修：等待卡首帧不透明、暖纸次要文字约 4.70–5.11:1；Board 当前会话统一 selected/accent-edge，不再用工具品牌淡底；桌面新建/历史显示名称，窄屏保留图标与可访问名称。
- `final-visual-important/` 含 360/1440 × 浅/深 12 张生产截图和 `run.log`，六组主题切换均无 pageerror。最终 HEAD 复拍结果见 `final-results.md`。

可切换蓝／橙／石墨 DIY 强调色仍明确延期。真实触屏、横屏软键盘、安全区、PWA、缩放、系统减少透明度和真实宿主能力矩阵未验。

## 5. 同一最终 HEAD 双门与全量命令

下表固定最终执行项与日志名。**实际退出码、测试计数和结论统一记录在 `/mnt/tos/workspace/final-results.md`，不以本表预先填写通过。** 每个命令均单独执行；单项失败不跳过其余项。

| 门 / 命令 | 原始日志 |
| --- | --- |
| 生产 UI：最终 `dist-mobile` + Chromium，布局/断点、六看板、双标签、焦点、队列、Codex 折叠、运行中配置、360/1440 浅深视觉 | `final-ui-layout-matrix.log`、`final-ui-board-matrix.log`、`final-ui-two-tabs.log`、`final-ui-create-focus.log`、`final-ui-queue.log`、`final-ui-codex-fold.log`、`final-ui-live-config.log`、`final-visual-important/run.log` |
| 前后端消息 E2E（真实宿主） | **未验**；无可用真实宿主，不用合成 API 冒充。夹具/出站计数见 §3，复跑步骤见 §6 |
| `pnpm check`（Node 24） | `final-frontend-check.log` |
| `pnpm test`（Node 24） | `final-frontend-test.log` |
| `pnpm build:mobile`（Node 24） | `final-build-mobile.log` |
| `cargo fmt --check` | `final-rust-fmt.log` |
| `cargo check` | `final-rust-check.log` |
| `cargo clippy -- -D warnings` | `final-rust-clippy.log` |
| capdrop 环境执行 `cargo test --features marker-helper -j 2` | `final-rust-test.log`、`final-rust-test-environment.log` |
| Windows `x86_64-pc-windows-gnu --all-targets --features marker-helper` check / clippy | `final-windows-check.log`、`final-windows-clippy.log` |
| 未参与实现的最终代码 reviewer、test-runner、视觉 reviewer | `final-independent-code-review.log`、`final-independent-test-runner.log`、`final-independent-visual-review.log` |

生产构建另核对不含 Gallery/仿真入口。`tests/stream-globals.ts` 只由 Vitest setup 引入，不进入生产包。

## 6. 真实设备／宿主本机复跑步骤

1. 从 `tuvis-final.bundle` 取回 `feat/remote-web-ui-rework` 的最终 HEAD，核对 `final-results.md` 的 SHA 与 bundle verify；不要只用工作区截图替代提交内容。
2. 安装项目 engines 允许的 Node（建议 Node 24）、pnpm、Rust 与平台原生依赖；`pnpm install --frozen-lockfile`，分别跑 `pnpm check`、`pnpm test`、`pnpm build:mobile`。保留每个退出码，不以排除失败用例的命令替代全量。
3. 在 `src-tauri/` 跑 §5 的 Rust 全量。root 下需同样移除两个 DAC 能力，或以非特权用户执行，确保 0000 权限前提真实成立。Windows 宿主另跑 CI 同款交叉检查；交叉编译不等于真机。
4. 使用隔离 OS 用户、隔离 `TUVIS_HOME`、隔离工具 profile 和脱敏测试目录启动 Tuvis。不得写真实使用量账本、真实会话队列或生产配对设备。
5. 配对一台受控浏览器，确认 `/host` 的稳定 hostId、工具/版本/通道、会话 ID 与测试账号。记录浏览器、视口、皮肤和设备；手机补 320/360 CSS px、横屏软键盘、物理键盘、PWA、缩放和适用的辅助技术。
6. 对通用终端先按 `.agents/skills/win-console-inject-probe` 取得当前工具/版本的活体屏读与注入证据。没有该证据的来源不得开启自动接力。
7. Codex Desktop 在隔离 Thread 执行：直接发送；运行中入队 B/C；A 自然结束只派 B；B 自己的新 Turn 自然结束才派 C。逐项记录 UI actionId、后端请求、`start_turn` 次数、实际 Thread/Turn ID、账本与回执。再覆盖 steer、撤回、取回、审批、失败、取消、重启、断线、迟到与重复回执。
8. ZCode 在隔离官方会话分别核对 Tuvis 本地队列与官方队列。连续 unknown、已知转 unknown、处置缺失、目标漂移时 stop/send 必须均为零；已知一致的正例最多 stop 一次、发送所选项一次。宿主本地前序失败/取消/未知不得自动接力。
9. 外层折叠另取真实历史与实时样本：运行、完成、插话、审批/问答、失败/中断、子代理、翻页、重连。确认稳定 Turn ID、终态与内容归属；缺证据时保留逐工具折叠，不从界面颜色或队列状态推断。
10. 对账真实宿主实际接收，不得仅凭 UI 行消失或截图宣称已送达。可能已写出但未知的消息保持「结果待核对」，不得普通重投；新版本草稿不得被旧回执清掉。
11. 新建与恢复使用隔离项目：核对实际首句只写一次，只有原 host/request/tool/session 全匹配才跳转；宿主重启复用数字任务号不得承接。只读历史零恢复请求，恢复不创建新历史、不发首句。补跑 `queue_held_double_persist_failure_forces_held_and_retract_clears` 等 Windows/macOS 注入平台用例，Linux ignored 不算通过。
12. 将脱敏的宿主版本、通道、请求/出站计数、Turn/队列 ID、账本与回执追加到验收记录。未执行的设备或场景继续标「未验」，不要改写成通过。

## 7. 最终交回

最终 HEAD、起止 SHA、提交清单、工作区状态、bundle verify/大小、全量门禁、独立 review 和残余风险统一见 `/mnt/tos/workspace/final-results.md`；原始命令证据保留在上述仓外目录。

残余 Minor：看板操作日志与 `appliedOperationIds` 尚无 compact，长期高频操作可能增长 localStorage 占用。无锁跨标签下贸然删除日志会让陈旧快照覆盖后无法恢复操作；本批不以可能丢独立操作的清理换取有界存储。写入失败不会冒充持久成功，后续 compact 须先证明有锁/无锁收敛均不回归。

全程不推送、不合并、不打 tag、不发布。
