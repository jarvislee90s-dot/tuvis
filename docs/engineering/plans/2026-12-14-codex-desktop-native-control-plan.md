# Codex Desktop App 原生操控（2.1–2.3）实施计划

> **For agentic workers:** 建议结合 `subagent-driven-development` 或 `executing-plans` 按 Task 逐项串行执行。所有复选框（`- [ ]`）必须逐项验证通过后勾选；**禁止跳步、禁止削弱既有负例、禁止隐瞒 Cargo feature 组合**。

**Goal:** 在分支 `feat/codex-desktop-macos-p1` 上，围绕已打开的官方 Codex Desktop App，按「阶段 A（Windows 普通 dev 纯文本收口 + 合并 `main`）→ 阶段 B（路径型附件 + 忙时 Tuvis 本地队列 + macOS 统一接入 `codex queue`）」落地 2.1–2.3 全部三大必做能力。

**Architecture:** Mac 与 Windows 统一以同包 `codex queue --thread <id> --message <text>` 为主发送通道（可用 `desktop_ipc` 仍优先，macOS `desktop_ax` 降级为默认关闭的应急备选），按能力指纹 `F` 自动跨小版本复用；正文读回与对账走隔离 reader 子进程；路径型附件复用 `<cwd>/.tuvis-attachments/<session_id>/` + `.git/info/exclude` 随纯文本引用发送；忙时消息留在 Tuvis 本地队列支持远程撤回、重新编辑与暂停，待线程恢复 typed `Idle` 且无未决屏障时自动按 FIFO 调 `codex queue` 派发。

**Tech Stack:** Tauri 2、Rust（Axum / rusqlite / tokio / sha2）、React 19 + TypeScript + Vitest、Node test runner、Windows PowerShell / Git Bash、macOS Cocoa/AppKit（仅保留 `desktop_ax` 应急路径）。

**上位依据：**
- 项目宪法：[docs/MASTER-PLAN.md](../../MASTER-PLAN.md)（§0.2、F2.2、F2.5、F2.6、D22–D24、§5(c) 第 6 条——**严禁修改**）
- 分支核心法案：[docs/engineering/specs/2026-12-14-codex-desktop-native-control-roadmap.md](../specs/2026-12-14-codex-desktop-native-control-roadmap.md)
- 底层协议与普通准入契约：[docs/engineering/specs/2026-12-06-codex-windows-native-queue-contract.md](../specs/2026-12-06-codex-windows-native-queue-contract.md)
- 静止 WAL 来源证明：[docs/engineering/specs/2026-12-10-codex-native-wal-freshness-vs-provenance.md](../specs/2026-12-10-codex-native-wal-freshness-vs-provenance.md)
- 后续追踪（不在本计划内）：GitHub Issue `#223`（Release 放行、极窄 Stop UI 辅助、`codex app-server` 远期托管）

---

## 执行纪律与全局红线

1. **禁止触碰**：不改 `docs/MASTER-PLAN.md`；不改 `src-tauri/src/services/usage/**`；不改 M1 候选与专用 dev 的生产逻辑（`PINNED_*`、`verified_cli`、`pin_matches`、`NQ_RUNTIME` 逐字不动）。
2. **禁止越权实发**：修复执行代理**禁止**真实 HTTP 写、真实领票、真实 `codex queue` 入队或普通页面实发（仅主会话在用户在场时执行白名单取证与实发验收）。
3. **Windows 串行构建**：本机内存紧张，所有 Cargo 命令统一走串行包装器（仓库根目录 Git Bash）：
   ```bash
   repair_cargo() {
     local subcommand="$1" rc
     shift
     bash /e/LLMproject/Github/tuvis-worktree3/.tmp-cargo-lock/run.sh "$subcommand" \
       --manifest-path src-tauri/Cargo.toml --locked --offline \
       --target x86_64-pc-windows-msvc -j 1 "$@"
     rc=$?
     printf 'cargo exit=%s\n' "$rc"
     return "$rc"
   }
   ordinary_features=windows-codex-ordinary-native-dev,native-queue-reader-tests
   normal_features=hook-listener,windows-codex-ordinary-native-dev
   ```
4. **如实披露回归口径**：旧共享链（`codex_native_queue_delivery`、`codex_native_queue_admission`、`codex_native_queue`、`native_queue_reader_process`）按 `--features native-queue-reader-tests` 核算；普通链按 `ordinary_features` 核算。每条命令报告完整 feature、命中/通过/失败/跳过与原始退出码。
5. **不留未提交长债**：阶段 A 全部验收通过并清理临时杂物后先按职责分批 `git commit`，再 `merge main` 解冲突，再开阶段 B。

---

## 文件结构与职责边界

| 阶段 / 能力 | 涉及文件 | 职责 |
| --- | --- | --- |
| 阶段 A · 2.1 读回角色 | `src-tauri/src/remote/codex_native_queue_identity/bound.rs` | 修复 `userMessage`/`agentMessage` 的 `kind`（`"user"` / `"assistant"`） |
| 阶段 A · 2.1 身份与执行 | `src-tauri/src/remote/ordinary_dev_native_send/{probe,capability}.rs`、`ordinary_dev_native_send.rs`、`codex_native_queue_delivery.rs`、`api.rs` | 单趟权威采集 + 生产单飞缓存 + 批准 CLI 对象贯穿到 `exec_queue` + 移除 async 阻塞 |
| 阶段 A · 2.1 证据与存储 | `src-tauri/src/remote/ordinary_dev_native_send/{evidence,capability,probe}.rs`、`scripts/register-ordinary-queue-evidence.mjs` | 多 `F` / 单条撤销 / 文件权限边界、安全只读 `queue_1.sqlite` 探测、契约形状统一与只读导出 |
| 阶段 A · 2.1 对账与过期票 | `src-tauri/src/remote/codex_native_queue_delivery.rs`、`codex_ipc.rs`、`ordinary_dev_native_send.rs`、`codex_native_queue.rs` | 单次绑定脱离 DB 锁对账、`NoEvidence` 禁结案、普通模式 POST/GET 过期票统一 `200 not_sent` + 封印 |
| 阶段 A · 2.1 收口 | `ordinary_dev_native_send.rs`、`lib.rs`、`server.rs`、`scripts/{dev-preflight.mjs,tauri-cargo-runner.sh}`、`src/{lib/api/remote.ts,lib/codex-windows-text-status.ts,components/CodexDesktopDiagnostic.tsx,i18n/locales/{zh,en}.json}` | 摘要域前缀、Epoch 原子化、启动/恢复顺序、诊断投影与细码、Runner 动态路径与临时目录清理 |
| 阶段 B · 2.2 路径附件 | `src-tauri/src/remote/{api,ordinary_dev_native_send,codex_native_queue,attachments}.rs`、`src/mobile/{api.ts,MessageComposer.tsx,SessionDetail.tsx}`、`src/i18n/locales/{zh,en}.json` | 放开 `<cwd>/.tuvis-attachments/<session_id>/` 路径引用发送，解除 `textOnly` 与 409 围栏 |
| 阶段 B · 2.3 忙时本地队列 | `src-tauri/src/database/dao/codex_actions.rs`、`src-tauri/src/remote/{ordinary_dev_native_send,codex_native_queue_delivery,codex_ipc,api,server}.rs`、`src/mobile/{MessageComposer.tsx,CodexQueuePanel.tsx,codexIpcApi.ts}` | 忙时入 Tuvis 本地队列（撤回/重编辑/暂停）+ 空闲自动按 FIFO 调 `codex queue` 派发 |
| 阶段 B · 跨平台 macOS | `src-tauri/src/remote/codex_native_queue_macos.rs`（新增）、`src-tauri/src/remote/{mod,api,codex_ipc,codex_ax_send}.rs`、`src-tauri/src/services/codex_desktop_ipc/probe/desktop_contract.rs`、`scripts/dev-preflight.mjs` | macOS 同包 `codex queue` 身份核验与主通道接线，`desktop_ax` 降级默认关闭应急备选 |

