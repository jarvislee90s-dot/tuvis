# OpenCode R3 · M4 隔离实测与复跑

macOS 隔离产品链在 **arm64、OpenCode 2.6.6** 上完成 21 项单例实测。同一份源码清单、脚本和同树移动包，每项独立新建环境，各通过 1 项、忽略 0 项，均核实 10 条数据路径。范围止于受控 PTY、真实原生服务和同树产品监听。未验日常旧窗口、完整桌面外壳、实体手机、Intel Mac、Windows 实机或多版本升级。

[产品验收入口](../../../src-tauri/src/remote/opencode_r3.rs)使用独立应用状态和数据库，安装观察器及桥插件，走正式监听启动、Unix v2 握手、消费者、观察、匹配、冻结、发布、配对和 HTTP 路由。[看板候选扫描](../../../src-tauri/src/adapter/mod.rs)限定本次自有进程。[系统套接字归属核验](../../../src-tauri/src/services/opencode_native/macos_tcp_table.rs)仍只读枚举本机全部进程，核验相关 TCP 连接及监听归属。不读取其他账户的配置或正式会话，不向本次测试以外的服务发送业务请求。桌面侧读取 SnapshotRead，移动侧核对列表 GET、SSE 快照及逐窗详情。列表要有真实观察行，退出清空另测。导航和见证插件负责选窗及记录原窗状态，额外回环插件只建立一条无数据的回环连接。模型由回环固定应答器替代。未使用日常账号、外部供应商、终端业务按键、屏读或无头代投。

## 按单项复跑

1. 在隔离测试机的受信仓库根准备锁定依赖，用同一源码执行 `pnpm build:mobile`，核对 `dist-mobile/mobile.html` 及其资源，运行前后保持源码和资产不变。需要标准 rustup 的 `stable-aarch64-apple-darwin`、本地完整 Cargo 离线缓存、可写的 `src-tauri/target`。脚本用锁定离线构建取唯一 lib 测试产物，保留构建缓存。先审核仓库、构建配置、工具及缓存来源，路径检查不能证明供应链可信。
2. 使用非 root 用户、系统 Python 3.9 以上及受信 CLT 或 Xcode Python 框架，保留 `-I -B`，禁用优化。需要系统 sandbox-exec、lsof、PTY、可核验的系统临时目录，创建和恢复另需可分配独占空项目的系统共享目录。祖先存在工程或环境配置、路径有别名、工具归属或权限不符时停止。不要删改日常配置来通过检查。
3. 下例变量均为事先核实的规范绝对路径。OC 指向名为 `opencode` 的真实 2.6.6 文件，仅用 ASCII 字母、数字、点、下划线、连字符和路径分隔符。浏览器另需 NODE 指向 `node` 文件、PW 指向 `playwright` 包目录、CACHE 指向匹配的本地 Chromium 缓存目录。构建前校验 Playwright 正式三段版本 1.x、次版本至少 48，禁止预发布后缀。无需在线下载。
4. [单例脚本](../../../src-tauri/tests/fixtures/opencode_r3/run_macos.py)的 `--list` 只列出 slot 和对应 Rust 全名。先审核所选单例的安装、窗口、合成写入和回收范围。以下为各自独立的示例，每次只选一项，普通场景将 managed 换成下表一个精确 slot。脚本按白名单全名单线程执行，禁止整组启动。

```sh
/usr/bin/python3 -I -B src-tauri/tests/fixtures/opencode_r3/run_macos.py --list
/usr/bin/python3 -I -B src-tauri/tests/fixtures/opencode_r3/run_macos.py managed "$OC"
/usr/bin/python3 -I -B src-tauri/tests/fixtures/opencode_r3/run_macos.py create "$OC"
/usr/bin/python3 -I -B src-tauri/tests/fixtures/opencode_r3/run_macos.py browser "$OC" "$NODE" "$PW" "$CACHE"
```

