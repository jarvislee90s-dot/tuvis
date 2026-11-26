# 远程 Web UI 改版集中 review 修复验收记录（F01–F10）

> 分支：`feat/remote-web-ui-rework`（本地）
> 修复基线：`77ee87e9`（设计基线 `75f7e15f`）
> 代码 HEAD：`7e77cdd3`；本验收记录提交紧随其后。
> 代码范围：`77ee87e9..7e77cdd3`，39 个提交，70 个文件，+13118 / −1765
> 未 push / merge / tag / release；未修改 `demo/`、`docs/MASTER-PLAN.md`、定稿 spec 或 plan。
> 执行方式：subagent-driven-development；每任务由未参与实现的独立代码 reviewer 验收；F09/F10 另由独立 ui-worker 做同皮肤/同视口视觉对照。

## 1. 逐任务结果

| 任务                   | 提交范围                                                                                      | 交付                                                                                                                          | 测试/门禁                                                                                       | 独立 review / 视觉                                                                                    | 状态                         |
| ---------------------- | --------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------- | ---------------------------- |
| F01 通用队列积压事件   | `77ee87e9..b035933a`                                                                          | `TerminalGate` 增加 `Dispatching`，事件携带 `scan_epoch`，注入成功后落定边界；旧运行/旧可输入事件、扫表、启动对账不得提前派 C | `inject::queue` 53–75 passed；`remote::watcher` 10；`adapter::scan_bus` 66；fmt/check/clippy 绿 | 5 轮 review，最终 Approved（限“积压事件不二次派发”）                                                  | 通过（有限）                 |
| F02 ZCode 插队确认绑定 | `b035933a..bab69657`                                                                          | 确认框绑定 item/version/executionId；服务端拒绝 A 已结束/换 B/目标消失；正常路径 stop1+send1                                  | 前端 24 + 服务端 5 回归；mobile 2041；zcode_control 900                                         | 前端 + 服务端 Major 修复后 Approved；共享歧义文案 minor 留账                                          | 通过                         |
| F03 通用终端停止证据   | `bab69657..ce80ad65`                                                                          | Esc 前置硬门、interruptConfirmed、严格入口/停后扫描、最终帧残留、持久 `held_reason` + forced-held、sent_persist_failed        | `inject::queue` 75；server queue 132；DAO/migration 7；前端 113；mobile 3646                    | 5 轮 review，最终 Approved；真实终端未验                                                              | 部分未验                     |
| F04 发送回执草稿版本   | `ce80ad65..5385e196`                                                                          | Workspace `draftVersion` + `clearDraftIfVersion`；所有成功/受理/入队/迟到成功路径条件清稿；`WorkspacePatch` 排除 draft        | 定向 189；mobile 2063                                                                           | 3 Major 修复后 Approved                                                                               | 通过                         |
| F05 换绑主机隔离       | `5385e196..e8e68cf2`                                                                          | 配对 epoch、旧 403 失效、workspace/prefs 按 host 隔离、`/host` 身份门+超时重试、首帧系统默认主题                              | mobile 2089；定向 128                                                                           | 1 Blocker + 4 Major 多轮修复后 Approved                                                               | 通过（正常判废/重配）        |
| F06 ZCode 队列处置     | `e8e68cf2..a24d2c10`                                                                          | 停止前 CAS 官方队列；stop/send 最终写前复核；设备改名稳定 device_id 收口                                                      | `local_queue` 184；zcode_control 913；全量 zcode_control exit 0                                 | 2 Major + 1 Important 修复后 Approved                                                                 | 通过                         |
| F07 新建受理未知       | `a24d2c10..f54d620d`                                                                          | 400/409/403 分诊；网络/5xx/非法 2xx → 受理未知，保留表单+回查，无重试入口                                                     | CreateSessionSheet 61 + create-api 22；mobile 2096                                              | 2 Major + Minor 修复后 Approved                                                                       | 通过                         |
| F08 晚到主机偏好       | `f54d620d..a00997a2`                                                                          | early pin 目标态、move before 方位、可见路径补种；以磁盘记录为底重放                                                          | Board + board-prefs 105；mobile 2108                                                            | 多轮修复后 Approved                                                                                   | 通过                         |
| F09 单一会话选项入口   | `57db1382`、`22764aea`、`b5c5d5db`、`f255a2c4`、`2df76ff9`、`7e77cdd3`（F10 `0a369151` 交错） | step/toggle/只读/未知回退 ModeBar；可等价时新带唯一摘要；状态行移出滚动卡槽；迟到回执会话级；成功切换触发同步                 | SessionDetail 130；ModeBar 34；SessionOptions 38；MessageComposer 114；mobile 2138              | 代码 review 5 轮，核心契约通过；2 个并发回执/摘要 Important 已按裁决留作后续加固；ui-worker 视觉 PASS | 通过（2 项已登记加固）       |
| F10 页签统一选中态     | `57db1382..0a369151`                                                                          | 移除 violet 实底，统一 `.ui-tab`（selected/accent-edge/accent-label/inset 2px/焦点环）                                        | SessionDetail 114；mobile 2117                                                                  | 代码 review 仅视觉门禁未闭环；ui-worker 浅深 360/720 文件/子代理选中 + 焦点 PASS                      | 通过（键盘激活焦点保留未验） |

