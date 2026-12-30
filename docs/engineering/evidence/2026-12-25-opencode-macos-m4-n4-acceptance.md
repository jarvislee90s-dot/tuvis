# CLI 原生能力回报 · OpenCode / macOS / v2.6.6 / WP-7（M4）隔离 N4 验收与 §5.1 契约自适应矩阵

> 本报告严格遵循脱敏纪律：零用户名、零真实绝对路径（统一以 `<REPO>`、`<ISOL>`、`<HOME>` 占位）、零真实端口、零真实 PID、零真实 `ses_` 长 ID、零 UUID、零凭据/令牌/原始日志。所有实例与对象均使用匿名代号：`W1`（首个裸命令窗口）、`W2`（第二窗口）、`M_auto`（自动拉起的隔离 `serve --service`）、`S_blank`（空白合成会话）、`S_mock`（模拟上游合成会话）、`D1`/`D2`（隔离测试设备）。

## 1. 先给结论

- **真机隔离裸命令 `opencode v2.6.6`（零测试准入注入）N4 验收：全部通过（`M4_N4_ACCEPTANCE_ALL_PASSED`，A0–A9 全绿）！**
  - 本轮真机 N4 验收在首次走真实 `remote::server::router` 入口期间**共捕获并经主审批准修复 4 项真实产品 Bug + 1 项安全加固**（详列于 §1.1），修复后重跑 `live_isolated_bare_opencode_m4_n4_acceptance` 一次全通（`1 passed; 0 failed`）。
  - 覆盖：隔离路径全量 `realpath` 核验、真实 Unix 桥 v2 握手、免登记 `physical_v2` 准入、空白会话首句直发与重放幂等、`data:` URI 附件上传（`0o400` + `opencode_upload_objects`）与双附件回读（`source: { type: "inline" }` SHA-256 逐字节一致）、`ReadInbox`、`SetAgent`（切至 `plan` 回读确认）、本地队列暂停/撤回/`rebind_outbox`/空闲 `PrioritizeOutbox(Idle)`、D24 拒绝路径、断桥拒写、Tuvis 重启旧代零复活、同会话双窗隔离（含退 W1 不切 W2）、同端口重启换代。
- **无绕过产品链 + 本地模拟上游集成测试（`opencode_macos_adaptive_matrix.rs`）**：**`13 passed; 0 failed; 0 ignored`**（覆盖忙态 2 选 1 续派、`StopSession`、`AnswerGroup`、`PermissionOnce/Reject/Always` 含 `projectID` 保存规则回读、`Retract`、设备撤权、共享库双服务脑裂、跨 F5 刷新 `abandon-unconfirmed` 解锁，以及 v4.2 §5.1 全部 8 项契约自适应变异矩阵）。
- **隔离与宿主安全**：隔离临时目录零残留；宿主基线 `4` 个 `opencode` 进程完整未受影响；未修改 `docs/MASTER-PLAN.md`、`attribution_evidence.rs`、`contract/operation.rs`、`WindowsSendBinding` 或 `NATIVE_STEER_SEMANTICS_PROVEN`。

### 1.1 本轮真机 N4 捕获并修复的真实产品 Bug 与加固清单

