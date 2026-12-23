# OpenCode Windows 与 macOS 逐功能兼容及原生操控实施计划

> **给执行主会话**　设计已确认。由用户另开持续模式主会话，按 `superpowers:subagent-driven-development` 分派，或用 `superpowers:executing-plans` 逐项推进。只有主会话使用持续模式，子代理不得创建、调用或转派下级代理。执行提示词见第 4 节，手测另见[用户手测清单](../acceptance/2026-12-20-opencode-windows-macos-manual.md)。

**目标**　两端按操作和对象独立判定兼容性。Windows 正常托管升级解除固定构建匹配。macOS 保留 H02 适用范围，只给已证原窗开放兼容操作。交付可复核的本地候选、自动化结果、待验证项及手测入口。

**架构**　Rust 共用操作契约、对象状态、结果回读和拒绝规则，各平台独立核实原窗。视图、入口、队列认领和最终派发核对同一目标、能力修订和对象修订。手机按后端裁决呈现，可能已派发的动作只读核对。

**技术栈**　Tauri 2、Rust、Axum、SQLite、React 19、TypeScript、Vitest、Testing Library、pnpm、Windows 原生集成测试、macOS H02 和 Unix 桥隔离测试。

---

## 1. 执行边界与文件分工

2026-12-20 用户同意按[双平台主设计](../specs/2026-12-20-opencode-windows-macos-per-op-admission-design.md)改写计划，这一裁决覆盖设计稿原有的待审标注。本计划是本次实施的唯一执行入口。共同约束遵循[项目总规 D23、D24](../../MASTER-PLAN.md)。[原 Windows 设计](../specs/2026-12-19-opencode-windows-per-op-admission-design.md)仅补充 Windows 细节。产品源码基线为 `ffa43fcb`，当前工作区起点为 `0da7bd9a`，开工必须另记实际 HEAD。

- **Windows** 仅 `managed + registered` 可取得新写权。保持 TCP 双向归属、命名管道实时确认和同连接终验。缺失、失败或未知时停写。手动 `--server` 两种形态均不可取得生产写权。
- **macOS** 保留已证 v2.2.5 组合的托管与原有本机显式连接范围、服务冲突拒绝和 H02。Unix 桥只作服务侧旁证，单独成功不能放行，单独缺席不新增封禁。可信身份发生冲突必须停写。v2.5.1 arm64 仅为待验候选，本轮不直接新增登记，不把其他形态和架构一并放开。
- **两端** 必需的原窗实时确认失效时停写。只缺规则回读时仅隐藏「永久允许」。原属主能核实的纯本地暂停、未发撤回及只读核对不借用远程写权。
- 无法确认待答或审批状态时，暂缓发送、重绑及依赖待办的本地插队。仅缺答题提交能力且无阻塞待办时，普通发送仍可用。
- 能力不兼容、未确认、对象不适用时隐藏动作。已支持但暂不可执行时置灰。两类插队分别按原队列行显示，不增加常驻插队键。

仅改已打开的 OpenCode 原生会话。保留新建、首句、历史恢复、系统关窗、其他工具及既有非目标平台边界。禁止复活旧写、屏读注入、无头代投，禁止改 `docs/MASTER-PLAN.md`。不凭第二轮手工加载结果改插件安装布局。

### 执行、交付与人工验收的分工

1. **执行 Agent** 负责双平台源码、回归测试、可达环境中的实际运行、独立内部复核、生成无测试注入的候选和执行报告。没有 Mac 时仍须写完 macOS 生产接线和测试，完成能在本机执行的共同层验证，交付在 Mac 上复跑的确切命令。不要把 macOS 缩成旧逻辑回归。
2. **用户** 在同一候选上走手测清单。自动化不能代填用户观察。没有单独授权时，执行 Agent 不在日常会话、真实项目做业务写入，不调用真实模型或批准持久权限。测试中仅使用隔离数据、合成服务与原有测试设施。
3. **原设计会话** 在执行结果交回后复核代码和证据，可与用户手测并行。执行 Agent 不代替外部复审给出最终签收，不自动给其他会话发消息。交付后无需等用户手测或本会话回复。
4. **完成状态** 逐项用「通过／失败／受阻／未执行／待用户手测」并附证据。能修复的问题继续修，确实缺少环境或授权时继续做其余工作。可以交付部分验证的候选，不能把它标成双端全部通过。

### 文件地图

下文 `N/` 表示 `src-tauri/src/services/opencode_native/`，`R/` 表示 `src-tauri/src/remote/`，`D/` 表示 `src-tauri/src/database/`，`I/` 表示 `src-tauri/tests/`，`M/` 表示 `src/mobile/`，`V/` 表示 `tests/mobile/`。位置以函数名为准，行号取自基线。

| 任务 | 生产文件及职责 | 测试或交付物 |
| --- | --- | --- |
| T0 | 核实两端基线、建立共用契约样本和隔离测试条件 | `I/opencode_native_windows_first_send.rs` 的测试夹具分流，`N/windows_projection.rs` 的 debug 测试状态清理，新增 `I/fixtures/opencode-native/per-op-full.json` 合成正例，`I/opencode_native_remote.rs` 的隔离对照 |
| T1 | `N/contract.rs`、`N/types.rs`，新增 `N/contract/operation.rs`，分解实际使用的契约 | `N/contract.rs` 的 tests 模块和 `I/fixtures/opencode-native/per-op-full.json` 的内存变体。`I/fixtures/opencode-native/openapi.contract.json` 保留作旧基线 |
| T2 | `N/windows_admission.rs`、`N/windows_projection.rs`、`N/projection.rs`、`N/client.rs`、`N/outbox.rs`、`R/mod.rs`，拆除固定构建门 | `N/windows_projection_tests.rs`、`N/windows_admission.rs` 内测、T0 夹具 |
| T2M | `N/attribution_evidence.rs`、`N/binding_gate.rs`、`N/projection.rs`、`N/actions.rs`、`D/dao/opencode_pinned_windows.rs`、`R/opencode_native.rs`，macOS 只读预检和 H02 终验分离 | `I/opencode_native_remote.rs`、`I/opencode_pin_readonly.rs`、归属与门内测 |
| T3 | `N/projection.rs`、`N/windows_projection.rs`、`N/types.rs`、`R/api.rs`、`R/opencode_native.rs`，分项投影和预检 | `N/windows_projection_tests.rs`、T0 两端夹具、`I/opencode_native_remote.rs` |
| T4 | `N/outbox.rs`、`N/types.rs`、`N/projection.rs`、`N/windows_projection.rs`、`N/actions.rs`、`N/client.rs`、`R/opencode_native.rs`、`R/api.rs`、`D/dao/opencode_actions.rs`、`D/dao/opencode_outbox.rs`、`D/schema.rs`、`D/migration.rs`，冻结并复核能力和原对象修订 | `N/windows_write_transport_tests.rs`、`I/opencode_native_windows_revoke.rs`、`I/opencode_native_remote.rs`、`I/opencode_attachment_binding_regression.rs`、T0 夹具 |
| T5 | `N/actions.rs`、`N/projection.rs`、`N/forms.rs`、`N/client.rs`、`N/windows_admission.rs`、`N/attribution_evidence.rs`、`D/dao/opencode_actions.rs`、`D/schema.rs`、`D/migration.rs`，核对结果并持久化已证实的语义反例 | `N/actions.rs` 内测、T0 夹具、`I/opencode_attachment_binding_regression.rs`、`I/opencode_native_remote.rs` |
| T6 | `N/actions.rs`、`N/outbox.rs`、`D/dao/opencode_outbox.rs`、`D/schema.rs`、`D/migration.rs`，持久化派发条件及队列行权限 | DAO 内测、T0 夹具、`I/opencode_native_windows_phase3_fixup.rs`、`I/opencode_native_remote.rs` |
| T7 | `M/opencodeNativeApi.ts`、`M/api.ts`、`M/useOpenCodeNative.ts`、`M/OpenCodeQuestionGroupCard.tsx`、`M/OpenCodeNativePanel.tsx`、`M/OpenCodeNativeQueue.tsx`，`src/i18n/locales/zh.json`、`src/i18n/locales/en.json`，新增 `M/opencodeOperationState.ts` | 新增 `V/opencodeOperationState.test.ts`、`V/OpenCodeMacAdmission.test.tsx`，更新 T7 列出的原生组件测试 |
| T8 | `M/MessageComposer.tsx`、`M/OpenCodeNativePanel.tsx`、`M/RemoteSettings.tsx`、`src/i18n/locales/zh.json`、`src/i18n/locales/en.json` | `V/OpenCodeNativePanel.test.tsx`、`V/RemoteSettings.test.tsx`、`V/MessageComposer.test.tsx` |
| T8M | 核实 `N/bridge.rs`、`N/bridge_install.rs`、`N/bridge_unix.rs`、`N/plugin.mjs` 及 `src-tauri/src/monitor/opencode_tui_route.mjs` 的交付形态与证据边界 | `N/bridge_install.rs` 增加隔离布局回归，现有桥测试及单列的候选证据 |
| T9 | 两端验收、可复现候选及回交 | 新增 `docs/engineering/acceptance/2026-12-20-opencode-windows-macos-results.md`。按实测更新 `docs/engineering/specs/opencode-native-control.md` 的现状说明，用户手测表保持空白 |

执行顺序为 T0 → T1 → T2 → T2M → T3 → T4 → T5 → T6 → T7 → T8 → T8M → T9。两端身份判据独立，共享大文件串行编辑。T4 冻结修订，T6 延伸到回合与本地队列。严禁单独发布中间提交。每项先验证已接通部分，跨层证据在 T9 用同一候选重验。

仅主会话调度。按仓库与用户的角色约定，分派前告知任务和角色，创建时显式使用已登记的 `agent_type`、优先 `fork_turns="none"`，核对运行信息，不覆盖模型或强度。常规实施由 `worker` 完成，独立 `reviewer` 核对需求及回归。T2、T2M、T4–T6、T8M 及整体由 `reviewer_senior` 复核权限、并发与一致性，`verifier` 独立验收。返工和复审沿用原角色会话。实施者不得兼任复审。

### 执行约定

