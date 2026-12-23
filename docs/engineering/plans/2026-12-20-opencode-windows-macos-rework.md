# OpenCode 双平台逐功能兼容返工任务书

> **执行对象**　交原实施 Agent 继续处理。主会话使用 `superpowers:subagent-driven-development` 或 `superpowers:executing-plans`，按 F0–F9 逐项复现、修改、验证、复审。持续模式仅供主会话使用。每项使用 `- [ ]` 跟踪，未验证的结果不得打勾。

**目标**　恢复正常 Windows 托管会话的文字发送，修复复审中发现的双端契约、原窗核验、队列、撤销及界面问题，产出可供独立复审和用户手测的新候选。

**架构**　两端共用实际消费的契约和逐项裁决，Windows 保持连接及命名管道确认，Mac 保留原窗 H02 证据。原页面依据贯穿请求、预留、队列认领、最终写出和正式回读。所有可能已交付的动作只核对、不重投。

**技术栈**　Tauri 2、Rust、Axum、SQLite、React 19、TypeScript、Vitest、Testing Library。

---

## 1. 接续范围

- 以 [双平台主设计](../specs/2026-12-20-opencode-windows-macos-per-op-admission-design.md)、[原计划 A00–A18](2026-12-20-opencode-windows-macos-per-op-admission.md) 和 [项目总规 D23、D24](../../MASTER-PLAN.md) 为依据。保留[首轮结果](../acceptance/2026-12-20-opencode-windows-macos-results.md)的实际数据。本任务书补足首轮未闭合项，首轮的 APPROVED 不能替代本轮验收。
- 原始基线 `0da7bd9a`，首轮代码候选 `1d30f3d9`，首轮报告 `d93a8eef`。从当前工作区续做，不回退到上述提交。先记录实际开工 HEAD、已有修改、暂存及未跟踪文件，保护用户的技能、设计、计划和手测记录。不要拉取覆盖、清库或重置。不要修改 `docs/MASTER-PLAN.md`、推送、发布、打标签或替换用户运行中的程序。
- 遵守 `AGENTS.md`，先读 `.agents/skills/cli-native-capability-probe/SKILL.md`。仅主会话分派，分派前说明角色和任务，按固定角色配置核对。`worker` 实施，`reviewer` 独立复核，`reviewer_senior` 复核 F2–F7 的权限、并发、事务和最终整体验收，`verifier` 独立复现。实施与复审分离。子代理不再分派，不使用持续模式。同一文件串行改动。
- 仅使用本轮获准的隔离环境、合成会话和测试服务。不要读取日常凭据、配置或历史，不向用户真实会话发消息，不操作真实审批或队列，不调用模型。禁止执行 `bridge_unix.rs::live_tests`、全量 `--ignored` 或通过注入准入结果冒充产品通过。真实业务手测留给用户。无法取得某一平台时完成该平台代码与用例，缺失的运行证据单列。

### 现场事实和证据边界

| 观察 | 已确认 | 仍须核实 |
| --- | --- | --- |
| Windows 远程页 | 普通托管、服务已登记、桥确认、归属验证、接收方就绪。消息读取及其他操作显示契约支持，只有 `send` 显示“契约否、放行否” | 具体失败子条件须以该次服务输出或同构建隔离实测确认。不能据旧文案推断有未结束交互 |
| 运行程序 | 本机 OpenCode 包为 2.6.4，程序指纹 `4731e1eb…10793ef7` 与截图一致。复审时 Tuvis 运行于 `target/debug`，摘要 `CF18ACBC…DB5EB263` | 报告 Release 摘要 `F064D8E3…F7F55D59` 的产物在复审时已不在原路径。不能将 Debug 观察记为该 Release 已测 |
| 发送契约 | 新判定器只识别直接字符串枚举。仓内 2.2.2、2.2.5 真实样本的可空引用联合类型会被误拒。首轮合成正例未覆盖该结构，真实样本测试调用了旧函数 | 2.6.4 现场完整 OpenAPI 未直接取得。此为**首要嫌疑**，修完旧样本仍要核对新版的全部发送条件 |
| 待复现项 | 两个设备库竞争测试、四个附件用例、创建测试编译、移动端和 Rust 全量失败均已由首轮报告列出 | 阻塞锁、旧 mock、平台差异及超时均为待对照归因，不能直接标成环境问题 |