| # | 级别 | 位置 | 根因摘要 | 最小修复与回归验证 |
| --- | --- | --- | --- | --- |
| **Bug P0** | 阻断 | `actions.rs` `observe_live_turn` / `plan()`；`projection.rs` `next_cursor` | `opencode v2.6.6` 新建空白会话 `GET /api/session/<S_blank>` 仅返回 `time: {created, updated}`（缺 `busy`/`idle`），导致 `observe_session_turn` 返 `Unknown`、首句卡死在 `queued(OC_ACTION_CONFLICT)` | 新增 `is_session_time_unstarted` + `session_messages_confirmed_empty` + `session_activity_for_write_live`（严格 fail-closed）；补单测 `bug_p0_unstarted_blank_session_idle_and_fail_closed_cases`；真机 A3 实测 `users=0->1 replay=confirmed` |
| **Bug P1** | 诊断 | `projection.rs:2673,2727`；`macos_send.rs:417-570` | `build_macos_physical_admission_evidence(..., None)` 传 `contract_doc = None` 且回退读取已被压低的 `view.capabilities`（且 `attachments` 缺省按 `true` 覆盖），导致锁定/未认领态误报 `OC_CONTRACT_MISSING` 或覆盖缺 `files` 契约 | 传入原始 `source.capabilities`（`raw_capabilities`）与 `source.contract_attachments`（`raw_attachments`），优先级 `op_contract` → `raw_capabilities`/`raw_attachments` → 既有 `view`；补单测验证透出真实 `declined_reason` 且 `raw_attachments=false` 时正确置 `Unsupported` |
| **Bug P0-2** | 阻断 | `actions.rs:10940+` `freeze_attachments` | 仅识别 `file://` URL，遇 WP-6 B8 `data:<mime>;base64,<b64>` 100% 返 `OC_ATTACHMENT_REFUSED` | 新增 `decode_attachment_data_uri`（预检长度上限防无界分配）与 `is_valid_attachment_file_name`，保留 `file://`；补单测 `bug_p0_2_freeze_attachments_data_uri_and_safety_checks`；真机 A4 实测 `files_len=2 inline_sha_verified=2` |
| **Bug P0-3** | 阻断 | `actions.rs:7589-7625` 公共 `claim` 路径 | 未先查 `has_outbox_row` 即调用 `opencode_outbox::set_attribution_track_in_transaction`，阻断 `physical_v2` 全部非队列写操作（`SetAgent`/`StopSession`/`Answer`/`Decide`/`Retract` 必报 `409 OC_ACTION_CONFLICT`） | 抽离 `freeze_claim_attribution_track_in_tx`：`opencode_native_actions` 无条件冻结，`PrioritizeOutbox` 同步校验 target outbox 行，其余仅 `has_self_outbox == true` 时冻结 outbox 行；补单测 `bug_p0_3_claim_attribution_track_handles_non_queue_and_cross_track_outbox`；真机 A6 `SetAgent` 实测 `state="settled", readback="plan"` |
| **加固** | 安全 | `projection.rs:7860+` `verify_write_authority_using` | 观察 TTL 过期返回 `NoObservation` 时会滑入旧 H02 路径报 `OC_GATE_SEMANTICS_UNPROVEN` | 拆分 `H02Legacy` 与 `NoObservation`，对已在 `opencode_native_actions`/`opencode_outbox` 存有 `attribution_track = 'physical_v2'` 的会话在 `NoObservation` 时直接 fail-closed 返 `OC_INSTANCE_OWNERSHIP_UNVERIFIED` |

## 2. 基线和执行边界

| 项目 | 本轮事实 |
| --- | --- |
| 平台、架构与构建 | macOS `27.0.1`（`arm64`）；分支 `feat/opencode-native-queue-recovery`（工作区保留 WP-0–WP-6 未提交成果 + 上述最小修复） |
| 实际运行的 CLI | `opencode v2.6.6`（SHA-256 `6cf372013e95085a93ebfad70addd126c32fa7c4792d3c933021fb38f158756f`，**未在 `attribution_evidence.rs` 登记**） |
| 隔离与零模型调用核验 | 全部真机探针位于 `<ISOL>`，经 `env -i` 覆写 `HOME`、`XDG_{DATA,CONFIG,STATE,CACHE}_HOME`、`TMPDIR`、`NO_PROXY=127.0.0.1,localhost`、`OPENCODE_DISABLE_AUTOUPDATE=1`；启动前通过 `opencode debug paths`（解析 `realpath`）校验 `10` 条路径全部位于 `<ISOL>`；配置 `autoupdate: false`、`share: "disabled"`、`model: "none/disabled-model"`；并行运行同频 `2 s` 后台观察采集任务模拟桌面轮询 |
| 执行命令（脱敏） | 真机 N4（显式 `--exact`）：`cargo test --manifest-path src-tauri/Cargo.toml --lib services::opencode_native::macos_m4_n4::live_isolated_bare_opencode_m4_n4_acceptance -- --ignored --exact --nocapture --test-threads=1`；<br/>模拟上游 + §5.1 矩阵：`cargo test --manifest-path src-tauri/Cargo.toml --features opencode-coordinator-tests --test opencode_macos_adaptive_matrix -- --test-threads=1`；<br/>单元与格式：`cargo fmt --manifest-path src-tauri/Cargo.toml --all -- --check`、`cargo test --manifest-path src-tauri/Cargo.toml --lib opencode_native -- --test-threads=1` |
| 证据分层 | **表 A** = 真实隔离 `opencode v2.6.6` + 真实 Unix 桥 v2 + 真实 `libproc` + 真实 `remote::server::router`（零测试准入注入）；<br/>**表 B / 表 C** = 真实产品 HTTP 入口 `remote::server::router` + 内存 SQLite + 本地模拟 HTTP/1.1 上游 + `per-op-full.json` 契约夹具 |
| 清理与基线校验 | 结束后 `CleanupGuard` 终止隔离 `tmux` 与进程并删除 `<ISOL>`；校验隔离临时目录零残留、宿主 `opencode` 进程数回归基线（`4` 个，均未受影响） |