---

# 阶段 A：收口 Windows 普通开发态纯文本（能力 2.1）→ 冻结提交 → 合并 `main`

---

### Task 1：修复隔离读者 `bound.rs` 消息角色 `kind` 缺陷（恢复远程左右气泡区分）

**Files:**
- Modify: `src-tauri/src/remote/codex_native_queue_identity/bound.rs:1069-1084`
- Test: `src-tauri/src/remote/codex_native_queue_identity/bound.rs`（`#[cfg(test)]` 单测）

- [x] **Step 1: 写失败单测（RED）**

在 `bound.rs` 的测试模块新增单测，直接调用 `project_thread_item` 断言 `userMessage` 产出 `kind == "user"`、`agentMessage` 产出 `kind == "assistant"`（对齐 `src-tauri/src/remote/content.rs:38-39` 与 `src/mobile/SessionDetail.tsx:4011`）：

```rust
#[test]
fn project_thread_item_emits_user_and_assistant_kinds() {
    let mut out = Vec::new();
    project_thread_item(
        &mut out,
        Some("turn-1"),
        "userMessage",
        r#"{"content":[{"type":"text","text":"hi"}]}"#,
        Some(1_700_000_000_000),
    );
    project_thread_item(
        &mut out,
        Some("turn-1"),
        "agentMessage",
        r#"{"text":"你好！有什么我可以帮你？"}"#,
        Some(1_700_000_001_000),
    );
    assert_eq!(out.len(), 2);
    assert_eq!(out[0].role, "user");
    assert_eq!(out[0].kind, "user");
    assert_eq!(out[1].role, "assistant");
    assert_eq!(out[1].kind, "assistant");
}
```

- [x] **Step 2: 运行单测确认 RED**

Run:
```bash
repair_cargo test --features "$ordinary_features" --lib project_thread_item_emits_user_and_assistant_kinds -- --test-threads=1
```
Expected: FAIL，断言 `left: "text", right: "user"`。

- [x] **Step 3: 最小实现（GREEN）**

修改 `src-tauri/src/remote/codex_native_queue_identity/bound.rs:1069-1084`：

```rust
    match item_type {
        "userMessage" => {
            let text = join_text_parts(value.get("content"));
            if !text.trim().is_empty() {
                push_text("user", "user", text, false);
            }
        }
        "agentMessage" => {
            let text = value
                .get("text")
                .and_then(|text| text.as_str())
                .unwrap_or_default();
            if !text.trim().is_empty() {
                push_text("assistant", "assistant", text.to_string(), false);
            }
        }
```

- [x] **Step 4: 复跑单测与 reader 回归确认 GREEN**

Run:
```bash
repair_cargo test --features "$ordinary_features" --lib project_thread_item_emits_user_and_assistant_kinds -- --test-threads=1
repair_cargo build --features "$normal_features" --bin tuvis
repair_cargo test --features "$ordinary_features" --lib ordinary_dev_native_send_reader_process_tests -- --test-threads=1
```
Expected: 全部 PASS，exit 0。

---

### Task 2：闭合身份链、落地单飞缓存并将已批准 CLI 对象贯穿到执行边界

**Files:**
- Modify: `src-tauri/src/remote/ordinary_dev_native_send/probe.rs:18-456`
- Modify: `src-tauri/src/remote/ordinary_dev_native_send/capability.rs:125-162,285-298,592-620`
- Modify: `src-tauri/src/remote/ordinary_dev_native_send.rs:1018-1068,1251-1255,1350-1500,1680-1886`
- Modify: `src-tauri/src/remote/codex_native_queue_delivery.rs:820-970`
- Modify: `src-tauri/src/remote/api.rs:5840-5905`
- Test: `src-tauri/src/remote/server/ordinary_dev_native_send_tests.rs`

- [x] **Step 1: 写行为级 RED 用例**

在 `ordinary_dev_native_send_tests.rs` 新增 4 条测试：
1. `ordinary_dev_native_send_identity_rejects_unverified_family_zero_cli_spawn`：伪包族命中时 `collect_ordinary_host_and_cli` 零 CLI spawn。
2. `ordinary_dev_native_send_approved_cli_flows_to_executor_and_blocks_drift`：在单飞锁内能力门通过后若外部漂移宿主代际或 CLI 身份戳，执行器计数必为 `0`；正常路径下 `exec_queue` 收到的 `cli_path` 与能力门批准的对象完全一致。
3. `ordinary_dev_native_send_probe_cache_hot_hit_zero_respawn`：同一 `ProbeCacheKey` 连续评估两次，声明探针计数为 `2`（仅冷填充一次 `--version` + 一次 `queue --help`），热命中零增量。
4. `ordinary_dev_native_send_explicit_route_get_stays_in_ordinary_entry`：普通运行态下带 `?codexRoute=desktop_native_queue` 的 GET 不绕开 `send_info_ordinary` 落入 `codex_app_text_orchestrator::send_info_projection`。

- [x] **Step 2: 运行新用例确认 RED**

Run:
```bash
repair_cargo test --features "$ordinary_features" --lib ordinary_dev_native_send_identity_rejects_unverified_family_zero_cli_spawn -- --test-threads=1
repair_cargo test --features "$ordinary_features" --lib ordinary_dev_native_send_approved_cli_flows_to_executor_and_blocks_drift -- --test-threads=1
repair_cargo test --features "$ordinary_features" --lib ordinary_dev_native_send_probe_cache_hot_hit_zero_respawn -- --test-threads=1
repair_cargo test --features "$ordinary_features" --lib ordinary_dev_native_send_explicit_route_get_stays_in_ordinary_entry -- --test-threads=1
```
Expected: 均编译通过并按预期 FAIL。

- [x] **Step 3: 实现单趟权威采集、流式摘要与单飞缓存（`probe.rs` & `capability.rs`）**

