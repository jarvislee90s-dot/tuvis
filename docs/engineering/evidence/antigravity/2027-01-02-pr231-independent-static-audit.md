# Tuvis PR #231 · Antigravity 全量独立静态审查与功能缺口报告

审计日期：2027-01-02。结论：**NEEDS FIXES；当前既不是可合并候选，也不是已完成的全功能接入。** 可以进行分模块验收准备，但不能进入最终产品签收。仅取远端代码；没有运行任何测试、构建、实际应用、CLI、消息、审批、配对等；未修改代码、配置、PR、Issue、未提交或发布。

## 1. 执行摘要及版本边界

- [PR #231](https://github.com/jarvislee90s-dot/tuvis/pull/231)：`465bac087b301a6750c10ef3208f6e6f4b5f3dcd`（末尾三提交仅文档证据），实际产品代码止于 `8b97a1f4`（R6）。主线 `2495f52ec031fe815a16dac593a411f970be824d`，共同祖先 `a0ceb08e692efd21d46c17cf92b20e8cc94103f5`，审查结束前重新查远端一致，工作区无差异。
- 相对共同基点：PR 16 个独有提交，612 个文件，+186,849/-2,047；main 独有 93 个提交、331 个变更路径，双方重叠 79 个路径；逐路径只读三方文本分析确认 **30 个文本冲突，49 个自动文本合并，0 个读取错误**（不等同完整 Git 合并或语义通过）。GitHub 报告 open/draft、不可合并；必须先产生同一基线上的合并候选，旧 CI 不替代新候选。
- **R7/R7.1 未上云**：PR 描述明确称 `r71-8b97a1f4f462-7a02663087fc` 尚未提交/推送（130 个已跟踪变更、146 个未跟踪文件）。包括 K01–04/T01–24 共用确认与 Antigravity 接入、两项自述 P0 修复、旧窗/审批/恢复/诊断/无人值守隔离及验包等，均只登记“待集成，未审源码”，不计远端完成。描述中真实六步 0/6、Windows 同候选未签，存在全库红项；本报告不采信为已通过。
- 审查方式：6 个领域独立初审，两个 Astra Ultra 交叉复核，再由主审核对证据、归并分母、优先级与整改顺序。交叉复核发现新账本分项缺口，调整 U08 为 C；将浏览器整页刷新丢稿从首审 P1 调整为 P2（仍为明确功能缺口），将安全关闭与真实生产缺口分开。下文附逐项证据和交叉裁决，不把代理的重复发现累计成更多缺陷。

### 最核心结论

P0–P3 的大部分基础功能已经有真实产品入口，并非只有架构。P4a 与 D21 有真实代码链，但读资格、文件预览、首句确认存在不闭环。**P4b 普通 CLI 文本确实接到原生客户端，不是测试替身；但正常 release 默认只读，开发授权下也还没有达到自动确认、连续交互与恢复目标。队列、附件、App 简短回复和 P4c 不是“全部开发完成，只差真机验收”，而是大量功能尚未接入真实普通 provider。** 不应为已存在的事务、状态和 UI 重建系统，也不能为通路完整而把安全拒绝改成默认放行。

### 1.1 统一功能统计（状态互斥、统计非测试通过率）

A：静态可确认正常产品路径完整；B：已有代码链，平台/权限/构建/可靠证据条件限制；C：部分实现且有可指出的代码缺口；D：仅框架/接口/隔离实验/test；E：无实现；F：当前官方契约不支持或可靠能力未获证；G：主要判据仅运行才能确定；H：明确独立后续/本期排除。B 不是正式版实收，G 不是 bug。可见需求行不以每条单测或 commit 细分。分别汇总九个业务模块；官方 App 外跳在 P4a 已计一次，不再在 P4b-A3 重计；U08 依二审从 A 改 C，原分母不增加。各表中后续 H 独立列出并排除分母，F 保留（体现原始需求覆盖），同时提供排除已明示官方限制的参考值。公共底座 12 项单独统计，不混入新增业务功能；#234 阶段 3/4 单独列后续，不重复计入 #225。

| 模块 | 总数 | A | B | C | D | E | F | G | H | 严格实现率 A/(总-H) | 含条件 (A+B)/(总-H) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| P0 接入/识别 | 8 | 3 | 2 | 1 | 0 | 0 | 0 | 2 | 0 | 37.5% | 62.5% |
| P1 资源 | 29 | 11 | 7 | 7 | 0 | 0 | 1 | 2 | 1 | 39.3% | 64.3% |
| P2 会话/通知 | 20 | 14 | 3 | 2 | 0 | 0 | 0 | 1 | 0 | 70.0% | 85.0% |
| P3 计量/速度/额度 | 23 | 14 | 3 | 2 | 0 | 0 | 1 | 3 | 0 | 60.9% | 73.9% |
| P4a 阅读/官方交接 | 15 | 6 | 3 | 4 | 0 | 0 | 1 | 1 | 0 | 40.0% | 60.0% |
| D21 新建 | 11 | 6 | 2 | 1 | 0 | 0 | 0 | 2 | 0 | 54.5% | 72.7% |
| P4b 原会话文本 | 21 | 3 | 10 | 6 | 0 | 0 | 1 | 1 | 0 | 14.3% | 61.9% |
| P4b 队列/附件/App | 10 | 0 | 0 | 8 | 1 | 0 | 0 | 0 | 1 | 0.0% | 0.0% |
| P4c 深度控制 | 13 | 0 | 1 | 0 | 9 | 0 | 2 | 0 | 1 | 0.0% | 8.3% |
| **合计** | **150** | **57** | **31** | **31** | **10** | **0** | **6** | **12** | **3** | **38.8%** | **59.9%** |
| 公共底座独立横向表 | 12 | 6 | 1 | 1 | 0 | 0 | 0 | 4 | 0 | 50.0% | 58.3% |

因此：147 项非 H 需求中，57 完整、31 条件、31 部分、10 框架或未接真实入口、6 目前官方限制、12 单纯需运行证据。去掉 6 项 F 时参考覆盖率为 57/141=40.4%、88/141=62.4%。这是本次拆解口径的静态功能覆盖率，不是项目实际工期消耗率，不能与 #225 的复选框勾选率比较。真正未收口的实现类行 C+D+E = **41**（另有公共兼容 C=1），其中 31 是部分实现，10 是框架/实验。不是 41 个独立工单：队列/附件、自动确认、读取资格等共享根因；D 中部分依赖官方可证通道，不能保证纯编码解决。已条件实现的 31 和 G 的 12 不应全算作新开发。正式发行仍需获证后把核验边界、上线策略和真实验收闭环。若将当前明确暂缓的 App 短回、P4c 可选项排除交付里程碑，完成率需重设分母，不能悄悄改分母以制造成功。

## 2. 重要问题，优先级统一裁决（与详细分模块表对应）

| 排序 | 问题 | 定级与性质 | 关键静态证据 | 产品后果 / 修复方向 |
|---|---|---|---|---|
| 1 | 未确认送达却清理原稿 | P1 确定；旧人工核销语义与新需求冲突，必须修 | `src/mobile/antigravity/useAction.ts:184–195,300–307`，`drafts.ts:75–90`；#234 共用设计三 | 用户明确未观察到，不应变成送达清稿；分开终止核对与确认交付，兼顾旧回执，原文和材料可编辑且不自动重投。此处确有错误清稿，但按旧 R6 明示人工操作、非普通自动错投，列 P1 发布阻塞；不是声称无数据丢失风险。 |
| 2 | 普通发送没有自动正式回读闭环 | P1 原需求未交付 | `src-tauri/src/remote/antigravity_control/dispatch.rs:3034–3035`；`src/mobile/antigravity/useAction.ts:295–308,345–353` | 同文仅 observed，不能自动认完成。优先审并集成本地已声称实现的 R7，采用证实的同动作因果回读与修订保护；不重写现有 provider。 |
| 3 | 发布版全局只读；普通 CLI 文本只有受控开发授权路径 | B / 发布资格缺口，不是安全 bug | `src-tauri/src/remote/antigravity_control/dispatch.rs:1278–1282,3022–3039`，`src-tauri/src/services/antigravity_cli_setup.rs:1789–1790` | 用户正式版不能发；保留未授权拒绝，按正常产品逐形态获得可靠证据和正式批准后接入。 |
| 4 | 真队列/附件初始资格与派发推进未接 | P1 功能缺口，共因多个 C | `src-tauri/src/remote/antigravity_control/dispatch.rs:1463–1504,2990–3012` | 有界面、SQLite、回滚，不意味着用户能入队或发送附件；先补可靠原轮次及材料归属，再完成逐项闭环。 |
| 5 | App 正文未复核活体，CLI 正文与预览资格不一致 | 两个 P1，统一读契约 | `src-tauri/src/remote/antigravity.rs:436–442,486–518,665–669,849–893` | 退出后旧缓存可能短暂显示；合法正文里已列文件却打不开。保留主机级官方外跳，统一正文/文件只读条件，不扩大到写。 |
| 6 | 文件确定不可读之后旧正文仍在 | P1 确定的 UI 状态错误 | `src/mobile/api.ts:782–787`，`src/mobile/AntigravityDetail.tsx:726–740,992–994,1246` | 清了文件没同步清正文；正常网络失败及明确 HTTP 403/409 是不同情况，不能泛称撤权后仍获取新数据。统一失效状态。 |
| 7 | 跨进程双失联的长期资源占用 | 条件 P1 可用性欠账，已知安全关闭 | `src-tauri/src/database/dao/antigravity_control.rs:640–664` 与 `client.rs:26–29`，监督者终态验证路径 | 若未能可靠确认终态，该主机的 AGY 临时发送槽不可继续；不是整个 Tuvis 停机，不凭超时强释；补可靠见证和可说明的恢复。 |
| 8 | 项目/插件/历史 MCP 后端发现却无 UI | P1 确定 | `src/components/resources/AntigravityResources.tsx:667–683,1081–1110,1246–1299` | 全局 MCP 正常；非全局来源接线遗漏，按来源读展示，禁止误纳入全局写。 |
| 9 | App 短回、深交互仍无正式 provider | D/F/H：能力交付缺口而非强行开放的 Bug | `src-tauri/src/remote/antigravity_control/dispatch.rs:4373–4379`，`decision_dispatch.rs:30–40,163–179,417–421` | 仅本机历史/官方跳转、影子审批/问答/计划等；需官方可证契约、逐操作真实接线。App 当前明确只读，不能拿缺接口单独阻塞已批准的只读里程碑。 |
| 10 | 旧主线兼容及 30 处文本冲突（79 处重叠） | 合并阻塞（非 79 项代码 bug），另 1 条 P2 兼容差异 | `src-tauri/src/commands/manifest.rs:586–601,627–634,1020–1045`，`services/skill/repo_tx.rs:70–96,198–220` | 普通非 AGY 插件在允许同名大小写差异的卷可装不可卸，存量带内部链接也可能被拒；其他公共 DB 压力待验；必须对齐最新 main 并核验旧工具。 |

本轮没有足够静态证据坐实实际错投、越权、自动双发、账本总额损坏等 P0；这不是 P0 风险已排除。PR 描述的两个未推送 P0 必须在候选集成后独立审阅，第一轮与二轮反查发现 R6 已覆盖部分确定未创建的收尾，不能照搬历史判定为远端两个已证 P0。详见发送二审。其余验证到的 P2 包括整页刷新丢本地草稿（承诺场景仍必须修）、Skill 来源与描述、状态未知/子待办扫描、额度时间、晚到 Token 分项、D21 首句包装以及普通资源兼容；各完整路径/条件/验收见附录。未运行任何建议中的验收。

## 3. Tracking Issue 对照和待集成清单

| Issue | 原始需求 | 代码已覆盖 | 未覆盖和状态 | 剩余工作 |
|---|---|---|---|---|
| [#225](https://github.com/jarvislee90s-dot/tuvis/issues/225) P0 | 双端资源/身份/版本/探测 | 安装、分形态、共享诊断 | 版本 UI、Gemini 共存真实边界 | 小开发与真机 |
| #225 P1 | Skill、MCP、预设 | 受管包、共享/CLI 范围、全局 MCP 事务、预设 | 非全局发现 UI、元数据/冲突/manifest/恢复提示 | 补可见入口及产品验证，App-only F |
| #225 P2 | 建卡、父子、Hook、三色灯、恢复和提醒 | 生产接线 | 失证时状态、限量待办；真实误报率 | 有界收口及现场对照 |
| #225 P3 | 分端账本/价格/速度/额度 | 可用路径 | 迟到分项、额度时间；真实流式增量来源不足 | 定向修复，逐账对比、CLI 账号验收 |
| #225 P4a/D21 | 只读、官方交接、独立新建 | 正文、分页、归档、App 显式外跳；新建两平台真实入口 | 读契约、预览、失效清理，首句格式；CLI 官方深链 F | 统一修复，不为新建而开放旧会话发送 |
| #225 P4b | CLI 原窗文本、忙时队列、材料；App 短回复 | 受控真客户端、事务、草稿/核对框架 | 自动回读/确认、刷新保稿、恢复、普通 provider 队列/附件；App 只读 | 先 R7 入云及同候选审查、按真实路径补缺；App 可暂缓 |
| #225 P4c | 审批、问答、停止、计划、插队 | 只读提示、隔离设计和收口机制 | 普通生产路径未接，官方已弹卡契约不足 | 分操作取证及阶段化实现，禁止统一默认放权 |
| #225 收官 | 双端回归、撤权、并发、升级、文档 | 布局、键集、若干保护代码存在 | 无合并候选、无本轮真实证据 | after integration 全量回归与功能验收 |
| [#234](https://github.com/jarvislee90s-dot/tuvis/issues/234) 阶段 1/2 | 公共确认 + 首个 AGY 操作实现 | R6 基础动作链 | R7/R7.1 仅描述；不能审未推代码 | 待集成，按明确用户旅程审查 |
| #234 阶段 3/4 | 六个工具（Codex CLI/App 分验）迁移及审批/答题/模式/停止共 10 个工作项 | 现有工具原路径保留，不等于新共用框架已迁移 | H 独立后续；另有两条公共验收条件 | 单独工程，不计入 #225 新功能开发 |

#225 当前正文 14/26 勾选，12 个未勾；原 P4 计划 116/131 步、14/30 条判据、38 个双平台现场整项未签，这些是历史跟踪记录并非本审计计数。#225、#234 均读取了完整正文，评论列表为空。#234 的原推进阶段 3 与 4 共 6+4 工作项，另两条验收条件，均独立，不重复增入 #225。对 R7/R7.1 无实际源码的部分，不能准确量化尚未推送的每项代码完成度或工程量；只可记录已自述的 K01–04、T01–24、R01–20 范围和未签证据。

## 4. 跨模块架构裁决

1. **状态权威拆分不够彻底**：活动正文、文件预览和操作入口不应由三个独立资格判断推导；确认收到、业务动作已完成、临时进程退出、下一次派发和清稿是不同事实。统一权威事实与有效期，UI 派生可用状态，保留未知。
2. **复用不等于动所有工具**：AGY 已有较完整独立 adapter、DAO、mobile 逻辑。#234 希望共用动作核对、草稿、超时与恢复，保留各工具真实 provider，不重写本轮既有旧路径；共享资源管理也不能让 AGY 包格式意外支配所有插件。
3. **条件代码不得被当成普通产品**：release、普通 debug、专测编译及影子激活的行为不同。能力矩阵需要同 actual provider、动作证据与 UI 逐项相符；不可用应解释限制，而非展示可执行假控件。
4. **并发与数据**：同一合法动作一次，赛跑时以可信正式结果为准，失败不能重投；多设备并发、草稿版本、撤权、进程代际、账本迟到明细分开处理。DB 启动重复索引重建和资源卸载长锁属于可分析的工程风险，但没跑测试不能说已经死锁或毁坏旧库。
5. **主线回归**：现有主线是 v0.7.3 审定代码，包含独立主线修复。双方 79 路径重叠、30 个文本冲突，不能把 HEAD 相对 main 缺少某文件内容推断为已故意删掉，又不能沿用之前的代码回归结果。合并候选需维持原有工具操作、数据迁移、权限及双语文档。
6. **产品优先**：角色不是“修 186k 行新增代码”。重点是能否通过正常入口到达用户需要的行为；静态的已接通部分优先复用。重要缺口按共享根因收敛，避免单点补丁堆叠。技术验收在未来先做，然后功能验收和产品验收才签收。

## 5. 建议的最小剩余实施路线（本轮只读，不执行）

| 批次 / 顺序 | 任务包（按共享根因） | 先决条件与未来产品验收 |
|---|---|---|
| 0 | 冻结 R7.1 源和远端 3 个证据提交、实质差异审阅；在最新 main 之上形成不覆盖主线的精确候选 | 核实实际 R7 代码，不能把 PR 描述当提交。保留 #232/#243 等原有范围；合并候选能复核，不启动发布。 |
| 1a | 发送确认/草稿/回执状态收口：确认原动作、未知保稿、同文、刷新/换稿、迟到旧回执、创建和退出分层 | 先将 R7 候选与现有 R6 对照，避免重做。用户正常发送一次可看到结果、接着发下一条；不知道结果时可结束核对但保留稿，原窗和旁窗不串、未确认不自动重投；整页刷新/撤权区别。独立 Review 和功能验收。 |
| 1b | 统一正文、文件预览和失效状态的只读契约 | 依赖当前候选；与 1a 可并行、接口契约先定。App 关闭后正文不冒充活卡；主机级外跳仍可用；合法 CLI 记录的可预览文件可点开，明确不可读时正文/预览同步失效，临时网络故障诚实降级。 |
| 1c | 资源来源 UI 与 metadata/冲突/卸载边界 | 1a/1b 可并行，保留全局 MCP 写范围；项目/插件/历史只读列表完整、同名不同来源清楚、既有非 AGY 插件可安全卸载或获明确恢复指引。 |
| 1d | 有界资源回收与待定动作恢复 | 依赖 1a 的动作和终态语义；区分确定未创建、确定退出与仍未知，绝不强释不确定状态，且用户知道被阻塞原因。 |
| 2a | P2/P3/D21 定向修补 | 状态未知和待办分页、Token 迟到分项、额度时间、首句正式投影、Skill 诊断和提示均可小批独立并行；用真实用户可观察结果验收，不只测函数。 |
| 2b | 真实普通 CLI 队列＋附件：进度事实、待发消费、材料范围与生命周期 | 必须在 1a/1d 稳定且具备对应真实操作证据后实施。两条连续待发、暂停后零派发、恢复逐条、取回全文、材料失效拒绝、不自动重发；图片/文件/纯附件各独立验收。 |
| 3 | Windows/macOS 普通原窗独立签收、旧窗/Magpie 按能力、官方与逐操作通道边界 | 只准经确认的正常操作；将官方契约不足的 App 简短回复/原卡决定等作为受限待定，P4c 按审批、答题、计划、停止逐项实现和评审，未得正式证据保持关闭。D21 两平台单独验证。 |
| 4 | 公共回归与 #234 后续 | 当前候选既有工具回归不可省；#234 阶段 3/4 独立后续，不阻塞已收口 #225 子范围。只读影子比较不另派发。合并前逐产品场景验证，并出准确中英手册/能力矩阵。 |

这不是新增五套架构，而是按共同源头收口：先把已有 R7 候选送到可审计的精确基线，再用 1a–1d 消除明显产品阻塞，接通 2a/2b，最后按官方证据选择 3/4。与真机操作有关的特别批准和实际验收本轮未进行；禁止放宽逐操作权限以获取“全绿”。

## 6. 最终回答（对应任务书八问）

1. 真正实现：双端发现/分卡、资源受管整包与全局 MCP、预设、监控/Hook/提醒、分端账本与费用、条件速度及 CLI 额度、App 官方跳转、部分正文/历史和 D21 真实入口；细节与静态状态见逐条表。
2. 框架不能实际使用：CLI 本地队列和附件的生产资格/回合推进、App 简短回复、待办后的决定/答题/模式/计划/停止/插队，多为 C/D；普通 release 原会话文本未开放。
3. 仅缺运行证据的有 12 行；另 31 行有条件实现，均需要具体宿主/版本/授权验证。不是所有 43 行都无需工程动作，B 的发行/准入需独立核定。
4. 大量开发尚在 P4c 真实接线、队列/附件的真实提供器、R7 集成与产品收口。App 直发等可能首先需要官方能力，不是堆代码即可解决。
5. 6 行明确官方能力受限或尚无可信契约，例：App 独占 Skill、真实连续流式速度、CLI 官方直达/旧独立窗、原生已弹审批与 App 可选卡等。请看 F 行，不能断言未来不存在接口。
6. 41 个实现缺口行（31 C + 10 D，另公共兼容 1）不是 41 个独立功能开发包；应先审未上云 R7 后重新计算纯新增工程量。已明确的修复按任务包可以集中收口；暂无可信人天估算，取决于实际候选及官方可证能力，不用缺真机代替开发。
7. 仅解决 P0/P1 **不足以签本 PR 原始全功能目标**，尚有未接的 C/D、真实发行门禁和当前 main 冲突。若先做受控文本里程碑，应固定范围并如实标受限；绝不把 App/审批等写作已交付。当前不建议合并。
8. 下一轮最值得优先做：先保存和集成 R7/R7.1（不能覆盖证据和主线）；对照本报告的异常清稿、正式确认、恢复、读资格以及 MCP 产品入口逐项闭环，不再从旧小任务重复零散开发。以新 SHA 的真实产品验收决定能否结束本轮。

## 7. 设计依据索引（按精确 PR 快照）

- [AGENTS.md](https://github.com/jarvislee90s-dot/tuvis/blob/465bac087b301a6750c10ef3208f6e6f4b5f3dcd/AGENTS.md)；[MASTER-PLAN.md](https://github.com/jarvislee90s-dot/tuvis/blob/465bac087b301a6750c10ef3208f6e6f4b5f3dcd/docs/MASTER-PLAN.md)（最高设计依据）；[#225](https://github.com/jarvislee90s-dot/tuvis/issues/225)、[#234](https://github.com/jarvislee90s-dot/tuvis/issues/234)。
- [P0–P4 接入规范](https://github.com/jarvislee90s-dot/tuvis/blob/465bac087b301a6750c10ef3208f6e6f4b5f3dcd/docs/engineering/specs/2026-12-15-antigravity-integration.md)、[远控方案](https://github.com/jarvislee90s-dot/tuvis/blob/465bac087b301a6750c10ef3208f6e6f4b5f3dcd/docs/engineering/specs/2026-12-19-antigravity-remote-options.md)、[功能证据矩阵](https://github.com/jarvislee90s-dot/tuvis/blob/465bac087b301a6750c10ef3208f6e6f4b5f3dcd/docs/engineering/evidence/antigravity/功能证据矩阵.md)。
- [P4 计划](https://github.com/jarvislee90s-dot/tuvis/blob/465bac087b301a6750c10ef3208f6e6f4b5f3dcd/docs/engineering/plans/2026-12-20-antigravity-p4.md)、[跨机交接](https://github.com/jarvislee90s-dot/tuvis/blob/465bac087b301a6750c10ef3208f6e6f4b5f3dcd/docs/engineering/plans/2026-12-22-antigravity-cli-pr-handoff.md)、[CLI 实发](https://github.com/jarvislee90s-dot/tuvis/blob/465bac087b301a6750c10ef3208f6e6f4b5f3dcd/docs/engineering/plans/2026-12-22-antigravity-cli-live-send.md)、[Windows 附表](https://github.com/jarvislee90s-dot/tuvis/blob/465bac087b301a6750c10ef3208f6e6f4b5f3dcd/docs/engineering/plans/2026-12-22-antigravity-cli-live-send-windows.md)、[R6](https://github.com/jarvislee90s-dot/tuvis/blob/465bac087b301a6750c10ef3208f6e6f4b5f3dcd/docs/engineering/plans/2026-12-26-antigravity-p4-r6.md)。
- Windows 审批补测与勘误、其它各阶段验收表见 PR 尾三提交及 `docs/engineering/acceptance/`；仅定位需求，不沿用实测宣称。R7/R7.1 外部交接包、本地未跟踪源、未上云日志未纳为实施证据。

## 8. 附录：分模块逐条证据、严重问题、最小修复及功能验收建议

以下为归并后的详细审查附录，代码路径及行号均对应该远端 SHA（除明确 old merge-base 比较）；路径简称见各附录开头。已修订数值及优先级依据统一裁决。后两份复核是交叉证据，不重新计算功能分母。


---

# Tuvis PR #231 独立静态审计：P0 / P1

基线：远端 HEAD `465bac087b301a6750c10ef3208f6e6f4b5f3dcd`（detach），main `2495f52ec031fe815a16dac593a411f970be824d`，merge-base `a0ceb08e692efd21d46c17cf92b20e8cc94103f5`。以 MASTER-PLAN 作为最高设计依据；具体需求依据 #225、spec 2026-12-15 §工程边界/P0/P1、证据矩阵 R01–R10、P1 执行计划与真实入口。不把 #225 的勾选视为验收；#234 阶段 3/4 非本模块交付。没有运行应用、CLI、构建、测试或修改仓库。文件行号均为此 HEAD。以下 A = 静态可确认交付代码闭环，不表示实际宿主已经测试；G 只用于主要判据本身必须看运行行为的项，与已实现的文件管理判据单独计数。B 表示现有代码走特定受控条件；F 仅明确本期不支持/无官方证据的能力，不说未来永远不能做；H 后续非本 PR。C 表示有明确实现缺口，不是仅未真机。

## 逐项功能清单

| 模块 | 功能点（独立计数） | 需求来源 | 云端代码位置 | 状态 | 功能缺口与边界 | 优先级 |
|---|---|---|---|---|---|---|
| P0 | 单一 Antigravity 工具族，App/CLI 分安装 | #225 P0，spec 工具族 | adapter/mod.rs:1253,1268；adapter/antigravity.rs:849–963；services/tool_settings.rs:72–78；src/pages/settings.tsx:1071–1093 | A | 安装证据分开，缺一端不阻另一；正常桌面入口可见，实际安装环境另验 | — |
| P0 | 两端版本识别且在工具管理显示 | spec 工具族（安装、版本、可用能力），P0 双端版本 | adapter/antigravity.rs:866–869 仅 bool；commands/settings.rs:245–281；src/pages/settings.tsx:1071–1093；services/antigravity_quota.rs:447–457 | C | CLI 版本已在官方签名程序诊断/准入读，工具管理无 App/CLI 版本字段及显示；App 版本探测欠缺。安装与写入能力应分开标示 | P2 |
| P0 | App/CLI 进程分类，排除辅助/管理/投递进程 | spec 工程入口，P0 | adapter/antigravity.rs:90–244,797–803；adapter/antigravity/launch.rs | A | 静态分类、适配器注册与扫描入口接通；不会仅按目录合并 App/CLI | — |
| P0 | 进程/宿主代际与初步会话身份 | spec 实例代际 | adapter/antigravity.rs:810–822；monitor/antigravity/discovery.rs；services/antigravity_remote.rs:469–495；services/antigravity_control/peer.rs:143–190 | A | 能确认身份分维度、进程 start_time 检查进入生产扫描；写入身份最终准入由 P4 单列，不在这里重复数 | — |
| P0 | CLI 独立与共享服务区分、分段诊断 | spec P0 RC/工程边界 | services/antigravity_remote.rs:498–553；services/antigravity_control/peer.rs:153–182,1125–1155；commands/antigravity.rs:1256,1283,1291,1298；lib.rs:1248–1257 | B | 非共享/未验证实例保持受限；已实现诊断，不视为原窗发送能力 | — |
| P0 | 多版本/升级与能力契约区别 | spec P0.2，不设样本为最低版本 | services/antigravity_quota.rs:447–457,819–839；services/antigravity_control/peer.rs:156–163,609–652,1135–1155 | B | 版本与契约分离已有生产实装；历史/不同构建是否同机可对等工作另需运行证据 | — |
| P0 | 旧 IDE/Gemini CLI 共存不会扰动 | #225 P0，spec P0-B | adapter/antigravity.rs:110–190；resource/antigravity/mod.rs:31–37；discovery.rs:329–360；证据矩阵 R02/R06 与双端证据摘录:13 | G | 独立写目录避免默认接管旧 .gemini/skills；两端报告 Gemini CLI 未安装，不足以确认共存，旧 IDE 可执行名同形时也需要真实分类样本；未证实行为错误 | 验收 |
| P0 | Mac/Windows 的宿主版本/资源/实例/通道综合复验 | #225 P0，spec P0.2 | adapter/antigravity.rs:871–963 平台分支；P1 gate；peer 平台分支；证据矩阵已有样本 | G | 分端调查样本不是最终 Tuvis 产品运行证据；具体资源、会话、写回读、额度由对应阶段统计，避免重复 | 验收 |
| P1 | 全局、专属、共享、兼容、项目与插件 Skill 来源读取 | #225 P1，spec §P1.1(1) | resource/antigravity/discovery.rs:312–440；commands/antigravity.rs:98–176；AntigravityResources.tsx:1210–1243,1280–1299；lib.rs:1238,1269–1270 | A | 文件来源与已登记项目入口接通；不保证实际宿主加载见后项 | — |
| P1 | 同实体多入口按真实路径合并，外部来源不写 | spec §P1.1(1)，R04 | discovery.rs:42–105,442–511；测试源码 547,572,611,624 | A | 读目录和 canonicalize，无创建；断链保留诊断，作用域在 origins 中记录 | — |
| P1 | 发现条目确有 Skill、展示名称与描述 | spec §P1.1(1) | discovery.rs:14–39,63–109,447–463；actions.rs:3943–4014；AntigravityResources.tsx:949–961 | C | 普通可见空目录被列作 Skill；解析 description 后丢掉，Source.description 永远 None，UI 也不显示。包写入仍拒无 SKILL.md，故非数据破坏 | P2 |
| P1 | 同名异实体/仓库冲突处理 | spec §P1.1(1)(2)，R04 | discovery.rs:488–503；actions.rs:423–431；mod.rs:289–294；AntigravityResources.tsx:669–677,938,1024–1037 | C | 外部发现之间能保留冲突；仓库与外部按 name 判“已入库”，无法经 UI 对实际不同内容走同名冲突；仓库附加在冲突统计之后，UI 可无冲突提示 | P2 |
| P1 | 真实生效、内置 Skill、全局/项目 skills.json 排除诊断 | spec Skill 分配、R04/R06；P1 计划 224 | discovery.rs:312–440 仅目录和 MCP/Hook；Source 字段 mod.rs:169–196；AntigravityResources.tsx:949–1005 | C | 未发现 skills.json 读入或内置来源枚举，无法显示已配置但被排除和优先级未知的明晰诊断；不应在无证据时自动改写 manifest | P2 |
| P1 | 导入仓库与分配分离 | spec §P1.1(2) | AntigravityResources.tsx:474–503,1029–1037；commands/antigravity.rs:179–185；actions.rs:340–437,560–569；package.rs:95–134 | A | 合法非插件、非同名来源可入库且仅已存在分配触发同步；外部源不替换，同名处理缺口另列 | — |
| P1 | 共享/仅 CLI 受管分配、明确影响范围 | spec §P1.1(3)，R01/02 | resource/antigravity/mod.rs:26–37,141–152；ResourceKindDialog.tsx:890–938,1145–1153；AntigravityMatrixScopeDialog.tsx:219–245；actions.rs:571–591,440–474 | B | Mac/Windows 正常写入口与受管整包；Linux 等 gate 关闭；实际 App/CLI 加载需另外验收 | — |
| P1 | 仅 App 隔离 | spec §P1，R03，#225 明确不开放 | mod.rs:26–37；ScopePicker AntigravityResources.tsx:60–86；scope 选择无 App 独占 | F | 没有验证的官方独立全局范围，明确不开放；不把共享代替 App-only | 非阻塞 |
| P1 | 安全整包拷贝/摘要（含相对资源） | spec 2026-12-16 修订、R05/07 | package.rs:17–103,107–155；actions.rs:440–474；deploy.rs 受管引擎 | B | 按双平台受管拷贝而非旧链接，拒绝不完整包/链接/重解析点/冲突；宿主加载效果非静态可判 | — |
| P1 | 共享与专属切换，失败恢复 | spec §P1.1(3)，R07 | AntigravityResources.tsx:765–774,1490+；actions.rs:440–474,575–591；deploy.rs migrate/operation 恢复 | B | 已有按旧 scope 专门 migrate 写链，非并列伪启停；真机效果另查 | — |
| P1 | 显式同步、仓库变更触发整包同步 | spec §P1，R07 | actions.rs:592–666,699–932；commands/resource.rs:249；services/skill/repo_tx.rs:913；commands/manifest.rs:1340；AntigravityMatrixScopeDialog.tsx:55–76 | B | 正常 sync 入口与导入/manifest/仓库更新挂接；外部内容变动保留并提示，不常驻监听 | — |
| P1 | 外部修改/归属不明、源缺失目标缺失保留与再核对 | spec §P1、P1.1 | actions.rs:609–638,3796–3892,3939–4064；mod.rs:247–287；AntigravityMatrixScopeDialog.tsx:118–205；lib.rs:1647 | A | 生产与 UI 有报告、拒绝强覆盖；缺失只允许显式同步，不自动重建 | — |
| P1 | 撤销受管分配、仓库删除前引用检查 | spec §P1.1(4) | actions.rs:668–692,1350–1443；commands/manifest.rs:247；AntigravityMatrixScopeDialog.tsx:60–76,195–205 | B | 只处理记录中的自有副本，禁止删仍被引用的仓库；其他来源依然可用的提示另列 | — |
| P1 | 禁用时说明其他来源仍可能生效 | spec §P1.1(4)，P1 计划 224 | actions.rs:668–694 返回通用 synced；AntigravityResources.tsx:474–524,935–1078；AntigravityMatrixScopeDialog.tsx:60–76 | C | 没有实际持有的其他来源剩余检查与结果提示；同名来源原本存在时状态只报操作完成，用户容易把“兔维斯解除”当“宿主完全禁用”；无法证明实际调用赢家不应冒称确定 | P2 |
| P1 | 资源有效期/待刷新与实际宿主生效 | spec §P1.1 验收，R07 | Source.reload_required mod.rs:190–192；actions.rs:218–282,3975–4005；AntigravityResources.tsx:1002–1005；scope dialog:140–143 | A | 静态“待刷新”已接通；实际刷新后 App/CLI 使用正确资源见下项 G | — |
| P1 | App/CLI 实际 Skill 调用、跨平台刷新与跨端恢复 | #225 未勾 P1 实际宿主，spec 验收 | 测试源码 package/deploy/preset；P1 manual checklist；证据矩阵 R01–07 | G | 静态不证明真实调用、重启时何时生效或配套文件可用。仅真实产品验收，不判代码失败 | 验收 |
| P1 | 全局 MCP 文件级新增/修改/删除/启停 | #225 P1，spec §P1.2，R08 | AntigravityResources.tsx:560–629,1081–1207,1536–1605；commands/antigravity.rs:188–207,402–483；services/mcp/antigravity.rs:114–126,310–370 | A | 入口与后端真实文件写连接；仅有效全局项，非法项只读/同名拒写 | — |
| P1 | MCP stdio/HTTP 字段及未知字段/脱敏保护 | spec §P1.2 | services/mcp/antigravity.rs:192–307,1353–1415；AntigravityResources.tsx:146–255,584–629；测试源码 1626,1741 | A | 字段级 patch 与未知字段保留，编辑只送变化，不回写占位；不承诺旧 SSE 支持 | — |
| P1 | MCP 外改/非法 JSON/原子替换/持久化人工恢复 | spec §P1.2 | services/mcp/antigravity.rs:1012–1124；commands/antigravity.rs:368–483；AntigravityManualRecoveryBanner.tsx；测试源码 1521,1555,1581,1607,1931 | A | CAS revision、备份、锁、恢复意图、复核后解除；真实文件系统异常仍做产品验收 | — |
| P1 | 项目、插件、历史 MCP 分来源显示与同名冲突 | #225 P1 明确，spec §P1.2 R09 | discovery.rs:275–285,341–361,404–412,488–503；AntigravityResources.tsx:667–683,1272–1299；ResourceKindDialog.tsx:1020–1038,1154–1167 | C | **后端有发现，前端未渲染任何 byKind.mcps**，所有非全局 MCP 家庭对用户不可达，详见 Finding 1 | P1 |
| P1 | MCP 配置状态/启用状态/连接未知分别显示 | spec §P1.2，R09 | services/mcp/antigravity.rs:1401+；AntigravityResources.tsx:1551–1576 | A | 未取可靠连接时如实显示未知，不声称已连接 | — |
| P1 | MCP 实际宿主刷新与连接核验 | #225 P1 未勾，R09 | 同上；P1 manual checklist | G | 项目写、项目连接、即时热加载不承诺；全局配置真实宿主复查仍需证据 | 验收 |
| P1 | Plugin 发现以及 Skill、MCP、Hook 贡献归属 | spec P1.3、R10 | discovery.rs:235–309,362–367,412–419；AntigravityResources.tsx:1257–1265,1019–1023 | C | 插件与 Skill/Hook 有只读展示，MCP 贡献落入未渲染的 byKind.mcps（与 Finding 1 同一根因）；插件启停影响仅目录名，没有实际加载判断 | P2（MCP 同根因不另计修复） |
| P1 | Rules/自定义 Agent / Hook 全局项目发现只读 | spec P1.3、R10 | discovery.rs:191–234,368–440；AntigravityResources.tsx:1246–1269；一般 Hook 安装由 P2 负责 | A | 正常来源展示；Rule 覆盖与 Agent 内置/插件加载、真实作用域未证不扩写 | — |
| P1 | Plugin/Rules/Agent 写、启停及卸载 | spec P1.3、证据矩阵 R10，#225 核定范围 | commands/plugin.rs 专门拒绝 Antigravity 通用写；AntigravityResources.tsx:1246–1269,1019–1023 | H | P1 核心交付只读扩展资源，写须另获证据；非本 PR 必修，不计缺失 | 后续 |
| P1 | 保存预设含作用域/旧预设补 scope/预览 | spec §P1.1(5)，P1 计划 224 | commands/preset.rs:53–107,133,239–264；PresetEditDialog.tsx:244,413+；services/resource/antigravity/preset.rs:24–54,1075–1084；services/preset/mod.rs:112–113,259–260 | A | 有 scope 持久化和专属预览，旧条目无 scope 不静默猜 | — |
| P1 | 预设应用恢复、混合 Skill/MCP、失败与中断回滚 | spec §P1.1(5)，R07 | resource/antigravity/preset.rs:1088–1122,1188–1382,1562+,1840+,2338+,3164–3179,3961+,4694–4708；services/preset/mod.rs:326–327；lib.rs:1647 | B | 生产入口要求预览 revision，异常有步骤日志与 startup recovery；真实宿主跨端回滚另验，不以源码代实际恢复 | — |
| P1 | 独占预设对不可控来源报告例外 | spec §P1.1(5) | preset.rs:985–1072；PresetPreviewDialog.tsx、ApplyConfirmDialog.tsx | C | 预览只来自 plan.skills/mcp/disable_skills，未列未接管外部/项目等不可控来源的独占例外；实际写入仍保持受管边界、并非删外部数据 | P2 |
| P1 | 工具停用/重启用、恢复相同 scope | user 任务书、P1 计划 | services/tool_settings.rs:173–235；actions.rs:3429,3476,3718,3796；lib.rs:1647；测试源码 preset.rs:5038 | B | 真正独立 toggle 引擎，失败保留状态；不替代关闭官方宿主的外部资源 | — |

## 统计（逐行，去重规则）

按独立可判定用户动作或工程能力计一行，实际宿主结果仅另列验收项（G），不把同一个 UI 缺陷多次计入修复工作量。总 P0=8, P1=29（合计 37）。H 明确不在本次交付分母。A 严格完成率按 A/(总-H)，包含条件实现率按 (A+B)/(总-H)。F 明确边界计入可见需求总量，不按实现成功。实际功能发布验收仍需真机；本表不是整个 PR 进度。

| 模块 | 总计 | A | B | C | D | E | F | G | H | 严格 A | 含条件 A+B |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| P0 | 8 | 3 | 2 | 1 | 0 | 0 | 0 | 2 | 0 | 37.50% | 62.50% |
| P1 | 29 | 11 | 7 | 7 | 0 | 0 | 1 | 2 | 1 | 39.29% (11/28) | 64.29% (18/28) |
| 合计 | 37 | 14 | 9 | 8 | 0 | 0 | 1 | 4 | 1 | 38.89% (14/36) | 63.89% (23/36) |

8 个部分实现条目需要补齐，归为 7 个主要整改根因（MCP 分来源缺口与 Plugin MCP 贡献同根）；其中一项影响 P1 已明确交付的核心资源功能。G 四项主要为运行态证据，不能计为开发缺陷。F 一项明确不开放，H 一项后续；没有 D/E 的数值不等于所有子功能存在：缺失子步骤已计入有部分实现的用户操作（C），不重复拆出 E。#234 所述旧工具迁移/按操作对象扩展另属阶段 3/4，本范围不给分、不假装已经实现或应在当前 PR 实现。

## Finding 1 · P1 阻塞产品缺口：项目/插件/历史 MCP 来源不可达（含重名冲突）

- **需求与现状**：#225 P1 写明“区分项目、插件、历史来源”；spec §P1.2 只要求全局可写、其他来源只读。但后端实际发现三种非全局来源，前端没有任何渲染路径，因此现有用户操作无法完成区分。
- **调用链**：按工具资源页 `src/components/resources/ResourceByToolView.tsx:372–375` → `AntigravityResources.tsx:1400–1413` 打开 external-only → 选择项目 `:1210–1243` 传已登记 projectId → `src-tauri/src/commands/antigravity.rs:156–176` → `services/resource/antigravity/mod.rs:244–245` → `discovery.rs:275–285,341–361,404–412,488–503` （项目/插件/历史 MCP 以及重名 conflict 均产生）。返回 TS `AntigravityResources.tsx:667–683` 的 byKind.mcps，但整个文件没有读取 byKind.mcps 的位置。external-only 模式 `:1280–1299` 只渲染外部 Skill 和只读扩展；readOnly 在 :681 明确排除 MCP。mcp-only 模式 :1272–1277 只渲染全局 mcpSectionJSX :1081–1207，数据来自 `commands/antigravity.rs:188–207` 的共享文件，按类型资源页 `ResourceKindDialog.tsx:1020–1038,1154–1167` 亦相同。
- **确定触发条件**：用户正常选择存在项目配置的项目或已发现插件 MCP/历史 MCP；后端已返回相应 Source，界面仍无其行。全局和项目同名时全局面板没有 conflict 及项目来源。并非真实宿主网络、授权缺失或只在测试环境。
- **影响**：无法完成 P1 的分来源读取、不了解同名服务存在多个候选，可能误以为删了全局即所有配置消失；不等同于代码会删除项目文件。UI 不可达明确。
- **最小整改**：将已有 byKind.mcps 的非全局条目在外部来源弹窗中以分来源只读区渲染，并显示所有文件/条目 conflict、损坏状态；全局可编辑仍走现有独立 API，只做展示，不扩大任何写入口；不知道实际生效顺序仍标未知。保留项目 ID 防串和请求序号。另修正 compact-card 的外部来源计数。
- **回归验收**：单独选 A/B 项目可见其独有和同名 MCP，A 的迟到响应不覆盖 B；插件和历史行可识别，均无编辑或启停；全局同名可编辑、其他来源完全不修改；损坏/非法来源可见但不可写。源码已有 `tests/antigravityResources.test.tsx:428–443` 只验 projectId 调用，`:155–164` 验 Skill conflict 和 Rule，只“查到”未验项目 MCP 行；应补产品入口显示断言，而非仅补后端 discovery 测试。

## 次级 P2 不一致清单

1. **独立安装有，独立版本展示无**（P0 C）。`src-tauri/src/adapter/antigravity.rs:857–869` 的 DTO 只有 app/cli bool；`src-tauri/src/commands/settings.rs:245–281` 与 `src/pages/settings.tsx:1071–1093` 传递/展示 bool，`src/components/resources/AntigravityResources.tsx:1315–1325` 相同。CLI 版本只在其他路径已有安全查询；App 管理页并无版本值。建议在现有数据结构分别补充只读可信版本或未知，不将安装等同于可控、也不运行未验证程序。验收双安装、单安装、不同版本、版本缺失分别显示。
2. **Skill 元数据丢失/普通目录误报**（P1 C）。`discovery.rs:63–105` 非隐藏普通目录即使缺 SKILL.md 仍 push skill；:108–109 丢掉 description，:462 初始化 None，:472–475 注释声称处理描述但实际只填名字，:949–961 UI 只画名称/路径。现有 `tests` :655 跳过普通文件/DS_Store 不等于普通子目录判定。应正常 Skill 要求有效 SKILL.md，断链/不可读项作为独立诊断，实际传递描述。保留包写入验证；不将此误报夸成写坏数据。
3. **同名不同内容被 UI 认作已入库**（P1 C）。`discovery.rs:488–503` 仅原生扫描结果内标 conflict；`mod.rs:289–294` 仓库来源之后 append，不重算；`AntigravityResources.tsx:669–677,938,1024–1037` 以字符串 name 判已入库并隐藏导入按钮，而 `actions.rs:423–431` 本来有整包 digest 对比及拒绝覆盖逻辑。现有测试 :838–909 明确假设同名即已在库，不能判定内容相同。建议使用实体键/整包内容证据区分已入库、同名冲突、不同加载来源；给用户导入现有冲突处理入口，不自动覆盖。两个同名同包与同名异包应分别显示真实状态。
4. **skills.json 与内置来源解释未接通**（P1 C）。证据矩阵 R06 明确只做说明/诊断，当前 discovery.rs:312–440 不枚举清单；Source DTO 也无排除状态，因此用户难以区分目录可见与实际可用。新增只读清单信息，不自动改清单、不替宿主猜赢家；内置技能若无官方发现合同，显示未知/不支持而非假枚举。验收全局/项目清单分别展示、当前项目改变解释变化、未知优先级不误报。
5. **撤销分配不提示还可能由其他来源加载**（P1 C）。`actions.rs:668–694` 返回通用 synced；`AntigravityResources.tsx:474–524` / `AntigravityMatrixScopeDialog.tsx:60–76` toast 通用成功，对现存外部同名来源没有特定反馈。按 spec §P1.1(4) 应提示“已解除兔维斯分配，仍发现其他来源/实际加载待核实”，不能宣称完全禁用；用户手工源原样保留。
6. **独占预设例外未列**（P1 C）。`preset.rs:985–1072` 只构造 plan 的 skill/mcp/disable_skills 变更和受影响宿主，无外部/项目/兼容/插件等不可管理来源列表；`PresetPreviewDialog.tsx` / `ApplyConfirmDialog.tsx` 没有对应字段。应在预览追加只读例外，明确预设只改变受管范围；不是要扩大删除或隔离权限。验收保留外部文件/不修改配置并在确认前呈现不可控来源。

## 静态可见实现的正证据与风险边界

- 文件级核心写入不是占位；正式 Tauri IPC 已在 `lib.rs:1238–1247` 与预设入口注册，受管 Skill 真正通过 Actions、部署记录与包摘要执行；明确只开放 Mac/Windows Skill 写，不将其它平台受管复制算完成。
- MCP 真正使用独立全局文件，既有原子修改、维护恢复意图、版本冲突、字段保留与脱敏合同；不需要为了展示项目来源再写一套编辑流程。
- 预设保存、切换、恢复均有独立 engine 和严格预览 revision，真实持久化步骤与启动 recovery；不据此声称所有崩溃路径真实设备通过。源码覆盖包括 preset.rs:4843（切换还原）、4915（中途失败全回滚）、5077（外改保留）、5321（未完成恢复）；MCP 具体断言见 antigravity.rs:1521、1581、1607、1626、1688、1931；前端验已上面列出。
- 旧 IDE/Gemini CLI 共存与宿主热加载仍是运行证据，不应补虚假自动化结论，也无需仅凭 P0/P1 状态猜测 P4 写门禁。
- 上述发现没有确认导致 P0 级实际数据丢失/越权。P1 来源显示是产品不可达，不涉及远程操作安全机制。整改优先集中修复 Finding 1，次级六个用户体验/合同信息项可一批完成；专业工程量偏小至中等（7 个主题），宿主实际验证独立，不做现阶段试验。



---

# PR #231 独立只读审核：P2 会话监控 + P3 用量
远端固定 HEAD `465bac087b301a6750c10ef3208f6e6f4b5f3dcd`，main `2495f52ec031fe815a16dac593a411f970be824d`，merge-base `a0ceb08e692efd21d46c17cf92b20e8cc94103f5`。本报告以精确源码为准；没有执行任何应用、CLI、测试或构建，也未修改 checkout/仓库。#225 与 #234 正文及评论均读取，二者无评论；#234 的跨工具确认扩展不计入 P2/P3 分母。依据最高总纲一期只读 + spec 2026-12-15 P2.0–2.3、P3.1–3.5、P2 计划与功能证据矩阵；12-19 用户对 App 正常结束亮绿的裁决优先于旧 P2 计划要求所有同形 IDLE 标未知。

## 1. 结论
大部分生产入口已经接通，P2 不只是测试引擎：适配器注册、发现、代际、root 聚合、状态及桌面通知和信号设置路径均存在。P3 的双根正式账本、费用及速度读路径和官方 CLI 额度也均存在。严格从源码不能给真实平台误报率/真实压缩或账号对账结论。没有确认的 P0 严重问题。明确应修的 P2 主要在“无法复查时仍无限相信工作旧证据”与同轮原生待办查询预算耗尽时的状态可见性；P3 的配额旧失败时间标签、速度真实流式缺口也需要区分。以下 P2/P3 分母按用户功能能力拆为两组，测试条件作为佐证不重复计数，A 表示正常产品路径在静态代码可达而非真机通过。G 专门用于同一功能尚无法凭素材断定真实宿主语义，B 指明确有条件开放。逐项 A–H 独占。

## 2. P2 — 会话、三色灯、通知（20 条）
下列路径以 repo 根为准，简写 M=src-tauri/src/monitor/antigravity，Adapter=src-tauri/src/adapter/antigravity.rs，Hooks=src-tauri/src/monitor/hooks.rs。

| ID | 功能/需求 | 真实源码/入口 | 状态 | 缺口及优先级 |
|---|---|---|:---:|---|
| S01 | App/CLI 独立进程分卡，工具族统一识别 | src-tauri/src/adapter/mod.rs:1253,1268；Adapter:747–777,797–803；M/discovery.rs:647–675 | A | 卡 ID 含 form/gen/PID/root；不把标题当身份 |
| S02 | 同目录不同会话/多窗不碰撞，精确视图代表 | M/discovery.rs:551–597,658–684；Adapter:534–586,747–751 | B | 同秒多宿主、无明确视图时保持仅确定归属，不能承诺歧义窗均出卡；不是写入资格 |
| S03 | 活宿主及已结束会话留板、24h 边界 | M/discovery.rs:411–435,453–454,647–684；Adapter:427–454 | A | 24h/退出条件明确，不是按短 TTL 淘汰；准确时间边界真机另验 |
| S04 | 父子按根 ID 聚合、缺父不猜、子先停不结束主任务 | M/discovery.rs:514–548,685–744；Adapter:686–728 | A | 不用子任务 Stop 作主任务结束证据 |
| S05 | 并行子任务活跃计数及 pending 优先 | M/status.rs:224–285,307–322；Adapter:686–728 | C | 子任务本地库探测每卡仅前 16，其他只靠已有信号；若第 17 个子任务独有待办，存在漏红风险，见 P2-02 |
| S06 | 安装生命周期 Hook（明确观察模式，保留外部配置） | Hooks:1259–1394,2858–2870；src-tauri/src/commands/settings.rs:418–498；src-tauri/src/lib.rs:1273 | A | 默认观察安装与审批专项分开；安装不等同确认宿主响应 |
| S07 | Hook 幂等、卸载不删用户项 | Hooks:947–973,1269–1394,1395–1454；commands/settings.rs:503–575；lib.rs:1274 | A | 配置 CAS 及自有匹配，用户原处理器保留 |
| S08 | Hook 提取最小事件；不以正文/参数决定权限 | src-tauri/src/monitor/hook_listener.rs 与 bin/tuvis-hook-listener.rs；Adapter:461,564–584 | A | 写结构化观察，预审批专项按独立范围；不宣称实际宿主每事件均有输出 |
| S09 | CLI statusLine 读取、空 ID 不建卡、缺 task_count 不填零 | M/statusline.rs:143–247；Adapter:471–562；M/status.rs:307–322 | A | 主 idle 子 running 保持黄 |
| S10 | statusLine 安全共存/安装修复与卸载 | M/statusline.rs:116–143,593–778,869；commands/settings.rs:441–575 | B | 用户自定义状态行不覆盖；平台路径不符合条件拒绝、降级 Hook/摘要 |
| S11 | 信号健康 Hook/statusLine 分项 UI | commands/settings.rs:332–410,541–575；src/components/settings/SignalHealthSection.tsx:26,122；lib.rs:1273–1274 | A | 实际注册，不是独立模拟视图 |
| S12 | 运行、PostInvocation 非完成，状态不依赖 Token 账本 | M/status.rs:325–388；Adapter:638–684 | A | 黄灯判态读取正式/观察信号，无 usage 依赖 |
| S13 | 审批、问答、计划待审对象红灯，已解决后纠正 | M/current.rs:393–451；M/status.rs:188–285 | B | CLI 有确认标志和 reviewing/plan、正式结构化未决；无标志不臆测类型。App/旧 CLI 未暴露待办时不能保证全覆盖 |
| S14 | 正常完成/续跑/取消/错误/额度耗尽分别黄绿红 | M/status.rs:73–96,287–304,367–448 | A | 具体原生字段进入相应原因，未知终止保守标识 |
| S15 | 长静默复查，失去证据且复查失败为未知 | M/status.rs:332–355,367–384；M/current.rs:298–322；M/summary.rs:150–157 | C | 仅写 recheck reason 后仍返回确定性 Processing，无法区分复查失败，P2-01 |
| S16 | 重启恢复、旧回合/代际丢弃、进程退出不复活 | Adapter:383–405,644–684；M/discovery.rs:447–512,672–718；M/status.rs:109–154 | A | 恢复需要活同 PID/代际+可靠摘要，锁暂不可用保留恢复候选 |
| S17 | 通知对象去重：连续不同红对象亦提醒 | src/hooks/useNotification.ts:463–494；Adapter:774–776 | A | 先比较 pendingObjectId，再普通 5s 去重；ID 不可用退回翻色 |
| S18 | 确定完成通知防抖、状态未知不报完成，聚焦不清正式待办 | src/hooks/useNotification.ts:201–202,368–388,421–494；src/components/sessions/SessionCard.tsx:154,220–233 | A | 绿稳与不确定性入口已有；实际平台通知延迟未测 |
| S19 | 扫描空进程早退、24h 文件证据和轻量缓存、摘要 SQL 查询 | Adapter:427–454,479–519,592–635；M/summary.rs:160–237；M/current.rs:143–190,393–451 | A | 活宿主读取限定范围，monitor 扫描不截断计量历史；性能压力实际数值未知，P2-03 |
| S20 | Mac/Windows 真实审批、长静默、重启与通知延迟/误红漏红对照 | P2 计划 Tasks 5/8；M/status.rs:464ff；P2 真机清单 | G | 测试源码包含回放，不能替代真实宿主状态和实测误报率；不同版本会暴露不同对象 |

### P2 具体发现
- **P2-01（P2，确定）**：长期静默、正式 DB 暂不可读时确定黄不退未知。生产 Adapter:594–635 每拍读 digest、current step，M/current.rs:298–322 对锁失败返回 None；M/summary.rs:150–157 同样把不可读折成空数组。Adapter:638–684 交给纯函数，M/status.rs:332–355、367–384 根据旧 working 或旧 Hook 只改变 reason 为 silent_tool_recheck_needed，仍返回 status_uncertain=false 的 Processing。P2.2 明示复查无结果保留未知，P2.3 长静默无活动证据且复查失败应显示未知。影响：真实完成后信号丢失或短暂 DB 不可读，用户可能一直见运行黄灯；没有据此宣告完成，故不升 P1。整改：区分 authoritative read fresh/absent/unavailable，保留可靠长任务活动，只有无法确认的失证分支退未知；测试旧 working+活动仍在、旧 working+锁失败/状态源矛盾、恢复读取三组，不放宽写门，不设静默为红绿的固定阈值。
- **P2-02（P2，条件触发静态缺口）**：Adapter:693–699 对每张卡仅前 16 子任务读取原生步骤；M/current.rs:409–431 最近 16 步查询，过预算/单步 metadata>64 KiB 的无法解析可能直接得 None。M/status.rs:280–285 需要已取得未决 Step 才可靠红；只要 pending 由未覆盖对象暴露且其他观察信号不足，就有漏报路径。不是要求无界扫描：以待核未决对象为优先、有界分页延续，区分“预算未覆盖”和“已查无待办”；验证超过 16 子任务、主仍执行而子唯一待办、后续步 metadata 缺失/库占用场景。真实宿主是否出现这种形态仍需运行态证据，不能当 P1。
- **P2-03（P2，性能风险，不算明确功能失败）**：虽 M/summary.rs:186–221 仅取 24h 行及已知根，225–237 实际迭代所有命中行，没有单拍行数/总 I/O 上限。Adapter:479–519、594–635 每活卡定向读取，也没有全局工作预算。旧历史无正文全扫问题已解决，但 24h 内大量会话仍需压力证据；避免直接缩小历史窗。建议衡量多万近期摘要、长待办、DB 锁时的扫描/通知延迟，必要时分批并优先已知活根，不能因预算延迟而假转绿。

## 3. P3 — 双端计量、费用、速度、额度（23 条）
简写 U=src-tauri/src/services/usage，T=src-tauri/src/services/tps，M=src-tauri/src/monitor/antigravity，DAO=src-tauri/src/database/dao/antigravity_usage.rs。
| ID | 功能/需求 | 真实源码/入口 | 状态 | 缺口及优先级 |
|---|---|---|:---:|---|
| U01 | 两端独立正式数据根采集，不依赖活卡，历史完整 | U/collectors/mod.rs:39–42；U/collectors/antigravity.rs:67–85 | A | 两物理根分别注册，摘要只辅助，非测试专用 |
| U02 | 官方调用身份防重、父子副本 | M/transcript.rs:586–617,672–732；DAO:74–129 | A | 已证稳定 ID 优先；执行端不作去重键 |
| U03 | 缺稳定 ID 的真实压缩、同秒独立同值重试归属 | M/transcript.rs:672–732；U/collectors/antigravity.rs:548–605,687–719（测试源码） | G | 序号法并非原生稳定 ID；相同秒/内容且上游删改的实际行为需证据，不宣称全覆盖 |
| U04 | 不能分端的唯一调用归未归属，不重复合计 | U/collectors/antigravity.rs:255–288；M/transcript.rs:735–748；DAO:141–179 | A | 同轮双根无执行端归 unknown；外部晚到副本不夺原端规则已明确，P3-03 |
| U05 | 迟到明确归属纠偏、原端扣除与新端写入原子 | DAO:141–224,227ff；U/ledger.rs:192ff；schema.rs:918,1549 | A | 老实验行无账本维度时只补身份，不猜抵扣 |
| U06 | 日/小时按原调用时间、项目/模型/供应商/端 | U/collectors/antigravity.rs:147–215；U/query.rs:215–263 | A | 查询与实际账本绑定，不靠当前活卡 |
| U07 | 输入/缓存读/写/输出四桶；缺值保留未知 | M/transcript.rs:577–662；U/collectors/antigravity.rs:158–169；DAO:95–120；U/query.rs:215–263 | A | 计量已证 input=fresh 口径，拒绝冲突值；明细保留 Option |
| U08 | 思考和正文分项，不重复加入输出 | M/transcript.rs:629–644；U/collectors/antigravity.rs:158–165；DAO:76–86,95–120,141–174 | C | 二审调整：首次分项缺失、同调用迟到的正式分项未补入账本；总量/费用未受影响，P2。详见交叉复核。 |
| U09 | 游标版本、半行、截短/换代、批同步、防重复重采 | U/collectors/antigravity.rs:37–53,85–129,218–225；U/ledger.rs:192ff | A | 同事务账本与游标，缓存纠偏再用持久防重键 |
| U10 | 真实失败重试、取消、累计与压缩总量守恒 | M/transcript.rs:586–588,637–644；U/collectors/antigravity.rs:371–449,548–605（测试源码） | G | 正式只收完成模型步骤，取消时供应商若记录非完成状态是否有真实消耗待核，不把合成场景当真机 |
| U11 | App/CLI/未归属/全部筛选、趋势、分布、明细 | U/model.rs:358–393；U/query.rs:1192–1243；src/lib/usage/format.ts:124–126；useRecordsFilters.ts:38–40 | A | 正式 source IDs 贯通；非过滤活卡 |
| U12 | API 等价费用按原费率、未知价格留空 | U/v2/cost_query.rs；U/collectors/antigravity.rs:433–446（对账断言） | A | 本地上游正式 UI 共用；未定价不造价 |
| U13 | 模型显示名按渠道合并，明细原 ID/价格身份不变 | U/v2/cost_query.rs；src/components/usage/UsageDashboardBody.tsx:258–267；U/collectors/antigravity.rs:193–197 | A | 共用费用/显示名路径；display rename 不改 ledger 原始模型键 |
| U14 | 读取生成速率/完整请求吞吐，口径区分 | T/collector.rs:137–138；T/sources/antigravity.rs:291–329,370–418；T/sources/antigravity/timing.rs | B | 需匹配真实 native timing 或有依据的请求时间，缺可信字段留空 |
| U15 | TTFT 仅真实首 Token；无效时间、突发落盘排除 | T/sources/antigravity.rs:309–329,355–398,415–418；T/sources/antigravity/timing.rs | B | 字段未暴露或冲突不出数据，真机逻辑仍需对账 |
| U16 | 实时流式增量 TPS（非请求/生成均速） | T/sources/antigravity.rs:270–325（仅 completed 模型步骤 parser）及 M/transcript.rs:586–588 | F | 当前官方可信只确认已完成调用和 native timing；无可靠连续生成计数。不能用文本增长或文件 mtime 假造，非交付阻塞 |
| U17 | 速度采集独立游标、原始调用/账本归属对齐 | T/sources/antigravity.rs:167–269,322–369；T/store.rs:100–113；DAO:57–65 | A | 独立速度游标、不加账本消耗，原始调用归属联动 |
| U18 | 官方 CLI 订阅额度手动刷新，固定版本/签名/只读参数 | src-tauri/src/lib.rs:1268 → commands/antigravity.rs:82–84 → services/antigravity_quota.rs:119–160,239–268,361,838–851 | B | 1.5.22+、支持平台签名核验/官方 CLI 已安装；不是 App 额度也不是推理 |
| U19 | 额度分模型共享池/剩余/重置时间，不进账本 | services/antigravity_quota.rs:52–117；src/components/usage/AntigravityQuota.tsx:45–75；UsageDashboardBody.tsx:269–279 | A | 固定 group/bucket 展示，不合并余额；local time |
| U20 | 无命令/登录/权限/异常降级、并发合并、不复用未知账号结果 | services/antigravity_quota.rs:429–431,838–875；AntigravityQuota.tsx:17–29,42–84 | A | 后端单飞无缓存，前端发起刷新清空旧数字，不读取/回传原账号响应 |
| U21 | 额度刷新失败的清晰提示与时间归属 | AntigravityQuota.tsx:17–29,42–44,80–84 | C | 清旧值却未清上次 updatedAt，切账号失败仍显示旧更新时间未标过期，P3-01 |
| U22 | 只装 App 时不出现可误解的 CLI 额度 | UsageDashboardBody.tsx:269；AntigravityQuota.tsx:32–39；services/antigravity_quota.rs:239–249 | A | 一律标 CLI 账号，点击才能确认是否缺命令；不显示虚构数字。若希望仅 CLI 安装才显示，属可选 P3 改进，不是规格明确要求隐藏控件 |
| U23 | 真实账号、原生请求时间及分项使用范围对账 | P3/P4a 真机清单 U01–U04；T/sources/antigravity/timing.rs；services/antigravity_quota.rs | G | 账号切换、真实请求/重试/归属语义仍不凭静态签真实通过 |

### P3 具体发现
- **P3-01（P2，确定）**：UsageDashboardBody.tsx:269 → AntigravityQuota.tsx:17–29。刷新首先 setQuota(undefined)、setError(undefined)，但 updatedAt 保留；失败只 setError。模板 42–44 和 80–84 同时显示错误和无账号身份的新旧时间。用户会看到“已更新”实为上次其他账号时间（尤其先成功后切账号再失败）。不显示旧余额，非越权。整改：成功时间与 snapshot 原子存放、任何刷新中/失败隐藏旧时间，或单独明确“上次成功（账号未知、已过期）”。验收：首次失败、成功后退出账号/换账号/再次失败、再成功，未显示错误所属数据或误标新时间。
- **P3-02（P2，较低置信风险）**：U/collectors/antigravity.rs:78–82 每次读取整张历史摘要，而非仅有新记录所需会话；74–85 枚举全部主日志所以大规模历史目录可能重复做昂贵元扫描。区别 P2 看板的 24h 边界，P3 历史不能截断。建议量化大量历史时重复刷新耗时，然后按改变的日志/相关 ID 读取元信息，保留原游标和日账。
- **P3-03（G，待宿主语义，不能叫计量 bug）**：M/transcript.rs:735–748、reconcile:255–288 明确同轮首次双根无证为 unknown，而旧弱副本不改先前的端。证据矩阵 U01/U02 明确认可该策略。若两端本来就共用同调用，扫描时序/迁移让一端先入账但并无原执行端证据，会出现归属依赖首次发现时间，而非真实执行端；总数仍防重。应取真实双端跨迁、迟到副本、同步与重采样本核对归属。不要未经证据修改迁移/归属账本策略。
- **流式速度**：已完成请求统计与原生生成均速/TTFT 不是实时 streaming；未找到可信原始流式增量源，故 F 而非假称“已实现”或要求合成速度。若后续官方开放字段，再复用现 TPS 接口。
- 未发现已证 P0/P1 账本损坏或核心 UI 入口未接通。以上报告不包含对 R7/R7.1 本地未推送源码的证据判断。

## 4. 交付建议
先 P2-01 状态可观测性与 P2-02 有界待办扫描收口，再 P3-01 额度时间归属，随后才考虑 P2/P3 扫描优化（实际性能基线）。不要为已接通的 P2/P3 重写子系统或改动许可。真机验收独列：两端同目录并发、子任务待办、不同原生对象提醒、Hook 自定义及失败、长静默、App 真实计划审核与普通完成、强退重启；计量逐桶/逐日/价格守恒、无稳定 ID 压缩和真实重试、原始首 Token/请求生成时段、CLI 账号与无权/未登录降级。各用例只在用户后续授权实测时实施；本报告无实测结论。


---

# PR #231 P4a、D21 独立静态审计
基线：远端 `465bac087b301a6750c10ef3208f6e6f4b5f3dcd`；merge-base `a0ceb08e692efd21d46c17cf92b20e8cc94103f5`；目标 main `2495f52ec031fe815a16dac593a411f970be824d`。只读源码、测试源码、现存设计；未运行任何测试、构建、产品或实际外部业务。#225、#234 的正文均已从 GitHub 连接器读取，均无评论。功能证据矩阵和报告只用于定位需求与已声明边界，不作为本轮实施证明。以下行号均属于上述 PR head。

## 裁决与统计
分母为本子域可区分的 26 个产品行为，而不是计划勾选或每条技术断言；P4a 与 D21 独立，其他 P4b/c、资源、状态统计不重复。A = 正常代码路径已接通（不代表真机实测）；B = 代码路径存在但显式准入/操作系统条件；C = 已实现部分，有实质代码缺口；D = 框架未接入；E = 尚未实现；F = 官方能力未达已批准支持边界；G = 仅运行证据待核；H = 独立后续。官方“未找到可核验接口”不等同证明接口绝对不存在。

| 域 | 总数 | A | B | C | D | E | F | G | H | 严格 A | A+B |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| P4a | 15 | 6 | 3 | 4 | 0 | 0 | 1 | 1 | 0 | 40% | 60% |
| D21 | 11 | 6 | 2 | 1 | 0 | 0 | 0 | 2 | 0 | 54.5% | 72.7% |
| 合计 | 26 | 12 | 5 | 5 | 0 | 0 | 1 | 3 | 0 | 46.2% | 65.4% |

真正代码待改 = 5 个 C 行（其中 D21-09 为有条件格式风险，优先先验证其真实首句格式；如果不纳入 P1/P2 纠偏，至少 P4a 4 点）。3 个 G 是正常链执行结果待真实平台验证，不要求另行开发。B 项不表示可无条件启用。#234 阶段 3/4 不计入本子域。没有把 R7/R7.1 未推送成果计为已完成；其公共送达/扩展另由总审计负责。

## 分模块功能清单

缩写：R = src-tauri/src/remote/antigravity.rs；RC = src-tauri/src/remote/content/antigravity.rs；M = src/mobile/AntigravityDetail.tsx；H = src-tauri/src/services/antigravity_remote.rs；D = src-tauri/src/remote/antigravity_create.rs；API = src-tauri/src/remote/api.rs；T = src-tauri/src/remote/antigravity_terminal.rs。主路径证据不是单个辅助函数。

| ID | 大模块 | 功能点 | 需求来源 | 云端代码位置 | 状态 | 功能缺口及优先级 |
|---|---|---|---|---|---|---|
| P4a-01 | P4a | 手机看板进入 App/CLI 活动正文详情、不同形态分流 | #225 P4a；P4 Task07 | src/mobile/SessionDetail.tsx:645；API:3234–3236；R:1045–1107 | A | 前端正常入口、后端明确分流；具体实机仍待 |
| P4a-02 | P4a | CLI 正文和工具摘要可独立于写权限/共享服务，独立记录见证仅读 | P4 Task07；R6 T07/T08；#225 连接未核实 | R:129–176,795–894,927–950；RC:43–97 | B | 有可信窗口帧或独立记录、无歧义时可读；缺真实合法原窗时只摘要，不应自动扩大写能力 |
| P4a-03 | P4a | App 原实例正文、进程换代及读取过程中重验 | spec 2026-12-15 §P4a；P4 Task07 | R:436–442,486–574,895–905；H:95–121；src-tauri/src/remote/mod.rs:1783–1786 | C | P1-01：App 活体检查回调未消费，缓存可继续提供旧实例内容。主机级外跳放宽不能等同正文放宽 |
| P4a-04 | P4a | 正文角色、真实用户文本、隐藏思考、未完成步、文件路径摘要 | P4 Task07；R6 T09 | RC:21–95,256–335；src-tauri/src/monitor/antigravity/transcript.rs:266–331 | A | 过滤和统一用户正文投影存在，未证明全部版本格式兼容 |
| P4a-05 | P4a | 历史阅读分页与 200→1000 上限 | P4 Task07/Task09 | RC:347–375；M:1234–1243；src/mobile/ArchiveDetail.tsx:227–267,646–652 | A | 已实施有界读取+页宽扩展；8MiB 尾窗及最多1000条是明示边界 |
| P4a-06 | P4a | 消息更新/原生 ID 去重、实时增量替换未完成片段 | spec §P4a 手机详情 | RC:278–335,364–375；M:434,462–466,512,645；src/mobile/message-fold.ts（stableMessageKeys） | C | P2：仅显示完整步，10秒重拉整个尾页，无未完成流片段实时替换；独立记录的完整步更新实际可用，非真正流式。若原生仅落完成步，不伪造实时 |
| P4a-07 | P4a | 文件列表与独立200/500/1000回溯、公开产物投影 | P4 Task07；D22 | R:1024–1037；API:2276；RC:382–400；M:288–290,685–759 | A | 文件元数据呈现完整连接，数据只来自已核定根/有界消息 |
| P4a-08 | P4a | CLI 文件预览与正文阅读准入一致 | P4 Task07；CLI live send §只读独立验收 | R:436–442,667–769 对照 849–893 | C | P1-02：独立记录无帧可读正文及文件清单，但 preview 始终要求本窗帧；已展示的文件点击必拒绝 |
| P4a-09 | P4a | App 文件/图片等预览走现有正文根和安全文件 API | P4 Task07；D22 | API:2739；R:650–774,1110–1157；M:350–364,819–821 | B | 附件/图片实际模态与 D22 限制；依赖原实例正常准入；本项不重复统计 P1-01 |
| P4a-10 | P4a | 两端历史正文、最新一代、复活失效、旧无 PID 兼容 | P4 Task09；spec §P4a补充 | R:331–428,577–647；src/mobile/ArchiveDetail.tsx:205–267,743–862 | A | 归档无写、文件链接和外跳；前后强制快照核对及版本核对；不把归档当活卡 |
| P4a-11 | P4a | 设备、主机、候选范围、防晚到；明确失权后清内容、断线恢复 | P4 Task07，R6 T08 | R:447–475,555–574,1045–1107；M:374–397,448–487,543–615,726–740,992–994 | C | P1-03：文件端明确会话不可读后旧正文仍呈现，需统一失权状态；网络临时失败本来可保留此前已核实正文 |
| P4a-12 | P4a | App 官方入口设置、持久、合法 URL 提取、显式点击、新代级缓存 | R6 T02/T08（新主机级策略优先于旧 PID 绑定文案）；#225 | H:27–93,143–177,217–265；src-tauri/src/remote/antigravity_control/mod.rs:429–475；M:829–991；tests/settings/antigravityRemoteSettings.test.tsx:22–98 | A | 明确主机级入口，不能声称会话直达；无自动登录或发送；实际官方账号/隧道落点待 G |
| P4a-13 | P4a | App 历史/官方页面没有回复、操控权限借道 | R6 目标 App仅只读；#234 范围声明；P4 Task09 | R:631–634,943–949；M:1054–1109,1274；API:24761–24769 等旧写口拒绝；src-tauri/src/remote/server/tests/antigravity_readonly.rs | B | App 只读、用户手动 Google 交接。旧 P4b App 回复设计已被当前 R6 收窄，不计入本项开发缺口 |
| P4a-14 | P4a | CLI 官方会话级直达 | P4 Task08；spec §官方交接 | H:1031–1094；R:1015–1023；M:899,1528–1535 | F | OFFICIAL_CLI 静态 None、前端只有 App 入口；缺可核验程序化隧道原窗口绑定，不是“已实现直达”。产品路径只能提示用户在原终端使用官方入口。不得借 App 链接或任意地址补齐；若必须交付，另获官方可靠证据再设计 |
| P4a-15 | P4a | App真实官方浏览器 A/B落点、关闭隧道/登录账号及退出后交接 | P4 Task08/R6 T08 | H:143–162；M:902–984 | G | URL 只证明格式和当前已配对主机选择，不能静态确认官方网页实际落点。非本轮代码 bug |

| ID | 大模块 | 功能点 | 需求来源 | 云端代码位置 | 状态 | 功能缺口及优先级 |
|---|---|---|---|---|---|---|
| D21-01 | D21 | 手机选工具/项目目录/显示首句和目标主机确认 | MASTER-PLAN D21；#225 Task09 | src/mobile/CreateSessionSheet.tsx:38–41,426–478,1336–1339；src/mobile/api.ts:4058；src-tauri/src/remote/server.rs:2314 | A | 新建入口真实存在，标签明确 CLI |
| D21-02 | D21 | 只运行本机核验官方 CLI 1.5.32+，本地目录与固定参数 | D21；spec §P4a补充 | API:24867–24938；src-tauri/src/services/antigravity_quota.rs:818–836；D:56–71,302–305 | A | 允许版本、签名及程序 pin、最终复查，首句独立 argv；不接受旧会话参数 |
| D21-03 | D21 | 目录限制和文件系统实体核验、主机/配对/工具准入 | D21 | API:24919–24999；D:252–305,328–331；src-tauri/src/inject/create_path.rs | A | Win实体路径、Mac准备目录，执行前再查；不等于真实系统验证 |
| D21-04 | D21 | Windows 独立控制台启动 | D21 Windows先实施 | D:81–95；src/mobile/CreateSessionSheet.tsx:440–449 | B | 真实生产实现，受操作系统、安装及信任约束；不宣称 Windows 实际起窗已证 |
| D21-05 | D21 | macOS Terminal 同一 Tuvis 交接并 exec | D21 macOS分端验证 | T:15–22,61–127,129–162；src-tauri/src/main.rs:61 | B | 真实生产路径，Terminal授权/程序指认及本机实际交接待验 |
| D21-06 | D21 | 原请求唯一登记、重复提交及丢回执幂等 | D21 Task09 | API:24787–24833,25013–25062,26164–26228；src/mobile/CreateSessionSheet.tsx:735–765,958–1040 | A | 重放不重新创建，坏记录不当作缺行。测试源码有反例，但未运行 |
| D21-07 | D21 | 启动后进程代际、新根、观察器标记、正式首句成功联立；仅启动不算成功 | D21 §P4a补充 | D:111–133,193–249,306–341,382–409 | A | 四条件的代码链存在；仅承诺可归属成功，不依赖运行退出码；首句格式缺口独列 D21-09 |
| D21-08 | D21 | 失败/超时未知结果不重投、重启只读核对及手工检查 | D21；MASTER-PLAN F2.1 | D:344–381；API:26219–26243；src/mobile/CreateSessionSheet.tsx:735–765,958–1040 | A | 有持久终态/unknown保护；不是承诺任意延迟后自动找回；明确用户需检查原窗 |
| D21-09 | D21 | 原始文本与正式用户首句一致识别（含已知官方记录信封格式） | D21 首句确证；R6 T09 公共正文投影 | D:135–187；src-tauri/src/monitor/antigravity/transcript.rs:266–299; D测试:482–519 | C | P2：另写 raw content 比较，对已知 USER_EXPLICIT 包装不兼容；若新建首句实际使用该形态会进入 unknown。实际版本首句是否包装需证，不称所有新建都失败 |
| D21-10 | D21 | 真实 Windows 起窗、登录/目录信任、首句精确一次 | D21；Task09 | D:81–95,306–341；T不适用 | G | 真实操作系统与用户确认未执行，不因缺真机判定代码缺陷 |
| D21-11 | D21 | 真实 macOS 起窗、权限/信任、首次合法根与首句；观察器环境实际继承 | D21；Task09 | T:61–162；D:306–341；src-tauri/src/monitor/hook_listener.rs:382–390 | G | 观察器未安装/信任耗时>30秒可保守未知；静态缺实机结果，不把模拟成功当真实 |

注：D21 与既有会话接管隔离还由 API:24761–24781、req.extra 约束、D:56–71 固定新建选项及 src-tauri/src/remote/server/tests/antigravity_readonly.rs:497 后面的测试代码支撑，已计 D21-02/06，不单独重复计数。

## P1/P2 代码问题与整改建议

### P1-01 App 正文读取活体约束与官方网页入口的独立策略混在了一起
- 入口：SessionDetail.tsx:645 → session-messages/guarded → API:3234–3236 → R:1045–1097 → Scope::payload:787–906 → Scope::read:555–574。
- 证据：Scope::resolve(486–518) 将 live 参数改为 `_live` 且从未调用；Binding::readable(436–442) 将 App 直接作为活体。同一前后检查只看 Cached 快照（R:496、561、563），remote/mod.rs:1783–1786 允许复用龄 ≤2s 的快照。服务 H:95–121 仍有实际进程、启动代际、形态核验，但是当前正文与 preview 均未使用它（虽然传入）。历史链 retain_archived 使用 Forced（375），两者不同。
- 触发：App 原实例退出、重启或状态发生变化但同一缓存快照仍可复用，读取前后恰好使用该旧快照。当前返回旧活卡正文而非目标失效/摘要；可能暂时错把已退出窗口当仍在场，设计明确要求核实 App 原实例与当前代际。
- 裁决：R6 Task02/08（plan:295,413）明确官方网页入口是主机级持久，不能因为 App 退出隐藏；此行为应保留。但其正文说明没有批准同时解除正文活体复核，R:517/785 注释还宣称正文保持原活体语义。
- 整改：将官方 URL 的主机级只读接口与活卡正文、预览的原实例证明完全分离；用现有活体证明及等价的前后确认统一到正文、文件路径。不可通过放宽权限解决。验收：旧缓存尚在但 App 原实例退出/换代，正文和预览当次拒绝/清理，主机级显式官方链接继续可用；新会话读到自己内容；不影响归档读取。
- 不宣称已发生真实错误或跨主机越权，这里是可由代码直接推导的产品状态错误。

### P1-02 同一 verified_record 正文与文件预览的可用规则不一致
- 入口：R:776–906 独立可信记录准入允许无窗帧读取，形成 messages + files（1029–1035）；前端 M:350–364,819–821,685–759 打开文件；API:2739 → R:1110–1141 → R:666–669。
- 触发：合法 CLI 独立记录已通过 read level、包含正式文件引用，但没有当前窗口帧。R:436–442 只在 App 或 view.is_some 时认为可读；preview 在读取授权索引之前立即拒绝。正文/文件清单可见，点击同已显示的文件失败。R4 WP2测试:149–161 明确要求无窗帧也能读正文，但仅在随后“不可信根”下断言 preview 拒绝（193–196），缺合法独立记录的预览正例。
- 预期：正文已核验的同一记录，相关正式投影路径在原有 D22 文件保护下表现一致；若产品决定这种级别只能读正文，需要在文件列表/按钮明确标记不可预览，不能用一个成功能力表示全部。
- 整改：共享同一记录准入/身份与前后复核契约；保留实际被允许的文件范围、禁止任意文件、保持安全拒绝。补同一无帧可信原根的正文+文件显示+合法预览，随后失去记录身份/发生归属变化时拒绝、无其他根数据。无真实操作依赖即可编写隔离测试。

### P1-03 文件接口明确不可读时，页面旧正文仍被当作当前正文
- 入口：M:685–759 文件追溯 → src/mobile/api.ts:740–787 对同 SID 的 read=false 或 reason != recorded 返回 unreadable:true → M:726–740 清文件和预览，pageReadable=false，accessSeq 递增。
- 触发：前端已经载入正文后，文件追溯接口确定返回当前会话不可读：M:726–740 没有清 setLoaded，M:992–994 仍据旧 meta.reason=recorded 和 capabilities.read=true 返回全部旧消息，M:1234–1271 仍逐条绘制。只有后续正常刷新才纠正。这个不同于 network degraded 临时保留行为。
- 用户影响：文件区域显示失权，正文却仍像当前有效会话，误导已失去读资格。相关旧用例 tests/mobile/AntigravityDetail.test.tsx:977–1020、1077–1130 只约束文件、预览和旧缓存，不断言旧正文立即消失。
- 整改：由统一已核验阅读状态决定正文/文件/预览是否显示，明确失权同步清理或转受限摘要，保留本机独立草稿政策和真正临时错误时的此前已核实内容。验收：成功正文→文件端 read=false→不等下一轮轮询，正文及预览失效、旧在途不恢复；网络503 正例只保留此前可信内容并标明不可继续控制。

### P2-01 实时增量呈现只有完整步骤的轮询
- RC:278–298 仅投影 completed steps；M:434 10秒刷新，462–466 重新读取当前 limit，512 替换整页；未完整消息在逻辑上不进入页面。RC:364–375 seq 为本次投影位置，不携带原生稳定消息身份；前端用内容指纹稳定 key。对长输出，用户只在完成步后看到结果。spec:267 要求按原生标识去重、流式更新替换未完成片段。当前已满足完成记录安全阅读，不满足实时片段语义。
- 先核实原生是否提供可靠增量或未完成正文；若官方只提供已完成数据，则准确改文案/能力矩阵并记官方限制，而不是合成流式。支持可靠增量时按稳定原生身份替换同片段、避免旧代响应污染。验收：长答案分段，重复/修订/断线恢复，确认不会产生重复正文、隐思或伪造实时显示。

### P2-02 D21 首句语义和共用正式正文投影不一致
- D:135–187 的 first_user_matches 读取第一条完成用户步，直接比较原 content 字符串或纯文本数组；没有调用 transcript::project_user_input（266–299），后者已经处理受证的官方 USER_EXPLICIT 完整信封并区分歧义、保留真实原文。D:248–249 要求 raw 比较成功才确认启动，execute:320–341 否则等待至 unknown。
- 条件：新会话首条若采用该已知包装格式，业务正文同一但不能确认。D:482–519 测试只含无包装文本、半行/错根等反例，未覆盖该形态。实际新建首条是否使用包裹不能本轮宣称已实测，因此不判普遍性 P1。
- 改进：先对照真实脱敏新建首句样本；在符合已核验格式时复用同一严格正文投影，保留新根、标记、进程与时间的全部既有证明，歧义一律不确认。验收纯文本/完整可信包装/用户原文标签不被误剥离/无法归属仍未知/不自动重投。

## #225 与 #234 对照
- #225 P4a（App只读、已保存官方入口、手机显式跳转）：产品入口和安全分流存在；旧版活体阅读的核验回归、两条文件/正文一致性问题需修，流式论证仍缺。CLI 正文已不需发送许可，但独立记录的文件预览不同步。CLI 官方深链不开放是明确安全限制；App 官方真实落点另验。
- #225 D21（独立新建）: Windows/macOS 均有生产源码与 guarded 入口，原接管仍隔离。首句包装一致性是唯一明确有条件的代码缺口，真实平台首次起窗/信任/观察器回执尚待。
- #234：本任务范围仅当前 Antigravity 只读与 D21，现存工具迁移和按操作对象扩展不重复计入；R7/R7.1 未推送或其他分支成果不可计为本 HEAD 完成。R6 明确 App 不因此扩权。

## 优先实施/收口
先纠正同一读取状态权威：App 正文活体与 URL 彻底分界、CLI 正文与预览统一准入、文件明确失权与正文 UI 同步，三项可共享同一状态读契约，避免逐按钮补丁；再处理可靠增量/首句格式兼容；真实平台 D21/官方外跳验证独立进行。CLI 官方深链不在未获官方证据前开启，App 简短回复以 R6 当前裁决保持只读。单就本子域，不能宣称功能全部完成；现有源码足以进入分项验收，但先修三个 P1 状态/预览问题，不能用测试勾选抵扣。没有 P0 断言；未执行任何真实业务或测试。


---

# P4b 原会话消息发送独立静态审查

**审计对象**：PR #231 HEAD `465bac087b301a6750c10ef3208f6e6f4b5f3dcd`；仅远端精确副本，不运行应用、测试、CLI、编译、真实消息，不修改仓库。需求来源：《MASTER-PLAN》§0.1、F2.1/§9、D23/D24（本工具不自动继承四 CLI 写资格）、#225 P4、#234 共用设计、12-15 spec §P4b、12-19 spec §CLI 日常交互、12-20 plan T10–15/T29、12-22 handoff C01–08、12-26 R6 T01–15/产品验收。已读两个 issue 正文，均无评论。R7 在 #234 明示尚未推送，不能算远端交付。下表只审用户所列 P4b「原会话发送」21 个互斥功能点，队列/附件/App 另模块不重复计数；每行以一种状态分类，所列行号均为上述 HEAD，目录缩写 D=`src-tauri/src/remote/antigravity_control/`，S=`src-tauri/src/services/antigravity_control/`，M=`src/mobile/antigravity/`，L=`src-tauri/src/database/dao/antigravity_control`（含 .rs 与子目录）。

|ID|功能点|需求来源|云端源码证据|状态|缺口/说明|优先级|
|---|---|---|---|---|---|---|
|S01|普通启动原窗接管|#225、12-22 C02/C04、R6 T05–07|D/dispatch.rs:2813–2974；S/peer.rs、S/evidence.rs；D/dispatch.rs:1279–1281、1421–1479|B|实际读取普通窗口身份及对端并签票，真实通道仅 Mac/Windows debug、经设备授权与同代共享归属；不是正式发布功能。普通原窗真实 G1/G2 需现场证据。|P1 发布缺口|
|S02|一次配置与之后正常启动|12-22 C02、R6 T04|src/components/settings/AntigravityRemoteSettingsCard.tsx:330–360、503–576；src/lib/api/antigravity.ts:254–267；src-tauri/src/lib.rs:1254–1256；src-tauri/src/commands/antigravity.rs:1577–1597、1648–1672、1686–1744；D/dispatch.rs:2866–2901|G|UI→Tauri 命令→受管配置/恢复→读取资格存在，后续官方真实启动是否遵守配置/发布当代有效帧静态不能判定；不可据夹具断言实际生效。|待实机|
|S03|配置前旧窗处理|12-15/12-19 spec、R6 F2、#234 T18|D/dispatch.rs:2826–2859、2866–2886；S/peer.rs；证据矩阵 AG-S02|F|不自动迁入已独立启动的旧窗口是明确官方证据不足/不支持边界；保持只读，用户自行退出并正常开窗，不算应修缺陷。Magpie 兼容实验亦未取得正式定向消费证据；S/magpie.rs 仅测试/观察辅助。|非阻塞边界|
|S04|共享服务与真实连接归属|#225、12-22 C03、R6 T05–06|D/dispatch.rs:2823–2901、2948–2973；S/peer.rs；D/dispatch.rs:1739–1772|B|实际同根、进程出生、配置安装代际及共享连接判定存在；实际双平台/版本组合、真实客户端连接效果仍需要运行证据。|P1 交付前|
|S05|手机编辑器可用条件|12-22 C06、R6 T08|src/mobile/AntigravityDetail.tsx:1111–1129、1274–1316；M/Composer.tsx:43–65、115–175、240–273、418–430、550–562|A|可信可读活动 CLI 无票仍本地编辑；发送按钮只在有效意图/票/正文等前提启用；正文不可读或归档不平移草稿。普通页面可达，无需测试特性。|无|
|S06|发送资格/权限/消费前目标复核|#225、R6 T07/T11|D/mod.rs:34–43、97–151；src-tauri/src/remote/server.rs:2352–2362；D/dispatch.rs:2232–2276、3111–3218；L/client.rs:80–138|B|配对、当前主机/目标、授权代际、消费前最终校验均有真实链路，发布仍关，且真实官方对端条件/语义证据不能由源码推断。|P1 交付前|
|S07|动作登记、幂等和事务一致性|12-20 T11、R6 T11|D/dispatch.rs:1845–1949、2278–2299、2351–2486、2540–2609；L.rs:325–339、741–767；L/client.rs:46–79|B|封存动作/正文摘要及配对、动作 ID、事务审计/资源许可，重复读原记录不另派；有真实程序入口但依赖开发写门。|无独立已证缺陷|
|S08|单次消息发送|#225、12-22 C05、R6 T11/G2|M/Composer.tsx:550–562、M/useAction.ts:211–275；D/mod.rs:359–395；D/dispatch.rs:2571–2665、3052–3218；S/transport.rs:943|B|正式后台 Provider 存在，并非纯 mock，但只 debug，需合规窗口和授权，手机→原窗真人 G2 未能由静态签字。|P1 发布缺口|
|S09|连续多轮消息发送|#234、R6 T12/T14/G3|D/dispatch.rs:3249–3378；M/useAction.ts:182–195、295–308、337–353；M/Composer.tsx:365–366、493–515|C|普通 observed 停止自动回执轮询，需要本人核销；下一轮另等原窗/资源条件，不能视为 #234 的自动完成。R6 人工两轮是逻辑可达；R7 自动确认未在远端。|P1|
|S10|连续两条完全相同的消息|#234 共用设计2、12-15 §P4b|D/dispatch.rs:1904–1922；S/receipt.rs:681–755、783–799、826–875；D/dispatch.rs:3034–3035|C|每动作新 ID+新正式水位能区分连续已核销的同文，但缺正式唯一动作 Link，仅正文摘要匹配得到 observed，无法按新要求自动确认；竞争、半行、多匹配仍保守未知。|P1|
|S11|正式输入回读及自动确认|#234、12-15 §P4b、R6 T09/T12|S/receipt.rs:681–755、826–875；D/dispatch.rs:3034–3035、4208–4233；M/useAction.ts:295–308、345–353|C|原根正式输入有水位后核对、同文独立输入检查，但 production link 永远 None；单一正文只 observed，绝不冒称 applied，自动确认缺实效。|P1|
|S12|草稿版次保护与发送后自动清除|#234 共用设计1/3、R6 T08/T12|M/drafts.ts:45–65、75–94；M/useAction.ts:182–195、303–308|C|只清提交版次或旧附件，正常 observed 不自动清；更严重的是 unknown 的人工未观察核销也调用 confirmed，未修改原稿被删除，与 #234 保留稿要求冲突。|P1|
|S13|用户发送后立即编辑下一条|R6 T08/T12、#234|M/Composer.tsx:240–256、341–359；M/drafts.ts:45–65、75–94|A|文本编辑与点击派发独立；本地版本推进，同文重编亦新修订；迟到回执只清原修订且不会清下条文本。真实写体验另验，其本地编辑机制可达。|无|
|S14|断网、丢回执后原动作核对|12-15 §P4b、R6 T11/T12|M/useAction.ts:238–269、309–335、337–387；D/mod.rs:398–426；D/dispatch.rs:4010–4117|B|无自动重 POST；按原 ID 查询；注册后 404 保留核对且禁确认，典型保护存在。长期不能证明未登记的情况保持阻断（见 S16 等），不是允许重试。|无独立严重缺陷|
|S15|手机刷新、切卡、设备重连|R6 T08/T12、#234|M/markers.ts:2–18、159–220；M/drafts.ts:5–35、65；src/mobile/AntigravityDetail.tsx:1035–1053、1113–1118|C|同一 JS 内切卡保留草稿、sessionStorage 恢复只读动作标记；真正 browser reload 不保留文本/附件（模块 Map，无持久化）。旧测试多是 unmount/remount，不是 reload。需区分安全清理（撤权）与同配对刷新。|P2|
|S16|应用崩溃、重启及状态恢复|R6 T12/T13、#234 T10|L.rs:615–685；S/transport/supervisor/observe.rs:116–153；L/client.rs:19–29|C|重启处理 reserved/dispatching/accepted、保护未知；若消费后 PID/出生及退出证据同时缺失，原代 lease 保持，后续全局发送持续受阻；明确已知安全阻断，自动恢复未闭环。无权盲清。|P1 交付缺口|
|S17|多设备并发发送|12-15 §P4b、R6 T11/T13|D/dispatch.rs:1379–1398、1849–1949、2351–2486；L/client.rs:26–29、46–79；S/receipt.rs:571–605|B|动作按设备/主机/ID、同根等待与唯一临时客户端许可；同根并发保守阻断而不串发。生产实际并发/跨端负例仍需运行证据。|无独立已证缺陷|
|S18|同目录不同会话防串发|#225、12-22 C03/C07、R6 T06|D/dispatch.rs:2819–2829、2847–2862、2955–2973、2249–2276；D/mod.rs:200–217；D/dispatch.rs:1739–1772|B|按原 PID/出生/根/实际服务和记录，非 cwd/焦点；两重真实目标复核，不判真机串发成功。|发布前实测|
|S19|临时客户端启动、归属、退出与资源回收|R6 T13、12-20 T13/T29|D/dispatch.rs:3082–3218、3244–3315；L/client.rs:46–142；S/transport/supervisor/observe.rs:8–153|B|真实受控生命周期、明确分离业务落账与客户端退出；回收未确认不释放。双重失联缺口在 S16 计一次，普通单轮资源回收实现存在但待双端现场。|发布前实测|
|S20|未发、受理、送达、生效、未知的区别|MASTER-PLAN §9 原则9、#234|D/dispatch.rs:1588–1616；S/receipt.rs:868–898；M/useAction.ts:286–308；M/Composer.tsx:480–514|A|读和显示 phase 分开，observed 不是 applied；人工确认也不伪造官方结果。正常入口可区分原动作阶段；自动完成作为 S11 独立缺口。|无|
|S21|失败完整诊断能力|12-22 C01、R6 T03/T14|D/mod.rs:46–89、237–251；D/dispatch.rs:1428–1459、3064–3122；M/Composer.tsx:186–210；M/useAction.ts:309–335|B|结构化 trace、原因与回查入口存在；完整实际同样本从手机到官方客户端/正式记录的关联仍待真人故障对照，不能用日志字典完备替代端到端诊断。|待实机|

**统计**：21 条（A=3，B=10，C=6，D=0，E=0，F=1，G=1，H=0）；严格实现率 3/21=14.29%，A+B=13/21=61.90%。若只看本轮明确采用的范围（移出 F 官方独立窗边界）则 A=3/20、A+B=13/20，但不要与全需求口径混用。此处 B 表示代码链在正常开发构建真实 provider 具有条件实现，绝不是 release 功能，也不是实机通过。明确还需开发的 C 为 6 个可见需求点（合并为「自动正式确认/连续同文与清稿」、「未知保稿」、「刷新草稿与标记」、「跨进程双重失联恢复」4 个工作包，部分共享根因，非6次重复开发）；B 中发行准入与能力验收要等待真实证据，不能把 B 全部加到纯开发数。G 1项只有运行结果不能静态判定。R7 未推送：#234 记载 K01–04 公共架构及 T01–24 Antigravity 已候选收口，但远端无法验证具体完成，独立列“待集成”而不计入本表 A/B，R7.1 本地内容不可验证。

## 关键问题及最小整改

1. **P1（明确交付缺口，非现状越权）正式发布不能发送。** D/dispatch.rs:1278–1281、1421–1459 -> S 的 setup `dev_test_build_allowed` (`src-tauri/src/services/antigravity_cli_setup.rs:1788–1791, 1822–1840`) -> D/dispatch.rs:3037–3042 + L/client.rs:124–138。标准 provider 存在并且有真实后台客户端执行，正式构建固定不授予开发授权。不要删除门禁当修复；按设计逐形态/逐版本完成独立真实验收和证据审查，另行正式发布批准后才设计非实验授权。验收：普通 release 尚未批准时只读；已批准形态真实手机单发、多轮、错误窗口零写，未批准形态仍零写。当前 #225/R6 的“生产写关闭”明确为预定安全边界，不能把它当 P0 安全漏洞或以放开开关抢收工。

2. **P1（S09/S10/S11/S12 共同根因）原动作正式确认缺唯一关联。** UI click -> M/useAction.ts:255–308 -> D/mod.rs:359–395 -> D/dispatch.rs:2540–2665 -> ProductionProvider.execute:3052–3400 -> S/receipt.rs:681–755/826–875。真实 provider.link 在 3034–3035 返回 None；仅水位后匹配当前唯一正文且无竞争的正式行才能认 observed；M/useAction.ts:345–353 对 observed 停自动轮询，Composer.tsx:493–515 要“我已确认”。当前用户想手机发完自动继续，按 #234 R7 仍不够；原 R6 安全规范只承认 observed 并人工核销是有意设计。最小整改是先集成经过审查的 R7 共用确认层，对来源可靠的原生关联或同一实物身份、增量正式记录的动作归属采取经验证的自动确认策略，不能退化为仅匹配文字。区分授予下一次发送许可与清稿。功能验收：A/B 同目录、连续同文两次、桌面本地同文竞争、延迟/丢回执、换代、新稿同文，原记录恰一次、冲突未知且不重投；自动核销只影响原动作及原版草稿。不能把 R6 两次带人工核销的夹具成绩当 R7 自动化已完成。

3. **P1（S12，不一致且代码可确定）人工“未观察到（核对后继续）”误清未知原稿。** D/dispatch.rs:3949–3978 把 unknown 留 unknown，只写 manualNotObserved 并释放本动作等待；M/useAction.ts:184–195 将 manualConfirmed 与 manualNotObserved 都调用 confirmed(actionId)；M/drafts.ts:75–81 按原版次删除整个草稿。用户点“未观察到”并未表示放弃文本，却无法取回未必送达的原文（无服务器正文副本保证）。tests/mobile/AntigravityComposer.test.tsx:1631–1667 明文期待 unknown+manualNotObserved 清空 textarea（1660–61），证明测试锁定旧语义而非覆盖 #234「结束核对并保留草稿」。R6 曾有这种人工核销行为，因最新公共需求而成为明显整改缺口。另见 useAction.ts:523–526 旧墓碑兼容。最小修复：区分“结束核对”和“可靠送达清稿”，未确认只消除原动作等待标记、解除草稿的提交关联，保留文本及仍有效附件，并显示未知且不会自动续发。验收：未知原稿不变，核销回执丢失后 GET 仍不清；用户随后明确修改或发送新动作；目标变更不会移交原稿；只有可靠送达清除冻结版次。无需改官方协议。

4. **P2（S15，二审统一裁决；承诺场景仍须修）浏览器真正重载会丢草稿，只有动作 ID 恢复。** M/drafts.ts:5–20 明确进程内 Map；45–65 保存内存且 32 个窗口上限；M/markers.ts:159–183 仅持久化标记 ID，不保存文本、附件/提交版本。真实浏览器刷新、页面 JS 重启后 Map 重建，虽能凭 sessionStorage 找原 ID，未知原稿不能恢复。这与 R6 T12_05 完全刷新及 #234 保留稿目的的差距是确定的；与主动撤权的安全清理不同。旧测试 useEffect/unmount-remount 仅同 JS 进程，不能证真实 reload。最小方案：在产品批准的手机本地保留策略下按当前配对作用域/原目标/修订持久化必要草稿或明确提供可恢复且不跨目标的选择，处理存储失败与撤权删除，不让敏感正文进入服务器日志或跨用户浏览器共享。功能验收：正常空稿、未提交稿、已提交未知版/下一版分别真实刷新；原稿正确复现，旧确认不清下一版，隔离另一卡/设备，撤权按安全设计清理，不自动 POST。若明确禁止持久正文，应把需求裁决及页面告知写清，不宣称完整刷新保稿。

5. **P1（S16，已知阻断）跨进程双重证据失联后持续全局不可发送。** L.rs:640–664 仅有可靠未创建证据才释放；L/client.rs:26–29 busy 查询任一残留 lease；S/transport/supervisor/observe.rs:116–153 只在可重新证明同内核对象退出或确切未创建才释放，缺身份则保留原代占位；D/dispatch.rs:1396/1415–17 因此后续全部原窗可能显示 permit_busy。#234 已声明 T10 2b/3、4b/5b 保留安全阻断。不要通过 TTL/手工清库/PID 查不到就强释；应在不牺牲唯一性下补可靠终态见证或显式受控恢复流程，明确当前不确定性与可操作恢复条件。产品验收：子进程/监督者双失联、崩溃重启、迟到退出证据、实际后来无活动的安全恢复，未证期间零额外客户端、其他窗口/其他动作不误认。

6. **P2（已知安全体验限制）404 原动作不存在持续等待**：M/useAction.ts:319–322 把 404 作未知并保留标记、禁止确认，337–373 后续慢档轮询；D/dispatch.rs:4021、3883–3886 和3928–3930 明确拒绝替从未登记的动作补写确认。#225 防重优先，不能根据404判未发；应为确证未到达/账本不可用分别呈现解释和受控恢复路径，不把未注册请求当作已实际投递。不是独立 P0/P1，不能为了可继续而强制抹标。

## 静态结论

没有发现足够证据证明本发送链已发生 P0（错误目标执行、重复写、越权）；亦不能据未执行真人用例宣称无此风险。真实后台调用、配对与 SQLite 事务链存在，R6 只差部分实机证明的说法仅适用于条件开发路径，不能涵盖 R7 自动确认和 release。最先接收审查后的 R7/7.1 审批范围内成果，比较其增量与这些根因；不要重复重建 Provider，不将测试夹具通过等同正式功能。未验云端实际候选的功能点须继续保守关闭。此报告仅静态，未做任何测试或产品操作。


---

# P4b 队列、附件、App 短回复与 P4c 控制：独立静态审阅

基线：PR #231 的 GitHub HEAD `465bac087b301a6750c10ef3208f6e6f4b5f3dcd`；main `2495f52ec031fe815a16dac593a411f970be824d`；共同祖先 `a0ceb08e692efd21d46c17cf92b20e8cc94103f5`。检查初始化路由、生产与测试提供器、平台／编译条件、入参、授权、手机入口、回执与本地队列消费，阅读测试源码但未运行；不宣称测试、真机或签名产物通过。本报告不改仓库。后文简称 R = src-tauri/src/remote/antigravity_control/、S = src-tauri/src/services/antigravity_control/、M = src/mobile/antigravity/、UI = src/mobile/AntigravityDetail.tsx。

依据：[Issue #225](https://github.com/jarvislee90s-dot/tuvis/issues/225)、[Issue #234](https://github.com/jarvislee90s-dot/tuvis/issues/234)；docs/MASTER-PLAN.md:43–46,84,92–104；docs/engineering/specs/2026-12-15-antigravity-integration.md:238–269,277–299；2026-12-19-antigravity-remote-options.md:122–155；docs/engineering/plans/2026-12-20-antigravity-p4.md Tasks 17–28；2026-12-26-antigravity-p4-r6.md:230–247,400–416,473–498；功能证据矩阵与双平台审批补测。独占 A 已接通的静态实现，B 有可识别的正常受限条件，C 部分实现，D 隔离／测试／影子装配，E 未实现，F 目前官方或宿主受限，G 仅静态不判、须真机，H 明确后续/排除。没有真机证据不自动变 G：若普通提供器是空实现，可以确定该路径不通。

## 逐项判定（23 项，P4b-A3 已并入 P4a-12/15，不重复计数）

| 阶段·ID | 用户功能 / 设计要求 | 实际入口、代码与限制 | 状态 / 优先级 |
|---|---|---|---|
| P4b-Q1 | CLI 正忙时排入兔维斯本地，非上游代排（D24） | R/outbox.rs:340–407 可预留；R/dispatch.rs:1463–1504 需 queue_state 非空，2990–3012 普通实现固定 None／false。无正常首次入队票。 | C / P1 共因① |
| P4b-Q2 | 查看有序列表、暂停/恢复派发（D24） | R/mod.rs:30–39 已注册；R/outbox.rs:7–91,198–272,435–579,579–656；M/Outbox.tsx:306–371,506–585。手机仅在真实 view 下分配队列能力；只在隔离视图有完整体验。 | C / ① |
| P4b-Q3 | 撤回；取回完整正文再编辑；旧版条目不覆盖别人编辑 | R/outbox.rs:435–579,656–733；M/Outbox.tsx:306–371,506–585 与能力、版本联动；真实能写的数据链受 Q1 阻塞。 | C / ① |
| P4b-Q4 | 自然回合结束只派发队首一项，下一轮独立判定 | R/dispatch/relay.rs:15,228,335；ProductionProvider.successor=false, progress=default, progress_guard=Err(STALE)，R/dispatch.rs:2990–3012。无真实回合推进来源。 | C / P1 ① |
| P4b-Q5 | 持久队列恢复、换代/断线时禁止自动重放 | R/outbox.rs:198–272,407–435,579–656；R/dispatch/relay.rs:185–245,310–344。SQLite 状态、恢复票存在，不等于设备可创建真实队列并恢复队首；也不可把旧队列挪给新根。 | C / ① |
| P4b-T1 | CLI 允许文字加图片、普通文件的路径引用 | R/uploads.rs:67–136,142–254,333–343,402–493；M/Composer.tsx:312–321,417–429,450–480。票下发 R/dispatch.rs:1468–1504,4242；生产 attach_proven=false。不是原生传二进制或截图注入。 | C / P1 ① |
| P4b-T2 | 仅附附件亦可提交；失效/错主机/错设备/错会话不交给原端 | M/Composer.tsx:417–429；R/uploads.rs:376–493。对象校验与产品保护是真代码，但没有可取的双端真实附件票，也不能声称文件内容被原端识别。 | C / ① |
| P4b-A1 | 已核验原 App 空闲时手机新增简短回复 | S/app.rs:165–175；R/dispatch.rs:4373–4403,4727–4785 无非测试 AppProvider；UI:1054–1067,1318–1341 装配 AppComposer 仅为历史核对，allowed=[]。不能把 CLI 或外跳作为新 App 短回复。 | D / 产品目标未交付② |
| P4b-A2 | 新打开 App 忙态保留本地输入待处理 | spec:246,250,268；UI:1054–1067,1318–1341；M/AppComposer.tsx。虽然存在草稿组件，真实新 App 会话无历史动作时根本不挂该组件，不能开始写忙态草稿。 | C / P2 ② |
| P4b-A4 | App 本地队列、插队、停止、模型切换 | spec:246–250 明确不在本期；R/decision_dispatch.rs:433–446 拒 App 的 stop/steer/mode/plan。 | H / 不列应修 |
| P4c-D1 | 原端给出可观察待办时显示提示，提示不生成有效决定 | S/approval_contract.rs:323–333、UI:1557–1587；区分观察与可执行卡。实际提示依赖受支持的状态证据；有红点不是普通批准可用。 | B / 只读 |
| P4c-D2 | 原生已弹审批卡允许一次或拒绝，并由原生接口返回决定 | S/approval_contract.rs:329–333 显式 NoNativeCardApi。Windows 审批补测:72–90 记录官方页面可办，不是 Tuvis 对已弹卡取出关联 ID 并写回。两端当前产品均不能声称有可用官方写接口；非证明永远不可实现。 | F / 如实披露③ |
| P4c-D3 | 原工具执行前对仍在等的读文件调用一次性同意/拒绝 | R/mod.rs:220–234,258–274；R/pretool.rs:99–229；R/decision_dispatch.rs:704–779；S/approval_contract.rs:308–384。须 macOS debug、agy-r6-harness 与影子激活，另需真实 N2/N3 等资格；普通 macOS debug、普通 Windows debug 和 Release 均得不到此实验入口。不是 D2 卡。 | D / ③ |
| P4c-D4 | 转交与正式执行/阻止回读分开，允许/拒绝均能证明结果 | S/approval_contract.rs:189–197,387–418：转交 reference=None；仅有 PostToolUse、网页点击或卡消失不能变成 Confirmed；须独立正式决定及相同调用/选择。无正常生产供给。 | D / ③ |
| P4c-D5 | 两台设备对同一阻断提交相反意见，至多一次，旧卡不能再用 | R/decision_dispatch.rs:783–836,913–953；R/pretool.rs 的一次性认领、运行时代际与限定 token。通用原生 provider 无；不能由隔离并发断言声称真实批准。 | D / ③ |
| P4c-D6 | 单选/多选、自由文字与多问题成组提交，拒绝不完整/过期待办 | R/pending.rs:13–91；R/decision_dispatch.rs:82–129,163–179,417–421,1084+；M/PendingCard.tsx、M/answers.ts，UI:1578–1586。普通 view 不发可执行问答对象，已有表单与结构化校验不能让宿主收到答案。 | D / ④ |
| P4c-D7 | 进/出计划模式，观察模式不冒充能切换 | M/ModePicker.tsx、UI:1569–1577；R/decision_dispatch.rs:30–40,163–179,417–421,1335+。原生 mode provider 没有正常装配。 | D / ④ |
| P4c-D8 | 审批具体版本的计划，或附意见退回；新版本到来淘汰旧卡 | R/decision_dispatch.rs:82–129,433–446、prepare_decision 与 execute_pending；M/PendingCard.tsx。隔离协议及 UI 可审，生产无计划决定提供器。 | D / ④ |
| P4c-D9 | 仅停止当前 CLI 回合并保留会话与待发项 | R/dispatch/turn_stop.rs:141–150,206–242 的可用/提交/回读都 cfg(test)；R/decision_dispatch.rs:30–40。不是“Mac 有、Windows 要补机械按键”。 | D / ④ |
| P4c-D10 | 原生引导插队；安全停止后再引导的替代路径只放行一项 | R/dispatch/steer.rs:160–177,318–330；前者需要真实目标/进度，替代路径非测试 after_stop_proven 固定 false；普通 native provider 亦缺。 | D / ④ |
| P4c-D11 | 原桌面已回答/取消、换代或断线，手机卡同步失效，迟到回执不移交新卡 | R/pending.rs:13–91；R/decision_dispatch.rs:172–186,802–831；UI:1561–1586 及 M/PreviousDecisions.tsx。身份过滤有实现，但正式原生对象与决定事件无线可贯通，测试不能证明真正跨端实时同步。 | D / ④ |
| P4c-D12 | App 的原生审批/问答卡 | spec:247–250，“有可靠接口时再接”；当前 app provider 无，不提供可验证的原生卡决定接口。官方实例可另行处理，不算 Tuvis 已处理。 | F / 不因这项单独阻塞简单回复 |
| P4c-D13 | 横跨其他工具的审批/决定/引导回读 | #234 明列阶段 3/4；不悄悄并入 #231 或覆盖本次对 Antigravity 的逐项审查。 | H / 后续 |

统计（主审已去重）：A 0，B 1，C 8，D 10，E 0，F 2，G 0，H 2，合计 23。分阶段：P4b 10（C8/D1/H1）；P4c 13（B1/D9/F2/H1）。App 官方手动外跳在 P4a-12/15 计入，故不重计。

## 问题、建议与产品验收（未执行）

1. **① P1：CLI 队列/附件不能说“就差真机”。** 真实 provider 恒不出这两种资格，而且队列自然推进也恒无证明。修复先分项目明确是否在发布范围；要交付就接真实只读轮次证明、原窗身份与对象归属，再独立开放每种能力；否则说明当前仅普通文本开发验证，不要点亮按钮。未来正向验收：A 正忙时排两条，完一轮仅第一条出现在原 A、第二条仍待发，期间暂停/恢复/撤回/取回均可，B 零写；不同账号、错根、撤权、附件过期都不派发。图片、文件与纯附件须逐一核实原端实际可读。无需也不应取消拒绝门槛。证据：R/dispatch.rs:1468–1504,2236,2990–3012,4242；R/dispatch/relay.rs:15,228,335。
2. **② App：普通短回复未交付；忙时草稿也缺真实新会话入口。** 需求允许当官方写通道不足时只读外跳，所以禁写本身不是安全缺陷，官方外跳也不是写入完成。低风险的草稿功能可与写权限拆开；若未来有证据，则验证同项目 A/B，手机一条只进 A、B 无变动、原 App 可见，失权/忙态不发、外跳不带稿；未具备接口时候保持只读。证据：spec:245–250；UI:1054–1067,1318–1341；R/dispatch.rs:4373–4379。
3. **③ ④ P4c：现有普通构建没有通用装配。** 测试界面、HTTP 路由、SQLite 锁、凭证和测试回执是实在的工程工作，不构成提供器。把「发现待办」「实验工具执行前决策」「官方可处理」「Tuvis 已对已弹卡写回」「正式动作回读」分五行披露。实验不可从另一路审批复用；待官方支持时逐操作独立验证到原对象、冲突/失效无写，一方处理另一方及时撤卡，不能用等待卡消失代替核验。证据：R/decision_dispatch.rs:30–40,163–179,417–421；R/mod.rs:220–234；S/approval_contract.rs:329–333,387–418。
4. **交叉复核，P1：手机对未知发送选择「未观察到」会丢掉人应保留的草稿。** #234 阶段 1/2 明文：“无法确认只读查询原动作，符合条件时允许结束核对并保留草稿，不自动重发。”在该 HEAD，M/useAction.ts:184–195 对 unknown+manualNotObserved 与 observed+manualConfirmed 同样调用 confirmed；M/drafts.ts:75–90 对未改原稿整条删除，改过则从新稿摘掉归于原动作的附件；tests/mobile/AntigravityComposer.test.tsx:1727–1760 的命名和断言主动要求清稿，并断言只发过一轮。**不推断自动重发，问题正是未重发却丢了编辑材料。** 分离“终止只读核对”与“确认送达”的 UI 状态迁移，保持原草稿与附件（过期单独标明）而不自动重投；原 ID 退役不能误清其他回合。产品验收：未知→明确结束核对/未观察到→原文字和材料可编辑，原窗仍只收到至多一次；确认送达只清原修订；新稿不动。**#234 文档中的 R7/R7.1 候选描述不是 465bac0 的代码事实**；不要算成已上云修正。该条与专司发送者矩阵同一缺陷，不重复计算。
5. **交叉复核，P2：完全刷新可恢复核对标记，但正文草稿不持久。** R6 计划 T12:494 明确“完全刷新时有持久标记……未登记时保留草稿与标记”；T08:400–412 分别涉及同原窗换票保稿。M/drafts.ts:20,43–71 为 32 槽模块内存 Map，M/markers.ts:159–192 持久化核对用的是动作 ID，不是这份草稿；M/Composer.tsx:126–142,240–251 从 Map 读正文。页面内重新装配可保稿，浏览器整页重载/进程终止则不同。建议在明确本地隐私生命周期的前提下保存最少的、按设备配对与原窗隔离的恢复数据；或把不支持的“完整刷新保稿”明确降级，不暗示有能力恢复。验收：请求未登记、同页重挂与真实浏览器强刷新分开验证；恢复后保草稿/标记、无重发，不向别的窗口或撤权设备遗留草稿。条目归属发送/恢复，主表去重。
6. **回读区分**：普通文本在适用的 Mac/Windows debug、开发授权与可靠身份前有实代码，不是从未接过。R/dispatch.rs:1278–1282,1463–1481,3022–3039；setup dev_test_build_allowed 在 src-tauri/src/services/antigravity_cli_setup.rs:1789–1790 仅 debug，操作额外做平台检查。生产 provider 的结果关联 link() 恒 None；M/useAction.ts:150–176,294–308,339–353 将 observed 与 applied 分离、只触发读取；不能从收到 Cmd 或观察到会话更新直接宣称“自动确认用户原消息→答复→下一轮”，更不能从影子安装宣称两端 release 已交付。验收需要完整回合 A/B 双窗和后续可继续；须以实际推送提交中的公共确认/终止语义为准。

以上检查未尝试放宽受控写门、未实发消息、未执行/投递任何决定、未运行测试；正式平台状态属于另行验收，不能据此断言官方永远不能提供缺失能力。


---

# Antigravity #231：公共底座、既有工具兼容与独立交叉审查

## 基线与结论

对 [#231](https://github.com/jarvislee90s-dot/tuvis/pull/231) 精确 HEAD `465bac087b301a6750c10ef3208f6e6f4b5f3dcd`、当前 main `2495f52ec031fe815a16dac593a411f970be824d`、merge-base `a0ceb08e692efd21d46c17cf92b20e8cc94103f5` 作只读源码及提交图比较。读过 AGENTS、MASTER-PLAN §0/2/5c、[#225](https://github.com/jarvislee90s-dot/tuvis/issues/225)、[#234](https://github.com/jarvislee90s-dot/tuvis/issues/234)、2026-12-15 集成 spec、R01–R10 证据矩阵、2026-12-19 Remote Options、12-20 P4、12-22 Handoff/双系统任务书和 12-26 R6；没有执行产品、CLI、测试、构建、真实发信、后台服务或修改仓库。行号如无另注指 PR HEAD。以下“P1/P2”是问题优先级，不是项目阶段 P1/P2。

**结论：不应把这条分支描述为 v0.7.3 合并候选或全功能发布。** 没有从抽查的普通路径证实既有工具被改成向 AGY 发送；但是公共资源卸载现在会把原本的既有插件也纳入 AGY 整包规则，固定了一个有条件的交互退化。合并风险、性能风险与确定的产品缺口应分开。AGY 普通 Release/影子/开发/真机是四个不同的证据范围，不可互换。

## 独立横向矩阵（只代表公共维度，不叠加入 #225 特性分母）

A 静态链路闭合；B 有条件；C 已有实现但有可定位缺口；G 本项判据必须由运行观察决定。D/E/F 本表不单列业务功能；H 为后续且不进本表分母。普通使用范围的鉴定与产品实机验收独立。

|ID|公共功能/验收口径|源码（src-tauri/src/ 前缀视上下文省略）及结论|状态|
|---|---|---|:---:|
|X01|通用注入/终端与 AGY 目标分流|remote/antigravity.rs:21–36、inject/routing.rs:93–101、remote/server.rs:2308–2351；显式工具/AGY 身份走专属或拒绝，不以普通注入兜底；其余分支保留。|A|
|X02|手机旧会话入口隔离|src/mobile/SessionDetail.tsx:643–651 仅 AGY 转到 AntigravityDetail；src/mobile/App.tsx:788–796、871–886 清配对代际标记。不是据此宣称其他工具全部验收。|A|
|X03|归档的本地/远程删除职责|database/dao/archive.rs:303–329；手机全部删除不能删 AGY，本机管理与其他工具的按身份/版本删除保留；测试源码 :472–489 有 AGY+Codex 对照，未跑。|A|
|X04|共享配对/撤销与 AGY 私有授权|remote/pairing.rs:113–161、165–247；新配对事务与同指纹重配分开，重配先持久隔离旧授权，失败继续关闭或回滚；remote/mod.rs:11013–11031 先撤销通用授权。静态可核事务边界，老库/并发实测另计。|A|
|X05|资源变更中断后的保护及恢复|commands/manifest.rs:472–487、617–727、895–909；lib.rs:1592–1619。存在持久日志、回读身份与冲突保留；可能要求人工处理，不承诺所有现实事故自动复原。|B|
|X06|已存在普通插件/资源的卸载兼容|commands/manifest.rs:586–601,627–634,1020–1045 → services/skill/repo_tx.rs:70–96,198–220 → services/resource/antigravity/package.rs:17–60,105–140。旧的非 AGY 插件含链接会被新整包快照拒绝，详见 R1；不是误删或所有插件都不能卸载。|C|
|X07|非 AGY 看板与设置在大资源操作期间保持响应|commands/manifest.rs:1020–1045 持共享 DB mutex 跨恢复/完整文件树 I/O；dao/archive.rs:58–63,160 及 dao/settings.rs:6–13 用同一锁。可确认锁链，不知道真实延迟、是否超过预算。|G|
|X08|旧数据库升级及两进程争用后完整恢复|database/connection.rs:196–208 → database/schema.rs:7–9 → database/dao/antigravity_control.rs:25–45。兼容字段有条件增列、索引定义明确；初始化每次 DROP/CREATE，尚无本轮跨进程、断电、旧库真实结果。|G|
|X09|双语界面键齐全|src/i18n/locales/{zh,en}.json 递归叶子键各 5,557，双方独有各 0，含 antigravity 的键各 611；这是键比较不是翻译或排版质量证明。|A|
|X10|对外能力矩阵准确区别发行等待与受控实验|docs/capabilities.json:175–204,395–428,440–446；README.md 与 README.zh-CN.md 的能力表；远程 send=no/newsession=experimental，避免把普通版本宣传成现有会话通发。官网按 tag 同步，不能把 PR 内容称成官网已上线。|A|
|X11|稳定分支合并后既有工具功能与双端回归|main...HEAD = main 独有 93、PR 独有 16，79 个路径两边均变更，GitHub mergeable=false。没有合并树，更谈不上该树上的各端验收。必须先解决差异再逐工具回验。|G|
|X12|发布配置、真实宿主与 CI 的互证|.github/workflows/ci.yml:96–98,140–145,192–203；src-tauri/src/remote/antigravity_control/mod.rs:585–645 检查 provider 或源码布局，不是 Release 手机→原窗投递。生产能否达到用户要求需真实签名包按功能跑；现有硬关项不可以“待真机”代替 C/B/F。|G|

**12 项独立横向检查：A=6、B=1、C=1、D=0、E=0、F=0、G=4、H=0。** 就此表，纯静态闭环 6/12，含条件 7/12；不能以此推断现有工具回归通过率，也不应加总为 #225 新功能完成率。下列 #234 范围只作 H 附表。

## 公共整改和主线风险

**R1 / P2，已定位的旧资源兼容差异。** 用户试图卸载普通插件（不需要曾经启用/分配 Antigravity），只要既有插件目录含符号链接，通用卸载会调用整包快照，collect_sorted 对任何内部链接直接返回 ANTIGRAVITY_PACKAGE_SYMLINK，尚未移动目标便拒绝。路径如 X06。旧 merge-base 上同文件 :288–301 是选中 SSOT 后删除该目录，未用 AGY 包格式预检。大小写重名、非规则文件也有类似拒绝，但不要据此推出能安全地直接移除未知包。可确认“原操作现在可能不可用”，尚未证实用户此前一定已装着这种包；不是路径攻破、数据破坏、死锁。最低改进：区分“受管复制、能否安全记录回滚、卸载”三种规则；非 AGY 旧资源若不能安全回收，给出该工具的人工处理/恢复入口，明确保留了哪份登记，不要要求放宽链接保护。功能验收：全新普通包仍能卸载；含历史链接的非 AGY 包可安全受理或得到可执行恢复指引；任何链接目标及其他工具不变；已受 AGY 管理的包仍受保护。

**R2 / P2 性能风险，绝非已复现应用卡死。** 所有 skill/mcp/plugin 共有的卸载命令先锁资源变更，再拿全局 Connection 互斥；snapshot_verified_path 确认包完整性、digest_directory_tree 遍历并 read 整个文件，随后暂存后还会核对（manifest.rs:627–628,683–688）。同一时段数据库归档上报、设置读取会等锁。旧版在 list_extensions 等短操作之后做文件操作（merge-base manifest.rs:189–204,288–300）。建议保留统一资源操作顺序，但将大 I/O 与短数据库提交/版本重核分开；未来在普通插件真实体量下并行操作看板、查看设置、取消/冲突恢复，量化延迟后再定 P1 与否。未将“会争同一把锁”偷换为“已超时”。

**R3 / P2 工程风险，非普通用户老库确定失败。** schema 初始化的 actions.sql:8–10 先 IF NOT EXISTS 建索引，init_control:31–35 又在无显式事务的 execute_batch 内 DROP 再 CREATE。全新和已升级库均重复写 schema，当次 CREATE 出错时 DROP 不随它还原；schema::init 错误会上返公共初始化，database/connection.rs:196–208。未见证据表明受支持的旧库正常升级必然失败或导致重复发送，不能因此称为 P0。建议只在版本实际需要时于单次事务替换索引，保留已有索引保护；分别验收干净/旧 R5/更新过的库，以及双进程启动和故障重开。不能删去唯一性门禁。

**合并风险独立于上述产品缺陷。** GitHub 此次查询 OPEN、草稿、mergeable=false、无 merge_commit_sha；这不是本轮产品编译失败证明。PR 612 文件、+186849/-2047；main 自共同祖先改 331 路径，双方路径交集 79（不是 79 个冲突）。主要重叠：公共远程 server/api、pairing、usage/collect.rs 对来源扫描的锁、schema、SessionDetail/手机新会话/附件/书签、OpenCode 原生投影及两端门禁、i18n 指南、README 和能力矩阵。当前 main 的 OpenCode 修正、手机书签阶梯分页等必须保留；HEAD 相对 main 没有某段改动不等于本 PR 刻意删除它。先基于当前 main 形成真实候选 SHA，再重跑既有工具既有语义和 AGY 新功能；不能以原开发头或 main 自身的历史绿灯代签。重点功能验收：Codex 的普通发送与排队/归档；Claude/Kimi 的终端输入与恢复；OpenCode macOS/Windows 的原窗、消息、附件、审批；DSH/ZCode 的问答/停止；WorkBuddy/OpenClaw 的只读边界；普通插件卸载和并发看板；同手机号刷新/撤销后旧授权不复活、当前设备读写类别不跨。任何验收均未在本轮运行。

## 独立交叉复核（有同模块主报告，不重复计功能）

* **P0/P1**：AntigravityResources.tsx:667–683 把后端返回来源拆为 skills、mcps、readOnly；readOnly 明确排除 mcp，而无任何消费者引用 byKind.mcps。替代的全局列表来自 :382 的 listAntigravityMcp()，在 :690,1081–1110 只显示 mcp.servers。外部详情页 :1280–1299 仅 Skill + readOnly。因此“项目/插件/历史 MCP 已发现但无法在对应页面看”成立，不是“所有 MCP 均不可见”。这影响设计中的主要入口；应渲染只读来源，不把它做成可写全局 MCP。 
* **P2/P3**：status.rs:343–354 老 working 可转为确定 processing；较新的可靠 idle 有优先分支 :157–176，不能把“继续执行、无新帧”一律当错。对无法确认的观察失败应独立显示未知，而非仅依赖超时变色。adapter/antigravity.rs:693–700 只对前 16 个子任务作 DB step 查证，**不**限制所有子任务的 hook/statusline/summary；待办只出现在第 17 个的 DB 记录时才可能漏报，无该场景双端证据，P2。额度组件 AntigravityQuota.tsx:17–29,42–45,80–84 失败清余额而不清 updatedAt，错误时仍显示过去的“已更新”；不涉及展示旧余额，P2 可确定。
* **P4a**：一，remote/antigravity.rs:486–518 的 `live` 是带 `#[allow(unused_variables)]` 的形参（不是实际调用），:436–442 App 直接满足活体分量；remote/mod.rs:1783–1786 Cached 允许两秒旧快照。保留主机官方入口无须原 App 存活是 R6 约定，但不能以此替代活卡正文/预览的原实例核验。二，CLI 的 verified_record :776–906 允许无当前窗帧读正式正文，而 :666–669 文件预览先要求 Binding::readable；同会话可见引用但无法开，静态矛盾。三，src/mobile/api.ts:782–787 在正常响应却 read!=true 或 reason!=recorded 时返回 unreadable → Detail.tsx:726–740 只清文件和预览，仍按旧 meta :992–994 渲染 :1246；同分支未进入 :374–389 清正文。真正 HTTP 403/409 有另一条 :765–775/316–318 调用完整清理通道，不能报告成“任何撤权仍能获取新内容”。三者均为真实路径缺口，可优先修复，共用读状态与身份依据。
* **D21**：src/mobile/CreateSessionSheet.tsx:38–41,439–456 限定新建为五个工具，AGY 是 CLI；remote/api.rs:24778,24868,24984,25125 对入口和目录有专属分支。remote/antigravity_create.rs:135–187 将第一条原生文本/文本数组直接对比而未复用 monitor/antigravity/transcript.rs 的正式 USER_EXPLICIT 投影。若首条采用这种包装，可能真实已启动，仍等不到确认；没有真实新建样本保证总是包装，保留条件 P2。不得用重复开窗解决。
* **P4b/P4c**：真实 router 与 DAO 存在，不能说“都是测试假接口”；也不能按装配/SQL/API 的存在判为普通发布版已发送。remote/antigravity_control/mod.rs:221–234 PreTool 客户端分支仅 macOS debug + agy-r6-harness 且 active；普通构建返回 false；:258–274 再查真实声明。services/antigravity_cli_setup.rs:1789–1790 dev gate 是 debug_assertions；services/antigravity_control/app.rs:165–175 普通 production_app_port() 默认 None。控制中不同操作/宿主范围要分开，不能据单一 PreTool gate 断言 Windows 所有 TUI 操作没有代码，也不能据 cfg(test) 通过推断 Windows 普通用户有按钮。D21 新建首句不是 P4b 原会话续聊。保留失败关闭；只有真实身份、当前权限、只读回读同轮可归属、实际准入条件均证实时才扩大可用范围。

## #234 H 附录（不入 #225、也不重复算进上述 12 项）
[#234](https://github.com/jarvislee90s-dot/tuvis/issues/234) 为后续公共动作框架：旧工具只读影子比对；每一动作只允许一个真实投递者，不能用共同传输替换各自被证实的原通道。跨七条适配线为 Claude Code、Codex CLI、Codex App、Kimi、OpenCode、DSH、ZCode（六个工具名，Codex 拆两条）；Stage 4 四类审批、问答、模式、停止须各有对象身份/语义/回读契约。它和 AGY 正在做的单工具 P4c 不同。固定草稿/版本/附件，正式基线与可归属的新同文增量，不重投、超时状态诚实、下一轮单独判定等是验收边界，不是多算的功能。PR 的 MASTER-PLAN.md:227 有 D21 五工具范围修订；未见能据此把 #234 描述的未推送 R7 K01–04/T01–T24 计划宣告已交付的依据。既有工具在当前 PR 不应被要求完成 #234 的后续迁移；其原有行为仍需合并后回归。

### R1 正常产品入口的更强反查

不必假设使用者手工塞了链接：在区分大小写的卷上，一份含 `Readme.txt` 与 `README.txt` **两个普通文件**的有效插件可通过 manifest 安装。commands/manifest.rs:58–65,92–115 对 Skill 用专门安装器，对 Plugin/Manifest MCP 走 linker::copy_dir_recursive；linker/mod.rs:311–323 按源文件名逐个复制，不检查大小写重名；services/manifest/validator.rs:128–137 仅就插件约束检查 manifest，没有整包大小写冲突预检。新卸载的同一目录却在 package.rs:78–91 对相对路径小写折叠，返回 CASECONFLICT。即：同一版本、同一原生文件系统、正常安装成功的属于用户自己的资源，原样也可能不能正常卸载，不用诉诸已损坏库；已证安装/卸载规则不对称，真实发生率未测。修法先统一可支持包的双向契约，并为既有条目提供不跟随链接的安全退场；不要只在安装端拒绝从而永久遗留旧包。普通大小写不敏感卷的同目录不能构成该样例，不应泛化至所有 macOS/Windows 机器。

### 真实三方文本冲突：30 个，不是 79 个

最后逐个读取共同祖先/当前 main/PR HEAD 的 Git blob，对 79 个双方修改的共同路径作只读三方文本合并分析（输出到内存，无工作树/索引/合并提交）。**49 个可文本合并，30 个产生冲突，0 个读取/工具错误**。这是逐文件内容冲突测量，非完整 Git 合并/编译结果，亦不涵盖能自动文本合并但语义不兼容的地方。

* 指南/说明（6）：`.agents/skills/cli-native-capability-probe/SKILL.md`、`README.md`、`README.zh-CN.md`、`docs/capabilities.json`、`docs/product/manual/{en,zh}/01-overview.md`。
* Rust（8）：`src-tauri/src/adapter/mod.rs`；`remote/{api,files,mod,pairing,server}.rs`；`services/usage/collect.rs`、`services/usage/v2/cost_query.rs`（后两组同以前缀 src-tauri/src/）。
* Web、移动端及共享类型（14）：`src/components/{pet/petStatus.ts,sessions/SessionCard.tsx}`、`src/hooks/useNotification.ts`、`src/mobile/{App.tsx,ArchiveDetail.tsx,Board.tsx,FilePreview.tsx,OpenCodeNativePanel.tsx,SessionDetail.tsx,api.ts,board-logic.ts,message-render.tsx}`、`src/pages/home.tsx`、`src/types/session.ts`。
* 测试（2）：`tests/mobile/OpenCodeDetachedApp.test.tsx`、`tests/settings/tailscaleWizard.test.tsx`。

相比 12 月 22 日的“19 个”是不同 main 的即时历史状态；不能拿旧数字描述当前。此次没有替用户解决冲突。


---

# 第二轮交叉裁决：P0–P3、P4a 与 D21
独立静态审阅；PR #231 `465bac087b301a6750c10ef3208f6e6f4b5f3dcd`，主线 `2495f52ec031fe815a16dac593a411f970be824d`，共同基点 `a0ceb08e692efd21d46c17cf92b20e8cc94103f5`。行号在 PR HEAD。先沿源码读生产路径与规格，再交叉前轮三表。没有执行任何产品/宿主命令、测试、构建或真实请求。没有修改仓库。下文“确认”指代码充分支持给定条件下的结果，不指这类事件已经在用户设备发生。

## 用户旅程与裁决

|模块／原清单|独立裁决|用户会看到什么／适用条件|代码依据与处理|
|---|---|---|---|
|P0 双端安装与版本|确认前轮 C，低于活体和消息问题优先级|同一工具能显示两端安装，不能在工具管理中一眼核对各自版本。额度命令内使用 CLI 版本不等于设置页已显示|src-tauri/src/commands/settings.rs:245–281 生产字段是安装 bool；src/pages/settings.tsx:1071–1093。补两端只读版本及无法读取原因；不因一端不可用隐藏另一端|
|P1 MCP 来源|确认 C；对“资源页可看各来源”属 P1 功能遗漏，不是全局配置崩坏|项目/兼容/插件声明能被后端发现，但其 MCP 项不在正式资源页；同名的全局项不是来源替代。全局读写依然存在|src-tauri/src/services/resource/antigravity/discovery.rs:275–285,341–361,404–412；src/components/resources/AntigravityResources.tsx:382–394,667–683,1081–1207,1246–1299,1466–1481：mcps 被分组、被 readOnly 排除，专属全局列表另取，找不到消费 byKind.mcps 的渲染。增加来源分组与只读状态、保留全局写范围；同根病灶不为“插件 MCP”再算一次整改|
|P2 S15 静默中失去独立活动依据|确认 C/P2，缩窄“永久黄”|旧 working/working hook + 正式库不能确认时，当前评估只改为“待复查”的理由，却维持确定运行；同一老证据在有效窗口可重复显示。不是所有长工具都错，也不能断言旧卡永远存在|src-tauri/src/adapter/antigravity.rs:594–635,668–684；monitor/antigravity/current.rs:298–322；同模块 status.rs:140–175,325–355,367–384；discovery.rs:315–318,688–689 限定普通观察的时间窗。规格 docs/engineering/specs/2026-12-15-antigravity-integration.md:148,161 要求无法确认新鲜度为未知。区分复查新鲜、明确无待办、暂不可查；保留有新证据的沉默执行，不用时间判断红/绿|
|P2 S05 子待办|确认 C/P2，核减过度概括|不是“第17个子任务必漏”。按最近证据优先次序，第17及以后仅失去此轮独立步骤库发现渠道；若已有 Hook、状态行、摘要待办，仍可报红。只有 DB 独有待办、且其他证据不足才漏。每个库最近16步预算是第二个独立边界|src-tauri/src/monitor/antigravity/discovery.rs:1063–1069；src-tauri/src/adapter/antigravity.rs:686–728；monitor/antigravity/current.rs:409–450。用已知待办优先及有界跨轮游标，区分预算未覆盖与确认为空，保留现有上限。无需无界扩大所有扫描|
|P3 U02/U03/U04 跨端身份/重复|否证“跨端一律双算”。U03 保留 G，U04 的 A 仅说明已编码的分配策略，而非原端一定准确|有原生调用 ID 以原会话+请求 ID 判同，不含端；同批两根无执行端归未归属；已记过的弱副本晚到保留原端。首次两个根一起看到，与先见一端再见另一端，归属可能不同；同一稳定调用的总数仍只算一次。无原生ID时重放次键含顺序及正文摘要，分组有界，若上游删/截/改副本，不能笼统保证防重，也不能据此声称实际重复|src-tauri/src/monitor/antigravity/transcript.rs:590–617,672–748；services/usage/collectors/antigravity.rs:255–287；database/dao/antigravity_usage.rs:74–95,141–179；docs/engineering/evidence/antigravity/功能证据矩阵.md:73 给出弱副本不夺归属口径。总数守恒、按端准确、晚到增强证据三项分开验，原生口径未证则标未归属或不足，勿只按 token 值合并|
|P3 U08 输出分项迟到|**新增证据，原 U08 从 A 调 C（P2 数据解释完整性），不增一行、不变总分母**|首次同一调用没有 thinking/response、后续同一稳定调用的完整副本才给出这两项时，主账仍缺分项，无法事后解释“总输出中多少是思考/正文”；首次就有分项能保存。不是输出总数、用量费用或请求数被重复计算；也不宣称当前 UI 有错数或已证明真机一定晚到|规格 .../2026-12-15-antigravity-integration.md:188,207 规定分项有则保留解释。src-tauri/src/monitor/antigravity/transcript.rs:625–645 读到两项；database/dao/antigravity_usage.rs:76–86,95–120 首次 INSERT 有两项、查既有记录不读它们；:141–174 后续 UPDATE 只有归属/cache/native，Replay 跳过；:200–223 聚合按四桶处理。按相同稳定调用且兼容的正式证据补空，已有冲突留诊断，不改四桶和请求数。验收“缺→已知、反向重放、冲突”三序列，金额和请求次数始终不动|
|P3 U21 额度|确认 C/P2 小修；不是跨账号回放余额|成功后再刷新失败，旧百分比/组会清除，失败提示旁仍显示上次成功的“更新时间”，本次无可更新数据。首次失败没有旧时间|src/components/usage/AntigravityQuota.tsx:17–28,42–49,80–84。时间跟随成功快照清理，或明确“上次成功”及过期状态|
|P4a-03 App 正文|确认 C/P1；官方入口免责仅适用于 URL|App 会话正文读取宣称核验原进程；两次 resolve 的确检查配对、可见性与卡一致，但二者都用 Cached，没有调用传来的活体函数。当原 App 退出/换代而卡缓存尚未更新时，旧正文仍可能返回。不是远程任意会话可读；不会据此放开手机写入|src-tauri/src/remote/antigravity.rs:436–442,486–529,554–574,784–789,895–905,987–992。R6 计划 T02 295/T08 413 明确放宽手点官方入口；不是修改正文授权。把 URL 的主机级读取与 App 正文读取物理上区分，正文读取前后另核 PID/代际；对应卡／进程未证不返回详情；设备撤权与候选范围保护保留|
|P4a-08 CLI 文件预览|确认 C/P1（该支持条件下，用户可见流程确定中断）|无当前窗口帧、但具独立可信正式记录时，正文和文件清单可得；打开同一条真实文件被另一套资格条件拒绝。发生于特定受支持读取档位，不等于所有文件不可读|src-tauri/src/remote/antigravity.rs:436–442,665–669,795–893,1024–1037。复用“正式记录可读”的统一只读凭据与现有具体文件/句柄/设备/会话核验，不把此档升级为写控制|
|P4a-11 明确不可读后页面状态|确认 C；按合同优先 P1 修，不指新数据越权|文件接口 **HTTP 200 且业务字段不是 recorded/read** 通知同一会话不可读，文件及预览和在途请求被清理，旧正文、复制等仍可显示直至正文重核；普通临时网络失败与裸配对 403、主机 409 是不同路径，不能笼统称“撤权后还能重新取得正文”|src/mobile/api.ts:771–790；src/mobile/AntigravityDetail.tsx:374–397,446–475,716–740,761–775,900,992–995,1234–1252。用同一明确不可读状态清 loaded.page/渲染/复制；只允许同会话后续新的权威正文恢复。临时 503 策略、摘要权限、App 官方入口各自独立|
|D21-09 首句确认|确认 C/P2：格式兼容问题加一项证据分类不一致，不拆两项；**没有证据支持已错投窗口**|GET 详情和正常发送候选能还原正式用户包装；新建首句独立拿原 content 字符串比较，遇正式包装即便正文相同仍不确认。反向又把多个块用自己插入的换行拼为所谓原文，不检查部分来源角色，与其他核对路径的“只采可证用户原文”不一致；不足以证明跨目标或实际多发。新建使用的宿主版本是否产生这些格式未真验|src-tauri/src/remote/antigravity_create.rs:135–188,216–249,306–341；monitor/antigravity/transcript.rs:266–299,520–535。统一提取可信用户来源、Plain/Wrapped 与严格单文本块，不把候选人造拼接当证明；保留新窗口代际、标记、新根、工作目录、全句等独立门，歧义返回未确认不重投。验收纯文本、官方完整包装、用户手写同名标签、多块与非用户来源|

## 二次审阅统计与边界
- 清单为三张原表的交叉裁决，不是重复叠加不同审者的分母。第一轮 P3 的 U08 调 C，使 P3 的 A 和 A+B 各减 1，C 加 1，总功能 23 不变；旧额度时间仍记 U21 而不是 U20 重数。保持 P0/P1、P2、P4a/D21 原分母，D21 首句风险仍是一个 C。其他已列 P1 例如独占预设未列不受管例外、解除分配后无其他来源提示，不因主线集成计为自动修复；真实启动、装配或账号对账仍是 G。
- PR 尾三提交仅向 29 个证据文档补证，不等于新增产品入口。两端三方差异还涉及 src-tauri/src/adapter/mod.rs、database/schema.rs、services/usage/collect.rs、remote/api.rs、src/mobile/api.ts、SessionDetail.tsx 等公共入口。上述 PR 专属核心路径不因 main 的公共能力自动“实现”；共同修改文件是集成风险而非已经证明的 Git 冲突。计数只看 PR 快照；不能用结果替代合并候选回归或实际 Mac/Windows 使用。
- 建议顺序：先统一“正文/文件读资格及降级清理”，再确认 D21 正式首句；资源来源恢复；按真实旧工作/子待办分界收紧状态，再补账本分项和额度日期。之后对同版本、同宿主执行独立产品验收，明确区分代码错误、条件支持和真机未知。未发现可由本轮静态证据坐实的 P0 紧急事故。


---

# 第二轮独立复核：原会话发送、恢复、队列/附件与原生控制

基线：PR #231 `465bac087b301a6750c10ef3208f6e6f4b5f3dcd`，main `2495f52ec031fe815a16dac593a411f970be824d`，共同祖先 `a0ceb08e692efd21d46c17cf92b20e8cc94103f5`。仅阅读源代码、既有测试文本、#231/#234 和计划，不运行测试、软件或真实消息。以下不是新增 6 项，须与阶段台账按需求 ID 去重。文件前缀：M=src/mobile/antigravity，R=src-tauri/src/remote/antigravity_control，S=src-tauri/src/services/antigravity_control，L=src-tauri/src/database/dao/antigravity_control。

|问题及裁决|静态证据与产品影响|最小改动与功能验收|
|---|---|---|
|P1：人工“未观察到”竟清空本应能继续编辑的稿件；确定的产品缺陷|后端 R/dispatch.rs:3953–3975 仍是 unknown，非已送达；M/useAction.ts:184–195 把人工肯定与否定都交给 confirmed；M/drafts.ts:75–90 对未改原稿删整份，已经改过则摘掉旧动作附件。M/useAction.ts:300–307 也照此处理历史 notSent+manualNotObserved 墓碑。tests/mobile/AntigravityComposer.test.tsx:1631–1670,1726 起明确预期清稿。#234 却要求可中性结束、保稿、不重投。|拆开“结束原动作只读核对”与“已交付清除原提交版本”。只要未确定送达，保留可编辑正文与材料；附件失效要标明、不能当作送达。验收：确认接口正常或丢包后由 GET 收尾，含旧版墓碑，两种路径均保留原稿；后来编辑的稿件不受牵连，未触发第二次真实提交。|
|P2：真正整页刷新时只能续查原动作，不能取回正文；若按已承诺的刷新场景签收，仍必须整改|R6 计划 T12:494 明确要求有持久标记、未登记保留标记与草稿。M/drafts.ts:20,43–65 是 32 个内存槽；M/markers.ts:159–192 保存的是回执标记。M/useAction.ts:319–323 的 404 当前不清稿/标记，这在同一 JS 文档中有效，但不是刷新恢复。|与授权撤销、换配对清理分开；经本地隐私策略同意，按原设备/配对/物理窗恢复必要稿件；若附件许可已过期，只恢复材料清单并提示重选，不擅自缓存文件。验收：同页重新挂载、浏览器强刷新、配对撤销三条分别验证；同目标可找回、其他目标不可见、无自动再发。P2 而非重复 P1：它需一次内容环境重置，常态发送过程不会因本条丢稿；明确用户手动结束竟清稿优先修。|
|P1：极端失联后该主机全部 Antigravity 临时客户端发送可长期不可用；这是安全阻断造成的可用性欠账，不是程序应强行放行|L.rs:640–664 对不确定派发恢复为 unknown；L/client.rs:26–29 查询当前单槽，不区分目标；S/transport/supervisor/observe.rs:116–151 仅在确证未创建或同一子进程退出时回收。许可已消费、无子进程身份/出生时间、监督者亦失联且没有新证据时，不存在可靠自动释放条件。范围是本主机该临时客户端发送，不是 Tuvis 全工具或所有读取停止。|维持唯一派发不变量，让原代有可恢复的创建/退出见证；证据不足，说明阻断范围及恢复条件。分验确定未创建、确定已退出、仍不确定三个分支，不可凭时间或 PID 缺席解除；恢复后一次新的主动输入只发一次。|
|普通文本有真 provider，但不等于 release 已交付；队列、附件缺生产能力，不只是缺真机记录|R/dispatch.rs:1276–1282,2795–2808,2990–3052,3170–3252：macOS/Windows、开发构建、有效授权与正确原窗下，能进入真正外部客户端路径，默认 release 只读。ProductionProvider 的 successor/queue_proven/attach_proven 全 false，queue_state=None，回合进度不可证；R/dispatch.rs:1462–1507 不发对应票。已有 Outbox 截止和界面、附件对象校验，不等于真实用户可以入队或发文件。|区别条件实现、未接 provider 与不在发行范围。不开放假按钮以提升实现率。验收：普通启动原窗收一条、另一同目录窗不变；队首按真实回合一次发一项、可暂停/取回编辑；附件逐类核实原端可读，身份/材料过期无写。全部待实际验证。|
|App 和 P4c 需分层，不把现有安全拒绝报成漏洞|R/dispatch.rs:4373–4379 普通 App provider=None；src/mobile/AntigravityDetail.tsx:1054–1067,1318–1341 的历史/官方跳转不等于已写 App。R/decision_dispatch.rs:30–40,163–179,417–421 非测试无通用控制 provider；R/dispatch/turn_stop.rs:141–150,206–242 默认不能停；R/mod.rs:220–234 是 macOS debug/harness 的执行前实验。S/approval_contract.rs:329–333,387–418 区分原生已弹卡、执行前请求、正式决定回读。|App 短回是未接的条件功能，官方页是已设计替代；官方无已证现成卡接口归 F，明确延期操作归 H；夹具/影子原型归 D；有生产前后端骨架但能力缺失归 C。先说明可用/只读边界；要开放须逐动作证明原对象、拒绝/允许结果、对端操作时旧卡失效；可操作卡消失不能当作证明确已执行。|
|R7/R7.1：PR 描述中的“两项发送 P0 已修”只能归待集成；两条均不能由文字直接记作远端两项已复现 P0|精确 HEAD 的产品代码止于 8b97a1f4；之后 3 提交只改 docs。PR 自述 R7.1 尚未提交/推送、真实六步 0/6；#234 自述 R7 候选、部分双失联未过。R6 的 S/transport.rs:852–885 已在若干已知未创建分支原子结算 notSent 与等待位；L/client.rs:169–205 也处理有证据的迟到拒绝。不可泛称“只要没创建就卡死”。反面，恢复分支 L.rs:648–664 可令已消费但无创建见证的动作变 unknown；R/dispatch.rs:4056–4061,4149–4218 的补读读取原动作水位/正文、核对物理目标，但候选正文匹配并未要求可靠创建见证；S/receipt.rs:733–748,776–802,826–875 的单条同文可产生 observed，不足以归因。本机本人输入同文与此吻合，不等于自动 applied；M/useAction.ts:294–308,345–353 并不因普通 observed 自动清稿或重投。|优先集成本地候选后对准 SHA、用正反触发矩阵验证。证实未创建：原业务等待结束、新的主动点击可用、原稿保留；只拿许可且无创建证据：本机同文不归属原动作，不清稿不重投；后到硬证据只影响原代，进程占用与业务等待分别处置。未亲见运行、不能断言远端误发到别窗或已经自动确认。|

**总裁决**：普通 CLI 文本的信息链不是纯演示，但其可达性与发行是两件事。最可靠的用户可见缺陷是异常结束清稿；跨重载保稿与双失联恢复次之，且不能为恢复而降低边界。队列/附件/原卡决定不应标“完整、只待实机”。这份审查不新增已实测通过项、不授权合并发布。