下文路径以仓库根为起点。`N/` 为 `src-tauri/src/services/opencode_native/`，`R/` 为 `src-tauri/src/remote/`，`D/` 为 `src-tauri/src/database/`，`I/` 为 `src-tauri/tests/`，`M/` 为 `src/mobile/`，`V/` 为 `tests/mobile/`。行号按首轮候选定位，函数名优先。

## 2. 返工任务与逐项验收

每项先保存失败用例或错误观察，修最小根因，再用同样命令复跑并检查对照项。新 Rust 回归用例统一含 `rework_`，提交按 F 编号拆分。只暂存本项明确路径，执行 `git diff --cached --check` 和 `git diff --cached --stat` 后再提交。已有暂存内容不能混入。提交示例为 `git commit -m "fix(opencode): F1 validate nullable delivery contracts"`，后续按实际改动填写。无可用 Git 身份时不冒用用户身份或改全局配置，保留可复审的局部补丁。

### F0　纠正隔离说明，建立可复现实验基线

- [ ] 对照 `D/connection.rs:7–46` 与首轮报告第 5 节。给原报告加醒目的撤回说明，移除会误导照抄的 Release 隔离命令，保留历史测试结果和产物信息。原报告写法不能用于隔离生产版。`TUVIS_HOME` 只在启用 debug assertions 的构建参与应用数据目录选择，也不保证 OpenCode、插件、观察器和采集源全部隔离。不得为迁就错误说明修改生产数据目录策略。
- [ ] 在仓库根目录执行下列只读核对。测试前检查临时 HOME、应用数据库、配置、插件、观察目录、测试项目和回环服务均确属实验。Release 需专用测试账号、虚拟机或已验证等效隔离，条件不足不启动。不能关掉用户现有服务让测试通过。

```powershell
git status --short --branch
git rev-parse HEAD
git diff --stat 0da7bd9a..1d30f3d9
git diff --cached --name-only
Get-Item -LiteralPath src-tauri/target/debug/tuvis.exe,src-tauri/target/release/tuvis.exe -ErrorAction SilentlyContinue | Select-Object FullName,Length,LastWriteTime
```

**通过标准**　明确区分基线、实际运行程序、修复候选。未发现的产物填缺失。测试结束时日常会话业务写、用户配置改动及真实权限变化均为 0。环境不足只阻塞相应实验，不阻塞源码和合成回归。

### F1　优先恢复文字发送，先跑真实样本（A01、A02、A05）

**位置**　`N/contract/operation.rs:26–32、133–165、312–338`，`N/contract.rs:674、833、1091、2014–2050`，`N/windows_projection.rs:6047、6108–6134`，`N/client.rs:852`，`I/opencode_native_windows_first_send.rs`。

- [ ] 在 `N/contract.rs` 的既有 tests 模块先加以下红测。必须命中 Windows 实际生产判定，不能只跑旧 `evaluate_contract`。先核实前置条件，再追查失败分支。

```rust
#[test]
fn rework_real_prompt_accepts_nullable_delivery() {
    for file in ["windows-openapi-2.2.2.json", "product-openapi-2.2.5.json"] {
        let doc = fixture(file);
        let facts = super::operation::evaluate_operation_contract(&doc);
        assert!(allowed(&facts.operations, NativeOperationId::ReadMessages), "{file}");
        assert!(allowed(&facts.operations, NativeOperationId::Send),
            "{file}: {:?}", facts.operations[&NativeOperationId::Send]);
    }
}
```