1. **删除** `probe.rs::probe_cli_sha256`（禁止 `std::fs::read` 整文件读入 377MB 内存）。
2. 将 `collect_ordinary_host_facts` 与 `ordinary_host_facts_for_delivery` 合并为唯一采集内核 `collect_ordinary_host_and_cli() -> Option<VerifiedOrdinaryHost>`：
   ```rust
   pub(crate) struct VerifiedOrdinaryHost {
       pub host_generation: String,
       pub package_full_name: String,
       pub package_family_name: String,
       pub install_root: std::path::PathBuf,
       pub host_exe: std::path::PathBuf,
       pub host_pid: u32,
       pub host_create_time: String,
       pub cli_path: std::path::PathBuf,
       pub cli_identity: (u64, u64),
       pub cli_len: u64,
       pub cli_mtime: u64,
       pub cli_sha256: String,
   }
   ```
   单次进程快照 → `pick_main_host` → 单次 `ProcessProbe::open` → 核 `is_alive()` + `start_time_matches` + **`family == OFFICIAL_PACKAGE_FAMILY`** + `same_file_identity_no_reparse(image, install_root/app/ChatGPT.exe)` + `open_cli_shared_read(&install_root)` → 在该句柄上流式 `sha256_of_reader`（或命中同 `(package_full_name, cli_identity, cli_len, cli_mtime)` 缓存直接复用 `cli_sha256` / `cli_version` / `argv`）。
3. `probe_argv_declarations` 一次 `--version` + 一次 `queue --help` 同时返回 `(cli_version, ArgvContract)`，不再额外 spawn 第二次 `--version`。
4. 启用进程内单飞缓存 `ORDINARY_PROBE_CACHE: OnceLock<Mutex<HashMap<ProbeCacheKey, CachedProbeEntry>>>`（带失败退避窗口，如 5s，避免失败风暴）。
5. `observe_facts_inner(host_generation, expected, startup)` 必须核验 `collected.host_generation == host_generation`，否则保守失败（不再忽略形参）。
6. 将 `HostFacts.host_alive_and_signed` 更名为 `host_alive_and_appx_verified`（如实表达仅核 Appx 包族+存活+安装根文件身份，不虚称 PE Authenticode 验签）。

- [x] **Step 4: 批准 CLI 对象贯穿执行边界 + 清除 async 线程阻塞**

1. 在 `OrdinaryCapabilitySnapshot` 增加 `cli_path: std::path::PathBuf` 与 `cli_identity_stamp: (u64, u64, u64, u64)`（`(vol, index, len, mtime)`），`same_facts_as` 同步比对 `cli_path` 与 `cli_identity_stamp`。
2. `api.rs::session_send_info`（L5849-5905）：
   - 先判定 `ordinary_dev_native_send::assembled()` 再进入普通分支；
   - 删除调用前的同步 `probe_host_generation(&session.id)` 以及 `send_info_ordinary` 被遮蔽的 `host_generation` 形参；
   - 普通运行态下显式带 `codexRoute=desktop_native_queue` 的请求同样走 `send_info_ordinary`（不落入 `codex_app_text_orchestrator::send_info_projection`）。
3. `ordinary_dev_native_send.rs::session_send_ordinary`（L1357）与 `codex_native_queue_delivery.rs::deliver_native_queue_with`（L822-966）：
   - 所有宿主探测、能力门、`ReadBusyA`、`CaptureWatermarkA` 全部放入 `tokio::task::spawn_blocking`（移入前捕获 `capture_reader_port()`）。
   - `deliver_native_queue_with` 普通分支在单飞锁内通过 `ordinary_write_capability_gate` 后，**不再**调用 `probe_host_facts` 重新采一遍；直接以能力门批准的 `fresh.cli_path` / `fresh.package_version` / `fresh.cli_version` / `fresh.host_generation` 进入冻结事务与 `run_queue_once`（并在 `exec_queue` 前核对 `cli_path` 当前文件身份戳与批准值一致）。

- [x] **Step 5: 复跑测试确认 GREEN**

Run:
```bash
repair_cargo test --features "$ordinary_features" --lib ordinary_dev_native_send_ -- --test-threads=1
repair_cargo test --features native-queue-reader-tests --lib codex_native_queue_delivery -- --test-threads=1
```
Expected: 全部 PASS，exit 0。

---

### Task 3：修复证据文件规则、加固 `queue_1.sqlite` 探测与统一契约形状

**Files:**
- Modify: `src-tauri/src/remote/ordinary_dev_native_send/evidence.rs:130-225`
- Modify: `src-tauri/src/remote/ordinary_dev_native_send/capability.rs:528-745`
- Modify: `src-tauri/src/remote/ordinary_dev_native_send/probe.rs:520-1097`
- Modify: `src-tauri/src/remote/ordinary_dev_native_send.rs:1808-1886`
- Modify: `scripts/register-ordinary-queue-evidence.mjs:270-366`
- Modify: `scripts/register-ordinary-queue-evidence.test.mjs`
- Test: `src-tauri/src/remote/server/ordinary_dev_native_send_tests.rs`

- [x] **Step 1: 写 RED 用例覆盖全部证据/存储/契约缺口**

新增测试覆盖：
1. `ordinary_dev_native_send_capability_multi_f_and_scoped_revoke`：证据文件同时含 `(op, F1, revoked=true)` 与 `(op, F2, revoked=false)` 时，查询 `F2` 仍返回 `Usable(F2)`，查询 `F1` 返回 `Unusable("evidence_revoked")`；仅含有效 `F1` 而当前观测为 `F2` 时，返回 `Absent`（`EnqueueLoadedIdleText` 报 `write_evidence_pending`，但 `QueueArgv` / `QueueStorage` / `FormalRecords` 保持 `allowed=true`）。
2. `ordinary_dev_native_send_capability_preserves_revoked_and_corrupted_diagnostic`：`EvidenceLoad::Unusable("evidence_revoked")` 与 `Unusable("evidence_corrupted")` 透传对应 `diagnostic_code`，不被压成 `write_evidence_pending`。
3. `ordinary_dev_native_send_capability_storage_probe_rejects_reparse_and_creates_no_shm`：无 `-shm` 的 `queue_1.sqlite` 目录经 `read_queue_storage_contract` 探测后**不创建** `-shm` 文件；重解析点路径直接返回 `None`。
4. `ordinary_dev_native_send_capability_live_shapes_match_golden_vector`：生产 `parse_queue_usage`（含 `--message` 与 `--thread` 乱序、含可选段 `[--profile <P>]`）、`read_table_contract`、`formal_contract_from_expected` 产出的三项契约与 `canonical_*_contract()` 及 `register-ordinary-queue-evidence.test.mjs` 黄金向量算出的 `F` **逐字一致**。

- [x] **Step 2: 运行确认 RED**

Run:
```bash
repair_cargo test --features "$ordinary_features" --lib ordinary_dev_native_send_capability_ -- --test-threads=1
node --test scripts/register-ordinary-queue-evidence.test.mjs
```
Expected: 新增 4 条均 FAIL。

- [x] **Step 3: 实现 `evidence.rs` 按 `(operation, F)` 查找 + Windows 文件安全边界**