- 每次只给实施者一个任务和对应验收编号。按下列断言逐个写失败测试、复现、最小改动、复跑、复审。示例代码在指定上下文内使用，新增行为测试名带 `per_op_` 或 `逐操作` 便于核对收集情况。禁止以编译错误、零用例或缺依赖作为预期失败。
- Windows 命令在仓库根目录 PowerShell 执行。标为 macOS 的 shell 命令在同一候选的 Mac 仓库根目录执行，每个代码块从根目录重新开始。Rust 命令均使用 `--locked`。集成测试的 `opencode-coordinator-tests` 只用于 debug 隔离测试，不进入生产构建。每次记录命令、命中用例名、通过／失败／忽略数与提交号。下方各任务的测试命令在最小改动前后各执行一次，保留失败原因和通过结果。T0 和 T9 为基线及验收任务，无需人为制造失败。
- 每项验收通过后用 `git add -p` 选择本任务的改动块，新文件单独按完整路径暂存，执行 `git diff --cached --check` 和 `git diff --cached --stat`，确认不存在用户改动后执行任务末尾的本地提交命令。不得推送、发布或改动其他工作区。不把含有人机凭据、日常会话内容的日志入库。
- 先记用户现有修改和未跟踪文档、技能的路径及摘要。不要覆盖、清空、暂存或捎带这些文件。已有暂存项用路径限定提交，工作区有用户改动不等于阻塞。若 Git 无提交身份，使用执行环境既有的合法临时提交身份或保留工作区变更并提供补丁，不修改全局配置、不冒用用户身份。
- 长任务在执行报告中按任务记录最近通过项、实际提交、失败命令及下一步。恢复时先核实当前差异与检查点，不重复提交、不重放业务操作。未经单独授权不发布、不推送、不安装到日常环境。禁止运行 `bridge_unix.rs` 内的 `live_tests` 或全量 `--ignored`，其中包含真实消息和模型调用。

## 2. 分项任务

### T0　双端基线、共享正例与 Windows 夹具分流

- [ ] 先读 `AGENTS.md`、`.agents/skills/cli-native-capability-probe/SKILL.md` 和主设计。记录分支、基线、已有改动。先记录 `git status --porcelain=v1 -uall` 和 `git diff --cached --name-only`。两端均使用隔离 home、临时数据库、合成窗口和回环服务。Windows 另用测试管道，macOS 使用隔离观察器和 Unix 套接字，不接触日常服务。
- [ ] 在安装前核对 Node 满足 `package.json`，按 CI 的 pnpm 11 与仓库锁文件安装。先构建移动端，再列出 Windows 测试。

```powershell
git status --short --branch
git rev-parse HEAD
node --version
pnpm --version
rustc -vV
pnpm install --frozen-lockfile
pnpm build:mobile
cargo test --manifest-path src-tauri/Cargo.toml --locked --features opencode-coordinator-tests --test opencode_native_windows_first_send -- --list
pnpm exec vitest run tests/mobile/OpenCodeNativeGatePresentation.test.tsx tests/mobile/RemoteSettings.test.tsx
```

- [ ] Mac 基线用以下命令核实实际收集。记录 `gate_semantics_admission_rejects_unregistered_build_before_probe`、`gate_pass_round_lets_paired_send_through`、`gate_pinned_pid_or_boot_replacement_rejects_new_writes`。阅读 `I/opencode_native_remote.rs` 中 `Fixture::new_with_gate` 的模拟窗口及测试证据来源。这些用例只能验证执行链，不代表新构建真机可写。

```sh
git rev-parse HEAD
git status --short --branch
pnpm install --frozen-lockfile
pnpm build:mobile
cargo test --manifest-path src-tauri/Cargo.toml --locked --features opencode-coordinator-tests --test opencode_native_remote -- --list
```

- [ ] 在 `I/opencode_native_windows_first_send.rs` 的 `start_case_inner` 和 `set_windows_operation_evidence_for_tests`（约 2297、2424 行）处，将现有函数体移到 `start_case_with_policy`，保留原参数和返回类型，末尾增加 `policy: AdmissionFixture`。原函数使用 `Injected` 调用它。仅在 `Injected` 下安装测试准入结果。新增以下入口，保留真实身份、桥和 TCP 核验。

```rust
#[derive(Clone, Copy, PartialEq, Eq)]
enum AdmissionFixture { Injected, Production }

async fn production_case(case: Case) -> FirstSendFixture {
    start_case_with_policy(case, false, true, false, true, false,
        AdmissionFixture::Production).await.0
}

#[tokio::test]
async fn per_op_view_is_read_only() {
    let _serial = fixture_serial_guard().await;
    let f = production_case(Case::RegisteredA).await;
    assert!(!f.binding_token.is_empty());
    assert_eq!(f.service.writes(), 0);
    assert_eq!(f.service.prompt_posts(), 0);
}
```

- [ ] 为 `Production` 建立完整合成正例。复制精简契约到新增的 `per-op-full.json`，保留旧夹具。按 `SendService` 约 451–490 行从 `product-openapi-2.2.5.json` 合并会话、模式读写和引用组件。上方布尔参数依次为 reconnect、agents、disk、writable_agents、arm_stop，已同时开启模式读写。按 `N/actions.rs` 的 `openapi_with_saved_readback` 补上保存规则查询、项目参数和结果字段。核实决定枚举含 `always`，prompt 的 `files.items` 明确声明字符串 `uri` 与 `name`。确保 DELETE、PATCH 的方法、参数和响应与接收端一致。该文件供共用契约单测与两端新增正例复用。Windows 的 Production 仅表示不注入准入结果，服务仍为合成。macOS 在新增隔离路由用例按需载入，不改旧的缺能力对照。让服务端每次 GET 返回同一受锁契约的当前副本，允许在测试屏障处切换。
- [ ] 给合成服务补全实际结果。永久批准后才写入测试项目的 `saved_permissions`，按 `projectID` 查询。模式切换后由下一回合返回选中的主智能体。上传后以 `prompt_file_bytes` 比对原字节。结合 T1、T5 先证明每项正例可用且产品路由实际生效，再删除一个必要条件做反例。
- [ ] 在 `N/windows_projection.rs` 的测试特性内增加清理与断言，确保独立 Hub 的 `windows_send_test_evidence` 和进程共享的 `windows_local_queue_test_evidence()` 均为空。全程持有 `fixture_serial_guard`，不得向普通构建暴露清理接口。给 `Injected` 使用的旧测试区分「指定允许集合」和「无注入」。若原测试明确只允许部分操作，未列项不得意外从新生产规则补获写权。测试进程内的显式连接正例只作隔离回归，不能计入生产准入。运行下列命令。

```powershell
cargo test --manifest-path src-tauri/Cargo.toml --locked --features opencode-coordinator-tests --test opencode_native_windows_first_send per_op_view_is_read_only -- --test-threads=1
```

**验收 A00**　Windows 测试清单含 `windows_first_send_registered_a_is_confirmed_through_product_route_once`。Mac 清单应包含上列 3 个用例，缺机器独立记受阻。Windows 过滤命令恰好运行 1 项、通过 1 项，准备阶段业务写入 0。报告分列模拟服务、使用生产规则的隔离测试和真实 OpenCode 三种证据。已有失败先记录基线，不用修改期望来消除。
- [ ] 提交 `git commit -m "test(opencode): isolate Windows production admission fixtures"`。

### T1　共用契约分析，分开记录平台语义证据

- [ ] 在 `N/contract.rs` 现有 tests 模块增加下列用例。先让 `evaluate_operation_contract` 的 `operations` 沿用当前 `evaluate_contract`，以基线的旧耦合复现失败，再逐条替换。两端共享相同输入的结构判定。每个平台自身的行为证据、身份、临时状态留到下一层，不在解析器按版本分叉。

```rust
#[test]
fn per_op_queue_does_not_require_steer() {
    let mut doc = fixture("per-op-full.json");
    let before = super::operation::evaluate_operation_contract(&doc);
    assert!(before.steer && before.attachments);
    assert!(allowed(&before.operations, NativeOperationId::PromoteInbox));
    doc["components"]["schemas"]["Session.Inbox.Delivery"]["enum"] = json!(["queue"]);
    let prompt = &mut doc["paths"]["/api/session/{sessionID}/prompt"]["post"]
        ["requestBody"]["content"]["application/json"]["schema"];
    prompt["properties"]["delivery"]["enum"] = json!(["queue"]);
    let facts = super::operation::evaluate_operation_contract(&doc);
    assert!(allowed(&facts.operations, NativeOperationId::Send));
    assert!(!facts.steer);
    assert!(!allowed(&facts.operations, NativeOperationId::PromoteInbox));
}
```

- [ ] 在 `N/contract.rs` 挂载 `pub(crate) mod operation;`。在子模块定义如下只读输出，使用父模块的 `operation`、`resolve`、`request_schema`、`success_json_schema` 和 `correlation_id_gaps`。内部传值始终保留实际投递形态。

```rust
pub(crate) struct OperationContract {
    pub operations: super::Capabilities,
    pub attachments: bool,
    pub steer: bool,
    pub forms_readable: bool,
    pub permissions_readable: bool,
}

fn supports_delivery(schema: &serde_json::Value, word: &str) -> bool {
    schema.get("type").and_then(|v| v.as_str()) == Some("string")
        && schema.get("enum").and_then(|v| v.as_array())
            .is_some_and(|words| words.iter().any(|v| v.as_str() == Some(word)))
}
```

- [ ] 实现 `evaluate_operation_contract(doc: &serde_json::Value) -> OperationContract`。基于实际请求解析投递枚举，分别检查 `queue` 与 `steer`。普通文字只依赖能写入的正文、投递、关联 ID、可解析受理响应和正式消息回读。检查附件的文件数组与实际文件对象字段。不能仅靠同名组件或宽松的额外字段策略推断支持。未知响应枚举会使实际解码失败时，关闭使用该解码器的操作。
- [ ] 对每个操作枚举实际发送的路径／查询参数与必填字段，检查本地引用解析、类型、约束、允许值、成功响应和回读。新增客户端不能提供的必填字段时只关闭依赖方。列表按消费项验证。单独判断 `once`、`reject`、`always`、整组表单、停止、模式读写、原生 DELETE 与 PATCH。永久规则必须能按 `projectID` 查询并读回 `action/resource/projectID`。收件箱改投还要验证 PATCH 请求能设置 `steer`。
- [ ] 以 T0 完整合成正例为母本，先断言所测能力为真且删除点存在。用内存副本逐个移除 `steer`、`files`、`/api/permission/saved`、表单 reply、模式写入和关联 ID 回显。逐个增加描述、无关可选字段及无法提供的必填字段。每次将改变前后的可用键集合做差，断言无关能力完全相同。为 `foreign_delivery_word_closes_send` 增加双端对照，区分请求中新增可忽略值与实际消费的响应变体。新增 `move` 等内部项不可操作，`external` 等未知题型只影响命中的题组。保留旧用例的解码安全目标，按实际依赖修正旧的全局联动预期。