- [ ] 对实际 `prompt` 请求、回执和消息回读分别查缺口。当前 `schema_property` 只解析字段本身的引用，`supports_delivery` 要求顶层 `type=string` 和 `enum`，会漏掉以下真实形态。先写根因诊断，再改匹配。不要通过硬编码版本、把任意可空字段判真或只改提示文字解决。

```json
{"anyOf":[{"$ref":"#/components/schemas/Session.Inbox.Delivery"},{"type":"null"}]}
```

- [ ] 用共享的有界解析处理本地引用和可判定的可空联合。分别证明实际要写的 `queue` 与 `steer` 合法。对于 `oneOf` 必须唯一命中。`null` 分支本身不证明任何投递值可用。不能忽略并列约束、引用环、失联引用、歧义或解码器无法处理的响应。请求允许其他值与响应可能出现未知值分别判定。限制递归深度和节点预算，不能因解析失败反向放开。保留 ID 接收和回显、必填字段、原会话正式回读验证。
- [ ] 在诊断中分别给出参数、正文、投递值、ID 回显、响应、消息回读的稳定原因。只展示结构和原因，不输出正文或凭据。对照 `N/contract.rs::evaluate_contract` 与新判定器，统一两端实际用于视图、预检、认领、冷恢复、写前终验的规则。保留平台身份门。不要只改一次读取或只改前端。
- [ ] 通过正常、获准的隔离服务读取 2.6.4 的接口声明，核对程序和契约摘要。保留最小脱敏结构、依赖引用及必填约束。确有实测样本时新建 `I/fixtures/opencode-native/windows-openapi-2.6.4.json`，记录提取范围与原始摘要。取不到则标“2.6.4 待实测”，不可把手写夹具标成现场证据。
- [ ] 在 `production_case(Case::RegisteredA)` 上用 `f.service.set_contract` 替换为原样可空结构，走 `wait_view → post_at_view → 同连接终验 → 正式消息页`。使用 `per-op-full.json` 提供无关夹具字段时注明为混合用例。加入只有 queue、缺 queue、缺关联 ID、未知响应词、递归引用、只增加可选描述的正反例。禁止用全文替换把 steer 改成重复的 queue。

```powershell
cargo test --manifest-path src-tauri/Cargo.toml --locked --lib opencode_native::contract:: -- --test-threads=1
cargo test --manifest-path src-tauri/Cargo.toml --locked --features opencode-coordinator-tests --test opencode_native_windows_first_send rework_ -- --test-threads=1
```

**通过标准**　两份既有真实样本都能由新判定器识别普通发送。只有 queue 时普通发送可用、steer 不可用。只有 steer 时不得推断普通发送可用。原窗及待办条件正常时，未登记兼容构建的 `send.contractSupported`、`send.allowed` 和 `operationDecisions.send.allowed` 均为真，历史登记可为假。正式记录同一 ID 恰增 1 条，旁观和重投为 0。无效结构按依赖项拒绝。只有 2.6.4 同构建真实契约和无注入产品手测也通过，才可宣称现场问题已解决。F1 通过后继续完成其余任务。

### F2　打通子能力，消除界面误报（A01、A03、A05、A10、A12）