1. 修改 `parse_evidence(json: &str, operation: &str, target_fingerprint: &str) -> EvidenceLoad`：
   - JSON/schema 非法 → `Unusable("evidence_corrupted")`；
   - 筛选 `record.operation == operation && record.fingerprint == target_fingerprint`：
     - 空 → `Absent`；
     - 任一 `revoked == true` → `Unusable("evidence_revoked")`；
     - 多条冲突或任一条 `!is_usable()` → `Unusable("evidence_corrupted")`；
     - 唯一有效 → `Usable(record.to_semantic())`。
2. `load_for_runtime(operation: &str, target_fingerprint: &str) -> EvidenceLoad` 在 Windows 非测试构建读取前校验：
   - 路径与父目录无 `FILE_ATTRIBUTE_REPARSE_POINT`；
   - `FILE_FLAG_OPEN_REPARSE_POINT` 打开确认普通文件且大小 `<= 256 * 1024` 字节；
   - 校验文件所有者 SID 等于当前进程用户 token SID。
3. `scripts/register-ordinary-queue-evidence.mjs`：`writeStore` 增加同目录独占锁文件（`wx` 标志 + 释放清理）与拒绝重解析点路径。

- [x] **Step 4: 修复 `capability.rs` 与 `probe.rs` 存储探测/契约形状对齐/导出辅助**

1. `capability.rs::evaluate_one` 接收 `evidence: &EvidenceLoad`：
   - `QueueArgv` / `QueueStorage` / `FormalRecords` 仅校验当前观测结构合法性（不再用旧 `F` 证据把它们判坏）；
   - `EnqueueLoadedIdleText` 显式区分 `EvidenceLoad::Unusable(code)`（透传 `evidence_revoked` / `evidence_corrupted`）、`EvidenceLoad::Absent`（`write_evidence_pending`）与 `EvidenceLoad::Usable(ev)`（比对 `ev.fingerprint == current`）。
2. `probe.rs::read_queue_storage_contract`：
   - 校验 `codex_home` 与 `queue_1.sqlite` 无重解析点，记录读前 `(volume_serial, file_index)`；
   - 若存在 `-wal` 且缺 `-shm` 则拒绝返回 `None`（绝不让 SQLite 自动创建 `-shm`）；通过既有 `windows_sqlite` 受控只读原语打开查询 `_sqlx_migrations` 与两张表结构；
   - 读后复核 `queue_1.sqlite` 的 `(volume_serial, file_index)` 与读前一致。
3. `probe.rs::parse_queue_usage`：
   - `required_params` 按 `param.name` 字典序固定排序；
   - `forbidden_params` 仅检查剥离可选段后的 `target_block`（不误杀 `[...]` 可选参数）；
   - 检查 `Options:` 段存在 `--thread` 与 `--message` 说明行。
4. 统一 `read_table_contract`、`formal_contract_from_expected`、`canonical_storage_contract`、`canonical_formal_contract` 与 `scripts/register-ordinary-queue-evidence.test.mjs` 的黄金向量字段形状（`checksum` 仅在非空时输出、`primary_key_order` 仅在复合主键 `pk > 1` 或统一规则下输出、`state_columns`/`history_columns`/`originators`/规则串全链路唯一规范），并在 `probe.rs` 提供 `export_observed_contracts_json(&ObservedFacts)` 只读导出函数供主会话白名单取证直接复用。

- [x] **Step 5: 复跑验证 GREEN**

Run:
```bash
node --test scripts/register-ordinary-queue-evidence.test.mjs
repair_cargo test --features "$ordinary_features" --lib ordinary_dev_native_send_capability_ -- --test-threads=1
```
Expected: 全绿，exit 0。

---

### Task 4：对账单次绑定、`NoEvidence` 禁结案与普通模式过期原票全链路

**Files:**
- Modify: `src-tauri/src/remote/codex_native_queue_delivery.rs:1255-1385,1933-2067,2385-2475`
- Modify: `src-tauri/src/remote/codex_ipc.rs:4775-4985`
- Modify: `src-tauri/src/remote/codex_native_queue.rs:1284-1352`
- Modify: `src-tauri/src/remote/ordinary_dev_native_send.rs:1327-1388,1742-1761,2010-2060`
- Test: `src-tauri/src/remote/server/ordinary_dev_native_send_tests.rs`

- [x] **Step 1: 写 RED 用例**

新增 4 条整链 router 用例：
1. `ordinary_dev_native_send_reconcile_uses_single_binding_off_db_lock`：模拟已登记动作在 `queued_waiting` 状态走 `GET /codex/action` 和同票重放 `POST /session-send`，断言每次核对只做 **1 次** `ResolveApprovedA` + `VerifyBoundA`，随后复用同一绑定做 `ReadBusyA` 和 `ReadAppendEvidenceA`。
2. `ordinary_dev_native_send_reconcile_no_evidence_never_settles_or_clears_barrier`：追加段含完整回复与 `TurnComplete`，但 `ReadBusyA` 返回 `NoEvidence`，断言停在 `observed_in_thread`、`compat_outstanding == 1`，不结案、不释放屏障；随后 `ReadBusyA` 变为 `Idle` 才结案 `replied_completed` 并释放屏障。
3. `ordinary_dev_native_send_expired_ticket_post_seals_and_returns_not_sent_projection`：原票过期后 `POST /session-send` 返回 `200 OK`、完整结构（`status="desktop_native_queue_not_sent"`, `route="desktop_native_queue"`, `actionId`, `phase="not_sent"`, `draftMayBeKept=true`），且 DB 中 `ticket.disposition == "expired"`。
4. `ordinary_dev_native_send_expired_ticket_get_action_seals_without_m1_file`：普通模式下无 M1 批准文件，`GET /codex/action?action_id=...&nq_thread_id=...&action_ticket=...` 返回 `200 desktop_native_queue_not_sent` 而非 `403`。

- [x] **Step 2: 运行确认 RED**

Run:
```bash
repair_cargo test --features "$ordinary_features" --lib ordinary_dev_native_send_reconcile_ -- --test-threads=1
repair_cargo test --features "$ordinary_features" --lib ordinary_dev_native_send_expired_ticket_ -- --test-threads=1
```
Expected: 4 条均 FAIL。

- [x] **Step 3: 抽取普通对账单次绑定并移出 DB 锁**

1. 在 `ordinary_dev_native_send.rs` 新增 `reconcile_ordinary_action_async(st, action_id, thread_id, now)`：
   - 阶段 ①（短 DB 读）：校验 `codex_actions` 与 `codex_native_queue_ticket` 归属并读取 `NativeQueueActionFacts`（释放 DB 锁）；
   - 阶段 ②（`tokio::task::spawn_blocking`，不持 DB 锁）：执行 1 次官方宿主身份采集（校验 `OFFICIAL_PACKAGE_FAMILY`）+ 1 次 `bind_action_target_readonly`，用同一 `(locator, expected, startup)` 顺序调用 `read_busy_with_expected_and_scope` 与 `read_append_evidence_with_expected_and_scope`；
   - 阶段 ③（短 DB 写事务）：复核行仍在可推进态后调 `reconcile_events` 做 CAS 单调推进。