```powershell
cargo test --manifest-path src-tauri/Cargo.toml --locked --lib opencode_native::contract:: -- --test-threads=1
```

**验收 A01**　上述变体全部被收集且通过。仅缺插队时普通发送仍通过，仅缺保存规则时一次允许和拒绝均通过。缺少关联 ID 回读时拒绝发送，停止、审批、答题的独立结果不变。只改说明和无关可选字段时可用集合不变。
- [ ] 提交 `git commit -m "feat(opencode): evaluate shared operation contracts independently"`。

### T2　Windows 解除历史构建匹配，保留原窗与桥确认

- [ ] 在 T0 夹具新增以下测试，另用两个显式形态跑同一读取。旧代码在托管 A 返回 `allowed=false`，先保存这一失败。为新测试选用真实可读取但与 v2.4.3 不同的两个进程指纹，断言不依赖测试登记。

```rust
#[tokio::test]
async fn per_op_unregistered_managed_view_allows_queue() {
    let _serial = fixture_serial_guard().await;
    let f = production_case(Case::RegisteredA).await;
    let view = wait_view(&f.app, &f.home, &f.sources, &f.session_id).await;
    let evidence = &view["windowsAdmissionEvidence"];
    assert_eq!(evidence["bridge"], "confirmed");
    assert_eq!(evidence["ownership"], "verified");
    let send = evidence["operations"].as_array().unwrap().iter()
        .find(|op| op["operation"] == "send").unwrap();
    assert_eq!(send["admissionRecorded"], false);
    assert_eq!(send["allowed"], true);
    assert_eq!(f.service.writes(), 0);
}
```

- [ ] 在 `N/windows_admission.rs` 的 `hub_decision_with` 前分离构建事实完整性。下列函数只做必要条件检查。保留原 PID、创建代次、选窗、平台、进程互证，另由调用方确认设备、桥、路由和契约。

```rust
fn complete_digest(s: Option<&str>) -> bool {
    s.is_some_and(|s| s.len() == 64 &&
        s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
}
fn tracked_managed_target(f: &WindowsHubFacts<'_>) -> bool {
    platform_word() == "windows" && f.launch_form == Some(LAUNCH_MANAGED)
        && f.service_topology == "registered" && f.selected_window_unique
        && f.window_pid != 0 && f.window_creation != 0
        && f.service_pid != 0 && f.service_creation != 0 && f.service_creation_matches
        && complete_digest(f.tui_sha256) && complete_digest(f.service_sha256)
        && complete_digest(f.contract_sha256)
}
```

- [ ] 保留 `registry` 和 `local_queue_registry` 作为历史事实来源。分开输出历史命中与本次兼容结论。主表九项及三种本地形态逐项匹配 T1 的事实，未识别的操作默认拒绝。只读不依赖写表。更新 `windows_admission_rejects_every_unregistered_combination` 的含义，继续断言未登记不算历史命中，另断言不会因此拒绝兼容的新构建。
- [ ] 核对 `windows_native_entry_available`、`windows_text_send_supported`、`R/mod.rs` 的监听启动和 `N/outbox.rs` 的 worker 启动。移除 `registry().is_empty()` 对启动的影响，保留工具开关、监听代次与 worker 生命周期。启动成功不授予业务写权。保留 `N/discovery.rs` 的服务登记与 `/api/info` 实时一致性核对。
- [ ] 同时改 `windows_hub_scope`、`windows_write_admitted`、`windows_write_admitted_local`、`windows_view_route_status` 和 `windows_admission_evidence` 的输入，确保只读预检和写时判断共用当前窗口事实。桥缺失或未确认时不能出现任何远程可写位。测试注入只存在于原 debug 隔离边界。
- [ ] 搜索 `rg -n 'evaluate_contract\(' src-tauri/src/services/opencode_native`。把 Windows 路径中影响授权的旧判定统一切到 T1，包括 `windows_projection.rs` 约 3392、3593、3814、4034、4233、4439、4986、5407、5803 行的入口、冷恢复、读取、证据和最终连接，以及 `client.rs` 约 852 行 `seal_windows_action`。共用入口统一转 T1 的契约函数，Windows 特有的同连接终验仅用于该平台，不让旧的 queue/steer 联动在最后一步重新拒绝普通发送。更新 `windows_send_entry_is_available_when_admission_registry_is_nonempty`，覆盖没有历史条目也能启动的情形。

```powershell
cargo test --manifest-path src-tauri/Cargo.toml --locked --lib windows_admission
cargo test --manifest-path src-tauri/Cargo.toml --locked --features opencode-coordinator-tests --test opencode_native_windows_first_send per_op_ -- --test-threads=1
```

**验收 A02**　分别替换 TUI 指纹、服务指纹、两者和规范化摘要，四组兼容输入都可通过。逐一模拟任一指纹缺失、桥缺席／失败、创建时间漂移、连接归属不符、手工外接两种拓扑时，所有远程写均为 0。未选窗的同 SID 双窗不得自动决定目标，明确选中一窗时另一窗写入为 0。
- [ ] 提交 `git commit -m "feat(opencode): separate live Windows admission from build history"`。

### T2M　macOS 原窗预检与写前 H02 分开

- [ ] 在 `I/opencode_native_remote.rs` 复用 `Fixture::new_with_gate`、`gate_arm` 及 `gate_semantics_admission_rejects_unregistered_build_before_probe`。先补下列只读断言。用 `set_gate_binary_sha`、`set_gate_service_sha` 分别模拟仅变更窗口程序、仅变更服务和两者均变，不能把模拟构建结果当作产品证据。T3 发布决策后增加对应按钮判定，T4 接入修订后更新测试请求。

```rust
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn per_op_mac_read_never_starts_echo() {
    let f = Fixture::new_with_gate(Switch::On, gate_arm()).await;
    f.peer.arm_gate_ack(GATE_LOCKED_PID, None);
    let probes = f.peer.probe_writes();
    let writes = f.peer.prompt_writes();
    for _ in 0..2 {
        let (status, view) = f.view("ses-1").await;
        assert_eq!(status, 200);
        assert_eq!(view["route"], "opencode_native");
        assert_eq!(f.peer.probe_writes(), probes);
        assert_eq!(f.peer.prompt_writes(), writes);
    }
}
```

- [ ] 在 `N/projection.rs` 的 `view_and_claim_bound`、`view_ownership_for`、订阅和发送预检中，复用只读事实查服务身份、当前已选窗和进程创建身份、插件 boot、作用域、路由与既有 `attribution_evidence::admitted`。明确用户选择的原窗必须唯一，不允许只凭 SID 挑最新窗口。只读预检只给出“允许发起核验”，不得执行 `verify_with_locked`、创建 P 或改标题。检查 `claim && verified` 的分支，防止新预检结果令 GET 意外进入写权链。
- [ ] 在 `verify_write_authority_using` 保留 `verify_service_preconditions`、一次锁窗、`reject_reloaded_window`、`admit_semantic_evidence_for_window`、`verify_with_locked` 和 ACK 后终验。保持原预留前、派发权前两道检查。按实际目标核验每轮标识、PID、插件 boot、10 秒期限和同一服务，最后一次网络读取后再查原进程创建身份。保留单轮串行与预算。桥单独成功不能取代 H02。桥不在时不新增一刀切拒绝。若同一目标的可信代次或作用域明确冲突则拒绝。设备、窗口、服务或监听变更立即使旧证据失效。
- [ ] 在原窗退出、同 PID 换 boot、同一会话双窗、同一会话分连 A/B、共享库双桥同答、旧服务存活、重选与队列冷恢复各做一正一反对照。区分「窗口已明确选择后浏览别的会话」和「原窗退出或换代」。保留原生产多服务冲突拒绝，不能用实验并存结果授权。失去原窗不得自动切换到另一窗。
- [ ] 保留 `N/attribution_evidence.rs` 的双构建指纹、平台与启动形态匹配。未覆盖构建在创建探针之前返回可诊断的 `OC_GATE_SEMANTICS_UNPROVEN`，已授权读取、既有动作只读核对和安全本地处置不受影响。不得复制报告里的 SHA 获得放行。下列命令在 macOS 运行。

```sh
cargo test --manifest-path src-tauri/Cargo.toml --locked --features opencode-coordinator-tests --test opencode_native_remote gate_ -- --test-threads=1
cargo test --manifest-path src-tauri/Cargo.toml --locked --features opencode-coordinator-tests --test opencode_native_remote per_op_mac_ -- --test-threads=1
cargo test --manifest-path src-tauri/Cargo.toml --locked --features opencode-coordinator-tests --test opencode_pin_readonly -- --test-threads=1
cargo test --manifest-path src-tauri/Cargo.toml --locked --lib opencode_native::binding_gate -- --test-threads=1
```

**验收 A15**　预检、打开、重复刷新、订阅重连均为 0 次探针写和 0 次业务写。未登记组合的新写为 0 探针、0 新业务动作行、0 新队列项、0 业务派发。已登记与未登记使用同一个契约作对照。无效、错窗、过期或迟到 ACK 被接受 0 次。原窗消失时自动换窗 0 次。已登记普通托管和当前已支持的显式连接分开统计，成功的合法发送正式落账 1 次。
- [ ] 提交 `git commit -m "feat(opencode): separate macOS read eligibility from live window verification"`。

### T3　统一视图、发送预检和局部读取失败

