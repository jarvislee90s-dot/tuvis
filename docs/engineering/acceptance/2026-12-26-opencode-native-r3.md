# OpenCode 原生窗口 R3 验收记录

macOS arm64、OpenCode 2.6.6 在隔离环境完成 M4 的 21/21 项复验，可进入 M5 受控人工复核。Windows 真机待验。尚无双端实机、发布或合入结论。**终版全仓 Rust 首次运行未通过，11615 过、9 败、103 忽略。** 6 项 Codex 在两份历史基线复现，另 3 项独立重跑通过，首次失败原因未确定。

## 候选与复现

| 候选 | 条目或字节 | SHA256 |
| --- | ---: | --- |
| 源码 | 2405 | `33a2ccca9775ffcae69ac40ead2231e45c89595928f11e36ca48465bef634091` |
| dist | 91 | `dfff523e1374d9371b725ae4a7655eae94945d1c23326a86cb7694c3be710d28` |
| dist-mobile | 9 | `06e205fa9cc9a3be31619b8f81e59cd51223b6f7000cfc4d701a039002c2bd00` |
| Mac debug | 288658936 | `9adb22408298d0a0f974bf78b140ad9cfc28dd33eac4138ab66c8f0574ce3fb7` |
| Tuvis.app | 4 | `a06bc142f9f3270aa17d612aaaa9d5d8c253eb5fa2ec120180cab61d16ce278e` |
| tuvis | 122791040 | `fd98e2f8ceed2c7e107f109f2c47e1db86b19060603514fe52f21cddb809b661` |
| tuvis-hook-listener | 795536 | `7e11b7c71e634a78065da49711371eac9eecb60f302c7175849f0254c5deb029` |
| Tuvis-OpenCode-R3-33a2ccca9775-a06bc142.zip | 68794914 | `c9026665dd666e026960c3b0296fb980c6d0e6906645eff9e1894f767a1749ff` |

本地候选 0.7.2 位于 `src-tauri/target/universal-apple-darwin/release/`，应用在 `bundle/macos/Tuvis.app`。主程序和侧车均含 arm64 与 x86_64，已核对系统依赖、ZIP 文件字节及执行权限。未作发行签名、公证、安装或发布。使用 `pnpm tauri build --ci --no-sign --bundles app --target universal-apple-darwin --features codex-ordinary-native --config "$config" -- --locked --offline`，配置取自 tauri.release.conf.json 的 externalBin，并禁用更新器产物。本轮登记的实机根、临时项目、受控终端、托管服务、配对和补测根均已回收。另核实并回收前次中断遗留的同测试程序合成根。保留常规编译缓存及交付包，私有辅助构建缓存待签收后清理。

源码以独立快照的递归树条目原始字节（保留 NUL）计算 SHA256，排除验收、计划、证据三个目录及文档索引。该值只用于比对工作树。资源目录和应用包按相对路径 UTF-8 顺序，逐文件拼接路径、零字节及 32 字节 SHA256 原值，再取整体 SHA256。可执行文件和归档直接按字节核对。

复跑须先备妥锁定依赖、独立数据根和隔离执行器。仅开放回环，屏蔽日常 CLI、桌面自动化和用户数据，保留 debug 断言。pnpm 命令从仓库根执行，Cargo 命令在 src-tauri 目录执行。真实项目、账号、整组 ignored 均不供复跑。