2. 将 `codex_ipc.rs::native_queue_action_status` 改为 `async fn`，与 `codex_native_queue_delivery.rs::fast_check_existing` 普通分支共用上述函数。
3. 修复 `codex_native_queue_delivery.rs::reconcile_events`（L2440）：
   ```rust
   // 仅明确 Idle 才允许结案并释放屏障；Busy 与 NoEvidence 均保持 ObservedInThread。
   if busy != NativeQueueReconcileBusy::Idle {
       return Ok(Some(facts.clone()));
   }
   ```

- [x] **Step 4: 修复普通模式 POST 与 GET 过期原票处理**

1. `ordinary_dev_native_send.rs::session_send_ordinary`（L1350-1355）：过期分支改调 `dao::inspect_or_expire_native_queue_ticket_conn`（批准闭包用 `device_valid(conn, device_id, now)`），返回 `crate::remote::codex_native_queue::native_queue_delivery_response(NativeQueueDeliveryOutcome::Projected(project_native_queue_expired_not_sent(action_id)))`。
2. `codex_ipc.rs::native_queue_action_status`（L4863-4870）：`approved` 闭包按 `candidate` / `ordinary` 分流：
   ```rust
   &|conn| {
       if candidate {
           super::codex_native_queue::is_device_approved_conn(conn, &device_id)
       } else {
           super::pairing::device_valid(conn, &device_id, now)
       }
   }
   ```

- [x] **Step 5: 复跑验证 GREEN**

Run:
```bash
repair_cargo test --features "$ordinary_features" --lib ordinary_dev_native_send_ -- --test-threads=1
repair_cargo test --features native-queue-reader-tests --lib codex_native_queue_delivery -- --test-threads=1
```
Expected: 全部 PASS，exit 0。

---

### Task 5：修复摘要域前缀、Epoch 原子化、启动/恢复门、诊断投影与 Runner 垫片

**Files:**
- Modify: `src-tauri/src/remote/ordinary_dev_native_send.rs:88-200,1018-1246,1514-1886`
- Modify: `src-tauri/src/lib.rs:755-830`
- Modify: `src-tauri/src/remote/server.rs:3015-3050`
- Modify: `scripts/tauri-cargo-runner.sh`、`scripts/dev-preflight.mjs`、`scripts/dev-preflight.test.mjs`
- Modify: `src/lib/api/remote.ts`、`src/lib/codex-windows-text-status.ts`、`src/components/CodexDesktopDiagnostic.tsx`、`src/i18n/locales/zh.json`、`src/i18n/locales/en.json`
- Test: `src-tauri/src/remote/server/ordinary_dev_native_send_tests.rs`、`tests/mobile/CodexWindowsTextDevFlow.test.tsx`

- [x] **Step 1: 写 RED 用例（Rust + Vitest + Node）**

1. Rust：断言 `send_info_ordinary` 的 `pairingScope == codex_native_queue::pairing_scope(device)`、`hostGenerationDigest == codex_native_queue::host_generation_digest(&gen)`；断言成功与拒绝均带 `environment: "ordinary_native"` 与 `preferences`；能力拒绝带精确 `diagnosticCode`（如 `write_evidence_pending`）；用 `std::sync::Barrier` 构造读设置后、插入簿前调用 `advance_settings_epoch()`，断言旧 offer 永不入簿。
2. Vitest：在 `CodexWindowsTextDevFlow.test.tsx` 断言 `diagnosticCode: "write_evidence_pending"` / `"evidence_revoked"` 与 `nq_action_unresolved` 渲染精确可读中文/英文提示，且已装配普通态带 `preferences` 时不渲染「无法读取发送设置」。
3. Node：在 `dev-preflight.test.mjs` 断言 `tauri-cargo-runner.sh` 无硬编码机器路径且不重复拼 `--manifest-path`，overlay 临时目录注册了退出清理钩子。

- [x] **Step 2: 运行确认 RED**

Run:
```bash
node --test scripts/dev-preflight.test.mjs
pnpm exec vitest run tests/mobile/CodexWindowsTextDevFlow.test.tsx
repair_cargo test --features "$ordinary_features" --lib ordinary_dev_native_send_ -- --test-threads=1
```
Expected: 新增断言 FAIL。

- [x] **Step 3: 逐项修复（GREEN）**

1. **摘要域**（`ordinary_dev_native_send.rs:1159-1204`）：
   - `pairingScope` 改用 `crate::remote::codex_native_queue::pairing_scope(device_id)`；
   - `hostGenerationDigest` 改用 `crate::remote::codex_native_queue::host_generation_digest(&host_generation)`。
2. **Epoch 原子化与清死代码**（`ordinary_dev_native_send.rs`）：
   - `evaluate_eligibility` 在读设置**之前**捕获 `eligibility_epoch = runtime.settings_epoch()` 并返回在 `OrdinaryEligibility` 中；
   - `publish_offer_checked(runtime, eligibility_epoch, offer, now)` 在同一把 `OFFER_BOOK` 锁内校验 `runtime.settings_epoch() == eligibility_epoch`、校验容量并插入（offer 存 `eligibility_epoch`）；`advance_settings_epoch` 在同一把 `OFFER_BOOK` 锁内递增 `settings_epoch` 并清空 `entries`；
   - 删除死代码：`device_is_approved`、`approved_roots`、`offer_locator`、`ORDINARY_PACKAGE_VERSION`、`ORDINARY_CLI_VERSION` 与重复的 `let now`。
3. **启动与恢复顺序**：
   - `src-tauri/src/lib.rs:761-825`：将 `startup_install_if_eligible` 移到 `env_logger` 初始化与 `database::init()` **之后**、listener 启动之前，记录日志（不再 `let _ = ...`）；
   - `src-tauri/src/remote/server.rs:3020-3044`：仅在 `ordinary_dev_native_send::assembled()` 时进入普通恢复门，先重置 `RECOVERY_STATE` 为 `Unrecovered`，恢复成功才置 `Ready`，失败置 `Failed`。
4. **诊断投影与前端文案**：
   - `ordinary_write_capability_gate` 错误类型改为 `(reason_code, diagnostic_code)`；`send_info_ordinary` 与 `refused()` 携带本次读到的 `preferences`（仅设置不可读时省略）、`environment: "ordinary_native"` 与可选 `diagnosticCode`；
   - 同步更新 `remote.ts`、`codex-windows-text-status.ts`（映射 `write_evidence_pending` / `evidence_revoked` / `evidence_corrupted` / `package_family_mismatch` / `cli_outside_package` / `argv_contract_missing` / `queue_storage_changed` / `formal_records_changed` / `probe_in_flight` / `probe_unavailable` / `nq_action_unresolved` / `nq_data_root_not_isolated`）、`CodexDesktopDiagnostic.tsx`、`zh.json`、`en.json`。