- [ ] 用 T0 的 `SendService` 单独令消息、模式列表、inbox、待答、待审批分别返回 500、错误结构和合法空列表。在 `N/projection.rs` 约 7268–7341 行验证旧的 `await?` 会丢视图。保留跨会话 ID、目录或项目冲突拒绝整包的测试。
- [ ] 在 `N/types.rs` 定义双端共用的逐项裁决。由 `NativeRouteView` 返回 `operationDecisions`，原 `capabilities` 保留旧键并同步 `allowed`。保留 Windows 的 `windowsAdmissionEvidence.operations` 原有 13 项及脱敏字段，旧登记命中只作诊断。新增 `macosAdmissionEvidence`，单列观察器状态、H02 适用性、最近一次同目标核验结果及 Unix 桥状态，不输出可重放标识。公开结果分开包含 `attachments`、`steer`、`prioritize_outbox`、`rebind_outbox`、待答与待审批独立读状态及逐行适用操作。兼容性描述本项能否支持，`allowed` 仅表示当前可以发起，写时仍必须再核验。

```rust
#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Compatibility { Supported, Unsupported, Unknown }

#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OperationDecision {
    pub compatibility: Compatibility,
    pub allowed: bool,
    pub reason_code: Option<String>,
}
```

- [ ] 由 `windows_readonly_core` 对一次读取只采用同一份契约，避免把共享 `Source.capabilities` 的旧数据和新窗口证据拼接。在 `RawSnapshot`、`DispatchSnapshot` 及公开视图传递分项读取状态。inbox 失败不代表撤回成功，消息失败不代表空闲，待答与审批失败不代表已经定案。历史可信内容仅在目标一致时标记为旧数据，不能用作写依据。
- [ ] macOS 从 `N/projection.rs` 的 `refresh_raw_pinned`、`dispatch_snapshot_pinned`、`reread_dispatch_pending` 直到 `R/opencode_native.rs` 的 `native_view_with` 核对同一目标。拆开 `ReadPending` 汇总对表单与审批的强联动，保留真正的待办保护。更新普通 GET、`R/api.rs::session_send_info`、事件刷新和队列行的共享输出。避免把 Windows 独有的读取分支或写入证据作为 Mac 默认值。
- [ ] 对比 `R/api.rs` 约 5280 行的 send-info、`R/opencode_native.rs` 的 view、逐窗更新订阅和动作执行结果。`injectable` 只表达纯文字发送，`nativeOwned` 与公共归属对齐。按每个请求的允许值和每个队列项状态收窄可执行操作。因缺能力拒绝使用契约原因，避免误报窗口归属未证。
- [ ] 在两端已证可发起核验的投影测试中对同一实例作如下断言，分别验证缺表单提交接口和待答列表失败。把 `expected` 作为表驱动参数传入，前者为 `true`，后者为 `false`。

```rust
fn check_pending_projection(view: &serde_json::Value, expected: bool) {
    assert_eq!(view["capabilities"]["send"]["allowed"], expected);
    assert_eq!(view["capabilities"]["answer_group"]["allowed"], false);
    assert_eq!(view["capabilities"]["permission_once"]["allowed"], true);
    assert_eq!(view["bindingRequired"], false);
}
```

```powershell
cargo test --manifest-path src-tauri/Cargo.toml --locked --features opencode-coordinator-tests --lib opencode_native::projection -- --test-threads=1
cargo test --manifest-path src-tauri/Cargo.toml --locked --features opencode-coordinator-tests --test opencode_native_windows_first_send windows_pending_scope_ -- --test-threads=1
cargo test --manifest-path src-tauri/Cargo.toml --locked --features opencode-coordinator-tests --test opencode_native_windows_first_send per_op_ -- --test-threads=1
```

- [ ] 同步更新 `I/opencode_native_windows_first_send.rs` 的历史诊断断言、`I/opencode_native_remote.rs` 的 `per_op_mac_projection_` 用例。对已登记 Mac 预检，断言 `allowed` 可为真且本次真实 ACK 状态仍为未执行。对未登记 Mac，断言读能力可保留、各项远程写为 false。运行 macOS 定向测试。

```sh
cargo test --manifest-path src-tauri/Cargo.toml --locked --features opencode-coordinator-tests --test opencode_native_remote per_op_mac_projection_ -- --test-threads=1
```

**验收 A03**　五个读源分别故障时，其余无依赖的区块仍可读。不能把部分读失败上报成整页失联。待办未知或已读到阻塞项时，文字发送、带附件发送、暂停下新入队、重绑和依赖待办的本地插队均为 0，原草稿保留。T3 断言视图状态，T5、T6 分别核实服务端和队列计数。可信恢复后只更新按钮，新增 POST、PATCH、DELETE 均为 0。同一窗口同一时刻预检和正式视图对文字发送结论一致。
- [ ] 提交 `git commit -m "feat(opencode): project shared operation states with platform evidence"`。

### T4　从点击前到最终写出锁定同一轮依据

- [ ] 以 `windows_preclaim_disconnect_rejects_without_native_write`、`windows_same_pid_plugin_boot_change_rejects_old_binding_without_native_write` 和 `N/windows_write_transport_tests.rs` 的受控屏障为基础，在 view 后、预留后和实际写连接建立后分别更换契约或服务。覆盖内容仍兼容但本次已变的情况，先复现旧页面缺少修订约束。
- [ ] 在双端视图增加 `capabilityRevision`。以服务端持有的窗口绑定、设备、监听代次、服务创建身份、项目/目录、路由版本、双构建指纹、规范化契约摘要及准入规则修订关联一个不透明标识。相同事实的重复读取不得轮换标识。不要把轮询次数、时间戳或普通消息更新并入修订。沿用现有绑定机制，不将桌面凭据发给手机。
- [ ] **另锁定操作对象。** 后端为当前忙碌回合和每个原生 inbox 条目返回 `objectRevision`。前者绑定会话及忙碌回合标识，后者绑定条目 ID、原内容、投递状态和修订，随对象变化失效。不具备可靠对象依据时不开放该动作。本地队列行需单独携带下述原行修订，审批与答题保留原请求／题组上下文令牌。停止、原生撤回、原生改投及会中断当前回合的本地插队使用独立请求头 `x-opencode-object-revision`，保持 `StopSessionPayload` 和 `RetractPayload` 的原有正文。后端从原视图校验该值与目标及允许动作的关联，在预留前与最终写出前分别复核，不能把点击后读到的新对象当成用户选择的原对象。本地插队同时冻结原行修订及用户确认时的忙碌回合修订。原生改投若会打断当前回合，条目修订也须绑定所见回合。
- [ ] **本地队列原行校验。** 在 `N/outbox.rs` 的 `OutboxView` 暴露 `rowRevision`，由服务端绑定原属主、作用域、原动作 ID、目标路由、行状态及冻结载荷版本。只给可核实原行发放。`OutboxRetractPayload` 的 `targetActionId` 单独不足以证明原行未变。本地插队同时带回原回合的 `x-opencode-object-revision` 与原行的 `x-opencode-outbox-row-revision`，重绑、按行撤回及编辑撤回携带后者。以同一目标和意图校验所有必需修订，在实际认领事务中比对原行。纯本地撤回仅依赖属主、作用域和原行依据，服务离线时不引入 H02 或远程查询。暂停及恢复保留 `expectedRevision`。丢失或过期的原行依据要求刷新，不能补签。
- [ ] 约定请求头 `x-opencode-capability-revision`。在 `R/opencode_native.rs` 的动作入口和 `R/api.rs` 的附件签发入口读取一次，Windows 随原请求传入 `execute_windows_native_action`、`windows_action_authority_seed` 及上传复核。macOS 传入 `execute_pinned`、预留及派发核验，并覆盖 `R/api.rs` 的原生附件准备。已有动作先按设备、动作 ID 和意图只读匹配。仅对两端新增的远程意图、恢复派发和重绑要求标识，纯本地暂停／撤回以及旧动作核对不依赖新写权。禁止自动拿新视图的修订补旧点击。

```rust
fn same_revision(expected: Option<&str>, current: Option<&str>) -> bool {
    matches!((expected, current), (Some(a), Some(b)) if !a.is_empty() && a == b)
}

#[test]
fn per_op_revision_requires_two_matching_values() {
    assert!(same_revision(Some("r1"), Some("r1")));
    for (a, b) in [(None, None), (None, Some("r1")), (Some("r1"), None),
                   (Some(""), Some("")), (Some("r1"), Some("r2"))] {
        assert!(!same_revision(a, b));
    }
}
```

- [ ] 在首次认领中将「尚无路由」到「本次事务创建同一目标路由」作为唯一受控转换，不能把首次合法写误判过期。在本任务完成 `D/schema.rs`、`D/migration.rs` 及两个 DAO 对冻结依据的增量迁移、事务写入与重启读取。新队列行持久保存原目标、作用域、路由修订、契约摘要和操作对象依据，服务端复核后才允许继续，不能把短期页面标识本身当成冷启动授权。旧行缺证时保留核对及受控本地处置，禁止自动重投。保留 `prepare_windows_dispatch`、`seal_windows_action` 的同一连接、方法、路径、原对象、载荷和契约摘要复核。缺失或漂移时按既有过期错误受控拒绝，写出前已预留的行标记明确未发，写出后只核对。
- [ ] macOS 的原窗冻结依据沿用 `D/dao/opencode_pinned_windows.rs`，不能套 Windows 窗口键。把能力与对象校验安排在可能触发 H02 的入口之前，探针等待、最终服务读取和队列认领之后再分别复核。校验过期的原动作请求保持按原属主的幂等读取。不得用当前路由或新代回执补全旧冻结行。更新 Mac 旧测试的合法请求，在获取原视图处捕获修订，不能用测试默认值绕过。
- [ ] 新建一组 `per_op_object_revision_` 测试。针对停止、原生队列动作和本地插队，在下方助手构造的请求中同时传入原对象的 `x-opencode-object-revision`，普通文字发送只需能力修订。更新合法写测试在取得原视图时保存修订，明确缺失、重复头、错误值、异设备和跨窗用例走未修饰请求。沿用 `post_action_app` 的构造方式，新增下列助手，不能在发送时重新获取当前视图。

```rust
async fn post_at_view(f: &FirstSendFixture, view: &Value, body: String) -> (StatusCode, String) {
    let mut req = opencode_http::req("POST", "/m/api/v1/opencode/actions",
        Some(COOKIE), Some(body));
    req.headers_mut().insert("x-opencode-capability-revision",
        view["capabilityRevision"].as_str().unwrap().parse().unwrap());
    call(&f.app, req).await
}
```