场景使用独占 PATH、隔离 HOME 和白名单环境，代理指向阻断地址，仅回环直连。`sandbox-exec` 限制 Rust 单例、OpenCode 和相应子进程的外联、写入、可执行文件及 GUI，场景关闭自动更新和模型抓取。Cargo 构建与 Node 浏览器驱动不在该沙盒内，依赖受信本地工具。Chromium 另用独立资料目录、原生沙盒、代理限制和请求拦截。预检失败、需要外网代理或系统不支持时停止，不能放宽沙盒或改接现有服务。

成功输出须有 `passed=1`、`ignored=0`、`paths=10` 和对应回收数。本批每例释放构建目录和场景目录，三个交接场景各释放一个额外的项目目录，浏览器另释放一个资料目录，共 **46** 个目录。撤权 **21** 台模拟设备，回收 **70** 个场景进程和 **21** 个安装期服务。

仅 `install` 专测要求 `installCollected=1`，本批每例实测均为 1。其他场景若返回 `installCollected=0`，仅表示未观察到登记，安装期服务的实际回收数量未知。需单独只读核对，不能据此推断服务未启动或已回收。

各场景按实际启动范围核实监听、消费者和桥释放、设备撤权、自有进程代际及退出。只清理本次登记的 0700 目录，复核标记、设备号、inode、创建时间、成员归属、无占用，项目还须清单相符且空。异常中断、身份不明或提示 `cleanup incomplete` 时保留现场，先只读检查残留，禁止盲杀、按名称递归删除或换通道重投。

## 21 项结果和计数依据

下表每行均在上述同一清单上实跑。各列计数来自此前各阶段对应用库、原生库及原窗记录的独立核验。场景回收按进程计，安装回收按安装期服务计。两个批次有重合，不累加。脚本只输出匿名验收与回收摘要，业务由同树测试断言，未对最终批次另作全库导出。动作包括本地控制，消息总数包括回合终态等记录。三窗中 A、B 共用会话 X，各有独立窗口及绑定，C 独占 Y。A/B 看到同一条消息只计一次。

| slot | 上游会话 | 撤权设备 | 本地动作 | 用户消息 | 助手消息 | 正式总数 | 场景回收 | 安装回收 | 实测断言 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| `managed` | 2 | 1 | 1 | 1 | 1 | 3 | 2 | 1 | 监听先起，预启托管服务，裸命令原窗、非空看板、正式配对，目标一次，未开窗的对照会话零 |
| `install` | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 安装期 EOF，未进入业务，七字段收尾完整，终端和服务失败均零 |
| `extra` | 2 | 1 | 1 | 1 | 1 | 3 | 3 | 1 | 额外回环正例一次，连向第二服务后拒写 |
| `cold` | 2 | 1 | 0 | 0 | 0 | 0 | 3 | 1 | 预装后原窗自启服务，随后才起监听，W1–W5 全程无消息 |
| `service` | 2 | 1 | 0 | 0 | 0 | 0 | 3 | 1 | 原生服务同端口换代，原窗仍在，旧写与新读分别拒绝 |
| `http` | 2 | 1 | 1 | 1 | 1 | 3 | 2 | 1 | 控制关开、断桥重连、同端口监听换代，只有新动作发送一次 |
| `plain` | 2 | 1 | 1 | 1 | 1 | 3 | 4 | 1 | A 发送一次，B 同步正式记录，C 空，原回执核对无增量 |
| `txt` | 2 | 1 | 1 | 1 | 1 | 3 | 4 | 1 | 单独上传并发送 16 字节文本一次 |
| `png` | 2 | 1 | 1 | 1 | 1 | 3 | 4 | 1 | 单独上传并发送 1×1、67 字节 PNG 一次 |
| `fifo` | 2 | 1 | 3 | 3 | 3 | 9 | 4 | 1 | 起始回合和两窗各一项按入队序自然完成 |
| `controls` | 2 | 1 | 9 | 2 | 2 | 6 | 4 | 1 | 原稿撤回未发，重编稿和另一排队项各一次，七次拒绝 |
| `rebind` | 2 | 1 | 4 | 1 | 1 | 3 | 4 | 1 | C 独占窗重绑，旧项撤回，新动作按原文发送一次，A/B 空 |
| `modes` | 2 | 1 | 4 | 2 | 2 | 9 | 4 | 1 | 两次设模式，正式助手依次 Plan、Build，另有两条 agent-switched 和一条 system |
| `stop` | 2 | 1 | 4 | 2 | 2 | 6 | 4 | 1 | 首轮中断，原排队项经空闲手动立即发送后自然结束 |
| `form` | 2 | 1 | 1 | 0 | 0 | 0 | 4 | 1 | 整组作答一次，核对原题、反序多选及自由填写 |
| `once` | 2 | 1 | 1 | 0 | 0 | 0 | 4 | 1 | 单次允许一个合成权限请求 |
| `reject` | 2 | 1 | 1 | 0 | 0 | 0 | 4 | 1 | 拒绝一个合成权限请求 |
| `create` | 3 | 1 | 0 | 0 | 0 | 0 | 3 | 1 | 新增一会话、交接一次、无首句 |
| `sentence` | 3 | 1 | 1 | 1 | 1 | 3 | 3 | 1 | 新增一会话、交接一次，首句恰一次 |
| `restore` | 2 | 1 | 0 | 0 | 0 | 0 | 3 | 1 | 交接一次，恢复原归档会话，无新增会话或消息 |
| `browser` | 2 | 2 | 0 | 0 | 0 | 0 | 4 | 1 | 两台模拟设备，三卡、两窗各点击一次，无业务写 |