5. **Runner 垫片与清理**：
   - `scripts/tauri-cargo-runner.sh`：用 `SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"` 与 `ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"` 替代硬编码路径，清理矛盾注释，检测参数中未含 `--manifest-path` 时才补；
   - `scripts/dev-preflight.mjs`：清理矛盾注释，在 `launchNormalDev` 退出/SIGINT/SIGTERM 时 `rmSync(path.dirname(plan.overlay), { recursive: true, force: true })`。

- [x] **Step 4: 复跑验证 GREEN**

Run:
```bash
node --test scripts/dev-preflight.test.mjs scripts/register-ordinary-queue-evidence.test.mjs
pnpm check:i18n
pnpm exec vitest run tests/mobile/CodexWindowsTextDevFlow.test.tsx tests/mobile/CodexNativeQueueFlow.test.tsx tests/mobile/CodexSendFlow.test.tsx tests/settings/CodexWindowsTextSettings.test.tsx
repair_cargo test --features "$ordinary_features" --lib ordinary_dev_native_send_ -- --test-threads=1
```
Expected: 全部 PASS，exit 0。

---

### Task 6：阶段 A 完整验收门禁 → 清理提交 → 合入 `main`

**Files:**
- Modify: `src-tauri/src/remote/ordinary_dev_native_send_reader_process_tests.rs`（补真 Store 5 步贯穿测试）

- [x] **Step 1: 补齐真 Store 贯穿 5 步真进程测试**

在 `ordinary_dev_native_send_reader_process_tests.rs` 新增 `ordinary_reader_process_from_real_store_five_steps`：创建真实临时 `tuvis.db` → 经 `install_runtime_from_sources` 从 `PRAGMA database_list.main` 取 `reader_data_root` → 驱动刚构建的 `tuvis.exe` 子进程依次走完 `ResolveApprovedA` → `VerifyBoundA` → `ReadBusyA(Idle)` → `CaptureWatermarkA` → `ReadMessagesA`，断言哨兵、`kind == "user" / "assistant"` 与三个全局槽为空。

- [x] **Step 2: 串行跑完全套隔离回归闸门**

```bash
node --test scripts/dev-preflight.test.mjs scripts/register-ordinary-queue-evidence.test.mjs
pnpm check:i18n
pnpm exec vitest run tests/mobile/CodexWindowsTextDevFlow.test.tsx tests/mobile/CodexNativeQueueFlow.test.tsx tests/mobile/CodexSendFlow.test.tsx tests/settings/CodexWindowsTextSettings.test.tsx
repair_cargo check --features "$normal_features"
repair_cargo build --features "$normal_features" --bin tuvis
repair_cargo test --features "$ordinary_features" --lib ordinary_dev_native_send_ -- --test-threads=1
repair_cargo test --features "$ordinary_features" --lib ordinary_dev_native_send_reader_process_tests -- --test-threads=1
repair_cargo test --features "$ordinary_features" --lib cli_cache_fixture_ -- --test-threads=1
repair_cargo test --features "$ordinary_features" --lib codex_actions -- --test-threads=1
repair_cargo test --features "$ordinary_features" --lib windows_sqlite::probes -- --test-threads=1
repair_cargo test --features "$ordinary_features" --lib dual_proof_tests -- --test-threads=1
repair_cargo test --features native-queue-reader-tests --lib codex_native_queue_delivery -- --test-threads=1
repair_cargo test --features native-queue-reader-tests --lib codex_native_queue_admission -- --test-threads=1
repair_cargo test --features native-queue-reader-tests --lib codex_native_queue -- --test-threads=1 --skip cli_cache_cold_then_hot_on_real_install_root --skip cli_cache_identity_stamp_mismatch_revalidates
repair_cargo test --features native-queue-reader-tests --test native_queue_reader_process -- --test-threads=1
```
Expected: 全部 exit 0（另单独实跑两条旧包用例按 R5 单列记录）。

- [x] **Step 3: 独占实跑 `pnpm tauri:dev` 启动/退出清锁门禁**

观察 `[cargo-lock] acquired … running: cargo run …`、普通 feature、窗口正常打开；受控关闭后确认子进程零残留、临时 overlay 目录已清理、锁已释放。

- [x] **Step 4: 主会话白名单取证 + 登记 + 用户在场普通页面实发验收**

1. 主会话对白名单线程“设计FCN收益案例图解”执行唯一一次无害入队取证，用 Task 3 的只读契约导出辅助生成脱敏 JSON 报告；
2. 审阅后执行 `node scripts/register-ordinary-queue-evidence.mjs --report <报告> --verify-only` → `--register`；
3. 用户在场启动 `pnpm tauri:dev`，普通页面打开目标卡确认左右气泡正常区分，发一条纯文本，确认 `queued_waiting → observed_in_thread → replied_completed` 与回复读回完整。

- [x] **Step 5: 清理工作区临时杂物、分批 Commit 并合入 `main`**

清理 `.rebuild/`、`.tmp-m2/`、`.tmp-nq-split/`、`.tmp-t3-smoke.ps1`、`src-tauri/src-tauri/`、`target/` 等未跟踪临时物，按职责分批 `git commit` 冻结阶段 A 基线；随后 `git fetch origin` 并 `git merge origin/main`，解冲突后复跑 Step 2 核心回归确认全绿，进入阶段 B。

---

# 阶段 B：合完 `main` 后补齐能力 2.2、2.3 与 macOS 统一接入

---

### Task 7（能力 2.2）：放开 `desktop_native_queue` 路径型附件发送

**Files:**
- Modify: `src-tauri/src/remote/ordinary_dev_native_send.rs`（解除 `<image path=` / `<file path=` 拦截与 `textOnly` 标记）
- Modify: `src-tauri/src/remote/api.rs`（普通原生队列分支放行路径引用附件；M1 候选保持原围栏不变）
- Modify: `src-tauri/src/remote/attachments.rs`（确认 `<cwd>/.tuvis-attachments/<session_id>/` 路径归属核验）
- Modify: `src/mobile/api.ts`、`src/mobile/MessageComposer.tsx`、`src/i18n/locales/{zh,en}.json`
- Test: `src-tauri/src/remote/server/ordinary_dev_native_send_tests.rs`、`tests/mobile/CodexNativeQueueFlow.test.tsx`

- [x] **Step 1: 写 RED 用例（Rust + Vitest）**

1. Rust：普通运行态下 `GET /session-send-info` 返回 `textOnly: false`、`attachmentMode: "path_reference"`（或复用既有附件能力字段）；先上传文件到 `<cwd>/.tuvis-attachments/<session_id>/`，再带 `<image path="...">` / `<file path="...">` 调 `POST /session-send` 走 `desktop_native_queue`，断言替身 `exec_queue` 收到精确带路径的原文并计次 `1`；若路径逃逸 `<cwd>/.tuvis-attachments/<session_id>/`（如 `..` 或指向外部敏感路径）仍拒绝 `409` 零执行。M1 候选保持 `textOnly: true` 不变。
2. Vitest：在 `CodexNativeQueueFlow.test.tsx` 断言普通 `desktop_native_queue` 支持选文件/粘贴图片上传并展示「以本地路径引用发送」轻提示。