```powershell
cargo test --manifest-path src-tauri/Cargo.toml --locked --features opencode-coordinator-tests --lib opencode_native -- --test-threads=1
cargo test --manifest-path src-tauri/Cargo.toml --locked --features opencode-coordinator-tests --test opencode_native_windows_revoke --test opencode_native_windows_first_send -- --test-threads=1
```

- [ ] 在 Mac 夹具中通过 `per_op_mac_revision_` 覆盖旧视图、原回合换代、同 ID 队列项换修订、ACK 等待期间重选、最后一次 info 等待时退出和上传核验。旧视图在探针前已失效则探针也为 0，等待期间失效则分开记已发生的探针和 0 次业务派发。

```sh
cargo test --manifest-path src-tauri/Cargo.toml --locked --features opencode-coordinator-tests --test opencode_native_remote --test opencode_attachment_binding_regression -- --test-threads=1
```

**验收 A04**　旧页面、接口变更、同端口换代、PID 复用、插件重载、路由被重选、监听变化、Windows 桥掉线、Mac 必需原窗确认失效及设备撤权在写出前均产生 0 次上游业务写。拒绝的上传不生成可消费对象。相同事实反复 GET 后首次合法操作恰好一次。已可能派发时丢回执只查原动作，重复请求引起的额外派发和跨通道重投为 0。同窗同契约下，手机看到回合 A 后切换到 B 或同一队列 ID 从 r1 变为 r2，旧点击产生的 interrupt、PATCH、DELETE 均为 0。本地插队另测原回合不变、原行修订变化和原行未变、原回合变化两种情形，均须 0 中断、0 投递、不改写现存行。缺失、重复或跨对象复用修订同样拒绝。重启后冻结依据一致才能进入后续复核，缺失或不符时业务写 0。旧响应不能改变新目标的按钮或草稿。
- [ ] 提交 `git commit -m "fix(opencode): pin the observed capability revision through dispatch"`。

### T5　按原对象核对写入与回执

- [ ] 在 T0 Windows Production 夹具通过正式路由发一条纯文字。对同一 `actionId` 重复提交，先验证新版本不会被构建表拦截，再验证已经提交的动作不因修订变化重发。故意丢掉第一次回复的变体应仅按原 ID 核对。

```rust
#[tokio::test]
async fn per_op_managed_send_is_delivered_once() {
    let _serial = fixture_serial_guard().await;
    let f = production_case(Case::RegisteredA).await;
    let v = wait_view(&f.app, &f.home, &f.sources, &f.session_id).await;
    let body = send_body(&f.session_id, v["bindingToken"].as_str().unwrap(),
        "act_per_op_send", "isolated-once");
    let before = f.plugin.confirmations();
    for _ in 0..2 {
        let (status, text) = post_at_view(&f, &v, body.clone()).await;
        assert_eq!(status, StatusCode::OK);
        let result = json(&text);
        assert_eq!(result["state"], "confirmed");
        assert_eq!(result["nativeId"], "msg_act_per_op_send");
    }
    assert!(f.plugin.confirmations() > before);
    assert_eq!(f.service.prompt_posts(), 1);
    assert_eq!(f.service.writes(), 1);
}
```

- [ ] 新增 `per_op_managed_without_steer_sends_once`。让服务从完整正例删掉投递和改投中的 `steer` 后重新取得视图，经 T4 请求助手走完整正式路由，断言普通发送 1 次、原消息页新增 1 条、两种原生插队调用均为 0。反向破坏 prompt 的 ID 回显时，直接请求发送被拒且上游写 0，再分别构造合法停止、允许一次、拒绝和题组提交，每项原对象正确生效 1 次。不能只看能力布尔值。
- [ ] 扩展 `pending_write_guard`，同时拒绝不可读和已读到可信阻塞待办的状态。构造「开始时已经阻塞」「预留后、实际认领前出现阻塞」两种时序，各跑审批和待答。对普通文字、带附件、暂停时本地留队、重绑和本地插队逐项断言新增派发 0、可继续派发的新队列项 0、原队列及草稿不丢。原审批或题组仍能提交。阻塞解除后原点击重投 0 次，用户新点击只产生 1 次写入。
- [ ] 在 `N/actions.rs` 的 `pending_write_guard`、操作计划分支（约 7377–7647 行）、`dispatch` 和 `dispatch_readback` 中逐项核对下表。在预留与写出前都复查必要条件，服务端直接请求和 UI 使用相同判据。沿用 `N/budget.rs` 现有前后台预算，不用无界轮询。
- [ ] 扩展 Windows 的 `per_op_` 和 Mac 的 `per_op_mac_effect_` 合成用例，给每行分别注入正常、对象变化、回执丢失三类情况。沿用 `assert_first_send` 中的正式消息页计数和旁观服务计数，不能只比相同文本或响应码。

| 编号 | 操作与必须验证的结果 | 反例及精确预期 |
| --- | --- | --- |
| A05 | 文字、附件。关联 `msg_<actionId>` 在目标正式记录恰好 1 条，旁观服务 0 条。上传准备 0 条消息。文件名、受控对象、字节与冻结批次一致 | 对象被替换、跨窗、超 5 MiB、合计超 20 MiB 或第 11 个文件均不得发消息。恰好达到限制且其余条件合法应通过。不能丢弃附件后改发文字 |
| A06 | 停止、切模式。忙碌原回合最多 1 次 interrupt，肯定响应与原回合结束同时成立才确认。只可在空闲时写当前实例可见的主智能体，并由后续回合或正式记录确认 | 已空闲、写前换回合、状态未知时 interrupt 为 0。写后换回合标记待核对，不再请求。上游只接受会话 ID，不能承诺消除最后检查至处理间的竞态。模式忙时写入为 0，未读到实际模式时只显示待确认 |
| A07 | 答题、允许一次、拒绝。逐一校验原设备、题组或请求 ID、内容版本、合法选项和决定范围。一次提交整组，正式答案或原请求的决定与提交一致 | 未知题型、漏必答、上下文变化、桌面先答／先批时手机新增写入为 0。不能把丢回执、列表缺席或另一请求的决定判为成功 |
| A08 | 永久允许。保存查询支持项目过滤，写前确认实际范围，写后按冻结项目、动作及资源集合逐项核对保存结果 | 缺决定值、缺查询能力、范围不明确时永久写入为 0，普通决定仍可用。错误项目、缺规则、回读失败及仅卡片消失均不能显示永久规则生效 |

- [ ] 对照 `saved_permission_rule_exists`、`stop_round_end_state`、`pending_form_token`、`pending_permission_token`。当实测证明接口响应与已审语义矛盾时，按平台、启动形态、构建与契约事实、具体操作记录撤销原因，后续视图和执行均拒绝该项。普通刷新、同环境重启不能消除已确认的反例。一次超时仅记该动作待核对，不能据此永久封禁。撤销记录不保存答案、令牌或凭据，修正并复验前不恢复同一失效判据。
- [ ] **身份反例优先于单项撤销。** 若已证实某一平台、启动形态及构建组合可将错误实例认作目标（例如 H02 误接受错误服务），撤销该组合全部新远程写资格，不能只撤销发现问题的操作。视图、上传准备、实际动作入口、队列恢复和后台认领均消费同一撤销结果。失效前可能已交付的动作保留属主只读核对，不重投。按组合隔离、持久保存撤销依据，只有重新核验并经审查才可恢复。单次超时不能触发永久撤销。
- [ ] 单独复跑停止、答题、审批和附件既有 Windows 系列及新增用例。已注入测试准入的旧正例只证明流程，生产判定正例必须使用 T0 的 `Production`。
- [ ] Mac 复用 `gate_pass_round_lets_paired_send_through` 中的 `session_prompt_writes`、`probe_writes` 和账本断言，在已证组合夹具中同样运行 A05–A08，包括缺 `steer` 时正常发送、缺保存规则时仅禁永久允许、缺发送时仍能独立停止或答题。仅能证明模拟流程，真实通过需无测试注入的同一产品候选。旧 Mac 的受控附件副本与 Windows 的上传对象分别核验。

```powershell
cargo test --manifest-path src-tauri/Cargo.toml --locked --features opencode-coordinator-tests --test opencode_native_windows_first_send p2_ -- --test-threads=1
cargo test --manifest-path src-tauri/Cargo.toml --locked --features opencode-coordinator-tests --test opencode_native_windows_first_send per_op_ -- --test-threads=1
cargo test --manifest-path src-tauri/Cargo.toml --locked --features opencode-coordinator-tests --lib opencode_native::actions -- --test-threads=1
```

```sh
cargo test --manifest-path src-tauri/Cargo.toml --locked --features opencode-coordinator-tests --test opencode_native_remote per_op_mac_effect_ -- --test-threads=1
cargo test --manifest-path src-tauri/Cargo.toml --locked --features opencode-coordinator-tests --test opencode_attachment_binding_regression -- --test-threads=1
```

**验收 A05–A08**　逐行记录目标、旁观、重投三种计数和最终状态。已确认的单项语义反例仅使受影响项失效。另测身份反例使该组合全部新写关闭，含后台派发。两种撤销在刷新和重启后仍生效，其他独立组合不受影响，既有动作可核对。超时恢复只触发原动作核对。任何未证实的关键结果不能标为成功。
- [ ] 提交 `git commit -m "fix(opencode): verify native effects against the original request"`。

### T6　逐回合派发与两类队列行操作

- [ ] 在 `D/dao/opencode_outbox.rs` 增加双认领、事务回滚、旧行迁移和冷恢复测试。两端使用以下最小状态转换约束，先在 `N/outbox.rs` 的测试模块穷举。未查到历史事实不能归入“已证无前序”。