- [ ] 对照 `N/projection.rs:8929–9045`、`N/windows_projection.rs:3343–3353`、`N/actions.rs:7646–7659`。保留完整 `OperationContract`，不能只取 `.operations` 后再从 Send 复制附件或插队结论。Windows 本地优先派发和重绑不得固定为 Unknown，Mac 不得只继承 Send。分别核对附件、原生改投、本地优先及重绑的对象、真实通道和结果判据。直接新稿 `Send(Steer)` 缺原待发行继续拒绝。
- [ ] `M/OpenCodeNativePanel.tsx:1567–1620、3349、4089–4098、5157–5232`、`M/OpenCodeNativeQueue.tsx`、`M/opencodeOperationState.ts` 和 `M/opencodeNativeApi.ts` 统一消费三态。隐藏不支持、未知和不适用的动作。临时受阻才置灰。运行中空稿不能因停止失效而误显示发送。有附件时同时要求文字通道与附件能力，拒绝时保留已选文件、草稿和移除入口。后台上传准备和提交也要独立检查。
- [ ] 修正 `src/i18n/locales/zh.json` 与 `src/i18n/locales/en.json`。将 `admissionRecorded` 明确标作“历史登记”。按 `routeReasonCode` 分流，契约不符不显示“旧交互或路由尚未就绪”。去掉固定的“永久授权关闭”，按真实能力、当前请求允许值和必要回读条件展示。历史未登记不能成为拒绝或覆盖真实原因的依据。
- [ ] 在 `V/OpenCodeNativePanel.test.tsx`、`V/OpenCodeNativeGatePresentation.test.tsx`、`V/OpenCodeNativeOwnershipPresentation.test.tsx`、`V/OpenCodeNativeQueue.test.tsx` 和 `V/OpenCodeMacAdmission.test.tsx` 修正错误期望。覆盖本次截图、缺附件仍可发文字、缺发送仍可停止／答题／审批、缺持久规则回读只隐藏永久允许、暂时受阻后恢复五组场景。保留真实缺字段用例，不准用前端默认允许来消除旧 mock 失败。

```tsx
expect(screen.queryByTestId("native-send")).toBeNull();
expect(screen.queryByTestId("native-attach")).toBeNull();
expect(screen.getByTestId("native-input")).toHaveValue("待保留的草稿");
```

以上断言用于已输入该草稿且发送契约不兼容的场景。另测受支持但待办状态暂不可读时发送键存在且禁用。两组点击新增业务请求均为 0。

**通过标准**　同一轮的预检、详情、操作按钮与真实后端判定一致。附件不兼容不阻断纯文字。原生与本地插队按各自原行条件独立出现，无常驻插队。能力恢复不自动重发。

### F3　修复重新编辑与插队请求遗漏的对象修订（A04、A10–A12）

- [ ] `M/OpenCodeNativePanel.tsx:2191–2239、2333–2346、4876` 中重新编辑分支必须传入用户选中项的 `objectRevision`。在确认前冻结原项、目标、正文和草稿版本，不能从刷新后的另一行补齐。对照直接撤回路径。

```ts
const outcome = await performInboxRetract(item.id, item.objectRevision);
```

- [ ] 在 `M/OpenCodeNativeQueue.tsx:367–419、719–750` 从原回合传入修订，替换目前传给 `submitOpenCodeAction` 的空对象参数。所有中断类插队在弹出确认框前冻结 `capabilityRevision`、原回合 `objectRevision`、原行 `rowRevision` 及目标。保持 `M/opencodeNativeApi.ts` 请求头顺序。缺必要依据不能发请求，后端仍独立拒绝。
- [ ] 更新 `V/OpenCodeNativeInboxReEdit.test.tsx`、`V/OpenCodeNativeQueue.test.tsx`、`V/OpenCodeNativeQueueControlIsolation.test.tsx`。检查真实请求中的 `x-opencode-capability-revision`、`x-opencode-object-revision` 及本地插队的 `x-opencode-outbox-row-revision`，分别与原视图匹配。确认弹窗中切窗、原行更新或切回合时，取消操作或由后端拒绝，不能改投新对象。

```powershell
pnpm exec vitest run tests/mobile/OpenCodeNativeInboxReEdit.test.tsx tests/mobile/OpenCodeNativeQueue.test.tsx tests/mobile/OpenCodeNativeQueueControlIsolation.test.tsx tests/mobile/OpenCodeNativePanel.test.tsx tests/mobile/OpenCodeMacAdmission.test.tsx
```

**通过标准**　合法重新编辑只撤回一次，正式取消后才回填，204、仅条目消失、已消费和未知均不回填。已有草稿和期间新输入受保护。插队取消请求 0 次，确认后只作用于原行一次。行或回合任一漂移，中断 0、发送 0、原行不被此次请求改变。

### F4　修订必须贯穿预留、认领和最终写出（A04、A09–A11）