## 原窗和阶段诊断

- **W1–W5** 逐窗核对原窗键、创建代际和会话，扫描、桌面快照、GET、SSE 的集合都须一致。W1 为 A(X) 一窗，W2 加 B(Y) 两窗，W3 原 A 不换代切到 Y 仍两窗，W4 关闭 A 的 PTY 主端仅余 B，W5 空闲 B 退出后清零。W4 实际 A 已退出，未复现断开后进程持续存活，W5 未验真实 shell 提示符。
- [连接诊断](../../../src-tauri/src/services/opencode_native/connectivity.rs)依次核对 S1 原窗观察与代际、S2 启动形态、S3 物理 TCP 对端、S4 服务发现与自报、S5 服务桥、S6 绑定密钥与契约、S7 视图投影、S8 动作。正常详情前七段通过，未操作为 idle。S7 可读不授予写权。已确认的动作可见 confirmed，未检查的阶段为 skipped。已识别的旧读上下文可返回 S7 `view_rejected`、S8 idle，未认证等早期错误不保证带阶段。
- S8 是同窗、同绑定和有效代际的脱敏提示，配对设备可见。私有队列和原动作仍由原设备按意图核对。A 确认后以原请求同号核对，即使查询提示改指 B，仍返回原回执，A 为 confirmed，B/C 仍 idle。旧结果、迟到回包不得覆盖新窗。移动端本次拒绝与刷新后的最近动作可不同，桌面诊断日志和移动连接详情使用同一阶段语义。中英文提示以界面资源为准，刷新行为由组件回归覆盖。

## A0–A10 的适用范围