```rust
#[derive(Clone, Copy)]
enum PreviousTurn { NoPreviousProven, NaturalEnd, Active, Interrupted, Unknown }

fn auto_dispatchable(previous: PreviousTurn, idle: bool, pending_clear: bool,
                     paused: bool, claim_open: bool) -> bool {
    matches!(previous, PreviousTurn::NoPreviousProven | PreviousTurn::NaturalEnd)
        && idle && pending_clear && !paused && claim_open
}

#[test]
fn per_op_never_auto_dispatches_after_interruption() {
    use PreviousTurn::*;
    for prev in [Active, Interrupted, Unknown] {
        assert!(!auto_dispatchable(prev, true, true, false, true));
    }
    for prev in [NoPreviousProven, NaturalEnd] {
        assert!(auto_dispatchable(prev, true, true, false, true));
        assert!(!auto_dispatchable(prev, true, false, false, true));
        assert!(!auto_dispatchable(prev, true, true, true, true));
        assert!(!auto_dispatchable(prev, true, true, false, false));
    }
}
```

- [ ] 在 `D/schema.rs`、`D/migration.rs` 的 OpenCode 专属迁移范围加入持久关联。按原动作 ID、窗口作用域和路由修订记录前序回合、本条实际启动回合、终态依据及冻结的契约摘要。旧行无可靠证据时保留待核对且不自动派发。新库与升级库结构等价，重复初始化不重置暂停、修订或认领。不得以旧行缺字段推断未发。
- [ ] 在 `windows_outbox_worker_scopes`、`flush_outbox_scoped` 和 `claim_scoped_prioritized_in_transaction` 串接校验。正常忙时交原生 inbox，用户已暂停时只留本地。恢复只解除暂停。接力的第一条也须通过上面的条件，在原事务复核队首、作用域、修订和认领状态。上一条已受理但还没有本条回合关联时不得继续派发。
- [ ] 在 macOS 的 `flush_outbox_at_epoch`、`flush_outbox_scoped`、`execute_pinned` 及队列 DAO 复用同一接力判据。核对持久绑定与当前原窗、服务、设备、回合及路由。没有可验证的 Mac 重绑实现时按未证隐藏、服务端拒绝，不把 Windows 的纯文本资格迁给 Mac。新增 `per_op_mac_queue_` 覆盖原窗丢失、离线本地撤回、重启、迟到回声、队列换修订与暂停。
- [ ] 本地插队两种路径都锁定用户所见的原忙碌回合、原待发行、原 ID 和载荷。确认交互由 T7 验收。后端在认领前和打断或投递前复核回合修订与原行修订。若回合已变，原行不变，中断和发送均为 0。优先走已证 `steer`，原生改投只对仍为 `queue` 的原项 PATCH。两者均不得预先停止。直接 `Send(Steer)` 缺少原行关联必须拒绝。只有事前已经证明原生插队不可用且组合路径可核实时，才允许对**本地未发项**执行用户确认的打断并单发。必须确认已打断用户选择的原回合，确认没有其他新回合、目标仍一致、无阻塞待办且没有并发派发。任一不明停止后续步骤。缺少相应证据时隐藏该入口并记录缺口，不得对原生已受理项使用该组合。
- [ ] 在 `retract_outcome`、`verify_promote_inbox` 和原有重绑事务中验证下表，在 T0 夹具用 `per_op_queue_` 前缀覆盖正反例。拒绝时对比源项、动作表、暂停修订和实际业务计数。

| 编号 | 测试安排 | 通过标准 |
| --- | --- | --- |
| A09 | 第一组忙时不暂停发送一条。第二组先暂停，再排三条、恢复，注入重复结束事件、首条回合未出现、读忙、进程重启、两名消费者竞争 | 第一组原生 inbox 受理 1 次，本地重复派发 0 次。第二组暂停期间上游业务消息派发 0。Mac 新消息暂存在本地前的必要 H02 探针单列计数，纯本地暂停、未发撤回和只读刷新均为 0 探针。只在前序自然结束或已证无前序且空闲可接收时按原序单发。每个符合条件的回合最多 1 条，三条最终各 1 次。中断、阻塞和未知时自动派发 0 |
| A10 | 本地第二条优先、原生第二条改投、重复点击、已消费项、插队响应丢失、组合路径打断未确认 | 原生改投最多 1 次 PATCH 且新增 prompt 为 0，原项为 steer 才报改投受理，已送达只报送达。本地两种路径分别模拟确认回合 A 后变成 B、回合不变但原行修订变化、缺失任一修订。每种均断言 interrupt 和发送为 0，本次拒绝不改写原行。合法请求只交付选中项 1 次，其他项保序。组合路径打断后另起新回合则不得补发。未经证实的组合路径、已消费项和无行直接插队均不可新写 |
| A11 | 本地撤回、原生撤回与重新编辑、同代重绑、跨窗／跨代／带附件重绑 | 本地撤回上游写 0。原生须同代同项取消证据和回读一致才回填，204、已送达、缺席、结果未知均不回填。保护已有和等待期间新草稿。在各自已证范围内合法重绑仅 1 条新冻结行，非法重绑旧行不变且新行 0 |

```powershell
cargo test --manifest-path src-tauri/Cargo.toml --locked --lib opencode_outbox -- --test-threads=1
cargo test --manifest-path src-tauri/Cargo.toml --locked --features opencode-coordinator-tests --lib per_op_never_auto_dispatches -- --test-threads=1
cargo test --manifest-path src-tauri/Cargo.toml --locked --features opencode-coordinator-tests --test opencode_native_windows_first_send --test opencode_native_windows_phase3_fixup -- --test-threads=1
```

```sh
cargo test --manifest-path src-tauri/Cargo.toml --locked --features opencode-coordinator-tests --test opencode_native_remote per_op_mac_queue_ -- --test-threads=1
cargo test --manifest-path src-tauri/Cargo.toml --locked --lib opencode_outbox -- --test-threads=1
```

- [ ] 完成 A09–A11 服务端与持久化验收后提交。手机取消确认的零请求断言只在 T7 的 A12 验收。提交命令为 `git commit -m "fix(opencode): verify queue ownership and turn-by-turn dispatch"`。

### T7　按能力渲染，冻结用户实际看到的修订

- [ ] 在 `V/opencodeOperationState.test.ts` 加入状态表测试。先用当前仅看 `allowed` 的行为复现不兼容时仍出现灰按钮，再接入 `M/opencodeOperationState.ts`。

```ts
import { expect, it } from "vitest";
import { operationState } from "@/mobile/opencodeOperationState";

it("逐操作区分隐藏、暂不可用和可执行", () => {
  const yes = { compatibility: "supported", allowed: true } as const;
  expect(operationState(undefined, true, true)).toBe("hidden");
  expect(operationState({ ...yes, compatibility: "unknown" }, true, true)).toBe("hidden");
  expect(operationState({ ...yes, compatibility: "unsupported" }, true, true)).toBe("hidden");
  expect(operationState(yes, false, true)).toBe("hidden");
  expect(operationState(yes, true, false)).toBe("disabled");
  expect(operationState({ ...yes, allowed: false }, true, true)).toBe("disabled");
  expect(operationState(yes, true, true)).toBe("enabled");
});
```

```ts
export type OperationDecision = {
  compatibility: "supported" | "unsupported" | "unknown";
  allowed: boolean;
  reasonCode?: string | null;
};
export function operationState(
  decision: OperationDecision | undefined,
  applicable: boolean,
  ready: boolean
): "hidden" | "disabled" | "enabled" {
  if (!applicable || decision?.compatibility !== "supported") return "hidden";
  return decision.allowed && ready ? "enabled" : "disabled";
}
```

- [ ] 在 `M/opencodeNativeApi.ts`、`M/useOpenCodeNative.ts` 映射 T3 的 `operationDecisions` 及 T4 的 `capabilityRevision`、`objectRevision` 及 `OutboxItem.rowRevision`。两端共享显示规则。后端缺能力字段时按未确认处理，不能把旧诊断值或旧页面缓存当作新授权。视图和更新只接受当前主机、窗口、绑定与代次的最新结果，不能把旧窗口可写状态沿用到新目标。
- [ ] 对 `submitOpenCodeAction` 的调用和 `M/api.ts` 的 `uploadAttachment` 透传原视图修订。动作调用末尾依次增加可选参数 `capabilityRevision?: string`、`objectRevision?: string`、`rowRevision?: string`，不改已有 JSON 操作体。停止和本地插队都从原回合取对象修订。本地两种插队路径必须在弹出确认前同步冻结当时的回合、队列行、作用域和能力修订，确认后不得改用最新视图替换。本地插队、重绑、撤回和编辑撤回从 `OutboxItem` 另取 `rowRevision`。插队同时提交两种对象依据。原生撤回或改投从被点击的原行取对象修订。XHR 的上传上下文仅增加 `capabilityRevision`。按以下逻辑构造请求头，不能在发出时读取另一份新视图替换原标识。

```ts
export function revisionHeaders(revision?: string, object?: string, row?: string): Record<string, string> {
  const headers: Record<string, string> = {};
  if (revision) headers["x-opencode-capability-revision"] = revision;
  if (object) headers["x-opencode-object-revision"] = object;
  if (row) headers["x-opencode-outbox-row-revision"] = row;
  return headers;
}
```