### F09 留作后续加固的两项（裁决）

1. 连续两次成功切换若回执文案相同，第二次不触发工具带重读。展示层按文案去重，刷新信号应按操作递增。
2. 较慢的后台 mode GET 可能覆盖工具带更新的写后读；两条路径应共用读取序号。

裁决：真实但非本任务“单一入口/摘要”验收的承重点，无下游任务依赖；保留为后续硬化项。若判断错误，影响是权限摘要短暂显示旧值，下一次读取收敛。

## 2. 独立 review / 视觉证据

- 执行账本（逐任务报告、裁决、fix round）：`.superpowers/sdd/2026-11-26-review-fixes/progress.md`
- 逐任务报告：`.superpowers/sdd/2026-11-26-review-fixes/task-{1,2,3,4,5,6,7,8,9,10}-report.md`
- review 包：`.superpowers/sdd/2026-11-26-review-fixes/review-*.diff`
- F09/F10 截图：
  - `evidence/f09-options-{360,720}-{light,dark}.png`
  - `evidence/f09-fallback-360-light-fixed.png`
  - `evidence/f10-tabs-{files,subagents}-{360,720}-{light,dark}.png`
  - `evidence/f10-tabs-files-focus-720-dark.png`
- 视觉结论：F09 新带单入口/一行摘要 PASS（回退裁切修复后）；F10 选中态/焦点 PASS；F09 直接可选载荷为合成 API，真实宿主能力未验。

## 3. 最终门禁

| 门禁                                    | 结果                                                                                                                                                                                                                          |
| --------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `pnpm test`                             | 266 文件 / 3733 passed / 5 skipped                                                                                                                                                                                            |
| `pnpm check`                            | exit 0；i18n 3491 键；错误码 367/368（legacy 5）；build 通过；lint 0 errors / 7 既有 warning                                                                                                                                  |
| `pnpm build:mobile`                     | 通过                                                                                                                                                                                                                          |
| Rust 全量 lib                           | **未全绿**：5146 passed / 2 failed / 40 ignored；失败均为 `remote::server::tests::session_open_endpoint_*`（`spawner 恰被调用一次` 实为 2；`RESUME_ALL_CHANNELS_FAIL`），单测隔离复跑仍失败，F01–F10 未触及 session-open 路径 |
| Rust lib（排除 8 个 session-open 用例） | 5140 passed / 0 failed / 40 ignored                                                                                                                                                                                           |
| Rust 集成目标                           | 54 个目标 / 6316 passed / 0 failed / 48 ignored                                                                                                                                                                               |
| Rust 定向                               | F01/F03 `inject::queue`、F06 `zcode_control`/`local_queue`、F02/F07/F08 前端定向、F04/F05/F09/F10 mobile 全量均通过                                                                                                           |

> Rust 两个失败按“环境/既有测试问题”登记，**不得当作通过**；需要单独排查 macOS Terminal.app/iTerm2 spawn 与测试夹具。

## 4. 未验与残项（不得勾通过）

- 真实 Windows/ZCode/Codex Desktop 宿主：终端注入、屏读、停止时序、回合身份、原生 steer、重启、force-continue、恢复/信任弹窗。
- F03：`held` 行无自动过期；`held`/`failed` 双写都失败后跨重启的强制 held 丢失（已裁决为受控残留）；真实终端 Esc/补扫延迟未验。
- F05：未判废时原地换主机不覆盖；host-map 写失败后的内存归属跨整页刷新丢失。
- F09/F10：真实 320 触屏、软键盘、浏览器缩放、减少透明度/高对比、PWA 独立窗口；F10 键盘激活后的焦点保留未验；F09 直接可选载荷为合成 API。
- 既有 minor：ZCode `result_type` 待裁决；T09 模态焦点 trap；T08 `refreshing` 透传；T11 队列逐项动作生产接线；T16 codex adapter 契约。

## 5. 交接

- 新 HEAD：`7e77cdd3`；相对 `77ee87e9` 39 提交、70 文件。
- 交付后停止；不 push/merge/tag/release，回原设计窗口集中复审。
