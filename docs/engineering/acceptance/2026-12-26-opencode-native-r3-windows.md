# OpenCode 原生窗口 R3 · Windows 静态复核附录

对应[原生窗口验收](2026-12-26-opencode-native-r3.md)。候选源以本轮主验收记录的 SHA256 为准。以初始交汇点 `17e601e9` 为起点，补查 main 前移后的交汇点 `8fe06506`，另比对 R3 开始前的工作树。下表 **R3** 表示该文件有 R3 增量，可包含前期改动；**前期** 表示交汇点后、R3 前已有，含 R2；**旁支** 表示原分支 HEAD 已有的相邻改动。行号均指候选，路径以 [src-tauri](../../../src-tauri/) 为根。两段差异中删除或改写含 windows 的单行 cfg 分别涉及 29、15 个文件，按现有模块入口确认保留、共享或排除。按条件、调用与断言复核，不构成人工逐行签字。

| 证据 | 核实范围 | 限制 |
| --- | --- | --- |
| 静态 | 比对新旧 cfg，核实逐窗数据、调用签名、准入、回执和测试断言。下文“拒绝”“一次”等均为代码要求 | 未在 Windows 执行 |
| 交叉检查 | 在 src-tauri 下 `cargo check --locked --target x86_64-pc-windows-gnu --tests --features opencode-coordinator-tests -j 4`，正式记录退出 0，dev profile。该组合未报 E0063、E0425 或调用签名错误 | 不含最终链接、MSVC、Windows Release、无测试特性的全部组合，也不产生用例通过数 |
| 告警 | lib 30，lib test 9（含重复 5），first_send 5。按标题和来源与首轮通过记录比较未新增，去重后由 40 降到 39，和上次修订一致。lib 含未使用导入、测试辅助、WindowsWritePlan、准入别名及 LocalQueueForm 可见性；lib test 亦有未使用方法。first_send 的 387、602、3984、4002、10257 分别涉及未构造变体、未用方法、两处赋值未读和丢弃 Copy 闭包 | **仍有 dead_code，R2 零告警项未满足**。不得将 check 成功换算为零告警 |
| 实机 | Windows 原窗、真实命名管道、系统凭据、终端、新建和历史恢复、产品前端与桌面 UI 均未执行 | 保留 M5。合成服务、注入事实、macOS 实测不能为上述行为签收 |

## Windows 首句与操作矩阵