- [ ] 逐一核对 `M/OpenCodeNativePanel.tsx` 的发送、附件、停止、模式、提交审批、撤回和改投，`M/OpenCodeQuestionGroupCard.tsx` 的整组提交，以及 `M/OpenCodeNativeQueue.tsx` 的本地控制。用同一个 `operationState` 同时约束可见性、禁用和点击。对已支持的停止或原生队列修改，缺少原对象修订时按未确认处理。预检和渲染都不传递诊断中的口令、地址、PID 或原始请求。移除两处固定隐藏插队的开关，按两端各自已证的本地行与原生行能力显示，不新增常驻入口。清除将发送拒绝传导为其他操作身份错误的逻辑。一次、永久、拒绝分别和原请求允许集合取交集。
- [ ] **空队列也能控制本地派发。** 当前 `M/OpenCodeNativeQueue.tsx` 的 `needsAttention` 和 `localAttention.length > 0` 会一起隐藏唯一入口。把已有暂停／恢复控件放到会话选项中的队列设置，沿用该组件的单一状态和事件处理。入口不依赖有待发项或能否切模式，不增加常驻主按钮。仅当能够确认本地作用域与修订时开放暂停，已暂停且列表为空时仍能找到恢复。恢复前按实际远程条件核验。不可证明属主或状态未知时不猜测，不能自动恢复。
- [ ] 诊断区保留双指纹、接口摘要、归属、桥和逐项原因，替换旧的「未登记即发送不可用」提示。高风险项在原卡片内简短说明原因，公共身份异常仅显示一次。未提交文本、题组和附件留在原目标。只在可靠入队、受理或确认后按原草稿修订消费，迟到回执不得清除新稿。
- [ ] 分开呈现 Windows 命名管道和 macOS Unix 桥的含义。Mac 至少区分「此构建的窗口归属尚未验证」「原窗实时确认失败」「仅服务桥不可用」。后者在其他前提均健康时不单独锁写。未登记不能提示反复重绑。双语文案与代码一并交付。新增 `V/OpenCodeMacAdmission.test.tsx`，断言 Mac 读取零动作、未知构建只读、H02 必须有效、仅桥缺席不额外禁写、错窗回执不污染新稿。
- [ ] 更新 `V/OpenCodeNativeGatePresentation.test.tsx`、`V/OpenCodeNativeOwnershipPresentation.test.tsx`、`V/OpenCodeNativeUnresolvedIsolation.test.tsx`、`V/OpenCodeNativeQuestions.test.tsx`、`V/OpenCodeNativeQueue.test.tsx`、`V/OpenCodeNativePanel.test.tsx`。两端用同一组按钮五态样例，另测公共拒绝原因、补字段后的旧页面拒绝、设备撤权、附件偏好和消息回执。执行下列命令。

```powershell
pnpm exec vitest run tests/mobile/opencodeOperationState.test.ts tests/mobile/OpenCodeMacAdmission.test.tsx tests/mobile/OpenCodeNativeGatePresentation.test.tsx tests/mobile/OpenCodeNativeOwnershipPresentation.test.tsx tests/mobile/OpenCodeNativeUnresolvedIsolation.test.tsx tests/mobile/OpenCodeNativeQuestions.test.tsx tests/mobile/OpenCodeNativeQueue.test.tsx tests/mobile/OpenCodeNativePanel.test.tsx
```

**验收 A12**　每种动作覆盖可用、暂时受阻、不兼容、未知、不适用五态及恢复。隐藏项 DOM 数为 0，禁用项点击产生请求 0 次。运行中空稿只显示可用的停止位，有正文或附件时只用发送入队位。发送不兼容时不能借有稿点击触发停止。仅能读取模式时保留摘要。两类插队均只显示在适用行，绝无常驻插队。本地优先派发无论原生还是组合路径均告知中断并要求确认，取消后控制请求 0 次且原行不变，确认后只提交所选项 1 次。弹窗期间回合 A 换为 B 或原行单独变化时不得中断或投递，原项不被本次操作改写。覆盖空队列暂停、暂存一条、撤回最后一条后仍能恢复和空队列下重复切换，确认暂停和恢复入口不依赖模式能力。拒绝或未知保留同页草稿，恢复不重发，切窗后旧响应不能清新稿。
- [ ] 提交 `git commit -m "feat(mobile): render OpenCode actions from current operation decisions"`。

### T8　清理输入区，集中展示附件规则

- [ ] 替换 `V/OpenCodeNativePanel.test.tsx` 约 9070 行的问号展开正例，在已支持附件且偏好开启的视图断言如下。给 `V/RemoteSettings.test.tsx` 约 1008 行补充 OpenCode 专属限额，先跑下方命令，基线应因问号仍在、设置缺限额而失败。

```tsx
it("逐操作保留附件入口并移除原生说明", async () => {
  await renderNative();
  expect(screen.queryByTestId("native-attach-help")).toBeNull();
  expect(screen.queryByTestId("native-attach-hint")).toBeNull();
  expect(screen.getByTestId("native-attach")).not.toHaveAttribute("aria-expanded");
  expect(screen.queryByText(/\.tuvis-attachments\//)).toBeNull();
});
```

```tsx
it("逐操作在远程设置标明 OpenCode 原生限额", () => {
  render(<RemoteSettings onBack={vi.fn()} />);
  const limit = /OpenCode.*5 MiB.*20 MiB.*10/;
  expect(screen.getByText(limit)).toBeTruthy();
  fireEvent.click(screen.getByTestId("attachment-pref-toggle"));
  expect(screen.getByText(limit)).toBeTruthy();
  expect(screen.getByText(/\.tuvis-attachments\//)).toBeTruthy();
});
```

- [ ] 在 `M/OpenCodeNativePanel.tsx` 删除 `CircleHelp`、`attachHintOpen`、问号和展开段落，去除附件按钮的 `aria-expanded`。保留选取、进度、错误、移除和预览。在 `M/MessageComposer.tsx` 将已有 `attachmentsEnabled` 传给原生面板，关闭时阻止新增选择、拖放或粘贴，不取消在途上传、不删已选文件。新增入口需要用户偏好开启、允许发送且附件能力可用。附带不再可发的附件时保留内容，等用户处理。
- [ ] 在 `M/RemoteSettings.tsx` 的通用路径说明下新增独立一行 `mobile.remoteSettings.openCodeAttachmentLimits`。两语言分别使用以下字符串。删除前先核实旧提示键无其他消费者，保留上传失败引用的限额键。

```text
OpenCode 原生附件每个最多 5 MiB，每条消息合计最多 20 MiB、最多 10 个文件。
OpenCode native attachments are limited to 5 MiB per file, 20 MiB total and 10 files per message.
```

```powershell
pnpm exec vitest run tests/mobile/OpenCodeNativePanel.test.tsx tests/mobile/RemoteSettings.test.tsx tests/mobile/MessageComposer.test.tsx tests/mobile/OpenCodeNativeAttachmentIsolation.test.tsx
pnpm check:i18n
```

**验收 A13**　五个工具的会话输入区均无问号和附件路径说明段落，OpenCode 不残留无效展开属性。设置页开关两态均显示通用路径及明确标注的 OpenCode 限额，中英文一致。切换偏好不影响原草稿、在途上传和其他主机。实际超限仍反馈失败原因。
- [ ] 提交 `git commit -m "fix(mobile): move OpenCode attachment guidance to remote settings"`。

### T8M　验证实际 Mac 安装形态，单列新构建证据

- [ ] 读双平台主设计第 2、3、7 节和 [Mac 两轮补测边界](2026-12-20-opencode-macos-compatibility-probe-r2.md)。报告中单文件配置失败和自动发现 `index.mjs` 成功都不能代表生产安装器。只在 `N/bridge_install.rs` 既有 tests 模块先补原样安装布局回归。现行行为可能已通过，不能为制造红灯改布局。记录插件源、注册目录、磁盘实际入口三者。

```rust
#[cfg(target_os = "macos")]
#[test]
fn per_op_mac_installer_registers_a_directory_with_index_js() {
    let _serial = install_test_serial();
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(home.join(".config/opencode")).unwrap();
    let installer = BridgeInstall::production(&home, None);
    let status = installer.install().unwrap();
    assert!(status.plugin_installed && status.config_registered);
    let paths = installer.paths();
    let bytes = std::fs::read(installer.opencode_config()).unwrap();
    let cfg: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let entry = cfg["plugins"][0].as_str().unwrap();
    let registered = tauri::Url::parse(entry).unwrap().to_file_path().unwrap();
    assert_eq!(registered, paths.plugin_dir);
    assert_eq!(paths.plugin_file, registered.join("index.js"));
    assert_eq!(std::fs::read(&paths.plugin_file).unwrap(), PLUGIN_SOURCE.as_bytes());
}
```

- [ ] 下列命令仅对隔离布局和桥内测。不得运行 `bridge_unix.rs::live_tests` 或任何全量 `--ignored`。检查实际收集的测试名。若目录布局通过但实际握手未测，必须拆成两行证据。

```sh
cargo test --manifest-path src-tauri/Cargo.toml --locked --lib per_op_mac_installer_registers_a_directory_with_index_js
cargo test --manifest-path src-tauri/Cargo.toml --locked --lib opencode_native::bridge::unix::tests:: -- --test-threads=1
cargo test --manifest-path src-tauri/Cargo.toml --locked --lib opencode_native::bridge_install::tests:: -- --test-threads=1
```

- [ ] **真实产品取证边界。** 仅在另获许可的 Mac 隔离环境，使用交付安装器和同一候选的观察器验证实际加载、服务进程与代次、范围、断开和重连。对照共享库 A/B 各确认同一会话，确认任何一侧都不能仅凭桥通过取得写权。若真实布局加载失败，记录提交、三种加载形态和最小差异，交原会话裁决。不能擅改安装路径、扫描修复用户配置或用旁路插件替代产品。
- [ ] **候选证据清单。** 分列 v2.2.5 既有范围与 v2.5.1 arm64 普通托管。记录两轮报告中已取得的独立驱动正反例，另列仍缺的产品原窗判据、目标 TUI 确实收到无关事件且没有错误回声、同 PID 重载、旧服务存活及换代。不得以旁路收到事件、窗口没有显示标题、新开显式窗或同端口重启代替缺失证据。若当前无法构造某种迁移，标「未覆盖，不能扩大支持范围」。用户手测发送成功不能替代这一审核。

**验收 A16**　安装器测试命中 1 项，配置引用目录、实际入口为 `index.js`、内容与内嵌源码相同。桥拒绝错误目录或未知会话，断开后旧确认不能重用，重新确认只对新连接生效。同库双侧同时确认不能单独解锁写入。按磁盘布局、模拟桥、真机握手、产品授权四项报告，任一缺测均不替代。

**验收 A17**　分成 A17a 与 A17b。A17a 是本轮必须完成的候选隔离检查，未知组合明确只读、零新业务派发，历史授权范围没有扩大，缺口有证据编号。A17b 是新组合开放的独立验收，分四个阶段。① 完成主设计第 7 节的隔离归属正反例、目标窗口实收证据或经审核认可的等效证明。② 归属证据经工程审核并单独获准后，仅在待验候选内登记精确组合。③ 用该候选的真实产品路径验证逐项效果，不注入测试准入结果。④ 审核结果后才可正式开放通过的范围。本次止于收集证据并提交复审，不自行新增登记。缺证时 A17b 标「待专项复验」，不影响其它交付，不能宣称 v2.5.1 已支持。
- [ ] 提交 `git commit -m "test(opencode): verify macOS bridge layout and admission boundaries"`。