- **A0** 正常窗核对 `physical_v2`、ConfirmedV2、监听与消费者同代、正式配对和非空详情。C7 另在隔离密钥后端实测空库、锁定、解锁、丢失，只读重试不创建密钥或改库，未访问系统登录钥匙串。
- **A1、A2、A3** 由 [三窗路径](../../../src-tauri/src/remote/opencode_r3/windows/shared.rs)核对。初始 A/C，B 加入后旧点击 409 `OC_BINDING_STALE`，零发送。刷新后目标一次，固定应答一次，A/B 原生记录相同，C 空。附件按设备和原窗绑定，核对只读副本权限 0400、摘要、类型、字节、对象引用及模型输入。两种附件分例验证。上传本身不发消息。三窗 ReadInbox 均可读且为空，未验证非空上游待办撤回。撤权后配对状态 403 `pairing_invalid`，无新增业务。
- **A4** 配置回执只证设置。另核对正式助手使用的模式、系统更新及固定应答输入。仅初始配置可证时不开放立即发送或重绑，保留撤回和重编。最终状态读取与上游接收之间仍有非原子间隙。
- **A5** 忙时本地暂存，原窗私有队列与上游 inbox 分离，legacyItems 为空，旁窗无私有项。队首已确认但回合未结束时，同代消费者对剩余项两次推进等待记录，待正式结束才续派。另验暂停、恢复、撤回、重编和独占窗重绑。停止按原忙回合核对 `idle:interrupted`，消费者两次跳过，用户在空闲时手动发送原项，控制行与原动作分开结算。
- **A6、A7、A8** 见 [队列控制断言](../../../src-tauri/src/remote/opencode_r3/windows/shared/fifo/controls.rs)。七次 409 的 S8 有三种原因。先核对原窗入队后的 S8 为 `pending/queued_busy`。缺上游对象的 PromoteInbox、缺本地行的优先发送先报 `OC_BINDING_STALE`，本次 S8 为 `preflight_blocked`，两次拒绝后的同窗 GET 均完整保留入队时的 S8，原排队项仍在且内容一致，忙回合修订不变。有效忙项优先发送、缺省预期状态的优先发送及直接 Steer 三项报 `OC_GATE_SEMANTICS_UNPROVEN`、`d24_blocked`。共享窗重绑同码但为 `preflight_blocked`，不生成替换动作，原项保留。暂停时可认领的新优先动作报 `OC_ACTION_CONFLICT`、`claim_conflict`，原窗从 queued_busy 更新，另一同会话窗仍 idle。没有可用上游项的真实插队正例。
- **A9a** 关闭控制保留可读及桥，写报 `OC_REMOTE_DISABLED`。恢复后单停桥，刷新前旧写报 `OC_GATE_SEMANTICS_UNPROVEN`，GET 可读，S5 为 `bridge_not_started`，S6 就绪，刷新后旧修订报 `OC_BINDING_STALE`。三次均为 409 且无新增。原插件自动重连，旧 HTTP 空闲长连接在重绑前收到 EOF，监听同端口换代，迟到释放不影响新代。未证明全部在途请求排空。
- **A9b** 独立自动化用真实 Unix socket 和文件库，v2 替换后重开，完整旧握手只接受 `OPENCODE_BRIDGE_INCARNATION_RETIRED` 且在 prepare 前关闭，新代可登记。对端验明受控。v1 不得替代或退役 v2 另有负例，未实测用户插件热更新或整机重启。
- **A9c** 同会话两张卡与本地队列独立，A 离开后旧动作 409 `OC_GENERATION_MISMATCH`，不转发到 B。未将关窗后的所有本地恢复组合计作实机通过。
- **A9d** [原生服务换代](../../../src-tauri/src/remote/opencode_r3/restart.rs)保持原窗、会话和非零端口，服务创建代际变化。旧点击 409 `OC_GENERATION_MISMATCH`，首次详情 409 `OC_RUNTIME_UNVERIFIED`，S1、S2 正常，S3 为 `generation_drifted`，S4 到 S7 跳过，S8 保留预检拒绝。无正文、新绑定或跨代写入。
- **A10** 两服务共存，额外空回环连接未指向第二服务时 S3 为 `peer_matched_with_proxy_exempt`，原目标一次。宿主再保持到第二服务的空 TCP 后，原写 409 `OC_GENERATION_MISMATCH` 表示原来源无法再证。新 GET 409 `OC_INSTANCE_OWNERSHIP_UNVERIFIED`，S3 为 `proxy_forwards_to_opencode`，无正文和新绑定。第二服务零新增动作及业务记录。未转发真实代理流量，未逐包观测，不能断言未收到请求。

## 互动、创建与浏览器

[互动夹具](../../../src-tauri/tests/fixtures/opencode_r3/interactions.py)直接向原生服务提交合成表单或惰性权限请求，不连接工具。A 经产品入口作答或决定，A/B 对同一对象观察到待办从 1 到 0 和唯一对应事件。B 用旧页面另发相反决定返回 409 `OC_ACTION_CONFLICT`。Y 的原生列表及产品投影核空，C 未初始化缓存仍为 null。未触发永久审批、真实模型或工具执行。