**位置**　`R/opencode_native.rs:274–355、4321、4416、4533`，`R/api.rs` 的附件签发，`N/projection.rs:2269–2380`，`N/windows_projection.rs:5749–5785`，`N/actions.rs:1025、1129、6829–6883`，`D/dao/opencode_actions.rs` 与 `D/dao/opencode_outbox.rs:1196–1254`。

- [ ] 入口已比较最近发布的修订缓存。新增“通过入口后、预留前”“预留后、认领前”“H02 等待或最终连接检查期间”三个可控竞争窗口。即便用户未取得第二份视图，后台对象变化也必须被发现。先用原动作 ID、设备与冻结意图做幂等核对，不要让旧动作只读查账依赖新写资格。
- [ ] 将验证过的原始依据随执行意图传递到两端动作编排、上传和队列服务。把返回结果后才调用的 `record_revisions_conn` 前移到预留和入队事务。填写真实目标、作用域、契约摘要、能力与对象修订，不能用空值代替必要证据。区分初次合法建路由和路由被其他操作替换。不能只把请求头存下来却不与正式对象比较。
- [ ] 实际认领事务中复核当前设备、窗口路由、队列行及修订，尤其是 `claim_scoped_prioritized_in_transaction`。在锁外完成必要远程回读，在事务内验证对应本地快照仍有效，不持有数据库锁等待网络。最终写前再确认实际连接、代次、原回合、待办和操作契约。Mac 修订须含实际窗口与 boot、服务及双构建依据、作用域和规范化接口摘要，不能用同一个版本字符串摘要填两个构建字段，不能只序列化能力表代替契约。
- [ ] 旧账本缺少必需证据时仅保留原属主可核实的读取和本地安全处置，不能自动派发。验证升级库、新建库及重复迁移，必要时修正 `D/schema.rs` 与 `D/migration.rs`。重启不能凭重算的当前修订改写旧意图。

**通过标准**　用 `I/opencode_native_windows_first_send.rs`、`I/opencode_native_remote.rs` 和 DAO 内测分别覆盖同窗口换回合、同 ID 改行、只变契约、撤权及冷恢复。漂移在写前已可见时业务写 0 次，未确认的原动作重投 0 次。稳定视图重复刷新后合法首发仍恰好 1 次。上游仅接受会话 ID 的停止或无条件修订的队列操作，写后发现无法归因就标待核对，不承诺消除上游最后一刻的竞态。

### F5　修复三条本地队列的真实接力（A09–A11、D24）

- [ ] 复核 `D/dao/opencode_outbox.rs:639–759、1228–1254`，`N/outbox.rs::auto_dispatchable` 和 `N/actions.rs:3402、6857`。先证明首行及后继行从生产路径得到什么状态。现有“没有历史队列行”不能证明没有正在执行的原回合。两次派发判断中写死的 `true, true, false, true` 均须改用核实过的当前事实。
- [ ] 在入队时保留当前实际前序回合，在正式记录出现后把该条关联到实际启动的回合，在观察到该回合终态后持久化自然结束、中断或未知。按原目标、原代次、原行匹配，禁止把下一回合的事件归给上一条。打通 `set_turn_evidence_conn` 的生产写入来源。正确处理 `confirmed`，它只证明消息送达，不能直接推导回合自然结束。
- [ ] 覆盖暂停下排入甲乙丙、原回合仍忙时恢复、前一条已受理尚无回合关联、正式确认、自然结束、阻塞待办、手动中断、漏回执、两消费者竞争、重启与重复事件。用真实执行链触发状态转换，不能只手工更新数据库到目标终态。复核已验证的原生队列优先，暂停只约束未交付的本地项。
- [ ] 原生改投只对原队列行 PATCH 一次，不额外 POST。无原待发行的直接 `Send(Steer)` 继续拒绝。本地优先派发检查实际 `steer` 能力，不能借普通 Send 放行。若只有组合路径，必须有用户确认、原回合中断已证、没有新回合或阻塞待办、只发选中项的证据。无法安全实现时隐藏并登记缺口。