### T9　冻结候选、独立验证、回交复审

- [ ] 由 `verifier` 在最终代码候选上重跑。先记 `BASE`（T0 开工提交）和 `CANDIDATE`（最后一次产品与测试代码提交）。执行报告提交可晚于候选，但不得混用不同代码产物。逐条记录退出码和测试数量。Windows 和 Mac 均需跑前端、共享 Rust 和对应平台套件。`pnpm check` 不包含 Vitest 和移动端构建。普通编译不得注入测试证据。基线失败列明对照，不报全绿。

**Windows 与共享自动化**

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
```

**macOS 同候选自动化**

- [ ] 按 `.github/workflows/ci.yml` 的 `opencode-macos` 回归，并补齐本次新增用例。可引用有提交号且命令覆盖相同的 CI 结果。Mac 命令在 Windows 零收集不计通过。无 Mac 时在报告附具体未执行命令和预计用例名称，不推送触发 CI，不等待机器上线。

```sh
git rev-parse HEAD
pnpm install --frozen-lockfile
pnpm check
pnpm exec vitest run tests/mobile
pnpm build:mobile
pnpm tauri build --no-bundle
cd src-tauri
cargo fmt --all -- --check
cargo check --locked --lib
cargo clippy --locked --lib -- -D warnings
cargo test --locked --lib opencode_native -- --test-threads=1
cargo test --locked --lib opencode_outbox -- --test-threads=1
cargo test --locked --features opencode-coordinator-tests --lib opencode_native -- --test-threads=4
cargo test --locked --features opencode-coordinator-tests --lib close_does_not_kill_opencode
cargo test --locked --features opencode-coordinator-tests --test opencode_native_remote --test opencode_pin_readonly --test opencode_attachment_binding_regression
cargo test --locked --features opencode-coordinator-tests --test opencode_native_remote per_op_mac_ -- --test-threads=1
```

**交付可运行的手测候选**

- [ ] 官方构建命令 `pnpm tauri build --no-bundle` 只生成本地候选，不签名、不打包发布、不自动安装或启动。检查实际产物位置、当前构建生成时间、必要的同目录依赖和移动端资源。记录平台、架构、是否启用测试特性、绝对路径及 SHA-256。下列路径按默认输出位置给出，若设置了 Cargo 目标目录，以本次构建实际输出为准。没有产物就标受阻，禁止交付上次残留的二进制。

```powershell
Get-FileHash -Algorithm SHA256 -LiteralPath 'src-tauri/target/release/tuvis.exe'
```

```sh
shasum -a 256 src-tauri/target/release/tuvis
```

- [ ] 在报告附给用户的启动说明。写清本机实际可用的候选文件、依赖、隔离数据根、进入已配对远程页面的方法以及如何回到原有应用。不要替用户关闭现有服务或切换真实目录。若不能确认能在用户环境安全运行，提供隔离复现方法和原因，不把编译通过写成已启动。
- [ ] 仅在有明确授权和隔离范围时由执行方补做真机操作。用户自行验证的项目在[独立手测清单](../acceptance/2026-12-20-opencode-windows-macos-manual.md)中逐平台记录。Windows 的已登记与未登记兼容构建应使用同一候选。Mac 既有登记组合与未登记候选按各自期望测试，后者只核实可读及拒写说明，不要求正向发送。对照原会话和旁观目标的正式记录。严禁用日常项目试验持久授权。
- [ ] 复核真实边界。Windows 外接始终不写。Mac 仅限已证形态，显式形态与普通托管分开，保留多服务冲突保护。历史恢复、新建、首句、关闭系统窗口及其他工具无扩权。只有实际验证过的变化才同步原生操控说明。旧证据和用户已有改动原样保留。
- [ ] 完成文件级复核后交付第 3 节结果。若代码修复，重跑受影响测试并重建对应候选。更新版本及指纹后再交接。报告单独提交可用 `git commit -m "docs(opencode): record cross-platform verification and handoff"`。

**验收 A14**　每个平台单独记录。要求前端检查、移动端构建、组件测试、Rust 检查、平台测试和无注入候选构建退出码均为 0，目标用例实际执行，失败 0，关键场景被跳过 0。Windows 生产规则隔离测试、Mac 模拟 H02、真实插件、无测试注入产品和用户手测各列证据。无对应环境时该栏为受阻，不产生跨平台通过结论。

## 3. 需求追踪与结果回交

| 设计要求 | 对应任务 | 证据编号 |
| --- | --- | --- |
| Windows 普通升级免登记，显式外接及失去桥确认拒写 | T0、T1、T2、T3、T4 | A00、A01、A02、A03、A04 |
| Mac H02 适用性、原窗、只读无探针、Unix 桥旁证 | T2M、T3、T4、T8M | A03、A04、A15、A16、A17a |
| v2.5.1 arm64 候选资格，产品与独立驱动分开 | T8M、T9 | A17b 单列，未通过不能新增支持 |
| 发送、附件、停止、模式、答题、审批 | T1、T3、T4、T5、T7 | A01、A03–A08、A12 |
| 逐回合队列、插队及编辑、暂停、重绑 | T4、T6、T7 | A04、A09–A12 |
| 双端交互、诊断、拒绝保稿、附件说明 | T3、T7、T8 | A03、A12、A13 |
| 双端独立回归、候选与交接 | T9 | A14、A18 |

### 执行报告及原会话复审入口

结果文件固定为 `docs/engineering/acceptance/2026-12-20-opencode-windows-macos-results.md`。首次执行时新建，后续按轮次追加，旧结果保留。以下内容缺一项就不能交回“证据完整”的结论。

1. **候选定位**。工作区、分支、BASE、CANDIDATE、报告所在提交、工作区未提交差异。列出自身提交及变更文件，明确排除用户原有文档和技能。附可复制的 `git diff --stat BASE..CANDIDATE`、`git diff BASE..CANDIDATE -- src-tauri src tests`，将两个变量替换成实值。若交付补丁，说明补丁范围、校验值、新增文件和未提交差异。
2. **两张表**。任务表逐项列 T0–T9、T2M、T8M 的实现、复核、实际提交及未闭合问题。验收表按下例逐项展开 A00–A18，A17 分 a、b。共用项按平台分别列，平台专属项注明适用范围。每项记录用例、前提、实际值、预期、状态和可定位证据。没有观察到的数字填未知。
3. **测试与风险**。实际运行命令及退出码、收集／通过／失败／忽略数、失败前后的对照和复跑结果。列出仍需人工判断的文件与行号、证据冲突、未覆盖竞态和用户手测结果可能推翻的结论。指明构建未验证、产品未实测和真实故障各属于哪一类。
4. **交用户手测**。逐平台提供同一候选的实际产物位置、指纹、启动方式、隔离要求、对应清单项和不同构建的预期。没有 Mac 时把同一提交如何取得及还需运行的 Mac 命令写清楚，不能让用户以旧产物替代。
5. **最后一条回报**。简要列出结果文件路径、BASE 和 CANDIDATE、可用产物、失败或受阻项、待手测项与建议原会话重点复审的 3 个位置。不上传原始日志、配置、私有地址、真实请求或凭据。

| 编号 | 平台、构建及形态 | 用例与命令或手测编号 | 预期和实际 | 探针写 / 目标业务写 / 旁观业务写 / 重投 | 状态、证据位置和缺口 |
| --- | --- | --- | --- | --- | --- |
| A15 示例，不能当作已执行结果 | macOS 未登记组合 | gate_semantics_admission_rejects_unregistered_build_before_probe | 预期拒绝新写且原动作可查，实际由执行者填写 | 未知 / 未知 / 未知 / 未知 | 未执行 |

**验收 A18**　交回的提交或补丁能定位全部本轮改动，构建与报告可对应，关键测试可复跑，每一项都有状态和证据或具体缺口。原会话可直接开始代码复审，用户可对已有候选并行手测。若只缺外部条件，明确交付「可复审，部分待验证」并结束本次执行。没有可运行产物要明确说「暂不可手测」。只有双端必需验证、用户手测和独立复审都通过，才可宣称相应范围完整验收。不得把 A17b 未通过的候选描述为已支持。

## 4. 可复制给下一位 Agent 的持续模式提示词

```text
请在 E:\LLMproject\Github\tuvis-worktree2 作为持续模式主会话执行 OpenCode Windows 与 macOS 双平台改造。设计已确认，直接按计划实施、测试、修复和交付，不要停在重新规划。

先读 AGENTS.md、.agents/skills/cli-native-capability-probe/SKILL.md、docs/engineering/specs/2026-12-20-opencode-windows-macos-per-op-admission-design.md、docs/engineering/plans/2026-12-20-opencode-windows-macos-per-op-admission.md 及其手测清单。文件在当前工作区，可能尚未入 Git。记录起始提交与现有修改，保留原有设计、计划、技能和用户文件，禁止重置、清理、覆盖拉取、整库暂存、推送或发布。

按 T0 → T1 → T2 → T2M → T3 → T4 → T5 → T6 → T7 → T8 → T8M → T9 推进。仅主会话使用持续模式。按用户约定显式指定 worker 实施，reviewer 独立审查，reviewer_senior 复核权限、并发和整体，verifier 独立验收。派发前说明角色，核对配置，子代理不得再派发，不覆盖模型或强度。先复现再改动，按任务复跑、修复和局部提交。

两端共用逐项能力与界面。Windows 仅普通托管取消历史构建匹配。Mac 保留登记组合和原窗 H02，Unix 桥仅作旁证，禁止把 v2.5.1 直接登记。仅使用隔离测试，未经另行授权不操作真实会话、调用模型、批准持久权限或运行含真实发送的 live_tests。不可用 Mac 时仍完成跨平台源码和测试编写，未执行项单列，不用 Windows 结果代替 Mac。

按 A00–A18 交付，A17a、A17b 分开。可修复的问题继续处理。缺环境或仍需专项复验时继续完成独立工作，然后交回结果，不等待用户手测或原会话复审。把结果写入 docs/engineering/acceptance/2026-12-20-opencode-windows-macos-results.md。最后给出基线与候选提交、变更范围、实际测试和缺口、手测产物路径与指纹、启动方式和复审重点。用户会把结果交回原会话 review，并自行进行手工测试。
```