- [x] **Step 2: 运行确认 RED**

Run:
```bash
repair_cargo test --features "$ordinary_features" --lib ordinary_dev_native_send_attachment_ -- --test-threads=1
pnpm exec vitest run tests/mobile/CodexNativeQueueFlow.test.tsx
```
Expected: 新增用例 FAIL。

- [x] **Step 3: 最小实现（GREEN）**

1. 在 `ordinary_dev_native_send.rs` 新增 `validate_path_reference_attachments(session_cwd, session_id, text)`：提取文本中所有 `<image path="...">` / `<file path="...">`，校验每个路径经规范化后严格位于 `<session_cwd>/.tuvis-attachments/<session_id>/` 且无重解析点；通过后放行（不再因包含 `<image path=` / `<file path=` 返 `409`）。
2. `send_info_ordinary` 返回 `textOnly: false`、`attachmentUploadOnly: false`、`attachmentReferenceMode: "local_path"`；`MessageComposer.tsx` 据此开放选文件/拖拽/粘贴上传，并在输入区下方给出双语提示「附件将保存至项目 `.tuvis-attachments/` 并以本地路径引用发送」。
3. `zh.json` / `en.json` 同步补键。

- [x] **Step 4: 复跑验证并 Commit**

Run:
```bash
pnpm check:i18n
pnpm exec vitest run tests/mobile/CodexNativeQueueFlow.test.tsx tests/mobile/MessageComposer.test.tsx
repair_cargo test --features "$ordinary_features" --lib ordinary_dev_native_send_ -- --test-threads=1
```
Expected: 全部 PASS，exit 0；随后提交 `feat(codex): allow workspace path-reference attachments over native queue`。

---

### Task 8（能力 2.3 · 后端）：忙时 Tuvis 本地队列（撤回 / 重编辑 / 暂停 + 空闲自动 `codex queue` 派发）

**Files:**
- Modify: `src-tauri/src/database/dao/codex_actions.rs`（普通原生队列本地待发项的入队、列表、撤回、重编辑与原子 claim）
- Modify: `src-tauri/src/remote/ordinary_dev_native_send.rs`（忙时入本地队入口、空闲自动派发循环钩子）
- Modify: `src-tauri/src/remote/codex_ipc.rs`、`src-tauri/src/remote/api.rs`、`src-tauri/src/remote/server.rs`（复用既有队列查询/撤回/编辑/暂停路由）
- Test: `src-tauri/src/remote/server/ordinary_dev_native_send_tests.rs`

- [ ] **Step 1: 写 RED 用例**

新增 5 条后端整链用例：
1. `ordinary_dev_native_send_busy_enqueues_to_local_queue_zero_cli`：线程 `ReadBusyA == Busy` 时，远程提交消息入 Tuvis 本地队列（`state='queued', route='desktop_native_queue'`），`cli_exec_count == 0`，不写 `queue_1.sqlite`。
2. `ordinary_dev_native_send_local_queue_retract_and_edit_before_claim`：未 claim 前支持 `POST` 撤回（置 `cancelled`）与重新编辑正文（更新待发正文与 `payload_hash`）；撤回后不再派发。
3. `ordinary_dev_native_send_local_queue_auto_flushes_on_idle_fifo`：线程恢复 `Idle` 且无未决屏障、未暂停时，调度器按 FIFO 原子 claim 队首，走「新鲜绑定 → 冻结水位 → 单次 `codex queue` → 只读对账」，且 claim 后再调撤回/编辑必拒 `409`（单所有权不可回投）。
4. `ordinary_dev_native_send_local_queue_respects_pause_and_barrier`：暂停态或存在未决屏障时零派发；重启后未 claim 项保留在本地队，已 claim 项按保守 `unknown` 恢复不重投。
5. `ordinary_dev_native_send_local_queue_m1_unaffected`：M1 候选忙时仍直接拒 `nq_thread_busy`，不入本地队。

- [ ] **Step 2: 运行确认 RED**

Run:
```bash
repair_cargo test --features "$ordinary_features" --lib ordinary_dev_native_send_busy_ -- --test-threads=1
repair_cargo test --features "$ordinary_features" --lib ordinary_dev_native_send_local_queue_ -- --test-threads=1
```
Expected: 5 条均 FAIL。

- [ ] **Step 3: 最小实现（GREEN）**

1. **入本地队**：普通形态 `GET /session-send-info` 在线程 `Busy`（但宿主/能力/设备/写门均通过）时，下发 `presentation: "native_queue_busy_local"`（`injectable: true`, `queueLocalOnly: true`）；`POST /session-send` 收到后在单次 `IMMEDIATE` 事务写入 `codex_actions`（`route='desktop_native_queue', state='queued', queued_text=Some(text)`），零 CLI 调用，返回 `status: "desktop_native_queue_local_queued"` + `actionId` + `position`。
2. **撤回 / 重编辑 / 暂停**：复用 `GET /m/api/v1/codex/action`（或 `GET /session-queue`）、`POST /m/api/v1/codex/queue/edit` 与暂停端点，仅允许对 `route='desktop_native_queue' AND state='queued'`（未 claim）条目执行撤回（`cancelled`）或更新正文；一旦进入 `reserved` / `about_to_spawn` 立即拒绝（`409 already_claimed`）。
3. **空闲自动派发**：在普通 listener 启动后的单飞后台循环（复用 `spawn_flush_loop` 节奏，带退避）扫描有 `desktop_native_queue` 本地待发项的线程：检查未暂停 + 无未决屏障 + 单飞锁内 `ReadBusyA == Idle` + 能力门通过 → 原子将 `queued` 升级为 `reserved` + `codex_native_queue_actions(about_to_spawn)` → 走同一 `run_queue_once` 与结案对账核。

- [ ] **Step 4: 复跑验证并 Commit**

Run:
```bash
repair_cargo test --features "$ordinary_features" --lib ordinary_dev_native_send_ -- --test-threads=1
repair_cargo test --features "$ordinary_features" --lib codex_actions -- --test-threads=1
```
Expected: 全部 PASS，exit 0；随后提交 `feat(codex): add local busy queue with edit/retract and idle auto-flush`。

---

### Task 9（能力 2.3 · 前端）：远程端忙时待发队列控件（撤回 / 重编辑 / 暂停）

**Files:**
- Modify: `src/mobile/api.ts`、`src/mobile/codexIpcApi.ts`
- Modify: `src/mobile/MessageComposer.tsx`、`src/mobile/CodexQueuePanel.tsx`、`src/mobile/SessionDetail.tsx`
- Modify: `src/i18n/locales/zh.json`、`src/i18n/locales/en.json`
- Test: `tests/mobile/CodexNativeQueueFlow.test.tsx`、`tests/mobile/CodexQueuePanel.test.tsx`

