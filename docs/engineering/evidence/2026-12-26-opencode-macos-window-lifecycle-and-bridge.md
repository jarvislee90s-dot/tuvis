# OpenCode macOS 实机取证 · 原窗存续、看板计数与服务桥

2026-12-26 · macOS arm64 · Tuvis v0.7.2 开发构建 · OpenCode v2.6.6 · 普通终端手开 `opencode` · Safari 远程网页

**结论**　全部终端不再运行交互会话后，桌面正确显示零张，远程仍显示两张。两个终端打开同一会话时，解析器返回两行，桌面只显示一张，远程显示四张。普通启动的两个窗口都能读取详情，均在 S5 缺少服务桥，未进入原生发送验证。窗口计数和服务桥启动是两项独立故障。

对应[项目总规 D26–D32](../../MASTER-PLAN.md)、[OpenCode 总设计](../specs/opencode-native-control.md)和 [macOS 平台适配](../specs/opencode-native-control.md#macos-平台适配)。本记录提供修复前对照，不作修复验收。

## 取证范围

- **代码与产物**　[PR #232](https://github.com/jarvislee90s-dot/tuvis/pull/232) 的基线为 `36b9b61d`，另有本地未提交的 R2 改动。正式对照期间校验了 Tuvis 进程的工作目录与映射可执行文件，均属于该工作树。未做干净重建或逐文件构建溯源，不将现场结果归给单独的 PR 提交。OpenCode 运行文件与既有 v2.6.6 取证构建摘要相符。
- **现场代号**　A 在 Tuvis 启动前打开，B 在启动后打开，两者最初各有独立终端、进程创建代际和观察器 boot，工作目录相同。C 是本轮之前已失去终端的客户端。三者连接同一常驻服务。X、Y 为两个不同会话，C 返回另一会话。代号只在本记录内有效。
- **采样**　用户操作终端和网页。只读检查包括进程父链、控制终端、标准文件描述符、双向回环连接、桥监听、本机观察器的 `/health` 和 `/current`，以及脱敏的扫描与连接诊断。观察前后核对登记、boot 和进程代际。每个场景只做一轮人工操作，期间多次采样。重复日志不计作独立实验。
- **边界**　A 由用户在终端本地发消息进入 X。未通过 Tuvis 提交业务操作，未执行回声写探针、改配置、清进程或重跑隔离写测试。未读取配对凭据或导出原始会话响应。截图仅提取数量和状态，未收录正文、标题、地址、真实标识或重连命令。

## 五组窗口对照

计数只含 OpenCode。有效终端按当前仍有终端且打开会话的客户端计。解析行取自桌面日志中去重前的 `sessions from … processes`。桌面和远程两列只记各自截图。按 D26，在本轮相同筛选范围内，两端的目标卡数均应等于有效终端数。

| 场景 | 用户操作与独立观测 | 有效终端 | 解析行 | 桌面截图 | 远程截图 |
| --- | --- | ---: | ---: | ---: | ---: |
| W1 | A 打开 X，启动 Tuvis，C 仍响应 | 1 | 1 | 未取图 | 3 |
| W2 | 新开 B 进入 Y，A 仍在 X | 2 | 2 | 未取图 | 5 |
| W3 | A 从 X 切到 Y。两窗进程与 boot 未变，当前 SID 相同 | 2 | 2 | 1 | 4 |
| W4 | 点击终端红色关闭按钮关闭 A，B 保持 Y | 1 | 1 | 未取图 | 4，手动刷新后仍为 4 |
| W5 | 在 B 按 Ctrl+C，回到原 Shell，A、C 仍响应 | 0 | 无匹配进程，未见解析行 | 0 | 2，未手动刷新 |

W3 在两次原窗核对之间记录到 319 次“双进程、两条解析行”。W5 的后续采样中，桌面连续 142 次同时跳过 A、C。以上均为同一现场的连续读数。

**W1–W3 的卡片来源。** W1 同标题两行，W2 两组各两行，W3 同标题三行。每组只有一行带关闭按钮，另有一张旧无标题卡。按[按钮显示条件](../../../src/mobile/Board.tsx#L2275)，带窗口身份的卡隐藏关闭按钮。W3 的四行符合“一条去重后的扫描行、两个正常观察窗口、一个残留观察窗口”的组合。未捕获逐行身份，无法仅凭排序或颜色把同名行逐一对应到 A、B。

**状态回填。** A、B 的原生卡首次出现时均为灰点。分别查看详情再返回后，对应行变绿，重复行仍在。与[首次预取保留未知状态](../../../src-tauri/src/services/opencode_native/windows_projection.rs#L1804)及[详情快照补充运行态](../../../src-tauri/src/services/opencode_native/windows_projection.rs#L1284)一致。未分离页面重读、定时更新与 SSE 各自的贡献。绿点不能证明可写。

## 退窗和进程退出

| 证据 | A 点红色按钮后 | B 按 Ctrl+C 后 |
| --- | --- | --- |
| 终端与进程 | 原进程由系统接管，失去控制终端，三个标准描述符均为 `revoked` | Shell 回到前台，原 OpenCode 进程消失 |
| 观察器 | 原 boot 仍通过健康检查，持续返回 Y | 登记消失，原监听端口不再有监听者 |
| 到共享服务的连接 | 仍有双方可对上的连接 | 原客户端连接消失 |
| 桌面发现 | 识别为孤儿并排除 | 无客户端可收录 |

W4 中，桌面在约 6 分钟的采样区间内连续 358 次跳过 A，末次核对仍能从该观察器读取新鲜路由。观察缓存的[新鲜期为 15 秒](../../../src-tauri/src/monitor/opencode_observation.rs#L49)，此时 Tuvis 仍连接 A 的观察器。W5 中 C 与 A 均没有有效终端，两者仍返回不同会话。远程两行与这两个观察源吻合。仅缩短缓存期限或要求刷新网页无法解决持续响应的残留客户端。

补充内核对照中，正常 PTY 的 `PROC_FLAG_CTTY` 和终端设备号有效，残留客户端的该标志为假、设备号无效，但 `PROC_FLAG_CONTROLT` 仍为真。单一标志不能作为通用退窗结论。两种退出方式各观察一次，尚未做有无插件的配对实验，无法归因于插件或 OpenCode 本身，也未覆盖 tmux、screen 和 IDE。

## 普通启动与服务桥

A、B 分别在同一次 Tuvis 启动前后打开，复用了原有的 OpenCode 后台服务。A 的两条同名入口和 B 的原生入口均观察到相同诊断。此对照改变了 TUI 打开顺序，没有覆盖后台服务冷启动或服务重载。

| 节点 | 现场事实 | 可下结论 |
| --- | --- | --- |
| S1 窗口、S2 形态 | A、B 均有独立原窗观察，日志为 `physical_v2`、`managed` | 普通窗已进入共享逐窗读取路径 |
| S3 对端、S4 服务 | `peer_matched_with_proxy_exempt`，服务可读，回环连接两端相符 | 本次未被本机代理或服务发现阻断 |
| S5 服务桥 | `bridge_not_started`。远程 HTTP 正常监听，Tuvis 未持有桥监听，原 socket 文件早于此次启动 | 本次缺少有效桥。不能据此判定磁盘插件未安装或服务加载了哪个版本 |
| S6 密钥与契约、S7 视图 | `ready`、`view_synced`，页面显示发送契约支持但未放行 | 读取成功，未证明可发送，也未单独证明上游事件流存续 |
| S8 动作 | `idle`，页面只读 | 本轮未验证实际发送、审批、答题、停止及其正式回执 |

两种打开顺序均复现 S5 阻断。页面同时出现“Windows 准入证据”和“未安装”。[共享响应](../../../src-tauri/src/remote/opencode_native.rs#L4068)在 macOS 同时提供两份证据字段，[前端优先展示 Windows 字段](../../../src/mobile/OpenCodeNativePanel.tsx#L4641)。[运行时桥缺席](../../../src-tauri/src/services/opencode_native/windows_projection.rs#L6651)与磁盘安装状态须分别解释。

## 源码复核

以下为本地源码路径推导。行号按取证时工作树记录，运行日志没有直接打印每次代际比较或每张卡的内部键。

| 现象 | 可定位的分叉 | 证据边界 |
| --- | --- | --- |
| W3 桌面少卡 | [解析后调用去重](../../../src-tauri/src/adapter/mod.rs#L2725)，[去重键](../../../src-tauri/src/adapter/mod.rs#L1389)未区分 OpenCode 的原窗身份 | 两行在发布前可被折叠为一行，符合桌面截图 |
| W1–W4 远程重卡 | [非 Windows 快照返回空创建代际表](../../../src-tauri/src/adapter/scan_bus.rs#L2762)。[无法匹配时保留扫描行](../../../src-tauri/src/remote/api.rs#L924)，再[独立枚举并追加窗口](../../../src-tauri/src/remote/api.rs#L1057)。[GET](../../../src-tauri/src/remote/api.rs#L699) 和 [SSE 首帧](../../../src-tauri/src/remote/api.rs#L1298) 都走这一路 | 补齐代际可帮助识别重复行，无法单独解决退窗残留或同 SID 折叠 |
| W4–W5 远程残留 | [桌面排除孤儿](../../../src-tauri/src/monitor/process.rs#L162)，[观察窗口枚举](../../../src-tauri/src/monitor/opencode_observation.rs#L564)校验进程、boot、路由与登记，未独立核验原终端存续 | 活观察器可在原窗死亡后继续供数。旧页面和后台写入是否被拒仍需单验 |
| S5 无监听 | [启动先记代际 E](../../../src-tauri/src/remote/mod.rs#L3204)，[Mac 发布新监听](../../../src-tauri/src/remote/mod.rs#L3483)会[推进代际](../../../src-tauri/src/services/opencode_native/projection.rs#L4337)。[随后仍拿 E 比较并丢弃错误](../../../src-tauri/src/remote/mod.rs#L3517)，[旧值被拒](../../../src-tauri/src/services/opencode_native/projection.rs#L4687)，跳过自动起桥 | 对正常新监听可从代码复原，符合现场。安装、显式重载另有入口，未实测 |
| 重新启用后的消费者 | [Mac 恢复入口传 0](../../../src-tauri/src/remote/mod.rs#L6767)，[消费者发布所持令牌](../../../src-tauri/src/services/opencode_native/outbox.rs#L883)，[就绪判断要求与本代非零令牌一致](../../../src-tauri/src/services/opencode_native/windows_projection.rs#L3132) | 独立的静态缺陷。本轮未切换开关，不能用它解释本次 S5 |

## 与隔离验收的关系

[R2 隔离报告](2026-12-26-opencode-macos-r2-n4-acceptance.md)保留受控条件下的文本、附件和部分队列效果。以下差异限定这些结果能证明的范围。

- 测试[直接起桥](../../../src-tauri/src/services/opencode_native/macos_m4_n4.rs#L1155)，随后[手工发布监听令牌](../../../src-tauri/src/services/opencode_native/macos_m4_n4.rs#L1374)，绕过本次出错的应用启动顺序。A9a 的断桥重连不能替代首次自动起桥。
- A9c 的[注入看板源为空](../../../src-tauri/src/services/opencode_native/macos_m4_n4.rs#L1287)，只检查合成卡。[第二窗队列断言](../../../src-tauri/src/services/opencode_native/macos_m4_n4.rs#L2483)没有核对成功响应且缺字段按空计。杀掉测试进程不覆盖 W4，队列隔离不证明同 SID 的上游效果隔离。
- A9b [手工写入退役记录并重建测试桥](../../../src-tauri/src/services/opencode_native/macos_m4_n4.rs#L3178)。A9d [重启服务](../../../src-tauri/src/services/opencode_native/macos_m4_n4.rs#L3321)未断言端口相同和桥已恢复，[拒写断言](../../../src-tauri/src/services/opencode_native/macos_m4_n4.rs#L3375)只要求非 200，无法归因于同端口换代。
- 自适应矩阵的[契约变异用例](../../../src-tauri/tests/opencode_macos_adaptive_matrix.rs#L1521)用[协调器夹具](../../../src-tauri/tests/opencode_macos_adaptive_matrix.rs#L673)，[请求未携逐窗身份](../../../src-tauri/tests/opencode_macos_adaptive_matrix.rs#L832)。不能替代真实逐窗入口上的升级验证。

**尚未裁决的边界**　同一服务的两个窗口可以打开同一 SID。两端是否共享消息、停止和模式变化等上游效果，须按操作独立取证。当前结论只覆盖原窗身份、读视图与故障表现，不授予新写权，不外推到 Windows 或显式连接。