**通过标准**　原回合仍忙或未知时恢复，新增业务派发 0。前序自然结束后只发甲，收到甲的受理或确认不会放行乙，甲自然结束才发乙，乙自然结束才发丙，最终各 1 次且顺序正确。中断、重启、重复事件或旧证据均不能额外派发。加一个普通忙时未暂停测试，原生受理 1 次、本地重复派发 0。Mac 探针和业务写入分别计数。

### F6　补齐生产撤销和设备库竞争处理（A02、A04、A05–A08、A15）

- [ ] 对照 `D/dao/opencode_actions.rs:1353–1482` 和 `N/actions.rs:560–625`。现有记录方法限于 `cfg(test)`，首轮集成用例直接 INSERT。先用可验证的隔离反例走真实产品处理函数，让未接入的写入路径暴露出来。仅移除条件编译或继续用 SQL 植入不能结案。
- [ ] 在正式结果核对处区分可确定的行为矛盾、身份错认、暂时无证和普通拒绝。仅对有独立依据且符合已审条件的反例写入撤销，按服务端核实的事实构造键，不能采信用户上报的撤销原因。缺少决定性证据只保留待核对，不制造永久拒绝。禁止把超时、空列表、设备库忙、预期拒绝、网络异常或单次无 ACK 当永久反例。
- [ ] 两端视图、预检、动作、附件、队列认领和最终写前统一消费撤销记录。单操作反例仅影响匹配的操作及依赖项，身份反例撤销该平台、形态和双构建组合下的全部新远程写。无法得到必要指纹或撤销读取失败时拒绝新写，不能把 `Ok(None)` 当作可写授权。旧动作仅按原属主只读核对。
- [ ] 在 `N/windows_projection.rs:3436、6123、6380` 对照 `N/actions.rs:615`、`R/pairing.rs:285–344`。GET 与 SSE 更新逐操作调用阻塞式 `DeviceStore::with` 是两个回归的重点嫌疑。先复现并确认等待位置，再改为有界、非阻塞、同批一致的撤销读取。已有事务内复用当前连接，禁止嵌套加同一锁。设备库忙时 GET 受控返回 `OC_READ_BUSY`，不能发布新正文或推进该请求的修订。SSE 必须允许共享可信读取按原测试约定更新，同时旧设备流不能收到新正文，重连后看到最新修订。不得把忙当未撤销，也不得以放大超时解决。

```powershell
$tests = @(
  'windows_established_sse_device_store_contention_closes_stream_then_reconnect_sees_newest_revision',
  'windows_view_after_window_permit_held_returns_busy_without_waiting_device_store'
)
foreach ($name in $tests) {
  foreach ($attempt in 1..5) {
    cargo test --manifest-path src-tauri/Cargo.toml --locked --features opencode-coordinator-tests --test opencode_native_windows_revoke $name -- --exact --test-threads=1
    if ($LASTEXITCODE -ne 0) { throw "回归失败 $name 第 $attempt 次" }
  }
}
```

**通过标准**　以上每次必须收集 1 项，各连续通过 5 次，全套 revoke 再通过一次。没有测试专用写入或手填撤销行时，也能由已证反例触发生产撤销。刷新和重启后保持作用域，其他组合不受影响。普通暂时失败恢复后不遗留撤销。

### F7　让 Mac 预检、真实门控和诊断一致（A15–A17）

- [ ] 在 `R/opencode_native.rs:3823–3861` 移除用 `cfg!(target_os = "macos")` 推断 H02 适用、用平台名称表示桥状态、用路由已认领推断观察器在线的逻辑。由 `N/projection.rs` 只读核对已选窗口、插件 boot、原生作用域、服务代次与实际双构建组合。最近一次 H02 必须有同目标依据，无依据时如实显示未执行。不能在 GET、刷新或订阅时创建探针或更新标题。
- [ ] 对照 `N/projection.rs:5480、6892` 旧判定器调用，确保使用 F1 同一套操作规则。保留 `N/attribution_evidence.rs` 现有登记和 `N/binding_gate.rs` 的实时确认。Unix 桥单独成功不能开放写入，单独缺席不应额外封禁。身份明确冲突时停写。禁止将 Mac v2.5.1 指纹直接加入登记表，不改现有目录注册及 `index.js` 布局来迎合手工加载实验。
- [ ] 强化 `I/opencode_native_remote.rs::per_op_mac_projection_unregistered_preserves_reads_and_blocks_writes`。不能只断言存在 send 键。以下断言置于现有未登记夹具读取 `view` 后，补齐所有远程写项，另外用产品请求核实拒绝码。对既有已登记组合分别覆盖普通托管和原已证显式形态。