## 3. 表 A · 真机隔离裸命令 `opencode v2.6.6` N4 实测结果（零测试准入注入）

| # | 场景 / 操作 | 实际通道与入口 | 请求数 | 写前 / 写后 / 旁观计数 | 实际结果与判定 |
| --- | --- | --- | --- | --- | --- |
| A0 | 隔离路径与启动形态核验 | `env -i` + `opencode debug paths` + 裸命令 `opencode`（无 `--server`） | `0` | 越界 `0` / 校验 `10` | **通过**（`M4_ISOLATION_OK checked_paths=10`） |
| A1 | 真实 Unix 桥 v2 握手 | `BridgeInstall` v2 + `BridgeRuntime::start_with_retired_store` | `1` 握手 | `peers=1, attested=true, v1_upgrade_required=false` | **通过**（`M4_BRIDGE_V2_OK`） |
| A2 | 视图投影与免登记 `physical_v2` 准入 | `GET /m/api/v1/opencode/view?session_id=<S_blank>` | `1` | 业务写 `0` / 旁观写 `0` | **通过**（`route="opencode_native", track="physical_v2", bridge="confirmed", ownership="verified", send_allowed=true, promote_allowed=false`） |
| A3 | 项目 1 · 空闲纯文本 `Send`（含同 `actionId` 重放） | `POST /m/api/v1/opencode/actions` | `2`（首写+重放） | `users: 0 -> 1`；重放 `len: 3 -> 3` / 旁观 `0` | **通过**（`M4_ITEM1_SEND_OK users=0->1 len=3->3 replay=confirmed`） |
| A4 | 项目 2 · `data:` URI 附件上传与带附件发送 | `POST /m/api/v1/session-attachment?interaction_route=opencode_native` + `actions` | `2` 上传 + `1` 发送 | 上传 `2/2`（`0o400` + `opencode_upload_objects`）；`users: 1 -> 2` / 旁观 `0` | **通过**（`M4_ITEM2_ATTACHMENT_OK files_len=2 inline_sha_verified=2`：PNG + UTF-8 中文文本均 `source: { type: "inline" }` 且 SHA-256 逐字节一致） |
| A5 | 项目 3 · `ReadInbox` 只读查询 | `GET /api/session/<S_blank>/inbox` + `GET /view` | `2` 读 | `api_items=0, view_items=0`；`user_delta=0, total_len: 6 -> 6` | **通过**（`M4_ITEM3_READ_INBOX_OK`） |
| A6 | 项目 4 · `SetAgent`（切至 `plan` 并回读） | `GET /agents` + `POST /actions` + `GET /agents` | `1` 写 + `2` 读 | `state="settled", reasonCode="agent_switched"`；`readback="plan"` | **通过**（`M4_ITEM4_SET_AGENT_1 get_status=200 OK post_status=200 OK readback="plan"`） |
| A7 | 项目 5 · 本地队列控制（暂停 / 入队 / 撤回 / `rebind_outbox` / 空闲 `PrioritizeOutbox(Idle)`） | `GET /outbox` + `POST /actions` | `1` 暂停 + `2` 入队 + `1` 撤回 + `1` 重绑 + `1` 恢复 + `1` 空闲直发 | `retract=200, rebind=200(queued), idle_send_now=200`；`users: 2 -> 3` / 旁观 `0` | **通过**（`M4_ITEM5_QUEUE_OK`） |
| A8 | 项目 6 · D24 拒绝路径（`PromoteInbox` / `Send(Steer)` / 非空闲 `PrioritizeOutbox`） | `POST /actions` + `guard_macos_physical_execute` 直验 | `3` HTTP + `2` guard | `promote=409("OC_BINDING_STALE"/guard:OC_GATE_SEMANTICS_UNPROVEN)`、`steer=409("OC_GATE_SEMANTICS_UNPROVEN")`、`prio_busy=409("OC_BINDING_STALE"/guard:OC_GATE_SEMANTICS_UNPROVEN)`；`user_delta=0, total_len: 11 -> 11` | **通过**（`M4_ITEM6_D24_REJECT_OK`） |
| A9a | 项目 7B · 断桥拒写 | `stop_bridge()` + `POST /actions` | `1` 写尝试 | `409 Conflict (OC_INSTANCE_OWNERSHIP_UNVERIFIED)`；`user_delta=0` | **通过**（`M4_ITEM7B_NO_BRIDGE_OK`） |
| A9b | 项目 7C · Tuvis 重启旧代零复活 | `retire_tx` 落库 → 重启 `BridgeRuntime` → 旧代发 v2 `hello` | `1` 握手尝试 | `blocked=true, persisted=true` | **通过**（`M4_ITEM7C_RETIRED_ACROSS_RESTART_OK`） |
| A9c | 项目 7A · 同会话双窗隔离（W1+W2 同开，退 W1 不切 W2） | `tmux` 启动 `W2` 附着同 `<S_blank>` → 拒写 → 杀 `W1` → 拒写 | `2` 写尝试 | `dual=409(OC_INSTANCE_OWNERSHIP_UNVERIFIED)`、`w1_closed=409(OC_INSTANCE_OWNERSHIP_UNVERIFIED)`；`user_delta=0` | **通过**（`M4_ITEM7A_DUAL_WINDOW_OK`） |
| A9d | 项目 7D · 同端口重启换代 | 终止 `M_auto` → 同端口拉起新 `serve --service` → 旧 `bindingToken` 写入 | `1` 写尝试 | `409 Conflict (OC_RUNTIME_UNVERIFIED)`；`msg_delta=0` | **通过**（`M4_ITEM7D_SAME_PORT_RESTART_OK`） |