[tests/opencode_native_windows_first_send.rs](../../../src-tauri/tests/opencode_native_windows_first_send.rs#L1650)（R3）使用回环合成服务、窗口子进程与插件替身。以下为测试体核对。B1 缺陷编号与显式启动形态 B1 分开。

| 行号 | 生产路径与关键断言 |
| --- | --- |
| 2460–2475、2770、2875–2962 | Production 清空共享及本 Hub 的操作证据，桥与 worker 就绪后再断言为空。Injected 按窗口 PID、服务 PID、显式标志注入 send、once、reject、answer、stop、set_agent 六项；不能用它证明显式形态开放。两者沿用隔离发现、观测与服务替身。先读 view，再绑定 HTTP 监听令牌、起桥和队列，最后刷新 bindingToken。 |
| 1650–1756、1994、2945、3280 | C10 的 start_plugin 从私有配置取 endpoint/token，用当前服务进程 PID、目录与 incarnation 发 protocol 2 hello。验非空 prepare nonce，回 ready，要求 registered 同 nonce 且未标只读。重启、主夹具及另一路启动共用此入口。管道打开可退避，业务请求无此重发授权。 |
| 2479–2580 | 普通 A 读视图不写，桥 confirmed、归属 verified，未登记摘要也可 allowed。显式独立及显式已登记服务均以有效绑定、当前修订、契约可用且 generationReady 为真发起；读可用、写拒绝，409 OC_GATE_SEMANTICS_UNPROVEN，S8 preflight_blocked；逐窗路由、动作、outbox、旧 inject_queue 均为空。排除过期点击、桥失联掩盖准入原因。 |
| 4442–4525 | 注入撤回证据后，派发前已消费即 409 OC_BINDING_STALE、零写。DELETE 期间才被消费则一次 DELETE、零 prompt，settled 原因为 delivered_before_retract，不能宣称已撤回。 |
| 4587–4812、5116–5131、5038–5113、6523 | 三个 windows_first_send 正例都经 start_case 注入，分别针对登记 A、显式独立和显式登记。比较动作前桥确认数、目标 prompt 次数、正式消息 ID 与旁观服务零业务写。总开关关闭后禁止新建动作，旧回执仍可按原 ID 查询和核对，关闭准入不得重新认领。 |
| 3796、3847、5573–5930、5931、6147、6225、6290 | 交付读库忙返回 503，错误对象与代际更换拒绝；活代际不得按死代际归档。死代际有原消息则核实，无消息保留未知或按明确出口归档。同端口换服务、同 PID 换 boot、登记换代和 claim 前断联不写。 |
| 6812、6874、6905、7193、7300、7412、7974 | 冷缓存只能按冻结目标派发；凭据轮换、核对至结算间换代均拒绝。相同代际核对原 prompt 一次，竞争丢槽重新读取胜出来源，不把旧结果改标为新来源。 |
| 8998–9295、9666–10006 | v1 原 ID 可读，重试和 worker 不认领；冻结项不能被立即发送或重绑覆盖。撤权、事务中撤权、读失败不能触发恢复；同 ID 回执跳过恢复和计时。业务事务失败一起回滚，同 epoch 的 worker 与本地操作只恢复一次。 |
| 10057–10809、13610–13833 | 题目或权限读取失败在建行前拦截，reserve 后再失败不得 claim，重绑失败保留原项。离线已知原凭据可本地撤回，未知或同 SID 换窗拒绝。缺失、重复、陈旧、跨设备和跨窗修订均拒；停止、撤回、提升及本地优先分别检查对象或回合。 |
| 10946–11750、11751–12394 | 附件限额、跨窗、换代、重解析点和摘要篡改不得写；有效同名不同内容仅交付一次。答案与决定丢回执只核原请求。切换或停止非 2xx 保留未知，已空闲不打断，新回合不得误停。永久决定另验项目、资源和保存契约；此处无真实批准。 |
| 12500、12879–13469、14218–14988 | 触发者不能替代实际队首，跨工具同 SID 必须消歧，已发送及结算失败重开不重投。无 steer 的普通发送仍可一次；缺关联 ID、递归引用、仅 steer、旧能力修订均拒绝。有效首句原子保存修订，持久撤销同时作用于 view 和执行。 |
| 15018–15319、15625–16592 | 顺序续发按忙回合及自然结束证据检查，中断或失败不续发。覆盖无 parent ID、停止后继续、换会话重绑、未认领窗先排队、切模式前检查与 2.6.6 自动派发/空闲优先。测试名中的版本不证明真实客户端执行。 |

## 构建、观察与远程入口

| 路径与行号 | 来源 | Windows 分支核查 |
| --- | --- | --- |
| Cargo.toml 168、268–294 | R3 | hyper、url 从 Windows 段移至通用依赖，保留 HTTP/1 client，hyper-util 增 tokio。cc、ring、系统框架新增声明限 macOS。 |
| Cargo.lock 5952–5986 | R3 | 应用包依赖边增加 cc、core-foundation-sys、ring、security-framework-sys；锁中存在不表示在 Windows 启用苹果后端。 |
| build.rs 5–8、130–144 | 前期 | 先检查目标 OS 再按宿主 cfg 引用 cc，Mac 宿主交叉检查 Windows 时不编 libproc；原 Windows 构建块仍按宿主 cfg。 |
| src/adapter/opencode.rs 65–176、116、173 | R3 | OpenCodeWindow 携带 PID、出生、boot、SID 和修订；active 与 disconnected 分开，opened 转换保留原生身份。冻结前清除已撤销的展示内容。 |
| src/adapter/mod.rs 1425–1485、2676 | R3 | 去重接收同批窗口集，逐窗分支扩至双端；同 SID 不能直接合并不同窗。 |
| src/adapter/scan_bus.rs 91–122、2867 | R3 | Snapshot 与远程快照一并带 opencode_windows，提交时使用同批信息，避免下游以新身份补旧行。 |
| src/commands/session.rs 818–850 | R3 | 批量隐藏 DismissItem 可附 window_identity，旧请求容许缺省。 |
| src/commands/settings.rs 497–560、602–639、846 | R3 | 观察器状态及安装共用带资产 ID 的入口，测试模块扩为双端；另接撤权归档命令。密钥重试在 Windows 返回 unsupported（remote/mod.rs 2355–2366）。 |
| src/lib.rs 1115–1119 | R3 | 注册四个设置 IPC，注册本身不证明系统凭据可读。 |
| src/monitor/opencode_observation.rs 116、281–358、734 | R3 | 检查登记、出生与终端存活；Windows 额外验样本新鲜度。断联保留拒写线索，换登记清展示，确认退出才退役。 |
| src/monitor/opencode_parser.rs 104–116、160–364 | R3 | 检测 session_part，逐窗扫描把观察身份与会话行关联；不能按相同 SID 推定同一个物理窗。 |
| src/monitor/opencode_tui_observer_install.rs 37、221 | R3 | windows_plugin_asset、windows_status_at 改为共享 plugin_asset、status_with_id_at，取受管文件的加载标识。 |
| src/monitor/process.rs 40–49、174–185 | R3 | 孤儿进程的终端复查限 Mac；Windows verified 仍为 false，保留跳过逻辑。 |
| src/remote/api.rs 923、1030、1136、2481、2940、4675、33298、33576、2383–2455 | R3 | 看板、文件和目标查找使用窗口上下文；序列化夹具核冻结 FILETIME 和同 SID 双身份。文件先定位原窗并核实访问范围。 |
| src/remote/content.rs 1725、5329 | R3 | 共享 SQLite 兼容读取可选文本及 v2 session_part 内容，不授予写权。 |
| src/remote/files.rs 1511、610–618、1550 | R3 | 逐窗文件提取从 Windows 扩至双端，仍按已验目录解析相对路径。逐窗入口按会话目录读取，路径去重采用窗口键。 |
| src/remote/attachments.rs 505、628、805 | R3 | 核对发布探针、项目根与受控写分支；双端共享接口，Windows 仍有重解析点拒绝用例。 |
| src/remote/opencode_native.rs 109–141、332、720、882–883、1326–1328、3204、3674、3834、6274–6367、6651、6774 | R3 | Windows 输出 windowsAdmissionEvidence 与连接阶段，排除非 Windows 的 H02 字段。设备、操作修订及重选回执各自校验。113–115 明确登记只供诊断。Windows 的 S8 取监听属主，原设备另有 owned-pending 只读列表及 withdraw-owned 撤回取稿，拒绝显式跨源、缺设备和主机不符。 |
| src/remote/mod.rs 1318、2135、2160、11892 | R3 | 监听生命周期与 generation_ready 进入状态接口。末尾的 opencode_r3 测试模块仅 Mac。 |
| src/remote/server.rs 168–212、1249、1282、4235 | R3 | 专用生命周期路由层仅 Mac。Windows 使用 ListenerOwner，创建任务复核服务出生，按 PID 和原始出生匹配唯一窗。 |
| src/remote/pairing.rs 564、819 | R3 | 无 OpenCode 表的配对边界、短暂争用重试及长锁有界退出，避免读不到设备状态时推定已授权。 |
| src/remote/watcher.rs 169–200、227 | R3 | 过渡对比键加入窗口维度，避免同会话的另一窗吃掉事件。 |
| src/remote/windows_http_drain_tests.rs 386–392 | R3 | HTTP 排空夹具补空窗口集，保留空会话快照，不虚构可写窗。 |
| src/inject/restore_pending.rs 163–170、295–333、503、617、1830 | R3 | 历史恢复迟到结果按身份及 token 结算；平台专属数据仍分支，Mac opening_tests 不在 Windows。超时按 token 收束为未确认，保留已观察到的交付事实。 |
| src/inject/resume.rs 614、1531–1610 | R3 | 核查环境目录预检及创建终端参数分流。Windows 历史恢复另走已验构建及服务路径。 |
| src/remote/server/tests/t9_restart_gate_tests.rs 405–470 | R3 | SQLite 重启证据覆盖截断和畸形内容，不能用旧题目推断最新待答身份。 |

## 逐窗、桥与执行

以下路径相对 [src/services/opencode_native/](../../../src-tauri/src/services/opencode_native/)。名称含 windows 的文件也可能由两平台共用。表中行号定位被检查的接口和测试。

| 路径与行号 | 来源 | 实际分支与核对结论 |
| --- | --- | --- |
| mod.rs 7–39、47–86 | R3 | 双端引入 owned_pending。禁止 release 打开协调测试特性；共享桥和准入模块，Windows 专用目标、历史恢复与 release 密钥后端保留。原生 steer 常量仍为 false。 |
| platform_target.rs 56–98、133–156、242–269、308–335 | R3 | Windows 进程出生用原生 FILETIME，转 Unix 毫秒先除 10000 再检查纪元差。缺观察宿主为 Unknown。密钥、桥目标和两类准入逐平台转发。 |
| peer_target.rs 208、248、341–416、587、804 | 前期 | B2 逐流反向匹配后再去重。缺反向记录、多 PID、不可读、多服务及代理转发或扫描不完整均拒绝；仅可确认未转发的第三方可豁免。 |
| windows_target.rs 24–201、260、293、330–344、389–436 | R3 | 生产详细选择读取连接表、映像、登记端点，复查代理代际及新表；接收端与原服务 PID 相符才可沿用。测试特性隔离进程句柄和出生替身。 |
| windows_target_tests.rs 221–237 | 前期 | B2 在完整 A 之外加入缺反向行的 B，断言纯选择返回 None；详细代理选择另见 peer_target。 |
| history_restore_windows.rs 50、93、207、246–278、285–327 | 前期 | 恢复沿用构建句柄、登记服务与代际核验，改调详细选择且只收 Unique，再比地址、属主与出生。普通与显式只读参数分测。 |
| managed_admission.rs 102–192、339、372、439 | R3 | 同平台 managed + registered、选中窗唯一、双方 PID 与出生有效、服务出生一致、三个完整小写摘要。admitted 依现场条件和操作支持，admission_recorded 单算历史命中，generation_ready 单列。无全局 SSE 前提。 |
| windows_admission.rs 103、166、314–368、781–827、905、1032–1072 | 前期 | Windows 2.4.3 已登记的托管 A 包含九种操作，Steer、Prioritize、Rebind 三种本地形态独立匹配。显式或缺摘要不借普通 Send 准入；现场可用与历史命中分测。 |
| windows_projection.rs 49–104、233、978–994、995–1033、3027、5604–5680、6073、6315–6394、7731–7848、10398–10436、11606–11646、2855、8817–8837、10430 | R3 | 逐窗读可消歧；Windows 同 SID 第二窗出现即拒写，Mac 的共享证明例外有独立 cfg。写前查原窗 PID、出生、boot、位置、项目、已验 peer、成员修订与监听令牌。冻结 v2 保持 deny_unknown_fields，轨道在伴随列；v1 只核原 ID。B1 两处均用 super::super::NATIVE_STEER_SEMANTICS_PROVEN，提升受限。逐窗文件交付再核原目标，撤回另验原项。取稿时仅比对库内 v1/v2 冻结身份与正路由版本，不授予派发资格。 |
| projection.rs 1819–1827、5174、5694、5827、6073、8743、9187–9247、13391、3440–3490、14448–14575、83–89、11673–11705、11728–11817 | R3 | 双端编入逐窗投影，监听发布、测试绑定和按代停桥分开。Mac 的锁窗重检块受 cfg 保护，Windows 逐窗核验见上一行；Windows 专测模块单独编入。S8 延迟读取按监听代际限量并退役。Windows 仍限基础 20 页，每页最多 20 条。耗尽预算且未见末尾时历史不完整，沿严格游标链补页仅限已核验的 Mac 托管原窗。 |
| projection_route_race_tests.rs 8、276、543、701 | 旁支 | 四处只在 Windows 提前绑定监听和队列，覆盖建路、死代重选、写窗失败回滚与路由修订。 |
| windows_projection_tests.rs 45–51、88–105、179、994–1115 | R3 | Source 补题目、权限、附件、steer 与契约摘要，空源关闭，登记源从文档计算。冷预取覆盖快慢、失败未知与并发共读。 |
| binding_gate.rs 559、625、1599 | R3 | 共享锁窗探针带授权复查及预算，等待后重验。不能将探针成功直接当 Windows 物理写资格。 |
| binding_key.rs 17 | 前期 | 凭据指纹绑定端点和口令，新增 dead_code 属性不覆盖 Windows。 |
| binding_key_init.rs 30–36 | 前期 | into_key 交付零化材料，Windows 仍要求非 debug；Mac 放宽不波及 Windows。 |
| install_key_registry.rs 5–9、50、156、205 | 前期 | 新增平台告警属性，保留旧绑定检查及 pristine 发布约束。是否访问真实保险箱由上层 cfg 决定。 |
| bridge.rs 38–47、102–124 | 前期 | Windows 导出管道实现与确认类型，未发布端点辅助限测试；按 peer 区分 v2、v1 待升级和断联。 |
| bridge_core.rs 118–180、316、445、609、661–707、530 | R3 | 统一协议、nonce、原生出生三态与退役事务。先提交旧代退役，再允许新代确认；待定可替换，故障与重开有单独断言。退役读取失败不提供确认。 |
| bridge_windows.rs 628、736–805、840–913、935–999、1024–1051、1170、1237、1319 | R3 | 校验管道进程、出生和登录身份。v1 锁内置 registered/ack_sent，不能覆盖同代 v2 或取得确认权。v2 ready 后交接，registered 发送失败摘除本槽；持久确认后复核槽及停机状态才发布资格。目标确认检查协议与退役表。 |
| windows_bridge_tests.rs 166、561、715–814、1506 | R3 | 检查回执发出前不可确认，撤销待定、错 nonce、超时保旧、旧 hello 兼容及跨重启退役。 |
| bridge_install.rs 76、204–226、306、1026–1142 | 前期 | Windows 保留重解析点检查与专属注册分支；外部编辑、JSONC 并发变更、相对目录拒绝和 DACL 保留有 Windows 断言。 |
| retract_discovery.rs 15–73 | R3 | 事务内复验设备。账本读忙时屏障不可用，找回限本设备原窗，不移交写权。 |
| retract_receipt.rs 22、459、509、547 | R3 | 校验事件契约、原会话与序号，回读与结算分别检查证据，不能凭队列消失断言撤回成功。 |
| client.rs 318–382、476、529、760、906、1415、2638 | R3 | 共享读取内部返回响应体字节数，展示接口保留原二元组。仅 Mac 编入 read_json_charged 扣减补页预算。检查已验对端连接、同连接契约及封存 intent 的传递，发送消费已封存动作；撤回在封存连接复验，事件流另测接收端。 |
| windows_write_transport_tests.rs 531–545、579–595、631–649 | R3 | 三处 seal_windows_action 调用补双参数回调，匹配会话可封存，串会话和变异 intent 拒绝。 |
| permission_receipt.rs 27–39、111、147–182 | R3 | 单次审批流比对原请求、会话、目录与决定；写前已知对象变化阻断，缺流不能补证。写后 350 ms 内重复、冲突及残帧不得签收。 |
| contract.rs 465、481、905、1544、1800、2018 | R3 | 核验会话与 agent 列表的查询和响应约束，缺列表响应拒绝读取，单独缺切换不影响可证读取。 |
| contract/operation.rs 115、374、526、670 | R3 | R2 受保护项在后继 R3 的 set_agent_ok 增加 read_agents_allowed(doc)。此项有增量，不能签三文件全未变。delivery 可空、递归和关联字段另由首句矩阵检验。 |
| types.rs 389、489、1030–1190、623、1054、1157 | R3 | 公共视图及测试构造器同步，能力、忙回合、inbox 对象、outbox 行分别计算修订，缺值不算匹配。撤回找回项与原项修订、附件数关联。 |
| connectivity.rs 196、670、907、980、1147、1174、1208 | R3 | 受控阶段日志与读写结果映射共用。检查只读、下游跳过、脱敏与 S8 明确拒绝原因，预留不算拒绝，不以阶段色彩推定写入。 |
| actions.rs 1665–1735、1870、2355、4919、6234、10477、11312、12472、21521、26371、35654、5391、8217、10698、13301 | R3 | 先拦未知决定词和非 objectId 附件，再查本设备原回执，才按 D24 拒新 steer/promote；获锁后二查。区分本地队列、认领、封存、只读回查。锁忙和等待中撤权有回执测试。C9 的 data URI 夹具明确排除 Windows，Windows 检查受控副本与文件身份。撤回另检发送前观察、写后回读与结算守卫。 |
| outbox.rs 145、189、560、646、755–814、1171 | R3 | 按监听代际停止和等待，枚举逐窗作用域后派发；Windows 监听入口与旧 worker 存活检查保留。skip_probe 仅 Mac 测试。 |
| owned_pending.rs 28–120、135–245 | R3 | 关窗后原设备仅可找回无派发代次、无认领的单项 queued 记录。复核范围、冻结绑定、载荷及重绑证据，列表仅给摘要。撤回须匹配行修订，有附件需确认；同事务撤回、审计、核实 not_sent 和清载荷，再验授权，提交后才返回正文。不重绑、不访问原生服务。 |
| revoked_archive.rs 53–119、155–158、184、309–334、435、481 | R3 | 共享 group 判定供原设备取稿筛选。 桌面和逐窗归档均重取证据和修订，队列保留阻挡，窗口缺失与过期有测试；归档不等于原动作已成功。 |
| lifecycle.rs 3–6、90–126、518–558 | R3 | 创建计划拒绝显式描述符，检查绝对程序、版本与文件变化；非 Mac 的此处 digest 为空。托管创建同连接专门分支、delivery 和 location 限 Mac，Windows 不能借其证明起窗。 |
| budget.rs 173–180 | R3 | 新 started_at 仅 Mac，Windows 仍按已有 elapsed_ms 与动作预算比较。 |

## 持久化与其余集成目标

路径重新以 src-tauri 为根。

| 路径与行号 | 来源 | 核查结论 |
| --- | --- | --- |
| src/database/dao/mod.rs 36–43 | 前期 | 新增桥退役 DAO 的模块声明，逐窗路由与上传对象仍各自导出。 |
| src/database/schema.rs 1416、1480、1515 | R3 | 新库加入恢复尝试、撤销、桥登记和退役，冻结信息与归属轨道独立落列。 |
| src/database/migration.rs 226、1848–1988、4253 | R3 | 逐窗表惰性迁移扩至双端，失败不得退回 SID 表。旧库独立追加冻结与回合证据列，保留原绑定字节；修订和迁移异常有用例。 |
| src/database/dao/archive.rs 64–90 | R3 | 新增删除代际和 verified 扫描登记限 Mac，不能当作 Windows 看板恢复证据。 |
| src/database/dao/opencode_actions.rs 54、672、1080、2020、2155、2601、4199、4919、2309–2400、4316 | R3 | 保留旧绑定的有效轨道判定；预留时同事务存修订，按窗认领，撤销、崩溃恢复及设备归档分开。测试检查旧记录不覆盖及跨轨认领拒绝。原项历史、撤回屏障与本设备待核项分别查询。 |
| src/database/dao/opencode_outbox.rs 173、359、446、1055、3301、4639 | R3 | 重绑先看原项与证据，归属列仅空值可写，冲突不覆盖。恢复推进快照修订，跨轨覆盖有反例。 |
| src/database/dao/opencode_windows_window_routes.rs 4、84、113、161、211、242 | 前期 | 原 Windows 条件改双端，RouteKey、候选比较更新及重选预留与结算保留逐窗约束。 |
| src/database/dao/opencode_window_cas_tests.rs 469–476 | 前期 | 新参数补 None，换窗守卫拒绝时原队列保持完整。 |
| src/database/dao/opencode_outbox_target_tests.rs 57–80 | 前期 | 使用本平台临时路径和两条目录目标记录，断言同 SID 视图仅返回选中目录。 |
| src/database/dao/opencode_bridge_retired.rs 46、119、154、236、330–425 | R3 | 原始 u64 出生可往返，区分 pending/confirmed；清理对未知存活保守，混合单位与库忙有反例。 |
| src/database/dao/opencode_creates.rs 21、139、151、197–255 | R3 | 创建记录携带启动与程序 pin、未发标记，首句按绑定窗构造；恢复尝试按设备、尝试与 SID 约束，重启不重复打开。 |
| src/database/dao/opencode_upload_objects.rs 152、179、218 | R3 | 增复制路径查询及未发意图释放，签发对象消费仍单独认领。 |
| tests/opencode_native_windows.rs 303、1969、2210、2828、2999、3154、3299 | R3 | 固定旧代表行，覆盖双服务同 SID、缺选择器拒绝、重启及退窗不复活裸 SID 和交叉订阅拒绝。 |
| tests/opencode_native_windows_window_only_create.rs 674、706、799、1230 | R3 | 快照补窗集，夹具主机与预期主机配对，仅缺值时补默认；首句视图改用协调测试构造器。独立创建夹具不证明已开原窗可写。 |
| tests/opencode_tui_observer_install_test.rs 32、59–78 | R3 | 检查受管观察器升级及旧模板显式升级、嵌入资产标识；Unix 硬链接测试另有条件。 |
| tests/zcode_read_remote.rs 627–631 | R3 | ZCode 读目标的共用 RemoteSessionSnapshot 补空窗口集，防结构新增字段漏填。 |

## 原分支的相邻 Windows 条件

这些文件只在交汇点以来的差异中出现。按原有功能特性和测试条件核对接口，不承诺本次 OpenCode 检查覆盖所有 Codex 特性组合。

| 路径与行号 | 来源 | 核查结论 |
| --- | --- | --- |
| src/database/dao/codex_actions.rs 4210 | 旁支 | 强制解除按作用域和提交前检查约束，独立于 OpenCode 认领表。 |
| src/remote/codex_ipc.rs 444、1436、6390–6407 | 旁支 | 停机票据拆分开始和完成，普通队列的强制继续另受双端及 codex-native-queue-core 条件约束。 |
| src/remote/codex_native_queue_delivery.rs 2301 | 旁支 | 追加读取回归拒绝水位文件身份错位，不能将旧代记录当作同代增量。 |
| src/remote/codex_native_queue_delivery_tests.rs 2488、2547 | 旁支 | 脚本读者传递 stored_user_end，复用流式摘要以对齐正式读者。 |
| src/remote/codex_native_queue_identity/bound.rs 2013–2058 | 旁支 | 绑定文件句柄读取增加原记录结束位置，仅使用完整记录边界的摘要。 |
| src/remote/codex_native_queue_reader/protocol.rs 44–48 | 旁支 | 样本字节上限由 128 MiB 调至 1 GiB，非 OpenCode 上传限制。 |
| src/remote/ordinary_dev_native_send.rs 2347、2381、2908、2957 | 旁支 | 忙态协调测试钩子和本地队列刷新诊断，不改变 OpenCode worker。 |
| src/services/codex_control/queue.rs 1986、2020、2048 | 旁支 | 已解除回显与带提交检查的作用域解除分别对接 DAO。 |
| src/services/codex_formal_history.rs 1530、1559、1574 | 旁支 | Windows 句柄与双端受限读取共用流式实现，传原锚位置。 |

## 条件排除和结论边界

[模块入口](../../../src-tauri/src/remote/mod.rs#L11892) 使用 `all(test, target_os = "macos")`。因此 src/remote/opencode_r3/ 下的 windows.rs、windows/launch.rs、windows/shared.rs、windows/shared/browser.rs、windows/shared/fifo.rs、windows/shared/fifo/controls.rs、windows/shared/fifo/interactions.rs、windows/shared/fifo/modes.rs 八个名称均指多扇窗口，全部排除。其余同树 boundary、restart 也继承此条件。

macos_m4_n4.rs 3383 引入 macos_window_scope_tests.rs，后者在 7082、7229、7232 分别引入 macos_queue_tests.rs、retract_discovery_tests.rs、macos_window_files_tests.rs。macos_queue_tests.rs 4316 的 402 条历史用例、macos_window_scope_tests.rs 6567 的原窗 S8 与双窗模式通知用例，以及该文件 7236、7332 的关窗取稿和忙态附件确认用例也仅属 Mac，不能为 Windows 的排队、找回或文件交付签收。另核实 actions.rs 1–3 的 upstream_queue，projection.rs 1819–1821 的 initial_mode，windows_projection.rs 3–5 的 board_archive，lifecycle.rs 3–6 的 delivery/location，restore_pending.rs 100–103 的 Mac 实现和 opening_tests 均未进入 Windows。tests/opencode_native_remote.rs、tests/opencode_pin_readonly.rs、tests/opencode_attachment_binding_regression.rs 的文件级条件限 Mac。未将 Mac 自适应矩阵、Unix 桥、钥匙串或原生多窗实测折算为 Windows 结果。

Windows 同 SID 并窗的关键负例另见 [附件测试](../../../src-tauri/tests/opencode_native_windows_first_send.rs#L11484) 与 [重绑场景](../../../src-tauri/tests/opencode_native_windows_first_send.rs#L16204)。前者检查共享窗口拒绝，后者逐窗核对读允许、写禁止。仍需 Windows 实机验证观察器宿主、TCP 归属、命名管道与插件时序、凭据持久化及真实交互结果。
