# C00–C15 执行交接（交回原设计会话）

> 分支 `feat/remote-web-ui-integration`
> 基线 `75a5b15fb851226ea36d47b4f72ecc154a4b4269`（生产代码，未改动）
> 交付 HEAD `4648c8249791626287de84b3ccd54e0d27128cda`
> 代码范围：`75a5b15f..4648c824`，13 个提交，30 文件，+2958 / −173
> 未 push / 未 merge / 未 tag / 未发版；未修改 `docs/MASTER-PLAN.md`、定稿 spec、`demo/`、HTML 样稿。

## 1. 逐项状态

| 项 | 状态 | 提交 | 说明 |
| --- | --- | --- | --- |
| **C00** 固定基线与通用接力门 | **通过** | — | 基线四条命令 57/0；交付前重跑仍全绿。核实 `scan_bus::publish` 在生产构建下 `relay_observations` 恒空 → 通用自动接力确实无生产来源，符合计划「无回合证据不自动出站」 |
| **C01** ZCode 队列不明禁止插队（R04） | **核心达成，结算精度未达标** | `8e709dc4` `99fc1ce3` `b157bc89` `2e61d3ae` `a31c5d83` `846dda2e` `53dbc391` `69f91dc1` | 见 §2 |
| **C02** ZCode 首次入队绑宿主前序 | **未做** | — | 见 §3 |
| **C03** Codex Desktop 写前可输入 | **未做** | — | 见 §3 |
| **C04** 同地址换主机（R05） | **通过（本地闭环）** | `51bb062e` | 见 §4 |
| **C05** 新建归属（R08） | **通过（本地闭环，Windows 别名未验）** | `ffcc8596` `4648c824` | 见 §5 |
| **C06** 看板偏好按操作合并（R09） | **通过（横幅无单测）** | `fa34b54f` `6dcb7ac8` | 见 §6 |
| **C07** 未决发送与附件归属（R06/R07） | **未做** | — | 见 §3 |
| **C08** 会话选项写入/回读归属（R10） | **通过（本地闭环）** | `d9ecd207` | 见 §7 |
| **C09** 待处理卡/屏读纠偏/折叠定位 | **未做** | — | 见 §3 |
| **C10–C14** 主题语义 / 看板顶栏 / 同题同卡 / 文件预览 / 工具摘要 | **未做** | — | 缺 ui-worker 与真机截图，无法过视觉门禁 |
| **C15** 组合回归与交接 | **部分完成** | — | 门禁与交接已做；「真机/视觉矩阵」未做（无环境） |

## 2. C01 详情（唯一需要裁决的一项）

**已达成**：
- 队列漂移时**零帧**写出（stop/send 都不发）。这条由独立复审沿调用链亲手确认：
  `hub.rs:1036` → `bridge.rs:4317` 闭包内调 `has_unapplied_inbound` → `relay.rs:750` 生产覆盖
  → `relay.rs:958` 在 `send_json` 前判定。
- 残缺投影不再冒充完整队列（`unparsed_items` + `projection_consistent`）。
- 队列项写动作与插队四处检点共用同一完整性事实。
- ACK 超时不再被当作确证零写（`QueueGuardedCall` 类型化）。
- 写前拒绝按信封 id 可判 → 结算为「确证未发 + 本地项回 Queued」，不再白等 20s 报 Unknown。

**未达成（已裁决留作残留）**：
- **序号欠账是全局计数器**：跨 bridge 可能误消费；被拒插队帧后紧跟普通帧时对端会看到 seq 跳号。
  **前提未验证**：真实 ZCode 宿主是否强制 seq 连续，无实机证据；`order_faults` 是自家假对端断言。

**执行史**：C01 用了 6 轮独立复审 + 8 个提交。第 2–3 轮我引入了两个真实缺陷
（ACK 超时被当零写会重复投递；被拒帧烧序号），均由复审抓出并修复。
第 6 轮发现我前一轮的三处修复全部是**死代码**（trait 方法未覆盖、闭包未调用、改动走错分支），已逐条修正并加
`c01_queue_gate_wiring_is_live_on_production_relay` 锁住「接线不掉」。

## 3. 未做项与理由（架构师裁决，已采纳）

| 项 | 理由 |
| --- | --- |
| C02 | 账本层改动重；缺真实 ZCode 宿主无法验收。与 C01 的 `skipped_outbound` 解耦，风险中等，宜独立会话单做 |
| C03 | 跨 1.5 万行 `codex_desktop_ipc`，与 C01 同源写帧 TOCTOU，**高概率重演 8 轮返工**；且无宿主实机 |
| C07 | 部分已正确（MessageComposer 用版本门 + 按 ID 清附件）；剩余是 `codexRecoveryOwnerRef` 卸载即丢，需会话级所有者——改动跨组件树 |
| C09 | 行为缺陷（折叠段内消息不在 DOM → 定位失败），本地可闭环，但需给 `TurnActivityGroup` 加外部展开 API |
| C10–C14 | 计划要求「同宽度/皮肤/状态对照 HTML 与真实组件」；无 ui-worker 与真机截图时盲做只能标「未验」，不能标「通过」 |

## 4. C04 详情

按架构师裁决采用「只认稳定 hostId」：
- `boardHostFingerprint` 删除 `name|platform` 回退（两机同名同平台会共享槽位，
  且吃掉了后端 `hostId: null` 这个**故意的 fail-closed 信号**）。