[托管创建与恢复](../../../src-tauri/src/remote/opencode_r3/windows/launch.rs)先拒绝错误或缺失主机以及受限目录请求，核对零新增。末端 GUI 交接由自有 PTY 替代，逐字核对启动模板，执行真实命令尾段及指定会话参数。两种创建均在确认后同号核对，未二次交付。恢复先切离原会话，经正式扫描归档后取回原会话及目录，热状态确认原窗，持久标记只防重。首拍即归档，迟到、阻塞及失效仅由受控回归覆盖。系统沙盒限制 ps，未验真实 ps 保护命令、AppleScript、Terminal.app 或 iTerm 的实际交付与聚焦。

[移动浏览器](../../../src-tauri/tests/fixtures/opencode_r3/browser.cjs)先由 Rust 模拟设备正式配对，再由独立 Chromium 以 PIN 配对。390×844 视口核对同树页面与脚本、样式字节和真实 SSE。三张卡中同会话两窗标签可见且可区分，分别点击，实得 4 次详情 GET，其中 2 次携各自绑定重读，核对离开时关流。设备库确认两台模拟设备均已撤权，另以浏览器旧配对 GET 查询状态，返回 403 `pairing_invalid`。越界或业务写请求、页面错误均零。结论限于修复共用详情语言事件依赖后的同树包，未验旧包、DSH 专属页、浏览器业务写、PWA 缓存或发布包。

## 适配对照和未验项

1. [旧回声矩阵](../../../src-tauri/tests/opencode_macos_adaptive_matrix.rs)普通测试 14/14。构造器固定注入 2.2.5 H02 锚，2.6.6 为模拟自报，旧尾项不能证明真实 `physical_v2` 或显式 `h02_legacy`。第 7 项换版，无论是否同时移除 saved，旧点击先报 `OC_VERSION_MISMATCH`。旧矩阵按场景检查所选能力。缺关联 ID 时发送能力的原因与 POST 错误均为 `OC_CONTRACT_ID_UNSUPPORTED`。缺消息回读时 GET 200、发送禁用，发送能力原因、S6 失败原因和 POST 409 错误均为 `OC_CONTRACT_MISSING`。这两例各有一次探针创建和一次 PATCH，零业务发送，仍有网络副作用。
2. [物理链受控矩阵](../../../src-tauri/src/services/opencode_native/macos_window_scope_tests.rs)使用真实 TCP、PTY、libproc 和 Unix 桥，协议及观察模拟，手工监听令牌、进程内 Router。12 个分支对 13 项操作及附件、插队逐项核对 allowed，未逐项断言所有禁用原因。以下仅列单独验证的阶段、错误码和执行结果。缺消息回读时 S6 为 `OC_CONTRACT_MISSING`，当前有效绑定和修订的 POST 为 409 `OC_GATE_SEMANTICS_UNPROVEN`。本次响应与同窗 GET 的 S8 均为 `preflight_blocked`。缺 files 或与 saved 联合缺失时 S6 仍就绪，文字仍可确认一次。缺 files、同时缺 files 与 saved、缺 form、缺 permission 四种情况上传均返回 409，核对 `error` 为 `OC_CONTRACT_MISSING`，上传响应无 `reasonCode`。另在同一版本同服务移除 form，旧点击 409 `OC_CONTRACT_MISSING`，恢复后新修订只发送一次。作用域漂移、丢回执、未知结果、并发竞争与撤权有受控负例，疑似已提交只核对原动作，不自动重试。
3. 本文 21 项是单版本产品实测。[Windows 首次发送](../../../src-tauri/tests/opencode_native_windows_first_send.rs)与[仅窗口创建首句](../../../src-tauri/tests/opencode_native_windows_window_only_create.rs)仅做 GNU 交叉编译检查，仍有既有未用项告警。A 托管发送、注入证据的三项首发夹具、B1 显式登记及独立拓扑只读、B2 新建窗口首句分别看待。B1 当前修订写入预期 409 `OC_GATE_SEMANTICS_UNPROVEN` 且零业务写。Windows 专属测试、真实终端首句、恢复后准入均未执行。macOS 测试构建仍有既有未用项和链接告警。**M5 双端多版本真机升级待验**，不据此扩大准入。