- 前端执行 `pnpm check`、`pnpm build:mobile`、`pnpm test`。全部通过。格式、能力矩阵、5136 个翻译键、644 个错误码、类型及生产构建检查通过，ESLint 32 条既有告警、零错误。中英核对 222 组现存变化及 4 组删除。422 文件共 7668 通过、5 跳过、4 待办。OpenCode 与设置子集 52 文件 1518 通过，不重复加总。桌面离线同卡合成 10/10。保留 Vite 大包、既有配置和 React act 提示。
- Rust 执行 `cargo fmt --all -- --check`、`cargo clippy --locked --lib -- -D warnings`、`cargo build --locked --bin tuvis`。另跑 `cargo check --locked --tests` 与 `cargo check --locked --release --lib`。均退出 0，测试检查 54 条告警、debug 构建 1 条。回环自连与子进程监听各采样 20 次，中位数、P95、最大值分别为 3.44/8.03/8.03 和 3.97/5.68/5.68 毫秒，仅描述本机样本。
- 默认套件共用命令前缀 `cargo test --locked --offline --config 'profile.test.package.tuvis.debug=0' -j 2`。令 `caseid=remote::server::tests::session_open_archive_fallback_tests::dead_session_opens_from_archive`。先追加 `--no-fail-fast -- --test-threads=1 --skip "$caseid"`，再仅为定位夹具提供不可执行业务的 Codex 替身，追加 `--lib "$caseid" -- --test-threads=1 --exact`。按顶层测试目标计一次，排除子进程重入。特性组另用相同前缀，追加 `--features opencode-coordinator-tests --test opencode_native_remote --test opencode_macos_adaptive_matrix --test opencode_pin_readonly --test opencode_attachment_binding_regression --no-fail-fast -- --test-threads=1`。
- 终版默认主运行退出 101，单列定位用例 1/1 通过，已计入总数。160 份顶层结果来自 159 个不同目标，剔除 28 份嵌套汇总。40 份无执行（平台、特性或仅含忽略项等），不计作通过证据。库测试中名称含 opencode 的 1722 过、1 败、32 忽略。特性组按附件、适配矩阵、远程、只读顺序分别通过 6、14、264、46 项，共 330，零失败、零忽略。17 项 macOS 逐操作已包含在 264 内，两个嵌套运行不重复计入。
- 较早候选默认套件 11609 过、14 败、103 忽略。除下列 6 项 Codex 外，有 8 项 OpenCode 失败。其中 6 项时间条件未满足、1 项代际拒绝，同一程序单独重跑 7 项均过。余下模式订阅已修正，回归分开验证设置时仅原窗收到通知、会话事件时两窗各收到一次。
- [Windows 静态复核及 GNU 命令](2026-12-26-opencode-native-r3-windows.md)覆盖 88 项。交叉检查通过，39 条去重既有警告，尚未满足旧版零告警目标。未运行 Windows 用例。
- [21 项隔离复跑方法及逐项账本](../evidence/2026-12-26-opencode-native-r3-m4.md#L7)使用与默认套件同一测试二进制，每次只选一项。安装探测也可能启动托管服务。早期一次 PNG 试验在业务前失败，另查出安装后代，核实归属后已回收。后续独立核验安装和业务两阶段，不据此终止用户服务。

### 终版另三项首次失败

用同一测试二进制和隔离执行器按原名追加 `--exact --test-threads=1`。首次全套使用独立构建目录并降低调度优先级，重跑使用常规优先级。无法据此确定根因，重跑不改首次计数。

- `services::opencode_native::macos_m4_n4::window_scope_tests::r3_inbox_e2_conflicts_never_authorize_recovery_or_resend` 合成的非用户输入投影预期 200，实际 409 `OC_GENERATION_MISMATCH`。此拒绝不能证明发生错误写入。单独重跑三次均通过。
- `tests/dsh_listener_cli_timeout_test.rs` 中的 `output_at_the_limit_is_accepted_when_complete` 和 `output_larger_than_pipe_capacity_does_not_deadlock` 首次出现模拟 lsof 未完成或未读到大输出后的记录，独立重跑 2/2 通过。

### 既有六项 Codex 失败

默认特性下在隔离环境执行 `cargo test --locked --test codex_ipc_remote -- --test-threads=1`。原分支与 R3 前工作树分别复现以下六项相同差异，仅涉及 Codex 路由和拒绝顺序，未改测试期望。

| 用例 | 实际与预期 |
| --- | --- |
| `ax_http_gate::send_info_reports_desktop_ax_route_when_switch_on` | 默认构建选择 desktop_ipc，预期 desktop_ax |
| `codex_staging_never_recreates_a_removed_project` | 409，预期 404 |
| `codex_staging_png_roundtrips_and_rejects_ambiguous_or_wrong_session` | 409，预期 403 |
| `codex_staging_rejects_non_png_oversize_truncated_sidecar_mismatch_and_revoked_device` | 409，预期 422 |
| `f08p_t06_refused_interrupts_are_zero_frame_and_pause_free`、`interrupt_turn_refused_when_capability_not_enabled` | 均为 409，预期 503 |

## 原窗与效果证据

[受控 PTY、生产监听与真实原生服务](../evidence/2026-12-26-opencode-native-r3-m4.md#L29)使用回环应答器。同版另有 9 项补测通过，延迟关窗的首次尝试因只读见证文件切换在业务前中止，未发送。浏览器补测使用独立测试入口、临时身份、专用 tmux 和 390×844 Chromium。桌面核对快照及 dist 的指令帧离线重放和合成状态。原设备跨窗核对入口以模拟服务的 DOM 回归为证。上述实测未运行发行应用包。

- **原窗回读**。W1 单窗，W2 增至两窗，W3 一窗切至另一窗的会话后仍有两卡，W4 断开首窗 PTY 仅余一窗，W5 余窗退出归零。扫描、桌面快照、GET 与 SSE 对齐。另验先开裸命令再配置，旧窗原绑定可见、桥已匹配且声明发送资格，重开同会话后新窗匹配、旧绑定被拒，未据此签收旧窗真实发送。关窗而服务存活时桌面清零，旧读 409，不能转投旁窗。
- **外部模型单列**。此项早于最终界面核对区及长历史修复，末版未再调用收费服务。另获授权的 OpenCode Go / DeepSeek V4.1 Flash 单次点击，原窗、手机与刷新后回读一致，正式记录为 1 条用户消息、1 条回复，旁观会话零新增，已撤销设备并回收测试根。另两次免费模型尝试各入账一次，均以 429 失败，零重复投递。它们不计入 21 项。
- **权限决定与问答**。合成待办经真实原生服务处理，整组回答、允许一次、拒绝各有唯一对应事件，另一窗旧决定 409。补测永久选项仅在隔离项目写入一条惰性规则，核对决定和项目，其他项目零新增，真实工具调用为零。未批真实用户权限。
- **非空 inbox**。外部夹具预置一条含附件待发项，手机发起撤回，原项入队和取消事件各一次、交付零次。产品未向上游预投。取消不能单凭消失判定，也不能从共享事件推断操作者。

### 阶段诊断与恢复

[S1 原窗、S2 启动形态、S3 物理对端、S4 服务、S5 桥、S6 密钥与契约、S7 视图、S8 动作](../evidence/2026-12-26-opencode-native-r3-m4.md#L60)按同一代际解释。历史 A0、A1、A2、A3、A4、A5、A6、A7、A8、A9a、A9b、A9c、A9d、A10 的替代证据及缺口见[逐项对照](../evidence/2026-12-26-opencode-native-r3-m4.md#L63)。完整旧握手重连拒绝由独立文件库和真实 Unix socket 验证，未借用旧假阳性。

| 结果 | 可确认范围 |
| --- | --- |
| 200 可写 | 原窗前七段正常，未操作时 S8 空闲。写入按操作独立授权，受理仍待正式回读。 |
| 200 可信只读 | 停桥后 S5 未启动，S6 仍可就绪，详情可读，旧写被拒。 |
| 409 来源不明 | 多服务歧义或换代时 S3 失败，后续未查阶段跳过，不给正文或新绑定。 |
| 409 动作拒绝 | 忙时插队、暂停认领冲突及预检失效有独立原因。本次提示可能不同于刷新后的最近动作。 |
| 日志与异常 | 桌面日志与移动详情共用阶段定义。浏览器捕获八段，未逐条捕获桌面日志。早期鉴权和 5xx 不保证阶段齐全。 |

- **G1** 同代消费者按原设备原号有限补查，账本忙与晚到结果用故障注入覆盖。回环实测三次交付、三次回复，队尾等待两次，最终本地与原生待办清零，旁窗零新增，S8 现场与末次均确认。
- **G2** 当前动作只临时更新 S8，正式新读优先。受理、待核对和确认分开。原号核对不改变旁窗，断链、迟到及换绑用组件回归覆盖。失联停止新写，已显示正文仅供只读，旧预览隐藏，手动重选须重新核验。
- **G3** 手机视口触控查看两条排队内容，同一详情一次仅展开一条，查看零写。长文展开后需滚动才能看到停止，停止仍可达。实际中断原回合另由受控 API 验证。
- **主动暂停和退窗**。空队列暂停、恢复、再暂停，刷新后暂存，关窗再刷新，原设备从设置找回，原号撤回并编辑文字，两库零上游消息。较早候选另验单次暂停后直接暂存。快速连续切换三次随即暂存可能因旧修订返回 409，刷新后可用。撤回成功后若丢回执，只能核对结案，无法再次取回原文。
- **已认领且结果未知**。原窗关闭，另一窗受阻时，原设备从[面板](../../../src/mobile/OpenCodeNativePanel.tsx#L7447)主动查询[同会话动作清单](../../../src/mobile/OpenCodeDeviceReview.tsx#L21)，清单本身不能证明同一服务，按原号只读核对或复读后确认放弃，派发中不可放弃。原窗重挂自行清锚，无自动重投。该增量 DOM 专项 47 通过，含相邻回归共 130 通过，未在真实手机复验。

- **长历史**。macOS 已核实普通托管窗的[连续补读](../../../src-tauri/src/services/opencode_native/projection.rs#L11763)只在前 20 页前缀可信时沿原游标继续，以双键均为空的尾页确认完整。总计最多 100 次请求，补读限 8 MiB、2 秒，理论上限 1980 条。超限或冲突继续阻断依赖完整历史的动作。402 条合成记录及缺尾、跨页冲突、异会话、负时间、坏标识、时间倒退六个反例有受控回归，未做真实长会话实测。

## 需求对照

按[原生操控设计](../specs/opencode-native-control.md)和[总规](../../MASTER-PLAN.md#L255)对照。下表的代码与受控回归用于说明约束，实机范围以上文为准。

| 里程碑及任务 | 退出条件与证据 |
| --- | --- |
| WP-0 · M-1 · T01 | B1、C9、C10 共同路径的作用域、附件条件编译及 v2 握手夹具见 Windows 附录。GNU 检查无对应编译错误，Windows 握手运行待验。 |
| WP-1 · M0b · T02 | C1、C2、I2 用[内核归属](../../../src-tauri/src/services/opencode_native/macos_tcp_table.rs#L410)区分读取失败、无关连接竞争与服务歧义。A10 仅使用空 TCP 连接，未转发真实代理流量。 |
| WP-2 · M1a · T03、T04 | B2、I4、D26、D27、D28 由[共享对端选择](../../../src-tauri/src/services/opencode_native/peer_target.rs#L248)与逐窗快照承接。反向证据不足不放行。N2 由[历史正文](../../../src-tauri/src/remote/content.rs#L5334)及[卡片摘要](../../../src-tauri/src/monitor/opencode_parser.rs#L929)兼容 session_part。 |
| WP-3 · M1b · T06 | B3、I5 对应[路径回退与属主清理](../../../src-tauri/src/services/opencode_native/bridge_unix.rs#L1506)。B4、B5、I3 对应[逐服务确认](../../../src-tauri/src/services/opencode_native/bridge_unix.rs#L555)、多目录及 v2，旧插件须更新并重启。B6 见[持久退役回归](../../../src-tauri/src/services/opencode_native/bridge_unix.rs#L2356)。 |
| WP-4 · M2a、M2b · T05、T07 | B7、C7 的[密钥创建](../../../src-tauri/src/services/opencode_native/binding_key_macos.rs#L387)禁止覆盖，隔离后端验重试。F1、F2、F13、C3、C5、C6、N1 以[原窗锁定](../../../src-tauri/src/services/opencode_native/projection.rs#L8743)、同连接写、逐窗双语诊断和可信只读约束普通窗，免 SHA 登记。D29 退窗停新写，D30 已证同会话须告知共享影响，范围不明阻断。 |
| WP-5 · M3a · T09 | B9、B10、B11、C4、C8、F5、F12 由[未决屏障](../../../src-tauri/src/database/dao/opencode_actions.rs#L2267)及[D25 恢复表](../specs/opencode-native-control.md#d25-全状态逃生表)覆盖。旧缺证项仅本地撤回取稿，不换路径补派。本人放弃、撤权归档与其他有效设备防重分开。 |
| WP-6 · M3b · T08、T10 | B8、B12、F3、F4、F6、F7、F8、F9、F10、F11、F14 见下列操作边界。D31、D32 将普通 physical_v2、附着、创建、首句、恢复及历史显式 H02 分开。冻结归属路径，普通窗失败不退回 H02。 |
| WP-7 · M4 · T11、T12 | I1 由上述 21 项和独立负例替代历史脚本。[受控契约矩阵](../evidence/2026-12-26-opencode-native-r3-m4.md#L84)区分模拟 H02、实际物理链与真实版本。未复跑旧整组 ignored，未签多版本升级。 |

1. D24 空闲直发，忙时仅本地排队，暂停、恢复、撤回、重编和独占窗重绑有分项证据。忙时隐藏插队并拒写。停止仅对原忙回合，回读中断后用户可手发。Build / Plan 用实际回合验证，仅首次配置时禁手发及重绑，保留撤回重编。
2. [文件和附件](../specs/opencode-native-control.md#L140)按原窗定位，实测非空列表与预览，引用须唯一，歧义保留原文。[D-009](../decisions/2026-12-12-remote-web-claude-merge-rulings.md#L146) 的文本、图片预览各 20 MiB。逐窗上传和交付单件 5 MiB，单条最多 20 MiB、10 件。文本和 PNG 分例核对受控副本与模型输入。普通物理链使用 [data URI](../../../src-tauri/src/services/opencode_native/actions.rs#L12279)，不外推到 Windows 或 H02。
3. [原生撤回](../../../src-tauri/src/database/dao/opencode_actions.rs#L2302)未认领的两笔预留不互锁，已认领且仍阻断时禁止换号绕过。含附件须确认整项移除，取稿仅含可核实的文字，缺附件信息的旧包禁重编。未确认不得回填或重发。
4. R3 未改总规和 attribution_evidence.rs。R2 曾保护的 [operation.rs](../../../src-tauri/src/services/opencode_native/contract/operation.rs#L526) 在获准的 T08 范围增加读取模式列表的前置条件，收紧切换资格。未将三处一概记为无变化。

## M5 人工复核清单

仅使用获准的隔离项目、专用设备与无害数据。身份、权限或结果不明即停写，核对原动作。受阻项保持禁用。

- macOS 在真实终端分别核对配置前已开窗与配置后日常 `opencode` 新窗，检查真实桌面 WebView、实体手机、终端聚焦、断开后长期残留进程、系统钥匙串和 Intel 机型。
- 同会话双窗检查共享提醒、私有队列、非空待办、惰性权限规则、原回合停止与断链刷新恢复。不得用真实永久授权或重复提交验证。
- Windows 分别核对 A、B1 只读和 B2 仅获准的首句例外，不将首句资格借给已开会话。两端另验多版本升级、旧插件重启和历史队列迁移。


## Windows 早期候选验收边界

以下均为 Windows 隔离测试，不能证明后续版本或日常原窗通过。Release 构建忽略调试用的 `TUVIS_HOME`，隔离验证须使用独立测试账号或虚拟机。

| 候选 | 已验证结果与缺口 |
| --- | --- |
| `8c89b2ee` | 原生库 770 通过、25 忽略，待发队列 63 通过。Windows 集成 18 通过、2 失败，首次发送 141 通过、29 失败。未实测 macOS 或 2.6.4 现场契约。 |
| `eb62da2d` | 连续发送、队列恢复核心用例和 Windows 原生集成通过。独立验收仍有 4 处格式、断言或夹具失败。 |
| `4ab3bbdf` | 待发队列 64 项通过。首次发送仅完成定向复测，未在该提交完整复跑 177 项。首次切换模式预检失败未复现，原因未定。 |