> 说明：表 A 完整真机测试代码位于 [`macos_m4_n4.rs`](../../../src-tauri/src/services/opencode_native/macos_m4_n4.rs)（`#[ignore]`），终跑结果：`1 passed; 0 failed; 0 ignored`（`157.31s`）。忙态 2 选 1 自然结束续派以及需模型触发的 `StopSession`/`AnswerGroup`/`Permission*`/`Retract` 归入表 B 模拟上游产品链集成测试。

## 4. 表 B · 无绕过产品链 + 本地模拟上游集成测试结果

测试文件：[`src-tauri/tests/opencode_macos_adaptive_matrix.rs`](../../../src-tauri/tests/opencode_macos_adaptive_matrix.rs)（`--features opencode-coordinator-tests`，使用真实 `remote::server::router` + `NativeHub` + 内存 SQLite + 本地模拟 HTTP/1.1 上游 + `per-op-full.json` 契约夹具）。

| 用例名 | 覆盖操作 / 场景 | 关键断言与实测结果 | 判定 |
| --- | --- | --- | --- |
| `mock_busy_queue_two_items_dispatches_only_head_on_natural_idle` | 忙态本地入队 2 条 → 回合自然结束（含 `assistant`+`idle` 终态证据）→ 续派 | 忙时上游 prompt 写 = `0`；自然结束后恰续派队首 `act_bq_1`（`confirmed`），第 2 条 `act_bq_2` 留 `queued` | **通过** |
| `mock_stop_answer_permissions_retract_and_agent_switch` | `StopSession`、`AnswerGroup`、`PermissionOnce`、`PermissionReject`、`PermissionAlways`（含 `projectID` + `/api/permission/saved` 回读）、`Retract`、`SetAgent` | `interrupt_count=1`；`answer` = `confirmed`；`once/reject/always` 均为 `confirmed` 且 `saved_permissions` 落 `1` 条匹配 `projectID`；`Retract` 上游 `DELETE` 清空 inbox 且无 SSE `inbox_cancelled` 证据时诚实收敛 `unconfirmed(native_id_absent)`；`SetAgent` 切至 `plan` | **通过** |
| `mock_device_revoked_and_split_brain_rejected_with_zero_writes` | 共享库双服务脑裂（`/api/info` 报异 PID）+ 设备撤权（`revoke_device`） | 脑裂拒写且上游写增量 = `0`；撤权后返回 `403` 且 prompt 写 = `0` | **通过** |
| `mock_d25_unconfirmed_abandon_across_refresh_unlocks_next_action` | 注入 `409` → `unconfirmed` → 模拟刷新后调 `POST /m/api/v1/opencode/actions/{id}/abandon-unconfirmed` → 下一次发送 | `abandon-unconfirmed` 返回 `2xx`；解锁后下次发送成功并落 `confirmed`（prompt 写 = `1`） | **通过** |
| `adaptive_matrix_operation_id_coverage_sanity` | `NativeOperationId::ALL` 完整性 | 覆盖全部 `13` 个操作枚举 | **通过** |

> 补充：旧 v1 桥拒写与跨重启持久退役表防复活已在前序 WP-3 回归中覆盖（`bridge_unix.rs` 与 `bridge_core.rs`）；真机侧旧代零复活已由表 A 的 `A9b` 实证通过。

## 5. 表 C · v4.2 §5.1 全部 8 项契约自适应变异矩阵（产品入口实测）