```rust
assert_eq!(view["macosAdmissionEvidence"]["h02Applicable"], false);
assert_eq!(view["operationDecisions"]["send"]["allowed"], false);
assert_eq!(view["capabilities"]["read_messages"]["allowed"], true);
assert_eq!(f.peer.probe_writes(), 0);
assert_eq!(f.peer.prompt_writes(), 0);
```

**通过标准**　未登记组合读取正常，拒绝新写时探针、业务动作行、新队列项及业务派发均为 0。已登记组合原窗核验和 ACK 后终验仍有效，错误目标接受 0。无 Mac 时完善代码和测试，实机与 macOS 测试标受阻。A17a 和 A17b 分开，新的适用组合仍需专项归属证据和审核。不得把“正确拒写”算成功能已开放。

### F8　清理首轮失败，补齐端到端对照（A00、A05、A12–A16）

- [ ] **编译错误。** `I/opencode_native_windows_window_only_create.rs:1228` 直接构造 `N/types.rs::PublicNativeView` 时不能访问私有 `operation_decisions`。给隔离测试提供受限构造入口或使用现有可用工厂。避免只为夹具公开生产内部字段。保留会话创建和首句的既有隔离行为，确认该套件实际跑到用例。
- [ ] **附件四项。** 在 `I/opencode_native_windows_first_send.rs` 分别复现 `p2_attachment_only_send_delivers_uploaded_bytes`、`p2_attachment_same_name_distinct_bytes_and_text_are_delivered_once`、`p2_attachment_same_session_other_window_cannot_consume_object`、`p2_attachment_eleven_files_are_rejected_without_session_write`。区分合法的第二次用户发送、合成服务缺正式回合终态、跨窗对象拒绝和错误修订导致的提前拒绝。第 11 个附件必须命中数量上限，不得用代次失配冒充超限通过。复核单文件 5 MiB、单消息 20 MiB、10 个文件的边界和内容字节。
- [ ] **移动端。** 以上轮报告第 4 节列出的 23 个失败文件、82 个失败用例为台账。先检查真实调用及请求头，修复 F2/F3 后才迁移测试夹具。用当前服务端实际返回的 `operationDecisions`、能力与对象修订建立正例，保留缺字段、错误范围和旧页面拒绝的反例。单跑超时文件，再在无并行 Rust 编译时跑完整 mobile 套件。
- [ ] **Rust 库。** 逐项归因首轮 `opencode_native` 25 项、`opencode_outbox` 1 项。平台用例须有同环境基线或最小复现再判为既有问题。核对盘符路径、旧监听退出、显示缓存、macOS 语义夹具与 Windows 绝对路径。修复不适用的夹具时使用平台真实临时路径，禁止删测、批量 ignore、直接跳过 Windows、削弱生产约束或以单测子集代替全量。无法证明的保留为未归因。

**通过标准**　每一项旧失败都对应根因、修复提交、复跑命令、实际结果。原用例若合理拆分或改名需列出映射和保留的断言。新增失败 0。仍有真实失败、编译错误、关键跳过或零收集时不得签收对应项。

### F9　独立复验、无注入产物和回交（A14、A18）

- [ ] 先完成各项定向回归，再在同一最终代码提交上顺序运行以下 Windows 检查。逐条保留退出码和收集数。未安装依赖时先按锁文件安装。Rust 与全量 Vitest 不并发，避免把资源竞争混入结果。