- `Board` 装载：指纹为空 → 只读展示照常，但 `onHostIdentity(null)` + 不写偏好 + `hostFailed`。
- `revalidate`：`prevId !== "" && nextId === prevId` 才判同机；`"" === ""` 永不判同机。
- `App.handleHostIdentity` 接受 `null`：推进配对代际、重置工作区、退回 pending scope。
- 后端 `session-send` / `session-queue-jump` 接受 `expectedHostId`，带了就必须匹配。

**兼容取舍（待裁决）**：未携带 `expectedHostId` 的请求**不做**主机比对（保旧客户端）。
代价：旧页面仍可穿透；收益：不一次破掉所有既有调用面。新前端由 `api.ts` 统一带上。

## 5. C05 详情

按架构师 A+ 方案实施其中**真正有增量**的两项（架构师自己证明 `injected_at` 与 `since` 的
过滤力等价）：
- `snapshot_existing_session_ids`：起窗前会话快照（复用四工具既有扫描规则）。
- `run_create_pipeline`：排除基线内会话；同轮多候选 → `materialize_ambiguous`（不盲选）；
  基线读失败 → 不进入 `done`。

**未验**：「提交目录 vs 宿主实际目录」分离与 Windows 目录别名等价判定（需真机）。

## 6. C06 详情

架构师纠正了我的错误假设：`navigator.locks` 仅 Secure Context 可用，**局域网明文 HTTP 无 Web Locks**，
所以操作日志是无锁路径的唯一恢复机制，不能清空。
- 有界窗口 32 条，**落盘成功后**只裁本次已合并的最旧部分。
- 写盘失败回滚本次日志（避免重放「从未生效的操作」）。
- 操作 id 定长补零 + ASCII 排序（原 `localeCompare` 受区域设置影响）。
- 两处静默 `.catch(() => {})` 改为检查 resolved 值；`board-prefs-save-failed` 内联常驻横幅。

**未做**：该横幅的 UI 级单测（构造稳定配额故障场景反复超时，按预算停手）。实现存在，测试缺失。

## 7. C08 详情

`handleApply` 原用内存 `view` 作组合基线 → 面板打开期间宿主被别处改动时，只改一项会把整组旧值写回。
改为**发第一个 POST 前权威重读**；重读失败沿用原视图（不阻断用户）。

## 8. 门禁（交付 HEAD `4648c824`）

| 门禁 | 结果 |
| --- | --- |
| `pnpm test` | **270 files / 3823 passed / 5 skipped / 0 failed** |
| `pnpm check` | 通过（format + lint 0 error/8 既有 warning + capabilities + i18n 3513 键 + errcode + build） |
| `cargo test --lib` | **5350 passed / 0 failed / 40 ignored** |
| C00 四条重跑 | `reserve_persist_failure_*` 1/0、`restart_after_sent_*` 1/0、`r02_` 44/0、`r03_` 11/0 |
| `cargo test --lib d23_jump` | 9/0 |
| `cargo test --test zcode_control_remote` | 37/0 |
| `cargo fmt --check` | 通过 |
| `cargo clippy --lib -- -D warnings` | 0 error |
| `cargo check --features marker-helper` | 0 error |
| `pnpm build:mobile` | 通过 |

## 9. 独立 review 记录

- C01：6 轮独立 code-reviewer scoped re-review，逐轮结论与裁决在 `progress.md`。
- C04/C05/C06：由两个 architect 子代理（`agent_59991f0e` / `agent_7efc2968` / `agent_8e7f115a`）
  做方案裁决；**未做独立 code-reviewer 复审**（预算）。
- C08：**未做独立复审**。

**如实申报**：C04/C05/C06/C08 与本轮新增的 C01 修复轮，均**只经过自查 + 定向测试 + 全量门禁**，
没有走完「实现 → 独立 review → 复验」的完整 SDD 闭环。C01 的 6 轮复审只覆盖到 `53dbc391`，
之后的 `69f91dc1`（①②③④）未经独立复审。

## 10. 待裁决事项（集中）

1. **C01 序号欠账是否补齐**：另开会话做真实宿主复验（含核实 ZCode 宿主是否校验 `seq` 连续），
   还是接受为已知残留？
2. **C04 兼容取舍**：未带 `expectedHostId` 的旧客户端不做主机比对，是否接受？
3. **C05/C06 的未验项**：Windows 目录别名、真实浏览器配额边界，是否接受标「未验」？
4. **C10–C14 视觉批**：是否等具备 `ui-worker` 与真机截图环境后再做？
5. **是否继续 C02/C03/C07/C09**：这四项目前未做，需判定优先级。

## 11. 架构师裁决记录（供复核）

| 裁决 | 结论 | 关键论证 |
| --- | --- | --- |
| C04 指纹 | 方案 A：删 `name|platform` 回退 | 后端 `hostId: null` 是故意的 fail-closed 信号，前端回退把它吃掉了；且全库无显示层消费该指纹 |
| C05 物化 | 方案 A+（基线排除 + 唯一性门） | 架构师自证 `injected_at` 与 `since` 过滤力等价，真正增量是基线与唯一性 |
| C06 日志 | 方案 B：有界保留窗口 | `navigator.locks` 仅 Secure Context；局域网 HTTP 无锁，日志是唯一恢复机制，不能清空 |
| 范围 | C02/C03/C10–C14 不做 | C03 高概率重演 C01 返工；视觉项缺环境无法过门禁 |

## 12. 执行账本

`.superpowers/sdd/2026-11-29-remote-web-integration-closeout/`
- `progress.md`：逐任务进度、裁决、修复轮次
- `c01-report.md`：C01 完整报告（含 6 轮复审记录）
- `c0*-brief.md`：逐任务需求（含已核实的 file:line 锚点）
- `review-*.diff`：各轮审查包