同一份 Tuvis 构建产物，经真实 `GET /m/api/v1/opencode/view` + `POST /m/api/v1/opencode/actions` 验证（[`opencode_macos_adaptive_matrix.rs`](../../../src-tauri/tests/opencode_macos_adaptive_matrix.rs)）：

| §5.1 变异项 | 对应测试函数 | 实测产品行为 | 判定 |
| --- | --- | --- | --- |
| 1. 版本号及构建变化，契约兼容 | `adaptive_matrix_item1_version_change_compatible_contract_sends` | 版本变更至 `9.9.9-future` 后预检直接通过，`send` 落 `confirmed`（`prompt_count=1`） | **通过** |
| 2. OpenAPI 仅说明文字或无关可选字段变化 | `adaptive_matrix_item2_cosmetic_description_and_optional_field_sends` | 修改 `info.description`、接口描述并添加可选字段 `futureOptional` 后预检与发送均正常（`confirmed`） | **通过** |
| 3. 缺少 `steer` 能力 | `adaptive_matrix_item3_missing_steer_keeps_send_and_local_queue` | 移除 `steer` 后 `send.allowed=true`、`promote_inbox.allowed=false`、`steer.allowed=false`，普通发送落 `confirmed` | **通过** |
| 4. 缺少附件能力（`files` 字段缺失） | `adaptive_matrix_item4_missing_files_allows_text_hides_attachments` | 移除 `files` 后 `send.allowed=true`、`operationDecisions.attachments.allowed=false`，纯文字发送落 `confirmed` | **通过** |
| 5. 缺少永久审批回读（`/api/permission/saved` 缺失） | `adaptive_matrix_item5_missing_permission_saved_disables_only_always` | 仅 `permission_always.allowed=false`，`send`、`permission_once`、`permission_reject` 保持 `true` | **通过** |
| 6. 缺少消息 ID 关联或消息正式回读 | `adaptive_matrix_item6_missing_id_correlation_blocks_send` | `send.allowed=false` 且原因码为 `OC_CONTRACT_ID_UNSUPPORTED` / `OC_CONTRACT_MISSING`，直接发包被拒且 `prompt_count=0` | **通过** |
| 7. 用户确认后、实际派发前契约发生变化 | `adaptive_matrix_item7_contract_change_after_confirm_rejects_stale_click` | 契约移除 `/api/permission/saved` 并换代后，旧 `capabilityRevision` 点击返回 `409`，`prompt_count=0` | **通过** |
| 8. 升级前遗留排队项（缺冻结回合证据/旧代际） | `adaptive_matrix_item8_legacy_queued_item_refuses_auto_dispatch_on_new_gen` | 升级至 `9.9.9-upgraded` 并执行 `flush_outbox` 后仍保持 `queued`，`prompt_count=0` | **通过** |

## 6. 架构决策、残余差异与前序结论复述（供 M5 实机验收关注）

1. **WP-6 I5/F4 附件方案**：macOS 非逐窗 `POST /m/api/v1/session-attachment?interaction_route=opencode_native` 写盘 `0o400` + 签发 `opencode_upload_objects`（含 `expires_at <= now` 边界与失败回滚）+ `O_NOFOLLOW` 单 `fd` 读后编码 `data:` URI（消除 B8 `file://` 重开窗），同时保持显式 `windowIdentity` 非 Windows 拒绝契约不变；本轮已修复 `freeze_attachments` 的 `data:` URI 解码（Bug P0-2）并在真机 `opencode v2.6.6` 验证 `source: { type: "inline" }` SHA-256 逐字节一致。
2. **WP-6 Minor #3 残余差异**：`verify_write_authority_using` 完成 `VerifiedHttpConnection` + `/api/info` 校验后释放连接，`actions.rs` 后续业务写仍经 `source.client`（与 Windows 同封存 socket 写出略差一层，留待 7A/M5 统一）。
3. **B8 前序实测结论复述**：援引 WP-6 对 `opencode v2.6.6` 的实测结论——支持 `data:` URI（达 20 MB），且正式消息回读包含 `source: { type: "inline" }`，解码字节 SHA-256 逐字节一致。
4. **方案 B 已知边界复述**：引用 [M0a SSE 归属探测报告](2026-12-25-opencode-macos-m0a-sse-attribution-probe.md) 与 [M0a-bis 裸命令直连报告](2026-12-25-opencode-macos-m0a-bis-bare-direct-probe.md)——`opencode v2.6.6` 与 Windows 现行生产均无独立只读 SSE 活性证据；在原活服务 `A` 仅 `/api/event` 断开的 ~1–4 s 窗口内纯物理 TCP 判据仍指向同一个活服务 `A`（不会错发至其他服务 `B`、已换代旧服务或错误窗口）。