```powershell
git rev-parse HEAD
git diff --check
pnpm check
pnpm build:mobile
pnpm exec vitest run tests/mobile
cargo fmt --manifest-path src-tauri/Cargo.toml --all -- --check
cargo check --manifest-path src-tauri/Cargo.toml --locked --lib
cargo clippy --manifest-path src-tauri/Cargo.toml --locked --lib -- -D warnings
cargo test --manifest-path src-tauri/Cargo.toml --locked --lib opencode_native -- --test-threads=1
cargo test --manifest-path src-tauri/Cargo.toml --locked --lib opencode_outbox -- --test-threads=1
cargo test --manifest-path src-tauri/Cargo.toml --locked --features opencode-coordinator-tests --lib opencode_native -- --test-threads=1
cargo test --manifest-path src-tauri/Cargo.toml --locked --features opencode-coordinator-tests --test opencode_native_windows --test opencode_native_windows_first_send --test opencode_native_windows_revoke --test opencode_native_windows_phase3_fixup --test opencode_native_windows_window_only_create -- --test-threads=1
pnpm tauri build --no-bundle
Get-Item -LiteralPath src-tauri/target/release/tuvis.exe | Select-Object FullName,Length,LastWriteTime
Get-FileHash -LiteralPath src-tauri/target/release/tuvis.exe -Algorithm SHA256
```

- [ ] Mac 在同一候选执行原计划 T9 的完整 macOS 命令，另覆盖以下专项。没有对应机器时附确切提交与复跑命令，不能用 Windows 零收集、历史探测或模拟结果代替真机。

```sh
cargo test --manifest-path src-tauri/Cargo.toml --locked --features opencode-coordinator-tests --test opencode_native_remote per_op_mac_ -- --test-threads=1
cargo test --manifest-path src-tauri/Cargo.toml --locked --features opencode-coordinator-tests --test opencode_pin_readonly --test opencode_attachment_binding_regression -- --test-threads=1
cargo test --manifest-path src-tauri/Cargo.toml --locked --lib opencode_native::bridge::unix::tests:: -- --test-threads=1
```

- [ ] 新建 `docs/engineering/acceptance/2026-12-20-opencode-windows-macos-rework-results.md`。记录开工和最终提交、完整 diff 范围、未提交文件、各任务实际提交、原 A00–A18 映射、F0–F9 状态和失败对照表。证据区分仓库样本、隔离产品路径、真实程序、实际用户手测。列用户可复制的手测启动说明，必须满足 F0。不要自动启动或替换用户的应用。候选文件交付时再查存在性和摘要，不能沿用旧报告的 SHA。
- [ ] 请独立审查者核对全量变更、旧失败清单、身份门、授权与队列条件、前端请求及构建特性。复审后若有代码修改，重跑受影响项并重新构建，更新最终候选指纹。用户另填[手测清单](../acceptance/2026-12-20-opencode-windows-macos-manual.md)，优先 H01、H03、H06、H07、H08。执行 Agent 不替用户勾选，不等待手测才交回。

**报告表头**

| 编号及原验收项 | 平台、构建和启动方式 | 原失败及证据 | 修复位置和提交 | 命令及实际收集、通过、失败、忽略数 | 探针、目标、旁观、重投次数 | 正式回读与结论 |
| --- | --- | --- | --- | --- | --- | --- |
| 每个修复项和原失败分别填行 | 不合并平台 | 区分实测和推断 | 代码及测试均可定位 | 零收集不通过 | 未执行不能填 0 | 通过、失败、受阻、未执行或待手测 |

**回交标准**　能修复的问题继续修，能完成的独立任务全部完成后交回。仍缺 Mac、真实 2.6.4 样本、专项准入或用户手测时，明确“可复审，部分待验证”。若候选无法启动或没有新产物，明确“暂不可手测”。最终回复列结果文件、提交范围、实际候选和指纹、失败与受阻项、原会话重点复审位置。不得以评审批准替代运行结果。