- [ ] **Step 1: 写 RED DOM 用例**

在 `CodexNativeQueueFlow.test.tsx` 新增用例：
- 线程忙时发送 → 列表出现「待发（Tuvis 本地队列）」条目，按钮展示**编辑**、**撤回**、**暂停派发**（明确不展示插队按钮）；
- 点击编辑保存后更新条目文案；点击撤回后条目移除；
- 服务端推进为 `queued_waiting`（已交 Codex 原生队列）后，编辑/撤回按钮消失，状态诚实显示「已入队，等待 Codex App 消费」。

- [ ] **Step 2: 运行确认 RED**

Run:
```bash
pnpm exec vitest run tests/mobile/CodexNativeQueueFlow.test.tsx tests/mobile/CodexQueuePanel.test.tsx
```
Expected: 新增断言 FAIL。

- [ ] **Step 3: 实现前端控件与双语文案（GREEN）**

1. 扩展 `SendInfo` / `SendResult` 类型支持 `native_queue_busy_local` 与 `desktop_native_queue_local_queued`。
2. `CodexQueuePanel.tsx` / `MessageComposer.tsx` 渲染本地待发队列卡片（编辑弹窗/行内编辑、撤回确认、暂停开关），对 `desktop_native_queue` 禁用插队按钮；当条目进入 `queued_waiting` 后切换为只读阶段追踪。
3. 同步补齐 `zh.json` 与 `en.json` 双语文案。

- [ ] **Step 4: 复跑前端与 i18n 门禁并 Commit**

Run:
```bash
pnpm check:i18n
pnpm exec vitest run tests/mobile/CodexNativeQueueFlow.test.tsx tests/mobile/CodexQueuePanel.test.tsx tests/mobile/MessageComposer.test.tsx tests/mobile/SessionDetailCodex.test.tsx
pnpm build
```
Expected: 全部 PASS，exit 0；随后提交 `feat(mobile): add local busy queue controls for Codex native queue`。

---

### Task 10（跨平台对齐）：macOS 统一接入 `codex queue` 主通道（`desktop_ax` 降级备选）

**Files:**
- Create: `src-tauri/src/remote/codex_native_queue_macos.rs`
- Modify: `src-tauri/src/services/codex_desktop_ipc/probe/desktop_contract.rs`（导出 `pub(crate) fn cli_path_in_bundle` 供 macOS 复用）
- Modify: `src-tauri/src/remote/{mod,api,codex_ipc,codex_ax_send}.rs`
- Modify: `src-tauri/src/remote/ordinary_dev_native_send/{capability,evidence}.rs`（抽取跨平台纯策略，解除 `#[cfg(windows)]` 强绑）
- Modify: `scripts/dev-preflight.mjs`、`scripts/dev-preflight.test.mjs`
- Test: `src-tauri/tests/codex_ipc_remote.rs` 及 macOS 单元测试

- [ ] **Step 1: 写跨平台与 macOS 路由 RED 用例**

1. 单元测试（跨平台纯逻辑）：验证 macOS 官方 `Codex.app` bundle ID + 同包 CLI 路径（`Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex` 或 `Contents/Resources/codex-cli/bin/codex`）能通过同一 `capability::evaluate_one` 能力评估；非官方 bundle ID 零 spawn。
2. 路由优先级测试：macOS 上 `desktop_ipc` 已证可用 → 选 `desktop_ipc`；`desktop_ipc` 不可用且 `codex queue` 能力通过 → 选 `desktop_native_queue`；`desktop_ax` 默认关闭且绝不因 `desktop_native_queue` 失败/未知自动回落。

- [ ] **Step 2: 运行确认 RED**

Run（Windows 侧先验跨平台纯逻辑编译与单测，macOS 侧在 Mac 环境复跑）:
```bash
repair_cargo test --features "$ordinary_features" --lib codex_native_queue_macos_ -- --test-threads=1
```
Expected: 编译失败或用例 FAIL（模块尚未建立）。

- [ ] **Step 3: 最小实现（GREEN）**

1. 将 `capability.rs`（规范 JSON / `F` / `evaluate_one`）与 `evidence.rs`（跨平台证据解析，macOS 路径为 `~/Library/Application Support/Tuvis/CodexOrdinaryNativeDev/evidence-v1.json`）抽离 Windows 独占 `cfg`，双端共用同一能力策略与黄金向量。
2. 新增 `codex_native_queue_macos.rs`：
   - 复用 `desktop_contract.rs::cli_path_in_bundle("macos", bundle)` 与 `codex_desktop_window` 官方宿主 bundle ID 核验；
   - 通过 argv 数组直接 `spawn` 同包 `codex queue --thread <id> --message <text>`（无 PATH、无 shell、无辅助功能权限要求）；
   - 复用 `codex_actions` / `codex_native_queue_actions` 状态机、路径型附件校验与忙时 Tuvis 本地队列。
3. 在 `api.rs`（macOS 分支）：按 `desktop_ipc`（可用优先）→ `desktop_native_queue`（主力）→ `desktop_ax`（仅显式开启应急备选且零自动回落）选路。

- [ ] **Step 4: 双平台验证与 Commit**

1. Windows 端跑全量 `pnpm check` + 阶段 A/B 全部串行回归，确认 Windows 零回归；
2. macOS 真机跑 `pnpm tauri:dev` + `cargo test`，完成 Mac 端纯文本、路径型附件与忙时本地队列实发验收；
3. 提交 `feat(codex): unify macOS desktop native queue primary route`。

---

## 总验收标准（交付前逐项核对）

| 维度 | 验收判据 |
| --- | --- |
| **2.1 纯文本与读回** | Windows 与 macOS `pnpm tauri:dev` 均可经同包 `codex queue` 发纯文本并读回回复；远程窗口用户消息与 Codex 回复气泡左右清晰区分（`kind="user"/"assistant"`）；热命中零重复 CLI 探测与零 377MB 整文件读；单次绑定对账脱离 DB 锁；`NoEvidence` 绝不清屏障；过期票两端均返 `200 not_sent` 并封印。 |
| **2.2 路径型附件** | 手机上传图片/文件落盘 `<cwd>/.tuvis-attachments/<session_id>/`（`.git/info/exclude` 生效），随 `codex queue` 投递后 Codex 可读取；越界路径 409 零执行；M1 候选保持 `textOnly: true` 不变。 |
| **2.3 忙时本地队列** | 线程忙时消息留 Tuvis 本地队列（零写 `queue_1.sqlite`），远程端支持撤回、重新编辑、暂停；恢复 `Idle` 后 FIFO 自动派发且 claim 后不可撤回/不回投。 |
| **工程与合并纪律** | 阶段 A 干净提交后再合入 `main`；无 `.tmp-*` / `.rebuild` / 废弃 UIA 文档残留；`pnpm check`、`pnpm check:i18n`、全量 Rust/Vitest/Node 回归均绿且完整披露 feature 与原始退出码；后续 Release 放行、极窄 Stop 辅助与 `app-server` 归口 Issue `#223`。 |
