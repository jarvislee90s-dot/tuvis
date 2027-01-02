# 2026-12-26 OpenCode macOS R2-WP6 隔离真机裸命令 N4 验收报告（A0–A10）

> **证据范围补注（2026-12-26）**　下表保留原运行结果和当时的场景名称。测试先手工起桥，注入的看板扫描源为空。A9b 是测试桥重建，A9c 未覆盖终端关闭后进程残留，A9d 未断言端口相同。契约变异夹具也未证明逐窗产品链。关于各项可采信的范围，见[日常启动实测与测试体复核](2026-12-26-opencode-macos-window-lifecycle-and-bridge.md#与隔离验收的关系)。本记录不能签收真实应用启动和双端看板。

> 脱敏说明：本报告不包含任何本机用户名、绝对路径、真实回环端口、真实 PID、会话 ID（`ses_*`）、UUID、口令、令牌、nonce 或业务正文；所有引用均已归一为 `<TMP_ISOL>`、`<PORT_A>`、`<PORT_B>`、`<PROXY_PORT>`、`<SESSION>`、`<TOKEN>`、`<INC_*>` 等占位符。

## 1. 测试环境与隔离纪律

- 操作系统 / 架构：macOS（Apple Silicon，ARM64）
- OpenCode 二进制：`opencode v2.6.6`（裸命令启动，无预启服务、无 `--server`、无 `--session`）
- 本机代理进程：系统 `python3`（Python 3.9.6）非 OpenCode 回环 TCP 服务
- 隔离目录：`<TMP_ISOL>/oc_m4_n4_<rand>`（含独立 `home`/`data`/`config`/`state`/`cache`/`tmp`/`project`/`bridge`；A10 反向代理反例服务 B 使用独立子目录 `<TMP_ISOL>/b/...` 且未安装桥插件）
- 环境变量：全程 `/usr/bin/env -i` 启动，显式设置 `OPENCODE_DISABLE_AUTOUPDATE=1`、`NO_PROXY=127.0.0.1,localhost`、`no_proxy=127.0.0.1,localhost`；`opencode.json` 固定 `autoupdate: false`、`share: "disabled"`、`model: "none/disabled-model"`（零模型调用）
- 隔离校验：`opencode debug paths` 输出 10 条路径均经 `canonicalize` 确认严格落于隔离根内（`M4_ISOLATION_OK checked_paths=10`）
- 零测试准入注入：未使用 `set_windows_operation_evidence_for_tests`，未修改 `docs/MASTER-PLAN.md`、`attribution_evidence.rs` 或 `contract/operation.rs`
- 退出清理：`CleanupGuard`（Drop）负责终止全部隔离 `tmux` 会话、子进程与服务，移除观察器登记并删除隔离根目录；验收后核验临时目录为空（`TMP_EMPTY`）且宿主 `opencode` 进程数与基线完全一致（`4 == 4`）

## 2. 本轮实测暴露并最小修复的 4 项真实缺陷

本轮隔离执行时发现并修复了以下四项缺陷，保留原有安全检查。

1. **`projection.rs` 遗漏 `cfg!(windows)` 导致 macOS 逐窗 `/view` 全量 409 `OC_DIRECTORY_MISMATCH`**
   - 根因：[projection.rs](../../../src-tauri/src/services/opencode_native/projection.rs#L8907) 中 `native_scope` 仅在 `cfg!(windows)` 下提取 `/location/directory`，R2-WP3 将 macOS 接入共享逐窗路径（`binding_scope = Some(...)`）后，`native_scope` 在 macOS 恒为 `None`。
   - 修复：改为 `if cfg!(any(windows, target_os = "macos"))`。
2. **`actions.rs` / `windows_projection.rs` `DeviceStore::with` 可重入互斥锁死锁（macOS debug/test 首发 Send 永久挂起）**
   - 根因：通过 `sample` 抓栈确认，`claim_route_and_reserve_windows_action` 持有 `DeviceStore::with` 事务锁期间调用 `windows_send_binding` → `windows_credential_v2` → `windows_binding_key` → `has_published_macos_binding_key` → 再次进入 `DeviceStore::with` 自锁（C7 要求 macOS debug/test 不缓存回退键）。
   - 修复：在 [windows_projection.rs](../../../src-tauri/src/services/opencode_native/windows_projection.rs#L2902) 新增 `windows_send_binding_with_key`，并将 `windows_binding_key` 提升为模块内可见；在 [actions.rs](../../../src-tauri/src/services/opencode_native/actions.rs#L2048) 事务锁外预取密钥并透传进事务，彻底消除重入读库（保留 C7 不缓存语义）。
3. **`macos_tcp_table.rs` 第三方代理对端分类缺少文件长度短路导致 A10 `Send` 超出 45s 预算**
   - 根因：[macos_tcp_table.rs](../../../src-tauri/src/services/opencode_native/macos_tcp_table.rs#L577) 对第三方代理进程（如 `python3`）分类时未先比较 `peer_meta.len() != expected_len`（同文件 `classify_listener` 已有此短路），每次 `established_service_peer_detailed` 调用都在 debug 构建下反复对大型 `opencode` 可执行文件做全量 SHA-256，多次复核叠加突破 `ACTION_E2E_BUDGET_MS`（45s）。
   - 修复：在 peer 分类中补齐同构的 `is_file()` + `peer_meta.len() != expected_len` 短路；修复后 A10 全流程（含正反例与服务 B）约 111s 全部通过。
4. **`bridge_unix.rs` 退役代际握手拒绝未写入诊断 `last_error`**
   - 根因：[bridge_unix.rs](../../../src-tauri/src/services/opencode_native/bridge_unix.rs#L984) 拒绝已退役代际时直接 EOF 关流（保留既有线协议契约 `n == 0`），仅打 `warn!`，未在无活跃 v2 连接时写入 `BridgeState.last_error`，导致无法通过 `status().last_error` 显式区分 `OPENCODE_BRIDGE_INCARNATION_RETIRED` 与普通断连/缺令牌。
   - 修复：仅在无活跃已注册 v2 对端时将 `OPENCODE_BRIDGE_INCARNATION_RETIRED: plugin generation is retired` 写入 `last_error`（不改变 EOF 线协议，合法 v2 重连仍自动清空）。

## 3. A0–A10 逐项真机验收结果与消息增量

运行命令：`cargo test --manifest-path src-tauri/Cargo.toml --lib services::opencode_native::macos_m4_n4::live_isolated_bare_opencode_m4_n4_acceptance -- --ignored --exact --nocapture --test-threads=1`

总结果：`1 passed; 0 failed; 0 ignored; 8463 filtered out`（耗时约 111.45s，结尾输出 `M4_N4_ACCEPTANCE_ALL_PASSED`）。

| 编号 | 场景 | 结果 | 关键断言 / 消息增量 |
| --- | --- | --- | --- |
| A0 | 隔离路径、C7 只读重试钥匙串、Unix v2 桥握手、初始逐窗 `/view` 与 S1–S8 | PASS | `checked_paths=10`；独立内存库 C7 全新库与已发布缺失密钥均 fail-closed（`unavailable`，零写入临时行）；`peer_status=ConfirmedV2`；`attributionTrack=physical_v2`；`S1–S7=ok`、`S8=idle`；`send.allowed=true`、`promote_inbox.allowed=false`（`OC_GATE_SEMANTICS_UNPROVEN`） |
| A1 | 空闲纯文本 `Send` + 同 `actionId` 重放幂等 | PASS | `200 OK`，`state=confirmed`，`users: 0 -> 1`（`+1`）；重放 `200 OK` / `confirmed`，消息数不变（`+0`）；回查 `/view` 得 `S8=ok(confirmed)` |
| A2 | 逐窗 `data:` URI 附件上传（`0o400` + `opencode_upload_objects`）与带附件发送 | PASS | 携 `windowIdentity` 上传 PNG 与 UTF-8 文本并签发 `objectId`，副本权限 `0o400`、SHA-256 精确匹配；发送 `200 OK` / `confirmed`，`users: 1 -> 2`（`+1`）；上游回读内联校验 `files_len=2`、`inline_sha_verified=2` |
| A3 | `ReadInbox` 只读查询 | PASS | `api_items=0`、`view_items=0`、`user_delta=0`（`+0`） |
| A4 | `SetAgent`（Build ↔ Plan）空闲切换与回读 | PASS | `wait_for_view_idle` 后 `200 OK` / `settled`，回读 `current` 与目标一致并切回原 agent |
| A5 | 本地队列控制（暂停 / 入队 / `legacyItems=[]` / 撤回 / rebind / 空闲派发） | PASS | `legacyItems=[]`；`retract=200 OK`；`rebind=200 OK`（`queued`）；空闲派发 `users: 2 -> 3`（`+1`）。末次全绿运行由显式 `prioritize_outbox(Idle)` 完成（`200 OK`）；在多线程运行时下亦曾观察到 1s 后台 scoped outbox worker 先行自动续派（此时 `prioritize_outbox` 返回 `400 OC_ACTION_INVALID` 防双投，`users` 仍严格 `+1`） |
| A6–A8 | D24 拒绝路径（`promote_inbox` / `prioritize_outbox(Busy)` / `Send(Steer)`） | PASS | `promote_inbox` 与 `prioritize_outbox(Busy)` 经 HTTP 缺修订头先拒 `409 OC_BINDING_STALE`，直调真实 macOS 逐窗执行入口 `execute_windows_native_action_with_revisions` 均独立硬返 `OC_GATE_SEMANTICS_UNPROVEN`；`Send(Steer)` 经 HTTP 硬返 `409 OC_GATE_SEMANTICS_UNPROVEN`；`S8=fail(d24_blocked)`；`user_delta=0`（`+0`） |
| A9a（7B） | 断桥只读降级（C3）→ 拒写 → 重启桥自动重连 `ConfirmedV2` | PASS | 断桥后 `/view` 返 `200 OK` 只读（`S4=ok`、`S5=fail(bridge_not_started)`、`S7=ok`、全部远端写禁用、`capabilities.send.reasonCode=OC_INSTANCE_OWNERSHIP_UNVERIFIED`；保留 `bindingToken` 供离线本地队列使用）；`POST /actions` 返 `409 Conflict`（当前共享 `windows_projection` 路径为 `OC_GATE_SEMANTICS_UNPROVEN`，`user_delta=0`）；重启同一 `bridge_paths` 后真实插件自动重连并恢复 `ConfirmedV2`（`same_incarnation=true`） |
| A9c（7A） | D26 同会话双窗隔离（桥在线 `ConfirmedV2`）+ C4 + C5 + C8 | PASS | 同会话开两扇裸 `opencode` 终端，`/m/api/v1/sessions` 返回 2 张独立卡且 `windowIdentity` 互异；双窗 `/view` 均 `200 OK` 且 `S1–S7=ok`、`bindingToken` 互异；`W1` 暂停入队后 `items` 含该行、`legacyItems=[]`（C4），`W2` `items=[]` 且 `legacyItems=[]`（零串窗）；关闭 `W1`（保持 `W2` 与桥在线）：向 `W1` 发新消息拒 `409 OC_GENERATION_MISMATCH`（`+0`，绝不切向 `W2`，C5）；`W1` 本地 `RetractOutbox` 成功 `200 OK`（行态转为 `not_sent(outbox_retracted)`、无剩余 `queued`、`legacyItems=[]`，C8）；`W1` 已完成动作同 `actionId` 重放返 `200 OK` 原 `ActionView`（`+0`，C8）；`W2` 独立纯文本发送成功 `200 OK` / `confirmed`（`users: 4 -> 5`，`+1`，`S8=ok(confirmed)`） |
| A10 正例 | 真机本机干净代理豁免（真实内核 `ESTABLISHED` 套接字） | PASS | 先诚实探测仅设 `HTTP_PROXY`/`HTTPS_PROXY`：`env_only_held=false`（`autoupdate: false` 下无长连）；随后经隔离惰性只读插件建立真实回环 TCP 连接至 `python3` 代理，内核核验确认 `Unique { peer: <SRV_A>, proxy_exempted: true }`；`/view` 返 `200 OK`、`S3=ok(peer_matched_with_proxy_exempt)`、`S1/S2/S4–S7=ok`；纯文本发送 `200 OK` / `confirmed`，`users: 5 -> 6`（`+1`），`S8=ok(confirmed)` |
| A10 反例 | 真机转发反向代理至第二隔离 OpenCode 服务 B（C3 只读降级） | PASS | `python3` 代理经控制端口建立到服务 B 监听端口的真实出向 TCP 连接；内核核验确认 `Rejected(ProxyForwardsToOpenCode)`；`/view` 返 `200 OK` 只读降级（非 409 崩溃，C3），`bindingToken=""`、`bindingRequired=true`、全写禁，`S3=fail(proxy_forwards_to_opencode)`、`S4=ok`、`S7=ok`；`POST /actions` 返 `409 Conflict`（`OC_BINDING_STALE`），服务 A 消息增量 `0`，服务 B 会话增量 `0` |
| A9b（7C） | Tuvis 重启旧代零复活（携真实 `bridge.json` token，无缺令牌假绿） | PASS | 从 `bridge.json` 读取真实 token，发送 `protocol: 2` 完整 `hello`：已退役 `<INC_RETIRED>` 连接以 EOF 关闭（`n == 0`），`restarted_bridge.status().await.last_error` 显式包含 `OPENCODE_BRIDGE_INCARNATION_RETIRED`；同形正向对照 `<INC_FRESH>` 收到 `prepare(nonce)`；SQLite 退役表持久化核验双行均为 `true` |
| A9d（7D） | 同端口重启换代 | PASS | 停 `<SRV_A>` 同端口起 `<SRV_B>` 后旧 `W2` 令牌发消息拒 `409 Conflict`（`OC_BINDING_STALE`），`msg_delta=0` |

## 4. S1–S8 四态矩阵汇总

| 形态 | HTTP 状态 | `S1–S7` 关键节点 | `S8` | 桌面日志特征 |
| --- | --- | --- | --- | --- |
| 可写态（无代理 / 干净代理豁免） | `200 OK` | `S1–S7=ok`（干净代理时 `S3=ok(peer_matched_with_proxy_exempt)`） | `idle` → `ok(confirmed)` / `fail(d24_blocked)` | `[opencode_connectivity] op=view track=physical_v2 failed_stage=none`（`debug!`） |
| 只读降级态（断桥 / 反向代理转发） | `200 OK`（全写禁） | 断桥：`S4=ok`、`S5=fail(bridge_not_started)`、`S7=ok`；转发代理：`S3=fail(proxy_forwards_to_opencode)`、`S4=ok`、`S7=ok` | 保持最近值 | `[opencode_connectivity] op=view track=physical_v2 failed_stage=S5\|S3`（`warn!`） |
| 拒绝 / 错误态（D24 / 换代 / 契约缺失） | `409` / `400` | 错位节点标 `fail`（如契约缺失标 `S6=fail(OC_CONTRACT_MISSING)` 且 `S5=skipped`），未跑节点保持 `skipped` | `fail(d24_blocked)` / `fail(preflight_blocked)` 等 | `[opencode_connectivity] op=action\|view ... failed_stage=...`（`warn!`） |

## 5. 遗留 C3 单测搬迁与自适应变异矩阵披露

- **C3 / C7 遗留单测搬迁**：[windows_projection.rs](../../../src-tauri/src/services/opencode_native/windows_projection.rs) 中原位于 `#[cfg(all(test, windows))] mod dispatch_lock_tests` 内的 `c3_macos_readonly_view_fallback_returns_readonly_view_with_diagnostics` 与 `c7_macos_debug_windows_binding_key_avoids_ephemeral_row_and_honors_published` 已一并迁至 `#[cfg(all(test, target_os = "macos"))] mod macos_c3_fallback_tests`（并修正 C3 夹具中遗留的 `serviceID` / `/api/info` / session / message 形状错误），macOS 实跑两项均 `1 passed; 0 failed`。
- **自适应变异矩阵披露**：[opencode_macos_adaptive_matrix.rs](../../../src-tauri/tests/opencode_macos_adaptive_matrix.rs) 第一、二部分（`adaptive_matrix_item1..8` 等）运行在 **H02 写门受控夹具层 + 本地模拟 HTTP 上游**，不替代本报告基于真实内核 TCP 对端与 `physical_v2` 逐窗观察的裸 `opencode v2.6.6` 真机验收。本轮已更新模块文档说明，并新增 `adaptive_matrix_physical_v2_contract_missing_and_partial_s6_stages`，校验缺失消息回读映射至 `S6=fail(OC_CONTRACT_MISSING)`（`S5=skipped`）以及同时缺失 `files` 与 `/api/permission/saved` 时保留纯文本 `Send` 与 `S6=ok(ready)` 而精准关闭 `attachments` 与 `permission_always`（`14 passed; 0 failed`）。

## 6. 关联文档

- 前序初版验收记录：[2026-12-25-opencode-macos-m4-n4-acceptance.md](./2026-12-25-opencode-macos-m4-n4-acceptance.md)
- 真机验收源码：[macos_m4_n4.rs](../../../src-tauri/src/services/opencode_native/macos_m4_n4.rs)
- 模拟上游契约变异矩阵：[opencode_macos_adaptive_matrix.rs](../../../src-tauri/tests/opencode_macos_adaptive_matrix.rs)
